//! Cursor → CursorPos (normalized over the captured output, visible only while showing and on
//! that output) and CursorShape (BGRA straight alpha, scaled to encoded pixels, ≤ 256 px), cached
//! per shape and scale → CursorShapeRef for repeats. Desktop Duplication frames don't contain the
//! pointer, so the viewer draws it.
//!
//! Source: while Desktop Duplication runs on an unrotated output, the video thread hands over the
//! pointer updates DXGI reports with its frames (`dxgi_update`) and this thread just waits for
//! them: no polling. Otherwise (no capture, e.g. the secure desktop, or a rotated output), and
//! until the first DXGI update after capture starts, it polls GetCursorInfo (~120 Hz, 4 Hz while
//! waiting for that first update). DXGI positions are coalesced to one CursorPos per
//! `POS_INTERVAL` (a newer position replaces one not yet sent), so a fast mouse on a high
//! refresh-rate display doesn't flood the connection.
//!
//! While the viewer has several displays at once (PROTOCOL.md §13), each duplication would report
//! its part of the pointer on a thread of its own: this one then polls instead, for all of them.

use crate::host::input::{normalize, PxRect};
use crate::host::log;
use crate::host::session::{CursorTask, OutputInfo};
use crate::host::video::{color_cursor, fit_cursor, mono_cursor, CursorImage};
use crate::net::Sender;
use crate::protocol::HostMsg;
use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// What the video thread tells the cursor thread.
pub struct CursorShared {
    /// The captured output (virtual-desktop pixels).
    pub output: Mutex<PxRect>,
    /// Encoded width / native width, as f32 bits.
    pub scale_bits: AtomicU32,
    dxgi: Mutex<DxgiPointer>,
    wake: Condvar,
    others: Mutex<Others>,
}

/// The displays sent next to `output`.
#[derive(Default)]
struct Others {
    /// `output` itself isn't sent.
    alone: bool,
    /// Stream, place, and scale as in `scale_bits`.
    at: Vec<(u8, PxRect, u32)>,
}

/// Pointer updates from Desktop Duplication, not yet sent.
#[derive(Default)]
struct DxgiPointer {
    /// The duplicator reports the pointer (else this thread polls GetCursorInfo).
    active: bool,
    /// A DXGI pointer update arrived since `active` was set.
    seen: bool,
    /// Hotspot in virtual-desktop pixels, visible.
    pos: Option<(i32, i32, bool)>,
    shape: Option<CursorImage>,
    /// The session is ending: wake up and return.
    stop: bool,
}

impl CursorShared {
    pub fn new(output: PxRect) -> CursorShared {
        CursorShared { output: Mutex::new(output), scale_bits: AtomicU32::new(1.0f32.to_bits()), dxgi: Mutex::default(), wake: Condvar::new(), others: Mutex::default() }
    }

    /// Stream, place and scale of the display that (`x`, `y`) is on. On none: the main one, and it isn't there.
    fn at(&self, x: i32, y: i32) -> (u8, PxRect, u32, bool) {
        let o = self.others.lock().unwrap();
        let main = (0, *self.output.lock().unwrap(), self.scale_bits.load(Ordering::SeqCst));
        let mut all = o.at.iter().copied().chain((!o.alone).then_some(main));
        let found = all.find(|(_, r, _)| (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y));
        let (stream, rect, scale) = found.unwrap_or(main);
        (stream, rect, scale, found.is_some())
    }

    /// Desktop Duplication reports the pointer from now on (true) or no longer does (false).
    pub fn set_dxgi(&self, on: bool) {
        let mut d = self.dxgi.lock().unwrap();
        if d.active != on {
            *d = DxgiPointer { active: on, stop: d.stop, ..Default::default() };
            self.wake.notify_all();
        }
    }

    /// A pointer update from a duplication frame (`pos`: hotspot in virtual-desktop pixels).
    pub fn dxgi_update(&self, pos: Option<(i32, i32, bool)>, shape: Option<CursorImage>) {
        if pos.is_none() && shape.is_none() {
            return;
        }
        let mut d = self.dxgi.lock().unwrap();
        if !d.active {
            return;
        }
        d.seen = true;
        if pos.is_some() {
            d.pos = pos;
        }
        if shape.is_some() {
            d.shape = shape;
        }
        self.wake.notify_all();
    }

    /// Ends `run` promptly (also while it waits for DXGI updates).
    fn stop(&self) {
        self.dxgi.lock().unwrap().stop = true;
        self.wake.notify_all();
    }
}

const MAX_CACHE: usize = 512;
/// GetCursorInfo polling interval when it is the source.
const POLL: Duration = Duration::from_millis(8);
/// With DXGI as the source: longest wait between checks (scale changes, the fallback below).
const DXGI_IDLE: Duration = Duration::from_millis(250);
/// With DXGI as the source: least time between two CursorPos messages.
const POS_INTERVAL: Duration = Duration::from_millis(4);

/// Identity of a shape: the GDI cursor handle (polling) or a hash of the image (DXGI).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ShapeKey {
    Handle(isize),
    Image(u64),
}

fn image_key(img: &CursorImage) -> ShapeKey {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (img.w, img.h, img.hot_x, img.hot_y, &img.bgra).hash(&mut h);
    ShapeKey::Image(h.finish())
}

/// What the viewer was last told, and the shape cache.
struct Viewer {
    tx: Sender,
    cache: HashMap<(ShapeKey, u32), u32>,
    next_id: u32,
    last_shape: Option<(ShapeKey, u32)>,
    last_pos: Option<(u8, f32, f32, bool)>,
    /// When the last CursorPos was sent.
    last_pos_at: Option<Instant>,
}

impl Viewer {
    /// Sends the shape `key` (CursorShapeRef if the viewer has it at this scale); `image` makes
    /// it when it isn't cached. Err = the connection is gone. A shape that can't be read now is
    /// retried with the next update (the last shape isn't recorded).
    fn shape(&mut self, key: ShapeKey, scale_bits: u32, image: impl FnOnce() -> Option<CursorImage>) -> Result<(), ()> {
        let k = (key, scale_bits);
        if self.last_shape == Some(k) {
            return Ok(());
        }
        let msg = match self.cache.get(&k) {
            Some(&id) => HostMsg::CursorShapeRef { shape_id: id },
            None => {
                let Some(img) = image() else { return Ok(()) };
                let img = fit_cursor(img, f32::from_bits(scale_bits));
                if self.cache.len() >= MAX_CACHE {
                    self.cache.clear();
                }
                let id = self.next_id;
                self.next_id = self.next_id.wrapping_add(1).max(1);
                self.cache.insert(k, id);
                HostMsg::CursorShape { shape_id: id, w: img.w as u16, h: img.h as u16, hot_x: img.hot_x as u16, hot_y: img.hot_y as u16, bgra: img.bgra }
            }
        };
        self.last_shape = Some(k);
        self.tx.send_plaintext(&msg.encode()).map_err(|_| ())
    }

    /// Sends the position (virtual-desktop pixels) if it changed. Err = the connection is gone.
    /// It is on the display of `stream`.
    fn pos(&mut self, x: i32, y: i32, showing: bool, stream: u8, out: PxRect) -> Result<(), ()> {
        let (nx, ny, inside) = normalize(x, y, out);
        let visible = showing && inside;
        let pos = (stream, nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0), visible);
        if self.last_pos == Some(pos) {
            return Ok(());
        }
        self.last_pos = Some(pos);
        self.last_pos_at = Some(Instant::now());
        let m = HostMsg::CursorPos { x: pos.1, y: pos.2, visible }.encode();
        self.tx.send_plaintext(&if stream == 0 { m } else { crate::streams::wrap(stream, &m) }).map_err(|_| ())
    }

    /// One GetCursorInfo poll. Err = the connection is gone.
    fn poll(&mut self, shared: &CursorShared) -> Result<(), ()> {
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        if unsafe { GetCursorInfo(&mut ci) }.is_err() {
            return Ok(()); // secure desktop: no cursor information
        }
        let (stream, out, scale_bits, on_one) = shared.at(ci.ptScreenPos.x, ci.ptScreenPos.y);
        let showing = ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid();
        if showing {
            let h = ci.hCursor;
            self.shape(ShapeKey::Handle(h.0 as isize), scale_bits, || unsafe { extract(h) })?;
        }
        self.pos(ci.ptScreenPos.x, ci.ptScreenPos.y, showing && on_one, stream, out)
    }
}

/// The cursor thread.
pub struct Cursor {
    shared: Arc<CursorShared>,
    thread: Option<JoinHandle<()>>,
}

impl Cursor {
    /// `scale`: encoded width / native width.
    pub fn start(tx: Sender, shared: Arc<CursorShared>, scale: f32) -> Cursor {
        shared.scale_bits.store(scale.to_bits(), Ordering::SeqCst);
        let s = shared.clone();
        Cursor { shared, thread: Some(std::thread::spawn(move || run(tx, s))) }
    }
}

impl CursorTask for Cursor {
    fn set_output(&self, out: &OutputInfo) {
        *self.shared.output.lock().unwrap() = out.rect;
    }
    fn set_scale(&self, scale: f32) {
        self.shared.scale_bits.store(scale.to_bits(), Ordering::SeqCst);
    }
    fn set_others(&self, main: bool, others: Vec<(u8, OutputInfo, f32)>) {
        *self.shared.others.lock().unwrap() = Others { alone: !main, at: others.into_iter().map(|(s, o, scale)| (s, o.rect, scale.to_bits())).collect() };
        self.shared.wake.notify_all();
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        self.shared.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(tx: Sender, shared: Arc<CursorShared>) {
    crate::win::use_physical_pixels();
    let mut v = Viewer { tx, cache: HashMap::new(), next_id: 1, last_shape: None, last_pos: None, last_pos_at: None };
    // The last DXGI shape, kept to re-send it when the encoded scale changes.
    let mut dxgi_shape: Option<(ShapeKey, CursorImage)> = None;
    let mut last_xy = (0, 0);
    while !v.tx.is_closed() {
        let (active, several, seen, pos, shape) = {
            let several = !shared.others.lock().unwrap().at.is_empty();
            let mut d = shared.dxgi.lock().unwrap();
            // DXGI active but no update yet: GetCursorInfo meanwhile, every DXGI_IDLE (below).
            let timeout = if d.active && !several { DXGI_IDLE } else { POLL };
            if !d.stop && d.pos.is_none() && d.shape.is_none() {
                d = shared.wake.wait_timeout(d, timeout).unwrap().0;
            }
            // Only a new position (no shape): wait out POS_INTERVAL since the last one sent,
            // without the lock, so later updates replace it.
            if d.active && d.seen && d.shape.is_none() && d.pos.is_some() {
                let wait = v.last_pos_at.map_or(Duration::ZERO, |t| (t + POS_INTERVAL).saturating_duration_since(Instant::now()));
                if !wait.is_zero() {
                    drop(d);
                    std::thread::sleep(wait);
                    d = shared.dxgi.lock().unwrap();
                }
            }
            if d.stop {
                break;
            }
            (d.active && !several, several, d.seen, d.pos.take(), d.shape.take())
        };
        if v.tx.is_closed() {
            break;
        }
        let r = if !active || !seen {
            dxgi_shape = match shape {
                // For when there is one display again.
                Some(img) if several => Some((image_key(&img), img)),
                _ if several => dxgi_shape,
                _ => None,
            };
            v.poll(&shared)
        } else {
            (|| {
                let scale_bits = shared.scale_bits.load(Ordering::SeqCst);
                if let Some(img) = shape {
                    dxgi_shape = Some((image_key(&img), img));
                }
                if let Some((key, img)) = &dxgi_shape {
                    // Also re-sends (re-scaled) after a scale change.
                    v.shape(*key, scale_bits, || Some(img.clone()))?;
                }
                if let Some((x, y, showing)) = pos {
                    if showing {
                        last_xy = (x, y);
                    }
                    let out = *shared.output.lock().unwrap();
                    // Hidden: DXGI's position may be stale; keep the last one.
                    v.pos(last_xy.0, last_xy.1, showing, 0, out)?;
                }
                Ok(())
            })()
        };
        if r.is_err() {
            break;
        }
    }
}

/// 32-bpp top-down pixels of `bmp` (`w` x `h`).
unsafe fn dib(bmp: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let dc = GetDC(None);
    let n = GetDIBits(dc, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut c_void), &mut bmi, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    (n > 0).then_some(buf)
}

/// The cursor's image (color with mask/alpha, or monochrome AND/XOR).
unsafe fn extract(h: HCURSOR) -> Option<CursorImage> {
    let mut ii = ICONINFO::default();
    if GetIconInfo(HICON(h.0), &mut ii).is_err() {
        return None;
    }
    let r = (|| {
        let mut bm = BITMAP::default();
        if GetObjectW(ii.hbmMask.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut BITMAP as *mut c_void)) == 0 {
            return None;
        }
        let (w, mh) = (bm.bmWidth, bm.bmHeight);
        if w <= 0 || mh <= 0 || w > 1024 || mh > 2048 {
            return None;
        }
        let color = !ii.hbmColor.is_invalid();
        let ch = if color { mh } else { mh / 2 };
        if ch < 1 {
            return None; // a monochrome mask one row tall: no image rows
        }
        let mask = dib(ii.hbmMask, w, mh)?;
        let bgra = if color {
            let c = dib(ii.hbmColor, w, ch)?;
            color_cursor(&c, Some(&mask), w as u32, ch as u32)
        } else {
            mono_cursor(&mask, w as u32, ch as u32)
        };
        Some(CursorImage { w: w as u32, h: ch as u32, hot_x: ii.xHotspot.min(w as u32 - 1), hot_y: ii.yHotspot.min(ch as u32 - 1), bgra })
    })();
    if !ii.hbmMask.is_invalid() {
        let _ = DeleteObject(ii.hbmMask.into());
    }
    if !ii.hbmColor.is_invalid() {
        let _ = DeleteObject(ii.hbmColor.into());
    }
    if r.is_none() {
        log("cursor: couldn't read a cursor image");
    }
    r
}

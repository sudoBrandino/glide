//! The cursor: its position, whether it is on the display, and its picture, from the capture
//! protocol's cursor session. A thread of its own waits for the desktop's events; nothing polls.
//!
//! While the video contains the cursor (`CursorMode`), the viewer is told the cursor is hidden: it
//! would show two.

use super::capture::{FrameState, Outcome, SessionState};
use super::{hyprland, CursorMode};
use super::wl::{wait, Setup, ShmBuffer, Wake};
use crate::host::cursor::{image_key, CursorOut, Gone};
use crate::host::input::PxRect;
use crate::host::log;
use crate::host::session::{CursorTask, OutputInfo};
use crate::host::video::CursorImage;
use crate::net::Sender;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{wl_buffer, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};

/// A lost connection (or a display that went away) is tried again after this long.
const RETRY: Duration = Duration::from_secs(1);
/// Longest wait without an event: `Wake` ends it sooner when something changed here.
const IDLE: Duration = Duration::from_secs(5);
/// Hyprland refuses to copy a cursor that changes while it draws: ask again after this long, and
/// give up on the connection when that never helps.
const COPY_RETRY: Duration = Duration::from_millis(8);
const MAX_COPY_FAILURES: u32 = 250;
/// How often to look whether the capture has followed a change of `CursorMode`.
const MODE_CHECK: Duration = Duration::from_millis(20);
/// How long the answer to "who draws the cursor" is used while the cursor is active.
const DRAWN_FOR: Duration = Duration::from_secs(1);

struct Shared {
    output: Mutex<OutputInfo>,
    /// Encoded / native pixels, as f32 bits.
    scale: AtomicU32,
    stop: AtomicBool,
    wake: Wake,
    mode: Arc<CursorMode>,
}

pub struct Cursor {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Cursor {
    pub fn start(tx: Sender, out: &OutputInfo, scale: f32, mode: Arc<CursorMode>) -> Result<Cursor, String> {
        let wake = Wake::new().map_err(|e| format!("eventfd: {e}"))?;
        let shared = Arc::new(Shared { output: Mutex::new(out.clone()), scale: AtomicU32::new(scale.to_bits()), stop: AtomicBool::new(false), wake, mode });
        let s = shared.clone();
        let thread = std::thread::spawn(move || {
            let mut out = CursorOut::new(tx);
            let mut last_error = String::new();
            while !s.stop.load(Ordering::SeqCst) {
                match run(&s, &mut out) {
                    Ok(End::Stop) => break,
                    Ok(End::Again) => {}
                    Err(e) => {
                        if e != last_error {
                            log(&format!("cursor: {e}; retrying"));
                            last_error = e;
                        }
                        std::thread::sleep(RETRY);
                    }
                }
            }
        });
        Ok(Cursor { shared, thread: Some(thread) })
    }
}

impl CursorTask for Cursor {
    fn set_output(&self, out: &OutputInfo) {
        *self.shared.output.lock().unwrap() = out.clone();
        self.shared.wake.wake();
    }
    fn set_scale(&self, scale: f32) {
        self.shared.scale.store(scale.to_bits(), Ordering::SeqCst);
        self.shared.wake.wake();
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
struct State {
    /// On the captured display (and shown).
    inside: bool,
    pos: Option<(i32, i32)>,
    hotspot: (i32, i32),
    session: SessionState,
    frame: FrameState,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        ev: ext_image_copy_capture_cursor_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_cursor_session_v1::Event;
        match ev {
            Event::Enter => s.inside = true,
            Event::Leave => s.inside = false,
            Event::Position { x, y } => s.pos = Some((x, y)),
            Event::Hotspot { x, y } => s.hotspot = (x, y),
            _ => {}
        }
    }
}
impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(s: &mut Self, _: &ExtImageCopyCaptureSessionV1, ev: ext_image_copy_capture_session_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        s.session.event(ev);
    }
}
impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(s: &mut Self, _: &ExtImageCopyCaptureFrameV1, ev: ext_image_copy_capture_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        s.frame.event(ev);
    }
}
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore wl_pointer::WlPointer);

/// Why `run` ended.
enum End {
    Stop,
    /// Start again right away with a new capture session.
    Again,
}

/// Runs until the session stops, or the desktop's side fails (Err).
fn run(shared: &Shared, out: &mut CursorOut) -> Result<End, String> {
    let s = Setup::new()?;
    // Cursor positions in pixels of the display: Hyprland gives logical ones.
    let on_hyprland = s.is_hyprland();
    let pos_scale = if on_hyprland { s.output.scale() as f64 } else { 1.0 };
    let mut q: EventQueue<State> = s.conn.new_event_queue();
    let qh = q.handle();
    let need = |e: wayland_client::globals::BindError| format!("this desktop doesn't share its cursor ({e})");
    let sources: ExtOutputImageCaptureSourceManagerV1 = s.globals.bind(&qh, 1..=1, ()).map_err(need)?;
    let manager: ExtImageCopyCaptureManagerV1 = s.globals.bind(&qh, 1..=1, ()).map_err(need)?;
    let shm: wl_shm::WlShm = s.globals.bind(&qh, 1..=1, ()).map_err(need)?;
    let seat: wl_seat::WlSeat = s.globals.bind(&qh, 1..=7, ()).map_err(need)?;
    let pointer = seat.get_pointer(&qh, ());
    let source = sources.create_source(&s.output.proxy, &qh, ());
    let cursor = manager.create_pointer_cursor_session(&source, &pointer, &qh, ());
    let session = cursor.get_capture_session(&qh, ());
    source.destroy();

    let mut state = State::default();
    let mut buf: Option<ShmBuffer> = None;
    let mut pending: Option<ExtImageCopyCaptureFrameV1> = None;
    let mut picture: Option<(u64, CursorImage)> = None;
    let mut blank = false;
    // The desktop does deliver cursor pictures: a blank one now means a hidden cursor.
    let mut pictures = false;
    let mut failures = 0;
    let mut retry_at: Option<Instant> = None;
    let mut drawn: Option<(bool, Instant)> = None;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return Ok(End::Stop);
        }
        if state.session.stopped {
            return Err("the display is gone".into());
        }
        // The picture: a finished capture, then the next one (which completes when it changes).
        if let Some(outcome) = state.frame.outcome.take() {
            if let Some(f) = pending.take() {
                f.destroy();
            }
            match (outcome, &buf) {
                (Outcome::Ready, Some(b)) => {
                    failures = 0;
                    // An opaque black picture stands for "on another display".
                    blank = b.pixels().chunks_exact(4).all(|p| p == [0, 0, 0, 255]);
                    picture = to_image(b, state.hotspot).filter(|_| !blank).map(|i| (image_key(&i), i));
                    pictures |= picture.is_some();
                }
                (Outcome::Failed, _) => {
                    failures += 1;
                    if failures > MAX_COPY_FAILURES {
                        return Err("the desktop couldn't copy the cursor".into());
                    }
                    retry_at = Some(Instant::now() + COPY_RETRY);
                }
                _ => {}
            }
        }
        if let Some(c) = state.session.current.take() {
            let usable = c.size.0 > 0 && c.size.1 > 0 && c.size.0 <= 1024 && c.size.1 <= 1024;
            if let Some(f) = c.format().filter(|_| usable) {
                match &buf {
                    Some(b) if (b.width, b.height, b.format) == (c.size.0, c.size.1, f) => {}
                    // Another size: Hyprland may just have copied it into the old buffer, and copies
                    // the same cursor again only for a new session.
                    Some(_) => return Ok(End::Again),
                    None => buf = Some(ShmBuffer::new(&shm, &qh, c.size.0, c.size.1, f)?),
                }
            }
        }
        if blank && state.inside {
            // Back on this display with the same picture, which would only be copied once it
            // changes: a new session starts with a copy.
            return Ok(End::Again);
        }
        let retry_in = retry_at.map(|t| t.saturating_duration_since(Instant::now()));
        if let (None, Some(b), None | Some(Duration::ZERO)) = (&pending, &buf, retry_in) {
            retry_at = None;
            let f = session.create_frame(&qh, ());
            f.attach_buffer(&b.buffer);
            f.damage_buffer(0, 0, b.width as i32, b.height as i32);
            f.capture();
            state.frame = FrameState::default();
            pending = Some(f);
        }
        // A new hotspot can come without a new picture.
        if let Some((key, img)) = &mut picture {
            let hot = clamp_hotspot(state.hotspot, img.w, img.h);
            if hot != (img.hot_x, img.hot_y) {
                (img.hot_x, img.hot_y) = hot;
                *key = image_key(img);
            }
        }
        let rect = shared.output.lock().unwrap().rect;
        let hold = out.pos_wait();
        if on_hyprland && drawn.is_none_or(|(_, t)| t.elapsed() >= DRAWN_FOR) {
            drawn = Some((hyprland::draws_cursor(&s.output.name).unwrap_or(false), Instant::now()));
        }
        let viewer_can = pictures && !drawn.is_some_and(|d| d.0);
        shared.mode.viewer_can.store(viewer_can, Ordering::SeqCst);
        // Until the capture has followed, look again soon.
        let in_video = shared.mode.in_video.load(Ordering::SeqCst);
        let showing = state.inside && picture.is_some() && viewer_can && !in_video;
        match send(out, &state, showing, &picture, rect, pos_scale, f32::from_bits(shared.scale.load(Ordering::SeqCst)), hold.is_zero()) {
            Ok(()) => {}
            Err(Gone) => return Ok(End::Stop),
        }
        let hold = match (hold.is_zero(), viewer_can == in_video) {
            (false, _) => hold,
            (true, true) => MODE_CHECK,
            (true, false) => IDLE,
        };
        let until_retry = retry_at.map_or(IDLE, |t| t.saturating_duration_since(Instant::now()));
        wait(&mut q, &mut state, hold.min(until_retry), Some(&shared.wake))?;
    }
}

fn send(out: &mut CursorOut, s: &State, showing: bool, picture: &Option<(u64, CursorImage)>, rect: PxRect, pos_scale: f64, scale: f32, pos_due: bool) -> Result<(), Gone> {
    if let Some((key, img)) = picture {
        out.shape(*key, img, scale)?;
    }
    if let (Some((x, y)), true) = (s.pos, pos_due) {
        let px = |v: i32| (v as f64 * pos_scale).round() as i32;
        out.pos(px(x), px(y), showing, rect)?;
    }
    Ok(())
}

fn clamp_hotspot((x, y): (i32, i32), w: u32, h: u32) -> (u32, u32) {
    ((x.max(0) as u32).min(w - 1), (y.max(0) as u32).min(h - 1))
}

/// The captured cursor as BGRA with straight alpha. None = nothing to see (a hidden cursor).
fn to_image(b: &ShmBuffer, hotspot: (i32, i32)) -> Option<CursorImage> {
    let bgra = straight_bgra(b.pixels(), b.format)?;
    let (hot_x, hot_y) = clamp_hotspot(hotspot, b.width, b.height);
    Some(CursorImage { w: b.width, h: b.height, hot_x, hot_y, bgra })
}

/// Wayland's buffers have premultiplied alpha; the wire has straight alpha.
fn straight_bgra(px: &[u8], format: wl_shm::Format) -> Option<Vec<u8>> {
    let swap = match format {
        wl_shm::Format::Argb8888 => false,
        wl_shm::Format::Abgr8888 => true,
        _ => return None,
    };
    let mut out = Vec::with_capacity(px.len());
    let mut seen = false;
    for p in px.chunks_exact(4) {
        let a = p[3] as u32;
        seen |= a != 0;
        let un = |c: u8| (c as u32 * 255 + a / 2).checked_div(a).unwrap_or(0).min(255) as u8;
        let (b, r) = if swap { (p[2], p[0]) } else { (p[0], p[2]) };
        out.extend_from_slice(&[un(b), un(p[1]), un(r), p[3]]);
    }
    seen.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_becomes_straight() {
        // Half-transparent white and opaque blue, premultiplied, in memory order B G R A.
        let px = [128, 128, 128, 128, 255, 0, 0, 255];
        assert_eq!(straight_bgra(&px, wl_shm::Format::Argb8888).unwrap(), [255, 255, 255, 128, 255, 0, 0, 255]);
        // R G B A in memory.
        assert_eq!(straight_bgra(&[0, 0, 255, 255], wl_shm::Format::Abgr8888).unwrap(), [255, 0, 0, 255]);
        assert_eq!(straight_bgra(&[0; 8], wl_shm::Format::Argb8888), None, "nothing visible");
    }

    #[test]
    fn hotspot_stays_inside() {
        assert_eq!(clamp_hotspot((-3, 40), 24, 24), (0, 23));
    }
}

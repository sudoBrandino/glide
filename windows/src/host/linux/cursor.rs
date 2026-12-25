//! The cursor: its position, whether it is on the display, and its picture, from the capture
//! protocol's cursor session. A thread of its own waits for the desktop's events; nothing polls.
//!
//! Hyprland tells when the cursor changes, but shares only blank pictures. The `Finder` then looks at
//! the screen to see which cursor of a theme it is.
//!
//! While the video contains the cursor (`CursorMode`), the viewer is told the cursor is hidden: it
//! would show two.

use super::capture::{FrameState, Outcome, SessionState};
use super::theme::{straight, Area, Made, Shot, Themes};
use super::uses::{Use, USES};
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
use wayland_client::protocol::{wl_buffer, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};

use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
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
/// Least time between two looks at the screen: an animated cursor changes with every picture.
const LOOK_EVERY: Duration = Duration::from_millis(50);
/// Looks before the cursor goes back into the video, and the time until the next look then. Until it
/// is back the viewer shows the last picture, so not many: some apps draw a cursor of their own.
const LOOKS: u32 = 2;
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// A capture that takes this long is given up, or every later change would wait for it.
const LOOK_LIMIT: Duration = Duration::from_secs(1);
/// Logical pixels around the cursor's picture that are captured with it: it may be moving.
const MARGIN: f64 = 24.0;
/// Pixels around the pointer's position in which the cursor's hotspot is expected.
const NEAR: i32 = 3;
/// The same for the longer search. The whole capture would take many times as long.
const NEAR_SEARCH: i32 = 24;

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
            let mut known = Known::default();
            let mut themes = Themes::installed();
            while !s.stop.load(Ordering::SeqCst) {
                match run(&s, &mut out, &mut known, &mut themes) {
                    Ok(End::Stop) => break,
                    Ok(End::Again) => std::thread::sleep(COPY_RETRY),
                    Err(e) => {
                        known = Known::default();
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
    shot: ShotState,
}

/// What is known about the cursor. Outlives a capture session, which ends with every new size.
#[derive(Default)]
struct Known {
    /// The last picture, with its key.
    picture: Option<(u64, CursorImage)>,
    /// It is a theme's, so it has the right hotspot. The desktop's comes later than the change.
    themed: bool,
    /// The desktop shows no cursor, because an app hides it or while typing.
    hidden: bool,
    /// `picture` and `hidden` are right, so the viewer can draw the cursor.
    sure: bool,
}

impl Known {
    fn is(&mut self, img: CursorImage, themed: bool) {
        *self = Known { picture: Some((image_key(&img), img)), themed, hidden: false, sure: true };
    }
}

/// A small capture's buffer as the desktop wants it (format, width, height, bytes per row), and
/// whether it worked.
#[derive(Default)]
struct ShotState {
    wants: Option<(wl_shm::Format, u32, u32, u32)>,
    done: Option<bool>,
}

/// What the `Finder` does next.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Nothing,
    /// Capture the cursor and compare it with the themes.
    With,
    /// It isn't there: capture the same place without the cursor, to see whether there is one.
    Without,
}

/// Finds the picture of a theme's cursor by looking at the screen.
struct Finder {
    manager: ZwlrScreencopyManagerV1,
    output: wl_output::WlOutput,
    /// Logical size of the display, and its scale.
    display: (f64, f64),
    scale: f64,
    /// How the cursor's picture may have been made, the likeliest first.
    made: Vec<Made>,
    look: Look,
    at: Instant,
    looks: u32,
    /// The last looks found nothing.
    unknown: bool,
    /// The cursor has changed since the look under way began.
    again: bool,
    /// The capture under way.
    frame: Option<(ZwlrScreencopyFrameV1, Option<ShmBuffer>)>,
    since: Instant,
    region: (i32, i32, i32, i32),
    /// Where the pointer has been since that began, logical: left, top, right, bottom.
    path: (i32, i32, i32, i32),
    with: Option<Shot>,
}

impl Finder {
    /// The cursor has changed to one whose picture is `size` large.
    fn changed(&mut self, size: (u32, u32), output: &str, known: &mut Known) {
        if self.made.first().is_none_or(|m| m.size != size) {
            self.made = made(size, self.scale, hyprland::cursor_drawn(output).unwrap_or(1.0));
            self.stop();
        }
        self.looks = 0;
        self.at = self.at.min(Instant::now() + LOOK_EVERY);
        // This one may be unknown too: the video is right while the looks go on.
        known.sure &= !self.unknown;
        // An animated cursor changes faster than a look takes: that one ends first.
        self.again = self.frame.is_some();
        if !self.again {
            self.look = Look::With;
        }
    }

    fn stop(&mut self) {
        self.look = Look::Nothing;
        if let Some((f, _)) = self.frame.take() {
            f.destroy();
        }
    }

    /// Time until there is something to do without an event.
    fn due(&self) -> Duration {
        match (self.look, &self.frame) {
            (Look::Nothing, _) => IDLE,
            (_, Some(_)) => (self.since + LOOK_LIMIT).saturating_duration_since(Instant::now()),
            _ => self.at.saturating_duration_since(Instant::now()),
        }
    }

    fn step(&mut self, state: &mut State, known: &mut Known, themes: &mut Themes, shm: &wl_shm::WlShm, qh: &QueueHandle<State>) -> Result<(), String> {
        if let (Look::With, Some(_), Some((x, y))) = (self.look, &self.frame, state.pos) {
            let p = self.path;
            self.path = (p.0.min(x), p.1.min(y), p.2.max(x), p.3.max(y));
        }
        if self.frame.is_some() && self.since.elapsed() >= LOOK_LIMIT {
            state.shot.done = Some(false);
        }
        if let Some(ok) = state.shot.done.take() {
            if let Some((f, buf)) = self.frame.take() {
                f.destroy();
                self.seen(buf.filter(|_| ok).and_then(|b| shot(&b)), known, themes);
                if std::mem::take(&mut self.again) {
                    self.look = Look::With;
                }
            }
        }
        if let (Some((f, slot @ None)), Some((format, w, h, stride))) = (&mut self.frame, state.shot.wants.take()) {
            if stride != w * 4 {
                return Err("the desktop's captures have an unknown layout".into());
            }
            let b = ShmBuffer::new(shm, qh, w, h, format)?;
            f.copy(&b.buffer);
            *slot = Some(b);
        }
        if let (true, Some(pos), None) = (self.due().is_zero(), state.pos, &self.frame) {
            if self.look == Look::With {
                self.region = self.around(pos);
                self.path = (pos.0, pos.1, pos.0, pos.1);
                self.at = Instant::now() + LOOK_EVERY;
            }
            let (x, y, w, h) = self.region;
            state.shot = ShotState::default();
            let f = self.manager.capture_output_region((self.look == Look::With) as i32, &self.output, x, y, w, h, qh, ());
            self.frame = Some((f, None));
            self.since = Instant::now();
        }
        Ok(())
    }

    /// The part of the display that has the cursor in it: x, y, width, height, logical.
    fn around(&self, (x, y): (i32, i32)) -> (i32, i32, i32, i32) {
        let half = self.made.iter().map(|m| m.size.0.max(m.size.1) as f64 * m.drawn / self.scale).fold(0.0, f64::max) + MARGIN;
        let part = |v: i32, max: f64| {
            let from = (v as f64 - half).clamp(0.0, max - 1.0).floor();
            (from as i32, ((v as f64 + half).clamp(from + 1.0, max) - from).floor() as i32)
        };
        let ((x, w), (y, h)) = (part(x, self.display.0), part(y, self.display.1));
        (x, y, w, h)
    }

    /// Where the cursor's hotspot is in the capture.
    fn expected(&self, near: i32) -> Area {
        let px = |v: i32, from: i32| ((v - from) as f64 * self.scale).round() as i32;
        let ((l, t, r, b), (x, y, ..)) = (self.path, self.region);
        Area { left: px(l, x) - near, top: px(t, y) - near, right: px(r, x) + near, bottom: px(b, y) + near }
    }

    /// A capture is done. None = it failed.
    fn seen(&mut self, shot: Option<Shot>, known: &mut Known, themes: &mut Themes) {
        match (self.look, shot) {
            (Look::With, Some(s)) => match themes.find(&self.made, &s, self.expected(NEAR)) {
                Some(img) => {
                    known.is(img, true);
                    self.unknown = false;
                    self.look = Look::Nothing;
                }
                // The pointer moved on: this says nothing about the cursor. If it was hidden until now,
                // the video has it meanwhile.
                None if left(self.path, self.region) => known.sure &= !known.hidden,
                None => {
                    self.with = Some(s);
                    self.look = Look::Without;
                    self.at = Instant::now();
                }
            },
            (Look::Without, Some(s)) if self.with.as_ref() == Some(&s) => {
                known.hidden = true;
                known.sure = true;
                self.look = Look::Nothing;
            }
            _ => {
                let at = self.expected(NEAR_SEARCH);
                if let Some(img) = self.with.take().and_then(|w| themes.search(&self.made, &w, at)) {
                    known.is(img, true);
                    self.unknown = false;
                    self.look = Look::Nothing;
                    return;
                }
                self.look = Look::With;
                self.looks += 1;
                if self.looks >= LOOKS {
                    known.sure = false;
                    self.unknown = true;
                    self.at = Instant::now() + LOOK_AGAIN;
                }
            }
        }
    }
}

/// Whether a pointer on `path` (left, top, right, bottom) was outside `region` (x, y, width, height).
fn left(path: (i32, i32, i32, i32), (x, y, w, h): (i32, i32, i32, i32)) -> bool {
    path.0 < x || path.1 < y || path.2 >= x + w || path.3 >= y + h
}

/// The desktop's own cursors are made for the largest scale of all displays, rounded up (`drawn` makes
/// up for that), and so are those of most apps that draw theirs from the same theme. X11 apps use the
/// plain size, which may be enlarged.
fn made(size: (u32, u32), scale: f64, drawn: f64) -> Vec<Made> {
    let up = ((scale / drawn).round() as u32).max(1);
    let plain = (size.0 / up, size.1 / up);
    let mut all = vec![Made { size, drawn }];
    for m in [Made { size: plain, drawn: 1.0 }, Made { size: plain, drawn: scale }] {
        if !all.contains(&m) {
            all.push(m);
        }
    }
    all
}

/// The pixels of a small capture. None = a format this doesn't read.
fn shot(b: &ShmBuffer) -> Option<Shot> {
    use wl_shm::Format as F;
    let (deep, swap) = match b.format {
        F::Xrgb8888 | F::Argb8888 => (false, false),
        F::Xbgr8888 | F::Abgr8888 => (false, true),
        F::Xrgb2101010 | F::Argb2101010 => (true, false),
        F::Xbgr2101010 | F::Abgr2101010 => (true, true),
        _ => return None,
    };
    let bgr = b
        .pixels()
        .chunks_exact(4)
        .map(|p| {
            let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            let c = if deep { [v >> 2, v >> 12, v >> 22].map(|c| c as u8) } else { [p[0], p[1], p[2]] };
            if swap { [c[2], c[1], c[0]] } else { c }
        })
        .collect();
    Some(Shot { w: b.width as i32, h: b.height as i32, bgr })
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
impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
    fn event(s: &mut Self, _: &ZwlrScreencopyFrameV1, ev: zwlr_screencopy_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_screencopy_frame_v1::Event;
        match ev {
            Event::Buffer { format: WEnum::Value(f), width, height, stride } => s.shot.wants = Some((f, width, height, stride)),
            Event::Ready { .. } => s.shot.done = Some(true),
            Event::Failed => s.shot.done = Some(false),
            _ => {}
        }
    }
}
delegate_noop!(State: ZwlrScreencopyManagerV1);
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
    /// Start again right away with a new capture session, perhaps on another display.
    Again,
}

/// Runs until the session stops, or the desktop's side fails (Err).
fn run(shared: &Arc<Shared>, out: &mut CursorOut, known: &mut Known, themes: &mut Themes) -> Result<End, String> {
    let display = shared.output.lock().unwrap().name.clone();
    // Goes last, after the connection.
    let uses = {
        let shared = shared.clone();
        match USES.begin(Some(&display), move || shared.wake.wake()) {
            Ok(u) => u,
            Err(_) => return Ok(End::Again),
        }
    };
    let s = Setup::new(Some(&display))?;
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
    if !s.seat_has()?.contains(wl_seat::Capability::Pointer) {
        // Until the session's own virtual mouse is there.
        return Err("this computer has no mouse yet".into());
    }
    let pointer = seat.get_pointer(&qh, ());
    let source = sources.create_source(&s.output.proxy, &qh, ());
    let cursor = manager.create_pointer_cursor_session(&source, &pointer, &qh, ());
    let session = cursor.get_capture_session(&qh, ());
    source.destroy();
    let scale = s.output.scale() as f64;
    let size = s.output.info().rect;
    let mut finder = s.globals.bind(&qh, 1..=1, ()).ok().filter(|_| on_hyprland).map(|manager| Finder {
        manager,
        output: s.output.proxy.clone(),
        display: (size.right as f64 / scale, size.bottom as f64 / scale),
        scale,
        made: Vec::new(),
        look: Look::Nothing,
        at: Instant::now(),
        looks: 0,
        unknown: false,
        again: false,
        frame: None,
        since: Instant::now(),
        region: (0, 0, 1, 1),
        path: (0, 0, 0, 0),
        with: None,
    });

    let mut state = State::default();
    let mut buf: Option<ShmBuffer> = None;
    let mut pending: Option<ExtImageCopyCaptureFrameV1> = None;
    let mut blank = false;
    let mut failures = 0;
    let mut retry_at: Option<Instant> = None;
    let mut drawn: Option<(bool, Instant)> = None;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return Ok(End::Stop);
        }
        if shared.output.lock().unwrap().name != display || uses.as_ref().is_some_and(Use::over) {
            // Its cursor can have another size.
            *known = Known::default();
            shared.mode.viewer_can.store(false, Ordering::SeqCst);
            return Ok(End::Again);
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
                    match (to_image(b, state.hotspot).filter(|_| !blank), &mut finder) {
                        (Some(img), f) => {
                            known.is(img, false);
                            f.iter_mut().for_each(Finder::stop);
                        }
                        (None, Some(f)) if !blank => f.changed((b.width, b.height), &s.output.name, known),
                        // Blank although the desktop does deliver pictures: a hidden cursor.
                        (None, _) => known.hidden = true,
                    }
                }
                // Hyprland does this to a session that began while the cursor was hidden.
                (Outcome::Stopped, _) => return Ok(End::Again),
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
        if let (Some((key, img)), false) = (&mut known.picture, known.themed) {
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
        let painted = drawn.is_some_and(|d| d.0);
        if let Some(f) = finder.as_mut().filter(|_| state.inside && !painted) {
            f.step(&mut state, known, themes, &shm, &qh)?;
        }
        let viewer_can = known.sure && !painted;
        shared.mode.viewer_can.store(viewer_can, Ordering::SeqCst);
        // Until the capture has followed, look again soon.
        let in_video = shared.mode.in_video.load(Ordering::SeqCst);
        let showing = state.inside && !known.hidden && viewer_can && !in_video;
        match send(out, &state, showing, &known.picture, rect, pos_scale, f32::from_bits(shared.scale.load(Ordering::SeqCst)), hold.is_zero()) {
            Ok(()) => {}
            Err(Gone) => return Ok(End::Stop),
        }
        let hold = match (hold.is_zero(), viewer_can == in_video) {
            (false, _) => hold,
            (true, true) => MODE_CHECK,
            (true, false) => IDLE,
        };
        let until_retry = retry_at.map_or(IDLE, |t| t.saturating_duration_since(Instant::now()));
        let look = finder.as_ref().filter(|_| state.inside && !painted).map_or(IDLE, Finder::due);
        wait(&mut q, &mut state, hold.min(until_retry).min(look), Some(&shared.wake))?;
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

pub fn clamp_hotspot((x, y): (i32, i32), w: u32, h: u32) -> (u32, u32) {
    ((x.max(0) as u32).min(w - 1), (y.max(0) as u32).min(h - 1))
}

/// The captured cursor as BGRA with straight alpha. None = nothing to see (a hidden cursor).
fn to_image(b: &ShmBuffer, hotspot: (i32, i32)) -> Option<CursorImage> {
    let bgra = straight_bgra(b.pixels(), b.format)?;
    let (hot_x, hot_y) = clamp_hotspot(hotspot, b.width, b.height);
    Some(CursorImage { w: b.width, h: b.height, hot_x, hot_y, bgra })
}

/// Wayland's buffers have premultiplied alpha; the wire has straight alpha.
pub fn straight_bgra(px: &[u8], format: wl_shm::Format) -> Option<Vec<u8>> {
    let swap = match format {
        wl_shm::Format::Argb8888 => false,
        wl_shm::Format::Abgr8888 => true,
        _ => return None,
    };
    let mut out = straight(px);
    if swap {
        out.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    }
    px.chunks_exact(4).any(|p| p[3] != 0).then_some(out)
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
    fn sizes_to_expect() {
        let m = |side, drawn| Made { size: (side, side), drawn };
        assert_eq!(made((24, 24), 1.0, 1.0), [m(24, 1.0)]);
        assert_eq!(made((48, 48), 1.5, 0.75), [m(48, 0.75), m(24, 1.0), m(24, 1.5)]);
        assert_eq!(made((48, 48), 1.0, 0.5), [m(48, 0.5), m(24, 1.0)], "next to a display at 150%");
    }

    #[test]
    fn a_pointer_that_left_the_capture() {
        let region = (100, 50, 96, 96);
        assert!(!left((100, 50, 195, 145), region));
        for path in [(99, 60, 120, 60), (120, 49, 120, 60), (120, 60, 196, 60), (120, 60, 120, 146)] {
            assert!(left(path, region), "{path:?}");
        }
    }

    #[test]
    fn hotspot_stays_inside() {
        assert_eq!(clamp_hotspot((-3, 40), 24, 24), (0, 23));
    }
}

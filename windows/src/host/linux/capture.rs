//! Screen capture with `ext-image-copy-capture-v1`: the desktop copies a display (or the cursor's
//! picture) into our buffers and says when it is done.
//!
//! A capture that is asked for completes when the picture changed since the last one, so one is
//! always pending while the last finished picture is being encoded, and an idle desktop costs
//! nothing. Shared memory only, for now; dmabuf comes with the GPU encoders.

use super::fit::OUTPUT;
use super::uses::{Use, USES};
use super::{Activity, CursorMode, Source};
use super::wl::{monotonic_us, wait, wait_until, Output, Setup, ShmBuffer};
use crate::host::session::OutputInfo;
use crate::util::now_us;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{wl_buffer, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    zwlr_output_power_v1::{self, ZwlrOutputPowerV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};

/// How long the desktop may take to describe a new capture session.
pub const SETUP: Duration = Duration::from_secs(3);

/// 4-byte formats the converter reads, best first.
const FORMATS: [wl_shm::Format; 8] = [
    wl_shm::Format::Xrgb8888,
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xbgr8888,
    wl_shm::Format::Abgr8888,
    wl_shm::Format::Xrgb2101010,
    wl_shm::Format::Argb2101010,
    wl_shm::Format::Xbgr2101010,
    wl_shm::Format::Abgr2101010,
];

/// What a capture session wants its buffers to be. Sent as a group that ends with `done`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Constraints {
    pub size: (u32, u32),
    pub formats: Vec<wl_shm::Format>,
}

impl Constraints {
    pub fn format(&self) -> Option<wl_shm::Format> {
        FORMATS.into_iter().find(|f| self.formats.contains(f))
    }
}

/// A session's constraints as they arrive: used by the display's session and the cursor's.
#[derive(Default)]
pub struct SessionState {
    pending: Constraints,
    /// The last complete group.
    pub current: Option<Constraints>,
    pub stopped: bool,
}

impl SessionState {
    pub fn event(&mut self, ev: ext_image_copy_capture_session_v1::Event) {
        use ext_image_copy_capture_session_v1::Event;
        match ev {
            Event::BufferSize { width, height } => self.pending.size = (width, height),
            Event::ShmFormat { format: WEnum::Value(f) } => self.pending.formats.push(f),
            Event::Done => self.current = Some(std::mem::take(&mut self.pending)),
            Event::Stopped => self.stopped = true,
            _ => {}
        }
    }
}

/// How the pending capture ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ready,
    /// The buffer no longer fits: read the new constraints.
    Constraints,
    /// The session is over, although the desktop didn't say so.
    Stopped,
    Failed,
}

#[derive(Default)]
pub struct FrameState {
    pub outcome: Option<Outcome>,
    /// When the captured picture was presented (CLOCK_MONOTONIC, µs).
    presented_us: Option<u64>,
}

impl FrameState {
    pub fn event(&mut self, ev: ext_image_copy_capture_frame_v1::Event) {
        use ext_image_copy_capture_frame_v1::Event;
        match ev {
            Event::PresentationTime { tv_sec_hi, tv_sec_lo, tv_nsec } => {
                self.presented_us = Some((((tv_sec_hi as u64) << 32) | tv_sec_lo as u64).saturating_mul(1_000_000).saturating_add(tv_nsec as u64 / 1000));
            }
            Event::Ready => self.outcome = Some(Outcome::Ready),
            Event::Failed { reason: WEnum::Value(FailureReason::BufferConstraints) } => self.outcome = Some(Outcome::Constraints),
            Event::Failed { reason: WEnum::Value(FailureReason::Stopped) } => self.outcome = Some(Outcome::Stopped),
            Event::Failed { .. } => self.outcome = Some(Outcome::Failed),
            _ => {}
        }
    }
}

#[derive(Default)]
struct State {
    session: SessionState,
    frame: FrameState,
    /// The display is asleep: the desktop has no new pictures of it.
    asleep: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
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
impl Dispatch<ZwlrOutputPowerV1, ()> for State {
    fn event(s: &mut Self, _: &ZwlrOutputPowerV1, ev: zwlr_output_power_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_output_power_v1::Event::Mode { mode: WEnum::Value(m) } = ev {
            s.asleep = m == zwlr_output_power_v1::Mode::Off;
        }
    }
}
delegate_noop!(State: ZwlrOutputPowerManagerV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_buffer::WlBuffer);

fn options(paints: bool) -> Options {
    if paints {
        Options::PaintCursors
    } else {
        Options::empty()
    }
}

pub struct Capture {
    q: EventQueue<State>,
    state: State,
    session: ExtImageCopyCaptureSessionV1,
    output: Output,
    /// What the buffers were made for.
    made_for: Constraints,
    /// One holds the last finished picture (`front`), the desktop writes the next one to the other.
    bufs: [ShmBuffer; 2],
    front: Option<usize>,
    pending: Option<(ExtImageCopyCaptureFrameV1, usize)>,
    conn: Connection,
    manager: ExtImageCopyCaptureManagerV1,
    source: ExtImageCaptureSourceV1,
    cursor: Arc<CursorMode>,
    /// The session draws the cursor into the picture.
    paints: bool,
    /// None = this desktop doesn't let programs wake the display.
    power: Option<ZwlrOutputPowerV1>,
    active: Arc<Activity>,
    /// The last one here: everything above goes first.
    uses: Option<Use>,
}

impl Capture {
    pub fn new(display: Option<&str>, cursor: Arc<CursorMode>, active: Arc<Activity>) -> Result<Capture, String> {
        let uses = USES.begin(display, || ())?; // `acquire` looks often enough
        let Setup { conn, globals, output, .. } = Setup::new(display)?;
        let uses = uses.filter(|_| output.name == OUTPUT);
        let mut q = conn.new_event_queue::<State>();
        let qh = q.handle();
        let need = |e: wayland_client::globals::BindError| format!("this desktop has no screen capture for programs ({e})");
        let sources: ExtOutputImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(need)?;
        let manager: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(need)?;
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(need)?;
        let power = globals.bind::<ZwlrOutputPowerManagerV1, _, _>(&qh, 1..=1, ()).ok().map(|m| m.get_output_power(&output.proxy, &qh, ()));
        let source = sources.create_source(&output.proxy, &qh, ());
        let paints = !cursor.viewer_can.load(Ordering::SeqCst);
        let session = manager.create_session(&source, options(paints), &qh, ());
        let mut state = State::default();
        wait_until(&mut q, &mut state, SETUP, "screen capture", |s| s.session.current.is_some() || s.session.stopped)?;
        let c = state.session.current.clone().filter(|_| !state.session.stopped).ok_or("the desktop refused screen capture")?;
        let format = c.format().ok_or_else(|| format!("no usable picture format (offered: {:?})", c.formats))?;
        let buf = || ShmBuffer::new(&shm, &qh, c.size.0, c.size.1, format);
        let bufs = [buf()?, buf()?];
        Ok(Capture { q, state, session, output, made_for: c, bufs, front: None, pending: None, conn, manager, source, cursor, paints, power, active, uses })
    }

    /// The size, format or existence of the display changed: this capture is over.
    fn changed(&self) -> Option<String> {
        if self.state.session.stopped {
            return Some("the display is gone".into());
        }
        self.state.session.current.as_ref().filter(|c| **c != self.made_for).map(|c| format!("the display changed to {}x{}", c.size.0, c.size.1))
    }

    /// Starts a new session when the cursor moves into or out of the video. The buffers stay.
    fn follow_cursor_mode(&mut self) -> Result<(), String> {
        let paints = !self.cursor.viewer_can.load(Ordering::SeqCst);
        if paints == self.paints {
            return Ok(());
        }
        if paints {
            // Before the first picture with it: better no cursor for a moment than two.
            self.cursor.in_video.store(true, Ordering::SeqCst);
        }
        if let Some((f, _)) = self.pending.take() {
            f.destroy();
        }
        self.session.destroy();
        self.state = State { asleep: self.state.asleep, ..State::default() };
        self.paints = paints;
        self.session = self.manager.create_session(&self.source, options(paints), &self.q.handle(), ());
        wait_until(&mut self.q, &mut self.state, SETUP, "screen capture", |s| s.session.current.is_some() || s.session.stopped)
    }

    fn request(&mut self) {
        let i = self.front.map_or(0, |f| 1 - f);
        let b = &self.bufs[i];
        let f = self.session.create_frame(&self.q.handle(), ());
        f.attach_buffer(&b.buffer);
        f.damage_buffer(0, 0, b.width as i32, b.height as i32);
        f.capture();
        self.state.frame = FrameState::default();
        self.pending = Some((f, i));
    }

    /// Wakes the display when the viewer does something or has just come. A display that goes to
    /// sleep while nobody does anything stays asleep, as it would for someone in front of it.
    fn wake_display(&mut self) {
        if self.state.asleep && self.active.is_recent() {
            if let Some(p) = &self.power {
                crate::host::log("waking the display");
                p.set_mode(zwlr_output_power_v1::Mode::On);
                self.state.asleep = false;
            }
        }
    }
}

impl Source for Capture {
    fn name(&self) -> &str {
        &self.output.name
    }

    fn info(&self) -> OutputInfo {
        self.output.info()
    }

    fn format(&self) -> wl_shm::Format {
        self.bufs[0].format
    }

    fn size(&self) -> (u32, u32) {
        self.made_for.size
    }

    fn front(&self) -> Option<(&[u8], usize)> {
        self.front.map(|i| (self.bufs[i].pixels(), self.bufs[i].stride()))
    }

    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, String> {
        if self.uses.as_ref().is_some_and(Use::over) {
            return Err("the computer's own screen comes back".into());
        }
        let end = Instant::now() + timeout;
        self.follow_cursor_mode()?;
        self.wake_display();
        loop {
            if let Some(why) = self.changed() {
                return Err(why);
            }
            if self.pending.is_none() {
                self.request();
            }
            if let Some(outcome) = self.state.frame.outcome.take() {
                let Some((frame, i)) = self.pending.take() else { continue };
                frame.destroy();
                match outcome {
                    Outcome::Ready => {
                        let now = now_us();
                        let age = self.state.frame.presented_us.map_or(0, |t| monotonic_us().saturating_sub(t));
                        self.front = Some(i);
                        self.cursor.in_video.store(self.paints, Ordering::SeqCst);
                        self.request();
                        let _ = self.conn.flush();
                        // A time stamp that is seconds old isn't one (another clock).
                        return Ok(Some(if age < 1_000_000 { now.saturating_sub(age) } else { now }));
                    }
                    Outcome::Constraints => {
                        // The new constraints may already be here, or come next.
                        wait(&mut self.q, &mut self.state, Duration::from_millis(100), None)?;
                        return Err(self.changed().unwrap_or_else(|| "the display changed".into()));
                    }
                    Outcome::Stopped | Outcome::Failed => return Err("the desktop couldn't copy the picture".into()),
                }
            }
            let left = end.saturating_duration_since(Instant::now());
            wait(&mut self.q, &mut self.state, left, None)?;
            if left.is_zero() && self.state.frame.outcome.is_none() {
                return Ok(None);
            }
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some((f, _)) = self.pending.take() {
            f.destroy();
        }
        self.session.destroy();
        self.source.destroy();
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constraints_come_as_a_group() {
        use ext_image_copy_capture_session_v1::Event;
        let mut s = SessionState::default();
        s.event(Event::BufferSize { width: 10, height: 20 });
        s.event(Event::ShmFormat { format: WEnum::Value(wl_shm::Format::Abgr2101010) });
        s.event(Event::ShmFormat { format: WEnum::Value(wl_shm::Format::Xbgr8888) });
        assert_eq!(s.current, None);
        s.event(Event::Done);
        let c = s.current.clone().unwrap();
        assert_eq!((c.size, c.format()), ((10, 20), Some(wl_shm::Format::Xbgr8888)));
        // The next group starts empty.
        s.event(Event::BufferSize { width: 30, height: 40 });
        s.event(Event::Done);
        assert_eq!(s.current.unwrap(), Constraints { size: (30, 40), formats: vec![] });
    }

    #[test]
    fn presentation_time_is_64_bit_seconds() {
        use ext_image_copy_capture_frame_v1::Event;
        let mut f = FrameState::default();
        f.event(Event::PresentationTime { tv_sec_hi: 1, tv_sec_lo: 2, tv_nsec: 3_000 });
        assert_eq!(f.presented_us, Some(((1u64 << 32) + 2) * 1_000_000 + 3));
        f.event(Event::Failed { reason: WEnum::Value(FailureReason::BufferConstraints) });
        assert_eq!(f.outcome, Some(Outcome::Constraints));
    }
}

//! The Linux host's side of a session (docs/design/LINUX.md): screen and cursor capture through the
//! desktop's Wayland protocols, encoding through FFmpeg, and input through virtual devices.
//! Hyprland first (Omarchy); GNOME and KDE need the portals instead.

mod capture;
pub(crate) mod clipboard;
mod cursor;
mod displays;
mod encode;
pub(crate) mod files;
pub mod fit;
mod hyprland;
mod inject;
pub(crate) mod seat;
mod sound;
mod theme;
pub(crate) mod wl;

use super::screen::Screen;
use crate::lock::Lock;
use super::session::{EncodeParams, EncodedFrame, Fault, OutputInfo, Pipeline, Platform};
use crate::net::Sender;
use crate::protocol::{Codec, HostType, MacDisplay};
use crate::util::now_us;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Who shows the cursor: the video (the desktop draws it into the picture) or the viewer, never both.
/// The viewer's has less delay, but needs the cursor's picture, which Hyprland doesn't deliver
/// (`theme.rs` finds it). And when Hyprland draws the cursor itself, captures always contain it. So a
/// session starts with the cursor in the video, and changes over once the picture is known for sure.
pub struct CursorMode {
    /// The cursor task has what the viewer needs. Set by it, followed by the capture.
    viewer_can: AtomicBool,
    /// The captured pictures contain the cursor. Set by the capture.
    in_video: AtomicBool,
}

/// When the viewer last did something (`now_us`), connecting included: wakes a display that is asleep.
pub struct Activity(AtomicU64);

impl Activity {
    fn note(&self) {
        self.0.store(now_us(), Ordering::SeqCst);
    }

    fn is_recent(&self) -> bool {
        now_us().saturating_sub(self.0.load(Ordering::SeqCst)) < 2_000_000
    }
}

/// One session on this desktop.
pub struct Linux {
    cursor: Arc<CursorMode>,
    active: Arc<Activity>,
    displays: RefCell<displays::Displays>,
}

impl Linux {
    pub fn new() -> Linux {
        Linux {
            cursor: Arc::new(CursorMode { viewer_can: AtomicBool::new(false), in_video: AtomicBool::new(true) }),
            active: Arc::new(Activity(AtomicU64::new(now_us()))),
            displays: RefCell::default(),
        }
    }
}

impl Default for Linux {
    fn default() -> Linux {
        Linux::new()
    }
}

impl Platform for Linux {
    type Pipeline = SoftwarePipeline;
    type Input = inject::Injector;
    type Cursor = cursor::Cursor;
    type Clipboard = clipboard::Clipboard;
    type Sound = sound::Sound;
    const TYPE: HostType = HostType::Linux;

    fn hevc_available(&self) -> bool {
        false // software encoding is H.264 only: HEVC is too slow
    }

    fn displays(&self) -> Option<Vec<MacDisplay>> {
        Some(self.displays.borrow_mut().list())
    }

    fn device(&self, display: Option<u32>) -> Option<String> {
        self.displays.borrow().name(display?)
    }

    fn output(&self) -> Result<OutputInfo, String> {
        Ok(wl::Setup::new(None)?.output.info())
    }

    /// The desktop captures its lock screen like everything else and gives it the viewer's input.
    const LOCK_USABLE: bool = true;

    fn screen(&self) -> Screen {
        screen()
    }

    fn lock(&self) -> crate::lock::Ask {
        Box::new(lock)
    }

    fn files(&self) -> Option<Arc<dyn crate::host::files::FileDesk>> {
        Some(Arc::new(files::Desk))
    }

    fn pads(&self) -> Option<Arc<dyn crate::host::pads::PadDesk>> {
        seat::can_tell().then(|| Arc::new(crate::host::uinput::Pads(seat::is_ours)) as _)
    }

    fn pipeline(&self, display: Option<u32>) -> Result<SoftwarePipeline, String> {
        let displays = self.displays.borrow();
        let name = display.and_then(|id| displays.name(id));
        let capture = capture::Capture::new(name.as_deref(), self.cursor.clone(), self.active.clone())?;
        Ok(SoftwarePipeline { display: displays.id(&capture.output.name), capture, encoder: None })
    }

    fn input(&self, out: &OutputInfo) -> inject::Injector {
        inject::Injector::new(self.active.clone(), out)
    }

    fn cursor(&self, tx: Sender, out: &OutputInfo, scale: f32) -> Result<cursor::Cursor, String> {
        cursor::Cursor::start(tx, out, scale, self.cursor.clone())
    }

    fn clipboard(&self, sync: crate::host::clipboard::ClipSync) -> Result<Option<clipboard::Clipboard>, String> {
        clipboard::Clipboard::start(sync).map(Some)
    }

    fn sound(&self, out: crate::host::audio::AudioOut) -> Result<Option<sound::Sound>, String> {
        sound::Sound::start(out).map(Some)
    }
}

/// Whether this computer is locked, for what may be taken from it: its files and its clipboard. The one
/// place where a desktop answers that.
pub fn lock() -> Lock {
    lock_of(seat::shows_someone_else(), hyprland::is_here(), || hyprland::lock_answer().or_else(|_| hyprland::lock_answer()))
}

/// Hyprland can always tell, so its silence is no reason to give anything away. Other desktops can't.
fn lock_of(someone_else: bool, hyprland: bool, answer: impl FnOnce() -> Result<bool, &'static str>) -> Lock {
    if someone_else {
        return Lock::Locked;
    }
    if !hyprland {
        return Lock::Open;
    }
    match answer() {
        Ok(true) => Lock::Locked,
        Ok(false) => Lock::Open,
        Err(why) => Lock::Unknown(why),
    }
}

/// What this computer shows now.
fn screen() -> Screen {
    screen_of(seat::shows_someone_else(), hyprland::locked)
}

/// Without an answer about the lock (another desktop), it counts as not locked.
fn screen_of(someone_else: bool, locked: impl FnOnce() -> Option<bool>) -> Screen {
    if someone_else {
        Screen::OtherSession
    } else if locked() == Some(true) {
        Screen::Lock
    } else {
        Screen::Desktop
    }
}

/// Shared-memory capture and software encoding.
pub struct SoftwarePipeline {
    display: Option<u32>,
    capture: capture::Capture,
    encoder: Option<encode::Encoder>,
}

impl Pipeline for SoftwarePipeline {
    fn output(&self) -> OutputInfo {
        self.capture.output.info()
    }

    fn display(&self) -> Option<u32> {
        self.display
    }

    fn configure(&mut self, p: &EncodeParams) -> Result<(), Fault> {
        self.encoder = None;
        if p.codec != Codec::H264 {
            return Err(Fault::Encoder("software encoding is H.264 only".into()));
        }
        let e = encode::Encoder::new(self.capture.format(), self.capture.size(), p).map_err(Fault::Encoder)?;
        super::log(&format!("encoder: {} {}x{} at {} kbps, {} fps", e.name, p.width, p.height, p.kbps, p.fps));
        self.encoder = Some(e);
        Ok(())
    }

    fn set_bitrate(&mut self, kbps: u32) -> bool {
        self.encoder.as_mut().is_some_and(|e| e.set_bitrate(kbps))
    }

    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, Fault> {
        self.capture.acquire(timeout).map_err(Fault::Lost)
    }

    fn encode(&mut self, keyframe: bool, capture_us: u64, request_gen: u64, out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault> {
        let (Some(e), Some(b)) = (self.encoder.as_mut(), self.capture.front()) else { return Ok(None) };
        let start = Instant::now();
        out.extend(e.encode(b.pixels(), b.stride(), keyframe, capture_us, request_gen).map_err(failed)?);
        Ok(Some(start))
    }

    fn idle(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), Fault> {
        if let Some(e) = self.encoder.as_mut() {
            out.extend(e.collect().map_err(failed)?);
        }
        Ok(())
    }
}

fn failed(e: String) -> Fault {
    Fault::Encoder(format!("encoder failed ({e}); re-creating it"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_when_the_desktop_says_so_or_shows_someone_else() {
        for (someone_else, answer, locked) in [(false, Some(true), true), (false, Some(false), false), (false, None, false), (true, Some(false), true), (true, None, true)] {
            assert_eq!(screen_of(someone_else, || answer).locked(), locked, "{someone_else} {answer:?}");
        }
    }

    #[test]
    fn nothing_is_taken_while_hyprland_is_locked_or_silent() {
        for (someone_else, hyprland, answer, want) in [
            (true, false, Err("no"), Lock::Locked),
            (true, true, Ok(false), Lock::Locked),
            (false, false, Err("no"), Lock::Open),
            (false, true, Ok(false), Lock::Open),
            (false, true, Ok(true), Lock::Locked),
            (false, true, Err("no"), Lock::Unknown("no")),
        ] {
            assert_eq!(lock_of(someone_else, hyprland, || answer), want, "{someone_else} {hyprland} {answer:?}");
        }
        assert_eq!([Lock::Open, Lock::Locked, Lock::Unknown("no")].map(|l| l.is_locked("files")), [false, true, true]);
    }
}

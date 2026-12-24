//! The Linux host's side of a session (docs/design/LINUX.md): screen and cursor capture through the
//! desktop's Wayland protocols, encoding through FFmpeg, and input through virtual devices.
//! Hyprland first (Omarchy); GNOME and KDE have their own ways (docs/design/LINUX_DESKTOPS.md).

mod bus;
mod capture;
mod cast;
pub(crate) mod clipboard;
mod cursor;
mod desktop;
mod displays;
mod encode;
pub(crate) mod files;
mod gnome;
mod gnome_clipboard;
mod hyprland;
mod inject;
mod kde;
mod lock;
mod portal;
mod seat;
mod sound;
mod theme;
pub(crate) mod wl;

use super::screen::Screen;
use super::session::{CursorTask, EncodeParams, EncodedFrame, Fault, OutputInfo, Pipeline, Platform};
use crate::net::Sender;
use crate::protocol::{Codec, HostType, MacDisplay};
use crate::util::now_us;
use desktop::Way;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_shm;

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

/// The pictures of one display, however this desktop gives them.
pub trait Source {
    /// The desktop's name for the display.
    fn name(&self) -> &str;
    fn info(&self) -> OutputInfo;
    fn format(&self) -> wl_shm::Format;
    fn size(&self) -> (u32, u32);
    /// Waits up to `timeout` for a new picture and returns its capture time (`now_us` clock). Err = it
    /// is over: the display is gone or has changed.
    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, String>;
    /// The last picture and its bytes per row.
    fn front(&self) -> Option<(&[u8], usize)>;
}

/// One session on this desktop.
pub struct Linux {
    way: Result<Way, String>,
    lock: lock::Lock,
    /// The cursor of a PipeWire stream.
    feed: Arc<cast::CursorFeed>,
    gnome: Arc<gnome::Link>,
    portal: Arc<portal::Link>,
    cursor: Arc<CursorMode>,
    active: Arc<Activity>,
    displays: RefCell<displays::Displays>,
}

impl Linux {
    pub fn new() -> Linux {
        let way = desktop::way();
        Linux {
            lock: match way {
                Ok(Way::Gnome) => lock::Lock::new(lock::GNOME),
                Ok(Way::Kde) => lock::Lock::new(lock::KDE),
                _ => lock::Lock::default(),
            },
            way,
            feed: Arc::default(),
            gnome: Arc::default(),
            portal: Arc::default(),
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
    type Cursor = Cursor;
    type Clipboard = clipboard::Clipboard;
    type Sound = sound::Sound;
    const TYPE: HostType = HostType::Linux;

    fn hevc_available(&self) -> bool {
        false // software encoding is H.264 only: HEVC is too slow
    }

    fn displays(&self) -> Option<Vec<MacDisplay>> {
        // With the portal the person at the computer chose it.
        (self.way != Ok(Way::Portal)).then(|| self.displays.borrow_mut().list())
    }

    fn output(&self) -> Result<OutputInfo, String> {
        Ok(wl::Setup::new(None)?.output.info())
    }

    /// The desktop captures its lock screen like everything else and gives it the viewer's input. GNOME
    /// doesn't: it ends all sharing.
    fn lock_usable(&self) -> bool {
        self.way != Ok(Way::Gnome)
    }

    fn screen(&self) -> Screen {
        screen_of(seat::shows_someone_else(), || self.lock.locked().or_else(hyprland::locked))
    }

    fn files(&self) -> Option<Arc<dyn crate::host::files::FileDesk>> {
        Some(Arc::new(files::Desk))
    }

    fn pipeline(&self, display: Option<u32>) -> Result<SoftwarePipeline, String> {
        let displays = self.displays.borrow();
        let name = display.and_then(|id| displays.name(id));
        let (name, feed) = (name.as_deref(), self.feed.clone());
        let capture: Box<dyn Source> = match self.way.clone()? {
            Way::Protocols => Box::new(capture::Capture::new(name, self.cursor.clone(), self.active.clone())?),
            Way::Kde => Box::new(kde::Capture::new(name, feed)?),
            Way::Gnome => Box::new(gnome::Capture::new(name, self.gnome.clone(), feed, &self.lock, &self.active)?),
            Way::Portal => Box::new(portal::Capture::new(&self.portal, feed)?),
        };
        Ok(SoftwarePipeline { display: displays.id(capture.name()), capture, encoder: None })
    }

    fn input(&self, out: &OutputInfo) -> inject::Injector {
        let connect: inject::Connect = match self.way {
            Ok(Way::Kde) => Box::new(|display| Ok(Box::new(kde::Input::new(display)?))),
            Ok(Way::Gnome) => {
                let link = self.gnome.clone();
                Box::new(move |_| link.devices())
            }
            Ok(Way::Portal) => {
                let link = self.portal.clone();
                Box::new(move |_| link.devices())
            }
            // The capture says why there is no way.
            Err(_) => Box::new(|_| Err(String::new())),
            Ok(Way::Protocols) => Box::new(|display| Ok(Box::new(inject::Virtual::new(display)?))),
        };
        inject::Injector::new(self.active.clone(), out, connect)
    }

    fn cursor(&self, tx: Sender, out: &OutputInfo, scale: f32) -> Result<Cursor, String> {
        Ok(match self.way {
            Ok(Way::Protocols) => Cursor::Protocols(cursor::Cursor::start(tx, out, scale, self.cursor.clone())?),
            _ => Cursor::Stream(cast::Cursor::start(tx, out, scale, self.feed.clone())?),
        })
    }

    fn clipboard(&self, sync: crate::host::clipboard::ClipSync) -> Result<Option<clipboard::Clipboard>, String> {
        match self.way {
            Ok(Way::Gnome) => clipboard::Clipboard::start_on(sync, Box::new(|| Ok(Box::new(gnome_clipboard::Shell::new()?)))),
            _ => clipboard::Clipboard::start(sync),
        }
        .map(Some)
    }

    fn sound(&self, out: crate::host::audio::AudioOut) -> Result<Option<sound::Sound>, String> {
        sound::Sound::start(out).map(Some)
    }
}

pub enum Cursor {
    Protocols(cursor::Cursor),
    Stream(cast::Cursor),
}

impl CursorTask for Cursor {
    fn set_output(&self, out: &OutputInfo) {
        match self {
            Cursor::Protocols(c) => c.set_output(out),
            Cursor::Stream(c) => c.set_output(out),
        }
    }
    fn set_scale(&self, scale: f32) {
        match self {
            Cursor::Protocols(c) => c.set_scale(scale),
            Cursor::Stream(c) => c.set_scale(scale),
        }
    }
}

/// What this computer shows now, asked without a session.
fn screen() -> Screen {
    screen_of(seat::shows_someone_else(), || hyprland::locked().or_else(lock::locked_now))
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
    capture: Box<dyn Source>,
    encoder: Option<encode::Encoder>,
}

impl Pipeline for SoftwarePipeline {
    fn output(&self) -> OutputInfo {
        self.capture.info()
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
        let (Some(e), Some((pixels, stride))) = (self.encoder.as_mut(), self.capture.front()) else { return Ok(None) };
        let start = Instant::now();
        out.extend(e.encode(pixels, stride, keyframe, capture_us, request_gen).map_err(failed)?);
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
}

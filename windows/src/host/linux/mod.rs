//! The Linux host's side of a session (docs/design/LINUX.md): screen and cursor capture through the
//! desktop's Wayland protocols, encoding through FFmpeg, and input through virtual devices.
//! Hyprland first (Omarchy); GNOME and KDE have their own ways (docs/design/LINUX_DESKTOPS.md).

mod bus;
mod capture;
mod cast;
pub(crate) mod clipboard;
mod cursor;
pub(crate) mod curtain;
pub(crate) mod desktop;
mod displays;
pub(crate) mod encode;
pub(crate) mod files;
pub mod fit;
mod gnome;
pub(crate) mod gnome_clipboard;
mod hyprland;
mod inject;
mod kde;
pub(crate) mod lock;
pub(crate) mod microphone;
pub(crate) mod portal;
pub(crate) mod power;
pub(crate) mod seat;
mod sound;
pub(crate) mod stop;
mod theme;
mod uses;
pub(crate) mod wl;

use super::gate::{Allows, Gate};
use super::screen::Screen;
use super::session::{self, CursorTask, EncodeParams, EncodedFrame, Fault, More, OutputInfo, Pipeline, Platform};
use crate::lock::Lock;
use crate::net::Sender;
use crate::protocol::{Codec, HostType, MacDisplay};
use crate::util::now_us;
use desktop::Way;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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

#[derive(Default)]
pub struct Activity {
    /// When the viewer last did something (`now_us`), connecting included: wakes a display that is asleep.
    last: AtomicU64,
}

impl Activity {
    fn note(&self) {
        self.last.store(now_us(), Ordering::SeqCst);
    }

    fn is_recent(&self) -> bool {
        now_us().saturating_sub(self.last.load(Ordering::SeqCst)) < 2_000_000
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
    /// What the desktop said last about the lock. Until its first answer: locked.
    was_locked: Cell<bool>,
    /// No sound goes out: see `screen`.
    quiet: Arc<AtomicBool>,
    /// What `screen` said last is certain.
    certain: Cell<bool>,
}

impl Linux {
    pub fn new() -> Linux {
        Linux::init(true)
    }

    /// For a connection that is only for files: still knows whether the desktop is locked, without
    /// keeping GNOME from locking on idle.
    pub fn for_files() -> Linux {
        Linux::init(false)
    }

    fn init(stay_awake: bool) -> Linux {
        let way = desktop::way();
        Linux {
            lock: match way {
                Ok(Way::Gnome) if stay_awake => lock::Lock::new(lock::GNOME),
                Ok(Way::Gnome) => lock::Lock::watching(lock::GNOME),
                Ok(Way::Kde) => lock::Lock::new(lock::KDE),
                Ok(Way::Portal) => lock::Lock::of_any(),
                _ => lock::Lock::default(),
            },
            way,
            feed: Arc::default(),
            gnome: Arc::default(),
            portal: Arc::default(),
            cursor: Arc::new(CursorMode { viewer_can: AtomicBool::new(false), in_video: AtomicBool::new(true) }),
            active: Arc::new(Activity { last: AtomicU64::new(now_us()) }),
            displays: RefCell::default(),
            was_locked: Cell::new(true),
            quiet: Arc::default(),
            certain: Cell::default(),
        }
    }

    /// `lock`, for this session. With the portal nothing may be taken before somebody has allowed it.
    fn asks_lock(&self) -> Arc<dyn Fn() -> Lock + Send + Sync> {
        if self.way != Ok(Way::Portal) {
            return Arc::new(lock);
        }
        let (gate, own) = (self.gate(), Mutex::new(lock::Lock::of_any()));
        Arc::new(move || {
            if gate.allows() == Allows::Nothing {
                return Lock::Locked;
            }
            lock_of(seat::shows_someone_else(), || Some(own.lock().unwrap_or_else(|e| e.into_inner()).ask().ok_or(lock::SILENT)))
        })
    }
}

impl Drop for Linux {
    fn drop(&mut self) {
        self.portal.end();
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

    fn device(&self, display: Option<u32>) -> Option<String> {
        self.displays.borrow().name(display?)
    }

    fn output(&self) -> Result<OutputInfo, String> {
        Ok(wl::Setup::new(None)?.output.info())
    }

    fn gate(&self) -> Gate {
        if self.way != Ok(Way::Portal) {
            return Gate::default();
        }
        let link = self.portal.clone();
        Gate::new(move || link.allows())
    }

    /// The desktop captures its lock screen like everything else and gives it the viewer's input. GNOME
    /// doesn't: it ends all sharing.
    fn lock_usable(&self) -> bool {
        self.way != Ok(Way::Gnome) && !self.lock.hides()
    }

    fn screen(&self) -> Screen {
        let mut told = None;
        let can_tell = self.lock.can_tell() || hyprland::is_here();
        let shows = screen_of(seat::shows_someone_else(), can_tell, &self.was_locked, || {
            told = self.lock.locked().or_else(hyprland::locked);
            told
        });
        let quiet = match self.way {
            // Also when nobody can tell.
            Ok(Way::Portal) => shows.locked() || told.is_none(),
            // A locked GNOME shares nothing. It has no say in the sound, so that ends here.
            _ => shows.locked() && !self.lock_usable(),
        };
        self.quiet.store(quiet, Ordering::SeqCst);
        // Through the portal, only a screen saver that locks this desktop says that it isn't locked.
        let open = || (self.lock.can_tell() || self.way != Ok(Way::Portal)) && seat::is_ours();
        self.certain.set(certain(shows, told, open));
        shows
    }

    fn knows_screen(&self, _: Screen) -> bool {
        self.certain.get()
    }

    fn lock(&self) -> crate::lock::Ask {
        let ask = self.asks_lock();
        Box::new(move || ask())
    }

    fn files(&self) -> Option<Arc<dyn crate::host::files::FileDesk>> {
        Some(match self.way {
            Ok(Way::Portal) => Arc::new(files::Asking(self.asks_lock())),
            Ok(Way::Gnome) => Arc::new(files::Gnome(self.gnome.clone())),
            _ => Arc::new(files::Desk),
        })
    }

    fn pads(&self) -> Option<Arc<dyn crate::host::pads::PadDesk>> {
        // The portal's question is about mouse and keyboard only.
        (self.way != Ok(Way::Portal) && seat::can_tell()).then(|| Arc::new(crate::host::uinput::Pads(seat::is_ours)) as _)
    }

    fn pipeline(&self, display: Option<u32>) -> Result<SoftwarePipeline, String> {
        let displays = self.displays.borrow();
        let name = display.and_then(|id| displays.name(id));
        let (name, feed) = (name.as_deref(), self.feed.clone());
        let capture: Box<dyn Source> = match self.way.clone()? {
            Way::Protocols => Box::new(capture::Capture::new(name, self.cursor.clone(), self.active.clone())?),
            Way::Kde => Box::new(kde::Capture::new(name, Some(feed))?),
            Way::Gnome => Box::new(gnome::Capture::new(name, &self.gnome, Some(feed), &self.lock, &self.active)?),
            Way::Portal => Box::new(portal::Capture::new(&self.portal, feed)?),
        };
        Ok(SoftwarePipeline { display: displays.id(capture.name()), capture, encoder: None })
    }

    fn more(&self) -> Option<More> {
        // With the portal the person at the computer chose one display.
        self.way.as_ref().is_ok_and(|w| *w != Way::Portal).then_some(More { streams: 7, pixels_per_second: More::on_the_processor })
    }

    fn another(&self, display: u32) -> Option<session::Capture<SoftwarePipeline>> {
        let (way, active, gnome, lock) = (self.way.clone(), self.active.clone(), self.gnome.clone(), self.lock.again());
        Some(Box::new(move || {
            let mut displays = displays::Displays::default();
            displays.list();
            let name = displays.name(display).ok_or("the display is gone")?;
            // The desktop draws the cursor into these pictures.
            let capture: Box<dyn Source> = match way.clone()? {
                Way::Protocols => {
                    let cursor = Arc::new(CursorMode { viewer_can: AtomicBool::new(false), in_video: AtomicBool::new(true) });
                    Box::new(capture::Capture::new(Some(&name), cursor, active.clone())?)
                }
                Way::Kde => Box::new(kde::Capture::new(Some(&name), None)?),
                Way::Gnome => Box::new(gnome::Capture::new(Some(&name), &gnome, None, &lock, &active)?),
                Way::Portal => return Err("the desktop shares only one display".into()),
            };
            if capture.name() != name {
                return Err("the display is gone".into());
            }
            Ok(SoftwarePipeline { display: Some(display), capture, encoder: None })
        }))
    }

    fn input(&self, out: &OutputInfo) -> inject::Injector {
        let connect: inject::Connect = match self.way {
            Ok(Way::Kde) => Box::new(|display| Ok(Box::new(kde::Input::new(display)?))),
            Ok(Way::Gnome) => {
                let link = self.gnome.clone();
                Box::new(move |display| link.devices(display))
            }
            Ok(Way::Portal) => {
                let link = self.portal.clone();
                Box::new(move |_| link.devices())
            }
            // The capture says why there is no way.
            Err(_) => Box::new(|_| Err(String::new())),
            Ok(Way::Protocols) => Box::new(|display| Ok(Box::new(inject::Virtual::new(display)?))),
        };
        let contacts = match self.way {
            Ok(Way::Kde) => inject::Pointing::kde(),
            Ok(Way::Gnome) => inject::Pointing::gnome(),
            Ok(Way::Portal) => inject::Pointing::mouse_only(),
            _ => inject::Pointing::usual(),
        };
        let will_type: fn() -> bool = match self.way {
            Ok(Way::Gnome | Way::Portal) => || inject::KeycodeTyper::from_desktop().is_ok(),
            _ => || false,
        };
        inject::Injector::new(self.active.clone(), out, connect, will_type, contacts)
    }

    fn cursor(&self, tx: Sender, out: &OutputInfo, scale: f32) -> Result<Cursor, String> {
        Ok(match self.way {
            Ok(Way::Protocols) => Cursor::Protocols(cursor::Cursor::start(tx, out, scale, self.cursor.clone())?),
            _ => Cursor::Stream(cast::Cursor::start(tx, out, scale, self.feed.clone())?),
        })
    }

    fn clipboard(&self, sync: crate::host::clipboard::ClipSync) -> Result<Option<clipboard::Clipboard>, String> {
        match self.way {
            // Not while GNOME is locked or blank.
            Ok(Way::Gnome) => {
                let link = self.gnome.clone();
                let open = move || {
                    link.guarded()?;
                    Ok(Box::new(gnome_clipboard::Shell::new()?) as _)
                };
                clipboard::Clipboard::start_on(sync, Box::new(open), true)
            }
            _ => clipboard::Clipboard::start(sync),
        }
        .map(Some)
    }

    fn power(&self) -> Option<Arc<dyn crate::host::power::PowerDesk>> {
        Some(Arc::new(power::Desk(self.way.as_ref().ok().copied())))
    }

    fn sound(&self, out: crate::host::audio::AudioOut) -> Result<Option<sound::Sound>, String> {
        self.screen(); // sets `quiet`
        sound::Sound::start(out, self.quiet.clone()).map(Some)
    }

    fn microphone(&self) -> Option<crate::host::microphone::Open> {
        Some(microphone::open())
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

/// Whether this computer is locked, for what may be taken from it: its files and its clipboard. The one
/// place where a desktop answers that.
pub fn lock() -> Lock {
    lock_of(seat::shows_someone_else(), says_locked)
}

/// What the desktop itself says. None = it can't tell.
fn says_locked() -> Option<Result<bool, &'static str>> {
    match hyprland::is_here() {
        true => Some(hyprland::lock_answer().or_else(|_| hyprland::lock_answer())),
        false => lock::answer(),
    }
}

/// This desktop shows its clipboard to every program, so if that fails now, it will work again.
pub fn shows_clipboard() -> bool {
    hyprland::is_here() || lock::is_kde()
}

/// As `lock`, for the microphone of this computer (`viewer::microphone`): only while it is clear that nobody else is
/// at the screen, and on a desktop that says whether it is locked.
pub fn lock_for_microphone() -> Lock {
    clearly(seat::can_tell(), seat::is_ours(), says_locked)
}

fn clearly(can_tell: bool, ours: bool, answer: impl FnOnce() -> Option<Result<bool, &'static str>>) -> Lock {
    if !can_tell {
        return Lock::Unknown("systemd-logind can’t be asked who is at the screen");
    }
    if !ours {
        return Lock::Locked;
    }
    match answer() {
        None => Lock::Unknown("this desktop doesn’t say whether it is locked"),
        said => lock_of(false, || said),
    }
}

/// Hyprland, GNOME and KDE can always tell, so their silence is no reason to give anything away. Other
/// desktops can't: None.
fn lock_of(someone_else: bool, answer: impl FnOnce() -> Option<Result<bool, &'static str>>) -> Lock {
    if someone_else {
        return Lock::Locked;
    }
    match answer() {
        None | Some(Ok(false)) => Lock::Open,
        Some(Ok(true)) => Lock::Locked,
        Some(Err(why)) => Lock::Unknown(why),
    }
}

/// What this computer shows now. While a desktop that `can_tell` about its lock is silent (a busy computer),
/// nothing has changed. Others count as not locked until they say so.
fn screen_of(someone_else: bool, can_tell: bool, was_locked: &Cell<bool>, locked: impl FnOnce() -> Option<bool>) -> Screen {
    if someone_else {
        was_locked.set(true); // until it says something else afterwards
        return Screen::OtherSession;
    }
    was_locked.set(locked().unwrap_or(can_tell && was_locked.get()));
    if was_locked.get() {
        Screen::Lock
    } else {
        Screen::Desktop
    }
}

/// Whether it is certain that this computer shows that. `told`: what the desktop said of the lock just now.
/// `open`: "not locked" is an answer here.
fn certain(shows: Screen, told: Option<bool>, open: impl FnOnce() -> bool) -> bool {
    match told {
        Some(true) => true,
        Some(false) => open(),
        None => shows == Screen::OtherSession,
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
    fn a_microphone_needs_a_clear_answer() {
        let says = |a: Option<Result<bool, &'static str>>| clearly(true, true, || a);
        assert_eq!([says(Some(Ok(false))), says(Some(Ok(true)))], [Lock::Open, Lock::Locked]);
        assert!(matches!(says(None), Lock::Unknown(_)) && matches!(says(Some(Err("no"))), Lock::Unknown(_)));
        assert_eq!(clearly(true, false, || Some(Ok(false))), Lock::Locked);
        assert!(matches!(clearly(false, false, || Some(Ok(false))), Lock::Unknown(_)));
    }

    #[test]
    fn while_the_desktop_is_silent_the_lock_stays_as_it_was() {
        const SILENT: Option<bool> = None;
        // One session after the other: (someone else is at the screen, the desktop's answer, what it shows)
        for session in [
            vec![(false, SILENT, Screen::Lock), (false, SILENT, Screen::Lock), (false, Some(false), Screen::Desktop)],
            vec![(false, Some(true), Screen::Lock), (false, SILENT, Screen::Lock), (false, Some(false), Screen::Desktop)],
            vec![(false, Some(false), Screen::Desktop), (false, SILENT, Screen::Desktop), (false, Some(true), Screen::Lock)],
            vec![(false, Some(false), Screen::Desktop), (true, SILENT, Screen::OtherSession), (false, SILENT, Screen::Lock)],
        ] {
            let was_locked = Cell::new(true);
            for (i, (someone_else, answer, want)) in session.iter().enumerate() {
                assert_eq!(screen_of(*someone_else, true, &was_locked, || *answer), *want, "{i} of {session:?}");
            }
        }
    }

    #[test]
    fn a_desktop_that_cant_tell_counts_as_open() {
        let was_locked = Cell::new(true);
        for (someone_else, answer, want) in [(false, None, Screen::Desktop), (true, None, Screen::OtherSession), (false, None, Screen::Desktop), (false, Some(true), Screen::Lock), (false, None, Screen::Desktop)] {
            assert_eq!(screen_of(someone_else, false, &was_locked, || answer), want);
        }
    }

    #[test]
    fn certain_only_with_an_answer() {
        for (shows, told, open, want) in [
            (Screen::Desktop, Some(false), true, true),
            (Screen::Desktop, Some(false), false, false),
            (Screen::Desktop, None, true, false),
            (Screen::Lock, Some(true), false, true),
            (Screen::Lock, None, true, false),
            (Screen::OtherSession, None, false, true),
        ] {
            assert_eq!(certain(shows, told, || open), want, "{shows:?} {told:?} {open}");
        }
    }

    #[test]
    fn nothing_is_taken_while_the_desktop_is_locked_or_silent() {
        for (someone_else, answer, want) in [
            (true, None, Lock::Locked),
            (true, Some(Ok(false)), Lock::Locked),
            (false, None, Lock::Open),
            (false, Some(Ok(false)), Lock::Open),
            (false, Some(Ok(true)), Lock::Locked),
            (false, Some(Err("no")), Lock::Unknown("no")),
        ] {
            assert_eq!(lock_of(someone_else, || answer), want, "{someone_else} {answer:?}");
        }
        assert_eq!([Lock::Open, Lock::Locked, Lock::Unknown("no")].map(|l| l.is_locked("files")), [false, true, true]);
    }
}

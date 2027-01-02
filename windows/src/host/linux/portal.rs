//! The portals (`org.freedesktop.portal.RemoteDesktop` with `ScreenCast`): for desktops without a way
//! of their own. Somebody at the computer has to allow it, and picks the display. The desktop may
//! remember the answer: it gives a token for that, which works once and brings the next one.

use super::bus::{options, Bus};
use super::cast::{Cast, CursorFeed};
use super::inject::{Devices, KeycodeTyper, Scroll, NOTCH};
use super::wl::{Desktop, Output};
use super::{gnome, lock, stop, Source};
use crate::host::evdev::{button_to_evdev, hid_to_evdev};
use crate::host::gate::Allows;
use crate::host::log;
use crate::host::session::OutputInfo;
use crate::host::trust::config_dir;
use dbus::arg::{AppendAll, PropMap, RefArg, Variant};
use dbus::Path;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_shm;

const NAME: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
const CAST: &str = "org.freedesktop.portal.ScreenCast";
const SESSION: &str = "org.freedesktop.portal.Session";
/// Keyboard and pointer; a display; the cursor beside the picture; remember until it is revoked.
const DEVICES: u32 = 1 | 2;
const MONITOR: u32 = 1;
const CURSOR_METADATA: u32 = 4;
const REMEMBER: u32 = 2;

const STEP: Duration = Duration::from_secs(10);
/// For the person at the computer to answer.
const ANSWER: Duration = Duration::from_secs(120);
/// With a remembered answer it takes less than this.
const QUICK: Duration = Duration::from_millis(1500);

/// Whether the portal can do what Glide needs. (Asking starts it.)
pub fn usable(bus: &Bus) -> bool {
    let get = |interface, name| bus.get::<u32>(NAME, PATH, interface, name).unwrap_or(0);
    get(REMOTE, "AvailableDeviceTypes") & DEVICES == DEVICES && get(CAST, "AvailableSourceTypes") & MONITOR != 0 && get(CAST, "AvailableCursorModes") & CURSOR_METADATA != 0
}

/// What somebody allowed. Ends with this value.
struct Session {
    bus: Bus,
    path: Path<'static>,
    node: u32,
    /// The display in the units of the stream's positions, and where it is.
    size: Option<(i32, i32)>,
    at: Option<(i32, i32)>,
    ended: Arc<AtomicBool>,
    /// The portal itself is gone, and the session with it.
    gone: Arc<AtomicBool>,
    /// Mouse and keyboard too.
    control: bool,
    /// The desktop as it was, for `was_stopped`.
    displays: Option<Vec<OutputInfo>>,
    saw: Option<lock::Saw>,
}

fn displays() -> Option<Vec<OutputInfo>> {
    Desktop::open().ok().map(|(.., d)| d.outputs.iter().map(Output::info).collect())
}

impl Session {
    fn ask(cancel: Arc<Cancel>) -> Result<Session, String> {
        let bus = Bus::session()?;
        let mut a = Asking { answer: Arc::default(), count: 0, bus, cancel };
        a.listen()?;
        let path = a.request(REMOTE, "CreateSession", STEP, |o| (with(o, [("session_handle_token", Box::new(token("s")))]),))?;
        let path = path.get("session_handle").and_then(|v| v.0.as_str()).ok_or("the portal gave no session")?.to_string();
        let path = Path::new(path)?;
        let known = remembered();
        a.request(REMOTE, "SelectDevices", STEP, |o| {
            let mut o = with(o, [("types", Box::new(DEVICES)), ("persist_mode", Box::new(REMEMBER))]);
            if let Some(t) = &known {
                o.insert("restore_token".into(), Variant(Box::new(t.clone())));
            }
            (path.clone(), o)
        })?;
        let cursor = Box::new(CURSOR_METADATA);
        a.request(CAST, "SelectSources", STEP, |o| (path.clone(), with(o, [("types", Box::new(MONITOR)), ("multiple", Box::new(false)), ("cursor_mode", cursor)])))?;
        log("desktop: asking at this computer whether it may be controlled, unless that was allowed before");
        let started = a.request(REMOTE, "Start", ANSWER, |o| (path.clone(), "", o))?;
        if let Some(t) = started.get("restore_token").and_then(|v| v.0.as_str()) {
            remember(t);
        }
        let allowed = started.get("devices").and_then(|v| v.0.as_u64()).unwrap_or(0) as u32;
        let control = allowed & DEVICES == DEVICES;
        if !control {
            log("desktop: mouse and keyboard were not allowed at this computer: others can only watch");
        }
        let (node, size, at) = started.get("streams").and_then(|v| stream(&v.0)).ok_or("no display was chosen")?;
        let ended = Arc::new(AtomicBool::new(false));
        let e = ended.clone();
        a.bus.on(NAME, Some(&path), SESSION, "Closed", move |(): (), _| e.store(true, Ordering::SeqCst))?;
        let gone = Arc::new(AtomicBool::new(false));
        let g = gone.clone();
        const DBUS: &str = "org.freedesktop.DBus";
        a.bus.on(DBUS, None, DBUS, "NameOwnerChanged", move |(name, _, _): (String, String, String), _| {
            g.fetch_or(name == NAME, Ordering::SeqCst);
        })?;
        let saw = lock::Saw::new();
        a.bus.read()?;
        if !ended.load(Ordering::SeqCst) {
            saw.iter().for_each(lock::Saw::begin);
        }
        Ok(Session { bus: a.bus, path, node, size, at, ended, gone, control, displays: displays(), saw })
    }

    /// The desktop ended it, and not because it locked, went dark or got other displays: somebody at this
    /// computer wanted that.
    fn was_stopped(&self) -> bool {
        let dark = || self.saw.as_ref().is_some_and(lock::Saw::locked) || !matches!(lock::answer(), None | Some(Ok(false))) || gnome::shares(&self.bus) == Some(false);
        self.ended.load(Ordering::SeqCst) && self.bus.has(NAME) && self.displays.is_some() && self.displays == displays() && !dark()
    }

    fn check(&self) -> Result<(), String> {
        self.bus.read()?;
        if self.gone.load(Ordering::SeqCst) {
            return Err("the desktop's portal ended".into());
        }
        if self.ended.load(Ordering::SeqCst) { Err("the desktop ended the screen sharing".into()) } else { Ok(()) }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.bus.call::<()>(NAME, &self.path, SESSION, "Close", ());
    }
}

/// `a(ua{sv})`: the first stream's node, size and position.
fn stream(v: &dyn RefArg) -> Option<(u32, Option<(i32, i32)>, Option<(i32, i32)>)> {
    let mut all = v.as_iter()?;
    let mut first = all.next()?.as_iter()?;
    let node = u32::try_from(first.next()?.as_u64()?).ok()?;
    let (mut size, mut at) = (None, None);
    // A dictionary comes as keys and values in turn.
    let mut about = first.next()?.as_iter()?;
    while let (Some(k), Some(v)) = (about.next(), about.next()) {
        match k.as_str() {
            Some("size") => size = pair(v),
            Some("position") => at = pair(v),
            _ => {}
        }
    }
    Some((node, size, at))
}

/// `(ii)`, perhaps in a variant.
fn pair(v: &dyn RefArg) -> Option<(i32, i32)> {
    let numbers = |v: &dyn RefArg| -> Option<(i32, i32)> {
        let mut i = v.as_iter()?;
        let mut n = || i.next()?.as_i64().and_then(|n| i32::try_from(n).ok());
        Some((n()?, n()?))
    };
    numbers(v).or_else(|| numbers(v.as_iter()?.next()?))
}

type Answer = Arc<Mutex<Vec<(String, u32, PropMap)>>>;

/// Cancels an in-flight portal prompt (`org.freedesktop.portal.Request.Close`) if the viewer leaves
/// while the desktop is still asking.
#[derive(Default)]
struct Cancel {
    ended: AtomicBool,
    request: Mutex<Option<Path<'static>>>,
}

impl Cancel {
    fn set_request(&self, req: Path<'static>) -> bool {
        let mut slot = self.request.lock().unwrap_or_else(PoisonError::into_inner);
        if self.ended.load(Ordering::SeqCst) {
            return false;
        }
        *slot = Some(req);
        true
    }

    fn clear_request(&self) {
        *self.request.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Marks the prompt cancelled and returns any active portal request path to close.
    fn end(&self) -> Option<Path<'static>> {
        self.ended.store(true, Ordering::SeqCst);
        self.request.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

fn close_request(path: &Path<'static>) {
    if let Ok(bus) = Bus::session() {
        let _ = bus.call::<()>(NAME, path, "org.freedesktop.portal.Request", "Close", ());
    }
}

/// The portal answers a request with a signal of its own.
struct Asking {
    bus: Bus,
    answer: Answer,
    count: u32,
    cancel: Arc<Cancel>,
}

fn token(kind: &str) -> String {
    let r = crate::handshake::random32();
    format!("glide_{kind}{}", r[..8].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

fn with<const N: usize>(mut o: PropMap, more: [(&str, Box<dyn RefArg>); N]) -> PropMap {
    o.extend(options(more));
    o
}

impl Asking {
    fn listen(&self) -> Result<(), String> {
        let a = self.answer.clone();
        self.bus.on(NAME, None, "org.freedesktop.portal.Request", "Response", move |(code, results): (u32, PropMap), m| {
            a.lock().unwrap_or_else(PoisonError::into_inner).push((m.path().map(|p| p.to_string()).unwrap_or_default(), code, results));
        })
    }

    fn request<A: AppendAll>(&mut self, interface: &str, method: &str, limit: Duration, args: impl FnOnce(PropMap) -> A) -> Result<PropMap, String> {
        if self.cancel.ended.load(Ordering::SeqCst) {
            return Err("the session is over".into());
        }
        self.count += 1;
        let o = options([("handle_token", Box::new(token(&format!("r{}", self.count))))]);
        let (request,): (Path,) = self.bus.call(NAME, PATH, interface, method, args(o))?;
        if !self.cancel.set_request(request.clone()) {
            let _ = self.bus.call::<()>(NAME, &request, "org.freedesktop.portal.Request", "Close", ());
            return Err("the session is over".into());
        }
        let answer = self.answer.clone();
        let mine = || {
            let mut a = answer.lock().unwrap_or_else(PoisonError::into_inner);
            let i = a.iter().position(|(p, ..)| **p == *request)?;
            Some(a.swap_remove(i))
        };
        let res = self.bus.wait_for(limit, method, mine);
        self.cancel.clear_request();
        match res? {
            (_, 0, results) => Ok(results),
            (_, 1, _) => Err("somebody at this computer declined it".into()),
            _ => Err(format!("the desktop refused it ({method})")),
        }
    }
}

/// Nobody needs the permission any more (`glide host off`). Any program of this user could use it.
pub fn forget() {
    if let Some(f) = token_file() {
        let _ = std::fs::remove_file(f);
    }
}

fn token_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("portal-token"))
}

fn remembered() -> Option<String> {
    std::fs::read_to_string(token_file()?).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

fn remember(token: &str) {
    let Some(file) = token_file() else { return };
    let new = file.with_extension("new");
    let write = || -> std::io::Result<()> {
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?.write_all(token.as_bytes())?;
        std::fs::rename(&new, &file)
    };
    if let Err(e) = write() {
        log(&format!("desktop: the permission can't be remembered: {e}"));
    }
}

#[derive(Default)]
enum State {
    #[default]
    New,
    Asking(Arc<Cancel>),
    Allowed(Arc<Session>),
    /// Not asked again before the next connection.
    Refused(String),
}

/// What one viewer's session may do, once somebody allowed it.
#[derive(Default)]
pub struct Link(Mutex<State>, Condvar);

impl Link {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn session(self: &Arc<Self>) -> Result<Arc<Session>, String> {
        let mut st = self.state();
        let over = match &*st {
            State::Allowed(s) if s.check().is_err() => Some(s.clone()),
            _ => None,
        };
        if let Some(s) = over {
            *st = State::New;
            // Not while others wait for `allows` (including `Session::drop`'s D-Bus Close).
            drop(st);
            if s.was_stopped() {
                stop::stop();
            }
            drop(s);
            st = self.state();
        }
        stop::check()?;
        if let State::New = *st {
            let cancel = Arc::new(Cancel::default());
            *st = State::Asking(cancel.clone());
            let me = Arc::downgrade(self);
            let ask = move || {
                let r = Session::ask(cancel);
                if let Some(l) = me.upgrade() {
                    l.answered(r);
                }
            };
            std::thread::Builder::new().name("glide-portal".into()).spawn(ask).map_err(|e| format!("thread: {e}"))?;
        }
        let end = Instant::now() + QUICK;
        loop {
            match &*st {
                State::Allowed(s) => return Ok(s.clone()),
                State::Refused(e) => return Err(e.clone()),
                _ if Instant::now() >= end => return Err("waiting for somebody at this computer to allow it".into()),
                _ => st = self.1.wait_timeout(st, end.saturating_duration_since(Instant::now())).unwrap_or_else(PoisonError::into_inner).0,
            }
        }
    }

    /// An answer that comes after `end` counts for nothing: its session ends here.
    fn answered(&self, r: Result<Session, String>) {
        let mut st = self.state();
        if matches!(*st, State::Asking(_)) {
            *st = r.map_or_else(State::Refused, |s| State::Allowed(Arc::new(s)));
            self.1.notify_all();
        }
    }

    /// The viewer's session is over, and with it what was allowed. Others can still hold this then, like
    /// the clipboard for as long as the viewer's text is on it.
    pub fn end(&self) {
        let was = std::mem::replace(&mut *self.state(), State::Refused("the session is over".into()));
        self.1.notify_all();
        // Close any lingering portal permission dialog once the viewer has left.
        if let State::Asking(cancel) = &was {
            if let Some(req) = cancel.end() {
                close_request(&req);
            }
        }
        // Tells the portal: not while others wait for `allows`.
        drop(was);
    }

    /// The portal's PipeWire. `allows` reads the same connection to the bus on other threads, and would
    /// take the answer: it has to wait.
    fn pipewire(&self, s: &Session) -> Result<std::fs::File, String> {
        let _wait = self.state();
        s.bus.call(NAME, PATH, CAST, "OpenPipeWireRemote", (&s.path, PropMap::new())).map(|r: (std::fs::File,)| r.0)
    }

    /// For the session's `Gate`.
    pub fn allows(&self) -> Allows {
        match &*self.state() {
            State::Allowed(s) if s.check().is_ok() => if s.control { Allows::Everything } else { Allows::ToWatch },
            _ => Allows::Nothing,
        }
    }

    /// For the `Injector`. An empty error = not yet.
    pub fn devices(&self) -> Result<Box<dyn Devices>, String> {
        match &*self.state() {
            State::Allowed(s) => Ok(Box::new(Input { session: s.clone(), failed: None, scroll: Scroll::default(), typer: KeycodeTyper::from_desktop().ok() })),
            _ => Err(String::new()),
        }
    }
}

pub struct Capture {
    cast: Cast,
    session: Arc<Session>,
    output: Output,
}

impl Capture {
    pub fn new(link: &Arc<Link>, cursor: Arc<CursorFeed>) -> Result<Capture, String> {
        let session = link.session()?;
        let cast = Cast::start(session.node, Some(link.pipewire(&session)?.into()), cursor)?;
        let (_, _, _, d) = Desktop::open()?;
        let here = |o: &&Output| o.is_on() && session.at == Some(o.logical_pos);
        let output = d.outputs.iter().find(here).or_else(|| d.main()).ok_or("the desktop has no display")?.clone();
        Ok(Capture { cast, session, output })
    }
}

impl Source for Capture {
    fn name(&self) -> &str {
        &self.output.name
    }

    fn info(&self) -> OutputInfo {
        gnome::streamed(&self.output, self.cast.size)
    }

    fn format(&self) -> wl_shm::Format {
        self.cast.format
    }

    fn size(&self) -> (u32, u32) {
        self.cast.size
    }

    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, String> {
        self.session.check()?;
        self.cast.acquire(timeout)
    }

    fn front(&self) -> Option<(&[u8], usize)> {
        self.cast.front().map(|p| (&p.pixels[..], p.stride()))
    }
}

struct Input {
    session: Arc<Session>,
    failed: Option<String>,
    scroll: Scroll,
    typer: Option<KeycodeTyper>,
}

impl Input {
    fn tell(&mut self, method: &str, args: impl AppendAll) {
        if let Err(e) = self.session.bus.tell(NAME, &Path::from(PATH), REMOTE, method, args) {
            self.failed = Some(e);
        }
    }

    fn path(&self) -> Path<'static> {
        self.session.path.clone()
    }
}

impl Devices for Input {
    fn key(&mut self, usage: u16, down: bool) {
        if let Some(code) = hid_to_evdev(usage) {
            if let Some(t) = &mut self.typer {
                t.note_key(code, down);
            }
            self.tell("NotifyKeyboardKeycode", (self.path(), PropMap::new(), code as i32, down as u32));
        }
    }

    fn types_text(&self) -> bool {
        self.typer.is_some()
    }

    fn text(&mut self, text: &str) -> bool {
        let Some(mut typer) = self.typer.take() else { return false };
        let path = self.path();
        let complete = typer.type_text(text, None, |code, down| self.tell("NotifyKeyboardKeycode", (path.clone(), PropMap::new(), code as i32, down as u32)));
        self.typer = Some(typer);
        complete
    }

    fn motion(&mut self, x: f32, y: f32) {
        let Some((w, h)) = self.session.size else { return };
        let at = |v: f32, size: i32| (v.clamp(0.0, 1.0) as f64 * size as f64).min(size as f64 - 0.01).max(0.0);
        self.tell("NotifyPointerMotionAbsolute", (self.path(), PropMap::new(), self.session.node, at(x, w), at(y, h)));
    }

    fn button(&mut self, b: u8, down: bool) {
        if let Some(code) = button_to_evdev(b) {
            self.tell("NotifyPointerButton", (self.path(), PropMap::new(), code as i32, down as u32));
        }
    }

    /// Notches: up and right are positive on the wire, down and right here.
    fn wheel(&mut self, dx: f32, dy: f32) {
        let (dx, dy) = (dx as f64, -dy as f64);
        if dx.fract() == 0.0 && dy.fract() == 0.0 {
            for (axis, steps) in [(0u32, dy as i32), (1, dx as i32)].into_iter().filter(|a| a.1 != 0) {
                self.tell("NotifyPointerAxisDiscrete", (self.path(), PropMap::new(), axis, steps));
            }
        } else {
            self.tell("NotifyPointerAxis", (self.path(), PropMap::new(), dx * NOTCH, dy * NOTCH));
            self.scroll.moved(dx != 0.0, dy != 0.0);
        }
    }

    fn scroll_over_in(&self, now: Instant) -> Option<Duration> {
        self.scroll.over_in(now)
    }

    fn scroll_over(&mut self) {
        self.scroll = Scroll::default();
        self.tell("NotifyPointerAxis", (self.path(), options([("finish", Box::new(true))]), 0.0f64, 0.0f64));
    }

    fn flush(&mut self) -> Result<(), String> {
        if self.session.ended.load(Ordering::SeqCst) {
            return Err(String::new()); // the video says so
        }
        self.failed.take().map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_after_the_end_counts_for_nothing() {
        let l = Link::default();
        let cancel = Arc::new(Cancel::default());
        assert!(cancel.set_request(Path::new("/org/freedesktop/portal/desktop/request/1/r1").unwrap()));
        *l.state() = State::Asking(cancel.clone());
        l.end();
        l.answered(Err("declined".into()));
        assert!(cancel.ended.load(Ordering::SeqCst));
        assert!(!cancel.set_request(Path::new("/org/freedesktop/portal/desktop/request/1/r2").unwrap()));
        assert!(matches!(&*l.state(), State::Refused(e) if e == "the session is over"));
        assert_eq!(l.allows(), Allows::Nothing);
    }

    #[test]
    fn reads_the_chosen_display() {
        let about = options([("size", Box::new((2560i32, 1440i32))), ("position", Box::new((-1920i32, 0i32))), ("source_type", Box::new(1u32))]);
        let mut m = dbus::Message::new_signal("/a", "a.b", "c").unwrap().append1(vec![(42u32, about)]);
        m.set_serial(1);
        let v: Variant<Box<dyn RefArg>> = Variant(m.get1::<Vec<(u32, PropMap)>>().map(|v| Box::new(v) as Box<dyn RefArg>).unwrap());
        assert_eq!(stream(&v.0), Some((42, Some((2560, 1440)), Some((-1920, 0)))));
        assert_eq!(stream(&Vec::<u32>::new()), None);
    }
}

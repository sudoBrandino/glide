//! GNOME: Mutter's own screen sharing and input (`org.gnome.Mutter.ScreenCast` and `RemoteDesktop`),
//! which GNOME Remote Desktop uses too. Every program of the user may use them, without a question.
//!
//! One Mutter session carries the picture and the input. It ends when GNOME locks the screen, and
//! none can begin until it is unlocked.

use super::bus::{missing, options, Bus};
use super::cast::{Cast, CursorFeed};
use super::inject::{Devices, Fingers, Scroll, NOTCH};
use crate::pointer::{Contact, Phase};
use super::wl::{Output, Setup};
use super::{Activity, Source};
use crate::host::evdev::{button_to_evdev, hid_to_evdev};
use crate::host::input::PxRect;
use crate::host::session::OutputInfo;
use dbus::arg::PropMap;
use dbus::message::MatchRule;
use dbus::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use wayland_client::protocol::{wl_seat, wl_shm};

pub const REMOTE: &str = "org.gnome.Mutter.RemoteDesktop";
pub const REMOTE_PATH: &str = "/org/gnome/Mutter/RemoteDesktop";
pub const REMOTE_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";
const CAST: &str = "org.gnome.Mutter.ScreenCast";
const CAST_PATH: &str = "/org/gnome/Mutter/ScreenCast";
const CAST_SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const CAST_STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";
/// The stream tells where the cursor is and what it looks like, beside the picture.
const CURSOR_METADATA: u32 = 2;
const START: Duration = Duration::from_secs(5);
/// `NotifyPointerAxis`: the end of a scroll, and what scrolls.
const AXIS_FINISH: u32 = 1;
const AXIS_FINGER: u32 = 4;

/// Of Linux' input-event-codes.h: a key without a meaning.
const KEY_UNKNOWN: u32 = 240;

const INPUT_METHODS: [&str; 8] =
    ["Start", "Stop", "NotifyPointerMotionRelative", "NotifyKeyboardKeycode", "NotifyPointerButton", "NotifyPointerAxis", "NotifyPointerAxisDiscrete", "NotifyPointerMotionAbsolute"];

/// This GNOME's version, for messages.
pub fn version(bus: &Bus) -> String {
    bus.get::<String>("org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell", "ShellVersion").map_or("GNOME".into(), |v| format!("GNOME {v}"))
}

/// Whether Mutter offers what Glide needs. None = this isn't GNOME.
pub fn usable(bus: &Bus) -> Option<Result<(), String>> {
    if !bus.has(REMOTE) && !bus.has(CAST) {
        return None;
    }
    Some(try_out(bus).map_err(|e| format!("{} doesn't let Glide show and control the screen: {e}", version(bus))))
}

/// Its interfaces are no promise, so look at them instead of the version: what a session offers can
/// only be seen on one.
fn try_out(bus: &Bus) -> Result<(), String> {
    for (name, path) in [(REMOTE, REMOTE_PATH), (CAST, CAST_PATH)] {
        if missing(&bus.describe(name, path)?, name, &["CreateSession"]).is_some() {
            return Err(format!("{name} is missing"));
        }
    }
    // None while the screen is locked: then what is there has to do.
    let Ok((session,)) = bus.call::<(Path,)>(REMOTE, REMOTE_PATH, REMOTE, "CreateSession", ()) else { return Ok(()) };
    let input = bus.describe(REMOTE, &session)?;
    let id: String = bus.get(REMOTE, &session, REMOTE_SESSION, "SessionId")?;
    let (cast,): (Path,) = bus.call(CAST, CAST_PATH, CAST, "CreateSession", (options([("remote-desktop-session-id", Box::new(id))]),))?;
    let pictures = bus.describe(CAST, &cast)?;
    let _ = bus.call::<()>(REMOTE, &session, REMOTE_SESSION, "Stop", ());
    let gone = missing(&input, REMOTE_SESSION, &INPUT_METHODS).or_else(|| missing(&pictures, CAST_SESSION, &["RecordMonitor"]));
    gone.map_or(Ok(()), |m| Err(format!("{m} is missing")))
}

/// The connector of the main display. None = this isn't GNOME.
pub fn main_display() -> Option<String> {
    let bus = Bus::session().ok().filter(|b| b.has("org.gnome.Mutter.DisplayConfig"))?;
    type Id = (String, String, String, String);
    type Mode = (String, i32, i32, f64, f64, Vec<f64>, PropMap);
    type State = (u32, Vec<(Id, Vec<Mode>, PropMap)>, Vec<(i32, i32, f64, u32, bool, Vec<Id>, PropMap)>, PropMap);
    let s: State = bus.call("org.gnome.Mutter.DisplayConfig", "/org/gnome/Mutter/DisplayConfig", "org.gnome.Mutter.DisplayConfig", "GetCurrentState", ()).ok()?;
    s.2.into_iter().find(|l| l.4)?.5.into_iter().next().map(|id| id.0)
}

/// A running Mutter session.
struct Session {
    bus: Bus,
    path: Path<'static>,
    stream: Path<'static>,
    /// The display in the units of the stream's positions.
    size: (f64, f64),
    ended: Arc<AtomicBool>,
}

impl Session {
    /// Returns the session and the PipeWire node with the picture of display `name`.
    fn start(name: &str) -> Result<(Session, u32), String> {
        let bus = Bus::session()?;
        let (path,): (Path,) = bus.call(REMOTE, REMOTE_PATH, REMOTE, "CreateSession", ())?;
        let ended = Arc::new(AtomicBool::new(false));
        let e = ended.clone();
        bus.0
            .add_match(MatchRule::new_signal(REMOTE_SESSION, "Closed").with_path(path.clone()), move |(): (), _, _| {
                e.store(true, Ordering::SeqCst);
                true
            })
            .map_err(|e| e.to_string())?;
        let id: String = bus.get(REMOTE, &path, REMOTE_SESSION, "SessionId")?;
        let (cast,): (Path,) = bus.call(CAST, CAST_PATH, CAST, "CreateSession", (options([("remote-desktop-session-id", Box::new(id))]),))?;
        let (stream,): (Path,) = bus.call(CAST, &cast, CAST_SESSION, "RecordMonitor", (name, options([("cursor-mode", Box::new(CURSOR_METADATA))])))?;
        let node = Arc::new(Mutex::new(None::<u32>));
        let n = node.clone();
        bus.0
            .add_match(MatchRule::new_signal(CAST_STREAM, "PipeWireStreamAdded").with_path(stream.clone()), move |(id,): (u32,), _, _| {
                *n.lock().unwrap_or_else(PoisonError::into_inner) = Some(id);
                true
            })
            .map_err(|e| e.to_string())?;
        let about: PropMap = bus.get(CAST, &stream, CAST_STREAM, "Parameters")?;
        let size = dbus::arg::prop_cast::<(i32, i32)>(&about, "size").copied();
        bus.call::<()>(REMOTE, &path, REMOTE_SESSION, "Start", ())?;
        let node = bus.wait_for(START, "screen sharing", || *node.lock().unwrap_or_else(PoisonError::into_inner))?;
        let (w, h) = size.or_else(|| size_in(&about)).ok_or("GNOME doesn't say how large the display is")?;
        Ok((Session { bus, path, stream, size: (w as f64, h as f64), ended }, node))
    }

    fn check(&self) -> Result<(), String> {
        self.bus.read()?;
        if self.ended.load(Ordering::SeqCst) { Err("GNOME ended the screen sharing".into()) } else { Ok(()) }
    }

    fn tell(&self, method: &str, args: impl dbus::arg::AppendAll) -> Result<(), String> {
        self.bus.tell(REMOTE, &self.path, REMOTE_SESSION, method, args)
    }
}

/// `(ii)` arrives as a structure without a type of its own.
fn size_in(about: &PropMap) -> Option<(i32, i32)> {
    let mut v = about.get("size")?.0.as_iter()?;
    let mut n = || v.next()?.as_i64().and_then(|n| i32::try_from(n).ok());
    Some((n()?, n()?))
}

impl Drop for Session {
    fn drop(&mut self) {
        // The connection's end would do it too, a little later.
        let _ = self.bus.call::<()>(REMOTE, &self.path, REMOTE_SESSION, "Stop", ());
    }
}

/// The session that runs now: the pipeline starts it, the input uses it.
#[derive(Default)]
pub struct Link(Mutex<Option<Arc<Session>>>);

impl Link {
    fn set(&self, s: Option<Arc<Session>>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = s;
    }

    /// For the `Injector`. An empty error = not yet.
    pub fn devices(&self) -> Result<Box<dyn Devices>, String> {
        let s = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone().ok_or("")?;
        // A computer without a keyboard or mouse gets one with the first event, too late for programs to
        // see that event. So make it one that means nothing; nobody can see it.
        let has = Setup::new(None)?.seat_has()?;
        if !has.contains(wl_seat::Capability::Keyboard) {
            s.tell("NotifyKeyboardKeycode", (KEY_UNKNOWN, true))?;
            s.tell("NotifyKeyboardKeycode", (KEY_UNKNOWN, false))?;
        }
        if !has.contains(wl_seat::Capability::Pointer) {
            s.tell("NotifyPointerMotionRelative", (0.0f64, 0.0f64))?;
        }
        Ok(Box::new(Input { session: s, failed: None, scroll: Scroll::default(), at_top: true, fingers: Fingers::default(), touched: false }))
    }
}

pub struct Capture {
    // Dropped in this order: the stream before the session it comes from.
    cast: Cast,
    session: Arc<Session>,
    link: Arc<Link>,
    output: Output,
}

impl Capture {
    pub fn new(display: Option<&str>, link: Arc<Link>, cursor: Arc<CursorFeed>, lock: &super::lock::Lock, active: &Activity) -> Result<Capture, String> {
        if active.is_recent() {
            lock.wake();
        }
        let output = Setup::new(display)?.output;
        let (session, node) = Session::start(&output.name)?;
        let session = Arc::new(session);
        let cast = Cast::start(node, None, cursor)?;
        link.set(Some(session.clone()));
        Ok(Capture { cast, session, link, output })
    }
}

impl Source for Capture {
    fn name(&self) -> &str {
        &self.output.name
    }

    fn info(&self) -> OutputInfo {
        streamed(&self.output, self.cast.size)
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

impl Drop for Capture {
    fn drop(&mut self) {
        self.link.set(None);
    }
}

/// The display as its stream shows it: that can have another size than the display's mode.
pub fn streamed(o: &Output, size: (u32, u32)) -> OutputInfo {
    OutputInfo { rect: PxRect { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 }, ..o.info() }
}

/// Programs have heard of a new touchscreen by then.
const TOUCH_READY: Duration = Duration::from_millis(100);

/// A place on the stream. The far edge belongs to the next display.
fn within(v: f32, size: f64) -> f64 {
    (v.clamp(0.0, 1.0) as f64 * size).min(size - 0.01).max(0.0)
}

struct Input {
    session: Arc<Session>,
    failed: Option<String>,
    scroll: Scroll,
    /// The pointer is at the display's top edge, or may be.
    at_top: bool,
    fingers: Fingers,
    touched: bool,
}

impl Input {
    fn tell(&mut self, method: &str, args: impl dbus::arg::AppendAll) {
        if let Err(e) = self.session.tell(method, args) {
            self.failed = Some(e);
        }
    }
}

impl Devices for Input {
    fn key(&mut self, usage: u16, down: bool) {
        if let Some(code) = hid_to_evdev(usage) {
            self.tell("NotifyKeyboardKeycode", (code, down));
        }
    }

    fn motion(&mut self, x: f32, y: f32) {
        let (w, h) = self.session.size;
        let stream = self.session.stream.to_string();
        // GNOME holds a pointer that leaves the top edge at its corner, once (the overview opens
        // there). A jump from there would end at the edge.
        let held = std::mem::replace(&mut self.at_top, within(y, h) < 1.0);
        for _ in 0..1 + u8::from(held) {
            self.tell("NotifyPointerMotionAbsolute", (stream.as_str(), within(x, w), within(y, h)));
        }
    }

    fn button(&mut self, b: u8, down: bool) {
        if let Some(code) = button_to_evdev(b) {
            self.tell("NotifyPointerButton", (code as i32, down));
        }
    }

    /// Notches: up and right are positive on the wire, down and right here.
    fn wheel(&mut self, dx: f32, dy: f32) {
        let (dx, dy) = (dx as f64, -dy as f64);
        if dx.fract() == 0.0 && dy.fract() == 0.0 {
            for (axis, steps) in [(0u32, dy as i32), (1, dx as i32)].into_iter().filter(|a| a.1 != 0) {
                self.tell("NotifyPointerAxisDiscrete", (axis, steps));
            }
        } else {
            self.tell("NotifyPointerAxis", (dx * NOTCH, dy * NOTCH, AXIS_FINGER));
            self.scroll.moved(dx != 0.0, dy != 0.0);
        }
    }

    fn scroll_over_in(&self, now: Instant) -> Option<Duration> {
        self.scroll.over_in(now)
    }

    fn scroll_over(&mut self) {
        self.scroll = Scroll::default();
        self.tell("NotifyPointerAxis", (0.0f64, 0.0f64, AXIS_FINISH | AXIS_FINGER));
    }

    fn touch(&mut self, frame: &[Contact]) {
        if !std::mem::replace(&mut self.touched, true) && !Setup::new(None).and_then(|s| s.seat_has()).is_ok_and(|h| h.contains(wl_seat::Capability::Touch)) {
            // As in `Link::devices`, but only now: with a touchscreen GNOME may behave differently.
            self.tell("NotifyTouchUp", (0u32,));
            std::thread::sleep(TOUCH_READY);
        }
        let stream = self.session.stream.to_string();
        let (w, h) = self.session.size;
        for c in frame {
            let Some(n) = self.fingers.number(c) else { continue };
            let place = (stream.as_str(), n, within(c.x, w), within(c.y, h));
            match c.phase {
                Phase::Down => self.tell("NotifyTouchDown", place),
                Phase::Moved => self.tell("NotifyTouchMotion", place),
                // GNOME has no other way to end one.
                Phase::Up | Phase::Cancelled => self.tell("NotifyTouchUp", (n,)),
            }
        }
    }

    fn flush(&mut self) -> Result<(), String> {
        if self.session.ended.load(Ordering::SeqCst) {
            return Err(String::new()); // the video says so
        }
        self.failed.take().map_or(Ok(()), Err)
    }
}

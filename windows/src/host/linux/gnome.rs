//! GNOME: Mutter's own screen sharing and input (`org.gnome.Mutter.ScreenCast` and `RemoteDesktop`),
//! which GNOME Remote Desktop uses too. Every program of the user may use them, without a question.
//!
//! One Mutter session carries the input and the picture of every display that is shown. It ends when
//! GNOME locks the screen, and none can begin until it is unlocked.

use super::bus::{missing, options, Bus};
use super::cast::{Cast, CursorFeed};
use super::inject::{Devices, Fingers, KeycodeTyper, OnDisplay, Scroll, NOTCH};
use super::lock::Saw;
use crate::pointer::Phase;
use super::wl::{Output, Setup};
use super::{stop, Activity, Source};
use crate::host::evdev::{button_to_evdev, hid_to_evdev};
use crate::host::input::PxRect;
use crate::host::session::OutputInfo;
use dbus::arg::PropMap;
use dbus::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use wayland_client::protocol::{wl_seat, wl_shm};

pub const REMOTE: &str = "org.gnome.Mutter.RemoteDesktop";
pub const REMOTE_PATH: &str = "/org/gnome/Mutter/RemoteDesktop";
pub const REMOTE_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";
const CAST: &str = "org.gnome.Mutter.ScreenCast";
const CAST_PATH: &str = "/org/gnome/Mutter/ScreenCast";
const CAST_SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const CAST_STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";
/// No cursor at all.
const CURSOR_HIDDEN: u32 = 0;
/// The cursor is in the picture.
const CURSOR_EMBEDDED: u32 = 1;
/// The stream tells where the cursor is and what it looks like, beside the picture.
const CURSOR_METADATA: u32 = 2;
const DISPLAYS: &str = "org.gnome.Mutter.DisplayConfig";
const DISPLAYS_PATH: &str = "/org/gnome/Mutter/DisplayConfig";
const START: Duration = Duration::from_secs(5);
/// How long the first picture may take (`Capture::first`), and until it isn't asked for any more.
const FIRST: Duration = Duration::from_millis(150);
const FIRST_GIVE_UP: Duration = Duration::from_secs(5);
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
    let bus = Bus::session().ok().filter(|b| b.has(DISPLAYS))?;
    type Id = (String, String, String, String);
    type Mode = (String, i32, i32, f64, f64, Vec<f64>, PropMap);
    type State = (u32, Vec<(Id, Vec<Mode>, PropMap)>, Vec<(i32, i32, f64, u32, bool, Vec<Id>, PropMap)>, PropMap);
    let s: State = bus.call(DISPLAYS, DISPLAYS_PATH, DISPLAYS, "GetCurrentState", ()).ok()?;
    s.2.into_iter().find(|l| l.4)?.5.into_iter().next().map(|id| id.0)
}

/// A running Mutter session.
struct Session {
    bus: Bus,
    path: Path<'static>,
    cast: Path<'static>,
    /// The displays it shows now.
    streams: Mutex<Vec<Shown>>,
    ended: Arc<AtomicBool>,
    /// The displays were changed. The stream can stand still then, without an end (GNOME 50.1, after turning
    /// a display).
    moved: Arc<AtomicBool>,
}

#[derive(Clone)]
struct Shown {
    display: String,
    path: Path<'static>,
    /// The display in the units of the stream's positions.
    size: (f64, f64),
}

impl Session {
    /// It starts with the first `record`.
    fn new() -> Result<Session, String> {
        let bus = Bus::session()?;
        let (path,): (Path,) = bus.call(REMOTE, REMOTE_PATH, REMOTE, "CreateSession", ())?;
        let ended = Arc::new(AtomicBool::new(false));
        let e = ended.clone();
        bus.on(REMOTE, Some(&path), REMOTE_SESSION, "Closed", move |(): (), _| e.store(true, Ordering::SeqCst))?;
        let moved = Arc::new(AtomicBool::new(false));
        let m = moved.clone();
        bus.on(DISPLAYS, Some(DISPLAYS_PATH), DISPLAYS, "MonitorsChanged", move |(): (), _| m.store(true, Ordering::SeqCst))?;
        let id: String = bus.get(REMOTE, &path, REMOTE_SESSION, "SessionId")?;
        let (cast,): (Path,) = bus.call(CAST, CAST_PATH, CAST, "CreateSession", (options([("remote-desktop-session-id", Box::new(id))]),))?;
        Ok(Session { bus, path, cast, streams: Mutex::default(), ended, moved })
    }

    fn streams(&self) -> MutexGuard<'_, Vec<Shown>> {
        self.streams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the PipeWire node with the picture of a display, and its stream.
    fn record(&self, display: &str, cursor: u32) -> Result<(u32, Path<'static>), String> {
        stop::check()?;
        let (path, node) = record(&self.bus, &self.cast, display, cursor)?;
        let about: PropMap = self.bus.get(CAST, &path, CAST_STREAM, "Parameters")?;
        let size = dbus::arg::prop_cast::<(i32, i32)>(&about, "size").copied();
        let (w, h) = size.or_else(|| size_in(&about)).ok_or("GNOME doesn't say how large the display is")?;
        if self.streams().is_empty() {
            self.bus.call::<()>(REMOTE, &self.path, REMOTE_SESSION, "Start", ())?;
        } else {
            self.bus.call::<()>(CAST, &path, CAST_STREAM, "Start", ())?;
        }
        let node = self.node(&node).inspect_err(|_| {
            let _ = self.bus.call::<()>(CAST, &path, CAST_STREAM, "Stop", ());
        })?;
        self.streams().push(Shown { display: display.into(), path: path.clone(), size: (w as f64, h as f64) });
        Ok((node, path))
    }

    /// Waits for a stream's PipeWire node. Not after the session's end: `Link::check` has to look at once why it ended.
    fn node(&self, node: &OnceLock<u32>) -> Result<u32, String> {
        let there = || node.get().map(|n| Some(*n)).or_else(|| self.ended.load(Ordering::SeqCst).then_some(None));
        self.bus.wait_for(START, "screen sharing", there)?.ok_or("GNOME ended the screen sharing".into())
    }

    /// Called for every picture.
    fn check(&self) -> Result<(), String> {
        self.bus.read_if_free()?;
        if self.ended.load(Ordering::SeqCst) {
            Err("GNOME ended the screen sharing".into())
        } else if self.moved.load(Ordering::SeqCst) {
            Err("the displays changed".into())
        } else {
            Ok(())
        }
    }

    fn tell(&self, method: &str, args: impl dbus::arg::AppendAll) -> Result<(), String> {
        self.bus.tell(REMOTE, &self.path, REMOTE_SESSION, method, args)
    }
}

/// A new stream of display `name`, not started yet. Its PipeWire node comes with the start.
fn record(bus: &Bus, cast: &Path<'static>, name: &str, cursor: u32) -> Result<(Path<'static>, Arc<OnceLock<u32>>), String> {
    let (stream,): (Path,) = bus.call(CAST, cast, CAST_SESSION, "RecordMonitor", (name, options([("cursor-mode", Box::new(cursor))])))?;
    let node = Arc::new(OnceLock::new());
    let n = node.clone();
    bus.on(CAST, Some(&stream), CAST_STREAM, "PipeWireStreamAdded", move |(id,): (u32,), _| {
        n.get_or_init(|| id);
    })?;
    Ok((stream, node))
}

/// One more stream of a session that runs.
struct Extra {
    // Dropped before its stream ends.
    cast: Cast,
    _stream: Stream,
}

struct Stream(Arc<Session>, Path<'static>);

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.0.bus.call::<()>(CAST, &self.1, CAST_STREAM, "Stop", ());
    }
}

impl Extra {
    /// An ended session refuses it.
    fn start(session: &Arc<Session>, name: &str, cursor: u32) -> Result<Extra, String> {
        stop::check()?;
        session.check()?;
        let (path, node) = record(&session.bus, &session.cast, name, cursor)?;
        let stream = Stream(session.clone(), path);
        session.bus.call::<()>(CAST, &stream.1, CAST_STREAM, "Start", ())?;
        let node = session.node(&node)?;
        Ok(Extra { cast: Cast::start(node, None, Arc::default())?, _stream: stream })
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

/// A Mutter session without a picture, for as long as the viewer's. GNOME's "Stop Screen Sharing" ends all of
/// them. So do a lock and a dark screen, but GNOME says those too, and starts no new one then. A change
/// of the displays only ends the session with the picture.
struct Guard {
    bus: Bus,
    path: Path<'static>,
    ended: Arc<AtomicBool>,
    saw: Option<Saw>,
}

impl Guard {
    fn new() -> Result<Guard, String> {
        let bus = Bus::session()?;
        let (path,): (Path,) = bus.call(REMOTE, REMOTE_PATH, REMOTE, "CreateSession", ())?;
        let ended = Arc::new(AtomicBool::new(false));
        let e = ended.clone();
        bus.on(REMOTE, Some(&path), REMOTE_SESSION, "Closed", move |(): (), _| e.store(true, Ordering::SeqCst))?;
        bus.call::<()>(REMOTE, &path, REMOTE_SESSION, "Start", ())?;
        let g = Guard { bus, path, ended, saw: Saw::new() };
        if g.runs() {
            g.saw.iter().for_each(Saw::begin);
        }
        Ok(g)
    }

    fn runs(&self) -> bool {
        // With the answer everything has come that Mutter said before. It is an error if the session is gone.
        let there = self.bus.get::<String>(REMOTE, &self.path, REMOTE_SESSION, "SessionId").is_ok();
        let heard = self.bus.read().is_ok();
        there && heard && !self.ended.load(Ordering::SeqCst)
    }

    /// It doesn't run any more, and somebody wanted that.
    fn was_stopped(&self, lock: &super::lock::Lock) -> bool {
        // Not when the whole desktop went away.
        self.ended.load(Ordering::SeqCst) && shares(&self.bus) == Some(true) && !self.saw.as_ref().is_some_and(Saw::locked) && lock.locked() != Some(true)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.bus.call::<()>(REMOTE, &self.path, REMOTE_SESSION, "Stop", ());
    }
}

/// GNOME would start a session now: it doesn't while it is locked or dark. None = this isn't GNOME.
pub fn shares(bus: &Bus) -> Option<bool> {
    if !bus.has(REMOTE) {
        return None;
    }
    let made = bus.call::<(Path,)>(REMOTE, REMOTE_PATH, REMOTE, "CreateSession", ());
    Some(made.map(|(p,)| bus.call::<()>(REMOTE, &p, REMOTE_SESSION, "Stop", ())).is_ok())
}

/// The session that runs now: the first picture starts it, the others and the input use it.
#[derive(Default)]
pub struct Link(Mutex<Option<Arc<Session>>>, Mutex<Option<Guard>>);

impl Link {
    /// Held while a stream starts, which can take the desktop a moment. So the input asks `if_free`.
    fn now(&self) -> MutexGuard<'_, Option<Arc<Session>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session, if there is one and no stream is starting.
    fn if_free(&self) -> Option<Arc<Session>> {
        self.0.try_lock().ok()?.clone()
    }

    /// Notices that somebody stopped the sharing since the last picture.
    fn check(&self, lock: &super::lock::Lock) -> Result<(), String> {
        let mut g = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(old) = g.take_if(|g| !g.runs()) {
            if old.was_stopped(lock) {
                stop::stop();
            }
        }
        stop::check()
    }

    /// Before the first picture, so that no click on the button goes unnoticed. No picture without it.
    fn guard(&self) -> Result<(), String> {
        let mut g = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            *g = Some(Guard::new()?);
        }
        Ok(())
    }

    /// Before anything else is shared, which shows the button too. Err = also until `check` has seen why the
    /// last guard ended.
    pub fn guarded(&self) -> Result<(), String> {
        self.guard()?;
        let g = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if g.as_ref().is_some_and(Guard::runs) { Ok(()) } else { Err("GNOME ended the screen sharing".into()) }
    }

    fn record(self: &Arc<Self>, display: &str, cursor: u32) -> Result<(Recording, u32), String> {
        let mut now = self.now();
        let session = match now.take().filter(|s| s.check().is_ok()) {
            Some(s) => s,
            None => Arc::new(Session::new()?),
        };
        let r = session.record(display, cursor);
        if !session.streams().is_empty() {
            *now = Some(session.clone());
        }
        let (node, stream) = r?;
        drop(now);
        Ok((Recording { session, stream, link: self.clone() }, node))
    }

    /// For the `Injector`, whose main display is `display`. An empty error = not yet.
    pub fn devices(self: &Arc<Self>, display: &str) -> Result<Box<dyn Devices>, String> {
        let s = self.if_free().ok_or("")?;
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
        let typer = KeycodeTyper::from_desktop().ok();
        Ok(Box::new(Input { session: s, link: self.clone(), display: display.into(), failed: None, scroll: Scroll::default(), at_top: true, at: (String::new(), 0.5), fingers: Fingers::default(), touched: false, typer }))
    }
}

/// A display's part of a session. The last one ends it.
struct Recording {
    session: Arc<Session>,
    stream: Path<'static>,
    link: Arc<Link>,
}

impl Drop for Recording {
    fn drop(&mut self) {
        let mut now = self.link.now();
        let mut all = self.session.streams();
        all.retain(|s| s.path != self.stream);
        if !all.is_empty() {
            // The input needs both.
            drop((all, now));
            let _ = self.session.bus.call::<()>(CAST, &self.stream, CAST_STREAM, "Stop", ());
        } else if now.as_ref().is_some_and(|s| Arc::ptr_eq(s, &self.session)) {
            *now = None;
        }
    }
}

pub struct Capture {
    // Dropped in this order: the streams before the session they come from.
    cast: Cast,
    /// None = the first picture is here.
    waits: Option<First>,
    recording: Recording,
    output: Output,
}

/// A stream that tells about the cursor begins with that alone: on a still screen GNOME 50 sends no
/// picture until something changes. A stream without a cursor begins with one, so that is asked for it.
struct First {
    since: Instant,
    asked: bool,
    /// None = not asked yet, or in vain.
    other: Option<Extra>,
}

impl Capture {
    /// `cursor`: hears of the cursor. None = GNOME draws it into the picture.
    pub fn new(display: Option<&str>, link: &Arc<Link>, cursor: Option<Arc<CursorFeed>>, lock: &super::lock::Lock, active: &Activity) -> Result<Capture, String> {
        link.check(lock)?;
        if active.is_recent() {
            lock.wake();
        }
        link.guard()?;
        let output = Setup::new(display)?.output;
        let (recording, node) = link.record(&output.name, if cursor.is_some() { CURSOR_METADATA } else { CURSOR_EMBEDDED })?;
        // Between the two somebody can have ended only the first.
        link.check(lock)?;
        let waits = cursor.is_some().then(|| First { since: Instant::now(), asked: false, other: None });
        let cast = Cast::start(node, None, cursor.unwrap_or_default())?;
        Ok(Capture { cast, waits, recording, output })
    }

    /// While there was no picture yet.
    fn first(&mut self, w: &mut First) -> Option<u64> {
        if !w.asked && w.since.elapsed() >= FIRST {
            w.asked = true;
            let other = Extra::start(&self.recording.session, &self.output.name, CURSOR_HIDDEN);
            w.other = other.inspect_err(|e| crate::host::log(&format!("no first picture of {}: {e}", self.output.name))).ok();
        }
        match w.other.as_mut()?.cast.acquire(Duration::ZERO) {
            Ok(Some(us)) if self.cast.adopt(&mut w.other.as_mut()?.cast) => return Some(us),
            Ok(None) if w.since.elapsed() < FIRST_GIVE_UP => {}
            _ => w.other = None,
        }
        None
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
        self.recording.session.check()?;
        let Some(mut w) = self.waits.take() else { return self.cast.acquire(timeout) };
        let us = self.cast.acquire(timeout.min(Duration::from_millis(20)))?.or_else(|| self.first(&mut w));
        if us.is_none() {
            self.waits = Some(w);
        }
        Ok(us)
    }

    fn front(&self) -> Option<(&[u8], usize)> {
        self.cast.front().map(|p| (&p.pixels[..], p.stride()))
    }
}

/// The display as its stream shows it: that can have another size than the display's mode.
pub fn streamed(o: &Output, size: (u32, u32)) -> OutputInfo {
    OutputInfo { rect: PxRect { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 }, ..o.info() }
}

/// Programs have heard of a new touchscreen by then, unless they are very slow. Once per session.
const TOUCH_READY: Duration = Duration::from_millis(250);

/// A place on the stream. The far edge belongs to the next display.
fn within(v: f32, size: f64) -> f64 {
    (v.clamp(0.0, 1.0) as f64 * size).min(size - 0.01).max(0.0)
}

struct Input {
    session: Arc<Session>,
    link: Arc<Link>,
    /// The main one.
    display: String,
    failed: Option<String>,
    scroll: Scroll,
    /// The pointer is at a display's top edge, or may be.
    at_top: bool,
    /// The display the pointer is on, and where across it. Before the first move: the middle of the main one.
    at: (String, f32),
    fingers: Fingers,
    touched: bool,
    typer: Option<KeycodeTyper>,
}

impl Input {
    fn tell(&mut self, method: &str, args: impl dbus::arg::AppendAll) {
        if let Err(e) = self.session.tell(method, args) {
            self.failed = Some(e);
        }
    }

    /// A place on the stream of a display. None = it has none.
    fn place(&mut self, display: &str, x: f32, y: f32) -> Option<(Path<'static>, f64, f64)> {
        let stream = self.session.streams().iter().rfind(|s| s.display == display).cloned();
        if stream.is_none() && self.link.if_free().is_some_and(|s| !Arc::ptr_eq(&s, &self.session)) {
            // It is in a newer session: that one is taken then.
            self.failed = Some(String::new());
        }
        stream.map(|s| (s.path, within(x, s.size.0), within(y, s.size.1)))
    }

    fn point(&mut self, display: &str, x: f32, y: f32) {
        if self.at.0 != display {
            // At the main display's upper corners GNOME lets no pointer through to the next display (the
            // top bar's ends are easy to hit then), and a jump that crosses one there ends at the edge.
            // So it goes halfway down first, over, and up again; twice, for the edge below.
            let (from, across) = std::mem::replace(&mut self.at, (display.into(), x));
            let from = if from.is_empty() { self.display.clone() } else { from };
            for (d, x) in [(&*from, across), (&*from, across), (display, x), (display, x)] {
                if let Some((stream, x, y)) = self.place(d, x, 0.5) {
                    self.tell("NotifyPointerMotionAbsolute", (&*stream, x, y));
                }
            }
            self.failed = None; // the way there doesn't matter, and the display before may be gone
        }
        self.at.1 = x;
        let Some((stream, x, y)) = self.place(display, x, y) else { return };
        // GNOME holds a pointer that leaves the top edge at its corner, once (the overview opens
        // there). A jump from there would end at the edge.
        let held = std::mem::replace(&mut self.at_top, y < 1.0);
        for _ in 0..1 + u8::from(held) {
            self.tell("NotifyPointerMotionAbsolute", (&*stream, x, y));
        }
    }
}

impl Devices for Input {
    fn key(&mut self, usage: u16, down: bool) {
        if let Some(code) = hid_to_evdev(usage) {
            if let Some(t) = &mut self.typer {
                t.note_key(code, down);
            }
            self.tell("NotifyKeyboardKeycode", (code, down));
        }
    }

    fn types_text(&self) -> bool {
        self.typer.is_some()
    }

    fn text(&mut self, text: &str) -> bool {
        let Some(mut typer) = self.typer.take() else { return false };
        let complete = typer.type_text(text, None, |code, down| self.tell("NotifyKeyboardKeycode", (code, down)));
        self.typer = Some(typer);
        complete
    }

    fn motion(&mut self, x: f32, y: f32) {
        self.point(&self.display.clone(), x, y);
    }

    fn motion_on(&mut self, display: &str, _fresh: bool, x: f32, y: f32) {
        self.point(display, x, y);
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

    fn touch(&mut self, frame: &[OnDisplay]) {
        if !std::mem::replace(&mut self.touched, true) && !Setup::new(None).and_then(|s| s.seat_has()).is_ok_and(|h| h.contains(wl_seat::Capability::Touch)) {
            // As in `Link::devices`, but only now: with a touchscreen GNOME may behave differently.
            self.tell("NotifyTouchUp", (0u32,));
            std::thread::sleep(TOUCH_READY);
        }
        for (display, c) in frame {
            let Some(n) = self.fingers.number(c) else { continue };
            if c.phase.ends() {
                self.tell("NotifyTouchUp", (n,)); // GNOME has no other way to end one
            } else if let Some((stream, x, y)) = self.place(display, c.x, c.y) {
                self.tell(if c.phase == Phase::Down { "NotifyTouchDown" } else { "NotifyTouchMotion" }, (&*stream, n, x, y));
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

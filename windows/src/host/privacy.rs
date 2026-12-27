//! The privacy screen (docs/PROTOCOL.md §12.4), without anything platform-specific: when this
//! computer's own screens are black, and that only the viewer who asked for it gets the unlocked
//! desktop back. Everybody else, and every other end, finds the computer locked.
//!
//! It belongs to the host, not to a session: it outlives one for a moment, so that a short interruption
//! doesn't show the desktop. A second process ([`guard_main`]) locks the computer if this one dies, and
//! ends this one if it hangs while the screens are black. Without that process nothing is hidden.

use super::log;
use crate::power::{PRIVACY_ASKED, PRIVACY_ENDED_LOCALLY, PRIVACY_FAILED, PRIVACY_LOCKED, PRIVACY_NOT_ALLOWED, PRIVACY_NOT_LOCKED, PRIVACY_NO_GUARD, PRIVACY_TAKEN_BACK};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How long the screens stay black without a session, waiting for the same viewer.
pub const GRACE: Duration = Duration::from_secs(10);
/// The way out always works: if the computer isn't locked by then, the desktop is shown.
const LOCK_LIMIT: Duration = Duration::from_secs(5);
/// If it isn't locked after so long, it is tried again, in another way if there is one.
const LOCK_AGAIN: Duration = Duration::from_millis(1500);
/// From "locked" to a lock screen that hides the desktop, where the system doesn't tell ([`LockScreen::Unknown`]).
const LOCK_SHOWS: Duration = Duration::from_millis(1500);
const TICK: Duration = Duration::from_millis(100);
/// How often the second process hears that this one still works.
const BEAT: Duration = Duration::from_secs(1);
/// The first time it may take longer: until the screens are black, which can be more than ten seconds.
const FIRST: Duration = Duration::from_secs(20);
/// It hasn't heard that for so long: this one hangs.
const HUNG: Duration = Duration::from_secs(10);
/// The black has to be gone by then, or the second process ends the one that draws it.
const GONE: Duration = Duration::from_secs(3);
/// If even that didn't happen, this one ends itself: the second one may lock the computer first.
const GIVE_UP: Duration = Duration::from_secs(12);
/// After somebody at the computer took it back, no viewer can hide it for so long.
const LEFT_ALONE: Duration = Duration::from_secs(600);
/// A second process that lasted no longer than this isn't started again.
const GUARD_LASTS: Duration = Duration::from_secs(10);

/// Something that happened at the computer.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Somebody used the way out.
    TakenBack,
    /// The screens aren't all black any more.
    Broken(String),
}

/// What a system does for the privacy screen.
pub trait Curtain: Send {
    /// Makes every screen black, or none and says why.
    fn cover(&mut self) -> Result<(), String>;
    /// Only starts it: nothing here may wait for a window that hangs.
    fn uncover(&mut self);
    /// The black is really gone.
    fn gone(&mut self) -> bool;
    /// Asked ten times a second while it covers.
    fn event(&mut self) -> Option<Event>;
    /// Starts locking the computer. `again`: how often that was tried already without success; the
    /// second time on, in another way if there is one. Doesn't wait ([`in_background`]).
    fn lock(&mut self, again: u32);
    /// None: the system doesn't say, or not in time.
    fn locked(&mut self) -> Option<bool>;
    /// Asked once it is locked: a system can say that before it has drawn its lock screen.
    fn lock_screen(&mut self) -> LockScreen;
}

/// What of the lock screen is on the computer's screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockScreen {
    /// Nothing: the desktop still shows.
    NotYet,
    /// It is there and covers the desktop.
    Up,
    /// It fades in from a picture of the desktop. Count from the answer, not the start of a slow query.
    FadingUntil(Instant),
    /// The system doesn't tell.
    Unknown,
}

/// From the order to lock until the black may go.
#[derive(Clone, Copy, Default)]
struct Wait {
    /// Since when it is locked.
    locked: Option<Instant>,
    /// From then on, nothing of the desktop shows without the black.
    hides: Option<Instant>,
    /// The system tells what its lock screen does, so it also knows when somebody signed in.
    tells: bool,
}

impl Wait {
    /// True = the black may go. Also when it is unlocked again: somebody signed in, and must not end up in front of a
    /// black screen.
    fn over(&mut self, locked: Option<bool>, screen: impl FnOnce() -> LockScreen, now: Instant) -> bool {
        match locked {
            Some(true) => {
                let since = *self.locked.get_or_insert(now);
                if self.hides.is_none() {
                    let screen = screen();
                    self.tells = screen != LockScreen::Unknown;
                    self.hides = match screen {
                        LockScreen::NotYet => None,
                        LockScreen::Up => Some(now),
                        LockScreen::FadingUntil(end) => Some(end),
                        LockScreen::Unknown => Some(since + LOCK_SHOWS),
                    };
                }
            }
            Some(false) if self.tells => return true,
            // Maybe only a locker that ended before it had locked anything.
            Some(false) => *self = Wait::default(),
            // A busy desktop that doesn't answer isn't unlocked.
            None => {}
        }
        self.hides.is_some_and(|t| now >= t)
    }
}

/// Tells the viewer (`PrivacyState`). It must not wait for the network: Esc would have to wait as well.
pub type Tell = Arc<dyn Fn(bool, u8) + Send + Sync>;
/// The same for the host's organization, once when the screens go black and once when that is over, also
/// if the session ended before.
pub type Note = Arc<dyn Fn(bool, u8) + Send + Sync>;
type ViewerKey = [u8; 32];

struct Session {
    id: u64,
    tell: Tell,
    note: Option<Note>,
}

/// The second process, seen from here. Nothing in it waits.
trait Guard: Send {
    fn alive(&mut self) -> bool;
    /// The screens are black, and this process works.
    fn beat(&mut self);
    /// The black must be gone within [`GONE`].
    fn going(&mut self);
    /// Everything is over: it ends without locking.
    fn over(self: Box<Self>);
}
type StartGuard = Box<dyn Fn() -> Option<Box<dyn Guard>> + Send>;

enum State {
    Off,
    /// `alone`: since when no session has been there.
    On { viewer: ViewerKey, alone: Option<Instant> },
    /// Black until the lock screen is up. `reason` is for the viewer.
    Locking { since: Instant, tries: u32, reason: u8, wait: Wait },
    /// Locked, or allowed to be seen. Off once the black is really gone.
    Going { since: Instant, reason: u8 },
}

struct Machine {
    curtain: Box<dyn Curtain>,
    state: State,
    /// The session that runs now, if its viewer knows the privacy screen.
    session: Option<Session>,
    /// Of the sessions that had the screens black: the one that asked for it, and those in which its
    /// viewer came back.
    notes: Vec<Note>,
    /// When somebody at the computer last took it back.
    taken_back: Option<Instant>,
    start_guard: StartGuard,
    /// Since when it runs.
    guard: Option<(Box<dyn Guard>, Instant)>,
    beaten: Option<Instant>,
    /// Ends this process, and the black with it.
    die: fn(),
}

impl Machine {
    fn tell(&self, on: bool, reason: u8) {
        if let Some(s) = &self.session {
            (s.tell)(on, reason);
        }
    }

    fn note_black(&mut self) {
        if let Some(n) = self.session.as_ref().and_then(|s| s.note.clone()) {
            n(true, PRIVACY_ASKED);
            self.notes.push(n);
        }
    }

    /// What happened at the computer. That somebody takes it back is remembered here, whatever else ends
    /// the privacy screen in the same moment.
    fn event(&mut self, now: Instant) -> Option<Event> {
        let e = self.curtain.event();
        if e == Some(Event::TakenBack) {
            self.taken_back = Some(now);
        }
        e
    }

    fn keeps(&self) -> Keeps {
        Keeps { hides: !self.off(), taken_back: self.taken_back }
    }

    fn turn_on(&mut self, viewer: ViewerKey, now: Instant) {
        match self.state {
            // It knows that already, or its end is told.
            State::On { .. } | State::Locking { .. } | State::Going { .. } => return,
            State::Off => {}
        }
        if left_alone(self.taken_back, now) {
            log("privacy screen: refused: somebody at this computer took it back a short while ago");
            return self.tell(false, PRIVACY_TAKEN_BACK);
        }
        if self.curtain.locked() == Some(true) {
            return self.tell(false, PRIVACY_LOCKED);
        }
        // Before the desktop is hidden: from then on, dying must lock it.
        if !self.guard_again(now) {
            log("privacy screen: not possible: nothing would lock this computer if Glide crashed");
            return self.tell(false, PRIVACY_NO_GUARD);
        }
        match self.curtain.cover() {
            Ok(()) => {
                log("privacy screen: this computer's screens are black");
                self.state = State::On { viewer, alone: None };
                self.note_black();
                self.tell(true, PRIVACY_ASKED);
            }
            Err(e) => {
                log(&format!("privacy screen: not possible: {e}"));
                self.show(PRIVACY_FAILED, now);
            }
        }
    }

    fn guard_again(&mut self, now: Instant) -> bool {
        self.guard = (self.start_guard)().map(|g| (g, now));
        self.beaten = None;
        self.guard.is_some()
    }

    /// The second process is there, or is again. False: nothing would lock the computer any more.
    fn guarded(&mut self, now: Instant) -> bool {
        let lasted = match &mut self.guard {
            Some((g, since)) => {
                if g.alive() {
                    if self.beaten.is_none_or(|t| now.saturating_duration_since(t) >= BEAT) {
                        self.beaten = Some(now);
                        g.beat();
                    }
                    return true;
                }
                now.saturating_duration_since(*since) > GUARD_LASTS
            }
            None => return false,
        };
        log("privacy screen: the second process ended");
        self.guard = None;
        lasted && self.guard_again(now)
    }

    /// The viewer who asked for it wants the desktop back on the screens.
    fn turn_off(&mut self, now: Instant) {
        if let State::On { .. } = self.state {
            if self.event(now) == Some(Event::TakenBack) {
                return self.lock(PRIVACY_ENDED_LOCALLY, now);
            }
            self.show(PRIVACY_ASKED, now);
        }
    }

    fn began(&mut self, viewer: ViewerKey, session: Session, now: Instant) {
        self.session = Some(session);
        match &mut self.state {
            State::On { viewer: v, alone } if *v == viewer => {
                *alone = None;
                self.note_black();
                self.tell(true, PRIVACY_ASKED);
            }
            State::On { .. } => self.lock(PRIVACY_LOCKED, now),
            _ => {}
        }
    }

    /// A session is about to start, with any viewer. False: it has to wait until this is over.
    fn claim(&mut self, viewer: ViewerKey, able: bool, now: Instant) -> bool {
        match self.state {
            State::Off | State::Going { .. } => true,
            State::On { viewer: v, .. } if able && v == viewer => true,
            State::On { .. } => {
                log("privacy screen: another viewer connects; locking");
                self.lock(PRIVACY_LOCKED, now);
                false
            }
            State::Locking { .. } => false,
        }
    }

    /// The late end of an older session changes nothing for the one there is now.
    fn ended(&mut self, session: u64, now: Instant) {
        if self.session.as_ref().is_none_or(|s| s.id != session) {
            return;
        }
        self.session = None;
        if let State::On { alone, .. } = &mut self.state {
            alone.get_or_insert(now);
        }
    }

    /// Locks, and shows the screens when that is done.
    fn lock(&mut self, reason: u8, now: Instant) {
        if let State::On { .. } = self.state {
            self.curtain.lock(0);
            self.state = State::Locking { since: now, tries: 1, reason, wait: Wait::default() };
        }
    }

    fn see_it_locked(&mut self, now: Instant) {
        let State::Locking { since, tries, reason, mut wait } = self.state else { return };
        let locked = self.curtain.locked();
        let waited = now.saturating_duration_since(since);
        if wait.over(locked, || self.curtain.lock_screen(), now) || waited >= LOCK_LIMIT && wait.locked.is_some() {
            // Somebody signed in meanwhile: nobody may think that it is still locked.
            return self.show(if locked == Some(false) { PRIVACY_NOT_LOCKED } else { reason }, now);
        }
        self.state = State::Locking { since, tries, reason, wait };
        if waited >= LOCK_LIMIT {
            log("privacy screen: this computer is NOT locked; showing the desktop anyway");
            self.show(PRIVACY_NOT_LOCKED, now);
        } else if wait.locked.is_none() && waited >= LOCK_AGAIN * tries {
            log("privacy screen: not locked yet; trying again");
            self.curtain.lock(tries);
            self.state = State::Locking { since, tries: tries + 1, reason, wait };
        }
    }

    fn show(&mut self, reason: u8, now: Instant) {
        if let Some((g, _)) = &mut self.guard {
            g.going();
        }
        self.curtain.uncover();
        self.state = State::Going { since: now, reason };
        self.see_it_gone(now);
    }

    fn see_it_gone(&mut self, now: Instant) {
        let State::Going { since, reason } = self.state else { return };
        if self.curtain.gone() {
            if let Some((g, _)) = self.guard.take() {
                g.over();
            }
            self.state = State::Off;
            log(&format!("privacy screen: ended ({})", reason_text(reason)));
            self.notes.drain(..).for_each(|n| n(false, reason));
            self.tell(false, reason);
        } else if now.saturating_duration_since(since) >= GIVE_UP {
            log("privacy screen: the black doesn't go away; ending Glide's host");
            (self.die)();
        }
    }

    fn tick(&mut self, now: Instant) {
        match self.state {
            State::Off => {}
            State::On { alone, .. } => {
                let event = self.event(now);
                // Locked by the viewer, a timeout or a policy: the lock protects the desktop now, and
                // whoever signs in at the computer must not end up in front of a black screen.
                if self.curtain.locked() == Some(true) {
                    let reason = if event == Some(Event::TakenBack) { PRIVACY_ENDED_LOCALLY } else { PRIVACY_LOCKED };
                    self.state = State::Locking { since: now, tries: 1, reason, wait: Wait::default() };
                    return self.see_it_locked(now);
                }
                match event {
                    Some(Event::TakenBack) => {
                        log("privacy screen: somebody at this computer takes it back; locking");
                        self.lock(PRIVACY_ENDED_LOCALLY, now);
                    }
                    Some(Event::Broken(why)) => {
                        log(&format!("privacy screen: {why}; locking"));
                        self.lock(PRIVACY_FAILED, now);
                    }
                    None if alone.is_some_and(|t| now.saturating_duration_since(t) >= GRACE) => {
                        log("privacy screen: the viewer is gone; locking");
                        self.lock(PRIVACY_LOCKED, now);
                    }
                    None if !self.guarded(now) => {
                        log("privacy screen: nothing would lock this computer if Glide crashed; locking");
                        self.lock(PRIVACY_NO_GUARD, now);
                    }
                    None => {}
                }
            }
            State::Locking { .. } => {
                let _ = self.guarded(now);
                let _ = self.event(now);
                self.see_it_locked(now);
            }
            State::Going { .. } => self.see_it_gone(now),
        }
    }

    fn off(&self) -> bool {
        matches!(self.state, State::Off)
    }

    /// Nothing is protected by the black any more: whoever waited for that may go on.
    fn over(&self) -> bool {
        matches!(self.state, State::Off | State::Going { .. })
    }
}

/// Locking can take its time, and the black must end after [`LOCK_LIMIT`] all the same.
pub fn in_background(lock: impl FnOnce() -> Result<(), String> + Send + 'static) {
    let run = move || {
        if let Err(e) = lock() {
            log(&format!("this computer couldn't be locked: {e}"));
        }
    };
    if let Err(e) = std::thread::Builder::new().name("glide-lock".into()).spawn(run) {
        log(&format!("this computer couldn't be locked: {e}"));
    }
}

fn reason_text(reason: u8) -> &'static str {
    match reason {
        PRIVACY_ASKED => "the viewer asked for it",
        PRIVACY_ENDED_LOCALLY => "somebody at this computer took it back; locked",
        PRIVACY_FAILED => "it stopped working",
        PRIVACY_NOT_LOCKED => "this computer is NOT locked",
        PRIVACY_NO_GUARD => "the second process, which locks after a crash, didn't work",
        PRIVACY_LOCKED => "locked",
        _ => "not allowed",
    }
}

enum Cmd {
    On(ViewerKey),
    Off,
    /// Turned off in this computer's settings.
    Forbid,
    Began(ViewerKey, Session),
    Ended(u64),
    /// Answers when the session may start.
    Claim(ViewerKey, bool, mpsc::Sender<()>),
    /// Lock and show now, without waiting for the viewer; answers when it is done.
    Finish(mpsc::Sender<()>),
}

/// The host's privacy screen, on a thread of its own.
pub struct Privacy(Mutex<mpsc::Sender<Cmd>>);

static HOST: OnceLock<Privacy> = OnceLock::new();
static KEEPS: Mutex<Keeps> = Mutex::new(Keeps { hides: false, taken_back: None });

/// What would be lost if this process ended.
#[derive(Clone, Copy)]
struct Keeps {
    /// The screens here are black, or are just being shown again. Also after the session, for the viewer to come back.
    hides: bool,
    taken_back: Option<Instant>,
}

impl Keeps {
    fn anything(self, now: Instant) -> bool {
        self.hides || left_alone(self.taken_back, now)
    }
}

/// The screens here are hidden, or no viewer may hide them for a while: a host that starts again would forget that.
pub fn in_use(now: Instant) -> bool {
    KEEPS.lock().unwrap_or_else(PoisonError::into_inner).anything(now)
}

fn left_alone(taken_back: Option<Instant>, now: Instant) -> bool {
    taken_back.is_some_and(|t| now.saturating_duration_since(t) < LEFT_ALONE)
}

/// Started by the first session that offers it.
pub fn host(curtain: impl FnOnce() -> Box<dyn Curtain>) -> &'static Privacy {
    HOST.get_or_init(|| Privacy::start(curtain(), Box::new(watch)))
}

/// The host quits: nobody finds an unlocked desktop. Bounded. The viewer has heard it before its connection ends.
pub fn quit() {
    if HOST.get().is_some_and(Privacy::finish) {
        std::thread::sleep(super::power::FLUSH);
    }
}

/// Before a session of `viewer` captures anything or takes input. If the screens are black for somebody
/// else, or this viewer can't switch that off (`able`), the computer is locked first. If it can't be, the
/// session starts all the same: the desktop is in plain sight then, and every viewer was let in by the
/// computer's owner. Bounded.
pub fn claim(viewer: ViewerKey, able: bool) {
    if let Some(p) = HOST.get() {
        p.claim(viewer, able);
    }
}

impl Privacy {
    fn start(curtain: Box<dyn Curtain>, start_guard: StartGuard) -> Privacy {
        let (tx, rx) = mpsc::channel();
        let run = move || {
            let mut m = Machine { curtain, state: State::Off, session: None, notes: Vec::new(), taken_back: None, start_guard, guard: None, beaten: None, die: || std::process::abort() };
            let mut waiting: Vec<mpsc::Sender<()>> = Vec::new();
            let mut quitting: Vec<mpsc::Sender<()>> = Vec::new();
            loop {
                let cmd = if m.off() { rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected) } else { rx.recv_timeout(TICK) };
                let now = Instant::now();
                match cmd {
                    Ok(Cmd::On(v)) => m.turn_on(v, now),
                    Ok(Cmd::Off) => m.turn_off(now),
                    Ok(Cmd::Forbid) => m.lock(PRIVACY_NOT_ALLOWED, now),
                    Ok(Cmd::Began(v, s)) => m.began(v, s, now),
                    Ok(Cmd::Ended(id)) => m.ended(id, now),
                    Ok(Cmd::Claim(v, able, done)) => {
                        if !m.claim(v, able, now) {
                            waiting.push(done);
                        }
                    }
                    Ok(Cmd::Finish(done)) => {
                        m.lock(PRIVACY_LOCKED, now);
                        if !m.off() {
                            quitting.push(done);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
                m.tick(now);
                *KEEPS.lock().unwrap_or_else(PoisonError::into_inner) = m.keeps();
                if m.over() {
                    waiting.clear(); // dropping them answers
                }
                // A viewer only needs the lock. Exiting also closes the connection that restores the colours.
                if m.off() {
                    for q in quitting.drain(..) {
                        let _ = q.send(());
                    }
                }
            }
        };
        std::thread::Builder::new().name("glide-privacy".into()).spawn(run).expect("a thread for the privacy screen");
        Privacy(Mutex::new(tx))
    }

    fn send(&self, c: Cmd) {
        let _ = self.0.lock().unwrap_or_else(|e| e.into_inner()).send(c);
    }

    pub fn switch(&self, viewer: ViewerKey, on: bool) {
        self.send(if on { Cmd::On(viewer) } else { Cmd::Off });
    }

    /// Its owner doesn't allow it any more. What was hidden is locked before it shows.
    pub fn forbid(&self) {
        self.send(Cmd::Forbid);
    }

    /// A session began. If it is that of the viewer who made the screens black, they stay so.
    pub fn began(&self, viewer: ViewerKey, id: u64, tell: Tell, note: Option<Note>) {
        self.send(Cmd::Began(viewer, Session { id, tell, note }));
    }

    fn claim(&self, viewer: ViewerKey, able: bool) {
        self.wait(|done| Cmd::Claim(viewer, able, done), LOCK_LIMIT + Duration::from_secs(1));
    }

    pub fn ended(&self, session: u64) {
        self.send(Cmd::Ended(session));
    }

    /// Locks the computer if the screens are black, and returns when that is over. True: they were, and the viewer is
    /// being told.
    pub fn finish(&self) -> bool {
        self.wait(Cmd::Finish, LOCK_LIMIT + GONE)
    }

    /// Dropping the sender answers as well: false.
    fn wait(&self, c: impl FnOnce(mpsc::Sender<()>) -> Cmd, limit: Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        self.send(c(tx));
        rx.recv_timeout(limit).is_ok()
    }
}

/// What the second process is started with (`app_args::role`).
pub const GUARD_ARG: &str = "--privacy-guard";
/// This process's number, for the second one.
#[cfg(windows)]
const PARENT: &str = "GLIDE_GUARDED";
/// How long it may need to start.
const READY_IN: Duration = Duration::from_secs(2);
/// It says this once it watches.
const READY: u8 = b'+';
/// What it is told: [`Guard`]'s `beat`, `going` and `over`.
const BEATS: u8 = b'b';
const GOING: u8 = b'g';
const OVER: u8 = b'.';

struct Second {
    child: Arc<Mutex<Child>>,
    /// To a thread that writes: a full pipe must not hold up anything here. When this is dropped, the
    /// pipe closes, and the second process locks the computer.
    say: mpsc::Sender<u8>,
}

fn watch() -> Option<Box<dyn Guard>> {
    let second = own_program().map_err(|e| e.to_string()).and_then(|mut c| {
        c.arg(GUARD_ARG);
        start_second(c)
    });
    second.map_err(|e| log(&format!("privacy screen: the second process didn't start: {e}"))).ok().map(|g| Box::new(g) as Box<dyn Guard>)
}

/// The program that runs now. On Linux also after an update replaced its file: this link leads to the
/// file itself, and the new process follows it before it becomes another program.
fn own_program() -> std::io::Result<Command> {
    #[cfg(target_os = "linux")]
    return Ok(Command::new("/proc/self/exe"));
    #[cfg(not(target_os = "linux"))]
    std::env::current_exe().map(Command::new)
}

fn start_second(mut c: Command) -> Result<Second, String> {
    let text = |e: std::io::Error| e.to_string();
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
        // In a terminal: closing that must not end it together with the host.
        c.env(crate::win::console::NO_PARENT_CONSOLE, "1");
        c.env(PARENT, std::process::id().to_string());
    }
    let mut child = c.spawn().map_err(text)?;
    let (mut to, mut from) = (child.stdin.take().ok_or("no pipe")?, child.stdout.take().ok_or("no pipe")?);
    let child = Arc::new(Mutex::new(child));
    let (say, said) = mpsc::channel::<u8>();
    let (tx, ready) = mpsc::channel();
    let end = child.clone();
    let talk = move || {
        let mut b = [0];
        let _ = tx.send(from.read_exact(&mut b).is_ok() && b[0] == READY);
        for m in said {
            if to.write_all(&[m]).is_err() {
                break;
            }
        }
        drop(to);
        // On Unix, an ended process stays in the list until somebody asks how it ended.
        while matches!(end.lock().unwrap_or_else(|e| e.into_inner()).try_wait(), Ok(None)) {
            std::thread::sleep(TICK);
        }
    };
    std::thread::Builder::new().name("glide-guard".into()).spawn(talk).map_err(text)?;
    if ready.recv_timeout(READY_IN) == Ok(true) {
        return Ok(Second { child, say });
    }
    let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
    Err("it doesn't answer".into())
}

impl Guard for Second {
    fn alive(&mut self) -> bool {
        matches!(self.child.lock().unwrap_or_else(|e| e.into_inner()).try_wait(), Ok(None))
    }
    fn beat(&mut self) {
        let _ = self.say.send(BEATS);
    }
    fn going(&mut self) {
        let _ = self.say.send(GOING);
    }
    fn over(self: Box<Self>) {
        let _ = self.say.send(OVER);
    }
}

/// Why the second process has something to do.
#[derive(Debug, PartialEq, Eq)]
enum End {
    /// Nothing: it was told that everything is over.
    Over,
    /// The host is gone, and the black with it.
    Died,
    /// The host is there, but it hangs, or its black doesn't go away.
    Hangs,
}

/// `heard`: what the host says, one by one; its end is the end of the host.
fn listen(heard: &mpsc::Receiver<u8>, first: Duration, hung: Duration, gone: Duration) -> End {
    let mut limit = first;
    loop {
        match heard.recv_timeout(limit) {
            Ok(BEATS) => limit = hung,
            Ok(GOING) => limit = gone,
            Ok(OVER) => return End::Over,
            Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => return End::Died,
            Err(mpsc::RecvTimeoutError::Timeout) => return End::Hangs,
        }
    }
}

/// The second process's `main`. The first three: see [`Curtain`], but `lock` may wait. `ended`: the host that hung is
/// dead, and its black has to go.
pub fn guard_main(lock: fn(u32), locked: fn() -> Option<bool>, lock_screen: fn() -> LockScreen, ended: fn()) {
    // Stopping the host's service ends all its processes; this one is needed for a moment longer.
    #[cfg(unix)]
    // SAFETY: ignoring a signal needs no handler.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let Some(host) = Host::parent() else { return };
    let (tx, heard) = mpsc::channel();
    let read = move || {
        let mut from = std::io::stdin();
        let mut b = [0];
        while matches!(from.read(&mut b), Ok(1)) && tx.send(b[0]).is_ok() {}
    };
    if std::thread::Builder::new().name("glide-listen".into()).spawn(read).is_err() {
        return;
    }
    let mut out = std::io::stdout();
    if out.write_all(&[READY]).and_then(|()| out.flush()).is_err() {
        return;
    }
    let end = listen(&heard, FIRST, HUNG, GONE);
    if end == End::Over {
        return;
    }
    // Locked first, then the black goes: also when it is this process that takes it away.
    lock_first(end == End::Died, lock, locked, lock_screen);
    if end == End::Hangs && host.end() {
        ended();
    }
}

/// `died`: the black is gone already. The lock itself may hang, so it isn't waited for.
fn lock_first(died: bool, lock: fn(u32), locked: fn() -> Option<bool>, lock_screen: fn() -> LockScreen) {
    let mut since = Instant::now();
    let (mut tries, mut wait) = (0, Wait::default());
    while !wait.over(locked(), lock_screen, Instant::now()) {
        if wait.locked.is_some() {
            if died {
                break;
            }
        } else if since.elapsed() >= LOCK_AGAIN * tries {
            let n = tries;
            if n == 0 {
                since = Instant::now(); // A desktop that hangs can take long to say that it isn't locked.
            }
            let _ = std::thread::Builder::new().name("glide-lock".into()).spawn(move || lock(n));
            tries += 1;
        }
        if since.elapsed() >= LOCK_LIMIT {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The host, for the second process.
#[cfg(unix)]
struct Host(libc::pid_t);

#[cfg(unix)]
impl Host {
    fn parent() -> Option<Host> {
        // SAFETY: no arguments, can't fail.
        Some(Host(unsafe { libc::getppid() })).filter(|h| h.0 > 1)
    }

    /// True = it is dead, and its connections are closed.
    fn end(&self) -> bool {
        // SAFETY: numbers only. An orphan has another parent, so this is still the host.
        let there = || unsafe { libc::getppid() } == self.0;
        if there() {
            // SAFETY: as above.
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
        let since = Instant::now();
        while there() && since.elapsed() < GONE {
            std::thread::sleep(Duration::from_millis(5));
        }
        !there()
    }
}

#[cfg(windows)]
struct Host(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Host {
    /// Opened while the host waits for this process, so the number can't belong to another one yet.
    fn parent() -> Option<Host> {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE};
        let id = std::env::var(PARENT).ok()?.parse().ok()?;
        // SAFETY: numbers only; the handle stays open as long as this process runs.
        unsafe { OpenProcess(PROCESS_TERMINATE, false, id) }.ok().map(Host)
    }

    fn end(&self) -> bool {
        // SAFETY: the handle of `parent`.
        unsafe { windows::Win32::System::Threading::TerminateProcess(self.0, 1) }.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Desk {
        black: bool,
        locked: bool,
        /// Locking works.
        locks: bool,
        /// Once it is locked. None: it is up.
        screen: Option<LockScreen>,
        /// It doesn't say whether it is locked.
        busy: bool,
        fails: bool,
        /// The black window hangs.
        sticks: bool,
        /// The second process: runs, can't start.
        guard_dead: bool,
        no_guard: bool,
        guards: Vec<&'static str>,
        event: Option<Event>,
        log: Vec<&'static str>,
    }

    struct Fake(Arc<Mutex<Desk>>);

    impl Curtain for Fake {
        fn cover(&mut self) -> Result<(), String> {
            let mut d = self.0.lock().unwrap();
            if d.fails {
                return Err("no".into());
            }
            d.black = true;
            d.log.push("black");
            Ok(())
        }
        fn uncover(&mut self) {
            let mut d = self.0.lock().unwrap();
            d.black = d.sticks;
            d.log.push("shown");
        }
        fn gone(&mut self) -> bool {
            !self.0.lock().unwrap().black
        }
        fn event(&mut self) -> Option<Event> {
            self.0.lock().unwrap().event.take()
        }
        fn lock(&mut self, again: u32) {
            let mut d = self.0.lock().unwrap();
            d.log.push(["lock", "again", "another way"][again.min(2) as usize]);
            d.locked = d.locks;
        }
        fn locked(&mut self) -> Option<bool> {
            let d = self.0.lock().unwrap();
            (!d.busy).then_some(d.locked)
        }
        fn lock_screen(&mut self) -> LockScreen {
            let d = self.0.lock().unwrap();
            assert!(d.locked, "asked only then");
            d.screen.unwrap_or(LockScreen::Up)
        }
    }

    struct FakeGuard(Arc<Mutex<Desk>>);

    impl Guard for FakeGuard {
        fn alive(&mut self) -> bool {
            !self.0.lock().unwrap().guard_dead
        }
        fn beat(&mut self) {
            self.0.lock().unwrap().guards.push("beat");
        }
        fn going(&mut self) {
            self.0.lock().unwrap().guards.push("going");
        }
        fn over(self: Box<Self>) {
            self.0.lock().unwrap().guards.push("over");
        }
    }

    fn guards(desk: &Arc<Mutex<Desk>>) -> StartGuard {
        let desk = desk.clone();
        Box::new(move || {
            let mut d = desk.lock().unwrap();
            if d.no_guard {
                return None;
            }
            d.guard_dead = false;
            d.guards.push("start");
            Some(Box::new(FakeGuard(desk.clone())) as Box<dyn Guard>)
        })
    }

    fn off(desk: &Arc<Mutex<Desk>>) -> Machine {
        Machine { curtain: Box::new(Fake(desk.clone())), state: State::Off, session: None, notes: Vec::new(), taken_back: None, start_guard: guards(desk), guard: None, beaten: None, die: || panic!("dies") }
    }

    type Told = Arc<Mutex<Vec<(bool, u8)>>>;

    fn told() -> (Told, Tell) {
        let t = Told::default();
        let t2 = t.clone();
        (t, Arc::new(move |on, why| t2.lock().unwrap().push((on, why))))
    }

    fn session(id: u64, tell: Tell) -> Session {
        Session { id, tell, note: None }
    }

    fn machine(locks: bool) -> (Machine, Arc<Mutex<Desk>>, Told, Instant) {
        let desk = Arc::new(Mutex::new(Desk { locks, ..Default::default() }));
        let now = Instant::now();
        let mut m = off(&desk);
        let (t, tell) = told();
        m.began([1; 32], session(1, tell), now);
        m.turn_on([1; 32], now);
        (m, desk, t, now)
    }

    const SEC: Duration = Duration::from_secs(1);

    #[test]
    fn the_viewer_gets_the_desktop_back_unlocked() {
        let (mut m, desk, t, now) = machine(true);
        m.tick(now);
        assert!(desk.lock().unwrap().black);
        m.turn_off(now);
        assert_eq!(desk.lock().unwrap().log, ["black", "shown"]);
        assert_eq!(*t.lock().unwrap(), [(true, PRIVACY_ASKED), (false, PRIVACY_ASKED)]);
    }

    #[test]
    fn taking_it_back_locks_before_anything_shows() {
        let (mut m, desk, t, now) = machine(true);
        desk.lock().unwrap().event = Some(Event::TakenBack);
        m.tick(now);
        assert!(desk.lock().unwrap().black, "still black while it locks");
        m.tick(now);
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_ENDED_LOCALLY)]);
    }

    #[test]
    fn black_until_the_lock_screen_is_up() {
        type Ends = fn(&mut Machine, &Arc<Mutex<Desk>>, Instant);
        let ways: [(&str, Ends, u8); 4] = [
            ("taken back", |_, d, _| d.lock().unwrap().event = Some(Event::TakenBack), PRIVACY_ENDED_LOCALLY),
            ("the viewer is gone", |m, _, now| m.ended(1, now - GRACE), PRIVACY_LOCKED),
            ("quitting", |m, _, now| m.lock(PRIVACY_LOCKED, now), PRIVACY_LOCKED),
            ("locked from elsewhere", |_, d, _| d.lock().unwrap().locked = true, PRIVACY_LOCKED),
        ];
        for (what, end, reason) in ways {
            let (mut m, desk, t, now) = machine(true);
            let (later, tell) = told();
            desk.lock().unwrap().screen = Some(LockScreen::NotYet);
            end(&mut m, &desk, now);
            m.tick(now);
            m.tick(now + TICK);
            m.began([1; 32], session(2, tell), now + TICK);
            m.tick(now + LOCK_LIMIT - SEC);
            assert!(desk.lock().unwrap().black && desk.lock().unwrap().locked && !m.over(), "{what}");
            assert!(!m.claim([1; 32], true, now + LOCK_LIMIT - SEC), "{what}: a new session waits");
            assert_eq!((t.lock().unwrap().len(), later.lock().unwrap().len()), (1, 0), "{what}: nobody hears that it is over");
            desk.lock().unwrap().screen = None;
            m.tick(now + LOCK_LIMIT - SEC);
            assert!(m.off() && !desk.lock().unwrap().black, "{what}");
            assert_eq!(*later.lock().unwrap(), [(false, reason)], "{what}");
            assert!(desk.lock().unwrap().log.iter().filter(|l| **l != "black" && **l != "shown").count() <= 1, "{what}: locked once is enough");
        }
    }

    #[test]
    fn a_lock_screen_that_never_comes_ends_it_too() {
        let (mut m, desk, t, now) = machine(true);
        desk.lock().unwrap().screen = Some(LockScreen::NotYet);
        desk.lock().unwrap().event = Some(Event::TakenBack);
        m.tick(now);
        m.tick(now + LOCK_LIMIT - TICK);
        assert!(desk.lock().unwrap().black);
        // The limit counts from the start, not from the lock. Then the system is too busy to answer.
        desk.lock().unwrap().busy = true;
        m.tick(now + LOCK_LIMIT);
        assert!(m.off() && !desk.lock().unwrap().black);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_ENDED_LOCALLY)]);
    }

    #[test]
    fn a_system_that_does_not_tell_gets_a_moment() {
        let (mut m, desk, _, now) = machine(false);
        desk.lock().unwrap().screen = Some(LockScreen::Unknown);
        m.lock(PRIVACY_LOCKED, now);
        m.tick(now + SEC);
        desk.lock().unwrap().locked = true;
        m.tick(now + SEC);
        m.tick(now + SEC + LOCK_SHOWS - TICK);
        assert!(desk.lock().unwrap().black);
        m.tick(now + SEC + LOCK_SHOWS);
        assert!(!desk.lock().unwrap().black);
    }

    #[test]
    fn a_locker_that_dies_is_nobody_who_signs_in() {
        let (mut m, desk, t, now) = machine(true);
        desk.lock().unwrap().screen = Some(LockScreen::Unknown);
        desk.lock().unwrap().locked = true;
        m.tick(now);
        (desk.lock().unwrap().locked, desk.lock().unwrap().locks) = (false, false);
        m.tick(now + SEC);
        assert!(desk.lock().unwrap().black && !m.over());
        m.tick(now + LOCK_AGAIN);
        assert_eq!(desk.lock().unwrap().log, ["black", "again"]);
        m.tick(now + LOCK_LIMIT);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_NOT_LOCKED)]);
    }

    #[test]
    fn a_lock_screen_that_fades_in_hides_the_desktop_first() {
        let (mut m, desk, _, now) = machine(true);
        desk.lock().unwrap().screen = Some(LockScreen::NotYet);
        m.lock(PRIVACY_LOCKED, now);
        m.tick(now + SEC);
        // The answer comes half a second after the question. None of that time counts towards the fade.
        let end = now + SEC * 3 + SEC / 2;
        desk.lock().unwrap().screen = Some(LockScreen::FadingUntil(end));
        m.tick(now + SEC * 2);
        m.tick(end - TICK);
        assert!(desk.lock().unwrap().black);
        // The system may be busy with that.
        desk.lock().unwrap().busy = true;
        m.tick(end);
        assert!(!desk.lock().unwrap().black);
    }

    #[test]
    fn whoever_signs_in_meanwhile_sees_the_desktop() {
        let (mut m, desk, t, now) = machine(true);
        desk.lock().unwrap().screen = Some(LockScreen::NotYet);
        m.lock(PRIVACY_LOCKED, now);
        m.tick(now);
        desk.lock().unwrap().busy = true;
        m.tick(now + TICK);
        assert!(desk.lock().unwrap().black, "no answer isn't an open desktop");
        *desk.lock().unwrap() = Desk { black: true, ..Default::default() };
        m.tick(now + TICK * 2);
        assert!(m.off() && !desk.lock().unwrap().black);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_NOT_LOCKED)], "it is open now");
        assert_eq!(desk.lock().unwrap().log, ["shown"], "not locked again");
    }

    #[test]
    fn the_way_out_works_without_a_lock_too() {
        let (mut m, desk, t, now) = machine(false);
        desk.lock().unwrap().event = Some(Event::TakenBack);
        m.tick(now);
        m.turn_off(now); // the viewer can't cut it short
        m.tick(now + LOCK_LIMIT - SEC);
        assert!(desk.lock().unwrap().black);
        m.tick(now + LOCK_LIMIT);
        assert!(!desk.lock().unwrap().black);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_NOT_LOCKED)]);
    }

    #[test]
    fn a_short_interruption_shows_nothing() {
        let (mut m, desk, t, now) = machine(true);
        m.ended(1, now);
        m.tick(now + GRACE - SEC);
        let (again, tell) = told();
        m.began([1; 32], session(2, tell), now + GRACE - SEC);
        m.ended(1, now + GRACE); // late
        m.tick(now + GRACE * 3);
        assert!(desk.lock().unwrap().black);
        assert_eq!(*again.lock().unwrap(), [(true, PRIVACY_ASKED)]);
        assert_eq!(t.lock().unwrap().len(), 1, "the old session hears nothing more");
    }

    #[test]
    fn a_viewer_that_stays_away_leaves_a_locked_computer() {
        let (mut m, desk, _, now) = machine(true);
        m.ended(1, now);
        m.tick(now + GRACE);
        m.tick(now + GRACE);
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
        assert!(m.off());
    }

    #[test]
    fn another_viewer_never_gets_the_unlocked_desktop() {
        let (mut m, desk, _, now) = machine(true);
        m.ended(1, now);
        let (other, tell) = told();
        m.began([2; 32], session(2, tell), now);
        m.tick(now);
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
        assert_eq!(*other.lock().unwrap(), [(false, PRIVACY_LOCKED)]);
    }

    #[test]
    fn a_session_that_does_not_know_it_waits_for_the_lock() {
        let desk = Arc::new(Mutex::new(Desk { locks: true, ..Default::default() }));
        let p = Privacy::start(Box::new(Fake(desk.clone())), guards(&desk));
        let log = || desk.lock().unwrap().log.clone();
        p.claim([2; 32], false); // nothing is hidden: at once
        p.switch([1; 32], true);
        p.claim([1; 32], true);
        assert_eq!(log(), ["black"], "its own viewer is back");
        p.claim([1; 32], false);
        assert_eq!(log(), ["black", "lock", "shown"], "an older version, or one that may only watch");
        desk.lock().unwrap().locked = false;
        p.switch([1; 32], true);
        p.claim([2; 32], true);
        assert_eq!(log()[3..], ["black", "lock", "shown"], "somebody else");
    }

    #[test]
    fn never_says_locked_when_it_is_not() {
        for event in [None, Some(Event::Broken("a new display".into()))] {
            let (mut m, desk, t, now) = machine(false);
            if event.is_none() {
                m.lock(PRIVACY_LOCKED, now);
            }
            desk.lock().unwrap().event = event;
            m.tick(now);
            m.tick(now + LOCK_LIMIT);
            assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_NOT_LOCKED)]);
        }
    }

    #[test]
    fn a_screen_that_shows_through_locks() {
        let (mut m, desk, t, now) = machine(true);
        desk.lock().unwrap().event = Some(Event::Broken("a new display".into()));
        m.tick(now);
        m.tick(now);
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_FAILED)]);
    }

    #[test]
    fn a_lock_from_elsewhere_ends_it() {
        let (mut m, desk, t, now) = machine(true);
        desk.lock().unwrap().locked = true;
        m.tick(now);
        assert_eq!(desk.lock().unwrap().log, ["black", "shown"]);
        m.turn_on([1; 32], now);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_LOCKED), (false, PRIVACY_LOCKED)], "nothing to hide behind a lock");
    }

    #[test]
    fn says_when_it_is_not_possible() {
        let desk = Arc::new(Mutex::new(Desk { fails: true, ..Default::default() }));
        let mut m = off(&desk);
        let (t, tell) = told();
        m.began([1; 32], session(1, tell), Instant::now());
        m.turn_on([1; 32], Instant::now());
        assert_eq!(*t.lock().unwrap(), [(false, PRIVACY_FAILED)]);
        assert!(m.off());
    }

    #[test]
    fn quitting_waits_for_the_lock() {
        let desk = Arc::new(Mutex::new(Desk { locks: true, ..Default::default() }));
        let p = Privacy::start(Box::new(Fake(desk.clone())), guards(&desk));
        assert!(!p.finish(), "nothing to do: at once");
        p.switch([1; 32], true);
        assert!(p.finish(), "the viewer is told");
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
    }

    #[test]
    fn quitting_waits_for_the_colours_to_come_back() {
        let desk = Arc::new(Mutex::new(Desk { locks: true, sticks: true, ..Default::default() }));
        let p = Privacy::start(Box::new(Fake(desk.clone())), guards(&desk));
        p.switch([1; 32], true);
        let (done, quit) = mpsc::channel();
        p.send(Cmd::Finish(done));
        // This comes after Finish. A viewer can go on once locked, but the host must keep its connection open.
        p.claim([2; 32], true);
        assert_eq!(desk.lock().unwrap().guards.last(), Some(&"going"));
        assert_eq!(quit.try_recv(), Err(mpsc::TryRecvError::Empty));
        desk.lock().unwrap().black = false;
        assert_eq!(quit.recv_timeout(GONE), Ok(()));
        assert_eq!(desk.lock().unwrap().guards.last(), Some(&"over"));
    }

    #[test]
    fn whoever_took_it_back_is_left_alone() {
        for locks in [true, false] {
            let (mut m, desk, t, now) = machine(locks);
            desk.lock().unwrap().event = Some(Event::TakenBack);
            m.tick(now);
            m.tick(now + LOCK_LIMIT);
            assert!(m.off());
            // Somebody signs in. The same viewer, and another one, want the screens black again.
            desk.lock().unwrap().locked = false;
            t.lock().unwrap().clear();
            m.turn_on([1; 32], now + LOCK_LIMIT);
            let (other, tell) = told();
            m.ended(1, now);
            m.began([2; 32], session(2, tell), now + LOCK_LIMIT);
            m.turn_on([2; 32], now + LEFT_ALONE - SEC);
            assert!(m.keeps().anything(now + LEFT_ALONE - SEC) && !m.keeps().anything(now + LEFT_ALONE), "a restart would forget it");
            assert!(!desk.lock().unwrap().black);
            assert_eq!((t.lock().unwrap().clone(), other.lock().unwrap().clone()), (vec![(false, PRIVACY_TAKEN_BACK)], vec![(false, PRIVACY_TAKEN_BACK)]));
            m.turn_on([2; 32], now + LEFT_ALONE);
            assert!(desk.lock().unwrap().black && m.keeps().anything(now + LEFT_ALONE));
        }
    }

    #[test]
    fn whoever_took_it_back_is_left_alone_whatever_ended_it() {
        type Ends = fn(&mut Machine, Instant);
        let ways: [(&str, Ends, u8); 5] = [
            ("locked in the same moment", |m, _| m.curtain.lock(0), PRIVACY_ENDED_LOCALLY),
            ("the viewer asks for the desktop", |m, now| m.turn_off(now), PRIVACY_ENDED_LOCALLY),
            ("quitting", |m, now| m.lock(PRIVACY_LOCKED, now), PRIVACY_LOCKED),
            ("the settings", |m, now| m.lock(PRIVACY_NOT_ALLOWED, now), PRIVACY_NOT_ALLOWED),
            ("another viewer", |m, now| assert!(!m.claim([2; 32], true, now)), PRIVACY_LOCKED),
        ];
        for (what, end, reason) in ways {
            let (mut m, desk, t, now) = machine(true);
            desk.lock().unwrap().event = Some(Event::TakenBack);
            end(&mut m, now);
            m.tick(now);
            m.tick(now);
            assert!(m.off() && desk.lock().unwrap().locked, "{what}");
            desk.lock().unwrap().locked = false;
            m.turn_on([1; 32], now + SEC);
            assert_eq!(t.lock().unwrap()[1..], [(false, reason), (false, PRIVACY_TAKEN_BACK)], "{what}");
        }
        // While it still locks.
        let (mut m, desk, t, now) = machine(false);
        m.lock(PRIVACY_LOCKED, now);
        m.tick(now + TICK);
        desk.lock().unwrap().event = Some(Event::TakenBack);
        m.tick(now + SEC);
        m.tick(now + LOCK_LIMIT);
        m.turn_on([1; 32], now + LOCK_LIMIT);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_NOT_LOCKED), (false, PRIVACY_TAKEN_BACK)]);
    }

    #[test]
    fn an_organization_hears_why_it_ended_without_the_viewer() {
        let desk = Arc::new(Mutex::new(Desk { locks: true, ..Default::default() }));
        let now = Instant::now();
        let mut m = off(&desk);
        let ((_, tell), (noted, note)) = (told(), told());
        m.began([1; 32], Session { id: 1, tell, note: Some(note) }, now);
        m.turn_on([1; 32], now);
        m.turn_on([1; 32], now);
        m.ended(1, now);
        // It comes back for a moment, in another session.
        let ((_, tell), (second, note)) = (told(), told());
        m.began([1; 32], Session { id: 2, tell, note: Some(note) }, now);
        m.ended(2, now);
        m.tick(now + GRACE);
        m.tick(now + GRACE);
        assert!(m.off());
        for n in [&noted, &second] {
            assert_eq!(*n.lock().unwrap(), [(true, PRIVACY_ASKED), (false, PRIVACY_LOCKED)]);
        }
        // Refused, or not possible: nothing was hidden.
        m.turn_on([1; 32], now + GRACE);
        assert_eq!(noted.lock().unwrap().len(), 2);
    }

    #[test]
    fn says_nothing_twice() {
        let (mut m, _, t, now) = machine(true);
        m.turn_on([1; 32], now);
        m.turn_off(now);
        m.turn_off(now);
        assert_eq!(*t.lock().unwrap(), [(true, PRIVACY_ASKED), (false, PRIVACY_ASKED)]);
    }

    #[test]
    fn nothing_is_hidden_without_the_second_process() {
        let desk = Arc::new(Mutex::new(Desk { no_guard: true, ..Default::default() }));
        let mut m = off(&desk);
        let (t, tell) = told();
        let now = Instant::now();
        m.began([1; 32], session(1, tell), now);
        m.turn_on([1; 32], now);
        assert_eq!(*t.lock().unwrap(), [(false, PRIVACY_NO_GUARD)]);
        assert!(m.off() && desk.lock().unwrap().log.is_empty());
    }

    #[test]
    fn a_second_process_that_ends_is_started_again() {
        let (mut m, desk, t, now) = machine(true);
        let later = now + GUARD_LASTS + SEC;
        desk.lock().unwrap().guard_dead = true;
        m.tick(later);
        assert_eq!(desk.lock().unwrap().guards, ["start", "start"]);
        m.tick(later + TICK);
        assert_eq!((desk.lock().unwrap().guards.pop(), t.lock().unwrap().len()), (Some("beat"), 1), "it goes on");
        // Again at once: something ends it on purpose, or it can't run.
        desk.lock().unwrap().guard_dead = true;
        m.tick(later + SEC);
        assert!(desk.lock().unwrap().black);
        m.tick(later + SEC);
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_NO_GUARD)]);

        let (mut m, desk, _, now) = machine(true);
        *desk.lock().unwrap() = Desk { guard_dead: true, no_guard: true, black: true, locks: true, ..Default::default() };
        m.tick(now + GRACE * 2);
        assert_eq!(desk.lock().unwrap().log, ["lock"], "it can't be started any more");
    }

    #[test]
    fn a_lock_that_does_not_come_is_tried_in_every_way() {
        let (mut m, desk, t, now) = machine(false);
        desk.lock().unwrap().event = Some(Event::TakenBack);
        let mut at = now;
        while at < now + LOCK_LIMIT {
            m.tick(at);
            at += TICK;
        }
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "again", "another way", "another way"]);
        desk.lock().unwrap().locked = true;
        m.tick(at - TICK);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_ENDED_LOCALLY)]);
    }

    #[test]
    fn it_is_over_when_the_black_is_really_gone() {
        let (mut m, desk, t, now) = machine(true);
        desk.lock().unwrap().sticks = true;
        desk.lock().unwrap().event = Some(Event::TakenBack);
        m.tick(now);
        m.tick(now);
        assert!(m.over() && !m.off(), "locked, but still black");
        assert_eq!((desk.lock().unwrap().guards.last().copied(), t.lock().unwrap().len()), (Some("going"), 1));
        m.turn_on([1; 32], now);
        desk.lock().unwrap().black = false;
        m.tick(now + SEC);
        assert!(m.off());
        assert_eq!((desk.lock().unwrap().guards.last().copied(), t.lock().unwrap()[1..].to_vec()), (Some("over"), vec![(false, PRIVACY_ENDED_LOCALLY)]));
    }

    #[test]
    #[should_panic(expected = "dies")]
    fn a_host_that_can_not_take_the_black_away_ends() {
        let (mut m, desk, _, now) = machine(true);
        desk.lock().unwrap().sticks = true;
        m.turn_off(now);
        m.tick(now + GIVE_UP);
    }

    #[test]
    fn the_guard_only_stays_quiet_when_it_is_told() {
        let ms = Duration::from_millis;
        let after = |said: &[u8], open: bool| {
            let (tx, heard) = mpsc::channel();
            said.iter().for_each(|b| tx.send(*b).unwrap());
            let _open = open.then_some(tx);
            listen(&heard, ms(80), ms(60), ms(20))
        };
        assert_eq!(after(&[BEATS, GOING, OVER], true), End::Over);
        assert_eq!(after(&[], false), End::Died, "the host is gone");
        assert_eq!(after(&[BEATS, GOING], false), End::Died);
        assert_eq!(after(b"x", true), End::Died);
        assert_eq!(after(&[], true), End::Hangs, "never a word");
        assert_eq!(after(&[BEATS], true), End::Hangs, "no word any more");
        assert_eq!(after(&[BEATS, GOING], true), End::Hangs, "the black is still there");
    }

    #[test]
    fn the_second_process_locks_however_long_the_desktop_hung() {
        static ASKED: OnceLock<()> = OnceLock::new();
        static LOCKED: OnceLock<Instant> = OnceLock::new();
        let locked = || {
            if ASKED.set(()).is_ok() {
                std::thread::sleep(LOCK_LIMIT + TICK);
            }
            Some(LOCKED.get().is_some_and(|t| t.elapsed() >= SEC / 2))
        };
        let lock = |_| {
            let _ = LOCKED.set(Instant::now());
        };
        lock_first(false, lock, locked, || LockScreen::Up);
        assert_eq!(locked(), Some(true), "tried, and waited for");
    }

    /// This test plays all three: itself, a host that says that the black should go and then hangs, and
    /// that one's second process. The host's program is gone by then, as after an update.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_second_process_ends_a_host_that_hangs() {
        use std::os::unix::process::ExitStatusExt;
        const ROLE: &str = "GLIDE_TEST_GUARD";
        const ENDED: &str = "GLIDE_TEST_ENDED";
        let role = |mut c: Command, role: &str| {
            c.args(["--exact", "host::privacy::tests::the_second_process_ends_a_host_that_hangs", "--nocapture"]).env(ROLE, role);
            c
        };
        match std::env::var(ROLE).as_deref() {
            Ok("second") => {
                static SINCE: OnceLock<Instant> = OnceLock::new();
                let screen = || if SINCE.get_or_init(Instant::now).elapsed() >= SEC { LockScreen::Up } else { LockScreen::NotYet };
                return guard_main(|_| (), || Some(true), screen, || std::fs::write(std::env::var(ENDED).unwrap(), std::os::unix::process::parent_id().to_string()).unwrap());
            }
            Ok(_) => {
                std::fs::remove_file(std::env::current_exe().unwrap()).unwrap();
                // What the test program prints first isn't the answer.
                let mut c = role(own_program().unwrap(), "second");
                let mut second = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
                let out = std::io::BufReader::new(second.stdout.take().unwrap());
                assert!(out.bytes().any(|b| b.unwrap() == READY), "it watches");
                second.stdin.as_mut().unwrap().write_all(&[BEATS, GOING]).unwrap();
                std::thread::sleep(Duration::from_secs(60));
                // Only if it did not end this process.
                let _ = second.kill();
                let _ = second.wait();
                return;
            }
            Err(_) => {}
        }
        let copy = std::env::temp_dir().join(format!("glide-guard-test-{}", std::process::id()));
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let since = Instant::now();
        let note = copy.with_extension("ended");
        let mut host = role(Command::new(&copy), "host").env(ENDED, &note).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let end = loop {
            if let Some(s) = host.try_wait().unwrap() {
                break s;
            }
            assert!(since.elapsed() < Duration::from_secs(40), "it still hangs");
            std::thread::sleep(TICK);
        };
        assert!(!copy.exists());
        assert_eq!(end.signal(), Some(libc::SIGKILL));
        assert!(since.elapsed() >= GONE + SEC, "not before the lock screen is up");
        let parent = loop {
            match std::fs::read_to_string(&note) {
                Ok(p) if !p.is_empty() => break p,
                _ => assert!(since.elapsed() < Duration::from_secs(40), "the black stays"),
            }
            std::thread::sleep(TICK);
        };
        std::fs::remove_file(&note).unwrap();
        assert_ne!(parent, host.id().to_string(), "only once the host is dead");
    }

    #[cfg(unix)]
    #[test]
    fn a_second_process_has_to_say_that_it_watches() {
        let start = |says: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", says]);
            start_second(c)
        };
        let since = Instant::now();
        assert!(start("exit 0").is_err() && start("echo no; sleep 9").is_err());
        assert!(since.elapsed() < READY_IN, "that is known at once");
        assert!(start("exec sleep 9").is_err());
        assert!(since.elapsed() >= READY_IN);
        let mut g = start("printf +; read -r x").unwrap();
        assert!(g.alive());
        Box::new(g).over();
        let mut g = start("printf +").unwrap();
        std::thread::sleep(TICK * 5);
        assert!(!g.alive(), "it ended");
    }
}

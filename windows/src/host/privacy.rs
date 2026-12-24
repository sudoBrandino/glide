//! The privacy screen (docs/PROTOCOL.md §12.4), without anything platform-specific: when this
//! computer's own screens are black, and that only the viewer who asked for it gets the unlocked
//! desktop back. Everybody else, and every other end, finds the computer locked.
//!
//! It belongs to the host, not to a session: it outlives one for a moment, so that a short interruption
//! doesn't show the desktop. A second process ([`watch`]) locks the computer if this one dies.

use super::log;
use crate::power::{PRIVACY_ASKED, PRIVACY_ENDED_LOCALLY, PRIVACY_FAILED, PRIVACY_LOCKED, PRIVACY_NOT_ALLOWED, PRIVACY_NOT_LOCKED};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long the screens stay black without a session, waiting for the same viewer.
pub const GRACE: Duration = Duration::from_secs(10);
/// The way out always works: if the computer isn't locked by then, the desktop is shown.
const LOCK_LIMIT: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(100);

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
    fn uncover(&mut self);
    /// Asked ten times a second while it covers.
    fn event(&mut self) -> Option<Event>;
    /// Starts locking the computer.
    fn lock(&mut self) -> Result<(), String>;
    fn locked(&mut self) -> bool;
}

/// Tells the viewer (`PrivacyState`).
pub type Tell = Arc<dyn Fn(bool, u8) + Send + Sync>;
type ViewerKey = [u8; 32];

enum State {
    Off,
    /// `alone`: since when no session has been there.
    On { viewer: ViewerKey, alone: Option<Instant> },
    /// Black until the computer is locked. `reason` is for the viewer.
    Locking { until: Instant, reason: u8 },
}

struct Machine {
    curtain: Box<dyn Curtain>,
    state: State,
    /// The session that runs now, if its viewer knows the privacy screen.
    tell: Option<Tell>,
    guard: fn() -> Option<Guard>,
    guarded: Option<Guard>,
}

impl Machine {
    fn tell(&self, on: bool, reason: u8) {
        if let Some(t) = &self.tell {
            t(on, reason);
        }
    }

    fn turn_on(&mut self, viewer: ViewerKey) {
        match self.state {
            State::On { .. } => return self.tell(true, PRIVACY_ASKED),
            State::Locking { .. } => return, // its end is told
            State::Off => {}
        }
        if self.curtain.locked() {
            return self.tell(false, PRIVACY_LOCKED);
        }
        // Before the desktop is hidden: from then on, dying must lock it.
        self.guarded = (self.guard)();
        match self.curtain.cover() {
            Ok(()) => {
                log("privacy screen: this computer's screens are black");
                self.state = State::On { viewer, alone: None };
                self.tell(true, PRIVACY_ASKED);
            }
            Err(e) => {
                log(&format!("privacy screen: not possible: {e}"));
                self.release();
                self.tell(false, PRIVACY_FAILED);
            }
        }
    }

    /// The viewer who asked for it wants the desktop back on the screens.
    fn turn_off(&mut self) {
        if let State::On { .. } = self.state {
            self.show(PRIVACY_ASKED);
        } else if let State::Off = self.state {
            self.tell(false, PRIVACY_ASKED);
        }
    }

    fn began(&mut self, viewer: ViewerKey, tell: Tell, now: Instant) {
        self.tell = Some(tell);
        match &mut self.state {
            State::On { viewer: v, alone } if *v == viewer => {
                *alone = None;
                self.tell(true, PRIVACY_ASKED);
            }
            State::On { .. } => self.lock(PRIVACY_LOCKED, now),
            _ => {}
        }
    }

    /// A session is about to start, with any viewer. False: it has to wait until this is over.
    fn claim(&mut self, viewer: ViewerKey, able: bool, now: Instant) -> bool {
        match self.state {
            State::Off => true,
            State::On { viewer: v, .. } if able && v == viewer => true,
            State::On { .. } => {
                log("privacy screen: another viewer connects; locking");
                self.lock(PRIVACY_LOCKED, now);
                false
            }
            State::Locking { .. } => false,
        }
    }

    fn ended(&mut self, now: Instant) {
        self.tell = None;
        if let State::On { alone, .. } = &mut self.state {
            alone.get_or_insert(now);
        }
    }

    /// Locks, and shows the screens when that is done.
    fn lock(&mut self, reason: u8, now: Instant) {
        if let State::On { .. } = self.state {
            if let Err(e) = self.curtain.lock() {
                log(&format!("privacy screen: this computer couldn't be locked: {e}"));
            }
            self.state = State::Locking { until: now + LOCK_LIMIT, reason };
        }
    }

    fn show(&mut self, reason: u8) {
        self.curtain.uncover();
        self.release();
        self.state = State::Off;
        log(&format!("privacy screen: ended ({})", reason_text(reason)));
        self.tell(false, reason);
    }

    fn release(&mut self) {
        if let Some(g) = self.guarded.take() {
            g.release();
        }
    }

    fn tick(&mut self, now: Instant) {
        match self.state {
            State::Off => {}
            State::On { alone, .. } => {
                // Locked by the viewer, a timeout or a policy: the lock protects the desktop now, and
                // whoever signs in at the computer must not end up in front of a black screen.
                if self.curtain.locked() {
                    return self.show(PRIVACY_LOCKED);
                }
                match self.curtain.event() {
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
                    None => {}
                }
            }
            State::Locking { until, reason } => {
                if self.curtain.locked() {
                    self.show(reason);
                } else if now >= until {
                    log("privacy screen: this computer isn't locked; showing the desktop anyway");
                    self.show(PRIVACY_NOT_LOCKED);
                }
            }
        }
    }

    fn off(&self) -> bool {
        matches!(self.state, State::Off)
    }
}

fn reason_text(reason: u8) -> &'static str {
    match reason {
        PRIVACY_ASKED => "the viewer asked for it",
        PRIVACY_ENDED_LOCALLY => "somebody at this computer took it back; locked",
        PRIVACY_FAILED => "it stopped working",
        PRIVACY_NOT_LOCKED => "this computer could not be locked",
        PRIVACY_LOCKED => "locked",
        _ => "not allowed",
    }
}

enum Cmd {
    On(ViewerKey),
    Off,
    /// Turned off in this computer's settings.
    Forbid,
    Began(ViewerKey, Tell),
    Ended,
    /// Answers when the session may start.
    Claim(ViewerKey, bool, mpsc::Sender<()>),
    /// Lock and show now, without waiting for the viewer; answers when it is done.
    Finish(mpsc::Sender<()>),
}

/// The host's privacy screen, on a thread of its own.
pub struct Privacy(Mutex<mpsc::Sender<Cmd>>);

static HOST: OnceLock<Privacy> = OnceLock::new();

/// Started by the first session that offers it.
pub fn host(curtain: impl FnOnce() -> Box<dyn Curtain>) -> &'static Privacy {
    HOST.get_or_init(|| Privacy::start(curtain(), watch))
}

/// The host quits: nobody finds an unlocked desktop. Bounded.
pub fn quit() {
    if let Some(p) = HOST.get() {
        p.finish();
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
    fn start(curtain: Box<dyn Curtain>, guard: fn() -> Option<Guard>) -> Privacy {
        let (tx, rx) = mpsc::channel();
        let run = move || {
            let mut m = Machine { curtain, state: State::Off, tell: None, guard, guarded: None };
            let mut waiting: Vec<mpsc::Sender<()>> = Vec::new();
            loop {
                let cmd = if m.off() { rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected) } else { rx.recv_timeout(TICK) };
                let now = Instant::now();
                match cmd {
                    Ok(Cmd::On(v)) => m.turn_on(v),
                    Ok(Cmd::Off) => m.turn_off(),
                    Ok(Cmd::Forbid) => m.lock(PRIVACY_NOT_ALLOWED, now),
                    Ok(Cmd::Began(v, t)) => m.began(v, t, now),
                    Ok(Cmd::Ended) => m.ended(now),
                    Ok(Cmd::Claim(v, able, done)) => {
                        if !m.claim(v, able, now) {
                            waiting.push(done);
                        }
                    }
                    Ok(Cmd::Finish(done)) => {
                        m.lock(PRIVACY_LOCKED, now);
                        waiting.push(done);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
                m.tick(now);
                if m.off() {
                    waiting.clear(); // dropping them answers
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
    pub fn began(&self, viewer: ViewerKey, tell: Tell) {
        self.send(Cmd::Began(viewer, tell));
    }

    fn claim(&self, viewer: ViewerKey, able: bool) {
        self.wait(|done| Cmd::Claim(viewer, able, done));
    }

    pub fn ended(&self) {
        self.send(Cmd::Ended);
    }

    /// Locks the computer if the screens are black, and returns when that is over.
    pub fn finish(&self) {
        self.wait(Cmd::Finish);
    }

    fn wait(&self, c: impl FnOnce(mpsc::Sender<()>) -> Cmd) {
        let (tx, rx) = mpsc::channel();
        self.send(c(tx));
        let _ = rx.recv_timeout(LOCK_LIMIT + Duration::from_secs(1));
    }
}

/// The second process: it waits for the end of this one, and locks the computer unless it was told
/// that everything is over. It needs no answer from a process that may hang or be gone.
pub struct Guard(Child);

/// What it is started with (`app_args::role`).
pub const GUARD_ARG: &str = "--privacy-guard";
const OVER: u8 = b'.';

fn watch() -> Option<Guard> {
    let start = || {
        let mut c = Command::new(std::env::current_exe()?);
        c.arg(GUARD_ARG).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
            // In a terminal: closing that must not end it together with the host.
            c.env(crate::win::console::NO_PARENT_CONSOLE, "1");
        }
        c.spawn()
    };
    start().map(Guard).map_err(|e| log(&format!("privacy screen: no second process ({e}); a crash wouldn't lock this computer"))).ok()
}

impl Guard {
    fn release(mut self) {
        if let Some(mut i) = self.0.stdin.take() {
            let _ = i.write_all(&[OVER]);
        }
        let _ = self.0.wait();
    }
}

/// The second process's `main`.
pub fn guard_main(lock: impl FnOnce()) {
    // Stopping the host's service ends all its processes; this one is needed for a moment longer.
    #[cfg(unix)]
    // SAFETY: ignoring a signal needs no handler.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    if !told_over(std::io::stdin()) {
        lock();
    }
}

fn told_over(mut from: impl Read) -> bool {
    let mut b = [0];
    matches!(from.read(&mut b), Ok(1)) && b[0] == OVER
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
        fails: bool,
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
            d.black = false;
            d.log.push("shown");
        }
        fn event(&mut self) -> Option<Event> {
            self.0.lock().unwrap().event.take()
        }
        fn lock(&mut self) -> Result<(), String> {
            let mut d = self.0.lock().unwrap();
            d.log.push("lock");
            d.locked = d.locks;
            if d.locks { Ok(()) } else { Err("no locker".into()) }
        }
        fn locked(&mut self) -> bool {
            self.0.lock().unwrap().locked
        }
    }

    type Told = Arc<Mutex<Vec<(bool, u8)>>>;

    fn told() -> (Told, Tell) {
        let t = Told::default();
        let t2 = t.clone();
        (t, Arc::new(move |on, why| t2.lock().unwrap().push((on, why))))
    }

    fn machine(locks: bool) -> (Machine, Arc<Mutex<Desk>>, Told, Instant) {
        let desk = Arc::new(Mutex::new(Desk { locks, ..Default::default() }));
        let now = Instant::now();
        let mut m = Machine { curtain: Box::new(Fake(desk.clone())), state: State::Off, tell: None, guard: || None, guarded: None };
        let (t, tell) = told();
        m.began([1; 32], tell, now);
        m.turn_on([1; 32]);
        (m, desk, t, now)
    }

    const SEC: Duration = Duration::from_secs(1);

    #[test]
    fn the_viewer_gets_the_desktop_back_unlocked() {
        let (mut m, desk, t, now) = machine(true);
        m.tick(now);
        assert!(desk.lock().unwrap().black);
        m.turn_off();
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
    fn the_way_out_works_without_a_lock_too() {
        let (mut m, desk, t, now) = machine(false);
        desk.lock().unwrap().event = Some(Event::TakenBack);
        m.tick(now);
        m.turn_off(); // the viewer can't cut it short
        m.tick(now + LOCK_LIMIT - SEC);
        assert!(desk.lock().unwrap().black);
        m.tick(now + LOCK_LIMIT);
        assert!(!desk.lock().unwrap().black);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_NOT_LOCKED)]);
    }

    #[test]
    fn a_short_interruption_shows_nothing() {
        let (mut m, desk, t, now) = machine(true);
        m.ended(now);
        m.tick(now + GRACE - SEC);
        let (again, tell) = told();
        m.began([1; 32], tell, now + GRACE - SEC);
        m.tick(now + GRACE * 3);
        assert!(desk.lock().unwrap().black);
        assert_eq!(*again.lock().unwrap(), [(true, PRIVACY_ASKED)]);
        assert_eq!(t.lock().unwrap().len(), 1, "the old session hears nothing more");
    }

    #[test]
    fn a_viewer_that_stays_away_leaves_a_locked_computer() {
        let (mut m, desk, _, now) = machine(true);
        m.ended(now);
        m.tick(now + GRACE);
        m.tick(now + GRACE);
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
        assert!(m.off());
    }

    #[test]
    fn another_viewer_never_gets_the_unlocked_desktop() {
        let (mut m, desk, _, now) = machine(true);
        m.ended(now);
        let (other, tell) = told();
        m.began([2; 32], tell, now);
        m.tick(now);
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
        assert_eq!(*other.lock().unwrap(), [(false, PRIVACY_LOCKED)]);
    }

    #[test]
    fn a_session_that_does_not_know_it_waits_for_the_lock() {
        let desk = Arc::new(Mutex::new(Desk { locks: true, ..Default::default() }));
        let p = Privacy::start(Box::new(Fake(desk.clone())), || None);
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
        m.turn_on([1; 32]);
        assert_eq!(t.lock().unwrap()[1..], [(false, PRIVACY_LOCKED), (false, PRIVACY_LOCKED)], "nothing to hide behind a lock");
    }

    #[test]
    fn says_when_it_is_not_possible() {
        let desk = Arc::new(Mutex::new(Desk { fails: true, ..Default::default() }));
        let mut m = Machine { curtain: Box::new(Fake(desk)), state: State::Off, tell: None, guard: || None, guarded: None };
        let (t, tell) = told();
        m.began([1; 32], tell, Instant::now());
        m.turn_on([1; 32]);
        assert_eq!(*t.lock().unwrap(), [(false, PRIVACY_FAILED)]);
        assert!(m.off());
    }

    #[test]
    fn quitting_waits_for_the_lock() {
        let desk = Arc::new(Mutex::new(Desk { locks: true, ..Default::default() }));
        let p = Privacy::start(Box::new(Fake(desk.clone())), || None);
        p.finish(); // nothing to do: at once
        p.switch([1; 32], true);
        p.finish();
        assert_eq!(desk.lock().unwrap().log, ["black", "lock", "shown"]);
    }

    #[test]
    fn the_guard_only_stays_quiet_when_it_is_told() {
        assert!(told_over(&[OVER][..]));
        assert!(!told_over(&[][..]), "the host is gone");
        assert!(!told_over(&b"x"[..]));
    }
}

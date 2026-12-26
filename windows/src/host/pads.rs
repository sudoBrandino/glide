//! Game controllers of one session (PROTOCOL.md §11, docs/design/CONTROLLERS.md): the viewer's controllers
//! become virtual ones here, through a platform's `PadDesk`. One thread does it all, so that plugging one
//! in, which takes a moment, never holds up the keyboard and mouse.
//!
//! What a viewer holds down is let go when it says so, when it falls silent, when the screen takes no input,
//! and when the session ends (then the controllers are unplugged too).

use super::fit::keeper::note_remote_input;
use super::log;
use crate::net::Sender;
use crate::pads::{PadKind, PadMsg, PadState, EXPIRE_AFTER, PADS_IMPOSSIBLE, PADS_MAX, PADS_MISSING, PADS_OFF, PADS_OK, PAD_CONNECTED, PAD_FAILED, PAD_FEATURE_RUMBLE, PAD_TOO_MANY, RUMBLE_REPEAT};
use crate::protocol::{HostMsg, CAP_GAMEPADS};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// host.json `"controllers": {"enabled": true}`.
pub fn enabled_in(c: &super::trust::HostConfig) -> bool {
    c.extra.get("controllers").and_then(|v| v.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(true)
}

/// Whether this computer can present controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    /// This many at once.
    Yes(u8),
    /// It could; for the log, what is missing and what helps.
    Missing(String),
    No,
}

/// What games set the motors to: the strong and the weak one.
pub type Rumble = Box<dyn Fn(u16, u16) + Send + Sync>;

pub trait PadDesk: Send + Sync {
    /// Asked when a session starts.
    fn support(&self) -> Support;
    /// Plugs in a controller, at rest. `rumble` is called from any thread, also with what was set already.
    fn plug(&self, kind: PadKind, rumble: Rumble) -> Result<Box<dyn VirtualPad>, String>;
}

/// Dropping it unplugs it; `rumble` isn't called any more after that.
pub trait VirtualPad: Send {
    fn set(&mut self, state: &PadState) -> Result<(), String>;
}

enum Cmd {
    Viewer(PadMsg),
    ReleaseAll,
    /// From the `plug`-th controller plugged in.
    Rumble { plug: u64, strong: u16, weak: u16 },
    /// Only wakes the thread up: `ended` counts.
    End,
}

/// The running part of a session. Dropping it unplugs everything and waits for that.
pub struct SessionPads {
    cmds: mpsc::Sender<Cmd>,
    /// How many messages of the viewer the thread hasn't taken yet.
    waiting: Arc<AtomicUsize>,
    /// `Cmd::ReleaseAll` was the last one, so that another one changes nothing.
    released: Mutex<bool>,
    /// Beside the queue, so that nothing that still waits in it holds up the end.
    ended: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

/// Most messages of the viewer that may wait for the thread, which waits itself while a controller is plugged in or the
/// line is slow. A viewer says what is held down again and again, and what it doesn't is let go of (`EXPIRE_AFTER`), so
/// a state can be left out.
const WAITING_MAX: usize = 4096;
/// And this many that aren't states.
const WAITING_MORE: usize = 256;

impl SessionPads {
    /// Tells a viewer that asks what is possible here, and starts if anything is. `no_input`: the screen takes
    /// none now (§3.7); whoever sets it calls `release_all` after that.
    pub fn start(id: u64, desk: Option<Arc<dyn PadDesk>>, on: bool, caps: u32, tx: &Sender, no_input: impl Fn() -> bool + Send + 'static) -> Option<SessionPads> {
        if caps & CAP_GAMEPADS == 0 {
            return None;
        }
        let support = match &desk {
            _ if !on => None,
            Some(d) => Some(d.support()),
            None => Some(Support::No),
        };
        let (status, max) = match &support {
            Some(Support::Yes(n)) => (PADS_OK, (*n).min(PADS_MAX)),
            Some(Support::Missing(what)) => {
                log(&format!("session {id}: no game controllers: {what}"));
                (PADS_MISSING, 0)
            }
            Some(Support::No) => (PADS_IMPOSSIBLE, 0),
            None => (PADS_OFF, 0),
        };
        let features = if status == PADS_OK { PAD_FEATURE_RUMBLE } else { 0 };
        let _ = tx.send_plaintext(&HostMsg::Pad(PadMsg::Caps { status, max_pads: max, features }).encode());
        let desk = desk.filter(|_| status == PADS_OK)?;
        let (cmds, rx) = mpsc::channel();
        let (tx, back, ended) = (tx.clone(), cmds.clone(), Arc::new(AtomicBool::new(false)));
        let (over, waiting) = (ended.clone(), Arc::<AtomicUsize>::default());
        let taken = waiting.clone();
        let thread = thread::Builder::new().name("glide-pads".into()).spawn(move || {
            let send = move |m| drop(tx.send_plaintext(&HostMsg::Pad(m).encode()));
            Pads { id, desk, max, send, back, no_input, pads: BTreeMap::new(), plugged: 0, failures: 0 }.run(rx, &taken, &over);
        });
        Some(SessionPads { cmds, waiting, released: Mutex::new(false), ended, thread: thread.ok() })
    }

    pub fn on_message(&self, m: PadMsg) {
        let max = if matches!(m, PadMsg::State { .. }) { WAITING_MAX } else { WAITING_MAX + WAITING_MORE };
        let mut released = self.released.lock().unwrap();
        if self.waiting.load(Ordering::Relaxed) >= max {
            return;
        }
        *released = false;
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let _ = self.cmds.send(Cmd::Viewer(m));
    }

    pub fn release_all(&self) {
        let mut released = self.released.lock().unwrap();
        if !std::mem::replace(&mut *released, true) {
            let _ = self.cmds.send(Cmd::ReleaseAll);
        }
    }
}

impl Drop for SessionPads {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        let _ = self.cmds.send(Cmd::End);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Pad {
    device: Box<dyn VirtualPad>,
    plug: u64,
    state: PadState,
    heard: Instant,
    rumbles: bool,
    motors: (u16, u16),
    /// The viewer was told about the motors.
    told: Instant,
}

struct Pads<S, N> {
    id: u64,
    desk: Arc<dyn PadDesk>,
    max: u8,
    send: S,
    back: mpsc::Sender<Cmd>,
    no_input: N,
    pads: BTreeMap<u8, Pad>,
    /// How many were plugged in so far: tells a new controller from an earlier one with its number.
    plugged: u64,
    failures: u32,
}

impl<S: Fn(PadMsg), N: Fn() -> bool> Pads<S, N> {
    fn run(mut self, rx: mpsc::Receiver<Cmd>, waiting: &AtomicUsize, ended: &AtomicBool) {
        loop {
            let next = match self.pads.is_empty() {
                true => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                false => rx.recv_timeout(Duration::from_millis(250)),
            };
            if ended.load(Ordering::SeqCst) {
                return;
            }
            match next {
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Ok(c) => {
                    if matches!(c, Cmd::Viewer(_)) {
                        waiting.fetch_sub(1, Ordering::Relaxed);
                    }
                    self.on(c, Instant::now());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            self.tick(Instant::now());
        }
    }

    fn on(&mut self, c: Cmd, now: Instant) {
        match c {
            Cmd::Viewer(PadMsg::Attach { pad, kind, features }) => {
                self.pads.remove(&pad);
                let result = if self.pads.len() >= usize::from(self.max) { PAD_TOO_MANY } else { self.plug(pad, kind, features, now) };
                (self.send)(PadMsg::Result { pad, result });
            }
            Cmd::Viewer(PadMsg::State { pad, state }) => {
                if let Some(p) = self.pads.get_mut(&pad) {
                    p.heard = now;
                    if !(self.no_input)() {
                        self.set(pad, state);
                    }
                }
            }
            Cmd::Viewer(PadMsg::Detach { pad }) => {
                if self.pads.remove(&pad).is_some() {
                    log(&format!("session {}: controller {pad} disconnected", self.id));
                }
            }
            // Only a host says these.
            Cmd::Viewer(PadMsg::Caps { .. } | PadMsg::Rumble { .. } | PadMsg::Result { .. }) | Cmd::End => {}
            Cmd::ReleaseAll => {
                for pad in self.pads.keys().copied().collect::<Vec<_>>() {
                    self.set(pad, PadState::default());
                }
            }
            Cmd::Rumble { plug, strong, weak } => {
                if let Some(pad) = self.pads.iter().find(|(_, p)| p.plug == plug && p.motors != (strong, weak)).map(|(n, _)| *n) {
                    self.rumble(pad, (strong, weak), now);
                }
            }
        }
    }

    fn plug(&mut self, pad: u8, kind: PadKind, features: u32, now: Instant) -> u8 {
        self.plugged += 1;
        let (plug, back) = (self.plugged, self.back.clone());
        let rumble = Box::new(move |strong, weak| drop(back.send(Cmd::Rumble { plug, strong, weak })));
        match self.desk.plug(kind, rumble) {
            Ok(device) => {
                log(&format!("session {}: controller {pad} connected ({kind:?})", self.id));
                let rumbles = features & PAD_FEATURE_RUMBLE != 0;
                self.pads.insert(pad, Pad { device, plug, state: PadState::default(), heard: now, rumbles, motors: (0, 0), told: now });
                PAD_CONNECTED
            }
            Err(e) => {
                self.failed(pad, &e);
                PAD_FAILED
            }
        }
    }

    fn set(&mut self, pad: u8, state: PadState) {
        let Some(p) = self.pads.get_mut(&pad).filter(|p| p.state != state) else { return };
        p.state = state;
        // Programs like Steam make mouse input of it.
        note_remote_input();
        if let Err(e) = p.device.set(&state) {
            self.pads.remove(&pad);
            self.failed(pad, &e);
            (self.send)(PadMsg::Result { pad, result: PAD_FAILED });
        }
    }

    fn rumble(&mut self, pad: u8, motors: (u16, u16), now: Instant) {
        let Some(p) = self.pads.get_mut(&pad) else { return };
        (p.motors, p.told) = (motors, now);
        if p.rumbles {
            (self.send)(PadMsg::Rumble { pad, strong: motors.0, weak: motors.1 });
        }
    }

    fn tick(&mut self, now: Instant) {
        for pad in self.pads.keys().copied().collect::<Vec<_>>() {
            let p = &self.pads[&pad];
            let silent = now.saturating_duration_since(p.heard) >= EXPIRE_AFTER;
            if silent && !p.state.at_rest() {
                log(&format!("session {}: nothing from controller {pad} for {} s; letting go of it", self.id, EXPIRE_AFTER.as_secs()));
                self.set(pad, PadState::default());
                self.rumble(pad, (0, 0), now);
            } else if p.motors != (0, 0) && now.saturating_duration_since(p.told) >= RUMBLE_REPEAT {
                self.rumble(pad, p.motors, now);
            }
        }
    }

    fn failed(&mut self, pad: u8, e: &str) {
        self.failures += 1;
        if self.failures <= 20 || self.failures.is_power_of_two() {
            log(&format!("session {}: controller {pad}: {e}", self.id));
        }
    }
}

/// `PadDesk` for tests: what was plugged in, and how it is now.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Desk {
        pub states: Mutex<Vec<Option<PadState>>>,
        pub kinds: Mutex<Vec<PadKind>>,
        pub rumbles: Mutex<Vec<Arc<Rumble>>>,
        pub broken: AtomicBool,
    }

    struct Device(Arc<Desk>, usize);

    impl PadDesk for Arc<Desk> {
        fn support(&self) -> Support {
            Support::Yes(2)
        }
        fn plug(&self, kind: PadKind, rumble: Rumble) -> Result<Box<dyn VirtualPad>, String> {
            if self.broken.load(Ordering::SeqCst) {
                return Err("no driver".into());
            }
            let mut s = self.states.lock().unwrap();
            s.push(Some(PadState::default()));
            self.kinds.lock().unwrap().push(kind);
            self.rumbles.lock().unwrap().push(Arc::new(rumble));
            Ok(Box::new(Device(self.clone(), s.len() - 1)))
        }
    }

    impl VirtualPad for Device {
        fn set(&mut self, state: &PadState) -> Result<(), String> {
            if self.0.broken.load(Ordering::SeqCst) {
                return Err("unplugged".into());
            }
            self.0.states.lock().unwrap()[self.1] = Some(*state);
            Ok(())
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            self.0.states.lock().unwrap()[self.1] = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Desk;
    use super::*;
    use crate::pads::button::*;

    type Sent = Arc<Mutex<Vec<PadMsg>>>;

    struct Rig {
        desk: Arc<Desk>,
        sent: Sent,
        blocked: Arc<AtomicBool>,
        rx: mpsc::Receiver<Cmd>,
        pads: Pads<Box<dyn Fn(PadMsg)>, Box<dyn Fn() -> bool>>,
        t: Instant,
    }

    impl Rig {
        fn new() -> Rig {
            let (desk, sent, blocked) = (Arc::new(Desk::default()), Sent::default(), Arc::new(AtomicBool::new(false)));
            let (back, rx) = mpsc::channel();
            let (out, b) = (sent.clone(), blocked.clone());
            let send: Box<dyn Fn(PadMsg)> = Box::new(move |m| out.lock().unwrap().push(m));
            let no_input: Box<dyn Fn() -> bool> = Box::new(move || b.load(Ordering::SeqCst));
            let pads = Pads { id: 1, desk: Arc::new(desk.clone()), max: 2, send, back, no_input, pads: BTreeMap::new(), plugged: 0, failures: 0 };
            Rig { desk, sent, blocked, rx, pads, t: Instant::now() }
        }
        fn viewer(&mut self, m: PadMsg) {
            self.pads.on(Cmd::Viewer(m), self.t);
        }
        fn attach(&mut self, pad: u8) {
            self.viewer(PadMsg::Attach { pad, kind: PadKind::PlayStation, features: PAD_FEATURE_RUMBLE });
        }
        fn state(&mut self, pad: u8, buttons: u32) {
            self.viewer(PadMsg::State { pad, state: PadState { buttons, left_x: 100, ..Default::default() } });
        }
        fn shake(&mut self, plug: usize, strong: u16) {
            (self.desk.rumbles.lock().unwrap()[plug])(strong, 0);
            while let Ok(c) = self.rx.try_recv() {
                self.pads.on(c, self.t);
            }
        }
        fn after(&mut self, ms: u64) {
            self.t += Duration::from_millis(ms);
            self.pads.tick(self.t);
        }
        fn sent(&self) -> Vec<PadMsg> {
            std::mem::take(&mut *self.sent.lock().unwrap())
        }
        /// The buttons of each controller ever plugged in; None = unplugged.
        fn buttons(&self) -> Vec<Option<u32>> {
            self.desk.states.lock().unwrap().iter().map(|s| s.map(|s| s.buttons)).collect()
        }
    }

    #[test]
    fn controllers_come_play_and_go() {
        let mut r = Rig::new();
        r.state(3, SOUTH); // not attached
        r.attach(3);
        r.attach(0);
        r.attach(7);
        let result = |pad, result| PadMsg::Result { pad, result };
        assert_eq!(r.sent(), [result(3, PAD_CONNECTED), result(0, PAD_CONNECTED), result(7, PAD_TOO_MANY)]);
        r.state(3, SOUTH);
        r.state(0, UP);
        r.state(7, EAST);
        assert_eq!(r.buttons(), [Some(SOUTH), Some(UP)]);
        // One that comes again replaces its predecessor, at rest.
        r.attach(3);
        assert_eq!(r.buttons(), [None, Some(UP), Some(0)]);
        r.viewer(PadMsg::Detach { pad: 0 });
        r.viewer(PadMsg::Detach { pad: 0 });
        r.attach(7);
        assert_eq!(r.buttons(), [None, None, Some(0), Some(0)]);
        assert_eq!(*r.desk.kinds.lock().unwrap(), [PadKind::PlayStation; 4]);
        drop(r.pads);
        assert!(r.desk.states.lock().unwrap().iter().all(Option::is_none), "the session's end unplugs them");
    }

    #[test]
    fn nothing_stays_pressed() {
        let mut r = Rig::new();
        r.attach(0);
        r.state(0, SOUTH);
        r.after(1900);
        assert_eq!(r.buttons(), [Some(SOUTH)]);
        r.state(0, SOUTH); // the viewer's confirmation
        r.after(1900);
        assert_eq!(r.buttons(), [Some(SOUTH)]);
        r.after(100);
        assert_eq!(r.buttons(), [Some(0)], "the viewer fell silent");
        assert_eq!(r.desk.states.lock().unwrap()[0], Some(PadState::default()), "the stick too");
        r.state(0, EAST);
        r.pads.on(Cmd::ReleaseAll, r.t);
        assert_eq!(r.buttons(), [Some(0)]);
        // A screen that takes no input: nothing, until it is gone.
        r.state(0, EAST);
        r.blocked.store(true, Ordering::SeqCst);
        r.pads.on(Cmd::ReleaseAll, r.t);
        r.state(0, WEST);
        assert_eq!(r.buttons(), [Some(0)]);
        r.attach(1);
        assert_eq!(r.buttons(), [Some(0), Some(0)], "it can still be plugged in");
        r.blocked.store(false, Ordering::SeqCst);
        r.state(0, WEST);
        assert_eq!(r.buttons(), [Some(WEST), Some(0)]);
    }

    #[test]
    fn the_motors_are_repeated_and_stopped() {
        let mut r = Rig::new();
        r.attach(0);
        r.viewer(PadMsg::Attach { pad: 1, kind: PadKind::Unknown, features: 0 });
        r.sent();
        let m = |strong| PadMsg::Rumble { pad: 0, strong, weak: 0 };
        r.shake(1, 9); // this one has no motors
        assert_eq!(r.sent(), []);
        r.shake(0, 500);
        r.shake(0, 500);
        assert_eq!(r.sent(), [m(500)]);
        r.state(0, SOUTH);
        r.after(900);
        assert_eq!(r.sent(), []);
        r.after(100);
        assert_eq!(r.sent(), [m(500)]);
        r.after(1000);
        assert_eq!(r.sent(), [m(0)], "the viewer fell silent");
        r.after(1000);
        assert_eq!(r.sent(), []);
        // What an unplugged controller's game still wants shakes nobody else's.
        r.attach(0);
        r.sent();
        r.shake(0, 700);
        assert_eq!(r.sent(), []);
        r.shake(2, 700);
        assert_eq!(r.sent(), [m(700)]);
    }

    #[test]
    fn a_broken_driver_is_told() {
        let mut r = Rig::new();
        r.attach(0);
        r.desk.broken.store(true, Ordering::SeqCst);
        r.state(0, SOUTH);
        r.state(0, EAST);
        r.attach(1);
        let result = |pad, result| PadMsg::Result { pad, result };
        assert_eq!(r.sent(), [result(0, PAD_CONNECTED), result(0, PAD_FAILED), result(1, PAD_FAILED)]);
        assert_eq!(r.buttons(), [None]);
    }

    #[test]
    fn what_waits_for_the_thread_has_a_limit() {
        let hold = Arc::new(Mutex::new(()));
        let h = hold.clone();
        let desk = Arc::new(Desk::default());
        let ((cmds, rx), waiting, ended) = (mpsc::channel(), Arc::<AtomicUsize>::default(), Arc::new(AtomicBool::new(false)));
        let pads = Pads { id: 1, desk: Arc::new(desk.clone()), max: 2, send: move |_| drop(h.lock().unwrap()), back: cmds.clone(), no_input: || false, pads: BTreeMap::new(), plugged: 0, failures: 0 };
        let (taken, over) = (waiting.clone(), ended.clone());
        let thread = Some(thread::spawn(move || pads.run(rx, &taken, &over)));
        let s = SessionPads { cmds, waiting, released: Mutex::new(false), ended, thread };
        let held = hold.lock().unwrap(); // let go of before `s`, whose end waits for the thread
        let attach = |pad| s.on_message(PadMsg::Attach { pad, kind: PadKind::Xbox, features: 0 });
        attach(0);
        let end = Instant::now() + Duration::from_secs(10);
        while s.waiting.load(Ordering::Relaxed) > 0 {
            assert!(Instant::now() < end);
            thread::yield_now();
        }
        // The line is slow, and the thread waits for it.
        for i in 1..2 * WAITING_MAX as u32 {
            s.on_message(PadMsg::State { pad: 0, state: PadState { buttons: i, ..Default::default() } });
        }
        assert_eq!(s.waiting.load(Ordering::Relaxed), WAITING_MAX);
        // These still count.
        attach(1);
        s.release_all();
        s.release_all();
        drop(held);
        while *desk.states.lock().unwrap() != [Some(PadState::default()); 2] {
            assert!(Instant::now() < end);
            thread::yield_now();
        }
    }
}

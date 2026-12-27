//! Power commands and the privacy screen of one session (docs/PROTOCOL.md §12): what the viewer is
//! offered, and what happens to what it asks for. The system's part is a [`PowerDesk`].

use super::gate::{Allows, Gate};
use super::log;
use super::privacy::{self, Curtain};
use super::trust::HostConfig;
use crate::cloud::audit::AuditQueue;
use crate::cloud::Permissions;
use crate::net::Sender;
use crate::power::*;
use crate::protocol::{HostMsg, CAP_POWER};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// host.json `"power": {"enabled": true}` and `"privacyScreen": {"enabled": true}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerOptions {
    pub commands: bool,
    pub privacy: bool,
}

/// What host.json says now. Asked again while a session runs: somebody at the computer who turns this
/// off means the viewer that is connected, too.
pub type Switches = Arc<dyn Fn() -> PowerOptions + Send + Sync>;

/// Keeps the last answer while the file can't be read.
pub fn switches(path: std::path::PathBuf, now: PowerOptions) -> Switches {
    let last = Mutex::new(now);
    Arc::new(move || {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(c) = HostConfig::load(&path) {
            *last = PowerOptions::from_config(&c);
        }
        *last
    })
}

/// Saves one of the two (`"power"`, `"privacyScreen"`) and keeps the rest of the file.
pub fn save_switch(store: &super::trust::TrustStore, key: &str, on: bool) -> Result<(), String> {
    store.update(|c| {
        let before = c.extra.get(key).cloned();
        let mut v = before.clone().filter(|v| v.is_object()).unwrap_or_else(|| serde_json::json!({}));
        v["enabled"] = on.into();
        let changed = before.as_ref() != Some(&v);
        c.extra.insert(key.into(), v);
        ((), changed)
    })
}

impl PowerOptions {
    pub fn from_config(c: &HostConfig) -> PowerOptions {
        let on = |key: &str| c.extra.get(key).and_then(|v| v.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(true);
        PowerOptions { commands: on("power"), privacy: on("privacyScreen") }
    }
}

/// What the system can do. Everything here may take a moment.
pub trait PowerDesk: Send + Sync {
    /// Bits of the actions that work without a question at the computer.
    fn actions(&self) -> u8;
    /// Err = `STATUS_*`.
    fn act(&self, a: Action) -> Result<(), u8>;
    /// `PRIVACY_*` bits; 0 = none here.
    fn privacy(&self) -> u8;
    fn curtain(&self) -> Box<dyn Curtain>;
    fn cards(&self) -> Vec<Card>;
    /// Before the session or the computer may end: a privacy screen is over, and the computer locked first.
    fn end_privacy(&self) {
        privacy::quit();
    }
}

/// After a command that was accepted, the next one has to wait.
const PAUSE: Duration = Duration::from_secs(2);
/// How often a session looks whether the computer's owner changed the switches.
const LOOK: Duration = Duration::from_secs(1);
/// For the answer to reach the viewer before the system stops the network.
pub(super) const FLUSH: Duration = Duration::from_millis(400);

/// So many wait at most. Nobody asks faster, and each one takes a moment.
const WAITING: usize = 16;

enum Ask {
    Command(u8),
    Privacy(bool),
}

/// What goes to the viewer, sent by a thread of its own: a viewer that reads slowly or not at all must not
/// hold up the privacy screen, or a switch that somebody at the computer turned off.
#[derive(Default)]
struct Outbox {
    /// And whether nothing more comes.
    waiting: Mutex<(VecDeque<HostMsg>, bool)>,
    more: Condvar,
}

impl Outbox {
    fn open(tx: Sender) -> std::io::Result<Arc<Outbox>> {
        let out = Arc::new(Outbox::default());
        let from = out.clone();
        let send = move || {
            while let Some(m) = from.next() {
                let _ = tx.send_plaintext(&m.encode());
            }
        };
        std::thread::Builder::new().name("glide-power-out".into()).spawn(send)?;
        Ok(out)
    }

    fn lock(&self) -> MutexGuard<'_, (VecDeque<HostMsg>, bool)> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next(&self) -> Option<HostMsg> {
        let mut g = self.lock();
        while g.0.is_empty() && !g.1 {
            g = self.more.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.0.pop_front()
    }

    fn send(&self, m: HostMsg) {
        let mut g = self.lock();
        // Of a state, only the latest counts.
        if !matches!(m, HostMsg::PowerResult { .. }) {
            g.0.retain(|old| std::mem::discriminant(old) != std::mem::discriminant(&m));
        } else if g.0.len() >= 2 * WAITING {
            return;
        }
        g.0.push_back(m);
        self.more.notify_one();
    }

    fn close(&self) {
        self.lock().1 = true;
        self.more.notify_one();
    }
}

/// Ends with the session: dropping it waits until a command that runs has been given to the system.
pub struct SessionPower {
    tx: Option<mpsc::SyncSender<Ask>>,
    /// The session is over: what still waits isn't done any more.
    over: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl SessionPower {
    /// None: the viewer doesn't know it, or may only watch.
    #[allow(clippy::too_many_arguments)]
    pub fn start(id: u64, desk: Arc<dyn PowerDesk>, switches: Switches, caps: u32, perms: Option<Permissions>, unlocks: bool, viewer: [u8; 32], audit: Option<(Arc<AuditQueue>, String)>, gate: Gate, tx: Sender, stop: Arc<AtomicBool>) -> Option<SessionPower> {
        if caps & CAP_POWER == 0 || perms.is_some_and(|p| !p.control) {
            return None;
        }
        let (ask, asked) = mpsc::sync_channel(WAITING);
        let out = Outbox::open(tx).ok()?;
        let over = Arc::new(AtomicBool::new(false));
        let ended = over.clone();
        let relayed = perms.is_some();
        // Where somebody at the computer is asked first, nothing is allowed until then.
        let asked_here = gate.clone();
        let switches = move || match asked_here.allows() {
            Allows::Everything => (true, switches()),
            _ => (false, PowerOptions { commands: false, privacy: false }),
        };
        let work = move || {
            let mut w = Worker { id, desk, o: switches().1, caps: PowerCaps::default(), out: out.clone(), audit, gate, stop, accepted: None };
            let mut screen: Option<&'static privacy::Privacy> = None;
            // Whether the viewer was told what there is. Until it is allowed, nothing: an empty offer would make it
            // forget the network cards it has.
            let (mut first, mut told) = (true, false);
            loop {
                let next = if first { Err(mpsc::RecvTimeoutError::Timeout) } else { asked.recv_timeout(LOOK) };
                if matches!(next, Err(mpsc::RecvTimeoutError::Disconnected)) || ended.load(Ordering::SeqCst) || w.stop.load(Ordering::SeqCst) {
                    break;
                }
                let (open, o) = switches();
                first = false;
                if (open && !told) || o != w.o {
                    told = true;
                    w.o = o;
                    w.caps = if open { offer(&*w.desk, o, unlocks, relayed) } else { PowerCaps::default() };
                    w.out.send(HostMsg::PowerCaps(w.caps.clone()));
                    match screen {
                        None if w.caps.hides_screen() => {
                            let p = privacy::host(|| w.desk.curtain());
                            p.began(viewer, id, w.tells(), w.notes());
                            screen = Some(p);
                        }
                        Some(p) if !o.privacy => p.forbid(),
                        _ => {}
                    }
                }
                match next {
                    Ok(Ask::Command(a)) => w.command(a),
                    // Off always works.
                    Ok(Ask::Privacy(on)) => match screen.filter(|_| !on || w.caps.hides_screen()) {
                        Some(p) => {
                            log(&format!("session {id}: the viewer turns the privacy screen {}", if on { "on" } else { "off" }));
                            p.switch(viewer, on);
                        }
                        None => w.out.send(HostMsg::PrivacyState { on: false, reason: if o.privacy { PRIVACY_FAILED } else { PRIVACY_NOT_ALLOWED } }),
                    },
                    Err(_) => {}
                }
            }
            if let Some(p) = screen {
                p.ended(id);
            }
            w.out.close();
        };
        let worker = std::thread::Builder::new().name("glide-power".into()).spawn(work).ok()?;
        Some(SessionPower { tx: Some(ask), over, worker: Some(worker) })
    }

    pub fn command(&self, action: u8) {
        self.ask(Ask::Command(action));
    }

    pub fn privacy(&self, on: bool) {
        self.ask(Ask::Privacy(on));
    }

    fn ask(&self, a: Ask) {
        if let Some(t) = &self.tx {
            let _ = t.try_send(a);
        }
    }
}

impl Drop for SessionPower {
    fn drop(&mut self) {
        self.over.store(true, Ordering::SeqCst);
        self.tx = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn offer(desk: &dyn PowerDesk, o: PowerOptions, unlocks: bool, relayed: bool) -> PowerCaps {
    PowerCaps {
        actions: if o.commands { desk.actions() } else { 0 },
        flags: if unlocks { UNLOCKS } else { 0 },
        privacy: if o.privacy { desk.privacy() } else { 0 },
        // A computer reached through a relay isn't in the viewer's network.
        cards: if o.commands && !relayed { best_cards(desk.cards()) } else { Vec::new() },
    }
}

struct Worker {
    id: u64,
    desk: Arc<dyn PowerDesk>,
    o: PowerOptions,
    caps: PowerCaps,
    out: Arc<Outbox>,
    audit: Option<(Arc<AuditQueue>, String)>,
    gate: Gate,
    stop: Arc<AtomicBool>,
    accepted: Option<Instant>,
}

impl Worker {
    fn tells(&self) -> privacy::Tell {
        let (out, gate) = (self.out.clone(), self.gate.clone());
        Arc::new(move |on, reason| {
            // Whoever isn't allowed in any more hears only that (`gate`), and that it is over.
            let reason = if on || gate.allows() == Allows::Everything { reason } else { PRIVACY_NOT_ALLOWED };
            out.send(HostMsg::PrivacyState { on, reason });
        })
    }

    /// For the organization. It outlives the session.
    fn notes(&self) -> Option<privacy::Note> {
        let (q, session) = self.audit.clone()?;
        Some(Arc::new(move |on, reason| q.privacy_screen(&session, (!on).then(|| privacy_audit_name(reason)))))
    }

    fn command(&mut self, wire: u8) {
        let result = |status| HostMsg::PowerResult { action: wire, status };
        let a = match Action::from_wire(wire) {
            _ if !self.o.commands => return self.out.send(result(STATUS_NOT_ALLOWED)),
            Some(a) if self.caps.has(a) => a,
            _ => return self.out.send(result(STATUS_NOT_POSSIBLE)),
        };
        if self.accepted.is_some_and(|t| t.elapsed() < PAUSE) {
            return self.out.send(result(STATUS_FAILED));
        }
        self.accepted = Some(Instant::now());
        log(&format!("session {}: the viewer asked for: {}", self.id, a.name()));
        if let Some((q, session)) = &self.audit {
            q.power(session, a.audit_name());
        }
        self.out.send(result(STATUS_OK));
        std::thread::sleep(FLUSH);
        if a == Action::Sleep {
            // The network may stop in the middle of anything.
            self.stop.store(true, Ordering::SeqCst);
        }
        if a.ends_session() {
            // A program with unsaved work can stop a restart when Glide is gone already, and with it what
            // would lock the desktop.
            self.desk.end_privacy();
        }
        if let Err(status) = self.desk.act(a) {
            log(&format!("session {}: {}: the system didn't do it (status {status})", self.id, a.name()));
            self.out.send(result(status));
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::host::privacy::{Event, LockScreen};

    /// Remembers what it was asked for, and does nothing.
    #[derive(Default)]
    pub struct FakeDesk {
        pub done: Mutex<Vec<Action>>,
        /// How many of them were done when a privacy screen was ended.
        pub hid_nothing_after: Mutex<Vec<usize>>,
    }

    /// The privacy screen is there once for the whole program and belongs to its latest session. So tests with
    /// sessions that have one take turns.
    pub fn my_turn() -> MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct NoCurtain;
    impl Curtain for NoCurtain {
        fn cover(&mut self) -> Result<(), String> {
            Err("a test".into())
        }
        fn uncover(&mut self) {}
        fn gone(&mut self) -> bool {
            true
        }
        fn event(&mut self) -> Option<Event> {
            None
        }
        fn lock(&mut self, _: u32) {}
        fn locked(&mut self) -> Option<bool> {
            Some(false)
        }
        fn lock_screen(&mut self) -> LockScreen {
            LockScreen::Unknown
        }
    }

    impl PowerDesk for FakeDesk {
        fn actions(&self) -> u8 {
            Action::Lock.bit() | Action::Sleep.bit() | Action::Restart.bit()
        }
        fn act(&self, a: Action) -> Result<(), u8> {
            self.done.lock().unwrap().push(a);
            if a == Action::Restart { Err(STATUS_NEEDS_PERMISSION) } else { Ok(()) }
        }
        fn privacy(&self) -> u8 {
            PRIVACY_AVAILABLE | PRIVACY_LOCKS
        }
        fn curtain(&self) -> Box<dyn Curtain> {
            Box::new(NoCurtain)
        }
        fn cards(&self) -> Vec<Card> {
            vec![Card { mac: [2, 0, 0, 0, 0, 1], kind: CARD_WIRED, wake: WAKE_ON, ip: [192, 168, 1, 50].into() }]
        }
        fn end_privacy(&self) {
            let n = self.done.lock().unwrap().len();
            self.hid_nothing_after.lock().unwrap().push(n);
        }
    }

    /// Takes nothing until it is told to go on.
    struct Stuck(mpsc::Receiver<()>, Arc<AtomicBool>);
    impl std::io::Write for Stuck {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.1.store(true, Ordering::SeqCst);
            let _ = self.0.recv();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn sender(w: impl std::io::Write + Send + 'static) -> Sender {
        Sender::with_writer(Box::new(w), None, crate::crypto::Sealer::new(&crate::udp::crypto::random_key()))
    }

    fn wait_for(what: &AtomicBool) {
        let since = Instant::now();
        while !what.load(Ordering::SeqCst) {
            assert!(since.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_viewer_that_does_not_read_holds_nothing_up() {
        let (go, stuck) = mpsc::channel();
        let writes = Arc::new(AtomicBool::new(false));
        let out = Outbox::open(sender(Stuck(stuck, writes.clone()))).unwrap();
        out.send(HostMsg::PowerCaps(PowerCaps::default()));
        wait_for(&writes);
        let (tells, (said, all_said)) = (out.clone(), mpsc::channel());
        std::thread::spawn(move || {
            for i in 0..1000 {
                tells.send(HostMsg::PrivacyState { on: i % 2 == 0, reason: 0 });
                tells.send(HostMsg::PowerResult { action: 0, status: 0 });
            }
            tells.send(HostMsg::PrivacyState { on: false, reason: PRIVACY_ENDED_LOCALLY });
            let _ = said.send(());
        });
        all_said.recv_timeout(Duration::from_secs(10)).expect("whoever tells the viewer something waits for it");
        let all = out.lock().0.clone();
        assert!(all.len() <= 2 * WAITING + 1, "{}", all.len());
        assert_eq!(all.iter().filter(|m| matches!(m, HostMsg::PrivacyState { .. })).collect::<Vec<_>>(), [&HostMsg::PrivacyState { on: false, reason: PRIVACY_ENDED_LOCALLY }]);
        out.close();
        drop(go);
    }

    #[test]
    fn nothing_waits_longer_than_its_session() {
        for by_stop in [true, false] {
            let (desk, stop) = (Arc::new(FakeDesk::default()), Arc::new(AtomicBool::new(false)));
            let (go, gate) = mpsc::channel::<()>();
            let (gate, reads) = (Mutex::new(gate), Arc::new(Mutex::new(0)));
            let count = reads.clone();
            // Reading the switches takes until `go` is dropped.
            let o: Switches = Arc::new(move || {
                *count.lock().unwrap() += 1;
                let _ = gate.lock().unwrap().recv();
                PowerOptions { commands: true, privacy: false }
            });
            let s = SessionPower::start(1, desk.clone(), o, CAP_POWER, None, true, [1; 32], None, Gate::default(), sender(std::io::sink()), stop.clone()).unwrap();
            for _ in 0..1000 {
                s.command(Action::Restart.wire());
            }
            if by_stop {
                stop.store(true, Ordering::SeqCst); // the pairing was removed
                drop(go);
                std::thread::sleep(Duration::from_millis(100));
                drop(s);
            } else {
                let end = std::thread::spawn(move || drop(s));
                std::thread::sleep(Duration::from_millis(100));
                drop(go);
                end.join().unwrap();
            }
            assert!(desk.done.lock().unwrap().is_empty());
            assert!(*reads.lock().unwrap() <= 3, "nor does it hold up the next session");
        }
    }

    #[test]
    fn an_organization_sees_what_was_done() {
        let q = Arc::new(AuditQueue::default());
        let (desk, stop) = (Arc::new(FakeDesk::default()), Arc::new(AtomicBool::new(false)));
        let o: Switches = Arc::new(|| PowerOptions { commands: true, privacy: false });
        let s = SessionPower::start(1, desk.clone(), o, CAP_POWER, None, true, [1; 32], Some((q.clone(), "ses_1".into())), Gate::default(), sender(std::io::sink()), stop).unwrap();
        s.command(Action::Lock.wire());
        s.command(Action::Lock.wire()); // too soon: not done, so not reported
        let since = Instant::now();
        while desk.done.lock().unwrap().is_empty() && since.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(s);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn the_switches_are_on_unless_turned_off() {
        let o = |json: &str| PowerOptions::from_config(&serde_json::from_str(json).unwrap());
        assert_eq!(o("{}"), PowerOptions { commands: true, privacy: true });
        assert_eq!(o(r#"{"power":{"enabled":false}}"#), PowerOptions { commands: false, privacy: true });
        assert_eq!(o(r#"{"privacyScreen":{"enabled":false}}"#), PowerOptions { commands: true, privacy: false });
        assert_eq!(o(r#"{"power":3,"privacyScreen":{}}"#), PowerOptions { commands: true, privacy: true });
    }

    #[test]
    fn a_switch_is_saved_and_read_again() {
        let dir = crate::cloud::store::temp_dir("power-switch");
        let path = dir.join("host.json");
        std::fs::write(&path, r#"{"port":7500,"power":{"later":1}}"#).unwrap();
        let all = PowerOptions { commands: true, privacy: true };
        let (store, read) = (crate::host::trust::TrustStore::new(Some(path.clone()), HostConfig::default()), switches(path.clone(), all));
        assert_eq!(read(), all);
        save_switch(&store, "power", false).unwrap();
        save_switch(&store, "privacyScreen", true).unwrap();
        assert_eq!(read(), PowerOptions { commands: false, privacy: true });
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"later\": 1") && text.contains("7500"), "{text}");
        std::fs::write(&path, "{torn").unwrap();
        assert_eq!(read(), PowerOptions { commands: false, privacy: true }, "off stays off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offers_only_what_is_allowed() {
        let on = PowerOptions { commands: true, privacy: true };
        let all = offer(&FakeDesk::default(), on, true, false);
        assert_eq!((all.actions, all.flags, all.privacy, all.cards.len()), (0b1011, UNLOCKS, PRIVACY_AVAILABLE | PRIVACY_LOCKS, 1));
        assert!(offer(&FakeDesk::default(), on, false, true).cards.is_empty(), "never through a relay");
        let off = offer(&FakeDesk::default(), PowerOptions { commands: false, privacy: false }, false, false);
        assert_eq!(off, PowerCaps::default());
    }
}

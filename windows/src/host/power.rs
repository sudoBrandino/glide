//! Power commands and the privacy screen of one session (docs/PROTOCOL.md §12): what the viewer is
//! offered, and what happens to what it asks for. The system's part is a [`PowerDesk`].

use super::log;
use super::privacy::{self, Curtain};
use super::trust::HostConfig;
use crate::cloud::Permissions;
use crate::net::Sender;
use crate::power::*;
use crate::protocol::{HostMsg, CAP_POWER};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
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
    let last = std::sync::Mutex::new(now);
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
}

/// After a command that was accepted, the next one has to wait.
const PAUSE: Duration = Duration::from_secs(2);
/// How often a session looks whether the computer's owner changed the switches.
const LOOK: Duration = Duration::from_secs(1);
/// For the answer to reach the viewer before the system stops the network.
const FLUSH: Duration = Duration::from_millis(400);

enum Ask {
    Command(u8),
    Privacy(bool),
}

/// Ends with the session: dropping it waits until a command that runs has been given to the system.
pub struct SessionPower {
    tx: Option<mpsc::Sender<Ask>>,
    worker: Option<JoinHandle<()>>,
}

impl SessionPower {
    /// None: the viewer doesn't know it, or may only watch.
    #[allow(clippy::too_many_arguments)]
    pub fn start(id: u64, desk: Arc<dyn PowerDesk>, switches: Switches, caps: u32, perms: Option<Permissions>, unlocks: bool, viewer: [u8; 32], tx: Sender, stop: Arc<AtomicBool>) -> Option<SessionPower> {
        if caps & CAP_POWER == 0 || perms.is_some_and(|p| !p.control) {
            return None;
        }
        let (ask, asked) = mpsc::channel();
        let relayed = perms.is_some();
        let work = move || {
            let mut w = Worker { id, desk, o: switches(), caps: PowerCaps::default(), tx, stop, accepted: None };
            let mut screen: Option<&'static privacy::Privacy> = None;
            let mut first = true;
            loop {
                let next = if first { Err(mpsc::RecvTimeoutError::Timeout) } else { asked.recv_timeout(LOOK) };
                if matches!(next, Err(mpsc::RecvTimeoutError::Disconnected)) {
                    break;
                }
                let o = switches();
                if std::mem::take(&mut first) || o != w.o {
                    w.o = o;
                    w.caps = offer(&*w.desk, o, unlocks, relayed);
                    w.send(&HostMsg::PowerCaps(w.caps.clone()));
                    match screen {
                        None if w.caps.hides_screen() => {
                            let p = privacy::host(|| w.desk.curtain());
                            let tx = w.tx.clone();
                            p.began(viewer, Arc::new(move |on, reason| drop(tx.send_plaintext(&HostMsg::PrivacyState { on, reason }.encode()))));
                            screen = Some(p);
                        }
                        Some(p) if !o.privacy => p.forbid(),
                        _ => {}
                    }
                }
                match (next, screen.filter(|_| w.caps.hides_screen())) {
                    (Ok(Ask::Command(a)), _) => w.command(a),
                    (Ok(Ask::Privacy(on)), Some(p)) => {
                        log(&format!("session {id}: the viewer turns the privacy screen {}", if on { "on" } else { "off" }));
                        p.switch(viewer, on);
                    }
                    (Ok(Ask::Privacy(_)), None) => w.send(&HostMsg::PrivacyState { on: false, reason: if o.privacy { PRIVACY_FAILED } else { PRIVACY_NOT_ALLOWED } }),
                    (Err(_), _) => {}
                }
            }
            if let Some(p) = screen {
                p.ended();
            }
        };
        let worker = std::thread::Builder::new().name("glide-power".into()).spawn(work).ok()?;
        Some(SessionPower { tx: Some(ask), worker: Some(worker) })
    }

    pub fn command(&self, action: u8) {
        self.ask(Ask::Command(action));
    }

    pub fn privacy(&self, on: bool) {
        self.ask(Ask::Privacy(on));
    }

    fn ask(&self, a: Ask) {
        if let Some(t) = &self.tx {
            let _ = t.send(a);
        }
    }
}

impl Drop for SessionPower {
    fn drop(&mut self) {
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
    tx: Sender,
    stop: Arc<AtomicBool>,
    accepted: Option<Instant>,
}

impl Worker {
    fn send(&self, m: &HostMsg) {
        let _ = self.tx.send_plaintext(&m.encode());
    }

    fn command(&mut self, wire: u8) {
        let result = |status| HostMsg::PowerResult { action: wire, status };
        let a = match Action::from_wire(wire) {
            _ if !self.o.commands => return self.send(&result(STATUS_NOT_ALLOWED)),
            Some(a) if self.caps.has(a) => a,
            _ => return self.send(&result(STATUS_NOT_POSSIBLE)),
        };
        if self.accepted.is_some_and(|t| t.elapsed() < PAUSE) {
            return self.send(&result(STATUS_FAILED));
        }
        self.accepted = Some(Instant::now());
        log(&format!("session {}: the viewer asked for: {}", self.id, a.name()));
        self.send(&result(STATUS_OK));
        std::thread::sleep(FLUSH);
        if a == Action::Sleep {
            // The network may stop in the middle of anything.
            self.stop.store(true, Ordering::SeqCst);
            privacy::quit();
        }
        if let Err(status) = self.desk.act(a) {
            log(&format!("session {}: {}: the system didn't do it (status {status})", self.id, a.name()));
            self.send(&result(status));
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::host::privacy::Event;
    use std::sync::Mutex;

    /// Remembers what it was asked for, and does nothing.
    #[derive(Default)]
    pub struct FakeDesk {
        pub done: Mutex<Vec<Action>>,
    }

    struct NoCurtain;
    impl Curtain for NoCurtain {
        fn cover(&mut self) -> Result<(), String> {
            Err("a test".into())
        }
        fn uncover(&mut self) {}
        fn event(&mut self) -> Option<Event> {
            None
        }
        fn lock(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn locked(&mut self) -> bool {
            false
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

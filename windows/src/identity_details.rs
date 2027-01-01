//! The app, the host and each viewer have separate lifetimes. The app asks
//! each process for its current checks. Dropping the link ends just its checks.
//! No session state or learning problems are written to the settings file.

use crate::identity_proof::ENABLED;
use crate::ipc::Msg;
use crate::own_key::Role;
use crate::peer_identity::{self, PeerIdentity};
use serde::{Deserialize, Serialize};
use std::sync::{mpsc, LazyLock, Mutex};

type Key = [u8; 32];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Problem {
    Changed(Key),
    Busy,
    Unavailable,
    Write,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    failed: bool,
    sessions: Vec<(Key, bool)>,
    problems: Vec<(Key, Problem)>,
}

impl Report {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.sessions.len() > crate::ipc::MAX_LIST || self.problems.len() > crate::ipc::MAX_LIST {
            return Err("too many identity entries".into());
        }
        Ok(())
    }

    fn record(&mut self, key: Key, problem: Option<Problem>) {
        self.problems.retain(|(k, _)| *k != key);
        if let Some(p) = problem {
            if self.problems.len() >= crate::ipc::MAX_LIST {
                self.problems.remove(0);
            }
            self.problems.push((key, p));
        }
    }

    fn line(&self, key: Key, saved: std::io::Result<Option<PeerIdentity>>) -> String {
        let mut lines = vec![match &saved {
            Ok(Some(_)) => "Second key saved. This version of Glide doesn't require it",
            Ok(None) => "One key. The second is added by itself once both computers are up to date",
            Err(_) => "Couldn't read the saved identity",
        }
        .to_string()];
        if let Some((_, problem)) = self.problems.iter().find(|(k, _)| *k == key) {
            match problem {
                Problem::Changed(old) => {
                    if saved.is_ok_and(|e| e.is_some_and(|e| e.mldsa65 == *old)) {
                        lines.push("It showed another second key than the saved one. Pair it again if you restored or copied it".into());
                    }
                }
                p => {
                    let reason = match p {
                        Problem::Busy => "settings busy or pairing changed",
                        Problem::Unavailable => "pairing or settings unavailable",
                        _ => "could not write settings",
                    };
                    lines.push(format!("The last change couldn't be saved: {reason}"));
                }
            }
        }
        let mut checks: Vec<_> = self.sessions.iter().filter(|(k, _)| *k == key).map(|(_, both)| *both).collect();
        checks.sort_unstable();
        for both in checks {
            lines.push(
                if both {
                    "In this session both keys were checked"
                } else {
                    "In this session one key was checked"
                }
                .into(),
            );
        }
        format!("Identity · {}", lines.join(". "))
    }
}

#[derive(Default)]
struct State {
    report: Report,
    notify: Option<mpsc::SyncSender<()>>,
}

static HOST: LazyLock<Mutex<State>> = LazyLock::new(Default::default);
static VIEWER: LazyLock<Mutex<State>> = LazyLock::new(Default::default);

fn state(role: Role) -> std::sync::MutexGuard<'static, State> {
    match role {
        Role::Host => &HOST,
        Role::Viewer => &VIEWER,
    }
    .lock()
    .unwrap()
}

fn change(role: Role, update: impl FnOnce(&mut Report)) {
    if ENABLED {
        let mut s = state(role);
        update(&mut s.report);
        if let Some(tx) = &s.notify {
            // Coalesce refreshes. Never wait on the app during a handshake.
            let _ = tx.try_send(());
        }
    }
}

pub(crate) fn failed(role: Role) {
    change(role, |r| r.failed = true);
}

pub(crate) fn record(role: Role, peer: Key, problem: Option<Problem>) {
    change(role, |r| r.record(peer, problem));
}

pub(crate) struct Session(Role, Key, bool);

pub(crate) fn connected(role: Role, key: Key, both: bool) -> Option<Session> {
    ENABLED.then(|| {
        change(role, |r| r.sessions.push((key, both)));
        Session(role, key, both)
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        change(self.0, |r| {
            if let Some(i) = r.sessions.iter().position(|s| *s == (self.1, self.2)) {
                r.sessions.swap_remove(i);
            }
        });
    }
}

// One app link per process. A reconnect gets the complete current state.
pub(crate) struct Subscription(Role);

impl Drop for Subscription {
    fn drop(&mut self) {
        state(self.0).notify = None;
    }
}

pub(crate) fn subscribe(role: Role, send: impl Fn(Msg) -> bool + Send + 'static) -> Option<Subscription> {
    if !ENABLED {
        return None;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    tx.try_send(()).ok()?;
    state(role).notify = Some(tx);
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            let report = state(role).report.clone();
            if !send(Msg::IdentityStatus { report }) {
                break;
            }
        }
    });
    Some(Subscription(role))
}

#[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop"), test))]
pub(crate) mod app {
    use super::*;

    #[derive(Default)]
    pub(crate) struct Link {
        sessions: Vec<Session>,
        previous: Report,
    }

    impl Link {
        pub(crate) fn update(&mut self, role: crate::ipc::Role, report: Report) {
            if !ENABLED {
                return;
            }
            let local = match role {
                crate::ipc::Role::Agent => Role::Host,
                crate::ipc::Role::Session => Role::Viewer,
                crate::ipc::Role::Launch => return,
            };
            self.sessions.clear();
            self.sessions
                .extend(report.sessions.iter().map(|&(key, both)| Session(local, key, both)));
            change(local, |r| {
                r.sessions.extend_from_slice(&report.sessions);
                r.failed = report.failed;
                for (k, p) in &self.previous.problems {
                    if !report.problems.contains(&(*k, p.clone())) && r.problems.contains(&(*k, p.clone())) {
                        r.record(*k, None);
                    }
                }
                for pair in &report.problems {
                    if !self.previous.problems.contains(pair) {
                        r.record(pair.0, Some(pair.1.clone()));
                    }
                }
            });
            self.previous = report;
        }
    }
}

#[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
pub(crate) fn own_problem(role: Role) -> Option<&'static str> {
    (ENABLED && state(role).report.failed).then_some("Identity · This computer's second key can't be used")
}

pub(crate) fn viewer(id: &str, path: &std::path::Path) -> Option<String> {
    if !ENABLED {
        return None;
    }

    let Ok(c) = crate::config::identity_config(path) else {
        return Some("Identity · Couldn't read the saved identity".into());
    };
    let key = c.connections.iter().find(|s| s.id == id)?.pairing(&c)?.key_bytes()?;
    let saved = peer_identity::read(&c.extra, &key);
    Some(state(Role::Viewer).report.line(key, saved))
}

#[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
pub(crate) fn host() -> impl Fn(&str) -> Option<String> {
    use crate::host::trust;
    let config = ENABLED.then(|| trust::config_dir().and_then(|d| trust::HostConfig::load(&d.join(trust::CONFIG_FILE)).ok()));
    move |name| {
        let config = config.as_ref()?;
        let key = trust::key_from_hex(name)?;
        let Some(c) = config else {
            return Some("Identity · Couldn't read the saved identity".into());
        };
        if !c.is_paired(&key) {
            return None;
        }
        let saved = peer_identity::read(&c.extra, &key);
        Some(state(Role::Host).report.line(key, saved))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn key() -> Key {
        crate::identity::Identity::generate().public()
    }

    pub(crate) fn pictures() -> Vec<(&'static str, String)> {
        let (peer, digest) = (key(), key());
        let saved = Some(PeerIdentity {
            mldsa65: digest,
            required: true,
        });
        let mut r = Report::default();
        let mut cases = vec![("one", r.line(peer, Ok(None))), ("saved", r.line(peer, Ok(saved)))];
        r.sessions.push((peer, true));
        cases.push(("both-checked", r.line(peer, Ok(saved))));
        r.record(peer, Some(Problem::Busy));
        cases.push(("unsaved", r.line(peer, Ok(None))));
        r.sessions[0].1 = false;
        r.record(peer, None);
        cases.push(("one-checked", r.line(peer, Ok(saved))));
        r.record(peer, Some(Problem::Changed(digest)));
        cases.push(("changed", r.line(peer, Ok(saved))));
        r.sessions.push((peer, true));
        cases.push(("concurrent", r.line(peer, Ok(saved))));
        cases
    }

    #[test]
    fn identity_lines_keep_the_saved_key_and_session_checks_separate() {
        let cases = pictures();
        let line = |name| cases.iter().find(|(n, _)| *n == name).unwrap().1.as_str();
        assert!(!line("saved").contains("session"));
        assert!(line("one").contains("One key."));
        assert!(line("one-checked").contains("Second key saved."));
        assert!(line("unsaved").contains("couldn't be saved: settings busy"));
        assert!(line("unsaved").contains("both keys were checked"));
        assert!(line("changed").contains("another second key"));
        assert!(!line("changed").contains("both keys"));
        assert_eq!(line("concurrent").matches("In this session").count(), 2);
        let (a, b) = (key(), key());
        let mut r = Report::default();
        r.record(a, Some(Problem::Changed(b)));
        r.sessions.push((a, true));
        assert!(!r.line(b, Ok(None)).contains("session"));
        assert!(!r.line(a, Ok(None)).contains("another second key"));
        assert!(!r.line(a, Err(std::io::ErrorKind::InvalidData.into())).contains("One key."));
    }

    #[test]
    fn identity_links_are_bounded_and_end_independently() {
        let peer = key();
        let mut r = Report::default();
        r.sessions.push((peer, true));
        let msg = Msg::IdentityStatus { report: r.clone() };
        assert_eq!(crate::ipc::parse(msg.encode().trim()).unwrap(), msg);
        let count = || state(Role::Viewer).report.sessions.iter().filter(|(k, _)| *k == peer).count();
        let mut first = app::Link::default();
        first.update(crate::ipc::Role::Session, r.clone());
        let mut second = app::Link::default();
        r.sessions[0].1 = false;
        second.update(crate::ipc::Role::Session, r.clone());
        assert_eq!(count(), if ENABLED { 2 } else { 0 });
        drop(first);
        assert_eq!(count(), usize::from(ENABLED));
        second.update(crate::ipc::Role::Session, Report::default());
        assert_eq!(count(), 0);
        r.sessions.resize(crate::ipc::MAX_LIST + 1, (peer, true));
        assert!(Msg::IdentityStatus { report: r }.validate().is_err());
    }

    #[test]
    fn identity_viewer_reloads_the_file_while_editing() {
        let dir = crate::cloud::store::temp_dir("identity-line");
        let mut store = crate::config::Store::open(Some(dir)).0;
        let peer = key();
        let mut id = String::new();
        store.update(|c| {
            id = crate::connections::add(
                c,
                &crate::connections::Draft {
                    address: "studio.local".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        });
        let target = store
            .config
            .connections
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .pin_key(store.config.listen_port);
        store.pin_host(&target, &peer, "Studio").unwrap();
        let path = store.path().unwrap();
        let read = || viewer(&id, &path);
        assert_eq!(read().is_some(), ENABLED);
        let before = std::fs::read(&path).unwrap();
        store.update(|c| {
            c.extra.insert(
                peer_identity::FIELD.into(),
                serde_json::json!({
                    crate::util::hex(&peer): {"mldsa65": crate::util::hex(&key()), "required": true}
                }),
            );
        });
        assert_eq!(read().is_some_and(|s| s.contains("Second key saved.")), ENABLED);
        std::fs::write(&path, before).unwrap();
        assert_eq!(read().is_some_and(|s| s.contains("One key.")), ENABLED);
    }
}

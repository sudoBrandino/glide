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
pub(crate) enum Problem {
    Changed(Key),
    Busy,
    Unavailable,
    Write,
}

/// What this session established, independent of later settings changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Outcome {
    One,
    Saved,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    peer: Key,
    outcome: Outcome,
    files: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    failed: bool,
    sessions: Vec<Check>,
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

    fn line(&self, key: Key, name: &str, saved: std::io::Result<Option<PeerIdentity>>) -> String {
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
                        let who = if name.trim().is_empty() { "The other computer" } else { name.trim() };
                        lines.push(format!("{who} showed a different second key than the saved one. Pair it again if you restored or copied it"));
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
        let checks: Vec<_> = self.sessions.iter().filter(|c| c.peer == key).collect();
        for check in &checks {
            let prefix = if checks.len() == 1 {
                ""
            } else if check.files {
                "Files · "
            } else {
                "Screen · "
            };
            let sentence = match check.outcome {
                Outcome::One => "In this session one key was checked",
                Outcome::Saved => "The second key was saved in this session",
                Outcome::Both => "In this session both keys were checked",
            };
            lines.push(format!("{prefix}{sentence}"));
        }
        format!("Identity · {}.", lines.join(". "))
    }
}

#[derive(Default)]
struct State {
    report: Report,
    // Only the app counts live links. The report carries this process's own failure.
    #[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop"), test))]
    failed_links: usize,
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

fn change(role: Role, update: impl FnOnce(&mut State)) {
    if ENABLED {
        update_state(role, update);
    }
}

fn update_state(role: Role, update: impl FnOnce(&mut State)) {
    let mut s = state(role);
    update(&mut s);
    if let Some(tx) = &s.notify {
        // Coalesce refreshes. Never wait on the app during a handshake.
        let _ = tx.try_send(());
    }
}

pub(crate) fn failed(role: Role) {
    change(role, |s| s.report.failed = true);
}

pub(crate) fn record(role: Role, peer: Key, problem: Option<Problem>) {
    change(role, |s| s.report.record(peer, problem));
}

pub(crate) struct Session(Role, Check);

pub(crate) fn connected(role: Role, peer: Key, outcome: Outcome, files: bool) -> Option<Session> {
    ENABLED.then(|| {
        let check = Check { peer, outcome, files };
        change(role, |s| s.report.sessions.push(check));
        Session(role, check)
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        change(self.0, |s| {
            if let Some(i) = s.report.sessions.iter().position(|check| *check == self.1) {
                s.report.sessions.remove(i);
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
        role: Option<Role>,
        previous: Report,
    }

    fn remove(s: &mut State, old: &Report) {
        s.failed_links -= usize::from(old.failed);
        let r = &mut s.report;
        for check in &old.sessions {
            if let Some(i) = r.sessions.iter().position(|s| s == check) {
                r.sessions.remove(i);
            }
        }
    }

    impl Drop for Link {
        fn drop(&mut self) {
            if let Some(role) = self.role {
                update_state(role, |s| self.disconnect(s));
            }
        }
    }

    impl Link {
        #[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
        pub(crate) fn update(&mut self, role: crate::ipc::Role, report: Report) {
            self.update_if(ENABLED, role, report);
        }

        pub(super) fn update_if(&mut self, enabled: bool, role: crate::ipc::Role, report: Report) {
            if !enabled {
                return;
            }
            let local = match role {
                crate::ipc::Role::Agent => Role::Host,
                crate::ipc::Role::Session => Role::Viewer,
                crate::ipc::Role::Launch => return,
            };
            // A link keeps the role from its hello for its entire lifetime.
            let local = *self.role.get_or_insert(local);
            update_state(local, |s| self.apply(s, report));
        }

        pub(super) fn disconnect(&self, s: &mut State) {
            remove(s, &self.previous);
        }

        pub(super) fn apply(&mut self, s: &mut State, report: Report) {
            remove(s, &self.previous);
            s.failed_links += usize::from(report.failed);
            let r = &mut s.report;
            r.sessions.extend_from_slice(&report.sessions);
            for pair in &self.previous.problems {
                if !report.problems.contains(pair) && r.problems.contains(pair) {
                    r.record(pair.0, None);
                }
            }
            // A new viewer process can succeed after a previous one couldn't save.
            for check in &report.sessions {
                if check.outcome != Outcome::One && !self.previous.sessions.contains(check) && !report.problems.iter().any(|(key, _)| *key == check.peer) {
                    r.record(check.peer, None);
                }
            }
            for pair in &report.problems {
                if !self.previous.problems.contains(pair) {
                    r.record(pair.0, Some(pair.1.clone()));
                }
            }
            self.previous = report;
        }
    }
}

#[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop"), test))]
pub(crate) const OWN_PROBLEM: &str = "Identity · This computer's second key can't be used.";

#[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
pub(crate) fn own_problem(role: Role) -> Option<&'static str> {
    if !ENABLED {
        return None;
    }
    state(role).own_problem()
}

#[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop"), test))]
impl State {
    fn own_problem(&self) -> Option<&'static str> {
        (self.report.failed || self.failed_links > 0).then_some(OWN_PROBLEM)
    }
}

pub(crate) fn viewer(id: &str, name: &str, path: &std::path::Path) -> Option<String> {
    viewer_if(ENABLED, id, name, path)
}

fn viewer_if(enabled: bool, id: &str, name: &str, path: &std::path::Path) -> Option<String> {
    if !enabled {
        return None;
    }

    let Ok(c) = crate::config::identity_config(path) else {
        return Some("Identity · Couldn't read the saved identity.".into());
    };
    let key = c.connections.iter().find(|s| s.id == id)?.pairing(&c)?.key_bytes()?;
    let saved = peer_identity::read(&c.extra, &key);
    Some(state(Role::Viewer).report.line(key, name, saved))
}

#[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
pub(crate) fn host() -> impl Fn(&str, &str) -> Option<String> {
    use crate::host::trust;
    let config = ENABLED.then(|| trust::config_dir().and_then(|d| trust::HostConfig::load(&d.join(trust::CONFIG_FILE)).ok()));
    move |hex, name| {
        let config = config.as_ref()?;
        let key = trust::key_from_hex(hex)?;
        let Some(c) = config else {
            return Some("Identity · Couldn't read the saved identity.".into());
        };
        if !c.is_paired(&key) {
            return None;
        }
        let saved = peer_identity::read(&c.extra, &key);
        Some(state(Role::Host).report.line(key, name, saved))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn key() -> Key {
        crate::identity::Identity::generate().public()
    }

    pub(crate) fn pictures(name: &str) -> Vec<(&'static str, String)> {
        let (peer, digest) = (key(), key());
        let saved = Some(PeerIdentity {
            mldsa65: digest,
            required: true,
        });
        let mut r = Report::default();
        let mut cases = vec![("one", r.line(peer, name, Ok(None))), ("saved", r.line(peer, name, Ok(saved)))];
        r.sessions.push(Check {
            peer,
            outcome: Outcome::Both,
            files: false,
        });
        cases.push(("both-checked", r.line(peer, name, Ok(saved))));
        r.sessions[0].outcome = Outcome::Saved;
        cases.push(("just-saved", r.line(peer, name, Ok(saved))));
        r.sessions[0].outcome = Outcome::One;
        r.record(peer, Some(Problem::Busy));
        cases.push(("unsaved", r.line(peer, name, Ok(None))));
        r.record(peer, None);
        cases.push(("one-checked", r.line(peer, name, Ok(saved))));
        r.record(peer, Some(Problem::Changed(digest)));
        cases.push(("changed", r.line(peer, name, Ok(saved))));
        r.sessions.push(Check {
            peer,
            outcome: Outcome::Both,
            files: true,
        });
        cases.push(("concurrent", r.line(peer, name, Ok(saved))));
        r.record(peer, None);
        r.sessions[1].outcome = Outcome::Saved;
        cases.push(("concurrent-save", r.line(peer, name, Ok(saved))));
        cases
    }

    #[test]
    fn identity_lines_keep_the_saved_key_and_session_checks_separate() {
        let cases = pictures("Studio");
        assert!(cases.iter().all(|(_, text)| text.ends_with('.')));
        assert!(pictures(" ").iter().any(|(_, text)| text.contains("The other computer showed a different second key")));
        let line = |name| cases.iter().find(|(n, _)| *n == name).unwrap().1.as_str();
        assert!(!line("saved").contains("session"));
        assert!(line("one").contains("One key."));
        assert!(line("one-checked").contains("Second key saved."));
        assert!(line("unsaved").contains("couldn't be saved: settings busy"));
        assert!(line("unsaved").ends_with("In this session one key was checked."));
        assert!(line("just-saved").ends_with("The second key was saved in this session."));
        assert!(line("concurrent-save").contains("Files · The second key was saved in this session."));
        assert!(line("changed").contains("Studio showed a different second key"));
        assert!(!line("changed").contains("both keys"));
        assert!(line("concurrent").contains("Screen · In this session one key was checked"));
        assert!(line("concurrent").contains("Files · In this session both keys were checked"));
        let (a, b) = (key(), key());
        let mut r = Report::default();
        r.record(a, Some(Problem::Changed(b)));
        r.sessions.push(Check {
            peer: a,
            outcome: Outcome::Both,
            files: false,
        });
        assert!(!r.line(b, "", Ok(None)).contains("session"));
        assert!(!r.line(a, "", Ok(None)).contains("different second key"));
        assert!(!r.line(a, "", Err(std::io::ErrorKind::InvalidData.into())).contains("One key."));
    }

    #[test]
    fn identity_links_are_bounded_and_end_independently() {
        let peer = key();
        let mut r = Report::default();
        r.sessions.push(Check {
            peer,
            outcome: Outcome::Both,
            files: false,
        });
        for outcome in [Outcome::One, Outcome::Saved, Outcome::Both] {
            r.sessions[0].outcome = outcome;
            let msg = Msg::IdentityStatus { report: r.clone() };
            assert_eq!(crate::ipc::parse(msg.encode().trim()).unwrap(), msg);
        }
        let count = || state(Role::Viewer).report.sessions.iter().filter(|s| s.peer == peer).count();
        for enabled in [false, true] {
            r.sessions[0].outcome = Outcome::Both;
            let mut first = app::Link::default();
            first.update_if(enabled, crate::ipc::Role::Session, r.clone());
            let mut second = app::Link::default();
            r.sessions[0].outcome = Outcome::One;
            second.update_if(enabled, crate::ipc::Role::Session, r.clone());
            assert_eq!(count(), if enabled { 2 } else { 0 });
            drop(first);
            assert_eq!(count(), usize::from(enabled));
            second.update_if(enabled, crate::ipc::Role::Session, Report::default());
            assert_eq!(count(), 0);
        }
        r.sessions.resize(crate::ipc::MAX_LIST + 1, r.sessions[0]);
        assert!(Msg::IdentityStatus { report: r }.validate().is_err());
    }

    #[test]
    fn signing_warning_tracks_each_live_link_and_the_local_process() {
        let failure = || Report { failed: true, ..Report::default() };
        for failed_first in [true, false] {
            let mut state = State::default();
            let mut broken = app::Link::default();
            let mut healthy = app::Link::default();
            if failed_first {
                broken.apply(&mut state, failure());
                healthy.apply(&mut state, Report::default());
            } else {
                healthy.apply(&mut state, Report::default());
                broken.apply(&mut state, failure());
            }
            assert_eq!(state.own_problem(), Some(OWN_PROBLEM));
            assert!(!state.report.failed);
            broken.apply(&mut state, failure());
            broken.disconnect(&mut state);
            assert_eq!(state.own_problem(), None);

            let mut other = app::Link::default();
            other.apply(&mut state, failure());
            healthy.apply(&mut state, failure());
            other.disconnect(&mut state);
            assert_eq!(state.own_problem(), Some(OWN_PROBLEM));
            healthy.apply(&mut state, Report::default());
            assert_eq!(state.own_problem(), None);

            state.report.failed = true;
            healthy.apply(&mut state, Report::default());
            assert_eq!(state.own_problem(), Some(OWN_PROBLEM));
            healthy.disconnect(&mut state);
            assert_eq!(state.own_problem(), Some(OWN_PROBLEM));
        }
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
        let read = || viewer_if(true, &id, "Studio", &path);
        assert!(viewer_if(false, &id, "Studio", &path).is_none());
        assert!(read().is_some());
        let before = std::fs::read(&path).unwrap();
        store.update(|c| {
            c.extra.insert(
                peer_identity::FIELD.into(),
                serde_json::json!({
                    crate::util::hex(&peer): {"mldsa65": crate::util::hex(&key()), "required": true}
                }),
            );
        });
        assert!(read().is_some_and(|s| s.contains("Second key saved.")));
        std::fs::write(&path, before).unwrap();
        assert!(read().is_some_and(|s| s.contains("One key.")));
    }
}

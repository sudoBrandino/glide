//! What the window knows about Glide's other processes: the host, which lets other computers control
//! this one, and the sessions, each in a window of its own. They connect to the app (`linux::socket`,
//! messages in `crate::ipc`).

use super::{News, Post};
use crate::app_args::{AppLaunch, SESSION_FLAG};
use crate::ipc::{AgentStatus, HostSession, Msg, Role, SessionState};
use crate::linux::socket::Conn;
use crate::settings::Live;
use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a session's window may take to come.
const LAUNCH_GRACE: Duration = Duration::from_secs(20);

/// Another computer wants to pair with this one.
#[derive(Clone, Debug, PartialEq)]
pub struct Asks {
    pub seq: u64,
    pub code: String,
    pub name: String,
    pub peer: String,
    pub viewer_key: String,
    pub host_key: String,
}

struct Session {
    /// The saved computer. None: opened with an address.
    id: Option<String>,
    conn: Arc<Conn>,
    doing: SessionState,
    /// It was asked to end.
    closing: bool,
}

#[derive(Default)]
struct State {
    agent: Option<Arc<Conn>>,
    status: Option<(AgentStatus, Instant)>,
    asks: Option<Asks>,
    /// Let a computer pair as soon as the host is there.
    pair: bool,
    sessions: Vec<Session>,
    launching: HashMap<String, Instant>,
    cancelled: HashMap<String, Instant>,
}

pub struct Hub {
    st: Mutex<State>,
    post: Post,
}

impl Hub {
    pub fn new(post: Post) -> Arc<Hub> {
        Arc::new(Hub { st: Mutex::default(), post })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The host's last word, with the time that is left for pairing now.
    pub fn status(&self) -> Option<AgentStatus> {
        let st = self.state();
        let (s, at) = st.status.as_ref()?;
        let left = s.pairing_left.map(|l| l.saturating_sub(at.elapsed().as_secs()));
        Some(AgentStatus { pairing_left: left, ..s.clone() })
    }

    pub fn asks(&self) -> Option<Asks> {
        self.state().asks.clone()
    }

    pub fn answer(&self, seq: u64, ok: bool) {
        let mut st = self.state();
        st.asks.take_if(|a| a.seq == seq);
        if let Some(a) = st.agent.clone() {
            drop(st);
            let _ = a.send(&Msg::PairAnswer { seq, ok });
        }
    }

    /// Lets a new computer pair for two minutes, or stops that.
    pub fn pairing(&self, on: bool) {
        let mut st = self.state();
        st.pair = on && st.agent.is_none();
        if let Some(a) = st.agent.clone() {
            drop(st);
            let _ = a.send(&if on { Msg::OpenPairing {} } else { Msg::ClosePairing {} });
        }
    }

    /// Disconnects a computer that looks through the files here.
    pub fn end_files(&self, id: u64) {
        if let Some(a) = self.state().agent.clone() {
            let _ = a.send(&Msg::EndFiles { id });
        }
    }

    /// Ends a host that systemd didn't start.
    pub fn end_host(&self) {
        let agent = self.state().agent.clone();
        if let Some(a) = agent {
            let _ = a.send(&Msg::Quit {});
        }
    }

    /// The computers with an open window.
    pub fn open(&self) -> Vec<String> {
        self.state().sessions.iter().filter(|s| !s.closing).filter_map(|s| s.id.clone()).collect()
    }

    /// The ones that aren't connected yet.
    pub fn opening(&self) -> Vec<String> {
        let st = self.state();
        let launching = st.launching.iter().filter(|(_, t)| t.elapsed() < LAUNCH_GRACE).map(|(id, _)| id.clone());
        launching.chain(st.sessions.iter().filter(|s| s.doing == SessionState::Connecting && !s.closing).filter_map(|s| s.id.clone())).collect()
    }

    /// Any session, also those that aren't of a saved computer.
    pub fn has_sessions(&self) -> bool {
        !self.state().sessions.is_empty()
    }

    /// Brings the window of the saved computer `id` forward. False: it has none.
    pub fn focus(&self, id: &str, token: impl FnOnce() -> Option<String>) -> bool {
        let open = self.state().sessions.iter().find(|s| s.id.as_deref() == Some(id) && !s.closing).map(|s| s.conn.clone());
        open.is_some_and(|c| c.send(&Msg::Focus { token: token() }).is_ok())
    }

    /// Opens a window for the saved computer `id`.
    pub fn launch(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let mut st = self.state();
        if st.launching.get(id).is_some_and(|t| t.elapsed() < LAUNCH_GRACE) {
            return Ok(());
        }
        // Cancelled a moment ago and its window is still on its way: let it come after all.
        if let Some(t) = st.cancelled.remove(id).filter(|t| t.elapsed() < LAUNCH_GRACE) {
            st.launching.insert(id.into(), t);
            return Ok(());
        }
        let mut c = Command::new(crate::linux::program()?);
        // Its own process group: it stays when this one ends, also with Ctrl+C in a terminal.
        let mut child = c.args([SESSION_FLAG, id]).stdin(Stdio::null()).process_group(0).spawn().map_err(|e| e.to_string())?;
        st.launching.insert(id.into(), Instant::now());
        drop(st);
        let (hub, id) = (self.clone(), id.to_string());
        std::thread::spawn(move || {
            let ended = child.wait();
            // Still there: its window never came.
            let mut st = hub.state();
            let never = st.launching.remove(&id).is_some();
            st.cancelled.remove(&id);
            drop(st);
            if never && !ended.is_ok_and(|s| s.success()) {
                hub.post.send(News::NoWindow);
            }
            hub.post.send(News::Changed);
        });
        Ok(())
    }

    /// Stops connecting to `id`: its window closes, or will as soon as it is there.
    pub fn cancel(&self, id: &str) {
        let mut st = self.state();
        if let Some(t) = st.launching.remove(id) {
            st.cancelled.insert(id.into(), t);
        }
        for s in st.sessions.iter_mut().filter(|s| s.id.as_deref() == Some(id) && s.doing == SessionState::Connecting) {
            s.closing = s.conn.send(&Msg::Quit {}).is_ok();
        }
    }

    /// The user changed these: the open sessions follow.
    pub fn settings(&self, live: &[Live]) {
        if live.is_empty() {
            return;
        }
        let all: Vec<_> = self.state().sessions.iter().map(|s| s.conn.clone()).collect();
        for c in all {
            let _ = c.send(&Msg::Settings { live: live.to_vec() });
        }
    }

    /// Serves one process until it goes away.
    pub fn client(&self, c: Arc<Conn>) {
        let mut identities = crate::identity_details::app::Link::default();
        let mut role: Option<Role> = None;
        let r = c.read_loop(|m| match (role, m) {
            (None, Msg::Hello { role: r, id, version, .. }) => {
                role = Some(r);
                self.hello(&c, r, id, &version);
                if crate::identity_proof::ENABLED && r != Role::Launch && version == env!("CARGO_PKG_VERSION") {
                    let _ = c.send(&Msg::WatchIdentities {});
                }
            }
            (None, _) => c.close(),
            (Some(Role::Launch), Msg::Activate { background, this_computer, pair, settings, token }) => {
                self.post.send(News::Open(AppLaunch { background, this_computer, pair, settings }, token));
            }
            (Some(Role::Launch), Msg::QuerySessions {}) => {
                let host = self.status().map_or(HostSession::None, |s| s.host_session);
                let viewers = self.state().sessions.len() as u32;
                let _ = c.send(&Msg::Sessions { host, cloud_session: None, viewers });
            }
            (Some(Role::Launch), Msg::QueryAgentStatus {}) => {
                let _ = c.send(&Msg::AgentStatusReply { status: self.status() });
            }
            (Some(r), Msg::IdentityStatus { report }) => identities.update(r, report),
            (Some(Role::Agent), m) => self.agent_says(&c, m),
            (Some(Role::Session), Msg::SessionState { state }) => {
                self.state().sessions.iter_mut().filter(|s| Arc::ptr_eq(&s.conn, &c)).for_each(|s| s.doing = state);
                self.post.send(News::Changed);
            }
            (Some(r), _) => crate::viewer_log!("ignored a message from {r:?}"),
        });
        if let Err(e) = r {
            crate::viewer_log!("closed a connection from {role:?}: {e}");
        }
        self.gone(&c, role);
    }

    fn hello(&self, c: &Arc<Conn>, role: Role, id: Option<String>, version: &str) {
        let mut st = self.state();
        match role {
            Role::Agent => {
                if let Some(old) = st.agent.replace(c.clone()) {
                    old.close();
                }
                (st.status, st.asks) = (None, None);
            }
            Role::Session => {
                let id = id.unwrap_or_default();
                st.launching.remove(&id);
                let same = version == env!("CARGO_PKG_VERSION");
                let closing = st.cancelled.remove(&id).is_some_and(|t| t.elapsed() < LAUNCH_GRACE);
                st.sessions.push(Session { id: Some(id).filter(|i| !i.is_empty()), conn: c.clone(), doing: if same { SessionState::Connecting } else { SessionState::Connected }, closing });
                drop(st);
                let _ = c.send(&if closing { Msg::Quit {} } else { Msg::Follow {} });
            }
            Role::Launch => return,
        }
        self.post.send(News::Changed);
    }

    fn agent_says(&self, c: &Arc<Conn>, m: Msg) {
        let mut st = self.state();
        match m {
            Msg::AgentStatus { status } => {
                // Right after its start the host says nothing yet.
                if status.key.is_empty() {
                    return;
                }
                st.status = Some((status, Instant::now()));
                if std::mem::take(&mut st.pair) {
                    drop(st);
                    let _ = c.send(&Msg::OpenPairing {});
                }
            }
            Msg::PairPrompt { seq, code, name, peer, viewer_key, host_key } => st.asks = Some(Asks { seq, code, name, peer, viewer_key, host_key }),
            Msg::PromptDone { seq } => {
                st.asks.take_if(|a| a.seq == seq);
            }
            // There is no managed mode here yet.
            Msg::CloudPrompt { seq, .. } => {
                drop(st);
                let _ = c.send(&Msg::CloudAnswer { seq, accept: false });
            }
            _ => return,
        }
        self.post.send(News::Changed);
    }

    fn gone(&self, c: &Arc<Conn>, role: Option<Role>) {
        let mut st = self.state();
        match role {
            Some(Role::Agent) if st.agent.as_ref().is_some_and(|a| Arc::ptr_eq(a, c)) => {
                (st.agent, st.status, st.asks) = (None, None, None);
            }
            Some(Role::Session) => st.sessions.retain(|s| !Arc::ptr_eq(&s.conn, c)),
            _ => return,
        }
        drop(st);
        self.post.send(News::Changed);
    }
}

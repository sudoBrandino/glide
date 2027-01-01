//! The host agent's side of the link to the app (`win::pipe`, `linux::socket`; messages in
//! `crate::ipc`): the agent (`--host-agent`) has no window, tray icon or dialog of its own, so it reports its
//! status to the app and asks the app to show pairing and managed-session prompts.
//!
//! The link reconnects by itself: when the app restarts, the agent keeps serving and connects to
//! the new app within a second or two. With no app connected, pairing prompts go to the console
//! (a terminal the agent was started from) and are declined without one; managed-session
//! requests are declined.

use crate::host::auth::{LocalConfirm, PairRequest};
use crate::host::log;
use crate::ipc::{AgentStatus, Msg, Role};
#[cfg(target_os = "linux")]
use crate::linux::socket::{self as pipe, Conn};
#[cfg(windows)]
use crate::win::pipe::{self, Conn};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// What the app can ask the agent to do (called on the link's reader thread).
pub struct Handlers {
    pub open_pairing: Box<dyn Fn() + Send + Sync>,
    pub close_pairing: Box<dyn Fn() + Send + Sync>,
    pub end_cloud_session: Box<dyn Fn() + Send + Sync>,
    /// End a connection that is only for files, by its number.
    pub end_files: Box<dyn Fn(u64) + Send + Sync>,
    /// How an update of this computer goes (step, percent, version).
    pub update_state: Box<dyn Fn(crate::protocol::UpdateStep, u8, &str) + Send + Sync>,
    /// An installer handover can wait until everyone has left.
    #[cfg(windows)]
    pub hand_over: Box<dyn Fn() + Send + Sync>,
    /// Stop serving and exit.
    pub quit: Box<dyn Fn() + Send + Sync>,
    pub status: Box<dyn Fn() -> AgentStatus + Send + Sync>,
}

pub struct AppLink {
    conn: Mutex<Option<Arc<Conn>>>,
    /// Prompts waiting for the app's answer, by seq.
    waiting: Mutex<HashMap<u64, mpsc::Sender<bool>>>,
    seq: AtomicU64,
    handlers: Handlers,
    last_status: Mutex<Option<AgentStatus>>,
    /// The app opened the pairing window.
    opened: AtomicBool,
}

const STATUS_EVERY: Duration = Duration::from_secs(2);

impl AppLink {
    /// Starts connecting (and reconnecting) to the app, and reporting status to it.
    pub fn start(handlers: Handlers) -> Arc<AppLink> {
        let link = Arc::new(AppLink { conn: Mutex::new(None), waiting: Mutex::new(HashMap::new()), seq: AtomicU64::new(0), handlers, last_status: Mutex::new(None), opened: AtomicBool::new(false) });
        let l = link.clone();
        std::thread::Builder::new()
            .name("glide-agent-link".into())
            .spawn(move || {
                // No app is normal on Linux: only `glide host pair` and `status` are one, briefly.
                let mut said = cfg!(target_os = "linux");
                loop {
                    match pipe::connect(2000) {
                        Ok(c) => {
                            said = cfg!(target_os = "linux");
                            l.serve(c);
                        }
                        Err(e) if !said => {
                            log(&format!("app link: {e}; retrying"));
                            said = true;
                        }
                        Err(_) => {}
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            })
            .expect("agent link thread");
        let l = link.clone();
        std::thread::Builder::new()
            .name("glide-agent-status".into())
            .spawn(move || loop {
                std::thread::sleep(STATUS_EVERY);
                l.push_status(false);
            })
            .expect("agent status thread");
        link
    }

    fn serve(&self, c: Arc<Conn>) {
        let hello = Msg::Hello { v: crate::ipc::VERSION, role: Role::Agent, pid: std::process::id(), id: None, version: env!("CARGO_PKG_VERSION").into() };
        if c.send(&hello).is_err() {
            return;
        }
        *self.conn.lock().unwrap() = Some(c.clone());
        *self.last_status.lock().unwrap() = None;
        self.push_status(true);
        log("app link: connected to Glide");
        let mut subscription = None;
        let r = c.read_loop(|m| match m {
            Msg::WatchIdentities {} if subscription.is_none() => {
                let pipe = c.clone();
                subscription = crate::identity_details::subscribe(crate::own_key::Role::Host, move |msg| pipe.send(&msg).is_ok());
            }
            other => self.on_message(other),
        });
        if let Err(e) = r {
            log(&format!("app link: {e}"));
        }
        *self.conn.lock().unwrap() = None;
        // Prompts the app was showing can't be answered any more: declined.
        for (_, tx) in self.waiting.lock().unwrap().drain() {
            let _ = tx.send(false);
        }
        // Nor can new ones.
        if self.opened.swap(false, Ordering::SeqCst) {
            (self.handlers.close_pairing)();
        }
        log("app link: Glide closed the connection");
    }

    fn on_message(&self, m: Msg) {
        let h = &self.handlers;
        match m {
            Msg::PairAnswer { seq, ok } => self.answer(seq, ok),
            Msg::CloudAnswer { seq, accept } => self.answer(seq, accept),
            Msg::OpenPairing {} => {
                self.opened.store(true, Ordering::SeqCst);
                (h.open_pairing)();
                self.push_status(true);
            }
            Msg::ClosePairing {} => {
                self.opened.store(false, Ordering::SeqCst);
                (h.close_pairing)();
                self.push_status(true);
            }
            Msg::EndCloudSession {} => (h.end_cloud_session)(),
            Msg::EndFiles { id } => {
                (h.end_files)(id);
                self.push_status(true);
            }
            Msg::UpdateState { step, percent, version } => (h.update_state)(step, percent, &version),
            #[cfg(windows)]
            Msg::HandOver {} => (h.hand_over)(),
            Msg::Quit {} => (h.quit)(),
            other => log(&format!("app link: ignored {other:?}")),
        }
    }

    fn answer(&self, seq: u64, ok: bool) {
        if let Some(tx) = self.waiting.lock().unwrap().remove(&seq) {
            let _ = tx.send(ok);
        }
    }

    fn conn(&self) -> Option<Arc<Conn>> {
        self.conn.lock().unwrap().clone().filter(|c| !c.is_closed())
    }

    pub fn connected(&self) -> bool {
        self.conn().is_some()
    }

    /// The viewer `by` wants Glide updated. False: no app to do it.
    pub fn ask_update(&self, by: &str, key: &str) -> bool {
        // As it is shown: one line, and not longer than the app takes.
        let by = crate::host::trust::display_name(by);
        self.conn().is_some_and(|c| c.send(&Msg::UpdateAsked { by, key: key.into() }).is_ok())
    }

    /// Sends the status if it changed (or `force`).
    pub fn push_status(&self, force: bool) {
        let Some(c) = self.conn() else { return };
        let st = (self.handlers.status)();
        {
            let mut last = self.last_status.lock().unwrap();
            if !force && last.as_ref() == Some(&st) {
                return;
            }
            *last = Some(st.clone());
        }
        let _ = c.send(&Msg::AgentStatus { status: st });
    }

    /// Shows the person here a notification. False: no app is there to do it.
    pub fn notice(&self, title: &str, text: &str, button: Option<crate::ipc::NoticeButton>) -> bool {
        self.conn().is_some_and(|c| c.send(&Msg::Notice { title: title.into(), text: text.into(), button }).is_ok())
    }

    /// Asks the app (`make` builds the prompt from its seq). None: no app connected. Some(false)
    /// when cancelled, declined, timed out, or the app went away.
    fn ask(&self, make: impl FnOnce(u64) -> Msg, cancel: &AtomicBool, timeout: Duration) -> Option<bool> {
        let c = self.conn()?;
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        self.waiting.lock().unwrap().insert(seq, tx);
        if c.send(&make(seq)).is_err() {
            self.waiting.lock().unwrap().remove(&seq);
            return None;
        }
        let deadline = std::time::Instant::now() + timeout;
        let r = loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(v) => break v,
                Err(mpsc::RecvTimeoutError::Disconnected) => break false,
                Err(mpsc::RecvTimeoutError::Timeout) if cancel.load(Ordering::SeqCst) || std::time::Instant::now() >= deadline => break false,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        if self.waiting.lock().unwrap().remove(&seq).is_some() {
            // Not answered: close the app's dialog.
            let _ = c.send(&Msg::PromptDone { seq });
        }
        Some(r)
    }
}

/// Pairing confirmation through the app's code dialog.
pub struct PipeConfirm {
    pub link: Arc<AppLink>,
    /// No app connected: the console (a terminal), which declines when there is none.
    pub fallback: Arc<dyn LocalConfirm>,
}

impl LocalConfirm for PipeConfirm {
    fn confirm(&self, req: &PairRequest, cancel: Arc<AtomicBool>) -> bool {
        let make = |seq| Msg::PairPrompt {
            seq,
            code: req.code.clone(),
            name: crate::host::trust::display_name(&req.viewer_name),
            peer: req.peer.clone(),
            viewer_key: req.viewer_fingerprint.clone(),
            host_key: req.host_fingerprint.clone(),
        };
        match self.link.ask(make, &cancel, crate::host::trust::CONFIRM_TIMEOUT) {
            Some(ok) => ok,
            None => {
                log("pairing: Glide isn't running, so the code can't be shown; asking on the console instead");
                self.fallback.confirm(req, cancel)
            }
        }
    }
}

/// Managed-mode approvals through the app (docs/ENTERPRISE.md §6.4).
pub struct PipeCloudPrompt {
    pub link: Arc<AppLink>,
}

impl crate::cloud::host::HostUi for PipeCloudPrompt {
    fn approve(&self, o: &crate::cloud::api::SessionOffer, cancel: Arc<AtomicBool>) -> crate::cloud::host::Approval {
        use crate::cloud::host::{Approval, APPROVAL_TIMEOUT};
        let (text, detail) = crate::cloud::host::approval_text(o);
        let make = |seq| Msg::CloudPrompt { seq, text, detail, timeout_s: APPROVAL_TIMEOUT.as_secs().clamp(1, 600) as u32 };
        match self.link.ask(make, &cancel, APPROVAL_TIMEOUT) {
            Some(true) => Approval::Accept,
            Some(false) => Approval::Decline,
            None => {
                log("managed session request: Glide isn't running to ask; declining");
                Approval::Decline
            }
        }
    }

    fn session_changed(&self) {
        self.link.push_status(true);
    }

    fn notice(&self, text: &str) {
        log(text);
    }
}

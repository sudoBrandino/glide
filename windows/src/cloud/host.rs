//! The Windows host's managed-mode agent (docs/ENTERPRISE.md §5.1, §5.3, §6.3–§6.6): enrollment,
//! hub, heartbeat, session offers (approval prompt, busy, policy), the relay bridge for accepted
//! sessions, revocation, settings and audit. The session itself runs in the existing host code
//! through `HostHooks::run_session`, which gets the loopback end of the bridge.

use super::api::{decline, DeviceFrame, HeartbeatRequest, Permissions, ServerFrame, SessionOffer, Settings, User};
use super::audit::AuditQueue;
use super::backoff::Backoff;
use super::bridge::{self, Bridge};
use super::client::CloudClient;
use super::enroll::{self, DeviceFacts, EnrollError};
use super::grants::{expired, parse_key, Grant, GrantStore};
use super::hub::{self, HubExit, HubHandler, HubLink};
use crate::util::StopFlag;
use super::managed::ManagedConfig;
use super::settings::{app_version, version_ok};
use super::store::Store;
use super::transport::{Http, WebSocket};
use crate::host::log;
use std::collections::{HashMap, VecDeque};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// The approval prompt declines by itself after this long (§6.4).
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(50);
/// Recently cancelled session ids remembered (an early `session_cancel`, L2).
const CANCELLED_KEPT: usize = 64;
/// Heartbeat once on the first hub connect, then this often (the hub itself shows presence).
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(6 * 3600);

/// When to send `POST /v1/device/heartbeat`.
#[derive(Default)]
pub struct Heartbeat {
    last: Mutex<Option<Instant>>,
}

impl Heartbeat {
    /// The hub connected: true the first time only.
    pub fn on_connect(&self) -> bool {
        let mut l = self.last.lock().unwrap();
        if l.is_none() {
            *l = Some(Instant::now());
            return true;
        }
        false
    }

    /// The periodic check: true every `HEARTBEAT_EVERY` after the first one.
    pub fn due(&self) -> bool {
        self.due_at(Instant::now())
    }

    pub fn due_at(&self, now: Instant) -> bool {
        let mut l = self.last.lock().unwrap();
        match *l {
            Some(t) if now.saturating_duration_since(t) >= HEARTBEAT_EVERY => {
                *l = Some(now);
                true
            }
            _ => false,
        }
    }
}

/// What the person at the host answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Accept,
    Decline,
}

/// The approval prompt's text and detail lines (§6.4, §6.7). The fixed request and warning come
/// first, so a long name can never push them out of the dialog; it says "see and control this PC"
/// or "see this PC (view only)" according to `permissions.control`. The user's name and email
/// (cleaned of control, bidirectional and invisible characters, capped for the dialog) each get
/// their own labelled line, so a name can't pass itself off as an email address, followed by the
/// viewer device and the session's permissions.
pub fn approval_text(o: &SessionOffer) -> (String, String) {
    let viewer = crate::host::trust::display_name(&super::api::clean_display(&o.viewer.name));
    let what = if o.permissions.control { "see and control this PC" } else { "see this PC (view only)" };
    let (name, email) = o.user.parts(32, 48);
    let mut who = String::new();
    if !name.is_empty() {
        who.push_str(&format!("Name: {name}\n"));
    }
    if !email.is_empty() {
        who.push_str(&format!("Email: {email}\n"));
    }
    if who.is_empty() {
        who.push_str("Name: an organization user\n");
    }
    (
        format!("Someone from your organization asks to {what}.\nAccept only if you expect this."),
        format!("{who}From: “{viewer}”\nThis session: {}.\nEnd it any time from the Glide icon (End session).", o.permissions.describe()),
    )
}

/// The host's UI for managed sessions.
pub trait HostUi: Send + Sync {
    /// The approval prompt naming the user and email (Decline default, Accept enabled after 1 s).
    /// Blocks; must return `Decline` soon after `cancel` becomes true (timeout or cancelled).
    fn approve(&self, offer: &SessionOffer, cancel: Arc<AtomicBool>) -> Approval;
    /// A managed session started or ended: refresh the "NAME (email) is connected" indicator.
    fn session_changed(&self) {}
    /// Something to tell the user (balloon / log).
    fn notice(&self, _text: &str) {}
}

/// The running managed session (the tray indicator, End session).
pub struct ActiveSession {
    pub session_id: String,
    pub user: User,
    pub viewer_name: String,
    pub permissions: Permissions,
    pub audit: Arc<AuditQueue>,
    bridge: Bridge,
    link: Arc<HubLink>,
    ended: AtomicBool,
    authenticated: AtomicBool,
}

impl ActiveSession {
    /// "Ada Lovelace (ada@example.com) is connected".
    /// "Name (email) is connected", short enough for the tray tooltip (127 UTF-16 units with
    /// "Glide Host — "): the name at most 32, the email at most 48 (its domain always whole).
    pub fn label(&self) -> String {
        let (n, e) = self.user.parts(32, 48);
        let who = match (n.is_empty(), e.is_empty()) {
            (false, false) if n != e => format!("{n} ({e})"),
            (false, _) => n,
            (true, false) => e,
            (true, true) => "An organization user".into(),
        };
        format!("{who} is connected")
    }

    /// The session may continue (not ended here, by the cloud or by the relay).
    pub fn live(&self) -> bool {
        !self.ended.load(Ordering::SeqCst) && !self.bridge.is_closed()
    }

    /// Called by the host once the viewer authenticated (Noise + grant): `session_state connected`.
    pub fn authenticated(&self) {
        if !self.authenticated.swap(true, Ordering::SeqCst) {
            let _ = self.link.send(&DeviceFrame::SessionState { session_id: self.session_id.clone(), state: "connected".into(), detail: None });
        }
    }

    fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.bridge.close();
    }
}

/// Integration points with the host program.
pub struct HostHooks {
    /// Another session (LAN or managed) is running.
    pub busy: Box<dyn Fn() -> bool + Send + Sync>,
    /// The person accepted: reserve the session slot for this managed session, atomically
    /// refusing if any session holds it. While reserved, LAN viewers are answered busy and can
    /// never replace the managed session (§6.7). False = busy.
    pub reserve: Box<dyn Fn() -> bool + Send + Sync>,
    /// The managed session ended (or never started): free the reservation.
    pub release: Box<dyn Fn() + Send + Sync>,
    /// Runs one accepted managed session on the loopback end of the bridge (handshake against the
    /// grant, then streaming) and returns when it ends. Must call `ActiveSession::authenticated`
    /// after the handshake and stop once `ActiveSession::live` turns false. `Err` = the handshake
    /// failed (reported as `client.error`).
    pub run_session: Box<dyn Fn(TcpStream, Arc<ActiveSession>) -> Result<(), String> + Send + Sync>,
    /// Org settings arrived or changed (LAN mode, local pairing).
    pub settings: Box<dyn Fn(&Settings) + Send + Sync>,
}

/// Managed mode as glide-host sees it: the agent once enrolled, and a status line.
pub struct HostCloud {
    pub agent: OnceLock<Arc<HostAgent>>,
    status: Arc<Mutex<String>>,
    pub grants: Arc<GrantStore>,
    stop: Arc<StopFlag>,
}

impl HostCloud {
    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }
    fn set_status(&self, s: &str) {
        log(&format!("cloud: {s}"));
        *self.status.lock().unwrap() = s.to_string();
    }
    pub fn active(&self) -> Option<Arc<ActiveSession>> {
        self.agent.get().and_then(|a| a.active())
    }
    /// End session (tray).
    pub fn end_session(&self) {
        if let Some(a) = self.agent.get() {
            let _ = a.end_active_locally();
        }
    }
    pub fn stop(&self) {
        self.stop.stop();
        if let Some(a) = self.agent.get() {
            a.abort_connecting(None, "stopped");
            a.link.close();
        }
    }

    /// Quitting: what is queued goes out while other things end first. Waits for nothing; `shutdown` does.
    pub fn send_audit_now(&self) {
        if let Some(a) = self.agent.get() {
            a.audit.flush_bounded(&a.client, Duration::ZERO);
        }
    }

    /// Quitting: end a managed session as ended by the host user, let its thread report
    /// `session_state ended`, send the queued audit events, then stop. Waits at most `wait` in
    /// all, so events from the last seconds (a transfer just before quitting) aren't lost and a
    /// dead network can't hang the exit.
    pub fn shutdown(&self, wait: Duration) {
        let deadline = Instant::now() + wait;
        if let Some(a) = self.agent.get().cloned() {
            // `POST /sessions/{id}/end` runs on its own thread, alongside the audit flush.
            let ended = a.end_active_locally();
            while a.active().is_some() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            if !a.audit.flush_bounded(&a.client, deadline.saturating_duration_since(Instant::now())) {
                log(&format!("cloud: quitting with {} audit events not sent", a.audit.len()));
            }
            if let Some(rx) = ended {
                if rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
                    log("cloud: quitting before the cloud confirmed the session's end");
                }
            }
        }
        self.stop();
    }
}

/// Starts managed mode in the background: enroll (retrying), then the hub, heartbeat and audit.
pub fn start(managed: ManagedConfig, store: Store, http: Arc<dyn Http>, facts: DeviceFacts, grants: Arc<GrantStore>, ui: Arc<dyn HostUi>, hooks: HostHooks) -> Arc<HostCloud> {
    let cloud = Arc::new(HostCloud { agent: OnceLock::new(), status: Arc::new(Mutex::new("Glide Cloud: enrolling…".into())), grants: grants.clone(), stop: StopFlag::new() });
    // The last known settings apply until the hub sends fresh ones: only from a usable
    // enrollment or a revocation record for this CloudURL (`Store::cached_settings_for`).
    if let Some(s) = store.cached_settings_for(&managed.cloud_url) {
        (hooks.settings)(&s);
    }
    let c = cloud.clone();
    thread::Builder::new()
        .name("glide-cloud".into())
        .spawn(move || {
            let client0 = CloudClient::new(&managed.cloud_url, http);
            let sleep = hub::sleeper(c.stop.clone());
            let mut backoff = Backoff::enrollment(); // 5 s doubling to 10 min (§6.7)
            let enrollment = loop {
                match enroll::ensure(&managed, &store, &client0, &facts, &c.stop) {
                    Ok(e) => break e,
                    Err(EnrollError::Retry(e)) => {
                        c.set_status(&format!("Glide Cloud: can't enroll yet ({e}); retrying"));
                        if !sleep(backoff.next_delay()) {
                            return;
                        }
                    }
                    // The enrollment file can't be read or written right now: no org settings are
                    // known, so LAN mode stays off; try again.
                    Err(EnrollError::Storage(e)) => {
                        c.set_status(&format!("Glide Cloud: {e}; retrying"));
                        if !sleep(backoff.next_delay()) {
                            return;
                        }
                    }
                    Err(EnrollError::UpdateRequired) => {
                        crate::host::log("cloud: enrollment refused: proof_required (this build sent no key proof)");
                        c.set_status("Glide Cloud: this PC is already enrolled. Update Glide to enroll it again.");
                        return;
                    }
                    Err(EnrollError::Revoked) => {
                        // The last settings (applied above from the revocation record) stay.
                        let org = store.revoked_for(&managed.cloud_url).map(|r| r.org_name).filter(|n| !n.is_empty()).unwrap_or_else(|| "your organization".into());
                        c.set_status(&format!("Removed from {org}: this PC is no longer managed by Glide Cloud"));
                        return;
                    }
                    // Quitting while another process enrolls: nothing to report.
                    Err(EnrollError::Stopped) => return,
                    Err(e) => {
                        c.set_status(&format!("Glide Cloud: {e}"));
                        return;
                    }
                }
            };
            let org = if enrollment.org_name.is_empty() { "your organization".to_string() } else { enrollment.org_name.clone() };
            c.set_status(&format!("Managed by {org} (Glide Cloud)"));
            // The cached org settings apply from the start, before the hub is back.
            let audit = Arc::new(AuditQueue::default());
            if let Some(s) = &enrollment.settings {
                audit.set_file_names(s.audit_file_names);
            }
            let agent = Arc::new(HostAgent {
                client: client0.with_device(&enrollment.device_token),
                store,
                grants,
                link: Arc::new(HubLink::default()),
                ui,
                hooks,
                audit,
                pending: Mutex::new(HashMap::new()),
                cancelled: Mutex::new(VecDeque::new()),
                active: Mutex::new(None),
                connecting: Mutex::new(None),
                accepting: AtomicBool::new(false),
                settings: Mutex::new(enrollment.settings.clone().unwrap_or_default()),
                stop: c.stop.clone(),
                os_version: facts.os_version.clone(),
                beat: Heartbeat::default(),
                status: c.status.clone(),
                org_name: Mutex::new(enrollment.org_name.clone()),
            });
            let _ = c.agent.set(agent.clone());
            agent.spawn_background();
            match hub::run(&agent.client, &AgentHub(agent.clone()), &agent.link, c.stop.as_atomic(), &sleep) {
                HubExit::Stopped => {}
                HubExit::Revoked(reason) => {
                    agent.revoked(&reason);
                    c.set_status(&format!("Removed from {}: this PC is no longer managed ({reason})", agent.org_label()));
                }
            }
        })
        .expect("spawn cloud thread");
    cloud
}

pub struct HostAgent {
    client: CloudClient,
    store: Store,
    grants: Arc<GrantStore>,
    link: Arc<HubLink>,
    ui: Arc<dyn HostUi>,
    hooks: HostHooks,
    pub audit: Arc<AuditQueue>,
    /// Offers waiting for the person's answer, by session id.
    pending: Mutex<HashMap<String, Prompt>>,
    /// Session ids a `session_cancel` named recently (at most `CANCELLED_KEPT`), written under
    /// the `pending` lock. Offers run on their own thread and cancels on the hub thread: a cancel
    /// that arrives before the offer registered its prompt or set `connecting` is found here
    /// instead of being lost.
    cancelled: Mutex<VecDeque<String>>,
    active: Mutex<Option<Arc<ActiveSession>>>,
    /// An accepted session between the answer and `active`: opening the relay and waiting for
    /// the viewer to join (up to `bridge::JOIN_WAIT`). `session_cancel`, revocation and stop
    /// close its relay socket at once instead of waiting.
    connecting: Mutex<Option<Connecting>>,
    /// An offer is being accepted (between the answer and the session starting).
    accepting: AtomicBool,
    settings: Mutex<Settings>,
    stop: Arc<StopFlag>,
    os_version: String,
    beat: Heartbeat,
    /// `HostCloud`'s status line ("Managed by Acme (Glide Cloud)").
    status: Arc<Mutex<String>>,
    /// The org's name (refreshed with `GET /v1/device` on each hub connection).
    org_name: Mutex<String>,
}

/// An approval prompt's outcome, decided once by whoever gets there first.
const PROMPT_OPEN: u8 = 0;
const PROMPT_ANSWERED: u8 = 1;
const PROMPT_TIMED_OUT: u8 = 2;
const PROMPT_CANCELLED: u8 = 3;

/// An open approval prompt. `state` is decided exactly once (answered here, timed out, or
/// cancelled by the cloud), so a timeout racing a cancel can't leave the offer unanswered.
#[derive(Clone)]
struct Prompt {
    state: Arc<AtomicU8>,
    /// Tells the dialog to close (it then returns Decline).
    close: Arc<AtomicBool>,
    /// Wakes the timeout thread.
    wakeup: Arc<StopFlag>,
}

impl Prompt {
    fn new() -> Prompt {
        Prompt { state: Arc::new(AtomicU8::new(PROMPT_OPEN)), close: Arc::new(AtomicBool::new(false)), wakeup: StopFlag::new() }
    }
    /// Decides the outcome if nobody has yet; true when this call decided it.
    fn decide(&self, outcome: u8) -> bool {
        let won = self.state.compare_exchange(PROMPT_OPEN, outcome, Ordering::SeqCst, Ordering::SeqCst).is_ok();
        self.close.store(true, Ordering::SeqCst);
        self.wakeup.stop();
        won
    }
}

/// An accepted session whose relay is being opened.
struct Connecting {
    session_id: String,
    ws: Option<Arc<dyn WebSocket>>,
    cancelled: Arc<AtomicBool>,
}

/// A session id or reason from the cloud, safe to log (no control characters, bounded).
pub(crate) fn loggable(s: &str) -> String {
    super::api::truncate_display(&super::api::clean_display(s), 80)
}

/// Frees the session slot reservation on every exit.
struct Reservation<'a>(&'a HostHooks);
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        (self.0.release)();
    }
}

/// The hub's view of the agent.
pub struct AgentHub(pub Arc<HostAgent>);

impl HubHandler for AgentHub {
    fn frame(&self, f: ServerFrame, _link: &HubLink) {
        match f {
            // Keys a frame leaves out keep their current value (§6.4, §6.7).
            ServerFrame::Hello { settings: u, .. } | ServerFrame::Settings { settings: u } => match u.apply(Some(&self.0.settings())) {
                Ok(s) => self.0.apply_settings(s),
                Err(e) => log(&format!("cloud: settings ignored: {e}")),
            },
            ServerFrame::SessionOffer(o) => {
                // `frame` runs on the hub thread; the offer may wait for a person for 50 s.
                let me = self.0.clone();
                thread::spawn(move || me.handle_offer(*o));
            }
            ServerFrame::SessionCancel { session_id, reason } => self.0.cancel(&session_id, &reason),
            _ => {}
        }
    }
    fn connected(&self) {
        log("cloud: hub connected");
        self.0.set_managed_status(false);
        // Refresh the device name, tags and org name (§6.7), off the hub thread.
        let me = self.0.clone();
        thread::spawn(move || me.refresh_device());
        if self.0.beat.on_connect() {
            let _ = self.0.heartbeat();
        }
    }
    fn disconnected(&self, why: &str) {
        log(&format!("cloud: hub disconnected ({why})"));
    }
    fn credentials_refused(&self) {
        log("cloud: Glide Cloud keeps refusing this device's token (401, not a revocation); still retrying");
        self.0.set_managed_status(true);
    }
}

impl HostAgent {
    fn spawn_background(self: &Arc<Self>) {
        let me = self.clone();
        thread::spawn(move || {
            me.audit.run(&me.client, &me.stop, || {
                if me.beat.due() {
                    if let Err(e) = me.heartbeat() {
                        if e.is_revocation() {
                            // The hub reconnects, sees the revocation and ends with Revoked.
                            me.link.close();
                        }
                    }
                }
            });
        });
    }

    /// The org's name, or "your organization".
    /// The "Managed by …" status line, while it is the one shown (not a removal or an error).
    fn set_managed_status(&self, refused: bool) {
        let mut st = self.status.lock().unwrap();
        if st.starts_with("Managed by ") {
            *st = format!("Managed by {} (Glide Cloud){}", self.org_label(), if refused { ": credentials refused, retrying" } else { "" });
        }
    }

    pub fn org_label(&self) -> String {
        let n = self.org_name.lock().unwrap().clone();
        if n.is_empty() {
            "your organization".into()
        } else {
            n
        }
    }

    /// `GET /v1/device`: refresh the device name, tags and org name (and the status line). A
    /// `401 device_revoked` means the device was revoked: the hub is closed, its reconnect sees
    /// the revocation and ends with `Revoked`. A bare `401` is only logged.
    pub fn refresh_device(&self) {
        let Ok(Some(mut e)) = self.store.load() else { return };
        if e.revoked {
            return;
        }
        match enroll::refresh_device(&self.store, &self.client, &mut e) {
            Ok(d) => {
                *self.org_name.lock().unwrap() = e.org_name.clone();
                self.set_managed_status(false);
                log(&format!("cloud: device “{}” (tags: {})", d.name, d.tags.join(", ")));
            }
            Err(err) if err.is_revocation() => {
                log("cloud: GET /v1/device: this device was revoked");
                self.link.close();
            }
            Err(err) => log(&format!("cloud: GET /v1/device: {err}")),
        }
    }

    fn heartbeat(&self) -> Result<(), super::client::CloudError> {
        self.client.heartbeat(&HeartbeatRequest { app_version: app_version().into(), os_version: self.os_version.clone(), name: None })
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    fn apply_settings(&self, s: Settings) {
        self.audit.set_file_names(s.audit_file_names);
        enroll::remember_settings(&self.store, &s);
        (self.hooks.settings)(&s);
        *self.settings.lock().unwrap() = s;
    }

    pub fn active(&self) -> Option<Arc<ActiveSession>> {
        self.active.lock().unwrap().clone()
    }

    fn answer(&self, session_id: &str, accept: bool, reason: Option<&str>) -> bool {
        let r = self.link.send(&DeviceFrame::SessionAnswer { session_id: session_id.into(), accept, reason: reason.map(str::to_string) });
        if let Err(e) = &r {
            log(&format!("cloud: couldn't answer the offer for {}: {e}", loggable(session_id)));
        }
        r.is_ok()
    }

    /// Decides an offer and, if accepted, runs the session (blocks until it ends).
    pub fn handle_offer(&self, o: SessionOffer) {
        if o.session_id.trim().is_empty() {
            log("cloud: ignoring an offer without a session_id (it can't be answered)");
            return;
        }
        // Everything below logs the id as is: it must be a plain cloud id first.
        if !o.session_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || o.session_id.len() > 64 {
            log(&format!("cloud: declining {}: not a session id", loggable(&o.session_id)));
            self.answer(&o.session_id, false, Some(decline::POLICY));
            return;
        }
        // Never the email address in the local log (`User::log_label`).
        log(&format!("cloud: session {} requested by {} from “{}”", loggable(&o.session_id), o.user.log_label(), loggable(&o.viewer.name)));
        if let Some(field) = o.missing_security_field() {
            log(&format!("cloud: declining {}: the offer has no {field}", o.session_id));
            self.answer(&o.session_id, false, Some(decline::POLICY));
            return;
        }
        let settings = self.settings();
        if !version_ok(app_version(), settings.min_app_version.as_deref()) {
            log(&format!("cloud: declining {}: this app is older than the org's minimum {:?}", o.session_id, settings.min_app_version));
            self.ui.notice(&super::settings::update_required(settings.min_app_version.as_deref().unwrap_or("")));
            self.answer(&o.session_id, false, Some(decline::POLICY));
            return;
        }
        if parse_key(&o.viewer.public_key).is_none() {
            log(&format!("cloud: declining {}: the offer has no valid viewer key", o.session_id));
            self.answer(&o.session_id, false, Some(decline::POLICY));
            return;
        }
        // The ticket only ever goes to this cloud's own relay for this session.
        if let Err(e) = super::client::check_relay_url(&self.client.base, &o.relay_url, &o.session_id) {
            log(&format!("cloud: declining {}: {e}", o.session_id));
            self.answer(&o.session_id, false, Some(decline::POLICY));
            return;
        }
        if expired(&o.expires_at, SystemTime::now()) {
            log(&format!("cloud: declining {}: the offer expired at {}", o.session_id, o.expires_at));
            self.answer(&o.session_id, false, Some(decline::TIMEOUT));
            return;
        }
        if (self.hooks.busy)() || self.active().is_some() || self.accepting.swap(true, Ordering::SeqCst) {
            log(&format!("cloud: declining {}: busy with another session", o.session_id));
            self.answer(&o.session_id, false, Some(decline::BUSY));
            return;
        }
        let _accepting = ResetOnDrop(&self.accepting);
        if o.approval_required() {
            let prompt = Prompt::new();
            {
                let mut p = self.pending.lock().unwrap();
                if self.was_cancelled(&o.session_id) {
                    log(&format!("cloud: {} was cancelled before its prompt opened", o.session_id));
                    return; // nobody waits for an answer
                }
                p.insert(o.session_id.clone(), prompt.clone());
            }
            {
                let prompt = prompt.clone();
                thread::spawn(move || {
                    if prompt.wakeup.sleep(APPROVAL_TIMEOUT) {
                        prompt.decide(PROMPT_TIMED_OUT);
                    }
                });
            }
            let answer = self.ui.approve(&o, prompt.close.clone());
            prompt.decide(PROMPT_ANSWERED);
            self.pending.lock().unwrap().remove(&o.session_id);
            match prompt.state.load(Ordering::SeqCst) {
                PROMPT_TIMED_OUT => {
                    log(&format!("cloud: {} not answered in {} s; declined", o.session_id, APPROVAL_TIMEOUT.as_secs()));
                    self.answer(&o.session_id, false, Some(decline::TIMEOUT));
                    return;
                }
                PROMPT_CANCELLED => {
                    log(&format!("cloud: {} was cancelled", o.session_id));
                    return; // session_cancel: nobody waits for an answer
                }
                _ => {}
            }
            if answer == Approval::Decline {
                log(&format!("cloud: {} declined here", o.session_id));
                self.answer(&o.session_id, false, Some(decline::DECLINED));
                return;
            }
            // The org may have raised its minimum version while the prompt was open.
            let settings = self.settings();
            if !version_ok(app_version(), settings.min_app_version.as_deref()) {
                log(&format!("cloud: declining {}: the org's minimum version changed while waiting for approval", o.session_id));
                self.answer(&o.session_id, false, Some(decline::POLICY));
                return;
            }
        }
        // Reserve the session slot (atomically refused if a LAN session started while the prompt
        // was open: never displace it). From here until the session ends, LAN viewers are
        // answered busy instead of replacing this session.
        if (self.hooks.busy)() || self.active().is_some() || !(self.hooks.reserve)() {
            log(&format!("cloud: declining {}: another session started while waiting for approval", o.session_id));
            self.answer(&o.session_id, false, Some(decline::BUSY));
            return;
        }
        let _reservation = Reservation(&self.hooks);
        // The grant's lifetime starts now, at acceptance (§6.7).
        let (now, wall) = (Instant::now(), SystemTime::now());
        if expired(&o.expires_at, wall) {
            log(&format!("cloud: declining {}: accepted after the offer expired at {}", o.session_id, o.expires_at));
            self.answer(&o.session_id, false, Some(decline::TIMEOUT));
            return;
        }
        let Some(grant) = Grant::from_offer(&o, now, wall) else {
            self.answer(&o.session_id, false, Some(decline::POLICY));
            return;
        };
        self.accept(o, grant, now);
    }

    fn accept(&self, o: SessionOffer, grant: Grant, now: Instant) {
        let sid = o.session_id.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        *self.connecting.lock().unwrap() = Some(Connecting { session_id: sid.clone(), ws: None, cancelled: cancelled.clone() });
        let _connecting = ClearConnecting(&self.connecting);
        // A cancel that came before `connecting` was set (after it, `cancel` aborts it).
        if self.was_cancelled(&sid) {
            log(&format!("cloud: {sid} was cancelled before it was accepted"));
            return;
        }
        self.grants.insert(grant.clone(), now);
        if !self.answer(&sid, true, None) {
            self.grants.cancel(&sid);
            return;
        }
        log(&format!("cloud: accepted {sid}; opening the relay"));
        // A relay failure after accepting: reported as client.error and session_state ended (the
        // cloud and viewer stop waiting). After a cancel nothing is reported: nobody waits.
        let failed = |what: &str, e: &str| {
            self.grants.cancel(&sid);
            if cancelled.load(Ordering::SeqCst) {
                log(&format!("cloud: {sid} was cancelled while the relay was opening"));
                return;
            }
            log(&format!("cloud: relay for {sid}: {e}"));
            self.audit.client_error(Some(&sid), what, e);
            let _ = self.link.send(&DeviceFrame::SessionState { session_id: sid.clone(), state: "ended".into(), detail: Some(format!("{what}: {e}")) });
            let _ = self.audit.flush(&self.client);
        };
        let ws = match self.client.relay(&o.relay_url, &sid, &o.ticket) {
            Ok(ws) => ws,
            Err(e) => return failed("relay_connect", &e.to_string()),
        };
        {
            let mut c = self.connecting.lock().unwrap();
            match c.as_mut() {
                Some(c) if !c.cancelled.load(Ordering::SeqCst) => c.ws = Some(ws.clone()),
                _ => {
                    drop(c);
                    ws.close(super::api::close::NORMAL, "cancelled");
                    return failed("relay", "cancelled");
                }
            }
        }
        let (stream, bridge) = match bridge::open(ws, &|| log(&format!("cloud: {sid}: waiting for the viewer on the relay"))) {
            Ok(x) => x,
            Err(e) => return failed("relay", &e.to_string()),
        };
        let active = Arc::new(ActiveSession {
            session_id: sid.clone(),
            user: grant.user.clone(),
            viewer_name: grant.viewer_name.clone(),
            permissions: grant.permissions,
            audit: self.audit.clone(),
            bridge,
            link: self.link.clone(),
            ended: AtomicBool::new(false),
            authenticated: AtomicBool::new(false),
        });
        *self.active.lock().unwrap() = Some(active.clone());
        // Cleared however this returns, a panic in the session included: a stale `active` would
        // decline every later offer `busy` and keep "End session" pointing at a dead session.
        let _clear = ClearActive(&self.active, &active);
        // A cancel that came in while the bridge was opening (before `active` was set).
        if cancelled.load(Ordering::SeqCst) {
            active.end();
        }
        self.accepting.store(false, Ordering::SeqCst);
        self.ui.session_changed();
        if !active.live() {
            log(&format!("cloud: {sid} was cancelled before it started"));
        } else if let Err(e) = (self.hooks.run_session)(stream, active.clone()) {
            log(&format!("cloud: session {sid}: handshake failed: {e}"));
            self.audit.client_error(Some(&sid), "handshake", &e);
        }
        active.end();
        active.bridge.join();
        self.grants.cancel(&sid);
        let detail = active.bridge.close_reason().map(|(c, r)| format!("{c} {r}").trim().to_string());
        let _ = self.link.send(&DeviceFrame::SessionState { session_id: sid.clone(), state: "ended".into(), detail });
        *self.active.lock().unwrap() = None;
        self.ui.session_changed();
        log(&format!("cloud: session {sid} ended"));
        let _ = self.audit.flush(&self.client);
    }

    /// Closes the relay of the session being connected (`session_id`, or any): the bridge's
    /// wait for the viewer ends at once.
    fn abort_connecting(&self, session_id: Option<&str>, why: &str) {
        let ws = {
            let c = self.connecting.lock().unwrap();
            match c.as_ref() {
                Some(c) if session_id.is_none_or(|s| s == c.session_id) => {
                    c.cancelled.store(true, Ordering::SeqCst);
                    c.ws.clone()
                }
                _ => None,
            }
        };
        if let Some(ws) = ws {
            ws.close(super::api::close::NORMAL, why);
        }
    }

    fn was_cancelled(&self, session_id: &str) -> bool {
        self.cancelled.lock().unwrap().iter().any(|s| s == session_id)
    }

    fn cancel(&self, session_id: &str, reason: &str) {
        log(&format!("cloud: session {} cancelled ({})", loggable(session_id), loggable(reason)));
        let prompt = {
            let mut p = self.pending.lock().unwrap();
            let mut c = self.cancelled.lock().unwrap();
            if c.len() >= CANCELLED_KEPT {
                c.pop_front();
            }
            c.push_back(session_id.chars().take(64).collect());
            p.remove(session_id)
        };
        if let Some(p) = prompt {
            p.decide(PROMPT_CANCELLED);
        }
        self.grants.cancel(session_id);
        self.abort_connecting(Some(session_id), "cancelled");
        if let Some(a) = self.active().filter(|a| a.session_id == session_id) {
            a.end();
        }
    }

    /// End session from the tray: audited as ended by the host user.
    /// Ends the managed session as ended by the host user. The `end` call to the cloud (up to
    /// the HTTP timeout on a dead network) runs on its own thread; the receiver hears when it
    /// finished, so a caller (quitting) can wait for it with its own deadline.
    pub fn end_active_locally(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        let a = self.active()?;
        log(&format!("cloud: ending session {} here", a.session_id));
        self.audit.local_end(&a.session_id, true);
        a.end();
        let (tx, rx) = std::sync::mpsc::channel();
        let (c, sid) = (self.client.clone(), a.session_id.clone());
        thread::spawn(move || {
            if let Err(e) = c.end_session(&sid, false) {
                log(&format!("cloud: end session: {e}"));
            }
            let _ = tx.send(());
        });
        Some(rx)
    }

    /// `revoked` frame or a confirmed `401 device_revoked`: delete the enrollment, end everything.
    fn revoked(&self, reason: &str) {
        log(&format!("cloud: this device was revoked ({reason}); deleting its credentials"));
        // Keep {cloud_url, revoked, settings}: the last org settings stay in force, across
        // restarts, until the managed CloudURL is removed or changes (§6.7).
        let org = self.store.load().ok().flatten().map(|e| e.org_name).unwrap_or_default();
        if let Err(e) = self.store.mark_revoked(&self.client.base, Some(self.settings()), &org) {
            log(&format!("cloud: {e}"));
        }
        self.grants.clear();
        for (_, p) in self.pending.lock().unwrap().drain() {
            p.decide(PROMPT_CANCELLED);
        }
        self.abort_connecting(None, "revoked");
        if let Some(a) = self.active() {
            a.end();
        }
        self.stop.stop();
        self.ui.notice("This PC was removed from your organization's Glide Cloud.");
    }
}

struct ClearActive<'a>(&'a Mutex<Option<Arc<ActiveSession>>>, &'a Arc<ActiveSession>);
impl Drop for ClearActive<'_> {
    fn drop(&mut self) {
        self.1.end();
        let mut a = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if a.as_ref().is_some_and(|x| Arc::ptr_eq(x, self.1)) {
            *a = None;
        }
    }
}

struct ClearConnecting<'a>(&'a Mutex<Option<Connecting>>);
impl Drop for ClearConnecting<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = None;
    }
}

struct ResetOnDrop<'a>(&'a AtomicBool);
impl Drop for ResetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::cloud::api::OfferViewer;
    use crate::cloud::client::fake::FakeHttp;
    use crate::cloud::store::{temp_dir, Plain};
    use crate::cloud::transport::fake::{pair, FakeWs};
    use crate::cloud::transport::{WebSocket, WsMsg};
    use std::io::{Read, Write};

    pub(crate) struct ScriptUi {
        pub answer: Option<Approval>,
        pub asked: Mutex<Vec<String>>,
        pub delay: Duration,
    }
    impl HostUi for ScriptUi {
        fn approve(&self, o: &SessionOffer, cancel: Arc<AtomicBool>) -> Approval {
            self.asked.lock().unwrap().push(o.user.label());
            thread::sleep(self.delay);
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return Approval::Decline;
                }
                if let Some(a) = self.answer {
                    return a;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    pub(crate) fn offer(sid: &str, approval: &str) -> SessionOffer {
        SessionOffer {
            session_id: sid.into(),
            viewer: OfferViewer { device_id: "dev_v".into(), name: "Viewer PC".into(), public_key: "ab".repeat(32) },
            user: User { id: "usr_1".into(), email: "ada@example.com".into(), name: "Ada".into(), groups: None },
            permissions: Permissions { control: true, ..Default::default() },
            approval: approval.into(),
            relay_url: format!("wss://c.example.com/v1/relay/{sid}"),
            ticket: "tick.et".into(),
            expires_at: String::new(),
        }
    }

    struct Fixture {
        agent: Arc<HostAgent>,
        hub_server: Arc<FakeWs>,
        http: Arc<FakeHttp>,
        sessions: Arc<Mutex<Vec<String>>>,
        /// The grant's expiry as the session started.
        grant_expiry: Arc<Mutex<Option<Instant>>>,
        dir: std::path::PathBuf,
        /// What the `busy` hook answers (a LAN session in progress).
        busy: Arc<AtomicBool>,
        /// The session slot reservation (`reserve` / `release` hooks).
        reserved: Arc<AtomicBool>,
        /// The reservation was held when the last session ran.
        reserved_in_session: Arc<AtomicBool>,
    }

    impl Fixture {
        fn audit_empty(&self) -> bool {
            self.agent.audit.is_empty()
        }
    }

    fn fixture(answer: Option<Approval>, busy: bool) -> Fixture {
        fixture_with(answer, busy, Duration::ZERO)
    }

    /// `delay`: how long the person takes to answer the prompt.
    fn fixture_with(answer: Option<Approval>, busy: bool, delay: Duration) -> Fixture {
        let http = Arc::new(FakeHttp::default());
        let dir = temp_dir("hostagent");
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let s2 = sessions.clone();
        let grants = Arc::new(GrantStore::default());
        let grant_expiry = Arc::new(Mutex::new(None));
        let (g2, e2) = (grants.clone(), grant_expiry.clone());
        let busy = Arc::new(AtomicBool::new(busy));
        let b2 = busy.clone();
        let reserved = Arc::new(AtomicBool::new(false));
        let reserved_in_session = Arc::new(AtomicBool::new(false));
        let (r3, ris) = (reserved.clone(), reserved_in_session.clone());
        let agent = Arc::new(HostAgent {
            client: CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x"),
            store: Store::new(&dir, "cloud-host.dpapi", Arc::new(Plain)),
            grants,
            link: Arc::new(HubLink::default()),
            ui: Arc::new(ScriptUi { answer, asked: Mutex::new(vec![]), delay }),
            hooks: HostHooks {
                busy: Box::new(move || b2.load(Ordering::SeqCst)),
                reserve: Box::new({
                    let (b, r) = (busy.clone(), reserved.clone());
                    move || !b.load(Ordering::SeqCst) && !r.swap(true, Ordering::SeqCst)
                }),
                release: Box::new({
                    let r = reserved.clone();
                    move || r.store(false, Ordering::SeqCst)
                }),
                run_session: Box::new(move |mut stream: TcpStream, a: Arc<ActiveSession>| {
                    *e2.lock().unwrap() = g2.expires_of(&a.session_id);
                    ris.store(r3.load(Ordering::SeqCst), Ordering::SeqCst);
                    s2.lock().unwrap().push(a.session_id.clone());
                    if a.session_id.starts_with("ses_panic") {
                        panic!("a bug in the session");
                    }
                    a.authenticated();
                    let _ = stream.write_all(b"host-bytes");
                    let mut b = [0u8; 4];
                    let _ = stream.read_exact(&mut b);
                    // Sessions named ses_fail* fail their handshake.
                    if a.session_id.starts_with("ses_fail") {
                        return Err("the viewer's key isn't the one the cloud granted".into());
                    }
                    Ok(())
                }),
                settings: Box::new(|_| {}),
            },
            audit: Arc::new(AuditQueue::default()),
            pending: Mutex::new(HashMap::new()),
            cancelled: Mutex::new(VecDeque::new()),
            active: Mutex::new(None),
            connecting: Mutex::new(None),
            accepting: AtomicBool::new(false),
            settings: Mutex::new(Settings::default()),
            stop: StopFlag::new(),
            os_version: "10".into(),
            beat: Heartbeat::default(),
            status: Arc::new(Mutex::new("Managed by Acme (Glide Cloud)".into())),
            org_name: Mutex::new("Acme".into()),
        });
        let (hub_client, hub_server) = pair();
        agent.link.set_for_test(hub_client);
        Fixture { agent, hub_server, http, sessions, grant_expiry, dir, busy, reserved, reserved_in_session }
    }

    fn answers(ws: &FakeWs) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        while let Ok(WsMsg::Text(t)) = recv_timeout(ws) {
            out.push(serde_json::from_str(&t).unwrap());
        }
        out
    }

    fn recv_timeout(ws: &FakeWs) -> std::io::Result<WsMsg> {
        // Everything the agent sent has been sent by the time we look.
        ws.try_recv().ok_or_else(|| std::io::ErrorKind::WouldBlock.into())
    }

    #[test]
    fn approval_none_accepts_and_runs_the_session_over_the_relay() {
        let f = fixture(None, false);
        let (relay_client, relay_server) = pair();
        f.http.sockets.lock().unwrap().push_back(Ok(relay_client.clone()));
        relay_server.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap();
        // The viewer answers once the host's bytes reached the relay (the session then ends;
        // ending earlier could drop bytes still in the loopback socket).
        let (rc, rs) = (relay_client.clone(), relay_server.clone());
        let replier = thread::spawn(move || {
            let t = Instant::now();
            while !rc.sent.lock().unwrap().iter().any(|m| matches!(m, WsMsg::Binary(b) if b == b"host-bytes")) && t.elapsed() < Duration::from_secs(10) {
                thread::sleep(Duration::from_millis(2));
            }
            rs.send(WsMsg::Binary(b"ping".to_vec())).unwrap();
        });
        f.agent.handle_offer(offer("ses_1", "none"));
        replier.join().unwrap();
        assert_eq!(*f.sessions.lock().unwrap(), vec!["ses_1"]);
        let a = answers(&f.hub_server);
        assert_eq!(a[0], serde_json::json!({"type":"session_answer","session_id":"ses_1","accept":true}));
        assert_eq!(a[1]["state"], "connected");
        assert_eq!(a[2]["state"], "ended");
        assert_eq!(f.http.ws_urls.lock().unwrap()[0].0, "wss://c.example.com/v1/relay/ses_1?ticket=tick.et");
        // What the session wrote went to the relay; the grant is gone either way.
        assert!(relay_client.sent.lock().unwrap().iter().any(|m| matches!(m, WsMsg::Binary(b) if b == b"host-bytes")));
        assert!(f.agent.grants.is_empty());
        assert!(f.agent.active().is_none());
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[test]
    fn busy_declined_policy_timeout() {
        let f = fixture(None, true);
        f.agent.handle_offer(offer("ses_b", "none"));
        assert_eq!(answers(&f.hub_server)[0], serde_json::json!({"type":"session_answer","session_id":"ses_b","accept":false,"reason":"busy"}));

        let f = fixture(Some(Approval::Decline), false);
        f.agent.handle_offer(offer("ses_d", "required"));
        assert_eq!(answers(&f.hub_server)[0]["reason"], "declined");
        assert!(f.agent.grants.is_empty(), "no grant without acceptance");

        let f = fixture(None, false);
        *f.agent.settings.lock().unwrap() = Settings { min_app_version: Some("999.0".into()), ..Settings::default() };
        f.agent.handle_offer(offer("ses_p", "none"));
        assert_eq!(answers(&f.hub_server)[0]["reason"], "policy");

        let f = fixture(None, false);
        let mut o = offer("ses_k", "none");
        o.viewer.public_key = "zz".into();
        f.agent.handle_offer(o);
        assert_eq!(answers(&f.hub_server)[0]["reason"], "policy");
        assert!(f.sessions.lock().unwrap().is_empty());

        // A relay URL that isn't this cloud's own relay for the session: declined, ticket never sent.
        let f = fixture(None, false);
        let mut o = offer("ses_r", "none");
        o.relay_url = "wss://elsewhere.example.com/v1/relay/ses_r".into();
        f.agent.handle_offer(o);
        assert_eq!(answers(&f.hub_server)[0]["reason"], "policy");
        assert!(f.http.ws_urls.lock().unwrap().is_empty());
        assert!(f.agent.grants.is_empty());

        // Heartbeat: once on the first connect, then every 6 h.
        let hb = Heartbeat::default();
        assert!(!hb.due(), "nothing before the first connect");
        assert!(hb.on_connect());
        assert!(!hb.on_connect(), "reconnects don't heartbeat");
        assert!(!hb.due());
        assert!(hb.due_at(Instant::now() + HEARTBEAT_EVERY));
    }

    fn rfc3339_in(secs: i64) -> String {
        let now = SystemTime::now();
        let t = if secs >= 0 { now + Duration::from_secs(secs as u64) } else { now - Duration::from_secs((-secs) as u64) };
        crate::config::rfc3339_utc(t)
    }

    #[test]
    fn expired_offers_are_declined_before_prompting() {
        let f = fixture(Some(Approval::Accept), false);
        let mut o = offer("ses_e", "required");
        o.expires_at = rfc3339_in(-5);
        f.agent.handle_offer(o);
        assert_eq!(answers(&f.hub_server)[0], serde_json::json!({"type":"session_answer","session_id":"ses_e","accept":false,"reason":"timeout"}));
        // (The scripted prompt would have accepted: it was never shown.)
        assert!(f.sessions.lock().unwrap().is_empty() && f.agent.grants.is_empty());
        assert!(f.http.ws_urls.lock().unwrap().is_empty(), "the relay is never opened");
        // Busy still wins over prompting (no prompt, reason busy).
        let f = fixture(Some(Approval::Accept), true);
        f.agent.handle_offer(offer("ses_busy", "required"));
        assert_eq!(answers(&f.hub_server)[0]["reason"], "busy");
    }

    #[test]
    fn a_lan_session_started_during_the_prompt_is_not_displaced() {
        let f = fixture_with(Some(Approval::Accept), false, Duration::from_millis(300));
        let b = f.busy.clone();
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            b.store(true, Ordering::SeqCst);
        });
        f.agent.handle_offer(offer("ses_lan", "required"));
        t.join().unwrap();
        assert_eq!(answers(&f.hub_server)[0], serde_json::json!({"type":"session_answer","session_id":"ses_lan","accept":false,"reason":"busy"}));
        assert!(f.agent.grants.is_empty() && f.sessions.lock().unwrap().is_empty());
        assert!(f.http.ws_urls.lock().unwrap().is_empty(), "the relay is never opened");
    }

    #[test]
    fn offers_missing_security_fields_are_declined_with_policy() {
        for strip in ["viewer.public_key", "relay_url", "ticket"] {
            let f = fixture(Some(Approval::Accept), false);
            let mut o = offer("ses_m", "none");
            match strip {
                "viewer.public_key" => o.viewer.public_key.clear(),
                "relay_url" => o.relay_url.clear(),
                _ => o.ticket.clear(),
            }
            f.agent.handle_offer(o);
            assert_eq!(answers(&f.hub_server), vec![serde_json::json!({"type":"session_answer","session_id":"ses_m","accept":false,"reason":"policy"})], "{strip}");
            assert!(f.http.ws_urls.lock().unwrap().is_empty() && f.agent.grants.is_empty());
        }
        // Without a session id there is nothing to answer.
        let f = fixture(Some(Approval::Accept), false);
        let mut o = offer("ses_x", "none");
        o.session_id.clear();
        f.agent.handle_offer(o);
        assert!(answers(&f.hub_server).is_empty());
        // From the wire: the hub decodes an offer without a ticket, and the agent declines it.
        let o: SessionOffer = serde_json::from_str(&format!(r#"{{"session_id":"ses_w","viewer":{{"public_key":"{}"}},"relay_url":"wss://c.example.com/v1/relay/ses_w"}}"#, "ab".repeat(32))).unwrap();
        let f = fixture(Some(Approval::Accept), false);
        f.agent.handle_offer(o);
        assert_eq!(answers(&f.hub_server)[0]["reason"], "policy");
    }

    #[test]
    fn grant_lifetime_starts_at_acceptance() {
        // The person takes 400 ms to accept; expires_at is far off, so the grant lives 120 s from
        // acceptance, not from the offer's arrival.
        let f = fixture_with(Some(Approval::Accept), false, Duration::from_millis(400));
        let (relay_client, relay_server) = pair();
        f.http.sockets.lock().unwrap().push_back(Ok(relay_client));
        relay_server.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap();
        relay_server.send(WsMsg::Binary(b"ping".to_vec())).unwrap();
        let mut o = offer("ses_g", "required");
        o.expires_at = rfc3339_in(3600);
        let arrived = Instant::now();
        f.agent.handle_offer(o);
        assert_eq!(*f.sessions.lock().unwrap(), vec!["ses_g"]);
        let exp = f.grant_expiry.lock().unwrap().expect("grant while the session starts");
        assert!(exp >= arrived + crate::cloud::grants::MAX_TTL + Duration::from_millis(400), "lifetime counted from acceptance");
        assert!(exp <= Instant::now() + crate::cloud::grants::MAX_TTL);

        // expires_at sooner than 120 s caps it.
        let f = fixture(None, false);
        let (relay_client, relay_server) = pair();
        f.http.sockets.lock().unwrap().push_back(Ok(relay_client));
        relay_server.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap();
        relay_server.send(WsMsg::Binary(b"ping".to_vec())).unwrap();
        let mut o = offer("ses_h", "none");
        o.expires_at = rfc3339_in(30);
        let t0 = Instant::now();
        f.agent.handle_offer(o);
        let exp = f.grant_expiry.lock().unwrap().unwrap();
        assert!(exp <= t0 + Duration::from_secs(31), "capped at expires_at");
    }

    #[test]
    fn relay_and_handshake_failures_are_client_errors() {
        let audit_events = |f: &Fixture| -> Vec<serde_json::Value> {
            f.http.requests.lock().unwrap().iter().filter(|r| r.url.ends_with("/v1/audit")).flat_map(|r| serde_json::from_slice::<serde_json::Value>(r.body.as_ref().unwrap()).unwrap()["events"].as_array().unwrap().clone()).collect()
        };
        // The relay can't be opened.
        let f = fixture(None, false);
        f.http.on("POST /v1/audit", 202, "");
        f.agent.handle_offer(offer("ses_r1", "none"));
        let ev = audit_events(&f);
        assert_eq!((ev[0]["type"].as_str(), ev[0]["session_id"].as_str(), ev[0]["detail"]["code"].as_str()), (Some("client.error"), Some("ses_r1"), Some("relay_connect")));
        // The cloud and the viewer stop waiting: session_state ended after the accept.
        let a = answers(&f.hub_server);
        assert_eq!((a[0]["accept"].as_bool(), a[1]["type"].as_str(), a[1]["state"].as_str()), (Some(true), Some("session_state"), Some("ended")));
        assert!(!f.reserved.load(Ordering::SeqCst), "the slot reservation is released");
        // The relay opens but the viewer never joins.
        let f = fixture(None, false);
        f.http.on("POST /v1/audit", 202, "");
        let (relay_client, relay_server) = pair();
        f.http.sockets.lock().unwrap().push_back(Ok(relay_client));
        relay_server.close(crate::cloud::api::close::PEER_DID_NOT_JOIN, "peer did not join");
        f.agent.handle_offer(offer("ses_r2", "none"));
        let ev = audit_events(&f);
        assert_eq!((ev[0]["type"].as_str(), ev[0]["detail"]["code"].as_str()), (Some("client.error"), Some("relay")));
        // The handshake fails.
        let f = fixture(None, false);
        f.http.on("POST /v1/audit", 202, "");
        let (relay_client, relay_server) = pair();
        f.http.sockets.lock().unwrap().push_back(Ok(relay_client));
        relay_server.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap();
        relay_server.send(WsMsg::Binary(b"ping".to_vec())).unwrap();
        f.agent.handle_offer(offer("ses_fail1", "none"));
        let ev = audit_events(&f);
        assert_eq!((ev[0]["type"].as_str(), ev[0]["session_id"].as_str(), ev[0]["detail"]["code"].as_str()), (Some("client.error"), Some("ses_fail1"), Some("handshake")));
    }

    /// `session_cancel` while the relay waits for the viewer closes the relay at once: no 70 s
    /// wait holding the slot, no client.error, no session.
    #[test]
    fn cancel_while_the_relay_waits_for_the_viewer() {
        let f = fixture(None, false);
        f.http.on("POST /v1/audit", 202, "");
        let (relay_client, relay_server) = pair();
        f.http.sockets.lock().unwrap().push_back(Ok(relay_client.clone()));
        relay_server.send(WsMsg::Text(r#"{"type":"waiting"}"#.into())).unwrap();
        let a2 = f.agent.clone();
        let t = Instant::now();
        let h = thread::spawn(move || a2.handle_offer(offer("ses_w", "none")));
        while f.agent.connecting.lock().unwrap().as_ref().is_none_or(|c| c.ws.is_none()) {
            assert!(t.elapsed() < Duration::from_secs(5), "the relay never opened");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(f.reserved.load(Ordering::SeqCst), "LAN viewers are refused while the relay opens");
        f.agent.cancel("ses_w", "viewer gave up");
        h.join().unwrap();
        assert!(t.elapsed() < Duration::from_secs(5));
        assert!(relay_client.closed.lock().unwrap().is_some(), "the relay socket was closed");
        assert!(f.sessions.lock().unwrap().is_empty());
        assert!(!f.reserved.load(Ordering::SeqCst) && f.agent.connecting.lock().unwrap().is_none());
        assert!(f.agent.grants.is_empty());
        assert_eq!(f.http.count("POST /v1/audit"), 0, "a cancel is not a client error");
        let a = answers(&f.hub_server);
        assert_eq!(a.len(), 1, "only the accept: {a:?}");
    }

    /// The slot reservation is taken at acceptance (a LAN session holding the slot means busy)
    /// and released when the session ends.
    #[test]
    fn the_slot_is_reserved_for_the_session_and_released_after() {
        let f = fixture(None, false);
        f.reserved.store(true, Ordering::SeqCst); // another managed session has it
        f.agent.handle_offer(offer("ses_x", "none"));
        assert_eq!(answers(&f.hub_server)[0]["reason"], "busy");
        assert!(f.agent.grants.is_empty());
        f.reserved.store(false, Ordering::SeqCst);
        let (relay_client, relay_server) = pair();
        f.http.sockets.lock().unwrap().push_back(Ok(relay_client.clone()));
        relay_server.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap();
        relay_server.send(WsMsg::Binary(b"ping".to_vec())).unwrap();
        f.agent.handle_offer(offer("ses_y", "none"));
        assert_eq!(*f.sessions.lock().unwrap(), vec!["ses_y"]);
        assert!(f.reserved_in_session.load(Ordering::SeqCst), "reserved while the session ran");
        assert!(!f.reserved.load(Ordering::SeqCst), "released after it ended");
    }

    #[test]
    fn hub_connection_refreshes_the_device() {
        let f = fixture(None, false);
        let enrolled = crate::cloud::store::Enrollment {
            cloud_url: "https://c.example.com".into(),
            device_id: "dev_h".into(),
            device_token: "gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            org_name: "Acme".into(),
            ..Default::default()
        };
        f.agent.store.save(&enrolled).unwrap();
        f.http.on("GET /v1/device", 200, r#"{"device_id":"dev_h","kind":"host","name":"Reception PC","tags":["lobby"],"org":{"id":"o","slug":"acme","name":"Acme Europe"}}"#);
        f.http.on("POST /v1/device/heartbeat", 204, "");
        AgentHub(f.agent.clone()).connected();
        let t = Instant::now();
        while !f.agent.status.lock().unwrap().contains("Europe") && t.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(f.http.count("GET /v1/device"), 1);
        assert_eq!(*f.agent.status.lock().unwrap(), "Managed by Acme Europe (Glide Cloud)");
        let e = f.agent.store.load().unwrap().unwrap();
        assert_eq!((e.device_name.as_str(), e.tags.clone(), e.org_name.as_str()), ("Reception PC", vec!["lobby".to_string()], "Acme Europe"));
        // A bare 401 is only logged.
        f.http.on("GET /v1/device", 401, "");
        f.agent.refresh_device();
        assert!(f.agent.link.is_connected());
        f.http.routes.lock().unwrap().clear();
        // 401 device_revoked closes the hub (whose reconnect then ends with Revoked).
        f.http.on("GET /v1/device", 401, r#"{"error":{"code":"device_revoked","message":"x"}}"#);
        f.agent.refresh_device();
        assert!(!f.agent.link.is_connected());
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    fn relay_with_viewer(f: &Fixture) {
        let (relay_client, relay_server) = pair();
        f.http.sockets.lock().unwrap().push_back(Ok(relay_client));
        relay_server.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap();
        std::mem::forget(relay_server); // kept open: the viewer never answers
    }

    /// A `session_cancel` that the hub thread handled before the offer's thread got going: the
    /// offer is dropped without an answer, whether it would prompt or accept straight away (L2).
    #[test]
    fn an_early_cancel_is_not_lost() {
        for approval in ["required", "none"] {
            let f = fixture(Some(Approval::Accept), false);
            let sid = format!("ses_early_{}", approval);
            f.agent.cancel(&sid, "viewer_cancelled");
            f.agent.handle_offer(offer(&sid, approval));
            assert!(answers(&f.hub_server).is_empty(), "{approval}: nothing answered");
            assert!(f.sessions.lock().unwrap().is_empty() && f.agent.grants.is_empty() && f.http.ws_urls.lock().unwrap().is_empty(), "{approval}: no relay");
            assert!(f.agent.pending.lock().unwrap().is_empty() && !f.reserved.load(Ordering::SeqCst));
            // Another session's offer still works.
            f.agent.handle_offer(offer("ses_fresh", "required"));
            assert_eq!(answers(&f.hub_server)[0]["session_id"], "ses_fresh");
            let _ = std::fs::remove_dir_all(&f.dir);
        }
    }

    /// A panic in the session still clears `active` and releases the slot (L3).
    #[test]
    fn a_panicking_session_clears_active() {
        let f = fixture(None, false);
        relay_with_viewer(&f);
        let agent = f.agent.clone();
        let r = thread::spawn(move || agent.handle_offer(offer("ses_panic", "none"))).join();
        assert!(r.is_err(), "the session panicked");
        assert!(f.agent.active().is_none(), "active cleared");
        assert!(!f.reserved.load(Ordering::SeqCst), "slot released");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    /// Quitting with a session running and a dead `end` call: at most the bound, and the
    /// `session.local_end` the session's own flush took is still sent (M2).
    #[test]
    fn shutdown_is_bounded_with_a_slow_end_call() {
        let f = fixture(None, false);
        relay_with_viewer(&f);
        f.http.on("POST /v1/sessions/ses_q/end", 204, "");
        f.http.slow("POST /v1/sessions/ses_q/end", Duration::from_secs(20));
        f.http.on("POST /v1/audit", 202, "");
        f.http.slow("POST /v1/audit", Duration::from_millis(400));
        let agent = f.agent.clone();
        let session = thread::spawn(move || agent.handle_offer(offer("ses_q", "none")));
        let t = Instant::now();
        while f.agent.active().is_none_or(|a| !a.live()) && t.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(f.agent.active().is_some(), "the session runs");
        let cloud = HostCloud { agent: OnceLock::new(), status: f.agent.status.clone(), grants: f.agent.grants.clone(), stop: f.agent.stop.clone() };
        let _ = cloud.agent.set(f.agent.clone());
        let t = Instant::now();
        cloud.shutdown(Duration::from_secs(2));
        let took = t.elapsed();
        // The end call takes 20 s: only the 2 s bound (plus scheduling) can have ended this.
        assert!(took < Duration::from_secs(12), "bounded: {took:?}");
        assert!(f.http.completed("POST /v1/audit") >= 1, "waited for the audit POST in flight to be answered");
        assert_eq!(f.http.completed("POST /v1/sessions/ses_q/end"), 0, "…but not for the slow end call");
        let sent = f.http.requests.lock().unwrap().iter().filter(|r| r.url.ends_with("/v1/audit")).any(|r| {
            r.body.as_ref().is_some_and(|b| String::from_utf8_lossy(b).contains("session.local_end"))
        });
        assert!(sent, "session.local_end reached the cloud");
        assert!(f.audit_empty());
        session.join().unwrap();
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[test]
    fn refused_credentials_show_in_the_status() {
        let f = fixture(None, false);
        let hub = AgentHub(f.agent.clone());
        hub.credentials_refused();
        assert_eq!(*f.agent.status.lock().unwrap(), "Managed by Acme (Glide Cloud): credentials refused, retrying");
        hub.connected();
        assert_eq!(*f.agent.status.lock().unwrap(), "Managed by Acme (Glide Cloud)");
        // A removal or an error line is never overwritten.
        *f.agent.status.lock().unwrap() = "Removed from Acme".into();
        hub.credentials_refused();
        assert_eq!(*f.agent.status.lock().unwrap(), "Removed from Acme");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[test]
    fn hello_merges_over_known_settings() {
        let f = fixture(None, false);
        let lan_off = Settings { lan_mode: false, allow_local_pairing: false, ..Settings::default() };
        *f.agent.settings.lock().unwrap() = lan_off.clone();
        let hub = AgentHub(f.agent.clone());
        let link = HubLink::default();
        // A hello without settings, then one with only an unrelated key: LAN mode stays off.
        hub.frame(serde_json::from_str(r#"{"type":"hello","device_id":"dev_h"}"#).unwrap(), &link);
        assert_eq!(f.agent.settings(), lan_off);
        hub.frame(serde_json::from_str(r#"{"type":"hello","settings":{"owner_access":false}}"#).unwrap(), &link);
        assert_eq!(f.agent.settings(), Settings { owner_access: false, ..lan_off });
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[test]
    fn revocation_keeps_the_last_settings() {
        let f = fixture(None, false);
        let enrolled = crate::cloud::store::Enrollment {
            cloud_url: "https://c.example.com".into(),
            device_id: "dev_h".into(),
            device_token: "gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            org_name: "Acme".into(),
            ..Default::default()
        };
        f.agent.store.save(&enrolled).unwrap();
        let lan_off = Settings { lan_mode: false, allow_local_pairing: false, ..Settings::default() };
        *f.agent.settings.lock().unwrap() = lan_off.clone();
        f.agent.revoked("admin");
        let r = f.agent.store.load().unwrap().unwrap();
        assert!(r.revoked && r.device_token.is_empty());
        assert_eq!((r.cloud_url.as_str(), r.settings, r.org_name.as_str()), ("https://c.example.com", Some(lan_off.clone()), "Acme"));
        // A restart with the same CloudURL: no enrollment, the record's settings apply.
        let managed = ManagedConfig { cloud_url: "https://c.example.com".into(), enrollment_token: Some("enr".into()), ..Default::default() };
        let applied = Arc::new(Mutex::new(Vec::new()));
        let a2 = applied.clone();
        let hooks = HostHooks { busy: Box::new(|| false), reserve: Box::new(|| true), release: Box::new(|| {}), run_session: Box::new(|_, _| Ok(())), settings: Box::new(move |s: &Settings| a2.lock().unwrap().push(s.clone())) };
        let ui: Arc<dyn HostUi> = Arc::new(ScriptUi { answer: None, asked: Mutex::new(vec![]), delay: Duration::ZERO });
        let facts = DeviceFacts { kind: enroll::Kind::Host, identity: crate::identity::Identity::from_bytes([1; 32]), name: "PC".into(), os_version: "10".into(), app_version: "0.4.0".into() };
        let cloud = start(managed, f.agent.store.clone(), f.http.clone(), facts, Arc::new(GrantStore::default()), ui, hooks);
        let t = Instant::now();
        while !cloud.status().starts_with("Removed") && t.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(cloud.status(), "Removed from Acme: this PC is no longer managed by Glide Cloud");
        assert_eq!(*applied.lock().unwrap(), vec![lan_off]);
        assert_eq!(f.http.count("POST /v1/enroll"), 0, "never enrolls again at that CloudURL");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    /// Startup applies cached settings only from a usable enrollment or a revocation record:
    /// a record that decodes, for the right CloudURL, but without valid device credentials
    /// (here one that would turn LAN mode on) is never trusted.
    #[test]
    fn startup_ignores_settings_from_an_invalid_record() {
        let lan_on = Settings { lan_mode: true, allow_local_pairing: true, ..Settings::default() };
        let base = crate::cloud::store::Enrollment {
            cloud_url: "https://c.example.com".into(),
            device_id: "dev_h".into(),
            device_token: "gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            settings: Some(lan_on.clone()),
            ..Default::default()
        };
        let cases = [
            (crate::cloud::store::Enrollment { device_token: String::new(), ..base.clone() }, false),
            (crate::cloud::store::Enrollment { device_token: "bogus".into(), ..base.clone() }, false),
            (crate::cloud::store::Enrollment { device_id: String::new(), ..base.clone() }, false),
            (crate::cloud::store::Enrollment { cloud_url: "https://other.example.com".into(), ..base.clone() }, false),
            (base.clone(), true),
        ];
        for (record, trusted) in cases {
            let f = fixture(None, false);
            f.agent.store.save(&record).unwrap();
            let managed = ManagedConfig { cloud_url: "https://c.example.com".into(), ..Default::default() };
            let applied = Arc::new(Mutex::new(Vec::new()));
            let a2 = applied.clone();
            let hooks = HostHooks { busy: Box::new(|| false), reserve: Box::new(|| true), release: Box::new(|| {}), run_session: Box::new(|_, _| Ok(())), settings: Box::new(move |s: &Settings| a2.lock().unwrap().push(s.clone())) };
            let ui: Arc<dyn HostUi> = Arc::new(ScriptUi { answer: None, asked: Mutex::new(vec![]), delay: Duration::ZERO });
            let facts = DeviceFacts { kind: enroll::Kind::Host, identity: crate::identity::Identity::from_bytes([1; 32]), name: "PC".into(), os_version: "10".into(), app_version: "0.4.0".into() };
            let cloud = start(managed, f.agent.store.clone(), f.http.clone(), facts, Arc::new(GrantStore::default()), ui, hooks);
            // Applied (or not) synchronously, before the background thread runs.
            let seen = applied.lock().unwrap().clone();
            cloud.stop();
            if trusted {
                assert_eq!(seen, vec![lan_on.clone()], "a usable enrollment's settings apply at startup");
            } else {
                assert!(seen.is_empty(), "settings from an invalid record applied: {record:?}");
            }
            let _ = std::fs::remove_dir_all(&f.dir);
        }
    }

    #[test]
    fn approval_prompt_text() {
        let mut o = offer("ses_t", "required");
        let (text, detail) = approval_text(&o);
        assert_eq!(text, "Someone from your organization asks to see and control this PC.\nAccept only if you expect this.");
        assert!(detail.starts_with("Name: Ada\nEmail: ada@example.com\nFrom: “Viewer PC”\nThis session: can use the keyboard and mouse;"), "{detail}");
        assert!(detail.ends_with("End it any time from the Glide icon (End session)."), "{detail}");
        o.permissions.control = false;
        o.user = User { name: "\u{202e}moc.live\u{202c}".into(), email: "x@example.com\u{7}".into(), ..Default::default() };
        o.viewer.name = "Evil\u{2066}PC\u{2069}\n".into();
        let (text, detail) = approval_text(&o);
        assert_eq!(text, "Someone from your organization asks to see this PC (view only).\nAccept only if you expect this.");
        assert!(!text.contains("control"));
        assert!(detail.starts_with("Name: moc.live\nEmail: x@example.com\nFrom: “EvilPC”\nThis session: view only;"), "{detail}");
        assert!(!detail.chars().any(|c| crate::cloud::api::unsafe_display_char(c) && c != '\n'));
        // Long names are capped for the dialog; the email keeps its domain.
        o.user = User { name: "N".repeat(100), email: format!("{}@corp.example.com", "l".repeat(100)), ..Default::default() };
        let (_, detail) = approval_text(&o);
        let lines: Vec<&str> = detail.lines().collect();
        assert_eq!(lines[0].chars().count(), "Name: ".len() + 32);
        assert!(lines[1].ends_with("@corp.example.com") && lines[1].chars().count() == "Email: ".len() + 48, "{}", lines[1]);
        assert!(!text.chars().any(|c| crate::cloud::api::unsafe_display_char(c) && c != '\n'));
    }

    /// The prompt's outcome is decided once: a cancel after a timeout can't make the agent skip
    /// the timeout answer, and an answer after either doesn't count.
    #[test]
    fn prompt_outcome_is_decided_once() {
        let p = Prompt::new();
        assert!(p.decide(PROMPT_TIMED_OUT));
        assert!(!p.decide(PROMPT_CANCELLED));
        assert!(!p.decide(PROMPT_ANSWERED));
        assert_eq!(p.state.load(Ordering::SeqCst), PROMPT_TIMED_OUT);
        assert!(p.close.load(Ordering::SeqCst) && p.wakeup.is_stopped());
        let p = Prompt::new();
        assert!(p.decide(PROMPT_ANSWERED));
        assert!(!p.decide(PROMPT_TIMED_OUT));
        assert_eq!(p.state.load(Ordering::SeqCst), PROMPT_ANSWERED);
    }

    #[test]
    fn cancel_closes_the_prompt_without_an_answer() {
        let f = fixture(None, false); // never answers by itself
        let a2 = f.agent.clone();
        let h = thread::spawn(move || a2.handle_offer(offer("ses_c", "required")));
        while f.agent.pending.lock().unwrap().is_empty() {
            thread::sleep(Duration::from_millis(5));
        }
        f.agent.cancel("ses_c", "viewer gave up");
        h.join().unwrap();
        assert!(answers(&f.hub_server).is_empty());
        assert!(f.sessions.lock().unwrap().is_empty());
    }

    impl HubLink {
        pub(crate) fn set_for_test(&self, ws: Arc<dyn WebSocket>) {
            self.set(Some(ws));
        }
    }
}

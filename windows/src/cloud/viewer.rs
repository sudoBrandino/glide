//! The Windows viewer's managed-mode agent (docs/ENTERPRISE.md §5.1–§5.3): enrollment, the hub
//! (settings, revocation), user sign-in with the device authorization grant, the list of reachable
//! hosts, and starting a session: `POST /v1/sessions` → relay → bridge → a loopback stream that the
//! existing connection code runs with target `relay:<session_id>` and the cloud-named host key
//! pinned in memory only.

use super::api::{DeviceStartResponse, HeartbeatRequest, HostEntry, Permissions, ServerFrame, SessionRequest, Settings, User};
use super::audit::AuditQueue;
use super::backoff::Backoff;
use super::bridge::{self, Bridge};
use super::client::{CloudClient, CloudError};
use super::devauth::{self, SignInError, SignInGate};
use super::enroll::{self, DeviceFacts, EnrollError};
use super::grants::parse_key;
use super::hub::{self, HubExit, HubHandler, HubLink};
use crate::util::StopFlag;
use super::managed::ManagedConfig;
use super::settings::{app_version, version_ok};
use super::store::{Enrollment, Store};
use super::transport::Http;
use crate::host::log;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// A managed session ready for the connection code.
pub struct ManagedSession {
    /// The app's end of the relay bridge: run the client handshake on it.
    pub stream: TcpStream,
    pub session_id: String,
    /// Pin for target `relay:<session_id>` (memory only).
    pub host_key: [u8; 32],
    pub host_name: String,
    pub permissions: Permissions,
    pub bridge: Bridge,
}

impl ManagedSession {
    pub fn target(&self) -> String {
        super::relay_target(&self.session_id)
    }
}

#[derive(Default)]
struct State {
    enrollment: Option<Enrollment>,
    /// Why there is no enrollment / the last cloud problem (status line).
    problem: Option<String>,
    hosts: Vec<HostEntry>,
    revoked: bool,
    /// After revocation: the last org settings, still applied (§6.7).
    revoked_settings: Option<Settings>,
    /// The hub's upgrade keeps getting a non-revocation 401 (`hub::REFUSED_AFTER` in a row).
    refused: bool,
}

pub struct ViewerAgent {
    managed: ManagedConfig,
    store: Store,
    http: Arc<dyn Http>,
    state: Mutex<State>,
    pub audit: Arc<AuditQueue>,
    link: Arc<HubLink>,
    stop: Arc<StopFlag>,
    /// Called (from any thread) when status, sign-in, hosts or settings change.
    on_change: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    heartbeat: super::host::Heartbeat,
    os_version: Mutex<String>,
}

fn now_s() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl ViewerAgent {
    pub fn new(managed: ManagedConfig, store: Store, http: Arc<dyn Http>) -> Arc<ViewerAgent> {
        // Only a usable enrollment or a revocation record for this CloudURL (`cached_for`).
        let stored = store.cached_for(&managed.cloud_url);
        // Revoked at this CloudURL: the record's settings keep applying, across restarts (§6.7).
        let revoked = stored.as_ref().is_some_and(|e| e.revoked);
        let revoked_settings = stored.as_ref().filter(|e| e.revoked).and_then(|e| e.settings.clone());
        let enrollment = stored.filter(|e| e.plausible());
        // The cached org settings apply from the start: a session may run before the hub is back.
        let audit = Arc::new(AuditQueue::default());
        if let Some(s) = enrollment.as_ref().and_then(|e| e.settings.as_ref()).or(revoked_settings.as_ref()) {
            audit.set_file_names(s.audit_file_names);
        }
        Arc::new(ViewerAgent {
            managed,
            store,
            http,
            state: Mutex::new(State { enrollment, revoked, revoked_settings, ..Default::default() }),
            audit,
            link: Arc::new(HubLink::default()),
            stop: StopFlag::new(),
            on_change: Mutex::new(None),
            heartbeat: Default::default(),
            os_version: Mutex::new(String::new()),
        })
    }

    pub fn set_on_change(&self, f: Box<dyn Fn() + Send + Sync>) {
        *self.on_change.lock().unwrap() = Some(f);
    }

    fn changed(&self) {
        if let Some(f) = self.on_change.lock().unwrap().as_ref() {
            f();
        }
    }

    /// Enroll (retrying) and run the hub, heartbeat and audit flushing in the background.
    pub fn start(self: &Arc<Self>, facts: DeviceFacts) {
        *self.os_version.lock().unwrap() = facts.os_version.clone();
        let me = self.clone();
        thread::Builder::new()
            .name("glide-cloud".into())
            .spawn(move || {
                let sleep = hub::sleeper(me.stop.clone());
                let client0 = CloudClient::new(&me.managed.cloud_url, me.http.clone());
                let mut backoff = Backoff::enrollment(); // 5 s doubling to 10 min (§6.7)
                let e = loop {
                    match enroll::ensure(&me.managed, &me.store, &client0, &facts, &me.stop) {
                        Ok(e) => break e,
                        Err(EnrollError::Retry(err)) => {
                            me.set_problem(Some(format!("Can't reach your organization's Glide service yet ({err})")));
                            if !sleep(backoff.next_delay()) {
                                return;
                            }
                        }
                        // The enrollment file can't be read or written right now: no org settings
                        // are known, so LAN mode stays off; try again.
                        Err(EnrollError::Storage(err)) => {
                            me.set_problem(Some(err));
                            if !sleep(backoff.next_delay()) {
                                return;
                            }
                        }
                        Err(EnrollError::Refused(err)) => {
                            me.set_problem(Some(format!("Your organization refused this PC's enrollment: {err}")));
                            return;
                        }
                        Err(EnrollError::UpdateRequired) => {
                            log("cloud: enrollment refused: proof_required (this build sent no key proof)");
                            me.set_problem(Some("This PC is already enrolled with your organization. Update Glide to enroll it again.".into()));
                            return;
                        }
                        Err(EnrollError::Revoked) => {
                            // Revoked here before (or 409 device_revoked): the last settings stay.
                            log("cloud: this device was revoked by the organization; not enrolling again");
                            {
                                let mut st = me.state.lock().unwrap();
                                st.revoked = true;
                                st.revoked_settings = me.store.revoked_for(&me.managed.cloud_url).and_then(|r| r.settings).or(st.revoked_settings.take());
                            }
                            me.changed();
                            return;
                        }
                        // Quitting while another process enrolls: nothing to report.
                        Err(EnrollError::Stopped) => return,
                        Err(err) => {
                            me.set_problem(Some(err.to_string()));
                            return;
                        }
                    }
                };
                {
                    let mut st = me.state.lock().unwrap();
                    // Keep a user token loaded at startup (same file).
                    st.enrollment = Some(e);
                    st.problem = None;
                }
                me.changed();
                let device_client = client0.with_device(&me.device_token().unwrap_or_default());
                {
                    let me = me.clone();
                    let c = device_client.clone();
                    let os = facts.os_version.clone();
                    thread::spawn(move || {
                        me.audit.run(&c, &me.stop, || {
                            if me.heartbeat.due() {
                                if let Err(e) = c.heartbeat(&HeartbeatRequest { app_version: app_version().into(), os_version: os.clone(), name: None }) {
                                    if e.is_revocation() {
                                        me.link.close();
                                    }
                                }
                            }
                        });
                    });
                }
                if me.signed_in().is_some() {
                    let _ = me.refresh_hosts();
                }
                match hub::run(&device_client, &ViewerHub(me.clone()), &me.link, me.stop.as_atomic(), &sleep) {
                    HubExit::Stopped => {}
                    HubExit::Revoked(reason) => me.revoked(&reason),
                }
            })
            .expect("spawn cloud thread");
    }

    fn set_problem(&self, p: Option<String>) {
        if let Some(p) = &p {
            log(&format!("cloud: {p}"));
        }
        self.state.lock().unwrap().problem = p;
        self.changed();
    }

    fn device_token(&self) -> Option<String> {
        self.state.lock().unwrap().enrollment.as_ref().map(|e| e.device_token.clone())
    }

    fn client(&self) -> Option<CloudClient> {
        let st = self.state.lock().unwrap();
        let e = st.enrollment.as_ref()?;
        Some(CloudClient::new(&e.cloud_url, self.http.clone()).with_device(&e.device_token).with_user(e.live_user_token(now_s())))
    }

    /// The managed (normalized) CloudURL.
    pub fn cloud_url(&self) -> &str {
        &self.managed.cloud_url
    }

    pub fn enrolled(&self) -> bool {
        self.state.lock().unwrap().enrollment.is_some()
    }

    pub fn org_name(&self) -> String {
        self.state.lock().unwrap().enrollment.as_ref().map(|e| e.org_name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| "your organization".into())
    }

    /// The signed-in user, while the user token is live.
    pub fn signed_in(&self) -> Option<User> {
        let st = self.state.lock().unwrap();
        let e = st.enrollment.as_ref()?;
        e.live_user_token(now_s())?;
        Some(e.user.clone().unwrap_or_default())
    }

    /// The org settings in force: the enrollment's, or after revocation the last ones received.
    pub fn settings(&self) -> Option<Settings> {
        let st = self.state.lock().unwrap();
        match &st.enrollment {
            Some(e) => e.settings.clone(),
            None => st.revoked_settings.clone(),
        }
    }

    pub fn local_lan_disabled(&self) -> bool {
        self.managed.disable_lan_mode
    }

    pub fn lan_allowed(&self) -> bool {
        super::settings::lan_allowed(self.settings().as_ref(), self.managed.disable_lan_mode)
    }

    pub fn local_pairing_allowed(&self) -> bool {
        super::settings::local_pairing_allowed(self.settings().as_ref(), self.managed.disable_lan_mode)
    }

    /// The org line for the UI ("Acme — signed in as Ada (ada@example.com)").
    pub fn status_line(&self) -> String {
        let (problem, revoked, enrolled, refused) = {
            let st = self.state.lock().unwrap();
            (st.problem.clone(), st.revoked, st.enrollment.is_some(), st.refused)
        };
        if revoked {
            return "This PC was removed from your organization's Glide Cloud.".into();
        }
        if !enrolled {
            return problem.unwrap_or_else(|| "Connecting to your organization's Glide service…".into());
        }
        let org = self.org_name();
        if let Some(min) = self.settings().and_then(|s| s.min_app_version).filter(|m| !version_ok(app_version(), Some(m))) {
            return super::settings::update_required(&min);
        }
        if refused {
            return format!("{org} — Glide Cloud refused this PC's credentials; retrying");
        }
        match self.signed_in() {
            Some(u) => format!("{org} — signed in as {}", u.label()),
            None => format!("{org} — not signed in"),
        }
    }

    pub fn hosts(&self) -> Vec<HostEntry> {
        self.state.lock().unwrap().hosts.clone()
    }

    /// Step 1 of sign-in (§5.2): the code to show and the page to open.
    pub fn begin_sign_in(&self) -> Result<DeviceStartResponse, String> {
        let c = self.client().ok_or_else(|| self.status_line())?;
        c.device_start().map_err(|e| {
            // A 401 here is about the device token: revoked, or a bare refusal (kept).
            if e.is_unauthorized() && (e.is_revocation() || self.device_revoked()) {
                self.revoked("device_revoked");
                return self.status_line();
            }
            e.user_message()
        })
    }

    /// Step 2: poll until approved; stores the user token. `gate` settles the race with the
    /// dialog's Cancel once (`SignInGate`): a token that arrives after a Cancel is revoked and
    /// never installed, and once the sign-in commits a Cancel loses (`gate.cancel()` is false)
    /// and the caller reports the sign-in instead of dismissing it.
    pub fn finish_sign_in(&self, start: &DeviceStartResponse, gate: &SignInGate) -> Result<User, SignInError> {
        let user = self.complete_sign_in(start, gate)?;
        let _ = self.refresh_hosts();
        Ok(user)
    }

    /// `finish_sign_in` without the host refresh that follows it: once this returns, the
    /// outcome is final and nothing but local state changed after the commit (the sign-in
    /// dialog waits for it when its Cancel lost the race).
    pub fn complete_sign_in(&self, start: &DeviceStartResponse, gate: &SignInGate) -> Result<User, SignInError> {
        let c = self.client().ok_or_else(|| SignInError::Failed("not enrolled".into()))?;
        let t = devauth::poll(&c, start, gate, &|d| {
            let end = Instant::now() + d;
            while Instant::now() < end {
                if gate.is_cancelled() {
                    return false;
                }
                thread::sleep(Duration::from_millis(100));
            }
            true
        })
        .inspect_err(|e| {
            // A final failure may be a revoked device (the Mac treats a 401 here the same way).
            if matches!(e, SignInError::Failed(_)) && self.device_revoked() {
                self.revoked("device_revoked");
            }
        })?;
        // The one decision point: from here on either the sign-in completes or the token is
        // revoked, whatever the dialog does meanwhile.
        let revoke = |why: &str| {
            log(&format!("cloud: {why}; revoking the token it was issued"));
            if let Err(e) = c.clone().with_user(Some(&t.user_token)).signout() {
                log(&format!("cloud: revoking the discarded sign-in: {e}"));
            }
        };
        if !gate.commit() {
            // Cancelled while the last poll was in flight: don't sign in after all.
            revoke("sign-in cancelled after approval");
            return Err(SignInError::Cancelled);
        }
        let exp = crate::config::rfc3339_utc(SystemTime::now() + Duration::from_secs(t.expires_in));
        let user = t.user.clone();
        let device_id = {
            let mut st = self.state.lock().unwrap();
            let Some(e) = st.enrollment.as_mut() else {
                drop(st);
                // Revoked (or re-enrolled) while the sign-in was pending.
                revoke("the enrollment went away during sign-in");
                return Err(SignInError::Failed("not enrolled".into()));
            };
            e.user_token = Some(t.user_token.clone());
            e.user_token_expires = Some(exp.clone());
            e.user = Some(user.clone());
            e.device_id.clone()
        };
        // Only the user fields (the hub may be saving newer settings at the same time).
        let saved = self.store.update(|e| {
            if e.device_id != device_id || e.revoked {
                return false;
            }
            (e.user_token, e.user_token_expires, e.user) = (Some(t.user_token.clone()), Some(exp.clone()), Some(user.clone()));
            true
        });
        if let Err(e) = saved {
            log(&format!("cloud: {e} (signed in for this run only)"));
        }
        log(&format!("cloud: signed in as {}", user.log_label()));
        self.changed();
        Ok(user)
    }

    /// Signs out (revokes the user token at the cloud, best effort) and forgets it here.
    pub fn sign_out(&self) {
        if let Some(c) = self.client() {
            if let Err(e) = c.signout() {
                log(&format!("cloud: sign-out: {e}"));
            }
        }
        self.forget_user();
    }

    fn forget_user(&self) {
        {
            let mut st = self.state.lock().unwrap();
            st.hosts.clear();
            if let Some(e) = st.enrollment.as_mut() {
                e.clear_user();
            }
        }
        if let Err(err) = self.store.update(|e| {
            e.clear_user();
            true
        }) {
            log(&format!("cloud: {err}"));
        }
        self.changed();
    }

    /// A user call answered 401: the user token is no longer good (expired or signed out
    /// elsewhere), unless the device itself was revoked (checked with `GET /v1/device`).
    fn on_user_error(&self, e: &CloudError) {
        if !e.is_unauthorized() {
            return;
        }
        if e.is_revocation() || self.device_revoked() {
            return self.revoked("device_revoked");
        }
        log("cloud: the user token was refused; signing out here");
        self.forget_user();
    }

    /// `GET /v1/device` answers `401 device_revoked` (only that counts as a revocation, §6.7).
    fn device_revoked(&self) -> bool {
        self.client().is_some_and(|c| c.device().is_err_and(|e| e.is_revocation()))
    }

    pub fn refresh_hosts(&self) -> Result<Vec<HostEntry>, String> {
        let c = self.client().ok_or_else(|| self.status_line())?;
        if self.signed_in().is_none() {
            return Err("Sign in to your organization to see its computers.".into());
        }
        match c.hosts() {
            Ok(h) => {
                let mut hosts = h.hosts;
                hosts.sort_by_key(|h| (!h.online, h.name.to_lowercase()));
                self.state.lock().unwrap().hosts = hosts.clone();
                self.changed();
                Ok(hosts)
            }
            Err(e) => {
                self.on_user_error(&e);
                Err(e.user_message())
            }
        }
    }

    /// Requests a session with `host_id` and opens the relay (blocks: up to 60 s for the host's
    /// approval, then up to 70 s for it to join). `status` gets progress lines.
    /// `view_only` ("Connect (view only)") asks for `view_only: true`: the cloud lowers control to
    /// false and clipboard and files to off (§8). Once the cloud has created the session, every
    /// failure here ends it (`POST /v1/sessions/{id}/end`).
    pub fn connect(&self, host_id: &str, host_label: &str, view_only: bool, status: &dyn Fn(String)) -> Result<ManagedSession, String> {
        if let Some(min) = self.settings().and_then(|s| s.min_app_version).filter(|m| !version_ok(app_version(), Some(m))) {
            return Err(super::settings::update_required(&min));
        }
        let c = self.client().ok_or_else(|| self.status_line())?;
        if self.signed_in().is_none() {
            return Err("Sign in to your organization first.".into());
        }
        // Anything but "none" (missing included) means the host asks first (§6.7).
        let approval = self.hosts().iter().find(|h| h.id == host_id).is_some_and(|h| h.approval != "none");
        status(if approval { format!("Waiting for {host_label} to approve…") } else { format!("Connecting to {host_label}…") });
        let r = c.create_session(&SessionRequest { host_id: host_id.into(), view_only: view_only.then_some(true) }).map_err(|e| {
            self.on_user_error(&e);
            e.user_message()
        })?;
        if let Some(field) = r.missing_security_field() {
            // Rejected (§6.7); a session the cloud did create is ended right away.
            log(&format!("cloud: the session answer has no {field}; refusing it"));
            if !r.session_id.trim().is_empty() {
                self.end_session(&c, &r.session_id);
            }
            return Err(format!("Glide Cloud sent an incomplete session answer (no {field})"));
        }
        if r.host.id != host_id {
            self.end_session(&c, &r.session_id);
            return Err("Glide Cloud sent a session for a different host".into());
        }
        let Some(host_key) = parse_key(&r.host.public_key) else {
            self.end_session(&c, &r.session_id);
            return Err("Glide Cloud sent an invalid host key".into());
        };
        let host_name = if r.host.name.trim().is_empty() { host_label.to_string() } else { r.host.name.clone() };
        status(format!("Connecting to {host_name} through Glide Cloud…"));
        let ws = match c.relay(&r.relay_url, &r.session_id, &r.ticket) {
            Ok(ws) => ws,
            Err(e) => {
                self.audit.client_error(Some(&r.session_id), "relay_connect", &e.to_string());
                self.end_session(&c, &r.session_id);
                let _ = self.audit.flush(&c);
                return Err(format!("Can't open the relay: {e}"));
            }
        };
        let (stream, bridge) = match bridge::open(ws, &|| status(format!("Waiting for {host_name} to join…"))) {
            Ok(x) => x,
            Err(e) => {
                self.audit.client_error(Some(&r.session_id), "relay", &e.to_string());
                self.end_session(&c, &r.session_id);
                let _ = self.audit.flush(&c);
                return Err(format!("{e}"));
            }
        };
        let mut permissions = r.permissions;
        if view_only {
            // Never more than asked for, whatever the answer says (§8: view_only lowers these).
            permissions.control = false;
            permissions.clipboard = super::api::Direction::Off;
            permissions.files = super::api::Direction::Off;
        }
        Ok(ManagedSession { stream, session_id: r.session_id, host_key, host_name, permissions, bridge })
    }

    /// `POST /v1/sessions/{id}/end` (idempotent; `404`, a session already gone, is fine).
    fn end_session(&self, c: &CloudClient, session_id: &str) {
        match c.end_session(session_id, true) {
            Ok(()) => {}
            Err(e) if e.status() == Some(404) => {}
            Err(e) => log(&format!("cloud: end session {session_id}: {e}")),
        }
    }

    /// This side closed the session, however it ended (the user, a failure, the host or the relay
    /// going away): the cloud is told with `POST /v1/sessions/{id}/end` every time (§6.7; it is
    /// idempotent, a `404` is fine). `by_user`: this viewer's user ended it (audited as such).
    pub fn ended(&self, session_id: &str, by_user: bool) {
        if by_user {
            self.audit.local_end(session_id, false);
        }
        if let Some(c) = self.client() {
            self.end_session(&c, session_id);
            let _ = self.audit.flush(&c);
        }
    }

    /// `GET /v1/device` (each hub connection, §6.7): refresh the device name, tags and org name.
    /// A `401 device_revoked` means the device was revoked; a bare `401` is only logged.
    pub fn refresh_device(&self) {
        let (Some(c), Some(mut e)) = (self.client(), self.state.lock().unwrap().enrollment.clone()) else { return };
        match enroll::refresh_device(&self.store, &c, &mut e) {
            Ok(_) => {
                if let Some(cur) = self.state.lock().unwrap().enrollment.as_mut() {
                    (cur.device_name, cur.org_name, cur.tags) = (e.device_name, e.org_name, e.tags);
                }
                self.changed();
            }
            Err(err) if err.is_revocation() => self.revoked("device_revoked"),
            Err(err) => log(&format!("cloud: GET /v1/device: {err}")),
        }
    }

    /// This device's name as the cloud knows it (empty until the first refresh).
    pub fn device_name(&self) -> String {
        self.state.lock().unwrap().enrollment.as_ref().map(|e| e.device_name.clone()).unwrap_or_default()
    }

    fn apply_settings(&self, s: Settings) {
        self.audit.set_file_names(s.audit_file_names);
        enroll::remember_settings(&self.store, &s);
        if let Some(e) = self.state.lock().unwrap().enrollment.as_mut() {
            e.settings = Some(s);
        }
        self.changed();
    }

    /// `revoked` frame or a confirmed `401 device_revoked`: delete the credentials, keep `{cloud_url, revoked, settings}` and
    /// keep applying those settings until the managed CloudURL is removed or changes (§6.7).
    fn revoked(&self, reason: &str) {
        log(&format!("cloud: this device was revoked ({reason}); deleting its credentials"));
        let (settings, org) = {
            let mut st = self.state.lock().unwrap();
            let e = st.enrollment.take();
            let settings = e.as_ref().and_then(|e| e.settings.clone()).or_else(|| st.revoked_settings.clone());
            st.hosts.clear();
            st.revoked = true;
            st.revoked_settings = settings.clone();
            (settings, e.map(|e| e.org_name).unwrap_or_default())
        };
        if let Err(e) = self.store.mark_revoked(&self.managed.cloud_url, settings, &org) {
            log(&format!("cloud: {e}"));
        }
        self.stop.stop();
        self.link.close();
        self.changed();
    }

    pub fn is_revoked(&self) -> bool {
        self.state.lock().unwrap().revoked
    }

    pub fn stop(&self) {
        self.stop.stop();
        self.link.close();
    }

    /// Quitting: end `active` (a managed session still running) at the cloud as ended by this
    /// viewer's user, send the queued audit events, then stop; at most `wait` in all.
    pub fn shutdown(self: &Arc<Self>, active: Option<&str>, wait: Duration) {
        let deadline = Instant::now() + wait;
        if let Some(c) = self.client() {
            if let Some(sid) = active {
                self.audit.local_end(sid, false);
                let (me, c2, sid) = (self.clone(), c.clone(), sid.to_string());
                let (tx, rx) = std::sync::mpsc::channel();
                thread::spawn(move || {
                    me.end_session(&c2, &sid);
                    let _ = tx.send(());
                });
                let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            }
            if !self.audit.flush_bounded(&c, deadline.saturating_duration_since(Instant::now())) {
                log(&format!("cloud: quitting with {} audit events not sent", self.audit.len()));
            }
        }
        self.stop();
    }
}

/// Row id prefix of organization hosts in the Connections window.
pub const ROW_PREFIX: &str = "org:";

/// The organization's hosts as Connections-window rows (group "Organization: NAME"), filtered by
/// name, organization or tags. `supported` = online (Connect is possible).
pub fn host_rows(hosts: &[HostEntry], org: &str, filter: &str, now: SystemTime) -> Vec<crate::connections::Row> {
    let search = crate::connections::Search::new(filter);
    hosts
        .iter()
        .filter(|h| search.matches([h.name.as_str(), "organization", org].into_iter().chain(h.tags.iter().map(String::as_str))))
        .map(|h| {
            let mut status = if h.online { "Online".to_string() } else { "Offline".to_string() };
            if h.approval != "none" {
                status.push_str(" · asks for approval");
            }
            if !h.permissions.control {
                status.push_str(" · view only");
            }
            let last_used = match (h.online, h.last_seen.as_deref()) {
                (true, _) => "Now".to_string(),
                (false, Some(t)) => match super::grants::parse_time(t) {
                    Some(s) => crate::connections::relative_time(&crate::config::rfc3339_utc(SystemTime::UNIX_EPOCH + Duration::from_secs(s.max(0) as u64)), now),
                    None => "—".into(),
                },
                (false, None) => "—".into(),
            };
            crate::connections::Row {
                id: format!("{ROW_PREFIX}{}", h.id),
                name: h.name.clone(),
                address: match h.platform.as_str() {
                    "macos" => "Mac · Glide Cloud".into(),
                    "linux" => "Linux · Glide Cloud".into(),
                    _ => "PC · Glide Cloud".into(),
                },
                group: format!("Organization: {org}"),
                status,
                paired: false,
                last_used,
                active: false,
                favorite: false,
                supported: h.online,
                online: Some(h.online),
                wakes: false,
                system: None,
                twin: None,
            }
        })
        .collect()
}

struct ViewerHub(Arc<ViewerAgent>);

impl HubHandler for ViewerHub {
    fn frame(&self, f: ServerFrame, _link: &HubLink) {
        match f {
            // Keys a frame leaves out keep their current value (§6.4, §6.7).
            ServerFrame::Hello { settings: u, .. } | ServerFrame::Settings { settings: u } => match u.apply(self.0.settings().as_ref()) {
                Ok(s) => self.0.apply_settings(s),
                Err(e) => log(&format!("cloud: settings ignored: {e}")),
            },
            _ => {}
        }
    }
    fn connected(&self) {
        log("cloud: hub connected");
        if std::mem::take(&mut self.0.state.lock().unwrap().refused) {
            self.0.changed();
        }
        // Refresh the device name, tags and org name (§6.7), off the hub thread.
        let me = self.0.clone();
        thread::spawn(move || me.refresh_device());
        if self.0.heartbeat.on_connect() {
            if let Some(c) = self.0.client() {
                let os = self.0.os_version.lock().unwrap().clone();
                let _ = c.heartbeat(&HeartbeatRequest { app_version: app_version().into(), os_version: os, name: None });
            }
        }
    }
    fn disconnected(&self, why: &str) {
        log(&format!("cloud: hub disconnected ({why})"));
    }
    fn credentials_refused(&self) {
        log("cloud: Glide Cloud keeps refusing this device's token (401, not a revocation); still retrying");
        self.0.state.lock().unwrap().refused = true;
        self.0.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::client::fake::FakeHttp;
    use crate::cloud::store::{temp_dir, Plain};
    use crate::cloud::transport::fake::pair;
    use crate::cloud::transport::{WebSocket, WsMsg};
    use std::io::{Read, Write};

    fn agent(http: Arc<FakeHttp>, user: bool) -> (Arc<ViewerAgent>, std::path::PathBuf) {
        agent_sealed(http, user, Arc::new(Plain))
    }

    fn agent_sealed(http: Arc<FakeHttp>, user: bool, seal: Arc<dyn crate::cloud::store::Seal>) -> (Arc<ViewerAgent>, std::path::PathBuf) {
        let dir = temp_dir("viewer");
        let store = Store::new(&dir, "cloud-viewer.dpapi", seal);
        let mut e = Enrollment {
            cloud_url: "https://c.example.com".into(),
            org_id: "org_1".into(),
            device_id: "dev_v".into(),
            device_token: "gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            enrolled_at: "2026-11-25T10:00:00Z".into(),
            org_name: "Acme".into(),
            ..Default::default()
        };
        if user {
            e.user_token = Some("gu_tok".into());
            e.user_token_expires = Some(crate::config::rfc3339_utc(SystemTime::now() + Duration::from_secs(3600)));
            e.user = Some(User { id: "usr_1".into(), email: "ada@example.com".into(), name: "Ada".into(), groups: None });
        }
        store.save(&e).unwrap();
        let m = ManagedConfig { cloud_url: "https://c.example.com".into(), ..Default::default() };
        (ViewerAgent::new(m, store, http), dir)
    }

    #[test]
    fn rows_for_the_connections_window() {
        let hosts = vec![
            HostEntry { id: "dev_a".into(), name: "Studio".into(), platform: "macos".into(), online: true, approval: "required".into(), permissions: Permissions { control: true, ..Default::default() }, ..Default::default() },
            HostEntry { id: "dev_b".into(), name: "Lab PC".into(), platform: "windows".into(), tags: vec!["lab".into()], online: false, last_seen: Some("2026-11-25T09:00:00.000Z".into()), approval: "none".into(), ..Default::default() },
        ];
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(crate::connections::parse_rfc3339("2026-11-25T10:00:00Z").unwrap() as u64);
        let r = host_rows(&hosts, "Acme", "", now);
        assert_eq!(r[0].id, "org:dev_a");
        assert_eq!((r[0].status.as_str(), r[0].supported, r[0].group.as_str()), ("Online · asks for approval", true, "Organization: Acme"));
        assert_eq!((r[1].status.as_str(), r[1].supported, r[1].address.as_str()), ("Offline · view only", false, "PC · Glide Cloud"));
        assert_eq!(r[1].last_used, "1 hour ago");
        assert_eq!(host_rows(&hosts, "Acme", "lab", now).len(), 1);
        assert_eq!(host_rows(&hosts, "Acme", "ACME studio", now), r[..1]);
        assert!(host_rows(&hosts, "Acme", "studio lab", now).is_empty());
        let tagged = HostEntry { name: "Desk".into(), tags: vec!["design".into()], ..Default::default() };
        assert_eq!(host_rows(&[tagged], "Acme", "design  desk", now).len(), 1);
        assert!(host_rows(&hosts, "Acme", "zzz", now).is_empty());
    }

    #[test]
    fn status_and_settings() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), true);
        assert_eq!(a.status_line(), "Acme — signed in as Ada (ada@example.com)");
        // No org settings known yet: fail closed (§6.7).
        assert!(!a.lan_allowed() && !a.local_pairing_allowed());
        a.apply_settings(Settings::default());
        assert!(!a.lan_allowed() && !a.local_pairing_allowed(), "the base: LAN keys off");
        a.apply_settings(Settings { lan_mode: true, allow_local_pairing: true, ..Settings::default() });
        assert!(a.lan_allowed() && a.local_pairing_allowed());
        a.apply_settings(Settings { lan_mode: false, ..Settings::default() });
        assert!(!a.lan_allowed() && !a.local_pairing_allowed());
        ViewerHub(a.clone()).credentials_refused();
        assert_eq!(a.status_line(), "Acme — Glide Cloud refused this PC's credentials; retrying");
        a.state.lock().unwrap().refused = false;
        a.apply_settings(Settings { min_app_version: Some("999".into()), ..Settings::default() });
        assert!(a.status_line().starts_with("Update required"));
        assert!(a.connect("dev_h", "Studio", false, &|_| {}).err().unwrap().starts_with("Update required"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sign_in_out_and_expired_token() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), false);
        assert_eq!(a.status_line(), "Acme — not signed in");
        assert!(a.refresh_hosts().is_err());
        http.on("POST /v1/auth/device/start", 200, r#"{"device_code":"dc","user_code":"WXYZ-1234","verification_uri":"https://c.example.com/auth/device","verification_uri_complete":"https://c.example.com/auth/device?user_code=WXYZ-1234","interval":1,"expires_in":600}"#);
        http.on("POST /v1/auth/device/token", 200, r#"{"user_token":"gu_new","expires_in":3600,"user":{"id":"usr_2","email":"bo@example.com","name":"Bo"}}"#);
        http.on("GET /v1/hosts", 200, r#"{"hosts":[{"id":"dev_b","name":"b","online":false},{"id":"dev_a","name":"A","online":true,"approval":"required"}]}"#);
        let s = a.begin_sign_in().unwrap();
        assert_eq!(s.user_code, "WXYZ-1234");
        let u = a.finish_sign_in(&s, &SignInGate::new()).unwrap();
        assert_eq!(u.email, "bo@example.com");
        assert!(a.status_line().ends_with("signed in as Bo (bo@example.com)"));
        assert_eq!(a.hosts().iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), vec!["dev_a", "dev_b"], "online first");
        // The token survives a restart (same file).
        assert_eq!(a.store.load().unwrap().unwrap().user_token.as_deref(), Some("gu_new"));
        // A 401 on a user call signs out (the device itself is fine).
        http.routes.lock().unwrap().remove("GET /v1/hosts");
        http.on("GET /v1/hosts", 401, "");
        http.on("GET /v1/device", 200, r#"{"device_id":"dev_v"}"#);
        assert!(a.refresh_hosts().is_err());
        assert!(a.signed_in().is_none());
        assert!(a.enrolled());
        // Sign-out when signed in revokes the token at the cloud.
        a.finish_sign_in(&s, &SignInGate::new()).unwrap();
        http.on("POST /v1/auth/signout", 204, "");
        a.sign_out();
        assert!(a.signed_in().is_none());
        assert_eq!(http.count("POST /v1/auth/signout"), 1);
        assert!(a.store.load().unwrap().unwrap().user_token.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    const START: &str = r#"{"device_code":"dc","user_code":"WXYZ-1234","verification_uri":"https://c.example.com/auth/device","interval":1,"expires_in":600}"#;
    const TOKEN: &str = r#"{"user_token":"gu_late","expires_in":3600,"user":{"id":"usr_2","email":"bo@example.com","name":"Bo"}}"#;

    fn wait_for(what: &str, ok: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !ok() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Cancel while the final poll is in flight (the cloud approves it anyway): Cancel wins, the
    /// issued token is revoked with that very token, and nothing is installed or persisted.
    #[test]
    fn cancel_during_the_final_poll_revokes_the_issued_token() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), false);
        http.on("POST /v1/auth/device/start", 200, START);
        http.on("POST /v1/auth/device/token", 200, TOKEN);
        http.on("POST /v1/auth/signout", 204, "");
        let poll = http.hold("POST /v1/auth/device/token");
        let s = a.begin_sign_in().unwrap();
        let gate = Arc::new(SignInGate::new());
        let worker = {
            let (a, gate) = (a.clone(), gate.clone());
            thread::spawn(move || a.finish_sign_in(&s, &gate))
        };
        wait_for("the token poll", || http.count("POST /v1/auth/device/token") == 1);
        assert!(gate.cancel(), "nothing committed yet: Cancel wins");
        poll.release();
        assert_eq!(worker.join().unwrap(), Err(SignInError::Cancelled));
        assert!(a.signed_in().is_none(), "not signed in after Cancel");
        assert!(a.store.load().unwrap().unwrap().user_token.is_none(), "no token persisted");
        assert_eq!(http.count("GET /v1/hosts"), 0, "no host refresh");
        let revoked: Vec<_> = http.requests.lock().unwrap().iter().filter(|r| r.url.ends_with("/v1/auth/signout")).cloned().collect();
        assert_eq!(revoked.len(), 1, "the issued token is revoked");
        assert!(revoked[0].headers.iter().any(|(k, v)| k == "X-Glide-User" && v == "gu_late"), "revoked with the token that was issued");
        assert!(!gate.commit(), "the gate stays cancelled");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Cancel while the credentials are being committed (the store write is in progress): the
    /// commit already won, so Cancel reports false and the sign-in completes, in memory and on
    /// disk, instead of the dialog vanishing over a half-finished sign-in.
    #[test]
    fn cancel_during_the_credential_commit_loses_and_the_sign_in_completes() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        struct HoldSeal {
            armed: AtomicBool,
            entered: Mutex<Option<mpsc::Sender<()>>>,
            go: Mutex<Option<mpsc::Receiver<()>>>,
        }
        impl crate::cloud::store::Seal for HoldSeal {
            fn seal(&self, p: &[u8]) -> Result<Vec<u8>, String> {
                if self.armed.swap(false, Ordering::SeqCst) {
                    if let Some(tx) = self.entered.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = self.go.lock().unwrap().take() {
                        let _ = rx.recv_timeout(Duration::from_secs(10));
                    }
                }
                Plain.seal(p)
            }
            fn open(&self, b: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
                Plain.open(b)
            }
        }
        let (entered_tx, entered_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let seal = Arc::new(HoldSeal { armed: AtomicBool::new(false), entered: Mutex::new(Some(entered_tx)), go: Mutex::new(Some(go_rx)) });
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent_sealed(http.clone(), false, seal.clone());
        http.on("POST /v1/auth/device/start", 200, START);
        http.on("POST /v1/auth/device/token", 200, TOKEN);
        http.on("POST /v1/auth/signout", 204, "");
        let s = a.begin_sign_in().unwrap();
        let gate = Arc::new(SignInGate::new());
        seal.armed.store(true, Ordering::SeqCst);
        let worker = {
            let (a, gate) = (a.clone(), gate.clone());
            thread::spawn(move || a.finish_sign_in(&s, &gate))
        };
        entered_rx.recv_timeout(Duration::from_secs(10)).expect("the credential save started");
        assert!(!gate.cancel(), "Cancel during the commit loses: the sign-in goes through");
        go_tx.send(()).unwrap();
        let u = worker.join().unwrap().expect("signed in");
        assert_eq!(u.email, "bo@example.com");
        assert_eq!(a.signed_in().map(|u| u.id), Some("usr_2".into()));
        assert_eq!(a.store.load().unwrap().unwrap().user_token.as_deref(), Some("gu_late"), "persisted");
        assert_eq!(http.count("POST /v1/auth/signout"), 0, "a committed sign-in is not revoked");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Cancel before the poll answers at all stops polling without asking for a token.
    #[test]
    fn cancel_before_the_poll_asks_nothing() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), false);
        http.on("POST /v1/auth/device/start", 200, START);
        let s = a.begin_sign_in().unwrap();
        let gate = SignInGate::new();
        assert!(gate.cancel());
        assert_eq!(a.finish_sign_in(&s, &gate), Err(SignInError::Cancelled));
        assert_eq!(http.count("POST /v1/auth/device/token"), 0);
        assert!(a.signed_in().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A 401 during sign-in: a bare one is shown and kept; a confirmed revocation revokes.
    #[test]
    fn sign_in_401_checks_for_revocation() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), false);
        http.on("POST /v1/auth/device/start", 401, "");
        http.on("GET /v1/device", 401, "");
        assert!(a.begin_sign_in().is_err());
        assert!(!a.is_revoked() && a.enrolled());
        http.routes.lock().unwrap().remove("GET /v1/device");
        http.on("GET /v1/device", 401, r#"{"error":{"code":"device_revoked","message":"x"}}"#);
        assert_eq!(a.begin_sign_in().unwrap_err(), "This PC was removed from your organization's Glide Cloud.");
        assert!(a.is_revoked() && !a.enrolled());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn revoked_device_keeps_the_last_settings() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), true);
        a.apply_settings(Settings { lan_mode: false, ..Settings::default() });
        assert!(!a.lan_allowed());
        http.on("GET /v1/hosts", 401, "");
        // A bare 401 on the device too: the user is signed out, the device stays enrolled.
        http.on("GET /v1/device", 401, "");
        assert!(a.refresh_hosts().is_err());
        assert!(!a.is_revoked() && a.enrolled() && a.signed_in().is_none());
        http.routes.lock().unwrap().remove("GET /v1/device");
        http.on("GET /v1/device", 401, r#"{"error":{"code":"device_revoked","message":"This device was revoked."}}"#);
        a.refresh_device();
        assert!(a.is_revoked() && !a.enrolled());
        // LAN mode stays off: revocation doesn't give back what the org turned off.
        assert!(!a.lan_allowed() && !a.local_pairing_allowed());
        let r = a.store.load().unwrap().unwrap();
        assert!(r.revoked && r.device_token.is_empty() && r.user_token.is_none(), "credentials deleted");
        assert_eq!(r.settings.as_ref().map(|s| s.lan_mode), Some(false));
        assert_eq!(a.status_line(), "This PC was removed from your organization's Glide Cloud.");

        // After a restart with the same CloudURL: still revoked, still applied, never enrolls.
        let m = ManagedConfig { cloud_url: "https://c.example.com".into(), enrollment_token: Some("enr".into()), ..Default::default() };
        let b = ViewerAgent::new(m.clone(), a.store.clone(), http.clone());
        assert!(b.is_revoked() && !b.enrolled() && !b.lan_allowed());
        b.start(DeviceFacts { kind: enroll::Kind::Viewer, identity: crate::identity::Identity::from_bytes([2; 32]), name: "PC".into(), os_version: "10".into(), app_version: "0.4.0".into() });
        thread::sleep(Duration::from_millis(200));
        assert_eq!(http.count("POST /v1/enroll"), 0);
        assert!(b.is_revoked() && !b.lan_allowed());
        b.stop();
        // Another CloudURL: the record doesn't apply.
        let c = ViewerAgent::new(ManagedConfig { cloud_url: "https://other.example.com".into(), ..m }, a.store.clone(), http);
        assert!(!c.is_revoked());
        assert!(!c.lan_allowed(), "not enrolled there yet: no settings known, LAN stays off");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn connect_through_the_relay() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), true);
        http.on(
            "POST /v1/sessions",
            201,
            &format!(
                r#"{{"session_id":"ses_9","relay_url":"wss://c.example.com/v1/relay/ses_9","ticket":"tk","host":{{"id":"dev_h","name":"Studio","public_key":"{}"}},"permissions":{{"control":true,"clipboard":"to_viewer","files":"off","audio":false}},"approval_required":false,"expires_at":"2026-11-25T10:02:00Z"}}"#,
                "cd".repeat(32)
            ),
        );
        let (relay_client, relay_server) = pair();
        http.sockets.lock().unwrap().push_back(Ok(relay_client.clone()));
        relay_server.send(WsMsg::Text(r#"{"type":"waiting"}"#.into())).unwrap();
        relay_server.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap();
        let lines = Mutex::new(Vec::new());
        let mut s = a.connect("dev_h", "Studio", false, &|l| lines.lock().unwrap().push(l)).unwrap();
        assert_eq!((s.session_id.as_str(), s.host_key, s.target()), ("ses_9", [0xcd; 32], "relay:ses_9".to_string()));
        assert_eq!(s.permissions.clipboard, crate::cloud::Direction::ToViewer);
        let l = lines.lock().unwrap().clone();
        assert_eq!(l[0], "Connecting to Studio…");
        assert!(l.contains(&"Waiting for Studio to join…".to_string()));
        s.stream.write_all(b"GLD2").unwrap();
        relay_server.send(WsMsg::Binary(b"back".to_vec())).unwrap();
        let mut b = [0u8; 4];
        s.stream.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"back");
        let body: serde_json::Value = serde_json::from_slice(http.requests.lock().unwrap()[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({"host_id":"dev_h"}));
        s.bridge.close();
        // Ended by the user: audited and told to the cloud.
        http.on("POST /v1/sessions/ses_9/end", 204, "");
        http.on("POST /v1/audit", 202, "");
        a.ended("ses_9", true);
        assert_eq!(http.count("POST /v1/sessions/ses_9/end"), 1);
        let audit = http.requests.lock().unwrap().iter().find(|r| r.url.ends_with("/v1/audit")).cloned().unwrap();
        let v: serde_json::Value = serde_json::from_slice(audit.body.as_ref().unwrap()).unwrap();
        assert_eq!(v["events"][0]["type"], "session.local_end");
        assert_eq!(v["events"][0]["detail"]["by"], "viewer_user");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hub_connection_refreshes_the_device() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), false);
        http.on("GET /v1/device", 200, r#"{"device_id":"dev_v","kind":"viewer","name":"Ada's laptop","tags":["it"],"org":{"id":"org_1","slug":"acme","name":"Acme Europe"}}"#);
        http.on("POST /v1/device/heartbeat", 204, "");
        let changes = Arc::new(Mutex::new(0));
        let c2 = changes.clone();
        a.set_on_change(Box::new(move || *c2.lock().unwrap() += 1));
        ViewerHub(a.clone()).connected();
        let t = Instant::now();
        while (a.org_name() != "Acme Europe" || *changes.lock().unwrap() == 0) && t.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((a.org_name().as_str(), a.device_name().as_str()), ("Acme Europe", "Ada's laptop"));
        assert_eq!(a.status_line(), "Acme Europe — not signed in");
        assert!(*changes.lock().unwrap() >= 1);
        assert_eq!(a.store.load().unwrap().unwrap().tags, vec!["it"]);
        // A bare 401 (a proxy, a gateway): logged, nothing deleted.
        http.routes.lock().unwrap().clear();
        http.on("GET /v1/device", 401, "");
        a.refresh_device();
        assert!(!a.is_revoked() && a.enrolled());
        // 401 device_revoked: revoked.
        http.routes.lock().unwrap().clear();
        http.on("GET /v1/device", 401, r#"{"error":{"code":"device_revoked","message":"This device was revoked."}}"#);
        a.refresh_device();
        assert!(a.is_revoked() && !a.enrolled());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn view_only_connect_and_every_end_is_reported() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), true);
        // The cloud answers with more than view only: the viewer still keeps to what it asked.
        http.on(
            "POST /v1/sessions",
            201,
            &format!(
                r#"{{"session_id":"ses_v","relay_url":"wss://c.example.com/v1/relay/ses_v","ticket":"tk","host":{{"id":"dev_h","name":"Studio","public_key":"{}"}},"permissions":{{"control":true,"clipboard":"both","files":"both","audio":true}}}}"#,
                "cd".repeat(32)
            ),
        );
        let (relay_client, relay_server) = pair();
        http.sockets.lock().unwrap().push_back(Ok(relay_client));
        relay_server.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap();
        let s = a.connect("dev_h", "Studio", true, &|_| {}).unwrap();
        let body: serde_json::Value = serde_json::from_slice(http.requests.lock().unwrap()[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({"host_id":"dev_h","view_only":true}));
        assert_eq!(s.permissions, Permissions { control: false, clipboard: crate::cloud::Direction::Off, files: crate::cloud::Direction::Off, audio: true, ..Default::default() });
        s.bridge.close();
        // Ended by the host (or a failure): the cloud is still told; 404 is fine; not audited
        // as a local end.
        http.on("POST /v1/sessions/ses_v/end", 404, r#"{"error":{"code":"not_found","message":"x"}}"#);
        http.on("POST /v1/audit", 202, "");
        a.ended("ses_v", false);
        assert_eq!(http.count("POST /v1/sessions/ses_v/end"), 1);
        assert_eq!(http.count("POST /v1/audit"), 0, "nothing to audit");
        // The relay can't be reached: audited as client.error and the session ended.
        http.routes.lock().unwrap().clear();
        http.on("POST /v1/sessions", 201, &format!(r#"{{"session_id":"ses_r","relay_url":"wss://c.example.com/v1/relay/ses_r","ticket":"t","host":{{"id":"dev_h","name":"S","public_key":"{}"}}}}"#, "00".repeat(32)));
        http.on("POST /v1/sessions/ses_r/end", 204, "");
        http.on("POST /v1/audit", 202, "");
        assert!(a.connect("dev_h", "Studio", false, &|_| {}).err().unwrap().starts_with("Can't open the relay"));
        assert_eq!(http.count("POST /v1/sessions/ses_r/end"), 1);
        let audit = http.requests.lock().unwrap().iter().rev().find(|r| r.url.ends_with("/v1/audit")).cloned().unwrap();
        let v: serde_json::Value = serde_json::from_slice(audit.body.as_ref().unwrap()).unwrap();
        assert_eq!((v["events"][0]["type"].as_str(), v["events"][0]["session_id"].as_str()), (Some("client.error"), Some("ses_r")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn mismatched_or_missing_session_host_is_ended_before_relay() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), true);
        for (index, (host_id, expected)) in [
            (Some(serde_json::json!("dev_other")), "Glide Cloud sent a session for a different host"),
            (Some(serde_json::Value::Null), "Glide Cloud sent an incomplete session answer (no host.id)"),
            (None, "Glide Cloud sent an incomplete session answer (no host.id)"),
        ].into_iter().enumerate() {
            let session_id = format!("ses_{index}");
            let mut answer = serde_json::json!({
                "session_id": session_id,
                "relay_url": format!("wss://c.example.com/v1/relay/{session_id}"),
                "ticket": "t",
                "host": {"name": "Studio", "public_key": "cd".repeat(32)}
            });
            if let Some(host_id) = host_id {
                answer["host"]["id"] = host_id;
            }
            http.routes.lock().unwrap().clear();
            http.on("POST /v1/sessions", 201, &answer.to_string());
            let end = format!("POST /v1/sessions/{session_id}/end");
            http.on(&end, 204, "");
            let error = a.connect("dev_h", "Studio", false, &|_| {}).err().unwrap();
            assert_eq!(error, expected);
            assert_eq!(http.count(&end), 1);
            assert!(http.ws_urls.lock().unwrap().is_empty());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn approval_status_and_errors() {
        let http = Arc::new(FakeHttp::default());
        let (a, dir) = agent(http.clone(), true);
        a.state.lock().unwrap().hosts = vec![HostEntry { id: "dev_h".into(), name: "Studio".into(), approval: "required".into(), ..Default::default() }];
        http.on("POST /v1/sessions", 403, r#"{"error":{"code":"denied_by_host","message":"x"}}"#);
        let lines = Mutex::new(Vec::new());
        let e = a.connect("dev_h", "Studio", false, &|l| lines.lock().unwrap().push(l)).err().unwrap();
        assert_eq!(lines.lock().unwrap()[0], "Waiting for Studio to approve…");
        assert_eq!(e, "The person at that computer declined the request");
        // A relay URL that isn't this cloud's is refused before connecting.
        http.routes.lock().unwrap().clear();
        http.on("POST /v1/sessions", 201, &format!(r#"{{"session_id":"ses_1","relay_url":"wss://evil.example.com/v1/relay/ses_1","ticket":"t","host":{{"id":"dev_h","name":"S","public_key":"{}"}}}}"#, "00".repeat(32)));
        assert!(a.connect("dev_h", "Studio", false, &|_| {}).is_err());
        assert!(http.ws_urls.lock().unwrap().is_empty());
        assert_eq!(http.count("POST /v1/sessions/ses_1/end"), 1, "a failure after the cloud created the session ends it");
        // A session answer missing a security field is rejected, and the session ended at once.
        http.routes.lock().unwrap().clear();
        http.on("POST /v1/sessions", 201, r#"{"session_id":"ses_2","relay_url":"wss://c.example.com/v1/relay/ses_2","host":{"id":"h","name":"S","public_key":"00"}}"#);
        http.on("POST /v1/sessions/ses_2/end", 404, r#"{"error":{"code":"not_found","message":"x"}}"#);
        let e = a.connect("dev_h", "Studio", false, &|_| {}).err().unwrap();
        assert!(e.contains("no ticket"), "{e}");
        assert_eq!(http.count("POST /v1/sessions/ses_2/end"), 1);
        assert!(http.ws_urls.lock().unwrap().is_empty());
        // Without even a session id there is nothing to end.
        http.routes.lock().unwrap().clear();
        http.on("POST /v1/sessions", 201, r#"{"relay_url":"x"}"#);
        assert!(a.connect("dev_h", "Studio", false, &|_| {}).err().unwrap().contains("no session_id"));
        let _ = std::fs::remove_dir_all(dir);
    }
}

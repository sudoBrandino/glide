//! The viewer's managed mode (Glide Cloud, docs/ENTERPRISE.md) on the Windows side: the agent,
//! starting a session from the Connections window (the request, "Waiting for NAME to approve…",
//! the relay), handing the bridged stream to the session thread, the organization sign-in dialog
//! (device authorization grant) and sign-out, audit hooks for clipboard and file transfers.
//!
//! The session thread (`app`) asks `take_pending` / `status` / `lan_allowed` at the top of its
//! loop: a managed session runs once (never redialed), with the cloud-named host key pinned in
//! memory for target `relay:<session_id>` and the session's permissions enforced by
//! `net::Connection::restrict`.

use crate::cloud::api::{clean_display, HostEntry, Permissions};
use crate::cloud::audit::AuditQueue;
use crate::cloud::devauth::{SignInError, SignInGate};
use crate::cloud::viewer::{ManagedSession, ViewerAgent};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::prompt::{self, Kind, Mark, Middle, Prompt};

/// How long a failure or "session ended" line stays in the status before the normal loop resumes.
const NOTE_SHOWN: Duration = Duration::from_secs(8);

static AGENT: OnceLock<Arc<ViewerAgent>> = OnceLock::new();
static STATE: Mutex<State> = Mutex::new(State { connecting: None, note: None, pending: None, active: None, ending: 0, ended_by_shutdown: None });
/// Signalled whenever an `ended` report finishes (`State::ending` went down).
static ENDING_DONE: Condvar = Condvar::new();

struct State {
    /// A request is in progress: the status line ("Waiting for Studio to approve…").
    connecting: Option<String>,
    /// A recent failure or end of a managed session, shown for `NOTE_SHOWN`.
    note: Option<(String, Instant)>,
    /// A bridged session waiting for the session thread.
    pending: Option<ManagedSession>,
    /// The running managed session. Stays set until `ended` (or `shutdown`) takes it, so a quit
    /// always finds a session whose end hasn't been reported yet.
    active: Option<Active>,
    /// `ended` reports still running (session.local_end and POST /v1/sessions/{id}/end):
    /// `shutdown` waits for them before the final audit flush.
    ending: usize,
    /// The session `shutdown` took over (it logs session.local_end and ends it at the cloud):
    /// a later `ended` for it reports nothing more.
    ended_by_shutdown: Option<String>,
}

/// The running managed session.
#[derive(Clone, Debug)]
pub struct Active {
    pub session_id: String,
    pub host_name: String,
    pub permissions: Permissions,
}

pub fn init(agent: Option<Arc<ViewerAgent>>) {
    if let Some(a) = agent {
        let _ = AGENT.set(a);
    }
}

pub fn agent() -> Option<&'static Arc<ViewerAgent>> {
    AGENT.get()
}

/// The id of the signed-in user.
pub fn user_id() -> Option<String> {
    agent()?.signed_in().map(|u| u.id).filter(|i| !i.is_empty())
}

pub fn managed() -> bool {
    AGENT.get().is_some()
}

/// LAN dialing and listening are allowed (org `lan_mode`, local `DisableLANMode`).
pub fn lan_allowed() -> bool {
    AGENT.get().is_none_or(|a| a.lan_allowed()) && !LOCAL_LAN_OFF.load(Ordering::Relaxed)
}

/// A new LAN host may be paired (org `allow_local_pairing`, and LAN mode).
pub fn local_pairing_allowed() -> bool {
    lan_allowed() && !LOCAL_PAIRING_OFF.load(Ordering::Relaxed) && AGENT.get().is_none_or(|a| a.local_pairing_allowed())
}

/// `DisableLANMode` without a cloud (policy only), or in a process with no agent of its own
/// (the app), the org's LAN limits from the cached settings (`set_cached_policy`).
static LOCAL_LAN_OFF: AtomicBool = AtomicBool::new(false);
/// Pairing a new computer is off in a process with no agent (`set_cached_policy`).
static LOCAL_PAIRING_OFF: AtomicBool = AtomicBool::new(false);

pub fn set_local_lan_off(off: bool) {
    LOCAL_LAN_OFF.store(off, Ordering::Relaxed);
}

/// The app (no viewer agent here: its session windows enroll and sign in) applies the
/// managed policy and the org settings its sessions cached (`cloud::settings::cached_policy`).
/// True when this changed LAN mode.
pub fn set_cached_policy(lan: bool, pairing: bool) -> bool {
    LOCAL_PAIRING_OFF.store(!pairing, Ordering::Relaxed);
    LOCAL_LAN_OFF.swap(!lan, Ordering::Relaxed) == lan
}

/// The status line while LAN mode is off and nothing managed is happening.
pub fn idle_line() -> String {
    match AGENT.get() {
        Some(a) => format!("{} — LAN connections are turned off. Choose a computer from the list (Computers… in the Glide menu or tray).", a.status_line()),
        None => "LAN connections are turned off by your organization's policy.".into(),
    }
}

/// The org line for menus and the Connections window, if managed.
pub fn status_line() -> Option<String> {
    AGENT.get().map(|a| a.status_line())
}

/// A status line that takes over the session thread (a request in progress or a recent note).
pub fn status() -> Option<String> {
    let mut st = STATE.lock().unwrap();
    if let Some(c) = &st.connecting {
        return Some(c.clone());
    }
    match &st.note {
        Some((n, at)) if at.elapsed() < NOTE_SHOWN => Some(n.clone()),
        Some(_) => {
            st.note = None;
            None
        }
        None => None,
    }
}

/// A request is in progress or a session waits to start.
pub fn busy() -> bool {
    let st = STATE.lock().unwrap();
    st.connecting.is_some() || st.pending.is_some()
}

pub fn take_pending() -> Option<ManagedSession> {
    STATE.lock().unwrap().pending.take()
}

pub fn set_note(text: String) {
    STATE.lock().unwrap().note = Some((text, Instant::now()));
}

pub fn set_active(a: Option<Active>) {
    STATE.lock().unwrap().active = a;
}

pub fn active() -> Option<Active> {
    STATE.lock().unwrap().active.clone()
}

/// The keyboard may be captured for the host: false during a view-only managed session (cheap
/// enough for every key event and the low-level hook).
pub fn keyboard_control() -> bool {
    STATE.lock().unwrap().active.as_ref().is_none_or(|a| a.permissions.effective().control)
}

/// The app is quitting: end a running managed session at the cloud and send queued audit events
/// (at most `wait`). A session whose end the session thread is already reporting (`ended`) is
/// waited for (within `wait`) instead of being dropped when the process exits; one it hasn't
/// reached yet is ended here, and its later `ended` adds nothing (no second local_end).
pub fn shutdown(wait: Duration) {
    let Some(a) = AGENT.get() else { return };
    let deadline = Instant::now() + wait;
    super::files::settle(wait / 2);
    let sid = {
        let mut st = STATE.lock().unwrap();
        let sid = st.active.take().map(|s| s.session_id);
        st.ended_by_shutdown = sid.clone();
        // Reports already under way finish first: their local_end must be queued before the
        // final flush below.
        while st.ending > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                eprintln!("managed: quitting before a session end was reported");
                break;
            }
            st = ENDING_DONE.wait_timeout(st, left).unwrap().0;
        }
        sid
    };
    a.shutdown(sid.as_deref(), deadline.saturating_duration_since(Instant::now()));
}

/// The managed session ended; `by_user` = this viewer's user ended it. Takes the session out of
/// `active` and reports its end in the background (tracked, so `shutdown` waits for it). Nothing
/// is reported for a session `shutdown` already ended.
pub fn ended(session_id: &str, by_user: bool) {
    let Some(a) = AGENT.get() else {
        clear_active(session_id);
        return;
    };
    {
        let mut st = STATE.lock().unwrap();
        if st.active.as_ref().is_some_and(|x| x.session_id == session_id) {
            st.active = None;
        }
        if st.ended_by_shutdown.as_deref() == Some(session_id) {
            return;
        }
        st.ending += 1;
    }
    let (a, sid) = (a.clone(), session_id.to_string());
    std::thread::spawn(move || {
        /// Counts the report as done even if it panics.
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
                st.ending = st.ending.saturating_sub(1);
                ENDING_DONE.notify_all();
            }
        }
        let _done = Done;
        a.ended(&sid, by_user);
    });
}

fn clear_active(session_id: &str) {
    let mut st = STATE.lock().unwrap();
    if st.active.as_ref().is_some_and(|x| x.session_id == session_id) {
        st.active = None;
    }
}

/// Records an audit event for the running managed session (no-op otherwise).
pub fn audit(f: impl FnOnce(&AuditQueue, &str)) {
    if let (Some(a), Some(s)) = (AGENT.get(), active()) {
        f(&a.audit, &s.session_id);
    }
}

/// Connect to an organization host (Connections window: Connect, or Connect (view only)): the
/// request and relay run in the background; the session thread shows the progress and then runs
/// the session.
pub fn start(host: HostEntry, view_only: bool) {
    let Some(agent) = AGENT.get().cloned() else { return };
    {
        let mut st = STATE.lock().unwrap();
        if st.connecting.is_some() {
            return;
        }
        st.note = None;
        st.connecting = Some(format!("Connecting to {}…", host.name));
    }
    // Stop whatever the session thread is doing (a LAN connection, dialing, listening).
    super::app::begin_managed();
    std::thread::spawn(move || {
        let r = agent.connect(&host.id, &host.name, view_only, &|line| {
            eprintln!("managed: {line}");
            STATE.lock().unwrap().connecting = Some(line);
            super::app::wake_session();
        });
        let mut st = STATE.lock().unwrap();
        st.connecting = None;
        match r {
            Ok(s) => st.pending = Some(s),
            Err(e) => {
                eprintln!("managed: {e}");
                st.note = Some((e, Instant::now()));
            }
        }
        drop(st);
        super::app::wake_session();
    });
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn message(owner: HWND, heading: &str, text: &str, mark: Mark) {
    prompt::say(Some(owner), mark, heading, text);
}

/// Opens a URL from the cloud in the default browser: only an `https` URL on the CloudURL's host
/// and port (docs/ENTERPRISE.md §6.7); nothing else is ever launched.
fn open_url(cloud_url: &str, url: &str) {
    if !crate::cloud::managed::browser_url_allowed(cloud_url, url) {
        // Only the origin: a verification URL carries the user code in its path or query.
        eprintln!("managed: not opening {} (not an https URL on {cloud_url})", crate::cloud::api::redact_url_origin(url));
        return;
    }
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(wide(url).as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// "Sign in to your organization…": device authorization grant (§5.2). Opens the browser, shows
/// the code, polls in the background; the dialog closes by itself once signed in.
pub fn sign_in(owner: HWND) {
    let Some(agent) = AGENT.get().cloned() else { return };
    if !agent.enrolled() {
        message(owner, "Your organization isn’t set up here", &agent.status_line(), Mark::Organization);
        return;
    }
    let start = match agent.begin_sign_in() {
        Ok(s) => s,
        Err(e) => return message(owner, "Can’t start signing in", &e.to_string(), Mark::Attention),
    };
    let cloud_url = agent.cloud_url().to_string();
    open_url(&cloud_url, start.browser_uri());
    let close = Arc::new(AtomicBool::new(false));
    // Cancel and success settle once, here (`SignInGate`): never a dismissed dialog over a
    // sign-in that still completes.
    let gate = Arc::new(SignInGate::new());
    let result: Arc<(Mutex<Option<SignInResult>>, Condvar)> = Arc::new((Mutex::new(None), Condvar::new()));
    {
        let (agent, start, close, gate, result) = (agent.clone(), start.clone(), close.clone(), gate.clone(), result.clone());
        std::thread::spawn(move || {
            let r = agent.complete_sign_in(&start, &gate);
            let ok = r.is_ok();
            *result.0.lock().unwrap() = Some(r);
            result.1.notify_all();
            close.store(true, Ordering::SeqCst);
            if ok {
                let _ = agent.refresh_hosts();
            }
        });
    }
    let url = start.browser_uri().to_string();
    let ask = Prompt {
        heading: "Finish signing in in your browser".into(),
        text: "Use your work account. If the page asks, check that it shows this code:".into(),
        mark: Mark::Organization,
        middle: Middle::Code(clean_display(&start.user_code)),
        // Only a page Glide would open itself (https on the CloudURL's host) is named.
        facts: vec![(
            "Page".into(),
            if crate::cloud::managed::browser_url_allowed(&cloud_url, &start.verification_uri) {
                crate::cloud::api::truncate_display(&clean_display(&start.verification_uri), 120)
            } else {
                format!("{}/… (your organization's Glide Cloud)", clean_display(&cloud_url))
            },
        )],
        note: "Glide never sees your password. This window closes by itself once you’re signed in.".into(),
        answers: vec![("Open browser again".into(), Kind::Secondary)],
        no: "Cancel".into(),
        ..Default::default()
    };
    let title = format!("Glide — Sign in to {}", crate::cloud::api::truncate_display(&clean_display(&agent.org_name()), 64));
    if let Err(e) = prompt::request(Some(owner), &title, ask, prompt::Ask { cancel: Some(&close), stays: Some(Box::new(move || open_url(&cloud_url, &url))), ..Default::default() }) {
        eprintln!("managed: {e}");
    }
    // The dialog closed: Cancel, its close box, or the poller's outcome. A Cancel that loses to
    // a commit already under way waits for it (local state only) and reports the sign-in.
    let r = settle(&gate, &result);
    match r {
        Some(Ok(u)) => message(owner, "You’re signed in", &format!("{} at {}.", u.label(), agent.org_name()), Mark::Organization),
        Some(Err(SignInError::Cancelled)) | None => {}
        Some(Err(e)) => message(owner, "Signing in didn’t work", &e.to_string(), Mark::Attention),
    }
}

type SignInResult = Result<crate::cloud::api::User, SignInError>;

/// The outcome once the sign-in dialog has closed: the poller's result if it has one; else
/// cancel (`SignInGate::cancel`), and if the commit won that race, wait for the result it is
/// about to deliver. `None` = cancelled before anything was signed in.
fn settle(gate: &SignInGate, result: &(Mutex<Option<SignInResult>>, Condvar)) -> Option<SignInResult> {
    let mut r = result.0.lock().unwrap();
    if r.is_none() && !gate.cancel() {
        // Committed: only the local install and save are left. Bounded, in case the poller died.
        let end = Instant::now() + Duration::from_secs(30);
        while r.is_none() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                eprintln!("managed: the sign-in committed but never reported its outcome");
                break;
            }
            r = result.1.wait_timeout(r, left).unwrap().0;
        }
    }
    r.take()
}

/// "Sign out": asks first, then revokes the user token (in the background).
pub fn sign_out(owner: HWND) {
    let Some(agent) = AGENT.get().cloned() else { return };
    let who = agent.signed_in().map(|u| u.label()).unwrap_or_default();
    let ok = prompt::confirm(Some(owner), Mark::Organization, &format!("Sign out of {}?", agent.org_name()), &format!("{who} is signed in. Organization computers stay listed only while you’re signed in."), ("Sign out", Kind::Primary), "Cancel");
    if ok {
        std::thread::spawn(move || agent.sign_out());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::api::User;

    fn slot() -> Arc<(Mutex<Option<SignInResult>>, Condvar)> {
        Arc::new((Mutex::new(None), Condvar::new()))
    }

    /// The app (no agent) follows the cached org policy, and a refresh that turns LAN mode back
    /// off takes effect at once (the reverse-connect listener asks `lan_allowed` next).
    #[test]
    fn the_app_follows_the_cached_policy() {
        assert!(AGENT.get().is_none());
        set_cached_policy(true, true);
        assert!(lan_allowed() && local_pairing_allowed());
        assert!(set_cached_policy(false, false), "LAN mode changed");
        assert!(!lan_allowed() && !local_pairing_allowed());
        assert!(!set_cached_policy(false, false), "unchanged");
        assert!(set_cached_policy(true, false));
        assert!(lan_allowed() && !local_pairing_allowed(), "pairing stays off");
        set_cached_policy(true, true);
    }

    /// The dialog closed with no outcome yet and nothing committed: Cancel wins, nothing to show.
    #[test]
    fn settle_cancel_before_commit() {
        let gate = SignInGate::new();
        assert!(settle(&gate, &slot()).is_none());
        assert!(gate.is_cancelled() && !gate.commit(), "a token arriving now is revoked");
    }

    /// The poller already finished (signed in, or failed): its outcome is shown as is.
    #[test]
    fn settle_reports_a_finished_outcome() {
        let gate = SignInGate::new();
        assert!(gate.commit());
        let r = slot();
        *r.0.lock().unwrap() = Some(Ok(User { id: "usr_1".into(), ..Default::default() }));
        assert!(matches!(settle(&gate, &r), Some(Ok(u)) if u.id == "usr_1"));
        let r = slot();
        *r.0.lock().unwrap() = Some(Err(SignInError::Denied));
        assert_eq!(settle(&SignInGate::new(), &r).unwrap().unwrap_err(), SignInError::Denied);
    }

    /// Cancel during the credential commit: it loses, and the dialog waits for and reports the
    /// sign-in instead of closing over it.
    #[test]
    fn settle_waits_for_a_commit_that_won() {
        let gate = Arc::new(SignInGate::new());
        assert!(gate.commit(), "the poller committed");
        let r = slot();
        let deliver = {
            let r = r.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                *r.0.lock().unwrap() = Some(Ok(User { id: "usr_2".into(), ..Default::default() }));
                r.1.notify_all();
            })
        };
        assert!(matches!(settle(&gate, &r), Some(Ok(u)) if u.id == "usr_2"));
        assert!(!gate.is_cancelled());
        deliver.join().unwrap();
    }
}

//! The Glide app: `Glide.exe` started without a role (docs/design/ONE_APP.md §1). One per Windows
//! user and session (a named mutex); a second launch hands its command line to the running app
//! over the pipe and exits, and the app brings its window forward.
//!
//! - **Main window**: the computers (saved and found on Tailscale) in the Connections window
//!   (`win::connections::app_window`). Connect starts a viewer session process,
//!   `Glide.exe --session <id>`, one per computer; Connect on an open one brings it forward.
//! - **This computer** (`win::this_computer`): "Allow this computer to be controlled" starts the
//!   host agent (`Glide.exe --host-agent`) and keeps it running (restart back-off 1 s → 60 s,
//!   `crate::supervisor`) while on; pairing, paired devices, Windows Firewall.
//! - **Tray icon**: open Glide, the saved computers, the switch, pair a device, quit.
//! - **Pipe server** (`win::pipe`, messages in `crate::ipc`): the agent's status and its pairing /
//!   managed-session prompts (shown here: the agent has no UI), the sessions (to bring one
//!   forward), and second launches.
//! - **Reverse connect** (`win::reverse`): while a paired saved computer uses it, the app listens on
//!   the viewer's port (7420) for its Mac. When it dials in, a notification asks ("<computer> wants
//!   to connect"); a click opens the computer's session window. Only a computer set to "Open
//!   automatically when this computer calls" opens without asking.
//! - **Migration** from 0.7 (`crate::app_migrate`, every start, idempotent): the switch's first
//!   value, the old sign-in entries and Start menu shortcuts, the HKCU Run "Glide" entry.
//! - **The Microsoft Store package** (`win::packaged`, `crate::packaged`): no migration, Start
//!   menu shortcut or Run entry (Windows owns those there); sign-in start is the package's startup
//!   task, and a start from it is a sign-in start (`--background`).
//!
//! The app keeps running in the notification area while the switch is on (or "Open Glide when I
//! sign in" is), or a session runs; otherwise it exits when its last window closes. Logs go to
//! `%LOCALAPPDATA%\Glide\app.log`.

use crate::ui::settings::Place;
use crate::app_args::{self, Activation, AppLaunch};
use crate::app_migrate::{self as migrate, Found};
use crate::menu_model::Item;
use crate::ipc::{self, AgentStatus, Msg, Role};
use crate::packaged::{StartupAction, StartupState};
use crate::seckey::confirm::display_safe;
use crate::supervisor::{self, Backoff, Exit, Permanent, Want};
use crate::viewer_log;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::*;

pub(crate) mod msi;
pub(crate) mod switch;

use super::pipe::{self, Conn};
use super::prompt::{self, Kind, Mark, Middle, Prompt};
use super::setup::{appdata_path, read_shortcut, registry_dword, registry_string, remove_shortcut, write_shortcut, RUN_KEY};
use super::tray::Tray;

const WM_TRAY: u32 = WM_APP + 1;
/// Boxed [`Activation`] (`uimsg`): a launch to act on.
const WM_ACTIVATION: u32 = WM_APP + 2;
/// Something changed (agent status, sessions): update the tray, maybe exit.
const WM_REFRESH: u32 = WM_APP + 3;
/// Boxed (title, text) (`uimsg`): a warning notification from the tray icon. A click on it opens
/// This computer.
const WM_WARN: u32 = WM_APP + 4;
/// Boxed (id, name) (`uimsg`): a paired computer's Mac called (reverse connect): ask with a
/// notification, which opens the computer when clicked.
const WM_CALL: u32 = WM_APP + 5;
/// A notification from the agent: title and text.
const WM_NOTICE: u32 = WM_APP + 6;

/// Boxed (title, text) (`uimsg`): a notification about an update. A click on it opens Glide.
const WM_UPDATE_NOTICE: u32 = WM_APP + 7;
/// An update is ready: end this process, so that the helper can replace its files.
const WM_UPDATE_LEAVE: u32 = WM_APP + 8;
/// A worker completed an authenticated handover. The UI thread owns the tray icon.
const WM_SWITCH_EXIT: u32 = WM_APP + 10;

const RELOAD_TIMER: usize = 1;

const ID_OPEN: usize = 1;
const ID_ALLOW: usize = 2;
const ID_PAIR: usize = 3;
const ID_THIS: usize = 4;
const ID_END_CLOUD: usize = 5;
const ID_QUIT: usize = 6;
const ID_ORG: usize = 7;
/// Disconnect somebody who has the files here open: a place in `AgentStatus::files_open`.
const ID_END_FILES: usize = 20;
const ID_UPDATE: usize = 8;
const ID_CONNECT_BASE: usize = 100;
/// Saved computers in the tray menu.
const MENU_COMPUTERS: usize = 10;

/// A session process that was started but hasn't said hello yet isn't started again for this long.
const LAUNCH_GRACE: Duration = Duration::from_secs(15);
/// `quit` is sent again this often while the agent hasn't stopped, and it is killed after
/// [`KILL_AFTER`].
const QUIT_AGAIN: Duration = Duration::from_secs(5);
const KILL_AFTER: Duration = Duration::from_secs(10);

struct Session {
    pid: u32,
    id: String,
    conn: Arc<Conn>,
    /// None until it says so (an older version never does).
    doing: Option<ipc::SessionState>,
    /// Cancelled: on its way out.
    closing: bool,
}

/// The agent process the app started.
struct Agent {
    child: Child,
    startup: supervisor::Startup,
    /// When `quit` was last sent (None: not asked to stop).
    asked: Option<Instant>,
    first_asked: Option<Instant>,
}

#[derive(Default)]
struct State {
    /// "Allow this computer to be controlled" (after policy).
    allow: bool,
    /// Set by the AllowControl policy.
    forced: bool,
    open_at_signin: bool,
    /// The MSI's machine-wide sign-in entry exists (HKLM Run "Glide").
    machine_run: bool,
    /// The package's startup task (None: not packaged; the HKCU Run entry then).
    startup_state: Option<StartupState>,
    /// The connected agent (ours, or one from before the app restarted).
    agent_conn: Option<Arc<Conn>>,
    status: Option<(AgentStatus, Instant)>,
    agent: Option<Agent>,
    backoff: Backoff,
    /// Don't start an agent before this (back-off).
    next_start: Option<Instant>,
    /// Why the agent isn't running (shown in This computer).
    agent_note: Option<String>,
    /// The last agent exited for a reason starting it again won't fix: no restart until the
    /// switch is turned off and on (or the policy changes).
    blocked: Option<Permanent>,
    /// What Windows Firewall keeps out (`crate::firewall::app_alert`), from the app's own check
    /// or This computer's; None when nothing (or not checked).
    firewall: Option<String>,
    sessions: Vec<Session>,
    /// For exit diagnostics only. A child may fail before it reaches the pipe.
    viewers: Vec<Child>,
    launching: HashMap<String, Instant>,
    /// Cancelled before their window was there: it closes as soon as it is.
    cancelled: HashMap<String, Instant>,
    /// Open prompts' cancel flags, by seq.
    prompts: HashMap<u64, Arc<AtomicBool>>,
    /// Open the pairing window once the agent is ready (`--pair`, Pair a computer…).
    pending_pair: bool,
    /// Windows open on the UI thread (main, This computer).
    windows: u32,
    quitting: bool,
    /// Whether the supervisor thread is currently running.
    supervising: bool,
    /// A verified takeover. The value says whether to resume the guide when Settings opens.
    after_switch: Option<bool>,
    /// Guided switch: watching for the MSI install to finish.
    #[cfg(feature = "secure-screens")]
    watching: bool,
    /// Only this child can complete the guided handover.
    #[cfg(feature = "secure-screens")]
    guided_pid: Option<u32>,
    switch_complete: bool,
    replacement: Option<(String, Child)>,
    msi_retry: migrate::MsiRetry,
    policy_wait: Option<Instant>,
    /// The installed host can reconnect after the window restarted.
    older_host: Option<migrate::OlderMsiHost>,
}

struct App {
    product: Option<String>,
    exe: PathBuf,
    /// Glide Cloud: the organization's computers are in a `--session org` window.
    org: bool,
    state: Mutex<State>,
    hwnd: AtomicIsize,
}

static APP: OnceLock<App> = OnceLock::new();

fn app() -> &'static App {
    APP.get().expect("Glide app")
}

fn state() -> MutexGuard<'static, State> {
    app().state.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn take_after_switch() -> Option<bool> {
    APP.get().and_then(|_| state().after_switch.take())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn post(msg: u32) {
    let h = app().hwnd.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

fn host_json() -> Option<PathBuf> {
    crate::host::trust::config_dir().map(|d| d.join(crate::host::trust::CONFIG_FILE))
}

fn config_store() -> crate::config::Store {
    crate::config::Store::open(crate::config::config_dir()).0
}

// ---------------------------------------------------------------------------------------------
// Entry

/// `Glide.exe` [--background] [--this-computer] [--pair].
pub fn main(mut l: AppLaunch) -> ExitCode {
    viewer_log::start_as("app.log", &crate::version::banner());
    super::set_dpi_awareness();
    // The package's startup task starts Glide without `--background`: it is a sign-in start.
    let launched_by_task = super::packaged::launched_by_startup_task();
    if launched_by_task {
        l.background = true;
    }
    let sid = match pipe::current_user_sid() {
        Ok(s) => s,
        Err(e) => {
            crate::viewer_log!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some(mutex) = ipc::mutex_name(&sid) else {
        crate::viewer_log!("error: unexpected user SID {sid}");
        return ExitCode::FAILURE;
    };
    let name = wide(&mutex);
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Glide.exe"));
    // Held (never closed) for the life of the process.
    let restarting = msi::restarting();
    let handed_over = if switch::first(&name) {
        None
    } else if restarting {
        if !msi::request(&name) {
            return ExitCode::FAILURE;
        }
        None
    } else {
        match hand_over(l, &exe, &name) {
            HandOver::Done(code) => return code,
            HandOver::Acquired(old) => old,
        }
    };
    if !super::update::at_start() {
        crate::viewer_log!("an update is being finished; it starts Glide again");
        return ExitCode::SUCCESS;
    }
    if super::packaged::is_packaged() {
        crate::viewer_log!("Glide app {} ({}, packaged{})", crate::version::display(), exe.display(), if launched_by_task { ", started by its startup task" } else { "" });
    } else {
        crate::viewer_log!("Glide app {} ({})", crate::version::display(), exe.display());
    }
    let org = apply_policy();
    let _ = APP.set(App { product: msi::product(&exe), exe: exe.clone(), org, state: Mutex::new(State::default()), hwnd: AtomicIsize::new(0) });

    // Only relaunch the previous copy on rollback if it was actually running and handed over
    // (never blindly launch a dormant path discovered from Run/Start Menu).
    let takeover = if restarting { None } else { handed_over.map(|old| (old, true)).or_else(|| switch::discover(&exe).map(|old| (old, false))) };
    let (plan, switched) = if let Some((old, handed_over)) = takeover {
        crate::viewer_log!("switch: taking over from {}", old.display());
        let found = match switch::settings(&old) {
            Ok(f) => f,
            Err(e) => return switch::failed(&old, handed_over, &e),
        };
        let mut plan = migrate::plan(&found);
        {
            let mut st = state();
            // `--host-agent` (`host_main.rs`) does not read `allowControl` from `host.json` (it
            // only checks the `AllowControl` policy); the app's `State::allow` decides whether to
            // start it. Setting `st.allow` from the in-memory plan lets first-run takeover with a
            // derived `allow_control == true` start and verify the agent cleanly without writing
            // `host.json`, `config.json`, Run, or Start Menu before verification passes.
            st.allow = plan.allow_control;
            st.forced = plan.forced;
            st.open_at_signin = plan.open_at_signin;
            st.machine_run = machine_run();
        }
        if let Err(e) = pipe::serve(on_client) {
            return switch::failed(&old, handed_over, &format!("Its windows can’t reach each other. {e}"));
        }
        ensure_supervisor();
        if let Err(e) = switch::verify_agent() {
            return switch::failed(&old, handed_over, &e);
        }
        // Verification passed: persist derived first-run choices before `switch::finish` deletes
        // the old shortcuts/Run entries those values were derived from (still leaving Run/Start
        // Menu untouched if saving fails).
        if let (Some(on), Some(p)) = (plan.save_allow_control, host_json()) {
            crate::viewer_log!("switch: saving Allow this computer to be controlled = {on}");
            if let Err(e) = crate::host::trust::set_allow_control(&p, on) {
                return switch::failed(&old, handed_over, &format!("Glide couldn’t save host.json. {e}"));
            }
            plan.save_allow_control = None;
        }
        if let Some(on) = plan.save_open_at_signin {
            if let Err(e) = config_store().try_update(|c| c.open_at_signin = Some(on)) {
                return switch::failed(&old, handed_over, &format!("Glide couldn’t save config.json. {e}"));
            }
            plan.save_open_at_signin = None;
        }
        if let Err(e) = switch::finish(&old, &exe, &plan) {
            return switch::failed(&old, handed_over, &e);
        }
        let plan = apply_migration_plan(&exe, launched_by_task, &found, plan);
        (plan, true)
    } else {
        let plan = migrate_now(&exe, launched_by_task);
        {
            let mut st = state();
            st.allow = plan.allow_control;
            st.forced = plan.forced;
            st.open_at_signin = plan.open_at_signin;
            st.machine_run = machine_run();
        }
        let act = app_args::activation(l, !restarting, plan.open_at_signin);
        if l.background && !act.show_main && !act.this_computer && !migrate::keep_running(plan.allow_control || plan.open_at_signin, false, 0) {
            crate::viewer_log!("started at sign-in with nothing to do: exiting");
            super::packaged::wait_startup_task(Duration::from_secs(3));
            return ExitCode::SUCCESS;
        }
        if let Err(e) = pipe::serve(on_client) {
            // Another app owns the pipe (it started between our mutex check and now?): hand over.
            crate::viewer_log!("pipe: {e}");
            prompt::say(None, Mark::Attention, "Glide couldn’t start", &format!("Its windows can’t reach each other. {e}"));
            return ExitCode::FAILURE;
        }
        ensure_supervisor();
        (plan, false)
    };
    // A tray restart is not a sign-in, even if sign-in normally opens a window.
    let mut act = app_args::activation(l, !restarting, plan.open_at_signin);
    if switched {
        if l.background && !act.show_main && !act.this_computer && !migrate::keep_running(plan.allow_control || plan.open_at_signin, false, 0) {
            crate::viewer_log!("switch finished at sign-in with nothing to keep running: exiting");
            stop_agent(Duration::from_secs(5));
            return ExitCode::SUCCESS;
        }
        if !l.background {
            state().after_switch = Some(l.from_switch);
            act.this_computer = true;
            act.show_main = false;
        }
    }
    super::update::start();
    run_ui(act, l.background)
}

enum HandOver {
    Done(ExitCode),
    Acquired(Option<PathBuf>),
}

/// A second launch: hand the command line to the running app, or take over from a per-user copy.
fn hand_over(l: AppLaunch, exe: &Path, name: &[u16]) -> HandOver {
    for _ in 0..10 {
        match pipe::connect(2000) {
            Ok(c) => {
                // If the running copy is the other build (Microsoft Store vs MSI/zip), say so
                // instead of silently bringing the wrong copy's window forward.
                let self_pkg = super::packaged::is_packaged();
                if super::packaged::process_is_packaged(c.peer_pid).is_some_and(|peer_pkg| peer_pkg != self_pkg) {
                    let (heading, text) = crate::packaged::wrong_build_running_warning(self_pkg);
                    crate::viewer_log!("side-by-side install: running Glide (pid {}) is the other build: {text}", c.peer_pid);
                    if !l.background {
                        prompt::say(None, Mark::Attention, heading, text);
                    }
                    return HandOver::Done(ExitCode::SUCCESS);
                }
                let hello = Msg::Hello { v: ipc::VERSION, role: Role::Launch, pid: std::process::id(), id: None, version: env!("CARGO_PKG_VERSION").into() };
                if let Some(outcome) = switch::request(&c, &hello, exe, name) {
                    return match outcome {
                        Ok(old) => HandOver::Acquired(Some(old)),
                        Err(text) => {
                            crate::viewer_log!("switch handover: {text}");
                            if !l.background {
                                prompt::say(None, Mark::Attention, "Finish switching to Glide for all users", text);
                            }
                            HandOver::Done(ExitCode::FAILURE)
                        }
                    };
                }
                // It may take the foreground: this launch came from the user.
                unsafe {
                    let _ = AllowSetForegroundWindow(c.peer_pid);
                }
                let act = Msg::Activate { background: l.background, this_computer: l.this_computer, pair: l.pair, settings: false, token: None };
                if c.send(&hello).and_then(|_| c.send(&act)).is_ok() {
                    // Let it read before the handle closes.
                    std::thread::sleep(Duration::from_millis(200));
                    return HandOver::Done(ExitCode::SUCCESS);
                }
            }
            // Starting up (no pipe yet), busy, or just exited: check whether the mutex is free now.
            Err(e) => {
                if switch::acquire(name) {
                    return HandOver::Acquired(None);
                }
                crate::viewer_log!("second launch: {e}");
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !l.background {
        prompt::say(None, Mark::Attention, "Glide is already running, but it doesn’t answer", "Quit it from the notification area, or end Glide.exe in Task Manager, and start it again.");
    }
    HandOver::Done(ExitCode::FAILURE)
}

/// `Glide.exe --sessions`: asks the running app for live host and viewer sessions over its pipe,
/// printing `sessions host=<none|direct|cloud> viewers=<N>` and exiting 0. Exits 1 when no app
/// answers (not running, or an older Glide without `QuerySessions`).
pub fn query_sessions() -> ExitCode {
    match live_sessions() {
        Some((host, viewers)) => {
            println!("{}", ipc::sessions_reply(host, viewers));
            ExitCode::SUCCESS
        }
        None => ExitCode::FAILURE,
    }
}

/// What the running app answers to `QuerySessions`: the host session, and how many viewer windows.
pub fn live_sessions() -> Option<(ipc::HostSession, u32)> {
    let c = pipe::connect(2000).ok()?;
    let hello = Msg::Hello { v: ipc::VERSION, role: Role::Launch, pid: std::process::id(), id: None, version: env!("CARGO_PKG_VERSION").into() };
    c.send(&hello).and_then(|_| c.send(&Msg::QuerySessions {})).ok()?;
    match c.read_one(2000) {
        Ok(Msg::Sessions { host, viewers, .. }) => Some((host, viewers)),
        _ => None,
    }
}

/// Managed mode for the app: LAN connections and pairing within the policy and the
/// organization's cached settings (`refresh_policy`), and whether the organization's computers
/// can be listed (a `--session org` window enrolls and signs in).
fn apply_policy() -> bool {
    let Some(m) = refresh_policy() else { return false };
    let no_cloud_service = m.has_cloud() && (crate::config::config_dir().is_none() || crate::cloud::platform_http().is_none());
    m.has_cloud() && m.cloud_url_error.is_none() && !no_cloud_service
}

/// The app runs no viewer agent, yet its reverse-connect listener and firewall check must obey
/// the organization: `DisableLANMode`, an invalid CloudURL, and for a CloudURL the settings
/// its session windows cached (`cloud::settings::cached_policy`: only a usable enrollment or a
/// revocation record counts; none known means LAN off). Read at start and again by the
/// listener before each decision (`reverse::Side::policy`), so new settings a session saved
/// from the hub, or a revocation, apply within seconds. Returns the managed configuration.
fn refresh_policy() -> Option<crate::cloud::managed::ManagedConfig> {
    use crate::cloud::{enroll, managed, settings, store};
    let m = managed::load();
    let st = crate::config::config_dir().map(|d| store::Store::new(&d, enroll::Kind::Viewer.file(), store::platform_seal()));
    let (lan, pairing) = settings::cached_policy(m.as_ref(), st.as_ref());
    if super::managed::set_cached_policy(lan, pairing) {
        crate::viewer_log!("managed: LAN connections {} (policy or organization settings)", if lan { "allowed" } else { "turned off" });
    }
    m
}

// ---------------------------------------------------------------------------------------------
// Migration and the sign-in entry

fn run_get(root: HKEY, name: &str) -> Option<String> {
    let n = wide(name);
    registry_string(root, RUN_KEY, PCWSTR(n.as_ptr()))
}

/// The package has no Run entries of its own (its startup task starts it).
const NO_RUN_IN_PACKAGE: &str = "Run registry entries are not used in the Microsoft Store package.";

fn run_delete(name: &str) -> Result<(), String> {
    if super::packaged::is_packaged() {
        return Err(NO_RUN_IN_PACKAGE.into());
    }
    let n = wide(name);
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, PCWSTR(n.as_ptr())) } {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
        e => Err(format!("can't remove the sign-in entry “{name}” ({})", windows::core::Error::from(e.to_hresult()))),
    }
}

// Serialize the last Run write with uninstall in each process. A policy
// reload or Settings window may already have decided to enable sign-in.
static REMOVING: Mutex<bool> = Mutex::new(false);

fn run_set(name: &str, value: &str) -> Result<(), String> {
    if super::packaged::is_packaged() {
        return Err(NO_RUN_IN_PACKAGE.into());
    }
    let removing = REMOVING.lock().unwrap_or_else(|e| e.into_inner());
    if *removing {
        return Ok(());
    }
    let (n, v) = (wide(name), wide(value));
    let bytes = (v.len() * 2) as u32;
    match unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, PCWSTR(n.as_ptr()), REG_SZ.0, Some(v.as_ptr().cast()), bytes) } {
        ERROR_SUCCESS => Ok(()),
        e => Err(format!("can't add the sign-in entry ({})", windows::core::Error::from(e.to_hresult()))),
    }
}

/// The MSI's machine-wide entry, which starts another install (never the package).
fn machine_run() -> bool {
    !super::packaged::is_packaged() && run_get(HKEY_LOCAL_MACHINE, migrate::RUN_VALUE).is_some()
}

fn startup_dir() -> Option<PathBuf> {
    appdata_path(r"Microsoft\Windows\Start Menu\Programs\Startup")
}

fn programs_dir() -> Option<PathBuf> {
    appdata_path(r"Microsoft\Windows\Start Menu\Programs")
}

/// A shortcut that starts one of this install's exes.
fn link_is_ours(lnk: &Path, exe: &Path) -> bool {
    lnk.is_file() && read_shortcut(lnk.to_path_buf()).is_some_and(|(target, _)| migrate::is_ours(&target, exe))
}

/// Installed by the MSI (its folder is this exe's): the MSI owns the shortcuts then.
pub(crate) fn msi_installed(exe: &Path) -> bool {
    switch::installed().is_some_and(|installed| crate::setup::same_path(&installed, exe))
}

/// Per-package marker under `%LOCALAPPDATA%\Glide` (redirected to the package's `LocalCache`):
/// present after the Store install has saved its initial choices.
fn store_init_marker() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()).map(|d| PathBuf::from(d).join("Glide").join(crate::packaged::STORE_INIT_MARKER))
}

fn store_initialized() -> bool {
    store_init_marker().is_some_and(|p| p.is_file())
}

fn mark_store_initialized() -> Result<(), String> {
    let Some(p) = store_init_marker() else { return Ok(()) };
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("can't create {}: {e}", d.display()))?;
    }
    std::fs::write(&p, b"1\n").map_err(|e| format!("can't write {}: {e}", p.display()))
}

fn find(exe: &Path) -> Found {
    let host = host_json().and_then(|p| crate::host::trust::HostConfig::load(&p).ok()).unwrap_or_default();
    let cfg = config_store().config;
    find_with(exe, host, cfg)
}

fn find_with(exe: &Path, host: crate::host::trust::HostConfig, cfg: crate::config::Config) -> Found {
    use crate::cloud::managed::registry::RegSource;
    let startup = startup_dir();
    let viewer_link = startup.as_ref().map(|d| d.join(crate::setup::SHORTCUT_NAME)).is_some_and(|l| link_is_ours(&l, exe));
    let found = Found {
        allow_control: host.allow_control,
        policy: migrate::allow_control_policy(&[&RegSource::machine(), &RegSource::user()]),
        host_startup_link: startup.as_ref().map(|d| d.join(migrate::OLD_HOST_STARTUP_LINK)).is_some_and(|l| link_is_ours(&l, exe)),
        host_run_user: run_get(HKEY_CURRENT_USER, migrate::OLD_HOST_RUN_VALUE).is_some_and(|v| migrate::run_value_is_ours(&v, exe)),
        host_run_machine: run_get(HKEY_LOCAL_MACHINE, migrate::OLD_HOST_RUN_VALUE).is_some(),
        // The MSI writes HostAutostart = 1 (REG_DWORD) with HOSTAUTOSTART=1.
        msi_host_autostart: registry_dword(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Glide\Installer"), w!("HostAutostart")) == Some(1),
        paired_viewers: host.paired_viewers.len(),
        open_at_signin: cfg.open_at_signin,
        msi_autostart: registry_dword(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Glide\Installer"), w!("Autostart")) == Some(1),
        viewer_run_user: viewer_link || run_get(HKEY_CURRENT_USER, migrate::OLD_VIEWER_RUN_VALUE).is_some_and(|v| migrate::run_value_is_ours(&v, exe)),
        machine_run: machine_run(),
    };
    // The package keeps its own settings only: another install's entries (and leftover AppData on
    // a fresh Store install) are not its own.
    if super::packaged::is_packaged() {
        crate::packaged::sanitize_found(found, store_initialized())
    } else {
        found
    }
}

/// Every start: decide (first run) and tidy up 0.7's entries. Failures are logged; nothing here
/// stops Glide from starting. `launched_by_task`: the package's startup task started Glide.
fn migrate_now(exe: &Path, launched_by_task: bool) -> migrate::Plan {
    let found = find(exe);
    let plan = migrate::plan(&found);
    apply_migration_plan(exe, launched_by_task, &found, plan)
}

fn log_migration_error(what: &str, r: Result<(), String>) {
    if let Err(e) = r {
        crate::viewer_log!("migration: {what}: {e}");
    }
}

fn apply_migration_plan(exe: &Path, launched_by_task: bool, found: &Found, mut plan: migrate::Plan) -> migrate::Plan {
    if *found != Found::default() {
        crate::viewer_log!("migration: found {found:?}");
    }
    let mut saved_ok = true;
    if let Some(on) = plan.save_allow_control {
        crate::viewer_log!("migration: Allow this computer to be controlled = {on}");
        let r = host_json().ok_or_else(|| "The host settings folder is missing.".to_string())
            .and_then(|p| crate::host::trust::set_allow_control(&p, on));
        saved_ok &= r.is_ok();
        log_migration_error("host.json", r);
    }
    if let Some(on) = plan.save_open_at_signin {
        let r = config_store().try_update(|c| c.open_at_signin = Some(on)).map_err(|e| e.to_string());
        saved_ok &= r.is_ok();
        log_migration_error("config.json", r);
    }
    // A failed read can look like both switches were off. Don't disable a startup
    // task or remove sign-in entries until we know the choices are on disk.
    if !saved_ok {
        crate::viewer_log!("migration: leaving sign-in settings unchanged until the next start");
    } else if super::packaged::is_packaged() {
        if !store_initialized() {
            log_migration_error("store marker", mark_store_initialized());
        }
        startup_task_now(&mut plan, launched_by_task);
    } else {
        match sync_signin_with(exe, plan.signin_entry) {
            Ok(()) => remove_legacy_signin(exe, &plan),
            Err(e) => crate::viewer_log!("migration: sign-in entry: {e}"),
        }
    }
    start_menu(exe);
    plan
}

fn remove_legacy_signin(exe: &Path, plan: &migrate::Plan) {
    if plan.remove_host_startup_link {
        if let Some(link) = startup_dir().map(|d| d.join(migrate::OLD_HOST_STARTUP_LINK)).filter(|l| link_is_ours(l, exe)) {
            log_migration_error("Startup shortcut", remove_shortcut(&link));
        }
    }
    if plan.remove_host_run_user && run_get(HKEY_CURRENT_USER, migrate::OLD_HOST_RUN_VALUE).is_some_and(|v| migrate::run_value_is_ours(&v, exe)) {
        log_migration_error("Run value", run_delete(migrate::OLD_HOST_RUN_VALUE));
    }
    if plan.remove_viewer_run_user {
        if run_get(HKEY_CURRENT_USER, migrate::OLD_VIEWER_RUN_VALUE).is_some_and(|v| migrate::run_value_is_ours(&v, exe)) {
            log_migration_error("Run value", run_delete(migrate::OLD_VIEWER_RUN_VALUE));
        }
        if let Some(l) = startup_dir().map(|d| d.join(crate::setup::SHORTCUT_NAME)).filter(|l| link_is_ours(l, exe)) {
            log_migration_error("Startup shortcut", remove_shortcut(&l));
        }
    }
}

/// The package's sign-in start at app start: the startup task follows the plan, unless the user
/// turned the task on in Task Manager and signed in, which turns "Open Glide when I sign in" on.
fn startup_task_now(plan: &mut migrate::Plan, launched_by_task: bool) {
    let task_state = super::packaged::startup_task_state();
    crate::viewer_log!("startup task state: {task_state:?}");
    state().startup_state = Some(task_state);
    let mut off_by_user = config_store().config.open_at_signin_off_by_user;
    if crate::packaged::off_by_user_settled(off_by_user, task_state) {
        crate::viewer_log!("startup task is off, as the user chose: a later Enabled is theirs");
        match config_store().try_update(|c| c.open_at_signin_off_by_user = false) {
            Ok(_) => off_by_user = false,
            Err(e) => crate::viewer_log!("migration: config.json: {e}"),
        }
    }
    match crate::packaged::startup_action(plan.signin_entry, task_state, launched_by_task, off_by_user) {
        StartupAction::AdoptOpenAtSignin => {
            crate::viewer_log!("started by the startup task, turned on in Windows: Open Glide when I sign in = on");
            if let Err(e) = config_store().try_update(|c| c.open_at_signin = Some(true)) {
                crate::viewer_log!("migration: config.json: {e}");
            }
            plan.open_at_signin = true;
            plan.signin_entry = true;
        }
        StartupAction::Enable | StartupAction::Disable => super::packaged::apply_startup_task_async(plan.signin_entry, startup_task_applied),
        StartupAction::None => {}
    }
}

/// The startup task's state after a change (any thread).
fn startup_task_applied(s: StartupState) {
    state().startup_state = Some(s);
    post(WM_REFRESH);
}

/// One "Glide" shortcut in the Start menu (unless the MSI made its own); the 0.7 ones go when
/// they start this install's exes.
fn start_menu(exe: &Path) {
    // The package's Start menu entry is Windows' (its manifest).
    if super::packaged::is_packaged() {
        return;
    }
    let Some(dir) = programs_dir() else { return };
    for old in migrate::OLD_START_MENU_LINKS {
        let l = dir.join(old);
        if link_is_ours(&l, exe) {
            if let Err(e) = remove_shortcut(&l) {
                crate::viewer_log!("migration: {e}");
            }
        }
    }
    if msi_installed(exe) {
        return;
    }
    let ours = dir.join(migrate::START_MENU_LINK);
    let current = ours.is_file().then(|| read_shortcut(ours.clone())).flatten().map(|(t, _)| t);
    if migrate::retarget(current.as_deref(), current.as_ref().is_some_and(|t| t.is_file()), exe) {
        if let Err(e) = write_shortcut(ours, exe.to_path_buf()) {
            crate::viewer_log!("Start menu shortcut: {e}");
        }
    }
}

fn sync_signin_with(exe: &Path, wanted: bool) -> Result<(), String> {
    let current = run_get(HKEY_CURRENT_USER, migrate::RUN_VALUE);
    if wanted {
        let value = migrate::run_value(exe);
        let target = current.as_deref().map(|v| crate::signin::split_run_value(v).map_or_else(|| PathBuf::from(v), |(e, _)| PathBuf::from(e)));
        let mine = target.as_deref().is_some_and(|t| crate::setup::same_path(t, exe));
        if current.as_deref() != Some(value.as_str()) {
            if !mine && !migrate::retarget(target.as_deref(), target.as_ref().is_some_and(|t| t.is_file()), exe) {
                return Err("Another program already uses the Glide sign-in entry. Its entry was left in place.".into());
            }
            run_set(migrate::RUN_VALUE, &value)?;
        }
    } else if current.is_some_and(|v| migrate::run_value_is_ours(&v, exe)) {
        run_delete(migrate::RUN_VALUE)?;
    }
    Ok(())
}

/// The HKCU Run "Glide" entry (in the package, its startup task) follows the switch and "Open
/// Glide when I sign in".
fn sync_signin() -> Result<(), String> {
    let wanted = {
        let st = state();
        migrate::signin_wanted(st.allow, st.open_at_signin, st.machine_run)
    };
    if super::packaged::is_packaged() {
        super::packaged::apply_startup_task_async(wanted, startup_task_applied);
        return Ok(());
    }
    sync_signin_with(&app().exe, wanted)
}

// ---------------------------------------------------------------------------------------------
// What the This computer window uses

/// A snapshot for the This computer window and the tray.
pub struct View {
    pub allow: bool,
    pub forced: bool,
    pub open_at_signin: bool,
    pub machine_run: bool,
    /// The package's startup task (None: not packaged).
    pub startup_state: Option<StartupState>,
    /// The agent's last status, with `pairing_left` counted down to now.
    pub status: Option<AgentStatus>,
    /// Why the agent isn't running ("Starting…", the back-off).
    pub agent_note: Option<String>,
    /// Windows Firewall keeps the Mac out (`crate::firewall::app_alert`).
    pub firewall: Option<String>,
}

pub fn view() -> View {
    let st = state();
    let status = st.agent_conn.as_ref().and(st.status.as_ref()).map(|(s, at)| {
        let mut s = s.clone();
        s.pairing_left = s.pairing_left.map(|l| l.saturating_sub(at.elapsed().as_secs())).filter(|l| *l > 0);
        s
    });
    let agent_note = if !st.allow || status.is_some() {
        None
    } else if let Some(p) = st.blocked {
        Some(p.message().to_string())
    } else if let Some(t) = st.next_start.filter(|t| *t > Instant::now()) {
        Some(format!(
            "{} Glide tries again in {} s (details in host.log).",
            st.agent_note.as_deref().unwrap_or("Couldn't start."),
            t.saturating_duration_since(Instant::now()).as_secs().max(1)
        ))
    } else {
        Some("Starting…".into())
    };
    View {
        allow: st.allow,
        forced: st.forced,
        open_at_signin: st.open_at_signin,
        machine_run: st.machine_run,
        startup_state: st.startup_state,
        status,
        agent_note,
        firewall: st.firewall.clone(),
    }
}

/// The switch. Saved in host.json; starts or stops the agent; updates the sign-in entry.
pub fn set_allow(on: bool) -> Result<(), String> {
    {
        let mut st = state();
        if st.forced {
            return Err("This setting is managed by your organization.".into());
        }
        if st.allow == on {
            return Ok(());
        }
        let p = host_json().ok_or("The host settings folder is missing.")?;
        crate::host::trust::set_allow_control(&p, on)?;
        st.allow = on;
        st.next_start = None;
        st.blocked = None;
        st.backoff.reset();
        if !on {
            st.pending_pair = false;
            // What it said was about the agent's port (This computer checks again when opened).
            st.firewall = None;
        }
    }
    crate::viewer_log!("Allow this computer to be controlled: {}", if on { "on" } else { "off" });
    let signin = sync_signin();
    if on {
        check_firewall();
    }
    post(WM_REFRESH);
    signin.map_err(|e| format!("Glide saved the change, but couldn’t update how it starts at sign-in. {e}"))
}

pub fn set_open_at_signin(on: bool) -> Result<(), String> {
    save_open_at_signin(on)?;
    post(WM_REFRESH);
    Ok(())
}

/// Saves "Open Glide when I sign in" and updates the sign-in entry. From any Glide process: the
/// app, or a session window's Settings (the app picks the change up within a few seconds).
pub fn save_open_at_signin(on: bool) -> Result<(), String> {
    config_store()
        .try_update(|c| {
            c.open_at_signin = Some(on);
            c.open_at_signin_off_by_user = !on;
        })
        .map_err(|e| e.to_string())?;
    let allow = match APP.get() {
        Some(_) => {
            let mut st = state();
            st.open_at_signin = on;
            st.allow
        }
        None => allow_control_now(),
    };
    if super::packaged::is_packaged() {
        let wanted = migrate::signin_wanted(allow, on, false);
        // The app's UI thread can't wait for Windows; a session's Settings can (briefly). Turned
        // off in Task Manager, or set by an organization: saved all the same, Windows decides.
        return match APP.get() {
            Some(_) => {
                super::packaged::apply_startup_task_async(wanted, startup_task_applied);
                Ok(())
            }
            None => super::packaged::apply_startup_task_sync(wanted).map(|_| ()),
        };
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    sync_signin_with(&exe, migrate::signin_wanted(allow, on, machine_run()))
}

/// The switch as saved (and set by policy), for a process other than the app.
fn allow_control_now() -> bool {
    use crate::cloud::managed::registry::RegSource;
    migrate::allow_control_policy(&[&RegSource::machine(), &RegSource::user()])
        .or_else(|| host_json().and_then(|p| crate::host::trust::HostConfig::load(&p).ok()).and_then(|c| c.allow_control))
        .unwrap_or(false)
}

/// Picks up "Open Glide when I sign in" changed in a session window, an AllowControl policy set
/// or removed while Glide runs, and (in the package) the startup task turned on or off in Task
/// Manager.
fn reload_settings() {
    use crate::cloud::managed::registry::RegSource;
    if super::packaged::is_packaged() {
        refresh_startup_state();
    }
    let on = config_store().config.open_at_signin.unwrap_or(false);
    let policy = migrate::allow_control_policy(&[&RegSource::machine(), &RegSource::user()]);
    // MajorUpgrade briefly removes the old product's policy before restoring it.
    if app().product.is_some() && migrate::wait_for_msi(&mut state().policy_wait, msi::ready(), Instant::now()) && policy.is_none() {
        return;
    }
    let changed = {
        let mut st = state();
        st.open_at_signin = on;
        let before = (st.allow, st.forced);
        match policy {
            Some(p) => {
                st.allow = p;
                st.forced = true;
            }
            None if st.forced => {
                st.forced = false;
                st.allow = host_json().and_then(|p| crate::host::trust::HostConfig::load(&p).ok()).and_then(|c| c.allow_control).unwrap_or(false);
            }
            None => {}
        }
        before != (st.allow, st.forced)
    };
    if changed {
        crate::viewer_log!("AllowControl policy changed: {policy:?}");
        let on = {
            let mut st = state();
            st.blocked = None;
            st.next_start = None;
            st.backoff.reset();
            if !st.allow {
                st.pending_pair = false;
            }
            st.allow
        };
        if let Err(e) = sync_signin() {
            crate::viewer_log!("sign-in entry: {e}");
        }
        if on {
            check_firewall();
        }
    }
}

/// Reads the startup task's state in the background (one read at a time: the UI thread never
/// waits for Windows) and refreshes This computer when it changed.
fn refresh_startup_state() {
    static READING: AtomicBool = AtomicBool::new(false);
    if READING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("glide-startup-state".into()).spawn(|| {
        let now = super::packaged::startup_task_state();
        READING.store(false, Ordering::SeqCst);
        // Windows didn't say: keep what is known.
        if now == StartupState::Unknown {
            return;
        }
        let changed = state().startup_state.replace(now) != Some(now);
        if changed {
            crate::viewer_log!("startup task state: {now:?}");
            post(WM_REFRESH);
        }
    });
    if spawned.is_err() {
        READING.store(false, Ordering::SeqCst);
    }
}

fn send_agent(m: &Msg) -> bool {
    let c = state().agent_conn.clone();
    c.is_some_and(|c| c.send(m).is_ok())
}

/// Open (or, `false`, close) the pairing window. Queue under the same lock that receives
/// the first status so it can't arrive between checking the connection and queuing.
pub fn pairing(open: bool) {
    let conn = {
        let mut st = state();
        if open && !st.allow {
            return;
        }
        let conn = st.agent_conn.clone().filter(|c| !c.is_closed() && st.status.is_some());
        st.pending_pair = open && conn.is_none();
        conn
    };
    if let Some(c) = conn {
        if c.send(&if open { Msg::OpenPairing {} } else { Msg::ClosePairing {} }).is_err() && open {
            let mut st = state();
            st.pending_pair = st.allow;
        }
    }
}

/// Ends a connection that is only for files.
pub fn end_files(id: u64) {
    send_agent(&Msg::EndFiles { id });
}

pub fn end_cloud_session() {
    send_agent(&Msg::EndCloudSession {});
}

/// The firewall check's ports: the agent's, and the viewer's while reverse connect is used.
pub fn firewall_ports() -> (u16, Option<u16>) {
    let port = state()
        .status
        .as_ref()
        .map(|(s, _)| s.port)
        .filter(|p| *p != 0)
        .or_else(|| host_json().and_then(|p| crate::host::trust::HostConfig::load(&p).ok()).and_then(|c| c.port))
        .unwrap_or(crate::host::DEFAULT_PORT);
    let c = config_store().config;
    (port, crate::connections::uses_reverse_connect(&c).then_some(c.listen_port))
}

/// Checks Windows Firewall in the background, without being asked: at start and when the switch
/// turns on, while it is on or reverse connect is used. If the Mac can't get in (an update from
/// 0.7 leaves the old "Glide Host" rule naming glide-host.exe, for one), a notification says so
/// and This computer shows it, without waiting for the user to open that window.
fn check_firewall() {
    if !super::managed::lan_allowed() {
        state().firewall = None;
        return;
    }
    let (port, reverse) = firewall_ports();
    if !state().allow && reverse.is_none() {
        state().firewall = None;
        post(WM_REFRESH);
        return;
    }
    let exe = app().exe.clone();
    let spawned = std::thread::Builder::new().name("glide-firewall-check".into()).spawn(move || match super::firewall::app_check(&exe, port, reverse) {
        Ok(check) => note_firewall(check, port, reverse, true),
        Err(e) => crate::viewer_log!("firewall check: {e}"),
    });
    if let Err(e) = spawned {
        crate::viewer_log!("firewall check: {e}");
    }
}

/// A firewall check's result (the app's own, `notify`, or This computer's): kept for This
/// computer and the tray; a problem found by the app's own check also shows a notification.
pub fn note_firewall(check: crate::firewall::AppCheck, port: u16, reverse: Option<u16>, notify: bool) {
    let alert = {
        let mut st = state();
        let alert = crate::firewall::app_alert(check, st.allow, port, reverse);
        st.firewall = alert.clone();
        alert
    };
    if let Some(text) = alert.filter(|_| notify) {
        crate::viewer_log!("firewall: {text}");
        warn("Other computers can't connect to this PC", &text);
    }
    post(WM_REFRESH);
}

// ---------------------------------------------------------------------------------------------
// What an update needs (`win::update`)

/// Who uses Glide on this computer now.
pub(super) struct InUse {
    /// Another computer controls this one.
    pub host: ipc::HostSession,
    /// The agent hasn't reported yet, files are moving, or the connected viewer changed.
    pub hold: bool,
    /// Windows to other computers.
    pub windows: bool,
    /// A question about pairing or a session is open, or a computer can pair now.
    pub prompt: bool,
}

pub(super) fn in_use() -> InUse {
    let st = state();
    usage(&st)
}

fn usage(st: &State) -> InUse {
    let s = st.agent_conn.as_ref().and(st.status.as_ref()).map(|(s, _)| s);
    InUse {
        host: match s {
            Some(s) if s.cloud_session.is_some() => ipc::HostSession::Cloud,
            Some(s) => s.host_session,
            None => ipc::HostSession::None,
        },
        hold: s.map_or_else(|| st.agent.is_some() || st.agent_conn.is_some(), |s| s.hold),
        windows: !st.sessions.is_empty() || st.launching.values().any(|t| t.elapsed() < LAUNCH_GRACE),
        prompt: st.pending_pair || !st.prompts.is_empty() || s.is_some_and(|s| s.pairing_left.is_some()),
    }
}

/// How this computer stands: what an update must not change.
pub(super) fn standing() -> crate::update::proof::Standing {
    let (allow, status) = {
        let st = state();
        (st.allow, st.agent_conn.as_ref().and(st.status.as_ref()).map(|(s, _)| s.clone()))
    };
    let status = status.unwrap_or_default();
    let signin = run_get(HKEY_CURRENT_USER, migrate::RUN_VALUE).is_some_and(|v| migrate::run_value_is_ours(&v, &app().exe)) || machine_run();
    let mut standing = crate::update::proof::Standing {
        version: crate::update::running().into(),
        allow,
        listening: status.listening,
        key: status.key,
        paired: host_json().and_then(|p| crate::host::trust::HostConfig::load(&p).ok()).map_or(0, |c| c.paired_viewers.len() as u32),
        signin,
        ..Default::default()
    };
    standing.check_signers(crate::host::trust::config_dir().as_deref(), crate::config::config_dir().as_deref());
    standing
}

pub(super) fn tell_agent(m: &Msg) {
    send_agent(m);
}

/// Closes the windows to other computers, as if the user did.
pub(super) fn close_sessions(wait: Duration) {
    let all: Vec<_> = state().sessions.iter().map(|s| s.conn.clone()).collect();
    for c in &all {
        let _ = c.send(&Msg::Quit {});
    }
    let end = Instant::now() + wait;
    while Instant::now() < end && !state().sessions.is_empty() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Check again under the same lock that admits new viewer windows. Once committed, don't
/// start another session between the last check and the UI thread handling the message.
pub(super) fn leave_for_update(version: &str, busy: impl FnOnce(&InUse) -> bool) -> std::io::Result<bool> {
    let mut st = state();
    if st.quitting || busy(&usage(&st)) {
        return Ok(false);
    }
    let h = app().hwnd.load(Ordering::SeqCst);
    if h == 0 {
        return Err(std::io::Error::other("Glide's window isn't ready"));
    }
    unsafe { PostMessageW(Some(HWND(h as *mut _)), WM_UPDATE_LEAVE, WPARAM(0), LPARAM(0)) }?;
    st.quitting = true;
    crate::viewer_log!("update: Glide closes for {version}");
    Ok(true)
}

pub(super) fn updates_changed() {
    if APP.get().is_some() {
        super::connections::app_window_changed();
        post(WM_REFRESH);
    }
}

/// A notification about an update (any thread).
pub(super) fn update_notice(title: &str, text: &str) {
    let start = Instant::now();
    // Right after the start the window may not be there yet.
    while app().hwnd.load(Ordering::SeqCst) == 0 && start.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(200));
    }
    let h = app().hwnd.load(Ordering::SeqCst);
    if h == 0 || !super::uimsg::post(h, WM_UPDATE_NOTICE, (title.to_string(), text.to_string())) {
        crate::viewer_log!("notification dropped: no window");
    }
}

// ---------------------------------------------------------------------------------------------

/// Reverse connect: "<name> wants to connect" from the tray icon (any thread).
fn ask_call(id: &str, name: &str) {
    let h = app().hwnd.load(Ordering::SeqCst);
    if h == 0 || !super::uimsg::post(h, WM_CALL, (id.to_string(), name.to_string())) {
        crate::viewer_log!("notification dropped: no window");
    }
}

/// A notification from the tray icon (any thread).
fn notice(title: &str, text: &str) {
    let h = app().hwnd.load(Ordering::SeqCst);
    if h == 0 || !super::uimsg::post(h, WM_NOTICE, (title.to_string(), text.to_string())) {
        crate::viewer_log!("notification dropped: no window");
    }
}

/// A warning notification from the tray icon (any thread).
fn warn(title: &str, text: &str) {
    let h = app().hwnd.load(Ordering::SeqCst);
    if h == 0 || !super::uimsg::post(h, WM_WARN, (title.to_string(), text.to_string())) {
        crate::viewer_log!("notification dropped: no window");
    }
}

// ---------------------------------------------------------------------------------------------
// Sessions

/// Open a session window for saved computer `id` (or `org`), or bring its open one forward.
fn open_session(id: &str) {
    super::reverse::opened(id);
    let open = state().sessions.iter().find(|s| s.id == id && !s.closing).map(|s| (s.pid, s.conn.clone()));
    if let Some((pid, conn)) = open {
        unsafe {
            let _ = AllowSetForegroundWindow(pid);
        }
        if conn.send(&Msg::Focus { token: None }).is_ok() {
            return;
        }
    }
    let mut st = state();
    if st.quitting || st.launching.get(id).is_some_and(|t| t.elapsed() < LAUNCH_GRACE) {
        return;
    }
    // Cancelled a moment ago and its window is still on its way: let it come after all.
    if let Some(t) = st.cancelled.remove(id).filter(|t| t.elapsed() < LAUNCH_GRACE) {
        st.launching.insert(id.to_string(), t);
        return;
    }
    st.launching.insert(id.to_string(), Instant::now());
    drop(st);
    crate::viewer_log!("opening a window for {id}");
    match super::setup::spawn_child(&app().exe, &[app_args::SESSION_FLAG.to_string(), id.to_string()]) {
        Ok(child) => {
            crate::viewer_log!("started viewer (process {})", child.id());
            state().viewers.push(child);
        }
        Err(e) => {
            state().launching.remove(id);
            crate::viewer_log!("couldn't start viewer: {e}");
            prompt::say(None, Mark::Attention, "Glide couldn’t open a window for this computer", &e);
        }
    }
}

/// Poll alongside the agent. The pipe alone can't tell a crash from a window closing.
fn reap_viewers(st: &mut State) {
    st.viewers.retain_mut(|child| {
        let pid = child.id();
        match child.try_wait() {
            Ok(None) => return true,
            Ok(Some(status)) if status.success() => crate::viewer_log!("viewer (process {pid}) closed"),
            Ok(Some(status)) => crate::viewer_log!("viewer (process {pid}) exited: {}; see viewer.log", viewer_log::exit_reason(status.code())),
            Err(e) => crate::viewer_log!("couldn't check viewer (process {pid}): {e}"),
        }
        false
    });
}

pub(super) fn open_session_ids() -> Vec<String> {
    state().sessions.iter().filter(|s| !s.closing).map(|s| s.id.clone()).collect()
}

/// Session windows on their way. One that never comes stops counting after a while.
fn launching_session_ids() -> Vec<String> {
    state().launching.iter().filter(|(_, t)| t.elapsed() < LAUNCH_GRACE).map(|(id, _)| id.clone()).collect()
}

/// The ones not connected yet, for the list.
fn opening_session_ids() -> Vec<String> {
    let connecting = state().sessions.iter().filter(|s| s.doing == Some(ipc::SessionState::Connecting) && !s.closing).map(|s| s.id.clone()).collect();
    [launching_session_ids(), connecting].concat()
}

/// Stop connecting to `id`: its window closes, or will as soon as it is there.
fn cancel_session(id: &str) {
    let mut st = state();
    if let Some(t) = st.launching.remove(id) {
        st.cancelled.insert(id.to_string(), t);
    }
    for s in st.sessions.iter_mut().filter(|s| s.id == id && s.doing == Some(ipc::SessionState::Connecting)) {
        s.closing = s.conn.send(&Msg::Quit {}).is_ok();
    }
}

/// Session windows open or starting (reverse connect stays off the port of one that listens).
fn busy_session_ids() -> Vec<String> {
    [open_session_ids(), launching_session_ids()].concat()
}

/// Serialize reverse session startup with the handover's idle check.
fn session_launched(id: &str, started: bool) -> bool {
    {
        let mut st = state();
        if started {
            if st.quitting || st.launching.get(id).is_some_and(|t| t.elapsed() < LAUNCH_GRACE) {
                return false;
            }
            st.launching.insert(id.to_string(), Instant::now());
        } else {
            st.launching.remove(id);
        }
    }
    post(WM_REFRESH);
    true
}

// ---------------------------------------------------------------------------------------------
// Pipe clients

fn on_client(c: Arc<Conn>) {
    let mut identities = crate::identity_details::app::Link::default();
    let mut role: Option<Role> = None;
    let r = c.read_loop(|m| {
        match (role, m) {
            (None, Msg::Hello { role: r, pid, id, version, .. }) => {
                if pid != c.peer_pid {
                    crate::viewer_log!("pipe: hello from pid {pid} on a connection from {}", c.peer_pid);
                    c.close();
                    return;
                }
                role = Some(r);
                hello(&c, r, id, &version);
                if crate::identity_proof::ENABLED && r != Role::Launch && version == env!("CARGO_PKG_VERSION") {
                    let _ = c.send(&Msg::WatchIdentities {});
                }
            }
            (None, other) => {
                crate::viewer_log!("pipe: {other:?} before hello");
                c.close();
            }
            (Some(Role::Launch), Msg::Activate { background, this_computer, pair, .. }) => {
                let l = AppLaunch { background, this_computer, pair, ..Default::default() };
                let open_at_signin = state().open_at_signin;
                activate(app_args::activation(l, false, open_at_signin));
            }
            (Some(Role::Launch), Msg::QuerySessions {}) => {
                let (host, cloud_session, viewers) = {
                    let st = state();
                    let (host, cloud) = match (&st.agent_conn, &st.status) {
                        (Some(_), Some((s, _))) => {
                            let h = if s.host_session == ipc::HostSession::Cloud || s.cloud_session.is_some() {
                                ipc::HostSession::Cloud
                            } else if s.host_session != ipc::HostSession::None {
                                // Files too: what they move would end. Installers know only this word.
                                ipc::HostSession::Direct
                            } else {
                                ipc::HostSession::None
                            };
                            (h, s.cloud_session.clone())
                        }
                        _ => (ipc::HostSession::None, None),
                    };
                    (host, cloud, st.sessions.len() as u32)
                };
                let _ = c.send(&Msg::Sessions { host, cloud_session, viewers });
            }
            (Some(Role::Launch), Msg::QueryHealth {}) => {
                let _ = c.send(&Msg::Health { standing: standing() });
            }
            (Some(Role::Launch), Msg::HandOver {}) => switch::answer(&c),
            (Some(Role::Launch), Msg::QueryAgentStatus {}) => {
                let status = {
                    let st = state();
                    st.agent_conn.as_ref().and_then(|_| st.status.as_ref().map(|(s, _)| s.clone()))
                };
                let _ = c.send(&Msg::AgentStatusReply { status });
            }
            (Some(r), Msg::IdentityStatus { report }) => identities.update(r, report),
            (Some(Role::Agent), m) => from_agent(&c, m),
            (Some(Role::Session), Msg::SessionState { state: now }) => {
                if let Some(s) = state().sessions.iter_mut().find(|s| Arc::ptr_eq(&s.conn, &c)) {
                    s.doing = Some(now);
                }
                super::connections::app_window_changed();
            }
            (Some(Role::Session), Msg::OpenApp { this_computer }) => activate(Activation { show_main: !this_computer, this_computer, pair: false }),
            (Some(r), other) => crate::viewer_log!("pipe: ignored {other:?} from {r:?}"),
        }
    });
    if let Err(e) = r {
        crate::viewer_log!("pipe: closed a connection from process {}: {e}", c.peer_pid);
    }
    gone(&c, role);
}

fn hello(c: &Arc<Conn>, role: Role, id: Option<String>, version: &str) {
    let mut st = state();
    match role {
        Role::Agent => {
            crate::viewer_log!("host agent connected (process {}, version {version})", c.peer_pid);
            if let Some(old) = st.agent_conn.replace(c.clone()) {
                old.close();
            }
            st.status = None;
            st.agent_note = None;
            let different = version != env!("CARGO_PKG_VERSION");
            st.older_host = app().product.as_ref().and_then(|_| migrate::OlderMsiHost::connected(crate::update::running(), version));
            let stop = (different && app().product.is_none()) || !st.allow;
            drop(st);
            if stop {
                let _ = c.send(&Msg::Quit {});
            }
        }
        Role::Session => {
            let id = id.unwrap_or_default();
            st.launching.remove(&id);
            let same = version == env!("CARGO_PKG_VERSION");
            let closing = (st.cancelled.remove(&id).is_some_and(|t| t.elapsed() < LAUNCH_GRACE) || st.quitting) && same;
            // It is connecting until it says otherwise.
            let doing = same.then_some(ipc::SessionState::Connecting);
            st.msi_retry = Default::default();
            st.sessions.push(Session { pid: c.peer_pid, id, conn: c.clone(), doing, closing });
            drop(st);
            if same {
                let _ = c.send(&if closing { Msg::Quit {} } else { Msg::Follow {} });
            }
            super::connections::app_window_changed();
            post(WM_REFRESH);
        }
        Role::Launch => {}
    }
}

fn gone(c: &Arc<Conn>, role: Option<Role>) {
    let mut st = state();
    match role {
        Some(Role::Agent) if st.agent_conn.as_ref().is_some_and(|a| Arc::ptr_eq(a, c)) => {
            st.agent_conn = None;
            st.older_host = None;
            st.status = None;
            // Its prompts can't be answered any more.
            for (_, cancel) in st.prompts.drain() {
                cancel.store(true, Ordering::SeqCst);
            }
            crate::viewer_log!("host agent disconnected");
        }
        Some(Role::Session) => {
            st.sessions.retain(|s| !Arc::ptr_eq(&s.conn, c));
            drop(st);
            super::connections::app_window_changed();
        }
        _ => {}
    }
    post(WM_REFRESH);
}

fn from_agent(c: &Arc<Conn>, m: Msg) {
    match m {
        Msg::AgentStatus { status } => {
            let pair = {
                let mut st = state();
                // A replaced agent may still have messages queued. Its status cannot
                // prove the new agent healthy or make the current session look idle.
                if !st.agent_conn.as_ref().is_some_and(|current| Arc::ptr_eq(current, c)) {
                    return;
                }
                let now = Instant::now();
                if let Some(host) = &mut st.older_host {
                    host.observe(&status, now);
                }
                // A placeholder has no key yet, and can't pair or prove readiness.
                if status.key.is_empty() {
                    return;
                }
                if let Some(a) = st.agent.as_mut().filter(|a| a.child.id() == c.peer_pid) {
                    a.startup.ready(now);
                }
                if status.host_session != ipc::HostSession::None || status.cloud_session.is_some() || !status.files_open.is_empty() {
                    st.msi_retry = Default::default();
                }
                st.status = Some((status, now));
                std::mem::take(&mut st.pending_pair) && st.allow
            };
            if pair {
                let _ = c.send(&Msg::OpenPairing {});
            }
            post(WM_REFRESH);
        }
        Msg::PairPrompt { seq, code, name, peer, viewer_key, host_key } => {
            let ask = Prompt {
                heading: "Let another computer control this PC?".into(),
                text: format!("The computer at {peer} asks for it. If you started pairing there, type the 6-digit code it shows."),
                mark: Mark::Pair,
                middle: Middle::Type(code),
                facts: vec![("Computer".into(), display_safe(&name, 64)), ("Its key".into(), viewer_key), ("This PC’s key".into(), host_key)],
                note: "Once paired, it can see this screen and use the keyboard and mouse.".into(),
                answers: vec![("Pair".into(), Kind::Primary)],
                no: "Cancel".into(),
                ..Default::default()
            };
            request(c.clone(), seq, move |cancel| {
                let ok = prompt::request(None, "Glide — Pair with a computer", ask, prompt::Ask { cancel: Some(&cancel), ..Default::default() }).unwrap_or_else(|e| {
                    crate::viewer_log!("pairing prompt: {e}");
                    false
                });
                Msg::PairAnswer { seq, ok }
            });
        }
        Msg::CloudPrompt { seq, text, detail, timeout_s } => {
            request(c.clone(), seq, move |cancel| {
                let start = Instant::now();
                let total = Duration::from_secs(u64::from(timeout_s));
                let left = move || format!("Declines by itself in {} s", total.saturating_sub(start.elapsed()).as_secs());
                let (heading, about) = text.split_once('\n').unwrap_or((&text, ""));
                let (facts, note) = crate::ui::prompt::facts(&detail);
                let ask = Prompt {
                    heading: heading.into(),
                    text: about.into(),
                    mark: Mark::Organization,
                    middle: Middle::Line(left()),
                    facts,
                    note,
                    answers: vec![("Accept".into(), Kind::Primary)],
                    no: "Decline".into(),
                    ..Default::default()
                };
                let accept = prompt::request(None, "Glide — Remote session request", ask, prompt::Ask { cancel: Some(&cancel), live: Some(Box::new(left)), ..Default::default() }).unwrap_or_else(|e| {
                    crate::viewer_log!("session request prompt: {e}");
                    false
                });
                Msg::CloudAnswer { seq, accept }
            });
        }
        Msg::UpdateAsked { by, key } => super::update::asked_by(by, key),
        Msg::PromptDone { seq } => {
            if let Some(cancel) = state().prompts.remove(&seq) {
                cancel.store(true, Ordering::SeqCst);
            }
        }
        Msg::Notice { title, text, button } => {
            let shown = button.map(|b| super::toast::show(&title, &text, b));
            if let Some(Err(e)) = &shown {
                crate::viewer_log!("no notification with a button: {e}");
            }
            // Without one, a click opens This computer, which has the same buttons.
            if !matches!(shown, Some(Ok(()))) {
                notice(&title, &text);
            }
        }
        other => crate::viewer_log!("pipe: ignored {other:?} from the agent"),
    }
}

/// Shows a prompt on a thread of its own (it has its own modal loop) and sends the answer.
fn request(c: Arc<Conn>, seq: u64, show: impl FnOnce(Arc<AtomicBool>) -> Msg + Send + 'static) {
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(old) = state().prompts.insert(seq, cancel.clone()) {
        old.store(true, Ordering::SeqCst);
    }
    let spawned = std::thread::Builder::new().name("glide-prompt".into()).spawn(move || {
        let answer = show(cancel);
        state().prompts.remove(&seq);
        let _ = c.send(&answer);
    });
    if spawned.is_err() {
        state().prompts.remove(&seq);
    }
}

// ---------------------------------------------------------------------------------------------
// The agent supervisor

fn start_agent(st: &mut State) {
    let mut cmd = Command::new(&app().exe);
    cmd.arg(app_args::HOST_AGENT_FLAG).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    super::console::no_parent_console(&mut cmd);
    if let Some(d) = app().exe.parent() {
        cmd.current_dir(d);
    }
    match cmd.spawn() {
        Ok(child) => {
            crate::viewer_log!("started the host agent (process {})", child.id());
            st.agent = Some(Agent { child, startup: supervisor::Startup::new(Instant::now()), asked: None, first_asked: None });
            st.next_start = None;
        }
        Err(e) => {
            let delay = st.backoff.after_exit(Duration::ZERO);
            crate::viewer_log!("can't start the host agent: {e}; trying again in {} s", delay.as_secs());
            st.agent_note = Some("Couldn't start.".into());
            st.next_start = Some(Instant::now() + delay);
        }
    }
}

fn ensure_supervisor() {
    let mut st = state();
    if st.supervising || st.quitting {
        return;
    }
    st.supervising = true;
    drop(st);
    if let Err(e) = std::thread::Builder::new().name("glide-supervisor".into()).spawn(supervise) {
        state().supervising = false;
        crate::viewer_log!("supervisor thread: {e}");
    }
}

fn supervise() {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let mut st = state();
        reap_viewers(&mut st);
        if st.quitting {
            st.supervising = false;
            return;
        }
        let now = Instant::now();
        // Only our own child has a startup deadline. Never kill a process by pipe PID.
        let wanted = st.allow;
        if let Some(a) = st.agent.as_mut() {
            if let Ok(Some(status)) = a.child.try_wait() {
                let pid = a.child.id();
                let (ran, asked) = (a.startup.healthy_run(now), a.asked.is_some());
                st.agent = None;
                match supervisor::classify(status.code(), asked) {
                    Exit::Asked => {
                        crate::viewer_log!("host agent stopped (process {pid}, {})", viewer_log::exit_reason(status.code()));
                        st.backoff.reset();
                    }
                    Exit::AlreadyRunning => {
                        // One from before the app restarted: it connects by itself.
                        crate::viewer_log!("a host agent already runs; waiting for it to connect");
                        st.next_start = Some(now + Duration::from_secs(5));
                    }
                    Exit::Permanent(p) => {
                        crate::viewer_log!("host agent exited (process {pid}, {status}): {} Not restarting it (details in host.log).", p.message());
                        st.blocked = Some(p);
                        st.agent_note = Some(p.message().into());
                        if p != Permanent::Policy {
                            drop(st);
                            warn("Other computers can't control this PC", p.message());
                            post(WM_REFRESH);
                            continue;
                        }
                    }
                    Exit::Failed => {
                        let delay = st.backoff.after_exit(ran);
                        let reason = viewer_log::exit_reason(status.code());
                        crate::viewer_log!("host agent exited (process {pid}, {reason}) after {} s ready; restarting in {} s (see host.log)", ran.as_secs(), delay.as_secs());
                        st.agent_note = Some(format!("The host agent stopped ({reason})."));
                        st.next_start = Some(now + delay);
                    }
                }
                drop(st);
                post(WM_REFRESH);
                continue;
            }
            if wanted && a.asked.is_none() && a.startup.take_timeout(now) {
                // Reap it as a failure on the next pass, including the usual back-off.
                crate::viewer_log!("host agent {} didn't finish starting in a minute; ending it", a.child.id());
                if let Err(e) = a.child.kill() {
                    crate::viewer_log!("couldn't end the host agent: {e}");
                }
            }
        }
        let waiting = st.next_start.is_some_and(|t| now < t) || st.blocked.is_some();
        // If control was turned back on while the agent was stopping, finish that
        // stop, including the timeout. A half-shut-down agent can't resume serving.
        let stopping = st.agent.as_ref().is_some_and(|a| a.first_asked.is_some());
        match supervisor::want(st.allow && !stopping, st.agent.is_some(), st.agent_conn.is_some(), waiting) {
            Want::Start => start_agent(&mut st),
            Want::Stop => {
                let conn = st.agent_conn.clone();
                let resend = st.agent.as_ref().is_none_or(|a| a.asked.is_none_or(|t| t.elapsed() >= QUIT_AGAIN));
                if resend {
                    if let Some(c) = &conn {
                        drop(st);
                        let _ = c.send(&Msg::Quit {});
                        st = state();
                    }
                }
                if let Some(a) = st.agent.as_mut() {
                    if resend {
                        a.asked = Some(now);
                    }
                    let first = *a.first_asked.get_or_insert(now);
                    if first.elapsed() >= KILL_AFTER {
                        crate::viewer_log!("host agent didn't stop; ending it");
                        let _ = a.child.kill();
                    }
                }
            }
            Want::Nothing if wanted && !stopping && !st.pending_pair && st.prompts.is_empty() => {
                let Some(message) = st.older_host.as_mut().and_then(|host| host.message(now)) else { continue };
                let Some(c) = st.agent_conn.clone() else { continue };
                drop(st);
                if pipe::process_exe_path(c.peer_pid).is_ok_and(|p| crate::setup::same_path(&p, &app().exe)) {
                    let _ = c.send(&message);
                }
            }
            Want::Nothing => {}
        }
    }
}

/// Stops the agent (Quit Glide), waiting up to `wait`.
fn stop_agent(wait: Duration) {
    let (conn, child) = {
        let mut st = state();
        st.quitting = true;
        (st.agent_conn.clone(), st.agent.take())
    };
    if let Some(c) = &conn {
        let _ = c.send(&Msg::Quit {});
    }
    if let Some(mut a) = child {
        let end = Instant::now() + wait;
        while Instant::now() < end {
            if let Ok(Some(_)) = a.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = a.child.kill();
    }
}

// ---------------------------------------------------------------------------------------------
// UI thread: tray window, main window, This computer

thread_local! {
    static TRAY: std::cell::RefCell<Option<Tray>> = const { std::cell::RefCell::new(None) };
    /// The computers listed in the tray menu, by position.
    /// The connections for files that the tray menu offers to end.
    static MENU_FILES: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
    static MENU_IDS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// What the last notification was about, for a click on it.
    static NOTICE: std::cell::Cell<Notice> = const { std::cell::Cell::new(Notice::ThisComputer) };
}

#[derive(Clone, Copy, Default)]
enum Notice {
    #[default]
    ThisComputer,
    /// Reverse connect: `win::reverse::clicked` knows which.
    Call,
    Update,
}

fn activate(a: Activation) {
    let h = app().hwnd.load(Ordering::SeqCst);
    if h == 0 || !super::uimsg::post(h, WM_ACTIVATION, a) {
        crate::viewer_log!("activation dropped: no window");
    }
}

/// Somebody clicked on a notification of `toast`, but on no button: This computer has the same ones.
pub fn show_from_notice() {
    activate(Activation { this_computer: true, ..Default::default() });
}

/// Checks once at startup whether both the Microsoft Store copy and an MSI/zip copy are
/// installed on this PC. Always logged; notifies only when the user opened Glide (never on a
/// silent `--background` sign-in start).
fn check_other_install(notify: bool) {
    let exe = app().exe.clone();
    let _ = std::thread::Builder::new().name("glide-install-check".into()).spawn(move || {
        let Some(other) = super::packaged::detect_other_install(&exe) else { return };
        let (title, text) = crate::packaged::other_install_warning(super::packaged::is_packaged(), &other);
        crate::viewer_log!("side-by-side install detected: {text}");
        if notify {
            warn(title, &text);
        }
    });
}

fn run_ui(first: Activation, background: bool) -> ExitCode {
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return ExitCode::FAILURE };
        let class = w!("GlideApp");
        let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("Glide"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(hinst.into()), None) {
            Ok(h) => h,
            Err(e) => {
                crate::viewer_log!("error: no window: {e}");
                return ExitCode::FAILURE;
            }
        };
        app().hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
        let tray = Tray::new(hwnd, WM_TRAY);
        tray.add();
        TRAY.with(|t| *t.borrow_mut() = Some(tray));
        update_tray();
        SetTimer(Some(hwnd), RELOAD_TIMER, 5000, None);
        check_firewall();
        msi::watch();
        check_other_install(!background);
        // After the window: its notifications need the tray icon.
        super::reverse::start(super::reverse::Side {
            exe: app().exe.clone(),
            open: busy_session_ids,
            launched: session_launched,
            quitting: || state().quitting,
            listening: |_| check_firewall(),
            policy: || {
                refresh_policy();
            },
            warn,
            ask: ask_call,
        });
        // Open the first window before dispatching queued refreshes. With sharing off,
        // check_firewall posts WM_REFRESH immediately. If activation also waits in the
        // queue, exit_if_idle sees no windows and quits as the picker is opening.
        on_activation(first);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(t) = TRAY.take() {
            t.remove();
        }
    }
    ExitCode::SUCCESS
}

/// Exit when nothing keeps Glide running (no window, switch off, no session).
fn exit_if_idle() {
    let (keep, quitting) = {
        let st = state();
        let launching = st.launching.values().filter(|t| t.elapsed() < LAUNCH_GRACE).count();
        let keep = migrate::keep_running(st.allow || st.open_at_signin, st.windows > 0, st.sessions.len() + launching);
        #[cfg(feature = "secure-screens")]
        let keep = keep || st.watching;
        (keep, st.quitting)
    };
    if !keep && !quitting && !super::update::installing() {
        crate::viewer_log!("nothing open and this computer can't be controlled: exiting");
        quit_now();
    }
}

/// What the question before quitting says ([`migrate::quit_text`]).
fn what_quits() -> Option<String> {
    let ids = busy_session_ids();
    let saved = if ids.is_empty() { Vec::new() } else { config_store().config.connections };
    let name = |id: &String| match saved.iter().find(|s| s.id == *id) {
        Some(s) => s.name.clone(),
        None if id == crate::viewer_main::ORG_SESSION => "your organization’s computers".into(),
        None => "another computer".into(),
    };
    let names: Vec<String> = ids.iter().map(name).collect();
    let v = view();
    let s = v.status.unwrap_or_default();
    let controlled = s.cloud_session.is_some() || matches!(s.host_session, ipc::HostSession::Direct | ipc::HostSession::Cloud);
    let files: Vec<&str> = s.files_open.iter().map(|f| f.name.as_str()).collect();
    let window = state().windows > 0;
    migrate::quit_text(&names.iter().map(String::as_str).collect::<Vec<_>>(), controlled, &files, window, v.allow)
}

/// Closes everything and ends Glide, also from inside a window's own loop: each of those ends with the
/// thread's (`ui_window::run`), whatever is typed in the window.
fn quit_now() {
    // Sessions that are only starting are told as soon as they say hello.
    state().quitting = true;
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(hide), LPARAM(0));
    }
    close_sessions(Duration::ZERO);
    let end = Instant::now() + Duration::from_secs(5);
    let left = || {
        let st = state();
        !st.sessions.is_empty() || st.launching.values().chain(st.cancelled.values()).any(|t| t.elapsed() < LAUNCH_GRACE)
    };
    while Instant::now() < end && left() {
        std::thread::sleep(Duration::from_millis(50));
    }
    // It ends sooner, unless it hangs. With hidden screens it may have to lock for up to 8 seconds, then it says
    // goodbye to a managed session and takes secrets off the clipboard: 2 seconds each.
    stop_agent(Duration::from_secs(13));
    super::packaged::wait_startup_task(Duration::from_secs(3));
    reap_viewers(&mut state());
    unsafe {
        PostQuitMessage(0);
    }
}

/// Nothing stays on the screen while Glide ends.
unsafe extern "system" fn hide(h: HWND, _: LPARAM) -> windows::core::BOOL {
    if IsWindowVisible(h).as_bool() {
        let _ = ShowWindow(h, SW_HIDE);
    }
    true.into()
}

/// Runs a window (modal loop) counted in `State::windows`.
fn with_window(f: impl FnOnce()) {
    state().windows += 1;
    f();
    state().windows -= 1;
    post(WM_REFRESH);
}

fn show_main() {
    if super::connections::app_window_handle().is_some() {
        super::connections::app_window(side);
        return;
    }
    with_window(|| super::connections::app_window(side));
}

fn side() -> super::connections::AppSide {
    super::connections::AppSide {
        connect: Box::new(open_session),
        open: Box::new(open_session_ids),
        opening: Box::new(opening_session_ids),
        cancel: Box::new(cancel_session),
        org: if app().org { Some(Box::new(|| open_session(crate::viewer_main::ORG_SESSION))) } else { None },
        this_computer: Box::new(|owner| show_this_computer(Some(owner), false)),
    }
}

fn show_this_computer(owner: Option<HWND>, pair: bool) {
    if pair && view().allow {
        pairing(true);
    }
    if super::settings::bring_forward(Place::ThisComputer) {
        return;
    }
    let owner = owner.or_else(super::connections::app_window_handle);
    with_window(|| super::settings::show_at(owner, Place::ThisComputer));
}

fn on_activation(a: Activation) {
    if a.this_computer {
        show_this_computer(None, a.pair);
    } else if a.show_main {
        show_main();
    }
    exit_if_idle();
}

/// "Mac is looking at files on this PC"
pub fn files_open_text(who: &[ipc::FilesOpen]) -> String {
    match who {
        [one] => format!("{} is looking at files on this PC", one.name),
        _ => format!("{} computers are looking at files on this PC", who.len()),
    }
}

fn update_tray() {
    let v = view();
    let open: Vec<u64> = v.status.iter().flat_map(|s| s.files_open.iter().map(|f| f.id)).collect();
    super::toast::only(&open);
    super::connections::update_sharing(&v);
    announce(&v);
    let tip = match (&v.status, v.allow) {
        (_, false) => "Glide".to_string(),
        (None, true) if state().blocked.is_some() => "Glide — this computer can't be controlled".to_string(),
        (_, true) if v.firewall.is_some() => "Glide — Windows Firewall keeps other computers out".to_string(),
        (Some(s), true) if s.cloud_session.is_some() => format!("Glide — {}", s.cloud_session.clone().unwrap_or_default()),
        (Some(s), true) if !s.files_open.is_empty() => format!("Glide — {}", files_open_text(&s.files_open)),
        (Some(s), true) if s.pairing_left.is_some() => "Glide — pairing is open".to_string(),
        (Some(_), true) => "Glide — this computer can be controlled".to_string(),
        (None, true) => "Glide — starting…".to_string(),
    };
    TRAY.with(|t| {
        if let Some(t) = t.borrow().as_ref() {
            t.set_tip(&tip);
        }
    });
}

/// Another computer gave this one a meeting point: said once here, and in the windows until it was read.
fn announce(v: &View) {
    thread_local!(static SAID: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    let news = super::this_computer::anywhere(v).filter(|a| a.unseen);
    let Some((title, text)) = news.and_then(|a| a.news()) else { return SAID.with(|s| s.set(false)) };
    TRAY.with(|t| {
        if let Some(t) = t.borrow().as_ref().filter(|_| !SAID.with(|s| s.replace(true))) {
            t.notify(title, &text);
        }
    });
}

fn tray_menu(hwnd: HWND) {
    let v = view();
    let cfg = config_store().config;
    let open = open_session_ids();
    let command = |cmd: usize, label: &str, checked: bool, enabled: bool| Item::Cmd { cmd, label: label.into(), checked, radio: false, enabled };
    let item = |cmd: usize, label: &str| command(cmd, label, false, true);
    let mut m = vec![item(ID_OPEN, "&Open Glide")];
    // Favorites first, then the most recently used.
    let mut list: Vec<&crate::connections::SavedConnection> = cfg.connections.iter().filter(|s| s.is_supported()).collect();
    list.sort_by(|a, b| b.favorite.cmp(&a.favorite).then_with(|| b.last_connected.cmp(&a.last_connected)));
    list.truncate(MENU_COMPUTERS);
    MENU_IDS.with(|ids| *ids.borrow_mut() = list.iter().map(|s| s.id.clone()).collect());
    if !list.is_empty() {
        m.push(Item::Separator);
        m.push(Item::Info("Connect to".into()));
        m.extend(list.iter().enumerate().map(|(i, s)| command(ID_CONNECT_BASE + i, &s.name.replace('&', "&&"), open.contains(&s.id), true)));
    }
    if app().org {
        m.push(item(ID_ORG, "Your &organization's computers…"));
    }
    m.push(Item::Separator);
    m.push(command(ID_ALLOW, "&Allow this computer to be controlled", v.allow, !v.forced));
    let can_pair = v.status.as_ref().is_some_and(|s| s.lan_allowed && s.pairing_allowed && !s.listening.is_empty());
    let pair_text = if v.status.as_ref().is_some_and(|s| s.pairing_left.is_some()) { "Pairing is open…" } else { "&Pair a computer…" };
    m.push(command(ID_PAIR, pair_text, false, v.allow && can_pair));
    if let Some(who) = v.status.as_ref().and_then(|s| s.cloud_session.clone()) {
        m.push(Item::Info(who));
        m.push(item(ID_END_CLOUD, "&End the managed session"));
    }
    let files = v.status.as_ref().map(|s| s.files_open.clone()).unwrap_or_default();
    if !files.is_empty() {
        m.push(Item::Info(files_open_text(&files)));
        m.extend(files.iter().take(ID_CONNECT_BASE - ID_END_FILES).enumerate().map(|(i, f)| item(ID_END_FILES + i, &format!("Disconnect {}", f.name.replace('&', "&&")))));
        MENU_FILES.with(|m| *m.borrow_mut() = files.iter().map(|f| f.id).collect());
    }
    m.push(item(ID_THIS, "&This computer…"));
    m.push(Item::Separator);
    if let Some((crate::update::shown::Do::Install, _)) = super::update::banner().and_then(|b| b.buttons.first().cloned()) {
        m.push(item(ID_UPDATE, "&Update Glide…"));
    }
    m.push(Item::Info(format!("Glide {}", crate::version::display())));
    m.push(item(ID_QUIT, "&Quit Glide"));
    if let Some(id) = super::menu::track(hwnd, m, super::menu::Anchor::Cursor) {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(id), LPARAM(0));
        }
    }
}

fn on_command(hwnd: HWND, id: usize) {
    match id {
        ID_OPEN => show_main(),
        ID_ALLOW => {
            let on = !view().allow;
            if let Err(e) = set_allow(on) {
                prompt::say(None, Mark::Attention, "That didn’t work", &e);
            }
        }
        ID_PAIR => show_this_computer(None, true),
        ID_THIS => show_this_computer(None, false),
        // Its first line says what is new, and its button installs it.
        ID_UPDATE => show_main(),
        ID_END_CLOUD => end_cloud_session(),
        ID_ORG => open_session(crate::viewer_main::ORG_SESSION),
        ID_QUIT => {
            // Asked already: that question comes forward.
            thread_local!(static ASKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
            if ASKING.with(|a| a.get()) {
                let _ = unsafe { SetForegroundWindow(GetLastActivePopup(hwnd)) };
                return;
            }
            if let Some(text) = what_quits() {
                ASKING.with(|a| a.set(true));
                let yes = prompt::confirm(Some(hwnd), Mark::Info, "Quit Glide?", &text, ("Quit", Kind::Primary), "Cancel");
                ASKING.with(|a| a.set(false));
                if !yes {
                    return;
                }
            }
            crate::viewer_log!("quit from the tray");
            quit_now();
        }
        n if (ID_END_FILES..ID_CONNECT_BASE).contains(&n) => {
            if let Some(id) = MENU_FILES.with(|m| m.borrow().get(n - ID_END_FILES).copied()) {
                end_files(id);
            }
        }
        n if n >= ID_CONNECT_BASE => {
            if let Some(id) = MENU_IDS.with(|ids| ids.borrow().get(n - ID_CONNECT_BASE).cloned()) {
                open_session(&id);
            }
        }
        _ => {}
    }
    exit_if_idle();
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            const NIN_KEYSELECT: u32 = windows::Win32::UI::Shell::NIN_SELECT | 1;
            match (lp.0 & 0xFFFF) as u32 {
                WM_CONTEXTMENU | WM_RBUTTONUP => tray_menu(hwnd),
                windows::Win32::UI::Shell::NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONDBLCLK => {
                    show_main();
                    exit_if_idle();
                }
                // A call (reverse connect) opens the computer while its offer lasts, else the list;
                // This computer is about the firewall, or an agent that can't run.
                windows::Win32::UI::Shell::NIN_BALLOONUSERCLICK => {
                    match NOTICE.with(std::cell::Cell::take) {
                        Notice::Call => match super::reverse::clicked() {
                            Some(id) => open_session(&id),
                            None => show_main(),
                        },
                        Notice::Update => show_main(),
                        Notice::ThisComputer => show_this_computer(None, false),
                    }
                    exit_if_idle();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_ACTIVATION => {
            if let Some(a) = super::uimsg::take::<Activation>(hwnd, WM_ACTIVATION) {
                on_activation(a);
            }
            LRESULT(0)
        }
        WM_WARN => {
            if let Some((title, text)) = super::uimsg::take::<(String, String)>(hwnd, WM_WARN) {
                NOTICE.with(|c| c.set(Notice::ThisComputer));
                TRAY.with(|t| {
                    if let Some(t) = t.borrow().as_ref() {
                        t.warn(&title, &text);
                    }
                });
            }
            LRESULT(0)
        }
        WM_NOTICE => {
            if let Some((title, text)) = super::uimsg::take::<(String, String)>(hwnd, WM_NOTICE) {
                NOTICE.with(|c| c.set(Notice::ThisComputer));
                TRAY.with(|t| {
                    if let Some(t) = t.borrow().as_ref() {
                        t.notify(&title, &text);
                    }
                });
            }
            LRESULT(0)
        }
        WM_CALL => {
            if let Some((id, name)) = super::uimsg::take::<(String, String)>(hwnd, WM_CALL) {
                let (title, text) = crate::reverse::ask_text(&name);
                crate::viewer_log!("asking about the call from {name} ({id})");
                NOTICE.with(|c| c.set(Notice::Call));
                TRAY.with(|t| {
                    if let Some(t) = t.borrow().as_ref() {
                        t.notify(&title, &text);
                    }
                });
            }
            LRESULT(0)
        }
        WM_UPDATE_NOTICE => {
            if let Some((title, text)) = super::uimsg::take::<(String, String)>(hwnd, WM_UPDATE_NOTICE) {
                NOTICE.with(|c| c.set(Notice::Update));
                TRAY.with(|t| {
                    if let Some(t) = t.borrow().as_ref() {
                        t.notify(&title, &text);
                    }
                });
            }
            LRESULT(0)
        }
        WM_UPDATE_LEAVE => {
            // Whatever window is open: its loop runs inside this one, so ending it takes the process.
            stop_agent(Duration::from_secs(5));
            if let Some(t) = TRAY.take() {
                t.remove();
            }
            std::process::exit(0);
        }
        WM_SWITCH_EXIT if state().switch_complete => {
            if let Some(t) = TRAY.take() {
                t.remove();
            }
            std::process::exit(0);
        }
        WM_REFRESH => {
            update_tray();
            super::settings::refresh();
            exit_if_idle();
            LRESULT(0)
        }
        WM_COMMAND => {
            on_command(hwnd, wp.0 & 0xFFFF);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == RELOAD_TIMER => {
            reload_settings();
            // Retry if Windows couldn't create the supervisor thread at sign-in.
            ensure_supervisor();
            update_tray();
            exit_if_idle();
            LRESULT(0)
        }
        WM_ENDSESSION if wp.0 != 0 => {
            // Windows is signing out: the agent ends with it.
            stop_agent(Duration::from_secs(1));
            LRESULT(0)
        }
        WM_DESTROY => {
            super::uimsg::discard(hwnd);
            LRESULT(0)
        }
        m if m == super::tray::taskbar_created_msg() => {
            TRAY.with(|t| {
                if let Some(t) = t.borrow().as_ref() {
                    t.add();
                }
            });
            update_tray();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

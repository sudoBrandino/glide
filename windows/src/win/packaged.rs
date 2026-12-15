//! Glide from the Microsoft Store: whether this process runs from its MSIX package, and the
//! package's startup task ("Open Glide when I sign in" there). The decisions are in
//! `crate::packaged`.
//!
//! The startup task is WinRT, asynchronous: its calls run on a short-lived thread of their own
//! (multithreaded apartment), and the caller waits a bounded time or not at all. An async
//! operation is never joined on the UI thread (an STA), where it could deadlock.

use crate::packaged::{StartupState, STARTUP_TASK_ID};
use std::sync::{mpsc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::HSTRING;
use windows::ApplicationModel::Activation::ActivationKind;
use windows::ApplicationModel::{AppInstance, StartupTask, StartupTaskState};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

/// How long a caller waits for the startup task's state (or this launch's activation).
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a session window's Settings waits for the startup task to change.
const APPLY_TIMEOUT: Duration = Duration::from_secs(3);

/// This process runs from a package (the Microsoft Store's MSIX). Asked once.
pub fn is_packaged() -> bool {
    static PACKAGED: OnceLock<bool> = OnceLock::new();
    *PACKAGED.get_or_init(|| {
        let mut len = 0u32;
        // APPMODEL_ERROR_NO_PACKAGE when not packaged; with no buffer, a package says it needs one.
        let r = unsafe { GetCurrentPackageFullName(&mut len, None) };
        r == ERROR_INSUFFICIENT_BUFFER || r == ERROR_SUCCESS
    })
}

/// Runs `f` on a short-lived thread in the multithreaded apartment and waits for it at most
/// `timeout` (None: it failed or took longer; it then finishes on its own).
fn run_mta<T: Send + 'static>(timeout: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("glide-winrt".into()).spawn(move || {
        let _ = tx.send(in_mta(f));
    });
    if let Err(e) = spawned {
        crate::viewer_log!("startup task: {e}");
        return None;
    }
    rx.recv_timeout(timeout).ok()
}

/// `f` with COM initialized (multithreaded) on this thread.
fn in_mta<T>(f: impl FnOnce() -> T) -> T {
    let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let r = f();
    if ok {
        unsafe { CoUninitialize() };
    }
    r
}

/// Windows started this process from the startup task (the user signed in).
pub fn launched_by_startup_task() -> bool {
    if !is_packaged() {
        return false;
    }
    let by_task = run_mta(QUERY_TIMEOUT, || match AppInstance::GetActivatedEventArgs() {
        Ok(args) => args.Kind() == Ok(ActivationKind::StartupTask),
        Err(e) => {
            crate::viewer_log!("activation: {e}");
            false
        }
    });
    by_task.unwrap_or(false)
}

fn task() -> windows::core::Result<StartupTask> {
    StartupTask::GetAsync(&HSTRING::from(STARTUP_TASK_ID))?.join()
}

fn state_of(t: &StartupTask) -> windows::core::Result<StartupState> {
    Ok(StartupState::from_winrt(t.State()?.0))
}

/// The startup task's state now (Unknown when not packaged, or Windows didn't say in time).
pub fn startup_task_state() -> StartupState {
    if !is_packaged() {
        return StartupState::Unknown;
    }
    let state = run_mta(QUERY_TIMEOUT, || task().and_then(|t| state_of(&t)));
    match state {
        Some(Ok(s)) => s,
        Some(Err(e)) => {
            crate::viewer_log!("startup task: {e}");
            StartupState::Unknown
        }
        None => {
            crate::viewer_log!("startup task: no answer from Windows");
            StartupState::Unknown
        }
    }
}

/// Turns the startup task on or off as `wanted` says, when the app may (`Disabled` → on,
/// `Enabled` → off; what the user or an organization set stays). On the calling thread, which
/// must be in the multithreaded apartment. Returns the state after.
fn apply(wanted: bool) -> windows::core::Result<StartupState> {
    let t = task()?;
    let before = state_of(&t)?;
    let after = match before {
        StartupState::Disabled if wanted => StartupState::from_winrt(t.RequestEnableAsync()?.join()?.0),
        StartupState::Enabled if !wanted => {
            t.Disable()?;
            state_of(&t)?
        }
        s => s,
    };
    if after != before {
        crate::viewer_log!("startup task: {before:?} → {after:?}");
    } else if after.is_enabled() != wanted {
        crate::viewer_log!("startup task: {after:?}, left as it is (wanted {})", if wanted { "on" } else { "off" });
    }
    Ok(after)
}

struct StartupSync {
    desired: Option<(bool, Box<dyn FnOnce(StartupState) + Send>)>,
    running: bool,
}

fn startup_sync() -> &'static (Mutex<StartupSync>, Condvar) {
    static SYNC: OnceLock<(Mutex<StartupSync>, Condvar)> = OnceLock::new();
    SYNC.get_or_init(|| (Mutex::new(StartupSync { desired: None, running: false }), Condvar::new()))
}

/// [`apply`] in the background (the app's UI thread can't wait): serialized so rapid toggles
/// converge to the latest `wanted` value instead of racing out of order. `on_done` gets the state
/// after each completed update. Nothing happens when not packaged.
pub fn apply_startup_task_async(wanted: bool, on_done: impl FnOnce(StartupState) + Send + 'static) {
    if !is_packaged() {
        return;
    }
    let (lock, cvar) = startup_sync();
    let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
    s.desired = Some((wanted, Box::new(on_done)));
    if s.running {
        return;
    }
    s.running = true;
    drop(s);
    let spawned = std::thread::Builder::new().name("glide-startup-task".into()).spawn(move || loop {
        let next = {
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            match s.desired.take() {
                Some(item) => item,
                None => {
                    s.running = false;
                    cvar.notify_all();
                    return;
                }
            }
        };
        let (w, cb) = next;
        let state = in_mta(|| apply(w)).unwrap_or_else(|e| {
            crate::viewer_log!("startup task: {e}");
            StartupState::Unknown
        });
        cb(state);
    });
    if let Err(e) = spawned {
        crate::viewer_log!("startup task: {e}");
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        s.desired = None;
        s.running = false;
        cvar.notify_all();
    }
}

/// Waits up to `timeout` for any in-flight startup-task update to finish (used before app exit so
/// a pending disable isn't cut off).
pub fn wait_startup_task(timeout: Duration) {
    if !is_packaged() {
        return;
    }
    let (lock, cvar) = startup_sync();
    let deadline = Instant::now() + timeout;
    let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
    while s.running {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let (guard, _) = cvar.wait_timeout(s, rem).unwrap_or_else(|e| e.into_inner());
        s = guard;
    }
}

/// [`apply`], waiting for it (a session window's Settings, which has no app state to update).
/// `DisabledByUser` and the policy states are not errors: the choice is saved, Windows decides.
pub fn apply_startup_task_sync(wanted: bool) -> Result<StartupState, String> {
    if !is_packaged() {
        return Ok(StartupState::Unknown);
    }
    match run_mta(APPLY_TIMEOUT, move || apply(wanted).map_err(|e| e.to_string())) {
        Some(r) => r,
        None => Err("Windows didn't answer in time".into()),
    }
}

// `StartupTaskState`'s values, as `StartupState::from_winrt` reads them.
const _: () = {
    assert!(StartupTaskState::Disabled.0 == 0);
    assert!(StartupTaskState::DisabledByUser.0 == 1);
    assert!(StartupTaskState::Enabled.0 == 2);
    assert!(StartupTaskState::DisabledByPolicy.0 == 3);
    assert!(StartupTaskState::EnabledByPolicy.0 == 4);
};

//! Glide from the Microsoft Store: whether this process runs from its MSIX package, and the
//! package's startup task ("Open Glide when I sign in" there). The decisions are in
//! `crate::packaged`.
//!
//! The startup task is WinRT, asynchronous: its calls run on a short-lived thread of their own
//! (multithreaded apartment), and the caller waits a bounded time or not at all. An async
//! operation is never joined on the UI thread (an STA), where it could deadlock.

use crate::packaged::{OtherInstall, PortHolder, StartupState, STARTUP_TASK_ID, STORE_PACKAGE_FAMILY_NAME};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::ApplicationModel::Activation::ActivationKind;
use windows::ApplicationModel::{AppInstance, StartupTask, StartupTaskState};
use windows::Win32::Foundation::{CloseHandle, APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE};
use windows::Win32::Storage::Packaging::Appx::{GetCurrentPackageFullName, GetPackageFullName, GetPackagesByPackageFamily};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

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

// ---------------------------------------------------------------------------------------------
// Side-by-side install detection and TCP port holder lookup

struct ProcessHandle(HANDLE);
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn packaged_of_handle(h: HANDLE) -> Option<bool> {
    let mut len = 0u32;
    // SAFETY: queries required buffer length only.
    match unsafe { GetPackageFullName(h, &mut len, None) } {
        ERROR_INSUFFICIENT_BUFFER | ERROR_SUCCESS => Some(true),
        APPMODEL_ERROR_NO_PACKAGE => Some(false),
        _ => None,
    }
}

/// Whether `pid` runs inside a Microsoft Store package (`None` if Windows refused access or the
/// process already exited).
pub fn process_is_packaged(pid: u32) -> Option<bool> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok().map(ProcessHandle)?;
    packaged_of_handle(h.0)
}

/// Best-effort filename and packaged state for `pid`.
pub fn process_info(pid: u32) -> PortHolder {
    let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map(ProcessHandle) else {
        return PortHolder { pid, exe_name: None, packaged: None };
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let exe_name = unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok().and_then(|_| {
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full).file_name().map(|n| n.to_string_lossy().into_owned())
    });
    let packaged = packaged_of_handle(h.0);
    PortHolder { pid, exe_name, packaged }
}

/// True when Glide's Microsoft Store MSIX package is currently installed for this user.
pub fn store_package_installed() -> bool {
    let family: Vec<u16> = STORE_PACKAGE_FAMILY_NAME.encode_utf16().chain([0]).collect();
    let (mut n, mut len) = (0u32, 0u32);
    // SAFETY: size query only (`GetPackagesByPackageFamily` writes counts into `n` and `len`).
    let r = unsafe { GetPackagesByPackageFamily(PCWSTR(family.as_ptr()), &mut n, None, &mut len, None) };
    (r == ERROR_INSUFFICIENT_BUFFER || r == ERROR_SUCCESS) && n > 0
}

/// Detects whether the OTHER Windows build (Store vs MSI/zip) is installed side by side with `exe`.
pub fn detect_other_install(exe: &Path) -> Option<OtherInstall> {
    if !is_packaged() {
        return store_package_installed().then_some(OtherInstall::Store);
    }
    // Packaged (Store) build: check for an MSI install first, then %LOCALAPPDATA%\Glide\Glide.exe
    // and any Run registry entry pointing to an existing unpackaged Glide.exe.
    if let Some(dir) = super::setup::registry_string(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Glide\Installer"), w!("InstallDir")) {
        let msi_exe = PathBuf::from(dir).join("Glide.exe");
        if crate::packaged::is_other_unpackaged_exe(exe, &msi_exe) && msi_exe.is_file() {
            return Some(OtherInstall::Msi(msi_exe));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        let zip_exe = PathBuf::from(local).join("Glide").join("Glide.exe");
        if crate::packaged::is_other_unpackaged_exe(exe, &zip_exe) && zip_exe.is_file() {
            return Some(OtherInstall::Unpackaged(zip_exe));
        }
    }
    let run_name: Vec<u16> = crate::app_migrate::RUN_VALUE.encode_utf16().chain([0]).collect();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(val) = super::setup::registry_string(root, super::setup::RUN_KEY, PCWSTR(run_name.as_ptr())) {
            let target = crate::signin::split_run_value(&val).map_or_else(|| PathBuf::from(&val), |(e, _)| PathBuf::from(e));
            if crate::packaged::is_other_unpackaged_exe(exe, &target) && target.is_file() {
                return Some(OtherInstall::Unpackaged(target));
            }
        }
    }
    None
}

/// Finds another process listening on TCP `port` (IPv4 or IPv6), for explaining `AddrInUse`.
pub fn tcp_listener_holder(port: u16) -> Option<PortHolder> {
    use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER};
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    let table = |af: u32, row_bytes: usize| -> Vec<u8> {
        for _ in 0..4 {
            let mut size = 0u32;
            // SAFETY: size query, then buffer of that size.
            unsafe { GetExtendedTcpTable(None, &mut size, false, af, TCP_TABLE_OWNER_PID_LISTENER, 0) };
            if size == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u32; (size as usize).div_ceil(4) + row_bytes];
            let mut len = (buf.len() * 4) as u32;
            let r = unsafe { GetExtendedTcpTable(Some(buf.as_mut_ptr().cast()), &mut len, false, af, TCP_TABLE_OWNER_PID_LISTENER, 0) };
            if r == ERROR_SUCCESS.0 {
                let bytes: Vec<u8> = buf.iter().flat_map(|w| w.to_ne_bytes()).collect();
                return bytes[..(len as usize).min(bytes.len())].to_vec();
            }
            if r != ERROR_INSUFFICIENT_BUFFER.0 {
                break;
            }
        }
        Vec::new()
    };
    let word = |b: &[u8], at: usize| u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let host_port = |w: u32| u16::from_be((w & 0xFFFF) as u16);
    let self_pid = std::process::id();

    let t4 = table(AF_INET, 24);
    if t4.len() >= 4 {
        let n = word(&t4, 0) as usize;
        for r in t4[4..].chunks_exact(24).take(n) {
            // MIB_TCPROW_OWNER_PID: state(0), localAddr(4), localPort(8), remoteAddr(12), remotePort(16), pid(20).
            let pid = word(r, 20);
            if host_port(word(r, 8)) == port && pid != 0 && pid != self_pid {
                return Some(process_info(pid));
            }
        }
    }
    let t6 = table(AF_INET6, 56);
    if t6.len() >= 4 {
        let n = word(&t6, 0) as usize;
        for r in t6[4..].chunks_exact(56).take(n) {
            // MIB_TCP6ROW_OWNER_PID: localAddr(0..16), scope(16), localPort(20), remoteAddr(24..40), scope(40), remotePort(44), state(48), pid(52).
            let pid = word(r, 52);
            if host_port(word(r, 20)) == port && pid != 0 && pid != self_pid {
                return Some(process_info(pid));
            }
        }
    }
    None
}

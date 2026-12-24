//! Being a Windows service: start, stop, and what Windows announces about sessions.

use super::{is, log, wide, Result, BROKER, SERVICE as MAIN};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_SERVICE_NOT_ACTIVE, ERROR_SERVICE_REQUEST_TIMEOUT, ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR};
use windows::Win32::System::RemoteDesktop::WTSSESSION_NOTIFICATION;
use windows::Win32::System::Services::*;
use windows::Win32::UI::WindowsAndMessaging::WTS_SESSION_LOCK;

use crate::secure::broker::Session;
use crate::secure::watch::Notice;

/// What Windows told the service since the last look.
#[derive(Default)]
pub struct Told {
    pub stop: bool,
    pub notices: Vec<(Session, Notice)>,
}

struct Service {
    name: &'static str,
    run: fn() -> Result<()>,
    /// The handle, as a number: Windows keeps it valid while the process runs.
    status: OnceLock<usize>,
    told: Mutex<Told>,
    wake: Condvar,
}

static SERVICE: OnceLock<Service> = OnceLock::new();

fn service() -> &'static Service {
    SERVICE.get().expect("set before Windows calls anything here")
}

/// Hands this process to Windows' service manager. It returns when the service has stopped.
pub fn start(name: &'static str, run: fn() -> Result<()>) -> windows::core::Result<()> {
    SERVICE.get_or_init(|| Service { name, run, status: OnceLock::new(), told: Mutex::default(), wake: Condvar::new() });
    // A thread that fails takes the service with it. Windows starts it again, from the beginning.
    std::panic::set_hook(Box::new(move |p| {
        log(name, &format!("Internal error: {p}"));
        std::process::exit(4);
    }));
    let mut wname = wide(name);
    let table = [SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(wname.as_mut_ptr()), lpServiceProc: Some(main) }, SERVICE_TABLE_ENTRYW::default()];
    // SAFETY: the table ends with an empty entry, and it and the name outlive the call.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
}

unsafe extern "system" fn main(_: u32, _: *mut PWSTR) {
    let s = service();
    let name = wide(s.name);
    // SAFETY: the name ends with 0; `control` has the right form.
    let Ok(h) = (unsafe { RegisterServiceCtrlHandlerExW(windows::core::PCWSTR(name.as_ptr()), Some(control), None) }) else { return };
    let _ = s.status.set(h.0 as usize);
    report(SERVICE_RUNNING, 0);
    let end = (s.run)();
    if let Err(e) = &end {
        log(s.name, &format!("Stopped: {e}"));
    }
    // A failure makes Windows start it again, if the service is set up that way.
    report(SERVICE_STOPPED, end.is_err() as u32);
}

fn report(state: SERVICE_STATUS_CURRENT_STATE, failure: u32) {
    let Some(h) = service().status.get() else { return };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE } else { 0 },
        dwWin32ExitCode: if failure == 0 { NO_ERROR.0 } else { ERROR_SERVICE_SPECIFIC_ERROR.0 },
        dwServiceSpecificExitCode: failure,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_STOP_PENDING { 5000 } else { 0 },
    };
    // SAFETY: the handle is the one Windows gave for this service.
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(*h as *mut _), &status) };
}

unsafe extern "system" fn control(code: u32, event: u32, data: *mut core::ffi::c_void, _: *mut core::ffi::c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING, 0);
            tell(|t| t.stop = true);
        }
        SERVICE_CONTROL_SESSIONCHANGE if !data.is_null() => {
            // SAFETY: Windows passes this structure with this code.
            let session = unsafe { (*data.cast::<WTSSESSION_NOTIFICATION>()).dwSessionId };
            let notice = if event == WTS_SESSION_LOCK { Notice::Locked } else { Notice::Changed };
            tell(|t| t.notices.push((session, notice)));
        }
        SERVICE_CONTROL_INTERROGATE => {}
        _ => return ERROR_CALL_NOT_IMPLEMENTED.0,
    }
    NO_ERROR.0
}

fn tell(what: impl FnOnce(&mut Told)) {
    what(&mut service().told.lock().unwrap_or_else(PoisonError::into_inner));
    service().wake.notify_all();
}

/// Ends a `wait` early. Whatever it is about has to be set before, outside.
pub fn wake() {
    tell(|_| {});
}

/// Waits until Windows announces something, `ready` is true or the time is up. `ready` is asked again
/// after every `wake`. It must not wait for anything itself.
pub fn wait(until: Option<Instant>, mut ready: impl FnMut() -> bool) -> Told {
    let s = service();
    let mut told = s.told.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let left = until.map_or(Duration::from_secs(3600), |t| t.saturating_duration_since(Instant::now()));
        if told.stop || !told.notices.is_empty() || ready() || (until.is_some() && left.is_zero()) {
            return Told { stop: told.stop, notices: std::mem::take(&mut told.notices) };
        }
        told = s.wake.wait_timeout(told, left).unwrap_or_else(PoisonError::into_inner).0;
    }
}

// ---- on and off ----

/// Both services together have this long to stop. The helper needs up to 1.5 s of it.
const STOPS: Duration = Duration::from_secs(10);

/// Closed when dropped.
struct Open(SC_HANDLE);

// SAFETY: Windows lets every thread use such a handle.
unsafe impl Send for Open {}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: this is the only owner.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

/// Both services, the one that the broker needs first. For an administrator.
fn both() -> Result<[Open; 2]> {
    // SAFETY: no names: this PC, and its one database. `Open` closes the handles.
    let manager = Open(unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }.map_err(|e| format!("services: {e}"))?);
    let open = |name: &str| {
        let (wname, rights) = (wide(name), SERVICE_QUERY_CONFIG | SERVICE_CHANGE_CONFIG | SERVICE_START | SERVICE_STOP);
        // SAFETY: the name ends with 0 and outlives the call.
        unsafe { OpenServiceW(manager.0, PCWSTR(wname.as_ptr()), rights) }.map(Open).map_err(|e| format!("{name}: {e}"))
    };
    Ok([open(MAIN)?, open(BROKER)?])
}

fn change(s: &Open, how: SERVICE_START_TYPE) -> Result<()> {
    // SAFETY: nothing but the start type changes.
    unsafe { ChangeServiceConfigW(s.0, ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE), how, SERVICE_ERROR(SERVICE_NO_CHANGE), None, None, None, None, None, None, None) }.map_err(|e| format!("services: {e}"))
}

fn disabled(s: &Open) -> Result<bool> {
    // Windows' own limit for the answer. u64 for the alignment.
    let (mut buf, mut len) = (vec![0u64; 1024], 0);
    // SAFETY: the buffer has the size that is passed, and begins with the structure afterwards.
    unsafe {
        let c = buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        QueryServiceConfigW(s.0, Some(c), 8192, &mut len).map_err(|e| format!("services: {e}"))?;
        Ok((*c).dwStartType == SERVICE_DISABLED)
    }
}

/// As the installer leaves them.
pub fn are_off() -> Result<bool> {
    let [a, b] = both()?;
    Ok(disabled(&a)? || disabled(&b)?)
}

/// From now on they start with Windows, if they were off. They run in any case.
pub fn turn_on() -> Result<()> {
    let both = both()?;
    for s in &both {
        if disabled(s)? {
            change(s, SERVICE_AUTO_START)?;
        }
    }
    for s in &both {
        // SAFETY: a valid handle.
        match unsafe { StartServiceW(s.0, None) } {
            Err(e) if !is(&e, ERROR_SERVICE_ALREADY_RUNNING) => return Err(format!("services: {e}")),
            _ => {}
        }
    }
    Ok(())
}

/// Again as the installer left them. It returns once both have stopped, or gives up and says which one still runs.
pub fn turn_off() -> Result<Option<&'static str>> {
    let both = both()?;
    // Both first: whatever happens then, neither of them starts with Windows again.
    for s in &both {
        change(s, SERVICE_DISABLED)?;
    }
    // On a thread of its own: Windows waits up to 30 s for a service that doesn't answer. The broker needs the other one,
    // so it has to go first.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || both.iter().rev().all(|s| tx.send(stop(s)).is_ok()));
    let until = Instant::now() + STOPS;
    for name in [BROKER, MAIN] {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(end) => end.map_err(|e| format!("{name}: {e}"))?,
            Err(_) => return Ok(Some(name)),
        }
    }
    Ok(None)
}

/// Until it has stopped, however long that takes.
fn stop(s: &Open) -> Result<()> {
    loop {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: a valid handle and out pointer.
        match unsafe { ControlService(s.0, SERVICE_CONTROL_STOP, &mut status) } {
            Err(e) if is(&e, ERROR_SERVICE_NOT_ACTIVE) => return Ok(()),
            // It is starting or stopping, the one that needs it hasn't stopped yet, or it doesn't answer.
            Err(e) if ![ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_SERVICE_REQUEST_TIMEOUT].iter().any(|c| is(&e, *c)) => return Err(format!("services: {e}")),
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

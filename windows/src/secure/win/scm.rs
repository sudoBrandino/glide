//! Being a Windows service: start, stop, and what Windows announces about sessions.

use super::{log, wide, Result};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use windows::core::PWSTR;
use windows::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR};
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

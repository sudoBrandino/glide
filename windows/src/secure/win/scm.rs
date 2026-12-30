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
use crate::secure::rights::{self, Rights};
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
        dwWaitHint: if state == SERVICE_STOP_PENDING { 8000 } else { 0 },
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

/// Both services together have this long to stop. The helper needs up to 1.5 s of it, and locking up to 4 s.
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

fn manager() -> Result<Open> {
    // SAFETY: no names: this PC, and its one database. `Open` closes the handle.
    unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }.map(Open).map_err(|e| format!("services: {e}"))
}

/// To turn them on or off, which only an administrator can.
const CHANGE: u32 = SERVICE_QUERY_CONFIG | SERVICE_CHANGE_CONFIG | SERVICE_START | SERVICE_STOP;

fn open(manager: &Open, name: &str, rights: u32) -> Result<Open> {
    let wname = wide(name);
    // SAFETY: the name ends with 0 and outlives the call.
    unsafe { OpenServiceW(manager.0, PCWSTR(wname.as_ptr()), rights) }.map(Open).map_err(|e| format!("{name}: {e}"))
}

/// How long Windows waits before it starts a service again that crashed or ended with an error, each time in a row. The last one
/// goes on. In ms.
const AGAIN: [u32; 6] = [1000, 1000, 1000, 1000, 1000, 30_000];
/// After so long without an error it counts from the start. In seconds.
const CALM: u32 = 60;

/// Windows starts both again when they crash or end with an error: after a second, and from the sixth time in a row on
/// after half a minute. Otherwise a list that can't be read, for example, would fill Windows' log for ever. A minute without
/// an error, and it counts from the start. Checked by set-up and by the service whenever it starts. It is set
/// only if it differs, so that a start can't make Windows count from the start.
pub fn start_again() -> Result<()> {
    let m = manager()?;
    each([MAIN, BROKER], |name| {
        // Without the right to start it, Windows refuses this.
        let s = open(&m, name, SERVICE_QUERY_CONFIG | SERVICE_CHANGE_CONFIG | SERVICE_START)?;
        let why = |e| format!("{name}: {e}");
        if starts_again(&s).map_err(why)? {
            return Ok(());
        }
        let mut again = AGAIN.map(|ms| SC_ACTION { Type: SC_ACTION_RESTART, Delay: ms });
        let how = SERVICE_FAILURE_ACTIONSW { dwResetPeriod: CALM, cActions: again.len() as u32, lpsaActions: again.as_mut_ptr(), ..Default::default() };
        // SAFETY: a valid handle; the structure and what it points to outlive the call.
        unsafe { ChangeServiceConfig2W(s.0, SERVICE_CONFIG_FAILURE_ACTIONS, Some((&raw const how).cast())) }.map_err(why)?;
        // Not only after a crash.
        let errors = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: true.into() };
        // SAFETY: the same.
        unsafe { ChangeServiceConfig2W(s.0, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, Some((&raw const errors).cast())) }.map_err(why)
    })
}

/// Whether Windows starts it again as `start_again` wants it.
fn starts_again(s: &Open) -> windows::core::Result<bool> {
    let (actions, errors) = (ask(s, SERVICE_CONFIG_FAILURE_ACTIONS)?, ask(s, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG)?);
    // SAFETY: each buffer begins with its structure. The list is in the same buffer and as long as the structure says, or null.
    unsafe {
        let how = &*actions.as_ptr().cast::<SERVICE_FAILURE_ACTIONSW>();
        let list = if how.lpsaActions.is_null() { &[] } else { std::slice::from_raw_parts(how.lpsaActions, how.cActions as usize) };
        let same = how.dwResetPeriod == CALM && list.len() == AGAIN.len() && list.iter().zip(AGAIN).all(|(a, ms)| a.Type == SC_ACTION_RESTART && a.Delay == ms);
        Ok(same && (*errors.as_ptr().cast::<SERVICE_FAILURE_ACTIONS_FLAG>()).fFailureActionsOnNonCrashFailures.as_bool())
    }
}

/// For all of them, also after one has failed. All that went wrong.
fn each<T>(all: impl IntoIterator<Item = T>, what: impl FnMut(T) -> Result<()>) -> Result<()> {
    let wrong: Vec<String> = all.into_iter().map(what).filter_map(Result::err).collect();
    if wrong.is_empty() { Ok(()) } else { Err(wrong.join("; ")) }
}

/// Gives both services the limits back that they have from the installer, if they lost them (`secure::rights`). For the next
/// process of each: Windows gives a process its rights when it starts.
pub fn limit() -> Result<()> {
    let m = manager()?;
    each([(MAIN, rights::service()), (BROKER, rights::broker())], |(name, want)| {
        let s = open(&m, name, SERVICE_QUERY_CONFIG | SERVICE_CHANGE_CONFIG)?;
        let why = |e| format!("{name}: {e}");
        if limits(&s).map_err(why)?.same(&want) {
            return Ok(());
        }
        let sid = SERVICE_SID_INFO { dwServiceSidType: want.sid };
        let mut list = want.list();
        let privileges = SERVICE_REQUIRED_PRIVILEGES_INFOW { pmszRequiredPrivileges: PWSTR(list.as_mut_ptr()) };
        // SAFETY: a valid handle; the structures and the list outlive the calls.
        unsafe {
            ChangeServiceConfig2W(s.0, SERVICE_CONFIG_SERVICE_SID_INFO, Some((&raw const sid).cast())).map_err(why)?;
            ChangeServiceConfig2W(s.0, SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO, Some((&raw const privileges).cast())).map_err(why)
        }
    })
}

/// For the broker, which can only look: whether the service has done both for it, so that its next process is limited and there
/// will be one.
pub fn broker_is_set() -> Result<bool> {
    let s = open(&manager()?, BROKER, SERVICE_QUERY_CONFIG)?;
    let why = |e| format!("{BROKER}: {e}");
    Ok(limits(&s).map_err(why)?.same(&rights::broker()) && starts_again(&s).map_err(why)?)
}

/// One part of a service's entry. It begins with the structure for `what`.
fn ask(s: &Open, what: SERVICE_CONFIG) -> windows::core::Result<Vec<u64>> {
    // Windows' own limit for the answer. u64 for the alignment.
    let (mut buf, mut len) = (vec![0u64; 1024], 0);
    // SAFETY: the bytes of the buffer, which has no other user meanwhile.
    let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), 8192) };
    // SAFETY: a valid handle, and a buffer that knows its size.
    unsafe { QueryServiceConfig2W(s.0, what, Some(bytes), &mut len) }.map(|_| buf)
}

fn limits(s: &Open) -> windows::core::Result<Rights> {
    let (sid, privileges) = (ask(s, SERVICE_CONFIG_SERVICE_SID_INFO)?, ask(s, SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO)?);
    let mut names = vec![];
    // SAFETY: each buffer begins with its structure. The list is in the same buffer, or null; each name in it ends with 0,
    // and the list with an empty one.
    unsafe {
        let mut at = (*privileges.as_ptr().cast::<SERVICE_REQUIRED_PRIVILEGES_INFOW>()).pmszRequiredPrivileges;
        while !at.is_null() && *at.0 != 0 {
            names.push(String::from_utf16_lossy(at.as_wide()));
            at = PWSTR(at.0.add(at.as_wide().len() + 1));
        }
        Ok(Rights { sid: (*sid.as_ptr().cast::<SERVICE_SID_INFO>()).dwServiceSidType, privileges: names })
    }
}

/// Both services, the one that the broker needs first.
fn both(rights: u32) -> Result<[Open; 2]> {
    let m = manager()?;
    Ok([open(&m, MAIN, rights)?, open(&m, BROKER, rights)?])
}

fn change(s: &Open, how: SERVICE_START_TYPE) -> Result<()> {
    // SAFETY: nothing but the start type changes.
    unsafe { ChangeServiceConfigW(s.0, ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE), how, SERVICE_ERROR(SERVICE_NO_CHANGE), None, None, None, None, None, None, None) }.map_err(|e| format!("services: {e}"))
}

fn automatic(s: &Open) -> Result<bool> {
    // Windows' own limit for the answer. u64 for the alignment.
    let (mut buf, mut len) = (vec![0u64; 1024], 0);
    // SAFETY: the buffer has the size that is passed, and begins with the structure afterwards.
    unsafe {
        let c = buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        QueryServiceConfigW(s.0, Some(c), 8192, &mut len).map_err(|e| format!("services: {e}"))?;
        Ok((*c).dwStartType == SERVICE_AUTO_START)
    }
}

/// Nobody has been allowed. They are disabled then, as the installer leaves them, or a set-up that was interrupted has left
/// them running. Everybody may ask that.
pub fn are_off() -> Result<bool> {
    let [a, b] = both(SERVICE_QUERY_CONFIG)?;
    Ok(!automatic(&a)? || !automatic(&b)?)
}

/// For set-up. If they were off, they still don't start with Windows: whatever interrupts set-up, that stays so.
pub fn start_both(off: bool) -> Result<()> {
    let both = both(CHANGE)?;
    if off {
        for s in &both {
            change(s, SERVICE_DEMAND_START)?;
        }
    }
    // Arm both before either process can fail, even on the very first start. Also repairs
    // recovery lost while the services were running (StartService won't run their code again).
    start_again()?;
    for s in &both {
        // SAFETY: a valid handle.
        match unsafe { StartServiceW(s.0, None) } {
            Err(e) if !is(&e, ERROR_SERVICE_ALREADY_RUNNING) => return Err(format!("services: {e}")),
            _ => {}
        }
    }
    Ok(())
}

/// Somebody is allowed: from now on they start with Windows.
pub fn keep_on() -> Result<()> {
    both(CHANGE)?.iter().try_for_each(|s| change(s, SERVICE_AUTO_START))
}

/// `turn_off`, unless somebody is allowed by now. `were_off`: they were off before set-up. Then they also go off if Windows
/// doesn't say. If not, somebody who was allowed before would lose access.
pub fn turn_off_unused(were_off: bool) -> Result<Option<&'static str>> {
    let off = are_off().or_else(|e| if were_off { Ok(true) } else { Err(e) })?;
    if off { turn_off() } else { Ok(None) }
}

/// As the installer left them. It returns once both have stopped, or gives up and says which one still runs.
pub fn turn_off() -> Result<Option<&'static str>> {
    let m = manager()?;
    let mut problems = vec![];
    // Both first, and each for itself: whatever happens then, neither of them starts with Windows again.
    let each = [MAIN, BROKER].map(|name| {
        let s = open(&m, name, CHANGE).inspect(|s| {
            if let Err(e) = change(s, SERVICE_DISABLED) {
                problems.push(format!("{name}: {e}"));
            }
        });
        s.map_err(|e| problems.push(e)).ok()
    });
    // On a thread of its own: Windows waits up to 30 s for a service that doesn't answer. The broker needs the other one,
    // so it has to go first.
    let (tx, rx) = std::sync::mpsc::channel();
    let until = Instant::now() + STOPS;
    std::thread::spawn(move || each.iter().rev().all(|s| tx.send(s.as_ref().map_or(Err(String::new()), |s| stop(s, until))).is_ok()));
    let mut runs = None;
    for name in [BROKER, MAIN] {
        let end = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
        if let Ok(Err(e)) = &end {
            if !e.is_empty() {
                problems.push(format!("{name}: {e}"));
            }
        }
        if !matches!(end, Ok(Ok(()))) {
            runs = runs.or(Some(name));
        }
    }
    match (runs, problems.join("; ")) {
        (None, e) if !e.is_empty() => Err(e),
        (runs, e) => {
            if !e.is_empty() {
                log(BROKER, &format!("Set-up: {e}"));
            }
            Ok(runs)
        }
    }
}

/// Until it has stopped. Not after `until`: another set-up can have started it again by then.
fn stop(s: &Open, until: Instant) -> Result<()> {
    while Instant::now() < until {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: a valid handle and out pointer.
        match unsafe { ControlService(s.0, SERVICE_CONTROL_STOP, &mut status) } {
            Err(e) if is(&e, ERROR_SERVICE_NOT_ACTIVE) => return Ok(()),
            // It is starting or stopping, the one that needs it hasn't stopped yet, or it doesn't answer.
            Err(e) if ![ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_SERVICE_REQUEST_TIMEOUT].iter().any(|c| is(&e, *c)) => return Err(format!("services: {e}")),
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    // Whoever waits for it has given up.
    Err(String::new())
}

//! The services of secure screens on Windows (docs/design/SECURE_DESKTOP.md): what `glide-secure.exe`
//! runs. The rules are in the modules above this one; here are the pipes, files and questions to
//! Windows. `GlideSecure` runs as SYSTEM, `GlideSecureBroker` as its own account without privileges.

pub mod agent;
pub mod broker;
mod encode;
mod files;
mod hands;
mod helper;
pub mod io;
mod key;
mod letters;
mod lib;
/// Public for the test program, which measures what it says.
pub mod line;
mod program;
mod scm;
pub mod service;
pub mod settings;
/// Public for the test program, which takes the place of the one that presses the key.
pub mod start;
mod window;
mod wts;

use crate::secure::service::UntilItWorks;
use windows::core::{Error, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};

pub const SERVICE: &str = "GlideSecure";
pub const BROKER: &str = "GlideSecureBroker";
/// The service's own event log.
const LOG: &str = "Glide Secure";
/// The accounts of the two sides as SIDs. Windows makes a service's from its name (`sc showsid`, checked
/// in CI).
pub const SYSTEM_SID: &str = "S-1-5-18";
pub const BROKER_SID: &str = "S-1-5-80-3393030058-3183954665-2114228310-3795664430-1133536673";
/// Beside SYSTEM, only this service's own token has it. The helper's doesn't.
pub const SERVICE_SID: &str = "S-1-5-80-3726564568-583041103-302910595-1673256545-865338083";
/// For the user's programs: with a number from 1 to `pipe_a::PLACES` behind it, one for each session. `agent::ask`
/// finds its own.
pub const PIPE_A: &str = r"\\.\pipe\GlideSecureBroker";
pub const PIPE_B: &str = r"\\.\pipe\GlideSecureService";
/// For the set-up window.
pub const PIPE_C: &str = r"\\.\pipe\GlideSecureSetup";

/// Everything a client of our pipes needs: read, write, and read the owner. Not the right to create
/// another instance of the pipe, which `GENERIC_WRITE` in an access list includes.
pub const PIPE_CLIENT: u32 = 0x0012_019B;

type Result<T> = std::result::Result<T, String>;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn is(e: &Error, code: WIN32_ERROR) -> bool {
    e.code() == code.to_hresult()
}

fn ok(e: WIN32_ERROR) -> windows::core::Result<()> {
    if e == ERROR_SUCCESS { Ok(()) } else { Err(e.into()) }
}

/// With Windows' own reason.
fn failed(what: &str) -> String {
    format!("{what}: {}", Error::from_thread())
}

/// For the age of what the service saw: both services have this clock, and it goes on while the PC sleeps.
fn tick() -> crate::secure::pipe_b::Tick {
    // SAFETY: no arguments.
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

/// A line in Windows' event log, under the service's name: something went wrong. Never a code, a key or what someone
/// typed. Which log it is stands in the registry: for the broker the common one (Application), for the service one of
/// its own, where Windows lets nobody else write or read, but administrators.
pub fn log(service: &str, text: &str) {
    write_log(service, text, windows::Win32::System::EventLog::EVENTLOG_WARNING_TYPE);
}

/// The same for what an allowed computer did.
fn record(service: &str, text: &str) {
    write_log(service, text, windows::Win32::System::EventLog::EVENTLOG_INFORMATION_TYPE);
}

/// Who may use the service's own log: SYSTEM, and administrators read and clear it. It says who was there and when.
const LOG_ACCESS: &str = "O:BAG:SYD:P(A;;0xf0007;;;SY)(A;;0x5;;;BA)";
/// In bytes. With Windows' own 512 KB or 1 MB, somebody could push old lines out by connecting again and again.
const LOG_SIZE: u64 = 16 << 20;

/// Whether the service's own log is closed to everybody else. Set once: the installer writes the same into the registry, but
/// Windows doesn't look at it any more once it has noticed the log. If it doesn't work, because Windows' own service for it isn't
/// ready, for example, the lines after that try again.
fn log_is_closed() -> bool {
    use std::sync::{Mutex, PoisonError};
    // And whether the common log says that it didn't work.
    static STATE: Mutex<(UntilItWorks, bool)> = Mutex::new((UntilItWorks::new(), false));
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let (closed, said) = &mut *state;
    closed.done(std::time::Instant::now(), || {
        let done = close_log();
        if let (Err(e), false) = (&done, *said) {
            let text = format!("The event log of {SERVICE} couldn't be closed to other users, so nothing is written there until it can be: {e}");
            *said = write_log(BROKER, &text, windows::Win32::System::EventLog::EVENTLOG_WARNING_TYPE);
        }
        done.is_ok()
    })
}

fn close_log() -> windows::core::Result<()> {
    use windows::Win32::System::EventLog::*;
    let (name, access) = (wide(LOG), wide(LOG_ACCESS));
    let access = EVT_VARIANT { Anonymous: EVT_VARIANT_0 { StringVal: PCWSTR(access.as_ptr()) }, Count: 0, Type: EvtVarTypeString.0 as u32 };
    let size = EVT_VARIANT { Anonymous: EVT_VARIANT_0 { UInt64Val: LOG_SIZE }, Count: 0, Type: EvtVarTypeUInt64.0 as u32 };
    // SAFETY: the name and both values outlive the calls; the handle is closed after its use.
    unsafe {
        let log = EvtOpenChannelConfig(None, PCWSTR(name.as_ptr()), 0)?;
        let done = EvtSetChannelConfigProperty(log, EvtChannelConfigAccess, 0, &access)
            .and_then(|()| EvtSetChannelConfigProperty(log, EvtChannelLoggingConfigMaxSize, 0, &size))
            .and_then(|()| EvtSaveChannelConfig(log, 0));
        let _ = EvtClose(log);
        done
    }
}

/// Whether it is there now.
fn write_log(service: &str, text: &str, kind: windows::Win32::System::EventLog::REPORT_EVENT_TYPE) -> bool {
    if service == SERVICE && !log_is_closed() {
        return false;
    }
    use windows::Win32::System::EventLog::{DeregisterEventSource, RegisterEventSourceW, ReportEventW};
    let (name, text) = (wide(service), wide(text));
    // SAFETY: both strings end with 0 and outlive the calls; the handle is closed after its use.
    unsafe {
        let Ok(h) = RegisterEventSourceW(PCWSTR::null(), PCWSTR(name.as_ptr())) else { return false };
        let done = ReportEventW(h, kind, 0, 1, None, 0, Some(&[PCWSTR(text.as_ptr())]), None);
        let _ = DeregisterEventSource(h);
        done.is_ok()
    }
}

/// What someone types mustn't get into a report about a crash, which Windows can send to Microsoft or keep in a folder.
/// `wipe` clears the heap; what is in use at that moment is there all the same.
pub fn no_reports() {
    use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SetUnhandledExceptionFilter, EXCEPTION_POINTERS, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX};
    use windows::Win32::System::ErrorReporting::{WerSetFlags, WER_FAULT_REPORTING_FLAG_NOHEAP};
    use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    unsafe extern "system" fn end(_: *const EXCEPTION_POINTERS) -> i32 {
        // Before Windows asks anybody to look at it. The service manager starts it again.
        // SAFETY: no pointers.
        let _ = unsafe { TerminateProcess(GetCurrentProcess(), 0xC000_0005) };
        1
    }
    // SAFETY: no pointers but the function, which is always there.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
        SetUnhandledExceptionFilter(Some(end));
        // For the ends that don't come by there. The installer keeps the program out of the reports altogether.
        let _ = WerSetFlags(WER_FAULT_REPORTING_FLAG_NOHEAP);
    }
}

/// `glide-secure.exe`: Windows starts it, once for each service, and the service starts it in the user's session. The
/// settings start it for the set-up window.
pub fn main() -> std::process::ExitCode {
    use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // SAFETY: no pointers. Before anything else can load a library.
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_err() {
        return 3.into();
    }
    no_reports();
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    // A handle from the service, which passes its number.
    let handle = |n: &str| n.parse::<usize>().ok().filter(|n| *n != 0).map(|n| windows::Win32::Foundation::HANDLE(n as *mut _));
    let started = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--service"] => scm::start(SERVICE, service::run).map_err(|e| e.to_string()),
        ["--broker"] => scm::start(BROKER, broker::run).map_err(|e| e.to_string()),
        ["--helper", pipe, memory] => match (handle(pipe), handle(memory)) {
            (Some(p), Some(m)) => helper::run(p, m),
            _ => return 2.into(),
        },
        ["--key"] => key::run(),
        ["--lock"] => key::lock(),
        ["--setup"] => match window::run() {
            Ok(code) => return code.into(),
            Err(e) => Err(e),
        },
        ["--setup-window"] => match window::show() {
            Ok(allowed) => return if allowed { window::ALLOWED } else { window::NOT_ALLOWED }.into(),
            Err(e) => Err(e),
        },
        _ => return 2.into(),
    };
    match started {
        Ok(()) => 0.into(),
        Err(e) => {
            // The services have told theirs themselves. An administrator may not write to the service's own log, so set-up
            // uses the common one.
            if args[0].starts_with("--setup") {
                log(BROKER, &format!("Set-up: {e}"));
            }
            1.into()
        }
    }
}

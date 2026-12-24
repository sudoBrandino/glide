//! The services of secure screens on Windows (docs/design/SECURE_DESKTOP.md): what `glide-secure.exe`
//! runs. The rules are in the modules above this one; here are the pipes, files and questions to
//! Windows. `GlideSecure` runs as SYSTEM, `GlideSecureBroker` as its own account without privileges.

pub mod broker;
mod encode;
mod files;
mod helper;
pub mod io;
mod key;
mod lib;
mod program;
mod scm;
pub mod service;
/// Public for the test program, which takes the place of the one that presses the key.
pub mod start;
mod wts;

use windows::core::{Error, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};

pub const SERVICE: &str = "GlideSecure";
pub const BROKER: &str = "GlideSecureBroker";
/// The accounts of the two sides as SIDs. Windows makes a service's from its name (`sc showsid`, checked
/// in CI).
pub const SYSTEM_SID: &str = "S-1-5-18";
pub const BROKER_SID: &str = "S-1-5-80-3393030058-3183954665-2114228310-3795664430-1133536673";
/// Beside SYSTEM, only this service's own token has it. The helper's doesn't.
pub const SERVICE_SID: &str = "S-1-5-80-3726564568-583041103-302910595-1673256545-865338083";
/// For the user's programs: with a number from 1 to `pipe_a::PLACES` behind it, one for each session. `io::find`
/// knows which. And for the broker.
pub const PIPE_A: &str = r"\\.\pipe\GlideSecureBroker";
pub const PIPE_B: &str = r"\\.\pipe\GlideSecureService";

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

/// For the age of what the service saw: both services have this clock, and it goes on while the PC sleeps.
fn tick() -> crate::secure::pipe_b::Tick {
    // SAFETY: no arguments.
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

/// A line in Windows' event log (Application), under the service's name. Never a code, a key or what
/// someone typed.
pub fn log(service: &str, text: &str) {
    use windows::Win32::System::EventLog::{DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_WARNING_TYPE};
    let (name, text) = (wide(service), wide(text));
    // SAFETY: both strings end with 0 and outlive the calls; the handle is closed after its use.
    unsafe {
        if let Ok(h) = RegisterEventSourceW(PCWSTR::null(), PCWSTR(name.as_ptr())) {
            let _ = ReportEventW(h, EVENTLOG_WARNING_TYPE, 0, 1, None, 0, Some(&[PCWSTR(text.as_ptr())]), None);
            let _ = DeregisterEventSource(h);
        }
    }
}

/// `glide-secure.exe`: Windows starts it, once for each service, and the service starts it in the user's session.
pub fn main() -> std::process::ExitCode {
    use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // SAFETY: no pointers. Before anything else can load a library.
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_err() {
        return 3.into();
    }
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    // A handle from the service, which passes its number.
    let handle = |n: &str| n.parse::<usize>().ok().filter(|n| *n != 0).map(|n| windows::Win32::Foundation::HANDLE(n as *mut _));
    let started = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--service"] => scm::start(SERVICE, service::run).map_err(|e| e.to_string()),
        ["--broker"] => scm::start(BROKER, broker::run).map_err(|e| e.to_string()),
        ["--helper", pipe, memory] => match (handle(pipe), handle(memory)) {
            (Some(p), Some(m)) => helper::run(p, m).inspect_err(|e| log(SERVICE, &format!("The helper stopped: {e}"))),
            _ => return 2.into(),
        },
        ["--key"] => key::run(),
        _ => return 2.into(),
    };
    if started.is_ok() { 0 } else { 1 }.into()
}

//! Last-chance diagnostics for GUI logs only. A fault can happen inside the logger, with
//! its mutex or stderr locked. Use the already open append handle and a small stack buffer.

use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::OnceLock;
use windows::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, HANDLE};
use windows::Win32::Storage::FileSystem::WriteFile;
use windows::Win32::System::Diagnostics::Debug::{
    SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER,
};
use windows::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_IMAGE};
use windows::Win32::System::SystemInformation::GetSystemTime;
use windows::Win32::System::Threading::GetCurrentThreadId;

static FILE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static PREVIOUS: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();

/// As for stderr, a handle replaced during rotation stays valid for the rest of the process.
pub(super) fn set_file(handle: *mut c_void) {
    FILE.store(handle, Ordering::Release);
}

pub(super) fn install() {
    let _ = VERSION.set(crate::version::display());
    std::panic::set_hook(Box::new(|info| {
        // Panics can be caught. Don't claim the process died, or print arbitrary payloads
        // (including assertion operands) or the build machine's directory names.
        let thread = std::thread::current();
        let name = thread.name().filter(|n| {
            *n == "main" || (n.starts_with("glide-") && n.len() <= 64 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        }).unwrap_or("unnamed");
        let kind = match info.payload_as_str().unwrap_or_default() {
            s if s.starts_with("index out of bounds") => "index out of bounds",
            s if s.starts_with("called `Option::unwrap()`") => "unwrapped None",
            s if s.starts_with("called `Result::unwrap()`") => "unwrapped an error",
            s if s.starts_with("assertion") => "assertion failed",
            _ => "message omitted",
        };
        if let Some(loc) = info.location() {
            let file = loc.file().rsplit(['/', '\\']).next().unwrap_or("?");
            record(format_args!("Rust panic on {name} at {file}:{}:{} ({kind})", loc.line(), loc.column()));
        } else {
            record(format_args!("Rust panic on {name} ({kind})"));
        }
    }));
    // SAFETY: installed once, after redirecting stderr. The callback lives for the process.
    let _ = PREVIOUS.set(unsafe { SetUnhandledExceptionFilter(Some(exception)) });
}

fn record(message: std::fmt::Arguments<'_>) {
    let mut buf = [0u8; 512];
    let mut out = std::io::Cursor::new(&mut buf[..]);
    // SAFETY: neither call takes pointers.
    let (t, tid) = unsafe { (GetSystemTime(), GetCurrentThreadId()) };
    let version = VERSION.get().map_or("?", String::as_str);
    let _ = write!(
        out, "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z [pid={} tid={tid}] Glide {version}: {message}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds, std::process::id(),
    );
    let end = (out.position() as usize).min(buf.len() - 1);
    buf[end] = b'\n';
    let line = &buf[..=end];
    let mut written = 0;
    // SAFETY: set_file publishes only live synchronous file handles. Both buffers outlive the call.
    unsafe {
        let _ = WriteFile(HANDLE(FILE.load(Ordering::Acquire)), Some(line), Some(&mut written), None);
    }
}

/// No symbol lookup or module enumeration on the faulting thread. Only record an instruction
/// offset within an image, never an absolute address or the data the instruction accessed.
fn image_base(address: *const c_void) -> Option<usize> {
    let mut m = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: VirtualQuery inspects the mapping, without dereferencing the fault address.
    let n = unsafe { VirtualQuery(Some(address), &mut m, std::mem::size_of_val(&m)) };
    if n == 0 || m.Type != MEM_IMAGE {
        return None;
    }
    Some(m.AllocationBase as usize)
}

unsafe extern "system" fn exception(info: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows supplies the exception pointers for the duration of the call.
    if let Some(r) = unsafe { info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) } {
        let code = r.ExceptionCode.0 as u32;
        let name = if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION && r.NumberParameters > 0 {
            match r.ExceptionInformation[0] {
                0 => "read access violation",
                1 => "write access violation",
                8 => "execute access violation",
                _ => super::exception_name(code),
            }
        } else {
            super::exception_name(code)
        };
        if let Some(base) = image_base(r.ExceptionAddress) {
            let image = if image_base(exception as *const c_void) == Some(base) { "Glide" } else { "other module" };
            let offset = (r.ExceptionAddress as usize).saturating_sub(base);
            record(format_args!("unhandled exception: {name} (0x{code:08X}), {image}+0x{offset:X}"));
        } else {
            record(format_args!("unhandled exception: {name} (0x{code:08X})"));
        }
    }
    // Leave crash handling to the previous filter and Windows as before.
    match PREVIOUS.get() {
        // SAFETY: Windows returned this process's previous callback. Its arguments are unchanged.
        Some(Some(previous)) => unsafe { previous(info) },
        _ => EXCEPTION_CONTINUE_SEARCH,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer_log;
    use std::process::{Command, Stdio};
    use windows::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;

    // Keep process-wide hooks and stderr changes out of the test runner.
    #[test]
    fn gui_and_redirected_logs() {
        const MODE: &str = "GLIDE_TEST_LOG_CHILD";
        if let Ok(mode) = std::env::var(MODE) {
            unsafe extern "system" fn previous(_: *const EXCEPTION_POINTERS) -> i32 {
                42
            }
            unsafe { SetUnhandledExceptionFilter(Some(previous)) };
            viewer_log::start_as("host.log", "test host");
            if mode == "pipe" {
                crate::viewer_log!("redirected");
                return;
            }
            // Trigger rotation, then simulate both faults while the ordinary log is locked.
            crate::host::log(&"x".repeat(viewer_log::LIMIT as usize));
            crate::host::log("after rotation");
            let _guard = viewer_log::LOG.lock().unwrap();
            assert!(std::panic::catch_unwind(|| panic!("private payload")).is_err());
            let mut r = EXCEPTION_RECORD {
                ExceptionCode: EXCEPTION_ACCESS_VIOLATION,
                ExceptionAddress: previous as *mut c_void,
                NumberParameters: 2,
                ..Default::default()
            };
            let info = EXCEPTION_POINTERS { ExceptionRecord: &mut r, ..Default::default() };
            // SAFETY: the record is live, and only our stub receives it after the logger.
            assert_eq!(unsafe { exception(&info) }, 42);
            return;
        }

        let root = std::env::temp_dir().join(format!("glide-crash-log-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dir = root.join("Glide");
        let run = |mode: &str, stderr: Stdio| {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "viewer_log::crash::tests::gui_and_redirected_logs", "--nocapture"])
                .env(MODE, mode).env("LOCALAPPDATA", &root).stderr(stderr).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            output.stderr
        };
        assert_eq!(run("pipe", Stdio::piped()), b"redirected\n");
        assert!(!dir.exists());
        run("gui", Stdio::null());
        let text = std::fs::read_to_string(dir.join("host.log")).unwrap();
        assert!(std::fs::read_to_string(dir.join("host.log.1")).unwrap().contains("test host"));
        for part in ["Z [pid=", "after rotation", "tid=", "Rust panic", "crash.rs:", "read access violation (0xC0000005)", "Glide+0x"] {
            assert!(text.contains(part), "{text}");
        }
        assert!(!text.contains("private payload"));
        std::fs::remove_dir_all(root).unwrap();
    }
}

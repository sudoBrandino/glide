//! Diagnostics for GUI launches. The exes are GUI-subsystem programs: started from Explorer, the
//! Start menu or at sign-in they have no console, so stderr would go nowhere. There, stderr is
//! pointed at a file in `%LOCALAPPDATA%\Glide` (app, viewer, host or update). This also catches
//! plain `eprintln!` calls. The panic and exception hooks write straight to the same file.
//! `viewer_log!` and `host::log` add a timestamp and process ID and rotate: past `LIMIT` viewer.log becomes
//! `viewer.log.1` (replacing the previous one) and a fresh file starts.
//!
//! Launched from a terminal (attached to its console, `win::console::attach_parent`), or with
//! stderr redirected by the caller (tests, SSH), nothing changes.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod crash;

/// Rotate once the log passes this size.
pub const LIMIT: u64 = 2 * 1024 * 1024;
#[cfg(any(windows, test))]
const NAME: &str = "viewer.log";
#[cfg(test)]
const PREVIOUS: &str = "viewer.log.1";

/// The open log, if stderr points at it.
struct Log {
    dir: PathBuf,
    /// The file name in `dir` (`viewer.log`, `host.log`); the previous one adds `.1`.
    name: &'static str,
    file: File,
}

static LOG: std::sync::Mutex<Option<Log>> = std::sync::Mutex::new(None);

/// Open `dir\name` (`viewer.log`) for appending, first moving an oversized one to `name.1`.
fn open(dir: &Path, name: &str, limit: u64) -> io::Result<File> {
    std::fs::create_dir_all(dir)?;
    let current = dir.join(name);
    if std::fs::metadata(&current).is_ok_and(|m| m.len() >= limit) {
        // Another viewer may have just done the same; either way a fresh file follows.
        let _ = std::fs::rename(&current, dir.join(format!("{name}.1")));
    }
    // Append-only handles: concurrent viewers (a restart overlaps the old process) never
    // interleave within a write. std opens with FILE_SHARE_DELETE, so a rename works while open.
    File::options().create(true).append(true).open(current)
}

impl Log {
    /// Some(new file) when the current one is past `limit`. None when the rename failed (the
    /// reopened file is still past it): keep the current handle rather than swap (and leak) one
    /// per line; the next rotation attempt is at the next line.
    fn rotated(&self, limit: u64) -> Option<File> {
        if self.file.metadata().ok()?.len() < limit {
            return None;
        }
        let file = open(&self.dir, self.name, limit).ok()?;
        (file.metadata().ok()?.len() < limit).then_some(file)
    }
}

/// Point stderr at the log file when it would otherwise be lost (GUI launch). Call once, early.
#[cfg(windows)]
pub fn start() {
    start_as(NAME, &crate::version::banner());
}

/// [`start`] with another file name in `%LOCALAPPDATA%\Glide` and first line (glide-host).
#[cfg(windows)]
pub fn start_as(name: &'static str, banner: &str) {
    if !stderr_is_lost() {
        return;
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()) else { return };
    let dir = PathBuf::from(local).join("Glide");
    let Ok(file) = open(&dir, name, LIMIT) else { return };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if log.is_none() && set_stderr(&file) {
        *log = Some(Log { dir, name, file });
        drop(log);
        crash::install();
        write(format_args!("{banner} ({name}, {})", std::env::consts::ARCH));
    }
}

/// No usable stderr: no terminal to attach to, and no file or pipe from the caller (NUL counts as
/// none).
#[cfg(windows)]
fn stderr_is_lost() -> bool {
    use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
    !crate::win::console::handle_connected(unsafe { GetStdHandle(STD_ERROR_HANDLE) })
}

#[cfg(windows)]
fn set_stderr(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE};
    // std looks the handle up on every write, so eprintln! follows this.
    let handle = file.as_raw_handle();
    if unsafe { SetStdHandle(STD_ERROR_HANDLE, HANDLE(handle)) }.is_err() {
        return false;
    }
    crash::set_file(handle);
    true
}

/// `viewer_log!`: one line to stderr; with a timestamp, and rotation, when stderr is the log.
pub fn write(message: fmt::Arguments<'_>) {
    use std::io::Write;
    if !write_to_log(message) {
        let _ = writeln!(io::stderr(), "{message}");
    }
}

/// False if the caller should use its usual console format instead.
pub(crate) fn write_to_log(message: fmt::Arguments<'_>) -> bool {
    use std::io::Write;
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = log.as_mut() else { return false };
    if let Some(file) = l.rotated(LIMIT) {
        #[cfg(windows)]
        let switched = set_stderr(&file);
        #[cfg(not(windows))]
        let switched = true;
        // Never close the old handle: another thread may have fetched it for an eprintln! in
        // flight, and a closed handle value can be reused. One leaked handle per LIMIT bytes.
        if switched {
            std::mem::forget(std::mem::replace(&mut l.file, file));
        }
    }
    // Format first so two processes sharing viewer.log don't interleave parts of a line.
    let now = std::time::SystemTime::now();
    let utc = crate::config::rfc3339_utc(now);
    let ms = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_millis();
    let line = format!("{}.{ms:03}Z [pid={}] {message}\n", utc.trim_end_matches('Z'), std::process::id());
    let _ = l.file.write_all(line.as_bytes());
    true
}

#[cfg(any(windows, test))]
fn exception_name(code: u32) -> &'static str {
    match code {
        0x8000_0003 => "breakpoint",
        0xC000_0005 => "access violation",
        0xC000_001D => "illegal instruction",
        0xC000_0094 => "integer division by zero",
        0xC000_00FD => "stack overflow",
        0xC000_0135 => "DLL not found",
        0xC000_0139 => "entry point not found",
        0xC000_0374 => "heap corruption",
        0xC000_0409 => "fast fail",
        0xE06D_7363 => "C++ exception",
        _ => "Windows status",
    }
}

/// Windows gives Rust a signed i32 even for an exception. Keep all 32 bits for Event Viewer.
#[cfg(any(windows, test))]
pub(crate) fn exit_reason(code: Option<i32>) -> String {
    match code {
        Some(101) => "exit code 101 (possible Rust panic)".into(),
        Some(c) if c < 0 => format!("{} (0x{:08X})", exception_name(c as u32), c as u32),
        Some(c) => format!("exit code {c}"),
        None => "exit code unavailable".into(),
    }
}

#[macro_export]
macro_rules! viewer_log {
    ($($arg:tt)*) => { $crate::viewer_log::write(format_args!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn windows_exit_codes_keep_their_high_bits() {
        assert_eq!(exit_reason(Some(0xC000_0005u32 as i32)), "access violation (0xC0000005)");
        assert_eq!(exit_reason(Some(-1)), "Windows status (0xFFFFFFFF)");
        assert_eq!(exit_reason(Some(5)), "exit code 5");
        assert!(exit_reason(Some(101)).contains("panic"));
        assert_eq!(exit_reason(None), "exit code unavailable");
    }

    #[test]
    fn rotation_keeps_one_previous_log() {
        let dir = std::env::temp_dir().join(format!("glide-viewer-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut log = Log { dir: dir.clone(), name: NAME, file: open(&dir, NAME, 8).unwrap() };
        log.file.write_all(b"first\n").unwrap();
        assert!(log.rotated(8).is_none(), "under the limit");
        log.file.write_all(b"second\n").unwrap();
        log.file = log.rotated(8).expect("past the limit");
        log.file.write_all(b"third\n").unwrap();
        assert_eq!(std::fs::read(dir.join(NAME)).unwrap(), b"third\n");
        assert_eq!(std::fs::read(dir.join(PREVIOUS)).unwrap(), b"first\nsecond\n");
        // A later start with an oversized file rotates it too (replacing the older backup).
        log.file.write_all(b"fourth\n").unwrap();
        let _fresh = open(&dir, NAME, 8).unwrap();
        assert_eq!(std::fs::read(dir.join(PREVIOUS)).unwrap(), b"third\nfourth\n");
        assert_eq!(std::fs::read(dir.join(NAME)).unwrap(), b"");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

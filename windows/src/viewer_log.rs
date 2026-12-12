//! Diagnostics for GUI launches. A double-clicked or sign-in viewer owns (then detaches) its
//! console, so stderr would go nowhere: there, stderr is pointed at `%LOCALAPPDATA%\Glide\viewer.log`
//! (`host.log` for glide-host, [`start_as`]) instead, which catches every `eprintln!` (and panic messages) without touching call sites.
//! `viewer_log!` adds a timestamp and keeps the file bounded: past `LIMIT` it becomes
//! `viewer.log.1` (replacing the previous one) and a fresh file starts.
//!
//! Launched from a terminal, or with stderr redirected by the caller (tests, SSH), nothing changes.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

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
        write(format_args!("{banner}"));
    }
}

/// After `FreeConsole`: make sure stderr still points at the log.
#[cfg(windows)]
pub fn reassert() {
    if let Some(log) = LOG.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        set_stderr(&log.file);
    }
}

/// No usable stderr, or a console that only this process uses (it gets detached for the GUI).
#[cfg(windows)]
fn stderr_is_lost() -> bool {
    use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_CHAR};
    use windows::Win32::System::Console::{GetConsoleProcessList, GetStdHandle, STD_ERROR_HANDLE};
    unsafe {
        let Ok(h) = GetStdHandle(STD_ERROR_HANDLE) else { return true };
        if h.is_invalid() || h.0.is_null() {
            return true;
        }
        if GetFileType(h) != FILE_TYPE_CHAR {
            return false; // the caller redirected stderr to a file or pipe: keep it
        }
        let mut pids = [0u32; 4];
        GetConsoleProcessList(&mut pids) == 1
    }
}

#[cfg(windows)]
fn set_stderr(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE};
    // std looks the handle up on every write, so eprintln! follows this.
    unsafe { SetStdHandle(STD_ERROR_HANDLE, HANDLE(file.as_raw_handle())).is_ok() }
}

/// `viewer_log!`: one line to stderr; with a timestamp, and rotation, when stderr is the log.
pub fn write(message: fmt::Arguments<'_>) {
    use std::io::Write;
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = log.as_mut() else {
        drop(log);
        let _ = writeln!(io::stderr(), "{message}");
        return;
    };
    if let Some(file) = l.rotated(LIMIT) {
        #[cfg(windows)]
        if !set_stderr(&file) {
            return;
        }
        // Never close the old handle: another thread may have fetched it for an eprintln! in
        // flight, and a closed handle value can be reused. One leaked handle per LIMIT bytes.
        std::mem::forget(std::mem::replace(&mut l.file, file));
    }
    let now = crate::config::rfc3339_utc(std::time::SystemTime::now());
    let _ = writeln!(io::stderr(), "{now} {message}");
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

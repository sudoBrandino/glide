//! Somebody stopped Glide at this computer, with the desktop's own button for that (GNOME's "Stop Screen
//! Sharing"). Viewers connect again by themselves, so nobody may, until somebody at this computer allows
//! it again (`glide host on`, or the button in the notification) or signs in again.
//!
//! A file in the runtime folder says so. It outlives the host, but not the computer's next start.

use super::socket::{folder, peer};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The file couldn't be written.
static UNWRITTEN: AtomicBool = AtomicBool::new(false);

fn file() -> Result<PathBuf, String> {
    folder().map(|d| d.join("stopped"))
}

pub fn is() -> bool {
    UNWRITTEN.load(Ordering::SeqCst) || file().is_ok_and(|f| f.try_exists().unwrap_or(true))
}

pub fn stop() {
    if let Err(e) = file().and_then(|f| write(&f, &desktop()).map_err(|e| format!("{}: {e}", f.display()))) {
        crate::host::log(&format!("only until the host ends: {e}"));
        UNWRITTEN.store(true, Ordering::SeqCst);
    }
}

/// It is stopped, and forgotten when this process ends.
pub fn only_here() -> bool {
    UNWRITTEN.load(Ordering::SeqCst)
}

/// True = it was stopped.
pub fn allow() -> bool {
    let removed = file().is_ok_and(|f| std::fs::remove_file(f).is_ok());
    UNWRITTEN.swap(false, Ordering::SeqCst) || removed
}

/// When the host starts: somebody has signed in since.
pub fn begin() {
    if file().is_ok_and(|f| is_old(&f, &desktop())) && allow() {
        crate::host::log("Glide was stopped at this computer. Somebody has signed in again since, so other computers can connect");
    }
}

fn write(file: &Path, desktop: &str) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(file)?.write_all(desktop.as_bytes())
}

/// In doubt it isn't.
fn is_old(file: &Path, desktop: &str) -> bool {
    std::fs::read_to_string(file).is_ok_and(|was| !was.is_empty() && !desktop.is_empty() && was != desktop)
}

/// Which start of the desktop this is: the process behind its socket, and when that began. Empty = unknown.
fn desktop() -> String {
    let find = || {
        let name = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY")?);
        let at = if name.is_absolute() { name } else { PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(name) };
        let pid = peer(&UnixStream::connect(at).ok()?).ok()?.pid;
        started(pid).map(|t| format!("{pid} {t}"))
    };
    find().unwrap_or_default()
}

fn started(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The second field is the program's name, which can contain anything. The time is the 22nd.
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_desktop_makes_it_old() {
        let d = std::env::temp_dir().join(format!("glide-stopped-{}", std::process::id()));
        let f = d.join("stopped");
        assert!(!is_old(&f, "1 2"), "there is none");
        write(&f, "1 2").unwrap();
        assert!(!is_old(&f, "1 2") && is_old(&f, "1 3"));
        assert!(!is_old(&f, ""), "can't be told");
        write(&f, "").unwrap();
        assert!(!is_old(&f, "1 2"));
        std::fs::remove_dir_all(&d).unwrap();
        assert!(started(std::process::id() as i32).is_some_and(|t| t > 0));
    }
}

//! Linux outside the host's desktop session (docs/design/LINUX.md): `glide host …`, the link between
//! Glide's processes, and the viewer's window.

#[cfg(feature = "linux-desktop")]
pub mod app;
#[cfg(feature = "linux-desktop")]
pub mod decode;
#[cfg(feature = "linux-desktop")]
pub mod frame;
#[cfg(feature = "linux-desktop")]
pub mod h264;
pub mod host_command;
pub mod nearby;
pub mod notify;
pub mod promised;
#[cfg(feature = "linux-desktop")]
pub(crate) mod pipe;
#[cfg(feature = "linux-desktop")]
pub(crate) mod sign;
pub mod replaced;
pub mod restart;
#[cfg(feature = "linux-desktop")]
pub mod session_link;
pub mod socket;
pub mod stopped;
#[cfg(feature = "linux-desktop")]
pub(crate) mod sources;
#[cfg(feature = "linux-desktop")]
pub mod viewer;

use std::ffi::OsStr;
use std::io::Read;
use std::os::fd::IntoRawFd;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};

/// Opens a folder, a file or a web page in the program the user has for it.
pub fn open(what: impl AsRef<OsStr>) -> Result<(), String> {
    let mut open = Command::new("xdg-open");
    let child = open.arg(what).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let mut child = child.map_err(|e| format!("xdg-open: {e}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Glide's own program, also after an update has replaced the file this process was started from.
pub fn program() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(s) if !exe.exists() => s.into(),
        _ => exe,
    })
}

/// Calls `f` when the process is asked to end (`systemctl stop`, Ctrl+C, the terminal closed),
/// instead of ending at once.
pub fn on_end(f: impl FnOnce() + Send + 'static) {
    on_signals(&[libc::SIGTERM, libc::SIGINT, libc::SIGHUP], f);
}

/// The end of a pipe that `caught` writes to.
static CAUGHT: AtomicI32 = AtomicI32::new(-1);

extern "C" fn caught(_: libc::c_int) {
    // SAFETY: a signal handler may call write, and errno is as before for what it interrupted.
    unsafe {
        let errno = libc::__errno_location();
        let before = *errno;
        libc::write(CAUGHT.load(Ordering::SeqCst), [0u8].as_ptr().cast(), 1);
        *errno = before;
    }
}

/// Catches the signals. It must not block them: every program that Glide starts would inherit that and
/// ignore them too, and `systemctl stop` would wait until the last notification is closed.
fn on_signals(signals: &[i32], f: impl FnOnce() + Send + 'static) {
    let (mut rx, tx) = std::io::pipe().expect("signal pipe");
    CAUGHT.store(tx.into_raw_fd(), Ordering::SeqCst);
    for &s in signals {
        let handler: extern "C" fn(libc::c_int) = caught;
        // SAFETY: a zeroed sigaction is valid, its mask is made empty, and `caught` only does what a handler may do.
        unsafe {
            let mut a: libc::sigaction = std::mem::zeroed();
            a.sa_sigaction = handler as libc::sighandler_t;
            a.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut a.sa_mask);
            libc::sigaction(s, &a, std::ptr::null_mut());
        }
    }
    let wait = move || {
        if rx.read_exact(&mut [0]).is_ok() {
            f();
        }
    };
    std::thread::Builder::new().name("glide-end".into()).spawn(wait).expect("signal thread");
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::time::Duration;

    #[test]
    fn a_program_that_glide_starts_can_still_be_ended() {
        let (tx, rx) = std::sync::mpsc::channel();
        super::on_signals(&[libc::SIGUSR2], move || tx.send(()).unwrap());
        let child = std::process::Command::new("sh").args(["-c", "kill -USR2 $$; exit 7"]).status().unwrap();
        assert_eq!(child.signal(), Some(libc::SIGUSR2), "{child}");
        assert!(rx.try_recv().is_err(), "that was not for Glide");
        // SAFETY: the signal is caught.
        unsafe { libc::raise(libc::SIGUSR2) };
        rx.recv_timeout(Duration::from_secs(20)).unwrap();
    }
}

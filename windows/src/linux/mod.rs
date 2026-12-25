//! Linux outside the host's desktop session (docs/design/LINUX.md): `glide host …`, the link between
//! Glide's processes, and the viewer's window.

#[cfg(feature = "linux-desktop")]
pub mod decode;
#[cfg(feature = "linux-desktop")]
pub mod frame;
pub mod host_command;
pub mod notify;
pub mod promised;
pub mod socket;
pub mod stopped;
#[cfg(feature = "linux-desktop")]
pub mod viewer;

use std::mem::MaybeUninit;

/// Calls `f` when the process is asked to end (`systemctl stop`, Ctrl+C, the terminal closed),
/// instead of ending at once. Call it before other threads start: they inherit the blocked signals.
pub fn on_end(f: impl FnOnce() + Send + 'static) {
    let mut set = MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes the set, the rest only reads it; the signals exist.
    let set = unsafe {
        libc::sigemptyset(set.as_mut_ptr());
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(set.as_mut_ptr(), s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), std::ptr::null_mut());
        set.assume_init()
    };
    let wait = move || {
        let mut got = 0;
        // SAFETY: an initialized set and a valid place for the signal's number.
        unsafe { libc::sigwait(&set, &mut got) };
        f();
    };
    std::thread::Builder::new().name("glide-end".into()).spawn(wait).expect("signal thread");
}

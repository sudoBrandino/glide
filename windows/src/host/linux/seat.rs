//! Whether this user's session is the one at the screen (after "switch user" it runs on unseen).
//! systemd-logind knows; its library is loaded at run time, so Glide also starts without it.

use std::ffi::{c_char, c_int};
use std::sync::OnceLock;

type SeatGetActive = unsafe extern "C" fn(seat: *const c_char, session: *mut *mut c_char, uid: *mut libc::uid_t) -> c_int;

fn seat_get_active() -> Option<SeatGetActive> {
    static F: OnceLock<Option<SeatGetActive>> = OnceLock::new();
    *F.get_or_init(|| {
        // SAFETY: a system library without load-time side effects; it stays loaded. The symbol has
        // the type sd-login(3) documents.
        unsafe {
            let lib = libc::dlopen(c"libsystemd.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let f = libc::dlsym(lib, c"sd_seat_get_active".as_ptr());
            (!f.is_null()).then(|| std::mem::transmute::<*mut libc::c_void, SeatGetActive>(f))
        }
    })
}

/// False when it can't be told.
pub fn shows_someone_else() -> bool {
    let Some(f) = seat_get_active() else { return false };
    let mut uid = 0;
    // SAFETY: a NUL-terminated name, no session wanted, a valid place for the user ID.
    let r = unsafe { f(c"seat0".as_ptr(), std::ptr::null_mut(), &mut uid) };
    // SAFETY: no arguments, can't fail.
    elsewhere(r, uid, unsafe { libc::geteuid() })
}

/// `result` of sd_seat_get_active: negative errno. ENODATA = nobody's session (a sign-in prompt).
fn elsewhere(result: c_int, uid: libc::uid_t, own: libc::uid_t) -> bool {
    if result < 0 {
        result == -libc::ENODATA
    } else {
        uid != own
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clear_answer_counts() {
        assert!(!elsewhere(0, 1000, 1000));
        assert!(elsewhere(1, 1001, 1000));
        assert!(elsewhere(-libc::ENODATA, 0, 1000));
        assert!(!elsewhere(-libc::ENXIO, 0, 1000), "no such seat: a computer without a screen");
        shows_someone_else();
    }
}

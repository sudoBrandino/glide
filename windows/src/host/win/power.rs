//! Lock, sleep, sign out, restart and shut down on Windows, as the signed-in user may
//! (docs/PROTOCOL.md §12.2). Nothing is forced: a program with unsaved work can stop it.

use super::curtain::{self, Shade};
use super::{desktop, hr};
use crate::host::log;
use crate::host::power::PowerDesk;
use crate::host::privacy::{Curtain, LockScreen};
use crate::power::*;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::OnceLock;
use windows::core::{s, w, Error, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_MACHINE_LOCKED, ERROR_SHUTDOWN_IN_PROGRESS, ERROR_SUCCESS, HANDLE, WIN32_ERROR};
use windows::Win32::Security::{AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Power::SYSTEM_POWER_CAPABILITIES;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY};
use windows::Win32::System::Shutdown::*;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub struct Desk;

impl PowerDesk for Desk {
    fn actions(&self) -> u8 {
        let lock = if lock_allowed() { Action::Lock.bit() } else { 0 };
        let sleep = if sleeps() { Action::Sleep.bit() } else { 0 };
        // Without the right to it (a policy on servers), Windows would refuse.
        let off = if may_shut_down().is_ok() { Action::Restart.bit() | Action::ShutDown.bit() } else { 0 };
        lock | sleep | off | Action::SignOut.bit()
    }

    fn act(&self, a: Action) -> Result<(), u8> {
        let reason = SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED;
        let failed = |e: Error| {
            log(&format!("{}: {}", a.name(), hr(&e)));
            STATUS_FAILED
        };
        match a {
            Action::Lock => lock().map_err(failed),
            Action::Sleep => {
                may_shut_down().map_err(failed)?;
                let f = profile().ok_or(STATUS_NOT_POSSIBLE)?.sleep;
                // SAFETY: three numbers: sleep instead of hibernating, nothing forced, wake timers and the
                // network card may wake it. Returns when the PC is awake again.
                if unsafe { f(0, 0, 0) } != 0 { Ok(()) } else { Err(failed(Error::from_thread())) }
            }
            // SAFETY: numbers only.
            Action::SignOut => unsafe { ExitWindowsEx(EWX_LOGOFF, reason) }.map_err(failed),
            Action::Restart => {
                may_shut_down().map_err(failed)?;
                // Signs this user in again behind the lock screen, if Windows is set to do that (it is
                // unless somebody turned it off), so that Glide runs again without anybody there.
                // SAFETY: no strings, otherwise numbers.
                match WIN32_ERROR(unsafe { InitiateShutdownW(None, None, 0, SHUTDOWN_RESTART | SHUTDOWN_ARSO, reason) }) {
                    ERROR_SUCCESS | ERROR_SHUTDOWN_IN_PROGRESS => Ok(()),
                    // Not while this PC is locked. This works then, too, but signs nobody in afterwards.
                    // SAFETY: numbers only.
                    ERROR_MACHINE_LOCKED => unsafe { ExitWindowsEx(EWX_REBOOT, reason) }.map_err(failed),
                    e => Err(failed(e.into())),
                }
            }
            Action::ShutDown => {
                may_shut_down().map_err(failed)?;
                // SAFETY: numbers only.
                unsafe { ExitWindowsEx(EWX_POWEROFF, reason) }.map_err(failed)
            }
        }
    }

    fn privacy(&self) -> u8 {
        if !curtain::possible() {
            return 0;
        }
        let locks = if lock_allowed() { PRIVACY_LOCKS } else { 0 };
        // Windows doesn't tell a program whether the user has a password.
        PRIVACY_AVAILABLE | PRIVACY_IGNORES_LOCAL | PRIVACY_PARTS_SHOW | PRIVACY_PASSWORD_UNKNOWN | locks
    }

    fn curtain(&self) -> Box<dyn Curtain> {
        Box::new(Shade::default())
    }

    fn cards(&self) -> Vec<Card> {
        crate::win::adapters::cards(&crate::win::adapters::list(), may_wake().as_deref())
    }
}

pub fn lock() -> Result<(), Error> {
    // SAFETY: no arguments. It only asks for the lock; `desktop::locked` tells when it is there.
    unsafe { LockWorkStation() }
}

/// For the privacy screen, which has to be sure: the third time, this user's session is disconnected
/// from the screen, as Windows does when users are switched. That leads to the sign-in screen, too.
pub fn try_lock(again: u32) -> Result<(), Error> {
    if again >= 2 && lock_allowed() && !signs_in_by_itself() {
        desktop::disconnect()
    } else {
        lock()
    }
}

/// Nobody gets to this user's desktop at the screen without signing in. None: Windows doesn't say.
pub fn locked() -> Option<bool> {
    if desktop::disconnected() && !signs_in_by_itself() { Some(true) } else { desktop::lock_state() }
}

/// For the privacy screen: Windows first puts its own desktop on the screen, black, and only then says that
/// it is locked. It goes back to the user's desktop once the lock screen covers that.
pub fn lock_screen() -> LockScreen {
    LockScreen::Up
}

/// Windows is set to sign a user in without asking (netplwiz, Autologon). It does so whenever nobody's
/// session is on the screen, so taking this one off it leads back to the open desktop. The same rule as
/// `automatic_sign_in` in secure/win/wts.rs, which isn't in every build.
fn signs_in_by_itself() -> bool {
    [w!("AutoAdminLogon"), w!("ForceAutoLogon")].into_iter().any(|name| {
        let (mut text, mut len) = ([0u16; 8], 16u32);
        let flags = REG_ROUTINE_FLAGS(RRF_RT_REG_SZ.0 | RRF_SUBKEY_WOW6464KEY.0);
        // SAFETY: the buffer holds the 16 bytes that `len` says; a longer text is refused.
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon"), name, flags, None, Some(text.as_mut_ptr().cast()), Some(&mut len)) };
        is_on(r, &text)
    })
}

/// What can't be read counts as yes.
fn is_on(r: WIN32_ERROR, text: &[u16]) -> bool {
    match r {
        ERROR_SUCCESS => !matches!(String::from_utf16_lossy(text).split('\0').next().unwrap_or_default().trim(), "" | "0"),
        e => e != ERROR_FILE_NOT_FOUND,
    }
}

/// A policy can turn locking off ("Remove Lock Computer"), for this user or for everybody. What can't be
/// read counts as one that does.
pub fn lock_allowed() -> bool {
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().all(|root| {
        let (mut v, mut len) = (0u32, 4u32);
        let flags = REG_ROUTINE_FLAGS(RRF_RT_REG_DWORD.0 | RRF_SUBKEY_WOW6464KEY.0);
        // SAFETY: `v` holds the 4 bytes that `len` says; other types are refused.
        let r = unsafe {
            RegGetValueW(root, w!(r"Software\Microsoft\Windows\CurrentVersion\Policies\System"), w!("DisableLockWorkstation"), flags, None, Some((&raw mut v).cast()), Some(&mut len))
        };
        r == ERROR_FILE_NOT_FOUND || r == ERROR_SUCCESS && v == 0
    })
}

/// Turns on this process's right to shut the PC down, which normal users have and which is off until
/// a program asks for it.
fn may_shut_down() -> Result<(), Error> {
    // SAFETY: valid out pointers; the token is closed before this returns.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token)?;
        let r = (|| {
            let mut p = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Attributes: SE_PRIVILEGE_ENABLED, ..Default::default() }] };
            LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut p.Privileges[0].Luid)?;
            AdjustTokenPrivileges(token, false, Some(&p), 0, None, None)?;
            // It succeeds without the right, too, and says so only here.
            GetLastError().ok()
        })();
        let _ = CloseHandle(token);
        r
    }
}

/// `GetPwrCapabilities` and `SetSuspendState`.
#[derive(Clone, Copy)]
struct Profile {
    can: unsafe extern "system" fn(*mut SYSTEM_POWER_CAPABILITIES) -> u8,
    sleep: unsafe extern "system" fn(u8, u8, u8) -> u8,
}

/// Loaded when it's needed, from System32, and kept: as `desktop::wts`.
fn profile() -> Option<Profile> {
    static F: OnceLock<Option<Profile>> = OnceLock::new();
    *F.get_or_init(|| {
        // SAFETY: the flag keeps the library to System32; it is never unloaded, and the functions have
        // the types that Windows documents for them.
        unsafe {
            let lib = LoadLibraryExW(w!("powrprof.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let (can, sleep) = (GetProcAddress(lib, s!("GetPwrCapabilities"))?, GetProcAddress(lib, s!("SetSuspendState"))?);
            Some(Profile {
                can: std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(*mut SYSTEM_POWER_CAPABILITIES) -> u8>(can),
                sleep: std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(u8, u8, u8) -> u8>(sleep),
            })
        }
    })
}

/// This PC has a sleep that a program can start. Not so with Modern Standby (most laptops): there
/// Windows has no function for it.
fn sleeps() -> bool {
    let Some(f) = profile() else { return false };
    let mut c = SYSTEM_POWER_CAPABILITIES::default();
    // SAFETY: a valid out pointer.
    let told = unsafe { (f.can)(&mut c) } != 0;
    told && c.AoAc == 0 && (c.SystemS1 | c.SystemS2 | c.SystemS3) != 0
}

/// The devices that Windows lets wake this PC, by name.
fn may_wake() -> Option<Vec<String>> {
    let mut dir = [0u16; 260];
    // SAFETY: the buffer and its length.
    let n = unsafe { GetSystemDirectoryW(Some(&mut dir)) } as usize;
    let exe = std::path::Path::new(&String::from_utf16(dir.get(..n)?).ok()?).join("powercfg.exe");
    let out = Command::new(exe).args(["/devicequery", "wake_armed"]).creation_flags(0x0800_0000).output().ok()?; // CREATE_NO_WINDOW
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_UNSUPPORTED_TYPE};

    #[test]
    fn a_pc_that_signs_in_by_itself() {
        let on = |r, s: &str| is_on(r, &s.encode_utf16().collect::<Vec<_>>());
        assert!(on(ERROR_SUCCESS, "1\0\0") && on(ERROR_SUCCESS, "1"));
        assert!(!on(ERROR_SUCCESS, "0\0") && !on(ERROR_SUCCESS, "\0") && !on(ERROR_SUCCESS, ""));
        assert!(!on(ERROR_FILE_NOT_FOUND, "\0"));
        assert!(on(ERROR_MORE_DATA, "\0") && on(ERROR_UNSUPPORTED_TYPE, "\0"), "unclear counts as yes");
    }
}

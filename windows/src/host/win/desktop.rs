//! What this PC's screen shows, as far as a normal user process can tell (`host::screen`).
//!
//! Windows shows administrator prompts and the lock and sign-in screens on the *secure desktop*,
//! which this process may not open: `OpenInputDesktop` is refused while it is up. Which of them it
//! is follows from the Windows program that draws it, running in this session: `LogonUI.exe` for
//! the lock, sign-in and Ctrl+Alt+Del screens, `consent.exe` for an administrator prompt.
//!
//! An administrator prompt on the normal desktop (the secure desktop turned off in Windows) is not
//! noticed: capture shows it, but Windows drops input to it.

use crate::host::log;
use crate::host::screen::Screen;
use crate::lock::Lock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use windows::core::{s, w, Error, BOOL, PWSTR};
use windows::Win32::Foundation::{E_ACCESSDENIED, HANDLE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSDisconnected, WTSGetActiveConsoleSessionId, WTSSessionInfoEx, WTSINFOEXW, WTSINFOEX_LEVEL1_W, WTS_CURRENT_SESSION, WTS_INFO_CLASS, WTS_PROCESS_INFOW, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK,
};
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

/// What the screen shows now. Cheap at the desktop (it asks whether the session is locked); lists the
/// running programs otherwise.
pub fn screen() -> Screen {
    // SAFETY: a plain open; the handle is closed right away.
    match unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) } {
        Ok(d) => {
            // SAFETY: opened above.
            let _ = unsafe { CloseDesktop(d) };
            UNCLEAR.store(0, Ordering::Relaxed);
            // Windows draws the lock screen's clock on the normal desktop.
            if locked() { Screen::LockClock } else { Screen::Desktop }
        }
        // Another session is at the PC's screen (*Switch user*), and this one isn't in use over
        // Remote Desktop either: opening the desktop fails as impossible, not as refused.
        Err(e) if !at_console() && (e.code() != E_ACCESSDENIED || !over_remote_desktop()) => Screen::OtherSession,
        Err(_) => secure_screen(),
    }
}

/// The session of a program that this user may open: Windows refuses it for those that run as
/// SYSTEM, so not for the ones that draw the secure screens.
fn session_of(pid: u32) -> Option<u32> {
    let mut s = 0u32;
    // SAFETY: `s` is a valid out pointer.
    unsafe { ProcessIdToSessionId(pid, &mut s) }.ok()?;
    Some(s)
}

/// This session is the one at the PC's own screen.
fn at_console() -> bool {
    // SAFETY: no arguments.
    session_of(std::process::id()) == Some(unsafe { WTSGetActiveConsoleSessionId() })
}

fn over_remote_desktop() -> bool {
    // SAFETY: no pointers.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

/// Checks in a row that couldn't tell which secure screen is up.
static UNCLEAR: AtomicU32 = AtomicU32::new(0);

/// Which secure screen is up, by the program that draws it in this session.
fn secure_screen() -> Screen {
    let mine = session_of(std::process::id());
    let all = programs();
    if let Some(s) = all.as_ref().ok().and_then(|all| drawn_in(mine?, all)) {
        UNCLEAR.store(0, Ordering::Relaxed);
        return s;
    }
    // Not at once: the desktop switches a moment before the program that explains it is running.
    // And only once for each such screen: this runs several times a second.
    if UNCLEAR.fetch_add(1, Ordering::Relaxed) == 2 {
        log(&format!("a protected screen is up, and it isn't clear which: {}", unclear_because(mine, &all)));
    }
    Screen::Protected
}

/// Somebody pressed Ctrl+Alt+Del at this PC: the screen that this leads to is up, and Windows isn't
/// locked. An administrator prompt never counts, whatever else runs.
pub(super) fn asks_for_windows() -> bool {
    // SAFETY: a plain open; the handle is closed right away.
    match unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) } {
        Ok(d) => {
            // SAFETY: opened above.
            let _ = unsafe { CloseDesktop(d) };
            false
        }
        Err(_) if !at_console() || locked() => false,
        Err(_) => session_of(std::process::id()).zip(programs().ok()).is_some_and(|(mine, all)| only_sign_in(mine, &all)),
    }
}

fn only_sign_in(mine: u32, all: &[Program]) -> bool {
    let runs = |s| all.iter().any(|(session, exe)| *session == mine && drawn_by(exe) == Some(s));
    runs(Screen::Lock) && !runs(Screen::AdminPrompt)
}

/// A running program: its session and file name.
type Program = (u32, String);

/// `WTSEnumerateProcessesW`, `WTSQuerySessionInformationW`, `WTSDisconnectSession` and `WTSFreeMemory`.
#[derive(Clone, Copy)]
struct Wts {
    list: ListPrograms,
    query: QuerySession,
    disconnect: Disconnect,
    free: FreeMemory,
}
type ListPrograms = unsafe extern "system" fn(HANDLE, u32, u32, *mut *mut WTS_PROCESS_INFOW, *mut u32) -> BOOL;
type QuerySession = unsafe extern "system" fn(HANDLE, u32, WTS_INFO_CLASS, *mut PWSTR, *mut u32) -> BOOL;
type Disconnect = unsafe extern "system" fn(HANDLE, u32, BOOL) -> BOOL;
type FreeMemory = unsafe extern "system" fn(*mut std::ffi::c_void);

/// Loaded when it's needed, from System32, and kept. Glide must not be linked to wtsapi32.dll: that
/// one asks for sspicli.dll while Glide starts, and Windows would take it from Glide's own folder,
/// where any program of the user's can put one (`system32_imports!`, tests/planted-dlls.ps1).
fn wts() -> Result<Wts, Error> {
    static WTS: OnceLock<Wts> = OnceLock::new();
    if let Some(f) = WTS.get() {
        return Ok(*f);
    }
    // SAFETY: the flag keeps the library and what it needs to System32; it is never unloaded, and
    // the functions have the types that Windows documents for them.
    let f = unsafe {
        let lib = LoadLibraryExW(w!("wtsapi32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let list = GetProcAddress(lib, s!("WTSEnumerateProcessesW")).ok_or_else(Error::from_thread)?;
        let query = GetProcAddress(lib, s!("WTSQuerySessionInformationW")).ok_or_else(Error::from_thread)?;
        let disconnect = GetProcAddress(lib, s!("WTSDisconnectSession")).ok_or_else(Error::from_thread)?;
        let free = GetProcAddress(lib, s!("WTSFreeMemory")).ok_or_else(Error::from_thread)?;
        let list: ListPrograms = std::mem::transmute(list);
        let query: QuerySession = std::mem::transmute(query);
        let disconnect: Disconnect = std::mem::transmute(disconnect);
        let free: FreeMemory = std::mem::transmute(free);
        Wts { list, query, disconnect, free }
    };
    Ok(*WTS.get_or_init(|| f))
}

/// Whether this PC is locked, for what may be taken from it: its files and its clipboard. A screen saver
/// that asks for a password counts.
pub fn lock() -> Lock {
    // The saver first: if it ends meanwhile, what comes after it is seen below.
    if super::saver::asks_for_password() {
        return Lock::Locked;
    }
    match screen() {
        s if s.locked() => Lock::Locked,
        // A moment ago Windows switched to a screen of its own.
        Screen::Protected => Lock::Unknown("Windows shows a protected screen, and it isn't clear whether that is the lock screen"),
        _ => match lock_state() {
            Some(true) => Lock::Locked,
            Some(false) => Lock::Open,
            None => Lock::Unknown("Windows doesn't say whether this PC is locked"),
        },
    }
}

/// Whether this session is locked. If Windows doesn't say, it counts as not locked: a viewer must not
/// lose its input at the desktop over a question that failed.
pub(super) fn locked() -> bool {
    lock_state() == Some(true)
}

/// Whether Windows says if this session is locked.
pub fn says_locked() -> bool {
    lock_state().is_some()
}

/// None: Windows doesn't say whether this session is locked.
pub(super) fn lock_state() -> Option<bool> {
    match session()?.SessionFlags as u32 {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

/// Whether this session has no screen, neither here nor somewhere else.
pub(super) fn disconnected() -> bool {
    session().is_some_and(|i| i.SessionState == WTSDisconnected)
}

/// Takes this session off the screen. Its programs go on.
pub(super) fn disconnect() -> Result<(), Error> {
    // SAFETY: no handle means this PC; otherwise numbers.
    unsafe { (wts()?.disconnect)(HANDLE::default(), WTS_CURRENT_SESSION, false.into()) }.ok()
}

fn session() -> Option<WTSINFOEX_LEVEL1_W> {
    let wts = wts().ok()?;
    let (mut p, mut len) = (PWSTR::null(), 0u32);
    // SAFETY: no handle means this PC; valid out pointers. The buffer holds `len` bytes and is read
    // only if that is the whole structure, whose level 1 is the only one; then it is freed.
    unsafe {
        if (wts.query)(HANDLE::default(), WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut p, &mut len).ok().is_err() || p.is_null() {
            return None;
        }
        let info = (len as usize >= std::mem::size_of::<WTSINFOEXW>()).then(|| p.0.cast::<WTSINFOEXW>().read_unaligned());
        (wts.free)(p.0.cast());
        info.filter(|i| i.Level == 1).map(|i| i.Data.WTSInfoExLevel1)
    }
}

/// All running programs. The session comes with the list, because this user may not ask Windows for
/// the session of a program that runs as SYSTEM (`session_of`).
fn programs() -> Result<Vec<Program>, String> {
    let failed = |e: Error| format!("Windows didn't list the running programs ({e})");
    let wts = wts().map_err(failed)?;
    let (mut list, mut n) = (std::ptr::null_mut::<WTS_PROCESS_INFOW>(), 0u32);
    // SAFETY: no handle means this PC; valid out pointers. Windows returns `n` entries whose names
    // live as long as the list, which is freed after they are copied.
    unsafe {
        (wts.list)(HANDLE::default(), 0, 1, &mut list, &mut n).ok().map_err(failed)?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let all = std::slice::from_raw_parts(list, n as usize)
            .iter()
            .map(|p| (p.SessionId, if p.pProcessName.is_null() { String::new() } else { String::from_utf16_lossy(p.pProcessName.as_wide()) }))
            .collect();
        (wts.free)(list.cast());
        Ok(all)
    }
}

/// The secure screen that a program in session `mine` draws. A PC locked while a prompt was open
/// shows the lock screen.
fn drawn_in(mine: u32, all: &[Program]) -> Option<Screen> {
    let shown = |s| all.iter().any(|(session, exe)| *session == mine && drawn_by(exe) == Some(s));
    [Screen::Lock, Screen::AdminPrompt].into_iter().find(|&s| shown(s))
}

/// For the log: what `secure_screen` had to go on.
fn unclear_because(mine: Option<u32>, all: &Result<Vec<Program>, String>) -> String {
    let (mine, all) = match (mine, all) {
        (_, Err(e)) => return e.clone(),
        (None, _) => return "Windows didn't name this user's session".into(),
        (Some(m), Ok(all)) => (m, all),
    };
    let known: Vec<String> = all.iter().filter(|(_, exe)| drawn_by(exe).is_some()).map(|(s, exe)| format!("{exe} in session {s}")).collect();
    let known = if known.is_empty() { "neither LogonUI.exe nor consent.exe".into() } else { known.join(", ") };
    format!("{} programs run, {known}; this is session {mine}", all.len())
}

fn drawn_by(exe: &str) -> Option<Screen> {
    if exe.eq_ignore_ascii_case("LogonUI.exe") {
        Some(Screen::Lock)
    } else if exe.eq_ignore_ascii_case("consent.exe") {
        Some(Screen::AdminPrompt)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::input::PxRect;
    use crate::host::stream::InputEvent;
    use crate::host::win::inject::Injector;
    use crate::host::win::session::capture_error;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{
        CreateRestrictedToken, ImpersonateLoggedOnUser, RevertToSelf, DISABLE_MAX_PRIVILEGE, LUA_TOKEN, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::StationsAndDesktops::{CreateDesktopW, SwitchDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CREATEWINDOW, DESKTOP_SWITCHDESKTOP, HDESK};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F13};

    #[test]
    fn programs_that_draw_secure_screens() {
        assert_eq!(drawn_by("LogonUI.exe"), Some(Screen::Lock));
        assert_eq!(drawn_by("CONSENT.EXE"), Some(Screen::AdminPrompt));
        assert_eq!(drawn_by("explorer.exe"), None);
    }

    #[test]
    fn the_secure_screen_of_this_session() {
        let p = |s, e: &str| (s, e.to_string());
        let prompt = [p(0, "services.exe"), p(1, "winlogon.exe"), p(1, "consent.exe")];
        assert_eq!(drawn_in(1, &prompt), Some(Screen::AdminPrompt));
        assert_eq!(drawn_in(2, &prompt), None, "a prompt in someone else's session");
        let locked = [p(1, "consent.exe"), p(1, "LogonUI.exe"), p(2, "consent.exe")];
        assert_eq!(drawn_in(1, &locked), Some(Screen::Lock), "locked while a prompt was open");
        assert_eq!(drawn_in(2, &locked), Some(Screen::AdminPrompt));

        // Ctrl+Alt+Del, for the privacy screen.
        assert!(only_sign_in(1, &[p(1, "winlogon.exe"), p(1, "LogonUI.exe"), p(2, "consent.exe")]));
        assert!(!only_sign_in(1, &prompt) && !only_sign_in(1, &locked), "never while an administrator prompt is open");
        assert!(!only_sign_in(1, &[p(2, "LogonUI.exe")]), "somebody else's");

        assert_eq!(unclear_because(Some(1), &Ok(vec![p(1, "winlogon.exe")])), "1 programs run, neither LogonUI.exe nor consent.exe; this is session 1");
        assert_eq!(unclear_because(Some(1), &Ok(vec![p(2, "consent.exe")])), "1 programs run, consent.exe in session 2; this is session 1");
        assert_eq!(unclear_because(Some(1), &Err("refused".into())), "refused");
    }

    /// Without administrator rights, as Glide runs: Windows refuses to name the session of a
    /// program that runs as SYSTEM (`consent.exe` and `LogonUI.exe` do), so it has to come from the
    /// list. `csrss.exe` stands in for them: every session has one, also with no prompt up.
    #[test]
    fn sessions_of_system_programs_are_known_without_administrator_rights() {
        struct Limited;
        impl Drop for Limited {
            fn drop(&mut self) {
                // SAFETY: no arguments; ends what `ImpersonateLoggedOnUser` began on this thread.
                unsafe { RevertToSelf() }.unwrap();
            }
        }
        let mine = session_of(std::process::id()).unwrap();
        // SAFETY: valid pointers; both handles are closed after their last use.
        let _limited = unsafe {
            let (mut own, mut limited) = (HANDLE::default(), HANDLE::default());
            OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_ASSIGN_PRIMARY, &mut own).unwrap();
            CreateRestrictedToken(own, DISABLE_MAX_PRIVILEGE | LUA_TOKEN, None, None, None, &mut limited).unwrap();
            ImpersonateLoggedOnUser(limited).unwrap();
            let _ = CloseHandle(limited);
            let _ = CloseHandle(own);
            Limited
        };

        let all = programs().unwrap();
        assert!(all.iter().any(|(s, exe)| *s == mine && exe.eq_ignore_ascii_case("csrss.exe")), "{all:?}");

        // The premise: asking for each program's session, as Glide 0.9.5 did, doesn't find it.
        // SAFETY: the snapshot handle is closed below; the entry's size is set as the calls require.
        let asked: Vec<Option<u32>> = unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap();
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let (mut found, mut more) = (Vec::new(), Process32FirstW(snap, &mut e).is_ok());
            while more {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("csrss.exe") {
                    found.push(session_of(e.th32ProcessID));
                }
                more = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
            found
        };
        assert!(!asked.is_empty() && asked.iter().all(Option::is_none), "{asked:?}");
    }

    /// Back to the normal desktop however the test ends: nobody could use the machine otherwise.
    struct Back(HDESK, HDESK);
    impl Drop for Back {
        fn drop(&mut self) {
            // SAFETY: both handles are open until here.
            unsafe {
                let _ = SwitchDesktop(self.0);
                let _ = CloseDesktop(self.1);
                let _ = CloseDesktop(self.0);
            }
        }
    }

    /// A desktop this process may not open, standing in for Windows' secure desktop: it is
    /// noticed, input is refused there, and a key held before it came up is released after it is
    /// gone. Takes over the screen for a moment, so it is ignored: CI runs it by name on a
    /// throwaway machine.
    #[test]
    #[ignore = "switches this PC's screen to an empty desktop"]
    fn a_protected_desktop_is_noticed_and_input_recovers() {
        // SAFETY: Win32 calls with valid arguments; the descriptor is freed after its only use.
        let back = unsafe {
            let user = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0 | DESKTOP_SWITCHDESKTOP.0)).expect("an interactive desktop");
            let mut sd = PSECURITY_DESCRIPTOR::default();
            // Nobody may open it (an empty DACL); the handle from creating it still works.
            ConvertStringSecurityDescriptorToSecurityDescriptorW(w!("D:P"), SDDL_REVISION_1, &mut sd, None).unwrap();
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: BOOL(0) };
            let other = CreateDesktopW(w!("GlideTestSecure"), None, None, DESKTOP_CONTROL_FLAGS(0), DESKTOP_SWITCHDESKTOP.0 | DESKTOP_CREATEWINDOW.0, Some(&sa)).unwrap();
            LocalFree(Some(HLOCAL(sd.0)));
            Back(user, other)
        };
        assert_eq!(screen(), Screen::Desktop);
        let f13 = 0x68; // USB HID usage
        let down = || unsafe { GetAsyncKeyState(VK_F13.0 as i32) } as u16 & 0x8000 != 0;
        let mut inj = Injector::new(PxRect { left: 0, top: 0, right: 800, bottom: 600 });
        inj.handle(&InputEvent::Key { usage: f13, down: true });
        assert!(down(), "the key went down");
        let before = capture_error();

        // SAFETY: open handles.
        unsafe { SwitchDesktop(back.1) }.unwrap();
        assert_eq!(screen(), Screen::Protected);
        inj.handle(&InputEvent::ReleaseAll);
        let during = capture_error();
        println!("capture on the desktop: {before:?}; on the protected one: {during:?}");
        assert!(before.is_some() || during.is_some(), "capture is refused there, where it works at all");

        // SAFETY: open handles.
        unsafe { SwitchDesktop(back.0) }.unwrap();
        assert_eq!(screen(), Screen::Desktop);
        inj.retry_releases();
        assert!(!down(), "the key was released once the desktop was back");
    }
}

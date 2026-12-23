//! What this PC's screen shows, as far as a normal user process can tell (`host::screen`).
//!
//! Windows shows administrator prompts and the lock and sign-in screens on the *secure desktop*,
//! which this process may not open: `OpenInputDesktop` is refused while it is up. Which of them it
//! is follows from the Windows program that draws it, running in this session: `LogonUI.exe` for
//! the lock, sign-in and Ctrl+Alt+Del screens, `consent.exe` for an administrator prompt.
//!
//! An administrator prompt on the normal desktop (the secure desktop turned off in Windows) is not
//! noticed: capture shows it, but Windows drops input to it.

use crate::host::screen::Screen;
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

/// What the screen shows now. Cheap at the desktop (one system call); lists the running programs
/// otherwise.
pub fn screen() -> Screen {
    // SAFETY: a plain open; the handle is closed right away.
    match unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) } {
        Ok(d) => {
            // SAFETY: opened above.
            let _ = unsafe { CloseDesktop(d) };
            Screen::Desktop
        }
        // Another session is at the PC's screen (*Switch user*), and this one isn't in use over
        // Remote Desktop either: opening the desktop fails as impossible, not as refused.
        Err(e) if !at_console() && (e.code() != E_ACCESSDENIED || !over_remote_desktop()) => Screen::OtherSession,
        Err(_) => secure_screen(),
    }
}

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

/// Which secure screen is up, by the program that draws it in this session.
fn secure_screen() -> Screen {
    let mine = session_of(std::process::id());
    let mut found = Screen::Protected;
    // SAFETY: the snapshot handle is closed below; the entry's size is set as the calls require.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            if let Some(s) = drawn_by(&name(&e.szExeFile)) {
                if session_of(e.th32ProcessID) == mine {
                    found = s;
                    // A PC locked while a prompt was open shows the lock screen.
                    if s == Screen::Lock {
                        break;
                    }
                }
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    found
}

fn name(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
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
    use windows::core::{w, BOOL};
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::System::StationsAndDesktops::{CreateDesktopW, SwitchDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CREATEWINDOW, DESKTOP_SWITCHDESKTOP, HDESK};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F13};

    #[test]
    fn programs_that_draw_secure_screens() {
        assert_eq!(drawn_by("LogonUI.exe"), Some(Screen::Lock));
        assert_eq!(drawn_by("CONSENT.EXE"), Some(Screen::AdminPrompt));
        assert_eq!(drawn_by("explorer.exe"), None);
        assert_eq!(name(&[b'a' as u16, b'b' as u16, 0, 7]), "ab");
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

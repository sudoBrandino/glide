//! Console handling for the two exes, which are GUI-subsystem programs
//! (`windows_subsystem = "windows"`): Windows never gives them a console window, whether they are
//! started from Explorer, the Start menu, the Startup folder or the Run key.
//!
//! Started from a terminal, they attach to that terminal's console instead (`attach_parent`), so
//! `--help`, `--version`, `--paired` and the other printing flags still print there, and
//! glide-host's console commands still read from it. Standard handles the caller redirected (to a
//! file or pipe: tests, SSH, CI) are kept as they are.
//!
//! A terminal doesn't wait for a GUI-subsystem program: the prompt comes back at once and the
//! output follows it. `start /wait glide-host …` (cmd) or
//! `Start-Process -Wait -NoNewWindow glide-host …` (PowerShell) waits, and leaves typed console
//! commands to Glide.

use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, GetFileType, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_CHAR, FILE_TYPE_UNKNOWN, OPEN_EXISTING};
use windows::Win32::System::Console::*;

/// Set (to `1`) in the environment of the Glide programs that Glide itself starts (the viewer
/// starting Glide Host, a relaunch after setup, install.ps1): they never attach to their parent's
/// console, which may be a terminal or installer window that closes (taking attached processes
/// with it) or that should not get their log lines.
pub const NO_PARENT_CONSOLE: &str = "GLIDE_NO_PARENT_CONSOLE";

static ATTACHED: AtomicBool = AtomicBool::new(false);

/// A standard handle that is set and valid (a file, pipe, console or other device such as NUL).
pub fn handle_usable(h: windows::core::Result<HANDLE>) -> bool {
    match h {
        Ok(h) if !h.is_invalid() && !h.0.is_null() => unsafe { GetFileType(h) != FILE_TYPE_UNKNOWN },
        _ => false,
    }
}

/// A standard handle that reaches someone: a console, or a file or pipe the caller gave (not
/// NUL, which a parent that starts us without a console often passes).
pub fn handle_connected(h: windows::core::Result<HANDLE>) -> bool {
    let Ok(h) = h else { return false };
    if !handle_usable(Ok(h)) {
        return false;
    }
    unsafe {
        if GetFileType(h) == FILE_TYPE_CHAR {
            let mut mode = CONSOLE_MODE::default();
            return GetConsoleMode(h, &mut mode).is_ok();
        }
    }
    true
}

/// Attach to the console of the terminal this program was started from, if any, and point the
/// standard handles that aren't usable (not redirected by the caller) at it. Call first thing in
/// `main`. True when attached.
pub fn attach_parent() -> bool {
    if std::env::var_os(NO_PARENT_CONSOLE).is_some_and(|v| v == "1") {
        return false;
    }
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return false;
        }
        for (id, device) in [(STD_INPUT_HANDLE, w!("CONIN$")), (STD_OUTPUT_HANDLE, w!("CONOUT$")), (STD_ERROR_HANDLE, w!("CONOUT$"))] {
            if handle_usable(GetStdHandle(id)) {
                continue; // redirected by the caller (or the terminal's own handle): keep it
            }
            if let Ok(h) = open(device) {
                // std looks the handle up on every read and write, so println! follows this.
                let _ = SetStdHandle(id, h);
            }
        }
    }
    ATTACHED.store(true, Ordering::Relaxed);
    true
}

unsafe fn open(device: PCWSTR) -> windows::core::Result<HANDLE> {
    unsafe { CreateFileW(device, (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) }
}

/// Long-running (the viewer window, the serving host) and attached to a terminal whose prompt has
/// already come back: Ctrl+C typed at that prompt is meant for the shell, so don't let it end
/// Glide. (Quit from the window, the tray, or glide-host's `quit` command.)
pub fn ignore_ctrl_c() {
    if attached() {
        unsafe {
            let _ = SetConsoleCtrlHandler(None, true);
        }
    }
}

/// Attached to a terminal's console (`attach_parent`).
pub fn attached() -> bool {
    ATTACHED.load(Ordering::Relaxed)
}

/// Standard input can be read: a terminal, or a file or pipe the caller gave.
pub fn stdin_usable() -> bool {
    handle_connected(unsafe { GetStdHandle(STD_INPUT_HANDLE) })
}

/// `cmd` (a Glide exe) must not attach to this process's console (see `NO_PARENT_CONSOLE`).
pub fn no_parent_console(cmd: &mut std::process::Command) -> &mut std::process::Command {
    cmd.env(NO_PARENT_CONSOLE, "1")
}

pub struct EchoOff {
    handle: HANDLE,
    old: CONSOLE_MODE,
}

impl EchoOff {
    pub fn new() -> Option<EchoOff> {
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE).ok()?;
            let mut old = CONSOLE_MODE::default();
            GetConsoleMode(handle, &mut old).ok()?;
            SetConsoleMode(handle, old & !ENABLE_ECHO_INPUT).ok()?;
            Some(EchoOff { handle, old })
        }
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        unsafe {
            let _ = SetConsoleMode(self.handle, self.old);
        }
    }
}

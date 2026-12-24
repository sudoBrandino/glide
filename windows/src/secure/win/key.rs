//! `glide-secure.exe --key`: presses one key at the clock of the lock screen, with the user's own rights, and ends.
//! Which key is fixed. It means nothing on a desktop, in case someone unlocks the PC in that moment.
//! `glide-secure.exe --lock`: locks the session that it runs in, as Windows+L does.

use super::lib::library;
use super::Result;
use windows::core::BOOL;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

library!(User32, "user32.dll", {
    SendInput: fn(u32, *const INPUT, i32) -> u32,
    LockWorkStation: fn() -> BOOL,
});

pub fn run() -> Result<()> {
    let key = |flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_F24, dwFlags: flags, ..Default::default() } } };
    let both = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    let user = User32::load()?;
    // SAFETY: two events, and the size of one.
    let n = unsafe { (user.SendInput)(2, both.as_ptr(), size_of::<INPUT>() as i32) };
    if n == 2 { Ok(()) } else { Err("the key wasn't taken".into()) }
}

/// Windows does it a moment later. The service asks whether it did.
pub fn lock() -> Result<()> {
    // SAFETY: no arguments.
    unsafe { (User32::load()?.LockWorkStation)() }.ok().map_err(|e| format!("LockWorkStation: {e}"))
}

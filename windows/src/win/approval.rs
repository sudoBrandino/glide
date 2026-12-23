//! Before Glide opens an administrator (UAC) prompt while this PC is controlled through Glide: the
//! person at the other computer can neither see nor answer it (docs/WINDOWS_HOST.md, known limits),
//! so they are told while they still see the desktop.

use super::glide_app;
use crate::ipc::HostSession;
use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDOK, MB_DEFBUTTON2, MB_ICONWARNING, MB_OKCANCEL};

pub const NOTE: &str = "This PC is being controlled through Glide right now. Windows shows its administrator prompt only on the PC's own screen: the other computer can't see or answer it, so someone has to be at the PC.";

/// `text` for a question asked before an administrator prompt, with `NOTE` while it applies.
pub fn with_note(text: &str) -> String {
    if controlled() {
        format!("{text}\n\n{NOTE}")
    } else {
        text.to_string()
    }
}

/// Another computer controls this PC now, as far as the running app knows. Works in the app and in
/// its session windows.
fn controlled() -> bool {
    matches!(glide_app::live_sessions(), Some((HostSession::Direct | HostSession::Cloud, _)))
}

/// For steps with no question of their own: false = the user doesn't want the prompt now.
pub fn confirm(owner: HWND) -> bool {
    if !controlled() {
        return true;
    }
    let text = windows::core::HSTRING::from(format!("{NOTE}\n\nContinue?"));
    // SAFETY: plain modal message box.
    unsafe { MessageBoxW(Some(owner), &text, w!("Glide"), MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2) == IDOK }
}

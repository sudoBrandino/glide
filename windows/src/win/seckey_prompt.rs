//! The security-key confirmation dialog (SECURITY_KEYS.md §7.2 requirement 2): a native Task
//! Dialog, outside the video surface, so nothing the host draws can imitate or answer it. It shows
//! a `seckey::confirm::ConfirmText` and returns a `seckey::confirm::Answer`
//! (`TaskDialogConfirmer`, the Windows `Confirmer`).
//!
//! As the pairing prompt (`win::prompt`), a stray keystroke must never confirm it: a request can
//! arrive while the user is typing into the Mac through this viewer.
//! - Deny is the default button, and Esc / the close box deny too;
//! - "Allow once" and "Allow for 5 minutes" stay disabled until the dialog has been the foreground
//!   window for `CONFIRM_ARM_DELAY`, and are disabled again whenever it loses the foreground (a
//!   keystroke can't land on them right after Alt+Tab or a click brings it forward);
//! - it doesn't force itself to the foreground: if it isn't in the foreground its taskbar button
//!   flashes until the user switches to it.
//!
//! It closes by itself after `CONFIRM_TIMEOUT` (`TimedOut`, a denial) or when `cancel` is set
//! (`Cancelled`: the request went away). Blocking: `win::seckey` runs it on a thread of its own.
//!
//! Test hook (session 0 / SSH, nobody to click; `test-hooks` builds only, see
//! `util::test_hook`, never in a release build): `GLIDE_SECKEY_CONFIRM=once|window|deny` presses
//! that button once the Allow buttons are armed, which then happens by time alone (`window`
//! presses "Allow once" when the dialog doesn't offer the window); any other value leaves the
//! dialog to time out.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::seckey::confirm::{Answer, ConfirmText, Confirmer, CONFIRM_ARM_DELAY, CONFIRM_TIMEOUT};

const ID_ALLOW_ONCE: i32 = 100;
const ID_ALLOW_WINDOW: i32 = 101;
/// Deny is IDCANCEL, so Esc and the close box (TDF_ALLOW_DIALOG_CANCELLATION) mean Deny.
const ID_DENY: i32 = IDCANCEL.0;

/// The Windows `Confirmer`: a Task Dialog owned by the session window (`owner`, as an `HWND`
/// value; 0 for none).
pub struct TaskDialogConfirmer {
    pub owner: isize,
}

impl Confirmer for TaskDialogConfirmer {
    fn ask(&self, text: &ConfirmText, cancel: &AtomicBool) -> Answer {
        ask(HWND(self.owner as _), text, cancel)
    }
}

/// What the dialog callback sees (through `lpCallbackData`).
struct Ctx<'a> {
    cancel: &'a AtomicBool,
    offer_window: bool,
    armed: Cell<bool>,
    /// Since when (ms after creation) the dialog has been in the foreground, if it is.
    fg_since: Cell<Option<u128>>,
    /// `GLIDE_SECKEY_CONFIRM` (test-hooks builds): the button to press once armed.
    hook: Cell<Option<i32>>,
    /// Set when the dialog closes itself: TimedOut or Cancelled.
    closed_as: Cell<Option<Answer>>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Show the dialog for `text` and wait for the answer (see the module comment).
pub fn ask(owner: HWND, text: &ConfirmText, cancel: &AtomicBool) -> Answer {
    if cancel.load(Ordering::SeqCst) {
        return Answer::Cancelled;
    }
    let (title, heading, body) = (wide(&text.title), wide(&text.heading), wide(&text.body));
    let (once, window, deny) = (wide("Allow once"), wide("Allow for 5 minutes"), wide("Deny"));
    let mut buttons = vec![TASKDIALOG_BUTTON { nButtonID: ID_ALLOW_ONCE, pszButtonText: PCWSTR(once.as_ptr()) }];
    if text.offer_window {
        buttons.push(TASKDIALOG_BUTTON { nButtonID: ID_ALLOW_WINDOW, pszButtonText: PCWSTR(window.as_ptr()) });
    }
    buttons.push(TASKDIALOG_BUTTON { nButtonID: ID_DENY, pszButtonText: PCWSTR(deny.as_ptr()) });
    let ctx = Ctx { cancel, offer_window: text.offer_window, armed: Cell::new(false), fg_since: Cell::new(None), hook: Cell::new(test_answer(text.offer_window)), closed_as: Cell::new(None) };
    let mut flags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER;
    if !owner.is_invalid() {
        flags |= TDF_POSITION_RELATIVE_TO_WINDOW;
    }
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: flags,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: TD_WARNING_ICON },
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(body.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: ID_DENY,
        pfCallback: Some(callback),
        lpCallbackData: &ctx as *const Ctx as isize,
        ..Default::default()
    };
    let mut pressed = 0i32;
    // SAFETY: every pointer in `config` (strings, buttons, ctx) outlives the modal call.
    let shown = unsafe { TaskDialogIndirect(&config, Some(&mut pressed), None, None) };
    if let Some(a) = ctx.closed_as.get() {
        return a;
    }
    match (shown, pressed) {
        (Ok(()), ID_ALLOW_ONCE) if ctx.armed.get() => Answer::AllowOnce,
        (Ok(()), ID_ALLOW_WINDOW) if ctx.armed.get() && ctx.offer_window => Answer::AllowWindow,
        _ => Answer::Deny,
    }
}

/// The button `GLIDE_SECKEY_CONFIRM` presses (`test-hooks` builds only; None otherwise).
fn test_answer(offer_window: bool) -> Option<i32> {
    let v = crate::util::test_hook("GLIDE_SECKEY_CONFIRM")?;
    let id = match v.trim().to_ascii_lowercase().as_str() {
        "once" | "yes" | "y" | "1" => ID_ALLOW_ONCE,
        "window" if offer_window => ID_ALLOW_WINDOW,
        "window" => ID_ALLOW_ONCE,
        "deny" | "no" | "n" | "0" => ID_DENY,
        _ => return None,
    };
    crate::viewer_log!("seckey prompt: GLIDE_SECKEY_CONFIRM={v}: pressing button {id} once armed");
    Some(id)
}

fn enable_allow(hwnd: HWND, ctx: &Ctx, on: bool) {
    for id in [Some(ID_ALLOW_ONCE), ctx.offer_window.then_some(ID_ALLOW_WINDOW)].into_iter().flatten() {
        // SAFETY: hwnd is the live task dialog (we are in its callback).
        unsafe { SendMessageW(hwnd, TDM_ENABLE_BUTTON.0 as u32, Some(WPARAM(id as usize)), Some(LPARAM(on as isize))) };
    }
}

fn close_as(hwnd: HWND, ctx: &Ctx, answer: Answer) {
    ctx.closed_as.set(Some(answer));
    // SAFETY: as above.
    unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON.0 as u32, Some(WPARAM(ID_DENY as usize)), None) };
}

unsafe extern "system" fn callback(hwnd: HWND, msg: u32, wparam: WPARAM, _lparam: LPARAM, data: isize) -> HRESULT {
    // SAFETY: `data` is the `Ctx` that `ask` keeps alive for the whole TaskDialogIndirect call.
    let ctx = unsafe { &*(data as *const Ctx) };
    match TASKDIALOG_NOTIFICATIONS(msg as i32) {
        TDN_CREATED => {
            enable_allow(hwnd, ctx, false);
            // SAFETY: hwnd is the dialog's window.
            if unsafe { GetForegroundWindow() } != hwnd {
                let fi = FLASHWINFO { cbSize: std::mem::size_of::<FLASHWINFO>() as u32, hwnd, dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG, uCount: 0, dwTimeout: 0 };
                // SAFETY: fi is a valid FLASHWINFO for this call.
                let _ = unsafe { FlashWindowEx(&fi) };
            }
        }
        TDN_TIMER => {
            // wparam: milliseconds since the dialog was created (every ~200 ms).
            let ms = wparam.0 as u128;
            if ctx.cancel.load(Ordering::SeqCst) {
                close_as(hwnd, ctx, Answer::Cancelled);
            } else if ms >= CONFIRM_TIMEOUT.as_millis() {
                close_as(hwnd, ctx, Answer::TimedOut);
            } else {
                // Armed once it has been in the foreground for CONFIRM_ARM_DELAY; disarmed when it
                // loses it. The test hook arms by time alone (nobody brings it forward).
                // SAFETY: plain query.
                let foreground = unsafe { GetForegroundWindow() } == hwnd || ctx.hook.get().is_some();
                if !foreground {
                    ctx.fg_since.set(None);
                    if ctx.armed.get() {
                        ctx.armed.set(false);
                        enable_allow(hwnd, ctx, false);
                    }
                } else if ctx.fg_since.get().is_none() {
                    ctx.fg_since.set(Some(ms));
                }
                if !ctx.armed.get() && ctx.fg_since.get().is_some_and(|t| ms - t >= CONFIRM_ARM_DELAY.as_millis()) {
                    ctx.armed.set(true);
                    enable_allow(hwnd, ctx, true);
                }
                if let Some(id) = ctx.hook.get().filter(|_| ctx.armed.get()) {
                    ctx.hook.set(None);
                    // SAFETY: hwnd is the live task dialog (we are in its callback).
                    unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON.0 as u32, Some(WPARAM(id as usize)), None) };
                }
            }
        }
        TDN_BUTTON_CLICKED => {
            // A click (or a keyboard press) on an Allow button before it is armed does nothing.
            let id = wparam.0 as i32;
            if (id == ID_ALLOW_ONCE || id == ID_ALLOW_WINDOW) && !ctx.armed.get() {
                return S_FALSE;
            }
        }
        _ => {}
    }
    S_OK
}

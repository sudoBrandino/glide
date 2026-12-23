//! The security-key confirmation (SECURITY_KEYS.md §7.2 requirement 2): a window of its own,
//! outside the video surface, so nothing the host draws can answer it. It shows a
//! `seckey::confirm::ConfirmText` and returns a `seckey::confirm::Answer` (`WindowConfirmer`, the
//! Windows `Confirmer`).
//!
//! As with every request that can arrive while the user is typing into the Mac (`win::prompt`), a
//! stray keystroke never confirms it: Deny has the keyboard, Esc and the close button deny too;
//! "Allow once" and "Allow for 5 minutes" are off until the window has been in the foreground for
//! `CONFIRM_ARM_DELAY`, and again whenever it leaves it; and it never takes the foreground itself.
//!
//! It closes by itself after `CONFIRM_TIMEOUT` (`TimedOut`, a denial) or when `cancel` is set
//! (`Cancelled`: the request went away). Blocking: `win::seckey` runs it on a thread of its own.
//!
//! Test hook (session 0 / SSH, nobody to click; `test-hooks` builds only, see
//! `util::test_hook`, never in a release build): `GLIDE_SECKEY_CONFIRM=once|window|deny` gives
//! that answer once it can be given, which then happens by time alone (`window` is "Allow once"
//! when the five minutes aren't offered); any other value leaves the window to time out.

use super::prompt::{self, Ask, Kind, Mark, Outcome, Prompt};
use crate::seckey::confirm::{Answer, ConfirmText, Confirmer, CONFIRM_TIMEOUT};
use std::sync::atomic::AtomicBool;
use windows::Win32::Foundation::HWND;

/// The Windows `Confirmer`: a window owned by the session window (`owner`, as an `HWND` value;
/// 0 for none).
pub struct WindowConfirmer {
    pub owner: isize,
}

impl Confirmer for WindowConfirmer {
    fn ask(&self, text: &ConfirmText, cancel: &AtomicBool) -> Answer {
        let owner = HWND(self.owner as _);
        ask((!owner.is_invalid()).then_some(owner), text, cancel)
    }
}

/// Show `text` and wait for the answer (see the module comment).
pub fn ask(owner: Option<HWND>, text: &ConfirmText, cancel: &AtomicBool) -> Answer {
    let given = answers(text.offer_window);
    let (facts, note) = crate::ui::prompt::facts(&text.body);
    let p = Prompt {
        heading: text.heading.clone(),
        mark: Mark::Key,
        facts,
        note,
        answers: given.iter().map(|(label, kind, _)| (label.to_string(), *kind)).collect(),
        no: "Deny".into(),
        guarded: true,
        ..Default::default()
    };
    match prompt::show(owner, &text.title, p, Ask { cancel: Some(cancel), timeout: Some(CONFIRM_TIMEOUT), hook: test_answer(text.offer_window), ..Default::default() }) {
        Ok(Outcome::Answered(prompt::Answer::Yes(i))) => given.get(i).map_or(Answer::Deny, |a| a.2),
        Ok(Outcome::Answered(prompt::Answer::No)) => Answer::Deny,
        Ok(Outcome::Cancelled) => Answer::Cancelled,
        Ok(Outcome::TimedOut) => Answer::TimedOut,
        Err(e) => {
            crate::viewer_log!("seckey prompt: {e}");
            Answer::Deny
        }
    }
}

/// The buttons besides Deny, in their order.
fn answers(offer_window: bool) -> Vec<(&'static str, Kind, Answer)> {
    let once = ("Allow once", Kind::Primary, Answer::AllowOnce);
    if offer_window {
        vec![("Allow for 5 minutes", Kind::Secondary, Answer::AllowWindow), once]
    } else {
        vec![once]
    }
}

/// What `GLIDE_SECKEY_CONFIRM` answers (`test-hooks` builds only; None otherwise).
fn test_answer(offer_window: bool) -> Option<prompt::Answer> {
    let v = crate::util::test_hook("GLIDE_SECKEY_CONFIRM")?;
    let want = match v.trim().to_ascii_lowercase().as_str() {
        "window" if offer_window => Answer::AllowWindow,
        "once" | "yes" | "y" | "1" | "window" => Answer::AllowOnce,
        "deny" | "no" | "n" | "0" => Answer::Deny,
        _ => return None,
    };
    let a = answers(offer_window).iter().position(|a| a.2 == want).map_or(prompt::Answer::No, prompt::Answer::Yes);
    crate::viewer_log!("seckey prompt: GLIDE_SECKEY_CONFIRM={v}: {a:?} once it can be answered");
    Some(a)
}

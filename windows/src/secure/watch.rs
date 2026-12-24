//! Which screen a session shows, and whether it may be served at all: decided here and nowhere else
//! (docs/design/SECURE_DESKTOP.md, "Who checks what"). Everything comes from Windows, asked by the
//! service itself. What can't be found out counts as unknown, never as the desktop.

use super::wire::{Kind, Screen, Why};

/// What the service found out about one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// The session at the PC's own screen. None: there is none just now, or Windows doesn't say.
    pub at_the_screen: Option<u32>,
    /// Signed in, connected and in use (`WTSActive`).
    pub active: bool,
    /// Used over Microsoft Remote Desktop.
    pub remote: bool,
    /// The SID of the account that is signed in to it.
    pub account: Option<String>,
    pub locked: Option<bool>,
    /// Which of Windows' two programs for secure screens run in it.
    pub programs: Option<Programs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Programs {
    /// `consent.exe`
    pub prompt: bool,
    /// `LogonUI.exe`
    pub lock: bool,
}

/// The machine policy (`HKLM\SOFTWARE\Policies\Glide`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Policy {
    /// `SecureScreens`. A value that can't be read as a number is Some(0).
    pub secure_screens: Option<u32>,
    /// The PC belongs to an organization (`CloudURL` is there).
    pub managed: bool,
}

impl Policy {
    pub fn allows(&self) -> bool {
        match self.secure_screens {
            Some(1) => true,
            Some(_) => false,
            None => !self.managed,
        }
    }
}

/// Whether this session may be served: the one at the PC's own screen, in use there, with an account
/// that Windows can name. The account it returns is the only one that counts for it.
pub fn served(session: u32, f: &Facts) -> Option<&str> {
    if f.at_the_screen != Some(session) || !f.active || f.remote {
        return None;
    }
    f.account.as_deref()
}

/// The screen of a session, as far as the service can tell without a helper: which one it is, never
/// with access to a secure one.
pub fn screen(session: u32, f: &Facts, policy: Policy) -> Screen {
    if f.at_the_screen.is_some_and(|s| s != session) {
        return Screen::closed(Kind::OtherSession, Why::None);
    }
    if served(session, f).is_none() {
        return Screen::closed(Kind::Other, Why::None);
    }
    let (Some(locked), Some(programs)) = (f.locked, f.programs) else { return Screen::closed(Kind::Other, Why::None) };
    let why = if policy.allows() { Why::None } else { Why::Policy };
    // A locked session never counts as the desktop, also while Windows draws the clock on the normal
    // one. `LogonUI.exe` without a lock is the Ctrl+Alt+Del screen.
    if locked || programs.lock {
        return Screen::closed(Kind::Lock, why);
    }
    if programs.prompt {
        return Screen::closed(Kind::Prompt, why);
    }
    Screen::DESKTOP
}

/// What Windows announced about a session (`SERVICE_CONTROL_SESSIONCHANGE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    Locked,
    /// Unlocked, signed in, signed out, connected or disconnected.
    Changed,
}

/// The screen between a notice and the next look: the desktop only comes from a look.
pub fn after(n: Notice) -> Screen {
    match n {
        Notice::Locked => Screen::closed(Kind::Lock, Why::None),
        Notice::Changed => Screen::closed(Kind::Other, Why::None),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn desktop(session: u32, account: &str) -> Facts {
        Facts { at_the_screen: Some(session), active: true, remote: false, account: Some(account.into()), locked: Some(false), programs: Some(Programs::default()) }
    }

    #[test]
    fn only_the_session_at_the_screen_is_served() {
        let f = desktop(2, "S-1-5-21-1");
        assert_eq!(served(2, &f), Some("S-1-5-21-1"));
        for (what, f, kind) in [
            ("another session is at the screen", Facts { at_the_screen: Some(3), ..f.clone() }, Kind::OtherSession),
            ("none is", Facts { at_the_screen: None, ..f.clone() }, Kind::Other),
            ("not in use", Facts { active: false, ..f.clone() }, Kind::Other),
            ("Remote Desktop", Facts { remote: true, ..f.clone() }, Kind::Other),
            ("nobody is signed in", Facts { account: None, ..f.clone() }, Kind::Other),
        ] {
            assert_eq!(served(2, &f), None, "{what}");
            assert_eq!(screen(2, &f, Policy::default()), Screen::closed(kind, Why::None), "{what}");
        }
    }

    #[test]
    fn the_desktop_needs_every_answer() {
        let f = desktop(1, "S");
        let p = Policy::default();
        let run = |prompt, lock| Some(Programs { prompt, lock });
        assert_eq!(screen(1, &f, p), Screen::DESKTOP);
        for (what, f, kind) in [
            ("lock state unknown", Facts { locked: None, ..f.clone() }, Kind::Other),
            ("programs unknown", Facts { programs: None, ..f.clone() }, Kind::Other),
            ("the clock", Facts { locked: Some(true), ..f.clone() }, Kind::Lock),
            ("password field", Facts { locked: Some(true), programs: run(false, true), ..f.clone() }, Kind::Lock),
            ("a prompt that was up when it was locked", Facts { locked: Some(true), programs: run(true, true), ..f.clone() }, Kind::Lock),
            ("Ctrl+Alt+Del", Facts { programs: run(false, true), ..f.clone() }, Kind::Lock),
            ("prompt", Facts { programs: run(true, false), ..f.clone() }, Kind::Prompt),
        ] {
            assert_eq!(screen(1, &f, p), Screen::closed(kind, Why::None), "{what}");
        }
        for n in [Notice::Locked, Notice::Changed] {
            assert_ne!(after(n).kind, Kind::Desktop);
        }
    }

    #[test]
    fn the_policy_forbids_and_a_managed_pc_has_to_allow() {
        let p = |secure_screens, managed| Policy { secure_screens, managed };
        for (policy, allows) in [(p(None, false), true), (p(None, true), false), (p(Some(1), false), true), (p(Some(1), true), true), (p(Some(0), false), false), (p(Some(2), false), false)] {
            assert_eq!(policy.allows(), allows, "{policy:?}");
        }
        let locked = Facts { locked: Some(true), ..desktop(1, "S") };
        assert_eq!(screen(1, &locked, p(Some(0), false)), Screen::closed(Kind::Lock, Why::Policy));
        // Which screen it is stays true: the viewer relies on that for its normal session.
        assert_eq!(screen(1, &desktop(1, "S"), p(Some(0), false)), Screen::DESKTOP);
    }
}

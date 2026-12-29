//! Which screen a session shows, and whether it may be served at all: decided here and nowhere else
//! (docs/design/SECURE_DESKTOP.md, "Who checks what"). Everything comes from Windows, asked by the
//! service itself. What can't be found out counts as unknown, never as the desktop.

use super::broker::Permissions;
use super::helper::{Program, View, AWAY};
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
    /// The program and process that the helper named, if the service found the same: the file in System32,
    /// running as SYSTEM in this session.
    pub confirmed: Option<(Program, u32)>,
    /// How to get past the clock of the lock screen. None: Windows doesn't say.
    pub clock: Option<PastClock>,
    /// This account's sessions can be locked: no policy turns that off, and Windows says so.
    pub can_lock: bool,
    /// Windows wants the password after a screen saver, or doesn't say.
    pub saver_asks: bool,
}

/// What Windows wants at the clock, by its settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastClock {
    AnyKey,
    /// Ctrl+Alt+Del, and a service may send it.
    Attention,
    /// Ctrl+Alt+Del, from the PC's own keyboard only.
    AtThePc,
    /// A screen saver is over it. Any key ends that, whatever Windows wants then.
    Saver,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Programs {
    /// `consent.exe`
    pub prompt: bool,
    /// `LogonUI.exe`
    pub lock: bool,
    /// A screen saver. When it ends, the lock screen can be there at once, up to a second before Windows calls the session
    /// locked. So the helper has to look for as long as one runs.
    pub saver: bool,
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

/// What the helper has to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    /// It isn't needed here: nothing but the desktop was seen since it last said so.
    NotNeeded,
    /// It has to run. None: it isn't there yet, or said nothing lately.
    Says(Option<View>),
}

/// Whether one of Windows' secure screens is up, or can be any moment. Only the helper can say which window is there.
pub fn secure(f: &Facts) -> bool {
    f.locked != Some(false) || f.programs != Some(Programs::default())
}

/// The screen of a session. Access needs both: the service's own answers and the helper's.
pub fn screen(session: u32, f: &Facts, policy: Policy, may: Permissions, helper: Helper) -> Screen {
    if f.at_the_screen.is_some_and(|s| s != session) {
        return Screen::closed(Kind::OtherSession, Why::None);
    }
    let unknown = Screen::closed(Kind::Other, Why::None);
    if served(session, f).is_none() {
        return unknown;
    }
    let (Some(locked), Some(programs)) = (f.locked, f.programs) else { return unknown };
    // A locked session never counts as the desktop, also while Windows draws the clock on the normal
    // one. `LogonUI.exe` without a lock is the Ctrl+Alt+Del screen: nothing on it is needed from afar.
    let kind = if locked || programs.lock {
        Kind::Lock
    } else if programs.prompt {
        Kind::Prompt
    } else {
        Kind::Desktop
    };
    if !policy.allows() {
        return if kind == Kind::Desktop { Screen::DESKTOP } else { Screen::closed(kind, Why::Policy) };
    }
    if kind == Kind::Lock && !f.can_lock {
        // After a remote unlock the PC would stay open.
        return Screen::closed(kind, Why::Policy);
    }
    let view = match helper {
        Helper::NotNeeded if kind == Kind::Desktop => return Screen::DESKTOP,
        Helper::NotNeeded | Helper::Says(None) => View::Unknown,
        Helper::Says(Some(v)) => v,
    };
    match (kind, view) {
        // The two names can miss a program on the secure desktop. The helper sees that desktop, whoever is on it.
        (Kind::Desktop, View::Elsewhere { .. }) => Screen::DESKTOP,
        // Behind this one is the lock screen, though Windows doesn't say so yet. What somebody types next is for that, and not
        // for the ordinary Glide.
        (Kind::Desktop, View::Saver) if f.saver_asks => Screen::closed(
            Kind::Lock,
            if !f.can_lock { Why::Policy } else if !may.lock { Why::NotAllowed } else { Why::Clock },
        ),
        // The others belong to the desktop, and the ordinary Glide ends them.
        (Kind::Desktop, View::Saver) => Screen::DESKTOP,
        (Kind::Desktop, _) => unknown,
        // `consent.exe` runs, but its prompt is on the normal desktop (a Windows setting), or over. For a moment
        // that is also true before a prompt.
        (Kind::Prompt, View::Elsewhere { for_ms }) if u64::from(for_ms) >= AWAY => Screen::DESKTOP,
        (Kind::Lock, View::Elsewhere { .. }) if locked => match f.clock {
            _ if !may.lock => Screen::closed(kind, Why::NotAllowed),
            Some(PastClock::AnyKey | PastClock::Attention) => Screen::closed(kind, Why::Clock),
            Some(PastClock::AtThePc) => Screen::closed(kind, Why::ClockNeedsPc),
            Some(PastClock::Saver) | None => Screen::closed(kind, Why::None),
        },
        // Over the lock screen it is like the clock: any key goes on.
        (Kind::Lock, View::Saver) if locked => Screen::closed(kind, if may.lock { Why::Clock } else { Why::NotAllowed }),
        (_, View::Blocked(why)) => Screen::closed(kind, why),
        (_, View::Open { program, pid, .. }) if f.confirmed != Some((program, pid)) => unknown,
        (Kind::Lock, View::Open { program: Program::Lock, prompt, .. }) if locked => {
            if may.lock { Screen::open(kind, prompt) } else { Screen::closed(kind, Why::NotAllowed) }
        }
        // Not locked, and no `LogonUI.exe` there: `kind` says so.
        (Kind::Prompt, View::Open { program: Program::Prompt, prompt, .. }) => {
            if may.prompts { Screen::open(kind, prompt) } else { Screen::closed(kind, Why::NotAllowed) }
        }
        _ => Screen::closed(kind, Why::None),
    }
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
    use super::super::wire::Access;
    use super::*;

    pub(crate) fn desktop(session: u32, account: &str) -> Facts {
        Facts { at_the_screen: Some(session), active: true, remote: false, account: Some(account.into()), locked: Some(false), programs: Some(Programs::default()), confirmed: None, clock: None, can_lock: true, saver_asks: true }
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
            assert_eq!(screen(2, &f, Policy::default(), LOCK, Helper::NotNeeded), Screen::closed(kind, Why::None), "{what}");
        }
    }

    const LOCK: Permissions = Permissions { prompts: false, lock: true };

    /// Without a helper.
    fn alone(f: &Facts, p: Policy) -> Screen {
        screen(1, f, p, LOCK, if secure(f) { Helper::Says(None) } else { Helper::NotNeeded })
    }
    fn run(prompt: bool, lock: bool) -> Option<Programs> {
        Some(Programs { prompt, lock, saver: false })
    }

    #[test]
    fn the_desktop_needs_every_answer() {
        let f = desktop(1, "S");
        let p = Policy::default();
        assert_eq!(alone(&f, p), Screen::DESKTOP);
        for (what, f, kind) in [
            ("lock state unknown", Facts { locked: None, ..f.clone() }, Kind::Other),
            ("programs unknown", Facts { programs: None, ..f.clone() }, Kind::Other),
            ("the clock", Facts { locked: Some(true), ..f.clone() }, Kind::Lock),
            ("password field", Facts { locked: Some(true), programs: run(false, true), ..f.clone() }, Kind::Lock),
            ("a prompt that was up when it was locked", Facts { locked: Some(true), programs: run(true, true), ..f.clone() }, Kind::Lock),
            ("Ctrl+Alt+Del", Facts { programs: run(false, true), ..f.clone() }, Kind::Lock),
            ("prompt", Facts { programs: run(true, false), ..f.clone() }, Kind::Prompt),
        ] {
            assert!(secure(&f), "{what}: the helper has to look");
            assert_eq!(alone(&f, p), Screen::closed(kind, Why::None), "{what}");
        }
        for n in [Notice::Locked, Notice::Changed] {
            assert_ne!(after(n).kind, Kind::Desktop);
        }
    }

    /// A program on the secure desktop that nobody knows is unknown, never the desktop.
    #[test]
    fn once_the_helper_runs_the_desktop_needs_its_word() {
        let (f, p) = (desktop(1, "S"), Policy::default());
        let says = |f: &Facts, v| screen(1, f, p, LOCK, Helper::Says(v));
        let open = View::Open { program: Program::Lock, pid: 5, prompt: 9 };
        for v in [None, Some(View::Unknown), Some(View::Other), Some(View::Blocked(Why::OtherWindow)), Some(open)] {
            assert_ne!(says(&f, v).kind, Kind::Desktop, "{v:?}");
            assert_eq!(says(&f, v).access, Access::None);
        }
        assert_eq!(says(&f, Some(View::Elsewhere { for_ms: 0 })), Screen::DESKTOP);
        for (f, may, good) in [
            (f.clone(), LOCK, Screen::closed(Kind::Lock, Why::Clock)),
            (Facts { saver_asks: false, ..f.clone() }, LOCK, Screen::DESKTOP),
            (f.clone(), Permissions::default(), Screen::closed(Kind::Lock, Why::NotAllowed)),
            (f.clone(), Permissions { prompts: true, lock: false }, Screen::closed(Kind::Lock, Why::NotAllowed)),
            (Facts { can_lock: false, ..f.clone() }, LOCK, Screen::closed(Kind::Lock, Why::Policy)),
            (Facts { can_lock: false, ..f.clone() }, Permissions::default(), Screen::closed(Kind::Lock, Why::Policy)),
            (Facts { can_lock: false, saver_asks: false, ..f.clone() }, Permissions::default(), Screen::DESKTOP),
            (Facts { locked: Some(true), ..f.clone() }, LOCK, Screen::closed(Kind::Lock, Why::Clock)),
            (Facts { locked: Some(true), ..f.clone() }, Permissions::default(), Screen::closed(Kind::Lock, Why::NotAllowed)),
            // The Ctrl+Alt+Del screen, or a prompt.
            (Facts { programs: run(false, true), ..f.clone() }, LOCK, Screen::closed(Kind::Lock, Why::None)),
            (Facts { programs: run(true, false), ..f.clone() }, LOCK, Screen::closed(Kind::Prompt, Why::None)),
        ] {
            assert_eq!(screen(1, &f, p, may, Helper::Says(Some(View::Saver))), good, "{f:?}");
        }
        let prompt = Facts { programs: run(true, false), ..f.clone() };
        assert_eq!(says(&prompt, Some(View::Elsewhere { for_ms: 999 })), Screen::closed(Kind::Prompt, Why::None), "it may be about to come up");
        assert_eq!(says(&prompt, Some(View::Elsewhere { for_ms: 1000 })), Screen::DESKTOP);
        for f in [Facts { locked: Some(true), ..f.clone() }, Facts { locked: Some(true), programs: run(true, false), ..f.clone() }, Facts { programs: run(false, true), ..f.clone() }] {
            assert_eq!(says(&f, Some(View::Elsewhere { for_ms: u32::MAX })).kind, Kind::Lock, "{f:?}");
        }
    }

    #[test]
    fn the_lock_screen_opens_when_all_agree() {
        let open = View::Open { program: Program::Lock, pid: 5, prompt: 9 };
        let locked = Facts { locked: Some(true), programs: run(false, true), confirmed: Some((Program::Lock, 5)), ..desktop(1, "S") };
        let see = |f: &Facts, may, v| screen(1, f, Policy::default(), may, Helper::Says(Some(v)));
        assert_eq!(see(&locked, LOCK, open), Screen::open(Kind::Lock, 9));
        assert_eq!(see(&Facts { can_lock: false, ..locked.clone() }, LOCK, open), Screen::closed(Kind::Lock, Why::Policy), "it couldn't be locked again");
        assert_eq!(see(&locked, Permissions { prompts: true, lock: false }, open), Screen::closed(Kind::Lock, Why::NotAllowed));
        for why in [Why::OtherWindow, Why::AccessibilityMenu] {
            assert_eq!(see(&locked, LOCK, View::Blocked(why)), Screen::closed(Kind::Lock, why));
        }
        for (what, f) in [
            ("the service found no such program", Facts { confirmed: None, ..locked.clone() }),
            ("another process", Facts { confirmed: Some((Program::Lock, 6)), ..locked.clone() }),
            ("another program", Facts { confirmed: Some((Program::Prompt, 5)), ..locked.clone() }),
            ("not locked: Ctrl+Alt+Del", Facts { locked: Some(false), ..locked.clone() }),
            ("Windows doesn't say", Facts { locked: None, ..locked.clone() }),
            ("Remote Desktop", Facts { remote: true, ..locked.clone() }),
            ("another session is at the screen", Facts { at_the_screen: Some(2), ..locked.clone() }),
        ] {
            assert_eq!(see(&f, LOCK, open).access, Access::None, "{what}");
        }
        assert_eq!(screen(1, &locked, Policy { secure_screens: Some(0), managed: false }, LOCK, Helper::Says(Some(open))), Screen::closed(Kind::Lock, Why::Policy));
    }

    #[test]
    fn a_prompt_opens_when_all_agree() {
        const PROMPTS: Permissions = Permissions { prompts: true, lock: false };
        let open = View::Open { program: Program::Prompt, pid: 5, prompt: 9 };
        let up = Facts { programs: run(true, false), confirmed: Some((Program::Prompt, 5)), ..desktop(1, "S") };
        let see = |f: &Facts, may, v| screen(1, f, Policy::default(), may, Helper::Says(Some(v)));
        for may in [PROMPTS, Permissions { prompts: true, lock: true }] {
            assert_eq!(see(&up, may, open), Screen::open(Kind::Prompt, 9));
        }
        for may in [LOCK, Permissions::default()] {
            assert_eq!(see(&up, may, open), Screen::closed(Kind::Prompt, Why::NotAllowed), "{may:?}");
        }
        // Nothing has to be locked again after a prompt, and the clock and the screen saver aren't there.
        for f in [Facts { can_lock: false, ..up.clone() }, Facts { clock: Some(PastClock::AnyKey), ..up.clone() }, Facts { saver_asks: false, ..up.clone() }] {
            assert_eq!(see(&f, PROMPTS, open), Screen::open(Kind::Prompt, 9), "{f:?}");
        }
        for why in [Why::OtherWindow, Why::AccessibilityMenu] {
            assert_eq!(see(&up, PROMPTS, View::Blocked(why)), Screen::closed(Kind::Prompt, why));
        }
        // Whose window it is has to be sure before anything is said about it, also about the permission.
        let unknown = Screen::closed(Kind::Other, Why::None);
        for (what, f) in [
            ("the service found no such program", Facts { confirmed: None, ..up.clone() }),
            ("another process", Facts { confirmed: Some((Program::Prompt, 6)), ..up.clone() }),
            ("another program", Facts { confirmed: Some((Program::Lock, 5)), ..up.clone() }),
            ("Windows doesn't say whether it is locked", Facts { locked: None, ..up.clone() }),
            ("nor which programs run", Facts { programs: None, ..up.clone() }),
            ("Remote Desktop", Facts { remote: true, ..up.clone() }),
            ("nobody is signed in", Facts { account: None, ..up.clone() }),
            ("no such program by its name", Facts { programs: run(false, false), ..up.clone() }),
        ] {
            for may in [PROMPTS, LOCK] {
                assert_eq!(see(&f, may, open), unknown, "{what}");
            }
        }
        assert_eq!(see(&Facts { at_the_screen: Some(2), ..up.clone() }, PROMPTS, open), Screen::closed(Kind::OtherSession, Why::None));
        // A prompt that is up while the PC gets locked, or beside the Ctrl+Alt+Del screen.
        for f in [Facts { locked: Some(true), ..up.clone() }, Facts { programs: run(true, true), ..up.clone() }] {
            for may in [PROMPTS, Permissions { prompts: true, lock: true }] {
                let s = see(&f, may, open);
                assert_eq!((s.kind, s.access), (Kind::Lock, Access::None), "{f:?}");
            }
        }
        // The lock screen's program doesn't get in through the permission for prompts.
        let lock = Facts { confirmed: Some((Program::Lock, 5)), ..up.clone() };
        assert_eq!(see(&lock, PROMPTS, View::Open { program: Program::Lock, pid: 5, prompt: 9 }), Screen::closed(Kind::Prompt, Why::None));
        for policy in [Policy { secure_screens: Some(0), managed: false }, Policy { secure_screens: None, managed: true }] {
            assert_eq!(screen(1, &up, policy, PROMPTS, Helper::Says(Some(open))), Screen::closed(Kind::Prompt, Why::Policy));
        }
        for h in [Helper::NotNeeded, Helper::Says(None), Helper::Says(Some(View::Unknown)), Helper::Says(Some(View::Other))] {
            assert_eq!(screen(1, &up, Policy::default(), PROMPTS, h), Screen::closed(Kind::Prompt, Why::None), "{h:?}");
        }
        // On the normal desktop it belongs to the ordinary Glide, whoever may do what.
        for may in [PROMPTS, LOCK] {
            assert_eq!(see(&up, may, View::Elsewhere { for_ms: AWAY as u32 - 1 }), Screen::closed(Kind::Prompt, Why::None));
            assert_eq!(see(&up, may, View::Elsewhere { for_ms: AWAY as u32 }), Screen::DESKTOP);
        }
    }

    #[test]
    fn the_clock() {
        let clock = Facts { locked: Some(true), clock: Some(PastClock::AnyKey), ..desktop(1, "S") };
        let see = |f: &Facts, may| screen(1, f, Policy::default(), may, Helper::Says(Some(View::Elsewhere { for_ms: 0 })));
        assert_eq!(see(&clock, LOCK), Screen::closed(Kind::Lock, Why::Clock));
        assert_eq!(see(&clock, Permissions::default()), Screen::closed(Kind::Lock, Why::NotAllowed));
        for (c, why) in [(Some(PastClock::Attention), Why::Clock), (Some(PastClock::AtThePc), Why::ClockNeedsPc), (None, Why::None)] {
            assert_eq!(see(&Facts { clock: c, ..clock.clone() }, LOCK), Screen::closed(Kind::Lock, why));
        }
        // Names of programs say nothing: any program can have them.
        assert_eq!(see(&Facts { programs: run(true, true), ..clock.clone() }, LOCK).why, Why::Clock);
        assert_eq!(see(&Facts { locked: Some(false), programs: run(false, true), ..clock.clone() }, LOCK).why, Why::None);
        for v in [None, Some(View::Unknown), Some(View::Other)] {
            assert_eq!(screen(1, &clock, Policy::default(), LOCK, Helper::Says(v)).why, Why::None, "nobody knows whether it is the clock");
        }
    }

    #[test]
    fn the_policy_forbids_and_a_managed_pc_has_to_allow() {
        let p = |secure_screens, managed| Policy { secure_screens, managed };
        for (policy, allows) in [(p(None, false), true), (p(None, true), false), (p(Some(1), false), true), (p(Some(1), true), true), (p(Some(0), false), false), (p(Some(2), false), false)] {
            assert_eq!(policy.allows(), allows, "{policy:?}");
        }
        let locked = Facts { locked: Some(true), ..desktop(1, "S") };
        assert_eq!(alone(&locked, p(Some(0), false)), Screen::closed(Kind::Lock, Why::Policy));
        // Which screen it is stays true: the viewer relies on that for its normal session.
        assert_eq!(alone(&desktop(1, "S"), p(Some(0), false)), Screen::DESKTOP);
    }
}

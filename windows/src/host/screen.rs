//! What the host's screen shows (PROTOCOL.md §3.7) and when the viewer is told: platform
//! independent, so another host can use it. The Windows check is `host::win::desktop`.

use crate::protocol::{HostMsg, HOST_ACCESS_INPUT, HOST_ACCESS_SHOWN, HOST_ACCESS_UNSURE, HOST_SCREEN_ADMIN_PROMPT, HOST_SCREEN_DESKTOP, HOST_SCREEN_LOCK, HOST_SCREEN_OTHER_SESSION, HOST_SCREEN_PROTECTED};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Desktop,
    /// An administrator approval prompt.
    AdminPrompt,
    /// The lock or sign-in screen.
    Lock,
    /// The first part of Windows' lock screen: the clock, which it draws on the normal desktop. The
    /// stream shows it, but the viewer sends no input: whoever starts to type a password there
    /// would send its first keys to a place where the user's programs can read them.
    LockClock,
    /// A protected screen, and it isn't clear which.
    Protected,
    /// This user's session isn't the one at the screen (*Switch user*).
    OtherSession,
}

impl Screen {
    fn wire(self) -> u8 {
        match self {
            Screen::Desktop => HOST_SCREEN_DESKTOP,
            Screen::AdminPrompt => HOST_SCREEN_ADMIN_PROMPT,
            Screen::Lock | Screen::LockClock => HOST_SCREEN_LOCK,
            Screen::Protected => HOST_SCREEN_PROTECTED,
            Screen::OtherSession => HOST_SCREEN_OTHER_SESSION,
        }
    }

    /// The computer is locked, or someone else is at its screen: nothing that was copied before may
    /// be taken from it. An administrator prompt doesn't lock it.
    pub fn locked(self) -> bool {
        matches!(self, Screen::Lock | Screen::LockClock | Screen::OtherSession)
    }

    /// For the log: "this PC shows …".
    pub fn describe(self) -> &'static str {
        match self {
            Screen::Desktop => "the desktop",
            Screen::AdminPrompt => "an administrator prompt",
            Screen::Lock => "its lock or sign-in screen",
            Screen::LockClock => "the clock of its lock screen",
            Screen::Protected => "a protected screen",
            Screen::OtherSession => "another session than this user's",
        }
    }
}

/// A viewer that was told nothing else than the desktop hears about these only once they lasted this long:
/// - an unclear screen: the desktop switches a moment before the program that explains it runs;
/// - a lock screen it can't see: while Windows locks, the protected screen is up for about 0.3 s.
///   Then the clock appears, which Windows draws on the normal desktop, and the protected screen
///   is back only for the password.
const SETTLES_IN: Duration = Duration::from_millis(400);

/// One session's view of the screen: what was seen last and what the viewer was told.
pub struct ScreenState {
    seen: Screen,
    /// And whether that was certain. None = nothing yet.
    told: Option<(Screen, bool)>,
    unsettled_since: Option<Instant>,
    /// The stream shows the lock screen, and input reaches it.
    lock_usable: bool,
}

impl ScreenState {
    pub fn new(lock_usable: bool) -> ScreenState {
        ScreenState { seen: Screen::Desktop, told: None, unsettled_since: None, lock_usable }
    }

    pub fn seen(&self) -> Screen {
        self.seen
    }

    /// Whether the viewer sees this screen and its input arrives there. On Windows neither the
    /// picture nor input gets past the desktop yet (WINDOWS_HOST.md, known limits).
    pub fn usable(&self, s: Screen) -> bool {
        s == Screen::Desktop || s == Screen::Lock && self.lock_usable
    }

    /// Records what the screen shows now. Some = tell the viewer. `certain`: this computer can tell, and the
    /// viewer may know. Until then it hears nothing; later it hears that the desktop isn't certain any more.
    pub fn observe(&mut self, now_shows: Screen, certain: bool, now: Instant) -> Option<HostMsg> {
        self.seen = now_shows;
        let at_desktop = self.told.is_none_or(|(s, _)| s == Screen::Desktop);
        if now_shows == Screen::Protected || now_shows == Screen::Lock && !self.lock_usable {
            let since = *self.unsettled_since.get_or_insert(now);
            if at_desktop && now.duration_since(since) < SETTLES_IN {
                return None;
            }
        } else {
            self.unsettled_since = None;
        }
        // Already told about some protected screen: keep that until it is clear what this is.
        let says = (now_shows, certain || now_shows != Screen::Desktop);
        if self.told == Some(says) || now_shows == Screen::Protected && !at_desktop || self.told.is_none() && !certain {
            return None;
        }
        self.told = Some(says);
        let access = match now_shows {
            Screen::Desktop if !certain => HOST_ACCESS_SHOWN | HOST_ACCESS_INPUT | HOST_ACCESS_UNSURE,
            s if self.usable(s) => HOST_ACCESS_SHOWN | HOST_ACCESS_INPUT,
            Screen::LockClock => HOST_ACCESS_SHOWN,
            _ => 0,
        };
        Some(HostMsg::HostState { screen: now_shows.wire(), access })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(screen: u8, access: u8) -> Option<HostMsg> {
        Some(HostMsg::HostState { screen, access })
    }

    #[test]
    fn tells_the_viewer_once_per_change() {
        let mut s = ScreenState::new(false);
        let t = Instant::now();
        assert_eq!(s.observe(Screen::Desktop, true, t), state(0, 3), "also at the start");
        assert_eq!(s.observe(Screen::Desktop, true, t), None);
        assert_eq!(s.observe(Screen::AdminPrompt, true, t), state(1, 0));
        assert_eq!(s.observe(Screen::AdminPrompt, true, t), None);
        assert_eq!(s.seen(), Screen::AdminPrompt);
        assert_eq!(s.observe(Screen::Lock, true, t), state(2, 0));
        assert_eq!(s.observe(Screen::OtherSession, true, t), state(4, 0));
        assert_eq!(s.observe(Screen::Desktop, true, t), state(0, 3));
        assert_eq!(s.observe(Screen::Desktop, true, t), None);
    }

    #[test]
    fn a_host_that_cannot_tell_stays_silent() {
        let t = Instant::now();
        let mut s = ScreenState::new(true);
        for x in [Screen::Desktop, Screen::Lock, Screen::Desktop] {
            assert_eq!(s.observe(x, false, t), None);
        }
        // Later it can, and then no longer.
        assert_eq!(s.observe(Screen::Desktop, true, t), state(0, 3));
        assert_eq!(s.observe(Screen::Desktop, false, t), state(0, 7));
        assert_eq!(s.observe(Screen::Desktop, false, t), None);
        // What is in the viewer's way is told in any case, and stays until there is an answer.
        assert_eq!(s.observe(Screen::Lock, false, t), state(2, 3));
        assert_eq!(s.observe(Screen::Lock, true, t), None);
        assert_eq!(s.observe(Screen::Desktop, false, t), state(0, 7));
        assert_eq!(s.observe(Screen::Desktop, true, t), state(0, 3));
    }

    #[test]
    fn a_lock_screen_the_viewer_can_unlock() {
        let mut s = ScreenState::new(true);
        let t = Instant::now();
        assert_eq!(s.observe(Screen::Lock, true, t), state(2, 3));
        assert_eq!(s.observe(Screen::OtherSession, true, t), state(4, 0));
        assert_eq!(s.observe(Screen::Desktop, true, t), state(0, 3));
    }

    #[test]
    fn an_unclear_screen_waits_for_its_name() {
        let mut s = ScreenState::new(false);
        let t = Instant::now();
        let ms = Duration::from_millis;
        // The desktop switched before the prompt's program was seen: only the prompt is reported.
        assert_eq!(s.observe(Screen::Protected, true, t), None);
        assert_eq!(s.seen(), Screen::Protected, "the host itself reacts at once");
        assert_eq!(s.observe(Screen::AdminPrompt, true, t + ms(250)), state(1, 0));
        // The prompt's program ended, the desktop isn't back yet: no second message.
        assert_eq!(s.observe(Screen::Protected, true, t + ms(5000)), None);
        assert_eq!(s.observe(Screen::Desktop, true, t + ms(5250)), state(0, 3));
        // It never gets a name: reported as it is, counted from this time, not the last.
        assert_eq!(s.observe(Screen::Protected, true, t + ms(6000)), None);
        assert_eq!(s.observe(Screen::Protected, true, t + ms(6250)), None);
        assert_eq!(s.observe(Screen::Protected, true, t + ms(6500)), state(3, 0));
        assert_eq!(s.observe(Screen::Protected, true, t + ms(6750)), None);
        // It went away unnoticed by the viewer: nothing to take back.
        assert_eq!(s.observe(Screen::Desktop, true, t + ms(7000)), state(0, 3));
        assert_eq!(s.observe(Screen::Protected, true, t + ms(8000)), None);
        assert_eq!(s.observe(Screen::Desktop, true, t + ms(8250)), None);
    }

    /// The order and times seen on Windows when someone locks the PC and then goes to sign in.
    #[test]
    fn locking_windows_does_not_flash_a_notice() {
        let mut s = ScreenState::new(false);
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(s.observe(Screen::Lock, true, t), None);
        assert_eq!(s.seen(), Screen::Lock, "the host itself reacts at once");
        assert_eq!(s.observe(Screen::Lock, true, t + ms(250)), None);
        assert_eq!(s.observe(Screen::Desktop, true, t + ms(500)), state(0, 3), "the clock, on the normal desktop");
        // The password screen stays: reported, counted from when it came up.
        assert_eq!(s.observe(Screen::Protected, true, t + ms(8000)), None);
        assert_eq!(s.observe(Screen::Lock, true, t + ms(8250)), None);
        assert_eq!(s.observe(Screen::Lock, true, t + ms(8500)), state(2, 0));
        assert_eq!(s.observe(Screen::Lock, true, t + ms(8750)), None);
        assert_eq!(s.observe(Screen::Desktop, true, t + ms(9000)), state(0, 3));
        // Locked while a prompt is up: the viewer already shows a notice, so it changes at once.
        assert_eq!(s.observe(Screen::AdminPrompt, true, t + ms(9250)), state(1, 0));
        assert_eq!(s.observe(Screen::Lock, true, t + ms(9500)), state(2, 0));
    }

    #[test]
    fn the_clock_is_shown_but_takes_no_input() {
        let mut s = ScreenState::new(false);
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert!(!s.usable(Screen::LockClock), "so the host releases what is held and drops new presses");
        // Windows shows the protected screen for a moment, then the clock, then the password screen.
        assert_eq!(s.observe(Screen::Lock, true, t), None);
        assert_eq!(s.observe(Screen::LockClock, true, t + ms(250)), state(2, 1));
        assert_eq!(s.observe(Screen::LockClock, true, t + ms(500)), None);
        assert_eq!(s.observe(Screen::Lock, true, t + ms(8000)), state(2, 0));
        assert_eq!(s.observe(Screen::Desktop, true, t + ms(12000)), state(0, 3));
    }
}

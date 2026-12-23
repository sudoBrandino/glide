//! What the host's screen shows (PROTOCOL.md §3.7) and when the viewer is told: platform
//! independent, so another host can use it. The Windows check is `host::win::desktop`.

use crate::protocol::{HostMsg, HOST_ACCESS_INPUT, HOST_ACCESS_SHOWN, HOST_SCREEN_ADMIN_PROMPT, HOST_SCREEN_DESKTOP, HOST_SCREEN_LOCK, HOST_SCREEN_OTHER_SESSION, HOST_SCREEN_PROTECTED};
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

/// A viewer that still shows the desktop hears about these only once they lasted this long:
/// - an unclear screen: the desktop switches a moment before the program that explains it runs;
/// - a lock screen it can't see: while Windows locks, the protected screen is up for about 0.3 s.
///   Then the clock appears, which Windows draws on the normal desktop, and the protected screen
///   is back only for the password.
const SETTLES_IN: Duration = Duration::from_millis(400);

/// One session's view of the screen: what was seen last and what the viewer was told.
pub struct ScreenState {
    seen: Screen,
    told: Screen,
    unsettled_since: Option<Instant>,
    /// The stream shows the lock screen, and input reaches it.
    lock_usable: bool,
}

impl ScreenState {
    /// Every session starts at the desktop (§3.7).
    pub fn new(lock_usable: bool) -> ScreenState {
        ScreenState { seen: Screen::Desktop, told: Screen::Desktop, unsettled_since: None, lock_usable }
    }

    pub fn seen(&self) -> Screen {
        self.seen
    }

    /// Whether the viewer sees this screen and its input arrives there. On Windows neither the
    /// picture nor input gets past the desktop yet (WINDOWS_HOST.md, known limits).
    pub fn usable(&self, s: Screen) -> bool {
        s == Screen::Desktop || s == Screen::Lock && self.lock_usable
    }

    /// Whether nothing the viewer presses or types may be passed on. The other screens that aren't
    /// usable refuse input themselves; at the clock Windows would take it. The password screen counts
    /// too, because the clock can follow it between two looks at the screen.
    pub fn refuses_input(&self, s: Screen) -> bool {
        matches!(s, Screen::Lock | Screen::LockClock) && !self.usable(s)
    }

    /// Records what the screen shows now. Some = tell the viewer.
    pub fn observe(&mut self, now_shows: Screen, now: Instant) -> Option<HostMsg> {
        self.seen = now_shows;
        if now_shows == Screen::Protected || now_shows == Screen::Lock && !self.lock_usable {
            let since = *self.unsettled_since.get_or_insert(now);
            if self.told == Screen::Desktop && now.duration_since(since) < SETTLES_IN {
                return None;
            }
        } else {
            self.unsettled_since = None;
        }
        // Already told about some protected screen: keep that until it is clear what this is.
        if self.told == now_shows || now_shows == Screen::Protected && self.told != Screen::Desktop {
            return None;
        }
        self.told = now_shows;
        let access = match now_shows {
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
        assert_eq!(s.observe(Screen::Desktop, t), None, "the viewer assumes the desktop");
        assert_eq!(s.observe(Screen::AdminPrompt, t), state(1, 0));
        assert_eq!(s.observe(Screen::AdminPrompt, t), None);
        assert_eq!(s.seen(), Screen::AdminPrompt);
        assert_eq!(s.observe(Screen::Lock, t), state(2, 0));
        assert_eq!(s.observe(Screen::OtherSession, t), state(4, 0));
        assert_eq!(s.observe(Screen::Desktop, t), state(0, 3));
        assert_eq!(s.observe(Screen::Desktop, t), None);
    }

    #[test]
    fn a_lock_screen_the_viewer_can_unlock() {
        let mut s = ScreenState::new(true);
        let t = Instant::now();
        assert_eq!(s.observe(Screen::Lock, t), state(2, 3));
        assert_eq!(s.observe(Screen::OtherSession, t), state(4, 0));
        assert_eq!(s.observe(Screen::Desktop, t), state(0, 3));
    }

    #[test]
    fn an_unclear_screen_waits_for_its_name() {
        let mut s = ScreenState::new(false);
        let t = Instant::now();
        let ms = Duration::from_millis;
        // The desktop switched before the prompt's program was seen: only the prompt is reported.
        assert_eq!(s.observe(Screen::Protected, t), None);
        assert_eq!(s.seen(), Screen::Protected, "the host itself reacts at once");
        assert_eq!(s.observe(Screen::AdminPrompt, t + ms(250)), state(1, 0));
        // The prompt's program ended, the desktop isn't back yet: no second message.
        assert_eq!(s.observe(Screen::Protected, t + ms(5000)), None);
        assert_eq!(s.observe(Screen::Desktop, t + ms(5250)), state(0, 3));
        // It never gets a name: reported as it is, counted from this time, not the last.
        assert_eq!(s.observe(Screen::Protected, t + ms(6000)), None);
        assert_eq!(s.observe(Screen::Protected, t + ms(6250)), None);
        assert_eq!(s.observe(Screen::Protected, t + ms(6500)), state(3, 0));
        assert_eq!(s.observe(Screen::Protected, t + ms(6750)), None);
        // It went away unnoticed by the viewer: nothing to take back.
        assert_eq!(s.observe(Screen::Desktop, t + ms(7000)), state(0, 3));
        assert_eq!(s.observe(Screen::Protected, t + ms(8000)), None);
        assert_eq!(s.observe(Screen::Desktop, t + ms(8250)), None);
    }

    /// The order and times seen on Windows when someone locks the PC and then goes to sign in.
    #[test]
    fn locking_windows_does_not_flash_a_notice() {
        let mut s = ScreenState::new(false);
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(s.observe(Screen::Lock, t), None);
        assert_eq!(s.seen(), Screen::Lock, "the host itself reacts at once");
        assert_eq!(s.observe(Screen::Lock, t + ms(250)), None);
        assert_eq!(s.observe(Screen::Desktop, t + ms(500)), None, "the clock, on the normal desktop");
        // The password screen stays: reported, counted from when it came up.
        assert_eq!(s.observe(Screen::Protected, t + ms(8000)), None);
        assert_eq!(s.observe(Screen::Lock, t + ms(8250)), None);
        assert_eq!(s.observe(Screen::Lock, t + ms(8500)), state(2, 0));
        assert_eq!(s.observe(Screen::Lock, t + ms(8750)), None);
        assert_eq!(s.observe(Screen::Desktop, t + ms(9000)), state(0, 3));
        // Locked while a prompt is up: the viewer already shows a notice, so it changes at once.
        assert_eq!(s.observe(Screen::AdminPrompt, t + ms(9250)), state(1, 0));
        assert_eq!(s.observe(Screen::Lock, t + ms(9500)), state(2, 0));
    }

    #[test]
    fn the_clock_is_shown_but_takes_no_input() {
        let mut s = ScreenState::new(false);
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert!(!s.usable(Screen::LockClock), "so the host releases what is held");
        assert!(s.refuses_input(Screen::LockClock) && s.refuses_input(Screen::Lock));
        assert!(!s.refuses_input(Screen::Desktop) && !ScreenState::new(true).refuses_input(Screen::Lock));
        // Windows shows the protected screen for a moment, then the clock, then the password screen.
        assert_eq!(s.observe(Screen::Lock, t), None);
        assert_eq!(s.observe(Screen::LockClock, t + ms(250)), state(2, 1));
        assert_eq!(s.observe(Screen::LockClock, t + ms(500)), None);
        assert_eq!(s.observe(Screen::Lock, t + ms(8000)), state(2, 0));
        assert_eq!(s.observe(Screen::Desktop, t + ms(12000)), state(0, 3));
    }
}

//! Which of the session's windows has the keyboard. On its way from one of them to the next it may be
//! nowhere for a moment: each window has its own line to the desktop.

use std::time::{Duration, Instant};

/// If no other window of the session has it by then, it went elsewhere.
const BETWEEN: Duration = Duration::from_millis(50);
/// How long after a window asked for the desktop's shortcuts GNOME's question can still be on its way. It
/// looks up an earlier answer first.
const ASKING: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub struct Focus {
    /// `Win::id`
    pub window: Option<u32>,
    /// When it left the last one, with nothing held.
    left: Option<Instant>,
}

impl Focus {
    /// It came to this window. `held`: a key or a button is down. True: that has to be let go of.
    pub fn came(&mut self, id: u32, held: bool) -> bool {
        self.left = None;
        self.window.replace(id).is_some_and(|before| before != id) && held
    }

    /// It left this window: the next one may have said first that it has it. True as for `came`.
    pub fn went(&mut self, id: u32, held: bool, now: Instant) -> bool {
        if self.window != Some(id) {
            return false;
        }
        self.window = None;
        self.left = (!held).then_some(now);
        held
    }

    /// The window it was in is gone.
    pub fn lost(&mut self) {
        *self = Focus::default();
    }

    /// It may be on its way to the next window.
    pub fn is_between(&self) -> bool {
        self.left.is_some()
    }

    /// Whether controllers play. `was`: they did. `here`: the window with the keyboard lets them. On the way
    /// to the next window it stays as it was: it may go to another app instead.
    pub fn plays(&self, was: bool, here: impl FnOnce(u32) -> bool) -> bool {
        if self.is_between() { was } else { self.window.is_some_and(here) }
    }

    /// True once: it went elsewhere.
    pub fn is_over(&mut self, now: Instant) -> bool {
        self.left.take_if(|t| now.saturating_duration_since(*t) >= BETWEEN).is_some()
    }

    /// How long until `is_over` has to be asked.
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.left.map(|t| (t + BETWEEN).saturating_duration_since(now))
    }
}

/// Which window asked for the desktop's shortcuts last. GNOME asks the user about each window, a moment later:
/// if the next window came to the front in between and asked too, one question would cover the other.
#[derive(Debug, Default)]
pub struct Shortcuts {
    asked: Option<(u32, Instant)>,
}

impl Shortcuts {
    /// Whether this window, which has the keyboard, may ask now. True counts as asked.
    /// An open question takes the keyboard from every window, so nobody comes here until it is answered.
    pub fn ask(&mut self, id: u32, now: Instant) -> bool {
        let free = self.asked.is_none_or(|(by, at)| by == id || now.saturating_duration_since(at) >= ASKING);
        if free {
            self.asked = Some((id, now));
        }
        free
    }

    /// This window has them. A refusal isn't told: then the others wait for `ASKING`.
    pub fn got(&mut self, id: u32) {
        self.asked.take_if(|(by, _)| *by == id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_window_asks_for_shortcuts_at_a_time() {
        let (mut s, t) = (Shortcuts::default(), Instant::now());
        assert!(s.ask(1, t));
        // The next window has the keyboard before the question about the first is there.
        assert!(!s.ask(2, t) && !s.ask(2, t + ASKING / 2));
        // Another window's answer isn't the one it waits for.
        s.got(2);
        assert!(!s.ask(2, t + ASKING / 2));
        s.got(1);
        assert!(s.ask(2, t + ASKING / 2) && !s.ask(1, t + ASKING / 2));
        // Refused: nobody says so.
        assert!(!s.ask(1, t + ASKING) && s.ask(1, t + ASKING / 2 + ASKING));
        // The same window again, after it gave them back.
        assert!(s.ask(1, t + ASKING / 2 + ASKING));
    }

    #[test]
    fn from_window_to_window() {
        let (mut f, t) = (Focus::default(), Instant::now());
        assert!(!f.came(1, false));
        // The next one says it first, or the last one does: nothing ends.
        assert!(!f.came(2, false) && !f.went(1, false, t));
        assert_eq!((f.window, f.is_between()), (Some(2), false));
        assert!(!f.went(2, false, t) && f.is_between() && !f.is_over(t));
        assert!(!f.came(1, false) && !f.is_between() && !f.is_over(t + BETWEEN));
        assert_eq!(f.window, Some(1));
        // A click in the next window before that has the keyboard is its own.
        assert!(!f.went(1, false, t) && !f.came(2, true));
        assert_eq!((f.window, f.due_in(t)), (Some(2), None));
    }

    #[test]
    fn controllers_stay_as_they_were_on_the_way() {
        let (mut f, t) = (Focus::default(), Instant::now());
        assert!(!f.plays(true, |_| true), "no window has the keyboard");
        f.came(1, false);
        assert!(f.plays(false, |id| id == 1) && !f.plays(true, |id| id == 2));
        f.went(1, false, t);
        // A menu was open: they don't start because the keyboard goes to another app.
        assert!(f.plays(true, |_| false) && !f.plays(false, |_| true));
        assert!(f.is_over(t + BETWEEN) && !f.plays(true, |_| true));
    }

    #[test]
    fn to_another_app() {
        let (mut f, t) = (Focus::default(), Instant::now());
        f.came(1, false);
        f.went(1, false, t);
        assert_eq!(f.due_in(t + BETWEEN / 2), Some(BETWEEN / 2));
        assert!(!f.is_over(t + BETWEEN / 2) && f.is_over(t + BETWEEN) && !f.is_over(t + BETWEEN));
        // With something held there is no waiting: its release goes elsewhere.
        f.came(1, false);
        assert!(f.went(1, true, t) && !f.is_between());
        f.came(1, false);
        assert!(f.came(2, true));
        f.lost();
        assert_eq!((f.window, f.is_between()), (None, false));
    }
}

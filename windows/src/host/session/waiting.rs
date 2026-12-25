//! What waits while this computer takes no input from the viewer for a moment (`InputSink::hold`): the input, and
//! what has to stay behind it. Everything else goes on meanwhile.

use super::Hold;
use crate::host::stream::{Action, InputEvent, StreamAction};
use std::collections::{HashSet, VecDeque};

/// From so many on, only the last of several pointer moves in a row is kept. Before that all are: they may draw.
const MANY: usize = 1000;
/// No more than this. What doesn't fit is lost, and in the end everything is let go of.
const MOST: usize = 4000;

#[derive(Default)]
pub struct Waiting {
    /// With `Hold::turn` when they came.
    all: VecDeque<(u32, Action)>,
    too_many: bool,
    /// Keys the desktop has down, by what was passed on.
    down: HashSet<u16>,
}

/// Ctrl, Shift, Alt and the Windows or Command key. The desktop repeats every other key while it is down.
const MODIFIERS: std::ops::RangeInclusive<u16> = 0xE0..=0xE7;

fn input(a: &Action) -> Option<&InputEvent> {
    match a {
        Action::Input(ev) => Some(ev),
        Action::Stream(StreamAction::Data(_, a)) => input(a),
        _ => None,
    }
}

/// The pointer goes to another place on the same display.
fn moves_on(before: &Action, a: &Action) -> bool {
    match (before, a) {
        (Action::Input(InputEvent::MouseMove { .. }), Action::Input(InputEvent::MouseMove { .. })) => true,
        (Action::Stream(StreamAction::Data(s, before)), Action::Stream(StreamAction::Data(t, a))) => s == t && moves_on(before, a),
        _ => false,
    }
}

impl Waiting {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// Something from the viewer. Gives back what doesn't have to wait.
    pub fn takes(&mut self, a: Action, hold: impl FnOnce() -> Hold) -> Option<Action> {
        let is_input = input(&a).is_some();
        if self.is_empty() && !is_input {
            return Some(a);
        }
        let behind = match &a {
            // They change what the input before them would do.
            Action::Power(_) | Action::Privacy(_) | Action::SelectDisplay(_) | Action::DisplayPreference(_) | Action::Stream(StreamAction::Close(_)) => true,
            Action::Stream(StreamAction::Open { stream, .. } | StreamAction::Focus(stream) | StreamAction::Data(stream, _)) => {
                is_input || self.all.iter().any(|(_, w)| *w == Action::Stream(StreamAction::Close(*stream)))
            }
            _ => is_input,
        };
        if !behind {
            return Some(a);
        }
        let hold = hold();
        // A release with nothing before it: the pause is there to find out who presses something.
        if self.is_empty() && (!hold.on || input(&a).is_some_and(|ev| ev.only_releases())) {
            return Some(self.passed(a));
        }
        if let Action::Input(InputEvent::Key { usage, down }) = a {
            // It would be typed again and again until its release came through.
            if self.down.contains(&usage) && !MODIFIERS.contains(&usage) {
                return (!down).then(|| self.passed(a));
            }
        }
        if self.all.len() >= MANY && self.all.back().is_some_and(|(_, last)| moves_on(last, &a)) {
            self.all.pop_back();
        }
        if self.all.len() < MOST {
            self.all.push_back((hold.turn, a));
        } else if is_input {
            self.too_many = true;
        } else {
            return Some(a);
        }
        None
    }

    fn passed(&mut self, a: Action) -> Action {
        match a {
            Action::Input(InputEvent::Key { usage, down: true }) => drop(self.down.insert(usage)),
            Action::Input(InputEvent::Key { usage, down: false }) => drop(self.down.remove(&usage)),
            Action::Input(InputEvent::ReleaseAll) => self.down.clear(),
            _ => {}
        }
        a
    }

    /// The next one whose turn it is now.
    pub fn next(&mut self, hold: impl FnOnce() -> Hold) -> Option<Action> {
        if self.is_empty() {
            return None;
        }
        let hold = hold();
        if hold.on {
            return None;
        }
        while let Some((turn, a)) = self.all.pop_front() {
            if turn == hold.turn || input(&a).is_none_or(|ev| ev.only_releases()) {
                if self.is_empty() && std::mem::take(&mut self.too_many) {
                    self.all.push_back((hold.turn, Action::Input(InputEvent::ReleaseAll)));
                }
                return Some(self.passed(a));
            }
        }
        std::mem::take(&mut self.too_many).then_some(Action::Input(InputEvent::ReleaseAll))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Hold = Hold { on: true, turn: 0 };
    const OFF: Hold = Hold { on: false, turn: 0 };

    fn key(usage: u16, down: bool) -> Action {
        Action::Input(InputEvent::Key { usage, down })
    }

    fn moved(x: f32) -> Action {
        Action::Input(InputEvent::MouseMove { x, y: 0.0 })
    }

    fn on(stream: u8, a: Action) -> Action {
        Action::Stream(StreamAction::Data(stream, Box::new(a)))
    }

    fn rest(w: &mut Waiting, hold: Hold) -> Vec<Action> {
        std::iter::from_fn(|| w.next(|| hold)).collect()
    }

    #[test]
    fn input_waits_in_order_and_the_rest_goes_on() {
        let mut w = Waiting::default();
        assert_eq!(w.takes(key(4, true), || OFF), Some(key(4, true)), "nothing is held back");
        assert_eq!(w.takes(Action::Power(1), || ON), Some(Action::Power(1)), "nothing before it waits");
        let all = [key(7, true), moved(0.1), moved(0.2), on(2, moved(0.3)), Action::SelectDisplay(2), key(5, true), key(5, false), Action::Power(1), Action::Input(InputEvent::ReleaseAll)];
        for a in &all {
            assert_eq!(w.takes(a.clone(), || ON), None);
        }
        for a in [Action::Pong { client_time_us: 1 }, Action::RequestKeyframe, Action::ClipboardSwitch(true), on(2, Action::RequestKeyframe)] {
            assert_eq!(w.takes(a.clone(), || ON), Some(a));
        }
        assert_eq!(w.next(|| ON), None);
        assert_eq!(w.next(|| OFF), Some(all[0].clone()));
        // Later input stays behind the earlier one.
        assert_eq!(w.takes(key(6, true), || OFF), None);
        assert_eq!(rest(&mut w, OFF), [&all[1..], &[key(6, true)]].concat());
        assert!(w.is_empty());
    }

    #[test]
    fn a_stream_that_closes_keeps_its_input_and_opens_after_that() {
        let mut w = Waiting::default();
        let all = [on(2, moved(0.3)), Action::Stream(StreamAction::Close(2)), Action::Stream(StreamAction::Open { stream: 2, display: 3, view_w: None }), on(2, Action::RequestKeyframe)];
        for a in &all {
            assert_eq!(w.takes(a.clone(), || ON), None);
        }
        let other = Action::Stream(StreamAction::Open { stream: 3, display: 4, view_w: None });
        assert_eq!(w.takes(other.clone(), || ON), Some(other));
        assert_eq!(rest(&mut w, OFF), all);
    }

    #[test]
    fn a_locked_computer_gets_only_the_releases() {
        let mut w = Waiting::default();
        for a in [key(5, true), moved(0.5), Action::Power(1), key(5, false)] {
            assert_eq!(w.takes(a, || ON), None);
        }
        assert_eq!(rest(&mut w, Hold { on: false, turn: 1 }), [Action::Power(1), key(5, false)]);
    }

    /// Otherwise the desktop would type it again and again.
    #[test]
    fn a_key_that_is_down_already_is_let_go_of_at_once() {
        const SHIFT: u16 = 0xE1;
        let mut w = Waiting::default();
        for a in [key(SHIFT, true), key(4, true), key(5, true)] {
            assert_eq!(w.takes(a.clone(), || OFF), Some(a));
        }
        assert_eq!(w.takes(key(5, false), || ON), Some(key(5, false)), "nothing waits");
        assert_eq!(w.takes(key(6, true), || ON), None);
        assert_eq!(w.takes(key(4, true), || ON), None, "the viewer's own repeat");
        assert_eq!(w.takes(key(4, false), || ON), Some(key(4, false)));
        // Pressed again it waits, and so does Shift: the keys before it need it.
        for a in [key(4, true), key(4, false), key(SHIFT, false)] {
            assert_eq!(w.takes(a, || ON), None);
        }
        assert_eq!(rest(&mut w, OFF), [key(6, true), key(4, true), key(4, false), key(SHIFT, false)]);
        assert_eq!(w.takes(key(SHIFT, false), || ON), Some(key(SHIFT, false)));
    }

    #[test]
    fn it_never_gets_too_long_and_nothing_stays_pressed() {
        let mut w = Waiting::default();
        for n in 0..100_000 {
            assert_eq!(w.takes(moved(n as f32 / 1e5), || ON), None);
        }
        assert_eq!(w.all.len(), MANY);
        assert_eq!(w.all.back().unwrap().1, moved(0.99999));
        for n in 0..10_000 {
            assert_eq!(w.takes(key(4 + n % 9, n % 2 == 0), || ON), None);
        }
        assert_eq!(w.all.len(), MOST);
        assert_eq!(w.takes(Action::Power(1), || ON), Some(Action::Power(1)));
        let all = rest(&mut w, OFF);
        assert_eq!((all.len(), all.last()), (MOST + 1, Some(&Action::Input(InputEvent::ReleaseAll))));
        assert_eq!(w.takes(key(4, true), || ON), None);
        assert_eq!(rest(&mut w, OFF), [key(4, true)], "that was once");
        // Also when nothing else is left.
        for n in 0..=2 * MOST {
            w.takes(key(4 + n as u16 % 9, true), || ON);
        }
        assert_eq!(rest(&mut w, Hold { on: false, turn: 1 }), [Action::Input(InputEvent::ReleaseAll)]);
    }
}

//! What waits while this computer takes no input from the viewer for a moment (`InputSink::hold`): the input, and
//! what has to stay behind it. Everything else goes on meanwhile.

use super::{Control, Hold, InputSink};
use crate::host::stream::{Action, InputEvent, StreamAction};
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

/// From so many on, only the last of several pointer moves in a row is kept. Before that all are: they may draw.
const MANY: usize = 1000;
/// No more input than this. What doesn't fit is lost, and in the end everything is let go of.
const MOST: usize = 4000;

#[derive(Default)]
pub struct Waiting {
    /// With `Hold::turn` when they came.
    all: VecDeque<(u32, Action)>,
    too_many: bool,
}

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

/// The pointer or the wheel: typed text goes to the same place whatever they do.
fn points(ev: &InputEvent) -> bool {
    matches!(ev, InputEvent::MouseMove { .. } | InputEvent::MouseDelta { .. } | InputEvent::Wheel { .. })
}

/// Whether the viewer's input has to wait now. If that has just begun, the computer is told.
pub fn hold<I: InputSink>(sink: &Mutex<I>, control: &Control) -> Hold {
    let mut sink = sink.lock().unwrap_or_else(|e| e.into_inner());
    let hold = sink.hold();
    if !control.holds.swap(hold.on, Ordering::SeqCst) && hold.on {
        sink.hold_begins();
    }
    hold
}

impl Waiting {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// Something from the viewer. Gives back what doesn't have to wait.
    pub fn takes(&mut self, a: Action, hold: impl FnOnce() -> Hold) -> Option<Action> {
        let is_input = input(&a).is_some();
        let waits = match &a {
            // The computer lets go of what the viewer holds then, or takes its input somewhere else.
            Action::SelectDisplay(_) | Action::DisplayPreference(_) | Action::Stream(StreamAction::Open { .. } | StreamAction::Close(_)) => true,
            // They change what the input before them would do.
            Action::Power(_) | Action::Privacy(_) => !self.is_empty(),
            Action::Stream(StreamAction::Focus(stream) | StreamAction::Data(stream, _)) => is_input || self.opens_or_closes(*stream),
            Action::ViewSize { .. } => self.opens_or_closes(0),
            _ => is_input,
        };
        if !waits {
            return Some(a);
        }
        let hold = hold();
        if self.is_empty() && !hold.on {
            return Some(a);
        }
        if hold.types {
            // This stops the text, and what was pressed after it goes with it.
            if a == Action::Input(InputEvent::ReleaseAll) {
                self.all.retain(|(_, a)| input(a).is_none_or(|ev| ev.only_releases()));
                return Some(a);
            }
            // Nothing waits: more text goes on without a pause (`Typist::add`).
            if hold.on && self.is_empty() && input(&a).is_some_and(|ev| points(ev) || matches!(ev, InputEvent::Text(_))) {
                return Some(a);
            }
        }
        if self.all.len() >= MANY && self.all.back().is_some_and(|(_, last)| moves_on(last, &a)) {
            self.all.pop_back();
        }
        if self.all.len() < if is_input { MOST } else { 2 * MOST } {
            self.all.push_back((hold.turn, a));
        } else {
            self.too_many |= is_input;
        }
        None
    }

    fn opens_or_closes(&self, stream: u8) -> bool {
        self.all.iter().any(|(_, a)| matches!(a, Action::Stream(StreamAction::Open { stream: s, .. } | StreamAction::Close(s)) if *s == stream))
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
                return Some(a);
            }
        }
        std::mem::take(&mut self.too_many).then_some(Action::Input(InputEvent::ReleaseAll))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Hold = Hold { on: true, turn: 0, types: false };
    const OFF: Hold = Hold { on: false, turn: 0, types: false };
    const TYPES: Hold = Hold { on: true, turn: 0, types: true };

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
        let all = [key(5, false), key(7, true), moved(0.1), moved(0.2), on(2, moved(0.3)), Action::SelectDisplay(2), key(5, true), key(5, false), Action::Power(1), Action::Input(InputEvent::ReleaseAll)];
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
        let other = on(3, Action::RequestKeyframe);
        assert_eq!(w.takes(other.clone(), || ON), Some(other));
        assert_eq!(rest(&mut w, OFF), all);
    }

    /// With each of these the computer lets go of something that the viewer holds.
    #[test]
    fn nothing_that_lets_go_gets_through() {
        let close = Action::Stream(StreamAction::Close(2));
        let open = Action::Stream(StreamAction::Open { stream: 0, display: 0, view_w: None });
        for a in [key(4, false), key(0xE1, false), Action::Input(InputEvent::ReleaseAll), Action::SelectDisplay(2), Action::DisplayPreference(1), close, open] {
            let mut w = Waiting::default();
            assert_eq!(w.takes(a.clone(), || OFF), Some(a.clone()));
            assert_eq!(w.takes(a.clone(), || ON), None);
            assert_eq!(rest(&mut w, OFF), [a]);
        }
    }

    #[test]
    fn a_locked_computer_gets_only_the_releases() {
        let mut w = Waiting::default();
        for a in [key(5, true), moved(0.5), Action::Power(1), key(5, false)] {
            assert_eq!(w.takes(a, || ON), None);
        }
        assert_eq!(rest(&mut w, Hold { on: false, turn: 1, types: false }), [Action::Power(1), key(5, false)]);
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
        assert_eq!(w.takes(Action::Power(1), || ON), None);
        let all = rest(&mut w, OFF);
        assert_eq!((all.len(), all.last()), (MOST + 2, Some(&Action::Input(InputEvent::ReleaseAll))));
        assert_eq!(w.takes(key(4, true), || ON), None);
        assert_eq!(rest(&mut w, OFF), [key(4, true)], "that was once");
        // Also when nothing else is left.
        for n in 0..=MOST {
            w.takes(key(4 + n as u16 % 9, true), || ON);
        }
        assert_eq!(rest(&mut w, Hold { on: false, turn: 1, types: false }), [Action::Input(InputEvent::ReleaseAll)]);
    }

    fn text(s: &str) -> Action {
        Action::Input(InputEvent::Text(crate::protocol::InputText::new(s.into()).unwrap()))
    }

    #[test]
    fn keys_and_clicks_come_after_the_text_and_the_pointer_moves_on() {
        let mut w = Waiting::default();
        let click = Action::Input(InputEvent::MouseButton { button: 0, down: true });
        let wheel = Action::Input(InputEvent::Wheel { dx: 0.0, dy: 1.0, precise: false });
        for a in [text("more"), moved(0.1), on(2, moved(0.2)), wheel.clone()] {
            assert_eq!(w.takes(a.clone(), || TYPES), Some(a));
        }
        let all = [key(0x28, true), key(0x28, false), text("and more"), moved(0.3), click, wheel];
        for a in &all {
            assert_eq!(w.takes(a.clone(), || TYPES), None, "a click belongs to where the pointer was then");
        }
        assert_eq!(w.next(|| TYPES), None);
        assert_eq!(rest(&mut w, OFF), all);
    }

    #[test]
    fn letting_go_of_everything_stops_the_text() {
        let mut w = Waiting::default();
        for a in [key(4, true), text("more"), key(5, false), Action::SelectDisplay(2)] {
            assert_eq!(w.takes(a, || TYPES), None);
        }
        let all = Action::Input(InputEvent::ReleaseAll);
        assert_eq!(w.takes(all.clone(), || TYPES), Some(all));
        assert_eq!(rest(&mut w, OFF), [key(5, false), Action::SelectDisplay(2)]);
    }
}

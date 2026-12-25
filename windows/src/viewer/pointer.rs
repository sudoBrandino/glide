//! Touch and pen in front of the user (PROTOCOL.md §3.10): what the host is told, or what the mouse does
//! instead where the host can't take them or something of Glide's own is touched.
//!
//! As a mouse: a tap clicks, holding still is a right click, a finger that moves drags, and two scroll.

use crate::pointer::{Contact, PenState, Phase, CONFIRM_AFTER, PEN_BARREL, PEN_BARREL_2, TOUCH_MAX};
use crate::protocol::{ClientMsg, INPUT_CAPS_PEN, INPUT_CAPS_TOUCH};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Holding a finger still for this long is a right click.
const HOLD: Duration = Duration::from_millis(600);
/// It counts as still within this far (logical units: about 2.5 mm).
const STILL: f64 = 10.0;

/// A position in the window, in logical units.
pub type At = (f64, f64);

/// A finger as the system reports it. `key` is the system's number for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Finger {
    pub key: i64,
    pub phase: Phase,
    pub at: At,
    pub pressure: u16,
}

/// What a window does with it, in this order.
#[derive(Debug, PartialEq)]
pub enum Do {
    Send(ClientMsg),
    /// The mouse, as if there were one: `Point(None)` takes it out of the window.
    Point(Option<At>),
    Button(u8, bool),
    /// The page follows the fingers this far (logical units, right and down).
    Drag(f64, f64),
}

/// Who gets what is touched. Stays the same until everything is lifted.
#[derive(Debug, Clone, Copy, PartialEq)]
enum To {
    Host,
    Mouse,
    /// Glide's own bar, menu or question.
    Here,
}

/// What the fingers mean as a mouse.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Gesture {
    /// Not clear yet: since when, and where it began.
    Tap(Instant, At),
    /// The left button is down.
    Drag,
    Scroll,
    /// Nothing more until every finger is up.
    Done,
}

#[derive(Debug, Clone, Copy)]
struct Down {
    key: i64,
    id: u8,
    at: At,
    /// The same on the streamed display.
    x: f32,
    y: f32,
    pressure: u16,
}

impl Down {
    fn contact(&self, phase: Phase) -> Contact {
        Contact { id: self.id, phase, x: self.x, y: self.y, pressure: self.pressure }
    }
}

/// The numbers of the fingers that are down, one bit each. All windows of a session share them (§13).
#[derive(Debug, Clone, Default)]
struct Numbers(Arc<AtomicU16>);

impl Numbers {
    /// None = that many are down already.
    fn take(&self) -> Option<u8> {
        (0..TOUCH_MAX as u8).find(|id| self.0.fetch_or(1 << id, Ordering::Relaxed) & 1 << id == 0)
    }

    fn give_back(&self, id: u8) {
        self.0.fetch_and(!(1 << id), Ordering::Relaxed);
    }
}

/// The fingers and the pen in one window.
#[derive(Debug, Default)]
pub struct Pointers {
    numbers: Numbers,
    /// The host's §3.10 abilities (`INPUT_CAPS_*`).
    host_caps: u32,
    fingers: Vec<Down>,
    /// Where they go, while there are any.
    to: Option<(To, Gesture)>,
    /// When the host last heard of a finger.
    told: Option<Instant>,
    /// The pen's last state for the host, and when it was sent.
    pen: Option<(PenState, Instant)>,
    /// The pen moves the mouse, with this button down.
    pen_mouse: Option<Option<u8>>,
    /// The pen has touched since before `release`: it is ignored until it is lifted.
    pen_stale: bool,
    pen_touches: bool,
}

impl Drop for Pointers {
    fn drop(&mut self) {
        self.fingers.iter().for_each(|f| self.numbers.give_back(f.id));
    }
}

impl Pointers {
    /// Those of another window of the same session.
    pub fn beside(&self) -> Pointers {
        let mut p = Pointers::default();
        (p.numbers, p.host_caps) = (self.numbers.clone(), self.host_caps);
        p
    }

    pub fn set_host(&mut self, caps: u32) {
        self.host_caps = caps;
    }

    /// The host has let go of everything, or should. What still touches does nothing until it was lifted.
    pub fn release(&mut self, out: &mut Vec<Do>) {
        match self.to.take() {
            Some((To::Host, _)) => {
                if !self.fingers.is_empty() {
                    out.push(self.all(Phase::Cancelled));
                }
            }
            Some((To::Here, Gesture::Drag)) => out.extend([Do::Point(None), Do::Button(0, false)]),
            Some((_, Gesture::Drag)) => out.extend([Do::Button(0, false), Do::Point(None)]),
            Some(_) => out.push(Do::Point(None)),
            None => {}
        }
        self.fingers.drain(..).for_each(|f| self.numbers.give_back(f.id));
        self.lift_pen(out);
        self.pen_stale = self.pen_touches;
    }

    /// The same about every finger.
    fn all(&self, phase: Phase) -> Do {
        Do::Send(ClientMsg::Touch(self.fingers.iter().map(|f| f.contact(phase)).collect()))
    }

    fn lift_pen(&mut self, out: &mut Vec<Do>) {
        if self.pen.take().is_some() {
            out.push(Do::Send(ClientMsg::Pen(PenState::GONE)));
        }
        if let Some(button) = self.pen_mouse.take() {
            out.extend(button.map(|b| Do::Button(b, false)));
            out.push(Do::Point(None));
        }
    }

    /// What happened to the fingers in one moment. `here`: something of Glide's own is where the first
    /// one went down. `place` gives the position on the streamed display.
    pub fn touch(&mut self, moment: &[Finger], here: bool, place: impl Fn(At) -> (f32, f32), now: Instant, out: &mut Vec<Do>) {
        let mut changed: Vec<Contact> = Vec::new();
        for f in moment {
            let known = self.fingers.iter().position(|d| d.key == f.key);
            let phase = match (known, f.phase) {
                (None, Phase::Down) => Phase::Down,
                (Some(_), Phase::Down) => Phase::Moved,
                (Some(_), p) => p,
                // From before `release`, or one too many.
                (None, _) => continue,
            };
            let i = match known {
                Some(i) => i,
                None => {
                    let Some(id) = self.numbers.take() else { continue };
                    if self.to.is_none() {
                        let to = if here { To::Here } else if self.host_caps & INPUT_CAPS_TOUCH != 0 { To::Host } else { To::Mouse };
                        self.to = Some((to, Gesture::Tap(now, f.at)));
                    }
                    self.fingers.push(Down { key: f.key, id, at: f.at, x: 0.0, y: 0.0, pressure: f.pressure });
                    self.fingers.len() - 1
                }
            };
            let Some((to, _)) = self.to else { continue };
            let d = &mut self.fingers[i];
            let (before, pressed) = (d.at, d.pressure);
            // Not every system says where a finger was lifted.
            if !phase.ends() {
                (d.at, d.pressure, (d.x, d.y)) = (f.at, f.pressure, place(f.at));
            }
            let d = *d;
            // Some systems name every finger when one moves.
            if phase == Phase::Moved && (before, pressed) == (d.at, d.pressure) {
                continue;
            }
            if phase.ends() {
                self.fingers.remove(i);
                self.numbers.give_back(d.id);
            }
            if to == To::Host {
                // Each finger is in a message once.
                if changed.iter().any(|c| c.id == d.id) {
                    self.tell(&mut changed, now, out);
                }
                changed.push(d.contact(phase));
            } else {
                self.gesture(i, d.at, before, phase, out);
            }
            if self.fingers.is_empty() {
                self.to = None;
            }
        }
        self.tell(&mut changed, now, out);
    }

    fn tell(&mut self, changed: &mut Vec<Contact>, now: Instant, out: &mut Vec<Do>) {
        if !changed.is_empty() {
            out.push(Do::Send(ClientMsg::Touch(std::mem::take(changed))));
            self.told = Some(now);
        }
    }

    /// A finger as the mouse. `i`: how many went down before it that are still there.
    fn gesture(&mut self, i: usize, at: At, before: At, phase: Phase, out: &mut Vec<Do>) {
        let Some((to, g)) = &mut self.to else { return };
        let left = self.fingers.len();
        match (phase, *g) {
            // A button of Glide's shows at once that it is pressed.
            (Phase::Down, Gesture::Tap(..)) if left == 1 => {
                out.push(Do::Point(Some(at)));
                if *to == To::Here {
                    out.push(Do::Button(0, true));
                    *g = Gesture::Drag;
                }
            }
            (Phase::Down, Gesture::Tap(..)) => *g = Gesture::Scroll,
            (Phase::Moved, Gesture::Tap(_, from)) if (at.0 - from.0).hypot(at.1 - from.1) > STILL => {
                *g = Gesture::Drag;
                out.extend([Do::Button(0, true), Do::Point(Some(at))]);
            }
            (Phase::Moved, Gesture::Drag) if i == 0 => out.push(Do::Point(Some(at))),
            // Every finger has its share: two that move together move the page as far as each of them.
            (Phase::Moved, Gesture::Scroll) if left > 1 => {
                let share = |now: f64, before: f64| (now - before) / left as f64;
                out.push(Do::Drag(share(at.0, before.0), share(at.1, before.1)));
            }
            (Phase::Up, Gesture::Tap(..)) => out.extend([Do::Button(0, true), Do::Button(0, false)]),
            (Phase::Up | Phase::Cancelled, Gesture::Drag) if i == 0 => {
                // Glide's own doesn't take a touch that the system took back.
                if phase == Phase::Cancelled && *to == To::Here {
                    out.push(Do::Point(None));
                }
                out.push(Do::Button(0, false));
                *g = Gesture::Done;
            }
            _ => {}
        }
        if left == 0 {
            out.push(Do::Point(None));
        }
    }

    /// The pen's state, with its position in the window. `here` as for `touch`.
    pub fn pen(&mut self, p: PenState, at: At, here: bool, place: impl Fn(At) -> (f32, f32), now: Instant, out: &mut Vec<Do>) {
        let touched = std::mem::replace(&mut self.pen_touches, p.touches());
        self.pen_stale &= p.touches();
        if self.pen_stale {
            return;
        }
        if !p.in_range() {
            return self.lift_pen(out);
        }
        // It stays with whoever has it while it touches.
        let to_host = if touched && p.touches() { self.pen_mouse.is_none() } else { !here && self.host_caps & INPUT_CAPS_PEN != 0 };
        if to_host {
            if self.pen_mouse.is_some() {
                self.lift_pen(out);
            }
            let (x, y) = place(at);
            let p = PenState { x, y, ..p };
            self.pen = Some((p, now));
            return out.push(Do::Send(ClientMsg::Pen(p)));
        }
        if self.pen.is_some() {
            self.lift_pen(out);
        }
        out.push(Do::Point(Some(at)));
        let held = self.pen_mouse.flatten();
        // The button is the one that was chosen as it touched.
        let button = match p.flags {
            _ if !p.touches() => None,
            _ if held.is_some() => held,
            f if f & PEN_BARREL != 0 => Some(1),
            f if f & PEN_BARREL_2 != 0 => Some(2),
            _ => Some(0),
        };
        if button != held {
            out.extend(held.map(|b| Do::Button(b, false)));
            out.extend(button.map(|b| Do::Button(b, true)));
        }
        self.pen_mouse = Some(button);
    }

    /// Does what is due.
    pub fn tick(&mut self, now: Instant, out: &mut Vec<Do>) {
        if let Some((To::Mouse, g @ Gesture::Tap(..))) = &mut self.to {
            if matches!(g, Gesture::Tap(since, _) if now.saturating_duration_since(*since) >= HOLD) {
                *g = Gesture::Done;
                out.extend([Do::Button(1, true), Do::Button(1, false)]);
            }
        }
        let due = |t: Instant| now.saturating_duration_since(t) >= CONFIRM_AFTER;
        if matches!(self.to, Some((To::Host, _))) && self.told.is_none_or(due) {
            self.told = Some(now);
            out.push(self.all(Phase::Moved));
        }
        if let Some((p, sent)) = &mut self.pen {
            if due(*sent) {
                *sent = now;
                out.push(Do::Send(ClientMsg::Pen(*p)));
            }
        }
    }

    /// When `tick` has something to do next.
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        let left = |t: Instant, d: Duration| d.saturating_sub(now.saturating_duration_since(t));
        let fingers = match self.to {
            Some((To::Host, _)) => self.told.map(|t| left(t, CONFIRM_AFTER)),
            Some((To::Mouse, Gesture::Tap(since, _))) => Some(left(since, HOLD)),
            _ => None,
        };
        fingers.into_iter().chain(self.pen.map(|(_, sent)| left(sent, CONFIRM_AFTER))).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::{PEN_IN_RANGE, PEN_NO_ROTATION, PEN_TOUCHES};
    use Phase::*;

    struct Rig {
        p: Pointers,
        t: Instant,
        here: bool,
    }

    /// The picture is 100 units wide and high.
    fn place((x, y): At) -> (f32, f32) {
        ((x / 100.0) as f32, (y / 100.0) as f32)
    }

    fn rig(caps: u32) -> Rig {
        let mut p = Pointers::default();
        p.set_host(caps);
        Rig { p, t: Instant::now(), here: false }
    }

    impl Rig {
        fn touch(&mut self, fingers: &[(i64, Phase, At)]) -> Vec<Do> {
            let mut out = vec![];
            let all: Vec<Finger> = fingers.iter().map(|&(key, phase, at)| Finger { key, phase, at, pressure: 0 }).collect();
            self.p.touch(&all, self.here, place, self.t, &mut out);
            out
        }
        fn pen(&mut self, flags: u8, at: At) -> Vec<Do> {
            let mut out = vec![];
            self.p.pen(PenState { flags, pressure: 9, ..PenState::GONE }, at, self.here, place, self.t, &mut out);
            out
        }
        fn after(&mut self, ms: u64) -> Vec<Do> {
            self.t += Duration::from_millis(ms);
            let mut out = vec![];
            self.p.tick(self.t, &mut out);
            out
        }
        fn release(&mut self) -> Vec<Do> {
            let mut out = vec![];
            self.p.release(&mut out);
            out
        }
    }

    fn sent(contacts: &[(u8, Phase, f32, f32)]) -> Do {
        Do::Send(ClientMsg::Touch(contacts.iter().map(|&(id, phase, x, y)| Contact { id, phase, x, y, pressure: 0 }).collect()))
    }
    fn pen(flags: u8, x: f32, y: f32) -> Do {
        Do::Send(ClientMsg::Pen(PenState { flags, x, y, pressure: 9, tilt_x: 0, tilt_y: 0, rotation: PEN_NO_ROTATION }))
    }
    fn gone() -> Do {
        Do::Send(ClientMsg::Pen(PenState::GONE))
    }
    const CLICK: [Do; 2] = [Do::Button(0, true), Do::Button(0, false)];

    #[test]
    fn fingers_for_a_host_that_takes_them() {
        let mut r = rig(INPUT_CAPS_TOUCH);
        assert_eq!(r.touch(&[(70, Down, (50.0, 25.0)), (71, Down, (0.0, 100.0))]), [sent(&[(0, Down, 0.5, 0.25), (1, Down, 0.0, 1.0)])]);
        assert_eq!(r.touch(&[(70, Moved, (50.0, 25.0)), (71, Moved, (25.0, 100.0))]), [sent(&[(1, Moved, 0.25, 1.0)])]);
        // Lifted where it was, whatever is said about the position; its number is free again.
        assert_eq!(r.touch(&[(70, Up, (0.0, 0.0))]), [sent(&[(0, Up, 0.5, 0.25)])]);
        assert_eq!(r.touch(&[(72, Down, (75.0, 75.0))]), [sent(&[(0, Down, 0.75, 0.75)])]);
        // Confirmed together.
        assert_eq!(r.after(499), []);
        assert_eq!(r.p.due_in(r.t), Some(Duration::from_millis(1)));
        assert_eq!(r.after(1), [sent(&[(1, Moved, 0.25, 1.0), (0, Moved, 0.75, 0.75)])]);
        // A tap within one moment takes two messages.
        assert_eq!(r.touch(&[(71, Up, (0.0, 0.0)), (72, Cancelled, (0.0, 0.0)), (72, Down, (50.0, 50.0)), (72, Up, (0.0, 0.0))]).len(), 3);
        assert_eq!((r.after(5000), r.p.due_in(r.t)), (vec![], None));
    }

    #[test]
    fn ten_fingers_at_most() {
        let mut r = rig(INPUT_CAPS_TOUCH);
        let all: Vec<_> = (0..12).map(|k| (k, Down, (50.0, 50.0))).collect();
        let [Do::Send(ClientMsg::Touch(c))] = &r.touch(&all)[..] else { panic!() };
        assert_eq!(c.len(), TOUCH_MAX);
        assert_eq!(r.touch(&[(11, Moved, (1.0, 1.0)), (11, Up, (1.0, 1.0))]), []);
    }

    #[test]
    fn two_windows_share_the_numbers() {
        let (mut a, mut b) = (rig(INPUT_CAPS_TOUCH), rig(0));
        b.p = a.p.beside();
        let id = |out: Vec<Do>| match &out[..] {
            [Do::Send(ClientMsg::Touch(c))] => c[0].id,
            _ => panic!("{out:?}"),
        };
        // Each system numbers the fingers of a window in its own way.
        assert_eq!([id(a.touch(&[(1, Down, (50.0, 50.0))])), id(b.touch(&[(1, Down, (50.0, 50.0))]))], [0, 1]);
        assert_eq!(id(a.touch(&[(1, Up, (0.0, 0.0))])), 0);
        assert_eq!(id(b.touch(&[(2, Down, (50.0, 50.0))])), 0);
        // Ten for both of them.
        let all: Vec<_> = (10..30).map(|k| (k, Down, (50.0, 50.0))).collect();
        let [Do::Send(ClientMsg::Touch(c))] = &a.touch(&all)[..] else { panic!() };
        assert_eq!(c.len(), TOUCH_MAX - 2);
        // Let go in one, closed the other: all are free again.
        a.release();
        drop(b);
        assert_eq!(id(a.touch(&[(1, Down, (50.0, 50.0))])), 0);
    }

    #[test]
    fn what_was_held_before_does_nothing() {
        let mut r = rig(INPUT_CAPS_TOUCH | INPUT_CAPS_PEN);
        r.touch(&[(1, Down, (50.0, 50.0))]);
        r.pen(PEN_IN_RANGE | PEN_TOUCHES, (50.0, 50.0));
        assert_eq!(r.release(), [sent(&[(0, Cancelled, 0.5, 0.5)]), gone()]);
        assert_eq!(r.touch(&[(1, Moved, (60.0, 50.0)), (1, Up, (60.0, 50.0))]), []);
        assert_eq!(r.pen(PEN_IN_RANGE | PEN_TOUCHES, (60.0, 50.0)), []);
        assert_eq!((r.after(5000), r.release()), (vec![], vec![]));
        assert_eq!(r.pen(PEN_IN_RANGE, (50.0, 50.0)), [pen(PEN_IN_RANGE, 0.5, 0.5)], "lifted");
        assert_eq!(r.touch(&[(1, Down, (50.0, 50.0))]), [sent(&[(0, Down, 0.5, 0.5)])]);
    }

    #[test]
    fn fingers_as_a_mouse() {
        let mut r = rig(INPUT_CAPS_PEN);
        let at = |x, y| Do::Point(Some((x, y)));
        // A tap, not quite still.
        assert_eq!(r.touch(&[(1, Down, (50.0, 50.0))]), [at(50.0, 50.0)]);
        assert_eq!(r.touch(&[(1, Moved, (53.0, 50.0))]), []);
        let [a, b] = CLICK;
        assert_eq!(r.touch(&[(1, Up, (53.0, 50.0))]), [a, b, Do::Point(None)]);
        // Held: a right click, once.
        r.touch(&[(1, Down, (50.0, 50.0))]);
        assert_eq!(r.after(599), []);
        assert_eq!(r.p.due_in(r.t), Some(Duration::from_millis(1)));
        assert_eq!(r.after(1), [Do::Button(1, true), Do::Button(1, false)]);
        assert_eq!(r.touch(&[(1, Moved, (90.0, 50.0))]), []);
        assert_eq!((r.after(5000), r.touch(&[(1, Up, (90.0, 50.0))])), (vec![], vec![Do::Point(None)]));
        // Dragged from where it began.
        r.touch(&[(1, Down, (50.0, 50.0))]);
        assert_eq!(r.touch(&[(1, Moved, (61.0, 50.0))]), [Do::Button(0, true), at(61.0, 50.0)]);
        assert_eq!(r.touch(&[(2, Down, (10.0, 10.0)), (2, Moved, (40.0, 10.0))]), []);
        assert_eq!(r.touch(&[(1, Moved, (70.0, 50.0))]), [at(70.0, 50.0)]);
        assert_eq!(r.touch(&[(1, Up, (0.0, 0.0))]), [Do::Button(0, false)]);
        assert_eq!(r.touch(&[(2, Moved, (90.0, 10.0)), (2, Up, (0.0, 0.0))]), [Do::Point(None)]);
        // The system takes it back: no click.
        r.touch(&[(1, Down, (50.0, 50.0))]);
        assert_eq!(r.touch(&[(1, Cancelled, (0.0, 0.0))]), [Do::Point(None)]);
        r.touch(&[(1, Down, (50.0, 50.0)), (1, Moved, (80.0, 50.0))]);
        assert_eq!(r.release(), [Do::Button(0, false), Do::Point(None)]);
    }

    #[test]
    fn two_fingers_scroll() {
        let mut r = rig(0);
        r.touch(&[(1, Down, (50.0, 50.0)), (2, Down, (70.0, 50.0))]);
        assert_eq!(r.touch(&[(1, Moved, (50.0, 60.0)), (2, Moved, (70.0, 60.0))]), [Do::Drag(0.0, 5.0), Do::Drag(0.0, 5.0)]);
        assert_eq!(r.after(5000), [], "no right click");
        assert_eq!(r.touch(&[(1, Up, (0.0, 0.0)), (2, Moved, (70.0, 90.0)), (2, Up, (0.0, 0.0))]), [Do::Point(None)]);
    }

    #[test]
    fn glides_own_buttons_are_pressed_like_with_a_mouse() {
        let mut r = rig(INPUT_CAPS_TOUCH | INPUT_CAPS_PEN);
        r.here = true;
        assert_eq!(r.touch(&[(1, Down, (50.0, 5.0))]), [Do::Point(Some((50.0, 5.0))), Do::Button(0, true)]);
        r.here = false;
        assert_eq!(r.touch(&[(1, Moved, (50.0, 90.0))]), [Do::Point(Some((50.0, 90.0)))], "it stays there");
        assert_eq!(r.touch(&[(1, Up, (0.0, 0.0))]), [Do::Button(0, false), Do::Point(None)]);
        r.here = true;
        r.touch(&[(1, Down, (50.0, 5.0))]);
        assert_eq!(r.touch(&[(1, Cancelled, (0.0, 0.0))]), [Do::Point(None), Do::Button(0, false), Do::Point(None)]);
        // The pen from the picture to the bar and back.
        r.here = false;
        r.pen(PEN_IN_RANGE, (50.0, 50.0));
        r.here = true;
        assert_eq!(r.pen(PEN_IN_RANGE, (50.0, 5.0)), [gone(), Do::Point(Some((50.0, 5.0)))]);
        r.here = false;
        assert_eq!(r.pen(PEN_IN_RANGE, (50.0, 50.0)), [Do::Point(None), pen(PEN_IN_RANGE, 0.5, 0.5)]);
        // A line that is drawn across the bar goes on.
        r.pen(PEN_IN_RANGE | PEN_TOUCHES, (50.0, 50.0));
        r.here = true;
        assert_eq!(r.pen(PEN_IN_RANGE | PEN_TOUCHES, (50.0, 0.0)), [pen(PEN_IN_RANGE | PEN_TOUCHES, 0.5, 0.0)]);
    }

    #[test]
    fn a_pen() {
        let mut r = rig(INPUT_CAPS_PEN);
        assert_eq!(r.pen(PEN_IN_RANGE, (50.0, 50.0)), [pen(PEN_IN_RANGE, 0.5, 0.5)]);
        assert_eq!(r.after(500), [pen(PEN_IN_RANGE, 0.5, 0.5)]);
        assert_eq!(r.pen(0, (0.0, 0.0)), [gone()]);
        assert_eq!((r.pen(0, (0.0, 0.0)), r.after(5000)), (vec![], vec![]));
        // As a mouse.
        let mut r = rig(INPUT_CAPS_TOUCH);
        let at = Do::Point(Some((50.0, 50.0)));
        assert_eq!(r.pen(PEN_IN_RANGE | PEN_BARREL, (50.0, 50.0)), [at]);
        let at = Do::Point(Some((50.0, 50.0)));
        assert_eq!(r.pen(PEN_IN_RANGE | PEN_TOUCHES | PEN_BARREL, (50.0, 50.0)), [at, Do::Button(1, true)]);
        let at = Do::Point(Some((50.0, 50.0)));
        assert_eq!(r.pen(PEN_IN_RANGE | PEN_TOUCHES, (50.0, 50.0)), [at], "the button stays the one it was");
        assert_eq!(r.after(5000), []);
        assert_eq!(r.pen(0, (0.0, 0.0)), [Do::Button(1, false), Do::Point(None)]);
        let at = Do::Point(Some((50.0, 50.0)));
        assert_eq!(r.pen(PEN_TOUCHES, (50.0, 50.0)), [at, Do::Button(0, true)]);
    }
}

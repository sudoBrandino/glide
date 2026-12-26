//! Touch and pen on the host (PROTOCOL.md §3.10): keeps what is down, so that a platform's devices get only
//! what makes sense for them, and nothing stays down. `Contacts` drives a `PointerDevice`.
//!
//! Every display that is sent has its number here, the one of its stream (§13; 0 = the main one). Fingers are
//! numbered for all displays together, and each stays on the display where it went down.

use crate::pointer::{Contact, PenState, Phase, EXPIRE_AFTER, PEN_IN_RANGE, PEN_NO_ROTATION, TOUCH_MAX};
use std::time::Instant;

/// A touchscreen and a pen of this computer. After an error they are gone: nothing is down any more, and the
/// next call starts anew.
pub trait PointerDevice {
    /// Every finger that is or was just down and the display it is on, each with a different `id`, positions
    /// within 0..=1. Those that didn't change are `Moved`.
    fn touch(&mut self, frame: &[(u8, Contact)]) -> Result<(), String>;
    /// The pen's new state on this display, positions within 0..=1, tilt within ±90. Out of range: it leaves
    /// from where it was. `flags` says "in range" while it touches. It leaves one display before it is on another.
    fn pen(&mut self, on: u8, pen: &PenState) -> Result<(), String>;
}

struct Finger {
    on: u8,
    /// Always `Moved`.
    at: Contact,
    heard: Instant,
}

struct Pen {
    on: u8,
    at: PenState,
    heard: Instant,
}

pub struct Contacts<D> {
    pub device: D,
    fingers: Vec<Finger>,
    pen: Option<Pen>,
}

impl<D: PointerDevice> Contacts<D> {
    pub fn new(device: D) -> Contacts<D> {
        Contacts { device, fingers: vec![], pen: None }
    }

    /// A finger is down or the pen in range.
    pub fn any(&self) -> bool {
        !self.fingers.is_empty() || self.pen.is_some()
    }

    /// The same on this display.
    pub fn any_on(&self, on: u8) -> bool {
        self.fingers.iter().any(|f| f.on == on) || self.pen.as_ref().is_some_and(|p| p.on == on)
    }

    fn frame(&mut self, ended: Vec<(u8, Contact)>, down: &[u8]) -> Result<(), String> {
        let phase = |id| if down.contains(&id) { Phase::Down } else { Phase::Moved };
        let mut frame: Vec<(u8, Contact)> = self.fingers.iter().map(|f| (f.on, Contact { phase: phase(f.at.id), ..f.at })).collect();
        frame.extend(ended);
        if frame.is_empty() {
            return Ok(());
        }
        self.device.touch(&frame).inspect_err(|_| self.fingers.clear())
    }

    /// A Touch about display `on`. What it says about a finger on another display is ignored.
    pub fn touch(&mut self, on: u8, contacts: &[Contact], now: Instant) -> Result<(), String> {
        let (mut ended, mut down, mut changed) = (vec![], vec![], false);
        for c in contacts {
            let at = Contact { phase: Phase::Moved, x: c.x.clamp(0.0, 1.0), y: c.y.clamp(0.0, 1.0), ..*c };
            match (self.fingers.iter().position(|f| f.at.id == c.id), c.phase.ends()) {
                (Some(i), _) if self.fingers[i].on != on => {}
                (Some(i), true) => {
                    self.fingers.remove(i);
                    ended.push((on, Contact { phase: c.phase, ..at }));
                }
                (Some(i), false) => {
                    changed |= self.fingers[i].at != at;
                    self.fingers[i] = Finger { on, at, heard: now };
                }
                // Those that end leave room only in the next frame.
                (None, _) if c.phase == Phase::Down && self.fingers.len() + ended.len() < TOUCH_MAX => {
                    self.fingers.push(Finger { on, at, heard: now });
                    down.push(c.id);
                }
                _ => {}
            }
        }
        if changed || !ended.is_empty() || !down.is_empty() { self.frame(ended, &down) } else { Ok(()) }
    }

    /// A Pen about display `on`. There is one pen: in range of another display, it has left the one before.
    pub fn pen(&mut self, on: u8, p: &PenState, now: Instant) -> Result<(), String> {
        let was = self.pen.as_ref().map(|p| (p.on, p.at));
        if !p.in_range() {
            // Out of range of a display it isn't on any more: it was slower than the news from the other one.
            return if was.is_some_and(|w| w.0 == on) { self.lift() } else { Ok(()) };
        }
        // Another end of the pen is another tool.
        if was.is_some_and(|w| w.0 != on || w.1.eraser() != p.eraser()) {
            self.lift()?;
        }
        let p = PenState {
            flags: p.flags | PEN_IN_RANGE,
            x: p.x.clamp(0.0, 1.0),
            y: p.y.clamp(0.0, 1.0),
            pressure: if p.touches() { p.pressure } else { 0 },
            tilt_x: p.tilt_x.clamp(-90, 90),
            tilt_y: p.tilt_y.clamp(-90, 90),
            rotation: if p.rotation == PEN_NO_ROTATION { PEN_NO_ROTATION } else { p.rotation % 360 },
        };
        self.pen = Some(Pen { on, at: p, heard: now });
        if was == Some((on, p)) { Ok(()) } else { self.device.pen(on, &p).inspect_err(|_| self.pen = None) }
    }

    fn lift(&mut self) -> Result<(), String> {
        match self.pen.take() {
            Some(p) => self.device.pen(p.on, &PenState { flags: 0, pressure: 0, ..p.at }),
            None => Ok(()),
        }
    }

    /// Cancels what is on this display: it isn't sent any more, or another one takes its place.
    pub fn leave(&mut self, on: u8) -> Result<(), String> {
        let fingers = self.cancel(|f| f.on == on);
        // Also after an error: the pen is a device of its own.
        fingers.and(if self.pen.as_ref().is_some_and(|p| p.on == on) { self.lift() } else { Ok(()) })
    }

    /// Cancels everything.
    pub fn release_all(&mut self) -> Result<(), String> {
        let fingers = self.cancel(|_| true);
        fingers.and(self.lift())
    }

    fn cancel(&mut self, which: impl Fn(&Finger) -> bool) -> Result<(), String> {
        let (gone, kept) = std::mem::take(&mut self.fingers).into_iter().partition(which);
        self.fingers = kept;
        let ended: Vec<_> = Vec::into_iter(gone).map(|f| (f.on, Contact { phase: Phase::Cancelled, ..f.at })).collect();
        if ended.is_empty() { Ok(()) } else { self.frame(ended, &[]) }
    }

    /// Ends what the viewer has said nothing about for too long. Call it a few times a second. True: something was.
    pub fn expire(&mut self, now: Instant) -> Result<bool, String> {
        let old = |t: Instant| now.saturating_duration_since(t) >= EXPIRE_AFTER;
        let before = (self.fingers.len(), self.pen.is_some());
        let fingers = self.cancel(|f| old(f.heard));
        fingers.and(if self.pen.as_ref().is_some_and(|p| old(p.heard)) { self.lift() } else { Ok(()) })?;
        Ok(before != (self.fingers.len(), self.pen.is_some()))
    }

    /// Says again what is down, for a system that forgets it otherwise.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn refresh(&mut self) -> Result<(), String> {
        self.frame(vec![], &[])?;
        match &self.pen {
            Some(p) => self.device.pen(p.on, &p.at).inspect_err(|_| self.pen = None),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::{PEN_ERASER, PEN_TOUCHES};
    use std::time::Duration;

    #[derive(Default)]
    struct Fake {
        frames: Vec<Vec<(u8, Phase, f32)>>,
        /// Where the fingers of each frame are.
        on: Vec<Vec<u8>>,
        pen: Vec<PenState>,
        pen_on: Vec<u8>,
        broken: bool,
    }

    impl PointerDevice for Fake {
        fn touch(&mut self, frame: &[(u8, Contact)]) -> Result<(), String> {
            self.frames.push(frame.iter().map(|(_, c)| (c.id, c.phase, c.x)).collect());
            self.on.push(frame.iter().map(|(on, _)| *on).collect());
            if self.broken { Err("no".into()) } else { Ok(()) }
        }
        fn pen(&mut self, on: u8, pen: &PenState) -> Result<(), String> {
            self.pen.push(*pen);
            self.pen_on.push(on);
            if self.broken { Err("no".into()) } else { Ok(()) }
        }
    }

    use Phase::*;

    fn c(id: u8, phase: Phase, x: f32) -> Contact {
        Contact { id, phase, x, y: 0.5, pressure: 0 }
    }

    fn frames(t: &mut Contacts<Fake>) -> Vec<Vec<(u8, Phase, f32)>> {
        std::mem::take(&mut t.device.frames)
    }

    #[test]
    fn each_frame_has_every_finger_that_is_down() {
        let (mut t, now) = (Contacts::new(Fake::default()), Instant::now());
        t.touch(0, &[c(5, Moved, 0.1), c(6, Up, 0.1)], now).unwrap(); // never went down
        assert!(frames(&mut t).is_empty() && !t.any());
        t.touch(0, &[c(1, Down, -3.0)], now).unwrap();
        t.touch(0, &[c(2, Down, 0.5)], now).unwrap();
        t.touch(0, &[c(2, Moved, 0.5)], now).unwrap(); // a confirmation
        t.touch(0, &[c(1, Down, 0.2)], now).unwrap(); // it is down already
        t.touch(0, &[c(1, Up, 0.3), c(2, Moved, 0.6)], now).unwrap();
        t.touch(0, &[c(1, Moved, 0.3)], now).unwrap();
        t.touch(0, &[c(2, Cancelled, 0.6)], now).unwrap();
        assert_eq!(
            frames(&mut t),
            [
                vec![(1, Down, 0.0)],
                vec![(1, Moved, 0.0), (2, Down, 0.5)],
                vec![(1, Moved, 0.2), (2, Moved, 0.5)],
                vec![(2, Moved, 0.6), (1, Up, 0.3)],
                vec![(2, Cancelled, 0.6)],
            ]
        );
        assert!(!t.any());
    }

    #[test]
    fn at_most_ten_fingers() {
        let (mut t, now) = (Contacts::new(Fake::default()), Instant::now());
        for id in 0..12 {
            t.touch(0, &[c(id, Down, 0.5)], now).unwrap();
        }
        t.touch(0, &[c(11, Moved, 0.7), c(11, Up, 0.7)], now).unwrap();
        // One up, one down in the same moment: eleven in one frame.
        t.touch(0, &[c(0, Up, 0.5), c(20, Down, 0.5)], now).unwrap();
        assert!(frames(&mut t).iter().all(|f| f.len() <= 10));
        t.touch(0, &[c(21, Down, 0.5)], now).unwrap();
        assert_eq!(frames(&mut t)[0].last(), Some(&(21, Down, 0.5)));
    }

    #[test]
    fn what_isnt_confirmed_ends() {
        let (mut t, start) = (Contacts::new(Fake::default()), Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        let draws = PenState { flags: PEN_TOUCHES, pressure: 9, ..PenState::GONE };
        t.touch(0, &[c(1, Down, 0.1), c(2, Down, 0.2)], start).unwrap();
        t.pen(0, &draws, start).unwrap();
        t.touch(0, &[c(2, Moved, 0.2)], at(500)).unwrap();
        assert!(!t.expire(at(1900)).unwrap());
        frames(&mut t);
        t.device.pen.clear();
        assert!(t.expire(at(2000)).unwrap());
        assert_eq!(frames(&mut t), [[(2, Moved, 0.2), (1, Cancelled, 0.1)]]);
        assert_eq!((t.device.pen.len(), t.device.pen[0].in_range()), (1, false));
        t.pen(0, &draws, at(2000)).unwrap();
        t.release_all().unwrap();
        assert_eq!(frames(&mut t), [[(2, Cancelled, 0.2)]]);
        assert!(!t.any() && !t.device.pen.last().unwrap().in_range());
        t.release_all().unwrap();
        assert!(frames(&mut t).is_empty(), "nothing is down any more");
    }

    #[test]
    fn the_pen_leaves_before_it_comes_back_as_an_eraser() {
        let (mut t, now) = (Contacts::new(Fake::default()), Instant::now());
        let p = |flags| PenState { flags, x: 0.25, y: 2.0, pressure: 100, tilt_x: 120, tilt_y: -128, rotation: 370 };
        t.pen(0, &PenState::GONE, now).unwrap();
        t.pen(0, &p(PEN_TOUCHES), now).unwrap();
        t.pen(0, &p(PEN_TOUCHES), now).unwrap();
        t.pen(0, &p(PEN_IN_RANGE | PEN_ERASER), now).unwrap();
        t.pen(0, &PenState::GONE, now).unwrap();
        let on = PenState { flags: PEN_TOUCHES | PEN_IN_RANGE, x: 0.25, y: 1.0, pressure: 100, tilt_x: 90, tilt_y: -90, rotation: 10 };
        let gone = PenState { flags: 0, pressure: 0, ..on };
        let eraser = PenState { flags: PEN_IN_RANGE | PEN_ERASER, pressure: 0, ..on };
        assert_eq!(t.device.pen, [on, gone, eraser, gone]);
    }

    #[test]
    fn a_finger_stays_on_its_display() {
        let (mut t, now) = (Contacts::new(Fake::default()), Instant::now());
        t.touch(0, &[c(1, Down, 0.1)], now).unwrap();
        t.touch(2, &[c(2, Down, 0.2)], now).unwrap();
        // Not about their fingers.
        t.touch(2, &[c(1, Moved, 0.9), c(1, Down, 0.9), c(1, Up, 0.9)], now).unwrap();
        t.touch(0, &[c(2, Cancelled, 0.9)], now).unwrap();
        assert_eq!(frames(&mut t), [vec![(1, Down, 0.1)], vec![(1, Moved, 0.1), (2, Down, 0.2)]]);
        assert_eq!(std::mem::take(&mut t.device.on), [vec![0], vec![0, 2]]);
        // Ten in all, not for each.
        for id in 3..15 {
            t.touch(id % 3, &[c(id, Down, 0.5)], now).unwrap();
        }
        assert_eq!(frames(&mut t).last().map(Vec::len), Some(10));
        t.release_all().unwrap();
        assert!(!t.any());
    }

    #[test]
    fn a_display_that_goes_takes_only_its_own_along() {
        let (mut t, now) = (Contacts::new(Fake::default()), Instant::now());
        t.touch(0, &[c(1, Down, 0.1)], now).unwrap();
        t.touch(1, &[c(2, Down, 0.2)], now).unwrap();
        t.pen(1, &PenState { flags: PEN_TOUCHES, ..PenState::GONE }, now).unwrap();
        frames(&mut t);
        assert!(t.any_on(1) && !t.any_on(2));
        t.leave(2).unwrap();
        assert!(frames(&mut t).is_empty());
        t.leave(1).unwrap();
        assert_eq!(frames(&mut t), [[(1, Moved, 0.1), (2, Cancelled, 0.2)]]);
        assert!(!t.device.pen.last().unwrap().in_range() && !t.any_on(1) && t.any_on(0));
        // What the viewer still says about it means nothing until it goes down again.
        t.touch(1, &[c(2, Moved, 0.3), c(2, Up, 0.3)], now).unwrap();
        assert!(frames(&mut t).is_empty());
    }

    #[test]
    fn one_pen_for_all_displays() {
        let (mut t, now) = (Contacts::new(Fake::default()), Instant::now());
        let p = |x| PenState { flags: PEN_IN_RANGE, x, ..PenState::GONE };
        t.pen(0, &p(0.9), now).unwrap();
        // The next window hears of it before the last one knows that it's gone.
        t.pen(3, &p(0.0), now).unwrap();
        t.pen(0, &PenState::GONE, now).unwrap();
        t.pen(3, &p(0.1), now).unwrap();
        let seen: Vec<_> = t.device.pen.iter().zip(&t.device.pen_on).map(|(p, on)| (*on, p.in_range(), p.x)).collect();
        assert_eq!(seen, [(0, true, 0.9), (0, false, 0.9), (3, true, 0.0), (3, true, 0.1)]);
        t.leave(0).unwrap();
        assert!(t.any());
        t.pen(3, &PenState::GONE, now).unwrap();
        assert!(!t.any());
    }

    #[test]
    fn after_an_error_nothing_is_down() {
        let (mut t, now) = (Contacts::new(Fake { broken: true, ..Default::default() }), Instant::now());
        assert!(t.touch(0, &[c(1, Down, 0.5)], now).is_err());
        assert!(t.pen(0, &PenState { flags: PEN_TOUCHES, ..PenState::GONE }, now).is_err());
        assert!(!t.any());
        t.device.broken = false;
        t.touch(0, &[c(1, Moved, 0.6)], now).unwrap();
        assert_eq!(frames(&mut t).len(), 1, "it has to come down again");
    }

    #[test]
    fn the_pen_is_lifted_although_the_fingers_fail() {
        type End = fn(&mut Contacts<Fake>, Instant) -> Result<(), String>;
        let start = Instant::now();
        let ends: [End; 3] = [|t, _| t.release_all(), |t, _| t.leave(1), |t, now| t.expire(now).map(drop)];
        for end in ends {
            let mut t = Contacts::new(Fake::default());
            t.touch(1, &[c(1, Down, 0.5)], start).unwrap();
            t.pen(1, &PenState { flags: PEN_TOUCHES, ..PenState::GONE }, start).unwrap();
            t.device.broken = true;
            assert!(end(&mut t, start + EXPIRE_AFTER).is_err(), "the error is told");
            assert!(!t.any() && !t.device.pen.last().unwrap().in_range());
            // Nothing is left that would be said again.
            t.device.broken = false;
            let said = t.device.pen.len();
            t.refresh().unwrap();
            assert_eq!(t.device.pen.len(), said);
        }
    }
}

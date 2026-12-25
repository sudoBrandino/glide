//! Touch and pen on the host (PROTOCOL.md §3.10): keeps what is down, so that a platform's devices get only
//! what makes sense for them, and nothing stays down. `Contacts` drives a `PointerDevice`.

use crate::pointer::{Contact, PenState, Phase, EXPIRE_AFTER, PEN_IN_RANGE, PEN_NO_ROTATION, TOUCH_MAX};
use std::time::Instant;

/// A touchscreen and a pen of this computer. After an error they are gone: nothing is down any more, and the
/// next call starts anew.
pub trait PointerDevice {
    /// Every finger that is or was just down, each with a different `id`, positions within 0..=1. Those that
    /// didn't change are `Moved`.
    fn touch(&mut self, frame: &[Contact]) -> Result<(), String>;
    /// The pen's new state, positions within 0..=1, tilt within ±90. Out of range: it leaves from where it was.
    /// `flags` says "in range" while it touches.
    fn pen(&mut self, pen: &PenState) -> Result<(), String>;
}

struct Finger {
    /// Always `Moved`.
    at: Contact,
    heard: Instant,
}

pub struct Contacts<D> {
    pub device: D,
    fingers: Vec<Finger>,
    pen: Option<(PenState, Instant)>,
}

impl<D: PointerDevice> Contacts<D> {
    pub fn new(device: D) -> Contacts<D> {
        Contacts { device, fingers: vec![], pen: None }
    }

    /// A finger is down or the pen in range.
    pub fn any(&self) -> bool {
        !self.fingers.is_empty() || self.pen.is_some()
    }

    fn frame(&mut self, ended: Vec<Contact>, down: &[u8]) -> Result<(), String> {
        let phase = |id| if down.contains(&id) { Phase::Down } else { Phase::Moved };
        let mut frame: Vec<Contact> = self.fingers.iter().map(|f| Contact { phase: phase(f.at.id), ..f.at }).collect();
        frame.extend(ended);
        if frame.is_empty() {
            return Ok(());
        }
        self.device.touch(&frame).inspect_err(|_| self.fingers.clear())
    }

    pub fn touch(&mut self, contacts: &[Contact], now: Instant) -> Result<(), String> {
        let (mut ended, mut down, mut changed) = (vec![], vec![], false);
        for c in contacts {
            let at = Contact { phase: Phase::Moved, x: c.x.clamp(0.0, 1.0), y: c.y.clamp(0.0, 1.0), ..*c };
            match (self.fingers.iter().position(|f| f.at.id == c.id), c.phase.ends()) {
                (Some(i), true) => {
                    self.fingers.remove(i);
                    ended.push(Contact { phase: c.phase, ..at });
                }
                (Some(i), false) => {
                    changed |= self.fingers[i].at != at;
                    self.fingers[i] = Finger { at, heard: now };
                }
                // Those that end leave room only in the next frame.
                (None, _) if c.phase == Phase::Down && self.fingers.len() + ended.len() < TOUCH_MAX => {
                    self.fingers.push(Finger { at, heard: now });
                    down.push(c.id);
                }
                _ => {}
            }
        }
        if changed || !ended.is_empty() || !down.is_empty() { self.frame(ended, &down) } else { Ok(()) }
    }

    pub fn pen(&mut self, p: &PenState, now: Instant) -> Result<(), String> {
        let was = self.pen.map(|(p, _)| p);
        if !p.in_range() {
            return self.lift();
        }
        // Another end of the pen is another tool.
        if was.is_some_and(|w| w.eraser() != p.eraser()) {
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
        self.pen = Some((p, now));
        if was == Some(p) { Ok(()) } else { self.device.pen(&p).inspect_err(|_| self.pen = None) }
    }

    fn lift(&mut self) -> Result<(), String> {
        match self.pen.take() {
            Some((p, _)) => self.device.pen(&PenState { flags: 0, pressure: 0, ..p }),
            None => Ok(()),
        }
    }

    /// Cancels everything.
    pub fn release_all(&mut self) -> Result<(), String> {
        self.cancel(|_| true)?;
        self.lift()
    }

    fn cancel(&mut self, which: impl Fn(&Finger) -> bool) -> Result<(), String> {
        let (gone, kept) = std::mem::take(&mut self.fingers).into_iter().partition(which);
        self.fingers = kept;
        let ended: Vec<Contact> = Vec::into_iter(gone).map(|f| Contact { phase: Phase::Cancelled, ..f.at }).collect();
        if ended.is_empty() { Ok(()) } else { self.frame(ended, &[]) }
    }

    /// Ends what the viewer has said nothing about for too long. Call it a few times a second. True: something was.
    pub fn expire(&mut self, now: Instant) -> Result<bool, String> {
        let old = |t: Instant| now.saturating_duration_since(t) >= EXPIRE_AFTER;
        let before = (self.fingers.len(), self.pen.is_some());
        self.cancel(|f| old(f.heard))?;
        if self.pen.is_some_and(|(_, t)| old(t)) {
            self.lift()?;
        }
        Ok(before != (self.fingers.len(), self.pen.is_some()))
    }

    /// Says again what is down, for a system that forgets it otherwise.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn refresh(&mut self) -> Result<(), String> {
        self.frame(vec![], &[])?;
        match self.pen {
            Some((p, _)) => self.device.pen(&p).inspect_err(|_| self.pen = None),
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
        pen: Vec<PenState>,
        broken: bool,
    }

    impl PointerDevice for Fake {
        fn touch(&mut self, frame: &[Contact]) -> Result<(), String> {
            self.frames.push(frame.iter().map(|c| (c.id, c.phase, c.x)).collect());
            if self.broken { Err("no".into()) } else { Ok(()) }
        }
        fn pen(&mut self, pen: &PenState) -> Result<(), String> {
            self.pen.push(*pen);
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
        t.touch(&[c(5, Moved, 0.1), c(6, Up, 0.1)], now).unwrap(); // never went down
        assert!(frames(&mut t).is_empty() && !t.any());
        t.touch(&[c(1, Down, -3.0)], now).unwrap();
        t.touch(&[c(2, Down, 0.5)], now).unwrap();
        t.touch(&[c(2, Moved, 0.5)], now).unwrap(); // a confirmation
        t.touch(&[c(1, Down, 0.2)], now).unwrap(); // it is down already
        t.touch(&[c(1, Up, 0.3), c(2, Moved, 0.6)], now).unwrap();
        t.touch(&[c(1, Moved, 0.3)], now).unwrap();
        t.touch(&[c(2, Cancelled, 0.6)], now).unwrap();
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
            t.touch(&[c(id, Down, 0.5)], now).unwrap();
        }
        t.touch(&[c(11, Moved, 0.7), c(11, Up, 0.7)], now).unwrap();
        // One up, one down in the same moment: eleven in one frame.
        t.touch(&[c(0, Up, 0.5), c(20, Down, 0.5)], now).unwrap();
        assert!(frames(&mut t).iter().all(|f| f.len() <= 10));
        t.touch(&[c(21, Down, 0.5)], now).unwrap();
        assert_eq!(frames(&mut t)[0].last(), Some(&(21, Down, 0.5)));
    }

    #[test]
    fn what_isnt_confirmed_ends() {
        let (mut t, start) = (Contacts::new(Fake::default()), Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        let draws = PenState { flags: PEN_TOUCHES, pressure: 9, ..PenState::GONE };
        t.touch(&[c(1, Down, 0.1), c(2, Down, 0.2)], start).unwrap();
        t.pen(&draws, start).unwrap();
        t.touch(&[c(2, Moved, 0.2)], at(500)).unwrap();
        assert!(!t.expire(at(1900)).unwrap());
        frames(&mut t);
        t.device.pen.clear();
        assert!(t.expire(at(2000)).unwrap());
        assert_eq!(frames(&mut t), [[(2, Moved, 0.2), (1, Cancelled, 0.1)]]);
        assert_eq!((t.device.pen.len(), t.device.pen[0].in_range()), (1, false));
        t.pen(&draws, at(2000)).unwrap();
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
        t.pen(&PenState::GONE, now).unwrap();
        t.pen(&p(PEN_TOUCHES), now).unwrap();
        t.pen(&p(PEN_TOUCHES), now).unwrap();
        t.pen(&p(PEN_IN_RANGE | PEN_ERASER), now).unwrap();
        t.pen(&PenState::GONE, now).unwrap();
        let on = PenState { flags: PEN_TOUCHES | PEN_IN_RANGE, x: 0.25, y: 1.0, pressure: 100, tilt_x: 90, tilt_y: -90, rotation: 10 };
        let gone = PenState { flags: 0, pressure: 0, ..on };
        let eraser = PenState { flags: PEN_IN_RANGE | PEN_ERASER, pressure: 0, ..on };
        assert_eq!(t.device.pen, [on, gone, eraser, gone]);
    }

    #[test]
    fn after_an_error_nothing_is_down() {
        let (mut t, now) = (Contacts::new(Fake { broken: true, ..Default::default() }), Instant::now());
        assert!(t.touch(&[c(1, Down, 0.5)], now).is_err());
        assert!(t.pen(&PenState { flags: PEN_TOUCHES, ..PenState::GONE }, now).is_err());
        assert!(!t.any());
        t.device.broken = false;
        t.touch(&[c(1, Moved, 0.6)], now).unwrap();
        assert_eq!(frames(&mut t).len(), 1, "it has to come down again");
    }
}

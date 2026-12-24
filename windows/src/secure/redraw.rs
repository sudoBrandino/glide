//! When the helper may say that the field is clean (docs/design/SECURE_DESKTOP.md, "What a viewer leaves in the
//! field"). Windows takes keys at once, and the program with the field draws the result some time later. Until then a
//! picture would show the next viewer what the one before typed, with the eye open even the letters. Without Windows
//! calls.
//!
//! Nothing tells for certain that the field was drawn again. So several things have to come together: the program answers,
//! then there is time, then nothing changes on its screen any more, and it still answers with the same window in front. One
//! that hangs shows the old field without a change, and doesn't answer.

use super::pipe_b::Tick;
use zeroize::Zeroizing;

/// So long after the program's answer comes the first picture that counts. In ms.
pub const DRAWN: Tick = 500;
/// Two equal pictures are at least so far apart. In ms.
const APART: Tick = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Only time.
    Nothing,
    /// The program in front has to answer: `answered`.
    Answer,
    /// A picture of its window, taken now: `picture`.
    Picture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Step {
    #[default]
    Ask,
    Wait(Tick),
    /// There is a picture since then.
    Compare(Tick),
    AskAgain,
}

/// Starts anew whenever something doesn't fit. It has no end by itself: as long as the program hangs or draws, nobody gets
/// a picture. One check goes over many looks, because the service wants to hear from the helper in between.
#[derive(Debug, Default)]
pub struct Redraw {
    prompt: u64,
    step: Step,
    /// Only in this process. The broker can read the memory for pictures at any time.
    picture: Zeroizing<Vec<u8>>,
}

impl Redraw {
    /// Keys went out, another viewer has come, or no window may be shown.
    pub fn start(&mut self) {
        *self = Redraw::default();
    }

    /// `prompt`: the number of the window in front.
    pub fn needs(&mut self, prompt: u64, now: Tick) -> Need {
        if prompt != self.prompt {
            self.start();
            self.prompt = prompt;
        }
        match self.step {
            Step::Ask | Step::AskAgain => Need::Answer,
            Step::Wait(t) if now.saturating_sub(t) < DRAWN => Need::Nothing,
            Step::Compare(t) if now.saturating_sub(t) < APART => Need::Nothing,
            Step::Wait(_) | Step::Compare(_) => Need::Picture,
        }
    }

    /// Whether the program answered, and `prompt`: which window was in front after that. True: the field is clean.
    pub fn answered(&mut self, yes: bool, prompt: Option<u64>, now: Tick) -> bool {
        let good = yes && prompt == Some(self.prompt);
        match self.step {
            Step::Ask if good => self.step = Step::Wait(now),
            Step::AskAgain if good => {
                self.start();
                return true;
            }
            _ => self.start(),
        }
        false
    }

    /// `now`: when the picture was complete.
    pub fn picture(&mut self, new: &[u8], now: Tick) {
        if matches!(self.step, Step::Compare(_)) && *self.picture == *new {
            self.step = Step::AskAgain;
        } else {
            self.picture = Zeroizing::new(new.to_vec());
            self.step = Step::Compare(now);
        }
    }
}

/// A wait that is so long gets a line in the event log. In ms.
const LONG: Tick = 10_000;

/// How long the next viewer waits for the redraw. In seconds, for the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slow {
    /// It still does.
    Waiting(u32),
    /// The field is clean now.
    Took(u32),
}

/// Measures that wait. Whatever keeps the field from being cleared isn't part of it.
#[derive(Debug, Default)]
pub struct Waits {
    since: Option<Tick>,
    told: bool,
}

impl Waits {
    /// There is nothing to wait for, or something else has to happen first.
    pub fn stop(&mut self) {
        *self = Waits::default();
    }

    /// To be asked at every look while it goes on. A line once.
    pub fn goes_on(&mut self, now: Tick) -> Option<Slow> {
        let ms = now.saturating_sub(*self.since.get_or_insert(now));
        let tell = ms >= LONG && !self.told;
        self.told |= tell;
        tell.then_some(Slow::Waiting((ms / 1000) as u32))
    }

    /// The field is clean.
    pub fn over(&mut self, now: Tick) -> Option<Slow> {
        let ms = self.since.map_or(0, |t| now.saturating_sub(t));
        self.stop();
        (ms >= LONG).then_some(Slow::Took((ms / 1000) as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Tick = 1_000_000;
    const LETTERS: u8 = 1;
    const EMPTY: u8 = 0;

    /// The helper's loop, one look each 50 ms. `screen`: what the window shows, `answers`: whether it does, and `front`: its
    /// number, each by the time since the keys. The time when the field counts as clean, and what is on the screen then.
    fn clean(screen: impl Fn(Tick) -> u8, answers: impl Fn(Tick) -> bool, front: impl Fn(Tick) -> u64) -> Option<(Tick, u8)> {
        let mut r = Redraw::default();
        for ms in (0..20_000).step_by(50) {
            let now = T + ms;
            match r.needs(front(ms), now) {
                Need::Nothing => {}
                Need::Answer => {
                    if r.answered(answers(ms), Some(front(ms)), now) {
                        return Some((ms, screen(ms)));
                    }
                }
                Need::Picture => r.picture(&[screen(ms)], now),
            }
        }
        None
    }

    #[test]
    fn a_long_wait_is_reported() {
        let mut w = Waits::default();
        assert_eq!((w.goes_on(T), w.goes_on(T + LONG - 1), w.over(T + LONG - 1)), (None, None, None), "not long");
        assert_eq!((w.goes_on(T), w.goes_on(T + LONG), w.goes_on(T + 2 * LONG)), (None, Some(Slow::Waiting(10)), None), "once");
        assert_eq!((w.over(T + 34_567), w.over(T + 50_000)), (Some(Slow::Took(34)), None));
        // Somebody at the PC types in between: it starts anew.
        w.goes_on(T);
        w.stop();
        assert_eq!((w.goes_on(T + LONG), w.over(T + LONG + 1)), (None, None));
    }

    #[test]
    fn no_picture_before_the_field_was_drawn_again() {
        let at = |t: Tick| move |ms: Tick| if ms < t { LETTERS } else { EMPTY };
        // The usual case takes less than a second.
        let (ms, shows) = clean(at(30), |_| true, |_| 7).unwrap();
        assert_eq!(shows, EMPTY);
        assert!((DRAWN + APART..1000).contains(&ms), "{ms}");
        // Its program was busy and answers late: the time counts from there.
        for late in [200, 1000, 5000] {
            let (ms, shows) = clean(at(late + DRAWN - 50), |ms| ms >= late, |_| 7).unwrap();
            assert_eq!(shows, EMPTY, "{late}");
            assert!(ms >= late + DRAWN + APART, "{late}: {ms}");
        }
        // It draws just between the two pictures.
        assert_eq!(clean(at(DRAWN + 50), |_| true, |_| 7).unwrap().1, EMPTY);
        // It hangs, and shows the letters all the time.
        assert_eq!(clean(|_| LETTERS, |_| false, |_| 7), None);
        // Or it answered once before that.
        assert_eq!(clean(|_| LETTERS, |ms| ms == 0, |_| 7), None);
    }

    #[test]
    fn the_screen_has_to_be_still() {
        // A cursor that blinks doesn't keep it from that for long. Something that always moves does.
        assert!(clean(|ms| (ms / 530 % 2) as u8, |_| true, |_| 7).unwrap().0 < 1500);
        assert_eq!(clean(|ms| (ms / 50 % 251) as u8, |_| true, |_| 7), None);
        // Something moves until the password was checked, as after Enter.
        let (ms, _) = clean(|ms| if ms < 3000 { (ms / 50) as u8 } else { 99 }, |_| true, |_| 7).unwrap();
        assert!(ms >= 3000 + APART);
    }

    #[test]
    fn it_is_the_same_window_all_the_time() {
        let (ms, _) = clean(|_| EMPTY, |_| true, |ms| if ms < 600 { 7 } else { 8 }).unwrap();
        assert!(ms >= 600 + DRAWN + APART, "{ms}");
        // Another one, or none, came while the last answer was on its way.
        for front in [Some(8), None] {
            let mut r = Redraw::default();
            assert_eq!(r.needs(7, T), Need::Answer);
            r.answered(true, Some(7), T);
            r.picture(&[EMPTY], T + DRAWN);
            r.picture(&[EMPTY], T + DRAWN + APART);
            assert_eq!(r.step, Step::AskAgain);
            assert!(!r.answered(true, front, T + DRAWN + APART));
            assert_eq!((r.step, r.picture.len()), (Step::Ask, 0));
        }
    }

    #[test]
    fn each_time_counts_from_its_own_moment() {
        let mut r = Redraw::default();
        assert_eq!(r.needs(7, T), Need::Answer);
        r.answered(true, Some(7), T + 150);
        assert_eq!(r.needs(7, T + 150 + DRAWN - 1), Need::Nothing);
        assert_eq!(r.needs(7, T + 150 + DRAWN), Need::Picture);
        // Taking it took a while.
        r.picture(&[EMPTY], T + 900);
        assert_eq!(r.needs(7, T + 900 + APART - 1), Need::Nothing);
        assert_eq!(r.needs(7, T + 900 + APART), Need::Picture);
    }
}

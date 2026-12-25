//! A session's `SessionFit` on a thread of its own. The desktop may take seconds to answer; the
//! picture, input and leaving never wait for that.
//!
//! While several displays are shown (PROTOCOL.md §13) none is fitted: `hold`.

use super::keeper::{Keeper, Plan, SessionFit};
use super::ViewerScreen;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often it's asked whether something has to change, when nothing is new.
const EVERY: Duration = Duration::from_millis(100);
/// The same before the first picture.
const EVERY_FIRST: Duration = Duration::from_millis(20);
/// The first picture of a display waits this long at most to learn whether that one changes first.
const FIRST_ANSWER: Duration = Duration::from_secs(1);

enum Say {
    Wish(u8),
    Hold(bool),
    Screen(ViewerScreen),
    /// Has something to change? `desktop`: no lock screen and no prompt.
    Look { display: Option<u32>, device: Option<String>, fps: u32, desktop: bool },
    /// Capture has ended: change it.
    Go,
    /// Not now after all; think again at the next look.
    Again,
    Picture,
}

/// To every `Look` and `Go`.
struct Answer {
    pref: u8,
    /// How many wishes it knows.
    wishes: u32,
    /// It knows that no display is to be fitted.
    held: bool,
    /// Something has to change: capture has to end, then `Go`.
    change: bool,
    /// `Go` is done.
    done: bool,
    /// Better no picture yet.
    wait: bool,
    /// After `Go`: a picture has to show that it worked.
    unseen: bool,
}

enum Act {
    Apply(Plan),
    GiveUp,
}

/// What the session has to do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Nothing,
    /// End capture, then call `go`.
    EndCapture,
    /// The display is being changed: no capture now.
    Wait,
    /// It has changed: look at the displays again.
    Changed,
}

/// The session's side. Dropping it ends the session for the keeper.
pub struct FitTask {
    say: Sender<Say>,
    answers: Receiver<Answer>,
    pref: u8,
    wishes: u32,
    known_wishes: u32,
    /// Since when no display is to be fitted.
    hold: Option<Instant>,
    /// The display has its own mode, as far as that can be had.
    held: bool,
    /// No answer yet that allows a first picture of `wanted`, since then.
    first: bool,
    since: Instant,
    wanted: Option<u32>,
    /// An answer is still to come.
    asked: bool,
    going: bool,
    unseen: bool,
    /// Something is new since the last look.
    new: bool,
    /// What the last look was about.
    display: Option<u32>,
    looked: Option<Instant>,
}

fn serve(mut fit: SessionFit, from: Receiver<Say>, to: Sender<Answer>) {
    let mut act = None;
    let mut wishes = 0;
    for say in from {
        let done = match say {
            Say::Wish(p) => {
                fit.wish(p);
                wishes += 1;
                continue;
            }
            Say::Hold(on) => {
                fit.hold(on);
                continue;
            }
            Say::Screen(s) => {
                fit.viewer_screen(s);
                continue;
            }
            Say::Picture => {
                fit.picture();
                continue;
            }
            Say::Again => {
                act = None;
                fit.think_again();
                continue;
            }
            Say::Look { display, device, fps, desktop } => {
                act = None;
                if !desktop {
                    // Not on a prompt or the lock screen; there may be no picture either.
                    fit.no_picture_expected();
                } else if fit.failed() {
                    act = (!fit.later()).then_some(Act::GiveUp);
                } else {
                    act = fit.plan(display, fps, || device).map(Act::Apply);
                }
                false
            }
            Say::Go => {
                match act.take() {
                    Some(Act::Apply(p)) => fit.apply(p),
                    Some(Act::GiveUp) => fit.give_up(),
                    None => {}
                }
                true
            }
        };
        let a = Answer { pref: fit.pref(), wishes, held: fit.held(), change: act.is_some(), done, wait: fit.should_wait(), unseen: fit.unseen() };
        if to.send(a).is_err() {
            return;
        }
    }
}

impl FitTask {
    pub fn start(keeper: &Arc<Keeper>, id: u64, view: Option<(u32, u32)>) -> FitTask {
        let (say, from) = channel();
        let (to, answers) = channel();
        let k = keeper.clone();
        // Without the thread nothing answers, and the display stays as it is.
        let _ = std::thread::Builder::new().name("session display".into()).spawn(move || serve(k.session(id, view), from, to));
        FitTask {
            say,
            answers,
            pref: keeper.pref(),
            wishes: 0,
            known_wishes: 0,
            hold: None,
            held: false,
            first: true,
            since: Instant::now(),
            wanted: None,
            asked: false,
            going: false,
            unseen: false,
            new: true,
            display: None,
            looked: None,
        }
    }

    /// SetDisplayPreference.
    pub fn wish(&mut self, pref: u8) {
        self.wishes += 1;
        self.new = true;
        let _ = self.say.send(Say::Wish(pref));
    }

    /// Whether every display is shown now, which none is fitted for. True = those next to the main one may
    /// start: it has its own mode again, or doesn't get it now. Called all the time.
    pub fn hold(&mut self, on: bool) -> bool {
        if on != self.hold.is_some() {
            (self.hold, self.held, self.new) = (on.then(Instant::now), false, true);
            let _ = self.say.send(Say::Hold(on));
        }
        // A desktop that doesn't answer holds up nothing.
        self.held || !self.going && self.hold.is_none_or(|t| t.elapsed() >= FIRST_ANSWER)
    }

    pub fn viewer_screen(&mut self, s: ViewerScreen) {
        self.new = true;
        let _ = self.say.send(Say::Screen(s));
    }

    /// The preference that holds; None while the viewer's last choice isn't answered.
    pub fn pref(&self) -> Option<u8> {
        (self.known_wishes == self.wishes).then_some(self.pref)
    }

    /// Better no first picture yet.
    pub fn should_wait(&self) -> bool {
        self.first && self.since.elapsed() < FIRST_ANSWER
    }

    /// There is a picture.
    pub fn picture(&mut self) {
        if std::mem::take(&mut self.unseen) {
            let _ = self.say.send(Say::Picture);
        }
    }

    /// Called all the time; never waits.
    pub fn step(&mut self, display: Option<u32>, fps: u32, desktop: bool, device: impl FnOnce() -> Option<String>) -> Step {
        if self.wanted != display {
            (self.wanted, self.first, self.since) = (display, true, Instant::now());
        }
        let about_this = self.display == display;
        match self.answers.try_recv() {
            Ok(a) => {
                self.asked = false;
                (self.pref, self.known_wishes) = (a.pref, a.wishes);
                self.held = a.held && !a.change && !a.done && self.hold.is_some();
                if about_this && self.looked.is_some() {
                    self.first &= a.wait;
                }
                if a.done {
                    (self.going, self.unseen, self.new) = (false, a.unseen, true);
                    return Step::Changed;
                }
                if a.change && desktop && about_this {
                    return Step::EndCapture;
                }
                if a.change {
                    let _ = self.say.send(Say::Again);
                }
            }
            Err(TryRecvError::Empty) if self.going => return Step::Wait,
            Err(TryRecvError::Empty) => {}
            // The thread is gone: the display stays as it is.
            Err(TryRecvError::Disconnected) => {
                (self.first, self.going, self.known_wishes, self.held) = (false, false, self.wishes, true);
                return Step::Nothing;
            }
        }
        let every = if self.first { EVERY_FIRST } else { EVERY };
        let due = self.new || !about_this || self.looked.is_none_or(|t| t.elapsed() >= every);
        if due && !self.asked {
            (self.asked, self.new, self.display, self.looked) = (true, false, display, Some(Instant::now()));
            let _ = self.say.send(Say::Look { display, device: device(), fps, desktop });
        }
        Step::Nothing
    }

    /// Capture has ended.
    pub fn go(&mut self) {
        (self.going, self.asked) = (true, true);
        let _ = self.say.send(Say::Go);
    }
}

//! A question in the viewer's window, above the picture: whether the pairing codes match, or before
//! something happens on the other computer. The rules
//! that keep a stray key or click from allowing something are `ui::prompt`'s, and as on Windows the
//! window must have been in front for a while before a yes counts.

use super::pane::{Content, Pane};
use super::window::Event;
use crate::net::PairPrompt;
use crate::seckey::confirm::CONFIRM_ARM_DELAY;
use crate::ui::prompt::{Answer, Mark, Middle, Prompt, Shown, WIDTH};
use crate::ui::session::Picture;
use crate::ui::widgets::Kind;
use crate::viewer::power::Chosen;
use crate::viewer::typing;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// From the thread that connects.
pub struct Request {
    pub prompt: PairPrompt,
    /// Set once nobody waits for the answer any more.
    pub cancel: Arc<AtomicBool>,
    pub reply: mpsc::Sender<bool>,
}

/// What it is about.
enum About {
    Pairing(Request),
    /// Something in the menu.
    Command(Command),
}

/// What happens after a yes.
pub enum Command {
    Power(Chosen),
    /// This text is typed there, over this connection.
    Type(typing::Text, u64),
}

/// A question while it is on the screen.
pub struct Question {
    about: About,
    asked: Asked,
    pane: Pane,
    /// Since when it has been in front of the user, in a window with the keyboard.
    front: Option<Instant>,
    armed: bool,
    /// A test's answer (`test-hooks` builds): given as soon as one counts.
    hook: Option<bool>,
}

struct Asked {
    shown: Shown,
    answer: Option<Answer>,
}

impl Content for Asked {
    fn size(&self) -> (f32, f32) {
        (WIDTH, self.shown.height())
    }
    fn ui(&mut self, ui: &mut egui::Ui) {
        self.answer = self.answer.take().or(self.shown.ui(ui));
    }
}

/// What a look at the question brings.
#[derive(Default)]
pub struct Look {
    /// To show from now on, if it changed.
    pub picture: Option<Picture>,
    /// The user's answer. It has been passed on.
    pub answer: Option<bool>,
}

fn prompt(p: &PairPrompt) -> Prompt {
    let headline = crate::net::pair_headline(p);
    let (heading, text) = headline.split_once('\n').unwrap_or((&headline, ""));
    Prompt {
        heading: heading.into(),
        text: text.into(),
        mark: Mark::Pair,
        middle: Middle::Code(p.code.clone()),
        facts: vec![("Its key".into(), p.host_fingerprint.clone()), ("This PC’s key".into(), p.viewer_fingerprint.clone())],
        note: "Confirm there as well. If the codes differ, choose Cancel: something is intercepting the connection.".into(),
        answers: vec![("The codes match".into(), Kind::Primary)],
        no: "Cancel".into(),
        guarded: true,
    }
}

impl Question {
    /// `focused`: the window has the keyboard.
    pub fn new(request: Request, focused: bool, now: Instant) -> Question {
        let hook = crate::util::test_hook("GLIDE_PAIR_CONFIRM").map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "y" | "yes"));
        let p = prompt(&request.prompt);
        Question { hook, ..Question::about(About::Pairing(request), p, focused, now) }
    }

    /// Before `c` is done.
    pub fn before(c: Command, q: crate::viewer::power::Question, focused: bool, now: Instant) -> Question {
        let p = Prompt {
            heading: q.title,
            text: q.text,
            mark: Mark::Attention,
            middle: Middle::None,
            facts: Vec::new(),
            note: String::new(),
            answers: vec![(q.yes.into(), if q.danger { Kind::Danger } else { Kind::Primary })],
            no: "Cancel".into(),
            guarded: true,
        };
        Question::about(About::Command(c), p, focused, now)
    }

    fn about(about: About, p: Prompt, focused: bool, now: Instant) -> Question {
        Question { about, asked: Asked { shown: Shown::floating(p), answer: None }, pane: Pane::new(now), front: focused.then_some(now), armed: false, hook: None }
    }

    /// What a yes is for; None: pairing, which has its answer already.
    pub fn command(self) -> Option<Command> {
        match self.about {
            About::Pairing(_) => None,
            About::Command(c) => Some(c),
        }
    }

    /// Nobody waits for the answer any more. `stands`: the connection it was chosen for does.
    pub fn over(&self, stands: impl Fn(&Command) -> bool) -> bool {
        match &self.about {
            About::Pairing(r) => r.cancel.load(Ordering::SeqCst),
            About::Command(c) => !stands(c),
        }
    }

    /// `corner`: where it is in the window.
    pub fn on_event(&mut self, e: Event, corner: (i32, i32), now: Instant) {
        if let Event::Focus(on) = e {
            self.front = on.then_some(now);
            // At once: a key may follow before the next look.
            self.arm(false, now);
        }
        self.pane.on_event(e, corner, now);
    }

    fn arm(&mut self, on: bool, now: Instant) {
        if std::mem::replace(&mut self.armed, on) != on {
            self.asked.shown.arm(on);
            self.pane.due = Some(now);
        }
    }

    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.pane.due_in(now)
    }

    /// Draws it if it is time, for a window of this size (logical units) and scale.
    pub fn look(&mut self, window: (i32, i32), scale: u32, now: Instant) -> Look {
        // The tests' answer needs nobody to bring the window forward.
        if self.hook.is_some() {
            self.front.get_or_insert(now);
        }
        if self.front.is_some_and(|t| now.saturating_duration_since(t) >= CONFIRM_ARM_DELAY) {
            self.arm(true, now);
        }
        let hook = self.hook.take_if(|_| self.armed);
        let picture = self.pane.draw(&mut self.asked, window, scale, self.front.is_some(), now);
        let answer = hook.or(self.asked.answer.take().map(|a| a != Answer::No));
        if let Some(yes) = answer {
            if let About::Pairing(r) = &self.about {
                let _ = r.reply.send(yes);
            }
        }
        Look { picture, answer }
    }
}

#[cfg(test)]
mod tests {
    use super::super::keys::Key;
    use super::super::picture::pixels;
    use super::*;

    const WINDOW: (i32, i32) = (1280, 800);
    const ENTER: u32 = 0xFF0D;
    const TAB: u32 = 0xFF09;

    struct Test {
        q: Question,
        reply: mpsc::Receiver<bool>,
        now: Instant,
        last: Option<Picture>,
    }

    impl Test {
        fn new(focused: bool) -> Test {
            let (tx, reply) = mpsc::channel();
            let prompt = PairPrompt {
                code: "482 913".into(),
                host_fingerprint: "3f8a 91c2 7d04 e6b5".into(),
                viewer_fingerprint: "b07e 55d1 0c9a 42f8".into(),
                target: "studio:7420".into(),
                peer: "studio:7420".into(),
                inbound: false,
            };
            let now = Instant::now();
            Test { q: Question::new(Request { prompt, cancel: Arc::default(), reply: tx }, focused, now), reply, now, last: None }
        }

        fn wait(&mut self, ms: u64) -> Option<bool> {
            self.now += Duration::from_millis(ms);
            let l = self.q.look(WINDOW, 180, self.now);
            self.last = l.picture.or(self.last.take());
            l.answer
        }

        /// Until it could be answered, if it can at all.
        fn settle(&mut self) {
            for _ in 0..15 {
                assert_eq!(self.wait(100), None);
            }
        }

        fn press(&mut self, sym: u32) -> Option<bool> {
            for down in [true, false] {
                self.q.on_event(Event::Key(Key { code: 0, sym, repeats: false }, down), (0, 0), self.now);
            }
            self.wait(20).or_else(|| self.wait(20))
        }

        /// The middle of the button for yes: at the right edge of the lower one.
        fn click_yes(&mut self) -> Option<bool> {
            let corner = (410, 200);
            let (x, y) = (410.0 + WIDTH as f64 - 60.0, 200.0 + self.q.asked.shown.height() as f64 - 40.0);
            self.q.on_event(Event::Pointer(Some((x, y))), corner, self.now);
            self.wait(20);
            for down in [true, false] {
                self.q.on_event(Event::Button(0, down), corner, self.now);
                if let Some(a) = self.wait(20) {
                    return Some(a);
                }
            }
            self.wait(20)
        }
    }

    #[test]
    fn both_answers() {
        let mut a = Test::new(true);
        a.settle();
        assert_eq!(a.click_yes(), Some(true));
        assert_eq!(a.reply.try_recv(), Ok(true));

        let mut a = Test::new(true);
        a.settle();
        a.press(TAB);
        assert_eq!(a.press(ENTER), Some(true), "with the keyboard alone");

        for sym in [ENTER, 0x20, 0xFF1B] {
            let mut a = Test::new(true);
            a.settle();
            assert_eq!(a.press(sym), Some(false), "{sym:x}: no has the keyboard");
            assert_eq!(a.reply.try_recv(), Ok(false));
        }
    }

    #[test]
    fn a_yes_needs_the_window_in_front_for_a_while() {
        // Too early.
        let mut a = Test::new(true);
        a.wait(100);
        assert_eq!(a.click_yes(), None);
        // Never in front.
        let mut a = Test::new(false);
        a.settle();
        assert_eq!(a.click_yes(), None);
        // In front a moment ago, and only just again.
        let mut a = Test::new(true);
        a.settle();
        for on in [false, true] {
            a.q.on_event(Event::Focus(on), (0, 0), a.now);
        }
        assert_eq!(a.click_yes(), None);
        a.press(TAB);
        assert_ne!(a.press(ENTER), Some(true));
        assert!(!matches!(a.reply.try_recv(), Ok(true)));
        // Then it counts.
        let mut a = Test::new(false);
        a.settle();
        a.q.on_event(Event::Focus(true), (0, 0), a.now);
        a.settle();
        assert_eq!(a.click_yes(), Some(true));
    }

    #[test]
    fn it_fits_the_window_and_rests() {
        let mut a = Test::new(true);
        a.settle();
        let p = a.last.clone().expect("a picture");
        assert_eq!((p.w, p.pixels.len()), (690, (p.w * p.h) as usize), "at 150%");
        assert_eq!(p.h, pixels((0, a.q.asked.shown.height() as i32), 180).1);
        assert_eq!((p.pixels[0], p.pixels[(p.w * p.h / 2) as usize + 345] >> 24), (0, 255), "round corners, solid inside");
        // Its buttons fade in by the real clock.
        let rests = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            a.wait(25);
            a.q.due_in(a.now).is_none_or(|d| d > Duration::from_millis(200))
        });
        assert!(rests, "drawn again although nothing moves");
        // In a window smaller than it, all of it can still be reached.
        a.q.on_event(Event::Resized, (0, 0), a.now);
        let small = a.q.look((320, 200), 120, a.now).picture.expect("drawn again");
        assert_eq!((small.w, small.h), (320, 200));
    }
}

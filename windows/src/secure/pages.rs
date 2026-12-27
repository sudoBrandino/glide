//! What the set-up window shows (docs/design/SECURE_DESKTOP.md, "Consent"), and what a click there sends to the service.
//! Without Windows calls: `win::window` draws it.

use super::broker::Permissions;
use super::pipe_c::{Closed, Failure, FromWindow, ToWindow};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// The service hasn't said yet whether set-up is open.
    Opening,
    /// Nobody asks. With the reason why the last attempt failed.
    Waiting(Option<Failure>),
    /// The person types the code of this one.
    Asks { n: u32, name: String },
    /// The service compares.
    Sent { name: String },
    /// The person compares, on the Ctrl+Alt+Del screen.
    Compares { name: String },
    Done { name: String },
    Over(Over),
}

/// Why it can't go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    Closed(Closed),
    /// The service isn't there, or ended in the middle.
    NoService,
    /// The same, or it says nothing, after a code was sent. It can have allowed the computer.
    Unsure,
    /// Nobody has looked for a while what is on the screen, see `Watch`.
    Unwatched,
}

/// Why the window wants to end. The service has the last word: it can have allowed the computer a moment before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    /// The person clicked *Cancel*.
    Person,
    Because(Over),
}

/// So long for the last word.
const LAST_WORD: Duration = Duration::from_secs(2);

pub struct Pages {
    step: Step,
    account: String,
    /// Who is allowed already: some names, how many they are, and how many for other accounts.
    already: Vec<String>,
    mine: u32,
    others: u32,
    may: Permissions,
    /// What they chose for the one that is allowed now.
    given: Permissions,
    code: String,
    /// The last attempt's number.
    n: u32,
    /// It waits for the service's last word, since then.
    leaving: Option<(Leave, Instant)>,
    /// Nobody has looked for a while what is on the screen, so something else can have shown a code.
    missed: bool,
    /// Nothing is left to show.
    gone: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    Lock,
    Prompts,
}

/// One of the two boxes to tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: &'static str,
    pub means: &'static str,
    pub on: bool,
}

/// One paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Glide's own words.
    Own(String),
    /// A name that came from elsewhere, with what it is. It gets a place of its own: in a sentence, it could change what
    /// that says.
    Name(&'static str, String),
    /// Several of them, below each other.
    Names(&'static str, Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Another one for each computer that asks: what is ticked and typed belongs to it.
    pub attempt: u32,
    pub title: &'static str,
    /// What went wrong before.
    pub notice: Option<&'static str>,
    pub text: Vec<Part>,
    /// The lock screen, then administrator prompts.
    pub choices: Option<[Choice; 2]>,
    /// The line above the field for the code. None: no field.
    pub code: Option<&'static str>,
    /// Whether *Continue* can be clicked. None: it isn't there.
    pub go_on: Option<bool>,
    pub close: &'static str,
}

const LOCK: &str = "Use the lock screen";
const LOCK_MEANS: &str = "It can type on the lock screen, and it sees everything there, also what you type. The password or PIN is still needed. When it disconnects, this PC locks again.";
const PROMPTS: &str = "Answer administrator prompts";
const PROMPTS_MEANS: &str = "Whoever uses that computer can then install software and change anything on this PC. That makes them an administrator of this PC. It also sees what somebody here types into a prompt.";

impl Default for Pages {
    fn default() -> Pages {
        let none = Permissions::default();
        Pages { step: Step::Opening, account: String::new(), already: vec![], mine: 0, others: 0, may: none, given: none, code: String::new(), n: 0, leaving: None, missed: false, gone: false }
    }
}

impl Pages {
    /// `shown`: how a name looks later, on the line at the top of the secure screen.
    pub fn told(&mut self, m: ToWindow, shown: impl Fn(&str) -> String) {
        if self.over() || self.gone {
            return;
        }
        if self.leaving.is_some() {
            match m {
                ToWindow::Done { .. } => self.leaving = None,
                // Its own word for what the window has asked for.
                ToWindow::Closed(why) => return self.leave_now((why != Closed::Cancelled).then_some(why)),
                // Which computer it is about, if that was the last word.
                ToWindow::Compare { .. } => {}
                _ => return,
            }
        }
        match m {
            ToWindow::Hello { .. } => {}
            ToWindow::Ready { account, mine, others } => {
                (self.account, self.step) = (account.to_string(), Step::Waiting(None));
                (self.mine, self.others) = (mine, others);
            }
            ToWindow::Has { name } => self.already.push(shown(&name.to_string())),
            ToWindow::Asks { n, name } => {
                // What was chosen or typed for one computer never counts for another.
                (self.may, self.code) = (Permissions::default(), String::new());
                self.n = n;
                self.step = Step::Asks { n, name: shown(&name.to_string()) };
            }
            ToWindow::Compare { .. } => self.step = Step::Compares { name: self.name() },
            ToWindow::Done { .. } => self.step = Step::Done { name: self.name() },
            ToWindow::Failed { why, .. } => self.step = Step::Waiting(Some(why)),
            ToWindow::Closed(why) => self.step = Step::Over(Over::Closed(why)),
        }
    }

    /// The window has to stop, for a reason that the service didn't give. It says nothing any more.
    pub fn stop(&mut self, why: Over) {
        if self.over() || self.gone {
            return;
        }
        // What the service said after the code can have been lost.
        let unsure = self.sent();
        self.step = Step::Over(match (self.leaving.take(), why) {
            (_, Over::NoService) if unsure => Over::Unsure,
            (Some((Leave::Because(first), _)), _) => first,
            (Some((Leave::Person, _)), _) => return self.gone = true,
            _ => why,
        });
    }

    /// The window wants to end. Some: what the service has to hear. Then its last word decides, see `told` and `waits`.
    pub fn leave(&mut self, why: Leave, now: Instant) -> Option<FromWindow> {
        if self.over() || self.leaving.is_some() {
            return None;
        }
        self.leaving = Some((why, now));
        if self.ready() {
            return Some(FromWindow::Cancel);
        }
        // Nobody can have been allowed yet.
        self.leave_now(None);
        None
    }

    /// Before anything that the person does counts: a key can come from what somebody has just seen elsewhere. What the service
    /// has to hear.
    pub fn seen(&mut self, seen: Seen, now: Instant) -> Vec<FromWindow> {
        let mut say = vec![];
        for mine in seen.changes {
            if self.ready() {
                say.extend((!self.over()).then_some(FromWindow::Screen { mine }));
            } else if !mine {
                // Nobody can say what that was. A program could show a false set-up with a code of its own, and be gone again.
                say.extend(self.leave(Leave::Because(Over::Closed(Closed::Covered)), now));
            }
        }
        say.extend(self.unwatched(seen.missed, now));
        say
    }

    /// With what `Watch` says of the time without a look, and after what the service said. Until a code has been
    /// typed, that ends set-up. A code that was typed before belongs to the right computer, so that attempt goes on. But no
    /// other one may follow. Some: as in `leave`.
    pub fn unwatched(&mut self, missed: bool, now: Instant) -> Option<FromWindow> {
        self.missed |= missed;
        if self.missed && !self.sent() { self.leave(Leave::Because(Over::Unwatched), now) } else { None }
    }

    /// A code was typed, and the attempt isn't over.
    fn sent(&self) -> bool {
        matches!(self.step, Step::Sent { .. } | Step::Compares { .. })
    }

    fn leave_now(&mut self, service: Option<Closed>) {
        match (self.leaving.take(), service) {
            (Some((Leave::Because(_), _)), Some(why)) => self.step = Step::Over(Over::Closed(why)),
            (Some((Leave::Because(why), _)), None) => self.step = Step::Over(why),
            _ => self.gone = true,
        }
    }

    /// Every now and then: the service doesn't say its last word.
    pub fn waits(&mut self, now: Instant) {
        if self.leaving.is_some_and(|(_, t)| now.duration_since(t) > LAST_WORD) {
            self.stop(Over::NoService);
        }
    }

    /// The window can go.
    pub fn gone(&self) -> bool {
        self.gone
    }

    /// The service has said that set-up is open, and hears what the window says.
    pub fn ready(&self) -> bool {
        self.step != Step::Opening
    }

    /// Nothing more comes: only *Close* is left.
    pub fn over(&self) -> bool {
        matches!(self.step, Step::Done { .. } | Step::Over(_))
    }

    pub fn allowed(&self) -> bool {
        matches!(self.step, Step::Done { .. })
    }

    /// Something else can still be on the screen, and the person has to see why it is over.
    pub fn covered(&self) -> bool {
        matches!(self.step, Step::Over(Over::Closed(Closed::Covered) | Over::Unsure | Over::Unwatched))
    }

    /// The person ticks a box, or takes the tick away.
    pub fn tick(&mut self, what: Tick) {
        if self.leaving.is_none() && matches!(self.step, Step::Asks { .. }) {
            let box_ = match what {
                Tick::Lock => &mut self.may.lock,
                Tick::Prompts => &mut self.may.prompts,
            };
            *box_ = !*box_;
        }
    }

    pub fn type_code(&mut self, text: &str) {
        if self.leaving.is_none() && matches!(self.step, Step::Asks { .. }) {
            self.code = text.into();
        }
    }

    /// The person clicks *Continue*. That counts once for each attempt.
    pub fn go_on(&mut self) -> Option<FromWindow> {
        let (Step::Asks { n, name }, Some(code), None) = (&self.step, self.whole_code(), self.leaving) else { return None };
        let m = FromWindow::Typed { n: *n, code, may: self.may };
        (self.given, self.step) = (self.may, Step::Sent { name: name.clone() });
        Some(m)
    }

    /// The code, once all is filled in: six digits, with or without the space that the other computer shows.
    fn whole_code(&self) -> Option<u32> {
        let digits: String = self.code.chars().filter(|c| !c.is_whitespace()).collect();
        let whole = digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit());
        digits.parse().ok().filter(|_| whole && (self.may.lock || self.may.prompts))
    }

    fn name(&self) -> String {
        match &self.step {
            Step::Asks { name, .. } | Step::Sent { name } | Step::Compares { name } | Step::Done { name } => name.clone(),
            _ => String::new(),
        }
    }

    /// Who could use this PC from away before this set-up. If there is anybody, the person has to know.
    fn before(&self) -> Vec<Part> {
        let mut parts = vec![];
        if !self.already.is_empty() {
            parts.push(Part::Names("Already allowed for this account:", self.already.clone()));
        }
        let more = self.mine.saturating_sub(self.already.len() as u32);
        let words = |n: u32, one: &str, many: &str| match n {
            0 => None,
            1 => Some(one.to_string()),
            n => Some(format!("{n} {many}")),
        };
        parts.extend(words(more, "And one more.", "more.").map(Part::Own));
        parts.extend(words(self.others, "One computer is allowed for another account on this PC.", "computers are allowed for other accounts on this PC.").map(Part::Own));
        parts
    }

    pub fn page(&self) -> Page {
        let own = |t: &str| Part::Own(t.into());
        let page = |title, text| Page { attempt: self.n, title, notice: None, text, choices: None, code: None, go_on: None, close: if self.over() { "Close" } else { "Cancel" } };
        let account = Part::Name("Account on this PC:", self.account.clone());
        let computer = |name: &String| Part::Name("Computer:", name.clone());
        match &self.step {
            Step::Opening => page("Administrator prompts and lock screen", vec![own("One moment\u{2026}")]),
            Step::Waiting(failed) => {
                let mut text = vec![
                    own("Another computer can use this PC's lock screen and answer its administrator prompts through Glide, if you allow it here."),
                    own("On the other computer, connect to this PC with Glide and choose \u{201C}Administrator prompts and lock screen\u{2026}\u{201D} there. It shows a code, which you type here."),
                    account,
                ];
                text.extend(self.before());
                text.push(own("Waiting for the other computer\u{2026}"));
                Page { notice: failed.map(failure), ..page("Allow another computer", text) }
            }
            Step::Asks { name, .. } | Step::Sent { name } => {
                let sent = matches!(self.step, Step::Sent { .. });
                Page {
                    choices: Some([Choice { label: LOCK, means: LOCK_MEANS, on: self.may.lock }, Choice { label: PROMPTS, means: PROMPTS_MEANS, on: self.may.prompts }]),
                    code: Some("Type the code that the other computer is showing:"),
                    go_on: Some(!sent && self.whole_code().is_some()),
                    ..page("What may this computer do?", vec![computer(name), account, own("Any computer can call itself that. If yours isn't showing a code right now, click Cancel.")])
                }
            }
            Step::Compares { name } => page(
                "Now check it from the other side",
                vec![
                    computer(name),
                    own("1.  Press Ctrl+Alt+Del on this PC's keyboard. Glide's code appears there by itself."),
                    own("2.  Compare it with the code on the other computer, and answer there."),
                    own("3.  Then press Esc here to come back."),
                    own("Do you see Windows' menu or a clock instead, or does the code come only after you pressed Esc? Then another program is imitating Glide. Answer \u{201C}Doesn't match\u{201D} on the other computer, even if the codes are the same."),
                ],
            ),
            Step::Done { name } => {
                let mut text = vec![
                    computer(name),
                    account,
                    own(match (self.given.lock, self.given.prompts) {
                        (true, true) => "It can use the lock screen and answer administrator prompts on this PC.",
                        (true, false) => "It can use the lock screen of this PC.",
                        _ => "It can answer administrator prompts on this PC.",
                    }),
                ];
                // Again: a computer that asks at once leaves nobody time to read it before.
                text.extend(self.before());
                text.push(own("You can take that back at any time in Glide's settings on this PC."));
                page("This computer is allowed", text)
            }
            Step::Over(why) => {
                let title = match why {
                    Over::Closed(Closed::Policy) => "Turned off on this PC",
                    Over::Unsure => "Set-up was interrupted",
                    _ => "Nothing was allowed",
                };
                page(title, vec![own(over(*why))])
            }
        }
    }
}

/// What the window finds out about the screen, and what the service knows of it. An administrator's program can't tell Windows'
/// own desktop from one that a program closed to administrators. Only the service can, through its helper.
///
/// A thread of its own keeps it up to date, and the window takes what it has before anything that the person does counts.
pub struct Watch {
    mine: bool,
    /// Just before the last look.
    last: Instant,
    /// The late looks of the last seconds, and how long each time without one was.
    late: VecDeque<(Instant, Duration)>,
    seen: Seen,
}

/// What was on the screen since the window has asked last.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// Each time that something else came: false. And that the window's own desktop was back: true.
    changes: Vec<bool>,
    /// There was a longer time without a look.
    missed: bool,
}

impl Seen {
    /// Something could have been there that nobody has seen.
    pub fn missed(&self) -> bool {
        self.missed
    }
}

/// The thread looks about every 10 ms. In a longer time than this without a look, something else could have been there that
/// nobody has seen.
const UNSEEN: Duration = Duration::from_millis(60);

/// Shorter ones are nothing special if they are rare. Again and again, each could hide a part of the same thing: so those
/// that are longer than the first may together take no more than the second within the third.
const LATE: (Duration, Duration, Duration) = (Duration::from_millis(35), Duration::from_millis(200), Duration::from_secs(10));

impl Watch {
    /// `at`: the window's own desktop is on the screen since then.
    pub fn new(at: Instant) -> Self {
        Self { mine: true, last: at, late: VecDeque::new(), seen: Seen::default() }
    }

    /// `mine`: the window's own desktop is on the screen. `before` and `after`: when Windows was asked.
    pub fn look(&mut self, mine: bool, before: Instant, after: Instant) {
        let gap = after.duration_since(self.last);
        let (long, most, within) = LATE;
        if gap > long {
            self.late.retain(|(at, _)| after.duration_since(*at) < within);
            self.late.push_back((after, gap));
        }
        self.seen.missed |= gap > UNSEEN || (gap > long && self.late.iter().map(|(_, gap)| *gap).sum::<Duration>() > most);
        self.last = before;
        if mine != self.mine {
            self.mine = mine;
            self.seen.changes.push(mine);
        }
    }

    pub fn take(&mut self) -> Seen {
        std::mem::take(&mut self.seen)
    }
}

/// Windows waits at most a second until it repeats a key that is held, and less than that from then on.
const REPEATS: Duration = Duration::from_millis(1200);

/// The same if somebody has set Windows to filter keys, which can make both a lot longer. In ms, as in FILTERKEYS: until it
/// takes a key, until it repeats that, and from then on; and until it takes the same key again.
pub fn repeats(filter: Option<[u32; 4]>) -> Duration {
    let Some([wait, delay, repeat, bounce]) = filter.map(|f| f.map(u64::from)) else { return REPEATS };
    REPEATS.max(Duration::from_millis(wait + delay.max(repeat) + bounce + 200))
}

/// Space and Enter, when the window has come to the screen: somebody can still hold one that was meant for what was there
/// before. Windows can't be asked. It takes all keys for released when another desktop comes, and the next repeat for a new
/// key. So each of them counts only after it was let go, or hasn't come for longer than Windows waits, see `repeats`.
pub struct Held([Option<Instant>; 2]);

impl Held {
    pub fn new(now: Instant) -> Self {
        Self([Some(now); 2])
    }

    /// Something else is on the screen.
    pub fn away(&mut self, now: Instant) {
        *self = Self::new(now);
    }

    /// Whether this key doesn't count: the first one or the second one, pressed or let go.
    pub fn ignores(&mut self, key: usize, down: bool, now: Instant, repeats: Duration) -> bool {
        let held = self.0[key].is_some_and(|t| now.duration_since(t) <= repeats);
        self.0[key] = (held && down).then_some(now);
        held
    }
}

/// How often the window goes to the taskbar and back when Windows refuses it the front. For a moment it isn't on the screen then,
/// so this mustn't flicker while something else on its desktop keeps the front.
#[derive(Default)]
pub struct Front(Option<Instant>);

const FRONT_AGAIN: Duration = Duration::from_secs(1);

impl Front {
    /// Whether to do it now.
    pub fn may(&mut self, now: Instant) -> bool {
        let may = self.0.is_none_or(|t| now.duration_since(t) >= FRONT_AGAIN);
        if may {
            self.0 = Some(now);
        }
        may
    }
}

fn failure(why: Failure) -> &'static str {
    match why {
        Failure::WrongCode => "That wasn't the right code. Start again on the other computer.",
        Failure::NotTyped => "The other computer stopped asking, or it took too long. Start again there.",
        Failure::NotConfirmed => "The codes weren't confirmed on the other computer. Start again there. If they were different, don't go on: somebody may be between the two computers.",
        Failure::NotSaved => "This PC couldn't save it. The list may be full: take a computer off it in Glide's settings.",
    }
}

fn over(why: Over) -> &'static str {
    match why {
        Over::NoService => "Glide's service on this PC doesn't answer. Restart the PC and try again.",
        Over::Unsure => "Glide's service on this PC stopped answering. Restart the PC, and look in Glide's settings whether the other computer is allowed.",
        Over::Unwatched => "This PC was so busy for a moment that Glide couldn't watch the screen. A program may have imitated this window, so don't use a code that you saw there. Close other programs and try again.",
        Over::Closed(c) => match c {
            Closed::NotAtThePc => "This works only while you are signed in at the PC itself, and it isn't locked.",
            Closed::Policy => "Whoever manages this PC doesn't allow it.",
            Closed::Busy => "Another window for this is open already.",
            Closed::NoBroker => "Glide's service on this PC has stopped. Try again in a minute.",
            Closed::Version => "Glide was just updated. Restart the PC and try again.",
            Closed::TooManyFailures => "It failed three times, so it was stopped. If the codes were different, don't try again on this network.",
            Closed::Contested => "Two computers asked at the same time. One of them may only pretend to be yours. Make sure that only yours asks, and try again.",
            Closed::TimedOut => "No computer asked within ten minutes.",
            Closed::Covered => "Something else was on the screen in between. A program may have imitated this window, so don't use a code that you saw there. Close other programs and try again. Press Ctrl+Alt+Del only when this window asks for it.",
            Closed::NotConfirmed => "The codes weren't confirmed on the other computer. If they were different, don't try again on this network: somebody may be between the two computers.",
            Closed::NotSaved => "This PC couldn't save it. The list may be full: take a computer off it in Glide's settings.",
            // The window goes then, and shows nothing.
            Closed::Cancelled => "It was cancelled.",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::pipe_h::Text;
    use super::*;

    const NONE: Permissions = Permissions { prompts: false, lock: false };
    const LOCK_ONLY: Permissions = Permissions { prompts: false, lock: true };

    const ENDS: [Closed; 11] = [Closed::NotAtThePc, Closed::Policy, Closed::Busy, Closed::NoBroker, Closed::Version, Closed::TooManyFailures, Closed::Contested, Closed::TimedOut, Closed::Covered, Closed::NotConfirmed, Closed::NotSaved];

    fn asked(n: u32) -> ToWindow {
        ToWindow::Asks { n, name: Text::new("Studio Mac") }
    }

    fn open() -> Pages {
        let mut p = Pages::default();
        p.told(ToWindow::Ready { account: Text::new("PC\\Kim"), mine: 0, others: 0 }, |_| unreachable!());
        p
    }

    fn asks(p: &mut Pages, n: u32) {
        p.told(asked(n), |name| name.to_uppercase());
    }

    fn says(p: &Pages, part: Part) -> bool {
        p.page().text.contains(&part)
    }

    #[test]
    fn from_the_question_to_the_end() {
        let mut p = open();
        let (kim, mac) = (Part::Name("Account on this PC:", "PC\\Kim".into()), Part::Name("Computer:", "STUDIO MAC".into()));
        assert!(says(&p, kim.clone()));
        assert_eq!((p.page().go_on, p.page().code), (None, None));
        asks(&mut p, 4);
        assert!(says(&p, mac.clone()) && says(&p, kim), "the name as the line shows it later");
        assert!(p.page().choices.unwrap().iter().all(|c| !c.on), "both are off");
        assert_eq!((p.page().go_on, p.go_on()), (Some(false), None));
        p.type_code("123 456");
        assert_eq!(p.go_on(), None, "nothing chosen");
        p.tick(Tick::Prompts);
        assert_eq!(p.page().choices.unwrap().map(|c| c.on), [false, true]);
        p.tick(Tick::Prompts);
        p.tick(Tick::Lock);
        assert_eq!((p.page().choices.unwrap().map(|c| c.on), p.page().go_on), ([true, false], Some(true)));
        assert_eq!(p.go_on(), Some(FromWindow::Typed { n: 4, code: 123_456, may: LOCK_ONLY }));
        // Once, and what is ticked now doesn't change it any more.
        p.tick(Tick::Prompts);
        assert_eq!((p.go_on(), p.page().go_on, p.may), (None, Some(false), LOCK_ONLY));
        p.told(ToWindow::Compare { n: 4 }, |_| unreachable!());
        assert!(says(&p, mac.clone()) && !format!("{:?}", p.page()).contains("123"));
        assert_eq!(p.page().close, "Cancel");
        p.told(ToWindow::Done { n: 4 }, |_| unreachable!());
        assert!(p.allowed() && says(&p, mac) && says(&p, Part::Own("It can use the lock screen of this PC.".into())));
        // The service hangs up after that, which is no failure.
        p.stop(Over::NoService);
        assert!(p.over() && p.allowed() && p.page().close == "Close");
    }

    /// One name, and so many in all.
    fn with(mine: u32, others: u32) -> Pages {
        let mut p = Pages::default();
        p.told(ToWindow::Ready { account: Text::new("PC\\Kim"), mine, others }, |_| unreachable!());
        p.told(ToWindow::Has { name: Text::new("Old Mac") }, |name| name.to_uppercase());
        p
    }

    #[test]
    fn who_is_allowed_already_is_there_before_and_after() {
        let names = Part::Names("Already allowed for this account:", vec!["OLD MAC".into()]);
        let own = |p: &Pages, t: &str| says(p, Part::Own(t.into()));
        let mut p = with(3, 1);
        assert!(says(&p, names.clone()) && own(&p, "2 more.") && own(&p, "One computer is allowed for another account on this PC."));
        asks(&mut p, 1);
        p.tick(Tick::Lock);
        p.type_code("123456");
        p.go_on().unwrap();
        p.told(ToWindow::Compare { n: 1 }, |_| unreachable!());
        p.told(ToWindow::Done { n: 1 }, |_| unreachable!());
        assert!(p.allowed() && says(&p, names) && own(&p, "2 more."));
        // Nobody: nothing about it.
        assert!(open().before().is_empty());
        assert_eq!(with(1, 0).before().len(), 1);
    }

    /// However short it was, and also if the window was busy with something else.
    #[test]
    fn whatever_was_on_the_screen_is_told_or_ends_it() {
        let now = Instant::now();
        let screen = |mine| FromWindow::Screen { mine };
        let mut w = Watch::new(now);
        for mine in [true, false, false, true, true, false, true] {
            w.look(mine, now, now);
        }
        let mut p = open();
        assert_eq!(p.seen(w.take(), now), [screen(false), screen(true), screen(false), screen(true)]);
        assert!(!p.over(), "the service says what follows from that");
        // Once each.
        w.look(true, now, now);
        assert_eq!((p.seen(w.take(), now), w.take()), (vec![], Seen::default()));
        // The service hasn't answered yet: nobody could say what is there.
        let mut p = Pages::default();
        w.look(true, now, now);
        assert_eq!((p.seen(w.take(), now), p.over()), (vec![], false));
        w.look(false, now, now);
        w.look(true, now, now);
        assert_eq!((p.seen(w.take(), now), p.over(), p.covered()), (vec![], true, true));
        assert_eq!(p.page().text, [Part::Own(over(Over::Closed(Closed::Covered)).into())]);
    }

    /// Each look a little late, for as long as somebody wants: together that is as bad as one long time.
    #[test]
    fn many_looks_that_come_a_little_late_are_noticed() {
        let start = Instant::now();
        let missed = |gap: u64, between: u64, n: u64| {
            let (mut w, mut ms) = (Watch::new(start), 0);
            (1..=n).find(|_| {
                for step in std::iter::repeat_n(10, between as usize / 10).chain([gap]) {
                    ms += step;
                    let at = start + Duration::from_millis(ms);
                    w.look(true, at, at);
                }
                w.take().missed
            })
        };
        // How far apart they are doesn't matter within ten seconds.
        for between in [0, 10, 1000, 1900] {
            assert_eq!(missed(40, between, 100), Some(6), "{between}");
        }
        assert_eq!((missed(60, 500, 100), missed(36, 0, 100)), (Some(4), Some(6)));
        // Now and then is no reason to stop, nor is a PC that is a little slow all the time.
        assert_eq!((missed(40, 2500, 1000), missed(35, 0, 1000)), (None, None));
    }

    /// A program can keep the window waiting, and be on the screen just then.
    #[test]
    fn a_look_that_comes_late_is_noticed() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut w = Watch::new(start);
        // From just before one look to just after the next: also if it had to wait in the middle of one.
        for (before, after, missed) in [(10, 10, false), (70, 70, false), (90, 131, true), (100, 120, false), (130, 161, true), (150, 150, false)] {
            w.look(true, at(before), at(after));
            assert_eq!(w.take(), Seen { changes: vec![], missed }, "{before}");
        }
        let mut w = Watch::new(at(1000));
        // Until the window asks, it isn't forgotten. What is there is told all the same.
        for (ms, mine) in [(1100, false), (1110, true), (1120, true)] {
            w.look(mine, at(ms), at(ms));
        }
        let seen = w.take();
        assert_eq!(seen, Seen { changes: vec![false, true], missed: true });
        assert_eq!(open().seen(seen, start), [FromWindow::Screen { mine: false }, FromWindow::Screen { mine: true }, FromWindow::Cancel]);
    }

    #[test]
    fn nobody_types_a_code_after_a_time_without_a_look() {
        let (now, no_name) = (Instant::now(), |_: &str| unreachable!());
        let busy = |p: &Pages| p.over() && p.covered() && !p.allowed() && format!("{:?}", p.page()).contains("so busy");
        // The service isn't there yet: at once.
        let mut p = Pages::default();
        assert_eq!((p.unwatched(false, now), p.over(), p.unwatched(true, now)), (None, false, None));
        assert!(busy(&p));
        // Nobody asks yet, or the code is typed just now.
        for asked in [false, true] {
            let mut p = open();
            if asked {
                asks(&mut p, 1);
                p.tick(Tick::Lock);
                p.type_code("123456");
            }
            assert_eq!((p.unwatched(false, now), p.unwatched(true, now), p.go_on()), (None, Some(FromWindow::Cancel), None));
            p.told(ToWindow::Closed(Closed::Cancelled), no_name);
            assert!(busy(&p));
        }
        // It was typed before: that attempt can still succeed, but no other one may follow.
        for mut p in [sent(), compares()] {
            assert_eq!((p.unwatched(true, now), p.unwatched(false, now)), (None, None));
            p.told(ToWindow::Done { n: 1 }, no_name);
            assert_eq!((p.unwatched(false, now), p.allowed()), (None, true));
        }
        for mut p in [sent(), compares()] {
            p.unwatched(true, now);
            p.told(ToWindow::Failed { n: 1, why: Failure::NotConfirmed }, no_name);
            // Also if the next computer is already there.
            asks(&mut p, 2);
            assert_eq!(p.unwatched(false, now), Some(FromWindow::Cancel));
            p.told(ToWindow::Closed(Closed::Cancelled), no_name);
            assert!(busy(&p));
        }
    }

    fn sent() -> Pages {
        let mut p = open();
        asks(&mut p, 1);
        p.tick(Tick::Lock);
        p.type_code("123456");
        p.go_on().unwrap();
        p
    }

    fn compares() -> Pages {
        let mut p = sent();
        p.told(ToWindow::Compare { n: 1 }, |_| unreachable!());
        p
    }

    /// The service can have allowed the computer just before *Cancel*, or before something else came to the screen.
    #[test]
    fn the_last_word_is_the_services() {
        let covered = Leave::Because(Over::Closed(Closed::Covered));
        let title = |p: &Pages| p.page().title;
        let (now, no_name) = (Instant::now(), |_: &str| unreachable!());
        for why in [Leave::Person, covered] {
            // It was allowed first.
            let mut p = compares();
            assert_eq!((p.leave(why, now), p.leave(why, now)), (Some(FromWindow::Cancel), None), "once");
            assert!(!p.over() && !p.gone(), "nothing is said before that");
            p.told(ToWindow::Done { n: 1 }, no_name);
            assert!(p.allowed() && !p.gone() && says(&p, Part::Name("Computer:", "STUDIO MAC".into())));
            // The service hangs up after its last word.
            p.stop(Over::NoService);
            assert!(p.allowed());
            // The window ended it first.
            let mut p = compares();
            p.leave(why, now);
            p.told(ToWindow::Closed(Closed::Cancelled), no_name);
            assert_eq!((p.gone(), p.over(), p.allowed()), (why == Leave::Person, why == covered, false));
            // No last word: it hangs, or has gone. Nobody knows.
            for silent in [(|p, now| p.waits(now + LAST_WORD + Duration::from_millis(1))) as fn(&mut Pages, Instant), |p, _| p.stop(Over::NoService)] {
                let mut p = compares();
                p.leave(why, now);
                p.waits(now + LAST_WORD);
                assert!(!p.over() && !p.gone());
                silent(&mut p, now);
                assert_eq!((title(&p), p.gone()), ("Set-up was interrupted", false));
                // The code was sent, but the window has read no answer: the same.
                let mut p = sent();
                p.leave(why, now);
                silent(&mut p, now);
                assert_eq!((title(&p), p.gone()), ("Set-up was interrupted", false));
                // Before a code was sent, nobody can have been allowed.
                let mut p = open();
                asks(&mut p, 1);
                p.leave(why, now);
                silent(&mut p, now);
                assert_eq!((p.gone(), p.covered()), (why == Leave::Person, why == covered));
            }
            // The service isn't there yet: at once.
            let mut p = Pages::default();
            assert_eq!((p.leave(why, now), p.gone(), p.covered()), (None, why == Leave::Person, why == covered));
        }
        // It ended for a reason of its own at the same moment: that is the better one.
        let mut p = compares();
        p.leave(covered, now);
        p.told(ToWindow::Closed(Closed::NotAtThePc), no_name);
        assert!(p.over() && !p.covered());
    }

    #[test]
    fn nothing_can_be_chosen_while_it_ends() {
        let mut p = open();
        asks(&mut p, 1);
        p.tick(Tick::Lock);
        p.type_code("123456");
        p.leave(Leave::Person, Instant::now());
        p.tick(Tick::Prompts);
        p.type_code("999999");
        assert_eq!((p.go_on(), p.may, p.code.as_str()), (None, LOCK_ONLY, "123456"));
        asks(&mut p, 2);
        assert_eq!(p.n, 1);
    }

    #[test]
    fn only_six_digits_are_a_code() {
        let mut p = open();
        asks(&mut p, 1);
        p.tick(Tick::Lock);
        for (text, code) in [("", None), ("12345", None), ("1234567", None), ("+12345", None), ("12a456", None), ("\u{0661}23456", None), ("000 007", Some(7)), (" 999999 ", Some(999_999))] {
            p.type_code(text);
            assert_eq!(p.whole_code(), code, "{text:?}");
        }
    }

    /// Another computer can ask right after the first one has gone.
    #[test]
    fn nothing_chosen_or_typed_counts_for_the_next_one() {
        let mut p = open();
        asks(&mut p, 1);
        p.tick(Tick::Lock);
        p.tick(Tick::Prompts);
        p.type_code("123456");
        p.told(ToWindow::Failed { n: 1, why: Failure::NotTyped }, |_| unreachable!());
        assert!(p.page().notice.is_some());
        // Nobody asks: there is nothing to choose for.
        p.tick(Tick::Lock);
        p.type_code("123456");
        assert_eq!(p.go_on(), None);
        asks(&mut p, 2);
        assert_eq!((p.go_on(), p.page().notice, p.may, p.code), (None, None, NONE, String::new()));
    }

    /// Everything that it says itself is there in Glide's own letters.
    #[test]
    fn our_letters_are_enough() {
        use super::super::letters::{REGULAR, STRONG};
        use skrifa::{FontRef, MetadataProvider};
        let mut all = String::new();
        let mut add = |p: &Pages| {
            let page = p.page();
            for t in &page.text {
                all += match t {
                    Part::Own(t) => t,
                    Part::Name(label, _) | Part::Names(label, _) => label,
                };
            }
            page.choices.iter().flatten().for_each(|c| all += &format!("{}{}", c.label, c.means));
            all += &format!("{}{}{}{}", page.title, page.close, page.notice.unwrap_or_default(), page.code.unwrap_or_default());
        };
        let mut p = Pages::default();
        add(&p);
        for (mine, others) in [(2, 1), (9, 7)] {
            add(&with(mine, others));
        }
        p = open();
        for why in [Failure::WrongCode, Failure::NotTyped, Failure::NotConfirmed, Failure::NotSaved] {
            asks(&mut p, 1);
            add(&p);
            p.told(ToWindow::Failed { n: 1, why }, |_| unreachable!());
            add(&p);
        }
        for m in [ToWindow::Compare { n: 1 }, ToWindow::Done { n: 1 }] {
            p.told(m, |_| unreachable!());
            add(&p);
        }
        ENDS.map(Over::Closed).into_iter().chain([Over::NoService, Over::Unsure]).for_each(|why| {
            let mut p = open();
            p.stop(why);
            add(&p);
        });
        for font in [REGULAR, STRONG] {
            let map = FontRef::new(font).unwrap().charmap();
            assert_eq!(all.chars().filter(|c| map.map(*c).is_none()).collect::<String>(), "");
        }
    }

    #[test]
    fn after_the_end_nothing_changes() {
        for why in ENDS {
            let mut p = open();
            asks(&mut p, 1);
            p.told(ToWindow::Closed(why), |_| unreachable!());
            let page = p.page();
            assert!(p.over() && page.go_on.is_none() && page.code.is_none() && page.close == "Close", "{why:?}");
            asks(&mut p, 2);
            p.stop(Over::NoService);
            assert_eq!(p.page(), page, "{why:?}");
        }
    }

    #[test]
    fn a_key_that_was_held_does_nothing() {
        let (start, ms) = (Instant::now(), Duration::from_millis);
        let mut held = Held::new(start);
        // Windows repeats it: first after a second, then faster. The other key is none of that.
        for t in [1000, 1500, 1530, 2700] {
            assert!(held.ignores(0, true, start + ms(t), REPEATS), "{t}");
        }
        assert!(!held.ignores(1, true, start + ms(2700), REPEATS));
        // Let go: that doesn't count either, but the next one does.
        assert!(held.ignores(0, false, start + ms(2710), REPEATS));
        for down in [true, false] {
            assert!(!held.ignores(0, down, start + ms(2720), REPEATS));
        }
        // Nobody held one.
        held.away(start + ms(5000));
        assert!(!held.ignores(0, true, start + ms(6201), REPEATS));
        // Away again while it is held.
        held.away(start + ms(7000));
        held.away(start + ms(8000));
        assert!(held.ignores(1, true, start + ms(9100), REPEATS));
        // Windows filters keys, and repeats them after two seconds.
        assert_eq!((repeats(None), repeats(Some([0, 300, 300, 0]))), (REPEATS, REPEATS));
        let slow = repeats(Some([1000, 2000, 500, 0]));
        held.away(start + ms(20_000));
        assert!(held.ignores(0, true, start + ms(23_000), slow));
        assert!(!held.ignores(0, true, start + ms(26_201), slow));
    }

    #[test]
    fn the_window_doesnt_flicker_for_the_front() {
        let (start, ms) = (Instant::now(), Duration::from_millis);
        let mut front = Front::default();
        // The timer comes every 100 ms.
        let done: Vec<u64> = (0..=25).map(|n| n * 100).filter(|t| front.may(start + ms(*t))).collect();
        assert_eq!(done, [0, 1000, 2000]);
    }

    /// Windows doesn't say who the last input came from. So what the window made would look like somebody at the PC, to the helper
    /// (`hands::AtThePc`) and to the ordinary Glide (`host::fit::keeper::used_here`), which can't know of it: it is another process.
    #[test]
    fn the_window_makes_no_input() {
        let code = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/secure/win/window.rs")).unwrap();
        assert!(code.contains("fn keep_keys"), "it has moved");
        for call in ["SendInput", "mouse_event", "keybd_event", "SetCursorPos"] {
            assert!(!code.contains(call), "{call}");
        }
    }
}

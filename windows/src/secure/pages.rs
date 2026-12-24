//! What the set-up window shows (docs/design/SECURE_DESKTOP.md, "Consent"), and what a click there sends to the service.
//! Without Windows calls: `win::window` draws it.

use super::broker::Permissions;
use super::pipe_c::{Closed, Failure, FromWindow, ToWindow};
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
}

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
const LOCK_MEANS: &str = "It sees the lock screen and can type there. The password or PIN is still needed. When it disconnects, this PC locks again.";
const PROMPTS: &str = "Answer administrator prompts";
const PROMPTS_MEANS: &str = "Whoever uses that computer can then install software and change anything on this PC. That makes them an administrator of this PC.";

impl Default for Pages {
    fn default() -> Pages {
        let none = Permissions::default();
        Pages { step: Step::Opening, account: String::new(), already: vec![], mine: 0, others: 0, may: none, given: none, code: String::new(), n: 0 }
    }
}

impl Pages {
    /// `shown`: how a name looks later, on the line at the top of the secure screen.
    pub fn told(&mut self, m: ToWindow, shown: impl Fn(&str) -> String) {
        if self.over() {
            return;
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

    /// The window has to stop, for a reason that the service didn't give.
    pub fn stop(&mut self, why: Over) {
        if !self.over() {
            self.step = Step::Over(why);
        }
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

    pub fn covered(&self) -> bool {
        self.step == Step::Over(Over::Closed(Closed::Covered))
    }

    /// The person ticks a box, or takes the tick away.
    pub fn tick(&mut self, what: Tick) {
        if matches!(self.step, Step::Asks { .. }) {
            let box_ = match what {
                Tick::Lock => &mut self.may.lock,
                Tick::Prompts => &mut self.may.prompts,
            };
            *box_ = !*box_;
        }
    }

    pub fn type_code(&mut self, text: &str) {
        if matches!(self.step, Step::Asks { .. }) {
            self.code = text.into();
        }
    }

    /// The person clicks *Continue*. That counts once for each attempt.
    pub fn go_on(&mut self) -> Option<FromWindow> {
        let (Step::Asks { n, name }, Some(code)) = (&self.step, self.whole_code()) else { return None };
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
            Step::Over(why) => page(if *why == Over::Closed(Closed::Policy) { "Turned off on this PC" } else { "Nothing was allowed" }, vec![own(over(*why))]),
        }
    }
}

/// What the window finds out about the screen, and what the service knows of it. An administrator's program can't tell Windows'
/// own desktop from one that a program closed to administrators. Only the service can, through its helper.
#[derive(Default)]
pub struct Watch {
    /// The service has heard that something else is there.
    told: bool,
    away: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Nothing,
    Tell(FromWindow),
    /// Set-up has to end.
    Covered,
}

/// So long something else may be there while the service can't look. A program could show its own false set-up meanwhile.
const UNKNOWN: Duration = Duration::from_secs(1);

impl Watch {
    /// `mine`: the window's own desktop is on the screen. `ready`: the service hears what the window says.
    pub fn look(&mut self, mine: bool, ready: bool, now: Instant) -> Look {
        self.away = if mine { None } else { self.away.or(Some(now)) };
        if !ready {
            return if self.away.is_some_and(|t| now.duration_since(t) > UNKNOWN) { Look::Covered } else { Look::Nothing };
        }
        if self.told != mine {
            return Look::Nothing;
        }
        self.told = !mine;
        Look::Tell(FromWindow::Screen { mine })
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
        Over::Closed(c) => match c {
            Closed::NotAtThePc => "This works only while you are signed in at the PC itself, and it isn't locked.",
            Closed::Policy => "Whoever manages this PC doesn't allow it.",
            Closed::Busy => "Another window for this is open already.",
            Closed::NoBroker => "Glide's service on this PC has stopped. Try again in a minute.",
            Closed::Version => "Glide was just updated. Restart the PC and try again.",
            Closed::TooManyFailures => "It failed three times, so it was stopped. If the codes were different, don't try again on this network.",
            Closed::Contested => "Two computers asked at the same time. One of them may only pretend to be yours. Make sure that only yours asks, and try again.",
            Closed::TimedOut => "No computer asked within ten minutes.",
            Closed::Covered => "Another program put something else on the screen. Close other programs and try again.",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::pipe_h::Text;
    use super::*;

    const NONE: Permissions = Permissions { prompts: false, lock: false };
    const LOCK_ONLY: Permissions = Permissions { prompts: false, lock: true };

    const ENDS: [Closed; 9] = [Closed::NotAtThePc, Closed::Policy, Closed::Busy, Closed::NoBroker, Closed::Version, Closed::TooManyFailures, Closed::Contested, Closed::TimedOut, Closed::Covered];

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

    /// Whatever is on the screen before the service answers must not be forgotten.
    #[test]
    fn something_else_on_the_screen_is_told_or_ends_it() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let (gone, back) = (Look::Tell(FromWindow::Screen { mine: false }), Look::Tell(FromWindow::Screen { mine: true }));
        // The service is there: at once, and once.
        let mut w = Watch::default();
        assert_eq!([w.look(true, true, at(0)), w.look(false, true, at(100)), w.look(false, true, at(5000)), w.look(true, true, at(5100)), w.look(true, true, at(5200))], [Look::Nothing, gone, Look::Nothing, back, Look::Nothing]);
        // It answers while something else is there: then it hears that.
        let mut w = Watch::default();
        assert_eq!([w.look(false, false, at(0)), w.look(false, false, at(900)), w.look(false, true, at(950)), w.look(false, true, at(1100))], [Look::Nothing, Look::Nothing, gone, Look::Nothing]);
        // It doesn't answer for so long: nobody could say what is there.
        let mut w = Watch::default();
        assert_eq!([w.look(false, false, at(0)), w.look(false, false, at(1000)), w.look(false, false, at(1001))], [Look::Nothing, Look::Nothing, Look::Covered]);
        // Back in time.
        let mut w = Watch::default();
        assert_eq!([w.look(false, false, at(0)), w.look(true, false, at(900)), w.look(false, false, at(1000)), w.look(false, false, at(2000)), w.look(true, true, at(2050))], [Look::Nothing; 5]);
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
        ENDS.map(Over::Closed).into_iter().chain([Over::NoService]).for_each(|why| {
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
}

//! Types text from the viewer (PROTOCOL.md §3.6) one character at a time, on a thread of its own: nothing that
//! applies input may wait.
//!
//! For Windows, where a character can go two ways:
//!
//! - **As a key.** Every program takes it, but only as a key message that says "a character"; the character itself comes
//!   with `TranslateMessage`. Programs that first take several messages and translate them later, as Windows 11's
//!   Notepad does, then get the last character again and again. And while Notepad corrects the word before, it throws
//!   key messages away, or gets to them seconds later. So the next one comes only when the last one is there.
//! - **Straight to the text field** (`Keys::hand`), which answers when it has dealt with it. Nothing gets lost or late
//!   on the way. Only Windows' own fields take it, and it overtakes the keys and clicks that wait for the program: so
//!   only where none can be left. Passwords go as keys, as well as what Windows keeps from a program with more rights.
//!
//! No character is typed again: one that seems lost can still come. If one wasn't seen, the viewer is told
//! (`Typist::missing`).

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{sleep, spawn, JoinHandle};
use std::time::{Duration, Instant};

/// From one UTF-16 unit to the next, and to whatever comes after the text: 50 a second at most.
pub const GAP: Duration = Duration::from_millis(20);
/// More than this isn't kept, about five minutes' worth.
const MOST: usize = 16_000;
/// A program that hangs for so long gets no more of the text: it would be wrong, and other input waits for it.
const PATIENCE: Duration = Duration::from_secs(4);
/// A field that shows nothing of a character for so long doesn't take it, or has lost it.
const NOT_TAKEN: Duration = Duration::from_secs(2);
/// After a key or a click, characters go the same way as it did for so long: a busy program may still have to get to it.
const BEHIND: Duration = Duration::from_secs(3);
/// After so long without a character it is another text.
const PAUSE: Duration = Duration::from_secs(5);

/// A text field of Windows' own and where its caret is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub id: isize,
    pub caret: isize,
    /// How much text there is.
    pub len: isize,
    /// How many lines. (Notepad's says which one the caret is in only when something is in it.)
    pub count: isize,
    /// Return makes a new line.
    pub lines: bool,
    /// Whatever is typed goes there as keys.
    pub keys: bool,
}

/// What a field said to a character that was handed to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handed {
    Taken,
    /// Nothing so far. It may still take it.
    Waits,
    /// Windows didn't let it through: it never gets there.
    Refused,
}

impl Field {
    /// Something of what was typed since `before` is there.
    fn differs(&self, before: &Field) -> bool {
        self.id == before.id && (self.caret, self.len) != (before.caret, before.len)
    }
}

/// What types.
pub trait Keys: Send + 'static {
    /// The one with the keyboard. None: it isn't a field of Windows' own, or doesn't answer.
    fn field(&mut self) -> Option<Field>;
    /// Gives it one unit and waits until it has dealt with it.
    fn hand(&mut self, field: &Field, unit: u16) -> Handed;
    /// One unit as a key, down and up at once. False: it didn't get there, and the rest isn't typed.
    fn press(&mut self, unit: u16) -> bool;
    /// Text would be a shortcut now.
    fn shortcut(&mut self) -> bool;
    /// Whether the program with the keyboard looks for messages at all. That it has read them doesn't follow from it.
    /// May take a moment.
    fn answers(&mut self) -> bool;
}

/// Presses of Return and Tab, which belong to a text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Breaks {
    returns: isize,
    tabs: isize,
}

#[derive(Default)]
struct State {
    text: VecDeque<char>,
    /// The program may still be at the last character.
    typing: bool,
    /// Since then.
    breaks: Breaks,
    /// Another key or a click since then, and when there last was one.
    other: bool,
    other_at: Option<Instant>,
    /// Counts the stops.
    stops: u32,
    over: bool,
    /// A character wasn't seen: to be said, and said already for this text.
    missing: bool,
    said: bool,
    last: Option<Instant>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    more: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl State {
    fn stop(&mut self) {
        self.text.clear();
        self.stops = self.stops.wrapping_add(1);
    }

    fn miss(&mut self) {
        self.missing |= !self.said;
        self.said = true;
    }
}

pub struct Typist<K> {
    shared: Arc<Shared>,
    /// Not started yet: with the first text.
    keys: Option<K>,
    thread: Option<JoinHandle<()>>,
}

/// What became of a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Typed {
    /// It is there, or nobody can tell.
    Fine,
    Unseen,
    /// The program hangs or takes no input: no more of the text.
    Over,
}

struct Hand<'a, K> {
    shared: &'a Shared,
    keys: K,
    /// The field when the last character was there.
    last: Option<Field>,
    /// It didn't show the last character: the next one isn't waited for.
    still: bool,
    /// When a character went as a key and wasn't seen.
    lost: Option<Instant>,
}

impl<K: Keys> Hand<'_, K> {
    fn stopped(&self, stops: u32) -> bool {
        self.shared.state().stops != stops
    }

    /// The keys before the text get their time. False: the program hangs.
    fn settle(&mut self, stops: u32) -> bool {
        let from = Instant::now();
        loop {
            // Not a condition variable's timeout, which Windows rounds up to 16 ms steps.
            sleep(GAP / 2);
            if self.keys.answers() || self.stopped(stops) {
                sleep(GAP / 2);
                return true;
            }
            if from.elapsed() >= PATIENCE {
                return false;
            }
        }
    }

    /// Whether the field has got to all of the Returns and Tabs that were pressed after the last character. None: nobody
    /// can tell, or it isn't a field that takes them as text.
    fn has_breaks(&mut self, b: Breaks, stops: u32) -> Option<bool> {
        let last = self.last.filter(|l| l.caret >= 0)?;
        let from = Instant::now();
        loop {
            sleep(GAP / 2);
            let now = self.keys.field();
            if let Some(f) = now {
                // Another field, or it did something else, such as sending a message.
                if f.id != last.id || !f.lines || f.caret < 0 || f.len < last.len {
                    return None;
                }
                if f.count >= last.count + b.returns && f.caret >= last.caret + b.returns + b.tabs {
                    sleep(GAP / 2);
                    return Some(true);
                }
            }
            if from.elapsed() >= NOT_TAKEN || self.stopped(stops) {
                // The word before may have become shorter: then all of them may be there.
                return now.is_none_or(|f| f.count < last.count + b.returns || f.caret <= last.caret).then_some(false);
            }
        }
    }

    fn straight(&mut self, before: Field, units: &[u16], stops: u32) -> Typed {
        let from = Instant::now();
        let mut answered = true;
        for (i, u) in units.iter().enumerate() {
            // The other half of an emoji comes when the first is dealt with: once it answers a question that came after it.
            while !answered && self.keys.field().is_none() {
                if self.stopped(stops) {
                    return Typed::Fine;
                }
                if from.elapsed() >= PATIENCE {
                    return Typed::Over;
                }
                sleep(GAP / 2);
            }
            answered = match self.keys.hand(&before, *u) {
                Handed::Refused if i == 0 => return self.as_key(units, stops),
                Handed::Refused => return Typed::Over,
                h => h == Handed::Taken,
            };
        }
        loop {
            match self.keys.field() {
                Some(f) if f.id != before.id => {
                    self.last = None;
                    break;
                }
                Some(f) if f.differs(&before) => {
                    (self.last, self.still) = (Some(f), false);
                    break;
                }
                // It shows nothing: only digits, or full. Notepad's needs a second to show its first emoji.
                Some(_) if self.still || from.elapsed() >= NOT_TAKEN => {
                    self.still = true;
                    sleep(GAP);
                    return Typed::Unseen;
                }
                // It is gone with this character, or can't say.
                None if answered => {
                    self.last = None;
                    break;
                }
                _ if self.stopped(stops) => return Typed::Fine,
                None if from.elapsed() >= PATIENCE => return Typed::Over,
                _ => sleep(GAP / 2),
            }
        }
        // Only what is left of it: a viewer reckons with this pace.
        sleep((from + GAP * units.len() as u32).saturating_duration_since(Instant::now()));
        Typed::Fine
    }

    fn as_key(&mut self, units: &[u16], stops: u32) -> Typed {
        let before = self.keys.field();
        for (i, u) in units.iter().enumerate() {
            if i > 0 {
                sleep(GAP);
            }
            if !self.keys.press(*u) {
                return Typed::Over;
            }
        }
        let from = Instant::now();
        let mut seen = Typed::Fine;
        loop {
            sleep(GAP / 2);
            let now = self.keys.field();
            let same_place = before.filter(|b| !self.still && now.is_none_or(|n| n.id == b.id));
            let there = match (same_place, now) {
                (Some(b), Some(n)) if n.differs(&b) => {
                    self.last = Some(n);
                    true
                }
                (Some(_), _) if from.elapsed() < NOT_TAKEN => false,
                (Some(_), Some(_)) => {
                    (self.still, self.lost, seen) = (true, Some(Instant::now()), Typed::Unseen);
                    self.keys.answers()
                }
                _ => {
                    self.last = None;
                    self.keys.answers()
                }
            };
            if there || self.stopped(stops) {
                sleep(GAP / 2);
                return seen;
            }
            if from.elapsed() >= PATIENCE {
                return Typed::Over;
            }
        }
    }

    /// `breaks`, `other`: what was pressed since the last character.
    fn character(&mut self, c: char, breaks: Breaks, other: bool, other_at: Option<Instant>, stops: u32) -> Typed {
        if self.keys.shortcut() {
            return Typed::Over;
        }
        let recent = |t: Option<Instant>| t.is_some_and(|t| t.elapsed() < BEHIND);
        let (mut behind, mut unseen) = (recent(other_at), false);
        let breaks = Some(breaks).filter(|b| *b != Breaks::default());
        if let Some(b) = breaks.filter(|_| !behind) {
            match self.has_breaks(b, stops) {
                Some(true) => {}
                Some(false) => {
                    self.lost = Some(Instant::now());
                    unseen = !self.stopped(stops);
                }
                None => {
                    self.lost = Some(Instant::now());
                }
            }
        }
        behind |= recent(self.lost);
        if (other || breaks.is_some() && behind) && !self.settle(stops) {
            return Typed::Over;
        }
        if self.stopped(stops) {
            return Typed::Fine;
        }
        let mut units = [0; 2];
        let units = c.encode_utf16(&mut units);
        // Asked for each character: it goes to what has the keyboard now.
        let typed = match self.keys.field().filter(|f| !f.keys && !behind) {
            Some(f) => self.straight(f, units, stops),
            None => self.as_key(units, stops),
        };
        if unseen && typed == Typed::Fine { Typed::Unseen } else { typed }
    }
}

fn run(shared: &Shared, keys: impl Keys) {
    let mut hand = Hand { shared, keys, last: None, still: false, lost: None };
    let mut s = shared.state();
    while !s.over || !s.text.is_empty() {
        let Some(c) = s.text.pop_front() else {
            s = shared.more.wait(s).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        if s.last.is_none_or(|t| t.elapsed() > PAUSE) {
            (s.said, hand.still) = (false, false);
        }
        s.typing = true;
        let (breaks, other, stops) = (std::mem::take(&mut s.breaks), std::mem::take(&mut s.other), s.stops);
        let other_at = s.other_at;
        // Not locked meanwhile: nobody who has text or stops it waits for a program.
        drop(s);
        let typed = hand.character(c, breaks, other, other_at, stops);
        s = shared.state();
        (s.typing, s.last) = (false, Some(Instant::now()));
        if typed != Typed::Fine {
            s.miss();
        }
        if typed == Typed::Over {
            s.text.clear();
        }
    }
}

impl<K: Keys> Typist<K> {
    pub fn new(keys: K) -> Typist<K> {
        Typist { shared: Default::default(), keys: Some(keys), thread: None }
    }

    /// After what it has already. All of it or, where that is too much, nothing.
    pub fn add(&mut self, text: &str) {
        let mut s = self.shared.state();
        if s.text.len() + text.len() > MOST {
            s.miss();
            return;
        }
        s.text.extend(text.chars());
        drop(s);
        self.shared.more.notify_all();
        if let Some(keys) = self.keys.take() {
            let shared = self.shared.clone();
            self.thread = Some(spawn(move || run(&shared, keys)));
        }
    }

    /// Whether other input has to wait: there is more to type, or the program still has to do with the last character.
    pub fn is_busy(&self) -> bool {
        let s = self.shared.state();
        s.typing || !s.text.is_empty()
    }

    /// Nothing more is typed, except the character it is at.
    pub fn stop(&self) {
        self.shared.state().stop();
    }

    /// The same, though nobody asked for it.
    pub fn give_up(&self) {
        let mut s = self.shared.state();
        if !s.text.is_empty() {
            s.miss();
        }
        s.stop();
    }

    /// Return or Tab was pressed, without another key: the text has to come after it.
    pub fn follows_break(&self, tab: bool) {
        let b = &mut self.shared.state().breaks;
        *if tab { &mut b.tabs } else { &mut b.returns } += 1;
    }

    /// Another key or a button was pressed or let go of, or the screen touched. The same, though another key doesn't have
    /// to wait.
    pub fn follows(&self) {
        let mut s = self.shared.state();
        (s.other, s.other_at) = (true, Some(Instant::now()));
    }

    /// Whether a character of the text wasn't seen where it was typed, or the rest wasn't typed though nobody stopped it.
    /// True once for each text.
    pub fn missing(&self) -> bool {
        std::mem::take(&mut self.shared.state().missing)
    }
}

impl<K> Drop for Typist<K> {
    fn drop(&mut self) {
        {
            let mut s = self.shared.state();
            s.stop();
            s.over = true;
        }
        self.shared.more.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[derive(Default)]
    struct Program {
        text: String,
        /// Each unit, whether as a key, and when it was given.
        given: Vec<(u16, bool, Instant)>,
        /// Keys it has to get to: what each types.
        queue: VecDeque<(Instant, String)>,
        shows: VecDeque<(Instant, String)>,
        half: Option<u16>,
    }

    /// What a program does with the text.
    #[derive(Clone, Default)]
    struct Ways {
        /// None of Windows' own fields.
        foreign: bool,
        password: bool,
        /// Windows lets nothing through to it but keys.
        refuses: bool,
        one_line: bool,
        /// Refused, as a key.
        no: Option<char>,
        /// Dealt with, and nothing shows.
        ignores: Option<char>,
        /// Dealt with, and shows so late.
        shows: Option<(char, Duration)>,
        /// Thrown away, as a key.
        loses: Option<char>,
        /// Gets to a key so late.
        late: Option<(char, Duration)>,
        /// Doesn't answer for so long after it, or after the first half of it.
        hangs: Option<(char, Duration)>,
        /// Return does something else there and empties the field.
        sends: bool,
    }

    struct Fake {
        p: Arc<Mutex<Program>>,
        ways: Ways,
        until: Option<Instant>,
    }

    impl Fake {
        fn hangs(&self) -> bool {
            self.until.is_some_and(|t| Instant::now() < t)
        }
    }

    impl Program {
        /// It gets to what is due.
        fn go_on(&mut self) {
            while self.queue.front().is_some_and(|(t, _)| *t <= Instant::now()) {
                let (_, s) = self.queue.pop_front().unwrap();
                self.text += &s;
            }
            while self.shows.front().is_some_and(|(t, _)| *t <= Instant::now()) {
                let (_, s) = self.shows.pop_front().unwrap();
                self.text += &s;
            }
        }

        fn unit(&mut self, unit: u16) -> Option<char> {
            let half = self.half.take();
            match char::decode_utf16(half.into_iter().chain([unit])).next().unwrap() {
                Ok(c) => Some(c),
                Err(_) => {
                    self.half = Some(unit);
                    None
                }
            }
        }
    }

    fn is(a: Option<char>, c: char) -> bool {
        a == Some(c)
    }

    impl Keys for Fake {
        fn field(&mut self) -> Option<Field> {
            let mut p = self.p.lock().unwrap();
            p.go_on();
            if self.ways.foreign || self.hangs() {
                return None;
            }
            let len = p.text.encode_utf16().count() as isize;
            let count = p.text.matches('\n').count() as isize + 1;
            Some(Field { id: 7, caret: len, len, count, lines: !self.ways.one_line, keys: self.ways.password })
        }
        fn hand(&mut self, field: &Field, unit: u16) -> Handed {
            assert!(field.id == 7 && !field.keys);
            if self.ways.refuses {
                return Handed::Refused;
            }
            let mut p = self.p.lock().unwrap();
            assert!(p.queue.is_empty(), "it would come before what was pressed first");
            p.given.push((unit, false, Instant::now()));
            let hangs = self.ways.hangs.filter(|h| h.0.encode_utf16(&mut [0; 2])[0] == unit);
            if let Some((_, d)) = hangs {
                self.until = Some(Instant::now() + d);
            }
            let said = if hangs.is_some() { Handed::Waits } else { Handed::Taken };
            let Some(c) = p.unit(unit) else { return said };
            if let Some((_, d)) = self.ways.shows.filter(|s| s.0 == c) {
                p.shows.push_back((Instant::now() + d, c.to_string()));
            } else if !is(self.ways.ignores, c) {
                p.text.push(c);
            }
            said
        }
        fn press(&mut self, unit: u16) -> bool {
            let mut p = self.p.lock().unwrap();
            let Some(c) = p.unit(unit) else {
                p.given.push((unit, true, Instant::now()));
                return true;
            };
            if is(self.ways.no, c) {
                return false;
            }
            p.given.push((unit, true, Instant::now()));
            if let Some((_, d)) = self.ways.hangs.filter(|h| h.0 == c) {
                self.until = Some(Instant::now() + d);
            }
            if !is(self.ways.loses, c) && !is(self.ways.ignores, c) {
                let late = self.ways.late.filter(|l| l.0 == c).map_or(Duration::ZERO, |l| l.1);
                p.queue.push_back((Instant::now() + late, c.to_string()));
            }
            true
        }
        fn shortcut(&mut self) -> bool {
            false
        }
        fn answers(&mut self) -> bool {
            self.p.lock().unwrap().go_on();
            !self.hangs()
        }
    }

    struct Rig {
        t: Typist<Fake>,
        p: Arc<Mutex<Program>>,
        sends: bool,
    }

    impl Rig {
        fn new(ways: Ways) -> Rig {
            let p = Arc::<Mutex<Program>>::default();
            Rig { sends: ways.sends, t: Typist::new(Fake { p: p.clone(), ways, until: None }), p }
        }
        /// Return as a session presses it, which the program gets to after `late`. None: it loses it.
        fn enter(&self, late: Option<Duration>) {
            self.breaks("\n", late);
        }
        fn breaks(&self, what: &str, late: Option<Duration>) {
            self.t.follows_break(what == "\t");
            let mut p = self.p.lock().unwrap();
            if self.sends {
                p.text.clear();
            } else if let Some(d) = late {
                p.queue.push_back((Instant::now() + d, what.into()));
            }
        }
        fn done(&self) {
            let end = Instant::now() + Duration::from_secs(20);
            while self.t.is_busy() {
                assert!(Instant::now() < end);
                sleep(MS);
            }
        }
        fn types(&mut self, text: &str) {
            self.t.add(text);
            self.done();
        }
        fn text(&self) -> String {
            let mut p = self.p.lock().unwrap();
            p.go_on();
            p.text.clone()
        }
        fn given(&self) -> Vec<(u16, bool, Instant)> {
            self.p.lock().unwrap().given.clone()
        }
        fn as_keys(&self) -> usize {
            self.given().iter().filter(|g| g.1).count()
        }
    }

    fn foreign() -> Ways {
        Ways { foreign: true, ..Default::default() }
    }

    #[test]
    fn one_after_another_with_time_between_them() {
        for ways in [Ways::default(), foreign()] {
            let keys = ways.foreign;
            let mut r = Rig::new(ways);
            assert!(!r.t.is_busy());
            let from = Instant::now();
            r.t.add("aß👋");
            r.t.add(" x");
            assert!(r.t.is_busy() && from.elapsed() < Duration::from_secs(1), "nobody waits for it");
            r.done();
            assert!(r.given().last().unwrap().2.elapsed() >= GAP, "what comes next has to wait as well");
            r.types("z");
            assert_eq!(r.text(), "aß👋 xz");
            assert!(r.given().iter().all(|g| g.1 == keys), "straight to a field of Windows' own");
            let from = r.given()[0].2;
            assert!(r.given().last().unwrap().2 - from >= GAP * 6, "50 a second at most");
            assert!(!r.t.missing());
        }
    }

    #[test]
    fn passwords_and_programs_with_more_rights_get_keys() {
        for ways in [Ways { password: true, ..Default::default() }, Ways { refuses: true, ..Default::default() }] {
            let mut r = Rig::new(ways);
            r.types("a👋b");
            assert_eq!((r.text().as_str(), r.as_keys(), r.given().len()), ("a👋b", 4, 4));
            assert!(!r.t.missing());
        }
    }

    #[test]
    fn behind_a_key_or_a_click_it_goes_the_same_way_and_overtakes_nothing() {
        let mut r = Rig::new(Ways::default());
        r.types("a");
        r.t.follows();
        let key = Instant::now();
        assert!(!r.t.is_busy(), "another key doesn't have to wait");
        // Such as the end of a word that somebody types, which the program gets to later.
        r.p.lock().unwrap().queue.push_back((key + 200 * MS, "b".into()));
        r.types("cd");
        assert_eq!((r.text().as_str(), r.as_keys()), ("abcd", 2));
        assert!(r.given()[1].2 - key >= GAP);
        sleep(BEHIND.saturating_sub(key.elapsed()));
        r.types("e");
        assert_eq!((r.text().as_str(), r.as_keys()), ("abcde", 2));
        assert!(!r.t.missing());
    }

    #[test]
    fn a_new_line_is_there_before_what_follows() {
        let mut r = Rig::new(Ways::default());
        r.types("one");
        for late in [300, 0, 500] {
            r.enter(Some(late * MS));
        }
        r.types("two");
        assert_eq!((r.text().as_str(), r.as_keys()), ("one\n\n\ntwo", 0));
        assert!(!r.t.missing());
        for (what, late) in [("\n", 100), ("\t", 200), ("\t", 50)] {
            r.breaks(what, Some(late * MS));
        }
        r.types("three");
        assert_eq!((r.text().as_str(), r.as_keys()), ("one\n\n\ntwo\n\t\tthree", 0));
        assert!(!r.t.missing());
        // It never comes: that is said, and what follows is typed.
        r.enter(None);
        r.types("x");
        assert_eq!(r.text(), "one\n\n\ntwo\n\t\tthreex");
        assert!(r.t.missing() && !r.t.missing());
    }

    #[test]
    fn return_that_makes_no_line_is_nothing_missing() {
        for ways in [Ways { one_line: true, ..Default::default() }, Ways { sends: true, ..Default::default() }, foreign()] {
            let sends = ways.sends;
            let mut r = Rig::new(ways);
            r.types("one");
            r.enter(None);
            let from = Instant::now();
            r.types("two");
            assert_eq!(r.text(), if sends { "two" } else { "onetwo" });
            assert!(!r.t.missing() && from.elapsed() < NOT_TAKEN);
        }
    }

    #[test]
    fn a_lost_key_is_said_and_never_typed_again() {
        let mut r = Rig::new(Ways { loses: Some('b'), ..Default::default() });
        r.t.follows();
        r.types("abc");
        assert_eq!((r.text().as_str(), r.as_keys()), ("ac", 3));
        assert!(r.t.missing());
        // Once for each text.
        r.t.follows();
        r.types("b");
        assert!(!r.t.missing());
    }

    #[test]
    fn a_late_key_comes_once_and_in_its_place() {
        for late in [NOT_TAKEN / 2, NOT_TAKEN + 300 * MS] {
            let mut r = Rig::new(Ways { late: Some(('b', late)), ..Default::default() });
            r.t.follows();
            r.types("abcd");
            let end = Instant::now() + 2 * NOT_TAKEN;
            while r.text().len() < 4 && Instant::now() < end {
                sleep(MS);
            }
            assert_eq!(r.text(), "abcd");
            assert_eq!(r.given().iter().filter(|g| g.0 == b'b' as u16).count(), 1);
            assert_eq!(r.t.missing(), late > NOT_TAKEN, "it wasn't seen in time");
        }
    }

    #[test]
    fn what_a_field_doesnt_take_is_said() {
        let mut r = Rig::new(Ways { ignores: Some('b'), ..Default::default() });
        let from = Instant::now();
        r.types("abbbbbbbc");
        assert_eq!(r.text(), "ac");
        assert!(from.elapsed() < 2 * NOT_TAKEN, "only the first is waited for");
        assert!(r.t.missing() && !r.t.missing());
        // Nobody can tell in another program.
        let mut r = Rig::new(Ways { ignores: Some('b'), ..foreign() });
        r.types("abc");
        assert!(!r.t.missing());
    }

    #[test]
    fn what_shows_late_isnt_missing() {
        let mut r = Rig::new(Ways { shows: Some(('👋', NOT_TAKEN / 2)), ..Default::default() });
        r.types("a👋b");
        assert_eq!(r.text(), "a👋b");
        assert!(!r.t.missing());
    }

    #[test]
    fn a_program_that_answers_late_gets_nothing_twice() {
        for c in ['b', '👋'] {
            let mut r = Rig::new(Ways { hangs: Some((c, NOT_TAKEN)), ..Default::default() });
            r.types(&format!("a{c}c"));
            assert_eq!(r.text(), format!("a{c}c"));
            let g = r.given();
            assert!(g.len() == 2 + c.len_utf16() && g[2].2 - g[1].2 >= NOT_TAKEN);
            assert!(!r.t.missing());
        }
    }

    #[test]
    fn a_program_that_hangs_gets_no_more_and_holds_nothing_up() {
        for foreign in [false, true] {
            let ways = Ways { foreign, hangs: Some(('b', PATIENCE * 10)), ..Default::default() };
            let mut r = Rig::new(ways.clone());
            let from = Instant::now();
            r.types("abc");
            assert_eq!(r.given().len(), 2);
            assert!((PATIENCE..PATIENCE * 2).contains(&from.elapsed()));
            assert!(r.t.missing());
            // Whoever stops it doesn't wait that long, and knows.
            let mut r = Rig::new(ways);
            r.t.add("abc");
            while r.given().len() < 2 {
                sleep(MS);
            }
            let from = Instant::now();
            r.t.stop();
            r.done();
            assert!(from.elapsed() < PATIENCE / 2);
            assert_eq!(r.given().len(), 2);
            assert!(!r.t.missing());
        }
    }

    #[test]
    fn stops_at_once_but_not_inside_a_character() {
        for ways in [Ways::default(), foreign()] {
            let mut r = Rig::new(ways);
            r.t.add(&"👋".repeat(200));
            while r.given().len() < 5 {
                sleep(MS);
            }
            r.t.stop();
            let n = r.given().len();
            r.done();
            assert!(r.given().len() <= n + 1 && r.given().len() % 2 == 0);
            r.types("on");
            assert!(r.text().ends_with("👋on"), "it goes on with the next text");
            assert!(!r.t.missing());
            r.t.add(&"x".repeat(1000));
            let p = r.p.clone();
            drop(r);
            assert!(p.lock().unwrap().given.iter().filter(|g| g.0 == b'x' as u16).count() < 10, "the end of the session");
        }
    }

    #[test]
    fn what_is_given_up_is_said() {
        let mut r = Rig::new(Ways::default());
        r.t.give_up();
        assert!(!r.t.missing(), "there was nothing");
        r.t.add(&"x".repeat(100));
        r.t.give_up();
        r.done();
        assert!(r.t.missing());
    }

    #[test]
    fn keeps_no_endless_text() {
        let mut r = Rig::new(Ways::default());
        for _ in 0..1000 {
            r.t.add(&"x".repeat(256));
        }
        let kept = r.t.shared.state().text.len();
        assert!((MOST - 256..=MOST).contains(&kept), "{kept}");
        assert!(r.t.missing());
    }

    #[test]
    fn what_is_refused_isnt_followed_by_the_rest() {
        let mut r = Rig::new(Ways { no: Some('!'), ..foreign() });
        r.types("ab!cd");
        assert_eq!(r.text(), "ab");
        r.types("e");
        assert_eq!(r.text(), "abe");
        assert!(r.t.missing());
    }
}

//! Types text from the viewer (PROTOCOL.md §3.6) one UTF-16 unit at a time, on a thread of its own: nothing that
//! applies input may wait.
//!
//! For Windows. It hands a program injected text as key messages that only say "a character"; the character itself
//! comes with `TranslateMessage`. Programs that first take several messages and translate them later, as Windows
//! 11's Notepad does, then get the last character again and again. So the next one comes only when the program has
//! had time for the one before. A pause alone doesn't do: a Notepad that was just opened stops for some tenths of a
//! second after the first characters. So it is also asked whether the last one is there (`Keys::arrived`).

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{sleep, spawn, JoinHandle};
use std::time::{Duration, Instant};

/// From one unit to the next, and to whatever comes after the text: 50 a second at most.
pub const GAP: Duration = Duration::from_millis(20);
/// More than this isn't kept, about five minutes' worth.
const MOST: usize = 16_000;
/// A program that hangs for so long gets no more of the text: it would be wrong, and other input waits for it.
const PATIENCE: Duration = Duration::from_secs(4);

/// What types.
pub trait Keys: Send + 'static {
    /// One unit, down and up at once. False: it didn't get there, and the rest isn't typed.
    fn press(&mut self, unit: u16) -> bool;
    /// Whether the last unit has reached the program that has the keyboard, as far as one can tell. May take a moment.
    fn arrived(&mut self) -> bool;
}

#[derive(Default)]
struct State {
    units: VecDeque<u16>,
    /// The program may still be at the last unit.
    typed: bool,
    /// Or at a key that the text comes after. Only the text waits for that.
    key: bool,
    /// Counts the stops.
    stops: u32,
    over: bool,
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
    /// Leaves out the rest, but no half of a character.
    fn stop(&mut self) {
        let half = self.units.front().is_some_and(|u| (0xDC00..0xE000).contains(u));
        self.units.truncate(half as usize);
        self.stops = self.stops.wrapping_add(1);
    }
}

pub struct Typist<K> {
    shared: Arc<Shared>,
    /// Not started yet: with the first text.
    keys: Option<K>,
    thread: Option<JoinHandle<()>>,
}

/// Gives the program its time. False: it took too much.
fn settle(shared: &Shared, keys: &mut impl Keys) -> bool {
    let (from, stops) = (Instant::now(), shared.state().stops);
    loop {
        // Not a condition variable's timeout, which Windows rounds up to 16 ms steps.
        sleep(GAP / 2);
        if keys.arrived() || shared.state().stops != stops {
            sleep(GAP / 2);
            return true;
        }
        if from.elapsed() >= PATIENCE {
            return false;
        }
    }
}

fn run(shared: &Shared, mut keys: impl Keys) {
    let mut s = shared.state();
    while !s.over || !s.units.is_empty() {
        if s.typed || s.key && !s.units.is_empty() {
            s.key = false;
            drop(s);
            let settled = settle(shared, &mut keys);
            s = shared.state();
            s.typed = false;
            if !settled {
                s.stop();
            }
        } else if let Some(unit) = s.units.pop_front() {
            // Locked: after `stop` nothing more comes.
            s.typed = true;
            if !keys.press(unit) {
                s.units.clear();
            }
        } else {
            s = shared.more.wait(s).unwrap_or_else(|e| e.into_inner());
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
        if s.units.len() + text.len() > MOST {
            return;
        }
        s.units.extend(text.encode_utf16());
        drop(s);
        self.shared.more.notify_all();
        if let Some(keys) = self.keys.take() {
            let shared = self.shared.clone();
            self.thread = Some(spawn(move || run(&shared, keys)));
        }
    }

    /// Whether other input has to wait: there is more to type, or the program still has to do with the last unit.
    pub fn is_busy(&self) -> bool {
        let s = self.shared.state();
        s.typed || !s.units.is_empty()
    }

    /// Nothing more is typed, except the other half of a character.
    pub fn stop(&self) {
        self.shared.state().stop();
    }

    /// A key was pressed or let go of: text has to wait as well, though another key doesn't.
    pub fn follows(&self) {
        self.shared.state().key = true;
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

    type Typed = Arc<Mutex<Vec<(u16, Instant)>>>;

    /// Refuses `no`, and is busy after `slow` for `busy`.
    struct Fake {
        typed: Typed,
        no: Option<char>,
        slow: Option<char>,
        busy: Duration,
        until: Option<Instant>,
    }

    impl Keys for Fake {
        fn press(&mut self, unit: u16) -> bool {
            let is = |c: Option<char>| Some(unit) == c.map(|c| c as u16);
            if is(self.no) {
                return false;
            }
            if is(self.slow) {
                self.until = Some(Instant::now() + self.busy);
            }
            self.typed.lock().unwrap().push((unit, Instant::now()));
            true
        }
        fn arrived(&mut self) -> bool {
            let left = self.until.map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()));
            sleep(left.min(Duration::from_millis(50)));
            left.is_zero()
        }
    }

    fn typist(no: Option<char>, slow: Option<char>, busy: Duration) -> (Typist<Fake>, Typed) {
        let typed = Typed::default();
        (Typist::new(Fake { typed: typed.clone(), no, slow, busy, until: None }), typed)
    }

    fn quick() -> (Typist<Fake>, Typed) {
        typist(None, None, Duration::ZERO)
    }

    fn done(t: &Typist<Fake>) {
        let end = Instant::now() + Duration::from_secs(20);
        while t.is_busy() {
            assert!(Instant::now() < end);
            sleep(Duration::from_millis(1));
        }
    }

    fn text(typed: &Typed) -> String {
        String::from_utf16(&typed.lock().unwrap().iter().map(|t| t.0).collect::<Vec<_>>()).expect("no half of a character")
    }

    #[test]
    fn one_after_another_with_time_between_them() {
        let (mut t, typed) = quick();
        assert!(!t.is_busy());
        let from = Instant::now();
        t.add("aß👋");
        t.add(" x");
        assert!(t.is_busy() && from.elapsed() < Duration::from_secs(1), "nobody waits for it");
        done(&t);
        assert!(typed.lock().unwrap().last().unwrap().1.elapsed() >= GAP, "what comes next has to wait as well");
        t.add("z");
        done(&t);
        assert_eq!(text(&typed), "aß👋 xz");
        for w in typed.lock().unwrap().windows(2) {
            assert!(w[1].1 - w[0].1 >= GAP, "{:?}", w[1].1 - w[0].1);
        }
    }

    #[test]
    fn a_busy_program_gets_the_next_one_when_the_last_is_there() {
        let busy = Duration::from_millis(300);
        let (mut t, typed) = typist(None, Some('b'), busy);
        t.add("abc");
        done(&t);
        assert_eq!(text(&typed), "abc");
        let typed = typed.lock().unwrap();
        assert!(typed[2].1 - typed[1].1 >= busy + GAP / 2);
    }

    #[test]
    fn a_program_that_hangs_gets_no_more_and_holds_nothing_up() {
        let (mut t, typed) = typist(None, Some('b'), PATIENCE * 10);
        let from = Instant::now();
        t.add("abc");
        done(&t);
        assert_eq!(text(&typed), "ab");
        assert!((PATIENCE..PATIENCE * 2).contains(&from.elapsed()));
        // Whoever stops it doesn't wait that long.
        let (mut t, typed) = typist(None, Some('b'), PATIENCE * 10);
        t.add("abc");
        while typed.lock().unwrap().len() < 2 {
            sleep(Duration::from_millis(1));
        }
        let from = Instant::now();
        t.stop();
        done(&t);
        assert!(from.elapsed() < PATIENCE / 2);
        assert_eq!(text(&typed), "ab");
    }

    #[test]
    fn stops_at_once_but_not_inside_a_character() {
        let (mut t, typed) = quick();
        t.add(&"👋".repeat(200));
        while typed.lock().unwrap().len() < 5 {
            sleep(Duration::from_millis(1));
        }
        t.stop();
        let n = typed.lock().unwrap().len();
        done(&t);
        assert!(typed.lock().unwrap().len() <= n + 1);
        assert_eq!(text(&typed).chars().filter(|c| *c != '👋').count(), 0);
        t.add("on");
        done(&t);
        assert!(text(&typed).ends_with("👋on"), "it goes on with the next text");
        t.add(&"x".repeat(1000));
        drop(t);
        assert!(text(&typed).chars().filter(|c| *c == 'x').count() < 10, "the end of the session");
    }

    #[test]
    fn keeps_no_endless_text() {
        let (mut t, _) = quick();
        for _ in 0..1000 {
            t.add(&"x".repeat(256));
        }
        let kept = t.shared.state().units.len();
        assert!((MOST - 256..=MOST).contains(&kept), "{kept}");
    }

    #[test]
    fn a_key_before_it_gets_its_time_and_holds_back_nothing_else() {
        let (mut t, typed) = quick();
        t.follows();
        let key = Instant::now();
        assert!(!t.is_busy());
        t.add("a");
        done(&t);
        assert!(typed.lock().unwrap()[0].1 - key >= GAP);
    }

    #[test]
    fn what_is_refused_isnt_followed_by_the_rest() {
        let (mut t, typed) = typist(Some('!'), None, Duration::ZERO);
        t.add("ab!cd");
        done(&t);
        assert_eq!(text(&typed), "ab");
        t.add("e");
        done(&t);
        assert_eq!(text(&typed), "abe");
    }
}

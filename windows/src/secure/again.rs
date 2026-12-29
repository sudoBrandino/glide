//! Locking the PC again after a viewer has unlocked it, and another account's session that was opened at a lock
//! screen where a viewer had typed (docs/design/SECURE_DESKTOP.md, "Consent" and "The lock screen and
//! other accounts"). Without Windows calls.
//!
//! Windows doesn't tell a service who typed the password. So any key and any click of a viewer that reached the lock
//! screen counts, and so does the key at the clock: Windows Hello can sign in on that alone.

use super::broker::Session;
use super::pipe_b::Tick;
use super::wire::Input;
use std::collections::{BTreeMap, BTreeSet};

/// Without a sign of life for this long, the viewer counts as gone. In ms.
pub const GONE: Tick = 30_000;
/// So long after a viewer sent something off, Windows can still unlock on it, for example when it asks a server. In ms.
const SLOW: Tick = 300_000;
/// So long after one try comes the next, for the first tries. In ms.
const TRY_AGAIN: Tick = 1000;
/// After so many tries, disconnecting the session is allowed too, and the viewer hears that it doesn't work.
const TRIES: u32 = 3;
/// Then how often, in the first minute and after it. In ms.
const SLOWER: [Tick; 2] = [5000, 60_000];
/// After a session was disconnected, whoever is signed in at the PC's screen without a lock came there by
/// automatic sign-in. In ms.
const SWAPPED: Tick = 10_000;

/// So long after a key has ended a screen saver, Windows can still lock the session for it. It usually takes less than a second.
/// In ms.
const SAVER: Tick = 10_000;

/// Two such locks, the second one within this time: the viewer has to stay away for a while. In ms.
const IN_A_ROW: Tick = 900_000;

/// What Windows says about one session now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub at_the_screen: bool,
    /// None: Windows doesn't say.
    pub locked: Option<bool>,
}

/// What the caller has to do in a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Do {
    Lock,
    /// Disconnect it, if Windows' automatic sign-in is off, and say `disconnected`. Otherwise lock it.
    LockOrDisconnect,
}

#[derive(Debug, Default)]
struct Entry {
    /// The last sign of life of a viewer in this session. None: there was none since this service started.
    alive: Option<Tick>,
    locked: Option<bool>,
    /// Input from a viewer since this lock screen appeared.
    touched: bool,
    /// When a viewer last did something there that can unlock by itself: Enter, Space, a digit, a click or the key at the
    /// clock.
    sent: Option<Tick>,
    /// When a viewer's key ended a screen saver while Windows still called the session open. The lock screen that comes then has
    /// that key already.
    saver: Option<Tick>,
    /// Unlocked after that: it has to be locked when the viewer goes.
    note: bool,
    /// The service stops, and locks it for that reason alone: its viewer can still be there.
    stops: bool,
    due: Option<Due>,
    /// The last unlock that locks the PC again at once, because the viewer had sent something off and was gone. Somebody at
    /// the PC did it, or Windows took very long over the viewer's password.
    alone: Option<Tick>,
}

#[derive(Debug, Clone, Copy)]
struct Due {
    since: Tick,
    next: Tick,
    tries: u32,
}

impl Entry {
    fn gone(&self, now: Tick) -> bool {
        self.alive.is_none_or(|t| now.saturating_sub(t) > GONE)
    }
    /// Whether an unlock now can be a viewer's. One that is connected can have done it at any time. After it has gone, only
    /// what was sent off is still on its way: letters in the field unlock nothing.
    fn counts(&self, now: Tick) -> bool {
        self.touched && (!self.gone(now) || self.sent.is_some_and(|t| now.saturating_sub(t) <= SLOW))
    }
    fn forget(&mut self) {
        (self.touched, self.sent) = (false, None);
    }
    fn due(&mut self, now: Tick) {
        self.due.get_or_insert(Due { since: now, next: now, tries: 0 });
    }
    fn matters(&self) -> bool {
        self.touched || self.note || self.due.is_some() || self.saver.is_some()
    }
}

/// One line for the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    /// Unlocked after input from a viewer: it will be locked again.
    Unlocked,
    /// Another account's session, opened at a lock screen where a viewer had typed.
    OtherAccount,
    Locked,
    /// Because the service stops.
    LockedAtTheEnd,
    Failed,
}

#[derive(Debug, Default)]
pub struct Again {
    sessions: BTreeMap<Session, Entry>,
    /// When a session was disconnected because it couldn't be locked.
    swapped: Option<Tick>,
    /// Sessions where that happened twice in a row.
    refused: Vec<Session>,
    news: Vec<(Session, News)>,
}

/// What survives a restart of the service, for one session.
const TOUCHED: u32 = 1;
const NOTE: u32 = 2;

impl Again {
    /// From `saved`. A viewer may have been connected until just now, and may have sent something off.
    pub fn new(saved: &BTreeMap<Session, u32>, now: Tick) -> Again {
        let entry = |v: &u32| Entry { alive: Some(now), touched: v & TOUCHED != 0, sent: (v & TOUCHED != 0).then_some(now), note: v & NOTE != 0, ..Entry::default() };
        Again { sessions: saved.iter().map(|(s, v)| (*s, entry(v))).filter(|(_, e)| e.matters()).collect(), ..Again::default() }
    }

    /// To be kept until the PC restarts.
    pub fn saved(&self) -> BTreeMap<Session, u32> {
        let bits = |e: &Entry| if e.touched || e.saver.is_some() { TOUCHED } else { 0 } | if e.note || e.due.is_some() { NOTE } else { 0 };
        self.sessions.iter().map(|(s, e)| (*s, bits(e))).filter(|(_, b)| *b != 0).collect()
    }

    /// A viewer connected to this session, or answered a challenge.
    pub fn alive(&mut self, session: Session, now: Tick) {
        self.sessions.entry(session).or_default().alive = Some(now);
    }

    /// Input from a viewer that goes to the window it is meant for. Only then: otherwise a broker that somebody has taken
    /// over could have a session locked that no viewer has touched.
    pub fn input(&mut self, session: Session, input: &Input, now: Tick) {
        let sends = match *input {
            // Neither can unlock anything.
            Input::Pointer { .. } | Input::Wheel { .. } => return,
            // Enter, Space, and digits: the last one of a PIN sends it off.
            Input::KeyPress { usage, .. } => matches!(usage, 0x28 | 0x58 | 0x2C | 0x1E..=0x27 | 0x59..=0x62),
            Input::Click { .. } | Input::SecureAttention => true,
        };
        let e = self.sessions.entry(session).or_default();
        // What comes after the unlock was meant for the lock screen before.
        if e.locked != Some(false) {
            e.touched = true;
            e.sent = if sends { Some(now) } else { e.sent };
        }
    }

    /// The service is about to press the key that brings up the sign-in field, for a viewer, and has just seen that the
    /// session is locked. Windows Hello can sign in on that alone, and then nothing was typed.
    pub fn pressed(&mut self, session: Session, now: Tick) {
        let e = self.sessions.entry(session).or_default();
        (e.touched, e.sent, e.locked) = (true, Some(now), Some(true));
    }

    /// The service is about to press a key that ends a screen saver, for a viewer, and Windows still calls the session open. It
    /// isn't locked yet, so what the next looks find is no unlock.
    pub fn saver_ended(&mut self, session: Session, now: Tick) {
        self.sessions.entry(session).or_default().saver = Some(now);
    }

    /// The service has to go on looking, also without a viewer. Asked before each wait.
    pub fn waiting(&self) -> bool {
        self.swapped.is_some() || self.sessions.values().any(Entry::matters)
    }

    /// The sessions to look at, besides those with a viewer. The one at the screen belongs to them: somebody may
    /// have signed in there instead.
    pub fn sessions(&self, at_the_screen: Option<Session>) -> BTreeSet<Session> {
        let mut s: BTreeSet<Session> = self.sessions.iter().filter(|(_, e)| e.matters()).map(|(s, _)| *s).collect();
        if !s.is_empty() || self.swapped.is_some() {
            s.extend(at_the_screen);
        }
        s
    }

    /// The service looked at a session that someone is signed in to.
    pub fn look(&mut self, session: Session, seen: Seen, now: Tick) {
        self.end_swap(now);
        let mut here = std::mem::take(self.sessions.entry(session).or_default());
        // It needed no password.
        here.saver = here.saver.filter(|t| now.saturating_sub(*t) <= SAVER);
        match seen.locked {
            Some(true) => {
                let stops = std::mem::take(&mut here.stops);
                if here.due.is_none() && stops {
                    self.news.push((session, News::LockedAtTheEnd));
                }
                if here.due.take().is_some() {
                    self.news.push((session, News::Locked));
                    // Whoever signs in here now did it after that.
                    if seen.at_the_screen {
                        self.sessions.values_mut().for_each(Entry::forget);
                        here.forget();
                    }
                }
                here.note = false;
                // Another lock screen, or nobody was connected for so long that nothing typed there counts any more.
                if here.locked == Some(false) || !here.counts(now) {
                    here.forget();
                }
                if let Some(t) = here.saver.take() {
                    (here.touched, here.sent) = (true, Some(t));
                }
            }
            Some(false) => {
                if here.locked == Some(true) && !here.counts(now) {
                    // This one stays open.
                    here.alone = None;
                }
                if here.counts(now) {
                    here.note = true;
                    self.news.push((session, News::Unlocked));
                    let before = here.alone.take().filter(|t| now.saturating_sub(*t) < IN_A_ROW);
                    if here.gone(now) {
                        if before.is_some() {
                            self.refused.push(session);
                        } else {
                            here.alone = Some(now);
                        }
                    }
                }
                here.forget();
                if seen.at_the_screen && here.due.is_none() {
                    // The lock screen before belonged to another session, and a viewer had typed there.
                    let mut typed = false;
                    for e in self.sessions.values_mut().filter(|e| e.touched && e.locked != Some(false)) {
                        typed |= e.counts(now);
                        if !e.counts(now) {
                            e.forget();
                        }
                    }
                    if typed || self.swapped.is_some() {
                        here.due(now);
                        self.news.push((session, News::OtherAccount));
                    }
                }
            }
            None => {}
        }
        if here.note && here.gone(now) {
            here.due(now);
        }
        here.locked = seen.locked.or(here.locked);
        self.sessions.insert(session, here);
    }

    /// What has to be done now. Whether it worked, the next looks show.
    pub fn todo(&mut self, now: Tick) -> Vec<(Session, Do)> {
        self.end_swap(now);
        let mut all = vec![];
        for (session, e) in &mut self.sessions {
            let Some(d) = e.due.as_mut().filter(|d| now >= d.next) else { continue };
            d.tries = d.tries.saturating_add(1);
            if d.tries <= TRIES {
                d.next = now + TRY_AGAIN;
                all.push((*session, Do::Lock));
                continue;
            }
            if d.tries == TRIES + 1 {
                self.news.push((*session, News::Failed));
            }
            d.next = now + SLOWER[usize::from(now.saturating_sub(d.since) >= 60_000)];
            all.push((*session, Do::LockOrDisconnect));
        }
        all
    }

    /// Also when there is no session to look at: otherwise the service would go on looking for ever.
    fn end_swap(&mut self, now: Tick) {
        self.swapped = self.swapped.filter(|t| now.saturating_sub(*t) <= SWAPPED);
    }

    /// The service stops, and nobody may come after it: what a viewer has unlocked is locked now, also while that viewer
    /// is still there, and also if Windows doesn't say whether it is locked. The look that finds it locked says so in the event log.
    pub fn stopping(&mut self) -> Vec<Session> {
        let open = self.sessions.iter_mut().filter(|(_, e)| e.locked != Some(true) && (e.note || e.due.is_some()));
        open.map(|(s, e)| {
            e.stops = true;
            *s
        })
        .collect()
    }

    /// Whether a viewer sent something off that Windows can still unlock a session on.
    pub fn on_its_way(&self, now: Tick) -> bool {
        self.sessions.values().any(|e| e.saver.is_some() || e.locked != Some(false) && e.touched && e.sent.is_some_and(|t| now.saturating_sub(t) <= SLOW))
    }

    /// The session was disconnected instead of locked.
    pub fn disconnected(&mut self, now: Tick) {
        self.swapped = Some(now);
    }

    /// It should be locked, and the first tries didn't work.
    pub fn failed(&self, session: Session) -> bool {
        self.sessions.get(&session).and_then(|e| e.due).is_some_and(|d| d.tries > TRIES)
    }

    /// Only these sessions still have somebody signed in.
    pub fn signed_in(&mut self, there: impl Fn(Session) -> bool) {
        self.sessions.retain(|s, _| there(*s));
    }

    /// Sessions that were locked again twice in a row on somebody who had unlocked them after the viewer was gone.
    pub fn take_refused(&mut self) -> Vec<Session> {
        std::mem::take(&mut self.refused)
    }

    pub fn take_news(&mut self) -> Vec<(Session, News)> {
        std::mem::take(&mut self.news)
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::Button;
    use super::*;

    const T: Tick = 1_000_000;

    const LETTER: Input = Input::KeyPress { usage: 4, modifiers: 0 };
    const ENTER: Input = Input::KeyPress { usage: 0x28, modifiers: 0 };

    /// The PC on a clock that the test moves. Session 1 is the one with the viewer.
    struct Pc {
        a: Again,
        now: Tick,
        screen: Session,
        locked: BTreeMap<Session, Option<bool>>,
        /// The viewer in session 1 is connected.
        viewer: bool,
        /// Locking works.
        obeys: bool,
        done: Vec<(Tick, Session, Do)>,
    }

    impl Pc {
        /// Locked, with a viewer.
        fn new() -> Pc {
            let mut pc = Pc { a: Again::default(), now: T, screen: 1, locked: [(1, Some(true))].into(), viewer: true, obeys: true, done: vec![] };
            pc.pass(1000);
            pc
        }
        fn pass(&mut self, ms: Tick) {
            let end = self.now + ms;
            while self.now < end {
                self.now += 250;
                if self.viewer {
                    self.a.alive(1, self.now);
                }
                // As the service's loop does.
                if !self.viewer && !self.a.waiting() {
                    continue;
                }
                let mut look = self.a.sessions(Some(self.screen));
                look.extend(self.viewer.then_some(1));
                for s in look {
                    if let Some(locked) = self.locked.get(&s) {
                        self.a.look(s, Seen { at_the_screen: s == self.screen, locked: *locked }, self.now);
                    }
                }
                for (s, what) in self.a.todo(self.now) {
                    self.done.push((self.now, s, what));
                    if self.obeys {
                        self.locked.insert(s, Some(true));
                    }
                }
            }
        }
        fn set(&mut self, s: Session, locked: bool) {
            self.locked.insert(s, Some(locked));
            self.pass(250);
        }
        fn input(&mut self, i: Input) {
            self.a.input(1, &i, self.now);
        }
        fn unlocked_from_afar() -> Pc {
            let mut pc = Pc::new();
            pc.input(LETTER);
            pc.pass(500);
            pc.set(1, false);
            pc
        }
    }

    #[test]
    fn it_locks_half_a_minute_after_the_viewer_went() {
        let mut pc = Pc::unlocked_from_afar();
        pc.pass(3_600_000);
        assert_eq!(pc.done, [], "not while it is there");
        pc.viewer = false;
        let left = pc.now;
        pc.pass(29_000);
        // Back in time, as after a short gap.
        pc.viewer = true;
        pc.pass(60_000);
        assert_eq!(pc.done, []);
        pc.viewer = false;
        let left = left.max(pc.now);
        pc.pass(40_000);
        assert_eq!(pc.done, [(left + GONE + 250, 1, Do::Lock)], "once");
        assert_eq!(pc.a.take_news(), [(1, News::Unlocked), (1, News::Locked)]);
        assert!(pc.a.saved().is_empty() && pc.a.sessions(Some(1)).is_empty(), "nothing is left to look at");
    }

    #[test]
    fn whoever_unlocks_without_a_viewer_isnt_locked_out() {
        // Nothing typed.
        let mut pc = Pc::new();
        pc.set(1, false);
        pc.viewer = false;
        pc.pass(100_000);
        assert_eq!(pc.done, []);
        // Typed, but gone for longer than 30 seconds.
        let mut pc = Pc::new();
        pc.input(LETTER);
        pc.viewer = false;
        pc.pass(31_000);
        assert!(pc.a.sessions(Some(1)).is_empty(), "a PC that stays locked isn't looked at for ever");
        pc.set(1, false);
        pc.pass(100_000);
        assert_eq!(pc.done, []);
        // Gone for a moment only: it can't be told apart.
        let mut pc = Pc::new();
        pc.input(LETTER);
        pc.viewer = false;
        pc.pass(20_000);
        pc.set(1, false);
        pc.pass(20_000);
        assert_eq!(pc.done.len(), 1);
    }

    /// Windows can take minutes for the right password, and the Mac needn't wait for that.
    #[test]
    fn a_slow_unlock_doesnt_leave_the_pc_open() {
        let click = Input::Click { x: 1, y: 1, button: Button::Left };
        for (what, sends) in [("Enter", ENTER), ("the other one", Input::KeyPress { usage: 0x58, modifiers: 0 }), ("Space", Input::KeyPress { usage: 0x2C, modifiers: 0 }), ("a digit", Input::KeyPress { usage: 0x27, modifiers: 0 }), ("one of the keypad", Input::KeyPress { usage: 0x59, modifiers: 0 }), ("click", click)].map(|(w, i)| (w, Some(i))).into_iter().chain([("the key at the clock", None)]) {
            for (after, locks) in [(40_000, true), (SLOW - 1000, true), (SLOW + 1000, false)] {
                for elsewhere in [false, true] {
                    let mut pc = Pc::new();
                    pc.input(LETTER);
                    match sends {
                        Some(i) => pc.input(i),
                        None => pc.a.pressed(1, pc.now),
                    }
                    // Whatever comes behind it.
                    pc.input(Input::Pointer { x: 1, y: 1 });
                    pc.input(LETTER);
                    pc.viewer = false;
                    pc.pass(after);
                    assert_eq!(pc.done, []);
                    // This session, or another account at this lock screen.
                    let s = if elsewhere { 2 } else { 1 };
                    pc.screen = s;
                    let at = pc.now;
                    pc.set(s, false);
                    assert_eq!(pc.done, if locks { vec![(at + 250, s, Do::Lock)] } else { vec![] }, "{what} {after} {elsewhere}: nobody is there, so at once");
                    pc.pass(2 * SLOW);
                    assert!(!pc.a.waiting() && pc.done.len() <= 1, "{what} {after} {elsewhere}");
                }
            }
        }
        // It belongs to this lock screen.
        let mut pc = Pc::new();
        pc.input(ENTER);
        pc.set(1, false);
        pc.set(1, true);
        pc.viewer = false;
        pc.pass(40_000);
        pc.set(1, false);
        pc.pass(40_000);
        assert_eq!(pc.done, []);
    }

    #[test]
    fn a_pointer_that_moves_unlocks_nothing() {
        let mut pc = Pc::new();
        pc.input(Input::Pointer { x: 1, y: 1 });
        pc.input(Input::Wheel { x: 1, y: 1, dy: 1 });
        pc.set(1, false);
        pc.viewer = false;
        pc.pass(100_000);
        assert_eq!((pc.done, pc.a.take_news()), (vec![], vec![]));
    }

    #[test]
    fn a_new_lock_screen_starts_anew() {
        // Locked again by hand: then the note is over.
        let mut pc = Pc::unlocked_from_afar();
        pc.set(1, true);
        pc.set(1, false);
        pc.viewer = false;
        pc.pass(100_000);
        assert_eq!(pc.done, []);
        // Input that comes late, when the PC is open already, says nothing about the next lock screen.
        let mut pc = Pc::unlocked_from_afar();
        pc.input(LETTER);
        pc.set(1, true);
        pc.set(1, false);
        pc.viewer = false;
        pc.pass(100_000);
        assert_eq!(pc.done, []);
    }

    #[test]
    fn it_survives_a_restart_of_the_service() {
        let mut pc = Pc::unlocked_from_afar();
        pc.viewer = false;
        let saved = pc.a.saved();
        assert_eq!(saved, [(1, NOTE)].into());
        pc.a = Again::new(&saved, pc.now);
        pc.pass(29_000);
        assert_eq!(pc.done, []);
        pc.pass(2000);
        assert_eq!(pc.done.len(), 1);
        // Between the typing and the unlock.
        let mut pc = Pc::new();
        pc.input(LETTER);
        let saved = pc.a.saved();
        assert_eq!(saved, [(1, TOUCHED)].into());
        pc.a = Again::new(&saved, pc.now);
        pc.viewer = false;
        pc.set(1, false);
        pc.pass(40_000);
        assert_eq!(pc.done.len(), 1);
        // Something else in it.
        assert!(Again::new(&[(1, 0), (2, 4)].into(), T).saved().is_empty());
    }

    #[test]
    fn another_account_at_that_lock_screen_is_locked_at_once() {
        let mut pc = Pc::new();
        pc.input(LETTER);
        pc.pass(500);
        // The screen moves to a session where nobody is signed in yet, then somebody is.
        pc.screen = 2;
        pc.pass(5000);
        assert_eq!(pc.done, []);
        let at = pc.now;
        pc.set(2, false);
        assert_eq!(pc.done, [(at + 250, 2, Do::Lock)]);
        pc.pass(1000);
        assert_eq!(pc.a.take_news(), [(2, News::OtherAccount), (2, News::Locked)]);
        // The second time they get in, with the viewer still connected to its own session.
        pc.set(2, false);
        pc.pass(100_000);
        assert_eq!(pc.done.len(), 1);
    }

    #[test]
    fn another_account_without_a_viewer_is_left_alone() {
        for typed in [false, true] {
            let mut pc = Pc::new();
            if typed {
                pc.input(LETTER);
                pc.viewer = false;
                pc.screen = 2;
                pc.pass(31_000);
            }
            pc.screen = 2;
            pc.set(2, false);
            pc.pass(100_000);
            assert_eq!(pc.done, [], "typed: {typed}");
        }
        // One that was open and moves back to the screen after a switch from an unlocked session.
        let mut pc = Pc::unlocked_from_afar();
        pc.set(1, true);
        pc.screen = 2;
        pc.set(2, false);
        assert_eq!(pc.done, []);
    }

    #[test]
    fn when_locking_fails() {
        let mut pc = Pc::unlocked_from_afar();
        (pc.viewer, pc.obeys) = (false, false);
        pc.pass(31_000);
        let start = pc.done[0].0;
        assert!(!pc.a.failed(1));
        pc.pass(180_000);
        let at: Vec<_> = pc.done.iter().map(|(t, _, what)| ((t - start) / 1000, *what)).collect();
        assert_eq!(at[..5], [(0, Do::Lock), (1, Do::Lock), (2, Do::Lock), (3, Do::LockOrDisconnect), (8, Do::LockOrDisconnect)]);
        assert_eq!(at.len(), 3 + 12 + 2, "every five seconds, then every minute: {at:?}");
        assert!(pc.a.failed(1));
        // A viewer that comes back doesn't stop it.
        pc.viewer = true;
        pc.obeys = true;
        pc.pass(61_000);
        assert!(!pc.a.failed(1) && pc.locked[&1] == Some(true));
        assert_eq!(pc.a.take_news(), [(1, News::Unlocked), (1, News::Failed), (1, News::Locked)]);
    }

    #[test]
    fn after_disconnecting_nobody_may_be_signed_in() {
        let mut pc = Pc::unlocked_from_afar();
        pc.viewer = false;
        pc.pass(31_000);
        pc.a.disconnected(pc.now);
        pc.done.clear();
        // Windows signed in by itself.
        pc.screen = 5;
        pc.pass(1000);
        pc.set(5, false);
        assert_eq!(pc.done.len(), 1);
        assert_eq!(pc.done[0].1, 5);
        // Later it is a person.
        pc.pass(SWAPPED);
        pc.set(5, false);
        pc.pass(5000);
        assert_eq!(pc.done.len(), 1);
    }

    #[test]
    fn it_looks_until_nobody_can_have_been_signed_in() {
        for signs_in in [true, false] {
            let mut pc = Pc::unlocked_from_afar();
            pc.viewer = false;
            pc.pass(31_000);
            // Disconnected, and Windows calls that session locked. Nothing is left to do in it.
            pc.a.disconnected(pc.now);
            pc.done.clear();
            pc.screen = 5;
            pc.pass(5000);
            assert!(pc.a.waiting());
            if signs_in {
                pc.locked.insert(5, Some(false));
                pc.pass(1000);
                assert_eq!(pc.done.iter().map(|d| d.1).collect::<Vec<_>>(), [5]);
            }
            pc.pass(SWAPPED);
            assert!(!pc.a.waiting(), "not for ever, also if nobody signed in: {signs_in}");
        }
    }

    /// A viewer clicks and goes, and somebody at the PC unlocks a minute later: locked at once. The second time in a row, it
    /// has to stay away.
    #[test]
    fn a_viewer_that_locks_somebody_out_twice_is_refused() {
        // Before the second one: nothing, an unlock that stays, or so much time.
        for (between, wait, refused) in [(false, 1000, true), (true, 1000, false), (false, IN_A_ROW, false)] {
            let mut pc = Pc::new();
            for round in 0..2 {
                assert!(pc.a.take_refused().is_empty(), "{round}");
                pc.viewer = true;
                pc.pass(1000);
                pc.input(ENTER);
                pc.viewer = false;
                pc.pass(60_000);
                pc.done.clear();
                pc.set(1, false);
                pc.pass(1000);
                assert_eq!((pc.done.len(), pc.locked[&1]), (1, Some(true)), "{round}");
                if round == 0 {
                    pc.pass(wait);
                    if between {
                        pc.viewer = true;
                        pc.pass(SLOW + 1000);
                        pc.set(1, false);
                        pc.pass(1000);
                        assert_eq!(pc.locked[&1], Some(false));
                        pc.set(1, true);
                    }
                }
            }
            assert_eq!(pc.a.take_refused(), if refused { vec![1] } else { vec![] }, "{between} {wait}");
        }
        // Whoever stays until the unlock can have done it: a bad connection must not cost them that.
        let mut pc = Pc::new();
        for _ in 0..5 {
            pc.viewer = true;
            pc.pass(1000);
            pc.input(ENTER);
            pc.set(1, false);
            pc.viewer = false;
            pc.pass(60_000);
            assert_eq!((pc.locked[&1], pc.a.take_refused()), (Some(true), vec![]));
        }
    }

    #[test]
    fn the_key_at_the_clock_counts_as_input() {
        // Windows Hello signs in on it alone. The last look can be from before the lock.
        for last in [Some(true), Some(false)] {
            let mut pc = Pc::new();
            pc.locked.insert(1, last);
            pc.pass(500);
            pc.locked.insert(1, Some(true));
            pc.a.pressed(1, pc.now);
            pc.pass(500);
            pc.set(1, false);
            pc.viewer = false;
            pc.pass(31_000);
            assert_eq!(pc.done.len(), 1, "{last:?}");
        }
    }

    #[test]
    fn what_windows_doesnt_say_forgets_nothing() {
        let mut pc = Pc::unlocked_from_afar();
        pc.locked.insert(1, None);
        pc.viewer = false;
        pc.pass(31_000);
        assert_eq!(pc.done[0].1, 1);
        // Signed out: there is nothing left to lock.
        pc.a.signed_in(|s| s != 1);
        assert!(pc.a.sessions(Some(2)).is_empty());
    }

    #[test]
    fn a_service_that_stops_locks_what_a_viewer_unlocked() {
        // Nobody has touched the lock screen: whoever unlocked it sits at the PC.
        let mut pc = Pc::new();
        pc.locked.insert(1, Some(false));
        pc.pass(1000);
        assert!(pc.a.stopping().is_empty());
        // Letters alone unlock nothing. After Enter it can still happen.
        let mut pc = Pc::new();
        pc.a.input(1, &LETTER, pc.now);
        assert_eq!((pc.a.stopping(), pc.a.on_its_way(pc.now)), (vec![], false));
        pc.a.input(1, &ENTER, pc.now);
        assert_eq!((pc.a.stopping(), pc.a.on_its_way(pc.now), pc.a.on_its_way(pc.now + SLOW + 1)), (vec![], true, false));
        // Unlocked, with the viewer connected.
        pc.locked.insert(1, Some(false));
        pc.pass(1000);
        assert_eq!((pc.a.stopping(), pc.a.on_its_way(pc.now), pc.done.len()), (vec![1], false, 0));
        // Nothing is said before it is locked, however often it was tried.
        pc.pass(1000);
        assert_eq!((pc.a.stopping(), pc.a.take_news()), (vec![1], vec![(1, News::Unlocked)]));
        // Once it is locked there is nothing to keep, and nothing to do.
        pc.locked.insert(1, Some(true));
        pc.pass(1000);
        assert_eq!((pc.a.stopping(), pc.a.saved(), pc.a.take_news()), (vec![], BTreeMap::new(), vec![(1, News::LockedAtTheEnd)]));
    }

    #[test]
    fn a_service_that_stops_locks_also_what_windows_says_nothing_about() {
        // It has just started, and nobody has looked yet.
        assert!(Again::new(&[(1, TOUCHED)].into(), T).stopping().is_empty(), "nothing was unlocked");
        let mut a = Again::new(&[(1, NOTE)].into(), T);
        assert_eq!(a.stopping(), vec![1]);
        for (locked, stops) in [(None, vec![1]), (Some(false), vec![1]), (Some(true), vec![])] {
            a.look(1, Seen { at_the_screen: true, locked }, T + 100);
            assert_eq!(a.stopping(), stops, "{locked:?}");
        }
        assert_eq!(a.take_news(), [(1, News::LockedAtTheEnd)]);
        // One that was open, and then Windows gives no answer.
        let mut pc = Pc::unlocked_from_afar();
        pc.locked.insert(1, None);
        pc.pass(500);
        assert_eq!(pc.a.stopping(), vec![1]);
    }

    #[test]
    fn a_key_that_ends_a_screen_saver_counts_from_the_lock_on() {
        let open = || {
            let mut pc = Pc::new();
            pc.set(1, false);
            pc.a.saver_ended(1, pc.now);
            pc
        };
        for viewer in [true, false] {
            // Windows locks it a second later, and somebody signs in.
            let mut pc = open();
            pc.viewer = viewer;
            pc.pass(1000);
            assert_eq!((pc.a.take_news(), pc.a.stopping(), pc.a.on_its_way(pc.now), pc.a.waiting()), (vec![], vec![], true, true), "it was never locked");
            assert_eq!(pc.a.saved(), [(1, TOUCHED)].into());
            pc.set(1, true);
            assert_eq!((pc.a.take_news(), pc.a.on_its_way(pc.now)), (vec![], true));
            pc.set(1, false);
            assert_eq!(pc.a.take_news()[0], (1, News::Unlocked));
            pc.viewer = false;
            pc.pass(GONE + 1000);
            assert_eq!(pc.locked[&1], Some(true));
            // Windows wants no password: nothing was unlocked, and nobody is locked out, now or later.
            let mut pc = open();
            pc.viewer = viewer;
            pc.pass(SAVER + 1000);
            assert!(!pc.a.waiting() && pc.a.saved().is_empty() && !pc.a.on_its_way(pc.now));
            pc.set(1, true);
            pc.set(1, false);
            pc.viewer = false;
            pc.pass(100_000);
            assert_eq!((pc.done, pc.a.take_news(), pc.a.take_refused()), (vec![], vec![], vec![]));
        }
    }

    #[test]
    fn a_service_that_stops_says_once_what_it_locked() {
        // The viewer has been gone for long, and the lock that is due then only works when the service stops: one line, not two.
        let mut pc = Pc::unlocked_from_afar();
        (pc.viewer, pc.obeys) = (false, false);
        pc.pass(GONE + 1000);
        assert_eq!(pc.a.stopping(), vec![1]);
        pc.locked.insert(1, Some(true));
        pc.pass(1000);
        let news = pc.a.take_news();
        assert_eq!(news.iter().filter(|(_, n)| matches!(n, News::Locked | News::LockedAtTheEnd)).collect::<Vec<_>>(), [&(1, News::Locked)], "{news:?}");
        // Whoever unlocked it at the PC locks it again as well: that isn't the service's doing.
        let mut pc = Pc::new();
        pc.locked.insert(1, Some(false));
        pc.pass(1000);
        assert!(pc.a.stopping().is_empty());
        pc.locked.insert(1, Some(true));
        pc.pass(1000);
        assert_eq!(pc.a.take_news(), vec![]);
    }
}

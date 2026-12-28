//! Slows down whoever tries passwords from away (docs/design/SECURE_DESKTOP.md, "Guessing"). Only input from a viewer
//! waits; the PC's own keyboard and mouse never do. Without Windows calls.

use super::broker::Session;
use super::pipe_b::Tick;
use super::wire::{Input, MOD_ALT, MOD_CTRL};
use std::collections::BTreeMap;

/// The first one with a pause. Whoever knows the password mistypes it now and then, so an unlock takes the ones before
/// it off the count too, but only once in `FORGET`. Otherwise it takes off its own try and no more: it can be the
/// unlock of another account than the one tried, again and again.
const FREE: u32 = 3;
/// The first pauses, in ms, and the one after each further try. New Windows 11 PCs lock an account for everybody after ten
/// wrong passwords, and forget them ten minutes after the last one. So no more than six in a row come from away (eight, if
/// somebody unlocks with another account's password in between), and whoever sits at the PC has the others left. All of them
/// are shorter than `MESSAGE`: the Enter that closes the message then has time after the pause.
const PAUSES: [Tick; 3] = [5000, 10_000, 15_000];
const LONGEST: Tick = 900_000;
/// Windows' count for an account goes on as long as less than this lies between two wrong passwords. In ms.
const ROW: Tick = 600_000;
/// From this try on in such a row, the pause is the longest one, whatever unlocked the PC in between. An unlock can be
/// somebody else's at the PC, and says nothing about the account that was tried. Windows locks that one after ten.
const MOST: u32 = 8;
/// From this one on in such a row, clicks have the longest pause (see `Entry::blind`), with the tries among them.
const MOST_CLICKS: u32 = MOST - 1;
/// So many of them an unlock takes off again. Who clicks around a little each time
/// never gets a pause. All of them would be too many: clicks on another account's arrow, an unlock, and the same again.
const CLICKS: u32 = 2;
/// If the PC is still locked after so long, Windows has said no. Until then the event log doesn't count a try as a wrong
/// one, unless the next input shows it earlier. In ms.
const ANSWER: Tick = 30_000;
/// The message about a wrong password goes by itself when the clock comes back, after about 30 seconds. In ms.
const MESSAGE: Tick = 20_000;
/// One try is forgotten in this time. In ms.
const FORGET: Tick = LONGEST;

/// Where the input goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Place {
    #[default]
    Lock,
    /// An administrator prompt, by the process of its `consent.exe`. Each has one of its own.
    Prompt(u32),
}

#[derive(Debug, Default)]
struct Entry {
    /// Where the last input went.
    place: Place,
    /// Something was typed since the last try.
    typed: bool,
    /// Nothing came since the last try. The next Enter then closes the message about a wrong password.
    message: bool,
    /// The keys may go to a button now, where Space presses it.
    moved: bool,
    tries: u32,
    /// The last one, or when one was forgotten.
    since: Tick,
    until: Tick,
    /// The tries in a row as Windows counts them, right ones too: which account they were for, nobody knows.
    row: u32,
    last: Option<Tick>,
    /// Those of them since the last unlock, and whether one was wrong for certain. Without that it is somebody who unlocks
    /// the PC again and again, for example because their connection drops.
    open: u32,
    wrong: bool,
    /// This pause isn't for wrong passwords (`refuse`): the sign-in field doesn't come up for the viewer either.
    refused: bool,
    /// An unlock doesn't end this pause. Otherwise it does: nobody has to wait after the right password.
    firm: bool,
    /// When an unlock last took off more than its own try.
    forgiven: Option<Tick>,
    locked: Option<bool>,
    /// What can have been a press on the arrow of an empty field, since the last unlock and in the same row: a click, or
    /// Space after one. Windows counts that as a wrong password, and nobody here sees what was hit.
    blind: u32,
    /// The last one of them. If it was a wrong password, there is a message now, and the next one can only close that.
    /// So every second one counts.
    half: Option<Tick>,
    /// There was a click since the last unlock, so Space can press a button.
    clicked: bool,
    /// For the event log: tries, and the pause in seconds. Only for the lock screen, where an unlock can still say that the
    /// last one was right.
    news: Option<(u32, u16)>,
}

/// A pause, for the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    pub session: Session,
    /// 0: clicks only.
    pub tries: u32,
    pub seconds: u16,
    /// The last one went to a prompt.
    pub prompt: bool,
}

/// One that the lock screen brought.
fn paused(session: Session, (tries, seconds): (u32, u16)) -> Pause {
    Pause { session, tries, seconds, prompt: false }
}

#[derive(Debug, Default)]
pub struct Guesses {
    sessions: BTreeMap<Session, Entry>,
    news: Vec<Pause>,
}

impl Guesses {
    /// Input from a viewer that would go to the helper. `Err`: not before so many seconds.
    ///
    /// Nobody can see here whether a prompt asks for a password or only for yes or no. So only what was typed there makes a try:
    /// yes and no, by a click, Enter, Space or Alt with a letter, never do. And nothing says that a password was right there: a
    /// prompt also goes when somebody says no, and by itself after a while. So each one counts, right ones too.
    pub fn input(&mut self, session: Session, place: Place, input: &Input, now: Tick) -> Result<(), u16> {
        let e = self.sessions.entry(session).or_default();
        // Neither can try anything.
        if matches!(input, Input::Pointer { .. } | Input::Wheel { .. }) {
            return Ok(());
        }
        self.news.extend(e.news.take().map(|n| paused(session, n)));
        if now < e.until {
            return Err((e.until - now).div_ceil(1000).try_into().unwrap_or(u16::MAX));
        }
        e.refused = false;
        if e.place != place {
            // The field before has gone, and what was typed there with it.
            (e.place, e.typed, e.message, e.moved, e.clicked, e.half) = (place, false, false, false, false, None);
        }
        let prompt = place != Place::Lock;
        // An empty field, and a click that hits nobody knows what, matter only on the lock screen. As long as nobody has looked,
        // it can be that.
        let open = prompt || e.locked == Some(false);
        let message = std::mem::take(&mut e.message) && now.saturating_sub(e.since) < MESSAGE;
        let half = e.half.is_some_and(|t| now.saturating_sub(t) < MESSAGE);
        let sent = match *input {
            Input::KeyPress { usage: 0x28 | 0x58, .. } | Input::Click { .. } => true,
            Input::KeyPress { usage: 0x2C, .. } => e.moved,
            // Tab, and what can be the short way to a button.
            Input::KeyPress { usage, modifiers } => {
                e.moved |= usage == 0x2B || modifiers & (MOD_ALT | MOD_CTRL) != 0;
                false
            }
            _ => false,
        };
        let click = matches!(input, Input::Click { .. });
        e.clicked |= click;
        let space = matches!(input, Input::KeyPress { usage: 0x2C, .. });
        if (click && !e.typed || space && !sent && e.clicked) && !open {
            e.typed |= space;
            if message || half {
                e.half = None;
                return Ok(());
            }
            e.half = Some(now);
            e.next_in_row(now);
            e.blind = e.blind.saturating_add(1);
            // Tries that were all followed by an unlock are somebody's whose connection drops: they don't lose their clicks.
            if e.blind + if e.wrong { e.row } else { e.open } >= MOST_CLICKS {
                (e.until, e.firm) = (now + LONGEST, false);
                e.news = Some((0, (LONGEST / 1000) as u16));
            }
            return Ok(());
        }
        if !sent {
            // It may close the message, on one Windows or another.
            e.half = e.half.filter(|_| !matches!(input, Input::KeyPress { usage: 0x29, .. }));
            e.typed |= matches!(*input, Input::KeyPress { usage, modifiers } if !matches!(usage, 0x29..=0x2B | 0x3A..=0x52) && !(prompt && short_way(usage, modifiers)));
            return Ok(());
        }
        // The lock screen sends off an empty field too, and Windows counts it as a wrong password. A click can be anywhere,
        // and at a prompt Enter is the answer to a question.
        let empty = !message && !open && !click;
        if !std::mem::take(&mut e.typed) && !empty {
            return Ok(());
        }
        (e.moved, e.message, e.half) = (false, true, None);
        e.forget(now);
        e.tries = e.tries.saturating_add(1);
        e.since = now;
        e.next_in_row(now);
        // Another one is only needed because the one before didn't unlock.
        e.wrong |= e.open > 0;
        (e.row, e.open) = (e.row.saturating_add(1), e.open.saturating_add(1));
        let long = e.row >= MOST || e.blind > 0 && e.row + e.blind >= MOST_CLICKS;
        e.firm = e.row >= MOST && e.wrong;
        if long || e.tries >= FREE {
            let pause = if long { LONGEST } else { PAUSES.get((e.tries - FREE) as usize).copied().unwrap_or(LONGEST) };
            e.until = now + pause;
            let seconds = (pause / 1000) as u16;
            if prompt {
                // There is no answer to wait for.
                self.news.push(Pause { session, tries: e.tries, seconds, prompt });
            } else {
                e.news = Some((e.tries, seconds));
            }
        }
        Ok(())
    }

    /// A viewer has the PC locked again and again (`Again::take_refused`). Whoever sits there has a quarter of an hour now.
    pub fn refuse(&mut self, session: Session, now: Tick) {
        let e = self.sessions.entry(session).or_default();
        (e.until, e.firm, e.refused) = (now + LONGEST, true, true);
    }

    /// Nothing at all from a viewer may reach this session for so many seconds.
    pub fn refused(&self, session: Session, now: Tick) -> Option<u16> {
        let e = self.sessions.get(&session).filter(|e| e.refused && now < e.until)?;
        Some((e.until - now).div_ceil(1000).try_into().unwrap_or(u16::MAX))
    }

    /// Another viewer has come, or Ctrl+Alt+Del goes out. Both can close the message, and the next Enter then sends off
    /// an empty field.
    pub fn message_gone(&mut self, session: Session) {
        if let Some(e) = self.sessions.get_mut(&session) {
            (e.message, e.half) = (false, None);
        }
    }

    /// Whether Windows says that this session is locked.
    pub fn look(&mut self, session: Session, locked: Option<bool>, now: Tick) {
        let Some(e) = self.sessions.get_mut(&session) else { return };
        // Too late for an answer to that try: whoever unlocked it now, the line belongs in the log.
        if now.saturating_sub(e.since) >= ANSWER {
            self.news.extend(e.news.take().map(|n| paused(session, n)));
        }
        if locked == Some(false) && e.locked == Some(true) {
            let mut off = 1;
            if e.tries > off && e.forgiven.is_none_or(|t| now.saturating_sub(t) >= FORGET) {
                (off, e.forgiven) = (FREE, Some(now));
            }
            (e.tries, e.open, e.typed, e.moved, e.message, e.news) = (e.tries.saturating_sub(off), 0, false, false, false, None);
            (e.blind, e.half, e.clicked) = (e.blind.saturating_sub(CLICKS), None, false);
            e.until = if e.firm { e.until } else { 0 };
        }
        e.locked = locked.or(e.locked);
    }

    /// Only these sessions still have somebody signed in.
    pub fn signed_in(&mut self, there: impl Fn(Session) -> bool) {
        for (s, e) in self.sessions.iter_mut().filter(|(s, _)| !there(**s)) {
            self.news.extend(e.news.take().map(|n| paused(*s, n)));
        }
        self.sessions.retain(|s, _| there(*s));
    }

    /// Sessions with a line for the log that waits for Windows' answer. The service has to go on looking at them, also
    /// when the viewer has gone.
    pub fn waiting(&self) -> impl Iterator<Item = Session> + '_ {
        self.sessions.iter().filter(|(_, e)| e.news.is_some()).map(|(s, _)| *s)
    }

    pub fn take_news(&mut self) -> Vec<Pause> {
        std::mem::take(&mut self.news)
    }
}

/// Alt with a letter presses a button, and writes nothing. With Ctrl as well it is AltGr, which does.
fn short_way(usage: u16, modifiers: u8) -> bool {
    (0x04..=0x1D).contains(&usage) && modifiers & (MOD_ALT | MOD_CTRL) == MOD_ALT
}

impl Entry {
    /// Something that Windows can count as a wrong password. After ten minutes without one it starts from zero.
    fn next_in_row(&mut self, now: Tick) {
        if self.last.replace(now).is_none_or(|t| now.saturating_sub(t) >= ROW) {
            (self.row, self.open, self.wrong, self.blind) = (0, 0, false, 0);
        }
    }

    fn forget(&mut self, now: Tick) {
        let n = now.saturating_sub(self.since) / FORGET;
        self.tries = self.tries.saturating_sub(n.try_into().unwrap_or(u32::MAX));
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::Button;
    use super::*;

    const T: Tick = 1_000_000;
    const ENTER: Input = key(0x28);
    const CLICK: Input = Input::Click { x: 1, y: 1, button: Button::Left };

    const fn key(usage: u16) -> Input {
        Input::KeyPress { usage, modifiers: 0 }
    }

    fn line((session, tries, seconds): (Session, u32, u16)) -> Pause {
        Pause { session, tries, seconds, prompt: false }
    }

    fn locked() -> Guesses {
        let mut g = Guesses::default();
        g.input(1, Place::Lock, &Input::Pointer { x: 1, y: 1 }, T).unwrap();
        g.look(1, Some(true), T);
        g
    }

    /// One password with Enter. The pause after it, in seconds.
    fn guess(g: &mut Guesses, now: Tick) -> u16 {
        g.input(1, Place::Lock, &key(4), now).unwrap();
        g.input(1, Place::Lock, &ENTER, now).unwrap();
        g.input(1, Place::Lock, &key(4), now).err().unwrap_or(0)
    }

    #[test]
    fn the_pause_grows() {
        let mut g = locked();
        let mut now = T;
        let pauses: Vec<u16> = (0..12).map(|_| { let p = guess(&mut g, now); now += p as Tick * 1000; p }).collect();
        assert_eq!(pauses, [0, 0, 5, 10, 15, 900, 900, 900, 900, 900, 900, 900]);
        assert_eq!(g.take_news()[..2], [(1, 3, 5), (1, 4, 10)].map(line));
        assert_eq!(g.take_news(), []);
        // It ends to the millisecond, and says how long it still takes.
        let mut g = locked();
        while guess(&mut g, T) == 0 {}
        for (at, left) in [(T + 1, Err(5)), (T + 4001, Err(1)), (T + 4999, Err(1)), (T + 5000, Ok(()))] {
            assert_eq!(g.input(1, Place::Lock, &ENTER, at), left);
        }
        // Whatever could try something waits, and nothing else does.
        for i in [key(4), key(0x2B), CLICK, ENTER] {
            assert!(g.input(1, Place::Lock, &i, T).is_err());
        }
        assert_eq!(g.input(1, Place::Lock, &Input::Pointer { x: 1, y: 1 }, T), Ok(()));
        assert_eq!(g.input(1, Place::Lock, &Input::Wheel { x: 1, y: 1, dy: 1 }, T), Ok(()));
        assert_eq!(g.input(2, Place::Lock, &key(4), T), Ok(()), "another session");
    }

    /// Windows' default on a new Windows 11 PC: ten wrong ones, each within ten minutes of the one before.
    const WINDOWS: (u32, Tick) = (10, 600_000);

    #[test]
    fn windows_never_locks_the_account_for_whoever_sits_there() {
        let mut g = locked();
        let (mut now, mut last, mut count, mut most) = (T, T, 0, 0);
        for _ in 0..500 {
            count = if now - last >= WINDOWS.1 { 1 } else { count + 1 };
            last = now;
            most = most.max(count);
            now += guess(&mut g, now) as Tick * 1000;
        }
        assert_eq!(most, 6);
        assert!(most + 4 <= WINDOWS.0);
    }

    /// Whoever sits there unlocks with their own password now and then, while a Mac tries another account's.
    #[test]
    fn nor_when_somebody_else_unlocks_at_the_pc_in_between() {
        // After which of the first 12 tries they do that, every pattern. Then after none.
        for at_the_pc in 0..1u32 << 12 {
            let mut g = locked();
            let (mut now, mut last, mut count, mut own) = (T, T, 0, 0);
            for n in 0..40 {
                g.look(1, Some(true), now);
                count = if now - last >= WINDOWS.1 { 1 } else { count + 1 };
                last = now;
                // Only somebody who unlocks after each single one of the first makes it more: seven times in a row for one
                // more, and nine times for the ten that lock the account.
                assert!(count + 2 <= WINDOWS.0 || own >= 7, "{at_the_pc:b}: {count}");
                assert!(count < WINDOWS.0 || own >= 9, "{at_the_pc:b}: {count}");
                guess(&mut g, now);
                if at_the_pc >> n.min(31) & 1 == 1 {
                    g.look(1, Some(false), now + 1000);
                    own += 1;
                }
                now = g.sessions[&1].until.max(now + 2000);
            }
        }
    }

    #[test]
    fn a_connection_that_drops_all_the_time_costs_nobody_a_quarter_of_an_hour() {
        let mut g = locked();
        for n in 0..50 {
            let now = T + n * 60_000;
            g.look(1, Some(true), now);
            guess(&mut g, now);
            g.look(1, Some(false), now + 1000);
            assert_eq!(g.input(1, Place::Lock, &key(4), now + 1000), Ok(()), "{n}");
        }
        // A wrong one after so many does. And with wrong ones among eight, the pause stays, whoever unlocks.
        let now = T + 50 * 60_000;
        g.look(1, Some(true), now);
        assert_eq!(guess(&mut g, now), 900);
        let mut now = now + LONGEST;
        for n in 1..=MOST {
            g.look(1, Some(true), now);
            let pause = guess(&mut g, now);
            assert_eq!(pause == 900, n == MOST, "{n}");
            if n % 2 == 0 {
                g.look(1, Some(false), now + 1000);
            }
            now += if n == MOST { 0 } else { Tick::from(pause) * 1000 };
        }
        assert_eq!(g.input(1, Place::Lock, &key(4), now + 1000), Err(899));
        assert_eq!(g.input(1, Place::Lock, &key(4), now + LONGEST), Ok(()));
    }

    #[test]
    fn what_counts_as_a_try() {
        let tries = |inputs: &[Input]| {
            let mut g = locked();
            inputs.iter().for_each(|i| _ = g.input(1, Place::Lock, i, T));
            g.sessions[&1].tries
        };
        let alt = Input::KeyPress { usage: 5, modifiers: MOD_ALT };
        for (what, inputs, n) in [
            ("Enter", vec![key(4), ENTER], 1),
            ("the other Enter", vec![key(4), key(0x58)], 1),
            ("digits from the block", vec![key(0x59), ENTER], 1),
            ("a click on the arrow", vec![key(4), CLICK], 1),
            ("Space on the arrow", vec![key(4), key(0x2B), key(0x2C)], 1),
            ("a short way to it", vec![key(4), alt, key(0x2C)], 1),
            ("Space in the password", vec![key(4), key(0x2C), key(4), ENTER], 1),
            ("Enter after a Space only", vec![key(0x2C), ENTER], 1),
            ("the message in between", vec![key(4), ENTER, ENTER, key(4), ENTER], 2),
            ("an empty field", vec![ENTER], 1),
            ("again and again, with the message in between", vec![ENTER; 4], 2),
            ("Space on the arrow of an empty one", vec![key(0x2B), key(0x2C)], 1),
            ("Enter when the message is closed already", vec![key(4), ENTER, CLICK, ENTER], 2),
            ("clicks without a letter", vec![CLICK, CLICK, CLICK, key(0x29), CLICK], 0),
        ] {
            assert_eq!(tries(&inputs), n, "{what}");
        }
        // The message is gone by itself. And nobody has looked yet.
        let mut g = Guesses::default();
        [T, T, T + 1, T + 1 + MESSAGE].iter().for_each(|at| g.input(1, Place::Lock, &ENTER, *at).unwrap());
        assert_eq!(g.sessions[&1].tries, 3);
        // Closing the message costs nothing, also after a pause.
        let mut g = locked();
        let mut now = T;
        for n in 1..=5 {
            [key(4), ENTER].iter().for_each(|i| g.input(1, Place::Lock, i, now).unwrap());
            now = g.sessions[&1].until.max(now) + 2000;
            g.input(1, Place::Lock, &ENTER, now).unwrap();
            assert_eq!(g.sessions[&1].tries, n);
        }
        // At a prompt.
        let mut g = Guesses::default();
        g.input(1, Place::Lock, &Input::Pointer { x: 1, y: 1 }, T).unwrap();
        g.look(1, Some(false), T);
        [ENTER, key(0x2B), key(0x2C), ENTER, ENTER].iter().for_each(|i| g.input(1, Place::Lock, i, T).unwrap());
        assert_eq!(g.sessions[&1].tries, 0);
    }

    const SPACE: Input = key(0x2C);

    /// The lock screen of Server 2025, for one account: what it does with an input, and how often Windows says no.
    #[derive(Default)]
    struct LockScreen {
        message: bool,
        /// The keys go to the arrow, not to the field.
        arrow: bool,
        wrong: u32,
    }

    impl LockScreen {
        /// `hits`: a click is on the arrow, or on the button that closes the message.
        fn gets(&mut self, i: &Input, hits: bool) {
            let presses = match *i {
                Input::Click { .. } => hits,
                Input::KeyPress { usage: 0x28, .. } => true,
                Input::KeyPress { usage: 0x2C, .. } => self.arrow || self.message,
                Input::KeyPress { usage: 0x2B, .. } => { self.arrow = !self.arrow; false }
                _ => false,
            };
            if !presses {
                return;
            }
            if std::mem::take(&mut self.message) {
                self.arrow = false;
                return;
            }
            self.arrow |= matches!(i, Input::Click { .. });
            (self.message, self.wrong) = (true, self.wrong + 1);
        }
    }

    /// Whatever a Mac sends, and however fast: Windows never counts ten in a row for an account, also not if the PC is
    /// unlocked with another one's password once.
    #[test]
    fn no_clicks_and_keys_lock_the_account() {
        let mut x = 12345u32;
        let mut any = |n: u32| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x % n };
        let (mut paused, mut most) = (0, (false, 0));
        for round in 0..6000 {
            let (mut g, mut w, mut now, mut last) = (locked(), LockScreen::default(), T, T);
            let all = [ENTER, CLICK, SPACE, key(0x2B), key(4), key(0x29)];
            // Some rounds have only a few kinds of input: only clicks, only clicks and Space.
            let some: Vec<&Input> = all.iter().filter(|_| any(2) == 0).collect();
            let unlock = if round % 2 == 0 { u32::MAX } else { any(30) };
            for n in 0..if some.is_empty() { 0 } else { 200 } {
                if n == unlock {
                    g.look(1, Some(false), now);
                    g.look(1, Some(true), now);
                    w.message = false;
                }
                let i = some[any(some.len() as u32) as usize];
                let hits = round % 3 == 0 || any(3) == 0;
                if g.input(1, Place::Lock, i, now).is_err() {
                    paused += 1;
                    now = g.sessions[&1].until;
                    continue;
                }
                let before = w.wrong;
                w.gets(i, hits);
                if w.wrong > before {
                    w.wrong = if now - last >= WINDOWS.1 { 1 } else { w.wrong };
                    last = now;
                    most = most.max((unlock < n, w.wrong));
                    assert!(w.wrong <= MOST + u32::from(unlock <= n), "{some:?}");
                }
                now += [0, 50, 3000, 25_000][any(4) as usize];
                // After about 30 seconds the message goes by itself.
                w.message &= now - last < 30_000;
            }
        }
        assert!(paused > 1000 && most == (true, MOST + 1), "{paused} {most:?}");
    }

    #[test]
    fn clicking_around_costs_nothing() {
        // Ten clicks before the right password: with a slip before it, or with two spaces in it.
        for typed in [vec![key(4), ENTER, ENTER, key(4), ENTER], vec![key(4), SPACE, key(4), SPACE, key(4), ENTER]] {
            let mut g = locked();
            (0..10).for_each(|n| assert_eq!(g.input(1, Place::Lock, &CLICK, T + n * 500), Ok(()), "{n}"));
            typed.iter().for_each(|i| assert_eq!(g.input(1, Place::Lock, i, T + 10_000), Ok(()), "{typed:?}"));
            g.look(1, Some(false), T + 11_000);
            assert_eq!(g.take_news(), []);
        }
        // Four of them before each password, on a connection that drops every minute.
        let mut g = locked();
        for n in 0..50 {
            let now = T + n * 60_000;
            g.look(1, Some(true), now);
            (0..4).for_each(|_| assert_eq!(g.input(1, Place::Lock, &CLICK, now), Ok(()), "{n}"));
            assert_eq!(g.input(1, Place::Lock, &key(4), now), Ok(()), "{n}");
            g.input(1, Place::Lock, &ENTER, now).unwrap();
            g.look(1, Some(false), now + 1000);
        }
        // At a prompt nobody counts them.
        let mut g = locked();
        g.look(1, Some(false), T);
        (0..100).for_each(|_| assert_eq!(g.input(1, Place::Lock, &CLICK, T), Ok(())));
    }

    #[test]
    fn too_many_clicks_have_a_pause_that_ends() {
        let clicks = || {
            let mut g = locked();
            let n = (0..).take_while(|_| g.input(1, Place::Lock, &CLICK, T).is_ok()).count();
            assert_eq!((n, g.input(1, Place::Lock, &key(4), T)), (13, Err(900)), "keys wait as well");
            assert_eq!((g.take_news(), g.take_news()), (vec![line((1, 0, 900))], vec![]));
            g
        };
        let mut g = clicks();
        assert_eq!((g.input(1, Place::Lock, &key(4), T + LONGEST), g.input(1, Place::Lock, &CLICK, T + LONGEST)), (Ok(()), Ok(())));
        // Somebody unlocks at the PC.
        let mut g = clicks();
        g.look(1, Some(false), T);
        g.look(1, Some(true), T);
        assert_eq!(g.input(1, Place::Lock, &key(4), T), Ok(()));
        // Another connection doesn't help.
        let mut g = clicks();
        g.message_gone(1);
        assert_eq!(g.input(1, Place::Lock, &CLICK, T), Err(900));
    }

    #[test]
    fn an_unlock_ends_the_pause() {
        let mut g = locked();
        while guess(&mut g, T) == 0 {}
        g.look(1, None, T);
        g.look(1, Some(true), T);
        assert!(g.input(1, Place::Lock, &key(4), T).is_err());
        g.look(1, Some(false), T);
        assert_eq!(g.sessions[&1].tries, 0);
        assert_eq!(guess(&mut g, T), 0);
        // Not once a look, only when it was locked before.
        g.look(1, Some(false), T + FORGET);
        assert_eq!(g.sessions[&1].tries, 1);
    }

    #[test]
    fn the_own_password_in_between_doesnt_help_with_another_account() {
        // Wrong ones for another account and then the own one, again and again. The time that 40 wrong ones take.
        for wrong in 1..=4 {
            let mut g = locked();
            let mut now = T;
            let (mut last, mut count) = (T, 0);
            for n in 0..40 {
                g.look(1, Some(true), now);
                // Nor does it lock the other account.
                count = if now - last >= WINDOWS.1 { 1 } else { count + 1 };
                assert!(count + 2 <= WINDOWS.0, "{wrong}: {count}");
                last = now;
                now += guess(&mut g, now) as Tick * 1000;
                if n % wrong == wrong - 1 {
                    guess(&mut g, now);
                    g.look(1, Some(false), now);
                    now = now.max(g.sessions[&1].until);
                }
            }
            assert!(now - T > 3 * 3_600_000, "{wrong}: {} min", (now - T) / 60_000);
        }
        // Two slips and the right one, once an hour, don't cost anything.
        let mut g = locked();
        for hour in 0..50 {
            let now = T + hour * 3_600_000;
            g.look(1, Some(true), now);
            assert_eq!((guess(&mut g, now), guess(&mut g, now)), (0, 0), "{hour}");
            guess(&mut g, now);
            g.look(1, Some(false), now);
        }
    }

    /// Windows can take its time with the right one, for example while it asks a server.
    #[test]
    fn a_right_password_isnt_reported_as_a_wrong_one() {
        for slow in [0, 4_000, 6_000, ANSWER - 1] {
            let mut g = locked();
            for _ in 0..2 {
                guess(&mut g, T);
            }
            g.input(1, Place::Lock, &key(4), T).unwrap();
            g.input(1, Place::Lock, &ENTER, T).unwrap();
            for at in (0..slow).step_by(250) {
                g.look(1, Some(true), T + at);
                assert_eq!(g.take_news(), [], "{slow}: after {at}");
            }
            g.look(1, Some(false), T + slow);
            assert_eq!((g.take_news(), g.sessions[&1].tries), (vec![], 0), "{slow}");
            g.look(1, Some(true), T + slow + 1);
            g.look(1, Some(true), T + slow + 2 * ANSWER);
            assert_eq!((g.take_news(), guess(&mut g, T + slow + 2 * ANSWER)), (vec![], 0), "{slow}: the next time");
        }
        // A wrong one is, at the next input or when the time is up. Once.
        for asks in [true, false] {
            let mut g = locked();
            for _ in 0..2 {
                guess(&mut g, T);
            }
            g.input(1, Place::Lock, &key(4), T).unwrap();
            g.input(1, Place::Lock, &ENTER, T).unwrap();
            assert_eq!(g.take_news(), []);
            if asks {
                assert!(g.input(1, Place::Lock, &key(4), T + 1).is_err());
            } else {
                g.look(1, Some(true), T + ANSWER);
            }
            assert_eq!(g.take_news(), [line((1, 3, 5))], "{asks}");
            g.look(1, Some(true), T + 2 * ANSWER);
            assert_eq!(g.take_news(), [], "{asks}");
        }
    }

    #[test]
    fn no_line_is_lost() {
        let third = || {
            let mut g = locked();
            for _ in 0..2 {
                guess(&mut g, T);
            }
            g.input(1, Place::Lock, &key(4), T).unwrap();
            g.input(1, Place::Lock, &ENTER, T).unwrap();
            assert_eq!(g.waiting().collect::<Vec<_>>(), [1]);
            g
        };
        // Signed out, or the service stops.
        let mut g = third();
        g.signed_in(|_| false);
        assert_eq!((g.take_news(), g.waiting().count()), (vec![line((1, 3, 5))], 0));
        // Nobody looked for a while, for example because the PC slept, and then somebody else has unlocked it.
        let mut g = third();
        g.look(1, Some(false), T + ANSWER);
        assert_eq!((g.take_news(), g.waiting().count()), (vec![line((1, 3, 5))], 0));
        // At a prompt nothing is locked, and nothing says that the password was right.
        let mut g = third();
        g.look(1, Some(false), T);
        g.input(1, Place::Lock, &key(4), T).unwrap();
        for _ in 0..FREE {
            g.input(1, Place::Lock, &key(4), T).ok();
            g.input(1, Place::Lock, &ENTER, T).ok();
        }
        g.take_news();
        g.look(1, Some(false), T + ANSWER);
        assert_eq!((g.take_news().len(), g.waiting().count()), (1, 0));
    }

    #[test]
    fn time_forgets_and_sessions_end() {
        let mut g = locked();
        while guess(&mut g, T) == 0 {}
        assert_eq!(guess(&mut g, T + 5000), 10);
        // Two are forgotten, and this one comes on top.
        assert_eq!(guess(&mut g, T + 5000 + 2 * FORGET), 5);
        assert_eq!(guess(&mut g, T + 100 * FORGET), 0);
        assert_eq!(g.sessions[&1].tries, 1);
        g.signed_in(|s| s != 1);
        assert!(g.sessions.is_empty());
    }

    const YES: Input = Input::KeyPress { usage: 0x1C, modifiers: MOD_ALT };

    #[test]
    fn yes_and_no_at_a_prompt_are_never_tries() {
        // In front of a new session, and also if Windows doesn't say that it is open, or says so too late.
        for seen in [None, Some(None), Some(Some(true)), Some(Some(false))] {
            let mut g = Guesses::default();
            g.input(1, Place::Lock, &Input::Pointer { x: 1, y: 1 }, T).unwrap();
            seen.into_iter().for_each(|locked| g.look(1, locked, T));
            for pid in 0..60 {
                let answer: &[Input] = match pid % 6 {
                    0 => &[CLICK],
                    1 => &[ENTER],
                    2 => &[YES],
                    3 => &[key(0x50), ENTER],
                    4 => &[key(0x2B), SPACE],
                    // The details first, and then no.
                    _ => &[CLICK, CLICK, SPACE],
                };
                answer.iter().for_each(|i| assert_eq!(g.input(1, Place::Prompt(pid), i, T), Ok(()), "{seen:?} {pid}"));
            }
            assert_eq!((g.sessions[&1].tries, g.sessions[&1].blind, g.take_news()), (0, 0, vec![]), "{seen:?}");
        }
    }

    #[test]
    fn passwords_at_prompts_count_together_with_those_at_the_lock_screen() {
        let try_it = |g: &mut Guesses, place, now| {
            g.input(1, place, &key(4), now).unwrap();
            g.input(1, place, &ENTER, now).unwrap();
        };
        // The same prompt again and again, or a new one for each.
        for new in [false, true] {
            let (mut g, mut now) = (Guesses::default(), T);
            let pauses: Vec<Tick> = (0..8).map(|n| {
                try_it(&mut g, Place::Prompt(if new { n } else { 7 }), now);
                let pause = g.sessions[&1].until.saturating_sub(now) / 1000;
                now += pause * 1000;
                pause
            }).collect();
            assert_eq!(pauses, [0, 0, 5, 10, 15, 900, 900, 900]);
            assert_eq!(g.take_news()[0], Pause { prompt: true, ..line((1, 3, 5)) }, "at once: nothing will say that it was right");
            assert_eq!(g.waiting().count(), 0);
        }
        // Somebody goes from the lock screen to a prompt. An unlock takes off no more than it does there.
        let mut g = locked();
        guess(&mut g, T);
        g.look(1, Some(false), T);
        assert_eq!(g.sessions[&1].tries, 0);
        for pid in 1..=3 {
            try_it(&mut g, Place::Prompt(pid), T);
        }
        assert_eq!(g.input(1, Place::Lock, &key(4), T), Err(5), "the lock screen waits as well");
        // The one with a click on Yes, and with letters by AltGr or from the clipboard.
        for (what, typed) in [("a letter", key(4)), ("AltGr", Input::KeyPress { usage: 4, modifiers: MOD_ALT | MOD_CTRL }), ("Ctrl+V", Input::KeyPress { usage: 0x19, modifiers: MOD_CTRL }), ("a digit by its number", Input::KeyPress { usage: 0x5C, modifiers: MOD_ALT })] {
            let mut g = Guesses::default();
            [typed, CLICK].iter().for_each(|i| g.input(1, Place::Prompt(1), i, T).unwrap());
            assert_eq!(g.sessions[&1].tries, 1, "{what}");
        }
    }

    /// Letters that were typed at one prompt aren't in the field of the next, and not on the lock screen.
    #[test]
    fn what_was_typed_goes_with_its_prompt() {
        for next in [Place::Prompt(2), Place::Lock] {
            let mut g = Guesses::default();
            g.look(1, Some(false), T);
            [key(4), key(0x29)].iter().for_each(|i| g.input(1, Place::Prompt(1), i, T).unwrap());
            g.input(1, next, &CLICK, T).unwrap();
            assert_eq!(g.sessions[&1].tries, 0, "{next:?}");
        }
        // The same prompt with another number is the same field.
        let mut g = Guesses::default();
        [key(4), Input::Pointer { x: 1, y: 1 }, CLICK].iter().for_each(|i| g.input(1, Place::Prompt(1), i, T).unwrap());
        assert_eq!(g.sessions[&1].tries, 1);
    }
}

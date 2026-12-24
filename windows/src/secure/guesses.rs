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
/// If the PC is still locked after so long, Windows has said no. Until then the event log doesn't count a try as a wrong
/// one, unless the next input shows it earlier. In ms.
const ANSWER: Tick = 30_000;
/// The message about a wrong password goes by itself when the clock comes back, after about 30 seconds. In ms.
const MESSAGE: Tick = 20_000;
/// One try is forgotten in this time. In ms.
const FORGET: Tick = LONGEST;

#[derive(Debug, Default)]
struct Entry {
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
    /// An unlock doesn't end this pause. Otherwise it does: nobody has to wait after the right password.
    firm: bool,
    /// When an unlock last took off more than its own try.
    forgiven: Option<Tick>,
    locked: Option<bool>,
    /// For the event log: tries, and the pause in seconds.
    news: Option<(u32, u16)>,
}

#[derive(Debug, Default)]
pub struct Guesses {
    sessions: BTreeMap<Session, Entry>,
    news: Vec<(Session, u32, u16)>,
}

impl Guesses {
    /// Input from a viewer that would go to the helper. `Err`: not before so many seconds.
    pub fn input(&mut self, session: Session, input: &Input, now: Tick) -> Result<(), u16> {
        let e = self.sessions.entry(session).or_default();
        // Neither can try anything.
        if matches!(input, Input::Pointer { .. } | Input::Wheel { .. }) {
            return Ok(());
        }
        self.news.extend(e.news.take().map(|(n, pause)| (session, n, pause)));
        if now < e.until {
            return Err((e.until - now).div_ceil(1000).try_into().unwrap_or(u16::MAX));
        }
        let message = std::mem::take(&mut e.message) && now.saturating_sub(e.since) < MESSAGE;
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
        if !sent {
            e.typed |= matches!(input, Input::KeyPress { usage, .. } if !matches!(usage, 0x29..=0x2B | 0x3A..=0x52));
            return Ok(());
        }
        // The lock screen sends off an empty field too, and Windows counts it as a wrong password. A click can be anywhere,
        // and at a prompt Enter is the answer to a question. As long as nobody has looked, it can be the lock screen.
        let empty = !message && e.locked != Some(false) && !matches!(input, Input::Click { .. });
        if !std::mem::take(&mut e.typed) && !empty {
            return Ok(());
        }
        (e.moved, e.message) = (false, true);
        e.forget(now);
        e.tries = e.tries.saturating_add(1);
        e.since = now;
        if e.last.replace(now).is_none_or(|t| now.saturating_sub(t) >= ROW) {
            (e.row, e.open, e.wrong) = (0, 0, false);
        }
        // Another one is only needed because the one before didn't unlock.
        e.wrong |= e.open > 0;
        (e.row, e.open) = (e.row.saturating_add(1), e.open.saturating_add(1));
        let long = e.row >= MOST;
        e.firm = long && e.wrong;
        if long || e.tries >= FREE {
            let pause = if long { LONGEST } else { PAUSES.get((e.tries - FREE) as usize).copied().unwrap_or(LONGEST) };
            e.until = now + pause;
            e.news = Some((e.tries, (pause / 1000) as u16));
        }
        Ok(())
    }

    /// Another viewer has come, or Ctrl+Alt+Del goes out. Both can close the message, and the next Enter then sends off
    /// an empty field.
    pub fn message_gone(&mut self, session: Session) {
        if let Some(e) = self.sessions.get_mut(&session) {
            e.message = false;
        }
    }

    /// Whether Windows says that this session is locked.
    pub fn look(&mut self, session: Session, locked: Option<bool>, now: Tick) {
        let Some(e) = self.sessions.get_mut(&session) else { return };
        // Too late for an answer to that try: whoever unlocked it now, the line belongs in the log.
        if now.saturating_sub(e.since) >= ANSWER {
            self.news.extend(e.news.take().map(|(n, pause)| (session, n, pause)));
        }
        if locked == Some(false) && e.locked == Some(true) {
            let mut off = 1;
            if e.tries > off && e.forgiven.is_none_or(|t| now.saturating_sub(t) >= FORGET) {
                (off, e.forgiven) = (FREE, Some(now));
            }
            (e.tries, e.open, e.typed, e.moved, e.message, e.news) = (e.tries.saturating_sub(off), 0, false, false, false, None);
            e.until = if e.firm { e.until } else { 0 };
        }
        e.locked = locked.or(e.locked);
    }

    /// Only these sessions still have somebody signed in.
    pub fn signed_in(&mut self, there: impl Fn(Session) -> bool) {
        for (s, e) in self.sessions.iter_mut().filter(|(s, _)| !there(**s)) {
            self.news.extend(e.news.take().map(|(n, pause)| (*s, n, pause)));
        }
        self.sessions.retain(|s, _| there(*s));
    }

    /// Sessions with a line for the log that waits for Windows' answer. The service has to go on looking at them, also
    /// when the viewer has gone.
    pub fn waiting(&self) -> impl Iterator<Item = Session> + '_ {
        self.sessions.iter().filter(|(_, e)| e.news.is_some()).map(|(s, _)| *s)
    }

    /// Session, tries, and the pause in seconds.
    pub fn take_news(&mut self) -> Vec<(Session, u32, u16)> {
        std::mem::take(&mut self.news)
    }
}

impl Entry {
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

    fn locked() -> Guesses {
        let mut g = Guesses::default();
        g.input(1, &Input::Pointer { x: 1, y: 1 }, T).unwrap();
        g.look(1, Some(true), T);
        g
    }

    /// One password with Enter. The pause after it, in seconds.
    fn guess(g: &mut Guesses, now: Tick) -> u16 {
        g.input(1, &key(4), now).unwrap();
        g.input(1, &ENTER, now).unwrap();
        g.input(1, &key(4), now).err().unwrap_or(0)
    }

    #[test]
    fn the_pause_grows() {
        let mut g = locked();
        let mut now = T;
        let pauses: Vec<u16> = (0..12).map(|_| { let p = guess(&mut g, now); now += p as Tick * 1000; p }).collect();
        assert_eq!(pauses, [0, 0, 5, 10, 15, 900, 900, 900, 900, 900, 900, 900]);
        assert_eq!(g.take_news()[..2], [(1, 3, 5), (1, 4, 10)]);
        assert_eq!(g.take_news(), []);
        // It ends to the millisecond, and says how long it still takes.
        let mut g = locked();
        while guess(&mut g, T) == 0 {}
        for (at, left) in [(T + 1, Err(5)), (T + 4001, Err(1)), (T + 4999, Err(1)), (T + 5000, Ok(()))] {
            assert_eq!(g.input(1, &ENTER, at), left);
        }
        // Whatever could try something waits, and nothing else does.
        for i in [key(4), key(0x2B), CLICK, ENTER] {
            assert!(g.input(1, &i, T).is_err());
        }
        assert_eq!(g.input(1, &Input::Pointer { x: 1, y: 1 }, T), Ok(()));
        assert_eq!(g.input(1, &Input::Wheel { x: 1, y: 1, dy: 1 }, T), Ok(()));
        assert_eq!(g.input(2, &key(4), T), Ok(()), "another session");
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
            assert_eq!(g.input(1, &key(4), now + 1000), Ok(()), "{n}");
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
        assert_eq!(g.input(1, &key(4), now + 1000), Err(899));
        assert_eq!(g.input(1, &key(4), now + LONGEST), Ok(()));
    }

    #[test]
    fn what_counts_as_a_try() {
        let tries = |inputs: &[Input]| {
            let mut g = locked();
            inputs.iter().for_each(|i| _ = g.input(1, i, T));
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
        [T, T, T + 1, T + 1 + MESSAGE].iter().for_each(|at| g.input(1, &ENTER, *at).unwrap());
        assert_eq!(g.sessions[&1].tries, 3);
        // Closing the message costs nothing, also after a pause.
        let mut g = locked();
        let mut now = T;
        for n in 1..=5 {
            [key(4), ENTER].iter().for_each(|i| g.input(1, i, now).unwrap());
            now = g.sessions[&1].until.max(now) + 2000;
            g.input(1, &ENTER, now).unwrap();
            assert_eq!(g.sessions[&1].tries, n);
        }
        // At a prompt.
        let mut g = Guesses::default();
        g.input(1, &Input::Pointer { x: 1, y: 1 }, T).unwrap();
        g.look(1, Some(false), T);
        [ENTER, key(0x2B), key(0x2C), ENTER, ENTER].iter().for_each(|i| g.input(1, i, T).unwrap());
        assert_eq!(g.sessions[&1].tries, 0);
    }

    #[test]
    fn an_unlock_ends_the_pause() {
        let mut g = locked();
        while guess(&mut g, T) == 0 {}
        g.look(1, None, T);
        g.look(1, Some(true), T);
        assert!(g.input(1, &key(4), T).is_err());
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
            g.input(1, &key(4), T).unwrap();
            g.input(1, &ENTER, T).unwrap();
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
            g.input(1, &key(4), T).unwrap();
            g.input(1, &ENTER, T).unwrap();
            assert_eq!(g.take_news(), []);
            if asks {
                assert!(g.input(1, &key(4), T + 1).is_err());
            } else {
                g.look(1, Some(true), T + ANSWER);
            }
            assert_eq!(g.take_news(), [(1, 3, 5)], "{asks}");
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
            g.input(1, &key(4), T).unwrap();
            g.input(1, &ENTER, T).unwrap();
            assert_eq!(g.waiting().collect::<Vec<_>>(), [1]);
            g
        };
        // Signed out, or the service stops.
        let mut g = third();
        g.signed_in(|_| false);
        assert_eq!((g.take_news(), g.waiting().count()), (vec![(1, 3, 5)], 0));
        // Nobody looked for a while, for example because the PC slept, and then somebody else has unlocked it.
        let mut g = third();
        g.look(1, Some(false), T + ANSWER);
        assert_eq!((g.take_news(), g.waiting().count()), (vec![(1, 3, 5)], 0));
        // At a prompt nothing is locked, and nothing says that the password was right.
        let mut g = third();
        g.look(1, Some(false), T);
        g.input(1, &key(4), T).unwrap();
        for _ in 0..FREE {
            g.input(1, &key(4), T).ok();
            g.input(1, &ENTER, T).ok();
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
}

//! Slows down whoever tries passwords from away (docs/design/SECURE_DESKTOP.md, "Guessing"). Only input from a viewer
//! waits; the PC's own keyboard and mouse never do. Without Windows calls.

use super::broker::Session;
use super::pipe_b::Tick;
use super::wire::{Button, Input, MOD_ALT, MOD_ALTGR, MOD_CTRL, MOD_SHIFT};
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
/// So many of them an unlock takes off again. Who clicks around a little each time never gets a pause. All of them would be too
/// many: clicks on another account's arrow, an unlock, and the same again. If there were more, the unlock takes off no more than
/// this together with its own try, and none at all once a password was wrong for certain.
const CLICKS: u32 = 2;
/// If the PC is still locked after so long, Windows has said no. Until then the event log doesn't count a try as a wrong
/// one, unless the next input shows it earlier. In ms.
const ANSWER: Tick = 30_000;
/// The message about a wrong password goes by itself when the clock comes back, after about 30 seconds. In ms.
const MESSAGE: Tick = 20_000;
const F10: u16 = 0x43;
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
    /// There was a click since the last unlock, or this prompt was answered in vain. So Space can press a button.
    clicked: bool,
    /// What can have been an empty password at a prompt, in the same row: Windows counts that as a wrong one. No unlock takes any
    /// of them off: it says nothing about the administrator's account that a prompt asks for.
    prompt_blind: u32,
    /// Something was sent off with a key at this prompt. One that asks only for yes or no has gone after that.
    prompt_submitted: bool,
    /// F10 can show the letters of a prompt's buttons. Then the next one presses its button, without Alt.
    letters: bool,
    /// The last prompt that got anything. The lock screen can have been in front of it since.
    last_prompt: Option<u32>,
    /// Something in this row went to a prompt. From then on no unlock makes the row shorter (`full`), or ends its pause.
    prompts: bool,
    /// All that `blind` ever had in this row, also what an unlock took off.
    clicks: u32,
    /// An unlock in this row took off so many more than `CLICKS`, with its own try among them: a few clicks and then the password.
    /// So the next clicks have their pause that much sooner, or one unlock would be enough for ten.
    over: u32,
    /// For the event log: tries, and the pause in seconds. Only for a pause that an unlock still ends: it can say that the last
    /// one was right.
    news: Option<(u32, u16)>,
}

/// A pause, for the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    pub session: Session,
    /// 0: nothing was typed. Clicks on the lock screen, or answers to prompts.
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
    /// Nobody can see here whether a prompt asks for a password or only for yes or no, and Windows counts an empty password as a
    /// wrong one. So yes and no bring no short pause, but there are only so many of them in a row (`Entry::full`). A second answer
    /// by a key to the same prompt is a try: one that asks for yes or no would have gone. And nothing says that a password was
    /// right there: a prompt also goes when somebody says no, and by itself after a while. So each one counts, right ones too.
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
            if let Place::Prompt(pid) = place {
                // One that comes back from behind the lock screen has the keys where they were.
                e.clicked = e.last_prompt == Some(pid);
                (e.prompt_submitted, e.letters) = (e.prompt_submitted && e.clicked, e.letters && e.clicked);
                e.last_prompt = Some(pid);
            }
        }
        let prompt = place != Place::Lock;
        // An empty field, and a click that hits nobody knows what, matter only on the lock screen. As long as nobody has looked,
        // it can be that.
        let open = prompt || e.locked == Some(false);
        let message = std::mem::take(&mut e.message) && now.saturating_sub(e.since) < MESSAGE;
        let half = e.half.is_some_and(|t| now.saturating_sub(t) < MESSAGE);
        if opens_menu(input) {
            // Its *Paste* writes into the field, by a click or a key that looks like any other.
            (e.typed, e.moved) = (true, true);
            return Ok(());
        }
        let click = matches!(input, Input::Click { .. });
        let sent = match *input {
            Input::KeyPress { usage: 0x28 | 0x58, .. } | Input::Click { .. } => true,
            // With Ctrl it can press a button too. With Alt it opens the menu of the window, and then the keys are there.
            // AltGr goes out as both.
            Input::KeyPress { usage: 0x2C, modifiers } => {
                let presses = e.moved || prompt && e.clicked && !e.typed;
                e.moved |= modifiers & (MOD_ALT | MOD_CTRL | MOD_ALTGR) != 0;
                presses
            }
            Input::KeyPress { usage, modifiers } if prompt && (short_way(usage, modifiers) || writes(usage) && std::mem::take(&mut e.letters)) => true,
            // What can lead to a button. Not left and right: they move in the password. Nor a letter with AltGr.
            Input::KeyPress { usage, modifiers } => {
                e.moved |= matches!(usage, 0x2B | 0x3A..=0x45 | 0x51 | 0x52) || modifiers & (MOD_ALT | MOD_CTRL) != 0 || modifiers & MOD_ALTGR != 0 && !writes(usage);
                e.letters |= usage == F10;
                false
            }
            _ => false,
        };
        let space = matches!(input, Input::KeyPress { usage: 0x2C, .. });
        // At a prompt this one can be in the password or press a button, and nobody here sees which.
        let either = prompt && space && !sent && e.clicked;
        // After a prompt was answered in vain, the keys can go to a button too.
        e.clicked |= click || prompt && sent;
        if either || prompt && sent && !e.typed && (click || !e.prompt_submitted) {
            e.typed |= either;
            e.moved &= !sent;
            e.prompt_submitted |= sent && !click;
            e.next_in_row(now);
            e.prompts = true;
            e.prompt_blind = e.prompt_blind.saturating_add(1);
            if e.full() {
                (e.until, e.firm) = (now + LONGEST, true);
                e.pause_news(&mut self.news, session, 0, LONGEST);
            }
            return Ok(());
        }
        if (click && !e.typed || space && !sent && e.clicked) && !open {
            e.typed |= space;
            if message || half {
                e.half = None;
                return Ok(());
            }
            e.half = Some(now);
            e.next_in_row(now);
            (e.blind, e.clicks) = (e.blind.saturating_add(1), e.clicks.saturating_add(1));
            // Tries that were all followed by an unlock are somebody's whose connection drops: they don't lose their clicks.
            if e.blind + e.prompt_blind + e.over + if e.wrong { e.row } else { e.open } >= MOST_CLICKS || e.prompts && e.full() {
                // After a wrong password, an unlock says nothing about these either.
                (e.until, e.firm) = (now + LONGEST, e.prompts || e.wrong);
                e.pause_news(&mut self.news, session, 0, LONGEST);
            }
            return Ok(());
        }
        if !sent {
            // It may close the message, on one Windows or another.
            e.half = e.half.filter(|_| !matches!(input, Input::KeyPress { usage: 0x29, .. }));
            e.typed |= matches!(*input, Input::KeyPress { usage, .. } if !matches!(usage, 0x29..=0x2B | 0x3A..=0x52));
            return Ok(());
        }
        // The lock screen sends off an empty field too, and Windows counts it as a wrong password. A click can be anywhere. At a
        // prompt, what comes as far as this is a try.
        let empty = prompt || !message && !open && !click;
        if !std::mem::take(&mut e.typed) && !empty {
            return Ok(());
        }
        (e.moved, e.message, e.half) = (false, true, None);
        e.prompt_submitted |= prompt;
        e.forget(now);
        e.tries = e.tries.saturating_add(1);
        e.since = now;
        e.next_in_row(now);
        // Another one is only needed because the one before didn't unlock. And no unlock says that one at a prompt was right.
        e.wrong |= e.open > 0 || prompt;
        e.prompts |= prompt;
        (e.row, e.open) = (e.row.saturating_add(1), e.open.saturating_add(1));
        let long = e.full();
        e.firm = long && (e.prompts || e.wrong && e.row + e.blind >= MOST);
        if long || e.tries >= FREE {
            let pause = if long { LONGEST } else { PAUSES.get((e.tries - FREE) as usize).copied().unwrap_or(LONGEST) };
            e.until = now + pause;
            e.pause_news(&mut self.news, session, e.tries, pause);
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
            // Their own try and these are together no more than `CLICKS`, unless there were only a few.
            let clicks = if e.wrong { 0 } else if e.blind > CLICKS { CLICKS.saturating_sub(e.open) } else { CLICKS };
            if !e.wrong {
                e.over = e.over.max((e.blind.min(clicks) + e.open).saturating_sub(CLICKS));
            }
            let mut off = 1;
            if e.tries > off && e.forgiven.is_none_or(|t| now.saturating_sub(t) >= FORGET) {
                (off, e.forgiven) = (FREE, Some(now));
            }
            (e.tries, e.open, e.message, e.news) = (e.tries.saturating_sub(off), 0, false, None);
            (e.blind, e.half) = (e.blind.saturating_sub(clicks), None);
            // The lock screen's field and buttons have gone. Those of a prompt behind it haven't.
            if e.place == Place::Lock {
                (e.typed, e.moved, e.clicked) = (false, false, false);
            }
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

/// Alt with a letter presses a button, and writes nothing. With Ctrl as well it is AltGr, which does. The right Alt key alone is
/// AltGr too: `hands` presses Ctrl with it, for keyboards where it would be Alt. Not with the digits of the keypad: those write a
/// letter by its number.
fn short_way(usage: u16, modifiers: u8) -> bool {
    writes(usage) && modifiers & (MOD_ALT | MOD_CTRL) == MOD_ALT
}

/// The keys that have a letter on one keyboard or another: in Russian also those beside Enter. Without Space and the keypad.
fn writes(usage: u16) -> bool {
    matches!(usage, 0x04..=0x27 | 0x2D..=0x38 | 0x64 | 0x87 | 0x89)
}

/// The menu of a field, by the right mouse button or Shift+F10. By itself it sends nothing off.
fn opens_menu(input: &Input) -> bool {
    match *input {
        Input::Click { button, .. } => button == Button::Right,
        Input::KeyPress { usage: F10, modifiers } => modifiers & MOD_SHIFT != 0,
        _ => false,
    }
}

impl Entry {
    /// Something that Windows can count as a wrong password. After ten minutes without one it starts from zero.
    fn next_in_row(&mut self, now: Tick) {
        if self.last.replace(now).is_none_or(|t| now.saturating_sub(t) >= ROW) {
            (self.row, self.open, self.wrong, self.blind) = (0, 0, false, 0);
            (self.prompt_blind, self.prompts, self.clicks, self.over) = (0, false, 0, 0);
        }
    }

    /// A line for the event log about a pause that has just begun. At a prompt there is no answer to wait for, and an unlock doesn't
    /// end a firm one: that line is there at once. Otherwise the right password would take it away, and the pause would stay.
    fn pause_news(&mut self, log: &mut Vec<Pause>, session: Session, tries: u32, pause: Tick) {
        let (prompt, seconds) = (self.place != Place::Lock, (pause / 1000) as u16);
        if prompt || self.firm {
            log.push(Pause { session, tries, seconds, prompt });
        } else {
            self.news = Some((tries, seconds));
        }
    }

    /// Windows can have counted so many wrong passwords in this row that the pause is the longest one. Once a prompt had any of
    /// them, there are never more than `MOST`, or one more than the lock screen alone had before.
    fn full(&self) -> bool {
        let n = self.row + self.prompt_blind;
        n >= MOST || self.prompts && n + self.clicks >= MOST || self.blind > 0 && n + self.blind >= MOST_CLICKS
    }

    fn forget(&mut self, now: Tick) {
        let n = now.saturating_sub(self.since) / FORGET;
        self.tries = self.tries.saturating_sub(n.try_into().unwrap_or(u32::MAX));
    }
}

#[cfg(test)]
mod tests {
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
                Input::Click { button, .. } => hits && button == Button::Left,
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
                    (w.message, w.arrow) = (false, false);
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
                if w.message && now - last >= 30_000 {
                    // The clock has come back, and Windows makes the field anew.
                    (w.message, w.arrow) = (false, false);
                }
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

    fn pin(g: &mut Guesses, now: Tick) {
        g.look(1, Some(false), now);
        g.look(1, Some(true), now);
    }

    /// Clicks until one counts, or until a pause.
    fn click(g: &mut Guesses, now: Tick) {
        let before = g.sessions[&1].clicks;
        while g.sessions[&1].clicks == before && g.input(1, Place::Lock, &CLICK, now).is_ok() {}
    }

    /// What Windows can have counted when the clicks have a pause.
    fn clicks_until_a_pause(g: &mut Guesses, now: Tick) -> u32 {
        while g.sessions[&1].until <= now {
            click(g, now);
        }
        g.sessions[&1].clicks + g.sessions[&1].row
    }

    /// Clicks on the arrow of another account, and somebody's own PIN, which is no try. Windows locks that account after ten.
    #[test]
    fn one_unlock_never_makes_ten_of_clicks_and_tries() {
        // Five clicks and a password, or two, which are what a connection that drops costs each time.
        for (clicks, all) in [(5, 9), (2, 9)] {
            let mut g = locked();
            (0..clicks).for_each(|_| click(&mut g, T));
            [ENTER, ENTER].iter().for_each(|i| g.input(1, Place::Lock, i, T).unwrap());
            assert_eq!((g.sessions[&1].clicks, g.sessions[&1].row), (clicks, 1));
            pin(&mut g, T);
            assert_eq!(clicks_until_a_pause(&mut g, T), all, "{clicks}");
        }
        // Every order of clicks and tries, with the unlock after each number of them.
        let mut most = 0;
        for order in 0..1u32 << 11 {
            for unlock in 0..11 {
                let (mut g, mut now) = (locked(), T);
                for n in 0..11 {
                    if n == unlock {
                        pin(&mut g, now);
                    }
                    let left = g.sessions[&1].until.saturating_sub(now);
                    if left > ROW {
                        continue;
                    }
                    now += left;
                    if order >> n & 1 == 0 {
                        click(&mut g, now);
                    } else {
                        [key(4), ENTER].iter().for_each(|i| g.input(1, Place::Lock, i, now).unwrap());
                    }
                }
                most = most.max(g.sessions[&1].clicks + g.sessions[&1].row);
                assert!(most < WINDOWS.0, "{order:b} {unlock}");
            }
        }
        assert_eq!(most, MOST + 1);
    }

    /// Two tries without an unlock between them: the first one was wrong. From then on an unlock takes no click off, and doesn't
    /// end the pause.
    #[test]
    fn after_a_wrong_password_no_unlock_helps_with_clicks() {
        for unlocks in [false, true] {
            let mut g = locked();
            [key(4), ENTER, key(4), ENTER].iter().for_each(|i| g.input(1, Place::Lock, i, T).unwrap());
            assert!(g.sessions[&1].wrong);
            (0..3).for_each(|_| click(&mut g, T));
            if unlocks {
                pin(&mut g, T);
            }
            assert_eq!(clicks_until_a_pause(&mut g, T), MOST_CLICKS, "{unlocks}");
            assert_eq!(g.take_news(), [line((1, 0, 900))], "{unlocks}: at once");
            pin(&mut g, T + 1000);
            assert_eq!(g.input(1, Place::Lock, &key(4), T + 1000), Err(899), "{unlocks}");
            assert_eq!(g.input(1, Place::Lock, &key(4), T + LONGEST), Ok(()), "{unlocks}");
        }
        // The clicks first, and then a password after each unlock.
        let (mut g, mut now) = (locked(), T);
        (0..4).for_each(|_| click(&mut g, T));
        for n in 1.. {
            [key(4), ENTER].iter().for_each(|i| g.input(1, Place::Lock, i, now).unwrap());
            if n > 1 {
                pin(&mut g, now);
            }
            let left = g.sessions[&1].until.saturating_sub(now);
            if left > ROW {
                break;
            }
            now += left;
        }
        assert_eq!(g.sessions[&1].clicks + g.sessions[&1].row, MOST);
    }

    /// An unlock doesn't end these, so it doesn't take their line away either, however soon it comes.
    #[test]
    fn a_pause_that_stays_is_in_the_log_at_once() {
        // Eight tries, with wrong ones among them.
        let mut g = locked();
        for n in 1..=MOST {
            g.look(1, Some(true), T);
            [key(4), ENTER].iter().for_each(|i| g.input(1, Place::Lock, i, g.sessions[&1].until.max(T)).unwrap());
            if n == MOST {
                assert_eq!((g.take_news().last().map(|p| (p.seconds, p.prompt)), g.waiting().count()), (Some((900, false)), 0));
            }
            if n % 2 == 0 {
                g.look(1, Some(false), g.sessions[&1].since + 1000);
            }
        }
        assert!(g.sessions[&1].until > T + LONGEST - 1);
        // Prompts first, and then the lock screen: by a password, and by clicks.
        for last in [vec![key(4), ENTER], vec![CLICK]] {
            let mut g = Guesses::default();
            (1..MOST).for_each(|pid| g.input(1, Place::Prompt(pid), &ENTER, T).unwrap());
            g.look(1, Some(true), T);
            last.iter().for_each(|i| g.input(1, Place::Lock, i, T).unwrap());
            let tries = g.sessions[&1].tries;
            g.look(1, Some(false), T + 1000);
            assert_eq!((g.take_news(), g.input(1, Place::Lock, &ENTER, T + 1000)), (vec![line((1, tries, 900))], Err(899)), "{last:?}");
        }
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

    const RIGHT: Input = Input::Click { x: 1, y: 1, button: Button::Right };
    const MENU: Input = Input::KeyPress { usage: F10, modifiers: MOD_SHIFT };
    const TAB: Input = key(0x2B);

    /// What Windows shows in the log for a pause that no password brought.
    const ANSWERS: Pause = Pause { session: 1, tries: 0, seconds: 900, prompt: true };

    #[test]
    fn a_few_answers_at_prompts_are_no_tries_and_cost_nothing() {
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
                    4 => &[TAB, SPACE],
                    // The details first, and then no.
                    _ => &[CLICK, CLICK, key(0x29)],
                };
                // Six of them together, seven answers, and then nothing for ten minutes.
                let now = T + Tick::from(pid / 6) * ROW;
                answer.iter().for_each(|i| assert_eq!(g.input(1, Place::Prompt(pid), i, now), Ok(()), "{seen:?} {pid}"));
                let e = &g.sessions[&1];
                assert_eq!((e.tries, e.row, e.blind, e.until), (0, 0, 0, 0), "{seen:?} {pid}");
            }
            assert_eq!(g.take_news(), [], "{seen:?}");
        }
        // Escape answers no, and sends nothing off.
        let mut g = Guesses::default();
        (0..100).for_each(|pid| assert_eq!(g.input(1, Place::Prompt(pid % 3), &key(0x29), T), Ok(())));
        assert_eq!(g.sessions[&1].prompt_blind, 0);
    }

    /// Windows Server 2025 counts an empty password at a prompt as a wrong one, without a message in between.
    #[test]
    fn empty_answers_never_lock_the_administrator_out() {
        let other = Input::KeyPress { usage: 0x33, modifiers: MOD_ALT };
        let altgr_enter = Input::KeyPress { usage: 0x28, modifiers: MOD_ALTGR };
        let altgr_keypad_enter = Input::KeyPress { usage: 0x58, modifiers: MOD_ALTGR };
        for (what, answer) in [
            ("Enter", ENTER),
            ("AltGr+Enter", altgr_enter),
            ("AltGr+keypad Enter", altgr_keypad_enter),
            ("Alt+Y", YES),
            ("a key beside Enter with Alt", other),
            ("a click", CLICK),
        ] {
            // The same prompt, which stays open: from the second key on they are tries, with the short pauses.
            let (mut g, mut now) = (Guesses::default(), T);
            let mut sent = 0;
            while g.input(1, Place::Prompt(7), &answer, now).is_ok() {
                sent += 1;
                let left = g.sessions[&1].until.saturating_sub(now);
                now += if left < LONGEST { left } else { 0 };
            }
            let click = answer == CLICK;
            assert_eq!((sent, g.sessions[&1].tries), if click { (8, 0) } else { (7, 6) }, "{what}");
            assert!(sent < WINDOWS.0 && now - T < ROW);
            let news = g.take_news();
            assert_eq!(news.last(), Some(&if click { ANSWERS } else { Pause { tries: 6, ..ANSWERS } }), "{what}");
            // A new one each time, and an unlock with a PIN after each: that says nothing about the administrator's account.
            for unlocks in [false, true] {
                let mut g = Guesses::default();
                for round in 0..3 {
                    let now = T + round * LONGEST;
                    for pid in 1..=10 {
                        let place = Place::Prompt(pid);
                        assert_eq!(g.input(1, place, &answer, now), if pid <= MOST { Ok(()) } else { Err(900) }, "{what} {pid}");
                        if unlocks {
                            g.look(1, Some(true), now);
                            g.look(1, Some(false), now);
                        }
                    }
                    assert_eq!(g.take_news(), [ANSWERS], "{what}");
                    assert_eq!(g.input(1, Place::Lock, &key(4), now + LONGEST - 1), Err(1), "the lock screen waits as well");
                }
                assert_eq!(g.input(1, Place::Prompt(11), &answer, T + 3 * LONGEST), Ok(()));
            }
            // Seven are free again ten minutes after the last one.
            let mut g = Guesses::default();
            for n in 0..70 {
                assert_eq!(g.input(1, Place::Prompt(n), &answer, T + Tick::from(n / 7) * ROW), Ok(()), "{what} {n}");
            }
            assert_eq!(g.take_news(), [], "{what}");
        }
    }

    /// The keys can still be on the button that sent the last one off, or that was clicked. Also after the lock screen was in
    /// front of the prompt.
    #[test]
    fn space_on_a_button_of_a_prompt_counts_each_time() {
        for first in [vec![CLICK], vec![ENTER], vec![TAB, SPACE], vec![TAB, ENTER], vec![YES], vec![key(4), CLICK], vec![key(4), key(F10)]] {
            for between in [vec![], vec![key(4)]] {
                for locks in [false, true] {
                    let mut g = Guesses::default();
                    let mut now = T;
                    first.iter().for_each(|i| g.input(1, Place::Prompt(1), i, now).unwrap());
                    let mut n = 0;
                    while g.sessions[&1].until < now + LONGEST {
                        now = now.max(g.sessions[&1].until);
                        if locks {
                            g.look(1, Some(true), now);
                            g.input(1, Place::Lock, &key(0x1E), now).unwrap();
                            g.look(1, Some(false), now);
                        }
                        between.iter().for_each(|i| g.input(1, Place::Prompt(1), i, now).unwrap());
                        g.input(1, Place::Prompt(1), &SPACE, now).unwrap();
                        n += 1;
                        assert!(n <= MOST, "{first:?} {between:?} {locks}");
                    }
                }
            }
        }
        // A password with spaces, after a click into the field: one try.
        let mut g = Guesses::default();
        [CLICK, key(4), SPACE, key(4), SPACE, key(4), ENTER].iter().for_each(|i| assert_eq!(g.input(1, Place::Prompt(1), i, T), Ok(())));
        assert_eq!((g.sessions[&1].tries, g.sessions[&1].until), (1, 0));
    }

    #[test]
    fn what_sends_off_a_password_at_a_prompt() {
        let ctrl_v = Input::KeyPress { usage: 0x19, modifiers: MOD_CTRL };
        for (what, inputs, tries) in [
            ("Alt with a letter", vec![key(4), YES], 1),
            ("the same without a password", vec![YES], 0),
            ("a key beside Enter with Alt", vec![key(4), Input::KeyPress { usage: 0x33, modifiers: MOD_ALT }], 1),
            ("Space after Tab", vec![key(4), TAB, SPACE], 1),
            ("with Ctrl, which presses it too", vec![key(4), TAB, Input::KeyPress { usage: 0x2C, modifiers: MOD_CTRL }], 1),
            ("the menu of the window, and Space there", vec![key(4), Input::KeyPress { usage: 0x2C, modifiers: MOD_ALT }, SPACE], 1),
            ("Space after Ctrl+Space", vec![key(4), Input::KeyPress { usage: 0x2C, modifiers: MOD_CTRL }, SPACE], 1),
            ("Space after AltGr+Space", vec![key(4), Input::KeyPress { usage: 0x2C, modifiers: MOD_ALTGR }, SPACE], 1),
            ("Space after AltGr and an arrow", vec![key(4), Input::KeyPress { usage: 0x50, modifiers: MOD_ALTGR }, SPACE], 1),
            ("Space after a letter with AltGr", vec![key(4), Input::KeyPress { usage: 0x14, modifiers: MOD_ALTGR }, SPACE], 0),
            ("only Alt+Space", vec![key(4), Input::KeyPress { usage: 0x2C, modifiers: MOD_ALT }], 0),
            ("Shift and Space in the password", vec![key(4), Input::KeyPress { usage: 0x2C, modifiers: MOD_SHIFT }, SPACE], 0),
            ("after up", vec![key(4), key(0x52), SPACE], 1),
            ("after down", vec![key(4), key(0x51), SPACE], 1),
            ("after F6", vec![key(4), key(0x3F), SPACE], 1),
            ("Space in the password, after left and right", vec![key(4), key(0x50), key(0x4F), SPACE], 0),
            ("the menu, and a click on Yes", vec![RIGHT, CLICK], 1),
            ("the menu by its keys", vec![MENU, key(0x51), ENTER], 1),
            ("the menu, and Space on Paste", vec![RIGHT, SPACE], 1),
            ("only the menu", vec![RIGHT, RIGHT, MENU], 0),
            ("Ctrl+V", vec![ctrl_v, ENTER], 1),
            ("F10, and the letter of the button", vec![key(4), key(F10), key(0x1C)], 1),
            // One that asks only for yes or no has gone after the first.
            ("Enter twice", vec![ENTER, ENTER], 1),
            ("Enter behind a password", vec![key(4), ENTER, ENTER], 2),
        ] {
            let mut g = Guesses::default();
            inputs.iter().for_each(|i| assert_eq!(g.input(1, Place::Prompt(1), i, T), Ok(()), "{what}"));
            assert_eq!(g.sessions[&1].tries, tries, "{what}");
        }
        // Again and again, each of them pauses like Enter.
        for sends in [vec![YES], vec![key(0x51), SPACE], vec![key(0x52), SPACE], vec![key(0x3F), SPACE], vec![RIGHT, CLICK, CLICK], vec![MENU, key(0x51), ENTER, ENTER]] {
            let (mut g, mut now, mut n) = (Guesses::default(), T, 0);
            while g.sessions.get(&1).is_none_or(|e| e.until < now + LONGEST) {
                for i in [key(4)].iter().chain(&sends) {
                    now = now.max(g.sessions.get(&1).map_or(0, |e| e.until));
                    g.input(1, Place::Prompt(1), i, now).unwrap();
                }
                n += 1;
                assert!(n <= 6, "{sends:?}");
            }
        }
    }

    /// Their own PIN unlocks the PC, without a try. That says nothing about the password of an administrator.
    #[test]
    fn a_pin_in_between_doesnt_help_with_the_password_of_an_administrator() {
        let mut g = Guesses::default();
        let pin = |g: &mut Guesses, now| {
            g.look(1, Some(true), now);
            g.look(1, Some(false), now);
        };
        for n in 1..=MOST {
            let place = Place::Prompt(n);
            [key(4), ENTER].iter().for_each(|i| assert_eq!(g.input(1, place, i, T), Ok(()), "{n}"));
            pin(&mut g, T);
        }
        assert_eq!(g.input(1, Place::Prompt(9), &key(4), T), Err(900));
        pin(&mut g, T + 1000);
        assert_eq!(g.input(1, Place::Prompt(9), &ENTER, T + 1000), Err(899));
        assert_eq!(g.input(1, Place::Lock, &ENTER, T + 1000), Err(899));
        assert_eq!(g.input(1, Place::Prompt(9), &ENTER, T + LONGEST), Ok(()));
    }

    /// Whatever a Mac sends to prompts and to the lock screen: Windows never counts ten for the administrator. Each prompt asks for
    /// that password, the lock screen shows that account too, and in between the PC is unlocked with the PIN of another one. After
    /// an answer in vain the keys can be anywhere.
    #[test]
    fn no_way_through_prompts_and_the_lock_screen_locks_the_account() {
        let mut x = 98765u32;
        let mut any = |n: u32| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x % n };
        let (mut paused, mut most, mut mixed) = (0, 0, 0);
        for round in 0..20_000 {
            let mut g = Guesses::default();
            g.input(1, Place::Lock, &Input::Pointer { x: 1, y: 1 }, T).unwrap();
            g.look(1, Some(false), T);
            let all = [ENTER, CLICK, SPACE, YES, TAB, key(4), key(0x29), RIGHT, MENU, key(0x51), key(F10), key(0x3F)];
            let some: Vec<&Input> = all.iter().filter(|_| any(2) == 0).collect();
            if some.is_empty() {
                continue;
            }
            // One prompt that stays, or many. Some rounds never lock the PC, and in some somebody at the PC unlocks it too.
            let (many, locks, here) = (any(2) == 0, any(3) > 0, any(2) == 0);
            let hits = [1, 1, 3][any(3) as usize];
            let (mut now, mut last, mut count) = (T, T, 0);
            // What the lock screen alone had in this row, and whether a prompt has had one.
            let (mut alone, mut asked) = (0, false);
            let (mut pid, mut button, mut letters) = (1, false, false);
            let mut lock = None::<LockScreen>;
            for _ in 0..150 {
                if locks && any(12) == 0 {
                    match lock.take() {
                        None => {
                            lock = Some(LockScreen::default());
                            g.look(1, Some(true), now);
                        }
                        // The PIN has to get through as well, unless somebody at the PC types it.
                        Some(w) if g.input(1, Place::Lock, &key(0x1E), now).is_err() && !(here && asked) => lock = Some(w),
                        Some(_) => g.look(1, Some(false), now),
                    }
                }
                if many && any(3) == 0 {
                    (pid, button, letters) = (pid + 1, false, false);
                }
                let i = some[any(some.len() as u32) as usize];
                let place = if lock.is_some() { Place::Lock } else { Place::Prompt(pid) };
                if g.input(1, place, i, now).is_err() {
                    paused += 1;
                    // Sometimes it waits, and sometimes it tries something else first.
                    now = if any(3) == 0 { g.sessions[&1].until } else { now + 1000 };
                    continue;
                }
                let hit = any(hits) == 0;
                let wrong = match &mut lock {
                    Some(w) => {
                        let before = w.wrong;
                        w.gets(i, hit);
                        w.wrong > before
                    }
                    None => {
                        let presses = match *i {
                            Input::Click { button, .. } => button == Button::Left && hit,
                            Input::KeyPress { usage: 0x28, .. } => true,
                            Input::KeyPress { usage: 0x2C, .. } => button,
                            Input::KeyPress { modifiers, .. } if modifiers & MOD_ALT != 0 => true,
                            // Behind F10 a letter is enough.
                            Input::KeyPress { usage: 4, .. } => letters,
                            _ => false,
                        };
                        letters = *i == key(F10) || letters && !presses && *i != key(4);
                        button = match *i {
                            _ if presses => any(3) > 0,
                            Input::Click { .. } | Input::KeyPress { usage: 0x2B | 0x51 | 0x3F, .. } => any(2) == 0,
                            _ => button,
                        };
                        presses
                    }
                };
                if wrong {
                    if now - last >= WINDOWS.1 {
                        (count, alone, asked) = (0, 0, false);
                    }
                    (last, count) = (now, count + 1);
                    asked |= lock.is_none();
                    if !asked {
                        alone = count;
                    } else {
                        mixed += u32::from(alone > 0);
                        most = most.max(count);
                        assert!(count <= MOST.max(alone + 1), "round {round}: {count} after {alone}, {some:?}");
                        assert!(count < WINDOWS.0 || alone + 1 >= WINDOWS.0, "round {round}: {some:?}");
                    }
                }
                now += [0, 50, 3000, 25_000][any(4) as usize];
                if let Some(w) = lock.as_mut().filter(|w| w.message && now - last >= 30_000) {
                    // The clock has come back, and Windows makes the field anew.
                    (w.message, w.arrow) = (false, false);
                }
            }
        }
        assert!(paused > 1000 && mixed > 1000 && most >= MOST, "{paused} {mixed} {most}");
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

//! Set-up at the PC: how a viewer gets on the list (docs/PROTOCOL.md §10.3, docs/design/SECURE_DESKTOP.md, "Consent").
//! Without I/O. The service has one of these.
//!
//! The set-up window is an administrator's, and runs in the session at the PC's screen. It gets the viewer's name, and
//! sends the code that the person typed. The service compares it with the broker's code, and shows that one on the
//! Ctrl+Alt+Del screen. The viewer is allowed only after the person has confirmed at the viewer that both are the same.
//!
//! The account comes from Windows. Neither window nor broker can name another one.

use super::broker::{Key, Permissions, Session};
use super::helper::View;
use super::pipe_b::{FromService, Tick};
use super::pipe_c::{Closed, Failure, ToWindow, SHOWN};
use super::pipe_h::Text;
use super::store::{Entry, List};

/// The window closes when nobody has asked for so long. In ms.
const IDLE: Tick = 600_000;
/// No step of an attempt takes longer: the broker ends each of them before that. In ms.
const STEP: Tick = 130_000;
/// While the codes are compared, Windows' Ctrl+Alt+Del screen may take the place of the window. On the way back the helper can
/// see neither for a moment. In ms.
const BETWEEN: Tick = 1000;
/// The helper can see Windows' screen so long before the window says that it isn't there any more. In ms.
const EARLIER: Tick = 500;
/// And for so long nobody may have looked: the helper has to start first. In ms.
const UNSEEN: Tick = 10_000;
/// The window closes after so many.
const FAILURES: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// The person types the code at the PC.
    Typing,
    /// It was right. They compare it on the Ctrl+Alt+Del screen with the one on the viewer.
    Comparing(Permissions),
    /// It is on the list, but not in the file yet. With what was there before.
    Saving(Entry, Option<Entry>),
    /// The broker has been told that it is in the file.
    Saved(Entry, Option<Entry>),
}

struct Attempt {
    /// The broker's number for it.
    conn: u64,
    /// And the window's.
    n: u32,
    viewer: Key,
    name: String,
    code: u32,
    step: Step,
    since: Tick,
}

struct Window {
    session: Session,
    account: String,
    /// The administrator who opened it, as a SID. For the event log.
    by: String,
    attempt: Option<Attempt>,
    failed: u32,
    /// When it opened, or the last attempt ended.
    idle: Tick,
    /// Since when something else is on the screen.
    away: Option<Away>,
    /// When the helper last saw Windows' own desktop, before the window says that it isn't there any more.
    own: Option<Tick>,
    /// Something else was on the screen while codes were compared. Then no other computer may ask any more: what was there can
    /// have shown a code for that.
    was_away: bool,
}

struct Away {
    since: Tick,
    /// When the helper looked last. Before that, when it began.
    seen: Tick,
    /// It has seen Windows' own desktop.
    own: bool,
    /// Since when it has seen something else than that.
    foreign: Option<Tick>,
    /// And that came before Windows' own.
    first: bool,
}

impl Away {
    /// It can't have been Windows' own desktop alone.
    fn over(&self, now: Tick) -> bool {
        self.first || self.foreign.is_some_and(|t| now.saturating_sub(t) > BETWEEN) || now.saturating_sub(self.seen) > UNSEEN
    }
}

#[derive(Default)]
pub struct Setup {
    window: Option<Window>,
    n: u32,
    to_window: Vec<ToWindow>,
    to_broker: Vec<FromService>,
    /// The list was changed.
    changed: bool,
    log: Vec<String>,
}

impl Setup {
    /// A window of an administrator, in this session with this account. `label` is what the person calls the account.
    pub fn open(&mut self, session: Session, account: &str, label: &str, by: &str, list: &List, now: Tick) {
        self.window = Some(Window { session, account: account.into(), by: by.into(), attempt: None, failed: 0, idle: now, away: None, own: None, was_away: false });
        // Whoever is allowed already could connect again as soon as the services were on.
        let mine = list.of(account).count();
        self.to_window = vec![ToWindow::Ready { account: Text::new(label), mine: mine as u32, others: (list.count() - mine) as u32 }];
        self.to_window.extend(list.of(account).take(SHOWN).map(|e| ToWindow::Has { name: Text::new(&e.name) }));
        self.to_broker.push(FromService::Window { session: Some(session) });
    }

    /// It can't open now.
    pub fn refuse(&mut self, why: Closed) {
        self.to_window.push(ToWindow::Closed(why));
    }

    pub fn session(&self) -> Option<Session> {
        self.window.as_ref().map(|w| w.session)
    }

    /// Whose session that is. The caller looks every now and then whether that is still so.
    pub fn account(&self) -> Option<&str> {
        self.window.as_ref().map(|w| w.account.as_str())
    }

    /// The window has gone. What isn't finished is undone.
    pub fn gone(&mut self, list: &mut List) {
        if let Some(w) = self.window.take() {
            self.undo(w.attempt, list);
            self.to_broker.push(FromService::Window { session: None });
        }
    }

    /// It has to go, for this reason.
    pub fn close(&mut self, why: Closed, list: &mut List) {
        if self.window.is_some() {
            self.gone(list);
            self.to_window.push(ToWindow::Closed(why));
        }
    }

    /// The broker has gone, or a new one has come: it knows nothing of this window.
    pub fn broker_gone(&mut self, list: &mut List) {
        self.close(Closed::NoBroker, list);
        self.to_broker.clear();
    }

    /// The person clicked *Cancel*, or the window has to end. It waits for the last word: this one, or `Done` if that was
    /// first.
    pub fn cancel(&mut self, list: &mut List) {
        self.close(Closed::Cancelled, list);
    }

    /// What the window says about its own desktop.
    ///
    /// A program of the user can show a copy of the window with a code of its own, for a moment only, and the person types
    /// that into the real one. So nothing else may be on the screen, however briefly, until a code has been typed. While the
    /// codes are compared, Windows' own screen may. Before that it doesn't count: any program can bring up a prompt for an
    /// administrator, and its copy right before or after.
    pub fn on_screen(&mut self, mine: bool, list: &mut List, now: Tick) {
        let Some(w) = &mut self.window else { return };
        let compares = w.attempt.as_ref().is_some_and(|a| a.step != Step::Typing);
        let over = match (&w.away, mine) {
            (None, true) => false,
            (None, false) => {
                let own = w.own.is_some_and(|t| now.saturating_sub(t) <= EARLIER);
                w.was_away = true;
                w.away = Some(Away { since: now, seen: now, own, foreign: None, first: false });
                !compares
            }
            (Some(_), false) => false,
            (Some(a), true) => {
                let over = !a.own || a.over(now);
                (w.away, w.own) = (None, None);
                over
            }
        };
        if over {
            self.covered(list);
        }
    }

    fn covered(&mut self, list: &mut List) {
        if let Some(w) = &self.window {
            self.log.push(format!("Set-up by {} was closed: something else was on the screen.", w.by));
            self.close(Closed::Covered, list);
        }
    }

    /// The session where the helper has to look what is on the screen. An administrator's program can't tell Windows' own
    /// desktop from one that a program closed to administrators.
    pub fn looks(&self) -> Option<Session> {
        self.window.as_ref().filter(|w| w.away.is_some()).map(|w| w.session)
    }

    /// The helper has looked, and began at `at`.
    pub fn saw(&mut self, session: Session, view: View, at: Tick) {
        let Some(w) = self.window.as_mut().filter(|w| w.session == session) else { return };
        let own = matches!(view, View::Open { .. } | View::Blocked(_));
        let Some(a) = &mut w.away else {
            if view != View::Unknown {
                w.own = own.then_some(at);
            }
            return;
        };
        if at < a.since {
            return;
        }
        a.seen = at;
        match view {
            View::Unknown => {}
            _ if own => (a.own, a.first) = (true, a.first || a.foreign.is_some()),
            _ => a.foreign = a.foreign.or(Some(at)),
        }
    }

    /// The broker says that a viewer asks.
    pub fn asks(&mut self, conn: u64, session: Session, viewer: Key, code: u32, name: String, now: Tick) {
        // One at a time: the broker says first that the one before has ended.
        let Some(w) = self.window.as_mut().filter(|w| w.session == session && w.attempt.is_none()) else { return };
        self.n = self.n.wrapping_add(1);
        self.to_window.push(ToWindow::Asks { n: self.n, name: Text::new(&name) });
        w.attempt = Some(Attempt { conn, n: self.n, viewer, name, code, step: Step::Typing, since: now });
    }

    /// The person typed this code for the attempt `n`. One try each.
    pub fn typed(&mut self, n: u32, code: u32, may: Permissions, list: &mut List, now: Tick) {
        let Some(a) = self.attempt(|a| a.n == n && a.step == Step::Typing) else { return };
        let (conn, right) = (a.conn, a.code == code);
        if right {
            (a.step, a.since) = (Step::Comparing(may), now);
            self.to_window.push(ToWindow::Compare { n });
        }
        self.to_broker.push(FromService::Typed { conn, right });
        if !right {
            self.end(Failure::WrongCode, list, now);
        }
    }

    /// The viewer to name on the Ctrl+Alt+Del screen of this session, with the code: only after the right one was typed, and
    /// until the person has confirmed.
    pub fn shows(&self) -> Option<(Session, Text, u32)> {
        let w = self.window.as_ref()?;
        let a = w.attempt.as_ref().filter(|a| matches!(a.step, Step::Comparing(_)))?;
        Some((w.session, Text::new(&a.name), a.code))
    }

    /// The person has confirmed at the viewer. It is on the list from now on, but the broker hears that only after `saved`.
    pub fn allow(&mut self, conn: u64, list: &mut List, now: Tick) {
        let Some(account) = self.account().map(String::from) else { return };
        let Some(a) = self.attempt(|a| a.conn == conn) else { return };
        // Whatever the broker says: without the typed code there are no permissions to give.
        let Step::Comparing(may) = a.step else { return };
        let new = Entry { viewer: a.viewer, account, name: a.name.clone(), may, last_used: 0 };
        match list.allow(new.clone()) {
            Ok(before) => {
                (a.step, a.since) = (Step::Saving(new, before), now);
                self.changed = true;
            }
            Err(_) => {
                self.to_broker.push(FromService::Saved { conn, ok: false });
                self.end(Failure::NotSaved, list, now);
            }
        }
    }

    /// The attempt whose viewer the next write to the file puts there.
    pub fn saving(&self) -> Option<u64> {
        self.window.as_ref()?.attempt.as_ref().filter(|a| matches!(a.step, Step::Saving(..))).map(|a| a.conn)
    }

    /// The write that had the viewer of this attempt is over.
    pub fn saved(&mut self, conn: u64, ok: bool, list: &mut List, now: Tick) {
        let Some(a) = self.attempt(|a| a.conn == conn) else { return };
        let Step::Saving(new, before) = a.step.clone() else { return };
        if ok {
            (a.step, a.since) = (Step::Saved(new, before), now);
        }
        self.to_broker.push(FromService::Saved { conn, ok });
        if !ok {
            self.end(Failure::NotSaved, list, now);
        }
    }

    /// The broker says that this attempt has ended without success.
    pub fn failed(&mut self, conn: u64, list: &mut List, now: Tick) {
        let Some(a) = self.attempt(|a| a.conn == conn) else { return };
        let why = if a.step == Step::Typing { Failure::NotTyped } else { Failure::NotConfirmed };
        self.end(why, list, now);
    }

    /// The broker takes no more attempts.
    pub fn broker_closed(&mut self, list: &mut List) {
        let Some(w) = &mut self.window else { return };
        if let Some(Attempt { step: Step::Saved(new, _), n, .. }) = &w.attempt {
            self.to_window.push(ToWindow::Done { n: *n });
            let may = match (new.may.lock, new.may.prompts) {
                (true, true) => "the lock screen and administrator prompts",
                (true, false) => "the lock screen",
                _ => "administrator prompts",
            };
            self.log.push(format!("“{}” may use {may} from now on, for {}. Set up by {}.", new.name, new.account, w.by));
            self.window = None;
            return;
        }
        // Too many failures have closed it already, in `end`. What is left is a second viewer.
        self.log.push(format!("Set-up by {} was closed: two computers asked at once.", w.by));
        self.close(Closed::Contested, list);
    }

    pub fn tick(&mut self, list: &mut List, now: Tick) {
        let Some(w) = &self.window else { return };
        if w.away.as_ref().is_some_and(|a| a.over(now)) {
            return self.covered(list);
        }
        match &w.attempt {
            // The broker should have ended it. One that hangs doesn't keep anything open.
            Some(a) if now.saturating_sub(a.since) > STEP => self.close(Closed::NoBroker, list),
            None if now.saturating_sub(w.idle) > IDLE => self.close(Closed::TimedOut, list),
            _ => {}
        }
    }

    pub fn take_to_window(&mut self) -> Vec<ToWindow> {
        std::mem::take(&mut self.to_window)
    }
    pub fn take_to_broker(&mut self) -> Vec<FromService> {
        std::mem::take(&mut self.to_broker)
    }
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    fn attempt(&mut self, which: impl Fn(&Attempt) -> bool) -> Option<&mut Attempt> {
        self.window.as_mut()?.attempt.as_mut().filter(|a| which(a))
    }

    fn end(&mut self, why: Failure, list: &mut List, now: Tick) {
        let Some(w) = &mut self.window else { return };
        let Some(a) = w.attempt.take() else { return };
        (w.failed, w.idle) = (w.failed + 1, now);
        let away = w.was_away.then(|| w.by.clone());
        self.to_window.push(ToWindow::Failed { n: a.n, why });
        // The broker counts too. This one counts for a broker that somebody has taken over.
        let too_many = (w.failed >= FAILURES).then(|| format!("Set-up by {} was closed: too many attempts failed.", w.by));
        self.undo(Some(a), list);
        if let Some(line) = too_many {
            self.log.push(line);
            self.close(Closed::TooManyFailures, list);
        } else if let Some(by) = away {
            self.log.push(format!("Set-up by {by} was closed: it failed while the codes were compared."));
            self.close(if why == Failure::NotSaved { Closed::NotSaved } else { Closed::NotConfirmed }, list);
        }
    }

    /// The viewer comes off the list again. What it was allowed before set-up stays.
    fn undo(&mut self, a: Option<Attempt>, list: &mut List) {
        let Some(Attempt { step: Step::Saving(new, before) | Step::Saved(new, before), .. }) = a else { return };
        // Not if somebody has taken it off meanwhile.
        if list.entry(&new.viewer, &new.account).is_some() {
            match before {
                Some(b) => drop(list.allow(b)),
                None => drop(list.remove(&new.account, Some(&new.viewer))),
            }
            self.changed = true;
        }
    }
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;

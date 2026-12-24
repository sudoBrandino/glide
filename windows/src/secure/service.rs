//! What the service that runs as SYSTEM does with the broker's messages and with what it sees itself
//! (docs/design/SECURE_DESKTOP.md, "Who checks what"). Without I/O: `win::service` asks Windows and
//! moves the bytes.
//!
//! This is its first part: which screen it is, and taking viewers off the list. There is no helper yet,
//! so it never gives access to a secure screen.

use super::broker::{Allowed, Key, Session};
use super::pipe_b::{FromService, ToService, Was};
use super::store::List;
use super::watch::{self, Facts, Notice, Policy};
use super::wire::{Kind, Screen, Why};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How often it looks while an allowed viewer is connected. Windows' notices come on top.
pub const LOOK_EVERY: Duration = Duration::from_millis(250);
/// Without a sign of life for this long, the viewer counts as gone.
const GONE: Duration = Duration::from_secs(30);
/// More sessions than a PC ever has at its screen. A broker that names more is broken.
const SESSIONS: usize = 16;

/// Removals that wait for the disk. A broker that sends more is broken.
const REMOVALS: usize = 64;

struct Watched {
    /// The broker's number for it.
    watch: u32,
    viewer: Key,
    alive: Instant,
    /// `last_used` was written for this connection.
    noted: bool,
}

/// What a write to the file has in it that somebody waits for.
#[derive(Default)]
struct Removals {
    /// A viewer is off the list, and the file still has it.
    any: bool,
    /// The broker's numbers for the answers.
    tickets: Vec<u32>,
}

pub struct Service {
    list: List,
    /// The list has something that no write has taken yet.
    unsaved: bool,
    removals: Removals,
    /// The write that is on its way, with its removals.
    writing: Option<Removals>,
    watched: HashMap<Session, Watched>,
}

impl Service {
    pub fn new(list: List) -> Self {
        Service { list, unsaved: false, removals: Removals::default(), writing: None, watched: HashMap::new() }
    }

    /// The sessions to look at now and every `LOOK_EVERY`: those with a viewer. Without one, nothing
    /// is asked of Windows.
    pub fn sessions(&self) -> Vec<Session> {
        let mut v: Vec<Session> = self.watched.keys().copied().collect();
        v.sort();
        v
    }

    /// Whether the list has to be written. Not while a write is on its way.
    pub fn unsaved(&self) -> bool {
        self.unsaved && self.writing.is_none()
    }

    /// The list to write now. The disk can be slow, so the caller does it aside and says `written` after it.
    /// Meanwhile this goes on looking at the screens.
    pub fn write(&mut self) -> Option<List> {
        if !self.unsaved() {
            return None;
        }
        self.unsaved = false;
        self.writing = Some(std::mem::take(&mut self.removals));
        Some(self.list.clone())
    }

    /// The write is over. After one that failed, the caller tries again every now and then, and before the
    /// service stops: a viewer that was taken off the list must not be on it again after that.
    ///
    /// The broker reads the file, so it hears of every new one, and only then. Until a removal is in the
    /// file, it goes on showing the viewer as allowed, which is what the PC would do after a restart.
    pub fn written(&mut self, ok: bool) -> Vec<FromService> {
        let Some(r) = self.writing.take() else { return vec![] };
        if !ok {
            self.unsaved = true;
            self.removals.any |= r.any;
        }
        let was = if ok { Was::Removed } else { Was::NotSaved };
        let answers = r.tickets.into_iter().map(|ticket| FromService::Removed { ticket, was });
        ok.then_some(FromService::ListChanged).into_iter().chain(answers).collect()
    }

    /// For the end of the service: what the file must have, if it doesn't have it for sure.
    pub fn last_write(&self) -> Option<&List> {
        (self.unsaved || self.writing.is_some()).then_some(&self.list)
    }

    /// The broker is gone, or a new one came.
    pub fn broker_gone(&mut self) {
        self.watched.clear();
        // Its removals stay, but nobody waits for the answers any more.
        self.removals.tickets.clear();
        if let Some(w) = &mut self.writing {
            w.tickets.clear();
        }
    }

    pub fn from_broker(&mut self, m: ToService, now: Instant) -> Vec<FromService> {
        match m {
            // The caller has checked the version.
            ToService::Hello { .. } => vec![],
            ToService::Viewer { session, watch, viewer: Some(viewer) } => {
                if self.watched.len() < SESSIONS || self.watched.contains_key(&session) {
                    self.watched.insert(session, Watched { watch, viewer, alive: now, noted: false });
                }
                vec![]
            }
            ToService::Viewer { session, viewer: None, .. } => {
                self.watched.remove(&session);
                vec![]
            }
            ToService::Alive { session, watch } => match self.watched.get_mut(&session) {
                Some(w) if w.watch == watch => {
                    w.alive = now;
                    vec![]
                }
                // Nobody looks at the screen for this viewer, so the broker mustn't rely on what it heard.
                _ => vec![unwatched(session, watch)],
            },
            ToService::Remove { ticket, account, viewer } => {
                if self.list.remove(&account, viewer.as_ref()) {
                    (self.unsaved, self.removals.any) = (true, true);
                }
                let answer = |was| vec![FromService::Removed { ticket, was }];
                if !self.removals.any && !self.writing.as_ref().is_some_and(|w| w.any) {
                    return answer(Was::NotThere);
                }
                if self.removals.tickets.len() >= REMOVALS {
                    return answer(Was::NotSaved);
                }
                // The answer comes with the next write, also if this one was taken off before.
                self.unsaved = true;
                self.removals.tickets.push(ticket);
                vec![]
            }
        }
    }

    /// Windows announced something. Until the next look, which the caller does right away, the screen
    /// isn't the desktop.
    pub fn notice(&mut self, session: Session, n: Notice) -> Vec<FromService> {
        self.report(session, watch::after(n)).into_iter().collect()
    }

    /// The service looked. `seconds` is the time since 1970. Every look is reported, also when nothing
    /// changed: the broker doesn't believe an old report (`broker::SCREEN_AGE`). So nothing slow may come
    /// between looking and reporting, and nothing is written here.
    pub fn look(&mut self, session: Session, f: &Facts, policy: Policy, now: Instant, seconds: u64) -> Vec<FromService> {
        let Some(w) = self.watched.get_mut(&session) else { return vec![] };
        if now.duration_since(w.alive) > GONE {
            let watch = w.watch;
            self.watched.remove(&session);
            return vec![unwatched(session, watch)];
        }
        // The list counts for the account that Windows names for this session, whatever account the
        // program at the broker's pipe had.
        let allowed = watch::served(session, f).filter(|a| self.list.find(&w.viewer, a).is_some());
        if let (Some(account), false) = (allowed, w.noted) {
            w.noted = true;
            self.list.used(account, &w.viewer, seconds);
            // Only for the list of viewers in the settings: no reason to refuse anything.
            self.unsaved = true;
        }
        let screen = match watch::screen(session, f, policy) {
            s if s.kind == Kind::OtherSession || allowed.is_some() => s,
            _ => Screen::closed(Kind::Other, Why::None),
        };
        self.report(session, screen).into_iter().collect()
    }

    fn report(&self, session: Session, screen: Screen) -> Option<FromService> {
        self.watched.get(&session).map(|w| FromService::Screen { session, watch: w.watch, screen })
    }
}

fn unwatched(session: Session, watch: u32) -> FromService {
    FromService::Screen { session, watch, screen: Screen::closed(Kind::Other, Why::None) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::store::tests::{entry, KIM, LEE};
    use super::super::watch::tests::desktop;
    use super::*;

    fn with(viewer: u8) -> (Service, Instant) {
        let t = Instant::now();
        let mut s = Service::new(List::with(vec![entry(1, KIM), entry(2, LEE)]));
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([viewer; 32]) }, t);
        (s, t)
    }

    fn says(kind: Kind) -> Vec<FromService> {
        let screen = if kind == Kind::Desktop { Screen::DESKTOP } else { Screen::closed(kind, Why::None) };
        vec![FromService::Screen { session: 1, watch: 6, screen }]
    }

    #[test]
    fn the_desktop_is_reported_for_the_right_viewer_and_account_only() {
        let (mut s, t) = with(1);
        assert_eq!(s.sessions(), [1]);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 99), says(Kind::Desktop));
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 100), says(Kind::Desktop), "every look, not only changes");
        assert_eq!(s.write().unwrap().of(KIM).next().unwrap().last_used, 99);
        assert_eq!((s.written(true), s.unsaved()), (vec![FromService::ListChanged], false));
        s.look(1, &desktop(1, KIM), Policy::default(), t, 101);
        assert!(!s.unsaved(), "once per connection");
        assert_eq!(s.look(1, &desktop(1, LEE), Policy::default(), t, 100), says(Kind::Other), "another account");
        let (mut s, t) = with(2);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 99), says(Kind::Other), "allowed for another account");
        assert_eq!(s.look(1, &desktop(3, KIM), Policy::default(), t, 99), says(Kind::OtherSession));
        assert!(!s.unsaved(), "no use");
        assert_eq!(s.look(5, &desktop(5, LEE), Policy::default(), t, 99), [], "no viewer there");
    }

    #[test]
    fn a_notice_closes_the_desktop_until_the_next_look() {
        let (mut s, t) = with(1);
        let f = desktop(1, KIM);
        s.look(1, &f, Policy::default(), t, 1);
        assert_eq!(s.notice(1, Notice::Locked), says(Kind::Lock));
        let locked = Facts { locked: Some(true), ..f.clone() };
        assert_eq!(s.look(1, &locked, Policy::default(), t, 1), says(Kind::Lock));
        assert_eq!(s.notice(1, Notice::Changed), says(Kind::Other), "unlocked: not the desktop before the service has looked");
        assert_eq!(s.look(1, &f, Policy::default(), t, 1), says(Kind::Desktop));
        assert_eq!(s.notice(2, Notice::Locked), [], "a session without a viewer");
    }

    #[test]
    fn a_new_connection_hears_the_screen_again() {
        let (mut s, t) = with(1);
        s.look(1, &desktop(1, KIM), Policy::default(), t, 1);
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([1; 32]) }, t);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 1), says(Kind::Desktop));
    }

    #[test]
    fn a_silent_viewer_is_not_watched_any_more() {
        let (mut s, t) = with(1);
        let at = |n| t + Duration::from_secs(n);
        s.from_broker(ToService::Alive { session: 1, watch: 6 }, at(20));
        s.look(1, &desktop(1, KIM), Policy::default(), at(50), 1);
        assert_eq!(s.sessions(), [1]);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), at(51), 1), says(Kind::Other), "the broker mustn't go on with the desktop");
        assert!(s.sessions().is_empty());
        assert_eq!(s.from_broker(ToService::Alive { session: 1, watch: 6 }, at(52)), says(Kind::Other), "too late");
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([1; 32]) }, at(52));
        s.broker_gone();
        assert!(s.sessions().is_empty());
    }

    #[test]
    fn a_broker_cannot_name_sessions_without_end() {
        let (mut s, t) = with(1);
        for session in 0..1000 {
            s.from_broker(ToService::Viewer { session, watch: 6, viewer: Some([1; 32]) }, t);
        }
        assert_eq!(s.sessions().len(), SESSIONS);
    }

    const DONE: bool = true;
    const FAILED: bool = false;

    fn remove(ticket: u32, account: &str) -> ToService {
        ToService::Remove { ticket, account: account.into(), viewer: None }
    }
    fn answer(ticket: u32, was: Was) -> FromService {
        FromService::Removed { ticket, was }
    }

    #[test]
    fn removing_counts_at_once_and_for_one_account() {
        let (mut s, t) = with(1);
        s.look(1, &desktop(1, KIM), Policy::default(), t, 1);
        s.write();
        s.written(DONE);
        let one = |account: &str| ToService::Remove { ticket: 7, account: account.into(), viewer: Some([1; 32]) };
        assert_eq!(s.from_broker(one(LEE), t), [answer(7, Was::NotThere)]);
        assert!(!s.unsaved());
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 1), says(Kind::Desktop));
        assert_eq!(s.from_broker(one(KIM), t), [], "the answer waits for the disk");
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 1), says(Kind::Other), "the permission is gone already");
        assert_eq!(s.write(), Some(List::with(vec![entry(2, LEE)])));
        assert_eq!(s.written(DONE), [FromService::ListChanged, answer(7, Was::Removed)]);
        assert_eq!(s.from_broker(one(KIM), t), [answer(7, Was::NotThere)]);
    }

    #[test]
    fn a_removal_is_done_when_the_file_has_it() {
        let (mut s, t) = with(1);
        s.from_broker(remove(1, LEE), t);
        assert!(s.write().is_some());
        assert_eq!((s.unsaved(), s.write()), (false, None), "one write at a time");
        // Asked again while the disk is busy, and one more.
        assert_eq!(s.from_broker(remove(2, LEE), t), []);
        assert_eq!(s.from_broker(remove(3, KIM), t), []);
        assert_eq!(s.written(FAILED), [answer(1, Was::NotSaved)], "no new file, so nothing to read");
        assert_eq!(s.last_write(), Some(&List::default()));
        assert!(s.write().is_some());
        assert_eq!(s.written(FAILED), [answer(2, Was::NotSaved), answer(3, Was::NotSaved)]);
        assert_eq!(s.from_broker(remove(4, LEE), t), [], "off the list, but the file still has it");
        s.broker_gone();
        // Nobody waits any more. It is written all the same, and told.
        assert_eq!(s.write(), Some(List::default()));
        assert_eq!((s.written(DONE), s.unsaved(), s.last_write()), (vec![FromService::ListChanged], false, None));
        assert_eq!(s.from_broker(remove(5, LEE), t), [answer(5, Was::NotThere)]);
    }

    /// The file on its way doesn't have it yet, so that write mustn't answer for it.
    #[test]
    fn a_removal_during_a_write_waits_for_the_next() {
        let (mut s, t) = with(1);
        s.look(1, &desktop(1, KIM), Policy::default(), t, 1);
        assert!(s.write().unwrap().of(LEE).next().is_some());
        assert_eq!(s.from_broker(remove(1, LEE), t), []);
        assert_eq!(s.last_write().unwrap().of(LEE).count(), 0, "if the service stops now");
        assert_eq!(s.written(DONE), [FromService::ListChanged]);
        assert_eq!(s.from_broker(remove(2, LEE), t), []);
        assert!(s.write().unwrap().of(LEE).next().is_none());
        assert_eq!(s.written(DONE), [FromService::ListChanged, answer(1, Was::Removed), answer(2, Was::Removed)]);
    }

    #[test]
    fn a_broker_cannot_wait_for_removals_without_end() {
        let (mut s, t) = with(1);
        let refused = (0..1000).filter(|n| s.from_broker(remove(*n, LEE), t) == [answer(*n, Was::NotSaved)]).count();
        assert_eq!(refused, 1000 - REMOVALS);
    }
}

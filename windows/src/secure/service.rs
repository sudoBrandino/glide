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

/// Where the list is kept.
pub trait Save {
    fn save(&mut self, list: &List) -> bool;
}

struct Watched {
    /// The broker's number for it.
    watch: u32,
    viewer: Key,
    alive: Instant,
    /// `last_used` was written for this connection.
    noted: bool,
}

pub struct Service<S> {
    list: List,
    file: S,
    /// The file has something else than `list`.
    unsaved: bool,
    /// It still has a viewer that was taken off the list: writing it failed.
    still_there: bool,
    watched: HashMap<Session, Watched>,
}

impl<S: Save> Service<S> {
    pub fn new(list: List, file: S) -> Self {
        Service { list, file, unsaved: false, still_there: false, watched: HashMap::new() }
    }

    /// The sessions to look at now and every `LOOK_EVERY`: those with a viewer. Without one, nothing
    /// is asked of Windows.
    pub fn sessions(&self) -> Vec<Session> {
        let mut v: Vec<Session> = self.watched.keys().copied().collect();
        v.sort();
        v
    }

    /// Whether the file still has to be written. The caller then calls `save` again every now and then, and
    /// before the service stops: a viewer that was taken off the list must not be on it again after that.
    pub fn unsaved(&self) -> bool {
        self.unsaved
    }

    /// The broker reads the file, so it hears of every new one, and only then. Until a removal is in the
    /// file, it goes on showing the viewer as allowed, which is what the PC would do after a restart.
    pub fn save(&mut self) -> Option<FromService> {
        self.unsaved = !self.file.save(&self.list);
        self.still_there &= self.unsaved;
        (!self.unsaved).then_some(FromService::ListChanged)
    }

    /// The broker is gone, or a new one came.
    pub fn broker_gone(&mut self) {
        self.watched.clear();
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
                let removed = self.list.remove(&account, viewer.as_ref());
                self.still_there |= removed;
                if !self.still_there {
                    return vec![FromService::Removed { ticket, was: Was::NotThere }];
                }
                let new = self.save();
                let was = if new.is_some() { Was::Removed } else { Was::NotSaved };
                new.into_iter().chain([FromService::Removed { ticket, was }]).collect()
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
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    pub(crate) struct Disk {
        pub saved: Rc<RefCell<Vec<List>>>,
        pub full: Rc<RefCell<bool>>,
    }
    impl Save for Disk {
        fn save(&mut self, list: &List) -> bool {
            let ok = !*self.full.borrow();
            if ok {
                self.saved.borrow_mut().push(list.clone());
            }
            ok
        }
    }

    fn with(viewer: u8) -> (Service<Disk>, Disk, Instant) {
        let (disk, t) = (Disk::default(), Instant::now());
        let mut s = Service::new(List::with(vec![entry(1, KIM), entry(2, LEE)]), disk.clone());
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([viewer; 32]) }, t);
        (s, disk, t)
    }
    fn says(kind: Kind) -> Vec<FromService> {
        let screen = if kind == Kind::Desktop { Screen::DESKTOP } else { Screen::closed(kind, Why::None) };
        vec![FromService::Screen { session: 1, watch: 6, screen }]
    }

    #[test]
    fn the_desktop_is_reported_for_the_right_viewer_and_account_only() {
        let (mut s, disk, t) = with(1);
        assert_eq!(s.sessions(), [1]);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 99), says(Kind::Desktop));
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 100), says(Kind::Desktop), "every look, not only changes");
        assert!(disk.saved.borrow().is_empty(), "reported before anything is written");
        assert_eq!((s.unsaved(), s.save(), s.unsaved()), (true, Some(FromService::ListChanged), false), "last use");
        s.look(1, &desktop(1, KIM), Policy::default(), t, 101);
        assert!(!s.unsaved(), "once per connection");
        assert_eq!(s.look(1, &desktop(1, LEE), Policy::default(), t, 100), says(Kind::Other), "another account");
        let (mut s, disk, t) = with(2);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 99), says(Kind::Other), "allowed for another account");
        assert_eq!(s.look(1, &desktop(3, KIM), Policy::default(), t, 99), says(Kind::OtherSession));
        assert!(disk.saved.borrow().is_empty());
        assert_eq!(s.look(5, &desktop(5, LEE), Policy::default(), t, 99), [], "no viewer there");
    }

    #[test]
    fn a_notice_closes_the_desktop_until_the_next_look() {
        let (mut s, _, t) = with(1);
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
        let (mut s, _, t) = with(1);
        s.look(1, &desktop(1, KIM), Policy::default(), t, 1);
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([1; 32]) }, t);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 1), says(Kind::Desktop));
    }

    #[test]
    fn a_silent_viewer_is_not_watched_any_more() {
        let (mut s, _, t) = with(1);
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
        let (mut s, _, t) = with(1);
        for session in 0..1000 {
            s.from_broker(ToService::Viewer { session, watch: 6, viewer: Some([1; 32]) }, t);
        }
        assert_eq!(s.sessions().len(), SESSIONS);
    }

    #[test]
    fn removing_counts_at_once_and_for_one_account() {
        let (mut s, disk, t) = with(1);
        s.look(1, &desktop(1, KIM), Policy::default(), t, 1);
        let remove = |account: &str, viewer| ToService::Remove { ticket: 7, account: account.into(), viewer };
        // The broker reads the file again only when there is a new one.
        let answer = |was| match was {
            Was::Removed => vec![FromService::ListChanged, FromService::Removed { ticket: 7, was }],
            _ => vec![FromService::Removed { ticket: 7, was }],
        };
        assert_eq!(s.from_broker(remove(LEE, Some([1; 32])), t), answer(Was::NotThere));
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 1), says(Kind::Desktop));
        assert_eq!(s.from_broker(remove(KIM, Some([1; 32])), t), answer(Was::Removed));
        assert_eq!(disk.saved.borrow().last(), Some(&List::with(vec![entry(2, LEE)])));
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), t, 1), says(Kind::Other), "also before the broker reacts");
        *disk.full.borrow_mut() = true;
        assert_eq!(s.from_broker(remove(LEE, None), t), answer(Was::NotSaved));
        assert!(s.unsaved());
        assert_eq!(s.from_broker(remove(LEE, None), t), answer(Was::NotSaved), "off the list, but the file still has it");
        *disk.full.borrow_mut() = false;
        assert_eq!(s.from_broker(remove(LEE, None), t), answer(Was::Removed));
        assert_eq!((s.unsaved(), disk.saved.borrow().last()), (false, Some(&List::default())));
        assert_eq!(s.from_broker(remove(LEE, None), t), answer(Was::NotThere));
    }

    /// Whatever saves the list next saves the removal too, and the broker has to hear of it.
    #[test]
    fn a_removal_that_was_saved_late_is_told() {
        for by_a_new_viewer in [false, true] {
            let (mut s, disk, t) = with(1);
            *disk.full.borrow_mut() = true;
            let remove = ToService::Remove { ticket: 7, account: LEE.into(), viewer: None };
            assert_eq!(s.from_broker(remove, t), [FromService::Removed { ticket: 7, was: Was::NotSaved }]);
            assert_eq!((s.save(), s.unsaved()), (None, true), "still full");
            *disk.full.borrow_mut() = false;
            if by_a_new_viewer {
                s.look(1, &desktop(1, KIM), Policy::default(), t, 1);
            }
            assert_eq!((s.save(), s.unsaved()), (Some(FromService::ListChanged), false));
            assert!(disk.saved.borrow().last().unwrap().of(LEE).next().is_none());
        }
    }
}

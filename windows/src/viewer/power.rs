//! Power commands, the privacy screen and waking, on the viewer's side (docs/PROTOCOL.md §12): what the
//! menu offers, what the person is asked and told, and what a lost connection means after a command.

use crate::menu_model::{Cmd, PowerMenu};
use crate::power::*;
use crate::protocol::{ClientMsg, HostType};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// So long after a command, a connection that ends has ended because of it: a program with unsaved
/// work can hold a restart up for a while.
const BECAUSE: Duration = Duration::from_secs(600);

/// What the host offers, and what was asked of it.
#[derive(Default)]
pub struct HostPower {
    caps: Option<PowerCaps>,
    /// Its own screens are black now.
    hidden: bool,
    /// It is in a network of this computer, so it can be woken from here.
    near: bool,
    /// Which connection this is about.
    connection: u64,
    /// The last command that it accepted.
    accepted: Option<(Action, Instant)>,
}

/// Something in the menu that may wait for an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chosen {
    what: What,
    connection: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Do(Action),
    Hide(bool),
}

/// To ask before something happens over there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    pub text: String,
    pub yes: &'static str,
    /// Work can get lost.
    pub danger: bool,
}

/// What the end of a connection was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Restarting,
    Asleep,
    SignedOut,
    Off,
}

impl HostPower {
    /// A new connection. Whether its screens are still black, the host says itself: nothing is asked for
    /// again, because somebody may be using that computer by now.
    pub fn connected(&mut self) {
        *self = HostPower { connection: self.connection + 1, ..Default::default() };
    }

    /// `PowerCaps`. `near`: one of its cards is in a network of this computer (`wake_plan`).
    pub fn offered(&mut self, c: PowerCaps, near: bool) {
        (self.caps, self.near) = (Some(c), near);
    }

    /// The person is asked first: also where this computer couldn't wake it again.
    fn asks_first(&self, c: &PowerCaps, a: Action) -> bool {
        c.asks_first(a) || a == Action::Sleep && !self.near
    }

    pub fn menu(&self) -> Option<PowerMenu> {
        let c = self.caps.as_ref()?;
        let actions = Action::ALL.into_iter().filter(|a| c.has(*a)).map(|a| (a, self.asks_first(c, a))).collect::<Vec<_>>();
        let hidden = c.hides_screen().then_some(self.hidden);
        (!actions.is_empty() || hidden.is_some()).then_some(PowerMenu { actions, hidden })
    }

    fn question(&self, a: Action, host: &str, on: Option<HostType>) -> Option<Question> {
        self.caps.as_ref().filter(|c| self.asks_first(c, a))?;
        let unsaved = match on {
            Some(HostType::Linux) => "Programs there are closed without a question, and unsaved work can be lost.",
            _ => "Programs there are asked to close. If one has unsaved work, it can stop this, and you see its question here.",
        };
        let (title, text, yes) = match a {
            Action::Lock => (format!("Lock “{host}”?"), "You can't unlock it from here. Somebody has to sign in at that computer before you can use it again.".to_string(), "Lock"),
            Action::SignOut => (format!("Sign out of “{host}”?"), format!("{unsaved} Glide stops there with everything else, until somebody signs in at that computer again."), "Sign out"),
            Action::Restart => {
                // It locks before it restarts, and a locked computer rarely signs anybody in by itself.
                let back = if self.hidden {
                    "Its screen is hidden, so it locks first. Somebody will probably have to sign in at that computer before Glide works there again."
                } else {
                    "Glide connects again when it's back. If that computer asks for a password when it starts, somebody may have to sign in there first."
                };
                (format!("Restart “{host}”?"), format!("{unsaved}\n\n{back}"), "Restart")
            }
            Action::ShutDown => {
                let back = if !self.near { "Somebody has to switch it on again." } else { "Afterwards, somebody may have to switch it on again: not every computer can be woken when it is off." };
                (format!("Shut down “{host}”?"), format!("{unsaved}\n\n{back}"), "Shut down")
            }
            Action::Sleep => (format!("Put “{host}” to sleep?"), "This computer can’t wake it: that works only from the same network. Somebody has to wake it there before you can use it again.".to_string(), "Sleep"),
        };
        Some(Question { title, text, yes, danger: !matches!(a, Action::Lock | Action::Sleep) })
    }

    /// Before the privacy screen starts: what it doesn't do there. None: nothing to say.
    fn privacy_question(&self, host: &str) -> Option<Question> {
        let p = self.caps.as_ref()?.privacy;
        let has = |bit: u8| p & bit != 0;
        if !has(PRIVACY_PARTS_SHOW) && has(PRIVACY_LOCKS) && !has(PRIVACY_PASSWORD_UNKNOWN) {
            return None;
        }
        let mut text = vec!["Its own screens go black, and only you see the desktop.".to_string()];
        if has(PRIVACY_PARTS_SHOW) {
            text.push("Not everything is hidden: notifications, the Start menu and questions for an administrator still show there, above the black. While a program that runs as administrator is in front, the keyboard and mouse there work, too.".into());
        }
        let way_out = if has(PRIVACY_ENDS_ON_USE) { "Whoever uses the keyboard or mouse there" } else { "Whoever presses Esc or double-clicks there" };
        text.push(match (has(PRIVACY_LOCKS), has(PRIVACY_PASSWORD_UNKNOWN)) {
            (false, _) => format!("{way_out} gets the desktop as you left it: that computer can't lock itself, or it has no password."),
            (true, true) => format!("{way_out} takes it back, and it locks. That only helps if it has a password; Glide can't tell."),
            (true, false) => format!("{way_out} takes it back, and it locks."),
        });
        text.push("Sound still plays there.".into());
        Some(Question { title: format!("Hide the screen of “{host}”?"), text: text.join("\n\n"), yes: "Hide it", danger: false })
    }

    /// A command of the menu: what to ask first (None: nothing), and what a yes means. That is settled
    /// here, whatever happens until the answer.
    pub fn chosen(&self, c: Cmd, host: &str, on: Option<HostType>) -> (Option<Question>, Chosen) {
        let (question, what) = match c.power() {
            Some(a) => (self.question(a, host, on), What::Do(a)),
            None if self.hidden => (None, What::Hide(false)),
            None => (self.privacy_question(host), What::Hide(true)),
        };
        (question, Chosen { what, connection: self.connection })
    }

    /// After [`PRIVACY_NOT_LOCKED`]: the person has to know, and may try to lock it.
    pub fn not_locked(&self, host: &str) -> Option<(Question, Chosen)> {
        if self.caps.as_ref()?.actions & Action::Lock.bit() == 0 {
            return None; // it was said before the screens went black
        }
        let title = format!("“{host}” is NOT locked");
        let text = "Its screens show your desktop again, and locking it didn’t work. Anyone there can use it until it is locked.".into();
        Some((Question { title, text, yes: "Lock it now", danger: false }, Chosen { what: What::Do(Action::Lock), connection: self.connection }))
    }

    /// The person wants it: what to send. None: that connection is over, and the one there is now may
    /// be to another computer.
    pub fn confirmed(&self, c: Chosen) -> Option<ClientMsg> {
        if c.connection != self.connection {
            return None;
        }
        Some(match c.what {
            What::Do(a) => ClientMsg::PowerCommand { action: a.wire() },
            What::Hide(on) => ClientMsg::PrivacySwitch { on: u8::from(on) },
        })
    }

    /// Which connection there is, or was last.
    pub fn connection(&self) -> u64 {
        self.connection
    }

    /// The connection is still the one this was chosen for.
    pub fn stands(&self, c: Chosen) -> bool {
        c.connection == self.connection
    }

    /// Its answer to a command, for the person.
    pub fn answered(&mut self, action: u8, status: u8, host: Option<HostType>, now: Instant) -> Option<String> {
        let a = Action::from_wire(action)?;
        let the = HostType::the(host);
        if status == STATUS_OK {
            self.accepted = Some((a, now));
            return Some(match a {
                Action::Lock => format!("Locking {the}…"),
                Action::Sleep => format!("Putting {the} to sleep…"),
                Action::SignOut => format!("Signing out of {the}…"),
                Action::Restart => format!("Restarting {the}…"),
                Action::ShutDown => format!("Shutting {the} down…"),
            });
        }
        if self.accepted.is_some_and(|(b, _)| a == b) {
            self.accepted = None;
        }
        let what = a.name().to_lowercase();
        Some(match status {
            STATUS_NOT_ALLOWED => format!("“{}” isn’t allowed on {the}", a.name()),
            STATUS_NOT_POSSIBLE => format!("“{}” isn’t possible on {the}", a.name()),
            STATUS_NEEDS_PERMISSION => format!("{} needs permission for this. Allow it in the question on its screen, or there in System Settings → Privacy & Security → Automation. Then try again", capital(the)),
            _ => format!("{} didn’t {what}", capital(the)),
        })
    }

    /// `PrivacyState`, for the person. None: nothing new.
    pub fn privacy(&mut self, on: bool, reason: u8, host: Option<HostType>) -> Option<String> {
        let was = std::mem::replace(&mut self.hidden, on);
        let the = HostType::the(host);
        if on {
            return (!was).then(|| format!("The screens of {the} are black now; only you see the desktop"));
        }
        Some(match reason {
            PRIVACY_ASKED if was => format!("The screens of {the} show the desktop again"),
            PRIVACY_ASKED => return None,
            PRIVACY_ENDED_LOCALLY => format!("Somebody at {the} took it back. It is locked now"),
            PRIVACY_NOT_LOCKED => format!("{} is NOT locked: its screens show the desktop, and locking it didn’t work", capital(the)),
            PRIVACY_NO_GUARD if was => format!("The part of Glide that locks {the} after a crash stopped working, so it is locked now and its screens aren’t black any more"),
            PRIVACY_NO_GUARD => format!("Glide doesn’t hide the screen of {the}: the part that would lock it after a crash didn’t start there"),
            PRIVACY_NO_PASSWORD => format!("Glide doesn’t hide the screen of {the}: it is set not to ask for a password after locking"),
            PRIVACY_TAKEN_BACK => format!("Somebody at {the} took the screen back a short while ago. You can hide it again 10 minutes after that"),
            PRIVACY_LOCKED if was => format!("{} is locked, so its screens aren’t black any more", capital(the)),
            PRIVACY_LOCKED => format!("{} is locked: its screens show nothing of yours", capital(the)),
            PRIVACY_NOT_ALLOWED if was => format!("Hiding the screen was turned off on {the}. It is locked now"),
            PRIVACY_NOT_ALLOWED => format!("Hiding the screen isn’t allowed on {the}"),
            _ if was => format!("The screens of {the} couldn’t be kept black, so it was locked"),
            _ => format!("The screens of {the} can’t be made black now"),
        })
    }

    /// The connection is lost: because of what?
    pub fn ended(&self, now: Instant) -> Option<Ended> {
        let (a, at) = self.accepted?;
        if now.saturating_duration_since(at) > BECAUSE {
            return None;
        }
        match a {
            Action::Lock => None,
            Action::Sleep => Some(Ended::Asleep),
            Action::SignOut => Some(Ended::SignedOut),
            Action::Restart => Some(Ended::Restarting),
            Action::ShutDown => Some(Ended::Off),
        }
    }

    /// Connecting from here wakes it.
    pub fn wakes(&self) -> bool {
        self.near
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

impl Ended {
    /// The line above "not connected". `wakes`: connecting can wake it.
    pub fn line(self, host: &str, wakes: bool) -> String {
        match self {
            Ended::Asleep if wakes => format!("{host} is asleep. Connecting wakes it."),
            Ended::Asleep => format!("{host} is asleep."),
            Ended::SignedOut => format!("You signed out of {host}. Somebody has to sign in there first."),
            Ended::Off => format!("{host} is shut down."),
            Ended::Restarting => format!("{host} hasn’t come back after the restart. Somebody may have to sign in there first."),
        }
    }
}

/// The cards kept for a computer.
pub fn saved_cards(c: &crate::config::Config, pin_target: &str) -> Vec<Card> {
    c.wake.get(pin_target).into_iter().flatten().filter_map(Card::from_json).collect()
}

/// Keeps what a host says about its cards, for every address it is paired under; none = forgets them.
pub fn save_cards(c: &mut crate::config::Config, pin_target: &str, cards: &[Card]) {
    let mut places = c.places(pin_target);
    if places.is_empty() {
        places.push(pin_target.into());
    }
    for place in places {
        if cards.is_empty() {
            c.wake.remove(&place);
        } else {
            c.wake.insert(place, cards.iter().map(|c| c.to_json()).collect());
        }
    }
}

/// "Wake" in the list of computers: does it for a while in the background. What to say about it.
pub fn wake_now(name: &str, cards: Vec<Card>) -> (String, String) {
    const TIMES: u32 = 6;
    let plan = wake_plan(&networks(), &cards);
    if plan.is_empty() {
        let text = format!("This computer isn’t in the same network as “{name}”. A computer can only be woken from its own network, for example at home or in the same office.");
        return (format!("Can’t wake “{name}” from here"), text);
    }
    let send = move || {
        for _ in 0..TIMES {
            if let Err(e) = send_wake(&plan) {
                crate::viewer_log!("wake: nothing could be sent: {e}");
            }
            std::thread::sleep(WAKE_EVERY);
        }
    };
    let _ = std::thread::Builder::new().name("glide-wake".into()).spawn(send);
    let text = format!("It can take a minute until it answers. Connecting wakes it as well, so you can simply connect.\n\nIf it doesn’t wake up: {}", wake_advice(&cards));
    (format!("Waking “{name}”"), text)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// It may answer yet.
    Waiting,
    Waking,
    /// It hasn't answered in all that time.
    GaveUp,
}

/// Wakes a computer that doesn't answer, on a thread of its own, until this is dropped.
pub struct Waker {
    inner: Arc<(Mutex<(Phase, bool)>, Condvar)>,
}

/// The times, shorter in tests.
#[derive(Clone, Copy)]
pub struct Pace {
    pub after: Duration,
    pub every: Duration,
    pub limit: Duration,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace { after: WAKE_AFTER, every: WAKE_EVERY, limit: WAKE_LIMIT }
    }
}

impl Waker {
    /// `send`: one round of packets. `changed`: the phase is another one now.
    pub fn start(pace: Pace, send: impl Fn() -> Result<(), String> + Send + 'static, changed: impl Fn(Phase) + Send + 'static) -> Waker {
        let inner = Arc::new((Mutex::new((Phase::Waiting, false)), Condvar::new()));
        let w = Waker { inner: inner.clone() };
        let run = move || {
            // False: not wanted any more.
            let wait = |d: Duration| !inner.1.wait_timeout_while(inner.0.lock().unwrap(), d, |s| !s.1).unwrap().0 .1;
            let phase = |p: Phase| {
                let mut s = inner.0.lock().unwrap();
                s.0 = p;
                // Under the lock: after the drop, nothing is said any more.
                if !s.1 {
                    changed(p);
                }
            };
            if !wait(pace.after) {
                return;
            }
            phase(Phase::Waking);
            let end = Instant::now() + pace.limit;
            let mut said = false;
            while Instant::now() < end {
                match send() {
                    Ok(()) if !said => crate::viewer_log!("wake: asked the computer to wake up"),
                    Err(e) if !said => crate::viewer_log!("wake: nothing could be sent: {e}"),
                    _ => {}
                }
                said = true;
                if !wait(pace.every) {
                    return;
                }
            }
            phase(Phase::GaveUp);
        };
        let _ = std::thread::Builder::new().name("glide-wake".into()).spawn(run);
        w
    }

    pub fn phase(&self) -> Phase {
        self.inner.0.lock().unwrap().0
    }
}

impl Drop for Waker {
    fn drop(&mut self) {
        self.inner.0.lock().unwrap().1 = true;
        self.inner.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(actions: u8, flags: u8, privacy: u8) -> PowerCaps {
        PowerCaps { actions, flags, privacy, cards: Vec::new() }
    }

    fn host(c: PowerCaps) -> HostPower {
        let mut h = HostPower::default();
        h.offered(c, true);
        h
    }

    #[test]
    fn the_menu_has_what_the_host_offers() {
        assert_eq!(HostPower::default().menu(), None);
        assert_eq!(host(caps(0, 0, 0)).menu(), None);
        let m = host(caps(0b1011, UNLOCKS, PRIVACY_AVAILABLE)).menu().unwrap();
        assert_eq!(m, PowerMenu { actions: vec![(Action::Lock, false), (Action::Sleep, false), (Action::Restart, true)], hidden: Some(false) });
        let m = host(caps(1, 0, 0)).menu().unwrap();
        assert_eq!(m, PowerMenu { actions: vec![(Action::Lock, true)], hidden: None }, "nobody could unlock it from here");
    }

    #[test]
    fn asks_before_work_can_get_lost() {
        let h = host(caps(0b11111, UNLOCKS, 0));
        for a in Action::ALL {
            assert_eq!(h.question(a, "Studio", None).map(|q| q.danger), matches!(a, Action::SignOut | Action::Restart | Action::ShutDown).then_some(true), "{a:?}");
        }
        assert!(host(caps(0b11111, 0, 0)).question(Action::Lock, "Studio", None).unwrap().text.contains("can't unlock it from here"));
    }

    #[test]
    fn says_what_cannot_be_undone_from_here() {
        let (mut h, linux) = (host(caps(0b11111, UNLOCKS, 0)), Some(HostType::Linux));
        assert!(h.question(Action::ShutDown, "Studio", None).unwrap().text.contains("not every computer can be woken"));
        h.offered(caps(0b11111, UNLOCKS, 0), false);
        assert!(h.question(Action::ShutDown, "Studio", None).unwrap().text.ends_with("Somebody has to switch it on again."));
        let sleep = h.question(Action::Sleep, "Studio", None).unwrap();
        assert!(sleep.text.contains("only from the same network") && !sleep.danger);
        assert_eq!(h.menu().unwrap().actions[1], (Action::Sleep, true));
        assert!(!h.wakes());
        for a in [Action::SignOut, Action::Restart, Action::ShutDown] {
            assert!(h.question(a, "Studio", linux).unwrap().text.contains("closed without a question"), "nothing can stop it on Linux");
            assert!(h.question(a, "Studio", Some(HostType::Windows)).unwrap().text.contains("asked to close"));
        }
    }

    #[test]
    fn a_restart_behind_a_hidden_screen_needs_somebody_there() {
        let mut h = host(caps(0b11111, UNLOCKS, PRIVACY_AVAILABLE | PRIVACY_LOCKS));
        let says = |h: &HostPower| h.chosen(Cmd::PowerRestart, "Studio", None).0.unwrap().text.contains("will probably have to sign in at that computer before Glide works there again");
        assert!(!says(&h));
        h.privacy(true, 0, None);
        assert!(says(&h));
        h.privacy(false, PRIVACY_ASKED, None);
        assert!(!says(&h));
    }

    #[test]
    fn says_what_the_privacy_screen_does_not_do() {
        let ask = |p: u8| host(caps(0, 0, PRIVACY_AVAILABLE | p)).privacy_question("Studio").map(|q| q.text);
        assert_eq!(ask(PRIVACY_LOCKS | PRIVACY_IGNORES_LOCAL), None, "nothing to add");
        let windows = ask(PRIVACY_LOCKS | PRIVACY_PARTS_SHOW | PRIVACY_PASSWORD_UNKNOWN).unwrap();
        assert!(windows.contains("notifications, the Start menu") && windows.contains("if it has a password") && windows.contains("presses Esc"), "{windows}");
        assert!(ask(0).unwrap().contains("as you left it"));
        assert!(ask(PRIVACY_ENDS_ON_USE).unwrap().contains("uses the keyboard or mouse"));
    }

    #[test]
    fn an_open_computer_is_said_clearly() {
        let mut h = host(caps(Action::Lock.bit(), 0, PRIVACY_AVAILABLE));
        h.privacy(true, 0, None);
        assert!(h.privacy(false, PRIVACY_NOT_LOCKED, None).unwrap().contains("NOT locked"));
        let (q, chosen) = h.not_locked("Studio").unwrap();
        assert_eq!((q.title.as_str(), q.yes), ("“Studio” is NOT locked", "Lock it now"));
        assert_eq!(h.confirmed(chosen), Some(ClientMsg::PowerCommand { action: Action::Lock.wire() }));
        assert!(host(caps(0, 0, PRIVACY_AVAILABLE)).not_locked("Studio").is_none(), "it can't lock itself");
        for why in [PRIVACY_NO_GUARD, PRIVACY_NO_PASSWORD] {
            assert!(h.privacy(false, why, None).unwrap().contains("doesn’t hide the screen"));
        }
    }

    #[test]
    fn a_new_connection_starts_with_what_the_host_says() {
        let mut h = host(caps(0, 0, PRIVACY_AVAILABLE));
        assert!(h.privacy(true, 0, None).is_some());
        h.connected();
        h.offered(caps(0, 0, PRIVACY_AVAILABLE), true);
        assert_eq!(h.menu().unwrap().hidden, Some(false));
        assert!(h.privacy(true, 0, None).unwrap().contains("black now"), "the host kept it for this viewer");
        assert!(h.privacy(false, PRIVACY_ENDED_LOCALLY, None).unwrap().contains("locked now"));
        assert!(h.privacy(false, PRIVACY_TAKEN_BACK, None).unwrap().contains("10 minutes"));
    }

    #[test]
    fn a_yes_counts_for_what_was_asked() {
        let mut h = host(caps(0b11111, 0, PRIVACY_AVAILABLE));
        let (q, restart) = h.chosen(Cmd::PowerRestart, "Studio", None);
        assert_eq!(q.unwrap().title, "Restart “Studio”?");
        let hide = h.chosen(Cmd::TogglePrivacy, "Studio", None).1;
        // Its state changes while the question is there.
        h.privacy(true, 0, None);
        assert_eq!(h.confirmed(hide), Some(ClientMsg::PrivacySwitch { on: 1 }));
        assert_eq!(h.confirmed(restart), Some(ClientMsg::PowerCommand { action: Action::Restart.wire() }));
        let (q, show) = h.chosen(Cmd::TogglePrivacy, "Studio", None);
        assert_eq!((q, h.confirmed(show)), (None, Some(ClientMsg::PrivacySwitch { on: 0 })));
        // Another connection, perhaps to another computer.
        h.connected();
        assert_eq!(h.confirmed(restart), None);
        assert!(!h.stands(restart));
    }

    #[test]
    fn a_lost_connection_after_a_command() {
        let now = Instant::now();
        let mut h = host(caps(0b11111, 0, 0));
        assert_eq!(h.ended(now), None);
        for (a, e) in [(Action::Lock, None), (Action::Sleep, Some(Ended::Asleep)), (Action::Restart, Some(Ended::Restarting)), (Action::ShutDown, Some(Ended::Off)), (Action::SignOut, Some(Ended::SignedOut))] {
            h.answered(a.wire(), STATUS_OK, None, now).unwrap();
            assert_eq!(h.ended(now + Duration::from_secs(30)), e);
            assert_eq!(h.ended(now + BECAUSE + Duration::from_secs(1)), None, "long ago");
        }
        // It didn't work after all.
        assert!(h.answered(Action::SignOut.wire(), STATUS_FAILED, None, now).unwrap().contains("didn’t sign out"));
        assert_eq!(h.ended(now), None);
        assert_eq!(h.answered(200, STATUS_OK, None, now), None, "an unknown one");
    }

    #[test]
    fn wakes_until_it_is_dropped() {
        let (tx, rx) = std::sync::mpsc::channel();
        let ms = Duration::from_millis;
        let start = |limit| {
            let (a, b) = (tx.clone(), tx.clone());
            Waker::start(Pace { after: ms(20), every: ms(20), limit }, move || a.send(None).map_err(|e| e.to_string()), move |p| {
                let _ = b.send(Some(p));
            })
        };
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let w = start(ms(5000));
        assert_eq!(w.phase(), Phase::Waiting);
        assert_eq!((next(), next(), next()), (Some(Phase::Waking), None, None));
        drop(w);
        std::thread::sleep(ms(60));
        while rx.try_recv().is_ok() {}
        std::thread::sleep(ms(60));
        assert!(rx.try_recv().is_err(), "no more packets");
        let w = start(ms(30));
        while next() != Some(Phase::GaveUp) {}
        assert_eq!(w.phase(), Phase::GaveUp);
    }
}

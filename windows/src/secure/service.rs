//! What the service that runs as SYSTEM does with the broker's messages and with what it sees itself
//! (docs/design/SECURE_DESKTOP.md, "Who checks what"). Without I/O: `win::service` asks Windows and
//! moves the bytes.
//!
//! It also decides when the helper runs in the user's session, and which window's pictures may leave it.

use super::again::{Again, Do, News, Seen, GONE};
use super::guesses::{Guesses, Pause, Place};
use super::broker::{display_name, Allowed, Key, Session};
use super::hands::LATE;
use super::helper::{Program, View};
use super::pipe_b::{FromService, Tick, ToService, Was};
use super::pipe_c::{Closed, FromWindow, ToWindow};
use super::setup::Setup;
use super::pipe_h::{Before, FromHelper, Text, ToHelper};
use super::store::List;
use super::watch::{self, Facts, Helper, Notice, PastClock, Policy};
use super::wire::{Access, Button, Input, Kind, Screen, Why};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

/// How often it looks while an allowed viewer is connected. Windows' notices come on top.
pub const LOOK_EVERY: Duration = Duration::from_millis(250);
/// A look that took longer says nothing about the screen now. In ms.
const LOOK_TIME: Tick = 1000;
/// So long someone still counts as signed in while Windows gives no answer about them.
const NO_ANSWER: Tick = 5000;
/// What the helper saw counts for this long. In ms.
const VIEW_AGE: Tick = 1000;
/// A helper that says nothing for so long hangs, or never started. In ms.
const SILENT: Tick = 5000;
/// The key at the clock is pressed at most once in this time, whatever the broker says. In ms.
const PRESS_AGAIN: Tick = 2000;
/// After Ctrl+Alt+Del, Windows has the sign-in field ready within this time. In ms.
const FIELD_COMES: Tick = 500;
/// A secure screen that was closed for less than this is still the same use, for the event log. In ms.
const SAME_USE: Tick = 5000;
/// More sessions than a PC ever has at its screen. A broker that names more is broken.
const SESSIONS: usize = 16;

/// In `notes`, beside those of `Again::saved`.
const LEFT_OVER: u32 = 4;
const IN_A_PROMPT: u32 = 8;
/// So long after a try to keep the notes comes the next one. In ms.
const KEEP_AGAIN: Tick = 1000;

/// The notes as they were last kept.
pub struct Kept {
    notes: BTreeMap<Session, u32>,
    next: Tick,
    failing: bool,
}

impl Kept {
    pub fn new(notes: BTreeMap<Session, u32>) -> Kept {
        Kept { notes, next: 0, failing: false }
    }

    /// When to call `keep`, if something is new.
    pub fn due(&self, notes: &BTreeMap<Session, u32>) -> Option<Tick> {
        (*notes != self.notes).then_some(self.next)
    }

    /// Keeps them, unless they are the same or the last try has only just failed. What it returns belongs in the event log.
    pub fn keep(&mut self, notes: BTreeMap<Session, u32>, now: Tick, write: impl FnOnce(&BTreeMap<Session, u32>) -> Result<(), String>) -> Option<String> {
        if self.due(&notes).is_none_or(|t| now < t) {
            return None;
        }
        match write(&notes) {
            Ok(()) => {
                *self = Kept::new(notes);
                None
            }
            Err(e) => {
                self.next = now + KEEP_AGAIN;
                (!std::mem::replace(&mut self.failing, true)).then_some(e)
            }
        }
    }
}

/// Until it works, and at most `tries` times. What the last one said.
pub fn patiently<T, E>(tries: u32, mut wait: impl FnMut(), mut once: impl FnMut() -> Result<T, E>) -> Result<T, E> {
    let mut last = once();
    for _ in 1..tries {
        if last.is_ok() {
            break;
        }
        wait();
        last = once();
    }
    last
}

/// So long after a try of `UntilItWorks` comes the next one.
const TRY_AGAIN: Duration = Duration::from_secs(5);

/// Something that is done once, by whoever needs it. If it fails, whoever needs it later tries again.
#[derive(Default)]
pub struct UntilItWorks {
    done: bool,
    next: Option<Instant>,
}

impl UntilItWorks {
    pub const fn new() -> UntilItWorks {
        UntilItWorks { done: false, next: None }
    }

    /// Whether it has worked. `once` does it, unless it has worked or was tried just now. `now` is asked again after it: a try
    /// can take longer than the pause, and the next one mustn't follow at once.
    pub fn done(&mut self, now: impl Fn() -> Instant, once: impl FnOnce() -> bool) -> bool {
        if !self.done && self.next.is_none_or(|t| now() >= t) {
            self.done = once();
            self.next = Some(now() + TRY_AGAIN);
        }
        self.done
    }
}

/// Removals that wait for the disk. A broker that sends more is broken.
const REMOVALS: usize = 64;

struct Watched {
    /// The broker's number for it.
    watch: u32,
    viewer: Key,
    alive: Tick,
    /// `last_used` was written for this connection.
    noted: bool,
    /// The helper has to look, by the last look here.
    needs_helper: bool,
    /// What only the service can do for the viewer. The next look decides.
    wish: Option<Wish>,
    /// Input was dropped, and the viewer hasn't said yet that it knows.
    dropping: bool,
    /// The helper has said that no secure screen is up, and nothing has spoken against it since. It belongs to this
    /// connection, so whatever isn't known here (after a restart, for a new viewer) isn't confirmed.
    confirmed: bool,
    /// When something last spoke against it. What the helper saw before that doesn't count.
    doubt: Tick,
    /// Since when the service itself sees a secure screen, or the program for one.
    secure_since: Option<Tick>,
    /// When Ctrl+Alt+Del went out for it.
    attention: Option<Tick>,
    /// The viewer heard that the PC couldn't be locked again.
    told: bool,
    /// Its name and the account, once it was found on the list.
    who: String,
    used: Option<Used>,
}

/// A viewer has access to a secure screen: for the event log.
#[derive(Clone, Copy)]
struct Used {
    kind: Kind,
    since: Tick,
    last: Tick,
    input: bool,
}

impl Watched {
    /// It has gone, or the screen has.
    fn end_use(&mut self) -> Option<String> {
        let u = self.used.take()?;
        let seconds = u.last.saturating_sub(u.since).div_ceil(1000);
        Some(format!("{} used {} for {seconds} s and sent {}.", self.who, screen_name(u.kind), if u.input { "input" } else { "no input" }))
    }
}

fn screen_name(k: Kind) -> &'static str {
    match k {
        Kind::Prompt => "administrator prompts",
        _ => "the lock screen",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wish {
    /// The sign-in field instead of the clock.
    SignIn,
    /// Ctrl+Alt+Del in this window, and when the broker passed it on.
    Attention(u64, Tick),
}

/// The helper that runs now. There is one at most: only one session is at the PC's screen.
struct Running {
    session: Session,
    /// Since when it runs, or when it last said something.
    heard: Tick,
    saw: Option<(Tick, View)>,
    /// The window whose pictures it may send; 0: none. None: it has to be told, whatever it is.
    showing: Option<u64>,
    /// Where that window is.
    place: Place,
    /// It was asked to clear the prompt in front, which was behind the lock screen before (`HalfTyped`).
    came_back: bool,
    /// The attempt whose code it shows.
    code: Option<(Text, u32)>,
    /// By its last word it had a window open. If it goes now, the input for that window may be lost.
    open: bool,
    /// The broker still reads the picture of this window; 0: it reads none.
    reading: u64,
    field: Field,
}

/// What viewers have typed in the helper's session, as far as the service knows. The helper is asked with `Clear`, and until
/// it has answered that the field is clean, no picture leaves: also not one that was on its way before the question.
struct Field {
    /// The number of the last question.
    asked: u32,
    clean: Option<bool>,
    /// Without an answer: something can be there from before the question.
    before: bool,
    /// Keys went to the helper after the question.
    typed: bool,
}

impl Field {
    fn dirty(&self) -> bool {
        self.typed || self.clean.map_or(self.before, |clean| !clean)
    }
}

/// A prompt with something in its field that a viewer typed. The helper remembers one field only. When the PC is locked, that is
/// the lock screen's, and what becomes of that one says nothing about the prompt, which comes back after it.
struct HalfTyped {
    /// Its process. None: whichever comes first, because this is from before the service started.
    pid: Option<u32>,
    /// The lock screen came after that, or the helper has cleared another field since. So it doesn't know about this one any more.
    behind: bool,
}

/// When the helper may start again. One that fails at once would otherwise start every second, without end.
pub struct Restart {
    began: Tick,
    next: Tick,
    pause: Tick,
}

/// The pause from one start to the next in ms: at first, and at most. A helper that ran for the longest one
/// before it failed starts with the first one again.
const PAUSE: (Tick, Tick) = (1000, 30_000);

impl Default for Restart {
    fn default() -> Self {
        Restart { began: 0, next: 0, pause: PAUSE.0 }
    }
}

impl Restart {
    pub fn may(&self, now: Tick) -> bool {
        now >= self.next
    }
    pub fn began(&mut self, now: Tick) {
        (self.began, self.next) = (now, now + PAUSE.0);
    }
    /// It couldn't start, ended or hung.
    pub fn failed(&mut self, now: Tick) {
        if now.saturating_sub(self.began) >= PAUSE.1 {
            self.pause = PAUSE.0;
        }
        self.next = self.began + self.pause;
        self.pause = (self.pause * 2).min(PAUSE.1);
    }
    /// It did its work, and isn't needed any more.
    pub fn done(&mut self) {
        self.pause = PAUSE.0;
    }
}

/// What a write to the file has in it that somebody waits for.
#[derive(Default)]
struct Removals {
    /// These viewers are off the list of an account, and the file still has them.
    gone: BTreeSet<(String, Key)>,
    /// The broker's numbers for the answers.
    tickets: Vec<u32>,
    /// And the attempt whose viewer this write puts there.
    allowed: Option<u64>,
}

pub struct Service {
    list: List,
    /// The list has something that no write has taken yet.
    unsaved: bool,
    removals: Removals,
    /// The write that is on its way, with its removals.
    writing: Option<Removals>,
    watched: HashMap<Session, Watched>,
    /// Who is signed in, as the broker knows it.
    signed_in: BTreeMap<Session, String>,
    /// Those of them that Windows last gave no answer about, and since when.
    unanswered: BTreeMap<Session, Tick>,
    at_the_screen: Option<Session>,
    helper: Option<Running>,
    to_helper: Vec<ToHelper>,
    /// When the key at the clock was last pressed in a session. Also for a viewer that has gone since.
    pressed: BTreeMap<Session, Tick>,
    /// Here something that a viewer typed can still be in a field, and no helper runs that knows about it. The next one
    /// clears it before anybody sees it.
    left_over: BTreeSet<Session>,
    half_typed: BTreeMap<Session, HalfTyped>,
    /// Until when a helper has watched there for somebody at the PC.
    seen: BTreeMap<Session, Tick>,
    /// The helper that was told to end, by its session and the number of the question. It has the last word about the field.
    ending: Option<(Session, u32)>,
    /// The number of the last question to any helper.
    asked: u32,
    again: Again,
    guesses: Guesses,
    setup: Setup,
    log: Vec<String>,
}

impl Service {
    /// `kept`: what `notes` had when the service last ran.
    pub fn new(list: List, kept: &BTreeMap<Session, u32>, now: Tick) -> Self {
        let again = Again::new(kept, now);
        let left_over = kept.iter().filter(|(_, n)| *n & LEFT_OVER != 0).map(|(s, _)| *s).collect();
        let half_typed = kept.iter().filter(|(_, n)| *n & IN_A_PROMPT != 0).map(|(s, _)| (*s, HalfTyped { pid: None, behind: true })).collect();
        Service { list, unsaved: false, removals: Removals::default(), writing: None, watched: HashMap::new(), signed_in: BTreeMap::new(), unanswered: BTreeMap::new(), at_the_screen: None, helper: None, to_helper: vec![], pressed: BTreeMap::new(), left_over, half_typed, seen: BTreeMap::new(), ending: None, asked: 0, again, guesses: Guesses::default(), setup: Setup::default(), log: vec![] }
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
        self.writing = Some(Removals { allowed: self.setup.saving(), ..std::mem::take(&mut self.removals) });
        Some(self.list.clone())
    }

    /// The write is over. After one that failed, the caller tries again every now and then, and before the
    /// service stops: a viewer that was taken off the list must not be on it again after that.
    ///
    /// The broker reads the file, so it hears of every new one, and only then. Until a removal is in the
    /// file, it goes on showing the viewer as allowed, which is what the PC would do after a restart.
    pub fn written(&mut self, ok: bool, now: Tick) -> Vec<FromService> {
        let Some(r) = self.writing.take() else { return vec![] };
        if !ok {
            self.unsaved = true;
            self.removals.gone.extend(r.gone);
        }
        let was = if ok { Was::Removed } else { Was::NotSaved };
        let answers = r.tickets.into_iter().map(|ticket| FromService::Removed { ticket, was });
        if let Some(conn) = r.allowed {
            self.setup.saved(conn, ok, &mut self.list, now);
        }
        // The broker has to read the file before it hears that a viewer is in it.
        ok.then_some(FromService::ListChanged).into_iter().chain(answers).chain(self.setup_says()).collect()
    }

    /// For the end of the service: what the file must have, if it doesn't have it for sure.
    pub fn last_write(&mut self) -> Option<&List> {
        // Nobody can finish that any more.
        self.setup.gone(&mut self.list);
        self.unsaved |= self.setup.take_changed();
        (self.unsaved || self.writing.is_some()).then_some(&self.list)
    }

    /// The broker is gone, or a new one came.
    pub fn broker_gone(&mut self) {
        self.log.extend(self.watched.values_mut().filter_map(Watched::end_use));
        self.watched.clear();
        self.signed_in.clear();
        self.unanswered.clear();
        self.at_the_screen = None;
        // Its removals stay, but nobody waits for the answers any more.
        self.removals.tickets.clear();
        if let Some(w) = &mut self.writing {
            w.tickets.clear();
        }
        self.setup.broker_gone(&mut self.list);
        self.unsaved |= self.setup.take_changed();
    }

    // ---- set-up ----

    /// An administrator's set-up window is there, in this session. `by`: who that is, as a SID. `label`: what people call the
    /// account that is signed in. The caller asks Windows for everything but the first message.
    pub fn window_opens(&mut self, session: Session, by: &str, label: &str, f: &Facts, policy: Policy, broker: bool, now: Tick) -> Vec<FromService> {
        let account = watch::served(session, f).filter(|_| f.locked == Some(false));
        match account {
            _ if self.setup.session().is_some() => self.setup.refuse(Closed::Busy),
            _ if !policy.allows() => self.setup.refuse(Closed::Policy),
            None => self.setup.refuse(Closed::NotAtThePc),
            _ if !broker => self.setup.refuse(Closed::NoBroker),
            Some(account) => self.setup.open(session, account, label, by, &self.list, now),
        }
        self.setup_says()
    }

    pub fn from_window(&mut self, m: FromWindow, now: Tick) -> Vec<FromService> {
        match m {
            FromWindow::Typed { n, code, may } => self.setup.typed(n, code, may, &mut self.list, now),
            FromWindow::Screen { mine } => self.setup.on_screen(mine, &mut self.list, now),
            FromWindow::Cancel => self.setup.cancel(&mut self.list),
            FromWindow::Hello { .. } => {}
        }
        self.setup_says()
    }

    pub fn window_gone(&mut self) -> Vec<FromService> {
        self.setup.gone(&mut self.list);
        self.setup_says()
    }

    /// The session with the open window, to look at every `LOOK_EVERY`.
    pub fn window(&self) -> Option<Session> {
        self.setup.session()
    }

    /// Whether set-up may go on there.
    pub fn look_at_window(&mut self, f: &Facts, policy: Policy, now: Tick) -> Vec<FromService> {
        let Some(session) = self.setup.session() else { return vec![] };
        if !policy.allows() {
            self.setup.close(Closed::Policy, &mut self.list);
        } else if watch::served(session, f) != self.setup.account() || f.locked != Some(false) {
            self.setup.close(Closed::NotAtThePc, &mut self.list);
        }
        self.setup.tick(&mut self.list, now);
        self.setup_says()
    }

    pub fn take_to_window(&mut self) -> Vec<ToWindow> {
        self.setup.take_to_window()
    }

    fn setup_says(&mut self) -> Vec<FromService> {
        self.unsaved |= self.setup.take_changed();
        self.setup.take_to_broker()
    }

    /// Who is signed in now, as Windows says. The broker hears what changed. It opens a pipe for each session
    /// to this account only, so first come those that are gone.
    ///
    /// None: Windows gave no answer, about this session or about all. Then what it said before counts for a few
    /// seconds more (`NO_ANSWER`): one failed question mustn't cut anyone off, and an error that never ends
    /// mustn't keep someone signed in who has gone.
    pub fn signed_in(&mut self, now: Option<BTreeMap<Session, Option<String>>>, at_the_screen: Option<Session>, at: Tick) -> Vec<FromService> {
        let before = std::mem::take(&mut self.signed_in);
        let since = std::mem::take(&mut self.unanswered);
        // Forgotten only when Windows itself says that nobody is signed in there any more.
        if let Some(now) = &now {
            self.pressed.retain(|s, _| now.contains_key(s));
            self.left_over.retain(|s| now.contains_key(s));
            self.half_typed.retain(|s, _| now.contains_key(s));
            self.seen.retain(|s, _| now.contains_key(s));
            self.again.signed_in(|s| now.contains_key(&s));
            self.guesses.signed_in(|s| now.contains_key(&s));
        }
        let now = now.unwrap_or_else(|| before.keys().map(|s| (*s, None)).collect());
        for (session, account) in now {
            let account = account.or_else(|| {
                let first = since.get(&session).copied().unwrap_or(at);
                let account = before.get(&session).filter(|_| at.saturating_sub(first) < NO_ANSWER)?;
                self.unanswered.insert(session, first);
                Some(account.clone())
            });
            self.signed_in.extend(account.map(|a| (session, a)));
        }
        let here = at_the_screen.filter(|_| self.at_the_screen != at_the_screen).map(|session| FromService::AtTheScreen { session });
        self.at_the_screen = at_the_screen;
        let now = &self.signed_in;
        let gone = before.iter().filter(|(s, a)| now.get(s) != Some(a)).map(|(s, _)| FromService::SignedIn { session: *s, account: None });
        let new = now.iter().filter(|(s, a)| before.get(s) != Some(a)).map(|(s, a)| FromService::SignedIn { session: *s, account: Some(a.clone()) });
        here.into_iter().chain(gone).chain(new).collect()
    }

    /// Windows gave no answer about somebody: ask again soon.
    pub fn unanswered(&self) -> bool {
        !self.unanswered.is_empty()
    }

    pub fn from_broker(&mut self, m: ToService, now: Tick) -> Vec<FromService> {
        match m {
            // The caller has checked the version.
            ToService::Hello { .. } => vec![],
            ToService::Viewer { session, watch, viewer: Some(viewer) } => {
                if self.watched.len() < SESSIONS || self.watched.contains_key(&session) {
                    // A helper that runs goes on until the next look, which decides.
                    let needs_helper = self.watched.get(&session).is_some_and(|w| w.needs_helper);
                    let w = Watched { watch, viewer, alive: now, noted: false, needs_helper, wish: None, dropping: false, confirmed: false, doubt: now, secure_since: None, attention: None, told: false, who: String::new(), used: None };
                    let before = self.watched.insert(session, w);
                    self.log.extend(before.and_then(|mut w| w.end_use()));
                    self.again.alive(session, now);
                }
                // The keys that clear the field for it can close the message about a wrong password as well.
                self.guesses.message_gone(session);
                // The new viewer gets a picture from the start, after the next look.
                if let Some(h) = self.helper.as_mut().filter(|h| h.session == session) {
                    h.showing = None;
                    // It starts with nothing dropped, and without what the one before had typed.
                    self.ask(Before::Known);
                    self.to_helper.push(ToHelper::DropSeen);
                }
                vec![]
            }
            ToService::Viewer { session, viewer: None, .. } => {
                self.log.extend(self.watched.remove(&session).and_then(|mut w| w.end_use()));
                vec![]
            }
            ToService::Alive { session, watch } => match self.watched.get_mut(&session) {
                Some(w) if w.watch == watch => {
                    w.alive = now;
                    self.again.alive(session, now);
                    vec![]
                }
                // Nobody looks at the screen for this viewer, so the broker mustn't rely on what it heard.
                _ => vec![unwatched(session, watch, now)],
            },
            ToService::Taken { session, prompt } => {
                // The answer for an earlier helper's picture has another number.
                if let Some(h) = self.helper.as_mut().filter(|h| h.session == session && h.reading != 0 && h.reading == prompt) {
                    h.reading = 0;
                    self.to_helper.push(ToHelper::Taken);
                }
                vec![]
            }
            ToService::ShowSignIn { session, watch } => {
                if let Some(wait) = self.guesses.refused(session, now) {
                    return self.watched.get(&session).filter(|w| w.watch == watch).map(|_| FromService::Dropped { session, watch, wait }).into_iter().collect();
                }
                if let Some(w) = self.watched.get_mut(&session).filter(|w| w.watch == watch) {
                    w.wish = Some(Wish::SignIn);
                }
                vec![]
            }
            ToService::Input { session, watch, prompt, at, input } => {
                let Some(w) = self.watched.get_mut(&session).filter(|w| w.watch == watch && !w.dropping) else { return vec![] };
                // Until Windows has the field ready, the first letters of a password would get lost, and Enter behind
                // them would cost an attempt.
                let field_comes = matches!(w.wish, Some(Wish::Attention(..))) || w.attention.is_some_and(|t| now.saturating_sub(t) < FIELD_COMES);
                if field_comes && matches!(input, Input::Pointer { .. }) {
                    return vec![];
                }
                // The latest look found this window, and this viewer may use it. The helper checks what is in front now.
                let open = self.helper.as_ref().filter(|h| prompt != 0 && h.session == session && h.showing == Some(prompt)).map(|h| h.place);
                // Only the lock screen asks for it. The broker knows that too, but it isn't believed.
                let attention = |p| input != Input::SecureAttention || p == Place::Lock && now.saturating_sub(at) <= LATE;
                let Some(place) = open.filter(|p| !field_comes && attention(*p)) else {
                    w.dropping = true;
                    return vec![FromService::Dropped { session, watch, wait: 0 }];
                };
                // Ctrl+Alt+Del tries no password.
                let wait = if input == Input::SecureAttention { self.guesses.refused(session, now).map_or(Ok(()), Err) } else { self.guesses.input(session, place, &input, now) };
                if let Err(wait) = wait {
                    w.dropping = true;
                    return vec![FromService::Dropped { session, watch, wait }];
                }
                // Here and not before: only for a session that the service has seen open for this viewer.
                // A prompt unlocks nothing: whoever goes after answering one leaves the PC as it was.
                match (place, input) {
                    (Place::Lock, _) => self.again.input(session, &input, now),
                    // The menu of the right button can paste something.
                    (Place::Prompt(pid), Input::KeyPress { .. } | Input::Click { button: Button::Right, .. }) => {
                        let h = self.half_typed.entry(session).or_insert(HalfTyped { pid: Some(pid), behind: false });
                        if h.pid.is_some_and(|p| p != pid) {
                            *h = HalfTyped { pid: Some(pid), behind: false };
                        }
                    }
                    _ => {}
                }
                if let Some(u) = &mut w.used {
                    u.input = true;
                }
                if input == Input::SecureAttention {
                    self.guesses.message_gone(session);
                    w.wish = Some(Wish::Attention(prompt, at));
                } else {
                    if let Some(h) = self.helper.as_mut().filter(|_| matches!(input, Input::KeyPress { .. } | Input::Click { button: Button::Right, .. })) {
                        h.field.typed = true;
                    }
                    self.to_helper.push(ToHelper::Input { prompt, at, input });
                }
                vec![]
            }
            ToService::DropSeen { session, watch } => {
                if let Some(w) = self.watched.get_mut(&session).filter(|w| w.watch == watch) {
                    w.dropping = false;
                    if self.helper.as_ref().is_some_and(|h| h.session == session) {
                        self.to_helper.push(ToHelper::DropSeen);
                    }
                }
                vec![]
            }
            ToService::Pairing { conn, session, viewer, code, name } => {
                self.setup.asks(conn, session, viewer, code, name, now);
                self.setup_says()
            }
            ToService::Allow { conn } => {
                self.setup.allow(conn, &mut self.list, now);
                self.setup_says()
            }
            ToService::PairingFailed { conn } => {
                self.setup.failed(conn, &mut self.list, now);
                self.setup_says()
            }
            ToService::WindowClosed => {
                self.setup.broker_closed(&mut self.list);
                self.setup_says()
            }
            ToService::Remove { ticket, account, viewer } => {
                let gone = self.list.remove(&account, viewer.as_ref());
                self.unsaved |= !gone.is_empty();
                self.removals.gone.extend(gone.into_iter().map(|k| (account.clone(), k)));
                let answer = |was| vec![FromService::Removed { ticket, was }];
                let asked = |r: &Removals| r.gone.iter().any(|(a, k)| *a == account && viewer.is_none_or(|v| v == *k));
                if !asked(&self.removals) && !self.writing.as_ref().is_some_and(asked) {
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
    pub fn notice(&mut self, session: Session, n: Notice, now: Tick) -> Vec<FromService> {
        if n == Notice::Locked {
            self.lock_came(session);
        }
        // A secure screen can have come and gone between two looks.
        if let Some(w) = self.watched.get_mut(&session) {
            (w.confirmed, w.doubt) = (false, now);
        }
        self.report(session, watch::after(n), now).into_iter().collect()
    }

    /// The service looked, and began at `at`. `seconds` is the time since 1970. Every look is reported, also
    /// when nothing changed: the broker doesn't believe an old one (`broker::SCREEN_AGE`). Nothing is written
    /// here: the disk can be slow.
    pub fn look(&mut self, session: Session, f: &Facts, policy: Policy, (at, now): (Tick, Tick), seconds: u64) -> Vec<FromService> {
        let Some(w) = self.watched.get_mut(&session) else { return vec![] };
        if now.saturating_sub(w.alive) > GONE {
            let watch = w.watch;
            self.log.extend(w.end_use());
            self.watched.remove(&session);
            return vec![unwatched(session, watch, now)];
        }
        // The list counts for the account that Windows names for this session, whatever account the
        // program at the broker's pipe had.
        let allowed = watch::served(session, f).and_then(|a| Some((a, self.list.find(&w.viewer, a)?)));
        if let (Some((account, _)), false) = (allowed, w.noted) {
            w.noted = true;
            w.who = format!("“{}” (allowed for {account})", self.list.name(&w.viewer, account).unwrap_or_default());
            self.list.used(account, &w.viewer, seconds);
            // Only for the list of viewers in the settings: no reason to refuse anything.
            self.unsaved = true;
        }
        // For whoever sits at the PC.
        let name = allowed.and_then(|(a, _)| self.list.name(&w.viewer, a)).map(|n| Text::new(&display_name(n)));
        let saw = self.helper.as_ref().filter(|h| h.session == session).and_then(|h| h.saw).filter(|(t, _)| now.saturating_sub(*t) <= VIEW_AGE);
        let known = w.confirmed;
        if watch::secure(f) || watch::served(session, f).is_none() {
            (w.confirmed, w.doubt) = (false, now);
        } else if matches!(saw, Some((t, View::Elsewhere { .. })) if t > w.doubt) {
            w.confirmed = true;
        }
        w.secure_since = if watch::secure(f) { w.secure_since.or(Some(at)) } else { None };
        // No program runs as SYSTEM in the user's session without a reason.
        w.needs_helper = !w.confirmed && allowed.is_some() && policy.allows();
        // How long it was elsewhere before that says nothing about the screen that has come since.
        let view = saw.map(|(t, v)| match (v, w.secure_since) {
            (View::Elsewhere { for_ms }, Some(since)) => View::Elsewhere { for_ms: for_ms.min(t.saturating_sub(since).try_into().unwrap_or(u32::MAX)) },
            // Older than the last doubt. (If it were newer, the desktop would be confirmed now.)
            (View::Elsewhere { .. }, None) => View::Unknown,
            _ => v,
        });
        // The desktop without a doubt is what the service saw itself. Everything else is as old as the older look.
        let seen_at = if known && w.confirmed { at } else { saw.map_or(at, |(t, _)| t.min(at)) };
        let helper = if w.confirmed { Helper::NotNeeded } else { Helper::Says(view) };
        let screen = match watch::screen(session, f, policy, allowed.map(|a| a.1).unwrap_or_default(), helper) {
            _ if now.saturating_sub(at) > LOOK_TIME => Screen::closed(Kind::Other, Why::None),
            s if s.kind == Kind::OtherSession || allowed.is_some() => s,
            _ => Screen::closed(Kind::Other, Why::None),
        };
        if screen.access != Access::None && screen.kind != Kind::Desktop {
            let new = w.used.is_none_or(|u| u.kind != screen.kind);
            if new {
                self.log.extend(w.end_use());
                self.log.push(format!("{} can use {} now.", w.who, screen_name(screen.kind)));
            }
            let u = w.used.get_or_insert(Used { kind: screen.kind, since: now, last: now, input: false });
            u.last = now;
        } else if w.used.is_some_and(|u| now.saturating_sub(u.last) > SAME_USE) {
            self.log.extend(w.end_use());
        }
        self.at_a_prompt(session, f);
        let Some(w) = self.watched.get_mut(&session) else { return vec![] };
        let failed = self.again.failed(session);
        let result = (failed != w.told).then_some(FromService::LockResult { session, watch: w.watch, locked: !failed });
        w.told = failed;
        let says = self.report(session, screen, seen_at).into_iter().chain(result).collect();
        // Behind the report: the broker has to know the number before a picture with it comes.
        let show = if screen.access == Access::None { 0 } else { screen.prompt };
        let place = match view {
            Some(View::Open { program: Program::Prompt, pid, .. }) => Place::Prompt(pid),
            _ => Place::Lock,
        };
        if let (Place::Prompt(pid), true) = (place, show != 0) {
            match self.half_typed.get(&session) {
                // Windows shows one after the other: that one is over.
                Some(h) if h.pid.is_some_and(|p| p != pid) => drop(self.half_typed.remove(&session)),
                Some(h) if h.behind && self.helper.as_ref().is_some_and(|h| h.session == session && !h.came_back) => {
                    // Before anybody sees it, also whoever typed that.
                    self.ask(Before::LeftOver);
                    self.helper.iter_mut().for_each(|h| h.came_back = true);
                }
                _ => {}
            }
        }
        // Without a recent word from the helper, nobody has said yet what became of the input for the last window.
        if let Some(h) = self.helper.as_mut().filter(|h| h.session == session && (show != 0 || saw.is_some())) {
            h.open = show != 0;
        }
        // Windows' programs have ended, or the clock is back: the field that somebody typed in is gone. Only if no input was
        // let through since the look before. Otherwise it could still reach the field, after this look.
        if !watch::secure(f) || (screen.kind == Kind::Lock && matches!(screen.why, Why::Clock | Why::ClockNeedsPc) && !matches!(view, Some(View::Saver))) {
            match &self.helper {
                Some(h) if h.session == session => {
                    if h.showing == Some(0) && h.field.dirty() {
                        // Somebody at the PC can have begun a new password since this look.
                        self.ask(Before::Unwatched(at));
                    }
                }
                _ => drop(self.left_over.remove(&session)),
            }
        }
        if let Some(h) = self.helper.as_mut().filter(|h| h.session == session && h.showing != Some(show)) {
            (h.showing, h.place) = (Some(show), place);
            if let Some(name) = name.filter(|_| show != 0) {
                self.to_helper.push(ToHelper::Viewer(name));
            }
            self.to_helper.push(ToHelper::Show(show));
        }
        says
    }

    /// The sessions to ask about for `lock_state`, also without a viewer: until each is locked again.
    pub fn to_lock(&self, at_the_screen: Option<Session>) -> BTreeSet<Session> {
        self.again.sessions(at_the_screen).into_iter().chain(self.watched.keys().copied()).chain(self.guesses.waiting()).collect()
    }

    /// There is something to look at every `LOOK_EVERY`.
    pub fn looks(&self) -> bool {
        !self.watched.is_empty() || self.setup.session().is_some() || self.again.waiting() || self.guesses.waiting().next().is_some()
    }

    /// Somebody is signed in to this session, and Windows said whether it is locked.
    pub fn lock_state(&mut self, session: Session, seen: Seen, now: Tick) {
        if seen.locked == Some(true) {
            self.lock_came(session);
        }
        self.again.look(session, seen, now);
        self.guesses.look(session, seen.locked, now);
        for s in self.again.take_refused() {
            self.guesses.refuse(s, now);
            self.log.push(format!("Session {s} was locked again twice in a row, because a computer had sent input to its lock screen through Glide and was gone when it was unlocked. No computer can use that lock screen through Glide for {} minutes now. If this goes on, remove the computer in Glide's settings.", 15));
        }
    }

    /// What has to be done for that now.
    pub fn lock_now(&mut self, now: Tick) -> Vec<(Session, Do)> {
        self.again.todo(now)
    }

    /// The service stops: what has to be locked before that. Whoever wants a session back that was disconnected (`gone`) has to
    /// sign in, unless it is at the screen again.
    pub fn stopping(&mut self, gone: &BTreeSet<Session>, at_the_screen: Option<Session>) -> Vec<Session> {
        self.again.stopping().into_iter().filter(|s| !gone.contains(s) || at_the_screen == Some(*s)).collect()
    }

    /// Whether a viewer sent something off that can still unlock the PC.
    pub fn on_its_way(&self, now: Tick) -> bool {
        self.again.on_its_way(now)
    }

    pub fn disconnected(&mut self, now: Tick) {
        self.again.disconnected(now);
    }

    /// What has to be kept for the next `new`, until the PC restarts: what to lock again, and where letters can still be in
    /// a field.
    pub fn notes(&self) -> BTreeMap<Session, u32> {
        let mut notes = self.again.saved();
        let helper = self.helper.as_ref().filter(|h| h.field.dirty()).map(|h| h.session);
        for s in self.left_over.iter().copied().chain(helper) {
            *notes.entry(s).or_default() |= LEFT_OVER;
        }
        for s in self.half_typed.keys() {
            *notes.entry(*s).or_default() |= IN_A_PROMPT;
        }
        notes
    }

    /// The service stops: what is left for the event log.
    pub fn last_log(&mut self) -> Vec<String> {
        self.guesses.signed_in(|_| false);
        self.take_log()
    }

    /// Lines for Windows' event log.
    pub fn take_log(&mut self) -> Vec<String> {
        for (session, n) in self.again.take_news() {
            self.log.push(match n {
                News::Unlocked => format!("Session {session} was unlocked after a computer had sent input to its lock screen through Glide. It will be locked again when that computer has gone."),
                News::OtherAccount => format!("Someone signed in to session {session} at a lock screen that a computer had sent input to through Glide. The session is being locked. Sign in again to use it."),
                News::Locked => format!("Session {session} is locked again."),
                News::LockedAtTheEnd => format!("Session {session} was locked because this service is stopping. A computer had unlocked it through Glide."),
                News::Failed => format!("Session {session} couldn't be locked. Glide keeps trying."),
            });
        }
        for Pause { session, tries, seconds, prompt } in self.guesses.take_news() {
            self.log.push(if tries == 0 && prompt {
                format!("A computer has answered administrator prompts in session {session} many times through Glide without typing a password. Windows can count each of them as a wrong one. It has to wait for {seconds} seconds now. The PC's own keyboard and mouse don't.")
            } else if tries == 0 {
                format!("A computer has clicked on the lock screen of session {session} many times through Glide without unlocking it. It has to wait for {seconds} seconds now. The PC's own keyboard and mouse don't.")
            } else if prompt {
                format!("A computer has sent {tries} passwords to session {session} through Glide, the last one to an administrator prompt. Glide can't see whether they were right. It has to wait for {seconds} seconds now. The PC's own keyboard doesn't.")
            } else {
                format!("A computer has sent {tries} passwords to session {session} through Glide without unlocking it. It has to wait for {seconds} seconds now. The PC's own keyboard doesn't.")
            });
        }
        self.log.extend(self.setup.take_log());
        std::mem::take(&mut self.log)
    }

    /// The session that needs the helper now, if one does. Any other that runs has to stop. For set-up it shows a code on the
    /// Ctrl+Alt+Del screen, and looks whether that is what is on the screen.
    pub fn needs_helper(&self) -> Option<Session> {
        self.setup.shows().map(|(s, ..)| s).or_else(|| self.setup.looks()).or_else(|| self.watched.iter().find(|(_, w)| w.needs_helper).map(|(s, _)| *s))
    }

    /// The one before must have ended, with its last word.
    pub fn helper_started(&mut self, session: Session, now: Tick) {
        let before = self.left_over.contains(&session);
        let field = Field { asked: 0, clean: None, before, typed: false };
        self.helper = Some(Running { session, heard: now, saw: None, showing: None, place: Place::Lock, came_back: false, code: None, open: false, reading: 0, field });
        self.ending = None;
        self.to_helper.clear();
        self.ask(if before { Before::LeftOver } else { Before::Unwatched(self.seen.get(&session).copied().unwrap_or(0)) });
    }

    /// The lock screen is there, or was. A prompt that a viewer has typed into can be behind it.
    fn lock_came(&mut self, session: Session) {
        if let Some(t) = self.half_typed.get_mut(&session) {
            t.behind = true;
            // What was asked before that can have been answered for the lock screen.
            self.helper.iter_mut().filter(|h| h.session == session).for_each(|h| h.came_back = false);
        }
    }

    /// What Windows' programs say about a prompt that a viewer has typed into.
    fn at_a_prompt(&mut self, session: Session, f: &Facts) {
        if f.programs.is_some_and(|p| !p.prompt) {
            // It has ended, and its field with it.
            self.half_typed.remove(&session);
        } else if f.locked == Some(true) || f.programs.is_some_and(|p| p.lock) {
            self.lock_came(session);
        }
    }

    /// The helper has cleared the field in front, and nothing was typed since. `pid`: the prompt that it was. None: it was
    /// another field, or none was left. The lock screen can be there before Windows says so. If the prompt has ended instead,
    /// `at_a_prompt` sees that.
    fn prompt_is_clean(&mut self, session: Session, came_back: bool, pid: Option<u32>) {
        let Some(h) = self.half_typed.get(&session) else { return };
        let same = pid.is_some_and(|p| h.pid.is_none_or(|own| own == p));
        if !same {
            self.lock_came(session);
        } else if !h.behind || came_back {
            self.half_typed.remove(&session);
        }
    }

    /// Asks the helper for a clean field. `before`: what is in it now.
    fn ask(&mut self, before: Before) {
        let Some(h) = &mut self.helper else { return };
        self.asked = self.asked.wrapping_add(1);
        h.field = Field { asked: self.asked, clean: None, before: matches!(before, Before::LeftOver) || !matches!(before, Before::Unwatched(_)) && h.field.dirty(), typed: false };
        self.to_helper.push(ToHelper::Clear { n: self.asked, before });
    }

    /// It has ended without a word, or it can't be told anything any more. What was on its way to a window is lost, and the
    /// viewer has to hear that.
    pub fn helper_gone(&mut self) -> Vec<FromService> {
        self.to_helper.clear();
        let Some(h) = self.helper.take() else { return vec![] };
        // Without its word, what was typed counts as still there.
        if h.field.dirty() {
            self.left_over.insert(h.session);
        } else {
            self.left_over.remove(&h.session);
        }
        let Some(w) = self.watched.get_mut(&h.session).filter(|w| h.open && !w.dropping) else { return vec![] };
        w.dropping = true;
        vec![FromService::Dropped { session: h.session, watch: w.watch, wait: 0 }]
    }

    /// The same for one that isn't needed any more. The caller tells it to end with the message that this returns, and
    /// starts no other one before it has ended.
    pub fn helper_ends(&mut self) -> (ToHelper, Vec<FromService>) {
        self.asked = self.asked.wrapping_add(1);
        self.ending = self.helper.as_ref().map(|h| (h.session, self.asked));
        (ToHelper::End(self.asked), self.helper_gone())
    }

    /// The helper that was told to end has said whether the field is clean, and which prompt's (`FromHelper::Clean`).
    pub fn last_word(&mut self, n: u32, clean: bool, seen: Tick, prompt_pid: Option<u32>) {
        match self.ending {
            Some((session, asked)) if asked == n => {
                self.seen.insert(session, seen);
                if clean {
                    self.left_over.remove(&session);
                    // If the lock screen has come, that is all it says something about.
                    self.prompt_is_clean(session, false, prompt_pid);
                } else {
                    self.left_over.insert(session);
                }
            }
            _ => {}
        }
    }

    /// The sessions without a viewer, where something can still be in a field. To be looked at every now and then: once
    /// Windows' programs have ended there, the next viewer needn't wait for anything.
    pub fn left_over(&self) -> Vec<Session> {
        self.left_over.iter().chain(self.half_typed.keys()).copied().filter(|s| !self.watched.contains_key(s)).collect::<BTreeSet<_>>().into_iter().collect()
    }

    pub fn looked_aside(&mut self, session: Session, f: &Facts) {
        if !watch::secure(f) {
            self.left_over.remove(&session);
        }
        self.at_a_prompt(session, f);
    }

    /// It has to be ended: it hangs.
    pub fn helper_hangs(&self, now: Tick) -> bool {
        self.helper.as_ref().is_some_and(|h| now.saturating_sub(h.heard) > SILENT)
    }

    /// What the helper says it sees in this session. The service looks itself before it goes to the broker.
    pub fn view(&self, session: Session) -> Option<View> {
        self.helper.as_ref().filter(|h| h.session == session).and_then(|h| h.saw).map(|(_, v)| v)
    }

    pub fn from_helper(&mut self, m: FromHelper, now: Tick) -> Vec<FromService> {
        let Some(h) = &mut self.helper else { return vec![] };
        h.heard = now;
        match m {
            FromHelper::Saw { at, view } => {
                h.saw = Some((at, view));
                let session = h.session;
                self.setup.saw(session, view, at);
                if matches!(view, View::Open { program: Program::Lock, .. }) {
                    // Windows' own word about it can come later than the helper's next one about its field.
                    self.lock_came(session);
                }
                vec![]
            }
            // The caller writes them to the event log.
            FromHelper::Stopped(_) | FromHelper::Left(_) | FromHelper::Slow(_) => vec![],
            FromHelper::Clean { n, clean, seen, prompt_pid } => {
                self.seen.insert(h.session, seen);
                // The answer to an earlier question says nothing about the viewer that has come since.
                if n == h.field.asked {
                    h.field.clean = Some(clean);
                    let (session, came_back) = (h.session, h.came_back);
                    if clean && !h.field.typed {
                        self.prompt_is_clean(session, came_back, prompt_pid);
                    }
                }
                vec![]
            }
            FromHelper::Picture { prompt, width, height } => {
                // Only one window's pictures leave, only for whoever is connected now, and never with what somebody else
                // had typed.
                match self.watched.get(&h.session).filter(|_| h.showing == Some(prompt) && prompt != 0 && h.field.clean == Some(true)) {
                    Some(w) => {
                        h.reading = prompt;
                        vec![FromService::Picture { session: h.session, watch: w.watch, prompt, width, height }]
                    }
                    None => {
                        self.to_helper.push(ToHelper::Taken);
                        vec![]
                    }
                }
            }
            FromHelper::Dropped => {
                let session = h.session;
                if let Some(w) = self.watched.get_mut(&session) {
                    w.dropping = true;
                }
                self.for_viewer(session, |watch| FromService::Dropped { session, watch, wait: 0 })
            }
            FromHelper::KeyHeld(usage) => {
                let session = h.session;
                self.for_viewer(session, |watch| FromService::KeyHeld { session, watch, usage })
            }
        }
    }

    /// What the helper says about input is for the viewer that is connected now.
    fn for_viewer(&self, session: Session, m: impl Fn(u32) -> FromService) -> Vec<FromService> {
        self.watched.get(&session).map(|w| m(w.watch)).into_iter().collect()
    }

    pub fn take_to_helper(&mut self) -> Vec<ToHelper> {
        if let Some(h) = &mut self.helper {
            let code = self.setup.shows().filter(|(s, ..)| *s == h.session).map(|(_, name, code)| (name, code));
            if h.code != code {
                h.code = code;
                self.to_helper.push(ToHelper::Code(code));
            }
        }
        std::mem::take(&mut self.to_helper)
    }

    /// Whether the viewer's wish counts, right after a look at `f` that reported `says`. The sign-in field: the clock
    /// has to be there now, for this viewer. Ctrl+Alt+Del: the lock screen that it was meant for. Then the caller
    /// does what Windows wants there.
    pub fn past_the_clock(&mut self, session: Session, f: &Facts, says: &mut Vec<FromService>, now: Tick) -> Option<PastClock> {
        let saver = self.view(session) == Some(View::Saver);
        let w = self.watched.get_mut(&session)?;
        let wish = w.wish.take()?;
        // `look` has just checked session, account, list, policy, permission and lock state.
        let Some(FromService::Screen { screen, .. }) = says.first() else { return None };
        let how = match wish {
            // Its key works whatever Windows wants at the clock. Only that one can go to a screen saver's desktop.
            Wish::SignIn if screen.why == Why::Clock && saver => Some(PastClock::Saver),
            Wish::SignIn => f.clock.filter(|c| screen.why == Why::Clock && *c != PastClock::AtThePc),
            // Only where Windows lets a service send it.
            Wish::Attention(prompt, at) => f.clock.filter(|c| *screen == Screen::open(Kind::Lock, prompt) && *c == PastClock::Attention && now.saturating_sub(at) <= LATE),
        };
        let how = how.filter(|_| self.pressed.get(&session).is_none_or(|t| now.saturating_sub(*t) >= PRESS_AGAIN));
        if how.is_some() {
            self.pressed.insert(session, now);
            w.attention = (wish != Wish::SignIn).then_some(now);
            // Windows calls the session open for up to a second after a screen saver has ended. An unlock comes only after that.
            if f.locked == Some(true) { self.again.pressed(session, now) } else { self.again.saver_ended(session, now) }
        } else if wish != Wish::SignIn {
            w.dropping = true;
            says.push(FromService::Dropped { session, watch: w.watch, wait: 0 });
        }
        how
    }

    fn report(&self, session: Session, screen: Screen, at: Tick) -> Option<FromService> {
        self.watched.get(&session).map(|w| FromService::Screen { session, watch: w.watch, at, screen })
    }
}

fn unwatched(session: Session, watch: u32, at: Tick) -> FromService {
    FromService::Screen { session, watch, at, screen: Screen::closed(Kind::Other, Why::None) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::store::tests::{entry, KIM, LEE};
    use super::super::watch::{tests::desktop, Programs};
    use super::*;

    fn list() -> List {
        List::with(vec![entry(1, KIM), entry(2, LEE)])
    }
    fn with(viewer: u8) -> (Service, Tick) {
        let t = 100_000;
        let mut s = Service::new(list(), &BTreeMap::new(), t);
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([viewer; 32]) }, t - 1000);
        (s, t)
    }
    /// The helper runs, and sees no secure screen.
    fn clear(s: &mut Service, t: Tick) {
        s.helper_started(1, t);
        saw(s, View::Elsewhere { for_ms: 0 }, t);
    }
    /// The same, and it isn't needed any more.
    fn at_the_desktop(viewer: u8) -> (Service, Tick) {
        let (mut s, t) = with(viewer);
        clear(&mut s, t);
        (s, t)
    }

    fn says(kind: Kind) -> Vec<FromService> {
        says_at(kind, 100_000)
    }
    fn says_at(kind: Kind, at: Tick) -> Vec<FromService> {
        let screen = if kind == Kind::Desktop { Screen::DESKTOP } else { Screen::closed(kind, Why::None) };
        vec![FromService::Screen { session: 1, watch: 6, at, screen }]
    }

    #[test]
    fn the_desktop_is_reported_for_the_right_viewer_and_account_only() {
        let (mut s, t) = at_the_desktop(1);
        assert_eq!(s.sessions(), [1]);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), (t, t), 99), says(Kind::Desktop));
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), (t, t), 100), says(Kind::Desktop), "every look, not only changes");
        assert_eq!(s.write().unwrap().of(KIM).next().unwrap().last_used, 99);
        assert_eq!((s.written(true, 0), s.unsaved()), (vec![FromService::ListChanged], false));
        s.look(1, &desktop(1, KIM), Policy::default(), (t, t), 101);
        assert!(!s.unsaved(), "once per connection");
        assert_eq!(s.look(1, &desktop(1, LEE), Policy::default(), (t, t), 100), says(Kind::Other), "another account");
        let (mut s, t) = at_the_desktop(2);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), (t, t), 99), says(Kind::Other), "allowed for another account");
        assert_eq!(s.look(1, &desktop(3, KIM), Policy::default(), (t, t), 99), says(Kind::OtherSession));
        assert!(!s.unsaved(), "no use");
        assert_eq!(s.look(5, &desktop(5, LEE), Policy::default(), (t, t), 99), [], "no viewer there");
    }

    #[test]
    fn a_notice_closes_the_desktop_until_the_next_look() {
        let (mut s, t) = at_the_desktop(1);
        let f = desktop(1, KIM);
        assert_eq!(look(&mut s, &f, t), says(Kind::Desktop));
        assert_eq!(s.notice(1, Notice::Locked, t), says(Kind::Lock));
        let locked = Facts { locked: Some(true), ..f.clone() };
        assert_eq!(s.look(1, &locked, Policy::default(), (t, t), 1), says(Kind::Lock));
        assert_eq!(s.notice(1, Notice::Changed, t), says(Kind::Other), "unlocked: not the desktop before the service has looked");
        assert_eq!(look(&mut s, &f, t), says(Kind::Other), "nor before the helper has");
        clear(&mut s, t + 1);
        assert_eq!(look(&mut s, &f, t + 1), says_at(Kind::Desktop, t + 1));
        assert_eq!(s.notice(2, Notice::Locked, t), [], "a session without a viewer");
    }

    /// The four ways to a "desktop" that the helper hasn't confirmed: each of them once ended there.
    #[test]
    fn after_a_restart_the_desktop_needs_the_helper() {
        // The service that saw the secure screen is gone, and this one finds nothing.
        let (mut s, t) = with(1);
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says(Kind::Other));
        assert_eq!(s.needs_helper(), Some(1));
        s.helper_started(1, t);
        saw(&mut s, View::Blocked(Why::OtherWindow), t);
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says(Kind::Other));
    }

    #[test]
    fn every_viewer_starts_unconfirmed() {
        for gone in 0..4 {
            let (mut s, t) = at_the_desktop(1);
            assert_eq!(look(&mut s, &desktop(1, KIM), t), says(Kind::Desktop));
            let viewer = |viewer: Option<u8>| ToService::Viewer { session: 1, watch: 6, viewer: viewer.map(|v| [v; 32]) };
            match gone {
                0 => {} // the next one takes its place
                1 => drop(s.from_broker(viewer(None), t)),
                2 => s.broker_gone(),
                _ => drop(look(&mut s, &desktop(1, KIM), t + GONE + 1)),
            }
            let t = t + GONE + 2;
            s.from_broker(viewer(Some(1)), t);
            assert_eq!(look(&mut s, &desktop(1, KIM), t), says_at(Kind::Other, t), "{gone}");
            assert_eq!(s.needs_helper(), Some(1));
        }
    }

    #[test]
    fn a_lock_between_two_looks_counts() {
        let (mut s, t) = at_the_desktop(1);
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says(Kind::Desktop));
        for (n, at) in [(Notice::Locked, t + 1), (Notice::Changed, t + 2)] {
            s.notice(1, n, at);
        }
        assert_eq!(look(&mut s, &desktop(1, KIM), t + 3), says_at(Kind::Other, t), "what the helper saw is older than that");
        assert_eq!(s.needs_helper(), Some(1));
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t + 3);
        assert_eq!(look(&mut s, &desktop(1, KIM), t + 4), says_at(Kind::Desktop, t + 3));
    }

    #[test]
    fn what_the_helper_saw_before_the_secure_screen_confirms_nothing() {
        let (mut s, t) = at_the_desktop(1);
        // It begins at t and ends at t + 5.
        s.look(1, &locked(), Policy::default(), (t, t + 5), 1);
        for at in [t, t + 5] {
            saw(&mut s, View::Elsewhere { for_ms: 9000 }, at);
            assert_eq!(look(&mut s, &desktop(1, KIM), t + 6), says_at(Kind::Other, at));
        }
        saw(&mut s, View::Elsewhere { for_ms: 9000 }, t + 6);
        assert_eq!(look(&mut s, &desktop(1, KIM), t + 6), says_at(Kind::Desktop, t + 6));
        // The same for a prompt: that it was elsewhere for long before `consent.exe` came, says nothing.
        let prompt = Facts { programs: Some(Programs { prompt: true, ..Programs::default() }), ..desktop(1, KIM) };
        assert_eq!(look(&mut s, &prompt, t + 7), says_at(Kind::Prompt, t + 6));
        saw(&mut s, View::Elsewhere { for_ms: 9000 }, t + 1006);
        assert_eq!(look(&mut s, &prompt, t + 1007), says_at(Kind::Prompt, t + 1006));
        saw(&mut s, View::Elsewhere { for_ms: 9000 }, t + 1007);
        assert_eq!(look(&mut s, &prompt, t + 1008), says_at(Kind::Desktop, t + 1007));
    }

    /// Also a session that can't be served now: nobody knows what came up in it meanwhile.
    #[test]
    fn a_session_away_from_the_screen_is_confirmed_anew() {
        for away in [Facts { at_the_screen: Some(2), ..desktop(1, KIM) }, Facts { account: None, ..desktop(1, KIM) }, Facts { remote: true, ..desktop(1, KIM) }] {
            let (mut s, t) = at_the_desktop(1);
            look(&mut s, &desktop(1, KIM), t);
            look(&mut s, &away, t + 1);
            assert_eq!(look(&mut s, &desktop(1, KIM), t + 2), says_at(Kind::Other, t));
        }
    }

    /// Without the policy no helper may run. Then the service's own look has to do, or a managed PC could never be used.
    #[test]
    fn the_policy_leaves_the_desktop_to_the_service() {
        let (mut s, t) = with(1);
        let off = Policy { secure_screens: Some(0), managed: false };
        assert_eq!(s.look(1, &desktop(1, KIM), off, (t, t), 1), says(Kind::Desktop));
        assert_eq!(s.needs_helper(), None);
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says(Kind::Other), "when it is allowed again, the helper has to look");
    }

    #[test]
    fn a_helper_that_fails_waits_longer_each_time() {
        let (mut r, mut t, mut waits) = (Restart::default(), 5000, vec![]);
        for _ in 0..8 {
            assert!(r.may(t));
            r.began(t);
            r.failed(t + 10);
            let next = (t..).step_by(500).find(|n| r.may(*n)).unwrap();
            waits.push((next - t) / 1000);
            t = next;
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        // It ran for long, or did its work: from the beginning.
        r.began(t);
        r.failed(t + PAUSE.1);
        assert!(r.may(t + PAUSE.1));
        r.began(t);
        r.failed(t + 10);
        assert!(!r.may(t + 1999) && r.may(t + 2000));
        r.done();
        r.began(t);
        assert!(!r.may(t + 999), "also after one that did its work");
        r.failed(t + 10);
        assert!(r.may(t + 1000));
    }

    /// The report carries the time from before the look, and one that took too long says nothing.
    #[test]
    fn a_slow_look_is_not_the_screen_now() {
        let (mut s, t) = at_the_desktop(1);
        let mut look = |took| s.look(1, &desktop(1, KIM), Policy::default(), (t, t + took), 1);
        assert_eq!(look(LOOK_TIME), says(Kind::Desktop));
        assert_eq!(look(LOOK_TIME + 1), says(Kind::Other));
    }

    #[test]
    fn the_broker_hears_who_comes_and_goes() {
        let (mut s, t) = with(1);
        let is = |all: &[(Session, Option<&str>)]| Some(all.iter().map(|(s, a)| (*s, a.map(String::from))).collect::<BTreeMap<_, _>>());
        let tells = |session, account: Option<&str>| FromService::SignedIn { session, account: account.map(String::from) };
        let (kim, lee, here) = (Some(KIM), Some(LEE), |session| FromService::AtTheScreen { session });
        assert_eq!(s.signed_in(is(&[(1, kim)]), Some(1), t), [here(1), tells(1, kim)]);
        assert_eq!(s.signed_in(is(&[(1, kim)]), Some(1), t), []);
        assert_eq!(s.signed_in(is(&[(1, kim), (2, lee)]), None, t), [tells(2, lee)]);
        // Windows doesn't say who it is: nothing changes yet, and nobody new is there.
        assert_eq!(s.signed_in(is(&[(1, None), (2, lee), (5, None)]), Some(2), t), [here(2)]);
        assert_eq!(s.signed_in(is(&[(1, lee), (3, kim)]), Some(2), t), [tells(1, None), tells(2, None), tells(1, lee), tells(3, kim)]);
        // It says nothing about anyone, but who is at the screen.
        assert_eq!(s.signed_in(None, Some(3), t), [here(3)]);
        s.broker_gone();
        assert_eq!(s.signed_in(is(&[(3, kim)]), Some(3), t), [here(3), tells(3, kim)], "a new broker knows nothing");
    }

    #[test]
    fn a_question_without_an_answer_counts_only_for_a_while() {
        let is = |all: &[(Session, Option<&str>)]| Some(all.iter().map(|(s, a)| (*s, a.map(String::from))).collect::<BTreeMap<_, _>>());
        let gone = |session| FromService::SignedIn { session, account: None };
        // About one session, and about all of them.
        for (nothing, out) in [(is(&[(1, None), (2, Some(LEE)), (7, None)]), vec![gone(1)]), (None, vec![gone(1), gone(2)])] {
            let (mut s, t) = with(1);
            s.signed_in(is(&[(1, Some(KIM)), (2, Some(LEE))]), None, t);
            assert!(!s.unanswered());
            assert_eq!(s.signed_in(nothing.clone(), None, t + 1), []);
            assert!(s.unanswered());
            // An answer in between: it starts from the beginning.
            assert_eq!(s.signed_in(is(&[(1, Some(KIM)), (2, Some(LEE))]), None, t + NO_ANSWER), []);
            assert!(!s.unanswered());
            let t = t + 2 * NO_ANSWER;
            assert_eq!(s.signed_in(nothing.clone(), None, t), []);
            assert_eq!(s.signed_in(nothing.clone(), None, t + NO_ANSWER - 1), []);
            assert_eq!(s.signed_in(nothing.clone(), None, t + NO_ANSWER), out);
            assert_eq!(s.signed_in(nothing, None, t + NO_ANSWER + 1), []);
            assert!(!s.unanswered(), "nobody is left to ask about");
            // Signed out for sure: at once.
            s.signed_in(is(&[(2, Some(LEE))]), None, t);
            assert_eq!(s.signed_in(is(&[]), None, t), [gone(2)]);
        }
    }

    #[test]
    fn a_new_connection_hears_the_screen_again() {
        let (mut s, t) = at_the_desktop(1);
        look(&mut s, &desktop(1, KIM), t);
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([1; 32]) }, t);
        assert_eq!(s.needs_helper(), None, "one that was confirmed needed none");
        clear(&mut s, t + 1);
        assert_eq!(look(&mut s, &desktop(1, KIM), t + 1), says_at(Kind::Desktop, t + 1));
        // One that runs isn't ended for the new viewer.
        look(&mut s, &locked(), t + 2);
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([1; 32]) }, t + 2);
        assert_eq!(s.needs_helper(), Some(1));
    }

    #[test]
    fn a_silent_viewer_is_not_watched_any_more() {
        let (mut s, t) = with(1);
        let at = |n: Tick| t + n * 1000;
        s.from_broker(ToService::Alive { session: 1, watch: 6 }, at(20));
        s.look(1, &desktop(1, KIM), Policy::default(), (at(50), at(50)), 1);
        assert_eq!(s.sessions(), [1]);
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), (at(51), at(51)), 1), says_at(Kind::Other, at(51)), "the broker mustn't go on with the desktop");
        assert!(s.sessions().is_empty());
        assert_eq!(s.from_broker(ToService::Alive { session: 1, watch: 6 }, at(52)), says_at(Kind::Other, at(52)), "too late");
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
        let (mut s, t) = at_the_desktop(1);
        look(&mut s, &desktop(1, KIM), t);
        s.write();
        s.written(DONE, 0);
        let one = |account: &str| ToService::Remove { ticket: 7, account: account.into(), viewer: Some([1; 32]) };
        assert_eq!(s.from_broker(one(LEE), t), [answer(7, Was::NotThere)]);
        assert!(!s.unsaved());
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), (t, t), 1), says(Kind::Desktop));
        assert_eq!(s.from_broker(one(KIM), t), [], "the answer waits for the disk");
        assert_eq!(s.look(1, &desktop(1, KIM), Policy::default(), (t, t), 1), says(Kind::Other), "the permission is gone already");
        assert_eq!(s.write(), Some(List::with(vec![entry(2, LEE)])));
        assert_eq!(s.written(DONE, 0), [FromService::ListChanged, answer(7, Was::Removed)]);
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
        assert_eq!(s.written(FAILED, 0), [answer(1, Was::NotSaved)], "no new file, so nothing to read");
        assert_eq!(s.last_write(), Some(&List::default()));
        assert!(s.write().is_some());
        assert_eq!(s.written(FAILED, 0), [answer(2, Was::NotSaved), answer(3, Was::NotSaved)]);
        assert_eq!(s.from_broker(remove(4, LEE), t), [], "off the list, but the file still has it");
        s.broker_gone();
        // Nobody waits any more. It is written all the same, and told.
        assert_eq!(s.write(), Some(List::default()));
        assert_eq!((s.written(DONE, 0), s.unsaved(), s.last_write()), (vec![FromService::ListChanged], false, None));
        assert_eq!(s.from_broker(remove(5, LEE), t), [answer(5, Was::NotThere)]);
    }

    /// Somebody else's removal that waits for the disk is no reason to wait, or to say "removed".
    #[test]
    fn only_the_own_removals_are_waited_for() {
        let (mut s, t) = with(1);
        s.from_broker(remove(1, LEE), t);
        let one = |ticket, viewer| ToService::Remove { ticket, account: LEE.into(), viewer: Some([viewer; 32]) };
        for _ in 0..2 {
            assert_eq!(s.from_broker(one(2, 9), t), [answer(2, Was::NotThere)]);
            assert_eq!(s.from_broker(ToService::Remove { ticket: 3, account: KIM.into(), viewer: Some([2; 32]) }, t), [answer(3, Was::NotThere)]);
            assert_eq!(s.from_broker(one(4, 2), t), [], "the file still has this one");
            s.write();
        }
    }

    /// The file on its way doesn't have it yet, so that write mustn't answer for it.
    #[test]
    fn a_removal_during_a_write_waits_for_the_next() {
        let (mut s, t) = with(1);
        s.look(1, &desktop(1, KIM), Policy::default(), (t, t), 1);
        assert!(s.write().unwrap().of(LEE).next().is_some());
        assert_eq!(s.from_broker(remove(1, LEE), t), []);
        assert_eq!(s.last_write().unwrap().of(LEE).count(), 0, "if the service stops now");
        assert_eq!(s.written(DONE, 0), [FromService::ListChanged]);
        assert_eq!(s.from_broker(remove(2, LEE), t), []);
        assert!(s.write().unwrap().of(LEE).next().is_none());
        assert_eq!(s.written(DONE, 0), [FromService::ListChanged, answer(1, Was::Removed), answer(2, Was::Removed)]);
    }

    #[test]
    fn a_broker_cannot_wait_for_removals_without_end() {
        let (mut s, t) = with(1);
        let refused = (0..1000).filter(|n| s.from_broker(remove(*n, LEE), t) == [answer(*n, Was::NotSaved)]).count();
        assert_eq!(refused, 1000 - REMOVALS);
    }

    const LOCK: View = View::Open { program: Program::Lock, pid: 5, prompt: 9 };

    fn locked() -> Facts {
        Facts { locked: Some(true), clock: Some(PastClock::AnyKey), ..desktop(1, KIM) }
    }
    fn field() -> Facts {
        Facts { programs: Some(Programs { lock: true, ..Programs::default() }), confirmed: Some((Program::Lock, 5)), ..locked() }
    }
    fn look(s: &mut Service, f: &Facts, t: Tick) -> Vec<FromService> {
        s.look(1, f, Policy::default(), (t, t), 1)
    }
    fn saw(s: &mut Service, view: View, t: Tick) {
        assert_eq!(s.from_helper(FromHelper::Saw { at: t, view }, t), []);
    }
    fn screen_at(screen: Screen, at: Tick) -> Vec<FromService> {
        vec![FromService::Screen { session: 1, watch: 6, at, screen }]
    }

    #[test]
    fn the_helper_runs_only_while_it_is_needed() {
        let (mut s, t) = at_the_desktop(1);
        look(&mut s, &desktop(1, KIM), t);
        assert_eq!(s.needs_helper(), None, "only the desktop");
        look(&mut s, &locked(), t);
        assert_eq!(s.needs_helper(), Some(1));
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        // Unlocked. What is still on the secure desktop, only the helper knows.
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says(Kind::Other));
        assert_eq!(s.needs_helper(), Some(1));
        let t = t + 1;
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t);
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says_at(Kind::Desktop, t));
        assert_eq!(s.needs_helper(), None);
        s.helper_gone();
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says_at(Kind::Desktop, t), "and it stays that way");
        // A program on the secure desktop that nobody knows: the way back is not to connect again.
        look(&mut s, &locked(), t);
        s.helper_started(1, t);
        for gap in [Some(None), None] {
            saw(&mut s, View::Blocked(Why::OtherWindow), t);
            assert_eq!(look(&mut s, &desktop(1, KIM), t), says_at(Kind::Other, t));
            match gap {
                Some(viewer) => drop(s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer }, t)),
                None => s.broker_gone(),
            }
            s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([1; 32]) }, t);
            look(&mut s, &Facts { account: None, ..desktop(1, KIM) }, t);
            assert_eq!(look(&mut s, &desktop(1, KIM), t), says_at(Kind::Other, t));
            assert_eq!(s.needs_helper(), Some(1));
        }
        let t = t + 1;
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t);
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says_at(Kind::Desktop, t));
        s.helper_gone();
        // Not for somebody who isn't allowed, or when the policy forbids it.
        for (what, f, p) in [
            ("another account", Facts { locked: Some(true), ..desktop(1, LEE) }, Policy::default()),
            ("another session", Facts { at_the_screen: Some(2), ..locked() }, Policy::default()),
            ("the policy", locked(), Policy { secure_screens: Some(0), managed: false }),
        ] {
            look(&mut s, &locked(), t);
            assert_eq!(s.needs_helper(), Some(1));
            s.look(1, &f, p, (t, t), 1);
            assert_eq!(s.needs_helper(), None, "{what}");
        }
        look(&mut s, &locked(), t);
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: None }, t);
        assert_eq!(s.needs_helper(), None, "nobody is there any more");
    }

    #[test]
    fn a_helper_that_says_nothing_opens_nothing() {
        let (mut s, t) = with(1);
        look(&mut s, &field(), t);
        s.helper_started(1, t);
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says(Kind::Other), "it has never looked");
        saw(&mut s, LOCK, t);
        let see = Screen::open(Kind::Lock, 9);
        assert_eq!(look(&mut s, &field(), t + VIEW_AGE), screen_at(see, t), "as old as what the helper saw");
        assert_eq!(look(&mut s, &field(), t + VIEW_AGE + 1), says_at(Kind::Lock, t + VIEW_AGE + 1));
        assert!(!s.helper_hangs(t + SILENT) && s.helper_hangs(t + SILENT + 1));
        // One of another session says nothing about this one.
        s.helper_started(2, t);
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t);
        assert_eq!(look(&mut s, &desktop(1, KIM), t), says(Kind::Other));
    }

    /// The number and the kind of the only question among these.
    fn asked(orders: &[ToHelper]) -> (u32, Before) {
        let all: Vec<_> = orders.iter().filter_map(|m| if let ToHelper::Clear { n, before } = m { Some((*n, *before)) } else { None }).collect();
        assert_eq!(all.len(), 1, "{orders:?}");
        all[0]
    }

    /// The helper answers the question that waits, for what it saw last, and gets everything else that does.
    fn says_clean(s: &mut Service, clean: bool, t: Tick) -> Before {
        let (n, before) = asked(&s.take_to_helper());
        let prompt_pid = s.view(1).and_then(View::prompt_pid);
        assert_eq!(s.from_helper(FromHelper::Clean { n, clean, seen: t, prompt_pid }, t), []);
        before
    }

    /// The one of `with(1)`, for the line at the top.
    fn mac() -> ToHelper {
        ToHelper::Viewer(Text::new("Mac 1"))
    }

    #[test]
    fn pictures_of_one_window_for_one_viewer() {
        let (mut s, t) = with(1);
        look(&mut s, &field(), t);
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        assert_eq!(says_clean(&mut s, true, t), Before::Unwatched(0));
        let picture = |prompt| FromHelper::Picture { prompt, width: 1366, height: 768 };
        assert_eq!((s.from_helper(picture(9), t), s.take_to_helper()), (vec![], vec![ToHelper::Taken]), "nobody asked for it");
        look(&mut s, &field(), t);
        assert_eq!(s.take_to_helper(), [mac(), ToHelper::Show(9)]);
        look(&mut s, &field(), t);
        assert_eq!(s.take_to_helper(), [], "once");
        assert_eq!(s.from_helper(picture(9), t), [FromService::Picture { session: 1, watch: 6, prompt: 9, width: 1366, height: 768 }]);
        for other in [ToService::Taken { session: 1, prompt: 8 }, ToService::Taken { session: 2, prompt: 9 }] {
            s.from_broker(other, t);
            assert_eq!(s.take_to_helper(), [], "somebody else's picture");
        }
        s.from_broker(ToService::Taken { session: 1, prompt: 9 }, t);
        s.from_broker(ToService::Taken { session: 1, prompt: 9 }, t);
        assert_eq!(s.take_to_helper(), [ToHelper::Taken]);
        // A new connection gets a whole picture of the same window.
        let orders = |s: &mut Service, watch, viewer| {
            s.from_broker(ToService::Viewer { session: 1, watch, viewer: Some([viewer; 32]) }, t);
            look(s, &field(), t);
            let mut all = s.take_to_helper();
            assert_eq!(asked(&all[..1]).1, Before::Known);
            all.remove(0);
            all
        };
        assert_eq!(orders(&mut s, 7, 1), [ToHelper::DropSeen, mac(), ToHelper::Show(9)]);
        // One that may not see it: the helper hears that too, whatever it was told before.
        assert_eq!(orders(&mut s, 8, 9), [ToHelper::DropSeen, ToHelper::Show(0)]);
        assert_eq!(orders(&mut s, 7, 1), [ToHelper::DropSeen, mac(), ToHelper::Show(9)]);
        // The service can't confirm the program any more.
        look(&mut s, &Facts { confirmed: None, ..field() }, t);
        assert_eq!(s.take_to_helper(), [ToHelper::Show(0)]);
        assert_eq!((s.from_helper(picture(9), t), s.take_to_helper()), (vec![], vec![ToHelper::Taken]));
    }

    const PICTURE: FromHelper = FromHelper::Picture { prompt: 9, width: 1366, height: 768 };

    fn press(s: &mut Service, watch: u32, t: Tick) -> Vec<FromService> {
        s.from_broker(ToService::Input { session: 1, watch, prompt: 9, at: t, input: Input::KeyPress { usage: 4, modifiers: 0 } }, t)
    }

    /// Viewer 1 with this number in front of the sign-in field, with a new helper.
    fn helper_at_the_field(s: &mut Service, watch: u32, t: Tick) {
        s.from_broker(ToService::Viewer { session: 1, watch, viewer: Some([1; 32]) }, t);
        look(s, &field(), t);
        assert_eq!(s.needs_helper(), Some(1));
        s.helper_started(1, t);
        saw(s, LOCK, t);
        look(s, &field(), t);
    }

    /// Whether a picture leaves now, for the viewer with this number.
    fn leaves(s: &mut Service, watch: u32, t: Tick) -> bool {
        let says = s.from_helper(PICTURE, t);
        let refused = s.take_to_helper().contains(&ToHelper::Taken);
        assert_eq!(says, if refused { vec![] } else { vec![FromService::Picture { session: 1, watch, prompt: 9, width: 1366, height: 768 }] });
        !refused
    }

    /// The window has the same number for both viewers, and what the one before typed can be in its picture.
    #[test]
    fn no_picture_from_before_the_field_was_clean() {
        let (mut s, t) = with(1);
        helper_at_the_field(&mut s, 6, t);
        assert!(!s.helper.as_ref().unwrap().field.dirty());
        assert!(!s.from_helper(PICTURE, t).iter().any(|m| matches!(m, FromService::Picture { .. })), "no answer yet");
        assert_eq!(says_clean(&mut s, true, t), Before::Unwatched(0));
        assert!(leaves(&mut s, 6, t));
        assert_eq!(press(&mut s, 6, t), []);
        assert!(leaves(&mut s, 6, t), "whoever types sees it");
        // The next one comes. The helper has sent a picture before it reads that.
        for watch in 7..=9 {
            s.from_broker(ToService::Viewer { session: 1, watch, viewer: Some([1; 32]) }, t);
            look(&mut s, &field(), t);
            let (n, before) = asked(&s.take_to_helper());
            assert_eq!(before, Before::Known);
            assert!(!leaves(&mut s, watch, t), "on its way before the question");
            // The answers to the questions before are for viewers that have gone.
            s.from_helper(FromHelper::Clean { n: n - 1, clean: true, seen: t, prompt_pid: None }, t);
            assert!(!leaves(&mut s, watch, t), "an earlier answer");
            s.from_helper(FromHelper::Clean { n, clean: false, seen: t, prompt_pid: None }, t);
            assert!(!leaves(&mut s, watch, t), "somebody at the PC is typing");
            if watch == 9 {
                s.from_helper(FromHelper::Clean { n, clean: true, seen: t, prompt_pid: None }, t);
                assert!(leaves(&mut s, watch, t), "a minute later");
            }
        }
    }

    /// Disconnect and connect again: the next helper has to know what the one before left.
    #[test]
    fn what_a_helper_left_in_the_field_the_next_one_clears() {
        // What the last helper said at its end, and whether the next one has something to clear.
        for (what, typed, ends, word, left) in [
            ("cleared", true, true, Some(true), false),
            ("somebody at the PC is typing", true, true, Some(false), true),
            ("ended by force", true, true, None, true),
            ("a crash", true, false, None, true),
            ("a crash, and nothing was typed", false, false, None, false),
            ("Tab only, and it says so", true, true, Some(true), false),
        ] {
            let (mut s, t) = with(1);
            helper_at_the_field(&mut s, 6, t);
            says_clean(&mut s, true, t);
            if typed {
                press(&mut s, 6, t);
            }
            s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t);
            assert_eq!(s.needs_helper(), None);
            if ends {
                let (last, _) = s.helper_ends();
                let ToHelper::End(n) = last else { panic!("{last:?}") };
                // An answer to something else, on its way for longer.
                s.last_word(n - 1, true, t, None);
                if let Some(clean) = word {
                    s.last_word(n, clean, t, None);
                }
            } else {
                s.helper_gone();
            }
            assert_eq!(s.left_over(), if left { vec![1] } else { vec![] }, "{what}");
            // The same Mac or another one, seconds later.
            helper_at_the_field(&mut s, 7, t);
            assert!(s.left_over().is_empty(), "a viewer is there: `look` cares for it");
            assert!(!s.from_helper(PICTURE, t).iter().any(|m| matches!(m, FromService::Picture { .. })), "{what}");
            let before = says_clean(&mut s, !left, t);
            assert_eq!(before, if left { Before::LeftOver } else { Before::Unwatched(t) }, "{what}");
            assert_eq!(leaves(&mut s, 7, t), !left, "{what}");
            // This one goes too soon as well, without another letter: still there.
            s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: None }, t);
            s.helper_gone();
            assert_eq!(s.left_over(), if left { vec![1] } else { vec![] }, "{what}");
        }
    }

    /// What was pressed while no helper watched can be somebody's at the PC: the next one has to know since when.
    #[test]
    fn a_new_helper_hears_until_when_the_one_before_watched() {
        let (mut s, t) = with(1);
        let start = |s: &mut Service, watch, t| {
            helper_at_the_field(s, watch, t);
            asked(&s.take_to_helper())
        };
        let (n, before) = start(&mut s, 6, t);
        assert_eq!(before, Before::Unwatched(0), "nobody ever has");
        s.from_helper(FromHelper::Clean { n, clean: true, seen: t + 1, prompt_pid: None }, t);
        let (ToHelper::End(n), _) = s.helper_ends() else { panic!() };
        s.last_word(n - 1, true, t + 9, None);
        s.last_word(n, true, t + 5, None);
        assert_eq!(start(&mut s, 7, t).1, Before::Unwatched(t + 5));
        // This one crashes.
        s.helper_gone();
        assert_eq!(start(&mut s, 8, t).1, Before::Unwatched(t + 5));
        s.helper_gone();
        // Somebody else has this number now.
        s.signed_in(Some(BTreeMap::new()), Some(1), t);
        s.signed_in(Some([(1, Some(KIM.to_string()))].into()), Some(1), t);
        assert_eq!(start(&mut s, 9, t).1, Before::Unwatched(0));
    }

    #[test]
    fn a_field_that_windows_made_anew_is_clean() {
        let typed = || {
            let (mut s, t) = with(1);
            helper_at_the_field(&mut s, 6, t);
            says_clean(&mut s, true, t);
            press(&mut s, 6, t);
            (s, t)
        };
        // Without a viewer: the session is unlocked, or nobody is signed in there any more.
        for signed_out in [false, true] {
            let (mut s, t) = typed();
            s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t);
            s.helper_gone();
            s.looked_aside(1, &locked());
            s.signed_in(None, Some(1), t);
            s.broker_gone();
            assert_eq!(s.left_over(), [1]);
            if signed_out {
                s.signed_in(Some(BTreeMap::new()), Some(1), t);
            } else {
                s.looked_aside(1, &desktop(1, KIM));
            }
            assert!(s.left_over().is_empty());
        }
        // With one: a prompt that has ended, or the clock.
        for f in [desktop(1, KIM), locked()] {
            let (mut s, t) = typed();
            s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, t);
            says_clean(&mut s, false, t);
            look(&mut s, &field(), t);
            press(&mut s, 7, t);
            s.take_to_helper();
            saw(&mut s, View::Elsewhere { for_ms: 0 }, t);
            look(&mut s, &f, t);
            assert_eq!(s.take_to_helper(), [ToHelper::Show(0)], "a key can still be on its way");
            look(&mut s, &f, t);
            assert_eq!(says_clean(&mut s, true, t), Before::Unwatched(t), "what comes after this look is news");
            look(&mut s, &f, t);
            assert_eq!(s.take_to_helper(), [], "once");
            s.helper_gone();
            assert!(!s.left_over.contains(&1));
            // Nor does it matter to the next helper.
            s.left_over.insert(1);
            if f == desktop(1, KIM) {
                look(&mut s, &f, t);
                assert!(!s.left_over.contains(&1));
            }
        }
    }

    /// A screen saver that comes over the lock screen leaves the letters in its field. Its desktop isn't the clock.
    #[test]
    fn another_desktop_over_the_field_doesnt_clean_it() {
        for view in [View::Unknown, View::Other, View::Saver] {
            let (mut s, t) = with(1);
            helper_at_the_field(&mut s, 6, t);
            says_clean(&mut s, true, t);
            press(&mut s, 6, t);
            s.take_to_helper();
            for _ in 0..3 {
                saw(&mut s, view, t);
                look(&mut s, &locked(), t);
                assert!(!s.take_to_helper().iter().any(|m| matches!(m, ToHelper::Clear { .. })), "{view:?}");
            }
            s.helper_gone();
            assert_eq!(s.left_over, [1].into(), "{view:?}");
        }
    }

    /// Without this a Mac that comes while one runs over the locked PC sees nothing and can't do anything.
    #[test]
    fn a_key_ends_a_screen_saver_over_the_lock_screen() {
        for clock in [Some(PastClock::AnyKey), Some(PastClock::Attention), Some(PastClock::AtThePc), None] {
            let (mut s, t) = with(1);
            let f = Facts { clock, ..locked() };
            look(&mut s, &f, t);
            s.helper_started(1, t);
            saw(&mut s, View::Saver, t);
            assert_eq!(look(&mut s, &f, t), screen_at(Screen::closed(Kind::Lock, Why::Clock), t));
            let mut says = look(&mut s, &f, t);
            assert_eq!(s.past_the_clock(1, &f, &mut says, t), None, "nobody asked");
            s.from_broker(ToService::ShowSignIn { session: 1, watch: 6 }, t);
            let mut says = look(&mut s, &f, t);
            assert_eq!(s.past_the_clock(1, &f, &mut says, t), Some(PastClock::Saver), "{clock:?}");
        }
    }

    /// Windows calls the session open until a while after the saver has ended. What somebody types blindly in that time must
    /// not go to the ordinary Glide.
    #[test]
    fn a_screen_saver_with_a_password_counts_as_the_lock_screen() {
        for asks in [true, false] {
            let (mut s, t) = at_the_desktop(1);
            let open = Facts { saver_asks: asks, ..desktop(1, KIM) };
            look(&mut s, &open, t);
            assert_eq!(s.needs_helper(), None);
            s.helper_gone();
            let f = Facts { programs: Some(Programs { saver: true, ..Programs::default() }), ..open.clone() };
            assert_ne!(look(&mut s, &f, t), says_at(Kind::Desktop, t), "nobody has looked yet");
            assert_eq!(s.needs_helper(), Some(1));
            s.helper_started(1, t);
            let t = t + 1;
            saw(&mut s, View::Saver, t);
            assert_eq!(look(&mut s, &f, t), if asks { screen_at(Screen::closed(Kind::Lock, Why::Clock), t) } else { says_at(Kind::Desktop, t) });
            // The viewer's key.
            s.from_broker(ToService::ShowSignIn { session: 1, watch: 6 }, t);
            let mut says = look(&mut s, &f, t);
            assert_eq!(s.past_the_clock(1, &f, &mut says, t), asks.then_some(PastClock::Saver));
            // It has gone, and Windows still calls the session open.
            for (view, f) in [(View::Unknown, &f), (View::Unknown, &open), (LOCK, &open)] {
                saw(&mut s, view, t + 1);
                assert_eq!(look(&mut s, f, t + 1), says_at(Kind::Other, t + 1), "{view:?}");
            }
            // One that nobody had to sign in after.
            saw(&mut s, View::Elsewhere { for_ms: 0 }, t + 2);
            assert_eq!(look(&mut s, &open, t + 2), says_at(Kind::Desktop, t + 2));
            assert_eq!(s.needs_helper(), None);
        }
    }

    #[test]
    fn input_goes_to_the_window_that_was_found_last() {
        let (mut s, t) = with(1);
        let input = Input::KeyPress { usage: 4, modifiers: 0 };
        let give = |s: &mut Service, watch, prompt| s.from_broker(ToService::Input { session: 1, watch, prompt, at: t, input }, t);
        let seen = |s: &mut Service, watch| drop(s.from_broker(ToService::DropSeen { session: 1, watch }, t));
        let dropped = |watch| vec![FromService::Dropped { session: 1, watch, wait: 0 }];
        assert_eq!(give(&mut s, 6, 9), dropped(6), "no helper");
        seen(&mut s, 6);
        look(&mut s, &field(), t);
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        assert_eq!(give(&mut s, 6, 9), dropped(6), "the service hasn't looked yet");
        look(&mut s, &field(), t);
        s.take_to_helper();
        // The window is there now, but more can be on its way behind the first one.
        assert_eq!((give(&mut s, 6, 9), s.take_to_helper()), (vec![], vec![]), "nothing behind a missing letter");
        seen(&mut s, 5);
        assert_eq!((give(&mut s, 6, 9), s.take_to_helper()), (vec![], vec![]), "said by the connection before");
        seen(&mut s, 6);
        assert_eq!(give(&mut s, 6, 9), []);
        assert_eq!(s.take_to_helper(), [ToHelper::DropSeen, ToHelper::Input { prompt: 9, at: t, input }]);
        assert_eq!((give(&mut s, 5, 9), s.take_to_helper()), (vec![], vec![]), "the connection before");
        // The helper drops one.
        assert_eq!(s.from_helper(FromHelper::Dropped, t), dropped(6));
        assert_eq!((give(&mut s, 6, 9), s.take_to_helper()), (vec![], vec![]));
        // A new connection starts anew, but only after a look.
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, t);
        assert_eq!(give(&mut s, 7, 9), dropped(7));
        seen(&mut s, 7);
        look(&mut s, &field(), t);
        assert_eq!(give(&mut s, 7, 9), []);
        assert_eq!(s.from_helper(FromHelper::KeyHeld(0x28), t), [FromService::KeyHeld { session: 1, watch: 7, usage: 0x28 }]);
        // A viewer that may not use the lock screen.
        s.from_broker(ToService::Viewer { session: 1, watch: 8, viewer: Some([9; 32]) }, t);
        look(&mut s, &field(), t);
        assert_eq!(give(&mut s, 8, 9), dropped(8));
        s.from_broker(ToService::Viewer { session: 1, watch: 8, viewer: None }, t);
        assert_eq!(s.from_helper(FromHelper::Dropped, t), [], "nobody to tell");
    }

    #[test]
    fn a_remote_unlock_is_followed_by_a_lock() {
        let (mut s, t) = with(1);
        let seen = |locked| Seen { at_the_screen: true, locked: Some(locked) };
        look(&mut s, &field(), t);
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        look(&mut s, &field(), t);
        s.lock_state(1, seen(true), t);
        s.from_broker(ToService::Input { session: 1, watch: 6, prompt: 9, at: t, input: Input::KeyPress { usage: 4, modifiers: 0 } }, t);
        assert_eq!(s.notes().len(), 1);
        s.lock_state(1, seen(false), t + 500);
        let gone = t + GONE + 1;
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t + 600);
        let log = s.take_log();
        let has = |log: &[String], what: &str| log.iter().any(|l| l.contains(what));
        assert!(has(&log, "“Mac 1”") && has(&log, "can use the lock screen now") && has(&log, "and sent input.") && has(&log, "Session 1 was unlocked"), "{log:?}");
        assert_eq!((s.lock_now(gone - 1), s.to_lock(Some(1))), (vec![], [1].into()));
        for n in 0..4 {
            s.lock_state(1, seen(false), gone + n * 1000);
            assert_eq!(s.lock_now(gone + n * 1000), [(1, if n < 3 { Do::Lock } else { Do::LockOrDisconnect })]);
        }
        // Whoever connects now hears that it doesn't work, and then that it did.
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, gone + 4000);
        let result = |says: Vec<FromService>| says.into_iter().find_map(|m| if let FromService::LockResult { watch: 7, locked, .. } = m { Some(locked) } else { None });
        let open = desktop(1, KIM);
        assert_eq!(result(look(&mut s, &open, gone + 4000)), Some(false));
        assert_eq!(result(look(&mut s, &open, gone + 4100)), None, "once");
        s.lock_state(1, seen(true), gone + 4200);
        assert_eq!(result(look(&mut s, &locked(), gone + 4200)), Some(true));
        assert!(s.notes().is_empty() && has(&s.take_log(), "is locked again"));
    }

    #[test]
    fn what_is_taken_for_a_moment_is_tried_again() {
        // How often it was tried and waited for, when it works at the `works`th try.
        let run = |works: u32| {
            let (mut tried, mut waited) = (0, 0);
            let end = patiently(5, || waited += 1, || {
                tried += 1;
                if tried >= works { Ok(tried) } else { Err(tried) }
            });
            (end, tried, waited)
        };
        assert_eq!(run(1), (Ok(1), 1, 0), "nobody waits for what works");
        assert_eq!(run(3), (Ok(3), 3, 2));
        assert_eq!(run(5), (Ok(5), 5, 4));
        assert_eq!(run(6), (Err(5), 5, 4), "it gives up, and says why the last one failed");
    }

    #[test]
    fn what_didnt_work_is_done_later_and_only_once() {
        let (start, tried) = (Instant::now(), std::cell::Cell::new(0));
        let mut u = UntilItWorks::new();
        let mut at = |s, works| {
            u.done(|| start + Duration::from_secs(s), || {
                tried.set(tried.get() + 1);
                works
            })
        };
        assert!(!at(0, false));
        assert!(!at(4, true), "not with every line");
        assert_eq!(tried.get(), 1);
        assert!(!at(5, false) && !at(9, true));
        assert_eq!(tried.get(), 2);
        assert!(at(10, true), "never too late");
        assert!(at(10, false) && at(1000, false));
        assert_eq!(tried.get(), 3, "what has worked stays so");
        // Windows takes seven seconds to say no.
        let (mut u, clock) = (UntilItWorks::new(), std::cell::Cell::new(0));
        let mut at = |s| {
            clock.set(s);
            let before = tried.get();
            u.done(|| start + Duration::from_secs(clock.get()), || {
                tried.set(before + 1);
                clock.set(s + 7);
                false
            });
            tried.get() > before
        };
        assert_eq!([0, 7, 11, 12].map(&mut at), [true, false, false, true], "the pause counts from the end of a try");
    }

    /// Fast user switching: two sessions that computers have unlocked, and only one of them could be disconnected.
    #[test]
    fn a_stopping_service_forgets_no_session_for_another_one() {
        // From before a restart, so nobody knows yet whether they are locked.
        let mut s = Service::new(list(), &[(1, 2), (2, 2), (3, 0)].into(), 100_000);
        let mut stopping = |gone: &[Session], screen| s.stopping(&gone.iter().copied().collect(), screen);
        assert_eq!(stopping(&[], Some(1)), [1, 2]);
        assert_eq!(stopping(&[2], Some(1)), [1]);
        assert_eq!(stopping(&[1], None), [2], "also if the other one isn't at the screen");
        assert_eq!(stopping(&[1], Some(1)), [1, 2], "Windows has brought it back");
        assert!(stopping(&[1, 2], Some(3)).is_empty());
    }

    /// The key that ends a screen saver isn't one at the lock screen yet: for a moment Windows still calls the session open.
    #[test]
    fn ending_a_screen_saver_is_no_unlock() {
        let (mut s, t) = at_the_desktop(1);
        let f = Facts { programs: Some(Programs { saver: true, ..Programs::default() }), ..desktop(1, KIM) };
        let seen = |locked| Seen { at_the_screen: true, locked: Some(locked) };
        look(&mut s, &f, t);
        s.lock_state(1, seen(false), t);
        saw(&mut s, View::Saver, t);
        s.from_broker(ToService::ShowSignIn { session: 1, watch: 6 }, t);
        let mut says = look(&mut s, &f, t);
        assert_eq!(s.past_the_clock(1, &f, &mut says, t), Some(PastClock::Saver));
        for ms in [250, 500, 750] {
            s.lock_state(1, seen(false), t + ms);
        }
        let unlocked = |s: &mut Service| s.take_log().iter().any(|l| l.contains("was unlocked"));
        assert!(!unlocked(&mut s) && s.lock_now(t + 750).is_empty());
        // Then it is locked, and Windows Hello can sign in on that key.
        s.lock_state(1, seen(true), t + 1000);
        assert!(!unlocked(&mut s));
        s.lock_state(1, seen(false), t + 1250);
        assert!(unlocked(&mut s));
    }

    #[test]
    fn the_event_log_says_what_a_stopping_service_locked() {
        let (mut s, t) = with(1);
        let seen = |locked| Seen { at_the_screen: true, locked: Some(locked) };
        look(&mut s, &field(), t);
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        look(&mut s, &field(), t);
        s.lock_state(1, seen(true), t);
        s.from_broker(ToService::Input { session: 1, watch: 6, prompt: 9, at: t, input: Input::KeyPress { usage: 0x28, modifiers: 0 } }, t);
        s.lock_state(1, seen(false), t + 500);
        // The viewer is still there, so nothing is due, but the service is told to stop.
        assert_eq!((s.lock_now(t + 500), s.stopping(&BTreeSet::new(), Some(1))), (vec![], vec![1]));
        s.lock_state(1, seen(true), t + 700);
        assert!(s.stopping(&BTreeSet::new(), Some(1)).is_empty());
        let log = s.last_log();
        let lines = |what: &str| log.iter().filter(|l| l.contains(what)).count();
        assert_eq!((lines("Session 1 was unlocked"), lines("Session 1 was locked because this service is stopping"), lines("is locked again")), (1, 1, 0), "{log:?}");
        // Nothing to lock again. The Enter went to a helper that hasn't said what became of it.
        assert_eq!(s.notes(), [(1, LEFT_OVER)].into());
    }

    /// Whoever has taken over the broker can send it anything. That must not lock the person at the PC out.
    #[test]
    fn only_input_that_goes_out_leads_to_a_lock() {
        let enter = Input::KeyPress { usage: 0x28, modifiers: 0 };
        let seen = |locked| Seen { at_the_screen: true, locked: Some(locked) };
        // A session that doesn't exist, and one that isn't at the screen.
        for (other, exists) in [(999, false), (2, true)] {
            let (mut s, t) = with(1);
            for n in 0..10 {
                let t = t + n * 1000;
                s.from_broker(ToService::Viewer { session: other, watch: 9, viewer: Some([1; 32]) }, t);
                s.from_broker(ToService::ShowSignIn { session: other, watch: 9 }, t);
                for input in [enter, Input::SecureAttention, Input::KeyPress { usage: 4, modifiers: 0 }, Input::Click { x: 1, y: 1, button: super::super::wire::Button::Left }] {
                    for prompt in [0, 9] {
                        s.from_broker(ToService::DropSeen { session: other, watch: 9 }, t);
                        assert_eq!(s.from_broker(ToService::Input { session: other, watch: 9, prompt, at: t, input }, t), [FromService::Dropped { session: other, watch: 9, wait: 0 }]);
                    }
                }
                // The person at the PC works in session 1.
                s.lock_state(1, seen(false), t);
                if exists {
                    s.lock_state(other, Seen { at_the_screen: false, locked: Some(true) }, t);
                }
                s.lock_state(1, seen(false), t + 500);
                assert_eq!((s.lock_now(t + 500), s.notes()), (vec![], BTreeMap::new()), "{other}");
            }
        }
        // The same for the session at the screen: the wish alone changes nothing. When the key is really pressed, it counts.
        let (mut s, t) = with(1);
        s.from_broker(ToService::ShowSignIn { session: 1, watch: 6 }, t);
        s.from_broker(ToService::Input { session: 1, watch: 6, prompt: 9, at: t, input: enter }, t);
        assert!(s.notes().is_empty());
        look(&mut s, &locked(), t);
        s.helper_started(1, t);
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t);
        s.from_broker(ToService::ShowSignIn { session: 1, watch: 6 }, t);
        let mut says = look(&mut s, &locked(), t);
        assert_eq!(s.past_the_clock(1, &locked(), &mut says, t), Some(PastClock::AnyKey));
        assert_eq!(s.notes().len(), 1);
    }

    #[test]
    fn letters_in_a_field_survive_a_restart_of_the_service() {
        let (mut s, t) = with(1);
        helper_at_the_field(&mut s, 6, t);
        says_clean(&mut s, true, t);
        assert!(s.notes().is_empty());
        press(&mut s, 6, t);
        assert_eq!(s.notes(), [(1, 1 | LEFT_OVER)].into(), "before the helper gets the letter");
        // The service crashes, or it stops and the helper couldn't clear the field.
        let kept = s.notes();
        let mut s = Service::new(list(), &kept, t);
        assert_eq!((s.notes(), s.left_over()), (kept, vec![1]));
        helper_at_the_field(&mut s, 7, t);
        assert_eq!(says_clean(&mut s, false, t), Before::LeftOver);
        let (ToHelper::End(n), _) = s.helper_ends() else { panic!() };
        s.last_word(n, true, t, None);
        assert_eq!(s.notes().get(&1).map_or(0, |b| b & LEFT_OVER), 0);
    }

    #[test]
    fn notes_that_couldnt_be_kept_are_tried_again() {
        let mut k = Kept::new(BTreeMap::new());
        let (none, one) = (BTreeMap::new(), BTreeMap::from([(1, 1)]));
        assert_eq!((k.due(&none), k.due(&one)), (None, Some(0)));
        let no = |_: &BTreeMap<Session, u32>| Err("full".to_string());
        assert_eq!(k.keep(one.clone(), 5000, no), Some("full".into()));
        assert_eq!(k.due(&one), Some(5000 + KEEP_AGAIN));
        assert_eq!(k.keep(one.clone(), 5000 + KEEP_AGAIN - 1, |_| panic!("too soon")), None);
        assert_eq!(k.keep(one.clone(), 5000 + KEEP_AGAIN, no), None, "one line for all of them");
        assert_eq!(k.keep(one.clone(), 5000 + 2 * KEEP_AGAIN, |n| if *n == one { Ok(()) } else { Err("other notes".into()) }), None);
        assert_eq!((k.due(&one), k.due(&none)), (None, Some(0)));
        assert_eq!(k.keep(one.clone(), 9000, |_| panic!("the same")), None);
        assert_eq!(k.keep(none, 9000, no), Some("full".into()), "a new trouble");
    }

    #[test]
    fn ctrl_alt_del_only_where_windows_lets_a_service_send_it() {
        let ask = |s: &mut Service, prompt| s.from_broker(ToService::Input { session: 1, watch: 6, prompt, at: 100_000, input: Input::SecureAttention }, 100_000);
        for (what, clock, after, good) in [
            ("allowed", Some(PastClock::Attention), LOCK, true),
            ("not needed", Some(PastClock::AnyKey), LOCK, false),
            ("only at the PC", Some(PastClock::AtThePc), LOCK, false),
            ("Windows doesn't say", None, LOCK, false),
            ("another window meanwhile", Some(PastClock::Attention), View::Open { program: Program::Lock, pid: 5, prompt: 10 }, false),
        ] {
            let (mut s, t) = with(1);
            look(&mut s, &field(), t);
            s.helper_started(1, t);
            saw(&mut s, LOCK, t);
            look(&mut s, &field(), t);
            s.take_to_helper();
            assert_eq!(ask(&mut s, 9), []);
            saw(&mut s, after, t);
            let f = Facts { clock, ..field() };
            let mut says = look(&mut s, &f, t);
            let how = s.past_the_clock(1, &f, &mut says, t);
            assert_eq!(how, good.then_some(PastClock::Attention), "{what}");
            assert_eq!(says[1..], if good { vec![] } else { vec![FromService::Dropped { session: 1, watch: 6, wait: 0 }] }, "{what}");
            assert!(!s.take_to_helper().iter().any(|m| matches!(m, ToHelper::Input { .. })), "the helper never gets it");
        }
    }

    /// Windows shows "Press Ctrl+Alt+Del", and the helper runs.
    fn before_the_field() -> (Service, Tick, Facts) {
        let (mut s, t) = with(1);
        look(&mut s, &field(), t);
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        look(&mut s, &field(), t);
        s.take_to_helper();
        (s, t, Facts { clock: Some(PastClock::Attention), ..field() })
    }

    #[test]
    fn only_the_viewer_waits_after_wrong_passwords() {
        let (mut s, t, f) = before_the_field();
        let seen = |locked| Seen { at_the_screen: true, locked: Some(locked) };
        let give = |s: &mut Service, watch, usage| s.from_broker(ToService::Input { session: 1, watch, prompt: 9, at: t, input: Input::KeyPress { usage, modifiers: 0 } }, t);
        s.lock_state(1, seen(true), t);
        for n in 0..3 {
            assert_eq!((give(&mut s, 6, 4), give(&mut s, 6, 0x28), s.take_to_helper().len()), (vec![], vec![], 2), "{n}");
            s.lock_state(1, seen(true), t);
        }
        let waits = |s: &mut Service| s.take_log().into_iter().find(|l| l.contains("has to wait"));
        assert_eq!(waits(&mut s), None, "Windows can still unlock it");
        let dropped = |watch| vec![FromService::Dropped { session: 1, watch, wait: 5 }];
        assert_eq!(give(&mut s, 6, 4), dropped(6));
        assert_eq!(waits(&mut s).unwrap(), "A computer has sent 3 passwords to session 1 through Glide without unlocking it. It has to wait for 5 seconds now. The PC's own keyboard doesn't.");
        assert_eq!((give(&mut s, 6, 0x28), s.take_to_helper()), (vec![], vec![]), "nothing behind it");
        // Another connection, or the same Mac again, doesn't get around it.
        let again = |s: &mut Service, watch| {
            s.from_broker(ToService::Viewer { session: 1, watch, viewer: Some([1; 32]) }, t);
            look(s, &f, t);
            assert_eq!(give(s, watch, 4), dropped(watch));
        };
        again(&mut s, 7);
        // Nor another helper, or another broker. Neither has a part in this count.
        s.helper_gone();
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        again(&mut s, 8);
        s.broker_gone();
        s.helper_gone();
        for who in [None, Some([(1, Some(KIM.to_string()))].into())] {
            s.signed_in(who, Some(1), t);
        }
        look(&mut s, &f, t);
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        again(&mut s, 7);
        assert_eq!(waits(&mut s), None, "one line for each pause");
        // Someone unlocks the PC.
        s.from_broker(ToService::DropSeen { session: 1, watch: 7 }, t);
        s.lock_state(1, seen(false), t);
        s.take_to_helper();
        assert_eq!((give(&mut s, 7, 4), s.take_to_helper().len()), (vec![], 1));
    }

    /// It clicks, goes, and somebody at the PC has unlocked and is locked out again. Twice, and nothing of any viewer goes
    /// to that lock screen for a quarter of an hour, not even the key at the clock.
    #[test]
    fn a_viewer_that_locks_somebody_out_again_and_again_has_to_wait() {
        let (mut s, mut t, f) = before_the_field();
        let seen = |locked| Seen { at_the_screen: true, locked: Some(locked) };
        let click = Input::Click { x: 1, y: 1, button: super::super::wire::Button::Left };
        for (round, watch) in [6, 7].into_iter().enumerate() {
            s.lock_state(1, seen(true), t);
            s.from_broker(ToService::Alive { session: 1, watch }, t);
            saw(&mut s, LOCK, t);
            look(&mut s, &f, t);
            assert_eq!(s.from_broker(ToService::Input { session: 1, watch, prompt: 9, at: t, input: click }, t), [], "{round}");
            s.from_broker(ToService::Viewer { session: 1, watch, viewer: None }, t);
            t += 60_000;
            s.lock_state(1, seen(false), t);
            assert_eq!(s.lock_now(t), [(1, Do::Lock)], "{round}");
            t += 1000;
            s.lock_state(1, seen(true), t);
            assert_eq!(s.take_log().iter().filter(|l| l.contains("No computer can use that lock screen through Glide for 15 minutes")).count(), round);
            s.from_broker(ToService::Viewer { session: 1, watch: watch + 1, viewer: Some([1; 32]) }, t);
            for m in s.take_to_helper() {
                if let ToHelper::Clear { n, .. } = m {
                    s.from_helper(FromHelper::Clean { n, clean: true, seen: t, prompt_pid: None }, t);
                }
            }
        }
        saw(&mut s, LOCK, t);
        look(&mut s, &f, t);
        let asks = |s: &mut Service, t| {
            let mut all = s.from_broker(ToService::ShowSignIn { session: 1, watch: 8 }, t);
            for input in [click, Input::KeyPress { usage: 4, modifiers: 0 }, Input::SecureAttention] {
                s.from_broker(ToService::DropSeen { session: 1, watch: 8 }, t);
                all.extend(s.from_broker(ToService::Input { session: 1, watch: 8, prompt: 9, at: t, input }, t));
            }
            all
        };
        assert_eq!(asks(&mut s, t), vec![FromService::Dropped { session: 1, watch: 8, wait: 899 }; 4]);
        // An unlock at the PC doesn't end it.
        s.lock_state(1, seen(false), t);
        s.lock_state(1, seen(true), t);
        assert_eq!(asks(&mut s, t)[0], FromService::Dropped { session: 1, watch: 8, wait: 899 });
        // It ends by itself.
        let late = t + 899_000;
        s.from_broker(ToService::Alive { session: 1, watch: 8 }, late);
        assert_eq!(s.from_broker(ToService::ShowSignIn { session: 1, watch: 8 }, late), []);
    }

    /// Enter after a wrong password closes Windows' message, and isn't a try. When something else has closed it, the same
    /// Enter sends off an empty field, and Windows counts that.
    #[test]
    fn closing_the_message_another_way_hides_no_try() {
        let letter = Input::KeyPress { usage: 4, modifiers: 0 };
        let arrow = Input::Click { x: 1, y: 1, button: super::super::wire::Button::Left };
        let enter = Input::KeyPress { usage: 0x28, modifiers: 0 };
        for ctrl_alt_del in [false, true] {
            let (mut s, mut t, f) = before_the_field();
            let mut watch = 6;
            // What Windows counts: wrong ones, each less than ten minutes after the one before.
            let (mut last, mut count, mut most) = (t, 0, 0);
            for _ in 0..20 {
                for input in [letter, arrow, enter] {
                    if input == enter && ctrl_alt_del {
                        s.from_broker(ToService::Input { session: 1, watch, prompt: 9, at: t, input: Input::SecureAttention }, t);
                        let mut says = look(&mut s, &f, t);
                        s.past_the_clock(1, &f, &mut says, t);
                        t += FIELD_COMES;
                    } else if input == enter {
                        watch += 1;
                        s.from_broker(ToService::Viewer { session: 1, watch, viewer: Some([1; 32]) }, t);
                        t += 1000;
                    }
                    // Until it goes out.
                    loop {
                        s.from_broker(ToService::Alive { session: 1, watch }, t);
                        s.lock_state(1, Seen { at_the_screen: true, locked: Some(true) }, t);
                        saw(&mut s, LOCK, t);
                        for m in s.take_to_helper() {
                            if let ToHelper::Clear { n, .. } = m {
                                s.from_helper(FromHelper::Clean { n, clean: true, seen: t, prompt_pid: None }, t);
                            }
                        }
                        look(&mut s, &f, t);
                        s.from_broker(ToService::DropSeen { session: 1, watch }, t);
                        match s.from_broker(ToService::Input { session: 1, watch, prompt: 9, at: t, input }, t)[..] {
                            [] => break,
                            [FromService::Dropped { wait, .. }] if wait > 0 => t += Tick::from(wait) * 1000,
                            ref other => panic!("{other:?}"),
                        }
                    }
                    assert!(s.take_to_helper().iter().any(|m| matches!(m, ToHelper::Input { .. })));
                    if input != letter {
                        count = if t - last >= 600_000 { 1 } else { count + 1 };
                        (last, most) = (t, most.max(count));
                    }
                }
            }
            assert_eq!(most, 6, "Ctrl+Alt+Del: {ctrl_alt_del}");
        }
    }

    /// A viewer that sends its third one and goes at once.
    #[test]
    fn who_leaves_after_wrong_passwords_is_in_the_log() {
        for (locked, stops) in [(true, false), (false, false), (true, true)] {
            let (mut s, t, _) = before_the_field();
            let seen = Seen { at_the_screen: true, locked: Some(locked) };
            s.lock_state(1, seen, t);
            for _ in 0..3 {
                for usage in [4, 0x28] {
                    s.from_broker(ToService::Input { session: 1, watch: 6, prompt: 9, at: t, input: Input::KeyPress { usage, modifiers: 0 } }, t);
                }
            }
            s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t);
            s.broker_gone();
            assert!(s.looks() && s.to_lock(None).contains(&1), "{locked}");
            let waits = |l: Vec<String>| l.iter().filter(|l| l.contains("has to wait")).count();
            assert_eq!(waits(s.take_log()), 0);
            if stops {
                assert_eq!(waits(s.last_log()), 1);
            } else {
                s.lock_state(1, seen, t + 30_000);
                assert_eq!(waits(s.take_log()), 1, "{locked}");
            }
        }
    }

    #[test]
    fn nothing_overtakes_ctrl_alt_del() {
        let give = |s: &mut Service, input, t| s.from_broker(ToService::Input { session: 1, watch: 6, prompt: 9, at: t, input }, t);
        let dropped = [FromService::Dropped { session: 1, watch: 6, wait: 0 }];
        let (key, point) = (Input::KeyPress { usage: 4, modifiers: 0 }, Input::Pointer { x: 1, y: 2 });
        // While it waits for the look, and until the field is there.
        for sent in [None, Some(0), Some(FIELD_COMES - 1), Some(FIELD_COMES)] {
            let (mut s, t, f) = before_the_field();
            assert_eq!(give(&mut s, Input::SecureAttention, t), []);
            let mut says = look(&mut s, &f, t);
            if sent.is_some() {
                assert_eq!(s.past_the_clock(1, &f, &mut says, t), Some(PastClock::Attention));
            }
            let t = t + sent.unwrap_or(0);
            let ready = sent == Some(FIELD_COMES);
            assert_eq!((give(&mut s, point, t), s.take_to_helper().len()), (vec![], ready as usize), "the pointer moves on by itself, {sent:?}");
            assert_eq!(give(&mut s, key, t), if ready { vec![] } else { dropped.to_vec() }, "{sent:?}");
            assert_eq!((give(&mut s, key, t), s.take_to_helper().len()), (vec![], 2 * ready as usize), "nor what is behind it, {sent:?}");
        }
        // One that waited for too long, before the service and in it.
        let (mut s, t, _) = before_the_field();
        let old = ToService::Input { session: 1, watch: 6, prompt: 9, at: t, input: Input::SecureAttention };
        assert_eq!(s.from_broker(old, t + LATE + 1), dropped);
        for (after, good) in [(LATE, true), (LATE + 1, false)] {
            let (mut s, t, f) = before_the_field();
            give(&mut s, Input::SecureAttention, t);
            saw(&mut s, LOCK, t + after);
            let mut says = look(&mut s, &f, t + after);
            assert_eq!(s.past_the_clock(1, &f, &mut says, t + after).is_some(), good);
            assert_eq!(says[1..], if good { vec![] } else { dropped.to_vec() });
        }
    }

    #[test]
    fn a_lost_helper_drops_what_was_on_its_way() {
        let (mut s, t, _) = before_the_field();
        let give = |s: &mut Service| s.from_broker(ToService::Input { session: 1, watch: 6, prompt: 9, at: t, input: Input::KeyPress { usage: 4, modifiers: 0 } }, t);
        assert_eq!(give(&mut s), []);
        assert_eq!(s.helper_gone(), [FromService::Dropped { session: 1, watch: 6, wait: 0 }]);
        assert_eq!((s.helper_gone(), s.take_to_helper()), (vec![], vec![]), "once");
        s.helper_started(1, t);
        saw(&mut s, LOCK, t);
        look(&mut s, &field(), t);
        assert_eq!(give(&mut s), [], "nothing behind a missing letter");
        assert!(!s.take_to_helper().iter().any(|m| matches!(m, ToHelper::Input { .. })));
        // One that hangs: its window has closed long before the service gives it up.
        let (mut s, t, f) = before_the_field();
        look(&mut s, &f, t + VIEW_AGE + 1);
        assert_eq!(s.take_to_helper().last(), Some(&ToHelper::Show(0)));
        assert_eq!(s.helper_gone(), [FromService::Dropped { session: 1, watch: 6, wait: 0 }]);
        // A window that closed while the helper was well: that one says itself what it dropped.
        let (mut s, t, _) = before_the_field();
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t + 1);
        look(&mut s, &desktop(1, KIM), t + 1);
        assert_eq!(s.helper_gone(), []);
        // The viewer knows of an earlier drop already, nobody is there any more, or no window was open.
        let (mut s, _, _) = before_the_field();
        s.from_helper(FromHelper::Dropped, t);
        assert_eq!(s.helper_gone(), []);
        let (mut s, _, _) = before_the_field();
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t);
        assert_eq!(s.helper_gone(), []);
        let (mut s, t) = at_the_desktop(1);
        look(&mut s, &desktop(1, KIM), t);
        assert_eq!(s.helper_gone(), []);
    }

    #[test]
    fn past_the_clock_only_when_it_is_there() {
        let (mut s, t) = with(1);
        let ask = |s: &mut Service, watch| drop(s.from_broker(ToService::ShowSignIn { session: 1, watch }, t));
        let press = |s: &mut Service, f: &Facts, t| {
            let mut says = look(s, f, t);
            s.past_the_clock(1, f, &mut says, t)
        };
        look(&mut s, &locked(), t);
        s.helper_started(1, t);
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t);
        assert_eq!(press(&mut s, &locked(), t), None, "nobody asked");
        ask(&mut s, 5);
        assert_eq!(press(&mut s, &locked(), t), None, "the connection before");
        for f in [desktop(1, KIM), Facts { clock: Some(PastClock::AtThePc), ..locked() }, Facts { clock: None, ..locked() }, Facts { account: Some(LEE.into()), ..locked() }] {
            ask(&mut s, 6);
            assert_eq!(press(&mut s, &f, t), None, "{f:?}");
            assert_eq!(press(&mut s, &locked(), t), None, "a wish doesn't wait for a better moment");
        }
        // The answers above ended the need for a helper; it still says what it sees.
        ask(&mut s, 6);
        assert_eq!(press(&mut s, &locked(), t), Some(PastClock::AnyKey));
        // Its own limit: a new connection starts the broker's again.
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, t);
        ask(&mut s, 7);
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t + PRESS_AGAIN - 1);
        assert_eq!(press(&mut s, &locked(), t + PRESS_AGAIN - 1), None);
        ask(&mut s, 7);
        saw(&mut s, View::Elsewhere { for_ms: 0 }, t + PRESS_AGAIN);
        let attention = Facts { clock: Some(PastClock::Attention), ..locked() };
        assert_eq!(press(&mut s, &attention, t + PRESS_AGAIN), Some(PastClock::Attention));
        // The field is there already.
        saw(&mut s, LOCK, t + 9000);
        ask(&mut s, 7);
        assert_eq!(press(&mut s, &field(), t + 9000), None);
    }

    const PROMPT: View = View::Open { program: Program::Prompt, pid: 6, prompt: 9 };
    /// The sign-in field over it. No two windows have the same number.
    const OVER: View = View::Open { program: Program::Lock, pid: 5, prompt: 5 };
    const LETTER: Input = Input::KeyPress { usage: 4, modifiers: 0 };
    const ENTER: Input = Input::KeyPress { usage: 0x28, modifiers: 0 };
    const CLICK: Input = Input::Click { x: 1, y: 1, button: super::super::wire::Button::Left };

    fn prompt(pid: u32) -> Facts {
        Facts { programs: Some(Programs { prompt: true, ..Programs::default() }), confirmed: Some((Program::Prompt, pid)), ..desktop(1, KIM) }
    }
    /// Locked, with the prompt still behind it.
    fn behind() -> Facts {
        Facts { programs: Some(Programs { prompt: true, lock: true, ..Programs::default() }), ..field() }
    }
    fn front(s: &mut Service, view: View, f: &Facts, t: Tick) -> Vec<FromService> {
        saw(s, view, t);
        look(s, f, t)
    }
    fn give(s: &mut Service, prompt: u64, input: Input, t: Tick) -> Vec<FromService> {
        let watch = s.watched[&1].watch;
        s.from_broker(ToService::Input { session: 1, watch, prompt, at: t, input }, t)
    }
    /// Viewer 1 may do both, and is in front of a prompt. Nobody has asked Windows yet whether the PC is locked.
    fn at_the_prompt() -> (Service, Tick) {
        let mut both = entry(1, KIM);
        both.may.prompts = true;
        let t = 100_000;
        let mut s = Service::new(List::with(vec![both, entry(2, KIM)]), &BTreeMap::new(), t);
        comes(&mut s, 6, 1, t);
        (s, t)
    }
    /// This viewer, with a new helper that finds the field clean.
    fn comes(s: &mut Service, watch: u32, viewer: u8, t: Tick) -> Before {
        s.from_broker(ToService::Viewer { session: 1, watch, viewer: Some([viewer; 32]) }, t);
        s.helper_started(1, t);
        front(s, PROMPT, &prompt(6), t);
        says_clean(s, true, t)
    }
    /// The questions to the helper that wait.
    fn questions(s: &mut Service) -> Vec<(u32, Before)> {
        s.take_to_helper().into_iter().filter_map(|m| if let ToHelper::Clear { n, before } = m { Some((n, before)) } else { None }).collect()
    }

    #[test]
    fn a_prompt_is_for_viewers_that_may_answer_it() {
        let (mut s, t) = at_the_prompt();
        assert_eq!(front(&mut s, PROMPT, &prompt(6), t), screen_at(Screen::open(Kind::Prompt, 9), t));
        let picture = |s: &mut Service| s.from_helper(PICTURE, t).len();
        assert_eq!((picture(&mut s), give(&mut s, 9, LETTER, t)), (1, vec![]));
        assert!(s.take_to_helper().contains(&ToHelper::Input { prompt: 9, at: t, input: LETTER }));
        // The number of another one, such as the one before.
        assert_eq!(give(&mut s, 8, ENTER, t), [FromService::Dropped { session: 1, watch: 6, wait: 0 }]);
        // The next one behind it: another number, and nothing meant for the first.
        s.from_broker(ToService::DropSeen { session: 1, watch: 6 }, t);
        let next = View::Open { program: Program::Prompt, pid: 7, prompt: 10 };
        assert_eq!(front(&mut s, next, &prompt(7), t), screen_at(Screen::open(Kind::Prompt, 10), t));
        assert_eq!((picture(&mut s), give(&mut s, 9, ENTER, t)), (0, vec![FromService::Dropped { session: 1, watch: 6, wait: 0 }]));
        assert!(!s.take_to_helper().iter().any(|m| matches!(m, ToHelper::Input { .. })));
        // The other viewer may use the lock screen only.
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([2; 32]) }, t);
        assert_eq!(front(&mut s, PROMPT, &prompt(6), t), [FromService::Screen { session: 1, watch: 7, at: t, screen: Screen::closed(Kind::Prompt, Why::NotAllowed) }]);
        assert_eq!((picture(&mut s), give(&mut s, 9, ENTER, t)), (0, vec![FromService::Dropped { session: 1, watch: 7, wait: 0 }]));
        assert!(!s.take_to_helper().iter().any(|m| matches!(m, ToHelper::Input { .. })));
    }

    /// Whoever answers a prompt and goes leaves the PC as it was: nothing is locked after them.
    #[test]
    fn answering_a_prompt_locks_nothing() {
        let seen = |locked| Seen { at_the_screen: true, locked };
        for before in [None, Some(None), Some(Some(false))] {
            for inputs in [vec![ENTER], vec![CLICK], vec![LETTER, ENTER], vec![Input::KeyPress { usage: 0x1C, modifiers: super::super::wire::MOD_ALT }]] {
                let (mut s, t) = at_the_prompt();
                before.into_iter().for_each(|b| s.lock_state(1, seen(b), t));
                for i in &inputs {
                    assert_eq!(give(&mut s, 9, *i, t), []);
                }
                s.lock_state(1, seen(Some(false)), t);
                front(&mut s, View::Elsewhere { for_ms: 0 }, &desktop(1, KIM), t + 1);
                assert_eq!(s.again.saved(), BTreeMap::new(), "{before:?} {inputs:?}");
                s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t + 1);
                s.lock_state(1, seen(Some(false)), t + 2 * GONE);
                assert_eq!(s.lock_now(t + 2 * GONE), [], "{before:?} {inputs:?}");
            }
        }
    }

    /// Ctrl+Alt+Del and the key at the clock belong to the lock screen. The broker knows that, but the service doesn't rely on it.
    #[test]
    fn a_prompt_gets_no_ctrl_alt_del_and_no_key_for_the_clock() {
        let (mut s, t) = at_the_prompt();
        // Whatever Windows wants at the clock.
        for clock in [PastClock::Attention, PastClock::AnyKey] {
            let f = Facts { clock: Some(clock), ..prompt(6) };
            front(&mut s, PROMPT, &f, t);
            s.from_broker(ToService::DropSeen { session: 1, watch: 6 }, t);
            s.take_to_helper();
            assert_eq!(give(&mut s, 9, Input::SecureAttention, t), [FromService::Dropped { session: 1, watch: 6, wait: 0 }]);
            s.from_broker(ToService::DropSeen { session: 1, watch: 6 }, t);
            s.from_broker(ToService::ShowSignIn { session: 1, watch: 6 }, t);
            let mut says = front(&mut s, PROMPT, &f, t);
            assert_eq!(s.past_the_clock(1, &f, &mut says, t), None);
            assert_eq!(give(&mut s, 9, LETTER, t), [], "and nothing waits for a field that comes up");
        }
        assert_eq!((s.again.saved(), s.notes()), (BTreeMap::new(), [(1, IN_A_PROMPT | LEFT_OVER)].into()));
    }

    #[test]
    fn a_few_answers_make_no_viewer_wait_but_passwords_do() {
        let (mut s, t) = at_the_prompt();
        let alt = |usage| Input::KeyPress { usage, modifiers: super::super::wire::MOD_ALT };
        let waits = |s: &mut Service| s.take_log().into_iter().filter(|l| l.contains("has to wait")).collect::<Vec<_>>();
        // Seven prompts one after the other, and Escape as often as anybody likes.
        for (pid, i) in (6..).zip([ENTER, CLICK, alt(0x1C), alt(0x11), ENTER, CLICK, ENTER]) {
            let number = 3 + u64::from(pid);
            front(&mut s, View::Open { program: Program::Prompt, pid, prompt: number }, &prompt(pid), t);
            for i in [Input::KeyPress { usage: 0x29, modifiers: 0 }, i] {
                assert_eq!(give(&mut s, number, i, t), [], "{pid} {i:?}");
            }
        }
        assert_eq!(waits(&mut s), [""; 0]);
        // Any of them can have been an empty password, and Windows counts those. So the next one brings the long pause.
        front(&mut s, View::Open { program: Program::Prompt, pid: 13, prompt: 16 }, &prompt(13), t);
        assert_eq!(give(&mut s, 16, CLICK, t), []);
        assert_eq!(waits(&mut s), ["A computer has answered administrator prompts in session 1 many times through Glide without typing a password. Windows can count each of them as a wrong one. It has to wait for 900 seconds now. The PC's own keyboard and mouse don't."]);
        assert_eq!(give(&mut s, 16, ENTER, t), [FromService::Dropped { session: 1, watch: 6, wait: 900 }]);
        let (mut s, t) = at_the_prompt();
        // Three passwords at three prompts. It is in the log at once: no unlock can say that the last one was right.
        for (n, end) in [(0, ENTER), (1, CLICK), (2, ENTER)] {
            let (pid, number) = (6 + n, 9 + u64::from(n));
            front(&mut s, View::Open { program: Program::Prompt, pid, prompt: number }, &prompt(pid), t);
            assert_eq!((give(&mut s, number, LETTER, t), give(&mut s, number, end, t)), (vec![], vec![]));
        }
        assert_eq!(waits(&mut s), ["A computer has sent 3 passwords to session 1 through Glide, the last one to an administrator prompt. Glide can't see whether they were right. It has to wait for 5 seconds now. The PC's own keyboard doesn't."]);
        s.take_to_helper();
        assert_eq!(give(&mut s, 11, LETTER, t), [FromService::Dropped { session: 1, watch: 6, wait: 5 }]);
        // Neither the lock screen nor another connection gets around it.
        s.from_broker(ToService::DropSeen { session: 1, watch: 6 }, t);
        front(&mut s, OVER, &field(), t);
        assert_eq!(give(&mut s, 5, LETTER, t), [FromService::Dropped { session: 1, watch: 6, wait: 5 }]);
        comes(&mut s, 7, 1, t);
        front(&mut s, PROMPT, &prompt(6), t);
        assert_eq!(give(&mut s, 9, ENTER, t), [FromService::Dropped { session: 1, watch: 7, wait: 5 }]);
        assert_eq!(waits(&mut s), [""; 0]);
    }

    #[test]
    fn the_event_log_says_who_used_a_prompt_and_not_what_was_typed() {
        for (inputs, sent) in [(vec![], "no input"), (vec![Input::Pointer { x: 4321, y: 5 }, LETTER, ENTER], "input")] {
            let (mut s, t) = at_the_prompt();
            front(&mut s, PROMPT, &prompt(6), t);
            for i in inputs {
                give(&mut s, 9, i, t);
            }
            front(&mut s, PROMPT, &prompt(6), t + 1500);
            s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t + 1500);
            assert_eq!(s.take_log(), [format!("“Mac 1” (allowed for {KIM}) can use administrator prompts now."), format!("“Mac 1” (allowed for {KIM}) used administrator prompts for 2 s and sent {sent}.")]);
        }
        // The lock screen after it is another use.
        let (mut s, t) = at_the_prompt();
        s.take_log();
        front(&mut s, OVER, &field(), t);
        assert_eq!(s.take_log(), [format!("“Mac 1” (allowed for {KIM}) used administrator prompts for 0 s and sent no input."), format!("“Mac 1” (allowed for {KIM}) can use the lock screen now.")]);
        // One that may not leaves no line.
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([2; 32]) }, t);
        s.take_log();
        front(&mut s, PROMPT, &prompt(6), t);
        assert_eq!(s.take_log(), [""; 0]);
    }

    /// The helper remembers one field. Behind a lock screen it forgets the prompt's, which comes back with half a password in it.
    #[test]
    fn half_a_password_at_a_prompt_is_cleared_when_it_comes_back_from_behind_the_lock_screen() {
        // Locked, by a notice or by a look, and unlocked again.
        for notice in [true, false] {
            let (mut s, t) = at_the_prompt();
            give(&mut s, 9, LETTER, t);
            if notice {
                s.notice(1, Notice::Locked, t + 1);
            } else {
                front(&mut s, OVER, &behind(), t + 1);
            }
            s.take_to_helper();
            front(&mut s, OVER, &behind(), t + 2);
            assert_eq!(questions(&mut s), []);
            assert_eq!(s.notes().get(&1).map(|n| n & IN_A_PROMPT), Some(IN_A_PROMPT));
            // The question goes ahead of everything that shows it.
            front(&mut s, PROMPT, &prompt(6), t + 3);
            let orders = s.take_to_helper();
            let (n, before) = asked(&orders);
            assert_eq!(before, Before::LeftOver);
            let place = |m: &dyn Fn(&ToHelper) -> bool| orders.iter().position(m);
            assert!(place(&|m| matches!(m, ToHelper::Clear { .. })) < place(&|m| *m == ToHelper::Show(9)), "{orders:?}");
            assert_eq!(s.from_helper(PICTURE, t + 3), [], "not before it is clean");
            front(&mut s, PROMPT, &prompt(6), t + 4);
            assert_eq!(questions(&mut s), [], "once");
            s.from_helper(FromHelper::Clean { n, clean: false, seen: t + 4, prompt_pid: None }, t + 4);
            assert_eq!((s.from_helper(PICTURE, t + 4), s.notes().len()), (vec![], 1), "somebody at the PC is typing");
            s.from_helper(FromHelper::Clean { n, clean: true, seen: t + 5, prompt_pid: Some(6) }, t + 5);
            assert_eq!((s.from_helper(PICTURE, t + 5).len(), s.notes().len()), (1, 0));
            // The next lock screen is nothing to it.
            front(&mut s, OVER, &behind(), t + 6);
            front(&mut s, PROMPT, &prompt(6), t + 7);
            assert_eq!(questions(&mut s), []);
        }
    }

    #[test]
    fn what_is_said_about_the_lock_screen_says_nothing_about_the_prompt_behind_it() {
        // The viewer goes while the lock screen is in front, and another one comes to the prompt.
        let (mut s, t) = at_the_prompt();
        give(&mut s, 9, LETTER, t);
        front(&mut s, OVER, &behind(), t + 1);
        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t + 1);
        let (ToHelper::End(n), _) = s.helper_ends() else { panic!() };
        s.last_word(n, true, t + 1, None);
        assert_eq!((s.left_over(), s.notes().get(&1).map(|n| n & (IN_A_PROMPT | LEFT_OVER))), (vec![1], Some(IN_A_PROMPT)), "the lock screen's field is clean");
        s.looked_aside(1, &behind());
        assert_eq!(s.left_over(), [1]);
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, t + 2);
        s.helper_started(1, t + 2);
        s.take_to_helper();
        front(&mut s, PROMPT, &prompt(6), t + 2);
        let (n, before) = asked(&s.take_to_helper());
        assert_eq!((before, s.from_helper(PICTURE, t + 2)), (Before::LeftOver, vec![]));
        // This helper crashes, and the service too. The next ones still know.
        s.helper_gone();
        let mut s = Service::new(s.list.clone(), &s.notes(), t + 3);
        s.from_broker(ToService::Viewer { session: 1, watch: 8, viewer: Some([1; 32]) }, t + 3);
        s.helper_started(1, t + 3);
        s.take_to_helper();
        front(&mut s, PROMPT, &prompt(6), t + 3);
        let (m, before) = asked(&s.take_to_helper());
        assert_eq!(before, Before::LeftOver);
        // Locked again before the answer: that can be from before it.
        s.notice(1, Notice::Locked, t + 4);
        s.from_helper(FromHelper::Clean { n: m, clean: true, seen: t + 4, prompt_pid: Some(6) }, t + 4);
        assert_eq!(s.notes().get(&1).map_or(0, |n| n & IN_A_PROMPT), IN_A_PROMPT);
        front(&mut s, PROMPT, &prompt(6), t + 5);
        assert_eq!(asked(&s.take_to_helper()).1, Before::LeftOver, "after {n} and {m}");
    }

    #[test]
    fn a_prompt_that_has_ended_leaves_nothing_behind() {
        let next = View::Open { program: Program::Prompt, pid: 7, prompt: 10 };
        let kept = |s: &Service| s.notes().get(&1).map_or(0, |n| n & IN_A_PROMPT) != 0;
        for locked in [false, true] {
            for (what, end) in [("no such program runs", 0), ("the next one is in front", 1), ("signed out", 2), ("nobody was there to see it", 3)] {
                let (mut s, t) = at_the_prompt();
                s.signed_in(Some([(1, Some(KIM.to_string()))].into()), Some(1), t);
                assert!(!kept(&s));
                give(&mut s, 9, LETTER, t);
                if locked {
                    front(&mut s, OVER, &behind(), t + 1);
                }
                assert!(kept(&s));
                s.take_to_helper();
                match end {
                    0 => drop(front(&mut s, View::Elsewhere { for_ms: 0 }, &desktop(1, KIM), t + 2)),
                    1 => drop(front(&mut s, next, &prompt(7), t + 2)),
                    2 => drop(s.signed_in(Some(BTreeMap::new()), Some(1), t + 2)),
                    _ => {
                        s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t + 2);
                        s.looked_aside(1, &desktop(1, KIM));
                    }
                }
                assert!(!kept(&s), "{what}");
                assert_eq!(questions(&mut s), [], "{what}");
            }
        }
        // Without a lock in between, the helper's own memory does. When it says that the field is clean, that is all.
        let (mut s, t) = at_the_prompt();
        give(&mut s, 9, LETTER, t);
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, t);
        front(&mut s, PROMPT, &prompt(6), t);
        assert!(kept(&s));
        assert_eq!(says_clean(&mut s, true, t), Before::Known);
        assert!(!kept(&s));
        // A letter behind the question: the answer isn't about that one.
        s.from_broker(ToService::Viewer { session: 1, watch: 8, viewer: Some([1; 32]) }, t);
        front(&mut s, PROMPT, &prompt(6), t);
        let (n, _) = asked(&s.take_to_helper());
        give(&mut s, 9, LETTER, t);
        s.from_helper(FromHelper::Clean { n, clean: true, seen: t, prompt_pid: Some(6) }, t);
        assert!(kept(&s));
    }

    /// The lock screen can be there before Windows tells the service. What the helper then says is about that one's field, or
    /// about none at all.
    #[test]
    fn a_lock_that_nobody_has_heard_of_yet_hides_no_half_a_password() {
        let kept = |s: &Service| s.notes().get(&1).map_or(0, |n| n & IN_A_PROMPT) != 0;
        // The viewer has gone. The helper ends with the clock or the sign-in field in front, or with another prompt. Windows' word
        // comes after that, or never.
        for prompt_pid in [None, Some(7)] {
            for notice in [true, false] {
                let (mut s, t) = at_the_prompt();
                give(&mut s, 9, LETTER, t);
                s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: None }, t);
                let (ToHelper::End(n), _) = s.helper_ends() else { panic!() };
                s.last_word(n, true, t + 1, prompt_pid);
                assert!(kept(&s), "{prompt_pid:?}");
                if notice {
                    s.notice(1, Notice::Locked, t + 2);
                }
                // The same prompt comes back, with the next viewer in front of it.
                s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, t + 3);
                s.helper_started(1, t + 3);
                s.take_to_helper();
                front(&mut s, PROMPT, &prompt(6), t + 3);
                assert_eq!((asked(&s.take_to_helper()).1, s.from_helper(PICTURE, t + 3)), (Before::LeftOver, vec![]), "{prompt_pid:?} {notice}");
            }
        }
        // It ends with this very prompt in front: then its field is clean.
        let (mut s, t) = at_the_prompt();
        give(&mut s, 9, LETTER, t);
        let (ToHelper::End(n), _) = s.helper_ends() else { panic!() };
        s.last_word(n, true, t + 1, Some(6));
        assert!(!kept(&s));
        // Another viewer takes its place while the PC is locked. The helper goes on.
        for prompt_pid in [None, Some(6)] {
            let (mut s, t) = at_the_prompt();
            give(&mut s, 9, LETTER, t);
            s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, t + 1);
            let (n, before) = asked(&s.take_to_helper());
            assert_eq!(before, Before::Known);
            // It has seen the lock screen, or it hasn't said so.
            if prompt_pid.is_some() {
                saw(&mut s, OVER, t + 2);
            }
            s.from_helper(FromHelper::Clean { n, clean: true, seen: t + 2, prompt_pid }, t + 2);
            assert!(kept(&s), "{prompt_pid:?}");
            front(&mut s, PROMPT, &prompt(6), t + 3);
            assert_eq!((asked(&s.take_to_helper()).1, s.from_helper(PICTURE, t + 3)), (Before::LeftOver, vec![]), "{prompt_pid:?}");
        }
        // From before the service started nobody knows the process: any prompt that is clean will do, and no lock screen.
        for (prompt_pid, stays) in [(None, true), (Some(6), false)] {
            let mut s = Service::new(at_the_prompt().0.list.clone(), &[(1, IN_A_PROMPT)].into(), 100_000);
            s.from_broker(ToService::Viewer { session: 1, watch: 6, viewer: Some([1; 32]) }, t);
            s.helper_started(1, t);
            s.take_to_helper();
            front(&mut s, PROMPT, &prompt(6), t);
            let (n, before) = asked(&s.take_to_helper());
            s.from_helper(FromHelper::Clean { n, clean: true, seen: t, prompt_pid }, t);
            assert_eq!((before, kept(&s)), (Before::LeftOver, stays));
        }
    }

    /// The right mouse button opens a menu that can paste a password. A left click only answers.
    #[test]
    fn a_menu_at_a_prompt_can_leave_a_password_too() {
        for (button, stays) in [(Button::Right, true), (Button::Left, false)] {
            let (mut s, t) = at_the_prompt();
            assert_eq!(give(&mut s, 9, Input::Click { x: 1, y: 1, button }, t), []);
            assert_eq!(s.notes().get(&1).copied().unwrap_or(0), if stays { IN_A_PROMPT | LEFT_OVER } else { 0 }, "{button:?}");
        }
    }

    /// The prompt has letters, although the lock screen's field was clean. If the helper goes now, the next one has to know.
    #[test]
    fn what_was_left_counts_as_there_until_the_helper_says_that_it_is_gone() {
        let (mut s, t) = at_the_prompt();
        give(&mut s, 9, LETTER, t);
        front(&mut s, OVER, &behind(), t + 1);
        s.from_broker(ToService::Viewer { session: 1, watch: 7, viewer: Some([1; 32]) }, t + 1);
        assert_eq!(says_clean(&mut s, true, t + 1), Before::Known);
        assert!(!s.helper.as_ref().unwrap().field.dirty());
        front(&mut s, PROMPT, &prompt(6), t + 2);
        assert!(s.helper.as_ref().unwrap().field.dirty());
        assert_eq!(says_clean(&mut s, true, t + 2), Before::LeftOver);
        assert!(!s.helper.as_ref().unwrap().field.dirty());
    }
}

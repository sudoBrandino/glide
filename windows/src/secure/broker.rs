//! The broker's rules (docs/PROTOCOL.md §10): who may connect, pairing, signs of life and which
//! input counts. Bytes and events go in with the time; `Out` says what has to be done.
//!
//! Everything that reaches `open`, `data` and `closed` comes through the ordinary Glide, which
//! isn't trusted. Everything else comes from the service.

use super::wire::{Access, Challenge, Dropped, Input, Kind, Screen, ToBroker, ToViewer, Why, MAX_FROM_VIEWER};
use super::SECURE;
use crate::crypto::{Opener, Sealer};
use crate::handshake::{self, HostHandshake, HsError, CLIENT_PREAMBLE_LEN, HOST_FLAG_PAIRING_OPEN, MAX_HANDSHAKE_MSG};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use x25519_dalek::StaticSecret;

const HANDSHAKE_TIME: Duration = Duration::from_secs(5);
const TYPING_TIME: Duration = Duration::from_secs(60);
const COMPARING_TIME: Duration = Duration::from_secs(120);
const SAVING_TIME: Duration = Duration::from_secs(5);
const MINUTE: Duration = Duration::from_secs(60);
const HANDSHAKES_PER_SESSION: usize = 10;
/// Every session that has a place can use up its own: none takes them from another.
const HANDSHAKES_IN_ALL: usize = super::pipe_a::PLACES * HANDSHAKES_PER_SESSION;
const FAILED_PAIRINGS: u32 = 3;
const CHALLENGE_BUSY: Duration = Duration::from_secs(1);
const CHALLENGE_IDLE: Duration = Duration::from_secs(5);
/// An answer is a sign of life for this long after its challenge was sent.
const ALIVE_AGE: Duration = Duration::from_secs(10);
/// Without a sign of life for this long, the viewer counts as gone.
const GONE: Duration = Duration::from_secs(30);
/// Input counts for this long after its challenge was sent.
const INPUT_AGE: Duration = Duration::from_secs(2);
/// Input counts from this long after the viewer showed the prompt.
const AFTER_SHOWN: Duration = Duration::from_millis(500);
/// `ShowSignIn` counts at most once in this time.
const SIGN_IN_AGAIN: Duration = Duration::from_secs(2);
/// A screen counts for this long after the service looked. It looks several times a second: when it hangs,
/// nobody knows the screen, and an old "desktop" could hide a prompt.
pub const SCREEN_AGE: Duration = Duration::from_secs(2);

/// One inner connection. Never used again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Conn(pub u64);

/// A Windows session, as Windows names it.
pub type Session = u32;
pub type Key = [u8; 32];

/// `SecureClose.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum End {
    Done = 0,
    Unavailable = 1,
    Busy = 2,
    Protocol = 3,
    Versions = 4,
}

/// What a viewer is allowed to do, for one Windows account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Permissions {
    pub prompts: bool,
    pub lock: bool,
}

/// The list of allowed viewers. `account` is the SID of the session's Windows account.
pub trait Allowed {
    fn find(&self, viewer: &Key, account: &str) -> Option<Permissions>;
}

/// What the caller has to do, in this order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    /// Bytes of the inner connection, for the agent.
    Send(Conn, Vec<u8>),
    Close(Conn, End),
    // For the service:
    /// A viewer asks to pair. The set-up window asks for the code, which it never shows.
    Pairing { conn: Conn, session: Session, viewer: Key, name: String, code: u32 },
    /// The typed code was right: show this on the Ctrl+Alt+Del screen.
    ShowCode { conn: Conn, name: String, code: u32 },
    /// The person confirmed at the viewer. Save it, then call `saved`.
    Allow { conn: Conn, viewer: Key, name: String },
    /// This pairing is over without success.
    PairingFailed(Conn),
    CloseWindow,
    /// Which allowed viewer is connected to this session now. Screens reported before this don't count.
    Viewer(Session, Option<Key>),
    /// The viewer answered a recent challenge.
    Alive(Session),
    Input { session: Session, prompt: u64, input: Input },
    /// The viewer knows that input was dropped: the helper may accept input again.
    DropSeen(Session),
    Keyframe { session: Session, prompt: u64 },
    /// Get past the clock of the lock screen. The service checks first that it is there.
    ShowSignIn(Session),
}

enum Phase {
    /// Reading the preamble and msg1.
    First,
    /// Reading msg3.
    Third(Box<HostHandshake>),
    Pairing(Pairing, Channel),
    Running(Running, Channel),
}

struct Channel {
    opener: Opener,
    sealer: Sealer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The person types the code at the PC.
    Typing,
    /// The code was right. The person compares it on the Ctrl+Alt+Del screen.
    Comparing,
    /// The service saves the viewer.
    Saving,
}

struct Pairing {
    step: Step,
    viewer: Key,
    name: String,
    code: u32,
}

struct Running {
    viewer: Key,
    may: Permissions,
    /// The latest `Screen` that was sent.
    screen: Option<Screen>,
    challenges: VecDeque<(Challenge, Instant)>,
    /// The one right behind the latest picture, until the viewer answers it or a later one: so long the picture is on
    /// its way.
    behind_picture: Option<Challenge>,
    alive: Instant,
    /// Frames sent with the current prompt number: first and last id.
    frames: Option<(u32, u32)>,
    next_frame: u32,
    size: Option<(u16, u16)>,
    shown: Option<Instant>,
    /// Input was dropped, and the viewer hasn't said yet that it knows.
    dropping: Option<u32>,
    drops: u32,
    /// The latest `ShowSignIn` that counted.
    sign_in: Option<Instant>,
}

struct Link {
    session: Session,
    account: String,
    /// When the current phase or pairing step ends.
    until: Instant,
    input: Vec<u8>,
    phase: Phase,
}

/// The open set-up window.
struct Window {
    session: Session,
    failed: u32,
}

pub struct Broker<A> {
    identity: StaticSecret,
    allowed: A,
    links: HashMap<Conn, Link>,
    window: Option<Window>,
    /// The latest screen of each session, as the service reported it, and when it looked.
    screens: HashMap<Session, (Screen, Instant)>,
    handshakes: VecDeque<(Instant, Session)>,
    out: Vec<Out>,
}

impl<A: Allowed> Broker<A> {
    pub fn new(identity: StaticSecret, allowed: A) -> Self {
        Broker { identity, allowed, links: HashMap::new(), window: None, screens: HashMap::new(), handshakes: VecDeque::new(), out: Vec::new() }
    }

    /// What has to be done since the last call.
    pub fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    pub fn allowed_mut(&mut self) -> &mut A {
        &mut self.allowed
    }

    // ---- from the agent ----

    /// `SecureOpen`. Session and account come from the token of the program at the pipe.
    pub fn open(&mut self, conn: Conn, session: Session, account: &str, now: Instant) {
        while self.handshakes.front().is_some_and(|(t, _)| now.duration_since(*t) >= MINUTE) {
            self.handshakes.pop_front();
        }
        let mine = self.handshakes.iter().filter(|(_, s)| *s == session).count();
        if self.links.contains_key(&conn) || mine >= HANDSHAKES_PER_SESSION || self.handshakes.len() >= HANDSHAKES_IN_ALL {
            self.out.push(Out::Close(conn, End::Busy));
            return;
        }
        self.handshakes.push_back((now, session));
        for c in self.find(|l| l.session == session && matches!(l.phase, Phase::First | Phase::Third(_))) {
            self.end(c, End::Busy);
        }
        let link = Link { session, account: account.to_string(), until: now + HANDSHAKE_TIME, input: Vec::new(), phase: Phase::First };
        self.links.insert(conn, link);
    }

    /// `SecureData`.
    pub fn data(&mut self, conn: Conn, bytes: &[u8], now: Instant) {
        let Some(l) = self.links.get_mut(&conn) else { return };
        // A viewer that was gone for too long doesn't come back, also if the timer was late.
        if matches!(&l.phase, Phase::Running(r, _) if now.duration_since(r.alive) > GONE) {
            return self.end(conn, End::Done);
        }
        l.input.extend_from_slice(bytes);
        while self.step(conn, now) {}
    }

    /// `SecureClose`, or the agent is gone.
    pub fn closed(&mut self, conn: Conn) {
        self.end(conn, End::Done);
    }

    // ---- from the service ----

    /// The set-up window opened in this session, or closed.
    pub fn window(&mut self, session: Option<Session>) {
        self.stop_pairings(2);
        self.window = session.map(|session| Window { session, failed: 0 });
    }

    /// The service compared the typed code with the one in `Out::Pairing`.
    pub fn typed(&mut self, conn: Conn, right: bool, now: Instant) {
        let Some(Link { phase: Phase::Pairing(p, _), until, .. }) = self.links.get_mut(&conn) else { return };
        if p.step != Step::Typing {
            return;
        }
        if !right {
            self.refuse(conn, 3);
            return;
        }
        p.step = Step::Comparing;
        *until = now + COMPARING_TIME;
        let show = Out::ShowCode { conn, name: p.name.clone(), code: p.code };
        self.send(conn, &ToViewer::AuthResult(0));
        self.out.push(show);
    }

    /// The service saved the viewer of `Out::Allow`, or couldn't.
    pub fn saved(&mut self, conn: Conn, ok: bool, now: Instant) {
        let Some(Link { phase: Phase::Pairing(p, _), account, .. }) = self.links.get(&conn) else { return };
        if p.step != Step::Saving {
            return;
        }
        let viewer = p.viewer;
        match self.allowed.find(&viewer, account) {
            Some(may) if ok => {
                self.window = None;
                self.out.push(Out::CloseWindow);
                self.run(conn, viewer, may, now);
            }
            _ => self.end(conn, End::Unavailable),
        }
    }

    /// The list of allowed viewers changed: whoever isn't on it any more is disconnected.
    pub fn recheck(&mut self, now: Instant) {
        for conn in self.find(|l| matches!(l.phase, Phase::Running(..))) {
            let Some(Link { phase: Phase::Running(r, _), account, session, .. }) = self.links.get_mut(&conn) else { continue };
            match self.allowed.find(&r.viewer, account) {
                Some(may) => {
                    r.may = may;
                    let session = *session;
                    self.show_screen(session, now);
                }
                None => self.end(conn, End::Done),
            }
        }
    }

    /// What the service and the helper see in this session. Never what the agent says.
    /// `at`: when they began to look.
    pub fn screen(&mut self, session: Session, screen: Screen, at: Instant, now: Instant) {
        // A bug on our side must not open anything.
        let screen = if screen.is_valid() { screen } else { Screen::closed(Kind::Other, Why::None) };
        self.screens.insert(session, (screen, at));
        self.show_screen(session, now);
    }

    /// The service is gone: what it said about the screens doesn't count any more.
    pub fn forget_screens(&mut self) {
        self.screens.clear();
    }

    /// The viewer doesn't have the latest picture yet. Another one would only keep it from hearing the rest: with the
    /// challenges behind a row of pictures, what someone types there gets too old.
    pub fn picture_on_its_way(&self, session: Session) -> bool {
        self.links.values().any(|l| l.session == session && matches!(&l.phase, Phase::Running(r, _) if r.behind_picture.is_some()))
    }

    /// An encoded picture. One that doesn't fit is left out, and a keyframe is asked for if needed.
    pub fn frame(&mut self, session: Session, prompt: u64, size: (u16, u16), keyframe: bool, data: Vec<u8>, now: Instant) {
        let Some(conn) = self.running(session) else { return };
        let Some(r) = self.run_mut(conn) else { return };
        if prompt == 0 || r.screen.is_none_or(|s| s.prompt != prompt) {
            return;
        }
        // The first picture of a number, and the first after a new size, must be whole.
        let new_size = r.size != Some(size);
        if (r.frames.is_none() || new_size) && !keyframe {
            self.out.push(Out::Keyframe { session, prompt });
            return;
        }
        let frame_id = r.next_frame;
        r.next_frame = r.next_frame.wrapping_add(1);
        r.frames = Some((r.frames.map_or(frame_id, |(first, _)| first), frame_id));
        r.size = Some(size);
        if new_size {
            self.send(conn, &ToViewer::ScreenVideo { width: size.0, height: size.1 });
        }
        // One in front, so that input has a fresh one while the picture arrives, and one behind it.
        self.challenge(conn, now);
        self.send(conn, &ToViewer::Frame { prompt, frame_id, keyframe, data });
        self.challenge(conn, now);
        if let Some(r) = self.run_mut(conn) {
            r.behind_picture = r.challenges.back().map(|(c, _)| *c);
        }
    }

    /// The helper dropped input because another window would have got it. It drops everything
    /// until `Out::DropSeen`.
    pub fn helper_dropped(&mut self, session: Session, wait: u16) {
        if let Some(conn) = self.running(session) {
            self.drop_input(conn, if wait == 0 { Dropped::OtherPrompt } else { Dropped::Wait(wait) });
        }
    }

    /// A key that was still down when the secure screen closed.
    pub fn key_held(&mut self, session: Session, usage: u16) {
        if let Some(conn) = self.running(session) {
            self.send(conn, &ToViewer::KeyHeld(usage));
        }
    }

    pub fn lock_result(&mut self, session: Session, locked: bool) {
        if let Some(conn) = self.running(session) {
            self.send(conn, &ToViewer::LockResult { locked });
        }
    }

    // ---- time ----

    /// Call it at least four times a second.
    pub fn tick(&mut self, now: Instant) {
        for conn in self.find(|_| true) {
            let Some(l) = self.links.get_mut(&conn) else { continue };
            let session = l.session;
            match &mut l.phase {
                Phase::Running(r, _) => {
                    if now.duration_since(r.alive) > GONE {
                        self.end(conn, End::Done);
                        continue;
                    }
                    let every = if r.screen.is_some_and(|s| s.kind != Kind::Desktop) { CHALLENGE_BUSY } else { CHALLENGE_IDLE };
                    if r.challenges.back().is_none_or(|(_, t)| now.duration_since(*t) >= every) {
                        self.challenge(conn, now);
                    }
                    self.show_screen(session, now);
                }
                Phase::Pairing(p, _) if now >= l.until => match p.step {
                    Step::Typing => self.refuse(conn, 4),
                    Step::Comparing | Step::Saving => self.end(conn, End::Done),
                },
                _ if now >= l.until => self.end(conn, End::Done),
                _ => {}
            }
        }
    }

    // ---- inside ----

    fn find(&self, f: impl Fn(&Link) -> bool) -> Vec<Conn> {
        let mut v: Vec<Conn> = self.links.iter().filter(|(_, l)| f(l)).map(|(c, _)| *c).collect();
        v.sort();
        v
    }

    fn running(&self, session: Session) -> Option<Conn> {
        self.find(|l| l.session == session && matches!(l.phase, Phase::Running(..))).pop()
    }

    fn run_mut(&mut self, conn: Conn) -> Option<&mut Running> {
        match self.links.get_mut(&conn) {
            Some(Link { phase: Phase::Running(r, _), .. }) => Some(r),
            _ => None,
        }
    }

    fn send(&mut self, conn: Conn, m: &ToViewer) {
        if let Some(Link { phase: Phase::Pairing(_, c) | Phase::Running(_, c), .. }) = self.links.get_mut(&conn) {
            let mut record = Vec::new();
            if c.sealer.seal_into(&m.encode(), &mut record).is_err() {
                self.end(conn, End::Protocol);
                return;
            }
            self.out.push(Out::Send(conn, record));
        }
    }

    /// Ends a connection, whatever it is doing. A pairing that ends here has failed.
    fn end(&mut self, conn: Conn, why: End) {
        let Some(l) = self.links.remove(&conn) else { return };
        self.out.push(Out::Close(conn, why));
        match l.phase {
            Phase::Running(..) => {
                if self.running(l.session).is_none() {
                    self.screens.remove(&l.session);
                    self.out.push(Out::Viewer(l.session, None));
                }
            }
            Phase::Pairing(..) => {
                self.out.push(Out::PairingFailed(conn));
                self.count_failure();
            }
            Phase::First | Phase::Third(_) => {}
        }
    }

    /// AuthResult `code` and the end.
    fn refuse(&mut self, conn: Conn, code: u8) {
        self.send(conn, &ToViewer::AuthResult(code));
        self.end(conn, End::Done);
    }

    fn count_failure(&mut self) {
        let Some(w) = &mut self.window else { return };
        w.failed += 1;
        if w.failed >= FAILED_PAIRINGS {
            self.close_window();
        }
    }

    fn close_window(&mut self) {
        if self.window.take().is_some() {
            self.out.push(Out::CloseWindow);
        }
        self.stop_pairings(2);
    }

    fn stop_pairings(&mut self, code: u8) {
        for c in self.find(|l| matches!(l.phase, Phase::Pairing(..))) {
            // After AuthResult 0 the viewer accepts no other one.
            match self.links.get(&c) {
                Some(Link { phase: Phase::Pairing(p, _), .. }) if p.step == Step::Typing => self.refuse(c, code),
                _ => self.end(c, End::Done),
            }
        }
    }

    /// Handles one message from the input, if a whole one is there.
    fn step(&mut self, conn: Conn, now: Instant) -> bool {
        let Some(l) = self.links.get_mut(&conn) else { return false };
        let limit = match l.phase {
            Phase::First => CLIENT_PREAMBLE_LEN,
            _ => 0,
        };
        if l.input.len() < limit {
            return false;
        }
        let framed = &l.input[limit..];
        let (head, len) = match l.phase {
            Phase::First | Phase::Third(_) => match framed.first_chunk::<2>() {
                Some(n) => (2, u16::from_le_bytes(*n) as usize),
                None => return false,
            },
            _ => match framed.first_chunk::<4>() {
                Some(n) => (4, u32::from_le_bytes(*n) as usize),
                None => return false,
            },
        };
        let max = if head == 2 { MAX_HANDSHAKE_MSG } else { MAX_FROM_VIEWER };
        if len > max {
            self.end(conn, End::Protocol);
            return false;
        }
        let whole = limit + head + len;
        if l.input.len() < whole {
            return false;
        }
        let rest = l.input.split_off(whole);
        let mut msg = std::mem::replace(&mut l.input, rest);
        let result = match l.phase {
            Phase::First => self.first(conn, &msg[..CLIENT_PREAMBLE_LEN], &msg[limit + head..]),
            Phase::Third(_) => self.third(conn, &msg[head..], now),
            Phase::Pairing(..) | Phase::Running(..) => {
                msg.drain(..head);
                self.record(conn, msg, now)
            }
        };
        if let Err(why) = result {
            self.end(conn, why);
        }
        true
    }

    fn first(&mut self, conn: Conn, preamble: &[u8], msg1: &[u8]) -> Result<(), End> {
        let l = self.links.get_mut(&conn).ok_or(End::Protocol)?;
        let mut hs = match HostHandshake::read_first_with(&SECURE, self.identity.clone(), preamble, msg1, None, None) {
            Ok(hs) => hs,
            Err(HsError::Status { version, status }) => {
                self.out.push(Out::Send(conn, SECURE.host_preamble(version, status).to_vec()));
                return Err(End::Versions);
            }
            Err(_) => return Err(End::Protocol),
        };
        let open = self.window.as_ref().is_some_and(|w| w.session == l.session);
        let m2 = hs.write_msg2(if open { HOST_FLAG_PAIRING_OPEN } else { 0 }).map_err(|_| End::Protocol)?;
        l.phase = Phase::Third(Box::new(hs));
        self.out.push(Out::Send(conn, m2));
        Ok(())
    }

    fn third(&mut self, conn: Conn, msg3: &[u8], now: Instant) -> Result<(), End> {
        let l = self.links.get_mut(&conn).ok_or(End::Protocol)?;
        let Phase::Third(mut hs) = std::mem::replace(&mut l.phase, Phase::First) else { return Err(End::Protocol) };
        let (viewer, info) = hs.read_msg3(msg3).map_err(|_| End::Protocol)?;
        let n_h = hs.nonce;
        let est = hs.finish();
        let mut channel = Channel { opener: Opener::new(est.recv_key()), sealer: Sealer::new(est.send_key()) };
        if !info.pair_request() {
            let Some(may) = self.allowed.find(&viewer, &l.account) else {
                self.out.push(Out::Send(conn, channel.sealer.seal(&ToViewer::AuthResult(1).encode())));
                return Err(End::Done);
            };
            l.phase = Phase::Running(Running::new(viewer, may, now), channel);
            self.run(conn, viewer, may, now);
            return Ok(());
        }
        let session = l.session;
        if self.window.as_ref().is_none_or(|w| w.session != session) {
            self.out.push(Out::Send(conn, channel.sealer.seal(&ToViewer::AuthResult(2).encode())));
            return Err(End::Done);
        }
        let code = SECURE.sas_code(&est.handshake_hash, &info.nonce, &n_h);
        let name = display_name(&info.name);
        l.phase = Phase::Pairing(Pairing { step: Step::Typing, viewer, name: name.clone(), code }, channel);
        l.until = now + TYPING_TIME;
        // Two at once: one of them may be an impostor, so both end. The same viewer asking again
        // replaces its own older attempt, which has failed.
        let older = self.find(|l| matches!(&l.phase, Phase::Pairing(..)));
        let mut contested = false;
        for c in older.into_iter().filter(|c| *c != conn) {
            contested |= !matches!(self.links.get(&c), Some(Link { phase: Phase::Pairing(p, _), .. }) if p.viewer == viewer);
            match self.links.get(&c) {
                Some(Link { phase: Phase::Pairing(p, _), .. }) if p.step == Step::Typing => self.refuse(c, 2),
                _ => self.end(c, End::Done),
            }
        }
        if contested {
            self.refuse(conn, 5);
            self.close_window();
            return Ok(());
        }
        // The older attempt may have been the third failure, which ends this one too.
        if self.links.contains_key(&conn) {
            self.send(conn, &ToViewer::PairReveal(n_h));
            self.out.push(Out::Pairing { conn, session, viewer, name, code });
        }
        Ok(())
    }

    /// An allowed viewer has completed a connection: it replaces the one before.
    fn run(&mut self, conn: Conn, viewer: Key, may: Permissions, now: Instant) {
        let Some(l) = self.links.remove(&conn) else { return };
        let session = l.session;
        let channel = match l.phase {
            Phase::Pairing(_, c) | Phase::Running(_, c) => c,
            _ => return,
        };
        for c in self.find(|l| l.session == session && matches!(l.phase, Phase::Running(..))) {
            self.links.remove(&c);
            self.out.push(Out::Close(c, End::Done));
        }
        self.links.insert(conn, Link { phase: Phase::Running(Running::new(viewer, may, now), channel), ..l });
        // What was reported for an earlier viewer doesn't count: unknown until the service has looked.
        self.screens.remove(&session);
        self.out.push(Out::Viewer(session, Some(viewer)));
        self.show_screen(session, now);
        self.challenge(conn, now);
    }

    /// Tells the viewer which screen it is, if that changed or is too old.
    fn show_screen(&mut self, session: Session, now: Instant) {
        // Nothing reported yet, or not lately, means unknown, never the desktop.
        let real = self.screens.get(&session).filter(|(_, at)| now.duration_since(*at) <= SCREEN_AGE);
        let real = real.map_or(Screen::closed(Kind::Other, Why::None), |(s, _)| *s);
        let Some(conn) = self.running(session) else { return };
        let Some(r) = self.run_mut(conn) else { return };
        let permitted = match real.kind {
            Kind::Prompt => r.may.prompts,
            Kind::Lock => r.may.lock,
            Kind::Desktop => true,
            Kind::Other | Kind::OtherSession => false,
        };
        let screen = match real.access {
            Access::None if real.why.is_clock() && !permitted => Screen::closed(real.kind, Why::NotAllowed),
            Access::None => real,
            _ if permitted => real,
            _ => Screen::closed(real.kind, Why::NotAllowed),
        };
        if r.screen == Some(screen) {
            return;
        }
        if r.screen.is_none_or(|s| s.prompt != screen.prompt) {
            r.frames = None;
            r.shown = None;
        }
        // Challenges come faster now, and the viewer needs a fresh one for its input.
        let faster = r.screen.is_some_and(|s| s.kind == Kind::Desktop) && screen.kind != Kind::Desktop;
        r.screen = Some(screen);
        self.send(conn, &ToViewer::Screen(screen));
        if screen.prompt != 0 {
            self.out.push(Out::Keyframe { session, prompt: screen.prompt });
        }
        if faster {
            self.challenge(conn, now);
        }
    }

    fn challenge(&mut self, conn: Conn, now: Instant) {
        let Some(r) = self.run_mut(conn) else { return };
        while r.challenges.front().is_some_and(|(_, t)| now.duration_since(*t) > ALIVE_AGE) {
            r.challenges.pop_front();
        }
        let mut c = [0u8; 16];
        c.copy_from_slice(&handshake::random32()[..16]);
        r.challenges.push_back((c, now));
        self.send(conn, &ToViewer::Challenge(c));
    }

    fn drop_input(&mut self, conn: Conn, why: Dropped) {
        let Some(r) = self.run_mut(conn) else { return };
        if r.dropping.is_none() {
            r.drops = r.drops.wrapping_add(1);
            r.dropping = Some(r.drops);
            let drop = r.drops;
            self.send(conn, &ToViewer::InputDropped { drop, why });
        }
    }

    fn record(&mut self, conn: Conn, mut body: Vec<u8>, now: Instant) -> Result<(), End> {
        let l = self.links.get_mut(&conn).ok_or(End::Protocol)?;
        let session = l.session;
        let (Phase::Pairing(_, channel) | Phase::Running(_, channel)) = &mut l.phase else { return Err(End::Protocol) };
        channel.opener.open_in_place(&mut body).map_err(|_| End::Protocol)?;
        let msg = ToBroker::decode(&body).map_err(|_| End::Protocol)?;
        match (&mut l.phase, msg) {
            (Phase::Pairing(p, _), ToBroker::PairConfirm(yes)) if p.step == Step::Comparing => {
                if !yes {
                    return Err(End::Done);
                }
                p.step = Step::Saving;
                l.until = now + SAVING_TIME;
                self.out.push(Out::Allow { conn, viewer: p.viewer, name: p.name.clone() });
            }
            (Phase::Running(r, _), ToBroker::Alive(c)) => {
                if r.age(&c, now).is_some_and(|a| a <= ALIVE_AGE) {
                    r.alive = now;
                    // Whatever was sent before this one has arrived too. One that isn't there any more was long before it.
                    let place = |c: &Challenge| r.challenges.iter().position(|(x, _)| x == c);
                    if r.behind_picture.is_some_and(|p| place(&p) <= place(&c)) {
                        r.behind_picture = None;
                    }
                    self.out.push(Out::Alive(session));
                }
            }
            (Phase::Running(r, _), ToBroker::Shown { prompt, frame_id }) => {
                let sent = r.frames.is_some_and(|(first, last)| frame_id.wrapping_sub(first) <= last.wrapping_sub(first));
                if sent && r.shown.is_none() && r.screen.is_some_and(|s| s.prompt == prompt) {
                    r.shown = Some(now);
                }
            }
            (Phase::Running(r, _), ToBroker::Input { challenge, prompt, input }) => {
                if r.dropping.is_some() {
                    return Ok(());
                }
                let screen = r.screen.filter(|s| s.prompt != 0 && s.prompt == prompt && s.access == Access::Control);
                let dropped = match screen {
                    None => Some(Dropped::OtherPrompt),
                    _ if r.shown.is_none_or(|t| now.duration_since(t) < AFTER_SHOWN) => Some(Dropped::TooEarly),
                    _ if r.age(&challenge, now).is_none_or(|a| a > INPUT_AGE) => Some(Dropped::TooOld),
                    _ => None,
                };
                match (dropped, screen) {
                    (Some(why), _) => self.drop_input(conn, why),
                    (None, Some(s)) if input == Input::SecureAttention && s.kind != Kind::Lock => return Err(End::Protocol),
                    (None, _) => self.out.push(Out::Input { session, prompt, input }),
                }
            }
            (Phase::Running(r, _), ToBroker::DropSeen(n)) => {
                if r.dropping == Some(n) {
                    r.dropping = None;
                    self.out.push(Out::DropSeen(session));
                }
            }
            (Phase::Running(r, _), ToBroker::NeedKeyframe(prompt)) => {
                if r.screen.is_some_and(|s| s.prompt != 0 && s.prompt == prompt) {
                    self.out.push(Out::Keyframe { session, prompt });
                }
            }
            // Not an error at any other screen: it may have changed on the way.
            (Phase::Running(r, _), ToBroker::ShowSignIn) => {
                if r.screen.is_some_and(|s| s.why == Why::Clock) && r.sign_in.is_none_or(|t| now.duration_since(t) >= SIGN_IN_AGAIN) {
                    r.sign_in = Some(now);
                    self.out.push(Out::ShowSignIn(session));
                }
            }
            _ => return Err(End::Protocol),
        }
        Ok(())
    }
}

impl Running {
    fn new(viewer: Key, may: Permissions, now: Instant) -> Self {
        Running {
            viewer,
            may,
            screen: None,
            challenges: VecDeque::new(),
            behind_picture: None,
            alive: now,
            frames: None,
            next_frame: 1,
            size: None,
            shown: None,
            dropping: None,
            drops: 0,
            sign_in: None,
        }
    }

    /// How long ago this challenge was sent, by our clock. None: we didn't send it, or long ago.
    fn age(&self, c: &Challenge, now: Instant) -> Option<Duration> {
        self.challenges.iter().find(|(x, _)| x == c).map(|(_, t)| now.duration_since(*t))
    }
}

/// The viewer's name for the set-up window and the Ctrl+Alt+Del screen: whoever asks chooses it.
/// At most 32 characters, without control, format and line-separator characters (§10.3 rule 9).
pub fn display_name(raw: &str) -> String {
    let clean: String = raw.chars().filter(|c| !c.is_control() && !is_format(*c)).take(32).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "unnamed computer".into()
    } else {
        clean.into()
    }
}

/// Unicode categories Cf, Zl and Zp (Unicode 17).
fn is_format(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E | 0x200B..=0x200F
        | 0x2028..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F
        | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF)
}

#[cfg(test)]
#[path = "broker_tests.rs"]
pub(crate) mod tests;

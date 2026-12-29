//! The broker's process: the programs at pipe A, the service at pipe B and the rules in `broker`
//! between them. Without I/O: `win::broker` moves the bytes.
//!
//! Who a program is comes from its token, never from what it says.
//!
//! Every session has a pipe of its own that only the account signed in to it can open. So nobody can keep
//! another person's programs out by connecting without a pause. The names of these pipes are numbered
//! places, which the broker takes when it starts and never gives back: a name with the session in it could
//! be taken by somebody else before that session is there. A program tries them all, and only its own
//! lets it in.

use super::broker::{Broker, Conn, End, Out, Session};
use super::outer::MAX_DATA;
use super::pipe_a::{Answer, Ask, Budget, Reader, FIRST_MESSAGE, OTHER_VERSION, PER_SESSION, VERSION};
use super::pipe_b::{FromService, Tick, ToService, Was};
use super::store::List;
use super::wire::{Kind, Screen, Why};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};
use x25519_dalek::StaticSecret;

/// A connection to pipe A. Never used again.
pub type Pipe = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Write(Pipe, Vec<u8>),
    /// After what was written before.
    Close(Pipe),
    Service(ToService),
    /// Read key and list again, then call `list`.
    ReadList,
    /// This place is for this account now.
    Open { place: usize, account: String },
    /// Nobody can use it any more. `shut` when the last connection is gone.
    Shut(usize),
    /// Pictures of this session come through this memory from now on. The handle is ours.
    Memory { session: Session, handle: u64 },
    /// Copy this picture out of it, call `copied`, encode it (true: as a whole one) and call `encoded`, or `not_encoded`.
    Encode(Picture, bool),
    /// Encode the latest picture of this window again, as a whole one, and call one of the two as well.
    Keyframe { session: Session, watch: u32, prompt: u64 },
}

/// A picture in the shared memory, and the connection that it is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    pub session: Session,
    pub watch: u32,
    pub prompt: u64,
    pub size: (u16, u16),
}

enum Place {
    Free,
    For(Session, String),
    /// Somebody can still be connected. Nobody else gets it before `shut`.
    Closing,
}

enum Use {
    /// It hasn't said yet what it wants.
    New,
    Carry,
    /// Waits for `FromService::Removed` with this ticket.
    Remove(u32),
}

struct Program {
    session: Session,
    account: String,
    since: Instant,
    reader: Reader,
    budget: Budget,
    used_for: Use,
}

pub struct Front {
    broker: Broker<List>,
    /// None: it can't be read. Then nobody is allowed, and nobody may take that for an empty list.
    list: Option<List>,
    programs: BTreeMap<Pipe, Program>,
    /// The number of the latest `Viewer` message for each session. The service's answers carry it.
    watches: BTreeMap<Session, u32>,
    /// Who is signed in, from the service. Without the service nobody is, so nothing runs.
    signed_in: BTreeMap<Session, String>,
    /// The session at the PC's screen, from the service too.
    at_the_screen: Option<Session>,
    places: Vec<Place>,
    numbers: u32,
    /// The next picture of a session, still in the shared memory, and the window that a whole one is wanted of. Both
    /// wait while the one before is being encoded, or the viewer doesn't have it yet.
    next_picture: BTreeMap<Session, Picture>,
    whole: BTreeMap<Session, u64>,
    encoding: BTreeSet<Session>,
    /// The session with the open set-up window.
    window: Option<Session>,
}

impl Front {
    pub fn new(identity: StaticSecret, list: impl Into<Option<List>>, places: usize) -> Front {
        let (list, places) = (list.into(), (0..places).map(|_| Place::Free).collect());
        Front { broker: Broker::new(identity, list.clone().unwrap_or_default()), list, programs: BTreeMap::new(), watches: BTreeMap::new(), signed_in: BTreeMap::new(), at_the_screen: None, places, numbers: 0, next_picture: BTreeMap::new(), whole: BTreeMap::new(), encoding: BTreeSet::new(), window: None }
    }

    /// A program connected at this place. Session and account come from its token. False: it doesn't belong
    /// there, or there are too many already.
    pub fn connected(&mut self, pipe: Pipe, place: usize, session: Session, account: &str, now: Instant) -> bool {
        let right = matches!(self.places.get(place), Some(Place::For(s, a)) if *s == session && a == account);
        let mine = self.programs.values().filter(|p| p.session == session).count();
        if !right || mine >= PER_SESSION || self.programs.contains_key(&pipe) {
            return false;
        }
        let p = Program { session, account: account.into(), since: now, reader: Reader::default(), budget: Budget::new(now), used_for: Use::New };
        self.programs.insert(pipe, p);
        true
    }

    pub fn bytes(&mut self, pipe: Pipe, bytes: &[u8], now: Instant) -> Vec<Act> {
        let mut acts = vec![];
        let Some(p) = self.programs.get_mut(&pipe) else { return acts };
        if !p.budget.spend(bytes.len(), now) {
            self.end(pipe, Answer::Closed(End::Protocol), &mut acts);
            self.pass_on(&mut acts);
            return acts;
        }
        p.reader.push(bytes);
        while let Some(p) = self.programs.get_mut(&pipe) {
            match p.reader.ask() {
                Ok(None) => break,
                Ok(Some(ask)) => self.ask(pipe, ask, now, &mut acts),
                Err(e) if e == OTHER_VERSION => self.end(pipe, Answer::OtherVersion(VERSION), &mut acts),
                Err(_) => self.end(pipe, Answer::Closed(End::Protocol), &mut acts),
            }
        }
        self.pass_on(&mut acts);
        acts
    }

    fn ask(&mut self, pipe: Pipe, ask: Ask, now: Instant, acts: &mut Vec<Act>) {
        let Some(p) = self.programs.get_mut(&pipe) else { return };
        match (&p.used_for, ask) {
            (Use::Carry, Ask::Data(d)) => self.broker.data(Conn(pipe), &d, now),
            (Use::New, Ask::Carry) => {
                p.used_for = Use::Carry;
                acts.push(Act::Write(pipe, Answer::Carrying.encode()));
                self.broker.open(Conn(pipe), p.session, &p.account, now);
            }
            (Use::New, Ask::Status) => {
                let window = self.window == Some(p.session);
                let answer = self.list.as_ref().map_or(Answer::Refused, |l| Answer::List { window, viewers: l.of(&p.account).cloned().collect() });
                self.end(pipe, answer, acts);
            }
            (Use::New, ask @ (Ask::Remove(_) | Ask::RemoveAll)) => {
                // An all-zero key means "all" on pipe B; nobody has it.
                if ask == Ask::Remove([0; 32]) {
                    return self.end(pipe, Answer::Removed(false), acts);
                }
                let viewer = if let Ask::Remove(k) = ask { Some(k) } else { None };
                self.numbers = self.numbers.wrapping_add(1);
                p.used_for = Use::Remove(self.numbers);
                acts.push(Act::Service(ToService::Remove { ticket: self.numbers, account: p.account.clone(), viewer }));
            }
            _ => self.end(pipe, Answer::Closed(End::Protocol), acts),
        }
        self.pass_on(acts);
    }

    /// The program is gone.
    pub fn gone(&mut self, pipe: Pipe) -> Vec<Act> {
        let mut acts = vec![];
        if self.programs.remove(&pipe).is_some() {
            self.broker.closed(Conn(pipe));
        }
        self.pass_on(&mut acts);
        acts
    }

    /// The service is gone. The next one says again who is signed in.
    pub fn service_gone(&mut self) -> Vec<Act> {
        let mut acts = vec![];
        for (session, _) in std::mem::take(&mut self.signed_in) {
            self.leave(session, &mut acts);
        }
        self.at_the_screen = None;
        // What the old service said about the screens doesn't count any more.
        self.broker.forget_screens();
        self.window = None;
        self.broker.window(None);
        self.next_picture.clear();
        self.pass_on(&mut acts);
        acts.retain(|a| !matches!(a, Act::Service(_)));
        acts
    }

    /// Everyone at this place is gone.
    pub fn shut(&mut self, place: usize) -> Vec<Act> {
        let mut acts = vec![];
        if let Some(p @ Place::Closing) = self.places.get_mut(place) {
            *p = Place::Free;
        }
        self.settle(&mut acts);
        acts
    }

    /// Nobody is signed in to this session any more, or somebody else is.
    fn leave(&mut self, session: Session, acts: &mut Vec<Act>) {
        for pipe in self.programs.iter().filter(|(_, p)| p.session == session).map(|(p, _)| *p).collect::<Vec<_>>() {
            let answer = if matches!(self.programs[&pipe].used_for, Use::Carry) { Answer::Closed(End::Unavailable) } else { Answer::Refused };
            self.end(pipe, answer, acts);
        }
        for (i, p) in self.places.iter_mut().enumerate().filter(|(_, p)| matches!(p, Place::For(s, _) if *s == session)) {
            *p = Place::Closing;
            acts.push(Act::Shut(i));
        }
    }

    /// Gives everyone who is signed in a place, if there is one. The session at the screen comes first, also
    /// when that costs another its place: nothing can be shown there anyway.
    fn settle(&mut self, acts: &mut Vec<Act>) {
        let here = self.at_the_screen;
        let mut waiting: Vec<Session> = self.signed_in.keys().copied().filter(|s| self.place(*s).is_none()).collect();
        waiting.sort_by_key(|s| (Some(*s) != here, *s));
        for session in waiting {
            let account = self.signed_in[&session].clone();
            if let Some(i) = self.places.iter().position(|p| matches!(p, Place::Free)) {
                self.places[i] = Place::For(session, account.clone());
                acts.push(Act::Open { place: i, account });
                continue;
            }
            // One that is about to be free is enough.
            if Some(session) == here && !self.places.iter().any(|p| matches!(p, Place::Closing)) {
                if let Some(other) = self.places.iter().filter_map(|p| if let Place::For(s, _) = p { Some(*s) } else { None }).max() {
                    self.leave(other, acts);
                }
            }
            return;
        }
    }

    fn place(&self, session: Session) -> Option<usize> {
        self.places.iter().position(|p| matches!(p, Place::For(s, _) if *s == session))
    }

    /// `tick` is the same moment as `now`, on the clock that the service uses.
    pub fn from_service(&mut self, m: FromService, now: Instant, tick: Tick) -> Vec<Act> {
        let mut acts = vec![];
        match m {
            FromService::Hello { .. } => {}
            FromService::SignedIn { session, account } => {
                if self.signed_in.get(&session) != account.as_ref() {
                    self.signed_in.remove(&session);
                    self.leave(session, &mut acts);
                    self.signed_in.extend(account.map(|a| (session, a)));
                    self.settle(&mut acts);
                }
            }
            FromService::AtTheScreen { session } => {
                self.at_the_screen = Some(session);
                self.settle(&mut acts);
            }
            FromService::Screen { session, watch, at, screen } if self.watches.get(&session) == Some(&watch) => {
                // From before this PC's clock began, as a program sees it: older than anything that counts.
                match now.checked_sub(Duration::from_millis(tick.saturating_sub(at))) {
                    Some(at) => self.broker.screen(session, screen, at, now),
                    None => self.broker.screen(session, Screen::closed(Kind::Other, Why::None), now, now),
                }
            }
            // Meant for the viewer before.
            FromService::Screen { .. } => {}
            FromService::ListChanged => acts.push(Act::ReadList),
            FromService::Memory { session, handle } => {
                // A picture of the helper before isn't in the new one's memory.
                self.next_picture.remove(&session);
                acts.push(Act::Memory { session, handle });
            }
            FromService::Picture { session, watch, prompt, width, height } => {
                self.next_picture.insert(session, Picture { session, watch, prompt, size: (width, height) });
            }
            FromService::Dropped { session, watch, wait } if self.watches.get(&session) == Some(&watch) => self.broker.helper_dropped(session, wait),
            FromService::KeyHeld { session, watch, usage } if self.watches.get(&session) == Some(&watch) => self.broker.key_held(session, usage),
            FromService::LockResult { session, watch, locked } if self.watches.get(&session) == Some(&watch) => self.broker.lock_result(session, locked),
            FromService::Dropped { .. } | FromService::KeyHeld { .. } | FromService::LockResult { .. } => {}
            FromService::Window { session } => {
                self.window = session;
                self.broker.window(session);
            }
            FromService::Typed { conn, right } => self.broker.typed(Conn(conn), right, now),
            FromService::Saved { conn, ok } => self.broker.saved(Conn(conn), ok, now),
            FromService::Removed { ticket, was } => {
                let asked = self.programs.iter().find(|(_, p)| matches!(p.used_for, Use::Remove(t) if t == ticket)).map(|(p, _)| *p);
                if let Some(pipe) = asked {
                    let answer = match was {
                        Was::NotThere => Answer::Removed(false),
                        Was::Removed => Answer::Removed(true),
                        Was::NotSaved => Answer::Refused,
                    };
                    self.end(pipe, answer, &mut acts);
                }
            }
        }
        self.pass_on(&mut acts);
        acts
    }

    /// Nobody reads the shared memory any more.
    pub fn copied(&mut self, p: Picture) -> Vec<Act> {
        vec![Act::Service(ToService::Taken { session: p.session, prompt: p.prompt })]
    }

    /// A picture was encoded. Meanwhile the connection it was for can have ended: then nobody gets it.
    pub fn encoded(&mut self, p: Picture, keyframe: bool, data: Vec<u8>, now: Instant) -> Vec<Act> {
        let mut acts = vec![];
        self.encoding.remove(&p.session);
        if self.watches.get(&p.session) == Some(&p.watch) {
            self.broker.frame(p.session, p.prompt, p.size, keyframe, data, now);
        }
        self.pass_on(&mut acts);
        acts
    }

    /// Nothing comes of the last `Encode` or `Keyframe` of this session.
    pub fn not_encoded(&mut self, session: Session) -> Vec<Act> {
        let mut acts = vec![];
        self.encoding.remove(&session);
        self.pass_on(&mut acts);
        acts
    }

    /// The list was read again. One that can't be read is an empty one.
    pub fn list(&mut self, list: impl Into<Option<List>>, now: Instant) -> Vec<Act> {
        let mut acts = vec![];
        self.list = list.into();
        *self.broker.allowed_mut() = self.list.clone().unwrap_or_default();
        self.broker.recheck(now);
        self.pass_on(&mut acts);
        acts
    }

    /// Call it at least four times a second.
    pub fn tick(&mut self, now: Instant) -> Vec<Act> {
        let mut acts = vec![];
        let silent = |p: &Program| matches!(p.used_for, Use::New | Use::Remove(_)) && now.duration_since(p.since) >= FIRST_MESSAGE;
        for pipe in self.programs.iter().filter(|(_, p)| silent(p)).map(|(p, _)| *p).collect::<Vec<_>>() {
            self.end(pipe, Answer::Refused, &mut acts);
        }
        self.broker.tick(now);
        self.pass_on(&mut acts);
        acts
    }

    /// The last answer, and the end of the pipe.
    fn end(&mut self, pipe: Pipe, answer: Answer, acts: &mut Vec<Act>) {
        if self.programs.remove(&pipe).is_some() {
            self.broker.closed(Conn(pipe));
            acts.push(Act::Write(pipe, answer.encode()));
            acts.push(Act::Close(pipe));
        }
    }

    /// Gives out the next picture where the viewer has the one before. One at a time, so that what someone types never
    /// waits behind more than one.
    fn pictures(&mut self, acts: &mut Vec<Act>) {
        let (broker, watches, encoding, whole) = (&self.broker, &self.watches, &mut self.encoding, &mut self.whole);
        self.next_picture.retain(|session, p| {
            if watches.get(session) != Some(&p.watch) {
                // For the viewer before. The helper waits for this answer.
                acts.push(Act::Service(ToService::Taken { session: *session, prompt: p.prompt }));
                return false;
            }
            let wait = broker.picture_on_its_way(*session) || encoding.contains(session);
            if !wait {
                acts.push(Act::Encode(*p, whole.remove(session).is_some_and(|prompt| prompt == p.prompt)));
                encoding.insert(*session);
            }
            wait
        });
        whole.retain(|session, prompt| {
            let wait = broker.picture_on_its_way(*session) || encoding.contains(session);
            if !wait {
                let watch = watches.get(session).copied().unwrap_or_default();
                acts.push(Act::Keyframe { session: *session, watch, prompt: *prompt });
                encoding.insert(*session);
            }
            wait
        });
    }

    fn pass_on(&mut self, acts: &mut Vec<Act>) {
        for o in self.broker.take() {
            match o {
                Out::Send(Conn(pipe), bytes) if self.programs.contains_key(&pipe) => {
                    acts.extend(bytes.chunks(MAX_DATA).map(|c| Act::Write(pipe, Answer::Data(c.to_vec()).encode())));
                }
                Out::Send(..) => {}
                Out::Close(Conn(pipe), end) => self.end(pipe, Answer::Closed(end), acts),
                Out::Viewer(session, viewer) => {
                    self.numbers = self.numbers.wrapping_add(1);
                    self.watches.insert(session, self.numbers);
                    acts.push(Act::Service(ToService::Viewer { session, watch: self.numbers, viewer }));
                }
                Out::Alive(session) => {
                    let watch = self.watches.get(&session).copied().unwrap_or_default();
                    acts.push(Act::Service(ToService::Alive { session, watch }));
                }
                Out::Keyframe { session, prompt } => drop(self.whole.insert(session, prompt)),
                Out::ShowSignIn(session) => {
                    let watch = self.watches.get(&session).copied().unwrap_or_default();
                    acts.push(Act::Service(ToService::ShowSignIn { session, watch }));
                }
                Out::Input { session, prompt, input } => {
                    let watch = self.watches.get(&session).copied().unwrap_or_default();
                    // Its time is written when it goes out (`ToService::sent`).
                    acts.push(Act::Service(ToService::Input { session, watch, prompt, at: 0, input }));
                }
                Out::DropSeen(session) => {
                    let watch = self.watches.get(&session).copied().unwrap_or_default();
                    acts.push(Act::Service(ToService::DropSeen { session, watch }));
                }
                Out::Pairing { conn: Conn(conn), session, viewer, name, code } => acts.push(Act::Service(ToService::Pairing { conn, session, viewer, code, name })),
                // The service has compared the code itself, so it knows.
                Out::ShowCode { .. } => {}
                Out::Allow { conn: Conn(conn), .. } => acts.push(Act::Service(ToService::Allow { conn })),
                Out::PairingFailed(Conn(conn)) => acts.push(Act::Service(ToService::PairingFailed { conn })),
                Out::CloseWindow => {
                    self.window = None;
                    acts.push(Act::Service(ToService::WindowClosed));
                }
            }
        }
        self.pictures(acts);
    }
}

#[cfg(test)]
#[path = "front_tests.rs"]
mod tests;

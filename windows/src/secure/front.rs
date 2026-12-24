//! The broker's process: the programs at pipe A, the service at pipe B and the rules in `broker`
//! between them. Without I/O: `win::broker` moves the bytes.
//!
//! Who a program is comes from its token, never from what it says.

use super::broker::{Broker, Conn, End, Out, Session};
use super::outer::MAX_DATA;
use super::pipe_a::{Answer, Ask, Budget, Reader, FIRST_MESSAGE, IN_ALL, OTHER_VERSION, PER_SESSION};
use super::pipe_b::{FromService, ToService, Was};
use super::store::List;
use std::collections::BTreeMap;
use std::time::Instant;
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
    list: List,
    programs: BTreeMap<Pipe, Program>,
    /// The number of the latest `Viewer` message for each session. The service's answers carry it.
    watches: BTreeMap<Session, u32>,
    /// Whether the service is there. Without it, nothing can be checked, so nothing runs.
    service: bool,
    numbers: u32,
}

impl Front {
    pub fn new(identity: StaticSecret, list: List) -> Front {
        Front { broker: Broker::new(identity, list.clone()), list, programs: BTreeMap::new(), watches: BTreeMap::new(), service: false, numbers: 0 }
    }

    /// A program connected. Session and account come from its token. False: too many already.
    pub fn connected(&mut self, pipe: Pipe, session: Session, account: &str, now: Instant) -> bool {
        let mine = self.programs.values().filter(|p| p.session == session).count();
        if mine >= PER_SESSION || self.programs.len() >= IN_ALL || self.programs.contains_key(&pipe) {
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
                Err(e) if e == OTHER_VERSION => self.end(pipe, Answer::Refused, &mut acts),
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
            (Use::New, Ask::Carry) if self.service => {
                p.used_for = Use::Carry;
                self.broker.open(Conn(pipe), p.session, &p.account, now);
            }
            (Use::New, Ask::Carry) => self.end(pipe, Answer::Closed(End::Unavailable), acts),
            (Use::New, Ask::Status) => {
                let viewers = self.list.of(&p.account).cloned().collect();
                self.end(pipe, Answer::List { window: false, viewers }, acts);
            }
            (Use::New, Ask::Remove(_) | Ask::RemoveAll) if !self.service => self.end(pipe, Answer::Refused, acts),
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

    /// The service is there and has the same version, or it is gone.
    pub fn service(&mut self, there: bool) -> Vec<Act> {
        let mut acts = vec![];
        self.service = there;
        if !there {
            for pipe in self.programs.iter().filter(|(_, p)| !matches!(p.used_for, Use::New)).map(|(p, _)| *p).collect::<Vec<_>>() {
                let answer = match self.programs[&pipe].used_for {
                    Use::Carry => Answer::Closed(End::Unavailable),
                    _ => Answer::Refused,
                };
                self.end(pipe, answer, &mut acts);
            }
            // What the old service said about the screens doesn't count any more.
            self.broker.forget_screens();
            self.pass_on(&mut acts);
            acts.retain(|a| !matches!(a, Act::Service(_)));
        }
        acts
    }

    pub fn from_service(&mut self, m: FromService, now: Instant) -> Vec<Act> {
        let mut acts = vec![];
        match m {
            FromService::Hello { .. } => {}
            FromService::Screen { session, watch, screen } if self.watches.get(&session) == Some(&watch) => self.broker.screen(session, screen, now),
            // Meant for the viewer before.
            FromService::Screen { .. } => {}
            FromService::ListChanged => acts.push(Act::ReadList),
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

    /// The list was read again. One that can't be read is an empty one.
    pub fn list(&mut self, list: List, now: Instant) -> Vec<Act> {
        let mut acts = vec![];
        self.list = list.clone();
        *self.broker.allowed_mut() = list;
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
                // Nothing opens a set-up window yet, and without a helper there is no prompt number, so
                // no picture and no input.
                Out::Pairing { .. } | Out::ShowCode { .. } | Out::Allow { .. } | Out::PairingFailed(_) | Out::CloseWindow => {}
                Out::Input { .. } | Out::DropSeen(_) | Out::Keyframe { .. } => {}
            }
        }
    }
}

#[cfg(test)]
#[path = "front_tests.rs"]
mod tests;

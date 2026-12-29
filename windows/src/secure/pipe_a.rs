//! Pipe A: what the ordinary Glide, or any other program of a signed-in user, may ask the broker
//! (docs/design/SECURE_DESKTOP.md, "Everything an untrusted program can ask for"). Assume that
//! malware is at the other end. It can carry sealed bytes, read its own account's list, and take
//! viewers off it. There is nothing here that adds a viewer or a permission.
//!
//! One connection does one thing: it carries one inner connection, or it asks one question.
//! Every message is `u8 type, u32 length, body`.

use super::broker::{End, Key};
use super::outer::MAX_DATA;
use super::store::{Entry, MAX_VIEWERS};
use super::wire::Malformed;
use std::time::{Duration, Instant};

/// Of what is said here, not of Glide: it only changes when a message does, so most updates leave it alone. Both sides
/// must have the same. They can differ: an update from within Glide replaces the ordinary Glide in the user's folder and
/// never the broker, and after a new installer the old Glide runs until it is closed.
///
/// In every version: a message begins with its type and length, the first one of a program then with its version, and
/// the answer to another version is `OtherVersion`.
pub const VERSION: u16 = 1;
const HEAD: usize = 5;
const NAME: usize = 128;
/// key, prompts, lock, last used, length of the name, name
const ENTRY: usize = 32 + 1 + 1 + 8 + 1 + NAME;
const MAX_ANSWER: usize = 3 + MAX_VIEWERS * ENTRY;

const CARRY: u8 = 0x01;
const DATA: u8 = 0x02;
const STATUS: u8 = 0x10;
const REMOVE: u8 = 0x11;
const REMOVE_ALL: u8 = 0x12;
const CARRYING: u8 = 0x81;
const CLOSED: u8 = 0x83;
const LIST: u8 = 0x90;
const REMOVED: u8 = 0x91;
const REFUSED: u8 = 0x92;
const VERSIONS: u8 = 0x93;

/// The first message says what the connection is for, and which version asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// Carry one inner connection: only `Data` follows. Closing the pipe ends it.
    Carry,
    Data(Vec<u8>),
    Status,
    Remove(Key),
    RemoveAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The first answer to `Carry`, before any data. Until it is there, the pipe can be the one of another session
    /// of the same account.
    Carrying,
    Data(Vec<u8>),
    /// The inner connection ended.
    Closed(End),
    /// The allowed viewers of the caller's account.
    List { window: bool, viewers: Vec<Entry> },
    /// The service took it off the list, or it wasn't on it.
    Removed(bool),
    /// The broker can't answer now.
    Refused,
    /// The program has another version than the broker, whose version this is.
    OtherVersion(u16),
}

fn frame(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEAD + body.len());
    v.push(kind);
    v.extend((body.len() as u32).to_le_bytes());
    v.extend(body);
    v
}

impl Ask {
    pub fn encode(&self) -> Vec<u8> {
        let v = VERSION.to_le_bytes();
        match self {
            Ask::Carry => frame(CARRY, &v),
            Ask::Data(d) => frame(DATA, d),
            Ask::Status => frame(STATUS, &v),
            Ask::Remove(k) => frame(REMOVE, &[&v[..], k].concat()),
            Ask::RemoveAll => frame(REMOVE_ALL, &v),
        }
    }

    fn largest(kind: u8) -> Option<usize> {
        match kind {
            DATA => Some(MAX_DATA),
            REMOVE => Some(2 + 32),
            CARRY | STATUS | REMOVE_ALL => Some(2),
            _ => None,
        }
    }

    fn decode(kind: u8, body: &[u8]) -> Result<Ask, Malformed> {
        if kind == DATA {
            return if body.is_empty() { Err(Malformed("empty data")) } else { Ok(Ask::Data(body.to_vec())) };
        }
        let (v, rest) = body.split_first_chunk::<2>().ok_or(Malformed("too short"))?;
        if u16::from_le_bytes(*v) != VERSION {
            return Err(OTHER_VERSION);
        }
        match (kind, rest) {
            (CARRY, []) => Ok(Ask::Carry),
            (STATUS, []) => Ok(Ask::Status),
            (REMOVE_ALL, []) => Ok(Ask::RemoveAll),
            (REMOVE, k) => k.try_into().map(Ask::Remove).map_err(|_| Malformed("a key has 32 bytes")),
            _ => Err(Malformed("size or type")),
        }
    }
}

/// The only error that gets an answer (`OtherVersion`).
pub const OTHER_VERSION: Malformed = Malformed("another version");

impl Answer {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Answer::Carrying => frame(CARRYING, &[]),
            Answer::Data(d) => frame(DATA | 0x80, d),
            Answer::Closed(end) => frame(CLOSED, &[*end as u8]),
            Answer::Removed(yes) => frame(REMOVED, &[*yes as u8]),
            Answer::Refused => frame(REFUSED, &[]),
            Answer::OtherVersion(v) => frame(VERSIONS, &v.to_le_bytes()),
            Answer::List { window, viewers } => {
                let mut b = vec![*window as u8];
                b.extend((viewers.len() as u16).to_le_bytes());
                for e in viewers {
                    let name = fit(&e.name, NAME);
                    b.extend(e.viewer);
                    b.extend([e.may.prompts as u8, e.may.lock as u8]);
                    b.extend(e.last_used.to_le_bytes());
                    b.push(name.len() as u8);
                    b.extend(name.as_bytes());
                    b.resize(b.len() + NAME - name.len(), 0);
                }
                frame(LIST, &b)
            }
        }
    }

    fn largest(kind: u8) -> Option<usize> {
        match kind {
            0x82 => Some(MAX_DATA),
            LIST => Some(MAX_ANSWER),
            CLOSED | REMOVED => Some(1),
            VERSIONS => Some(2),
            REFUSED | CARRYING => Some(0),
            _ => None,
        }
    }

    /// `account` is the caller's own: the broker doesn't repeat it.
    fn decode(kind: u8, body: &[u8], account: &str) -> Result<Answer, Malformed> {
        use super::broker::Permissions;
        let flag = |b: u8| if b < 2 { Ok(b == 1) } else { Err(Malformed("not 0 or 1")) };
        match (kind, body) {
            (0x82, d) if !d.is_empty() => Ok(Answer::Data(d.to_vec())),
            (CLOSED, [r]) => Ok(Answer::Closed(match r {
                0 => End::Done,
                1 => End::Unavailable,
                2 => End::Busy,
                3 => End::Protocol,
                4 => End::Versions,
                _ => return Err(Malformed("unknown reason")),
            })),
            (REMOVED, [b]) => Ok(Answer::Removed(flag(*b)?)),
            (REFUSED, []) => Ok(Answer::Refused),
            (VERSIONS, [a, b]) => Ok(Answer::OtherVersion(u16::from_le_bytes([*a, *b]))),
            (CARRYING, []) => Ok(Answer::Carrying),
            (LIST, [w, a, b, rest @ ..]) => {
                let n = u16::from_le_bytes([*a, *b]) as usize;
                if n > MAX_VIEWERS || rest.len() != n * ENTRY {
                    return Err(Malformed("size of the list"));
                }
                let one = |e: &[u8]| {
                    let len = e[42] as usize;
                    let name = e[43..].get(..len).and_then(|b| std::str::from_utf8(b).ok()).ok_or(Malformed("name"))?;
                    Ok(Entry {
                        viewer: e[..32].try_into().expect("32 bytes"),
                        account: account.into(),
                        name: name.into(),
                        may: Permissions { prompts: flag(e[32])?, lock: flag(e[33])? },
                        last_used: u64::from_le_bytes(e[34..42].try_into().expect("8 bytes")),
                    })
                };
                Ok(Answer::List { window: flag(*w)?, viewers: rest.chunks_exact(ENTRY).map(one).collect::<Result<_, _>>()? })
            }
            _ => Err(Malformed("size or type")),
        }
    }
}

/// The longest start of `s` that fits, without cutting a character.
pub fn fit(s: &str, max: usize) -> &str {
    let mut n = s.len().min(max);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// Cuts the bytes of a pipe into messages. It never holds more than one message and what one read
/// brought.
#[derive(Default)]
pub struct Reader(Vec<u8>);

impl Reader {
    pub fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn next(&mut self, largest: fn(u8) -> Option<usize>) -> Result<Option<(u8, Vec<u8>)>, Malformed> {
        let Some((head, _)) = self.0.split_first_chunk::<HEAD>() else { return Ok(None) };
        let (kind, len) = (head[0], u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize);
        // Before anything is waited for.
        if largest(kind).is_none_or(|max| len > max) {
            return Err(Malformed("size or type"));
        }
        if self.0.len() < HEAD + len {
            return Ok(None);
        }
        let rest = self.0.split_off(HEAD + len);
        let msg = std::mem::replace(&mut self.0, rest);
        Ok(Some((kind, msg[HEAD..].to_vec())))
    }

    pub fn ask(&mut self) -> Result<Option<Ask>, Malformed> {
        self.next(Ask::largest)?.map(|(kind, body)| Ask::decode(kind, &body)).transpose()
    }

    pub fn answer(&mut self, account: &str) -> Result<Option<Answer>, Malformed> {
        self.next(Answer::largest)?.map(|(kind, body)| Answer::decode(kind, &body, account)).transpose()
    }
}

/// What one connection may send: a viewer's messages are small, so this is far more than it needs,
/// and little enough that a program sending rubbish costs next to nothing.
pub struct Budget {
    left: f64,
    at: Instant,
}

const PER_SECOND: f64 = 128.0 * 1024.0;
const AT_ONCE: f64 = 256.0 * 1024.0;

impl Budget {
    pub fn new(now: Instant) -> Budget {
        Budget { left: AT_ONCE, at: now }
    }

    /// Whether these bytes are still within it.
    pub fn spend(&mut self, bytes: usize, now: Instant) -> bool {
        self.left = (self.left + now.duration_since(self.at).as_secs_f64() * PER_SECOND).min(AT_ONCE);
        self.at = now;
        self.left -= bytes as f64;
        self.left >= 0.0
    }
}

/// How many connections the programs of one session may have open.
pub const PER_SESSION: usize = 4;
/// How many sessions can have programs connected at the same time: each has a pipe of its own, and their
/// names are numbered.
pub const PLACES: usize = 16;
/// A program that connects has to say what it wants within this time.
pub const FIRST_MESSAGE: Duration = Duration::from_secs(5);

#[cfg(test)]
mod tests {
    use super::super::store::tests::{entry, KIM};
    use super::*;

    fn read(bytes: &[u8]) -> Result<Vec<Ask>, Malformed> {
        let mut r = Reader::default();
        r.push(bytes);
        let mut v = vec![];
        while let Some(m) = r.ask()? {
            v.push(m);
        }
        Ok(v)
    }

    #[test]
    fn questions_survive_the_pipe_in_any_pieces() {
        let all = [Ask::Carry, Ask::Data(vec![7; 300]), Ask::Status, Ask::Remove([5; 32]), Ask::RemoveAll];
        let bytes: Vec<u8> = all.iter().flat_map(Ask::encode).collect();
        for size in [1, 3, 64, bytes.len()] {
            let (mut r, mut got) = (Reader::default(), vec![]);
            for part in bytes.chunks(size) {
                r.push(part);
                while let Some(m) = r.ask().unwrap() {
                    got.push(m);
                }
            }
            assert_eq!(got, all);
        }
    }

    #[test]
    fn wrong_questions_are_refused_before_they_are_waited_for() {
        for (what, bytes) in [
            ("unknown type", frame(0x13, &[1, 0])),
            ("an answer", frame(LIST, &[0, 0, 0])),
            ("too much data", [&[DATA][..], &(MAX_DATA as u32 + 1).to_le_bytes()].concat()),
            ("a huge length", [&[STATUS][..], &u32::MAX.to_le_bytes()].concat()),
            ("no data", frame(DATA, &[])),
            ("a short key", frame(REMOVE, &[1, 0, 3])),
            ("no version", frame(STATUS, &[1])),
        ] {
            assert!(read(&bytes).is_err(), "{what}");
        }
        assert_eq!(read(&frame(CARRY, &[2, 0])), Err(OTHER_VERSION));
    }

    #[test]
    fn answers_survive_the_pipe() {
        let long = Entry { name: "ä".repeat(100), ..entry(3, KIM) };
        let cut = Entry { name: "ä".repeat(64), ..long.clone() };
        for (say, hear) in [
            (Answer::Data(vec![1, 2]), None),
            (Answer::Closed(End::Busy), None),
            (Answer::Removed(true), None),
            (Answer::Refused, None),
            (Answer::OtherVersion(0x0102), None),
            (Answer::Carrying, None),
            (Answer::List { window: true, viewers: vec![entry(1, KIM), entry(2, KIM)] }, None),
            (Answer::List { window: false, viewers: vec![long] }, Some(Answer::List { window: false, viewers: vec![cut] })),
            (Answer::List { window: false, viewers: (0..MAX_VIEWERS as u8).map(|n| entry(n, KIM)).collect() }, None),
        ] {
            let mut r = Reader::default();
            r.push(&say.encode());
            assert_eq!(r.answer(KIM).unwrap(), Some(hear.unwrap_or(say)));
        }
    }

    /// A Glide and a broker of any two versions have to understand this much.
    #[test]
    fn what_every_version_has() {
        assert_eq!(Ask::Status.encode(), [&[0x10, 2, 0, 0, 0][..], &VERSION.to_le_bytes()].concat());
        assert_eq!(Ask::Carry.encode(), [&[0x01, 2, 0, 0, 0][..], &VERSION.to_le_bytes()].concat());
        assert_eq!(Answer::OtherVersion(0x0102).encode(), [0x93, 2, 0, 0, 0, 2, 1]);
        // A later one can say more behind it.
        assert_eq!(read(&frame(REMOVE, &[&(VERSION + 1).to_le_bytes()[..], &[7; 32]].concat())), Err(OTHER_VERSION));
    }

    #[test]
    fn a_flood_ends_the_connection() {
        let t = Instant::now();
        let mut b = Budget::new(t);
        assert!((0..100).all(|i| b.spend(1000, t + Duration::from_millis(10 * i))));
        assert!(!(0..100).all(|_| b.spend(MAX_DATA, t + Duration::from_secs(2))));
    }
}

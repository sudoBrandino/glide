//! Pipe B: between the broker and the service that runs as SYSTEM (docs/design/SECURE_DESKTOP.md,
//! "Parts"). Every message has the same size, so nothing that came over the network decides how much
//! the service reads or allocates. It holds no text from a viewer.
//!
//! The service believes the broker about the viewer's key, and about who wants a viewer off the list,
//! which can only reduce access. It looks up session, account, policy and permission itself.

use super::broker::{Key, Session};
use super::store::{is_sid, MAX_SID};
use super::wire::{Access, Kind, Malformed, Screen, Why};

/// Service and broker are one program, but an update can leave an old one running for a moment.
pub const VERSION: u32 = 1;
pub const SIZE: usize = 256;

/// Milliseconds since the PC started, on the clock that both services see.
pub type Tick = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToService {
    Hello { version: u32 },
    /// The allowed viewer that is connected to this session now. `watch` is a new number for each.
    Viewer { session: Session, watch: u32, viewer: Option<Key> },
    /// It answered a recent challenge.
    Alive { session: Session, watch: u32 },
    /// A program of this account wants it off the account's list; None = all of them.
    Remove { ticket: u32, account: String, viewer: Option<Key> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromService {
    Hello { version: u32 },
    /// This account is signed in to the session now; None = nobody any more. After `Hello` all of them,
    /// then every change.
    SignedIn { session: Session, account: Option<String> },
    /// Which screen it shows. It counts only for the `Viewer` message with this `watch`: the answer to
    /// an earlier one can still be on its way when the viewer changes. `at` is from before the service
    /// looked, so however long that and the way here took, the broker knows how old it is.
    Screen { session: Session, watch: u32, at: Tick, screen: Screen },
    /// Key or list changed: read them again.
    ListChanged,
    Removed { ticket: u32, was: Was },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Was {
    NotThere = 0,
    Removed = 1,
    /// It is off the list, but only until the service starts again: the file couldn't be written.
    NotSaved = 2,
}

struct Put([u8; SIZE], usize);

impl Put {
    fn new(kind: u8) -> Put {
        let mut b = [0; SIZE];
        b[0] = kind;
        Put(b, 1)
    }
    fn bytes(mut self, b: &[u8]) -> Put {
        self.0[self.1..self.1 + b.len()].copy_from_slice(b);
        self.1 += b.len();
        self
    }
    fn u32(self, n: u32) -> Put {
        self.bytes(&n.to_le_bytes())
    }
    fn u64(self, n: u64) -> Put {
        self.bytes(&n.to_le_bytes())
    }
    fn account(self, a: &str) -> Put {
        let a = if is_sid(a) { a } else { "" };
        self.bytes(&[a.len() as u8]).bytes(a.as_bytes())
    }
    fn key(self, k: &Option<Key>) -> Put {
        self.bytes(&[k.is_some() as u8]).bytes(&k.unwrap_or_default())
    }
}

struct Take<'a>(&'a [u8]);

impl Take<'_> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let (a, rest) = self.0.split_first_chunk::<N>().expect("every message fits in SIZE");
        self.0 = rest;
        *a
    }
    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.bytes())
    }
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.bytes())
    }
    fn flag(&mut self) -> Result<bool, Malformed> {
        match self.u8() {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Malformed("not 0 or 1")),
        }
    }
    fn key(&mut self) -> Result<Option<Key>, Malformed> {
        let (there, k) = (self.flag()?, self.bytes::<32>());
        match (there, k == [0; 32]) {
            (true, false) => Ok(Some(k)),
            (false, true) => Ok(None),
            _ => Err(Malformed("key")),
        }
    }
    fn account(&mut self) -> Result<String, Malformed> {
        let len = self.u8() as usize;
        if len > MAX_SID {
            return Err(Malformed("account"));
        }
        let (a, rest) = self.0.split_at(len);
        self.0 = rest;
        std::str::from_utf8(a).ok().filter(|a| is_sid(a)).map(String::from).ok_or(Malformed("account"))
    }
    fn end(&self) -> Result<(), Malformed> {
        if self.0.iter().all(|b| *b == 0) {
            Ok(())
        } else {
            Err(Malformed("unused bytes aren't 0"))
        }
    }
}

impl ToService {
    pub fn encode(&self) -> [u8; SIZE] {
        match self {
            ToService::Hello { version } => Put::new(1).u32(*version),
            ToService::Viewer { session, watch, viewer } => Put::new(2).u32(*session).u32(*watch).key(viewer),
            ToService::Alive { session, watch } => Put::new(3).u32(*session).u32(*watch),
            ToService::Remove { ticket, account, viewer } => Put::new(4).u32(*ticket).key(viewer).account(account),
        }
        .0
    }

    pub fn decode(m: &[u8; SIZE]) -> Result<ToService, Malformed> {
        let mut t = Take(&m[1..]);
        let msg = match m[0] {
            1 => ToService::Hello { version: t.u32() },
            2 => ToService::Viewer { session: t.u32(), watch: t.u32(), viewer: t.key()? },
            3 => ToService::Alive { session: t.u32(), watch: t.u32() },
            4 => ToService::Remove { ticket: t.u32(), viewer: t.key()?, account: t.account()? },
            _ => return Err(Malformed("unknown type")),
        };
        t.end()?;
        Ok(msg)
    }
}

impl FromService {
    pub fn encode(&self) -> [u8; SIZE] {
        match self {
            FromService::Hello { version } => Put::new(1).u32(*version),
            FromService::SignedIn { session, account } => {
                let m = Put::new(2).u32(*session).bytes(&[account.is_some() as u8]);
                if let Some(a) = account { m.account(a) } else { m }
            }
            FromService::Screen { session, watch, at, screen: s } => {
                Put::new(3).u32(*session).u32(*watch).u64(*at).u64(s.prompt).bytes(&[s.kind as u8, s.access as u8, s.why as u8])
            }
            FromService::ListChanged => Put::new(4),
            FromService::Removed { ticket, was } => Put::new(5).u32(*ticket).bytes(&[*was as u8]),
        }
        .0
    }

    pub fn decode(m: &[u8; SIZE]) -> Result<FromService, Malformed> {
        let mut t = Take(&m[1..]);
        let msg = match m[0] {
            1 => FromService::Hello { version: t.u32() },
            2 => {
                let session = t.u32();
                FromService::SignedIn { session, account: if t.flag()? { Some(t.account()?) } else { None } }
            }
            3 => {
                let (session, watch, at, prompt) = (t.u32(), t.u32(), t.u64(), t.u64());
                let kind = match t.u8() {
                    0 => Kind::Desktop,
                    1 => Kind::Prompt,
                    2 => Kind::Lock,
                    3 => Kind::Other,
                    4 => Kind::OtherSession,
                    _ => return Err(Malformed("unknown screen")),
                };
                let access = match t.u8() {
                    0 => Access::None,
                    1 => Access::See,
                    3 => Access::Control,
                    _ => return Err(Malformed("unknown access")),
                };
                let why = match t.u8() {
                    0 => Why::None,
                    1 => Why::NotAllowed,
                    2 => Why::Policy,
                    3 => Why::OtherWindow,
                    4 => Why::AccessibilityMenu,
                    _ => return Err(Malformed("unknown reason")),
                };
                let screen = Screen { prompt, kind, access, why };
                if !screen.is_valid() {
                    return Err(Malformed("impossible screen"));
                }
                FromService::Screen { session, watch, at, screen }
            }
            4 => FromService::ListChanged,
            5 => {
                let (ticket, was) = (t.u32(), t.u8());
                let was = match was {
                    0 => Was::NotThere,
                    1 => Was::Removed,
                    2 => Was::NotSaved,
                    _ => return Err(Malformed("unknown result")),
                };
                FromService::Removed { ticket, was }
            }
            _ => return Err(Malformed("unknown type")),
        };
        t.end()?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::super::store::tests::KIM;
    use super::*;

    #[test]
    fn messages_survive_the_pipe() {
        let longest = "S-1".to_string() + &"-12345678901".repeat(15);
        assert_eq!(longest.len(), 183);
        for m in [
            ToService::Hello { version: 1 },
            ToService::Viewer { session: 3, watch: 6, viewer: Some([8; 32]) },
            ToService::Viewer { session: 3, watch: 6, viewer: None },
            ToService::Alive { session: u32::MAX, watch: 6 },
            ToService::Remove { ticket: 9, account: KIM.into(), viewer: Some([1; 32]) },
            ToService::Remove { ticket: 9, account: longest.clone(), viewer: None },
        ] {
            assert_eq!(ToService::decode(&m.encode()), Ok(m));
        }
        for m in [
            FromService::Hello { version: 1 },
            FromService::SignedIn { session: 3, account: Some(longest) },
            FromService::SignedIn { session: 3, account: None },
            FromService::Screen { session: 1, watch: 6, at: 5, screen: Screen::DESKTOP },
            FromService::Screen { session: 1, watch: 6, at: u64::MAX, screen: Screen::open(Kind::Lock, 77) },
            FromService::Screen { session: 1, watch: 6, at: 0, screen: Screen::closed(Kind::Prompt, Why::Policy) },
            FromService::ListChanged,
            FromService::Removed { ticket: 4, was: Was::NotSaved },
        ] {
            assert_eq!(FromService::decode(&m.encode()), Ok(m));
        }
    }

    /// Every message has one form: whatever is read, writing it again gives the same bytes.
    #[test]
    fn anything_else_is_refused() {
        let mut x = 1u64;
        let mut byte = || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 56) as u8
        };
        let (mut to, mut from) = (0, 0);
        for i in 0..200_000 {
            let mut m = [0u8; SIZE];
            m[0] = byte() % 7;
            for _ in 0..i % 4 {
                let at = byte() as usize % if i % 3 == 0 { SIZE } else { 20 };
                m[at] = byte() % 6;
            }
            if let Ok(v) = ToService::decode(&m) {
                assert_eq!(v.encode(), m);
                to += 1;
            }
            if let Ok(v) = FromService::decode(&m) {
                assert_eq!(v.encode(), m);
                from += 1;
            }
        }
        assert!(to > 1000 && from > 1000, "{to} {from}");
    }
}

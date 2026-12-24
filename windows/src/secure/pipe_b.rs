//! Pipe B: between the broker and the service that runs as SYSTEM (docs/design/SECURE_DESKTOP.md,
//! "Parts"). Every message has the same size, so nothing that came over the network decides how much
//! the service reads or allocates. The only text from a viewer in it is its name, cut to 32 characters, when it asks to
//! be allowed while the set-up window is open.
//!
//! The service believes the broker about the viewer's key, and about who wants a viewer off the list,
//! which can only reduce access. It looks up session, account, policy and permission itself.

use super::broker::{display_name, Key, Session};
use super::helper::picture_size;
use super::pipe_c::CODES;
use super::pipe_h::Text;
use super::store::{is_sid, MAX_SID};
use super::wire::{Access, Input, Kind, Malformed, Screen, Why};

/// Service and broker are one program, but an update can leave an old one running for a moment.
pub const VERSION: u32 = 1;
pub const SIZE: usize = 256;
/// 32 characters.
const NAME: usize = 32 * 4;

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
    /// The broker has copied this window's picture out of the shared memory: the next one may go there.
    Taken { session: Session, prompt: u64 },
    /// The viewer wants the sign-in field instead of the clock. The service checks everything itself.
    ShowSignIn { session: Session, watch: u32 },
    /// For this window and no other. `at`: when the broker checked its age and passed it on.
    Input { session: Session, watch: u32, prompt: u64, at: Tick, input: Input },
    /// The viewer knows that input was dropped: what comes from now on counts again.
    DropSeen { session: Session, watch: u32 },
    /// Set-up: this viewer asks to be allowed. `conn` stands for the attempt. The service asks for the code at the PC, and
    /// compares.
    Pairing { conn: u64, session: Session, viewer: Key, code: u32, name: String },
    /// The person has confirmed at the viewer that the codes are the same.
    Allow { conn: u64 },
    /// The attempt ended without success.
    PairingFailed { conn: u64 },
    /// No more attempts: it worked, too many failed, or two viewers asked at once.
    WindowClosed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromService {
    Hello { version: u32 },
    /// This account is signed in to the session now; None = nobody any more. After `Hello` all of them,
    /// then every change.
    SignedIn { session: Session, account: Option<String> },
    /// The session at the PC's screen: only that one can have a prompt or a lock screen to show, so it gets a pipe
    /// first.
    AtTheScreen { session: Session },
    /// Which screen it shows. It counts only for the `Viewer` message with this `watch`: the answer to
    /// an earlier one can still be on its way when the viewer changes. `at` is from before the service
    /// looked, so however long that and the way here took, the broker knows how old it is.
    Screen { session: Session, watch: u32, at: Tick, screen: Screen },
    /// Key or list changed: read them again.
    ListChanged,
    Removed { ticket: u32, was: Was },
    /// The pictures of this session come through this memory from now on. The handle is the broker's already,
    /// for reading only.
    Memory { session: Session, handle: u64 },
    /// A new picture is in it, and nobody writes there before `Taken`.
    Picture { session: Session, watch: u32, prompt: u64, width: u16, height: u16 },
    /// Input didn't reach the window that it was for. Nothing counts until `DropSeen`. `wait` isn't 0: after too many
    /// tries without an unlock, nothing counts for so many seconds either.
    Dropped { session: Session, watch: u32, wait: u16 },
    /// A key that was pressed for this viewer was still down when the secure screen closed.
    KeyHeld { session: Session, watch: u32, usage: u16 },
    /// Whether the PC could be locked again after a viewer had unlocked it.
    LockResult { session: Session, watch: u32, locked: bool },
    /// The set-up window is open in this session, or closed.
    Window { session: Option<Session> },
    /// The code that the person typed for this attempt.
    Typed { conn: u64, right: bool },
    /// The viewer of `Allow` is on the list, or couldn't be saved. Comes behind `ListChanged`.
    Saved { conn: u64, ok: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Was {
    NotThere = 0,
    Removed = 1,
    /// It is off the list, but only until the service starts again: the file couldn't be written.
    NotSaved = 2,
}

pub(super) struct Put(pub(super) [u8; SIZE], usize);

impl Put {
    pub(super) fn new(kind: u8) -> Put {
        let mut b = [0; SIZE];
        b[0] = kind;
        Put(b, 1)
    }
    pub(super) fn bytes(mut self, b: &[u8]) -> Put {
        self.0[self.1..self.1 + b.len()].copy_from_slice(b);
        self.1 += b.len();
        self
    }
    pub(super) fn u16(self, n: u16) -> Put {
        self.bytes(&n.to_le_bytes())
    }
    pub(super) fn input(self, i: &Input) -> Put {
        let (kind, body) = i.encode();
        self.bytes(&[kind]).bytes(&body)
    }
    pub(super) fn u32(self, n: u32) -> Put {
        self.bytes(&n.to_le_bytes())
    }
    pub(super) fn u64(self, n: u64) -> Put {
        self.bytes(&n.to_le_bytes())
    }
    pub(super) fn size(self, width: u16, height: u16) -> Put {
        self.bytes(&width.to_le_bytes()).bytes(&height.to_le_bytes())
    }
    pub(super) fn account(self, a: &str) -> Put {
        let a = if is_sid(a) { a } else { "" };
        self.bytes(&[a.len() as u8]).bytes(a.as_bytes())
    }
    pub(super) fn text(self, t: &Text) -> Put {
        self.bytes(&t.0)
    }
    pub(super) fn key(self, k: &Option<Key>) -> Put {
        self.bytes(&[k.is_some() as u8]).bytes(&k.unwrap_or_default())
    }
}

pub(super) struct Take<'a>(pub(super) &'a [u8]);

impl Take<'_> {
    pub(super) fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let (a, rest) = self.0.split_first_chunk::<N>().expect("every message fits in SIZE");
        self.0 = rest;
        *a
    }
    pub(super) fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
    pub(super) fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.bytes())
    }
    /// The same check as for a message from the viewer: only keys and modifiers that it may send.
    pub(super) fn input(&mut self) -> Result<Input, Malformed> {
        let kind = self.u8();
        Input::decode(kind, self.bytes())
    }
    pub(super) fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.bytes())
    }
    pub(super) fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.bytes())
    }
    pub(super) fn flag(&mut self) -> Result<bool, Malformed> {
        match self.u8() {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Malformed("not 0 or 1")),
        }
    }
    /// Of a picture: only what `helper::picture_size` can give.
    pub(super) fn size(&mut self) -> Result<(u16, u16), Malformed> {
        let (w, h) = (u16::from_le_bytes(self.bytes()), u16::from_le_bytes(self.bytes()));
        if picture_size(w.into(), h.into()) == (w, h) { Ok((w, h)) } else { Err(Malformed("size")) }
    }
    pub(super) fn key(&mut self) -> Result<Option<Key>, Malformed> {
        let (there, k) = (self.flag()?, self.bytes::<32>());
        match (there, k == [0; 32]) {
            (true, false) => Ok(Some(k)),
            (false, true) => Ok(None),
            _ => Err(Malformed("key")),
        }
    }
    pub(super) fn account(&mut self) -> Result<String, Malformed> {
        let len = self.u8() as usize;
        if len > MAX_SID {
            return Err(Malformed("account"));
        }
        let (a, rest) = self.0.split_at(len);
        self.0 = rest;
        std::str::from_utf8(a).ok().filter(|a| is_sid(a)).map(String::from).ok_or(Malformed("account"))
    }
    pub(super) fn text(&mut self) -> Text {
        Text(self.bytes())
    }
    /// Of a viewer: only what `display_name` can give.
    fn name(&mut self) -> Result<String, Malformed> {
        let len = self.u8() as usize;
        if len > NAME {
            return Err(Malformed("name"));
        }
        let (n, rest) = self.0.split_at(len);
        self.0 = rest;
        std::str::from_utf8(n).ok().filter(|n| display_name(n) == *n).map(String::from).ok_or(Malformed("name"))
    }
    pub(super) fn end(&self) -> Result<(), Malformed> {
        if self.0.iter().all(|b| *b == 0) {
            Ok(())
        } else {
            Err(Malformed("unused bytes aren't 0"))
        }
    }
}

impl ToService {
    /// Input carries the time when it left the broker, so that it can't wait anywhere behind it and still count.
    pub fn sent(mut self, now: Tick) -> ToService {
        if let ToService::Input { at, .. } = &mut self {
            *at = now;
        }
        self
    }

    pub fn encode(&self) -> [u8; SIZE] {
        match self {
            ToService::Hello { version } => Put::new(1).u32(*version),
            ToService::Viewer { session, watch, viewer } => Put::new(2).u32(*session).u32(*watch).key(viewer),
            ToService::Alive { session, watch } => Put::new(3).u32(*session).u32(*watch),
            ToService::Remove { ticket, account, viewer } => Put::new(4).u32(*ticket).key(viewer).account(account),
            ToService::Taken { session, prompt } => Put::new(5).u32(*session).u64(*prompt),
            ToService::ShowSignIn { session, watch } => Put::new(6).u32(*session).u32(*watch),
            ToService::Input { session, watch, prompt, at, input } => Put::new(7).u32(*session).u32(*watch).u64(*prompt).u64(*at).input(input),
            ToService::DropSeen { session, watch } => Put::new(8).u32(*session).u32(*watch),
            ToService::Pairing { conn, session, viewer, code, name } => {
                Put::new(9).u64(*conn).u32(*session).key(&Some(*viewer)).u32(*code).bytes(&[name.len() as u8]).bytes(name.as_bytes())
            }
            ToService::Allow { conn } => Put::new(10).u64(*conn),
            ToService::PairingFailed { conn } => Put::new(11).u64(*conn),
            ToService::WindowClosed => Put::new(12),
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
            5 => ToService::Taken { session: t.u32(), prompt: t.u64() },
            6 => ToService::ShowSignIn { session: t.u32(), watch: t.u32() },
            7 => ToService::Input { session: t.u32(), watch: t.u32(), prompt: t.u64(), at: t.u64(), input: t.input()? },
            8 => ToService::DropSeen { session: t.u32(), watch: t.u32() },
            9 => {
                let (conn, session, viewer, code) = (t.u64(), t.u32(), t.key()?.ok_or(Malformed("key"))?, t.u32());
                if code >= CODES {
                    return Err(Malformed("code"));
                }
                ToService::Pairing { conn, session, viewer, code, name: t.name()? }
            }
            10 => ToService::Allow { conn: t.u64() },
            11 => ToService::PairingFailed { conn: t.u64() },
            12 => ToService::WindowClosed,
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
            FromService::Memory { session, handle } => Put::new(6).u32(*session).u64(*handle),
            FromService::AtTheScreen { session } => Put::new(8).u32(*session),
            FromService::Picture { session, watch, prompt, width, height } => Put::new(7).u32(*session).u32(*watch).u64(*prompt).size(*width, *height),
            FromService::Dropped { session, watch, wait } => Put::new(9).u32(*session).u32(*watch).u16(*wait),
            FromService::KeyHeld { session, watch, usage } => Put::new(10).u32(*session).u32(*watch).u16(*usage),
            FromService::LockResult { session, watch, locked } => Put::new(11).u32(*session).u32(*watch).bytes(&[*locked as u8]),
            FromService::Window { session } => Put::new(12).bytes(&[session.is_some() as u8]).u32(session.unwrap_or_default()),
            FromService::Typed { conn, right } => Put::new(13).u64(*conn).bytes(&[*right as u8]),
            FromService::Saved { conn, ok } => Put::new(14).u64(*conn).bytes(&[*ok as u8]),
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
                let why = Why::from_u8(t.u8()).ok_or(Malformed("unknown reason"))?;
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
            6 => FromService::Memory { session: t.u32(), handle: t.u64() },
            8 => FromService::AtTheScreen { session: t.u32() },
            9 => FromService::Dropped { session: t.u32(), watch: t.u32(), wait: t.u16() },
            10 => FromService::KeyHeld { session: t.u32(), watch: t.u32(), usage: t.u16() },
            11 => FromService::LockResult { session: t.u32(), watch: t.u32(), locked: t.flag()? },
            12 => match (t.flag()?, t.u32()) {
                (true, session) => FromService::Window { session: Some(session) },
                (false, 0) => FromService::Window { session: None },
                _ => return Err(Malformed("session")),
            },
            13 => FromService::Typed { conn: t.u64(), right: t.flag()? },
            14 => FromService::Saved { conn: t.u64(), ok: t.flag()? },
            7 => {
                let (session, watch, prompt) = (t.u32(), t.u32(), t.u64());
                let (width, height) = t.size()?;
                FromService::Picture { session, watch, prompt, width, height }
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
            ToService::Taken { session: 3, prompt: 6 },
            ToService::ShowSignIn { session: 3, watch: 6 },
            ToService::Input { session: 3, watch: 6, prompt: u64::MAX, at: 5, input: Input::KeyPress { usage: 0x1C, modifiers: 2 } },
            ToService::Input { session: 3, watch: 6, prompt: 1, at: 5, input: Input::Wheel { x: 1, y: u16::MAX, dy: -120 } },
            ToService::DropSeen { session: 3, watch: 6 },
            ToService::Pairing { conn: 5, session: 3, viewer: [8; 32], code: 973_429, name: "Studio Mac".into() },
            ToService::Pairing { conn: u64::MAX, session: 3, viewer: [8; 32], code: 0, name: "\u{1F5A5}".repeat(32) },
            ToService::Allow { conn: 5 },
            ToService::PairingFailed { conn: 5 },
            ToService::WindowClosed,
        ] {
            assert_eq!(ToService::decode(&m.encode()), Ok(m));
        }
        for m in [
            FromService::Hello { version: 1 },
            FromService::SignedIn { session: 3, account: Some(longest) },
            FromService::SignedIn { session: 3, account: None },
            FromService::AtTheScreen { session: 3 },
            FromService::Screen { session: 1, watch: 6, at: 5, screen: Screen::DESKTOP },
            FromService::Screen { session: 1, watch: 6, at: u64::MAX, screen: Screen::open(Kind::Lock, 77) },
            FromService::Screen { session: 1, watch: 6, at: 0, screen: Screen::closed(Kind::Prompt, Why::Policy) },
            FromService::ListChanged,
            FromService::Removed { ticket: 4, was: Was::NotSaved },
            FromService::Memory { session: 3, handle: 0x1234 },
            FromService::Picture { session: 3, watch: 6, prompt: 77, width: 3840, height: 2160 },
            FromService::Dropped { session: 3, watch: 6, wait: 0 },
            FromService::Dropped { session: 3, watch: 6, wait: 900 },
            FromService::KeyHeld { session: 3, watch: 6, usage: 0x28 },
            FromService::LockResult { session: 3, watch: 6, locked: true },
            FromService::Window { session: Some(3) },
            FromService::Window { session: None },
            FromService::Typed { conn: 5, right: true },
            FromService::Saved { conn: 5, ok: false },
        ] {
            assert_eq!(FromService::decode(&m.encode()), Ok(m));
        }
    }

    /// The Windows keys and the lock keys can't get through, whatever the broker says.
    #[test]
    fn keys_that_nobody_may_press_are_refused_here_too() {
        for usage in [0xE3, 0x39, 0x46, 0x53, 0x65, 0x04] {
            let m = ToService::Input { session: 3, watch: 6, prompt: 1, at: 5, input: Input::KeyPress { usage, modifiers: 0 } }.encode();
            assert_eq!(ToService::decode(&m).is_ok(), usage == 0x04, "{usage:#x}");
        }
    }

    /// A name that could turn the text around it, or hide a part, doesn't get this far.
    #[test]
    fn a_name_is_what_the_broker_made_of_it() {
        let asks = |code, name: &str| ToService::Pairing { conn: 5, session: 3, viewer: [8; 32], code, name: name.into() };
        for (code, name) in [(1, ""), (1, " Mac"), (1, "Mac\u{202E}"), (1, "Mac\nMac"), (CODES, "Mac"), (1, &"x".repeat(33))] {
            assert!(ToService::decode(&asks(code, name).encode()).is_err(), "{code} {name:?}");
        }
        assert!(ToService::decode(&asks(1, "Mac").encode()).is_ok());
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
            m[0] = byte() % 15;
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

//! Messages of the inner connection (docs/PROTOCOL.md §10.4). Every message has one fixed size,
//! except `Frame`. Anything else is an error, and the caller ends the connection.

/// Largest record body (ciphertext and tag) that the viewer may send.
pub const MAX_FROM_VIEWER: usize = 1024;
/// Largest record body that the broker may send.
pub const MAX_FROM_BROKER: usize = 4 * 1024 * 1024;
pub const MAX_WIDTH: u16 = 3840;
pub const MAX_HEIGHT: u16 = 2160;

const AUTH_RESULT: u8 = 0x08;
const PAIR_REVEAL: u8 = 0x09;
const PAIR_CONFIRM: u8 = 0x0A;
const CHALLENGE: u8 = 0x20;
const SCREEN: u8 = 0x21;
const SCREEN_VIDEO: u8 = 0x22;
const FRAME: u8 = 0x23;
const INPUT_DROPPED: u8 = 0x24;
const KEY_HELD: u8 = 0x25;
const LOCK_RESULT: u8 = 0x26;
const ALIVE: u8 = 0x30;
const SHOWN: u8 = 0x31;
const INPUT: u8 = 0x32;
const DROP_SEEN: u8 = 0x33;
const NEED_KEYFRAME: u8 = 0x34;
const SHOW_SIGN_IN: u8 = 0x35;

pub type Challenge = [u8; 16];

/// A message that breaks a rule of §10.4. It ends the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "malformed secure message: {}", self.0)
    }
}

impl std::error::Error for Malformed {}

/// Which screen the PC shows. The numbers are those of `HostState` (§3.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Desktop = 0,
    Prompt = 1,
    Lock = 2,
    Other = 3,
    OtherSession = 4,
}

/// What the viewer may do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Access {
    None = 0,
    See = 1,
    Control = 3,
}

/// Why there is no access. For the viewer's text, except `Clock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Why {
    None = 0,
    NotAllowed = 1,
    Policy = 2,
    OtherWindow = 3,
    AccessibilityMenu = 4,
    /// The lock screen shows its clock. The viewer may ask for the sign-in field.
    Clock = 5,
    /// The same, but only Ctrl+Alt+Del at the PC gets past it.
    ClockNeedsPc = 6,
}

impl Why {
    pub fn from_u8(b: u8) -> Option<Why> {
        [Why::None, Why::NotAllowed, Why::Policy, Why::OtherWindow, Why::AccessibilityMenu, Why::Clock, Why::ClockNeedsPc].into_iter().find(|w| *w as u8 == b)
    }
    pub fn is_clock(self) -> bool {
        matches!(self, Why::Clock | Why::ClockNeedsPc)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Screen {
    /// The helper's number for the window in front; 0 without access and for the desktop.
    pub prompt: u64,
    pub kind: Kind,
    pub access: Access,
    pub why: Why,
}

impl Screen {
    pub const DESKTOP: Screen = Screen { prompt: 0, kind: Kind::Desktop, access: Access::Control, why: Why::None };

    /// A screen without picture or input.
    pub const fn closed(kind: Kind, why: Why) -> Screen {
        Screen { prompt: 0, kind, access: Access::None, why }
    }

    pub const fn open(kind: Kind, prompt: u64) -> Screen {
        Screen { prompt, kind, access: Access::Control, why: Why::None }
    }

    /// The combinations that §10.4 allows.
    pub fn is_valid(&self) -> bool {
        if self.why.is_clock() && (self.kind, self.access) != (Kind::Lock, Access::None) {
            return false;
        }
        match (self.kind, self.access) {
            (Kind::Desktop, a) => a == Access::Control && self.prompt == 0,
            (Kind::OtherSession, a) => a == Access::None && self.prompt == 0,
            (_, Access::None) => self.prompt == 0,
            (_, _) => self.prompt != 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dropped {
    TooOld,
    TooEarly,
    OtherPrompt,
    /// Too many tries without an unlock: the next one counts in so many seconds.
    Wait(u16),
    /// A reason that a newer PC has. What it means is unknown here, but the input is lost all the same.
    Other(u8),
}

impl Dropped {
    pub fn reason(self) -> u8 {
        match self {
            Dropped::TooOld => 0,
            Dropped::TooEarly => 1,
            Dropped::OtherPrompt => 2,
            Dropped::Wait(_) => 3,
            Dropped::Other(reason) => reason,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToViewer {
    AuthResult(u8),
    PairReveal([u8; 32]),
    Challenge(Challenge),
    Screen(Screen),
    ScreenVideo { width: u16, height: u16 },
    Frame { prompt: u64, frame_id: u32, keyframe: bool, data: Vec<u8> },
    InputDropped { drop: u32, why: Dropped },
    KeyHeld(u16),
    /// `locked`: false = the PC couldn't be locked.
    LockResult { locked: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Button {
    Left = 0,
    Right = 1,
}

pub const MOD_CTRL: u8 = 1;
pub const MOD_SHIFT: u8 = 2;
pub const MOD_ALT: u8 = 4;
pub const MOD_ALTGR: u8 = 8;

/// Positions are relative to the picture: 0 = left or top edge, 65535 = right or bottom edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The whole key press, with its modifiers.
    KeyPress { usage: u16, modifiers: u8 },
    Pointer { x: u16, y: u16 },
    /// The whole click.
    Click { x: u16, y: u16, button: Button },
    Wheel { x: u16, y: u16, dy: i16 },
    /// Ctrl+Alt+Del, on the lock screen only.
    SecureAttention,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToBroker {
    PairConfirm(bool),
    Alive(Challenge),
    Shown { prompt: u64, frame_id: u32 },
    Input { challenge: Challenge, prompt: u64, input: Input },
    DropSeen(u32),
    NeedKeyframe(u64),
    /// Bring up the sign-in field, instead of the clock.
    ShowSignIn,
}

/// The keys that a `KeyPress` may name (Keyboard page). Print Screen, the lock keys, Menu and the
/// Windows keys are missing on purpose: some of them switch on accessibility features.
pub fn key_allowed(usage: u16) -> bool {
    matches!(usage, 0x04..=0x38 | 0x3A..=0x45 | 0x4A..=0x52 | 0x54..=0x64 | 0x87 | 0x89)
}

/// Reads fields from the front. Callers check that nothing is left.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Malformed> {
        let (a, rest) = self.0.split_first_chunk::<N>().ok_or(Malformed("too short"))?;
        self.0 = rest;
        Ok(*a)
    }
    fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.take::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, Malformed> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> Result<u32, Malformed> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> Result<u64, Malformed> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    fn flag(&mut self) -> Result<bool, Malformed> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Malformed("not 0 or 1")),
        }
    }
    fn end(&self) -> Result<(), Malformed> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Malformed("too long"))
        }
    }
}

impl ToBroker {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(34);
        match self {
            ToBroker::PairConfirm(yes) => v.extend([PAIR_CONFIRM, *yes as u8]),
            ToBroker::Alive(c) => {
                v.push(ALIVE);
                v.extend(c);
            }
            ToBroker::Shown { prompt, frame_id } => {
                v.push(SHOWN);
                v.extend(prompt.to_le_bytes());
                v.extend(frame_id.to_le_bytes());
            }
            ToBroker::Input { challenge, prompt, input } => {
                v.push(INPUT);
                v.extend(challenge);
                v.extend(prompt.to_le_bytes());
                let (kind, body) = input.encode();
                v.push(kind);
                v.extend(body);
            }
            ToBroker::DropSeen(n) => {
                v.push(DROP_SEEN);
                v.extend(n.to_le_bytes());
            }
            ToBroker::NeedKeyframe(p) => {
                v.push(NEED_KEYFRAME);
                v.extend(p.to_le_bytes());
            }
            ToBroker::ShowSignIn => v.push(SHOW_SIGN_IN),
        }
        v
    }

    pub fn decode(m: &[u8]) -> Result<ToBroker, Malformed> {
        let (&kind, rest) = m.split_first().ok_or(Malformed("empty"))?;
        let mut f = Fields(rest);
        let msg = match kind {
            PAIR_CONFIRM => ToBroker::PairConfirm(f.flag()?),
            ALIVE => ToBroker::Alive(f.take()?),
            SHOWN => ToBroker::Shown { prompt: f.u64()?, frame_id: f.u32()? },
            INPUT => {
                let (challenge, prompt, kind) = (f.take()?, f.u64()?, f.u8()?);
                ToBroker::Input { challenge, prompt, input: Input::decode(kind, f.take()?)? }
            }
            DROP_SEEN => ToBroker::DropSeen(f.u32()?),
            NEED_KEYFRAME => ToBroker::NeedKeyframe(f.u64()?),
            SHOW_SIGN_IN => ToBroker::ShowSignIn,
            _ => return Err(Malformed("unknown type")),
        };
        f.end()?;
        Ok(msg)
    }
}

impl Input {
    pub(super) fn encode(&self) -> (u8, [u8; 8]) {
        let mut b = [0u8; 8];
        let mut xy = |x: u16, y: u16| {
            b[..2].copy_from_slice(&x.to_le_bytes());
            b[2..4].copy_from_slice(&y.to_le_bytes());
        };
        let kind = match *self {
            Input::KeyPress { usage, modifiers } => {
                b[..2].copy_from_slice(&usage.to_le_bytes());
                b[2] = modifiers;
                0
            }
            Input::Pointer { x, y } => {
                xy(x, y);
                1
            }
            Input::Click { x, y, button } => {
                xy(x, y);
                b[4] = button as u8;
                2
            }
            Input::Wheel { x, y, dy } => {
                xy(x, y);
                b[4..6].copy_from_slice(&dy.to_le_bytes());
                3
            }
            Input::SecureAttention => 4,
        };
        (kind, b)
    }

    pub(super) fn decode(kind: u8, body: [u8; 8]) -> Result<Input, Malformed> {
        let mut f = Fields(&body);
        let input = match kind {
            0 => {
                let (usage, modifiers) = (f.u16()?, f.u8()?);
                if !key_allowed(usage) {
                    return Err(Malformed("key that isn't allowed"));
                }
                if modifiers & !(MOD_CTRL | MOD_SHIFT | MOD_ALT | MOD_ALTGR) != 0 {
                    return Err(Malformed("unknown modifier"));
                }
                Input::KeyPress { usage, modifiers }
            }
            1 => Input::Pointer { x: f.u16()?, y: f.u16()? },
            2 => {
                let (x, y) = (f.u16()?, f.u16()?);
                let button = match f.u8()? {
                    0 => Button::Left,
                    1 => Button::Right,
                    _ => return Err(Malformed("unknown button")),
                };
                Input::Click { x, y, button }
            }
            3 => Input::Wheel { x: f.u16()?, y: f.u16()?, dy: f.u16()? as i16 },
            4 => Input::SecureAttention,
            _ => return Err(Malformed("unknown input")),
        };
        if f.0.iter().any(|b| *b != 0) {
            return Err(Malformed("unused bytes aren't 0"));
        }
        Ok(input)
    }
}

impl ToViewer {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(match self {
            ToViewer::Frame { data, .. } => data.len() + 14,
            _ => 33,
        });
        match self {
            ToViewer::AuthResult(c) => v.extend([AUTH_RESULT, *c]),
            ToViewer::PairReveal(n) => {
                v.push(PAIR_REVEAL);
                v.extend(n);
            }
            ToViewer::Challenge(c) => {
                v.push(CHALLENGE);
                v.extend(c);
            }
            ToViewer::Screen(s) => {
                v.push(SCREEN);
                v.extend(s.prompt.to_le_bytes());
                v.extend([s.kind as u8, s.access as u8, s.why as u8]);
            }
            ToViewer::ScreenVideo { width, height } => {
                v.push(SCREEN_VIDEO);
                v.extend(width.to_le_bytes());
                v.extend(height.to_le_bytes());
            }
            ToViewer::Frame { prompt, frame_id, keyframe, data } => {
                v.push(FRAME);
                v.extend(prompt.to_le_bytes());
                v.extend(frame_id.to_le_bytes());
                v.push(*keyframe as u8);
                v.extend(data);
            }
            ToViewer::InputDropped { drop, why } => {
                v.push(INPUT_DROPPED);
                v.extend(drop.to_le_bytes());
                v.push(why.reason());
                if let Dropped::Wait(seconds) = why {
                    v.extend(seconds.to_le_bytes());
                }
            }
            ToViewer::KeyHeld(usage) => {
                v.push(KEY_HELD);
                v.extend(usage.to_le_bytes());
            }
            ToViewer::LockResult { locked } => v.extend([LOCK_RESULT, !*locked as u8]),
        }
        v
    }

    pub fn decode(m: &[u8]) -> Result<ToViewer, Malformed> {
        let (&kind, rest) = m.split_first().ok_or(Malformed("empty"))?;
        let mut f = Fields(rest);
        let msg = match kind {
            AUTH_RESULT => ToViewer::AuthResult(f.u8()?),
            PAIR_REVEAL => ToViewer::PairReveal(f.take()?),
            CHALLENGE => ToViewer::Challenge(f.take()?),
            SCREEN => {
                let prompt = f.u64()?;
                let kind = match f.u8()? {
                    0 => Kind::Desktop,
                    1 => Kind::Prompt,
                    2 => Kind::Lock,
                    3 => Kind::Other,
                    4 => Kind::OtherSession,
                    _ => return Err(Malformed("unknown screen")),
                };
                let access = match f.u8()? {
                    0 => Access::None,
                    1 => Access::See,
                    3 => Access::Control,
                    _ => return Err(Malformed("unknown access")),
                };
                let why = Why::from_u8(f.u8()?).ok_or(Malformed("unknown reason"))?;
                let s = Screen { prompt, kind, access, why };
                if !s.is_valid() {
                    return Err(Malformed("screen and access don't fit"));
                }
                ToViewer::Screen(s)
            }
            SCREEN_VIDEO => {
                let (width, height) = (f.u16()?, f.u16()?);
                if !size_allowed(width, height) {
                    return Err(Malformed("picture size"));
                }
                ToViewer::ScreenVideo { width, height }
            }
            FRAME => {
                let (prompt, frame_id, keyframe) = (f.u64()?, f.u32()?, f.flag()?);
                let data = std::mem::take(&mut f.0).to_vec();
                if prompt == 0 || data.is_empty() {
                    return Err(Malformed("empty frame"));
                }
                ToViewer::Frame { prompt, frame_id, keyframe, data }
            }
            INPUT_DROPPED => {
                let drop = f.u32()?;
                let why = match f.u8()? {
                    0 => Dropped::TooOld,
                    1 => Dropped::TooEarly,
                    2 => Dropped::OtherPrompt,
                    3 => Dropped::Wait(f.u16()?),
                    // More can follow it, for those who know it.
                    reason => return Ok(ToViewer::InputDropped { drop, why: Dropped::Other(reason) }),
                };
                ToViewer::InputDropped { drop, why }
            }
            KEY_HELD => ToViewer::KeyHeld(f.u16()?),
            LOCK_RESULT => ToViewer::LockResult { locked: !f.flag()? },
            _ => return Err(Malformed("unknown type")),
        };
        f.end()?;
        Ok(msg)
    }
}

pub fn size_allowed(width: u16, height: u16) -> bool {
    width > 0 && height > 0 && width.is_multiple_of(2) && height.is_multiple_of(2) && width <= MAX_WIDTH && height <= MAX_HEIGHT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_broker() -> Vec<ToBroker> {
        let input = |input| ToBroker::Input { challenge: [7; 16], prompt: 0x0102030405060708, input };
        vec![
            ToBroker::PairConfirm(true),
            ToBroker::PairConfirm(false),
            ToBroker::Alive([9; 16]),
            ToBroker::Shown { prompt: 5, frame_id: 6 },
            input(Input::KeyPress { usage: 0x1C, modifiers: MOD_ALT }),
            input(Input::Pointer { x: 0, y: 65535 }),
            input(Input::Click { x: 1, y: 2, button: Button::Right }),
            input(Input::Wheel { x: 1, y: 2, dy: -120 }),
            input(Input::SecureAttention),
            ToBroker::DropSeen(3),
            ToBroker::NeedKeyframe(4),
            ToBroker::ShowSignIn,
        ]
    }

    fn to_viewer() -> Vec<ToViewer> {
        vec![
            ToViewer::AuthResult(0),
            ToViewer::PairReveal([1; 32]),
            ToViewer::Challenge([2; 16]),
            ToViewer::Screen(Screen::DESKTOP),
            ToViewer::Screen(Screen::open(Kind::Prompt, 77)),
            ToViewer::Screen(Screen::closed(Kind::OtherSession, Why::None)),
            ToViewer::ScreenVideo { width: 1920, height: 1080 },
            ToViewer::Frame { prompt: 77, frame_id: 1, keyframe: true, data: vec![0, 0, 0, 1, 0x67] },
            ToViewer::InputDropped { drop: 1, why: Dropped::OtherPrompt },
            ToViewer::InputDropped { drop: 2, why: Dropped::Wait(900) },
            ToViewer::KeyHeld(0xE2),
            ToViewer::LockResult { locked: true },
        ]
    }

    #[test]
    fn both_ways_and_exact_sizes() {
        for m in to_broker() {
            let b = m.encode();
            assert_eq!(ToBroker::decode(&b), Ok(m));
            assert!(b.len() + crate::crypto::TAG_LEN <= MAX_FROM_VIEWER);
            for n in 0..b.len() {
                assert!(ToBroker::decode(&b[..n]).is_err(), "{m:?} cut to {n}");
            }
            assert!(ToBroker::decode(&[&b[..], &[0]].concat()).is_err(), "{m:?} with a byte too many");
        }
        for m in to_viewer() {
            let b = m.encode();
            assert_eq!(ToViewer::decode(&b).as_ref(), Ok(&m));
            if !matches!(m, ToViewer::Frame { .. }) {
                for n in 0..b.len() {
                    assert!(ToViewer::decode(&b[..n]).is_err(), "{m:?} cut to {n}");
                }
                assert!(ToViewer::decode(&[&b[..], &[0]].concat()).is_err(), "{m:?} with a byte too many");
            }
        }
    }

    /// The connection mustn't end because the PC is newer than the viewer.
    #[test]
    fn a_new_reason_for_dropped_input() {
        for reason in 4..=u8::MAX {
            let m = ToViewer::InputDropped { drop: 7, why: Dropped::Other(reason) };
            assert_eq!(ToViewer::decode(&m.encode()).as_ref(), Ok(&m));
            assert_eq!(ToViewer::decode(&[&m.encode()[..], b"more"].concat()), Ok(m));
        }
    }

    #[test]
    fn only_the_listed_keys() {
        let allowed: Vec<u16> = (0..=u16::MAX).filter(|u| key_allowed(*u)).collect();
        let listed = [0x04..=0x27, 0x28..=0x2C, 0x2D..=0x38, 0x3A..=0x45, 0x4A..=0x52, 0x54..=0x63, 0x64..=0x64, 0x87..=0x87, 0x89..=0x89];
        assert_eq!(allowed, listed.into_iter().flatten().collect::<Vec<u16>>());
        // Caps Lock, Print Screen, Scroll Lock, Pause, Insert, Num Lock, Menu, both Windows keys, a modifier.
        for usage in [0x39, 0x46, 0x47, 0x48, 0x49, 0x53, 0x65, 0xE3, 0xE7, 0xE1] {
            let m = ToBroker::Input { challenge: [0; 16], prompt: 1, input: Input::KeyPress { usage, modifiers: 0 } };
            assert!(ToBroker::decode(&m.encode()).is_err(), "{usage:#x}");
        }
    }

    #[test]
    fn values_that_mean_nothing_are_errors() {
        let good = ToBroker::Input { challenge: [0; 16], prompt: 1, input: Input::Click { x: 0, y: 0, button: Button::Left } }.encode();
        for (at, to) in [(25, 5), (25, 255), (30, 2), (33, 1)] {
            let mut b = good.clone();
            b[at] = to;
            assert!(ToBroker::decode(&b).is_err(), "byte {at} = {to}");
        }
        assert!(ToBroker::decode(&[PAIR_CONFIRM, 2]).is_err());
        let screen = |prompt: u64, kind: u8, access: u8, why: u8| {
            let mut b = vec![SCREEN];
            b.extend(prompt.to_le_bytes());
            b.extend([kind, access, why]);
            ToViewer::decode(&b)
        };
        assert!(screen(0, 0, 3, 0).is_ok());
        for (p, k, a, w) in [(0, 5, 0, 0), (0, 1, 2, 0), (0, 1, 0, 5), (0, 0, 0, 0), (1, 0, 3, 0), (0, 4, 3, 0), (0, 1, 3, 0), (1, 1, 0, 0), (1, 4, 0, 0)] {
            assert!(screen(p, k, a, w).is_err(), "{p} {k} {a} {w}");
        }
        for (w, h) in [(0, 0), (1921, 1080), (3842, 2160), (3840, 2162)] {
            assert!(ToViewer::decode(&ToViewer::ScreenVideo { width: w, height: h }.encode()).is_err());
        }
    }
}

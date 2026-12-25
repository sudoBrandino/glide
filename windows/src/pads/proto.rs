//! Game controller messages (PROTOCOL.md §11.2, types 0xD8–0xDD).

use crate::protocol::{DecodeError, Reader, Writer, MSG_PAD_ATTACH, MSG_PAD_CAPS, MSG_PAD_DETACH, MSG_PAD_RESULT, MSG_PAD_RUMBLE, MSG_PAD_STATE};

/// Pad numbers are below this.
pub const PADS_MAX: u8 = 16;

/// `PadCaps.status`.
pub const PADS_OK: u8 = 0;
/// This kind of computer offers no way to present a controller.
pub const PADS_IMPOSSIBLE: u8 = 1;
/// Something is missing on the host: the ViGEmBus driver, access to `/dev/uinput`.
pub const PADS_MISSING: u8 = 2;
/// Set not to.
pub const PADS_OFF: u8 = 3;

/// `features` bit in `PadCaps` and `PadAttach`.
pub const PAD_FEATURE_RUMBLE: u32 = 1 << 0;

/// `PadResult.result`.
pub const PAD_CONNECTED: u8 = 0;
pub const PAD_TOO_MANY: u8 = 1;
pub const PAD_FAILED: u8 = 2;

/// What a controller looks like, as in `PadAttach.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PadKind {
    #[default]
    Unknown = 0,
    Xbox = 1,
    PlayStation = 2,
    Nintendo = 3,
}

impl PadKind {
    fn from_wire(v: u8) -> PadKind {
        match v {
            1 => PadKind::Xbox,
            2 => PadKind::PlayStation,
            3 => PadKind::Nintendo,
            _ => PadKind::Unknown,
        }
    }
}

/// `PadState::buttons`, by place and not by label.
pub mod button {
    pub const SOUTH: u32 = 1 << 0;
    pub const EAST: u32 = 1 << 1;
    pub const WEST: u32 = 1 << 2;
    pub const NORTH: u32 = 1 << 3;
    pub const LEFT_SHOULDER: u32 = 1 << 4;
    pub const RIGHT_SHOULDER: u32 = 1 << 5;
    pub const BACK: u32 = 1 << 6;
    pub const START: u32 = 1 << 7;
    pub const GUIDE: u32 = 1 << 8;
    pub const LEFT_STICK: u32 = 1 << 9;
    pub const RIGHT_STICK: u32 = 1 << 10;
    pub const UP: u32 = 1 << 11;
    pub const DOWN: u32 = 1 << 12;
    pub const LEFT: u32 = 1 << 13;
    pub const RIGHT: u32 = 1 << 14;
    pub const SHARE: u32 = 1 << 15;
    pub const PADDLE_1: u32 = 1 << 16;
    pub const TOUCHPAD: u32 = 1 << 20;
}

/// A controller's whole state. Sticks are positive to the right and down; `default()` is at rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PadState {
    pub buttons: u32,
    pub left_trigger: u16,
    pub right_trigger: u16,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

impl PadState {
    pub fn at_rest(&self) -> bool {
        *self == PadState::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadMsg {
    /// H→C: whether and how many controllers the host presents.
    Caps { status: u8, max_pads: u8, features: u32 },
    /// C→H
    Attach { pad: u8, kind: PadKind, features: u32 },
    /// C→H
    State { pad: u8, state: PadState },
    /// C→H
    Detach { pad: u8 },
    /// H→C
    Rumble { pad: u8, strong: u16, weak: u16 },
    /// H→C
    Result { pad: u8, result: u8 },
}

impl PadMsg {
    pub fn is_pad_type(t: u8) -> bool {
        (MSG_PAD_CAPS..=MSG_PAD_RESULT).contains(&t)
    }

    pub fn encode(&self) -> Vec<u8> {
        match *self {
            PadMsg::Caps { status, max_pads, features } => Writer::new(MSG_PAD_CAPS).u8(status).u8(max_pads).u32(features).finish(),
            PadMsg::Attach { pad, kind, features } => Writer::new(MSG_PAD_ATTACH).u8(pad).u8(kind as u8).u32(features).finish(),
            PadMsg::State { pad, state: s } => Writer::new(MSG_PAD_STATE)
                .u8(pad)
                .u32(s.buttons)
                .u16(s.left_trigger)
                .u16(s.right_trigger)
                .u16(s.left_x as u16)
                .u16(s.left_y as u16)
                .u16(s.right_x as u16)
                .u16(s.right_y as u16)
                .finish(),
            PadMsg::Detach { pad } => vec![MSG_PAD_DETACH, pad],
            PadMsg::Rumble { pad, strong, weak } => Writer::new(MSG_PAD_RUMBLE).u8(pad).u16(strong).u16(weak).finish(),
            PadMsg::Result { pad, result } => vec![MSG_PAD_RESULT, pad, result],
        }
    }

    /// `buf` with its type byte. Bytes after the fields are ignored.
    pub fn decode(buf: &[u8]) -> Result<PadMsg, DecodeError> {
        let (&t, body) = buf.split_first().ok_or(DecodeError::Empty)?;
        let mut r = Reader::new(t, body);
        let pad = |r: &mut Reader| match r.u8()? {
            p if p < PADS_MAX => Ok(p),
            _ => Err(DecodeError::BadLength(t)),
        };
        Ok(match t {
            MSG_PAD_CAPS => PadMsg::Caps { status: r.u8()?, max_pads: r.u8()?, features: r.u32()? },
            MSG_PAD_ATTACH => PadMsg::Attach { pad: pad(&mut r)?, kind: PadKind::from_wire(r.u8()?), features: r.u32()? },
            MSG_PAD_STATE => PadMsg::State {
                pad: pad(&mut r)?,
                state: PadState {
                    buttons: r.u32()?,
                    left_trigger: r.u16()?,
                    right_trigger: r.u16()?,
                    left_x: r.u16()? as i16,
                    left_y: r.u16()? as i16,
                    right_x: r.u16()? as i16,
                    right_y: r.u16()? as i16,
                },
            },
            MSG_PAD_DETACH => PadMsg::Detach { pad: pad(&mut r)? },
            MSG_PAD_RUMBLE => PadMsg::Rumble { pad: pad(&mut r)?, strong: r.u16()?, weak: r.u16()? },
            MSG_PAD_RESULT => PadMsg::Result { pad: pad(&mut r)?, result: r.u8()? },
            _ => return Err(DecodeError::BadLength(t)),
        })
    }
}

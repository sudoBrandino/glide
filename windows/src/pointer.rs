//! Touch and pen (PROTOCOL.md §3.10): the wire messages and what both sides need to know about them.
//! The host's side is `host::pointer`, the viewer's `viewer::pointer`.

use std::time::Duration;

use crate::protocol::{DecodeError, Reader, Writer, MSG_PEN, MSG_TOUCH};

/// Fingers down at once, and in one message.
pub const TOUCH_MAX: usize = 10;
/// The viewer repeats what is held after this long without a message about it.
pub const CONFIRM_AFTER: Duration = Duration::from_millis(500);
/// The host ends a contact it has heard nothing about for this long.
pub const EXPIRE_AFTER: Duration = Duration::from_secs(2);

/// `PenState::flags`.
pub const PEN_IN_RANGE: u8 = 1 << 0;
pub const PEN_TOUCHES: u8 = 1 << 1;
pub const PEN_BARREL: u8 = 1 << 2;
pub const PEN_BARREL_2: u8 = 1 << 3;
pub const PEN_ERASER: u8 = 1 << 4;
/// `PenState::rotation`: the pen doesn't report it.
pub const PEN_NO_ROTATION: u16 = u16::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Down = 0,
    Moved = 1,
    Up = 2,
    /// The contact ends without being a tap.
    Cancelled = 3,
}

impl Phase {
    fn from_wire(v: u8) -> Option<Phase> {
        [Phase::Down, Phase::Moved, Phase::Up, Phase::Cancelled].get(usize::from(v)).copied()
    }
    pub fn ends(self) -> bool {
        matches!(self, Phase::Up | Phase::Cancelled)
    }
}

/// One finger in a Touch message. `x`, `y`: 0..=1 across the streamed display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Contact {
    pub id: u8,
    pub phase: Phase,
    pub x: f32,
    pub y: f32,
    /// 0 = the screen reports none.
    pub pressure: u16,
}

/// The pen's whole state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PenState {
    pub flags: u8,
    pub x: f32,
    pub y: f32,
    pub pressure: u16,
    /// Degrees from upright, positive to the right and towards the user.
    pub tilt_x: i8,
    pub tilt_y: i8,
    /// Degrees clockwise, or `PEN_NO_ROTATION`.
    pub rotation: u16,
}

impl PenState {
    /// The pen is away from the screen.
    pub const GONE: PenState = PenState { flags: 0, x: 0.0, y: 0.0, pressure: 0, tilt_x: 0, tilt_y: 0, rotation: PEN_NO_ROTATION };

    pub fn touches(&self) -> bool {
        self.flags & PEN_TOUCHES != 0
    }
    pub fn in_range(&self) -> bool {
        self.flags & (PEN_IN_RANGE | PEN_TOUCHES) != 0
    }
    pub fn eraser(&self) -> bool {
        self.flags & PEN_ERASER != 0
    }
}

/// The rule for `MouseMove` (§3): finite and within ±1000.
fn position(t: u8, r: &mut Reader) -> Result<(f32, f32), DecodeError> {
    let (x, y) = (r.f32()?, r.f32()?);
    let ok = |v: f32| v.is_finite() && v.abs() <= 1000.0;
    if ok(x) && ok(y) { Ok((x, y)) } else { Err(DecodeError::BadLength(t)) }
}

pub fn encode_touch(contacts: &[Contact]) -> Vec<u8> {
    debug_assert!((1..=TOUCH_MAX).contains(&contacts.len()));
    let mut w = Writer::new(MSG_TOUCH);
    w.u8(contacts.len() as u8);
    for c in contacts {
        w.u8(c.id).u8(c.phase as u8).f32(c.x).f32(c.y).u16(c.pressure);
    }
    w.finish()
}

/// The payload of a Touch; anything malformed (§3.10 "Rules for both") is refused as a whole.
pub fn decode_touch(body: &[u8]) -> Result<Vec<Contact>, DecodeError> {
    let bad = DecodeError::BadLength(MSG_TOUCH);
    let mut r = Reader::new(MSG_TOUCH, body);
    let n = usize::from(r.u8()?);
    if !(1..=TOUCH_MAX).contains(&n) || r.remaining() != n * 12 {
        return Err(bad);
    }
    let mut contacts: Vec<Contact> = Vec::with_capacity(n);
    for _ in 0..n {
        let (id, phase) = (r.u8()?, Phase::from_wire(r.u8()?).ok_or(bad.clone())?);
        let (x, y) = position(MSG_TOUCH, &mut r)?;
        if contacts.iter().any(|c| c.id == id) {
            return Err(bad);
        }
        contacts.push(Contact { id, phase, x, y, pressure: r.u16()? });
    }
    Ok(contacts)
}

pub fn encode_pen(p: &PenState) -> Vec<u8> {
    let mut w = Writer::new(MSG_PEN);
    w.u8(p.flags).f32(p.x).f32(p.y).u16(p.pressure).u8(p.tilt_x as u8).u8(p.tilt_y as u8).u16(p.rotation).finish()
}

pub fn decode_pen(body: &[u8]) -> Result<PenState, DecodeError> {
    if body.len() != 15 {
        return Err(DecodeError::BadLength(MSG_PEN));
    }
    let mut r = Reader::new(MSG_PEN, body);
    let flags = r.u8()?;
    let (x, y) = position(MSG_PEN, &mut r)?;
    Ok(PenState { flags, x, y, pressure: r.u16()?, tilt_x: r.u8()? as i8, tilt_y: r.u8()? as i8, rotation: r.u16()? })
}

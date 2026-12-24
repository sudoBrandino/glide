//! Pipe C: between the set-up window and the service (docs/design/SECURE_DESKTOP.md, "Consent"). Only elevated
//! administrators can open it. The messages have the form of those on pipe B.
//!
//! The window never hears the code: the person types the one that the viewer shows, and the service compares.

use super::broker::Permissions;
use super::pipe_b::{Put, Take, SIZE};
use super::pipe_h::Text;
use super::wire::Malformed;

/// Window and service are one program, but an update can leave an old service running for a moment.
pub const VERSION: u32 = 1;
/// So many of those that are allowed already are named.
pub const SHOWN: usize = 3;
/// The codes have six digits.
pub const CODES: u32 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FromWindow {
    Hello { version: u32 },
    /// The code that the person typed for this viewer, and what it may do from now on.
    Typed { n: u32, code: u32, may: Permissions },
    /// Whether the window's own desktop is on the screen. At first it is.
    Screen { mine: bool },
    /// It ends, whatever the reason, and waits for the last word: `Closed`, or `Done` if the viewer was allowed before that.
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToWindow {
    Hello { version: u32 },
    /// Set-up is open now, for this account. So many computers are allowed already: for this account, and for others on
    /// this PC.
    Ready { account: Text, mine: u32, others: u32 },
    /// One that is allowed already for this account. Not more than `SHOWN`, right after `Ready`.
    Has { name: Text },
    /// A viewer asks. `n` stands for this attempt.
    Asks { n: u32, name: Text },
    /// The code was right. Now it is on the Ctrl+Alt+Del screen, to be compared with the viewer's.
    Compare { n: u32 },
    /// The viewer is allowed. That was the last message.
    Done { n: u32 },
    /// This attempt is over. Another one can follow.
    Failed { n: u32, why: Failure },
    /// Set-up is over, or can't begin. That was the last message.
    Closed(Closed),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Failure {
    WrongCode = 1,
    /// It ended before a code was typed: too late, or the viewer has gone.
    NotTyped = 2,
    /// The person said at the viewer that the codes differ, or nobody said anything in time.
    NotConfirmed = 3,
    /// The list of allowed viewers couldn't be written, or it is full.
    NotSaved = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Closed {
    /// This Windows session isn't the one at the PC's own screen, or it is locked, or somebody else is signed in now.
    NotAtThePc = 1,
    Policy = 2,
    /// Another set-up window is open.
    Busy = 3,
    /// The broker isn't there, or has just gone.
    NoBroker = 4,
    Version = 5,
    TooManyFailures = 6,
    /// Two viewers asked at once: one of them can be an impostor.
    Contested = 7,
    /// Nobody asked for so long.
    TimedOut = 8,
    /// Something that is neither the window nor Windows' own Ctrl+Alt+Del screen was on the screen.
    Covered = 9,
    /// The codes weren't confirmed, or the list couldn't be written, after something else was on the screen.
    NotConfirmed = 10,
    NotSaved = 11,
    /// The window wanted that.
    Cancelled = 12,
}

fn permissions(p: &Permissions) -> u8 {
    p.prompts as u8 | (p.lock as u8) << 1
}

impl FromWindow {
    pub fn encode(&self) -> [u8; SIZE] {
        match self {
            FromWindow::Hello { version } => Put::new(1).u32(*version),
            FromWindow::Typed { n, code, may } => Put::new(2).u32(*n).u32(*code).bytes(&[permissions(may)]),
            FromWindow::Screen { mine } => Put::new(3).bytes(&[*mine as u8]),
            FromWindow::Cancel => Put::new(4),
        }
        .0
    }

    pub fn decode(m: &[u8; SIZE]) -> Result<FromWindow, Malformed> {
        let mut t = Take(&m[1..]);
        let msg = match m[0] {
            1 => FromWindow::Hello { version: t.u32() },
            2 => {
                let (n, code, may) = (t.u32(), t.u32(), t.u8());
                // Allowing nothing isn't a permission.
                if code >= CODES || !(1..4).contains(&may) {
                    return Err(Malformed("code or permission"));
                }
                FromWindow::Typed { n, code, may: Permissions { prompts: may & 1 != 0, lock: may & 2 != 0 } }
            }
            3 => FromWindow::Screen {
                mine: match t.u8() {
                    0 => false,
                    1 => true,
                    _ => return Err(Malformed("yes or no")),
                },
            },
            4 => FromWindow::Cancel,
            _ => return Err(Malformed("unknown type")),
        };
        t.end()?;
        Ok(msg)
    }
}

impl ToWindow {
    pub fn encode(&self) -> [u8; SIZE] {
        match self {
            ToWindow::Hello { version } => Put::new(1).u32(*version),
            ToWindow::Ready { account, mine, others } => Put::new(2).text(account).u32(*mine).u32(*others),
            ToWindow::Asks { n, name } => Put::new(3).u32(*n).text(name),
            ToWindow::Compare { n } => Put::new(4).u32(*n),
            ToWindow::Done { n } => Put::new(5).u32(*n),
            ToWindow::Failed { n, why } => Put::new(6).u32(*n).bytes(&[*why as u8]),
            ToWindow::Closed(why) => Put::new(7).bytes(&[*why as u8]),
            ToWindow::Has { name } => Put::new(8).text(name),
        }
        .0
    }

    pub fn decode(m: &[u8; SIZE]) -> Result<ToWindow, Malformed> {
        let mut t = Take(&m[1..]);
        let msg = match m[0] {
            1 => ToWindow::Hello { version: t.u32() },
            2 => ToWindow::Ready { account: t.text(), mine: t.u32(), others: t.u32() },
            3 => ToWindow::Asks { n: t.u32(), name: t.text() },
            4 => ToWindow::Compare { n: t.u32() },
            5 => ToWindow::Done { n: t.u32() },
            6 => ToWindow::Failed {
                n: t.u32(),
                why: match t.u8() {
                    1 => Failure::WrongCode,
                    2 => Failure::NotTyped,
                    3 => Failure::NotConfirmed,
                    4 => Failure::NotSaved,
                    _ => return Err(Malformed("reason")),
                },
            },
            7 => ToWindow::Closed(match t.u8() {
                1 => Closed::NotAtThePc,
                2 => Closed::Policy,
                3 => Closed::Busy,
                4 => Closed::NoBroker,
                5 => Closed::Version,
                6 => Closed::TooManyFailures,
                7 => Closed::Contested,
                8 => Closed::TimedOut,
                9 => Closed::Covered,
                10 => Closed::NotConfirmed,
                11 => Closed::NotSaved,
                12 => Closed::Cancelled,
                _ => return Err(Malformed("reason")),
            }),
            8 => ToWindow::Has { name: t.text() },
            _ => return Err(Malformed("unknown type")),
        };
        t.end()?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_pipe() {
        let may = |prompts, lock| Permissions { prompts, lock };
        for m in [FromWindow::Hello { version: 1 }, FromWindow::Typed { n: 7, code: 0, may: may(false, true) }, FromWindow::Typed { n: u32::MAX, code: 999_999, may: may(true, true) }, FromWindow::Screen { mine: true }, FromWindow::Screen { mine: false }, FromWindow::Cancel] {
            assert_eq!(FromWindow::decode(&m.encode()), Ok(m));
        }
        for m in [FromWindow::Typed { n: 7, code: CODES, may: may(false, true) }, FromWindow::Typed { n: 7, code: 1, may: may(false, false) }] {
            assert!(FromWindow::decode(&m.encode()).is_err(), "{m:?}");
        }
        let failures = [Failure::WrongCode, Failure::NotTyped, Failure::NotConfirmed, Failure::NotSaved].map(|why| ToWindow::Failed { n: 3, why });
        let ends = [Closed::NotAtThePc, Closed::Policy, Closed::Busy, Closed::NoBroker, Closed::Version, Closed::TooManyFailures, Closed::Contested, Closed::TimedOut, Closed::Covered, Closed::NotConfirmed, Closed::NotSaved, Closed::Cancelled].map(ToWindow::Closed);
        let rest = [ToWindow::Hello { version: 1 }, ToWindow::Ready { account: Text::new("PC\\Kim"), mine: 4, others: 1 }, ToWindow::Has { name: Text::new("Studio Mac") }, ToWindow::Asks { n: 1, name: Text::new("Studio Mac") }, ToWindow::Compare { n: 1 }, ToWindow::Done { n: 1 }];
        for m in failures.into_iter().chain(ends).chain(rest) {
            assert_eq!(ToWindow::decode(&m.encode()), Ok(m));
        }
        for m in [[0; SIZE], [2; SIZE], [3; SIZE], [7; SIZE]] {
            assert!(FromWindow::decode(&m).is_err());
        }
    }

    /// Whatever is read, writing it again gives the same bytes.
    #[test]
    fn random_bytes() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut byte = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        };
        let (mut from, mut to) = (0, 0);
        for i in 0..200_000 {
            let mut m = [0u8; SIZE];
            m[0] = byte() % 9;
            for _ in 0..i % 5 {
                m[byte() as usize % 14] = byte() % 14;
            }
            if let Ok(v) = FromWindow::decode(&m) {
                assert_eq!(v.encode(), m);
                from += 1;
            }
            if let Ok(v) = ToWindow::decode(&m) {
                assert_eq!(v.encode(), m);
                to += 1;
            }
        }
        assert!(from > 1000 && to > 1000, "{from} {to}");
    }
}

//! The messages of the ordinary session that carry an inner connection (docs/PROTOCOL.md §10.1),
//! and the relay in the ordinary Glide (the agent). The agent isn't trusted: what it does wrong can
//! end a connection, never open anything.

use super::broker::{Conn, End};
use super::wire::Malformed;

const SECURE_CAPS: u8 = 0xC0;
const SECURE_OPEN: u8 = 0xC1;
const SECURE_DATA: u8 = 0xC2;
const SECURE_CLOSE: u8 = 0xC3;

pub const VERSION: u8 = 1;
/// Most bytes of the inner connection in one `SecureData`.
pub const MAX_DATA: usize = 65536;
/// What the agent holds for the broker at most. A viewer sends small messages and waits for
/// answers, so more than this means that something is wrong.
pub const MAX_WAITING: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outer {
    /// Host → viewer: there is a broker. `window`: its set-up window is open, which is only a hint.
    Caps { version: u8, window: bool },
    /// Viewer → host.
    Open(Conn),
    Data(Conn, Vec<u8>),
    Close(Conn, u8),
}

/// Whether this type belongs here (0xC4–0xCF are reserved).
pub fn is_outer(kind: u8) -> bool {
    (SECURE_CAPS..=SECURE_CLOSE).contains(&kind)
}

impl Outer {
    pub fn encode(&self) -> Vec<u8> {
        let head = |kind: u8, c: &Conn| [&[kind][..], &(c.0 as u32).to_le_bytes()].concat();
        match self {
            Outer::Caps { version, window } => vec![SECURE_CAPS, *version, *window as u8],
            Outer::Open(c) => head(SECURE_OPEN, c),
            Outer::Data(c, bytes) => [head(SECURE_DATA, c), bytes.clone()].concat(),
            Outer::Close(c, reason) => [head(SECURE_CLOSE, c), vec![*reason]].concat(),
        }
    }

    pub fn decode(m: &[u8]) -> Result<Outer, Malformed> {
        let (&kind, rest) = m.split_first().ok_or(Malformed("empty"))?;
        if kind == SECURE_CAPS {
            // Other versions may have more flags or fields: only the version counts then.
            return match rest {
                [v, flags, ..] => Ok(Outer::Caps { version: *v, window: flags & 1 != 0 }),
                _ => Err(Malformed("too short")),
            };
        }
        let (conn, rest) = rest.split_first_chunk::<4>().ok_or(Malformed("too short"))?;
        let conn = Conn(u32::from_le_bytes(*conn) as u64);
        match (kind, rest) {
            (SECURE_OPEN, []) => Ok(Outer::Open(conn)),
            (SECURE_DATA, bytes) if (1..=MAX_DATA).contains(&bytes.len()) => Ok(Outer::Data(conn, bytes.to_vec())),
            (SECURE_CLOSE, [reason]) => Ok(Outer::Close(conn, *reason)),
            _ => Err(Malformed("size or type")),
        }
    }
}

/// What the relay has to do, in this order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Do {
    /// For the viewer, in the ordinary session.
    Viewer(Outer),
    /// Connect to the broker's pipe, for this connection. Every connection has a pipe of its own.
    Connect(Conn),
    /// Bytes for the pipe.
    Write(Vec<u8>),
    /// Close the pipe.
    Disconnect,
}

enum Pipe {
    /// Being connected. Bytes from the viewer wait here.
    Connecting(Vec<u8>),
    Open,
}

/// Passes one inner connection at a time between the viewer and the broker's pipe.
#[derive(Default)]
pub struct Relay {
    current: Option<(Conn, Pipe)>,
    /// The highest number so far: the viewer never uses one twice.
    last: u64,
}

impl Relay {
    pub fn from_viewer(&mut self, m: Outer) -> Vec<Do> {
        match m {
            Outer::Open(c) if c.0 > self.last => {
                self.last = c.0;
                let mut out = Vec::new();
                if self.current.replace((c, Pipe::Connecting(Vec::new()))).is_some() {
                    out.push(Do::Disconnect);
                }
                out.push(Do::Connect(c));
                out
            }
            Outer::Data(c, bytes) => match &mut self.current {
                Some((cur, Pipe::Open)) if *cur == c => vec![Do::Write(bytes)],
                Some((cur, Pipe::Connecting(waiting))) if *cur == c => {
                    if waiting.len() + bytes.len() > MAX_WAITING {
                        return self.end(End::Protocol);
                    }
                    waiting.extend(bytes);
                    vec![]
                }
                _ => vec![],
            },
            Outer::Close(c, _) if self.is(c) => {
                self.current = None;
                vec![Do::Disconnect]
            }
            // A number that was used before, another connection, or a message for the viewer.
            Outer::Open(_) | Outer::Close(..) | Outer::Caps { .. } => vec![],
        }
    }

    /// Whether this is the current connection.
    pub fn is(&self, c: Conn) -> bool {
        self.current.as_ref().is_some_and(|(cur, _)| *cur == c)
    }

    /// Ends the current connection from here.
    pub fn end(&mut self, why: End) -> Vec<Do> {
        match self.current.take() {
            Some((c, _)) => vec![Do::Disconnect, Do::Viewer(Outer::Close(c, why as u8))],
            None => vec![],
        }
    }

    /// The pipe for this connection is open.
    pub fn connected(&mut self, c: Conn) -> Vec<Do> {
        match &mut self.current {
            Some((cur, pipe @ Pipe::Connecting(_))) if *cur == c => match std::mem::replace(pipe, Pipe::Open) {
                Pipe::Connecting(waiting) if !waiting.is_empty() => vec![Do::Write(waiting)],
                _ => vec![],
            },
            _ => vec![],
        }
    }

    /// Bytes from the pipe of this connection, in pieces of any size.
    pub fn from_broker(&mut self, c: Conn, bytes: &[u8]) -> Vec<Do> {
        if !matches!(&self.current, Some((cur, Pipe::Open)) if *cur == c) {
            return vec![];
        }
        bytes.chunks(MAX_DATA).map(|b| Do::Viewer(Outer::Data(c, b.to_vec()))).collect()
    }

    /// The pipe of this connection is closed, or couldn't be opened.
    pub fn disconnected(&mut self, c: Conn, why: End) -> Vec<Do> {
        if !self.is(c) {
            return vec![];
        }
        self.current = None;
        vec![Do::Viewer(Outer::Close(c, why as u8))]
    }

    /// The ordinary session is over.
    pub fn stop(&mut self) -> Vec<Do> {
        self.last = 0;
        if self.current.take().is_some() { vec![Do::Disconnect] } else { vec![] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Conn = Conn(1);
    const B: Conn = Conn(2);

    #[test]
    fn encodings() {
        let all: [(Outer, &[u8]); 5] = [
            (Outer::Caps { version: 1, window: true }, &[0xC0, 1, 1]),
            (Outer::Caps { version: 1, window: false }, &[0xC0, 1, 0]),
            (Outer::Open(Conn(0x01020304)), &[0xC1, 4, 3, 2, 1]),
            (Outer::Data(A, vec![7, 8]), &[0xC2, 1, 0, 0, 0, 7, 8]),
            (Outer::Close(A, 3), &[0xC3, 1, 0, 0, 0, 3]),
        ];
        for (m, b) in all {
            assert_eq!(m.encode(), b);
            assert_eq!(Outer::decode(b), Ok(m));
            assert!(is_outer(b[0]));
        }
        assert_eq!(Outer::decode(&[0xC0, 9, 0xFF, 1, 2]), Ok(Outer::Caps { version: 9, window: true }));
        let big = [&[0xC2, 1, 0, 0, 0][..], &vec![0; MAX_DATA + 1]].concat();
        for bad in [&[][..], &[0xC0, 1], &[0xC1, 1, 0, 0], &[0xC1, 1, 0, 0, 0, 0], &[0xC2, 1, 0, 0, 0], &[0xC3, 1, 0, 0, 0], &[0xC3, 1, 0, 0, 0, 1, 1], &[0xC4, 0, 0, 0, 0], &big] {
            assert!(Outer::decode(bad).is_err(), "{:?}", &bad[..bad.len().min(8)]);
        }
        assert!(Outer::decode(&big[..big.len() - 1]).is_ok());
    }

    #[test]
    fn one_connection_through() {
        let mut r = Relay::default();
        assert_eq!(r.from_viewer(Outer::Open(A)), [Do::Connect(A)]);
        assert_eq!(r.from_viewer(Outer::Data(A, vec![1])), []);
        assert_eq!(r.from_viewer(Outer::Data(A, vec![2])), []);
        assert_eq!(r.connected(A), [Do::Write(vec![1, 2])]);
        assert_eq!(r.connected(A), []);
        assert_eq!(r.from_viewer(Outer::Data(A, vec![3])), [Do::Write(vec![3])]);
        let sizes: Vec<usize> = r.from_broker(A, &vec![0; MAX_DATA * 2 + 5]).iter().map(|d| if let Do::Viewer(Outer::Data(A, b)) = d { b.len() } else { 0 }).collect();
        assert_eq!(sizes, [MAX_DATA, MAX_DATA, 5]);
        assert_eq!(r.disconnected(A, End::Unavailable), [Do::Viewer(Outer::Close(A, 1))]);
        assert_eq!(r.from_viewer(Outer::Data(A, vec![4])), []);
        assert_eq!(r.stop(), []);
    }

    #[test]
    fn a_new_connection_ends_the_one_before() {
        let mut r = Relay::default();
        r.from_viewer(Outer::Open(A));
        r.connected(A);
        assert_eq!(r.from_viewer(Outer::Open(B)), [Do::Disconnect, Do::Connect(B)]);
        // Everything late of the old one goes nowhere.
        assert_eq!(r.from_broker(A, &[1]), []);
        assert_eq!(r.disconnected(A, End::Done), []);
        assert_eq!(r.connected(A), []);
        assert_eq!(r.from_viewer(Outer::Data(A, vec![1])), []);
        assert_eq!(r.from_viewer(Outer::Close(A, 0)), []);
        // A number never counts twice.
        assert_eq!(r.from_viewer(Outer::Open(B)), []);
        assert_eq!(r.from_viewer(Outer::Open(A)), []);
        assert_eq!(r.from_viewer(Outer::Close(B, 0)), [Do::Disconnect]);
        assert_eq!(r.from_viewer(Outer::Open(B)), []);
    }

    #[test]
    fn waiting_bytes_are_limited() {
        let mut r = Relay::default();
        r.from_viewer(Outer::Open(A));
        for _ in 0..4 {
            assert_eq!(r.from_viewer(Outer::Data(A, vec![0; MAX_DATA])), []);
        }
        assert_eq!(r.from_viewer(Outer::Data(A, vec![0])), [Do::Disconnect, Do::Viewer(Outer::Close(A, 3))]);
    }
}

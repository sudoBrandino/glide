//! Between the service and the helper that it starts in the user's session (docs/design/SECURE_DESKTOP.md,
//! "Parts"). Both are this program and run as SYSTEM, so this is no boundary. The messages have the form of
//! those on pipe B, and what the helper says about a window's program, the service looks up itself.

use super::hands::Left;
use super::redraw::Slow;
use super::helper::{Program, View};
use super::pipe_b::{Put, Take, Tick, SIZE};
use super::pipe_c::CODES;
use super::wire::{Input, Malformed, Why};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FromHelper {
    /// It looked, and began at `at`. Every look is reported: without one for a while, nobody knows the screen.
    Saw { at: Tick, view: View },
    /// A picture of the window with this number is in the memory. The number was the same before and after.
    Picture { prompt: u64, width: u16, height: u16 },
    /// It ends now, for this reason. For the event log.
    Stopped(Text),
    /// Input would have reached another window, or came too late. Nothing counts until `DropSeen`.
    Dropped,
    /// This key was still down when the secure screen closed.
    KeyHeld(u16),
    /// Something that a viewer typed is still in the field, for this reason. For the event log.
    Left(Left),
    /// To the last `Clear` or `End`, which had this number: whether the field has nothing any more that a viewer typed
    /// before it. Again when it becomes true later.
    ///
    /// `seen`: until then it has watched for somebody at the PC. `prompt_pid`: the prompt whose field that is. None: the lock
    /// screen's, or none is there any more. That says nothing about a prompt that comes back.
    Clean { n: u32, clean: bool, seen: Tick, prompt_pid: Option<u32> },
    /// The next viewer waits long for the field to be drawn again. For the event log.
    Slow(Slow),
}

/// What is in the field when a viewer comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    /// What this helper has typed itself, and knows.
    Known,
    /// Something that an earlier helper couldn't clear, or nobody knows.
    LeftOver,
    /// Nothing of a viewer's, or Windows has made it anew. But no helper has watched since then, so somebody at the PC can
    /// have begun to type.
    Unwatched(Tick),
}

/// A text, or its start if it is longer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Text(pub(super) [u8; 200]);

impl Text {
    pub fn new(text: &str) -> Text {
        let mut b = [0; 200];
        let n = text.len().min(b.len());
        b[..n].copy_from_slice(&text.as_bytes()[..n]);
        Text(b)
    }
}

impl std::fmt::Display for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.0.iter().position(|b| *b == 0).unwrap_or(self.0.len());
        f.write_str(&String::from_utf8_lossy(&self.0[..len]))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToHelper {
    /// The service agrees to pictures of this window and input for it, and for no other; 0: for none.
    Show(u64),
    /// The broker has the latest picture: the next one may go there.
    Taken,
    /// `at`: when the broker passed it on.
    Input { prompt: u64, at: Tick, input: Input },
    /// The viewer knows that input was dropped, or it is a new one.
    DropSeen,
    /// What the viewer is called, for the line at the top of the screen. Comes before `Show`.
    Viewer(Text),
    /// Another viewer comes: what the one before typed and didn't send must not stay in the field. The answer is `Clean`
    /// with the same number, once the field has been drawn without it. That can take as long as it wants.
    Clear { n: u32, before: Before },
    /// The same with `Known`, and then it ends.
    End(u32),
    /// Set-up: show this viewer's name and this code on the Ctrl+Alt+Del screen, where no program of the user can draw. None:
    /// not any more.
    Code(Option<(Text, u32)>),
}

impl FromHelper {
    pub fn encode(&self) -> [u8; SIZE] {
        match *self {
            FromHelper::Saw { at, view } => {
                let m = Put::new(1).u64(at);
                match view {
                    View::Unknown => m.bytes(&[0]),
                    View::Other => m.bytes(&[4]),
                    View::Saver => m.bytes(&[5]),
                    View::Elsewhere { for_ms } => m.bytes(&[1]).u32(for_ms),
                    View::Blocked(why) => m.bytes(&[2, why as u8]),
                    View::Open { program, pid, prompt } => m.bytes(&[3, program as u8]).u32(pid).u64(prompt),
                }
            }
            FromHelper::Picture { prompt, width, height } => Put::new(2).u64(prompt).size(width, height),
            FromHelper::Stopped(why) => Put::new(3).bytes(&why.0),
            FromHelper::Dropped => Put::new(4),
            FromHelper::KeyHeld(usage) => Put::new(5).u16(usage),
            FromHelper::Left(why) => Put::new(6).bytes(&[why as u8]),
            FromHelper::Clean { n, clean, seen, prompt_pid } => Put::new(7).u32(n).bytes(&[clean as u8]).u64(seen).bytes(&[prompt_pid.is_some() as u8]).u32(prompt_pid.unwrap_or_default()),
            FromHelper::Slow(Slow::Waiting(s)) => Put::new(8).u32(s),
            FromHelper::Slow(Slow::Took(s)) => Put::new(9).u32(s),
        }
        .0
    }

    pub fn decode(m: &[u8; SIZE]) -> Result<FromHelper, Malformed> {
        let mut t = Take(&m[1..]);
        let msg = match m[0] {
            1 => {
                let at = t.u64();
                let view = match t.u8() {
                    0 => View::Unknown,
                    4 => View::Other,
                    5 => View::Saver,
                    1 => View::Elsewhere { for_ms: t.u32() },
                    2 => View::Blocked(match t.u8() {
                        3 => Why::OtherWindow,
                        4 => Why::AccessibilityMenu,
                        _ => return Err(Malformed("reason")),
                    }),
                    3 => {
                        let program = match t.u8() {
                            1 => Program::Prompt,
                            2 => Program::Lock,
                            _ => return Err(Malformed("program")),
                        };
                        let (pid, prompt) = (t.u32(), t.u64());
                        if prompt == 0 {
                            return Err(Malformed("no number"));
                        }
                        View::Open { program, pid, prompt }
                    }
                    _ => return Err(Malformed("view")),
                };
                FromHelper::Saw { at, view }
            }
            2 => {
                let prompt = t.u64();
                let (width, height) = t.size()?;
                FromHelper::Picture { prompt, width, height }
            }
            3 => FromHelper::Stopped(Text(t.bytes())),
            4 => FromHelper::Dropped,
            5 => FromHelper::KeyHeld(t.u16()),
            6 => FromHelper::Left(match t.u8() {
                1 => Left::SomebodyIsThere,
                2 => Left::DidntWork,
                _ => return Err(Malformed("reason")),
            }),
            8 => FromHelper::Slow(Slow::Waiting(t.u32())),
            9 => FromHelper::Slow(Slow::Took(t.u32())),
            7 => FromHelper::Clean {
                n: t.u32(),
                clean: match t.u8() {
                    0 => false,
                    1 => true,
                    _ => return Err(Malformed("answer")),
                },
                seen: t.u64(),
                prompt_pid: match (t.flag()?, t.u32()) {
                    (true, pid) => Some(pid),
                    (false, 0) => None,
                    _ => return Err(Malformed("process")),
                },
            },
            _ => return Err(Malformed("unknown type")),
        };
        t.end()?;
        Ok(msg)
    }
}

impl ToHelper {
    pub fn encode(&self) -> [u8; SIZE] {
        match *self {
            ToHelper::Show(prompt) => Put::new(1).u64(prompt),
            ToHelper::Taken => Put::new(2),
            ToHelper::Input { prompt, at, ref input } => Put::new(3).u64(prompt).u64(at).input(input),
            ToHelper::DropSeen => Put::new(4),
            ToHelper::Viewer(name) => Put::new(5).bytes(&name.0),
            ToHelper::Clear { n, before } => {
                let m = Put::new(6).u32(n);
                match before {
                    Before::Known => m.bytes(&[1]),
                    Before::LeftOver => m.bytes(&[2]),
                    Before::Unwatched(since) => m.bytes(&[3]).u64(since),
                }
            }
            ToHelper::End(n) => Put::new(7).u32(n),
            ToHelper::Code(None) => Put::new(8),
            ToHelper::Code(Some((name, code))) => Put::new(9).u32(code).text(&name),
        }
        .0
    }

    pub fn decode(m: &[u8; SIZE]) -> Result<ToHelper, Malformed> {
        let mut t = Take(&m[1..]);
        let msg = match m[0] {
            1 => ToHelper::Show(t.u64()),
            2 => ToHelper::Taken,
            3 => ToHelper::Input { prompt: t.u64(), at: t.u64(), input: t.input()? },
            4 => ToHelper::DropSeen,
            5 => ToHelper::Viewer(Text(t.bytes())),
            6 => ToHelper::Clear {
                n: t.u32(),
                before: match t.u8() {
                    1 => Before::Known,
                    2 => Before::LeftOver,
                    3 => Before::Unwatched(t.u64()),
                    _ => return Err(Malformed("before")),
                },
            },
            7 => ToHelper::End(t.u32()),
            8 => ToHelper::Code(None),
            9 => match t.u32() {
                code if code < CODES => ToHelper::Code(Some((t.text(), code))),
                _ => return Err(Malformed("code")),
            },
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
        let views = [
            View::Unknown,
            View::Other,
            View::Saver,
            View::Elsewhere { for_ms: 1234 },
            View::Blocked(Why::OtherWindow),
            View::Blocked(Why::AccessibilityMenu),
            View::Open { program: Program::Lock, pid: 99, prompt: u64::MAX },
            View::Open { program: Program::Prompt, pid: 99, prompt: 1 },
        ];
        for m in views.map(|view| FromHelper::Saw { at: 7, view }).into_iter().chain([FromHelper::Picture { prompt: 5, width: 1366, height: 768 }, FromHelper::Stopped(Text::new("no room")), FromHelper::Dropped, FromHelper::KeyHeld(0x28), FromHelper::Left(Left::SomebodyIsThere), FromHelper::Left(Left::DidntWork), FromHelper::Clean { n: 7, clean: true, seen: 9, prompt_pid: Some(6) }, FromHelper::Clean { n: 8, clean: true, seen: 9, prompt_pid: None }, FromHelper::Clean { n: u32::MAX, clean: false, seen: Tick::MAX, prompt_pid: Some(u32::MAX) }, FromHelper::Slow(Slow::Waiting(10)), FromHelper::Slow(Slow::Took(u32::MAX))]) {
            assert_eq!(FromHelper::decode(&m.encode()), Ok(m));
        }
        assert_eq!(Text::new("no room").to_string(), "no room");
        assert_eq!(Text::new(&"é".repeat(300)).to_string(), "é".repeat(100));
        for m in [ToHelper::Show(0), ToHelper::Show(9), ToHelper::Taken, ToHelper::DropSeen, ToHelper::Clear { n: 1, before: Before::Unwatched(0) }, ToHelper::Clear { n: u32::MAX, before: Before::Known }, ToHelper::Clear { n: 3, before: Before::LeftOver }, ToHelper::Clear { n: 4, before: Before::Unwatched(Tick::MAX) }, ToHelper::End(4), ToHelper::Code(None), ToHelper::Code(Some((Text::new("Studio Mac"), 973_429))), ToHelper::Viewer(Text::new("Studio Mac")), ToHelper::Input { prompt: 9, at: 7, input: Input::KeyPress { usage: 4, modifiers: 8 } }] {
            assert_eq!(ToHelper::decode(&m.encode()), Ok(m));
        }
        for m in [
            FromHelper::Saw { at: 7, view: View::Open { program: Program::Lock, pid: 1, prompt: 0 } }.encode(),
            FromHelper::Saw { at: 7, view: View::Open { program: Program::AccessibilityMenu, pid: 1, prompt: 1 } }.encode(),
            FromHelper::Saw { at: 7, view: View::Blocked(Why::Policy) }.encode(),
            FromHelper::Picture { prompt: 5, width: 1365, height: 768 }.encode(),
            // A process, and the word that there is none.
            {
                let mut m = FromHelper::Clean { n: 7, clean: true, seen: 9, prompt_pid: Some(6) }.encode();
                m[14] = 0;
                m
            },
            FromHelper::Picture { prompt: 5, width: 3842, height: 768 }.encode(),
            [0; SIZE],
            [2; SIZE],
        ] {
            assert!(FromHelper::decode(&m).is_err());
        }
        assert!(ToHelper::decode(&[2; SIZE]).is_err() && ToHelper::decode(&[0; SIZE]).is_err());
    }

    /// Random bytes are refused, or they are exactly what the message that they stand for looks like.
    #[test]
    fn random_bytes() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let (mut from, mut to) = (0, 0);
        for _ in 0..200_000 {
            let mut m = [0u8; SIZE];
            // Mostly zeros, small types: otherwise nearly everything is refused for what is behind the message.
            for b in &mut m[..23] {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = if x & 0x300 == 0 { (x >> 32) as u8 } else { (x >> 32) as u8 & 3 & (x >> 40) as u8 };
            }
            m[10 + (x >> 50) as usize % 13..].fill(0);
            m[0] &= 15;
            if let Ok(msg) = FromHelper::decode(&m) {
                assert_eq!(msg.encode(), m);
                from += 1;
            }
            if let Ok(msg) = ToHelper::decode(&m) {
                assert_eq!(msg.encode(), m);
                to += 1;
            }
        }
        assert!(from > 100 && to > 100, "{from} {to}");
    }
}

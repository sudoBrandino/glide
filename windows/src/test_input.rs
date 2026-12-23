//! Input for `--bench` from the test hook GLIDE_TEST_INPUT, so a test without a window can check a
//! host's mouse and keyboard: steps separated by spaces, run in order.
//!
//! `move:X,Y` (0–1 over the picture), `down:B` / `up:B` / `click:B` (0 left, 1 right, 2 middle),
//! `wheel:DX,DY` (notches), `key:U` (press and release; `+` joins keys held together, `0xE3+0x28`),
//! `hold:U`, `type:TEXT` (US layout; `_` is a space), `wait:MS`, `release` (ReleaseAll).

use crate::protocol::ClientMsg;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Send(ClientMsg),
    Wait(Duration),
}

fn key(usage: u16, down: bool) -> Step {
    Step::Send(ClientMsg::Key { hid_usage: usage, down })
}

const SHIFT: u16 = 0xE1;

/// The key for a character on the US layout, and whether it needs Shift.
fn us_key(c: char) -> Option<(u16, bool)> {
    const PLAIN: &str = "1234567890\n\u{1b}\u{8}\t -=[]\\\0;'`,./";
    const SHIFTED: &str = "!@#$%^&*()\0\0\0\0\0_+{}|\0:\"~<>?";
    match c {
        'a'..='z' => return Some((c as u16 - 'a' as u16 + 4, false)),
        'A'..='Z' => return Some((c as u16 - 'A' as u16 + 4, true)),
        _ => {}
    }
    let at = |s: &str| s.chars().position(|x| x == c && c != '\0').map(|i| i as u16 + 0x1E);
    at(PLAIN).map(|k| (k, false)).or_else(|| at(SHIFTED).map(|k| (k, true)))
}

pub fn parse(script: &str) -> Result<Vec<Step>, String> {
    let mut out = Vec::new();
    for word in script.split_whitespace() {
        let (name, arg) = word.split_once(':').unwrap_or((word, ""));
        let bad = || format!("bad step {word:?}");
        let pair = || -> Option<(f32, f32)> {
            let (a, b) = arg.split_once(',')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        };
        let usage = |s: &str| s.strip_prefix("0x").map_or_else(|| s.parse().ok(), |h| u16::from_str_radix(h, 16).ok());
        let button = |down| Some(Step::Send(ClientMsg::MouseButton { button: arg.parse().ok()?, down }));
        match name {
            "move" => {
                let (x, y) = pair().ok_or_else(bad)?;
                out.push(Step::Send(ClientMsg::MouseMove { x, y }));
            }
            "wheel" => {
                let (dx, dy) = pair().ok_or_else(bad)?;
                out.push(Step::Send(ClientMsg::MouseWheel { dx, dy }));
            }
            "down" => out.push(button(true).ok_or_else(bad)?),
            "up" => out.push(button(false).ok_or_else(bad)?),
            "click" => out.extend([button(true).ok_or_else(bad)?, button(false).ok_or_else(bad)?]),
            "key" => {
                let keys: Vec<u16> = arg.split('+').map(usage).collect::<Option<_>>().ok_or_else(bad)?;
                out.extend(keys.iter().map(|&u| key(u, true)));
                out.extend(keys.iter().rev().map(|&u| key(u, false)));
            }
            "hold" => out.push(key(usage(arg).ok_or_else(bad)?, true)),
            "type" => {
                for c in arg.replace('_', " ").chars() {
                    let (u, shift) = us_key(c).ok_or_else(bad)?;
                    out.extend(shift.then(|| key(SHIFT, true)));
                    out.extend([key(u, true), key(u, false)]);
                    out.extend(shift.then(|| key(SHIFT, false)));
                }
            }
            "wait" => out.push(Step::Wait(Duration::from_millis(arg.parse().map_err(|_| bad())?))),
            "release" => out.push(Step::Send(ClientMsg::ReleaseAll)),
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

/// Runs the hook's script, if it is set, on a thread of its own.
pub fn start(tx: crate::net::Sender) {
    let Some(script) = crate::util::test_hook("GLIDE_TEST_INPUT") else { return };
    match parse(&script) {
        Err(e) => eprintln!("GLIDE_TEST_INPUT: {e}"),
        Ok(steps) => {
            std::thread::spawn(move || {
                for s in steps {
                    match s {
                        Step::Wait(d) => std::thread::sleep(d),
                        Step::Send(m) => {
                            if tx.send(&m).is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts() {
        let k = |usage, down| Step::Send(ClientMsg::Key { hid_usage: usage, down });
        assert_eq!(
            parse("move:0.5,1 wait:20 key:0xE3+0x28").unwrap(),
            [
                Step::Send(ClientMsg::MouseMove { x: 0.5, y: 1.0 }),
                Step::Wait(Duration::from_millis(20)),
                k(0xE3, true),
                k(0x28, true),
                k(0x28, false),
                k(0xE3, false)
            ]
        );
        assert_eq!(parse("type:a!").unwrap(), [k(4, true), k(4, false), k(SHIFT, true), k(0x1E, true), k(0x1E, false), k(SHIFT, false)]);
        assert!(parse("move:1").is_err() && parse("dance").is_err() && parse("type:é").is_err());
    }

    /// The characters against the HID usage table's US legends.
    #[test]
    fn us_layout() {
        for (c, want) in [('0', (0x27, false)), ('\n', (0x28, false)), (' ', (0x2C, false)), ('-', (0x2D, false)), (';', (0x33, false)), ('/', (0x38, false)), ('_', (0x2D, true)), ('|', (0x31, true)), (':', (0x33, true)), ('?', (0x38, true))] {
            assert_eq!(us_key(c), Some(want), "{c:?}");
        }
    }
}

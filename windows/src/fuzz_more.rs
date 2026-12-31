//! Fuzz targets for what the older ones in `fuzz_tests` leave out: whatever a viewer may send as the host
//! reads it, touch and pen with their state, several displays with their windows, sound with its player,
//! what is found in the network, and the update list.
use crate::displays::DisplayState;
use crate::fuzz_feed::Feed;
use crate::host::displays::SessionDisplays;
use crate::host::pointer::{Contacts, PointerDevice};
use crate::host::stream::{dispatch, dispatch_permitted, Action, StreamAction};
use crate::pointer::{Contact, PenState};
use crate::protocol::{AudioConfig, HostMsg, MacDisplay};
use crate::streams;
use crate::viewer::panes::Panes;
use std::time::{Duration, Instant};

/// A device that takes only what `PointerDevice` promises.
#[derive(Default)]
struct Strict {
    pen_on: Option<u8>,
}

impl PointerDevice for Strict {
    fn touch(&mut self, frame: &[(u8, Contact)]) -> Result<(), String> {
        assert!(!frame.is_empty() && frame.iter().all(|(_, c)| (0.0..=1.0).contains(&c.x) && (0.0..=1.0).contains(&c.y)), "{frame:?}");
        for (i, (_, c)) in frame.iter().enumerate() {
            assert!(frame[..i].iter().all(|(_, o)| o.id != c.id), "{frame:?}");
        }
        Ok(())
    }
    fn pen(&mut self, on: u8, p: &PenState) -> Result<(), String> {
        assert!((0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y) && p.tilt_x.abs() <= 90 && p.tilt_y.abs() <= 90, "{p:?}");
        assert!(self.pen_on.is_none_or(|o| o == on), "on two displays");
        self.pen_on = (p.flags & crate::pointer::PEN_IN_RANGE != 0).then_some(on);
        Ok(())
    }
}

/// A row of a viewer's messages as the host reads them, each with a length byte.
pub(crate) fn viewer_messages(data: &[u8]) {
    let (mut f, mut now) = (Feed(data), Instant::now());
    let mut contacts = Contacts::new(Strict::default());
    let some = crate::cloud::Permissions::default();
    while f.more() {
        let m = f.piece();
        now += Duration::from_millis(u64::from(f.u8()) * 8);
        let _ = dispatch_permitted(m, Some(&some));
        let (on, action) = match dispatch(m) {
            Ok(Action::Stream(StreamAction::Data(on, a))) => {
                assert!(!matches!(*a, Action::Stream(_)), "a stream in a stream");
                (on, *a)
            }
            Ok(a) => (0, a),
            Err(_) => continue,
        };
        if let Action::Input(e) = action {
            use crate::host::stream::InputEvent;
            match e {
                InputEvent::Touch(c) => contacts.touch(on, &c, now).unwrap(),
                InputEvent::Pen(p) => contacts.pen(on, &p, now).unwrap(),
                InputEvent::ReleaseAll => {
                    contacts.release_all().unwrap();
                    assert!(!contacts.any());
                }
                InputEvent::MouseMove { x, y } => assert!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)),
                InputEvent::Wheel { dx, dy, .. } => assert!(dx.is_finite() && dy.is_finite()),
                _ => {}
            }
        }
        contacts.expire(now).unwrap();
    }
}

fn display(f: &mut Feed) -> MacDisplay {
    // Few different ones, so that they meet again.
    let (id, n) = (u32::from(f.u8() % 12), f.u8());
    let edge = [0, 1920, -1920, i32::MIN, i32::MAX, 1, -1, 500];
    let size = [0, 1, 1080, 1920, u16::MAX];
    MacDisplay {
        id,
        flags: n,
        x: edge[usize::from(n % 8)],
        y: edge[usize::from(n / 8 % 8)],
        width: size[usize::from(n % 5)],
        height: size[usize::from(n / 5 % 5)],
        vendor: u32::from(n % 3),
        model: u32::from(n % 2),
        serial: u32::from(n % 4),
        name: ["", "A", "B"][usize::from(n % 3)].into(),
        ..Default::default()
    }
}

/// Displays that come and go: the host's choice, and the viewer's list and windows.
pub(crate) fn displays(data: &[u8]) {
    let (mut f, mut now) = (Feed(data), Instant::now());
    let mut host = SessionDisplays::new(true, vec![display(&mut f)]);
    let (mut panes, mut state) = (Panes::default(), DisplayState::default());
    panes.turn(true);
    while f.more() {
        now += Duration::from_millis(u64::from(f.u8()) * 20);
        let said = match f.u8() % 12 {
            0 | 1 => {
                let list = (0..f.u8() % 40).map(|_| display(&mut f)).collect();
                host.refresh(list)
            }
            2 => host.select(u32::from(f.u8() % 12)),
            3 => host.captured(u32::from(f.u8() % 12)),
            4 => host.pause(),
            5 => {
                host.go_on();
                host.give_up();
                vec![]
            }
            6 => {
                // Straight to the viewer, from a host that keeps no rules.
                let list = (0..f.u8() % 40).map(|_| display(&mut f)).collect();
                vec![HostMsg::DisplayList { streamed: u32::from(f.u8() % 12), selected: u32::from(f.u8() % 12), displays: list }]
            }
            7 => {
                panes.on_caps(f.u8());
                vec![]
            }
            8 | 9 => {
                panes.on_state(f.u8() % 12, f.u8() & 1 == 1, u32::from(f.u8() % 12), f.u8() % 8, now);
                panes.on_picture(f.u8() % 12);
                vec![]
            }
            10 => {
                match (f.u8() % 4, panes.pane_of(u32::from(f.u8() % 12))) {
                    (0, _) => panes.lost(),
                    (1, _) => drop(panes.show(u32::from(f.u8() % 12))),
                    (2, Some(p)) => panes.focus(p),
                    (_, Some(p)) => drop(panes.close(&p)),
                    _ => panes.turn(f.u8() & 1 == 1),
                }
                vec![]
            }
            _ => {
                let rects: Vec<_> = state.displays.iter().take(4).map(streams::Rect::of).collect();
                assert_eq!(streams::arrange(&rects, &rects[..rects.len().min(3)]).len(), rects.len());
                vec![]
            }
        };
        for m in said {
            let m = HostMsg::decode(m.encode()).expect("its own message");
            if let HostMsg::DisplayList { streamed, selected, displays } = m {
                panes.on_displays(streamed, &displays);
                state.apply_list(streamed, selected, displays);
            }
        }
        for m in panes.next((1920, 1080), now) {
            assert!(streams::Msg::decode(&m.encode(), streams::From::Viewer).is_some(), "{m:?}");
        }
        for (p, _) in panes.places() {
            let (x, y) = (f64::from(f.u8()) / 64.0 - 1.0, f64::from(f.u8()) / 64.0 - 1.0);
            if let Some((_, x, y)) = panes.position(&p, x, y) {
                assert!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y), "{x} {y}");
            }
        }
        let _ = (panes.shows_one(), panes.main_open(), panes.possible());
        let _ = (host.target(), host.needs_switch(), host.switching(), state.cycle(1), state.cycle(-1));
    }
}

/// Sound in any format, order and time, as it plays: the viewer's, and the host's from a microphone.
pub(crate) fn sound(data: &[u8]) {
    use crate::audio::{player::Player, JitterParams};
    let (mut f, p) = (Feed(data), Player::new(JitterParams::default(), false));
    let (mut now, mut seq, mut at, mut channels) = (1_000_000u64, 0u32, 0u64, 2usize);
    let mut out = vec![0f32; 4096 * 8];
    while f.more() {
        match f.u8() % 8 {
            0 => {
                let rate = [0, 1, 7999, 8000, 44_100, 48_000, 96_000, 192_000, u32::MAX][usize::from(f.u8() % 9)];
                let c = AudioConfig { codec: f.u8() % 4, sample_rate: rate, channels: f.u8() % 10, frame_samples: [0, 1, 480, 960, u16::MAX][usize::from(f.u8() % 5)] };
                if let Some((_, ch)) = p.on_config(&c) {
                    channels = ch.into();
                }
            }
            1..=3 => {
                let pcm = vec![f.u8(); usize::from(f.u8()) * 2 * channels];
                p.on_frame(seq, at, &pcm, now);
                (seq, at) = (seq.wrapping_add(1), at.saturating_add(10_000));
            }
            4 => {
                (seq, at) = (f.number() as u32, f.number());
                p.on_frame(seq, at, f.piece(), now);
            }
            5 => now += f.span(),
            6 => p.set_muted(f.u8() & 1 == 1),
            _ => {
                let n = usize::from(f.u16() % 4096);
                let mut jb = p.buffer();
                let n = n * jb.channels();
                jb.pull(&mut out[..n], now);
                assert!(out[..n].iter().all(|s| s.is_finite()), "not a sample");
                assert!(jb.queue_ms(now).is_finite() && jb.level_ms() < 5000.0, "{} ms wait", jb.level_ms());
            }
        }
    }
}

/// Payloads of a list that is signed: what is behind the signature has to be sound, too. And a list as it comes.
pub(crate) fn update_list(data: &[u8]) {
    use crate::update::{list, version::Version};
    use std::sync::OnceLock;
    static KEYS: OnceLock<(ed25519_dalek::SigningKey, list::Keys)> = OnceLock::new();
    let (key, keys) = KEYS.get_or_init(|| {
        let pair = [[7; 32], [8; 32]].map(|b| ed25519_dalek::SigningKey::from_bytes(&b));
        let text: String = pair.iter().enumerate().map(|(i, k)| format!("k{i} {}\n", base64(k.verifying_key().as_bytes()))).collect();
        let keys = list::Keys::parse(&text);
        assert!(keys.complete());
        (pair[0].clone(), keys)
    });
    use ed25519_dalek::Signer;
    let _ = list::open(data, keys);
    static PAIRS: OnceLock<list::Keys> = OnceLock::new();
    let pairs = PAIRS.get_or_init(|| {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../docs/update-vectors.json")).unwrap();
        let file = crate::update::tests::unbase64(v["paired"]["key_files"][0]["data"].as_str().unwrap());
        list::Keys::parse_pairs(std::str::from_utf8(&file).unwrap())
    });
    let _ = list::open(data, pairs);
    let signature = key.sign(&[b"glide-update-v1\n", data].concat());
    let signed = [b"glide-update-v1 ", base64(&signature.to_bytes()).as_bytes(), b"\n", data].concat();
    if let Ok(l) = list::open(&signed, keys) {
        let _ = list::newer(&l, "1.0.0", &list::Seen::default(), 1_800_000_000);
        for d in &l.files {
            assert!(d.name.starts_with("Glide-") && !d.name.contains(['/', '\\']), "{d:?}");
        }
    }
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = (Version::parse(s), list::Keys::parse(s), list::Keys::parse_pairs(s), crate::update::get::redirect("https://github.com/a/b", s));
    }
    let m = list::Member { name: "Glide.exe".into(), size: 100_000, sha256: [0; 32] };
    let _ = crate::update::zip::take(data, &m);
}

fn base64(b: &[u8]) -> String {
    crate::seckey::agent::base64(b, true)
}

/// `cargo test` runs every target on mutated samples and on noise, like `fuzz_tests`.
#[cfg(test)]
mod seeded {
    use super::*;
    use crate::fuzz_tests::{fuzz_rng, guard, iters, json, mutate};
    use crate::util::unhex;

    /// Every `hex`, `bytes`, … in the test vectors.
    fn all_hex(v: &serde_json::Value, out: &mut Vec<Vec<u8>>) {
        match v {
            serde_json::Value::String(s) if s.len() >= 2 && s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit()) => out.push(unhex(s)),
            serde_json::Value::Array(a) => a.iter().for_each(|v| all_hex(v, out)),
            serde_json::Value::Object(o) => o.values().for_each(|v| all_hex(v, out)),
            _ => {}
        }
    }
    fn samples(docs: &[&str]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        docs.iter().for_each(|d| all_hex(&json(d), &mut out));
        assert!(out.len() > 10);
        out
    }

    /// `f` on `rounds` changed samples.
    fn each(name: &str, target: u64, samples: &[Vec<u8>], rounds: usize, f: fn(&[u8])) {
        let (mut rng, _seed) = fuzz_rng(target);
        for _ in 0..rounds {
            let m = mutate(&samples[rng.below(samples.len())], &mut rng, samples);
            guard(name, &m, || f(&m));
        }
    }
    /// `f` on `rounds` rows of steps: noise, and what came before with a few changes.
    fn steps(name: &str, target: u64, rounds: usize, f: fn(&[u8])) {
        let (mut rng, _seed) = fuzz_rng(target);
        let mut last: Vec<Vec<u8>> = Vec::new();
        for i in 0..rounds {
            let m = if i % 3 == 0 || last.is_empty() {
                // Small numbers more often: steps and what they need.
                (0..rng.below(1500)).map(|_| (rng.next() >> 56 >> rng.below(6)) as u8).collect()
            } else {
                mutate(&last[rng.below(last.len())], &mut rng, &last)
            };
            guard(name, &m, || f(&m));
            if last.len() == 32 {
                last.swap_remove(rng.below(32));
            }
            last.push(m);
        }
    }

    #[test]
    fn fuzz_udp_receiver() {
        steps("udp::Receiver", 30, iters() / 20, crate::udp::fuzz::receiver);
    }
    #[test]
    fn fuzz_udp_sender() {
        steps("udp::Sender", 31, iters() / 60, crate::udp::fuzz::sender);
    }
    #[test]
    fn fuzz_away_tunnel() {
        steps("away::Tunnel", 32, iters() / 30, crate::away::fuzz::tunnel);
    }
    #[test]
    fn fuzz_displays() {
        steps("displays", 33, iters() / 10, displays);
    }
    #[test]
    fn fuzz_sound() {
        steps("sound", 34, iters() / 5, sound);
    }
    #[test]
    fn fuzz_paste() {
        steps("paste", 40, iters() / 20, crate::paste::fuzz::paste);
    }

    #[test]
    fn fuzz_udp_wire() {
        each("udp::wire", 35, &samples(&[include_str!("../../docs/udp-vectors.json")]), iters() * 4, crate::udp::fuzz::wire);
    }
    #[test]
    fn fuzz_away_outside() {
        let mut all = samples(&[include_str!("../../docs/away-vectors.json")]);
        let v = json(include_str!("../../docs/away-vectors.json"));
        all.extend(v["links"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap().as_bytes().to_vec()));
        // STUN answers (RFC 5769).
        let head = "0101001c2112a442b7e7a701bc34d686fa87dfae";
        all.extend([format!("{head}00200008000 1a147e112a643").replace(' ', ""), format!("{head}0001000800018055c0000201")].map(|s| unhex(&s)));
        each("away::outside", 36, &all, iters() / 6, crate::away::fuzz::outside);
    }
    #[test]
    fn fuzz_viewer_messages() {
        let docs = [
            include_str!("../../docs/input-vectors.json"),
            include_str!("../../docs/stream-vectors.json"),
            include_str!("../../docs/test-vectors-rust.json"),
            include_str!("../../docs/power-vectors.json"),
            include_str!("../../docs/pad-vectors.json"),
            include_str!("../../docs/sound-vectors.json"),
        ];
        let one: Vec<Vec<u8>> = samples(&docs).into_iter().filter(|m| m.len() < 250).collect();
        let (mut rng, _seed) = fuzz_rng(37);
        for _ in 0..iters() {
            // A few messages in a row, each with its length and the time after it.
            let row: Vec<u8> = (0..1 + rng.below(6))
                .flat_map(|_| {
                    let m = &one[rng.below(one.len())];
                    let mut m = if rng.below(2) == 0 { mutate(m, &mut rng, &one) } else { m.clone() };
                    m.truncate(255);
                    [&[m.len() as u8][..], &m, &[rng.next() as u8]].concat()
                })
                .collect();
            guard("viewer messages", &row, || viewer_messages(&row));
        }
    }
    #[test]
    fn fuzz_update_list() {
        let v = json(include_str!("../../docs/update-vectors.json"));
        let mut all: Vec<Vec<u8>> = Vec::new();
        for c in v["cases"].as_array().unwrap().iter().chain(v["mac_zips"].as_array().unwrap()) {
            let Some(data) = c["data"].as_str().filter(|d| !d.is_empty()) else { continue };
            let data = crate::update::tests::unbase64(data);
            // What is behind the signature is signed anew.
            let from = if data.starts_with(b"glide-update") { data.iter().position(|b| *b == b'\n').map_or(0, |n| n + 1) } else { 0 };
            all.push(data[from..].to_vec());
        }
        assert!(all.len() > 60, "{}", all.len());
        for c in v["paired"]["cases"].as_array().unwrap().iter().chain(v["paired"]["key_files"].as_array().unwrap()) {
            if let Some(data) = c["data"].as_str().filter(|s| !s.is_empty()) {
                all.push(crate::update::tests::unbase64(data));
            }
        }
        each("update list", 38, &all, iters() / 40, update_list);
    }
}

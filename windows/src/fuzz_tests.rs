//! Seeded mutation fuzzing of every decoder that sees bytes from the host (or from any peer before
//! authentication), run by plain `cargo test` on every platform. The Swift counterpart is
//! `mac/Sources/glide-selftest/FuzzTests.swift`.
//!
//! Corpus: the records, handshake flights and payloads in `docs/test-vectors*.json`, the messages
//! and paths in `docs/file-transfer-vectors.json`, the reference encodings of PROTOCOL.md §3–6
//! and the bundled video clips. Each input is mutated (bit flips, boundary integers, special
//! floats, truncation, insertion, splicing) and fed to the decoders. The property is "returns Ok
//! or Err", never a panic; decoded messages must re-encode to something that decodes again, and
//! sanitized file names must be safe.
//!
//! Deterministic: `GLIDE_FUZZ_SEED` and `GLIDE_FUZZ_ITERS` reproduce or extend a run (a blank seed
//! counts as unset). A panic in a decoder prints the seed, the target and the input (hex) before
//! it unwinds; any other failure in a fuzz test prints the seed with that test's output.

use crate::annexb;
use crate::audio::{JitterBuffer, JitterParams};
use crate::clipboard;
use crate::crypto::Opener;
use crate::files;
use crate::handshake::{self, HostHandshake, HostInfo, ViewerHandshake, ViewerInfo};
use crate::protocol::*;
use crate::util::{hex, unhex};
use std::io::Write as _;
use x25519_dalek::StaticSecret;

/// SplitMix64: tiny, seedable, identical to the Swift harness.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        if n <= 1 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
    fn byte(&mut self) -> u8 {
        self.next() as u8
    }
}

/// Integers at the edges of every field width (lengths, counts, sizes, offsets).
const BOUNDARY_INTS: [u64; 18] = [
    0,
    1,
    2,
    0x7F,
    0x80,
    0xFF,
    0x100,
    0x7FFF,
    0x8000,
    0xFFFF,
    0x1_0000,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFFF,
    0x1_0000_0000,
    0x7FFF_FFFF_FFFF_FFFF,
    0x8000_0000_0000_0000,
    u64::MAX,
];
/// f32 specials for coordinates, scales and deltas.
const BOUNDARY_FLOATS: [f32; 12] = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN, f32::MIN_POSITIVE, 1e-45, 1e30, -1e30, 0.0, -0.0, 1.0];

pub(crate) fn mutate(input: &[u8], rng: &mut Rng, corpus: &[Vec<u8>]) -> Vec<u8> {
    let mut b = input.to_vec();
    for _ in 0..=rng.below(4) {
        match rng.below(10) {
            0 if !b.is_empty() => {
                let i = rng.below(b.len());
                b[i] ^= 1 << rng.below(8);
            }
            1 if !b.is_empty() => {
                let i = rng.below(b.len());
                b[i] = rng.byte();
            }
            2 if !b.is_empty() => {
                let width = [1, 2, 4, 8][rng.below(4)];
                let v = BOUNDARY_INTS[rng.below(BOUNDARY_INTS.len())];
                let at = rng.below(b.len());
                for k in 0..width {
                    if let Some(x) = b.get_mut(at + k) {
                        *x = (v >> (8 * k)) as u8;
                    }
                }
            }
            3 if !b.is_empty() => {
                let bits = BOUNDARY_FLOATS[rng.below(BOUNDARY_FLOATS.len())].to_bits();
                let at = rng.below(b.len());
                for k in 0..4 {
                    if let Some(x) = b.get_mut(at + k) {
                        *x = (bits >> (8 * k)) as u8;
                    }
                }
            }
            4 => {
                let n = rng.below(b.len() + 1);
                b.truncate(n);
            }
            5 => {
                let at = rng.below(b.len() + 1);
                let n = 1 + rng.below(16);
                let ins: Vec<u8> = (0..n).map(|_| rng.byte()).collect();
                b.splice(at..at, ins);
            }
            6 if !b.is_empty() => {
                let at = rng.below(b.len());
                let n = 1 + rng.below(16.min(b.len() - at));
                b.drain(at..at + n);
            }
            7 if !b.is_empty() => {
                let at = rng.below(b.len());
                let n = 1 + rng.below(32.min(b.len() - at));
                let dup = b[at..at + n].to_vec();
                let to = rng.below(b.len() + 1);
                b.splice(to..to, dup);
            }
            8 if !corpus.is_empty() => {
                let o = &corpus[rng.below(corpus.len())];
                let keep = rng.below(b.len() + 1);
                let tail = rng.below(o.len() + 1);
                b.truncate(keep);
                b.extend_from_slice(&o[o.len() - tail..]);
            }
            9 if !b.is_empty() => b[0] = rng.byte(),
            _ => b.push(rng.byte()),
        }
    }
    b
}

/// `GLIDE_FUZZ_SEED`, if set to something other than blank (blank means unset, as in the Swift
/// harness and as `workflow_dispatch` passes an empty input).
fn seed_override(var: Option<String>) -> Option<u64> {
    let v = var?;
    let v = v.trim();
    (!v.is_empty()).then(|| v.parse().unwrap_or_else(|_| panic!("invalid GLIDE_FUZZ_SEED {v:?}")))
}

pub(crate) fn seed() -> u64 {
    static SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SEED.get_or_init(|| {
        let seed = seed_override(std::env::var("GLIDE_FUZZ_SEED").ok())
            .unwrap_or_else(|| { let mut bytes = [0u8; 8]; getrandom::fill(&mut bytes).expect("random fuzz seed"); u64::from_le_bytes(bytes) });
        // Straight to the process's stderr: `eprintln!` would land in the output captured for
        // whichever test got here first, shown only if that one test fails.
        let _ = writeln!(std::io::stderr(), "GLIDE_FUZZ_SEED={seed}");
        seed
    })
}

/// Reports the seed when a fuzz test fails outside `guard` (a plain assert, a mutator bug). It
/// prints from the failing test's thread while it unwinds, so the harness shows the line with
/// that test's captured output.
pub(crate) struct SeedOnPanic;

impl Drop for SeedOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("fuzz test failed; reproduce with GLIDE_FUZZ_SEED={}", seed());
        }
    }
}

/// The RNG for one fuzz target (`target` keeps them independent), and the guard that reports
/// the seed if the test fails. Keep the guard alive for the whole test: `let (rng, _seed) = …`.
pub(crate) fn fuzz_rng(target: u64) -> (Rng, SeedOnPanic) {
    (Rng::new(seed() ^ target), SeedOnPanic)
}

pub(crate) fn iters() -> usize {
    std::env::var("GLIDE_FUZZ_ITERS").ok().and_then(|s| s.parse().ok()).unwrap_or(3000)
}

/// Runs `f`; on a panic, reports the target, seed and input before failing the test.
pub(crate) fn guard<T>(target: &str, input: &[u8], f: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(e) => {
            let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            let shown = &input[..input.len().min(256)];
            let more = if input.len() > shown.len() { format!("… ({} bytes)", input.len()) } else { String::new() };
            panic!("fuzz: {target} panicked ({why}) on input {}{more} (GLIDE_FUZZ_SEED={})", hex(shown), seed());
        }
    }
}

pub(crate) fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap()
}

struct Transcripts {
    records: Vec<Vec<u8>>,
    bodies: Vec<Vec<u8>>,
    preambles: Vec<Vec<u8>>,
    msg1: Vec<Vec<u8>>,
    msg2: Vec<Vec<u8>>,
    msg3: Vec<Vec<u8>>,
    payload2: Vec<Vec<u8>>,
    payload3: Vec<Vec<u8>>,
}

fn transcripts() -> Transcripts {
    let mut t = Transcripts {
        records: vec![],
        bodies: vec![],
        preambles: vec![],
        msg1: vec![],
        msg2: vec![],
        msg3: vec![],
        payload2: vec![],
        payload3: vec![],
    };
    for doc in [include_str!("../../docs/test-vectors.json"), include_str!("../../docs/test-vectors-rust.json")] {
        for s in json(doc)["sessions"].as_array().unwrap() {
            let h = |k: &str| unhex(s[k].as_str().unwrap());
            for r in s["records"].as_array().unwrap() {
                t.records.push(unhex(r["plaintext"].as_str().unwrap()));
                t.bodies.push(unhex(r["record"].as_str().unwrap())[4..].to_vec());
            }
            t.preambles.push(h("client_preamble"));
            t.msg1.push(h("msg1"));
            t.msg2.push(h("msg2"));
            t.msg3.push(h("msg3"));
            t.payload2.push(h("msg2_payload"));
            t.payload3.push(h("msg3_payload"));
        }
    }
    t
}

fn tiny_png() -> Vec<u8> {
    let img = clipboard::Rgba { w: 3, h: 2, px: (0..24).map(|i| (i * 11) as u8).collect() };
    clipboard::rgba_to_png(&img).unwrap()
}

/// One of every message either side sends, plus the reference encodings of PROTOCOL.md.
fn message_corpus() -> Vec<Vec<u8>> {
    let mut v = transcripts().records;
    for doc in [include_str!("../../docs/file-transfer-vectors.json"), include_str!("../../docs/display-vectors.json"), include_str!("../../docs/sk-vectors.json"), include_str!("../../docs/usb-vectors.json"), include_str!("../../docs/pad-vectors.json"), include_str!("../../docs/stream-vectors.json"), include_str!("../../docs/power-vectors.json"), include_str!("../../docs/sound-vectors.json")] {
        let doc = json(doc);
        for m in doc["messages"].as_array().into_iter().chain(doc["view_sizes"].as_array()).flatten() {
            v.push(unhex(m["hex"].as_str().unwrap()));
        }
    }
    let cfg = VideoConfig { width: 1920, height: 1080, codec: Codec::Hevc, chroma: 0, color: 0, scale: 2.0 };
    let host = [
        HostMsg::AuthResult { code: 0 },
        HostMsg::PairReveal { nonce: [7; 32] },
        HostMsg::ServerHello { version: 2, host_name: "host".into(), config: cfg },
        HostMsg::VideoConfig(cfg),
        HostMsg::SharpLayerConfig(VideoConfig { chroma: 1, ..cfg }),
        HostMsg::Pong { client_time_us: 1, host_time_us: 2 },
        HostMsg::VideoFrame { frame_id: 7, capture_time_us: 9, flags: FRAME_FLAG_RECTS, rects: Some(vec![Rect { x: 0, y: 16, w: 32, h: 48 }]), data: vec![0, 0, 0, 1, 0x26, 1] },
        HostMsg::CursorPos { x: 0.5, y: 0.5, visible: true },
        HostMsg::CursorShape { shape_id: 3, w: 2, h: 2, hot_x: 1, hot_y: 1, bgra: vec![0; 16] },
        HostMsg::CursorShapeRef { shape_id: 3 },
        HostMsg::Clipboard(ClipboardData { seq: 1, text: Some("hi\n".into()), png: Some(tiny_png()), ..Default::default() }),
        HostMsg::Clipboard(ClipboardData { seq: 2, text: Some("hi".into()), html: Some("<b style=\"color:red\">hi</b>".into()), rtf: Some(b"{\\rtf1 \\b hi}".to_vec()), ..Default::default() }),
        HostMsg::ClipboardCaps { formats: 0x3F, max_bytes: 16 << 20 },
        HostMsg::AudioConfig(AudioConfig { codec: 1, sample_rate: 48000, channels: 2, frame_samples: 480 }),
        HostMsg::AudioFrame { seq: 7, capture_time_us: 1_000_000, data: vec![1, 0, 0xFF, 0xFF, 0xFF, 0x7F, 0, 0x80] },
        HostMsg::DisplayInfo { preference: 0, mode_w: 1920, mode_h: 1080, hidpi: true },
    ];
    v.extend(host.iter().map(HostMsg::encode));
    for h in [
        "81 07000000 40420f0000000000 01 dc050000 40060000 48260000 ac260000 74270000",
        "05048007380401",
        "16 03",
        "80 01",
        "82 7800 01 f82a0000 b0040000 2c010000 08070000 90010000 f41a0000 60540000 ffffffff",
        "100000803e0000403f",
    ] {
        v.push(unhex(&h.replace(' ', "")));
    }
    v
}

/// Every sanitized component must be usable as one path element on Windows and macOS.
fn component_is_safe(c: &str) -> bool {
    !c.is_empty()
        && c != "."
        && c != ".."
        && c.len() <= 201 // 200 + the "_" of §6.3 step 5
        && !c.ends_with('.')
        && !c.ends_with(' ')
        && !c.chars().any(|ch| (ch as u32) < 0x20 || ch == '\u{7f}' || "/\\:*?\"<>|".contains(ch))
}

#[test]
fn fuzz_host_messages() {
    let corpus = message_corpus();
    let (mut rng, _seed) = fuzz_rng(0);
    let (mut decoded, n) = (0usize, iters() * 8);
    let limits = files::Limits::default();
    let mut displays = crate::displays::DisplayState::default();
    for _ in 0..n {
        let m = mutate(&corpus[rng.below(corpus.len())], &mut rng, &corpus);
        guard("HostMsg::decode", &m, || {
            if let Ok(h) = HostMsg::decode(m.clone()) {
                decoded += 1;
                if !matches!(h, HostMsg::Unknown { .. }) {
                    assert!(HostMsg::decode(h.encode()).is_ok(), "re-encoded {h:?} doesn't decode");
                }
                match &h {
                    HostMsg::File(FileMsg::Offer { id, total_bytes, files }) => {
                        if let Ok(rel) = files::validate_offer(*id, *total_bytes, files, &limits, true) {
                            for comps in rel {
                                assert!(!comps.is_empty() && comps.len() <= 32 && comps.iter().all(|c| component_is_safe(c)), "unsafe accepted path {comps:?}");
                            }
                        }
                    }
                    HostMsg::DisplayList { streamed, selected, displays: list } => {
                        let remembered = list.first().map(crate::displays::DisplayIdentity::of);
                        displays.apply_list(*streamed, *selected, list.clone());
                        let _ = (displays.cycle(1), displays.cycle(-1), displays.position(*streamed), displays.name(*selected));
                        let _ = crate::displays::restore_choice(remembered.as_ref(), &displays);
                        for (i, d) in displays.displays.iter().enumerate() {
                            let _ = crate::displays::label(d, i + 1);
                        }
                    }
                    HostMsg::DisplayChanged { display_id, reason, requested } => {
                        let _ = crate::displays::remember_after(&displays, *display_id, *reason, *requested);
                        let _ = crate::displays::changed_toast(&displays, *display_id, *reason, *requested, false);
                    }
                    HostMsg::Clipboard(c) => {
                        if let Some(p) = &c.png {
                            if clipboard::png_refusal(p).is_none() {
                                let _ = clipboard::png_to_rgba(p);
                            }
                        }
                    }
                    _ => {}
                }
            }
        });
        guard("ClientMsg::decode", &m, || {
            if let Ok(c) = ClientMsg::decode(&m) {
                decoded += 1;
                assert!(ClientMsg::decode(&c.encode()).is_ok(), "re-encoded {c:?} doesn't decode");
            }
        });
        guard("SkMsg::decode", &m, || {
            if let Ok(k) = crate::seckey::SkMsg::decode(&m) {
                decoded += 1;
                assert!(crate::seckey::SkMsg::decode(&k.encode()).is_ok(), "re-encoded {k:?} doesn't decode");
            }
        });
        guard("streams::Msg::decode", &m, || {
            use crate::streams::{From, Msg};
            for side in [From::Host, From::Viewer] {
                if let Some(s) = Msg::decode(&m, side) {
                    decoded += 1;
                    assert_eq!(s.encode(), m);
                    if let Msg::Data { inner, .. } = s {
                        assert!(!crate::streams::is_ours(inner), "an envelope in an envelope");
                        let _ = crate::host::stream::dispatch(&m);
                    }
                }
            }
        });
        guard("UsbMsg::decode", &m, || {
            if let Ok(u) = crate::usb::UsbMsg::decode(&m) {
                decoded += 1;
                assert!(crate::usb::UsbMsg::decode(&u.encode()).is_ok(), "re-encoded {u:?} doesn't decode");
            }
        });
    }
    assert!(decoded > n / 8, "only {decoded} of {n} mutated messages decoded: corpus or mutator broken");
}

#[test]
fn fuzz_handshake() {
    let t = transcripts();
    let all: Vec<Vec<u8>> = [&t.preambles, &t.msg1, &t.msg2, &t.msg3].into_iter().flatten().cloned().collect();
    let (mut rng, _seed) = fuzz_rng(1);
    let identity = StaticSecret::from([0x42; 32]);
    for i in 0..iters() {
        let k = rng.below(t.msg1.len());
        let pre = if rng.below(4) == 0 { mutate(&t.preambles[k], &mut rng, &all) } else { t.preambles[k].clone() };
        guard("parse_client_preamble", &pre, || {
            let _ = handshake::parse_client_preamble(&pre);
        });
        let version = if i % 2 == 0 { handshake::VERSION } else { handshake::HFS_VERSION };
        let hp = mutate(&handshake::host_preamble(version, 0), &mut rng, &all);
        guard("parse_host_preamble", &hp, || {
            if let Ok(a) = <[u8; handshake::HOST_PREAMBLE_LEN]>::try_from(hp.as_slice()) {
                let _ = handshake::parse_host_preamble(&a);
            }
        });
        let p2 = mutate(&t.payload2[k], &mut rng, &all);
        guard("HostInfo::decode", &p2, || {
            let _ = HostInfo::decode(&p2);
        });
        let p3 = mutate(&t.payload3[k], &mut rng, &all);
        guard("ViewerInfo::decode", &p3, || {
            let _ = ViewerInfo::decode(&p3);
        });
        // Keep the legacy corpus alongside the paired, framed exchanges below.
        let m2 = mutate(&t.msg2[k], &mut rng, &all);
        guard("ViewerHandshake::read_msg2", &m2, || {
            let mut v = ViewerHandshake::new(identity.clone(), "fuzz", None, None);
            let _ = v.first_flight();
            assert_eq!(v.read_selection(&handshake::host_preamble(2, 0)), Ok((2, None)));
            let _ = v.read_msg2(&m2, 2);
        });
        // Host engine (tests/tooling): mutated msg1, or a real msg1 followed by a mutated msg3.
        let m1 = if rng.below(2) == 0 { mutate(&t.msg1[k], &mut rng, &all) } else { t.msg1[k].clone() };
        let m3 = mutate(&t.msg3[k], &mut rng, &all);
        guard("HostHandshake", &[m1.as_slice(), &m3].concat(), || {
            if let Ok(mut h) = HostHandshake::read_first(identity.clone(), &pre, &m1, None, None) {
                let _ = h.write_msg2(1);
                let _ = h.read_msg3(&m3);
            }
        });
        // Records: no mutation of a real record may authenticate under a random key, or panic.
        let body = &t.bodies[rng.below(t.bodies.len())];
        let mb = mutate(body, &mut rng, &t.bodies);
        guard("Opener::open", &mb, || {
            let mut o = Opener::new(&[rng.byte(); 32]);
            assert!(mb == *body || o.open(&mb).is_err(), "forged record accepted");
        });
        // Framed record reader: arbitrary length prefixes.
        let framed = mutate(&unhex(&format!("{:08x}", 0x11000000u32)), &mut rng, &t.bodies);
        guard("Opener::read_record_max", &framed, || {
            let mut o = Opener::new(&[1; 32]);
            let _ = o.read_record_max(&mut std::io::Cursor::new(&framed), &mut Vec::new(), 64 * 1024);
        });
    }
}

const FRAME_CASES: usize = 8;

/// Keep some mutations inside the body so that validation reaches the handshake
/// engine. Change the declared length independently, without resizing to match it.
pub(crate) fn mutate_handshake_frame(frame: &[u8], round: usize, rng: &mut Rng) -> Vec<u8> {
    let len = frame.len() - 2;
    assert_eq!(u16::from_le_bytes([frame[0], frame[1]]) as usize, len);
    let mut wire = frame.to_vec();
    match round % FRAME_CASES {
        0 | 4 => wire[2 + rng.below(len)] ^= 1 << rng.below(8),
        1 => wire[..2].copy_from_slice(&((len - 1) as u16).to_le_bytes()),
        2 => wire[..2].copy_from_slice(&((len + 1) as u16).to_le_bytes()),
        3 => wire.truncate(rng.below(frame.len())),
        5 => wire[..2].copy_from_slice(&(rng.next() as u16).to_le_bytes()),
        6 => return mutate(frame, rng, &[]),
        _ => {} // A valid frame must still get through.
    }
    wire
}

/// Check the production reader's result *and* how much of the input it consumed.
fn check_handshake_frame(
    wire: &[u8],
    exact: Option<usize>,
    read: impl FnOnce(&mut &[u8]) -> std::io::Result<Vec<u8>>,
) -> Option<Vec<u8>> {
    use std::io::ErrorKind::{InvalidData, UnexpectedEof};
    let mut rest = wire;
    let result = read(&mut rest);
    let Some(header) = wire.first_chunk::<2>() else {
        assert_eq!(result.unwrap_err().kind(), UnexpectedEof);
        return None;
    };
    let n = usize::from(u16::from_le_bytes(*header));
    let body = &wire[2..];
    if !exact.map_or(n <= handshake::MAX_HANDSHAKE_MSG, |expected| n == expected) {
        assert_eq!(result.unwrap_err().kind(), InvalidData);
        assert_eq!(rest, body, "invalid length consumed body bytes");
        return None;
    }
    if body.len() < n {
        assert_eq!(result.unwrap_err().kind(), UnexpectedEof);
        return None;
    }
    let msg = result.unwrap();
    assert_eq!(msg, body[..n]);
    assert_eq!(rest, &body[n..]);
    Some(msg)
}

#[test]
fn fuzz_handshake_frames() {
    use handshake::{
        read_bounded_frame, read_fixed_frame, read_msg2_frame, CLIENT_PREAMBLE_LEN, HFS_MSG1_LEN, HFS_MSG2_LEN, HFS_VERSION,
        HOST_PREAMBLE_LEN, TRIAL_MSG1_LEN, VERSION,
    };
    let (mut rng, _seed) = fuzz_rng(0x4846);
    // Generate matching peers so mutations late in msg2 reach the corresponding
    // decoder. Budget these like fuzz_sign_in, which also does complete exchanges.
    for round in 0..iters().div_ceil(30) {
        for version in [VERSION, HFS_VERSION] {
            let mut v = ViewerHandshake::new(StaticSecret::from([1; 32]), "fuzz", None, None);
            let offer = v.first_flight();
            let (pre, trial) = offer.split_at(CLIENT_PREAMBLE_LEN);
            let wire = mutate_handshake_frame(trial, round, &mut rng);
            guard("trial msg1", &wire, || {
                let _ = check_handshake_frame(&wire, Some(TRIAL_MSG1_LEN), |r| read_fixed_frame(r, TRIAL_MSG1_LEN));
            });
            let start = if version == VERSION { HostHandshake::read_first_legacy } else { HostHandshake::read_first };
            let host = || start(StaticSecret::from([2; 32]), pre, &trial[2..], None, None).unwrap();
            let mut h = host();
            let selection = handshake::host_preamble(version, handshake::ST_OK);
            let (selected, extra) = v.read_selection(&selection).unwrap();
            assert_eq!(selected, version);
            if let Some(first) = extra {
                assert_eq!(h.hfs_selection(), Some(selection));
                let wire = mutate_handshake_frame(&first, round, &mut rng);
                guard("XXhfs msg1", &wire, || {
                    if let Some(msg) = check_handshake_frame(&wire, Some(HFS_MSG1_LEN), |r| read_fixed_frame(r, HFS_MSG1_LEN)) {
                        let mut other = host();
                        if other.read_hfs_msg1(&msg).is_ok() {
                            let _ = other.write_msg2(0);
                        }
                    }
                });
                // Keep the original exchange valid for the independent msg2 mutation.
                h.read_hfs_msg1(&first[2..]).unwrap();
            }
            let reply = h.write_msg2(0).unwrap();
            let second = if version == VERSION { &reply[HOST_PREAMBLE_LEN..] } else { &reply[..] };
            let wire = mutate_handshake_frame(second, round, &mut rng);
            let authenticated = guard("ViewerHandshake framed msg2", &wire, || {
                let exact = (version == HFS_VERSION).then_some(HFS_MSG2_LEN);
                let Some(msg) = check_handshake_frame(&wire, exact, |r| read_msg2_frame(r, version)) else { return false };
                let ok = v.read_msg2(&msg, version).is_ok();
                assert_eq!(ok, msg == second[2..]);
                ok
            });
            if authenticated {
                let third = v.write_msg3(0);
                // Each cycle has an unchanged msg2, so walk msg3 cases one cycle at a time.
                let wire = mutate_handshake_frame(&third, round / FRAME_CASES, &mut rng);
                guard("HostHandshake framed msg3", &wire, || {
                    if let Some(msg) = check_handshake_frame(&wire, None, |r| read_bounded_frame(r)) {
                        assert_eq!(h.read_msg3(&msg).is_ok(), msg == third[2..]);
                    }
                });
            }
        }
    }
}

#[test]
fn fuzz_file_names() {
    let v = json(include_str!("../../docs/file-transfer-vectors.json"));
    let paths: Vec<Vec<u8>> = v["paths"].as_array().unwrap().iter().map(|p| p["in"].as_str().unwrap().as_bytes().to_vec()).collect();
    let alphabet = [
        "/", "\\", ".", "..", ":", " ", "\0", "\u{1f}", "\u{7f}", "C:", "con", "CON.txt", "lpt\u{b9}", "a", "é", "e\u{301}", "\u{202e}", "\u{200b}", "\u{feff}", "*", "?",
        "\"", "<", ">", "|", "~", "%2e", "日本", "😀",
    ];
    let long = "x".repeat(120);
    let (mut rng, _seed) = fuzz_rng(2);
    for _ in 0..iters() * 2 {
        let p = if rng.below(2) == 0 {
            String::from_utf8_lossy(&mutate(&paths[rng.below(paths.len())], &mut rng, &paths)).into_owned()
        } else {
            (0..1 + rng.below(12)).map(|_| if rng.below(30) == 0 { long.as_str() } else { alphabet[rng.below(alphabet.len())] }).collect()
        };
        guard("sanitize_path", p.as_bytes(), || {
            if let Ok(comps) = files::sanitize_path(&p) {
                assert!(!comps.is_empty() && comps.len() <= 32 && comps.iter().all(|c| component_is_safe(c)), "unsafe: {p:?} -> {comps:?}");
                let raw: Vec<&str> = p.split('/').collect();
                assert!(!p.starts_with('/') && !p.starts_with('\\') && !raw.iter().any(|c| c.is_empty() || *c == "." || *c == ".."), "accepted {p:?}");
                for c in &comps {
                    let _ = files::with_suffix(c, 2 + rng.below(9998) as u32, rng.below(2) == 0);
                }
            }
        });
    }
}

/// §5.1: whatever comes, nothing breaks, what goes on is clean, and cleaning it again changes nothing.
#[test]
fn fuzz_formatted_text() {
    use crate::formatted::{clean_html, clean_rtf, from_windows, to_utf8, to_windows, FORMATTED_MAX};
    let (mut rng, _seed) = fuzz_rng(0x5E);
    let v = json(include_str!("../../docs/clipboard-vectors.json"));
    let texts = |kind: &str| v[kind].as_array().unwrap().iter().map(|c| c["in"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let html: Vec<Vec<u8>> = texts("html").into_iter().map(String::into_bytes).collect();
    let rtf: Vec<Vec<u8>> = texts("rtf").iter().map(|r| r.chars().map(|c| c as u8).collect()).collect();
    let windows: Vec<Vec<u8>> = html.iter().map(|h| to_windows(&String::from_utf8_lossy(h))).collect();
    let mut kept = 0;
    let mut html_ok = |b: &[u8]| {
        guard("clean_html", b, || {
            let Some(out) = clean_html(&to_utf8(b)) else { return };
            kept += 1;
            assert!(out.len() <= FORMATTED_MAX);
            for tag in out.split('<').skip(1).map(|t| t.split('>').next().unwrap()) {
                let name = tag.split([' ', '/']).find(|n| !n.is_empty()).unwrap_or_default();
                assert!(!["script", "img", "style", "svg", "iframe", "object", "link", "meta", "base"].contains(&name), "{out}");
                // In a link's address, "url(" is a part of a name like any other.
                let link = tag.split_once(" href=\"").and_then(|(before, to)| Some((before, to, to.split_once('"')?.1)));
                assert!(!link.map_or(tag.contains("url("), |(before, _, after)| before.contains("url(") || after.contains("url(")), "{out}");
                if let Some((_, to, _)) = link {
                    assert!(["http://", "https://", "mailto:"].iter().any(|p| to.to_ascii_lowercase().starts_with(p)), "{out}");
                }
            }
            assert_eq!(clean_html(&out).as_deref(), Some(&*out));
        })
    };
    for _ in 0..iters() {
        html_ok(&mutate(&html[rng.below(html.len())], &mut rng, &html));
        let w = mutate(&windows[rng.below(windows.len())], &mut rng, &windows);
        if let Some(h) = guard("from_windows", &w, || from_windows(&w)) {
            html_ok(h.as_bytes());
        }
        let r = mutate(&rtf[rng.below(rtf.len())], &mut rng, &rtf);
        guard("clean_rtf", &r, || {
            let Some(out) = clean_rtf(&r) else { return };
            let words = out.replace("\\\\", "");
            assert!(out.len() <= FORMATTED_MAX && out.is_ascii() && ["\\obj", "\\pict", "\\info"].iter().all(|bad| !words.contains(bad)), "{out}");
            // A field is a link to the web or a mail address, and nothing else.
            for field in words.split("\\fldinst ").skip(1) {
                let to = field.strip_prefix("{HYPERLINK \"").unwrap_or_default().to_ascii_lowercase();
                assert!(["http://", "https://", "mailto:"].iter().any(|p| to.starts_with(p)), "{out}");
            }
            assert_eq!(clean_rtf(out.as_bytes()).as_deref(), Some(&*out));
        });
    }
    assert!(kept > 100, "only {kept} had anything formatted left");
}

#[test]
fn fuzz_media_parsers() {
    // Clipboard images (PNG from the host; DIB from local apps) and Annex-B bitstreams.
    let png = tiny_png();
    let mut dib = vec![0u8; 40];
    dib[0] = 40;
    dib[4] = 2;
    dib[8] = 2;
    dib[12] = 1;
    dib[14] = 32;
    dib.extend_from_slice(&[0x10; 16]);
    let clips: Vec<Vec<u8>> = vec![include_bytes!("../assets/hevc_main_420_8.h265")[..4096].to_vec(), include_bytes!("../assets/h264_high_420_8.h264")[..4096].to_vec()];
    let images = vec![png.clone(), dib.clone()];
    let (mut rng, _seed) = fuzz_rng(3);
    let mut jb = JitterBuffer::new(48000, 2, JitterParams::default());
    for i in 0..iters() {
        let p = mutate(&png, &mut rng, &images);
        guard("png", &p, || {
            if clipboard::png_refusal(&p).is_none() {
                let _ = clipboard::png_to_rgba(&p);
            }
            let _ = clipboard::png_dimensions(&p);
            let _ = clipboard::png_trim(&p);
        });
        let d = mutate(&dib, &mut rng, &images);
        guard("dib_to_rgba", &d, || {
            let _ = clipboard::dib_to_rgba(&d);
        });
        let c = mutate(&clips[i % 2], &mut rng, &clips);
        guard("annexb", &c, || {
            let codec = if i % 2 == 0 { Codec::Hevc } else { Codec::H264 };
            let _ = annexb::split_access_units(codec, &c);
            let _ = annexb::hevc_sps_info(&c);
            for n in annexb::nals(&c) {
                let _ = (annexb::is_vcl(codec, n), annexb::is_keyframe_nal(codec, n));
            }
        });
        let pcm = mutate(&[1, 0, 0xFF, 0xFF, 0xFF, 0x7F, 0, 0x80], &mut rng, &[]);
        guard("JitterBuffer::push", &pcm, || {
            if rng.below(64) == 0 {
                jb.reset([8000, 44100, 48000, 96000][rng.below(4)], 1 + rng.below(8));
            }
            let _ = jb.push(rng.next() as u32, rng.next(), &pcm, rng.next());
            let mut out = vec![0f32; 480 * jb.channels()];
            jb.pull(&mut out, rng.next());
        });
    }
}

/// Opus packets from the other computer, damaged and invented: no panic inside the decoder (`Decoder` catches one,
/// so it is asked), and nothing but samples comes out.
#[test]
fn fuzz_opus() {
    use crate::audio::codec::{Decoder, OPUS_FRAME};
    let v = json(include_str!("../../docs/opus-vectors.json"));
    let all: Vec<(u8, Vec<Vec<u8>>)> = v["streams"].as_array().unwrap().iter().map(|s| (s["channels"].as_u64().unwrap() as u8, s["packets"].as_array().unwrap().iter().map(|p| unhex(p.as_str().unwrap())).collect())).collect();
    let (mut rng, _seed) = fuzz_rng(21);
    let new = |channels| Decoder::new(&AudioConfig { codec: AUDIO_CODEC_OPUS, sample_rate: 48_000, channels, frame_samples: 960 }).unwrap();
    let mut decoders: Vec<Decoder> = all.iter().map(|(c, _)| new(*c)).collect();
    for i in 0..iters() {
        let at = i % all.len();
        let (channels, packets) = &all[at];
        let mut p = mutate(&packets[rng.below(packets.len())], &mut rng, packets);
        if rng.below(2) == 0 {
            // Every kind of packet, as long as it holds 20 ms: otherwise nobody decodes it.
            let kinds = [0x08, 0x28, 0x48, 0x68, 0x78, 0x98, 0xB8, 0xD8, 0xF8, 0xF1, 0xF2, 0x01, 0x61];
            p.splice(..p.len().min(1), [kinds[rng.below(kinds.len())] | (rng.byte() & 4)]);
        }
        guard("Opus", &p, || {
            let d = &mut decoders[at];
            if let Some(s) = d.decode(&p) {
                assert!(s.len() <= OPUS_FRAME * *channels as usize && s.iter().all(|s| (-1.0..=1.0).contains(s)));
            }
            assert_eq!(d.panics(), 0, "inside the decoder");
        });
        if rng.below(200) == 0 {
            decoders[at] = new(*channels);
        }
    }
}

#[test]
fn fuzz_security_keys() {
    // The viewer's security-key core (PROTOCOL.md §7, SECURITY_KEYS.md §9 phases 4–5) on host
    // input: the ssh-agent filter on mutated agent traffic (`src/seckey/agent-fixtures.json`), the
    // channel state machine on mutated §7 messages, with its reply queues staying bounded, and the
    // session driver on both.
    use crate::seckey::agent::{Action, AgentFilter};
    use crate::seckey::channel::ViewerChannels;
    use crate::seckey::{kind_bit, SkMsg, SK_KIND_SSH_AGENT, SK_MAX_CHANNELS};
    let fx = crate::seckey::agent::tests::fixtures();
    let mut agent: Vec<Vec<u8>> = Vec::new();
    for conv in fx["conversations"].as_object().unwrap().values() {
        agent.extend(conv.as_array().unwrap().iter().map(|e| unhex(e["hex"].as_str().unwrap())));
    }
    let sk: Vec<Vec<u8>> = crate::seckey::proto::tests::vectors()["messages"].as_array().unwrap().iter().map(|m| unhex(m["hex"].as_str().unwrap())).collect();
    let (mut rng, _seed) = fuzz_rng(4);
    for _ in 0..iters() / 4 {
        let mut f = AgentFilter::new();
        for _ in 0..6 {
            let m = mutate(&agent[rng.below(agent.len())], &mut rng, &agent);
            guard("AgentFilter", &m, || {
                if rng.below(2) == 0 {
                    f.push_host(&m);
                } else {
                    f.push_agent(&m);
                }
                while let Some(a) = f.poll() {
                    if let Action::Confirm(req) = a {
                        let _ = crate::seckey::confirm::ConfirmText::for_sign("mac", &req, Some("h ssh-ed25519 AAAA"));
                        f.decide(rng.below(2) == 0);
                    }
                }
            });
        }
        let mut v = ViewerChannels::new(kind_bit(SK_KIND_SSH_AGENT));
        v.receive(SkMsg::Caps { kinds: kind_bit(SK_KIND_SSH_AGENT) });
        v.set_user_kinds(kind_bit(SK_KIND_SSH_AGENT));
        for _ in 0..24 {
            let m = mutate(&sk[rng.below(sk.len())], &mut rng, &sk);
            guard("ViewerChannels", &m, || {
                if let Ok(msg) = SkMsg::decode(&m) {
                    v.receive(msg);
                }
                while let Some(e) = v.poll_event() {
                    if let crate::seckey::channel::Event::Readable { channel } = e {
                        let n = v.pending(channel);
                        v.consume(channel, rng.below(n + 1));
                        v.send(channel, &[0; 40]);
                    }
                }
                // The session writes control messages as they come, SkData when it can.
                let control = std::iter::from_fn(|| v.poll_control()).count();
                assert!(control <= 1 + 3 * SK_MAX_CHANNELS, "{control} queued replies");
                if rng.below(4) == 0 {
                    while v.poll_data().is_some() {}
                }
            });
        }
    }
    // The session driver (phase 5) on mutated host messages and agent answers, with the agent
    // closing connections and the user answering at random: no panic, bounded queues.
    use crate::seckey::confirm::Answer;
    use crate::seckey::driver::{Driver, Work};
    let answers = [Answer::AllowOnce, Answer::AllowWindow, Answer::Deny, Answer::TimedOut, Answer::Cancelled];
    for _ in 0..iters() / 8 {
        let now = std::time::Instant::now();
        let mut d = Driver::new(kind_bit(SK_KIND_SSH_AGENT), "mac", || Some("h ssh-ed25519 AAAA".into()));
        d.host(SkMsg::Caps { kinds: kind_bit(SK_KIND_SSH_AGENT) }, now);
        d.set_forwarding(true, now);
        let mut next_id = 1u32;
        for _ in 0..32 {
            let op = rng.below(5);
            let m = match op {
                0 => mutate(&sk[rng.below(sk.len())], &mut rng, &sk),
                _ => mutate(&agent[rng.below(agent.len())], &mut rng, &agent),
            };
            guard("Driver", &m, || {
                match op {
                    0 => {
                        if let Ok(msg) = SkMsg::decode(&m) {
                            d.host(msg, now);
                        }
                    }
                    1 => {
                        next_id += 1 + rng.below(2) as u32;
                        d.host(SkMsg::Open { channel: next_id, kind: SK_KIND_SSH_AGENT, label: "ssh".into() }, now);
                    }
                    _ if !m.is_empty() && m.len() <= crate::seckey::SK_DATA_MAX => {
                        d.host(SkMsg::Data { channel: 1 + rng.below(next_id as usize) as u32, data: m.clone() }, now);
                    }
                    _ => {}
                }
                for w in d.take_work() {
                    match w {
                        Work::Connect { channel } => d.connected(channel, rng.below(6) != 0, now),
                        Work::Request { channel, .. } => match rng.below(4) {
                            0 => d.agent_closed(channel, now),
                            _ => d.agent_answer(channel, &mutate(&agent[rng.below(agent.len())], &mut rng, &agent), now),
                        },
                        Work::Ask { id, .. } => d.answered(id, answers[rng.below(answers.len())], now),
                        Work::Disconnect { .. } | Work::CancelAsk { .. } => {}
                    }
                }
                if rng.below(8) == 0 {
                    d.set_forwarding(rng.below(2) == 0, now);
                }
                let control = std::iter::from_fn(|| d.poll_control()).count();
                assert!(control <= 1 + 3 * SK_MAX_CHANNELS, "{control} queued replies");
                assert!(d.take_notices().len() <= 32);
                assert!(d.channels() <= SK_MAX_CHANNELS);
                if rng.below(2) == 0 {
                    while let Some(SkMsg::Data { channel, data }) = d.poll_data() {
                        d.host(SkMsg::Ack { channel, bytes: data.len() as u64 }, now); // an ack that may be too low: closes (reason 6)
                    }
                }
            });
        }
    }
}

#[test]
fn fuzz_usb() {
    // The viewer's USB redirection core (PROTOCOL.md §8, USB_REDIRECTION.md §8 phase U1) on host
    // input: the gate on mutated USB/IP command streams and usbipd replies fed in random pieces,
    // the reply check from random pending states, and the device-channel state machine on mutated
    // §8 messages, with the gate's pending limits and every reply queue staying bounded.
    use crate::usb::channel::{Event, ViewerDevices};
    use crate::usb::usbip::{build, Dir, Gate, Pending, ReplyParser};
    use crate::usb::*;
    let v = json(include_str!("../../docs/usb-vectors.json"));
    let msgs: Vec<Vec<u8>> = v["messages"].as_array().unwrap().iter().map(|m| unhex(m["hex"].as_str().unwrap())).collect();
    let mut cmds: Vec<Vec<u8>> = Vec::new();
    let mut reps: Vec<Vec<u8>> = Vec::new();
    for c in v["gate"].as_array().unwrap() {
        for e in c["events"].as_array().unwrap() {
            let b = unhex(e[1].as_str().unwrap());
            if b.len() <= 64 << 10 {
                if e[0] == "c" { cmds.push(b) } else { reps.push(b) }
            }
        }
    }
    reps.extend(v["replies"].as_array().unwrap().iter().map(|c| unhex(c["stream"].as_str().unwrap())));
    let devid = 0x0001_000F;
    let (mut rng, _seed) = fuzz_rng(5);
    let (mut relayed, mut passed) = (0usize, 0usize);
    for _ in 0..iters() / 4 {
        let mut g = Gate::new(devid);
        let mut fed = 0usize;
        for _ in 0..8 {
            let from_host = rng.below(3) != 0;
            let m = if from_host { mutate(&cmds[rng.below(cmds.len())], &mut rng, &cmds) } else { mutate(&reps[rng.below(reps.len())], &mut rng, &reps) };
            guard("usb::Gate", &m, || {
                for piece in m.chunks(1 + rng.below(64)) {
                    if from_host {
                        fed += piece.len();
                        g.feed_commands(piece);
                    } else {
                        g.feed_replies(piece);
                    }
                }
                passed += g.take_commands().len();
                let _ = g.take_replies();
                // The pending limits hold whatever the host sends (an unlink is never held back,
                // but needs a pending or recent submit of its own); only checked bytes pass.
                let p = g.pending();
                assert!(p.submits() <= USB_MAX_PENDING && p.bytes() <= USB_MAX_PENDING_BYTES && p.requests() <= 3 * USB_MAX_PENDING);
                assert!(g.forwarded() as usize + g.held() <= fed || g.close().is_some());
                if let Some(c) = g.close() {
                    assert!([USB_IO, USB_UNSUPPORTED, USB_BAD_USBIP].contains(&c.reason), "{c:?}");
                }
            });
        }
        let stream = mutate(&reps[rng.below(reps.len())], &mut rng, &reps);
        guard("usb::ReplyParser", &stream, || {
            let submits: Vec<(u32, Dir, u32)> = (0..rng.below(6)).map(|i| (i as u32 + rng.below(4) as u32, if rng.below(2) == 0 { Dir::In } else { Dir::Out }, rng.below(2048) as u32)).collect();
            let mut p = Pending::with(&submits, &[(9, 1), (3, 2)], &[]);
            let mut r = ReplyParser::new();
            for piece in stream.chunks(1 + rng.below(64)) {
                r.feed(&mut p, piece, |_| {});
            }
            assert!(r.take().len() as u64 == r.consumed() && r.held() < 48 + 2048);
        });
    }
    for _ in 0..iters() / 8 {
        let now = std::time::Instant::now();
        let mut d = ViewerDevices::new(true);
        d.receive(UsbMsg::Caps { speeds: USB_SPEEDS_V1, max_devices: 8, categories: USB_CATS_DEFINED }, now);
        for _ in 0..32 {
            let op = rng.below(6);
            let m = match op {
                0 | 1 => mutate(&msgs[rng.below(msgs.len())], &mut rng, &msgs),
                _ => mutate(&cmds[rng.below(cmds.len())], &mut rng, &cmds),
            };
            guard("usb::ViewerDevices", &m, || {
                match op {
                    0 | 1 => {
                        if let Ok(msg) = UsbMsg::decode(&m) {
                            d.receive(msg, now);
                        }
                    }
                    2 => {
                        let info = UsbDeviceInfo { devid, speed: 1 + rng.below(5) as u8, ..Default::default() };
                        let _ = d.attach(info, 1 << rng.below(4), now);
                    }
                    _ if !m.is_empty() && m.len() <= USB_DATA_MAX => {
                        let ids: Vec<u32> = d.devices().iter().map(|x| x.device).collect();
                        if let Some(&id) = ids.get(rng.below(ids.len() + 1)) {
                            d.receive(UsbMsg::Data { device: id, data: m.clone() }, now);
                        }
                    }
                    _ => {}
                }
                while let Some(e) = d.poll_event() {
                    if let Event::Commands { device } = e {
                        relayed += d.take_commands(device).len();
                        match rng.below(4) {
                            0 => d.detach(device, USB_UNPLUGGED, "unplugged"),
                            1 => d.from_usbipd(device, &mutate(&reps[rng.below(reps.len())], &mut rng, &reps), now),
                            _ => d.from_usbipd(device, &build::ret_submit(rng.below(70) as u32, 0, 0, &[]), now),
                        }
                    }
                }
                d.tick(now + std::time::Duration::from_secs(rng.below(12) as u64));
                let control = std::iter::from_fn(|| d.poll_control()).count();
                assert!(control <= 2 * USB_MAX_DEVICES + 1, "{control} queued replies");
                assert!(d.devices().len() <= USB_MAX_DEVICES);
                if rng.below(2) == 0 {
                    while let Some((UsbMsg::Data { device, data }, _)) = d.poll_data() {
                        d.receive(UsbMsg::Ack { device, bytes: data.len() as u64 }, now); // may be too low: detaches (reason 6)
                    }
                }
            });
        }
    }
    assert!(relayed > 0 && passed > 0, "nothing got through the gate ({relayed}, {passed}): corpus or mutator broken");
}

/// The inner connection of secure screens (§10): each message has exactly one encoding, so whatever
/// is accepted must encode to the same bytes again. And the broker, as an allowed viewer reaches it.
#[test]
fn fuzz_secure_screens() {
    use crate::secure::broker::tests::fuzz_broker;
    use crate::secure::wire::{Dropped, ToBroker, ToViewer};
    let doc = json(include_str!("../../docs/secure-vectors.json"));
    let list = |k: &str| -> Vec<Vec<u8>> { doc["messages"][k].as_array().unwrap().iter().map(|m| unhex(m["bytes"].as_str().unwrap())).collect() };
    let (to_broker, to_viewer) = (list("to_broker"), list("to_viewer"));
    let all: Vec<Vec<u8>> = to_broker.iter().chain(&to_viewer).cloned().collect();
    let (mut rng, _seed) = fuzz_rng(10);
    let mut accepted = 0;
    for _ in 0..iters() {
        let m = mutate(&all[rng.below(all.len())], &mut rng, &all);
        guard("secure::ToBroker::decode", &m, || {
            if let Ok(x) = ToBroker::decode(&m) {
                accepted += 1;
                assert_eq!(x.encode(), m);
            }
        });
        guard("secure::ToViewer::decode", &m, || {
            if let Ok(x) = ToViewer::decode(&m) {
                accepted += 1;
                // Only behind a reason that nobody knows yet, anything can follow.
                let new = matches!(x, ToViewer::InputDropped { why: Dropped::Other(4..), .. });
                assert_eq!(x.encode(), if new { &m[..6] } else { &m[..] });
            }
        });
    }
    assert!(accepted > iters() / 50, "mostly rejected before the interesting parts: {accepted}");
    for _ in 0..iters() / 10 {
        let msgs: Vec<Vec<u8>> = (0..12)
            .map(|_| {
                let m = &to_broker[rng.below(to_broker.len())];
                if rng.below(3) == 0 { mutate(m, &mut rng, &all) } else { m.clone() }
            })
            .collect();
        let raw = (rng.below(4) == 0).then(|| mutate(&all[rng.below(all.len())], &mut rng, &all));
        guard("secure::Broker", &msgs.concat(), || fuzz_broker(&msgs, raw.as_deref()));
    }
}

/// The two pipes between the parts of secure screens on the PC. Pipe A is open to every program of the user.
#[test]
fn fuzz_secure_pipes() {
    use crate::secure::broker::{End, Key};
    use crate::secure::front::{Act, Front};
    use crate::secure::pipe_a::{Answer, Ask, Reader};
    use crate::secure::pipe_b::{FromService, ToService, Was, SIZE};
    use crate::secure::store::{tests::entry, List};
    use crate::secure::wire::{Kind, Screen, Why};
    let (sid, key): (&str, Key) = ("S-1-5-21-1-2-3-1001", [1; 32]);
    let list = List::with(vec![entry(1, sid), entry(2, sid)]);
    let asks: Vec<Vec<u8>> = [Ask::Carry, Ask::Data(vec![7; 40]), Ask::Status, Ask::Remove(key), Ask::RemoveAll].iter().map(Ask::encode).collect();
    let answers = [Answer::Data(vec![7; 40]), Answer::Closed(End::Busy), Answer::List { window: true, viewers: list.of(sid).cloned().collect() }, Answer::Removed(true), Answer::Refused, Answer::Carrying];
    let answers: Vec<Vec<u8>> = answers.iter().map(Answer::encode).collect();
    let to = [
        ToService::Hello { version: 1 },
        ToService::Viewer { session: 1, watch: 2, viewer: Some(key) },
        ToService::Alive { session: 1, watch: 2 },
        ToService::Remove { ticket: 3, account: sid.into(), viewer: Some(key) },
    ];
    let from = [
        FromService::SignedIn { session: 1, account: Some(sid.into()) },
        FromService::Screen { session: 1, watch: 2, at: 5, screen: Screen::closed(Kind::Lock, Why::Policy) },
        FromService::Removed { ticket: 3, was: Was::NotSaved },
    ];
    let fixed: Vec<Vec<u8>> = to.iter().map(|m| m.encode().to_vec()).chain(from.iter().map(|m| m.encode().to_vec())).collect();
    let all: Vec<Vec<u8>> = asks.iter().chain(&answers).chain(&fixed).cloned().collect();
    let (mut rng, _seed) = fuzz_rng(11);
    let (mut asked, mut answered, mut passed) = (0, 0, 0);
    let now = std::time::Instant::now();
    for i in 0..iters() {
        let m = mutate(&all[rng.below(all.len())], &mut rng, &all);
        guard("secure::pipe_a", &m, || {
            let (mut a, mut b) = (Reader::default(), Reader::default());
            a.push(&m);
            b.push(&m);
            let mut at = 0;
            while let Ok(Some(x)) = a.ask() {
                let bytes = x.encode();
                assert_eq!(bytes, m[at..at + bytes.len()], "one encoding");
                at += bytes.len();
                asked += 1;
            }
            while let Ok(Some(_)) = b.answer(sid) {
                answered += 1;
            }
        });
        let mut block = [0; SIZE];
        let n = m.len().min(SIZE);
        block[..n].copy_from_slice(&m[..n]);
        guard("secure::pipe_b", &m, || {
            if let Ok(x) = ToService::decode(&block) {
                assert_eq!(x.encode(), block);
                passed += 1;
            }
            if let Ok(x) = FromService::decode(&block) {
                assert_eq!(x.encode(), block);
                passed += 1;
            }
        });
        guard("secure::store::List", &m, || drop(List::decode(&m)));
        // The broker's process: whatever a program sends, it may only ask for its own account.
        if i % 10 == 0 {
            guard("secure::front", &m, || {
                let mut f = Front::new(x25519_dalek::StaticSecret::from([9; 32]), list.clone(), 1);
                f.from_service(FromService::SignedIn { session: 1, account: Some(sid.into()) }, now, 0);
                assert!(f.connected(1, 0, 1, sid, now));
                for part in [&asks[i / 10 % asks.len()], &m] {
                    for act in f.bytes(1, part, now) {
                        assert!(!matches!(&act, Act::Service(m) if !matches!(m, ToService::Remove { account, .. } if account == sid)), "{act:?}");
                    }
                }
            });
        }
    }
    assert!(asked > iters() / 50 && answered > iters() / 50 && passed > iters() / 50, "mostly rejected before the interesting parts: {asked}, {answered}, {passed}");
}

#[test]
fn mutator_is_deterministic() {
    let corpus = message_corpus();
    let run = |s| {
        let mut r = Rng::new(s);
        (0..200).map(|i| mutate(&corpus[i % corpus.len()], &mut r, &corpus)).collect::<Vec<_>>()
    };
    assert_eq!(run(7), run(7));
    assert_ne!(run(7), run(8));
}

#[test]
fn blank_seed_means_unset() {
    for blank in [None, Some(""), Some("  "), Some("\t\n")] {
        assert_eq!(seed_override(blank.map(String::from)), None, "{blank:?}");
    }
    assert_eq!(seed_override(Some("42".into())), Some(42));
    assert_eq!(seed_override(Some(" 18446744073709551615\n".into())), Some(u64::MAX));
    assert!(std::panic::catch_unwind(|| seed_override(Some("0x2a".into()))).is_err(), "non-decimal seeds are rejected");
}

/// Regression tests for the hardening findings (each was a panic, a debug-overflow or a
/// resource blow-up on hostile input before the fix).
mod regressions {
    use super::*;
    use crate::net::ClockSync;

    fn entry(path: String) -> FileEntry {
        FileEntry { path, size: 0, mtime_ms: 0 }
    }

    /// Processor time this thread has used, so that a busy machine doesn't look like slow code.
    #[cfg(unix)]
    fn work_time() -> std::time::Duration {
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: a valid clock and a valid place for the time.
        assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) }, 0);
        std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    }
    #[cfg(not(unix))]
    fn work_time() -> std::time::Duration {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }

    #[test]
    fn offer_conflict_check_is_cheap_on_hostile_offers() {
        // 10 000 files × 32 components × ~120 bytes: the old prefix-set check built ~1 GB of
        // strings for this; the sorted check stays linear-ish.
        let comp = "x".repeat(120);
        let mut files: Vec<FileEntry> = (0..10_000).map(|i| entry(format!("{i:05}{}", format!("/{comp}").repeat(31)))).collect();
        files.push(entry(format!("00000{}", format!("/{comp}").repeat(30)))); // a folder of file 0
        let limits = files::Limits { max_total_bytes: 1, max_files: 20_000 };
        let t = work_time();
        let r = files::validate_offer(1, 0, &files, &limits, false);
        let took = work_time() - t;
        assert!(matches!(r, Err((s, _)) if s == files::status::BAD_NAME), "{r:?}");
        assert!(took.as_secs_f64() < 20.0, "validate_offer took {took:?}");
    }

    #[test]
    fn offer_conflicts_still_detected() {
        let l = files::Limits::default();
        let v = |paths: &[&str]| files::validate_offer(1, 0, &paths.iter().map(|p| entry(p.to_string())).collect::<Vec<_>>(), &l, false);
        assert!(v(&["a", "A/b"]).is_err());
        assert!(v(&["x/y/z", "X/Y"]).is_err());
        assert!(v(&["a b", "a/c", "a.txt"]).is_ok_and(|r| r.len() == 3), "'a' is only a folder");
        assert!(v(&["ab", "a/b"]).is_ok());
        assert!(v(&["a/b", "a/c", "d"]).is_ok());
    }

    #[test]
    fn truncation_cannot_produce_a_device_name() {
        // §6.3: "CON" + 197 spaces + "xyz" used to come out as "CON".
        for (input, bad) in [
            (format!("CON{}xyz", " ".repeat(197)), "CON"),
            (format!("NUL{}abcdefgh.txt", " ".repeat(193)), "NUL"),
            (format!("com1{}.y", ".".repeat(250)), "com1"),
        ] {
            let out = files::sanitize_component(&input);
            let base = out.split('.').next().unwrap().trim_end_matches(' ').to_ascii_uppercase();
            assert_ne!(base, bad.to_ascii_uppercase(), "{input:?} -> {out:?}");
            assert!(out.starts_with('_') && out.len() <= 201, "{out:?}");
        }
    }

    #[test]
    fn hostile_timestamps_do_not_overflow() {
        // Pong with a host time past i64::MAX; Pongs whose t_mid goes backwards.
        let mut c = ClockSync::default();
        c.on_pong(0, 0x8000_0000_0000_0000, 1_000);
        c.on_pong(19_700_000, 5, 20_700_000);
        c.on_pong(19_260_000, 5, 20_710_000);
        for i in 0..4 {
            c.on_pong(i * 10_000_000, u64::MAX - i, i * 10_000_000 + 100);
        }
        let _ = (c.host_to_client_us(u64::MAX), c.client_to_host_us(u64::MAX));
        // A flood of Pongs keeps the clock-sync window bounded.
        for i in 0..10_000u64 {
            c.on_pong(1_000_000, i, 1_000_100);
        }
        assert!(c.window_samples() <= 256, "{}", c.window_samples());
        // FrameTiming with a capture time near u64::MAX: offsets are "unknown", not overflow.
        let ft = FrameTiming { frame_id: 1, capture_us: u64::MAX - 1, flags: 0, callback: 5, submit: 5, encoded: 5, enqueued: 5, sent: 5 };
        assert_eq!(ft.at(5), None);
        // Audio frame stamped near u64::MAX.
        let mut jb = JitterBuffer::new(48000, 2, JitterParams::default());
        assert!(jb.push(1, u64::MAX - 4, &[0; 8], 0));
        assert!(jb.push(2, u64::MAX, &[0; 8], u64::MAX));
    }

    #[test]
    fn display_names_stay_bounded() {
        let mut s = crate::displays::DisplayState::default();
        for round in 0..100u32 {
            let list = (0..255).map(|i| MacDisplay { id: round * 255 + i, name: "x".repeat(64), ..Default::default() }).collect();
            s.apply_list(0, 0, list);
        }
        assert!(s.names.len() <= 512, "{}", s.names.len());
        assert_eq!(s.name(99 * 255), "x".repeat(64), "current displays are still named");
    }

    #[test]
    fn rect_count_does_not_drive_the_allocation() {
        // 16 bytes claiming 65535 rects: an error, without a 512 KiB reservation first.
        let m = unhex("4000000000000000000000000008ffff");
        assert!(HostMsg::decode(m).is_err());
    }

    #[test]
    fn png_decoder_limits() {
        // A 1×1 PNG carrying a 64 MiB (zero-filled, so tiny when compressed) ICC profile: the
        // decoder must not inflate it.
        let mut info = png::Info::with_size(1, 1);
        info.color_type = png::ColorType::Rgba;
        info.bit_depth = png::BitDepth::Eight;
        info.icc_profile = Some(std::borrow::Cow::Owned(vec![0u8; 64 << 20]));
        let mut out = Vec::new();
        {
            let enc = png::Encoder::with_info(&mut out, info).unwrap();
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[1, 2, 3, 4]).unwrap();
        }
        assert!(out.len() < 1 << 20, "test PNG is {} bytes", out.len());
        assert!(clipboard::png_refusal(&out).is_none());
        let img = clipboard::png_to_rgba(&out).expect("the ICC profile is skipped, the pixel decodes");
        assert_eq!((img.w, img.h, img.px.as_slice()), (1, 1, &[1u8, 2, 3, 4][..]));
        // Images larger than the decoder budget still decode (our buffer isn't counted).
        let (w, h) = (2560u32, 2048u32);
        let big = clipboard::Rgba { w, h, px: (0..w * h * 4).map(|i| (i % 251) as u8).collect() };
        let png = clipboard::rgba_to_png(&big).unwrap();
        assert_eq!(clipboard::png_to_rgba(&png).unwrap(), big);
    }

    #[test]
    fn sps_parser_survives_truncated_nals() {
        assert_eq!(annexb::hevc_sps_info(&[0, 0, 1, 0x42]), None);
        assert_eq!(annexb::hevc_sps_info(&[0, 0, 1, 0x42, 0x01]), None);
    }

    #[test]
    fn dib_masks_wider_than_16_bits() {
        // BITMAPV5-style header with a 32-bit red mask and a mask with holes.
        let mut dib = vec![0u8; 56];
        dib[0] = 56;
        dib[4] = 1;
        dib[8] = 1;
        dib[12] = 1;
        dib[14] = 32;
        dib[16] = 3; // BI_BITFIELDS
        dib[40..44].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        dib[44..48].copy_from_slice(&0x00F0_F00Fu32.to_le_bytes());
        dib[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        dib.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let img = clipboard::dib_to_rgba(&dib).unwrap();
        assert_eq!(&img.px[..3], &[255, 255, 255]);
    }
}

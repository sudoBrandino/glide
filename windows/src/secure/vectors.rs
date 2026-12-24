//! docs/secure-vectors.json, written by the Python reference (tools/glide_secure.py).

use super::wire::*;
use super::SECURE;
use crate::crypto::{Opener, Sealer};
use crate::handshake::{self, sas_text, HostHandshake, ViewerHandshake, CLIENT_PREAMBLE_LEN};
use serde_json::{json, Value};
use x25519_dalek::StaticSecret;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(v: &Value) -> Vec<u8> {
    let s = v.as_str().unwrap();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn b32(v: &Value) -> [u8; 32] {
    unhex(v).try_into().unwrap()
}

fn doc() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/secure-vectors.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn handshakes_give_the_same_bytes() {
    let d = doc();
    let sk = |v: &Value| StaticSecret::from(b32(v));
    assert_eq!(hex(&SECURE.client_preamble()), d["client_preamble"]);
    assert_eq!(hex(&SECURE.host_preamble(1, 0)), d["broker_preamble"]);
    assert_eq!(d["sessions"].as_array().unwrap().len(), 2);
    for s in d["sessions"].as_array().unwrap() {
        let mut v = ViewerHandshake::with_suite(
            &SECURE,
            sk(&d["viewer_static"]),
            s["viewer_name"].as_str().unwrap(),
            Some(sk(&s["viewer_ephemeral"])),
            Some(b32(&s["viewer_nonce"])),
        );
        let first = v.first_flight();
        let (pre, msg1) = (&first[..CLIENT_PREAMBLE_LEN], &first[CLIENT_PREAMBLE_LEN + 2..]);
        let (e, n) = (Some(sk(&s["broker_ephemeral"])), Some(b32(&s["broker_nonce"])));
        let mut b = HostHandshake::read_first_with(&SECURE, sk(&d["broker_static"]), pre, msg1, e, n).unwrap();
        let second = b.write_msg2(s["broker_flags"].as_u64().unwrap() as u8).unwrap();
        let (key, info) = v.read_msg2(&second[10..], 1).unwrap();
        assert_eq!(hex(&key), d["broker_static_pub"]);
        assert_eq!(hex(&info.commitment), s["commitment"]);
        let third = v.write_msg3(s["viewer_flags"].as_u64().unwrap() as u8);
        let (key, _) = b.read_msg3(&third[2..]).unwrap();
        assert_eq!(hex(&key), d["viewer_static_pub"]);
        for (i, mine) in [&first, &second, &third].into_iter().enumerate() {
            assert_eq!(hex(mine), s["flights"][i]["bytes"], "flight {i}");
        }
        let (v, b) = (v.finish(), b.finish());
        assert_eq!(hex(&v.handshake_hash), s["handshake_hash"]);
        assert_eq!((hex(v.send_key()), hex(b.send_key())), (s["c2s_key"].as_str().unwrap().into(), s["s2c_key"].as_str().unwrap().into()));
        assert_eq!(sas_text(SECURE.sas_code(&v.handshake_hash, &b32(&s["viewer_nonce"]), &b32(&s["broker_nonce"]))), s["sas"]);
        let mut from_viewer = (Sealer::new(v.send_key()), Opener::new(b.recv_key()));
        let mut from_broker = (Sealer::new(b.send_key()), Opener::new(v.recv_key()));
        for r in s["records"].as_array().unwrap() {
            let viewer = r["from"] == "viewer";
            let (sealer, opener) = if viewer { &mut from_viewer } else { &mut from_broker };
            let plain = unhex(&r["plaintext"]);
            let record = sealer.seal(&plain);
            assert_eq!(hex(&record), r["record"]);
            let mut body = record[4..].to_vec();
            opener.open_in_place(&mut body).unwrap();
            assert_eq!(body, plain);
            let again = if viewer { ToBroker::decode(&body).unwrap().encode() } else { ToViewer::decode(&body).unwrap().encode() };
            assert_eq!(again, plain);
        }
    }
    assert_eq!(handshake::identity_public(&sk(&d["broker_static"])), b32(&d["broker_static_pub"]));
}

fn to_broker(m: &ToBroker) -> (&'static str, Value) {
    match *m {
        ToBroker::PairConfirm(yes) => ("PairConfirm", json!({ "yes": yes })),
        ToBroker::Alive(c) => ("Alive", json!({ "challenge": hex(&c) })),
        ToBroker::Shown { prompt, frame_id } => ("Shown", json!({ "prompt": prompt.to_string(), "frame_id": frame_id })),
        ToBroker::Input { input, challenge, prompt } => {
            assert_eq!((prompt, challenge), (0x0102030405060708, std::array::from_fn(|i| i as u8)));
            match input {
                Input::KeyPress { usage, modifiers } => ("KeyPress", json!({ "usage": usage, "modifiers": modifiers })),
                Input::Pointer { x, y } => ("Pointer", json!({ "x": x, "y": y })),
                Input::Click { x, y, button } => ("Click", json!({ "x": x, "y": y, "button": button as u8 })),
                Input::Wheel { x, y, dy } => ("Wheel", json!({ "x": x, "y": y, "dy": dy })),
                Input::SecureAttention => ("SecureAttention", json!({})),
            }
        }
        ToBroker::DropSeen(drop) => ("DropSeen", json!({ "drop": drop })),
        ToBroker::ShowSignIn => ("ShowSignIn", json!({})),
        ToBroker::NeedKeyframe(prompt) => ("NeedKeyframe", json!({ "prompt": prompt.to_string() })),
    }
}

fn to_viewer(m: &ToViewer) -> (&'static str, Value) {
    match m {
        ToViewer::AuthResult(code) => ("AuthResult", json!({ "code": code })),
        ToViewer::PairReveal(n) => ("PairReveal", json!({ "nonce": hex(n) })),
        ToViewer::Challenge(c) => ("Challenge", json!({ "challenge": hex(c) })),
        ToViewer::Screen(s) => {
            ("Screen", json!({ "prompt": s.prompt.to_string(), "screen": s.kind as u8, "access": s.access as u8, "reason": s.why as u8 }))
        }
        ToViewer::ScreenVideo { width, height } => ("ScreenVideo", json!({ "width": width, "height": height })),
        ToViewer::Frame { prompt, frame_id, keyframe, data } => {
            ("Frame", json!({ "prompt": prompt.to_string(), "frame_id": frame_id, "keyframe": keyframe, "data": hex(data) }))
        }
        ToViewer::InputDropped { drop, why: Dropped::Wait(s) } => ("InputDropped", json!({ "drop": drop, "reason": 3, "seconds": s })),
        ToViewer::InputDropped { drop, why } => ("InputDropped", json!({ "drop": drop, "reason": why.reason() })),
        ToViewer::KeyHeld(usage) => ("KeyHeld", json!({ "usage": usage })),
        ToViewer::LockResult { locked } => ("LockResult", json!({ "state": !locked as u8 })),
    }
}

#[test]
fn messages_mean_the_same() {
    let d = doc();
    let m = &d["messages"];
    let list = |k: &str| m[k].as_array().unwrap().clone();
    let meant = |v: &Value| (v["name"].as_str().unwrap().to_string(), v["fields"].clone());
    for v in list("to_broker") {
        let got = ToBroker::decode(&unhex(&v["bytes"])).unwrap();
        let (name, fields) = to_broker(&got);
        assert_eq!((name.to_string(), fields), meant(&v));
        assert_eq!(hex(&got.encode()), v["bytes"]);
    }
    for v in list("to_viewer") {
        let got = ToViewer::decode(&unhex(&v["bytes"])).unwrap();
        let (name, fields) = to_viewer(&got);
        assert_eq!((name.to_string(), fields), meant(&v));
        assert_eq!(hex(&got.encode()), v["bytes"]);
    }
    for v in list("bad_to_broker") {
        assert!(ToBroker::decode(&unhex(&v["bytes"])).is_err(), "{}", v["why"]);
    }
    for v in list("bad_to_viewer") {
        assert!(ToViewer::decode(&unhex(&v["bytes"])).is_err(), "{}", v["why"]);
    }
    let keys: Vec<u16> = (0..=u16::MAX).filter(|u| key_allowed(*u)).collect();
    assert_eq!(json!(keys), d["keys"]);
}

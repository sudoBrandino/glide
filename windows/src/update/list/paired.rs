//! Exercise the reader through the same state transitions as a real check.
use super::*;
use crate::update::memory::{tests::Kept, Memory, Second, Store};
use crate::update::{get, tests::NoWeb};
use serde_json::{json, Value};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const PROOF_CONTEXT: &[u8] = b"glide-update-pair-v1";

fn vectors() -> Value {
    let mut v: Value = serde_json::from_str(include_str!("../../../../docs/update-vectors.json")).unwrap();
    v["paired"].take()
}

fn data(case: &Value) -> Vec<u8> {
    match case["data"].as_str().unwrap() {
        "" => Vec::new(),
        text => base64(text.as_bytes()).unwrap(),
    }
}

fn keys(v: &Value, order: &str) -> Keys {
    let mut text = String::new();
    for name in order.chars() {
        let k = &v["signers"][name.to_string()];
        text += &format!("{name} {} {}\n", k["ed25519"].as_str().unwrap(), k["mldsa65"].as_str().unwrap());
    }
    Keys::parse_pairs(&text)
}

#[test]
fn shipped_keys_still_select_the_original_reader() {
    let keys = crate::update::keys();
    assert!(keys.complete() && !keys.paired());
    assert_eq!(keys.max_bytes(), 65536);
    assert_eq!(get::latest(&keys, None), "https://github.com/sudoBrandino/glide/releases/latest/download/glide-update.txt");
    assert!(keys.all.iter().all(|k| k.ml.is_none()));
    assert!(!Keys::parse_pairs(crate::update::KEYS_FILE).complete());
    let v = vectors();
    assert!(!Keys::parse(std::str::from_utf8(&data(&v["key_files"][0])).unwrap()).complete());
    assert_eq!(open(&data(&v["cases"][0]), &keys), Err(Refused::Format));
}

#[test]
fn key_files() {
    let v = vectors();
    for f in v["key_files"].as_array().unwrap() {
        let raw = data(f);
        let got = Keys::parse_pairs(std::str::from_utf8(&raw).unwrap());
        let expected = f["keys"].as_str().unwrap();
        let public: Vec<_> = got.all.iter().map(|k| json!({"ed25519": k.id, "mldsa65": k.ml})).collect();
        let want: Vec<_> = expected.chars().map(|n| &v["signers"][n.to_string()]).collect();
        assert_eq!(json!(public), json!(want), "{}", f["name"]);
        assert_eq!(got.max_bytes(), 69973);
        assert_eq!(get::latest(&got, None), "https://github.com/sudoBrandino/glide/releases/latest/download/glide-update-2.txt");
        if expected.is_empty() {
            let mut memory = Memory::default();
            assert_eq!(open(&data(&v["cases"][0]), &got), Err(Refused::Format));
            assert!(get::look(&NoWeb, "", &got, &mut memory, "1.1.1", 0, &AtomicBool::new(false)).is_err());
            assert_eq!(memory, Memory::default());
        }
    }
}

/// The proof file belongs to release tests only. One exact line per key, in order.
fn proofs_match(keys: &Keys, bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false };
    let mut lines = text.lines();
    keys.paired && keys.complete() && keys.all.iter().all(|k| {
        let Some((id, sig)) = lines.next().and_then(|s| s.split_once(' ')) else { return false };
        id == k.id && ml_signature(sig.as_bytes()).is_some_and(|s| k.verifies(k.ed.as_bytes(), PROOF_CONTEXT, &s))
    }) && lines.next().is_none()
}

#[test]
fn proofs() {
    let v = vectors();
    assert_eq!(v["contexts"]["proof"].as_str().unwrap().as_bytes(), PROOF_CONTEXT);
    for f in v["proofs"].as_array().unwrap() {
        let keys = keys(&v, f["keys"].as_str().unwrap());
        assert_eq!(proofs_match(&keys, &data(f)), f["good"].as_bool().unwrap(), "{}", f["name"]);
    }
}

#[test]
fn cases() {
    let v = vectors();
    assert_eq!(v["contexts"]["list"].as_str().unwrap().as_bytes(), ML_CONTEXT);
    for c in v["cases"].as_array().unwrap() {
        let keys = keys(&v, c["keys"].as_str().unwrap());
        let found = open(&data(c), &keys);
        let signer = c["signer"].as_str().map(|n| v["signers"][n]["ed25519"].as_str().unwrap());
        assert_eq!(found.as_ref().ok().map(|l| l.key.as_str()), signer, "{}", c["name"]);
        let result = found.and_then(|l| newer(&l, c["running"].as_str().unwrap(), &Seen::default(), c["now"].as_u64().unwrap()));
        assert_eq!(verdict(result), c["result"], "{}", c["name"]);
    }
}

#[test]
fn histories_on_disk() {
    let v = vectors();
    let dir = std::env::temp_dir().join(format!("glide-paired-history-{}", std::process::id()));
    let path = dir.join("updates.json");
    for h in v["histories"].as_array().unwrap() {
        let kept = Kept::default();
        let store = Store::new(path.clone(), kept.clone());
        for (i, s) in h["steps"].as_array().unwrap().iter().enumerate() {
            let at = format!("{}, step {i}", h["name"]);
            let keys = keys(&v, s["keys"].as_str().unwrap());
            let mut m = store.read(Duration::ZERO).unwrap();
            let before = m.clone();
            let result = m.take(&data(s), &keys, s["running"].as_str().unwrap(), s["now"].as_u64().unwrap()).map(|(_, newer)| newer);
            assert_eq!(verdict(result), s["result"], "{at}");
            if matches!(result, Err(Refused::Signature | Refused::Format | Refused::Future)) {
                assert_eq!(m, before, "{at}");
            }
            store.save(&m).unwrap();
            let saved = Memory::load(&path);
            let mut second = kept.read().unwrap();
            let mut first = saved.withdrawn;
            first.sort();
            second.sort();
            assert_eq!(json!(first), s["withdrawn"], "{at}");
            assert_eq!(json!(second), s["withdrawn"], "{at}");
            assert_eq!(json!(saved.seen), s["seen"], "{at}");
        }
        std::fs::remove_file(&path).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn unusable_cache_resets_only_the_last_check() {
    let v = vectors();
    let keys = keys(&v, "AB");
    let c = v["cases"].as_array().unwrap().iter().find(|c| c["name"] == "exactly 64 KiB inside").unwrap();
    let now = c["now"].as_u64().unwrap();
    let mut m = Memory::default();
    let (list, _) = m.take(&data(c), &keys, "1.1.1", now).unwrap();
    assert_eq!(m.list.len(), 69973);
    assert_eq!(m.restore(&keys, "1.1.1", now), Some(list));
    for look in [None, Some(true), Some(false)] {
        for name in ["old file alone", "other partner", "one bit at the end"] {
            let bad = v["cases"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap();
            let mut cached = Memory { look, list: String::from_utf8(data(bad)).unwrap(), ..m.clone() };
            let want = Memory { looked: 0, ..cached.clone() };
            assert_eq!(cached.restore(&keys, "1.1.1", now), None);
            assert_eq!(cached, want);
            assert_eq!(cached.due(now), look == Some(true));
        }
    }
}

#[test]
fn both_stores_must_be_read_and_either_can_restore_a_withdrawal() {
    let v = vectors();
    let keys = keys(&v, "AB");
    let dir = std::env::temp_dir().join(format!("glide-paired-backup-{}", std::process::id()));
    let path = dir.join("updates.json");
    let kept = Kept::default();
    let store = Store::new(path.clone(), kept.clone());
    let mut m = Memory::default();
    let take = |m: &mut Memory, name: &str| {
        let c = v["cases"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap();
        m.take(&data(c), &keys, "1.1.1", c["now"].as_u64().unwrap())
    };
    take(&mut m, "current key").unwrap();
    let backup = m.clone();
    take(&mut m, "spare key").unwrap();
    store.save(&m).unwrap();
    *kept.0.lock().unwrap() = None;
    assert!(store.read(Duration::ZERO).is_err());
    *kept.0.lock().unwrap() = Some(vec![]);
    store.mend(&store.read(Duration::ZERO).unwrap());
    assert_eq!(kept.read().unwrap(), m.withdrawn);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(store.read(Duration::ZERO).is_err());
    std::fs::remove_dir(&path).unwrap();
    backup.save(&path).unwrap();
    let mut recovered = store.read(Duration::ZERO).unwrap();
    store.mend(&recovered);
    assert_eq!(Memory::load(&path).withdrawn, m.withdrawn);
    assert!(recovered.seen.is_empty());
    assert_eq!(take(&mut recovered, "current key"), Err(Refused::Signature));
    std::fs::remove_dir_all(dir).unwrap();
}

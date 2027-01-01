//! GLD2 interoperability and failure cases. Test-only public inputs come from the independent
//! Python transcript. Production code never selects or exports KEM seeds or shared secrets.
use super::*;
use crate::crypto::{Opener, Sealer};
use crate::mlkem;
use crate::util::{hex, unhex};

fn viewer() -> ViewerHandshake {
    ViewerHandshake::new(StaticSecret::from([1; 32]), "viewer", None, None)
}

fn host(offer: &[u8]) -> HostHandshake {
    HostHandshake::read_first(StaticSecret::from([2; 32]), &offer[..24], &offer[26..], None, None).unwrap()
}

fn selected() -> (ViewerHandshake, HostHandshake, Vec<u8>) {
    let mut v = viewer();
    let offer = v.first_flight();
    assert_eq!(offer.len(), 58);
    assert_eq!(&offer[..24], &client_preamble());
    assert_eq!(&offer[24..26], &32u16.to_le_bytes());
    let h = host(&offer);
    let selection = h.hfs_selection().unwrap();
    assert_eq!(selection, *b"GLD2\x03\0\0\0");
    let (version, first) = v.read_selection(&selection).unwrap();
    assert_eq!(version, HFS_VERSION);
    let first = first.unwrap();
    assert_eq!(first.len(), 1218);
    assert_eq!(&first[..2], &1216u16.to_le_bytes());
    assert_ne!(&offer[26..], &first[2..34], "trial ephemeral reused");
    (v, h, first[2..].to_vec())
}

fn verify_split(v: ViewerHandshake, h: HostHandshake) {
    let (ve, he) = (v.finish(), h.finish());
    assert_eq!(ve.handshake_hash, he.handshake_hash);
    assert_eq!(ve.send_key(), he.recv_key());
    assert_eq!(ve.recv_key(), he.send_key());
    assert_ne!(ve.send_key(), ve.recv_key());
    assert_eq!(ve.remote_static, identity_public(&StaticSecret::from([2; 32])));
    assert_eq!(he.remote_static, identity_public(&StaticSecret::from([1; 32])));
}

#[test]
fn python_xxhfs_transcript() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/xxhfs-vectors.json");
    let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let bytes = |k: &str| unhex(d[k].as_str().unwrap());
    let key = |k: &str| StaticSecret::from(<[u8; 32]>::try_from(bytes(k)).unwrap());
    let flags = |k: &str| d[k].as_u64().unwrap() as u8;
    assert_eq!(crate::noise::HFS_PROTOCOL_NAME, d["protocol"].as_str().unwrap().as_bytes());

    let mut v = ViewerHandshake::new(
        key("viewer_static"),
        d["viewer_name"].as_str().unwrap(),
        Some(key("trial_ephemeral")),
        Some(bytes("viewer_nonce").try_into().unwrap()),
    );
    let offer = v.first_flight();
    assert_eq!(offer, bytes("offer"));
    let mut h =
        HostHandshake::read_first(key("host_static"), &offer[..24], &offer[26..], None, Some(bytes("host_nonce").try_into().unwrap())).unwrap();
    let selection = h.hfs_selection().unwrap();
    assert_eq!(selection.as_slice(), bytes("host_preamble"));
    assert_eq!([offer.as_slice(), &selection].concat(), bytes("prologue"));
    assert_eq!(v.select(&selection).unwrap(), HFS_VERSION);
    let seed: [u8; 64] = bytes("kem_seed").try_into().unwrap();
    v.hs.fix_hfs_initiator(key("viewer_ephemeral"), seed);
    let first = v.write_hfs_msg1().unwrap();
    assert_eq!(&first[34..], bytes("kem_public_key"));
    assert_eq!(&first[2..], bytes("msg1"));
    h.read_hfs_msg1(&first[2..]).unwrap();

    // Replay the reference's one randomized encapsulation. The viewer still decapsulates
    // the actual decrypted ekem1 via the production path.
    let ct = bytes("kem_ciphertext");
    let secret = mlkem::KeyPair::from_seed(seed).decapsulate(&ct).unwrap();
    assert_eq!(hex(&*secret), d["kem_shared_secret"]);
    h.hs.fix_hfs_responder(key("host_ephemeral"), ct.try_into().unwrap(), secret);
    let second = h.write_msg2(flags("host_flags")).unwrap();
    assert_eq!(&second[2..], bytes("msg2"));
    let (hk, info) = v.read_msg2(&second[2..], HFS_VERSION).unwrap();
    assert_eq!(info.encode(), bytes("msg2_payload"));
    assert_eq!(info.version, HFS_VERSION);
    assert_eq!(hex(&hk), d["host_static_pub"]);
    assert_eq!(hex(&info.commitment), d["commitment"]);
    assert_eq!(info.commitment, commitment(&h.nonce));
    let third = v.write_msg3(flags("viewer_flags"));
    assert_eq!(&third[2..], bytes("msg3"));
    let (vk, who) = h.read_msg3(&third[2..]).unwrap();
    assert_eq!(who.encode(), bytes("msg3_payload"));
    assert_eq!(hex(&vk), d["viewer_static_pub"]);
    assert_eq!(who.nonce, v.nonce());
    for (i, flight) in [offer.as_slice(), &selection, &first, &second, &third].into_iter().enumerate() {
        assert_eq!(hex(flight), d["flights"][i]["bytes"], "flight {i}");
    }
    let host_nonce = h.nonce;
    let (ve, he) = (v.finish(), h.finish());
    assert_eq!(hex(&ve.handshake_hash), d["handshake_hash"]);
    assert_eq!(ve.handshake_hash, he.handshake_hash);
    assert_eq!(sas_text(sas_code(&he.handshake_hash, &who.nonce, &host_nonce)), d["sas"]);
    assert_eq!(hex(ve.send_key()), d["c2s_key"]);
    assert_eq!(hex(he.send_key()), d["s2c_key"]);
    let mut c2s = (Sealer::new(ve.send_key()), Opener::new(he.recv_key()));
    let mut s2c = (Sealer::new(he.send_key()), Opener::new(ve.recv_key()));
    for (i, r) in d["records"].as_array().unwrap().iter().enumerate() {
        let (seal, open) = if r["dir"] == "c2s" { &mut c2s } else { &mut s2c };
        let pt = unhex(r["plaintext"].as_str().unwrap());
        let record = seal.seal(&pt);
        assert_eq!(hex(&record), r["record"]);
        assert_eq!(hex(&record), d["flights"][5 + i]["bytes"]);
        assert_eq!(open.open(&record[4..]).unwrap(), pt);
    }
}

#[test]
fn fresh_hfs_sessions_and_both_legacy_directions() {
    let mut previous = Vec::new();
    for _ in 0..2 {
        let (mut v, mut h, m1) = selected();
        assert_ne!(previous, m1[32..]);
        previous = m1[32..].to_vec();
        h.read_hfs_msg1(&m1).unwrap();
        let second = h.write_msg2(HOST_FLAG_PAIRING_OPEN).unwrap();
        assert_eq!(second.len(), 1237);
        let m2 = read_msg2_frame(&mut &second[..], HFS_VERSION).unwrap();
        let (_, info) = v.read_msg2(&m2, HFS_VERSION).unwrap();
        assert!(info.pairing_open());
        assert_eq!(info.version, 3);
        let third = v.write_msg3(VIEWER_FLAG_PAIR_REQUEST);
        let (_, who) = h.read_msg3(&third[2..]).unwrap();
        assert!(who.pair_request());
        verify_split(v, h);
    }
    for old_viewer in [true, false] {
        let mut v = if old_viewer { ViewerHandshake::legacy(StaticSecret::from([1; 32]), "old", None, None) } else { viewer() };
        let offer = v.first_flight();
        let mut h = if old_viewer {
            assert_eq!(&offer[..24], &SESSION.client_preamble());
            host(&offer)
        } else {
            HostHandshake::read_first_legacy(StaticSecret::from([2; 32]), &offer[..24], &offer[26..], None, None).unwrap()
        };
        assert_eq!(h.hfs_selection(), None);
        let second = h.write_msg2(0).unwrap();
        assert_eq!(&second[..8], &host_preamble(2, ST_OK));
        if !old_viewer {
            assert_eq!(v.read_selection(second[..8].try_into().unwrap()), Ok((2, None)));
        }
        let m2 = read_msg2_frame(&mut &second[8..], VERSION).unwrap();
        assert_eq!(v.read_msg2(&m2, 2).unwrap().1.version, 2);
        h.read_msg3(&v.write_msg3(0)[2..]).unwrap();
        verify_split(v, h);
    }
}

#[test]
fn highest_common_revision_and_strict_offer() {
    let first = viewer().first_flight();
    for (max, min, expected) in [(2u16, 1u16, Some(2)), (3, 3, Some(3)), (4, 2, Some(3)), (4, 4, None), (2, 3, None), (3, 0, None), (1, 1, None)] {
        let mut pre = client_preamble();
        pre[4..6].copy_from_slice(&max.to_le_bytes());
        pre[6..8].copy_from_slice(&min.to_le_bytes());
        let h = HostHandshake::read_first(StaticSecret::from([2; 32]), &pre, &first[26..], None, None);
        assert_eq!(h.ok().map(|h| h.version()), expected, "range {max}/{min}");
    }
    let mut pre = client_preamble();
    pre[23] = 1;
    assert_eq!(parse_client_preamble(&pre), Ok((3, 2)));
    assert!(parse_client_preamble(&first[..25]).is_err());
    for n in [0, 31, 33, 1216] {
        assert!(HostHandshake::read_first(StaticSecret::from([2; 32]), &client_preamble(), &vec![0; n], None, None).is_err());
    }
}

#[test]
fn fixed_frames_reject_before_body_and_allow_fragmentation() {
    struct Bytewise<'a>(&'a [u8]);
    impl Read for Bytewise<'_> {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = b.len().min(1);
            self.0.read(&mut b[..n])
        }
    }
    assert_eq!(MAX_HANDSHAKE_MSG, 1024);
    for size in [TRIAL_MSG1_LEN, HFS_MSG1_LEN, HFS_MSG2_LEN] {
        for n in [0, size - 1, size + 1, 1024, 65535] {
            let wire = [(n as u16).to_le_bytes(), [1, 2]].concat();
            let mut r = Bytewise(&wire);
            assert_eq!(read_fixed_frame(&mut r, size).unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert_eq!(r.0, &[1, 2]);
        }
        let wire = length_prefixed(&vec![3; size]);
        assert_eq!(read_fixed_frame(&mut Bytewise(&wire), size).unwrap(), wire[2..]);
        assert_eq!(read_fixed_frame(&mut Bytewise(&wire[..size]), size).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }
    let full = frame(&[0; MAX_HANDSHAKE_MSG]);
    assert_eq!(read_msg2_frame(&mut &full[..], VERSION).unwrap().len(), MAX_HANDSHAKE_MSG);
    assert!(read_bounded_frame(&mut &1025u16.to_le_bytes()[..]).is_err());
    assert!(read_msg2_frame(&mut &[][..], 4).is_err());
    assert!(read_msg2_frame(&mut &1235u16.to_le_bytes()[..], VERSION).is_err());
    assert!(read_msg2_frame(&mut &131u16.to_le_bytes()[..], HFS_VERSION).is_err());
}

#[test]
fn refusal_or_unknown_selection_consumes_the_offer() {
    for pre in [
        host_preamble(3, ST_UNSUPPORTED_VERSION),
        host_preamble(2, ST_PAUSED),
        host_preamble(3, ST_RATE_LIMITED),
        host_preamble(0, 0xffff),
        host_preamble(1, ST_OK),
        host_preamble(4, ST_OK),
        *b"GLS1\x01\0\0\0",
    ] {
        let mut v = viewer();
        let _ = v.first_flight();
        assert!(v.read_selection(&pre).is_err());
        assert!(v.read_selection(&host_preamble(2, ST_OK)).is_err());
        assert!(v.read_msg2(&[0; MSG2_LEN], 2).is_err());
        assert!(v.host_commitment().is_none());
    }
}

#[test]
fn offer_and_selection_are_bound() {
    // With a modified max the host answers 2. All other changes still select 3 and
    // reach authentication, including reserved bits and a low-order *trial* key.
    for index in [4, 6, 8, 23, 26, 57] {
        let mut v = viewer();
        let mut wire = v.first_flight();
        if index == 26 {
            wire[26..].fill(0);
        } else {
            wire[index] ^= 1;
        }
        let mut h = host(&wire);
        let result = if let Some(selection) = h.hfs_selection() {
            let (_, first) = v.read_selection(&selection).unwrap();
            h.read_hfs_msg1(&first.unwrap()[2..]).unwrap();
            v.read_msg2(&h.write_msg2(0).unwrap()[2..], 3)
        } else {
            let second = h.write_msg2(0).unwrap();
            assert_eq!(v.read_selection(second[..8].try_into().unwrap()), Ok((2, None)));
            v.read_msg2(&second[10..], 2)
        };
        assert_eq!(result, Err(HsError::Noise(NoiseError::Decrypt)), "offset {index}");
        assert!(v.host_commitment().is_none());
    }

    // A false success selection cannot move a viewer to a different pattern later.
    let mut v = viewer();
    let mut h = host(&v.first_flight());
    assert!(h.hfs_selection().is_some());
    assert_eq!(v.read_selection(&host_preamble(2, ST_OK)), Ok((2, None)));
    assert!(v.read_selection(&host_preamble(3, ST_OK)).is_err());
    assert!(h.write_msg2(0).is_err());

    // Correctly authenticated ciphertext, wrong embedded version.
    let (mut v, mut h, m1) = selected();
    h.read_hfs_msg1(&m1).unwrap();
    let payload = HostInfo { version: VERSION, flags: 0, commitment: [0; 32] }.encode();
    let m2 = h.hs.write_message(&payload).unwrap();
    assert_eq!(v.read_msg2(&m2, 3), Err(HsError::VersionMismatch));
    assert!(v.host_commitment().is_none());
}

#[test]
fn noncanonical_and_low_order_keys_fail_closed() {
    let (_, mut h, mut m1) = selected();
    // First encoded coefficient = 4095, outside ML-KEM's canonical range.
    m1[32] = 0xff;
    m1[33] |= 0x0f;
    h.read_hfs_msg1(&m1).unwrap();
    assert_eq!(h.write_msg2(0), Err(HsError::Noise(NoiseError::BadKey)));
    assert!(h.write_msg2(0).is_err());
    for point in low_order_points() {
        let (mut v, mut h, mut m1) = selected();
        m1[..DHLEN].copy_from_slice(&point);
        h.read_hfs_msg1(&m1).unwrap();
        assert_eq!(h.write_msg2(0), Err(HsError::Noise(NoiseError::BadKey)));
        let mut m2 = [0; HFS_MSG2_LEN];
        m2[..DHLEN].copy_from_slice(&point);
        assert_eq!(v.read_msg2(&m2, 3), Err(HsError::Noise(NoiseError::BadKey)));
        assert!(v.hs.remote_static().is_none());
    }
}

#[test]
fn implicit_rejection_must_fail_authentication() {
    let (mut v, mut h, m1) = selected();
    h.read_hfs_msg1(&m1).unwrap();
    // Encrypt an altered, full-length KEM ciphertext with a valid outer tag. Only after
    // decapsulation do the states diverge, so authentication of the static key must fail.
    let (mut ct, secret) = mlkem::encapsulate(&m1[DHLEN..]).unwrap();
    ct[0] ^= 1;
    h.hs.fix_hfs_responder(StaticSecret::from([5; 32]), ct, secret);
    let second = h.write_msg2(0).unwrap();
    assert_eq!(v.read_msg2(&second[2..], 3), Err(HsError::Noise(NoiseError::Decrypt)));
    assert!(v.hs.remote_static().is_none());
    assert!(!v.hs.is_finished());
}

#[test]
fn changed_or_misframed_messages_cannot_be_retried() {
    for n in [HFS_MSG1_LEN - 1, HFS_MSG1_LEN + 1] {
        let (_, mut h, m1) = selected();
        assert!(h.read_hfs_msg1(&vec![0; n]).is_err());
        assert!(h.read_hfs_msg1(&m1).is_err());
        assert!(h.write_msg2(0).is_err());
    }
    for n in [HFS_MSG2_LEN - 1, HFS_MSG2_LEN + 1] {
        let (mut v, mut h, m1) = selected();
        h.read_hfs_msg1(&m1).unwrap();
        let second = h.write_msg2(0).unwrap();
        assert!(v.read_msg2(&vec![0; n], 3).is_err());
        assert!(v.read_msg2(&second[2..], 3).is_err());
    }
    for index in [0, 32, 1135, 1136, 1184, 1234] {
        let (mut v, mut h, m1) = selected();
        h.read_hfs_msg1(&m1).unwrap();
        let second = h.write_msg2(0).unwrap();
        let mut changed = second[2..].to_vec();
        changed[index] ^= 1;
        assert!(v.read_msg2(&changed, 3).is_err());
        assert!(v.hs.remote_static().is_none());
        assert!(v.read_msg2(&second[2..], 3).is_err());
    }
    for too_large in [false, true] {
        let (mut v, mut h, m1) = selected();
        h.read_hfs_msg1(&m1).unwrap();
        let second = h.write_msg2(0).unwrap();
        v.read_msg2(&second[2..], 3).unwrap();
        let third = v.write_msg3(0);
        let mut changed = third[2..].to_vec();
        if too_large {
            changed.resize(MAX_HANDSHAKE_MSG + 1, 0);
        } else {
            *changed.last_mut().unwrap() ^= 1;
        }
        assert!(h.read_msg3(&changed).is_err());
        assert!(h.hs.remote_static().is_none());
        assert!(h.read_msg3(&third[2..]).is_err());
    }
}

#[test]
fn ordinary_identity_transcripts() {
    use crate::identity_proof::{self as proof, Incoming, Proofs, Transcript};
    use crate::own_key::Role;
    use crate::protocol::{ClientMsg, HostMsg};
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::{Duration, Instant};

    let d: serde_json::Value = serde_json::from_str(include_str!("../../../docs/identity-vectors.json")).unwrap();
    let bytes = |v: &serde_json::Value| unhex(v.as_str().unwrap());
    let secret = |v: &serde_json::Value| StaticSecret::from(<[u8; 32]>::try_from(bytes(v)).unwrap());
    let mut count = 0;
    for s in ["accepted", "refused"].into_iter().flat_map(|k| d[k].as_array().unwrap()) {
        let flags = |k: &str| s[k].as_u64().unwrap() as u8;
        let (hf, vf) = (flags("host_flags"), flags("viewer_flags"));
        if vf & VIEWER_FLAG_PAIR_REQUEST != 0 && s["name"] != "session offer only 3/3" {
            continue;
        }
        count += 1;
        let mut v = ViewerHandshake::new(secret(&d["viewer_static"]), "viewer", Some(secret(&s["trial_ephemeral"])), Some(bytes(&s["viewer_nonce"]).try_into().unwrap()));
        let offer = v.first_flight();
        assert_eq!(hex(&offer), s["offer"]);
        let selection = bytes(&s["selection"]).try_into().unwrap();
        let rev = v.select(&selection).unwrap();
        let start = if rev == HFS_VERSION { HostHandshake::read_first } else { HostHandshake::read_first_legacy };
        let mut h = start(secret(&d["host_static"]), &offer[..24], &offer[26..], Some(secret(&s["host_ephemeral"])), Some(bytes(&s["host_nonce"]).try_into().unwrap())).unwrap();
        if rev == HFS_VERSION {
            assert_eq!(h.hfs_selection(), Some(selection));
            let seed = bytes(&d["kem_seed"]).try_into().unwrap();
            v.hs.fix_hfs_initiator(secret(&s["viewer_ephemeral"]), seed);
            let first = v.write_hfs_msg1().unwrap();
            assert_eq!(hex(&first[2..]), s["msg1"]);
            h.read_hfs_msg1(&first[2..]).unwrap();
            let ct = bytes(&d["kem_ciphertext"]);
            let shared = mlkem::KeyPair::from_seed(seed).decapsulate(&ct).unwrap();
            h.hs.fix_hfs_responder(secret(&s["host_ephemeral"]), ct.try_into().unwrap(), shared);
        }
        let second = h.write_msg2(hf).unwrap();
        let msg2 = &second[if rev == HFS_VERSION { 2 } else { 10 }..];
        assert_eq!(hex(msg2), s["msg2"]);
        let (host, hi) = v.read_msg2(msg2, rev).unwrap();
        let third = v.write_msg3(vf);
        assert_eq!(hex(&third[2..]), s["msg3"]);
        let (viewer, vi) = h.read_msg3(&third[2..]).unwrap();
        let nonce = h.nonce;
        let (ve, he) = (v.finish(), h.finish());
        assert_eq!(ve.handshake_hash, he.handshake_hash);
        assert_eq!(hex(&he.handshake_hash), s["handshake_hash"]);
        assert_eq!(sas_text(sas_code(&he.handshake_hash, &vi.nonce, &nonce)), s["sas"]);
        let t = Transcript { h: he.handshake_hash, viewer, host };
        let error = s["error"].as_str().unwrap_or("");
        let negotiated = proof::negotiated(rev, hi.flags, vi.flags);
        if matches!(error, "identity bit outside revision 3" | "pair bit alone" | "proof without offer") {
            assert!(negotiated.is_err());
            continue;
        }
        let both = negotiated.unwrap();
        // The four B-only "proof required" cases remain ordinary X sessions in A.
        if error == "proof required" {
            assert!(!both);
            continue;
        }
        let dir = crate::cloud::store::temp_dir("proof-vector");
        let mut pins = crate::config::Store::open(Some(dir.clone())).0;
        pins.pin_host("host:1", &host, "host").unwrap();
        let mut trust = crate::host::trust::HostConfig::default();
        trust.add("viewer", &viewer, std::time::SystemTime::now());
        let path = dir.join(crate::host::trust::CONFIG_FILE);
        trust.save(&path).unwrap();
        let key = |k: &str| crate::mldsa::SigningKey::from_seed(&mut bytes(&d[k])).unwrap();
        let at_host = Proofs::new(key("host_m_seed"), path);
        let at_viewer = Proofs::new(key("viewer_m_seed"), pins.path().unwrap());
        let mut c2s = (Sealer::new(ve.send_key()), Opener::new(he.recv_key()));
        let mut s2c = (Sealer::new(he.send_key()), Opener::new(ve.recv_key()));
        let records = s["records"].as_array().unwrap();
        for (index, record) in records.iter().enumerate() {
            let sending = record["sender"] == "viewer";
            let ((seal, open), from, local, checker, peer) = if sending {
                (&mut c2s, Role::Viewer, Role::Host, &at_host, viewer)
            } else {
                (&mut s2c, Role::Host, Role::Viewer, &at_viewer, host)
            };
            let plaintext = bytes(&record["plaintext"]);
            let counter = seal.counter();
            assert_eq!(counter, record["counter"].as_u64().unwrap());
            let wire = seal.seal(&plaintext);
            assert_eq!(hex(&wire), record["record"]);
            if !both || counter != 0 {
                let pt = open.read_record(&mut wire.as_slice(), &mut vec![]).unwrap();
                let hello = if sending {
                    matches!(ClientMsg::decode(&pt), Ok(ClientMsg::ClientHello { .. }))
                } else {
                    matches!(HostMsg::decode_slice(&pt), Ok(HostMsg::ServerHello { .. }))
                };
                assert_eq!(hello, !error.starts_with("wrong order") || index + 1 != records.len());
                continue;
            }
            let last = index + 1 == records.len();
            let frame = match proof::receive(wire.as_slice(), open, from) {
                Err(_) => { assert!(last && error.starts_with("wrong length")); continue; }
                Ok(Incoming::Refusal(code)) => { assert!(last); assert_eq!(error, format!("AuthResult {code}")); continue; }
                Ok(Incoming::Proof(frame)) => frame,
            };
            let mut p = checker.pairing(local, peer).unwrap();
            let changed = last && error == "different key";
            if changed {
                p.entry = Some(crate::peer_identity::PeerIdentity { mldsa65: [0; 32], required: true });
            }
            let (hash, outcome) = checker.check(&t, &frame, Some(p), local, Instant::now() + Duration::from_secs(5)).unwrap();
            use crate::identity_details::Outcome;
            assert_eq!(outcome, if !last || error.is_empty() { Outcome::Saved } else { Outcome::One }, "{}", s["name"]);
            let saved = checker.pairing(local, peer).unwrap().entry;
            assert_eq!(checker.counts.checks.load(Relaxed), usize::from(!changed));
            assert_eq!(saved.map(|p| (p.mldsa65, p.required)), (!last || error.is_empty()).then_some((hash, false)), "{}", s["name"]);
        }
    }
    assert_eq!(count, 33);
}

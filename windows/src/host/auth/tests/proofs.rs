use super::*;
use crate::config;
use crate::host::trust;
use crate::net::{Auth, SessionKind};
use std::sync::atomic::Ordering::Relaxed;

fn peers() -> (Arc<HostCtx>, Auth, std::path::PathBuf) {
    let dir = crate::cloud::store::temp_dir("proofs");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (mut host, _) = ctx(Some(true));
    let c = Arc::get_mut(&mut host).unwrap();
    let mut v = Identity::generate();
    c.trust = TrustStore::new(Some(dir.join(trust::CONFIG_FILE)), HostConfig::default());
    c.trust.add("viewer", &v.public()).unwrap();
    config::Store::open(Some(dir.clone())).0.pin_host("test:1", &c.identity.public(), "host").unwrap();
    c.identity.load_proofs(&dir, Role::Host, true);
    v.load_proofs(&dir, Role::Viewer, true);
    let a = viewer_auth(&v, Some(c.identity.public()), TestUi::new(true));
    (host, a, dir)
}

fn work(id: &Identity) -> [usize; 4] {
    let n = &id.proofs.as_ref().unwrap().counts;
    [&n.hashes, &n.checks, &n.saves, &n.signs].map(|v| v.load(Relaxed))
}

fn files() -> ClientMsg {
    ClientMsg::FilesHello { version: 2, flags: 0, client_name: "viewer".into() }
}

#[test]
fn ordinary_and_files_learn_once_and_skip_a_changed_key() {
    let (h, mut a, dir) = peers();
    assert_eq!(run_with(&h, &a, &files()).0.unwrap().identity_check, Outcome::Saved);
    for id in [&h.identity, &a.identity] {
        assert_eq!(work(id), [1, 1, 1, 1]);
    }
    let saved = || trust::peer_identity(&dir.join(trust::CONFIG_FILE), &a.identity.public()).unwrap().unwrap();
    let old = saved();
    h.open_pairing(Duration::from_secs(30));
    assert_eq!(run(&h, &a).0.unwrap().identity_check, Outcome::Both);
    assert_eq!(work(&h.identity), [2, 2, 1, 2]);
    assert_eq!(work(&a.identity), [2, 2, 1, 2]);
    // A restored viewer still has its paired X key.
    let new_dir = dir.join("new");
    std::fs::create_dir(&new_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut replacement = Identity::from_bytes(a.identity.secret().to_bytes());
    replacement.load_proofs(&new_dir, Role::Viewer, false);
    let mut restored = a.clone();
    restored.identity = replacement;
    assert!(run(&h, &restored).0.is_ok());
    assert_eq!(work(&h.identity), [3, 2, 1, 3]);
    assert_eq!(saved(), old);
    a.kind = SessionKind::Managed;
    assert!(run(&h, &a).0.is_ok());
    assert_eq!(work(&h.identity), [3, 2, 1, 3]);
}

#[test]
fn reverse_connection_proves_both_keys_without_pairing() {
    let (h, a, _) = peers();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let ctx = h.clone();
    let host = thread::spawn(move || answer_hello(TcpStream::connect(address).unwrap(), address.ip(), &ctx));
    let (s, peer) = listener.accept().unwrap();
    let viewer = Connection::from_stream_timeout(s, &a, &hello(), PREAUTH_TIMEOUT, &|| panic!("unexpected pairing"), Some(peer.ip())).unwrap();
    assert_eq!(viewer.identity_check, Outcome::Saved);
    viewer.stop();
    assert!(!host.join().unwrap().unwrap().1);
    assert_eq!(work(&h.identity), [1; 4]);
    assert_eq!(work(&a.identity), [1; 4]);
}

#[test]
fn reverse_listener_waits_longer_for_server_hello_only_with_both_proofs() {
    use crate::peers::{accept_admitted, Backoff};
    for (host_on, viewer_on) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut h, mut a, _) = peers();
        if !host_on {
            Arc::get_mut(&mut h).unwrap().identity.proofs = None;
        }
        if !viewer_on {
            a.identity.proofs = None;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let host = thread::spawn(move || {
            let mut au = accept(TcpStream::connect(address).unwrap(), address.ip(), &h).unwrap();
            thread::sleep(Duration::from_millis(900));
            if host_on && viewer_on {
                let config = crate::protocol::VideoConfig {
                    width: 1920, height: 1080, codec: crate::protocol::Codec::H264, chroma: 0, color: 0, scale: 1.5,
                };
                let reply = HostMsg::ServerHello { version: 2, host_name: "host".into(), config };
                (&au.stream).write_all(&au.sealer.seal(&reply.encode())).unwrap();
                let _ = au.opener.read_record(&mut au.stream, &mut Vec::new());
            }
        });
        let result = accept_admitted(
            &listener, &a, &files(), &std::sync::atomic::AtomicBool::new(false), &Vec::new,
            &mut Backoff::default(), Duration::from_millis(600),
        );
        if host_on && viewer_on {
            result.unwrap().unwrap().0.stop();
        } else {
            let err = result.err().unwrap();
            assert!(err.slow_connection() && !err.nobody_there() && !err.is_final(), "{err:?}");
        }
        host.join().unwrap();
    }
}

#[test]
fn racing_routes_exchange_proofs_only_on_the_winner() {
    let (h, a, _) = peers();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let ctx = h.clone();
    let hosts = thread::spawn(move || {
        // Hold the replies until the usual route and both fallbacks have connected.
        let routes: Vec<_> = (0..3).map(|_| listener.accept().unwrap()).collect();
        let handles: Vec<_> = routes.into_iter().map(|(s, peer)| {
            let ctx = ctx.clone();
            thread::spawn(move || answer_hello(s, peer.ip(), &ctx))
        }).collect();
        handles.into_iter().map(|h| h.join().unwrap()).filter(Result::is_ok).count()
    });
    let turn = Arc::new(crate::net::Turn::default());
    let shared = turn.clone();
    let auth = a.clone();
    let connect = move |addr: &str| Connection::from_stream_in_turn(TcpStream::connect(addr)?, &auth, &hello(), &shared);
    let fallback = connect.clone();
    let viewer = crate::direct_way::race_fallbacks(vec![address.clone(); 2], &turn, fallback, move || connect(&address)).unwrap();
    assert_eq!(viewer.identity_check, Outcome::Saved);
    viewer.stop();
    assert_eq!(hosts.join().unwrap(), 1);
    assert!(turn.is_over());
    assert_eq!(work(&h.identity), [1; 4]);
    assert_eq!(work(&a.identity), [1; 4]);
}

#[test]
fn stranger_pairing_and_managed_bridge_do_no_proof_work() {
    let (h, mut a, _) = peers();
    let stranger = viewer_auth(&Identity::generate(), a.pinned, TestUi::new(true));
    assert!(matches!(run(&h, &stranger).1, Err(Failure::Rejected(AUTH_UNKNOWN_VIEWER))));
    h.open_pairing(Duration::from_secs(30));
    a.request_pairing = true;
    assert!(run(&h, &a).1.unwrap().1);
    assert_eq!(work(&a.identity), [0; 4]);
    assert_eq!(work(&h.identity), [0; 4]);
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let host = thread::spawn(move || accept_relay(l.accept().unwrap().0, "managed", &h));
    let mut v = ViewerHandshake::new(a.identity.secret(), "viewer", None, None);
    let (_, info) = crate::net::read_host_key(&mut s, &mut v, Instant::now() + PREAUTH_TIMEOUT).unwrap();
    assert_eq!(info.flags, 0);
    drop(s);
    assert!(host.join().unwrap().is_err());
}

#[test]
fn busy_or_unavailable_writer_never_refuses() {
    let (h, a, dir) = peers();
    let hp = dir.join(trust::CONFIG_FILE);
    let vp = dir.join(config::CONFIG_FILE);
    let locks = (trust::lock_config(&hp).unwrap(), config::lock_config(&vp).unwrap());
    assert!(run(&h, &a).0.is_ok());
    drop(locks);
    assert!(trust::peer_identity(&hp, &a.identity.public()).unwrap().is_none());
    assert!(config::peer_identity(&vp, &h.identity.public()).unwrap().is_none());
    for lock in [hp.with_extension("json.lock"), vp.with_extension("lock")] {
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
    }
    assert!(run(&h, &a).0.is_ok());
    assert!(trust::peer_identity(&hp, &a.identity.public()).unwrap().is_none());
    assert!(config::peer_identity(&vp, &h.identity.public()).unwrap().is_none());
}

#[test]
fn away_has_the_same_work_bound_without_address_charges() {
    let (h, a, _) = peers();
    let attempt = || {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let key = a.identity.public();
        let hc = h.clone();
        let host = thread::spawn(move || {
            accept_away(l.accept().unwrap().0, &key, &hc).map(|mut au| {
                assert!(au.hello.files_only);
                assert_eq!(au.sealer.counter(), 1);
                send(&au.stream, &mut au.sealer, &HostMsg::AuthResult { code: AUTH_BUSY }).unwrap();
                close_gracefully(&au.stream);
            })
        });
        assert!(matches!(Connection::connect(&addr.to_string(), &a, &files()), Err(ConnectError::Rejected(AUTH_BUSY))));
        host.join().unwrap()
    };
    let slots: Vec<_> = (0..MAX_PREAUTH_CONNECTIONS).map(|_| ProofSlot::take(&h).unwrap()).collect();
    assert_eq!(attempt(), Err(Failure::Rejected(AUTH_BUSY)));
    assert_eq!(work(&h.identity), [0; 4]);
    drop(slots);
    assert_eq!(attempt(), Ok(()));
    assert_eq!(work(&h.identity), [1, 1, 1, 1]);
    assert_eq!(work(&a.identity), [1, 1, 1, 2]);
    assert_eq!(h.proof_slots.load(Relaxed), 0);
    assert!(h.backoff.lock().unwrap().blocked([127, 0, 0, 1].into(), Instant::now()).is_none());
}

#[test]
fn bad_signature_continues_but_stalled_proof_cannot_extend_the_deadline() {
    for stalled in [false, true] {
        let (mut h, a, dir) = peers();
        if stalled {
            Arc::get_mut(&mut h).unwrap().preauth_timeout = Duration::from_millis(800);
        }
        let (mut s, host) = start_auth(&h);
        let mut v = ViewerHandshake::new(a.identity.secret(), "viewer", None, None);
        let (_, hi) = crate::net::read_host_key(&mut s, &mut v, Instant::now() + PREAUTH_TIMEOUT).unwrap();
        assert_eq!(hi.flags, proof::SESSION);
        let mut out = v.write_msg3(proof::SESSION);
        let est = v.finish();
        let mut seal = Sealer::new(est.send_key());
        let mut frame = vec![0; 5263];
        frame[0] = proof::PROOF;
        out.extend(seal.seal(&frame));
        if stalled {
            out.pop();
        } else {
            out.extend(seal.seal(&hello().encode()));
        }
        s.write_all(&out).unwrap();
        let result = host.join().unwrap();
        if stalled {
            assert!(result.err().unwrap().to_string().contains("timed out"));
            assert_eq!(work(&h.identity), [0; 4]);
        } else {
            assert_eq!(result.unwrap().identity_check, Outcome::One);
            assert_eq!(work(&h.identity), [1, 1, 0, 1]);
        }
        assert!(trust::peer_identity(&dir.join(trust::CONFIG_FILE), &a.identity.public()).unwrap().is_none());
    }
}

#[test]
fn signing_failure_after_offer_is_local_and_sticky() {
    let (h, a, _) = peers();
    h.identity.signer().unwrap().fail_sign.store(true, Relaxed);
    let (viewer, host) = run(&h, &a);
    assert!(viewer.is_err());
    let failure = host.unwrap_err();
    assert!(matches!(failure, Failure::LocalProof("identity signing failed")));
    assert!(!failure.charged());
    assert!(h.identity.signer().is_none());
    assert!(run(&h, &a).0.is_ok());
    assert_eq!(work(&h.identity), [1, 1, 1, 1]);
}

#[test]
fn viewer_signing_failure_ends_this_attempt() {
    let (h, a, _) = peers();
    a.identity.signer().unwrap().fail_sign.store(true, Relaxed);
    let (viewer, host) = run(&h, &a);
    assert!(matches!(viewer.err(), Some(ConnectError::SigningFailed)));
    assert!(ConnectError::SigningFailed.is_final());
    assert!(host.is_err());
    assert_eq!(work(&h.identity), [0; 4]);
    assert!(a.identity.signer().is_none());
}

#[test]
fn invalid_entry_is_left_intact() {
    let (h, a, dir) = peers();
    let p = dir.join(trust::CONFIG_FILE);
    let mut c = trust::HostConfig::load(&p).unwrap();
    c.extra.insert("identityKeys".into(), serde_json::json!({crate::util::hex(&a.identity.public()): {"required": true}}));
    c.save(&p).unwrap();
    let before = std::fs::read(&p).unwrap();
    assert!(run(&h, &a).0.is_ok());
    assert_eq!(work(&h.identity), [1, 1, 0, 1]);
    assert_eq!(std::fs::read(p).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn failed_save_after_check_still_answers_the_hello() {
    let (mut h, a, dir) = peers();
    let path = dir.join(format!("{}.json", "a".repeat(240)));
    std::fs::copy(dir.join(trust::CONFIG_FILE), &path).unwrap();
    let old = std::fs::read(&path).unwrap();
    // The settings and lock names fit, but the temporary file exceeds NAME_MAX.
    let c = Arc::get_mut(&mut h).unwrap();
    c.trust = TrustStore::new(Some(path.clone()), HostConfig::default());
    let key = crate::mldsa::SigningKey::from_seed(&mut [3; 32]).unwrap();
    c.identity.proofs = Some(Arc::new(proof::Proofs::new(key, path.clone())));
    assert!(run(&h, &a).0.is_ok());
    assert_eq!(work(&h.identity), [1, 1, 1, 1]);
    assert_eq!(std::fs::read(path).unwrap(), old);
}

/// The Swift test starts this process with an empty private directory. Exchange
/// public keys outside the session so each end can check what it actually saved.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "started by GlideKit's RustHostTests"]
fn glidekit_host() {
    use crate::peer_identity::PeerIdentity;
    use sha2::{Digest, Sha256};
    use std::fs;

    struct Confirm(std::path::PathBuf);
    impl LocalConfirm for Confirm {
        fn confirm(&self, req: &PairRequest, _: Arc<AtomicBool>) -> bool {
            fs::write(self.0.join("code.tmp"), &req.code).unwrap();
            fs::rename(self.0.join("code.tmp"), self.0.join("code")).unwrap();
            true
        }
    }

    let dir = std::path::PathBuf::from(std::env::var_os("GLIDE_INTEROP_DIR").unwrap());
    let path = dir.join(trust::CONFIG_FILE);
    let (mut id, new) = trust::load_or_create_identity(&dir).unwrap();
    id.start_proofs(&dir, Role::Host, new);
    let public = crate::own_key::load_or_create(&dir, Role::Host, &id.public()).unwrap().0;
    fs::write(dir.join("host.pub"), public.public_key()).unwrap();
    fs::write(dir.join("host.x"), id.public()).unwrap();
    let store = TrustStore::new(Some(path.clone()), HostConfig::default());
    let host = HostCtx::new(id, store, Arc::new(Confirm(dir.clone())));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    host.open_pairing(Duration::from_secs(30));
    fs::write(dir.join("port.tmp"), listener.local_addr().unwrap().port().to_string()).unwrap();
    fs::rename(dir.join("port.tmp"), dir.join("port")).unwrap();

    for (i, expected) in [[0; 4], [1; 4], [2, 2, 1, 2]].into_iter().enumerate() {
        let (stream, peer) = listener.accept().unwrap();
        let session = accept(stream, peer.ip(), &host).unwrap();
        assert_eq!(session.handshake_version, HFS_VERSION);
        assert_eq!(session.paired_now, i == 0);
        assert_eq!(session.viewer_key.as_slice(), fs::read(dir.join("viewer.x")).unwrap());
        let counts = host.identity.signer().map_or([0; 4], |_| work(&host.identity));
        assert_eq!(counts, expected, "session {i}: hashes, checks, saves, signatures");
        let saved = trust::peer_identity(&path, &session.viewer_key).unwrap();
        assert_eq!(saved, (i > 0).then(|| PeerIdentity {
            mldsa65: Sha256::digest(fs::read(dir.join("viewer.pub")).unwrap()).into(),
            required: false,
        }));
        crate::host::stream::run_test_session(session, "Rust", Arc::new(AtomicBool::new(false)));
    }
}

use super::*;
use crate::host::{auth, trust};

struct NoPairing;
impl auth::LocalConfirm for NoPairing {
    fn confirm(&self, _: &auth::PairRequest, _: Arc<AtomicBool>) -> bool {
        panic!("unexpected pairing")
    }
}

fn next(r: &Rig, listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let mut stream = None;
    r.until("viewer dialed", |_| {
        stream = listener.accept().ok();
        stream.is_some()
    });
    let (s, _) = stream.unwrap();
    s.set_nonblocking(false).unwrap();
    s
}

fn accept(r: &Rig) -> Result<auth::Authed, auth::Failure> {
    let trust = trust::TrustStore::new(Some(r.dir.join(trust::CONFIG_FILE)), Default::default());
    trust.add("viewer", &r.viewer_id.public()).unwrap();
    let ctx = auth::HostCtx::new(r.host_id.clone(), trust, Arc::new(NoPairing));
    let s = next(r, &r.host);
    let peer = s.peer_addr().unwrap().ip();
    auth::accept(s, peer, &ctx)
}

fn check_retry(mut r: Rig) {
    let key = r.host_id.public();
    let target = &r.shared.pin_target;
    r.until("new address pinned", |r| r.desk.store.lock().unwrap().config.pinned_key(target) == Some(key));
    let disk = Store::open(Some(r.dir.clone())).0.config;
    assert_eq!(disk.pinned_key(target), Some(key));
    assert_eq!(disk.dial_port(target), r.host.local_addr().unwrap().port());
    assert!(r.shared.just_known.lock().unwrap().is_none());
    r.shared.wake_session();
    let mut other = HostCfg::new(Identity::generate());
    other.pairing_open = true;
    assert!(matches!(serve(next(&r, &r.host), &other), Outcome::Closed(_)));
    r.until("changed key", |r| r.status().is_some_and(|s| s.contains("HOST KEY CHANGED")));
    assert!(r.desk.ui.shown.lock().unwrap().is_empty());
    r.quit();
}

#[test]
fn unknown_viewer_requires_the_same_key_on_retry() {
    let mut r = known_computer(false);
    r.start();
    assert_eq!(serve(next(&r, &r.host), &r.cfg(false)), Outcome::Rejected(protocol::AUTH_UNKNOWN_VIEWER));
    r.until("pair again", |r| r.shared.repair.load(Ordering::Relaxed));
    check_retry(r);
}

#[test]
fn close_before_server_hello() {
    let mut r = known_computer(false);
    r.start();
    drop(accept(&r).unwrap());
    check_retry(r);
}

#[test]
fn a_substitute_pins_the_key_before_either_fallback_in_the_same_round() {
    for inbound in [false, true] {
        let mut r = known_computer(false);
        let substitute = TcpListener::bind(("127.77.4.2", r.host.local_addr().unwrap().port())).unwrap();
        let saved = std::mem::replace(&mut r.host, substitute);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let listen_at = listener.local_addr().unwrap();
        let mut s = r.session.take().unwrap();
        s.connector.prefer_tailscale = true;
        let ts = crate::tailscale::parse_status_json(r#"{"BackendState":"Running","Self":{},
            "Peer":{"host":{"TailscaleIPs":["127.77.4.2","127.77.4.1"],"Online":true}}}"#).unwrap();
        let mut a = crate::net::tests::auth(&r.viewer_id, None, r.desk.ui.clone());
        a.target = r.shared.pin_target.clone();
        a.known = r.desk.store.lock().unwrap().config.known_keys(&a.target);
        let viewer = thread::spawn(move || {
            both_round(&s, &s.shared.pin_target, Some(&listener), &mut a, &s.connector.hello, &mut Default::default(),
                       &|_| {}, Some(&ts), &Arc::default(), &mut Default::default())
        });
        let host = accept(&r).unwrap();
        let fallback = if inbound {
            // Nothing at the saved address. Queue the incoming connection before the substitute closes.
            drop(saved);
            let calling = TcpStream::connect(listen_at).unwrap();
            drop(host);
            calling
        } else {
            drop(host);
            next(&r, &saved)
        };
        let mut other = HostCfg::new(Identity::generate());
        other.pairing_open = true;
        assert!(matches!(serve(fallback, &other), Outcome::Closed(_)));
        let attempt = viewer.join().unwrap();
        let changed = match attempt {
            Attempt::DialFailed(e) if !inbound => e,
            Attempt::InboundFailed(e) if inbound => e,
            _ => panic!("expected a failed fallback"),
        };
        assert!(matches!(changed, ConnectError::HostKeyChanged { pinned, .. } if pinned == r.host_id.public()));
        assert!(r.desk.ui.shown.lock().unwrap().is_empty());
        r.shared.quit();
    }
}

#[test]
fn timeout_before_server_hello() {
    let mut r = known_computer(false);
    r.start();
    let _silent = accept(&r).unwrap();
    r.until("answer timeout", |r| r.status().is_some_and(|s| s.contains("too slow")));
    check_retry(r);
}

#[test]
fn signing_failure_on_either_side() {
    for viewer in [true, false] {
        let mut r = known_computer(true);
        let id = if viewer { r.viewer_id.clone() } else { r.host_id.clone() };
        id.signer().unwrap().fail_sign.store(true, Ordering::Relaxed);
        r.start();
        assert!(accept(&r).is_err());
        assert!(id.signer().is_none());
        check_retry(r);
    }
}

#[test]
fn forgotten_while_waiting_for_server_hello() {
    let mut r = known_computer(false);
    r.start();
    let host = accept(&r).unwrap();
    assert!(r.desk.store.lock().unwrap().forget_host("10.0.0.5:7420").unwrap().is_some());
    drop(host);
    r.quit();
    assert!(r.desk.store.lock().unwrap().config.paired_keys().is_empty());
    assert!(Store::open(Some(r.dir.clone())).0.config.paired_keys().is_empty());
}

#[test]
fn first_success_learns_before_saving_the_address() {
    let mut r = known_computer(true);
    r.start();
    let mut host = accept(&r).unwrap();
    let config = VideoConfig { width: 64, height: 64, codec: protocol::Codec::Hevc, chroma: 0, color: 0, scale: 1.0 };
    send(&mut host.stream, &mut host.sealer, &[HostMsg::ServerHello { version: 2, host_name: "Studio".into(), config }]);
    r.until("connected", |r| r.seen().iter().any(|e| e == "connected"));
    let disk = Store::open(Some(r.dir.clone())).0;
    assert_eq!(disk.config.pinned_key(&r.shared.pin_target), Some(r.host_id.public()));
    assert!(crate::config::peer_identity(&disk.path().unwrap(), &r.host_id.public()).unwrap().is_some());
    assert_eq!(r.viewer_id.signer().unwrap().counts.saves.load(Ordering::Relaxed), 1);
    assert!(r.shared.just_known.lock().unwrap().is_some());
    r.shared.quit();
    drop(host);
    r.quit();
}

use super::super::wire::{self, Button, MOD_ALT};
use super::*;
use crate::handshake::{ViewerHandshake, HOST_PREAMBLE_LEN, VIEWER_FLAG_PAIR_REQUEST};

const KIM: &str = "S-1-5-21-1-2-3-1001";
const LEE: &str = "S-1-5-21-1-2-3-1002";
const BOTH: Permissions = Permissions { prompts: true, lock: true };
const UNKNOWN: Screen = Screen { prompt: 0, kind: Kind::Other, access: Access::None, why: Why::None };
const YES: Input = Input::KeyPress { usage: 0x1C, modifiers: MOD_ALT };

#[derive(Default)]
struct List(HashMap<(Key, String), Permissions>);

impl Allowed for List {
    fn find(&self, viewer: &Key, account: &str) -> Option<Permissions> {
        self.0.get(&(*viewer, account.to_string())).copied()
    }
}

fn secret(n: u8) -> StaticSecret {
    StaticSecret::from([n; 32])
}

fn public(n: u8) -> Key {
    handshake::identity_public(&secret(n))
}

/// The broker with a clock that the test moves.
struct Pc {
    b: Broker<List>,
    now: Instant,
    next: u64,
    /// What came out besides the bytes for viewers.
    out: Vec<Out>,
    bytes: HashMap<Conn, Vec<u8>>,
    /// The service says nothing more, though it is still there.
    hangs: bool,
}

/// One inner connection, seen from the viewer.
struct Viewer {
    conn: Conn,
    opener: Option<Opener>,
    sealer: Option<Sealer>,
    code: u32,
    /// The latest challenge.
    challenge: Challenge,
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

impl Pc {
    fn new() -> Pc {
        let mut list = List::default();
        list.0.insert((public(1), KIM.into()), BOTH);
        Pc { b: Broker::new(secret(100), list), now: Instant::now(), next: 1, out: vec![], bytes: HashMap::new(), hangs: false }
    }

    fn collect(&mut self) {
        for o in self.b.take() {
            match o {
                Out::Send(c, b) => self.bytes.entry(c).or_default().extend(b),
                o => self.out.push(o),
            }
        }
    }

    /// Lets time pass in small steps, as the real timer does. The service goes on reporting its screen.
    fn pass(&mut self, d: Duration) {
        let end = self.now + d;
        while self.now < end {
            self.now = (self.now + ms(100)).min(end);
            if let Some((s, _)) = self.b.screens.get(&7).copied().filter(|_| !self.hangs) {
                self.b.screen(7, s, self.now, self.now);
            }
            self.b.tick(self.now);
        }
        self.collect();
    }

    fn open(&mut self, session: Session, account: &str) -> Conn {
        let c = Conn(self.next);
        self.next += 1;
        self.b.open(c, session, account, self.now);
        self.collect();
        c
    }

    fn data(&mut self, c: Conn, b: &[u8]) {
        self.b.data(c, b, self.now);
        self.collect();
    }

    /// A viewer up to and including msg3. None: the broker ended it before.
    fn connect(&mut self, key: u8, session: Session, account: &str, pair: bool) -> Option<Viewer> {
        let conn = self.open(session, account);
        let mut hs = ViewerHandshake::with_suite(&SECURE, secret(key), "Studio Mac", None, None);
        let first = hs.first_flight();
        self.data(conn, &first);
        let b = self.bytes.remove(&conn)?;
        let version = SECURE.parse_host_preamble(b[..HOST_PREAMBLE_LEN].try_into().unwrap()).ok()?;
        let (host, info) = hs.read_msg2(&b[HOST_PREAMBLE_LEN + 2..], version).unwrap();
        assert_eq!(host, public(100));
        assert_eq!(info.pairing_open(), self.b.window.as_ref().is_some_and(|w| w.session == session));
        let m3 = hs.write_msg3(if pair { VIEWER_FLAG_PAIR_REQUEST } else { 0 });
        let nonce = hs.nonce();
        let est = hs.finish();
        self.data(conn, &m3);
        let mut v = Viewer {
            conn,
            opener: Some(Opener::new(est.recv_key())),
            sealer: Some(Sealer::new(est.send_key())),
            code: 0,
            challenge: [0; 16],
        };
        if pair {
            // Only looks: the caller reads the messages.
            let mut all = self.bytes.get(&conn).cloned().unwrap_or_default();
            let mut look = Opener::new(est.recv_key());
            if all.len() > 4 {
                let n = u32::from_le_bytes(all[..4].try_into().unwrap()) as usize;
                let mut body = all.drain(..4 + n).skip(4).collect::<Vec<u8>>();
                look.open_in_place(&mut body).unwrap();
                if let Ok(ToViewer::PairReveal(n_h)) = ToViewer::decode(&body) {
                    assert_eq!(info.commitment, SECURE.commitment(&n_h));
                    v.code = SECURE.sas_code(&est.handshake_hash, &nonce, &n_h);
                }
            }
        }
        Some(v)
    }

    /// The messages for this viewer since the last call.
    fn read(&mut self, v: &mut Viewer) -> Vec<ToViewer> {
        let b = self.bytes.remove(&v.conn).unwrap_or_default();
        let mut at = 0;
        let mut msgs = vec![];
        while at < b.len() {
            let n = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            let mut body = b[at + 4..at + 4 + n].to_vec();
            v.opener.as_mut().unwrap().open_in_place(&mut body).unwrap();
            let m = ToViewer::decode(&body).unwrap();
            if let ToViewer::Challenge(c) = &m {
                v.challenge = *c;
            }
            msgs.push(m);
            at += 4 + n;
        }
        msgs
    }

    /// Like `read`, without the challenges.
    fn news(&mut self, v: &mut Viewer) -> Vec<ToViewer> {
        self.read(v).into_iter().filter(|m| !matches!(m, ToViewer::Challenge(_))).collect()
    }

    fn send(&mut self, v: &mut Viewer, m: ToBroker) {
        let b = v.sealer.as_mut().unwrap().seal(&m.encode());
        self.data(v.conn, &b);
    }

    fn input(&mut self, v: &mut Viewer, prompt: u64, input: Input) {
        self.send(v, ToBroker::Input { challenge: v.challenge, prompt, input });
    }

    fn screen(&mut self, s: Screen) {
        self.b.screen(7, s, self.now, self.now);
        self.collect();
    }

    fn frame(&mut self, prompt: u64, keyframe: bool) {
        self.b.frame(7, prompt, (1920, 1080), keyframe, vec![0, 0, 0, 1, 0x65], self.now);
        self.collect();
    }

    fn out(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    /// The input that reached the helper.
    fn arrived(&mut self) -> Vec<(u64, Input)> {
        self.out().into_iter().filter_map(|o| if let Out::Input { prompt, input, .. } = o { Some((prompt, input)) } else { None }).collect()
    }

    fn is_open(&self, v: &Viewer) -> bool {
        self.b.links.contains_key(&v.conn)
    }

    /// An allowed viewer at a prompt that it has seen for long enough.
    fn at_prompt(prompt: u64) -> (Pc, Viewer) {
        let mut pc = Pc::new();
        let mut v = pc.connect(1, 7, KIM, false).unwrap();
        pc.screen(Screen::DESKTOP);
        pc.screen(Screen::open(Kind::Prompt, prompt));
        pc.see(&mut v, prompt);
        pc.out();
        (pc, v)
    }

    /// The prompt's first picture arrives, is shown, and the broker's 500 ms pass.
    fn see(&mut self, v: &mut Viewer, prompt: u64) {
        self.frame(prompt, true);
        let id = self.news(v).iter().rev().find_map(|m| if let ToViewer::Frame { frame_id, .. } = m { Some(*frame_id) } else { None }).unwrap();
        self.send(v, ToBroker::Shown { prompt, frame_id: id });
        self.pass(ms(500));
        self.read(v);
    }
}

fn failed(out: &[Out]) -> usize {
    out.iter().filter(|o| matches!(o, Out::PairingFailed(_))).count()
}

// ---- who may connect ----

#[test]
fn an_allowed_viewer_hears_the_screen_first() {
    let mut pc = Pc::new();
    let mut v = pc.connect(1, 7, KIM, false).unwrap();
    assert_eq!(pc.out(), [Out::Viewer(7, Some(public(1)))]);
    let m = pc.read(&mut v);
    assert_eq!(m[0], ToViewer::Screen(UNKNOWN), "until the service has looked");
    assert!(matches!(m[1], ToViewer::Challenge(_)) && m.len() == 2);
    pc.screen(Screen::DESKTOP);
    assert_eq!(pc.read(&mut v), [ToViewer::Screen(Screen::DESKTOP)]);
}

/// The desktop that was reported for one viewer says nothing to the next: the service has to look again.
#[test]
fn an_earlier_viewers_screen_doesnt_count() {
    let mut pc = Pc::new();
    let first = pc.connect(1, 7, KIM, false).unwrap();
    pc.screen(Screen::DESKTOP);
    let mut second = pc.connect(1, 7, KIM, false).unwrap();
    assert!(!pc.is_open(&first));
    assert_eq!(pc.news(&mut second), [ToViewer::Screen(UNKNOWN)], "replaced");
    pc.screen(Screen::DESKTOP);
    pc.b.closed(second.conn);
    let mut third = pc.connect(1, 7, KIM, false).unwrap();
    assert_eq!(pc.news(&mut third), [ToViewer::Screen(UNKNOWN)], "after it was gone");
}

#[test]
fn a_screen_that_nobody_checked_is_never_the_desktop() {
    let mut pc = Pc::new();
    let mut v = pc.connect(1, 7, KIM, false).unwrap();
    assert_eq!(pc.read(&mut v)[0], ToViewer::Screen(Screen::closed(Kind::Other, Why::None)));
    // Another session's desktop says nothing about this one, and an impossible report opens nothing.
    pc.b.screen(8, Screen::DESKTOP, pc.now, pc.now);
    pc.screen(Screen { prompt: 0, kind: Kind::Prompt, access: Access::Control, why: Why::None });
    assert_eq!(pc.news(&mut v), []);
}

#[test]
fn a_service_that_hangs_leaves_no_old_screen_standing() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.see(&mut v, 5);
    pc.input(&mut v, 5, YES);
    assert_eq!(pc.arrived(), [(5, YES)]);
    let unknown = ToViewer::Screen(Screen::closed(Kind::Other, Why::None));
    for real in [Screen::DESKTOP, Screen::open(Kind::Prompt, 6)] {
        pc.hangs = false;
        pc.screen(real);
        pc.pass(ms(5000));
        assert_eq!(pc.news(&mut v), [ToViewer::Screen(real)], "it goes on reporting");
        pc.hangs = true;
        pc.pass(SCREEN_AGE);
        assert_eq!(pc.news(&mut v), []);
        pc.pass(ms(100));
        assert_eq!(pc.news(&mut v), std::slice::from_ref(&unknown));
        pc.input(&mut v, real.prompt, YES);
        assert_eq!(pc.arrived(), []);
        pc.pass(ms(5000));
        pc.read(&mut v);
    }
    // It works again: the same screen, told anew.
    pc.screen(Screen::DESKTOP);
    assert!(pc.news(&mut v).contains(&ToViewer::Screen(Screen::DESKTOP)));
}

#[test]
fn unknown_viewers_and_other_accounts_get_nothing() {
    for (key, account) in [(2, KIM), (1, LEE)] {
        let mut pc = Pc::new();
        pc.screen(Screen::DESKTOP);
        let mut v = pc.connect(key, 7, account, false).unwrap();
        assert_eq!(pc.read(&mut v), [ToViewer::AuthResult(1)]);
        assert_eq!(pc.out(), [Out::Close(v.conn, End::Done)]);
    }
}

#[test]
fn taking_a_viewer_off_the_list_ends_its_connection() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.b.allowed_mut().0.insert((public(1), KIM.into()), Permissions { prompts: false, lock: true });
    pc.b.recheck(pc.now);
    pc.collect();
    assert_eq!(pc.news(&mut v), [ToViewer::Screen(Screen::closed(Kind::Prompt, Why::NotAllowed))]);
    pc.b.allowed_mut().0.clear();
    pc.b.recheck(pc.now);
    pc.collect();
    assert!(!pc.is_open(&v));
    assert_eq!(pc.out(), [Out::Close(v.conn, End::Done), Out::Viewer(7, None)]);
}

#[test]
fn each_permission_opens_its_own_screen_only() {
    let cases = [
        (Permissions { prompts: true, lock: false }, Kind::Prompt, Kind::Lock),
        (Permissions { prompts: false, lock: true }, Kind::Lock, Kind::Prompt),
    ];
    for (may, yes, no) in cases {
        let mut pc = Pc::new();
        pc.b.allowed_mut().0.insert((public(1), KIM.into()), may);
        let mut v = pc.connect(1, 7, KIM, false).unwrap();
        pc.screen(Screen::open(no, 3));
        assert_eq!(pc.news(&mut v), [ToViewer::Screen(UNKNOWN), ToViewer::Screen(Screen::closed(no, Why::NotAllowed))]);
        pc.frame(3, true);
        pc.input(&mut v, 3, YES);
        assert_eq!(pc.news(&mut v), [ToViewer::InputDropped { drop: 1, why: Dropped::OtherPrompt }], "no picture");
        assert_eq!(pc.arrived(), []);
        pc.screen(Screen::open(yes, 4));
        assert_eq!(pc.news(&mut v), [ToViewer::Screen(Screen::open(yes, 4))]);
    }
    // Neither permission opens what isn't known, or another session.
    for kind in [Kind::Other, Kind::OtherSession] {
        let mut pc = Pc::new();
        let mut v = pc.connect(1, 7, KIM, false).unwrap();
        pc.read(&mut v);
        pc.screen(Screen { prompt: 9, kind, access: Access::Control, why: Why::None });
        assert!(pc.news(&mut v).iter().all(|m| matches!(m, ToViewer::Screen(Screen { access: Access::None, .. }))));
    }
}

#[test]
fn only_a_finished_connection_of_an_allowed_viewer_replaces_one() {
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    pc.screen(Screen::DESKTOP);
    let v = pc.connect(1, 7, KIM, false).unwrap();
    pc.out();
    // An unfinished handshake, a stranger, a pairing, and another session.
    pc.open(7, KIM);
    assert!(pc.connect(2, 7, KIM, false).is_some());
    let p = pc.connect(3, 7, KIM, true).unwrap();
    assert!(pc.is_open(&p));
    pc.b.allowed_mut().0.insert((public(1), LEE.into()), BOTH);
    pc.connect(1, 8, LEE, false).unwrap();
    assert!(pc.is_open(&v));
    pc.out();
    let w = pc.connect(1, 7, KIM, false).unwrap();
    assert!(!pc.is_open(&v) && pc.is_open(&w));
    assert_eq!(pc.out(), [Out::Close(v.conn, End::Done), Out::Viewer(7, Some(public(1)))]);
}

#[test]
fn handshakes_are_limited_per_session() {
    let mut pc = Pc::new();
    for _ in 0..HANDSHAKES_PER_SESSION {
        assert!(pc.connect(1, 7, KIM, false).is_some());
    }
    assert!(pc.connect(1, 7, KIM, false).is_none());
    pc.b.allowed_mut().0.insert((public(1), LEE.into()), BOTH);
    assert!(pc.connect(1, 8, LEE, false).is_some(), "another account isn't affected");
    pc.now += MINUTE;
    assert!(pc.connect(1, 7, KIM, false).is_some());
    // Every session with a place gets its own, whatever the others do.
    let mut pc = Pc::new();
    for s in (0..crate::secure::pipe_a::PLACES as u32).flat_map(|s| [s; HANDSHAKES_PER_SESSION]) {
        let c = pc.open(s, KIM);
        assert!(pc.b.links.contains_key(&c), "session {s}");
        pc.out();
    }
    // And in all.
    let mut pc = Pc::new();
    let opened = (0..20u32).flat_map(|s| [s; 9]).filter(|s| pc.open(*s, KIM).0 > 0 && !pc.out().iter().any(|o| matches!(o, Out::Close(_, End::Busy)))).count();
    assert!(opened < 20 * 9);
    assert_eq!(pc.b.handshakes.len(), HANDSHAKES_IN_ALL);
}

#[test]
fn an_unfinished_handshake_ends_by_itself() {
    let mut pc = Pc::new();
    let c = pc.open(7, KIM);
    pc.data(c, &SECURE.client_preamble());
    pc.pass(ms(4900));
    assert_eq!(pc.out(), []);
    pc.pass(ms(100));
    assert_eq!(pc.out(), [Out::Close(c, End::Done)]);
}

#[test]
fn other_versions_and_ordinary_sessions_are_refused() {
    let mut pc = Pc::new();
    let c = pc.open(7, KIM);
    let first = ViewerHandshake::new(secret(1), "t", None, None).first_flight();
    pc.data(c, &first);
    assert_eq!(pc.out(), [Out::Close(c, End::Protocol)]);
    let c = pc.open(7, KIM);
    let mut first = ViewerHandshake::with_suite(&SECURE, secret(1), "t", None, None).first_flight();
    first[4..8].copy_from_slice(&[9, 0, 9, 0]);
    pc.data(c, &first);
    assert_eq!(pc.out(), [Out::Close(c, End::Versions)]);
    assert_eq!(pc.bytes[&c], SECURE.host_preamble(1, handshake::ST_UNSUPPORTED_VERSION));
}

// ---- pairing ----

fn pairing(pc: &mut Pc, key: u8) -> Viewer {
    let mut v = pc.connect(key, 7, KIM, true).unwrap();
    assert!(matches!(pc.read(&mut v)[..], [ToViewer::PairReveal(_)]));
    v
}

#[test]
fn pairing_needs_the_typed_code_and_then_the_viewer() {
    let mut pc = Pc::new();
    pc.screen(Screen::DESKTOP);
    pc.b.window(Some(7));
    let mut v = pairing(&mut pc, 2);
    let name = "Studio Mac".to_string();
    assert_eq!(pc.out(), [Out::Pairing { conn: v.conn, session: 7, viewer: public(2), name: name.clone(), code: v.code }]);
    pc.b.typed(v.conn, true, pc.now);
    pc.collect();
    assert_eq!(pc.read(&mut v), [ToViewer::AuthResult(0)]);
    assert_eq!(pc.out(), [Out::ShowCode { conn: v.conn, name: name.clone(), code: v.code }]);
    pc.send(&mut v, ToBroker::PairConfirm(true));
    assert_eq!(pc.out(), [Out::Allow { conn: v.conn, viewer: public(2), name }]);
    assert_eq!(pc.read(&mut v), [], "nothing before it is saved");
    pc.b.allowed_mut().0.insert((public(2), KIM.into()), BOTH);
    pc.b.saved(v.conn, true, pc.now);
    pc.collect();
    assert_eq!(pc.news(&mut v), [ToViewer::Screen(UNKNOWN)]);
    assert_eq!(pc.out(), [Out::CloseWindow, Out::Viewer(7, Some(public(2)))]);
    pc.screen(Screen::DESKTOP);
    assert_eq!(pc.news(&mut v), [ToViewer::Screen(Screen::DESKTOP)]);
}

#[test]
fn a_confirmation_too_early_or_a_no_allows_nothing() {
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    let mut v = pairing(&mut pc, 2);
    pc.send(&mut v, ToBroker::PairConfirm(true));
    assert!(pc.out().contains(&Out::Close(v.conn, End::Protocol)));
    pc.b.typed(v.conn, true, pc.now);
    let mut v = pairing(&mut pc, 2);
    pc.b.typed(v.conn, true, pc.now);
    pc.send(&mut v, ToBroker::PairConfirm(false));
    let out = pc.out();
    assert!(!out.iter().any(|o| matches!(o, Out::Allow { .. })));
    assert!(!pc.is_open(&v));
    assert_eq!(pc.b.window.as_ref().unwrap().failed, 2);
}

/// Every message in every phase, with the table and the messages of docs/secure-vectors.json.
#[test]
fn each_phase_accepts_only_its_messages() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/secure-vectors.json");
    let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut seen = 0;
    for (n, phase) in d["phases"]["broker"].as_array().unwrap().iter().enumerate() {
        for m in d["messages"]["to_broker"].as_array().unwrap() {
            let what = format!("{} in phase {}", m["name"], phase["phase"]);
            let hex = m["bytes"].as_str().unwrap();
            let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            let mut pc = Pc::new();
            // Ctrl+Alt+Del counts on the lock screen only.
            pc.screen(Screen::open(Kind::Lock, 0x0102030405060708));
            let mut v = if n < 2 {
                pc.b.window(Some(7));
                let v = pairing(&mut pc, 2);
                if n == 1 {
                    pc.b.typed(v.conn, true, pc.now);
                }
                v
            } else {
                pc.connect(1, 7, KIM, false).unwrap()
            };
            pc.collect();
            pc.out();
            let b = v.sealer.as_mut().unwrap().seal(&bytes);
            pc.data(v.conn, &b);
            if phase["accepts"].as_array().unwrap().contains(&m["name"]) {
                // The one accepted message that ends the connection says that the codes differ.
                let no = m["fields"]["yes"] == false;
                assert_eq!(pc.is_open(&v), !no, "{what}");
                assert!(!pc.out().contains(&Out::Close(v.conn, End::Protocol)), "{what}");
            } else {
                let mut out = vec![Out::Close(v.conn, End::Protocol)];
                out.push(if n < 2 { Out::PairingFailed(v.conn) } else { Out::Viewer(7, None) });
                assert_eq!(pc.out(), out, "{what}");
            }
            seen += 1;
        }
    }
    assert_eq!(seen, 39);
}

#[test]
fn every_lost_attempt_counts_and_three_close_the_window() {
    // A wrong code, a dropped connection, a timeout.
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    let mut v = pairing(&mut pc, 2);
    pc.b.typed(v.conn, false, pc.now);
    pc.collect();
    assert_eq!(pc.read(&mut v), [ToViewer::AuthResult(3)]);
    let v = pairing(&mut pc, 2);
    pc.b.closed(v.conn);
    let mut v = pairing(&mut pc, 2);
    pc.out();
    pc.pass(TYPING_TIME);
    assert_eq!(pc.read(&mut v), [ToViewer::AuthResult(4)]);
    let out = pc.out();
    assert_eq!(failed(&out), 1);
    assert!(out.contains(&Out::CloseWindow));
    let mut v = pc.connect(2, 7, KIM, true).unwrap();
    assert_eq!(pc.read(&mut v), [ToViewer::AuthResult(2)]);
    // Opening it again is a decision at the PC.
    pc.b.window(Some(7));
    pairing(&mut pc, 2);
}

#[test]
fn comparing_and_saving_end_too() {
    for confirm in [false, true] {
        let mut pc = Pc::new();
        pc.b.window(Some(7));
        let mut v = pairing(&mut pc, 2);
        pc.b.typed(v.conn, true, pc.now);
        if confirm {
            pc.send(&mut v, ToBroker::PairConfirm(true));
        }
        pc.pass(if confirm { SAVING_TIME } else { COMPARING_TIME });
        assert!(!pc.is_open(&v));
        pc.b.saved(v.conn, true, pc.now);
        pc.collect();
        assert!(pc.b.running(7).is_none(), "too late");
    }
    // The service couldn't save it.
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    let mut v = pairing(&mut pc, 2);
    pc.b.typed(v.conn, true, pc.now);
    pc.send(&mut v, ToBroker::PairConfirm(true));
    pc.b.saved(v.conn, false, pc.now);
    assert!(!pc.is_open(&v));
}

#[test]
fn a_man_in_the_middle_gets_another_code() {
    // The Mac talks to the attacker, and the attacker to the broker: two handshakes, two codes.
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    let attacker = pairing(&mut pc, 66);
    let mut mac = ViewerHandshake::with_suite(&SECURE, secret(2), "Studio Mac", None, None);
    let first = mac.first_flight();
    let (pre, m1) = (&first[..CLIENT_PREAMBLE_LEN], &first[CLIENT_PREAMBLE_LEN + 2..]);
    let mut false_broker = HostHandshake::read_first_with(&SECURE, secret(66), pre, m1, None, None).unwrap();
    let m2 = false_broker.write_msg2(HOST_FLAG_PAIRING_OPEN).unwrap();
    mac.read_msg2(&m2[HOST_PREAMBLE_LEN + 2..], 1).unwrap();
    let m3 = mac.write_msg3(VIEWER_FLAG_PAIR_REQUEST);
    false_broker.read_msg3(&m3[2..]).unwrap();
    let shown = SECURE.sas_code(&mac.finish().handshake_hash, &[1; 32], &false_broker.nonce);
    let asked = pc.out().into_iter().find_map(|o| if let Out::Pairing { code, .. } = o { Some(code) } else { None }).unwrap();
    // One in a million they agree; the service compares, so that is all there is to win.
    assert_eq!(attacker.code, asked);
    pc.b.typed(attacker.conn, shown == asked, pc.now);
    assert_eq!(pc.is_open(&attacker), shown == asked);
}

#[test]
fn only_the_session_of_the_window_can_pair() {
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    let v = pairing(&mut pc, 2);
    pc.out();
    for _ in 0..5 {
        let mut other = pc.connect(3, 8, LEE, true).unwrap();
        assert_eq!(pc.read(&mut other), [ToViewer::AuthResult(2)]);
    }
    assert!(pc.is_open(&v), "the running pairing goes on");
    assert_eq!(pc.b.window.as_ref().unwrap().failed, 0);
    assert_eq!(failed(&pc.out()), 0);
}

#[test]
fn two_viewers_at_once_both_lose() {
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    let mut a = pairing(&mut pc, 2);
    let mut b = pc.connect(3, 7, KIM, true).unwrap();
    assert_eq!(pc.read(&mut a), [ToViewer::AuthResult(2)]);
    assert_eq!(pc.read(&mut b), [ToViewer::AuthResult(5)]);
    assert!(pc.out().contains(&Out::CloseWindow));
    assert!(pc.b.window.is_none());
    // Also when the person has typed the code already: then without a message.
    pc.b.window(Some(7));
    let mut a = pairing(&mut pc, 2);
    pc.b.typed(a.conn, true, pc.now);
    pc.collect();
    pc.read(&mut a);
    pc.connect(3, 7, KIM, true).unwrap();
    assert_eq!(pc.read(&mut a), []);
    assert!(!pc.is_open(&a));
}

#[test]
fn the_same_viewer_asking_again_has_failed_once() {
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    let a = pairing(&mut pc, 2);
    let b = pairing(&mut pc, 2);
    assert!(!pc.is_open(&a) && pc.is_open(&b));
    assert_eq!(pc.b.window.as_ref().unwrap().failed, 1);
    pairing(&mut pc, 2);
    // The third failure ends the new attempt too.
    let mut d = pc.connect(2, 7, KIM, true).unwrap();
    assert_eq!(pc.read(&mut d), [ToViewer::AuthResult(2)]);
    assert!(pc.b.window.is_none() && !pc.is_open(&d));
}

#[test]
fn closing_the_window_ends_the_pairing() {
    let mut pc = Pc::new();
    pc.b.window(Some(7));
    let mut v = pairing(&mut pc, 2);
    pc.b.window(None);
    pc.collect();
    assert_eq!(pc.read(&mut v), [ToViewer::AuthResult(2)]);
    assert!(!pc.is_open(&v));
}

#[test]
fn names_cant_play_tricks() {
    assert_eq!(display_name("Studio Mac"), "Studio Mac");
    assert_eq!(display_name("a\u{202E}b\u{200B}c\nd\u{2028}e\u{7}"), "abcde");
    assert_eq!(display_name(&"x".repeat(300)).len(), 32);
    assert_eq!(display_name("Büro-Mac 事務所 🙂"), "Büro-Mac 事務所 🙂");
    for empty in ["", " \u{200F} ", "\u{E0041}"] {
        assert_eq!(display_name(empty), "unnamed computer");
    }
}

// ---- pictures and input ----

#[test]
fn a_prompt_can_be_answered() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.input(&mut v, 5, YES);
    pc.input(&mut v, 5, Input::Click { x: 1, y: 2, button: Button::Left });
    assert_eq!(pc.arrived(), [(5, YES), (5, Input::Click { x: 1, y: 2, button: Button::Left })]);
}

#[test]
fn a_new_prompt_starts_with_a_whole_picture() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.screen(Screen::open(Kind::Prompt, 6));
    assert_eq!(pc.out(), [Out::Keyframe { session: 7, prompt: 6 }]);
    pc.frame(5, true); // Late, of the prompt before.
    pc.frame(6, false);
    assert_eq!(pc.out(), [Out::Keyframe { session: 7, prompt: 6 }]);
    pc.frame(6, true);
    pc.frame(6, false);
    let m = pc.news(&mut v);
    let frames: Vec<_> = m.iter().filter_map(|m| if let ToViewer::Frame { prompt, keyframe, .. } = m { Some((*prompt, *keyframe)) } else { None }).collect();
    assert_eq!(frames, [(6, true), (6, false)]);
    // A new size also starts with a whole one, after its configuration.
    pc.b.frame(7, 6, (1280, 720), false, vec![1], pc.now);
    pc.b.frame(7, 6, (1280, 720), true, vec![1], pc.now);
    pc.collect();
    assert!(matches!(pc.news(&mut v)[..], [ToViewer::ScreenVideo { width: 1280, height: 720 }, ToViewer::Frame { keyframe: true, .. }]));
}

#[test]
fn input_waits_until_the_prompt_was_shown() {
    let dropped = |pc: &mut Pc, v: &mut Viewer| {
        pc.read(v);
        pc.input(v, 6, YES);
        assert_eq!(pc.arrived(), []);
        matches!(pc.news(v)[..], [ToViewer::InputDropped { why: Dropped::TooEarly, .. }])
    };
    // Never shown; shown for a frame that wasn't sent, for another prompt, or only just now.
    for shown in [None, Some((6, 99, 1000)), Some((6, 0, 1000)), Some((5, 2, 1000)), Some((6, 2, 499))] {
        let (mut pc, mut v) = Pc::at_prompt(5);
        pc.screen(Screen::open(Kind::Prompt, 6));
        pc.frame(6, true);
        if let Some((prompt, frame_id, after)) = shown {
            pc.send(&mut v, ToBroker::Shown { prompt, frame_id });
            pc.pass(ms(after));
        }
        assert!(dropped(&mut pc, &mut v), "{shown:?}");
    }
    // A frame of the prompt before (id 1) doesn't count for this one.
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.screen(Screen::open(Kind::Prompt, 6));
    pc.frame(6, true);
    pc.send(&mut v, ToBroker::Shown { prompt: 6, frame_id: 1 });
    pc.pass(ms(1000));
    assert!(dropped(&mut pc, &mut v));
}

#[test]
fn the_wait_counts_from_the_first_confirmation() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.send(&mut v, ToBroker::Shown { prompt: 5, frame_id: 1 });
    pc.input(&mut v, 5, YES);
    assert_eq!(pc.arrived(), [(5, YES)]);
}

#[test]
fn input_for_the_prompt_before_never_reaches_the_next() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.screen(Screen::open(Kind::Prompt, 6));
    pc.see(&mut v, 6);
    pc.out();
    for _ in 0..3 {
        pc.input(&mut v, 5, YES);
    }
    assert_eq!(pc.arrived(), []);
    assert_eq!(pc.news(&mut v), [ToViewer::InputDropped { drop: 1, why: Dropped::OtherPrompt }]);
    // On the desktop there is no number that would fit, not even 0.
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.screen(Screen::DESKTOP);
    pc.input(&mut v, 0, YES);
    assert_eq!(pc.arrived(), []);
}

#[test]
fn a_saved_password_is_worthless() {
    // The relay holds every message for two seconds and a bit.
    let (mut pc, mut v) = Pc::at_prompt(5);
    let keys: Vec<_> = (0x04..0x0C)
        .chain([0x28])
        .map(|usage| {
            let input = Input::KeyPress { usage, modifiers: 0 };
            v.sealer.as_mut().unwrap().seal(&ToBroker::Input { challenge: v.challenge, prompt: 5, input }.encode())
        })
        .collect();
    pc.pass(ms(2100));
    for k in keys {
        pc.data(v.conn, &k);
    }
    assert_eq!(pc.arrived(), []);
    assert_eq!(pc.news(&mut v), [ToViewer::InputDropped { drop: 1, why: Dropped::TooOld }]);
    // A challenge that was never sent is no better.
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.send(&mut v, ToBroker::Input { challenge: [1; 16], prompt: 5, input: YES });
    assert_eq!(pc.arrived(), []);
}

#[test]
fn nothing_arrives_behind_a_lost_key() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    let key = |usage| Input::KeyPress { usage, modifiers: 0 };
    pc.input(&mut v, 5, key(0x04));
    let old = v.challenge;
    pc.pass(ms(3000));
    pc.read(&mut v);
    pc.send(&mut v, ToBroker::Input { challenge: old, prompt: 5, input: key(0x05) });
    // Fresh, but behind it. A wrong number doesn't help either.
    pc.input(&mut v, 5, key(0x06));
    pc.send(&mut v, ToBroker::DropSeen(2));
    pc.input(&mut v, 5, key(0x28));
    assert_eq!(pc.arrived(), [(5, key(0x04))]);
    assert_eq!(pc.news(&mut v), [ToViewer::InputDropped { drop: 1, why: Dropped::TooOld }]);
    pc.send(&mut v, ToBroker::DropSeen(1));
    pc.input(&mut v, 5, key(0x07));
    let out = pc.out();
    assert!(out.contains(&Out::DropSeen(7)));
    assert!(out.contains(&Out::Input { session: 7, prompt: 5, input: key(0x07) }));
}

#[test]
fn the_helpers_drop_reaches_the_viewer_and_back() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.b.helper_dropped(7, 0);
    pc.b.helper_dropped(7, 0);
    pc.collect();
    pc.input(&mut v, 5, YES);
    assert_eq!(pc.arrived(), []);
    assert_eq!(pc.news(&mut v), [ToViewer::InputDropped { drop: 1, why: Dropped::OtherPrompt }]);
    // A new prompt doesn't forgive it.
    pc.screen(Screen::open(Kind::Prompt, 6));
    pc.see(&mut v, 6);
    pc.out();
    pc.input(&mut v, 6, YES);
    assert_eq!(pc.arrived(), []);
    pc.send(&mut v, ToBroker::DropSeen(1));
    pc.input(&mut v, 6, YES);
    assert_eq!(pc.out(), [Out::DropSeen(7), Out::Input { session: 7, prompt: 6, input: YES }]);
}

/// The list can change, or the policy, while somebody sits in front of the prompt.
#[test]
fn a_prompt_closes_when_the_permission_for_it_goes() {
    let take: [fn(&mut Pc); 2] = [
        |pc| {
            pc.b.allowed_mut().0.insert((public(1), KIM.into()), Permissions { prompts: false, lock: true });
            pc.b.recheck(pc.now);
            pc.collect();
        },
        |pc| pc.screen(Screen::closed(Kind::Prompt, Why::Policy)),
    ];
    for take in take {
        let (mut pc, mut v) = Pc::at_prompt(5);
        pc.input(&mut v, 5, YES);
        assert_eq!(pc.arrived(), [(5, YES)]);
        take(&mut pc);
        pc.news(&mut v);
        pc.frame(5, true);
        pc.input(&mut v, 5, YES);
        assert_eq!(pc.arrived(), []);
        assert_eq!(pc.news(&mut v), [ToViewer::InputDropped { drop: 1, why: Dropped::OtherPrompt }], "no picture");
    }
}

#[test]
fn ctrl_alt_del_only_on_the_lock_screen() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.input(&mut v, 5, Input::SecureAttention);
    assert_eq!(pc.arrived(), []);
    assert!(!pc.is_open(&v));
    let mut pc = Pc::new();
    let mut v = pc.connect(1, 7, KIM, false).unwrap();
    pc.screen(Screen::open(Kind::Lock, 8));
    pc.see(&mut v, 8);
    pc.input(&mut v, 8, Input::SecureAttention);
    assert_eq!(pc.arrived(), [(8, Input::SecureAttention)]);
}

#[test]
fn the_sign_in_field_can_be_asked_for_at_the_clock_only() {
    let clock = |why| Screen::closed(Kind::Lock, why);
    let mut pc = Pc::new();
    let mut v = pc.connect(1, 7, KIM, false).unwrap();
    pc.out();
    // At any other screen it is ignored: it may have been on its way when the screen changed.
    for s in [None, Some(Screen::DESKTOP), Some(Screen::open(Kind::Prompt, 5)), Some(Screen::open(Kind::Lock, 6)), Some(clock(Why::None)), Some(clock(Why::ClockNeedsPc))] {
        if let Some(s) = s {
            pc.screen(s);
        }
        pc.out();
        pc.send(&mut v, ToBroker::ShowSignIn);
        assert!(pc.is_open(&v) && !pc.out().contains(&Out::ShowSignIn(7)), "{s:?}");
    }
    pc.screen(clock(Why::Clock));
    pc.out();
    pc.send(&mut v, ToBroker::ShowSignIn);
    assert_eq!(pc.out(), [Out::ShowSignIn(7)]);
    pc.send(&mut v, ToBroker::ShowSignIn);
    assert_eq!(pc.out(), [], "once in 2 seconds");
    pc.pass(ms(2_000));
    pc.out();
    pc.send(&mut v, ToBroker::ShowSignIn);
    assert!(pc.out().contains(&Out::ShowSignIn(7)));

    // Who may not use the lock screen doesn't learn that it could be asked for, and can't.
    let mut pc = Pc::new();
    pc.b.allowed_mut().0.insert((public(1), KIM.into()), Permissions { prompts: true, lock: false });
    let mut v = pc.connect(1, 7, KIM, false).unwrap();
    for why in [Why::Clock, Why::ClockNeedsPc] {
        pc.screen(UNKNOWN);
        pc.news(&mut v);
        pc.screen(clock(why));
        assert_eq!(pc.news(&mut v), [ToViewer::Screen(clock(Why::NotAllowed))]);
    }
    pc.out();
    pc.send(&mut v, ToBroker::ShowSignIn);
    assert_eq!(pc.out(), []);
}

#[test]
fn a_key_still_down_is_named_after_the_desktop_is_back() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    pc.screen(Screen::DESKTOP);
    pc.b.key_held(7, 0xE2);
    pc.b.lock_result(7, false);
    pc.collect();
    assert_eq!(pc.news(&mut v), [ToViewer::Screen(Screen::DESKTOP), ToViewer::KeyHeld(0xE2), ToViewer::LockResult { locked: false }]);
}

// ---- signs of life ----

#[test]
fn a_viewer_without_signs_of_life_is_gone_after_30_seconds() {
    let (mut pc, v) = Pc::at_prompt(5);
    pc.pass(ms(29_000));
    assert!(pc.is_open(&v));
    pc.pass(ms(1_500));
    assert!(!pc.is_open(&v));
    assert!(pc.out().contains(&Out::Viewer(7, None)));
}

#[test]
fn answers_keep_it_alive_but_saved_ones_dont() {
    let (mut pc, mut v) = Pc::at_prompt(5);
    for _ in 0..120 {
        pc.pass(ms(1000));
        pc.read(&mut v);
        let c = v.challenge;
        pc.send(&mut v, ToBroker::Alive(c));
    }
    assert!(pc.is_open(&v), "two minutes");
    // Now the relay keeps the answers of a while and passes one on every five seconds.
    let mut saved = VecDeque::new();
    for _ in 0..15 {
        pc.pass(ms(1000));
        pc.read(&mut v);
        saved.push_back(v.sealer.as_mut().unwrap().seal(&ToBroker::Alive(v.challenge).encode()));
    }
    let mut lived = 15;
    while pc.is_open(&v) && lived < 200 {
        pc.pass(ms(5000));
        lived += 5;
        if let Some(r) = saved.pop_front() {
            pc.data(v.conn, &r);
        }
    }
    assert!(lived < 60, "{lived} s");
}

#[test]
fn challenges_come_faster_on_a_secure_screen() {
    let mut pc = Pc::new();
    let mut v = pc.connect(1, 7, KIM, false).unwrap();
    pc.screen(Screen::DESKTOP);
    let mut count = |pc: &mut Pc| {
        pc.pass(ms(10_000));
        pc.read(&mut v).iter().filter(|m| matches!(m, ToViewer::Challenge(_))).count()
    };
    assert_eq!(count(&mut pc), 3); // One at once.
    pc.screen(Screen::open(Kind::Lock, 1));
    assert_eq!(count(&mut pc), 11); // One at once.
}

// ---- hostile bytes ----

#[test]
fn bytes_may_come_in_any_pieces() {
    let mut pc = Pc::new();
    pc.screen(Screen::DESKTOP);
    let c = pc.open(7, KIM);
    let mut hs = ViewerHandshake::with_suite(&SECURE, secret(1), "t", None, None);
    for b in hs.first_flight() {
        pc.data(c, &[b]);
    }
    let b = pc.bytes.remove(&c).unwrap();
    hs.read_msg2(&b[HOST_PREAMBLE_LEN + 2..], 1).unwrap();
    // msg3 and the first record in one piece.
    let mut all = hs.write_msg3(0);
    let est = hs.finish();
    all.extend(Sealer::new(est.send_key()).seal(&ToBroker::DropSeen(9).encode()));
    pc.data(c, &all);
    assert!(pc.b.links.contains_key(&c));
    assert_eq!(pc.b.links[&c].input.len(), 0);
}

#[test]
fn changed_repeated_and_oversized_records_end_the_connection() {
    let record = |v: &mut Viewer| v.sealer.as_mut().unwrap().seal(&ToBroker::DropSeen(1).encode());
    let cases: [fn(Vec<u8>) -> Vec<u8>; 4] = [
        |mut r| {
            r[6] ^= 1;
            r
        },
        |r| [&r[..], &r[..]].concat(),
        |_| (wire::MAX_FROM_VIEWER as u32 + 1).to_le_bytes().to_vec(),
        |_| 0u32.to_le_bytes().to_vec(),
    ];
    for (i, change) in cases.into_iter().enumerate() {
        let (mut pc, mut v) = Pc::at_prompt(5);
        let r = change(record(&mut v));
        pc.data(v.conn, &r);
        assert_eq!(pc.out(), [Out::Close(v.conn, End::Protocol), Out::Viewer(7, None)], "case {i}");
    }
    // Swapped: the counter in the nonce notices.
    let (mut pc, mut v) = Pc::at_prompt(5);
    let (a, b) = (record(&mut v), record(&mut v));
    pc.data(v.conn, &[b, a].concat());
    assert!(!pc.is_open(&v));
}

/// For `fuzz_tests`: an allowed viewer that a prompt was never shown to sends these messages, then
/// raw bytes. The first malformed one ends the connection, and no input ever arrives.
pub(crate) fn fuzz_broker(msgs: &[Vec<u8>], raw: Option<&[u8]>) {
    let mut pc = Pc::new();
    let mut v = pc.connect(1, 7, KIM, false).unwrap();
    pc.screen(Screen::open(Kind::Lock, 0x0102030405060708));
    for m in msgs {
        let fits = ToBroker::decode(m).is_ok_and(|m| !matches!(m, ToBroker::PairConfirm(_)));
        let b = v.sealer.as_mut().unwrap().seal(m);
        pc.data(v.conn, &b);
        assert_eq!(pc.is_open(&v), fits);
        if !fits {
            break;
        }
    }
    if let Some(raw) = raw {
        pc.data(v.conn, raw);
    }
    assert_eq!(pc.arrived(), []);
}

/// Random events in random order, with real records among them. Nothing may panic, and input
/// arrives only under the rules, checked here from the outside.
#[test]
fn random_events_never_break_the_rules() {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let screens = [
        Screen::DESKTOP,
        Screen::open(Kind::Prompt, 5),
        Screen::open(Kind::Prompt, 6),
        Screen::open(Kind::Lock, 7),
        Screen::closed(Kind::Other, Why::OtherWindow),
        Screen::closed(Kind::OtherSession, Why::None),
    ];
    let mut arrived = 0;
    for _ in 0..150 {
        // From a prompt that could be answered: everything that follows may only take that away.
        let (mut pc, v) = Pc::at_prompt(5);
        let mut real = Screen::open(Kind::Prompt, 5);
        let mut shown_at = Some(pc.now - ms(500));
        let mut viewers = vec![v];
        for _ in 0..80 {
            let who = if viewers.is_empty() { None } else { Some(rnd(viewers.len() as u64) as usize) };
            let before = pc.b.running(7);
            match (rnd(16), who) {
                (0, _) => {
                    // Mostly the allowed viewer, otherwise anyone.
                    let (key, session, pair) = if rnd(4) > 0 { (1, 7, false) } else { (1 + rnd(3) as u8, 7 + rnd(2) as u32, rnd(2) == 0) };
                    viewers.extend(pc.connect(key, session, if session == 7 { KIM } else { LEE }, pair));
                    // A connection that replaced the one before has to show the prompt again. One that
                    // didn't get that far changes nothing.
                    if pc.b.running(7) != before {
                        shown_at = None;
                    }
                }
                (1, _) => {
                    let s = screens[rnd(screens.len() as u64) as usize];
                    if s != real {
                        shown_at = None;
                    }
                    real = s;
                    pc.screen(s);
                }
                (2, _) => pc.b.window(if rnd(4) == 0 { None } else { Some(7 + rnd(2) as u32) }),
                (3, _) => pc.frame(real.prompt, rnd(3) > 0),
                (4, Some(i)) => pc.b.typed(viewers[i].conn, rnd(2) == 0, pc.now),
                (5, Some(i)) => pc.b.saved(viewers[i].conn, rnd(2) == 0, pc.now),
                (6, _) => pc.pass(ms(rnd(1500))),
                (7, Some(i)) if rnd(8) == 0 => {
                    let junk: Vec<u8> = (0..rnd(80)).map(|_| rnd(256) as u8).collect();
                    pc.data(viewers[i].conn, &junk);
                }
                (_, Some(i)) => {
                    let mut v = viewers.swap_remove(i);
                    pc.read(&mut v);
                    let (last, drop) = pc.b.run_mut(v.conn).map_or((None, None), |r| (r.frames.map(|f| f.1), r.dropping));
                    let m = match rnd(40) {
                        0 => ToBroker::PairConfirm(rnd(2) == 0),
                        1..=9 => ToBroker::DropSeen(drop.unwrap_or(rnd(4) as u32)),
                        10..=13 => ToBroker::Alive(v.challenge),
                        14..=23 => {
                            let m = ToBroker::Shown { prompt: real.prompt, frame_id: last.unwrap_or(rnd(9) as u32) };
                            shown_at = shown_at.or(Some(pc.now));
                            m
                        }
                        _ => ToBroker::Input { challenge: v.challenge, prompt: if rnd(3) > 0 { real.prompt } else { 5 + rnd(3) }, input: YES },
                    };
                    pc.send(&mut v, m);
                    viewers.push(v);
                }
                _ => {}
            }
            pc.collect();
            for o in pc.out() {
                if let Out::Input { session, prompt, .. } = o {
                    arrived += 1;
                    assert_eq!((session, prompt), (7, real.prompt));
                    assert_ne!(prompt, 0);
                    assert!(shown_at.is_some_and(|t| pc.now.duration_since(t) >= AFTER_SHOWN));
                }
            }
            let mut per_session = HashMap::new();
            for l in pc.b.links.values() {
                *per_session.entry((l.session, std::mem::discriminant(&l.phase))).or_insert(0) += 1;
            }
            assert!(per_session.values().all(|n| *n == 1), "one of each kind for each session");
        }
    }
    assert!(arrived > 50, "the test must reach input too: {arrived}");
}

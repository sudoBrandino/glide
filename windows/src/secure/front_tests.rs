use super::super::store::tests::{entry, KIM, LEE};
use super::super::wire::{Kind, Screen, ToViewer, Why};
use super::super::SECURE;
use super::*;
use crate::handshake::{self, ViewerHandshake, HOST_PREAMBLE_LEN};
use crate::crypto::Opener;
use std::collections::HashMap;
use std::time::Duration;

fn secret(n: u8) -> StaticSecret {
    StaticSecret::from([n; 32])
}
fn list() -> List {
    let mut mine = entry(0, KIM);
    mine.viewer = handshake::identity_public(&secret(1));
    List::with(vec![mine, entry(2, KIM), entry(1, LEE)])
}

/// The front with everything it said, sorted by pipe.
struct Pc {
    f: Front,
    now: Instant,
    read: HashMap<Pipe, Vec<Answer>>,
    closed: Vec<Pipe>,
    service: Vec<ToService>,
    read_list: usize,
}

impl Pc {
    fn new() -> Pc {
        let mut pc = Pc { f: Front::new(secret(100), list()), now: Instant::now(), read: HashMap::new(), closed: vec![], service: vec![], read_list: 0 };
        pc.did(|f, _| f.service(true));
        pc
    }
    fn did(&mut self, what: impl FnOnce(&mut Front, Instant) -> Vec<Act>) {
        for a in what(&mut self.f, self.now) {
            match a {
                Act::Write(p, b) => {
                    assert!(!self.closed.contains(&p), "nothing after the end");
                    let mut r = Reader::default();
                    r.push(&b);
                    self.read.entry(p).or_default().push(r.answer(KIM).unwrap().unwrap());
                }
                Act::Close(p) => self.closed.push(p),
                Act::Service(m) => self.service.push(m),
                Act::ReadList => self.read_list += 1,
            }
        }
    }
    fn program(&mut self, pipe: Pipe, first: Ask) {
        assert!(self.f.connected(pipe, 1, KIM, self.now));
        self.say(pipe, first);
    }
    fn say(&mut self, pipe: Pipe, ask: Ask) {
        self.did(|f, now| f.bytes(pipe, &ask.encode(), now));
    }
    fn heard(&mut self, pipe: Pipe) -> Vec<Answer> {
        self.read.remove(&pipe).unwrap_or_default()
    }
    fn data(&mut self, pipe: Pipe) -> Vec<u8> {
        let part = |a| if let Answer::Data(d) = a { d } else { panic!("{a:?}") };
        self.heard(pipe).into_iter().flat_map(part).collect()
    }
    /// A viewer through the whole handshake, over the pipe.
    fn viewer(&mut self, pipe: Pipe, key: u8) -> Opener {
        self.program(pipe, Ask::Carry);
        let mut hs = ViewerHandshake::with_suite(&SECURE, secret(key), "Studio Mac", None, None);
        self.say(pipe, Ask::Data(hs.first_flight()));
        let b = self.data(pipe);
        let version = SECURE.parse_host_preamble(b[..HOST_PREAMBLE_LEN].try_into().unwrap()).unwrap();
        hs.read_msg2(&b[HOST_PREAMBLE_LEN + 2..], version).unwrap();
        let m3 = hs.write_msg3(0);
        let opener = Opener::new(hs.finish().recv_key());
        self.say(pipe, Ask::Data(m3));
        opener
    }
    fn screens(&mut self, pipe: Pipe, o: &mut Opener) -> Vec<Kind> {
        let (b, mut at, mut found) = (self.data(pipe), 0, vec![]);
        while at < b.len() {
            let n = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            let mut m = b[at + 4..at + 4 + n].to_vec();
            o.open_in_place(&mut m).unwrap();
            if let ToViewer::Screen(s) = ToViewer::decode(&m).unwrap() {
                found.push(s.kind);
            }
            at += 4 + n;
        }
        found
    }
}

#[test]
fn a_viewer_runs_over_the_pipe_and_hears_the_services_screen() {
    let mut pc = Pc::new();
    let mut o = pc.viewer(5, 1);
    let viewer = handshake::identity_public(&secret(1));
    assert_eq!(pc.service, [ToService::Viewer { session: 1, watch: 1, viewer: Some(viewer) }]);
    assert_eq!(pc.screens(5, &mut o), [Kind::Other], "unknown until the service has looked");
    pc.did(|f, now| f.from_service(FromService::Screen { session: 1, watch: 1, screen: Screen::DESKTOP }, now));
    pc.did(|f, now| f.from_service(FromService::Screen { session: 2, watch: 1, screen: Screen::closed(Kind::Lock, Why::None) }, now));
    assert_eq!(pc.screens(5, &mut o), [Kind::Desktop]);
    pc.did(|f, _| f.gone(5));
    assert_eq!(pc.service.last(), Some(&ToService::Viewer { session: 1, watch: 2, viewer: None }));
}

/// What the service said for the viewer before never reaches the next one, also if it was on its way.
#[test]
fn an_answer_for_the_viewer_before_doesnt_count() {
    let mut pc = Pc::new();
    let desktop = |watch| FromService::Screen { session: 1, watch, screen: Screen::DESKTOP };
    let mut o = pc.viewer(5, 1);
    pc.did(|f, now| f.from_service(desktop(1), now));
    assert_eq!(pc.screens(5, &mut o), [Kind::Other, Kind::Desktop]);
    let mut o = pc.viewer(6, 1);
    pc.did(|f, now| f.from_service(desktop(1), now));
    assert_eq!(pc.screens(6, &mut o), [Kind::Other]);
    pc.did(|f, now| f.from_service(desktop(2), now));
    assert_eq!(pc.screens(6, &mut o), [Kind::Desktop]);
}

#[test]
fn whoever_leaves_the_list_is_disconnected() {
    let mut pc = Pc::new();
    pc.viewer(5, 1);
    pc.heard(5);
    pc.did(|f, now| f.from_service(FromService::ListChanged, now));
    assert_eq!(pc.read_list, 1);
    pc.did(|f, now| f.list(list(), now));
    assert!(pc.closed.is_empty());
    pc.did(|f, now| f.list(List::default(), now));
    assert_eq!((pc.heard(5), &pc.closed[..]), (vec![Answer::Closed(End::Done)], &[5][..]));
    assert_eq!(pc.service.last(), Some(&ToService::Viewer { session: 1, watch: 2, viewer: None }));
}

#[test]
fn without_the_service_nothing_runs() {
    let mut pc = Pc::new();
    let mut o = pc.viewer(5, 1);
    pc.did(|f, now| f.from_service(FromService::Screen { session: 1, watch: 1, screen: Screen::DESKTOP }, now));
    pc.screens(5, &mut o);
    pc.program(6, Ask::RemoveAll);
    pc.service.clear();
    pc.did(|f, _| f.service(false));
    assert_eq!(pc.heard(5), [Answer::Closed(End::Unavailable)]);
    assert_eq!(pc.heard(6), [Answer::Refused]);
    assert!(pc.service.is_empty(), "nobody is there to hear it");
    pc.program(7, Ask::Carry);
    assert_eq!(pc.heard(7), [Answer::Closed(End::Unavailable)]);
    pc.program(8, Ask::RemoveAll);
    assert_eq!(pc.heard(8), [Answer::Refused]);
    pc.program(9, Ask::Status);
    assert!(matches!(&pc.heard(9)[..], [Answer::List { .. }]), "the list is only read");
    // The old service's word about the screen is gone with it.
    pc.did(|f, _| f.service(true));
    let mut o = pc.viewer(10, 1);
    assert_eq!(pc.screens(10, &mut o), [Kind::Other]);
}

#[test]
fn a_program_sees_and_removes_its_own_accounts_viewers_only() {
    let mut pc = Pc::new();
    pc.program(1, Ask::Status);
    let all = list();
    let mine: Vec<_> = all.of(KIM).cloned().collect();
    assert_eq!(pc.heard(1), [Answer::List { window: false, viewers: mine }]);
    pc.program(2, Ask::Remove([1; 32]));
    pc.program(3, Ask::RemoveAll);
    pc.program(4, Ask::Remove([0; 32]));
    let remove = |ticket, viewer| ToService::Remove { ticket, account: KIM.into(), viewer };
    assert_eq!(pc.service, [remove(1, Some([1; 32])), remove(2, None)], "an empty key never means all");
    assert_eq!(pc.heard(4), [Answer::Removed(false)]);
    // Each answer goes to the one that asked.
    for (ticket, was) in [(2, Was::NotSaved), (1, Was::Removed), (9, Was::Removed)] {
        pc.did(|f, now| f.from_service(FromService::Removed { ticket, was }, now));
    }
    assert_eq!((pc.heard(2), pc.heard(3)), (vec![Answer::Removed(true)], vec![Answer::Refused]));
    assert_eq!(pc.closed, [1, 4, 3, 2]);
}

#[test]
fn only_what_fits_the_connection_is_taken() {
    let bad = || vec![Answer::Closed(End::Protocol)];
    let mut pc = Pc::new();
    pc.program(1, Ask::Data(vec![1]));
    assert_eq!(pc.heard(1), bad(), "data first");
    pc.program(2, Ask::Carry);
    pc.say(2, Ask::Status);
    assert_eq!(pc.heard(2), bad(), "a second purpose");
    pc.program(3, Ask::Carry);
    pc.did(|f, now| f.bytes(3, &[0xFF; 40], now));
    assert_eq!(pc.heard(3), bad());
    pc.did(|f, now| f.bytes(3, &Ask::Status.encode(), now));
    assert!(pc.heard(3).is_empty(), "nothing after the end");
    // More than a connection may send.
    pc.program(4, Ask::Carry);
    pc.did(|f, now| f.bytes(4, &vec![0; 300 * 1024], now));
    assert_eq!(pc.heard(4), bad());
}

#[test]
fn connections_are_few_and_say_what_they_want() {
    let mut pc = Pc::new();
    for pipe in 0..PER_SESSION as u64 {
        assert!(pc.f.connected(pipe, 1, KIM, pc.now));
    }
    assert!(!pc.f.connected(50, 1, LEE, pc.now), "the session counts, not the account");
    let more = (100..200).filter(|p| pc.f.connected(*p, *p as u32, KIM, pc.now)).count();
    assert_eq!(more, IN_ALL - PER_SESSION);
    assert!(!pc.f.connected(100, 100, KIM, pc.now));
    pc.now += FIRST_MESSAGE - Duration::from_millis(1);
    pc.did(|f, now| f.tick(now));
    assert!(pc.closed.is_empty());
    pc.now += Duration::from_millis(1);
    pc.did(|f, now| f.tick(now));
    assert_eq!((pc.closed.len(), pc.heard(0)), (IN_ALL, vec![Answer::Refused]));
    assert!(pc.f.connected(50, 1, LEE, pc.now), "their places are free again");
}

/// Random programs, bytes and service messages: nothing panics, no program gets an answer after its
/// end, and the service only hears the accounts of the programs' tokens.
#[test]
fn random_programs_and_messages() {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut rnd = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    for _ in 0..200 {
        let (mut pc, mut next) = (Pc::new(), 0);
        for _ in 0..100 {
            let pipe = rnd(next + 1);
            match rnd(10) {
                0..=2 => {
                    pc.f.connected(next, rnd(3) as u32, KIM, pc.now);
                    next += 1;
                }
                3 => pc.say(pipe, Ask::Carry),
                4 => pc.say(pipe, Ask::RemoveAll),
                5 => pc.say(pipe, Ask::Data((0..rnd(90)).map(|_| rnd(256) as u8).collect())),
                6 => {
                    let mut b = Ask::Remove([rnd(3) as u8; 32]).encode();
                    let at = rnd(b.len() as u64) as usize;
                    b[at] ^= rnd(4) as u8;
                    pc.did(|f, now| f.bytes(pipe, &b, now));
                }
                7 => pc.did(|f, now| f.from_service(FromService::Removed { ticket: pipe as u32, was: Was::Removed }, now)),
                8 => match rnd(4) {
                    0 => pc.did(|f, _| f.service(false)),
                    1 => pc.did(|f, _| f.gone(pipe)),
                    _ => pc.did(|f, _| f.service(true)),
                },
                _ => {
                    pc.now += Duration::from_millis(rnd(1500));
                    pc.did(|f, now| f.tick(now));
                }
            }
            assert!(pc.f.programs.len() <= IN_ALL);
        }
        for m in &pc.service {
            assert!(matches!(m, ToService::Remove { account, .. } if account == KIM) || matches!(m, ToService::Viewer { viewer: None, .. }), "{m:?}");
        }
    }
}

use super::super::store::tests::{entry, KIM, LEE};
use super::super::wire::{Dropped, Input, Kind, Screen, ToBroker, ToViewer, Why};
use super::super::SECURE;
use super::*;
use crate::handshake::{self, ViewerHandshake, HOST_PREAMBLE_LEN};
use crate::crypto::{Opener, Sealer};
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
    /// Who each place is open for, or that it was shut.
    places: Vec<(usize, Option<String>)>,
    /// What the thread that encodes has to do.
    encode: Vec<Act>,
}

/// The service's clock now.
const TICK: Tick = 1_000_000;

impl Pc {
    /// Kim is signed in to session 1.
    fn new() -> Pc {
        // Room for what happened before, also on a PC that has just started.
        let now = Instant::now() + Duration::from_secs(3600);
        let mut pc = Pc { f: Front::new(secret(100), list(), 3), now, read: HashMap::new(), closed: vec![], service: vec![], read_list: 0, places: vec![], encode: vec![] };
        pc.signed_in(1, Some(KIM));
        assert_eq!(pc.opened(), [(0, Some(KIM.into()))]);
        pc
    }
    fn hears(&mut self, m: FromService) {
        self.did(|f, now| f.from_service(m, now, TICK));
    }
    fn signed_in(&mut self, session: Session, account: Option<&str>) {
        self.hears(FromService::SignedIn { session, account: account.map(String::from) });
    }
    fn opened(&mut self) -> Vec<(usize, Option<String>)> {
        std::mem::take(&mut self.places)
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
                Act::Open { place, account } => self.places.push((place, Some(account))),
                Act::Shut(place) => self.places.push((place, None)),
                a @ (Act::Memory { .. } | Act::Encode(..) | Act::Keyframe { .. }) => self.encode.push(a),
            }
        }
    }
    fn program(&mut self, pipe: Pipe, first: Ask) {
        assert!(self.f.connected(pipe, 0, 1, KIM, self.now));
        let carry = first == Ask::Carry;
        self.say(pipe, first);
        // At once, so that the program knows it has found its own pipe.
        assert!(!carry || self.heard(pipe) == [Answer::Carrying]);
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
        self.both(pipe, key).0
    }
    fn both(&mut self, pipe: Pipe, key: u8) -> (Opener, Sealer) {
        self.program(pipe, Ask::Carry);
        let mut hs = ViewerHandshake::with_suite(&SECURE, secret(key), "Studio Mac", None, None);
        self.say(pipe, Ask::Data(hs.first_flight()));
        let b = self.data(pipe);
        let version = SECURE.parse_host_preamble(b[..HOST_PREAMBLE_LEN].try_into().unwrap()).unwrap();
        hs.read_msg2(&b[HOST_PREAMBLE_LEN + 2..], version).unwrap();
        let m3 = hs.write_msg3(0);
        let e = hs.finish();
        self.say(pipe, Ask::Data(m3));
        (Opener::new(e.recv_key()), Sealer::new(e.send_key()))
    }
    fn screens(&mut self, pipe: Pipe, o: &mut Opener) -> Vec<Kind> {
        self.messages(pipe, o).into_iter().filter_map(|m| if let ToViewer::Screen(s) = m { Some(s.kind) } else { None }).collect()
    }
    fn messages(&mut self, pipe: Pipe, o: &mut Opener) -> Vec<ToViewer> {
        let (b, mut at, mut found) = (self.data(pipe), 0, vec![]);
        while at < b.len() {
            let n = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            let mut m = b[at + 4..at + 4 + n].to_vec();
            o.open_in_place(&mut m).unwrap();
            found.push(ToViewer::decode(&m).unwrap());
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
    pc.hears(FromService::Screen { session: 1, watch: 1, at: TICK, screen: Screen::DESKTOP });
    pc.hears(FromService::Screen { session: 2, watch: 1, at: TICK, screen: Screen::closed(Kind::Lock, Why::None) });
    assert_eq!(pc.screens(5, &mut o), [Kind::Desktop]);
    pc.did(|f, _| f.gone(5));
    assert_eq!(pc.service.last(), Some(&ToService::Viewer { session: 1, watch: 2, viewer: None }));
}

/// What the service said for the viewer before never reaches the next one, also if it was on its way.
#[test]
fn an_answer_for_the_viewer_before_doesnt_count() {
    let mut pc = Pc::new();
    let desktop = |watch| FromService::Screen { session: 1, watch, at: TICK, screen: Screen::DESKTOP };
    let mut o = pc.viewer(5, 1);
    pc.hears(desktop(1));
    assert_eq!(pc.screens(5, &mut o), [Kind::Other, Kind::Desktop]);
    let mut o = pc.viewer(6, 1);
    pc.hears(desktop(1));
    assert_eq!(pc.screens(6, &mut o), [Kind::Other]);
    pc.hears(desktop(2));
    assert_eq!(pc.screens(6, &mut o), [Kind::Desktop]);
}

#[test]
fn whoever_leaves_the_list_is_disconnected() {
    let mut pc = Pc::new();
    pc.viewer(5, 1);
    pc.heard(5);
    pc.hears(FromService::ListChanged);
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
    pc.hears(FromService::Screen { session: 1, watch: 1, at: TICK, screen: Screen::DESKTOP });
    pc.screens(5, &mut o);
    pc.program(6, Ask::RemoveAll);
    pc.service.clear();
    pc.did(|f, _| f.service_gone());
    assert_eq!(pc.heard(5), [Answer::Closed(End::Unavailable)]);
    assert_eq!(pc.heard(6), [Answer::Refused]);
    assert!(pc.service.is_empty(), "nobody is there to hear it");
    assert_eq!(pc.opened(), [(0, None)]);
    assert!(!pc.f.connected(7, 0, 1, KIM, pc.now), "it came a moment too late");
    // The next service says it again. The place is only free when everyone is gone.
    pc.signed_in(1, Some(KIM));
    assert_eq!(pc.opened(), [(1, Some(KIM.into()))]);
    pc.did(|f, _| f.shut(0));
    assert_eq!(pc.opened(), []);
    assert!(!pc.f.connected(8, 0, 1, KIM, pc.now));
    assert!(pc.f.connected(9, 1, 1, KIM, pc.now));
}

/// The old service's word about the screen is gone with it.
#[test]
fn a_new_service_has_to_look_again() {
    let mut pc = Pc::new();
    pc.viewer(5, 1);
    pc.hears(FromService::Screen { session: 1, watch: 1, at: TICK, screen: Screen::DESKTOP });
    pc.did(|f, _| f.service_gone());
    pc.did(|f, _| f.shut(0));
    pc.signed_in(1, Some(KIM));
    let mut o = pc.viewer(10, 1);
    assert_eq!(pc.screens(10, &mut o), [Kind::Other]);
}

#[test]
fn every_session_has_a_place_of_its_own() {
    let mut pc = Pc::new();
    pc.signed_in(2, Some(LEE));
    pc.signed_in(1, Some(KIM));
    assert_eq!(pc.opened(), [(1, Some(LEE.into()))], "once each");
    for (place, session, account) in [(1, 1, KIM), (0, 2, LEE), (0, 1, LEE), (0, 2, KIM), (1, 2, KIM), (2, 1, KIM), (9, 1, KIM)] {
        assert!(!pc.f.connected(50, place, session, account, pc.now), "{place} {session}");
    }
    assert!(pc.f.connected(50, 1, 2, LEE, pc.now));
    // Lee fills the places of the own session, and Kim's programs still get in.
    assert_eq!((51..90).filter(|p| pc.f.connected(*p, 1, 2, LEE, pc.now)).count(), PER_SESSION - 1);
    pc.program(100, Ask::Status);
    assert!(matches!(&pc.heard(100)[..], [Answer::List { .. }]));
    // More sessions than places: the next one gets the first that is free.
    pc.signed_in(3, Some(KIM));
    pc.signed_in(4, Some(LEE));
    assert_eq!(pc.opened(), [(2, Some(KIM.into()))]);
    pc.closed.clear();
    pc.signed_in(2, None);
    assert_eq!((pc.opened(), pc.closed.len()), (vec![(1, None)], PER_SESSION), "signed out: everyone goes");
    pc.did(|f, _| f.shut(1));
    assert_eq!(pc.opened(), [(1, Some(LEE.into()))]);
    assert!(pc.f.connected(60, 1, 4, LEE, pc.now));
}

/// Only the session at the screen has something to show, so it doesn't wait behind the others.
#[test]
fn the_session_at_the_screen_gets_a_place_first() {
    let mut pc = Pc::new();
    pc.signed_in(2, Some(LEE));
    pc.signed_in(3, Some(LEE));
    pc.signed_in(4, Some(KIM));
    pc.viewer(5, 1);
    pc.heard(5);
    pc.opened();
    // All three places are taken. One other session goes, not more, and only when its last program is gone.
    pc.hears(FromService::AtTheScreen { session: 4 });
    pc.hears(FromService::AtTheScreen { session: 4 });
    assert_eq!(pc.opened(), [(2, None)]);
    pc.did(|f, _| f.shut(2));
    assert_eq!(pc.opened(), [(2, Some(KIM.into()))]);
    assert_eq!(pc.heard(5), [], "the others notice nothing");
    // The one that had to go gets the next free place.
    pc.signed_in(2, None);
    pc.did(|f, _| f.shut(1));
    assert_eq!(pc.opened(), [(1, None), (1, Some(LEE.into()))]);
    assert!(pc.f.connected(60, 1, 3, LEE, pc.now));
    // It has one already: nothing to do.
    pc.hears(FromService::AtTheScreen { session: 1 });
    assert_eq!(pc.opened(), []);
}

/// Windows can give a session's number to somebody else.
#[test]
fn another_account_in_the_same_session_starts_anew() {
    let mut pc = Pc::new();
    pc.viewer(5, 1);
    pc.heard(5);
    pc.signed_in(1, Some(LEE));
    assert_eq!(pc.heard(5), [Answer::Closed(End::Unavailable)]);
    assert_eq!(pc.opened(), [(0, None), (1, Some(LEE.into()))]);
    assert!(!pc.f.connected(6, 1, 1, KIM, pc.now));
    pc.did(|f, _| f.shut(1));
    assert!(pc.f.connected(6, 1, 1, LEE, pc.now), "only a place that is closing becomes free");
}

/// Its age counts from before the look, wherever the time was lost.
#[test]
fn a_report_that_was_long_on_its_way_doesnt_count() {
    for (ago, kind) in [(0, Kind::Desktop), (2000, Kind::Desktop), (2001, Kind::Other), (TICK, Kind::Other)] {
        let mut pc = Pc::new();
        let mut o = pc.viewer(5, 1);
        pc.screens(5, &mut o);
        pc.hears(FromService::Screen { session: 1, watch: 1, at: TICK - 100, screen: Screen::closed(Kind::Lock, Why::None) });
        pc.hears(FromService::Screen { session: 1, watch: 1, at: TICK - ago, screen: Screen::DESKTOP });
        assert_eq!(pc.screens(5, &mut o), [Kind::Lock, kind], "{ago} ms");
        // And it goes on ageing.
        pc.now += Duration::from_millis(2001);
        pc.did(|f, now| f.tick(now));
        assert_eq!(pc.screens(5, &mut o).last().copied().unwrap_or(kind), Kind::Other);
    }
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
        pc.hears(FromService::Removed { ticket, was });
    }
    assert_eq!((pc.heard(2), pc.heard(3)), (vec![Answer::Removed(true)], vec![Answer::Refused]));
    assert_eq!(pc.closed, [1, 4, 3, 2]);
}

/// The settings must not say that nobody is allowed.
#[test]
fn a_list_that_cannot_be_read_is_not_an_empty_one() {
    let mut pc = Pc::new();
    pc.did(|f, now| f.list(None, now));
    pc.program(1, Ask::Status);
    pc.did(|f, now| f.list(List::default(), now));
    pc.program(2, Ask::Status);
    assert_eq!((pc.heard(1), pc.heard(2)), (vec![Answer::Refused], vec![Answer::List { window: false, viewers: vec![] }]));
}

/// An update from within Glide replaces only the ordinary Glide.
#[test]
fn a_glide_of_another_version_hears_which_one_the_broker_has() {
    let mut pc = Pc::new();
    pc.did(|f, now| f.list(List::default(), now));
    for (pipe, mut first) in [(1, Ask::Status.encode()), (2, Ask::Carry.encode()), (3, Ask::RemoveAll.encode())] {
        first[5..7].copy_from_slice(&(VERSION + 1).to_le_bytes());
        assert!(pc.f.connected(pipe, 0, 1, KIM, pc.now));
        pc.did(|f, now| f.bytes(pipe, &first, now));
        assert_eq!(pc.heard(pipe), [Answer::OtherVersion(VERSION)]);
    }
    assert_eq!(pc.closed, [1, 2, 3]);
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
        assert!(pc.f.connected(pipe, 0, 1, KIM, pc.now));
    }
    assert!(!pc.f.connected(50, 0, 1, KIM, pc.now));
    pc.now += FIRST_MESSAGE - Duration::from_millis(1);
    pc.did(|f, now| f.tick(now));
    assert!(pc.closed.is_empty());
    pc.now += Duration::from_millis(1);
    pc.did(|f, now| f.tick(now));
    assert_eq!((pc.closed.len(), pc.heard(0)), (PER_SESSION, vec![Answer::Refused]));
    assert!(pc.f.connected(50, 0, 1, KIM, pc.now), "their places are free again");
    assert!(!pc.f.connected(50, 0, 1, KIM, pc.now), "one number, one program");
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
                    pc.f.connected(next, rnd(4) as usize, rnd(3) as u32, KIM, pc.now);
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
                7 => pc.hears(FromService::Removed { ticket: pipe as u32, was: Was::Removed }),
                8 => match rnd(12) {
                    0 => pc.did(|f, _| f.service_gone()),
                    1 => pc.did(|f, _| f.gone(pipe)),
                    2 | 3 => pc.did(|f, _| f.shut(pipe as usize % 4)),
                    6 => pc.hears(FromService::AtTheScreen { session: rnd(4) as u32 }),
                    7 => pc.hears(FromService::Memory { session: rnd(3) as u32, handle: rnd(3) as _ }),
                    8 => pc.hears(FromService::Picture { session: rnd(3) as u32, watch: rnd(20) as u32, prompt: rnd(3), width: 1366, height: 768 }),
                    9 => pc.hears(FromService::Dropped { session: rnd(3) as u32, watch: rnd(20) as u32, wait: rnd(3) as u16 }),
                    11 => pc.hears(FromService::LockResult { session: rnd(3) as u32, watch: rnd(20) as u32, locked: rnd(2) == 0 }),
                    10 => pc.hears(FromService::KeyHeld { session: rnd(3) as u32, watch: rnd(20) as u32, usage: rnd(0x10000) as u16 }),
                    n => pc.signed_in(rnd(3) as u32, [Some(KIM), Some(LEE), Some(KIM), None][(n as usize + pipe as usize) % 4]),
                },
                _ => {
                    pc.now += Duration::from_millis(rnd(1500));
                    pc.did(|f, now| f.tick(now));
                }
            }
            for (session, n) in (0..3).map(|s| (s, pc.f.programs.values().filter(|p| p.session == s).count())) {
                assert!(n <= PER_SESSION && (n == 0 || pc.f.signed_in.get(&session).is_some_and(|a| a == KIM)), "{session}: {n}");
            }
        }
        for m in &pc.service {
            assert!(matches!(m, ToService::Remove { account, .. } if account == KIM) || matches!(m, ToService::Viewer { viewer: None, .. } | ToService::Taken { .. }), "{m:?}");
        }
    }
}

/// A picture reaches the viewer it was made for, and nobody else.
#[test]
fn pictures_go_to_the_connection_they_are_for() {
    let mut pc = Pc::new();
    let mut o = pc.viewer(1, 1);
    let watch = |pc: &Pc| pc.service.iter().rev().find_map(|m| if let ToService::Viewer { watch, viewer: Some(_), .. } = m { Some(*watch) } else { None }).unwrap();
    let first = watch(&pc);
    let screen = Screen::open(Kind::Lock, 9);
    pc.hears(FromService::Screen { session: 1, watch: first, at: TICK, screen });
    assert_eq!(std::mem::take(&mut pc.encode), [Act::Keyframe { session: 1, watch: first, prompt: 9 }]);
    pc.did(|f, _| f.not_encoded(1));
    pc.hears(FromService::Memory { session: 1, handle: 77 });
    pc.hears(FromService::Picture { session: 1, watch: first, prompt: 9, width: 1366, height: 768 });
    let picture = Picture { session: 1, watch: first, prompt: 9, size: (1366, 768) };
    assert_eq!(std::mem::take(&mut pc.encode), [Act::Memory { session: 1, handle: 77 }, Act::Encode(picture, false)]);
    pc.service.clear();
    pc.did(|f, _| f.copied(picture));
    assert_eq!(pc.service, [ToService::Taken { session: 1, prompt: 9 }]);
    pc.did(|f, now| f.encoded(picture, true, vec![1, 2, 3], now));
    let got = pc.messages(1, &mut o);
    assert!(got.contains(&ToViewer::ScreenVideo { width: 1366, height: 768 }));
    assert!(got.iter().any(|m| matches!(m, ToViewer::Frame { prompt: 9, keyframe: true, data, .. } if *data == [1, 2, 3])));

    // The next connection sees the same window. What was made for the one before isn't for it.
    let mut o = pc.viewer(2, 1);
    let second = watch(&pc);
    assert_ne!(first, second);
    pc.hears(FromService::Screen { session: 1, watch: second, at: TICK, screen });
    pc.encode.clear();
    pc.service.clear();
    pc.did(|f, now| f.encoded(picture, true, vec![1, 2, 3], now));
    assert!(!pc.messages(2, &mut o).iter().any(|m| matches!(m, ToViewer::Frame { .. })));
    pc.hears(FromService::Picture { session: 1, watch: first, prompt: 9, width: 1366, height: 768 });
    assert_eq!((pc.encode.len(), &pc.service[..]), (0, &[ToService::Taken { session: 1, prompt: 9 }][..]), "nobody reads it, so the memory is free");
}

/// The next one waits for the one before, also when nothing came of that.
#[test]
fn one_picture_at_a_time() {
    let mut pc = Pc::new();
    let (mut o, mut sealer) = pc.both(1, 1);
    let Some(ToService::Viewer { watch, .. }) = pc.service.pop() else { panic!() };
    pc.hears(FromService::Screen { session: 1, watch, at: TICK, screen: Screen::open(Kind::Lock, 9) });
    pc.encode.clear();
    pc.did(|f, _| f.not_encoded(1));
    let picture = Picture { session: 1, watch, prompt: 9, size: (1366, 768) };
    let new = |pc: &mut Pc| {
        pc.hears(FromService::Picture { session: 1, watch, prompt: 9, width: 1366, height: 768 });
        std::mem::take(&mut pc.encode)
    };
    assert_eq!(new(&mut pc), [Act::Encode(picture, false)]);
    pc.did(|f, _| f.copied(picture));
    assert_eq!(new(&mut pc), [], "the encoder has one");
    pc.did(|f, _| f.not_encoded(1));
    assert_eq!(std::mem::take(&mut pc.encode), [Act::Encode(picture, false)], "it couldn't be encoded");
    assert_eq!(new(&mut pc), []);
    pc.did(|f, now| f.encoded(picture, true, vec![1], now));
    assert_eq!(pc.encode, [], "the viewer doesn't have it yet");
    let behind = pc.messages(1, &mut o).into_iter().rev().find_map(|m| if let ToViewer::Challenge(c) = m { Some(c) } else { None }).unwrap();
    // Wanted as a whole one meanwhile: one picture answers both.
    pc.say(1, Ask::Data(sealer.seal(&ToBroker::NeedKeyframe(9).encode())));
    pc.say(1, Ask::Data(sealer.seal(&ToBroker::Alive(behind).encode())));
    assert_eq!(std::mem::take(&mut pc.encode), [Act::Encode(picture, true)]);
}

/// A viewer behind a connection of 40 kB a second types while the picture changes all the time. Nothing may get lost
/// because pictures are in front of it.
#[test]
fn a_slow_connection_loses_no_input() {
    let mut pc = Pc::new();
    let (mut o, mut sealer) = pc.both(1, 1);
    let Some(ToService::Viewer { watch, .. }) = pc.service.pop() else { panic!() };
    let picture = Picture { session: 1, watch, prompt: 9, size: (1366, 768) };
    let began = pc.now;
    let ms = |t: Instant| t.duration_since(began).as_millis() as u64;
    // Each way takes this long, and the way to the viewer lets through 40 bytes a ms.
    const WAY: u64 = 100;
    let (mut down, mut free_at, mut up) = (std::collections::VecDeque::new(), 0u64, std::collections::VecDeque::new());
    let (mut newest, mut shown, mut typed, mut arrived, mut frames, mut most) = (None, None, 0, 0, 0, 0);
    let (mut memory_free, mut encoding) = (true, std::collections::VecDeque::new());
    for step in 0..6000u64 {
        pc.now = began + Duration::from_millis(step * 10);
        let now = ms(pc.now);
        pc.did(|f, now| f.tick(now));
        if step % 25 == 0 {
            pc.hears(FromService::Screen { session: 1, watch, at: TICK, screen: Screen::open(Kind::Lock, 9) });
        }
        // The helper has a new picture as soon as there is room for it, and that is long before the one before is encoded.
        if encoding.front().is_some_and(|t| *t <= now) {
            encoding.pop_front();
            pc.did(|f, now| f.encoded(picture, true, vec![7; 60_000], now));
        }
        if memory_free && step % 10 == 0 {
            memory_free = false;
            pc.hears(FromService::Picture { session: 1, watch, prompt: 9, width: 1366, height: 768 });
        }
        for a in std::mem::take(&mut pc.encode) {
            match a {
                Act::Encode(..) => {
                    encoding.push_back(now + 150);
                    pc.did(|f, _| f.copied(picture));
                }
                // It has no picture yet.
                Act::Keyframe { .. } if frames == 0 => pc.did(|f, _| f.not_encoded(1)),
                _ => encoding.push_back(now + 150),
            }
        }
        for m in pc.messages(1, &mut o) {
            free_at = free_at.max(now) + m.encode().len() as u64 / 40;
            down.push_back((free_at + WAY, m));
        }
        most = most.max(down.iter().filter(|(_, m)| matches!(m, ToViewer::Frame { .. })).count());
        while down.front().is_some_and(|(t, _)| *t <= now) {
            match down.pop_front().unwrap().1 {
                ToViewer::Challenge(c) => {
                    newest = Some(c);
                    up.push_back((now + WAY, ToBroker::Alive(c)));
                }
                ToViewer::Frame { frame_id, .. } => {
                    frames += 1;
                    if shown.is_none() {
                        shown = Some(now);
                        up.push_back((now + WAY, ToBroker::Shown { prompt: 9, frame_id }));
                    }
                }
                ToViewer::InputDropped { why, .. } => panic!("lost at {now} ms: {why:?}"),
                _ => {}
            }
        }
        if let (Some(challenge), true) = (newest, step % 15 == 0 && shown.is_some_and(|t| now >= t + 1000)) {
            typed += 1;
            up.push_back((now + WAY, ToBroker::Input { challenge, prompt: 9, input: Input::KeyPress { usage: 4, modifiers: 0 } }));
        }
        while up.front().is_some_and(|(t, _)| *t <= now) {
            let m = up.pop_front().unwrap().1;
            pc.say(1, Ask::Data(sealer.seal(&m.encode())));
        }
        for m in std::mem::take(&mut pc.service) {
            match m {
                ToService::Input { .. } => arrived += 1,
                ToService::Taken { .. } => memory_free = true,
                _ => {}
            }
        }
    }
    assert!(typed > 350 && typed - arrived <= 1, "{typed} typed, {arrived} arrived");
    assert!(frames > 30, "the picture goes on: {frames}");
    assert_eq!(most, 1, "pictures on their way at once");
}

#[test]
fn the_wish_for_the_sign_in_field_carries_the_number_of_the_connection() {
    let mut pc = Pc::new();
    let (_, mut sealer) = pc.both(1, 1);
    let Some(ToService::Viewer { watch, .. }) = pc.service.pop() else { panic!() };
    pc.hears(FromService::Screen { session: 1, watch, at: TICK, screen: Screen::closed(Kind::Lock, Why::Clock) });
    pc.say(1, Ask::Data(sealer.seal(&ToBroker::ShowSignIn.encode())));
    assert_eq!(pc.service, [ToService::ShowSignIn { session: 1, watch }]);
}

#[test]
fn input_goes_to_the_service_and_a_drop_comes_back() {
    let mut pc = Pc::new();
    let (mut o, mut sealer) = pc.both(1, 1);
    let Some(ToService::Viewer { watch, .. }) = pc.service.pop() else { panic!() };
    pc.hears(FromService::Screen { session: 1, watch, at: TICK, screen: Screen::open(Kind::Lock, 9) });
    pc.did(|f, now| f.encoded(Picture { session: 1, watch, prompt: 9, size: (1366, 768) }, true, vec![1], now));
    let got = pc.messages(1, &mut o);
    let challenge = got.iter().rev().find_map(|m| if let ToViewer::Challenge(c) = m { Some(*c) } else { None }).unwrap();
    let frame_id = got.iter().find_map(|m| if let ToViewer::Frame { frame_id, .. } = m { Some(*frame_id) } else { None }).unwrap();
    let mut say = |pc: &mut Pc, m: ToBroker| pc.say(1, Ask::Data(sealer.seal(&m.encode())));
    say(&mut pc, ToBroker::Shown { prompt: 9, frame_id });
    pc.now += Duration::from_millis(600);
    let input = Input::KeyPress { usage: 4, modifiers: 0 };
    say(&mut pc, ToBroker::Input { challenge, prompt: 9, input });
    assert_eq!(pc.service, [ToService::Input { session: 1, watch, prompt: 9, at: 0, input }]);
    assert!(matches!(pc.service.pop().unwrap().sent(5), ToService::Input { at: 5, .. }));
    // About the connection before: nothing.
    pc.hears(FromService::Dropped { session: 1, watch: watch - 1, wait: 0 });
    pc.hears(FromService::KeyHeld { session: 1, watch: watch - 1, usage: 4 });
    assert!(pc.messages(1, &mut o).is_empty());
    pc.hears(FromService::Dropped { session: 1, watch, wait: 7 });
    pc.hears(FromService::KeyHeld { session: 1, watch, usage: 4 });
    let got = pc.messages(1, &mut o);
    let [ToViewer::InputDropped { drop, why: Dropped::Wait(7) }, ToViewer::KeyHeld(4)] = got[..] else { panic!("{got:?}") };
    say(&mut pc, ToBroker::Input { challenge, prompt: 9, input });
    assert_eq!(pc.service, [], "nothing behind a missing letter");
    say(&mut pc, ToBroker::DropSeen(drop));
    assert_eq!(pc.service, [ToService::DropSeen { session: 1, watch }]);
}

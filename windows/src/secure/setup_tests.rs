//! Set-up from end to end, without Windows: a viewer, the broker with its pipe, the service and the window.

use super::super::front::{Act, Front, Pipe};
use super::super::pipe_a::{Answer, Ask, Reader};
use super::super::pipe_b::ToService;
use super::super::pipe_c::FromWindow;
use super::super::pipe_h::{FromHelper, ToHelper};
use super::super::service::Service;
use super::super::store::tests::{entry, KIM, LEE};
use super::super::watch::{tests::desktop, Facts, Policy};
use super::super::wire::{ToBroker, ToViewer};
use super::super::SECURE;
use super::*;
use crate::crypto::{Opener, Sealer};
use crate::handshake::{identity_public, ViewerHandshake, HOST_PREAMBLE_LEN, VIEWER_FLAG_PAIR_REQUEST};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use x25519_dalek::StaticSecret;

const LOCK: Permissions = Permissions { prompts: false, lock: true };
const ADMIN: &str = "S-1-5-21-1494619520-53836070-3185029261-500";

fn secret(n: u8) -> StaticSecret {
    StaticSecret::from([n; 32])
}
fn public(n: u8) -> Key {
    identity_public(&secret(n))
}

struct Pc {
    front: Front,
    service: Service,
    /// What is in the file.
    file: List,
    /// Whether it can be written.
    disk: bool,
    start: Instant,
    now: Tick,
    window: Vec<ToWindow>,
    helper: Vec<ToHelper>,
    /// Bytes for each program.
    out: BTreeMap<Pipe, Vec<u8>>,
    log: Vec<String>,
    /// Without it, nobody writes the file.
    writes: bool,
}

struct Viewer {
    pipe: Pipe,
    o: Opener,
    s: Sealer,
    code: u32,
}

impl Pc {
    fn new(list: List) -> Pc {
        let now = 1_000_000;
        let mut pc = Pc { front: Front::new(secret(100), list.clone(), 3), service: Service::new(list.clone(), &BTreeMap::new(), now), file: list, disk: true, start: Instant::now(), now, window: vec![], helper: vec![], out: BTreeMap::new(), log: vec![], writes: true };
        let who = BTreeMap::from([(1, Some(KIM.into())), (2, Some(LEE.into()))]);
        let says = pc.service.signed_in(Some(who), Some(1), now);
        pc.broker_hears(says);
        pc
    }
    fn time(&self) -> Instant {
        self.start + Duration::from_millis(self.now)
    }
    fn broker_hears(&mut self, says: Vec<FromService>) {
        for m in says {
            let acts = self.front.from_service(m, self.time(), self.now);
            self.acts(acts);
        }
        self.settle();
    }
    fn acts(&mut self, acts: Vec<Act>) {
        for a in acts {
            match a {
                Act::Write(p, b) => {
                    let mut r = Reader::default();
                    r.push(&b);
                    if let Answer::Data(d) = r.answer(KIM).unwrap().unwrap() {
                        self.out.entry(p).or_default().extend(d);
                    }
                }
                Act::Service(m) => {
                    // As over the pipe.
                    let says = self.service.from_broker(ToService::decode(&m.encode()).unwrap(), self.now);
                    self.broker_hears(says);
                }
                Act::ReadList => {
                    let acts = self.front.list(self.file.clone(), self.time());
                    self.acts(acts);
                }
                _ => {}
            }
        }
    }
    /// What the service's loop does after every event.
    fn settle(&mut self) {
        self.window.extend(self.service.take_to_window());
        self.log.extend(self.service.take_log());
        self.helper.extend(self.service.take_to_helper().into_iter().filter(|m| matches!(m, ToHelper::Code(_))));
        if self.writes {
            if let Some(list) = self.service.write() {
                if self.disk {
                    self.file = List::decode(&list.encode()).unwrap();
                }
                let says = self.service.written(self.disk, self.now);
                self.broker_hears(says);
            }
        }
    }
    fn opens(&mut self) -> Vec<ToWindow> {
        self.opens_in(1, &desktop(1, KIM), Policy::default(), true)
    }
    fn opens_in(&mut self, session: Session, f: &Facts, policy: Policy, broker: bool) -> Vec<ToWindow> {
        let says = self.service.window_opens(session, ADMIN, "PC\\Kim", f, policy, broker, self.now);
        self.broker_hears(says);
        self.told()
    }
    fn told(&mut self) -> Vec<ToWindow> {
        std::mem::take(&mut self.window)
    }
    fn say(&mut self, pipe: Pipe, bytes: Vec<u8>) {
        let acts = self.front.bytes(pipe, &Ask::Data(bytes).encode(), self.time());
        self.acts(acts);
        self.settle();
    }
    fn connects(&mut self, pipe: Pipe, key: u8, flags: u8) -> Viewer {
        assert!(self.front.connected(pipe, 0, 1, KIM, self.time()));
        let acts = self.front.bytes(pipe, &Ask::Carry.encode(), self.time());
        self.acts(acts);
        let mut hs = ViewerHandshake::with_suite(&SECURE, secret(key), "Studio Mac", None, None);
        self.say(pipe, hs.first_flight());
        let b = self.out.remove(&pipe).unwrap();
        let version = SECURE.parse_host_preamble(b[..HOST_PREAMBLE_LEN].try_into().unwrap()).unwrap();
        hs.read_msg2(&b[HOST_PREAMBLE_LEN + 2..], version).unwrap();
        let (m3, n_v) = (hs.write_msg3(flags), hs.nonce());
        let e = hs.finish();
        let hash = e.handshake_hash;
        let mut v = Viewer { pipe, o: Opener::new(e.recv_key()), s: Sealer::new(e.send_key()), code: 0 };
        self.say(pipe, m3);
        if flags != 0 {
            if let Some(ToViewer::PairReveal(n_h)) = self.hears(&mut v).first() {
                v.code = SECURE.sas_code(&hash, &n_v, n_h);
            }
        }
        v
    }
    /// It asks to be allowed. The window's number for it.
    fn asks(&mut self, pipe: Pipe, key: u8) -> (Viewer, u32) {
        let v = self.connects(pipe, key, VIEWER_FLAG_PAIR_REQUEST);
        match self.told().last() {
            Some(ToWindow::Asks { n, name }) => {
                assert_eq!(name.to_string(), "Studio Mac");
                (v, *n)
            }
            m => panic!("{m:?}"),
        }
    }
    fn hears(&mut self, v: &mut Viewer) -> Vec<ToViewer> {
        let (b, mut at, mut found) = (self.out.remove(&v.pipe).unwrap_or_default(), 0, vec![]);
        while at < b.len() {
            let n = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            let mut m = b[at + 4..at + 4 + n].to_vec();
            v.o.open_in_place(&mut m).unwrap();
            found.push(ToViewer::decode(&m).unwrap());
            at += 4 + n;
        }
        found
    }
    fn types(&mut self, n: u32, code: u32) {
        let m = FromWindow::Typed { n, code, may: LOCK };
        let says = self.service.from_window(FromWindow::decode(&m.encode()).unwrap(), self.now);
        self.broker_hears(says);
    }
    fn confirms(&mut self, v: &mut Viewer, yes: bool) {
        let m = v.s.seal(&ToBroker::PairConfirm(yes).encode());
        self.say(v.pipe, m);
    }
    fn wait(&mut self, ms: Tick) {
        for _ in 0..ms.div_ceil(1000) {
            self.now += 1000;
            let acts = self.front.tick(self.time());
            self.acts(acts);
            let says = self.service.look_at_window(&desktop(1, KIM), Policy::default(), self.now);
            self.broker_hears(says);
        }
    }
    /// The window says whether its desktop is on the screen.
    fn screen(&mut self, mine: bool) {
        let m = FromWindow::Screen { mine };
        let says = self.service.from_window(FromWindow::decode(&m.encode()).unwrap(), self.now);
        self.broker_hears(says);
    }
    fn code_shown(&mut self) -> Option<Option<u32>> {
        std::mem::take(&mut self.helper).into_iter().map(|m| if let ToHelper::Code(c) = m { c.map(|c| c.1) } else { None }).next_back()
    }
}

fn failed(n: u32, why: Failure) -> ToWindow {
    ToWindow::Failed { n, why }
}

#[test]
fn a_viewer_gets_on_the_list() {
    let mut pc = Pc::new(List::default());
    assert_eq!(pc.opens(), [ToWindow::Ready { account: Text::new("PC\\Kim"), mine: 0, others: 0 }]);
    let (mut v, n) = pc.asks(5, 1);
    assert_eq!((pc.service.needs_helper(), &pc.file), (None, &List::default()), "nothing before the code");
    pc.types(n, v.code);
    assert_eq!(pc.told(), [ToWindow::Compare { n }]);
    assert_eq!(pc.hears(&mut v), [ToViewer::AuthResult(0)]);
    // Now the helper has to show the code, and gets it as soon as it runs.
    assert_eq!(pc.service.needs_helper(), Some(1));
    pc.service.helper_started(1, pc.now);
    pc.settle();
    assert_eq!(pc.code_shown(), Some(Some(v.code)));
    assert_eq!(pc.file, List::default(), "nothing before the person has confirmed at the viewer");
    pc.confirms(&mut v, true);
    assert_eq!(pc.told(), [ToWindow::Done { n }]);
    assert_eq!(pc.code_shown(), Some(None));
    let e = Entry { viewer: public(1), account: KIM.into(), name: "Studio Mac".into(), may: LOCK, last_used: 0 };
    assert_eq!(pc.file, List::with(vec![e]));
    assert!(matches!(pc.hears(&mut v)[..], [ToViewer::Screen(_), ToViewer::Challenge(_)]));
    assert_eq!(pc.log.pop().unwrap(), format!("“Studio Mac” may use the lock screen from now on, for {KIM}. Set up by {ADMIN}."));
    // The window is over: the next one has to be opened again.
    assert_eq!((pc.service.window(), pc.service.sessions()), (None, vec![1]));
    let mut other = pc.connects(6, 2, VIEWER_FLAG_PAIR_REQUEST);
    assert_eq!(pc.hears(&mut other), []);
    assert_eq!(pc.told(), []);
}

/// Every way to end an attempt before the viewer has confirmed and the file is written: it isn't on the list, and no code
/// is on the screen.
#[test]
fn whatever_ends_early_allows_nobody() {
    type Ends = fn(&mut Pc, &mut Viewer, u32);
    let ways: [(&str, Ends, &[ToWindow]); 9] = [
        ("a wrong code", |pc, v, n| pc.types(n, (v.code + 1) % 1_000_000), &[failed(1, Failure::WrongCode)]),
        ("no code", |pc, _, _| pc.wait(61_000), &[failed(1, Failure::NotTyped)]),
        ("the viewer goes", |pc, v, _| {
            let acts = pc.front.gone(v.pipe);
            pc.acts(acts);
        }, &[failed(1, Failure::NotTyped)]),
        ("the codes differ", |pc, v, n| {
            pc.types(n, v.code);
            pc.confirms(v, false);
        }, &[ToWindow::Compare { n: 1 }, failed(1, Failure::NotConfirmed)]),
        ("nobody confirms", |pc, v, n| {
            pc.types(n, v.code);
            pc.wait(121_000);
        }, &[ToWindow::Compare { n: 1 }, failed(1, Failure::NotConfirmed)]),
        ("the disk is full", |pc, v, n| {
            pc.disk = false;
            pc.types(n, v.code);
            pc.writes = false;
            pc.confirms(v, true);
            let list = pc.service.write().unwrap();
            assert!(list.entry(&public(1), KIM).is_some());
            let says = pc.service.written(false, pc.now);
            pc.broker_hears(says);
        }, &[ToWindow::Compare { n: 1 }, failed(1, Failure::NotSaved)]),
        ("the window is closed while it is saved", |pc, v, n| {
            pc.types(n, v.code);
            pc.writes = false;
            pc.confirms(v, true);
            let says = pc.service.window_gone();
            pc.broker_hears(says);
        }, &[ToWindow::Compare { n: 1 }]),
        ("the broker goes", |pc, v, n| {
            pc.types(n, v.code);
            pc.service.broker_gone();
        }, &[ToWindow::Compare { n: 1 }, ToWindow::Closed(Closed::NoBroker)]),
        ("somebody locks the PC", |pc, v, n| {
            pc.types(n, v.code);
            let says = pc.service.look_at_window(&Facts { locked: Some(true), ..desktop(1, KIM) }, Policy::default(), pc.now);
            pc.broker_hears(says);
        }, &[ToWindow::Compare { n: 1 }, ToWindow::Closed(Closed::NotAtThePc)]),
    ];
    for (what, end, says) in ways {
        // The viewer was allowed something else before: that stays as it was.
        for list in [List::with(vec![entry(9, KIM)]), List::with(vec![entry(9, KIM), Entry { viewer: public(1), may: Permissions { prompts: true, lock: false }, ..entry(1, KIM) }])] {
            let mut pc = Pc::new(list.clone());
            pc.opens();
            let (mut v, n) = pc.asks(5, 1);
            end(&mut pc, &mut v, n);
            pc.settle();
            assert_eq!(pc.told(), says, "{what}");
            assert_eq!(pc.service.needs_helper(), None, "{what}");
            (pc.writes, pc.disk) = (true, true);
            pc.settle();
            assert_eq!(pc.file, list, "{what}");
            assert!(!pc.hears(&mut v).iter().any(|m| matches!(m, ToViewer::Screen(_))), "{what}");
        }
    }
}

#[test]
fn three_failures_close_the_window() {
    let mut pc = Pc::new(List::default());
    pc.opens();
    for i in 1..=3 {
        let (v, n) = pc.asks(i, 1);
        pc.types(n, (v.code + 1) % 1_000_000);
        // A second try with the right one doesn't count.
        pc.types(n, v.code);
        let closed = (i == 3).then_some(ToWindow::Closed(Closed::TooManyFailures));
        assert_eq!(pc.told(), [failed(n, Failure::WrongCode)].into_iter().chain(closed).collect::<Vec<_>>());
    }
    assert_eq!((pc.service.window(), &pc.file), (None, &List::default()));
    assert_eq!(pc.log, [format!("Set-up by {ADMIN} was closed: too many attempts failed.")]);
}

#[test]
fn two_viewers_at_once_close_it() {
    let mut pc = Pc::new(List::default());
    pc.opens();
    let (v, n) = pc.asks(5, 1);
    pc.types(n, v.code);
    pc.told();
    pc.connects(6, 2, VIEWER_FLAG_PAIR_REQUEST);
    assert_eq!(pc.told(), [failed(n, Failure::NotConfirmed), ToWindow::Closed(Closed::Contested)]);
    assert_eq!((pc.service.needs_helper(), &pc.file), (None, &List::default()));
}

/// The same viewer once more: its older attempt has failed, and the code from there is worth nothing.
#[test]
fn a_new_attempt_has_a_new_number() {
    let mut pc = Pc::new(List::default());
    pc.opens();
    let (old, n) = pc.asks(5, 1);
    let (new, m) = pc.asks(6, 1);
    assert!(n != m && old.code != new.code);
    pc.types(n, new.code);
    assert_eq!(pc.told(), [], "typed for the one before");
    pc.types(m, new.code);
    assert_eq!(pc.told(), [ToWindow::Compare { n: m }]);
}

#[test]
fn it_opens_only_for_somebody_at_the_pc() {
    let (f, allows) = (desktop(1, KIM), Policy::default());
    let forbids = Policy { secure_screens: Some(0), managed: false };
    for (what, f, policy, broker, why) in [
        ("the policy", f.clone(), forbids, true, Closed::Policy),
        ("no broker", f.clone(), allows, false, Closed::NoBroker),
        ("another session is at the screen", desktop(2, LEE), allows, true, Closed::NotAtThePc),
        ("Remote Desktop", Facts { remote: true, ..f.clone() }, allows, true, Closed::NotAtThePc),
        ("locked", Facts { locked: Some(true), ..f.clone() }, allows, true, Closed::NotAtThePc),
        ("nobody knows whether it is locked", Facts { locked: None, ..f.clone() }, allows, true, Closed::NotAtThePc),
        ("nobody knows whose it is", Facts { account: None, ..f.clone() }, allows, true, Closed::NotAtThePc),
    ] {
        let mut pc = Pc::new(List::default());
        assert_eq!(pc.opens_in(1, &f, policy, broker), [ToWindow::Closed(why)], "{what}");
        assert_eq!(pc.service.window(), None, "{what}");
    }
    // A second one gets nothing, and the first one goes on.
    let mut pc = Pc::new(List::default());
    pc.opens();
    assert_eq!(pc.opens(), [ToWindow::Closed(Closed::Busy)]);
    pc.asks(5, 1);
    // Somebody else is signed in now, or the policy changes.
    for (f, policy, why) in [(desktop(1, LEE), allows, Closed::NotAtThePc), (f, forbids, Closed::Policy)] {
        let mut pc = Pc::new(List::default());
        pc.opens();
        let says = pc.service.look_at_window(&f, policy, pc.now);
        pc.broker_hears(says);
        assert_eq!(pc.told(), [ToWindow::Closed(why)]);
        let mut v = pc.connects(5, 1, VIEWER_FLAG_PAIR_REQUEST);
        assert_eq!((pc.hears(&mut v), pc.told()), (vec![], vec![]));
    }
}

#[test]
fn it_closes_by_itself() {
    let mut pc = Pc::new(List::default());
    pc.opens();
    pc.wait(IDLE);
    assert_eq!(pc.told(), []);
    pc.wait(1000);
    assert_eq!(pc.told(), [ToWindow::Closed(Closed::TimedOut)]);
}

/// Whoever took over the broker can't put a viewer on the list by itself: without the code that somebody types at the PC,
/// there is nothing to allow.
#[test]
fn the_broker_alone_allows_nobody() {
    let mut pc = Pc::new(List::default());
    let hears = |pc: &mut Pc, m: ToService| {
        pc.service.from_broker(m, pc.now);
        pc.settle();
    };
    let asks = |conn, session| ToService::Pairing { conn, session, viewer: [7; 32], code: 5, name: "Mac".into() };
    hears(&mut pc, asks(1, 1));
    hears(&mut pc, ToService::Allow { conn: 1 });
    assert_eq!(pc.told(), [], "no window");
    pc.opens();
    hears(&mut pc, asks(1, 2));
    assert_eq!(pc.told(), [], "another session");
    hears(&mut pc, asks(1, 1));
    hears(&mut pc, ToService::Allow { conn: 1 });
    pc.types(1, 5);
    hears(&mut pc, ToService::Allow { conn: 2 });
    assert_eq!(pc.told(), [ToWindow::Asks { n: 1, name: Text::new("Mac") }, ToWindow::Compare { n: 1 }]);
    // Another viewer can't slip in under the code that was typed.
    hears(&mut pc, asks(2, 1));
    assert_eq!((pc.told(), pc.file), (vec![], List::default()));
}

/// Somebody who took over the broker and tries one code after the other gets three tries, as everybody.
#[test]
fn the_service_counts_failures_itself() {
    let mut pc = Pc::new(List::default());
    pc.opens();
    for conn in 1..=50 {
        for m in [ToService::Pairing { conn, session: 1, viewer: [7; 32], code: 5, name: "Mac".into() }, ToService::PairingFailed { conn }] {
            pc.service.from_broker(m, pc.now);
        }
    }
    pc.settle();
    let told = pc.told();
    assert_eq!((told.iter().filter(|m| matches!(m, ToWindow::Asks { .. })).count(), told.last()), (3, Some(&ToWindow::Closed(Closed::TooManyFailures))));
    assert_eq!((pc.service.window(), pc.file), (None, List::default()));
}

#[test]
fn it_says_who_is_allowed_already() {
    let named = |n: u8, account| Entry { name: format!("Mac {n}"), ..entry(n, account) };
    let mut pc = Pc::new(List::with(vec![named(1, LEE), named(2, KIM), named(3, KIM), named(4, KIM), named(5, KIM)]));
    let has = |n: u8| ToWindow::Has { name: Text::new(&format!("Mac {n}")) };
    // Another account's are only counted.
    assert_eq!(pc.opens(), [ToWindow::Ready { account: Text::new("PC\\Kim"), mine: 4, others: 1 }, has(2), has(3), has(4)]);
}

/// The rules alone, up to where the file has been written and only the broker's last word is missing.
fn saved(list: &mut List) -> Setup {
    let mut s = Setup::default();
    s.open(1, KIM, "PC\\Kim", ADMIN, &List::default(), 0);
    s.asks(7, 1, public(1), 5, "Studio Mac".into(), 0);
    s.typed(1, 5, LOCK, list, 0);
    s.allow(7, list, 0);
    s.saved(7, true, list, 0);
    assert!(s.take_changed() && list.entry(&public(1), KIM).is_some_and(|e| e.may == LOCK));
    s.take_to_window();
    s
}

#[test]
fn a_file_that_is_written_is_undone_too() {
    let older = Entry { viewer: public(1), may: Permissions { prompts: true, lock: false }, ..entry(1, KIM) };
    for before in [List::default(), List::with(vec![older])] {
        let ends: [fn(&mut Setup, &mut List); 5] = [|s, l| s.gone(l), |s, l| s.broker_gone(l), |s, l| s.close(Closed::NotAtThePc, l), |s, l| s.failed(7, l, 0), |s, l| s.tick(l, STEP + 1)];
        for (i, end) in ends.into_iter().enumerate() {
            let mut list = before.clone();
            let mut s = saved(&mut list);
            end(&mut s, &mut list);
            assert_eq!((&list, s.take_changed()), (&before, true), "{i}");
            assert!(!s.take_to_window().iter().any(|m| matches!(m, ToWindow::Done { .. })), "{i}");
        }
    }
}

#[test]
fn who_was_taken_off_meanwhile_stays_off() {
    let older = Entry { viewer: public(1), ..entry(1, KIM) };
    let mut list = List::with(vec![older]);
    let mut s = saved(&mut list);
    list.remove(KIM, Some(&public(1)));
    s.gone(&mut list);
    assert_eq!((list, s.take_changed()), (List::default(), false));
}

/// A broker that hangs keeps nothing open, in no step.
#[test]
fn no_attempt_lasts_for_ever() {
    type Step = fn(&mut Setup, &mut List);
    let steps: [Step; 3] = [|_, _| {}, |s, l| s.typed(1, 5, LOCK, l, 1000), |s, l| {
        s.typed(1, 5, LOCK, l, 1000);
        s.allow(7, l, 1000);
    }];
    for (i, step) in steps.into_iter().enumerate() {
        let (mut s, mut list) = (Setup::default(), List::default());
        s.open(1, KIM, "PC\\Kim", ADMIN, &List::default(), 1000);
        s.asks(7, 1, public(1), 5, "Studio Mac".into(), 1000);
        step(&mut s, &mut list);
        s.take_to_window();
        s.tick(&mut list, 1000 + STEP);
        assert_eq!(s.take_to_window(), [], "{i}");
        s.tick(&mut list, 1001 + STEP);
        assert_eq!((s.take_to_window(), s.session(), list), (vec![ToWindow::Closed(Closed::NoBroker)], None, List::default()), "{i}");
    }
}

/// The broker says that it is done while the file isn't written: then it isn't.
#[test]
fn nothing_is_done_before_it_is_written() {
    let (mut s, mut list) = (Setup::default(), List::default());
    s.open(1, KIM, "PC\\Kim", ADMIN, &List::default(), 0);
    s.asks(7, 1, public(1), 5, "Studio Mac".into(), 0);
    s.typed(1, 5, LOCK, &mut list, 0);
    s.allow(7, &mut list, 0);
    s.take_to_window();
    s.broker_closed(&mut list);
    assert_eq!((s.take_to_window(), list), (vec![ToWindow::Closed(Closed::Contested)], List::default()));
}

/// The service ends while it saves: nothing half done stays in the file.
#[test]
fn a_stop_undoes_what_is_not_finished() {
    let mut pc = Pc::new(List::with(vec![entry(9, KIM)]));
    pc.opens();
    let (mut v, n) = pc.asks(5, 1);
    pc.types(n, v.code);
    pc.writes = false;
    pc.confirms(&mut v, true);
    assert_eq!(pc.service.last_write(), Some(&List::with(vec![entry(9, KIM)])));
}

const OPEN: View = View::Open { program: crate::secure::helper::Program::Lock, pid: 5, prompt: 9 };
const ELSEWHERE: View = View::Elsewhere { for_ms: 0 };
const COVERED: ToWindow = ToWindow::Closed(Closed::Covered);

impl Pc {
    fn sees(&mut self, at: Tick, view: View) {
        self.service.from_helper(FromHelper::Saw { at, view }, self.now);
        self.settle();
    }
    /// The window wants to end.
    fn cancels(&mut self) -> Vec<ToWindow> {
        let says = self.service.from_window(FromWindow::decode(&FromWindow::Cancel.encode()).unwrap(), self.now);
        self.broker_hears(says);
        self.told()
    }
    /// The code was right, and the helper runs.
    fn compares(&mut self) -> Viewer {
        self.opens();
        let (v, n) = self.asks(5, 1);
        self.types(n, v.code);
        self.told();
        self.service.helper_started(1, self.now);
        v
    }
}

/// Only Windows' own desktop with the Ctrl+Alt+Del screen may take the place of the window's, and only while the codes are
/// compared.
#[test]
fn something_else_on_the_screen_ends_it() {
    let blocked = View::Blocked(crate::secure::wire::Why::OtherWindow);
    let prompt = View::Open { program: crate::secure::helper::Program::Prompt, pid: 6, prompt: 10 };
    // What the helper sees every half second, and whether set-up is over then, or at the latest once the window is back.
    for (what, views, over, then) in [
        ("the Ctrl+Alt+Del screen", vec![View::Unknown, OPEN, OPEN, OPEN, OPEN, OPEN, OPEN, OPEN], false, false),
        ("Windows' desktop with a program on it", vec![blocked; 8], false, false),
        ("on the way back", vec![OPEN, OPEN, View::Other], false, false),
        ("nobody has looked", vec![], false, true),
        ("nobody could tell", vec![View::Unknown], false, true),
        ("another one, for a moment", vec![View::Other], false, true),
        ("another one, for a moment, and nobody could tell after that", vec![View::Other, View::Unknown], false, true),
        ("another one, then a prompt that the same program has brought up", vec![View::Other, prompt], true, true),
        ("the normal desktop", vec![ELSEWHERE; 5], true, true),
        ("another one", vec![View::Other; 5], true, true),
        ("another one after the Ctrl+Alt+Del screen", vec![OPEN, View::Other, View::Other, ELSEWHERE, View::Other], true, true),
    ] {
        let mut pc = Pc::new(List::default());
        let mut v = pc.compares();
        pc.screen(false);
        assert_eq!(pc.service.needs_helper(), Some(1));
        for view in views {
            pc.now += 500;
            pc.sees(pc.now, view);
            let says = pc.service.look_at_window(&desktop(1, KIM), Policy::default(), pc.now);
            pc.broker_hears(says);
        }
        assert_eq!(pc.service.window().is_none(), over, "{what}");
        pc.screen(true);
        if then {
            assert_eq!((pc.told(), pc.service.window()), (vec![COVERED], None), "{what}");
            assert!(pc.log.pop().unwrap().contains("something else was on the screen"));
            pc.confirms(&mut v, true);
            assert_eq!(pc.file, List::default(), "{what}");
        } else {
            // Back again. How long doesn't matter any more.
            pc.wait(20_000);
            assert_eq!((pc.told(), pc.service.window()), (vec![], Some(1)), "{what}");
            // The next time counts for itself.
            pc.screen(false);
            pc.screen(true);
            assert_eq!(pc.told(), [COVERED], "{what}");
        }
    }
}

/// The helper can see the Ctrl+Alt+Del screen a little earlier than the window, and that is news only once.
#[test]
fn the_helper_can_be_first() {
    for (before, over) in [(100, false), (EARLIER, false), (EARLIER + 1, true)] {
        let mut pc = Pc::new(List::default());
        pc.compares();
        pc.sees(pc.now, OPEN);
        pc.now += before;
        pc.screen(false);
        pc.screen(true);
        assert_eq!(pc.told() == [COVERED], over, "{before}");
    }
    // It saw the window again after that.
    let mut pc = Pc::new(List::default());
    pc.compares();
    pc.sees(pc.now, OPEN);
    pc.sees(pc.now + 1, View::Other);
    pc.screen(false);
    pc.screen(true);
    assert_eq!(pc.told(), [COVERED]);
    // It counts for one time that the window was away, and another program is there right after that.
    let mut pc = Pc::new(List::default());
    pc.compares();
    pc.sees(pc.now, OPEN);
    pc.screen(false);
    pc.screen(true);
    assert_eq!(pc.told(), []);
    pc.screen(false);
    pc.screen(true);
    assert_eq!(pc.told(), [COVERED]);
}

/// Before a code was typed, nothing may cover the window, for no time at all: a program could show a copy of it with a code
/// of its own. Windows' own desktop is no excuse, because every program can bring up a prompt.
#[test]
fn before_the_code_nothing_may_be_on_the_screen() {
    for asks in [false, true] {
        for own in [false, true] {
            let mut pc = Pc::new(List::default());
            pc.opens();
            let v = asks.then(|| pc.asks(5, 1));
            if own {
                pc.service.helper_started(1, pc.now);
                pc.sees(pc.now, OPEN);
            }
            pc.screen(false);
            let mut told = pc.told();
            assert_eq!((told.pop(), pc.service.window()), (Some(COVERED), None));
            pc.screen(true);
            if let Some((mut v, n)) = v {
                pc.types(n, v.code);
                pc.confirms(&mut v, true);
            }
            assert_eq!((pc.told(), pc.file), (vec![], List::default()));
        }
    }
}

/// Something else was on the screen, and the codes weren't confirmed: no other computer can ask then, also if the window is
/// back. A program could have shown a code for that one.
#[test]
fn a_failure_after_another_screen_ends_it() {
    for back in [false, true] {
        let mut pc = Pc::new(List::default());
        let mut v = pc.compares();
        pc.screen(false);
        pc.now += 100;
        pc.sees(pc.now, OPEN);
        if back {
            pc.screen(true);
        }
        pc.confirms(&mut v, false);
        assert_eq!(pc.told(), [failed(1, Failure::NotConfirmed), ToWindow::Closed(Closed::NotConfirmed)]);
        assert_eq!(pc.log, [format!("Set-up by {ADMIN} was closed: it failed while the codes were compared.")]);
        let mut other = pc.connects(6, 2, VIEWER_FLAG_PAIR_REQUEST);
        assert_eq!((pc.hears(&mut other), pc.told(), pc.service.window()), (vec![], vec![], None));
    }
    // The window was there all the time: another try.
    let mut pc = Pc::new(List::default());
    let mut v = pc.compares();
    pc.confirms(&mut v, false);
    assert_eq!(pc.told(), [failed(1, Failure::NotConfirmed)]);
    pc.asks(6, 2);
}

/// *Cancel* and the last word cross each other: what is first counts, and the window hears which one that was.
#[test]
fn cancel_and_done_have_an_order() {
    let mut pc = Pc::new(List::default());
    let mut v = pc.compares();
    pc.confirms(&mut v, true);
    // It is in the pipe, and the window hasn't read it yet.
    assert_eq!(pc.cancels(), [ToWindow::Done { n: 1 }]);
    assert!(pc.file.entry(&public(1), KIM).is_some());
    let mut pc = Pc::new(List::default());
    let mut v = pc.compares();
    assert_eq!(pc.cancels(), [ToWindow::Closed(Closed::Cancelled)]);
    pc.confirms(&mut v, true);
    assert_eq!((pc.told(), &pc.file, pc.service.window()), (vec![], &List::default(), None));
    // Confirmed, but not finished: it is undone.
    let mut pc = Pc::new(List::default());
    let mut v = pc.compares();
    pc.writes = false;
    pc.confirms(&mut v, true);
    let list = pc.service.write().unwrap();
    assert!(list.entry(&public(1), KIM).is_some());
    assert_eq!(pc.cancels(), [ToWindow::Closed(Closed::Cancelled)]);
    let says = pc.service.written(true, pc.now);
    pc.broker_hears(says);
    pc.writes = true;
    pc.settle();
    assert_eq!((pc.told(), pc.file), (vec![], List::default()));
}

#[test]
fn without_the_helper_nobody_knows_what_is_on_the_screen() {
    let mut pc = Pc::new(List::default());
    pc.opens();
    pc.wait(20_000);
    assert_eq!((pc.service.needs_helper(), pc.told()), (None, vec![]), "the window is there, so nobody has to look");
    let mut pc = Pc::new(List::default());
    pc.compares();
    pc.screen(false);
    pc.wait(UNSEEN);
    // It is still elsewhere, which is no news.
    pc.screen(false);
    assert_eq!(pc.told(), []);
    // What it saw before that doesn't count.
    pc.sees(pc.now - UNSEEN - 1, View::Unknown);
    pc.wait(1000);
    assert_eq!(pc.told(), [COVERED]);
    assert_eq!(pc.service.needs_helper(), None);
    // A window that has gone says nothing about the next one.
    pc.screen(false);
    pc.opens();
    pc.wait(20_000);
    assert_eq!(pc.service.window(), Some(1));
}

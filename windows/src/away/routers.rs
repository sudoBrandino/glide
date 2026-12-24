//! Whole calls between two homes with a router each, in a simulated network with virtual time: every pair of
//! router kinds, on good and bad lines, and with an address that changes in the middle. Says which calls get a direct path.
use super::flow::{Us, MS};
use super::sim::{byte, line, pair_of_tunnels, Line, Rnd};
use super::tunnel::{Over, Tunnel, Way};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};

const S: Us = 1000 * MS;
const STUN: &str = "30.0.0.1:3478";

/// How a router treats UDP (RFC 4787): whether one inside port has one outside port for everybody, and who may
/// answer to it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Router {
    /// No router: a public address.
    None,
    Open,
    SameAddress,
    SamePort,
    /// Another outside port for each destination.
    Strict,
}
use Router::*;
const ALL: [Router; 5] = [None, Open, SameAddress, SamePort, Strict];

/// The pairs that can't be crossed without guessing ports.
fn hopeless(v: Router, h: Router) -> bool {
    matches!((v, h), (Strict, Strict) | (Strict, SamePort) | (SamePort, Strict))
}

struct Home {
    router: Router,
    inside: SocketAddr,
    outside: IpAddr,
    /// Outside port → who it sent to; and the port used for a destination.
    ports: HashMap<u16, Vec<SocketAddr>>,
    by_target: HashMap<SocketAddr, u16>,
    next: u16,
}

impl Home {
    fn new(i: u8, router: Router) -> Home {
        let outside = IpAddr::from([20, 0, 0, i]);
        let inside = SocketAddr::new(if router == None { outside } else { [192, 168, i, 5].into() }, 50000);
        Home { router, inside, outside, ports: HashMap::new(), by_target: HashMap::new(), next: 40000 + u16::from(i) * 1000 }
    }
    /// Where a packet to `to` seems to come from.
    fn send(&mut self, to: SocketAddr) -> SocketAddr {
        if self.router == None {
            return self.inside;
        }
        let known = if self.router == Strict { self.by_target.get(&to) } else { self.by_target.values().next() };
        let port = known.copied().unwrap_or_else(|| {
            self.next += 7;
            self.next
        });
        self.by_target.insert(to, port);
        let asked = self.ports.entry(port).or_default();
        if !asked.contains(&to) {
            asked.push(to);
        }
        SocketAddr::new(self.outside, port)
    }
    fn lets_in(&self, from: SocketAddr, port: u16) -> bool {
        let Some(asked) = self.ports.get(&port) else { return self.router == None && port == self.inside.port() };
        match self.router {
            None | Open => true,
            SameAddress => asked.iter().any(|a| a.ip() == from.ip()),
            SamePort | Strict => asked.contains(&from),
        }
    }
    /// The router restarts: every port it gave out is gone.
    fn forget(&mut self) {
        self.ports.clear();
        self.by_target.clear();
        self.next += 300;
    }
    /// The computer is in another network now, behind a router of the same kind. Its socket stays open.
    fn move_away(&mut self) {
        self.forget();
        self.outside = IpAddr::from([21, 0, 0, 9]);
        self.inside.set_ip(if self.router == None { self.outside } else { [192, 168, 77, 5].into() });
    }
}

/// The host (1) sends a file to the viewer (0).
struct Call {
    now: Us,
    rnd: Rnd,
    ends: [Tunnel; 2],
    homes: [Home; 2],
    /// By who sends.
    relay: [Line; 2],
    direct: [Line; 2],
    flying: BTreeMap<(Us, u64), Packet>,
    id: u64,
    total: u64,
    sent: u64,
    got: u64,
    got_at: Us,
    standstill: Us,
    /// Bytes that the server carried, and when both first had a direct path.
    relayed: usize,
    met: Option<Us>,
}
struct Packet {
    to: usize,
    from: Way,
    /// The outside address that it was sent to.
    at: Option<SocketAddr>,
    bytes: Vec<u8>,
}

impl Call {
    fn new(v: Router, h: Router, relay: Line, direct: Line, total: u64, seed: u64) -> Call {
        Call {
            now: 0,
            rnd: Rnd::new(seed),
            ends: pair_of_tunnels(true, 0),
            homes: [Home::new(1, v), Home::new(2, h)],
            relay: [relay; 2],
            direct: [direct; 2],
            flying: BTreeMap::new(),
            id: 0,
            total,
            sent: 0,
            got: 0,
            got_at: 0,
            standstill: 0,
            relayed: 0,
            met: Option::None,
        }
    }
    fn is_direct(&self) -> bool {
        self.ends.iter().all(|e| e.direct().is_some())
    }
    fn over(&self) -> bool {
        self.ends.iter().any(|e| e.over().is_some())
    }
    fn run(&mut self, until: Us, done: impl Fn(&Call) -> bool) {
        while self.now < until && !self.over() && !done(self) {
            self.step(until);
        }
    }
    /// Until the file has arrived.
    fn finish(&mut self) {
        self.run(self.now + 120 * S, |c| c.got == c.total);
    }

    fn step(&mut self, until: Us) {
        let now = self.now;
        while self.sent < self.total {
            let n = (self.total - self.sent).min(1024);
            let data: Vec<u8> = (self.sent..self.sent + n).map(byte).collect();
            let took = self.ends[1].write(&data) as u64;
            self.sent += took;
            if took < n {
                break;
            }
        }
        for i in 0..2 {
            if self.ends[i].wants_addresses() {
                let outside = self.homes[i].send(STUN.parse().unwrap());
                let mut list = vec![self.homes[i].inside];
                list.extend((outside != self.homes[i].inside).then_some(outside));
                self.ends[i].set_addresses(list);
            }
            while let Some((way, bytes)) = self.ends[i].poll(now) {
                let (line, from, at) = match way {
                    Way::Relay => (&mut self.relay[i], Way::Relay, Option::None),
                    Way::Direct(to) => (&mut self.direct[i], Way::Direct(self.homes[i].send(to)), Some(to)),
                };
                if let Some(when) = line.send(now, bytes.len(), &mut self.rnd) {
                    self.id += 1;
                    self.flying.insert((when, self.id), Packet { to: 1 - i, from, at, bytes });
                }
            }
        }
        if self.met.is_none() && self.is_direct() {
            self.met = Some(now);
        }
        let wake = until.min(self.ends[0].wake(now)).min(self.ends[1].wake(now)).max(now + 1);
        match self.flying.first_entry() {
            Some(e) if e.key().0 <= wake => {
                self.now = e.key().0.max(now);
                let p = e.remove();
                self.arrived(p);
            }
            _ => self.now = wake,
        }
    }

    fn arrived(&mut self, mut p: Packet) {
        match (p.from, p.at) {
            (Way::Direct(from), Some(at)) => {
                let home = &self.homes[p.to];
                if at.ip() != home.outside || !home.lets_in(from, at.port()) {
                    return;
                }
            }
            _ => self.relayed += p.bytes.len(),
        }
        self.ends[p.to].received(self.now, p.from, &mut p.bytes);
        let mut new = Vec::new();
        self.ends[0].read(&mut new, usize::MAX);
        assert!(new.iter().zip(self.got..).all(|(b, i)| *b == byte(i)), "wrong bytes at {}", self.got);
        if !new.is_empty() {
            self.got += new.len() as u64;
            self.standstill = self.standstill.max(self.now - self.got_at);
            self.got_at = self.now;
        }
    }
}

/// Loss, delay (one way, ms) and overtaking on both ways, through the server and directly.
#[derive(Clone, Copy, Debug)]
struct Weather {
    loss: f64,
    delay: u64,
    jitter: Us,
}
const FAIR: Weather = Weather { loss: 0.0, delay: 20, jitter: 0 };
/// 5 % of the packets are lost, 200 ms there and back, and packets overtake each other.
const BAD: Weather = Weather { loss: 0.05, delay: 100, jitter: 20 * MS };
/// The same with 200 ms in each direction.
const FAR: Weather = Weather { loss: 0.05, delay: 200, jitter: 20 * MS };

fn call(v: Router, h: Router, w: Weather, mbit: f64, total: u64) -> Call {
    let mut l = line(mbit, w.delay, 100);
    (l.loss, l.jitter) = (w.loss, w.jitter);
    Call::new(v, h, l, l, total, 1)
}

/// Every pair of routers, on a few threads.
fn every_pair(f: impl Fn(Router, Router) + Sync) {
    std::thread::scope(|s| {
        for v in ALL {
            let f = &f;
            s.spawn(move || ALL.into_iter().for_each(|h| f(v, h)));
        }
    });
}

#[test]
fn every_pair_of_routers_on_good_and_bad_lines() {
    every_pair(|v, h| {
        for w in [FAIR, BAD, FAR] {
            let what = format!("{v:?} to {h:?}, {w:?}");
            let mut c = call(v, h, w, 2.0, 128 << 10);
            c.finish();
            assert_eq!((c.got, c.ends[0].over()), (c.total, Option::None), "{what}");
            // A short file can be through before the two have met.
            c.run(c.now + 12 * S, |c| c.met.is_some());
            assert_eq!(c.met.is_some(), !hopeless(v, h), "{what}");
            assert!(c.standstill < 3 * S, "{what}: stood still for {} ms", c.standstill / MS);
        }
    });
}

/// A call of `w`'s weather that has been going on for 5 s, with a file that takes about 3 s more.
fn going_on(v: Router, h: Router, w: Weather, what: &str) -> Call {
    let mut c = call(v, h, w, 0.5, 500 << 10);
    c.run(5 * S, |_| false);
    assert_eq!(c.is_direct(), !hopeless(v, h), "{what}");
    assert!(c.got < c.total, "{what}: already done");
    c.standstill = 0;
    c
}

fn forget(c: &mut Call, who: usize) {
    c.homes[who].forget();
    c.finish();
}
fn move_away(c: &mut Call) {
    c.homes[0].move_away();
    c.relay.iter_mut().for_each(|l| l.up = false);
    c.finish();
}

/// A router that restarts, or that hands out other ports, while the server is still there for both.
#[test]
fn a_router_that_forgets_its_ports() {
    every_pair(|v, h| {
        for (w, who) in [(FAIR, 0), (BAD, 1)] {
            let what = format!("{v:?} to {h:?}, {w:?}, side {who}");
            let mut c = going_on(v, h, w, &what);
            forget(&mut c, who);
            assert_eq!((c.got, c.ends[0].over()), (c.total, Option::None), "{what}");
            assert!(c.standstill < 4500 * MS, "{what}: stood still for {} ms", c.standstill / MS);
            c.run(c.now + 15 * S, |_| false);
            assert_eq!(c.is_direct(), !hopeless(v, h), "{what}: afterwards");
        }
    });
}

/// The viewer's computer changes networks. Its connection to the server dies with the old address, and so nobody can
/// introduce the two again. The call goes on only where the host's router lets strangers in; otherwise both notice, and the app calls again.
#[test]
fn moving_to_another_network() {
    every_pair(|v, h| {
        for w in [FAIR, BAD] {
            let what = format!("{v:?} to {h:?}, {w:?}");
            let mut c = going_on(v, h, w, &what);
            let moved = c.now;
            move_away(&mut c);
            if matches!(h, None | Open) {
                assert_eq!((c.got, c.ends[0].over()), (c.total, Option::None), "{what}");
                assert!(c.is_direct() && c.standstill < 4500 * MS, "{what}: stood still for {} ms", c.standstill / MS);
            } else {
                assert!(c.ends.iter().any(|e| e.over() == Some(Over::Silent)), "{what}");
                assert!(c.now < moved + 14 * S, "{what}: noticed after {} ms", (c.now - moved) / MS);
            }
        }
    });
}

/// `cargo test --lib away::routers::numbers -- --ignored --nocapture`
#[test]
#[ignore = "prints numbers"]
fn numbers() {
    let lines = std::sync::Mutex::new(Vec::new());
    every_pair(|v, h| {
        for (i, w) in [FAIR, BAD, FAR].into_iter().enumerate() {
            let mut c = call(v, h, w, 5.0, 3 << 20);
            c.finish();
            let direct = c.met.map_or("never".into(), |t| format!("{} ms", t / MS));
            let (mbit, share) = (c.total as f64 * 8.0 / c.now as f64, (100 * c.relayed as u64 / c.total).min(100));
            let pair = format!("{v:?}, {h:?}");
            lines.lock().unwrap().push((i, format!("{pair:<26}{mbit:>8.1}{direct:>12}{share:>12} %{:>9} ms", c.standstill / MS)));
        }
        let pair = format!("{v:?}, {h:?}");
        let mut stood = [0; 2];
        for who in 0..2 {
            let mut c = going_on(v, h, BAD, &pair);
            forget(&mut c, who);
            stood[who] = c.standstill / MS;
        }
        let mut c = going_on(v, h, BAD, &pair);
        let at = c.now;
        move_away(&mut c);
        let moved = if c.over() { format!("over after {} ms", (c.now - at) / MS) } else { format!("{} ms", c.standstill / MS) };
        lines.lock().unwrap().push((3, format!("{pair:<26}{:>12} ms{:>12} ms{moved:>22}", stood[0], stood[1])));
    });
    let mut lines = lines.into_inner().unwrap();
    lines.sort();
    for (i, w) in [FAIR, BAD, FAR].into_iter().enumerate() {
        println!("{w:?}\n{:<26}{:>8}{:>12}{:>14}{:>12}", "viewer, host", "Mbit/s", "direct after", "by the server", "stood still");
        lines.iter().filter(|l| l.0 == i).for_each(|l| println!("{}", l.1));
    }
    println!("Stood still after a change, {BAD:?}\n{:<26}{:>15}{:>15}{:>22}", "viewer, host", "viewer's router", "host's router", "viewer moved");
    lines.iter().filter(|l| l.0 == 3).for_each(|l| println!("{}", l.1));
}

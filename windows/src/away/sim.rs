//! The tunnel in a simulated network with virtual time: links with a speed, a queue, delay, loss and
//! reordering, and a TCP (CUBIC) beside it for comparison (docs/design/AWAY.md, "The tunnel").
use super::flow::{Us, MS};
use super::keys::Pair;
use super::tunnel::{Setup, Tunnel, Way};
use crate::identity::Identity;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::net::SocketAddr;

const S: Us = 1000 * MS;

/// Repeatable random numbers.
pub struct Rnd(u64);
impl Rnd {
    pub fn new(seed: u64) -> Rnd {
        Rnd(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    pub fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// One direction of a line: speed in Mbit/s, delay, and the queue in front of it in bytes.
#[derive(Clone, Copy)]
pub struct Line {
    mbit: f64,
    delay: Us,
    queue: usize,
    pub loss: f64,
    /// Up to this much more delay for each packet, so that they overtake each other.
    pub jitter: Us,
    pub up: bool,
    free_at: f64,
    /// Queueing that the packets met: sum, count, most.
    waited: (f64, f64, f64),
}

pub fn line(mbit: f64, delay_ms: u64, queue_ms: u64) -> Line {
    Line {
        mbit,
        delay: delay_ms * MS,
        queue: (mbit * 125.0 * queue_ms as f64) as usize,
        loss: 0.0,
        jitter: 0,
        up: true,
        free_at: 0.0,
        waited: (0.0, 0.0, 0.0),
    }
}

impl Line {
    /// When a packet arrives at the other end, if it does.
    pub fn send(&mut self, now: Us, size: usize, rnd: &mut Rnd) -> Option<Us> {
        let per_us = self.mbit / 8.0;
        let wait = (self.free_at - now as f64).max(0.0);
        if !self.up || wait * per_us + size as f64 > self.queue as f64 {
            return None;
        }
        self.waited = (self.waited.0 + wait, self.waited.1 + 1.0, self.waited.2.max(wait));
        self.free_at = self.free_at.max(now as f64) + (size + 28) as f64 / per_us;
        let more = (self.jitter as f64 * rnd.next()) as Us;
        (rnd.next() >= self.loss).then_some(self.free_at as Us + self.delay + more)
    }
}

/// A TCP sender with CUBIC (RFC 9438) and selective acknowledgements, always with something to send.
struct Tcp {
    window: f64,
    threshold: f64,
    most: f64,
    cut_at: Us,
    recover: u64,
    next: u64,
    sent: BTreeMap<u64, Us>,
    low: Us,
    srtt: f64,
    round: (u64, Us),
    heard: Us,
    arrived: u64,
}

impl Tcp {
    fn new() -> Tcp {
        Tcp {
            window: 10.0,
            threshold: f64::MAX,
            most: 0.0,
            cut_at: 0,
            recover: 0,
            next: 0,
            sent: BTreeMap::new(),
            low: Us::MAX,
            srtt: 0.0,
            round: (0, Us::MAX),
            heard: 0,
            arrived: 0,
        }
    }
    fn cut(&mut self, now: Us) {
        self.most = if self.window < self.most { self.window * 0.85 } else { self.window };
        self.window = (self.window * 0.7).max(2.0);
        (self.threshold, self.cut_at, self.recover) = (self.window, now, self.next);
    }
    fn acked(&mut self, now: Us, number: u64) {
        self.heard = now;
        let Some(at) = self.sent.remove(&number) else { return };
        self.arrived += 1;
        let rtt = now - at;
        self.low = self.low.min(rtt);
        self.srtt = if self.srtt == 0.0 { rtt as f64 } else { self.srtt * 0.875 + rtt as f64 * 0.125 };
        self.round.1 = self.round.1.min(rtt);
        if number >= self.round.0 {
            // HyStart, as Linux does it.
            if self.window < self.threshold && self.round.1 > self.low + (self.low / 8).clamp(4 * MS, 16 * MS) {
                self.threshold = self.window;
            }
            self.round = (self.next, Us::MAX);
        }
        let lost: Vec<u64> = self.sent.range(..number.saturating_sub(2)).map(|s| *s.0).collect();
        if lost.iter().any(|l| *l >= self.recover) {
            self.cut(now);
        }
        lost.iter().for_each(|l| {
            self.sent.remove(l);
        });
        if number < self.recover {
            return;
        }
        if self.window < self.threshold {
            self.window += 1.0;
        } else {
            let k = (self.most * 0.3 / 0.4).max(0.0).cbrt();
            let t = (now - self.cut_at) as f64 / 1e6 + self.srtt / 1e6;
            let target = (0.4 * (t - k).powi(3) + self.most).clamp(self.window, self.window * 1.5);
            // At least what Reno would do.
            self.window += ((target - self.window) / self.window).max(0.53 / self.window);
        }
    }
    fn may_send(&mut self, now: Us) -> bool {
        if !self.sent.is_empty() && now > self.heard + 400 * MS + self.srtt as Us {
            self.sent.clear();
            self.cut(now);
            self.window = 2.0;
            self.heard = now;
        }
        (self.sent.len() as f64) < self.window
    }
}

enum Event {
    Packet { to: usize, from: Way, bytes: Vec<u8> },
    TcpData(u64),
    TcpAck(u64),
    Video(u64),
}

/// Which line a tunnel's packets take.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    Relay,
    Direct,
    Other,
}

struct Net {
    now: Us,
    rnd: Rnd,
    /// 0 = the sender, 1 = the receiver.
    ends: [Tunnel; 2],
    /// By route, then by who sends.
    lines: [[Line; 2]; 3],
    events: BinaryHeap<Reverse<(Us, u64)>>,
    what: BTreeMap<u64, Event>,
    id: u64,
    tcp: Option<Tcp>,
    video: Option<Video>,
    /// What the tunnel has carried, and when bytes last arrived; the longest standstill.
    sent: u64,
    total: u64,
    got: u64,
    got_at: Us,
    standstill: Us,
    carry: Vec<u8>,
}

/// Glide's UDP video beside the tunnel: a steady stream whose speed goes by its own queueing (a
/// sketch of udp/rate.rs: down above 25 ms or with loss, up below 8 ms).
struct Video {
    mbit: f64,
    wanted: f64,
    next: Us,
    judge: Us,
    low: Us,
    round: Us,
    arrived: u64,
}

const DIRECT: [&str; 2] = ["10.0.0.1:50001", "10.0.0.2:50002"];
const OTHER: [&str; 2] = ["[fd00::1]:50001", "[fd00::2]:50002"];

fn route(way: Way) -> Route {
    match way {
        Way::Relay => Route::Relay,
        Way::Direct(a) if a.is_ipv4() => Route::Direct,
        Way::Direct(_) => Route::Other,
    }
}
fn address(route: Route, who: usize) -> Way {
    let a = |s: &str| Way::Direct(s.parse::<SocketAddr>().unwrap());
    match route {
        Route::Relay => Way::Relay,
        Route::Direct => a(DIRECT[who]),
        Route::Other => a(OTHER[who]),
    }
}

pub fn pair_of_tunnels(relays: bool, relay_kbps: u32) -> [Tunnel; 2] {
    let (h, v) = (Identity::from_bytes([1; 32]), Identity::from_bytes([2; 32]));
    let keys = Pair::host(&h, &v.public()).unwrap().tunnel(&[3; 16], &[4; 16]);
    [true, false].map(|viewer| Tunnel::new(0, &Setup { viewer, relays, relay_kbps }, &keys))
}

pub fn byte(i: u64) -> u8 {
    (i ^ (i >> 8) ^ (i >> 16)) as u8
}

impl Net {
    /// `both`: the same line in both directions.
    fn new(relay: Line, total: u64) -> Net {
        let mut dead = line(1.0, 1, 10);
        dead.up = false;
        Net {
            now: 0,
            rnd: Rnd(0x9e37_79b9_7f4a_7c15),
            ends: pair_of_tunnels(true, 0),
            lines: [[relay; 2], [dead; 2], [dead; 2]],
            events: BinaryHeap::new(),
            what: BTreeMap::new(),
            id: 0,
            tcp: None,
            video: None,
            sent: 0,
            total,
            got: 0,
            got_at: 0,
            standstill: 0,
            carry: Vec::new(),
        }
    }

    fn at(&mut self, when: Us, e: Event) {
        self.id += 1;
        self.events.push(Reverse((when, self.id)));
        self.what.insert(self.id, e);
    }

    fn run(&mut self, until: Us) {
        while self.now < until && self.got < self.total {
            self.step(until);
        }
    }

    fn step(&mut self, until: Us) {
        let now = self.now;
        // The sender's program always has more; the receiver's reads at once.
        while self.sent < self.total {
            let n = (self.total - self.sent).min(1024);
            let data: Vec<u8> = (self.sent..self.sent + n).map(byte).collect();
            let took = self.ends[0].write(&data) as u64;
            self.sent += took;
            if took < n {
                break;
            }
        }
        for i in 0..2 {
            if self.ends[i].wants_addresses() {
                let list = [Route::Direct, Route::Other].map(|r| match address(r, i) {
                    Way::Direct(a) => a,
                    Way::Relay => unreachable!(),
                });
                self.ends[i].set_addresses(list.to_vec());
            }
            while let Some((way, bytes)) = self.ends[i].poll(now) {
                let r = route(way);
                assert!(r == Route::Relay || way == address(r, 1 - i), "{way:?}");
                if let Some(t) = self.lines[r as usize][i].send(now, bytes.len(), &mut self.rnd) {
                    self.at(t, Event::Packet { to: 1 - i, from: address(r, i), bytes });
                }
            }
        }
        while self.tcp.as_mut().is_some_and(|t| t.may_send(now)) {
            let t = self.tcp.as_mut().expect("checked");
            let n = t.next;
            t.next += 1;
            t.sent.insert(n, now);
            if let Some(when) = self.lines[0][0].send(now, 1200, &mut self.rnd) {
                self.at(when, Event::TcpData(n));
            }
        }
        if let Some(v) = self.video.as_mut().filter(|v| now >= v.next) {
            // 60 pictures a second.
            let packets = (v.mbit * 1e6 / 8.0 / 60.0 / 1200.0).ceil() as u64;
            v.next = now + S / 60;
            self.ends[0].video_sent(now);
            for _ in 0..packets {
                if let Some(when) = self.lines[1][0].send(now, 1200, &mut self.rnd) {
                    self.at(when, Event::Video(now));
                }
            }
        }
        let mut next = until.min(self.ends[0].wake(now)).min(self.ends[1].wake(now));
        if let Some(v) = &self.video {
            next = next.min(v.next);
        }
        if let Some(t) = &self.tcp {
            next = next.min(now + 10 * MS).min(if t.sent.is_empty() { now + 1 } else { Us::MAX });
        }
        match self.events.peek() {
            Some(Reverse((t, _))) if *t <= next => {
                let Reverse((t, id)) = self.events.pop().expect("peeked");
                self.now = t.max(now);
                let e = self.what.remove(&id).expect("scheduled");
                self.happen(e);
            }
            _ => self.now = next.max(now + 1),
        }
    }

    fn happen(&mut self, e: Event) {
        let now = self.now;
        match e {
            Event::Packet { to, from, mut bytes } => {
                self.ends[to].received(now, from, &mut bytes);
                if to == 1 {
                    self.carry.clear();
                    let n = self.ends[1].read(&mut self.carry, usize::MAX) as u64;
                    assert!(self.carry.iter().zip(self.got..).all(|(b, i)| *b == byte(i)), "wrong bytes at {}", self.got);
                    self.got += n;
                    if n > 0 {
                        self.standstill = self.standstill.max(now - self.got_at);
                        self.got_at = now;
                    }
                }
            }
            Event::TcpData(n) => {
                let back = now + self.lines[0][1].delay;
                self.at(back, Event::TcpAck(n));
            }
            Event::TcpAck(n) => self.tcp.as_mut().expect("runs").acked(now, n),
            Event::Video(sent) => {
                let v = self.video.as_mut().expect("runs");
                let trip = now - sent;
                v.arrived += 1200;
                v.low = v.low.min(trip);
                v.round = v.round.min(trip);
                if now > v.judge {
                    let queue = v.round - v.low;
                    if queue > 25 * MS {
                        v.mbit = (v.mbit * 0.85).max(1.0);
                    } else if queue < 8 * MS {
                        v.mbit = (v.mbit * 1.08).min(v.wanted);
                    }
                    (v.judge, v.round) = (now + 100 * MS, Us::MAX);
                }
            }
        }
    }

    fn mbit(&self, bytes: u64, time: Us) -> f64 {
        bytes as f64 * 8.0 / time as f64
    }
}

/// What TCP does alone on a line, in Mbit/s.
fn tcp_alone(l: Line, time: Us) -> f64 {
    let mut n = Net::new(l, 0);
    n.total = 1;
    n.sent = 1; // nothing for the tunnel
    n.tcp = Some(Tcp::new());
    n.run(time);
    n.mbit(n.tcp.as_ref().unwrap().arrived * 1200, time)
}

fn beside_video(mbit: f64, wanted: f64) -> Net {
    let mut n = Net::new(line(20.0, 30, 200), u64::MAX);
    n.lines[1] = [line(mbit, 15, 200); 2];
    n.video = Some(Video { mbit: wanted, wanted, next: S, judge: 0, low: Us::MAX, round: Us::MAX, arrived: 0 });
    n
}

#[test]
fn as_fast_as_tcp_with_a_short_queue() {
    for (mbit, delay, queue) in [(5.0, 25, 500), (20.0, 5, 20), (20.0, 50, 100)] {
        let (l, time) = (line(mbit, delay, queue), 6 * S);
        let mut n = Net::new(l, u64::MAX);
        n.run(time);
        let (got, tcp, waited) = (n.mbit(n.got, time), tcp_alone(l, time), n.lines[0][0].waited);
        assert!(got > 0.9 * tcp, "{mbit} Mbit/s, {delay} ms: {got:.1} and TCP {tcp:.1}");
        assert!(waited.0 / waited.1 < 40_000.0, "{mbit} Mbit/s, {delay} ms: {:.0} us in the queue", waited.0 / waited.1);
    }
}

#[test]
fn shares_a_line_with_tcp() {
    for queue in [20, 100, 500] {
        let (l, time) = (line(10.0, 15, queue), 20 * S);
        let mut n = Net::new(l, u64::MAX);
        n.tcp = Some(Tcp::new());
        n.run(time);
        let share = |bytes| n.mbit(bytes, time) / l.mbit;
        let (tcp, own) = (share(n.tcp.as_ref().unwrap().arrived * 1200), share(n.got));
        let fair = if queue == 20 { 0.25 } else { 0.5 };
        assert!(tcp > fair && own > 0.08, "queue of {queue} ms: TCP {tcp:.2}, tunnel {own:.2}");
    }
}

#[test]
fn loss_and_overtaking() {
    // 4 MB each. `run` checks every byte.
    let total = 4 << 20;
    let mut lossy = line(20.0, 100, 100);
    lossy.loss = 0.05;
    let mut mixed = line(20.0, 20, 100);
    mixed.jitter = 20 * MS;
    for (l, at_least) in [(lossy, 2.0), (mixed, 10.0)] {
        let mut n = Net::new(l, total);
        n.run(60 * S);
        assert_eq!(n.got, total);
        let speed = n.mbit(total, n.now);
        assert!(speed > at_least, "{speed:.1} Mbit/s");
    }
}

#[test]
fn a_file_survives_path_changes() {
    let total = 12 << 20;
    let mut n = Net::new(line(10.0, 40, 100), total);
    n.run(2 * S);
    assert_eq!(n.ends[0].direct(), None);
    // A direct path opens, dies in the middle, and later another one opens.
    n.lines[1] = [line(20.0, 10, 100); 2];
    let there = |n: &Net, r| n.ends.iter().zip([1, 0]).all(|(e, other)| e.direct().map(Way::Direct) == Some(address(r, other)));
    while !there(&n, Route::Direct) {
        assert!(n.now < 6 * S, "no direct path");
        n.step(60 * S);
    }
    n.run(n.now + 1500 * MS);
    n.standstill = 0;
    n.lines[1].iter_mut().for_each(|l| l.up = false);
    n.run(n.now + 5 * S);
    assert_eq!(n.ends[0].direct(), None, "back to the server");
    n.lines[2] = [line(20.0, 10, 100); 2];
    while !there(&n, Route::Other) {
        assert!(n.now < 30 * S, "no other direct path");
        n.step(60 * S);
    }
    n.run(60 * S);
    assert_eq!(n.got, total);
    assert!(n.standstill < 3500 * MS, "stood still for {} ms", n.standstill / MS);
}

#[test]
fn gives_way_to_the_video_beside_it() {
    let mut n = beside_video(12.0, 6.0);
    n.run(12 * S);
    let (video, own) = (n.mbit(n.video.as_ref().unwrap().arrived, 11 * S), n.mbit(n.got, 12 * S));
    assert!(n.ends[0].direct().is_some());
    assert!(video > 0.9 * 6.0 && own > 3.0, "video {video:.1}, tunnel {own:.1}");
}

#[test]
#[ignore = "prints numbers"]
fn numbers_clean() {
    let time = 10 * S;
    println!("clean line: Mbit/s, delay, queue | tcp | tunnel, queueing mean / most");
    for (mbit, delay) in [(5.0, 5), (5.0, 25), (5.0, 50), (20.0, 5), (20.0, 25), (20.0, 50), (100.0, 5), (100.0, 25), (100.0, 50)] {
        for queue in [20, 100, 500] {
            let l = line(mbit, delay, queue);
            let tcp = tcp_alone(l, time);
            let mut n = Net::new(l, u64::MAX);
            n.run(time);
            let w = n.lines[0][0].waited;
            println!("clean {mbit:5} {:4} ms {queue:4} ms | {tcp:6.1} | {:6.1} {:3.0}%  {:5.1} / {:5.1} ms", 2 * delay, n.mbit(n.got, time),
                n.mbit(n.got, time) / tcp * 100.0, w.0 / w.1 / 1e3, w.2 / 1e3);
        }
    }
}

#[test]
#[ignore = "prints numbers"]
fn numbers_beside_tcp() {
    println!("beside one TCP | tcp share, tunnel share");
    for (mbit, delay) in [(5.0, 25), (10.0, 15), (20.0, 5), (20.0, 25), (100.0, 25)] {
        for queue in [20, 50, 100, 200, 500] {
            let mut n = Net::new(line(mbit, delay, queue), u64::MAX);
            n.tcp = Some(Tcp::new());
            n.run(40 * S);
            println!("tcp {mbit:5} {:4} ms {queue:4} ms | {:3.0}% {:3.0}%", 2 * delay, n.mbit(n.tcp.as_ref().unwrap().arrived * 1200, 40 * S) / mbit * 100.0,
                n.mbit(n.got, 40 * S) / mbit * 100.0);
        }
    }
}

#[test]
#[ignore = "prints numbers"]
fn numbers_loss() {
    println!("loss | tcp | tunnel");
    for (mbit, delay, loss) in [(20.0, 100, 0.05), (20.0, 100, 0.01), (100.0, 25, 0.001), (100.0, 25, 0.003), (20.0, 25, 0.002), (20.0, 100, 0.10), (20.0, 25, 0.05), (100.0, 25, 0.03), (5.0, 50, 0.05)] {
        let mut l = line(mbit, delay, 100);
        l.loss = loss;
        let mut n = Net::new(l, u64::MAX);
        n.run(30 * S);
        println!("loss {mbit:5} {:4} ms {:3.1}% | {:5.1} | {:5.1}", 2 * delay, loss * 100.0, tcp_alone(l, 30 * S), n.mbit(n.got, 30 * S));
    }
}

#[test]
#[ignore = "prints numbers"]
fn numbers_reordering() {
    println!("reordering");
    for (mbit, delay, jitter) in [(20.0, 20, 5), (20.0, 20, 20), (100.0, 20, 20), (20.0, 50, 20)] {
        let mut l = line(mbit, delay, 100);
        l.jitter = jitter * MS;
        let mut n = Net::new(l, u64::MAX);
        n.run(20 * S);
        println!("reorder {mbit:5} {:4} ms +{jitter:2} | {:5.1}", 2 * delay, n.mbit(n.got, 20 * S));
    }
}

#[test]
#[ignore = "prints numbers"]
fn numbers_beside_video() {
    println!("beside video (wants) | video, tunnel, queueing mean / most");
    for (mbit, wanted) in [(20.0, 10.0), (20.0, 15.0), (50.0, 20.0), (8.0, 5.0)] {
        let mut n = beside_video(mbit, wanted);
        n.run(30 * S);
        let w = n.lines[1][0].waited;
        println!("video {mbit:5} {wanted:5} | {:5.1} {:5.1} {:5.1} / {:5.1} ms", n.mbit(n.video.as_ref().unwrap().arrived, 29 * S), n.mbit(n.got, 30 * S), w.0 / w.1 / 1e3, w.2 / 1e3);
    }
}

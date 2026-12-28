//! A whole session over a simulated line: the real `Sender` and `Receiver`, a model of TCP, and one
//! queue in front of a bottleneck that both go through. Nothing here reads a clock.
use super::crypto::random_key;
use super::receiver::{self, Receiver};
use super::sender::{Event, Sender};
use super::wire::*;
use super::rate::TcpLine;
use super::Retry;
use crate::protocol::{HostMsg, FRAME_FLAG_KEYFRAME};
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;

const MS: u64 = 1000;
const SECOND: u64 = 1_000_000;
const TICK: u64 = 500;
const MSS: u64 = 1360;
/// What the system takes of a TCP connection before a write waits.
const SOCKET_BUFFER: u64 = 4 << 20;

/// xorshift, so that a failure repeats.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n.max(1)
    }
}

#[derive(Clone)]
pub(super) struct Line {
    /// Bits a second from each time on.
    pub rate: Vec<(u64, u64)>,
    /// There and back, without a queue.
    pub rtt: u64,
    /// Bytes the queue in front of the bottleneck holds.
    pub queue: u64,
    /// Of 1000 datagrams or segments.
    pub loss: u64,
    /// From when until when datagrams get lost, all of them.
    pub blocked: Option<(u64, u64)>,
}

enum Packet {
    Udp(Vec<u8>),
    Segment(u64, u64, u64),
}

struct Wire {
    line: Line,
    waiting: VecDeque<(u64, Packet)>,
    bytes: u64,
    /// Bits the bottleneck may still send in this tick.
    credit: f64,
    flying: VecDeque<(u64, Packet)>,
}

impl Wire {
    fn rate(&self, now: u64) -> u64 {
        self.line.rate.iter().rev().find(|r| r.0 <= now).unwrap().1
    }
    fn put(&mut self, size: u64, p: Packet, rng: &mut Rng) {
        if self.bytes + size > self.line.queue || rng.below(1000) < self.line.loss {
            return;
        }
        self.bytes += size;
        self.waiting.push_back((size, p));
    }
    fn step(&mut self, now: u64) -> Vec<Packet> {
        self.credit += self.rate(now) as f64 * TICK as f64 / 1e6;
        while self.waiting.front().is_some_and(|w| self.credit >= w.0 as f64 * 8.0) {
            let (size, p) = self.waiting.pop_front().unwrap();
            self.credit -= size as f64 * 8.0;
            self.bytes -= size;
            self.flying.push_back((now + self.line.rtt / 2, p));
        }
        if self.waiting.is_empty() {
            self.credit = 0.0;
        }
        let n = self.flying.partition_point(|f| f.0 <= now);
        self.flying.drain(..n).map(|f| f.1).collect()
    }
}

/// TCP from the host to the viewer: slow start, CUBIC, selective acknowledgements, timeouts.
struct Tcp {
    written: u64,
    una: u64,
    next: u64,
    cwnd: f64,
    threshold: f64,
    peak: f64,
    reduced: u64,
    recover: u64,
    /// Not acknowledged: start → length.
    segments: BTreeMap<u64, u64>,
    /// In the order they were sent: number → (start, when).
    sent: BTreeMap<u64, (u64, u64)>,
    /// To be sent again.
    lost: std::collections::BTreeSet<u64>,
    count: u64,
    srtt: f64,
    var: f64,
    backoff: u32,
    heard: u64,
    /// The viewer's end: what it has in order, and what lies beyond a hole.
    got: u64,
    beyond: BTreeMap<u64, u64>,
}

impl Tcp {
    fn new(rtt: u64) -> Tcp {
        Tcp {
            written: 0,
            una: 0,
            next: 0,
            cwnd: 10.0,
            threshold: 1e9,
            peak: 0.0,
            reduced: 0,
            recover: 0,
            segments: BTreeMap::new(),
            sent: BTreeMap::new(),
            lost: Default::default(),
            count: 0,
            srtt: rtt as f64,
            var: rtt as f64 / 2.0,
            backoff: 0,
            heard: 0,
            got: 0,
            beyond: BTreeMap::new(),
        }
    }
    fn unacked(&self) -> u64 {
        self.written - self.una
    }
    /// The segment sent as number `n` arrived.
    fn acked(&mut self, n: u64, start: u64, now: u64) {
        let full = self.sent.len() as f64 * 2.0 >= self.cwnd;
        let sent = self.sent.remove(&n);
        // Sent twice, and the other one was first.
        if self.segments.remove(&start).is_none() {
            return;
        }
        if let Some((_, at)) = sent {
            let sample = (now - at) as f64;
            self.var = 0.75 * self.var + 0.25 * (sample - self.srtt).abs();
            self.srtt = 0.875 * self.srtt + 0.125 * sample;
        }
        self.lost.remove(&start);
        (self.heard, self.backoff) = (now, 0);
        self.una = self.segments.keys().next().copied().unwrap_or(self.next);
        // Three sent later arrived.
        let mut fresh = false;
        while let Some(e) = self.sent.first_entry().filter(|e| e.key() + 3 <= n) {
            let (s, _) = e.remove();
            if self.segments.contains_key(&s) {
                self.lost.insert(s);
                fresh |= s >= self.recover;
            }
        }
        if fresh {
            self.peak = self.cwnd;
            self.cwnd = (self.cwnd * 0.7).max(2.0);
            (self.threshold, self.reduced, self.recover) = (self.cwnd, now, self.next);
        } else if self.cwnd < self.threshold {
            self.cwnd += f64::from(full);
        } else if full {
            let k = (self.peak * 0.3 / 0.4).cbrt();
            let cubic = 0.4 * ((now - self.reduced) as f64 / 1e6 - k).powi(3) + self.peak;
            self.cwnd += ((cubic - self.cwnd) / self.cwnd).clamp(0.01 / self.cwnd, 0.5);
        }
    }
    /// What leaves now: (number, start, length).
    fn send(&mut self, now: u64) -> Vec<(u64, u64, u64)> {
        let timeout = ((self.srtt + 4.0 * self.var).max(200_000.0) as u64) << self.backoff.min(6);
        if !self.segments.is_empty() && now >= self.heard + timeout {
            self.lost.extend(self.segments.keys());
            self.sent.clear();
            self.threshold = (self.cwnd * 0.5).max(2.0);
            (self.cwnd, self.peak) = (1.0, self.threshold);
            self.backoff += 1;
            (self.heard, self.recover, self.reduced) = (now, self.next, now);
        }
        let mut out = Vec::new();
        while (self.sent.len() as f64) < self.cwnd {
            let start = match self.lost.pop_first() {
                Some(s) => s,
                None if self.next < self.written => {
                    if self.segments.is_empty() {
                        self.heard = now;
                    }
                    let s = self.next;
                    self.next += MSS.min(self.written - s);
                    self.segments.insert(s, self.next - s);
                    s
                }
                None => break,
            };
            self.count += 1;
            self.sent.insert(self.count, (start, now));
            out.push((self.count, start, self.segments[&start]));
        }
        out
    }
    fn arrived(&mut self, start: u64, len: u64) {
        self.beyond.insert(start, len);
        while let Some(e) = self.beyond.first_entry().filter(|e| *e.key() <= self.got) {
            self.got = self.got.max(e.key() + e.get());
            e.remove();
        }
    }
}

enum Says {
    Pong,
    Frame { made: u64 },
    Path(VideoPath),
}

/// What happens on the screen besides typing.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Shows {
    /// Something moves three seconds of four.
    Video,
    Text,
}

/// How the host uses TCP.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Host {
    /// 0.9.8 on a Mac: `LinkBacklog`.
    OldMac,
    /// 0.9.8 on Windows and Linux: two messages wait.
    OldPc,
    New,
}

#[derive(Default)]
struct Backlog {
    rate: Option<f64>,
    window: Option<(u64, u64)>,
}
impl Backlog {
    fn backed_up(&mut self, now: u64, acked: u64, unacked: u64) -> bool {
        if unacked < 64 << 10 {
            self.window = None;
        } else {
            match self.window {
                None => self.window = Some((now, acked)),
                Some((t, a)) if now >= t + 100 * MS => {
                    let r = (acked - a) as f64 / ((now - t) as f64 / 1e6);
                    self.rate = Some(self.rate.map_or(r, |o| 0.6 * o + 0.4 * r));
                    self.window = Some((now, acked));
                }
                _ => {}
            }
        }
        unacked >= self.rate.map_or(1 << 20, |r| ((r * 0.1) as u64).max(128 << 10))
    }
}

/// One second of the session.
#[derive(Default, Clone, Debug)]
pub(super) struct Second {
    pub mbps: f64,
    pub shown: u32,
    /// From the encoder to the viewer: the middle one, and the worst.
    pub delay_ms: u64,
    pub worst_ms: u64,
    /// The longest time without a Pong.
    pub pong_ms: u64,
    /// From a key pressed here to the picture with what it did: the middle one, and the worst.
    pub key_ms: u64,
    pub key_worst_ms: u64,
    pub udp: bool,
    /// The queue in the network at the end of it.
    pub queue_ms: u64,
}

pub(super) struct Report {
    pub seconds: Vec<Second>,
    /// When the viewer gave up.
    pub died: Option<u64>,
    /// The same for a viewer that counts only Pongs.
    pub died_old: Option<u64>,
    /// When the bitrate was at its ceiling first.
    pub full: Option<u64>,
    /// Every picture: when it was made, and when the viewer had it.
    pub pictures: Vec<(u64, u64)>,
    pub log: Vec<String>,
}

fn home() -> SocketAddr {
    "192.0.2.10:50000".parse().unwrap()
}

fn offer() -> Offer {
    Offer { version: 1, port: 7421, conn_id: 42, max_datagram: 1200, h2c: random_key(), c2h: random_key() }
}

/// `secs` of a session with `fps` pictures a second, on a screen where something moves most of the time.
pub(super) fn session(line: Line, secs: u64, ceiling: u64, fps: u64, shows: Shows, host: Host, udp: bool) -> Report {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (rtt, back) = (line.rtt, line.rtt / 2);
    let mut wire = Wire { line, waiting: VecDeque::new(), bytes: 0, credit: 0.0, flying: VecDeque::new() };
    let mut tcp = Tcp::new(rtt);
    let mut said = VecDeque::<(u64, Says)>::new();
    // From the viewer: acknowledgements, datagrams, pings (time they arrive).
    let mut acks = VecDeque::<(u64, u64, u64)>::new();
    let mut up = VecDeque::<(u64, Vec<u8>)>::new();
    let mut pings = VecDeque::<u64>::new();
    let mut pressed = VecDeque::<u64>::new();
    let mut closes = VecDeque::<(u64, u8)>::new();

    let (mut sender, mut receiver): (Option<Sender>, Option<Receiver>) = (None, None);
    let (mut epoch, mut on_udp) = (0u16, false);
    let mut up_since = None;
    let mut retry = Retry::default();
    let mut offer_at = udp.then_some(rtt + 100 * MS);
    let mut backlog = Backlog::default();
    let mut line_rate = TcpLine::new(ceiling, None, 0);
    line_rate.rate.round_trip(rtt);
    let (mut key, mut id, mut due) = (true, 0u32, 0u64);
    let mut made = BTreeMap::<u32, u64>::new();
    let (mut pong_at, mut ping_at) = (0u64, 0u64);
    let mut out = Report { seconds: vec![], died: None, died_old: None, full: None, pictures: vec![], log: vec![] };
    let (mut cur, mut delays) = (Second::default(), Vec::<u64>::new());
    // What the viewer goes by: when anything arrived.
    let mut heard = 0u64;
    // Keys: pressed, and at the host then. And how long the picture took.
    let (mut keys, mut typed) = (VecDeque::<(u64, u64)>::new(), Vec::<u64>::new());
    let mut bitrate = if host == Host::New { line_rate.rate.bitrate() } else { ceiling };
    // Something typed isn't in a picture yet.
    let mut changed = false;
    let mut now = 0;
    let say = |tcp: &mut Tcp, said: &mut VecDeque<(u64, Says)>, len: u64, s: Says| {
        tcp.written += len + 20;
        said.push_back((tcp.written, s));
    };
    while now < secs * SECOND {
        macro_rules! log {
            ($($a:tt)*) => { out.log.push(format!("{:6.2} s  {}", now as f64 / 1e6, format!($($a)*))) };
        }
        // What reaches the viewer.
        for p in wire.step(now) {
            heard = now;
            match p {
                Packet::Udp(mut d) => {
                    if let Some(r) = &mut receiver {
                        r.receive(&mut d, now);
                    }
                }
                Packet::Segment(n, start, len) => {
                    tcp.arrived(start, len);
                    acks.push_back((now + back, n, start));
                }
            }
        }
        let mut shown = |made: u64, cur: &mut Second| {
            cur.shown += 1;
            out.pictures.push((made, now));
            while keys.front().is_some_and(|k| k.1 <= made) {
                typed.push((now - keys.pop_front().unwrap().0) / MS);
            }
            delays.push((now - made) / MS);
        };
        while said.front().is_some_and(|s| s.0 <= tcp.got) {
            match said.pop_front().unwrap().1 {
                Says::Pong => pong_at = now,
                Says::Frame { made } => shown(made, &mut cur),
                Says::Path(p) => {
                    if receiver.as_mut().is_some_and(|r| {
                        r.config();
                        r.path(p, now)
                    }) {
                        receiver = None;
                    }
                }
            }
        }
        if let Some(r) = &mut receiver {
            r.tick(now);
            for e in r.events.drain(..) {
                match e {
                    receiver::Event::Send(d) if rng.below(1000) >= wire.line.loss => up.push_back((now + back, d)),
                    receiver::Event::Video(HostMsg::VideoFrame { frame_id, .. }) => shown(made[&frame_id], &mut cur),
                    receiver::Event::Close { reason, .. } => closes.push_back((now + back, reason)),
                    _ => {}
                }
            }
        }
        if now % (150 * MS) == 0 {
            keys.push_back((now, now + back));
            pressed.push_back(now + back);
        }
        if now >= ping_at {
            pings.push_back(now + back);
            ping_at = now + 500 * MS;
        }
        cur.pong_ms = cur.pong_ms.max((now - pong_at) / MS);
        if out.died_old.is_none() && now - pong_at > 6 * SECOND {
            log!("no Pong for 6 s: a viewer up to 0.9.8 gives up");
            out.died_old = Some(now);
        }
        if out.died.is_none() && (now - pong_at > 20 * SECOND || now - heard > 6 * SECOND) {
            log!("the viewer gives up");
            out.died = Some(now);
        }
        // What reaches the host.
        while acks.front().is_some_and(|a| a.0 <= now) {
            let (_, n, start) = acks.pop_front().unwrap();
            tcp.acked(n, start, now);
        }
        while pings.front().is_some_and(|p| *p <= now) {
            pings.pop_front();
            say(&mut tcp, &mut said, 17, Says::Pong);
        }
        let mut failed = None;
        while closes.front().is_some_and(|c| c.0 <= now) {
            let why = closes.pop_front().unwrap().1;
            failed = Some(format!("the viewer closed the path: {why}"));
        }
        if let Some(s) = &mut sender {
            while up.front().is_some_and(|u| u.0 <= now) {
                s.receive(&mut up.pop_front().unwrap().1, home(), now);
            }
        }
        if offer_at.is_some_and(|t| now >= t) {
            offer_at = None;
            let o = offer();
            receiver = Some(Receiver::new(&o, None, epoch, now));
            sender = Some(Sender::new(&o, home(), ceiling, now));
            up.clear();
        }
        // The encoder, held back by whatever carries the video.
        let busy = match (&sender, on_udp, host) {
            (Some(s), true, _) => s.backed_up(),
            (_, _, Host::New) => {
                if line_rate.look(now, tcp.written, tcp.unacked()) && !on_udp {
                    bitrate = line_rate.rate.bitrate();
                }
                line_rate.backed_up(tcp.unacked())
            }
            (_, _, Host::OldMac) => backlog.backed_up(now, tcp.una, tcp.unacked()),
            _ => tcp.unacked() > SOCKET_BUFFER,
        };
        while pressed.front().is_some_and(|p| *p <= now) {
            pressed.pop_front();
            changed = true;
        }
        let moving = shows == Shows::Video && now / SECOND % 4 != 3;
        if now >= due && !busy && (key || moving || changed) {
            let per = bitrate / 8 / fps;
            changed = false;
            let size = if key { (bitrate * 6 / 800).clamp(150_000, 1_200_000) } else if !moving { 3_000 } else { per * (60 + rng.below(80)) / 100 };
            let size = size.max(400) as usize;
            made.insert(id, now);
            if on_udp {
                let flags = if key { FRAME_FLAG_KEYFRAME } else { 0 };
                let m = HostMsg::VideoFrame { frame_id: id, capture_time_us: 0, flags, rects: None, data: vec![7; size] }.encode();
                sender.as_mut().unwrap().enqueue(m, key, false);
            } else {
                say(&mut tcp, &mut said, size as u64, Says::Frame { made: now });
            }
            key = false;
            id += 1;
            due = (due + SECOND / fps).max(now);
        }
        let mut leaving = Vec::new();
        if let Some(s) = &mut sender {
            let o = s.poll(now);
            leaving.extend(o.datagrams.into_iter().map(|(d, _)| (d.len() as u64 + 28, Packet::Udp(d))));
            for e in o.events {
                match e {
                    Event::Up => up_since = Some(now),
                    Event::Resync => key = true,
                    Event::Bitrate(b) if on_udp => bitrate = b,
                    Event::Bitrate(_) => {}
                    Event::Failed { why, .. } => failed = Some(why),
                }
            }
        }
        if out.full.is_none() && bitrate == ceiling {
            out.full = Some(now);
        }
        // The viewer hears of the move on TCP: after what is still to come there.
        if let (Some(t), Some(s)) = (up_since, &mut sender) {
            if host != Host::New || tcp.unacked() < 32 << 10 || now >= t + 2 * SECOND {
                up_since = None;
                    epoch += 1;
                    s.start_rate(ceiling, (host == Host::New).then(|| line_rate.rate.known_elsewhere()));
                    assert!(s.begin(epoch));
                    bitrate = s.rate.bitrate();
                    say(&mut tcp, &mut said, 30, Says::Path(VideoPath { udp: true, epoch, first_seq: 0 }));
                    (on_udp, key) = (true, true);
                    log!("video on UDP, round trip {:.0} ms", s.srtt_ms().unwrap_or(0.0));
            }
        }
        if let (Some(why), Some(_)) = (failed, &sender) {
            log!("video back on TCP at {:.1} Mbps: {why}", bitrate as f64 / 1e6);
            say(&mut tcp, &mut said, 30, Says::Path(VideoPath { udp: false, epoch: if on_udp { epoch } else { 0 }, first_seq: 0 }));
            bitrate = ceiling;
            if let (Host::New, Some(s)) = (host, &sender) {
                line_rate = TcpLine::new(ceiling, Some(s.rate.known_elsewhere()), tcp.written);
                bitrate = line_rate.rate.bitrate();
            }
            (sender, on_udp, key, up_since) = (None, false, true, None);
            offer_at = retry.next_in().map(|d| now + d.as_micros() as u64);
        }
        // Both leave through the same queue, neither always first.
        let mut at = 0;
        for (n, start, len) in tcp.send(now) {
            at += rng.below((leaving.len() - at) as u64 / 2 + 1) as usize;
            leaving.insert(at, (len + 40, Packet::Segment(n, start, len)));
            at += 1;
        }
        for (size, p) in leaving {
            if matches!(p, Packet::Udp(_)) && wire.line.blocked.is_some_and(|(from, to)| (from..to).contains(&now)) {
                continue;
            }
            wire.put(size, p, &mut rng);
        }
        now += TICK;
        if now % SECOND == 0 {
            delays.sort_unstable();
            cur.delay_ms = delays.get(delays.len() / 2).copied().unwrap_or(0);
            cur.worst_ms = delays.last().copied().unwrap_or(0);
            typed.sort_unstable();
            cur.key_ms = typed.get(typed.len() / 2).copied().unwrap_or(0);
            cur.key_worst_ms = typed.last().copied().unwrap_or(0).max(keys.front().map_or(0, |k| (now - k.0) / MS));
            typed.clear();
            cur.mbps = bitrate as f64 / 1e6;
            cur.udp = on_udp;
            cur.queue_ms = wire.bytes * 8000 / wire.rate(now);
            delays.clear();
            out.seconds.push(std::mem::take(&mut cur));
        }
    }
    out
}

fn lines() -> Vec<(&'static str, fn() -> Line)> {
    vec![
        ("5 Mbps, 150 ms, deep queue", || Line { rate: vec![(0, 5_000_000)], rtt: 150 * MS, queue: 1_500_000, loss: 0, blocked: None }),
        ("20 Mbps, 80 ms", || Line { rate: vec![(0, 20_000_000)], rtt: 80 * MS, queue: 1_000_000, loss: 0, blocked: None }),
        ("2 Mbps, 300 ms, 1% loss", || Line { rate: vec![(0, 2_000_000)], rtt: 300 * MS, queue: 500_000, loss: 10, blocked: None }),
        ("100, then 5 Mbps from 20 s", || Line { rate: vec![(0, 100_000_000), (20 * SECOND, 5_000_000)], rtt: 40 * MS, queue: 1_500_000, loss: 0, blocked: None }),
        ("Wi-Fi, 300 Mbps, 4 ms, stands still for 150 ms every 3 s", || Line {
            rate: (0..20).flat_map(|i| [(3 * i * SECOND, 300_000_000), (3 * i * SECOND + 2 * SECOND, 1_000), (3 * i * SECOND + 2150 * MS, 300_000_000)]).collect(),
            rtt: 4 * MS,
            queue: 6_000_000,
            loss: 3,
            blocked: None,
        }),
        ("1 Gbps, 1 ms", || Line { rate: vec![(0, 1_000_000_000)], rtt: MS, queue: 2_000_000, loss: 0, blocked: None }),
    ]
}

/// No slow line ends a session, on UDP or TCP: the bitrate settles below what the line carries, answers
/// don't wait behind the picture, and what is typed shows soon. A line at home is at full bitrate at once.
#[test]
fn a_slow_line_keeps_the_session() {
    // Seconds, on UDP or TCP, Mbps in the end, and at most: ms from a key to its picture (the middle one)
    // and ms without a Pong.
    type Case = (&'static str, u64, Line, bool, std::ops::Range<f64>, u64, u64);
    fn line(rates: &[(u64, u64)], rtt: u64, queue: u64, loss: u64) -> Line {
        Line { rate: rates.iter().map(|&(s, mbps)| (s * SECOND, mbps * 1_000_000)).collect(), rtt: rtt * MS, queue, loss, blocked: None }
    }
    let (five, two) = (line(&[(0, 5)], 150, 1_500_000, 0), line(&[(0, 2)], 300, 500_000, 10));
    let (drop, home) = (line(&[(0, 100), (3, 5)], 40, 1_500_000, 0), line(&[(0, 1000)], 1, 2_000_000, 0));
    let cases: [Case; 8] = [
        ("5 Mbps, 150 ms", 8, five.clone(), true, 3.0..5.5, 400, 1500),
        ("5 Mbps, 150 ms", 8, five, false, 3.0..5.5, 400, 1500),
        ("2 Mbps, 300 ms, 1% lost", 8, two.clone(), true, 1.0..2.2, 1500, 2500),
        // TCP itself gets less than 1 Mbps through here.
        ("2 Mbps, 300 ms, 1% lost", 8, two, false, 1.0..7.0, 3000, 4500),
        ("100, then 5 Mbps", 9, drop.clone(), true, 3.0..5.5, 300, 2500),
        ("100, then 5 Mbps", 9, drop, false, 3.0..5.5, 300, 2500),
        ("1 Gbps", 2, home.clone(), true, 40.0..41.0, 30, 700),
        ("1 Gbps", 2, home, false, 40.0..41.0, 30, 700),
    ];
    std::thread::scope(|s| {
        for (name, secs, line, udp, mbps, key, pong) in cases {
            s.spawn(move || {
                let r = session(line, secs, 40_000_000, 60, Shows::Video, Host::New, udp);
                let what = format!("{name}, UDP {udp}: {:?} {:?}", r.log, r.seconds);
                assert!(r.died.is_none() && r.died_old.is_none(), "{what}");
                let end = r.seconds.last().unwrap();
                assert!(end.udp == udp && mbps.contains(&end.mbps) && end.key_ms <= key, "{what}");
                assert!(r.seconds.iter().all(|s| s.pong_ms <= pong), "{what}");
                assert!(name != "1 Gbps" || r.full.is_some_and(|t| t < 300 * MS), "{what}");
            });
        }
    });
}

/// A line that stands still for a moment keeps the video on UDP, and then the viewer gets the newest
/// picture, not all that were made in between. Whether what was sent meanwhile comes late or is lost.
#[test]
fn a_pause_is_no_failed_path() {
    // For how long, whether it loses everything, and at most: pictures from in between, and ms until one made
    // after it shows. In 0.35 s there is no sure sign of a pause yet. After a loss, a complete resync keyframe
    // skips past dead earlier frames instead of waiting for their deadlines.
    let cases = [(350, false, 20, 500), (500, false, 10, 280), (800, false, 10, 280), (350, true, 12, 420), (500, true, 0, 220), (800, true, 0, 220)];
    let run = |(ms, lost, old, new): (u64, bool, usize, u64)| {
        for at in [2100, 2171, 2333] {
            let (from, to) = (at * MS, (at + ms) * MS);
            let rate = if lost { vec![(0, 80_000_000)] } else { vec![(0, 80_000_000), (from, 1_000), (to, 80_000_000)] };
            let line = Line { rate, rtt: 50 * MS, queue: 6_000_000, loss: 1, blocked: lost.then_some((from, to)) };
            let r = session(line, (at + ms) / 1000 + 2, 40_000_000, 60, Shows::Video, Host::New, true);
            let what = format!("{ms} ms from {at} ms, lost {lost}: {:?} {:?}", r.log, r.seconds);
            assert!(r.seconds.iter().all(|s| s.udp) && r.log.len() == 1, "{what}");
            let between = r.pictures.iter().filter(|p| (from..to - 50 * MS).contains(&p.0)).count();
            let shows = r.pictures.iter().find(|p| p.0 >= to).map(|p| (p.1 - to) / MS);
            assert!(r.seconds.last().unwrap().mbps > 10.0, "{what}");
            assert!(between <= old && shows.is_some_and(|t| t <= new), "{between} old ones, then {shows:?}: {what}");
        }
    };
    // At the same time: a session takes a while to work out.
    std::thread::scope(|s| {
        for case in cases {
            s.spawn(move || run(case));
        }
    });
}

/// Where datagrams stop getting through for good, the video moves to TCP soon, and stays there.
#[test]
fn a_blocked_path_moves_the_video_once() {
    let line = Line { rate: vec![(0, 80_000_000)], rtt: 50 * MS, queue: 6_000_000, loss: 0, blocked: Some((4500 * MS, u64::MAX)) };
    let r = session(line, 16, 40_000_000, 60, Shows::Video, Host::New, true);
    let what = format!("{:?} {:?}", r.log, r.seconds);
    assert!(r.seconds.iter().enumerate().all(|(i, s)| s.udp == (i < 5)) && r.died.is_none(), "{what}");
    let gap = r.pictures.windows(2).map(|p| p[1].1 - p[0].1).max().unwrap();
    assert!((SECOND..1600 * MS).contains(&gap), "{} ms without a picture: {what}", gap / MS);
}

/// What the lines do to a session, as a table (`LINE_FULL=1`: second by second; `LINE_ONLY=Wi-Fi`: one line).
#[test]
#[ignore = "prints a report"]
fn report() {
    let secs = std::env::var("LINE_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    let full = std::env::var("LINE_FULL").is_ok();
    let only = std::env::var("LINE_ONLY").unwrap_or_default();
    let mut runs = Vec::new();
    let hosts = match std::env::var("LINE_HOSTS").as_deref() {
        Ok("old") => vec![Host::OldMac, Host::OldPc],
        _ => vec![Host::New],
    };
    for host in hosts {
        for (shows, udp) in [(Shows::Video, true), (Shows::Text, true), (Shows::Video, false)] {
            for (name, line) in lines().into_iter().filter(|l| l.0.contains(&only)) {
                runs.push((name, host, shows, udp, std::thread::spawn(move || session(line(), secs, 142_000_000, 120, shows, host, udp))));
            }
        }
    }
    for (name, host, shows, udp, run) in runs {
        let r = run.join().unwrap();
        let end = |t: Option<u64>| t.map_or("survives".into(), |t| format!("dead after {:.1} s", t as f64 / 1e6));
        let way = if udp { "" } else { ", TCP only" };
        println!("\n## {name} ({host:?}, {shows:?}{way}): {}; old viewer {}; full bitrate at {:?} ms", end(r.died), end(r.died_old), r.full.map(|t| t / MS));
        r.log.iter().take(12).for_each(|l| println!("   {l}"));
        println!("     s     Mbps  shown  delay  worst    key  worst   Pong  queue");
        for (i, s) in r.seconds.iter().enumerate().filter(|(i, _)| full || [0, 1, 2, 3, 5, 8, 12, 18, 20, 21, 23, 26, 35, 45, 58].contains(i)) {
            println!("{:6} {:8.1} {:6} {:6} {:6} {:6} {:6} {:6} {:6}  {}", i + 1, s.mbps, s.shown, s.delay_ms, s.worst_ms, s.key_ms, s.key_worst_ms, s.pong_ms, s.queue_ms, if s.udp { "UDP" } else { "TCP" });
        }
    }
}

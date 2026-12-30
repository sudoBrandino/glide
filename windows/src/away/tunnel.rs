//! The tunnel between two paired computers (docs/AWAY_PROTOCOL.md §4): one stream of bytes each way
//! over sealed packets, which go through the meeting point's server or directly, whichever works.
//! No sockets, threads or clock: `io` calls it with packets and the time, and sends what `poll` gives.
use super::flow::{Flow, Us, MS};
use super::keys::TunnelKeys;
use super::ranges::RangeSet;
use super::wire::{self, may_send, Frame, PacketKey, MAX_ADDRESSES, MAX_PACKET, MAX_RANGES, ROOM, STREAM_HEADER};
use crate::udp::crypto::Replay;
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;

const SECOND: Us = 1000 * MS;
/// Bytes on their way, and bytes that arrived and weren't read, in each direction.
pub const BUFFER: u64 = 4 << 20;
/// Bytes that wait to be sent for the first time: enough to keep sending, no more, so that a key press never queues behind much.
const MIN_AHEAD: usize = 32 * 1024;
const MAX_GAPS: usize = 64;
/// Pieces of the stream that arrived ahead of a missing one. An honest sender never gets near it.
const MAX_PIECES: usize = 4096;
const ACK_AFTER: Us = 5 * MS;
const SILENCE: Us = 10 * SECOND;
/// A proven path that isn't used answers a ping every 5 s.
const DEAD_STANDBY: Us = 16 * SECOND;
const DEAD_PATH: Us = 2500 * MS;
const ACTIVE_PING: Us = 500 * MS;
const RELAY_PING: Us = 3 * SECOND;
const FIRST_PING: Us = 250 * MS;
const FULL_PING: Us = 250 * MS;
const FULL_PINGS: u8 = 4;
const MAX_FOUND: usize = 4;
/// Addresses taken from the other side over a tunnel's whole life.
const MAX_TOLD: u32 = 64;
const VIDEO_RECENT: Us = SECOND;
const FAREWELLS: u8 = 3;

/// How a packet travels. The local socket follows from the address family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Way {
    Relay,
    Direct(SocketAddr),
}

/// Why a tunnel ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    /// Both sides have sent everything, or one said that it is done.
    Done,
    /// Nothing arrived for 10 s, or there was no way to send for as long.
    Silent,
    /// One side found an error.
    Error,
}

pub struct Setup {
    pub viewer: bool,
    /// What the server said: whether it relays, and how fast (kbit/s, 0 = not said).
    pub relays: bool,
    pub relay_kbps: u32,
}

struct Path {
    id: u32,
    way: Way,
    flow: Flow,
    told: bool,
    /// Pinged since, for the rhythm of §4.3.
    since: Us,
    /// First found or last advertised. Restarting probes doesn't make a stale address new.
    listed: Us,
    /// The last answer to a ping. Other packets don't count: their source can be forged.
    heard: Us,
    /// Full packets pass both ways. Always true for the server.
    proven: bool,
    pings: VecDeque<(u64, Us, bool)>,
    next_ping: Us,
    full_left: u8,
    rtt: Us,
    /// The newest acknowledged packet: its number, and how long its round trip took.
    newest: Option<(u64, Us)>,
}

/// A packet that must arrive, with what it carries.
struct Sent {
    path: u32,
    number: u64,
    at: Us,
    size: usize,
    stream: Option<(u64, u64)>,
    finish: bool,
    addresses: Option<u32>,
}

pub struct Tunnel {
    viewer: bool,
    relays: bool,
    seal: PacketKey,
    open: PacketKey,
    seq: u64,
    paths: Vec<Path>,
    active: Option<u32>,
    path_ids: u32,
    /// The path that the last acknowledgement came by.
    acks_by: u32,
    pongs: VecDeque<(Way, u64)>,

    sent: BTreeMap<u64, Sent>,
    /// Given up on, in case they arrive after all.
    gone: BTreeMap<u64, Sent>,
    loss_timer: Us,
    /// The last time something that must arrive went out, and how often nothing came back since.
    last_sent: Us,
    tries: u32,
    probe: bool,

    out: VecDeque<u8>,
    out_base: u64,
    out_next: u64,
    acked: RangeSet,
    again: RangeSet,
    credit: u64,
    finish: Option<u64>,
    finish_due: bool,
    finish_acked: bool,

    replay: Replay,
    received: RangeSet,
    largest_at: Us,
    to_ack: u32,
    ack_now: bool,
    ack_by: Us,

    inq: VecDeque<u8>,
    in_base: u64,
    pieces: RangeSet,
    told_credit: u64,
    in_finish: Option<u64>,

    mine: Vec<SocketAddr>,
    mine_version: u32,
    mine_due: bool,
    told: u32,
    want_addresses: bool,

    /// Something valid has arrived. Until then the host sends nothing at all.
    awake: bool,
    heard: Us,
    way_seen: Us,
    video: Us,
    over: Option<Over>,
    farewells: u8,
}

/// Unpredictable, so that only who gets a ping can answer it.
fn random_id() -> u64 {
    let mut b = [0; 8];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    u64::from_le_bytes(b)
}

impl Tunnel {
    pub fn new(now: Us, setup: &Setup, keys: &TunnelKeys) -> Tunnel {
        let (seal, open) = if setup.viewer { (&keys.v2h, &keys.h2v) } else { (&keys.h2v, &keys.v2h) };
        let limit = (setup.relay_kbps > 0).then(|| f64::from(setup.relay_kbps) * 1000.0 / 8.0 * 0.95);
        let mut t = Tunnel {
            viewer: setup.viewer,
            relays: setup.relays,
            seal: PacketKey::new(seal),
            open: PacketKey::new(open),
            seq: 0,
            paths: Vec::new(),
            active: None,
            path_ids: 0,
            acks_by: 0,
            pongs: VecDeque::new(),
            sent: BTreeMap::new(),
            gone: BTreeMap::new(),
            loss_timer: Us::MAX,
            last_sent: now,
            tries: 0,
            probe: false,
            out: VecDeque::new(),
            out_base: 0,
            out_next: 0,
            acked: RangeSet::default(),
            again: RangeSet::default(),
            credit: BUFFER,
            finish: None,
            finish_due: false,
            finish_acked: false,
            replay: Replay::default(),
            received: RangeSet::default(),
            largest_at: now,
            to_ack: 0,
            ack_now: false,
            ack_by: Us::MAX,
            inq: VecDeque::new(),
            in_base: 0,
            pieces: RangeSet::default(),
            told_credit: BUFFER,
            in_finish: None,
            mine: Vec::new(),
            mine_version: 0,
            mine_due: false,
            told: 0,
            want_addresses: false,
            awake: false,
            heard: now,
            way_seen: now,
            video: 0,
            over: None,
            farewells: 0,
        };
        t.active = Some(t.add_path(now, Way::Relay, false, limit));
        t
    }

    fn add_path(&mut self, now: Us, way: Way, told: bool, limit: Option<f64>) -> u32 {
        let id = self.path_ids;
        self.path_ids += 1;
        self.paths.push(Path {
            id,
            way,
            flow: Flow::new(now, None, limit),
            told,
            since: now,
            listed: now,
            heard: now,
            proven: way == Way::Relay,
            pings: VecDeque::new(),
            next_ping: now,
            full_left: 0,
            rtt: Us::MAX,
            newest: None,
        });
        id
    }

    // -------------------------------------------------------------- the application's side

    /// Takes bytes to send; returns how many. Less than all when enough are waiting already.
    pub fn write(&mut self, data: &[u8]) -> usize {
        if self.finish.is_some() || self.over.is_some() {
            return data.len(); // nobody will read them
        }
        let window = self.active_path().map_or(0, |p| p.flow.window());
        let waiting = (self.out_end() - self.out_next + self.again.sum()) as usize;
        let room = MIN_AHEAD.max(window / 4).saturating_sub(waiting).min(BUFFER as usize - self.out.len());
        let n = room.min(data.len());
        self.out.extend(&data[..n]);
        n
    }
    /// No more bytes will be written.
    pub fn finish(&mut self) {
        if self.finish.is_none() {
            self.finish = Some(self.out_end());
            self.finish_due = true;
        }
    }
    /// Everything written has arrived, `finish` included.
    pub fn delivered(&self) -> bool {
        self.finish_acked && self.out.is_empty()
    }
    /// Moves up to `max` bytes that arrived to `to`.
    pub fn read(&mut self, to: &mut Vec<u8>, max: usize) -> usize {
        let n = max.min(self.readable());
        to.extend(self.inq.drain(..n));
        self.in_base += n as u64;
        // Tell the other side when it could be waiting for room.
        self.ack_now |= self.awake && self.in_base + BUFFER >= self.told_credit + BUFFER / 4;
        n
    }
    pub fn readable(&self) -> usize {
        match self.pieces.first() {
            Some((from, to)) if from <= self.in_base => (to - self.in_base) as usize,
            _ => 0,
        }
    }
    /// A valid packet has arrived: the other side is there.
    pub fn awake(&self) -> bool {
        self.awake
    }
    /// The other side has written everything, and all of it was read.
    pub fn ended(&self) -> bool {
        self.in_finish == Some(self.in_base)
    }
    pub fn close(&mut self, why: Over) {
        if self.over.is_none() {
            self.over = Some(why);
            self.farewells = if self.awake { FAREWELLS } else { 0 };
        }
    }
    pub fn over(&self) -> Option<Over> {
        self.over
    }

    // -------------------------------------------------------------- paths

    /// True once after the other side was heard, and after a direct path was lost: open the sockets,
    /// find out this computer's addresses and give them to `set_addresses`.
    pub fn wants_addresses(&mut self) -> bool {
        std::mem::take(&mut self.want_addresses)
    }
    /// Where this computer can be reached. Replaces what was said before.
    pub fn set_addresses(&mut self, mut list: Vec<SocketAddr>) {
        list.truncate(MAX_ADDRESSES);
        if !list.is_empty() && list != self.mine {
            self.mine = list;
            self.mine_version += 1;
            self.mine_due = true;
        }
    }
    /// The connection to the server is gone.
    pub fn relay_gone(&mut self) {
        let Some(i) = self.paths.iter().position(|p| p.way == Way::Relay) else { return };
        let relay = self.paths.remove(i).id;
        if self.active == Some(relay) {
            self.active = None;
        }
        self.retry_path(relay);
    }
    /// The address that packets go to when they don't go through the server.
    pub fn direct(&self) -> Option<SocketAddr> {
        match self.active_path()?.way {
            Way::Direct(a) => Some(a),
            Way::Relay => None,
        }
    }
    /// Whether `from` is a path of this tunnel, for datagrams that aren't its own.
    pub fn knows(&self, from: SocketAddr) -> bool {
        self.paths.iter().any(|p| p.way == Way::Direct(from) && p.proven)
    }
    /// A UDP video datagram goes out on the direct path.
    pub fn video_sent(&mut self, now: Us) {
        self.video = now;
    }

    fn path(&mut self, id: u32) -> Option<&mut Path> {
        self.paths.iter_mut().find(|p| p.id == id)
    }
    fn active_path(&self) -> Option<&Path> {
        self.paths.iter().find(|p| Some(p.id) == self.active)
    }
    fn out_end(&self) -> u64 {
        self.out_base + self.out.len() as u64
    }

    fn choose(&mut self) {
        let best = self.paths.iter().filter(|p| p.proven && p.way != Way::Relay).min_by_key(|p| p.rtt);
        let now = self.active_path().filter(|p| p.proven && p.way != Way::Relay);
        // Not back and forth between two that are about as fast.
        let next = match (now, best) {
            (Some(n), Some(b)) if b.rtt + (n.rtt / 5).max(5 * MS) < n.rtt => Some(b),
            (Some(n), _) => Some(n),
            (None, Some(b)) => Some(b),
            (None, None) => self.paths.iter().find(|p| p.way == Way::Relay),
        };
        self.active = next.map(|p| p.id);
    }

    // -------------------------------------------------------------- receiving

    /// A packet has arrived; what it says is only looked at when its tag is right.
    pub fn received(&mut self, now: Us, from: Way, packet: &mut [u8]) {
        let Some(seq) = PacketKey::claimed(packet) else { return };
        if self.over.is_some() || seq == u64::MAX || !self.replay.check(seq) {
            return;
        }
        let Some(plain) = self.open.open(packet) else { return };
        self.replay.update(seq);
        if !self.awake {
            self.awake = true;
            self.want_addresses = true;
        }
        self.heard = now;
        let newest = self.received.newest().next().map_or(0, |r| r.1);
        self.received.add(seq, seq + 1);
        if seq >= newest {
            self.largest_at = now;
        }
        if self.received.len() > MAX_GAPS {
            self.received.drop_first();
        }
        let path = self.path_from(now, from);
        let mut must_ack = false;
        for f in wire::frames(plain) {
            match f {
                Frame::Pad(_) => {}
                Frame::Ping(id) => {
                    let ok = match from {
                        Way::Relay => true,
                        Way::Direct(a) => may_send(&a),
                    };
                    if ok && self.pongs.len() < 16 {
                        self.pongs.push_back((from, id));
                    }
                }
                Frame::Pong(id) => self.pong(now, path, id),
                Frame::Stream { offset, data } => {
                    must_ack = true;
                    if !self.take(offset, data) {
                        return self.close(Over::Error);
                    }
                }
                Frame::Finish(len) => {
                    must_ack = true;
                    let end = self.pieces.newest().next().map_or(0, |r| r.1);
                    if len < end || self.in_finish.is_some_and(|f| f != len) {
                        return self.close(Over::Error);
                    }
                    self.in_finish = Some(len);
                }
                Frame::Ack { largest, delay_us, credit, ranges } => self.acknowledged(now, path, largest, delay_us.into(), credit, &ranges),
                Frame::Addresses(list) => {
                    must_ack = true;
                    list.iter().for_each(|a| self.told(now, *a));
                }
                Frame::Close(0) => self.over = Some(Over::Done),
                Frame::Close(_) => self.over = Some(Over::Error),
            }
        }
        if must_ack {
            self.to_ack += 1;
            self.ack_now |= self.to_ack >= 2 || seq != newest;
            self.ack_by = self.ack_by.min(now + ACK_AFTER);
        }
    }

    /// The path that a valid packet came by; a new one if nobody named the address before.
    fn path_from(&mut self, now: Us, from: Way) -> Option<u32> {
        if let Some(p) = self.paths.iter().find(|p| p.way == from) {
            return Some(p.id);
        }
        let Way::Direct(a) = from else { return None };
        (may_send(&a) && self.make_room(now, false, MAX_FOUND)).then(|| self.add_path(now, from, false, None))
    }

    /// At most `max` direct paths that were told or found. Only one that had its chance makes room.
    fn make_room(&mut self, now: Us, told: bool, max: usize) -> bool {
        let same = |p: &Path| p.told == told && p.way != Way::Relay;
        if self.paths.iter().filter(|p| same(p)).count() < max {
            return true;
        }
        let old = self.paths.iter().position(|p| same(p) && !p.proven && now > p.listed.max(p.heard) + SILENCE);
        old.map(|i| self.paths.remove(i)).is_some()
    }

    fn told(&mut self, now: Us, a: SocketAddr) {
        if !may_send(&a) || self.told == MAX_TOLD {
            return;
        }
        if let Some(p) = self.paths.iter_mut().find(|p| p.way == Way::Direct(a)) {
            p.listed = now;
            // Said again: it may work now.
            if now > p.since + SILENCE {
                (p.since, p.next_ping) = (now, now);
                self.told += 1;
            }
            return;
        }
        if self.make_room(now, true, MAX_ADDRESSES) {
            self.told += 1;
            self.add_path(now, Way::Direct(a), true, None);
        }
    }

    fn pong(&mut self, now: Us, path: Option<u32>, id: u64) {
        let fresh = self.path_ids;
        let Some(p) = path.and_then(|id| self.path(id)) else { return };
        // Lost full probes would stay forever if every subsequent small ping got an answer.
        while p.pings.front().is_some_and(|ping| now.saturating_sub(ping.1) >= DEAD_PATH) {
            p.pings.pop_front();
        }
        let Some(i) = p.pings.iter().position(|x| x.0 == id) else { return };
        let (_, at, full) = p.pings.remove(i).expect("just found");
        let rtt = now.saturating_sub(at).max(1);
        p.heard = now;
        p.rtt = if p.rtt == Us::MAX { rtt } else { (3 * p.rtt + rtt) / 4 };
        if p.way == Way::Relay {
            return;
        }
        if full && !p.proven {
            // A new start for its speed too, and a new id: what was sent on it before doesn't count.
            (p.id, p.proven, p.newest) = (fresh, true, None);
            p.flow = Flow::new(now, Some(rtt), None);
            self.path_ids += 1;
            self.choose();
        } else if !p.proven && p.full_left == 0 && !p.pings.iter().any(|x| x.2) {
            p.full_left = FULL_PINGS;
            p.next_ping = now;
        }
    }

    /// False = the other side breaks the rules.
    fn take(&mut self, offset: u64, data: &[u8]) -> bool {
        let end = offset + data.len() as u64;
        if end > self.in_base + BUFFER || self.in_finish.is_some_and(|f| end > f) {
            return false;
        }
        for (from, to) in self.pieces.missing(offset.max(self.in_base), end) {
            let (at, n) = ((from - self.in_base) as usize, (to - from) as usize);
            let bytes = &data[(from - offset) as usize..][..n];
            if self.inq.len() < at + n {
                self.inq.resize(at + n, 0);
            }
            let (a, b) = self.inq.as_mut_slices();
            let first = a.len().saturating_sub(at).min(n);
            if first > 0 {
                a[at..at + first].copy_from_slice(&bytes[..first]);
            }
            if first < n {
                let start = at + first - a.len();
                b[start..start + n - first].copy_from_slice(&bytes[first..]);
            }
        }
        self.pieces.add(offset, end);
        self.pieces.len() <= MAX_PIECES
    }

    fn acknowledged(&mut self, now: Us, by: Option<u32>, largest: u64, delay: Us, credit: u64, ranges: &[(u32, u32)]) {
        if largest >= self.seq {
            return;
        }
        self.credit = self.credit.max(credit);
        if let Some(by) = by.filter(|b| *b != self.acks_by) {
            self.acks_by = by;
            self.paths.iter_mut().for_each(|p| p.flow.forget_base(now));
        }
        let mut to = largest + 1;
        let mut progress = false;
        for &(skip, count) in ranges {
            let end = to - u64::from(skip);
            to = end - u64::from(count);
            let numbers: Vec<u64> = self.sent.range(to..end).map(|s| *s.0).collect();
            for seq in numbers {
                let s = self.sent.remove(&seq).expect("just listed");
                progress = true;
                let rtt = now.saturating_sub(s.at);
                if let Some(p) = self.paths.iter_mut().find(|p| p.id == s.path) {
                    if p.newest.is_none_or(|n| s.number > n.0) {
                        p.newest = Some((s.number, rtt));
                    }
                    p.flow.arrived(s.number, s.size);
                    if seq == largest {
                        p.flow.measured(now, rtt.saturating_sub(delay));
                    }
                }
                self.confirm(&s);
            }
            let late: Vec<u64> = self.gone.range(to..end).map(|s| *s.0).collect();
            for seq in late {
                let s = self.gone.remove(&seq).expect("just listed");
                if let Some(p) = self.paths.iter_mut().find(|p| p.id == s.path) {
                    p.flow.arrived_after_all(s.number, now.saturating_sub(s.at + p.flow.srtt()));
                }
                self.confirm(&s);
            }
        }
        if progress {
            self.tries = 0;
        }
        self.find_lost(now);
        for p in &mut self.paths {
            if let Some((n, _)) = p.newest {
                p.flow.judge(now, n);
            }
        }
    }

    fn confirm(&mut self, s: &Sent) {
        if let Some((from, to)) = s.stream {
            self.again.remove(from, to);
            self.acked.add(from.max(self.out_base), to);
            if let Some((a, b)) = self.acked.first().filter(|r| r.0 <= self.out_base) {
                debug_assert!(a == self.out_base);
                self.out.drain(..(b - self.out_base) as usize);
                self.out_base = b;
                self.acked.drop_first();
            }
        }
        self.finish_acked |= s.finish;
        if s.addresses == Some(self.mine_version) {
            self.mine_due = false;
        }
    }

    /// What `s` carried has to go out again, as far as it hasn't arrived.
    fn repeat(&mut self, s: &Sent) {
        if let Some((from, to)) = s.stream {
            for (a, b) in self.acked.missing(from.max(self.out_base), to) {
                self.again.add(a, b);
            }
        }
        self.finish_due |= s.finish && !self.finish_acked;
        self.mine_due |= s.addresses == Some(self.mine_version);
    }

    /// A path disappeared. Don't wait for a timeout or another ACK to resend its outstanding data.
    fn retry_path(&mut self, path: u32) {
        let stuck: Vec<u64> = self.sent.iter().filter(|s| s.1.path == path).map(|s| *s.0).collect();
        for seq in stuck {
            let s = self.sent.remove(&seq).expect("just listed");
            if let Some(p) = self.path(path) {
                p.flow.dropped(s.size);
            }
            self.repeat(&s);
        }
        self.tries = 0;
    }

    fn find_lost(&mut self, now: Us) {
        self.loss_timer = Us::MAX;
        let mut lost = Vec::new();
        for (seq, s) in &self.sent {
            let active = Some(s.path) == self.active;
            let due = match self.paths.iter().find(|p| p.id == s.path) {
                None => 0,
                Some(p) => match p.newest {
                    Some((n, rtt)) if n > s.number => {
                        let few = if n >= s.number + 3 { 1 } else { 2 };
                        s.at + rtt + few * p.flow.slack()
                    }
                    // Nothing behind it on a path that isn't used any more.
                    _ if !active => s.at + p.flow.patience(),
                    _ => break,
                },
            };
            if due <= now {
                lost.push(*seq);
            } else {
                self.loss_timer = self.loss_timer.min(due);
                if active {
                    break;
                }
            }
        }
        for seq in lost {
            let s = self.sent.remove(&seq).expect("just listed");
            if let Some(p) = self.paths.iter_mut().find(|p| p.id == s.path) {
                p.flow.lost(s.number, s.size);
            }
            self.repeat(&s);
            self.gone.insert(seq, s);
        }
        while self.gone.len() > 1024 || self.gone.first_key_value().is_some_and(|s| s.1.at + 3 * SECOND < now) {
            self.gone.pop_first();
        }
    }

    // -------------------------------------------------------------- sending

    /// The next packet to send now, and how. Call until it returns None, then again at `wake`.
    pub fn poll(&mut self, now: Us) -> Option<(Way, Vec<u8>)> {
        self.tick(now);
        if self.over.is_some() {
            let way = self.active_path().map(|p| p.way).filter(|_| self.farewells > 0)?;
            self.farewells -= 1;
            return Some((way, self.packet(&[Frame::Close(u8::from(self.over != Some(Over::Done)))])));
        }
        if !self.awake && !self.viewer {
            return None;
        }
        if let Some((way, id)) = self.pongs.pop_front() {
            return Some((way, self.packet(&[Frame::Pong(id)])));
        }
        if let Some(p) = self.ping(now) {
            return Some(p);
        }
        self.data(now)
    }

    fn packet(&mut self, frames: &[Frame]) -> Vec<u8> {
        let mut plain = Vec::with_capacity(64);
        frames.iter().for_each(|f| f.put(&mut plain));
        self.seal_next(&plain)
    }
    fn seal_next(&mut self, plain: &[u8]) -> Vec<u8> {
        self.seq += 1;
        self.seal.seal(self.seq - 1, plain)
    }

    fn tick(&mut self, now: Us) {
        if self.over.is_some() {
            return;
        }
        if self.delivered() && self.ended() {
            return self.close(Over::Done);
        }
        if self.active_path().is_some_and(|p| self.relays || p.way != Way::Relay) {
            self.way_seen = now;
        }
        if now >= self.heard + SILENCE || now >= self.way_seen + SILENCE {
            return self.close(Over::Silent);
        }
        // A direct path that went quiet.
        let quiet = |p: &Path, active| p.proven && p.way != Way::Relay && now >= p.heard + if active { DEAD_PATH } else { DEAD_STANDBY };
        let active = self.active;
        if self.paths.iter().any(|p| quiet(p, Some(p.id) == active)) {
            for p in &mut self.paths {
                if quiet(p, Some(p.id) == active) {
                    p.proven = false;
                    p.full_left = 0;
                    p.pings.clear();
                    self.want_addresses |= Some(p.id) == active;
                }
            }
            self.choose();
            if self.active != active {
                // Look everywhere again; what was on its way there isn't coming.
                for p in self.paths.iter_mut().filter(|p| p.way != Way::Relay) {
                    (p.since, p.next_ping) = (now, now);
                }
                if let Some(id) = active {
                    self.retry_path(id);
                }
            }
        }
        if now >= self.loss_timer {
            self.find_lost(now);
        }
        if now >= self.patience_ends() {
            self.tries += 1;
            self.probe = true;
            let oldest = self.sent.first_key_value().map(|s| (s.1.stream, s.1.finish, s.1.addresses));
            if let Some((stream, finish, addresses)) = oldest {
                self.repeat(&Sent { path: 0, number: 0, at: 0, size: 0, stream, finish, addresses });
            }
            self.last_sent = now;
        }
    }

    /// When something is sent again although nothing came back at all.
    fn patience_ends(&self) -> Us {
        let Some(p) = self.active_path().filter(|_| !self.sent.is_empty()) else { return Us::MAX };
        let once = p.flow.patience();
        self.last_sent + (once << self.tries.min(6)).min(SECOND.max(once))
    }

    fn ping(&mut self, now: Us) -> Option<(Way, Vec<u8>)> {
        let (active, awake, id) = (self.active, self.awake, random_id());
        let p = self.paths.iter_mut().find(|p| now >= p.next_ping)?;
        let full = p.full_left > 0 && !p.proven;
        p.next_ping = now
            + if p.way == Way::Relay {
                if awake { RELAY_PING } else { FIRST_PING }
            } else if full {
                p.full_left -= 1;
                FULL_PING
            } else if p.proven && Some(p.id) == active {
                ACTIVE_PING
            } else {
                match now.saturating_sub(p.since) {
                    t if t < 2 * SECOND => 100 * MS,
                    t if t < SILENCE => 500 * MS,
                    _ => 5 * SECOND,
                }
            };
        if p.way == Way::Relay && awake && Some(p.id) != active {
            return self.ping(now); // it needn't be kept warm while there is a direct path
        }
        if p.pings.len() == 32 {
            p.pings.pop_front();
        }
        p.pings.push_back((id, now, full));
        let way = p.way;
        let mut frames = vec![Frame::Ping(id)];
        if full {
            frames.push(Frame::Pad(ROOM - 10));
        }
        Some((way, self.packet(&frames)))
    }

    fn data(&mut self, now: Us) -> Option<(Way, Vec<u8>)> {
        let at = self.paths.iter().position(|p| Some(p.id) == self.active)?;
        let way = self.paths[at].way;
        let streams = self.relays || way != Way::Relay;
        let ack = self.ack_now || now >= self.ack_by;
        let send = self.has_something(streams) && (self.probe || self.paths[at].flow.wait(now).is_none());
        if !ack && !send {
            return None;
        }
        let mut plain = Vec::with_capacity(ROOM);
        if ack || self.to_ack > 0 {
            self.put_ack(now, &mut plain);
        }
        if send {
            let mut s = Sent { path: self.paths[at].id, number: 0, at: now, size: 0, stream: None, finish: false, addresses: None };
            if self.mine_due {
                self.mine_due = false;
                s.addresses = Some(self.mine_version);
                Frame::Addresses(self.mine.clone()).put(&mut plain);
            }
            if streams {
                s.stream = self.next_piece(ROOM - plain.len());
                if let Some((from, to)) = s.stream {
                    let start = (from - self.out_base) as usize;
                    let (a, b) = self.out.as_slices();
                    let mut piece = Vec::with_capacity((to - from) as usize);
                    let end = start + (to - from) as usize;
                    piece.extend_from_slice(&a[start.min(a.len())..end.min(a.len())]);
                    piece.extend_from_slice(&b[start.saturating_sub(a.len())..end.saturating_sub(a.len())]);
                    Frame::Stream { offset: from, data: &piece }.put(&mut plain);
                }
                let all_out = self.finish == Some(self.out_next) && self.again.first().is_none();
                if self.finish_due && all_out && plain.len() + 9 <= ROOM {
                    self.finish_due = false;
                    s.finish = true;
                    Frame::Finish(self.out_next).put(&mut plain);
                }
            }
            if s.stream.is_some() || s.finish || s.addresses.is_some() {
                let video = now < self.video + VIDEO_RECENT && self.video > 0 && way != Way::Relay;
                let flow = &mut self.paths[at].flow;
                flow.beside_video = video;
                s.size = plain.len() + MAX_PACKET - ROOM;
                s.number = flow.sent(now, s.size);
                self.sent.insert(self.seq, s);
                self.last_sent = now;
                self.probe = false;
            }
        }
        (!plain.is_empty()).then(|| (way, self.seal_next(&plain)))
    }

    fn has_something(&self, streams: bool) -> bool {
        self.mine_due
            || streams
                && (self.again.first().is_some()
                    || self.out_next < self.out_end().min(self.credit)
                    || self.finish_due && self.finish == Some(self.out_next))
    }

    /// The next part of the stream: what was lost first, then new bytes.
    fn next_piece(&mut self, room: usize) -> Option<(u64, u64)> {
        let most = room.checked_sub(STREAM_HEADER).filter(|m| *m > 0)? as u64;
        if let Some((from, to)) = self.again.first() {
            let to = to.min(from + most);
            self.again.remove(from, to);
            return Some((from, to));
        }
        let (from, end) = (self.out_next, self.out_end().min(self.credit));
        self.out_next = end.min(from + most).max(from);
        (from < self.out_next).then_some((from, self.out_next))
    }

    fn put_ack(&mut self, now: Us, plain: &mut Vec<u8>) {
        let mut ranges = Vec::new();
        let mut newest = None;
        let mut above = 0;
        for (from, to) in self.received.newest().take(MAX_RANGES) {
            newest.get_or_insert(to);
            let skip = if ranges.is_empty() { 0 } else { above - to };
            let (Ok(skip), Ok(count)) = (u32::try_from(skip), u32::try_from(to - from)) else { break };
            ranges.push((skip, count));
            above = from;
        }
        let Some(newest) = newest.filter(|_| !ranges.is_empty()) else { return };
        self.told_credit = self.in_base + BUFFER;
        let delay_us = now.saturating_sub(self.largest_at).min(u32::MAX.into()) as u32;
        Frame::Ack { largest: newest - 1, delay_us, credit: self.told_credit, ranges }.put(plain);
        (self.to_ack, self.ack_now, self.ack_by) = (0, false, Us::MAX);
    }

    /// When `poll` may have something again, if nothing arrives and nothing is written before.
    pub fn wake(&mut self, now: Us) -> Us {
        if self.over.is_some() {
            return Us::MAX;
        }
        let mut at = (self.heard + SILENCE).min(self.way_seen + SILENCE);
        if !self.awake && !self.viewer {
            return at;
        }
        at = at.min(self.loss_timer).min(self.patience_ends());
        for p in &self.paths {
            at = at.min(p.next_ping);
            if p.proven && p.way != Way::Relay {
                at = at.min(p.heard + if Some(p.id) == self.active { DEAD_PATH } else { DEAD_STANDBY });
            }
        }
        if let Some(i) = self.paths.iter().position(|p| Some(p.id) == self.active) {
            // A pending ACK can't go anywhere between losing the relay and proving a direct path.
            at = at.min(self.ack_by);
            if self.has_something(self.relays || self.paths[i].way != Way::Relay) {
                at = at.min(self.paths[i].flow.wait(now).unwrap_or(now));
            }
        }
        at
    }
}

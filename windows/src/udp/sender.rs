//! The host's side of one path (docs/PROTOCOL.md §9): probes, address changes, the frames of each
//! epoch with their retransmission, and when to give up. No I/O and no clock: every call takes the
//! time, and the owner sends what `poll` returns and calls it again by `next_wake`.
use super::crypto::{Key, Replay, OVERHEAD};
use super::rate::{Known, Pacer, Rate, Seen};
use super::wire::{Feedback, Fragment, Offer, Payload, FRAGMENT_HEADER, INDEPENDENT, RESYNC, RETRANSMIT};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;

const PROBE_GAP: u64 = 20_000;
const SETUP_PROBES: u32 = 150;
const SETUP_TIMEOUT: u64 = 3_000_000;
const KEEPALIVE: u64 = 1_000_000;
const DEAD: u64 = 3_000_000;
const RETAIN: u64 = 1_000_000;
const RETAIN_BYTES: usize = 32 << 20;
const BACKLOG: u64 = 50_000;
const BACKLOG_BYTES: usize = 2 << 20;
/// What waits for longer than this at a new pace is dropped, µs.
const STALE: f64 = 300_000.0;
const TAIL_MIN: u64 = 20_000;
const TAIL_MAX: u64 = 250_000;
/// While the line stands still: this is how the host learns that it goes on.
const TAIL_STILL: u64 = 100_000;
const CANDIDATE_PROBES: u32 = 50;
const CANDIDATE_GAP: u64 = 250_000;
const NO_RESYNC: u32 = u32::MAX;
const MESSAGE_MAX: usize = 32 << 20;
/// One checkpoint per 10 ms, for about 5 s.
const CHECKPOINT_GAP: u64 = 10_000;
const CHECKPOINTS: usize = 512;
/// What a fragment adds to its bytes.
const COST: usize = OVERHEAD + FRAGMENT_HEADER;
/// So many datagrams, all lost and nothing else heard of, show that a path carries nothing (§9.7). A
/// path nothing is known about yet has no more than 27 under way.
const ALL_LOST: u64 = 20;
/// And nothing for so long, µs, or two round trips. Once a path has carried pictures: four. Wi-Fi, mobile
/// data and VPNs stand still for a good part of a second now and then. That is over sooner than TCP, which
/// stood still as well, is back at speed.
const ALL_LOST_FOR: f64 = 300_000.0;
const ALL_LOST_LATER: f64 = 1_000_000.0;
/// Nothing for so long, µs, and a round trip: the line stood still.
const PAUSE: f64 = 150_000.0;

#[derive(Debug, PartialEq)]
pub enum Event {
    /// The path works: move the frames to it.
    Up,
    /// It failed, or never came up (`setup`): nothing more is sent.
    Failed { why: String, setup: bool },
    /// The encoder's new bitrate.
    Bitrate(u64),
    /// The next frame must be a keyframe. Once, until one is queued.
    Resync,
}

#[derive(Default)]
pub struct Output {
    pub datagrams: Vec<(Vec<u8>, SocketAddr)>,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Probing,
    /// It works; no epoch yet.
    Up,
    Streaming(u16),
    Dead,
}

struct Message {
    seq: u32,
    data: Vec<u8>,
    flags: u8,
    count: u16,
    /// The first fragment that never left.
    next: u16,
    last_sent: u64,
    /// When the last fragment left first.
    done: Option<u64>,
    resent: HashMap<u16, u64>,
    queued: HashSet<u16>,
}

impl Message {
    fn left(&self) -> bool {
        self.next >= self.count
    }
}

#[derive(Default)]
pub struct Stats {
    pub datagrams: u64,
    pub bytes: u64,
    pub resent: u64,
    pub tail_probes: u64,
    pub feedbacks: u64,
    pub nacks: u64,
    pub resyncs: u64,
    pub moves: u64,
    pub dropped: u64,
    /// How often the line stood still, and the longest time, µs.
    pub stills: u64,
    pub longest_still: u64,
}

/// A datagram that left and that no report has passed yet.
struct Left {
    bytes: u32,
    at: u64,
    /// A fragment for the first time: the viewer reports it soon, so its report times the round trip.
    fresh: bool,
}

struct Tail {
    seq: u32,
    due: u64,
    gap: u64,
}

struct Candidate {
    at: SocketAddr,
    /// Probes sent there since it became the candidate.
    probes: BTreeSet<u64>,
    last_rx: u64,
}

pub struct Sender {
    tx: Key,
    rx: Key,
    replay: Replay,
    /// Fragment bytes per datagram.
    size: usize,
    seq: u64,
    phase: Phase,
    /// The TCP peer at the answered port, then an address that answered a probe sent to it. A
    /// datagram can be captured and replayed from elsewhere, so it proves nothing about its source.
    to: SocketAddr,
    candidate: Option<Candidate>,
    /// Across all candidates, until one is validated or all are silent.
    candidate_probes: u32,
    candidate_probed: Option<u64>,
    srtt: Option<f64>,
    pub rate: Rate,
    pacer: Pacer,
    started: u64,
    next_probe: u64,
    setup_probes: u32,
    probed: Option<u64>,
    /// Probes without an answer: when and where they went.
    probes: BTreeMap<u64, (u64, SocketAddr)>,
    acked: bool,
    last_rx: Option<u64>,
    messages: VecDeque<Message>,
    next_msg: u32,
    resend: VecDeque<(u32, u16)>,
    /// Bytes waiting for the pacer.
    pending: usize,
    last_feedback: Option<u64>,
    last_resync: Option<u32>,
    resync_asked: bool,
    tail: Option<Tail>,
    checkpoints: VecDeque<(u64, u64)>,
    /// What is under way, the newest last (`seq - 1`), and its bytes.
    under_way: VecDeque<Left>,
    under_way_bytes: u64,
    /// The newest that the viewer has, and how many it had then (it wraps).
    highest: Option<(u64, u32)>,
    /// The viewer had a part of a picture.
    carried: bool,
    /// The line stands still, with a good number of datagrams under way: nothing new is made for it.
    still: bool,
    /// When something last passed, or began to be under way after everything had.
    passed_at: u64,
    /// What was under way was given up without word of it.
    unheard: bool,
    /// From when on what is under way now is waited for.
    patient_from: u64,
    /// The same count as the viewer's `rx_bytes`, which wraps.
    arrived: u64,
    now: u64,
    outbox: Vec<(Vec<u8>, SocketAddr)>,
    events: Vec<Event>,
    pub stats: Stats,
}

/// Windows and Linux report IPv6 sources with a flow label or scope the TCP peer's address may not have.
fn same(a: SocketAddr, b: SocketAddr) -> bool {
    a.ip() == b.ip() && a.port() == b.port()
}

impl Sender {
    /// Starts probing `to`, the TCP peer at the answered port.
    pub fn new(offer: &Offer, to: SocketAddr, ceiling: u64, now: u64) -> Self {
        Self {
            tx: Key::new(&offer.h2c, offer.conn_id),
            rx: Key::new(&offer.c2h, offer.conn_id),
            replay: Replay::default(),
            size: usize::from(offer.max_datagram) - COST,
            seq: 0,
            phase: Phase::Probing,
            to,
            candidate: None,
            candidate_probes: 0,
            candidate_probed: None,
            srtt: None,
            rate: Rate::udp(ceiling, None),
            pacer: Pacer::new(Pacer::pace(ceiling)),
            started: now,
            next_probe: 1,
            setup_probes: 0,
            probed: None,
            probes: BTreeMap::new(),
            acked: false,
            last_rx: None,
            messages: VecDeque::new(),
            next_msg: 0,
            resend: VecDeque::new(),
            pending: 0,
            last_feedback: None,
            last_resync: None,
            resync_asked: false,
            tail: None,
            checkpoints: VecDeque::with_capacity(CHECKPOINTS),
            under_way: VecDeque::new(),
            under_way_bytes: 0,
            highest: None,
            carried: false,
            still: false,
            passed_at: now,
            unheard: false,
            patient_from: now,
            arrived: 0,
            now,
            outbox: Vec::new(),
            events: Vec::new(),
            stats: Stats::default(),
        }
    }

    #[cfg(test)]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn destination(&self) -> SocketAddr {
        self.to
    }

    pub fn srtt_ms(&self) -> Option<f64> {
        self.srtt.map(|s| s / 1000.0)
    }

    fn streaming(&self) -> bool {
        matches!(self.phase, Phase::Streaming(_))
    }

    /// `VideoPath(1, epoch, 0)` goes out now: frames are numbered from 0 again, and what is left of
    /// the last epoch is dropped. False = the path isn't up.
    pub fn begin(&mut self, epoch: u16) -> bool {
        if matches!(self.phase, Phase::Probing | Phase::Dead) {
            return false;
        }
        self.clear();
        self.phase = Phase::Streaming(epoch);
        true
    }

    /// Nothing more is sent.
    pub fn close(&mut self) {
        self.clear();
        self.phase = Phase::Dead;
    }

    fn clear(&mut self) {
        self.messages.clear();
        self.resend.clear();
        self.pending = 0;
        self.next_msg = 0;
        self.last_resync = None;
        self.resync_asked = false;
        self.tail = None;
        self.still = false; // the first frame of an epoch goes out in any case
    }

    /// Queues one `VideoFrame`, as TCP would carry it. False = not streaming, or the epoch is used up.
    pub fn enqueue(&mut self, frame: Vec<u8>, keyframe: bool, independent: bool) -> bool {
        if !self.streaming() || frame.is_empty() || frame.len() > MESSAGE_MAX || self.next_msg == u32::MAX {
            return false;
        }
        let Ok(count) = u16::try_from(frame.len().div_ceil(self.size)) else {
            return false;
        };
        let seq = self.next_msg;
        self.next_msg += 1;
        if keyframe {
            self.last_resync = Some(seq);
            self.resync_asked = false;
        }
        self.pending += frame.len() + usize::from(count) * COST;
        let flags = if keyframe { RESYNC } else { 0 } | if independent { INDEPENDENT } else { 0 };
        self.messages.push_back(Message {
            seq,
            data: frame,
            flags,
            count,
            next: 0,
            last_sent: 0,
            done: None,
            resent: HashMap::new(),
            queued: HashSet::new(),
        });
        true
    }

    /// So much waits, or nothing gets through, that encoding another frame only adds delay (§9.8).
    pub fn backed_up(&self) -> bool {
        let paced = (self.pacer.rate as f64 / 8.0 * BACKLOG as f64 / 1e6) as usize;
        self.still || self.pending > paced.min(BACKLOG_BYTES)
    }

    /// A keyframe hasn't left completely: it answers a request for one.
    pub fn keyframe_unsent(&self) -> bool {
        self.messages.iter().any(|m| m.flags & RESYNC != 0 && !m.left())
    }

    /// Before the first epoch. `known`: what the line did so far, on TCP or another path.
    pub fn start_rate(&mut self, ceiling: u64, known: Option<Known>) {
        self.rate = Rate::udp(ceiling, known);
        if let Some(srtt) = self.srtt {
            self.rate.round_trip(srtt as u64);
        }
        self.pacer.rate = self.rate.pace();
    }

    /// The viewer's settings or the picture changed. Returns the bitrate to use.
    pub fn set_ceiling(&mut self, ceiling: u64) -> u64 {
        self.rate.set_ceiling(ceiling);
        self.pacer.rate = self.rate.pace();
        self.rate.bitrate()
    }

    fn find(&self, seq: u32) -> Option<usize> {
        let i = seq.checked_sub(self.messages.front()?.seq)? as usize;
        (i < self.messages.len()).then_some(i)
    }

    fn cost(&self, m: usize, fragment: u16) -> usize {
        self.size.min(self.messages[m].data.len() - usize::from(fragment) * self.size) + COST
    }

    fn ask_resync(&mut self) {
        if !self.resync_asked {
            self.resync_asked = true;
            self.stats.resyncs += 1;
            self.events.push(Event::Resync);
        }
    }

    fn fail(&mut self, why: String, setup: bool) {
        if self.phase != Phase::Dead {
            self.close();
            self.events.push(Event::Failed { why, setup });
        }
    }

    // ---------------------------------------------------------------- receiving

    /// One datagram from the socket. False = it isn't authentic: nothing changed.
    pub fn receive(&mut self, buf: &mut [u8], from: SocketAddr, now: u64) -> bool {
        let seq = buf.get(5..13).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
        let (Some(seq), true) = (seq, self.phase != Phase::Dead) else {
            self.stats.dropped += 1;
            return false;
        };
        let Ok(plain) = self.rx.open(buf, &mut self.replay) else {
            self.stats.dropped += 1;
            return false;
        };
        let payload = Payload::decode(plain, self.size, false);
        self.now = now;
        self.last_rx = Some(now);
        let known = same(from, self.to);
        if !known {
            self.heard_from(from, now);
        }
        let Some(payload) = payload else {
            self.stats.dropped += 1;
            return true;
        };
        // Only an answer from where the probe went, with what it carried, proves that the viewer is there.
        let mut acked = None;
        if let Payload::Probe { ack: true, id, sent } = payload {
            let fresh = known || self.candidate.as_ref().is_some_and(|c| c.probes.contains(&id));
            if fresh && self.probes.get(&id).is_some_and(|&(at, to)| at == sent && same(to, from)) {
                self.probes.remove(&id);
                acked = Some(sent);
            }
        }
        if !known {
            if acked.is_none() {
                return true;
            }
            self.to = from;
            self.candidate = None;
            self.candidate_probes = 0;
            self.candidate_probed = None;
            self.stats.moves += 1;
        }
        match payload {
            Payload::Probe { ack: false, id, sent } => {
                if let Some(d) = self.seal(&Payload::Probe { ack: true, id, sent }) {
                    self.outbox.push((d, from));
                }
            }
            Payload::Probe { ack: true, .. } => {
                if let Some(sent) = acked {
                    let sample = now.saturating_sub(sent) as f64;
                    self.srtt = Some(self.srtt.map_or(sample, |s| 0.875 * s + 0.125 * sample));
                    self.acked = true;
                }
            }
            Payload::Feedback(f) => self.feedback(&f, seq, now),
            Payload::Fragment(_) => self.stats.dropped += 1,
        }
        true
    }

    /// An authentic datagram from another address: a candidate until it answers a probe.
    fn heard_from(&mut self, from: SocketAddr, now: u64) {
        // The probes' number and spacing are shared by all candidates; only silence starts them anew.
        let silent = self.candidate.as_ref().is_none_or(|c| now >= c.last_rx + DEAD);
        if silent {
            self.candidate_probes = 0;
            self.candidate_probed = None;
        }
        match &mut self.candidate {
            Some(c) if !silent && same(c.at, from) => c.last_rx = now,
            c => *c = Some(Candidate { at: from, probes: BTreeSet::new(), last_rx: now }),
        }
    }

    fn feedback(&mut self, f: &Feedback, seq: u64, now: u64) {
        // Only a newer one of this epoch, about what was really sent.
        if self.phase != Phase::Streaming(f.epoch)
            || self.last_feedback.is_some_and(|s| seq <= s)
            || f.highest >= self.seq
            || f.next > self.next_msg
            || (f.resync_after != NO_RESYNC && f.resync_after >= self.next_msg)
        {
            return;
        }
        self.last_feedback = Some(seq);
        self.stats.feedbacks += 1;
        let srtt = self.srtt.unwrap_or(0.0);
        let (passed, rtt) = self.pass(f.highest, f.packets, now);
        // One that comes late, through a long queue, still comes.
        let patience = if self.carried { (4.0 * srtt).max(ALL_LOST_LATER) } else { (2.0 * srtt).max(ALL_LOST_FOR) } as u64;
        let settled = now.checked_sub(patience).filter(|&t| self.passed_at <= t).and_then(|t| self.sent_by(t));
        if settled.is_some_and(|s| s >= f.highest + ALL_LOST) {
            return self.fail(format!("the viewer reports that none of the last {ALL_LOST} datagrams arrived"), false);
        }
        let held = self.messages.len();
        while self.messages.front().is_some_and(|m| m.seq < f.next) {
            self.messages.pop_front();
        }
        if self.messages.len() != held {
            self.recount();
        }
        self.arrived += u64::from(f.bytes.wrapping_sub(self.arrived as u32));
        let seen = Seen { sent: self.stats.bytes, passed, arrived: self.arrived, rtt, delay: f.delay, datagrams: Some((f.highest, f.packets)) };
        self.news(|r| r.seen(now, seen));
        if f.resync_after != NO_RESYNC && self.last_resync.is_none_or(|s| s <= f.resync_after) {
            self.ask_resync();
        }
        self.stats.nacks += f.nacks.len() as u64;
        let gap = srtt.max(2_000.0) as u64;
        for &(seq, first, count) in &f.nacks {
            let Some(i) = self.find(seq) else { continue };
            let end = first.saturating_add(count).min(self.messages[i].next); // not beyond what was sent
            for k in first..end {
                let m = &mut self.messages[i];
                if m.resent.get(&k).is_some_and(|&t| now < t + gap) || !m.queued.insert(k) {
                    continue;
                }
                self.resend.push_back((seq, k));
                self.pending += self.cost(i, k);
            }
        }
    }

    /// The viewer has datagram `highest`, and `packets` in all. Returns the bytes sent up to it, and how
    /// long it took.
    fn pass(&mut self, highest: u64, packets: u32, now: u64) -> (u64, Option<u64>) {
        let first = self.seq - self.under_way.len() as u64;
        let mut rtt = None;
        // Also one that was given up.
        if self.highest.is_none_or(|h| highest > h.0) {
            let quiet = now.saturating_sub(self.passed_at);
            let missing = self.highest.map_or(0, |(h, p)| (highest - h).saturating_sub(packets.wrapping_sub(p).into()));
            self.highest = Some((highest, packets));
            // A pause that lost what was sent in it, instead of holding it back.
            if missing >= ALL_LOST && quiet as f64 >= self.srtt.unwrap_or(0.0) + PAUSE {
                self.rate.resumed();
                if self.still {
                    self.forget();
                }
            }
            if self.still {
                self.stats.stills += 1;
                self.stats.longest_still = self.stats.longest_still.max(quiet);
            }
            (self.passed_at, self.patient_from, self.unheard, self.still) = (now, now, false, false);
        }
        for _ in first..=highest {
            let Some(l) = self.under_way.pop_front() else { break };
            self.under_way_bytes -= u64::from(l.bytes);
            rtt = l.fresh.then(|| now.saturating_sub(l.at));
        }
        self.carried |= rtt.is_some();
        (self.stats.bytes - self.under_way_bytes, rtt)
    }

    /// Something about the line may change the bitrate and the pace.
    fn news(&mut self, f: impl FnOnce(&mut Rate) -> bool) {
        let before = self.rate.bitrate();
        if f(&mut self.rate) {
            self.events.push(Event::Bitrate(self.rate.bitrate()));
        }
        self.pacer.rate = self.rate.pace();
        if self.rate.bitrate() < before && self.pending as f64 * 8e6 / self.pacer.rate as f64 > STALE {
            self.drop_unsent();
        }
    }

    /// The line became much slower, or stands still, and what waits was made before. Nobody has seen
    /// any of it: a new keyframe is there sooner.
    fn drop_unsent(&mut self) {
        let from = self.messages.partition_point(|m| m.next > 0);
        let Some(first) = self.messages.get(from) else { return };
        self.next_msg = first.seq;
        self.messages.truncate(from);
        self.last_resync = self.last_resync.filter(|&s| s < self.next_msg);
        self.recount();
        self.resync_asked = false;
        self.ask_resync();
    }

    /// A new keyframe instead of repairing pictures from before a pause.
    fn forget(&mut self) {
        if !self.messages.is_empty() {
            self.messages.clear();
            self.last_resync = None;
            self.recount();
            self.ask_resync();
        }
    }

    /// The last datagram sent at or before `t`, or a few before it.
    fn sent_by(&self, t: u64) -> Option<u64> {
        self.checkpoints.iter().rev().find(|c| c.0 <= t).map(|c| c.1)
    }

    /// Messages were dropped: forgets their retransmissions and counts what waits again.
    fn recount(&mut self) {
        let mut resend = std::mem::take(&mut self.resend);
        resend.retain(|r| self.find(r.0).is_some());
        self.pending = self
            .messages
            .iter()
            .filter(|m| !m.left())
            .map(|m| m.data.len() - usize::from(m.next) * self.size + usize::from(m.count - m.next) * COST)
            .sum();
        self.pending += resend.iter().map(|r| self.cost(self.find(r.0).unwrap(), r.1)).sum::<usize>();
        self.resend = resend;
    }

    // ---------------------------------------------------------------- sending

    fn seal(&mut self, p: &Payload) -> Option<Vec<u8>> {
        let fresh = matches!(p, Payload::Fragment(f) if f.flags & RETRANSMIT == 0);
        if self.phase == Phase::Dead {
            return None;
        }
        if self.seq == u64::MAX {
            self.fail("the packet numbers are used up".into(), false);
            return None;
        }
        let d = self.tx.seal(self.seq, &p.encode());
        if self.checkpoints.back().is_none_or(|c| self.now >= c.0 + CHECKPOINT_GAP) {
            if self.checkpoints.len() == CHECKPOINTS {
                self.checkpoints.pop_front();
            }
            self.checkpoints.push_back((self.now, self.seq));
        }
        self.seq += 1;
        self.stats.datagrams += 1;
        self.stats.bytes += d.len() as u64;
        if self.under_way.is_empty() && !self.unheard {
            self.passed_at = self.now;
        }
        if self.under_way.is_empty() {
            self.patient_from = self.now;
        }
        self.under_way.push_back(Left { bytes: d.len() as u32, at: self.now, fresh });
        self.under_way_bytes += d.len() as u64;
        Some(d)
    }

    fn probe(&mut self, to: SocketAddr) -> Option<u64> {
        let id = self.next_probe;
        self.next_probe += 1;
        let d = self.seal(&Payload::Probe { ack: false, id, sent: self.now })?;
        self.probes.insert(id, (self.now, to));
        if self.probes.len() > 256 {
            let oldest = self.probes.pop_first();
            if let (Some((id, _)), Some(c)) = (oldest, &mut self.candidate) {
                c.probes.remove(&id);
            }
        }
        self.outbox.push((d, to));
        Some(id)
    }

    fn candidate_gap(&self) -> u64 {
        if self.candidate_probes < CANDIDATE_PROBES {
            PROBE_GAP
        } else {
            CANDIDATE_GAP
        }
    }

    /// Runs the timers and lets out what the pacer allows, retransmissions first.
    pub fn poll(&mut self, now: u64) -> Output {
        self.now = now;
        let due = |last: Option<u64>, gap: u64| last.is_none_or(|t| now >= t + gap);
        match self.phase {
            Phase::Dead => {}
            Phase::Probing if self.acked => {
                self.phase = Phase::Up;
                self.events.push(Event::Up);
            }
            Phase::Probing if now >= self.started + SETUP_TIMEOUT => {
                let n = self.setup_probes;
                let why = if self.last_rx.is_some() {
                    format!("the viewer's datagrams arrive, but none of {n} probes was answered")
                } else {
                    format!("nothing came back from the viewer for {n} probes")
                };
                self.fail(why, true);
            }
            Phase::Probing => {
                if self.setup_probes < SETUP_PROBES && due(self.probed, PROBE_GAP) {
                    self.setup_probes += 1;
                    self.probed = Some(now);
                    self.probe(self.to);
                }
            }
            Phase::Up | Phase::Streaming(_) => {
                if let Some(t) = self.last_rx.filter(|t| now >= t + DEAD) {
                    self.fail(format!("nothing from the viewer for {} ms", (now - t) / 1000), false);
                } else if due(self.probed, KEEPALIVE) {
                    self.probed = Some(now);
                    self.probe(self.to);
                }
            }
        }
        if self.candidate.as_ref().is_some_and(|c| now >= c.last_rx + DEAD) {
            self.candidate = None;
        }
        if self.phase != Phase::Dead && due(self.candidate_probed, self.candidate_gap()) {
            if let Some(at) = self.candidate.as_ref().map(|c| c.at) {
                self.candidate_probes += 1;
                self.candidate_probed = Some(now);
                let id = self.probe(at);
                if let (Some(c), Some(id)) = (&mut self.candidate, id) {
                    c.probes.insert(id);
                }
            }
        }
        if self.streaming() {
            self.check(now);
        }
        let mut out = Output::default();
        if let Phase::Streaming(epoch) = self.phase {
            self.release(epoch, now, &mut out);
        }
        out.datagrams.append(&mut self.outbox);
        out.events = std::mem::take(&mut self.events);
        out
    }

    fn check(&mut self, now: u64) {
        // No word of what is under way: the viewer hears nothing, or can't say so.
        if !self.under_way.is_empty() && now >= self.patient_from + self.rate.patience() {
            self.unheard = true;
            if self.under_way.len() as u64 >= ALL_LOST {
                // The newest picture then, not all that were made in between.
                self.still = true;
                self.drop_unsent();
            }
            let bytes = std::mem::take(&mut self.under_way_bytes);
            self.under_way.clear();
            self.news(|r| {
                let before = r.bitrate();
                r.stalled(now, bytes);
                r.bitrate() != before
            });
        }
        if self.rate.lossy_at_floor() {
            let floor = self.rate.floor() as f64 / 1e6;
            return self.fail(format!("over 20% loss for 2 s at the lowest bitrate ({floor:.0} Mbps)"), false);
        }
        // Frames are kept for a second, or 32 MiB of them. One dropped without word from the viewer
        // makes the next frame a keyframe, unless one was already queued after it.
        let mut bytes: usize = self.messages.iter().map(|m| m.data.len()).sum();
        let held = self.messages.len();
        while self.messages.front().is_some_and(|m| bytes > RETAIN_BYTES || m.done.is_some_and(|t| now >= t + RETAIN)) {
            let m = self.messages.pop_front().unwrap();
            bytes -= m.data.len();
            if m.flags & INDEPENDENT == 0 && self.last_resync.is_none_or(|s| s <= m.seq) {
                self.ask_resync();
            }
        }
        if self.messages.len() != held {
            self.recount();
        }
        // The newest frame's last fragment again, while nothing says that it arrived.
        let Some(i) = self.messages.len().checked_sub(1).filter(|&i| self.messages[i].left()) else {
            return;
        };
        let srtt = self.srtt.unwrap_or(0.0);
        let (m, k) = (&self.messages[i], self.messages[i].count - 1);
        let gap = (2.0 * srtt) as u64;
        let first = gap.max(TAIL_MIN);
        let mut tail = self.tail.take().filter(|t| t.seq == m.seq).unwrap_or(Tail { seq: m.seq, due: m.last_sent + first, gap: first });
        // Like a NACK, never within a round trip of the last time.
        let again = m.resent.get(&k).map_or(0, |t| t + srtt.max(2_000.0) as u64);
        if now >= tail.due && now < again {
            tail.due = again;
        }
        if now >= tail.due && self.messages[i].queued.insert(k) {
            self.resend.push_back((tail.seq, k));
            self.pending += self.cost(i, k);
            self.stats.tail_probes += 1;
            tail.gap = (tail.gap * 2).min(if self.still { TAIL_STILL } else { TAIL_MAX });
            tail.due = now + tail.gap;
        }
        self.tail = Some(tail);
    }

    fn release(&mut self, epoch: u16, now: u64, out: &mut Output) {
        self.pacer.refill(now);
        while self.pacer.may_release() && self.under_way_bytes < self.rate.window() {
            let (i, k, again) = match self.resend.pop_front() {
                Some((seq, k)) => match self.find(seq) {
                    Some(i) => (i, k, true),
                    None => continue,
                },
                None => {
                    // Frames leave in order.
                    let i = self.messages.partition_point(Message::left);
                    match self.messages.get(i) {
                        Some(m) => (i, m.next, false),
                        None => break,
                    }
                }
            };
            self.pending = self.pending.saturating_sub(self.cost(i, k));
            let m = &mut self.messages[i];
            if again {
                m.queued.remove(&k);
                m.resent.insert(k, now);
            } else {
                m.next += 1;
            }
            m.last_sent = now;
            if !again && m.left() {
                m.done = Some(now);
            }
            let data = std::mem::take(&mut m.data);
            let at = usize::from(k) * self.size;
            let fragment = Fragment {
                flags: m.flags | if again { RETRANSMIT } else { 0 },
                epoch,
                seq: m.seq,
                len: data.len(),
                index: k,
                count: m.count,
                sent: now as u32,
                data: &data[at..data.len().min(at + self.size)],
            };
            let sealed = self.seal(&Payload::Fragment(fragment));
            let Some(d) = sealed else { return };
            self.messages[i].data = data;
            self.pacer.spend(d.len());
            self.stats.resent += u64::from(again);
            out.datagrams.push((d, self.to));
        }
    }

    /// When `poll` has something to do.
    pub fn next_wake(&self, now: u64) -> u64 {
        let mut t = now + 250_000;
        let mut by = |at: u64| t = t.min(at);
        match self.phase {
            Phase::Dead => return t,
            Phase::Probing => {
                by(self.started + SETUP_TIMEOUT);
                if self.setup_probes < SETUP_PROBES {
                    by(self.probed.map_or(now, |p| p + PROBE_GAP));
                }
            }
            Phase::Up | Phase::Streaming(_) => {
                by(self.probed.map_or(now, |p| p + KEEPALIVE));
                by(now + 50_000);
                if let Some(rx) = self.last_rx {
                    by(rx + DEAD);
                }
            }
        }
        if let Some(c) = &self.candidate {
            by(self.candidate_probed.map_or(now, |p| p + self.candidate_gap()));
            by(c.last_rx + DEAD);
        }
        if self.streaming() {
            if self.under_way_bytes >= self.rate.window() {
                by(self.patient_from + self.rate.patience()); // or the next report
            } else if self.pending > 0 {
                by(now + self.pacer.wait().max(500));
            }
            // Not while the last fragment waits for the pacer.
            if let Some(m) = self.messages.back().filter(|m| m.left() && !m.queued.contains(&(m.count - 1))) {
                let first = m.last_sent + ((2.0 * self.srtt.unwrap_or(0.0)) as u64).max(TAIL_MIN);
                by(self.tail.as_ref().filter(|x| x.seq == m.seq).map_or(first, |x| x.due));
            }
        }
        t.max(now + 200)
    }

    #[cfg(test)]
    pub(super) fn jump(&mut self, seq: u64, msg: u32) {
        (self.seq, self.next_msg) = (seq, msg);
    }
}

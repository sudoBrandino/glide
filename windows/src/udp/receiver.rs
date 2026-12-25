use super::crypto::{Key, OpenError, Replay, OVERHEAD};
use super::stream::Stream;
use super::wire::{Feedback, Fragment, Offer, Payload, VideoPath, FRAGMENT_HEADER};
use crate::cloud::perms::PlainFilter;
use crate::protocol::HostMsg;
use std::collections::VecDeque;

const EARLY_BYTES: usize = 4 << 20;
const SECOND: u64 = 1_000_000;
// How long expiry may wait for a socket backlog to be read. Reading 64 datagrams takes well
// under a millisecond, so only a worker that can't keep up with the stream reaches it.
const BACKLOG_GRACE: u64 = 20_000;

#[derive(Default)]
struct Delay {
    // Monotone deque. A newer, lower value makes any larger older one irrelevant.
    minima: VecDeque<(u64, u32)>,
    interval: Option<u32>,
}

impl Delay {
    fn add(&mut self, now: u64, sent: u32) {
        let d = (now as u32).wrapping_sub(sent);
        // Serial differences work even when the clocks' offset straddles zero.
        let lower = |old: u32| d.wrapping_sub(old) as i32 <= 0;
        if self.interval.is_none_or(lower) {
            self.interval = Some(d);
        }
        while self.minima.back().is_some_and(|&(_, old)| lower(old)) {
            self.minima.pop_back();
        }
        self.minima.push_back((now, d));
        self.prune(now);
    }

    fn prune(&mut self, now: u64) {
        while self.minima.front().is_some_and(|&(t, _)| now.saturating_sub(t) > 2 * SECOND) {
            self.minima.pop_front();
        }
    }

    fn report(&mut self, now: u64) -> u32 {
        self.prune(now);
        self.interval.take().zip(self.minima.front()).map_or(0, |(d, &(_, base))| (d.wrapping_sub(base) as i32).max(0) as u32)
    }
}

pub(super) enum Event {
    Send(Vec<u8>),
    Video(HostMsg),
    Path(bool),
    Loss { abandoned: u64, resyncs: u64 },
    Close { epoch: u16, reason: u8 },
}

pub(super) struct Receiver {
    rx: Key,
    tx: Key,
    tx_seq: u64,
    replay: Replay,
    max: usize,
    pub drops: u64,
    packets: u32,
    bytes: u32,
    last_rx: u64,
    delay: Delay,
    pub last_epoch: u16,
    epoch: u16,
    active: bool,
    // After local failure stay silent until the host confirms TCP (§9.7).
    failed: bool,
    stream: Stream,
    early: VecDeque<(u64, Vec<u8>)>,
    early_bytes: usize,
    feedback_at: u64,
    dirty: bool,
    reported_resync: Option<u32>,
    probe_at: u64,
    setup_left: u8,
    probe_id: u64,
    pending: VecDeque<(u64, u64)>,
    srtt: Option<u64>,
    // When the worker first ticked with datagrams still queued in the socket.
    backlog_since: Option<u64>,
    pub events: Vec<Event>,
}

impl Receiver {
    pub fn new(o: &Offer, filter: Option<PlainFilter>, last_epoch: u16, now: u64) -> Self {
        let mut stream = Stream::default();
        stream.filter = filter;
        Self {
            rx: Key::new(&o.h2c, o.conn_id),
            tx: Key::new(&o.c2h, o.conn_id),
            tx_seq: 0,
            replay: Replay::default(),
            max: o.max_datagram as usize,
            drops: 0,
            packets: 0,
            bytes: 0,
            last_rx: now,
            last_epoch,
            delay: Delay::default(),
            epoch: 0,
            active: false,
            failed: false,
            stream,
            early: VecDeque::new(),
            early_bytes: 0,
            feedback_at: now,
            dirty: false,
            reported_resync: None,
            probe_at: 0,
            setup_left: 150,
            probe_id: 0,
            pending: VecDeque::new(),
            srtt: None,
            backlog_since: None,
            events: Vec::new(),
        }
    }

    fn size(&self) -> usize {
        self.max - OVERHEAD - FRAGMENT_HEADER
    }

    fn send(&mut self, p: Payload) {
        let Some(next) = self.tx_seq.checked_add(1) else { return };
        self.events.push(Event::Send(self.tx.seal(self.tx_seq, &p.encode())));
        self.tx_seq = next;
    }

    fn forget_old(&mut self, now: u64) {
        while self.early.front().is_some_and(|(t, _)| now.saturating_sub(*t) >= SECOND) {
            self.early_bytes -= self.early.pop_front().unwrap().1.len();
        }
    }

    // TCP VideoConfig is a barrier: no frame from this epoch may follow it.
    pub fn config(&mut self) {
        self.report_loss();
        self.active = false;
        let filter = self.stream.filter.take();
        self.stream = Stream::default();
        self.stream.filter = filter;
        self.dirty = false;
        self.reported_resync = None;
    }

    /// True ends the worker and releases the path's socket and keys.
    pub fn path(&mut self, path: VideoPath, now: u64) -> bool {
        // After `UdpClose`, any `VideoPath(0)` ends the path: the host's own fallback for another
        // epoch may have crossed the close (§9.7).
        let crossed = !path.udp && path.first_seq == 0 && self.failed;
        if !crossed
            && (path.first_seq != 0
                || (path.udp && (path.epoch <= self.last_epoch || self.active))
                || (!path.udp && path.epoch != self.epoch))
        {
            self.fail(3);
            return false;
        }
        if !path.udp {
            if !self.failed {
                self.events.push(Event::Path(false));
            }
            self.failed = true;
            return true;
        }
        if self.failed {
            return false;
        }
        if self.epoch == 0 {
            self.events.push(Event::Path(true));
            self.probe_at = now + SECOND;
        }
        self.epoch = path.epoch;
        self.last_epoch = path.epoch;
        self.active = true;
        self.forget_old(now);
        for _ in 0..self.early.len() {
            let (t, buf) = self.early.pop_front().unwrap();
            if let Some(Payload::Fragment(f)) = Payload::decode(&buf, self.size(), true) {
                if f.epoch > self.epoch {
                    self.early.push_back((t, buf));
                    continue;
                }
                // As if it came now: the host sends only so much before it hears from the viewer, so the rest
                // of a keyframe couldn't come yet, and that is no reason to give it up.
                if f.epoch == self.epoch {
                    self.fragment(f, now);
                }
            }
            self.early_bytes -= buf.len();
        }
        self.tick(now);
        false
    }

    /// A datagram read from the socket's queue. It may have arrived long before `now` (a stalled
    /// worker), so nothing expires before it is inserted: the worker reads its backlog first and
    /// then calls `tick` or `tick_backlog`.
    pub fn receive(&mut self, buf: &mut [u8], now: u64) {
        if !self.accept(buf, now) {
            self.drops += 1;
        }
    }

    fn accept(&mut self, buf: &mut [u8], now: u64) -> bool {
        let len = buf.len();
        if self.failed {
            return true;
        }
        if len > self.max {
            return false;
        }
        let pt = match self.rx.open(buf, &mut self.replay) {
            Ok(pt) => pt,
            Err(OpenError::Replay) => return true,
            Err(OpenError::Invalid) => return false,
        };
        self.packets = self.packets.wrapping_add(1);
        self.bytes = self.bytes.wrapping_add(len as u32);
        self.last_rx = now;
        let payload = Payload::decode(pt, self.size(), true);
        if let Some(Payload::Fragment(f)) = &payload {
            self.delay.add(now, f.sent);
        }
        match payload {
            Some(Payload::Probe { ack: false, id, sent }) => {
                self.send(Payload::Probe { ack: true, id, sent });
            }
            Some(Payload::Probe { ack: true, id, sent }) => {
                let Some(i) = self.pending.iter().position(|p| *p == (id, sent)) else {
                    return false;
                };
                self.pending.remove(i);
                let sample = now.saturating_sub(sent);
                self.srtt = Some(self.srtt.map_or(sample, |r| (7 * r + sample) / 8));
            }
            Some(Payload::Fragment(f)) if self.active && f.epoch == self.epoch => {
                self.dirty |= self.stream.insert(f, self.size(), now, self.srtt);
            }
            Some(Payload::Fragment(f)) if f.epoch > self.last_epoch => {
                self.forget_old(now);
                if self.early_bytes + pt.len() > EARLY_BYTES {
                    return false;
                }
                self.early_bytes += pt.len();
                self.early.push_back((now, pt.to_vec()));
            }
            Some(Payload::Fragment(_)) => {}
            _ => return false,
        }
        true
    }

    // Early fragments replay in read order; the `tick` that ends `path()` runs expiry once, so a
    // stall between their reads can't abandon a frame the rest of them complete.
    fn fragment(&mut self, f: Fragment, now: u64) {
        self.dirty |= self.stream.insert(f, self.size(), now, self.srtt);
    }

    pub fn fail(&mut self, reason: u8) {
        if self.failed {
            return;
        }
        self.active = false;
        self.failed = true;
        self.events.push(Event::Close { epoch: self.epoch, reason });
        if self.epoch != 0 {
            self.events.push(Event::Path(false));
        }
    }

    /// Far away a keyframe is asked for, sent and repaired in several round trips.
    fn keyframe_patience(&self) -> u64 {
        2 * SECOND + (5 * self.srtt.unwrap_or(0)).min(2 * SECOND)
    }

    fn check_timeout(&mut self, now: u64) {
        if self.failed {
            return;
        }
        if self.active {
            self.stream.expire(now, self.srtt);
        }
        if self.tx_seq == u64::MAX {
            self.fail(3);
        } else if now.saturating_sub(self.last_rx) >= 3 * SECOND {
            self.fail(1);
        } else if self.stream.waiting_since.is_some_and(|t| now.saturating_sub(t) >= self.keyframe_patience()) {
            self.fail(2);
        }
    }

    pub fn wait_ms(&mut self, now: u64) -> u32 {
        // Also poll the TCP shutdown flag when idle. Path changes and Drop signal the wait.
        if self.failed {
            return 250;
        }
        let mut at = (self.last_rx + 3 * SECOND).min(now + 250_000);
        if self.epoch != 0 || self.setup_left > 0 {
            at = at.min(self.probe_at);
        }
        if self.active {
            let regular = self.feedback_at + if self.dirty { 10_000 } else { 250_000 };
            let urgent = if self.reported_resync != self.stream.resync_after { now } else { self.stream.nack_time(self.srtt) };
            at = at.min(regular).min(urgent.max(self.feedback_at + 2_000));
            if let Some(t) = self.stream.expires_at(self.srtt) {
                at = at.min(t);
            }
            if let Some(t) = self.stream.waiting_since {
                at = at.min(t + self.keyframe_patience());
            }
        }
        at.saturating_sub(now).div_ceil(1000) as u32
    }

    pub fn tick(&mut self, now: u64) {
        self.backlog_since = None;
        self.step(now, true);
    }

    /// `tick` while the socket may still hold datagrams the worker hasn't read: feedback, NACKs
    /// and probes go out as usual, but expiry waits for the backlog (up to `BACKLOG_GRACE`), since
    /// a queued fragment may complete a frame whose deadline passed while the worker was busy.
    pub fn tick_backlog(&mut self, now: u64) {
        let since = *self.backlog_since.get_or_insert(now);
        self.step(now, now.saturating_sub(since) >= BACKLOG_GRACE);
    }

    /// Queues what the stream lost since the last call, for the session log. The worker calls it
    /// once per pass; `config` does too, because it starts a new stream.
    pub fn report_loss(&mut self) {
        let (abandoned, resyncs) = (std::mem::take(&mut self.stream.lost_frames), std::mem::take(&mut self.stream.resyncs));
        if abandoned > 0 || resyncs > 0 {
            self.events.push(Event::Loss { abandoned, resyncs });
        }
    }

    #[cfg(test)]
    pub fn abandoned(&self) -> &[u32] {
        &self.stream.abandoned
    }

    fn step(&mut self, now: u64, expire: bool) {
        self.forget_old(now);
        if expire {
            self.check_timeout(now);
        }
        if self.failed {
            return;
        }
        if now >= self.probe_at && (self.epoch != 0 || self.setup_left > 0) {
            let id = self.probe_id;
            self.probe_id += 1;
            self.pending.push_back((id, now));
            if self.pending.len() > 150 {
                self.pending.pop_front();
            }
            self.send(Payload::Probe { ack: false, id, sent: now });
            if self.epoch != 0 {
                self.probe_at = now + SECOND;
            } else {
                self.setup_left -= 1;
                self.probe_at = now + 20_000;
            }
        }
        if !self.active {
            return;
        }
        self.events.extend(self.stream.ready.drain(..).map(Event::Video));
        let elapsed = now.saturating_sub(self.feedback_at);
        if elapsed < 2_000 {
            return;
        }
        let nacks = self.stream.nacks(now, self.srtt);
        if !nacks.is_empty()
            || self.reported_resync != self.stream.resync_after
            || (self.dirty && elapsed >= 10_000)
            || elapsed >= 250_000
        {
            let delay = self.delay.report(now);
            self.send(Payload::Feedback(Feedback {
                epoch: self.epoch,
                next: self.stream.next,
                highest: self.replay.highest,
                packets: self.packets,
                bytes: self.bytes,
                delay,
                resync_after: self.stream.resync_after.unwrap_or(u32::MAX),
                nacks,
            }));
            self.feedback_at = now;
            self.reported_resync = self.stream.resync_after;
            self.dirty = false;
        }
    }
}

//! How fast the tunnel sends on one path (docs/AWAY_PROTOCOL.md §4.4; the reasons: docs/design/AWAY.md,
//! "The tunnel"). It goes by the queue that builds up, not by filling it, and reacts to loss only
//! where slowing down helps. No clock and no I/O: times are microseconds that the caller gives.
use super::wire::MAX_PACKET;
use std::collections::VecDeque;

pub type Us = u64;
pub const MS: Us = 1000;
const PACKET: f64 = MAX_PACKET as f64;
const SECOND: Us = 1000 * MS;

const MIN_WINDOW: f64 = 4.0 * PACKET;
const FIRST_WINDOW: f64 = 16.0 * PACKET;
const MAX_WINDOW: f64 = (4 << 20) as f64;
/// Queueing: grow below the first, shrink above the second. The other pair is for a path that
/// Glide's own UDP video uses too, which gives way at 25 ms.
const QUEUE: (Us, Us) = (10 * MS, 20 * MS);
const QUEUE_BESIDE_VIDEO: (Us, Us) = (4 * MS, 8 * MS);
/// The lowest round trip counts for this long; when it wasn't seen for `DRAIN_AFTER`, the queue is
/// let run empty for a round trip to see it again.
const BASE_FOR: Us = 10 * SECOND;
const DRAIN_AFTER: Us = 8 * SECOND;
/// Loss that a slowdown follows, beyond what the path has anyway.
const LOSS: f64 = 0.003;
const MAX_BACKGROUND: f64 = 0.10;
const BACKGROUND_FOR: Us = 10 * SECOND;
const JUDGE_PACKETS: u32 = 20;
/// When a queue that slowing down doesn't shrink is somebody else's: after this many slowdowns, for so long.
const NOT_OURS_AFTER: u32 = 4;
const NOT_OURS_FOR: Us = 10 * SECOND;
/// Round trips looked at together, to notice a queue while starting.
const GROUP: u32 = 8;
const FIRST_RTT: Us = 100 * MS;

pub struct Flow {
    srtt: Option<Us>,
    rttvar: Us,
    /// The lowest round trip of each second, for the last 10.
    lows: VecDeque<(Us, Us)>,
    /// When a round trip near the lowest one was last seen.
    base_seen: Us,
    window: f64,
    in_flight: usize,
    /// No queue seen yet: grow fast.
    starting: bool,
    /// The window for the round trip in which the queue runs empty.
    drain: Option<f64>,
    /// Packets sent on this path, and the number of the first one of the current round trip.
    next: u64,
    round: Round,
    judged: Loss,
    /// How much loss slowing down didn't help against, and until when to believe that.
    background: (f64, Us),
    /// Growth after loss that slowing down did help against, or beside somebody else's queue: TCP's
    /// curve (RFC 9438), so that both get their share.
    curve: Option<Curve>,
    queue: Queue,
    /// Sending speed: when the packets sent so far are due.
    due: Us,
    limit: Option<f64>,
    /// How much later than others a packet that was given up on still arrived.
    reorder: Us,
    pub beside_video: bool,
}

/// CUBIC's window over time: back up to where it was, a rest there, then on.
struct Curve {
    top: f64,
    from: Us,
}

/// What slowing down does to the queue.
#[derive(Default)]
struct Queue {
    highest: Us,
    slowdowns: u32,
    window: f64,
    not_ours_until: Us,
}

#[derive(Default)]
struct Round {
    first: u64,
    low: Option<Us>,
    /// The latest group of round trips: how many, and the lowest.
    group: (u32, Us),
    /// The window was what held sending back.
    full: bool,
}

/// Packets sent since `first`, and what came of them.
#[derive(Default)]
struct Loss {
    first: u64,
    arrived: u32,
    lost: u32,
    /// After slowing down: the loss before, the window before, and whether it was `starting`.
    before: Option<(f64, f64, bool)>,
}

impl Flow {
    /// `limit`: bytes per second that the path never carries more of.
    pub fn new(now: Us, rtt: Option<Us>, limit: Option<f64>) -> Flow {
        Flow {
            srtt: rtt,
            rttvar: rtt.map_or(0, |r| r / 2),
            lows: rtt.map(|r| (now, r)).into_iter().collect(),
            base_seen: now,
            window: FIRST_WINDOW,
            in_flight: 0,
            starting: true,
            drain: None,
            next: 0,
            round: Round::default(),
            judged: Loss::default(),
            background: (0.0, 0),
            curve: None,
            queue: Queue::default(),
            due: 0,
            limit,
            reorder: 0,
            beside_video: false,
        }
    }

    pub fn srtt(&self) -> Us {
        self.srtt.unwrap_or(FIRST_RTT)
    }
    /// How long to wait for a sign of life before something is sent again.
    pub fn patience(&self) -> Us {
        let var = if self.srtt.is_some() { 4 * self.rttvar } else { FIRST_RTT };
        self.srtt() + var + 10 * MS
    }
    /// How much later than its successors a packet may arrive before it counts as lost.
    pub fn slack(&self) -> Us {
        (self.srtt() / 8).max(MS).max(self.reorder)
    }
    pub fn window(&self) -> usize {
        self.drain.unwrap_or(self.window) as usize
    }
    /// The other side answers on another path now: round trips measured before say nothing any more.
    pub fn forget_base(&mut self, now: Us) {
        self.lows.clear();
        self.base_seen = now;
    }
    fn base(&self) -> Option<Us> {
        self.lows.iter().map(|l| l.1).min()
    }
    fn rate(&self) -> f64 {
        let gain = if self.starting { 2.0 } else { 1.25 };
        let rate = gain * self.window() as f64 / (self.srtt().max(MS) as f64 / SECOND as f64);
        self.limit.map_or(rate, |l| rate.min(l))
    }

    /// None = a packet may go out now. `Some(t)` = at `t`; `Some(MAX)` = when something was acknowledged.
    pub fn wait(&mut self, now: Us) -> Option<Us> {
        if self.in_flight + MAX_PACKET > self.window() {
            self.round.full = true;
            return Some(Us::MAX);
        }
        // Short bursts, so that timers needn't be exact: 2 ms worth, 2 to 10 packets.
        let gap = PACKET / self.rate() * SECOND as f64;
        let burst = gap * (2000.0 / gap).clamp(2.0, 10.0);
        let from = self.due.saturating_sub(burst as Us);
        (from > now).then_some(from)
    }

    /// Returns the packet's number on this path.
    pub fn sent(&mut self, now: Us, size: usize) -> u64 {
        self.in_flight += size;
        self.due = self.due.max(now) + (size as f64 / self.rate() * SECOND as f64) as Us;
        self.next += 1;
        self.next - 1
    }

    /// Packets of another path, or sent before a path change, that no longer count.
    pub fn dropped(&mut self, size: usize) {
        self.in_flight = self.in_flight.saturating_sub(size);
    }

    pub fn measured(&mut self, now: Us, rtt: Us) {
        let rtt = rtt.max(1);
        match self.srtt {
            None => (self.srtt, self.rttvar) = (Some(rtt), rtt / 2),
            Some(s) => {
                self.rttvar = (3 * self.rttvar + s.abs_diff(rtt)) / 4;
                self.srtt = Some((7 * s + rtt) / 8);
            }
        }
        self.round.low = Some(self.round.low.map_or(rtt, |l| l.min(rtt)));
        let (n, low) = self.round.group;
        self.round.group = if n == 0 { (1, rtt) } else { (n + 1, low.min(rtt)) };
        while self.lows.front().is_some_and(|l| l.0 + BASE_FOR < now) {
            self.lows.pop_front();
        }
        if self.base().is_none_or(|b| rtt <= b + (b / 16).max(2 * MS)) {
            self.base_seen = now;
        }
        match self.lows.back_mut() {
            Some(l) if now < l.0 + SECOND => l.1 = l.1.min(rtt),
            _ => self.lows.push_back((now, rtt)),
        }
        if self.round.group.0 == GROUP {
            let (low, base) = (self.round.group.1, self.base().unwrap_or(rtt));
            self.round.group = (0, 0);
            if self.starting && low > base + self.limits().0 {
                self.starting = false;
                self.set(self.window * base as f64 / low as f64);
            }
        }
    }

    fn limits(&self) -> (Us, Us) {
        if self.beside_video {
            QUEUE_BESIDE_VIDEO
        } else {
            QUEUE
        }
    }

    pub fn arrived(&mut self, number: u64, size: usize) {
        self.dropped(size);
        self.judged.arrived += u32::from(number >= self.judged.first);
        if self.starting && self.round.full {
            self.window = (self.window + size as f64).min(MAX_WINDOW);
        }
    }

    pub fn lost(&mut self, number: u64, size: usize) {
        self.dropped(size);
        self.judged.lost += u32::from(number >= self.judged.first);
    }

    /// A packet that counted as lost has arrived, `late` after the ones behind it.
    pub fn arrived_after_all(&mut self, number: u64, late: Us) {
        if number >= self.judged.first && self.judged.lost > 0 {
            self.judged.lost -= 1;
            self.judged.arrived += 1;
        }
        self.reorder = self.reorder.max(late + late / 4).min(self.srtt());
    }

    /// After an acknowledgement; `newest` is the highest number it confirmed on this path.
    pub fn judge(&mut self, now: Us, newest: u64) {
        if newest < self.round.first {
            return;
        }
        // One round trip is over.
        let next = Round { first: self.next, ..Default::default() };
        let round = std::mem::replace(&mut self.round, next);
        self.reorder -= self.reorder / 64;
        if self.drain.take().is_some() || self.judge_loss(now) {
            return;
        }
        let Some((low, base)) = round.low.zip(self.base()) else { return };
        let queue = low.saturating_sub(base);
        let (few, many) = self.limits();
        let not_ours = now < self.queue.not_ours_until && !self.beside_video;
        if queue <= many {
            self.queue = Queue::default();
        }
        if queue > many && !not_ours {
            self.starting = false;
            self.slow_down(now, queue, base as f64 / low as f64);
        } else if queue > few && !not_ours {
            self.starting = false;
        } else if round.full && !self.starting && self.judged.before.is_none() {
            self.grow(now, if not_ours { 0.0 } else { 1.0 - queue as f64 / few as f64 });
        }
        if now > self.base_seen + DRAIN_AFTER && round.full {
            self.base_seen = now;
            self.drain = Some((self.window / 2.0).max(MIN_WINDOW));
        }
    }

    /// `share`: the part of the round trip that isn't queueing.
    fn slow_down(&mut self, now: Us, queue: Us, share: f64) {
        let q = &mut self.queue;
        if queue > q.highest + q.highest / 8 {
            *q = Queue { highest: queue, slowdowns: 0, window: if q.slowdowns == 0 { self.window } else { q.window }, not_ours_until: 0 };
        }
        q.slowdowns += 1;
        if q.slowdowns > NOT_OURS_AFTER && queue > q.highest / 4 * 3 && !self.beside_video {
            q.not_ours_until = now + NOT_OURS_FOR;
            let window = q.window.max(self.window);
            self.curve = Some(Curve { top: window, from: now });
            self.set(window);
        } else {
            self.set(self.window * share.clamp(0.7, 0.9));
        }
    }

    /// `room` is 1 when no queue is seen, and 0 near the limit for it.
    fn grow(&mut self, now: Us, room: f64) {
        let rtt = self.srtt() as f64 / SECOND as f64;
        let quick = self.window + (self.window / 8.0 * room).max(PACKET / 2.0);
        let next = match &self.curve {
            Some(c) => {
                let top = c.top / PACKET;
                let t = (now - c.from) as f64 / SECOND as f64 + rtt;
                let curve = 0.4 * (t - (top * 0.3 / 0.4).cbrt()).powi(3) + top;
                // At least what plain TCP (Reno) would do.
                let slow = self.window + PACKET * 0.53;
                (curve * PACKET).min(self.window * 1.5).max(slow)
            }
            None => quick,
        };
        self.set(if room > 0.0 { next.min(quick.max(self.window + PACKET * 0.53)) } else { next });
    }

    /// True when the window was changed.
    fn judge_loss(&mut self, now: Us) -> bool {
        let j = &self.judged;
        let count = j.arrived + j.lost;
        // After slowing down, as many packets as it takes to see the same loss again.
        let enough = j.before.map_or(0, |b| (4.0 / b.0) as u32).clamp(JUDGE_PACKETS, 2000);
        if count < enough {
            return false;
        }
        let rate = f64::from(j.lost) / f64::from(count);
        let expected = f64::from(count) * (LOSS + if now < self.background.1 { self.background.0 } else { 0.0 });
        let much = j.lost >= 2 && f64::from(j.lost) > expected + expected.sqrt();
        let before = j.before;
        self.judged = Loss { first: self.next, ..Default::default() };
        match before {
            // Slowing down didn't help: this path just loses that much.
            Some((loss, window, starting)) if rate >= loss / 2.0 => {
                self.background = (rate.max(loss).min(MAX_BACKGROUND), now + BACKGROUND_FOR);
                self.starting = starting;
                self.curve = None;
                self.set(window);
                true
            }
            _ if much => {
                self.judged.before = Some((rate, self.window, self.starting));
                self.starting = false;
                self.curve = Some(Curve { top: self.window, from: now });
                self.set(self.window * 0.7);
                true
            }
            _ => false,
        }
    }

    fn set(&mut self, window: f64) {
        self.window = window.clamp(MIN_WINDOW, MAX_WINDOW);
    }
}

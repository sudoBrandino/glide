//! The host's pacing and rate control (docs/PROTOCOL.md §9.8), and when it offers a path again
//! (§9.7). Times are µs of one monotonic clock.
use std::collections::VecDeque;
use std::time::Duration;

const BURST: f64 = 64.0 * 1024.0;

/// Releases datagrams at `rate` bits/s, with a burst of 64 KiB.
pub struct Pacer {
    pub rate: u64,
    tokens: f64,
    last: Option<u64>,
}

impl Pacer {
    /// `clamp(4 × bitrate, 8 Mbps, 1 Gbps)`.
    pub fn pace(bitrate: u64) -> u64 {
        bitrate.saturating_mul(4).clamp(8_000_000, 1_000_000_000)
    }

    pub fn new(rate: u64) -> Self {
        Self { rate, tokens: BURST, last: None }
    }

    pub fn refill(&mut self, now: u64) {
        if let Some(last) = self.last {
            self.tokens = BURST.min(self.tokens + self.rate as f64 / 8.0 * now.saturating_sub(last) as f64 / 1e6);
        }
        self.last = Some(self.last.map_or(now, |l| l.max(now)));
    }

    /// A datagram may go now: the bucket isn't in debt.
    pub fn may_release(&self) -> bool {
        self.tokens > 0.0
    }

    pub fn spend(&mut self, bytes: usize) {
        self.tokens -= bytes as f64;
    }

    /// Time until `may_release`.
    pub fn wait(&self) -> u64 {
        if self.may_release() {
            return 0;
        }
        ((1.0 - self.tokens) * 8.0 / self.rate.max(1) as f64 * 1e6) as u64 + 1
    }
}

const FLOOR: u64 = 1_000_000;
/// Loss is judged over a window of at least `WINDOW` and `WINDOW_PACKETS`, and at most `WINDOW_MAX`;
/// one that long is judged however few datagrams it holds.
const WINDOW: u64 = 200_000;
const WINDOW_PACKETS: u64 = 100;
const WINDOW_MAX: u64 = 2_000_000;
/// With fewer datagrams nothing is lowered: on an idle path, one lost keepalive is no evidence of
/// congestion, and a few hundred bytes don't measure a line.
const SPARSE: u64 = 20;
const LOSSY_AT_FLOOR: u64 = 2_000_000;
/// What may be under way on a line that nothing is known about, and the least at any time.
const FIRST: f64 = 32_768.0;
const LEAST: f64 = 16_384.0;
/// The queue that a full window makes in front of a slow line, µs.
const QUEUE: f64 = 30_000.0;
/// Besides the round trip, what passes until a report comes: µs.
const REPORT: f64 = 20_000.0;
/// A line's speed is measured while it is busy for so long, over so many reports.
const BUSY: u64 = 100_000;
const BUSY_REPORTS: u32 = 5;
/// One that stands still for longer (Wi-Fi does) isn't slow: what it takes on after counts.
const PAUSE: u64 = 30_000;
/// The bitrate for a line that was measured: its queue has to get empty.
const BELOW: f64 = 0.85;
/// After a line turned out slow: how long before its bitrate tries for more than that.
const HOLD: u64 = 5_000_000;
/// The shortest round trip is one of the last 10 to 20 s.
const BASE_AGE: u64 = 10_000_000;

/// Over 5% by more than two standard deviations: a few percent of random loss, which NACKs repair,
/// crosses 5% by chance in a small window, and would ratchet the bitrate down.
fn congested(lost: f64, sent: f64) -> bool {
    lost > 0.05 * sent + 2.0 * (0.05 * 0.95 * sent).sqrt()
}

/// What a line turned out to be: for the next path, or the viewer's next connection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Known {
    pub bitrate: u64,
    /// bits/s. None = it never was too slow.
    pub capacity: Option<f64>,
    /// The shortest round trip, µs.
    pub rtt: Option<u64>,
}

/// One look at the line. Bytes count from its beginning.
#[derive(Clone, Copy, Default, Debug)]
pub struct Seen {
    pub sent: u64,
    /// Of those, up to the newest that arrived.
    pub passed: u64,
    pub arrived: u64,
    /// How long ago the newest that arrived was sent, if this says how long it took.
    pub rtt: Option<u64>,
    /// How much longer than usual the viewer says it takes, µs.
    pub delay: u32,
    /// Datagrams: sent up to the newest that arrived, and arrived (it wraps).
    pub datagrams: Option<(u64, u32)>,
}

#[derive(Clone, Copy)]
struct Sample {
    at: u64,
    highest: u64,
    packets: u32,
    arrived: u64,
}

/// The line has a queue without a break.
struct Busy {
    sent: u64,
    arrived: u64,
    time: u64,
    /// How long nothing has arrived.
    quiet: u64,
    reports: u32,
    /// More was to be sent than the line took.
    limited: bool,
    /// What it carried in the time before this one, on TCP.
    before: f64,
}

/// Finds out what a line carries: how much may be under way, and the encoder's bitrate. Starts
/// carefully, doubles with every round trip while the line keeps up, and once it doesn't, stays
/// just below what it was seen to carry. The same rules on UDP and TCP.
pub struct Rate {
    ceiling: u64,
    bitrate: u64,
    capacity: Option<f64>,
    /// Bytes that may be under way.
    window: f64,
    /// A queue of more than `high` is too long, one below `low` is none.
    high: u64,
    low: u64,
    noise: u64,
    tcp: bool,
    /// Loss in the last judged window, and the queue seen last, µs.
    pub loss: Option<f64>,
    pub delay: u32,
    /// The shortest round trip in this and in the last `BASE_AGE`, and when this began.
    base: [Option<u64>; 2],
    base_since: u64,
    last: Option<(u64, Seen)>,
    /// A round ends when what had been sent at its start has passed. The most under way in it.
    round: u64,
    most: u64,
    busy: Option<Busy>,
    clean_since: Option<u64>,
    /// The last cut: when, and what had been sent.
    cut: Option<(u64, u64)>,
    /// Cuts in a row that left the queue as long as it was.
    vain: (u32, u64),
    /// The first and the newest judged window with over 20% loss at the floor.
    lossy: Option<(u64, u64)>,
    samples: VecDeque<Sample>,
}

impl Rate {
    fn new(ceiling: u64, known: Option<Known>, (high, low, noise): (u64, u64, u64), tcp: bool) -> Self {
        let mut r = Self {
            ceiling: ceiling.max(1),
            bitrate: 1,
            capacity: None,
            window: FIRST,
            high,
            low,
            noise,
            tcp,
            loss: None,
            delay: 0,
            base: [None; 2],
            base_since: 0,
            last: None,
            round: 0,
            most: 0,
            busy: None,
            clean_since: None,
            cut: None,
            vain: (0, 0),
            lossy: None,
            samples: VecDeque::new(),
        };
        if let Some(k) = known {
            r.base[0] = k.rtt;
            r.capacity = k.capacity;
            r.bitrate = k.bitrate.clamp(r.floor(), r.ceiling);
            r.window = match k.capacity {
                Some(_) => r.most_window(),
                None => (r.bitrate as f64 / 8e6 * (r.base() + REPORT)).max(FIRST),
            };
        }
        r.follow_window();
        r
    }

    pub fn udp(ceiling: u64, known: Option<Known>) -> Self {
        // A viewer reports at least every 10 ms while something arrives.
        Self::new(ceiling, known, (25_000, 8_000, 12_000), false)
    }

    /// TCP repeats what is lost, and late: that is no queue.
    pub fn tcp(ceiling: u64, known: Option<Known>) -> Self {
        Self::new(ceiling, known, (60_000, 30_000, 10_000), true)
    }

    pub fn bitrate(&self) -> u64 {
        self.bitrate
    }

    pub fn ceiling(&self) -> u64 {
        self.ceiling
    }

    pub fn known(&self) -> Known {
        Known { bitrate: self.bitrate, capacity: self.capacity, rtt: self.base[0].into_iter().chain(self.base[1]).min() }
    }

    /// The same line, but on UDP instead of TCP or the other way round: what one of them got through
    /// doesn't bind the other, but it starts there.
    pub fn known_elsewhere(&self) -> Known {
        Known { capacity: None, ..self.known() }
    }

    /// The line is what keeps the bitrate below the ceiling.
    pub fn limited(&self) -> bool {
        self.capacity.is_some() && self.bitrate < self.ceiling
    }

    /// A viewer that asked for less than the floor keeps its rate.
    pub fn floor(&self) -> u64 {
        FLOOR.min(self.ceiling)
    }

    /// Bytes that may be under way: half as many while a queue that has just come up is measured.
    pub fn window(&self) -> u64 {
        let brake = self.busy.is_some() && u64::from(self.delay) > self.high;
        (if brake { (self.window / 2.0).max(LEAST) } else { self.window }) as u64
    }

    /// Datagrams leave at this rate, bits/s. Faster than a slow line takes them, they would only
    /// wait in its queue, in front of what else has to go through.
    pub fn pace(&self) -> u64 {
        match self.capacity {
            Some(c) => (1.1 * c).max(1.25 * self.bitrate as f64).max(1e6) as u64,
            None => Pacer::pace(self.bitrate),
        }
    }

    pub fn set_ceiling(&mut self, ceiling: u64) {
        self.ceiling = ceiling.max(1);
        self.bitrate = self.bitrate.min(self.ceiling);
        self.follow_window();
    }

    /// A round trip measured in another way (the handshake, a probe).
    pub fn round_trip(&mut self, us: u64) {
        self.base[0] = Some(self.base[0].map_or(us, |b| b.min(us)));
        self.follow_window();
    }

    /// The shortest round trip, µs.
    fn base(&self) -> f64 {
        self.base[0].into_iter().chain(self.base[1]).min().unwrap_or(50_000) as f64
    }

    /// The window that is enough for the bitrate, and for a line as fast as measured.
    fn most_window(&self) -> f64 {
        let rate = match self.capacity {
            Some(c) => c.max(1.1 * self.bitrate as f64),
            None => 1.5 * self.ceiling as f64,
        };
        (rate / 8e6 * (self.base() + QUEUE)).max(LEAST)
    }

    /// Until the line turns out slow, the bitrate is what the window lets through.
    fn follow_window(&mut self) {
        if self.capacity.is_none() {
            let through = self.window * 8e6 / (self.base() + REPORT);
            self.bitrate = (through as u64).clamp(self.floor(), self.ceiling);
        }
    }

    /// Nothing that is under way passed for so long that it is taken for lost, µs.
    pub fn patience(&self) -> u64 {
        (2.0 * self.base()) as u64 + 300_000
    }

    /// What was under way is lost. `all`: a good part of the window.
    pub fn stalled(&mut self, now: u64, under_way: u64) {
        if under_way as f64 >= self.window / 3.0 {
            self.window = (self.window / 2.0).max(LEAST);
            self.follow_window();
        }
        (self.busy, self.clean_since) = (None, None);
        if let Some((_, l)) = &mut self.last {
            l.passed = l.sent;
        }
        self.last = self.last.map(|(_, l)| (now, l));
    }

    /// The line goes on after a pause. What was lost in it says nothing about how much it carries.
    pub fn resumed(&mut self) {
        self.samples.clear();
    }

    /// News of the line. True = the bitrate changed.
    pub fn seen(&mut self, now: u64, s: Seen) -> bool {
        let before = self.bitrate;
        let (then, last) = self.last.replace((now, s)).unwrap_or((now, Seen { sent: s.sent, ..Seen::default() }));
        self.most = self.most.max(s.sent.saturating_sub(last.passed));
        if now >= self.base_since + BASE_AGE {
            (self.base, self.base_since) = ([None, self.base[0].or(self.base[1])], now);
        }
        let full = self.most as f64 >= 0.9 * self.window() as f64;
        let mut queue = u64::from(s.delay);
        if let Some(rtt) = s.rtt {
            self.base[0] = Some(self.base[0].map_or(rtt, |b| b.min(rtt)));
            queue = queue.max(rtt.saturating_sub(self.base() as u64 + self.noise));
        } else if s.passed > last.passed {
            // Nothing new about the queue: what was seen before still holds.
            queue = queue.max(u64::from(self.delay).min(self.high));
        }
        self.delay = queue as u32;

        // How fast the line is, while it has a queue.
        let mut slow = None;
        if queue > self.low {
            let base = self.base() as u64;
            let b = self.busy.get_or_insert(Busy { sent: last.sent, arrived: last.arrived, time: 0, quiet: 0, reports: 0, limited: false, before: 0.0 });
            let most = PAUSE + base;
            b.time += (now - then).min(most.saturating_sub(b.quiet));
            b.quiet += now - then;
            if s.arrived > last.arrived {
                (b.quiet, b.reports) = (0, b.reports + 1);
            }
            b.limited |= full;
            let (sent, arrived) = (s.sent.saturating_sub(b.sent), s.arrived.wrapping_sub(b.arrived));
            // TCP sends a round trip's worth at a time: less than that says nothing.
            let long = if self.tcp { BUSY.max(base * 5 / 4) } else { BUSY };
            if b.time >= long && b.reports >= BUSY_REPORTS && arrived >= SPARSE * 1200 {
                let ours = b.limited || sent as f64 > 1.1 * arrived as f64;
                let rate = arrived as f64 * 8e6 / b.time as f64;
                if self.tcp && rate > 1.25 * b.before {
                    // TCP itself is still getting faster.
                    self.busy = Some(Busy { sent: s.sent, arrived: s.arrived, time: 0, quiet: 0, reports: 0, limited: false, before: rate });
                } else if queue > self.high && ours {
                    slow = Some(rate);
                } else if b.time >= 4 * BUSY && b.limited {
                    slow = Some(rate / BELOW); // a short queue, but one that stays: no more than this
                }
                if slow.is_some() {
                    self.busy = None;
                }
            }
        } else {
            self.busy = None;
        }
        let lossy = s.datagrams.is_some_and(|d| self.judge_loss(now, d, s.arrived, &mut slow));
        if let Some(rate) = slow {
            self.slow(now, &s, rate, queue);
        }

        let clean = queue <= self.low && !lossy && slow.is_none();
        if !clean {
            self.clean_since = None;
        }
        let round = s.passed >= self.round;
        // A third: at 120 frames a second and a short way, one frame at the bitrate is less than half.
        let used = self.most as f64 >= self.window / 3.0;
        if clean && round && used {
            self.window = (2.0 * self.window).min(self.most_window()).max(self.window.min(self.most_window()));
            self.follow_window();
        }
        if clean {
            self.climb(now, used);
        }
        if round {
            (self.round, self.most) = (s.sent, s.sent - s.passed);
        }
        self.bitrate != before
    }

    /// Back up from a measured speed, 5% at a time.
    fn climb(&mut self, now: u64, used: bool) {
        let Some(c) = self.capacity else { return };
        let since = *self.clean_since.get_or_insert(now);
        if now < since + 200_000.max(self.base() as u64) || !used {
            return;
        }
        let held = self.cut.is_some_and(|(t, _)| now < t + HOLD);
        let most = if held { 0.9 * c } else { f64::MAX };
        let next = (1.05 * self.bitrate as f64).min(most).min(self.ceiling as f64);
        if next <= self.bitrate as f64 {
            return;
        }
        self.bitrate = next as u64;
        self.clean_since = Some(now);
        self.vain = (0, 0);
        if next > 1.3 * c || self.bitrate == self.ceiling {
            // It carries more than it did: as fast as at the start.
            self.capacity = None;
            self.window = next / 8e6 * (self.base() + REPORT);
            self.follow_window();
        }
    }

    /// The line carries `rate` and no more.
    fn slow(&mut self, now: u64, s: &Seen, rate: f64, queue: u64) {
        // What was sent before the last cut says nothing about it.
        if self.cut.is_some_and(|(t, sent)| s.passed < sent || now < t + 100_000) {
            return;
        }
        self.capacity = Some(rate.max(self.floor() as f64));
        let next = (BELOW * rate) as u64;
        // A queue that stays however little is sent isn't made here, or the way became longer.
        self.vain = if queue as f64 > 0.8 * self.vain.1 as f64 && self.vain.0 > 0 { (self.vain.0 + 1, self.vain.1) } else { (1, queue) };
        if self.vain.0 >= 4 {
            self.vain = (0, 0);
            self.base = [s.rtt, None];
            self.base_since = now;
        }
        self.bitrate = next.min(self.bitrate).max(self.floor());
        self.window = self.most_window();
        self.cut = Some((now, s.sent));
        // The loss behind one decrease must not cause another.
        if let Some((highest, packets)) = s.datagrams {
            self.samples = [Sample { at: now, highest, packets, arrived: s.arrived }].into();
        }
    }

    /// True = more is lost than chance and NACKs explain; `slow` = what arrived then.
    fn judge_loss(&mut self, now: u64, (highest, packets): (u64, u32), arrived: u64, slow: &mut Option<f64>) -> bool {
        self.samples.push_back(Sample { at: now, highest, packets, arrived });
        // The baseline: the newest sample that leaves a wide enough window, never older than 2 s.
        while let Some(s) = self.samples.get(1) {
            let wide = s.at + WINDOW <= now && highest >= s.highest + WINDOW_PACKETS;
            if !wide && s.at + WINDOW_MAX > now {
                break;
            }
            self.samples.pop_front();
        }
        let base = self.samples[0];
        let sent = highest.saturating_sub(base.highest);
        if sent == 0 || now < base.at + WINDOW || (sent < WINDOW_PACKETS && now < base.at + WINDOW_MAX) {
            return false;
        }
        let received = f64::from(packets.wrapping_sub(base.packets));
        let loss = (1.0 - received / sent as f64).clamp(0.0, 1.0);
        self.loss = Some(loss);
        if sent < SPARSE {
            // Lowers nothing and doesn't count toward the fallback, but isn't clean either.
            if loss > 0.05 {
                self.lossy = None;
            }
            return loss > 0.05;
        }
        self.lossy = (loss > 0.2 && self.bitrate <= self.floor()).then(|| (self.lossy.map_or(now, |l| l.0), now));
        if !congested((sent as f64 - received).max(0.0), sent as f64) {
            return false;
        }
        if slow.is_none() {
            let through = (arrived - base.arrived) as f64 * 8e6 / (now - base.at) as f64;
            // With little to send, what arrives isn't all that could.
            let tried = through / (1.0 - loss).max(0.01);
            let rate = if tried >= self.bitrate as f64 / 3.0 { through } else { through.max(self.bitrate as f64 * (1.0 - loss)) };
            *slow = Some(rate.min(0.94 * self.bitrate as f64));
        }
        true
    }

    /// Judged windows showed over 20% loss at the floor for 2 s (§9.7). Time alone proves nothing: a
    /// light stream's next window can be 2 s away.
    pub fn lossy_at_floor(&self) -> bool {
        self.lossy.is_some_and(|(first, last)| last >= first + LOSSY_AT_FLOOR)
    }
}

/// How often a TCP connection is looked at, µs.
const LOOK: u64 = 5_000;

/// `Rate` for the video on a TCP connection, from how much of it was acknowledged.
pub struct TcpLine {
    pub rate: Rate,
    written: u64,
    passed: u64,
    looked: u64,
    /// The end of each message, and when it was written.
    marks: VecDeque<(u64, u64)>,
}

impl TcpLine {
    /// `written`: bytes so far on the connection.
    pub fn new(ceiling: u64, known: Option<Known>, written: u64) -> Self {
        Self { rate: Rate::tcp(ceiling, known), written, passed: written, looked: 0, marks: VecDeque::new() }
    }

    /// `written` bytes so far, `unacked` of them not acknowledged. True = the bitrate changed.
    pub fn look(&mut self, now: u64, written: u64, unacked: u64) -> bool {
        if written > self.written {
            self.written = written;
            self.marks.push_back((written, now));
        }
        let passed = written.saturating_sub(unacked).max(self.passed);
        if passed == self.passed || now < self.looked + LOOK {
            return false;
        }
        (self.passed, self.looked) = (passed, now);
        let n = self.marks.partition_point(|m| m.0 <= passed);
        let rtt = self.marks.drain(..n).next_back().map(|m| now - m.1);
        // A long message that is still under way has taken so long already.
        let delay = self.marks.front().map_or(0, |m| (now - m.1).saturating_sub(self.rate.base() as u64 + self.rate.noise));
        self.rate.seen(now, Seen { sent: written, passed, arrived: passed, rtt, delay: delay as u32, datagrams: None })
    }

    /// Encoding another frame now only adds delay. `video`: bytes of frames that aren't acknowledged.
    pub fn backed_up(&self, video: u64) -> bool {
        video >= self.rate.window()
    }
}

/// When to offer a new path after one failed or never came up.
#[derive(Default)]
pub struct Retry(usize);

impl Retry {
    /// After `failures`, in this session or the viewer's last ones.
    pub fn after(failures: usize) -> Self {
        Self(failures)
    }

    pub fn failures(&self) -> usize {
        self.0
    }

    /// None = the session stays on TCP.
    pub fn next_in(&mut self) -> Option<Duration> {
        let d = [10, 30, 90].get(self.0).map(|&s| Duration::from_secs(s));
        self.0 += 1;
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1000;

    #[test]
    fn paces() {
        assert_eq!([1, 20_000_000, 900_000_000].map(Pacer::pace), [8_000_000, 80_000_000, 1_000_000_000]);
        let mut p = Pacer::new(80_000_000); // 10 bytes a µs
        p.refill(5);
        let mut n = 0;
        while p.may_release() {
            p.spend(1200);
            n += 1;
        }
        assert_eq!(n, 55, "a burst of 64 KiB");
        let wait = p.wait();
        assert!((40..60).contains(&wait), "{wait}");
        p.refill(5 + wait);
        assert!(p.may_release());
        p.refill(3);
        p.refill(10_000_000);
        assert_eq!(p.tokens, BURST);
    }

    /// A line that is told every 10 ms what `offer` bits/s made of it.
    struct Line {
        r: Rate,
        now: u64,
        s: Seen,
        highest: u64,
        packets: f64,
    }

    impl Line {
        fn new(r: Rate) -> Line {
            Line { r, now: 0, s: Seen::default(), highest: 0, packets: 0.0 }
        }
        /// For `ms`: of `offer` bits/s, `lost` in 100 are lost, and the queue is `delay` µs long.
        fn run(&mut self, ms: u64, offer: u64, lost: f64, delay: u32) {
            for _ in 0..ms / 10 {
                self.now += 10 * MS;
                let bytes = offer / 800;
                self.s.sent += bytes;
                self.s.passed = self.s.sent;
                self.s.arrived += (bytes as f64 * (1.0 - lost / 100.0)) as u64;
                self.highest += bytes / 1200;
                self.packets += (bytes / 1200) as f64 * (1.0 - lost / 100.0);
                (self.s.delay, self.s.rtt) = (delay, Some(5 * MS + u64::from(delay)));
                self.s.datagrams = Some((self.highest, self.packets as u32));
                self.r.seen(self.now, self.s);
            }
        }
    }

    const MBPS: u64 = 1_000_000;

    fn far(rtt: u64) -> Rate {
        let mut r = Rate::udp(142 * MBPS, None);
        r.round_trip(rtt);
        r
    }

    #[test]
    fn starts_by_the_round_trip() {
        assert_eq!([MS, 80 * MS, 150 * MS, 300 * MS].map(|t| far(t).bitrate() / 100_000), [124, 26, 15, 10]);
        let k = Known { bitrate: 30 * MBPS, capacity: None, rtt: Some(MS) };
        assert!((29 * MBPS..=30 * MBPS).contains(&Rate::udp(142 * MBPS, Some(k)).bitrate()));
        let k = Known { bitrate: 4 * MBPS, capacity: Some(5e6), rtt: Some(150 * MS) };
        let r = Rate::udp(142 * MBPS, Some(k));
        assert_eq!((r.bitrate(), r.window(), r.limited()), (4 * MBPS, 112_500, true));
        assert_eq!(r.pace(), 5_500_000);
    }

    #[test]
    fn a_line_that_keeps_up_gets_everything_at_once() {
        let mut l = Line::new(far(5 * MS));
        l.run(100, 142 * MBPS, 0.0, 0);
        assert_eq!(l.r.bitrate(), 142 * MBPS);
        l.run(3000, 142 * MBPS, 3.0, 0);
        assert_eq!((l.r.bitrate(), l.r.limited()), (142 * MBPS, false), "repaired by NACKs");
        // Wi-Fi stands still for 200 ms, and catches up.
        l.now += 200 * MS;
        l.run(50, 142 * MBPS, 0.0, 200_000);
        l.run(100, 142 * MBPS, 0.0, 0);
        assert_eq!(l.r.bitrate(), 142 * MBPS);
        l.r.set_ceiling(MBPS / 2);
        assert_eq!((l.r.bitrate(), l.r.floor()), (MBPS / 2, MBPS / 2));
    }

    #[test]
    fn a_queue_shows_what_the_line_carries() {
        let mut l = Line::new(far(5 * MS));
        l.run(500, 142 * MBPS, 0.0, 0);
        // It takes 20 Mbps from now on: more is sent than arrives.
        for _ in 0..15 {
            l.s.sent += 100_000;
            l.run(10, 20 * MBPS, 0.0, 60_000);
        }
        assert!((16 * MBPS..18 * MBPS).contains(&l.r.bitrate()), "{}", l.r.bitrate());
        assert!(l.r.limited() && l.r.pace() < 23 * MBPS && l.r.window() < 150_000);
        l.run(4000, 17 * MBPS, 0.0, 0);
        assert!((17 * MBPS..=18 * MBPS).contains(&l.r.bitrate()), "a little below for a while");
        l.run(6000, 142 * MBPS, 0.0, 0);
        assert_eq!((l.r.bitrate(), l.r.limited()), (142 * MBPS, false), "all of it when it carries that again");
    }

    #[test]
    fn heavy_loss_counts_without_a_queue() {
        // From a real session: 76% lost, queue unknown, and the old rules were at 41 of 128 Mbps.
        let mut l = Line::new(far(80 * MS));
        l.r = Rate::udp(128 * MBPS, Some(Known { bitrate: 128 * MBPS, capacity: None, rtt: Some(80 * MS) }));
        l.run(500, 128 * MBPS, 76.4, 0);
        assert!(l.r.bitrate() < 30 * MBPS, "{}", l.r.bitrate());
        l.run(2500, 30 * MBPS, 76.4, 0);
        assert!(l.r.bitrate() <= 2 * MBPS, "{}", l.r.bitrate());
    }

    #[test]
    fn a_longer_way_is_no_queue_for_ever() {
        let mut l = Line::new(far(5 * MS));
        l.run(500, 142 * MBPS, 0.0, 0);
        l.r.slow(l.now, &l.s, 40e6, 50_000);
        for _ in 0..600 {
            let b = l.r.bitrate();
            l.run(10, b, 0.0, 0);
            l.s.rtt = Some(90 * MS); // as if by another route
        }
        assert!(l.r.bitrate() > 30 * MBPS, "{}", l.r.bitrate());
    }

    #[test]
    fn gives_up_only_after_lasting_loss_at_the_floor() {
        let mut l = Line::new(Rate::udp(MBPS, None));
        l.run(1500, 20 * MBPS, 40.0, 0);
        assert!(!l.r.lossy_at_floor());
        l.run(1500, 20 * MBPS, 40.0, 0);
        assert!(l.r.lossy_at_floor());
        l.run(500, 20 * MBPS, 0.0, 0);
        assert!(!l.r.lossy_at_floor());
    }

    #[test]
    fn an_idle_path_proves_nothing() {
        let mut r = Rate::udp(50 * MBPS, Some(Known { bitrate: 50 * MBPS, capacity: None, rtt: Some(MS) }));
        let start = r.bitrate();
        for i in 1..40u64 {
            let s = Seen { sent: i * 100, passed: i * 100, arrived: i * 50, rtt: None, delay: 0, datagrams: Some((i * 2, i as u32)) };
            assert!(!r.seen(i * 250 * MS, s), "half of a few keepalives lost");
        }
        assert_eq!(r.bitrate(), start);
        assert!(!r.lossy_at_floor());
    }

    /// Wi-Fi that stands still for 150 ms isn't slow, also right when the shortest round trip is forgotten.
    #[test]
    fn a_standstill_is_not_slow() {
        let mut r = Rate::udp(142 * MBPS, Some(Known { bitrate: 142 * MBPS, capacity: None, rtt: Some(4 * MS) }));
        for i in 0..=1000u64 {
            let sent = i * 200_000;
            r.seen(i * 10 * MS, Seen { sent, passed: sent, arrived: sent, rtt: Some(4 * MS), ..Seen::default() });
        }
        for i in 0..10u64 {
            let passed = 200_000_000 + i * 80_000;
            r.seen(10_150 * MS + i * 2 * MS, Seen { sent: 200_800_000, passed, arrived: passed, rtt: Some(154 * MS), ..Seen::default() });
        }
        assert_eq!(r.bitrate(), 142 * MBPS);
        assert!(!r.limited());
    }

    /// A line with one queue, looked at every 10 ms: what it makes of what `Rate` lets through.
    struct Pipe {
        now: u64,
        sent: f64,
        served: f64,
        /// When, and what had been served and sent then.
        log: Vec<[f64; 3]>,
    }

    impl Pipe {
        fn new() -> Pipe {
            Pipe { now: 0, sent: 0.0, served: 0.0, log: vec![[0.0; 3]] }
        }
        /// `to` in the log, for the first time that `from` was `value`.
        fn at(&self, from: usize, value: f64, to: usize) -> f64 {
            let Some(i) = self.log.iter().position(|l| l[from] >= value) else { return self.log.last().unwrap()[to] };
            let (a, b) = (self.log[i.max(1) - 1], self.log[i]);
            if b[from] > a[from] { a[to] + (b[to] - a[to]) * (value - a[from]) / (b[from] - a[from]) } else { b[to] }
        }
        /// 10 ms at `cap` bits/s and `base` µs. Returns bytes sent, bytes passed, and how long the
        /// newest of them took.
        fn step(&mut self, cap: u64, base: u64, bitrate: u64, window: u64) -> (u64, u64, u64) {
            self.now += 10 * MS;
            let now = self.now as f64;
            let under_way = self.sent - self.at(0, (now - base as f64).max(0.0), 1);
            self.sent += (bitrate as f64 / 800.0).min((window as f64 - under_way).max(0.0));
            self.served = (self.served + cap as f64 / 800.0).min(self.sent);
            self.log.push([now, self.served, self.sent]);
            let passed = self.at(0, (now - base as f64).max(0.0), 1);
            (self.sent as u64, passed as u64, ((now - self.at(2, passed, 0)) as u64).max(base))
        }
    }

    /// docs/rate-vectors.json holds what the Mac's `LineRate` has to do as well: each row is one look,
    /// and then the bitrate and the window. `RATE_VECTORS=write cargo test --lib rate_vectors` writes it.
    #[test]
    fn rate_vectors() {
        use serde_json::json;
        // Mbps and ms, for so many steps, and the loss in %.
        type Part = (u64, u64, usize, f64);
        let cases: [(&str, bool, u64, Option<Known>, &[Part]); 7] = [
            ("5 Mbps, 150 ms", false, 142, None, &[(5, 150, 300, 0.0)]),
            ("100 Mbps, then 5, then 100", false, 142, None, &[(100, 40, 80, 0.0), (5, 40, 150, 0.0), (100, 40, 700, 0.0)]),
            ("20 Mbps known, then half of it lost", false, 60, Some(Known { bitrate: 12 * MBPS, capacity: Some(2e7), rtt: Some(80 * MS) }), &[(20, 80, 100, 1.0), (20, 80, 400, 50.0)]),
            ("1 Gbps", false, 142, None, &[(1000, 1, 60, 0.0)]),
            ("300 Mbps, stands still for 150 ms", false, 142, None, &[(300, 4, 40, 0.0), (0, 4, 15, 0.0), (300, 4, 60, 0.0)]),
            ("TCP, 20 Mbps, 80 ms", true, 142, None, &[(20, 80, 300, 0.0)]),
            ("TCP, 1 Gbps", true, 142, None, &[(1000, 1, 60, 0.0)]),
        ];
        let mut all = Vec::new();
        for (name, tcp, ceiling, known, parts) in cases {
            let ceiling = ceiling * MBPS;
            let mut p = Pipe::new();
            let mut udp = Rate::udp(ceiling, known);
            let mut line = TcpLine::new(ceiling, known, 0);
            let first = known.map_or(parts[0].1 * MS, |k| k.rtt.unwrap());
            udp.round_trip(first);
            line.rate.round_trip(first);
            let (mut rows, mut arrived, mut before) = (Vec::new(), 0.0, 0);
            for &(cap, base, steps, loss) in parts {
                for _ in 0..steps {
                    let r = if tcp { &line.rate } else { &udp };
                    let (sent, passed, rtt) = p.step(cap * MBPS, base * MS, r.bitrate(), r.window());
                    let now = p.now;
                    arrived += (passed - before) as f64 * (1.0 - loss / 100.0);
                    before = passed;
                    if tcp {
                        line.look(now, sent, sent - passed);
                        rows.push(json!([now, sent, sent - passed, line.rate.bitrate(), line.rate.window()]));
                    } else {
                        let (delay, got) = ((rtt - base * MS) as u32, arrived as u64);
                        let datagrams = (passed / 1200, (got / 1200) as u32);
                        udp.seen(now, Seen { sent, passed, arrived: got, rtt: Some(rtt), delay, datagrams: Some(datagrams) });
                        rows.push(json!([now, sent, passed, got, rtt, delay, datagrams.0, datagrams.1, udp.bitrate(), udp.window()]));
                    }
                }
            }
            let known = known.map(|k| json!({ "bitrate": k.bitrate, "capacity": k.capacity, "rtt": k.rtt }));
            let r = if tcp { &line.rate } else { &udp };
            all.push(json!({ "name": name, "tcp": tcp, "ceiling": ceiling, "known": known, "rtt": first, "rows": rows,
                "end": { "pace": r.pace(), "limited": r.limited(), "lossy": r.lossy_at_floor() } }));
        }
        // A row a line.
        let text = json!({ "cases": all }).to_string().replace("],[", "],\n[").replace("{\"ceiling", "\n{\"ceiling") + "\n";
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/rate-vectors.json");
        if std::env::var("RATE_VECTORS").is_ok_and(|v| v == "write") {
            std::fs::write(path, &text).unwrap();
        }
        let old: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let new: serde_json::Value = serde_json::from_str(&text).unwrap();
        for (old, new) in old["cases"].as_array().unwrap().iter().zip(new["cases"].as_array().unwrap()) {
            assert!(old == new, "{}: the rules and docs/rate-vectors.json differ", new["name"]);
        }
    }

    #[test]
    fn retries() {
        let mut r = Retry::default();
        assert_eq!([(); 5].map(|_| r.next_in().map(|d| d.as_secs())), [Some(10), Some(30), Some(90), None, None]);
    }
}

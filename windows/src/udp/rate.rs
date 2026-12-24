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

const FLOOR: u64 = 2_000_000;
/// A judged window spans at least `WINDOW` and `WINDOW_PACKETS`, and at most `WINDOW_MAX`; one that
/// long is judged however few datagrams it holds.
const WINDOW: u64 = 200_000;
const WINDOW_PACKETS: u64 = 100;
const WINDOW_MAX: u64 = 2_000_000;
/// A window with fewer datagrams may raise the bitrate but never lowers it: on an idle path, one
/// lost keepalive is no evidence of congestion.
const SPARSE: u64 = 20;
const DELAY_HIGH: u32 = 25_000;
const DELAY_LOW: u32 = 8_000;
const LOSSY_AT_FLOOR: u64 = 2_000_000;

/// Over 5% by more than two standard deviations: a few percent of random loss, which NACKs repair,
/// crosses 5% by chance in a small window, and would ratchet the bitrate down.
fn congested(lost: f64, sent: f64) -> bool {
    lost > 0.05 * sent + 2.0 * (0.05 * 0.95 * sent).sqrt()
}

#[derive(Clone, Copy)]
struct Sample {
    at: u64,
    highest: u64,
    packets: u32,
}

/// Turns the encoder's bitrate down on congestion and slowly back up otherwise.
pub struct Rate {
    ceiling: u64,
    bitrate: u64,
    /// Loss in the last judged window, and the queueing delay reported last.
    pub loss: Option<f64>,
    pub delay: u32,
    decreased: Option<u64>,
    good_since: Option<u64>,
    /// The first and the newest judged window with over 20% loss at the floor.
    lossy: Option<(u64, u64)>,
    samples: VecDeque<Sample>,
}

impl Rate {
    pub fn new(ceiling: u64) -> Self {
        let ceiling = ceiling.max(1);
        Self { ceiling, bitrate: ceiling, loss: None, delay: 0, decreased: None, good_since: None, lossy: None, samples: VecDeque::new() }
    }

    pub fn bitrate(&self) -> u64 {
        self.bitrate
    }

    pub fn ceiling(&self) -> u64 {
        self.ceiling
    }

    /// A viewer that asked for less than the floor keeps its rate.
    pub fn floor(&self) -> u64 {
        FLOOR.min(self.ceiling)
    }

    pub fn set_ceiling(&mut self, ceiling: u64) {
        self.ceiling = ceiling.max(1);
        self.bitrate = self.bitrate.min(self.ceiling);
    }

    /// A processed `Feedback`. True = the bitrate changed.
    pub fn feedback(&mut self, now: u64, highest: u64, packets: u32, delay: u32, srtt: Option<f64>) -> bool {
        let sample = Sample { at: now, highest, packets };
        self.samples.push_back(sample);
        // The baseline: the newest sample that leaves a wide enough window, never older than 2 s.
        while let Some(s) = self.samples.get(1) {
            let wide = s.at + WINDOW <= now && highest >= s.highest + WINDOW_PACKETS;
            if !wide && s.at + WINDOW_MAX > now {
                break;
            }
            self.samples.pop_front();
        }
        self.delay = delay;
        let base = self.samples[0];
        let sent = highest.saturating_sub(base.highest);
        if sent == 0 || now < base.at + WINDOW || (sent < WINDOW_PACKETS && now < base.at + WINDOW_MAX) {
            return false;
        }
        let received = f64::from(packets.wrapping_sub(base.packets));
        let loss = (1.0 - received / sent as f64).clamp(0.0, 1.0);
        self.loss = Some(loss);
        if sent < SPARSE && (loss > 0.05 || delay > DELAY_HIGH) {
            // Lowers nothing and doesn't count toward the fallback, but isn't clean either.
            self.good_since = None;
            self.lossy = None;
            return false;
        }
        let before = self.bitrate;
        if delay > DELAY_HIGH || congested((sent as f64 - received).max(0.0), sent as f64) {
            self.good_since = None;
            let gap = (2.0 * srtt.unwrap_or(0.0)).max(100_000.0) as u64;
            if self.decreased.is_none_or(|t| now >= t + gap) {
                self.bitrate = ((self.bitrate as f64 * 0.8) as u64).max(self.floor());
                self.decreased = Some(now);
                // The loss behind one decrease must not cause another.
                self.samples = [sample].into();
            }
        } else if delay < DELAY_LOW {
            match self.good_since {
                Some(t) if now >= t + 1_000_000 => {
                    self.bitrate = self.ceiling.min(self.bitrate + (self.ceiling / 20).max(1));
                    self.good_since = Some(now);
                }
                Some(_) => {}
                None => self.good_since = Some(now),
            }
        } else {
            self.good_since = None;
        }
        self.lossy = (loss > 0.2 && self.bitrate <= self.floor() && sent >= SPARSE).then(|| (self.lossy.map_or(now, |l| l.0), now));
        self.bitrate != before
    }

    /// Judged windows showed over 20% loss at the floor for 2 s (§9.7). Time alone proves nothing: a
    /// light stream's next window can be 2 s away.
    pub fn lossy_at_floor(&self) -> bool {
        self.lossy.is_some_and(|(first, last)| last >= first + LOSSY_AT_FLOOR)
    }
}

/// When to offer a new path after one failed or never came up.
#[derive(Default)]
pub struct Retry(usize);

impl Retry {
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

    /// Feeds a Feedback every 10 ms for `ms`, with `per` datagrams each of which `lost` in 100 are lost.
    fn run(r: &mut Rate, t: &mut (u64, u64, f64), ms: u64, per: u64, lost: f64, delay: u32) -> usize {
        let mut changes = 0;
        for _ in 0..ms / 10 {
            t.0 += 10 * MS;
            t.1 += per;
            t.2 += per as f64 * (1.0 - lost / 100.0);
            changes += usize::from(r.feedback(t.0, t.1, t.2 as u32, delay, Some(5000.0)));
        }
        changes
    }

    #[test]
    fn follows_loss_and_delay() {
        let mut r = Rate::new(100_000_000);
        let mut t = (0, 0, 0.0);
        run(&mut r, &mut t, 1000, 50, 3.0, 0);
        assert_eq!(r.bitrate(), 100_000_000, "repaired by NACKs");
        run(&mut r, &mut t, 500, 50, 15.0, 0);
        assert!(r.bitrate() < 81_000_000);
        while r.bitrate() > 2_000_000 {
            assert!(run(&mut r, &mut t, 500, 50, 15.0, 0) > 0);
        }
        assert!(!r.lossy_at_floor());
        run(&mut r, &mut t, 3000, 50, 0.0, 9000);
        assert_eq!(r.bitrate(), 2_000_000, "a queue is still there");
        run(&mut r, &mut t, 5100, 50, 0.0, 1000);
        assert_eq!(r.bitrate(), 27_000_000, "5% of the ceiling for each clean second");
        run(&mut r, &mut t, 300, 50, 0.0, 30_000);
        assert!(r.bitrate() < 27_000_000, "delay alone");
        r.set_ceiling(1_000_000);
        assert_eq!((r.bitrate(), r.floor()), (1_000_000, 1_000_000));
    }

    #[test]
    fn gives_up_only_after_lasting_loss_at_the_floor() {
        let mut r = Rate::new(2_000_000);
        let mut t = (0, 0, 0.0);
        run(&mut r, &mut t, 1500, 20, 40.0, 0);
        assert!(!r.lossy_at_floor());
        run(&mut r, &mut t, 1500, 20, 40.0, 0);
        assert!(r.lossy_at_floor());
        run(&mut r, &mut t, 500, 20, 0.0, 0);
        assert!(!r.lossy_at_floor());
    }

    #[test]
    fn an_idle_path_proves_nothing() {
        let mut r = Rate::new(50_000_000);
        for i in 1..40u64 {
            assert!(!r.feedback(i * 250 * MS, i * 2, i as u32, 0, None), "half of a few keepalives lost");
        }
        assert_eq!(r.bitrate(), 50_000_000);
        assert!(!r.lossy_at_floor());
    }

    #[test]
    fn retries() {
        let mut r = Retry::default();
        assert_eq!([(); 5].map(|_| r.next_in().map(|d| d.as_secs())), [Some(10), Some(30), Some(90), None, None]);
    }
}

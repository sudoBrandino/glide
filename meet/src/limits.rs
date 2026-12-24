//! Counting: who may do how much. Times are given by the caller.
use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// So much per second on average, with a burst.
#[derive(Debug, Clone)]
pub struct Bucket {
    rate: f64,
    most: f64,
    level: f64,
    at: Instant,
}

impl Bucket {
    pub fn new(now: Instant, rate: f64, most: f64) -> Bucket {
        Bucket { rate, most, level: most, at: now }
    }
    /// A speed in Mbit/s, counted in bytes. The burst is 100 ms, at least 64 KiB.
    pub fn mbit(now: Instant, mbit: u32) -> Bucket {
        let rate = f64::from(mbit) * 125_000.0;
        Bucket::new(now, rate, (rate / 10.0).max(65536.0))
    }
    fn fill(&mut self, now: Instant) {
        self.level = self.most.min(self.level + self.rate * now.saturating_duration_since(self.at).as_secs_f64());
        self.at = self.at.max(now);
    }
    pub fn has(&mut self, now: Instant, n: f64) -> bool {
        self.fill(now);
        self.level >= n
    }
    pub fn take(&mut self, now: Instant, n: f64) -> bool {
        let ok = self.has(now, n);
        if ok {
            self.level -= n;
        }
        ok
    }
    pub fn full(&mut self, now: Instant) -> bool {
        self.fill(now);
        self.level >= self.most
    }
}

/// Who an address belongs to: IPv6 users have at least a /64.
pub fn owner(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((v6.to_bits() >> 64 << 64).into()),
        v4 => v4,
    }
}

/// One bucket each, forgotten when it is full again.
pub struct Buckets<K> {
    map: HashMap<K, Bucket>,
    per_minute: u32,
    swept: Instant,
}

/// More than this many aren't told apart: the newcomers get nothing until some are forgotten.
const REMEMBER: usize = 200_000;

impl<K: Hash + Eq> Buckets<K> {
    pub fn new(now: Instant, per_minute: u32) -> Buckets<K> {
        Buckets { map: HashMap::new(), per_minute, swept: now }
    }
    pub fn take(&mut self, now: Instant, who: K) -> bool {
        if now > self.swept + Duration::from_secs(60) {
            self.swept = now;
            self.map.retain(|_, b| !b.full(now));
        }
        if self.map.len() >= REMEMBER && !self.map.contains_key(&who) {
            return false;
        }
        let n = f64::from(self.per_minute);
        self.map.entry(who).or_insert_with(|| Bucket::new(now, n / 60.0, n)).take(now, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets() {
        let t = Instant::now();
        let s = Duration::from_secs;
        let mut b = Bucket::new(t, 2.0, 4.0);
        assert!((0..4).all(|_| b.take(t, 1.0)) && !b.take(t, 1.0));
        assert!(b.take(t + s(1), 2.0) && !b.take(t + s(1), 0.1));
        assert!(b.full(t + s(9)) && !b.has(t + s(9), 4.1));
        let mut m = Buckets::new(t, 3);
        assert!((0..3).all(|_| m.take(t, 'a')) && !m.take(t, 'a') && m.take(t, 'b'));
        assert!(m.take(t + s(20), 'a') && !m.take(t + s(20), 'a'));
        assert!(m.take(t + s(200), 'c') && m.map.len() == 1, "the full ones are forgotten");
    }

    #[test]
    fn owners() {
        let o = |s: &str| owner(s.parse().unwrap()).to_string();
        assert_eq!(o("2001:db8:1:2::3"), o("2001:db8:1:2:9::"));
        assert_ne!(o("2001:db8:1:2::3"), o("2001:db8:1:3::3"));
        assert_eq!(o("::ffff:1.2.3.4"), "1.2.3.4");
    }
}

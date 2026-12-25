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

/// The network an address is in. A customer of an IPv6 provider often has a whole /48, which is 65,536 `owner`s.
pub fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((v6.to_bits() >> 80 << 80).into()),
        v4 => v4,
    }
}

/// How many times one `owner`'s share a whole IPv6 network gets.
pub const NETWORK: usize = 4;

/// Answers per second, all together and to each address. Source addresses of UDP can be made up, so nothing is
/// kept for one: addresses share a fixed number of counters, by a hash that nobody outside can work out.
pub struct Answers {
    hash: std::collections::hash_map::RandomState,
    second: Instant,
    all: u32,
    each: Vec<u8>,
}

impl Answers {
    pub const ALL: u32 = 50_000;
    pub const EACH: u8 = 20;

    pub fn new(now: Instant) -> Answers {
        Answers { hash: Default::default(), second: now, all: 0, each: vec![0; 1 << 16] }
    }
    pub fn take(&mut self, now: Instant, to: IpAddr) -> bool {
        if now >= self.second + Duration::from_secs(1) {
            (self.second, self.all) = (now, 0);
            self.each.fill(0);
        }
        let i = std::hash::BuildHasher::hash_one(&self.hash, owner(to)) as usize % self.each.len();
        if self.all >= Self::ALL || self.each[i] >= Self::EACH {
            return false;
        }
        self.all += 1;
        self.each[i] += 1;
        true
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
    fn sweep(&mut self, now: Instant) {
        if now > self.swept + Duration::from_secs(60) {
            self.swept = now;
            self.map.retain(|_, b| !b.full(now));
        }
    }
    /// Whether `take` would say yes.
    pub fn has(&mut self, now: Instant, who: &K) -> bool {
        self.sweep(now);
        match self.map.get_mut(who) {
            Some(b) => b.has(now, 1.0),
            None => self.map.len() < REMEMBER && self.per_minute > 0,
        }
    }
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn take(&mut self, now: Instant, who: K) -> bool {
        self.sweep(now);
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
        assert!(m.has(t, &'a') && m.len() == 0, "asking costs nothing");
        assert!((0..3).all(|_| m.take(t, 'a')) && !m.take(t, 'a') && m.take(t, 'b'));
        assert!(!m.has(t, &'a') && m.has(t, &'b'));
        assert!(m.take(t + s(20), 'a') && !m.take(t + s(20), 'a'));
        assert!(m.take(t + s(200), 'c') && m.map.len() == 1, "the full ones are forgotten");
    }

    #[test]
    fn answers() {
        let t = Instant::now();
        let mut a = Answers::new(t);
        let ip = |n: u32| IpAddr::from(n.to_be_bytes());
        assert_eq!((0..100).filter(|_| a.take(t, ip(1))).count(), 20);
        // A flood from made-up addresses leaves most others their share.
        let flood = (0..100_000).filter(|n| a.take(t, ip(1000 + n % 30_000))).count();
        assert_eq!(flood, Answers::ALL as usize - 20);
        let mut a = Answers::new(t);
        assert_eq!((0..20_000).filter(|n| a.take(t, ip(1000 + n))).count(), 20_000);
        assert!((0..1000).filter(|n| a.take(t, ip(*n))).count() > 990);
        assert!((0..100).filter(|_| a.take(t + Duration::from_secs(1), ip(1))).count() == 20);
    }

    #[test]
    fn owners() {
        let o = |s: &str| owner(s.parse().unwrap()).to_string();
        assert_eq!(o("2001:db8:1:2::3"), o("2001:db8:1:2:9::"));
        assert_ne!(o("2001:db8:1:2::3"), o("2001:db8:1:3::3"));
        assert_eq!(o("::ffff:1.2.3.4"), "1.2.3.4");
        let n = |s: &str| network(s.parse().unwrap()).to_string();
        assert_eq!(n("2001:db8:1:2::3"), n("2001:db8:1:ffff::"));
        assert_ne!(n("2001:db8:1:2::3"), n("2001:db8:2:2::3"));
        assert_eq!(n("::ffff:1.2.3.4"), "1.2.3.4");
    }
}

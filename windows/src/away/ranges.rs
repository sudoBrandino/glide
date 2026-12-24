//! A set of numbers, kept as ranges `[from, to)` that neither overlap nor touch.
use std::collections::VecDeque;

#[derive(Default, Debug)]
pub struct RangeSet(VecDeque<(u64, u64)>);

impl RangeSet {
    pub fn add(&mut self, mut from: u64, mut to: u64) {
        if from >= to {
            return;
        }
        let first = self.0.partition_point(|r| r.1 < from);
        let end = self.0.partition_point(|r| r.0 <= to);
        if first < end {
            from = from.min(self.0[first].0);
            to = to.max(self.0[end - 1].1);
        }
        self.0.drain(first..end);
        self.0.insert(first, (from, to));
    }

    pub fn remove(&mut self, from: u64, to: u64) {
        if from >= to {
            return;
        }
        let first = self.0.partition_point(|r| r.1 <= from);
        let end = self.0.partition_point(|r| r.0 < to);
        if first >= end {
            return;
        }
        let (a, b) = (self.0[first].0, self.0[end - 1].1);
        self.0.drain(first..end);
        if to < b {
            self.0.insert(first, (to, b));
        }
        if a < from {
            self.0.insert(first, (a, from));
        }
    }

    /// The parts of `[from, to)` that aren't in the set.
    pub fn missing(&self, from: u64, to: u64) -> Vec<(u64, u64)> {
        let (mut at, mut out) = (from, Vec::new());
        for &(a, b) in self.0.range(self.0.partition_point(|r| r.1 <= from)..) {
            if a >= to {
                break;
            }
            if at < a {
                out.push((at, a));
            }
            at = at.max(b);
        }
        if at < to {
            out.push((at, to));
        }
        out
    }

    pub fn first(&self) -> Option<(u64, u64)> {
        self.0.front().copied()
    }
    pub fn newest(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.0.iter().rev().copied()
    }
    pub fn drop_first(&mut self) {
        self.0.pop_front();
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    /// How many numbers are in it.
    pub fn sum(&self) -> u64 {
        self.0.iter().map(|r| r.1 - r.0).sum()
    }
}

#[test]
fn a_range_set_is_a_set() {
    // Against a plain table of flags, with every operation on small numbers.
    let mut rnd = 7u32;
    let mut next = |n: u32| {
        rnd = rnd.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        u64::from((rnd >> 8) % n)
    };
    let (mut set, mut flags) = (RangeSet::default(), [false; 40]);
    for _ in 0..20_000 {
        let from = next(40);
        let to = (from + next(10)).min(40);
        let add = next(2) == 0;
        if add {
            set.add(from, to);
        } else {
            set.remove(from, to);
        }
        flags[from as usize..to as usize].fill(add);
        let got: Vec<u64> = set.newest().flat_map(|(a, b)| (a..b).rev()).collect();
        let want: Vec<u64> = (0..40).rev().filter(|i| flags[*i as usize]).collect();
        assert_eq!(got, want);
        assert!(set.0.iter().zip(set.0.iter().skip(1)).all(|(a, b)| a.1 < b.0), "{set:?}");
        let gaps: Vec<u64> = set.missing(5, 30).iter().flat_map(|&(a, b)| a..b).collect();
        assert_eq!(gaps, (5..30).filter(|i| !flags[*i as usize]).collect::<Vec<_>>());
        assert_eq!(set.sum(), want.len() as u64);
    }
}

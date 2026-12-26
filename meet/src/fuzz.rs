//! Seeded fuzzing of what strangers and clients can send, in the style of `windows/src/fuzz_tests.rs`.
//! `GLIDE_FUZZ_SEED` and `GLIDE_FUZZ_ITERS` reproduce or extend a run.
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

/// SplitMix64.
pub struct Rng(u64);

fn var(name: &str) -> Option<u64> {
    let v = std::env::var(name).ok().filter(|v| !v.trim().is_empty())?;
    Some(v.trim().parse().unwrap_or_else(|_| panic!("invalid {name} {v:?}")))
}

fn seed() -> u64 {
    static SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SEED.get_or_init(|| var("GLIDE_FUZZ_SEED").unwrap_or_else(|| std::hash::BuildHasher::hash_one(&std::collections::hash_map::RandomState::new(), 0)))
}

pub fn rounds() -> usize {
    var("GLIDE_FUZZ_ITERS").unwrap_or(3000) as usize
}

impl Rng {
    pub fn new(target: u64) -> Rng {
        Rng(seed() ^ target.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    pub fn mutate(&mut self, b: &[u8]) -> Vec<u8> {
        let mut b = b.to_vec();
        for _ in 0..=self.below(4) {
            let at = self.below(b.len());
            let n = (1 + self.below(16)).min(b.len() - at);
            match self.below(6) {
                0 if n > 0 => b[at] ^= 1 << self.below(8),
                1 if n > 0 => b[at] = [0, 1, 0x7F, 0x80, 0xFF, b' ', b',', b'\r', b'\n', b':'][self.below(10)],
                2 => b.truncate(at),
                3 => {
                    b.drain(at..at + n);
                }
                4 => {
                    let again = b[at..at + n].to_vec();
                    let to = self.below(b.len() + 1);
                    b.splice(to..to, again);
                }
                _ => {
                    let more: Vec<u8> = (0..1 + self.below(16)).map(|_| self.next() as u8).collect();
                    b.splice(at..at, more);
                }
            }
        }
        b
    }
}

/// Says what reproduces a failure before it goes on.
pub fn guard(input: &[u8], f: impl FnOnce()) {
    if let Err(e) = catch_unwind(AssertUnwindSafe(f)) {
        let hex: String = input.iter().map(|b| format!("{b:02x}")).collect();
        eprintln!("GLIDE_FUZZ_SEED={} input {hex}", seed());
        resume_unwind(e);
    }
}

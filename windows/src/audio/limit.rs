//! How often the other computer may change something that costs work here: a device that opens and closes, a line
//! in the log. Nobody does it that often who means it.

/// So many changes at once, …
const MOST: u64 = 20;
/// … and one more after each half second.
const EACH_US: u64 = 500_000;

/// The same as `Allowance` in mac/Sources/GlideCore/ViewerSound.swift.
#[derive(Clone, Copy, Debug, Default)]
pub struct Allowance {
    /// When all of it is there again.
    full_at_us: u64,
}

impl Allowance {
    /// Whether one more is all right now.
    pub fn take(&mut self, now_us: u64) -> bool {
        let from = self.full_at_us.max(now_us);
        if from - now_us > (MOST - 1) * EACH_US {
            return false;
        }
        self.full_at_us = from + EACH_US;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_at_once_and_then_slowly() {
        let mut a = Allowance::default();
        let count = |a: &mut Allowance, now| (0..100).filter(|_| a.take(now)).count();
        assert_eq!(count(&mut a, 0), 20);
        assert_eq!(count(&mut a, 499_999), 0);
        assert_eq!(count(&mut a, 1_000_000), 2);
        assert_eq!(count(&mut a, 60_000_000), 20);
    }
}

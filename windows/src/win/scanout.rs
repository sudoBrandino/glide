//! Present → scan-out timing from DXGI frame statistics (docs/LATENCY.md). The estimator is
//! platform-neutral (`crate::scanout`, unit-tested everywhere); this module adds the QPC reads
//! and the one-time QPC → `util::now_us()` calibration.

pub use crate::scanout::ScanoutClock;
use crate::scanout::midpoint;
use crate::util::now_us;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

fn qpc() -> i64 {
    let mut q = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut q);
    }
    q
}

impl Default for ScanoutClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanoutClock {
    pub fn new() -> ScanoutClock {
        let mut f = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        // Bracket now_us() between two QPC reads (sub-µs apart) and take the midpoint.
        let (mut best, mut base) = (i64::MAX, (0i64, 0u64));
        for _ in 0..5 {
            let a = qpc();
            let u = now_us();
            let b = qpc();
            if b - a < best {
                best = b - a;
                base = (midpoint(a, b), u);
            }
        }
        ScanoutClock::with_base(f, base.0, base.1)
    }
}

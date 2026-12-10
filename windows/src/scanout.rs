//! Present → scan-out timing from swap-chain frame statistics (docs/LATENCY.md).
//!
//! `IDXGISwapChain::GetFrameStatistics` reports the most recent present that reached the screen
//! (`PresentCount`, comparable with `GetLastPresentCount`) and the vblank count it was first
//! shown at (`PresentRefreshCount`), plus one (vblank count, QPC time) pair the OS sampled
//! (`SyncRefreshCount`, `SyncQPCTime`). The present's vblank time is therefore
//! `SyncQPCTime + (PresentRefreshCount − SyncRefreshCount) × refresh period`. The period is
//! measured from successive samples (falls back to the monitor's nominal rate). QPC times are
//! converted to `util::now_us()` with a one-time calibration (`win::scanout`).
//!
//! Platform-neutral so it is unit-tested on every host; the QPC reads live in `win::scanout`.

/// `DXGI_FRAME_STATISTICS` of the swap chain: the most recent present that reached the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStats {
    /// Present count (as `GetLastPresentCount`) of the last present that was displayed.
    pub present_count: u32,
    /// Vblank count at which it was first displayed.
    pub present_refresh_count: u32,
    /// Vblank count / QPC time at which the OS last sampled the vblank clock.
    pub sync_refresh_count: u32,
    pub sync_qpc: i64,
}

/// One frame-statistics query.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameStatsEvent {
    Stats(FrameStats),
    /// `DXGI_ERROR_FRAME_STATISTICS_DISJOINT`: the timing source changed (mode change, monitor
    /// switch, full-screen transition); earlier samples no longer describe the display.
    Disjoint,
}

/// Overflow-free midpoint of two QPC reads.
pub fn midpoint(a: i64, b: i64) -> i64 {
    a.midpoint(b)
}

/// The long baseline needs this many vblanks before it replaces the short-window estimate.
const LONG_MIN: i32 = 120;
/// The long baseline restarts after this many vblanks (bounds the averaging window).
const LONG_MAX: i32 = 10_000;
/// Short window (vblanks) used to notice a refresh-rate change quickly.
const WINDOW: i32 = 30;
/// A short-window period further than this (relative) from the estimate is a rate change.
const JUMP: f64 = 0.05;

pub struct ScanoutClock {
    freq: i64,
    qpc_base: i64,
    us_base: u64,
    /// (sync refresh count, QPC) where the long period baseline starts.
    anchor: Option<(u32, i64)>,
    /// (sync refresh count, QPC) where the current short window starts.
    window: Option<(u32, i64)>,
    period_qpc: Option<f64>,
    last_present: u32,
}

impl ScanoutClock {
    /// A clock whose QPC `qpc_base` (ticks at `freq` Hz) corresponds to `now_us()` = `us_base`.
    pub fn with_base(freq: i64, qpc_base: i64, us_base: u64) -> ScanoutClock {
        ScanoutClock { freq: freq.max(1), qpc_base, us_base, anchor: None, window: None, period_qpc: None, last_present: 0 }
    }

    /// QPC ticks → `now_us()` µs, in exact integer arithmetic (clamped at 0).
    pub fn qpc_to_us(&self, q: i64) -> u64 {
        let d = (i128::from(q) - i128::from(self.qpc_base)) * 1_000_000 / i128::from(self.freq);
        (i128::from(self.us_base) + d).clamp(0, i128::from(u64::MAX)) as u64
    }

    /// Measured refresh rate, Hz.
    pub fn refresh_hz(&self) -> Option<f64> {
        self.period_qpc.map(|p| self.freq as f64 / p)
    }

    /// The display's timing source changed (`FrameStatsEvent::Disjoint`): drop the period
    /// estimate and its baselines. Already reported presents stay reported.
    pub fn on_disjoint(&mut self) {
        self.anchor = None;
        self.window = None;
        self.period_qpc = None;
    }

    fn restart(&mut self, c: u32, q: i64) {
        self.anchor = Some((c, q));
        self.window = Some((c, q));
    }

    fn update_period(&mut self, c: u32, q: i64) {
        let (Some((c0, q0)), Some((cw, qw))) = (self.anchor, self.window) else {
            return self.restart(c, q);
        };
        // Both QPC values are > 0 (see `poll`), so these differences cannot overflow.
        let (dc, dq) = (c.wrapping_sub(c0) as i32, q - q0);
        let (wc, wq) = (c.wrapping_sub(cw) as i32, q - qw);
        if dc < 0 || wc < 0 || (dc > 0 && dq <= 0) {
            // Counter or clock went backwards: start over.
            return self.restart(c, q);
        }
        if wc >= WINDOW && wq > 0 {
            let p = wq as f64 / f64::from(wc);
            self.window = Some((c, q));
            if !self.period_qpc.is_some_and(|old| (p - old).abs() <= old * JUMP) {
                // First estimate, or the refresh rate changed (mode switch, monitor move): use
                // the short window now and restart the long baseline at this rate.
                self.period_qpc = Some(p);
                self.anchor = Some((c, q));
                return;
            }
        }
        if dc >= LONG_MIN && dq > 0 {
            // Long baselines average out sampling jitter.
            self.period_qpc = Some(dq as f64 / f64::from(dc));
            if dc > LONG_MAX {
                self.anchor = Some((c, q));
            }
        }
    }

    /// Feed one statistics sample. Returns (present count, vblank time in `now_us` µs) when a
    /// present we haven't reported yet reached the screen.
    pub fn poll(&mut self, s: FrameStats, nominal_hz: f64) -> Option<(u64, u64)> {
        if s.sync_qpc <= 0 {
            // No vblank sample yet (SyncQPCTime 0): nothing to anchor or time this present
            // against. Leave it unreported so a later valid sample reports it.
            return None;
        }
        self.update_period(s.sync_refresh_count, s.sync_qpc);
        if s.present_count == self.last_present {
            return None;
        }
        self.last_present = s.present_count;
        let period = self.period_qpc.unwrap_or(self.freq as f64 / nominal_hz.max(1.0));
        let dv = s.present_refresh_count.wrapping_sub(s.sync_refresh_count) as i32;
        // Only the small offset goes through f64; the large QPC value stays integral.
        let q = s.sync_qpc.saturating_add((f64::from(dv) * period).round() as i64);
        Some((u64::from(s.present_count), self.qpc_to_us(q)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQ: i64 = 10_000_000;

    fn stats(present: u32, present_vb: u32, sync_vb: u32, sync_qpc: i64) -> FrameStats {
        FrameStats { present_count: present, present_refresh_count: present_vb, sync_refresh_count: sync_vb, sync_qpc }
    }

    /// Feed `n` vblanks at `hz` starting at (count `c`, QPC `q`); returns the next (count, QPC).
    fn feed(clk: &mut ScanoutClock, present: &mut u32, c: u32, q: i64, hz: f64, n: u32) -> (u32, i64) {
        let period = FREQ as f64 / hz;
        for i in 0..n {
            *present += 1;
            let vb = c.wrapping_add(i);
            let qi = q + (f64::from(i) * period).round() as i64;
            clk.poll(stats(*present, vb, vb, qi), 60.0);
        }
        (c.wrapping_add(n), q + (f64::from(n) * period).round() as i64)
    }

    fn close(a: f64, b: f64, rel: f64) -> bool {
        (a - b).abs() <= b * rel
    }

    #[test]
    fn zero_sync_qpc_is_ignored_and_the_present_reported_later() {
        let mut clk = ScanoutClock::with_base(FREQ, 1_000, 0);
        assert_eq!(clk.poll(stats(5, 100, 100, 0), 60.0), None);
        assert!(clk.anchor.is_none(), "a zero QPC must not anchor the period");
        // The same present with a valid sample is still reported, at its vblank.
        assert_eq!(clk.poll(stats(5, 100, 100, 1_000 + 2 * FREQ), 60.0), Some((5, 2_000_000)));
        assert_eq!(clk.poll(stats(5, 100, 101, 1_000 + 2 * FREQ + 166_667), 60.0), None);
    }

    #[test]
    fn disjoint_drops_the_period_estimate() {
        let mut clk = ScanoutClock::with_base(FREQ, 0, 0);
        let mut pc = 0;
        feed(&mut clk, &mut pc, 0, FREQ, 60.0, 200);
        assert!(close(clk.refresh_hz().unwrap(), 60.0, 1e-4));
        clk.on_disjoint();
        assert_eq!(clk.refresh_hz(), None);
        assert!(clk.anchor.is_none() && clk.window.is_none());
        // The new display runs at 144 Hz with an unrelated vblank counter; the estimate is built
        // from samples after the disjoint only.
        feed(&mut clk, &mut pc, 7_000_000, 50 * FREQ, 144.0, WINDOW as u32 + 1);
        assert!(close(clk.refresh_hz().unwrap(), 144.0, 1e-3), "{:?}", clk.refresh_hz());
    }

    #[test]
    fn adapts_from_60_to_144_hz_within_a_few_windows() {
        let mut clk = ScanoutClock::with_base(FREQ, 0, 0);
        let mut pc = 0;
        let (c, q) = feed(&mut clk, &mut pc, 0, FREQ, 60.0, 600);
        assert!(close(clk.refresh_hz().unwrap(), 60.0, 1e-4));
        // No disjoint reported (e.g. statistics weren't polled across the switch).
        let (c, q) = feed(&mut clk, &mut pc, c, q, 144.0, 3 * WINDOW as u32);
        assert!(close(clk.refresh_hz().unwrap(), 144.0, 1e-3), "{:?}", clk.refresh_hz());
        // And the long baseline then settles on 144 Hz, not a 60/144 mix.
        feed(&mut clk, &mut pc, c, q, 144.0, 400);
        assert!(close(clk.refresh_hz().unwrap(), 144.0, 1e-4), "{:?}", clk.refresh_hz());
    }

    #[test]
    fn vblank_counts_wrap_around_u32() {
        let mut clk = ScanoutClock::with_base(FREQ, 0, 0);
        let period = FREQ / 100; // 100 Hz nominal, exact in ticks
        let q = 100 * FREQ;
        // Presented 3 vblanks after the sync sample, across the u32 wrap.
        let r = clk.poll(stats(1, 1, u32::MAX - 1, q), 100.0).unwrap();
        assert_eq!(r, (1, clk.qpc_to_us(q + 3 * period)));
        // Presented 3 vblanks before the sync sample, across the wrap the other way.
        let r = clk.poll(stats(2, u32::MAX, 2, q + 6 * period), 100.0).unwrap();
        assert_eq!(r, (2, clk.qpc_to_us(q + 3 * period)));
        // Sync counter wrapping between samples doesn't reset the period baseline.
        let mut clk = ScanoutClock::with_base(FREQ, 0, 0);
        let mut pc = 0;
        feed(&mut clk, &mut pc, u32::MAX - 60, FREQ, 60.0, 200);
        assert!(close(clk.refresh_hz().unwrap(), 60.0, 1e-4));
    }

    #[test]
    fn midpoint_and_conversion_do_not_overflow_or_lose_precision() {
        assert_eq!(midpoint(i64::MAX - 10, i64::MAX - 2), i64::MAX - 6);
        assert_eq!(midpoint(3, 8), 5);
        assert_eq!(midpoint(i64::MIN, i64::MAX), 0);
        // Large QPC and µs bases: exact integer conversion, no f64 rounding.
        let qb = 1i64 << 60;
        let ub = (1u64 << 62) + 1;
        let clk = ScanoutClock::with_base(FREQ, qb, ub);
        assert_eq!(clk.qpc_to_us(qb + 10_000_001), ub + 1_000_000);
        assert_eq!(clk.qpc_to_us(qb - 10), ub - 1);
        assert_eq!(clk.qpc_to_us(i64::MAX), ub + ((i64::MAX - qb) / 10) as u64);
        assert_eq!(ScanoutClock::with_base(FREQ, i64::MAX, 5).qpc_to_us(i64::MIN), 0);
    }
}

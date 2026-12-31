//! What to ask the host for when this computer can't decode the video as fast as it comes: fewer
//! pictures first, because text stays sharp and a Mac keeps the size of its desktop, then smaller
//! ones. And back again once there is room. Nobody has to choose anything.

use std::time::{Duration, Instant};

/// What the host is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    pub fps: u8,
    /// At most this wide. None = as the window.
    pub width: Option<u32>,
}

/// Fewer pictures than this look broken.
const SLOWEST: u8 = 30;
const RATES: [u8; 4] = [120, 60, 45, SLOWEST];
const WIDTHS: [u32; 3] = [1920, 1600, 1280];
/// Busier than this is too busy: pictures wait for each other. The stats overlay says so too.
pub const BEHIND: f64 = 0.9;
/// How long it has to be: a program starting is no reason.
const BEHIND_FOR: u32 = 3;
/// How busy a level may be expected to get when going down to it, and when going up to it.
const DOWN_TO: f64 = 0.75;
const UP_TO: f64 = 0.6;
/// Below that many pictures a second, how long one takes says too little.
const ENOUGH: u64 = 10;
/// How much moving picture has to go well before trying more: at first, and at most. It doubles each
/// time more turned out to be too much.
const CALM_FOR: Duration = Duration::from_secs(10);
const CALM_MAX: Duration = Duration::from_secs(600);
/// More turned out to be too much if it fell behind this soon.
const RELAPSE: Duration = Duration::from_secs(60);
/// Pictures the host sent before it heard of a change don't count.
const SETTLE: Duration = Duration::from_secs(2);
const EVERY: Duration = Duration::from_secs(1);
/// What one processor core decodes in a second, in pixels, with some room left; and a window's picture,
/// which is no larger on a computer without a graphics card for it.
const CORE: u64 = 100_000_000;
const PICTURE: u64 = 1920 * 1080;

/// Since the connection began.
#[derive(Clone, Copy, Debug, Default)]
pub struct Totals {
    /// Decoded, and the time that took, with showing them.
    pub pictures: u64,
    pub busy: Duration,
    /// How often too many waited, and were skipped up to the next keyframe. Until that comes there is
    /// nothing to do, so a computer that can't keep up isn't busy all the time.
    pub skips: u64,
}

pub struct Pace {
    /// From the best to the lightest.
    levels: Vec<Level>,
    at: usize,
    since: Instant,
    settled: Instant,
    /// Totals at the last look.
    last: Totals,
    behind: u32,
    calm: Duration,
    calm_for: Duration,
    went_up: Option<Instant>,
    /// As many windows show video, each with a decoder and a pace of its own.
    windows: usize,
}

impl Pace {
    pub fn new(fps: u8, now: Instant) -> Pace {
        let mut levels = vec![Level { fps, width: None }];
        levels.extend(RATES.iter().filter(|&&r| r < fps).map(|&fps| Level { fps, width: None }));
        levels.extend(WIDTHS.map(|w| Level { fps: fps.min(SLOWEST), width: Some(w) }));
        Pace { levels, at: 0, since: now, settled: now, last: Totals::default(), behind: 0, calm: Duration::ZERO, calm_for: CALM_FOR, went_up: None, windows: 1 }
    }

    pub fn level(&self) -> Level {
        self.levels[self.at]
    }

    /// So many windows are decoded by the processor now, on `cores`. When there are more than before and
    /// that is too much for them, it starts with fewer pictures instead of waiting until all are behind.
    /// Says what to ask for when that changes.
    pub fn share(&mut self, windows: usize, cores: usize, now: Instant) -> Option<Level> {
        if std::mem::replace(&mut self.windows, windows) >= windows {
            return None;
        }
        let fits = |l: &Level| windows as u64 * PICTURE * l.fps as u64 <= cores as u64 * CORE;
        let full = self.levels.iter().take_while(|l| l.width.is_none()).count();
        let to = self.levels[..full].iter().position(fits).unwrap_or(full - 1);
        if to > self.at { self.go(to, now) } else { None }
    }

    /// Looks how it goes, once a second. `width` is the window's. Says what to ask for when that changes.
    pub fn look(&mut self, now: Instant, totals: Totals, width: u32) -> Option<Level> {
        let passed = now.saturating_duration_since(self.since);
        if passed < EVERY {
            return None;
        }
        let last = std::mem::replace(&mut self.last, totals);
        let (n, took) = (totals.pictures.saturating_sub(last.pictures), totals.busy.saturating_sub(last.busy));
        self.since = now;
        if n == 0 || now < self.settled {
            return None;
        }
        let each = took.as_secs_f64() / n as f64;
        let slow = self.expected(self.at, each, width) > BEHIND;
        if took.as_secs_f64() / passed.as_secs_f64() > BEHIND || slow && totals.skips > last.skips {
            self.behind += 1;
            self.calm = Duration::ZERO;
            if self.behind >= BEHIND_FOR && self.at + 1 < self.levels.len() {
                let lighter = self.at + 1..self.levels.len();
                let to = lighter.clone().find(|&i| self.expected(i, each, width) <= DOWN_TO).unwrap_or(lighter.end - 1);
                if self.went_up.take().is_some_and(|t| now.saturating_duration_since(t) < RELAPSE) {
                    self.calm_for = (self.calm_for * 2).min(CALM_MAX);
                }
                return self.go(to, now);
            }
            return None;
        }
        if slow {
            return None; // it could get worse, or was just waiting for a keyframe
        }
        self.behind = 0;
        // The next level that is more: a limit wider than the window is none.
        let more = (0..self.at).rev().find(|&i| self.expected(i, each, width) > self.expected(self.at, each, width));
        let up = more.filter(|_| n >= ENOUGH)?;
        if self.expected(up, each, width) > UP_TO {
            self.calm = Duration::ZERO;
            return None;
        }
        self.calm += passed;
        if self.calm < self.calm_for {
            return None;
        }
        self.went_up = Some(now);
        self.go(up, now)
    }

    fn go(&mut self, to: usize, now: Instant) -> Option<Level> {
        (self.at, self.behind, self.calm) = (to, 0, Duration::ZERO);
        self.settled = now + SETTLE;
        Some(self.level())
    }

    /// How busy level `i` would be when everything moves, if a picture takes `each` seconds now.
    fn expected(&self, i: usize, each: f64, width: u32) -> f64 {
        let area = |l: Level| (l.width.unwrap_or(u32::MAX).min(width.max(1)) as f64).powi(2);
        each * self.levels[i].fps as f64 * area(self.levels[i]) / area(self.level())
    }
}

/// `size` made at most `width` wide, in its shape. Even numbers, as video wants.
pub fn at_most((w, h): (u16, u16), width: Option<u32>) -> (u16, u16) {
    match width {
        Some(max) if (max as u16) < w => (max as u16 & !1, ((h as u32 * max / w as u32) as u16 & !1).max(crate::view_size::MIN_H as u16)),
        _ => (w, h),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A computer that needs `ms(width)` per picture, and a host that sends as many as it's asked for.
    struct Sim {
        pace: Pace,
        now: Instant,
        totals: Totals,
        width: u32,
        changes: Vec<Level>,
    }

    impl Sim {
        fn new(fps: u8, width: u32) -> Sim {
            let now = Instant::now();
            Sim { pace: Pace::new(fps, now), now, totals: Totals::default(), width, changes: vec![] }
        }

        fn run(&mut self, seconds: u32, moving: u64, ms: impl Fn(u32) -> f64) {
            for _ in 0..seconds {
                let l = self.pace.level();
                let each = ms(l.width.unwrap_or(u32::MAX).min(self.width));
                let (comes, can) = ((l.fps as u64).min(moving), (1000.0 / each) as u64);
                // Too many: it skips some, and waits half of the time for a keyframe.
                let n = if comes > can { can / 2 } else { comes };
                self.totals.skips += (comes > can) as u64;
                self.totals.pictures += n;
                self.totals.busy += Duration::from_secs_f64(n as f64 * each / 1000.0);
                self.now += EVERY;
                self.changes.extend(self.pace.look(self.now, self.totals, self.width));
            }
        }
    }

    fn at(fps: u8, width: Option<u32>) -> Level {
        Level { fps, width }
    }

    #[test]
    fn fast_enough_stays_as_it_is() {
        let mut s = Sim::new(60, 2560);
        s.run(300, 60, |_| 12.0);
        assert_eq!(s.changes, []);
    }

    #[test]
    fn a_short_hitch_changes_nothing() {
        let mut s = Sim::new(60, 1920);
        for _ in 0..5 {
            s.run(2, 60, |_| 40.0);
            s.run(5, 60, |_| 5.0);
        }
        assert_eq!(s.changes, []);
    }

    #[test]
    fn fewer_pictures_first_then_smaller_ones() {
        let mut s = Sim::new(60, 1920);
        s.run(30, 60, |_| 20.0);
        assert_eq!(s.changes, [at(30, None)]);
        // 60 ms at 1920 wide, less for smaller ones. 1920 isn't smaller than the window: left out.
        let mut s = Sim::new(60, 1920);
        s.run(60, 60, |w| 60.0 * (w as f64 / 1920.0).powi(2));
        assert_eq!(s.changes, [at(30, Some(1280))], "at once, not step by step");
    }

    #[test]
    fn a_fast_monitor_goes_down_only_as_far_as_needed() {
        let mut s = Sim::new(240, 2560);
        s.run(30, 240, |_| 6.0);
        assert_eq!(s.changes, [at(120, None)]);
    }

    #[test]
    fn back_up_when_there_is_room_and_less_often_when_there_is_not() {
        let mut s = Sim::new(60, 1920);
        s.run(10, 60, |_| 20.0);
        assert_eq!(s.pace.level(), at(30, None));
        s.run(60, 60, |_| 4.0);
        assert_eq!(s.pace.level(), at(60, None), "something else kept the computer busy, and stopped");
        let mut s = Sim::new(60, 1920);
        s.run(10, 60, |_| 80.0);
        s.run(120, 60, |_| 2.0);
        let up = [at(30, Some(1280)), at(30, Some(1600)), at(30, Some(1920)), at(45, None), at(60, None)];
        assert_eq!(s.changes, up, "no step that changes nothing");

        // Quick while little changes, slow at the higher rate: it doesn't go back and forth for ever.
        let mut s = Sim::new(60, 1920);
        s.run(10, 60, |_| 20.0);
        s.changes.clear();
        for _ in 0..60 {
            s.run(20, 60, |_| 4.0);
            s.run(10, 60, |_| 20.0);
        }
        assert!(s.changes.len() < 20, "{} changes in half an hour", s.changes.len());
    }

    #[test]
    fn several_windows_start_with_what_the_processor_can_do() {
        let now = Instant::now();
        let start = |windows, cores| {
            let mut p = Pace::new(60, now);
            p.share(windows, cores, now);
            p.level()
        };
        assert_eq!(start(1, 1), at(60, None), "one window finds out by itself, as always");
        assert_eq!((start(2, 4), start(2, 2), start(3, 2)), (at(60, None), at(45, None), at(30, None)));
        assert_eq!(start(8, 2), at(30, None), "smaller pictures only when that turns out to be too much");
        // Another window: fewer pictures. One less: it finds out itself that there is room again.
        let mut p = Pace::new(60, now);
        assert_eq!(p.share(3, 2, now), Some(at(30, None)));
        assert_eq!((p.share(3, 2, now), p.share(4, 2, now), p.share(1, 2, now)), (None, None, None));
        let mut s = Sim::new(60, 1920);
        s.pace.share(3, 2, s.now);
        s.run(60, 60, |_| 5.0);
        assert_eq!(s.pace.level(), at(60, None));
        // It never asks for more than before.
        let mut s = Sim::new(60, 1920);
        s.run(10, 60, |_| 80.0);
        let l = s.pace.level();
        assert_eq!((s.pace.share(2, 2, s.now), s.pace.level()), (None, l));
    }

    #[test]
    fn smaller_sizes_keep_the_shape() {
        assert_eq!(at_most((1920, 1080), Some(1280)), (1280, 720));
        assert_eq!(at_most((1920, 1033), Some(1600)), (1600, 860));
        assert_eq!(at_most((1200, 1000), Some(1280)), (1200, 1000));
        assert_eq!(at_most((3840, 2160), None), (3840, 2160));
        assert_eq!(at_most((7680, 400), Some(1280)).1, 360, "no less than hosts take");
    }

    #[test]
    fn a_still_picture_says_nothing() {
        let mut s = Sim::new(60, 1920);
        s.run(10, 60, |_| 20.0);
        s.changes.clear();
        s.run(600, 2, |_| 4.0);
        assert_eq!(s.changes, []);
    }
}

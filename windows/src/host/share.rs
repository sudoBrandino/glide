//! How the displays of one session share the encoder and the network (docs/PROTOCOL.md §13, *Limits*
//! and *When it gets tight*). The stream the user works on goes first: the others get what is left of
//! the pixel budget, and slow down step by step while the first one comes up short.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// No stream gets less than this.
pub const MIN_FPS: u32 = 5;
pub const MIN_KBPS: u32 = 2000;
/// Each step halves the others' frame rate and bitrate.
const MAX_STEP: u32 = 3;
/// The stream in use is judged this often.
const WINDOW: Duration = Duration::from_millis(500);
/// Calm for this long: one step back. Doubled each time that brings the shortage back at once.
const CALM: Duration = Duration::from_secs(5);
const CALM_MAX: Duration = Duration::from_secs(60);

/// What one stream may use now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    pub fps: u32,
    /// The bitrate is halved this many times.
    pub step: u32,
}

impl Limit {
    pub fn kbps(&self, full: u32) -> u32 {
        (full >> self.step).max(MIN_KBPS.min(full))
    }
}

#[derive(Clone, Copy)]
struct Stream {
    pixels: u64,
    fps: u32,
}

impl Stream {
    fn need(&self) -> u64 {
        self.pixels * u64::from(self.fps)
    }
}

struct State {
    streams: BTreeMap<u8, Stream>,
    focus: u8,
    tight: Tight,
}

/// The streams that send now.
pub struct Share {
    /// Encoded pixels per second for all of them.
    budget: u64,
    state: Mutex<State>,
}

impl Share {
    pub fn new(budget: u64) -> Share {
        Share { budget, state: Mutex::new(State { streams: BTreeMap::new(), focus: 0, tight: Tight::new(Instant::now()) }) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `stream` encodes pictures of this size, up to `fps` of them each second.
    pub fn set(&self, stream: u8, width: u32, height: u32, fps: u32) {
        self.state().streams.insert(stream, Stream { pixels: u64::from(width) * u64::from(height), fps });
    }

    pub fn remove(&self, stream: u8) {
        self.state().streams.remove(&stream);
    }

    pub fn focus(&self, stream: u8) {
        self.state().focus = stream;
    }

    /// Whether one more stream leaves every one of them `MIN_FPS`, next to the biggest at full rate.
    pub fn fits(&self, width: u32, height: u32) -> bool {
        let s = self.state();
        let least = |pixels: u64| pixels * u64::from(MIN_FPS);
        let new = u64::from(width) * u64::from(height);
        let all: u64 = s.streams.values().map(|s| least(s.pixels)).sum::<u64>() + least(new);
        let first = s.streams.values().map(|s| s.need().saturating_sub(least(s.pixels))).max().unwrap_or(0);
        all + first <= self.budget
    }

    pub fn limit(&self, stream: u8, fps: u32) -> Limit {
        let s = self.state();
        let first = s.first();
        if first == Some(stream) || s.streams.len() < 2 {
            let pixels = s.streams.get(&stream).map_or(1, |s| s.pixels.max(1));
            return Limit { fps: fps.min((self.budget / pixels) as u32).max(MIN_FPS), step: 0 };
        }
        let used = first.and_then(|f| s.streams.get(&f)).map_or(0, Stream::need);
        let others: u64 = s.streams.iter().filter(|(k, _)| Some(**k) != first).map(|(_, s)| s.pixels).sum();
        let left = self.budget.saturating_sub(used) / others.max(1);
        let fps = fps.min(left.min(u64::from(u32::MAX)) as u32);
        Limit { fps: (fps >> s.tight.step).max(MIN_FPS), step: s.tight.step }
    }

    /// How the latest picture of `stream` fared: `short` = it had to wait for the network or the
    /// encoder, None = there is no new one. Counts only for the stream in use, and only while there
    /// are others.
    pub fn note(&self, stream: u8, short: Option<bool>, now: Instant) {
        let mut s = self.state();
        if s.streams.len() < 2 {
            s.tight = Tight::new(now);
        } else if s.first() == Some(stream) {
            s.tight.note(short, now);
        }
    }
}

impl State {
    /// The stream in use, or the first one while that is closed.
    fn first(&self) -> Option<u8> {
        self.streams.contains_key(&self.focus).then_some(self.focus).or_else(|| self.streams.keys().next().copied())
    }
}

/// Turns single pictures into steps.
struct Tight {
    step: u32,
    window: Instant,
    seen: u32,
    short: u32,
    /// No short window since.
    calm: Instant,
    wait: Duration,
    /// The last step back.
    eased: Option<Instant>,
}

impl Tight {
    fn new(now: Instant) -> Tight {
        Tight { step: 0, window: now, seen: 0, short: 0, calm: now, wait: CALM, eased: None }
    }

    fn note(&mut self, short: Option<bool>, now: Instant) {
        self.seen += u32::from(short.is_some());
        self.short += u32::from(short == Some(true));
        if now.saturating_duration_since(self.window) < WINDOW {
            return;
        }
        // One late picture is nothing; a quarter of them is a shortage.
        let tight = self.short >= 2 && self.short * 4 >= self.seen;
        (self.window, self.seen, self.short) = (now, 0, 0);
        if tight {
            self.step = (self.step + 1).min(MAX_STEP);
            if self.eased.take().is_some_and(|t| now.saturating_duration_since(t) < CALM) {
                self.wait = (self.wait * 2).min(CALM_MAX);
            }
            self.calm = now;
        } else if self.step > 0 && now.saturating_duration_since(self.calm) >= self.wait {
            self.step -= 1;
            (self.calm, self.eased) = (now, Some(now));
        } else if self.step == 0 && now.saturating_duration_since(self.calm) >= CALM_MAX {
            self.wait = CALM;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UHD: (u32, u32) = (3840, 2160);

    fn share(budget: u64, streams: u8) -> Share {
        let s = Share::new(budget);
        for i in 0..streams {
            s.set(i, UHD.0, UHD.1, 60);
        }
        s
    }

    #[test]
    fn alone_a_stream_gets_everything() {
        let s = share(2_000_000_000, 1);
        assert_eq!(s.limit(0, 144), Limit { fps: 144, step: 0 });
        let t = Instant::now();
        for i in 0..1000 {
            s.note(0, Some(true), t + Duration::from_millis(i * 16));
        }
        assert_eq!(s.limit(0, 144), Limit { fps: 144, step: 0 });
    }

    #[test]
    fn the_stream_in_use_goes_first_and_the_rest_is_shared() {
        let pixels = u64::from(UHD.0) * u64::from(UHD.1);
        // Enough for one at 60 and 40 more.
        let s = share(pixels * 100, 3);
        assert_eq!([0, 1, 2].map(|i| s.limit(i, 60).fps), [60, 20, 20]);
        s.focus(2);
        assert_eq!([0, 1, 2].map(|i| s.limit(i, 60).fps), [20, 20, 60]);
        // The window in use was closed: some other one is first until the viewer says which.
        s.remove(2);
        assert_eq!([0, 1].map(|i| s.limit(i, 60).fps), [60, 40]);
        s.set(1, 1280, 720, 60);
        assert_eq!(s.limit(1, 60).fps, 60);
    }

    #[test]
    fn the_budget_refuses_a_stream_that_would_starve_the_others() {
        let pixels = u64::from(UHD.0) * u64::from(UHD.1);
        let s = share(pixels * 70, 1);
        assert!(s.fits(UHD.0, UHD.1), "65 fps");
        s.set(1, UHD.0, UHD.1, 60);
        assert!(s.fits(UHD.0, UHD.1), "70 fps");
        s.set(2, UHD.0, UHD.1, 60);
        assert!(!s.fits(UHD.0, UHD.1), "75 fps");
        assert!(!s.fits(1920, 1080));
        assert_eq!([1, 2].map(|i| s.limit(i, 60).fps), [5, 5]);
    }

    /// Feeds pictures at 60 fps for `secs`; `short` says which of them waited.
    fn run(s: &Share, t: &mut Instant, secs: u64, short: impl Fn(u64) -> bool) {
        for i in 0..secs * 60 {
            *t += Duration::from_micros(16_667);
            s.note(0, Some(short(i)), *t);
        }
    }

    #[test]
    fn the_others_slow_down_while_the_one_in_use_is_short() {
        let s = share(u64::MAX, 2);
        let mut t = Instant::now();
        run(&s, &mut t, 10, |i| i % 20 == 0);
        assert_eq!(s.limit(1, 60), Limit { fps: 60, step: 0 }, "now and then a late one");
        run(&s, &mut t, 1, |_| true);
        assert_eq!(s.limit(1, 60), Limit { fps: 15, step: 2 });
        run(&s, &mut t, 3, |_| true);
        assert_eq!(s.limit(1, 60), Limit { fps: 7, step: 3 });
        assert_eq!(s.limit(1, 30).fps, 5, "never less");
        assert_eq!(s.limit(0, 60), Limit { fps: 60, step: 0 });
        assert_eq!(s.limit(1, 60).kbps(80_000), 10_000);
        assert_eq!(s.limit(1, 60).kbps(8_000), 2_000);
        assert_eq!(s.limit(1, 60).kbps(1_000), 1_000, "the viewer asked for less");
        // What the others report changes nothing.
        s.note(1, Some(true), t);
        run(&s, &mut t, 6, |_| false);
        assert_eq!(s.limit(1, 60).step, 2);
        // Nothing new on the display in use: that is calm too.
        for _ in 0..220 {
            t += Duration::from_millis(50);
            s.note(0, None, t);
        }
        assert_eq!(s.limit(1, 60).step, 0);
    }

    #[test]
    fn a_step_back_that_fails_is_tried_less_often() {
        let s = share(u64::MAX, 2);
        let mut t = Instant::now();
        let mut tries = vec![];
        run(&s, &mut t, 1, |_| true);
        let step = |s: &Share| s.limit(1, 60).step;
        for _ in 0..4 {
            let (from, was) = (t, step(&s));
            while step(&s) == was {
                run(&s, &mut t, 1, |_| false);
            }
            tries.push((t - from).as_secs_f32().round() as u32);
            run(&s, &mut t, 1, |_| true);
        }
        assert!(tries.windows(2).all(|w| w[1] >= w[0] * 3 / 2), "{tries:?}");
        // Both at full rate again after a long calm.
        run(&s, &mut t, 300, |_| false);
        assert_eq!(step(&s), 0);
    }
}

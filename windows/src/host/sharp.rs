//! Hybrid mode's decisions (PROTOCOL.md §3.1), without anything platform-specific: which areas a
//! base frame updates, when the screen has settled enough for a sharp (4:4:4) picture, and what
//! happens when one can't be made. `session` asks; the platform's `Pipeline` does the work.
//!
//! - Every captured picture says where it differs from the one before it. Those areas travel with
//!   the picture into the base encoder and come out as the rects of its frame, however late that is
//!   and whether or not a picture was skipped.
//! - Large changes are sharpened once they stop (`SETTLED`). Small ones (a spinner, a caret, typing)
//!   don't hold that up. By themselves they are sharpened when they have added up, or have been over
//!   for a while: a caret that blinks for ever never is.
//! - A sharp picture may take its time. What changes meanwhile is sent once more after it, because
//!   it covers the whole canvas; after a large change it isn't sent at all.

use crate::protocol::Rect;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The screen has been still this long after a large change.
const SETTLED: Duration = Duration::from_millis(200);
/// Small changes that added up are sharpened after this long without another one …
const SMALL_QUIET: Duration = Duration::from_secs(1);
/// … and this long after the last sharp picture.
const SMALL_AFTER: Duration = Duration::from_secs(3);
/// The same for any small change, however little it was.
const REST_QUIET: Duration = Duration::from_secs(2);
const REST_AFTER: Duration = Duration::from_secs(10);
/// Rects reach this far beyond what changed: scaling and the codec's filters blur edges.
const PAD: u32 = 8;
/// §3.1: rect edges are multiples of this, or the picture's edge.
const ALIGN: u32 = 16;
/// More rects than this, or more than half of the picture: a full update.
const MAX_RECTS: usize = 64;
/// More pictures than this in the encoder: it doesn't say which one a frame shows.
const MAX_SUBMITTED: usize = 32;

/// Why there is no sharp picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoSharp {
    /// The card has no encoder session (or memory) left: other programs or displays have them. That
    /// may change any time, and says nothing against this encoder.
    Busy(String),
    /// The encoder doesn't start or failed. The pipeline makes a new one for the next try.
    Failed(String),
}

/// Areas of the picture, in encoded pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Areas {
    Everything,
    Rects(Vec<Rect>),
}

impl Areas {
    const NONE: Areas = Areas::Rects(Vec::new());

    fn is_empty(&self) -> bool {
        matches!(self, Areas::Rects(r) if r.is_empty())
    }

    fn add(&mut self, other: Areas) {
        match (&mut *self, other) {
            (Areas::Rects(a), Areas::Rects(b)) if a.len() + b.len() <= 4 * MAX_RECTS => a.extend(b),
            (_, b) if b.is_empty() => {}
            _ => *self = Areas::Everything,
        }
    }

    fn area(&self) -> Option<u64> {
        match self {
            Areas::Everything => None,
            Areas::Rects(r) => Some(r.iter().map(|r| u64::from(r.w) * u64::from(r.h)).sum()),
        }
    }
}

/// `changed`, padded, aligned and merged for a frame of `size`; None = a full update.
fn patch(changed: &[Rect], size: (u32, u32)) -> Option<Vec<Rect>> {
    let (w, h) = size;
    // Edges: left, top, right, bottom.
    let mut out: Vec<[u32; 4]> = Vec::new();
    for r in changed {
        let (x, y) = (u32::from(r.x), u32::from(r.y));
        let down = |v: u32| v.saturating_sub(PAD) / ALIGN * ALIGN;
        let up = |v: u32, end: u32| (v + PAD).next_multiple_of(ALIGN).min(end);
        let mut n = [down(x), down(y), up(x + u32::from(r.w), w), up(y + u32::from(r.h), h)];
        if r.w == 0 || r.h == 0 || n[0] >= n[2] || n[1] >= n[3] {
            continue;
        }
        // Each merge can reach another one.
        while let Some(i) = out.iter().position(|o| o[0] < n[2] && n[0] < o[2] && o[1] < n[3] && n[1] < o[3]) {
            let o = out.swap_remove(i);
            n = [n[0].min(o[0]), n[1].min(o[1]), n[2].max(o[2]), n[3].max(o[3])];
        }
        out.push(n);
    }
    let area: u64 = out.iter().map(|r| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1])).sum();
    if out.len() > MAX_RECTS || area * 2 > u64::from(w) * u64::from(h) {
        return None;
    }
    Some(out.into_iter().map(|[l, t, r, b]| Rect { x: l as u16, y: t as u16, w: (r - l) as u16, h: (b - t) as u16 }).collect())
}

/// Areas of a captured picture (left, top, right, bottom) in one of another size, rounded outwards.
pub fn scaled(boxes: &[(u32, u32, u32, u32)], from: (u32, u32), to: (u32, u32)) -> Vec<Rect> {
    let axis = |a: u32, b: u32, from: u32, to: u32| {
        let (from, to) = (u64::from(from.max(1)), u64::from(to));
        let start = (u64::from(a) * to / from).min(to);
        let end = (u64::from(b) * to).div_ceil(from).min(to);
        (start as u16, end.saturating_sub(start) as u16)
    };
    let rect = |&(l, t, r, b): &(u32, u32, u32, u32)| {
        let ((x, w), (y, h)) = (axis(l, r, from.0, to.0), axis(t, b, from.1, to.1));
        Rect { x, y, w, h }
    };
    boxes.iter().map(rect).collect()
}

/// When a failed sharp picture is tried again (as the Mac's `SharpRetryPolicy`).
#[derive(Debug, Default)]
struct Retry {
    failures: u32,
    not_before: Option<Instant>,
}

impl Retry {
    const FIRST: Duration = Duration::from_millis(250);
    const LONGEST: Duration = Duration::from_secs(30);
    /// So many failures in a row: a long pause.
    const GIVE_UP: u32 = 8;
    const PAUSE: Duration = Duration::from_secs(300);
    const BUSY: Duration = Duration::from_secs(10);

    fn failed(&mut self, why: &NoSharp, now: Instant) {
        let wait = match why {
            NoSharp::Busy(_) => Retry::BUSY,
            NoSharp::Failed(_) => {
                self.failures += 1;
                if self.failures >= Retry::GIVE_UP {
                    self.failures = 0;
                    Retry::PAUSE
                } else {
                    (Retry::FIRST * (1 << (self.failures - 1))).min(Retry::LONGEST)
                }
            }
        };
        self.not_before = Some(now + wait);
    }
}

/// A sharp picture is being made.
struct Asked {
    /// Changes captured since then.
    since: Areas,
    /// One of them was large: the picture shows what is gone.
    outdated: bool,
}

/// What to do with a finished sharp picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finished {
    /// `patch`: encode the latest picture again after it, for what changed meanwhile.
    Send { patch: bool },
    Drop,
}

/// Hybrid mode of one stream.
pub struct Hybrid {
    size: (u32, u32),
    /// Changes since the last picture that went into the base encoder.
    waiting: Areas,
    /// What is in the base encoder: capture time and changes.
    submitted: VecDeque<(u64, Areas)>,
    /// A large change, or a full update, that isn't sharpened yet: when the last one came.
    large: Option<Instant>,
    /// The same for small changes, and their area.
    small: Option<Instant>,
    small_area: u64,
    last: Option<Instant>,
    asked: Option<Asked>,
    retry: Retry,
}

impl Hybrid {
    pub fn new(size: (u32, u32)) -> Hybrid {
        Hybrid {
            size,
            waiting: Areas::Everything,
            submitted: VecDeque::new(),
            large: None,
            small: None,
            small_area: 0,
            last: None,
            asked: None,
            retry: Retry::default(),
        }
    }

    /// The encoders were set up again: the viewer starts with an empty canvas.
    pub fn reset(&mut self, size: (u32, u32)) {
        let retry = std::mem::take(&mut self.retry);
        *self = Hybrid { retry, ..Hybrid::new(size) };
    }

    fn pixels(&self) -> u64 {
        u64::from(self.size.0) * u64::from(self.size.1)
    }

    /// A new picture, and where it differs from the one before it. None = perhaps everywhere.
    pub fn captured(&mut self, changed: Option<Vec<Rect>>, now: Instant) {
        let changed = changed.map_or(Areas::Everything, Areas::Rects);
        let large = changed.area().is_none_or(|a| a * 20 > self.pixels());
        if large {
            self.large = Some(now);
        } else if !changed.is_empty() {
            self.small = Some(now);
            self.small_area += changed.area().unwrap_or(0);
        }
        if let Some(a) = &mut self.asked {
            a.since.add(changed.clone());
            a.outdated |= large;
        }
        self.waiting.add(changed);
    }

    /// The latest picture, captured at `us`, went into the base encoder.
    pub fn submitted(&mut self, us: u64) {
        let areas = std::mem::replace(&mut self.waiting, Areas::NONE);
        self.submitted.push_back((us, areas));
        if self.submitted.len() > MAX_SUBMITTED {
            self.submitted.clear();
            self.submitted.push_back((us, Areas::Everything));
        }
    }

    /// The base encoder returned a frame of the picture captured at `us`. Its rects; None = a full
    /// update, after which the canvas is no longer sharp.
    pub fn encoded(&mut self, us: u64, keyframe: bool, now: Instant) -> Option<Vec<Rect>> {
        // Also those of pictures the encoder skipped: this one has their changes, too. Nothing is
        // left for a picture that comes out twice.
        let mut areas = Areas::NONE;
        while self.submitted.front().is_some_and(|s| s.0 <= us) {
            areas.add(self.submitted.pop_front().unwrap().1);
        }
        let rects = match areas {
            Areas::Rects(r) if !keyframe => patch(&r, self.size),
            _ => None,
        };
        if rects.is_none() {
            self.large = Some(now);
        }
        rects
    }

    /// When the next sharp picture is due, if nothing changes until then.
    pub fn due(&self) -> Option<Instant> {
        if self.asked.is_some() {
            return None;
        }
        let small = self.small.map(|t| {
            let after = |quiet: Duration, gap: Duration| (t + quiet).max(self.last.map_or(t, |l| l + gap));
            let rest = after(REST_QUIET, REST_AFTER);
            if self.small_area * 100 > self.pixels() * 3 { rest.min(after(SMALL_QUIET, SMALL_AFTER)) } else { rest }
        });
        let due = match (self.large.map(|t| t + SETTLED), small) {
            (Some(a), Some(b)) => a.min(b),
            (a, b) => a.or(b)?,
        };
        Some(self.retry.not_before.map_or(due, |t| due.max(t)))
    }

    /// Make a sharp picture of the latest one now? Only asked when everything captured was sent.
    pub fn wanted(&self, now: Instant) -> bool {
        self.waiting.is_empty() && self.submitted.is_empty() && self.due().is_some_and(|t| now >= t)
    }

    /// A sharp picture of the latest one is being made.
    pub fn asked(&mut self) {
        self.asked = Some(Asked { since: Areas::NONE, outdated: false });
        (self.large, self.small, self.small_area) = (None, None, 0);
    }

    pub fn pending(&self) -> bool {
        self.asked.is_some()
    }

    pub fn finished(&mut self, now: Instant) -> Finished {
        let Some(a) = self.asked.take() else { return Finished::Drop };
        self.retry = Retry::default();
        if a.outdated {
            return Finished::Drop; // the large change is sharpened in its turn
        }
        self.last = Some(now);
        let patch = !a.since.is_empty();
        self.waiting.add(a.since);
        Finished::Send { patch }
    }

    /// There is no sharp picture now; it is tried again later.
    pub fn failed(&mut self, why: &NoSharp, now: Instant) {
        self.asked = None;
        self.large = self.large.or(Some(now));
        self.retry.failed(why, now);
    }
}

/// The quantizer of sharp pictures: the finest one that keeps them within a size. For encoders that
/// take a quantizer for a single picture better than a bitrate.
#[derive(Debug, Clone, Copy)]
pub struct Quantizer(f64);

impl Default for Quantizer {
    fn default() -> Quantizer {
        Quantizer(18.0)
    }
}

impl Quantizer {
    /// Finer than this looks the same and is only larger.
    const BEST: f64 = 16.0;
    const WORST: f64 = 38.0;
    /// So many steps halve the size (measured on text, NVENC).
    const HALF: f64 = 11.0;

    pub fn get(self) -> u32 {
        self.0.round() as u32
    }

    /// A picture came out at `bytes`; `limit` was wanted. True = far too large, and the quantizer
    /// that is set now makes it smaller: encode it again.
    pub fn result(&mut self, bytes: usize, limit: usize) -> bool {
        let before = self.get();
        self.0 = (self.0 + Quantizer::HALF * (bytes.max(1) as f64 / limit.max(1) as f64).log2()).clamp(Quantizer::BEST, Quantizer::WORST);
        bytes > limit + limit / 4 && self.get() > before
    }
}

/// How large a sharp picture may be at a bitrate: what goes through in about a third of a second. It
/// delays what comes after it.
pub fn size_limit(kbps: u32) -> usize {
    (kbps as usize * 1000 / 8 * 35 / 100).max(64 << 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (1920, 1080);

    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect { x, y, w, h }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The first keyframe is out at `t`.
    fn started(t: Instant) -> Hybrid {
        let mut h = Hybrid::new(SIZE);
        h.captured(None, t);
        h.submitted(1);
        assert_eq!(h.encoded(1, true, t), None);
        h
    }

    /// As `started`, with a sharp picture sent at `t + 200 ms`.
    fn sharp(t: Instant) -> Hybrid {
        let mut h = started(t);
        assert!(h.wanted(t + ms(200)));
        h.asked();
        assert_eq!(h.finished(t + ms(200)), Finished::Send { patch: false });
        h
    }

    #[test]
    fn rects_are_padded_aligned_and_merged() {
        assert_eq!(patch(&[rect(100, 100, 10, 10)], SIZE), Some(vec![rect(80, 80, 48, 48)]));
        // At the edges: 1080 isn't a multiple of 16.
        assert_eq!(patch(&[rect(0, 0, 1, 1), rect(1919, 1079, 1, 1)], SIZE), Some(vec![rect(0, 0, 16, 16), rect(1904, 1056, 16, 24)]));
        // The third one joins the first two.
        assert_eq!(patch(&[rect(24, 24, 1, 1), rect(88, 24, 1, 1), rect(24, 24, 65, 1)], SIZE), Some(vec![rect(16, 16, 96, 32)]));
        // Neighbours that only touch stay apart.
        assert_eq!(patch(&[rect(24, 24, 16, 1), rect(56, 24, 1, 1)], SIZE).unwrap().len(), 2);
        assert_eq!(patch(&[rect(8, 8, 1, 1), rect(24, 8, 1, 1)], SIZE).unwrap().len(), 1);
        assert_eq!(patch(&[], SIZE), Some(vec![]));
        assert_eq!(patch(&[rect(5, 5, 0, 9), rect(5000, 5, 9, 9)], SIZE), Some(vec![]));
    }

    #[test]
    fn many_or_large_areas_are_a_full_update() {
        let grid = |n: u16| (0..n).map(|i| rect(i % 32 * 60 + 20, i / 32 * 60 + 20, 1, 1)).collect::<Vec<_>>();
        assert_eq!(patch(&grid(64), SIZE).unwrap().len(), 64);
        assert_eq!(patch(&grid(65), SIZE), None);
        assert_eq!(patch(&[rect(0, 0, 1920, 600)], SIZE), None);
        assert!(patch(&[rect(0, 0, 1920, 500)], SIZE).is_some());
    }

    #[test]
    fn areas_scale_outwards() {
        assert_eq!(scaled(&[(3, 3, 4, 4)], (3840, 2160), (1920, 1080)), [rect(1, 1, 1, 1)]);
        assert_eq!(scaled(&[(1, 0, 3, 2160)], (3840, 2160), (1920, 1080)), [rect(0, 0, 2, 1080)]);
        assert_eq!(scaled(&[(10, 20, 30, 40)], SIZE, SIZE), [rect(10, 20, 20, 20)]);
    }

    #[test]
    fn rects_belong_to_their_picture() {
        let t = Instant::now();
        let mut h = started(t);
        h.captured(Some(vec![rect(100, 100, 10, 10)]), t);
        h.submitted(2);
        h.captured(Some(vec![rect(500, 500, 10, 10)]), t);
        h.submitted(3);
        // Late output has only its own; the picture after it the rest.
        assert_eq!(h.encoded(2, false, t), Some(vec![rect(80, 80, 48, 48)]));
        assert_eq!(h.encoded(3, false, t), Some(vec![rect(480, 480, 48, 48)]));
        // The same picture again (pushing the encoder on): decode only.
        assert_eq!(h.encoded(3, false, t), Some(vec![]));
    }

    #[test]
    fn a_skipped_picture_leaves_its_changes_to_the_next() {
        let t = Instant::now();
        let mut h = started(t);
        // Two captures for one frame, then one that never comes out of the encoder.
        h.captured(Some(vec![rect(100, 100, 10, 10)]), t);
        h.captured(Some(vec![rect(500, 100, 10, 10)]), t);
        h.submitted(2);
        h.captured(Some(vec![rect(900, 100, 10, 10)]), t);
        h.submitted(3);
        assert_eq!(h.encoded(3, false, t).unwrap().len(), 3);
        // Unknown changes count as everything.
        h.captured(None, t);
        h.captured(Some(vec![rect(1, 1, 1, 1)]), t);
        h.submitted(4);
        assert_eq!(h.encoded(4, false, t), None);
        // An encoder that never says what its output shows gets full updates now and then.
        for us in 5..50 {
            h.captured(Some(vec![rect(1, 1, 1, 1)]), t);
            h.submitted(us);
        }
        assert_eq!(h.encoded(u64::MAX, false, t), None);
    }

    #[test]
    fn large_changes_are_sharpened_when_they_stop() {
        let t = Instant::now();
        let mut h = started(t);
        assert!(!h.wanted(t + ms(199)));
        assert!(h.wanted(t + ms(200)));
        h.captured(Some(vec![rect(0, 0, 1000, 400)]), t + ms(150));
        assert!(!h.wanted(t + ms(400)), "not sent yet");
        h.submitted(2);
        assert!(!h.wanted(t + ms(400)), "still in the encoder");
        assert_eq!(h.encoded(2, false, t + ms(160)).unwrap().len(), 1);
        assert!(!h.wanted(t + ms(349)));
        // A spinner next to it doesn't hold it up.
        h.captured(Some(vec![rect(0, 0, 32, 32)]), t + ms(340));
        h.submitted(3);
        h.encoded(3, false, t + ms(341));
        assert!(h.wanted(t + ms(350)));
        h.asked();
        assert!(!h.wanted(t + ms(9000)), "one at a time");
        assert_eq!(h.finished(t + ms(360)), Finished::Send { patch: false });
        assert_eq!(h.due(), None);
        // A keyframe covers the canvas.
        h.submitted(4);
        assert_eq!(h.encoded(4, true, t + ms(400)), None);
        assert_eq!(h.due(), Some(t + ms(600)));
    }

    /// Small changes in `h` every `every`, each `side` pixels square, for `n` times.
    fn small(h: &mut Hybrid, from: Instant, every: Duration, side: u16, n: u32) -> Instant {
        for i in 0..n {
            let now = from + every * i;
            assert!(!h.wanted(now), "after {i}");
            h.captured(Some(vec![rect(0, 0, side, side)]), now);
            h.submitted(100 + u64::from(i));
            assert!(h.encoded(100 + u64::from(i), false, now).is_some());
        }
        from + every * (n - 1)
    }

    #[test]
    fn small_changes_wait_until_they_are_over() {
        let t = Instant::now();
        let mut h = sharp(t);
        // A caret blinks for a minute.
        let end = small(&mut h, t + ms(1000), ms(530), 20, 113);
        assert_eq!(h.due(), Some(end + REST_QUIET));

        // Typing: more than 3 % altogether.
        let mut h = sharp(t);
        let end = small(&mut h, t + ms(1000), ms(100), 100, 40);
        assert_eq!(h.due(), Some(end + SMALL_QUIET));
        let mut h = sharp(t);
        small(&mut h, t + ms(300), ms(1), 200, 2);
        assert_eq!(h.due(), Some(t + ms(200) + SMALL_AFTER));
        // One letter.
        let mut h = sharp(t);
        small(&mut h, t + ms(300), ms(1), 20, 1);
        assert_eq!(h.due(), Some(t + ms(200) + REST_AFTER));
    }

    #[test]
    fn what_changes_while_a_sharp_picture_is_made() {
        let t = Instant::now();
        let mut h = started(t);
        h.asked();
        // Small: sent at once, and again after the sharp picture, which doesn't have it.
        h.captured(Some(vec![rect(100, 100, 10, 10)]), t);
        h.submitted(2);
        assert_eq!(h.encoded(2, false, t).unwrap().len(), 1);
        assert_eq!(h.finished(t), Finished::Send { patch: true });
        h.submitted(2);
        assert_eq!(h.encoded(2, false, t), Some(vec![rect(80, 80, 48, 48)]));

        // Large: the sharp picture would bring back what is gone.
        h.asked();
        h.captured(None, t + ms(50));
        assert_eq!(h.finished(t + ms(60)), Finished::Drop);
        h.submitted(3);
        h.encoded(3, false, t + ms(60));
        assert!(h.wanted(t + ms(260)));

        // A new configuration: whatever was being made is of the old one.
        h.asked();
        h.reset((1280, 720));
        assert_eq!(h.finished(t), Finished::Drop);
    }

    #[test]
    fn failures_are_tried_again_more_and_more_seldom() {
        let mut now = Instant::now();
        let mut h = started(now);
        now += ms(200);
        let failed = NoSharp::Failed("no".into());
        let mut waits = vec![];
        for _ in 0..9 {
            assert!(h.wanted(now));
            h.asked();
            h.failed(&failed, now);
            let next = h.due().unwrap();
            waits.push(next.duration_since(now).as_millis());
            now = next;
        }
        assert_eq!(waits, [250, 500, 1000, 2000, 4000, 8000, 16000, 300_000, 250]);
        // No session left isn't the encoder's fault.
        h.asked();
        h.failed(&NoSharp::Busy("no".into()), now);
        assert_eq!(h.due(), Some(now + Retry::BUSY));
        // Setting up again doesn't make it hurry; a success does.
        h.reset(SIZE);
        h.submitted(9);
        h.encoded(9, true, now);
        assert_eq!(h.due(), Some(now + Retry::BUSY));
        now += Retry::BUSY;
        h.asked();
        h.finished(now);
        h.captured(None, now);
        assert_eq!(h.due(), Some(now + SETTLED));
    }

    #[test]
    fn the_quantizer_follows_the_size() {
        let size = |q: Quantizer| (1_000_000.0 * 0.5f64.powf((f64::from(q.get()) - 18.0) / 11.0)) as usize;
        let mut q = Quantizer::default();
        // Far too large: once more, and then it fits.
        assert!(q.result(size(q), 400_000));
        assert!((300_000..500_000).contains(&size(q)), "{}", size(q));
        assert!(!q.result(size(q), 400_000));
        // Room again: finer from the next one on.
        assert!(!q.result(size(q), 5_000_000));
        assert_eq!(q.get(), 16);
        // Coarser doesn't go on for ever.
        assert!(q.result(1 << 30, 1));
        assert!(!q.result(1 << 30, 1));
        assert_eq!(size_limit(80_000), 3_500_000);
        assert_eq!(size_limit(100), 65536);
    }
}

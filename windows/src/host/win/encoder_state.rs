//! Bookkeeping shared by the encoder and its platform-independent regression tests.

use crate::{annexb::is_vcl, protocol::Codec};
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Stay on the event channel for a normal fast completion. A transform that needs
/// the next picture must give the capture loop a chance to supply it.
pub(super) fn output_wait(fps: u32) -> Duration {
    Duration::from_micros(1_000_000 / u64::from(fps.max(1))).min(Duration::from_millis(16))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputKind {
    Picture,
    /// A picture for which we asked the encoder to force an IDR.
    Keyframe,
    /// A repeat to improve detail on a still desktop. Its output matters too.
    Refresh,
    /// A repeat solely to push an earlier picture out of a buffering transform.
    Filler,
}

impl InputKind {
    pub fn repeated(self) -> bool {
        matches!(self, Self::Refresh | Self::Filler)
    }
}

/// CBR may spend the first few repeats recovering from scrolling before it
/// improves text. Bound that work and avoid starting it for an isolated caret blink.
#[derive(Default)]
pub(super) struct Refinements {
    last_picture: Option<Instant>,
    left: u8,
}

impl Refinements {
    const QUIET: Duration = Duration::from_millis(120);

    /// Only a new picture can start another round.
    pub fn picture(&mut self, now: Instant) {
        let moving = self.last_picture.replace(now).is_some_and(|last| now.duration_since(last) < Self::QUIET);
        self.left = if moving { 10 } else { 0 };
    }

    pub fn take(&mut self, now: Instant) -> bool {
        if self.left == 0 || self.last_picture.is_none_or(|last| now.duration_since(last) < Self::QUIET) {
            return false;
        }
        self.left -= 1;
        true
    }
}

pub(super) struct InFlight {
    pub pts: i64,
    pub capture_us: u64,
    pub request_gen: u64,
    pub submitted: Instant,
    pub kind: InputKind,
}

/// One position per submission since the oldest outstanding input. A completed position
/// behind that input still counts against the ring limit, so the converter cannot lap it.
#[derive(Default)]
pub(super) struct InFlightQueue(VecDeque<Option<InFlight>>);

impl InFlightQueue {
    pub fn span(&self) -> usize {
        self.0.len()
    }

    pub fn pending(&self) -> impl DoubleEndedIterator<Item = &InFlight> {
        self.0.iter().flatten()
    }

    pub fn push(&mut self, entry: InFlight) {
        self.0.push_back(Some(entry));
    }

    pub fn awaiting_picture(&self) -> bool {
        self.pending().any(|f| f.kind != InputKind::Filler)
    }

    /// Desktop Duplication can't wait on the encoder's event channel. Check again
    /// soon for late output, but let the screen sleep if only a filler is pending.
    pub fn capture_wait(&self, timeout: Duration) -> Duration {
        if self.awaiting_picture() { timeout.min(Duration::from_millis(2)) } else { timeout }
    }

    pub fn forcing(&self, generation: u64) -> bool {
        self.pending().any(|f| f.kind == InputKind::Keyframe && f.request_gen == generation)
    }

    /// If nothing newer came in, give a buffering MFT another input. Allow
    /// two 60 Hz frame periods for a genuinely slow encode first.
    pub fn flush_due(&self, now: Instant) -> bool {
        self.awaiting_picture() && self.pending().next_back().is_some_and(|f| now.duration_since(f.submitted) >= Duration::from_millis(34))
    }

    pub fn take(&mut self, pts: Option<i64>) -> Option<InFlight> {
        let pts = pts?;
        let slot = self.0.iter_mut().find(|s| s.as_ref().is_some_and(|f| f.pts == pts))?;
        let entry = slot.take();
        self.trim_completed();
        entry
    }

    /// Software inputs own system-memory copies. Only their recent timestamps matter.
    pub fn keep_recent(&mut self, limit: usize) {
        self.0.drain(..self.span().saturating_sub(limit));
        self.trim_completed();
    }

    fn trim_completed(&mut self) {
        while self.0.front().is_some_and(Option::is_none) {
            self.0.pop_front();
        }
    }
}

/// Only a picture can complete an input. Parameter sets may carry the picture's timestamp.
pub(super) fn contains_picture(data: &[u8], codec: Codec) -> bool {
    data.windows(4).any(|n| n[..3] == [0, 0, 1] && is_vcl(codec, &n[3..]))
}

/// Total Y + UV rows and packed MF buffer length, with representable mapped row offsets.
pub(super) fn nv12_layout(w: usize, h: usize, pitch: usize) -> Option<(usize, u32)> {
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) || pitch < w {
        return None;
    }
    let rows = h.checked_add(h / 2)?;
    if (rows - 1).checked_mul(pitch)?.checked_add(w)? > isize::MAX as usize {
        return None;
    }
    Some((rows, w.checked_mul(rows)?.try_into().ok()?))
}

/// Notes logged once per process per encoder, not every session: an MFT that refuses a setting
/// refuses it each time (NVIDIA's HEVC encoder and the B-frame count), and every session creating
/// an encoder would log it again.
#[derive(Default)]
pub(super) struct NotedOnce(Mutex<Option<HashSet<String>>>);

impl NotedOnce {
    pub const fn new() -> NotedOnce {
        NotedOnce(Mutex::new(None))
    }

    /// True the first time `key` is seen.
    pub fn first(&self, key: &str) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let seen = seen.get_or_insert_with(HashSet::new);
        // A handful of encoders per PC; stay bounded whatever the names.
        if seen.len() >= 64 {
            return !seen.contains(key);
        }
        seen.insert(key.to_string())
    }
}

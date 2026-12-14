//! Bookkeeping shared by the encoder and its platform-independent regression tests.

use crate::{annexb::is_vcl, protocol::Codec};
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::time::Instant;

pub(super) struct InFlight {
    pub pts: i64,
    pub capture_us: u64,
    pub request_gen: u64,
    pub submitted: Instant,
    pub filler: bool,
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

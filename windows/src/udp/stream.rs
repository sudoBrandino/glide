//! Ordered frames within one epoch. Times throughout the receiver are monotonic microseconds.
use super::wire::{Fragment, Range, INDEPENDENT, MAX_RANGES, RESYNC, RETRANSMIT};
use crate::protocol::{HostMsg, FRAME_FLAG_KEYFRAME, FRAME_FLAG_SHARP, MSG_VIDEO_FRAME};
use std::collections::{BTreeMap, VecDeque};

const MAX_BYTES: usize = 64 << 20;
const MAX_AHEAD: u32 = 512;
const REORDER: u64 = 2_000;

fn rtt(srtt: Option<u64>) -> u64 {
    srtt.unwrap_or(40_000)
}

pub(super) fn deadline(srtt: Option<u64>) -> u64 {
    // Far away, a repair takes a round trip and more.
    let most = (rtt(srtt) * 3 / 2 + 40_000).clamp(250_000, 800_000);
    (4 * rtt(srtt) + 20_000).clamp(40_000, most)
}

// One entry per contiguous run of missing fragments. A paced keyframe normally has
// just one (the unsent tail), so checking for NACKs needn't scan the entire frame.
#[derive(Clone, Copy)]
struct Hole {
    end: u16,
    later: Option<u64>,
    nack: Option<u64>,
}

struct Message {
    flags: u8,
    bytes: Vec<u8>,
    // The tail starts just past the highest index received. In-order delivery only
    // moves this boundary, so only gaps behind it need a tree entry.
    tail_start: u16,
    tail: Hole,
    holes: BTreeMap<u16, Hole>,
}

impl Message {
    fn complete(&self) -> bool {
        self.tail_start == self.tail.end && self.holes.is_empty()
    }

    fn missing(&mut self) -> impl Iterator<Item = (u16, &mut Hole)> {
        let tail = (self.tail_start < self.tail.end).then_some((self.tail_start, &mut self.tail));
        self.holes.iter_mut().map(|(&first, hole)| (first, hole)).chain(tail)
    }

    // Returns whether the fragment was new, and whether it was first-pass forward progress.
    // `overtaken`: a later message already arrived, so this message's first pass is over.
    fn add(&mut self, f: Fragment, size: usize, now: u64, overtaken: bool) -> Option<bool> {
        if self.flags != f.flags & (RESYNC | INDEPENDENT) || self.bytes.len() != f.len || self.tail.end != f.count || f.index >= f.count {
            return None;
        }
        let progress = f.index >= self.tail_start && !overtaken && f.flags & RETRANSMIT == 0;
        let (first, hole) = if f.index >= self.tail_start {
            let previous = (self.tail_start, self.tail);
            self.tail_start = f.index + 1;
            // The unsent rest of a first pass isn't missing, even if a silence NACKed it
            // (§9.4): it stops being NACKed until a rule makes it missing anew.
            if progress {
                self.tail.later = None;
                self.tail.nack = None;
            }
            previous
        } else {
            let (&first, &hole) = self.holes.range(..=f.index).next_back()?;
            if f.index >= hole.end {
                return None;
            }
            self.holes.remove(&first);
            if f.index + 1 < hole.end {
                self.holes.insert(f.index + 1, hole);
            }
            (first, hole)
        };
        if first < f.index {
            self.holes.insert(first, Hole { end: f.index, later: hole.later.or(Some(now)), ..hole });
        }
        let start = usize::from(f.index) * size;
        self.bytes[start..start + f.data.len()].copy_from_slice(f.data);
        Some(progress)
    }
}

#[derive(Default)]
struct Slot {
    // A missing whole frame starts its deadline when a later frame reveals the gap.
    start: Option<u64>,
    // A deadline started only by silence; first-pass progress withdraws it (§9.3).
    quiet: Option<u64>,
    later: Option<u64>,
    nack: Option<u64>,
    message: Option<Message>,
}

impl Slot {
    fn clock(&self) -> Option<u64> {
        self.start.into_iter().chain(self.quiet).min()
    }
}

#[derive(Default)]
pub(super) struct Stream {
    pub next: u32,
    pub resync_after: Option<u32>,
    pub waiting_since: Option<u64>,
    pub ready: Vec<HostMsg>,
    pub filter: Option<crate::cloud::perms::PlainFilter>,
    slots: VecDeque<Slot>,
    buffered: usize,
    last_fragment: u64,
    /// Frames given up on, and losses that need a keyframe (§9.4), until `Receiver` reports them.
    pub lost_frames: u64,
    pub resyncs: u64,
    #[cfg(test)]
    pub abandoned: Vec<u32>,
}

impl Stream {
    fn lost(&mut self, seq: u32, now: u64) {
        self.resyncs += u64::from(self.resync_after.is_none());
        self.resync_after = Some(seq);
        self.waiting_since.get_or_insert(now);
    }

    fn abandon(&mut self, now: u64) {
        let slot = self.slots.pop_front().unwrap();
        self.lost_frames += 1;
        #[cfg(test)]
        self.abandoned.push(self.next);
        let independent = if let Some(m) = slot.message {
            self.buffered -= m.bytes.len();
            m.flags & INDEPENDENT != 0
        } else {
            false
        };
        if !independent {
            self.lost(self.next, now);
        }
        self.next += 1;
        self.drain(now);
    }

    #[cfg(test)]
    pub fn add(&mut self, f: Fragment, size: usize, now: u64, srtt: Option<u64>) -> bool {
        self.expire(now, srtt);
        self.insert(f, size, now, srtt)
    }

    /// `add` without abandoning anything first: for a datagram that was already queued in the
    /// socket, which may have arrived well before `now` (a stalled worker). A silence is still
    /// recorded; first-pass progress withdraws it as usual.
    pub fn insert(&mut self, f: Fragment, size: usize, now: u64, srtt: Option<u64>) -> bool {
        self.note_silence(now, srtt);
        if f.seq < self.next || f.seq == u32::MAX {
            return false;
        }
        let floor = f.seq.saturating_sub(MAX_AHEAD);
        while self.next < floor && !self.slots.is_empty() {
            self.abandon(now);
        }
        // A large jump must cost at most one window, even for a hostile sequence number.
        if self.next < floor {
            self.lost(floor - 1, now);
            self.lost_frames += u64::from(floor - self.next);
            self.next = floor;
        }
        while self.next + self.slots.len() as u32 <= f.seq {
            if let Some(prev) = self.slots.back_mut() {
                prev.later = Some(now);
                prev.start.get_or_insert(now);
            }
            self.slots.push_back(Slot::default());
        }
        if self.slots[(f.seq - self.next) as usize].message.is_none() {
            while self.buffered + f.len > MAX_BYTES {
                if self.next == f.seq {
                    // The incoming frame itself is oldest.
                    if f.flags & INDEPENDENT == 0 {
                        self.lost(f.seq, now);
                    }
                    self.slots.pop_front();
                    self.lost_frames += 1;
                    self.next += 1;
                    self.drain(now);
                    return false;
                }
                self.abandon(now);
            }
            let slot = &mut self.slots[(f.seq - self.next) as usize];
            self.buffered += f.len;
            slot.message = Some(Message {
                flags: f.flags & (RESYNC | INDEPENDENT),
                bytes: vec![0; f.len],
                tail_start: 0,
                tail: Hole { end: f.count, later: slot.later, nack: slot.nack },
                holes: BTreeMap::new(),
            });
        }
        let slot = &mut self.slots[(f.seq - self.next) as usize];
        let overtaken = slot.later.is_some();
        let Some(progress) = slot.message.as_mut().unwrap().add(f, size, now, overtaken) else {
            return false;
        };
        if progress {
            slot.quiet = None;
        }
        if f.index + 1 == f.count {
            slot.start.get_or_insert(now);
        }
        self.last_fragment = now;
        self.drain(now);
        true
    }

    fn is_resync_key(&self, m: &Message) -> bool {
        m.complete()
            && m.flags == RESYNC
            && m.bytes.first() == Some(&MSG_VIDEO_FRAME)
            && self.filter.as_ref().is_none_or(|filter| filter(&m.bytes))
            && matches!(
                HostMsg::decode_slice(&m.bytes),
                Ok(HostMsg::VideoFrame { flags, .. }) if flags & (FRAME_FLAG_KEYFRAME | FRAME_FLAG_SHARP) == FRAME_FLAG_KEYFRAME
            )
    }

    fn drain(&mut self, now: u64) {
        loop {
            while self.slots.front().and_then(|s| s.message.as_ref()).is_some_and(Message::complete) {
                let seq = self.next;
                self.next += 1;
                let m = self.slots.pop_front().unwrap().message.unwrap();
                self.buffered -= m.bytes.len();
                if m.bytes[0] != MSG_VIDEO_FRAME || self.filter.as_ref().is_some_and(|filter| !filter(&m.bytes)) {
                    self.lost(seq, now);
                    continue;
                }
                let Ok(msg @ HostMsg::VideoFrame { flags, .. }) = HostMsg::decode_slice(&m.bytes) else {
                    self.lost(seq, now);
                    continue;
                };
                let key = m.flags == RESYNC && flags & (FRAME_FLAG_KEYFRAME | FRAME_FLAG_SHARP) == FRAME_FLAG_KEYFRAME;
                if key {
                    self.resync_after = None;
                    self.waiting_since = None;
                } else if seq == 0 {
                    self.lost(seq, now);
                    continue;
                } else if self.resync_after.is_some() {
                    continue;
                }
                self.ready.push(msg);
            }
            // If an older message is still incomplete while a later base resync keyframe is already
            // complete, jump straight to the newest such keyframe instead of waiting for old deadlines (§9.3).
            let Some(k) = (1..self.slots.len()).rev().find(|&i| self.slots[i].message.as_ref().is_some_and(|m| self.is_resync_key(m))) else {
                break;
            };
            for _ in 0..k {
                #[cfg(test)]
                self.abandoned.push(self.next);
                self.next += 1;
                if let Some(m) = self.slots.pop_front().and_then(|s| s.message) {
                    self.buffered -= m.bytes.len();
                }
                self.lost_frames += 1;
            }
        }
    }

    // Only the newest frame can still be on its first pass. Record a silence
    // even if new data arrives before the deadline elapses.
    fn note_silence(&mut self, now: u64, srtt: Option<u64>) {
        let silent = self.last_fragment + rtt(srtt).max(5000);
        if now >= silent {
            if let Some(last) = self.slots.back_mut() {
                last.quiet.get_or_insert(silent);
            }
        }
    }

    pub fn expire(&mut self, now: u64, srtt: Option<u64>) {
        self.note_silence(now, srtt);
        // Clocks start in stream order: any later frame starts all earlier clocks.
        while let Some(start) = self.slots.front().and_then(Slot::clock) {
            let end = start + deadline(srtt);
            if now < end {
                break;
            }
            self.abandon(end);
        }
    }

    pub fn expires_at(&self, srtt: Option<u64>) -> Option<u64> {
        let first = self.slots.front()?;
        Some(first.clock().unwrap_or(self.last_fragment + rtt(srtt).max(5000)) + deadline(srtt))
    }

    // Query the next alarm and build feedback using the very same due times.
    // Only a feedback actually sent consumes a NACK slot.
    pub fn nack_time(&mut self, srtt: Option<u64>) -> u64 {
        self.scan_nacks(srtt, |_, _, _, _, _| false)
    }

    pub fn nacks(&mut self, now: u64, srtt: Option<u64>) -> Vec<Range> {
        let mut out = Vec::new();
        self.scan_nacks(srtt, |at, seq, first, count, last| {
            if at <= now {
                out.push((seq, first, count));
                *last = Some(now);
            }
            out.len() == MAX_RANGES
        });
        out
    }

    fn scan_nacks(&mut self, srtt: Option<u64>, mut visit: impl FnMut(u64, u32, u16, u16, &mut Option<u64>) -> bool) -> u64 {
        let tail = self.last_fragment + rtt(srtt).max(5000);
        let retry = (5 * rtt(srtt)).div_ceil(4).max(5000);
        let mut earliest = u64::MAX;
        for (offset, slot) in self.slots.iter_mut().enumerate() {
            let seq = self.next + offset as u32;
            if let Some(m) = &mut slot.message {
                for (first, hole) in m.missing() {
                    let at = match hole.nack {
                        Some(t) => t + retry,
                        None => hole.later.into_iter().chain(slot.later).min().map_or(tail, |t| tail.min(t + REORDER)),
                    };
                    earliest = earliest.min(at);
                    if visit(at, seq, first, hole.end - first, &mut hole.nack) {
                        return earliest;
                    }
                }
            } else if let Some(later) = slot.later {
                let at = slot.nack.map_or(later + REORDER, |t| t + retry);
                earliest = earliest.min(at);
                if visit(at, seq, 0, u16::MAX, &mut slot.nack) {
                    return earliest;
                }
            }
        }
        earliest
    }
}

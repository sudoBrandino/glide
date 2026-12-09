//! The render thread's mailbox. Video can be discarded on overload, while other commands
//! keep their place in the stream.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Allow a short burst (about 130 ms at 60 fps) without building up a long decode backlog.
const MAX_QUEUED_FRAMES: usize = 8;
/// Bound the encoded video and dirty rectangles together. A single maximum-size protocol
/// record still fits, so a large keyframe can always restart the stream.
const MAX_QUEUED_BYTES: usize = crate::crypto::MAX_RECORD;
/// Minimum gap between overflow-triggered keyframe requests, so a viewer that keeps falling
/// behind doesn't make the host encode a keyframe for every overflow episode.
const KEYFRAME_REQUEST_COOLDOWN: Duration = Duration::from_secs(1);

enum Entry<T> {
    Command(T),
    Frame(T),
}

struct Pending<T> {
    entries: Vec<Entry<T>>,
    frames: usize,
    bytes: usize,
    waiting_for_keyframe: bool,
    resync: bool,
    closed: bool,
    /// When the last overflow-triggered keyframe request went out.
    last_keyframe_request: Option<Instant>,
    /// An overflow happened during the cooldown; request a keyframe once it ends.
    keyframe_request_deferred: bool,
    overflows: u64,
}

/// What the producer must do after `send_frame_at`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FrameSent {
    /// Send `RequestKeyframe` to the host now.
    pub(crate) request_keyframe: bool,
    /// This frame overflowed the queue: the running overflow count, for logging.
    pub(crate) overflow: Option<u64>,
}

impl<T> Pending<T> {
    /// Claims the request slot if a keyframe is still needed and the cooldown has ended.
    fn take_keyframe_request(&mut self, now: Instant) -> bool {
        let due = self
            .last_keyframe_request
            .is_none_or(|t| now.saturating_duration_since(t) >= KEYFRAME_REQUEST_COOLDOWN);
        if !self.waiting_for_keyframe || !due {
            return false;
        }
        self.last_keyframe_request = Some(now);
        self.keyframe_request_deferred = false;
        true
    }
}

pub(crate) struct RenderQueue<T> {
    pending: Mutex<Pending<T>>,
    ready: Condvar,
}

pub(crate) struct RenderReceiver<T>(Arc<RenderQueue<T>>);

impl<T> RenderQueue<T> {
    pub(crate) fn channel() -> (Arc<Self>, RenderReceiver<T>) {
        let queue = Arc::new(Self {
            pending: Mutex::new(Pending {
                entries: Vec::new(),
                frames: 0,
                bytes: 0,
                waiting_for_keyframe: false,
                resync: false,
                closed: false,
                last_keyframe_request: None,
                keyframe_request_deferred: false,
                overflows: 0,
            }),
            ready: Condvar::new(),
        });
        (queue.clone(), RenderReceiver(queue))
    }

    pub(crate) fn send(&self, command: T) {
        let mut pending = self.pending.lock().unwrap();
        if !pending.closed {
            pending.entries.push(Entry::Command(command));
            self.ready.notify_one();
        }
    }

    /// Queues one video frame. On overflow the queued frames are dropped and deltas are
    /// discarded until a base keyframe arrives. The result says whether to ask the host for
    /// one now; requests are at least `KEYFRAME_REQUEST_COOLDOWN` apart, and one that falls in
    /// the cooldown is sent later by this or `poll_keyframe_request_at`.
    pub(crate) fn send_frame_at(&self, frame: T, bytes: usize, base_keyframe: bool, now: Instant) -> FrameSent {
        let mut pending = self.pending.lock().unwrap();
        if pending.closed {
            return FrameSent::default();
        }
        if pending.waiting_for_keyframe && !base_keyframe {
            let request_keyframe = pending.keyframe_request_deferred && pending.take_keyframe_request(now);
            return FrameSent { request_keyframe, overflow: None };
        }

        let mut overflow = None;
        if pending.frames == MAX_QUEUED_FRAMES || bytes > MAX_QUEUED_BYTES - pending.bytes {
            pending.entries.retain(|entry| matches!(entry, Entry::Command(_)));
            pending.frames = 0;
            pending.bytes = 0;
            pending.resync = true;
            pending.waiting_for_keyframe = true;
            pending.overflows += 1;
            overflow = Some(pending.overflows);
        }
        // A sharp-layer IDR can't restart the base decoder's reference chain.
        if (!pending.waiting_for_keyframe || base_keyframe) && bytes <= MAX_QUEUED_BYTES {
            pending.entries.push(Entry::Frame(frame));
            pending.frames += 1;
            pending.bytes += bytes;
            pending.waiting_for_keyframe = false;
            pending.keyframe_request_deferred = false;
        }
        self.ready.notify_one();
        let mut request_keyframe = false;
        if overflow.is_some() && pending.waiting_for_keyframe {
            request_keyframe = pending.take_keyframe_request(now);
            pending.keyframe_request_deferred = !request_keyframe;
        }
        FrameSent { request_keyframe, overflow }
    }

    /// True once when a deferred keyframe request is due, for a stream that went quiet while
    /// it waited out the cooldown. Call periodically.
    pub(crate) fn poll_keyframe_request_at(&self, now: Instant) -> bool {
        let mut pending = self.pending.lock().unwrap();
        !pending.closed && pending.keyframe_request_deferred && pending.take_keyframe_request(now)
    }

    /// A new connection: its host hasn't seen an earlier request, so the cooldown restarts and
    /// a frame still waiting for a keyframe asks this host as soon as possible.
    pub(crate) fn reset_keyframe_requests(&self) {
        let mut pending = self.pending.lock().unwrap();
        pending.last_keyframe_request = None;
        pending.keyframe_request_deferred = pending.waiting_for_keyframe;
    }
}

impl<T> RenderReceiver<T> {
    /// Detach one bounded video batch. New arrivals go into the next batch while this one
    /// decodes. A resync applies before every frame in the batch because overflow removed
    /// every queued frame from before the gap.
    pub(crate) fn recv_batch(&self, out: &mut Vec<T>, wait: Option<Duration>) -> bool {
        out.clear();
        let pending = self.0.pending.lock().unwrap();
        let idle = |p: &mut Pending<T>| p.entries.is_empty() && !p.resync;
        let mut pending = match wait {
            Some(wait) => self.0.ready.wait_timeout_while(pending, wait, idle).unwrap().0,
            None => self.0.ready.wait_while(pending, idle).unwrap(),
        };
        out.extend(pending.entries.drain(..).map(|entry| match entry {
            Entry::Frame(item) | Entry::Command(item) => item,
        }));
        pending.frames = 0;
        pending.bytes = 0;
        std::mem::take(&mut pending.resync)
    }
}

impl<T> Drop for RenderReceiver<T> {
    fn drop(&mut self) {
        let mut pending = self.0.pending.lock().unwrap();
        pending.closed = true;
        pending.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Queueing tests: every send is a full cooldown after the previous one, so each overflow
    /// requests a keyframe immediately.
    fn send<T>(tx: &RenderQueue<T>, frame: T, bytes: usize, base_keyframe: bool) -> bool {
        static TICK: AtomicU64 = AtomicU64::new(1);
        let now = epoch() + KEYFRAME_REQUEST_COOLDOWN * TICK.fetch_add(1, Ordering::Relaxed) as u32;
        tx.send_frame_at(frame, bytes, base_keyframe, now).request_keyframe
    }

    fn epoch() -> Instant {
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *EPOCH.get_or_init(Instant::now)
    }

    /// Fills the queue so the next frame overflows it.
    fn fill(tx: &RenderQueue<&'static str>, now: Instant) {
        for _ in 0..MAX_QUEUED_FRAMES {
            assert_eq!(tx.send_frame_at("queued", 1, false, now), FrameSent::default());
        }
    }

    #[test]
    fn passes_frames_and_commands_in_order_and_releases_capacity() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        tx.send("config");
        assert!(!send(&tx, "keyframe", MAX_QUEUED_BYTES, true));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["config", "keyframe"]);

        // Each drain gives the producer back both the frame slots and the whole byte budget.
        for _ in 0..2 {
            for i in 0..MAX_QUEUED_FRAMES {
                assert!(!send(&tx, "delta", MAX_QUEUED_BYTES / MAX_QUEUED_FRAMES, false), "frame {i}");
            }
            assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
            assert_eq!(batch, ["delta"; MAX_QUEUED_FRAMES]);
        }
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
    }

    #[test]
    fn frame_limit_requests_a_base_keyframe_and_preserves_commands() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        tx.send("config");
        for _ in 0..MAX_QUEUED_FRAMES {
            assert!(!send(&tx, "stale", 1, false));
        }
        tx.send("resize");
        assert!(send(&tx, "overflow", 1, false));
        assert!(!send(&tx, "sharp", 1, false));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["config", "resize"]);

        assert!(!send(&tx, "delta before keyframe", 1, false));
        assert!(!send(&tx, "keyframe", 1, true));
        assert!(!send(&tx, "delta after keyframe", 1, false));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe", "delta after keyframe"]);
    }

    #[test]
    fn frame_limit_preserves_a_fresh_keyframe_without_requesting_another() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        tx.send("config");
        for _ in 0..MAX_QUEUED_FRAMES {
            assert!(!send(&tx, "stale", 1, false));
        }
        tx.send("resize");
        assert!(!send(&tx, "fresh keyframe", 1, true));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["config", "resize", "fresh keyframe"]);
        assert!(!send(&tx, "delta after keyframe", 1, false));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["delta after keyframe"]);
    }

    #[test]
    fn byte_limit_requests_keyframe_for_delta_and_preserves_fresh_keyframe() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        assert!(!send(&tx, "stale", MAX_QUEUED_BYTES - 1, false));
        assert!(send(&tx, "overflow delta", 2, false));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
        assert!(!send(&tx, "dropped delta", 1, false));
        assert!(!send(&tx, "recovery keyframe", 1, true));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["recovery keyframe"]);

        assert!(!send(&tx, "stale", 1, false));
        assert!(!send(&tx, "keyframe", MAX_QUEUED_BYTES, true));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe"]);

        assert!(send(&tx, "oversize", MAX_QUEUED_BYTES + 1, true));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
        assert!(!send(&tx, "delta", 1, false));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
    }

    #[test]
    fn dropping_the_receiver_releases_frames_and_stops_accepting_work() {
        let (tx, rx) = RenderQueue::channel();
        assert!(!send(&tx, "queued", MAX_QUEUED_BYTES, true));
        drop(rx);
        tx.send("redraw");
        assert!(!send(&tx, "late", MAX_QUEUED_BYTES, true));
        assert!(tx.pending.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn overflow_keyframe_requests_wait_out_the_cooldown() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        let t0 = epoch();
        fill(&tx, t0);
        let first = tx.send_frame_at("overflow", 1, false, t0);
        assert_eq!(first, FrameSent { request_keyframe: true, overflow: Some(1) });
        assert_eq!(tx.send_frame_at("dropped", 1, false, t0), FrameSent::default());
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));

        // The keyframe ends the episode; a second one inside the cooldown asks nothing yet.
        let t1 = t0 + Duration::from_millis(200);
        assert_eq!(tx.send_frame_at("recovery keyframe", 1, true, t1), FrameSent::default());
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["recovery keyframe"]);
        fill(&tx, t1);
        let second = tx.send_frame_at("overflow again", 1, false, t1);
        assert_eq!(second, FrameSent { request_keyframe: false, overflow: Some(2) });
        assert!(!tx.send_frame_at("still dropped", 1, false, t1).request_keyframe);
        assert!(!tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN - Duration::from_millis(1)));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());

        // The next delta after the cooldown sends the deferred request, once.
        let due = t0 + KEYFRAME_REQUEST_COOLDOWN;
        assert!(tx.send_frame_at("delta after cooldown", 1, false, due).request_keyframe);
        assert!(!tx.send_frame_at("delta", 1, false, due + KEYFRAME_REQUEST_COOLDOWN).request_keyframe);
        assert!(!tx.poll_keyframe_request_at(due + KEYFRAME_REQUEST_COOLDOWN));

        // Recovery clears the waiting state: deltas queue again.
        assert_eq!(tx.send_frame_at("keyframe", 1, true, due), FrameSent::default());
        assert_eq!(tx.send_frame_at("delta", 1, false, due), FrameSent::default());
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe", "delta"]);
        assert!(!tx.poll_keyframe_request_at(due + KEYFRAME_REQUEST_COOLDOWN * 2));
    }

    #[test]
    fn deferred_keyframe_request_is_polled_once_when_the_stream_goes_quiet() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        let t0 = epoch();
        fill(&tx, t0);
        assert!(tx.send_frame_at("overflow", 1, false, t0).request_keyframe);
        assert!(!tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN), "nothing deferred");
        assert_eq!(tx.send_frame_at("keyframe", 1, true, t0), FrameSent::default());
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe"]);
        fill(&tx, t0);
        assert_eq!(tx.send_frame_at("overflow", 1, false, t0), FrameSent { request_keyframe: false, overflow: Some(2) });

        assert!(!tx.poll_keyframe_request_at(t0 + Duration::from_millis(999)));
        assert!(tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN));
        assert!(!tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN * 3));
        assert!(!tx.send_frame_at("delta", 1, false, t0 + KEYFRAME_REQUEST_COOLDOWN * 3).request_keyframe);
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
    }

    #[test]
    fn a_new_connection_restarts_the_cooldown() {
        let (tx, _rx) = RenderQueue::channel();
        let t0 = epoch();
        fill(&tx, t0);
        assert!(tx.send_frame_at("overflow", 1, false, t0).request_keyframe);
        // That request went to the old host; the new one is asked right away.
        tx.reset_keyframe_requests();
        assert!(tx.poll_keyframe_request_at(t0));
        assert!(!tx.poll_keyframe_request_at(t0));

        // Not waiting for a keyframe: nothing to ask.
        assert_eq!(tx.send_frame_at("keyframe", 1, true, t0), FrameSent::default());
        tx.reset_keyframe_requests();
        assert!(!tx.poll_keyframe_request_at(t0));
    }
}

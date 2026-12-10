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
/// How often the renderer retries creating a base decoder that failed.
const DECODER_RETRY: Duration = Duration::from_secs(1);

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
    /// The renderer rebuilt its decoder and needs a keyframe (`RenderReceiver::request_keyframe`).
    decoder_request: bool,
    overflows: u64,
    /// The current connection (`reset_keyframe_requests`): frames from an earlier one's receive
    /// thread are rejected.
    generation: u64,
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
    /// Claims the request slot if the renderer asked for a keyframe, or if the queue still
    /// needs one and the cooldown has ended. One request satisfies both.
    fn take_keyframe_request(&mut self, now: Instant) -> bool {
        let due = self
            .last_keyframe_request
            .is_none_or(|t| now.saturating_duration_since(t) >= KEYFRAME_REQUEST_COOLDOWN);
        if !self.decoder_request && !(self.waiting_for_keyframe && due) {
            return false;
        }
        self.last_keyframe_request = Some(now);
        self.keyframe_request_deferred = false;
        self.decoder_request = false;
        true
    }

    /// A request is held (deferred overflow or renderer) and can be claimed now.
    fn take_held_keyframe_request(&mut self, now: Instant) -> bool {
        (self.keyframe_request_deferred || self.decoder_request) && self.take_keyframe_request(now)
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
                decoder_request: false,
                overflows: 0,
                generation: 0,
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
    /// the cooldown is sent later by this or `poll_keyframe_request_at`. A frame from an earlier
    /// connection (`generation` isn't the one `reset_keyframe_requests` returned last) is
    /// discarded: a late receive callback must not overflow the new stream or claim its request.
    pub(crate) fn send_frame_at(&self, generation: u64, frame: T, bytes: usize, base_keyframe: bool, now: Instant) -> FrameSent {
        let mut pending = self.pending.lock().unwrap();
        if pending.closed || pending.generation != generation {
            return FrameSent::default();
        }
        if pending.waiting_for_keyframe && !base_keyframe {
            let request_keyframe = pending.take_held_keyframe_request(now);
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

    /// True once when a held keyframe request is due: an overflow request that waited out the
    /// cooldown on a stream that went quiet, or the renderer's (`RenderReceiver::request_keyframe`).
    /// Call periodically from the connection that owns the sender.
    pub(crate) fn poll_keyframe_request_at(&self, now: Instant) -> bool {
        let mut pending = self.pending.lock().unwrap();
        !pending.closed && pending.take_held_keyframe_request(now)
    }

    /// A new connection: its host hasn't seen an earlier request, so the cooldown restarts and
    /// a frame still waiting for a keyframe asks this host as soon as possible. Returns the
    /// connection's generation, which its frames must carry (`send_frame_at`).
    #[must_use = "frames must be sent with the new generation"]
    pub(crate) fn reset_keyframe_requests(&self) -> u64 {
        let mut pending = self.pending.lock().unwrap();
        pending.last_keyframe_request = None;
        pending.keyframe_request_deferred = pending.waiting_for_keyframe;
        // The renderer's request was for the old stream; this one starts with its own keyframe.
        pending.decoder_request = false;
        pending.generation = pending.generation.wrapping_add(1);
        pending.generation
    }
}

impl<T> RenderReceiver<T> {
    /// The renderer needs a keyframe (it rebuilt its decoder). The request is held until the
    /// connection claims it (`poll_keyframe_request_at`, or a waiting `send_frame_at`), so it
    /// survives a connection that hasn't published its sender yet, and merges with an overflow
    /// request instead of asking twice.
    pub(crate) fn request_keyframe(&self) {
        let mut pending = self.0.pending.lock().unwrap();
        if !pending.closed {
            pending.decoder_request = true;
        }
    }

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

/// Retry pacing for a base decoder that couldn't be created (the renderer's state). Retries run
/// at most once per `DECODER_RETRY`, normally when a base frame arrives. A frame discarded inside
/// that window may have been the stream's only keyframe (a static screen sends nothing after
/// it), so the renderer then wakes at the deadline, retries, and requests a replacement.
#[derive(Debug, Default)]
pub(crate) struct DecoderRetry {
    /// When creation last failed; None while a decoder exists or none was needed.
    failed_at: Option<Instant>,
    /// A base frame was discarded for lack of a decoder and no keyframe was asked for since.
    dropped: bool,
}

impl DecoderRetry {
    /// Records a creation attempt. Success settles everything: every caller then waits for a
    /// keyframe it has asked for or that the host sends anyway.
    pub(crate) fn record(&mut self, created: bool, now: Instant) {
        if created {
            *self = Self::default();
        } else {
            self.failed_at = Some(now);
        }
    }

    /// Whether a base frame may retry creation now.
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.failed_at.is_none_or(|t| now.saturating_duration_since(t) >= DECODER_RETRY)
    }

    /// A base frame was discarded because there is no decoder.
    pub(crate) fn dropped_frame(&mut self) {
        self.dropped = true;
    }

    /// A discarded frame is owed a retry now: retry and, once created, request a keyframe.
    pub(crate) fn owed(&self, now: Instant) -> bool {
        self.dropped && self.due(now)
    }

    /// How long the renderer may sleep before an owed retry is due; None if none is owed.
    pub(crate) fn wake_in(&self, now: Instant) -> Option<Duration> {
        self.dropped
            .then(|| self.failed_at.map_or(Duration::ZERO, |t| (t + DECODER_RETRY).saturating_duration_since(now)))
    }
}

/// First wait after the sharp-layer decoder fails to create (or keeps failing to decode);
/// doubles per failure up to `SHARP_RETRY_MAX`.
const SHARP_RETRY: Duration = Duration::from_secs(1);
const SHARP_RETRY_MAX: Duration = Duration::from_secs(30);

/// Retry pacing for the sharp-layer (4:4:4) decoder: a failed creation backs off (1 s doubling to
/// 30 s) instead of enumerating decoders on every sharp frame. The host sends a sharp IDR only
/// once the screen settles, so one discarded during the backoff may be the last for a long time:
/// the renderer then wakes at the deadline, retries, and requests a keyframe (the host answers
/// with a base keyframe and re-sends the sharp layer once the screen settles again).
///
/// Decode failures share the schedule: the first one since the last good sharp frame gets a fresh
/// decoder right away, and each further one in a row drops the decoder and backs off, so a
/// decoder that creates fine but can't decode isn't rebuilt on every sharp frame. The failed
/// frame counts as discarded either way, so it is owed a retry and a keyframe request. Only a
/// decode that produces a frame resets the doubling while decode failures are outstanding: a
/// decoder that buffers an IDR (no output) and then errors hasn't shown it works.
#[derive(Debug, Default)]
pub(crate) struct SharpRetry {
    /// When the current backoff began and how long it lasts; None while creation may be tried.
    failed: Option<(Instant, Duration)>,
    /// Length of the last backoff, which the next failure doubles; None while healthy.
    last_wait: Option<Duration>,
    /// A sharp frame was discarded for lack of a decoder and no keyframe was asked for since.
    dropped: bool,
    /// Sharp frames that failed to decode in a row since the last good one.
    decode_failures: u32,
    /// A retry replaced the decoder for a discarded sharp frame and no sharp frame has been
    /// shown since: the renderer asks the host for a keyframe (see `take_keyframe_request`).
    keyframe: bool,
}

impl SharpRetry {
    /// Starts the next, doubled backoff at `now` and returns its length.
    fn back_off(&mut self, now: Instant) -> Duration {
        let wait = self.last_wait.map_or(SHARP_RETRY, |w| (w * 2).min(SHARP_RETRY_MAX));
        self.failed = Some((now, wait));
        self.last_wait = Some(wait);
        wait
    }

    /// Records a creation attempt; returns the wait before the next one after a failure.
    pub(crate) fn record(&mut self, created: bool, now: Instant) -> Option<Duration> {
        if !created {
            return Some(self.back_off(now));
        }
        self.failed = None;
        // The discarded frame isn't coming back by itself: ask for a keyframe unless a sharp
        // frame is shown first.
        self.keyframe |= std::mem::take(&mut self.dropped);
        // A decoder that still has to prove it decodes keeps the doubling.
        if self.decode_failures == 0 {
            self.last_wait = None;
        }
        None
    }

    /// A sharp frame decoded without error into `frames` output frames. Only output proves the
    /// decoder works: then any decode backoff resets, and the shown frame replaces any discarded
    /// one, so no keyframe is needed. No output (the decoder buffered the IDR) changes nothing.
    pub(crate) fn decode_ok(&mut self, frames: u32) {
        if frames > 0 {
            self.decode_failures = 0;
            self.last_wait = None;
            self.keyframe = false;
        }
    }

    /// A sharp frame failed to decode and the renderer drops the decoder. The frame counts as
    /// discarded. Returns None when a fresh decoder may be created right away (the first failure
    /// in a row), else the backoff before the next attempt.
    pub(crate) fn decode_failed(&mut self, now: Instant) -> Option<Duration> {
        self.decode_failures = self.decode_failures.saturating_add(1);
        // The debt moves back to the retry, which asks for the keyframe once it succeeds.
        self.dropped = true;
        self.keyframe = false;
        (self.decode_failures > 1).then(|| self.back_off(now))
    }

    /// Sharp frames that failed to decode in a row since the last good one.
    pub(crate) fn decode_failures(&self) -> u32 {
        self.decode_failures
    }

    /// Whether the renderer should ask the host for a keyframe now (clears the request). The
    /// host answers with a base keyframe and re-sends the sharp layer once the screen settles.
    pub(crate) fn take_keyframe_request(&mut self) -> bool {
        std::mem::take(&mut self.keyframe)
    }

    /// Whether creation may be attempted now.
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.failed.is_none_or(|(t, w)| now.saturating_duration_since(t) >= w)
    }

    /// A sharp frame was discarded because there is no sharp decoder.
    pub(crate) fn dropped_frame(&mut self) {
        self.dropped = true;
    }

    /// A discarded sharp frame is owed a retry now (once created, `take_keyframe_request` says to
    /// request a keyframe).
    pub(crate) fn owed(&self, now: Instant) -> bool {
        self.dropped && self.due(now)
    }

    /// How long the renderer may sleep before an owed retry is due; None if none is owed.
    pub(crate) fn wake_in(&self, now: Instant) -> Option<Duration> {
        self.dropped.then(|| self.failed.map_or(Duration::ZERO, |(t, w)| (t + w).saturating_duration_since(now)))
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
        tx.send_frame_at(0, frame, bytes, base_keyframe, now).request_keyframe
    }

    fn epoch() -> Instant {
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *EPOCH.get_or_init(Instant::now)
    }

    /// Fills the queue so the next frame overflows it.
    fn fill(tx: &RenderQueue<&'static str>, generation: u64, now: Instant) {
        for _ in 0..MAX_QUEUED_FRAMES {
            assert_eq!(tx.send_frame_at(generation, "queued", 1, false, now), FrameSent::default());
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
        fill(&tx, 0, t0);
        let first = tx.send_frame_at(0, "overflow", 1, false, t0);
        assert_eq!(first, FrameSent { request_keyframe: true, overflow: Some(1) });
        assert_eq!(tx.send_frame_at(0, "dropped", 1, false, t0), FrameSent::default());
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));

        // The keyframe ends the episode; a second one inside the cooldown asks nothing yet.
        let t1 = t0 + Duration::from_millis(200);
        assert_eq!(tx.send_frame_at(0, "recovery keyframe", 1, true, t1), FrameSent::default());
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["recovery keyframe"]);
        fill(&tx, 0, t1);
        let second = tx.send_frame_at(0, "overflow again", 1, false, t1);
        assert_eq!(second, FrameSent { request_keyframe: false, overflow: Some(2) });
        assert!(!tx.send_frame_at(0, "still dropped", 1, false, t1).request_keyframe);
        assert!(!tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN - Duration::from_millis(1)));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());

        // The next delta after the cooldown sends the deferred request, once.
        let due = t0 + KEYFRAME_REQUEST_COOLDOWN;
        assert!(tx.send_frame_at(0, "delta after cooldown", 1, false, due).request_keyframe);
        assert!(!tx.send_frame_at(0, "delta", 1, false, due + KEYFRAME_REQUEST_COOLDOWN).request_keyframe);
        assert!(!tx.poll_keyframe_request_at(due + KEYFRAME_REQUEST_COOLDOWN));

        // Recovery clears the waiting state: deltas queue again.
        assert_eq!(tx.send_frame_at(0, "keyframe", 1, true, due), FrameSent::default());
        assert_eq!(tx.send_frame_at(0, "delta", 1, false, due), FrameSent::default());
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe", "delta"]);
        assert!(!tx.poll_keyframe_request_at(due + KEYFRAME_REQUEST_COOLDOWN * 2));
    }

    #[test]
    fn deferred_keyframe_request_is_polled_once_when_the_stream_goes_quiet() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        let t0 = epoch();
        fill(&tx, 0, t0);
        assert!(tx.send_frame_at(0, "overflow", 1, false, t0).request_keyframe);
        assert!(!tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN), "nothing deferred");
        assert_eq!(tx.send_frame_at(0, "keyframe", 1, true, t0), FrameSent::default());
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe"]);
        fill(&tx, 0, t0);
        assert_eq!(tx.send_frame_at(0, "overflow", 1, false, t0), FrameSent { request_keyframe: false, overflow: Some(2) });

        assert!(!tx.poll_keyframe_request_at(t0 + Duration::from_millis(999)));
        assert!(tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN));
        assert!(!tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN * 3));
        assert!(!tx.send_frame_at(0, "delta", 1, false, t0 + KEYFRAME_REQUEST_COOLDOWN * 3).request_keyframe);
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
    }

    #[test]
    fn a_new_connection_restarts_the_cooldown() {
        let (tx, _rx) = RenderQueue::channel();
        let t0 = epoch();
        fill(&tx, 0, t0);
        assert!(tx.send_frame_at(0, "overflow", 1, false, t0).request_keyframe);
        // That request went to the old host; the new one is asked right away.
        let generation = tx.reset_keyframe_requests();
        assert!(tx.poll_keyframe_request_at(t0));
        assert!(!tx.poll_keyframe_request_at(t0));

        // Not waiting for a keyframe: nothing to ask.
        assert_eq!(tx.send_frame_at(generation, "keyframe", 1, true, t0), FrameSent::default());
        let _ = tx.reset_keyframe_requests();
        assert!(!tx.poll_keyframe_request_at(t0));
    }

    #[test]
    fn a_stale_receive_callback_cannot_claim_the_new_connections_keyframe_request() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        let t0 = epoch();
        let old = tx.reset_keyframe_requests();
        assert_eq!(tx.send_frame_at(old, "old keyframe", 1, true, t0), FrameSent::default());
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));

        // Reconnect: the new host's initial keyframe and seven deltas are pending...
        let new = tx.reset_keyframe_requests();
        tx.send("config");
        assert_eq!(tx.send_frame_at(new, "new keyframe", 1, true, t0), FrameSent::default());
        for _ in 1..MAX_QUEUED_FRAMES {
            assert_eq!(tx.send_frame_at(new, "new delta", 1, false, t0), FrameSent::default());
        }
        // ...when the old receive thread, already past its stop check, delivers one more delta.
        // It is discarded: no overflow, and no request claimed for the old (closed) sender.
        assert_eq!(tx.send_frame_at(old, "stale delta", 1, false, t0), FrameSent::default());
        assert!(!tx.poll_keyframe_request_at(t0 + KEYFRAME_REQUEST_COOLDOWN));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        let mut want = vec!["config", "new keyframe"];
        want.extend(["new delta"; MAX_QUEUED_FRAMES - 1]);
        assert_eq!(batch, want);

        // The new connection's own overflow still asks its host.
        fill(&tx, new, t0);
        let sent = tx.send_frame_at(new, "overflow", 1, false, t0);
        assert_eq!(sent, FrameSent { request_keyframe: true, overflow: Some(1) });
    }

    #[test]
    fn a_keyframe_dropped_inside_the_decoder_retry_window_wakes_a_retry_at_the_deadline() {
        let t0 = epoch();
        let mut retry = DecoderRetry::default();
        assert!(retry.due(t0));
        assert_eq!(retry.wake_in(t0), None);

        // The eager rebuild after an overflow resync fails.
        retry.record(false, t0);
        // The host's recovery keyframe arrives inside the retry window: too early to retry, so
        // it is discarded.
        let key_at = t0 + Duration::from_millis(200);
        assert!(!retry.due(key_at));
        retry.dropped_frame();

        // Static screen: nothing follows it. The renderer sleeps only until the deadline...
        assert_eq!(retry.wake_in(key_at), Some(Duration::from_millis(800)));
        assert!(!retry.owed(t0 + Duration::from_millis(999)));
        let deadline = t0 + DECODER_RETRY;
        assert_eq!(retry.wake_in(deadline), Some(Duration::ZERO));
        assert!(retry.owed(deadline));
        // ...a retry that fails again keeps the debt for the next interval...
        retry.record(false, deadline);
        assert!(!retry.owed(deadline + Duration::from_millis(500)));
        assert_eq!(retry.wake_in(deadline + Duration::from_millis(500)), Some(Duration::from_millis(500)));
        assert!(retry.owed(deadline + DECODER_RETRY));
        // ...and one that succeeds (and requests the replacement keyframe) settles it.
        retry.record(true, deadline + DECODER_RETRY);
        assert!(!retry.owed(deadline + DECODER_RETRY * 5));
        assert_eq!(retry.wake_in(deadline + DECODER_RETRY), None);
        assert!(retry.due(deadline + DECODER_RETRY));
    }

    #[test]
    fn sharp_retry_backs_off_and_never_forgets_a_dropped_sharp_idr() {
        let t0 = epoch();
        let mut retry = SharpRetry::default();
        assert!(retry.due(t0));
        assert_eq!(retry.wake_in(t0), None);

        // SharpLayerConfig: creation fails. The host's only sharp IDR (still desktop) arrives
        // inside the cooldown and is discarded; nothing else will arrive.
        assert_eq!(retry.record(false, t0), Some(SHARP_RETRY));
        let idr_at = t0 + Duration::from_millis(300);
        assert!(!retry.due(idr_at));
        retry.dropped_frame();
        // The renderer sleeps only until the deadline, then owes a retry.
        assert_eq!(retry.wake_in(idr_at), Some(Duration::from_millis(700)));
        assert!(!retry.owed(t0 + Duration::from_millis(999)));
        let d1 = t0 + SHARP_RETRY;
        assert!(retry.owed(d1));
        // Failing again doubles the wait and keeps the debt.
        assert_eq!(retry.record(false, d1), Some(SHARP_RETRY * 2));
        assert!(!retry.owed(d1 + SHARP_RETRY));
        assert_eq!(retry.wake_in(d1 + SHARP_RETRY), Some(SHARP_RETRY));
        let d2 = d1 + SHARP_RETRY * 2;
        assert!(retry.owed(d2));
        // Success (the renderer then requests a keyframe) settles it.
        assert_eq!(retry.record(true, d2), None);
        assert!(retry.take_keyframe_request());
        assert!(!retry.take_keyframe_request());
        assert!(!retry.owed(d2 + SHARP_RETRY_MAX));
        assert_eq!(retry.wake_in(d2), None);
        assert!(retry.due(d2));
    }

    #[test]
    fn sharp_retry_wait_is_capped_and_resets_after_success() {
        let t0 = epoch();
        let mut retry = SharpRetry::default();
        let waits: Vec<_> = (0..8).map(|i| retry.record(false, t0 + SHARP_RETRY_MAX * i).unwrap().as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        // No sharp frame was discarded: nothing is owed, so the renderer needn't wake.
        assert_eq!(retry.wake_in(t0), None);
        assert!(!retry.owed(t0 + SHARP_RETRY_MAX * 9));
        retry.record(true, t0 + SHARP_RETRY_MAX * 9);
        assert_eq!(retry.record(false, t0 + SHARP_RETRY_MAX * 10), Some(SHARP_RETRY));
    }

    #[test]
    fn sharp_decode_failures_recreate_once_then_back_off() {
        let t0 = epoch();
        let mut retry = SharpRetry::default();
        assert_eq!(retry.record(true, t0), None);

        // First decode failure: a fresh decoder may be created at once, and the failed IDR is
        // owed a retry plus a keyframe request.
        assert_eq!(retry.decode_failed(t0), None);
        assert!(retry.owed(t0));
        assert_eq!(retry.wake_in(t0), Some(Duration::ZERO));
        assert_eq!(retry.record(true, t0), None);
        assert!(!retry.owed(t0));

        // The fresh decoder fails too: back off, keeping the debt until the deadline.
        assert_eq!(retry.decode_failed(t0), Some(SHARP_RETRY));
        assert_eq!(retry.decode_failures(), 2);
        assert!(!retry.due(t0 + Duration::from_millis(999)));
        assert!(!retry.owed(t0 + Duration::from_millis(999)));
        assert_eq!(retry.wake_in(t0 + Duration::from_millis(400)), Some(Duration::from_millis(600)));
        let d1 = t0 + SHARP_RETRY;
        assert!(retry.owed(d1));

        // Recreating succeeds but doesn't reset the doubling: the decoder hasn't decoded yet.
        assert_eq!(retry.record(true, d1), None);
        assert!(!retry.owed(d1));
        let mut at = d1;
        let waits: Vec<_> = (0..7)
            .map(|_| {
                let w = retry.decode_failed(at).unwrap();
                at += w;
                assert!(retry.owed(at));
                retry.record(true, at);
                w.as_secs()
            })
            .collect();
        assert_eq!(waits, [2, 4, 8, 16, 30, 30, 30]);

        // A decode that shows a frame resets everything: the next failure recreates at once.
        retry.decode_ok(1);
        assert_eq!(retry.decode_failures(), 0);
        assert_eq!(retry.decode_failed(at), None);
        retry.record(true, at);
        assert_eq!(retry.decode_failed(at), Some(SHARP_RETRY));
    }

    #[test]
    fn sharp_create_and_decode_failures_share_one_schedule() {
        let t0 = epoch();
        let mut retry = SharpRetry::default();
        retry.record(true, t0);
        assert_eq!(retry.decode_failed(t0), None);
        // The immediate recreation fails: creation backoff starts and the debt stays.
        assert_eq!(retry.record(false, t0), Some(SHARP_RETRY));
        assert!(retry.owed(t0 + SHARP_RETRY));
        retry.record(true, t0 + SHARP_RETRY);
        // Still undecoded, so a further decode failure keeps doubling.
        assert_eq!(retry.decode_failed(t0 + SHARP_RETRY), Some(SHARP_RETRY * 2));
        let t1 = t0 + SHARP_RETRY * 3;
        assert_eq!(retry.record(false, t1), Some(SHARP_RETRY * 4));
        // A decoder that creates and decodes resets it.
        let t2 = t1 + SHARP_RETRY * 4;
        retry.record(true, t2);
        retry.decode_ok(1);
        assert_eq!(retry.record(false, t2), Some(SHARP_RETRY));
    }

    /// What a simulated sharp decoder does with the `nth` frame fed to the `instance`th decoder
    /// created: Some(output frames) or None for an error.
    type SharpDecoderModel = fn(instance: u32, nth: u32) -> Option<u32>;

    /// The renderer's sharp-layer handling (`win/app.rs`) for a minute, one loop iteration per
    /// 33 ms. A moving screen sends a sharp IDR every iteration; a static one sends one at the
    /// start and then only in answer to a keyframe request. Returns (decoders created, keyframe
    /// requests, sharp frames shown).
    fn simulate_sharp(model: SharpDecoderModel, moving: bool) -> (u32, u32, u32) {
        let t0 = epoch();
        let mut retry = SharpRetry::default();
        // The live decoder: (instance, frames fed so far).
        let mut sdec: Option<(u32, u32)> = None;
        let (mut created, mut keyframes, mut shown) = (0, 0, 0);
        let mut create = |retry: &mut SharpRetry, t| {
            retry.record(true, t);
            created += 1;
            Some((created - 1, 0))
        };
        let mut idr = true;
        let mut t = t0;
        while t < t0 + Duration::from_secs(60) {
            // Top of the loop: an owed retry recreates the decoder.
            if sdec.is_none() && retry.owed(t) {
                sdec = create(&mut retry, t);
            }
            if moving || std::mem::take(&mut idr) {
                if sdec.is_none() && retry.due(t) {
                    sdec = create(&mut retry, t);
                }
                match sdec.as_mut() {
                    Some((instance, nth)) => match model(*instance, *nth) {
                        Some(n) => {
                            *nth += 1;
                            retry.decode_ok(n);
                            shown += n;
                        }
                        None => {
                            retry.decode_failed(t);
                            sdec = None;
                        }
                    },
                    None => retry.dropped_frame(),
                }
            }
            // End of the loop: the host answers a keyframe request with a fresh sharp IDR.
            if retry.take_keyframe_request() {
                keyframes += 1;
                idr = true;
            }
            t += Duration::from_millis(33);
        }
        (created, keyframes, shown)
    }

    fn never_decodes(_: u32, _: u32) -> Option<u32> {
        None
    }

    /// Buffers the first IDR it is fed (no output, no error) and errors on the next.
    fn buffers_then_errors(_: u32, nth: u32) -> Option<u32> {
        (nth == 0).then_some(0)
    }

    #[test]
    fn persistent_sharp_decode_errors_dont_storm() {
        // Backoff 1, 2, 4, 8, 16, 30 s: about 8 rebuilds in a minute instead of one per frame
        // (~1800), or one per two frames for the buffering decoder.
        for model in [never_decodes as SharpDecoderModel, buffers_then_errors] {
            let (created, _, shown) = simulate_sharp(model, true);
            assert!((5..=9).contains(&created), "{created} creations");
            assert_eq!(shown, 0);
        }
    }

    #[test]
    fn static_screen_keeps_asking_for_the_sharp_layer_at_the_backoff_pace() {
        // Each failed IDR is owed a keyframe request once its retry succeeds; nothing else
        // would ever make a static screen's host re-send the sharp layer. (A buffering decoder
        // is never fed a second frame here, so it never errors.)
        let (created, keyframes, _) = simulate_sharp(never_decodes, false);
        assert!((5..=9).contains(&keyframes), "{keyframes} keyframe requests");
        assert!(keyframes <= created);
    }

    #[test]
    fn static_screen_recovers_the_sharp_layer_after_one_bad_decoder() {
        // The first decoder fails its only IDR; the immediate rebuild asks for a keyframe and
        // the re-sent IDR shows.
        let (created, keyframes, shown) = simulate_sharp(|instance, _| (instance > 0).then_some(1), false);
        assert_eq!((created, keyframes, shown), (2, 1, 1));
        // On a moving screen the next IDR shows by itself: no keyframe request.
        let (created, keyframes, shown) = simulate_sharp(|instance, _| (instance > 0).then_some(1), true);
        assert_eq!((created, keyframes), (2, 0));
        assert!(shown > 1000);
    }

    #[test]
    fn sharp_decode_without_output_doesnt_reset_the_backoff() {
        let t0 = epoch();
        let mut retry = SharpRetry::default();
        retry.record(true, t0);
        assert_eq!(retry.decode_failed(t0), None);
        retry.record(true, t0);
        assert!(retry.take_keyframe_request());
        // The rebuilt decoder buffers the next IDR, then errors: still the second failure.
        retry.decode_ok(0);
        assert_eq!(retry.decode_failures(), 1);
        assert_eq!(retry.decode_failed(t0), Some(SHARP_RETRY));
        retry.record(true, t0 + SHARP_RETRY);
        retry.decode_ok(0);
        // Buffering keeps the keyframe debt; only a shown frame settles it.
        assert!(retry.take_keyframe_request());
        assert_eq!(retry.decode_failed(t0 + SHARP_RETRY), Some(SHARP_RETRY * 2));
        retry.record(true, t0 + SHARP_RETRY * 3);
        retry.decode_ok(1);
        assert!(!retry.take_keyframe_request());
        assert_eq!(retry.decode_failed(t0 + SHARP_RETRY * 3), None);
    }

    /// The renderer's side of a static-screen recovery: the base keyframe it drained at
    /// `key_at` came while its decoder couldn't be created (failed at `failed_at`), so it was
    /// discarded; it wakes at the deadline, rebuilds, and asks the queue for a keyframe.
    fn renderer_recovers(rx: &RenderReceiver<&'static str>, failed_at: Instant, key_at: Instant) -> Instant {
        let mut retry = DecoderRetry::default();
        retry.record(false, failed_at);
        assert!(!retry.due(key_at));
        retry.dropped_frame();
        let wake = key_at + retry.wake_in(key_at).unwrap();
        assert!(retry.owed(wake));
        retry.record(true, wake);
        rx.request_keyframe();
        assert!(!retry.owed(wake + DECODER_RETRY));
        wake
    }

    #[test]
    fn a_decoder_rebuilt_before_the_connection_publishes_its_sender_still_gets_its_keyframe() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        let t0 = epoch();
        // The receiver runs, but connection startup stalls before it publishes the sender and
        // starts its poll loop. The first keyframe reaches a renderer without a decoder.
        let generation = tx.reset_keyframe_requests();
        let key_at = t0 + Duration::from_millis(200);
        assert_eq!(tx.send_frame_at(generation, "keyframe", 1, true, key_at), FrameSent::default());
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe"]);
        let wake = renderer_recovers(&rx, t0, key_at);
        assert_eq!(wake, t0 + DECODER_RETRY);

        // Startup finishes later: the request was held, so the first poll sends it, once.
        let published = t0 + Duration::from_millis(1500);
        assert!(tx.poll_keyframe_request_at(published));
        assert!(!tx.poll_keyframe_request_at(published + Duration::from_millis(100)));
        assert!(!tx.poll_keyframe_request_at(published + KEYFRAME_REQUEST_COOLDOWN * 3));
    }

    #[test]
    fn a_decoder_rebuild_and_a_deferred_overflow_request_share_one_keyframe_request() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        let t0 = epoch();
        let generation = tx.reset_keyframe_requests();
        // Overflow at 0 ms asks right away; the eager decoder rebuild fails.
        fill(&tx, generation, t0);
        assert!(tx.send_frame_at(generation, "overflow", 1, false, t0).request_keyframe);
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        // The recovery keyframe at 200 ms reaches the renderer, which discards it (no decoder).
        let key_at = t0 + Duration::from_millis(200);
        assert_eq!(tx.send_frame_at(generation, "keyframe", 1, true, key_at), FrameSent::default());
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe"]);
        // Overflow again at 400 ms, inside the cooldown: deferred.
        let again = t0 + Duration::from_millis(400);
        fill(&tx, generation, again);
        let second = tx.send_frame_at(generation, "overflow again", 1, false, again);
        assert_eq!(second, FrameSent { request_keyframe: false, overflow: Some(2) });

        // At 1 s the decoder retry succeeds and asks too: a single request covers both.
        let wake = renderer_recovers(&rx, t0, key_at);
        assert_eq!(wake, t0 + KEYFRAME_REQUEST_COOLDOWN);
        assert!(tx.poll_keyframe_request_at(wake));
        assert!(!tx.poll_keyframe_request_at(wake + Duration::from_millis(100)));
        assert!(!tx.send_frame_at(generation, "delta", 1, false, wake + Duration::from_millis(200)).request_keyframe);
        assert!(!tx.poll_keyframe_request_at(wake + KEYFRAME_REQUEST_COOLDOWN * 3));
    }

    #[test]
    fn a_held_decoder_request_ends_with_its_connection() {
        let (tx, rx) = RenderQueue::<()>::channel();
        let _ = tx.reset_keyframe_requests();
        rx.request_keyframe();
        // A new connection starts with its own keyframe: the old stream's request is dropped.
        let _ = tx.reset_keyframe_requests();
        assert!(!tx.poll_keyframe_request_at(epoch()));
    }

    #[test]
    fn a_failed_decoder_without_dropped_frames_does_not_wake_the_renderer() {
        let t0 = epoch();
        let mut retry = DecoderRetry::default();
        retry.record(false, t0);
        assert!(!retry.due(t0 + Duration::from_millis(999)));
        assert!(retry.due(t0 + DECODER_RETRY));
        // Nothing was discarded (no stream, or frames will retry on arrival): no timed wake.
        assert_eq!(retry.wake_in(t0), None);
        assert!(!retry.owed(t0 + DECODER_RETRY * 10));
    }
}

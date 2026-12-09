//! The render thread's mailbox. Video can be discarded on overload, while other commands
//! keep their place in the stream.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Allow a short burst (about 130 ms at 60 fps) without building up a long decode backlog.
const MAX_QUEUED_FRAMES: usize = 8;
/// Bound the encoded video and dirty rectangles together. A single maximum-size protocol
/// record still fits, so a large keyframe can always restart the stream.
const MAX_QUEUED_BYTES: usize = crate::crypto::MAX_RECORD;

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

    /// Returns true when dropping the backlog requires a keyframe request to the host.
    pub(crate) fn send_frame(&self, frame: T, bytes: usize, base_keyframe: bool) -> bool {
        let mut pending = self.pending.lock().unwrap();
        if pending.closed || (pending.waiting_for_keyframe && !base_keyframe) {
            return false;
        }

        let overflow = pending.frames == MAX_QUEUED_FRAMES || bytes > MAX_QUEUED_BYTES - pending.bytes;
        if overflow {
            pending.entries.retain(|entry| matches!(entry, Entry::Command(_)));
            pending.frames = 0;
            pending.bytes = 0;
            pending.resync = true;
            pending.waiting_for_keyframe = true;
        }
        // A sharp-layer IDR can't restart the base decoder's reference chain.
        if (!pending.waiting_for_keyframe || base_keyframe) && bytes <= MAX_QUEUED_BYTES {
            pending.entries.push(Entry::Frame(frame));
            pending.frames += 1;
            pending.bytes += bytes;
            pending.waiting_for_keyframe = false;
        }
        self.ready.notify_one();
        pending.waiting_for_keyframe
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

    #[test]
    fn passes_frames_and_commands_in_order_and_releases_capacity() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        tx.send("config");
        assert!(!tx.send_frame("keyframe", MAX_QUEUED_BYTES, true));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["config", "keyframe"]);

        // Each drain gives the producer back both the frame slots and the whole byte budget.
        for _ in 0..2 {
            for i in 0..MAX_QUEUED_FRAMES {
                assert!(!tx.send_frame("delta", MAX_QUEUED_BYTES / MAX_QUEUED_FRAMES, false), "frame {i}");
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
            assert!(!tx.send_frame("stale", 1, false));
        }
        tx.send("resize");
        assert!(tx.send_frame("overflow", 1, false));
        assert!(!tx.send_frame("sharp", 1, false));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["config", "resize"]);

        assert!(!tx.send_frame("delta before keyframe", 1, false));
        assert!(!tx.send_frame("keyframe", 1, true));
        assert!(!tx.send_frame("delta after keyframe", 1, false));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe", "delta after keyframe"]);
    }

    #[test]
    fn frame_limit_preserves_a_fresh_keyframe_without_requesting_another() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        tx.send("config");
        for _ in 0..MAX_QUEUED_FRAMES {
            assert!(!tx.send_frame("stale", 1, false));
        }
        tx.send("resize");
        assert!(!tx.send_frame("fresh keyframe", 1, true));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["config", "resize", "fresh keyframe"]);
        assert!(!tx.send_frame("delta after keyframe", 1, false));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["delta after keyframe"]);
    }

    #[test]
    fn byte_limit_requests_keyframe_for_delta_and_preserves_fresh_keyframe() {
        let (tx, rx) = RenderQueue::channel();
        let mut batch = Vec::new();
        assert!(!tx.send_frame("stale", MAX_QUEUED_BYTES - 1, false));
        assert!(tx.send_frame("overflow delta", 2, false));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
        assert!(!tx.send_frame("dropped delta", 1, false));
        assert!(!tx.send_frame("recovery keyframe", 1, true));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["recovery keyframe"]);

        assert!(!tx.send_frame("stale", 1, false));
        assert!(!tx.send_frame("keyframe", MAX_QUEUED_BYTES, true));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert_eq!(batch, ["keyframe"]);

        assert!(tx.send_frame("oversize", MAX_QUEUED_BYTES + 1, true));
        assert!(rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
        assert!(!tx.send_frame("delta", 1, false));
        assert!(!rx.recv_batch(&mut batch, Some(Duration::ZERO)));
        assert!(batch.is_empty());
    }

    #[test]
    fn dropping_the_receiver_releases_frames_and_stops_accepting_work() {
        let (tx, rx) = RenderQueue::channel();
        assert!(!tx.send_frame("queued", MAX_QUEUED_BYTES, true));
        drop(rx);
        tx.send("redraw");
        assert!(!tx.send_frame("late", MAX_QUEUED_BYTES, true));
        assert!(tx.pending.lock().unwrap().entries.is_empty());
    }
}

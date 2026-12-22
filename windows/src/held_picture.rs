//! The picture that stays up while the video stream restarts (a `VideoConfig` within one
//! connection: new frame rate, size, mode or network path). The renderer keeps its canvas, at its
//! old size, until the new stream's first frame is decoded, then swaps both in one present.
//! Platform independent; the Windows render thread owns one (`win::app`).

use std::time::{Duration, Instant};

/// A restart normally takes a few hundred ms. A picture held longer than this is dimmed, like the
/// one behind the "Reconnecting…" status, so a stalled stream doesn't look live.
const DIM_AFTER: Duration = Duration::from_secs(2);
/// Brightness of a picture that isn't live.
pub(crate) const NOT_LIVE: f32 = 0.35;

#[derive(Debug, Default)]
pub(crate) struct HeldPicture {
    /// When the restart began; None while the canvas belongs to the current stream.
    since: Option<Instant>,
    dimmed: bool,
}

impl HeldPicture {
    /// A new video configuration arrived. True: keep the picture on screen until `end`. False:
    /// clear it now, because there is none (`has_picture`) or it belongs to an earlier connection
    /// (`same_session` is false). A second restart before the first frame keeps the first's clock:
    /// the picture is that old.
    pub(crate) fn begin(&mut self, same_session: bool, has_picture: bool, now: Instant) -> bool {
        if !same_session || !has_picture {
            *self = Self::default();
            return false;
        }
        self.since.get_or_insert(now);
        true
    }

    pub(crate) fn holding(&self) -> bool {
        self.since.is_some()
    }

    /// The new stream has a frame, or the picture must go (another display is streamed now).
    /// Returns how long it was held, None if it wasn't: only then is the canvas already right.
    pub(crate) fn end(&mut self, now: Instant) -> Option<Duration> {
        let since = std::mem::take(self).since?;
        Some(now.saturating_duration_since(since))
    }

    /// True once, when the held picture has just become too old to look live: redraw it.
    pub(crate) fn expire(&mut self, now: Instant) -> bool {
        let old = !self.dimmed && self.since.is_some_and(|t| now.saturating_duration_since(t) >= DIM_AFTER);
        self.dimmed |= old;
        old
    }

    /// How long the renderer may sleep before `expire` has something to do.
    pub(crate) fn wake_in(&self, now: Instant) -> Option<Duration> {
        self.since.filter(|_| !self.dimmed).map(|t| (t + DIM_AFTER).saturating_duration_since(now))
    }

    pub(crate) fn brightness(&self) -> f32 {
        if self.dimmed { NOT_LIVE } else { 1.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn restart_keeps_the_picture_until_the_first_frame() {
        let t = Instant::now();
        let mut h = HeldPicture::default();
        assert!(!h.holding());
        assert_eq!(h.end(t), None, "an ordinary frame replaces nothing");
        assert!(h.begin(true, true, t));
        assert!(h.holding());
        assert_eq!(h.brightness(), 1.0);
        assert_eq!(h.end(t + 80 * MS), Some(80 * MS));
        assert!(!h.holding());
        assert_eq!(h.end(t + 90 * MS), None, "only the first frame swaps");
    }

    #[test]
    fn another_connection_or_no_picture_clears() {
        let t = Instant::now();
        let mut h = HeldPicture::default();
        assert!(!h.begin(true, false, t), "nothing shown yet");
        assert!(!h.begin(false, true, t), "the last connection's picture");
        assert!(!h.holding());
        // The connection dropped mid-restart: the next one doesn't inherit the held picture.
        assert!(h.begin(true, true, t));
        assert!(!h.begin(false, true, t + MS));
        assert!(!h.holding());
        assert_eq!(h.wake_in(t), None);
    }

    #[test]
    fn a_stalled_restart_dims_once() {
        let t = Instant::now();
        let mut h = HeldPicture::default();
        assert_eq!(h.wake_in(t), None);
        assert!(h.begin(true, true, t));
        assert_eq!(h.wake_in(t + 500 * MS), Some(DIM_AFTER - 500 * MS));
        assert!(!h.expire(t + 500 * MS));
        // Another restart before any frame doesn't make the picture younger.
        assert!(h.begin(true, true, t + 1500 * MS));
        assert!(h.expire(t + DIM_AFTER));
        assert_eq!(h.brightness(), NOT_LIVE);
        assert!(!h.expire(t + DIM_AFTER * 2), "redrawn once");
        assert_eq!(h.wake_in(t + DIM_AFTER), None, "no further wake-ups");
        // Still dimmed through a further restart; the first frame is at full brightness.
        assert!(h.begin(true, true, t + DIM_AFTER * 2));
        assert_eq!(h.brightness(), NOT_LIVE);
        assert_eq!(h.end(t + DIM_AFTER * 3), Some(DIM_AFTER * 3));
        assert_eq!(h.brightness(), 1.0);
    }
}

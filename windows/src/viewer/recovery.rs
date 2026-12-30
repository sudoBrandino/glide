//! Streaming liveness and outgoing retries. All times come from the viewer's monotonic clock.

use std::time::Duration;

/// Even with video coming in, the host must answer our pings (§9.7).
pub(super) const UNANSWERED: Duration = Duration::from_secs(20);

pub(super) struct PongWatch {
    since: u64,
    checked: u64,
}

impl PongWatch {
    pub(super) fn start(now: u64) -> Self {
        Self { since: now, checked: now }
    }

    /// The session thread checks at least every 100 ms. After a local pause, give the receiver
    /// time to process queued answers. Never move the clock back to a pre-pause Pong.
    pub(super) fn tick(&mut self, now: u64, pong: Option<u64>) -> Duration {
        let gap = now.saturating_sub(self.checked);
        if gap > 1_000_000 {
            self.since += gap - 100_000;
        }
        self.since = self.since.max(pong.unwrap_or(0).min(now));
        self.checked = now;
        Duration::from_micros(now.saturating_sub(self.since))
    }
}

/// As on the Apple viewers, a brief connection doesn't restart a tight redial loop.
#[derive(Default)]
pub(super) struct ReconnectBackoff {
    seconds: u64,
}

impl ReconnectBackoff {
    pub(super) fn next(&mut self) -> Duration {
        self.seconds = (self.seconds * 2).clamp(1, 30);
        Duration::from_secs(self.seconds)
    }

    pub(super) fn disconnected(&mut self, start: u64, last_pong: Option<u64>) {
        if last_pong.is_some_and(|t| t.saturating_sub(start) >= 10_000_000) {
            *self = Self::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_first_answer_and_no_more_answers_are_both_bounded() {
        let mut watch = PongWatch::start(500_000);
        for i in 1..=40 {
            assert!(watch.tick(500_000 + i * 500_000, None) <= UNANSWERED);
        }
        assert!(watch.tick(20_600_000, None) > UNANSWERED);
        let pong = Some(20_700_000);
        assert_eq!(watch.tick(20_800_000, pong), Duration::from_millis(100));
        for i in 1..=20 {
            watch.tick(20_800_000 + i * 1_000_000, pong);
        }
        assert!(watch.tick(40_900_000, pong) > UNANSWERED);
    }

    #[test]
    fn a_pause_here_is_not_silence_at_the_host() {
        let mut watch = PongWatch::start(0);
        watch.tick(500_000, Some(300_000));
        assert_eq!(watch.tick(30_500_000, Some(300_000)), Duration::from_millis(300));
        assert_eq!(watch.tick(30_600_000, Some(30_600_000)), Duration::ZERO);
    }

    #[test]
    fn redial_is_bounded_and_only_a_stable_session_resets_it() {
        let mut b = ReconnectBackoff::default();
        assert_eq!(b.next().as_secs(), 1);
        b.disconnected(0, None);
        assert_eq!(b.next().as_secs(), 2);
        b.disconnected(1, Some(10_000_000));
        for seconds in [4, 8, 16, 30, 30] {
            assert_eq!(b.next().as_secs(), seconds);
        }
        b.disconnected(1, Some(10_000_001));
        assert_eq!(b.next().as_secs(), 1);
    }
}

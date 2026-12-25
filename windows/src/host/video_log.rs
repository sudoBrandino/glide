//! What the host's log says about the picture: a line a minute, one for the whole session, and why
//! it ended. The counterpart of `session_log`, which does the same for the viewer. Numbers only.

use crate::net::Closed;
use crate::session_log::{duration, Histogram, EVERY};

#[derive(Debug, Clone, Copy, Default)]
struct Totals {
    t: u64,
    captured: u64,
    merged: u64,
    replaced: u64,
    replaced_behind: u64,
    encoded: u64,
    sent: u64,
    over_udp: u64,
    bytes: u64,
    /// Hybrid mode's sharp pictures, their size and how long they took.
    sharp: u64,
    sharp_bytes: u64,
    sharp_us: u64,
}

/// Counts for one session, on its video thread.
pub struct VideoLog {
    start: Totals,
    last: Totals,
    now: Totals,
    /// Captured → encoded, since the last line and before it.
    delay: Histogram,
    earlier: Histogram,
    /// Capture time of the newest picture that `delay` has.
    newest: u64,
}

impl VideoLog {
    pub fn new(now: u64) -> VideoLog {
        let start = Totals { t: now, ..Totals::default() };
        VideoLog { start, last: start, now: start, delay: Histogram::default(), earlier: Histogram::default(), newest: 0 }
    }

    /// Capture had a new picture. `merged`: earlier changes of the screen that it never saw by
    /// themselves. `replaces`: the picture before it wasn't encoded; `behind`: because the
    /// connection was behind.
    pub fn captured(&mut self, merged: u32, replaces: bool, behind: bool) {
        self.now.captured += 1;
        self.now.merged += u64::from(merged);
        self.now.replaced += u64::from(replaces);
        self.now.replaced_behind += u64::from(replaces && behind);
    }

    /// The encoder returned a frame at `now` of what was captured at `captured`.
    pub fn encoded(&mut self, captured: u64, now: u64) {
        self.now.encoded += 1;
        // The same picture encoded again (a keyframe that was asked for) is as old as it is.
        if captured > self.newest {
            self.newest = captured;
            self.delay.add(now.saturating_sub(captured));
        }
    }

    pub fn sent(&mut self, bytes: usize, udp: bool) {
        self.now.sent += 1;
        self.now.over_udp += u64::from(udp);
        self.now.bytes += bytes as u64;
    }

    /// A sharp picture of `bytes` was made in `us`. `sent` counts it too.
    pub fn sharpened(&mut self, bytes: usize, us: u64) {
        self.now.sharp += 1;
        self.now.sharp_bytes += bytes as u64;
        self.now.sharp_us += us;
    }

    /// `EVERY` has passed since the last line.
    pub fn due(&self, now: u64) -> bool {
        now.saturating_sub(self.last.t) >= EVERY.as_micros() as u64
    }

    /// The line for the time since the last one. `video`: size and codec.
    pub fn period(&mut self, now: u64, video: &str) -> String {
        self.now.t = now;
        let d = std::mem::take(&mut self.delay);
        let line = line("video", &self.last, &self.now, &d, video);
        self.earlier.merge(&d);
        self.last = self.now;
        line
    }

    /// The line for the whole session.
    pub fn total(&mut self, now: u64, video: &str) -> String {
        self.now.t = now;
        self.earlier.merge(&std::mem::take(&mut self.delay));
        line("video total", &self.start, &self.now, &self.earlier, video)
    }
}

fn line(label: &str, a: &Totals, b: &Totals, delay: &Histogram, video: &str) -> String {
    let us = b.t.saturating_sub(a.t).max(1);
    let since = |f: fn(&Totals) -> u64| f(b) - f(a);
    let per_s = |n: u64| n as f64 * 1e6 / us as f64;
    let path = match (since(|t| t.over_udp), since(|t| t.sent)) {
        (_, 0) => "nothing sent".to_string(),
        (0, _) => "TCP".to_string(),
        (u, n) if u == n => "UDP".to_string(),
        (u, n) => format!("{:.0}% of the frames over UDP", 100.0 * u as f64 / n as f64),
    };
    let sharp = match since(|t| t.sharp) {
        0 => String::new(),
        n => format!(", {n} sharp pictures ({} KB and {:.1} ms on average)", since(|t| t.sharp_bytes) / n / 1000, since(|t| t.sharp_us) as f64 / n as f64 / 1000.0),
    };
    let ms = |p| delay.percentile(p).map_or("–".to_string(), |v| format!("{:.1}", v / 1000.0));
    format!(
        "{label} {}: {path}, {video}, {:.1} fps captured, {:.1} encoded, {:.1} sent, {:.1} Mbps; captured to encoded p50/p95 ms: {}/{}; \
         pictures skipped {} ({} because the connection was behind), screen changes merged before capture {}{sharp}",
        duration(us),
        per_s(since(|t| t.captured)),
        per_s(since(|t| t.encoded)),
        per_s(since(|t| t.sent)),
        per_s(since(|t| t.bytes)) * 8.0 / 1e6,
        ms(50.0),
        ms(95.0),
        since(|t| t.replaced),
        since(|t| t.replaced_behind),
        since(|t| t.merged),
    )
}

/// Why the session ended. `relayed`: a managed session, where the other end of the connection is
/// Glide Cloud's relay.
pub fn why(end: &Closed, relayed: bool) -> String {
    match end {
        Closed::Local => "closed by this computer".into(),
        // `Closed` is written for the viewer: here the other side is the viewer.
        Closed::ByHost if relayed => "the viewer or the relay disconnected".into(),
        Closed::ByHost => "the viewer disconnected".into(),
        Closed::Lost(_) | Closed::Error(_) => end.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_a_minute_and_one_at_the_end() {
        let video = "1920x1080 HEVC";
        let mut l = VideoLog::new(1_000_000);
        for i in 0..900 {
            let t = 2_000_000 + i * 50_000;
            l.captured(u32::from(i == 5), i % 9 == 1, i % 18 == 1);
            if i % 9 != 0 {
                l.encoded(t, t + 8_000);
                l.sent(10_000, true);
            }
        }
        assert!(!l.due(60_999_999) && l.due(61_000_000));
        let p = l.period(61_000_000, video);
        assert!(p.starts_with("video 1 min 0 s: UDP, 1920x1080 HEVC, 15.0 fps captured, 13.3 encoded, 13.3 sent, 1.1 Mbps; captured to encoded p50/p95 ms: 8."), "{p}");
        assert!(p.ends_with("pictures skipped 100 (50 because the connection was behind), screen changes merged before capture 1"), "{p}");
        l.sharpened(300_000, 5_000);
        l.sharpened(500_000, 7_100);
        // A still screen: a keyframe of the old picture says nothing about delay.
        l.encoded(2_000_000, 90_000_000);
        l.sent(60_000, false);
        let p = l.period(121_000_000, video);
        assert!(p.starts_with("video 1 min 0 s: TCP, 1920x1080 HEVC, 0.0 fps captured, 0.0 encoded, 0.0 sent, 0.0 Mbps; captured to encoded p50/p95 ms: –/–; pictures skipped 0 "), "{p}");
        assert!(p.ends_with(" capture 0, 2 sharp pictures (400 KB and 6.0 ms on average)"), "{p}");
        assert!(l.period(181_000_000, video).starts_with("video 1 min 0 s: nothing sent, "));
        let t = l.total(201_000_000, video);
        assert!(t.starts_with("video total 3 min 20 s: 100% of the frames over UDP, 1920x1080 HEVC, 4.5 fps captured, 4.0 encoded, 4.0 sent, "), "{t}");
        assert!(t.contains("p50/p95 ms: 8."), "{t}");
    }

    #[test]
    fn the_reason_is_told_from_this_side() {
        for (end, relayed, want) in [
            (Closed::ByHost, false, "the viewer disconnected"),
            (Closed::ByHost, true, "the viewer or the relay disconnected"),
            (Closed::Local, false, "closed by this computer"),
            (Closed::Lost("connection reset".into()), false, "connection lost (connection reset)"),
        ] {
            assert_eq!(why(&end, relayed), want);
        }
    }
}

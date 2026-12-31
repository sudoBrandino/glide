//! Viewer transfer notes. Each transfer or paste fetch owns its samples for one connection.

use super::{count_files, human_bytes};
use std::time::{Duration, Instant};

const SAMPLE: Duration = Duration::from_secs(1);
const STALL: Duration = Duration::from_secs(5);
const CANCEL: &str = "Ctrl+Alt+Shift+X cancels";

/// Live progress of one active transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub incoming: bool,
    pub files: u32,
    /// Bytes acknowledged by the peer, written here, or consumed by a paste reader.
    pub done: u64,
    pub total: u64,
    last_advance: Option<Instant>,
    /// Newest first. Average up to four intervals, independent of chunk size and UI refreshes.
    samples: [Option<(Instant, u64)>; 5],
}

impl Progress {
    /// A resume position counts toward completion but tells us nothing about the new link.
    pub(crate) fn new(incoming: bool, files: u32, done: u64, total: u64) -> Self {
        Self { incoming, files, done, total, last_advance: None, samples: [None; 5] }
    }

    pub(crate) fn confirm(&mut self, done: u64, now: Instant) {
        if done <= self.done {
            return;
        }
        self.done = done.min(self.total);
        if self.last_advance.is_some_and(|last| now.duration_since(last) >= STALL) {
            self.samples.fill(None);
        }
        self.last_advance = Some(now);
        if self.samples[0].is_none_or(|(at, _)| now.duration_since(at) >= SAMPLE) {
            self.samples.rotate_right(1);
            self.samples[0] = Some((now, self.done));
        }
    }

    fn rate(&self, now: Instant) -> Option<f64> {
        if self.done >= self.total || now.duration_since(self.last_advance?) >= STALL {
            return None;
        }
        // Require two full intervals. A lone burst after setup isn't a speed estimate.
        let (end, done) = self.samples[0]?;
        let &(start, before) = self.samples[2..].iter().rev().flatten().next()?;
        Some((done - before) as f64 / end.duration_since(start).as_secs_f64())
    }

    fn detail(&self, now: Instant, compact: bool) -> String {
        let Some(pct) = (100 * u128::from(self.done)).checked_div(u128::from(self.total)) else {
            // Byte counts can't tell us whether the receiver has verified empty files.
            return if compact { format!("{} · 0 bytes", count_files(self.files)) } else { "0 bytes".into() };
        };
        let of = if compact { "/" } else { " of " };
        let mut text = format!("{pct}% · {}{of}{}", human_bytes(self.done), human_bytes(self.total));
        if let Some(rate) = self.rate(now) {
            let left = (self.total - self.done) as f64 / rate;
            text.push_str(&format!(" · {} · {}", speed(rate), time_left(left, compact)));
        }
        text
    }

    fn compact(&self, now: Instant) -> String {
        let what = if self.incoming { "Receiving" } else { "Sending" };
        format!("{what} {}", self.detail(now, true))
    }
}

fn speed(rate: f64) -> String {
    // Switch units before rounding would display 1000.0 of the smaller unit.
    if rate < 1.0 {
        "<1 B/s".into()
    } else if rate < 999.5 {
        format!("{rate:.0} B/s")
    } else if rate < 999_950.0 {
        format!("{:.1} KB/s", rate / 1e3)
    } else if rate < 999_950_000.0 {
        format!("{:.1} MB/s", rate / 1e6)
    } else {
        format!("{:.1} GB/s", rate / 1e9)
    }
}

fn time_left(seconds: f64, compact: bool) -> String {
    let (n, unit, short) = if seconds.round() < 60.0 {
        (seconds.max(1.0), "sec", "s")
    } else if (seconds / 60.0).round() < 60.0 {
        (seconds / 60.0, "min", "m")
    } else if (seconds / 3600.0).round() < 100.0 {
        (seconds / 3600.0, "hr", "h")
    } else {
        return if compact { ">99h left" } else { "over 99 hr left" }.into();
    };
    let n = n.round();
    if compact { format!("~{n}{short} left") } else { format!("about {n} {unit} left") }
}

/// The note wraps to at most four rows. Keep the shortcut ahead of variable-length details.
pub fn progress_line(transfers: &[Progress], host: &str) -> Option<String> {
    line_at(transfers, host, Instant::now())
}

fn line_at(transfers: &[Progress], host: &str, now: Instant) -> Option<String> {
    match transfers {
        [] => None,
        [p] => {
            let (what, way) = if p.incoming { ("Receiving", "from") } else { ("Sending", "to") };
            Some(format!("{CANCEL} · {what} {} {way} {host} — {}", count_files(p.files), p.detail(now, false)))
        }
        [a, b] => Some(format!("{CANCEL} · {} | {}", a.compact(now), b.compact(now))),
        _ => {
            // Several pastes may run alongside a send and a receive. Bound the note to two
            // directions. Keep their byte counts, but never attribute one fetch's speed to others.
            let mut parts = Vec::new();
            for incoming in [false, true] {
                let mut group = transfers.iter().filter(|p| p.incoming == incoming);
                let Some(mut p) = group.next().copied() else { continue };
                for other in group {
                    p = Progress::new(incoming, p.files.saturating_add(other.files), p.done.saturating_add(other.done), p.total.saturating_add(other.total));
                }
                parts.push(p.compact(now));
            }
            Some(format!("{CANCEL} · {}", parts.join(" | ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(start: Instant, incoming: bool, step: u64, total: u64) -> Progress {
        let mut p = Progress::new(incoming, 1, 0, total);
        for i in 0..=2 {
            p.confirm((i + 1) * step, start + Duration::from_secs(i));
        }
        p
    }

    #[test]
    fn empty_files_show_counts_without_claiming_completion() {
        let t = Instant::now();
        let send = Progress::new(false, 1, 0, 0);
        assert_eq!(line_at(&[send], "the Mac", t).unwrap(), "Ctrl+Alt+Shift+X cancels · Sending 1 file to the Mac — 0 bytes");

        let receive = running(t, true, 100, 900);
        let line = line_at(&[send, send, receive], "the Mac", t + 2 * SAMPLE).unwrap();
        assert_eq!(line, "Ctrl+Alt+Shift+X cancels · Sending 2 files · 0 bytes | Receiving 33% · 300 bytes/900 bytes · 100 B/s · ~6s left");
    }

    #[test]
    fn last_byte_of_a_large_resume_still_counts() {
        let t = Instant::now();
        let mut p = Progress::new(true, 1, u64::MAX - 4, u64::MAX);
        for i in 0..=2 {
            p.confirm(u64::MAX - 3 + i, t + Duration::from_secs(i));
        }
        let detail = p.detail(t + 2 * SAMPLE, false);
        assert!(detail.starts_with("99% · "));
        assert!(detail.ends_with("1 B/s · about 1 sec left"));
        p.confirm(u64::MAX, t + 3 * SAMPLE);
        assert!(p.detail(t + 3 * SAMPLE, false).starts_with("100% · "));
        assert_eq!(p.rate(t + 3 * SAMPLE), None);
    }

    #[test]
    fn only_advances_spread_over_two_intervals_count() {
        let t = Instant::now();
        let mut p = Progress::new(true, 3, 0, 444_000_000);
        p.confirm(7_200_000, t);
        p.confirm(9_600_000, t + SAMPLE);
        p.confirm(9_600_000, t + 2 * SAMPLE);
        p.confirm(0, t + 2 * SAMPLE);
        assert_eq!(p.done, 9_600_000);
        assert!(!p.detail(t + 2 * SAMPLE, false).contains("/s"));
        p.confirm(12_000_000, t + 2 * SAMPLE);
        assert_eq!(p.detail(t + 2 * SAMPLE, false), "2% · 12 MB of 444 MB · 2.4 MB/s · about 3 min left");
        p.confirm(14_000_000, t + Duration::from_millis(2010));
        assert_eq!(p.rate(t + 3 * SAMPLE), Some(2_400_000.0), "one burst doesn't change the rate");
    }

    #[test]
    fn recent_intervals_replace_old_ones_even_with_uneven_chunks() {
        let t = Instant::now();
        let mut p = running(t, false, 100, 10_000);
        for (sec, done) in [(3, 400), (4, 700), (5, 800), (6, 1100)] {
            p.confirm(done, t + Duration::from_secs(sec));
        }
        assert_eq!(p.rate(t + 6 * SAMPLE), Some(200.0));
    }

    #[test]
    fn idle_time_invalidates_samples_even_without_a_refresh() {
        let t = Instant::now();
        let mut p = running(t, true, 100, 1000);
        let idle = t + 2 * SAMPLE + STALL;
        p.confirm(300, idle - SAMPLE);
        assert_eq!(p.detail(idle, false), "30% · 300 bytes of 1.0 KB");
        p.confirm(500, idle);
        p.confirm(510, idle + SAMPLE);
        assert_eq!(p.rate(idle + SAMPLE), None);
        p.confirm(520, idle + 2 * SAMPLE);
        assert_eq!(p.rate(idle + 2 * SAMPLE), Some(10.0));
        p.confirm(1000, idle + 3 * SAMPLE);
        assert_eq!(p.detail(idle + 3 * SAMPLE, false), "100% · 1.0 KB of 1.0 KB");
        assert_eq!(Progress::new(true, 1, 0, 0).rate(t), None);
    }

    #[test]
    fn a_resume_or_an_identical_new_transfer_starts_fresh() {
        let t = Instant::now();
        let before = running(t, false, 300_000, 1_000_000);
        let next = t + 3 * SAMPLE;
        assert_eq!(before.rate(next), Some(300_000.0));
        let mut resumed = Progress::new(false, before.files, before.done, before.total);
        assert_eq!(resumed.detail(next, false), "90% · 900 KB of 1.0 MB");
        resumed.confirm(910_000, next);
        resumed.confirm(911_000, next + SAMPLE);
        assert_eq!(resumed.rate(next + SAMPLE), None);
        resumed.confirm(912_000, next + 2 * SAMPLE);
        assert_eq!(resumed.rate(next + 2 * SAMPLE), Some(1000.0));
        let mut new = Progress::new(false, before.files, 0, before.total);
        new.confirm(950_000, next);
        assert_eq!(new.rate(next), None);
    }

    #[test]
    fn simultaneous_directions_keep_separate_rates_and_one_cancel_hint() {
        let t = Instant::now();
        let send = running(t, false, 1000, 9000);
        let receive = running(t, true, 100, 9000);
        let now = t + 2 * SAMPLE;
        let line = line_at(&[send, receive], "the Mac", now).unwrap();
        assert_eq!(line, "Ctrl+Alt+Shift+X cancels · Sending 33% · 3.0 KB/9.0 KB · 1.0 KB/s · ~6s left | Receiving 3% · 300 bytes/9.0 KB · 100 B/s · ~1m left");
        let many = line_at(&[send, receive, send, send], "the Mac", now).unwrap();
        assert!(many.contains("Sending 33% · 9.0 KB/27 KB | Receiving"));
        assert_eq!(many.matches("/s").count(), 1);
        let only = line_at(&[receive], "the Mac", now).unwrap();
        assert!(only.starts_with("Ctrl+Alt+Shift+X cancels · Receiving 1 file from the Mac"));
        assert!(only.contains("100 B/s"));
        let mut active = send;
        active.confirm(7000, now + STALL - SAMPLE);
        let stalled = line_at(&[active, receive], "the Mac", now + STALL).unwrap();
        assert!(stalled.contains("1.0 KB/s") && !stalled.contains("100 B/s"));
        assert_eq!(progress_line(&[], "the Mac"), None);
    }

    #[test]
    fn units_are_decimal_and_time_is_rounded() {
        assert_eq!(speed(0.5), "<1 B/s");
        assert_eq!(speed(999.0), "999 B/s");
        assert_eq!(speed(999_999.0), "1.0 MB/s");
        assert_eq!(speed(1_500_000_000.0), "1.5 GB/s");
        assert_eq!(time_left(0.1, false), "about 1 sec left");
        assert_eq!(time_left(59.7, false), "about 1 min left");
        assert_eq!(time_left(3599.0, false), "about 1 hr left");
        assert_eq!(time_left(1e12, false), "over 99 hr left");
    }
}

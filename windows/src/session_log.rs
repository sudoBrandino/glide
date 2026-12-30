//! What the viewer log says about a session: one summary line a minute, one for the whole session
//! at its end, and why it ended. Numbers and states only: never names, clipboard text, file names
//! or window titles. Platform independent; `win::app` feeds it.
//!
//! Everything per frame is an atomic add or a histogram bucket, so it runs all the time (the
//! overlay's `latency::Tracker`, which needs a second record per frame from the host, doesn't).
//! Delays come from the capture time every VideoFrame carries and the Ping/Pong clock estimate:
//!
//! | stage | from → to |
//! |---|---|
//! | `mac+net` | captured on the Mac → received (encoding and network) |
//! | `queue` | received → decode start |
//! | `decode` | decode start → decoded |
//! | `present` | decoded → `Present()` call |
//! | `total` | captured → `Present()` call |

use crate::audio::Gaps;
use crate::net::Closed;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// How often a connected session logs a summary.
pub const EVERY: Duration = Duration::from_secs(60);
/// A longer gap between two presents is a still screen, not the frame rate.
const MOVING_US: u64 = 250_000;

/// Durations in µs, in buckets about 3 % wide. Fixed size: a session of any length costs the same.
pub(crate) struct Histogram {
    n: u64,
    buckets: Box<[u32; Histogram::BUCKETS]>,
}

impl Default for Histogram {
    fn default() -> Self {
        Histogram { n: 0, buckets: Box::new([0; Self::BUCKETS]) }
    }
}

impl Histogram {
    /// Each power of two is split into 32; the last bucket takes everything over 67 s.
    const SUB: u64 = 32;
    const BUCKETS: usize = 22 * 32;

    pub(crate) fn add(&mut self, us: u64) {
        let i = if us < Self::SUB {
            us
        } else {
            let shift = us.ilog2() as u64 - 5;
            (shift + 1) * Self::SUB + (us >> shift) - Self::SUB
        };
        let b = &mut self.buckets[(i as usize).min(Self::BUCKETS - 1)];
        *b = b.saturating_add(1);
        self.n += 1;
    }

    pub(crate) fn merge(&mut self, o: &Histogram) {
        self.n += o.n;
        for (a, b) in self.buckets.iter_mut().zip(o.buckets.iter()) {
            *a = a.saturating_add(*b);
        }
    }

    /// The `p`th percentile in µs (the middle of its bucket).
    pub(crate) fn percentile(&self, p: f64) -> Option<f64> {
        let rank = ((p / 100.0 * self.n as f64).ceil() as u64).max(1);
        let mut seen = 0;
        let i = self.buckets.iter().position(|&c| {
            seen += u64::from(c);
            seen >= rank
        })? as u64;
        if i < Self::SUB {
            return Some(i as f64);
        }
        let shift = i / Self::SUB - 1;
        Some((((i % Self::SUB + Self::SUB) << shift) as f64) + (1u64 << shift) as f64 / 2.0)
    }
}

/// When a frame reached this PC, both in this PC's `now_us()` time.
#[derive(Debug, Clone, Copy)]
pub struct Arrival {
    /// None until the clocks are synced, and for a refresh of an earlier capture.
    pub captured: Option<i64>,
    pub received: u64,
}

/// A decoded frame waiting for the present that shows it.
#[derive(Debug, Clone, Copy)]
pub struct Decoded {
    pub arrival: Arrival,
    pub start: u64,
    pub done: u64,
}

/// Delay distributions over one period.
#[derive(Default)]
struct Delays {
    mac_net: Histogram,
    queue: Histogram,
    decode: Histogram,
    present: Histogram,
    total: Histogram,
    /// Between presents while the picture moves.
    interval: Histogram,
}

impl Delays {
    fn merge(&mut self, o: &Delays) {
        self.mac_net.merge(&o.mac_net);
        self.queue.merge(&o.queue);
        self.decode.merge(&o.decode);
        self.present.merge(&o.present);
        self.total.merge(&o.total);
        self.interval.merge(&o.interval);
    }
}

#[derive(Default)]
struct Presents {
    delays: Delays,
    last: Option<u64>,
}

#[derive(Default)]
struct PathTime {
    udp: bool,
    since: u64,
    udp_us: u64,
}

/// Counters the receive and render threads feed. They only grow; `SessionLog` takes differences.
#[derive(Default)]
pub struct SessionStats {
    received: AtomicU64,
    pub keyframe_requests: AtomicU64,
    udp_abandoned: AtomicU64,
    udp_resyncs: AtomicU64,
    pub overflows: AtomicU64,
    pub restarts: AtomicU64,
    path: Mutex<PathTime>,
    presents: Mutex<Presents>,
}

impl SessionStats {
    /// A new connection.
    pub fn start(&self, now: u64) {
        *self.path.lock().unwrap() = PathTime { since: now, ..Default::default() };
        *self.presents.lock().unwrap() = Presents::default();
    }

    pub fn received(&self) {
        self.received.fetch_add(1, Ordering::Relaxed);
    }

    pub fn udp_lost(&self, abandoned: u64, resyncs: u64) {
        self.udp_abandoned.fetch_add(abandoned, Ordering::Relaxed);
        self.udp_resyncs.fetch_add(resyncs, Ordering::Relaxed);
    }

    pub fn video_path(&self, udp: bool, now: u64) {
        let mut p = self.path.lock().unwrap();
        if p.udp {
            p.udp_us += now.saturating_sub(p.since);
        }
        p.udp = udp;
        p.since = now;
    }

    /// One `Present()` call at `t` that showed `frames` (none: only a frame of the sharp layer).
    pub fn presented(&self, frames: &[Decoded], t: u64) {
        let mut p = self.presents.lock().unwrap();
        if let Some(gap) = p.last.replace(t).map(|l| t.saturating_sub(l)).filter(|&g| g <= MOVING_US) {
            p.delays.interval.add(gap);
        }
        for f in frames {
            let (d, a) = (&mut p.delays, f.arrival);
            // The clock estimate can be off by a fraction of a millisecond: never below zero.
            if let Some(c) = a.captured {
                d.mac_net.add((a.received as i64).saturating_sub(c).max(0) as u64);
                d.total.add((t as i64).saturating_sub(c).max(0) as u64);
            }
            d.queue.add(f.start.saturating_sub(a.received));
            d.decode.add(f.done.saturating_sub(f.start));
            d.present.add(t.saturating_sub(f.done));
        }
    }

    fn totals(&self, now: u64, shared: Counters) -> Totals {
        let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let p = self.path.lock().unwrap();
        Totals {
            t: now,
            received: load(&self.received),
            keyframe_requests: load(&self.keyframe_requests),
            udp_abandoned: load(&self.udp_abandoned),
            udp_resyncs: load(&self.udp_resyncs),
            overflows: load(&self.overflows),
            restarts: load(&self.restarts),
            udp_us: p.udp_us + if p.udp { now.saturating_sub(p.since) } else { 0 },
            shared,
        }
    }

    fn take_delays(&self) -> Delays {
        std::mem::take(&mut self.presents.lock().unwrap().delays)
    }
}

/// Running totals the viewer keeps anyway (for the overlay).
#[derive(Debug, Clone, Copy, Default)]
pub struct Counters {
    pub presented: u64,
    pub bytes: u64,
    pub decode_errors: u64,
    pub audio: AudioTotals,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AudioTotals {
    pub gaps: Gaps,
    pub lost_packets: u64,
    /// Times the output device itself ran dry.
    pub device_starved: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct Totals {
    t: u64,
    received: u64,
    keyframe_requests: u64,
    udp_abandoned: u64,
    udp_resyncs: u64,
    overflows: u64,
    restarts: u64,
    udp_us: u64,
    shared: Counters,
}

/// How things are when a line is written.
#[derive(Debug, Clone, Default)]
pub struct Now {
    /// "3840x2160 HEVC 4:2:0"
    pub video: String,
    pub rtt_ms: Option<f64>,
    pub audio: AudioState,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum AudioState {
    /// Turned off for this run (`--no-audio`, config "audio": false).
    #[default]
    Disabled,
    Muted,
    /// The host sends no audio.
    NoStream,
    /// The output device failed (its own log line says how).
    Error,
    /// Capture on the Mac → speaker, once the clocks are synced.
    Playing(Option<f64>),
}

/// The lines of one connection.
pub struct SessionLog {
    start: Totals,
    last: Totals,
    /// Every finished period.
    delays: Delays,
}

impl SessionLog {
    pub fn new(stats: &SessionStats, now: u64, c: Counters) -> SessionLog {
        stats.start(now);
        let t = stats.totals(now, c);
        SessionLog { start: t, last: t, delays: Delays::default() }
    }

    /// `EVERY` has passed since the last line.
    pub fn due(&self, now: u64) -> bool {
        now.saturating_sub(self.last.t) >= EVERY.as_micros() as u64
    }

    /// The line for the time since the last one.
    pub fn period(&mut self, stats: &SessionStats, now: u64, c: Counters, state: &Now) -> String {
        let (d, t) = (stats.take_delays(), stats.totals(now, c));
        let line = line("session", &self.last, &t, &d, state);
        self.delays.merge(&d);
        self.last = t;
        line
    }

    /// The line for the whole session.
    pub fn total(&mut self, stats: &SessionStats, now: u64, c: Counters, state: &Now) -> String {
        self.delays.merge(&stats.take_delays());
        let end = stats.totals(now, c);
        // A single frame before a stall can round to 0.0 fps. Distinguish no video from
        // video that reached this viewer but never made it to the display.
        let received = end.received.saturating_sub(self.start.received);
        let shown = c.presented.saturating_sub(self.start.shared.presented);
        let summary = line("session total", &self.start, &end, &self.delays, state);
        format!("{summary}; frames received {received}, shown {shown}")
    }

    /// How long the session has lasted.
    pub fn lasted(&self, now: u64) -> String {
        duration(now.saturating_sub(self.start.t))
    }
}

pub(crate) fn duration(us: u64) -> String {
    let s = (us + 500_000) / 1_000_000;
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

fn line(label: &str, a: &Totals, b: &Totals, d: &Delays, now: &Now) -> String {
    let us = b.t.saturating_sub(a.t).max(1);
    let secs = us as f64 / 1e6;
    let since = |f: fn(&Totals) -> u64| f(b).saturating_sub(f(a));
    let path = match (100.0 * since(|t| t.udp_us) as f64 / us as f64).round() as u64 {
        0 => "TCP".to_string(),
        100.. => "UDP".to_string(),
        n => format!("UDP {n}% of the time"),
    };
    // The median gap between presents: 120 or 60 while the picture moves, however long it was still.
    let moving = d.interval.percentile(50.0).filter(|&g| g > 0.0).map_or(String::new(), |g| format!(", {:.0} while moving", 1e6 / g));
    let stage = |name: &str, h: &Histogram| {
        let ms = |p| h.percentile(p).map_or("–".to_string(), |v| format!("{:.1}", v / 1000.0));
        format!("{name} {}/{}", ms(50.0), ms(95.0))
    };
    format!(
        "{label} {}: {path}, {}, {:.1} fps shown of {:.1} received{moving}, {:.1} Mbps; \
         delay p50/p95 ms: {}, {}, {}, {}, {}, rtt {}; \
         UDP frames abandoned {}, keyframe requests {} + {} over UDP, queue overflows {}, decode errors {}, video restarts {}; {}",
        duration(us),
        now.video,
        since(|t| t.shared.presented) as f64 / secs,
        since(|t| t.received) as f64 / secs,
        since(|t| t.shared.bytes) as f64 * 8.0 / 1e6 / secs,
        stage("total", &d.total),
        stage("mac+net", &d.mac_net),
        stage("queue", &d.queue),
        stage("decode", &d.decode),
        stage("present", &d.present),
        now.rtt_ms.map_or("–".to_string(), |r| format!("{r:.1}")),
        since(|t| t.udp_abandoned),
        since(|t| t.keyframe_requests),
        since(|t| t.udp_resyncs),
        since(|t| t.overflows),
        since(|t| t.shared.decode_errors),
        since(|t| t.restarts),
        audio(&a.shared.audio, &b.shared.audio, now.audio),
    )
}

fn audio(a: &AudioTotals, b: &AudioTotals, state: AudioState) -> String {
    let state = match state {
        AudioState::Disabled => return "audio disabled".into(),
        AudioState::Muted => "audio muted".to_string(),
        AudioState::NoStream => "no audio stream".to_string(),
        AudioState::Error => "audio device error".to_string(),
        AudioState::Playing(None) => "audio on".to_string(),
        AudioState::Playing(Some(ms)) => format!("audio {ms:.0} ms"),
    };
    let secs = |a: f64, b: f64| (b - a).max(0.0) / 1000.0;
    let mut t = format!(
        "{state}, underruns {} ({:.1} s silent, {:.1} s bridged), source pauses {} ({:.1} s silent), packets lost {}, device ran dry {}",
        b.gaps.underruns.saturating_sub(a.gaps.underruns),
        secs(a.gaps.underrun_ms, b.gaps.underrun_ms),
        secs(a.gaps.bridged_ms, b.gaps.bridged_ms),
        b.gaps.pauses.saturating_sub(a.gaps.pauses),
        secs(a.gaps.pause_ms, b.gaps.pause_ms),
        b.lost_packets.saturating_sub(a.lost_packets),
        b.device_starved.saturating_sub(a.device_starved),
    );
    // Not counted above yet: only what arrives next tells a pause from late audio.
    if let Some(ms) = b.gaps.quiet_ms.filter(|&ms| ms >= 1000.0) {
        t.push_str(&format!(", nothing received for {:.0} s", ms / 1000.0));
    }
    t
}

/// Why this PC closed the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalClose {
    Window,
    Disconnect,
    Reconnect,
    ForgetHost,
    ManagedSession,
    /// The organization turned LAN mode off.
    Policy,
    /// This PC can't decode HEVC after all: the next connection asks for H.264.
    Codec,
}

/// Why a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// This PC closed it (None: no part of the viewer said why).
    Local(Option<LocalClose>),
    Net(Closed),
}

impl End {
    /// `net`: what the connection reported. `local`: this PC asked to close it, and why. A close
    /// from this side also breaks the pending read or write, so only an end the network saw first
    /// counts as the network's.
    pub fn new(net: Closed, local: Option<LocalClose>) -> End {
        match net {
            Closed::Local => End::Local(local),
            n => End::Net(n),
        }
    }
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            End::Local(None) => "closed by this PC",
            End::Local(Some(l)) => match l {
                LocalClose::Window => "closed by the user (window closed)",
                LocalClose::Disconnect => "closed by the user (Disconnect)",
                LocalClose::Reconnect => "closed by the user (Reconnect)",
                LocalClose::ForgetHost => "closed by the user (Forget host)",
                LocalClose::ManagedSession => "closed by the user (starting a Glide Cloud session)",
                LocalClose::Policy => "closed by this PC (LAN mode turned off by your organization)",
                LocalClose::Codec => "closed by this PC (HEVC can't be decoded here; H.264 from now on)",
            },
            End::Net(c) => return c.fmt(f),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1000;
    const SEC: u64 = 1_000_000;

    #[test]
    fn histogram_percentiles_are_within_two_percent() {
        let mut h = Histogram::default();
        assert_eq!(h.percentile(50.0), None);
        for v in 1..=10_000u64 {
            h.add(v * 10);
        }
        for p in [1.0, 50.0, 95.0, 100.0] {
            let (got, want) = (h.percentile(p).unwrap(), p * 1000.0);
            assert!((got / want - 1.0).abs() < 0.02, "p{p}: {got} for {want}");
        }
        let mut one = Histogram::default();
        for v in [0, 7, 31] {
            one.add(v);
        }
        assert_eq!(one.percentile(100.0), Some(31.0), "exact below 32 µs");
        // Absurd values (a hostile capture time) land in the last bucket.
        one.add(u64::MAX);
        assert!(one.percentile(100.0).unwrap() > 60e6);
        h.merge(&one);
        assert_eq!(h.n, 10_004);
    }

    fn state() -> Now {
        Now { video: "3840x2160 HEVC 4:2:0".into(), rtt_ms: Some(1.24), audio: AudioState::Playing(Some(57.6)) }
    }

    /// `n` frames, 1 s / `fps` apart: 12 ms to arrive, 0.2 queued, 3 to decode, 4 to present.
    fn play(s: &SessionStats, from: u64, n: u64, fps: u64) {
        for i in 0..n {
            let r = from + i * SEC / fps;
            s.received();
            let arrival = Arrival { captured: Some(r as i64 - 12 * MS as i64), received: r };
            s.presented(&[Decoded { arrival, start: r + 200, done: r + 3200 }], r + 7200);
        }
    }

    #[test]
    fn lines_cover_the_period_and_the_session() {
        let s = SessionStats::default();
        s.received(); // an earlier connection's
        s.udp_lost(9, 9);
        let t0 = 5 * SEC;
        let mut c = Counters { presented: 700, bytes: 1 << 40, ..Default::default() };
        c.audio.gaps.underruns = 40;
        let mut log = SessionLog::new(&s, t0, c);
        assert!(!log.due(t0 + 59 * SEC));
        assert!(log.due(t0 + 60 * SEC));

        // 20 s of motion at 120 fps in the first minute, on UDP after 15 s.
        s.video_path(true, t0 + 15 * SEC);
        play(&s, t0 + 20 * SEC, 2400, 120);
        s.udp_lost(2, 1);
        s.keyframe_requests.fetch_add(1, Ordering::Relaxed);
        s.overflows.fetch_add(3, Ordering::Relaxed);
        s.restarts.fetch_add(1, Ordering::Relaxed);
        c.presented += 2400;
        c.bytes += 60 * 1_250_000;
        c.audio = AudioTotals {
            gaps: Gaps { underruns: 42, underrun_ms: 340.0, bridged_ms: 120.0, pauses: 3, pause_ms: 12_400.0, quiet_ms: Some(35_200.0) },
            lost_packets: 5,
            device_starved: 1,
        };
        assert_eq!(
            log.period(&s, t0 + 60 * SEC, c, &state()),
            "session 1 min 0 s: UDP 75% of the time, 3840x2160 HEVC 4:2:0, 40.0 fps shown of 40.0 received, 120 while moving, 10.0 Mbps; \
             delay p50/p95 ms: total 19.2/19.2, mac+net 11.9/11.9, queue 0.2/0.2, decode 3.0/3.0, present 4.0/4.0, rtt 1.2; \
             UDP frames abandoned 2, keyframe requests 1 + 1 over UDP, queue overflows 3, decode errors 0, video restarts 1; \
             audio 58 ms, underruns 2 (0.3 s silent, 0.1 s bridged), source pauses 3 (12.4 s silent), packets lost 5, device ran dry 1, nothing received for 35 s"
        );
        assert!(!log.due(t0 + 119 * SEC));

        // A still second minute: nothing from the first one leaks in.
        let quiet = Now { rtt_ms: None, audio: AudioState::Disabled, ..state() };
        c.audio.gaps.quiet_ms = None;
        assert_eq!(
            log.period(&s, t0 + 120 * SEC, c, &quiet),
            "session 1 min 0 s: UDP, 3840x2160 HEVC 4:2:0, 0.0 fps shown of 0.0 received, 0.0 Mbps; \
             delay p50/p95 ms: total –/–, mac+net –/–, queue –/–, decode –/–, present –/–, rtt –; \
             UDP frames abandoned 0, keyframe requests 0 + 0 over UDP, queue overflows 0, decode errors 0, video restarts 0; audio disabled"
        );

        // The end covers all of it, the unfinished period included.
        play(&s, t0 + 121 * SEC, 60, 60);
        s.udp_lost(1, 0);
        let end = log.total(&s, t0 + 125 * SEC, c, &Now { audio: AudioState::Muted, ..state() });
        assert!(end.starts_with("session total 2 min 5 s: UDP 88% of the time, "), "{end}");
        assert!(end.contains(" of 19.7 received, 120 while moving"), "{end}");
        assert!(end.contains("UDP frames abandoned 3, keyframe requests 1 + 1"), "{end}");
        assert!(end.ends_with("audio muted, underruns 2 (0.3 s silent, 0.1 s bridged), source pauses 3 (12.4 s silent), packets lost 5, device ran dry 1; frames received 2460, shown 2400"), "{end}");
        assert_eq!(log.lasted(t0 + 3725 * SEC), "1 h 2 min");

        // The next connection starts from zero.
        let mut next = SessionLog::new(&s, t0 + 200 * SEC, c);
        let l = next.total(&s, t0 + 210 * SEC, c, &state());
        assert!(l.starts_with("session total 10 s: TCP, "), "{l}");
        assert!(l.contains("total –/–") && l.contains("abandoned 0, keyframe requests 0 + 0"), "{l}");
        assert!(l.ends_with("frames received 0, shown 0"), "{l}");
        s.received();
        let l = next.total(&s, t0 + 300 * SEC, c, &state());
        assert!(l.ends_with("frames received 1, shown 0"), "{l}");
    }

    #[test]
    fn unsynced_clocks_leave_out_what_needs_them() {
        let s = SessionStats::default();
        let mut log = SessionLog::new(&s, 0, Counters::default());
        let d = Decoded { arrival: Arrival { captured: None, received: 10 * MS }, start: 11 * MS, done: 13 * MS };
        s.presented(&[d, d], 14 * MS);
        // Clock error: "captured" after it was received. Zero, not a huge number.
        s.presented(&[Decoded { arrival: Arrival { captured: Some(21 * MS as i64), received: 20 * MS }, start: 20 * MS, done: 20 * MS }], 20 * MS);
        let l = log.total(&s, SEC, Counters::default(), &Now::default());
        assert!(l.contains("total 0.0/0.0, mac+net 0.0/0.0, queue 1.0/1.0"), "{l}");
    }

    #[test]
    fn a_log_day_stays_small() {
        // 24 h of lines, each with an rfc 3339 timestamp, must not fill the 2 MB log (viewer_log).
        let s = SessionStats::default();
        let mut log = SessionLog::new(&s, 0, Counters::default());
        let l = log.period(&s, 60 * SEC, Counters::default(), &state());
        assert!(((l.len() + 200) * 24 * 60) < crate::viewer_log::LIMIT as usize, "{} bytes", l.len());
    }

    #[test]
    fn end_reasons() {
        let end = |n, l| End::new(n, l).to_string();
        assert_eq!(end(Closed::Local, Some(LocalClose::Window)), "closed by the user (window closed)");
        assert_eq!(end(Closed::Local, Some(LocalClose::Disconnect)), "closed by the user (Disconnect)");
        assert_eq!(end(Closed::Local, None), "closed by this PC");
        assert_eq!(end(Closed::ByHost, None), "closed by the host");
        // The host was first, whatever the user did right after.
        assert_eq!(end(Closed::ByHost, Some(LocalClose::Window)), "closed by the host");
        assert_eq!(end(Closed::Lost("connection reset".into()), None), "connection lost (connection reset)");
        assert_eq!(end(Closed::Error("bad record length 3".into()), None), "error (bad record length 3)");
    }
}

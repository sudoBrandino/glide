//! Stats overlay (HUD) model: rate computation from cumulative counters and the text lines.
//! Platform independent; `ui::session::Panels::stats` draws the lines.

use crate::protocol::Mode;

/// Cumulative counters sampled at one instant.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Counters {
    pub t_us: u64,
    pub decoded: u64,
    pub presented: u64,
    pub bytes: u64,
    pub decode_us: u64,
}

/// Rates between two samples.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rates {
    pub fps: f64,
    pub mbps: f64,
    /// Mean decode (+ canvas copy) time per decoded frame, ms. None if nothing was decoded.
    pub decode_ms: Option<f64>,
    /// Time per presented frame in the same sample, when there's enough motion to compare.
    pub frame_ms: Option<f64>,
}

pub fn rates(prev: &Counters, now: &Counters) -> Rates {
    let elapsed = now.t_us.saturating_sub(prev.t_us);
    let dt = (elapsed as f64 / 1e6).max(0.001);
    let dec = now.decoded.saturating_sub(prev.decoded);
    let shown = now.presented.saturating_sub(prev.presented);
    let fps = shown as f64 / dt;
    // Both viewers sample every 500 ms. Ignore extra UI ticks, gaps while hidden and
    // sparse samples, and rates above the viewers' 240 fps ceiling. A present
    // can straddle two samples, so skip comparisons if it lacks a decode here.
    let active = (250_000..=750_000).contains(&elapsed) && shown >= 10 && dec >= shown && fps <= 240.0;
    Rates {
        fps,
        mbps: now.bytes.saturating_sub(prev.bytes) as f64 * 8.0 / dt / 1e6,
        decode_ms: (dec > 0).then(|| now.decode_us.saturating_sub(prev.decode_us) as f64 / dec as f64 / 1000.0),
        frame_ms: active.then(|| 1000.0 / fps),
    }
}

/// Audio state for the HUD (None in `HudInfo` = audio disabled with --no-audio / config).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioHud {
    pub muted: bool,
    /// The host is sending audio (an AudioConfig arrived).
    pub streaming: bool,
    /// Estimated host capture → speaker latency (needs ping clock sync).
    pub e2e_ms: Option<f64>,
    /// Jitter buffer + device queue, ms (shown when e2e isn't known yet).
    pub buffer_ms: f64,
    pub underruns: u64,
    pub error: Option<String>,
}

pub fn audio_line(a: &AudioHud) -> String {
    if a.muted {
        return "audio muted (Ctrl+Alt+Shift+A)".into();
    }
    if let Some(e) = &a.error {
        return format!("audio error: {e}");
    }
    if !a.streaming {
        return "audio: no stream".into();
    }
    let mut t = match a.e2e_ms {
        Some(ms) => format!("audio {ms:.0} ms"),
        None => format!("audio buf {:.0} ms", a.buffer_ms),
    };
    t.push_str(&format!("   underruns {}", a.underruns));
    t
}

/// Everything the HUD shows.
#[derive(Debug, Clone, Default)]
pub struct HudInfo {
    pub host_name: String,
    /// Some while not connected (status line).
    pub status: Option<String>,
    pub video: (u16, u16),
    pub udp_video: bool,
    pub codec: String,
    pub chroma: String,
    pub decoder: String,
    pub rates: Rates,
    /// Whole seconds since this connection started, shared by all windows.
    pub session_secs: u64,
    /// Encoded video payload for this window since the connection started.
    pub video_bytes: u64,
    pub rtt_ms: Option<f64>,
    pub mode: Option<Mode>,
    /// The most recent canvas update came from the 4:4:4 sharp layer.
    pub showing_sharp: bool,
    pub sharp_frames: u64,
    pub rect_frames: u64,
    pub decode_errors: u64,
    pub view: (u16, u16),
    pub keyboard_captured: bool,
    pub audio: Option<AudioHud>,
    /// Latency breakdown (p50 over the last 2 s); None until the host sends FrameTiming.
    pub latency: Option<crate::latency::Summary>,
    /// Latency test mode (Ctrl+Alt+Shift+L): reading the host's test pattern.
    pub latency_test: bool,
    /// The other computer's display, and on a Mac its mode and preference: "DELL U2723QE · 1920×1080
    /// Retina (automatic)".
    pub display: Option<String>,
}

fn ms(v: Option<f64>) -> String {
    v.map_or("–".to_string(), |x| format!("{x:.1}"))
}

/// The latency breakdown line(s): p50s of capture→encoded (host), network, decode,
/// present→scan-out and the glass-to-glass estimate.
pub fn latency_lines(l: &crate::latency::Summary, test: bool) -> Vec<String> {
    let mut v = Vec::with_capacity(2);
    if l.n == 0 {
        v.push("latency: waiting for frames".into());
    } else {
        let total = if l.total_has_scanout { "glass" } else { "→present" };
        v.push(format!(
            "lat p50  enc {}  net {}  dec {}  scan {}  {total} {} ms",
            ms(l.host),
            ms(l.network),
            ms(l.decode),
            ms(l.scanout),
            ms(l.total)
        ));
    }
    if test {
        v.push(match (l.gt_n, l.gt_to_scanout.or(l.gt_to_present)) {
            (0, _) | (_, None) => "latency test: looking for the pattern…".into(),
            (n, Some(g)) => format!(
                "test pattern → {} p50 {g:.1} ms  (n {n})",
                if l.gt_to_scanout.is_some() { "screen" } else { "present" }
            ),
        });
    }
    v
}

fn rate_line(i: &HudInfo) -> String {
    let dec = i.rates.decode_ms.map_or("–".to_string(), |d| format!("{d:.1} ms"));
    let rtt = i.rtt_ms.map_or("–".to_string(), |r| format!("{r:.1} ms"));
    format!("{:>3.0} fps   decode {dec}   rtt {rtt}", i.rates.fps)
}

fn overlay_rate_line(i: &HudInfo) -> String {
    // At 90% of the observed frame interval, show what decode is using out of it.
    // Use the existing row and leave latency-test readings alone.
    match (i.latency_test, i.rates.decode_ms, i.rates.frame_ms) {
        (false, Some(dec), Some(frame)) if frame.is_finite() && frame > 0.0 && dec.is_finite() && dec * 10.0 >= frame * 9.0 => {
            let rtt = i.rtt_ms.map_or("–".to_string(), |r| format!("{r:.1}ms"));
            format!("{:>3.0}fps high dec {dec:.1}/{frame:.1}ms rtt {rtt}", i.rates.fps)
        }
        _ => rate_line(i),
    }
}

/// GLIDE_EXIT_AFTER reports the original counters without session totals or guidance.
#[cfg(any(windows, test))]
pub(crate) fn diagnostic_lines(i: &HudInfo, overlay: &[String]) -> Vec<String> {
    let mut diagnostic = overlay.to_vec();
    if i.status.is_none() {
        diagnostic.remove(1);
        diagnostic[1] = rate_line(i);
    }
    diagnostic
}

/// The HUD text, one entry per line. While connected, the second is the connection's time and total.
pub fn lines(i: &HudInfo) -> Vec<String> {
    let mut v = Vec::with_capacity(8);
    v.push(format!("Glide · {}", i.host_name));
    if let Some(s) = &i.status {
        v.extend(s.lines().map(String::from));
        v.push(format!("view {}x{}", i.view.0, i.view.1));
        return v;
    }
    // Not in the heading: its digits differ in width, so a running clock would move the rest of it.
    let s = i.session_secs;
    v.push(format!("session {:02}:{:02}:{:02}   video received {}", s / 3600, s / 60 % 60, s % 60, crate::files::human_bytes(i.video_bytes)));
    v.push(overlay_rate_line(i));
    let path = if i.udp_video { "UDP" } else { "TCP" };
    v.push(format!("{:.1} Mbps {path}   {}x{} {} {}", i.rates.mbps, i.video.0, i.video.1, i.codec, i.chroma));
    let layer = match i.mode {
        Some(Mode::Hybrid) => {
            if i.showing_sharp {
                "4:4:4"
            } else {
                "4:2:0"
            }
        }
        Some(Mode::Sharp) => "4:4:4",
        _ => "4:2:0",
    };
    let mode = i.mode.map_or("?", |m| m.name());
    v.push(format!("mode {mode} [{layer}]   sharp {}   rects {}", i.sharp_frames, i.rect_frames));
    let mut last = format!("view {}x{}   {}", i.view.0, i.view.1, i.decoder);
    if let Some(d) = &i.display {
        last.push_str(&format!("   display {d}"));
    }
    if i.decode_errors > 0 {
        last.push_str(&format!("   {} decode errors", i.decode_errors));
    }
    v.push(last);
    if let Some(a) = &i.audio {
        v.push(audio_line(a));
    }
    if let Some(l) = &i.latency {
        v.extend(latency_lines(l, i.latency_test));
    }
    if !i.keyboard_captured {
        v.push("keyboard released (Ctrl+Alt+Shift+K)".into());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_text() {
        let mut a = AudioHud::default();
        assert_eq!(audio_line(&a), "audio: no stream");
        a.streaming = true;
        a.buffer_ms = 46.2;
        assert_eq!(audio_line(&a), "audio buf 46 ms   underruns 0");
        a.e2e_ms = Some(58.4);
        a.underruns = 2;
        assert_eq!(audio_line(&a), "audio 58 ms   underruns 2");
        a.error = Some("device lost".into());
        assert_eq!(audio_line(&a), "audio error: device lost");
        a.muted = true;
        assert!(audio_line(&a).starts_with("audio muted"));
    }

    #[test]
    fn rate_math() {
        let a = Counters { t_us: 1_000_000, decoded: 10, presented: 10, bytes: 0, decode_us: 0 };
        let b = Counters { t_us: 1_500_000, decoded: 40, presented: 40, bytes: 1_250_000, decode_us: 60_000 };
        let r = rates(&a, &b);
        assert!((r.fps - 60.0).abs() < 1e-9);
        assert!((r.mbps - 20.0).abs() < 1e-9);
        assert!((r.decode_ms.unwrap() - 2.0).abs() < 1e-9);
        let idle = rates(&b, &Counters { t_us: 2_000_000, ..b });
        assert_eq!(idle.fps, 0.0);
        assert_eq!(idle.decode_ms, None);
        // counters reset (new session) never underflow
        let r = rates(&b, &Counters { t_us: 2_000_000, ..Default::default() });
        assert_eq!(r.fps, 0.0);
    }

    #[test]
    fn high_decode_uses_the_observed_interval_without_changing_diagnostics() {
        let now = Counters { t_us: 500_000, decoded: 30, presented: 30, decode_us: 450_000, ..Default::default() };
        let mut info = HudInfo { rates: rates(&Counters::default(), &now), rtt_ms: Some(2.5), ..Default::default() };
        let overlay = lines(&info);
        assert_eq!(overlay[2], " 60fps high dec 15.0/16.7ms rtt 2.5ms");
        let diagnostic = diagnostic_lines(&info, &overlay);
        assert_eq!(diagnostic[1], " 60 fps   decode 15.0 ms   rtt 2.5 ms");
        assert_eq!(diagnostic[2..], overlay[3..]);
        assert_eq!(overlay[2].len(), diagnostic[1].len());

        info.latency_test = true;
        let test = lines(&info);
        assert_eq!(test[2], diagnostic[1]);
        assert_eq!(test.len(), overlay.len());
        info.latency_test = false;
        // The same decode time takes less of the interval at 30 fps.
        info.rates = rates(&Counters::default(), &Counters { presented: 15, ..now });
        assert_eq!(lines(&info)[2], " 30 fps   decode 15.0 ms   rtt 2.5 ms");
        info.rates = rates(&Counters::default(), &Counters { decode_us: 449_999, ..now });
        assert_eq!(lines(&info)[2], diagnostic[1]);
        info.status = Some("Reconnecting…".into());
        assert_eq!(diagnostic_lines(&info, &lines(&info)), lines(&info));
    }

    #[test]
    fn pressure_stays_within_the_existing_panel_even_without_rtt() {
        for presented in [10, 15, 30, 60, 120] {
            let now = Counters { t_us: 500_000, decoded: presented, presented, decode_us: 490_000, ..Default::default() };
            let mut info = HudInfo { rates: rates(&Counters::default(), &now), keyboard_captured: true, ..Default::default() };
            let overlay = lines(&info);
            assert!(overlay[2].contains("high dec") && overlay[2].ends_with("rtt –"));
            info.latency_test = true;
            let normal = lines(&info);
            let width = |rows: &[String]| rows.iter().map(|s| s.chars().count()).max();
            assert_eq!(width(&overlay), width(&normal));
            assert_eq!(overlay.len(), normal.len());
        }
    }

    #[test]
    fn decode_pressure_needs_enough_frames_and_a_valid_sampling_interval() {
        let before = Counters { t_us: 1_000_000, ..Default::default() };
        for (elapsed, decoded, presented) in [
            (500_000, 0, 0),
            (500_000, 9, 9),
            (500_000, 30, 1),
            (500_000, 1, 30),
            (500_000, 121, 121),
            (0, 30, 30),
            (100_000, 12, 12),
            (5_000_000, 300, 300),
        ] {
            let now = Counters { t_us: before.t_us + elapsed, decoded, presented, decode_us: 500_000, ..Default::default() };
            assert_eq!(rates(&before, &now).frame_ms, None, "{now:?}");
        }
    }

    #[test]
    fn connection_stats_are_independent_of_the_sampling_clock() {
        let before = Counters { t_us: 1_000_000, bytes: 1_000, ..Default::default() };
        for t_us in [before.t_us, 0, 2_000_000] {
            let now = Counters { t_us, bytes: 1_200_000, ..Default::default() };
            let info = HudInfo {
                host_name: "PC".into(),
                rates: rates(&before, &now),
                session_secs: 3723,
                video_bytes: now.bytes,
                ..Default::default()
            };
            assert_eq!(lines(&info)[..2], ["Glide · PC", "session 01:02:03   video received 1.2 MB"]);
        }
    }

    #[test]
    fn session_time_does_not_wrap_at_24_hours() {
        let mut info = HudInfo::default();
        for (seconds, time) in [
            (59, "00:00:59"),
            (60, "00:01:00"),
            (3599, "00:59:59"),
            (3600, "01:00:00"),
            (86_400, "24:00:00"),
            (360_001, "100:00:01"),
        ] {
            info.session_secs = seconds;
            assert_eq!(lines(&info)[1], format!("session {time}   video received 0 bytes"));
        }
    }

    #[test]
    fn video_total_only_changes_its_own_line_while_connected() {
        let mut info = HudInfo::default();
        let original = lines(&info);
        for (bytes, text) in [
            (0, "0 bytes"),
            (1_000, "1.0 KB"),
            (1_200_000, "1.2 MB"),
            (5_600_000_000, "5.6 GB"),
            (u64::MAX, "18446744 TB"),
        ] {
            info.video_bytes = bytes;
            let shown = lines(&info);
            assert_eq!(shown[1], format!("session 00:00:00   video received {text}"));
            assert_eq!((&shown[0], &shown[2..]), (&original[0], &original[2..]));
        }
        info.status = Some("Reconnecting…".into());
        assert_eq!(lines(&info), ["Glide · ", "Reconnecting…", "view 0x0"]);
    }

    #[test]
    fn hud_text() {
        let mut i = HudInfo {
            host_name: "Example-Mac".into(),
            video: (3072, 1728),
            codec: "HEVC".into(),
            chroma: "4:2:0".into(),
            decoder: "hw NV12 + AYUV".into(),
            rates: Rates { fps: 59.6, mbps: 12.34, decode_ms: Some(1.84), ..Default::default() },
            rtt_ms: Some(2.5),
            mode: Some(Mode::Hybrid),
            showing_sharp: true,
            sharp_frames: 12,
            rect_frames: 340,
            view: (3072, 1728),
            keyboard_captured: true,
            ..Default::default()
        };
        let l = lines(&i);
        assert_eq!(l[..2], ["Glide · Example-Mac", "session 00:00:00   video received 0 bytes"]);
        assert_eq!(l[2], " 60 fps   decode 1.8 ms   rtt 2.5 ms");
        assert_eq!(l[3], "12.3 Mbps TCP   3072x1728 HEVC 4:2:0");
        i.udp_video = true;
        assert!(lines(&i)[3].contains("Mbps UDP"));
        assert_eq!(l[4], "mode hybrid [4:4:4]   sharp 12   rects 340");
        assert_eq!(l[5], "view 3072x1728   hw NV12 + AYUV");
        i.display = Some("1920×1080 Retina (automatic)".into());
        assert_eq!(lines(&i)[5], "view 3072x1728   hw NV12 + AYUV   display 1920×1080 Retina (automatic)");
        i.display = None;
        assert_eq!(l.len(), 6);
        i.showing_sharp = false;
        i.decode_errors = 2;
        i.keyboard_captured = false;
        i.rtt_ms = None;
        i.rates.decode_ms = None;
        let l = lines(&i);
        assert!(l[2].contains("decode –") && l[2].contains("rtt –"));
        assert!(l[4].contains("[4:2:0]"));
        assert!(l[5].ends_with("2 decode errors"));
        assert!(l[6].contains("keyboard released"));
        i.keyboard_captured = true;
        i.audio = Some(AudioHud { streaming: true, e2e_ms: Some(41.6), underruns: 3, ..Default::default() });
        assert_eq!(lines(&i).last().unwrap(), "audio 42 ms   underruns 3");
        i.audio = None;
        i.latency = Some(crate::latency::Summary {
            n: 100,
            host: Some(11.84),
            network: Some(1.21),
            decode: Some(1.9),
            scanout: Some(6.3),
            total: Some(24.04),
            total_has_scanout: true,
            ..Default::default()
        });
        assert_eq!(lines(&i).last().unwrap(), "lat p50  enc 11.8  net 1.2  dec 1.9  scan 6.3  glass 24.0 ms");
        i.latency_test = true;
        assert_eq!(lines(&i).last().unwrap(), "latency test: looking for the pattern…");
        i.latency.as_mut().unwrap().gt_n = 40;
        i.latency.as_mut().unwrap().gt_to_present = Some(31.26);
        assert_eq!(lines(&i).last().unwrap(), "test pattern → present p50 31.3 ms  (n 40)");
        let mut l = i.latency.unwrap();
        l.total_has_scanout = false;
        l.scanout = None;
        assert!(latency_lines(&l, false)[0].ends_with("scan –  →present 24.0 ms"));
        assert_eq!(latency_lines(&crate::latency::Summary::default(), false), vec!["latency: waiting for frames"]);
        i.status = Some("Waiting for host on port 7420…".into());
        assert_eq!(lines(&i), vec!["Glide · Example-Mac", "Waiting for host on port 7420…", "view 3072x1728"]);
    }
}

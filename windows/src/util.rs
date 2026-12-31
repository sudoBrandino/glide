//! Small helpers: hex, monotonic clock, percentiles, JSON string escaping, test hooks, a
//! condvar-backed stop flag.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Processor cores, as programs see them.
pub fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex")).collect()
}

/// Built with the `test-hooks` cargo feature (off by default, never in a release build).
pub const TEST_HOOKS: bool = cfg!(feature = "test-hooks");

/// Environment variables that answer dialogs, dump captures or act for the user (for SSH /
/// session 0 smoke tests where nobody can click). They work only in a `test-hooks` build: in a
/// release viewer a variable left set (e.g. with `setx`) must never confirm a pairing by itself.
pub const TEST_HOOK_VARS: &[&str] = &[
    "GLIDE_PAIR_CONFIRM",
    "GLIDE_PROMPT_DUMP",
    "GLIDE_SETUP_ANSWER",
    "GLIDE_SETUP_DUMP",
    "GLIDE_CONNS_DUMP",
    "GLIDE_SETTINGS_DUMP",
    "GLIDE_DUMP_FRAME",
    "GLIDE_CLAIM_HEVC",
    "GLIDE_DUMP_MENU",
    "GLIDE_LOSE_DEVICE",
    "GLIDE_STUCK_DRAWING",
    "GLIDE_TEST_ACTIONS",
    "GLIDE_TEST_CARD",
    "GLIDE_TEST_INPUT",
    "GLIDE_TEST_PORTAL",
    "GLIDE_TEST_SEND_FILES",
    "GLIDE_SECKEY_CONFIRM",
    "GLIDE_TEST_HELPER_ENDS",
    "GLIDE_TEST_UPDATE_KEYS",
    "GLIDE_TEST_UPDATE_NOW",
    "GLIDE_TEST_UPDATE_PAIRS",
    "GLIDE_TEST_UPDATE_URL",
];

/// The value of test hook `name` (one of `TEST_HOOK_VARS`); always None without `test-hooks`.
pub fn test_hook(name: &str) -> Option<String> {
    test_hook_in(TEST_HOOKS, name, |n| std::env::var(n).ok())
}

fn test_hook_in(enabled: bool, name: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
    debug_assert!(TEST_HOOK_VARS.contains(&name), "{name} is not a listed test hook");
    if enabled {
        env(name)
    } else {
        None
    }
}

/// Test hook variables that are set but ignored because this build has no `test-hooks`.
pub fn ignored_test_hooks() -> Vec<&'static str> {
    ignored_in(TEST_HOOKS, |n| std::env::var_os(n).is_some())
}

fn ignored_in(enabled: bool, is_set: impl Fn(&str) -> bool) -> Vec<&'static str> {
    if enabled {
        return Vec::new();
    }
    TEST_HOOK_VARS.iter().copied().filter(|v| is_set(v)).collect()
}

static EPOCH: OnceLock<Instant> = OnceLock::new();

/// Client monotonic microseconds since process start.
pub fn now_us() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// How long this computer has slept since it started.
pub fn slept() -> Duration {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetTickCount64;
        use windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;
        let mut awake = 0u64;
        // SAFETY: a valid place for the time, which this fills in. Neither can fail on a supported Windows.
        let all = unsafe {
            let _ = QueryUnbiasedInterruptTime(&mut awake);
            GetTickCount64()
        };
        Duration::from_millis(all.saturating_sub(awake / 10_000))
    }
    #[cfg(target_os = "linux")]
    {
        let clock = |id| {
            let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: a valid place for the time. Both clocks exist on every kernel Glide runs on.
            unsafe { libc::clock_gettime(id, &mut t) };
            Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
        };
        let awake = clock(libc::CLOCK_MONOTONIC);
        clock(libc::CLOCK_BOOTTIME).saturating_sub(awake)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    Duration::ZERO
}

/// The first message `pick` accepts within `timeout`, discarding any others that come first.
pub fn recv_within<T, R>(rx: &std::sync::mpsc::Receiver<T>, timeout: Duration, mut pick: impl FnMut(T) -> Option<R>) -> Option<R> {
    let deadline = Instant::now() + timeout;
    loop {
        let msg = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok()?;
        if let Some(r) = pick(msg) {
            return Some(r);
        }
    }
}

/// Waits for a thread that has been told to end, but no longer than `limit`. False: it still runs.
pub fn join_within(thread: std::thread::JoinHandle<()>, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    while !thread.is_finished() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = thread.join();
    true
}

/// Nearest-rank percentile over an unsorted slice (`p` in 0..=100).
pub fn percentile(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let rank = ((p / 100.0) * v.len() as f64).ceil() as usize;
    Some(v[rank.clamp(1, v.len()) - 1])
}

/// Longest name another computer gives itself that is shown or saved, in characters.
const SHOWN_NAME_MAX: usize = 128;

/// The name another computer gives itself, for window titles, menus, the terminal, the log and the config
/// file: nothing in it may do more there than be read, and it is no longer than `SHOWN_NAME_MAX`.
pub fn shown_name(raw: &str) -> String {
    crate::cloud::api::truncate_display(&crate::cloud::api::clean_display(raw), SHOWN_NAME_MAX)
}

pub fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn json_opt(v: Option<f64>) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{x:.3}"),
        _ => "null".into(),
    }
}

/// Aspect-fit `vw x vh` into `cw x ch`; returns integer (x, y, w, h). Upscales as needed.
pub fn letterbox(cw: u32, ch: u32, vw: u32, vh: u32) -> (i32, i32, i32, i32) {
    if cw == 0 || ch == 0 || vw == 0 || vh == 0 {
        return (0, 0, cw as i32, ch as i32);
    }
    let (w, h) = if (cw as u64) * (vh as u64) <= (ch as u64) * (vw as u64) {
        // width-limited
        (cw, ((cw as u64 * vh as u64 + vw as u64 / 2) / vw as u64) as u32)
    } else {
        (((ch as u64 * vw as u64 + vh as u64 / 2) / vh as u64) as u32, ch)
    };
    // Even an extremely narrow window needs a nonempty viewport and pointer target.
    let (w, h) = (w.clamp(1, cw), h.clamp(1, ch));
    (((cw - w) / 2) as i32, ((ch - h) / 2) as i32, w as i32, h as i32)
}

/// Prefer native pixels or an integer enlargement if it uses at least 15/16 of the
/// limiting dimension. Spare room on the other axis is unavoidable letterboxing.
pub fn whole_video_size(bw: u32, bh: u32, vw: u32, vh: u32) -> Option<(u32, u32)> {
    let times = bw.checked_div(vw)?.min(bh.checked_div(vh)?);
    let (w, h) = (vw * times, vh * times);
    (times > 0 && (bw - w <= bw / 16 || bh - h <= bh / 16)).then_some((w, h))
}

/// Shared by the renderer and input mapping, in physical client pixels.
pub fn present_rect(bw: u32, bh: u32, vw: u32, vh: u32) -> (i32, i32, i32, i32) {
    if let Some((w, h)) = whole_video_size(bw, bh, vw, vh) {
        return (((bw - w) / 2) as i32, ((bh - h) / 2) as i32, w as i32, h as i32);
    }
    letterbox(bw, bh, vw, vh)
}

/// Stop flag backed by a condition variable so sleepers wait without periodic polling
/// and wake immediately when `stop()` is called.
#[derive(Default)]
pub struct StopFlag {
    stopped: AtomicBool,
    mu: Mutex<bool>,
    cv: Condvar,
    nudged: AtomicBool,
}

impl StopFlag {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let mut g = self.mu.lock().unwrap();
        *g = true;
        self.cv.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub fn as_atomic(&self) -> &AtomicBool {
        &self.stopped
    }

    /// Ends the current or next `nap` early, without stopping.
    pub fn nudge(&self) {
        let _g = self.mu.lock().unwrap();
        self.nudged.store(true, Ordering::SeqCst);
        self.cv.notify_all();
    }

    /// Like `sleep`, but `nudge()` ends it too (`true`).
    pub fn nap(&self, d: Duration) -> bool {
        let g = self.mu.lock().unwrap();
        let g = self.cv.wait_timeout_while(g, d, |stopped| !*stopped && !self.nudged.load(Ordering::SeqCst)).unwrap().0;
        self.nudged.store(false, Ordering::SeqCst);
        !*g
    }

    /// Wait up to `d`, waking immediately if `stop()` is called.
    /// Returns `true` if `d` elapsed without stopping, `false` if stopped.
    pub fn sleep(&self, d: Duration) -> bool {
        let deadline = Instant::now() + d;
        let mut g = self.mu.lock().unwrap();
        while !*g {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            let (guard, res) = self.cv.wait_timeout(g, left).unwrap();
            g = guard;
            if res.timed_out() && Instant::now() >= deadline {
                return !*g;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_computers_name_is_only_text() {
        assert_eq!(shown_name("Studio Zoë"), "Studio Zoë");
        assert_eq!(shown_name("a\x1b]0;b\x07\u{9b}31m\u{202e}c\r\nd"), "a]0;b31mcd");
        // Cut between characters, however many bytes they have.
        let long = shown_name(&"語".repeat(60_000));
        assert_eq!((long.chars().count(), long.chars().filter(|&c| c == '語').count()), (128, 127), "{long}");
        assert_eq!(shown_name(&"x".repeat(128)), "x".repeat(128));
    }

    #[test]
    fn stop_flag_wakes_immediately() {
        let flag = StopFlag::new();
        let f = flag.clone();
        let t0 = Instant::now();
        let h = std::thread::spawn(move || f.sleep(Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(20));
        flag.stop();
        assert!(!h.join().unwrap(), "sleep should return false when stopped");
        assert!(t0.elapsed() < Duration::from_secs(2), "condvar wake should be immediate");
        assert!(!flag.sleep(Duration::from_secs(10)), "already-stopped flag returns immediately");
        let fresh = StopFlag::new();
        assert!(fresh.sleep(Duration::from_millis(10)), "unstopped sleep completes normally");
    }
    #[test]
    fn join_within_leaves_a_stuck_thread_behind() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let stuck = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let t0 = Instant::now();
        assert!(!join_within(stuck, Duration::from_millis(50)));
        assert!(t0.elapsed() >= Duration::from_millis(50));
        drop(tx);
        assert!(join_within(std::thread::spawn(|| std::thread::sleep(Duration::from_millis(20))), Duration::from_secs(30)));
        assert!(t0.elapsed() < Duration::from_secs(20), "no longer than it takes");
    }
    #[test]
    fn recv_within_skips_other_messages() {
        let (tx, rx) = std::sync::mpsc::channel();
        for m in [None, None, Some("closed"), Some("later")] {
            tx.send(m).unwrap();
        }
        assert_eq!(recv_within(&rx, Duration::from_millis(200), |m| m), Some("closed"));
        assert_eq!(recv_within(&rx, Duration::from_millis(200), |m| m), Some("later"));
        let t0 = Instant::now();
        tx.send(None).unwrap();
        assert_eq!(recv_within(&rx, Duration::from_millis(50), |m| m), None);
        assert!(t0.elapsed() >= Duration::from_millis(50));
        drop(tx);
        assert_eq!(recv_within(&rx, Duration::from_secs(10), |m| m), None);
    }
    #[test]
    fn present_rect_prefers_1to1() {
        assert_eq!(present_rect(3072, 1728, 3072, 1728), (0, 0, 3072, 1728));
        assert_eq!(present_rect(3072, 1728, 3070, 1726), (1, 1, 3070, 1726));
        assert_eq!(present_rect(3072, 1728, 3072, 1700), (0, 14, 3072, 1700));
        // big differences scale as before
        assert_eq!(present_rect(3072, 1728, 3840, 2160), (0, 0, 3072, 1728));
        assert_eq!(present_rect(3840, 2160, 2560, 1440), (0, 0, 3840, 2160));
    }

    #[test]
    fn unavoidable_bars_do_not_force_a_fractional_zoom() {
        assert_eq!(present_rect(2560, 1100, 1920, 1080), (320, 10, 1920, 1080));
        assert_eq!(present_rect(1941, 1441, 1920, 1080), (10, 180, 1920, 1080));
        assert_eq!(present_rect(2601, 1600, 1280, 720), (20, 80, 2560, 1440));
        assert_eq!(present_rect(1200, 2000, 360, 640), (60, 40, 1080, 1920));
        // At the threshold and one pixel past it. A smaller window must never crop.
        assert_eq!(present_rect(2048, 1600, 1920, 1080), (64, 260, 1920, 1080));
        assert_eq!(present_rect(2049, 1600, 1920, 1080), (0, 223, 2049, 1153));
        assert_eq!(present_rect(1919, 1080, 1920, 1080), (0, 0, 1919, 1079));
        assert_eq!(present_rect(1, 4000, 16384, 2), (0, 1999, 1, 1));
        assert_eq!(present_rect(4000, 1, 2, 16384), (1999, 0, 1, 1));
        assert_eq!(present_rect(800, 600, 0, 0), (0, 0, 800, 600));
    }

    #[test]
    fn letterboxing() {
        assert_eq!(letterbox(2560, 1440, 2560, 1440), (0, 0, 2560, 1440));
        assert_eq!(letterbox(3840, 2160, 2560, 1440), (0, 0, 3840, 2160));
        assert_eq!(letterbox(2560, 1600, 2560, 1440), (0, 80, 2560, 1440));
        assert_eq!(letterbox(2000, 1440, 2560, 1440), (0, 157, 2000, 1125));
        assert_eq!(letterbox(3000, 1440, 2560, 1440), (220, 0, 2560, 1440));
        assert_eq!(letterbox(0, 10, 5, 5), (0, 0, 0, 10));
    }

    #[test]
    fn percentiles() {
        let v: Vec<f64> = (1..=100).map(|x| x as f64).collect();
        assert_eq!(percentile(&v, 50.0), Some(50.0));
        assert_eq!(percentile(&v, 95.0), Some(95.0));
        assert_eq!(percentile(&v, 100.0), Some(100.0));
        assert_eq!(percentile(&[], 50.0), None);
        assert_eq!(json_str("a\"b\n"), "\"a\\\"b\\n\"");
        assert_eq!(unhex(&hex(&[0, 255, 16])), vec![0, 255, 16]);
    }

    #[test]
    fn test_hooks_need_the_feature() {
        // A release build (no `test-hooks`) never sees GLIDE_PAIR_CONFIRM, even when it is set.
        let env = |n: &str| (n == "GLIDE_PAIR_CONFIRM").then(|| "yes".to_string());
        assert_eq!(test_hook_in(false, "GLIDE_PAIR_CONFIRM", env), None);
        assert_eq!(test_hook_in(true, "GLIDE_PAIR_CONFIRM", env).as_deref(), Some("yes"));
        assert_eq!(test_hook_in(true, "GLIDE_SETUP_ANSWER", env), None);
        let set = |n: &str| n == "GLIDE_PAIR_CONFIRM" || n == "GLIDE_SETUP_DUMP";
        assert_eq!(ignored_in(false, set), vec!["GLIDE_PAIR_CONFIRM", "GLIDE_SETUP_DUMP"]);
        assert!(ignored_in(true, set).is_empty());
        assert_eq!(TEST_HOOKS, cfg!(feature = "test-hooks"));
    }
}

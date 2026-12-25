//! The view size the viewer asks the Mac for (`ClientHello.view_w/view_h` and `ViewSize`,
//! PROTOCOL.md §3), platform independent so it is unit-tested anywhere. `win::app` measures the
//! window and sends what this module decides.
//!
//! The request is the window's client area in physical pixels, not its monitor's size: the Mac
//! host sizes its virtual display (and the encode) to it, so a 4K monitor no longer means a native
//! 4K encode unless the window really is that big. A maximized or fullscreen window asks for about
//! the monitor's size. "Stream resolution" (`StreamResolution`) can cap the width; the aspect
//! ratio always follows the window.
//!
//! The host rebuilds its virtual display for every new size, so a size is sent only once the
//! window has kept it for `SETTLE` and no resize drag is going on (`Debounce`).

use crate::protocol::ViewerScreen;
use std::time::{Duration, Instant};

/// Smallest request. The Mac host accepts 320 x 200 (`ViewSizeLimits`), but a desktop that small
/// is no use; a smaller window shows a bigger stream scaled down.
pub const MIN_W: u32 = 640;
pub const MIN_H: u32 = 360;
/// Largest request: the Mac host's biggest virtual display backing size (`VirtualDisplayPlan`).
pub const MAX_W: u32 = 7680;
pub const MAX_H: u32 = 4320;
/// How long the window must keep a size before it is sent.
pub const SETTLE: Duration = Duration::from_millis(400);

/// The viewer's "Stream resolution" setting (config `stream_resolution`; absent = `Window`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamResolution {
    /// The window's size.
    #[default]
    Window,
    /// At most 2560 pixels wide.
    Max2560,
    /// At most 1920 pixels wide.
    Max1920,
}

impl StreamResolution {
    pub const ALL: [StreamResolution; 3] = [StreamResolution::Window, StreamResolution::Max2560, StreamResolution::Max1920];

    /// The config value.
    pub fn name(self) -> &'static str {
        match self {
            StreamResolution::Window => "window",
            StreamResolution::Max2560 => "2560",
            StreamResolution::Max1920 => "1920",
        }
    }

    pub fn from_name(s: &str) -> Option<StreamResolution> {
        let s = s.trim();
        StreamResolution::ALL.into_iter().find(|r| r.name().eq_ignore_ascii_case(s))
    }

    /// For menus and the Settings window.
    pub fn label(self) -> &'static str {
        match self {
            StreamResolution::Window => "Match window",
            StreamResolution::Max2560 => "Up to 2560 wide",
            StreamResolution::Max1920 => "Up to 1920 wide",
        }
    }

    pub fn max_width(self) -> Option<u32> {
        match self {
            StreamResolution::Window => None,
            StreamResolution::Max2560 => Some(2560),
            StreamResolution::Max1920 => Some(1920),
        }
    }
}

/// The size to ask for, for a client area of `w` x `h` physical pixels. None when the window has
/// no area (minimized): keep what was asked for before.
///
/// Scaled down (aspect kept) to `res`'s width and to `MAX_W` x `MAX_H`, scaled up (aspect kept) to
/// at least `MIN_W` x `MIN_H`, and rounded down to even numbers (video encoders want them). Only a
/// window too thin to fit both limits at once loses its exact shape.
pub fn request(w: u32, h: u32, res: StreamResolution) -> Option<(u16, u16)> {
    if w == 0 || h == 0 {
        return None;
    }
    let (wf, hf) = (w as f64, h as f64);
    let cap_w = res.max_width().unwrap_or(MAX_W).clamp(MIN_W, MAX_W);
    let mut scale = (cap_w as f64 / wf).min(MAX_H as f64 / hf).min(1.0);
    if wf * scale < MIN_W as f64 || hf * scale < MIN_H as f64 {
        scale = (MIN_W as f64 / wf).max(MIN_H as f64 / hf);
    }
    let fit = |v: f64, lo: u32, hi: u32| ((v.round().min(u32::MAX as f64) as u32).clamp(lo, hi) & !1) as u16;
    Some((fit(wf * scale, MIN_W, cap_w), fit(hf * scale, MIN_H, MAX_H)))
}

/// The screen the window is on, for a host that can fit its display to it (`w` x `h` physical pixels,
/// its scale in percent; PROTOCOL.md §3.3). `res` limits it like the picture: things on it then still
/// come out as large as on this screen.
pub fn screen(w: u32, h: u32, percent: u32, res: StreamResolution) -> ViewerScreen {
    let f = (res.max_width().unwrap_or(MAX_W) as f64 / w.max(1) as f64).min(1.0);
    let px = |v: u32| (v as f64 * f).round().min(u16::MAX as f64) as u16;
    ViewerScreen::known(px(w), px(h), px(percent))
}

/// What to do after `Debounce::poll`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Poll {
    /// Nothing to send (no new size, or a resize drag is going on).
    Idle,
    /// A new size isn't settled yet: poll again after this long.
    Wait(Duration),
    /// Send this size now.
    Send((u16, u16)),
}

/// Holds back a new size until it has been stable for `SETTLE` and no resize drag (Windows'
/// size/move loop) is going on.
#[derive(Clone, Debug, Default)]
pub struct Debounce {
    /// The latest size asked for, and when it last changed.
    latest: Option<((u16, u16), Instant)>,
    dragging: bool,
}

impl Debounce {
    /// The size the window asks for now (`request`'s answer; None is ignored).
    pub fn observe(&mut self, size: Option<(u16, u16)>, now: Instant) {
        let Some(size) = size else { return };
        if self.latest.is_none_or(|(s, _)| s != size) {
            self.latest = Some((size, now));
        }
    }

    /// The latest size asked for, settled or not (what a new connection's ClientHello carries).
    pub fn latest(&self) -> Option<(u16, u16)> {
        self.latest.map(|(s, _)| s)
    }

    /// A resize or move drag started (true) or ended (false).
    pub fn set_dragging(&mut self, on: bool) {
        self.dragging = on;
    }

    /// `sent`: the size the host was last told.
    pub fn poll(&self, sent: Option<(u16, u16)>, now: Instant) -> Poll {
        let Some((size, since)) = self.latest else { return Poll::Idle };
        if self.dragging || sent == Some(size) {
            return Poll::Idle;
        }
        let waited = now.saturating_duration_since(since);
        if waited >= SETTLE {
            Poll::Send(size)
        } else {
            Poll::Wait(SETTLE - waited)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_follows_the_stream_resolution() {
        let of = |w, h, scale, res| {
            let s = screen(w, h, scale, res);
            (s.w, s.h, s.scale)
        };
        assert_eq!(of(3840, 2160, 200, StreamResolution::Window), (3840, 2160, 200));
        assert_eq!(of(3840, 2160, 200, StreamResolution::Max1920), (1920, 1080, 100));
        assert_eq!(of(1920, 1200, 125, StreamResolution::Max2560), (1920, 1200, 125));
        // What can't be a screen isn't told, nor a strange scale.
        assert_eq!(of(0, 0, 100, StreamResolution::Window), (0, 0, 100));
        assert_eq!(of(1920, 1080, 0, StreamResolution::Window), (1920, 1080, 0));
    }

    const W: StreamResolution = StreamResolution::Window;

    #[test]
    fn window_sizes() {
        // A maximized window on a 4K monitor asks for about the monitor, not more.
        assert_eq!(request(3840, 2066, W), Some((3840, 2066)));
        assert_eq!(request(3840, 2160, W), Some((3840, 2160)));
        // A smaller window asks for its own size; odd sizes round down to even.
        assert_eq!(request(1600, 900, W), Some((1600, 900)));
        assert_eq!(request(1601, 901, W), Some((1600, 900)));
        // Minimized: nothing.
        assert_eq!(request(0, 900, W), None);
        assert_eq!(request(1600, 0, W), None);
    }

    #[test]
    fn width_caps_keep_the_window_shape() {
        let r = StreamResolution::Max2560;
        assert_eq!(request(3840, 2160, r), Some((2560, 1440)));
        assert_eq!(request(3840, 2066, r), Some((2560, 1376)));
        assert_eq!(request(3440, 1440, r), Some((2560, 1072)));
        // Already narrower: unchanged.
        assert_eq!(request(1600, 900, r), Some((1600, 900)));
        let r = StreamResolution::Max1920;
        assert_eq!(request(3840, 2160, r), Some((1920, 1080)));
        assert_eq!(request(2560, 1600, r), Some((1920, 1200)));
        // A portrait window is capped by its width only.
        assert_eq!(request(1440, 2560, r), Some((1440, 2560)));
    }

    #[test]
    fn limits() {
        // Tiny windows are scaled up, keeping the shape.
        assert_eq!(request(320, 180, W), Some((640, 360)));
        assert_eq!(request(500, 500, W), Some((640, 640)));
        assert_eq!(request(1, 1, W), Some((640, 640)));
        // Spanning monitors past the host's largest display: scaled down, shape kept.
        assert_eq!(request(15360, 4320, W), Some((7680, 2160)));
        assert_eq!(request(7680, 8640, W), Some((3840, 4320)));
        // Too thin for both limits: each dimension clamped.
        assert_eq!(request(10000, 10, W), Some((7680, 360)));
        assert_eq!(request(65535, 65535, W), Some((4320, 4320)));
        for (w, h) in [(1, 65535), (65535, 1), (641, 361), (7681, 4321), (999, 333)] {
            for r in StreamResolution::ALL {
                let (rw, rh) = request(w, h, r).unwrap();
                assert!((MIN_W..=MAX_W).contains(&(rw as u32)) && (MIN_H..=MAX_H).contains(&(rh as u32)), "{w}x{h} {r:?}");
                assert!(rw % 2 == 0 && rh % 2 == 0);
                assert!(r.max_width().is_none_or(|m| rw as u32 <= m), "{w}x{h} {r:?}");
            }
        }
    }

    #[test]
    fn names() {
        for r in StreamResolution::ALL {
            assert_eq!(StreamResolution::from_name(r.name()), Some(r));
        }
        assert_eq!(StreamResolution::from_name(" Window "), Some(W));
        assert_eq!(StreamResolution::from_name("4k"), None);
        assert_eq!(StreamResolution::default(), W);
    }

    #[test]
    fn debounce_waits_for_a_stable_size() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut d = Debounce::default();
        assert_eq!(d.poll(None, t0), Poll::Idle);
        d.observe(Some((1600, 900)), t0);
        assert_eq!(d.poll(None, ms(100)), Poll::Wait(Duration::from_millis(300)));
        // Still changing: the clock starts again.
        d.observe(Some((1700, 900)), ms(300));
        assert_eq!(d.poll(None, ms(500)), Poll::Wait(Duration::from_millis(200)));
        // The same size again doesn't restart it.
        d.observe(Some((1700, 900)), ms(600));
        assert_eq!(d.poll(None, ms(700)), Poll::Send((1700, 900)));
        // Sent: nothing more until it changes. Minimized (None) changes nothing.
        assert_eq!(d.poll(Some((1700, 900)), ms(800)), Poll::Idle);
        d.observe(None, ms(900));
        assert_eq!(d.poll(Some((1700, 900)), ms(2000)), Poll::Idle);
        assert_eq!(d.latest(), Some((1700, 900)));
        // Back to what the host already has: nothing to send.
        d.observe(Some((1600, 900)), ms(3000));
        d.observe(Some((1700, 900)), ms(3100));
        assert_eq!(d.poll(Some((1700, 900)), ms(4000)), Poll::Idle);
    }

    #[test]
    fn debounce_never_sends_during_a_drag() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut d = Debounce::default();
        d.set_dragging(true);
        d.observe(Some((1200, 800)), t0);
        // Held still mid-drag for longer than SETTLE: still nothing.
        assert_eq!(d.poll(Some((1600, 900)), ms(2000)), Poll::Idle);
        d.set_dragging(false);
        // Released: the size has been stable long enough, so it goes now.
        assert_eq!(d.poll(Some((1600, 900)), ms(2001)), Poll::Send((1200, 800)));
        // Released right after the last change: it waits for SETTLE.
        d.set_dragging(true);
        d.observe(Some((1300, 800)), ms(3000));
        d.set_dragging(false);
        assert_eq!(d.poll(Some((1200, 800)), ms(3100)), Poll::Wait(Duration::from_millis(300)));
    }
}

//! A screen that fits the viewer (docs/design/FITTED_SCREEN.md): which mode and scale suit the
//! viewer's screen best. Rules only, for every platform; `keeper` applies them for the length of a
//! session and puts everything back, `switch` does that with the modes of a real monitor (Windows),
//! `host::linux::fit` with an output that has no monitor (Hyprland).

pub mod keeper;
pub mod switch;
pub mod task;

use crate::protocol::{DISPLAY_PREF_AUTOMATIC, DISPLAY_PREF_CRISP, DISPLAY_PREF_MANUAL, DISPLAY_PREF_RETINA, DISPLAY_PREF_SMOOTH};
use serde::{Deserialize, Serialize};

/// A scale of 100 % (96 dpi). In 120ths, as Wayland counts them: every step Windows has is a whole number.
pub const SCALE_1: u32 = 120;
/// Automatic never makes a desktop smaller than this.
const MIN_AUTOMATIC: (u32, u32) = (1280, 720);
/// Automatic switches only to a mode that is worth this many times more.
const CLEARLY: f64 = 1.25;
/// What a picture that has to be scaled is worth, next to one that is shown pixel for pixel.
const RESAMPLED: f64 = 0.7;
/// Text may come out this much smaller or larger than the viewer's own before Automatic changes it.
const TEXT_TOO_SMALL: f64 = 2.0 / 3.0;
const TEXT_TOO_LARGE: f64 = 1.5;

/// The screen the viewer's window is on, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewerScreen {
    pub w: u32,
    pub h: u32,
    /// In 120ths; None = not known.
    pub scale: Option<u32>,
}

impl ViewerScreen {
    /// None = the viewer doesn't know its size.
    pub fn from_viewer(s: crate::protocol::ViewerScreen) -> Option<ViewerScreen> {
        let scale = (s.scale > 0).then(|| s.scale as u32 * SCALE_1 / 100);
        (s.w > 0 && s.h > 0).then_some(ViewerScreen { w: s.w as u32, h: s.h as u32, scale })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mode {
    pub w: u32,
    pub h: u32,
    /// Refresh rate in mHz, 0 = not known.
    pub mhz: u32,
}

impl Mode {
    pub fn same_size(&self, o: &Mode) -> bool {
        (self.w, self.h) == (o.w, o.h)
    }

    /// The same size, and refresh rates that are the same one (59.94 and 60 Hz are often one mode
    /// under two names).
    pub fn same(&self, o: &Mode) -> bool {
        self.same_size(o) && self.mhz.abs_diff(o.mhz) <= 1000
    }
}

/// A mode and the scale of what is on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    pub mode: Mode,
    /// In 120ths.
    pub scale: u32,
}

/// What a display can be set to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Choice {
    /// A monitor: one of its modes and one of these scales.
    Of { modes: Vec<Mode>, scales: Vec<u32> },
    /// No monitor: any size with up to this many pixels, and any scale that gives whole numbers.
    Any { max_pixels: u32 },
}

/// A display as it is before Glide changes anything.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Look {
    /// The monitor's identity: the same after unplugging it and after a restart.
    pub id: String,
    /// None = this computer has no monitor.
    pub now: Option<Setting>,
    pub choice: Choice,
}

/// How much of the viewer's screen a picture of `m` fills (0 to 1), and what it is worth there: the
/// part of the screen's pixels it really has, less if they are scaled, times what it fills.
fn worth(m: &Mode, v: &ViewerScreen) -> f64 {
    let (vw, vh, w, h) = (v.w as f64, v.h as f64, m.w as f64, m.h as f64);
    let shown = (vw / w).min(vh / h);
    let filled = (w * shown * h * shown) / (vw * vh);
    let pixels = (w * h).min(w * shown * h * shown) / (vw * vh);
    let exact = (shown - 1.0).abs() < 0.005;
    pixels * filled * if exact { 1.0 } else { RESAMPLED }
}

/// How large a pixel of `m` is on the viewer's screen.
fn shown(m: &Mode, v: &ViewerScreen) -> f64 {
    (v.w as f64 / m.w as f64).min(v.h as f64 / m.h as f64)
}

/// The mode worth most, with the refresh rate closest to `now`'s. Among equals the one with more pixels.
fn best_mode(modes: &[Mode], now: &Mode, v: &ViewerScreen) -> Option<Mode> {
    let steady = |m: &&Mode| m.mhz == 0 || m.mhz + 1000 >= now.mhz.min(60_000);
    let big = |m: &&Mode| m.w >= MIN_AUTOMATIC.0.min(now.w) && m.h >= MIN_AUTOMATIC.1.min(now.h);
    let best = modes.iter().filter(steady).filter(big).max_by(|a, b| {
        let key = |m: &Mode| (worth(m, v), m.w as u64 * m.h as u64);
        key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal)
    })?;
    modes.iter().filter(|m| m.same_size(best)).min_by_key(|m| (m.mhz.abs_diff(now.mhz), std::cmp::Reverse(m.mhz))).copied()
}

/// The largest step that isn't larger than `want`, or the smallest there is.
fn step_below(scales: &[u32], want: f64) -> Option<u32> {
    // Half a percent of a step isn't a reason to take the one below.
    let fits = scales.iter().copied().filter(|s| *s as f64 <= want * 1.005).max();
    fits.or_else(|| scales.iter().copied().min())
}

fn nearest_step(scales: &[u32], want: u32) -> Option<u32> {
    scales.iter().copied().min_by_key(|s| s.abs_diff(want))
}

/// The scale a menu choice stands for.
fn chosen_scale(pref: u8) -> Option<u32> {
    match pref {
        DISPLAY_PREF_CRISP => Some(SCALE_1),
        DISPLAY_PREF_SMOOTH => Some(SCALE_1 * 3 / 2),
        DISPLAY_PREF_RETINA => Some(SCALE_1 * 2),
        _ => None,
    }
}

pub fn is_pref(pref: u8) -> bool {
    pref == DISPLAY_PREF_AUTOMATIC || pref == DISPLAY_PREF_MANUAL || chosen_scale(pref).is_some()
}

/// What `look`'s display should be set to for this viewer; None = it stays as it is. `fps` is what
/// the viewer takes.
pub fn choose(look: &Look, v: &ViewerScreen, pref: u8, fps: u32) -> Option<Setting> {
    // Without a monitor there is nothing to leave alone: then it's the same as Automatic.
    if v.w == 0 || v.h == 0 || (pref == DISPLAY_PREF_MANUAL && look.now.is_some()) {
        return None;
    }
    let to = match &look.choice {
        Choice::Of { modes, scales } => choose_of(modes, scales, look.now?, v, pref)?,
        Choice::Any { max_pixels } => choose_any(*max_pixels, look.now, v, pref, fps)?,
    };
    (look.now != Some(to)).then_some(to)
}

fn choose_of(modes: &[Mode], scales: &[u32], now: Setting, v: &ViewerScreen, pref: u8) -> Option<Setting> {
    let best = best_mode(modes, &now.mode, v).unwrap_or(now.mode);
    if let Some(s) = chosen_scale(pref) {
        let mode = if worth(&best, v) > worth(&now.mode, v) { best } else { now.mode };
        return Some(Setting { mode, scale: nearest_step(scales, s).unwrap_or(now.scale) });
    }
    let switch = worth(&best, v) >= worth(&now.mode, v) * CLEARLY;
    let mode = if switch { best } else { now.mode };
    let scale = v.scale.and_then(|theirs| {
        // The scale that makes text as large as it is on the viewer.
        let same = theirs as f64 / shown(&mode, v);
        let off = now.scale as f64 / same;
        if switch || off < TEXT_TOO_SMALL || off > TEXT_TOO_LARGE {
            step_below(scales, same)
        } else {
            None
        }
    });
    Some(Setting { mode, scale: scale.unwrap_or(now.scale) })
}

fn choose_any(max_pixels: u32, now: Option<Setting>, v: &ViewerScreen, pref: u8, fps: u32) -> Option<Setting> {
    let (w, h) = within(v.w, v.h, max_pixels);
    let mode = Mode { w, h, mhz: fps.clamp(60, 144) * 1000 };
    let s = shown(&mode, v);
    let want = chosen_scale(pref).unwrap_or_else(|| (v.scale.unwrap_or(SCALE_1) as f64 / s).round() as u32);
    let to = Setting { mode, scale: clean_scale(w, h, want) };
    let Some(now) = now.filter(|_| pref == DISPLAY_PREF_AUTOMATIC) else { return Some(to) };
    // The monitor does as well as an exact fit would.
    let text = v.scale.map_or(1.0, |theirs| now.scale as f64 * shown(&now.mode, v) / theirs as f64);
    let better = worth(&mode, v) >= worth(&now.mode, v) * CLEARLY || !(TEXT_TOO_SMALL..=TEXT_TOO_LARGE).contains(&text);
    better.then_some(to)
}

/// `w`x`h`, made smaller in the same shape if it has too many pixels. Even numbers, for the encoder.
fn within(w: u32, h: u32, max_pixels: u32) -> (u32, u32) {
    let f = (max_pixels as f64 / (w as f64 * h as f64)).sqrt().min(1.0);
    let even = |x: u32| (((x as f64 * f) as u32) & !1).max(2);
    (even(w), even(h))
}

/// The scale closest to `want` that leaves whole numbers of logical pixels: a Wayland desktop takes no
/// other. In 120ths, from 1/2 to 4.
fn clean_scale(w: u32, h: u32, want: u32) -> u32 {
    let clean = |s: u32| (w * SCALE_1).is_multiple_of(s) && (h * SCALE_1).is_multiple_of(s);
    (SCALE_1 / 2..=SCALE_1 * 4).filter(|s| clean(*s)).min_by_key(|s| s.abs_diff(want)).unwrap_or(SCALE_1)
}

/// host.json `"display": {"mode": "automatic"}`, as on the Mac: what a session starts with. The viewer
/// can choose something else for its session.
pub fn pref_from_config(c: &super::trust::HostConfig) -> u8 {
    let mode = c.extra.get("display").and_then(|v| v.get("mode")).and_then(|v| v.as_str()).unwrap_or_default();
    match mode.to_ascii_lowercase().as_str() {
        "crisp" => DISPLAY_PREF_CRISP,
        "smooth" => DISPLAY_PREF_SMOOTH,
        "retina" => DISPLAY_PREF_RETINA,
        "manual" => DISPLAY_PREF_MANUAL,
        _ => DISPLAY_PREF_AUTOMATIC,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn mode(w: u32, h: u32, hz: u32) -> Mode {
        Mode { w, h, mhz: hz * 1000 }
    }

    const STEPS: [u32; 8] = [120, 150, 180, 210, 240, 270, 300, 360];

    /// A monitor with what monitors of its kind usually offer, at `percent`.
    pub fn monitor(w: u32, h: u32, hz: u32, percent: u32) -> Look {
        let common = [(3840, 2160), (3440, 1440), (2560, 1600), (2560, 1440), (1920, 1200), (1920, 1080), (1680, 1050), (1600, 900), (1366, 768), (1280, 720), (1024, 768), (800, 600)];
        let mut modes: Vec<Mode> = common.iter().filter(|(x, y)| *x <= w && *y <= h).flat_map(|&(x, y)| [mode(x, y, 60), mode(x, y, hz)]).collect();
        modes.retain(|m| (m.w, m.h) != (1920, 1200) || h == 1600);
        Look { id: "monitor".into(), now: Some(Setting { mode: mode(w, h, hz), scale: percent * 6 / 5 }), choice: Choice::Of { modes, scales: STEPS.to_vec() } }
    }

    fn viewer(w: u32, h: u32, percent: u32) -> ViewerScreen {
        ViewerScreen { w, h, scale: (percent > 0).then_some(percent * 6 / 5) }
    }

    /// Width, height, Hz and scale in percent; None = stays.
    fn auto(look: &Look, v: ViewerScreen) -> Option<(u32, u32, u32, u32)> {
        choose(look, &v, DISPLAY_PREF_AUTOMATIC, 60).map(|s| (s.mode.w, s.mode.h, s.mode.mhz / 1000, s.scale * 5 / 6))
    }

    #[test]
    fn automatic_switches_only_when_it_is_clearly_better() {
        for (look, v, want) in [
            // Pixel for pixel instead of squeezed.
            (monitor(3840, 2160, 60, 150), viewer(1920, 1080, 100), Some((1920, 1080, 60, 100))),
            (monitor(2560, 1440, 165, 100), viewer(1920, 1080, 125), Some((1920, 1080, 165, 125))),
            // No bars.
            (monitor(3440, 1440, 144, 100), viewer(1920, 1080, 100), Some((1920, 1080, 144, 100))),
            // Every other mode shows less on a MacBook; only the text grows.
            (monitor(3840, 2160, 60, 150), viewer(3024, 1964, 200), Some((3840, 2160, 60, 250))),
            (monitor(2560, 1440, 144, 100), viewer(3024, 1964, 200), Some((2560, 1440, 144, 150))),
            // The same screens.
            (monitor(2560, 1440, 144, 100), viewer(2560, 1440, 100), None),
            (monitor(1920, 1080, 60, 100), viewer(1920, 1080, 125), None),
            // The monitor has nothing larger.
            (monitor(1920, 1080, 60, 100), viewer(3840, 2160, 150), None),
            // A phone doesn't make it 800x600.
            (monitor(1920, 1080, 60, 100), viewer(1334, 750, 0), None),
        ] {
            assert_eq!(auto(&look, v), want, "{look:?} {v:?}");
        }
    }

    #[test]
    fn an_unknown_scale_changes_no_text() {
        assert_eq!(auto(&monitor(3840, 2160, 60, 150), viewer(1920, 1080, 0)), Some((1920, 1080, 60, 150)));
        assert_eq!(auto(&monitor(2560, 1440, 60, 100), viewer(3024, 1964, 0)), None);
    }

    #[test]
    fn the_refresh_rate_stays_if_it_can() {
        let mut look = monitor(3840, 2160, 120, 100);
        assert_eq!(auto(&look, viewer(1920, 1080, 100)).unwrap().2, 120);
        // Only slow ones left: rather larger text in the mode it has.
        let Choice::Of { modes, .. } = &mut look.choice else { unreachable!() };
        modes.retain(|m| m.w == 3840);
        modes.push(mode(1920, 1080, 30));
        assert_eq!(auto(&look, viewer(1920, 1080, 100)), Some((3840, 2160, 120, 200)));
        let Choice::Of { modes, .. } = &mut look.choice else { unreachable!() };
        modes.push(mode(1920, 1080, 75));
        assert_eq!(auto(&look, viewer(1920, 1080, 100)).unwrap().2, 75);
    }

    #[test]
    fn a_choice_always_counts() {
        let look = monitor(2560, 1440, 144, 100);
        let get = |p, v: ViewerScreen| choose(&look, &v, p, 60).map(|s| (s.mode.w, s.scale * 5 / 6));
        assert_eq!(get(DISPLAY_PREF_CRISP, viewer(3024, 1964, 200)), None, "is so already");
        assert_eq!(get(DISPLAY_PREF_SMOOTH, viewer(3024, 1964, 200)), Some((2560, 150)));
        assert_eq!(get(DISPLAY_PREF_RETINA, viewer(3024, 1964, 200)), Some((2560, 200)));
        assert_eq!(get(DISPLAY_PREF_CRISP, viewer(1920, 1080, 200)), Some((1920, 100)));
        assert_eq!(get(DISPLAY_PREF_MANUAL, viewer(1920, 1080, 200)), None);
        assert_eq!(get(DISPLAY_PREF_CRISP, viewer(0, 0, 0)), None);
    }

    #[test]
    fn without_a_monitor_it_fits_exactly() {
        let any = |now, max_pixels| Look { id: "x".into(), now, choice: Choice::Any { max_pixels } };
        let uhd = 3840 * 2160;
        let none = any(None, uhd);
        assert_eq!(auto(&none, viewer(3024, 1964, 200)), Some((3024, 1964, 60, 200)));
        assert_eq!(auto(&none, viewer(1920, 1080, 0)), Some((1920, 1080, 60, 100)));
        // As large as it may be, in the same shape, and the text as large as on the viewer.
        assert_eq!(auto(&none, viewer(5120, 2880, 200)), Some((3840, 2160, 60, 150)));
        // Next to a monitor only if that is better.
        let at = |w, h, percent: u32| any(Some(Setting { mode: mode(w, h, 60), scale: percent * 6 / 5 }), uhd);
        assert_eq!(auto(&at(1920, 1080, 100), viewer(1920, 1080, 100)), None);
        assert_eq!(auto(&at(2560, 1440, 100), viewer(3024, 1964, 200)), Some((3024, 1964, 60, 200)));
        // "Don't change" can't mean no screen at all.
        assert_eq!(choose(&none, &viewer(1920, 1080, 100), DISPLAY_PREF_MANUAL, 60), choose(&none, &viewer(1920, 1080, 100), DISPLAY_PREF_AUTOMATIC, 60));
        assert_eq!(choose(&at(1280, 720, 100), &viewer(1920, 1080, 100), DISPLAY_PREF_MANUAL, 60), None);
        let fps = choose(&none, &viewer(1920, 1080, 100), DISPLAY_PREF_CRISP, 120).unwrap();
        assert_eq!(fps.mode.mhz, 120_000);
    }

    #[test]
    fn scales_leave_whole_numbers() {
        for (w, h, want, got) in [(3024, 1964, 240, 240), (1920, 1080, 150, 150), (2752, 2064, 240, 240), (1366, 768, 150, 120), (3840, 2160, 180, 180)] {
            assert_eq!(clean_scale(w, h, want), got, "{w}x{h}");
        }
    }

    #[test]
    fn the_config_uses_the_macs_key() {
        let of = |s: &str| pref_from_config(&crate::host::trust::HostConfig::parse(s).unwrap());
        assert_eq!(of("{}"), DISPLAY_PREF_AUTOMATIC);
        assert_eq!(of(r#"{"display": {"mode": "manual"}}"#), DISPLAY_PREF_MANUAL);
        assert_eq!(of(r#"{"display": {"mode": "Retina"}}"#), DISPLAY_PREF_RETINA);
        assert_eq!(of(r#"{"display": {"mode": 7}}"#), DISPLAY_PREF_AUTOMATIC);
    }
}

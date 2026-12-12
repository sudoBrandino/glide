//! HDR desktops → SDR stream, without Win32: when the captured output has Windows HDR on, the
//! desktop is scRGB (linear BT.709 primaries, FP16, 1.0 = 80 nits, values above 1 and below 0
//! allowed). The host captures it as FP16 and tone-maps it on the GPU (`win::tonemap`) to the
//! BGRA8 sRGB image the rest of the pipeline expects. This module holds the parts that are plain
//! math, so they're tested on any OS: the SDR white level, the capture format choice, and a
//! reference of the shader's per-pixel math.
//!
//! The mapping, per pixel (all linear light):
//! 1. Scale by `80 / SDR white nits`, so SDR content (windows, text, the taskbar, which Windows
//!    composes at the "SDR content brightness" level) lands back on 0..1: SDR white is full white,
//!    as it was on the SDR desktop.
//! 2. Out-of-gamut colors (scRGB negatives: wide-gamut content) are desaturated toward their own
//!    luminance until no channel is negative, rather than clipped per channel.
//! 3. Highlights (any channel above SDR white: HDR video, games, HDR photos) keep their hue: the
//!    color is scaled down until its largest channel is 1, then blended toward white by a
//!    Reinhard-style roll-off of how far that channel was above 1 (`x / (x + HIGHLIGHT_SHOULDER)`).
//!    Brighter becomes paler instead of shifting hue, as per-channel clipping does (bright orange
//!    turning yellow), and never quite reaches white for a saturated color. There is no knee
//!    below SDR white, so SDR content passes through unchanged; detail in neutral highlights
//!    brighter than SDR white is lost (an SDR stream has no room above its white).
//! 4. sRGB transfer function, written as 8-bit UNORM.

/// `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`: the color space `IDXGIOutput6::GetDesc1` reports
/// for an output with Windows HDR ("Use HDR") on.
pub const COLOR_SPACE_HDR10: i32 = 12;

/// scRGB's reference: 1.0 is 80 nits.
pub const SCRGB_NITS: f32 = 80.0;

/// SDR white to assume when Windows doesn't say: BT.2408's HDR reference white (203 nits).
/// Windows' own "SDR content brightness" range is 80–480 nits.
pub const SDR_WHITE_FALLBACK_NITS: f32 = 203.0;

/// Plausible SDR white levels, in nits; anything else reported is treated as unknown.
const SDR_WHITE_RANGE: std::ops::RangeInclusive<f32> = 40.0..=2000.0;

/// Roll-off of highlights: a color whose largest channel is `1 + x` times SDR white is blended
/// toward white by `x / (x + HIGHLIGHT_SHOULDER)` (half way at 3x SDR white).
pub const HIGHLIGHT_SHOULDER: f32 = 2.0;

/// BT.709 luminance weights (linear light).
pub const LUMA_709: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// True if `color_space` (a `DXGI_COLOR_SPACE_TYPE`) is an HDR desktop.
pub fn is_hdr_color_space(color_space: i32) -> bool {
    color_space == COLOR_SPACE_HDR10
}

/// `DISPLAYCONFIG_SDR_WHITE_LEVEL.SDRWhiteLevel` (a multiplier of 80 nits, times 1000) in nits, or
/// None if it isn't a plausible value.
pub fn sdr_white_nits(raw: u32) -> Option<f32> {
    let nits = raw as f32 / 1000.0 * SCRGB_NITS;
    SDR_WHITE_RANGE.contains(&nits).then_some(nits)
}

/// The scale applied to scRGB values so that SDR white (`white_nits`) becomes 1.0.
pub fn scrgb_scale(white_nits: f32) -> f32 {
    let w = if SDR_WHITE_RANGE.contains(&white_nits) { white_nits } else { SDR_WHITE_FALLBACK_NITS };
    SCRGB_NITS / w
}

/// The desktop image format asked of Desktop Duplication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureFormat {
    /// `DXGI_FORMAT_B8G8R8A8_UNORM`, sRGB: SDR desktops (the format used before HDR support).
    Bgra8,
    /// `DXGI_FORMAT_R16G16B16A16_FLOAT`, scRGB: HDR desktops, tone-mapped on the GPU.
    Rgba16Float,
}

impl CaptureFormat {
    pub fn name(self) -> &'static str {
        match self {
            CaptureFormat::Bgra8 => "BGRA8",
            CaptureFormat::Rgba16Float => "RGBA16F (scRGB)",
        }
    }
}

/// Formats to offer `DuplicateOutput1`, in order of preference. FP16 only on an HDR output and
/// only if the tone-mapping pass could be built: without it an FP16 frame couldn't be encoded,
/// and DXGI's own conversion to BGRA8 is what this exists to avoid (but still beats no picture).
pub fn duplicate_formats(hdr_output: bool, tonemapper_ready: bool) -> &'static [CaptureFormat] {
    if hdr_output && tonemapper_ready {
        &[CaptureFormat::Rgba16Float, CaptureFormat::Bgra8]
    } else {
        &[CaptureFormat::Bgra8]
    }
}

/// Reference of the shader's tone mapping (steps 1–3 above): scRGB in, linear 0..1 BT.709 out.
/// Keep in step with `win::tonemap`'s HLSL.
pub fn tone_map(scrgb: [f32; 3], scale: f32) -> [f32; 3] {
    // Non-finite input (never expected from the compositor) becomes black, not NaN.
    let mut c = scrgb.map(|v| if v.is_finite() { (v * scale).clamp(-65504.0, 65504.0) } else { 0.0 });
    let lum = |c: &[f32; 3]| c[0] * LUMA_709[0] + c[1] * LUMA_709[1] + c[2] * LUMA_709[2];
    let y = lum(&c);
    if y <= 0.0 {
        return [0.0; 3];
    }
    // 2. Negative channels: move toward gray (same luminance) until the lowest one is 0.
    let mn = c[0].min(c[1]).min(c[2]);
    if mn < 0.0 {
        let t = y / (y - mn);
        c = c.map(|v| y + (v - y) * t);
    }
    // 3. Highlights: fit the largest channel to 1 (same hue), then pale toward white by how far
    //    above 1 it was.
    let mx = c[0].max(c[1]).max(c[2]);
    if mx > 1.0 {
        let x = mx - 1.0;
        let t = x / (x + HIGHLIGHT_SHOULDER);
        c = c.map(|v| v / mx + (1.0 - v / mx) * t);
    }
    c.map(|v| v.clamp(0.0, 1.0))
}

/// The sRGB transfer function (linear 0..1 → encoded 0..1), as the shader computes it.
pub fn srgb_oetf(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

/// What the GPU stores for an encoded value in an 8-bit UNORM target (round to nearest).
pub fn to_unorm8(x: f32) -> u8 {
    (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// The full per-pixel path: scRGB in, the 8-bit sRGB code values the BGRA8 frame gets.
pub fn scrgb_to_srgb8(scrgb: [f32; 3], scale: f32) -> [u8; 3] {
    tone_map(scrgb, scale).map(|v| to_unorm8(srgb_oetf(v)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srgb_eotf(x: f32) -> f32 {
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    }

    /// What Windows composes for an SDR (sRGB) pixel on an HDR desktop at `white` nits.
    fn sdr_on_hdr(code: [u8; 3], white: f32) -> [f32; 3] {
        code.map(|c| srgb_eotf(c as f32 / 255.0) * white / SCRGB_NITS)
    }

    fn lum(c: [f32; 3]) -> f32 {
        c[0] * LUMA_709[0] + c[1] * LUMA_709[1] + c[2] * LUMA_709[2]
    }

    #[test]
    fn hdr_color_space() {
        assert!(is_hdr_color_space(12));
        assert!(!is_hdr_color_space(0)); // RGB_FULL_G22_NONE_P709: SDR
        assert!(!is_hdr_color_space(1)); // G10 (scRGB) is never what GetDesc1 reports for a panel
    }

    #[test]
    fn sdr_white_level() {
        assert_eq!(sdr_white_nits(1000), Some(80.0));
        assert_eq!(sdr_white_nits(2500), Some(200.0));
        assert_eq!(sdr_white_nits(6000), Some(480.0));
        assert_eq!(sdr_white_nits(0), None);
        assert_eq!(sdr_white_nits(u32::MAX), None);
        assert_eq!(scrgb_scale(80.0), 1.0);
        assert_eq!(scrgb_scale(240.0), 1.0 / 3.0);
        assert_eq!(scrgb_scale(0.0), SCRGB_NITS / SDR_WHITE_FALLBACK_NITS);
        assert_eq!(scrgb_scale(f32::NAN), SCRGB_NITS / SDR_WHITE_FALLBACK_NITS);
    }

    #[test]
    fn format_choice() {
        assert_eq!(duplicate_formats(false, true), &[CaptureFormat::Bgra8]);
        assert_eq!(duplicate_formats(false, false), &[CaptureFormat::Bgra8]);
        assert_eq!(duplicate_formats(true, false), &[CaptureFormat::Bgra8]);
        assert_eq!(duplicate_formats(true, true), &[CaptureFormat::Rgba16Float, CaptureFormat::Bgra8]);
    }

    #[test]
    fn sdr_content_round_trips() {
        // Every gray level and a few colors, at several brightness settings: SDR content comes
        // out as the code values it went in with (within one step of 8-bit rounding).
        for white in [80.0, 203.0, 240.0, 480.0] {
            let scale = scrgb_scale(white);
            let mut colors: Vec<[u8; 3]> = (0..=255u8).map(|v| [v, v, v]).collect();
            colors.extend([[255, 0, 0], [0, 255, 0], [0, 0, 255], [0, 120, 215], [255, 200, 40], [30, 30, 30]]);
            for c in colors {
                let out = scrgb_to_srgb8(sdr_on_hdr(c, white), scale);
                for i in 0..3 {
                    assert!(out[i].abs_diff(c[i]) <= 1, "white {white}: {c:?} -> {out:?}");
                }
            }
        }
    }

    #[test]
    fn sdr_white_is_full_white() {
        for white in [80.0, 203.0, 240.0, 480.0] {
            assert_eq!(scrgb_to_srgb8([white / SCRGB_NITS; 3], scrgb_scale(white)), [255; 3]);
        }
        // Brighter than SDR white: still white, never darker.
        assert_eq!(scrgb_to_srgb8([12.5; 3], scrgb_scale(240.0)), [255; 3]);
    }

    #[test]
    fn highlights_keep_hue() {
        let scale = scrgb_scale(80.0);
        // A saturated orange at 3x SDR white: channel order and ratios of the chroma stay put,
        // it gets lighter (toward white) instead of turning yellow from per-channel clipping.
        let out = tone_map([3.0, 1.5, 0.3], scale);
        assert!(out.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(out[0] >= out[1] && out[1] >= out[2], "{out:?}");
        assert!(out[0] - out[2] > 0.3, "still clearly orange: {out:?}");
        let hue = |c: [f32; 3]| (c[1] - c[2]) / (c[0] - c[2]);
        assert!((hue(out) - hue([3.0, 1.5, 0.3])).abs() < 1e-4, "{out:?}");
        // Brighter versions of the same color never get darker or more saturated.
        let mut last = tone_map([1.0, 0.5, 0.1], scale);
        for k in 1..40 {
            let f = 1.0 + k as f32 * 0.25;
            let cur = tone_map([f, 0.5 * f, 0.1 * f], scale);
            assert!(lum(cur) >= lum(last) - 1e-6, "{f}: {cur:?} vs {last:?}");
            assert!(cur[2] >= last[2] - 1e-6, "{f}: less white than before");
            last = cur;
        }
    }

    #[test]
    fn highlight_curve_is_continuous_at_white() {
        let scale = 1.0;
        let below = tone_map([1.0 - 1e-5, 0.4, 0.2], scale);
        let above = tone_map([1.0 + 1e-5, 0.4, 0.2], scale);
        for i in 0..3 {
            assert!((below[i] - above[i]).abs() < 1e-3, "{below:?} vs {above:?}");
        }
    }

    #[test]
    fn out_of_gamut_and_bad_input() {
        // Wide-gamut green (negative red and blue in scRGB): no negative output, luminance kept.
        let c = [-0.2, 0.9, -0.05];
        let out = tone_map(c, 1.0);
        assert!(out.iter().all(|v| *v >= 0.0), "{out:?}");
        assert!((lum(out) - lum(c)).abs() < 1e-5);
        assert!(out[1] > out[0] && out[1] > out[2]);
        // Black, negative luminance, NaN and infinity: black, never NaN.
        assert_eq!(tone_map([0.0; 3], 1.0), [0.0; 3]);
        assert_eq!(tone_map([-1.0, -1.0, 0.1], 1.0), [0.0; 3]);
        assert_eq!(tone_map([f32::NAN; 3], 1.0), [0.0; 3]);
        assert_eq!(tone_map([f32::INFINITY, 0.0, 0.0], 1.0), [0.0; 3]);
        assert!(tone_map([65504.0, 0.0, 0.0], 1.0).iter().all(|v| v.is_finite()));
    }

    #[test]
    fn srgb_curve() {
        assert_eq!(srgb_oetf(0.0), 0.0);
        assert!((srgb_oetf(1.0) - 1.0).abs() < 1e-6);
        assert_eq!(to_unorm8(srgb_oetf(0.215_860_5)), 128); // sRGB code 128
        assert_eq!(srgb_oetf(-1.0), 0.0);
        assert_eq!(to_unorm8(2.0), 255);
    }
}

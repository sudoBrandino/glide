//! Limited-range ("studio swing") YUV normalization for the viewer's pixel shader.
//!
//! The shader samples decoded planes through UNORM views, so a code value `v` stored in an
//! `n`-bit container arrives as `v / (2^n − 1)`. Black, white and neutral chroma therefore land
//! on different normalized values per format: 16/255 for 8-bit NV12/AYUV, 64/1023 for 10-bit
//! Y410, and 4096/65535 for P010 (10-bit, MSB-aligned in 16) and Y416 (16-bit). One set of 8-bit
//! constants for all of them tints neutral grays on the 10/16-bit formats.

/// Decoder output layouts the shader converts (mirrors `win::decoder::OutFormat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YuvFormat {
    Nv12,
    P010,
    Ayuv,
    Y410,
    Y416,
}

/// Shader constants: `y' = (y − y_off) · y_scale`, `c' = (c − c_off) · c_scale`, giving Y' in
/// [0, 1] and Cb/Cr in [−0.5, 0.5] for nominal-range input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct YuvParams {
    pub y_off: f32,
    pub y_scale: f32,
    pub c_off: f32,
    pub c_scale: f32,
}

#[cfg(windows)]
impl YuvParams {
    pub fn to_array(self) -> [f32; 4] {
        [self.y_off, self.y_scale, self.c_off, self.c_scale]
    }
}

impl YuvFormat {
    /// (significant bits, container bits). Samples are MSB-aligned in the container.
    pub fn bits(self) -> (u32, u32) {
        match self {
            YuvFormat::Nv12 | YuvFormat::Ayuv => (8, 8),
            YuvFormat::Y410 => (10, 10),
            YuvFormat::P010 => (10, 16),
            YuvFormat::Y416 => (16, 16),
        }
    }
}

/// BT.709 limited-range normalization constants for `f`'s UNORM samples.
pub fn yuv_params(f: YuvFormat) -> YuvParams {
    let (bits, container) = f.bits();
    // Code value of an 8-bit level at this depth, MSB-aligned in the container.
    let code = |level8: u32| f64::from((level8 << (bits - 8)) << (container - bits));
    let max = f64::from(((1u64 << container) - 1) as u32);
    YuvParams {
        y_off: (code(16) / max) as f32,
        y_scale: (max / code(219)) as f32,
        c_off: (code(128) / max) as f32,
        c_scale: (max / code(224)) as f32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [YuvFormat; 5] = [YuvFormat::Nv12, YuvFormat::P010, YuvFormat::Ayuv, YuvFormat::Y410, YuvFormat::Y416];

    /// The UNORM value the GPU hands the shader for an 8-bit-equivalent level.
    fn unorm(f: YuvFormat, level8: u32) -> f32 {
        let (bits, container) = f.bits();
        let code = (level8 << (bits - 8)) << (container - bits);
        (f64::from(code) / ((1u64 << container) - 1) as f64) as f32
    }

    /// The shader's math (f32, as on the GPU): limited-range normalize, then BT.709 → RGB.
    fn to_rgb(p: YuvParams, y: f32, u: f32, v: f32) -> [f32; 3] {
        let y = (y - p.y_off) * p.y_scale;
        let u = (u - p.c_off) * p.c_scale;
        let v = (v - p.c_off) * p.c_scale;
        [y + 1.5748 * v, y - 0.187324 * u - 0.468124 * v, y + 1.8556 * u]
    }

    #[test]
    fn exact_black_white_and_neutral_chroma() {
        for f in ALL {
            let p = yuv_params(f);
            let n = |level, off, scale| (unorm(f, level) - off) * scale;
            assert!(n(16, p.y_off, p.y_scale).abs() < 1e-6, "{f:?} black");
            assert!((n(235, p.y_off, p.y_scale) - 1.0).abs() < 1e-6, "{f:?} white");
            assert!(n(128, p.c_off, p.c_scale).abs() < 1e-6, "{f:?} neutral chroma");
            assert!((n(240, p.c_off, p.c_scale) - 0.5).abs() < 1e-6, "{f:?} max chroma");
            assert!((n(16, p.c_off, p.c_scale) + 0.5).abs() < 1e-6, "{f:?} min chroma");
        }
    }

    #[test]
    fn neutral_grays_have_no_tint() {
        for f in ALL {
            let p = yuv_params(f);
            let c = unorm(f, 128);
            for (level, want) in [(16, 0.0), (126, 110.0 / 219.0), (235, 1.0)] {
                let rgb = to_rgb(p, unorm(f, level), c, c);
                for ch in rgb {
                    assert!((ch - want).abs() < 2e-6, "{f:?} Y{level}: {rgb:?}");
                }
            }
        }
    }

    #[test]
    fn eight_bit_constants_tinted_the_wide_formats() {
        // Regression: the old shader applied 8-bit constants to every format.
        let old = YuvParams { y_off: 16.0 / 255.0, y_scale: 255.0 / 219.0, c_off: 128.0 / 255.0, c_scale: 255.0 / 224.0 };
        assert_eq!(yuv_params(YuvFormat::Nv12), yuv_params(YuvFormat::Ayuv));
        assert!((yuv_params(YuvFormat::Nv12).c_off - old.c_off).abs() < 1e-7);
        for f in [YuvFormat::P010, YuvFormat::Y410, YuvFormat::Y416] {
            let c = unorm(f, 128);
            let [r, g, b] = to_rgb(old, unorm(f, 126), c, c);
            assert!(g - r > 1e-3 && g - b > 1e-3, "{f:?} should have shown the green tint");
        }
        // P010 (10-bit MSB-aligned) and Y416 share 16-bit containers and identical levels.
        assert_eq!(yuv_params(YuvFormat::P010), yuv_params(YuvFormat::Y416));
    }
}

//! Cursor bitmaps shared by the host and viewer. The wire uses top-down BGRA with straight alpha.

pub const MAX_CURSOR: u32 = 256;
pub(crate) const MAX_SHAPES: usize = 1024;
pub(crate) const MAX_BYTES: usize = 64 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorImage {
    pub w: u32,
    pub h: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub bgra: Vec<u8>,
}

/// Source pixels and their weights for one destination pixel. For shrinking, measure exact
/// overlap in units of 1/dst of a source pixel. For enlargement, interpolate between centers.
fn samples(i: u32, src: u32, dst: u32) -> impl Iterator<Item = (u32, u64)> {
    let (i, src, dst) = (u64::from(i), u64::from(src), u64::from(dst));
    let (start, end, unit) = if src >= dst {
        (i * src, (i + 1) * src, dst)
    } else {
        let unit = 2 * dst;
        let start = ((2 * i + 1) * src).saturating_sub(dst).min((src - 1) * unit);
        (start, start + unit, unit)
    };
    (start / unit..end.div_ceil(unit)).map(move |p| {
        let overlap = end.min((p + 1) * unit) - start.max(p * unit);
        (p as u32, overlap)
    })
}

impl CursorImage {
    /// Filter in premultiplied space so invisible colors don't bleed into the outline.
    pub(crate) fn resized(&self, w: u32, h: u32) -> Self {
        let mut bgra = vec![0; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let mut rgb = [0u64; 3];
                let (mut alpha, mut total) = (0, 0);
                for (sy, wy) in samples(y, self.h, h) {
                    for (sx, wx) in samples(x, self.w, w) {
                        let i = ((sy * self.w + sx) * 4) as usize;
                        let weight = wx * wy;
                        let a = u64::from(self.bgra[i + 3]) * weight;
                        for (c, sum) in rgb.iter_mut().enumerate() {
                            *sum += u64::from(self.bgra[i + c]) * a;
                        }
                        alpha += a;
                        total += weight;
                    }
                }
                let i = ((y * w + x) * 4) as usize;
                if alpha > 0 {
                    for (c, sum) in rgb.iter().enumerate() {
                        bgra[i + c] = ((sum + alpha / 2) / alpha) as u8;
                    }
                }
                bgra[i + 3] = ((alpha + total / 2) / total) as u8;
            }
        }
        // Map the hotspot pixel's center using the actual rounded image dimensions.
        let hot = |p: u32, src: u32, dst: u32| {
            let center = 2 * u64::from(p.min(src - 1)) + 1;
            (center * u64::from(dst) / (2 * u64::from(src))) as u32
        };
        Self { w, h, hot_x: hot(self.hot_x, self.w, w), hot_y: hot(self.hot_y, self.h, h), bgra }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn view_size(&self, scale: f32) -> (u32, u32) {
        // A large non-square pointer must keep its proportions at the native cursor limit.
        let scale = scale.min(MAX_CURSOR as f32 / self.w.max(self.h) as f32);
        let side = |n| ((n as f32 * scale).round() as u32).clamp(1, MAX_CURSOR);
        (side(self.w), side(self.h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_shrink_weights_coverage_and_keeps_the_tip() {
        let image = CursorImage { w: 3, h: 1, hot_x: 1, hot_y: 0, bgra: vec![255, 0, 0, 255, 0, 255, 0, 0, 0, 0, 255, 255] };
        let small = image.resized(2, 1);
        assert_eq!(small.bgra, [255, 0, 0, 170, 0, 0, 255, 170]);
        assert_eq!((small.hot_x, small.hot_y), (1, 0));
        assert_eq!(image.resized(1, 1).bgra, [128, 0, 128, 170]);
    }

    #[test]
    fn enlarge_interpolates_alpha_and_clamps_the_edges() {
        let image = CursorImage { w: 1, h: 2, hot_x: 0, hot_y: 1, bgra: vec![200, 100, 50, 255, 255, 255, 255, 0] };
        let tall = image.resized(1, 4);
        assert_eq!(tall.bgra, [200, 100, 50, 255, 200, 100, 50, 191, 200, 100, 50, 64, 0, 0, 0, 0]);
        assert_eq!((tall.hot_x, tall.hot_y), (0, 3));
        assert_eq!(image.view_size(0.25), (1, 1));
        assert_eq!(CursorImage { w: 200, h: 100, ..image }.view_size(2.0), (256, 128));
    }
}

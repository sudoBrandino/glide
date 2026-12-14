//! Pixels of the viewer's text panels (status, connection bar, HUD, toasts): GDI's text coverage
//! → a premultiplied BGRA rounded rectangle with a hairline border. Pure, so it tests on any OS;
//! `win::render` rasterizes the text and uploads the result.

/// A panel's colors. Linear 0..1 RGB, straight (not premultiplied) alpha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PanelColors {
    pub fg: [f32; 3],
    pub bg: [f32; 3],
    pub bg_alpha: f32,
    /// The hairline just inside the edge: it separates a dark panel from a dark desktop.
    pub border_rgb: [f32; 3],
    pub border_alpha: f32,
}

/// The hairline's width in pixels for a font `px` high: 1 px at 100 %, up to 2.5 px.
pub(crate) fn border_width(px: i32) -> f32 {
    (px as f32 / 14.0).clamp(1.0, 2.5)
}

/// Text coverage (GDI white-on-black, grayscale AA) → premultiplied BGRA rounded panel, `w` × `h`
/// (`cov.len()` = `w * h`), corners of `radius` px, a `border` px hairline inside the outer edge.
pub(crate) fn compose_panel(cov: &[u32], w: u32, h: u32, radius: f32, border: f32, c: &PanelColors) -> Vec<u32> {
    let (fw, fh) = (w as f32, h as f32);
    let border_alpha = c.border_alpha.clamp(0.0, 1.0);
    let bg_alpha = c.bg_alpha.clamp(0.0, 1.0);
    let mut out = Vec::with_capacity(cov.len());
    for y in 0..h {
        for x in 0..w {
            let v = cov[(y * w + x) as usize];
            let a = ((v & 0xFF).max((v >> 8) & 0xFF).max((v >> 16) & 0xFF)) as f32 / 255.0;
            // rounded-rect signed distance at the pixel center (negative inside) → 1px AA edge
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let qx = (px - fw / 2.0).abs() - (fw / 2.0 - radius);
            let qy = (py - fh / 2.0).abs() - (fh / 2.0 - radius);
            let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - radius;
            let m = (0.5 - d).clamp(0.0, 1.0);
            // The hairline: `border` px wide along the edge, antialiased on its inner side.
            let ring = border_alpha * (d + border + 0.5).clamp(0.0, 1.0);
            // Background, hairline over it, all in the panel's shape (premultiplied).
            let base_a = (ring + bg_alpha * (1.0 - ring)) * m;
            let base = |i: usize| (c.border_rgb[i] * ring + c.bg[i] * bg_alpha * (1.0 - ring)) * m;
            // Text over that.
            let out_a = a * m + base_a * (1.0 - a);
            let ch = |i: usize| to_byte(c.fg[i] * a * m + base(i) * (1.0 - a));
            out.push(ch(2) | ch(1) << 8 | ch(0) << 16 | to_byte(out_a) << 24);
        }
    }
    out
}

fn to_byte(v: f32) -> u32 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARK: PanelColors = PanelColors { fg: [0.95, 0.95, 0.95], bg: [0.133, 0.133, 0.149], bg_alpha: 0.96, border_rgb: [1.0, 1.0, 1.0], border_alpha: 0.16 };

    fn channels(p: u32) -> (u32, u32, u32, u32) {
        ((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF, p >> 24)
    }

    fn panel(w: u32, h: u32, radius: f32, border: f32, c: &PanelColors) -> Vec<u32> {
        compose_panel(&vec![0; (w * h) as usize], w, h, radius, border, c)
    }

    #[test]
    fn hairline_width_follows_the_font_size() {
        assert_eq!(border_width(8), 1.0);
        assert_eq!(border_width(14), 1.0);
        assert_eq!(border_width(21), 1.5);
        assert_eq!(border_width(28), 2.0);
        assert_eq!(border_width(200), 2.5);
    }

    #[test]
    fn premultiplied_everywhere() {
        let (w, h) = (60, 24);
        // Some text in the middle, full and partial coverage.
        let mut cov = vec![0u32; (w * h) as usize];
        for x in 20..40 {
            cov[(12 * w + x) as usize] = 0x00FF_FFFF;
            cov[(13 * w + x) as usize] = 0x0040_4040;
        }
        for c in [DARK, PanelColors { bg_alpha: 0.62, border_alpha: 0.5, bg: [0.0; 3], ..DARK }] {
            for p in compose_panel(&cov, w, h, 9.0, 1.5, &c) {
                let (r, g, b, a) = channels(p);
                assert!(r <= a && g <= a && b <= a, "{p:08x}");
            }
        }
    }

    #[test]
    fn corners_are_transparent_and_the_edge_has_the_hairline() {
        let (w, h) = (80, 30);
        let out = panel(w, h, 12.0, 1.0, &DARK);
        let at = |x: u32, y: u32| channels(out[(y * w + x) as usize]);
        // The outer corner pixels are outside the rounded shape.
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_eq!(at(x, y), (0, 0, 0, 0), "corner {x},{y}");
        }
        // Middle of the top edge: the hairline, lighter than the fill, a bit more opaque.
        let (edge, inside) = (at(w / 2, 0), at(w / 2, h / 2));
        assert!(edge.0 > inside.0 + 20 && edge.1 > inside.1 + 20 && edge.2 > inside.2 + 20, "{edge:?} vs {inside:?}");
        assert!(edge.3 >= inside.3, "{edge:?} vs {inside:?}");
        // Same on the left edge.
        assert!(at(0, h / 2).0 > inside.0 + 20);
        // Two pixels in, it is the plain fill again.
        assert_eq!(at(w / 2, 2), inside);
    }

    #[test]
    fn interior_is_the_background_fill() {
        let (w, h) = (40, 20);
        let out = panel(w, h, 6.0, 2.0, &DARK);
        let (r, g, b, a) = channels(out[(10 * w + 20) as usize]);
        assert_eq!(a, to_byte(DARK.bg_alpha));
        assert_eq!((r, g, b), (to_byte(0.133 * 0.96), to_byte(0.133 * 0.96), to_byte(0.149 * 0.96)));
        // No hairline: the edge is the fill, only antialiased.
        let plain = panel(w, h, 6.0, 2.0, &PanelColors { border_alpha: 0.0, ..DARK });
        assert_eq!(plain[(10 * w + 20) as usize], out[(10 * w + 20) as usize]);
        assert_eq!(channels(plain[20]).0, channels(plain[(10 * w + 20) as usize]).0);
    }

    #[test]
    fn text_is_drawn_over_the_fill() {
        let (w, h) = (40, 20);
        let mut cov = vec![0u32; (w * h) as usize];
        cov[(10 * w + 20) as usize] = 0x00FF_FFFF;
        let out = compose_panel(&cov, w, h, 6.0, 1.0, &DARK);
        assert_eq!(channels(out[(10 * w + 20) as usize]), (to_byte(0.95), to_byte(0.95), to_byte(0.95), 255));
    }
}

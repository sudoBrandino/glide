//! Glide's icons: 24 × 24 line drawings, drawn as strokes so they are sharp at every scale and take
//! any color. The brand mark is `brand/logo/glide-mark-*.svg`.

use super::theme::{Palette, MARK_DARK};
use egui::{pos2, vec2, Color32, ColorImage, Mesh, Painter, Pos2, Rect, Shape, TextureHandle, TextureOptions, Vec2};

/// An SVG path of `M`, `L`, `H`, `V`, `C` and `Z` with absolute coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Icon(&'static str);

pub const SEARCH: Icon = Icon("M 17.5 11 C 17.5 14.6 14.6 17.5 11 17.5 C 7.4 17.5 4.5 14.6 4.5 11 C 4.5 7.4 7.4 4.5 11 4.5 C 14.6 4.5 17.5 7.4 17.5 11 Z M 15.7 15.7 L 20 20");
pub const PLUS: Icon = Icon("M 12 5.5 V 18.5 M 5.5 12 H 18.5");
pub const CLOSE: Icon = Icon("M 6.5 6.5 L 17.5 17.5 M 17.5 6.5 L 6.5 17.5");
pub const CHECK: Icon = Icon("M 5.5 12.5 L 10 17 L 18.5 7.5");
pub const CHEVRON_DOWN: Icon = Icon("M 7 10 L 12 15 L 17 10");
pub const CHEVRON_LEFT: Icon = Icon("M 14 7 L 9 12 L 14 17");
pub const CHEVRON_RIGHT: Icon = Icon("M 10 7 L 15 12 L 10 17");
pub const REFRESH: Icon = Icon("M 19.5 5 V 9.5 H 15 M 19 9.5 C 17.8 6.6 15.1 4.8 12 4.8 C 8 4.8 4.8 8 4.8 12 C 4.8 16 8 19.2 12 19.2 C 15 19.2 17.6 17.4 18.7 14.8");
/// A desktop computer.
pub const DESKTOP: Icon = Icon("M 5.5 4.5 H 18.5 C 19.6 4.5 20.5 5.4 20.5 6.5 V 14 C 20.5 15.1 19.6 16 18.5 16 H 5.5 C 4.4 16 3.5 15.1 3.5 14 V 6.5 C 3.5 5.4 4.4 4.5 5.5 4.5 Z M 12 16 V 19.5 M 8.5 19.5 H 15.5");
pub const LAPTOP: Icon = Icon("M 7 5.5 H 17 C 18.1 5.5 19 6.4 19 7.5 V 15 H 5 V 7.5 C 5 6.4 5.9 5.5 7 5.5 Z M 2.8 18.5 H 21.2");
/// Several computers: the list.
pub const COMPUTERS: Icon = Icon("M 5 4.5 H 15 C 16.1 4.5 17 5.4 17 6.5 V 11.5 C 17 12.6 16.1 13.5 15 13.5 H 5 C 3.9 13.5 3 12.6 3 11.5 V 6.5 C 3 5.4 3.9 4.5 5 4.5 Z M 7.5 16.8 H 11 M 20 8.5 C 20.6 8.8 21 9.6 21 10.3 V 15.8 C 21 17.7 19.9 18.8 18 18.8 H 14.5");
/// This computer, being reached: a screen with an arrow into it.
pub const THIS_COMPUTER: Icon = Icon("M 12.5 4.5 H 5.5 C 4.4 4.5 3.5 5.4 3.5 6.5 V 14 C 3.5 15.1 4.4 16 5.5 16 H 18.5 C 19.6 16 20.5 15.1 20.5 14 V 11.5 M 12 16 V 19.5 M 8.5 19.5 H 15.5 M 20.5 4 L 14 10.5 M 14 6.3 V 10.5 H 18.2");
/// Two sliders.
pub const SETTINGS: Icon = Icon("M 4 8 H 12.8 M 17.8 8 H 20 M 17.8 8 C 17.8 9.4 16.7 10.5 15.3 10.5 C 13.9 10.5 12.8 9.4 12.8 8 C 12.8 6.6 13.9 5.5 15.3 5.5 C 16.7 5.5 17.8 6.6 17.8 8 Z M 4 16 H 6.2 M 11.2 16 H 20 M 11.2 16 C 11.2 17.4 10.1 18.5 8.7 18.5 C 7.3 18.5 6.2 17.4 6.2 16 C 6.2 14.6 7.3 13.5 8.7 13.5 C 10.1 13.5 11.2 14.6 11.2 16 Z");
pub const ORGANIZATION: Icon = Icon("M 5 19.5 V 6 C 5 5.2 5.7 4.5 6.5 4.5 H 13 C 13.8 4.5 14.5 5.2 14.5 6 V 19.5 M 14.5 10 H 17.5 C 18.3 10 19 10.7 19 11.5 V 19.5 M 3 19.5 H 21 M 8.3 8.5 H 11.2 M 8.3 12 H 11.2 M 8.3 15.5 H 11.2");
pub const KEYBOARD: Icon = Icon("M 5 6.5 H 19 C 20.1 6.5 21 7.4 21 8.5 V 15.5 C 21 16.6 20.1 17.5 19 17.5 H 5 C 3.9 17.5 3 16.6 3 15.5 V 8.5 C 3 7.4 3.9 6.5 5 6.5 Z M 6.8 10 H 7 M 10.2 10 H 10.4 M 13.6 10 H 13.8 M 17 10 H 17.2 M 8.5 14 H 15.5");
/// Three sliders, upright: what is set by hand.
pub const ADVANCED: Icon = Icon("M 5.5 4.5 V 12.3 M 5.5 16.7 V 19.5 M 7.7 14.5 C 7.7 15.7 6.7 16.7 5.5 16.7 C 4.3 16.7 3.3 15.7 3.3 14.5 C 3.3 13.3 4.3 12.3 5.5 12.3 C 6.7 12.3 7.7 13.3 7.7 14.5 Z M 12 4.5 V 6.3 M 12 10.7 V 19.5 M 14.2 8.5 C 14.2 9.7 13.2 10.7 12 10.7 C 10.8 10.7 9.8 9.7 9.8 8.5 C 9.8 7.3 10.8 6.3 12 6.3 C 13.2 6.3 14.2 7.3 14.2 8.5 Z M 18.5 4.5 V 10.8 M 18.5 15.2 V 19.5 M 20.7 13 C 20.7 14.2 19.7 15.2 18.5 15.2 C 17.3 15.2 16.3 14.2 16.3 13 C 16.3 11.8 17.3 10.8 18.5 10.8 C 19.7 10.8 20.7 11.8 20.7 13 Z");
/// Windows asks for an administrator.
pub const SHIELD: Icon = Icon("M 12 3.8 L 18.8 6.3 V 11.5 C 18.8 15.6 16.1 18.8 12 20.3 C 7.9 18.8 5.2 15.6 5.2 11.5 V 6.3 L 12 3.8 Z");
pub const POWER: Icon = Icon("M 12 4 V 11.5 M 7.6 6.8 C 5.9 8.1 4.8 10.1 4.8 12.4 C 4.8 16.4 8 19.6 12 19.6 C 16 19.6 19.2 16.4 19.2 12.4 C 19.2 10.1 18.1 8.1 16.4 6.8");
pub const EDIT: Icon = Icon("M 5 19 L 5.8 15.2 L 15.6 5.4 C 16.4 4.6 17.6 4.6 18.4 5.4 L 18.6 5.6 C 19.4 6.4 19.4 7.6 18.6 8.4 L 8.8 18.2 L 5 19 Z M 14 7 L 17 10");
pub const COPY: Icon = Icon("M 10.5 8.5 H 17.5 C 18.6 8.5 19.5 9.4 19.5 10.5 V 17.5 C 19.5 18.6 18.6 19.5 17.5 19.5 H 10.5 C 9.4 19.5 8.5 18.6 8.5 17.5 V 10.5 C 8.5 9.4 9.4 8.5 10.5 8.5 Z M 5.5 15.5 C 4.9 15.2 4.5 14.6 4.5 13.8 V 6.5 C 4.5 5.4 5.4 4.5 6.5 4.5 H 13.8 C 14.6 4.5 15.2 4.9 15.5 5.5");
/// Two become one.
pub const COMBINE: Icon = Icon("M 4 6.5 H 6 C 9.8 6.5 9.8 12 13.6 12 H 20 M 4 17.5 H 6 C 9.8 17.5 9.8 12 13.6 12 M 16.5 8.5 L 20 12 L 16.5 15.5");
pub const CUT: Icon = Icon("M 9.2 16.8 C 9.2 18.3 8 19.5 6.5 19.5 C 5 19.5 3.8 18.3 3.8 16.8 C 3.8 15.3 5 14.1 6.5 14.1 C 8 14.1 9.2 15.3 9.2 16.8 Z M 20.2 16.8 C 20.2 18.3 19 19.5 17.5 19.5 C 16 19.5 14.8 18.3 14.8 16.8 C 14.8 15.3 16 14.1 17.5 14.1 C 19 14.1 20.2 15.3 20.2 16.8 Z M 8 14.5 L 16 4.5 M 16 14.5 L 8 4.5");
pub const PASTE: Icon = Icon("M 9 5.5 H 7.5 C 6.4 5.5 5.5 6.4 5.5 7.5 V 17.5 C 5.5 18.6 6.4 19.5 7.5 19.5 H 16.5 C 17.6 19.5 18.5 18.6 18.5 17.5 V 7.5 C 18.5 6.4 17.6 5.5 16.5 5.5 H 15 M 10 4 H 14 C 14.6 4 15 4.4 15 5 V 6.5 C 15 7.1 14.6 7.5 14 7.5 H 10 C 9.4 7.5 9 7.1 9 6.5 V 5 C 9 4.4 9.4 4 10 4 Z");
/// Text with its ends marked: select all of it.
pub const SELECT: Icon = Icon("M 4 4.5 H 7 M 5.5 4.5 V 19.5 M 4 19.5 H 7 M 17 4.5 H 20 M 18.5 4.5 V 19.5 M 17 19.5 H 20 M 9 9 H 15 M 12 9 V 15.5");
pub const REMOVE: Icon = Icon("M 4.5 7 H 19.5 M 9 7 V 5.5 C 9 4.9 9.4 4.5 10 4.5 H 14 C 14.6 4.5 15 4.9 15 5.5 V 7 M 6.5 7 L 7.2 17.7 C 7.3 18.7 8.1 19.5 9.2 19.5 H 14.8 C 15.9 19.5 16.7 18.7 16.8 17.7 L 17.5 7 M 10.3 10.5 V 16 M 13.7 10.5 V 16");
/// A broken link: forget a pairing.
pub const UNPAIR: Icon = Icon("M 9.5 7 H 8 C 5.2 7 3 9.2 3 12 C 3 14.8 5.2 17 8 17 H 9.5 M 14.5 7 H 16 C 18.8 7 21 9.2 21 12 C 21 14.8 18.8 17 16 17 H 14.5 M 8.5 12 H 10 M 14 12 H 15.5");
pub const EYE: Icon = Icon("M 2.8 12 C 4.8 8 8.1 5.8 12 5.8 C 15.9 5.8 19.2 8 21.2 12 C 19.2 16 15.9 18.2 12 18.2 C 8.1 18.2 4.8 16 2.8 12 Z M 14.8 12 C 14.8 13.5 13.5 14.8 12 14.8 C 10.5 14.8 9.2 13.5 9.2 12 C 9.2 10.5 10.5 9.2 12 9.2 C 13.5 9.2 14.8 10.5 14.8 12 Z");
pub const INFO: Icon = Icon("M 20 12 C 20 16.4 16.4 20 12 20 C 7.6 20 4 16.4 4 12 C 4 7.6 7.6 4 12 4 C 16.4 4 20 7.6 20 12 Z M 12 11.2 V 16 M 12 8 V 8.1");
/// A key, and a USB plug: this PC's are in use on the other computer.
pub const KEY: Icon = Icon("M 12 9 C 12 11.5 10 13.5 7.5 13.5 C 5 13.5 3 11.5 3 9 C 3 6.5 5 4.5 7.5 4.5 C 10 4.5 12 6.5 12 9 Z M 10.7 12.2 L 18.5 20 M 15 16.5 L 17.5 14 M 17.5 19 L 20 16.5");
pub const USB: Icon = Icon("M 9 3.5 V 8 M 15 3.5 V 8 M 6.5 8 H 17.5 V 11.5 C 17.5 14.5 15 17 12 17 C 9 17 6.5 14.5 6.5 11.5 V 8 Z M 12 17 V 20.5");
/// This computer's microphone is on for the other one.
pub const MICROPHONE: Icon = Icon("M 9 6.5 C 9 4.8 10.3 3.5 12 3.5 C 13.7 3.5 15 4.8 15 6.5 V 11.5 C 15 13.2 13.7 14.5 12 14.5 C 10.3 14.5 9 13.2 9 11.5 V 6.5 Z M 5.5 11.5 C 5.5 15 8.4 17.5 12 17.5 C 15.6 17.5 18.5 15 18.5 11.5 M 12 17.5 V 20.5 M 9 20.5 H 15");
pub const PIN: Icon = Icon("M 9 4 H 15 M 10 4 V 10 L 7 13.5 H 17 L 14 10 V 4 M 12 13.5 V 20");
pub const MINIMIZE: Icon = Icon("M 6 12.5 H 18");
/// Corners pointing out: full screen. Pointing in: back to a window.
pub const LARGER: Icon = Icon("M 5 9.5 V 5 H 9.5 M 14.5 5 H 19 V 9.5 M 19 14.5 V 19 H 14.5 M 9.5 19 H 5 V 14.5");
pub const SMALLER: Icon = Icon("M 9.5 5 V 9.5 H 5 M 19 9.5 H 14.5 V 5 M 14.5 19 V 14.5 H 19 M 5 14.5 H 9.5 V 19");
pub const STAR: Icon = Icon("M 12 4 L 14.4 9.2 L 20 9.9 L 15.9 13.8 L 17 19.4 L 12 16.6 L 7 19.4 L 8.1 13.8 L 4 9.9 L 9.6 9.2 Z");

const MARK: [&str; 2] = ["M 103 27 H 42 C 26 27 20 33 20 49 V 79 C 20 95 26 101 42 101 H 72", "M 58 64 H 95 C 103 64 108 69 108 77 V 87 C 108 95 103 101 95 101"];

/// The path as open or closed lines, `at` placing its coordinates.
fn lines(path: &str, at: impl Fn(f32, f32) -> Pos2) -> Vec<(Vec<Pos2>, bool)> {
    let mut out: Vec<(Vec<Pos2>, bool)> = Vec::new();
    let mut words = path.split_ascii_whitespace();
    let num = |words: &mut std::str::SplitAsciiWhitespace| words.next().and_then(|w| w.parse::<f32>().ok()).unwrap_or(0.0);
    let (mut x, mut y) = (0.0, 0.0);
    while let Some(cmd) = words.next() {
        match cmd {
            "M" => {
                (x, y) = (num(&mut words), num(&mut words));
                out.push((vec![at(x, y)], false));
                continue;
            }
            "L" => (x, y) = (num(&mut words), num(&mut words)),
            "H" => x = num(&mut words),
            "V" => y = num(&mut words),
            "C" => {
                let c: [f32; 6] = std::array::from_fn(|_| num(&mut words));
                if let Some((line, _)) = out.last_mut() {
                    const STEPS: usize = 14;
                    for i in 1..STEPS {
                        let t = i as f32 / STEPS as f32;
                        let u = 1.0 - t;
                        let mix = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
                        line.push(at(mix(x, c[0], c[2], c[4]), mix(y, c[1], c[3], c[5])));
                    }
                }
                (x, y) = (c[4], c[5]);
            }
            "Z" => {
                if let Some((line, closed)) = out.last_mut() {
                    *closed = true;
                    if line.len() > 2 && line[0].distance(line[line.len() - 1]) < 0.01 {
                        line.pop();
                    }
                }
                continue;
            }
            _ => continue,
        }
        if let Some((line, _)) = out.last_mut() {
            line.push(at(x, y));
        }
    }
    out
}

/// A drawing as coverage, one byte of alpha per pixel. Icons repeat and hardly change, so each is
/// worked out once for its size and then painted like a letter.
struct Mask {
    n: usize,
    px: Vec<f32>,
}

impl Mask {
    /// How far inside a shape a pixel's center is, for the box around `points` grown by `by`.
    fn cover(&mut self, points: &[Pos2], by: f32, inside: impl Fn(Pos2) -> f32) {
        let r = Rect::from_points(points).expand(by + 1.0);
        let to = |v: f32| (v.max(0.0) as usize).min(self.n);
        for y in to(r.min.y)..to(r.max.y.ceil()) {
            for x in to(r.min.x)..to(r.max.x.ceil()) {
                let d = &mut self.px[y * self.n + x];
                *d = d.max((inside(pos2(x as f32 + 0.5, y as f32 + 0.5)) + 0.5).clamp(0.0, 1.0));
            }
        }
    }

    /// A line of `width` with round ends and corners.
    fn line(&mut self, points: &[Pos2], closed: bool, width: f32) {
        let last = points.last().filter(|_| closed).zip(points.first());
        for (a, b) in points.iter().zip(points.iter().skip(1)).chain(last) {
            let (a, d) = (*a, *b - *a);
            self.cover(&[a, *b], width / 2.0, |p| {
                let t = if d == Vec2::ZERO { 0.0 } else { ((p - a).dot(d) / d.length_sq()).clamp(0.0, 1.0) };
                width / 2.0 - p.distance(a + d * t)
            });
        }
    }

    /// Everything inside a closed line; the line itself softens the edge.
    fn fill(&mut self, points: &[Pos2]) {
        self.cover(points, 0.0, |p| {
            let crossed = (0..points.len()).filter(|&i| {
                let (a, b) = (points[i], points[(i + 1) % points.len()]);
                (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x
            });
            if crossed.count() % 2 == 1 { 0.5 } else { -0.5 }
        });
    }
}

/// Paint what `draw` puts in a mask of `size` points around `center`. `key` is everything else the
/// drawing depends on. `draw` gets the middle of the mask and the pixels per point.
fn paint(p: &Painter, key: impl std::hash::Hash + std::fmt::Debug, center: Pos2, size: f32, color: Color32, draw: impl FnOnce(&mut Mask, Pos2, f32)) {
    if color == Color32::TRANSPARENT {
        return;
    }
    let scale = p.pixels_per_point();
    // To the nearest half pixel.
    let twice = (center.to_vec2() * scale * 2.0).round();
    let half = (twice / 2.0).floor();
    let odd = twice - half * 2.0;
    let r = (size * scale / 2.0).ceil() as usize + 1;
    let id = egui::Id::unique(("icon", key, (size * scale).to_bits(), scale.to_bits(), (odd.x as u8, odd.y as u8)));
    let texture = p.ctx().data(|d| d.get_temp::<TextureHandle>(id)).unwrap_or_else(|| {
        let n = 2 * r + 1;
        let mut m = Mask { n, px: vec![0.0; n * n] };
        draw(&mut m, Pos2::ZERO + Vec2::splat(r as f32) + odd / 2.0, scale);
        let px = m.px.iter().map(|a| Color32::from_white_alpha((a * 255.0).round() as u8)).collect();
        let t = p.ctx().load_texture("icon", ColorImage::new([n, n], px), TextureOptions::NEAREST);
        p.ctx().data_mut(|d| d.insert_temp(id, t.clone()));
        t
    });
    let at = Rect::from_min_size((Pos2::ZERO + half - Vec2::splat(r as f32)) / scale, Vec2::splat((2 * r + 1) as f32 / scale));
    let mut mesh = Mesh::with_texture(texture.id());
    mesh.add_rect_with_uv(at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), color);
    p.add(Shape::mesh(mesh));
}

/// The lines of `path`, whose coordinates go up to `view`.
fn stroke(p: &Painter, path: &'static str, view: f32, center: Pos2, size: f32, width: f32, color: Color32) {
    paint(p, (path, width.to_bits()), center, size + width, color, |m, mid, scale| {
        let k = size * scale / view;
        for (points, closed) in lines(path, |x, y| mid + (vec2(x, y) - Vec2::splat(view / 2.0)) * k) {
            m.line(&points, closed, width * scale);
        }
    });
}

impl Icon {
    /// Draw it `size` points large around `center`.
    pub fn draw(self, p: &Painter, center: Pos2, size: f32, color: Color32) {
        // 1.75 of 24, but never so thin that it turns gray.
        stroke(p, self.0, 24.0, center, size, (1.75 * size / 24.0).max(1.25), color);
    }
}

/// The star of a favorite, filled.
pub fn star(p: &Painter, center: Pos2, size: f32, color: Color32) {
    paint(p, "star", center, size, color, |m, mid, scale| {
        let k = size * scale / 24.0;
        for (points, _) in lines(STAR.0, |x, y| mid + (vec2(x, y) - Vec2::splat(12.0)) * k) {
            m.fill(&points);
            m.line(&points, true, (k / scale).max(0.8) * scale);
        }
    });
}

/// Three dots: more.
pub fn dots(p: &Painter, center: Pos2, color: Color32) {
    for dx in [-5.0, 0.0, 5.0] {
        dot(p, pos2(center.x + dx, center.y), 1.5, color);
    }
}

/// The brand mark in the square `r`.
pub fn mark(p: &Painter, r: Rect, c: &Palette) {
    for (path, color) in MARK.into_iter().zip([c.text, if c.dark && !c.contrast { MARK_DARK } else { c.accent }]) {
        stroke(p, path, 128.0, r.center(), r.width(), 14.5 * r.width() / 128.0, color);
    }
}

/// A ring as wide as a [`dot`] of `radius`.
pub fn ring(p: &Painter, at: Pos2, radius: f32, color: Color32) {
    p.circle_stroke(at, radius - 0.75, egui::Stroke::new(1.5, color));
}

/// A round dot: egui's own small circles have eight corners.
pub fn dot(p: &Painter, at: Pos2, radius: f32, color: Color32) {
    paint(p, "dot", at, 2.0 * radius, color, |m, mid, scale| m.line(&[mid, mid], false, 2.0 * radius * scale));
}

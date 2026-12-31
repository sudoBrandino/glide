//! Paints egui's triangles into memory, on the CPU: premultiplied `0xAARRGGBB`, blended in gamma
//! space as egui expects. Glide's windows change rarely and are small, so this costs a few
//! milliseconds per change and starts no graphics driver.

use egui::emath::GuiRounding;
use egui::epaint::{ImageData, Mesh, RectShape, Vertex};
use egui::{Color32, CornerRadius, Rect, StrokeKind, TextureId, TexturesDelta};
use std::collections::HashMap;

struct Texture {
    w: usize,
    h: usize,
    /// egui's letters.
    text: bool,
    px: Vec<Color32>,
}

impl Texture {
    /// Nearest texel: glyphs are drawn at their own size, on whole pixels.
    #[inline]
    fn at(&self, u: f32, v: f32) -> [u8; 4] {
        let x = ((u * self.w as f32) as usize).min(self.w - 1);
        let y = ((v * self.h as f32) as usize).min(self.h - 1);
        self.px[y * self.w + x].to_array()
    }
}

#[derive(Default)]
pub struct Raster {
    textures: HashMap<TextureId, Texture>,
}

#[inline]
fn mul(a: u8, b: u8) -> u8 {
    let x = a as u32 * b as u32 + 128;
    ((x + (x >> 8)) >> 8) as u8
}

#[inline]
fn pack([r, g, b, a]: [u8; 4]) -> u32 {
    // A color brighter than its alpha (egui's additive ones) would carry into the next channel.
    (a as u32) << 24 | (r.min(a) as u32) << 16 | (g.min(a) as u32) << 8 | b.min(a) as u32
}

/// `src` over `dst`, two channels at a time.
#[inline]
fn over(dst: u32, src: u32) -> u32 {
    let k = 255 - (src >> 24);
    let rb = (dst & 0x00FF_00FF) * k + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let ag = ((dst >> 8) & 0x00FF_00FF) * k + 0x0080_0080;
    let ag = (ag + ((ag >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    src + (rb | ag)
}

impl Raster {
    /// Before painting: new and changed textures (the glyphs).
    pub fn update(&mut self, delta: &TexturesDelta) {
        for (id, changes) in &delta.set {
            for change in changes {
                let ImageData::Color(image) = &change.image;
                let [w, h] = image.resolution();
                let px = image.pixels();
                match change.pos {
                    None => {
                        self.textures.insert(*id, Texture { w, h, text: *id == TextureId::default(), px: px.to_vec() });
                    }
                    Some([x, y]) => {
                        if let Some(t) = self.textures.get_mut(id) {
                            for (row, line) in px.chunks_exact(w.max(1)).enumerate() {
                                t.px[(y + row) * t.w + x..][..w].copy_from_slice(line);
                            }
                        }
                    }
                }
            }
        }
    }

    /// After painting: textures egui no longer uses.
    pub fn free(&mut self, delta: &TexturesDelta) {
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    /// Fill `area` of `buf` with `bg` and paint `items` over it, each inside its rectangle. `buf` is `w` pixels wide with `scale` of
    /// them per point. Large areas are shared out among a few threads.
    pub fn paint(&self, buf: &mut [u32], w: usize, area: Area, scale: f32, bg: u32, items: &[(Rect, Item)]) {
        let rows = area.y1.saturating_sub(area.y0);
        if rows == 0 || w == 0 {
            return;
        }
        // Use the last opaque fill of the whole area as the background. Keep painting
        // fractional edges over bg when the box only covers the area within rounding error.
        let (mut bg, mut items) = (bg, items);
        for (i, (clip, item)) in items.iter().enumerate().rev() {
            let Item::Box(b) = item else { continue };
            if !b.flat() || !Clip::new(*clip, scale).holds(&area) {
                continue;
            }
            if b.holds(&area, 0.0) {
                bg = pack(b.fill.map(|c| c as u8));
                items = &items[i + 1..];
                break;
            }
            if b.holds(&area, 0.01) {
                items = &items[i..];
                break;
            }
        }
        let workers = if area.pixels() < 150_000 { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get()).min(6) };
        let band = rows.div_ceil(workers);
        let paint = |(i, part): (usize, &mut [u32])| {
            let y0 = area.y0 + i * band;
            let clip = Clip { x0: area.x0 as i64, y0: y0 as i64, x1: area.x1.min(w) as i64, y1: (y0 + part.len() / w) as i64 };
            for row in part.chunks_exact_mut(w) {
                row[clip.x0 as usize..clip.x1 as usize].fill(bg);
            }
            self.paint_band(part, w, scale, &clip, items);
        };
        let mut bands = buf[area.y0 * w..area.y1 * w].chunks_mut(band * w).enumerate();
        std::thread::scope(|s| {
            let mine = bands.next();
            for b in bands {
                s.spawn(move || paint(b));
            }
            mine.into_iter().for_each(paint);
        });
    }

    fn paint_band(&self, buf: &mut [u32], w: usize, scale: f32, band: &Clip, items: &[(Rect, Item)]) {
        let mut tones = Tones::default();
        for (clip, item) in items {
            let clip = Clip::new(*clip, scale).both(band);
            if clip.x0 >= clip.x1 || clip.y0 >= clip.y1 {
                continue;
            }
            let mut dst = Target { buf, width: w, top: band.y0, clip, scale };
            let mesh = match item {
                Item::Mesh(m) => m,
                Item::Box(b) => {
                    dst.rounded(b);
                    continue;
                }
            };
            let Some(tex) = self.textures.get(&mesh.texture_id) else { continue };
            let mut rest = &mesh.indices[..];
            while rest.len() >= 3 {
                let at = |i: usize| &mesh.vertices[rest[i] as usize];
                // Two triangles that make an upright rectangle: every glyph is one.
                if rest.len() >= 6 && dst.rectangle(tex, &mut tones, [at(0), at(1), at(2), at(3), at(4), at(5)]) {
                    rest = &rest[6..];
                    continue;
                }
                dst.triangle(tex, &mut tones, [at(0), at(1), at(2)]);
                rest = &rest[3..];
            }
        }
    }
}

/// Something to paint.
pub enum Item {
    Mesh(Mesh),
    Box(Box),
}

/// A rectangle with round corners, a fill and a line along its inside, in pixels. Nearly everything
/// in a window is one. As triangles, their corners and lines cost ten times what their pixels do.
pub struct Box {
    /// Left, top, right, bottom, the line included.
    outer: [f32; 4],
    /// Left top, right top, left bottom, right bottom.
    radius: [f32; 4],
    line: f32,
    fill: [f32; 4],
    stroke: [f32; 4],
}

impl Box {
    /// None: `s` is something for triangles, such as a shadow.
    pub fn new(s: &RectShape, scale: f32) -> Option<Box> {
        let line = if s.stroke.is_empty() { 0.0 } else { s.stroke.width };
        let r = s.rect.round_to_pixels(scale);
        let plain = s.brush.is_none() && s.angle == 0.0 && s.blur_width == 0.0 && s.round_to_pixels != Some(false);
        let r = match s.stroke_kind {
            StrokeKind::Outside => r.expand(line),
            StrokeKind::Inside => r,
            StrokeKind::Middle if line == 0.0 => r,
            StrokeKind::Middle => return None,
        };
        // Thin ones are lines to egui.
        if !plain || !r.is_finite() || r.size().min_elem() * scale <= 2.0 * line * scale + 2.0 {
            return None;
        }
        let CornerRadius { nw, ne, sw, se } = s.corner_radius;
        let grow = if s.stroke_kind == StrokeKind::Outside { line } else { 0.0 };
        let most = r.size().min_elem() / 2.0;
        // egui's own corners are this much rounder than asked for.
        let radius = [nw, ne, sw, se].map(|c| if c == 0 { 0.0 } else { (c as f32 + grow + 0.4).max(line + 0.1).min(most) * scale });
        let color = |c: Color32| {
            let [r, g, b, a] = c.to_array();
            [r.min(a), g.min(a), b.min(a), a].map(|v| v as f32)
        };
        Some(Box { outer: [r.min.x, r.min.y, r.max.x, r.max.y].map(|v| v * scale), radius, line: line * scale, fill: color(s.fill), stroke: color(s.stroke.color) })
    }

    /// Only one color.
    fn flat(&self) -> bool {
        self.line == 0.0 && self.radius == [0.0; 4] && self.fill[3] == 255.0
    }

    fn holds(&self, a: &Area, tolerance: f32) -> bool {
        let [x0, y0, x1, y1] = self.outer;
        x0 <= a.x0 as f32 + tolerance && y0 <= a.y0 as f32 + tolerance && x1 >= a.x1 as f32 - tolerance && y1 >= a.y1 as f32 - tolerance
    }

    /// The color of a pixel, with how much of it is covered.
    #[inline]
    fn at(&self, x: i64, y: i64) -> u32 {
        let [x0, y0, x1, y1] = self.outer;
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let (left, top) = (px - x0 < x1 - px, py - y0 < y1 - py);
        let r = self.radius[usize::from(!left) + 2 * usize::from(!top)];
        // Distance to the nearest sides, and out of the corner's circle.
        let (dx, dy) = (if left { px - x0 } else { x1 - px }, if top { py - y0 } else { y1 - py });
        let depth = |r: f32, dx: f32, dy: f32| if dx < r && dy < r { r - ((r - dx) * (r - dx) + (r - dy) * (r - dy)).sqrt() } else { dx.min(dy) };
        let all = (depth(r, dx, dy) + 0.5).clamp(0.0, 1.0);
        if all == 0.0 {
            return 0;
        }
        let inner = if self.line == 0.0 { all } else { (depth((r - self.line).max(0.0), dx - self.line, dy - self.line) + 0.5).clamp(0.0, all) };
        let [r, g, b, a] = [0, 1, 2, 3].map(|i| (self.fill[i] * inner + self.stroke[i] * (all - inner) + 0.5) as u32);
        a << 24 | r << 16 | g << 8 | b
    }
}

/// Whole pixels, `x1` and `y1` not included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Area {
    pub fn pixels(&self) -> usize {
        self.x1.saturating_sub(self.x0) * self.y1.saturating_sub(self.y0)
    }
    pub fn touches(&self, o: &Area) -> bool {
        self.x0 < o.x1 && o.x0 < self.x1 && self.y0 < o.y1 && o.y0 < self.y1
    }
    pub fn union(&self, o: &Area) -> Area {
        Area { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }
}

/// How much of a glyph's coverage becomes ink, for one text color. Blending coverage as it is makes
/// light text on dark look thin and dark text on light heavy. DirectWrite corrects for it by the
/// text's color, so this is its formula and defaults (gamma 1.8, contrast 1.0): text here has the
/// weight it has in other Windows apps. From `dwrite_helpers.hlsl` in Microsoft's Windows Terminal
/// (MIT, "Copyright (c) Microsoft Corporation").
struct Tone {
    color: [u8; 4],
    /// For letters; icons are painted as they are.
    text: bool,
    /// The color with the ink for each coverage.
    inked: [u32; 256],
}

/// The tones used so far: a window has a handful of text colors.
#[derive(Default)]
struct Tones {
    all: Vec<Tone>,
    last: usize,
}

impl Tones {
    fn of(&mut self, color: [u8; 4], text: bool) -> &Tone {
        if self.all.get(self.last).is_none_or(|t| t.color != color || t.text != text) {
            self.last = self.all.iter().position(|t| t.color == color && t.text == text).unwrap_or_else(|| {
                if self.all.len() == 32 {
                    self.all.clear();
                }
                self.all.push(Tone::new(color, text));
                self.all.len() - 1
            });
        }
        &self.all[self.last]
    }
}

impl Tone {
    fn new(color: [u8; 4], text: bool) -> Tone {
        let mut ink = [0; 256];
        let a = (color[3] as f32).max(1.0);
        let [r, g, b] = [color[0], color[1], color[2]].map(|c| (c as f32 / a).min(1.0));
        let contrast = ((r * 0.30 + g * 0.59 + b * 0.11) * -4.0 + 3.0).clamp(0.0, 1.0);
        let light = r * 0.25 + g * 0.5 + b * 0.25;
        for (i, ink) in ink.iter_mut().enumerate() {
            if !text {
                *ink = i as u8;
                continue;
            }
            let x = i as f32 / 255.0;
            let x = x * (contrast + 1.0) / (x * contrast + 1.0);
            let x = x + x * (1.0 - x) * ((0.148_054_42 * light - 0.894_594_55) * x + (1.475_908 * light - 0.324_668_26));
            *ink = (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        Tone { color, text, inked: ink.map(|k| pack(color.map(|c| mul(c, k)))) }
    }

    /// `texel` of the font texture in the text color. Colored glyphs (emoji) stay as they are.
    #[inline]
    fn apply(&self, texel: [u8; 4]) -> u32 {
        let [r, g, b, a] = texel;
        if r == a && g == a && b == a {
            return self.inked[a as usize];
        }
        pack([0, 1, 2, 3].map(|i| mul(self.color[i], texel[i])))
    }
}

#[derive(Clone, Copy)]
struct Clip {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl Clip {
    fn new(r: Rect, scale: f32) -> Clip {
        let edge = |v: f32| (v * scale).round().clamp(0.0, 1e6) as i64;
        Clip { x0: edge(r.min.x), y0: edge(r.min.y), x1: edge(r.max.x), y1: edge(r.max.y) }
    }
    fn both(&self, o: &Clip) -> Clip {
        Clip { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }
    fn holds(&self, a: &Area) -> bool {
        self.x0 <= a.x0 as i64 && self.y0 <= a.y0 as i64 && self.x1 >= a.x1 as i64 && self.y1 >= a.y1 as i64
    }
}

struct Target<'a> {
    buf: &'a mut [u32],
    width: usize,
    /// The window row `buf` starts at.
    top: i64,
    clip: Clip,
    scale: f32,
}

impl Target<'_> {
    #[inline]
    fn row(&mut self, y: i64, a: i64, b: i64) -> &mut [u32] {
        &mut self.buf[(y - self.top) as usize * self.width..][a as usize..b as usize]
    }

    fn rounded(&mut self, b: &Box) {
        let [x0, y0, x1, y1] = b.outer;
        let [lt, rt, lb, rb] = b.radius;
        // Beyond the corners and the line, a row is one color, and so is a column.
        let edge = |r: f32| (r.max(b.line) + 1.0).ceil() as i64;
        let (l, t, r, bottom) = (x0.floor() as i64, y0.floor() as i64, x1.ceil() as i64, y1.ceil() as i64);
        let (ca, cb) = (l.max(self.clip.x0), r.min(self.clip.x1));
        let (ya, yb) = (t.max(self.clip.y0), bottom.min(self.clip.y1));
        if ca >= cb || ya >= yb {
            return;
        }
        let (mx, my) = ((l + r) / 2, (t + bottom) / 2);
        let (mt, mb) = (t + edge(lt.max(rt)), bottom - edge(lb.max(rb)));
        // When the clip and the sample row both miss the corners, only the line
        // needs separate pixels at the sides, even on a card with a large radius.
        let straight = ya >= mt && yb <= mb && (mt..mb).contains(&my);
        let side = |radius| if straight { edge(0.0) } else { edge(radius) };
        let (ml, mr) = ((l + side(lt.max(lb))).min(mx), (r - side(rt.max(rb))).max(mx));
        let (mt, mb) = (mt.min(my), mb.max(my));
        let (a, z) = (ml.clamp(ca, cb), mr.clamp(ca, cb));
        // The sides of the rows that are all the same.
        let sides: Vec<u32> = (ca..a).chain(z..cb).map(|x| b.at(x, my)).collect();
        for y in ya..yb {
            let same = (mt..mb).contains(&y);
            let middle = b.at(mx, y);
            let row = self.row(y, ca, cb);
            let (left, rest) = row.split_at_mut((a - ca) as usize);
            let (mid, right) = rest.split_at_mut((z - a) as usize);
            fill(mid, middle);
            if same {
                left.iter_mut().chain(right).zip(&sides).for_each(|(d, c)| *d = over(*d, *c));
            } else {
                left.iter_mut().zip(ca..).chain(right.iter_mut().zip(z..)).for_each(|(d, x)| *d = over(*d, b.at(x, y)));
            }
        }
    }

    /// Draws the two triangles if they are one upright, one-colored rectangle on whole pixels,
    /// flat or with one texel per pixel. False: they are something else.
    fn rectangle(&mut self, tex: &Texture, tones: &mut Tones, v: [&Vertex; 6]) -> bool {
        // `Mesh::add_rect_with_uv`: 0 1 2, 2 1 3, from left top, right top, left bottom.
        let [lt, rt, lb, lb2, rt2, rb] = v;
        let same = |a: &Vertex, b: &Vertex| a.pos == b.pos && a.uv == b.uv;
        let upright = same(lb, lb2) && same(rt, rt2) && lt.pos.x == lb.pos.x && rt.pos.x == rb.pos.x && lt.pos.y == rt.pos.y && lb.pos.y == rb.pos.y;
        if !upright || v.iter().any(|x| x.color != lt.color) {
            return false;
        }
        let px = |p: f32| {
            let p = p * self.scale;
            let r = p.round();
            ((p - r).abs() < 0.02).then_some(r as i64)
        };
        let (Some(x0), Some(y0), Some(x1), Some(y1)) = (px(lt.pos.x), px(lt.pos.y), px(rb.pos.x), px(rb.pos.y)) else { return false };
        let (ca, cb) = (x0.max(self.clip.x0), x1.min(self.clip.x1));
        let (ya, yb) = (y0.max(self.clip.y0), y1.min(self.clip.y1));
        if lt.uv == rb.uv {
            let texel = tex.at(lt.uv.x, lt.uv.y);
            let c = lt.color.to_array();
            let flat = pack([0, 1, 2, 3].map(|i| mul(c[i], texel[i])));
            if flat != 0 && ca < cb {
                (ya..yb).for_each(|y| fill(self.row(y, ca, cb), flat));
            }
            return true;
        }
        let tx = |u: f32| (u * tex.w as f32).round() as i64;
        let ty = |v: f32| (v * tex.h as f32).round() as i64;
        let (u0, v0, u1, v1) = (tx(lt.uv.x), ty(lt.uv.y), tx(rb.uv.x), ty(rb.uv.y));
        if (u1 - u0, v1 - v0) != (x1 - x0, y1 - y0) || u0 < 0 || v0 < 0 || u1 > tex.w as i64 || v1 > tex.h as i64 {
            return false;
        }
        if ca < cb && lt.color != Color32::TRANSPARENT {
            let tone = tones.of(lt.color.to_array(), tex.text);
            for y in ya..yb {
                let from = (v0 + y - y0) as usize * tex.w + (u0 + ca - x0) as usize;
                let texels = &tex.px[from..from + (cb - ca) as usize];
                for (d, t) in self.row(y, ca, cb).iter_mut().zip(texels) {
                    if t.a() != 0 {
                        *d = over(*d, tone.apply(t.to_array()));
                    }
                }
            }
        }
        true
    }

    fn triangle(&mut self, tex: &Texture, tones: &mut Tones, v: [&Vertex; 3]) {
        // Positions in 1/256 pixel.
        let p = v.map(|v| ((v.pos.x * self.scale * 256.0).round() as i64, (v.pos.y * self.scale * 256.0).round() as i64));
        let area = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[1].1 - p[0].1) * (p[2].0 - p[0].0);
        let (v, p, area) = match area {
            0 => return,
            a if a < 0 => ([v[0], v[2], v[1]], [p[0], p[2], p[1]], -a),
            a => (v, p, a),
        };
        let low = |f: fn(&(i64, i64)) -> i64| p.iter().map(f).min().unwrap_or(0) >> 8;
        let high = |f: fn(&(i64, i64)) -> i64| (p.iter().map(f).max().unwrap_or(0) >> 8) + 1;
        let (x0, x1) = (low(|p| p.0).max(self.clip.x0), high(|p| p.0).min(self.clip.x1));
        let (y0, y1) = (low(|p| p.1).max(self.clip.y0), high(|p| p.1).min(self.clip.y1));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // One function per edge, positive inside: its step per pixel right and down, and its value
        // at the first pixel's center. Top-left rule: a pixel on a shared edge belongs to one
        // triangle.
        let edges = [0, 1, 2].map(|i| {
            let (a, b) = (p[(i + 1) % 3], p[(i + 2) % 3]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let start = dx * ((y0 << 8) + 128 - a.1) - dy * ((x0 << 8) + 128 - a.0);
            let bias = if dy < 0 || (dy == 0 && dx > 0) { 0 } else { -1 };
            Edge { right: -dy * 256, down: dx * 256, start, bias, inv: if dy == 0 { 0.0 } else { 1.0 / (dy * -256) as f64 } }
        });
        let inv = 1.0 / area as f32;
        let one_color = v[0].color == v[1].color && v[1].color == v[2].color;
        let one_texel = v[0].uv == v[1].uv && v[1].uv == v[2].uv;
        let color = v[0].color.to_array();
        let texel = tex.at(v[0].uv.x, v[0].uv.y);
        let flat = pack([0, 1, 2, 3].map(|i| mul(color[i], texel[i])));
        if one_color && one_texel && flat == 0 {
            return;
        }
        let tone = tones.of(if one_texel { [255; 4] } else { color }, tex.text);
        let colors = [0, 1, 2, 3].map(|i| if one_color { Slope::default() } else { Slope::new(p, area, v.map(|v| mul(v.color.to_array()[i], texel[i]))) });
        for y in y0..y1 {
            let dy = y - y0;
            // The pixels of this row inside all three edges: from `a` up to `b`.
            let (mut a, mut b) = (x0, x1);
            for e in &edges {
                let at = e.start + e.down * dy + e.bias;
                if e.right > 0 {
                    if at < 0 {
                        a = a.max(x0 + e.crossing(at));
                    }
                } else if at < 0 {
                    b = a;
                } else if e.right < 0 {
                    b = b.min(x0 + e.crossing(at));
                }
            }
            if a >= b {
                continue;
            }
            let row = self.row(y, a, b);
            if one_color && one_texel {
                fill(row, flat);
                continue;
            }
            if one_texel {
                shade(row, colors.map(|c| c.at(a, y)), colors.map(|c| c.right as i32));
                continue;
            }
            for (i, d) in row.iter_mut().enumerate() {
                let dx = a - x0 + i as i64;
                let k = edges.each_ref().map(|e| (e.start + e.down * dy + e.right * dx) as f32 * inv);
                let mix = |f: fn(&Vertex) -> f32| f(v[0]) * k[0] + f(v[1]) * k[1] + f(v[2]) * k[2];
                let t = tex.at(mix(|v| v.uv.x), mix(|v| v.uv.y));
                if t[3] == 0 {
                    continue;
                }
                *d = over(
                    *d,
                    if one_color {
                        tone.apply(t)
                    } else {
                        let c = [mix(|v| v.color.r() as f32), mix(|v| v.color.g() as f32), mix(|v| v.color.b() as f32), mix(|v| v.color.a() as f32)].map(|x| (x + 0.5) as u8);
                        pack([0, 1, 2, 3].map(|i| mul(c[i], t[i])))
                    },
                );
            }
        }
    }
}

/// One side of a triangle as a function that is positive inside.
struct Edge {
    /// Its change per pixel.
    right: i64,
    down: i64,
    start: i64,
    /// Who owns the pixels exactly on it.
    bias: i64,
    /// One over `right`.
    inv: f64,
}

impl Edge {
    /// How many pixels right of one with the value `at` the sign changes: the first pixel inside,
    /// or the first one no longer inside. Dividing whole numbers in every row would cost more than
    /// all the painting, so this multiplies and corrects the last digit.
    #[inline]
    fn crossing(&self, at: i64) -> i64 {
        let n = (-at as f64 * self.inv) as i64;
        let inside = |n: i64| at + self.right * n >= 0;
        let before = self.right < 0;
        if inside(n) != before {
            // At or past the change: it may be this one or the one before.
            if inside(n - 1) != before { n - 1 } else { n }
        } else {
            n + 1
        }
    }
}

/// One color channel across a triangle, in 1/65536. It counts from the triangle's first corner, so
/// a pixel's color doesn't depend on which part of the window is painted.
#[derive(Clone, Copy, Default)]
struct Slope {
    x: i64,
    y: i64,
    start: i64,
    right: i64,
    down: i64,
}

impl Slope {
    /// `c` is the channel at the corners `p`, `area` twice the triangle's size.
    fn new(p: [(i64, i64); 3], area: i64, c: [u8; 3]) -> Slope {
        let [(x0, y0), (x1, y1), (x2, y2)] = p;
        let (d1, d2) = ((c[1] as i64 - c[0] as i64) as f64, (c[2] as i64 - c[0] as i64) as f64);
        // Positions are in 1/256 pixel: one pixel is 256 of them.
        let one = 65536.0 * 256.0 / area as f64;
        let right = (d1 * (y2 - y0) as f64 - d2 * (y1 - y0) as f64) * one;
        let down = (d2 * (x1 - x0) as f64 - d1 * (x2 - x0) as f64) * one;
        let (x, y) = (x0 >> 8, y0 >> 8);
        let (fx, fy) = ((128 - (x0 & 255)) as f64 / 256.0, (128 - (y0 & 255)) as f64 / 256.0);
        Slope { x, y, start: (c[0] as f64 * 65536.0 + 32768.0 + right * fx + down * fy) as i64, right: right as i64, down: down as i64 }
    }

    /// At a pixel's center.
    #[inline]
    fn at(&self, x: i64, y: i64) -> i32 {
        (self.start + self.right * (x - self.x) + self.down * (y - self.y)) as i32
    }
}

/// A row of a soft edge or a shadow: `c` is its first color, `step` the change per pixel.
#[inline]
fn shade(row: &mut [u32], c: [i32; 4], step: [i32; 4]) {
    for (i, d) in row.iter_mut().enumerate() {
        let k = |n: usize| (c[n].wrapping_add(step[n].wrapping_mul(i as i32)) >> 16).clamp(0, 255) as u32;
        let a = k(3);
        *d = over(*d, a << 24 | k(0).min(a) << 16 | k(1).min(a) << 8 | k(2).min(a));
    }
}

#[inline]
fn fill(row: &mut [u32], c: u32) {
    if c == 0 {
        return;
    }
    if c >> 24 == 255 {
        row.fill(c);
    } else {
        row.iter_mut().for_each(|d| *d = over(*d, c));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::Mesh;
    use egui::{pos2, Rect};

    fn raster() -> Raster {
        let mut r = Raster::default();
        r.textures.insert(TextureId::default(), Texture { w: 1, h: 1, text: true, px: vec![Color32::WHITE] });
        r
    }

    fn paint(mesh: Mesh, scale: f32) -> Vec<u32> {
        let mut buf = vec![0; 16 * 16];
        let item = (Rect::from_min_max(pos2(0.0, 0.0), pos2(16.0, 12.0)), Item::Mesh(mesh));
        raster().paint(&mut buf, 16, Area { x0: 0, y0: 0, x1: 16, y1: 16 }, scale, 0xFF00_0000, &[item]);
        buf
    }

    #[test]
    fn a_half_transparent_square_covers_each_pixel_once() {
        // Two triangles share a diagonal: a pixel painted twice would be too bright.
        let mut m = Mesh::default();
        m.add_colored_rect(Rect::from_min_max(pos2(1.0, 1.0), pos2(5.0, 4.0)), Color32::from_rgba_premultiplied(100, 0, 0, 128));
        let buf = paint(m, 2.0);
        for y in 0..16 {
            for x in 0..16 {
                let want = if (2..10).contains(&x) && (2..8).contains(&y) { 0xFF64_0000 } else { 0xFF00_0000 };
                assert_eq!(buf[y * 16 + x], want, "{x},{y}");
            }
        }
    }

    #[test]
    fn clips_to_the_clip_rect_and_the_buffer() {
        let mut m = Mesh::default();
        m.add_colored_rect(Rect::from_min_max(pos2(-50.0, -50.0), pos2(50.0, 50.0)), Color32::WHITE);
        let buf = paint(m, 1.0);
        assert!(buf[..12 * 16].iter().all(|p| *p == 0xFFFF_FFFF));
        assert!(buf[12 * 16..].iter().all(|p| *p == 0xFF00_0000));
    }

    #[test]
    fn repainting_clipped_boxes_matches_compositing_each_pixel() {
        let scale = 1.5;
        let area = Area { x0: 3, y0: 4, x1: 29, y1: 26 };
        let win = Rect::from_min_max(pos2(0.0, 0.0), pos2(22.0, 20.0));
        let clip = Rect::from_min_max(pos2(6.0, 2.0), pos2(21.0, 13.0));
        let band = Rect::from_min_max(pos2(0.0, 8.0), pos2(22.0, 12.0));
        let row = win.shrink(2.0);
        let paint_box = |clip, shape| (clip, Item::Box(Box::new(&shape, scale).unwrap()));
        let items = [
            paint_box(win, RectShape::filled(win, 0, Color32::from_rgb(17, 31, 53))),
            paint_box(clip, RectShape::filled(win, 0, Color32::RED)),
            paint_box(win, RectShape::filled(row, 4, Color32::from_white_alpha(97))),
            paint_box(clip, RectShape::stroke(row, 4, egui::Stroke::new(1.0, Color32::from_black_alpha(151)), StrokeKind::Inside)),
            paint_box(band, RectShape::new(row, 4, Color32::from_black_alpha(61), egui::Stroke::new(1.0, Color32::WHITE), StrokeKind::Inside)),
            paint_box(win, RectShape::filled(row, 3, Color32::TRANSPARENT)),
            paint_box(win, RectShape::filled(win.translate(egui::vec2(0.0, 20.0)), 3, Color32::WHITE)),
        ];
        let mut buf = [0x7654_3210; 32 * 32];
        for layers in [&items[..], &items[1..]] {
            raster().paint(&mut buf, 32, area, scale, 0, layers);
            for y in 0..32 {
                for x in 0..32 {
                    let mut want = 0x7654_3210;
                    if (area.x0..area.x1).contains(&x) && (area.y0..area.y1).contains(&y) {
                        want = 0;
                        for (clip, item) in layers {
                            let Item::Box(b) = item else { unreachable!() };
                            let clip = Clip::new(*clip, scale);
                            if (clip.x0..clip.x1).contains(&(x as i64)) && (clip.y0..clip.y1).contains(&(y as i64)) {
                                want = over(want, b.at(x as i64, y as i64));
                            }
                        }
                    }
                    assert_eq!(buf[y * 32 + x], want, "{x},{y}");
                }
            }
        }
    }

    #[test]
    fn nearly_covering_fill_keeps_its_fractional_edge_over_the_background() {
        let win = Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 8.0));
        let under = Box::new(&RectShape::filled(win, 0, Color32::RED), 1.0).unwrap();
        let mut top = Box::new(&RectShape::filled(win, 0, Color32::WHITE), 1.0).unwrap();
        top.outer[0] = 0.008;
        let mut buf = [0; 64];
        let items = [(win, Item::Box(under)), (win, Item::Box(top))];
        raster().paint(&mut buf, 8, Area { x0: 0, y0: 0, x1: 8, y1: 8 }, 1.0, 0, &items);
        for row in buf.chunks_exact(8) {
            assert_eq!(row[0], 0xFDFD_FDFD);
            assert_eq!(row[1..], [0xFFFF_FFFF; 7]);
        }
    }

    /// Full ink stays full and none stays none, and light text gets less help than dark text.
    #[test]
    fn tone_follows_the_text_color() {
        let white = Tone::new([255; 4], true).inked.map(|p| p >> 24);
        let black = Tone::new([0, 0, 0, 255], true).inked.map(|p| p >> 24);
        for ink in [white, black] {
            assert_eq!((ink[0], ink[255]), (0, 255));
            assert!(ink.windows(2).all(|w| w[0] <= w[1]));
        }
        // Computed with Windows Terminal's shader.
        assert_eq!((white[128], black[128]), (178, 118));
        assert_eq!(Tone::new([0, 0, 0, 255], true).apply([10, 200, 30, 255]), 0xFF00_0000, "black multiplies a colored texel to black");
    }

    #[test]
    fn over_matches_the_formula() {
        for (d, s) in [(0xFF80_4020, 0x8040_2010), (0x0000_0000, 0x80FF_0000 & 0x8080_8080), (0xFFFF_FFFF, 0x0100_0001), (0xFFFF_FFFF, 0xFE01_0203)] {
            let got = over(d, s);
            for shift in [0, 8, 16, 24] {
                let (a, b) = (((d >> shift) & 255) as f32, ((s >> shift) & 255) as f32);
                let want = b + a * (255 - (s >> 24)) as f32 / 255.0;
                assert!(((got >> shift) & 255).abs_diff(want.round() as u32) <= 1, "{d:08x} {s:08x} {got:08x}");
            }
        }
    }
}

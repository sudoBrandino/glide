//! The title bar, which Glide draws itself so the sidebar and the page reach the top edge. The
//! window around it says where the pointer is and does what the buttons say; Windows keeps its own
//! behavior for them (snap layouts, double-click, the system menu).

use super::theme::Palette;
use super::widgets::ease;
use egui::{pos2, vec2, Color32, Context, Id, LayerId, Order, Painter, Pos2, Rect, Stroke, StrokeKind};

/// The strip at the top that moves the window. Pages keep it free.
pub const HEIGHT: f32 = 34.0;
const BUTTON: egui::Vec2 = vec2(46.0, 32.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Debug, Default)]
pub struct Caption {
    pub parts: Vec<Part>,
    pub maximized: bool,
    /// The window has the keyboard.
    pub active: bool,
    pub hover: Option<Part>,
    pub down: Option<Part>,
}

impl Caption {
    /// How much of the strip the buttons take.
    pub fn width(&self) -> f32 {
        BUTTON.x * self.parts.len() as f32
    }

    fn rect(&self, width: f32, i: usize) -> Rect {
        let right = width - BUTTON.x * (self.parts.len() - 1 - i) as f32;
        Rect::from_min_max(pos2(right - BUTTON.x, 0.0), pos2(right, BUTTON.y))
    }

    /// The button at `p` of a window `width` points wide.
    pub fn at(&self, p: Pos2, width: f32) -> Option<Part> {
        (0..self.parts.len()).find(|&i| self.rect(width, i).contains(p)).map(|i| self.parts[i])
    }

    pub fn show(&self, ctx: &Context) {
        let c = Palette::of(ctx);
        let width = ctx.content_rect().width();
        // Above a sheet's shade: they work while one is open.
        let p = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::NULL.with("caption")));
        self.draw(&p, &c, width, |part| ease(ctx, Id::NULL.with(("caption", part)), self.hover == Some(part)));
    }

    /// The buttons at the right end of a strip `width` points wide. `hover`: how much a button shows
    /// that the pointer is on it, 0 to 1.
    pub fn draw(&self, p: &Painter, c: &Palette, width: f32, hover: impl Fn(Part) -> f32) {
        let ppp = p.pixels_per_point();
        for (i, &part) in self.parts.iter().enumerate() {
            let r = self.rect(width, i);
            let hover = hover(part);
            let red = Color32::from_rgb(0xC4, 0x2B, 0x1C);
            let (fill, over) = match part {
                _ if c.contrast => (c.accent, c.on_accent),
                Part::Close => (red, Color32::WHITE),
                _ => (c.text.gamma_multiply(0.09), c.text),
            };
            let pressed = self.down == Some(part) && self.hover == Some(part);
            p.rect_filled(r, 0.0, fill.gamma_multiply(hover * if pressed { 0.7 } else { 1.0 }));
            let ink = if self.active { c.text } else { c.faint }.lerp_to_gamma(over, hover);
            // One pixel lines, on the pixels.
            let px = 1.0 / ppp;
            let line = Stroke::new((ppp.round() * px).max(px), ink);
            let m = pos2((r.center().x / px).round() * px, (r.center().y / px).round() * px);
            match part {
                Part::Minimize => {
                    p.hline(m.x - 5.0..=m.x + 5.0, m.y, line);
                }
                Part::Maximize if self.maximized => {
                    p.rect_stroke(Rect::from_min_size(m + vec2(-5.0, -3.0), vec2(8.0, 8.0)), 1.5, line, StrokeKind::Inside);
                    p.line(vec![m + vec2(-2.5, -5.0), m + vec2(3.5, -5.0), m + vec2(4.6, -3.9), m + vec2(4.6, 2.5)], line);
                }
                Part::Maximize => {
                    p.rect_stroke(Rect::from_center_size(m, vec2(10.0, 10.0)), 1.5, line, StrokeKind::Inside);
                }
                Part::Close => {
                    let line = Stroke::new(line.width * 1.1, ink);
                    p.line_segment([m + vec2(-4.8, -4.8), m + vec2(4.8, 4.8)], line);
                    p.line_segment([m + vec2(4.8, -4.8), m + vec2(-4.8, 4.8)], line);
                }
            }
        }
    }
}

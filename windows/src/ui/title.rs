//! A window's title bar as a picture of its own, for desktops that give windows none (GNOME). It
//! moves nothing by itself: `linux::frame` puts it above a window and does what its buttons say.

use super::caption::Caption;
use super::surface::{Input, Surface};
use super::theme::{Palette, Type};
use super::widgets::line;
use egui::{pos2, Rect, Stroke};

/// Draws it. One for as long as the window is there: it holds the fonts.
pub struct Title {
    surface: Surface,
    palette: Palette,
}

impl Title {
    pub fn new(palette: Palette) -> Title {
        Title { surface: Surface::new(palette), palette }
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.surface.set_palette(palette);
        self.palette = palette;
    }

    /// `(w, h)` pixels, `0x..RRGGBB`.
    pub fn draw(&mut self, text: &str, buttons: &Caption, (w, h): (u32, u32), scale: f32) -> &[u32] {
        let c = self.palette;
        let input = Input { width: w as usize, height: h as usize, scale, focused: buttons.active, events: Vec::new() };
        self.surface.frame(input, |ui| {
            let p = ui.painter();
            let size = egui::vec2(w as f32, h as f32) / scale;
            p.rect_filled(Rect::from_min_size(egui::Pos2::ZERO, size), 0.0, c.surface);
            p.hline(0.0..=size.x, size.y - 0.5, Stroke::new(1.0, c.border));
            let taken = buttons.width() + 12.0;
            let g = line(p, text, Type::Label, if buttons.active { c.text } else { c.faint }, (size.x - 2.0 * taken).max(size.x - taken - 24.0).max(1.0));
            // In the middle of the window, unless the buttons are there.
            let x = ((size.x - g.size().x) / 2.0).min(size.x - taken - g.size().x).max(12.0);
            p.galley(pos2(x, (size.y - g.size().y) / 2.0), g, c.text);
            buttons.draw(p, &c, size.x, |part| f32::from(buttons.hover == Some(part)));
        });
        self.surface.pixels()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::caption::Part;
    use crate::ui::theme::DARK;

    /// A computer's name can be long, and the window narrow: the buttons stay visible.
    #[test]
    fn a_long_name_gives_way_to_the_buttons() {
        let buttons = Caption { parts: vec![Part::Minimize, Part::Maximize, Part::Close], active: true, ..Default::default() };
        let mut t = Title::new(DARK);
        let (w, h) = (320, 34);
        let long = t.draw(&"Studio ".repeat(40), &buttons, (w, h), 1.0).to_vec();
        let none = t.draw("", &buttons, (w, h), 1.0).to_vec();
        assert_eq!(long.len(), (w * h) as usize);
        let from = (w as f32 - buttons.width()) as usize;
        for y in 0..h as usize {
            let row = y * w as usize + from..(y + 1) * w as usize;
            assert_eq!(long[row.clone()], none[row], "row {y}");
        }
        assert_ne!(long, none);
    }
}

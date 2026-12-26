//! What there is to say about updates (`update::shown`), drawn over the computers and in Settings.

use super::icons;
use super::theme::{Palette, Type, H_CONTROL, R_CARD};
use super::widgets::{self as w, Button, Kind};
use crate::update::shown::{Do, Shown};
use egui::accesskit::{Live, Role};
use egui::{pos2, vec2, Align2, Id, Pos2, Rect, Stroke, StrokeKind, Ui, WidgetInfo};

/// Draws it from `at` down, `width` wide. Returns how high it was, and what was chosen. `aside`: the
/// window has something else to do first, so no button here is the blue one.
pub fn show(ui: &mut Ui, key: Id, at: Pos2, width: f32, s: &Shown, aside: bool) -> (f32, Option<Do>) {
    let c = Palette::of(ui.ctx());
    let mut chosen = None;
    let shown: Vec<(Do, Button)> = s.buttons.iter().enumerate().map(|(i, (what, label))| {
        let first = i == 0 && !matches!(what, Do::Cancel | Do::Look | Do::Site);
        (*what, Button::new(label, if first && !aside { Kind::Primary } else if i == 0 || !aside { Kind::Secondary } else { Kind::Quiet }))
    }).collect();
    let widths: Vec<f32> = shown.iter().map(|(_, b)| b.width(ui.painter())).collect();
    let all: f32 = widths.iter().sum::<f32>() + 8.0 * widths.len().saturating_sub(1) as f32;
    let cross = if s.close.is_some() { 36.0 } else { 0.0 };
    let text_at = at.x + 32.0;
    // Next to the text where that leaves it enough room, else below.
    let beside = width - 32.0 - cross - all - 16.0 >= 260.0;
    let room = width - 32.0 - cross - if beside && all > 0.0 { all + 16.0 } else { 0.0 };

    let mid = pos2(at.x + 11.0, at.y + 11.0);
    if s.busy.is_some() {
        w::spinner(ui, mid, 7.0, c.muted);
    } else {
        icons::INFO.draw(ui.painter(), mid, 19.0, if c.contrast { c.text } else if s.problem { c.warning } else { c.muted });
    }
    let mut y = at.y + 1.0;
    let head = w::paragraph(ui, key.with("title"), pos2(text_at, y), &s.title, Type::Strong, c.text, room);
    ui.ctx().accesskit_node_builder(key.with("title"), |n| n.set_live(Live::Polite));
    y += head;
    if !s.text.is_empty() {
        y += 3.0;
        y += w::paragraph(ui, key.with("text"), pos2(text_at, y), &s.text, Type::Caption, c.muted, room);
    }
    if let Some(Some(done)) = s.busy {
        y += 8.0;
        let bar = Rect::from_min_size(pos2(text_at, y), vec2(room, 4.0));
        ui.painter().rect_filled(bar, 2.0, c.border);
        ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(room * done.clamp(0.0, 1.0), 4.0)), 2.0, c.accent_ink);
        let r = ui.interact(bar, key.with("bar"), egui::Sense::hover());
        r.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, format!("{} %", (done * 100.0) as u32)));
        y += 4.0;
    }
    let mut x = if beside { at.x + width - cross - all } else { text_at };
    let top = if beside {
        at.y + ((y - at.y - H_CONTROL) / 2.0).max(0.0)
    } else {
        y + 10.0
    };
    if !shown.is_empty() {
        y = y.max(top + H_CONTROL);
    }
    for ((what, b), bw) in shown.into_iter().zip(&widths) {
        if b.show(ui, key.with(("button", what_name(what))), Rect::from_min_size(pos2(x, top), vec2(*bw, H_CONTROL))).clicked() {
            chosen = Some(what);
        }
        x += bw + 8.0;
    }
    if let Some(what) = s.close {
        let r = Rect::from_center_size(pos2(at.x + width - 12.0, at.y + 11.0), vec2(28.0, 28.0));
        if w::icon_button(ui, key.with("close"), r, Some(icons::CLOSE), "Close", true, false).clicked() {
            chosen = Some(what);
        }
    }
    (y - at.y, chosen)
}

/// So that a button keeps its place for the keyboard when the ones beside it change.
fn what_name(d: Do) -> &'static str {
    match d {
        Do::Daily(true) => "yes",
        Do::Daily(false) => "no",
        Do::FromViewers(_) => "viewers",
        Do::Look => "look",
        Do::Install => "install",
        Do::Now => "now",
        Do::Cancel => "cancel",
        Do::Dismiss => "dismiss",
        Do::Later => "later",
        Do::Whatsnew => "new",
        Do::Site => "site",
    }
}

const IN: f32 = 16.0;

/// As a box of its own.
pub fn banner(ui: &mut Ui, key: Id, at: Pos2, width: f32, s: &Shown) -> (f32, Option<Do>) {
    let c = Palette::of(ui.ctx());
    let under = ui.painter().add(egui::Shape::Noop);
    let (h, chosen) = show(ui, key, at + vec2(IN, IN), width - 2.0 * IN, s, true);
    let r = Rect::from_min_size(at, vec2(width, h + 2.0 * IN));
    ui.painter().set(under, egui::epaint::RectShape::new(r, R_CARD, c.surface, Stroke::new(1.0, c.border), StrokeKind::Outside));
    (r.height(), chosen)
}

/// The changes of a new version, as a list. Returns how high it was.
pub fn notes(ui: &mut Ui, key: Id, at: Pos2, width: f32, title: &str, all: &[String]) -> f32 {
    let c = Palette::of(ui.ctx());
    w::text(ui.painter(), pos2(at.x, at.y + 9.0), Align2::LEFT_CENTER, title, Type::Strong, c.text);
    let mut y = at.y + 24.0;
    for (i, n) in all.iter().enumerate() {
        w::text(ui.painter(), pos2(at.x + 6.0, y + 9.0), Align2::CENTER_CENTER, "•", Type::Body, c.muted);
        y += w::paragraph(ui, key.with(("note", i)), pos2(at.x + 18.0, y), n, Type::Body, c.text, width - 18.0) + 6.0;
    }
    y - at.y
}

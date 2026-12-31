//! Glide's controls. Each one looks the same in every window, says what it is to a screen reader,
//! and shows the keyboard focus only while the keyboard is used.

use super::bidi;
use super::icons::{self, Icon};
use super::surface::{keyboard_used, motion};
use super::theme::{Palette, Type, DISPLAY, FAST, H_CONTROL, R_CONTROL, R_SHEET};
use egui::accesskit::Role;
use egui::text::{ByteIndex, LayoutJob, LayoutSection, TextFormat, TextWrapping};
use egui::scroll_area::ScrollBarVisibility;
use egui::{pos2, vec2, Align2, Area, Color32, Context, CursorIcon, FontFamily, Frame, Galley, Id, Key, Modifiers, Order, Painter, Pos2, Rect, Response, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2, WidgetInfo};
use std::sync::Arc;

/// How far `on` has got, from 0 to 1, moving there quickly (at once when Windows' animations are
/// off).
pub fn ease(ctx: &Context, id: Id, on: bool) -> f32 {
    ctx.animate_bool_with_time_and_easing(id, on, if motion(ctx) { FAST } else { 0.0 }, |t| 1.0 - (1.0 - t).powi(3))
}

fn job(text: &str, t: Type, color: Color32) -> LayoutJob {
    let font = t.font();
    let display = matches!(&font.family, FontFamily::Name(n) if **n == *DISPLAY);
    let size = font.size;
    let format = TextFormat { extra_letter_spacing: if display { -0.02 * size } else { 0.0 }, font_id: font, color, ..Default::default() };
    let text = bidi::visual(text);
    // Right-to-left words are sections of their own: egui shapes each piece of a section that has
    // one font in one direction. `LayoutJob::append` would join them again.
    let mut job = LayoutJob::default();
    let mut add = |part: &str, space: f32| {
        let start = job.text.len();
        job.text.push_str(part);
        let range = ByteIndex(start)..ByteIndex(job.text.len());
        job.sections.push(LayoutSection { leading_space: space, ..LayoutSection::new(range, format.clone()) });
    };
    let mut spaced = false;
    for part in bidi::parts(&text) {
        if part.starts_with(bidi::is_turned_digit) {
            add(&part.chars().rev().collect::<String>(), if spaced { 0.07 * size } else { 0.0 });
            spaced = false;
            continue;
        }
        if !display {
            add(part, 0.0);
            continue;
        }
        // The display font's space is narrow for letters set this tight: as much more as on the site.
        for word in part.split_inclusive(' ') {
            add(word, if spaced { 0.07 * size } else { 0.0 });
            spaced = word.ends_with(' ');
        }
    }
    if job.sections.is_empty() {
        job.append("", 0.0, format);
    }
    job
}

/// One line, cut with "…" at `width`.
pub fn line(p: &Painter, text: &str, t: Type, color: Color32, width: f32) -> Arc<Galley> {
    let mut j = job(text, t, color);
    j.wrap = TextWrapping { max_width: width.max(1.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    p.layout_job(j)
}

/// Draws one line at `at` and returns where it is.
pub fn text(p: &Painter, at: Pos2, anchor: Align2, text: &str, t: Type, color: Color32) -> Rect {
    text_in(p, at, anchor, text, t, color, f32::INFINITY)
}

pub fn text_in(p: &Painter, at: Pos2, anchor: Align2, text: &str, t: Type, color: Color32, width: f32) -> Rect {
    let g = line(p, text, t, color, width);
    let r = anchor.anchor_size(at, g.size());
    p.galley(r.min, g, color);
    r
}

fn wrapped(text: &str, t: Type, color: Color32, width: f32) -> LayoutJob {
    let mut j = job(text, t, color);
    j.wrap.max_width = width;
    let font = t.font();
    let high = if matches!(&font.family, FontFamily::Name(n) if **n == *DISPLAY) { 1.35 } else { 1.5 };
    // Every part: one without it would sit higher in the line than the others.
    for s in &mut j.sections {
        s.format.line_height = Some((font.size * high).round());
    }
    j
}

/// Text that breaks at `width` and ends with "…" after `rows` rows, to be drawn by the caller.
pub fn wrapped_rows(p: &Painter, text: &str, t: Type, color: Color32, width: f32, rows: usize) -> Arc<Galley> {
    let mut job = wrapped(text, t, color, width);
    job.wrap.max_rows = rows;
    p.layout_job(job)
}

/// Text that breaks at `width`, for a screen reader too. Returns its height.
pub fn paragraph(ui: &Ui, id: Id, at: Pos2, text: &str, t: Type, color: Color32, width: f32) -> f32 {
    let g = ui.painter().layout_job(wrapped(text, t, color, width));
    let r = Rect::from_min_size(at, g.size());
    ui.painter().galley(at, g, color);
    ui.interact(r, id, Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    r.height()
}

/// One line that stands on its own, for a screen reader too.
#[allow(clippy::too_many_arguments)]
pub fn words(ui: &Ui, id: Id, at: Pos2, anchor: Align2, s: &str, t: Type, color: Color32, width: f32) -> Rect {
    let r = text_in(ui.painter(), at, anchor, s, t, color, width);
    ui.interact(r, id, Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, s));
    r
}

/// What a screen reader says for a control instead of what is seen on it: "Reset" of what?
pub fn spoken(ui: &Ui, id: Id, name: impl Into<String>) {
    ui.ctx().accesskit_node_builder(id, |n| n.set_label(name.into()));
}

/// The smaller line beside a control, which a screen reader says after its name.
pub fn described(ui: &Ui, id: Id, about: &str) {
    if !about.is_empty() {
        ui.ctx().accesskit_node_builder(id, |n| n.set_description(about));
    }
}

/// A title, which screen readers can jump to.
pub fn heading(ui: &Ui, id: Id, at: Pos2, anchor: Align2, s: &str, t: Type) -> Rect {
    let c = Palette::of(ui.ctx());
    let r = text(ui.painter(), at, anchor, s, t, if t == Type::Group { c.muted } else { c.text });
    ui.interact(r, id, Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Heading, true, s));
    r
}

/// The outline of what the keyboard is on.
pub fn focus_ring(ui: &Ui, r: &Response, rect: Rect, radius: f32) {
    if r.has_focus() && keyboard_used(ui.ctx()) {
        let c = Palette::of(ui.ctx());
        ui.painter().rect_stroke(rect.expand(2.0), radius + 2.0, Stroke::new(2.0, if c.contrast { c.text } else { c.accent_ink }), StrokeKind::Outside);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// The one thing to do here.
    Primary,
    Secondary,
    /// No box until the pointer is on it.
    Quiet,
    /// Something that can't be undone.
    Danger,
}

pub struct Button<'a> {
    pub label: &'a str,
    pub kind: Kind,
    pub icon: Option<Icon>,
    pub enabled: bool,
}

impl<'a> Button<'a> {
    pub fn new(label: &'a str, kind: Kind) -> Button<'a> {
        Button { label, kind, icon: None, enabled: true }
    }
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }

    pub fn width(&self, p: &Painter) -> f32 {
        let text = line(p, self.label, Type::Label, Color32::WHITE, f32::INFINITY).size().x;
        (text + 32.0 + if self.icon.is_some() { 20.0 } else { 0.0 }).ceil()
    }

    pub fn show(self, ui: &Ui, id: Id, rect: Rect) -> Response {
        let c = Palette::of(ui.ctx());
        let r = ui.interact(rect, id, if self.enabled { Sense::click() } else { Sense::hover() });
        let (label, enabled) = (self.label, self.enabled);
        r.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
        let hover = ease(ui.ctx(), id.with("hover"), enabled && r.hovered());
        let down = enabled && r.is_pointer_button_down_on();
        let (rest, over, press, ink, line_color) = match self.kind {
            Kind::Primary => (c.accent, c.accent_hover, c.accent_press, c.on_accent, Color32::TRANSPARENT),
            Kind::Secondary => (c.surface, c.subtle, c.elevated, c.text, c.border_strong),
            Kind::Quiet => (c.subtle.gamma_multiply(0.0), c.subtle, c.elevated, c.text, Color32::TRANSPARENT),
            Kind::Danger => {
                let red = if c.contrast { c.accent } else { Color32::from_rgb(0xDC, 0x26, 0x26) };
                (red, red.lerp_to_gamma(Color32::WHITE, 0.10), red.lerp_to_gamma(Color32::BLACK, 0.12), c.on_accent, Color32::TRANSPARENT)
            }
        };
        let fill = if down { press } else { rest.lerp_to_gamma(over, hover) };
        let mut line_color = line_color;
        if c.contrast {
            line_color = if hover > 0.0 { c.accent } else { c.text };
        }
        let fade = |x: Color32| if enabled { x } else { x.gamma_multiply(0.42) };
        let p = ui.painter();
        p.rect(rect, R_CONTROL, fade(fill), Stroke::new(1.0, fade(line_color)), StrokeKind::Inside);
        if self.kind == Kind::Primary && enabled && !c.contrast {
            // The light along the upper edge.
            p.rect_stroke(rect, R_CONTROL, Stroke::new(1.0, Color32::from_white_alpha(if down { 8 } else { 26 })), StrokeKind::Inside);
        }
        let ink = if c.contrast && !enabled { c.faint } else { fade(ink) };
        let g = line(p, label, Type::Label, ink, rect.width() - 16.0);
        let lead = if self.icon.is_some() { 20.0 } else { 0.0 };
        let x = rect.center().x - (g.size().x + lead) / 2.0;
        if let Some(i) = self.icon {
            i.draw(p, pos2(x + 7.0, rect.center().y), 16.0, ink);
        }
        p.galley(pos2(x + lead, rect.center().y - g.size().y / 2.0), g, ink);
        focus_ring(ui, &r, rect, R_CONTROL);
        r.on_hover_cursor(CursorIcon::Default)
    }
}

/// A square button with an icon, named by its tooltip.
pub fn icon_button(ui: &Ui, id: Id, rect: Rect, icon: Option<Icon>, name: &str, enabled: bool, on: bool) -> Response {
    let c = Palette::of(ui.ctx());
    let r = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    r.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
    let hover = ease(ui.ctx(), id.with("hover"), enabled && r.hovered());
    let fill = if r.is_pointer_button_down_on() || on { c.elevated } else { c.elevated.gamma_multiply(0.75 * hover) };
    ui.painter().rect_filled(rect, R_CONTROL, fill);
    if c.contrast && (hover > 0.0 || on) {
        ui.painter().rect_stroke(rect, R_CONTROL, Stroke::new(1.0, c.accent), StrokeKind::Inside);
    }
    let ink = if enabled { c.muted.lerp_to_gamma(c.text, hover) } else { c.faint.gamma_multiply(0.6) };
    match icon {
        Some(i) => i.draw(ui.painter(), rect.center(), 18.0, ink),
        None => icons::dots(ui.painter(), rect.center(), ink),
    }
    focus_ring(ui, &r, rect, R_CONTROL);
    tooltip(ui, &r, name);
    r
}

/// `text` below what the pointer rests on.
pub fn tooltip(ui: &Ui, r: &Response, text: &str) {
    let resting = r.hovered() && !r.is_pointer_button_down_on() && ui.input(|i| i.pointer.time_since_last_movement() > 0.45 && i.pointer.time_since_last_click() > 0.6);
    if r.hovered() && !resting {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(480));
    }
    if ease(ui.ctx(), r.id.with("tip"), resting) <= 0.0 {
        return;
    }
    let c = Palette::of(ui.ctx());
    let ctx = ui.ctx();
    let p = ctx.layer_painter(egui::LayerId::new(Order::Tooltip, r.id.with("tip")));
    let g = line(&p, text, Type::Caption, c.text, 320.0);
    let size = g.size() + vec2(20.0, 12.0);
    let win = ctx.content_rect().shrink(6.0);
    let mut at = pos2(r.rect.center().x - size.x / 2.0, r.rect.bottom() + 6.0);
    if at.y + size.y > win.bottom() {
        at.y = r.rect.top() - 6.0 - size.y;
    }
    at.x = at.x.min(win.right() - size.x).max(win.left());
    let rect = Rect::from_min_size(at, size);
    float(&p, rect, 6.0, &c, 0.6);
    p.galley(rect.min + vec2(10.0, 6.0), g, c.text);
}

/// The shadow, box and edge of something above the window.
pub fn float(p: &Painter, r: Rect, radius: f32, c: &Palette, depth: f32) {
    if !c.contrast {
        let a = if c.dark { 150.0 } else { 46.0 };
        p.add(egui::Shadow { offset: [0, (10.0 * depth) as i8], blur: (34.0 * depth) as u8, spread: 0, color: Color32::from_black_alpha((a * depth.sqrt()) as u8) }.as_shape(r, radius));
    }
    let fill = if c.dark && !c.contrast { c.surface.lerp_to_gamma(c.subtle, 0.55) } else { c.surface };
    p.rect(r, radius, fill, Stroke::new(1.0, if c.dark { c.border_strong } else { c.border }), StrokeKind::Outside);
}

/// A text field.
pub struct Field<'a> {
    pub value: &'a mut String,
    pub hint: &'a str,
    /// What it is, for a screen reader.
    pub name: &'a str,
    pub limit: usize,
    pub icon: Option<Icon>,
    pub error: bool,
    /// Room kept free at the right, for a button in the field.
    pub trailing: f32,
}

impl Field<'_> {
    pub fn show(self, ui: &mut Ui, id: Id, rect: Rect) -> Response {
        let c = Palette::of(ui.ctx());
        let box_ = ui.interact(rect, id.with("box"), Sense::hover());
        let hover = ease(ui.ctx(), id.with("hover"), box_.contains_pointer());
        ui.painter().rect_filled(rect, R_CONTROL, if c.contrast { c.surface } else { c.surface.lerp_to_gamma(c.subtle, 0.5 * hover) });
        let lead = if self.icon.is_some() { 34.0 } else { 12.0 };
        let inner = Rect::from_min_max(rect.min + vec2(lead, 1.0), rect.max - vec2(12.0 + self.trailing, 1.0));
        let rtl = bidi::has_rtl(self.value);
        if rtl {
            arrows_follow_the_eye(ui.ctx(), id, self.value);
        }
        // The text box places its text by its own rules; what is written from right to left gets
        // its cursor and selection from us (`Rtl`).
        let under = ui.painter().add(egui::Shape::Noop);
        let mut layout = |ui: &Ui, s: &dyn egui::TextBuffer, _: f32| {
            let mut j = job(s.as_str(), Type::Body, c.text);
            j.wrap.max_width = f32::INFINITY;
            let g = ui.painter().layout_job(j);
            if s.as_str().contains(|c| bidi::is_rtl(c) || bidi::is_turned_digit(c)) { one_glyph_each(ui.painter(), g, s.as_str()) } else { g }
        };
        let mut edit = ui.new_child(UiBuilder::new().id_salt(id).max_rect(inner));
        if rtl {
            let v = edit.visuals_mut();
            v.selection.bg_fill = Color32::TRANSPARENT;
            v.text_cursor.stroke = Stroke::NONE;
        }
        let out = TextEdit::singleline(self.value)
            .id(id)
            .font(Type::Body.font())
            .text_color(c.text)
            .char_limit(self.limit)
            .margin(egui::Margin::ZERO)
            .min_size(inner.size())
            .desired_width(inner.width())
            .align(Align2::LEFT_CENTER)
            .frame(Frame::NONE)
            .layouter(&mut layout)
            .show(&mut edit);
        let e = out.response.response.clone();
        if e.has_focus() {
            // Escape is for whoever shows the field, which decides whether to leave it.
            ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, escape: true, tab: false }));
        }
        if rtl {
            Rtl::new(self.value, &out).show(ui, &e, &c, under);
        }
        field_menu(ui, &e, self.value, out.cursor_range);
        e.widget_info(|| WidgetInfo::text_edit(true, self.value.as_str(), self.value.as_str(), self.name));
        ui.ctx().accesskit_node_builder(id, |n| {
            n.set_label(self.name);
            n.set_placeholder(self.hint);
        });
        let p = ui.painter();
        if self.value.is_empty() {
            // Ours, since egui's is cut without "…".
            text_in(p, inner.left_center(), Align2::LEFT_CENTER, self.hint, Type::Body, c.faint, inner.width());
        }
        let focus = ease(ui.ctx(), id.with("focus"), e.has_focus());
        if let Some(i) = self.icon {
            i.draw(p, pos2(rect.left() + 18.0, rect.center().y), 16.0, c.faint.lerp_to_gamma(c.text, focus));
        }
        let edge = if self.error { c.danger } else { c.border.lerp_to_gamma(c.border_strong, hover).lerp_to_gamma(c.accent_ink, focus) };
        p.rect_stroke(rect, R_CONTROL, Stroke::new(1.0 + 0.5 * focus, edge), StrokeKind::Inside);
        if focus > 0.0 && !c.contrast {
            p.rect_stroke(rect, R_CONTROL, Stroke::new(3.0, edge.gamma_multiply(0.22 * focus)), StrokeKind::Outside);
        }
        let (name, hint) = (self.name, self.hint);
        ui.ctx().accesskit_node_builder(id, |n| {
            n.set_label(name);
            n.set_placeholder(hint);
        });
        e
    }
}

/// A text field of several lines.
pub fn text_box(ui: &mut Ui, id: Id, rect: Rect, name: &str, value: &mut String, error: bool) -> Response {
    let c = Palette::of(ui.ctx());
    let hover = ease(ui.ctx(), id.with("hover"), ui.rect_contains_pointer(rect));
    ui.painter().rect_filled(rect, R_CONTROL, if c.contrast { c.surface } else { c.surface.lerp_to_gamma(c.subtle, 0.5 * hover) });
    let inner = rect.shrink2(vec2(12.0, 8.0));
    let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(inner));
    child.shrink_clip_rect(rect.shrink(2.0));
    let out = ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink(false)
        .show(&mut child, |ui| {
            TextEdit::multiline(value).id(id).font(Type::Mono.font()).text_color(c.text).char_limit(16 * 1024).margin(egui::Margin::ZERO).desired_width(inner.width()).desired_rows(1).min_size(inner.size() - vec2(0.0, 2.0)).frame(Frame::NONE).show(ui)
        })
        .inner;
    let e = out.response.response.clone();
    if e.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, escape: true, tab: false }));
    }
    field_menu(ui, &e, value, out.cursor_range);
    ui.ctx().accesskit_node_builder(id, |n| n.set_label(name));
    let focus = ease(ui.ctx(), id.with("focus"), e.has_focus());
    let edge = if error { c.danger } else { c.border.lerp_to_gamma(c.border_strong, hover).lerp_to_gamma(c.accent_ink, focus) };
    ui.painter().rect_stroke(rect, R_CONTROL, Stroke::new(1.0 + 0.5 * focus, edge), StrokeKind::Inside);
    if focus > 0.0 && !c.contrast {
        ui.painter().rect_stroke(rect, R_CONTROL, Stroke::new(3.0, edge.gamma_multiply(0.22 * focus)), StrokeKind::Outside);
    }
    e
}

/// A few choices side by side, one of which holds. Returns the one chosen now.
pub fn segments(ui: &Ui, id: Id, rect: Rect, name: &str, all: &[&str], at: usize) -> Option<usize> {
    let c = Palette::of(ui.ctx());
    let p = ui.painter();
    // A groove, and what holds raised in it. Only a contrast theme needs lines around them.
    let edge = |x: Color32| Stroke::new(if c.contrast { 1.0 } else { 0.0 }, x);
    p.rect(rect, R_CONTROL + 1.0, if c.contrast { c.surface } else if c.dark { c.bg } else { c.elevated }, edge(c.border), StrokeKind::Inside);
    let w = (rect.width() - 6.0) / all.len() as f32;
    let place = |i: f32| Rect::from_min_size(pos2(rect.left() + 3.0 + w * i, rect.top() + 3.0), vec2(w, rect.height() - 6.0));
    // The mark slides to what was chosen.
    let to = ui.ctx().animate_value_with_time(id.with("at"), at as f32, if motion(ui.ctx()) { FAST } else { 0.0 });
    if !c.contrast {
        p.add(egui::Shadow { offset: [0, 1], blur: 3, spread: 0, color: Color32::from_black_alpha(if c.dark { 110 } else { 44 }) }.as_shape(place(to), R_CONTROL - 2.0));
    }
    p.rect(place(to), R_CONTROL - 2.0, if c.contrast { c.accent } else if c.dark { c.elevated.lerp_to_gamma(c.border_strong, 0.4) } else { c.surface }, edge(c.accent), StrokeKind::Inside);
    ui.ctx().accesskit_node_builder(id, |n| {
        n.set_role(Role::RadioGroup);
        n.set_label(name);
    });
    let mut chosen = None;
    for (i, label) in all.iter().enumerate() {
        let r = place(i as f32);
        let me = id.with(i);
        // The group is one stop for Tab; the arrow keys move in it.
        let resp = ui.interact(r, me, if i == at { Sense::click() } else { Sense::CLICK });
        resp.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, i == at, format!("{name}: {label}")));
        let hover = ease(ui.ctx(), me.with("hover"), resp.hovered() && i != at);
        if hover > 0.0 {
            p.rect_filled(r.shrink(1.0), R_CONTROL - 3.0, if c.dark { c.elevated } else { c.surface }.gamma_multiply(0.5 * hover));
        }
        let on = 1.0 - (to - i as f32).abs().min(1.0);
        let ink = c.muted.lerp_to_gamma(c.text, hover.max(on));
        text_in(p, r.center(), Align2::CENTER_CENTER, label, if i == at { Type::Label } else { Type::Body }, if c.contrast && i == at { c.on_accent } else { ink }, w - 8.0);
        focus_ring(ui, &resp, r, R_CONTROL - 2.0);
        if resp.clicked() && i != at {
            chosen = Some(i);
        }
        if i == at && resp.has_focus() {
            ui.memory_mut(|m| m.set_focus_lock_filter(me, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() }));
            let step = |k| ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
            if (step(Key::ArrowRight) || step(Key::ArrowDown)) && i + 1 < all.len() {
                chosen = Some(i + 1);
            }
            if (step(Key::ArrowLeft) || step(Key::ArrowUp)) && i > 0 {
                chosen = Some(i - 1);
            }
        }
    }
    if let Some(i) = chosen {
        ui.memory_mut(|m| m.request_focus(id.with(i)));
    }
    chosen
}

/// How high [`paragraph`] will be.
pub fn wrapped_height(ui: &Ui, text: &str, t: Type, width: f32) -> f32 {
    ui.painter().layout_job(wrapped(text, t, Color32::WHITE, width)).size().y
}

/// An on/off switch with its name and what it does. Returns whether it changed, and its height.
pub fn switch(ui: &Ui, id: Id, at: Pos2, width: f32, name: &str, about: &str, on: &mut bool, enabled: bool) -> (bool, f32) {
    let c = Palette::of(ui.ctx());
    let ink = |x: Color32| if enabled { x } else { x.gamma_multiply(0.45) };
    let p = ui.painter();
    let mut h = 20.0;
    text_in(p, pos2(at.x, at.y + 10.0), Align2::LEFT_CENTER, name, Type::Body, ink(c.text), width - 56.0);
    if !about.is_empty() {
        let mut j = job(about, Type::Caption, ink(c.muted));
        j.wrap.max_width = width - 56.0;
        for s in &mut j.sections {
            s.format.line_height = Some(18.0);
        }
        let g = p.layout_job(j);
        h += g.size().y;
        p.galley(pos2(at.x, at.y + 20.0), g, c.muted);
    }
    let area = Rect::from_min_size(at, vec2(width, h));
    let r = ui.interact(area, id, if enabled { Sense::click() } else { Sense::hover() });
    let changed = r.clicked();
    if changed {
        *on = !*on;
    }
    let state = *on;
    r.widget_info(|| WidgetInfo::selected(Role::Switch, enabled, state, name));
    described(ui, id, about);
    let t = ease(ui.ctx(), id.with("on"), state);
    let track = Rect::from_min_size(pos2(at.x + width - 38.0, at.y), vec2(38.0, 22.0));
    let off = if c.contrast { c.surface } else { c.elevated.lerp_to_gamma(c.border_strong, if r.hovered() { 0.6 } else { 0.35 }) };
    p.rect(track, 11.0, ink(off.lerp_to_gamma(c.accent, t)), Stroke::new(1.0, if c.contrast { c.text } else { ink(c.border_strong).lerp_to_gamma(Color32::TRANSPARENT, t) }), StrokeKind::Inside);
    let knob = if c.contrast && !state { c.text } else { c.on_accent };
    icons::dot(p, pos2(track.left() + 11.0 + 16.0 * t, track.center().y), 7.5, ink(knob));
    focus_ring(ui, &r, track, 11.0);
    (changed, h)
}

/// The part of a sheet below what scrolls: its buttons and the space around them.
const FOOT: f32 = 16.0 + H_CONTROL + 24.0;

/// A box in the middle of the window, which has to be answered first. `add` draws its content below
/// each other in a space `width` wide and returns how high it was, with what the caller wants to
/// know. In a window too low for it the content scrolls; the `buttons` always stay in sight.
pub fn sheet<'b, R>(ctx: &Context, id: Id, width: f32, name: &str, add: impl FnOnce(&mut Ui, Rect) -> (f32, R), buttons: impl FnOnce(&R) -> Vec<(Id, Button<'b>)>) -> (R, Vec<Response>) {
    const PAD: f32 = 24.0;
    let c = Palette::of(ctx);
    let win = ctx.content_rect();
    let opened = ease(ctx, id.with("open"), true);
    // Its height is known once it has been drawn: the first frame only measures.
    let known: Option<f32> = ctx.data(|d| d.get_temp(id));
    let width = width.min(win.width() - 32.0);
    let most = win.height() - 16.0;
    let h = known.unwrap_or(200.0).min(most);
    let top = ((win.height() - h) * 0.42).max(8.0).round();
    let rect = Rect::from_min_size(pos2(((win.width() - width) / 2.0).round(), top + (1.0 - opened) * 8.0), vec2(width, h));
    let area = Area::new(id).order(Order::Foreground).fixed_pos(win.min).constrain(false).movable(false);
    let layer = area.layer();
    ctx.memory_mut(|m| m.set_modal_layer(layer));
    area.show(ctx, |ui| {
        ui.set_clip_rect(win);
        ui.multiply_opacity(if known.is_some() { opened } else { 0.0 });
        // Nothing below it reacts to the pointer. Tab passes it by.
        ui.interact(win, id.with("shade"), Sense::CLICK | Sense::DRAG);
        ui.painter().rect_filled(win, 0.0, Color32::from_black_alpha(if c.dark { 150 } else { 82 }));
        float(ui.painter(), rect, R_SHEET, &c, 1.0);
        // One that is higher than the window scrolls. One that fits never does, also not while its
        // height changes; the bar begins where the corner ends.
        let scrolls = known.is_some_and(|k| k > most);
        let view = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - FOOT));
        let mut child = ui.new_child(UiBuilder::new().id_salt("sheet").max_rect(view));
        child.shrink_clip_rect(if scrolls { view } else { rect.expand(1.0) });
        let bar = Rect::from_min_max(view.min + vec2(2.0, R_SHEET), view.max - vec2(2.0, 4.0));
        let mut scroll = ScrollArea::vertical().id_salt("sheet").auto_shrink(false).scroll_bar_rect(bar);
        if !scrolls {
            scroll = scroll.vertical_scroll_offset(0.0).scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden);
        }
        let (used, rest, buttons) = scroll
            .show(&mut child, |ui| {
                let inner = Rect::from_min_size(ui.cursor().min + Vec2::splat(PAD), vec2(width - 2.0 * PAD, win.height()));
                let (used, rest) = add(ui, inner);
                let buttons = buttons(&rest);
                let used = PAD + used + 8.0;
                ui.allocate_rect(Rect::from_min_size(inner.min - Vec2::splat(PAD), vec2(width, used)), Sense::hover());
                // What the keyboard moves to comes into view. The buttons are.
                let now = ctx.memory(|m| m.focused());
                if scrolls && now.is_some() && now != ctx.data(|d| d.get_temp::<Option<Id>>(id.with("at"))).flatten() {
                    if let Some(r) = now.filter(|n| buttons.iter().all(|b| b.0 != *n)).and_then(|f| ctx.read_response(f)) {
                        ui.scroll_to_rect(r.rect.expand(20.0), None);
                    }
                }
                if known.is_some() {
                    ctx.data_mut(|d| d.insert_temp(id.with("at"), now));
                }
                (used + FOOT, rest, buttons)
            })
            .inner;
        if scrolls {
            ui.painter().hline(rect.x_range(), view.bottom(), Stroke::new(1.0, c.border));
        }
        let buttons = sheet_buttons(ui, rect.right_bottom() - vec2(PAD, 24.0 + H_CONTROL), buttons);
        ctx.accesskit_node_builder(id.with("shade"), |n| {
            n.set_role(Role::Dialog);
            n.set_label(name);
            n.set_modal();
        });
        ctx.data_mut(|d| d.insert_temp(id, used));
        if known != Some(used) {
            ctx.request_repaint();
        }
        (rest, buttons)
    })
    .inner
}

/// Forget a closed sheet, so the next one opens like new.
pub fn sheet_closed(ctx: &Context, id: Id) {
    ctx.data_mut(|d| d.remove::<f32>(id));
    ctx.animate_bool_with_time(id.with("open"), false, 0.0);
}

/// Buttons at the right end of a sheet, the last one first. Returns their responses in order.
pub fn sheet_buttons(ui: &Ui, right_top: Pos2, buttons: Vec<(Id, Button)>) -> Vec<Response> {
    let mut x = right_top.x;
    let places: Vec<Rect> = buttons
        .iter()
        .rev()
        .map(|(_, b)| {
            let w = b.width(ui.painter()).max(84.0);
            let r = Rect::from_min_size(pos2(x - w, right_top.y), vec2(w, H_CONTROL));
            x -= w + 8.0;
            r
        })
        .collect();
    let n = places.len();
    buttons.into_iter().enumerate().map(|(i, (id, b))| b.show(ui, id, places[n - 1 - i])).collect()
}

/// A question or a message in a [`sheet`].
pub struct Ask<A> {
    pub title: String,
    pub text: String,
    pub button: String,
    pub danger: bool,
    /// None: there is only something to read.
    pub then: Option<A>,
}

impl<A> Ask<A> {
    /// Whether it was answered (then don't show it again), and `then` if the answer was yes.
    pub fn show(&mut self, ctx: &Context, me: Id) -> (bool, Option<A>) {
        let text = |ui: &mut Ui, r: Rect| {
            let c = Palette::of(ctx);
            heading(ui, me.with("title"), pos2(r.left(), r.top() + 11.0), Align2::LEFT_CENTER, &self.title, Type::Heading);
            (34.0 + paragraph(ui, me.with("text"), pos2(r.left(), r.top() + 34.0), &self.text, Type::Body, c.muted, r.width()), ())
        };
        let ((), b) = sheet(ctx, me, 420.0, &self.title, text, |_| {
            let mut buttons = Vec::new();
            if self.then.is_some() {
                buttons.push((me.with("no"), Button::new("Cancel", Kind::Secondary)));
            }
            buttons.push((me.with("yes"), Button::new(&self.button, if self.danger { Kind::Danger } else { Kind::Primary })));
            buttons
        });
        if ctx.memory(|m| m.focused()).is_none_or(|f| !b.iter().any(|b| b.id == f)) {
            b[0].request_focus();
        }
        let chosen = b.last().is_some_and(|b| b.clicked());
        let mut close = chosen || b[0].clicked();
        close |= ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        if close {
            sheet_closed(ctx, me);
        }
        (close, if chosen { self.then.take() } else { None })
    }
}

/// The height of a place in the sidebar.
pub const NAV: f32 = 38.0;
/// Where a window's title stands, beside the name above the places.
pub const TITLE: f32 = 52.0;

/// The ground of the places at a window's left.
pub fn sidebar(ui: &Ui, r: Rect) {
    let c = Palette::of(ui.ctx());
    let p = ui.painter();
    p.rect_filled(r, 0.0, if c.contrast { c.bg } else if c.dark { c.surface.lerp_to_gamma(c.bg, 0.45) } else { c.subtle.lerp_to_gamma(c.bg, 0.35) });
    p.vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, c.border.gamma_multiply(if c.contrast { 1.0 } else { 0.8 })));
}

/// A place in the sidebar, named in the first line of `at`.
pub fn nav(ui: &Ui, me: Id, at: Rect, name: &str, icon: Icon, here: bool) -> Response {
    let c = Palette::of(ui.ctx());
    let r = ui.interact(at, me, Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, here, name));
    let hover = ease(ui.ctx(), me.with("hover"), r.hovered());
    let p = ui.painter();
    let rest = if here { c.elevated } else { c.elevated.gamma_multiply(0.6 * hover) };
    p.rect(at, R_CONTROL, rest, Stroke::new(if c.contrast && (here || hover > 0.0) { 1.0 } else { 0.0 }, c.accent), StrokeKind::Inside);
    let ink = if here { c.text } else { c.muted.lerp_to_gamma(c.text, hover) };
    let mid = at.top() + NAV / 2.0;
    icon.draw(p, pos2(at.left() + 20.0, mid), 19.0, ink);
    // Only the icon where the bar is narrow.
    if at.width() > 80.0 {
        text_in(p, pos2(at.left() + 40.0, mid), Align2::LEFT_CENTER, name, if here { Type::Label } else { Type::Body }, ink, at.width() - 48.0);
    }
    focus_ring(ui, &r, at, R_CONTROL);
    r
}

/// One line of a menu.
pub struct MenuItem<A> {
    pub icon: Icon,
    pub label: &'static str,
    pub keys: &'static str,
    pub danger: bool,
    /// Starts a new part of the menu.
    pub apart: bool,
    /// What it does, below its name.
    pub about: &'static str,
    pub action: A,
}

pub enum MenuResult<A> {
    Open,
    Closed,
    Chosen(A),
}

/// A menu at `at` (its upper left corner, or its right one if it wouldn't fit). Arrow keys, Enter,
/// Escape and the items' first letters work. Call it every frame until it isn't `Open`. `name`: whose
/// it is, for a screen reader.
pub fn menu<A: Clone>(ctx: &Context, id: Id, name: &str, at: Rect, items: &[MenuItem<A>]) -> MenuResult<A> {
    let row = |i: &MenuItem<A>| if i.about.is_empty() { 34.0 } else { 50.0 };
    let c = Palette::of(ctx);
    let win = ctx.content_rect().shrink(8.0);
    let probe = ctx.layer_painter(egui::LayerId::new(Order::Foreground, id));
    let text_w = |s: &str, t| line(&probe, s, t, c.text, f32::INFINITY).size().x;
    let w = items.iter().map(|i| (62.0 + text_w(i.label, Type::Body) + if i.keys.is_empty() { 0.0 } else { 28.0 + text_w(i.keys, Type::Caption) }).max(62.0 + text_w(i.about, Type::Caption))).fold(172.0, f32::max).ceil();
    let h = 12.0 + items.iter().map(|i| row(i) + if i.apart { 9.0 } else { 0.0 }).sum::<f32>();
    let mut p = pos2(at.right() - w, at.bottom() + 4.0);
    if at.width() < 4.0 {
        p.x = at.left();
    }
    if p.y + h > win.bottom() {
        p.y = (at.top() - 4.0 - h).max(win.top());
    }
    p.x = p.x.min(win.right() - w).max(win.left());
    let rect = Rect::from_min_size(p.round(), vec2(w, h));

    // The keys belong to the menu.
    let pressed = |k: Key| ctx.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, k)) as i32;
    let step = pressed(Key::ArrowDown) + pressed(Key::Tab) - pressed(Key::ArrowUp) - ctx.input_mut(|i| i.count_and_consume_key(Modifiers::SHIFT, Key::Tab)) as i32;
    let (home, end) = (pressed(Key::Home) > 0, pressed(Key::End) > 0);
    let enter = pressed(Key::Enter) + pressed(Key::Space) > 0;
    let escape = pressed(Key::Escape) + ctx.input_mut(|i| i.count_and_consume_key(Modifiers::ALT, Key::F10)) as i32 > 0;
    let letter = ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Text(t) => t.chars().next().map(|c| c.to_ascii_lowercase()),
            _ => None,
        })
    });
    let n = items.len() as i32;
    let mut at_item: i32 = ctx.data(|d| d.get_temp(id)).unwrap_or(if keyboard_used(ctx) { 0 } else { -1 });
    if step != 0 {
        at_item = if at_item < 0 && step < 0 { n - 1 } else { (at_item + step).rem_euclid(n) };
    }
    if home {
        at_item = 0;
    }
    if end {
        at_item = n - 1;
    }
    let mut result = if escape { MenuResult::Closed } else { MenuResult::Open };
    if let Some(l) = letter {
        if let Some(i) = items.iter().find(|i| i.label.starts_with(l.to_ascii_uppercase())) {
            result = MenuResult::Chosen(i.action.clone());
        }
    }
    if enter && at_item >= 0 {
        result = MenuResult::Chosen(items[at_item as usize].action.clone());
    }

    let shown = ease(ctx, id.with("open"), true);
    let area = Area::new(id).order(Order::Foreground).fixed_pos(ctx.content_rect().min).constrain(false).movable(false);
    let layer = area.layer();
    ctx.memory_mut(|m| m.set_modal_layer(layer));
    area.show(ctx, |ui| {
        ui.set_clip_rect(ctx.content_rect());
        ui.multiply_opacity(shown);
        let out = ui.interact(ctx.content_rect(), id.with("outside"), Sense::click_and_drag());
        if out.clicked() || out.secondary_clicked() || out.drag_started() {
            result = MenuResult::Closed;
        }
        ctx.accesskit_node_builder(id.with("outside"), |n| {
            n.set_role(Role::Menu);
            n.set_label(name);
        });
        let rect = rect.translate(vec2(0.0, (1.0 - shown) * -4.0));
        float(ui.painter(), rect, 10.0, &c, 0.7);
        let mut y = rect.top() + 6.0;
        for (i, item) in items.iter().enumerate() {
            if item.apart {
                ui.painter().hline(rect.left() + 1.0..=rect.right() - 1.0, y + 4.0, Stroke::new(1.0, c.border));
                y += 9.0;
            }
            let r = Rect::from_min_size(pos2(rect.left() + 6.0, y), vec2(w - 12.0, row(item)));
            y += r.height();
            let resp = ui.interact(r, id.with(i), Sense::click());
            resp.widget_info(|| WidgetInfo::labeled(Role::MenuItem, true, item.label));
            described(ui, id.with(i), item.about);
            if resp.hovered() && ctx.input(|i| i.pointer.delta() != Vec2::ZERO) {
                at_item = i as i32;
            }
            let here = at_item == i as i32;
            if here && !resp.has_focus() {
                resp.request_focus();
            }
            let danger = item.danger && !c.contrast;
            let ink = if here && c.contrast { c.on_accent } else if danger { c.danger } else { c.text };
            if here {
                ui.painter().rect_filled(r, 6.0, if c.contrast { c.accent } else if danger { c.danger.gamma_multiply(0.14) } else { c.elevated });
            }
            let mid = r.top() + 17.0;
            item.icon.draw(ui.painter(), pos2(r.left() + 18.0, mid), 16.0, if here || danger { ink } else { c.muted });
            text(ui.painter(), pos2(r.left() + 36.0, mid), Align2::LEFT_CENTER, item.label, Type::Body, ink);
            text(ui.painter(), pos2(r.left() + 36.0, mid + 17.0), Align2::LEFT_CENTER, item.about, Type::Caption, if here && c.contrast { c.on_accent } else { c.muted });
            text(ui.painter(), pos2(r.right() - 10.0, mid), Align2::RIGHT_CENTER, item.keys, Type::Caption, if here && c.contrast { c.on_accent } else { c.faint });
            if resp.clicked() {
                result = MenuResult::Chosen(item.action.clone());
            }
        }
    });
    if matches!(result, MenuResult::Open) {
        ctx.data_mut(|d| d.insert_temp(id, at_item));
    } else {
        ctx.data_mut(|d| d.remove::<i32>(id));
        ctx.animate_bool_with_time(id.with("open"), false, 0.0);
        ctx.request_repaint();
    }
    result
}

/// What the right-click menu of a text field does; the window sends it back as the event.
#[derive(Clone, Copy, PartialEq)]
enum Edit {
    Cut,
    Copy,
    Paste,
    All,
}

/// Whether a text field's menu is open: it has the keyboard then.
pub fn field_menu_open(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<(Id, Rect)>(Id::NULL.with("field-menu"))).is_some()
}

/// What is typed next replaces what the field holds.
pub fn select_all(ctx: &Context, field: Id, text: &str) {
    let mut s = egui::TextEdit::load_state(ctx, field).unwrap_or_default();
    s.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()))));
    egui::TextEdit::store_state(ctx, field, s);
}

fn field_menu(ui: &mut Ui, e: &Response, value: &str, range: Option<egui::text::CCursorRange>) {
    let me = Id::NULL.with("field-menu");
    let ctx = ui.ctx().clone();
    if e.secondary_clicked() {
        e.request_focus();
        let at = e.interact_pointer_pos().unwrap_or(e.rect.center());
        ctx.data_mut(|d| {
            d.insert_temp(me, (e.id, Rect::from_min_size(at, Vec2::ZERO)));
            d.insert_temp(me.with("range"), range);
        });
    }
    let Some((id, at)) = ctx.data(|d| d.get_temp::<(Id, Rect)>(me)) else { return };
    if id != e.id {
        return;
    }
    let range = ctx.data(|d| d.get_temp::<Option<egui::text::CCursorRange>>(me.with("range"))).flatten();
    let item = |icon, label, keys, action| MenuItem { icon, label, keys, danger: false, apart: false, about: "", action };
    let mut items = Vec::new();
    if range.is_some_and(|r| !r.is_empty()) {
        items.push(item(icons::CUT, "Cut", "Ctrl+X", Edit::Cut));
        items.push(item(icons::COPY, "Copy", "Ctrl+C", Edit::Copy));
    }
    items.push(item(icons::PASTE, "Paste", "Ctrl+V", Edit::Paste));
    if !value.is_empty() {
        items.push(item(icons::SELECT, "Select all", "Ctrl+A", Edit::All));
    }
    let result = menu(&ctx, me, "Edit text", at, &items);
    if matches!(result, MenuResult::Open) {
        return;
    }
    ctx.data_mut(|d| d.remove::<(Id, Rect)>(me));
    e.request_focus();
    let mut state = TextEdit::load_state(&ctx, e.id).unwrap_or_default();
    state.cursor.set_char_range(range);
    if let MenuResult::Chosen(a) = result {
        match a {
            Edit::Cut => ctx.send_viewport_cmd(egui::ViewportCommand::RequestCut),
            Edit::Copy => ctx.send_viewport_cmd(egui::ViewportCommand::RequestCopy),
            Edit::Paste => ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste),
            Edit::All => state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(value.chars().count())))),
        }
    }
    TextEdit::store_state(&ctx, e.id, state);
}

/// In right-to-left text the next character is at the left.
fn arrows_follow_the_eye(ctx: &Context, id: Id, value: &str) {
    if ctx.memory(|m| m.focused()) != Some(id) {
        return;
    }
    let Some(at) = TextEdit::load_state(ctx, id).and_then(|s| s.cursor.char_range()).map(|r| r.primary.index.0) else { return };
    let rtl = |i: usize| value.chars().nth(i).is_some_and(bidi::is_rtl);
    ctx.input_mut(|i| {
        for e in &mut i.events {
            if let egui::Event::Key { key, pressed: true, .. } = e {
                match key {
                    Key::ArrowLeft if rtl(at) || (at > 0 && rtl(at - 1) && value.chars().count() == at) => *key = Key::ArrowRight,
                    Key::ArrowRight if at > 0 && rtl(at - 1) => *key = Key::ArrowLeft,
                    _ => {}
                }
            }
        }
    });
}

/// `g`, the layout of `value`, with exactly one glyph entry for each character: egui counts them to
/// move the cursor, but gives a right-to-left word or an Arabic number some too many. The picture stays as it is.
fn one_glyph_each(p: &Painter, g: Arc<Galley>, value: &str) -> Arc<Galley> {
    let mut g = (*g).clone();
    let Some(placed) = g.rows.first_mut() else { return Arc::new(g) };
    let row = Arc::make_mut(&mut placed.row);
    let mut old = std::mem::take(&mut row.glyphs).into_iter();
    let text = bidi::visual(value);
    for part in bidi::parts(&text) {
        let count = p.layout_job(job(part, Type::Body, Color32::WHITE)).rows.first().map_or(0, |r| r.glyphs.len());
        let mut glyphs: Vec<_> = old.by_ref().take(count).collect();
        if part.starts_with(bidi::is_turned_digit) && !glyphs.is_empty() {
            let any = glyphs[0];
            glyphs.retain(|g| g.advance_width > 0.0);
            glyphs.resize(part.chars().count(), any);
        }
        if !bidi::has_rtl(part) || glyphs.is_empty() {
            row.glyphs.extend(glyphs);
            continue;
        }
        // The last letter is drawn first. Some letters share a glyph, which has the first one's
        // name; marks have no width.
        let chars: Vec<char> = part.chars().collect();
        let any = glyphs[0];
        glyphs.retain(|g| g.advance_width > 0.0);
        let mut left = chars.len();
        for (n, g) in glyphs.iter().enumerate() {
            let first = if n + 1 == glyphs.len() { 0 } else { chars[..left].iter().rposition(|&c| c == g.chr).unwrap_or(left.saturating_sub(1)) };
            let width = g.advance_width / (left - first).max(1) as f32;
            for i in 0..left - first {
                let mut one = *g;
                one.pos.x += width * i as f32;
                one.advance_width = width;
                row.glyphs.push(one);
            }
            left = first;
        }
        row.glyphs.extend(std::iter::repeat_n(any, left));
    }
    Arc::new(g)
}

/// Where each character of a text with right-to-left words is, in the order they are typed.
struct Rtl {
    /// Left and right edge, and whether it is written from right to left.
    cells: Vec<(f32, f32, bool)>,
    y: egui::Rangef,
    clip: Rect,
    range: Option<(usize, usize)>,
}

impl Rtl {
    fn new(value: &str, out: &egui::text_edit::TextEditOutput) -> Rtl {
        let order = bidi::order(value);
        debug_assert_eq!(out.galley.rows.first().map_or(0, |r| r.glyphs.len()), order.len());
        let mut cells = vec![(out.galley_pos.x, out.galley_pos.x, false); order.len()];
        if let Some(row) = out.galley.rows.first() {
            for (g, (i, rtl)) in row.glyphs.iter().zip(order) {
                let x = out.galley_pos.x + row.pos.x + g.pos.x;
                cells[i] = (x, x + g.advance_width, rtl);
            }
        }
        let end = cells.len();
        let range = out.cursor_range.map(|r| (r.secondary.index.0.min(end), r.primary.index.0.min(end)));
        Rtl { cells, y: out.galley.rect.translate(out.galley_pos.to_vec2()).y_range(), clip: out.text_clip_rect, range }
    }

    /// The cursor's place before character `i`.
    fn caret(&self, i: usize) -> f32 {
        match (self.cells.get(i), i.checked_sub(1).and_then(|p| self.cells.get(p))) {
            // After what was just typed.
            (_, Some(&(l, r, rtl))) => if rtl { l } else { r },
            (Some(&(l, r, rtl)), None) => if rtl { r } else { l },
            (None, None) => self.clip.left(),
        }
    }

    fn at(&self, x: f32) -> usize {
        let mut best = (f32::INFINITY, 0);
        for i in 0..=self.cells.len() {
            let d = (self.caret(i) - x).abs();
            if d < best.0 {
                best = (d, i);
            }
        }
        best.1
    }

    fn show(self, ui: &Ui, e: &Response, c: &Palette, under: egui::layers::ShapeIdx) {
        let mut range = self.range;
        if let Some(p) = e.interact_pointer_pos().filter(|_| e.is_pointer_button_down_on()) {
            let to = self.at(p.x);
            let from = if ui.input(|i| i.pointer.primary_pressed() && !i.modifiers.shift) { to } else { range.map_or(to, |r| r.0) };
            range = Some(if e.double_clicked() || e.triple_clicked() { (0, self.cells.len()) } else { (from, to) });
            let mut state = TextEdit::load_state(ui.ctx(), e.id).unwrap_or_default();
            let cursor = egui::text::CCursor::new;
            state.cursor.set_char_range(range.map(|(a, b)| egui::text::CCursorRange::two(cursor(a), cursor(b))));
            TextEdit::store_state(ui.ctx(), e.id, state);
        }
        let Some((from, to)) = range.filter(|_| e.has_focus()) else { return };
        let p = ui.painter().with_clip_rect(self.clip.expand2(vec2(1.0, 0.0)).intersect(ui.clip_rect()));
        // What touches is one box: two would show a line between them.
        let mut boxes: Vec<(f32, f32)> = self.cells[from.min(to)..from.max(to)].iter().map(|&(l, r, _)| (l, r)).collect();
        boxes.sort_by(|a, b| a.0.total_cmp(&b.0));
        boxes.dedup_by(|b, a| {
            let touch = b.0 <= a.1 + 0.6;
            if touch {
                a.1 = a.1.max(b.1);
            }
            touch
        });
        let color = c.accent.gamma_multiply(if c.contrast { 1.0 } else { 0.4 });
        p.set(under, egui::Shape::Vec(boxes.into_iter().map(|(l, r)| egui::Shape::rect_filled(Rect::from_x_y_ranges(l..=r, self.y), 0.0, color)).collect()));
        p.vline(self.caret(to), self.y, Stroke::new(1.5, c.accent_ink));
    }
}

/// Three quarters of a circle, `turn` (0 to 1) around.
pub fn spinning(p: &Painter, at: Pos2, radius: f32, color: Color32, turn: f32) {
    const STEPS: usize = 28;
    let points = (0..=STEPS).map(|i| at + radius * Vec2::angled(std::f32::consts::TAU * (turn + 0.75 * i as f32 / STEPS as f32))).collect();
    p.circle_stroke(at, radius, Stroke::new(1.75, color.gamma_multiply(0.22)));
    p.line(points, Stroke::new(1.75, color));
}

/// Something is on its way: three quarters of a circle, turning.
pub fn spinner(ui: &Ui, at: Pos2, radius: f32, color: Color32) {
    let turning = motion(ui.ctx());
    let turn = if turning { (ui.input(|i| i.time) * 1.1).fract() as f32 } else { 0.0 };
    spinning(ui.painter(), at, radius, color, turn);
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(if turning { 0 } else { 500 }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::surface::shot::Window;
    use crate::ui::theme::DARK;
    use egui::Event;

    /// Typing, moving and deleting in a name written from right to left.
    #[test]
    fn right_to_left_names_can_be_typed() {
        let mut w = Window::new(DARK, (300.0, 60.0), 1.0);
        let id = Id::NULL.with("field");
        let mut value = String::new();
        let mut step = |events: Vec<Event>, value: &mut String| {
            w.frame(0.1, events, |ui| {
                let f = Field { value, hint: "", name: "Name", limit: 40, icon: None, error: false, trailing: 0.0 };
                f.show(ui, id, Rect::from_min_size(pos2(10.0, 10.0), vec2(280.0, 36.0))).request_focus();
            });
            w.surface.ctx.memory(|_| ());
            TextEdit::load_state(&w.surface.ctx, id).and_then(|s| s.cursor.char_range()).map(|r| r.primary.index.0)
        };
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        step(vec![], &mut value);
        for c in "Mac משרד".chars() {
            step(vec![Event::Text(c.into())], &mut value);
        }
        assert_eq!(value, "Mac משרד");
        assert_eq!(step(vec![], &mut value), Some(8));
        // To the right is back to what was typed before.
        assert_eq!(step(vec![key(Key::ArrowRight)], &mut value), Some(7));
        assert_eq!(step(vec![key(Key::ArrowLeft)], &mut value), Some(8));
        step(vec![key(Key::ArrowRight)], &mut value);
        step(vec![key(Key::Backspace)], &mut value);
        assert_eq!(value, "Mac משד");
        for _ in 0..12 {
            step(vec![Event::Text("لا".into())], &mut value);
        }
        assert_eq!(value.chars().count(), 7 + 24);
        for c in " ١٢".chars() {
            step(vec![Event::Text(c.into())], &mut value);
        }
        assert!(value.contains(" ١٢"), "{value}");
        for name in ["Mac ١٢", "مكتب ١٢", "۱۲:۳۰ Mac"] {
            w.frame(0.1, vec![], |ui| {
                let g = ui.painter().layout_job(job(name, Type::Body, Color32::WHITE));
                let g = one_glyph_each(ui.painter(), g, name);
                assert_eq!(g.rows[0].glyphs.len(), name.chars().count(), "{name}");
            });
        }
    }

    /// The characters of `text` as they are drawn, from left to right.
    fn drawn(fonts: &mut egui::epaint::text::Fonts, text: &str, t: Type) -> String {
        let g = fonts.with_pixels_per_point(1.0).layout_job(job(text, t, Color32::WHITE));
        let mut glyphs: Vec<_> = g.rows[0].glyphs.iter().filter(|g| g.advance_width > 0.0).map(|g| (g.pos.x, g.chr)).collect();
        glyphs.sort_by(|a, b| a.0.total_cmp(&b.0));
        glyphs.into_iter().map(|g| g.1).collect()
    }

    /// The words of a name are where a reader looks for them, and Latin words and numbers run from
    /// left to right, whatever fonts the system has.
    #[test]
    fn names_are_drawn_in_reading_order() {
        // No font here has the right-to-left letters, as on a computer without one.
        let mut fonts = egui::epaint::text::Fonts::new(Default::default(), super::super::fonts::definitions());
        for t in [Type::Strong, Type::Body, Type::Title] {
            for (name, seen) in [
                ("Studio Mac 12", "Studio Mac 12"),
                ("مكتب Mac (משרד 12)", "بتكم Mac (12 דרשמ)"),
                ("Mac של דנה (בית)", "Mac (תיב) הנד לש"),
                ("مكتب ١٢", "١٢ بتكم"),
                ("مكتب۱۲", "۱۲بتكم"),
                ("Mac ١٢:٣٠", "Mac ١٢:٣٠"),
            ] {
                assert_eq!(drawn(&mut fonts, name, t), seen, "{name}");
            }
        }
    }
}

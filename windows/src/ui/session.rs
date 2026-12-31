//! What Glide draws over the other computer's picture: the bar at the top edge, the card that says
//! what it is waiting for, short notes, and the numbers. Each one is a picture of its own with a
//! see-through background, which `win::render` lays over the video.
//!
//! They are dark in both of Glide's looks: what is under them is a picture, not a window.

use super::icons::{self, Icon};
use super::surface::{Input, Surface};
use super::theme::{Palette, Type, DARK, R_CARD};
use super::widgets::{line, text, text_in, wrapped_rows};
use egui::epaint::Shadow;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2};
use std::time::Duration;

/// A picture, premultiplied BGRA. `inner`: where the panel itself is in it, without its shadow
/// and what hangs from it (left, top, width, height).
#[derive(Clone)]
pub struct Picture {
    pub pixels: Vec<u32>,
    pub w: u32,
    pub h: u32,
    pub inner: [u32; 4],
}

/// The parts of the bar that can be pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    /// The name: opens the menu.
    Menu,
    Minimize,
    Fullscreen,
    Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bar {
    /// The computer's name, and its display if it has several.
    pub label: String,
    pub connected: bool,
    pub pinned: bool,
    pub fullscreen: bool,
    /// Its window never has buttons of its own, and this desktop has nowhere to minimize it to.
    pub frameless: bool,
    /// This PC's security keys work on the other computer now.
    pub keys: bool,
    /// How many of this PC's USB devices are attached to the other computer.
    pub usb: usize,
    /// This computer's microphone is on for the other one; Some(true): a program there listens.
    pub microphone: Option<bool>,
    /// Only the microphone's sign, not the whole bar.
    pub small: bool,
    pub hover: Option<Part>,
    pub down: Option<Part>,
}

const HEIGHT: f32 = 38.0;
const BUTTON: f32 = 42.0;
/// The bar's width when only the microphone's sign is left.
const SMALL: f32 = 48.0;
/// Room for the shadow, and under the bar for a button's name.
const AROUND: f32 = 26.0;
const UNDER: f32 = 46.0;
const LABEL_MOST: f32 = 460.0;

/// Names in these texts come from the other computer, up to 64 KB of anything: this is how much of
/// one is shown, in how many rows, and how large (in pixels) a picture can get at all. What is
/// larger is cut off, before there is any memory for it.
const CHARS: usize = 300;
const ROWS: usize = 4;
/// How wide the text on the card may be.
const CARD_TEXT: f32 = 400.0;
/// What stays free beside the card and a note in a very narrow window, and inside that card.
const EDGE: f32 = 4.0;
const TIGHT: f32 = 8.0;
const LINES: usize = 24;
const MOST: (usize, usize) = (8192, 4096);

/// `s` on one line and no longer than `CHARS`, without what turns the order of its neighbors
/// around. Joined emoji stay whole.
fn one_line(s: &str) -> String {
    let order = |c: char| matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    let mut out: String = s.chars().take(CHARS).filter(|&c| !order(c)).map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect();
    if s.chars().nth(CHARS).is_some() {
        out.push('…');
    }
    out
}

impl Bar {
    /// The buttons, from the left. A window has its own to minimize and close it.
    pub fn buttons(&self) -> &'static [Part] {
        if self.small {
            &[]
        } else if self.frameless {
            &[Part::Fullscreen, Part::Close]
        } else if self.fullscreen {
            &[Part::Minimize, Part::Fullscreen, Part::Close]
        } else {
            &[Part::Fullscreen]
        }
    }

    /// What is at `x` pixels from the left edge of a bar `w` pixels wide.
    pub fn part_at(&self, w: i32, x: i32, scale: f32) -> Part {
        let from_right = (w - 1 - x) as f32 / scale;
        let all = self.buttons();
        let i = (from_right.max(0.0) / BUTTON) as usize;
        if i < all.len() { all[all.len() - 1 - i] } else { Part::Menu }
    }
}

fn name(part: Part, fullscreen: bool) -> &'static str {
    match part {
        Part::Menu => "Menu",
        Part::Minimize => "Minimize",
        Part::Fullscreen if fullscreen => "Leave full screen",
        Part::Fullscreen => "Full screen",
        Part::Close => "Close",
    }
}

/// What the card says: whether Glide is at work, the headline, and the rest line by line.
#[derive(Debug, PartialEq)]
pub struct Status {
    pub busy: bool,
    pub head: String,
    pub rest: Vec<String>,
}

/// The status line `s` as a headline and explanations: "Connecting to Studio…" is what counts,
/// what went wrong before it and what else is possible comes below.
pub fn status(s: &str) -> Status {
    let all: Vec<String> = s.lines().map(str::trim).filter(|l| !l.is_empty()).take(ROWS).map(one_line).collect();
    let mut lines = all.iter().map(String::as_str);
    let first = lines.next().unwrap_or_default();
    let mut rest = Vec::new();
    let mut head = first;
    if let Some((a, b)) = first.rsplit_once(" — ") {
        if b.contains('…') {
            head = b;
            rest.push(a.to_string());
        }
    }
    if rest.is_empty() {
        if let Some((a, b)) = first.split_once(" — ") {
            head = a;
            rest.push(b.to_string());
        }
    }
    if let Some((a, b)) = head.split_once("… (") {
        rest.push(b.trim_end_matches(')').to_string());
        head = &head[..a.len() + '…'.len_utf8()];
    }
    rest.extend(lines.map(String::from));
    for r in &mut rest {
        if let Some(c) = r.chars().next().filter(|c| c.is_lowercase()) {
            r.replace_range(..c.len_utf8(), &c.to_uppercase().to_string());
        }
    }
    Status { busy: head.ends_with('…'), head: head.to_string(), rest }
}

/// The circle on the card turns this long after a new status, at this pace: waiting for hours is no
/// reason to draw for hours.
pub const SPINS: Duration = Duration::from_secs(60);
pub const SPIN_STEP: Duration = Duration::from_millis(33);

/// How far around it is after `t`, for [`Panels::spinner`]. None: it stands still.
pub fn turn(t: Duration) -> Option<f32> {
    (t < SPINS).then(|| (t.as_secs_f32() * 1.1).fract())
}

/// Draws them. One for as long as the window is there: it holds the fonts.
pub struct Panels {
    surface: Surface,
}

impl Default for Panels {
    fn default() -> Panels {
        Panels { surface: Surface::see_through(DARK) }
    }
}

impl Panels {
    /// `draw` paints at the origin and says how large everything is, and where the panel is in it.
    fn picture(&mut self, scale: f32, draw: impl Fn(&Painter, &Palette) -> (Vec2, Rect)) -> Picture {
        let mut size = (Vec2::splat(1.0), Rect::ZERO);
        let input = |w: usize, h: usize| Input { width: w, height: h, scale, focused: true, events: Vec::new() };
        // Once to measure, on a single pixel.
        self.surface.frame(input(1, 1), |ui| size = draw(ui.painter(), &DARK));
        let px = |v: f32| (v * scale).ceil().max(1.0) as usize;
        let (w, h) = (px(size.0.x).min(MOST.0), px(size.0.y).min(MOST.1));
        self.surface.frame(input(w, h), |ui| size = draw(ui.painter(), &DARK));
        let r = |v: f32| (v * scale).round().max(0.0) as u32;
        let inner = size.1;
        Picture { pixels: self.surface.pixels().to_vec(), w: w as u32, h: h as u32, inner: [r(inner.left()), r(inner.top()), r(inner.width()).min(w as u32), r(inner.height()).min(h as u32)] }
    }

    /// `most`: how wide the window is, in pixels. The name gives way, so that the buttons stay in it.
    pub fn bar(&mut self, b: &Bar, scale: f32, most: u32) -> Picture {
        // It hangs from the edge: only the lower corners are round.
        let round = CornerRadius { nw: 0, ne: 0, sw: 12, se: 12 };
        let panel = |p: &Painter, c: &Palette, r: Rect| {
            shadow(p, r, round);
            let up = Rect::from_min_max(r.min - vec2(0.0, 3.0), r.max);
            p.rect(up, round, c.surface.lerp_to_gamma(c.subtle, 0.35).gamma_multiply(0.97), Stroke::new(1.0, c.border_strong), StrokeKind::Inside);
        };
        // Red, as everywhere, once somebody listens.
        let heard = |c: &Palette| if b.microphone == Some(true) { c.danger } else { c.accent_ink };
        if b.small {
            return self.picture(scale, |p, c| {
                let r = Rect::from_min_size(pos2(AROUND, 0.0), vec2(SMALL, 30.0));
                panel(p, c, r);
                icons::MICROPHONE.draw(p, r.center(), 17.0, heard(c));
                (r.size() + vec2(2.0 * AROUND, UNDER), r)
            });
        }
        let label = one_line(&b.label);
        self.picture(scale, |p, c| {
            let marks: Vec<Icon> = b.microphone.map(|_| icons::MICROPHONE).into_iter().chain(b.keys.then_some(icons::KEY)).chain((b.usb > 0).then_some(icons::USB)).collect();
            let count = (b.usb > 1).then(|| b.usb.to_string());
            let count_w = count.as_ref().map_or(0.0, |t| line(p, t, Type::Caption, c.muted, 60.0).size().x + 4.0);
            let buttons = b.buttons();
            let beside = 16.0 + 8.0 + 9.0 + marks.len() as f32 * 21.0 + count_w + if b.pinned { 20.0 } else { 0.0 } + 6.0 + 16.0 + 12.0;
            let room = most as f32 / scale - 2.0 * AROUND - BUTTON * buttons.len() as f32 - beside;
            let g = line(p, &label, Type::Label, c.text, room.clamp(24.0, LABEL_MOST));
            let name_w = beside + g.size().x;
            let w = (name_w + BUTTON * buttons.len() as f32).ceil();
            let r = Rect::from_min_size(pos2(AROUND, 0.0), vec2(w, HEIGHT));
            panel(p, c, r);

            let split = r.left() + name_w;
            let tint = |part: Part| match (b.hover == Some(part), b.down == Some(part)) {
                (true, true) => 0.16,
                (true, false) => 0.09,
                _ => 0.0,
            };
            let over = |at: Rect, part: Part, corners: CornerRadius| {
                if tint(part) > 0.0 {
                    let fill = if part == Part::Close { Color32::from_rgb(0xC4, 0x2B, 0x1C) } else { c.text.gamma_multiply(tint(part)) };
                    p.rect_filled(at, corners, fill);
                }
            };
            let one = r.shrink2(vec2(1.0, 0.0));
            over(Rect::from_min_max(one.min, pos2(split, r.bottom() - 1.0)), Part::Menu, CornerRadius { sw: 11, ..CornerRadius::ZERO });
            let my = r.center().y;
            let mut x = r.left() + 20.0;
            icons::dot(p, pos2(x, my), 3.5, if b.connected { c.success } else { c.faint });
            x += 13.0;
            for m in marks {
                let usb = m == icons::USB;
                m.draw(p, pos2(x + 8.0, my), 16.0, if m == icons::MICROPHONE { heard(c) } else { c.accent_ink });
                x += 21.0;
                if let Some(t) = count.as_ref().filter(|_| usb) {
                    x += text(p, pos2(x - 2.0, my), Align2::LEFT_CENTER, t, Type::Caption, c.muted).width() + 4.0;
                }
            }
            p.galley(pos2(x, my - g.size().y / 2.0), g.clone(), c.text);
            x += g.size().x;
            if b.pinned {
                icons::PIN.draw(p, pos2(x + 12.0, my), 13.0, c.muted);
                x += 20.0;
            }
            icons::CHEVRON_DOWN.draw(p, pos2(x + 14.0, my), 15.0, c.muted);

            p.vline(split, r.top() + 11.0..=r.bottom() - 11.0, Stroke::new(1.0, c.border_strong));
            let mut tip = None;
            for (i, &part) in buttons.iter().enumerate() {
                let at = Rect::from_min_size(pos2(split + BUTTON * i as f32, r.top()), vec2(BUTTON, HEIGHT - 1.0));
                let last = i + 1 == buttons.len();
                over(at.intersect(one), part, CornerRadius { se: if last { 11 } else { 0 }, ..CornerRadius::ZERO });
                let icon = match part {
                    Part::Minimize => icons::MINIMIZE,
                    Part::Fullscreen if b.fullscreen => icons::SMALLER,
                    Part::Fullscreen | Part::Menu => icons::LARGER,
                    Part::Close => icons::CLOSE,
                };
                icon.draw(p, at.center(), 17.0, if b.hover == Some(part) { c.text } else { c.muted });
                if b.hover == Some(part) && b.down.is_none() {
                    tip = Some((at.center().x, name(part, b.fullscreen)));
                }
            }
            let size = vec2(w + 2.0 * AROUND, HEIGHT + UNDER);
            if let Some((x, t)) = tip {
                let g = line(p, t, Type::Caption, c.text, 200.0);
                let s = g.size() + vec2(20.0, 12.0);
                let left = (x - s.x / 2.0).clamp(2.0, size.x - s.x - 2.0);
                let at = Rect::from_min_size(pos2(left, HEIGHT + 7.0), s);
                p.rect(at, 7.0, c.elevated, Stroke::new(1.0, c.border_strong), StrokeKind::Inside);
                p.galley(at.min + vec2(10.0, 6.0), g, c.text);
            }
            (size, r)
        })
    }

    /// The card in the middle, and where in it [`Panels::spinner`] belongs if Glide is at work
    /// (its center, in pixels). `most`: how wide it may be, in pixels.
    pub fn status(&mut self, s: &str, scale: f32, most: u32) -> (Picture, Option<(u32, u32)>) {
        let s = status(s);
        let window = most as f32 / scale;
        let beside = window - 2.0 * AROUND - 118.0;
        // In a very narrow window the mark stands above the text, not beside it.
        let tight = beside < 120.0;
        let room = if tight { window - 2.0 * (EDGE + TIGHT) } else { beside.min(CARD_TEXT) };
        let mark = Pos2::ZERO + Vec2::splat(AROUND + 22.0) + if tight { Vec2::splat(TIGHT) } else { vec2(24.0, 22.0) };
        let picture = self.picture(scale, |p, c| {
            // A narrow card is taller: what to do about it stands at the end.
            let rows = if room < CARD_TEXT { ((ROWS + 2) as f32 * CARD_TEXT / room).ceil() as usize } else { ROWS };
            let head = wrapped_rows(p, &s.head, if tight { Type::Label } else { Type::Heading }, c.text, room, rows);
            let rest: Vec<_> = s.rest.iter().map(|t| wrapped_rows(p, t, Type::Body, c.muted, room, rows)).collect();
            let wide = rest.iter().map(|g| g.size().x).fold(head.size().x, f32::max);
            let text_h = head.size().y + rest.iter().map(|g| g.size().y + 4.0).sum::<f32>();
            let size = if tight { vec2(wide.max(44.0) + 2.0 * TIGHT, 44.0 + text_h + 3.0 * TIGHT) } else { vec2(24.0 + 44.0 + 18.0 + wide + 32.0, 44.0 + text_h.max(44.0)) };
            let r = Rect::from_min_size(Pos2::ZERO + Vec2::splat(AROUND), size.ceil());
            card(p, r, 16.0, c, 0.97);
            p.rect_filled(Rect::from_center_size(mark, Vec2::splat(44.0)), R_CARD, c.accent.gamma_multiply(0.18));
            if !s.busy {
                icons::DESKTOP.draw(p, mark, 22.0, c.accent_ink);
            }
            // One or two short lines stand in the middle, beside the mark.
            let (x, mut y) = if tight { (r.left() + TIGHT, mark.y + 22.0 + TIGHT) } else { (mark.x + 22.0 + 18.0, r.top() + 22.0 + ((44.0 - text_h) / 2.0).max(0.0)) };
            let h = head.size().y;
            p.galley(pos2(x, y), head, c.text);
            y += h;
            for g in rest {
                let h = g.size().y;
                p.galley(pos2(x, y + 4.0), g, c.muted);
                y += h + 4.0;
            }
            (r.size() + Vec2::splat(2.0 * AROUND), r)
        });
        let at = s.busy.then(|| ((mark.x * scale).round() as u32, (mark.y * scale).round() as u32));
        (picture, at)
    }

    /// Something is on its way. `turn`: how far around it is, 0 to 1; None: it doesn't move.
    pub fn spinner(&mut self, turn: Option<f32>, scale: f32) -> Picture {
        self.picture(scale, |p, c| {
            let r = Rect::from_min_size(Pos2::ZERO, Vec2::splat(28.0));
            match turn {
                Some(t) => super::widgets::spinning(p, r.center(), 9.0, c.accent_ink, t),
                None => [-7.0, 0.0, 7.0].into_iter().for_each(|x| icons::dot(p, r.center() + vec2(x, 0.0), 2.0, c.accent_ink)),
            }
            (r.size(), r)
        })
    }

    /// What a shortcut or a menu item did, for a moment.
    pub fn note(&mut self, s: &str, scale: f32, most: u32) -> Picture {
        let window = most as f32 / scale;
        // A very narrow window has no room for 120 points and the sides of the note.
        let room = (window - 2.0 * AROUND - 40.0).clamp(120.0, 520.0).min(window - 36.0 - 2.0 * EDGE);
        let s = one_line(s);
        self.picture(scale, |p, c| {
            let g = wrapped_rows(p, &s, Type::Label, c.text, room, ROWS);
            let r = Rect::from_min_size(Pos2::ZERO + Vec2::splat(AROUND), (g.size() + vec2(36.0, 20.0)).ceil());
            card(p, r, (r.height() / 2.0).min(20.0), c, 0.95);
            p.galley(r.min + vec2(18.0, 10.0), g, c.text);
            (r.size() + Vec2::splat(2.0 * AROUND), r)
        })
    }

    /// The numbers, the computer's name on top.
    pub fn stats(&mut self, lines: &[String], scale: f32, most: u32) -> Picture {
        const STEP: f32 = 19.0;
        // It stands away from the window's edge: 12 points on Linux, up to 24 pixels on Windows.
        let room = most as f32 / scale - 28.0 - (24.0 / scale).max(12.0);
        let lines: Vec<String> = lines.iter().take(LINES).map(|l| one_line(l)).collect();
        self.picture(scale, |p, c| {
            let style = |i: usize| if i == 0 { (Type::Label, c.text) } else { (Type::Mono, c.text.gamma_multiply(0.88)) };
            let wide = lines.iter().enumerate().map(|(i, l)| line(p, l, style(i).0, c.text, room).size().x).fold(0.0, f32::max);
            let r = Rect::from_min_size(Pos2::ZERO, vec2(wide + 28.0, 20.0 + STEP * lines.len() as f32).ceil());
            p.rect(r, R_CARD, c.bg.gamma_multiply(0.80), Stroke::new(1.0, c.border_strong.gamma_multiply(0.7)), StrokeKind::Inside);
            for (i, l) in lines.iter().enumerate() {
                let (t, color) = style(i);
                text_in(p, pos2(14.0, 10.0 + STEP * (i as f32 + 0.5)), Align2::LEFT_CENTER, l, t, color, room);
            }
            (r.size(), r)
        })
    }
}

fn shadow(p: &Painter, r: Rect, round: impl Into<CornerRadius>) {
    p.add(Shadow { offset: [0, 5], blur: 20, spread: 0, color: Color32::from_black_alpha(110) }.as_shape(r, round));
}

fn card(p: &Painter, r: Rect, radius: f32, c: &Palette, solid: f32) {
    shadow(p, r, radius);
    p.rect(r, radius, c.surface.lerp_to_gamma(c.subtle, 0.35).gamma_multiply(solid), Stroke::new(1.0, c.border_strong), StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> Bar {
        Bar { label: "Studio Mac · DELL U2723QE (2/3)".into(), connected: true, keys: true, usb: 2, pinned: true, fullscreen: true, ..Default::default() }
    }

    /// Over something like a desktop picture, for looking at.
    fn save(name: &str, p: &Picture) {
        let Some(dir) = std::env::var_os("GLIDE_UI_SHOTS") else { return };
        let mut rgb = Vec::with_capacity(p.pixels.len() * 3);
        for (i, v) in p.pixels.iter().enumerate() {
            let (x, y) = (i as u32 % p.w, i as u32 / p.w);
            let under = [70 + x * 150 / p.w, 110 + y * 60 / p.h, 190 - x * 70 / p.w];
            let left = 255 - (v >> 24);
            rgb.extend([16, 8, 0].into_iter().zip(under).map(|(s, u)| (((v >> s) & 255) + u * left / 255).min(255) as u8));
        }
        let file = std::fs::File::create(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
        let mut e = png::Encoder::new(std::io::BufWriter::new(file), p.w, p.h);
        e.set_color(png::ColorType::Rgb);
        e.write_header().unwrap().write_image_data(&rgb).unwrap();
    }

    #[test]
    fn pictures() {
        let mut p = Panels::default();
        let numbers: Vec<String> = ["Glide · Studio Mac", " 60 fps   decode 15.5 ms   rtt 2.4 ms   decoder 93% busy", "24.6 Mbps UDP   3840x2160 HEVC 4:2:0", "mode hybrid [4:4:4]   sharp 12   rects 311", "view 2560x1440   Direct3D 11", "audio 58 ms   underruns 0"].map(String::from).into();
        for scale in [1.0, 1.5] {
            save(&format!("session-bar-{scale}"), &p.bar(&bar(), scale, 3840));
            save(&format!("session-bar-menu-{scale}"), &p.bar(&Bar { label: "Studio Mac".into(), connected: true, hover: Some(Part::Menu), ..Default::default() }, scale, 3840));
            save(&format!("session-bar-tip-{scale}"), &p.bar(&Bar { hover: Some(Part::Fullscreen), keys: false, usb: 0, ..bar() }, scale, 3840));
            save(&format!("session-bar-close-{scale}"), &p.bar(&Bar { hover: Some(Part::Close), ..bar() }, scale, 3840));
            for (n, s) in [
                ("connecting", "Connecting to studio.example.ts.net:7420…"),
                ("again", "The other computer closed the connection — Reconnecting to Studio Mac… (it can also connect to this PC)"),
                ("idle", "Not connected — press Enter or click here to connect to Studio Mac\nOther computers: Computers… in the Glide menu (Ctrl+Alt+Shift+Space) or the tray icon"),
            ] {
                save(&format!("session-{n}-{scale}"), &p.status(s, scale, 1920).0);
            }
            save(&format!("session-note-{scale}"), &p.note("Mode: Sharp", scale, 1920));
            save(&format!("session-stats-{scale}"), &p.stats(&numbers, scale, 1920));
            save(&format!("session-spinner-{scale}"), &p.spinner(Some(0.3), scale));
        }
    }

    #[test]
    fn a_status_line_has_a_headline() {
        let of = |s: &str| {
            let s = status(s);
            (s.busy, s.head, s.rest)
        };
        assert_eq!(of("Connecting to studio…"), (true, "Connecting to studio…".into(), vec![]));
        assert_eq!(
            of("Wrong key — Connecting to studio… (it can also connect to this PC)"),
            (true, "Connecting to studio…".into(), vec!["Wrong key".into(), "It can also connect to this PC".into()])
        );
        assert_eq!(of("Not connected — press Enter\nOther computers: here"), (false, "Not connected".into(), vec!["Press Enter".into(), "Other computers: here".into()]));
        assert_eq!(of("LAN connections are turned off by your organization's policy."), (false, "LAN connections are turned off by your organization's policy.".into(), vec![]));
        assert_eq!(of(""), (false, String::new(), vec![]));
    }

    /// The longest name the protocol can carry, made to be as tall as it can.
    #[test]
    fn a_hostile_name_stays_small() {
        let mut p = Panels::default();
        for name in ["\n".repeat(65_535), "\r\n\u{2028}".repeat(13_107), "a ".repeat(32_767), "W".repeat(65_535), "x\n".repeat(32_767)] {
            let lines = vec![name.clone(); 1000];
            for (what, p) in [
                ("bar", p.bar(&Bar { label: name.clone(), ..bar() }, 3.0, 3840)),
                ("note", p.note(&format!("Connected to {name}"), 3.0, 3840)),
                ("status", p.status(&format!("{name} — Reconnecting to {name}… ({name})\n{name}"), 3.0, 3840).0),
                ("stats", p.stats(&lines, 3.0, 3840)),
            ] {
                assert!(p.w <= 3900 && p.h <= 2200, "{what}: {}x{}", p.w, p.h);
                assert!(p.inner[0] + p.inner[2] <= p.w && p.inner[1] + p.inner[3] <= p.h, "{what}");
            }
        }
        assert_eq!(one_line("a\u{202E}b\r\nc👩\u{200D}💻"), "ab  c👩\u{200D}💻");
    }

    /// Whatever is drawn: the limit counts before there is a picture.
    #[test]
    fn no_picture_is_larger_than_the_limit() {
        let huge = |_: &Painter, _: &Palette| (Vec2::splat(1e9), Rect::from_min_size(Pos2::ZERO, Vec2::splat(1e9)));
        let p = Panels::default().picture(1.0, huge);
        assert_eq!((p.w as usize, p.h as usize, p.pixels.len()), (MOST.0, MOST.1, MOST.0 * MOST.1));
        assert_eq!(p.inner, [0, 0, MOST.0 as u32, MOST.1 as u32]);
    }

    #[test]
    fn the_bar_knows_its_buttons() {
        let mut p = Panels::default();
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let w = p.bar(&bar(), scale, 3840).inner[2] as i32;
            let at = |fullscreen, points: f32| Bar { fullscreen, ..Bar::default() }.part_at(w, w - (points * scale) as i32, scale);
            assert_eq!([5.0, 41.0, 45.0, 90.0, 130.0].map(|x| at(true, x)), [Part::Close, Part::Close, Part::Fullscreen, Part::Minimize, Part::Menu]);
            assert_eq!([5.0, 45.0].map(|x| at(false, x)), [Part::Fullscreen, Part::Menu]);
            assert_eq!(bar().part_at(w, 0, scale), Part::Menu);
        }
    }

    /// A narrow window shortens the name, never the buttons.
    #[test]
    fn the_bar_fits_its_window() {
        let mut p = Panels::default();
        let b = Bar { label: "Studio Mac · DELL U2723QE (2/3)".into(), connected: true, frameless: true, ..Default::default() };
        for scale in [1.0, 1.5, 1.6, 2.0] {
            let px = |points: f32| (points * scale) as u32;
            let wide = p.bar(&b, scale, px(1280.0));
            assert_eq!(p.bar(&b, scale, px(4000.0)).w, wide.w);
            for window in [320.0, 381.0] {
                let narrow = p.bar(&b, scale, px(window));
                assert!(narrow.w <= px(window) + 2 && narrow.w < wide.w, "{scale}: {} of {}", narrow.w, px(window));
                assert_eq!(b.part_at(narrow.inner[2] as i32, narrow.inner[2] as i32 - 5, scale), Part::Close);
            }
        }
    }

    /// The narrowest window that Windows allows is 176 pixels wide inside, at 150 %.
    #[test]
    fn the_numbers_stay_in_a_narrow_window() {
        let mut p = Panels::default();
        let lines = ["Glide · Studio Mac", "session 00:00:23   video received 1.2 MB"].map(String::from);
        for (scale, window) in [(1.0f32, 120), (1.25, 150), (1.5, 176), (1.5, 218), (2.0, 240), (3.0, 360)] {
            let edge = (12.0 * scale).max(24.0) as u32;
            let narrow = p.stats(&lines, scale, window);
            save(&format!("session-stats-narrow-{scale}-{window}"), &narrow);
            assert!(narrow.w + edge <= window + 1, "{scale}: {} of {window}", narrow.w);
            // Shortened, not cut off: what comes after the "…" makes no difference.
            let more = [lines[0].clone(), format!("{} and more", lines[1])];
            assert!(p.stats(&more, scale, window).pixels == narrow.pixels, "{scale}: {window}");
        }
        assert!(p.stats(&lines, 1.5, 1920).w > 400, "a wide window shows all of it");
    }

    #[test]
    fn the_card_and_notes_stay_in_a_narrow_window() {
        let mut p = Panels::default();
        let lost = "Connection lost — Reconnecting to Studio Mac… (it can also connect to this PC)";
        for (scale, window) in [(1.0f32, 120), (1.5, 176), (1.5, 300), (1.0, 289), (1.0, 291), (2.0, 240), (3.0, 480)] {
            let (card, at) = p.status(lost, scale, window);
            save(&format!("session-narrow-card-{scale}-{window}"), &card);
            let [x, y, w, h] = card.inner;
            assert!(w + (2.0 * EDGE * scale) as u32 <= window + 2, "{scale}: {w} of {window}");
            // The circle that turns is on it.
            let (cx, cy) = at.unwrap();
            let half = (14.0 * scale) as u32;
            assert!(cx >= x + half && cx + half <= x + w && cy >= y + half && cy + half <= y + h, "{scale}, {window}: {cx}, {cy}");
            // Its longest usual word isn't broken: one line, not two.
            let word = |p: &mut Panels, s: &str| p.status(s, scale, window).0.h;
            assert_eq!(word(&mut p, "Reconnecting"), word(&mut p, "Not"), "{scale}: {window}");
            let idle = p.status("Not connected — press Enter", scale, window).0;
            save(&format!("session-narrow-idle-{scale}-{window}"), &idle);
            for note in ["Audio muted", "A display’s window couldn’t be opened"] {
                let note = p.note(note, scale, window);
                save(&format!("session-narrow-note-{scale}-{window}"), &note);
                assert!(note.inner[2] + (2.0 * EDGE * scale) as u32 <= window + 2, "{scale}: {} of {window}", note.inner[2]);
            }
        }
    }

    /// In a narrow window it has as much to say as in a wide one.
    #[test]
    fn the_card_says_it_all() {
        let mut p = Panels::default();
        let long = "HOST KEY CHANGED for studio-mac (now 8d66 e64c 4be5 188d). This could be an impersonation attempt. If you reset or reinstalled Glide, run “glide forget ADDRESS” in a terminal, then pair again";
        for window in [117, 289, 320, 381, 1280] {
            // Its last letter is there: without it the card looks different.
            let mut card = |s: &str| p.status(&format!("{s} — Reconnecting to studio-mac…"), 1.0, window).0.pixels;
            assert!(card(long) != card(&long[..long.len() - 1]), "{window}");
        }
    }

    /// Everything is premultiplied, see-through around the panel and solid inside it; a hostile
    /// name can't make a picture that no graphics card takes.
    #[test]
    fn pixels() {
        let mut p = Panels::default();
        let long = "W".repeat(5000);
        let all = [
            p.bar(&bar(), 1.5, 3840),
            p.bar(&Bar { label: long.clone(), ..bar() }, 3.0, 3840),
            p.status(&long, 3.0, 3840).0,
            p.note("Mute on", 1.0, 1920),
            p.stats(&[long.clone(), long], 3.0, 3840),
        ];
        for (n, p) in all.iter().enumerate() {
            assert_eq!(p.pixels.len(), (p.w * p.h) as usize);
            assert!(p.w <= 3900 && p.h < 16384, "{n}: {}x{}", p.w, p.h);
            for v in &p.pixels {
                let a = v >> 24;
                assert!([16, 8, 0].iter().all(|s| (v >> s) & 255 <= a), "{n}: {v:08x}");
            }
            let [x, y, w, _] = p.inner;
            let at = |x: u32, y: u32| p.pixels[(y * p.w + x) as usize] >> 24;
            assert!(at(x + w / 2, y + 4) > 190, "{n}: solid");
            assert_eq!(at(0, p.h - 1), 0, "{n}: nothing in the corner");
        }
    }
}

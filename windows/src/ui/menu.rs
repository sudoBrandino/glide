//! A menu in a window of its own: the session's (connection bar, Ctrl+Alt+Shift+Space) and the
//! ones of the icons beside the clock. One window for all of it: a submenu takes the menu's place,
//! with a way back on top.
//!
//! The keys are those of Windows' own menus: arrows, Home, End, Enter, Escape, and the letter
//! after `&` in a label (shown underlined while the keyboard is used).

use super::icons;
use super::surface::keyboard_used;
use super::theme::{Palette, Type, R_CONTROL};
use super::widgets::{ease, line, paragraph, text, text_in, wrapped_height};
use crate::menu_model::Item;
use egui::accesskit::Role;
use egui::{pos2, vec2, Align2, Color32, Event, Id, Key, Modifiers, Rect, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo};

const PAD: f32 = 6.0;
const ROW: f32 = 32.0;
const LINE: f32 = 9.0;
/// The way back in a submenu.
const BACK: f32 = 38.0;
const WIDEST: f32 = 440.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice<C> {
    Command(C),
    /// Closed without choosing.
    Nothing,
}

pub struct Menu<C> {
    items: Vec<Item<C>>,
    /// The submenus that are open, by their places.
    path: Vec<usize>,
    /// The row the pointer or the keyboard is on. In a submenu, -1 is the way back.
    at: Option<i32>,
    /// Bring that row into view.
    follow: bool,
    size: Vec2,
    /// How wide it may be.
    most: f32,
    /// How round its corners are. A window's are the desktop's business.
    round: f32,
}

/// The label without its `&`, the letter it marks and where, and the shortcut after the tab.
pub fn label(s: &str) -> (String, Option<(usize, char)>, &str) {
    let (name, keys) = s.split_once('\t').unwrap_or((s, ""));
    let (mut out, mut letter) = (String::new(), None);
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
            continue;
        }
        // "&&" is a "&".
        let Some(next) = chars.next() else { break };
        if next != '&' && letter.is_none() {
            letter = Some((out.len(), next));
        }
        out.push(next);
    }
    (out, letter, keys)
}

fn enabled<C>(i: &Item<C>) -> bool {
    match i {
        Item::Cmd { enabled, .. } | Item::Sub { enabled, .. } => *enabled,
        Item::Info(_) | Item::Separator => false,
    }
}

/// Room for the check marks on the left.
fn inset<C>(items: &[Item<C>]) -> f32 {
    if items.iter().any(|i| matches!(i, Item::Cmd { checked, radio, .. } if *checked || *radio)) {
        34.0
    } else {
        12.0
    }
}

/// The color of its edge.
pub fn edge(c: &Palette) -> Color32 {
    if c.dark { c.border_strong } else { c.border }
}

impl<C: Copy> Menu<C> {
    /// `keyboard`: opened with it, so the first item is chosen already.
    pub fn new(items: Vec<Item<C>>, keyboard: bool) -> Menu<C> {
        let at = items.iter().position(enabled).filter(|_| keyboard).map(|i| i as i32);
        Menu { items, path: Vec::new(), at, follow: false, size: Vec2::ZERO, most: f32::INFINITY, round: 0.0 }
    }

    /// Over a picture instead of in a window of its own.
    pub fn floating(items: Vec<Item<C>>, keyboard: bool) -> Menu<C> {
        Menu { round: R_CONTROL, ..Menu::new(items, keyboard) }
    }

    /// At most this wide, as it is over a small window. Whether that changed.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn within(&mut self, most: f32) -> bool {
        let changed = self.most != most;
        if changed {
            (self.most, self.size.x) = (most, 0.0);
        }
        changed
    }

    /// What it is about has changed while it is open: `items` instead, in the same submenu if that is
    /// still there.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn renew(&mut self, items: Vec<Item<C>>) {
        let mut names = Vec::new();
        let mut level = &self.items;
        for &i in &self.path {
            let Some(Item::Sub { label, items, .. }) = level.get(i) else { break };
            names.push(label.clone());
            level = items;
        }
        self.items = items;
        self.size.x = 0.0;
        self.path.clear();
        for name in names {
            let Some(i) = self.level().1.iter().position(|i| matches!(i, Item::Sub { label, enabled: true, .. } if *label == name)) else {
                self.at = None;
                break;
            };
            self.path.push(i);
        }
        let level = self.level().1;
        self.at = self.at.filter(|&i| usize::try_from(i).map_or(true, |i| level.get(i).is_some_and(enabled)));
    }

    /// In points, once it was drawn. It changes with the submenu that is open.
    pub fn size(&self) -> Vec2 {
        self.size
    }

    /// The items of the open submenu, and its name.
    fn level(&self) -> (Option<&str>, &[Item<C>]) {
        let mut at: (Option<&str>, &[Item<C>]) = (None, &self.items);
        for &i in &self.path {
            if let Some(Item::Sub { label, items, .. }) = at.1.get(i) {
                at = (Some(label), items);
            }
        }
        at
    }

    fn enter(&mut self, i: usize, keyboard: bool) {
        self.path.push(i);
        self.at = self.level().1.iter().position(enabled).filter(|_| keyboard).map(|i| i as i32);
        self.follow = keyboard;
    }

    fn back(&mut self) {
        self.at = self.path.pop().map(|i| i as i32);
        self.follow = true;
    }

    /// Wide enough for every submenu, so that it stays in its place.
    fn width(&self, ui: &Ui) -> f32 {
        fn widest<C>(ui: &Ui, items: &[Item<C>]) -> f32 {
            let w = |s: &str, t| line(ui.painter(), s, t, Color32::WHITE, f32::INFINITY).size().x;
            let left = inset(items);
            let one = |i: &Item<C>| match i {
                Item::Cmd { label: l, .. } => {
                    let (name, _, keys) = label(l);
                    left + w(&name, Type::Body) + if keys.is_empty() { 0.0 } else { 28.0 + w(keys, Type::Caption) } + 12.0
                }
                Item::Sub { label: l, items, .. } => (left + w(&label(l).0, Type::Body) + 44.0).max(widest(ui, items)),
                Item::Info(_) | Item::Separator => 0.0,
            };
            items.iter().map(one).fold(0.0, f32::max)
        }
        (widest(ui, &self.items) + 2.0 * PAD).ceil().clamp(232.0, WIDEST)
    }

    /// Draw it. `Some`: it is done.
    pub fn ui(&mut self, ui: &mut Ui) -> Option<Choice<C>> {
        let c = Palette::of(ui.ctx());
        let ctx = ui.ctx().clone();
        if self.size.x == 0.0 {
            self.size.x = self.width(ui).min(self.most);
        }
        let mut done = self.keys(ui);

        let (title, items) = self.level();
        let title = title.map(|t| label(t).0);
        let sub = title.is_some();
        let w = self.size.x;
        let left = inset(items);
        let info_w = w - 2.0 * PAD - 24.0;
        let high = |(i, item): (usize, &Item<C>)| match item {
            Item::Separator => LINE,
            Item::Info(_) if i == 0 && !sub => ROW,
            Item::Info(t) => wrapped_height(ui, t, Type::Caption, info_w).ceil() + 12.0,
            _ => ROW,
        };
        let highs: Vec<f32> = items.iter().enumerate().map(high).collect();
        let top = if sub { BACK + LINE } else { 0.0 };
        let height = PAD * 2.0 + top + highs.iter().sum::<f32>();

        let mut at = self.at;
        let mut opened = None;
        let mut back = false;
        let fill = if c.dark && !c.contrast { c.surface.lerp_to_gamma(c.subtle, 0.55) } else { c.surface };
        let window = ctx.content_rect();
        ui.painter().rect_filled(window, self.round, fill);
        let moved = ctx.input(|i| i.pointer.delta() != Vec2::ZERO);
        let me = Id::NULL.with(("menu", &self.path));
        // A submenu slides in a little.
        let came = ease(&ctx, me.with("came"), true);
        let slide = if sub { (1.0 - came) * 10.0 } else { 0.0 };
        let follow = self.follow;
        ScrollArea::vertical().id_salt(me).auto_shrink(false).show(ui, |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(w, height), Sense::hover());
            if sub {
                ui.multiply_opacity(0.3 + 0.7 * came);
            }
            let (x0, x1) = (r.left() + PAD, r.left() + w - PAD);
            let mut y = r.top() + PAD;
            let look = |here: bool| match (here, c.contrast) {
                (false, _) => (Color32::TRANSPARENT, c.text),
                (true, true) => (c.accent, c.on_accent),
                (true, false) => (c.elevated, c.text),
            };
            if let Some(t) = &title {
                let row = Rect::from_min_max(pos2(x0, y), pos2(x1, y + BACK));
                let resp = ui.interact(row, me.with("back"), Sense::click());
                resp.widget_info(|| WidgetInfo::labeled(Role::MenuItem, true, format!("Back from {t}")));
                if resp.hovered() && moved {
                    at = Some(-1);
                }
                let (fill, ink) = look(at == Some(-1));
                ui.painter().rect_filled(row, 6.0, fill);
                if at == Some(-1) && !resp.has_focus() {
                    resp.request_focus();
                }
                let m = pos2(row.left() + 16.0 + slide, row.center().y);
                icons::CHEVRON_LEFT.draw(ui.painter(), m, 16.0, ink);
                text_in(ui.painter(), pos2(row.left() + 34.0 + slide, m.y), Align2::LEFT_CENTER, t, Type::Label, ink, w - 60.0);
                back = resp.clicked();
                y += BACK;
                ui.painter().hline(r.left()..=r.left() + w, y + LINE / 2.0, Stroke::new(1.0, c.border));
                y += LINE;
            }
            for (i, (item, high)) in items.iter().zip(&highs).enumerate() {
                let row = Rect::from_min_max(pos2(x0, y), pos2(x1, y + high));
                y = row.bottom();
                let p = ui.painter().clone();
                let id = me.with(i);
                let (l, on, checked) = match item {
                    Item::Separator => {
                        p.hline(r.left()..=r.left() + w, row.center().y, Stroke::new(1.0, c.border));
                        continue;
                    }
                    // What the menu is about.
                    Item::Info(t) if i == 0 && !sub => {
                        text_in(&p, pos2(row.left() + 12.0, row.center().y), Align2::LEFT_CENTER, t, Type::Label, c.muted, row.width() - 24.0);
                        ui.interact(row, id, Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, t));
                        continue;
                    }
                    Item::Info(t) => {
                        paragraph(ui, id, pos2(row.left() + 12.0 + slide, row.top() + 6.0), t, Type::Caption, c.muted, info_w);
                        continue;
                    }
                    Item::Cmd { label, checked, radio, .. } => (label, enabled(item), (*checked || *radio).then_some(*checked)),
                    Item::Sub { label, .. } => (label, enabled(item), None),
                };
                let is_sub = matches!(item, Item::Sub { .. });
                let (name, letter, keys) = label(l);
                let resp = ui.interact(row, id, if on { Sense::click() } else { Sense::hover() });
                resp.widget_info(|| {
                    let spoken = if keys.is_empty() { name.clone() } else { format!("{name}, {keys}") };
                    match (item, checked) {
                        (Item::Cmd { radio: true, .. }, Some(on_)) => WidgetInfo::selected(Role::MenuItemRadio, on, on_, spoken),
                        (_, Some(on_)) => WidgetInfo::selected(Role::MenuItemCheckBox, on, on_, spoken),
                        _ => WidgetInfo::labeled(Role::MenuItem, on, spoken),
                    }
                });
                if on && resp.hovered() && moved {
                    at = Some(i as i32);
                }
                let here = at == Some(i as i32);
                if here && !resp.has_focus() {
                    resp.request_focus();
                }
                if here && follow {
                    ui.scroll_to_rect(row.expand(PAD), None);
                }
                let (fill, ink) = look(here && on);
                let ink = if on { ink } else { c.faint };
                p.rect_filled(row, 6.0, fill);
                let my = row.center().y;
                let mark = if c.contrast { ink } else { c.accent_hover };
                let quiet = if here && c.contrast { ink } else if on { c.muted } else { c.faint };
                match (item, checked) {
                    (Item::Cmd { radio: true, .. }, Some(true)) => {
                        p.circle_filled(pos2(row.left() + 17.0 + slide, my), 3.5, mark);
                    }
                    (_, Some(true)) => icons::CHECK.draw(&p, pos2(row.left() + 17.0 + slide, my), 16.0, mark),
                    _ => {}
                }
                let x = row.left() + left + slide;
                let right = if keys.is_empty() { 0.0 } else { text(&p, pos2(row.right() - 12.0, my), Align2::RIGHT_CENTER, keys, Type::Caption, quiet).width() + 20.0 };
                let room = row.right() - 12.0 - x - right - if is_sub { 20.0 } else { 0.0 };
                let r = text_in(&p, pos2(x, my), Align2::LEFT_CENTER, &name, Type::Body, ink, room);
                if let Some((n, l)) = letter.filter(|_| on && keyboard_used(ui.ctx()) && !super::bidi::has_rtl(&name)) {
                    let width = |s: &str| line(&p, s, Type::Body, ink, f32::INFINITY).size().x;
                    let a = r.left() + width(&name[..n]);
                    let b = r.left() + width(&name[..n + l.len_utf8()]);
                    if b <= r.right() + 0.5 {
                        p.hline(a..=b, r.bottom() - 1.0, Stroke::new(1.0, ink));
                    }
                }
                if is_sub {
                    icons::CHEVRON_RIGHT.draw(&p, pos2(row.right() - 14.0, my), 14.0, quiet);
                }
                if resp.clicked() {
                    match item {
                        Item::Cmd { cmd, .. } => done = Some(Choice::Command(*cmd)),
                        _ => opened = Some(i),
                    }
                }
            }
        });
        // Always, though Windows 11 draws an edge in the same color where it rounds the window: it
        // can accept that and then draw neither (a virtual machine without a graphics card).
        ui.painter().rect_stroke(window, self.round, Stroke::new(1.0, edge(&c)), StrokeKind::Inside);
        self.at = at;
        self.follow = false;
        self.size.y = height;
        if back {
            self.back();
            self.at = None;
        } else if let Some(i) = opened {
            self.enter(i, false);
        }
        if back || opened.is_some() {
            ctx.request_discard("another submenu");
        }
        done
    }

    fn keys(&mut self, ui: &Ui) -> Option<Choice<C>> {
        let ctx = ui.ctx();
        let pressed = |k: Key| ctx.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, k)) as i32;
        let back_tab = ctx.input_mut(|i| i.count_and_consume_key(Modifiers::SHIFT, Key::Tab)) as i32;
        let step = pressed(Key::ArrowDown) + pressed(Key::Tab) - pressed(Key::ArrowUp) - back_tab;
        let (home, end) = (pressed(Key::Home) > 0, pressed(Key::End) > 0);
        let go = pressed(Key::Enter) + pressed(Key::Space) > 0;
        let (into, out) = (pressed(Key::ArrowRight) > 0, pressed(Key::ArrowLeft) + pressed(Key::Backspace) > 0);
        if pressed(Key::Escape) > 0 || (out && !self.path.is_empty()) {
            if self.path.is_empty() {
                return Some(Choice::Nothing);
            }
            self.back();
            return None;
        }
        if pressed(Key::F10) > 0 {
            return Some(Choice::Nothing);
        }
        let first = if self.path.is_empty() { 0 } else { -1 };
        let items = self.level().1;
        let stops: Vec<i32> = (first..items.len() as i32).filter(|&i| i < 0 || enabled(&items[i as usize])).collect();
        let real = |s: &[i32]| s.iter().copied().find(|&i| i >= 0);
        let mut to = self.at;
        if step != 0 && !stops.is_empty() {
            let n = stops.len() as i32;
            to = Some(match self.at.and_then(|a| stops.iter().position(|&s| s == a)) {
                Some(p) => stops[(p as i32 + step).rem_euclid(n) as usize],
                None if step < 0 => stops[stops.len() - 1],
                None => real(&stops).unwrap_or(stops[0]),
            });
        }
        if home {
            to = real(&stops).or(to);
        }
        if end {
            to = stops.last().copied().or(to);
        }
        let mut run = go;
        // A letter: the item it marks, at once when it is the only one.
        let typed = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                Event::Text(t) => t.chars().next().map(|c| c.to_lowercase().next().unwrap_or(c)),
                _ => None,
            })
        });
        if let Some(l) = typed.filter(|l| !l.is_whitespace()) {
            let marked = |i: &i32| match items.get(*i as usize) {
                Some(Item::Cmd { label: s, .. } | Item::Sub { label: s, .. }) if *i >= 0 => label(s).1.is_some_and(|(_, m)| m.to_lowercase().eq([l])),
                _ => false,
            };
            let all: Vec<i32> = stops.iter().copied().filter(marked).collect();
            let next = all.iter().copied().find(|&i| self.at.is_some_and(|a| i > a)).or(all.first().copied());
            if let Some(i) = next {
                to = Some(i);
                run = all.len() == 1;
            }
        }
        let chosen = to.filter(|&i| i >= 0).and_then(|i| items.get(i as usize).map(|it| (i as usize, it)));
        let mut answer = None;
        let mut enter = None;
        match chosen {
            Some((_, Item::Cmd { cmd, enabled: true, .. })) if run => answer = Some(Choice::Command(*cmd)),
            Some((i, Item::Sub { enabled: true, .. })) if run || into => enter = Some(i),
            _ => {}
        }
        if self.at != to {
            self.at = to;
            self.follow = true;
        }
        if let Some(i) = enter {
            self.enter(i, true);
        } else if run && to == Some(-1) {
            self.back();
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu_model::{build, Cmd, DisplayInfo, MenuState};
    use crate::ui::surface::shot::Window;
    use crate::ui::theme::{DARK, LIGHT};

    fn session() -> Menu<Cmd> {
        let s = MenuState {
            host_name: "Studio Mac".into(),
            connected: true,
            mode: Some(crate::protocol::Mode::Hybrid),
            has444: true,
            display: Some(DisplayInfo { preference: 3, mode_w: 2560, mode_h: 1440, hidpi: true }),
            audio_muted: Some(false),
            clipboard_on: true,
            files_on: true,
            file_transfer: true,
            relative_mouse: Some(false),
            security_keys: Some(("Studio Mac".into(), true)),
            ..Default::default()
        };
        Menu::new(build(&s), false)
    }

    struct Test {
        w: Window,
        menu: Menu<Cmd>,
        said: Option<Choice<Cmd>>,
    }

    impl Test {
        fn new(menu: Menu<Cmd>, scale: f32, palette: Palette) -> Test {
            let mut t = Test { w: Window::new(palette, (300.0, 300.0), scale), menu, said: None };
            t.run(vec![]);
            t
        }
        fn run(&mut self, events: Vec<Event>) {
            for (i, wait) in [0.02, 0.2, 0.2].into_iter().enumerate() {
                let events = if i == 0 { events.clone() } else { vec![] };
                let (menu, said) = (&mut self.menu, &mut self.said);
                self.w.frame(wait, events, |ui| {
                    if let Some(c) = menu.ui(ui) {
                        *said = Some(c);
                    }
                });
                self.w.size = self.menu.size().into();
            }
        }
        fn key(&mut self, key: Key) {
            self.run(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        }
        fn letter(&mut self, l: &str) {
            self.run(vec![Event::Text(l.into())]);
        }
        fn title(&self) -> Option<String> {
            self.menu.level().0.map(|t| label(t).0)
        }
    }

    #[test]
    fn labels() {
        assert_eq!(label("M&ute audio\tCtrl+Alt+Shift+A"), ("Mute audio".into(), Some((1, 'u')), "Ctrl+Alt+Shift+A"));
        assert_eq!(label("Use t&his PC's keys on A && B"), ("Use this PC's keys on A & B".into(), Some((5, 'h')), ""));
        assert_eq!(label("Plain"), ("Plain".into(), None, ""));
    }

    #[test]
    fn the_keyboard_reaches_everything() {
        let mut t = Test::new(session(), 1.0, DARK);
        // The first stop is the first item, not the line on top; submenus open and close.
        t.key(Key::ArrowDown);
        t.key(Key::ArrowDown);
        t.key(Key::ArrowRight);
        assert_eq!(t.title().as_deref(), Some("Picture"));
        t.key(Key::ArrowLeft);
        assert_eq!(t.title(), None);
        t.key(Key::Enter);
        assert_eq!(t.title().as_deref(), Some("Picture"), "back on the item it came from");
        t.key(Key::Escape);
        assert_eq!((t.title(), t.said), (None, None), "Escape goes back first");
        // A letter that marks one item runs it.
        t.letter("u");
        assert_eq!(t.said, Some(Choice::Command(Cmd::ToggleMute)));
        let mut t = Test::new(session(), 1.0, DARK);
        t.key(Key::End);
        t.key(Key::Enter);
        assert_eq!(t.said, Some(Choice::Command(Cmd::Settings)));
        let mut t = Test::new(session(), 1.0, DARK);
        t.key(Key::Escape);
        assert_eq!(t.said, Some(Choice::Nothing));
    }

    #[test]
    fn a_disabled_item_does_nothing() {
        let items = vec![
            Item::Cmd { cmd: Cmd::Connect, label: "&Connect".into(), checked: false, radio: false, enabled: false },
            Item::Cmd { cmd: Cmd::Settings, label: "&Settings".into(), checked: false, radio: false, enabled: true },
        ];
        let mut t = Test::new(Menu::new(items.clone(), true), 1.0, DARK);
        t.letter("c");
        assert_eq!(t.said, None);
        t.key(Key::Enter);
        assert_eq!(t.said, Some(Choice::Command(Cmd::Settings)), "the first one that can be chosen");
        let mut t = Test::new(Menu::new(items, false), 1.0, DARK);
        let click = |pressed| Event::PointerButton { pos: pos2(60.0, 20.0), button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        t.run(vec![Event::PointerMoved(pos2(60.0, 20.0)), click(true), click(false)]);
        assert_eq!(t.said, None);
    }

    #[test]
    fn the_mouse_opens_a_submenu_and_comes_back() {
        let mut t = Test::new(session(), 1.0, DARK);
        let click = |t: &mut Test, y: f32| {
            let pos = pos2(80.0, y);
            let b = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            t.run(vec![Event::PointerMoved(pos), b(true), b(false)]);
        };
        let row = |t: &Test, i: usize| t.w.place(Id::NULL.with(("menu", &t.menu.path)).with(i)).center().y;
        let y = row(&t, 3);
        click(&mut t, y);
        assert_eq!(t.title().as_deref(), Some("Picture"));
        click(&mut t, 20.0);
        assert_eq!((t.title(), t.said), (None, None));
    }

    #[test]
    fn pictures() {
        for (name, p) in [("dark", DARK), ("light", LIGHT)] {
            for scale in [1.0, 1.5] {
                let mut t = Test::new(session(), scale, p);
                t.run(vec![Event::PointerMoved(pos2(90.0, 90.0))]);
                t.w.save(&format!("menu-{name}-{scale}"));
                t.key(Key::ArrowDown);
                t.letter("p");
                t.w.save(&format!("menu-picture-{name}-{scale}"));
                assert_eq!(t.title().as_deref(), Some("Picture"));
            }
        }
    }
}

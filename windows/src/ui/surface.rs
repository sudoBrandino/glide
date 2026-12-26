//! One window's contents: events and a size in, pixels and what the window should do out. It knows
//! no operating system. `win::ui_window` puts it in a Windows window; Linux can put it in a
//! Wayland one, and the tests save it as a picture.

use super::raster::{self, Area, Item, Raster};
use super::theme::Palette;
use egui::epaint::{ClippedShape, Primitive, Shape};
use egui::{accesskit, vec2, Context, CursorIcon, Event, OutputCommand, Pos2, RawInput, Rect, Ui, ViewportCommand, ViewportId};
use std::time::{Duration, Instant};

/// What the window should look like and react to now.
pub struct Input {
    /// In pixels.
    pub width: usize,
    pub height: usize,
    /// Pixels per point: the display's scale times the user's text size.
    pub scale: f32,
    pub focused: bool,
    pub events: Vec<Event>,
}

/// What the window should do after a frame (the picture is in [`Surface::pixels`]).
pub struct Output {
    /// The parts of the picture that changed. None: nothing to show.
    pub changed: Vec<Area>,
    pub cursor: CursorIcon,
    /// Paint again after this long, even without input.
    pub repaint: Option<Duration>,
    /// Text being edited: where its cursor is, for the input method's window (in points).
    pub ime: Option<Rect>,
    /// The input method should drop what it is composing.
    pub ime_cancel: bool,
    pub copy: Option<String>,
    /// Send the clipboard's text back as `Event::Paste`.
    pub paste: bool,
    pub open_url: Option<String>,
    /// For screen readers.
    pub tree: Option<accesskit::TreeUpdate>,
}

pub struct Surface {
    pub(crate) ctx: Context,
    raster: Raster,
    pixels: Vec<u32>,
    /// What `pixels` shows: its size, scale and palette, and what was drawn on it.
    shown: Option<(usize, usize, f32, Palette)>,
    shapes: Vec<ClippedShape>,
    started: Instant,
    /// What a menu asked for, for the next frame.
    queued: Vec<Event>,
    /// Nothing is under what is drawn, instead of the palette's background.
    see_through: bool,
    /// Tests: a fixed clock.
    clock: Option<f64>,
}

impl Output {
    /// This frame's, with what an unseen one just before it asked for.
    fn after(mut self, before: Option<Output>) -> Output {
        if let Some(b) = before {
            self.changed.extend(b.changed);
            self.ime_cancel |= b.ime_cancel;
            self.paste |= b.paste;
            self.copy = self.copy.or(b.copy);
            self.open_url = self.open_url.or(b.open_url);
        }
        self
    }
}

#[cfg(test)]
thread_local!(pub(crate) static STAGES: std::cell::RefCell<[f64; 5]> = const { std::cell::RefCell::new([0.0; 5]) });

/// Tests: how long each part of a frame took.
#[cfg(test)]
fn stage(i: usize, since: Instant) {
    STAGES.with(|s| s.borrow_mut()[i] += since.elapsed().as_secs_f64() * 1000.0);
}

impl Surface {
    pub fn new(palette: Palette) -> Surface {
        let ctx = Context::default();
        // Plain coverage: the painter tones text by its color (`raster::Tone`).
        ctx.all_styles_mut(|s| s.visuals.text_options.color_transfer_function = egui::epaint::FontColorTransferFunction::Off);
        super::fonts::install(&ctx);
        palette.install(&ctx);
        // Ctrl+Plus and Ctrl+Minus are not ours to take.
        ctx.options_mut(|o| {
            o.zoom_with_keyboard = false;
            // Windows' own default.
            o.input_options.max_double_click_delay = 0.5;
            // A button works however long it is held.
            o.input_options.max_click_duration = f64::INFINITY;
        });
        Surface { ctx, raster: Raster::default(), pixels: Vec::new(), shown: None, shapes: Vec::new(), started: Instant::now(), queued: Vec::new(), see_through: false, clock: None }
    }

    /// One whose pictures are laid over something else.
    pub fn see_through(palette: Palette) -> Surface {
        Surface { see_through: true, ..Surface::new(palette) }
    }

    pub fn set_palette(&self, palette: Palette) {
        palette.install(&self.ctx);
    }

    /// Whether things may move (Windows: Settings → Accessibility → Visual effects).
    pub fn set_motion(&self, on: bool) {
        self.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("motion"), on));
    }

    /// How far apart two clicks may be (Windows: Settings → Mouse → Double-click speed).
    pub fn set_double_click(&self, time: Duration) {
        self.ctx.options_mut(|o| o.input_options.max_double_click_delay = time.as_secs_f64());
    }

    /// Describe every frame to a screen reader too.
    pub fn enable_accessibility(&self) {
        self.ctx.enable_accesskit();
    }

    /// The size of `pixels`.
    pub fn size(&self) -> (usize, usize) {
        self.shown.as_ref().map_or((0, 0), |s| (s.0, s.1))
    }

    /// Premultiplied `0xAARRGGBB`, row by row.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn frame(&mut self, mut input: Input, mut ui: impl FnMut(&mut Ui)) -> Output {
        // Keys that arrive together (typed quickly, or while a frame took long) each see what the
        // one before did: Down and Enter open the next computer, not the selected one.
        let is_key = |e: &Event| matches!(e, Event::Key { pressed: true, .. });
        let mut before: Option<Output> = None;
        while let Some(second) = input.events.iter().enumerate().filter(|(_, e)| is_key(e)).nth(1).map(|(i, _)| i) {
            let rest = input.events.split_off(second);
            let events = std::mem::replace(&mut input.events, rest);
            let out = self.one_frame(Input { events, ..input }, &mut ui);
            before = Some(out.after(before));
        }
        self.one_frame(input, &mut ui).after(before)
    }

    fn one_frame(&mut self, input: Input, mut ui: impl FnMut(&mut Ui)) -> Output {
        let (w, h) = (input.width.max(1), input.height.max(1));
        note_input_kind(&self.ctx, &input.events);
        let mut events = std::mem::take(&mut self.queued);
        events.extend(input.events);
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32) / input.scale)),
            time: Some(self.clock.unwrap_or_else(|| self.started.elapsed().as_secs_f64())),
            events,
            focused: input.focused,
            ..Default::default()
        };
        if let Some(v) = raw.viewports.get_mut(&ViewportId::ROOT) {
            v.native_pixels_per_point = Some(input.scale);
        }
        #[cfg(test)]
        let t = Instant::now();
        let out = self.ctx.run_ui(raw, |root| ui(root));
        #[cfg(test)]
        stage(0, t);
        let mut textures = out.textures_delta;
        self.raster.update(&textures);
        let changed = self.draw((w, h, out.pixels_per_point, Palette::of(&self.ctx)), out.shapes);
        self.raster.free(&textures);
        textures.clear();

        let p = out.platform_output;
        let (mut copy, mut open_url) = (None, None);
        for c in p.commands {
            match c {
                OutputCommand::CopyText(t) => copy = Some(t),
                OutputCommand::OpenUrl(u) => open_url = Some(u.url),
                _ => {}
            }
        }
        let root = out.viewport_output.get(&ViewportId::ROOT);
        let mut delay = root.map_or(Duration::MAX, |v| v.repaint_delay);
        let mut paste = false;
        for c in root.iter().flat_map(|v| &v.commands) {
            match c {
                ViewportCommand::RequestCut => self.queued.push(Event::Cut),
                ViewportCommand::RequestCopy => self.queued.push(Event::Copy),
                ViewportCommand::RequestPaste => paste = true,
                _ => {}
            }
        }
        if !self.queued.is_empty() {
            delay = Duration::ZERO;
        }
        Output {
            changed,
            cursor: p.cursor_icon,
            repaint: (delay < Duration::from_secs(3600)).then_some(delay),
            ime: p.ime.as_ref().map(|i| i.cursor_rect),
            ime_cancel: p.ime.as_ref().is_some_and(|i| i.should_interrupt_composition),
            copy,
            paste,
            open_url,
            tree: p.accesskit_update,
        }
    }
}

impl Surface {
    /// Bring `pixels` up to date with `shapes`, touching only what differs from the last frame.
    fn draw(&mut self, now: (usize, usize, f32, Palette), shapes: Vec<ClippedShape>) -> Vec<Area> {
        let (w, h, scale, palette) = now;
        let all = Area { x0: 0, y0: 0, x1: w, y1: h };
        #[cfg(test)]
        let t = Instant::now();
        let changed = if self.shown == Some(now) {
            changes(&self.shapes, &shapes, scale, &all)
        } else {
            self.pixels.resize(w * h, 0);
            vec![all]
        };
        #[cfg(test)]
        stage(1, t);
        self.shown = Some(now);
        self.shapes = shapes;
        let bg = palette.bg;
        let bg = if self.see_through { 0 } else { 0xFF00_0000 | (bg.r() as u32) << 16 | (bg.g() as u32) << 8 | bg.b() as u32 };
        for area in &changed {
            #[cfg(test)]
            let t = Instant::now();
            let items = self.items(area, scale, &all);
            #[cfg(test)]
            stage(2, t);
            #[cfg(test)]
            let t = Instant::now();
            self.raster.paint(&mut self.pixels, w, *area, scale, bg, &items);
            #[cfg(test)]
            stage(3, t);
            #[cfg(test)]
            STAGES.with(|s| s.borrow_mut()[4] += area.pixels() as f64 / 1e6);
        }
        changed
    }
}

impl Surface {
    /// What to paint in `area`: rectangles as they are, the rest as triangles, in their order.
    fn items(&self, area: &Area, scale: f32, all: &Area) -> Vec<(Rect, Item)> {
        let mut boxes = std::collections::VecDeque::new();
        let mut shapes = Vec::new();
        let there = self.shapes.iter().filter(|s| extent(s, scale, all).is_some_and(|e| e.touches(area)));
        there.for_each(|s| sort(s.clip_rect, &s.shape, scale, &mut boxes, &mut shapes));
        self.ctx
            .tessellate(shapes, scale)
            .into_iter()
            .filter_map(|p| match p.primitive {
                Primitive::Mesh(m) => Some((p.clip_rect, Item::Mesh(m))),
                Primitive::Clear(_) => boxes.pop_front().map(|b| (p.clip_rect, Item::Box(b))),
                Primitive::Callback(_) => None,
            })
            .collect()
    }
}

/// Takes the rectangles out of `shape`. A `Clear`, which nothing here uses, keeps each one's place
/// among the triangles.
fn sort(clip: Rect, shape: &Shape, scale: f32, boxes: &mut std::collections::VecDeque<raster::Box>, rest: &mut Vec<ClippedShape>) {
    if !clip.is_positive() {
        return;
    }
    let rect = match shape {
        Shape::Noop | Shape::Clear(_) => return,
        Shape::Vec(all) => return all.iter().for_each(|s| sort(clip, s, scale, boxes, rest)),
        Shape::Rect(r) => raster::Box::new(r, scale),
        _ => None,
    };
    let shape = match rect {
        Some(b) => {
            boxes.push_back(b);
            Shape::Clear(clip)
        }
        None => shape.clone(),
    };
    rest.push(ClippedShape { clip_rect: clip, shape, transform_after_tessellation: Default::default() });
}

/// The pixels `s` can reach.
fn extent(s: &ClippedShape, scale: f32, all: &Area) -> Option<Area> {
    let r = s.shape.visual_bounding_rect().intersect(s.clip_rect);
    if !r.is_positive() && !(r.width() >= 0.0 && r.height() >= 0.0) {
        return None;
    }
    // One more pixel around: egui softens edges beyond a shape's bounds.
    let low = |v: f32| ((v * scale).floor() - 1.0).max(0.0) as usize;
    let high = |v: f32| ((v * scale).ceil() + 1.0).max(0.0) as usize;
    let a = Area { x0: low(r.min.x), y0: low(r.min.y), x1: high(r.max.x).min(all.x1), y1: high(r.max.y).min(all.y1) };
    (a.x0 < a.x1 && a.y0 < a.y1).then_some(a)
}

/// Where `new` looks different from `old`: a few areas that don't touch each other.
fn changes(old: &[ClippedShape], new: &[ClippedShape], scale: f32, all: &Area) -> Vec<Area> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[start..], &new[start..]);
    let end = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[..old.len() - end], &new[..new.len() - end]);
    let mut areas: Vec<Area> = Vec::new();
    let mut add = |s: &ClippedShape| {
        let Some(mut a) = extent(s, scale, all) else { return };
        // Join it with every area it touches, and those with what they touch then.
        while let Some(i) = areas.iter().position(|b| b.touches(&a)) {
            a = a.union(&areas.swap_remove(i));
        }
        areas.push(a);
        if areas.len() > 12 {
            let u = areas.iter().fold(areas[0], |u, a| u.union(a));
            areas = vec![u];
        }
    };
    // What was added or taken out moves the rest along: look for where both go on the same.
    const AHEAD: usize = 48;
    // When everything moved, as in scrolling, there is nothing to find: give up after a few.
    let mut lost = 0;
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            (i, j, lost) = (i + 1, j + 1, 0);
            continue;
        }
        let ahead = if lost < 4 { AHEAD } else { 1 };
        let again = (1..ahead).find_map(|d| (0..=d).map(|a| (a, d - a)).find(|&(a, b)| i + a < old.len() && j + b < new.len() && old[i + a] == new[j + b]));
        lost = if again.is_some() { 0 } else { lost + 1 };
        let (a, b) = again.unwrap_or((1, 1));
        old.iter().skip(i).take(a).for_each(&mut add);
        new.iter().skip(j).take(b).for_each(&mut add);
        (i, j) = (i + a, j + b);
    }
    areas
}

/// Focus is outlined only while the keyboard is used, as in Windows' own apps.
fn note_input_kind(ctx: &Context, events: &[Event]) {
    for e in events {
        let keyboard = match e {
            Event::Key { pressed: true, .. } | Event::AccessKitActionRequest(_) => true,
            Event::PointerButton { pressed: true, .. } => false,
            _ => continue,
        };
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("keyboard"), keyboard));
    }
}

/// The last input was the keyboard: show where it is.
pub fn keyboard_used(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp(egui::Id::unique("keyboard"))).unwrap_or(false)
}

/// Things may move.
pub fn motion(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp(egui::Id::unique("motion"))).unwrap_or(true)
}

/// Pictures of a window without a screen, for the tests (`GLIDE_UI_SHOTS=folder` keeps them).
#[cfg(test)]
pub(crate) mod shot {
    use super::*;

    pub struct Window {
        pub surface: Surface,
        pub size: (f32, f32),
        pub scale: f32,
        time: f64,
    }

    impl Window {
        pub fn new(palette: Palette, size: (f32, f32), scale: f32) -> Window {
            Window { surface: Surface::new(palette), size, scale, time: 0.0 }
        }

        /// One frame, `after` seconds later.
        pub fn frame(&mut self, after: f64, events: Vec<Event>, ui: impl FnMut(&mut Ui)) -> Output {
            self.time += after;
            self.surface.clock = Some(self.time);
            let px = |v: f32| (v * self.scale).round() as usize;
            let input = Input { width: px(self.size.0), height: px(self.size.1), scale: self.scale, focused: true, events };
            self.surface.frame(input, ui)
        }

        /// Where the control `id` was drawn.
        pub fn place(&self, id: egui::Id) -> egui::Rect {
            self.surface.ctx.read_response(id).expect("it is there").rect
        }

        /// Run until nothing moves.
        pub fn settle(&mut self, mut ui: impl FnMut(&mut Ui)) {
            for _ in 0..4 {
                self.frame(0.4, Vec::new(), &mut ui);
            }
        }

        /// What a screen reader is told: every control, in no order.
        pub fn described(&mut self, mut ui: impl FnMut(&mut Ui)) -> Vec<accesskit::Node> {
            self.surface.enable_accessibility();
            self.settle(&mut ui);
            self.frame(0.1, Vec::new(), &mut ui).tree.expect("it is described").nodes.into_iter().map(|(_, n)| n).collect()
        }

        pub fn save(&self, name: &str) {
            let Some(dir) = std::env::var_os("GLIDE_UI_SHOTS") else { return };
            let Some((w, h, ..)) = self.surface.shown else { return };
            let rgb: Vec<u8> = self.surface.pixels().iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
            let file = std::fs::File::create(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
            let mut e = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
            e.set_color(png::ColorType::Rgb);
            e.write_header().unwrap().write_image_data(&rgb).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::shot::Window;
    use crate::ui::theme::{Type, DARK, LIGHT};
    use egui::{pos2, Align2};

    /// Draws text in both palettes and checks that it reached the pixels.
    #[test]
    fn text_reaches_the_pixels() {
        for (name, p) in [("dark", DARK), ("light", LIGHT)] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let mut w = Window::new(p, (420.0, 230.0), scale);
                w.settle(|ui| {
                    let paint = ui.painter();
                    for (i, (t, s)) in [
                        (Type::Title, "Computers"),
                        (Type::Heading, "Add your first computer"),
                        (Type::Strong, "Studio Mac"),
                        (Type::Body, "studio.example.ts.net  ·  Paired with MacBook Pro"),
                        (Type::Label, "Add computer"),
                        (Type::Caption, "Last used 2 hours ago"),
                        (Type::Mono, "192.168.1.20:7421"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        paint.text(pos2(20.0, 28.0 + 29.0 * i as f32), Align2::LEFT_CENTER, s, t.font(), p.text);
                    }
                });
                let text = p.text;
                let want = 0xFF00_0000 | (text.r() as u32) << 16 | (text.g() as u32) << 8 | text.b() as u32;
                assert!(w.surface.pixels().iter().filter(|&&x| x == want).count() > 100, "{name} {scale}");
                w.save(&format!("text-{name}-{scale}"));
            }
        }
    }

    /// Things move, appear and overlap; painting only the changes ends in the same pixels as
    /// painting everything, and an unchanged frame paints nothing.
    #[test]
    fn a_partial_repaint_is_the_full_one() {
        let scene = |step: usize| {
            move |ui: &mut egui::Ui| {
                let p = ui.painter();
                let x = 10.0 + 7.3 * step as f32;
                p.rect_filled(egui::Rect::from_min_size(pos2(x, 12.0), egui::vec2(90.0, 40.0)), 9.0, DARK.accent.gamma_multiply(0.5));
                p.text(pos2(20.0, 30.0), Align2::LEFT_CENTER, "Studio Mac", Type::Strong.font(), DARK.text);
                if step.is_multiple_of(2) {
                    p.circle_filled(pos2(200.0, 60.0 + step as f32), 9.0, DARK.success);
                }
                p.text(pos2(120.0, 90.0), Align2::LEFT_CENTER, format!("{step} minutes ago"), Type::Caption.font(), DARK.muted);
            }
        };
        for scale in [1.0, 1.25, 1.5] {
            let mut one = Window::new(DARK, (260.0, 120.0), scale);
            one.settle(scene(0));
            for step in 1..12 {
                let out = one.frame(0.1, Vec::new(), scene(step));
                assert!(!out.changed.is_empty());
                assert!(one.frame(0.1, Vec::new(), scene(step)).changed.is_empty(), "nothing changed");
                let mut fresh = Window::new(DARK, (260.0, 120.0), scale);
                fresh.settle(scene(step));
                assert!(one.surface.pixels() == fresh.surface.pixels(), "step {step} at {scale}");
            }
        }
    }
}

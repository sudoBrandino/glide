//! A title bar, a shadow and edges to resize a window by, where the desktop leaves them to the program
//! (GNOME). They hang around the window's own surface, which keeps its size and its positions: what
//! is in the window doesn't know about them.

use crate::host::linux::wl::ShmBuffer;
use crate::linux::viewer::{steps, SCALE_ONE};
use crate::ui::caption::{Caption, Part};
use crate::ui::theme::Palette;
use crate::ui::title::Title;
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_region, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface};
use wayland_client::{Dispatch, QueueHandle};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, ResizeEdge, XdgToplevel};

/// All in logical units. The title bar is a little higher where that fills whole pixels.
const TITLE: i32 = 34;
const SHADOW: i32 = 24;
/// How far from the window its edges can be taken.
const GRAB: i32 = 10;
/// Two clicks this close (ms) maximize the window.
const DOUBLE_CLICK: u32 = 400;
pub const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;

/// The edges and corners, and in which direction from the window they are.
const EDGES: [(ResizeEdge, Shape, i32, i32); 8] = [
    (ResizeEdge::Top, Shape::NResize, 0, -1),
    (ResizeEdge::Bottom, Shape::SResize, 0, 1),
    (ResizeEdge::Left, Shape::WResize, -1, 0),
    (ResizeEdge::Right, Shape::EResize, 1, 0),
    (ResizeEdge::TopLeft, Shape::NwResize, -1, -1),
    (ResizeEdge::TopRight, Shape::NeResize, 1, -1),
    (ResizeEdge::BottomLeft, Shape::SwResize, -1, 1),
    (ResizeEdge::BottomRight, Shape::SeResize, 1, 1),
];

/// A surface beside the window.
struct Strip {
    surface: wl_surface::WlSurface,
    place: wl_subsurface::WlSubsurface,
    view: wp_viewport::WpViewport,
    /// The picture, and the one before, which the desktop may still read.
    pictures: [Option<ShmBuffer>; 2],
}

/// What the desktop says about the window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Look {
    pub active: bool,
    pub maximized: bool,
    pub full_screen: bool,
}

impl Look {
    /// From `xdg_toplevel.configure`.
    pub fn from_states(states: &[u8]) -> Look {
        let has = |s: xdg_toplevel::State| states.chunks_exact(4).any(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) == s as u32);
        Look { active: has(xdg_toplevel::State::Activated), maximized: has(xdg_toplevel::State::Maximized), full_screen: has(xdg_toplevel::State::Fullscreen) }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Over {
    Title,
    Edge(usize),
}

/// The Wayland objects a frame is made with.
pub struct Parts<'a> {
    pub compositor: &'a wl_compositor::WlCompositor,
    pub sub: &'a wl_subcompositor::WlSubcompositor,
    pub viewporter: &'a wp_viewporter::WpViewporter,
    pub shm: &'a wl_shm::WlShm,
    pub window: &'a wl_surface::WlSurface,
    pub xdg: &'a XdgSurface,
    pub toplevel: &'a XdgToplevel,
    pub seat: &'a wl_seat::WlSeat,
}

pub struct Frame {
    xdg: XdgSurface,
    toplevel: XdgToplevel,
    seat: wl_seat::WlSeat,
    shm: wl_shm::WlShm,
    title: Strip,
    edges: [Strip; 8],
    painter: Title,
    text: String,
    look: Look,
    /// The window without the frame.
    size: (i32, i32),
    scale: u32,
    /// What the title bar shows: its text, buttons, size and scale.
    shown: Option<(String, Look, Option<Part>, Option<Part>, i32, u32)>,
    shadow_shown: bool,
    over: Option<Over>,
    at: (f64, f64),
    hover: Option<Part>,
    down: Option<Part>,
    /// The title bar was pressed: moving the pointer now moves the window.
    pressed: Option<u32>,
    last_click: Option<u32>,
}

/// The title bar's height at `scale`.
fn title_height(scale: u32) -> i32 {
    let step = steps(scale).0 as i32;
    if step <= 10 { (TITLE + step - 1) / step * step } else { TITLE }
}

/// Place and size of an edge around a window of `size` whose title bar is `title` high.
fn edge_at((_, _, x, y): (ResizeEdge, Shape, i32, i32), size: (i32, i32), title: i32) -> ((i32, i32), (i32, i32)) {
    let along = |dir: i32, from: i32, len: i32| match dir {
        -1 => (from - SHADOW, SHADOW),
        0 => (from, len),
        _ => (from + len, SHADOW),
    };
    let ((x, w), (y, h)) = (along(x, 0, size.0), along(y, -title, size.1 + title));
    ((x, y), (w, h))
}

/// How dark the shadow is so far from the window.
fn shade(distance: f32) -> u8 {
    let left = (1.0 - distance / SHADOW as f32).clamp(0.0, 1.0);
    // The first unit is the window's outline.
    if distance < 1.0 { 110 } else { (70.0 * left * left) as u8 }
}

impl Frame {
    pub fn new<S>(p: Parts, palette: Palette, text: &str, qh: &QueueHandle<S>) -> Result<Frame, String>
    where
        S: Dispatch<wl_surface::WlSurface, ()>
            + Dispatch<wl_subsurface::WlSubsurface, ()>
            + Dispatch<wp_viewport::WpViewport, ()>
            + Dispatch<wl_region::WlRegion, ()>
            + Dispatch<wl_shm_pool::WlShmPool, ()>
            + Dispatch<wl_buffer::WlBuffer, ()>
            + 'static,
    {
        // They follow the window's own changes, so that they move together with it.
        let strip = || {
            let surface = p.compositor.create_surface(qh, ());
            let place = p.sub.get_subsurface(&surface, p.window, qh, ());
            Strip { view: p.viewporter.get_viewport(&surface, qh, ()), surface, place, pictures: [None, None] }
        };
        let mut edges = EDGES.map(|_| strip());
        for (e, &(_, _, x, y)) in edges.iter_mut().zip(&EDGES) {
            // One unit is a pixel: a shadow has nothing to blur. Three pixels along the edge, because a
            // stretched picture's own ends can fade.
            let len = |dir: i32| if dir == 0 { 3 } else { SHADOW };
            let (w, h) = (len(x), len(y));
            let mut b = ShmBuffer::new(p.shm, qh, w as u32, h as u32, wl_shm::Format::Argb8888)?;
            let away = |dir: i32, at: i32| match dir {
                0 => 0.0,
                -1 => (SHADOW - 1 - at) as f32,
                _ => at as f32,
            };
            for (i, px) in b.pixels_mut().chunks_exact_mut(4).enumerate() {
                let (dx, dy) = (away(x, i as i32 % w), away(y, i as i32 / w));
                px.copy_from_slice(&[0, 0, 0, shade(dx.hypot(dy))]);
            }
            e.pictures[0] = Some(b);
        }
        Ok(Frame {
            xdg: p.xdg.clone(),
            toplevel: p.toplevel.clone(),
            seat: p.seat.clone(),
            shm: p.shm.clone(),
            title: strip(),
            edges,
            painter: Title::new(palette),
            text: text.into(),
            look: Look::default(),
            size: (0, 0),
            scale: SCALE_ONE,
            shown: None,
            shadow_shown: false,
            over: None,
            at: (0.0, 0.0),
            hover: None,
            down: None,
            pressed: None,
            last_click: None,
        })
    }

    /// How much higher than its contents the window is.
    pub fn height(&self, scale: u32) -> i32 {
        if self.look.full_screen { 0 } else { title_height(scale) }
    }

    pub fn set_look(&mut self, look: Look) {
        self.look = look;
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.painter.set_palette(palette);
        self.shown = None;
    }

    pub fn set_text(&mut self, text: &str) {
        self.text = text.into();
    }

    /// Puts everything around a window whose contents have `size`. Takes effect with the window's next
    /// commit.
    pub fn arrange<S>(&mut self, size: (i32, i32), scale: u32, compositor: &wl_compositor::WlCompositor, qh: &QueueHandle<S>) -> Result<(), String>
    where
        S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + Dispatch<wl_region::WlRegion, ()> + 'static,
    {
        (self.size, self.scale) = (size, scale);
        let title = self.height(scale);
        self.xdg.set_window_geometry(0, -title, size.0.max(1), (size.1 + title).max(1));
        let shadow = !self.look.maximized && !self.look.full_screen;
        for (e, about) in self.edges.iter().zip(EDGES) {
            if shadow {
                let ((x, y), (w, h)) = edge_at(about, size, title);
                e.place.set_position(x, y);
                e.view.set_source(if about.2 == 0 { 1.0 } else { 0.0 }, if about.3 == 0 { 1.0 } else { 0.0 }, if about.2 == 0 { 1.0 } else { SHADOW as f64 }, if about.3 == 0 { 1.0 } else { SHADOW as f64 });
                e.view.set_destination(w.max(1), h.max(1));
                // Only what is near the window takes the pointer.
                let near = |dir: i32, len: i32| match dir {
                    -1 => (SHADOW - GRAB, GRAB),
                    0 => (0, len),
                    _ => (0, GRAB),
                };
                let ((x, w), (y, h)) = (near(about.2, w), near(about.3, h));
                let region = compositor.create_region(qh, ());
                region.add(x, y, w, h);
                e.surface.set_input_region(Some(&region));
                region.destroy();
            }
            if shadow != self.shadow_shown {
                e.surface.attach(e.pictures[0].as_ref().filter(|_| shadow).map(|b| &b.buffer), 0, 0);
                e.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            }
            e.surface.commit();
        }
        self.shadow_shown = shadow;
        self.draw(qh)
    }

    /// Draws the title bar if it has changed. True = the window has to commit.
    fn draw<S>(&mut self, qh: &QueueHandle<S>) -> Result<(), String>
    where
        S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
    {
        let t = &mut self.title;
        let title = if self.look.full_screen { 0 } else { title_height(self.scale) };
        if title == 0 {
            if self.shown.take().is_some() {
                t.surface.attach(None, 0, 0);
                t.surface.commit();
            }
            return Ok(());
        }
        let now = (self.text.clone(), self.look, self.hover, self.down, self.size.0, self.scale);
        if self.shown.as_ref() == Some(&now) {
            return Ok(());
        }
        let factor = self.scale as f64 / SCALE_ONE as f64;
        let (w, h) = (self.size.0.max(1) as f64 * factor, title as f64 * factor);
        let px = (w.ceil() as u32, h.ceil() as u32);
        let mut b = ShmBuffer::new(&self.shm, qh, px.0, px.1, wl_shm::Format::Xrgb8888)?;
        let pixels = self.painter.draw(&self.text, &caption(self.look, self.hover, self.down), px, factor as f32);
        for (px, to) in pixels.iter().zip(b.pixels_mut().chunks_exact_mut(4)) {
            to.copy_from_slice(&px.to_le_bytes());
        }
        t.place.set_position(0, -title);
        t.view.set_source(0.0, 0.0, w, h);
        t.view.set_destination(self.size.0.max(1), title);
        t.surface.attach(Some(&b.buffer), 0, 0);
        t.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        t.surface.commit();
        t.pictures.rotate_right(1);
        t.pictures[0] = Some(b);
        self.shown = Some(now);
        Ok(())
    }

    /// Draws again what the pointer or a new text has changed.
    pub fn refresh<S>(&mut self, window: &wl_surface::WlSurface, qh: &QueueHandle<S>)
    where
        S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
    {
        // Without a picture the title bar stays as it was.
        if self.size.0 > 0 && self.draw(qh).is_ok() {
            window.commit();
        }
    }

    /// The pointer came over `surface`. Some = that belongs to the frame, and the pointer's look there.
    pub fn enter(&mut self, surface: &wl_surface::WlSurface, x: f64, y: f64) -> Option<Shape> {
        let over = if *surface == self.title.surface { Over::Title } else { Over::Edge(self.edges.iter().position(|e| e.surface == *surface)?) };
        self.over = Some(over);
        self.moved(x, y);
        Some(match over {
            Over::Title => Shape::Default,
            Over::Edge(i) => EDGES[i].1,
        })
    }

    /// It is over the frame.
    pub fn has_pointer(&self) -> bool {
        self.over.is_some()
    }

    pub fn leave(&mut self) {
        (self.over, self.hover, self.down, self.pressed) = (None, None, None, None);
    }

    pub fn moved(&mut self, x: f64, y: f64) {
        self.at = (x, y);
        self.hover = match self.over {
            Some(Over::Title) => caption(self.look, None, None).at(egui::pos2(x as f32, y as f32), self.size.0 as f32),
            _ => None,
        };
        if let Some(serial) = self.pressed.take() {
            // From here on the desktop moves it, and keeps the pointer until the button is up.
            self.toplevel._move(&self.seat, serial);
            self.last_click = None;
        }
    }

    /// A button over the frame, `time` in ms. True = the window should close.
    pub fn button(&mut self, serial: u32, button: u32, down: bool, time: u32) -> bool {
        match (self.over, button, down) {
            (Some(Over::Edge(i)), LEFT, true) => self.toplevel.resize(&self.seat, serial, EDGES[i].0),
            (Some(Over::Title), LEFT, true) if self.hover.is_some() => self.down = self.hover,
            (Some(Over::Title), LEFT, true) => {
                if self.last_click.take().is_some_and(|t| time.wrapping_sub(t) < DOUBLE_CLICK) {
                    self.maximize();
                } else {
                    (self.pressed, self.last_click) = (Some(serial), Some(time));
                }
            }
            (Some(Over::Title), RIGHT, true) => self.toplevel.show_window_menu(&self.seat, serial, self.at.0 as i32, self.at.1 as i32),
            (_, LEFT, false) => {
                self.pressed = None;
                match self.down.take().filter(|&p| self.hover == Some(p)) {
                    Some(Part::Minimize) => self.toplevel.set_minimized(),
                    Some(Part::Maximize) => self.maximize(),
                    Some(Part::Close) => return true,
                    None => {}
                }
            }
            _ => {}
        }
        false
    }

    fn maximize(&self) {
        if self.look.maximized {
            self.toplevel.unset_maximized();
        } else {
            self.toplevel.set_maximized();
        }
    }
}

fn caption(look: Look, hover: Option<Part>, down: Option<Part>) -> Caption {
    Caption { parts: vec![Part::Minimize, Part::Maximize, Part::Close], maximized: look.maximized, active: look.active, hover, down }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_bar_fills_whole_pixels() {
        for scale in [120, 150, 180, 210, 240] {
            let px = title_height(scale) as f64 * scale as f64 / 120.0;
            assert_eq!(px.fract(), 0.0, "at {scale}");
            assert!((34..=40).contains(&title_height(scale)));
        }
    }

    /// The frame goes all the way around, without gaps and without covering the window.
    #[test]
    fn edges_surround_the_window() {
        let covers = |x: i32, y: i32| {
            EDGES.iter().filter(|e| {
                let ((left, top), (w, h)) = edge_at(**e, (400, 300), 34);
                (left..left + w).contains(&x) && (top..top + h).contains(&y)
            }).count()
        };
        for x in -SHADOW..400 + SHADOW {
            for y in -34 - SHADOW..300 + SHADOW {
                let inside = (0..400).contains(&x) && (-34..300).contains(&y);
                assert_eq!(covers(x, y), usize::from(!inside), "{x} {y}");
            }
        }
    }

    #[test]
    fn reads_what_the_desktop_says() {
        let states: Vec<u8> = [xdg_toplevel::State::Maximized as u32, xdg_toplevel::State::Activated as u32].iter().flat_map(|s| s.to_ne_bytes()).collect();
        assert_eq!(Look::from_states(&states), Look { active: true, maximized: true, full_screen: false });
        assert_eq!(Look::from_states(&[]), Look::default());
    }

    #[test]
    fn the_shadow_fades() {
        let all: Vec<u8> = (0..=SHADOW).map(|d| shade(d as f32)).collect();
        assert!(all.is_sorted_by(|a, b| a >= b) && all[SHADOW as usize] == 0, "{all:?}");
    }
}

//! Glide's own window on a Wayland desktop: what `ui` draws, and what the user does in it. It belongs
//! to the desktop like any other window: its shortcuts, layout, theme and scale stay the desktop's. (A
//! session's window is `linux::viewer::window`.)

use super::typing::{Typed, Typing};
use crate::host::linux::clipboard;
use crate::host::linux::wl::{self, ShmBuffer, Wake};
use crate::linux::frame::{Frame, Look, Parts};
use crate::linux::viewer::window::on_frame;
use crate::linux::viewer::{pixels, APP_ID, SCALE_ONE};
use crate::ui::raster::Area;
use crate::ui::surface::{Input, Output, Surface};
use crate::ui::theme::Palette;
use egui::{pos2, vec2, CursorIcon, Event, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, TouchPhase, Ui};
use std::os::fd::AsFd;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wayland_client::backend::ObjectId;
use wayland_client::globals::{registry_queue_init, BindError, GlobalListContents};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_keyboard, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::cursor_shape::v1::client::{wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1};
use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};
use wayland_protocols::xdg::decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

/// Until the desktop says otherwise (logical units).
const FIRST_SIZE: (i32, i32) = (980, 680);
const LEAST_SIZE: (i32, i32) = (520, 420);
/// How long the desktop may take to show a new window, and to tell its scale (some never do).
const OPEN_LIMIT: Duration = Duration::from_secs(5);
const SCALE_LIMIT: Duration = Duration::from_millis(300);
/// The least time between two pictures when nothing says that the last one was shown.
const FRAME: Duration = Duration::from_millis(8);
/// How far a notch of the wheel moves what is in the window.
const NOTCH: f32 = 48.0;
/// The most text that is pasted, and how long the app it comes from may take.
const PASTE_MAX: usize = 64 << 10;
const PASTE_LIMIT: Duration = Duration::from_secs(3);
/// The desktop may still read a picture while the next one is drawn.
const BUFFERS: usize = 3;

type Shape = wp_cursor_shape_device_v1::Shape;

struct State {
    compositor: wl_compositor::WlCompositor,
    surface: wl_surface::WlSurface,
    /// Where the desktop puts none around windows (GNOME).
    frame: Option<Frame>,
    size: (i32, i32),
    scale: u32,
    /// The desktop has given the window its first size, and told the scale.
    shown: bool,
    scaled: bool,
    /// It has had a picture.
    drawn: bool,
    asked: Option<(i32, i32)>,
    close: bool,
    focused: bool,
    /// Waiting to hear that the last picture was shown. A window that can't be seen isn't told, and
    /// isn't drawn.
    waiting: bool,
    released: Vec<ObjectId>,
    events: Vec<Event>,
    paste: bool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    typing: Typing,
    pointer: Option<wl_pointer::WlPointer>,
    at: Pos2,
    shapes: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    shape: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    entered: Option<u32>,
    look_lost: bool,
    wheel: (i32, i32),
    swipe: (f64, f64),
    /// Of the last key or click: what the desktop wants to see for some requests.
    serial: u32,
    offer: Option<wl_data_offer::WlDataOffer>,
    token: Option<String>,
}

struct Buffer {
    shm: ShmBuffer,
    busy: bool,
    /// What changed since it was drawn.
    stale: Vec<Area>,
}

pub struct Window {
    q: EventQueue<State>,
    st: State,
    conn: Connection,
    shm: wl_shm::WlShm,
    surface: wl_surface::WlSurface,
    view: wp_viewport::WpViewport,
    seat: wl_seat::WlSeat,
    data: Option<(wl_data_device_manager::WlDataDeviceManager, wl_data_device::WlDataDevice)>,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
    ui: Surface,
    /// The user's text size.
    pub text: f32,
    buffers: Vec<Buffer>,
    /// Drawn, and not given to the desktop yet.
    changed: Vec<Area>,
    /// Draw it even if nothing happened.
    dirty: bool,
    due: Option<Instant>,
    cursor: CursorIcon,
}

fn need<T>(what: &str, r: Result<T, BindError>) -> Result<T, String> {
    r.map_err(|e| format!("this desktop can't show Glide's window: {what}: {e}"))
}

/// The other system's name for a pointer's look.
fn shape(c: CursorIcon) -> Option<Shape> {
    Some(match c {
        CursorIcon::None => return None,
        CursorIcon::PointingHand => Shape::Pointer,
        CursorIcon::Text => Shape::Text,
        CursorIcon::NotAllowed => Shape::NotAllowed,
        CursorIcon::Wait => Shape::Wait,
        CursorIcon::Progress => Shape::Progress,
        CursorIcon::Grab => Shape::Grab,
        CursorIcon::Grabbing => Shape::Grabbing,
        CursorIcon::ResizeHorizontal | CursorIcon::ResizeColumn => Shape::EwResize,
        CursorIcon::ResizeVertical | CursorIcon::ResizeRow => Shape::NsResize,
        _ => Shape::Default,
    })
}

/// Copies `areas` of a picture `width` wide into a buffer of the same size.
fn copy(from: &[u32], width: usize, to: &mut [u8], areas: &[Area]) {
    for a in areas {
        for y in a.y0..a.y1 {
            let row = y * width;
            let (from, to) = (&from[row + a.x0..row + a.x1], &mut to[(row + a.x0) * 4..(row + a.x1) * 4]);
            from.iter().zip(to.chunks_exact_mut(4)).for_each(|(p, t)| t.copy_from_slice(&p.to_ne_bytes()));
        }
    }
}

impl Window {
    /// Opens it and waits until its size is known. It has no picture until the first `draw`.
    pub fn open(title: &str, palette: Palette) -> Result<Window, String> {
        let conn = wl::connect()?;
        let (globals, mut q) = registry_queue_init::<State>(&conn).map_err(|e| format!("no Wayland desktop: {e}"))?;
        let qh = q.handle();
        let compositor: wl_compositor::WlCompositor = need("wl_compositor", globals.bind(&qh, 4..=6, ()))?;
        let shm: wl_shm::WlShm = need("wl_shm", globals.bind(&qh, 1..=1, ()))?;
        let shell: xdg_wm_base::XdgWmBase = need("xdg_wm_base", globals.bind(&qh, 1..=6, ()))?;
        let viewporter: wp_viewporter::WpViewporter = need("wp_viewporter", globals.bind(&qh, 1..=1, ()))?;
        let seat: wl_seat::WlSeat = need("wl_seat", globals.bind(&qh, 5..=9, ()))?;
        let surface = compositor.create_surface(&qh, ());
        let view = viewporter.get_viewport(&surface, &qh, ());
        let xdg = shell.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(APP_ID.into());
        toplevel.set_title(title.into());
        let frame = match globals.bind::<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, _, _>(&qh, 1..=1, ()) {
            Ok(d) => {
                d.get_toplevel_decoration(&toplevel, &qh, ()).set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
                None
            }
            Err(_) => {
                let sub: wl_subcompositor::WlSubcompositor = need("wl_subcompositor", globals.bind(&qh, 1..=1, ()))?;
                let parts = Parts { compositor: &compositor, sub: &sub, viewporter: &viewporter, shm: &shm, window: &surface, xdg: &xdg, toplevel: &toplevel, seat: &seat };
                Some(Frame::new(parts, palette, title, &qh)?)
            }
        };
        toplevel.set_min_size(LEAST_SIZE.0, LEAST_SIZE.1 + frame.as_ref().map_or(0, |f| f.height(SCALE_ONE)));
        let fractional: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
        if let Some(f) = &fractional {
            f.get_fractional_scale(&surface, &qh, ());
        }
        let data = globals.bind::<wl_data_device_manager::WlDataDeviceManager, _, _>(&qh, 1..=3, ()).ok().map(|m| {
            let d = m.get_data_device(&seat, &qh, ());
            (m, d)
        });
        let mut st = State {
            compositor,
            surface: surface.clone(),
            frame,
            size: FIRST_SIZE,
            scale: SCALE_ONE,
            shown: false,
            scaled: fractional.is_none(),
            drawn: false,
            asked: None,
            close: false,
            focused: false,
            waiting: false,
            released: Vec::new(),
            events: Vec::new(),
            paste: false,
            keyboard: None,
            typing: Typing::new(),
            pointer: None,
            at: Pos2::ZERO,
            shapes: globals.bind(&qh, 1..=1, ()).ok(),
            shape: None,
            entered: None,
            look_lost: false,
            wheel: (0, 0),
            swipe: (0.0, 0.0),
            serial: 0,
            offer: None,
            token: None,
        };
        // The first commit asks for the size; only after the answer the window may have a picture.
        surface.commit();
        wl::wait_until(&mut q, &mut st, OPEN_LIMIT, "a new window", |s| s.shown)?;
        let _ = wl::wait_until(&mut q, &mut st, SCALE_LIMIT, "its scale", |s| s.scaled);
        let activation = globals.bind(&qh, 1..=1, ()).ok();
        Ok(Window { q, st, conn, shm, surface, view, seat, data, activation, ui: Surface::new(palette), text: 1.0, buffers: Vec::new(), changed: Vec::new(), dirty: true, due: None, cursor: CursorIcon::Default })
    }

    /// Waits up to `limit`, or until something happened, here or through `wake`. Err = the desktop is
    /// gone.
    pub fn wait(&mut self, limit: Duration, wake: &Wake) -> Result<(), String> {
        let now = Instant::now();
        let drawing = self.due.filter(|_| !self.st.waiting).map(|d| d.saturating_duration_since(now));
        let until = [Some(limit), self.st.typing.due_in(now), drawing].into_iter().flatten().min().unwrap_or(limit);
        if !self.ready(now) {
            wl::wait(&mut self.q, &mut self.st, until, Some(wake))?;
        }
        let again = self.st.typing.repeat(Instant::now());
        self.st.typed(again);
        for id in std::mem::take(&mut self.st.released) {
            self.buffers.iter_mut().filter(|b| b.shm.buffer.id() == id).for_each(|b| b.busy = false);
        }
        self.show()
    }

    /// The user wants it closed.
    pub fn closed(&self) -> bool {
        self.st.close
    }

    pub fn focused(&self) -> bool {
        self.st.focused
    }

    /// What it shows changed.
    pub fn redraw(&mut self) {
        self.dirty = true;
    }

    pub fn set_looks(&mut self, palette: Palette, text: f32, motion: bool) {
        self.ui.set_palette(palette);
        if let Some(f) = &mut self.st.frame {
            f.set_palette(palette);
            f.refresh(&self.surface, &self.q.handle());
        }
        self.ui.set_motion(motion);
        self.text = text;
        self.dirty = true;
    }

    /// Nothing of the page before has the keyboard on the next one.
    pub fn forget_focus(&mut self) {
        self.ui.ctx.memory_mut(|m| m.stop_text_input());
        self.dirty = true;
    }

    fn ready(&self, now: Instant) -> bool {
        !self.st.waiting && self.changed.is_empty() && (self.dirty || !self.st.events.is_empty() || self.due.is_some_and(|d| d <= now))
    }

    /// Draws it with `ui` if there is a reason to and it can be seen.
    pub fn draw(&mut self, ui: impl FnMut(&mut Ui)) -> Result<Option<Output>, String> {
        let now = Instant::now();
        if !self.ready(now) {
            return Ok(None);
        }
        (self.dirty, self.due) = (false, None);
        let (w, h) = pixels(self.st.size, self.st.scale);
        let mut events = std::mem::take(&mut self.st.events);
        // Its place is in logical units; the pages' own are larger with larger text.
        let text = self.text;
        events.iter_mut().for_each(|e| match e {
            Event::PointerMoved(p) | Event::PointerButton { pos: p, .. } => *p = pos2(p.x / text, p.y / text),
            _ => {}
        });
        let input = Input { width: w as usize, height: h as usize, scale: self.st.scale as f32 / SCALE_ONE as f32 * text, focused: self.st.focused, events };
        let out = self.ui.frame(input, ui);
        self.due = out.repaint.map(|d| now + d.max(FRAME));
        self.changed.extend(&out.changed);
        self.buffers.iter_mut().for_each(|b| b.stale.extend(&out.changed));
        if std::mem::replace(&mut self.cursor, out.cursor) != out.cursor {
            self.st.look_lost = true;
        }
        self.show()?;
        if let Some(t) = &out.copy {
            self.copy(t);
        }
        self.st.paste |= out.paste;
        Ok(Some(out))
    }

    /// Gives the desktop what was drawn, once it takes a new picture.
    fn show(&mut self) -> Result<(), String> {
        if std::mem::take(&mut self.st.look_lost) {
            if let (Some(serial), Some(pointer)) = (self.st.entered, &self.st.pointer) {
                match (shape(self.cursor), &self.st.shape) {
                    (Some(s), Some(d)) => d.set_shape(serial, s),
                    (None, _) => pointer.set_cursor(serial, None, 0, 0),
                    _ => {}
                }
            }
        }
        let (width, height) = self.ui.size();
        if self.changed.is_empty() || self.st.waiting || width == 0 {
            return Ok(());
        }
        let (w, h) = (width as u32, height as u32);
        self.buffers.retain(|b| b.busy || (b.shm.width, b.shm.height) == (w, h));
        let free = self.buffers.iter().position(|b| !b.busy);
        let i = match free {
            Some(i) => i,
            None if self.buffers.len() < BUFFERS => {
                let shm = ShmBuffer::new(&self.shm, &self.q.handle(), w, h, wl_shm::Format::Xrgb8888)?;
                self.buffers.push(Buffer { shm, busy: false, stale: vec![Area { x0: 0, y0: 0, x1: width, y1: height }] });
                self.buffers.len() - 1
            }
            // One comes back soon.
            None => return Ok(()),
        };
        let b = &mut self.buffers[i];
        copy(self.ui.pixels(), width, b.shm.pixels_mut(), &clipped(std::mem::take(&mut b.stale), width, height));
        b.busy = true;
        self.surface.attach(Some(&b.shm.buffer), 0, 0);
        for a in clipped(std::mem::take(&mut self.changed), width, height) {
            self.surface.damage_buffer(a.x0 as i32, a.y0 as i32, (a.x1 - a.x0) as i32, (a.y1 - a.y0) as i32);
        }
        self.view.set_destination(self.st.size.0, self.st.size.1);
        self.surface.frame(&self.q.handle(), ());
        (self.st.waiting, self.st.drawn) = (true, true);
        self.surface.commit();
        Ok(())
    }

    /// Puts text on the clipboard. False: this desktop has none for us.
    pub fn copy(&mut self, text: &str) -> bool {
        let Some((manager, device)) = &self.data else { return false };
        let source = manager.create_data_source(&self.q.handle(), Arc::<str>::from(text));
        clipboard::TEXT.iter().for_each(|t| source.offer(t.to_string()));
        device.set_selection(Some(&source), self.st.serial);
        true
    }

    /// Whether the clipboard's text is wanted. `to` gets it, on another thread, if there is any.
    pub fn paste(&mut self, to: impl FnOnce(String) + Send + 'static) {
        if !std::mem::take(&mut self.st.paste) {
            return;
        }
        let Some(offer) = &self.st.offer else { return };
        let types = offer.data::<Types>().map(|t| t.lock().unwrap().clone()).unwrap_or_default();
        let Some(mime) = clipboard::TEXT.iter().find(|t| types.iter().any(|m| m == *t)) else { return };
        let Ok((from, w)) = std::io::pipe() else { return };
        offer.receive(mime.to_string(), w.as_fd());
        drop(w);
        // It may come from this very window, which goes on meanwhile.
        let _ = self.conn.flush();
        std::thread::spawn(move || match clipboard::read(from, PASTE_MAX, PASTE_LIMIT, &AtomicBool::new(false)) {
            Ok(t) => to(String::from_utf8_lossy(&t).trim_matches(['\r', '\n']).to_string()),
            Err(e) => crate::viewer_log!("not pasted: {e}"),
        });
    }

    pub fn event(&mut self, e: Event) {
        self.st.events.push(e);
    }

    /// What the desktop gives a program that may bring a window to the front: because the user just
    /// did something here.
    pub fn token(&mut self) -> Option<String> {
        let t = self.activation.as_ref()?.get_activation_token(&self.q.handle(), ());
        t.set_serial(self.st.serial, &self.seat);
        t.set_surface(&self.surface);
        t.commit();
        self.st.token = None;
        let _ = wl::wait_until(&mut self.q, &mut self.st, SCALE_LIMIT, "a token", |s| s.token.is_some());
        t.destroy();
        self.st.token.take()
    }

    /// To the front, as far as the desktop lets it.
    pub fn bring_forward(&mut self, token: Option<String>) {
        let token = token.or_else(|| self.token());
        if let (Some(a), Some(t)) = (&self.activation, token) {
            a.activate(t, &self.surface);
        }
    }
}

/// `areas` as far as they are in a picture of this size: it may have become smaller since.
fn clipped(areas: Vec<Area>, width: usize, height: usize) -> Vec<Area> {
    let cut = |a: Area| Area { x0: a.x0, y0: a.y0, x1: a.x1.min(width), y1: a.y1.min(height) };
    areas.into_iter().map(cut).filter(|a| a.x0 < a.x1 && a.y0 < a.y1).collect()
}

impl State {
    fn typed(&mut self, all: Vec<Typed>) {
        for t in all {
            match t {
                Typed::Event(e) => self.events.push(e),
                Typed::Paste => self.paste = true,
            }
        }
    }

    fn resize(&mut self, size: (i32, i32), scale: u32, qh: &QueueHandle<Self>) {
        if let Some(Err(e)) = self.frame.as_mut().map(|f| f.arrange(size, scale, &self.compositor, qh)) {
            crate::viewer_log!("no title bar: {e}");
        }
        if (self.size, self.scale) != (size, scale) {
            (self.size, self.scale) = (size, scale);
            // At once: the desktop waits for it, whether it has shown the last picture or not.
            self.waiting = false;
            self.events.push(Event::ModifiersChanged(self.typing.modifiers()));
        } else if self.drawn && self.frame.is_some() {
            // Only the title bar changed. It is shown with the window.
            self.surface.commit();
        }
    }

    fn scroll(&mut self, unit: MouseWheelUnit, x: f32, y: f32) {
        let modifiers = self.typing.modifiers();
        self.events.push(Event::MouseWheel { unit, delta: vec2(x, y), phase: TouchPhase::Move, source: MouseWheelSource::Unknown, modifiers });
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(_: &mut Self, w: &xdg_wm_base::XdgWmBase, ev: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            w.pong(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(s: &mut Self, _: &xdg_toplevel::XdgToplevel, ev: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            xdg_toplevel::Event::Configure { width, height, states } => {
                s.asked = (width > 0 && height > 0).then_some((width, height));
                if let Some(f) = &mut s.frame {
                    f.set_look(Look::from_states(&states));
                }
            }
            xdg_toplevel::Event::Close => s.close = true,
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(s: &mut Self, x: &xdg_surface::XdgSurface, ev: xdg_surface::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            x.ack_configure(serial);
            s.shown = true;
            // The desktop counts the title bar in.
            let title = s.frame.as_ref().map_or(0, |f| f.height(s.scale));
            s.resize(s.asked.map_or(s.size, |(w, h)| (w, (h - title).max(1))), s.scale, qh);
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for State {
    fn event(s: &mut Self, _: &wp_fractional_scale_v1::WpFractionalScaleV1, ev: wp_fractional_scale_v1::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            s.scaled = true;
            s.resize(s.size, scale.max(1), qh);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(s: &mut Self, _: &wl_callback::WlCallback, ev: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = ev {
            s.waiting = false;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(s: &mut Self, b: &wl_buffer::WlBuffer, ev: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = ev {
            s.released.push(b.id());
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(s: &mut Self, seat: &wl_seat::WlSeat, ev: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = ev else { return };
        let (keyboard, pointer) = (c.contains(wl_seat::Capability::Keyboard), c.contains(wl_seat::Capability::Pointer));
        if keyboard && s.keyboard.is_none() {
            s.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if let Some(k) = s.keyboard.take_if(|_| !keyboard) {
            k.release();
        }
        if pointer && s.pointer.is_none() {
            let p = seat.get_pointer(qh, ());
            s.shape = s.shapes.as_ref().map(|m| m.get_pointer(&p, qh, ()));
            s.pointer = Some(p);
        }
        if let Some(p) = s.pointer.take_if(|_| !pointer) {
            if let Some(d) = s.shape.take() {
                d.destroy();
            }
            p.release();
            s.entered = None;
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(s: &mut Self, _: &wl_keyboard::WlKeyboard, ev: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wl_keyboard::{Event as E, KeyState};
        match ev {
            E::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } => s.typing.keymap(fd, size as usize),
            // Keys held at that moment belong to what came before.
            E::Enter { serial, .. } => {
                (s.focused, s.serial) = (true, serial);
                s.events.push(Event::WindowFocused(true));
            }
            E::Leave { .. } => {
                s.focused = false;
                s.typing.reset();
                s.events.push(Event::WindowFocused(false));
            }
            E::Key { serial, key, state: WEnum::Value(KeyState::Pressed), .. } => {
                s.serial = serial;
                let all = s.typing.press(key, Instant::now());
                s.typed(all);
            }
            E::Key { key, state: WEnum::Value(KeyState::Released), .. } => {
                let all = s.typing.release(key);
                s.typed(all);
            }
            E::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                s.typing.locks((mods_depressed, mods_latched, mods_locked), group);
                s.events.push(Event::ModifiersChanged(s.typing.modifiers()));
            }
            E::RepeatInfo { rate, delay } => (s.typing.rate, s.typing.delay) = (rate.max(0) as u32, Duration::from_millis(delay.max(0) as u64)),
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(s: &mut Self, _: &wl_pointer::WlPointer, ev: wl_pointer::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        use wl_pointer::{Axis, ButtonState, Event as E};
        if let Some(f) = &mut s.frame {
            if on_frame(f, s.shape.as_ref(), &ev) {
                if let E::Button { serial, time, button, state: WEnum::Value(state) } = ev {
                    s.close |= f.button(serial, button, state == ButtonState::Pressed, time);
                }
                return f.refresh(&s.surface, qh);
            }
        }
        match ev {
            E::Enter { serial, surface_x, surface_y, .. } => {
                (s.entered, s.look_lost) = (Some(serial), true);
                s.at = pos2(surface_x as f32, surface_y as f32);
                s.events.push(Event::PointerMoved(s.at));
            }
            E::Leave { .. } => {
                s.entered = None;
                s.events.push(Event::PointerGone);
            }
            E::Motion { surface_x, surface_y, .. } => {
                s.at = pos2(surface_x as f32, surface_y as f32);
                // Only the last position counts.
                s.events.pop_if(|e| matches!(e, Event::PointerMoved(_)));
                s.events.push(Event::PointerMoved(s.at));
            }
            // BTN_LEFT, RIGHT, MIDDLE.
            E::Button { serial, button: b @ 0x110..=0x112, state: WEnum::Value(state), .. } => {
                s.serial = serial;
                let button = [PointerButton::Primary, PointerButton::Secondary, PointerButton::Middle][(b - 0x110) as usize];
                s.events.push(Event::PointerButton { pos: s.at, button, pressed: state == ButtonState::Pressed, modifiers: s.typing.modifiers() });
            }
            // Wayland's down is positive, the page's up.
            E::AxisValue120 { axis: WEnum::Value(axis), value120 } => match axis {
                Axis::HorizontalScroll => s.wheel.0 -= value120,
                _ => s.wheel.1 -= value120,
            },
            // Older desktops: whole notches.
            E::AxisDiscrete { axis: WEnum::Value(axis), discrete } => match axis {
                Axis::HorizontalScroll => s.wheel.0 -= discrete.saturating_mul(120),
                _ => s.wheel.1 -= discrete.saturating_mul(120),
            },
            E::Axis { axis: WEnum::Value(axis), value, .. } => match axis {
                Axis::HorizontalScroll => s.swipe.0 -= value,
                _ => s.swipe.1 -= value,
            },
            E::Frame => {
                let (wheel, swipe) = (std::mem::take(&mut s.wheel), std::mem::take(&mut s.swipe));
                if wheel != (0, 0) {
                    s.scroll(MouseWheelUnit::Point, wheel.0 as f32 / 120.0 * NOTCH, wheel.1 as f32 / 120.0 * NOTCH);
                } else if swipe != (0.0, 0.0) {
                    s.scroll(MouseWheelUnit::Point, swipe.0 as f32, swipe.1 as f32);
                }
            }
            _ => {}
        }
    }
}

/// What the clipboard's content is offered as.
type Types = Mutex<Vec<String>>;

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(s: &mut Self, _: &wl_data_device::WlDataDevice, ev: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = std::mem::replace(&mut s.offer, id) {
                    old.destroy();
                }
            }
            // Nothing can be dropped here.
            wl_data_device::Event::Enter { serial, id: Some(o), .. } => {
                o.accept(serial, None);
                o.destroy();
            }
            _ => {}
        }
    }
    event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, Types::default()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, Types> for State {
    fn event(_: &mut Self, _: &wl_data_offer::WlDataOffer, ev: wl_data_offer::Event, types: &Types, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_data_offer::Event::Offer { mime_type } = ev {
            let mut t = types.lock().unwrap();
            // Far more than any app offers.
            if t.len() < 1000 {
                t.push(mime_type);
            }
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, Arc<str>> for State {
    fn event(_: &mut Self, source: &wl_data_source::WlDataSource, ev: wl_data_source::Event, text: &Arc<str>, _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_data_source::Event::Send { fd, .. } => {
                let text = text.clone();
                std::thread::spawn(move || clipboard::write(text.as_bytes(), fd));
            }
            // Something else was copied.
            wl_data_source::Event::Cancelled => source.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for State {
    fn event(s: &mut Self, _: &xdg_activation_token_v1::XdgActivationTokenV1, ev: xdg_activation_token_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_activation_token_v1::Event::Done { token } = ev {
            s.token = Some(token);
        }
    }
}

delegate_noop!(State: xdg_activation_v1::XdgActivationV1);
delegate_noop!(State: wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(State: wl_compositor::WlCompositor);
delegate_noop!(State: wl_region::WlRegion);
delegate_noop!(State: wl_subcompositor::WlSubcompositor);
delegate_noop!(State: wl_subsurface::WlSubsurface);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: wp_viewporter::WpViewporter);
delegate_noop!(State: wp_viewport::WpViewport);
delegate_noop!(State: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(State: zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(State: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);
delegate_noop!(State: wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
delegate_noop!(State: wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);

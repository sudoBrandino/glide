//! A session's window on a Wayland desktop: its surfaces, and what the user does in it as events.

use super::contacts::Contacts;
use super::focused_clipboard::Device;
use super::keys::Key;
use super::picture::{lay, pixels, steps, Kept, Layer, Stage, LAYERS, MENU, QUESTION, SCALE_ONE};
use crate::connbar::Rect;
use crate::host::linux::clipboard;
use crate::host::linux::wl::{self, ShmBuffer, Wake};
use crate::linux::frame::{Frame, Look, Parts, LEFT};
use crate::ui::session::Picture;
use crate::pointer::PenState;
use crate::viewer::pointer::Finger;
use crate::viewer::session::CursorImage;
use std::io::PipeReader;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use wayland_client::globals::{registry_queue_init, BindError, GlobalList, GlobalListContents};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::cursor_shape::v1::client::{wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1};
use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1};
use wayland_protocols::wp::idle_inhibit::zv1::client::{zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{zwp_keyboard_shortcuts_inhibit_manager_v1, zwp_keyboard_shortcuts_inhibitor_v1};
use wayland_protocols::wp::presentation_time::client::wp_presentation;
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};
use wayland_protocols::xdg::decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use xkbcommon::xkb;

/// The desktop's name for our windows; the launcher entry has to have the same.
pub const APP_ID: &str = "dev.brandino.glide";
/// Until the desktop says otherwise (logical units).
const FIRST_SIZE: (i32, i32) = (1280, 800);
/// How long the desktop may take to show a new window.
const OPEN_LIMIT: Duration = Duration::from_secs(5);
/// How long a new window waits to hear its scale, which some desktops never tell.
const SCALE_LIMIT: Duration = Duration::from_millis(300);

/// How long the desktop may think about bringing a window to the front.
const TOKEN_LIMIT: Duration = Duration::from_millis(300);

/// What dragged files are offered as.
const FILE_LIST: &str = "text/uri-list";

/// What happened in the window. Pointer positions are in logical units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// Its size in screen pixels, or its scale.
    Resized,
    Close,
    Focus(bool),
    Key(Key, bool),
    Locks { caps: bool, num: bool, scroll: bool },
    /// Keys per second, and the wait before (ms).
    Repeat { rate: i32, delay: i32 },
    /// Where the pointer is; None: no longer over the window.
    Pointer(Option<(f64, f64)>),
    /// The protocol's button numbers.
    Button(u8, bool),
    /// Wheel movement in 120ths of a notch; right and up are positive.
    Wheel(i32, i32),
    /// A touchpad's, in logical units; right and up are positive.
    Swipe(f64, f64),
    /// What a finger does, and that this was all that happened at one moment.
    Finger(Finger),
    Touched,
    /// The pen's state and where it is; the state's own position isn't set.
    Pen(PenState, (f64, f64)),
    /// Files were dropped on it: `Window::take_drop`.
    Dropped,
}

/// What the pointer looks like over the window.
#[derive(Clone, Copy)]
pub enum Pointer<'a> {
    /// This computer's arrow.
    Arrow,
    Hidden,
    /// With how many screen pixels one of its pixels covers.
    Shape(&'a CursorImage, f64),
}

/// A cursor as the desktop gets it: its picture with a transparent edge, so that its size and its
/// tip fall on whole logical units. Without one a fractional scale would blur it.
#[derive(Debug, PartialEq)]
struct Padded {
    w: u32,
    h: u32,
    /// Empty columns and rows before the picture.
    left: u32,
    top: u32,
    /// Logical units.
    size: (i32, i32),
    hot: (i32, i32),
}

fn pad(c: &CursorImage, scale: u32, zoom: f64) -> Padded {
    // `unit` cursor pixels are a whole number of logical units.
    let exact = (zoom - 1.0).abs() < 0.01;
    let unit = if exact { steps(scale).1 } else { 1 };
    let before = |hot: u32| (unit - hot % unit) % unit;
    let (left, top) = (before(c.hot_x), before(c.hot_y));
    let (w, h) = ((left + c.w).next_multiple_of(unit), (top + c.h).next_multiple_of(unit));
    let zoom = if exact { 1.0 } else { zoom };
    let logical = |px: u32| (px as f64 * zoom * SCALE_ONE as f64 / scale.max(1) as f64).round() as i32;
    let size = (logical(w).max(1), logical(h).max(1));
    // At reduced zoom the last pixel can round to the same coordinate as the far edge.
    let hot = (logical(left + c.hot_x).min(size.0 - 1), logical(top + c.hot_y).min(size.1 - 1));
    Padded { w, h, left, top, size, hot }
}

/// Draws the cursor into its padded picture, with the alpha multiplied in as Wayland wants it.
fn draw_padded(c: &CursorImage, p: &Padded, to: &mut [u8]) {
    to.fill(0);
    let (from, stride) = (c.w as usize * 4, p.w as usize * 4);
    for (y, row) in c.bgra.chunks_exact(from.max(4)).take(c.h as usize).enumerate() {
        let start = (y + p.top as usize) * stride + p.left as usize * 4;
        for (s, d) in row.chunks_exact(4).zip(to[start..start + from].chunks_exact_mut(4)) {
            let a = s[3] as u32;
            for i in 0..3 {
                d[i] = ((s[i] as u32 * a + 127) / 255) as u8;
            }
            d[3] = s[3];
        }
    }
}

/// Wheel and touchpad movement until the desktop says that it belongs together.
#[derive(Default)]
struct Scroll {
    wheel: (i32, i32),
    swipe: (f64, f64),
    /// From a finger, not from a wheel's notches.
    smooth: bool,
}

/// What is being dragged, or was dropped.
#[derive(Default)]
struct Offered {
    types: Mutex<Vec<String>>,
    /// The desktop and the app it comes from agreed that it can be dropped here. Only then an offer may
    /// be finished; at any other time that is an error, which closes the window.
    agreed: AtomicBool,
}

/// KWin can hear the previous window reject a drag after it heard us accept it. Even a
/// Copy action doesn't tell us whether the source still sees a target. Refresh on the
/// first motion and at most once per 16 ms after that, using the serial from enter.
struct Drag {
    serial: u32,
    last_motion: Option<u32>,
}

impl Drag {
    fn motion(&mut self, time: u32) -> Option<u32> {
        if self.last_motion.is_some_and(|last| time.wrapping_sub(last) < 16) {
            return None;
        }
        self.last_motion = Some(time);
        Some(self.serial)
    }
}

fn accept(offer: &wl_data_offer::WlDataOffer, serial: u32, files: bool) {
    use wl_data_device_manager::DndAction;
    if offer.version() >= 3 {
        let copy = if files { DndAction::Copy } else { DndAction::None };
        offer.set_actions(copy, copy);
    }
    offer.accept(serial, files.then(|| FILE_LIST.into()));
}

/// A list of files dropped on the window. Whoever dragged them is writing it.
pub struct Dropped {
    list: PipeReader,
    offer: wl_data_offer::WlDataOffer,
    conn: Connection,
}

impl Dropped {
    /// The files. The app it comes from may take its time.
    pub fn read(self) -> Result<Vec<PathBuf>, String> {
        let files = clipboard::read_files(self.list, &AtomicBool::new(false));
        // For the app, that ends the drag.
        if files.is_ok() && self.offer.data::<Offered>().is_some_and(|o| o.agreed.load(Ordering::Relaxed)) {
            self.offer.finish();
        }
        self.offer.destroy();
        let _ = self.conn.flush();
        files.map_err(|e| format!("Can’t read what was dropped: {e}"))
    }
}

/// A display of this computer.
struct Monitor {
    /// Registry name, so `GlobalRemove` drops the unplugged monitor instead of leaving a dead duplicate.
    global: u32,
    proxy: wl_output::WlOutput,
    name: String,
    mode: (i32, i32),
    /// mHz
    refresh: i32,
    /// By a quarter.
    turned: bool,
}

impl Monitor {
    fn new(global: u32, proxy: wl_output::WlOutput) -> Monitor {
        Monitor { global, proxy, name: String::new(), mode: (0, 0), refresh: 0, turned: false }
    }

    fn pixels(&self) -> (i32, i32) {
        if self.turned { (self.mode.1, self.mode.0) } else { self.mode }
    }
}

impl Offered {
    fn add(&self, mime: String) {
        let mut types = self.types.lock().unwrap();
        if types.len() < 1000 {
            types.push(mime);
        }
    }

    fn files(&self) -> bool {
        self.types.lock().unwrap().iter().any(|t| t == FILE_LIST)
    }
}

pub(super) struct State {
    clipboard: Option<Device>,
    clipboard_changed: bool,
    /// Something dragged is over the window.
    dragged: Option<(wl_data_offer::WlDataOffer, Drag)>,
    dropped: Option<Dropped>,
    takes_files: bool,
    stage: Arc<Mutex<Stage>>,
    pub(super) events: Vec<Event>,
    pub(super) contacts: Contacts,
    /// The desktop has given the window its first size.
    shown: bool,
    /// It has told the scale.
    scaled: bool,
    asked: Option<(i32, i32)>,
    /// The most the desktop has room for (0 = it didn't say).
    room: (i32, i32),
    full_screen: bool,
    /// The title bar and edges, where the desktop draws none.
    frame: Option<Frame>,
    compositor: wl_compositor::WlCompositor,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_shape: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    pub(super) shapes: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    /// Of the pointer's last entering; None while it is elsewhere.
    entered: Option<u32>,
    /// It came in: it has the look of the window it came from.
    look_lost: bool,
    /// The desktop leaves its shortcuts to this window.
    shortcuts: bool,
    scroll: Scroll,
    xkb: Option<xkb::State>,
    outputs: Vec<Monitor>,
    /// Of the last key or button, and what the desktop gave for it: with that another window may come to
    /// the front.
    serial: u32,
    token: Option<String>,
    on_output: Option<wl_output::WlOutput>,
}

pub struct Window {
    q: EventQueue<State>,
    st: State,
    pub shm: wl_shm::WlShm,
    pub presentation: Option<wp_presentation::WpPresentation>,
    toplevel: xdg_toplevel::XdgToplevel,
    surface: wl_surface::WlSurface,
    seat: wl_seat::WlSeat,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
    inhibit: Option<zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1>,
    inhibitor: Option<zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1>,
    cursor_surface: wl_surface::WlSurface,
    cursor_view: wp_viewport::WpViewport,
    /// The pictures of the current cursor and the one before, which the desktop may still read.
    cursor_pictures: [Option<ShmBuffer>; 2],
    menu: Kept,
    question: Kept,
    /// What is behind everything: Glide’s own colour, and black around a picture. Both stay as long as the window.
    behind: [ShmBuffer; 2],
    black: bool,
    title: String,
    /// The desktop has a place for minimized windows.
    minimizes: bool,
}

fn need<T>(what: &str, r: Result<T, BindError>) -> Result<T, String> {
    r.map_err(|e| format!("this desktop can't show Glide's window: {what}: {e}"))
}

impl Window {
    /// Opens it and waits until its size is known.
    pub fn open(title: &str) -> Result<Window, String> {
        let conn = wl::connect()?;
        let (globals, mut q) = registry_queue_init::<State>(&conn).map_err(|e| format!("no Wayland desktop: {e}"))?;
        let qh = q.handle();
        let compositor: wl_compositor::WlCompositor = need("wl_compositor", globals.bind(&qh, 4..=6, ()))?;
        let sub: wl_subcompositor::WlSubcompositor = need("wl_subcompositor", globals.bind(&qh, 1..=1, ()))?;
        let shm: wl_shm::WlShm = need("wl_shm", globals.bind(&qh, 1..=1, ()))?;
        let shell: xdg_wm_base::XdgWmBase = need("xdg_wm_base", globals.bind(&qh, 1..=6, ()))?;
        let viewporter: wp_viewporter::WpViewporter = need("wp_viewporter", globals.bind(&qh, 1..=1, ()))?;
        let seat: wl_seat::WlSeat = need("wl_seat", globals.bind(&qh, 5..=9, ()))?;

        let surface = compositor.create_surface(&qh, ());
        let window_view = viewporter.get_viewport(&surface, &qh, ());
        let video = compositor.create_surface(&qh, ());
        let video_place = sub.get_subsurface(&video, &surface, &qh, ());
        // The video shows new pictures by itself, without waiting for the window.
        video_place.set_desync();
        let video_view = viewporter.get_viewport(&video, &qh, ());
        // The window gets the pointer everywhere, so its positions have one meaning.
        let nowhere = compositor.create_region(&qh, ());
        video.set_input_region(Some(&nowhere));
        let under = &surface;
        let layers = LAYERS.map(|spot| {
            let surface = compositor.create_surface(&qh, ());
            let place = sub.get_subsurface(&surface, under, &qh, ());
            place.set_desync();
            surface.set_input_region(Some(&nowhere));
            Layer { view: viewporter.get_viewport(&surface, &qh, ()), surface, place, spot, size: (0, 0) }
        });
        nowhere.destroy();
        let stage = Stage {
            conn: conn.clone(),
            window: surface.clone(),
            window_view,
            video,
            video_place,
            video_view,
            size: FIRST_SIZE,
            scale: SCALE_ONE,
            video_size: (0, 0),
            place: Default::default(),
            layers: layers.into(),
            // About as large as it will be.
            bar: Rect { x: 0, y: 0, w: 260, h: 38 },
        };

        let xdg = shell.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        name(&toplevel, title);
        let decorations: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
        let frame = match &decorations {
            Some(d) => {
                d.get_toplevel_decoration(&toplevel, &qh, ()).set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
                None
            }
            None => {
                let parts = Parts { compositor: &compositor, sub: &sub, viewporter: &viewporter, shm: &shm, window: &surface, xdg: &xdg, toplevel: &toplevel, seat: &seat };
                Some(Frame::new(parts, crate::ui::theme::DARK, title, &qh)?)
            }
        };
        set_smallest(&toplevel, frame.as_ref());
        let minimizes = frame.is_some() || globals.contents().with_list(|l| l.iter().any(|g| g.interface.starts_with("org_kde_")));
        let fractional: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
        if let Some(f) = &fractional {
            f.get_fractional_scale(&surface, &qh, ());
        }
        let cursor_surface = compositor.create_surface(&qh, ());
        let cursor_view = viewporter.get_viewport(&cursor_surface, &qh, ());

        super::contacts::ask_for_pens(&globals, &seat, &qh);
        // Mutter sends a drag to just one data device. Keep the same one for the window's
        // lifetime, including when clipboard sharing is off or a new session starts.
        let clipboard = globals.bind::<wl_data_device_manager::WlDataDeviceManager, _, _>(&qh, 1..=3, ()).ok().map(|m| {
            let device = m.get_data_device(&seat, &qh, ());
            Device::new(conn.clone(), qh.clone(), m, device)
        });

        let mut st = State {
            clipboard,
            clipboard_changed: false,
            dragged: None,
            dropped: None,
            takes_files: false,
            stage: Arc::new(Mutex::new(stage)),
            events: Vec::new(),
            contacts: Contacts::default(),
            shown: false,
            scaled: fractional.is_none(),
            asked: None,
            room: (0, 0),
            full_screen: false,
            frame,
            compositor,
            keyboard: None,
            pointer: None,
            pointer_shape: None,
            shapes: globals.bind(&qh, 1..=1, ()).ok(),
            entered: None,
            look_lost: false,
            shortcuts: false,
            scroll: Scroll::default(),
            xkb: None,
            outputs: bind_outputs(&globals, &qh),
            serial: 0,
            token: None,
            on_output: None,
        };
        // The first commit asks for the size; only after the answer the window may have a picture.
        surface.commit();
        wl::wait_until(&mut q, &mut st, OPEN_LIMIT, "a new window", |s| s.shown)?;
        let mut behind = [ShmBuffer::new(&shm, &qh, 1, 1, wl_shm::Format::Xrgb8888)?, ShmBuffer::new(&shm, &qh, 1, 1, wl_shm::Format::Xrgb8888)?];
        let own = crate::ui::theme::DARK.surface;
        behind[0].pixels_mut().copy_from_slice(&[own.b(), own.g(), own.r(), 0]);
        behind[1].pixels_mut().fill(0);
        cover(&surface, &behind[0]);
        let _ = wl::wait_until(&mut q, &mut st, SCALE_LIMIT, "its scale", |s| s.scaled);
        let presentation = globals.bind(&qh, 1..=1, ()).ok();
        let inhibit = globals.bind(&qh, 1..=1, ()).ok();
        let activation = globals.bind(&qh, 1..=1, ()).ok();
        // No screen saver or lock over a session that is only watched, as long as its window can be seen.
        if let Ok(m) = globals.bind::<zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, _, _>(&qh, 1..=1, ()) {
            m.create_inhibitor(&surface, &qh, ());
        }
        Ok(Window { q, st, shm, presentation, toplevel, surface, seat, activation, inhibit, inhibitor: None, cursor_surface, cursor_view, cursor_pictures: [None, None], menu: [None, None], question: [None, None], behind, black: false, title: title.into(), minimizes })
    }

    /// Takes it off the screen. Its connection stays: the thread that draws may still use it.
    pub fn close(&self) {
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        let _ = self.st.stage.lock().unwrap().conn.flush();
    }

    pub(super) fn clipboard(&self) -> Option<Device> {
        self.st.clipboard.clone()
    }

    pub fn clipboard_changed(&mut self) -> bool {
        std::mem::take(&mut self.st.clipboard_changed)
    }

    pub fn stage(&self) -> Arc<Mutex<Stage>> {
        self.st.stage.clone()
    }

    /// Waits up to `timeout` for something to happen in one of the windows, or through `wake`
    /// (`take_events`). Err = the desktop is gone.
    pub fn wait<'a>(windows: impl Iterator<Item = &'a mut Window>, timeout: Duration, wake: &Wake) -> Result<(), String> {
        let mut all: Vec<_> = windows.map(|w| (&mut w.q, &mut w.st)).collect();
        // What is there already comes first: `wake` may have ended the last wait.
        let timeout = if all.iter().all(|(_, st)| st.events.is_empty()) { timeout } else { Duration::ZERO };
        wl::wait_all(&mut all, timeout, Some(wake))
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.st.events)
    }

    /// Takes the window off the desktop, or puts it there again. It keeps what it shows.
    pub fn show(&mut self, on: bool) -> Result<(), String> {
        if !on {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
            (self.st.shown, self.st.full_screen, self.st.entered) = (false, false, None);
            self.st.events.clear();
            return Ok(());
        }
        // For the desktop it is a new window, which first hears its size.
        name(&self.toplevel, &self.title);
        set_smallest(&self.toplevel, self.st.frame.as_ref());
        self.surface.commit();
        wl::wait_until(&mut self.q, &mut self.st, OPEN_LIMIT, "a window that is shown again", |s| s.shown)?;
        cover(&self.surface, &self.behind[usize::from(self.black)]);
        Ok(())
    }

    /// The desktop's word that another window may come to the front, on behalf of what the user just did
    /// in this one.
    pub fn token(&mut self) -> Option<String> {
        let token = self.activation.as_ref()?.get_activation_token(&self.q.handle(), ());
        token.set_serial(self.st.serial, &self.seat);
        token.set_surface(&self.surface);
        token.commit();
        self.st.token = None;
        let _ = wl::wait_until(&mut self.q, &mut self.st, TOKEN_LIMIT, "bringing a window to the front", |s| s.token.is_some());
        token.destroy();
        self.st.token.take()
    }

    /// Comes to the front with it. Some desktops only mark the window.
    pub fn activate(&self, token: String) {
        if let Some(a) = &self.activation {
            a.activate(token, &self.surface);
            let _ = self.q.flush();
        }
    }

    /// The name of the monitor it is on.
    pub fn monitor(&self) -> Option<&str> {
        let on = self.st.on_output.as_ref()?;
        self.st.outputs.iter().find(|m| m.proxy == *on).map(|m| m.name.as_str())
    }

    /// To the front, as far as the desktop lets it.
    pub fn bring_forward(&mut self, token: Option<String>) {
        if let Some(t) = token.or_else(|| self.token()) {
            self.activate(t);
        }
    }

    /// Black behind the other computer's picture, else Glide's own colour.
    pub fn blacken(&mut self, black: bool) {
        if std::mem::replace(&mut self.black, black) != black {
            cover(&self.surface, &self.behind[usize::from(black)]);
        }
    }

    /// Shows a question above everything else, or takes it away.
    pub fn show_question(&mut self, p: Option<Picture>) -> Result<(), String> {
        lay(&self.st.stage, &self.shm, &self.q.handle(), QUESTION, p, &mut self.question)
    }

    /// Whether files can be dropped here now.
    pub fn take_files(&mut self, on: bool) {
        self.st.takes_files = on;
    }

    pub fn take_drop(&mut self) -> Option<Dropped> {
        self.st.dropped.take()
    }

    pub fn show_menu(&mut self, p: Option<Picture>) -> Result<(), String> {
        lay(&self.st.stage, &self.shm, &self.q.handle(), MENU, p, &mut self.menu)
    }

    pub fn full_screen(&self) -> bool {
        self.st.full_screen
    }

    /// The size in screen pixels.
    pub fn pixels(&self) -> (u32, u32) {
        let s = self.st.stage.lock().unwrap();
        pixels(s.size, s.scale)
    }

    /// How often the display shows a new picture, per second.
    pub fn refresh(&self) -> Option<u32> {
        let on = self.st.on_output.as_ref()?;
        self.st.outputs.iter().find(|m| m.proxy == *on).map(|m| (m.refresh + 500) / 1000).and_then(|hz| u32::try_from(hz).ok()).filter(|&hz| hz > 0)
    }

    /// The display the window is on: width and height in its pixels, and its scale in percent.
    pub fn screen(&self) -> Option<(u32, u32, u32)> {
        let on = self.st.on_output.as_ref()?;
        let (w, h) = self.st.outputs.iter().find(|m| m.proxy == *on)?.pixels();
        // In 120ths.
        let scale = self.st.stage.lock().unwrap().scale;
        Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?, (scale * 5 + 3) / 6))
    }

    pub fn set_title(&mut self, title: &str) {
        if self.title != title {
            self.title = title.into();
            self.toplevel.set_title(title.into());
            if let Some(f) = &mut self.st.frame {
                f.set_text(title);
                f.refresh(&self.surface, &self.q.handle());
            }
        }
    }

    /// The window can be minimized, and has buttons for it while it isn't full screen.
    pub fn minimizes(&self) -> bool {
        self.minimizes
    }

    pub fn minimize(&self) {
        self.toplevel.set_minimized();
    }

    /// On the monitor of that name, or on the one it is on.
    pub fn set_full_screen(&self, on: bool, monitor: Option<&str>) {
        if !on {
            return self.toplevel.unset_fullscreen();
        }
        let m = monitor.and_then(|name| self.st.outputs.iter().find(|m| m.name == name));
        self.toplevel.set_fullscreen(m.map(|m| &m.proxy));
    }

    /// Whether this window currently holds a keyboard-shortcuts inhibitor.
    pub fn keeps_shortcuts(&self) -> bool {
        self.inhibitor.is_some()
    }

    /// The desktop agreed to that. It doesn't say when it refuses.
    pub fn has_shortcuts(&self) -> bool {
        self.keeps_shortcuts() && self.st.shortcuts
    }

    /// Asks the desktop to leave its own shortcuts to this window while it has the keyboard. False =
    /// the desktop doesn't offer that.
    pub fn keep_shortcuts(&mut self, on: bool) -> bool {
        if let Some(i) = self.inhibitor.take_if(|_| !on) {
            i.destroy();
        }
        if on && self.inhibitor.is_none() {
            self.st.shortcuts = false;
            self.inhibitor = self.inhibit.as_ref().map(|m| m.inhibit_shortcuts(&self.surface, &self.seat, &self.q.handle(), ()));
        }
        self.inhibitor.is_some() == on
    }

    /// The pointer came in since the last call and needs its look (again).
    pub fn take_look_lost(&mut self) -> bool {
        std::mem::take(&mut self.st.look_lost)
    }

    /// Its look while it is over the window.
    pub fn set_pointer(&mut self, look: Pointer) -> Result<(), String> {
        let (Some(serial), Some(pointer)) = (self.st.entered, &self.st.pointer) else { return Ok(()) };
        match look {
            Pointer::Hidden => pointer.set_cursor(serial, None, 0, 0),
            Pointer::Arrow => {
                if let Some(s) = &self.st.pointer_shape {
                    s.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
                }
            }
            Pointer::Shape(c, zoom) => {
                let scale = self.st.stage.lock().unwrap().scale;
                let p = pad(c, scale, zoom);
                let mut b = ShmBuffer::new(&self.shm, &self.q.handle(), p.w, p.h, wl_shm::Format::Argb8888)?;
                draw_padded(c, &p, b.pixels_mut());
                self.cursor_surface.attach(Some(&b.buffer), 0, 0);
                self.cursor_surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                self.cursor_view.set_destination(p.size.0, p.size.1);
                self.cursor_surface.commit();
                pointer.set_cursor(serial, Some(&self.cursor_surface), p.hot.0, p.hot.1);
                self.cursor_pictures.rotate_right(1);
                self.cursor_pictures[0] = Some(b);
            }
        }
        Ok(())
    }
}

/// What a window tells the desktop before it is shown.
fn name(toplevel: &xdg_toplevel::XdgToplevel, title: &str) {
    toplevel.set_app_id(APP_ID.into());
    toplevel.set_title(title.into());
}

fn set_smallest(toplevel: &xdg_toplevel::XdgToplevel, frame: Option<&Frame>) {
    toplevel.set_min_size(320, 200 + frame.map_or(0, |f| f.height(SCALE_ONE)));
}

impl Drop for Window {
    fn drop(&mut self) {
        // The clipboard may hold on to the connection for a moment, which would keep the window there.
        self.st.keyboard_focus(None);
        self.toplevel.destroy();
        let _ = self.q.flush();
    }
}

/// Black all over: with that it is on the screen.
fn cover(surface: &wl_surface::WlSurface, black: &ShmBuffer) {
    surface.attach(Some(&black.buffer), 0, 0);
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
}

fn bind_outputs(globals: &GlobalList, qh: &QueueHandle<State>) -> Vec<Monitor> {
    let list = globals.contents().clone_list();
    let outputs = list.iter().filter(|g| g.interface == wl_output::WlOutput::interface().name);
    outputs.map(|g| Monitor::new(g.name, globals.registry().bind(g.name, g.version.min(4), qh, ()))).collect()
}

impl State {
    fn keyboard_focus(&mut self, serial: Option<u32>) {
        if let Some(d) = &self.clipboard {
            self.clipboard_changed |= d.focus(serial);
        }
    }

    pub(super) fn clipboard_input(&self, serial: u32) {
        if let Some(d) = &self.clipboard {
            d.input(serial);
        }
    }

    fn resize(&mut self, size: (i32, i32), scale: u32, qh: &QueueHandle<Self>) {
        let mut s = self.stage.lock().unwrap();
        if let Some(Err(e)) = self.frame.as_mut().map(|f| f.arrange(size, scale, &self.compositor, qh)) {
            crate::viewer_log!("no title bar: {e}");
        }
        if (s.size, s.scale) != (size, scale) {
            self.events.push(Event::Resized);
        }
        s.resize(size, scale);
    }

    fn locks(&mut self) {
        if let Some(x) = &self.xkb {
            let on = |led: &str| x.led_name_is_active(led);
            self.events.push(Event::Locks { caps: on(xkb::LED_NAME_CAPS), num: on(xkb::LED_NAME_NUM), scroll: on(xkb::LED_NAME_SCROLL) });
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(s: &mut Self, r: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &GlobalListContents, _: &Connection, qh: &QueueHandle<Self>) {
        match ev {
            // Another display was plugged in.
            wl_registry::Event::Global { name, interface, version } if interface == wl_output::WlOutput::interface().name => {
                s.outputs.push(Monitor::new(name, r.bind(name, version.min(4), qh, ())));
            }
            // A display was unplugged: drop it so re-plugging never leaves a dead duplicate behind.
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(i) = s.outputs.iter().position(|m| m.global == name) {
                    let removed = s.outputs.remove(i);
                    if s.on_output.as_ref() == Some(&removed.proxy) {
                        s.on_output = None;
                    }
                    if removed.proxy.version() >= 3 {
                        removed.proxy.release();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(s: &mut Self, o: &wl_output::WlOutput, ev: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let Some(m) = s.outputs.iter_mut().find(|m| m.proxy == *o) else { return };
        match ev {
            wl_output::Event::Mode { flags: WEnum::Value(f), width, height, refresh } if f.contains(wl_output::Mode::Current) => (m.mode, m.refresh) = ((width, height), refresh),
            // The odd ones are the quarter turns.
            wl_output::Event::Geometry { transform: WEnum::Value(t), .. } => m.turned = t as u32 % 2 == 1,
            wl_output::Event::Name { name } => m.name = name,
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(s: &mut Self, _: &wl_surface::WlSurface, ev: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_surface::Event::Enter { output } = ev {
            s.on_output = Some(output);
        }
    }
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
                let look = Look::from_states(&states);
                s.full_screen = look.full_screen;
                if let Some(f) = &mut s.frame {
                    f.set_look(look);
                }
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => s.room = (width, height),
            xdg_toplevel::Event::Close => s.events.push(Event::Close),
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(s: &mut Self, x: &xdg_surface::XdgSurface, ev: xdg_surface::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            x.ack_configure(serial);
            let first = !std::mem::replace(&mut s.shown, true);
            let (size, scale) = {
                let stage = s.stage.lock().unwrap();
                (stage.size, stage.scale)
            };
            // The desktop counts the title bar in.
            let title = s.frame.as_ref().map_or(0, |f| f.height(scale));
            let within = |size: i32, room: i32| if first && room > 0 { size.min(room) } else { size };
            let own = (within(size.0, s.room.0), within(size.1, s.room.1 - title));
            let size = s.asked.map_or(own, |(w, h)| (w, (h - title).max(1)));
            s.resize(size, scale, qh);
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for State {
    fn event(s: &mut Self, _: &wp_fractional_scale_v1::WpFractionalScaleV1, ev: wp_fractional_scale_v1::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            s.scaled = true;
            let size = s.stage.lock().unwrap().size;
            s.resize(size, scale.max(1), qh);
            // The pointer's picture was made for the old scale.
            s.look_lost = true;
        }
    }
}

impl Dispatch<zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1, ()> for State {
    fn event(s: &mut Self, _: &zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1, ev: zwp_keyboard_shortcuts_inhibitor_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => s.shortcuts = true,
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => s.shortcuts = false,
            _ => {}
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
            s.keyboard_focus(None);
            s.events.push(Event::Focus(false));
        }
        if pointer && s.pointer.is_none() {
            let p = seat.get_pointer(qh, ());
            s.pointer_shape = s.shapes.as_ref().map(|m| m.get_pointer(&p, qh, ()));
            s.pointer = Some(p);
        }
        s.contacts.on_seat(seat, c.contains(wl_seat::Capability::Touch), qh);
        if let Some(p) = s.pointer.take_if(|_| !pointer) {
            if let Some(d) = s.pointer_shape.take() {
                d.destroy();
            }
            p.release();
            s.entered = None;
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(s: &mut Self, _: &wl_keyboard::WlKeyboard, ev: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } => {
                let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                // SAFETY: the desktop's keymap: a file of `size` bytes, which is only read.
                let map = unsafe { xkb::Keymap::new_from_fd(&ctx, fd, size as usize, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) };
                s.xkb = map.ok().flatten().map(|m| xkb::State::new(&m));
            }
            // Keys held at that moment belong to what came before (Super, to get here).
            wl_keyboard::Event::Enter { serial, .. } => {
                s.serial = serial;
                s.keyboard_focus(Some(serial));
                s.events.push(Event::Focus(true));
            }
            wl_keyboard::Event::Leave { .. } => {
                s.keyboard_focus(None);
                s.events.push(Event::Focus(false));
            }
            wl_keyboard::Event::Key { serial, key, state: WEnum::Value(state), .. } => {
                s.serial = serial;
                s.keyboard_focus(Some(serial));
                let code = xkb::Keycode::new(key.saturating_add(8));
                let (sym, repeats) = s.xkb.as_ref().map_or((0, true), |x| (x.key_get_one_sym(code).raw(), x.get_keymap().key_repeats(code)));
                s.events.push(Event::Key(Key { code: key, sym, repeats }, state != wl_keyboard::KeyState::Released));
            }
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                if let Some(x) = &mut s.xkb {
                    x.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
                s.locks();
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => s.events.push(Event::Repeat { rate, delay }),
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(s: &mut Self, _: &wl_pointer::WlPointer, ev: wl_pointer::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        use wl_pointer::{Axis, AxisSource, ButtonState, Event as E};
        if let E::Button { serial, .. } = ev {
            s.clipboard_input(serial);
        }
        // Wayland's down is positive, the protocol's up.
        let add = |to: &mut (i32, i32), axis: Axis, v: i32| match axis {
            Axis::HorizontalScroll => to.0 += v,
            _ => to.1 -= v,
        };
        if let Some(f) = &mut s.frame {
            if on_frame(f, s.pointer_shape.as_ref(), &ev) {
                let close = match ev {
                    E::Button { serial, time, button, state: WEnum::Value(state) } => f.button(serial, button, state == ButtonState::Pressed, time),
                    _ => false,
                };
                if close {
                    s.events.push(Event::Close);
                }
                let window = s.stage.lock().unwrap().window.clone();
                return f.refresh(&window, qh);
            }
        }
        match ev {
            E::Enter { serial, surface_x, surface_y, .. } => {
                (s.entered, s.look_lost) = (Some(serial), true);
                s.events.push(Event::Pointer(Some((surface_x, surface_y))));
            }
            E::Leave { .. } => {
                s.entered = None;
                s.events.push(Event::Pointer(None));
            }
            E::Motion { surface_x, surface_y, .. } => {
                // Only the last position counts.
                if let Some(Event::Pointer(_)) = s.events.last() {
                    s.events.pop();
                }
                s.events.push(Event::Pointer(Some((surface_x, surface_y))));
            }
            // BTN_LEFT, RIGHT, MIDDLE, SIDE, EXTRA.
            E::Button { serial, button: b @ 0x110..=0x114, state: WEnum::Value(state), .. } => {
                s.serial = serial;
                s.events.push(Event::Button((b - 0x110) as u8, state == ButtonState::Pressed));
            }
            E::AxisSource { axis_source: WEnum::Value(source) } => s.scroll.smooth = matches!(source, AxisSource::Finger | AxisSource::Continuous),
            E::AxisValue120 { axis: WEnum::Value(axis), value120 } => add(&mut s.scroll.wheel, axis, value120),
            // Older desktops: whole notches.
            E::AxisDiscrete { axis: WEnum::Value(axis), discrete } => add(&mut s.scroll.wheel, axis, discrete.saturating_mul(120)),
            E::Axis { axis: WEnum::Value(axis), value, .. } => match axis {
                Axis::HorizontalScroll => s.scroll.swipe.0 += value,
                _ => s.scroll.swipe.1 -= value,
            },
            E::Frame => {
                let f = std::mem::take(&mut s.scroll);
                if f.wheel != (0, 0) {
                    s.events.push(Event::Wheel(f.wheel.0, f.wheel.1));
                } else if f.smooth && f.swipe != (0.0, 0.0) {
                    s.events.push(Event::Swipe(f.swipe.0, f.swipe.1));
                } else if f.swipe != (0.0, 0.0) {
                    // A wheel whose notches weren't told: 15 units are one, by custom.
                    s.events.push(Event::Wheel((f.swipe.0 * 8.0) as i32, (f.swipe.1 * 8.0) as i32));
                }
            }
            _ => {}
        }
    }
}

/// For fingers and pens.
impl State {
    /// Something is at a place of `surface`. Some = that belongs to the frame.
    pub(super) fn frame_enter(&mut self, surface: &wl_surface::WlSurface, at: (f64, f64), qh: &QueueHandle<Self>) -> Option<wp_cursor_shape_device_v1::Shape> {
        let shape = self.frame.as_mut()?.enter(surface, at.0, at.1)?;
        self.frame_changed(qh);
        Some(shape)
    }

    pub(super) fn frame_moved(&mut self, at: (f64, f64), qh: &QueueHandle<Self>) {
        self.frame.iter_mut().for_each(|f| f.moved(at.0, at.1));
        self.frame_changed(qh);
    }

    pub(super) fn frame_pressed(&mut self, serial: u32, down: bool, qh: &QueueHandle<Self>) {
        let time = (crate::util::now_us() / 1000) as u32;
        if self.frame.as_mut().is_some_and(|f| f.button(serial, LEFT, down, time)) {
            self.events.push(Event::Close);
        }
        self.frame_changed(qh);
    }

    pub(super) fn frame_leave(&mut self, qh: &QueueHandle<Self>) {
        self.frame.iter_mut().for_each(Frame::leave);
        self.frame_changed(qh);
    }

    fn frame_changed(&mut self, qh: &QueueHandle<Self>) {
        let window = self.stage.lock().unwrap().window.clone();
        self.frame.iter_mut().for_each(|f| f.refresh(&window, qh));
    }
}

/// Whether a pointer event belongs to the frame, which hears where the pointer is. From entering one
/// of its surfaces to leaving it, all do.
pub(in crate::linux) fn on_frame(f: &mut Frame, look: Option<&wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>, ev: &wl_pointer::Event) -> bool {
    use wl_pointer::Event as E;
    match ev {
        E::Enter { serial, surface, surface_x, surface_y } => {
            let shape = f.enter(surface, *surface_x, *surface_y);
            if let (Some(shape), Some(look)) = (shape, look) {
                look.set_shape(*serial, shape);
            }
            return shape.is_some();
        }
        E::Leave { .. } if f.has_pointer() => {
            f.leave();
            return true;
        }
        E::Motion { surface_x, surface_y, .. } if f.has_pointer() => f.moved(*surface_x, *surface_y),
        _ => {}
    }
    f.has_pointer()
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(s: &mut Self, _: &wl_data_device::WlDataDevice, ev: wl_data_device::Event, _: &(), conn: &Connection, _: &QueueHandle<Self>) {
        use wl_data_device::Event as E;
        match ev {
            E::Enter { serial, id, .. } => {
                if let Some((old, _)) = s.dragged.take() {
                    old.destroy();
                }
                let Some(o) = id else { return };
                let files = s.takes_files && o.data::<Offered>().is_some_and(Offered::files);
                accept(&o, serial, files);
                if files {
                    s.dragged = Some((o, Drag { serial, last_motion: None }));
                } else {
                    o.destroy();
                }
            }
            E::Motion { time, .. } if s.takes_files => {
                if let Some((o, drag)) = &mut s.dragged {
                    if let Some(serial) = drag.motion(time) {
                        accept(o, serial, true);
                    }
                }
            }
            E::Leave => s.dragged.take().into_iter().for_each(|(o, _)| o.destroy()),
            E::Drop => {
                let Some((offer, _)) = s.dragged.take() else { return };
                let Ok((list, to)) = std::io::pipe() else { return offer.destroy() };
                offer.receive(FILE_LIST.into(), to.as_fd());
                // `to` has to be closed here, or the list would never end.
                let _ = conn.flush();
                s.dropped = Some(Dropped { list, offer, conn: conn.clone() });
                s.events.push(Event::Dropped);
            }
            E::Selection { id } => {
                let types = id.as_ref().and_then(|o| o.data::<Offered>()).map(|o| o.types.lock().unwrap().clone());
                if let Some(d) = &s.clipboard {
                    d.select(id, types);
                    s.clipboard_changed = true;
                }
            }
            _ => {}
        }
    }
    event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, Offered::default()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, Offered> for State {
    fn event(_: &mut Self, _: &wl_data_offer::WlDataOffer, ev: wl_data_offer::Event, o: &Offered, _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_data_offer::Event::Offer { mime_type } => o.add(mime_type),
            // Older desktops send none.
            wl_data_offer::Event::Action { dnd_action } => {
                let agreed = matches!(dnd_action, WEnum::Value(a) if a == wl_data_device_manager::DndAction::Copy);
                o.agreed.store(agreed, Ordering::Relaxed);
            }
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
delegate_noop!(State: wl_subcompositor::WlSubcompositor);
delegate_noop!(State: wl_subsurface::WlSubsurface);
delegate_noop!(State: wl_region::WlRegion);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
impl Dispatch<wl_callback::WlCallback, std::sync::mpsc::Sender<()>> for State {
    fn event(_: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, done: &std::sync::mpsc::Sender<()>, _: &Connection, _: &QueueHandle<Self>) {
        let _ = done.send(());
    }
}
delegate_noop!(State: ignore wp_presentation::WpPresentation);
delegate_noop!(State: wp_viewporter::WpViewporter);
delegate_noop!(State: wp_viewport::WpViewport);
delegate_noop!(State: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(State: zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(State: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);
delegate_noop!(State: wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
delegate_noop!(State: wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);
delegate_noop!(State: zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1);
delegate_noop!(State: zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1);
delegate_noop!(State: zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_uri_list_accepts_a_drop() {
        let offer = Offered::default();
        offer.add("text/plain".into());
        assert!(!offer.files());
        offer.add("text/uri-list".into());
        assert!(offer.files());
        assert!(!offer.agreed.load(Ordering::Relaxed));
    }

    #[test]
    fn motion_renews_acceptance_with_the_enter_serial() {
        let mut drag = Drag { serial: 107, last_motion: None };
        assert_eq!(drag.motion(93193), Some(107));
        assert_eq!(drag.motion(93194), None);
        assert_eq!(drag.motion(93214), Some(107));
        let mut next = Drag { serial: 132, last_motion: None };
        assert_eq!(next.motion(u32::MAX - 5), Some(132));
        assert_eq!(next.motion(3), None);
        assert_eq!(next.motion(10), Some(132));
    }

    fn cursor(w: u32, h: u32, (hot_x, hot_y): (u32, u32)) -> CursorImage {
        CursorImage { w, h, hot_x, hot_y, bgra: [200, 100, 50, 128].repeat((w * h) as usize) }
    }

    /// At every usual scale the cursor and its tip cover whole logical units, so nothing blurs.
    #[test]
    fn cursors_stay_sharp() {
        for scale in [120, 150, 160, 180, 192, 200, 210, 240] {
            for (w, h, hot) in [(32, 32, (4, 4)), (17, 23, (0, 22)), (48, 48, (23, 7))] {
                let p = pad(&cursor(w, h, hot), scale, 1.0);
                let back = |logical: i32| logical as f64 * scale as f64 / 120.0;
                assert_eq!((back(p.size.0), back(p.size.1)), (p.w as f64, p.h as f64), "{p:?} at {scale}");
                assert_eq!((back(p.hot.0), back(p.hot.1)), ((p.left + hot.0) as f64, (p.top + hot.1) as f64), "{p:?} at {scale}");
                assert!(p.w >= p.left + w && p.h >= p.top + h);
            }
        }
        assert_eq!(pad(&cursor(32, 32, (4, 4)), 120, 1.0), Padded { w: 32, h: 32, left: 0, top: 0, size: (32, 32), hot: (4, 4) });
        // In a smaller window it is as much smaller as the video.
        assert_eq!(pad(&cursor(32, 32, (4, 4)), 120, 0.5), Padded { w: 32, h: 32, left: 0, top: 0, size: (16, 16), hot: (2, 2) });
        assert_eq!(pad(&cursor(32, 32, (31, 31)), 120, 0.5).hot, (15, 15));
    }

    #[test]
    fn cursor_pixels() {
        let c = cursor(2, 1, (1, 0));
        let p = Padded { w: 4, h: 2, left: 1, top: 1, size: (4, 2), hot: (2, 1) };
        let mut to = vec![9; 32];
        draw_padded(&c, &p, &mut to);
        let mut want = vec![0; 32];
        want[20..28].copy_from_slice(&[100, 50, 25, 128, 100, 50, 25, 128]);
        assert_eq!(to, want);
        // A shorter picture than it says doesn't read or write past the end.
        draw_padded(&CursorImage { bgra: vec![1; 5], ..c }, &p, &mut to);
    }
}

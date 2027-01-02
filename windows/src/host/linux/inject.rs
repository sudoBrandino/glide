//! The viewer's input on this desktop: a virtual keyboard (`zwp_virtual_keyboard_v1`) and a virtual
//! pointer bound to the streamed display (`zwlr_virtual_pointer_v1`).
//!
//! The virtual keyboard uses the desktop's own keymap, so the layout in use here applies. Wayland
//! has the client work out the modifier state as well, which xkbcommon does from the same keymap.

use super::Activity;
use super::{hyprland, kde, seat};
use super::wl::{monotonic_us, take_arrived, wait, wait_until, Desktop, Setup};
use crate::host::evdev::{button_to_evdev, hid_to_evdev};
use crate::host::input::{describe, Held, Release};
use crate::host::log;
use crate::host::pointer::{Contacts, PointerDevice};
use crate::host::session::{Hold, InputSink, OutputInfo, VIEWER_SILENT};
use crate::host::stream::InputEvent;
use crate::host::uinput::{self, TouchPen};
use crate::pointer::{Contact, PenState, Phase, TOUCH_MAX};
use crate::protocol::{INPUT_CAPS_PEN, INPUT_CAPS_TEXT, INPUT_CAPS_TOUCH};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalList, GlobalListContents};
use wayland_client::protocol::{wl_callback, wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
use xkbcommon::xkb;

/// Scroll distance Wayland gives one wheel notch.
pub const NOTCH: f64 = 15.0;
/// A touchpad's scrolling is over after this long without more of it. Programs work out their own
/// momentum from what came in the last 200 ms before the end (Chrome; GTK 150). The viewer's has
/// been in what it sent, so the end has to come later than that.
const SCROLL_OVER: Duration = Duration::from_millis(250);
/// The keys that make a shortcut: Ctrl, Alt and Super, left and right (HID usages), but not Shift.
const SHORTCUT: [u16; 6] = [0xE0, 0xE2, 0xE3, 0xE4, 0xE6, 0xE7];
/// A lost connection is tried again at most this often.
const RETRY: Duration = Duration::from_secs(1);
/// A new touchscreen or pen is in use by then.
const DEVICE_READY: Duration = Duration::from_secs(1);
/// Hyprland forgets which display they belong to when it reads its configuration again; a touch after a pause
/// of this length says it again.
const BIND_AGAIN: Duration = Duration::from_secs(10);

/// Asked before anything goes to a device of the kernel's: `Injector::with` doesn't see that.
fn before_writing() -> bool {
    super::curtain::note_injected();
    seat::is_ours()
}

/// Called with a device's name; returns once the desktop takes its input, on the right display.
type Ready = Box<dyn FnMut(&str) -> Result<(), String> + Send>;
/// Has the desktop tie the pen of a stream (§13; 0 = the main one), and its touchscreen where there is one, to
/// the display of that name. False = it can't.
type Bind = Box<dyn Fn(u8, &str) -> bool + Send>;

/// Fingers and the pen of the viewer: the desktop's own way for fingers where it has one, and devices of the
/// kernel's (`uinput`) for the rest.
pub struct Pointing {
    /// The desktop takes fingers from Glide (`Devices::touch`). They stay in this session and need no permission.
    fingers: bool,
    bind: Bind,
    /// For `Devices::touch`.
    frame: Vec<(u8, Contact)>,
    /// None = not here: fingers and the pen come as a mouse.
    kernel: Option<TouchPen<Ready>>,
}

impl Pointing {
    fn new(fingers: bool, bind: Bind, ready: Ready) -> Pointing {
        Pointing { fingers, bind, frame: Vec::new(), kernel: Some(TouchPen::new(ready, before_writing)) }
    }

    /// Where somebody was asked for mouse and keyboard, and nothing else.
    pub fn mouse_only() -> Pointing {
        Pointing { fingers: false, bind: Box::new(|_, _| false), frame: Vec::new(), kernel: None }
    }

    /// Hyprland, and desktops that can't tie a device to a display.
    pub fn usual() -> Pointing {
        let bind = |on: u8, display: &str| uinput::names(on).iter().all(|d| hyprland::bind(d, display));
        Pointing::new(false, Box::new(bind), Box::new(|name| {
            // Other desktops don't say. Hyprland should have it by now.
            let late = if hyprland::is_here() { Err("the desktop doesn't take the new touchscreen or pen".into()) } else { Ok(()) };
            if wait_for(|| hyprland::has_device(name) == Some(true)) { Ok(()) } else { late }
        }))
    }

    pub fn gnome() -> Pointing {
        Pointing { fingers: true, ..Pointing::usual() }
    }

    pub fn kde() -> Pointing {
        // Where each pen belongs, for when KDE has it.
        let places = Arc::new(Mutex::new(BTreeMap::<String, String>::new()));
        let to = places.clone();
        let bind = move |on: u8, display: &str| {
            let [_, pen] = uinput::names(on);
            kde::bind(&pen, display);
            to.lock().unwrap_or_else(|e| e.into_inner()).insert(pen, display.into());
            kde::binds()
        };
        Pointing::new(true, Box::new(bind), Box::new(move |name| {
            let display = places.lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned().unwrap_or_default();
            if wait_for(|| kde::bind(name, &display)) { Ok(()) } else { Err("KDE doesn't take the new pen".into()) }
        }))
    }
}

fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + DEVICE_READY;
    while !done() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

impl PointerDevice for Pointing {
    fn touch(&mut self, frame: &[(u8, Contact)]) -> Result<(), String> {
        if self.fingers {
            self.frame = frame.to_vec();
            return Ok(());
        }
        self.kernel.as_mut().map_or(Ok(()), |k| k.touch(frame))
    }

    fn pen(&mut self, on: u8, pen: &PenState) -> Result<(), String> {
        self.kernel.as_mut().map_or(Ok(()), |k| k.pen(on, pen))
    }
}

/// Numbers fingers from 0, as desktops want it.
#[derive(Default)]
pub struct Fingers([Option<u8>; TOUCH_MAX]);

impl Fingers {
    /// None = nobody told this desktop that it is down, or there is no room.
    pub fn number(&mut self, c: &Contact) -> Option<u32> {
        let own = self.0.iter().position(|f| *f == Some(c.id));
        let place = if c.phase == Phase::Down { own.or_else(|| self.0.iter().position(Option::is_none)) } else { own }?;
        self.0[place] = (!c.phase.ends()).then_some(c.id);
        Some(place as u32)
    }

    pub fn none(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }
}

/// What the touchscreen and pen of a stream are tied to.
struct Bound {
    display: String,
    /// The last touch or pen there.
    used: Instant,
}

/// Whether they have to be tied (again) now. `touched`: something is down there or the pen in range.
fn unbound(b: Option<&Bound>, display: &str, touched: bool, now: Instant) -> bool {
    b.is_none_or(|b| b.display != display || !touched && now.saturating_duration_since(b.used) > BIND_AGAIN)
}

/// A finger and the name of the display it is on.
pub type OnDisplay = (String, Contact);

/// What takes the input on this desktop. Mistakes come out in `flush`.
pub trait Devices: Send {
    fn key(&mut self, usage: u16, down: bool);
    /// Whether `text` works. Without it the viewer presses keys, as on a US keyboard.
    fn types_text(&self) -> bool {
        false
    }
    /// True if the layout could type every character.
    fn text(&mut self, _text: &str) -> bool {
        false
    }
    /// A place on the streamed display, 0 to 1.
    fn motion(&mut self, x: f32, y: f32);
    /// The same on another display. `fresh`: it may have been unplugged since the last time.
    fn motion_on(&mut self, _display: &str, _fresh: bool, _x: f32, _y: f32) {}
    fn button(&mut self, b: u8, down: bool);
    /// Notches as on the wire. With a fraction it is a touchpad's.
    fn wheel(&mut self, dx: f32, dy: f32);
    /// How long until a touchpad's scrolling counts as over; None = there is none.
    fn scroll_over_in(&self, _now: Instant) -> Option<Duration> {
        None
    }
    fn scroll_over(&mut self) {}
    /// Fingers, as `PointerDevice::touch` has them. Only for desktops with a way of their own (`Pointing`).
    fn touch(&mut self, _frame: &[OnDisplay]) {}
    /// Sends what is queued, without waiting for the desktop.
    fn flush(&mut self) -> Result<(), String>;
}

/// Makes the devices for the display of that name. An empty error = not yet, which isn't worth a word.
pub type Connect = Box<dyn Fn(&str) -> Result<Box<dyn Devices>, String> + Send>;

pub struct Injector {
    /// A layout or delivery failure since the session last checked (§3.6).
    text_missing: bool,
    held: Held,
    connect_to: Connect,
    /// Whether the devices will type text, asked while they aren't there yet: the viewer hears it once, at
    /// the start (`caps`), and on some desktops they come only with the first picture or somebody's permission.
    will_type: fn() -> bool,
    devices: Option<Box<dyn Devices>>,
    last_try: Option<Instant>,
    last_error: Option<String>,
    active: Arc<Activity>,
    /// The streamed display's name.
    display: String,
    pointers: Contacts<Pointing>,
    /// By stream (§13; 0 = the main one).
    bound: BTreeMap<u8, Bound>,
    /// The display of each stream that was touched.
    touched: BTreeMap<u8, String>,
}

impl Injector {
    pub fn new(active: Arc<Activity>, out: &OutputInfo, connect_to: Connect, will_type: fn() -> bool, contacts: Pointing) -> Injector {
        let mut i = Injector { text_missing: false, connect_to, will_type, display: out.name.clone(), held: Held::default(), devices: None, last_try: None, last_error: None, active, pointers: Contacts::new(contacts), bound: BTreeMap::new(), touched: BTreeMap::new() };
        i.connect();
        i
    }

    fn connect(&mut self) {
        if self.last_try.is_some_and(|t| t.elapsed() < RETRY) {
            return;
        }
        self.last_try = Some(Instant::now());
        match (self.connect_to)(&self.display) {
            Ok(d) => {
                self.devices = Some(d);
                self.last_error = None;
            }
            Err(e) => self.failed(e),
        }
    }

    fn failed(&mut self, e: String) {
        self.devices = None;
        if !e.is_empty() && self.last_error.as_ref() != Some(&e) {
            log(&format!("input: {e}; the viewer's input has no effect until this works again"));
            self.last_error = Some(e);
        }
    }

    /// Runs `f` on the devices, then sends it. False = it didn't reach the desktop.
    fn with(&mut self, f: impl FnOnce(&mut dyn Devices)) -> bool {
        if self.devices.is_none() {
            self.connect();
        }
        let Some(d) = self.devices.as_mut() else { return false };
        super::curtain::note_injected();
        f(d.as_mut());
        match d.flush() {
            Ok(()) => true,
            Err(e) => {
                self.failed(e);
                false
            }
        }
    }

    fn release(&mut self, r: Release) {
        // Nothing to retry if this fails: the devices went with the connection. (Hyprland then releases
        // held buttons itself, but keys only with `release_pressed_on_close`, which is off by default.)
        self.with(|d| match r {
            Release::Key(u) => d.key(u, false),
            Release::Button(b) => d.button(b, false),
        });
        self.held.released(r, true);
    }

    fn point(&mut self, on: u8, display: &str, ev: &InputEvent) {
        let now = Instant::now();
        // Fingers that the desktop takes itself come with their display's name.
        let tied = self.pointers.device.fingers && matches!(ev, InputEvent::Touch(_));
        if !tied && unbound(self.bound.get(&on), display, self.pointers.any_on(on), now) {
            let done = (self.pointers.device.bind)(on, display);
            if !done && on != 0 {
                // It would touch some other display. (The main one was asked about in `pointer_caps`.)
                return self.point_failed(Err(format!("this desktop can't tie them to {display}")));
            }
        }
        if tied {
            self.touched.insert(on, display.into());
        } else {
            self.bound.insert(on, Bound { display: display.into(), used: now });
        }
        let r = match ev {
            InputEvent::Touch(contacts) => self.pointers.touch(on, contacts, now),
            InputEvent::Pen(p) => self.pointers.pen(on, p, now),
            _ => Ok(()),
        };
        self.point_failed(r);
    }

    /// After everything asked of `pointers`: hands on what the desktop takes itself, and says what went wrong.
    fn point_failed(&mut self, r: Result<(), String>) {
        let frame = std::mem::take(&mut self.pointers.device.frame);
        let frame: Vec<OnDisplay> = frame.into_iter().map(|(on, c)| (self.touched.get(&on).cloned().unwrap_or_default(), c)).collect();
        if !frame.is_empty() && !self.with(|d| d.touch(&frame)) {
            // The fingers went with the connection.
            let _ = self.pointers.release_all();
            self.pointers.device.frame.clear();
        }
        match r {
            Ok(()) => {}
            Err(e) if self.last_error.as_ref() == Some(&e) => {}
            Err(e) => {
                log(&format!("input: touch or pen: {e}"));
                self.last_error = Some(e);
            }
        }
    }

    /// Tells programs that the touchpad's scrolling is over, once it is: otherwise what they do with
    /// it, like swiping back a page, stays half done.
    fn end_scroll(&mut self) {
        if self.devices.as_ref().is_some_and(|d| d.scroll_over_in(Instant::now()) == Some(Duration::ZERO)) {
            self.with(|d| d.scroll_over());
        }
    }

    /// Before the devices go. Touchscreen and pen are only among them where the desktop takes fingers itself.
    fn close(&mut self) {
        if self.pointers.device.fingers {
            self.release_all();
        }
        self.release_held();
        if let Some(rest) = self.devices.as_ref().and_then(|d| d.scroll_over_in(Instant::now())) {
            std::thread::sleep(rest);
            self.end_scroll();
        }
        self.devices = None;
    }

    fn stop_typing(&mut self, why: &str) {
        let keys = self.held.typing();
        if !keys.is_empty() {
            log(&format!("input: {why}; releasing {}", describe(&keys)));
            keys.into_iter().for_each(|r| self.release(r));
        }
    }

    fn release_all(&mut self) {
        let r = self.pointers.release_all();
        self.point_failed(r);
        self.release_held();
    }

    fn release_held(&mut self) {
        let all = self.held.all();
        if !all.is_empty() {
            log(&format!("input: releasing {}", describe(&all)));
        }
        all.into_iter().for_each(|r| self.release(r));
    }
}

impl InputSink for Injector {
    fn hold(&self) -> Hold {
        super::curtain::hold()
    }
    fn hold_begins(&mut self) {
        self.stop_typing("the viewer's input has to wait for a moment");
        if self.devices.as_ref().is_some_and(|d| d.scroll_over_in(Instant::now()).is_some()) {
            self.with(|d| d.scroll_over());
        }
    }
    fn handle(&mut self, ev: &InputEvent) {
        self.active.note();
        match *ev {
            InputEvent::Touch(_) | InputEvent::Pen(_) => {
                let display = self.display.clone();
                self.point(0, &display, ev);
            }
            InputEvent::MouseMove { x, y } => {
                self.with(|d| d.motion(x, y));
            }
            InputEvent::MouseButton { button, down } => {
                if self.held.button(button, down) {
                    if down {
                        self.with(|d| d.button(button, true));
                    } else {
                        self.release(Release::Button(button));
                    }
                }
            }
            InputEvent::Wheel { dx, dy, precise: _ } => {
                self.with(|d| d.wheel(dx, dy));
            }
            InputEvent::Key { usage, down } => {
                if hid_to_evdev(usage).is_none() {
                    return;
                }
                // The desktop repeats held keys itself; the viewer's repeats are dropped.
                let repeat = down && self.held.all().contains(&Release::Key(usage));
                if self.held.key(usage, down) && !repeat {
                    if down {
                        self.with(|d| d.key(usage, true));
                    } else {
                        self.release(Release::Key(usage));
                    }
                }
            }
            // With one of these held it would be a shortcut.
            InputEvent::Text(ref t) => {
                if !self.held.all().iter().any(|r| matches!(r, Release::Key(usage) if SHORTCUT.contains(usage))) {
                    let mut complete = false;
                    let sent = self.with(|d| complete = d.text(t.as_str()));
                    self.text_missing |= !sent || !complete;
                }
            }
            InputEvent::ReleaseAll => self.release_all(),
            // Not offered (`caps`).
            InputEvent::MouseDelta { .. } | InputEvent::Locks(_) | InputEvent::Consumer { .. } => {}
        }
    }

    fn text_missing(&mut self) -> bool {
        std::mem::take(&mut self.text_missing)
    }

    fn caps(&self) -> u32 {
        if self.devices.as_ref().map_or_else(self.will_type, |d| d.types_text()) { INPUT_CAPS_TEXT } else { 0 }
    }

    fn pointer_caps(&self) -> u32 {
        if self.pointers.device.kernel.is_none() {
            return 0;
        }
        // Alone, a display gets them anyway.
        let alone = || Desktop::open().is_ok_and(|(_, _, _, d)| d.outputs.iter().filter(|o| o.is_on()).count() == 1);
        let usable = if seat::can_tell() { uinput::usable() } else { Err("systemd-logind can’t be asked who is at the screen".into()) };
        let own = if self.pointers.device.fingers { INPUT_CAPS_TOUCH } else { 0 };
        let rest = if own != 0 { "the pen arrives" } else { "touch and pen arrive" };
        match usable {
            Ok(()) if (self.pointers.device.bind)(0, &self.display) || alone() => return INPUT_CAPS_TOUCH | INPUT_CAPS_PEN,
            Ok(()) => log(&format!("input: {rest} as a mouse: this desktop can't tie such a device to one of its displays")),
            Err(e) => log(&format!("input: {rest} as a mouse: {e}")),
        }
        own
    }

    fn move_on(&mut self, out: &OutputInfo, fresh: bool, x: f32, y: f32) {
        self.active.note();
        self.with(|d| d.motion_on(&out.name, fresh, x, y));
    }

    fn point_on(&mut self, stream: u8, out: &OutputInfo, ev: &InputEvent) {
        self.active.note();
        self.point(stream, &out.name, ev);
    }

    fn leave(&mut self, stream: u8) {
        let r = self.pointers.leave(stream);
        self.point_failed(r);
        self.bound.remove(&stream);
        self.touched.remove(&stream);
    }

    fn set_output(&mut self, out: &OutputInfo) {
        self.leave(0);
        // The pointer is bound to a display object of its connection: connect again.
        self.close();
        self.display = out.name.clone();
        self.last_try = None;
        self.connect();
    }

    fn retry_due(&mut self) {
        self.end_scroll();
        match self.pointers.expire(Instant::now()) {
            Ok(true) => log("input: nothing from the viewer for a while; ending its touch or pen"),
            r => self.point_failed(r.map(drop)),
        }
    }

    /// Programs repeat a held key until they are told that it was released.
    fn viewer_silent(&mut self) {
        self.stop_typing(&format!("nothing from the viewer for {} s", VIEWER_SILENT.as_secs()));
    }

    fn finish(&mut self) {
        self.release_all();
        self.close();
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.finish();
    }
}

#[derive(Default)]
struct State {
    /// The desktop's keymap: xkb text in a file, and its length.
    keymap: Option<(OwnedFd, u32)>,
    /// Active XKB layout group if the compositor reports it.
    group: xkb::LayoutIndex,
    /// The desktop has done everything asked of it before the devices went.
    closed: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(s: &mut Self, _: &wl_keyboard::WlKeyboard, ev: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } => {
                s.keymap = Some((fd, size));
            }
            wl_keyboard::Event::Modifiers { group, .. } => s.group = group,
            _ => {}
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(s: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        s.closed = true;
    }
}
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);
delegate_noop!(State: ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ZwlrVirtualPointerV1);

/// The modifier state of the virtual keyboard.
struct Xkb(xkb::State);

// SAFETY: xkbcommon isn't thread-safe because its reference counts aren't atomic. This state holds
// the only references to its keymap and context (`Virtual::new` drops its own before this can
// move to another thread), and it is used by one thread at a time (`&mut`).
unsafe impl Send for Xkb {}

/// A touchpad's scrolling that programs haven't been told the end of.
#[derive(Default)]
pub struct Scroll {
    last: Option<Instant>,
    vertical: bool,
    horizontal: bool,
}

impl Scroll {
    pub fn moved(&mut self, horizontal: bool, vertical: bool) {
        self.last = Some(Instant::now());
        self.horizontal |= horizontal;
        self.vertical |= vertical;
    }

    /// How long until it counts as over; None = there is none.
    pub fn over_in(&self, now: Instant) -> Option<Duration> {
        self.last.map(|t| SCROLL_OVER.saturating_sub(now.saturating_duration_since(t)))
    }
}

/// Hyprland's way: its virtual keyboard and pointer.
pub struct Virtual {
    conn: Connection,
    q: EventQueue<State>,
    state: State,
    keyboard: ZwpVirtualKeyboardV1,
    pointer: ZwlrVirtualPointerV1,
    /// Pointers for the displays sent next to the main one, by name. On this connection, so that a
    /// button comes after the motion before it. None = the desktop has no such display.
    others: Vec<(String, Option<ZwlrVirtualPointerV1>)>,
    pointers: ZwlrVirtualPointerManagerV1,
    seat: wl_seat::WlSeat,
    globals: GlobalList,
    desktop: EventQueue<Desktop>,
    xkb: Xkb,
    chars: Chars,
    /// Modifier state the desktop was last told.
    mods: (u32, u32, u32, u32),
    scroll: Scroll,
}

impl Virtual {
    pub fn new(display: &str) -> Result<Virtual, String> {
        let s = Setup::new(Some(display))?;
        let mut q: EventQueue<State> = s.conn.new_event_queue();
        let qh = q.handle();
        let need = |e: wayland_client::globals::BindError| format!("this desktop doesn't take input from programs ({e})");
        let keyboards: ZwpVirtualKeyboardManagerV1 = s.globals.bind(&qh, 1..=1, ()).map_err(need)?;
        let pointers: ZwlrVirtualPointerManagerV1 = s.globals.bind(&qh, 2..=2, ()).map_err(need)?;
        let seat: wl_seat::WlSeat = s.globals.bind(&qh, 1..=7, ()).map_err(need)?;
        let mut state = State::default();
        if s.seat_has()?.contains(wl_seat::Capability::Keyboard) {
            // The desktop's own keymap arrives with a normal keyboard object, which isn't needed after.
            let normal = seat.get_keyboard(&qh, ());
            wait_until(&mut q, &mut state, Duration::from_secs(2), "keyboard layout", |s| s.keymap.is_some())?;
            if seat_version(&seat) >= 3 {
                normal.release();
            }
        } else {
            // No keyboard at this computer, so there is no layout in use either.
            state.keymap = Some(usual_keymap()?);
        }
        let (fd, size) = state.keymap.take().ok_or("no keyboard layout")?;
        let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
        keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1 as u32, fd.as_fd(), size);
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        // SAFETY: the keymap file from the desktop or `usual_keymap`, of the size it gave; mapped
        // privately.
        let keymap = unsafe { xkb::Keymap::new_from_fd(&ctx, fd, size as usize, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) }
            .ok()
            .flatten()
            .ok_or("the desktop's keyboard layout can't be read")?;
        let pointer = pointers.create_virtual_pointer_with_output(Some(&seat), Some(&s.output.proxy), &qh, ());
        let mut d = Virtual { conn: s.conn, q, state, keyboard, pointer, others: vec![], pointers, seat, globals: s.globals, desktop: s.q, xkb: Xkb(xkb::State::new(&keymap)), chars: chars(&keymap), mods: (0, 0, 0, 0), scroll: Scroll::default() };
        d.flush()?;
        Ok(d)
    }

    fn time() -> u32 {
        (monotonic_us() / 1000) as u32
    }
}

impl Devices for Virtual {
    fn key(&mut self, usage: u16, down: bool) {
        let Some(code) = hid_to_evdev(usage) else { return };
        self.keyboard.key(Self::time(), code, down as u32);
        self.xkb.0.update_key(xkb::Keycode::new(code + 8), if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up });
        let mods = (
            self.xkb.0.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            self.xkb.0.serialize_mods(xkb::STATE_MODS_LATCHED),
            self.xkb.0.serialize_mods(xkb::STATE_MODS_LOCKED),
            self.xkb.0.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        );
        if mods != self.mods {
            self.mods = mods;
            self.keyboard.modifiers(mods.0, mods.1, mods.2, mods.3);
        }
    }

    fn types_text(&self) -> bool {
        true
    }

    /// Types what the keyboard layout in use has a key for, and leaves out the rest: a layout made for the
    /// occasion would reach X11 programs too late, and they would type something else.
    fn text(&mut self, text: &str) -> bool {
        let layout = self.xkb.0.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
        let mut complete = true;
        for c in text.chars() {
            let Some(&(code, mods)) = self.chars.get(&(layout, c)) else {
                complete = false;
                continue;
            };
            // Neither a held Shift nor Caps Lock changes the text.
            self.keyboard.modifiers(mods, 0, 0, layout);
            self.keyboard.key(Self::time(), code - 8, 1);
            self.keyboard.key(Self::time(), code - 8, 0);
        }
        self.keyboard.modifiers(self.mods.0, self.mods.1, self.mods.2, self.mods.3);
        complete
    }

    fn motion(&mut self, x: f32, y: f32) {
        moved(&self.pointer, x, y);
    }

    fn motion_on(&mut self, display: &str, fresh: bool, x: f32, y: f32) {
        if fresh {
            self.others.retain(|(n, p)| {
                let keep = n != display;
                if let (false, Some(p)) = (keep, p) {
                    p.destroy();
                }
                keep
            });
        }
        if !self.others.iter().any(|(n, _)| n == display) {
            let outputs = Desktop::read(&self.globals, &mut self.desktop).map(|d| d.outputs).unwrap_or_default();
            let output = outputs.iter().find(|o| o.is_on() && o.name == display);
            let pointer = output.map(|o| self.pointers.create_virtual_pointer_with_output(Some(&self.seat), Some(&o.proxy), &self.q.handle(), ()));
            self.others.push((display.into(), pointer));
        }
        if let Some(p) = self.others.iter().find(|(n, _)| n == display).and_then(|(_, p)| p.as_ref()) {
            moved(p, x, y);
        }
    }

    fn button(&mut self, b: u8, down: bool) {
        let Some(code) = button_to_evdev(b) else { return };
        let state = if down { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released };
        self.pointer.button(Self::time(), code, state);
        self.pointer.frame();
    }

    /// Notches: up and right are positive on the wire, down and right in Wayland.
    fn wheel(&mut self, dx: f32, dy: f32) {
        let mut any = false;
        for (axis, notches) in [(wl_pointer::Axis::VerticalScroll, -dy as f64), (wl_pointer::Axis::HorizontalScroll, dx as f64)] {
            if notches == 0.0 {
                continue;
            }
            any = true;
            if notches.fract() == 0.0 {
                self.pointer.axis_discrete(Self::time(), axis, notches * NOTCH, notches as i32);
                self.pointer.axis_source(wl_pointer::AxisSource::Wheel);
            } else {
                // A touchpad: smooth, without wheel clicks. Marked as one, so that the user's settings for
                // touchpads apply. Programs turn it into very different distances (Chrome multiplies by
                // 12), which Omarchy evens out there, for each program.
                self.pointer.axis(Self::time(), axis, notches * NOTCH);
                self.pointer.axis_source(wl_pointer::AxisSource::Finger);
                let vertical = axis == wl_pointer::Axis::VerticalScroll;
                self.scroll.moved(!vertical, vertical);
            }
        }
        if any {
            self.pointer.frame();
        }
    }

    fn scroll_over_in(&self, now: Instant) -> Option<Duration> {
        self.scroll.over_in(now)
    }

    fn scroll_over(&mut self) {
        let was = std::mem::take(&mut self.scroll);
        for (axis, _) in [(wl_pointer::Axis::VerticalScroll, was.vertical), (wl_pointer::Axis::HorizontalScroll, was.horizontal)].into_iter().filter(|a| a.1) {
            self.pointer.axis_stop(Self::time(), axis);
            // The source belongs to the axis named last; a wheel may have been used since.
            self.pointer.axis_source(wl_pointer::AxisSource::Finger);
        }
        self.pointer.frame();
    }

    /// Sends what is queued and reads what came in, without waiting.
    fn flush(&mut self) -> Result<(), String> {
        wait(&mut self.q, &mut self.state, Duration::ZERO, None)
    }
}

fn moved(pointer: &ZwlrVirtualPointerV1, x: f32, y: f32) {
    // Finer than a pixel on any display; the pointer is bound to one of them.
    const EXTENT: u32 = 1 << 20;
    let at = |v: f32| ((v.clamp(0.0, 1.0) as f64) * (EXTENT - 1) as f64).round() as u32;
    pointer.motion_absolute(Virtual::time(), at(x), at(y), EXTENT, EXTENT);
    pointer.frame();
}

/// What each layout of a keymap can type with one key: the xkb keycode, and the modifiers it needs.
type Chars = HashMap<(xkb::LayoutIndex, char), (u32, xkb::ModMask)>;

fn compile_keymap(fd: OwnedFd, size: u32) -> Result<xkb::Keymap, String> {
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    // SAFETY: the keymap file from the desktop or `usual_keymap`, of the size it gave; mapped privately.
    unsafe { xkb::Keymap::new_from_fd(&ctx, fd, size as usize, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) }
        .ok()
        .flatten()
        .ok_or_else(|| "the desktop's keyboard layout can't be read".into())
}

/// Live Wayland keyboard listener so `KeycodeTyper` follows layout switches (e.g. Mutter emitting a
/// fresh `wl_keyboard.keymap` when the active input source changes).
struct KeymapWatch {
    _conn: Connection,
    q: EventQueue<State>,
    state: State,
    seat: wl_seat::WlSeat,
    keyboard: wl_keyboard::WlKeyboard,
}

impl Drop for KeymapWatch {
    fn drop(&mut self) {
        if seat_version(&self.seat) >= 3 {
            self.keyboard.release();
        }
    }
}

/// Types text through desktops that only take evdev keycodes (GNOME, KDE, portal): reads the
/// desktop's XKB keymap, maps each typeable character to its evdev keycode plus the non-locking
/// evdev modifier keycodes (Shift, AltGr / Level3, etc.) needed to produce it, and temporarily
/// releases any viewer-held modifier keys around the typed text so held Shift never flips case.
pub struct KeycodeTyper {
    /// `(layout, char) -> (evdev_code, modifier_evdev_codes)`
    table: HashMap<(xkb::LayoutIndex, char), (u32, Vec<u32>)>,
    /// Non-locking character-modifier evdev keycodes in this keymap (e.g. Shift_L, Shift_R, AltGr).
    mod_keys: HashMap<u32, xkb::ModMask>,
    /// Subset of `mod_keys` currently held down by the viewer (in press order).
    held_mods: Vec<u32>,
    /// Live listener for desktop keymap changes when opened via `from_desktop`.
    watch: Option<KeymapWatch>,
}

impl KeycodeTyper {
    pub fn from_desktop() -> Result<KeycodeTyper, String> {
        let s = Setup::new(None)?;
        let mut q: EventQueue<State> = s.conn.new_event_queue();
        let qh = q.handle();
        let mut state = State::default();
        if s.seat_has()?.contains(wl_seat::Capability::Keyboard) {
            let seat: wl_seat::WlSeat = s.globals.bind(&qh, 1..=7, ()).map_err(|e| format!("seat: {e}"))?;
            let keyboard = seat.get_keyboard(&qh, ());
            wait_until(&mut q, &mut state, Duration::from_secs(2), "keyboard layout", |s| s.keymap.is_some())?;
            let (fd, size) = state.keymap.take().ok_or("no keyboard layout")?;
            let map = compile_keymap(fd, size)?;
            let mut typer = KeycodeTyper::from_keymap(&map);
            typer.watch = Some(KeymapWatch { _conn: s.conn, q, state, seat, keyboard });
            Ok(typer)
        } else {
            let (fd, size) = usual_keymap()?;
            let map = compile_keymap(fd, size)?;
            Ok(KeycodeTyper::from_keymap(&map))
        }
    }

    pub fn from_keymap(keymap: &xkb::Keymap) -> KeycodeTyper {
        let mut typer = KeycodeTyper { table: HashMap::new(), mod_keys: HashMap::new(), held_mods: Vec::new(), watch: None };
        typer.set_keymap(keymap);
        typer
    }

    /// Rebuilds the character and modifier tables from `keymap`, preserving currently held modifiers
    /// that still exist in the new layout.
    pub fn set_keymap(&mut self, keymap: &xkb::Keymap) {
        // Never use shortcut or lock modifiers when synthesizing typed text.
        let never: xkb::ModMask = [xkb::MOD_NAME_CTRL, xkb::MOD_NAME_ALT, xkb::MOD_NAME_LOGO, xkb::MOD_NAME_CAPS, "Mod2"]
            .iter()
            .map(|m| keymap.mod_get_index(m))
            .filter(|&i| i != xkb::MOD_INVALID)
            .fold(0, |all, i| all | 1 << i);

        let mut mod_keys: HashMap<u32, xkb::ModMask> = HashMap::new();
        let mut bit_to_evdev: BTreeMap<xkb::ModMask, u32> = BTreeMap::new();

        for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
            if code < 8 || is_keypad(code - 8) {
                continue;
            }
            let key = xkb::Keycode::new(code);
            let mut st = xkb::State::new(keymap);
            st.update_key(key, xkb::KeyDirection::Down);
            let depressed = st.serialize_mods(xkb::STATE_MODS_DEPRESSED);
            let locked = st.serialize_mods(xkb::STATE_MODS_LOCKED);
            let latched = st.serialize_mods(xkb::STATE_MODS_LATCHED);
            if depressed.count_ones() != 1 || locked != 0 || latched != 0 || (depressed & never) != 0 {
                continue;
            }
            let evdev = code - 8;
            mod_keys.insert(evdev, depressed);
            // Prefer the lower evdev keycode (e.g. Left Shift 42 over Right Shift 54).
            bit_to_evdev.entry(depressed).and_modify(|cur| *cur = (*cur).min(evdev)).or_insert(evdev);
        }

        let supported: xkb::ModMask = bit_to_evdev.keys().copied().fold(0, |a, b| a | b);
        let mut table: HashMap<(xkb::LayoutIndex, char), (u32, Vec<u32>)> = HashMap::new();

        for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
            let key = xkb::Keycode::new(code);
            if code < 8 || is_keypad(code - 8) {
                continue;
            }
            for layout in 0..keymap.num_layouts_for_key(key) {
                for level in 0..keymap.num_levels_for_key(key, layout) {
                    let [sym] = keymap.key_get_syms_by_level(key, layout, level) else { continue };
                    let Some(c) = char::from_u32(xkb::keysym_to_utf32(*sym)).filter(|c| !c.is_control()) else { continue };
                    let mut masks = [0; 16];
                    let n = keymap.key_get_mods_for_level(key, layout, level, &mut masks);
                    let Some(&mods) = masks[..n].iter().filter(|&&m| (m & !supported) == 0).min_by_key(|m| m.count_ones()) else {
                        continue;
                    };
                    let mut needed: Vec<u32> = bit_to_evdev.iter().filter(|&(&bit, _)| (mods & bit) != 0).map(|(_, &k)| k).collect();
                    needed.sort_unstable();
                    let evdev = code - 8;
                    let replace = match table.get(&(layout, c)) {
                        None => true,
                        Some((_, cur)) => needed.len() < cur.len(),
                    };
                    if replace {
                        table.insert((layout, c), (evdev, needed));
                    }
                }
            }
        }

        self.table = table;
        self.mod_keys = mod_keys;
        self.held_mods.retain(|k| self.mod_keys.contains_key(k));
    }

    /// Picks up any fresh keymap sent by the desktop since the last call without blocking.
    fn refresh(&mut self) {
        let latest = if let Some(w) = &mut self.watch {
            if take_arrived(&mut w.q, &mut w.state).is_ok() {
                w.state.keymap.take()
            } else {
                None
            }
        } else {
            None
        };
        if let Some((fd, size)) = latest {
            if let Ok(map) = compile_keymap(fd, size) {
                self.set_keymap(&map);
            }
        }
    }

    /// Tracks viewer-held modifier keys so `type_text` can temporarily lift them.
    pub fn note_key(&mut self, evdev: u32, down: bool) {
        if !self.mod_keys.contains_key(&evdev) {
            return;
        }
        if down {
            if !self.held_mods.contains(&evdev) {
                self.held_mods.push(evdev);
            }
        } else {
            self.held_mods.retain(|&k| k != evdev);
        }
    }

    /// Types the characters of `text` that `layout` (or the desktop's reported active group) can
    /// produce via `send(evdev, down)`. Temporarily releases any viewer-held modifier keys (such as
    /// Shift) while typing and restores them afterwards, never leaving a synthesized modifier pressed.
    /// Returns false if the layout lacks any of the characters.
    pub fn type_text(&mut self, text: &str, layout: Option<xkb::LayoutIndex>, mut send: impl FnMut(u32, bool)) -> bool {
        self.refresh();
        let layout = layout.unwrap_or_else(|| self.watch.as_ref().map_or(0, |w| w.state.group));
        let mut complete = true;
        let mut seq: Vec<&(u32, Vec<u32>)> = Vec::new();
        for c in text.chars() {
            if let Some(entry) = self.table.get(&(layout, c)) {
                seq.push(entry);
            } else {
                complete = false;
            }
        }
        if seq.is_empty() {
            return complete;
        }
        for &held in &self.held_mods {
            send(held, false);
        }
        for &(code, ref mods) in seq {
            for &m in mods {
                send(m, true);
            }
            send(code, true);
            send(code, false);
            for &m in mods.iter().rev() {
                send(m, false);
            }
        }
        for &held in &self.held_mods {
            send(held, true);
        }
        complete
    }
}

fn chars(keymap: &xkb::Keymap) -> Chars {
    // With these a program would see a shortcut, whatever the layout says.
    let never: xkb::ModMask = [xkb::MOD_NAME_CTRL, xkb::MOD_NAME_ALT, xkb::MOD_NAME_LOGO]
        .iter()
        .map(|m| keymap.mod_get_index(m))
        .filter(|&i| i != xkb::MOD_INVALID)
        .fold(0, |all, i| all | 1 << i);
    let mut out = Chars::new();
    for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
        let key = xkb::Keycode::new(code);
        // Keys the virtual keyboard can press; the ones on the keypad depend on Num Lock.
        if code < 8 || is_keypad(code - 8) {
            continue;
        }
        for layout in 0..keymap.num_layouts_for_key(key) {
            for level in 0..keymap.num_levels_for_key(key, layout) {
                let [sym] = keymap.key_get_syms_by_level(key, layout, level) else { continue };
                let Some(c) = char::from_u32(xkb::keysym_to_utf32(*sym)).filter(|c| !c.is_control()) else { continue };
                let mut masks = [0; 16];
                let n = keymap.key_get_mods_for_level(key, layout, level, &mut masks);
                if let Some(&mods) = masks[..n].iter().filter(|&&m| m & never == 0).min_by_key(|m| m.count_ones()) {
                    // Of several keys the one that needs less.
                    let best = out.entry((layout, c)).or_insert((code, mods));
                    if mods.count_ones() < best.1.count_ones() {
                        *best = (code, mods);
                    }
                }
            }
        }
    }
    out
}

/// evdev codes of the keypad's keys.
fn is_keypad(code: u32) -> bool {
    matches!(code, 55 | 69 | 71..=83 | 95 | 96 | 98 | 117 | 118 | 121 | 179 | 180)
}

/// The system's default layout (xkbcommon's, or what XKB_DEFAULT_LAYOUT says), as the desktop would send
/// it: a file with a terminated text.
fn usual_keymap() -> Result<(OwnedFd, u32), String> {
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_names(&ctx, "", "", "", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).ok_or("there is no keyboard layout")?;
    let text = std::ffi::CString::new(map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)).map_err(|e| e.to_string())?;
    let text = text.as_bytes_with_nul();
    // SAFETY: a new descriptor that nothing else owns, checked before it is used.
    let fd = unsafe {
        let fd = libc::memfd_create(c"glide-keymap".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        OwnedFd::from_raw_fd(fd)
    };
    let mut file = std::fs::File::from(fd);
    file.write_all(text).map_err(|e| e.to_string())?;
    Ok((file.into(), text.len() as u32))
}

fn seat_version(seat: &wl_seat::WlSeat) -> u32 {
    wayland_client::Proxy::version(seat)
}

impl Drop for Virtual {
    fn drop(&mut self) {
        self.pointer.destroy();
        self.others.iter().filter_map(|(_, p)| p.as_ref()).for_each(|p| p.destroy());
        self.keyboard.destroy();
        // A desktop throws away what it hasn't read yet when the connection closes: without its
        // answer, the last releases and the end of scrolling would be lost.
        self.conn.display().sync(&self.q.handle(), ());
        let _ = wait_until(&mut self.q, &mut self.state, Duration::from_millis(500), "end of input", |s| s.closed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::LocalClip;
    use crate::host::clipboard::ClipSync;
    use crate::protocol::{ClipboardData, ClipboardPrivacy, ClientMsg, CLIPBOARD_MAX_BYTES};

    const COPIED: &str = "divorce-papers";

    /// US, German (ß without a modifier, @ with AltGr) and Greek beside US: every character comes from a key
    /// that types it, and what a layout doesn't have isn't there.
    #[test]
    fn text_is_typed_with_the_layouts_own_keys() {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = |layout| xkb::Keymap::new_from_names(&ctx, "evdev", "pc105", layout, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        for (layout, has, lacks) in [("us", "aA1!\"~ zZ@", "ßé字👩"), ("de", "aAßzZ@€{äÄ ", "字👩"), ("us,gr", "aAz", "ßα"), ("fr", "aéèç@1", "字👩")] {
            let m = map(layout);
            let all = chars(&m);
            for c in has.chars() {
                let &(code, mods) = all.get(&(0, c)).unwrap_or_else(|| panic!("{layout}: no {c}"));
                // As a program works it out.
                let mut s = xkb::State::new(&m);
                s.update_mask(mods, 0, 0, 0, 0, 0);
                assert_eq!(s.key_get_utf8(xkb::Keycode::new(code)), c.to_string(), "{layout}");
            }
            assert!(lacks.chars().all(|c| !all.contains_key(&(0, c))), "{layout}");
        }
        let two = chars(&map("us,gr"));
        assert!(two.contains_key(&(1, 'α')) && !two.contains_key(&(1, 'a')));
    }

    /// `KeycodeTyper` types every layout character via evdev keycodes (for GNOME, KDE, portal),
    /// handles viewer-held Shift without flipping case, supports multi-layout switching, skips
    /// unmapped characters, and never leaves a modifier stuck.
    #[test]
    fn keycode_typer_matches_xkb_across_layouts_and_held_shift() {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = |layout| xkb::Keymap::new_from_names(&ctx, "evdev", "pc105", layout, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        let feed = |m: &xkb::Keymap, layout: u32, typer: &mut KeycodeTyper, init_held: &[u32], text: &str| -> (String, (u32, u32, u32)) {
            let mut st = xkb::State::new(m);
            st.update_mask(0, 0, 0, 0, 0, layout);
            for &k in init_held {
                st.update_key(xkb::Keycode::new(k + 8), xkb::KeyDirection::Down);
            }
            let before = (
                st.serialize_mods(xkb::STATE_MODS_DEPRESSED),
                st.serialize_mods(xkb::STATE_MODS_LATCHED),
                st.serialize_mods(xkb::STATE_MODS_LOCKED),
            );
            let mut out = String::new();
            let complete = typer.type_text(text, Some(layout), |evdev, down| {
                let kc = xkb::Keycode::new(evdev + 8);
                if down {
                    let s = st.key_get_utf8(kc);
                    if !s.is_empty() && !s.chars().all(char::is_control) {
                        out.push_str(&s);
                    }
                }
                st.update_key(kc, if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up });
            });
            let after = (
                st.serialize_mods(xkb::STATE_MODS_DEPRESSED),
                st.serialize_mods(xkb::STATE_MODS_LATCHED),
                st.serialize_mods(xkb::STATE_MODS_LOCKED),
            );
            assert_eq!(complete, out == text);
            assert_eq!(after, before, "modifier state drifted after typing");
            (out, after)
        };

        for (layout, sample, expected) in [
            ("us", "aA1!\"~ zZ@字👩", "aA1!\"~ zZ@"),
            ("de", "aAßzZ@€{äÄ 字👩", "aAßzZ@€{äÄ "),
            ("fr", "aéèç@1字👩", "aéèç@1"),
        ] {
            let m = map(layout);
            let mut typer = KeycodeTyper::from_keymap(&m);
            let (got, _) = feed(&m, 0, &mut typer, &[], sample);
            assert_eq!(got, expected, "{layout} without held Shift");
            // Viewer holds Left Shift (evdev 42): typed text must still arrive with exact case.
            typer.note_key(42, true);
            let (got, _) = feed(&m, 0, &mut typer, &[42], sample);
            assert_eq!(got, expected, "{layout} with Left Shift held");
            // Unmapped-only text emits no key events at all (doesn't touch held Shift).
            let mut events = 0usize;
            assert!(!typer.type_text("字👩", Some(0), |_, _| events += 1));
            assert_eq!(events, 0, "{layout}: unmapped text must emit nothing");
            typer.note_key(42, false);
        }

        // Second layout (Greek in `us,gr`).
        let m = map("us,gr");
        let mut typer = KeycodeTyper::from_keymap(&m);
        let (got, _) = feed(&m, 1, &mut typer, &[], "αβΑΒa");
        assert_eq!(got, "αβΑΒ", "Greek layout 1");

        // Live keymap replacement (as Mutter sends when switching input source from `us` to `de`)
        // preserves held Shift and switches to the new layout's keys.
        let us = map("us");
        let de = map("de");
        let mut live = KeycodeTyper::from_keymap(&us);
        live.note_key(42, true);
        live.set_keymap(&de);
        let (got, _) = feed(&de, 0, &mut live, &[42], "ßäÄ@");
        assert_eq!(got, "ßäÄ@", "switched keymap keeps held Shift clean");
    }

    /// Types into the program that has the keyboard on the desktop `WAYLAND_DISPLAY`: what the layout has arrives
    /// as it is, also with Shift held; nothing arrives while Ctrl is.
    #[test]
    #[ignore = "needs a desktop: sway --config with `exec foot sh -c 'cat > FILE'`"]
    fn types_on_a_desktop() {
        let text = |t: &str| InputEvent::Text(crate::protocol::InputText::new(t.into()).unwrap());
        let key = |usage, down| InputEvent::Key { usage, down };
        let mut i = without_desktop();
        i.display = std::env::var("GLIDE_TEST_DISPLAY").unwrap();
        i.last_try = None;
        i.connect();
        assert!(i.devices.is_some(), "{:?}", i.last_error);
        // On a desktop without a keyboard, programs first have to hear that there is one now.
        std::thread::sleep(Duration::from_millis(500));
        i.handle(&text("aA1!@~ ll字x"));
        i.handle(&key(0xE1, true));
        i.handle(&text("small"));
        i.handle(&key(0xE1, false));
        i.handle(&key(0xE0, true));
        i.handle(&text("c"));
        i.handle(&key(0xE0, false));
        i.handle(&text(&std::env::var("GLIDE_TEST_TEXT").unwrap_or_default()));
        i.handle(&key(0x28, true));
        i.handle(&key(0x28, false));
        i.finish();
    }

    /// The end comes after the time in which programs would make momentum of their own from it.
    #[test]
    fn a_touchpads_scrolling_ends_after_a_pause() {
        let (t, ms) = (Instant::now(), Duration::from_millis);
        let mut s = Scroll::default();
        assert_eq!(s.over_in(t), None, "nothing to end");
        s.last = Some(t);
        assert_eq!(s.over_in(t + ms(100)), Some(ms(150)));
        assert_eq!(s.over_in(t + ms(250)), Some(ms(0)));
        assert_eq!(s.over_in(t + ms(900)), Some(ms(0)));
    }

    #[test]
    fn devices_are_tied_to_their_display_again() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let b = Bound { display: "DP-1".into(), used: t };
        assert!(unbound(None, "DP-1", false, t));
        assert!(!unbound(Some(&b), "DP-1", false, t + s(10)) && unbound(Some(&b), "DP-1", false, t + s(11)));
        assert!(!unbound(Some(&b), "DP-1", true, t + s(60)), "not in the middle of a touch");
        assert!(unbound(Some(&b), "DP-2", true, t), "the stream shows another display");
        assert_eq!(uinput::names(0), ["glide-touchscreen", "glide-pen"]);
        assert_ne!(uinput::names(1), uinput::names(2));
    }

    fn without_desktop() -> Injector {
        Injector {
            text_missing: false,
            held: Held::default(),
            connect_to: Box::new(|_| Err(String::new())),
            will_type: || false,
            devices: None,
            last_try: Some(Instant::now()),
            last_error: None,
            active: Arc::default(),
            display: String::new(),
            pointers: Contacts::new(Pointing::usual()),
            bound: BTreeMap::new(),
            touched: BTreeMap::new(),
        }
    }

    #[test]
    fn missing_characters_are_reported_once() {
        struct Keyboard { fail_flush: bool }
        impl Devices for Keyboard {
            fn text(&mut self, text: &str) -> bool { text.is_ascii() }
            fn key(&mut self, _: u16, _: bool) {}
            fn motion(&mut self, _: f32, _: f32) {}
            fn button(&mut self, _: u8, _: bool) {}
            fn wheel(&mut self, _: f32, _: f32) {}
            fn flush(&mut self) -> Result<(), String> {
                if self.fail_flush { Err("gone".into()) } else { Ok(()) }
            }
        }
        let mut i = without_desktop();
        let text = |s: &str| InputEvent::Text(crate::protocol::InputText::new(s.into()).unwrap());
        i.will_type = || true;
        assert_eq!(i.caps(), INPUT_CAPS_TEXT);
        i.last_try = None;
        i.handle(&text("ok"));
        assert!(i.text_missing(), "no keyboard after trying to connect");
        assert!(!i.text_missing());
        i.devices = Some(Box::new(Keyboard { fail_flush: true }));
        i.handle(&text("ok"));
        assert!(i.text_missing(), "the desktop connection failed while sending");
        assert!(!i.text_missing());
        i.devices = Some(Box::new(Keyboard { fail_flush: false }));
        i.handle(&text("ok"));
        assert!(!i.text_missing());
        i.handle(&text("aäöü"));
        i.handle(&text("👩"));
        i.handle(&text("ok"));
        assert!(i.text_missing());
        assert!(!i.text_missing());
        i.handle(&InputEvent::Key { usage: 0xe0, down: true });
        i.handle(&text("ä"));
        assert!(!i.text_missing(), "Ctrl prevented typing");
    }

    #[test]
    fn fingers_have_numbers_from_0() {
        let c = |id, phase| Contact { id, phase, x: 0.5, y: 0.5, pressure: 0 };
        let mut f = Fingers::default();
        assert_eq!(f.number(&c(7, Phase::Moved)), None, "it never went down here");
        assert_eq!([200, 7].map(|id| f.number(&c(id, Phase::Down))), [Some(0), Some(1)]);
        assert_eq!(f.number(&c(200, Phase::Up)), Some(0));
        assert_eq!((f.number(&c(9, Phase::Down)), f.number(&c(7, Phase::Moved))), (Some(0), Some(1)));
        assert_eq!((f.number(&c(9, Phase::Cancelled)), f.number(&c(7, Phase::Up)), f.none()), (Some(0), Some(1), true));
        assert_eq!((0..11).filter_map(|id| f.number(&c(id, Phase::Down))).count(), TOUCH_MAX);
    }

    /// Where the desktop takes fingers itself, they never reach the kernel; and nothing stays down after a failure.
    #[test]
    fn fingers_go_the_desktops_own_way() {
        use std::sync::mpsc;
        struct Fake(mpsc::Sender<Vec<Phase>>, bool);
        impl Devices for Fake {
            fn key(&mut self, _: u16, _: bool) {}
            fn motion(&mut self, _: f32, _: f32) {}
            fn button(&mut self, _: u8, _: bool) {}
            fn wheel(&mut self, _: f32, _: f32) {}
            fn touch(&mut self, frame: &[OnDisplay]) {
                self.0.send(frame.iter().map(|(_, c)| c.phase).collect()).unwrap();
            }
            fn flush(&mut self) -> Result<(), String> {
                if self.1 { Err("gone".into()) } else { Ok(()) }
            }
        }
        let (tx, rx) = mpsc::channel();
        let mut i = without_desktop();
        i.pointers = Contacts::new(Pointing::gnome());
        assert!(i.pointer_caps() & INPUT_CAPS_TOUCH != 0, "needs no permission");
        assert_eq!(i.caps(), 0);
        i.will_type = || true;
        assert_eq!(i.caps(), INPUT_CAPS_TEXT, "GNOME's devices come with the first picture");
        i.devices = Some(Box::new(Fake(tx.clone(), false)));
        assert_eq!(i.caps(), 0, "typed text only where the desktop's way of taking it is known");
        let c = |phase| InputEvent::Touch(vec![Contact { id: 3, phase, x: 0.5, y: 0.5, pressure: 0 }]);
        i.handle(&c(Phase::Down));
        i.release_all();
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [[Phase::Down], [Phase::Cancelled]]);
        i.devices = Some(Box::new(Fake(tx, true)));
        i.handle(&c(Phase::Down));
        assert!(!i.pointers.any());
    }

    /// Ctrl+Backspace and a mouse button held while the viewer falls silent.
    #[test]
    fn a_silent_viewers_keys_stop_typing() {
        const BACKSPACE: u16 = 0x2A;
        const CTRL: u16 = 0xE0;
        let key = |usage, down| InputEvent::Key { usage, down };
        let rest = [Release::Button(0), Release::Key(CTRL)];
        let mut i = without_desktop();
        i.handle(&InputEvent::MouseButton { button: 0, down: true });
        i.handle(&key(CTRL, true));
        i.handle(&key(BACKSPACE, true));
        i.viewer_silent();
        assert_eq!(i.held.all(), rest);

        // Let go meanwhile: nothing left to release.
        assert!(!i.held.key(BACKSPACE, false));
        i.handle(&key(BACKSPACE, false));
        assert_eq!(i.held.all(), rest);

        // Still held: the viewer's repeat is a new press.
        i.handle(&key(BACKSPACE, true));
        assert!(i.held.holds(Release::Key(BACKSPACE)));

        i.finish();
        assert!(i.held.is_empty());
    }

    /// The same when its input has to wait. And a touchpad's scrolling is over then.
    #[test]
    fn when_input_has_to_wait_nothing_goes_on() {
        use std::sync::mpsc;
        struct Fake(mpsc::Sender<&'static str>);
        impl Devices for Fake {
            fn key(&mut self, _: u16, down: bool) {
                self.0.send(if down { "down" } else { "up" }).unwrap();
            }
            fn motion(&mut self, _: f32, _: f32) {}
            fn button(&mut self, _: u8, _: bool) {}
            fn wheel(&mut self, _: f32, _: f32) {}
            fn scroll_over_in(&self, _: Instant) -> Option<Duration> {
                Some(SCROLL_OVER)
            }
            fn scroll_over(&mut self) {
                self.0.send("over").unwrap();
            }
            fn flush(&mut self) -> Result<(), String> {
                Ok(())
            }
        }
        let (tx, rx) = mpsc::channel();
        let mut i = without_desktop();
        i.devices = Some(Box::new(Fake(tx)));
        [0xE1, 0x0D].into_iter().for_each(|usage| i.handle(&InputEvent::Key { usage, down: true }));
        i.hold_begins();
        assert_eq!(i.held.all(), [Release::Key(0xE1)]);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["down", "down", "up", "over"]);
        i.devices = None;
    }

    /// PRIVACY.md promises that this host's log doesn't say what was typed or copied. Runs
    /// `log_samples` in a process of its own and reads everything it logged.
    #[test]
    fn the_log_doesnt_say_what_was_typed_or_copied() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "host::linux::inject::tests::log_samples", "--ignored", "--nocapture"])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        assert!(out.status.success(), "{log}");
        for line in [
            "input: nothing from the viewer for 2 s; releasing 1 key\n",
            "input: the viewer's input has to wait for a moment; releasing 1 key\n",
            "input: releasing left button, 2 keys\n",
            "clipboard: content marked as a secret, not sent\n",
            "clipboard: text too large",
            "clipboard: ignoring ",
            "dropped: ",
        ] {
            assert!(log.contains(line), "nothing logged {line:?}:\n{log}");
        }
        assert!(!log.contains(COPIED), "the log has what was copied:\n{log}");
    }

    #[test]
    #[ignore = "the_log_doesnt_say_what_was_typed_or_copied runs it"]
    fn log_samples() {
        // A session whose viewer falls silent, and that ends, while keys are held.
        let mut i = without_desktop();
        i.held.key(0x07, true);
        i.held.key(0xE1, true);
        i.viewer_silent();
        i.held.key(0x07, true);
        i.hold_begins();
        i.held.key(0x07, true);
        i.held.key(0xE1, true);
        i.held.button(0, true);
        i.release_all();

        let sealer = crate::crypto::Sealer::new(&crate::identity::Identity::generate().public());
        let mut c = ClipSync::new(crate::net::Sender::with_writer(Box::new(std::io::sink()), None, sealer), Box::new(|| crate::lock::Lock::Open), true, false, true);
        c.start(1);
        let large = COPIED.repeat(CLIPBOARD_MAX_BYTES / COPIED.len() + 1);
        assert!(!c.changed(2, true));
        assert!(c.changed(3, false));
        c.local(LocalClip::Text(large.clone()), false, 3);
        let d = |text: &str| ClipboardData { seq: 1, text: Some(text.into()), ..Default::default() };
        assert!(c.incoming(d(&large), ClipboardPrivacy::Ordinary, 3).is_none());
        c.incoming(ClipboardData { seq: 2, text: None, png: Some(COPIED.into()), ..Default::default() }, ClipboardPrivacy::Ordinary, 3);
        assert!(c.incoming(d(COPIED), ClipboardPrivacy::Concealed, 3).is_some());

        // As the session logs a message it can't read.
        let mut m = ClientMsg::Clipboard(d(COPIED)).encode();
        m.truncate(m.len() - 1);
        eprintln!("dropped: {}", crate::host::stream::dispatch(&m).unwrap_err());
    }
}

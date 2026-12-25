//! Glide's own game controllers, touchscreen and pen on a Linux computer, through the kernel's uinput: programs
//! and the desktop take them for real devices (docs/design/CONTROLLERS.md).
//!
//! Whoever may write to `/dev/uinput` can type and click as anybody at this computer, so Linux keeps it to root.
//! Glide says what to do about that (`allow_command`) and changes nothing itself.

use super::pads::{PadDesk, Rumble, Support, VirtualPad};
use super::pointer::PointerDevice;
use crate::pads::{button, PadKind, PadState};
use crate::pointer::{Contact, PenState, Phase, PEN_BARREL, PEN_BARREL_2, TOUCH_MAX};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Lets the person signed in at this computer use uinput, until they sign out. The number has to be below
/// 73, where systemd hands such devices out.
pub const RULE: &str = r#"KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput""#;

/// What to type for it.
pub fn allow_command() -> String {
    format!("sudo modprobe uinput && echo '{RULE}' | sudo tee /etc/udev/rules.d/70-glide-uinput.rules && sudo udevadm control --reload && sudo udevadm trigger --name-match=uinput")
}

/// `phys` of every device made here starts with this, so that a viewer on this computer doesn't lend them on.
pub const PHYS: &str = "glide/";

/// `InputDevice` names; Hyprland finds the devices by them.
pub const TOUCH_NAME: &str = "glide-touchscreen";
pub const PEN_NAME: &str = "glide-pen";

/// linux/input-event-codes.h
mod code {
    pub const EV_SYN: u16 = 0x00;
    pub const EV_KEY: u16 = 0x01;
    pub const EV_ABS: u16 = 0x03;
    pub const EV_FF: u16 = 0x15;
    pub const EV_UINPUT: u16 = 0x0101;
    pub const UI_FF_UPLOAD: u16 = 1;
    pub const UI_FF_ERASE: u16 = 2;
    pub const SYN_REPORT: u16 = 0;
    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;
    pub const ABS_Z: u16 = 0x02;
    pub const ABS_RX: u16 = 0x03;
    pub const ABS_RY: u16 = 0x04;
    pub const ABS_RZ: u16 = 0x05;
    pub const ABS_HAT0X: u16 = 0x10;
    pub const ABS_HAT0Y: u16 = 0x11;
    pub const ABS_PRESSURE: u16 = 0x18;
    pub const ABS_TILT_X: u16 = 0x1a;
    pub const ABS_TILT_Y: u16 = 0x1b;
    pub const ABS_MT_SLOT: u16 = 0x2f;
    pub const ABS_MT_POSITION_X: u16 = 0x35;
    pub const ABS_MT_POSITION_Y: u16 = 0x36;
    pub const ABS_MT_TOOL_TYPE: u16 = 0x37;
    pub const ABS_MT_TRACKING_ID: u16 = 0x39;
    pub const MT_TOOL_FINGER: i32 = 0;
    pub const MT_TOOL_PALM: i32 = 2;
    pub const BTN_SOUTH: u16 = 0x130;
    pub const BTN_EAST: u16 = 0x131;
    pub const BTN_X: u16 = 0x133;
    pub const BTN_Y: u16 = 0x134;
    pub const BTN_TL: u16 = 0x136;
    pub const BTN_TR: u16 = 0x137;
    pub const BTN_SELECT: u16 = 0x13a;
    pub const BTN_START: u16 = 0x13b;
    pub const BTN_MODE: u16 = 0x13c;
    pub const BTN_THUMBL: u16 = 0x13d;
    pub const BTN_THUMBR: u16 = 0x13e;
    pub const BTN_TOOL_PEN: u16 = 0x140;
    pub const BTN_TOOL_RUBBER: u16 = 0x141;
    pub const BTN_TOUCH: u16 = 0x14a;
    pub const BTN_STYLUS: u16 = 0x14b;
    pub const BTN_STYLUS2: u16 = 0x14c;
    pub const FF_RUMBLE: u16 = 0x50;
    pub const FF_GAIN: u16 = 0x60;
    pub const INPUT_PROP_DIRECT: u16 = 0x01;
}
use code::*;

/// linux/uinput.h
mod request {
    pub const CREATE: u32 = 0x5501;
    pub const SETUP: u32 = 0x405C_5503;
    pub const ABS_SETUP: u32 = 0x401C_5504;
    pub const SET_EVBIT: u32 = 0x4004_5564;
    pub const SET_KEYBIT: u32 = 0x4004_5565;
    pub const SET_ABSBIT: u32 = 0x4004_5567;
    pub const SET_FFBIT: u32 = 0x4004_556B;
    /// Has the size of a pointer in it.
    pub const SET_PHYS: u32 = 0x4000_556C | (std::mem::size_of::<*const u8>() as u32) << 16;
    pub const SET_PROPBIT: u32 = 0x4004_556E;
    pub const BEGIN_UPLOAD: u32 = 0xC000_55C8 | (std::mem::size_of::<libc::uinput_ff_upload>() as u32) << 16;
    pub const END_UPLOAD: u32 = 0x4000_55C9 | (std::mem::size_of::<libc::uinput_ff_upload>() as u32) << 16;
    pub const BEGIN_ERASE: u32 = 0xC00C_55CA;
    pub const END_ERASE: u32 = 0x400C_55CB;
}

/// Type, code, value.
type Event = (u16, u16, i32);
const REPORT: Event = (EV_SYN, SYN_REPORT, 0);

#[derive(Debug, Clone, Copy, PartialEq)]
struct Axis {
    code: u16,
    min: i32,
    max: i32,
    flat: i32,
    /// Units per millimetre (per radian for tilt); 0 = none.
    resolution: i32,
}

/// What a device looks like to the system.
struct Spec {
    name: String,
    /// Bus, vendor, product, version.
    id: [u16; 4],
    props: &'static [u16],
    keys: Vec<u16>,
    axes: Vec<Axis>,
    rumble: bool,
}

/// Where a device's events go: the kernel, or a test.
trait Port: Send {
    fn write(&mut self, events: &[Event]) -> Result<(), String>;
}

fn open() -> Result<File, String> {
    OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open("/dev/uinput").map_err(|e| why(&e))
}

fn why(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::PermissionDenied | ErrorKind::NotFound => format!("this account may not use /dev/uinput. To allow it for whoever is signed in at this computer: {}", allow_command()),
        _ => format!("/dev/uinput: {e}"),
    }
}

/// Whether this user is the one at the computer's screen, asked right before anything is pressed. The desktop's
/// own virtual keyboard stays in its session, but these devices belong to the computer: after "switch user" they would
/// reach the other person's. "Can't tell" is a no.
pub type AtScreen = fn() -> bool;

/// Whether devices can be made here; else what is missing.
pub fn usable() -> Result<(), String> {
    open().map(drop)
}

/// One device. The system removes it when this is dropped, or when the process ends however it does.
struct Device(Arc<File>);

/// A request with a number or a pointer.
fn ask(f: &File, request: u32, arg: usize) -> Result<(), String> {
    // SAFETY: every caller passes what this request takes: a number, or a pointer to an initialized struct of its
    // size (or a terminated text) that outlives the call.
    let r = unsafe { libc::ioctl(f.as_raw_fd(), request as _, arg) };
    if r < 0 { Err(format!("uinput: {}", std::io::Error::last_os_error())) } else { Ok(()) }
}

impl Device {
    fn new(spec: &Spec) -> Result<Device, String> {
        let f = open()?;
        ask(&f, request::SET_EVBIT, EV_KEY.into())?;
        ask(&f, request::SET_EVBIT, EV_ABS.into())?;
        for k in &spec.keys {
            ask(&f, request::SET_KEYBIT, (*k).into())?;
        }
        for p in spec.props {
            ask(&f, request::SET_PROPBIT, (*p).into())?;
        }
        if spec.rumble {
            ask(&f, request::SET_EVBIT, EV_FF.into())?;
            ask(&f, request::SET_FFBIT, FF_RUMBLE.into())?;
            ask(&f, request::SET_FFBIT, FF_GAIN.into())?;
        }
        for a in &spec.axes {
            ask(&f, request::SET_ABSBIT, a.code.into())?;
            let info = libc::input_absinfo { value: 0, minimum: a.min, maximum: a.max, fuzz: 0, flat: a.flat, resolution: a.resolution };
            let s = libc::uinput_abs_setup { code: a.code, absinfo: info };
            ask(&f, request::ABS_SETUP, &raw const s as usize)?;
        }
        let phys = CString::new(format!("{PHYS}{}", spec.name)).map_err(|e| e.to_string())?;
        ask(&f, request::SET_PHYS, phys.as_ptr() as usize)?;
        let [bustype, vendor, product, version] = spec.id;
        let mut s = libc::uinput_setup { id: libc::input_id { bustype, vendor, product, version }, name: [0; 80], ff_effects_max: if spec.rumble { 16 } else { 0 } };
        // The last one stays 0.
        for (to, from) in s.name.iter_mut().take(79).zip(spec.name.bytes()) {
            *to = from as libc::c_char;
        }
        ask(&f, request::SETUP, &raw const s as usize)?;
        ask(&f, request::CREATE, 0)?;
        Ok(Device(Arc::new(f)))
    }
}

const EVENT: usize = std::mem::size_of::<libc::input_event>();

impl Port for Device {
    fn write(&mut self, events: &[Event]) -> Result<(), String> {
        let mut b = Vec::with_capacity(events.len() * EVENT);
        for (kind, code, value) in events {
            // The kernel puts in the time.
            b.resize(b.len() + EVENT - 8, 0);
            b.extend(kind.to_ne_bytes());
            b.extend(code.to_ne_bytes());
            b.extend(value.to_ne_bytes());
        }
        (&*self.0).write_all(&b).map_err(|e| format!("uinput: {e}"))
    }
}

// Game controllers

/// More than any game takes; other controllers count beside them.
const PADS: u8 = 8;

/// Game controllers for programs on this computer.
pub struct Pads(pub AtScreen);

impl PadDesk for Pads {
    fn support(&self) -> Support {
        usable().map_or_else(Support::Missing, |()| Support::Yes(PADS))
    }

    // Always the same: games know it, and it says nothing about the viewer's.
    fn plug(&self, _: PadKind, rumble: Rumble) -> Result<Box<dyn VirtualPad>, String> {
        let device = Device::new(&xbox())?;
        let (file, end) = (device.0.clone(), Arc::new(wake()?));
        let stop = end.clone();
        let motors = thread::Builder::new().name("glide-rumble".into()).spawn(move || rumbles(&file, &stop, &rumble)).map_err(|e| e.to_string())?;
        Ok(Box::new(Plugged { device, at_screen: self.0, end, motors: Some(motors) }))
    }
}

const REST: PadState = PadState { buttons: 0, left_trigger: 0, right_trigger: 0, left_x: 0, left_y: 0, right_x: 0, right_y: 0 };

struct Plugged {
    device: Device,
    at_screen: AtScreen,
    /// Readable once the controller goes.
    end: Arc<File>,
    motors: Option<thread::JoinHandle<()>>,
}

impl VirtualPad for Plugged {
    fn set(&mut self, state: &PadState) -> Result<(), String> {
        // It stays plugged in, and does nothing there.
        self.device.write(&pad_events(if (self.at_screen)() { state } else { &REST }))
    }
}

impl Drop for Plugged {
    fn drop(&mut self) {
        let _ = (&*self.end).write_all(&1u64.to_ne_bytes());
        if let Some(t) = self.motors.take() {
            let _ = t.join();
        }
    }
}

fn wake() -> Result<File, String> {
    // SAFETY: no pointers; the new descriptor is checked and belongs to nobody else.
    unsafe {
        let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
        if fd < 0 { Err(std::io::Error::last_os_error().to_string()) } else { Ok(File::from_raw_fd(fd)) }
    }
}

/// A wired Xbox 360 controller as Linux' own driver (xpad) shows it: every game knows it.
fn xbox() -> Spec {
    let axis = |code, min, max, flat| Axis { code, min, max, flat, resolution: 0 };
    let stick = |code| axis(code, -32768, 32767, 128);
    Spec {
        name: "Microsoft X-Box 360 pad".into(),
        id: [3, 0x045e, 0x028e, 0x0110],
        props: &[],
        keys: PAD_KEYS.iter().map(|(_, k)| *k).collect(),
        axes: vec![
            stick(ABS_X),
            stick(ABS_Y),
            axis(ABS_Z, 0, 255, 0),
            stick(ABS_RX),
            stick(ABS_RY),
            axis(ABS_RZ, 0, 255, 0),
            axis(ABS_HAT0X, -1, 1, 0),
            axis(ABS_HAT0Y, -1, 1, 0),
        ],
        rumble: true,
    }
}

const PAD_KEYS: [(u32, u16); 11] = [
    (button::SOUTH, BTN_SOUTH),
    (button::EAST, BTN_EAST),
    (button::WEST, BTN_X),
    (button::NORTH, BTN_Y),
    (button::LEFT_SHOULDER, BTN_TL),
    (button::RIGHT_SHOULDER, BTN_TR),
    (button::BACK, BTN_SELECT),
    (button::START, BTN_START),
    (button::GUIDE, BTN_MODE),
    (button::LEFT_STICK, BTN_THUMBL),
    (button::RIGHT_STICK, BTN_THUMBR),
];

/// The whole state. The kernel hands on only what changed.
fn pad_events(s: &PadState) -> Vec<Event> {
    let is = |b: u32| i32::from(s.buttons & b != 0);
    let mut e: Vec<Event> = PAD_KEYS.iter().map(|&(ours, key)| (EV_KEY, key, is(ours))).collect();
    e.extend([
        (EV_ABS, ABS_X, s.left_x.into()),
        (EV_ABS, ABS_Y, s.left_y.into()),
        (EV_ABS, ABS_Z, (s.left_trigger >> 8).into()),
        (EV_ABS, ABS_RX, s.right_x.into()),
        (EV_ABS, ABS_RY, s.right_y.into()),
        (EV_ABS, ABS_RZ, (s.right_trigger >> 8).into()),
        (EV_ABS, ABS_HAT0X, is(button::RIGHT) - is(button::LEFT)),
        (EV_ABS, ABS_HAT0Y, is(button::DOWN) - is(button::UP)),
        REPORT,
    ]);
    e
}

/// What a game may have uploaded: how strong, after what pause and for how long.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Effect {
    strong: u16,
    weak: u16,
    delay: Duration,
    /// Zero = until it is stopped.
    length: Duration,
}

/// The effects of one controller. What several of them do adds up, as with the kernel's own drivers.
struct Motors {
    effects: BTreeMap<i16, Effect>,
    /// When it starts, and when it is over.
    playing: BTreeMap<i16, (Instant, Option<Instant>)>,
    gain: u16,
}

impl Default for Motors {
    fn default() -> Motors {
        Motors { effects: BTreeMap::new(), playing: BTreeMap::new(), gain: u16::MAX }
    }
}

impl Motors {
    fn upload(&mut self, id: i16, e: Effect, now: Instant) {
        self.effects.insert(id, e);
        // A running one goes on with the new strength.
        if self.playing.contains_key(&id) {
            self.play(id, 1, now);
        }
    }

    fn erase(&mut self, id: i16) {
        self.effects.remove(&id);
        self.playing.remove(&id);
    }

    fn play(&mut self, id: i16, times: i32, now: Instant) {
        self.playing.remove(&id);
        let (Some(e), Ok(times @ 1..)) = (self.effects.get(&id), u32::try_from(times)) else { return };
        let all = (e.delay + e.length).saturating_mul(times);
        self.playing.insert(id, (now + e.delay, (!e.length.is_zero()).then(|| now.checked_add(all)).flatten()));
    }

    /// The strong and the weak motor now.
    fn now(&mut self, now: Instant) -> (u16, u16) {
        self.playing.retain(|_, (_, end)| end.is_none_or(|t| t > now));
        let (mut strong, mut weak) = (0u16, 0u16);
        for (id, _) in self.playing.iter().filter(|(_, (start, _))| *start <= now) {
            let e = self.effects.get(id).copied().unwrap_or_default();
            strong = strong.saturating_add(e.strong);
            weak = weak.saturating_add(e.weak);
        }
        let gain = |v: u16| (u32::from(v) * u32::from(self.gain) / u32::from(u16::MAX)) as u16;
        (gain(strong), gain(weak))
    }

    /// How long it stays that way.
    fn changes_in(&self, now: Instant) -> Option<Duration> {
        self.playing.values().flat_map(|(start, end)| [Some(*start), *end]).flatten().filter(|t| *t > now).min().map(|t| t - now)
    }
}

/// Follows what games ask of the motors, until `end`.
fn rumbles(device: &File, end: &File, rumble: &Rumble) {
    let (mut motors, mut last) = (Motors::default(), (0, 0));
    loop {
        // Rounded up, so that it is over by then.
        let ms = motors.changes_in(Instant::now()).map_or(-1, |d| d.as_millis().min(60_000) as i32 + 1);
        let fd = |f: &File| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let mut fds = [fd(device), fd(end)];
        // SAFETY: two initialized entries.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        if fds[1].revents != 0 || (n < 0 && std::io::Error::last_os_error().kind() != ErrorKind::Interrupted) {
            return;
        }
        if n > 0 && !read_effects(device, &mut motors) {
            return;
        }
        let now = motors.now(Instant::now());
        if now != last {
            last = now;
            rumble(now.0, now.1);
        }
    }
}

/// False: the device is gone.
fn read_effects(device: &File, motors: &mut Motors) -> bool {
    let mut b = [0; EVENT * 16];
    loop {
        let n = match { device }.read(&mut b) {
            Ok(0) => return false,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return false,
        };
        let now = Instant::now();
        for e in b[..n].chunks_exact(EVENT) {
            let half = |i: usize| u16::from_ne_bytes([e[EVENT - i], e[EVENT - i + 1]]);
            let value = i32::from_ne_bytes([e[EVENT - 4], e[EVENT - 3], e[EVENT - 2], e[EVENT - 1]]);
            match (half(8), half(6)) {
                (EV_UINPUT, UI_FF_UPLOAD) => take_upload(device, value as u32, motors, now),
                (EV_UINPUT, UI_FF_ERASE) => take_erase(device, value as u32, motors),
                (EV_FF, FF_GAIN) => motors.gain = value.clamp(0, 0xffff) as u16,
                (EV_FF, id) => motors.play(id as i16, value, now),
                _ => {}
            }
        }
    }
}

/// The game waits for the answer.
fn take_upload(device: &File, request_id: u32, motors: &mut Motors, now: Instant) {
    // SAFETY: all of it are plain numbers, for which 0 is fine.
    let mut up: libc::uinput_ff_upload = unsafe { std::mem::zeroed() };
    up.request_id = request_id;
    if ask(device, request::BEGIN_UPLOAD, &raw mut up as usize).is_err() {
        return;
    }
    let e = &up.effect;
    if e.type_ == FF_RUMBLE {
        motors.upload(e.id, effect(e), now);
    } else {
        up.retval = -libc::EINVAL;
    }
    let _ = ask(device, request::END_UPLOAD, &raw const up as usize);
}

fn effect(e: &libc::ff_effect) -> Effect {
    // An `ff_rumble_effect`, at the start of what is a union in C.
    let b = e.u[0].to_ne_bytes();
    let ms = |v: u16| Duration::from_millis(v.into());
    Effect { strong: u16::from_ne_bytes([b[0], b[1]]), weak: u16::from_ne_bytes([b[2], b[3]]), delay: ms(e.replay.delay), length: ms(e.replay.length) }
}

fn take_erase(device: &File, request_id: u32, motors: &mut Motors) {
    let mut gone = libc::uinput_ff_erase { request_id, retval: 0, effect_id: 0 };
    if ask(device, request::BEGIN_ERASE, &raw mut gone as usize).is_ok() {
        motors.erase(gone.effect_id as i16);
        let _ = ask(device, request::END_ERASE, &raw const gone as usize);
    }
}

// Touch and pen

/// 0..=1 on the wire.
const EXTENT: i32 = 65535;
/// Something has to be said about the size (libinput refuses pens without one). Nothing depends on it: about 30 by 17 cm.
const PER_MM: (i32, i32) = (218, 388);

fn at(v: f32) -> i32 {
    (v.clamp(0.0, 1.0) * EXTENT as f32).round() as i32
}

/// The names of the touchscreen and the pen for the display of stream `on` (§13). A desktop ties a device to
/// one display, so each display has its own two.
pub fn names(on: u8) -> [String; 2] {
    [TOUCH_NAME, PEN_NAME].map(|n| if on == 0 { n.into() } else { format!("{n}-display-{on}") })
}

fn touchscreen(on: u8) -> Spec {
    let axis = |code, max, resolution| Axis { code, min: 0, max, flat: 0, resolution };
    let [name, _] = names(on);
    Spec {
        name,
        id: [6, 0, 0, 1],
        props: &[INPUT_PROP_DIRECT],
        keys: vec![BTN_TOUCH],
        axes: vec![
            axis(ABS_X, EXTENT, PER_MM.0),
            axis(ABS_Y, EXTENT, PER_MM.1),
            axis(ABS_MT_SLOT, TOUCH_MAX as i32 - 1, 0),
            axis(ABS_MT_POSITION_X, EXTENT, PER_MM.0),
            axis(ABS_MT_POSITION_Y, EXTENT, PER_MM.1),
            axis(ABS_MT_TOOL_TYPE, MT_TOOL_PALM, 0),
            axis(ABS_MT_TRACKING_ID, 65535, 0),
        ],
        rumble: false,
    }
}

fn pen_tablet(on: u8) -> Spec {
    let axis = |code, min, max, resolution| Axis { code, min, max, flat: 0, resolution };
    let [_, name] = names(on);
    Spec {
        name,
        id: [6, 0, 0, 1],
        props: &[INPUT_PROP_DIRECT],
        keys: vec![BTN_TOOL_PEN, BTN_TOOL_RUBBER, BTN_TOUCH, BTN_STYLUS, BTN_STYLUS2],
        axes: vec![
            axis(ABS_X, 0, EXTENT, PER_MM.0),
            axis(ABS_Y, 0, EXTENT, PER_MM.1),
            axis(ABS_PRESSURE, 0, 65535, 0),
            // Units per radian: whole degrees.
            axis(ABS_TILT_X, -90, 90, 57),
            axis(ABS_TILT_Y, -90, 90, 57),
        ],
        rumble: false,
    }
}

/// A display's touchscreen.
struct Touchscreen {
    port: Box<dyn Port>,
    /// The finger in each of its places.
    slots: [Option<u8>; TOUCH_MAX],
}

/// A touchscreen and a pen for each display, for `Contacts`. They are made when they are first used: a desktop may
/// treat a computer with a touchscreen differently. `ready` is called with the new device's name and returns once
/// the desktop takes its input, on the right display.
pub struct TouchPen<R> {
    ready: R,
    at_screen: AtScreen,
    touch: BTreeMap<u8, Touchscreen>,
    pen: BTreeMap<u8, Box<dyn Port>>,
    contacts: u16,
    make: fn(&Spec) -> Result<Box<dyn Port>, String>,
}

impl<R: FnMut(&str) -> Result<(), String>> TouchPen<R> {
    pub fn new(ready: R, at_screen: AtScreen) -> TouchPen<R> {
        TouchPen { ready, at_screen, touch: BTreeMap::new(), pen: BTreeMap::new(), contacts: 0, make: |s| Ok(Box::new(Device::new(s)?)) }
    }

    /// Before anything is written. The devices go: what is held on them would otherwise be held in the other session.
    fn check(&mut self) -> Result<(), String> {
        if (self.at_screen)() {
            return Ok(());
        }
        (self.touch, self.pen) = Default::default();
        Err("another user is at this computer's screen".into())
    }

    /// Makes a device.
    fn device(&mut self, spec: Spec) -> Result<Box<dyn Port>, String> {
        let new = (self.make)(&spec)?;
        (self.ready)(&spec.name)?;
        // That took a moment.
        self.check()?;
        Ok(new)
    }

    fn touch_all(&mut self, frame: &[(u8, Contact)]) -> Result<(), String> {
        let on: BTreeSet<u8> = frame.iter().map(|(on, _)| *on).collect();
        for on in on {
            let new = if self.touch.contains_key(&on) { None } else { Some(self.device(touchscreen(on))?) };
            if let Some(port) = new {
                self.touch.insert(on, Touchscreen { port, slots: [None; TOUCH_MAX] });
            }
            let part: Vec<Contact> = frame.iter().filter(|(o, _)| *o == on).map(|(_, c)| *c).collect();
            if let Some(t) = self.touch.get_mut(&on) {
                let events = t.events(&part, &mut self.contacts);
                t.port.write(&events)?;
            }
        }
        Ok(())
    }
}

impl Touchscreen {
    /// `contacts` numbers those of all touchscreens.
    fn events(&mut self, frame: &[Contact], contacts: &mut u16) -> Vec<Event> {
        let mut e = Vec::new();
        // The place of each finger; a new one gets the first that is free.
        let mut places = Vec::with_capacity(frame.len());
        for c in frame {
            let place = self.slots.iter().position(|s| *s == Some(c.id)).or_else(|| self.slots.iter().position(Option::is_none));
            let Some(place) = place else { continue };
            self.slots[place] = Some(c.id);
            places.push((place as i32, c));
        }
        // Programs are told that it was no tap only if the finger turns out to be a palm before it goes.
        let palms: Vec<_> = places.iter().filter(|(_, c)| c.phase == Phase::Cancelled).collect();
        for (place, _) in &palms {
            e.extend([(EV_ABS, ABS_MT_SLOT, *place), (EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_PALM)]);
        }
        if !palms.is_empty() {
            e.push(REPORT);
        }
        for (place, c) in &places {
            e.push((EV_ABS, ABS_MT_SLOT, *place));
            if c.phase == Phase::Down {
                *contacts = contacts.wrapping_add(1);
                e.extend([(EV_ABS, ABS_MT_TRACKING_ID, (*contacts).into()), (EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_FINGER)]);
            }
            if c.phase.ends() {
                e.push((EV_ABS, ABS_MT_TRACKING_ID, -1));
                self.slots[*place as usize] = None;
            } else {
                e.extend([(EV_ABS, ABS_MT_POSITION_X, at(c.x)), (EV_ABS, ABS_MT_POSITION_Y, at(c.y))]);
            }
        }
        // For programs that know one finger only.
        e.push((EV_KEY, BTN_TOUCH, self.slots.iter().any(Option::is_some).into()));
        if let Some((_, c)) = places.iter().find(|(_, c)| !c.phase.ends()) {
            e.extend([(EV_ABS, ABS_X, at(c.x)), (EV_ABS, ABS_Y, at(c.y))]);
        }
        e.push(REPORT);
        e
    }
}

fn pen_events(p: &PenState) -> Vec<Event> {
    let is = |b: bool| i32::from(b);
    let (here, touches) = (p.in_range(), p.touches());
    let mut e = vec![];
    if here {
        e.extend([(EV_ABS, ABS_X, at(p.x)), (EV_ABS, ABS_Y, at(p.y)), (EV_ABS, ABS_TILT_X, p.tilt_x.into()), (EV_ABS, ABS_TILT_Y, p.tilt_y.into())]);
    }
    e.extend([
        // A touch without any pressure isn't one.
        (EV_ABS, ABS_PRESSURE, if touches { p.pressure.max(1).into() } else { 0 }),
        (EV_KEY, BTN_TOOL_PEN, is(here && !p.eraser())),
        (EV_KEY, BTN_TOOL_RUBBER, is(here && p.eraser())),
        (EV_KEY, BTN_TOUCH, is(touches)),
        (EV_KEY, BTN_STYLUS, is(here && p.flags & PEN_BARREL != 0)),
        (EV_KEY, BTN_STYLUS2, is(here && p.flags & PEN_BARREL_2 != 0)),
        REPORT,
    ]);
    e
}

impl<R: FnMut(&str) -> Result<(), String>> PointerDevice for TouchPen<R> {
    fn touch(&mut self, frame: &[(u8, Contact)]) -> Result<(), String> {
        self.check()?;
        // With an error nothing is down any more, on no display.
        self.touch_all(frame).inspect_err(|_| self.touch.clear())
    }

    fn pen(&mut self, on: u8, p: &PenState) -> Result<(), String> {
        self.check()?;
        if !self.pen.contains_key(&on) {
            let new = self.device(pen_tablet(on))?;
            self.pen.insert(on, new);
        }
        let sent = self.pen.get_mut(&on).map_or(Ok(()), |d| d.write(&pen_events(p)));
        sent.inspect_err(|_| self.pen.clear())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::{PEN_ERASER, PEN_IN_RANGE, PEN_TOUCHES};
    use std::sync::Mutex;

    /// As the C compiler works them out from linux/uinput.h.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn requests_and_sizes_are_the_kernels() {
        use std::mem::size_of;
        assert_eq!((EVENT, size_of::<libc::uinput_setup>(), size_of::<libc::uinput_abs_setup>()), (24, 92, 28));
        assert_eq!((size_of::<libc::uinput_ff_upload>(), size_of::<libc::uinput_ff_erase>()), (104, 12));
        assert_eq!([request::SET_PHYS, request::BEGIN_UPLOAD, request::END_UPLOAD], [0x4008_556C, 0xC068_55C8, 0x4068_55C9]);
    }

    #[test]
    fn a_missing_permission_comes_with_the_command() {
        let e = |k| why(&std::io::Error::from(k));
        assert!(e(ErrorKind::PermissionDenied).contains("sudo tee /etc/udev/rules.d/70-glide-uinput.rules"));
        assert!(e(ErrorKind::NotFound).contains("sudo modprobe uinput"));
        assert!(!e(ErrorKind::OutOfMemory).contains("sudo"));
    }

    fn value(events: &[Event], kind: u16, code: u16) -> Vec<i32> {
        events.iter().filter(|e| (e.0, e.1) == (kind, code)).map(|e| e.2).collect()
    }

    #[test]
    fn a_controller_is_an_xbox_360_one() {
        let s = PadState {
            buttons: button::WEST | button::UP | button::RIGHT | button::GUIDE | button::PADDLE_1,
            left_trigger: 0xffff,
            right_trigger: 0x80ff,
            left_x: -5,
            left_y: i16::MIN,
            right_x: i16::MAX,
            right_y: 7,
        };
        let e = pad_events(&s);
        let down: Vec<u16> = e.iter().filter(|e| e.0 == EV_KEY && e.2 == 1).map(|e| e.1).collect();
        assert_eq!(down, [BTN_X, BTN_MODE]);
        let axes: Vec<i32> = e.iter().filter(|e| e.0 == EV_ABS).map(|e| e.2).collect();
        assert_eq!(axes, [-5, -32768, 255, 32767, 7, 128, 1, -1]);
        assert_eq!(e.last(), Some(&REPORT));
        // Everything it sends was announced.
        let spec = xbox();
        assert!(e.iter().all(|e| match e.0 {
            EV_KEY => spec.keys.contains(&e.1),
            EV_ABS => spec.axes.iter().any(|a| a.code == e.1 && (a.min..=a.max).contains(&e.2)),
            _ => *e == REPORT,
        }));
        assert!(pad_events(&PadState::default()).iter().all(|e| e.2 == 0));
    }

    #[test]
    fn motors_follow_the_effects() {
        let (t, ms) = (Instant::now(), Duration::from_millis);
        let e = |strong, delay, length| Effect { strong, weak: 10, delay: ms(delay), length: ms(length) };
        let mut m = Motors::default();
        m.play(0, 1, t); // never uploaded
        assert_eq!((m.now(t), m.changes_in(t)), ((0, 0), None));
        m.upload(0, e(100, 0, 500), t);
        assert_eq!(m.now(t), (0, 0), "not started");
        m.play(0, 1, t);
        assert_eq!((m.now(t), m.changes_in(t)), ((100, 10), Some(ms(500))));
        // A second one, later and without an end.
        m.upload(1, e(65500, 200, 0), t);
        m.play(1, 1, t);
        assert_eq!((m.now(t), m.changes_in(t)), ((100, 10), Some(ms(200))));
        assert_eq!(m.now(t + ms(200)), (65535, 20));
        assert_eq!((m.now(t + ms(500)), m.changes_in(t + ms(500))), ((65500, 10), None));
        // A new strength while it runs, as SDL does it; half as strong; stopped; erased.
        m.upload(1, e(400, 0, 0), t);
        assert_eq!(m.now(t), (400, 10));
        m.gain = 0x8000;
        assert_eq!(m.now(t).0, 200);
        m.play(1, 0, t);
        assert_eq!(m.now(t), (0, 0));
        m.play(1, 1, t);
        m.erase(1);
        m.play(1, 1, t);
        assert_eq!(m.now(t), (0, 0));
        // Three times.
        m.play(0, 3, t);
        assert_eq!((m.now(t + ms(1400)).0, m.now(t + ms(1500)).0), (50, 0));
        m.play(0, i32::MAX, t);
        assert_eq!(m.now(t + ms(1500)).0, 50);
    }

    #[test]
    fn a_rumble_effect_is_read_from_the_union() {
        // SAFETY: plain numbers.
        let mut e: libc::ff_effect = unsafe { std::mem::zeroed() };
        (e.type_, e.replay.length, e.replay.delay) = (FF_RUMBLE, 300, 20);
        let mut b = [0; 8];
        b[..2].copy_from_slice(&0x1234u16.to_ne_bytes());
        b[2..4].copy_from_slice(&0x5678u16.to_ne_bytes());
        e.u[0] = u64::from_ne_bytes(b) as _;
        assert_eq!(effect(&e), Effect { strong: 0x1234, weak: 0x5678, delay: Duration::from_millis(20), length: Duration::from_millis(300) });
    }

    /// What reached the devices made in this test; one test uses it.
    static WRITTEN: Mutex<Vec<(String, Vec<Event>)>> = Mutex::new(vec![]);

    struct Fake(String);

    impl Port for Fake {
        fn write(&mut self, events: &[Event]) -> Result<(), String> {
            WRITTEN.lock().unwrap().push((self.0.clone(), events.to_vec()));
            if events.contains(&(EV_ABS, ABS_X, at(0.123))) { Err("gone".into()) } else { Ok(()) }
        }
    }

    #[test]
    fn devices_come_when_they_are_used() {
        let made = Mutex::new(vec![]);
        let mut t = TouchPen::new(|name: &str| {
            made.lock().unwrap().push(name.to_string());
            Ok(())
        }, || true);
        t.make = |s| Ok(Box::new(Fake(s.name.clone())));
        let f = |phase, x| [(0, Contact { id: 9, phase, x, y: 1.0, pressure: 0 })];
        let made_now = || std::mem::take(&mut *made.lock().unwrap());
        t.touch(&f(Phase::Down, 0.0)).unwrap();
        t.touch(&f(Phase::Moved, 0.5)).unwrap();
        assert_eq!(made_now(), [TOUCH_NAME]);
        t.pen(0, &PenState { flags: PEN_IN_RANGE, ..PenState::GONE }).unwrap();
        assert_eq!(made_now(), [PEN_NAME]);
        // It broke: the next touch gets a new one, with all places free.
        assert!(t.touch(&f(Phase::Moved, 0.123)).is_err());
        assert!(t.touch.is_empty());
        t.touch(&f(Phase::Down, 0.0)).unwrap();
        assert_eq!(made_now(), [TOUCH_NAME]);
        let written = std::mem::take(&mut *WRITTEN.lock().unwrap());
        assert_eq!(written.iter().map(|w| w.0.as_str()).collect::<Vec<_>>(), [TOUCH_NAME, TOUCH_NAME, PEN_NAME, TOUCH_NAME, TOUCH_NAME]);
        // Fingers on two displays: each touchscreen hears of its own only.
        let both = |x| [f(Phase::Moved, 0.5)[0], (2, Contact { id: 10, phase: Phase::Down, x, y: 1.0, pressure: 0 })];
        t.touch(&both(0.75)).unwrap();
        t.pen(2, &PenState { flags: PEN_IN_RANGE, ..PenState::GONE }).unwrap();
        assert_eq!(made_now(), ["glide-touchscreen-display-2", "glide-pen-display-2"]);
        let two = std::mem::take(&mut *WRITTEN.lock().unwrap());
        assert_eq!(two.iter().map(|w| (w.0.as_str(), value(&w.1, EV_ABS, ABS_MT_POSITION_X))).collect::<Vec<_>>(), [(TOUCH_NAME, vec![at(0.5)]), ("glide-touchscreen-display-2", vec![at(0.75)]), ("glide-pen-display-2", vec![])]);
        // One of them breaks: nothing is down on the other either.
        assert!(t.touch(&both(0.123)).is_err() && t.touch.is_empty());
        t.touch(&f(Phase::Down, 0.0)).unwrap();
        made_now();
        WRITTEN.lock().unwrap().clear();
        // Another user came to the screen: nothing reaches them, and nothing stays held.
        t.at_screen = || false;
        assert!(t.touch(&f(Phase::Moved, 0.5)).is_err() && t.pen(0, &PenState { flags: PEN_IN_RANGE, ..PenState::GONE }).is_err());
        assert!(t.touch.is_empty() && t.pen.is_empty() && WRITTEN.lock().unwrap().is_empty() && made_now().is_empty());
        // Everything was announced.
        for (spec, name) in [(touchscreen(0), TOUCH_NAME), (pen_tablet(0), PEN_NAME)] {
            for e in written.iter().filter(|w| w.0 == name).flat_map(|w| &w.1) {
                assert!(e.0 != EV_KEY || spec.keys.contains(&e.1), "{e:?}");
                assert!(e.0 != EV_ABS || spec.axes.iter().any(|a| a.code == e.1), "{e:?}");
            }
        }
    }

    #[test]
    fn fingers_keep_their_places() {
        let (mut t, mut n) = (Touchscreen { port: Box::new(Fake(String::new())), slots: [None; TOUCH_MAX] }, 0);
        let c = |id, phase, x| Contact { id, phase, x, y: 0.0, pressure: 0 };
        use Phase::*;
        let e = t.events(&[c(200, Down, 0.5)], &mut n);
        assert_eq!(
            e,
            [
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_TRACKING_ID, 1),
                (EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_FINGER),
                (EV_ABS, ABS_MT_POSITION_X, 32768),
                (EV_ABS, ABS_MT_POSITION_Y, 0),
                (EV_KEY, BTN_TOUCH, 1),
                (EV_ABS, ABS_X, 32768),
                (EV_ABS, ABS_Y, 0),
                REPORT,
            ]
        );
        let places = |e: &[Event]| (value(e, EV_ABS, ABS_MT_SLOT), value(e, EV_ABS, ABS_MT_TRACKING_ID));
        let e = t.events(&[c(200, Moved, 0.5), c(3, Down, 1.0)], &mut n);
        assert_eq!(places(&e), (vec![0, 1], vec![2]));
        let e = t.events(&[c(3, Moved, 1.0), c(200, Up, 0.5)], &mut n);
        assert_eq!((places(&e), value(&e, EV_KEY, BTN_TOUCH)), ((vec![1, 0], vec![-1]), vec![1]));
        assert!(value(&e, EV_ABS, ABS_MT_TOOL_TYPE).is_empty());
        let e = t.events(&[c(3, Moved, 1.0), c(77, Down, 0.5)], &mut n);
        assert_eq!(places(&e), (vec![1, 0], vec![3]));
        // Cancelled: a palm first, and then gone.
        let e = t.events(&[c(3, Moved, 1.0), c(77, Cancelled, 0.5)], &mut n);
        assert_eq!(e[..3], [(EV_ABS, ABS_MT_SLOT, 0), (EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_PALM), REPORT]);
        assert_eq!(value(&e, EV_ABS, ABS_MT_TRACKING_ID), [-1]);
        let e = t.events(&[c(3, Up, 1.0)], &mut n);
        assert_eq!((value(&e, EV_KEY, BTN_TOUCH), t.slots), (vec![0], [None; TOUCH_MAX]));
    }

    #[test]
    fn a_pen_and_its_eraser() {
        let keys = |flags, pressure| {
            let e = pen_events(&PenState { flags, x: 1.0, y: 0.0, pressure, tilt_x: 30, tilt_y: -10, rotation: 0 });
            let down: Vec<u16> = e.iter().filter(|e| e.0 == EV_KEY && e.2 == 1).map(|e| e.1).collect();
            (down, value(&e, EV_ABS, ABS_PRESSURE)[0], value(&e, EV_ABS, ABS_X), value(&e, EV_ABS, ABS_TILT_Y))
        };
        assert_eq!(keys(PEN_IN_RANGE | PEN_TOUCHES | PEN_BARREL, 500), (vec![BTN_TOOL_PEN, BTN_TOUCH, BTN_STYLUS], 500, vec![65535], vec![-10]));
        assert_eq!(keys(PEN_IN_RANGE | PEN_TOUCHES | PEN_ERASER, 0), (vec![BTN_TOOL_RUBBER, BTN_TOUCH], 1, vec![65535], vec![-10]));
        assert_eq!(keys(PEN_IN_RANGE | PEN_BARREL_2, 500), (vec![BTN_TOOL_PEN, BTN_STYLUS2], 0, vec![65535], vec![-10]));
        // Gone: it leaves from where it was.
        assert_eq!(keys(PEN_BARREL, 500), (vec![], 0, vec![], vec![]));
    }

    /// Makes the devices for real and reads them back: `cargo test uinput -- --ignored`, on a computer whose
    /// user may use /dev/uinput and read /dev/input.
    #[test]
    #[ignore = "needs access to /dev/uinput"]
    fn real_devices() {
        use std::os::unix::fs::FileTypeExt;
        let _ = std::fs::metadata("/dev/uinput").map(|m| assert!(m.file_type().is_char_device()));
        let node = |name: &str| {
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                for e in std::fs::read_dir("/sys/class/input").unwrap().flatten() {
                    let file = e.file_name().into_string().unwrap();
                    if file.starts_with("event") && std::fs::read_to_string(e.path().join("device/name")).is_ok_and(|n| n.trim() == name) {
                        assert!(std::fs::read_to_string(e.path().join("device/phys")).unwrap().starts_with(PHYS));
                        if let Ok(f) = OpenOptions::new().read(true).write(true).open(format!("/dev/input/{file}")) {
                            return f;
                        }
                    }
                }
                assert!(Instant::now() < end, "no device called {name}");
                thread::sleep(Duration::from_millis(20));
            }
        };
        let read = |f: &File, n: usize| {
            let mut b = vec![0; EVENT * n];
            { f }.read_exact(&mut b).unwrap();
            let e = b.chunks_exact(EVENT).map(|e| (u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes(e[20..].try_into().unwrap())));
            e.collect::<Vec<Event>>()
        };

        let (tx, rx) = std::sync::mpsc::channel();
        assert_eq!(Pads(|| true).support(), Support::Yes(PADS));
        let mut pad = Pads(|| true).plug(PadKind::Xbox, Box::new(move |s, w| tx.send((s, w)).unwrap())).unwrap();
        let game = node(&xbox().name);
        pad.set(&PadState { buttons: button::SOUTH, left_y: -9, ..Default::default() }).unwrap();
        assert_eq!(read(&game, 3), [(EV_KEY, BTN_SOUTH, 1), (EV_ABS, ABS_Y, -9), REPORT]);
        // As a game does it: EVIOCSFF, then the effect's number and how often.
        // SAFETY: plain numbers; the request takes a pointer to this struct.
        let mut e: libc::ff_effect = unsafe { std::mem::zeroed() };
        (e.type_, e.id, e.replay.length) = (FF_RUMBLE, -1, 200);
        e.u[0] = 0x2222_1111;
        assert!(unsafe { libc::ioctl(game.as_raw_fd(), 0x4030_4580 as _, &raw mut e) } >= 0, "{}", std::io::Error::last_os_error());
        Device(Arc::new(game.try_clone().unwrap())).write(&[(EV_FF, e.id as u16, 1)]).unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((next(), next()), ((0x1111, 0x2222), (0, 0)));
        drop(pad);

        let mut t = TouchPen::new(|_: &str| Ok(()), || true);
        t.pen(0, &PenState::GONE).unwrap();
        let pen = node(PEN_NAME);
        t.pen(0, &PenState { flags: PEN_IN_RANGE, x: 1.0, ..PenState::GONE }).unwrap();
        assert_eq!(read(&pen, 3), [(EV_ABS, ABS_X, 65535), (EV_KEY, BTN_TOOL_PEN, 1), REPORT]);
        let f = |phase| [(0, Contact { id: 1, phase, x: 0.5, y: 0.5, pressure: 0 })];
        t.touch(&f(Phase::Down)).unwrap();
        let screen = node(TOUCH_NAME);
        t.touch(&f(Phase::Up)).unwrap();
        assert_eq!(read(&screen, 3), [(EV_ABS, ABS_MT_TRACKING_ID, -1), (EV_KEY, BTN_TOUCH, 0), REPORT]);
    }
}

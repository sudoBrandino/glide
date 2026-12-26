//! This Linux computer's game controllers for `viewer::pads`, straight from the kernel (`/dev/input/event*`). The
//! desktop gives the person at the computer access to controllers, but not to keyboards; a device that
//! can't be opened isn't looked at.

use super::pads::{Id, News, Source, Waker, Want};
use crate::host::uinput::PHYS;
use crate::pads::{button, PadKind, PadState};
use std::collections::{BTreeMap, HashSet};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Arc;
use std::time::Duration;

const DIR: &str = "/dev/input";
/// While controllers are open, or wait for this user to come back to the screen, that is looked at this often.
const LOOK: Duration = Duration::from_millis(500);

/// linux/input-event-codes.h, input.h
mod code {
    pub const EV_KEY: u16 = 0x01;
    pub const EV_ABS: u16 = 0x03;
    pub const EV_FF: u16 = 0x15;
    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;
    pub const ABS_Z: u16 = 0x02;
    pub const ABS_RX: u16 = 0x03;
    pub const ABS_RY: u16 = 0x04;
    pub const ABS_RZ: u16 = 0x05;
    pub const ABS_GAS: u16 = 0x09;
    pub const ABS_BRAKE: u16 = 0x0a;
    pub const ABS_HAT0X: u16 = 0x10;
    pub const ABS_HAT0Y: u16 = 0x11;
    pub const ABS_HAT2X: u16 = 0x14;
    pub const ABS_HAT2Y: u16 = 0x15;
    pub const ABS_COUNT: usize = 0x40;
    pub const KEY_COUNT: usize = 0x300;
    pub const BTN_SOUTH: u16 = 0x130;
    pub const BTN_EAST: u16 = 0x131;
    /// Also BTN_X and BTN_Y.
    pub const BTN_NORTH: u16 = 0x133;
    pub const BTN_WEST: u16 = 0x134;
    pub const BTN_TL2: u16 = 0x138;
    pub const BTN_TR2: u16 = 0x139;
    pub const FF_RUMBLE: u16 = 0x50;
}
use code::*;

const SONY: u16 = 0x054c;
const MICROSOFT: u16 = 0x045e;
const NINTENDO: u16 = 0x057e;
/// The controller that Steam makes of a real one, which is there too.
const STEAMS_OWN: (u16, u16) = (0x28de, 0x11ff);

/// Codes and the protocol's buttons where every driver agrees.
const BUTTONS: [(u16, u32); 21] = [
    (BTN_SOUTH, button::SOUTH),
    (BTN_EAST, button::EAST),
    (0x135, button::SHARE),
    (0x136, button::LEFT_SHOULDER),
    (0x137, button::RIGHT_SHOULDER),
    (0x13a, button::BACK),
    (0x13b, button::START),
    (0x13c, button::GUIDE),
    (0x13d, button::LEFT_STICK),
    (0x13e, button::RIGHT_STICK),
    (0x220, button::UP),
    (0x221, button::DOWN),
    (0x222, button::LEFT),
    (0x223, button::RIGHT),
    // KEY_RECORD: newer Xbox controllers.
    (167, button::SHARE),
    // Paddles: the xpad driver's codes, and those of newer kernels.
    (0x2c4, button::PADDLE_1),
    (0x2c5, button::PADDLE_1 << 1),
    (0x2c6, button::PADDLE_1 << 2),
    (0x2c7, button::PADDLE_1 << 3),
    (0x224, button::PADDLE_1),
    (0x225, button::PADDLE_1 << 1),
];

/// Bits as the kernel hands them out.
struct Bits<const N: usize>([u8; N]);

impl<const N: usize> Bits<N> {
    fn has(&self, code: u16) -> bool {
        self.0.get(usize::from(code / 8)).is_some_and(|b| b & 1 << (code % 8) != 0)
    }
    fn set(&mut self, code: u16, on: bool) {
        if let Some(b) = self.0.get_mut(usize::from(code / 8)) {
            *b = *b & !(1 << (code % 8)) | u8::from(on) << (code % 8);
        }
    }
}

type Keys = Bits<{ KEY_COUNT / 8 }>;
type Axes = Bits<{ ABS_COUNT / 8 }>;

/// struct input_absinfo
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Axis {
    value: i32,
    min: i32,
    max: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

impl Axis {
    /// 0..=1 between its ends.
    fn part(&self) -> f64 {
        let (min, max) = (f64::from(self.min), f64::from(self.max));
        if max > min { ((f64::from(self.value) - min) / (max - min)).clamp(0.0, 1.0) } else { 0.0 }
    }
    fn stick(&self) -> i16 {
        if self.max <= self.min {
            return 0;
        }
        // The middle of 0..=255 is 127.5, and controllers say 127 or 128 there.
        let v = (self.part() * 65535.0 - 32768.0).round();
        if v.abs() <= 65535.0 / (f64::from(self.max) - f64::from(self.min)) { 0 } else { v as i16 }
    }
    fn trigger(&self) -> u16 {
        (self.part() * 65535.0).round() as u16
    }
}

/// Which axes are what.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
    right: Option<(u16, u16)>,
    /// None: they are buttons.
    triggers: Option<(u16, u16)>,
    /// The driver names X and Y by their label, and not by their place.
    labels: bool,
}

impl Layout {
    fn new(axes: &Axes, vendor: u16) -> Layout {
        let pair = |a: u16, b: u16| (axes.has(a) && axes.has(b)).then_some((a, b));
        let own = pair(ABS_RX, ABS_RY);
        let z = pair(ABS_Z, ABS_RZ);
        // The left one first. Xbox controllers over Bluetooth have their right stick on Z and RZ.
        let triggers = pair(ABS_BRAKE, ABS_GAS).or(pair(ABS_HAT2Y, ABS_HAT2X)).or(z.filter(|_| own.is_some()));
        Layout { right: own.or(z), triggers, labels: ![SONY, NINTENDO].contains(&vendor) }
    }

    fn state(&self, keys: &Keys, axes: &[Axis; ABS_COUNT]) -> PadState {
        let at = |code: u16| &axes[usize::from(code)];
        let mut buttons = BUTTONS.iter().filter(|(code, _)| keys.has(*code)).fold(0, |all, (_, b)| all | b);
        let (x, y) = if self.labels { (button::WEST, button::NORTH) } else { (button::NORTH, button::WEST) };
        let hat = |code: u16, less: u32, more: u32| match at(code).value {
            v if at(code).max <= at(code).min || v == 0 => 0,
            v if v < 0 => less,
            _ => more,
        };
        buttons |= if keys.has(BTN_NORTH) { x } else { 0 } | if keys.has(BTN_WEST) { y } else { 0 };
        buttons |= hat(ABS_HAT0X, button::LEFT, button::RIGHT) | hat(ABS_HAT0Y, button::UP, button::DOWN);
        let full = |code: u16| if keys.has(code) { u16::MAX } else { 0 };
        let (left_trigger, right_trigger) = self.triggers.map_or_else(|| (full(BTN_TL2), full(BTN_TR2)), |(l, r)| (at(l).trigger(), at(r).trigger()));
        let (right_x, right_y) = self.right.map_or((0, 0), |(x, y)| (at(x).stick(), at(y).stick()));
        PadState { buttons, left_trigger, right_trigger, left_x: at(ABS_X).stick(), left_y: at(ABS_Y).stick(), right_x, right_y }
    }
}

/// linux/input.h
mod request {
    pub const ID: u32 = 0x8008_4502;
    pub const RUMBLE: u32 = 0x4000_4580 | (std::mem::size_of::<libc::ff_effect>() as u32) << 16;
    pub const FORGET: u32 = 0x4004_4581;
    pub const fn phys(len: usize) -> u32 {
        0x8000_4507 | (len as u32) << 16
    }
    pub const fn keys_down(len: usize) -> u32 {
        0x8000_4518 | (len as u32) << 16
    }
    pub const fn has(kind: u16, len: usize) -> u32 {
        (0x8000_4520 + kind as u32) | (len as u32) << 16
    }
    pub const fn axis(code: u16) -> u32 {
        0x8018_4540 + code as u32
    }
}

/// Has the kernel fill in or read `T`, whose size is in the request. None = it can't.
fn ask<T>(f: &File, request: u32, what: &mut T) -> Option<()> {
    debug_assert_eq!((request >> 16 & 0x3fff) as usize, std::mem::size_of::<T>());
    // SAFETY: `what` is as large as the request says; every T here is plain numbers, so any bytes are valid.
    let r = unsafe { libc::ioctl(f.as_raw_fd(), request as _, std::ptr::from_mut(what)) };
    (r >= 0).then_some(())
}

struct Stick {
    path: OsString,
    f: File,
    layout: Layout,
    /// The axes it has.
    axes: Vec<u16>,
    keys: Keys,
    at: [Axis; ABS_COUNT],
    /// Number of the effect at the kernel.
    effect: i16,
    /// Events went by unread.
    behind: bool,
}

impl Stick {
    /// None: it isn't a controller, or it can't be read.
    fn open(path: &OsStr) -> Option<(Stick, PadKind, bool)> {
        let at = |write: bool| OpenOptions::new().read(true).write(write).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(std::path::Path::new(DIR).join(path));
        // Writing is only for the motors.
        let (f, writes) = at(true).map(|f| (f, true)).or_else(|_| at(false).map(|f| (f, false))).ok()?;
        let (mut id, mut phys) = ([0u16; 4], [0u8; 64]);
        let (mut keys, mut axes, mut forces) = (Bits([0; KEY_COUNT / 8]), Bits([0; ABS_COUNT / 8]), Bits([0u8; 16]));
        ask(&f, request::has(EV_KEY, KEY_COUNT / 8), &mut keys.0)?;
        ask(&f, request::has(EV_ABS, ABS_COUNT / 8), &mut axes.0)?;
        ask(&f, request::ID, &mut id)?;
        let _ = ask(&f, request::phys(phys.len()), &mut phys);
        let [_, vendor, product, _] = id;
        if !(keys.has(BTN_SOUTH) && axes.has(ABS_X) && axes.has(ABS_Y)) || phys.starts_with(PHYS.as_bytes()) || (vendor, product) == STEAMS_OWN {
            return None;
        }
        let rumble = writes && ask(&f, request::has(EV_FF, 16), &mut forces.0).is_some() && forces.has(FF_RUMBLE);
        let kind = match vendor {
            MICROSOFT => PadKind::Xbox,
            SONY => PadKind::PlayStation,
            NINTENDO => PadKind::Nintendo,
            _ => PadKind::Unknown,
        };
        let all = (0..ABS_COUNT as u16).filter(|&a| axes.has(a)).collect();
        let s = Stick { path: path.into(), f, layout: Layout::new(&axes, vendor), axes: all, keys: Bits([0; KEY_COUNT / 8]), at: [Axis::default(); ABS_COUNT], effect: -1, behind: true };
        Some((s, kind, rumble))
    }

    /// What it is like now, whatever was missed.
    fn look(&mut self) -> Option<()> {
        self.behind = false;
        ask(&self.f, request::keys_down(KEY_COUNT / 8), &mut self.keys.0)?;
        for &a in &self.axes {
            ask(&self.f, request::axis(a), &mut self.at[usize::from(a)])?;
        }
        Some(())
    }

    /// Reads what happened. A state for each button that changed, so that none is lost, and the last one. None: it is gone.
    fn read(&mut self, states: &mut Vec<PadState>) -> Option<()> {
        const SIZE: usize = std::mem::size_of::<libc::input_event>();
        const BODY: usize = SIZE - 8;
        let mut buf = [0u8; SIZE * 64];
        let was_behind = self.behind;
        loop {
            let n = match self.f.read(&mut buf) {
                Ok(0) => return None,
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return None,
            };
            if was_behind {
                continue;
            }
            for e in buf[..n].chunks_exact(SIZE) {
                let two = |at: usize| u16::from_ne_bytes([e[at], e[at + 1]]);
                let value = i32::from_ne_bytes([e[SIZE - 4], e[SIZE - 3], e[SIZE - 2], e[SIZE - 1]]);
                if self.on_event(two(BODY), two(BODY + 2), value) {
                    states.push(self.state());
                }
            }
        }
        if self.behind {
            self.look()?;
            states.push(self.state());
        }
        Some(())
    }

    /// Whether a moment is complete.
    fn on_event(&mut self, kind: u16, code: u16, value: i32) -> bool {
        match (kind, code) {
            (0, 0) => return !self.behind,
            // SYN_DROPPED: the kernel threw events away.
            (0, 3) => self.behind = true,
            (EV_KEY, _) => self.keys.set(code, value != 0),
            (EV_ABS, _) => {
                if let Some(a) = self.at.get_mut(usize::from(code)) {
                    a.value = value;
                }
            }
            _ => {}
        }
        false
    }

    fn state(&self) -> PadState {
        self.layout.state(&self.keys, &self.at)
    }

    fn motors(&mut self, strong: u16, weak: u16) -> Option<()> {
        if (strong, weak) != (0, 0) {
            // SAFETY: plain numbers, for which zero is valid.
            let mut e: libc::ff_effect = unsafe { std::mem::zeroed() };
            // No length: until it is stopped. The kernel also stops it when this file is closed.
            (e.type_, e.id) = (FF_RUMBLE, self.effect);
            // struct ff_rumble_effect: strong, weak.
            // SAFETY: the union is larger than the two numbers and aligned for them.
            unsafe { std::ptr::from_mut(&mut e.u).cast::<[u16; 2]>().write([strong, weak]) };
            ask(&self.f, request::RUMBLE, &mut e)?;
            self.effect = e.id;
        }
        if self.effect < 0 {
            return Some(());
        }
        let mut play = [0u8; std::mem::size_of::<libc::input_event>()];
        let body = play.len() - 8;
        play[body..body + 2].copy_from_slice(&EV_FF.to_ne_bytes());
        play[body + 2..body + 4].copy_from_slice(&(self.effect as u16).to_ne_bytes());
        play[body + 4..].copy_from_slice(&i32::from((strong, weak) != (0, 0)).to_ne_bytes());
        self.f.write_all(&play).ok()
    }
}

impl Drop for Stick {
    fn drop(&mut self) {
        if self.effect >= 0 {
            // SAFETY: takes the effect's number. Closing the file would do it too.
            unsafe { libc::ioctl(self.f.as_raw_fd(), request::FORGET as _, i32::from(self.effect)) };
        }
    }
}

/// The controllers of this computer.
pub struct Joysticks {
    wake: Arc<File>,
    /// Says what is new in `DIR`.
    changes: Option<File>,
    sticks: BTreeMap<Id, Stick>,
    /// Named by the kernel, and still to be looked at.
    fresh: HashSet<OsString>,
    next: Id,
    was: Want,
    ours: fn() -> bool,
}

fn descriptor(fd: i32) -> std::io::Result<File> {
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a new descriptor that nothing else owns.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Looks at `DIR` from now on.
fn changes() -> std::io::Result<File> {
    // SAFETY: a new descriptor, checked by `descriptor`.
    let f = descriptor(unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) })?;
    let dir = CString::new(DIR)?;
    // Created comes first, and the permission to read it a moment later.
    // SAFETY: a terminated path that outlives the call.
    let r = unsafe { libc::inotify_add_watch(f.as_raw_fd(), dir.as_ptr(), libc::IN_CREATE | libc::IN_ATTRIB) };
    if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(f) }
}

/// What `pads::start` needs.
///
/// `ours`: this user is the one at the screen, and "can't tell" is a no. A file that is open stays readable after
/// "switch user", and the desktop may not tell the window about that. So controllers are closed then, and opened again
/// only if this user may still do that.
pub fn source(ours: fn() -> bool) -> std::io::Result<(Waker, impl FnOnce() -> Joysticks + Send + 'static)> {
    // SAFETY: a new descriptor, checked by `descriptor`.
    let wake = Arc::new(descriptor(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) })?);
    let waker = wake.clone();
    // Writing fails only when it is awake already.
    let waker = Box::new(move || drop((&*waker).write(&1u64.to_ne_bytes())));
    Ok((waker, move || Joysticks::new(wake, ours)))
}

impl Joysticks {
    fn new(wake: Arc<File>, ours: fn() -> bool) -> Joysticks {
        let changes = changes().inspect_err(|e| crate::viewer_log!("controllers plugged in later won't be found: {e}")).ok();
        Joysticks { wake, changes, sticks: BTreeMap::new(), fresh: HashSet::new(), next: 0, was: Want::Nothing, ours }
    }

    fn close(&mut self, news: &mut Vec<News>) {
        self.was = Want::Nothing;
        self.fresh.clear();
        news.extend(std::mem::take(&mut self.sticks).into_keys().map(|id| News::Gone { id }));
    }

    /// Opens what is new.
    fn meet(&mut self, news: &mut Vec<News>) {
        for name in std::mem::take(&mut self.fresh) {
            if !name.as_bytes().starts_with(b"event") || self.sticks.values().any(|s| s.path == name) {
                continue;
            }
            if let Some((s, kind, rumble)) = Stick::open(&name) {
                self.next += 1;
                crate::viewer_log!("game controller: {kind:?}{}", if rumble { ", with rumble" } else { "" });
                self.sticks.insert(self.next, s);
                news.push(News::Plugged { id: self.next, kind, rumble });
            }
        }
    }

    fn hear_of_changes(&mut self) {
        let mut buf = [0u8; 4096];
        while let Some(n) = self.changes.as_mut().and_then(|f| f.read(&mut buf).ok()).filter(|&n| n > 0) {
            self.fresh.extend(names(&buf[..n]));
        }
    }
}

/// The file names in what inotify says: 12 bytes, the name's length, the name.
fn names(mut b: &[u8]) -> Vec<OsString> {
    let mut all = vec![];
    while let Some((head, rest)) = b.split_first_chunk::<16>() {
        let len = u32::from_ne_bytes([head[12], head[13], head[14], head[15]]) as usize;
        let Some(name) = rest.get(..len) else { break };
        all.extend(name.split(|&c| c == 0).next().filter(|n| !n.is_empty()).map(|n| OsStr::from_bytes(n).to_owned()));
        b = &rest[len..];
    }
    all
}

impl Source for Joysticks {
    fn ours(&self) -> bool {
        (self.ours)()
    }

    fn wait(&mut self, limit: Duration, want: Want, news: &mut Vec<News>) {
        let away = want != Want::Nothing && !self.ours();
        let want = if away { Want::Nothing } else { want };
        let was = std::mem::replace(&mut self.was, want);
        if want == Want::Nothing {
            self.close(news);
        } else {
            if was == Want::Nothing {
                self.fresh = std::fs::read_dir(DIR).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
            }
            self.meet(news);
        }
        let watched = want == Want::States;
        if watched && was != Want::States {
            self.sticks.values_mut().for_each(|s| s.behind = true);
        }
        let caught_up = !watched || self.sticks.values().all(|s| !s.behind);
        // States that nobody wants aren't even read; that a controller is gone is said in any case.
        let fd = |f: &File, on: bool| libc::pollfd { fd: f.as_raw_fd(), events: if on { libc::POLLIN } else { 0 }, revents: 0 };
        let mut fds = vec![fd(&self.wake, true)];
        fds.extend(self.sticks.values().map(|s| fd(&s.f, watched)));
        fds.extend(self.changes.iter().map(|f| fd(f, true)));
        let limit = if away || !self.sticks.is_empty() { limit.min(LOOK) } else { limit };
        let limit = if news.is_empty() && caught_up { limit } else { Duration::ZERO };
        let ts = libc::timespec { tv_sec: limit.as_secs() as libc::time_t, tv_nsec: limit.subsec_nanos() as libc::c_long };
        // SAFETY: a valid array of its length; the signal mask isn't changed.
        if unsafe { libc::ppoll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, &ts, std::ptr::null()) } < 0 {
            // Interrupted, or out of memory: not again and again without a pause.
            return std::thread::sleep(Duration::from_millis(1));
        }
        if fds[0].revents != 0 {
            let _ = (&*self.wake).read(&mut [0; 8]);
        }
        // Somebody else may have come to the screen while this waited.
        if !self.sticks.is_empty() && !self.ours() {
            return self.close(news);
        }
        let gone = |r: i16| r & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0;
        let mut states = vec![];
        let ready: Vec<i16> = fds[1..].iter().map(|f| f.revents).collect();
        let mut ready = ready.into_iter();
        self.sticks.retain(|&id, s| {
            let r = ready.next().unwrap_or(0);
            let here = !gone(r) && (!watched || r == 0 && !s.behind || s.read(&mut states).is_some());
            news.extend(states.drain(..).map(|state| News::State { id, state }));
            if !here {
                news.push(News::Gone { id });
            }
            here
        });
        if ready.next().is_some_and(|r| r != 0) {
            self.hear_of_changes();
            if want != Want::Nothing {
                self.meet(news);
            }
        }
    }

    fn motors(&mut self, id: Id, strong: u16, weak: u16) {
        if self.sticks.get_mut(&id).is_some_and(|s| s.motors(strong, weak).is_none()) {
            crate::viewer_log!("a controller doesn't rumble: {}", std::io::Error::last_os_error());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const XPAD: &[u16] = &[ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y];

    fn axes(of: &[u16]) -> Axes {
        let mut b = Bits([0; ABS_COUNT / 8]);
        of.iter().for_each(|&a| b.set(a, true));
        b
    }
    fn keys(of: &[u16]) -> Keys {
        let mut b = Bits([0; KEY_COUNT / 8]);
        of.iter().for_each(|&a| b.set(a, true));
        b
    }
    fn at(of: &[(u16, i32, i32, i32)]) -> [Axis; ABS_COUNT] {
        let mut all = [Axis::default(); ABS_COUNT];
        of.iter().for_each(|&(code, min, max, value)| all[usize::from(code)] = Axis { value, min, max, ..Axis::default() });
        all
    }

    #[test]
    fn drivers_put_things_in_different_places() {
        let xbox = Layout::new(&axes(XPAD), MICROSOFT);
        assert_eq!(xbox, Layout { right: Some((ABS_RX, ABS_RY)), triggers: Some((ABS_Z, ABS_RZ)), labels: true });
        let bluetooth = Layout::new(&axes(&[ABS_X, ABS_Y, ABS_Z, ABS_RZ, ABS_GAS, ABS_BRAKE]), MICROSOFT);
        assert_eq!((bluetooth.right, bluetooth.triggers), (Some((ABS_Z, ABS_RZ)), Some((ABS_BRAKE, ABS_GAS))));
        let switch = Layout::new(&axes(&[ABS_X, ABS_Y, ABS_RX, ABS_RY]), NINTENDO);
        assert_eq!(switch, Layout { right: Some((ABS_RX, ABS_RY)), triggers: None, labels: false });
        assert_eq!(Layout::new(&axes(&[ABS_X, ABS_Y]), 1).right, None);
        // X is on the left of an Xbox controller, the triangle at the top of a PlayStation's.
        let still = at(&[]);
        assert_eq!(xbox.state(&keys(&[0x133]), &still).buttons, button::WEST);
        assert_eq!(Layout::new(&axes(XPAD), SONY).state(&keys(&[0x133]), &still).buttons, button::NORTH);
        assert_eq!(switch.state(&keys(&[BTN_TR2]), &still), PadState { right_trigger: u16::MAX, ..PadState::default() });
    }

    #[test]
    fn a_whole_state() {
        let l = Layout::new(&axes(XPAD), MICROSOFT);
        let all = at(&[(ABS_X, -32768, 32767, -32768), (ABS_Y, -32768, 32767, 32767), (ABS_Z, 0, 1023, 1023), (ABS_RZ, 0, 1023, 0), (ABS_RX, 0, 255, 128), (ABS_RY, 0, 255, 255), (ABS_HAT0X, -1, 1, -1), (ABS_HAT0Y, -1, 1, 1)]);
        let s = l.state(&keys(&[BTN_SOUTH, 0x136, 0x13c, 167]), &all);
        let buttons = button::SOUTH | button::LEFT_SHOULDER | button::GUIDE | button::SHARE | button::LEFT | button::DOWN;
        assert_eq!(s, PadState { buttons, left_trigger: 65535, right_trigger: 0, left_x: -32768, left_y: 32767, right_x: 0, right_y: 32767 });
        // Both of its middles are the middle.
        for v in [127, 128] {
            assert_eq!(Axis { value: v, max: 255, ..Axis::default() }.stick(), 0);
        }
        assert_eq!(Axis { value: 500, min: -32768, max: 32767, ..Axis::default() }.stick(), 500);
        assert_eq!(Axis { value: 9999, max: 255, ..Axis::default() }.trigger(), 65535);
    }

    #[test]
    fn names_of_new_devices() {
        let mut b = vec![];
        for n in ["event5", "js0"] {
            b.extend([0; 12]);
            b.extend(16u32.to_ne_bytes());
            b.extend(n.bytes().chain(std::iter::repeat(0)).take(16));
        }
        assert_eq!(names(&b), ["event5", "js0"]);
        assert_eq!(names(&b[..40]), ["event5"]);
        assert_eq!(request::RUMBLE, 0x4030_4580);
    }

    #[test]
    fn closed_while_somebody_else_is_at_the_screen() {
        static OURS: AtomicBool = AtomicBool::new(true);
        let mut ends = [0; 2];
        // SAFETY: room for two descriptors, which are checked and then belong to the files.
        let (r, mut w) = unsafe {
            assert_eq!(libc::pipe2(ends.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC), 0);
            (File::from_raw_fd(ends[0]), File::from_raw_fd(ends[1]))
        };
        // The pipe's ends that are open here. Writing would tell too, but not reliably: a program that another
        // test starts at that moment has both ends as well, until it runs.
        let link = |fd: &std::path::Path| std::fs::read_link(fd).ok();
        let pipe = link(format!("/proc/self/fd/{}", w.as_raw_fd()).as_ref());
        let open = || std::fs::read_dir("/proc/self/fd").unwrap().flatten().filter(|e| link(&e.path()) == pipe).count();
        assert!(pipe.is_some() && open() == 2);
        let event = |kind: u16, code: u16, value: i32| {
            let mut e = vec![0; std::mem::size_of::<libc::input_event>() - 8];
            e.extend(kind.to_ne_bytes().into_iter().chain(code.to_ne_bytes()).chain(value.to_ne_bytes()));
            e
        };
        let press = |down| [event(EV_KEY, BTN_SOUTH, down), event(0, 0, 0)].concat();
        let (wake, make) = source(|| OURS.load(Ordering::Relaxed)).unwrap();
        let mut j = make();
        // As if it had been opened and looked at.
        (j.was, j.next) = (Want::States, 1);
        j.sticks.insert(1, Stick { path: "test".into(), f: r, layout: Layout::new(&axes(XPAD), MICROSOFT), axes: vec![], keys: keys(&[]), at: at(&[]), effect: -1, behind: false });
        let wait = |j: &mut Joysticks| {
            let mut news = vec![];
            j.wait(Duration::from_secs(5), Want::States, &mut news);
            news
        };
        w.write_all(&press(1)).unwrap();
        assert_eq!(wait(&mut j), [News::State { id: 1, state: PadState { buttons: button::SOUTH, ..PadState::default() } }]);
        // Not even read, though it's there; and the file is closed.
        w.write_all(&press(0)).unwrap();
        OURS.store(false, Ordering::Relaxed);
        assert_eq!(wait(&mut j), [News::Gone { id: 1 }]);
        assert_eq!(open(), 1);
        assert_eq!((wait(&mut j), j.was, j.ours()), (vec![], Want::Nothing, false));
        // Back again: looks for controllers as at the beginning.
        OURS.store(true, Ordering::Relaxed);
        wake();
        wait(&mut j);
        assert_eq!(j.was, Want::States);
    }

    /// Runs with whatever is plugged in here, which is nothing on most servers.
    #[test]
    fn it_wakes_up() {
        let (wake, make) = source(|| true).unwrap();
        let mut j = make();
        let mut news = vec![];
        for want in [Want::Nothing, Want::Presence, Want::States, Want::Nothing] {
            wake();
            let t = std::time::Instant::now();
            j.wait(Duration::from_secs(20), want, &mut news);
            assert!(t.elapsed() < Duration::from_secs(10));
        }
    }
}

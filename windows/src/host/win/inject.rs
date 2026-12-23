//! SendInput: keys by scancode (KEYEVENTF_SCANCODE, KEYEVENTF_EXTENDEDKEY for E0 keys) from HID
//! usages, absolute mouse over the captured output (MOUSEEVENTF_ABSOLUTE | VIRTUALDESK), buttons
//! incl. X buttons, wheel / horizontal wheel in WHEEL_DELTA units with fractions accumulated.
//! Everything held is released on ReleaseAll and when the session ends (Drop), buttons first.
//!
//! SendInput is blocked by UIPI for windows of elevated processes when the host isn't elevated,
//! and does nothing while the secure desktop (UAC, lock screen) is up; failures are logged
//! (rate-limited) and the session continues. A release that wasn't injected stays held and pending
//! (`input::Held`) and is retried with the next input event and when capture recovers
//! (`retry_releases`). Releases still pending when the session ends are logged and handed to a
//! host-level thread that retries them every second for up to 10 minutes after their session
//! ended (each release has its own deadline: `input::Leftover`; the UAC prompt or lock screen may
//! still be up); the next session takes over whatever is left. Only after that are they given up,
//! with a log line naming them. The same thread puts Caps Lock and Num Lock back
//! (`input::LockKeys`) if that has to wait for the desktop, however long.

use crate::host::input::{
    back_inside, consumer_vk, describe, hid_to_key, to_absolute, to_pixel, Held, KeyCode, Leftover, LockKeys, PxRect, Release, WheelAccumulator,
};
use crate::host::log;
use crate::host::session::{InputSink, OutputInfo};
use crate::host::stream::InputEvent;
use crate::protocol::{
    INPUT_CAPS_CONSUMER, INPUT_CAPS_LOCKS, INPUT_CAPS_RELATIVE, INPUT_CAPS_SCROLL, LOCK_CAPS, LOCK_NUM, MOUSE_BACK, MOUSE_FORWARD, MOUSE_LEFT, MOUSE_MIDDLE,
    MOUSE_RIGHT,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, SetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, XBUTTON1, XBUTTON2,
};

pub struct Injector {
    held: Held,
    wheel_x: WheelAccumulator,
    wheel_y: WheelAccumulator,
    locks: LockKeys,
    /// The captured output in virtual-desktop pixels.
    pub output: PxRect,
    failures: u32,
    last_failure_log: Option<Instant>,
    last_retry: Option<Instant>,
}

/// Pending releases are retried at most this often from input events (while the secure desktop is
/// up, every attempt fails).
const RETRY_EVERY: Duration = Duration::from_millis(250);

/// Releases still pending when a session ended (see the module doc).
static LEFTOVER: Mutex<Leftover> = Mutex::new(Leftover::new());
/// Lock keys still to be put back after a session.
static LEFTOVER_LOCKS: Mutex<Option<LockKeys>> = Mutex::new(None);
/// The host-level retry thread is running.
static RETRYING: AtomicBool = AtomicBool::new(false);
const LEFTOVER_RETRY_EVERY: Duration = Duration::from_secs(1);
const LEFTOVER_RETRY_FOR: Duration = Duration::from_secs(600);

fn release_input(r: Release) -> Option<INPUT> {
    match r {
        Release::Key(k) => hid_to_key(k).map(|c| key_input(c, false)),
        Release::Button(b) => button_input(b, false),
    }
}

fn leftover() -> std::sync::MutexGuard<'static, Leftover> {
    LEFTOVER.lock().unwrap_or_else(|e| e.into_inner())
}

fn leftover_locks() -> std::sync::MutexGuard<'static, Option<LockKeys>> {
    LEFTOVER_LOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// This PC's Caps Lock and Num Lock (`protocol::LOCK_*`).
fn lock_state() -> u8 {
    let on = |vk: VIRTUAL_KEY, bit| if unsafe { GetKeyState(vk.0 as i32) } & 1 != 0 { bit } else { 0 };
    on(VK_CAPITAL, LOCK_CAPS) | on(VK_NUMLOCK, LOCK_NUM)
}

/// Presses the lock keys that need it now.
fn press_locks(locks: &mut LockKeys) {
    if !locks.busy() {
        return;
    }
    let window = unsafe { GetForegroundWindow() }.0 as isize;
    for usage in locks.step(lock_state(), window, Instant::now()) {
        let Some(code) = hid_to_key(usage) else { continue };
        if (unsafe { SendInput(&[key_input(code, true), key_input(code, false)], std::mem::size_of::<INPUT>() as i32) }) == 0 {
            locks.refused(usage);
        }
    }
}

/// One round of putting lock keys back; whether that is done.
fn restore_leftover_locks() -> bool {
    let mut l = leftover_locks();
    if let Some(k) = l.as_mut() {
        press_locks(k);
        if k.busy() {
            return false;
        }
        *l = None;
    }
    true
}

/// Starts the host-level retry of `LEFTOVER` and `LEFTOVER_LOCKS` unless it is running.
fn retry_leftover() {
    if RETRYING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("glide-input-release".into()).spawn(|| {
        loop {
            std::thread::sleep(LEFTOVER_RETRY_EVERY);
            let locks_done = restore_leftover_locks();
            // Not holding LEFTOVER across SendInput: sessions starting or ending don't wait on it.
            // (A session that takes them over meanwhile may repeat a release; an extra up is harmless.)
            let batch = leftover().pending();
            if batch.is_empty() {
                if locks_done {
                    break; // or a new session took them over
                }
                continue;
            }
            let (tried, inputs): (Vec<Release>, Vec<INPUT>) = batch.iter().filter_map(|&r| release_input(r).map(|i| (r, i))).unzip();
            let n = if inputs.is_empty() { 0 } else { (unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) }) as usize };
            let injected = &tried[..n.min(tried.len())];
            // Done: injected, or nothing to inject for it.
            let done: Vec<Release> = batch.iter().copied().filter(|r| injected.contains(r) || !tried.contains(r)).collect();
            let mut l = leftover();
            let expired = l.settle(&done, Instant::now());
            if !injected.is_empty() {
                log(&format!("input: released {} left over from an ended session", describe(injected)));
            }
            if !expired.is_empty() {
                log(&format!(
                    "input: gave up releasing {} after {} min; they may still be held on this PC",
                    describe(&expired),
                    LEFTOVER_RETRY_FOR.as_secs() / 60
                ));
            }
            if l.is_empty() && locks_done {
                break;
            }
        }
        RETRYING.store(false, Ordering::SeqCst);
        // Leftovers added after the last check (another session ended just then).
        if !leftover().is_empty() || leftover_locks().is_some() {
            retry_leftover();
        }
    });
    if spawned.is_err() {
        RETRYING.store(false, Ordering::SeqCst);
        log(&format!("input: can't retry releasing {}; they may still be held on this PC", describe(&leftover().pending())));
    }
}

pub fn virtual_desktop() -> PxRect {
    unsafe {
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        PxRect { left: x, top: y, right: x + w.max(1), bottom: y + h.max(1) }
    }
}

fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn key_input(code: KeyCode, down: bool) -> INPUT {
    let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    let ki = match code {
        KeyCode::Scan(sc) => {
            let ext = if sc & crate::hid::EXT != 0 { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: sc & 0xFF, dwFlags: KEYEVENTF_SCANCODE | ext | up, time: 0, dwExtraInfo: 0 }
        }
        KeyCode::Vk { vk, extended } => {
            let ext = if extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: 0, dwFlags: ext | up, time: 0, dwExtraInfo: 0 }
        }
    };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
}

fn button_input(b: u8, down: bool) -> Option<INPUT> {
    let (flags, data) = match (b, down) {
        (MOUSE_LEFT, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MOUSE_LEFT, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MOUSE_RIGHT, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MOUSE_RIGHT, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MOUSE_MIDDLE, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MOUSE_MIDDLE, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MOUSE_BACK, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as u32),
        (MOUSE_BACK, false) => (MOUSEEVENTF_XUP, XBUTTON1 as u32),
        (MOUSE_FORWARD, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as u32),
        (MOUSE_FORWARD, false) => (MOUSEEVENTF_XUP, XBUTTON2 as u32),
        _ => return None,
    };
    Some(mouse(0, 0, data, flags))
}

impl Injector {
    pub fn new(output: PxRect) -> Injector {
        // Releases a previous session couldn't inject: this session retries them.
        let mut held = Held::default();
        let adopted = leftover().take();
        if !adopted.is_empty() {
            log(&format!("input: taking over releases left from the last session ({})", describe(&adopted)));
            held.adopt(&adopted);
        }
        let mut locks = leftover_locks().take().unwrap_or_default();
        locks.resume();
        Injector {
            held,
            locks,
            wheel_x: WheelAccumulator::default(),
            wheel_y: WheelAccumulator::default(),
            output,
            failures: 0,
            last_failure_log: None,
            last_retry: None,
        }
    }

    /// Injects `inputs` in order; returns how many SendInput took (the first n).
    fn send(&mut self, inputs: &[INPUT]) -> usize {
        if inputs.is_empty() {
            return 0;
        }
        let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
        if n < inputs.len() {
            self.failures += 1;
            let now = Instant::now();
            if self.last_failure_log.is_none_or(|t| now.duration_since(t).as_secs() >= 10) {
                log(&format!(
                    "input: SendInput injected {n} of {} events ({}; {} failures so far): the secure desktop (UAC / lock screen) or an elevated window has the input",
                    inputs.len(),
                    windows::core::Error::from_thread().message(),
                    self.failures
                ));
                self.last_failure_log = Some(now);
            }
        }
        n.min(inputs.len())
    }

    /// Injects `releases` in order; each one injected is forgotten, the rest stay pending.
    fn release(&mut self, releases: &[Release]) {
        let mut todo = Vec::with_capacity(releases.len());
        let mut inputs = Vec::with_capacity(releases.len());
        for &r in releases {
            match release_input(r) {
                Some(i) => {
                    todo.push(r);
                    inputs.push(i);
                }
                None => self.held.released(r, true), // nothing to inject for it
            }
        }
        let n = self.send(&inputs);
        for (k, r) in todo.into_iter().enumerate() {
            self.held.released(r, k < n);
        }
    }

    /// Retries releases SendInput refused earlier (call when injection may work again).
    pub fn retry_releases(&mut self) {
        if self.held.has_pending() {
            self.last_retry = Some(Instant::now());
            let p = self.held.pending();
            self.release(&p);
            if !self.held.has_pending() {
                log(&format!("input: released {} stuck keys/buttons", p.len()));
            }
        }
    }

    pub fn handle(&mut self, ev: &InputEvent) {
        if self.held.has_pending() && self.last_retry.is_none_or(|t| t.elapsed() >= RETRY_EVERY) {
            self.retry_releases();
        }
        press_locks(&mut self.locks);
        match *ev {
            InputEvent::MouseMove { x, y } => {
                let (px, py) = to_pixel(x, y, self.output);
                let (ax, ay) = to_absolute(px, py, virtual_desktop());
                self.send(&[mouse(ax, ay, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
            }
            InputEvent::MouseButton { button, down } => {
                if self.held.button(button, down) {
                    if down {
                        if let Some(i) = button_input(button, true) {
                            self.send(&[i]);
                        }
                    } else {
                        self.release(&[Release::Button(button)]);
                    }
                }
            }
            InputEvent::MouseDelta { dx, dy } => {
                // Like a mouse on this PC: programs that read the motion itself (games, 3D) get
                // the counts, the pointer moves by this PC's pointer speed.
                self.send(&[mouse(dx as i32, dy as i32, 0, MOUSEEVENTF_MOVE)]);
                self.keep_pointer_inside();
            }
            // Windows programs get the same messages from a wheel and a touchpad, in finer steps.
            InputEvent::Wheel { dx, dy, precise: _ } => {
                let mut v = Vec::new();
                let y = self.wheel_y.add(dy);
                if y != 0 {
                    v.push(mouse(0, 0, y as u32, MOUSEEVENTF_WHEEL));
                }
                let x = self.wheel_x.add(dx);
                if x != 0 {
                    v.push(mouse(0, 0, x as u32, MOUSEEVENTF_HWHEEL));
                }
                self.send(&v);
            }
            InputEvent::Key { usage, down } => {
                let Some(code) = hid_to_key(usage) else { return };
                if self.held.key(usage, down) {
                    if down {
                        self.send(&[key_input(code, true)]);
                    } else {
                        self.release(&[Release::Key(usage)]);
                    }
                }
            }
            InputEvent::Locks(want) => {
                self.locks.follow(want);
                press_locks(&mut self.locks);
            }
            InputEvent::Consumer { usage, down } => {
                // Pressed and released at once, so none can stay held.
                if let (Some(vk), true) = (consumer_vk(usage), down) {
                    let code = KeyCode::Vk { vk, extended: true };
                    self.send(&[key_input(code, true), key_input(code, false)]);
                }
            }
            InputEvent::ReleaseAll => self.release_all(),
        }
    }

    /// Relative motion can leave the streamed display for one the viewer doesn't see.
    fn keep_pointer_inside(&self) {
        let mut p = Default::default();
        unsafe {
            if GetCursorPos(&mut p).is_ok() {
                if let Some((x, y)) = back_inside(p.x, p.y, self.output) {
                    // Not SendInput, which programs would take for more motion.
                    let _ = SetCursorPos(x, y);
                }
            }
        }
    }

    /// Releases every key and button the viewer holds (buttons first, so a Ctrl-drag ends as a
    /// copy). Whatever SendInput refuses stays held and pending.
    pub fn release_all(&mut self) {
        let all = self.held.all();
        self.wheel_x.reset();
        self.wheel_y.reset();
        if !all.is_empty() {
            log(&format!("input: releasing {} keys/buttons", all.len()));
        }
        self.release(&all);
    }

    /// The session is over: releases everything and hands what SendInput still refuses to the
    /// host-level retry (and forgets it here, so a later call or Drop doesn't hand it over twice).
    pub fn finish(&mut self) {
        self.release_all();
        let p = self.held.take_pending();
        if !p.is_empty() {
            log(&format!("input: {} still held on this PC after the session (the secure desktop or an elevated window has the input); retrying in the background", describe(&p)));
            leftover().add(&p, Instant::now(), LEFTOVER_RETRY_FOR);
            retry_leftover();
        }
        let mut locks = std::mem::take(&mut self.locks);
        std::thread::sleep(locks.settling(Instant::now()));
        locks.restore(lock_state());
        press_locks(&mut locks);
        if locks.busy() {
            // Looks once more even when the press went through: it may have had no effect.
            *leftover_locks() = Some(locks);
            retry_leftover();
        }
    }
}

impl InputSink for Injector {
    fn handle(&mut self, ev: &InputEvent) {
        Injector::handle(self, ev);
    }
    fn caps(&self) -> u32 {
        INPUT_CAPS_SCROLL | INPUT_CAPS_RELATIVE | INPUT_CAPS_LOCKS | INPUT_CAPS_CONSUMER
    }
    fn set_output(&mut self, out: &OutputInfo) {
        self.output = out.rect;
        // Back from the secure desktop (or a mode change): input works again.
        self.recover();
    }
    fn recover(&mut self) {
        self.retry_releases();
        press_locks(&mut self.locks);
    }
    fn finish(&mut self) {
        Injector::finish(self);
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.finish();
    }
}

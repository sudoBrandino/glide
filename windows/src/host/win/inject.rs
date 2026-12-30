//! SendInput: keys by scancode (KEYEVENTF_SCANCODE, KEYEVENTF_EXTENDEDKEY for E0 keys) from HID
//! usages, absolute mouse over the captured output (MOUSEEVENTF_ABSOLUTE | VIRTUALDESK), buttons
//! incl. X buttons, wheel / horizontal wheel in WHEEL_DELTA units with fractions accumulated.
//! Everything held is released on ReleaseAll and when the session ends (Drop), buttons first.
//!
//! SendInput is blocked by UIPI for windows of elevated processes when the host isn't elevated,
//! and does nothing while the secure desktop (UAC, lock screen) is up; failures are logged
//! (rate-limited) and the session continues. A screen saver refuses input too: it is ended, and
//! gets nothing from the viewer (`input::SaverGate`, `saver`).
//!
//! UIPI blocks silently: SendInput counts the event as injected all the same. So a release only
//! counts as done if no elevated window was in the way and the key or button then reads as up
//! (`inject_releases`). Any other stays held and pending (`input::Held`) and is retried with the
//! next input event, when capture recovers, and a few times a second otherwise (`retry_releases`,
//! `retry_due`). Releases still pending when the session ends are logged and handed to a host-level
//! thread that retries them every second for up to 10 minutes after their session ended (each
//! release has its own deadline: `input::Leftover`; the UAC prompt or lock screen may still be up);
//! the next session takes over whatever is left. Only after that are they given up, with a log line
//! naming them. The same thread puts Caps Lock and Num Lock back (`input::LockKeys`) if that has to
//! wait for the desktop, however long.

use crate::host::input::{
    back_inside, consumer_vk, describe, hid_to_key, to_absolute, to_pixel, Held, KeyCode, Leftover, LockKeys, PxRect, Release, SaverGate, WheelAccumulator,
};
use super::desktop::locked;
use super::pointer::Pointers;
use super::saver;
use crate::host::log;
use crate::host::session::{Hold, InputSink, OutputInfo, VIEWER_SILENT};
use crate::host::stream::InputEvent;
use crate::host::typist::{Field, Handed, Keys, Typist};
use crate::protocol::{
    INPUT_CAPS_CONSUMER, INPUT_CAPS_LOCKS, INPUT_CAPS_PEN, INPUT_CAPS_RELATIVE, INPUT_CAPS_SCROLL, INPUT_CAPS_TEXT, INPUT_CAPS_TOUCH, LOCK_CAPS, LOCK_NUM, MOUSE_BACK, MOUSE_FORWARD, MOUSE_LEFT, MOUSE_MIDDLE,
    MOUSE_RIGHT,
};
use crate::win::pipe::{current_integrity, process_integrity};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Controls::{EM_GETLINECOUNT, EM_GETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowLongW, GetWindowThreadProcessId, SendMessageTimeoutW, SetCursorPos, WindowFromPoint, ES_MULTILINE, ES_PASSWORD, GUITHREADINFO,
    GWL_STYLE, SMTO_NORMAL, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_CHAR, WM_GETTEXTLENGTH, WM_NULL, XBUTTON1, XBUTTON2,
};

pub struct Injector {
    held: Held,
    wheel_x: WheelAccumulator,
    wheel_y: WheelAccumulator,
    locks: LockKeys,
    saver: SaverGate,
    pointers: Pointers,
    typist: Typist<TypedKeys>,
    /// By Windows, since the last look: a text.
    refused: Arc<AtomicBool>,
    /// The captured output in virtual-desktop pixels.
    pub output: PxRect,
    /// The pointer was last moved on this display, which is sent next to that one. Relative movement stays there.
    other: Option<PxRect>,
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

/// The virtual key that `GetAsyncKeyState` knows `r` by; None if there is none.
fn state_key(r: Release) -> Option<VIRTUAL_KEY> {
    match r {
        Release::Button(MOUSE_LEFT) => Some(VK_LBUTTON),
        Release::Button(MOUSE_RIGHT) => Some(VK_RBUTTON),
        Release::Button(MOUSE_MIDDLE) => Some(VK_MBUTTON),
        Release::Button(MOUSE_BACK) => Some(VK_XBUTTON1),
        Release::Button(MOUSE_FORWARD) => Some(VK_XBUTTON2),
        Release::Button(_) => None,
        Release::Key(k) => match hid_to_key(k)? {
            KeyCode::Vk { vk, .. } => Some(VIRTUAL_KEY(vk)),
            // SAFETY: no pointers.
            KeyCode::Scan(sc) => match unsafe { MapVirtualKeyW(u32::from(sc), MAPVK_VSC_TO_VK_EX) } {
                0 => None,
                vk => Some(VIRTUAL_KEY(vk as u16)),
            },
        },
    }
}

/// `r` reads as held down. Only meaningful while `gets_through`: Windows says "up" for
/// everything while an elevated window has the input.
fn reads_down(r: Release) -> bool {
    // SAFETY: no pointers.
    state_key(r).is_some_and(|vk| (unsafe { GetAsyncKeyState(i32::from(vk.0)) }) as u16 & 0x8000 != 0)
}

/// Whether this process's input reaches the window of `h`: not if its program runs at a higher
/// integrity level (UIPI), or if that can't be told.
fn reaches(h: HWND) -> bool {
    static OWN: OnceLock<Option<u32>> = OnceLock::new();
    if h.is_invalid() {
        return true; // no window there; SendInput's count tells
    }
    let mut pid = 0;
    // SAFETY: `pid` is a valid out pointer; a window that is gone gives 0.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    match (OWN.get_or_init(|| current_integrity().ok()), process_integrity(pid)) {
        (Some(own), Ok(theirs)) => theirs <= *own,
        _ => false,
    }
}

/// Whether a release gets through now and its result can be read: keys go to the window in front,
/// buttons to the one under the pointer.
fn gets_through(button: bool) -> bool {
    // SAFETY: `p` is a valid out pointer; the other calls take no pointers.
    unsafe {
        let mut p = POINT::default();
        reaches(GetForegroundWindow()) && (!button || GetCursorPos(&mut p).is_err() || reaches(WindowFromPoint(p)))
    }
}

/// Injects `releases` in order and returns those that are done: really up now, or nothing to
/// inject for them. The rest has to be repeated (an extra up is harmless).
fn inject_releases(releases: &[Release]) -> Vec<Release> {
    let (tried, inputs): (Vec<Release>, Vec<INPUT>) = releases.iter().filter_map(|&r| release_input(r).map(|i| (r, i))).unzip();
    if inputs.is_empty() {
        return releases.to_vec();
    }
    // Before and after: another window may come to the front in between.
    let before = [gets_through(false), gets_through(true)];
    // SAFETY: a slice of initialized INPUTs and their size.
    let n = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
    let after = [gets_through(false), gets_through(true)];
    let done = |r: Release| match tried.iter().position(|&t| t == r) {
        None => true,
        Some(i) => {
            let button = usize::from(matches!(r, Release::Button(_)));
            i < n && before[button] && after[button] && !reads_down(r)
        }
    };
    releases.iter().copied().filter(|&r| done(r)).collect()
}

fn leftover() -> std::sync::MutexGuard<'static, Leftover> {
    LEFTOVER.lock().unwrap_or_else(|e| e.into_inner())
}

fn leftover_locks() -> std::sync::MutexGuard<'static, Option<LockKeys>> {
    LEFTOVER_LOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// This PC's Caps Lock and Num Lock (`protocol::LOCK_*`). Only meaningful while `gets_through`.
fn lock_state() -> u8 {
    // SAFETY: no pointers.
    let on = |vk: VIRTUAL_KEY, bit| if unsafe { GetKeyState(vk.0 as i32) } & 1 != 0 { bit } else { 0 };
    on(VK_CAPITAL, LOCK_CAPS) | on(VK_NUMLOCK, LOCK_NUM)
}

/// Presses the lock keys that need it now.
fn press_locks(locks: &mut LockKeys) {
    // SAFETY: no arguments.
    let window = unsafe { GetForegroundWindow() };
    // No window while the secure desktop is up. Presses don't get through then, nor to an elevated
    // window, and the keys' states can't be read either.
    if !locks.busy() || window.is_invalid() || !gets_through(false) {
        return;
    }
    let (now, window, t) = (lock_state(), window.0 as isize, Instant::now());
    let press = if locked() { locks.step_locked(now, window, t) } else { locks.step(now, window, t) };
    for usage in press {
        let Some(code) = hid_to_key(usage) else { continue };
        // SAFETY: a slice of initialized INPUTs and their size.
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
            let done = inject_releases(&batch);
            let mut l = leftover();
            let expired = l.settle(&done, Instant::now());
            if !done.is_empty() {
                log(&format!("input: released {} left over from an ended session", describe(&done)));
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

/// On everything a viewer does here. The privacy screen tells it from what this PC's own keyboard and
/// mouse do, also when a program there changes that and sends it on (`curtain`).
pub const FROM_VIEWER: usize = 0x476C_6964;

fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: FROM_VIEWER } } }
}

fn key_input(code: KeyCode, down: bool) -> INPUT {
    let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    let ki = match code {
        KeyCode::Scan(sc) => {
            let ext = if sc & crate::hid::EXT != 0 { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: sc & 0xFF, dwFlags: KEYEVENTF_SCANCODE | ext | up, time: 0, dwExtraInfo: FROM_VIEWER }
        }
        KeyCode::Vk { vk, extended } => {
            let ext = if extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: 0, dwFlags: ext | up, time: 0, dwExtraInfo: FROM_VIEWER }
        }
    };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
}

/// One UTF-16 unit of typed text. Windows puts the two halves of an emoji together again.
fn unit_input(unit: u16, down: bool) -> INPUT {
    let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    let ki = KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: KEYEVENTF_UNICODE | up, time: 0, dwExtraInfo: FROM_VIEWER };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
}

/// Belong to a text (HID usages). The typing knows when a field has got to them.
const RETURN: u16 = 0x28;
const TAB: u16 = 0x2B;

/// Types on this PC.
struct TypedKeys {
    /// Windows didn't take it.
    refused: Arc<AtomicBool>,
}

/// The window with the keyboard.
fn focused() -> Option<HWND> {
    let mut g = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    // SAFETY: a valid out pointer.
    unsafe { GetGUIThreadInfo(0, &mut g) }.ok()?;
    Some(if g.hwndFocus.is_invalid() { g.hwndActive } else { g.hwndFocus }).filter(|w| !w.is_invalid())
}

/// Sends a message without pointers. None: no answer yet, or none allowed (an elevated window).
fn ask(w: HWND, msg: u32) -> Option<isize> {
    let mut answer = 0;
    // SAFETY: the message carries no pointers, and `answer` is a valid out pointer.
    let ok = unsafe { SendMessageTimeoutW(w, msg, WPARAM(0), LPARAM(0), SMTO_NORMAL, 250, Some(&mut answer)) }.0 != 0;
    // 32 bits, also below zero.
    ok.then_some(answer as u32 as i32 as isize)
}

/// Windows' own text fields, also as Notepad (`RichEditD2DPT`) and Windows Forms name them.
fn is_field(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c == "edit" || c.starts_with("richedit") || c.contains(".edit.") || c.contains(".richedit")
}

/// The text field `w` and its caret. None: it isn't one, or doesn't answer.
fn field(w: HWND) -> Option<Field> {
    let mut class = [0u16; 100];
    // SAFETY: a valid buffer.
    let n = unsafe { GetClassNameW(w, &mut class) } as usize;
    if !is_field(&String::from_utf16_lossy(&class[..n])) {
        return None;
    }
    // The start of the selection, or -1 where a text is too long for the message.
    let caret = match ask(w, EM_GETSEL)? {
        -1 => -1,
        both => both & 0xFFFF,
    };
    let len = ask(w, WM_GETTEXTLENGTH)?;
    let count = ask(w, EM_GETLINECOUNT)?;
    // SAFETY: reads a number of the window.
    let style = unsafe { GetWindowLongW(w, GWL_STYLE) };
    Some(Field { id: w.0 as isize, caret, len, count, lines: style & ES_MULTILINE != 0, keys: style & ES_PASSWORD != 0 })
}

impl Keys for TypedKeys {
    fn field(&mut self) -> Option<Field> {
        focused().and_then(field)
    }

    fn hand(&mut self, field: &Field, unit: u16) -> Handed {
        // SAFETY: the message carries no pointers; a window that is gone is refused.
        let answered = unsafe { SendMessageTimeoutW(HWND(field.id as *mut _), WM_CHAR, WPARAM(unit as usize), LPARAM(1), SMTO_NORMAL, 1000, None) }.0 != 0;
        // SAFETY: the last error of this thread, right after the call.
        match (answered, unsafe { GetLastError() }) {
            (true, _) => Handed::Taken,
            (_, ERROR_ACCESS_DENIED) => Handed::Refused,
            _ => Handed::Waits,
        }
    }

    fn press(&mut self, unit: u16) -> bool {
        // Down and up in one call: nothing of the PC's own keyboard comes between them, and none stays down.
        let keys = [unit_input(unit, true), unit_input(unit, false)];
        // SAFETY: a slice of initialized INPUTs and their size.
        let sent = unsafe { SendInput(&keys, std::mem::size_of::<INPUT>() as i32) } == 2;
        self.refused.fetch_or(!sent, Ordering::SeqCst);
        sent
    }

    fn shortcut(&mut self) -> bool {
        shortcut_held()
    }

    fn answers(&mut self) -> bool {
        let Some(w) = focused() else { return true };
        let from = Instant::now();
        ask(w, WM_NULL);
        from.elapsed() < Duration::from_millis(200)
    }
}

/// Ctrl, Alt or the Windows key is down, from the viewer or on this PC's own keyboard: typed text would be a
/// shortcut.
fn shortcut_held() -> bool {
    [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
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
        let refused = Arc::<AtomicBool>::default();
        Injector {
            held,
            locks,
            saver: SaverGate::default(),
            wheel_x: WheelAccumulator::default(),
            wheel_y: WheelAccumulator::default(),
            pointers: Pointers::new(output),
            typist: Typist::new(TypedKeys { refused: refused.clone() }),
            refused,
            output,
            other: None,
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
            let error = windows::core::Error::from_thread().message();
            self.end_saver();
            if self.saver.closed() {
                return 0;
            }
            self.failed(&format!("SendInput injected {n} of {} events ({})", inputs.len(), error));
        }
        n.min(inputs.len())
    }

    /// For input that a screen saver may have refused, not for releases: a viewer that only
    /// connects or lets go leaves it running.
    fn end_saver(&mut self) {
        if let Some(time) = self.saver.used(saver::front(), Instant::now()) {
            saver::end(time);
        }
    }

    /// Whether input gets past the screen saver, if there was one. Once the desktop is back, what
    /// the viewer let go of meanwhile is released first.
    fn past_saver(&mut self) -> bool {
        if self.saver.closed() && self.saver.look(saver::settled()) {
            self.retry_releases();
        }
        !self.saver.closed()
    }

    /// Input while a screen saver is there, or the lock screen after it. None of it is passed on,
    /// also not later, except that keys and buttons held since before are released then.
    fn at_saver(&mut self, ev: &InputEvent) {
        match *ev {
            InputEvent::Key { usage, down: false } => self.release_later(Release::Key(usage)),
            InputEvent::MouseButton { button, down: false } => self.release_later(Release::Button(button)),
            InputEvent::ReleaseAll => {
                self.wheel_x.reset();
                self.wheel_y.reset();
                let _ = self.pointers.release_all();
                for r in self.held.all() {
                    self.release_later(r);
                }
            }
            InputEvent::Locks(want) => self.locks.follow(want),
            InputEvent::Consumer { down: false, .. } => {}
            InputEvent::Touch(_) | InputEvent::Pen(_) => {
                if !ev.only_releases() {
                    self.end_saver();
                }
            }
            InputEvent::Key { .. } | InputEvent::MouseButton { .. } | InputEvent::MouseMove { .. } | InputEvent::MouseDelta { .. } | InputEvent::Wheel { .. } | InputEvent::Consumer { .. } | InputEvent::Text(_) => {
                self.end_saver()
            }
        }
    }

    fn release_later(&mut self, r: Release) {
        if self.held.holds(r) {
            self.held.released(r, false);
        }
    }

    /// Touch and pen are over after an error; a screen saver in the way is ended like for a mouse.
    fn pointed(&mut self, r: Result<(), String>) {
        if let Err(e) = r {
            self.end_saver();
            if !self.saver.closed() {
                self.failed(&e);
            }
        }
    }

    /// Presses a key or button. One that a screen saver refused was never down, so nothing is left
    /// to release.
    fn press(&mut self, r: Release, input: INPUT, held_before: bool) {
        self.send(&[input]);
        if self.saver.closed() && !held_before {
            self.held.released(r, true);
        }
    }

    /// Counts input that didn't arrive; logs `what` at most every 10 s.
    fn failed(&mut self, what: &str) {
        self.failures += 1;
        let now = Instant::now();
        if self.last_failure_log.is_none_or(|t| now.duration_since(t).as_secs() >= 10) {
            log(&format!("input: {what}; {} failures so far: the secure desktop (UAC / lock screen) or an elevated window has the input", self.failures));
            self.last_failure_log = Some(now);
        }
    }

    /// Injects `releases` in order; each one that is done is forgotten, the rest stay pending.
    fn release(&mut self, releases: &[Release]) {
        let done = inject_releases(releases);
        for &r in releases {
            self.held.released(r, done.contains(&r));
        }
        if done.len() < releases.len() {
            self.failed(&format!("{} of {} releases didn't get through", releases.len() - done.len(), releases.len()));
        }
    }

    /// Retries pending releases, at most every `RETRY_EVERY`.
    pub fn retry_due(&mut self) {
        if self.past_saver() && self.held.has_pending() && self.last_retry.is_none_or(|t| t.elapsed() >= RETRY_EVERY) {
            self.retry_releases();
        }
    }

    /// Retries releases that didn't get through earlier (call when injection may work again).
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

    fn look_at_typist(&mut self) {
        if self.refused.swap(false, Ordering::SeqCst) {
            self.end_saver();
            if !self.saver.closed() {
                self.failed("the rest of a text wasn't typed");
            }
        }
    }

    pub fn handle(&mut self, ev: &InputEvent) {
        self.handle_on(0, ev);
    }

    /// `on`: the stream of the display that a touch or a pen is on (§13; 0 = the main one).
    fn handle_on(&mut self, on: u8, ev: &InputEvent) {
        self.look_at_typist();
        if !self.past_saver() {
            return self.at_saver(ev);
        }
        self.retry_due();
        press_locks(&mut self.locks);
        match *ev {
            InputEvent::Touch(ref contacts) => {
                self.typist.follows();
                let r = self.pointers.touch(on, contacts);
                self.pointed(r);
            }
            InputEvent::Pen(ref p) => {
                self.typist.follows();
                let r = self.pointers.pen(on, p);
                self.pointed(r);
            }
            InputEvent::MouseMove { x, y } => {
                let (px, py) = to_pixel(x, y, self.other.unwrap_or(self.output));
                let (ax, ay) = to_absolute(px, py, virtual_desktop());
                self.send(&[mouse(ax, ay, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
            }
            InputEvent::MouseButton { button, down } => {
                self.typist.follows();
                let before = self.held.holds(Release::Button(button));
                if self.held.button(button, down) {
                    if down {
                        if let Some(i) = button_input(button, true) {
                            self.press(Release::Button(button), i, before);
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
                if !self.saver.closed() {
                    self.keep_pointer_inside();
                }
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
                let before = self.held.holds(Release::Key(usage));
                let breaks = matches!(usage, RETURN | TAB);
                if !breaks {
                    self.typist.follows();
                }
                if self.held.key(usage, down) {
                    if down && breaks {
                        self.typist.follows_break(usage == TAB);
                    }
                    if down {
                        self.press(Release::Key(usage), key_input(code, true), before);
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
            // Not here, as it takes a moment. What comes after it waits (`hold`).
            InputEvent::Text(ref t) => {
                if !shortcut_held() {
                    self.typist.add(t.as_str());
                }
            }
            InputEvent::ReleaseAll => self.release_all(),
        }
    }

    /// Relative motion can leave the display for one the viewer doesn't see.
    fn keep_pointer_inside(&self) {
        let mut p = Default::default();
        unsafe {
            if GetCursorPos(&mut p).is_ok() {
                if let Some((x, y)) = back_inside(p.x, p.y, self.other.unwrap_or(self.output)) {
                    // Not SendInput, which programs would take for more motion.
                    let _ = SetCursorPos(x, y);
                }
            }
        }
    }

    /// Releases every key and button the viewer holds (buttons first, so a Ctrl-drag ends as a
    /// copy). Whatever SendInput refuses stays held and pending.
    pub fn release_all(&mut self) {
        self.typist.stop();
        let all = self.held.all();
        self.wheel_x.reset();
        self.wheel_y.reset();
        // Refused (the secure desktop): then nothing touches any more either.
        let _ = self.pointers.release_all();
        if !all.is_empty() {
            self.typist.follows();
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
        locks.restore();
        press_locks(&mut locks);
        if locks.busy() {
            // Looks once more even when the press went through: it may have had no effect.
            *leftover_locks() = Some(locks);
            retry_leftover();
        }
    }
}

impl InputSink for Injector {
    fn start_input_thread() {
        crate::win::use_physical_pixels();
    }
    fn handle(&mut self, ev: &InputEvent) {
        if matches!(ev, InputEvent::MouseMove { .. }) {
            self.other = None;
        }
        Injector::handle(self, ev);
    }
    fn move_on(&mut self, out: &OutputInfo, _: bool, x: f32, y: f32) {
        self.other = Some(out.rect);
        Injector::handle(self, &InputEvent::MouseMove { x, y });
    }
    fn point_on(&mut self, stream: u8, out: &OutputInfo, ev: &InputEvent) {
        self.pointers.set_output(stream, out.rect);
        self.handle_on(stream, ev);
    }
    fn leave(&mut self, stream: u8) {
        if stream != 0 {
            // It may be on another one that stays: then the next position says so.
            self.other = None;
        }
        // Refused (the secure desktop): then nothing touches any more either.
        let _ = self.pointers.leave(stream);
    }
    fn hold(&self) -> Hold {
        Hold { on: self.typist.is_busy(), turn: 0, types: true }
    }
    fn caps(&self) -> u32 {
        INPUT_CAPS_SCROLL | INPUT_CAPS_RELATIVE | INPUT_CAPS_LOCKS | INPUT_CAPS_CONSUMER | INPUT_CAPS_TEXT
    }
    fn pointer_caps(&self) -> u32 {
        if super::pointer::available() { INPUT_CAPS_TOUCH | INPUT_CAPS_PEN } else { 0 }
    }
    fn set_output(&mut self, out: &OutputInfo) {
        self.output = out.rect;
        self.pointers.set_output(0, out.rect);
        // Back from the secure desktop (or a mode change): input works again.
        self.recover();
    }
    fn recover(&mut self) {
        if !self.past_saver() {
            return;
        }
        self.retry_releases();
        press_locks(&mut self.locks);
    }
    fn text_missing(&mut self) -> bool {
        self.typist.missing()
    }
    fn viewer_silent(&mut self) {
        self.typist.give_up();
        let keys = self.held.typing();
        if keys.is_empty() {
            return;
        }
        log(&format!("input: nothing from the viewer for {} s; releasing {}", VIEWER_SILENT.as_secs(), describe(&keys)));
        if self.past_saver() {
            self.release(&keys);
        } else {
            keys.into_iter().for_each(|r| self.release_later(r));
        }
    }
    fn retry_due(&mut self) {
        self.look_at_typist();
        Injector::retry_due(self);
        if !self.saver.closed() {
            press_locks(&mut self.locks);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use windows::core::{w, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT, WAIT_OBJECT_0};
    use windows::Win32::Security::{
        CreateWellKnownSid, DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenIntegrityLevel, TokenPrimary, WinMediumLabelSid, PSID, SID_AND_ATTRIBUTES,
        TOKEN_ALL_ACCESS, TOKEN_MANDATORY_LABEL,
    };
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, FindWindowW, GetWindowRect, PeekMessageW, SendMessageW, SetForegroundWindow,
        MSG, PM_REMOVE, WM_GETTEXT, WS_BORDER, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };

    const F13: u16 = 0x68; // USB HID usage
    const DIR: &str = "GLIDE_TEST_UIPI_DIR";

    #[test]
    fn every_release_has_a_state_to_read() {
        for b in 0..=crate::host::input::MAX_BUTTON {
            assert!(state_key(Release::Button(b)).is_some(), "button {b}");
        }
        assert_eq!(state_key(Release::Key(F13)), Some(VK_F13));
        assert_eq!(state_key(Release::Key(crate::hid::HID_LCTRL)), Some(VK_LCONTROL));
        assert_eq!(state_key(Release::Key(crate::hid::HID_RSHIFT)), Some(VK_RSHIFT));
        assert_eq!(state_key(Release::Key(crate::hid::HID_RALT)), Some(VK_RMENU));
        assert_eq!(state_key(Release::Key(crate::hid::HID_LGUI)), Some(VK_LWIN));
    }

    /// Handles this thread's window messages until `done`, for 20 s at most.
    fn pump_until(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "{what}: not within 20 s");
            let mut m = MSG::default();
            // SAFETY: `m` is a valid out pointer.
            unsafe {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A window of this process at (`x`, 100), 200 pixels wide and high.
    fn window(x: i32) -> HWND {
        // SAFETY: a system window class; all pointers are static strings.
        unsafe { CreateWindowExW(WS_EX_TOPMOST, w!("EDIT"), w!("Glide test"), WS_POPUP | WS_VISIBLE | WS_BORDER, x, 100, 200, 200, None, None, None, None) }.unwrap()
    }

    /// Clicks at (`x`, 200): the window there comes to the front.
    fn click(x: i32) {
        let (ax, ay) = to_absolute(x, 200, virtual_desktop());
        let to = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        // SAFETY: a slice of initialized INPUTs and their size.
        unsafe { SendInput(&[mouse(ax, ay, 0, to), mouse(0, 0, 0, MOUSEEVENTF_LEFTDOWN), mouse(0, 0, 0, MOUSEEVENTF_LEFTUP)], std::mem::size_of::<INPUT>() as i32) };
    }

    fn step(dir: &Path, name: &str) {
        std::fs::write(dir.join(name), "").unwrap();
    }

    /// Starts test `name` of this program as a normal, not elevated process.
    fn start_normal(name: &str) -> HANDLE {
        // SAFETY: Win32 calls with valid arguments; `sid` outlives the label that points to it.
        unsafe {
            let (mut own, mut t) = (HANDLE::default(), HANDLE::default());
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own).unwrap();
            DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut t).unwrap();
            let mut sid = [0u64; 9];
            let mut len = std::mem::size_of_val(&sid) as u32;
            let psid = PSID(sid.as_mut_ptr().cast());
            CreateWellKnownSid(WinMediumLabelSid, None, Some(psid), &mut len).unwrap();
            let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: psid, Attributes: 0x20 } }; // SE_GROUP_INTEGRITY
            SetTokenInformation(t, TokenIntegrityLevel, (&label as *const TOKEN_MANDATORY_LABEL).cast(), std::mem::size_of_val(&label) as u32 + len).unwrap();
            let exe = std::env::current_exe().unwrap();
            let mut cmd: Vec<u16> = format!("\"{}\" {name} --exact --ignored --nocapture", exe.display()).encode_utf16().chain([0]).collect();
            let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
            let mut pi = PROCESS_INFORMATION::default();
            CreateProcessAsUserW(Some(t), None, Some(PWSTR(cmd.as_mut_ptr())), None, None, true, PROCESS_CREATION_FLAGS(0), None, None, &si, &mut pi).unwrap();
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(t);
            let _ = CloseHandle(own);
            pi.hProcess
        }
    }

    /// The viewer lets go of a key while an elevated window is in front: Windows drops the release
    /// without a word, so it has to be repeated until the key is up. This process is the elevated
    /// one; `releasing_as_a_normal_program` is Glide. Takes over the screen, so it is ignored: CI
    /// runs it by name on a throwaway machine.
    #[test]
    #[ignore = "needs administrator rights, and puts windows in front"]
    fn a_release_that_an_elevated_window_swallows_is_repeated() {
        assert!(current_integrity().unwrap() >= 0x3000, "run it as an administrator");
        let dir: PathBuf = std::env::temp_dir().join(format!("glide-uipi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var(DIR, &dir);
        let there = |n: &str| dir.join(n).exists();
        let down = || reads_down(Release::Key(F13)); // reliable here: nothing runs above this process

        let child = start_normal("host::win::inject::tests::releasing_as_a_normal_program");
        // SAFETY: the handle is open until the end of the test.
        let running = || unsafe { WaitForSingleObject(child, 0) } != WAIT_OBJECT_0;
        let wait = |n: &str| pump_until(n, || there(n) || !running());
        wait("window");
        click(200);
        step(&dir, "press");
        wait("pressed");
        assert!(down(), "the key went down while a normal window was in front");

        let top = window(400);
        click(500);
        // SAFETY: no arguments.
        pump_until("the elevated window in front", || unsafe { GetForegroundWindow() } == top);
        step(&dir, "release");
        wait("released");
        let swallowed = down();
        // SAFETY: created above, on this thread.
        unsafe { DestroyWindow(top) }.unwrap();
        click(200);
        step(&dir, "gone");
        pump_until("the normal program ends", || !running());
        let stuck = down();
        // SAFETY: the handle is open; `code` is a valid out pointer.
        let mut code = 1;
        unsafe {
            GetExitCodeProcess(child, &mut code).unwrap();
            let _ = TerminateProcess(child, 1);
            let _ = CloseHandle(child);
            // Whatever happened, don't leave it held.
            SendInput(&[key_input(hid_to_key(F13).unwrap(), false)], std::mem::size_of::<INPUT>() as i32);
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(swallowed, "Windows no longer drops that release: this test proves nothing");
        assert!(!stuck, "the key is still held on this PC");
        assert_eq!(code, 0, "the normal program failed");
    }

    /// The other half of the test above.
    #[test]
    #[ignore = "started by a_release_that_an_elevated_window_swallows_is_repeated"]
    fn releasing_as_a_normal_program() {
        let dir = PathBuf::from(std::env::var_os(DIR).expect("started by the other test"));
        let wait = |n: &str| pump_until(n, || dir.join(n).exists());
        let own = window(100);
        let mut inj = Injector::new(virtual_desktop());
        step(&dir, "window");
        wait("press");
        // SAFETY: no arguments.
        pump_until("the normal window in front", || unsafe { GetForegroundWindow() } == own);
        inj.handle(&InputEvent::Key { usage: F13, down: true });
        step(&dir, "pressed");
        wait("release");
        inj.handle(&InputEvent::Key { usage: F13, down: false });
        assert!(inj.held.has_pending(), "the release isn't taken for done");
        step(&dir, "released");
        wait("gone");
        // Nothing more comes from the viewer.
        pump_until("the release gets through", || {
            inj.retry_due();
            !inj.held.has_pending()
        });
    }

    #[test]
    fn text_fields_are_known_by_their_class() {
        for yes in ["Edit", "RichEditD2DPT", "RICHEDIT50W", "RichEdit20W", "WindowsForms10.EDIT.app.0.141b42a_r6_ad1", "WindowsForms10.RichEdit20W.app.0.1"] {
            assert!(is_field(yes), "{yes}");
        }
        for no in ["", "Notepad", "Chrome_RenderWidgetHostHWND", "SynEdit", "Windows.UI.Input.InputSite.WindowClass"] {
            assert!(!is_field(no), "{no}");
        }
    }

    fn class(w: HWND) -> String {
        let mut class = [0u16; 100];
        // SAFETY: a valid buffer.
        let n = unsafe { GetClassNameW(w, &mut class) } as usize;
        String::from_utf16_lossy(&class[..n])
    }

    /// What a text field says.
    fn text_of(w: HWND) -> String {
        let mut text = [0u16; 8000];
        // SAFETY: a valid buffer with its size; WM_GETTEXT is carried to other processes.
        let n = unsafe { SendMessageW(w, WM_GETTEXT, Some(WPARAM(text.len())), Some(LPARAM(text.as_mut_ptr() as isize))) }.0;
        String::from_utf16_lossy(&text[..n as usize]).replace("\r\n", "\n").replace('\r', "\n")
    }

    /// Notepad gets every character once, in order, and Return where it belongs. Windows 11's takes a few key
    /// messages before it asks for their characters (see `typist`); `GLIDE_TEST_NOTEPAD=store` opens that one where
    /// `notepad.exe` is the old one. Types into whatever Notepad shows, so it is ignored: only for a throwaway machine.
    #[test]
    #[ignore = "opens Notepad and types into it"]
    fn typed_text_reaches_notepad() {
        // SAFETY: a static string.
        let notepad = || unsafe { FindWindowW(w!("Notepad"), None) }.ok();
        assert!(notepad().is_none(), "somebody's own Notepad is open");
        let store = std::env::var("GLIDE_TEST_NOTEPAD").is_ok_and(|v| v == "store");
        let (program, args) = if store { ("explorer.exe", &["shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"][..]) } else { ("notepad.exe", &[][..]) };
        let mut started = std::process::Command::new(program).args(args).spawn().unwrap();
        pump_until("Notepad's window", || notepad().is_some());
        let top = notepad().unwrap();
        let mut inj = Injector::new(virtual_desktop());
        // SAFETY: no arguments.
        let in_front = || unsafe { GetForegroundWindow() };
        let field = |inj: &mut Injector| {
            let mut field = None;
            pump_until("the keyboard in Notepad's text", || {
                std::thread::sleep(Duration::from_secs(2));
                let mut r = RECT::default();
                // SAFETY: a window of another process and a valid out pointer.
                unsafe {
                    let _ = SetForegroundWindow(top);
                    GetWindowRect(top, &mut r).unwrap();
                }
                let (x, y) = to_absolute((r.left + r.right) / 2, (r.top + r.bottom) / 2, virtual_desktop());
                let to = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
                inj.send(&[mouse(x, y, 0, to), mouse(0, 0, 0, MOUSEEVENTF_LEFTDOWN), mouse(0, 0, 0, MOUSEEVENTF_LEFTUP)]);
                std::thread::sleep(Duration::from_millis(500));
                field = focused().filter(|w| in_front() == top && super::field(*w).is_some());
                field.is_some()
            });
            field.unwrap()
        };
        let mut text = field(&mut inj);
        println!("Notepad's field is a {}", class(text));
        assert!(!store || class(text) == "RichEditD2DPT", "not Windows 11's");
        assert_eq!(text_of(text), "", "an empty page");

        // Notepad's autocorrection looks at each word of the second one when the next begins.
        let some = ["Typed: Zz 19 ÄÖÜ ß € @ \\ { } | ~ ^ 👋 字 and the rest of a line, x-y.z_1 (2+3)=5; 'ok'? #end!", "morning river Über käme window (two) yellow Größe 50% paper 👋 table stone a+b=c garden seven cloud letter Straße"];
        let done = |inj: &Injector| pump_until("typed", || !inj.hold().on);
        let (mut typed, mut lines, mut lost) = (String::new(), 0, 0);
        while lines < 40 {
            let line = some[lines % 2];
            let from = Instant::now();
            for piece in line.chars().collect::<Vec<_>>().chunks(20) {
                inj.handle(&InputEvent::Text(crate::protocol::InputText::new(piece.iter().collect()).unwrap()));
            }
            assert!(from.elapsed() < Duration::from_secs(1), "handling input never waits");
            done(&inj);
            let took = from.elapsed();
            for down in [true, false] {
                inj.handle(&InputEvent::Key { usage: 0x28, down });
            }
            let (end, mut got) = (Instant::now() + Duration::from_secs(5), String::new());
            let wanted = format!("{typed}{line}\n");
            while got != wanted && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
                got = text_of(text);
            }
            if got == wanted {
                assert!(!inj.text_missing());
                println!("line {lines}: {} characters in {took:?}", line.chars().count());
                assert!(took < Duration::from_secs(6), "{took:?}");
                (typed, lines) = (got, lines + 1);
                continue;
            }
            // A new machine opens windows of its own, and what is typed goes there. Only that is no fault of ours.
            let thief = in_front();
            assert!(thief != top, "line {lines}, with the keyboard in a {:?}: {got:?}", focused().map(class));
            println!("line {lines}: a {} took the keyboard", class(thief));
            inj.text_missing();
            lost += 1;
            assert!(lost < 5, "Notepad doesn't keep the keyboard");
            text = field(&mut inj);
            for (usage, down) in [(crate::hid::HID_LCTRL, true), (0x4D, true), (0x4D, false), (crate::hid::HID_LCTRL, false)] {
                inj.handle(&InputEvent::Key { usage, down }); // Ctrl+End
            }
            typed = text_of(text);
        }
        // Stopped: what is left isn't typed, and no key stays down.
        inj.handle(&InputEvent::Text(crate::protocol::InputText::new("x".repeat(200)).unwrap()));
        std::thread::sleep(Duration::from_millis(300));
        inj.handle(&InputEvent::ReleaseAll);
        std::thread::sleep(Duration::from_millis(500));
        let more = text_of(text).matches('x').count() - typed.matches('x').count();
        assert!((1..100).contains(&more), "{more}");
        let _ = started.kill();
        let _ = started.wait();
    }
}

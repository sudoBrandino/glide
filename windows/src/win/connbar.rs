//! Connection bar glue (UI thread): pointer tracking, hit testing, the hide timer, and telling the
//! renderer what to draw. Every window of the session has one (`init`, `gone`). The state machine is
//! `crate::connbar`; drawing is `Renderer::set_bar`.

use crate::connbar::{tab_rect, ConnBar, Rect};
use crate::ui::session::{Bar, Part};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Timer id used by the viewer window for the bar (100 ms while it may hide).
pub const BAR_TIMER: usize = 6;

/// Each window's visible tab size as last rasterized by its render thread. None = not yet known.
static SIZES: Mutex<BTreeMap<isize, (i32, i32)>> = Mutex::new(BTreeMap::new());

struct UiBar {
    bar: ConnBar,
    look: Bar,
    /// The menu is open below it.
    menu: bool,
    /// What the renderer currently shows (None = hidden).
    drawn: Option<Bar>,
    timer: bool,
    show: Box<dyn Fn(Option<Bar>)>,
}

thread_local! {
    static BARS: RefCell<BTreeMap<isize, UiBar>> = const { RefCell::new(BTreeMap::new()) };
}

/// UI thread, once for a window. `show(Some(bar))` / `show(None)` asks the renderer to draw / hide the tab.
pub fn init(hwnd: HWND, pinned: bool, label: &str, show: Box<dyn Fn(Option<Bar>)>) {
    let bar = UiBar { bar: ConnBar::new(pinned), look: Bar { label: label.into(), ..Default::default() }, menu: false, drawn: None, timer: false, show };
    BARS.with(|b| b.borrow_mut().insert(hwnd.0 as isize, bar));
    sync(hwnd);
}

/// The window is closed, and nothing draws in it any more.
pub fn gone(hwnd: HWND) {
    BARS.with(|b| b.borrow_mut().remove(&(hwnd.0 as isize)));
    SIZES.lock().unwrap().remove(&(hwnd.0 as isize));
}

/// The window's render thread: the tab's visible size after rasterizing it.
pub fn set_size(hwnd: HWND, w: u32, h: u32) {
    SIZES.lock().unwrap().insert(hwnd.0 as isize, (w as i32, h as i32));
}

fn scale(hwnd: HWND) -> f32 {
    unsafe { GetDpiForWindow(hwnd).max(96) as f32 / 96.0 }
}

fn client_w(hwnd: HWND) -> i32 {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    rc.right - rc.left
}

/// The tab rect in client coordinates (estimated until the renderer reports its size).
pub fn tab(hwnd: HWND) -> Rect {
    let known = SIZES.lock().unwrap().get(&(hwnd.0 as isize)).copied();
    let (w, h) = known.unwrap_or_else(|| {
        let sc = scale(hwnd);
        ((260.0 * sc) as i32, (38.0 * sc) as i32)
    });
    tab_rect(client_w(hwnd), w, h)
}

fn with<R>(hwnd: HWND, f: impl FnOnce(&mut UiBar) -> R) -> Option<R> {
    BARS.with(|b| b.borrow_mut().get_mut(&(hwnd.0 as isize)).map(f))
}

/// Push the desired state to the renderer if it changed, and run the timer while needed.
fn sync(hwnd: HWND) {
    with(hwnd, |u| {
        if !u.bar.visible() {
            u.look.hover = None;
        }
        let hover = if u.menu { Some(Part::Menu) } else { u.look.hover };
        let want = u.bar.visible().then(|| Bar { pinned: u.bar.pinned, small: u.bar.small(), hover, ..u.look.clone() });
        let timer = u.bar.visible() && !u.bar.pinned || u.bar.needs_timer();
        if u.drawn != want {
            u.drawn = want.clone();
            (u.show)(want);
        }
        if u.timer != timer {
            unsafe {
                if timer {
                    u.timer = SetTimer(Some(hwnd), BAR_TIMER, 100, None) != 0;
                } else {
                    let _ = KillTimer(Some(hwnd), BAR_TIMER);
                    u.timer = false;
                }
            }
        }
    });
}

pub fn dpi_changed(hwnd: HWND) {
    SIZES.lock().unwrap().remove(&(hwnd.0 as isize));
    with(hwnd, |u| u.drawn = None);
    sync(hwnd);
}

/// WM_MOUSEMOVE at client (x, y). Returns true if the pointer is over the tab: don't forward it.
/// While a mouse button is held (a drag on the Mac) the bar neither appears nor captures input.
pub fn on_mouse_move(hwnd: HWND, x: i32, y: i32, buttons_down: bool) -> bool {
    if buttons_down {
        return false;
    }
    let t = tab(hwnd);
    let (cw, sc) = (client_w(hwnd), scale(hwnd));
    let hit = with(hwnd, |u| {
        u.bar.pointer(Some((x, y)), cw, t, sc, Instant::now());
        let hit = u.bar.hit((x, y), t);
        u.look.hover = hit.then(|| u.look.part_at(t.w, x - t.x, sc));
        hit
    })
    .unwrap_or(false);
    sync(hwnd);
    hit
}

/// Is client point (x, y) on the visible tab?
pub fn hit(hwnd: HWND, x: i32, y: i32) -> bool {
    let t = tab(hwnd);
    with(hwnd, |u| u.bar.hit((x, y), t)).unwrap_or(false)
}

/// Is the mouse pointer (screen position) on the visible tab?
pub fn cursor_hit(hwnd: HWND) -> bool {
    unsafe {
        let mut p = POINT::default();
        if GetCursorPos(&mut p).is_err() || !ScreenToClient(hwnd, &mut p).as_bool() {
            return false;
        }
        hit(hwnd, p.x, p.y)
    }
}

/// BAR_TIMER: poll the pointer (it may have left the window) and hide when due.
pub fn on_timer(hwnd: HWND) {
    // Pointer in client coordinates, or None if it isn't over this window.
    let p = unsafe {
        let mut sp = POINT::default();
        if GetCursorPos(&mut sp).is_ok() && WindowFromPoint(sp) == hwnd {
            let mut cp = sp;
            ScreenToClient(hwnd, &mut cp).as_bool().then_some((cp.x, cp.y))
        } else {
            None
        }
    };
    let t = tab(hwnd);
    let (cw, sc) = (client_w(hwnd), scale(hwnd));
    with(hwnd, |u| {
        let now = Instant::now();
        u.bar.pointer(p, cw, t, sc, now);
        u.bar.tick(now);
        if !p.is_some_and(|p| u.bar.hit(p, t)) {
            u.look.hover = None;
        }
    });
    sync(hwnd);
}

/// Keep the bar up while the menu is open / let it hide afterwards.
pub fn hold(hwnd: HWND) {
    with(hwnd, |u| {
        u.bar.hold();
        u.menu = true;
    });
    sync(hwnd);
}
pub fn release(hwnd: HWND) {
    with(hwnd, |u| {
        u.bar.release(Instant::now());
        (u.menu, u.look.down) = (false, None);
    });
    sync(hwnd);
}

/// Show it briefly (test hook / keyboard-opened menu).
pub fn reveal(hwnd: HWND) {
    with(hwnd, |u| u.bar.reveal(Instant::now()));
    sync(hwnd);
}

pub fn pinned(hwnd: HWND) -> bool {
    with(hwnd, |u| u.bar.pinned).unwrap_or(false)
}

pub fn set_pinned(hwnd: HWND, pinned: bool) {
    with(hwnd, |u| {
        u.bar.pinned = pinned;
        if !pinned {
            u.bar.reveal(Instant::now()); // fade away normally instead of vanishing under the pointer
        }
    });
    sync(hwnd);
}

/// Which computer it is for, and whether Glide is connected to it.
pub fn set_label(hwnd: HWND, label: &str, connected: bool) {
    with(hwnd, |u| {
        u.look = Bar { label: label.into(), connected, keys: false, usb: 0, ..std::mem::take(&mut u.look) };
    });
    sync(hwnd);
}

/// This PC's security keys work on the other computer, and how many of its USB devices are there.
pub fn set_marks(hwnd: HWND, keys: bool, usb: usize) {
    with(hwnd, |u| (u.look.keys, u.look.usb) = (keys, usb));
    sync(hwnd);
}

/// This PC's microphone is on for the other computer, and whether a program listens.
pub fn set_microphone(hwnd: HWND, sign: Option<bool>) {
    with(hwnd, |u| (u.bar.kept, u.look.microphone) = (sign.is_some(), sign));
    sync(hwnd);
}

pub fn set_fullscreen(hwnd: HWND, on: bool) {
    with(hwnd, |u| u.look.fullscreen = on);
    sync(hwnd);
}

/// The left button went down on the bar: what is there.
pub fn press(hwnd: HWND, x: i32) -> Part {
    let (t, sc) = (tab(hwnd), scale(hwnd));
    let part = with(hwnd, |u| {
        let part = u.look.part_at(t.w, x - t.x, sc);
        (u.look.hover, u.look.down) = (Some(part), Some(part));
        part
    });
    sync(hwnd);
    part.unwrap_or(Part::Menu)
}

/// It came up again: the button it went down on, if it is still there.
pub fn lift(hwnd: HWND, x: i32, y: i32) -> Option<Part> {
    let (t, sc) = (tab(hwnd), scale(hwnd));
    let part = with(hwnd, |u| {
        let down = u.look.down.take()?;
        (u.bar.hit((x, y), t) && u.look.part_at(t.w, x - t.x, sc) == down).then_some(down)
    });
    sync(hwnd);
    part.flatten()
}

/// Screen point just below the tab's bottom center (menu anchor).
pub fn menu_anchor(hwnd: HWND) -> POINT {
    let t = tab(hwnd);
    let mut p = POINT { x: t.x + t.w / 2, y: t.y + t.h + (6.0 * scale(hwnd)) as i32 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut p);
    }
    p
}

//! The viewer's windows (UI thread): the main one and, with *Show all displays* (docs/PROTOCOL.md §13),
//! one for every other display. `viewer::panes` decides which there are; this opens and closes them and
//! puts them on the monitors. They share a window procedure and everything about the session
//! (`app::UiState`); what is here is each window's own.

use super::{app, connbar as cbar, files, menu, placement, touch, ui_window};
use crate::config::{self, MonitorDesc, Rect};
use crate::hud;
use crate::pace::Pace;
use crate::render_queue::RenderQueue;
use crate::streams;
use crate::view_size;
use crate::viewer::panes::{Pane, Side};
use crate::viewer::pointer::Pointers;
use crate::viewer::session::{RenderCmd, Shared, Source, DRAWING_LIMIT};
use std::cell::RefCell;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) struct View {
    hwnd: HWND,
    pub(super) source: Source,
    tx: Arc<RenderQueue<RenderCmd>>,
    /// Draws the window. None = the main one's, which `app::run` waits for.
    drawing: Option<JoinHandle<()>>,
    /// That has ended.
    drawn: bool,
    /// While full screen: the style and place to go back to.
    pub(super) fullscreen: Option<(isize, WINDOWPLACEMENT)>,
    /// Last normal (not maximized / fullscreen / minimized) outer window rect.
    pub(super) normal_rect: Option<RECT>,
    /// Where the pointer was last sent to, over this picture.
    pub(super) last_move: Option<(f64, f64)>,
    pub(super) touch: Pointers,
    /// Where they last had the mouse, in the window's pixels.
    pub(super) touched: Option<(i32, i32)>,
    pub(super) title: String,
    pub(super) stats_last: Option<hud::Counters>,
    /// What the render thread was last sent: Some(true) = HUD lines, Some(false) = hidden.
    pub(super) hud_sent: Option<bool>,
    /// Holds a new view size back until the window has kept it a moment and no resize drag is on.
    pub(super) view_debounce: view_size::Debounce,
    /// While the processor decodes: how much it is asked to for this window (`app::check_pace`).
    pub(super) pace: Option<Pace>,
}

impl View {
    pub(super) fn is(&self, hwnd: HWND) -> bool {
        self.hwnd == hwnd
    }
}

thread_local! {
    /// The main one first.
    static VIEWS: RefCell<Vec<View>> = const { RefCell::new(Vec::new()) };
    /// Closed, but their threads may still draw. A window goes when its thread has ended: that one may
    /// be waiting for an answer from the window.
    static LEAVING: RefCell<Vec<(HWND, Option<JoinHandle<()>>)>> = const { RefCell::new(Vec::new()) };
}

/// The main window, once, before the others.
pub(super) fn add(hwnd: HWND, source: Source, tx: Arc<RenderQueue<RenderCmd>>) {
    let touch = VIEWS.with(|l| l.borrow().first().map(|v| v.touch.beside())).unwrap_or_default();
    let v = View {
        hwnd,
        source,
        tx,
        drawing: None,
        drawn: false,
        fullscreen: None,
        normal_rect: None,
        last_move: None,
        touch,
        touched: None,
        title: String::new(),
        stats_last: None,
        hud_sent: None,
        view_debounce: view_size::Debounce::default(),
        pace: None,
    };
    VIEWS.with(|l| l.borrow_mut().push(v));
}

/// None = not one of the session's windows. Never call into Windows from `f`: it may come back here.
pub(super) fn with<R>(hwnd: HWND, f: impl FnOnce(&mut View) -> R) -> Option<R> {
    VIEWS.with(|l| l.borrow_mut().iter_mut().find(|v| v.hwnd == hwnd).map(f))
}

pub(super) fn each(f: impl FnMut(&mut View)) {
    VIEWS.with(|l| l.borrow_mut().iter_mut().for_each(f));
}

pub(super) fn all() -> Vec<HWND> {
    VIEWS.with(|l| l.borrow().iter().map(|v| v.hwnd).collect())
}

pub(super) fn is_one(hwnd: HWND) -> bool {
    with(hwnd, |_| ()).is_some()
}

/// The window of the main stream, which the session's messages and timers go to, also while it is closed
/// and others are there.
pub(super) fn main() -> HWND {
    VIEWS.with(|l| l.borrow().first().map(|v| v.hwnd)).unwrap_or_default()
}

/// Those the user has open.
pub(super) fn shown() -> Vec<HWND> {
    all().into_iter().filter(|h| unsafe { IsWindowVisible(*h) }.as_bool()).collect()
}

/// `hwnd`, or while that is closed another of the windows: to own a dialog or come to the front.
pub(super) fn visible(hwnd: HWND) -> HWND {
    let shown = shown();
    if shown.contains(&hwnd) { hwnd } else { shown.first().copied().unwrap_or(hwnd) }
}

pub(super) fn source(hwnd: HWND) -> Option<Source> {
    with(hwnd, |v| v.source.clone())
}

pub(super) fn of(pane: &Pane) -> Option<HWND> {
    VIEWS.with(|l| l.borrow().iter().find(|v| v.source.pane == *pane).map(|v| v.hwnd))
}

pub(super) fn send(hwnd: HWND, c: RenderCmd) {
    if let Some(tx) = queue(hwnd) {
        tx.send(c);
    }
}

pub(super) fn queue(hwnd: HWND) -> Option<Arc<RenderQueue<RenderCmd>>> {
    with(hwnd, |v| v.tx.clone())
}

// ------------------------------------------------------------------ opening and closing

/// There should be other windows than there are, or they show other displays.
pub(super) fn follow(shared: &Arc<Shared>) {
    let (main_open, sides) = shared.panes(|p| (p.main_open(), p.sides()));
    let before = shown();
    let full = before.iter().copied().find(|h| is_fullscreen(*h));
    for s in &sides {
        let pane = Pane::Side(s.clone());
        if of(&pane).is_some() {
            continue;
        }
        if let Err(e) = open(shared, s) {
            crate::viewer_log!("no window for another display: {e}");
            shared.panes(|p| p.close(&pane));
            app::toast("A display’s window couldn’t be opened");
        }
    }
    let main = main();
    if main_open != unsafe { IsWindowVisible(main) }.as_bool() {
        // The next one gets the keyboard, if this one had it.
        let _ = unsafe { ShowWindow(main, if main_open { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        app::check_view(main);
    }
    let gone: Vec<HWND> = VIEWS.with(|l| {
        let l = l.borrow();
        l.iter().filter(|v| matches!(&v.source.pane, Pane::Side(s) if !sides.iter().any(|x| Arc::ptr_eq(x, s)))).map(|v| v.hwnd).collect()
    });
    gone.into_iter().for_each(close);
    app::windows_changed();
    if let Some(of) = full.filter(|_| shown() != before) {
        full_screen(true, visible(of));
    }
}

fn open(shared: &Arc<Shared>, side: &Arc<Side>) -> Result<(), String> {
    let rx = side.receiver().ok_or("its pictures go to another window")?;
    let source = Source { shared: shared.clone(), pane: Pane::Side(side.clone()) };
    let hwnd = app::create_window("Glide", place(&source))?;
    add(hwnd, source.clone(), side.tx.clone());
    app::track_normal_rect(hwnd);
    ui_window::dark_title(hwnd);
    touch::no_circles(hwnd);
    let bar = side.tx.clone();
    cbar::init(hwnd, cbar::pinned(main()), "Glide", Box::new(move |t| {
        bar.send(RenderCmd::Bar(t));
    }));
    app::show_microphone(hwnd);
    if files::enabled() {
        files::accept(hwnd);
    }
    let size = app::client_size(hwnd);
    let raw = hwnd.0 as isize;
    let draw = move || {
        app::render_thread(raw, rx, source, size);
        app::post(raw, app::WM_APP_DRAWN);
    };
    match std::thread::Builder::new().name("glide-render".into()).spawn(draw) {
        Ok(t) => with(hwnd, |v| v.drawing = Some(t)),
        Err(e) => {
            with(hwnd, |v| v.drawn = true);
            close(hwnd);
            return Err(e.to_string());
        }
    };
    menu::refresh_system_menu(hwnd, &app::system_items(hwnd));
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    // Now its size is known, and its stream can start.
    app::check_view(hwnd);
    Ok(())
}

/// A window beside the main one goes, once nothing draws in it any more.
fn close(hwnd: HWND) {
    // A button held in it: its release would never come.
    if unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetCapture() } == hwnd {
        app::release_all();
    }
    // First: it lets go of the keyboard and what is held, as any window that loses it.
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    let Some(v) = VIEWS.with(|l| {
        let mut l = l.borrow_mut();
        let i = l.iter().position(|v| v.hwnd == hwnd)?;
        Some(l.remove(i))
    }) else { return };
    v.tx.send(RenderCmd::Quit);
    LEAVING.with(|l| l.borrow_mut().push((hwnd, v.drawing)));
    if v.drawn {
        app::post(hwnd.0 as isize, app::WM_APP_DRAWN);
    }
}

/// `WM_APP_DRAWN`: nothing draws in the window any more.
pub(super) fn on_drawn(hwnd: HWND) {
    if with(hwnd, |v| v.drawn = true).is_some() {
        return; // it stays, with what it shows
    }
    let left = LEAVING.with(|l| {
        let mut l = l.borrow_mut();
        let i = l.iter().position(|(h, _)| *h == hwnd)?;
        Some(l.remove(i))
    });
    if let Some((hwnd, drawing)) = left {
        destroy(hwnd);
        // It has nothing left to do.
        drop(drawing);
    }
}

fn destroy(hwnd: HWND) {
    super::drop::unregister(hwnd);
    let _ = unsafe { DestroyWindow(hwnd) };
    cbar::gone(hwnd);
    super::uimsg::discard(hwnd);
}

/// The session ends: no window stays on the screen while it does.
pub(super) fn hide_all() {
    for h in shown() {
        let _ = unsafe { ShowWindow(h, SW_HIDE) };
    }
}

/// After the message loop: ends what draws in the windows. `main` draws the main one's. One that hangs in the
/// graphics driver is left behind.
pub(super) fn end(main: JoinHandle<()>) {
    let views = VIEWS.with(|l| l.take());
    let mut threads: Vec<_> = LEAVING.with(|l| l.take());
    for v in views {
        v.tx.send(RenderCmd::Quit);
        if v.source.pane != Pane::Main {
            threads.push((v.hwnd, v.drawing));
        }
    }
    // The windows first: nobody answers for them any more.
    threads.iter().for_each(|t| destroy(t.0));
    let until = Instant::now() + DRAWING_LIMIT;
    let stuck = |t| !crate::util::join_within(t, until.saturating_duration_since(Instant::now()));
    if threads.into_iter().filter_map(|t| t.1).chain([main]).filter_map(|t| stuck(t).then_some(())).count() > 0 {
        crate::viewer_log!("the graphics driver doesn't answer: closing without it");
    }
}

// ------------------------------------------------------------------ where they are

/// This computer's monitors, beginning with the one `hwnd` is on.
fn monitors(hwnd: HWND) -> Vec<MonitorDesc> {
    let here = monitor_of(hwnd);
    let mut all = placement::monitors();
    all.sort_by_key(|m| (Some(&m.key) != here.as_ref(), m.rect.l, m.rect.t));
    all
}

fn monitor_of(hwnd: HWND) -> Option<String> {
    placement::monitor_desc(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }).map(|m| m.key)
}

/// The windows whose displays' places are known, and the monitor for each, so that neighbours stay
/// neighbours.
fn arranged(shared: &Shared, monitors: &[MonitorDesc]) -> Vec<(Pane, streams::Rect, Option<usize>)> {
    let places = shared.panes(|p| p.places());
    let (panes, displays): (Vec<Pane>, Vec<streams::Rect>) = places.into_iter().filter_map(|(p, r)| Some((p, r?))).unzip();
    let there: Vec<streams::Rect> = monitors.iter().map(|m| streams::Rect { x: m.rect.l, y: m.rect.t, w: m.rect.w(), h: m.rect.h() }).collect();
    let on = streams::arrange(&displays, &there);
    panes.into_iter().zip(displays).zip(on).map(|((p, r), m)| (p, r, m)).collect()
}

/// Where a new window opens: on a monitor that has none yet, if there is one.
fn place(source: &Source) -> Rect {
    let monitors = monitors(visible(main()));
    let (display, wanted) = arranged(&source.shared, &monitors).into_iter().find(|a| a.0 == source.pane).map_or(((16, 9), None), |a| ((a.1.w, a.1.h), a.2));
    let taken: Vec<Option<String>> = shown().into_iter().map(monitor_of).collect();
    let count = |i: usize| taken.iter().filter(|k| k.as_ref() == Some(&monitors[i].key)).count();
    let to = wanted.filter(|&i| count(i) == 0).or_else(|| (0..monitors.len()).find(|&i| count(i) == 0)).unwrap_or(0);
    let Some(m) = monitors.get(to) else { return Rect { l: 0, t: 0, r: 1280, b: 720 } };
    config::place_beside(m.work, count(to), display, frame(m))
}

/// What a window's frame adds to its size there.
fn frame(m: &MonitorDesc) -> (i32, i32) {
    use windows::Win32::Graphics::Gdi::MonitorFromPoint;
    let mut rc = RECT::default();
    let (mut dpi, mut y) = (96, 96);
    unsafe {
        let there = MonitorFromPoint(POINT { x: m.rect.l + m.rect.w() / 2, y: m.rect.t + m.rect.h() / 2 }, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(there, MDT_EFFECTIVE_DPI, &mut dpi, &mut y);
        let _ = AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0), dpi);
    }
    (rc.right - rc.left, rc.bottom - rc.top)
}

pub(super) fn is_fullscreen(hwnd: HWND) -> bool {
    with(hwnd, |v| v.fullscreen.is_some()).unwrap_or(false)
}

/// Full screen is for all windows together: each display gets a monitor so that neighbours stay
/// neighbours. Those for which there is none stay windows. `hwnd`: where the user asked for it.
pub(super) fn full_screen(on: bool, hwnd: HWND) {
    let shown = shown();
    if !on {
        // The one in use last: going back to its place, a window comes to the front.
        return all().into_iter().filter(|h| *h != hwnd).chain([hwnd]).for_each(leave);
    }
    if shown.len() < 2 {
        let here = placement::monitor_desc(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) });
        return here.into_iter().for_each(|m| enter(hwnd, m.rect, true));
    }
    let monitors = monitors(hwnd);
    let Some(shared) = source(hwnd).map(|s| s.shared) else { return };
    let arranged = arranged(&shared, &monitors);
    // The one in use last: it ends up in front.
    for h in shown.into_iter().filter(|h| *h != hwnd).chain([hwnd]) {
        let to = source(h).and_then(|s| arranged.iter().find(|a| a.0 == s.pane)?.2);
        match to {
            Some(i) => enter(h, monitors[i].rect, h == hwnd),
            None => leave(h),
        }
    }
}

/// Where the window goes when it comes to another scale. Windows proposes a place that keeps its size for the
/// eye; one in full screen fills the monitor it is on now. Each for itself, also when several are in full screen.
pub(super) fn at_new_scale(hwnd: HWND, proposed: Rect) -> Rect {
    if !is_fullscreen(hwnd) {
        return proposed;
    }
    placement::monitor_desc(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }).map_or(proposed, |m| m.rect)
}

/// Fills a monitor with the window.
fn enter(hwnd: HWND, to: Rect, activate: bool) {
    unsafe {
        if !is_fullscreen(hwnd) {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(hwnd, &mut wp);
            // Never restore into a hidden/minimized state (the window may not be shown yet).
            if wp.showCmd != SW_SHOWMAXIMIZED.0 as u32 {
                wp.showCmd = SW_SHOWNORMAL.0 as u32;
            }
            // Mark fullscreen first: the WM_SIZE below must not be taken as the normal rect.
            with(hwnd, |v| v.fullscreen = Some((style, wp)));
            SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as isize));
        }
        let quiet = if activate { SET_WINDOW_POS_FLAGS(0) } else { SWP_NOACTIVATE };
        let _ = SetWindowPos(hwnd, Some(HWND_TOP), to.l, to.t, to.w(), to.h(), SWP_NOOWNERZORDER | SWP_FRAMECHANGED | quiet);
    }
    cbar::set_fullscreen(hwnd, true);
}

fn leave(hwnd: HWND) {
    let Some((style, mut wp)) = with(hwnd, |v| v.fullscreen.take()).flatten() else { return };
    unsafe {
        // Closed for now: it stays that.
        if !IsWindowVisible(hwnd).as_bool() {
            wp.showCmd = SW_HIDE.0 as u32;
        }
        // The style without what a window has while it is seen or not, which may have changed.
        let seen = GetWindowLongPtrW(hwnd, GWL_STYLE) & WS_VISIBLE.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_VISIBLE.0 as isize) | seen);
        let _ = SetWindowPlacement(hwnd, &wp);
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE);
    }
    cbar::set_fullscreen(hwnd, false);
}

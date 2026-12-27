//! A window that shows Glide's own interface (`crate::ui`): the Win32 side of
//! [`crate::ui::surface::Surface`]. It turns messages into events and copies the pixels that
//! changed to the screen with GDI: no graphics device to start or lose, the same over Remote
//! Desktop and in a virtual machine, and nothing at all happens while nothing changes.
//!
//! [`run`] shows a window like `DialogBoxParamW` did: it returns when the window closes, with its
//! owner disabled meanwhile. What the page wants done is done from the message loop, not while it
//! is drawn, so it may open other windows and dialogs.

use crate::ui::caption::{self, Caption, Part};
use crate::ui::raster::Area;
use crate::ui::surface::{Input, Surface};
use crate::ui::theme::{Contrast, Palette, DARK, LIGHT};
use egui::accesskit::{self, ActionRequest, TreeUpdate};
use egui::{pos2, vec2, Color32, CursorIcon, Event, ImeEvent, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, TouchPhase, Ui};
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::Duration;
use windows::core::{w, Free, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Shows a new window, also if whoever started Glide asked for a hidden one, as `install.ps1` did: Windows then goes
/// by that the first time a program shows a window, whatever the program asks for, and only that one time.
pub(super) fn show_new(h: HWND, how: SHOW_WINDOW_CMD) {
    unsafe {
        let _ = ShowWindow(h, how);
        if !IsWindowVisible(h).as_bool() {
            let _ = ShowWindow(h, how);
        }
    }
}

/// The contents of a window.
pub trait Page {
    /// Whether something was chosen, for [`Page::act`].
    fn draw(&self, ui: &mut Ui) -> bool;
    /// After a frame, outside of drawing: do what was chosen in it.
    fn act(&self, h: HWND);
    /// A message of the page's own (`WM_APP + 16` and up).
    fn message(&self, _h: HWND, _msg: u32) {}
    /// The window exists and is about to be shown.
    fn opened(&self, _h: HWND) {}
    /// The window is going away.
    fn closed(&self, _h: HWND) {}
    /// The window got the keyboard, or lost it.
    fn active(&self, _h: HWND, _on: bool) {}
    /// For a [`Spec::prompt`]: how high it has to be, in points, once it was drawn.
    fn height(&self) -> f32 {
        0.0
    }
    /// For a [`Spec::menu`]: how large it has to be, in points, once it was drawn. The window
    /// follows it.
    fn size(&self) -> (f32, f32) {
        (0.0, 0.0)
    }
}

/// Where a menu opens, in pixels on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// Under this point, which is in its middle.
    Below(POINT),
    /// With a corner at this point: wherever there is room.
    At(POINT),
}

pub struct Spec<'a> {
    pub title: &'a str,
    /// In points, the title bar included.
    pub size: (f32, f32),
    pub min: (f32, f32),
    pub owner: Option<HWND>,
    /// A main window: minimizes to the taskbar.
    pub main: bool,
    pub prompt: Option<Prompt>,
    /// A menu: no title bar, as large as [`Page::size`], and it closes when anything else is
    /// clicked. The owner stays usable.
    pub menu: Option<Anchor>,
}

/// A window with a question: as high as [`Page::height`], never resized.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    /// An answer to what the user just did: comes to the front.
    Now,
    /// It may arrive while the user types elsewhere: never takes the keyboard from another
    /// program, and has a taskbar button that can flash.
    Later,
}

const CLASS: PCWSTR = w!("GlideWindow");
/// There is something for [`Page::act`].
const WM_ACT: u32 = WM_APP + 1;
/// A screen reader's request (`uimsg`).
const WM_ACCESS: u32 = WM_APP + 2;
/// The first message for [`Page::message`].
pub const WM_PAGE: u32 = WM_APP + 16;
const FRAME_TIMER: usize = 1;

struct Host<'a> {
    page: &'a dyn Page,
    surface: RefCell<Surface>,
    events: RefCell<Vec<Event>>,
    caption: RefCell<Caption>,
    min: (f32, f32),
    /// In points: a prompt's size.
    fixed: Cell<Option<(f32, f32)>>,
    menu: Option<Anchor>,
    /// In points: the menu's size the window has now.
    menu_size: Cell<(f32, f32)>,
    text_scale: Cell<f32>,
    cursor: Cell<CursorIcon>,
    tracking: Cell<bool>,
    /// The first half of a character beyond U+FFFF.
    surrogate: Cell<u16>,
    /// The input method's context, taken away while no text is edited.
    ime: Cell<Option<HIMC>>,
    access: OnceCell<RefCell<accesskit_windows::Adapter>>,
    /// A screen reader looked at the window.
    access_wanted: Cell<bool>,
    icons: RefCell<Vec<HICON>>,
    closed: Cell<bool>,
}

/// Show the window until it closes. `Err`: it couldn't be created.
pub fn run(spec: &Spec, page: &dyn Page) -> windows::core::Result<()> {
    unsafe {
        let hinst = HINSTANCE(GetModuleHandleW(None)?.0);
        register(hinst);
        let surface = Surface::new(palette());
        surface.set_motion(motion());
        surface.set_double_click(Duration::from_millis(GetDoubleClickTime() as u64));
        let mut parts = vec![Part::Close];
        if spec.main {
            parts = vec![Part::Minimize, Part::Maximize, Part::Close];
        } else if spec.menu.is_some() {
            parts.clear();
        }
        let host = Host {
            page,
            surface: RefCell::new(surface),
            events: RefCell::new(Vec::new()),
            caption: RefCell::new(Caption { parts, active: true, ..Default::default() }),
            min: spec.min,
            fixed: Cell::new(None),
            menu: spec.menu,
            menu_size: Cell::new((0.0, 0.0)),
            text_scale: Cell::new(text_scale()),
            cursor: Cell::new(CursorIcon::Default),
            tracking: Cell::new(false),
            surrogate: Cell::new(0),
            ime: Cell::new(None),
            access: OnceCell::new(),
            access_wanted: Cell::new(false),
            icons: RefCell::new(Vec::new()),
            closed: Cell::new(false),
        };
        let owner = spec.owner.filter(|h| !h.is_invalid() && IsWindow(Some(*h)).as_bool());
        let mut style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN;
        if spec.main {
            style |= WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
        }
        let mut ex = if spec.prompt.is_some() { WS_EX_APPWINDOW } else { WINDOW_EX_STYLE(0) };
        if spec.menu.is_some() {
            style = WS_POPUP | WS_CLIPCHILDREN;
            ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        }
        let title: Vec<u16> = spec.title.encode_utf16().chain([0]).collect();
        let h = CreateWindowExW(ex, CLASS, PCWSTR(title.as_ptr()), style, CW_USEDEFAULT, CW_USEDEFAULT, 400, 300, owner, None, Some(hinst), None)?;
        SetWindowLongPtrW(h, GWLP_USERDATA, &host as *const Host as isize);
        match spec.menu {
            Some(Anchor::Below(p) | Anchor::At(p)) => {
                // There first, to have that screen's scale.
                let _ = SetWindowPos(h, None, p.x, p.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            None => host.place(h, spec.size, owner),
        }
        host.look(h);
        let dpi = GetDpiForWindow(h).max(96);
        super::prompt::dialog_icons(h, GetSystemMetricsForDpi(SM_CXICON, dpi), GetSystemMetricsForDpi(SM_CXSMICON, dpi), &host.icons);
        page.opened(h);
        // The first picture is ready before the window is on the screen.
        host.frame(h);
        if spec.prompt.is_some() {
            let size = (spec.size.0, page.height());
            host.place(h, size, owner);
            host.fixed.set(Some(size));
            host.frame(h);
        }
        let enable = owner.filter(|o| spec.menu.is_none() && IsWindowEnabled(*o).as_bool());
        if let Some(o) = enable {
            let _ = EnableWindow(o, false);
        }
        show_new(h, SW_SHOW);
        let _ = UpdateWindow(h);
        if spec.prompt != Some(Prompt::Later) {
            let _ = SetForegroundWindow(h);
        }

        let mut m = MSG::default();
        while !host.closed.get() {
            match GetMessageW(&mut m, None, 0, 0).0 {
                0 => {
                    // The whole thread ends: whoever runs the outer loop must see it too.
                    PostQuitMessage(m.wParam.0 as i32);
                    break;
                }
                -1 => break,
                _ => {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
        if !host.closed.get() {
            let _ = DestroyWindow(h);
        }
        for i in host.icons.borrow_mut().drain(..) {
            let _ = DestroyIcon(i);
        }
        Ok(())
    }
}

/// Close the window: [`run`] returns.
pub fn close(h: HWND) {
    unsafe {
        // First the owner: an enabled window comes to the front, not another program's.
        if let Ok(o) = GetWindow(h, GW_OWNER) {
            let _ = EnableWindow(o, true);
        }
        let _ = DestroyWindow(h);
    }
}

/// Draw the window again soon: what the page shows changed.
pub fn changed(h: HWND) {
    unsafe {
        let _ = RedrawWindow(Some(h), None, None, RDW_INTERNALPAINT);
    }
}

fn register(hinst: HINSTANCE) {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| unsafe {
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
    });
}

unsafe extern "system" fn window_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *const Host;
    // SAFETY: set in `run`, whose stack holds the host until the window is gone (WM_NCDESTROY
    // clears it).
    match p.as_ref() {
        Some(host) => host.message(h, msg, wp, lp).unwrap_or_else(|| DefWindowProcW(h, msg, wp, lp)),
        None => DefWindowProcW(h, msg, wp, lp),
    }
}

impl Host<'_> {
    /// Pixels per point.
    fn scale(&self, h: HWND) -> f32 {
        unsafe { GetDpiForWindow(h).max(96) as f32 / 96.0 * self.text_scale.get() }
    }

    fn message(&self, h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let done = Some(LRESULT(0));
        unsafe {
            match msg {
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    // First: it drops a wish for another frame, and the frame may have one.
                    let dc = BeginPaint(h, &mut ps);
                    self.frame(h);
                    // Only what Windows lost; what changed is there already.
                    self.show(dc, &[area(&ps.rcPaint)]);
                    let _ = EndPaint(h, &ps);
                    done
                }
                WM_PRINTCLIENT => {
                    self.frame(h);
                    let mut rc = RECT::default();
                    let _ = GetClientRect(h, &mut rc);
                    self.show(HDC(wp.0 as *mut c_void), &[area(&rc)]);
                    done
                }
                WM_ERASEBKGND => Some(LRESULT(1)),
                WM_TIMER if wp.0 == FRAME_TIMER => {
                    let _ = KillTimer(Some(h), FRAME_TIMER);
                    changed(h);
                    done
                }
                WM_SIZE => {
                    self.caption.borrow_mut().maximized = wp.0 as u32 == SIZE_MAXIMIZED;
                    if wp.0 as u32 != SIZE_MINIMIZED {
                        // At once: the contents follow the edge while it is dragged.
                        self.frame(h);
                    }
                    done
                }
                WM_GETMINMAXINFO => {
                    let k = self.scale(h);
                    let (x, y) = frame_size(h);
                    // SAFETY: the message's documented parameter, valid while it is handled.
                    let info = &mut *(lp.0 as *mut MINMAXINFO);
                    info.ptMinTrackSize = POINT { x: (self.min.0 * k) as i32 + 2 * x, y: (self.min.1 * k) as i32 + y };
                    if let Some((w, hh)) = self.fixed.get() {
                        info.ptMaxTrackSize = POINT { x: (w * k) as i32 + 2 * x, y: (hh * k) as i32 + y };
                        return done;
                    }
                    #[cfg(test)]
                    {
                        info.ptMaxTrackSize = POINT { x: 8000, y: 8000 };
                    }
                    done
                }
                WM_DPICHANGED => {
                    // SAFETY: the message's documented parameter: the window's new place.
                    let r = *(lp.0 as *const RECT);
                    let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                    changed(h);
                    done
                }
                WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                    self.look(h);
                    changed(h);
                    None
                }
                WM_ACT => {
                    self.page.act(h);
                    changed(h);
                    done
                }
                WM_ACCESS => {
                    if let Some(r) = super::uimsg::take::<ActionRequest>(h, WM_ACCESS) {
                        self.push(h, Event::AccessKitActionRequest(r));
                    }
                    done
                }
                WM_PAGE..=0xBFFF => {
                    self.page.message(h, msg);
                    changed(h);
                    done
                }
                WM_GETOBJECT => self.accessible(h, wp, lp),
                WM_CLOSE => {
                    close(h);
                    done
                }
                WM_NCDESTROY => {
                    self.page.closed(h);
                    super::uimsg::discard(h);
                    SetWindowLongPtrW(h, GWLP_USERDATA, 0);
                    self.closed.set(true);
                    // Wake the loop in `run`, if the window was destroyed from elsewhere.
                    let _ = PostMessageW(None, WM_NULL, WPARAM(0), LPARAM(0));
                    None
                }
                WM_ACTIVATE => {
                    let active = (wp.0 & 0xFFFF) as u32 != WA_INACTIVE;
                    self.caption.borrow_mut().active = active;
                    self.page.active(h, active);
                    if self.menu.is_some() && !active {
                        // Not here: Windows is in the middle of activating something else.
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    changed(h);
                    None
                }
                WM_SETFOCUS | WM_KILLFOCUS => {
                    let on = msg == WM_SETFOCUS;
                    self.push(h, Event::WindowFocused(on));
                    let raise = self.access.get().and_then(|a| a.borrow_mut().update_window_focus_state(on));
                    if let Some(r) = raise {
                        r.raise();
                    }
                    done
                }
                _ => self.frame_message(h, msg, wp, lp).or_else(|| self.input(h, msg, wp, lp)),
            }
        }
    }

    /// The title bar and the edges.
    unsafe fn frame_message(&self, h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.menu.is_some() {
            return None;
        }
        let part = match wp.0 as u32 {
            HTMINBUTTON => Some(Part::Minimize),
            HTMAXBUTTON => Some(Part::Maximize),
            HTCLOSE => Some(Part::Close),
            _ => None,
        };
        match msg {
            WM_NCCALCSIZE if wp.0 != 0 => {
                // SAFETY: with wParam set, the message's documented parameter.
                let r = lp.0 as *mut NCCALCSIZE_PARAMS;
                let top = (*r).rgrc[0].top;
                let result = DefWindowProcW(h, msg, wp, lp);
                // The page has the title bar's place too; a maximized window is larger than the
                // screen by its edges.
                (*r).rgrc[0].top = top + if IsZoomed(h).as_bool() { frame_size(h).1 } else { 0 };
                Some(result)
            }
            WM_NCHITTEST => {
                let edge = DefWindowProcW(h, msg, wp, lp);
                let fixed = self.fixed.get().is_some();
                if edge.0 as u32 != HTCLIENT {
                    return Some(if fixed { LRESULT(HTBORDER as isize) } else { edge });
                }
                let mut p = point(lp);
                let _ = ScreenToClient(h, &mut p);
                let mut rc = RECT::default();
                let _ = GetClientRect(h, &mut rc);
                let k = self.scale(h);
                let at = pos2(p.x as f32 / k, p.y as f32 / k);
                let button = self.caption.borrow().at(at, rc.right as f32 / k);
                let (_, top) = frame_size(h);
                let hit = if p.y < top / 2 + 1 && !fixed && !IsZoomed(h).as_bool() {
                    match p.x {
                        x if x < top * 2 => HTTOPLEFT,
                        x if x >= rc.right - top * 2 => HTTOPRIGHT,
                        _ => HTTOP,
                    }
                } else if let Some(b) = button {
                    match b {
                        Part::Minimize => HTMINBUTTON,
                        Part::Maximize => HTMAXBUTTON,
                        Part::Close => HTCLOSE,
                    }
                } else if at.y < caption::HEIGHT {
                    HTCAPTION
                } else {
                    HTCLIENT
                };
                Some(LRESULT(hit as isize))
            }
            WM_NCMOUSEMOVE | WM_NCMOUSELEAVE => {
                let over = if msg == WM_NCMOUSEMOVE { part } else { None };
                let mut c = self.caption.borrow_mut();
                if GetKeyState(VK_LBUTTON.0 as i32) >= 0 {
                    c.down = None;
                }
                let moved = c.hover != over;
                c.hover = over;
                drop(c);
                if msg == WM_NCMOUSEMOVE {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: h, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                }
                if moved {
                    changed(h);
                }
                None
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if part.is_some() => {
                self.caption.borrow_mut().down = part;
                changed(h);
                Some(LRESULT(0))
            }
            WM_NCLBUTTONUP if part.is_some() => {
                let down = self.caption.borrow_mut().down.take();
                changed(h);
                if down == part {
                    let command = match part {
                        Some(Part::Minimize) => SC_MINIMIZE,
                        Some(Part::Maximize) if IsZoomed(h).as_bool() => SC_RESTORE,
                        Some(Part::Maximize) => SC_MAXIMIZE,
                        _ => SC_CLOSE,
                    };
                    let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(command as usize), LPARAM(0));
                }
                Some(LRESULT(0))
            }
            // Alt on its own would wait for a letter of a menu bar there isn't.
            WM_SYSCOMMAND if wp.0 as u32 & 0xFFF0 == SC_KEYMENU && lp.0 == 0 => Some(LRESULT(0)),
            _ => None,
        }
    }

    unsafe fn input(&self, h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let done = Some(LRESULT(0));
        let k = self.scale(h);
        let here = || pos2(point(lp).x as f32 / k, point(lp).y as f32 / k);
        match msg {
            WM_MOUSEMOVE => {
                if !self.tracking.replace(true) {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                }
                self.push(h, Event::PointerMoved(here()));
                done
            }
            WM_MOUSELEAVE => {
                self.tracking.set(false);
                self.push(h, Event::PointerGone);
                done
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
                let button = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => PointerButton::Primary,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => PointerButton::Secondary,
                    _ => PointerButton::Middle,
                };
                let pressed = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
                if pressed {
                    SetCapture(h);
                } else {
                    let _ = ReleaseCapture();
                }
                let pos = here();
                self.push(h, Event::PointerMoved(pos));
                self.push(h, Event::PointerButton { pos, button, pressed, modifiers: modifiers() });
                done
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let mut lines = 3u32;
                let _ = SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, Some((&mut lines as *mut u32).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
                let turned = (wp.0 >> 16) as u16 as i16 as f32 / WHEEL_DELTA as f32;
                let mut rc = RECT::default();
                let _ = GetClientRect(h, &mut rc);
                // "One screen at a time" is u32::MAX.
                let step = if lines > 100 { rc.bottom as f32 / k * 0.8 } else { lines as f32 * 34.0 };
                let delta = if msg == WM_MOUSEWHEEL { vec2(0.0, turned * step) } else { vec2(-turned * step, 0.0) };
                self.push(h, Event::MouseWheel { unit: MouseWheelUnit::Point, delta, phase: TouchPhase::Move, source: MouseWheelSource::Unknown, modifiers: modifiers() });
                done
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let m = modifiers();
                self.push(h, Event::ModifiersChanged(m));
                let vk = VIRTUAL_KEY(wp.0 as u16);
                let edit = match vk {
                    VK_C | VK_INSERT if m.command && !m.shift => Some(Event::Copy),
                    VK_X if m.command => Some(Event::Cut),
                    VK_DELETE if m.shift => Some(Event::Cut),
                    VK_V if m.command => clipboard(h).map(Event::Paste),
                    VK_INSERT if m.shift => clipboard(h).map(Event::Paste),
                    _ => None,
                };
                if let Some(e) = edit {
                    if pressed {
                        self.push(h, e);
                    }
                    return done;
                }
                if let Some(key) = key(vk) {
                    self.push(h, Event::Key { key, physical_key: None, pressed, repeat: pressed && lp.0 & (1 << 30) != 0, modifiers: m });
                }
                // Alt+F4, Alt+Space and the like are Windows' own.
                if matches!(msg, WM_SYSKEYDOWN | WM_SYSKEYUP) { None } else { done }
            }
            WM_CHAR => {
                let c = wp.0 as u16;
                let text = match c {
                    0xD800..=0xDBFF => {
                        self.surrogate.set(c);
                        return done;
                    }
                    0xDC00..=0xDFFF => String::from_utf16(&[self.surrogate.replace(0), c]).unwrap_or_default(),
                    // Keys, not text.
                    0..=0x1F | 0x7F => return done,
                    _ => char::from_u32(c as u32).map(String::from).unwrap_or_default(),
                };
                if !text.is_empty() {
                    self.push(h, Event::Text(text));
                }
                done
            }
            // Alt and a letter: done with the key. Without this it beeps.
            WM_SYSCHAR if wp.0 != 0x20 => done,
            WM_IME_SETCONTEXT => {
                // The text field shows what is being composed.
                Some(DefWindowProcW(h, msg, wp, LPARAM(lp.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as i32 as isize))))
            }
            WM_IME_STARTCOMPOSITION => done,
            WM_IME_COMPOSITION => {
                let ctx = ImmGetContext(h);
                if lp.0 as u32 & GCS_RESULTSTR.0 != 0 {
                    self.push(h, Event::Ime(ImeEvent::Commit(composed(ctx, GCS_RESULTSTR))));
                }
                if lp.0 as u32 & GCS_COMPSTR.0 != 0 {
                    let text = composed(ctx, GCS_COMPSTR);
                    let at = ImmGetCompositionStringW(ctx, GCS_CURSORPOS, None, 0).max(0) as usize;
                    let units: Vec<u16> = text.encode_utf16().take(at).collect();
                    let at = String::from_utf16_lossy(&units).chars().count();
                    self.push(h, Event::Ime(ImeEvent::Preedit { text, active_range_chars: Some(at..at) }));
                }
                let _ = ImmReleaseContext(h, ctx);
                done
            }
            WM_IME_ENDCOMPOSITION => {
                self.push(h, Event::Ime(ImeEvent::Preedit { text: String::new(), active_range_chars: None }));
                done
            }
            WM_SETCURSOR if lp.0 as u32 & 0xFFFF == HTCLIENT => {
                let id = match self.cursor.get() {
                    CursorIcon::Text => IDC_IBEAM,
                    CursorIcon::PointingHand => IDC_HAND,
                    _ => IDC_ARROW,
                };
                SetCursor(LoadCursorW(None, id).ok());
                Some(LRESULT(1))
            }
            _ => None,
        }
    }

    fn push(&self, h: HWND, e: Event) {
        self.events.borrow_mut().push(e);
        changed(h);
    }

    /// Draw a frame and show what changed.
    fn frame(&self, h: HWND) {
        // Not while a frame is being drawn (a message sent from inside it).
        let Ok(mut surface) = self.surface.try_borrow_mut() else { return };
        #[cfg(test)]
        let start = std::time::Instant::now();
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(h, &mut rc);
        }
        if rc.right <= 0 || rc.bottom <= 0 {
            return;
        }
        if self.access_wanted.replace(false) {
            surface.enable_accessibility();
        }
        let input = Input {
            width: rc.right as usize,
            height: rc.bottom as usize,
            scale: self.scale(h),
            focused: unsafe { GetFocus() } == h,
            events: std::mem::take(&mut *self.events.borrow_mut()),
        };
        let mut chosen = false;
        let out = surface.frame(input, |ui| {
            chosen |= self.page.draw(ui);
            self.caption.borrow().show(ui.ctx());
        });
        drop(surface);
        unsafe {
            if !out.changed.is_empty() {
                let dc = GetDC(Some(h));
                self.show(dc, &out.changed);
                ReleaseDC(Some(h), dc);
            }
            #[cfg(test)]
            tests::FRAMES.with_borrow_mut(|f| {
                let _ = GdiFlush();
                f.push((start.elapsed().as_secs_f64() * 1000.0, out.changed.iter().map(|a| (a.x1 - a.x0) * (a.y1 - a.y0)).sum()));
            });
            if self.cursor.replace(out.cursor) != out.cursor && self.tracking.get() {
                SendMessageW(h, WM_SETCURSOR, Some(WPARAM(h.0 as usize)), Some(LPARAM(HTCLIENT as isize)));
            }
            self.compose_at(h, out.ime, out.ime_cancel);
            if let Some(t) = out.copy {
                set_clipboard(h, &t);
            }
            if out.paste {
                if let Some(t) = clipboard(h) {
                    self.push(h, Event::Paste(t));
                }
            }
            match out.repaint {
                // Moving: the next frame once this one is on the screen.
                Some(d) if d < Duration::from_millis(4) => {
                    dwm().flush();
                    changed(h);
                }
                Some(d) => {
                    SetTimer(Some(h), FRAME_TIMER, d.as_millis() as u32 + 1, None);
                }
                None => {
                    let _ = KillTimer(Some(h), FRAME_TIMER);
                }
            }
            if let Some(t) = out.tree {
                let raise = self.access.get().and_then(|a| a.borrow_mut().update_if_active(|| t));
                if let Some(r) = raise {
                    r.raise();
                }
            }
            if chosen {
                let _ = PostMessageW(Some(h), WM_ACT, WPARAM(0), LPARAM(0));
            }
            if let Some(at) = self.menu {
                let size = self.page.size();
                if self.menu_size.replace(size) != size {
                    self.fit(h, at, size);
                }
            }
        }
    }

    /// Copy `areas` of the picture to the window.
    unsafe fn show(&self, dc: HDC, areas: &[Area]) {
        let Ok(surface) = self.surface.try_borrow() else { return };
        let (width, height) = surface.size();
        let pixels = surface.pixels();
        for a in areas {
            let (x1, y1) = (a.x1.min(width), a.y1.min(height));
            if a.x0 >= x1 || a.y0 >= y1 {
                continue;
            }
            let rows = y1 - a.y0;
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(rows as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: `rows` whole rows from `y0` on are inside `pixels` (`width * height` long).
            SetDIBitsToDevice(dc, a.x0 as i32, a.y0 as i32, (x1 - a.x0) as u32, rows as u32, a.x0 as i32, 0, 0, rows as u32, pixels[a.y0 * width..].as_ptr().cast(), &info, DIB_RGB_COLORS);
        }
    }

    /// Input methods work only while text is edited (letters are shortcuts otherwise), and show
    /// their list at the cursor.
    unsafe fn compose_at(&self, h: HWND, at: Option<egui::Rect>, cancel: bool) {
        let Some(r) = at else {
            if self.ime.get().is_none() {
                self.ime.set(Some(ImmAssociateContext(h, HIMC::default())));
            }
            return;
        };
        if let Some(ctx) = self.ime.take() {
            ImmAssociateContext(h, ctx);
        }
        let ctx = ImmGetContext(h);
        if ctx.is_invalid() {
            return;
        }
        if cancel {
            let _ = ImmNotifyIME(ctx, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
        }
        let k = self.scale(h);
        let px = |p: Pos2| POINT { x: (p.x * k) as i32, y: (p.y * k) as i32 };
        let (a, b) = (px(r.left_top()), px(r.right_bottom()));
        let _ = ImmSetCandidateWindow(ctx, &CANDIDATEFORM { dwIndex: 0, dwStyle: CFS_EXCLUDE, ptCurrentPos: POINT { x: a.x, y: b.y }, rcArea: RECT { left: a.x, top: a.y, right: b.x.max(a.x + 1), bottom: b.y } });
        let _ = ImmReleaseContext(h, ctx);
    }

    /// A screen reader looks at the window.
    unsafe fn accessible(&self, h: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        struct NotYet;
        impl accesskit::ActivationHandler for NotYet {
            fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
                None
            }
        }
        struct Requests(isize);
        impl accesskit::ActionHandler for Requests {
            fn do_action(&mut self, r: ActionRequest) {
                super::uimsg::post(self.0, WM_ACCESS, r);
            }
        }
        let mut first = false;
        let adapter = self.access.get_or_init(|| {
            first = true;
            RefCell::new(accesskit_windows::Adapter::new(accesskit_windows::HWND(h.0), GetFocus() == h, Requests(h.0 as isize)))
        });
        if first {
            self.access_wanted.set(true);
            changed(h);
        }
        // Answering calls back into this window: not with the adapter borrowed.
        let answer = adapter.try_borrow_mut().ok()?.handle_wm_getobject(accesskit_windows::WPARAM(wp.0), accesskit_windows::LPARAM(lp.0), &mut NotYet);
        let result: accesskit_windows::LRESULT = answer?.into();
        Some(LRESULT(result.0))
    }

    /// Follow Windows' colors, text size and animation setting.
    fn look(&self, h: HWND) {
        let p = palette();
        self.text_scale.set(text_scale());
        if let Ok(s) = self.surface.try_borrow_mut() {
            s.set_palette(p);
            s.set_motion(motion());
        }
        dwm().dark(h, p.dark);
    }

    /// Size it for its screen, in the middle of its owner or of the screen the pointer is on.
    unsafe fn place(&self, h: HWND, size: (f32, f32), owner: Option<HWND>) {
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // The notification area's window is never seen, and is nowhere: what it asks belongs on the
        // monitor where its menu was.
        let owner = owner.filter(|o| IsWindowVisible(*o).as_bool());
        let monitor = match owner {
            Some(o) => MonitorFromWindow(o, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY),
        };
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let work = info.rcWork;
        // There first, to have that screen's scale.
        let _ = SetWindowPos(h, None, work.left, work.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        let k = self.scale(h);
        let (x, y) = frame_size(h);
        let w = ((size.0 * k) as i32 + 2 * x).min(work.right - work.left);
        let hh = ((size.1 * k) as i32 + y).min(work.bottom - work.top);
        let mut around = work;
        if let Some(o) = owner.filter(|o| !IsIconic(*o).as_bool()) {
            let _ = GetWindowRect(o, &mut around);
        }
        let rect = |r: RECT| crate::config::Rect { l: r.left, t: r.top, r: r.right, b: r.bottom };
        let (left, top) = crate::config::center((w, hh), rect(around), rect(work));
        let _ = SetWindowPos(h, None, left, top, w, hh, SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    }
}

impl Host<'_> {
    /// A menu's place: at its anchor, on the screen as a whole.
    unsafe fn fit(&self, h: HWND, at: Anchor, size: (f32, f32)) {
        let (Anchor::Below(p) | Anchor::At(p)) = at;
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut info);
        let k = self.scale(h);
        // Beside the taskbar from an icon on it; a full-screen window has none in sight.
        let screen = if matches!(at, Anchor::At(_)) { info.rcWork } else { info.rcMonitor };
        let r = menu_place(at, ((size.0 * k).ceil() as i32, (size.1 * k).ceil() as i32), screen);
        let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Where a menu of `size` goes on `screen`.
fn menu_place(at: Anchor, size: (i32, i32), screen: RECT) -> RECT {
    let (w, h) = (size.0.min(screen.right - screen.left), size.1.min(screen.bottom - screen.top));
    let (left, top) = match at {
        Anchor::Below(p) => (p.x - w / 2, p.y),
        // To the right and down, as long as there is room.
        Anchor::At(p) => (if p.x + w > screen.right { p.x - w } else { p.x }, if p.y + h > screen.bottom { p.y - h } else { p.y }),
    };
    let left = left.min(screen.right - w).max(screen.left);
    let top = top.min(screen.bottom - h).max(screen.top);
    RECT { left, top, right: left + w, bottom: top + h }
}

/// Windows 11 gives a menu round corners and continues around them the edge the menu draws. Nothing
/// changes where Windows can't.
pub fn round_edge(h: HWND) {
    const DWMWA_BORDER_COLOR: u32 = 34;
    let c = crate::ui::menu::edge(&palette());
    dwm().round(h);
    dwm().number(h, DWMWA_BORDER_COLOR, u32::from_le_bytes([c.r(), c.g(), c.b(), 0]));
}

/// A window whose contents are dark whatever Windows' colors are (a session): its title bar too,
/// in the brand's color where Windows can (11). Not with a contrast theme.
pub fn dark_title(h: HWND) {
    if !palette().contrast {
        dwm().dark(h, true);
        dwm().title(h, DARK.bg, DARK.text);
    }
}

/// The width of the side edges and the height of the lower one, in pixels.
fn frame_size(h: HWND) -> (i32, i32) {
    unsafe {
        let mut r = RECT::default();
        let style = WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32) & !WS_CAPTION | WS_BORDER | WS_THICKFRAME;
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), GetDpiForWindow(h).max(96));
        (r.right, r.bottom)
    }
}

fn area(r: &RECT) -> Area {
    let u = |v: i32| v.max(0) as usize;
    Area { x0: u(r.left), y0: u(r.top), x1: u(r.right), y1: u(r.bottom) }
}

fn point(lp: LPARAM) -> POINT {
    POINT { x: lp.0 as u16 as i16 as i32, y: (lp.0 >> 16) as u16 as i16 as i32 }
}

fn modifiers() -> Modifiers {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let (mut ctrl, mut alt) = (down(VK_CONTROL), down(VK_MENU));
    if ctrl && down(VK_RMENU) {
        // AltGr types characters.
        (ctrl, alt) = (false, false);
    }
    Modifiers { alt, ctrl, shift: down(VK_SHIFT), mac_cmd: false, command: ctrl }
}

fn key(vk: VIRTUAL_KEY) -> Option<Key> {
    Some(match vk {
        VK_DOWN => Key::ArrowDown,
        VK_UP => Key::ArrowUp,
        VK_LEFT => Key::ArrowLeft,
        VK_RIGHT => Key::ArrowRight,
        VK_ESCAPE => Key::Escape,
        VK_TAB => Key::Tab,
        VK_BACK => Key::Backspace,
        VK_RETURN => Key::Enter,
        VK_SPACE => Key::Space,
        VK_INSERT => Key::Insert,
        VK_DELETE => Key::Delete,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_APPS => Key::Menu,
        VIRTUAL_KEY(c @ 0x30..=0x39) | VIRTUAL_KEY(c @ 0x41..=0x5A) => Key::from_name(char::from(c as u8).encode_utf8(&mut [0; 4]))?,
        VIRTUAL_KEY(c @ 0x70..=0x7B) => Key::from_name(&format!("F{}", c - 0x6F))?,
        _ => return None,
    })
}

unsafe fn composed(ctx: HIMC, what: IME_COMPOSITION_STRING) -> String {
    let bytes = ImmGetCompositionStringW(ctx, what, None, 0).max(0) as usize;
    let mut text = vec![0u16; bytes / 2];
    ImmGetCompositionStringW(ctx, what, Some(text.as_mut_ptr().cast()), bytes as u32);
    String::from_utf16_lossy(&text)
}

/// The colors to use: a contrast theme's own, else dark or light as Windows' setting for apps says.
fn palette() -> Palette {
    unsafe {
        let mut hc = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
        let asked = SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some((&mut hc as *mut HIGHCONTRASTW).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        if asked.is_ok() && hc.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0 {
            let c = |i| {
                let v = GetSysColor(i);
                Color32::from_rgb(v as u8, (v >> 8) as u8, (v >> 16) as u8)
            };
            return Palette::contrast(Contrast {
                window: c(COLOR_WINDOW),
                text: c(COLOR_WINDOWTEXT),
                disabled: c(COLOR_GRAYTEXT),
                highlight: c(COLOR_HIGHLIGHT),
                highlight_text: c(COLOR_HIGHLIGHTTEXT),
                link: c(COLOR_HOTLIGHT),
            });
        }
    }
    let light = super::setup::registry_dword(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme"));
    if light == Some(0) { DARK } else { LIGHT }
}

/// Settings → Accessibility → Text size.
fn text_scale() -> f32 {
    #[cfg(test)]
    if let Some(k) = tests::SCALE.get() {
        return k;
    }
    let percent = super::setup::registry_dword(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Accessibility"), w!("TextScaleFactor")).unwrap_or(100);
    percent.clamp(100, 225) as f32 / 100.0
}

/// Settings → Accessibility → Animation effects.
pub(super) fn motion() -> bool {
    #[cfg(test)]
    if tests::SCALE.get().is_some() {
        return true;
    }
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&mut on as *mut BOOL).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

const CF_UNICODETEXT: u32 = 13;

fn clipboard(h: HWND) -> Option<String> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    unsafe {
        OpenClipboard(Some(h)).ok()?;
        let text = GetClipboardData(CF_UNICODETEXT).ok().and_then(|d| {
            let g = HGLOBAL(d.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            // SAFETY: the block stays locked and is `GlobalSize` bytes long.
            let all = std::slice::from_raw_parts(p, GlobalSize(g) / 2);
            let text = String::from_utf16_lossy(&all[..all.iter().position(|&c| c == 0).unwrap_or(all.len())]);
            let _ = GlobalUnlock(g);
            Some(text)
        });
        let _ = CloseClipboard();
        // One line fields: what follows a line break stays out.
        text.map(|t| t.trim_start_matches(['\r', '\n']).lines().next().unwrap_or_default().to_string())
    }
}

fn set_clipboard(h: HWND, text: &str) {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(h)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(mut g) = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) {
            let p = GlobalLock(g) as *mut u16;
            if !p.is_null() {
                // SAFETY: the block is that long.
                std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
                let _ = GlobalUnlock(g);
            }
            // The clipboard owns it from then on.
            if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(g.0))).is_err() {
                g.free();
            }
        }
        let _ = CloseClipboard();
    }
}

type SetAttribute = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
type Flush = unsafe extern "system" fn() -> i32;

/// The two calls Glide needs from the desktop's compositor, from System32 when first used: its
/// library isn't one Windows takes from memory for every program (tests/planted-dlls.ps1).
struct Dwm {
    set: Option<SetAttribute>,
    flush: Option<Flush>,
}

fn dwm() -> &'static Dwm {
    static DWM: OnceLock<Dwm> = OnceLock::new();
    DWM.get_or_init(|| unsafe {
        let Ok(lib) = LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return Dwm { set: None, flush: None } };
        // SAFETY: the documented signatures of these two exports.
        Dwm {
            set: GetProcAddress(lib, windows::core::s!("DwmSetWindowAttribute")).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, SetAttribute>(f)),
            flush: GetProcAddress(lib, windows::core::s!("DwmFlush")).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Flush>(f)),
        }
    })
}

impl Dwm {
    /// Dark edges and shadow.
    fn dark(&self, h: HWND, on: bool) {
        const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
        let on = BOOL::from(on);
        if let Some(f) = self.set {
            unsafe {
                f(h, DWMWA_USE_IMMERSIVE_DARK_MODE, (&on as *const BOOL).cast(), 4);
            }
        }
    }

    /// Round corners and a shadow, on Windows 11.
    fn round(&self, h: HWND) {
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWCP_ROUND: u32 = 2;
        self.number(h, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    }

    /// The colors of a title bar Windows draws, on Windows 11.
    fn title(&self, h: HWND, back: Color32, text: Color32) {
        const DWMWA_CAPTION_COLOR: u32 = 35;
        const DWMWA_TEXT_COLOR: u32 = 36;
        let bgr = |c: Color32| u32::from_le_bytes([c.r(), c.g(), c.b(), 0]);
        self.number(h, DWMWA_CAPTION_COLOR, bgr(back));
        self.number(h, DWMWA_TEXT_COLOR, bgr(text));
    }

    fn number(&self, h: HWND, what: u32, value: u32) {
        // SAFETY: these attributes take four bytes; an unknown one is refused.
        if let Some(f) = self.set {
            unsafe { f(h, what, (&value as *const u32).cast(), 4) };
        }
    }

    /// Wait until the screen shows what was drawn, at the screen's own rate.
    fn flush(&self) {
        let shown = self.flush.is_some_and(|f| unsafe { f() } >= 0);
        if !shown {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

/// Tests that put a window on the screen take turns: another one coming to the front redraws a window
/// that should rest, closes a menu, and makes a guarded question wait again, as it should.
#[cfg(test)]
pub(super) fn screen() -> std::sync::MutexGuard<'static, ()> {
    static SCREEN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SCREEN.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::Row;
    use crate::ui::computers::{Action, Computers, Facts};
    use std::sync::atomic::{AtomicUsize, Ordering};

    thread_local! {
        pub(super) static SCALE: Cell<Option<f32>> = const { Cell::new(None) };
        /// Each frame's time in ms, the copy to the screen included, and how many pixels changed.
        pub(super) static FRAMES: RefCell<Vec<(f64, usize)>> = const { RefCell::new(Vec::new()) };
    }

    /// The computer list with nothing behind it, and a thread that uses the window.
    struct Test<F> {
        view: RefCell<Computers>,
        chosen: RefCell<Vec<Action>>,
        size: Option<(i32, i32)>,
        phases: RefCell<Vec<Vec<(f64, usize)>>>,
        drive: F,
    }

    impl<F: Fn(Driver) + Copy + Send + 'static> Page for Test<F> {
        fn draw(&self, ui: &mut Ui) -> bool {
            let mut chosen = self.chosen.borrow_mut();
            chosen.extend(self.view.borrow_mut().ui(ui));
            CHOSEN.store(chosen.len(), Ordering::SeqCst);
            false
        }
        fn act(&self, _: HWND) {}
        fn message(&self, _: HWND, _: u32) {
            self.phases.borrow_mut().push(FRAMES.take());
        }
        fn opened(&self, h: HWND) {
            if let Some((w, hh)) = self.size {
                unsafe {
                    let _ = SetWindowPos(h, None, 0, 0, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            let (h, drive) = (h.0 as isize, self.drive);
            std::thread::spawn(move || {
                drive(Driver(h));
                Driver(h).post(WM_CLOSE, 0, 0);
            });
        }
    }

    /// How much the open window's list has asked for so far (one window at a time: `screen`).
    static CHOSEN: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Copy)]
    struct Driver(isize);

    impl Driver {
        fn post(self, msg: u32, wp: usize, lp: isize) {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.0 as *mut _)), msg, WPARAM(wp), LPARAM(lp));
            }
        }
        fn rest(self, ms: u64) {
            std::thread::sleep(Duration::from_millis(ms));
        }
        /// Until the list has asked for `n` things.
        fn chosen(self, n: usize) {
            let start = std::time::Instant::now();
            while CHOSEN.load(Ordering::SeqCst) < n && start.elapsed() < Duration::from_secs(20) {
                self.rest(5);
            }
        }
        /// The real pointer goes there too: Windows repeats its place on its own, for example
        /// when a button is released, and a move elsewhere makes the next click a drag.
        fn move_to(self, x: i32, y: i32) -> isize {
            unsafe {
                let mut p = POINT { x, y };
                let _ = ClientToScreen(HWND(self.0 as *mut _), &mut p);
                let _ = SetCursorPos(p.x, p.y);
            }
            Self::at(x, y)
        }
        fn key(self, k: VIRTUAL_KEY) {
            self.post(WM_KEYDOWN, k.0 as usize, 0);
            self.post(WM_KEYUP, k.0 as usize, 0);
        }
        /// How bright the window's bottom left corner is, as it is on the screen.
        fn corner(self) -> u32 {
            unsafe {
                let h = HWND(self.0 as *mut _);
                let mut r = RECT::default();
                let _ = GetClientRect(h, &mut r);
                let dc = GetDC(Some(h));
                let c = GetPixel(dc, 3, r.bottom - 4).0;
                ReleaseDC(Some(h), dc);
                c.to_le_bytes()[..3].iter().map(|v| *v as u32).sum()
            }
        }
        fn at(x: i32, y: i32) -> isize {
            ((y as isize) << 16) | x as isize
        }
    }

    fn rows(n: usize) -> Vec<Row> {
        (0..n)
            .map(|i| Row {
                id: format!("c{i}"),
                name: format!("Mac {i}"),
                address: format!("mac-{i}.example.ts.net"),
                group: String::new(),
                status: "Paired".into(),
                paired: true,
                last_used: "2 hours ago".into(),
                active: i == 0,
                favorite: i == 0,
                supported: true,
                online: Some(true),
                wakes: false,
                system: None,
                twin: None,
            })
            .collect()
    }

    fn open<F: Fn(Driver) + Copy + Send + 'static>(size: Option<(i32, i32)>, n: usize, drive: F) -> Test<F> {
        let mut view = Computers::new(Facts { app: true, pairing_allowed: true, ..Default::default() });
        view.set_rows(rows(n), None);
        CHOSEN.store(0, Ordering::SeqCst);
        let t = Test { view: RefCell::new(view), chosen: RefCell::new(Vec::new()), size, phases: RefCell::new(Vec::new()), drive };
        run(&Spec { title: "Glide test", size: (980.0, 680.0), min: (560.0, 440.0), owner: None, main: true, prompt: None, menu: None }, &t).unwrap();
        t
    }

    #[test]
    fn a_menu_stays_on_the_screen() {
        let screen = RECT { left: 1920, top: 0, right: 3840, bottom: 1040 };
        let at = |x, y| {
            let r = menu_place(Anchor::At(POINT { x, y }), (300, 500), screen);
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        };
        assert_eq!(at(2000, 100), (2000, 100, 300, 500));
        // The icons beside the clock.
        assert_eq!(at(3700, 1060), (3400, 540, 300, 500));
        assert_eq!(at(3700, 1000), (3400, 500, 300, 500));
        let below = |x, h| menu_place(Anchor::Below(POINT { x, y: 40 }), (300, h), screen);
        assert_eq!((below(2880, 500).left, below(2880, 500).top), (2730, 40));
        assert_eq!(below(1930, 500).left, 1920);
        // Higher than the screen: as high as it, and it scrolls.
        assert_eq!((below(2880, 3000).top, below(2880, 3000).bottom), (0, 1040));
    }

    /// Keys, text and the mouse, as Windows sends them, do what they say.
    #[test]
    fn a_window_takes_input() {
        let _screen = screen();
        // Right away, while it is still opening.
        let t = open(None, 5, |d| {
            d.key(VK_DOWN);
            d.key(VK_RETURN);
            d.chosen(1);
            // The third computer, right of its name.
            let at = d.move_to(600, 330);
            d.post(WM_MOUSEMOVE, 0, at);
            for _ in 0..2 {
                d.post(WM_LBUTTONDOWN, 1, at);
                d.post(WM_LBUTTONUP, 0, at);
            }
            d.chosen(2);
        });
        let chosen = t.chosen.take();
        assert_eq!(chosen.first(), Some(&Action::Connect { id: "c1".into(), view_only: false }));
        // Its place depends on the screen's scale: only that a double-click connects something.
        assert!(chosen.len() > 1 && chosen[1..].iter().all(|a| matches!(a, Action::Connect { .. })), "{chosen:?}");
    }

    /// A screen reader's press, with no key or mouse after it: the window itself shows the form it opens, also
    /// while another program is in front and nothing has been drawn for a while.
    #[test]
    fn a_screen_reader_presses_a_button() {
        static SHOWN: AtomicUsize = AtomicUsize::new(0);
        let _screen = screen();
        SHOWN.store(0, Ordering::SeqCst);
        for behind in [false, true] {
            let t = open(None, 5, move |d| {
                d.rest(1000);
                let other = behind.then(|| unsafe {
                    let other = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), w!("In front"), WS_POPUP | WS_VISIBLE, 0, 0, 200, 200, None, None, None, None);
                    other.inspect(|o| _ = SetForegroundWindow(*o))
                });
                d.rest(if behind { 3000 } else { 0 });
                let in_front = unsafe { GetForegroundWindow() } == HWND(d.0 as *mut _);
                let before = d.corner();
                let add = egui::Id::NULL.with(("computers", "add"));
                crate::win::uimsg::post(d.0, WM_ACCESS, ActionRequest { action: accesskit::Action::Click, target_tree: accesskit::TreeId::ROOT, target_node: add.accesskit_id(), data: None });
                // What is behind the form gets darker with it.
                let start = std::time::Instant::now();
                while start.elapsed() < Duration::from_secs(20) {
                    if d.corner() * 10 < before * 8 && !(behind && in_front) {
                        SHOWN.fetch_add(1, Ordering::SeqCst);
                        break;
                    }
                    d.rest(20);
                }
                if let Some(Ok(o)) = other {
                    let _ = unsafe { DestroyWindow(o) };
                }
            });
            assert!(t.view.borrow().adding(), "it was pressed (behind another: {behind})");
            assert_eq!(SHOWN.load(Ordering::SeqCst), behind as usize + 1, "the form is on the screen (behind another: {behind})");
        }
    }

    /// Nothing is drawn while nothing happens.
    #[test]
    fn an_idle_window_rests() {
        let _screen = screen();
        let t = open(None, 5, |d| {
            d.rest(1200);
            d.post(WM_PAGE, 0, 0);
            d.rest(1500);
            d.post(WM_PAGE, 0, 0);
            d.rest(100);
        });
        // The one frame is the message's own.
        assert!(t.phases.borrow()[1].len() <= 1, "{:?}", t.phases.borrow()[1]);
    }

    /// Frame times on this machine, at 150 %: `cargo test --release --lib win::ui_window --
    /// --ignored --nocapture` (docs/design/UI_TOOLKIT.md has the numbers).
    #[test]
    #[ignore]
    fn motion() {
        let _screen = screen();
        SCALE.set(Some(1.5));
        for (name, w, h) in [("980 x 680", 1470, 1020), ("3840 x 2160", 3840, 2160)] {
            let t = open(Some((w, h)), 40, move |d| {
                d.rest(500);
                let phase = |d: Driver| {
                    d.rest(400);
                    d.post(WM_PAGE, 0, 0);
                };
                phase(d);
                for i in 0..400 {
                    d.post(WM_MOUSEMOVE, 0, Driver::at(w * 6 / 10, 340 + (i * 4) % 600));
                    d.rest(8);
                }
                phase(d);
                for i in 0..20 {
                    d.post(WM_MOUSEWHEEL, if i < 10 { (-120i32 as u32 as usize) << 16 & 0xFFFF_0000 } else { 120 << 16 }, 0);
                    d.rest(150);
                }
                phase(d);
                for _ in 0..12 {
                    d.key(VK_F2);
                    d.rest(250);
                    d.key(VK_ESCAPE);
                    d.rest(250);
                }
                phase(d);
                for i in 0..200 {
                    unsafe {
                        let hwnd = HWND(d.0 as *mut _);
                        let mut r = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut r);
                        let by = if i < 100 { -3 } else { 3 };
                        let _ = SetWindowPos(hwnd, None, 0, 0, r.right - r.left + by, r.bottom - r.top + by, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
                    }
                    d.rest(8);
                }
                phase(d);
            });
            for (what, frames) in ["start", "hover", "scroll", "menu key", "resize"].iter().zip(t.phases.take()) {
                let mut ms: Vec<f64> = frames.iter().map(|f| f.0).collect();
                let pixels = frames.iter().map(|f| f.1).max().unwrap_or(0);
                ms.sort_by(f64::total_cmp);
                let p = |q: f64| ms.get(((ms.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0.0);
                println!("{name:12} {what:9} {:4} frames  p50 {:6.2}  p95 {:6.2}  max {:6.2} ms  up to {pixels} px", ms.len(), p(0.5), p(0.95), p(1.0));
            }
        }
    }
}

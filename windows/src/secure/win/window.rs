//! `glide-secure.exe --setup`: the set-up window, on a desktop of its own (docs/design/SECURE_DESKTOP.md, "Consent"). The
//! settings start it with an administrator's rights. What it shows and sends is in `pages`.
//!
//! It is two processes. The first one makes the desktop, starts the second one there and gives the screen back to the
//! user's desktop afterwards, also when the second one has crashed. That one has the window.

use super::io::{security, Access, Conn};
use super::letters::{Font, Letters, Weight};
use super::lib::library;
use super::line::shown_name;
use super::{failed, files, log, scm, start, wide, wts, Result, BROKER, PIPE_C, SYSTEM_SID};
use crate::secure::letters::readable;
use crate::secure::pages::{repeats, Front, Held, Leave, Over, Page, Pages, Part, Tick, Watch};
use crate::secure::pipe_b::SIZE;
use crate::secure::pipe_c::{Closed, FromWindow, ToWindow, VERSION};
use crate::secure::pointer;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DWMWA_TRANSITIONS_FORCEDISABLED;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::Authorization::SE_WINDOW_OBJECT;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, GetExitCodeProcess, GetPriorityClass, SetPriorityClass, SetThreadPriority, WaitForSingleObject, INFINITE, REALTIME_PRIORITY_CLASS, THREAD_PRIORITY, THREAD_PRIORITY_IDLE, THREAD_PRIORITY_TIME_CRITICAL};
use windows::Win32::UI::Accessibility::FILTERKEYS;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_LIMITTEXT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_SPACE};
use windows::Win32::UI::WindowsAndMessaging::*;

library!(User32, "user32.dll", {
    CreateDesktopW: fn(PCWSTR, PCWSTR, *const c_void, DESKTOP_CONTROL_FLAGS, u32, *const SECURITY_ATTRIBUTES) -> HDESK,
    OpenDesktopW: fn(PCWSTR, DESKTOP_CONTROL_FLAGS, BOOL, u32) -> HDESK,
    OpenInputDesktop: fn(DESKTOP_CONTROL_FLAGS, BOOL, DESKTOP_ACCESS_FLAGS) -> HDESK,
    CloseDesktop: fn(HDESK) -> BOOL,
    SwitchDesktop: fn(HDESK) -> BOOL,
    GetThreadDesktop: fn(u32) -> HDESK,
    GetUserObjectInformationW: fn(HANDLE, USER_OBJECT_INFORMATION_INDEX, *mut c_void, u32, *mut u32) -> BOOL,
    RegisterClassW: fn(*const WNDCLASSW) -> u16,
    DefWindowProcW: fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    CallWindowProcW: fn(isize, HWND, u32, WPARAM, LPARAM) -> LRESULT,
    CreateWindowExW: fn(WINDOW_EX_STYLE, PCWSTR, PCWSTR, WINDOW_STYLE, i32, i32, i32, i32, HWND, HMENU, HINSTANCE, *const c_void) -> HWND,
    DestroyWindow: fn(HWND) -> BOOL,
    SetWindowPos: fn(HWND, HWND, i32, i32, i32, i32, SET_WINDOW_POS_FLAGS) -> BOOL,
    GetForegroundWindow: fn() -> HWND,
    SetForegroundWindow: fn(HWND) -> BOOL,
    ShowWindow: fn(HWND, SHOW_WINDOW_CMD) -> BOOL,
    SetFocus: fn(HWND) -> HWND,
    GetFocus: fn() -> HWND,
    GetWindowLongPtrW: fn(HWND, WINDOW_LONG_PTR_INDEX) -> isize,
    SetWindowLongPtrW: fn(HWND, WINDOW_LONG_PTR_INDEX, isize) -> isize,
    EnableWindow: fn(HWND, BOOL) -> BOOL,
    GetWindowTextW: fn(HWND, *mut u16, i32) -> i32,
    SendMessageW: fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    PostMessageW: fn(HWND, u32, WPARAM, LPARAM) -> BOOL,
    GetMessageW: fn(*mut MSG, HWND, u32, u32) -> i32,
    TranslateMessage: fn(*const MSG) -> BOOL,
    DispatchMessageW: fn(*const MSG) -> LRESULT,
    IsDialogMessageW: fn(HWND, *const MSG) -> BOOL,
    SetTimer: fn(HWND, usize, u32, *const c_void) -> usize,
    GetSystemMetrics: fn(SYSTEM_METRICS_INDEX) -> i32,
    SystemParametersInfoW: fn(SYSTEM_PARAMETERS_INFO_ACTION, u32, *mut c_void, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS) -> BOOL,
    GetDpiForSystem: fn() -> u32,
    CreateCursor: fn(HINSTANCE, i32, i32, i32, i32, *const c_void, *const c_void) -> HCURSOR,
    SetCursor: fn(HCURSOR) -> HCURSOR,
    BeginPaint: fn(HWND, *mut PAINTSTRUCT) -> HDC,
    EndPaint: fn(HWND, *const PAINTSTRUCT) -> BOOL,
    InvalidateRect: fn(HWND, *const RECT, BOOL) -> BOOL,
    GetDC: fn(HWND) -> HDC,
    ReleaseDC: fn(HWND, HDC) -> i32,
    FillRect: fn(HDC, *const RECT, HBRUSH) -> i32,
    DrawTextW: fn(HDC, *const u16, i32, *mut RECT, DRAW_TEXT_FORMAT) -> i32,
});

library!(Gdi32, "gdi32.dll", {
    CreateSolidBrush: fn(COLORREF) -> HBRUSH,
    SelectObject: fn(HDC, HGDIOBJ) -> HGDIOBJ,
    DeleteObject: fn(HGDIOBJ) -> BOOL,
    SetTextColor: fn(HDC, COLORREF) -> COLORREF,
    SetBkColor: fn(HDC, COLORREF) -> COLORREF,
    SetBkMode: fn(HDC, i32) -> i32,
    CreatePen: fn(PEN_STYLE, i32, COLORREF) -> HPEN,
    RoundRect: fn(HDC, i32, i32, i32, i32, i32, i32) -> BOOL,
    Polyline: fn(HDC, *const POINT, i32) -> BOOL,
});

library!(Dwmapi, "dwmapi.dll", {
    DwmSetWindowAttribute: fn(HWND, u32, *const c_void, u32) -> i32,
});

impl User32 {
    /// How Windows filters keys now, for `repeats`, if somebody has turned that on.
    fn filter(&self) -> Option<[u32; 4]> {
        let mut f = FILTERKEYS { cbSize: size_of::<FILTERKEYS>() as u32, ..Default::default() };
        // SAFETY: the structure has the size that is passed.
        let known = unsafe { (self.SystemParametersInfoW)(SPI_GETFILTERKEYS, f.cbSize, (&raw mut f).cast(), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.as_bool();
        (known && f.dwFlags & FKF_FILTERKEYSON != 0).then_some([f.iWaitMSec, f.iDelayMSec, f.iRepeatMSec, f.iBounceMSec])
    }
}

/// Administrators own the desktop, and only they and SYSTEM get in. In the token of an administrator's ordinary programs
/// that group only forbids.
const ACCESS: &str = "O:BAG:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)";
const ADMINISTRATORS: &str = "S-1-5-32-544";
/// What the programs end with: a computer was allowed; or not; or there is such a window already.
pub const ALLOWED: u8 = 0;
pub const NOT_ALLOWED: u8 = 5;
pub const BUSY: u8 = 6;
/// Nobody was allowed, and this service didn't stop. It doesn't start with Windows any more.
pub const SERVICE_RUNS: u8 = 7;
pub const BROKER_RUNS: u8 = 8;
/// Windows' own prompt for an administrator has just closed when this starts, and the screen can still be there.
const SWITCH: Duration = Duration::from_secs(10);
/// The services may have been started just now.
const CONNECT: Duration = Duration::from_secs(15);
/// One that hangs takes the connection and says nothing.
const READY: Duration = Duration::from_secs(20);
const PATIENCE: Duration = Duration::from_secs(2);
/// How often the window asks what was on the screen, in ms.
const ASK: u32 = 100;
/// How often the thread for that looks.
const LOOK: Duration = Duration::from_millis(10);
/// When nothing more can come, the window closes by itself after so long: nobody can use the PC from away meanwhile.
const LINGER: Duration = Duration::from_secs(300);
/// And after so long when the user's desktop is there again: then nobody can read any more why it is over. Not while Windows'
/// own one is there: the person can come back from it.
const UNREAD: Duration = Duration::from_secs(3);

// ---- the desktop ----

/// Only this program's desktop: not one that somebody else made with that name, and never the user's.
fn check(user: User32, d: HDESK) -> Result<String> {
    let (owner, allowed) = security(HANDLE(d.0), SE_WINDOW_OBJECT)?;
    let right = |s: &String| s == SYSTEM_SID || s == ADMINISTRATORS;
    if owner != ADMINISTRATORS || allowed.is_empty() || !allowed.iter().all(right) {
        return Err(format!("the desktop belongs to {owner}, and {} can open it", allowed.join(", ")));
    }
    name(user, d).ok_or_else(|| failed("the desktop's name"))
}

fn name(user: User32, d: HDESK) -> Option<String> {
    let (mut name, mut n) = ([0u16; 64], 0);
    // SAFETY: the buffer has the size that is passed.
    unsafe { (user.GetUserObjectInformationW)(HANDLE(d.0), UOI_NAME, name.as_mut_ptr().cast(), size_of_val(&name) as u32, &mut n) }.ok().ok()?;
    let len = name.iter().position(|c| *c == 0)?;
    Some(String::from_utf16_lossy(&name[..len]))
}

/// Whether this desktop is the one on the screen.
fn on_screen(user: User32, d: HDESK) -> bool {
    let (mut yes, mut n) = (0u32, 0);
    // SAFETY: the buffer has the size that is passed.
    unsafe { (user.GetUserObjectInformationW)(HANDLE(d.0), UOI_IO, (&raw mut yes).cast(), 4, &mut n) }.as_bool() && yes != 0
}

/// The name of the desktop on the screen. None: administrators can't open it, as Windows' own.
fn input(user: User32) -> Option<String> {
    // SAFETY: the desktop is closed after its use.
    unsafe {
        let d = (user.OpenInputDesktop)(DESKTOP_CONTROL_FLAGS(0), false.into(), DESKTOP_READOBJECTS);
        if d.is_invalid() {
            return None;
        }
        let n = name(user, d);
        let _ = (user.CloseDesktop)(d);
        n
    }
}

/// Something is on the screen that is neither this desktop nor Windows' own.
fn elsewhere(user: User32, own_name: &str) -> bool {
    input(user).is_some_and(|n| n != own_name && !n.eq_ignore_ascii_case("Winlogon"))
}

/// Puts the user's desktop on the screen, if this one is there. False: something else is, which nobody can open, or Windows
/// refuses. Then it is worth another try.
fn give_back(user: User32, own: HDESK) -> bool {
    if !on_screen(user, own) {
        return input(user).is_some();
    }
    // SAFETY: the name ends with 0, and the desktop is closed after its use.
    unsafe {
        let d = (user.OpenDesktopW)(w!("Default"), DESKTOP_CONTROL_FLAGS(0), false.into(), DESKTOP_SWITCHDESKTOP.0);
        if d.is_invalid() {
            return false;
        }
        let done = (user.SwitchDesktop)(d).as_bool();
        let _ = (user.CloseDesktop)(d);
        done
    }
}

/// The desktop that the first process makes. Closed when dropped.
struct Desktop {
    user: User32,
    d: HDESK,
}

impl Desktop {
    /// While Windows' own desktop is on the screen, nobody can put another one there. So this waits, for as long as it takes:
    /// if this desktop went before, nobody knows where Windows would go back to.
    fn give_back(self) {
        while !give_back(self.user, self.d) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: this process made it, and nothing here uses it any more.
        let _ = unsafe { (self.user.CloseDesktop)(self.d) };
    }
}

/// The first process.
pub fn run() -> Result<u8> {
    let user = User32::load()?;
    // Another desktop would cover the one of the window that is open, and end what goes on there. And only one of them may
    // turn the services on and off.
    let Some(alone) = files::alone(&files::program()?.with_file_name("set-up.lock"))? else { return Ok(BUSY) };
    // Whoever manages the PC has the last word: then nothing is started. Services that are on can have stopped.
    let allows = wts::policy().allows();
    let off = allows && scm::are_off()?;
    let (allowed, desktop) = match if allows { scm::start_both(off) } else { Ok(()) } {
        Ok(()) => on_own_desktop(user),
        Err(e) => (Err(e), None),
    };
    // Mostly the window has done that. Not if it crashed.
    let back = desktop.as_ref().is_none_or(|d| give_back(user, d.d));
    // Before anything that another program can make last: it can keep the screen for as long as it likes. Also when only one
    // of them could be started. If somebody was allowed before, all stays as it was. The window can have crashed after it
    // had turned them on for good, for somebody who is allowed.
    let runs = if off && !matches!(allowed, Ok(true)) { scm::turn_off_unused(true) } else { Ok(None) };
    drop(alone);
    if let Some(d) = desktop.filter(|_| !back) {
        d.give_back();
    }
    // A service that still runs is named, whatever else went wrong.
    match (runs, allowed) {
        (Ok(Some(name)), allowed) => {
            if let Err(e) = allowed {
                log(BROKER, &format!("Set-up: {e}"));
            }
            Ok(if name == BROKER { BROKER_RUNS } else { SERVICE_RUNS })
        }
        (Ok(None), allowed) => Ok(if allowed? { ALLOWED } else { NOT_ALLOWED }),
        (Err(e), Ok(_)) => Err(e),
        (Err(e), Err(first)) => Err(format!("{first}; {e}")),
    }
}

/// Whether a computer was allowed, and the desktop, which can still be on the screen.
fn on_own_desktop(user: User32) -> (Result<bool>, Option<Desktop>) {
    let made = || {
        let mut n = [0u8; 16];
        getrandom::fill(&mut n).map_err(|e| format!("random numbers: {e}"))?;
        let name = format!("Glide-{:032x}", u128::from_le_bytes(n));
        let access = Access::new(ACCESS)?;
        let wname = wide(&name);
        // SAFETY: name and access list outlive the call.
        let d = unsafe { (user.CreateDesktopW)(PCWSTR(wname.as_ptr()), PCWSTR::null(), std::ptr::null(), DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, &access.attributes()) };
        if d.is_invalid() { Err(failed("a desktop")) } else { Ok((name, Desktop { user, d })) }
    };
    let (name, desktop) = match made() {
        Ok(d) => d,
        Err(e) => return (Err(e), None),
    };
    let ended = check(user, desktop.d).and_then(|_| start::run(None, "--setup-window", &format!(r"winsta0\{name}"), &[])).and_then(|(process, _job)| {
        let mut code = 0;
        // SAFETY: a valid handle and out pointer.
        unsafe {
            WaitForSingleObject(process.0, INFINITE);
            GetExitCodeProcess(process.0, &mut code).map_err(|e| format!("the window: {e}"))?;
        }
        match u8::try_from(code) {
            Ok(ALLOWED) => Ok(true),
            Ok(NOT_ALLOWED) => Ok(false),
            _ => Err(format!("the window ended with {code:#x}")),
        }
    });
    (ended, Some(desktop))
}

// ---- the pipe ----

enum Heard {
    Open(Arc<Conn>),
    Says(Box<ToWindow>),
    Over(Over),
}

/// Runs on a thread of its own. `heard` also wakes the window.
fn talk(heard: impl Fn(Heard)) -> Over {
    let start = Instant::now();
    let c = loop {
        match Conn::open_if_free(PIPE_C, SYSTEM_SID) {
            Ok(Some(c)) => break Arc::new(c),
            // One window at a time.
            Ok(None) => return Over::Closed(Closed::Busy),
            Err(_) if start.elapsed() < CONNECT => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                log(BROKER, &format!("Set-up: {e}"));
                return Over::NoService;
            }
        }
    };
    if c.write(&FromWindow::Hello { version: VERSION }.encode(), PATIENCE).is_err() {
        return Over::NoService;
    }
    heard(Heard::Open(c.clone()));
    let mut buf = [0u8; SIZE];
    while c.read_exact(&mut buf, None).is_ok() {
        match ToWindow::decode(&buf) {
            Ok(ToWindow::Hello { version }) if version != VERSION => return Over::Closed(Closed::Version),
            Ok(m) => heard(Heard::Says(Box::new(m))),
            Err(_) => return Over::Closed(Closed::Version),
        }
    }
    Over::NoService
}

// ---- the window ----

const CONTINUE: u32 = IDOK.0 as u32;
/// Also what Windows sends for Alt+F4.
const CLOSE: u32 = IDCANCEL.0 as u32;
const USE_LOCK: u32 = 10;
const USE_PROMPTS: u32 = 11;
const CODE: u32 = 20;
const TEXT: u32 = 30;
/// Two clicks in a short time come as one of each.
const CLICKED: u32 = BN_CLICKED;
const AGAIN: u32 = BN_DOUBLECLICKED;

/// Colours of its own: any program of the user can change Windows' ones for all others, also to white on white.
/// Behind the card: the colour of the line on the secure screen.
const BACK: COLORREF = COLORREF(0x0050_2A10);
const CARD: COLORREF = COLORREF(0x00FF_FFFF);
const INK: COLORREF = COLORREF(0x002B_1F1A);
const ACCENT: COLORREF = COLORREF(0x00A6_5400);
const PRESSED: COLORREF = COLORREF(0x007D_3C00);
/// Around a box, a button and the field.
const FRAME: COLORREF = COLORREF(0x008C_8078);
const PALE: COLORREF = COLORREF(0x00F0_EBE8);
const OFF: COLORREF = COLORREF(0x0080_746E);

/// What the window's procedure has to know. Windows calls it in the middle of other calls, so it changes nothing.
#[derive(Clone, Copy)]
struct Canvas {
    user: User32,
    gdi: Gdi32,
    back: HBRUSH,
    paper: HBRUSH,
    pointer: HCURSOR,
    card: RECT,
    /// Around the field for the code.
    field: RECT,
    dpi: i32,
}

impl Canvas {
    fn px(&self, n: i32) -> i32 {
        (n * self.dpi / 96).max(1)
    }

    /// A box with round corners.
    unsafe fn shape(&self, dc: HDC, r: RECT, inside: COLORREF, line: COLORREF, width: i32) {
        unsafe {
            let (brush, pen) = ((self.gdi.CreateSolidBrush)(inside), (self.gdi.CreatePen)(PS_INSIDEFRAME, self.px(width), line));
            let old = [(self.gdi.SelectObject)(dc, brush.into()), (self.gdi.SelectObject)(dc, pen.into())];
            let round = self.px(8);
            let _ = (self.gdi.RoundRect)(dc, r.left, r.top, r.right, r.bottom, round, round);
            for (old, new) in old.into_iter().zip([HGDIOBJ::from(brush), pen.into()]) {
                (self.gdi.SelectObject)(dc, old);
                let _ = (self.gdi.DeleteObject)(new);
            }
        }
    }

    /// A button or a box to tick. Windows would draw them with letters and colours that aren't ours.
    unsafe fn button(&self, d: &DRAWITEMSTRUCT) {
        let is = |s: windows::Win32::UI::Controls::ODS_FLAGS| d.itemState.0 & s.0 != 0;
        let (dc, r, px) = (d.hDC, d.rcItem, |n| self.px(n));
        let smaller = |r: RECT, n| RECT { left: r.left + n, top: r.top + n, right: r.right - n, bottom: r.bottom - n };
        let mut text = [0u16; 64];
        unsafe {
            (self.user.FillRect)(dc, &r, self.paper);
            if is(ODS_FOCUS) {
                self.shape(dc, r, CARD, INK, 2);
            }
            let (mut at, color, how);
            if [USE_LOCK, USE_PROMPTS].contains(&d.CtlID) {
                let (left, size) = (r.left + px(ROUND), px(BOX));
                let top = (r.top + r.bottom - size) / 2;
                let square = RECT { left, top, right: left + size, bottom: top + size };
                if (self.user.GetWindowLongPtrW)(d.hwndItem, GWLP_USERDATA) != 0 {
                    self.shape(dc, square, ACCENT, ACCENT, 1);
                    let pen = (self.gdi.CreatePen)(PS_SOLID, px(2), CARD);
                    let old = (self.gdi.SelectObject)(dc, pen.into());
                    let tick = [(4, 9), (8, 13), (14, 5)].map(|(x, y)| POINT { x: left + px(x), y: top + px(y) });
                    let _ = (self.gdi.Polyline)(dc, tick.as_ptr(), 3);
                    (self.gdi.SelectObject)(dc, old);
                    let _ = (self.gdi.DeleteObject)(pen.into());
                } else {
                    self.shape(dc, square, if is(ODS_SELECTED) { PALE } else { CARD }, FRAME, 2);
                }
                (at, color, how) = (RECT { left: square.right + px(BESIDE), ..r }, INK, DT_LEFT);
            } else {
                let main = d.CtlID == CONTINUE;
                let (inside, line, ink) = match (is(ODS_DISABLED), is(ODS_SELECTED)) {
                    (true, _) => (PALE, PALE, OFF),
                    (_, true) if main => (PRESSED, PRESSED, CARD),
                    _ if main => (ACCENT, ACCENT, CARD),
                    (_, true) => (PALE, FRAME, INK),
                    _ => (CARD, FRAME, INK),
                };
                self.shape(dc, smaller(r, px(ROUND)), inside, line, 1);
                (at, color, how) = (r, ink, DT_CENTER);
            }
            let font = HFONT((self.user.SendMessageW)(d.hwndItem, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut c_void);
            let old = (self.gdi.SelectObject)(dc, font.into());
            (self.gdi.SetBkMode)(dc, TRANSPARENT.0 as i32);
            (self.gdi.SetTextColor)(dc, color);
            let n = (self.user.GetWindowTextW)(d.hwndItem, text.as_mut_ptr(), text.len() as i32);
            (self.user.DrawTextW)(dc, text.as_ptr(), n, &mut at, how | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            (self.gdi.SelectObject)(dc, old);
        }
    }
}

/// What it was told, for the loop.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    Command(u32, u32),
    Layout,
}

thread_local! {
    static CANVAS: Cell<Option<Canvas>> = const { Cell::new(None) };
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(vec![]) };
}

thread_local! {
    /// Windows' own procedure for the field.
    static EDIT: Cell<isize> = const { Cell::new(0) };
}

/// The field for the code, without its menu: that has the session's letters, and while it is open nothing here goes on.
unsafe extern "system" fn edit(window: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (Some(c), false) = (CANVAS.get(), m == WM_CONTEXTMENU) else { return LRESULT(0) };
    // SAFETY: Windows gave this procedure for this window, and passes the message.
    unsafe { (c.user.CallWindowProcW)(EDIT.get(), window, m, wp, lp) }
}

unsafe extern "system" fn procedure(window: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(c) = CANVAS.get() else { return LRESULT(0) };
    let push = |e| EVENTS.with_borrow_mut(|v| v.push(e));
    // SAFETY: Windows passes a valid window, and what the message says that it passes.
    unsafe {
        match m {
            WM_COMMAND => {
                let (id, what) = (wp.0 as u32 & 0xFFFF, wp.0 as u32 >> 16);
                if id == CODE && [EN_SETFOCUS, EN_KILLFOCUS].contains(&what) {
                    // The frame around it.
                    let _ = (c.user.InvalidateRect)(window, &c.field, false.into());
                }
                push(Event::Command(id, what));
            }
            // Alt, F10 or Alt+Space, for a menu that isn't there: Windows would wait for its end.
            WM_SYSCOMMAND if [SC_KEYMENU, SC_MOUSEMENU].contains(&(wp.0 as u32 & 0xFFF0)) => {}
            WM_CLOSE => push(Event::Command(CLOSE, 0)),
            WM_PAINT => {
                let mut p = PAINTSTRUCT::default();
                let dc = (c.user.BeginPaint)(window, &mut p);
                (c.user.FillRect)(dc, &p.rcPaint, c.back);
                (c.user.FillRect)(dc, &c.card, c.paper);
                if c.field.right > c.field.left {
                    let focus = (c.user.GetWindowLongPtrW)((c.user.GetFocus)(), GWLP_ID) == CODE as isize;
                    c.shape(dc, c.field, CARD, if focus { INK } else { FRAME }, 2);
                }
                let _ = (c.user.EndPaint)(window, &p);
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT => {
                let dc = HDC(wp.0 as *mut c_void);
                (c.gdi.SetTextColor)(dc, INK);
                (c.gdi.SetBkColor)(dc, CARD);
                return LRESULT(c.paper.0 as isize);
            }
            WM_DRAWITEM => {
                c.button(&*(lp.0 as *const DRAWITEMSTRUCT));
                return LRESULT(1);
            }
            // The controls ask this window first.
            WM_SETCURSOR => {
                (c.user.SetCursor)(c.pointer);
                return LRESULT(1);
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                push(Event::Layout);
                return (c.user.DefWindowProcW)(window, m, wp, lp);
            }
            _ => return (c.user.DefWindowProcW)(window, m, wp, lp),
        }
    }
    LRESULT(0)
}

/// One control, before it is made. The place is inside the card.
struct Item {
    class: PCWSTR,
    text: Vec<u16>,
    style: u32,
    id: u32,
    font: usize,
    at: RECT,
}

/// Size and weight of the letters: title, what matters, everything else, the code.
const FONTS: [(i32, Weight); 4] = [(22, Weight::Strong), (15, Weight::Strong), (15, Weight::Regular), (30, Weight::Strong)];
const TITLE: usize = 0;
const STRONG: usize = 1;
const PLAIN: usize = 2;
const DIGITS: usize = 3;
/// Around a button or a box to tick, for the frame that says that it has the keys.
const ROUND: i32 = 4;
/// The box to tick, and what is between it and its text.
const BOX: i32 = 18;
const BESIDE: i32 = 10;

struct Ui {
    user: User32,
    gdi: Gdi32,
    window: HWND,
    module: HINSTANCE,
    letters: Letters,
    fonts: Vec<Font>,
    controls: Vec<(u32, HWND)>,
    /// The control that has the keys, or had them last.
    keys: Option<HWND>,
    held: Held,
    front: Front,
    /// What the controls were made for.
    drawn: Option<Page>,
    /// Width of the first display and dots per inch, for the name as the line will show it.
    width: i32,
    dpi: u32,
}

impl Ui {
    fn new() -> Result<Ui> {
        let (user, gdi) = (User32::load()?, Gdi32::load()?);
        // SAFETY: all names end with 0, the class outlives the call, and `procedure` has the right form.
        unsafe {
            let module: HINSTANCE = GetModuleHandleW(None).map_err(|e| format!("this program: {e}"))?.into();
            let (size, stays, white) = pointer::arrow((user.GetSystemMetrics)(SM_CXCURSOR));
            let pointer = (user.CreateCursor)(module, 0, 0, size, size, stays.as_ptr().cast(), white.as_ptr().cast());
            if pointer.is_invalid() {
                return Err(failed("a pointer"));
            }
            CANVAS.set(Some(Canvas { user, gdi, back: (gdi.CreateSolidBrush)(BACK), paper: (gdi.CreateSolidBrush)(CARD), pointer, card: RECT::default(), field: RECT::default(), dpi: 96 }));
            let class = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: module, lpszClassName: w!("GlideSetup"), hCursor: pointer, ..Default::default() };
            if (user.RegisterClassW)(&class) == 0 {
                return Err(failed("the window"));
            }
            let window = (user.CreateWindowExW)(WS_EX_CONTROLPARENT, w!("GlideSetup"), w!("Glide"), WS_POPUP | WS_CLIPCHILDREN, 0, 0, 1, 1, HWND::default(), HMENU::default(), module, std::ptr::null());
            if window.is_invalid() {
                return Err(failed("the window"));
            }
            // It goes to the taskbar and back for `keep_keys`. An animation could hold up the thread that looks at the screen.
            let off = BOOL::from(true);
            let done = Dwmapi::load().map(|d| (d.DwmSetWindowAttribute)(window, DWMWA_TRANSITIONS_FORCEDISABLED.0 as u32, (&raw const off).cast(), size_of::<BOOL>() as u32));
            if done != Ok(0) {
                log(BROKER, &format!("Set-up: the window keeps its animations: {done:x?}"));
            }
            Ok(Ui { user, gdi, window, module, letters: Letters::load()?, fonts: vec![], controls: vec![], keys: None, held: Held::new(Instant::now()), front: Front::default(), drawn: None, width: (user.GetSystemMetrics)(SM_CXSCREEN), dpi: (user.GetDpiForSystem)() })
        }
    }

    fn control(&self, id: u32) -> Option<HWND> {
        self.controls.iter().find(|(i, _)| *i == id).map(|(_, h)| *h)
    }

    /// Makes the controls anew, unless only what the person has just done differs.
    fn show(&mut self, page: Page) -> Result<()> {
        let same = self.drawn.as_ref().is_some_and(|d| d.attempt == page.attempt && d.title == page.title && d.notice == page.notice && d.text == page.text && d.choices.is_some() == page.choices.is_some());
        if !same {
            self.lay_out(&page)?;
        }
        for (c, h) in page.choices.iter().flatten().zip([USE_LOCK, USE_PROMPTS].map(|id| self.control(id))) {
            let Some(h) = h else { continue };
            // SAFETY: this thread made the control, and nothing else uses that number of it.
            unsafe {
                if (self.user.SetWindowLongPtrW)(h, GWLP_USERDATA, c.on as isize) != c.on as isize {
                    let _ = (self.user.InvalidateRect)(h, std::ptr::null(), false.into());
                }
            }
        }
        if let (Some(yes), Some(h)) = (page.go_on, self.control(CONTINUE)) {
            // SAFETY: this thread made the control.
            let _ = unsafe { (self.user.EnableWindow)(h, yes.into()) };
        }
        self.drawn = Some(page);
        Ok(())
    }

    fn lay_out(&mut self, page: &Page) -> Result<()> {
        let user = self.user;
        // SAFETY: this thread made window, controls and fonts, and no control uses a font any more when that is deleted.
        unsafe {
            for (_, h) in self.controls.drain(..) {
                let _ = (user.DestroyWindow)(h);
            }
            // What was on its way from the controls before.
            EVENTS.with_borrow_mut(Vec::clear);
            let metric = |m| (user.GetSystemMetrics)(m);
            let (left, top) = (metric(SM_XVIRTUALSCREEN), metric(SM_YVIRTUALSCREEN));
            let (width, height) = (metric(SM_CXSCREEN), metric(SM_CYSCREEN));
            self.width = width;
            // Smaller where it wouldn't fit.
            let mut dpi = self.dpi as i32;
            let (items, field, size) = loop {
                self.fonts = FONTS.iter().map(|(size, weight)| self.letters.font(size * dpi / 96, *weight)).collect::<Result<_>>()?;
                let (items, field, size) = self.items(page, dpi, width);
                if size.cy <= height || dpi < 60 {
                    break (items, field, size);
                }
                dpi = dpi * 9 / 10;
            };
            // On the first display. Its corner is 0,0, and the window begins where the leftmost and topmost one does.
            let (x, y) = ((width - size.cx) / 2 - left, ((height - size.cy) / 2).max(0) - top);
            let mut c = CANVAS.get().expect("set in `new`");
            c.card = RECT { left: x, top: y, right: x + size.cx, bottom: y + size.cy };
            c.field = RECT { left: x + field.left, top: y + field.top, right: x + field.right, bottom: y + field.bottom };
            c.dpi = dpi;
            CANVAS.set(Some(c));
            self.fill().ok().map_err(|e| format!("the window: {e}"))?;
            for i in items {
                let r = i.at;
                let h = (user.CreateWindowExW)(WINDOW_EX_STYLE(0), i.class, PCWSTR(i.text.as_ptr()), WS_CHILD | WS_VISIBLE | WINDOW_STYLE(i.style), x + r.left, y + r.top, r.right - r.left, r.bottom - r.top, self.window, HMENU(i.id as usize as *mut c_void), self.module, std::ptr::null());
                if h.is_invalid() {
                    return Err(failed("a control"));
                }
                (user.SendMessageW)(h, WM_SETFONT, WPARAM(self.fonts[i.font].font.0 as usize), LPARAM(1));
                self.controls.push((i.id, h));
            }
            if let Some(h) = self.control(CODE) {
                // With the space that the other computer shows.
                (user.SendMessageW)(h, EM_LIMITTEXT, WPARAM(7), LPARAM(0));
                EDIT.set((user.SetWindowLongPtrW)(h, GWLP_WNDPROC, edit as *const () as isize));
            }
            let _ = (user.InvalidateRect)(self.window, std::ptr::null(), true.into());
            // Not on *Cancel*: a key that was meant for the Ctrl+Alt+Del screen mustn't end it.
            let first = if page.choices.is_some() { self.control(USE_LOCK) } else if page.close == "Close" { self.control(CLOSE) } else { None };
            self.keys = first;
            (user.SetFocus)(first.unwrap_or(self.window));
        }
        Ok(())
    }

    /// Over all displays, and in front.
    fn fill(&self) -> BOOL {
        // SAFETY: no pointers, and this thread made the window.
        unsafe {
            let metric = |m| (self.user.GetSystemMetrics)(m);
            (self.user.SetWindowPos)(self.window, HWND_TOP, metric(SM_XVIRTUALSCREEN), metric(SM_YVIRTUALSCREEN), metric(SM_CXVIRTUALSCREEN), metric(SM_CYVIRTUALSCREEN), SWP_SHOWWINDOW)
        }
    }

    /// When this window comes back to the screen, Windows can give the keys to no window at all, or to the window itself instead
    /// of the control that had them. Enter would do nothing then, and what is typed wouldn't arrive.
    fn keep_keys(&mut self, take_front: bool) {
        // SAFETY: no pointers but to a valid structure, and this thread made window and control.
        unsafe {
            let front = || (self.user.GetForegroundWindow)() == self.window;
            if take_front && !front() {
                let _ = (self.user.SetForegroundWindow)(self.window);
                if !front() && self.front.may(Instant::now()) {
                    // Windows can refuse it, also when no window has the front, but not to one that comes back from the taskbar.
                    // No input for this, not even a pointer that moves by nothing: Windows doesn't say whose the last input was.
                    // The helper and the ordinary Glide would take it for somebody at the PC, and let a viewer wait for a minute.
                    let _ = (self.user.ShowWindow)(self.window, SW_MINIMIZE);
                    let _ = (self.user.ShowWindow)(self.window, SW_RESTORE);
                    // Windows can put it on the first display alone.
                    let _ = self.fill();
                    let _ = (self.user.SetForegroundWindow)(self.window);
                }
                // Only then: otherwise no key would ever count.
                if front() {
                    self.held.away(Instant::now());
                }
            }
            let now = (self.user.GetFocus)();
            if self.controls.iter().any(|(_, h)| *h == now) {
                self.keys = Some(now);
            } else if let (true, Some(h)) = (now == self.window || now.is_invalid() && front(), self.keys) {
                self.held.away(Instant::now());
                (self.user.SetFocus)(h);
            }
        }
    }

    /// Whether this message is a key that doesn't count, see `Held`.
    fn ignores(&mut self, m: &MSG, on_screen: bool) -> bool {
        if !on_screen {
            self.held.away(Instant::now());
        }
        let key = [VK_SPACE, VK_RETURN].iter().position(|k| m.wParam.0 == k.0 as usize);
        match (m.message, key) {
            (WM_KEYDOWN | WM_KEYUP, Some(key)) => self.held.ignores(key, m.message == WM_KEYDOWN, Instant::now(), repeats(self.user.filter())),
            _ => false,
        }
    }

    /// How high and wide this text is, in lines of at most `width`.
    unsafe fn measure(&self, text: &[u16], font: usize, width: i32) -> SIZE {
        unsafe {
            let dc = (self.user.GetDC)(self.window);
            let old = (self.gdi.SelectObject)(dc, self.fonts[font].font.into());
            let mut r = RECT { left: 0, top: 0, right: width, bottom: 0 };
            (self.user.DrawTextW)(dc, text.as_ptr(), -1, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL);
            (self.gdi.SelectObject)(dc, old);
            (self.user.ReleaseDC)(self.window, dc);
            SIZE { cx: r.right, cy: r.bottom }
        }
    }

    /// The controls from top to bottom, which is also the order of the Tab key, the frame of the field, and the size of the card.
    unsafe fn items(&self, page: &Page, dpi: i32, screen: i32) -> (Vec<Item>, RECT, SIZE) {
        let px = |n: i32| n * dpi / 96;
        let card = px(600).min(screen);
        let (edge, mut y, mut items) = (px(32), px(28), vec![]);
        let inside = card - 2 * edge;
        // SS_NOPREFIX: a name can have an "&" in it. SS_EDITCONTROL: lines break where `measure` breaks them.
        let label = 0x80 | 0x2000;
        let line = unsafe { self.measure(&wide("0"), STRONG, inside) }.cy;
        let words = |text: &str, font, indent: i32, y: &mut i32| {
            let text = wide(text);
            let high = unsafe { self.measure(&text, font, inside - indent) }.cy;
            let at = RECT { left: edge + indent, top: *y, right: card - edge, bottom: *y + high };
            *y = at.bottom;
            Item { class: w!("Static"), text, style: label, id: TEXT, font, at }
        };
        let button = |text: &str, id, font, at| Item { class: w!("Button"), text: wide(text), style: BS_OWNERDRAW as u32 | WS_TABSTOP.0, id, font, at };
        items.push(words(page.title, TITLE, 0, &mut y));
        if let Some(n) = page.notice {
            y += px(12);
            items.push(words(n, STRONG, 0, &mut y));
        }
        for t in &page.text {
            y += px(12);
            match t {
                Part::Own(t) => items.push(words(t, PLAIN, 0, &mut y)),
                Part::Names(what, names) => {
                    items.push(words(what, PLAIN, 0, &mut y));
                    for n in names {
                        y += px(2);
                        items.push(words(&readable(n), STRONG, 0, &mut y));
                    }
                }
                Part::Name(what, name) => {
                    items.push(words(what, PLAIN, 0, &mut y));
                    y += px(2);
                    items.push(words(&readable(name), STRONG, 0, &mut y));
                }
            }
        }
        for (c, id) in page.choices.iter().flatten().zip([USE_LOCK, USE_PROMPTS]) {
            y += px(14);
            let at = RECT { left: edge - px(ROUND), top: y, right: card - edge, bottom: y + line.max(px(BOX)) + 2 * px(ROUND) };
            items.push(button(c.label, id, STRONG, at));
            y = at.bottom;
            items.push(words(c.means, PLAIN, px(BOX + BESIDE), &mut y));
        }
        let mut field = RECT::default();
        if let Some(t) = page.code {
            y += px(20);
            items.push(words(t, STRONG, 0, &mut y));
            y += px(8);
            let high = unsafe { self.measure(&wide("0"), DIGITS, inside) }.cy;
            field = RECT { left: edge, top: y, right: edge + px(190), bottom: y + high + 2 * px(6) };
            let at = RECT { left: field.left + px(8), top: field.top + px(6), right: field.right - px(8), bottom: field.bottom - px(6) };
            items.push(Item { class: w!("Edit"), text: vec![0], style: ES_CENTER as u32 | ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, id: CODE, font: DIGITS, at });
            y = field.bottom;
        }
        y += px(24);
        // *Continue* comes first for the Tab key, and is left of the other one.
        let (right, wide, bottom) = (card - edge + px(ROUND), px(118), y + px(42));
        if page.go_on.is_some() {
            items.push(button("Continue", CONTINUE, STRONG, RECT { left: right - 2 * wide, top: y, right: right - wide, bottom }));
        }
        items.push(button(page.close, CLOSE, STRONG, RECT { left: right - wide, top: y, right, bottom }));
        (items, field, SIZE { cx: card, cy: bottom + px(20) })
    }

    fn typed(&self) -> String {
        let mut b = [0u16; 16];
        // SAFETY: the length goes with the buffer.
        let n = self.control(CODE).map_or(0, |h| unsafe { (self.user.GetWindowTextW)(h, b.as_mut_ptr(), b.len() as i32) });
        String::from_utf16_lossy(&b[..n.clamp(0, 16) as usize])
    }
}

/// The second process, which was started on its own desktop.
pub fn show() -> Result<bool> {
    // Only an administrator's program gets this one, so no other can keep it waiting. If Windows refuses, it takes the next lower
    // one without a word, and `Watch` still notices what somebody does with that.
    // SAFETY: this process.
    let first = unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), REALTIME_PRIORITY_CLASS);
        GetPriorityClass(GetCurrentProcess()) == REALTIME_PRIORITY_CLASS.0
    };
    if first {
        // The window itself has no hurry.
        priority(THREAD_PRIORITY_IDLE);
    } else {
        // Then it has: any busy program would come before it, also while it keeps the thread that looks at the screen waiting.
        log(BROKER, "Set-up: Windows gave the window no real-time priority.");
    }
    let mut ui = Ui::new()?;
    let user = ui.user;
    // SAFETY: no pointers. The thread keeps this desktop.
    let own = unsafe { (user.GetThreadDesktop)(GetCurrentThreadId()) };
    // Before it shows anything.
    let own_name = check(user, own)?;
    let mut pages = Pages::default();
    ui.show(pages.page())?;
    let start = Instant::now();
    let there = loop {
        // SAFETY: no pointers.
        let switched = unsafe { (user.SwitchDesktop)(own) }.as_bool();
        let now = Instant::now();
        if switched && on_screen(user, own) {
            break now;
        }
        if start.elapsed() > SWITCH {
            return Err(failed("the desktop doesn't come to the screen"));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let watch = watch(user, own, there)?;
    // SAFETY: this thread made the window.
    let _ = unsafe { (user.SetForegroundWindow)(ui.window) };
    let (to, from) = channel();
    if wts::policy().allows() {
        listen(user, ui.window, to)?;
    } else {
        pages.stop(Over::Closed(Closed::Policy));
    }
    let result = messages(&mut ui, &mut pages, (own, &own_name, &watch), from);
    // Not now? The process that waits for this one tries again.
    give_back(user, own);
    result.map(|_| pages.allowed())
}

/// Of this thread, within that of the program.
fn priority(p: THREAD_PRIORITY) {
    // SAFETY: this thread.
    if let Err(e) = unsafe { SetThreadPriority(GetCurrentThread(), p) } {
        log(BROKER, &format!("Set-up: priority: {e}"));
    }
}

/// Looks what is on the screen until nobody asks any more, on a thread that does nothing else. `there`: this desktop is on the
/// screen since then.
fn watch(user: User32, own: HDESK, there: Instant) -> Result<Arc<Mutex<Watch>>> {
    let watch = Arc::new(Mutex::new(Watch::new(there)));
    let (w, own) = (Arc::downgrade(&watch), own.0 as usize);
    let run = move || {
        priority(THREAD_PRIORITY_TIME_CRITICAL);
        while let Some(w) = w.upgrade() {
            look(&w, user, HDESK(own as *mut c_void));
            drop(w);
            std::thread::sleep(LOOK);
        }
    };
    std::thread::Builder::new().name("screen".into()).spawn(run).map_err(|e| format!("thread: {e}"))?;
    Ok(watch)
}

/// Whether this desktop is on the screen now, and all that was there since the last `take`.
fn look(watch: &Mutex<Watch>, user: User32, own: HDESK) -> bool {
    // First, so that the looks of both threads stay in order.
    let mut w = watch.lock().unwrap_or_else(PoisonError::into_inner);
    let before = Instant::now();
    let mine = on_screen(user, own);
    w.look(mine, before, Instant::now());
    mine
}

fn listen(user: User32, window: HWND, to: Sender<Heard>) -> Result<()> {
    let window = window.0 as usize;
    let heard = move |h| {
        let _ = to.send(h);
        // SAFETY: no pointers, and a window that is gone may be passed too.
        let _ = unsafe { (user.PostMessageW)(HWND(window as *mut c_void), WM_APP, WPARAM(0), LPARAM(0)) };
    };
    let run = move || {
        let end = talk(&heard);
        heard(Heard::Over(end));
    };
    std::thread::Builder::new().name("service".into()).spawn(run).map(drop).map_err(|e| format!("thread: {e}"))
}

/// Until the person closes the window. With its desktop, what that is called, and what was on the screen.
fn messages(ui: &mut Ui, pages: &mut Pages, (own, own_name, watch): (HDESK, &str, &Mutex<Watch>), from: Receiver<Heard>) -> Result<()> {
    let user = ui.user;
    // SAFETY: this thread made the window.
    if unsafe { (user.SetTimer)(ui.window, 1, ASK, std::ptr::null()) } == 0 {
        return Err(failed("a timer"));
    }
    let start = Instant::now();
    let (mut conn, mut over, mut unread): (Option<Arc<Conn>>, Option<Instant>, Option<Instant>) = (None, None, None);
    loop {
        ui.show(pages.page())?;
        if pages.gone() {
            return Ok(());
        }
        if pages.over() && over.is_none() {
            over = Some(Instant::now());
            if pages.allowed() {
                scm::keep_on()?;
            }
            // Whatever isn't finished is undone.
            if let Some(c) = conn.take() {
                c.close();
            }
            if !pages.allowed() {
                // Not only when somebody has read this page. The process that waits for this one makes sure of it, and says
                // which one doesn't stop. Only that one knows whether they were off before.
                std::thread::spawn(|| scm::turn_off_unused(false).map_err(|e| log(BROKER, &format!("Set-up: {e}"))));
            }
            if pages.covered() {
                // For the reason, and so that nobody goes on with something false.
                // SAFETY: no pointers.
                let _ = unsafe { (user.SwitchDesktop)(own) };
            }
        }
        let left = over.is_some() && !on_screen(user, own) && elsewhere(user, own_name);
        unread = if left { unread.or(Some(Instant::now())) } else { None };
        if over.is_some_and(|t| t.elapsed() > LINGER) || unread.is_some_and(|t| t.elapsed() > UNREAD) {
            return Ok(());
        }
        let mut m = MSG::default();
        // SAFETY: a valid structure, and this thread's own window.
        if unsafe { (user.GetMessageW)(&mut m, HWND::default(), 0, 0) } <= 0 {
            return Err(failed("messages"));
        }
        let (mut say, mut close) = (vec![], false);
        // With every message, and before it counts: a key can come from what somebody has just seen elsewhere.
        let mine = look(watch, user, own);
        let (seen, now) = (watch.lock().unwrap_or_else(PoisonError::into_inner).take(), Instant::now());
        say.extend(pages.seen(seen, now));
        // One that it can open is neither Windows' own nor, a moment later, this one.
        if !pages.over() && !mine && elsewhere(user, own_name) {
            say.extend(pages.leave(Leave::Because(Over::Closed(Closed::Covered)), now));
        }
        // SAFETY: a valid structure, and this thread's own window.
        unsafe {
            // To the front only with the timer: what that takes brings a message too, and would come again at once.
            ui.keep_keys(mine && m.message == WM_TIMER);
            // Esc is the way back from the Ctrl+Alt+Del screen. Pressed twice, it mustn't end set-up.
            let esc = matches!(m.message, WM_KEYDOWN | WM_KEYUP) && m.wParam.0 == VK_ESCAPE.0 as usize;
            if ui.ignores(&m, mine) || esc {
                // Nothing.
            } else if m.message == WM_KEYDOWN && m.wParam.0 == VK_RETURN.0 as usize {
                // Windows would take it for *Continue* on every button. Kept down, it mustn't answer the next page too.
                if m.lParam.0 & (1 << 30) == 0 {
                    let close = ui.control(CLOSE) == Some((user.GetFocus)());
                    EVENTS.with_borrow_mut(|v| v.push(Event::Command(if close { CLOSE } else { CONTINUE }, 0)));
                }
            } else if !(user.IsDialogMessageW)(ui.window, &m).as_bool() {
                let _ = (user.TranslateMessage)(&m);
                (user.DispatchMessageW)(&m);
            }
        }
        for e in EVENTS.with_borrow_mut(std::mem::take) {
            match e {
                Event::Command(CLOSE, CLICKED | AGAIN) => close = true,
                Event::Command(CONTINUE, CLICKED | AGAIN) => say.extend(pages.go_on()),
                Event::Command(USE_LOCK, CLICKED | AGAIN) => pages.tick(Tick::Lock),
                Event::Command(USE_PROMPTS, CLICKED | AGAIN) => pages.tick(Tick::Prompts),
                Event::Command(CODE, EN_CHANGE) => pages.type_code(&ui.typed()),
                // The new field is empty.
                Event::Layout => {
                    ui.drawn = None;
                    pages.type_code("");
                }
                _ => {}
            }
        }
        for h in from.try_iter() {
            match h {
                Heard::Open(c) => conn = Some(c),
                Heard::Says(m) => pages.told(*m, |name| shown_name(name, ui.width, ui.dpi)),
                Heard::Over(why) => pages.stop(why),
            }
        }
        if pages.allowed() && over.is_none() {
            // The page that says so comes first, also if *Cancel* was clicked a moment ago.
            continue;
        }
        if close && pages.over() {
            return Ok(());
        }
        if !pages.over() {
            // An attempt can have failed now.
            say.extend(pages.unwatched(false, Instant::now()));
            if !pages.ready() && start.elapsed() > READY {
                pages.stop(Over::NoService);
            }
            if close {
                say.extend(pages.leave(Leave::Person, Instant::now()));
            }
            pages.waits(Instant::now());
        }
        for m in say {
            // If it can't be sent, the service has hung up, or hangs. What it said before that comes first.
            if conn.as_ref().is_some_and(|c| c.write(&m.encode(), PATIENCE).is_err()) {
                pages.leave(Leave::Because(Over::NoService), Instant::now());
            }
        }
    }
}

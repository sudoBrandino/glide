//! The privacy screen on Windows (docs/PROTOCOL.md §12.4): a black window over all displays that
//! captures leave out, and hooks that drop what this PC's own keyboard and mouse do.
//!
//! What Windows doesn't let a normal program do: its Start menu, notifications and administrator
//! prompts are drawn above every program's windows, and while a program that runs as administrator is
//! in front, the hooks don't see the keyboard and mouse. Ctrl+Alt+Del always works, and is a way out.

use super::inject::FROM_VIEWER;
use super::{desktop, hr, power};
use crate::host::privacy::{in_background, Curtain, Event, LockScreen};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{s, w, Error, BOOL, HRESULT, PCWSTR};
use windows::Win32::Foundation::{COLORREF, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::{GetRawInputData, GetRawInputDeviceInfoW, RegisterRawInputDevices, HRAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RIDEV_INPUTSINK, RIDEV_REMOVE, RIDI_DEVICENAME, RID_HEADER};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetDoubleClickTime, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

/// The text on the black. `touch`: this PC has a touch screen or a pen. `locks`: false where a policy
/// turned locking off.
fn words(touch: bool, locks: bool) -> String {
    let how = if touch { "Press Esc or Ctrl+Alt+Del, or touch the screen," } else { "Press Esc or Ctrl+Alt+Del" };
    let then = if locks { "; you'll need to sign in" } else { "" };
    format!("In use from another computer.\n{how} to take it back{then}.")
}
/// `WM_APP`: the window's thread ends.
const END: u32 = WM_APP;
/// Other programs' windows that want to be on top, too, come above for at most this long.
const RAISE: u32 = 100;
/// How long the hooks can be gone. [`RAISE`] sees to it that there are messages.
const RENEW: Duration = Duration::from_secs(1);
/// The window's thread did nothing for so long: it hangs, and no way out would be noticed. In milliseconds.
const HANGS: u64 = 3000;
/// Locking leads to the same screen a moment before Windows says that it is locked.
const ASKS: Duration = Duration::from_millis(500);
/// Wider than a 4K display on every side.
const MARGIN: i32 = 4096;
const CLASS: PCWSTR = w!("GlidePrivacy");

/// Windows 10 version 2004: older ones show the window to the viewer as well, black.
pub fn possible() -> bool {
    windows_build().is_some_and(|b| b >= 19041)
}

fn windows_build() -> Option<u32> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let (mut text, mut len) = ([0u16; 16], 32u32);
    // SAFETY: the buffer holds the 32 bytes that `len` says.
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"), w!("CurrentBuildNumber"), RRF_RT_REG_SZ, None, Some(text.as_mut_ptr().cast()), Some(&mut len))
    };
    r.ok().ok()?;
    String::from_utf16_lossy(&text).trim_end_matches('\0').parse().ok()
}

/// Whether the black window is there. Windows counts it as a full-screen program.
pub(super) fn is_up() -> bool {
    // SAFETY: only looks for a name.
    unsafe { FindWindowW(CLASS, None) }.is_ok()
}

/// Black while its thread runs.
#[derive(Default)]
pub struct Shade {
    up: Option<Up>,
    /// The thread of a window that should be gone.
    going: Option<JoinHandle<()>>,
    /// Since when the screen of Ctrl+Alt+Del is up.
    asks: Option<Instant>,
}

struct Up {
    hwnd: isize,
    events: mpsc::Receiver<Event>,
    thread: JoinHandle<()>,
}

impl Curtain for Shade {
    fn cover(&mut self) -> Result<(), String> {
        let (ready, answer) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let run = move || show(tx, ready);
        let thread = std::thread::Builder::new().name("glide-shade".into()).spawn(run).map_err(|e| e.to_string())?;
        match answer.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(hwnd)) => {
                self.up = Some(Up { hwnd, events, thread });
                self.asks = None;
                Ok(())
            }
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            // The channel's end is gone, so the thread ends by itself if it ever gets that far. The window
            // may be on the screens already: until the thread has ended, the black isn't gone.
            Err(_) => {
                self.going = Some(thread);
                Err("the black window didn't open".into())
            }
        }
    }

    fn uncover(&mut self) {
        if let Some(u) = self.up.take() {
            // SAFETY: only a message to a window, which is gone already or belongs to that thread.
            let _ = unsafe { PostMessageW(Some(HWND(u.hwnd as _)), END, WPARAM(0), LPARAM(0)) };
            self.going = Some(u.thread);
        }
    }

    /// The window goes at the latest when its thread ends.
    fn gone(&mut self) -> bool {
        if self.going.as_ref().is_some_and(|t| !t.is_finished()) {
            return false;
        }
        self.going = None;
        true
    }

    fn event(&mut self) -> Option<Event> {
        match self.up.as_ref()?.events.try_recv() {
            Ok(e) => Some(e),
            Err(mpsc::TryRecvError::Empty) => {
                // The hooks don't see these keys, and while a program that runs as administrator is in
                // front, no others either.
                // Should Glide ever send Ctrl+Alt+Del for the viewer (docs/design/SECURE_DESKTOP.md, "Later:
                // Send Ctrl+Alt+Del"), whoever sends it has to say so first, and this one screen, from then
                // until it's gone, must not count here: the viewer would end the privacy screen and shut
                // everybody out of it for ten minutes. On a locked PC there is no black, so nothing to do.
                self.asks = desktop::asks_for_windows().then(|| self.asks.unwrap_or_else(Instant::now));
                if self.asks.is_some_and(|t| t.elapsed() >= ASKS) {
                    return Some(Event::TakenBack);
                }
                hangs(tick(), WORKED.load(Ordering::SeqCst)).then(|| Event::Broken("the black window doesn't answer".into()))
            }
            Err(mpsc::TryRecvError::Disconnected) => Some(Event::Broken("the black window is gone".into())),
        }
    }

    fn lock(&mut self, again: u32) {
        in_background(move || power::try_lock(again).map_err(|e| hr(&e)));
    }

    fn locked(&mut self) -> Option<bool> {
        power::locked()
    }

    fn lock_screen(&mut self) -> LockScreen {
        power::lock_screen()
    }
}

impl Drop for Shade {
    fn drop(&mut self) {
        self.uncover();
    }
}

/// What the window's thread knows. Window procedures and hooks run on that thread.
struct Local {
    tell: mpsc::Sender<Event>,
    /// Keys and mouse buttons whose press was dropped, so that the release is, too. A key held since
    /// before must come up for the programs that saw it go down.
    keys: [bool; 256],
    buttons: u32,
    /// The last click: when and where.
    click: Option<(u32, POINT)>,
    /// Said already: that something is wrong, and that somebody takes the PC back. The second one counts
    /// after the first, too.
    told: [bool; 2],
}

thread_local! {
    static LOCAL: RefCell<Option<Local>> = const { RefCell::new(None) };
}

static LOCKS: AtomicBool = AtomicBool::new(true);
static TOUCH: AtomicBool = AtomicBool::new(false);
/// When the window's thread last did something, as [`tick`] says.
static WORKED: AtomicU64 = AtomicU64::new(0);

fn tick() -> u64 {
    // SAFETY: no arguments.
    unsafe { GetTickCount64() }
}

/// The window's thread works. Its hooks say so, too: while there is a lot of input, Windows calls them
/// one after the other and the thread gets no message.
fn works() {
    WORKED.store(tick(), Ordering::SeqCst);
}

fn hangs(now: u64, worked: u64) -> bool {
    now.saturating_sub(worked) >= HANGS
}

/// All displays and [`MARGIN`]. A display that changes its size or place, as Glide's own fitted screen
/// does when a viewer connects, is still under the window before this program hears of it.
fn area() -> RECT {
    // SAFETY: numbers only.
    unsafe {
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        RECT { left: x - MARGIN, top: y - MARGIN, right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN) + MARGIN, bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN) + MARGIN }
    }
}

struct Hook(HHOOK);
impl Drop for Hook {
    fn drop(&mut self) {
        // SAFETY: set by `show` and removed once.
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

/// The hooks that drop what this PC's own keyboard and mouse do.
///
/// # Safety
/// The thread that calls it runs messages as long as they are set.
unsafe fn hooks() -> Result<(Hook, Hook), Error> {
    let module = GetModuleHandleW(None).ok().map(|m| m.into());
    let keyboard = Hook(SetWindowsHookExW(WH_KEYBOARD_LL, Some(key), module, 0)?);
    Ok((keyboard, Hook(SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0)?)))
}

/// Touch and pen don't pass the mouse hook, and Windows lets no other program hold them back: using
/// them is a way out instead. Registered for screens that are plugged in later, too.
struct Touch;

impl Touch {
    /// HID's page for digitizers, and on it a pen tablet, a pen and a touch screen. A touchpad moves the
    /// pointer, so the mouse hook has it.
    const PAGE: u16 = 0x0D;
    const KINDS: [u16; 3] = [0x01, 0x02, 0x04];

    fn register(flags: RAWINPUTDEVICE_FLAGS, to: HWND) -> Result<(), Error> {
        let d = Self::KINDS.map(|k| RAWINPUTDEVICE { usUsagePage: Self::PAGE, usUsage: k, dwFlags: flags, hwndTarget: to });
        // SAFETY: Windows copies the list.
        unsafe { RegisterRawInputDevices(&d, size_of::<RAWINPUTDEVICE>() as u32) }
    }

    fn watch(hwnd: HWND) -> Result<Touch, Error> {
        Self::register(RIDEV_INPUTSINK, hwnd).map(|()| Touch)
    }
}

impl Drop for Touch {
    fn drop(&mut self) {
        let _ = Self::register(RIDEV_REMOVE, HWND::default());
    }
}

/// `WM_INPUT` from hardware. What programs send, such as a viewer's touches, has no device or a virtual one.
unsafe fn from_a_device(lp: LPARAM) -> bool {
    let mut h = RAWINPUTHEADER::default();
    let mut len = size_of::<RAWINPUTHEADER>() as u32;
    let got = GetRawInputData(HRAWINPUT(lp.0 as _), RID_HEADER, Some((&raw mut h).cast()), &mut len, size_of::<RAWINPUTHEADER>() as u32);
    if got != size_of::<RAWINPUTHEADER>() as u32 || h.hDevice.is_invalid() {
        return false;
    }
    let mut name = [0u16; 512];
    let mut len = name.len() as u32;
    let n = GetRawInputDeviceInfoW(Some(h.hDevice), RIDI_DEVICENAME, Some(name.as_mut_ptr().cast()), &mut len);
    // Unknown counts as hardware: the way out must work.
    n == 0 || n == u32::MAX || real(&String::from_utf16_lossy(&name[..(n as usize).min(name.len())]))
}

/// Windows names the devices that programs make up `\\?\VIRTUAL_DIGITIZER…` or `\\?\Microsoft HID RID\…`;
/// those that are there begin with `\\?\HID#`.
fn real(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    !["VIRTUAL_DIGITIZER", "\\MICROSOFT HID RID\\"].iter().any(|n| name.contains(n))
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: made by this thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// The thread: from the window's start to its end.
fn show(tell: mpsc::Sender<Event>, ready: mpsc::Sender<Result<isize, String>>) {
    LOCKS.store(power::lock_allowed(), Ordering::SeqCst);
    // SAFETY: a number only.
    TOUCH.store(unsafe { GetSystemMetrics(SM_DIGITIZER) } != 0, Ordering::SeqCst);
    LOCAL.with(|l| *l.borrow_mut() = Some(Local { tell, keys: [false; 256], buttons: 0, click: None, told: [false; 2] }));
    works();
    // SAFETY: this thread makes the window, uses it and runs its messages; the hooks' procedures
    // are functions of this program that stay as long as it runs.
    unsafe {
        let window = match open() {
            Ok(w) => w,
            Err(e) => return drop(ready.send(Err(hr(&e)))),
        };
        let mut set = match hooks() {
            Ok(h) => h,
            Err(e) => return drop(ready.send(Err(format!("this PC's keyboard and mouse can't be ignored: {}", hr(&e))))),
        };
        let _touch = match Touch::watch(window.0) {
            Ok(t) => t,
            Err(e) => return drop(ready.send(Err(format!("this PC's touch screen can't be watched: {}", hr(&e))))),
        };
        // Only now: until here nothing is seen of it.
        if let Err(e) = SetLayeredWindowAttributes(window.0, COLORREF(0), 255, LWA_ALPHA) {
            return drop(ready.send(Err(hr(&e))));
        }
        let _ = UpdateWindow(window.0);
        works();
        if ready.send(Ok(window.0 .0 as isize)).is_err() {
            return;
        }
        let mut m = MSG::default();
        let mut since = Instant::now();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            works();
            if m.message == END {
                break;
            }
            // Windows removes a hook that once took too long, and tells nobody: Esc would no longer be a
            // way out. The new ones are there before the old ones go. They also come before those of
            // programs that change keys and were started later.
            if since.elapsed() >= RENEW {
                since = Instant::now();
                match hooks() {
                    Ok(h) => drop(std::mem::replace(&mut set, h)),
                    Err(e) => self::tell(Event::Broken(format!("this PC's keyboard and mouse can't be ignored any more: {}", hr(&e)))),
                }
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

/// The black window, not visible yet. Clicks go through it to the desktop: the viewer's do, and this
/// PC's own don't get that far.
///
/// # Safety
/// The thread that calls it runs the window's messages.
unsafe fn open() -> Result<Window, Error> {
    let module = GetModuleHandleW(None)?;
    let c = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module.into(), lpszClassName: CLASS, hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0), ..Default::default() };
    if RegisterClassW(&c) == 0 {
        let e = Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(e);
        }
    }
    let r = area();
    let style = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    let hwnd = CreateWindowExW(style, CLASS, w!("Glide"), WS_POPUP, r.left, r.top, r.right - r.left, r.bottom - r.top, None, None, Some(module.into()), None)?;
    let window = Window(hwnd);
    SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA)?;
    SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)?;
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    if SetTimer(Some(hwnd), 1, RAISE, None) == 0 {
        return Err(Error::from_thread());
    }
    Ok(window)
}

/// Everything is still black, or put right again. Err says what isn't.
///
/// # Safety
/// `hwnd` is this thread's window.
unsafe fn check(hwnd: HWND) -> Result<(), String> {
    let all = area();
    SetWindowPos(hwnd, Some(HWND_TOPMOST), all.left, all.top, all.right - all.left, all.bottom - all.top, SWP_NOACTIVATE | SWP_NOREDRAW).map_err(|e| hr(&e))?;
    let mut now = RECT::default();
    GetWindowRect(hwnd, &mut now).map_err(|e| hr(&e))?;
    if now != all {
        return Err("a display isn't covered".into());
    }
    let mut a = 0;
    GetWindowDisplayAffinity(hwnd, &mut a).map_err(|e| hr(&e))?;
    if a != WDA_EXCLUDEFROMCAPTURE.0 {
        return Err("the viewer would see the black window".into());
    }
    // Another program can hide it or make it see-through, and Windows itself can keep it off the screen.
    let (mut alpha, mut how) = (0, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
    GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut how)).map_err(|e| hr(&e))?;
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || how != LWA_ALPHA || alpha != 255 || cloaked(hwnd) {
        return Err("the black window was hidden".into());
    }
    Ok(())
}

/// Windows doesn't show it, although it counts as visible: on another virtual desktop, for example.
fn cloaked(hwnd: HWND) -> bool {
    type Get = unsafe extern "system" fn(HWND, u32, *mut std::ffi::c_void, u32) -> HRESULT;
    const DWMWA_CLOAKED: u32 = 14;
    static GET: OnceLock<Option<Get>> = OnceLock::new();
    // From System32 when it's needed, as `win::ui_window` does.
    // SAFETY: the documented signature of this export; the library is never unloaded.
    let get = GET.get_or_init(|| unsafe {
        let lib = LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        GetProcAddress(lib, s!("DwmGetWindowAttribute")).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Get>(f))
    });
    let mut v = 0u32;
    // SAFETY: `v` has the 4 bytes that this attribute takes.
    get.is_some_and(|f| unsafe { f(hwnd, DWMWA_CLOAKED, (&raw mut v).cast(), 4) }.is_ok() && v != 0)
}

fn tell(e: Event) {
    LOCAL.with(|l| {
        if let Some(l) = l.borrow_mut().as_mut() {
            if !std::mem::replace(&mut l.told[usize::from(e == Event::TakenBack)], true) {
                let _ = l.tell.send(e);
            }
        }
    });
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER | WM_DISPLAYCHANGE => {
            if let Err(why) = check(hwnd) {
                tell(Event::Broken(why));
            }
            if msg == WM_DISPLAYCHANGE {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut origin = POINT::default();
            let _ = ClientToScreen(hwnd, &mut origin);
            let mut at = (dc, origin);
            let _ = EnumDisplayMonitors(None, None, Some(write_on), LPARAM((&raw mut at) as isize));
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_INPUT => {
            if from_a_device(lp) {
                tell(Event::TakenBack);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        // Another program's request, or Alt+F4: only this one ends it.
        WM_CLOSE => LRESULT(0),
        WM_DESTROY => {
            tell(Event::Broken("the black window was closed".into()));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The text in the middle of one display.
unsafe extern "system" fn write_on(_: HMONITOR, _: HDC, r: *mut RECT, at: LPARAM) -> BOOL {
    let (dc, origin) = *(at.0 as *const (HDC, POINT));
    let (r, dpi) = (*r, GetDpiForSystem() as i32);
    let mut r = RECT { left: r.left - origin.x, top: r.top - origin.y, right: r.right - origin.x, bottom: r.bottom - origin.y };
    let font = CreateFontW(-20 * dpi / 96, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
    let before = SelectObject(dc, font.into());
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0x00A0_A0A0));
    let mut text: Vec<u16> = words(TOUCH.load(Ordering::SeqCst), LOCKS.load(Ordering::SeqCst)).encode_utf16().collect();
    let mut size = r;
    let h = DrawTextW(dc, &mut text, &mut size, DT_CENTER | DT_CALCRECT);
    r.top += (r.bottom - r.top - h) / 2;
    DrawTextW(dc, &mut text, &mut r, DT_CENTER);
    SelectObject(dc, before);
    let _ = DeleteObject(font.into());
    true.into()
}

/// Who pressed something.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    /// This PC's keyboard or mouse.
    Here,
    /// Another program: one that changes keys, the on-screen keyboard, or one that the viewer uses. It
    /// works, but the way out counts from there, too.
    Program,
    /// Also what Windows makes of a touch or a pen that a program sends, for programs that only know a
    /// mouse: [`Touch`] sees this PC's own.
    Viewer,
}

/// The mark on that (`MI_WP_SIGNATURE`); the last byte says more.
const FROM_TOUCH: u32 = 0xFF51_5700;

impl By {
    fn of(injected: bool, extra: usize) -> By {
        match (injected, extra) {
            (true, e) if e as u32 & 0xFFFF_FF00 == FROM_TOUCH => By::Viewer,
            (true, FROM_VIEWER) => By::Viewer,
            (true, _) => By::Program,
            _ => By::Here,
        }
    }
}

/// What to do with something that was pressed.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Pass,
    Drop,
    /// The way out.
    Out,
}

impl Local {
    fn key(&mut self, vk: u32, up: bool, from: By) -> Verdict {
        match from {
            By::Viewer => return Verdict::Pass,
            By::Program => return if vk == u32::from(VK_ESCAPE.0) && !up { Verdict::Out } else { Verdict::Pass },
            By::Here => {}
        }
        let Some(held) = self.keys.get_mut(vk as usize) else { return Verdict::Drop };
        match (up, std::mem::replace(held, !up)) {
            // Pressed before the screen went black.
            (true, false) => Verdict::Pass,
            (false, false) if vk == u32::from(VK_ESCAPE.0) => Verdict::Out,
            _ => Verdict::Drop,
        }
    }

    /// `button`: its bit.
    fn button(&mut self, button: u32, up: bool, time: u32, at: POINT, double: u32, from: By) -> Verdict {
        let not_out = if from == By::Here { Verdict::Drop } else { Verdict::Pass };
        if from == By::Here {
            let held = self.buttons & button != 0;
            self.buttons = if up { self.buttons & !button } else { self.buttons | button };
            if up {
                return if held { Verdict::Drop } else { Verdict::Pass };
            }
        }
        if button != 1 || up || from == By::Viewer {
            return not_out;
        }
        let near = |p: POINT| (p.x - at.x).abs() <= 8 && (p.y - at.y).abs() <= 8;
        if self.click.is_some_and(|(t, p)| time.wrapping_sub(t) <= double && near(p)) {
            self.click = None;
            return Verdict::Out;
        }
        self.click = Some((time, at));
        not_out
    }
}

/// True = Windows forgets it.
fn decide(f: impl FnOnce(&mut Local) -> Verdict) -> bool {
    let v = LOCAL.with(|l| l.try_borrow_mut().ok().and_then(|mut l| l.as_mut().map(f))).unwrap_or(Verdict::Pass);
    if v == Verdict::Out {
        tell(Event::TakenBack);
    }
    v != Verdict::Pass
}

unsafe extern "system" fn key(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    works();
    if code == HC_ACTION as i32 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let from = By::of(k.flags.contains(LLKHF_INJECTED), k.dwExtraInfo);
        if decide(|l| l.key(k.vkCode, k.flags.contains(LLKHF_UP), from)) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    works();
    if code == HC_ACTION as i32 {
        let m = &*(lp.0 as *const MSLLHOOKSTRUCT);
        let extra = 8 << (m.mouseData >> 16 & 3);
        let what = match wp.0 as u32 {
            WM_LBUTTONDOWN => Some((1, false)),
            WM_LBUTTONUP => Some((1, true)),
            WM_RBUTTONDOWN => Some((2, false)),
            WM_RBUTTONUP => Some((2, true)),
            WM_MBUTTONDOWN => Some((4, false)),
            WM_MBUTTONUP => Some((4, true)),
            WM_XBUTTONDOWN => Some((extra, false)),
            WM_XBUTTONUP => Some((extra, true)),
            _ => None,
        };
        let double = GetDoubleClickTime();
        let from = By::of(m.flags & LLMHF_INJECTED != 0, m.dwExtraInfo);
        let moved = if from == By::Here { Verdict::Drop } else { Verdict::Pass };
        if decide(|l| what.map_or(moved, |(b, up)| l.button(b, up, m.time, m.pt, double, from))) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> Local {
        Local { tell: mpsc::channel().0, keys: [false; 256], buttons: 0, click: None, told: [false; 2] }
    }

    #[test]
    fn a_window_that_does_nothing_hangs() {
        assert!(!hangs(10_000, 10_000) && !hangs(12_999, 10_000) && hangs(13_000, 10_000));
        assert!(!hangs(9_999, 10_000), "it worked just now");
    }

    #[test]
    fn taking_it_back_is_heard_after_something_went_wrong() {
        let (tx, rx) = mpsc::channel();
        LOCAL.with(|l| *l.borrow_mut() = Some(Local { tell: tx, ..local() }));
        for e in [Event::Broken("a".into()), Event::Broken("b".into()), Event::TakenBack, Event::TakenBack, Event::Broken("c".into())] {
            tell(e);
        }
        LOCAL.with(|l| *l.borrow_mut() = None);
        assert_eq!(rx.iter().collect::<Vec<_>>(), [Event::Broken("a".into()), Event::TakenBack]);
    }

    #[test]
    fn the_black_says_how_to_get_out() {
        assert_eq!(words(false, true), "In use from another computer.\nPress Esc or Ctrl+Alt+Del to take it back; you'll need to sign in.");
        assert_eq!(words(true, false), "In use from another computer.\nPress Esc or Ctrl+Alt+Del, or touch the screen, to take it back.");
    }

    #[test]
    fn a_touch_that_a_program_makes_isnt_the_way_out() {
        assert!(!real("\\\\?\\VIRTUAL_DIGITIZER\0"));
        assert!(!real("\\\\?\\Microsoft HID RID\\000D_0004\\0\0"), "touch, as Windows 11 has it");
        assert!(!real("\\\\?\\Microsoft HID RID\\000D_0002\\1\0"), "a pen");
        assert!(real("\\\\?\\HID#VID_1234&PID_5678&Col01#7&1#{4d1e55b2-f16f-11cf-88cb-001111000030}"));
    }

    #[test]
    fn only_esc_is_a_way_out() {
        let mut l = local();
        assert_eq!(l.key(65, false, By::Here), Verdict::Drop);
        assert_eq!(l.key(65, true, By::Here), Verdict::Drop);
        assert_eq!(l.key(16, true, By::Here), Verdict::Pass, "held since before");
        assert_eq!(l.key(27, false, By::Here), Verdict::Out);
        assert_eq!(l.key(27, false, By::Here), Verdict::Drop, "it repeats");
        assert_eq!(l.key(27, true, By::Here), Verdict::Drop);
    }

    #[test]
    fn a_double_click_is_the_other() {
        let mut l = local();
        let p = |x, y| POINT { x, y };
        assert_eq!(l.button(2, true, 0, p(0, 0), 500, By::Here), Verdict::Pass, "held since before");
        assert_eq!(l.button(1, false, 1000, p(10, 10), 500, By::Here), Verdict::Drop);
        assert_eq!(l.button(1, true, 1050, p(10, 10), 500, By::Here), Verdict::Drop);
        assert_eq!(l.button(1, false, 1600, p(10, 10), 500, By::Here), Verdict::Drop, "too late");
        assert_eq!(l.button(1, false, 1700, p(90, 10), 500, By::Here), Verdict::Drop, "elsewhere");
        assert_eq!(l.button(1, false, 1900, p(91, 12), 500, By::Here), Verdict::Out);
        assert_eq!(l.button(2, false, 1950, p(91, 12), 500, By::Here), Verdict::Drop);
    }

    #[test]
    fn what_a_program_presses_works_and_can_be_the_way_out() {
        assert!(By::of(true, FROM_VIEWER) == By::Viewer && By::of(true, 0) == By::Program && By::of(false, FROM_VIEWER) == By::Here);
        // The viewer's finger and pen, and this PC's own.
        assert!([0xFF51_5780, 0xFF51_5703].iter().all(|e| By::of(true, *e) == By::Viewer && By::of(false, *e) == By::Here));
        let mut l = local();
        let p = POINT { x: 10, y: 10 };
        for from in [By::Viewer, By::Program] {
            assert_eq!((l.key(65, false, from), l.key(65, true, from)), (Verdict::Pass, Verdict::Pass));
            assert_eq!((l.button(2, false, 0, p, 500, from), l.button(1, false, 0, p, 500, from), l.button(1, true, 0, p, 500, from)), (Verdict::Pass, Verdict::Pass, Verdict::Pass));
            l.click = None;
        }
        // Esc from a program that changes keys, or from the on-screen keyboard.
        assert_eq!(l.key(27, false, By::Program), Verdict::Out);
        assert_eq!(l.key(27, false, By::Viewer), Verdict::Pass);
        for (from, second) in [(By::Program, Verdict::Out), (By::Viewer, Verdict::Pass)] {
            assert_eq!(l.button(1, false, 1000, p, 500, from), Verdict::Pass);
            assert_eq!(l.button(1, false, 1100, p, 500, from), second);
        }
    }
}

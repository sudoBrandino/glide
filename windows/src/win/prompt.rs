//! Questions and messages in Glide's own look: `crate::ui::prompt` in a window (`ui_window`).
//! Pairing codes (docs/PROTOCOL.md §2.4), requests from another computer, confirmations, errors.
//!
//! A request can arrive while the user is typing (into the Mac through this viewer, or in another
//! program), so a stray Return or Space must never allow it ([`Prompt::guarded`]):
//! - the answer that changes nothing has the keyboard;
//! - the other ones are off until the window has been in the foreground for `CONFIRM_ARM_DELAY`,
//!   and again whenever it leaves the foreground: a keystroke can't land on them right after
//!   Alt+Tab or a click brings the window forward;
//! - the window doesn't take the foreground from another program: its taskbar button flashes until
//!   the user switches to it.
//!
//! When a Mac wants to control this PC, no code is shown: the user types the one the Mac shows.
//! Comparing invites clicking "Pair" for whatever code an attacker who raced the real Mac
//! produced; typing makes the user look at the Mac.
//!
//! A window that can't be created is an error for the questions (the caller takes it as a no);
//! what [`say`] has to say is then shown in a message box.
//!
//! Test hooks (session 0 / SSH, nobody to click; `test-hooks` builds only, see
//! `util::test_hook`): `GLIDE_PAIR_CONFIRM=yes|no` answers a guarded question once it can be
//! answered, which then happens by time alone; `GLIDE_PROMPT_DUMP=x.bmp` saves a capture first.

use super::ui_window::{self, Page, Spec, WM_PAGE};
use crate::seckey::confirm::CONFIRM_ARM_DELAY;
pub use crate::ui::prompt::{Answer, Mark, Middle, Prompt};
use crate::ui::prompt::Shown as View;
pub use crate::ui::widgets::Kind;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const TICK_MS: u32 = 100;
const WM_TICK: u32 = WM_PAGE;

/// How a question ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Answered(Answer),
    /// `Ask::cancel` was set: the request went away.
    Cancelled,
    TimedOut,
}

/// What a question does besides waiting for its answer.
#[derive(Default)]
pub struct Ask<'a> {
    /// Closes the window once set.
    pub cancel: Option<&'a AtomicBool>,
    /// An answer other than no runs this, and the window stays ("Open browser again").
    pub stays: Option<Box<dyn Fn() + 'a>>,
    /// Updates the line in the middle while the window is open, e.g. a countdown.
    pub live: Option<Box<dyn Fn() -> String + 'a>>,
    pub timeout: Option<Duration>,
    /// A test's answer (`test-hooks` builds).
    pub hook: Option<Answer>,
}

struct Shown<'a> {
    view: RefCell<View>,
    ask: Ask<'a>,
    chosen: Cell<Option<Answer>>,
    outcome: Cell<Option<Outcome>>,
    start: Instant,
    /// Since when it has been in front.
    front: Cell<Option<Instant>>,
    armed: Cell<bool>,
    looked: Cell<bool>,
    hook: Cell<Option<Answer>>,
}

impl Shown<'_> {
    fn end(&self, h: HWND, o: Outcome) {
        if self.outcome.get().is_none() {
            self.outcome.set(Some(o));
            ui_window::close(h);
        }
    }

    fn arm(&self, on: bool) {
        if self.armed.replace(on) != on {
            self.view.borrow_mut().arm(on);
        }
    }

    fn tick(&self, h: HWND) {
        if self.outcome.get().is_some() {
            return;
        }
        if self.ask.cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return self.end(h, Outcome::Cancelled);
        }
        if self.ask.timeout.is_some_and(|t| self.start.elapsed() >= t) {
            return self.end(h, Outcome::TimedOut);
        }
        // SAFETY: plain query.
        let in_front = unsafe { GetForegroundWindow() } == h;
        if !self.looked.replace(true) && !in_front {
            let fi = FLASHWINFO { cbSize: std::mem::size_of::<FLASHWINFO>() as u32, hwnd: h, dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG, uCount: 0, dwTimeout: 0 };
            // SAFETY: fi is a valid FLASHWINFO for this call.
            let _ = unsafe { FlashWindowEx(&fi) };
        }
        if let Some(f) = &self.ask.live {
            self.view.borrow_mut().prompt.middle = Middle::Line(f());
        }
        // The tests' answer needs nobody to bring the window forward.
        if !in_front && self.hook.get().is_none() {
            self.front.set(None);
            self.arm(false);
        } else if self.front.get().is_none() {
            self.front.set(Some(Instant::now()));
        } else if self.front.get().is_some_and(|t| t.elapsed() >= CONFIRM_ARM_DELAY) {
            self.arm(true);
        }
        if self.armed.get() {
            if let Some(a) = self.hook.take() {
                if let Some(p) = crate::util::test_hook("GLIDE_PROMPT_DUMP") {
                    match dump_window(h, &p) {
                        Ok((w, hh)) => eprintln!("prompt: dumped {w}x{hh} window to {p}"),
                        Err(e) => eprintln!("prompt: dump failed: {e}"),
                    }
                }
                eprintln!("prompt: test hook -> {a:?}");
                if a != Answer::No {
                    self.view.borrow_mut().fill();
                }
                self.chosen.set(Some(a));
                self.act(h);
            }
        }
    }
}

impl Page for Shown<'_> {
    fn draw(&self, ui: &mut egui::Ui) -> bool {
        if let Some(a) = self.view.borrow_mut().ui(ui) {
            self.chosen.set(Some(a));
        }
        self.chosen.get().is_some()
    }

    fn act(&self, h: HWND) {
        match (self.chosen.take(), &self.ask.stays) {
            (None, _) => {}
            (Some(Answer::Yes(_)), Some(f)) => f(),
            (Some(a), _) => self.end(h, Outcome::Answered(a)),
        }
    }

    fn message(&self, h: HWND, msg: u32) {
        if msg == WM_TICK {
            self.tick(h);
        }
    }

    fn opened(&self, h: HWND) {
        let a = &self.ask;
        if self.view.borrow().prompt.guarded || a.cancel.is_some() || a.live.is_some() || a.timeout.is_some() {
            // SAFETY: the callback only posts to its window; the timer ends with the window.
            unsafe { SetTimer(Some(h), 0x71, TICK_MS, Some(tick)) };
        }
    }

    fn active(&self, _: HWND, _: bool) {
        // Another program was in front, even if only between two ticks.
        self.front.set(None);
        self.arm(false);
    }

    fn height(&self) -> f32 {
        self.view.borrow().height()
    }
}

unsafe extern "system" fn tick(h: HWND, _: u32, _: usize, _: u32) {
    let _ = PostMessageW(Some(h), WM_TICK, WPARAM(0), LPARAM(0));
}

/// Show `p` until it is answered or ends by itself. Closing the window is [`Answer::No`].
pub fn show(owner: Option<HWND>, title: &str, p: Prompt, ask: Ask) -> Result<Outcome, String> {
    if ask.cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Ok(Outcome::Cancelled);
    }
    let when = if p.guarded { ui_window::Prompt::Later } else { ui_window::Prompt::Now };
    let hook = ask.hook;
    let page = Shown {
        view: RefCell::new(View::new(p)),
        ask,
        chosen: Cell::new(None),
        outcome: Cell::new(None),
        start: Instant::now(),
        front: Cell::new(None),
        armed: Cell::new(false),
        looked: Cell::new(false),
        hook: Cell::new(hook),
    };
    let spec = Spec { title, size: (crate::ui::prompt::WIDTH, 300.0), min: (0.0, 0.0), owner, main: false, prompt: Some(when), menu: None };
    ui_window::run(&spec, &page).map_err(|e| format!("a window to ask in is unavailable: {e}"))?;
    Ok(page.outcome.get().unwrap_or(Outcome::Answered(Answer::No)))
}

/// `GLIDE_PAIR_CONFIRM` (`test-hooks` builds): the answer it gives.
fn pair_hook() -> Option<Answer> {
    let v = crate::util::test_hook("GLIDE_PAIR_CONFIRM")?;
    Some(if matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "y" | "yes") { Answer::Yes(0) } else { Answer::No })
}

/// A guarded question with one answer besides `no`. Ok(true): that answer was given, and `cancel`
/// wasn't set meanwhile.
pub fn request(owner: Option<HWND>, title: &str, p: Prompt, ask: Ask) -> Result<bool, String> {
    let cancel = ask.cancel;
    let o = show(owner, title, Prompt { guarded: true, ..p }, Ask { hook: pair_hook(), ..ask })?;
    Ok(matches!(o, Outcome::Answered(Answer::Yes(_))) && !cancel.is_some_and(|c| c.load(Ordering::SeqCst)))
}

/// Something the user has to know, with OK.
pub fn say(owner: Option<HWND>, mark: Mark, heading: &str, text: &str) {
    let p = Prompt { heading: heading.into(), text: text.trim().into(), mark, no: "OK".into(), ..Default::default() };
    if let Err(e) = show(owner, "Glide", p, Ask::default()) {
        crate::viewer_log!("{e}");
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
        let t = wide(&format!("{heading}\n\n{text}"));
        // SAFETY: plain modal message box; the strings outlive the call.
        unsafe { MessageBoxW(owner, PCWSTR(t.as_ptr()), windows::core::w!("Glide"), MB_OK | if mark == Mark::Attention { MB_ICONWARNING } else { MB_ICONINFORMATION }) };
    }
}

/// Ask before doing `yes`. The other button has the keyboard. False too if it can't be asked.
pub fn confirm(owner: Option<HWND>, mark: Mark, heading: &str, text: &str, yes: (&str, Kind), no: &str) -> bool {
    let p = Prompt { heading: heading.into(), text: text.into(), mark, answers: vec![(yes.0.into(), yes.1)], no: no.into(), ..Default::default() };
    match show(owner, "Glide", p, Ask::default()) {
        Ok(o) => matches!(o, Outcome::Answered(Answer::Yes(_))),
        Err(e) => {
            crate::viewer_log!("{e}");
            false
        }
    }
}

/// The app icon (resource 1) at `size` px, or None if resources weren't linked in.
pub fn app_icon(size: i32) -> Option<HICON> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        // MAKEINTRESOURCE(1): an integer resource id in a pointer, never dereferenced as memory.
        LoadImageW(Some(HINSTANCE(hinst.0)), PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            .ok()
            .map(|h| HICON(h.0))
    }
}

/// Install each loaded icon independently. The dialog owns them until it closes.
pub(super) unsafe fn dialog_icons(h: HWND, big: i32, small: i32, icons: &std::cell::RefCell<Vec<HICON>>) -> Option<HICON> {
    let large = app_icon(big);
    for (icon, kind) in [(large, ICON_BIG), (app_icon(small), ICON_SMALL)] {
        if let Some(icon) = icon {
            icons.borrow_mut().push(icon);
            SendMessageW(h, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
        }
    }
    large
}

/// PrintWindow → 32-bit BMP (test hooks).
pub(super) fn dump_window(h: HWND, path: &str) -> Result<(i32, i32), String> {
    unsafe {
        let mut rc = RECT::default();
        GetWindowRect(h, &mut rc).map_err(|e| e.to_string())?;
        let (w, hh) = (rc.right - rc.left, rc.bottom - rc.top);
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -hh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| e.to_string())?;
        let old = SelectObject(dc, bmp.into());
        let mut ok = PrintWindow(h, dc, PRINT_WINDOW_FLAGS(0)).as_bool();
        let _ = GdiFlush();
        let blank = |b: *mut std::ffi::c_void| std::slice::from_raw_parts(b as *const u32, (w * hh) as usize).iter().all(|&p| p & 0xFF_FFFF == 0);
        if !ok || blank(bits) {
            // Session 0 (no DWM): ask the window to paint itself.
            const PRF: isize = 0x2 | 0x4 | 0x8 | 0x10; // NONCLIENT | CLIENT | ERASEBKGND | CHILDREN
            SendMessageW(h, WM_PRINT, Some(WPARAM(dc.0 as usize)), Some(LPARAM(PRF)));
            let _ = GdiFlush();
            ok = !blank(bits);
        }
        let px = std::slice::from_raw_parts(bits as *const u8, (w * hh * 4) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        if !ok {
            return Err("PrintWindow failed".into());
        }
        let mut out = Vec::with_capacity(54 + px.len());
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(54 + px.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&(-hh).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&[0u8; 24]);
        out.extend_from_slice(&px);
        std::fs::write(path, out).map_err(|e| e.to_string())?;
        Ok((w, hh))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_RETURN};

    fn question() -> Prompt {
        Prompt { heading: "Allow this?".into(), middle: Middle::Code("123 456".into()), answers: vec![("Allow".into(), Kind::Primary)], no: "Cancel".into(), guarded: true, ..Default::default() }
    }

    /// FindWindowW can find the hidden window while it still has its trial
    /// height. ui_window measures the content and fixes the size before showing it.
    fn with(title: &'static str, f: impl FnOnce(HWND) + Send + 'static) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            for _ in 0..200 {
                std::thread::sleep(Duration::from_millis(25));
                // SAFETY: plain query.
                if let Ok(h) = unsafe { FindWindowW(w!("GlideWindow"), &HSTRING::from(title)) } {
                    // SAFETY: plain query on the window we just found.
                    if unsafe { IsWindowVisible(h) }.as_bool() {
                        return f(h);
                    }
                }
            }
            panic!("window {title} was never shown");
        })
    }

    /// Return, typed just when the window appears, doesn't allow anything.
    #[test]
    fn a_stray_return_is_a_no() {
        let _screen = super::super::ui_window::screen();
        let t = with("stray", |h| unsafe {
            let _ = PostMessageW(Some(h), WM_KEYDOWN, WPARAM(VK_RETURN.0 as usize), LPARAM(0));
            let _ = PostMessageW(Some(h), WM_KEYUP, WPARAM(VK_RETURN.0 as usize), LPARAM(0));
        });
        assert_eq!(show(None, "stray", question(), Ask::default()), Ok(Outcome::Answered(Answer::No)));
        t.join().unwrap();
    }

    /// A question that belongs to a window nobody sees (the notification area's) is in the middle of
    /// the monitor with the pointer, not where that window is.
    #[test]
    fn it_is_in_the_middle_of_the_monitor() {
        let _screen = super::super::ui_window::screen();
        // SAFETY: a plain window of this thread, never shown.
        let hidden = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_OVERLAPPED, 0, 0, 0, 0, None, None, None, None) }.unwrap();
        let t = with("middle", |h| unsafe {
            let (mut r, mut at) = (RECT::default(), POINT::default());
            GetWindowRect(h, &mut r).unwrap();
            let _ = GetCursorPos(&mut at);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY), &mut info);
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            let work = info.rcWork;
            assert!((r.left + r.right - work.left - work.right).abs() <= 2 && (r.top + r.bottom - work.top - work.bottom).abs() <= 2, "{r:?} on {work:?}");
        });
        assert_eq!(show(Some(hidden), "middle", question(), Ask::default()), Ok(Outcome::Answered(Answer::No)));
        t.join().unwrap();
        let _ = unsafe { DestroyWindow(hidden) };
    }

    /// Quitting ends a window and the question over it, whatever is in them.
    #[test]
    fn quitting_closes_every_window() {
        struct Outer(RefCell<Option<Outcome>>);
        impl Page for Outer {
            fn draw(&self, _: &mut egui::Ui) -> bool {
                false
            }
            fn act(&self, _: HWND) {}
            fn opened(&self, h: HWND) {
                // SAFETY: a message to the test's own window.
                let _ = unsafe { PostMessageW(Some(h), WM_PAGE, WPARAM(0), LPARAM(0)) };
            }
            fn message(&self, h: HWND, _: u32) {
                *self.0.borrow_mut() = show(Some(h), "over it", question(), Ask::default()).ok();
            }
        }
        let _screen = super::super::ui_window::screen();
        // SAFETY: plain query.
        let me = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let t = with("over it", move |_| unsafe { PostThreadMessageW(me, WM_QUIT, WPARAM(0), LPARAM(0)).unwrap() });
        let page = Outer(RefCell::new(None));
        ui_window::run(&Spec { title: "under it", size: (600.0, 400.0), min: (0.0, 0.0), owner: None, main: true, prompt: None, menu: None }, &page).unwrap();
        t.join().unwrap();
        assert_eq!(page.0.take(), Some(Outcome::Answered(Answer::No)));
        // SAFETY: the queue of this thread: whoever runs the outermost loop sees it too.
        unsafe {
            assert!(FindWindowW(w!("GlideWindow"), w!("under it")).is_err());
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).0 != 0 {}
        }
    }

    /// It can be answered only after the delay; it is as high as its content and can't be resized.
    #[test]
    fn it_can_be_answered_after_the_delay() {
        let _screen = super::super::ui_window::screen();
        let t = with("delay", |h| unsafe {
            let mut before = RECT::default();
            GetWindowRect(h, &mut before).unwrap();
            SetWindowPos(h, None, 0, 0, 4000, 4000, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
            let mut after = RECT::default();
            GetWindowRect(h, &mut after).unwrap();
            assert_eq!((after.right - after.left, after.bottom - after.top), (before.right - before.left, before.bottom - before.top));
            assert!(before.bottom - before.top > 200);
        });
        let start = Instant::now();
        assert_eq!(show(None, "delay", question(), Ask { hook: Some(Answer::Yes(0)), ..Default::default() }), Ok(Outcome::Answered(Answer::Yes(0))));
        assert!(start.elapsed() >= CONFIRM_ARM_DELAY, "{:?}", start.elapsed());
        t.join().unwrap();
    }

    /// The request goes away, or nobody answers. Its owner can be used again afterwards.
    #[test]
    fn it_ends_by_itself() {
        let _screen = super::super::ui_window::screen();
        let cancel = AtomicBool::new(false);
        // SAFETY: a plain hidden window of this thread, destroyed below.
        let owner = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("owner"), WS_OVERLAPPEDWINDOW, 0, 0, 300, 200, None, None, None, None) }.unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(700));
                cancel.store(true, Ordering::SeqCst);
            });
            assert_eq!(show(Some(owner), "ends", question(), Ask { cancel: Some(&cancel), ..Default::default() }), Ok(Outcome::Cancelled));
        });
        // SAFETY: as above.
        assert!(unsafe { IsWindowEnabled(owner) }.as_bool());
        assert_eq!(show(Some(owner), "ends", question(), Ask { cancel: Some(&cancel), ..Default::default() }), Ok(Outcome::Cancelled), "not even shown");
        assert_eq!(show(Some(owner), "ends", question(), Ask { timeout: Some(Duration::from_millis(400)), ..Default::default() }), Ok(Outcome::TimedOut));
        // SAFETY: as above.
        unsafe { DestroyWindow(owner) }.unwrap();
    }
}

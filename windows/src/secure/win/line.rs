//! The line at the top of the secure screen that names the computer that sees it and can type there, or the code to
//! compare during set-up. It takes no clicks and never gets the keys. While the code is there, everything else on the screen is
//! covered, and so is the pointer: any program of the user can make that as large as the code, with another one on it.
//! Its window belongs to the helper, which leaves its own out of what it looks at.

use super::letters::{Font, Letters, Weight};
use super::lib::library;
use super::Result;
use crate::secure::helper::Display;
use crate::secure::line::{code_rows, fit, shortest, Said};
use std::ffi::c_void;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

library!(User32, "user32.dll", {
    CreateWindowExW: fn(WINDOW_EX_STYLE, PCWSTR, PCWSTR, WINDOW_STYLE, i32, i32, i32, i32, HWND, HMENU, HINSTANCE, *const c_void) -> HWND,
    DestroyWindow: fn(HWND) -> BOOL,
    SetWindowPos: fn(HWND, HWND, i32, i32, i32, i32, SET_WINDOW_POS_FLAGS) -> BOOL,
    ShowWindow: fn(HWND, SHOW_WINDOW_CMD) -> BOOL,
    IsWindowVisible: fn(HWND) -> BOOL,
    UpdateLayeredWindow: fn(HWND, HDC, *const POINT, *const SIZE, HDC, *const POINT, COLORREF, *const BLENDFUNCTION, UPDATE_LAYERED_WINDOW_FLAGS) -> BOOL,
    GetDpiForWindow: fn(HWND) -> u32,
    PeekMessageW: fn(*mut MSG, HWND, u32, u32, PEEK_MESSAGE_REMOVE_TYPE) -> BOOL,
    DispatchMessageW: fn(*const MSG) -> LRESULT,
    FillRect: fn(HDC, *const RECT, HBRUSH) -> i32,
    CreateCursor: fn(HINSTANCE, i32, i32, i32, i32, *const c_void, *const c_void) -> HCURSOR,
    RegisterClassW: fn(*const WNDCLASSW) -> u16,
    DefWindowProcW: fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    GetSystemMetrics: fn(SYSTEM_METRICS_INDEX) -> i32,
});

library!(Gdi32, "gdi32.dll", {
    CreateCompatibleDC: fn(HDC) -> HDC,
    DeleteDC: fn(HDC) -> BOOL,
    CreateDIBSection: fn(HDC, *const BITMAPINFO, DIB_USAGE, *mut *mut c_void, HANDLE, u32) -> HBITMAP,
    SelectObject: fn(HDC, HGDIOBJ) -> HGDIOBJ,
    DeleteObject: fn(HGDIOBJ) -> BOOL,
    GetTextExtentPoint32W: fn(HDC, *const u16, i32, *mut SIZE) -> BOOL,
    CreateSolidBrush: fn(COLORREF) -> HBRUSH,
    SetBkMode: fn(HDC, i32) -> i32,
    SetTextColor: fn(HDC, COLORREF) -> COLORREF,
    ExtTextOutW: fn(HDC, i32, i32, ETO_OPTIONS, *const RECT, *const u16, u32, *const i32) -> BOOL,
    GdiFlush: fn() -> BOOL,
});

/// White on dark blue, with a light edge: to be read on any background.
const BACK: COLORREF = COLORREF(0x0050_2A10);
const EDGE: COLORREF = COLORREF(0x00FF_C060);
const TEXT: COLORREF = COLORREF(0x00FF_FFFF);
/// Of the letters. The smaller ones only where the sentence wouldn't fit.
const SIZES: [i32; 4] = [16, 13, 11, 9];
/// Of the rows with a code: who asks, the code, what to do.
const CODE_SIZES: [i32; 3] = [16, 48, 14];
/// Left and right of them.
const EDGES: i32 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Says {
    /// This computer sees the screen and can type.
    Controls(String),
    /// Set-up: this computer asks to be allowed, and this is the code of its connection.
    Code(String, u32),
}

/// What it says, and where.
type Drawn = (Says, Display, u32);

pub struct Line {
    user: User32,
    gdi: Gdi32,
    letters: Letters,
    window: HWND,
    cover: HWND,
    drawn: Option<Drawn>,
}

impl Line {
    pub fn new() -> Result<Line> {
        Ok(Line { user: User32::load()?, gdi: Gdi32::load()?, letters: Letters::load()?, window: HWND::default(), cover: HWND::default(), drawn: None })
    }

    /// Shows it at the top of this display, over the window `front`, and keeps it above the others.
    pub fn show(&mut self, says: Says, d: Display, front: u64) -> Result<()> {
        // SAFETY: any window handle may be passed. 0: it has just gone.
        let dpi = match unsafe { (self.user.GetDpiForWindow)(HWND(front as *mut _)) } {
            0 => 96,
            n => n,
        };
        let new = (says, d, dpi);
        if self.drawn.as_ref() != Some(&new) || self.window.is_invalid() {
            self.drawn = None;
            // SAFETY: this thread made the window, and all that is drawn with is closed after its use.
            unsafe { self.draw(&new.0, d, dpi) }.map_err(|e| format!("the line at the top: {e}"))?;
            self.drawn = Some(new);
        }
        // SAFETY: this thread makes both windows.
        unsafe { self.cover_up(matches!(&self.drawn, Some((Says::Code(..), ..)))) }.map_err(|e| format!("around the code: {e}"))?;
        if self.raise() { Ok(()) } else { Err(format!("the line at the top: {}", windows::core::Error::from_thread())) }
    }

    /// Another window can have come above it since.
    pub fn raise(&self) -> bool {
        // SAFETY: no pointers; any window handle may be passed.
        unsafe { (self.user.SetWindowPos)(self.window, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW) }.as_bool()
    }

    /// Somebody at the PC can see it now, with this name.
    pub fn names(&self, name: &str) -> bool {
        // SAFETY: any window handle may be passed.
        self.drawn.as_ref().is_some_and(|d| !name.is_empty() && matches!(&d.0, Says::Controls(n) if n == name)) && unsafe { (self.user.IsWindowVisible)(self.window) }.as_bool()
    }

    pub fn hide(&mut self) {
        if self.drawn.take().is_some() {
            // SAFETY: as above.
            let _ = unsafe { (self.user.ShowWindow)(self.window, SW_HIDE) };
            // SAFETY: as above.
            let _ = unsafe { self.cover_up(false) };
        }
    }

    /// Everything but the code. The keys still go to the window in front, so that Esc leads back.
    unsafe fn cover_up(&mut self, on: bool) -> windows::core::Result<()> {
        let user = self.user;
        if !on {
            if !self.cover.is_invalid() {
                let _ = (user.ShowWindow)(self.cover, SW_HIDE);
            }
            return Ok(());
        }
        if self.cover.is_invalid() {
            // A pointer that isn't to be seen: every dot leaves the screen as it is.
            let none = (user.CreateCursor)(HINSTANCE::default(), 0, 0, 32, 32, [0xFFu8; 128].as_ptr().cast(), [0u8; 128].as_ptr().cast());
            if none.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            let class = WNDCLASSW { lpfnWndProc: Some(user.DefWindowProcW), hCursor: none, hbrBackground: (self.gdi.CreateSolidBrush)(BACK), lpszClassName: w!("GlideCover"), ..Default::default() };
            if (user.RegisterClassW)(&class) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            self.cover = (user.CreateWindowExW)(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w!("GlideCover"), w!("Glide"), WS_POPUP, 0, 0, 1, 1, HWND::default(), HMENU::default(), HINSTANCE::default(), std::ptr::null());
            if self.cover.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
        }
        let at = [SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN].map(|m| (user.GetSystemMetrics)(m));
        // Right below the code.
        (user.SetWindowPos)(self.cover, self.window, at[0], at[1], at[2], at[3], SWP_NOACTIVATE | SWP_SHOWWINDOW).ok()
    }

    /// Windows takes a window without this for one that hangs.
    pub fn answer(&self) {
        let mut m = MSG::default();
        // SAFETY: a valid structure. Both windows have procedures of Windows' own, so nothing of ours is called.
        unsafe {
            while (self.user.PeekMessageW)(&mut m, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                (self.user.DispatchMessageW)(&m);
            }
        }
    }

    unsafe fn draw(&mut self, says: &Says, d: Display, dpi: u32) -> windows::core::Result<()> {
        let (user, gdi) = (self.user, self.gdi);
        if self.window.is_invalid() {
            // Clicks go through it to the window below, and it is never the one in front.
            let how = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
            self.window = (user.CreateWindowExW)(how, w!("Static"), w!("Glide"), WS_POPUP | WS_DISABLED, d.x, d.y, 1, 1, HWND::default(), HMENU::default(), HINSTANCE::default(), std::ptr::null());
            if self.window.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
        }
        let px = |n: i32| (n * dpi as i32 / 96).max(1);
        let dc = (gdi.CreateCompatibleDC)(HDC::default());
        let mut rows = Rows::new(gdi, &self.letters, dc);
        match says {
            Says::Controls(name) => letters(&mut rows, name, d.width as i32 - 2 * px(EDGES), dpi),
            Says::Code(name, code) => {
                for (said, size) in code_rows(name, *code).into_iter().zip(CODE_SIZES) {
                    rows.try_add(size, dpi, |_| Some(said));
                }
            }
        }
        let measured = rows.whole();
        let (width, height) = (rows.rows.iter().map(|r| r.size.cx).max().unwrap_or(0), rows.rows.iter().map(|r| r.size.cy).sum::<i32>());
        let (w, h, edge) = ((width + 2 * px(EDGES)).min(d.width as i32), height + 2 * px(8), px(2));
        let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bitmap = (gdi.CreateDIBSection)(HDC::default(), &info, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0);
        let old_bitmap = (gdi.SelectObject)(dc, bitmap.into());
        // The line has the edge of the screen above it, and the code doesn't.
        let code = matches!(says, Says::Code(..));
        for (color, r) in [(EDGE, RECT { left: 0, top: 0, right: w, bottom: h }), (BACK, RECT { left: edge, top: if code { edge } else { 0 }, right: w - edge, bottom: h - edge })] {
            let brush = (gdi.CreateSolidBrush)(color);
            (user.FillRect)(dc, &r, brush);
            let _ = (gdi.DeleteObject)(brush.into());
        }
        (gdi.SetBkMode)(dc, TRANSPARENT.0 as i32);
        (gdi.SetTextColor)(dc, TEXT);
        let written = rows.write(w, px(8));
        let _ = (gdi.GdiFlush)();
        // The code has the screen for itself.
        let y = if code { d.y + ((d.height as i32 - h) / 3).max(0) } else { d.y };
        let (at, from, size) = (POINT { x: d.x + (d.width as i32 - w) / 2, y }, POINT::default(), SIZE { cx: w, cy: h });
        let shown = if measured && written && !bitmap.is_invalid() {
            (user.UpdateLayeredWindow)(self.window, HDC::default(), &at, &size, dc, &from, COLORREF(0), std::ptr::null(), ULW_OPAQUE).ok()
        } else {
            Err(windows::core::Error::from(E_OUTOFMEMORY))
        };
        (gdi.SelectObject)(dc, old_bitmap);
        drop(rows);
        let _ = (gdi.DeleteObject)(bitmap.into());
        let _ = (gdi.DeleteDC)(dc);
        shown
    }
}

/// A text in one font.
struct Part {
    text: Vec<u16>,
    font: usize,
    width: i32,
    /// Only the other computer's name can be in letters that aren't ours. They could reach far beyond their place, so it is
    /// cut off there.
    ours: bool,
}

struct Row {
    parts: Vec<Part>,
    size: SIZE,
    said: Said,
}

/// Rows of text with their fonts, which are closed at the end. Not after the context.
struct Rows<'a> {
    gdi: Gdi32,
    letters: &'a Letters,
    dc: HDC,
    before: Option<HGDIOBJ>,
    fonts: Vec<Font>,
    rows: Vec<Row>,
    /// A font was missing, or Windows took another one.
    failed: bool,
}

impl<'a> Rows<'a> {
    fn new(gdi: Gdi32, letters: &'a Letters, dc: HDC) -> Rows<'a> {
        Rows { gdi, letters, dc, before: None, fonts: vec![], rows: vec![], failed: false }
    }

    /// Whether every row is there as it has to be.
    fn whole(&self) -> bool {
        !self.failed && !self.rows.is_empty() && self.rows.iter().all(|r| r.size.cx > 0 && r.parts.iter().all(|p| !p.ours || p.text.is_empty() || p.width > 0))
    }

    /// Another row, which `text` chooses once the font is there: it is told how to measure one. None: not in this size.
    unsafe fn try_add(&mut self, size: i32, dpi: u32, text: impl FnOnce(&dyn Fn(&Said) -> i32) -> Option<Said>) -> bool {
        let height = (size * dpi as i32 / 96).max(1);
        let Ok(ours) = self.letters.font(height, Weight::Strong) else {
            self.failed = true;
            return true;
        };
        let (n, letters) = (self.fonts.len(), self.letters);
        self.fonts.extend([ours, letters.any(height, Weight::Strong)]);
        let (gdi, dc) = (self.gdi, self.dc);
        let was = (gdi.SelectObject)(dc, self.fonts[n].font.into());
        self.before.get_or_insert(was);
        let fonts = &self.fonts;
        let measure = |said: &Said| {
            let own_name = letters.has(&fonts[n], &said.name);
            let mut size = SIZE::default();
            let parts = [(&said.before, true), (&said.name, own_name), (&said.after, true)].map(|(text, ours)| {
                let (text, font, mut s): (Vec<u16>, _, _) = (text.encode_utf16().collect(), n + !ours as usize, SIZE::default());
                (gdi.SelectObject)(dc, fonts[font].font.into());
                let known = (gdi.GetTextExtentPoint32W)(dc, text.as_ptr(), text.len() as i32, &mut s).as_bool();
                let width = if known { s.cx.max(0) } else { 0 };
                size.cx = size.cx.saturating_add(width);
                // Not from a font that anybody can have made.
                if ours {
                    size.cy = size.cy.max(s.cy);
                }
                Part { text, font, width, ours }
            });
            (parts, size)
        };
        let row = text(&|s| measure(s).1.cx).map(|said| {
            let (parts, size) = measure(&said);
            Row { parts: parts.into(), size, said }
        });
        let there = row.is_some();
        self.rows.extend(row);
        there
    }

    /// Below each other, in the middle of this width.
    unsafe fn write(&self, width: i32, mut y: i32) -> bool {
        self.rows.iter().all(|r| {
            let mut x = (width - r.size.cx) / 2;
            let done = r.parts.iter().filter(|p| !p.text.is_empty()).all(|p| {
                (self.gdi.SelectObject)(self.dc, self.fonts[p.font].font.into());
                let place = RECT { left: x, top: y, right: x + p.width, bottom: y + r.size.cy };
                let how = if p.ours { ETO_OPTIONS(0) } else { ETO_CLIPPED };
                let done = (self.gdi.ExtTextOutW)(self.dc, x, y, how, &place, p.text.as_ptr(), p.text.len() as u32, std::ptr::null());
                x += p.width;
                // Whatever became of a name in other letters.
                done.as_bool() || !p.ours
            });
            y += r.size.cy;
            done
        })
    }
}

impl Drop for Rows<'_> {
    fn drop(&mut self) {
        // SAFETY: the context is still open, and none of the fonts is in use any more once it has its first one again.
        unsafe {
            if let Some(f) = self.before {
                (self.gdi.SelectObject)(self.dc, f);
            }
        }
    }
}

/// Adds the sentence for a name in `room`, as large as it can be.
unsafe fn letters(rows: &mut Rows, name: &str, room: i32, dpi: u32) {
    // Smaller letters before a name that nobody would know any more. The smallest size takes the shortest text.
    for (n, size) in SIZES.into_iter().enumerate() {
        let last = n + 1 == SIZES.len();
        if rows.try_add(size, dpi, |width| fit(name, if last { 1 } else { 3 }, room, width).or_else(|| last.then(shortest))) {
            return;
        }
    }
}

/// What the line says for this name on a display of this width, how wide that is, and the room.
pub fn measured(name: &str, width: i32, dpi: u32) -> Result<(Said, i32, i32)> {
    let (gdi, letters) = (Gdi32::load()?, Letters::load()?);
    let room = width - 2 * EDGES * dpi as i32 / 96;
    // SAFETY: the context is this call's own, and closed after its use.
    unsafe {
        let dc = (gdi.CreateCompatibleDC)(HDC::default());
        let mut rows = Rows::new(gdi, &letters, dc);
        self::letters(&mut rows, name, room, dpi);
        let said = rows.rows.first().filter(|_| rows.whole()).map(|r| (r.said.clone(), r.size.cx, room));
        drop(rows);
        let _ = (gdi.DeleteDC)(dc);
        said.ok_or("no text".into())
    }
}

/// The name as the line will show it there, for the set-up window: that is what the person at the PC will see later.
pub fn shown_name(name: &str, width: i32, dpi: u32) -> String {
    measured(name, width, dpi).map(|(said, ..)| said.name).unwrap_or_default()
}

impl Drop for Line {
    fn drop(&mut self) {
        if !self.window.is_invalid() {
            // SAFETY: this thread made it.
            let _ = unsafe { (self.user.DestroyWindow)(self.window) };
        }
        if !self.cover.is_invalid() {
            // SAFETY: the same.
            let _ = unsafe { (self.user.DestroyWindow)(self.cover) };
        }
    }
}

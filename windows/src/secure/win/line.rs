//! The line at the top of the secure screen that names the computer that sees it and can type there, or the code to
//! compare during set-up. It takes no clicks and never gets the keys. Its window belongs to the helper, which leaves its own out of what it looks at.

use super::lib::library;
use super::Result;
use crate::secure::helper::Display;
use crate::secure::line::{code_rows, fit, name_in, shortest};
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
});

library!(Gdi32, "gdi32.dll", {
    CreateCompatibleDC: fn(HDC) -> HDC,
    DeleteDC: fn(HDC) -> BOOL,
    CreateDIBSection: fn(HDC, *const BITMAPINFO, DIB_USAGE, *mut *mut c_void, HANDLE, u32) -> HBITMAP,
    SelectObject: fn(HDC, HGDIOBJ) -> HGDIOBJ,
    DeleteObject: fn(HGDIOBJ) -> BOOL,
    CreateFontIndirectW: fn(*const LOGFONTW) -> HFONT,
    GetTextExtentPoint32W: fn(HDC, *const u16, i32, *mut SIZE) -> BOOL,
    CreateSolidBrush: fn(COLORREF) -> HBRUSH,
    SetBkMode: fn(HDC, i32) -> i32,
    SetTextColor: fn(HDC, COLORREF) -> COLORREF,
    TextOutW: fn(HDC, i32, i32, *const u16, i32) -> BOOL,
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
    window: HWND,
    drawn: Option<Drawn>,
}

impl Line {
    pub fn new() -> Result<Line> {
        Ok(Line { user: User32::load()?, gdi: Gdi32::load()?, window: HWND::default(), drawn: None })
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
        }
    }

    /// Windows takes a window without this for one that hangs.
    pub fn answer(&self) {
        let mut m = MSG::default();
        // SAFETY: a valid structure. The window has a class of Windows' own, so nothing of ours is called.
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
        let mut rows = Rows::new(gdi, dc);
        match says {
            Says::Controls(name) => letters(&mut rows, name, d.width as i32 - 2 * px(EDGES), dpi),
            Says::Code(name, code) => code_rows(name, *code).iter().zip(CODE_SIZES).for_each(|(text, size)| rows.add(text, size, dpi)),
        }
        let measured = rows.rows.iter().all(|r| r.size.cx > 0);
        let (width, height) = (rows.rows.iter().map(|r| r.size.cx).max().unwrap_or(0), rows.rows.iter().map(|r| r.size.cy).sum::<i32>());
        let (w, h, edge) = ((width + 2 * px(EDGES)).min(d.width as i32), height + 2 * px(8), px(2));
        let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bitmap = (gdi.CreateDIBSection)(HDC::default(), &info, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0);
        let old_bitmap = (gdi.SelectObject)(dc, bitmap.into());
        for (color, r) in [(EDGE, RECT { left: 0, top: 0, right: w, bottom: h }), (BACK, RECT { left: edge, top: 0, right: w - edge, bottom: h - edge })] {
            let brush = (gdi.CreateSolidBrush)(color);
            (user.FillRect)(dc, &r, brush);
            let _ = (gdi.DeleteObject)(brush.into());
        }
        (gdi.SetBkMode)(dc, TRANSPARENT.0 as i32);
        (gdi.SetTextColor)(dc, TEXT);
        let written = rows.write(w, px(8));
        let _ = (gdi.GdiFlush)();
        let (at, from, size) = (POINT { x: d.x + (d.width as i32 - w) / 2, y: d.y }, POINT::default(), SIZE { cx: w, cy: h });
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

struct Row {
    text: Vec<u16>,
    font: HFONT,
    size: SIZE,
}

/// Rows of text with their fonts, which are closed at the end. Not after the context.
struct Rows {
    gdi: Gdi32,
    dc: HDC,
    before: Option<HGDIOBJ>,
    rows: Vec<Row>,
}

impl Rows {
    fn new(gdi: Gdi32, dc: HDC) -> Rows {
        Rows { gdi, dc, before: None, rows: vec![] }
    }

    /// Another row, which `text` chooses once the font is there: it is told how to measure one. None: not in this size.
    /// A width of 0 means that Windows couldn't measure it.
    unsafe fn try_add(&mut self, size: i32, dpi: u32, text: impl FnOnce(&dyn Fn(&str) -> i32) -> Option<String>) -> bool {
        let (gdi, dc) = (self.gdi, self.dc);
        let mut font = LOGFONTW { lfHeight: -(size * dpi as i32 / 96).max(1), lfWeight: 600, lfCharSet: DEFAULT_CHARSET, lfQuality: ANTIALIASED_QUALITY, ..Default::default() };
        for (to, c) in font.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
            *to = c;
        }
        let font = (gdi.CreateFontIndirectW)(&font);
        let was = (gdi.SelectObject)(dc, font.into());
        self.before.get_or_insert(was);
        let measure = |s: &str| {
            let (text, mut size): (Vec<u16>, _) = (s.encode_utf16().collect(), SIZE::default());
            if (gdi.GetTextExtentPoint32W)(dc, text.as_ptr(), text.len() as i32, &mut size).as_bool() { size } else { SIZE::default() }
        };
        match text(&|s| measure(s).cx) {
            Some(text) => {
                self.rows.push(Row { size: measure(&text), text: text.encode_utf16().collect(), font });
                true
            }
            None => {
                (gdi.SelectObject)(dc, was);
                let _ = (gdi.DeleteObject)(font.into());
                false
            }
        }
    }

    unsafe fn add(&mut self, text: &str, size: i32, dpi: u32) {
        self.try_add(size, dpi, |_| Some(text.into()));
    }

    /// Below each other, in the middle of this width.
    unsafe fn write(&self, width: i32, mut y: i32) -> bool {
        self.rows.iter().all(|r| {
            (self.gdi.SelectObject)(self.dc, r.font.into());
            let done = (self.gdi.TextOutW)(self.dc, (width - r.size.cx) / 2, y, r.text.as_ptr(), r.text.len() as i32).as_bool();
            y += r.size.cy;
            done
        })
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        // SAFETY: the context is still open, and none of the fonts is in use any more once it has its first one again.
        unsafe {
            if let Some(f) = self.before {
                (self.gdi.SelectObject)(self.dc, f);
            }
            for r in &self.rows {
                let _ = (self.gdi.DeleteObject)(r.font.into());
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
pub fn measured(name: &str, width: i32, dpi: u32) -> Result<(String, i32, i32)> {
    let gdi = Gdi32::load()?;
    let room = width - 2 * EDGES * dpi as i32 / 96;
    // SAFETY: the context is this call's own, and closed after its use.
    unsafe {
        let dc = (gdi.CreateCompatibleDC)(HDC::default());
        let mut rows = Rows::new(gdi, dc);
        letters(&mut rows, name, room, dpi);
        let said = rows.rows.first().map(|r| (String::from_utf16_lossy(&r.text), r.size.cx, room));
        drop(rows);
        let _ = (gdi.DeleteDC)(dc);
        said.ok_or("no text".into())
    }
}

/// The name as the line will show it there, for the set-up window: that is what the person at the PC will see later.
pub fn shown_name(name: &str, width: i32, dpi: u32) -> String {
    measured(name, width, dpi).map(|(line, ..)| name_in(&line).to_string()).unwrap_or_default()
}

impl Drop for Line {
    fn drop(&mut self) {
        if !self.window.is_invalid() {
            // SAFETY: this thread made it.
            let _ = unsafe { (self.user.DestroyWindow)(self.window) };
        }
    }
}

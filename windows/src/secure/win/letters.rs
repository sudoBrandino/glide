//! `letters` as Windows' fonts, for this process alone.

use super::lib::library;
use super::{failed, Result};
use crate::secure::letters::{rename, REGULAR, STRONG};
use std::ffi::c_void;
use windows::core::BOOL;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Gdi::*;

library!(Gdi32, "gdi32.dll", {
    AddFontMemResourceEx: fn(*const c_void, u32, *const c_void, *mut u32) -> HANDLE,
    CreateFontIndirectW: fn(*const LOGFONTW) -> HFONT,
    CreateCompatibleDC: fn(HDC) -> HDC,
    DeleteDC: fn(HDC) -> BOOL,
    SelectObject: fn(HDC, HGDIOBJ) -> HGDIOBJ,
    DeleteObject: fn(HGDIOBJ) -> BOOL,
    GetTextFaceW: fn(HDC, i32, *mut u16) -> i32,
    GetGlyphIndicesW: fn(HDC, *const u16, i32, *mut u16, u32) -> u32,
});

/// Which of the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Regular,
    Strong,
}

/// Deleted when dropped. Not while a context or a window still uses it.
pub struct Font {
    gdi: Gdi32,
    pub font: HFONT,
}

impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: this is the only owner.
        let _ = unsafe { (self.gdi.DeleteObject)(self.font.into()) };
    }
}

/// Both, under names that only this process knows. They go when it ends.
pub struct Letters {
    gdi: Gdi32,
    names: [String; 2],
}

impl Letters {
    pub fn load() -> Result<Letters> {
        let gdi = Gdi32::load()?;
        let mut names = [const { String::new() }; 2];
        for (name, font) in names.iter_mut().zip([REGULAR, STRONG]) {
            let mut n = [0u8; 12];
            getrandom::fill(&mut n).map_err(|e| format!("random numbers: {e}"))?;
            // A name has 31 letters at most.
            *name = format!("Glide{}", n.iter().map(|b| format!("{b:02x}")).collect::<String>());
            let (font, mut count) = (rename(font, name).ok_or("Glide's own letters are damaged")?, 0);
            // SAFETY: Windows copies the font, which has the length that is passed.
            if unsafe { (gdi.AddFontMemResourceEx)(font.as_ptr().cast(), font.len() as u32, std::ptr::null(), &mut count) }.is_invalid() || count == 0 {
                return Err(failed("Glide's own letters"));
            }
        }
        let letters = Letters { gdi, names };
        // Better now than in the middle.
        letters.font(16, Weight::Regular).and_then(|_| letters.font(16, Weight::Strong))?;
        Ok(letters)
    }

    /// An error if Windows takes any other font for it.
    pub fn font(&self, height: i32, weight: Weight) -> Result<Font> {
        let name = &self.names[weight as usize];
        let font = self.create(name, height, weight);
        let mut face = [0u16; 32];
        self.with(&font, |gdi, dc| unsafe { (gdi.GetTextFaceW)(dc, face.len() as i32, face.as_mut_ptr()) });
        let len = face.iter().position(|c| *c == 0).unwrap_or(face.len());
        if String::from_utf16_lossy(&face[..len]) == *name { Ok(font) } else { Err("Windows doesn't use Glide's own letters".into()) }
    }

    /// For a name that ours don't have all letters for. Nobody may rely on what this one shows.
    pub fn any(&self, height: i32, weight: Weight) -> Font {
        self.create("Segoe UI", height, weight)
    }

    /// Whether this font has all letters of the text.
    pub fn has(&self, font: &Font, text: &str) -> bool {
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut found = vec![0u16; text.len()];
        // SAFETY: both have the length that is passed. GGI_MARK_NONEXISTING_GLYPHS
        let n = self.with(font, |gdi, dc| unsafe { (gdi.GetGlyphIndicesW)(dc, text.as_ptr(), text.len() as i32, found.as_mut_ptr(), 1) });
        text.is_empty() || (n as usize == text.len() && !found.contains(&0xFFFF))
    }

    fn create(&self, name: &str, height: i32, weight: Weight) -> Font {
        let mut f = LOGFONTW { lfHeight: -height.max(1), lfWeight: if weight == Weight::Strong { 600 } else { 400 }, lfCharSet: DEFAULT_CHARSET, lfQuality: ANTIALIASED_QUALITY, ..Default::default() };
        for (to, c) in f.lfFaceName.iter_mut().zip(name.encode_utf16()) {
            *to = c;
        }
        // SAFETY: a valid structure.
        Font { gdi: self.gdi, font: unsafe { (self.gdi.CreateFontIndirectW)(&f) } }
    }

    fn with<T>(&self, font: &Font, what: impl FnOnce(Gdi32, HDC) -> T) -> T {
        // SAFETY: the context is this call's own, and has its first font again before it goes.
        unsafe {
            let dc = (self.gdi.CreateCompatibleDC)(HDC::default());
            let old = (self.gdi.SelectObject)(dc, font.font.into());
            let r = what(self.gdi, dc);
            (self.gdi.SelectObject)(dc, old);
            let _ = (self.gdi.DeleteDC)(dc);
            r
        }
    }
}

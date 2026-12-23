//! The fonts of Glide's windows: the brand's own, built in (SIL Open Font License 1.1, texts in
//! `brand/fonts/`; the subsets are made by `brand/scripts/app-fonts.sh`), and the system's for
//! every character those don't have (a computer named in Japanese or Arabic).

use super::theme::{DISPLAY, MONO, REGULAR, SEMIBOLD};
use egui::epaint::text::{FallbackRequest, FontInsert, FontProvider};
use egui::{Context, FontData, FontDefinitions, FontFamily};
use std::path::PathBuf;
use std::sync::Arc;

pub fn install(ctx: &Context) {
    let mut d = FontDefinitions::empty();
    for (name, bytes) in [
        (REGULAR, &include_bytes!("../../assets/fonts/Inter-400.ttf")[..]),
        (SEMIBOLD, include_bytes!("../../assets/fonts/Inter-600.ttf")),
        (DISPLAY, include_bytes!("../../assets/fonts/PlusJakartaSans-600.ttf")),
        (MONO, include_bytes!("../../assets/fonts/JetBrainsMono-500.ttf")),
    ] {
        d.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
        d.families.insert(FontFamily::Name(name.into()), vec![name.into(), REGULAR.into()]);
    }
    d.families.insert(FontFamily::Proportional, vec![REGULAR.into()]);
    d.families.insert(FontFamily::Monospace, vec![MONO.into()]);
    ctx.set_fonts(d);
    ctx.add_font_provider(Arc::new(System));
}

/// Finds a system font for a character the built-in ones don't have, reading it only then.
struct System;

impl FontProvider for System {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let c = request.cluster.chars().next()?;
        candidates(c).into_iter().find_map(|(path, index)| {
            let bytes = std::fs::read(&path).ok()?;
            let mut data = FontData::from_owned(bytes);
            data.index = index;
            Some(FontInsert::new(&format!("{}#{index}", path.display()), data, Vec::new()))
        })
    }
}

/// Files that may have `c`, best first: (path, face in a collection).
#[cfg(windows)]
fn candidates(c: char) -> Vec<(PathBuf, u32)> {
    // By name, not through a font API: DirectWrite and its helpers would be more libraries to
    // load. These come with Windows 10 and 11.
    let files: &[(&str, u32)] = match c as u32 {
        0x3040..=0x30FF | 0x31F0..=0x31FF => &[("YuGothM.ttc", 0), ("msgothic.ttc", 0), ("msyh.ttc", 0)],
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => &[("malgun.ttf", 0)],
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF => &[("msyh.ttc", 0), ("YuGothM.ttc", 0), ("msjh.ttc", 0), ("simsunb.ttf", 0)],
        0x0900..=0x0DFF => &[("Nirmala.ttc", 0), ("Nirmala.ttf", 0)],
        0x0E00..=0x0EFF | 0x1780..=0x17FF => &[("LeelawUI.ttf", 0)],
        0x1200..=0x139F => &[("ebrima.ttf", 0)],
        0x1F000..=0x1FAFF => &[("seguiemj.ttf", 0), ("seguisym.ttf", 0)],
        _ => &[("segoeui.ttf", 0), ("seguisym.ttf", 0), ("seguiemj.ttf", 0)],
    };
    let mut dir = [0u16; 260];
    // SAFETY: the call writes at most the slice's length.
    let n = unsafe { windows::Win32::System::SystemInformation::GetWindowsDirectoryW(Some(&mut dir)) } as usize;
    let fonts = PathBuf::from(String::from_utf16_lossy(&dir[..n.min(dir.len())])).join("Fonts");
    files.iter().map(|(f, i)| (fonts.join(f), *i)).collect()
}

/// Files that may have `c`, best first, from fontconfig: every Linux desktop has it, and it knows
/// the user's preferences.
#[cfg(target_os = "linux")]
fn candidates(c: char) -> Vec<(PathBuf, u32)> {
    let out = std::process::Command::new("fc-match").args(["--format=%{file}\n%{index}\n", &format!("sans:charset={:x}", c as u32)]).output();
    let Ok(out) = out else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    match (lines.next(), lines.next().and_then(|i| i.parse::<u32>().ok())) {
        // The upper half of the index names a variable font's instance.
        (Some(file), Some(index)) if !file.is_empty() => vec![(file.into(), index & 0xFFFF)],
        _ => Vec::new(),
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn candidates(_: char) -> Vec<(PathBuf, u32)> {
    Vec::new()
}

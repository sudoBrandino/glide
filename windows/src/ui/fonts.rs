//! The fonts of Glide's windows: the brand's own, built in (SIL Open Font License 1.1, texts in
//! `brand/fonts/`; the subsets are made by `brand/scripts/app-fonts.sh`), and the system's for
//! every character those don't have (a computer named in Japanese or Arabic).

use super::theme::{DISPLAY, MONO, REGULAR, SEMIBOLD};
use egui::epaint::text::{FallbackRequest, FontInsert, FontProvider, VariationCoords};
use egui::{Context, FontData, FontDefinitions, FontFamily};
use skrifa::raw::types::Tag;
use skrifa::{FontRef, MetadataProvider};
use std::path::PathBuf;
use std::sync::Arc;

pub fn install(ctx: &Context) {
    ctx.set_fonts(definitions());
    ctx.add_font_provider(Arc::new(System));
}

/// The built-in fonts alone.
pub(super) fn definitions() -> FontDefinitions {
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
    d
}

/// Finds a system font for a character the built-in ones don't have, reading it only then.
struct System;

impl FontProvider for System {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let c = request.cluster.chars().next()?;
        let bold = matches!(request.family, FontFamily::Name(n) if **n == *SEMIBOLD || **n == *DISPLAY);
        candidates(c, bold).into_iter().find_map(|(path, index)| {
            let bytes = std::fs::read(&path).ok()?;
            let font = FontRef::from_index(&bytes, index).ok()?;
            font.charmap().map(c)?;
            let variable = font.axes().iter().any(|a| a.tag() == Tag::new(b"wght"));
            let mut data = FontData::from_owned(bytes);
            data.index = index;
            if variable {
                data.tweak.coords = VariationCoords::new([(b"wght", if bold { 600.0 } else { 400.0 })]);
            }
            Some(FontInsert::new(&format!("{}#{index}{}", path.display(), if bold { "b" } else { "" }), data, Vec::new()))
        })
    }
}

/// Files that may have `c`, best first: (path, face in a collection).
#[cfg(windows)]
fn candidates(c: char, bold: bool) -> Vec<(PathBuf, u32)> {
    // By name, not through a font API: DirectWrite and its helpers would be more libraries to
    // load. These come with Windows 10 and 11.
    let files: &[&str] = match (c as u32, bold) {
        (0x3040..=0x30FF | 0x31F0..=0x31FF, false) => &["YuGothM.ttc", "msgothic.ttc", "msyh.ttc"],
        (0x3040..=0x30FF | 0x31F0..=0x31FF, true) => &["YuGothB.ttc", "msgothic.ttc", "msyhbd.ttc"],
        (0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF, false) => &["malgun.ttf"],
        (0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF, true) => &["malgunbd.ttf", "malgun.ttf"],
        (0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF, false) => &["msyh.ttc", "YuGothM.ttc", "msjh.ttc", "simsunb.ttf"],
        (0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF, true) => &["msyhbd.ttc", "YuGothB.ttc", "msjhbd.ttc", "msyh.ttc", "simsunb.ttf"],
        (0x0900..=0x0DFF, false) => &["Nirmala.ttc", "Nirmala.ttf"],
        (0x0900..=0x0DFF, true) => &["NirmalaB.ttf", "Nirmala.ttc", "Nirmala.ttf"],
        (0x0E00..=0x0EFF | 0x1780..=0x17FF, false) => &["LeelawUI.ttf"],
        (0x0E00..=0x0EFF | 0x1780..=0x17FF, true) => &["LeelaUIb.ttf", "LeelawUI.ttf"],
        (0x1200..=0x139F, _) => &["ebrima.ttf"],
        (0x1F000..=0x1FAFF, _) => &["seguiemj.ttf", "seguisym.ttf"],
        (_, false) => &["segoeui.ttf", "seguisym.ttf", "seguiemj.ttf"],
        (_, true) => &["seguisb.ttf", "segoeui.ttf", "seguisym.ttf", "seguiemj.ttf"],
    };
    let mut dir = [0u16; 260];
    // SAFETY: the call writes at most the slice's length.
    let n = unsafe { windows::Win32::System::SystemInformation::GetWindowsDirectoryW(Some(&mut dir)) } as usize;
    let fonts = PathBuf::from(String::from_utf16_lossy(&dir[..n.min(dir.len())])).join("Fonts");
    files.iter().map(|f| (fonts.join(f), 0)).collect()
}

/// Files that may have `c`, best first, from fontconfig: every Linux desktop has it, and it knows
/// the user's preferences.
#[cfg(target_os = "linux")]
fn candidates(c: char, bold: bool) -> Vec<(PathBuf, u32)> {
    let out = std::process::Command::new("fc-match").args(["--format=%{file}\n%{index}\n", &format!("sans:{}charset={:x}", if bold { "semibold:" } else { "" }, c as u32)]).output();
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
fn candidates(_: char, _: bool) -> Vec<(PathBuf, u32)> {
    Vec::new()
}

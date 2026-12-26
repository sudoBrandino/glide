//! Glide's colors, type and spacing in its own windows, in dark and light: gray surfaces, one blue for
//! what to do next, and the brand's colors for the mark and for good, attention and danger
//! (`brand/tokens.json`; a test compares them). Windows' own system colors while a contrast theme is on.

use egui::{Color32, Context, FontFamily, FontId, Id};

const fn c(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    /// A contrast theme: outlines instead of tints, no shadows.
    pub contrast: bool,
    /// The window itself.
    pub bg: Color32,
    /// Cards, fields, menus.
    pub surface: Color32,
    /// A card or button under the pointer; the selected row.
    pub subtle: Color32,
    /// A pressed button.
    pub elevated: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    /// Under white words: a button, a switch that is on.
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_press: Color32,
    /// Blue words, icons and lines on the window itself.
    pub accent_ink: Color32,
    /// The tint behind an icon or a chosen item.
    pub accent_muted: Color32,
    pub on_accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
}

/// The blue of the mark on a dark ground.
pub const MARK_DARK: Color32 = c(0x4F7DFF);

pub const DARK: Palette = Palette {
    dark: true,
    contrast: false,
    bg: c(0x0A0A0C),
    surface: c(0x131316),
    subtle: c(0x1B1B20),
    elevated: c(0x26262C),
    border: c(0x29292F),
    border_strong: c(0x3D3D47),
    text: c(0xF5F5F7),
    muted: c(0xA1A1AA),
    faint: c(0x8E8E98),
    accent: c(0x2E5BE3),
    accent_hover: c(0x3B68EE),
    accent_press: c(0x244BC4),
    accent_ink: c(0x6690FF),
    accent_muted: c(0x182140),
    on_accent: c(0xFFFFFF),
    success: c(0x22C55E),
    warning: c(0xF59E0B),
    danger: c(0xF87171),
};

pub const LIGHT: Palette = Palette {
    dark: false,
    contrast: false,
    bg: c(0xF7F7F8),
    surface: c(0xFFFFFF),
    subtle: c(0xF3F3F5),
    elevated: c(0xE8E8EC),
    border: c(0xDEDEE3),
    border_strong: c(0xB9B9C2),
    text: c(0x111114),
    muted: c(0x52525B),
    faint: c(0x63636D),
    accent: c(0x2450E0),
    accent_hover: c(0x3662F0),
    accent_press: c(0x1B3FB8),
    accent_ink: c(0x2450E0),
    accent_muted: c(0xE5ECFF),
    on_accent: c(0xFFFFFF),
    success: c(0x15803D),
    warning: c(0xB45309),
    danger: c(0xDC2626),
};

/// The system colors of a contrast theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contrast {
    pub window: Color32,
    pub text: Color32,
    pub disabled: Color32,
    pub highlight: Color32,
    pub highlight_text: Color32,
    pub link: Color32,
}

impl Palette {
    pub fn contrast(s: Contrast) -> Palette {
        Palette {
            dark: s.window.r() as u32 + s.window.g() as u32 + (s.window.b() as u32) < 384,
            contrast: true,
            bg: s.window,
            surface: s.window,
            subtle: s.window,
            elevated: s.window,
            border: s.text,
            border_strong: s.text,
            text: s.text,
            muted: s.text,
            faint: s.disabled,
            accent: s.highlight,
            accent_hover: s.highlight,
            accent_press: s.highlight,
            accent_ink: s.highlight,
            accent_muted: s.window,
            on_accent: s.highlight_text,
            success: s.text,
            warning: s.link,
            danger: s.link,
        }
    }

    /// Make this the palette of `ctx`, egui's own widgets included.
    pub fn install(self, ctx: &Context) {
        ctx.data_mut(|d| d.insert_temp(Id::NULL, self));
        ctx.all_styles_mut(|s| {
            let v = &mut s.visuals;
            v.dark_mode = self.dark;
            v.override_text_color = Some(self.text);
            v.weak_text_color = Some(self.faint);
            v.selection.bg_fill = if self.contrast { self.accent } else { self.accent.gamma_multiply(0.40) };
            v.selection.stroke.color = if self.contrast { self.on_accent } else { self.text };
            v.text_cursor.stroke = egui::Stroke::new(1.5, self.accent_ink);
            s.interaction.selectable_labels = false;
            s.spacing.item_spacing = egui::Vec2::ZERO;
            // A thin bar over the edge, wider under the pointer; nothing around it.
            s.spacing.scroll = egui::style::ScrollStyle {
                bar_width: 7.0,
                floating_width: 3.0,
                floating_allocated_width: 0.0,
                bar_outer_margin: 2.0,
                handle_min_length: 36.0,
                dormant_background_opacity: 0.0,
                active_background_opacity: 0.0,
                interact_background_opacity: 0.0,
                dormant_handle_opacity: 0.55,
                active_handle_opacity: 0.8,
                interact_handle_opacity: 1.0,
                fade: egui::style::ScrollFadeStyle { strength: 0.0, size: 0.0 },
                ..egui::style::ScrollStyle::floating()
            };
            for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] {
                w.fg_stroke.color = if self.contrast { self.text } else { self.border_strong };
                w.corner_radius = 4.0.into();
            }
        });
    }

    pub fn of(ctx: &Context) -> Palette {
        ctx.data(|d| d.get_temp(Id::NULL)).unwrap_or(DARK)
    }
}

pub const REGULAR: &str = "inter";
pub const SEMIBOLD: &str = "inter-semibold";
pub const DISPLAY: &str = "jakarta";
pub const MONO: &str = "mono";

/// The text styles. Nothing outside this list picks its own size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    /// A page's or a dialog's title.
    Title,
    Heading,
    /// "Glide" beside the mark.
    Wordmark,
    /// Above a group of rows.
    Group,
    /// A computer's name, a setting's name.
    Strong,
    Body,
    /// Buttons and small headings.
    Label,
    Caption,
    /// Keys, addresses to copy.
    Mono,
    /// A pairing code.
    Code,
}

impl Type {
    pub fn font(self) -> FontId {
        let (size, family) = match self {
            Type::Title => (24.0, DISPLAY),
            Type::Heading => (17.0, DISPLAY),
            Type::Wordmark => (20.0, DISPLAY),
            Type::Group => (12.0, SEMIBOLD),
            Type::Strong => (14.0, SEMIBOLD),
            Type::Body => (13.0, REGULAR),
            Type::Label => (13.0, SEMIBOLD),
            Type::Caption => (12.0, REGULAR),
            Type::Mono => (12.5, MONO),
            Type::Code => (34.0, MONO),
        };
        FontId::new(size, FontFamily::Name(family.into()))
    }
}

/// Corner radii: controls, cards, sheets.
pub const R_CONTROL: f32 = 8.0;
pub const R_CARD: f32 = 12.0;
pub const R_SHEET: f32 = 16.0;
/// Control height.
pub const H_CONTROL: f32 = 36.0;
/// Hover and state changes, in seconds (0 when Windows' animations are off, `Surface::motion`).
pub const FAST: f32 = 0.12;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brands_colors_are_its_tokens() {
        let t: serde_json::Value = serde_json::from_str(include_str!("../../../brand/tokens.json")).unwrap();
        for (name, p, mark) in [("dark", DARK, MARK_DARK), ("light", LIGHT, LIGHT.accent)] {
            for (token, color) in [("accent", mark), ("onAccent", p.on_accent), ("success", p.success), ("warning", p.warning), ("danger", p.danger)] {
                let hex = format!("#{:02X}{:02X}{:02X}", color.r(), color.g(), color.b());
                assert_eq!(t["colors"][name][token], hex.as_str(), "{name}.{token}");
            }
        }
    }

    /// The contrast of two colors, as WCAG counts it.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let light = |c: Color32| {
            let [r, g, b, _] = egui::Rgba::from(c).to_array();
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    /// Every pair of colors that words are drawn in reaches AA (4.5), and what isn't words 3.
    #[test]
    fn words_can_be_read() {
        for (name, p) in [("dark", DARK), ("light", LIGHT)] {
            for (i, blue) in [p.accent, p.accent_hover, p.accent_press].into_iter().enumerate() {
                assert!(contrast(p.on_accent, blue) >= 4.5, "{name}: white on blue {i}: {}", contrast(p.on_accent, blue));
            }
            for (i, ground) in [p.bg, p.surface, p.subtle].into_iter().enumerate() {
                for (what, ink) in [("text", p.text), ("muted", p.muted), ("faint", p.faint), ("blue", p.accent_ink), ("good", p.success)] {
                    assert!(contrast(ink, ground) >= 4.5, "{name}: {what} on ground {i}: {}", contrast(ink, ground));
                }
                assert!(contrast(p.accent, ground) >= 3.0, "{name}: a blue button on ground {i}");
            }
            for ink in [p.text, p.muted, p.faint] {
                assert!(contrast(ink, p.elevated) >= 4.5, "{name}: on what is chosen: {}", contrast(ink, p.elevated));
            }
        }
    }
}

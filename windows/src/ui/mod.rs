//! Glide's own windows, without any operating system in them (docs/design/UI_TOOLKIT.md): the look
//! ([`theme`], [`fonts`]) and one window's contents as pixels ([`surface`]). `win::ui_window` shows
//! them on Windows; a Linux window can show the same ones.

pub mod bidi;
pub mod caption;
pub mod computers;
pub mod fonts;
pub mod icons;
pub mod menu;
pub mod prompt;
pub mod raster;
pub mod session;
pub mod settings;
pub mod surface;
pub mod theme;
pub mod title;
pub mod updates;
pub mod widgets;

/// The system the pages run on: what they call this computer, and what they leave out because Glide
/// can't do it there (yet).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum System {
    #[default]
    Windows,
    Linux,
}

impl System {
    /// Why a computer would connect to this one instead, wherever that is offered.
    pub fn reverse_help(self) -> &'static str {
        match self {
            System::Windows => "Only needed when this PC can’t reach the other computer, but the other computer can reach this PC.",
            System::Linux => "Only needed when this computer can’t reach the other one, but the other one can reach this computer.",
        }
    }

    /// "This …".
    pub fn computer(self) -> &'static str {
        match self {
            System::Windows => "PC",
            System::Linux => "computer",
        }
    }
}

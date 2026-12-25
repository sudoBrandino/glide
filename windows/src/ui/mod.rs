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

//! Glide Windows viewer client.
//!
//! Platform-independent modules (`protocol`, `crypto`, `net`, `hid`, `annexb`, `bench`,
//! `latency`, `blockcode`)
//! build and test on any OS; the Windows-only decoder/renderer/UI live in `win`.

pub mod annexb;
pub mod audio;
pub mod bench;
pub mod blockcode;
pub mod clipboard;
pub mod cloud;
pub mod config;
pub mod connbar;
pub mod connections;
pub mod crypto;
pub mod displays;
pub mod files;
pub mod firewall;
pub mod handshake;
pub mod hid;
pub mod host;
pub mod hotkeys;
pub mod hud;
pub mod identity;
pub mod input;
pub mod latency;
pub mod menu_model;
pub mod net;
pub mod noise;
pub mod peers;
pub mod protocol;
#[cfg(any(windows, test))]
mod render_queue;
pub mod settings;
pub mod setup;
pub mod signin;
pub mod tailscale;
pub mod util;
pub mod version;
pub mod viewer_log;
#[cfg(any(windows, test))]
mod scanout;
#[cfg(any(windows, test))]
mod yuv;

#[cfg(test)]
mod fuzz_tests;
#[cfg(test)]
pub(crate) mod testhost;

#[cfg(any(windows, test))]
mod upload_layout;
#[cfg(windows)]
pub mod win;

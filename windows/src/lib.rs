//! Glide for Windows: one program, `Glide.exe`, in three roles (docs/design/ONE_APP.md §2): the
//! app (computer list, tray icon, Settings), viewer sessions (`--session`) and the host agent
//! (`--host-agent`). `dispatch` picks the role; `glide-client.exe` and `glide-host.exe` are small
//! forwarders (`forwarder`).
//!
//! Platform-independent modules (`protocol`, `crypto`, `net`, `hid`, `annexb`, `bench`,
//! `latency`, `blockcode`, `ipc`, `app_args`, `app_migrate`, `packaged`, `supervisor`)
//! build and test on any OS; the Windows-only decoder/renderer/UI live in `win`.

pub mod annexb;
pub mod app_args;
pub mod app_migrate;
pub mod audio;
pub mod bench;
pub mod blockcode;
pub mod clipboard;
pub mod cloud;
pub mod config;
pub mod connbar;
pub mod connections;
pub mod crypto;
pub mod dispatch;
pub mod displays;
pub mod files;
pub mod firewall;
pub mod forwarder;
pub mod handshake;
pub mod hid;
pub mod host;
pub mod host_main;
pub mod hotkeys;
pub mod hud;
pub mod identity;
pub mod input;
pub mod ipc;
pub mod latency;
pub mod menu_model;
pub mod net;
pub mod noise;
pub mod packaged;
pub mod paste;
#[cfg(test)]
mod paste_mock_tests;
pub mod peers;
pub mod protocol;
pub mod reverse;
pub mod seckey;
#[cfg(any(windows, test))]
mod held_picture;
#[cfg(any(windows, test))]
mod panel_pixels;
#[cfg(any(windows, test))]
mod render_queue;
pub mod session_log;
pub mod settings;
pub mod setup;
pub mod signin;
pub mod supervisor;
pub mod tailscale;
mod udp;
pub mod usb;
pub mod util;
pub mod version;
pub mod view_size;
pub mod viewer_log;
pub mod viewer_main;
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

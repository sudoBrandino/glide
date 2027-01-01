//! Glide for Windows: one program, `Glide.exe`, in three roles (docs/design/ONE_APP.md §2): the
//! app (computer list, tray icon, Settings), viewer sessions (`--session`) and the host agent
//! (`--host-agent`). `dispatch` picks the role; `glide-client.exe` and `glide-host.exe` are small
//! forwarders (`forwarder`).
//!
//! Platform-independent modules (`protocol`, `crypto`, `net`, `hid`, `annexb`, `bench`,
//! `latency`, `blockcode`, `ipc`, `app_args`, `app_migrate`, `packaged`, `supervisor`)
//! build and test on any OS; the Windows-only decoder/renderer/UI live in `win`.

/// Tells Windows to look for the libraries an exe is linked to in System32 only, not in its own
/// folder, which in a per-user install any program of the user's can write to (#129). For each
/// exe's `main.rs`. It covers only what the exe itself asks for: some of Windows' own libraries
/// look in the exe's folder first for what they need, even for one the exe is linked to as well if
/// they ask before it does, and the order varies. So don't link to a library that needs another
/// one outside `\KnownDlls`, as d3d11.dll does (`win::d3d::create_device`), but load it when it's
/// needed (docs/THREAT_MODEL.md, "Administrator approval on Windows").
///
/// It is the load configuration link.exe writes for `/DEPENDENTLOADFLAG:0x800` (build.rs, MSVC);
/// MinGW's linker, which builds the releases, has no such option but uses this symbol. CI checks
/// what the MinGW exes are linked to, and plants libraries beside them (tests/planted-dlls.ps1).
#[macro_export]
macro_rules! system32_imports {
    () => {
        #[cfg(all(windows, target_env = "gnu"))]
        #[used]
        #[no_mangle]
        #[allow(non_upper_case_globals)]
        pub static _load_config_used: ::windows::Win32::System::Diagnostics::Debug::IMAGE_LOAD_CONFIG_DIRECTORY64 = {
            use ::windows::Win32::System::{Diagnostics::Debug::IMAGE_LOAD_CONFIG_DIRECTORY64, LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32};
            // SAFETY: plain integers; zero means "not set" for each of them.
            let mut c: IMAGE_LOAD_CONFIG_DIRECTORY64 = unsafe { ::std::mem::zeroed() };
            c.Size = ::std::mem::size_of::<IMAGE_LOAD_CONFIG_DIRECTORY64>() as u32;
            c.DependentLoadFlags = LOAD_LIBRARY_SEARCH_SYSTEM32.0 as u16;
            c
        };
    };
}

pub mod annexb;
pub mod app_args;
pub mod app_migrate;
pub mod audio;
pub mod away;
pub mod bench;
pub mod bitrate;
pub mod blockcode;
pub mod clipboard;
pub mod cloud;
pub mod config;
pub mod connbar;
pub mod connections;
pub mod copied;
pub mod crypto;
mod cursor;
pub mod dates;
pub mod decoding;
pub mod direct_way;
pub mod dispatch;
pub mod displays;
pub mod drops;
pub mod files;
pub mod find_again;
pub mod firewall;
pub mod formatted;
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
pub mod licenses;
pub mod lock;
pub mod menu_model;
#[allow(dead_code)] // Signing has no caller yet.
mod mldsa;
#[allow(dead_code)] // No app loads the signing key yet.
mod own_key;
mod mlkem;
#[cfg(any(windows, target_os = "linux"))]
pub mod nearby;
pub mod net;
pub mod noise;
pub mod packaged;
pub mod pads;
pub mod paste;
#[cfg(test)]
mod paste_mock_tests;
#[cfg_attr(not(any(windows, all(target_os = "linux", feature = "linux-desktop"))), allow(dead_code))]
mod pace;
pub mod peer_identity;
pub mod peers;
pub mod pins;
pub mod pointer;
pub mod power;
pub mod protocol;
pub mod reverse;
pub mod seckey;
/// Unreleased (docs/PROTOCOL.md §10): see the module's notes.
#[cfg(any(test, feature = "secure-screens"))]
pub mod secure;
#[cfg(any(windows, test, all(target_os = "linux", feature = "linux-desktop")))]
#[cfg_attr(not(windows), allow(dead_code))] // what the Windows window reads
pub mod viewer;
#[cfg(any(windows, test, all(target_os = "linux", feature = "linux-desktop")))]
#[cfg_attr(target_os = "linux", allow(dead_code))]
mod held_picture;
#[cfg(any(windows, test, all(target_os = "linux", feature = "linux-desktop")))]
#[cfg_attr(target_os = "linux", allow(dead_code))] // the sharp layer's part
mod render_queue;
pub mod session_log;
pub mod settings;
pub mod setup;
pub mod signin;
pub mod supervisor;
pub mod tailscale;
mod test_input;
pub mod streams;
mod udp;
pub mod ui;
pub mod unacked;
pub mod update;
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
mod fuzz_feed;
#[cfg(test)]
mod fuzz_more;
#[cfg(test)]
mod fuzz_tests;
#[cfg(test)]
pub(crate) mod testhost;

#[cfg(any(windows, test))]
mod upload_layout;
#[cfg(target_os = "linux")]
pub mod linux;

/// The whole program, when it is built as a library: /usr/bin/glide of the .deb and the .rpm starts the one
/// that fits the system's FFmpeg (packaging/linux/any/starter.rs).
#[cfg(all(target_os = "linux", feature = "linux-desktop"))]
#[no_mangle]
pub extern "C" fn glide_main() -> ! {
    let code = dispatch::main(std::env::args().skip(1).collect());
    // `ExitCode` doesn't tell its number, only whether it is this one.
    let n = (0..=u8::MAX).find(|&n| code == std::process::ExitCode::from(n));
    std::process::exit(n.unwrap_or(1).into())
}
#[cfg(windows)]
pub mod win;

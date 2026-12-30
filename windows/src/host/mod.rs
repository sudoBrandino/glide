//! Glide **host** for Windows (`glide-host.exe`): the machine being controlled (docs/WINDOWS_HOST.md).
//!
//! The Noise responder side of docs/PROTOCOL.md. Platform-independent parts live here and are
//! unit-tested on any OS:
//! - `trust`: host.json (paired viewers, port), the pairing window and the two-party vote, the
//!   host identity file;
//! - `auth`: the host side of the handshake and auth phase (§1–§2) over a TCP stream, with
//!   rate limiting (§2.5), pre-auth deadlines and record caps;
//! - `stream`: decoding + validating viewer messages after authentication (§3);
//! - `input`: HID usage → Windows scancode, held-key tracking, wheel accumulation, absolute
//!   mouse mapping;
//! - `video`: capture/encode sizing (`ViewSize`), codec choice, bitrate, Annex-B helpers and
//!   cursor bitmap conversion;
//! - `session`: one streaming session over the platform's picture, input and cursor; `cursor`: what
//!   the viewer was told about the cursor (Linux);
//! - `agent_link`: the prompts and status the app shows for the host;
//! - `announce`: this computer's name in the local network, only while the pairing window is open;
//! - `audio`: captured sound → frames (§3.2); `clipboard`: what clipboard sync sends and applies;
//!   `files`: file transfer of one session (§6); `file_window` and `folders`: the folders here for the viewer (§15),
//!   and `person`: what this computer's person is told about that;
//! - `evdev`: HID usage → Linux key code;
//! - `power`: power commands and the privacy screen of a session (§12); `privacy`: when this computer's own
//!   screens are black;
//! - `screen`: what the host's screen shows (a prompt or lock screen the viewer can't use), and when
//!   the viewer is told (§3.7);
//! - `displays`: which display a session streams and what the viewer is told about it (§3.5);
//! - `pads`: the viewer's game controllers (§11); `pointer`: its touchscreen and pen (§3.10); `uinput`: the
//!   devices for both on Linux;
//! - `fit`: a screen that fits the viewer, for the length of a session (§3.3);
//! - `hdr`: HDR desktops (scRGB) → SDR: SDR white level, capture format choice, and a reference
//!   of the GPU tone-mapping math.
//!
//! The Windows-only pipeline (DXGI Desktop Duplication, D3D11 video processor, Media Foundation
//! encoder, SendInput, cursor polling) is in `host::win`, the Linux one (Wayland, FFmpeg) in
//! `host::linux`, built with the feature `linux-desktop`.

#[cfg(any(windows, target_os = "linux"))]
pub mod agent_link;
pub mod announce;
pub mod audio;
pub mod auth;
pub mod clipboard;
pub mod cursor;
pub mod displays;
pub mod evdev;
pub mod file_window;
pub mod files;
pub mod fit;
pub mod gate;
pub mod folders;
pub mod person;
pub mod hdr;
pub mod input;
pub mod lines;
pub mod microphone;
pub mod pads;
pub mod pointer;
#[cfg(all(target_os = "linux", feature = "linux-desktop"))]
pub mod linux;
pub mod power;
pub mod privacy;
pub mod screen;
pub mod session;
pub mod share;
pub mod sharp;
pub mod stream;
pub mod trust;
#[cfg(any(windows, test))]
pub mod typist;
#[cfg(target_os = "linux")]
pub mod uinput;
pub mod udp;
pub mod updates;
pub mod video;
pub mod video_log;

#[cfg(windows)]
pub mod win;

/// Default TCP port of this host (docs/WINDOWS_HOST.md: 7420 is the Windows viewer's). Linux has its
/// own, so the two systems of a dual-boot PC keep separate pins.
pub const DEFAULT_PORT: u16 = if cfg!(target_os = "linux") { 7422 } else { 7421 };

/// Locks this computer, for the privacy screen's second process ([`privacy::Curtain::lock`]).
pub fn lock_now(again: u32) {
    #[cfg(windows)]
    let r = win::power::try_lock(again).map_err(|e| win::hr(&e));
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    let r = linux::power::lock_after_crash(again);
    #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-desktop"))))]
    let r = Err::<(), _>(format!("not on this system ({again})"));
    if let Err(e) = r {
        log(&format!("this computer couldn't be locked: {e}"));
    }
}

/// The same process asks whether that worked ([`privacy::Curtain::locked`]).
pub fn locked_now() -> Option<bool> {
    #[cfg(windows)]
    return win::power::locked();
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    return linux::power::says_locked();
    #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-desktop"))))]
    None
}

/// And whether the lock screen is up ([`privacy::Curtain::lock_screen`]).
pub fn lock_screen_now() -> privacy::LockScreen {
    #[cfg(windows)]
    return win::power::lock_screen();
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    return linux::power::lock_screen();
    #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-desktop"))))]
    privacy::LockScreen::Unknown
}

/// And ends the black of a host that it had to end, where the system doesn't do that in time.
pub fn uncover_now() {
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    linux::curtain::plain_again();
}

/// One log line on stderr with a wall-clock time stamp (UTC, `HH:MM:SS.mmm`).
pub fn log(line: &str) {
    #[cfg(windows)]
    if crate::viewer_log::write_to_log(format_args!("{line}")) {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let ms = now.as_millis() as u64;
    let (h, m, s) = ((ms / 3_600_000) % 24, (ms / 60_000) % 60, (ms / 1000) % 60);
    eprintln!("{h:02}:{m:02}:{s:02}.{:03} {line}", ms % 1000);
}

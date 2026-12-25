//! Windows-only host pipeline: DXGI Desktop Duplication of the primary output (`capture`), HDR
//! desktops tone-mapped to SDR on the GPU (`tonemap`), GPU scaling + BGRA→NV12 with the D3D11
//! video processor (`convert`), a Media Foundation H.264/HEVC
//! encoder MFT (`encoder`), HEVC 4:4:4 on NVIDIA cards (`nvenc`) with a color conversion of its own (`yuv`), SendInput (`inject`), cursor polling (`cursor`), the link to the Glide
//! app that shows its prompts and status (`agent_link`), file transfer (`files`), the monitors' modes (`fit`), what the screen shows (`desktop`),
//! ending a screen saver (`saver`), sleep and shutting down (`power`), the privacy screen (`curtain`) and the per-session loop (`session`).
//!
//! Limits of a normal user process (see docs/WINDOWS_HOST.md): the secure desktop (UAC
//! prompts, the lock and sign-in screens) can be neither captured nor injected into. While it is
//! up, capture fails with access errors and SendInput is ignored; the host logs this, tells the
//! viewer (PROTOCOL.md §3.7) and keeps retrying, and the stream resumes when the normal desktop
//! returns.

pub mod capture;
pub mod clipboard;
pub mod convert;
pub mod curtain;
pub mod cursor;
pub mod desktop;
pub mod displays;
pub mod encoder;
pub mod files;
pub mod fit;
pub mod inject;
pub mod nvenc;
pub mod pads;
pub mod pointer;
pub mod power;
pub mod saver;
pub mod session;
#[cfg(test)]
mod sharp_tests;
pub mod sound;
pub mod tonemap;
pub mod yuv;

/// Per-monitor DPI awareness (v2), so every coordinate and size is in physical pixels.
pub fn set_dpi_awareness() {
    crate::win::set_dpi_awareness();
}

/// The computer name (ServerHello `host_name`).
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "Windows PC".into())
}

/// Format an HRESULT error for logs.
pub fn hr(e: &windows::core::Error) -> String {
    format!("{:#010x} {}", e.code().0 as u32, e.message())
}

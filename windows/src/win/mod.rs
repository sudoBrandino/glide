//! Windows-only: D3D11 + Media Foundation decode, renderer, window/input, probe.

pub mod adapters;
pub mod app;
pub mod approval;
pub mod audio;
pub mod microphone;
pub mod bench_decoder;
pub mod clipboard;
pub mod connections;
pub mod connbar;
pub mod console;
pub mod cursor;
pub mod d3d;
pub mod decoder;
pub mod decoders;
pub mod dpapi;
pub mod drop;
pub mod files;
pub mod firewall;
pub mod managed;
pub mod glide_app;
pub mod menu;
pub mod packaged;
pub mod pads;
pub mod paste;
pub mod paste_target;
pub mod pipe;
pub mod placement;
pub mod probe;
pub mod prompt;
pub mod render;
pub mod reverse;
pub mod scanout;
pub mod seckey;
pub mod seckey_prompt;
#[cfg(feature = "secure-screens")]
mod secure_screens;
pub mod session_link;
pub mod settings;
pub mod setup;
pub mod this_computer;
pub mod toast;
pub mod touch;
pub mod tray;
pub mod update;
pub mod usb;
pub mod usb_setup;
pub mod ui_window;
pub mod uimsg;
pub(crate) mod udp_wait;
mod views;

use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn set_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    // Normally already set by the manifest. Windows can also have fixed the process
    // default before we get here, so set the UI thread's context independently.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    use_physical_pixels();
}

/// For the lifetime of a Glide UI, capture or input thread. A new thread starts
/// with the process default, even if the thread that spawned it is per-monitor aware.
pub(crate) fn use_physical_pixels() {
    use windows::Win32::UI::HiDpi::*;
    // SAFETY: predefined contexts. A null return means this version of Windows
    // doesn't accept the context. UNAWARE (-1) is a valid previous context.
    unsafe {
        if SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).0.is_null() {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
        }
    }
}

/// A monitor's physical size in pixels (Per-Monitor-V2 aware: with NVIDIA DSR this is the DSR
/// desktop size, e.g. 3072x1728), its full rect and work area, and its refresh rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorInfo {
    pub handle: isize,
    pub w: u16,
    pub h: u16,
    pub fps: u8,
    pub rect: windows::Win32::Foundation::RECT,
    pub work: windows::Win32::Foundation::RECT,
}

pub fn monitor_info(hmon: HMONITOR) -> Option<MonitorInfo> {
    unsafe {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            return None;
        }
        let r = mi.monitorInfo.rcMonitor;
        let (w, h) = ((r.right - r.left).max(0), (r.bottom - r.top).max(0));
        if w == 0 || h == 0 {
            return None;
        }
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let fps = if EnumDisplaySettingsW(windows::core::PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            dm.dmDisplayFrequency.clamp(30, 240) as u8
        } else {
            60
        };
        Some(MonitorInfo {
            handle: hmon.0 as isize,
            w: w.min(65535) as u16,
            h: h.min(65535) as u16,
            fps,
            rect: r,
            work: mi.monitorInfo.rcWork,
        })
    }
}

/// The monitor under the mouse cursor (where the viewer window will open).
pub fn cursor_monitor() -> Option<MonitorInfo> {
    unsafe {
        let mut pt = windows::Win32::Foundation::POINT::default();
        let _ = GetCursorPos(&mut pt);
        monitor_info(MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY))
    }
}

/// (width, height, refresh-capped max_fps) of the monitor the viewer will open on (the one under
/// the cursor), in physical pixels. Falls back to the primary display, then 3840x2160@120 when
/// no display is available (e.g. SSH session 0).
pub fn display_info() -> (u16, u16, u8) {
    set_dpi_awareness();
    if let Some(m) = cursor_monitor() {
        return (m.w, m.h, m.fps);
    }
    unsafe {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm).as_bool() && dm.dmPelsWidth > 0 {
            let fps = dm.dmDisplayFrequency.clamp(30, 240) as u8;
            (dm.dmPelsWidth.min(65535) as u16, dm.dmPelsHeight.min(65535) as u16, fps)
        } else {
            let w = GetSystemMetrics(SM_CXSCREEN);
            let h = GetSystemMetrics(SM_CYSCREEN);
            if w > 0 && h > 0 { (w as u16, h as u16, 60) } else { (3840, 2160, 120) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::HiDpi::*;

    #[test]
    fn dpi_override_on_a_worker_thread() {
        // Only change a thread of our own, leaving the test runner's default alone.
        std::thread::spawn(|| unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
            use_physical_pixels();
            let context = GetThreadDpiAwarenessContext();
            assert_eq!(GetAwarenessFromDpiAwarenessContext(context), DPI_AWARENESS_PER_MONITOR_AWARE);
            if IsValidDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool() {
                assert!(AreDpiAwarenessContextsEqual(context, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool());
            }
        })
        .join()
        .unwrap();
    }
}

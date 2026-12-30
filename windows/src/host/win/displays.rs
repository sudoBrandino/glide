//! This PC's displays for the viewer's display picker (PROTOCOL.md §3.5): what GDI shows on the
//! desktop, with the monitors' names and EDID numbers from `QueryDisplayConfig`. Mirrored monitors
//! count as one display.

use super::capture::{active_paths, source_name, wstr};
use crate::host::displays::{distinct_names, stable_id};
use crate::host::input::PxRect;
use crate::protocol::{MacDisplay, DISPLAY_FLAG_BUILTIN, DISPLAY_FLAG_MAIN};
use windows::core::BOOL;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

/// `edidIdsValid` in `DISPLAYCONFIG_TARGET_DEVICE_NAME_FLAGS`.
const EDID_IDS_VALID: u32 = 1 << 2;

/// A monitor as GDI sees it.
#[derive(PartialEq)]
struct Monitor {
    handle: HMONITOR,
    /// `\\.\DISPLAYn`.
    device: String,
    rect: PxRect,
    primary: bool,
}

/// The displays as of the last `list`. Asking the monitors' names takes milliseconds, so it is done
/// again only when the desktop's arrangement changed or after `forget`.
#[derive(Default)]
pub struct Displays {
    listed: Vec<(MacDisplay, Monitor)>,
    stale: bool,
}

impl Displays {
    pub fn list(&mut self) -> Vec<MacDisplay> {
        let now = monitors();
        if self.stale || now.iter().ne(self.listed.iter().map(|(_, m)| m)) {
            self.listed = describe(now);
            self.stale = false;
        }
        self.listed.iter().map(|(d, _)| d.clone()).collect()
    }

    /// Something about a display may have changed that its place on the desktop doesn't show.
    pub fn forget(&mut self) {
        self.stale = true;
    }

    pub fn device(&self, id: u32) -> Option<String> {
        self.listed.iter().find(|(d, _)| d.id == id).map(|(_, m)| m.device.clone())
    }

    pub fn id(&self, device: &str) -> Option<u32> {
        self.listed.iter().find(|(_, m)| m.device.eq_ignore_ascii_case(device)).map(|(d, _)| d.id)
    }

    /// A GDI name can be reused, and moving a monitor needn't resize the duplication texture.
    /// Check the DXGI output against the same snapshot that supplied the viewer's ids.
    pub fn matches(&self, id: Option<u32>, device: &str, handle: HMONITOR, rect: PxRect) -> bool {
        let Some(id) = id else { return self.listed.is_empty() };
        self.listed.iter().any(|(d, m)| {
            d.id == id && m.handle == handle && m.rect == rect && m.device.eq_ignore_ascii_case(device)
        })
    }
}

fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn add(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let out = &mut *(out.0 as *mut Vec<Monitor>);
        let mut i = MONITORINFOEXW::default();
        i.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(m, &mut i as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            let r = i.monitorInfo.rcMonitor;
            let rect = PxRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
            out.push(Monitor { handle: m, device: wstr(&i.szDevice), rect, primary: i.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0 });
        }
        true.into()
    }
    let mut out: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut out as *mut Vec<Monitor> as isize));
    }
    out
}

fn describe(monitors: Vec<Monitor>) -> Vec<(MacDisplay, Monitor)> {
    let paths = active_paths().unwrap_or_default();
    let mut ids = Vec::new();
    let mut out: Vec<(MacDisplay, String)> = monitors
        .iter()
        .map(|m| {
            let path = paths.iter().find(|p| source_name(p).is_some_and(|n| n.eq_ignore_ascii_case(&m.device)));
            let (w, h) = (px(m.rect.width()), px(m.rect.height()));
            let mut d = MacDisplay {
                flags: if m.primary { DISPLAY_FLAG_MAIN } else { 0 },
                x: m.rect.left,
                y: m.rect.top,
                width: w,
                height: h,
                pixel_width: w,
                pixel_height: h,
                ..Default::default()
            };
            // What Windows calls this monitor on this connector.
            let mut id_path = m.device.clone();
            if let Some(p) = path {
                let r = p.targetInfo.refreshRate;
                d.refresh = (r.Numerator as u64 * 100 / r.Denominator.max(1) as u64).min(u16::MAX as u64) as u16;
                if let Some(t) = target(p) {
                    let device_path = wstr(&t.monitorDevicePath);
                    if !device_path.is_empty() {
                        id_path = device_path;
                    }
                    if unsafe { t.flags.Anonymous.value } & EDID_IDS_VALID != 0 {
                        // The EDID has the manufacturer in big-endian order.
                        d.vendor = t.edidManufactureId.swap_bytes() as u32;
                        d.model = t.edidProductCodeId as u32;
                    }
                    d.name = wstr(&t.monitorFriendlyDeviceName).trim().to_string();
                    if built_in(t.outputTechnology) {
                        d.flags |= DISPLAY_FLAG_BUILTIN;
                        if d.name.is_empty() {
                            d.name = "Built-in display".into();
                        }
                    }
                }
            }
            d.id = stable_id(&id_path, &ids);
            ids.push(d.id);
            (d, id_path)
        })
        .collect();
    distinct_names(&mut out);
    out.into_iter().map(|(d, _)| d).zip(monitors).collect()
}

fn px(v: i32) -> u16 {
    v.clamp(0, u16::MAX as i32) as u16
}

fn built_in(t: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> bool {
    [
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
    ]
    .contains(&t)
}

fn target(p: &DISPLAYCONFIG_PATH_INFO) -> Option<DISPLAYCONFIG_TARGET_DEVICE_NAME> {
    let mut t = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: p.targetInfo.adapterId,
            id: p.targetInfo.id,
        },
        ..Default::default()
    };
    (unsafe { DisplayConfigGetDeviceInfo(&mut t.header) } == 0).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_follows_the_monitor_when_its_name_or_position_changes() {
        let handle = HMONITOR(std::ptr::dangling_mut());
        let rect = PxRect { left: -1920, top: -300, right: 0, bottom: 780 };
        let device = r"\\.\DISPLAY2";
        let mut d = Displays::default();
        assert!(d.matches(None, device, handle, rect));
        assert!(!d.matches(Some(7), device, handle, rect));
        let monitor = Monitor { device: device.into(), handle, rect, primary: false };
        d.listed.push((MacDisplay { id: 7, ..Default::default() }, monitor));
        assert!(d.matches(Some(7), r"\\.\display2", handle, rect));
        assert!(!d.matches(None, device, handle, rect));
        assert!(!d.matches(Some(8), device, handle, rect));
        assert!(!d.matches(Some(7), r"\\.\DISPLAY1", handle, rect));
        assert!(!d.matches(Some(7), device, HMONITOR::default(), rect));
        let moved = PxRect { left: 1920, right: 3840, ..rect };
        d.listed[0].1.rect = moved;
        assert!(!d.matches(Some(7), device, handle, rect));
        assert!(d.matches(Some(7), device, handle, moved));
    }

    #[test]
    fn a_missing_dxgi_output_never_returns_the_primary() {
        assert!(super::super::capture::find_output(Some(r"\\.\GLIDE_MISSING_DISPLAY")).is_err());
    }

    /// On whatever PC runs this (CI has one virtual display).
    #[test]
    fn lists_this_pcs_displays() {
        crate::win::use_physical_pixels();
        let mut d = Displays::default();
        let list = d.list();
        println!("{list:#?}");
        if list.is_empty() {
            return; // no desktop in this session
        }
        assert_eq!(list.iter().filter(|d| d.flags & DISPLAY_FLAG_MAIN != 0).count(), 1);
        assert!(list.iter().all(|d| d.id != 0 && d.width > 0 && d.height > 0));
        for l in &list {
            assert_eq!(d.id(&d.device(l.id).unwrap()), Some(l.id));
        }
        d.forget();
        assert_eq!(d.list(), list, "the same ids every time");
    }
}

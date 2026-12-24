//! What this PC can decode (`decoding::Found`): tried out once, then remembered until something it
//! depends on changes.

use super::probe;
use crate::config;
use crate::decoding::{self, Found};
use std::sync::OnceLock;
use std::time::Instant;
use windows::core::{w, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1};
use windows::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;

/// As of the start of this process.
pub fn found() -> Found {
    static FOUND: OnceLock<Found> = OnceLock::new();
    *FOUND.get_or_init(|| {
        // On a worker thread: MF joins its thread to the MTA, and this runs on the UI thread at
        // startup, which must stay free to be an STA (file dialog, shell calls).
        std::thread::spawn(|| {
            let t = Instant::now();
            let test = || super::d3d::Gpu::new().ok().map(|gpu| probe::find(&gpu));
            let (found, new) = decoding::known_or(config::config_dir().as_deref(), &computer(), test);
            if crate::util::test_hook("GLIDE_CLAIM_HEVC").is_some() {
                return Found { hevc: true, hevc444: true, ..found };
            }
            crate::viewer_log!("decoders: {found:?}, {} in {} ms", if new { "tried" } else { "known" }, t.elapsed().as_millis());
            found
        })
        .join()
        .unwrap_or_default()
    })
}

/// How HEVC went (`decoding::hevc_went`), without waiting for the disk.
pub fn hevc_went(well: bool) {
    std::thread::spawn(move || decoding::hevc_went(config::config_dir().as_deref(), well));
}

/// What the answer depends on: Glide, Windows, the graphics cards with their drivers, the add-on.
fn computer() -> String {
    use crate::cloud::managed::{registry::RegSource, PolicySource};
    let windows = RegSource::hklm("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let mut s = format!("Glide {}, Windows {}.{}", crate::version::VERSION, crate::cloud::winhttp::os_version(), windows.dword("UBR").unwrap_or(0));
    unsafe {
        if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() {
            for a in (0..).map_while(|i| f.EnumAdapters1(i).ok()) {
                let Ok(d) = a.GetDesc1() else { continue };
                let driver = a.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0);
                s.push_str(&format!(", {:04x}:{:04x}:{:08x} {driver:x}", d.VendorId, d.DeviceId, d.SubSysId));
            }
        }
    }
    // The add-on from the Store, and the one that comes with some PCs.
    for family in [w!("Microsoft.HEVCVideoExtensions_8wekyb3d8bbwe"), w!("Microsoft.HEVCVideoExtension_8wekyb3d8bbwe")] {
        for p in packages(family) {
            s.push_str(", ");
            s.push_str(&p);
        }
    }
    s
}

/// The full names, with their versions, of the installed packages of a family.
fn packages(family: PCWSTR) -> Vec<String> {
    let (mut n, mut len) = (0u32, 0u32);
    // SAFETY: the first call only asks for the sizes, and the second gets buffers of those.
    unsafe {
        let _ = GetPackagesByPackageFamily(family, &mut n, None, &mut len, None);
        if n == 0 || len == 0 {
            return Vec::new();
        }
        let (mut names, mut text) = (vec![PWSTR::null(); n as usize], vec![0u16; len as usize]);
        if GetPackagesByPackageFamily(family, &mut n, Some(names.as_mut_ptr()), &mut len, Some(PWSTR(text.as_mut_ptr()))) != ERROR_SUCCESS {
            return Vec::new();
        }
        // Each name ends with a zero.
        text.split(|&c| c == 0).filter(|t| !t.is_empty()).map(String::from_utf16_lossy).collect()
    }
}

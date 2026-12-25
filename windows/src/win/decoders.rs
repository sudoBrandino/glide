//! What this PC can decode (`decoding::Found`): tried out once, then remembered until something it
//! depends on changes.

use super::d3d::{Gpu, MICROSOFT};
use super::probe;
use crate::config;
use crate::decoding::{self, Found, Part, Tried};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use windows::core::{w, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, DXGI_ADAPTER_DESC1};
use windows::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;

/// As of the last look.
static FOUND: Mutex<Option<Found>> = Mutex::new(None);
/// The last look left a doubt (`decoding::Answer`).
static DOUBT: AtomicBool = AtomicBool::new(false);

/// What works. The first call tries it, unless it is known from before.
pub fn found() -> Found {
    *FOUND.lock().unwrap().get_or_insert_with(|| {
        // On a worker thread: MF joins its thread to the MTA, and this runs on the UI thread at
        // startup, which must stay free to be an STA (file dialog, shell calls).
        std::thread::spawn(look).join().unwrap_or_default()
    })
}

/// What is known by now, without trying: what failed in sessions may count again, or not any more.
pub fn known() -> Found {
    match decoding::known(config::config_dir().as_deref(), &computer(), SystemTime::now()) {
        Some(f) => *FOUND.lock().unwrap().insert(f),
        None => found(),
    }
}

/// On another graphics card, or later. Not for the UI thread (see `found`).
pub fn look_again() -> Found {
    let f = look();
    *FOUND.lock().unwrap().insert(f)
}

/// If the first look left a doubt: looks again soon, whenever this PC is `idle`, and says what it `found`.
pub fn settle_doubt(idle: impl Fn() -> bool + Send + 'static, found: impl Fn(Found) + Send + 'static) {
    if !DOUBT.load(Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(move || {
        let mut wait = Duration::from_secs(30);
        while DOUBT.load(Ordering::Relaxed) {
            std::thread::sleep(wait);
            if idle() {
                found(look_again());
                wait = (wait * 4).min(Duration::from_secs(3600));
            }
        }
    });
}

fn look() -> Found {
    let t = Instant::now();
    let a = decoding::known_or(config::config_dir().as_deref(), &computer(), SystemTime::now(), test);
    DOUBT.store(a.doubt, Ordering::Relaxed);
    let how = if a.new { "tried" } else { "known" };
    let doubt = if a.doubt { "; not sure, so it is tried again" } else { "" };
    crate::viewer_log!("decoders: {:?}, {how} in {} ms{doubt}", a.found, t.elapsed().as_millis());
    a.found
}

fn test() -> Option<Tried> {
    // If the driver restarts meanwhile, what was tried says nothing.
    (0..2).find_map(|_| {
        let gpu = Gpu::new().ok()?;
        let mut tried = probe::find(&gpu);
        if crate::util::test_hook("GLIDE_CLAIM_HEVC").is_some() {
            (tried.found.hevc, tried.found.hevc444) = (true, true);
        }
        unsafe { gpu.device.GetDeviceRemovedReason() }.is_ok().then_some(tried)
    })
}

/// How these parts did in a session (`decoding::went`), without waiting for the disk.
pub fn went(parts: Vec<Part>, failures: u32) {
    std::thread::spawn(move || {
        for p in parts {
            decoding::went(config::config_dir().as_deref(), p, failures, SystemTime::now());
        }
    });
}

/// The graphics cards with the versions of their drivers, the one in use first.
fn cards() -> Vec<(DXGI_ADAPTER_DESC1, i64)> {
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return Vec::new() };
        let all = (0..).map_while(|i| f.EnumAdapters1(i).ok());
        all.filter_map(|a| Some((a.GetDesc1().ok()?, a.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0)))).collect()
    }
}

/// There is a graphics card, even if it can't be used right now.
pub fn has_card() -> bool {
    cards().iter().any(|(d, _)| d.VendorId != MICROSOFT)
}

/// What the answer depends on: Glide, Windows, the graphics cards with their drivers, the add-on.
fn computer() -> String {
    use crate::cloud::managed::{registry::RegSource, PolicySource};
    let windows = RegSource::hklm("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let mut s = format!("Glide {}, Windows {}.{}", crate::version::VERSION, crate::cloud::winhttp::os_version(), windows.dword("UBR").unwrap_or(0));
    for (d, driver) in cards() {
        s.push_str(&format!(", {:04x}:{:04x}:{:08x} {driver:x}", d.VendorId, d.DeviceId, d.SubSysId));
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

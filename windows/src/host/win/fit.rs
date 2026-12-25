//! A PC's monitors for `host::fit`: their modes, scale, HDR, places and the windows on them.
//!
//! - A mode is set without saving it, so Windows itself goes back to the user's after a restart or a
//!   sign-out, whatever happens to Glide.
//! - Putting back starts with exactly that: the settings Windows has saved. Only if those aren't what
//!   there was before the switch, the arrangement written down before is set.
//! - Windows has no documented way to set one monitor's scale. `SCALE_GET` and `SCALE_SET` are what
//!   its own Settings use; steps are counted from the scale Windows recommends for the monitor.

use super::capture::{active_paths, source_name, wstr};
use crate::host::fit::switch::{Desk, Monitor, Window};
use crate::host::fit::{Mode, SCALE_1};
use serde_json::{json, Value};
use std::mem::{size_of, zeroed};
use std::time::Duration;
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HWND, LPARAM, LUID, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::*;

const SCALE_GET: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(-3);
const SCALE_SET: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(-4);
/// Windows' scales, in percent.
const STEPS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];
/// More monitors than any PC has.
const MAX_PATHS: usize = 128;
/// Windows that are looked after.
const MAX_WINDOWS: usize = 500;

#[repr(C)]
struct ScaleGet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    /// Steps from the recommended one.
    min: i32,
    now: i32,
    max: i32,
}

#[repr(C)]
struct ScaleSet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    to: i32,
}

fn header<T>(what: DISPLAYCONFIG_DEVICE_INFO_TYPE, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: what, size: size_of::<T>() as u32, adapterId: adapter, id }
}

/// The scales a monitor can have, in percent, and which one it has.
fn scale_steps(min: i32, now: i32, max: i32) -> Option<(&'static [u32], usize)> {
    // The recommended scale is as far from the first one as `min` says.
    let recommended = usize::try_from(min.checked_neg()?).ok()?;
    let last = recommended.checked_add_signed(max as isize)?;
    let now = recommended.checked_add_signed(now.clamp(min, max.max(min)) as isize)?;
    Some((STEPS.get(..=last)?, now)).filter(|(s, n)| *n < s.len())
}

fn scale_of(p: &DISPLAYCONFIG_PATH_INFO) -> Option<(&'static [u32], usize)> {
    let mut g = ScaleGet { header: header::<ScaleGet>(SCALE_GET, p.sourceInfo.adapterId, p.sourceInfo.id), min: 0, now: 0, max: 0 };
    // SAFETY: the packet has the size its header says.
    (unsafe { DisplayConfigGetDeviceInfo(&mut g.header) } == 0).then_some(())?;
    scale_steps(g.min, g.now, g.max)
}

/// The monitor's path on this connector of this PC.
fn monitor_path(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut t = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, p.targetInfo.adapterId, p.targetInfo.id),
        ..Default::default()
    };
    // SAFETY: as in `scale_of`.
    (unsafe { DisplayConfigGetDeviceInfo(&mut t.header) } == 0).then(|| wstr(&t.monitorDevicePath)).filter(|s| !s.is_empty())
}

fn hdr_of(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
    let mut c = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
        header: header::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, p.targetInfo.adapterId, p.targetInfo.id),
        ..Default::default()
    };
    const ENABLED: u32 = 1 << 1;
    // SAFETY: as in `scale_of`; every bit pattern of the union is a number.
    unsafe { DisplayConfigGetDeviceInfo(&mut c.header) == 0 && c.Anonymous.value & ENABLED != 0 }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn devmode(device: &str, n: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let mut m = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    let w = wide(device);
    // SAFETY: `m` says its size, `w` ends with 0 and lives through the call.
    unsafe { EnumDisplaySettingsExW(PCWSTR(w.as_ptr()), n, &mut m, ENUM_DISPLAY_SETTINGS_FLAGS(0)) }.as_bool().then_some(m)
}

/// Every mode the monitor and the graphics card have in common, without interlaced ones.
fn devmodes(device: &str) -> Vec<DEVMODEW> {
    // SAFETY: the display members of the union are what a display's DEVMODE has.
    let progressive = |m: &DEVMODEW| unsafe { m.Anonymous2.dmDisplayFlags } & DM_INTERLACED.0 == 0;
    (0..10_000).map_while(|n| devmode(device, ENUM_DISPLAY_SETTINGS_MODE(n))).filter(|m| m.dmBitsPerPel == 32 && progressive(m)).collect()
}

fn mode_of(m: &DEVMODEW) -> Mode {
    // 0 and 1 stand for "the default".
    Mode { w: m.dmPelsWidth, h: m.dmPelsHeight, mhz: if m.dmDisplayFrequency > 1 { m.dmDisplayFrequency * 1000 } else { 0 } }
}

fn changed(r: DISP_CHANGE) -> Result<(), String> {
    match r {
        DISP_CHANGE_SUCCESSFUL => Ok(()),
        r => Err(format!("Windows refused the mode (DISP_CHANGE {})", r.0)),
    }
}

fn path_of(device: &str) -> Result<DISPLAYCONFIG_PATH_INFO, String> {
    let all = active_paths().ok_or("the monitors can't be read")?;
    all.into_iter().find(|p| source_name(p).is_some_and(|n| n.eq_ignore_ascii_case(device))).ok_or("the monitor is gone".into())
}

/// All active paths and their modes.
fn config() -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    for _ in 0..4 {
        let (mut np, mut nm) = (0u32, 0u32);
        // SAFETY: the arrays have the lengths that are passed.
        unsafe {
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            match QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) {
                ERROR_SUCCESS => {
                    paths.truncate(np as usize);
                    modes.truncate(nm as usize);
                    return Some((paths, modes));
                }
                ERROR_INSUFFICIENT_BUFFER => continue,
                _ => return None,
            }
        }
    }
    None
}

/// Plain structures of numbers, as text for the file.
trait Plain: Copy {}
impl Plain for DISPLAYCONFIG_PATH_INFO {}
impl Plain for DISPLAYCONFIG_MODE_INFO {}

fn to_text<T: Plain>(v: &[T]) -> String {
    // SAFETY: `T` is made of numbers, and the length is that of the slice.
    let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of_val(v)) };
    crate::util::hex(bytes)
}

fn from_text<T: Plain>(s: &str) -> Option<Vec<T>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = crate::util::unhex(s);
    let n = bytes.len() / size_of::<T>();
    if n == 0 || n > MAX_PATHS || !bytes.len().is_multiple_of(size_of::<T>()) {
        return None;
    }
    // SAFETY: every bit pattern is a valid `T`, and there are enough bytes for each one read.
    Some((0..n).map(|i| unsafe { bytes.as_ptr().cast::<T>().add(i).read_unaligned() }).collect())
}

/// What the user sees of a configuration: every desktop's size and place, and every signal.
fn visible(modes: &[DISPLAYCONFIG_MODE_INFO]) -> Vec<(u32, u32, [i64; 4])> {
    let mut v: Vec<_> = modes
        .iter()
        .map(|m| {
            // SAFETY: `infoType` says which member of the union it is.
            let what = unsafe {
                if m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                    let s = m.Anonymous.sourceMode;
                    [s.width as i64, s.height as i64, s.position.x as i64, s.position.y as i64]
                } else {
                    let t = m.Anonymous.targetMode.targetVideoSignalInfo;
                    let hz = t.vSyncFreq.Numerator as i64 * 1000 / t.vSyncFreq.Denominator.max(1) as i64;
                    [t.activeSize.cx as i64, t.activeSize.cy as i64, hz, 0]
                }
            };
            (m.infoType.0 as u32, m.id, what)
        })
        .collect();
    v.sort();
    v
}

pub struct Pc;

impl Desk for Pc {
    fn monitors(&mut self) -> Vec<Monitor> {
        active_paths()
            .unwrap_or_default()
            .iter()
            .filter_map(|p| {
                let device = source_name(p)?;
                let m = devmode(&device, ENUM_CURRENT_SETTINGS)?;
                // SAFETY: the display members of the union are what a display's DEVMODE has.
                let at = unsafe { m.Anonymous1.Anonymous2.dmPosition };
                let scale = scale_of(p).map_or(100, |(s, n)| s[n]);
                Some(Monitor { id: monitor_path(p).unwrap_or_else(|| device.clone()), mode: mode_of(&m), at: (at.x, at.y), scale: percent(scale), hdr: hdr_of(p), device })
            })
            .collect()
    }

    fn modes(&mut self, device: &str) -> Vec<Mode> {
        let mut v: Vec<Mode> = devmodes(device).iter().map(mode_of).collect();
        v.sort_by_key(|m| (m.w, m.h, m.mhz));
        v.dedup();
        v
    }

    fn scales(&mut self, device: &str) -> Vec<u32> {
        path_of(device).ok().and_then(|p| scale_of(&p)).map(|(s, _)| s.iter().map(|s| percent(*s)).collect()).unwrap_or_default()
    }

    fn set_mode(&mut self, device: &str, mode: &Mode) -> Result<(), String> {
        let m = devmodes(device).into_iter().filter(|m| mode_of(m).same_size(mode)).min_by_key(|m| mode_of(m).mhz.abs_diff(mode.mhz));
        let mut m = m.ok_or("the monitor doesn't have this mode any more")?;
        m.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY | DM_DISPLAYORIENTATION;
        let w = wide(device);
        // SAFETY: `m` comes from Windows and says its size; `w` ends with 0. Both live through the calls.
        let set = |flags| changed(unsafe { ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), Some(&m), None, flags, None) });
        set(CDS_TEST)?;
        // Not saved (`CDS_UPDATEREGISTRY`): it ends with the Windows session.
        set(CDS_TYPE(0))
    }

    fn own_mode(&mut self, device: &str) -> Result<(), String> {
        let w = wide(device);
        // SAFETY: no mode = the saved one; `w` ends with 0 and lives through the call.
        changed(unsafe { ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), None, None, CDS_TYPE(0), None) })
    }

    fn set_scale(&mut self, device: &str, scale: u32) -> Result<(), String> {
        let p = path_of(device)?;
        let mut g = ScaleGet { header: header::<ScaleGet>(SCALE_GET, p.sourceInfo.adapterId, p.sourceInfo.id), min: 0, now: 0, max: 0 };
        // SAFETY: as in `scale_of`.
        if unsafe { DisplayConfigGetDeviceInfo(&mut g.header) } != 0 {
            return Err("Windows doesn't tell the scale".into());
        }
        let steps = scale_steps(g.min, g.now, g.max).ok_or("Windows has other scales than Glide knows")?.0;
        let n = steps.iter().position(|s| percent(*s) == scale).ok_or("the monitor can't have this scale")?;
        let s = ScaleSet { header: header::<ScaleSet>(SCALE_SET, p.sourceInfo.adapterId, p.sourceInfo.id), to: n as i32 + g.min };
        // SAFETY: as in `scale_of`.
        match unsafe { DisplayConfigSetDeviceInfo(&s.header) } {
            0 => Ok(()),
            e => Err(format!("Windows refused the scale (error {e})")),
        }
    }

    fn set_hdr(&mut self, device: &str, on: bool) -> Result<(), String> {
        let p = path_of(device)?;
        let s = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE {
            header: header::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>(DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, p.targetInfo.adapterId, p.targetInfo.id),
            Anonymous: DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE_0 { value: on as u32 },
        };
        // SAFETY: as in `scale_of`.
        match unsafe { DisplayConfigSetDeviceInfo(&s.header) } {
            0 => Ok(()),
            e => Err(format!("error {e}")),
        }
    }

    fn arrangement(&mut self) -> Value {
        config().map_or(Value::Null, |(p, m)| json!({"paths": to_text(&p), "modes": to_text(&m)}))
    }

    fn arrange(&mut self, a: &Value) -> Result<(), String> {
        let text = |k: &str| a[k].as_str().unwrap_or_default();
        let (Some(paths), Some(modes)) = (from_text::<DISPLAYCONFIG_PATH_INFO>(text("paths")), from_text::<DISPLAYCONFIG_MODE_INFO>(text("modes"))) else {
            return Err("nothing usable was written down".into());
        };
        let as_before = || config().is_some_and(|(_, now)| visible(&now) == visible(&modes));
        // SAFETY: no device and no mode = the saved settings of all monitors.
        let saved = changed(unsafe { ChangeDisplaySettingsExW(None, None, None, CDS_TYPE(0), None) });
        if saved.is_ok() && as_before() {
            return Ok(());
        }
        // SAFETY: the arrays live through the call; Windows checks what is in them.
        match unsafe { SetDisplayConfig(Some(&paths), Some(&modes), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG) } {
            0 => Ok(()),
            e => Err(format!("SetDisplayConfig: error {e}")),
        }
    }

    fn windows(&mut self) -> Vec<Window> {
        unsafe extern "system" fn add(h: HWND, out: LPARAM) -> BOOL {
            // SAFETY: `out` is the vector below, which lives through EnumWindows.
            let out = unsafe { &mut *(out.0 as *mut Vec<Window>) };
            out.extend(window(h));
            (out.len() < MAX_WINDOWS).into()
        }
        let mut out: Vec<Window> = Vec::new();
        // SAFETY: `add` gets the vector and is not called after this returns.
        let _ = unsafe { EnumWindows(Some(add), LPARAM(&mut out as *mut Vec<Window> as isize)) };
        out
    }

    fn place(&mut self, w: &Window) {
        let h = HWND(w.handle as usize as *mut _);
        // The handle may belong to another window by now.
        if window(h).is_none_or(|now| now.pid != w.pid) {
            return;
        }
        let show = SHOW_WINDOW_CMD(w.show as i32);
        // SAFETY: calls on another program's window; a handle that is gone makes them fail. They don't
        // wait for that program.
        unsafe {
            if show == SW_SHOWMINIMIZED || show == SW_SHOWMAXIMIZED {
                let [left, top, right, bottom] = w.normal;
                let p = WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as u32,
                    flags: WPF_ASYNCWINDOWPLACEMENT,
                    // Minimized without taking the focus.
                    showCmd: if show == SW_SHOWMINIMIZED { SW_SHOWMINNOACTIVE.0 as u32 } else { w.show },
                    rcNormalPosition: RECT { left, top, right, bottom },
                    ..Default::default()
                };
                let _ = SetWindowPlacement(h, &p);
            } else {
                // Not by its placement: for a window that is snapped to a side that is another place.
                let [x, y, r, b] = w.rect;
                let _ = SetWindowPos(h, None, x, y, r - x, b - y, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            }
        }
    }

    fn idle(&mut self) -> Duration {
        let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: `last` says its size.
        if !unsafe { GetLastInputInfo(&mut last) }.as_bool() {
            return Duration::MAX;
        }
        // Both start again at 0 after 49 days.
        Duration::from_millis(unsafe { GetTickCount() }.wrapping_sub(last.dwTime) as u64)
    }

    fn full_screen(&mut self) -> bool {
        // SAFETY: no arguments.
        match unsafe { SHQueryUserNotificationState() } {
            Ok(QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE) => true,
            // Glide's own black window counts as such a program as well, so look for a real one.
            Ok(_) if super::curtain::is_up() => {
                // SAFETY: no arguments.
                let front = unsafe { GetForegroundWindow() };
                window(front).is_some() && fills_a_monitor(front)
            }
            Ok(s) => s == QUNS_BUSY,
            Err(_) => false,
        }
    }
}

fn percent(p: u32) -> u32 {
    p * SCALE_1 / 100
}

/// All of its monitor and without a title bar. (A maximized window reaches beyond its monitor.)
fn fills_a_monitor(h: HWND) -> bool {
    // SAFETY: calls that only read, into variables of the right size. A handle that is gone makes them fail.
    unsafe {
        let (mut r, mut m) = (RECT::default(), MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() });
        if GetWindowRect(h, &mut r).is_err() || !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m).as_bool() {
            return false;
        }
        let all = m.rcMonitor;
        GetWindowLongPtrW(h, GWL_STYLE) as u32 & WS_CAPTION.0 != WS_CAPTION.0 && r.left <= all.left && r.top <= all.top && r.right >= all.right && r.bottom >= all.bottom
    }
}

/// `h`, if it is a window that the user sees as one and that isn't Glide's own.
fn window(h: HWND) -> Option<Window> {
    // SAFETY: calls that only read, into variables of the right size. A handle that is gone makes them fail.
    unsafe {
        if !IsWindowVisible(h).as_bool() || h == GetShellWindow() || GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return None;
        }
        // On another virtual desktop, or a store app that isn't running.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32);
        const BY_THE_APP: u32 = 1;
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if cloaked & BY_THE_APP != 0 || pid == 0 || pid == std::process::id() {
            return None;
        }
        let (mut r, mut p) = (RECT::default(), WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..zeroed() });
        GetWindowRect(h, &mut r).ok()?;
        GetWindowPlacement(h, &mut p).ok()?;
        let all = |r: RECT| [r.left, r.top, r.right, r.bottom];
        Some(Window { handle: h.0 as usize as u64, pid, rect: all(r), show: p.showCmd, normal: all(p.rcNormalPosition) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_are_counted_from_the_recommended_one() {
        // A 4K laptop: 250 % is recommended, 100 to 350 % possible, 200 % set.
        assert_eq!(scale_steps(-6, -2, 2), Some((&STEPS[..9], 4)));
        assert_eq!(scale_steps(0, 0, 0), Some((&STEPS[..1], 0)));
        // Windows can report a scale out of its own limits.
        assert_eq!(scale_steps(0, 3, 1), Some((&STEPS[..2], 1)));
        for bad in [(3, 0, 5), (0, 0, 40), (i32::MIN, 0, 0), (-2, 0, -5)] {
            assert_eq!(scale_steps(bad.0, bad.1, bad.2), None, "{bad:?}");
        }
    }

    #[test]
    fn a_configuration_survives_the_file() {
        let Some((paths, modes)) = config() else { return };
        if paths.is_empty() {
            return; // no desktop in this session
        }
        let back: Vec<DISPLAYCONFIG_MODE_INFO> = from_text(&to_text(&modes)).unwrap();
        assert_eq!(visible(&back), visible(&modes));
        assert_eq!(from_text::<DISPLAYCONFIG_PATH_INFO>(&to_text(&paths)).unwrap().len(), paths.len());
        assert!(["", "0", "00", "xy"].iter().all(|s| from_text::<DISPLAYCONFIG_PATH_INFO>(s).is_none()));
    }

    #[test]
    fn a_full_screen_window_fills_its_monitor() {
        // SAFETY: hidden windows of this test, closed again.
        unsafe {
            let (cx, cy) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            for (style, h, full) in [(WS_POPUP, cy, true), (WS_POPUP, cy - 1, false), (WS_OVERLAPPEDWINDOW, cy, false)] {
                let w = CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, style, 0, 0, cx, h, None, None, None, None).unwrap();
                assert_eq!(fills_a_monitor(w), full, "{style:?} {h}");
                DestroyWindow(w).unwrap();
            }
        }
        assert!(!fills_a_monitor(HWND::default()));
    }

    /// On whatever PC runs this: only reads.
    #[test]
    fn reads_this_pcs_monitors() {
        let mut pc = Pc;
        for m in pc.monitors() {
            let (modes, scales) = (pc.modes(&m.device), pc.scales(&m.device));
            println!("{m:?}: {} modes, scales {scales:?}, idle {:?}, full screen {}", modes.len(), pc.idle(), pc.full_screen());
            assert!(modes.iter().any(|x| x.same_size(&m.mode)), "{m:?} {modes:?}");
            assert!(scales.is_empty() || scales.contains(&m.scale));
        }
        println!("{} windows", pc.windows().len());
    }

    /// Switches the main monitor of the PC that runs it, and back. Only for a computer nobody needs:
    /// `cargo test --lib real_switch -- --ignored --nocapture`.
    #[test]
    #[ignore = "changes this PC's monitor for a few seconds"]
    fn a_real_switch_and_back() {
        use crate::host::fit::keeper::{Fitter, Undo};
        use crate::host::fit::{switch::Switch, Setting};
        let mut program = std::process::Command::new("charmap.exe").spawn().unwrap();
        let mine = |w: Vec<Window>| w.into_iter().filter(|w| w.pid == program.id()).collect::<Vec<_>>();
        // A busy PC takes its time to show the window, and the window to find its place.
        let since = std::time::Instant::now();
        while mine(Pc.windows()).is_empty() && since.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(200));
        }
        std::thread::sleep(Duration::from_secs(1));
        let mut s = Switch(Pc);
        let main = Pc.monitors().into_iter().find(|m| m.at == (0, 0)).expect("a monitor");
        let look = s.look(Some(&main.device)).unwrap();
        println!("{look:?}");
        // As far to the lower right as a smaller desktop doesn't reach.
        let mut w = mine(Pc.windows()).pop().expect("a window");
        let (cw, ch) = (w.rect[2] - w.rect[0], w.rect[3] - w.rect[1]);
        let (r, b) = (main.mode.w as i32, main.mode.h as i32 - 60);
        w.rect = [r - cw, b - ch, r, b];
        Pc.place(&w);
        std::thread::sleep(Duration::from_secs(1));
        let before = (Pc.monitors(), mine(Pc.windows()));
        println!("before: {before:?}");

        // A smaller mode moves the window. A larger one has room for a larger scale.
        let modes = Pc.modes(&main.device);
        let size = |m: &Mode| m.w * m.h;
        let smaller = modes.iter().filter(|m| m.w < main.mode.w && m.h < main.mode.h).max_by_key(|m| size(m));
        let larger = modes.iter().max_by_key(|m| size(m)).filter(|m| size(m) > size(&main.mode));
        assert!(smaller.or(larger).is_some(), "only one mode");
        for (mode, scale) in smaller.map(|m| (*m, main.scale)).into_iter().chain(larger.map(|m| (*m, percent(150)))) {
            let mut kept = s.save(Some(&main.device), &look).unwrap();
            s.switch(&mut kept, &Setting { mode, scale }).unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            s.settled(&mut kept);
            let now = (Pc.monitors(), mine(Pc.windows()));
            println!("switched to {mode:?}, {scale}: {now:?}, scales {:?}", Pc.scales(&main.device));
            let m = now.0.iter().find(|m| m.id == look.id).unwrap();
            assert!(m.mode.same_size(&mode) && Pc.scales(&main.device).contains(&m.scale));
            assert!(!Pc.scales(&main.device).contains(&scale) || m.scale == scale);
            assert!(s.ours(&kept));

            // As it comes back from the file.
            let mut kept = serde_json::from_str(&kept.to_string()).unwrap();
            assert_eq!(s.undo(&mut kept), Undo::Done);
            std::thread::sleep(Duration::from_millis(1500));
            let after = (Pc.monitors(), mine(Pc.windows()));
            println!("after: {after:?}");
            assert_eq!(after, before);
        }
        let _ = (program.kill(), program.wait());
    }
}

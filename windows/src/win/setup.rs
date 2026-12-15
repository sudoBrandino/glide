//! Windows shell helpers shared by the Glide app and its windows: shortcuts (.lnk), the HKCU Run
//! key, starting Glide.exe again, and the session Settings window's "Open Glide when I sign in".
//!
//! (Until 0.8 this was the viewer's setup dialog; the Glide app's main window and This computer
//! window replace it, see `win::glide_app`.)

use std::path::{Path, PathBuf};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ};
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const EXE_NAME: &str = "Glide.exe";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(super) fn appdata_path(rel: &str) -> Option<PathBuf> {
    std::env::var_os("APPDATA").filter(|s| !s.is_empty()).map(|a| PathBuf::from(a).join(rel))
}

/// Run `f` on a short-lived thread with its own STA COM apartment (the UI thread's apartment
/// model is the app's business; MF/WASAPI use MTA elsewhere).
fn with_com<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    std::thread::spawn(move || unsafe {
        let ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let r = f();
        if ok {
            CoUninitialize();
        }
        r
    })
    .join()
    .ok()
}

/// (target exe, arguments) of a .lnk file.
pub(super) fn read_shortcut(lnk: PathBuf) -> Option<(PathBuf, String)> {
    with_com(move || unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        pf.Load(PCWSTR(wide(&lnk.to_string_lossy()).as_ptr()), STGM_READ).ok()?;
        let mut path = [0u16; 1024];
        link.GetPath(&mut path, std::ptr::null_mut(), 0).ok()?;
        let mut args = [0u16; 1024];
        let _ = link.GetArguments(&mut args);
        let s = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]);
        let p = s(&path);
        (!p.is_empty()).then(|| (PathBuf::from(p), s(&args)))
    })
    .flatten()
}

/// Create (or overwrite) a .lnk to `target` with no arguments (the config says where to connect).
pub(super) fn write_shortcut(lnk: PathBuf, target: PathBuf) -> Result<(), String> {
    write_shortcut_with_args(lnk, target, String::new())
}

pub(super) fn write_shortcut_with_args(lnk: PathBuf, target: PathBuf, args: String) -> Result<(), String> {
    with_com(move || unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        link.SetPath(PCWSTR(wide(&target.to_string_lossy()).as_ptr())).map_err(|e| e.to_string())?;
        link.SetArguments(PCWSTR(wide(&args).as_ptr())).map_err(|e| e.to_string())?;
        if let Some(dir) = target.parent() {
            let _ = link.SetWorkingDirectory(PCWSTR(wide(&dir.to_string_lossy()).as_ptr()));
        }
        let description = if target.ends_with("glide-host.exe") {
            w!("Glide Host: control this PC from a Mac")
        } else if target.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Glide.exe")) {
            w!("Glide: control your Mac, and let your Mac control this PC")
        } else {
            w!("Glide viewer: control your Mac")
        };
        let _ = link.SetDescription(description);
        if let Some(dir) = lnk.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let pf: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        pf.Save(PCWSTR(wide(&lnk.to_string_lossy()).as_ptr()), true).map_err(|e| e.to_string())
    })
    .unwrap_or_else(|| Err("shortcut thread failed".into()))
}

pub(super) fn registry_string(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
    unsafe {
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_SUBKEY_WOW6464KEY;
        let mut len = 0;
        if RegGetValueW(root, key, name, flags, None, None, Some(&mut len)) != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u16; len as usize / 2];
        if RegGetValueW(root, key, name, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) != ERROR_SUCCESS {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]))
    }
}

/// A REG_DWORD value (64-bit registry view), or None.
pub(super) fn registry_dword(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<u32> {
    unsafe {
        let mut v = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        let flags = RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY;
        (RegGetValueW(root, key, name, flags, None, Some((&raw mut v).cast()), Some(&mut len)) == ERROR_SUCCESS).then_some(v)
    }
}

pub(super) fn remove_shortcut(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("can't remove {}: {e}", path.display())),
    }
}

/// Start `exe` with exactly these arguments (from its own folder).
pub(super) fn spawn_args(exe: &Path, args: &[String]) -> Result<(), String> {
    let mut c = std::process::Command::new(exe);
    c.args(args);
    super::console::no_parent_console(&mut c);
    // Not our stderr: when it is the viewer log, the new viewer opens the log itself
    // (timestamps, rotation) instead of writing raw lines into an inherited handle.
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    if let Some(d) = exe.parent() {
        c.current_dir(d);
    }
    c.spawn().map(|_| ()).map_err(|e| format!("can't start {}: {e}", exe.display()))
}

fn message(owner: Option<HWND>, text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    unsafe { MessageBoxW(owner, PCWSTR(t.as_ptr()), w!("Glide"), flags) }
}

pub fn show_config_warning(text: &str) {
    message(None, text, MB_OK | MB_ICONWARNING);
}

pub(super) fn current_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from(EXE_NAME))
}

/// The package's startup task, read once for a Settings window (None: not packaged).
pub(super) fn autostart_state() -> Option<crate::packaged::StartupState> {
    super::packaged::is_packaged().then(super::packaged::startup_task_state)
}

/// "Open Glide when I sign in" is on (config `open_at_signin`), or the MSI's machine-wide entry
/// starts Glide for everyone. In the package (`startup`: `autostart_state`), what the user turned
/// off in Task Manager or an organization set wins.
pub(super) fn autostart_on(startup: Option<crate::packaged::StartupState>) -> bool {
    use crate::packaged::StartupState as S;
    match startup {
        Some(S::EnabledByPolicy) => true,
        Some(S::DisabledByUser | S::DisabledByPolicy) => false,
        _ => machine_signin() || crate::config::Store::open(crate::config::config_dir()).0.config.open_at_signin == Some(true),
    }
}

/// The user can turn it on and off: everywhere except with the MSI's machine-wide entry, and in
/// the package when Windows decides (turned off in Task Manager, or by an organization).
pub(super) fn autostart_user_managed(startup: Option<crate::packaged::StartupState>) -> bool {
    !machine_signin() && startup.and_then(crate::packaged::startup_note).is_none()
}

/// The MSI's machine-wide entry, which starts another install (never the package).
fn machine_signin() -> bool {
    if super::packaged::is_packaged() {
        return false;
    }
    let name = wide(crate::app_migrate::RUN_VALUE);
    registry_string(HKEY_LOCAL_MACHINE, RUN_KEY, PCWSTR(name.as_ptr())).is_some()
}

/// Settings (in a session window) → "Open Glide when I sign in": the app's choice (see
/// `glide_app::save_open_at_signin`).
pub(super) fn set_autostart(on: bool, _exe: &Path) -> Result<(), String> {
    super::glide_app::save_open_at_signin(on)
}

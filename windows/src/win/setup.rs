//! The setup dialog (`IDD_SETUP` in res/glide.rc): everything a first start needs, without
//! PowerShell or a command line.
//!
//! - **Mac's address** + **Test** (TCP connect to its Glide port, in the background).
//! - **This PC's address**, for the Mac's own setup window when only Mac → PC connections work.
//! - **Let the Mac connect to this PC** (config `accept_incoming`; with an address the viewer
//!   dials *and* listens, see `app::both_round`) + **Allow in Windows Firewall**: one elevated
//!   PowerShell step (UAC shield) that removes Block rules for the exe and adds an Allow rule.
//! - **Start Glide when I sign in** (HKCU Run value, with `--startup`: it opens without connecting
//!   unless config `connect_at_signin`; see `crate::signin`).
//! - **Install Glide Viewer on this PC** when the exe runs from somewhere else (Downloads): copy to
//!   `%LOCALAPPDATA%\Glide` (or the folder the Start Menu shortcut points to), create the Start
//!   Menu shortcut, close an installed viewer that is running (asks first), start the installed
//!   copy. The source file is never deleted.
//!
//! It opens by itself at startup when nothing is set up or the exe isn't installed (`at_startup`),
//! and from the Glide menu / tray ("Set up…", `from_menu`; Connect there restarts the viewer).
//!
//! Test hooks (nobody to click; `test-hooks` builds only, see `util::test_hook`):
//! `GLIDE_SETUP_DUMP=x.bmp` saves a capture of the dialog, `GLIDE_SETUP_ANSWER=connect|cancel`
//! presses the button after ~0.5 s.

pub mod host;

use crate::config::{Config, Store};
use crate::setup::{self as logic, FirewallStatus};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{w, Interface, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RRF_RT_REG_EXPAND_SZ, RRF_SUBKEY_WOW6464KEY};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::Controls::{CheckDlgButton, IsDlgButtonChecked, BCM_SETSHIELD, BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::{IShellLinkW, ShellExecuteExW, ShellLink, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::*;

const IDD_SETUP: u16 = 103;
const IDC_SU_ICON: i32 = 1200;
const IDC_SU_ADDR: i32 = 1202;
const IDC_SU_TEST: i32 = 1203;
const IDC_SU_TEST_RESULT: i32 = 1204;
const IDC_SU_ACCEPT: i32 = 1205;
const IDC_SU_FIREWALL: i32 = 1206;
const IDC_SU_FW_STATUS: i32 = 1207;
const IDC_SU_THIS_PC: i32 = 1208;
const IDC_SU_AUTOSTART: i32 = 1209;
const IDC_SU_INSTALL: i32 = 1210;
const IDC_SU_INSTALL_NOTE: i32 = 1211;
const IDC_SU_HOST: i32 = 1213;

/// Background → dialog: Box<(generation, Result<text, text>)> of a Test.
const WM_SU_TESTED: u32 = WM_APP + 1;
/// Background → dialog: Box<Option<FirewallStatus>>.
const WM_SU_FIREWALL: u32 = WM_APP + 2;
/// Background → dialog: Box<crate::tailscale::Probe>.
const WM_SU_TAILSCALE: u32 = WM_APP + 3;
const HOOK_TIMER: usize = 1;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const EXE_NAME: &str = "glide-client.exe";
/// CREATE_NO_WINDOW: the firewall check's PowerShell never flashes a console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What `at_startup` decided.
pub enum Startup {
    /// Run the viewer (with the possibly updated config).
    Continue,
    /// The dialog was shown and the user clicked Connect: run the viewer and connect, even when
    /// it was started at sign-in (which otherwise opens disconnected).
    Connect,
    /// The installed copy was started: exit this process.
    Exit,
}

/// What the dialog starts with.
#[derive(Clone)]
struct Init {
    addr: String,
    accept: bool,
    autostart: bool,
    offer_install: bool,
    install_dir: PathBuf,
    exe: PathBuf,
    port: u16,
    /// Installed per machine (Program Files) or deployed by an organization (HKLM Glide policy):
    /// the installer owns the location, sign-in start and the firewall rule, so the dialog
    /// offers none of them.
    deployed: bool,
}

/// Installed per machine (the MSI, under Program Files) or the organization's Glide policy key
/// exists in HKLM.
pub(super) fn deployed() -> bool {
    msi_viewer().is_some_and(|path| logic::same_path(&path, &current_exe())) || logic::machine_installed(&current_exe(), |k| std::env::var(k).ok()) || crate::cloud::managed::registry::RegSource::machine_policy_exists()
}

/// What the user chose (Connect).
#[derive(Debug, Clone, PartialEq)]
struct Choice {
    host: Option<String>,
    accept: bool,
    autostart: bool,
    install: bool,
}

struct Ctx {
    init: Init,
    choice: RefCell<Option<Choice>>,
    /// Test generation: a late answer for an address that has since changed is ignored.
    test_gen: Cell<u64>,
    icons: RefCell<Vec<HICON>>,
    ts_probe: RefCell<crate::tailscale::Probe>,
    peer: Cell<Option<std::net::SocketAddr>>,
    firewall_gen: Cell<u64>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn appdata_path(rel: &str) -> Option<PathBuf> {
    std::env::var_os("APPDATA").filter(|s| !s.is_empty()).map(|a| PathBuf::from(a).join(rel))
}

/// Start Menu → Programs → "Glide Viewer.lnk".
fn start_menu_shortcut() -> Option<PathBuf> {
    appdata_path("Microsoft\\Windows\\Start Menu\\Programs").map(|d| d.join(logic::SHORTCUT_NAME))
}

/// The Startup folder's "Glide Viewer.lnk" (install.ps1's sign-in shortcut).
fn startup_shortcut() -> Option<PathBuf> {
    appdata_path("Microsoft\\Windows\\Start Menu\\Programs\\Startup").map(|d| d.join(logic::SHORTCUT_NAME))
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
fn read_shortcut(lnk: PathBuf) -> Option<(PathBuf, String)> {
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
fn write_shortcut(lnk: PathBuf, target: PathBuf) -> Result<(), String> {
    write_shortcut_with_args(lnk, target, String::new())
}

fn write_shortcut_with_args(lnk: PathBuf, target: PathBuf, args: String) -> Result<(), String> {
    with_com(move || unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        link.SetPath(PCWSTR(wide(&target.to_string_lossy()).as_ptr())).map_err(|e| e.to_string())?;
        link.SetArguments(PCWSTR(wide(&args).as_ptr())).map_err(|e| e.to_string())?;
        if let Some(dir) = target.parent() {
            let _ = link.SetWorkingDirectory(PCWSTR(wide(&dir.to_string_lossy()).as_ptr()));
        }
        let description = if target.ends_with("glide-host.exe") { w!("Glide Host: control this PC from a Mac") } else { w!("Glide viewer: control your Mac") };
        let _ = link.SetDescription(description);
        if let Some(dir) = lnk.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let pf: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        pf.Save(PCWSTR(wide(&lnk.to_string_lossy()).as_ptr()), true).map_err(|e| e.to_string())
    })
    .unwrap_or_else(|| Err("shortcut thread failed".into()))
}

/// Where the viewer is installed: the folder the Start Menu shortcut points to (an earlier
/// install.ps1 or setup), else `%LOCALAPPDATA%\Glide`.
fn install_dir() -> PathBuf {
    if let Some((target, _)) = start_menu_shortcut().filter(|p| p.exists()).and_then(read_shortcut) {
        if let Some(d) = target.parent().filter(|d| d.join(EXE_NAME).exists()) {
            return d.to_path_buf();
        }
    }
    logic::default_install_dir(|k| std::env::var(k).ok()).unwrap_or_else(|| PathBuf::from("C:\\Glide"))
}

fn registry_string(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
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

fn msi_viewer() -> Option<PathBuf> {
    let dir = registry_string(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\Glide\\Installer"), w!("InstallDir"))?;
    let exe = PathBuf::from(dir).join(EXE_NAME);
    (exe.is_absolute() && exe.is_file()).then_some(exe)
}

fn run_value_get(root: HKEY) -> Option<String> {
    let name = wide(logic::RUN_VALUE);
    registry_string(root, RUN_KEY, PCWSTR(name.as_ptr()))
}

/// The MSI's own sign-in entry (its Autostart feature) is installed.
fn machine_signin() -> bool {
    run_value_get(HKEY_LOCAL_MACHINE).is_some()
}

/// A sign-in launch of an older per-user copy after the MSI was installed: true when this copy
/// should exit. With the MSI's Autostart feature the machine entry starts the MSI viewer, so
/// this launch is a duplicate. Without it (the default), the user's own start-at-sign-in choice
/// moves to the MSI viewer, which is started in this copy's place.
pub fn replaced_signin_launch(startup: bool) -> bool {
    if !startup {
        return false;
    }
    let Some(msi) = msi_viewer().filter(|msi| !logic::same_path(&current_exe(), msi)) else { return false };
    if machine_signin() {
        return true;
    }
    if let Err(e) = set_autostart(true, &msi) {
        crate::viewer_log!("setup: {e}");
        return false;
    }
    crate::viewer_log!("setup: sign-in entry now starts {}", msi.display());
    match spawn_args(&msi, &["--startup".to_string()]) {
        Ok(()) => true,
        Err(e) => {
            crate::viewer_log!("setup: {e}");
            false
        }
    }
}

fn delete_user_run() -> Result<(), String> {
    let name = wide(logic::RUN_VALUE);
    let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, PCWSTR(name.as_ptr())) };
    match result {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
        error => Err(format!("can't remove the sign-in entry ({})", windows::core::Error::from(error.to_hresult()))),
    }
}

fn remove_shortcut(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("can't remove {}: {e}", path.display())),
    }
}

/// Running as the MSI viewer: per-user sign-in entries for a viewer copy. With the MSI's own
/// entry they'd start a second viewer, so they go. Without it they are the user's only
/// start-at-sign-in choice, so they are pointed at this exe instead.
fn migrate_msi_signin(exe: &Path) {
    let machine = machine_signin();
    if let Some((target, _)) = run_value_get(HKEY_CURRENT_USER).as_deref().and_then(crate::signin::split_run_value) {
        let target = Path::new(&target);
        if machine && is_viewer_path(target) {
            match delete_user_run() {
                Ok(()) => crate::viewer_log!("setup: removed the per-user Glide Run entry"),
                Err(e) => crate::viewer_log!("setup: {e}"),
            }
        } else if !machine && is_viewer_path(target) && !logic::same_path(target, exe) {
            match set_autostart(true, exe) {
                Ok(()) => crate::viewer_log!("setup: sign-in entry now starts {}", exe.display()),
                Err(e) => crate::viewer_log!("setup: {e}"),
            }
        }
    }
    if let Some(link) = startup_shortcut().filter(|l| l.exists()) {
        if read_shortcut(link.clone()).is_some_and(|(target, _)| is_viewer_path(&target)) {
            // set_autostart writes the Run entry, then removes this shortcut.
            let r = if machine { remove_shortcut(&link) } else { set_autostart(true, exe) };
            match r {
                Ok(()) => crate::viewer_log!("setup: replaced per-user Startup shortcut {}", link.display()),
                Err(e) => crate::viewer_log!("setup: {e}"),
            }
        }
    }
    if let Some(link) = start_menu_shortcut().filter(|l| l.exists()) {
        if read_shortcut(link.clone()).is_some_and(|(target, _)| is_viewer_path(&target) && !logic::same_path(&target, exe)) {
            match remove_shortcut(&link) {
                Ok(()) => crate::viewer_log!("setup: removed per-user shortcut {}", link.display()),
                Err(e) => crate::viewer_log!("setup: {e}"),
            }
        }
    }
}

fn is_viewer_path(exe: &Path) -> bool {
    exe.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.eq_ignore_ascii_case(EXE_NAME))
}

/// Starts at sign-in now, from the MSI's Autostart feature or the user's own entry.
pub(super) fn autostart_on() -> bool {
    (is_msi_viewer() && machine_signin()) || run_value_get(HKEY_CURRENT_USER).is_some() || startup_shortcut().is_some_and(|p| p.exists())
}

/// The user can turn start-at-sign-in on and off: everywhere except an MSI viewer whose
/// Autostart feature is installed (the machine entry owns it; turning it off is the installer's job).
pub(super) fn autostart_user_managed() -> bool {
    !(is_msi_viewer() && machine_signin())
}

fn is_msi_viewer() -> bool {
    msi_viewer().is_some_and(|msi| logic::same_path(&msi, &current_exe()))
}

/// Update the registry first, then remove a legacy Startup shortcut.
pub(super) fn set_autostart(on: bool, exe: &Path) -> Result<(), String> {
    if on {
        let name = wide(logic::RUN_VALUE);
        let v = wide(&logic::run_value(exe));
        let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, PCWSTR(name.as_ptr()), REG_SZ.0, Some(v.as_ptr().cast()), (v.len() * 2) as u32) };
        if r != ERROR_SUCCESS {
            return Err(format!("can't write the sign-in entry ({})", windows::core::Error::from(r.to_hresult())));
        }
    } else {
        delete_user_run()?;
    }
    if let Some(path) = startup_shortcut() {
        remove_shortcut(&path)?;
    }
    Ok(())
}

/// At startup: a sign-in entry written before `--startup` existed (Run value, or an older
/// install.ps1's Startup shortcut) gets it, so sign-in opens without connecting. Only entries
/// that start this exe: an older copy elsewhere wouldn't know the flag (`signin` has the rules).
pub fn migrate_signin_entry() {
    let exe = current_exe();
    if is_msi_viewer() {
        migrate_msi_signin(&exe);
        return;
    }
    if deployed() {
        return;
    }
    if let Some(v) = run_value_get(HKEY_CURRENT_USER).and_then(|v| crate::signin::migrate_run_value(&v, &exe)) {
        let name = wide(logic::RUN_VALUE);
        let w = wide(&v);
        let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, PCWSTR(name.as_ptr()), REG_SZ.0, Some(w.as_ptr().cast()), (w.len() * 2) as u32) };
        if r == ERROR_SUCCESS {
            crate::viewer_log!("setup: sign-in entry now opens Glide without connecting ({v})");
        } else {
            crate::viewer_log!("setup: can't update the sign-in entry ({})", windows::core::Error::from(r.to_hresult()));
        }
    }
    let Some(lnk) = startup_shortcut().filter(|p| p.exists()) else { return };
    if let Some((target, args)) = read_shortcut(lnk.clone()) {
        if let Some(new_args) = crate::signin::migrate_shortcut_args(&target, &args, &exe) {
            match write_shortcut_with_args(lnk, target, new_args) {
                Ok(()) => crate::viewer_log!("setup: Startup shortcut now opens Glide without connecting"),
                Err(e) => crate::viewer_log!("setup: can't update the Startup shortcut: {e}"),
            }
        }
    }
}

fn message(owner: Option<HWND>, text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    unsafe { MessageBoxW(owner, PCWSTR(t.as_ptr()), w!("Glide — Set up"), flags) }
}

/// Other viewer windows (class GlideViewer) and their process ids.
fn other_viewers() -> Vec<(HWND, u32)> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<(HWND, u32)>);
        let mut class = [0u16; 32];
        let n = GetClassNameW(h, &mut class) as usize;
        if String::from_utf16_lossy(&class[..n]) == "GlideViewer" {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != std::process::id() {
                out.push((h, pid));
            }
        }
        TRUE
    }
    let mut out: Vec<(HWND, u32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// Copy this exe (and README/LICENSE beside it) into `dir`, write the Start Menu shortcut.
/// Closes a running viewer of another process first, after asking. Returns the installed exe.
fn install(owner: Option<HWND>, exe: &Path, dir: &Path) -> Result<PathBuf, String> {
    let others = other_viewers();
    if !others.is_empty() {
        let r = message(owner, "Glide Viewer is running. Close it and install this copy?", MB_OKCANCEL | MB_ICONQUESTION);
        if r != IDOK {
            return Err("cancelled: Glide Viewer is still running".into());
        }
        unsafe {
            let procs: Vec<HANDLE> = others.iter().filter_map(|(_, pid)| OpenProcess(PROCESS_SYNCHRONIZE, false, *pid).ok()).collect();
            for (h, _) in &others {
                let _ = PostMessageW(Some(*h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            for p in procs {
                let _ = WaitForSingleObject(p, 5000);
                let _ = CloseHandle(p);
            }
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    let dest = dir.join(EXE_NAME);
    // The old exe can stay locked for a moment after its process exits.
    let staging = dir.join(format!("glide-client.exe.{}.new", std::process::id()));
    let copy = || -> std::io::Result<()> {
        use std::fs::File;
        let mut input = File::open(exe)?;
        let mut output = File::options().write(true).create_new(true).open(&staging)?;
        let result = std::io::copy(&mut input, &mut output).and_then(|_| output.sync_all());
        drop(output);
        result?;
        let mut result = std::fs::rename(&staging, &dest);
        for _ in 0..19 {
            if result.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            result = std::fs::rename(&staging, &dest);
        }
        result
    };
    if let Err(e) = copy() {
        let _ = std::fs::remove_file(&staging);
        return Err(format!("can't copy to {}: {e}", dest.display()));
    }
    if let Some(src) = exe.parent() {
        for f in logic::EXTRA_FILES {
            if src.join(f).exists() {
                let _ = std::fs::copy(src.join(f), dir.join(f));
            }
        }
    }
    if let Some(lnk) = start_menu_shortcut() {
        if let Err(e) = write_shortcut(lnk, dest.clone()) {
            crate::viewer_log!("setup: Start Menu shortcut: {e}");
        }
    }
    crate::viewer_log!("setup: installed {} → {}", exe.display(), dest.display());
    Ok(dest)
}

/// A Start Menu shortcut with arguments (install.ps1 put the Mac's address or --listen there)
/// would override what the user just chose: point it at `exe` without arguments.
fn fix_shortcut_arguments(exe: &Path) {
    let Some(lnk) = start_menu_shortcut().filter(|p| p.exists()) else { return };
    if let Some((target, args)) = read_shortcut(lnk.clone()) {
        if !args.trim().is_empty() && logic::same_path(&target, exe) {
            if let Err(e) = write_shortcut(lnk, target) {
                crate::viewer_log!("setup: can't update the Start Menu shortcut: {e}");
            }
        }
    }
}

pub(super) fn spawn(exe: &Path) -> Result<(), String> {
    spawn_args(exe, &["--after-setup".to_string()])
}

/// Start `exe` with exactly these arguments (from its own folder).
pub(super) fn spawn_args(exe: &Path, args: &[String]) -> Result<(), String> {
    let mut c = std::process::Command::new(exe);
    c.args(args);
    // Not our stderr: when it is the viewer log, the new viewer opens the log itself
    // (timestamps, rotation) instead of writing raw lines into an inherited handle.
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    if let Some(d) = exe.parent() {
        c.current_dir(d);
    }
    c.spawn().map(|_| ()).map_err(|e| format!("can't start {}: {e}", exe.display()))
}

pub fn show_config_warning(text: &str) {
    message(None, text, MB_OK | MB_ICONWARNING);
}

pub(super) fn current_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from(EXE_NAME))
}

fn make_init(store: &Store) -> Init {
    let exe = current_exe();
    let dir = install_dir();
    let c = &store.config;
    let deployed = deployed();
    Init {
        addr: c.host.clone().unwrap_or_default(),
        accept: c.accept_incoming,
        autostart: autostart_on(),
        offer_install: !deployed && logic::offer_install(&exe, &dir, c.portable_exe.as_deref()),
        install_dir: dir,
        exe,
        port: c.listen_port,
        deployed,
    }
}

/// Install if asked, set start-at-sign-in, fix the shortcut. Returns the exe that runs from now
/// on, whether it is a newly installed copy (to be started), and the exe to remember as run in
/// place (declined the install). The config is saved separately (`save_choice`), so the store
/// isn't locked while dialogs are up.
fn apply(owner: Option<HWND>, init: &Init, ch: &Choice) -> (PathBuf, bool, Option<String>) {
    let mut exe = init.exe.clone();
    let mut installed = false;
    if ch.install {
        match install(owner, &init.exe, &init.install_dir) {
            Ok(p) => {
                exe = p;
                installed = true;
            }
            Err(e) => {
                message(owner, &format!("Glide could not be installed: {e}\n\nIt will run from where it is."), MB_OK | MB_ICONWARNING);
            }
        }
    }
    let portable = (init.offer_install && !installed).then(|| init.exe.to_string_lossy().into_owned());
    // Also when on: point it at a newly installed copy, and replace an install.ps1 Startup
    // shortcut (it may carry old arguments that would override the new settings). A per-machine
    // install leaves sign-in start to the installer.
    if !init.deployed && (ch.autostart != init.autostart || (ch.autostart && (installed || startup_shortcut().is_some_and(|p| p.exists())))) {
        if let Err(e) = set_autostart(ch.autostart, &exe) {
            message(owner, &format!("Start at sign-in: {e}"), MB_OK | MB_ICONWARNING);
        }
    }
    fix_shortcut_arguments(&exe);
    (exe, installed, portable)
}

fn save_choice(c: &mut Config, ch: &Choice, portable: Option<String>) {
    c.host = ch.host.clone();
    c.accept_incoming = ch.accept;
    // Right away, not on the next load: the Connections window and tray read the saved list
    // from this same live config.
    crate::connections::sync_from_host(c);
    if portable.is_some() {
        c.portable_exe = portable;
    }
}

/// At startup (no CLI target): show the dialog when nothing is set up, the exe isn't installed,
/// or `forced` (--setup). May install and start the installed copy.
pub fn at_startup(store: &mut Store, forced: bool) -> Startup {
    let init = make_init(store);
    if !forced && !store.config.needs_setup() && !init.offer_install {
        return Startup::Continue;
    }
    // Deployed by an organization (HKLM Glide policy): don't pop the LAN setup dialog by itself;
    // the organization's computers are in Connections… (Set up… stays in the menus).
    if !forced && crate::cloud::managed::registry::RegSource::machine_policy_exists() {
        return Startup::Continue;
    }
    let Some(ch) = run_dialog(None, init.clone()) else { return Startup::Continue };
    let (exe, installed, portable) = apply(None, &init, &ch);
    store.update(|c| save_choice(c, &ch, portable));
    if installed {
        match spawn(&exe) {
            Ok(()) => return Startup::Exit,
            Err(e) => {
                message(None, &e, MB_OK | MB_ICONWARNING);
            }
        }
    }
    Startup::Connect
}

/// "Set up…" (Glide menu / tray): Connect saves, then restarts the viewer with the new settings
/// (or starts the newly installed copy).
pub fn from_menu(hwnd: HWND) {
    let init = make_init(&super::app::store_snapshot());
    let Some(ch) = run_dialog(Some(hwnd), init.clone()) else { return };
    let before = (init.addr.trim().to_string(), init.accept);
    let (exe, installed, portable) = apply(Some(hwnd), &init, &ch);
    super::app::update_store(|c| save_choice(c, &ch, portable));
    let changed = before != (ch.host.clone().unwrap_or_default(), ch.accept);
    if installed || changed {
        match spawn(&exe) {
            Ok(()) => unsafe {
                let _ = DestroyWindow(hwnd);
            },
            Err(e) => {
                message(Some(hwnd), &e, MB_OK | MB_ICONWARNING);
            }
        }
    }
}

fn run_dialog(owner: Option<HWND>, init: Init) -> Option<Choice> {
    let mut ctx = Ctx {
        init, choice: RefCell::new(None), test_gen: Cell::new(0), icons: RefCell::new(Vec::new()),
        ts_probe: RefCell::new(crate::tailscale::Probe::NotInstalled), peer: Cell::new(None), firewall_gen: Cell::new(0),
    };
    let r = unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        DialogBoxParamW(Some(HINSTANCE(hinst.0)), PCWSTR(IDD_SETUP as usize as *const u16), owner, Some(dlg_proc), LPARAM(&mut ctx as *mut Ctx as isize))
    };
    unsafe {
        for i in ctx.icons.get_mut().drain(..) {
            let _ = DestroyIcon(i);
        }
    }
    if r == -1 {
        crate::viewer_log!("setup dialog unavailable: {}", windows::core::Error::from_thread());
        return None;
    }
    ctx.choice.into_inner()
}

unsafe fn ctx_of(h: HWND) -> Option<&'static Ctx> {
    let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Ctx;
    p.as_ref()
}

unsafe fn set_text(h: HWND, id: i32, s: &str) {
    let _ = SetDlgItemTextW(h, id, PCWSTR(wide(s).as_ptr()));
}

unsafe fn get_text(h: HWND, id: i32) -> String {
    let mut buf = [0u16; 512];
    let n = GetDlgItemTextW(h, id, &mut buf) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

unsafe fn checked(h: HWND, id: i32) -> bool {
    IsDlgButtonChecked(h, id) == BST_CHECKED.0
}

unsafe fn check(h: HWND, id: i32, on: bool) {
    let _ = CheckDlgButton(h, id, if on { BST_CHECKED } else { BST_UNCHECKED });
}

unsafe fn enable(h: HWND, id: i32, on: bool) {
    if let Ok(c) = GetDlgItem(Some(h), id) {
        let _ = EnableWindow(c, on);
    }
}

unsafe fn show(h: HWND, id: i32, on: bool) {
    if let Ok(c) = GetDlgItem(Some(h), id) {
        let _ = ShowWindow(c, if on { SW_SHOW } else { SW_HIDE });
    }
}

/// Hand `v` to a window's UI thread (see `uimsg`), or drop it if the window is gone.
fn post_box<T: Send + 'static>(h: isize, msg: u32, v: T) {
    super::uimsg::post(h, msg, v);
}

/// The exe the firewall rule must name: the installed copy if "Install" is ticked.
unsafe fn firewall_exe(h: HWND, ctx: &Ctx) -> PathBuf {
    if ctx.init.offer_install && checked(h, IDC_SU_INSTALL) {
        ctx.init.install_dir.join(EXE_NAME)
    } else {
        ctx.init.exe.clone()
    }
}

/// Windows PowerShell by its full path in the system folder, never through the search path (the
/// current or the exe's folder could hold a planted powershell.exe, and one call is elevated).
fn powershell_path() -> PathBuf {
    let mut buf = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let sys = if n > 0 && n < buf.len() { PathBuf::from(String::from_utf16_lossy(&buf[..n])) } else { PathBuf::from(r"C:\Windows\System32") };
    sys.join(r"WindowsPowerShell\v1.0\powershell.exe")
}

fn run_firewall_check(exe: &Path, port: u16) -> Option<FirewallStatus> {
    FirewallStatus::parse(&run_check(&logic::firewall_check_script(&exe.to_string_lossy(), port))?)
}

fn run_check(script: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    use std::io::Read;
    use std::process::Stdio;
    let mut child = std::process::Command::new(powershell_path())
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &logic::ps_encode(script)])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut text = String::new();
                child.stdout.take()?.take(1024).read_to_string(&mut text).ok()?;
                return Some(text);
            }
            Ok(Some(_)) => return None,
            Ok(None) if std::time::Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

unsafe fn start_firewall_check(h: HWND, ctx: &Ctx) {
    if ctx.init.deployed {
        return; // the installer manages the firewall rule
    }
    set_text(h, IDC_SU_FW_STATUS, "Checking Windows Firewall…");
    let exe = firewall_exe(h, ctx);
    let hh = h.0 as isize;
    let port = ctx.init.port;
    let generation = ctx.firewall_gen.get().wrapping_add(1);
    ctx.firewall_gen.set(generation);
    std::thread::spawn(move || post_box(hh, WM_SU_FIREWALL, (generation, run_firewall_check(&exe, port))));
}

unsafe fn elevate(h: HWND, script: &str) -> Result<isize, &'static str> {
    let params = wide(&format!("-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {}", logic::ps_encode(script)));
    let ps = wide(&powershell_path().to_string_lossy());
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: h,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(ps.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(e) = ShellExecuteExW(&mut sei) {
        return Err(if e.code() == ERROR_CANCELLED.to_hresult() { "Windows approval cancelled. No changes made." } else { "Could not start the firewall step." });
    }
    Ok(sei.hProcess.0 as isize)
}

fn wait_for_repair(proc: isize) -> bool {
    unsafe {
        let p = HANDLE(proc as *mut _);
        if p.is_invalid() { return false; }
        let mut code = 1;
        let ok = WaitForSingleObject(p, 60_000) == WAIT_OBJECT_0
            && windows::Win32::System::Threading::GetExitCodeProcess(p, &mut code).is_ok() && code == 0;
        let _ = CloseHandle(p);
        ok
    }
}

/// The elevated step (UAC prompt), then a fresh check once it has finished.
unsafe fn allow_in_firewall(h: HWND, ctx: &Ctx) {
    let exe = firewall_exe(h, ctx);
    let proc = match elevate(h, &logic::firewall_allow_script(&exe.to_string_lossy())) {
        Ok(proc) => proc,
        Err(err) => {
            set_text(h, IDC_SU_FW_STATUS, err);
            return;
        }
    };
    set_text(h, IDC_SU_FW_STATUS, "Updating Windows Firewall…");
    let hh = h.0 as isize;
    let port = ctx.init.port;
    let generation = ctx.firewall_gen.get().wrapping_add(1);
    ctx.firewall_gen.set(generation);
    std::thread::spawn(move || {
        wait_for_repair(proc);
        post_box(hh, WM_SU_FIREWALL, (generation, run_firewall_check(&exe, port)));
    });
}

unsafe fn start_test(h: HWND, ctx: &Ctx) {
    let addr = match logic::normalize_address(&get_text(h, IDC_SU_ADDR)) {
        Ok(a) => a,
        Err(e) => {
            set_text(h, IDC_SU_TEST_RESULT, &e);
            return;
        }
    };
    let gen = ctx.test_gen.get().wrapping_add(1);
    ctx.test_gen.set(gen);
    set_text(h, IDC_SU_TEST_RESULT, &format!("Trying {addr}…"));
    enable(h, IDC_SU_TEST, false);
    let hh = h.0 as isize;
    std::thread::spawn(move || {
        let result = logic::test_reachable(&addr, Duration::from_secs(3));
        let peer = result.as_ref().ok().copied();
        let message = match result {
            Ok(sa) => format!("The Mac answers on port {}. Click Connect.", sa.port()),
            Err(e) => format!("No answer from {addr} ({e}). The network may block PC → Mac connections: the Mac can still connect to this PC if you allow it below."),
        };
        post_box(hh, WM_SU_TESTED, (gen, message, peer));
    });
}

unsafe fn start_tailscale_probe(h: HWND) {
    // LAN mode off (organization policy): no tailnet address is offered or probed.
    if !super::managed::lan_allowed() {
        return;
    }
    let hh = h.0 as isize;
    std::thread::spawn(move || post_box(hh, WM_SU_TAILSCALE, crate::tailscale::probe()));
}

unsafe fn update_this_pc(h: HWND, ctx: &Ctx) {
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
    let lan_ip = logic::local_ipv4_toward(ctx.peer.get());
    let text = {
        let probe = ctx.ts_probe.borrow();
        let no_ts = crate::tailscale::Probe::NotInstalled;
        let probe = if super::managed::lan_allowed() { &*probe } else { &no_ts };
        let summary = crate::tailscale::format_this_pc_summary(probe, lan_ip, &name, None);
        if probe.status().is_some() || lan_ip.is_some() {
            format!("This PC's address: {summary}. If the Mac can't be reached from here, enter it in Glide Host's setup window on the Mac.")
        } else {
            "This PC's address: not connected to a network.".into()
        }
    };
    set_text(h, IDC_SU_THIS_PC, &text);
}

unsafe fn sync_enabled(h: HWND) {
    let accept = checked(h, IDC_SU_ACCEPT);
    enable(h, IDC_SU_FIREWALL, accept);
    enable(h, IDC_SU_FW_STATUS, accept);
}

unsafe extern "system" fn dlg_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(h, GWLP_USERDATA, lp.0);
            let ctx = &*(lp.0 as *const Ctx);
            let _ = SetWindowTextW(h, w!("Glide — Set up"));
            set_text(h, IDC_SU_ADDR, &ctx.init.addr);
            check(h, IDC_SU_ACCEPT, ctx.init.accept);
            check(h, IDC_SU_AUTOSTART, ctx.init.autostart);
            if ctx.init.offer_install {
                check(h, IDC_SU_INSTALL, true);
                set_text(
                    h,
                    IDC_SU_INSTALL_NOTE,
                    &format!("Copies it to {} and adds it to the Start menu. Running from {}.", ctx.init.install_dir.display(), ctx.init.exe.parent().map(|p| p.display().to_string()).unwrap_or_default()),
                );
            } else {
                show(h, IDC_SU_INSTALL, false);
                show(h, IDC_SU_INSTALL_NOTE, false);
            }
            if let Ok(b) = GetDlgItem(Some(h), IDC_SU_FIREWALL) {
                SendMessageW(b, BCM_SETSHIELD, Some(WPARAM(0)), Some(LPARAM(1)));
            }
            if ctx.init.deployed {
                // The installer owns sign-in start and the firewall rule.
                show(h, IDC_SU_AUTOSTART, false);
                show(h, IDC_SU_FIREWALL, false);
                show(h, IDC_SU_FW_STATUS, false);
            }
            let dpi = GetDpiForWindow(h).max(96);
            let big = GetSystemMetricsForDpi(SM_CXICON, dpi);
            let small = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
            if let Some(ib) = super::prompt::dialog_icons(h, big, small, &ctx.icons) {
                if let Ok(ic) = GetDlgItem(Some(h), IDC_SU_ICON) {
                    SendMessageW(ic, STM_SETICON, Some(WPARAM(ib.0 as usize)), None);
                }
            }
            update_this_pc(h, ctx);
            start_tailscale_probe(h);
            sync_enabled(h);
            start_firewall_check(h, ctx);
            if !ctx.init.addr.trim().is_empty() {
                start_test(h, ctx);
            }
            let _ = SetForegroundWindow(h);
            if crate::util::test_hook("GLIDE_SETUP_ANSWER").is_some() || crate::util::test_hook("GLIDE_SETUP_DUMP").is_some() {
                SetTimer(Some(h), HOOK_TIMER, 500, None);
            }
            // Focus the address box (return 0: we set the focus ourselves).
            if let Ok(e) = GetDlgItem(Some(h), IDC_SU_ADDR) {
                let _ = SetFocus(Some(e));
            }
            0
        }
        WM_TIMER if wp.0 == HOOK_TIMER => {
            let _ = KillTimer(Some(h), HOOK_TIMER);
            if let Some(p) = crate::util::test_hook("GLIDE_SETUP_DUMP") {
                match super::prompt::dump_window(h, &p) {
                    Ok((w, hh)) => crate::viewer_log!("setup: dumped {w}x{hh} dialog to {p}"),
                    Err(e) => crate::viewer_log!("setup: dump failed: {e}"),
                }
            }
            if let Some(a) = crate::util::test_hook("GLIDE_SETUP_ANSWER") {
                let id = if a.trim().eq_ignore_ascii_case("connect") { IDOK.0 } else { IDCANCEL.0 };
                let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(id as usize), LPARAM(0));
            }
            1
        }
        WM_DESTROY => {
            super::uimsg::discard(h);
            0
        }
        WM_SU_TESTED => {
            let Some((gen, message, peer)) = super::uimsg::take::<(u64, String, Option<std::net::SocketAddr>)>(h, WM_SU_TESTED) else { return 1 };
            if let Some(ctx) = ctx_of(h).filter(|ctx| ctx.test_gen.get() == gen) {
                ctx.peer.set(peer);
                enable(h, IDC_SU_TEST, true);
                set_text(h, IDC_SU_TEST_RESULT, &message);
                update_this_pc(h, ctx);
            }
            1
        }
        WM_SU_TAILSCALE => {
            let Some(probe) = super::uimsg::take::<crate::tailscale::Probe>(h, WM_SU_TAILSCALE) else { return 1 };
            if let Some(ctx) = ctx_of(h) {
                ctx.ts_probe.replace(probe);
                update_this_pc(h, ctx);
            }
            1
        }
        WM_SU_FIREWALL => {
            let Some((generation, st)) = super::uimsg::take::<(u64, Option<FirewallStatus>)>(h, WM_SU_FIREWALL) else { return 1 };
            if !ctx_of(h).is_some_and(|ctx| ctx.firewall_gen.get() == generation) {
                return 1;
            }
            set_text(
                h,
                IDC_SU_FW_STATUS,
                &match st {
                    Some(s) => s.describe(),
                    None => "Couldn't check Windows Firewall. If the Mac can't connect, click Allow.".into(),
                },
            );
            1
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            let code = ((wp.0 >> 16) & 0xFFFF) as u32;
            let Some(ctx) = ctx_of(h) else { return 0 };
            match id {
                IDC_SU_HOST => {
                    host::from_viewer(h);
                    1
                }
                IDC_SU_TEST => {
                    start_test(h, ctx);
                    1
                }
                IDC_SU_ADDR if code == EN_CHANGE => {
                    ctx.test_gen.set(ctx.test_gen.get().wrapping_add(1));
                    ctx.peer.set(None);
                    enable(h, IDC_SU_TEST, true);
                    set_text(h, IDC_SU_TEST_RESULT, "");
                    1
                }
                IDC_SU_ACCEPT => {
                    sync_enabled(h);
                    1
                }
                IDC_SU_INSTALL => {
                    // The rule names the exe: check the one that will run.
                    start_firewall_check(h, ctx);
                    1
                }
                IDC_SU_FIREWALL => {
                    allow_in_firewall(h, ctx);
                    1
                }
                x if x == IDOK.0 => {
                    let text = get_text(h, IDC_SU_ADDR);
                    let accept = checked(h, IDC_SU_ACCEPT);
                    let host = if text.trim().is_empty() {
                        if !accept {
                            set_text(h, IDC_SU_TEST_RESULT, "Enter the Mac's address, or let the Mac connect to this PC.");
                            return 1;
                        }
                        None
                    } else {
                        match logic::normalize_address(&text) {
                            Ok(a) => Some(a),
                            Err(e) => {
                                set_text(h, IDC_SU_TEST_RESULT, &e);
                                if let Ok(c) = GetDlgItem(Some(h), IDC_SU_ADDR) {
                                    let _ = SetFocus(Some(c));
                                }
                                return 1;
                            }
                        }
                    };
                    ctx.choice.replace(Some(Choice {
                        host,
                        accept,
                        autostart: checked(h, IDC_SU_AUTOSTART),
                        install: ctx.init.offer_install && checked(h, IDC_SU_INSTALL),
                    }));
                    let _ = EndDialog(h, 1);
                    1
                }
                x if x == IDCANCEL.0 => {
                    let _ = EndDialog(h, 2);
                    1
                }
                _ => 0,
            }
        }
        _ => 0,
    }
}

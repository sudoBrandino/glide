//! Moving from an install for this account to the machine install. All filesystem work and
//! restarts happen with the user's normal token. Only Windows Firewall needs approval.

use super::*;
use crate::setup::same_path;
use crate::win::{console, packaged};
use std::fs;
use std::os::windows::fs::MetadataExt;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::Registry::{RegGetValueW, REG_MULTI_SZ, RRF_RT_REG_MULTI_SZ};
use windows::Win32::System::Threading::CreateMutexW;

const KEY: PCWSTR = w!(r"Software\Glide");
const PENDING: PCWSTR = w!("PreviousFirewallProgram");
const DISABLED_MSI: PCWSTR = w!("DisabledMsiFirewallRules");
const BUSY: &str = "A session or a question is open in the older Glide. Finish it and open Glide for all users again.";
const RETRY: &str = "Quit the older Glide from the notification area when its sessions have finished, then open Glide for all users again.";

pub(super) fn installed() -> Option<PathBuf> {
    let dir = registry_string(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Glide\Installer"), w!("InstallDir"))?;
    let exe = PathBuf::from(dir).join("Glide.exe");
    exe.is_absolute().then_some(exe)
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: `id` is a valid KNOWNFOLDERID; the returned wide string is freed with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0.cast()));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

/// This user's profile roots (`%USERPROFILE%` and `%LOCALAPPDATA%`), resolved from Windows Known
/// Folders first so environment tampering cannot point firewall scans at another user's profile.
pub(in crate::win) fn user_profile_roots() -> Vec<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Profile};
    let mut roots: Vec<PathBuf> = Vec::new();
    for (id, env) in [(&FOLDERID_Profile, "USERPROFILE"), (&FOLDERID_LocalAppData, "LOCALAPPDATA")] {
        let dir = known_folder(id).or_else(|| std::env::var_os(env).filter(|s| !s.is_empty()).map(PathBuf::from));
        if let Some(d) = dir.filter(|d| !roots.iter().any(|r| same_path(r, d))) {
            roots.push(d);
        }
    }
    roots
}

pub(in crate::win) fn default_local_exe() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::FOLDERID_LocalAppData;
    known_folder(&FOLDERID_LocalAppData)
        .or_else(|| std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()).map(PathBuf::from))
        .map(|p| p.join(r"Glide\Glide.exe"))
}

fn is_reparse_point(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0)
}

fn ordinary(path: &Path, directory: bool) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 && if directory { m.is_dir() } else { m.is_file() })
}

fn unlink_reparse(path: &Path) {
    // Remove the junction or symlink object itself without ever traversing into its target.
    if let Err(e) = fs::remove_dir(path).or_else(|_| fs::remove_file(path)) {
        crate::viewer_log!("switch: couldn't unlink {}: {e}", path.display());
    }
}

pub(super) fn user_context() -> bool {
    !packaged::is_packaged() && pipe::current_integrity().is_ok_and(|level| level < 0x3000)
}

fn separate(old: &Path, new: &Path) -> bool {
    old.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Glide.exe"))
        && old.parent().zip(new.parent()).is_some_and(|(o, n)| migrate::is_safe_per_user_dir(o, n))
}

fn candidate(old: &Path, new: &Path) -> bool {
    if !separate(old, new)
        || !old.ancestors().skip(1).take_while(|d| d.parent().is_some()).all(|d| ordinary(d, true))
        || !ordinary(old, false)
    {
        return false;
    }
    // Also reject short path aliases for the machine install and protected folders.
    let (Ok(o), Ok(n)) = (old.canonicalize(), new.canonicalize()) else { return false };
    let Some(o) = o.to_str().and_then(|s| s.strip_prefix(r"\\?\")) else { return false };
    separate(Path::new(o), &n)
}

fn run_target() -> Option<PathBuf> {
    let value = run_get(HKEY_CURRENT_USER, migrate::RUN_VALUE)?;
    crate::signin::split_run_value(&value).map(|(exe, _)| PathBuf::from(exe))
}

fn discovered_candidates(msi_exe: Option<&Path>) -> Vec<PathBuf> {
    let local = default_local_exe();
    let run = run_target();
    let shortcut = programs_dir().and_then(|p| read_shortcut(p.join(migrate::START_MENU_LINK))).map(|(exe, _)| exe);
    let roots = user_profile_roots();
    migrate::discover_candidates(local.as_deref(), run.as_deref(), shortcut.as_deref(), &roots, msi_exe, |exe| {
        crate::firewall::OLD_EXES.into_iter().all(|name| ordinary(&exe.with_file_name(name), false))
    })
}

pub(super) fn discover(new: &Path) -> Option<PathBuf> {
    if !msi_installed(new) || !user_context() {
        return None;
    }
    discovered_candidates(Some(new)).into_iter().find(|old| {
        candidate(old, new)
            && crate::update::version_of(old).is_some_and(|v| migrate::msi_version_ready(&v, crate::update::running()))
    })
}

/// A restart after a failed verification must wait for the failing MSI process to go
/// away instead of activating its window. This flag supplies no path or permission.
const ROLLBACK: &str = "GLIDE_SWITCH_ROLLBACK";

pub(super) fn first(name: &[u16]) -> bool {
    let rollback = std::env::var_os(ROLLBACK).is_some();
    std::env::remove_var(ROLLBACK);
    acquire(name) || (rollback && wait_for_exit(name))
}

/// CreateMutex gives even the losing process a handle. It must close that handle before
/// retrying or the old object would never go away. The winner holds it until process exit.
pub(super) fn acquire(name: &[u16]) -> bool {
    unsafe {
        let Ok(h) = CreateMutexW(None, false, PCWSTR(name.as_ptr())) else { return false };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        let _ = CloseHandle(h);
        false
    }
}

pub(super) fn wait_for_exit(name: &[u16]) -> bool {
    let end = Instant::now() + Duration::from_secs(25);
    while Instant::now() < end {
        if acquire(name) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Some only for an installed Glide talking to a different, unpackaged copy.
pub(super) fn request(c: &Conn, hello: &Msg, exe: &Path, name: &[u16]) -> Option<Result<PathBuf, &'static str>> {
    if !msi_installed(exe) || !user_context() || packaged::process_is_packaged(c.peer_pid) != Some(false) {
        return None;
    }
    let old = pipe::process_exe_path(c.peer_pid).ok()?;
    if !candidate(&old, exe) {
        return None;
    }
    match crate::update::version_of(&old) {
        Some(v) if migrate::msi_version_ready(&v, crate::update::running()) => {}
        Some(_) => return Some(Err("The older installation has a newer Glide. Install the same or a newer version for all users.")),
        None => return Some(Err("Glide couldn’t read the older installation’s version. Quit the older Glide and open Glide for all users again.")),
    }
    let reply = c.send(hello).and_then(|_| c.send(&Msg::HandOver {})).and_then(|_| c.read_one(5000));
    Some(match reply {
        Ok(Msg::HandOverReply { accepted: true, busy: false }) => wait_for_exit(name).then_some(old).ok_or(RETRY),
        Ok(Msg::HandOverReply { busy: true, .. }) => Err(BUSY),
        Ok(Msg::HandOverReply { .. }) => Err(RETRY),
        _ => {
            // Older versions close the pipe on unknown messages. Never force a window closed
            // based on a stale or missing session count.
            c.close();
            match live_sessions() {
                Some((ipc::HostSession::None, 0)) | None => Err(RETRY),
                Some(_) => Err(BUSY),
            }
        }
    })
}

pub(super) fn idle(st: &State) -> bool {
    let u = usage(st);
    !st.quitting && app().hwnd.load(Ordering::SeqCst) != 0 && u.host == ipc::HostSession::None
        && !u.windows && !u.hold && !u.prompt && st.viewers.is_empty()
        && st.status.as_ref().is_none_or(|(s, _)| s.files_open.is_empty())
        && (st.status.is_some() || ((!st.allow || st.blocked.is_some()) && st.agent.is_none() && st.agent_conn.is_none()))
}

pub(super) fn reserve() -> bool {
    let mut st = state();
    if !idle(&st) {
        return false;
    }
    st.quitting = true;
    true
}

pub(super) fn answer(c: &Conn) {
    if msi::answer(c) {
        return;
    }
    let authorized = user_context()
        && packaged::process_is_packaged(c.peer_pid) == Some(false)
        && pipe::process_integrity(c.peer_pid).is_ok_and(|level| level < 0x3000)
        && installed().is_some_and(|new| {
            candidate(&app().exe, &new)
                && pipe::process_exe_path(c.peer_pid).is_ok_and(|path| {
                    ordinary(&path, false)
                        && (same_path(&path, &new) || path.canonicalize().ok().zip(new.canonicalize().ok()).is_some_and(|(a, b)| a == b))
                })
        });
    if !authorized {
        crate::viewer_log!("switch: refused handover from process {}", c.peer_pid);
        let _ = c.send(&Msg::HandOverReply { accepted: false, busy: false });
        return;
    }
    // The guide has already stopped its own agent. Keep the old process and its mutex
    // alive until the child has learned the old path from the pipe peer. A bare CLI flag
    // or window message is never authority to stop a running app or restart an old copy.
    #[cfg(feature = "secure-screens")]
    let guided = {
        let mut st = state();
        if st.guided_pid == Some(c.peer_pid) {
            st.guided_pid = None;
            true
        } else {
            false
        }
    };
    #[cfg(not(feature = "secure-screens"))]
    let guided = false;
    let accepted = guided || reserve();
    let sent = c.send(&Msg::HandOverReply { accepted, busy: !accepted });
    if !accepted {
        return;
    }
    if sent.is_err() {
        resume();
        return;
    }
    // Already on the pipe's worker thread. Never stop an agent in the UI message loop.
    if !guided {
        stop_agent(Duration::from_secs(13));
    }
    complete();
}

pub(super) fn complete() -> ! {
    state().switch_complete = true;
    post(WM_SWITCH_EXIT);
    std::thread::sleep(Duration::from_secs(1));
    std::process::exit(0);
}

pub(super) fn resume() {
    #[cfg(feature = "secure-screens")]
    {
        state().watching = false;
    }
    state().quitting = false;
    ensure_supervisor();
    post(WM_REFRESH);
}

#[cfg(feature = "secure-screens")]
pub(crate) fn can_guide(exe: &Path) -> bool {
    user_context() && !msi_installed(exe) && discovered_candidates(None).iter().any(|p| same_path(p, exe))
}

#[cfg(feature = "secure-screens")]
pub(crate) fn is_watching() -> bool {
    APP.get().is_some_and(|_| state().watching)
}

#[cfg(feature = "secure-screens")]
pub(crate) fn watch_msi_switch() {
    if !can_guide(&app().exe) || std::mem::replace(&mut state().watching, true) {
        return;
    }
    post(WM_REFRESH);
    std::thread::spawn(|| {
        while state().watching {
            std::thread::sleep(Duration::from_secs(2));
            let Some(new) = installed().filter(|p| candidate(&app().exe, p)) else { continue };
            if !crate::update::version_of(&new).is_some_and(|v| migrate::msi_version_ready(crate::update::running(), &v)) || !reserve() {
                continue;
            }
            stop_agent(Duration::from_secs(13));
            if !start_installed(&new) {
                resume();
                prompt::say(None, Mark::Attention, "Glide couldn’t switch", "The installed Glide didn’t take over. This copy is still running.");
            }
            return;
        }
    });
}

/// Hold the state lock across spawn and recording the PID so even a fast child sees its
/// reservation. If it never asks, release the reservation and resume the previous copy.
#[cfg(feature = "secure-screens")]
fn start_installed(new: &Path) -> bool {
    if !installed().is_some_and(|p| same_path(&p, new)) || !candidate(&app().exe, new)
        || !crate::update::version_of(new).is_some_and(|v| migrate::msi_version_ready(crate::update::running(), &v))
    {
        return false;
    }
    let mut child = {
        let mut st = state();
        let Ok(child) = launch(new).arg(app_args::FROM_SWITCH_FLAG).spawn() else { return false };
        st.guided_pid = Some(child.id());
        child
    };
    let end = Instant::now() + Duration::from_secs(25);
    while Instant::now() < end && matches!(child.try_wait(), Ok(None)) {
        if state().guided_pid.is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    state().guided_pid.take().is_none()
}

pub(super) fn launch(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    console::no_parent_console(&mut cmd);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd
}

/// Read without Store::open, whose normal first-run migrations can replace damaged settings.
pub(super) fn settings(old: &Path) -> Result<Found, String> {
    let path = crate::config::config_dir().ok_or("The settings folder is missing.")?.join(crate::config::CONFIG_FILE);
    let cfg = match fs::read_to_string(path) {
        Ok(text) => {
            let loaded = crate::config::parse(&text);
            if let Some(e) = loaded.warning {
                return Err(format!("Glide couldn’t read config.json. {e}"));
            }
            loaded.config
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(format!("Glide couldn’t read config.json. {e}")),
    };
    let host = crate::host::trust::HostConfig::load(&host_json().ok_or("The host settings folder is missing.")?)?;
    Ok(find_with(old, host, cfg))
}

/// A leftover agent from another install (even at the same version) isn't proof.
pub(super) fn verify_agent() -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs(15);
    while Instant::now() < end {
        {
            let st = state();
            if !st.allow {
                return Ok(());
            }
            if let (Some(agent), Some(c), Some((s, _))) = (&st.agent, &st.agent_conn, &st.status) {
                if agent.child.id() == c.peer_pid && !c.is_closed() && s.listen_error.is_none() && (!s.lan_allowed || !s.listening.is_empty()) {
                    return Ok(());
                }
            }
            if st.blocked.is_some() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("The installed host agent didn’t become ready. Check host.log and try again.".into())
}

pub(super) fn failed(old: &Path, handed_over: bool, why: &str) -> ExitCode {
    crate::viewer_log!("switch failed: {why}");
    stop_agent(Duration::from_secs(13));
    let restart = handed_over && candidate(old, &app().exe);
    let next = if restart { "Glide will reopen the previous copy." } else { "Open the previous copy to keep using it." };
    prompt::say(None, Mark::Attention, "Glide couldn’t switch", &format!("{why}\n\nGlide left the previous programs in place. {next}"));
    if restart && candidate(old, &app().exe) {
        if let Err(e) = launch(old).env(ROLLBACK, "1").spawn() {
            prompt::say(None, Mark::Attention, "Open the previous Glide again", &e.to_string());
        }
    }
    ExitCode::FAILURE
}

/// Inert hint only (never authoritative for skipping firewall migration, cleanup, or launching).
pub(in crate::win) fn pending(new: &Path) -> Option<PathBuf> {
    if !msi_installed(new) || !user_context() {
        return None;
    }
    let roots = user_profile_roots();
    registry_string(HKEY_CURRENT_USER, KEY, PENDING)
        .map(PathBuf::from)
        .filter(|old| separate(old, new) && migrate::per_user_firewall_program(old, new, &roots).is_some())
}

/// True when `old` is an existing, ordinary per-user Glide executable inside this user's profile.
pub(in crate::win) fn is_verified_candidate(old: &Path, new: &Path) -> bool {
    let roots = user_profile_roots();
    candidate(old, new) && migrate::per_user_firewall_program(old, new, &roots).is_some()
}

/// Clears the HKCU `PreviousFirewallProgram` reminder only after admin-protected Windows Firewall
/// confirms zero pending per-user rules remain for this user.
pub(in crate::win) fn clear_pending() {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, PENDING);
    }
}

/// MSI firewall rule names turned off during a previous migration, so an MSI upgrade that re-adds
/// them enabled can turn them off again.
pub(in crate::win) fn disabled_msi_rules() -> Vec<String> {
    if !user_context() {
        return Vec::new();
    }
    let mut bytes = 0u32;
    let ask = |to: Option<*mut core::ffi::c_void>, bytes: &mut u32| unsafe {
        RegGetValueW(HKEY_CURRENT_USER, KEY, DISABLED_MSI, RRF_RT_REG_MULTI_SZ, None, to, Some(bytes))
    };
    if ask(None, &mut bytes) != ERROR_SUCCESS || bytes == 0 {
        return Vec::new();
    }
    let mut text = vec![0u16; bytes as usize / 2 + 2];
    bytes = (text.len() * 2) as u32;
    if ask(Some(text.as_mut_ptr().cast()), &mut bytes) != ERROR_SUCCESS {
        return Vec::new();
    }
    text.truncate(bytes as usize / 2);
    text.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

pub(in crate::win) fn save_disabled_msi_rules(names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        clear_disabled_msi_rules();
        return Ok(());
    }
    let text: Vec<u16> = names.iter().flat_map(|s| wide(s)).chain(Some(0)).collect();
    let result = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, KEY, DISABLED_MSI, REG_MULTI_SZ.0, Some(text.as_ptr().cast()), (text.len() * 2) as u32)
    };
    if result != ERROR_SUCCESS {
        return Err("Glide couldn’t save which firewall rules stay turned off.".into());
    }
    Ok(())
}

fn clear_disabled_msi_rules() {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, DISABLED_MSI);
    }
}

fn remember(old: &Path) -> Result<(), String> {
    let value = wide(&old.to_string_lossy());
    let bytes = (value.len() * 2) as u32;
    let result = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, KEY, PENDING, REG_SZ.0, Some(value.as_ptr().cast()), bytes) };
    if result != ERROR_SUCCESS {
        return Err("Glide couldn’t save the reminder to move firewall rules.".into());
    }
    Ok(())
}

struct DirGuard(HANDLE);

impl Drop for DirGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned file handle returned by `CreateFileW`.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Opens `path` without traversing a reparse point, confirms via `GetFileInformationByHandle`
/// that the opened handle is an ordinary directory (not a junction or symlink), and holds the
/// handle without `FILE_SHARE_DELETE` so it cannot be renamed or swapped while known children are
/// removed.
fn open_ordinary_dir(path: &Path) -> Option<DirGuard> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let w = wide(&path.to_string_lossy());
    // SAFETY: `w` is NUL-terminated; the returned handle is closed by `DirGuard::drop`.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            (FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .ok()?;
    let guard = DirGuard(h);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `guard.0` is a valid open handle and `info` is a valid output buffer.
    if unsafe { GetFileInformationByHandle(guard.0, &mut info) }.is_err() {
        return None;
    }
    let attrs = info.dwFileAttributes;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return None;
    }
    Some(guard)
}

fn remove_program(path: &Path) {
    // Retry briefly: Windows may still be tearing down the exiting process's image mapping.
    // Re-check that `path` is still an ordinary non-reparse file before every delete attempt.
    for attempt in 0..10 {
        if is_reparse_point(path) || !ordinary(path, false) {
            return;
        }
        match fs::remove_file(path) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) if attempt < 9 && (e.kind() == std::io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32 | 33))) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                crate::viewer_log!("switch: couldn't remove {}: {e}", path.display());
                return;
            }
        }
    }
}

/// No recursive deletes. Opens `.update` and each known subdirectory with
/// `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT`, confirms via
/// `GetFileInformationByHandle` that it is not a reparse point, holds the handle without
/// `FILE_SHARE_DELETE` while deleting known children, and re-verifies `is_reparse_point` before
/// every delete. Keeps `*.log*` and unknown files intact.
fn clear_update(dir: &Path) {
    if is_reparse_point(dir) {
        unlink_reparse(dir);
        return;
    }
    let Some(dir_guard) = open_ordinary_dir(dir) else {
        return;
    };
    for name in ["new", "old", "run"] {
        let folder = dir.join(name);
        if is_reparse_point(&folder) {
            unlink_reparse(&folder);
            continue;
        }
        if let Some(sub_guard) = open_ordinary_dir(&folder) {
            for exe in migrate::EXE_NAMES.into_iter().chain(["THIRD_PARTY_NOTICES.txt"]) {
                if is_reparse_point(dir) || is_reparse_point(&folder) {
                    return;
                }
                remove_program(&folder.join(exe));
            }
            drop(sub_guard);
            if !is_reparse_point(dir) && !is_reparse_point(&folder) {
                let _ = fs::remove_dir(&folder);
            }
        }
    }
    for name in ["job.json", "job.tmp", "glide-update.txt"] {
        if is_reparse_point(dir) {
            return;
        }
        remove_program(&dir.join(name));
    }
    drop(dir_guard);
    if !is_reparse_point(dir) {
        let _ = fs::remove_dir(dir);
    }
}

/// Only after proof. Leave an unrelated copy's entries alone even if this one is running.
pub(super) fn finish(old: &Path, new: &Path, plan: &migrate::Plan) -> Result<(), String> {
    if !candidate(old, new) || !msi_installed(new) || !user_context() {
        return Err("The location of Glide changed. Open it again to retry.".into());
    }
    let dir = old.parent().ok_or("Missing previous program folder")?;
    // Pin the old install folder as well as .update while working below it.
    let _root = open_ordinary_dir(dir).ok_or("Glide couldn’t open the previous program folder safely.")?;
    remember(old)?;
    if let Some(target) = run_target().filter(|t| migrate::is_ours(t, old)) {
        if !plan.signin_entry || machine_run() {
            run_delete(migrate::RUN_VALUE)?;
        } else if migrate::retarget_for_msi(Some(&target), target.is_file(), new, dir) {
            run_set(migrate::RUN_VALUE, &migrate::run_value(new))?;
        }
    } else if plan.signin_entry && (plan.remove_host_startup_link || plan.remove_host_run_user || plan.remove_viewer_run_user) {
        // A 0.7 install may have only the old entries. Make their replacement
        // before removing them or the programs they point to.
        sync_signin_with(new, true)?;
    }
    for name in [migrate::OLD_HOST_RUN_VALUE, migrate::OLD_VIEWER_RUN_VALUE] {
        if run_get(HKEY_CURRENT_USER, name).is_some_and(|v| migrate::run_value_is_ours(&v, old)) {
            run_delete(name)?;
        }
    }
    if let Some(d) = programs_dir() {
        for name in migrate::OLD_START_MENU_LINKS.into_iter().chain([migrate::START_MENU_LINK]) {
            let link = d.join(name);
            if link_is_ours(&link, old) {
                remove_shortcut(&link)?;
            }
        }
    }
    if let Some(d) = startup_dir() {
        for name in [migrate::OLD_HOST_STARTUP_LINK, crate::setup::SHORTCUT_NAME] {
            let link = d.join(name);
            if link_is_ours(&link, old) {
                remove_shortcut(&link)?;
            }
        }
    }
    if candidate(old, new) {
        let names = ["glide-host.exe", "glide-client.exe", crate::update::swap::FOLDER, "Glide.exe"];
        for name in migrate::removable_per_user_files(&names) {
            if name == crate::update::swap::FOLDER {
                clear_update(&dir.join(name));
            } else {
                remove_program(&dir.join(name));
            }
        }
    }
    Ok(())
}

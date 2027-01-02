//! Updating Glide on Windows (docs/design/UPDATES.md). The app looks, downloads and checks
//! (`update::flow`); then a helper, a copy of the version that runs, exchanges the files while Glide
//! is closed, starts the new version and makes it prove itself (`update::proof`), or puts the old one
//! back. No step runs as administrator.

use super::glide_app as app;
use super::packaged::is_packaged;
use super::pipe;
use crate::ipc::{self, HostSession, Msg, Role};
use crate::protocol::{UpdateStep, Updates};
use crate::update::flow::{Asked, System, Updater};
use crate::update::get::{redirect, time_for, within, Net, REDIRECTS};
use crate::update::list::{Keys, List, Member};
use crate::update::memory::{self, Memory, News, Second, Store};
use crate::update::proof::{reachable, wrong, Standing};
use crate::update::shown::{self, Card, Do, Known, Shown};
use crate::update::swap::{self, resume, Access, Found, Job, OldOne, Phase, Place, Resume};
use std::io::{self, BufRead, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::{CreateDirectoryW, DELETE, FILE_FLAG_DELETE_ON_CLOSE, FILE_GENERIC_WRITE};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;

/// The helper: `.update\run\Glide.exe --finish-update`.
pub const FINISH_FLAG: &str = "--finish-update";
/// Set for the Glide the helper starts: it doesn't wait for the helper.
const STARTED_BY: &str = "GLIDE_AFTER_UPDATE";
const RUN_ONCE: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\RunOnce");
const RUN_ONCE_NAME: PCWSTR = w!("GlideUpdate");
/// The second place for keys that are out of use, in this user's registry.
const OWN: PCWSTR = w!(r"Software\Glide");
const WITHDRAWN: PCWSTR = w!("WithdrawnUpdateKeys");

/// How long the new version has to prove itself, and how long it must stay after that.
const PROVE: Duration = Duration::from_secs(60);
const STAY: Duration = Duration::from_secs(5);
/// How long Glide's programs have to end.
const END: Duration = Duration::from_secs(30);
/// How long the helper has to check everything and say that it is ready. A virus scanner may look at
/// it first.
const READY_IN: Duration = Duration::from_secs(30);
/// The helper's word that it goes on when Glide has ended. Anything else is why it doesn't.
const READY: &str = "ready";
/// Windows ignores a longer command there.
const RUN_ONCE_MAX: usize = 260;

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    std::os::windows::ffi::OsStrExt::encode_wide(s.as_ref()).chain(Some(0)).collect()
}

// ---------------------------------------------------------------------------------------------
// Who updates this copy

/// An organization's setting for Glide, of whatever kind.
fn policy() -> bool {
    [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER].into_iter().any(|root| unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, w!(r"SOFTWARE\Policies\Glide"), None, KEY_READ | KEY_WOW64_64KEY, &mut key) != ERROR_SUCCESS {
            return false;
        }
        let (mut values, mut keys) = (0, 0);
        let r = RegQueryInfoKeyW(key, None, None, None, Some(&mut keys), None, None, Some(&mut values), None, None, None, None);
        let _ = RegCloseKey(key);
        r == ERROR_SUCCESS && values + keys > 0
    })
}

/// A full administrator token, or we can't establish that this is an ordinary user.
fn elevated() -> bool {
    !pipe::current_integrity().is_ok_and(|l| l < 0x3000)
}

/// What every way into an update begins with. None or one of the project's keys (`Keys::complete`), and
/// this Glide asks nobody about versions, installs none, and leaves alone what looks like an update
/// that isn't over. As administrator it has none: what a user can put into the folder must never run
/// with more rights than theirs.
fn keys() -> Keys {
    if elevated() { Keys::default() } else { crate::update::keys() }
}

/// The folder can be changed without asking anybody.
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".glide-{}", std::process::id()));
    // Windows deletes it when it is closed, also if Glide is ended right here.
    let access = FILE_GENERIC_WRITE | DELETE;
    std::fs::File::options().write(true).access_mode(access.0).create_new(true).custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0).open(probe).is_ok()
}

/// Where this Glide lives, if it is one that can replace its files.
fn own_folder() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let named = exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Glide.exe"));
    let dir = exe.parent()?.to_path_buf();
    // Built here, not installed.
    let built = dir.join("deps").is_dir() || dir.join(".cargo-lock").exists();
    // Else a power cut in the middle would leave it there.
    let resumes = once_command(&place(&dir).helper()).encode_utf16().count() < RUN_ONCE_MAX;
    (named && !built && resumes && !app::msi_installed(&exe) && writable(&dir)).then_some(dir)
}

/// Who updates this copy, except for the user's switch.
fn owner() -> Updates {
    static FIXED: OnceLock<Updates> = OnceLock::new();
    let fixed = *FIXED.get_or_init(|| {
        if is_packaged() {
            Updates::Store
        } else if keys().complete() && memory::path().is_some() && own_folder().is_some() {
            Updates::Itself
        } else {
            Updates::ByHand
        }
    });
    // A policy may come while Glide runs.
    if fixed != Updates::Store && policy() { Updates::Organization } else { fixed }
}

pub fn who() -> Updates {
    match owner() {
        Updates::Itself if !memory().from_viewers() => Updates::NotFromViewers,
        w => w,
    }
}

fn memory() -> Memory {
    match UPDATER.get() {
        Some(u) => u.memory(),
        None => memory::path().map(|p| Memory::load(&p)).unwrap_or_default(),
    }
}

// ---------------------------------------------------------------------------------------------
// Files and their rights

fn security(path: &Path, what: OBJECT_SECURITY_INFORMATION) -> io::Result<(PSECURITY_DESCRIPTOR, PSID)> {
    let (mut sd, mut owner) = (PSECURITY_DESCRIPTOR::default(), PSID::default());
    let p = wide(path);
    let r = unsafe { GetNamedSecurityInfoW(PCWSTR(p.as_ptr()), SE_FILE_OBJECT, what, Some(&mut owner), None, None, None, &mut sd) };
    r.ok()?;
    Ok((sd, owner))
}

fn free(sd: PSECURITY_DESCRIPTOR) {
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
}

fn mine(path: &Path) -> bool {
    let (Ok(me), Ok((sd, owner))) = (pipe::current_user_sid(), security(path, OWNER_SECURITY_INFORMATION)) else { return false };
    let mut s = PWSTR::null();
    let same = unsafe {
        let same = ConvertSidToStringSidW(owner, &mut s).is_ok() && s.to_string().is_ok_and(|o| o == me);
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        same
    };
    free(sd);
    same
}

/// This user only, with everything that gets into it.
fn private(path: &Path) -> io::Result<()> {
    let sid = pipe::current_user_sid().map_err(io::Error::other)?;
    let sddl = wide(format!("O:{sid}D:P(A;OICI;FA;;;{sid})"));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None) }?;
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
    let p = wide(path);
    let made = unsafe { CreateDirectoryW(PCWSTR(p.as_ptr()), Some(&sa)) };
    free(sd);
    Ok(made?)
}

/// `path` gets the access rights of `model`, inherited ones included. Exactly those: SetNamedSecurityInfoW
/// would work out the inherited ones anew, from the closed folder that `path` is still in.
fn like(path: &Path, model: &Path) -> io::Result<()> {
    let (sd, _) = security(model, DACL_SECURITY_INFORMATION)?;
    let p = wide(path);
    let mut control = 0u16;
    let mut revision = 0;
    let r = unsafe {
        // Inherited rights stay marked as such, so that a later change of the folder's reaches the file.
        if GetSecurityDescriptorControl(sd, &mut control, &mut revision).is_ok() && control & SE_DACL_AUTO_INHERITED.0 != 0 {
            let _ = SetSecurityDescriptorControl(sd, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERIT_REQ);
        }
        SetFileSecurityW(PCWSTR(p.as_ptr()), DACL_SECURITY_INFORMATION, sd).ok()
    };
    free(sd);
    Ok(r?)
}

fn place(dir: &Path) -> Place {
    Place::new(dir, Access { mine, private, like })
}

// ---------------------------------------------------------------------------------------------
// Fetching

struct Web;

impl Net for Web {
    fn get(&self, url: &str, max: u64, progress: &mut dyn FnMut(u64) -> bool) -> Result<Vec<u8>, String> {
        let mut url = url.to_string();
        within(time_for(max), progress, move |tell| {
            for _ in 0..=REDIRECTS {
                if !tell(0) {
                    return Err("stopped".into());
                }
                let a = crate::cloud::winhttp::Plain.get(&url, max, tell)?;
                match (a.status, a.location) {
                    (200, _) => return Ok(a.body),
                    (301 | 302 | 303 | 307 | 308, Some(l)) => url = redirect(&url, &l)?,
                    (404, _) => return Err("GitHub has no such file".into()),
                    (s, _) => return Err(format!("GitHub answered with error {s}")),
                }
            }
            Err("GitHub sent us from one address to the next".into())
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Keys that are out of use

/// A value with a list of texts in this user's registry.
struct Registry(PCWSTR);

// The name is a constant.
unsafe impl Send for Registry {}
unsafe impl Sync for Registry {}

impl Second for Registry {
    fn read(&self) -> io::Result<Vec<String>> {
        let mut bytes = 0u32;
        let ask = |to: Option<*mut core::ffi::c_void>, bytes: &mut u32| unsafe { RegGetValueW(HKEY_CURRENT_USER, OWN, self.0, RRF_RT_REG_MULTI_SZ, None, to, Some(bytes)) };
        match ask(None, &mut bytes) {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(Vec::new()),
            // Nothing that Glide wrote: as with a settings file that is broken.
            ERROR_UNSUPPORTED_TYPE => {
                crate::viewer_log!("update: the list of old keys in the registry is broken");
                return Ok(Vec::new());
            }
            r => r.ok()?,
        }
        let mut text = vec![0u16; bytes as usize / 2 + 2];
        bytes = (text.len() * 2) as u32;
        ask(Some(text.as_mut_ptr().cast()), &mut bytes).ok()?;
        text.truncate(bytes as usize / 2);
        Ok(text.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
    }

    fn add(&self, keys: &[String]) -> io::Result<()> {
        let mut all = self.read()?;
        let had = all.len();
        for k in keys {
            if !all.contains(k) {
                all.push(k.clone());
            }
        }
        if all.len() == had {
            return Ok(());
        }
        let text: Vec<u16> = all.iter().flat_map(wide).chain(Some(0)).collect();
        Ok(unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, OWN, self.0, REG_MULTI_SZ.0, Some(text.as_ptr().cast()), (text.len() * 2) as u32) }.ok()?)
    }
}

/// What decides which keys count.
fn store() -> Option<Store> {
    memory::path().map(|p| Store::new(p, Registry(WITHDRAWN)))
}

// ---------------------------------------------------------------------------------------------
// The app's side

static UPDATER: OnceLock<Updater> = OnceLock::new();
/// "Later": hidden until Glide starts again.
static LATER: AtomicBool = AtomicBool::new(false);
/// The last update isn't over: its folder has the way back.
static SETTLING: AtomicBool = AtomicBool::new(false);

struct Here {
    web: Web,
}

fn here() -> &'static Here {
    static HERE: OnceLock<Here> = OnceLock::new();
    HERE.get_or_init(|| Here { web: Web })
}

fn busy(u: &app::InUse, asked: &Asked) -> bool {
    // A files-only transfer can be active even when no screen is being shared.
    u.hold || u.prompt || u.host == HostSession::Cloud || match asked {
        Asked::Here => u.host != HostSession::None || u.windows,
        Asked::HereNow => u.host != HostSession::None,
        Asked::Viewer(..) => u.windows,
    }
}

impl System for Here {
    fn net(&self) -> &dyn Net {
        &self.web
    }

    fn keys(&self) -> Keys {
        if owner() == Updates::Itself { keys() } else { Keys::default() }
    }

    fn in_use(&self, asked: &Asked) -> bool {
        // The last update may still have to go back.
        if SETTLING.load(Ordering::SeqCst) {
            return true;
        }
        busy(&app::in_use(), asked)
    }

    fn prepare(&self, text: &str, list: &List, files: &[(Member, Vec<u8>)], asked: &Asked) -> io::Result<()> {
        let dir = own_folder().ok_or_else(|| io::Error::other("Glide's folder can't be changed"))?;
        if SETTLING.load(Ordering::SeqCst) || helper_runs() {
            return Err(io::Error::other("the last update isn’t finished yet"));
        }
        // Also the proof that a version can be told here, which decides later whose files these are.
        if crate::update::version_of(&dir.join("Glide.exe")).as_deref() != Some(crate::update::running()) {
            return Err(io::Error::other("another version was installed meanwhile"));
        }
        let (by, by_key) = match asked {
            Asked::Viewer(name, key) => (Some(name.clone()), Some(key.clone())),
            _ => (None, None),
        };
        let job = Job {
            phase: Phase::Ready,
            from: crate::update::running().into(),
            to: list.version.clone(),
            files: Vec::new(),
            before: app::standing(),
            args: if by.is_some() { vec![crate::app_args::BACKGROUND_FLAG.into()] } else { Vec::new() },
            by,
            by_key,
            why: None,
            old: OldOne::Back,
        };
        place(&dir).prepare(text, files, job, &swap::go).map(|_| ()).inspect_err(|_| self.forget())
    }

    fn forget(&self) {
        if let Some(Err(e)) = own_folder().map(|d| place(&d).clear()) {
            crate::viewer_log!("update: the working folder couldn't be removed: {e}");
        }
    }

    fn restart(&self, asked: &Asked) -> io::Result<bool> {
        let dir = own_folder().ok_or_else(|| io::Error::other("Glide's folder can't be changed"))?;
        // As it stands now, not as it stood when the download began.
        let p = place(&dir);
        let mut job = p.job().ok_or_else(|| io::Error::other("the prepared update is gone"))?;
        job.before = app::standing();
        p.note(&job)?;
        // Before anything else, so that nothing can stop it half way for good.
        if let Err(e) = run_once(Some(&p.helper())) {
            // The value may have been written before the flush failed.
            let _ = run_once(None);
            return Err(io::Error::other(format!("Windows couldn’t save the update for the next sign-in: {e}")));
        }
        // The viewer that asked is told first.
        std::thread::sleep(Duration::from_millis(500));
        let ready = start_helper(&p, &job, true).and_then(|mut helper| {
            let leave = wait_ready(&mut helper).and_then(|_| {
                if owner() != Updates::Itself || (matches!(asked, Asked::Viewer(..)) && !memory().from_viewers()) {
                    return Err(io::Error::other("updates are no longer allowed"));
                }
                // Close only after the helper has checked the download and the way back. A
                // window that won't close, or one that just opened, still prevents the restart.
                if *asked == Asked::HereNow && !self.in_use(asked) {
                    app::close_sessions(Duration::from_secs(5));
                }
                app::leave_for_update(&job.to, |u| u.windows || busy(u, asked))
            });
            if !matches!(leave, Ok(true)) {
                let _ = helper.kill().and_then(|_| helper.wait());
            }
            leave
        });
        if !matches!(ready, Ok(true)) {
            let _ = run_once(None);
        }
        ready
    }

    fn changed(&self) {
        let d = updater().doing();
        // Preparing is a local detail. Keep the wire's limit of two progress reports per second.
        if let Some(step) = d.step.filter(|s| *s != UpdateStep::Downloading || d.percent < 100 || d.waiting) {
            app::tell_agent(&Msg::UpdateState { step, percent: d.percent, version: d.version });
        }
        app::updates_changed();
    }
}

fn updater() -> &'static Updater {
    UPDATER.get_or_init(|| Updater::new(store(), crate::update::running(), &keys(), crate::update::now()))
}

/// Closing the last viewer window can be exactly what a prepared update is waiting for.
pub(super) fn installing() -> bool {
    UPDATER.get().is_some_and(|u| {
        let d = u.doing();
        d.checking_to_install || matches!(d.step, Some(UpdateStep::Downloading | UpdateStep::Restarting))
    })
}

fn run(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        crate::viewer_log!("update: no thread: {e}");
    }
}

/// What the user chose, in whatever window.
pub fn choose(what: Do) {
    let u = updater();
    let saved = match what {
        Do::Daily(on) => u.remember(|m| m.look = Some(on)),
        Do::FromViewers(on) => u.remember(|m| m.from_viewers = Some(on)),
        Do::Dismiss => {
            u.dismiss();
            u.remember(|m| m.news = None)
        }
        _ => Ok(()),
    };
    if let Err(e) = saved {
        crate::viewer_log!("update: {e}");
    }
    match what {
        Do::Later => LATER.store(true, Ordering::SeqCst),
        Do::Cancel => u.cancel(),
        Do::Now => u.now(),
        Do::Site => super::tray::open_page(shown::SITE),
        // The first look comes with the yes.
        Do::Daily(true) => run("glide-update", || { updater().look(here(), true); }),
        Do::Look => run("glide-update", || { updater().look(here(), false); }),
        Do::Install => run("glide-update", || updater().install(here(), Asked::Here)),
        _ => {}
    }
    app::updates_changed();
}

/// The computer that controls this one asks (PROTOCOL.md §3.11): its name and its key.
pub fn asked_by(viewer: String, key: String) {
    if who() != Updates::Itself {
        return app::tell_agent(&Msg::UpdateState { step: UpdateStep::Refused, percent: 0, version: String::new() });
    }
    let asked = Asked::Viewer(viewer, key);
    // Most of a flood of requests ends here, without a thread.
    if !updater().answer(here(), &asked) {
        run("glide-update", move || updater().install(here(), asked));
    }
}

fn known<T>(f: impl FnOnce(&Known) -> T) -> T {
    let u = updater();
    let (doing, memory, newer) = (u.doing(), u.memory(), u.newer(false));
    let used = app::in_use();
    f(&Known {
        who: who(),
        running: crate::update::running(),
        doing: &doing,
        memory: &memory,
        newer: newer.as_ref(),
        failed: newer.is_some() && u.newer(true).is_none(),
        windows: used.windows && !busy(&used, &Asked::HereNow),
        later: LATER.load(Ordering::SeqCst),
        clock: &clock,
    })
}

pub fn banner() -> Option<Shown> {
    known(shown::banner)
}

pub fn card() -> Card {
    known(shown::card)
}

/// The switch in This computer. None: viewers can't update Glide here anyway.
pub fn from_viewers() -> Option<bool> {
    match who() {
        Updates::Itself => Some(true),
        Updates::NotFromViewers => Some(false),
        _ => None,
    }
}

/// "14:05" today, else with the day, as Windows writes them for this user.
fn clock(at: u64) -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
    let ticks = (at + 11_644_473_600).saturating_mul(10_000_000);
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut t) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let today = unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut t).is_err() {
            return String::new();
        }
        GetLocalTime()
    };
    let mut text = [0u16; 40];
    // SAFETY: the time lives for the call, and the text's room is the slice's own. A null name is the user's locale.
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&t), PCWSTR::null(), Some(&mut text)) };
    let time = match usize::try_from(n) {
        Ok(n @ 2..) => String::from_utf16_lossy(&text[..n - 1]),
        _ => format!("{}:{:02}", t.wHour, t.wMinute),
    };
    if (t.wYear, t.wMonth, t.wDay) == (today.wYear, today.wMonth, today.wDay) {
        return time;
    }
    format!("{}, {time}", crate::dates::day(&format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)))
}

/// The daily look, if the user said yes.
fn daily() {
    const EVERY: Duration = Duration::from_secs(15 * 60);
    const AFTER_FAILURE: Duration = Duration::from_secs(4 * 3600);
    // Not everybody at the full hour, and not while the computer is still starting.
    std::thread::sleep(Duration::from_secs(60 + u64::from(std::process::id() % 540)));
    let mut tried: Option<Instant> = None;
    loop {
        let u = updater();
        let ours = matches!(who(), Updates::Itself | Updates::NotFromViewers);
        if ours && u.memory().due(crate::update::now()) && tried.is_none_or(|t| t.elapsed() >= AFTER_FAILURE) {
            tried = Some(Instant::now());
            let found = u.look(here(), true);
            if let Some(l) = u.newer(true).filter(|l| found && u.memory().told.as_ref() != Some(&l.version)) {
                let _ = u.remember(|m| m.told = Some(l.version.clone()));
                app::update_notice(&format!("Glide {} is here", l.version), "Open Glide to see what is new and to install it.");
            }
        }
        std::thread::sleep(EVERY);
    }
}

// ---------------------------------------------------------------------------------------------
// Before and after the exchange

fn helper_mutex() -> Option<Vec<u16>> {
    let sid = pipe::current_user_sid().ok()?;
    Some(wide(format!(r"Local\Glide-Update-{sid}")))
}

fn helper_runs() -> bool {
    let Some(n) = helper_mutex() else { return false };
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(n.as_ptr())) }.map(|h| unsafe { CloseHandle(h) }).is_ok()
}

/// Starts the helper, if it is the old version's program. `asks`: its answer is read (`wait_ready`).
fn start_helper(p: &Place, job: &Job, asks: bool) -> io::Result<Child> {
    // Nobody can change the file until it runs.
    let _checked = p.checked_helper(job)?;
    let mut c = Command::new(p.helper());
    c.arg(FINISH_FLAG).stdin(Stdio::null()).stdout(if asks { Stdio::piped() } else { Stdio::null() }).stderr(Stdio::null());
    super::console::no_parent_console(&mut c);
    // Not in the folder it removes later.
    c.current_dir(std::env::temp_dir());
    c.spawn()
}

/// Until the helper says that it is ready, Glide stays. The caller stops the helper on error.
fn wait_ready(helper: &mut Child) -> io::Result<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(out) = helper.stdout.take() {
        std::thread::Builder::new().name("glide-update-ready".into()).spawn(move || {
            let mut line = String::new();
            let _ = io::BufReader::new(io::Read::take(out, 500)).read_line(&mut line);
            let _ = tx.send(line);
        })?;
    }
    let said = rx.recv_timeout(READY_IN);
    if matches!(said.as_deref().map(str::trim), Ok(READY)) {
        return Ok(());
    }
    Err(io::Error::other(match said {
        Ok(why) if !why.trim().is_empty() => why.trim().to_string(),
        Ok(_) => "its helper ended".into(),
        Err(_) => "its helper doesn’t answer".into(),
    }))
}

/// The app starts. False: an update is being finished, which starts Glide afterwards.
pub fn at_start() -> bool {
    let started_by = std::env::var_os(STARTED_BY).is_some();
    // Not for the programs this one starts.
    std::env::remove_var(STARTED_BY);
    if !keys().complete() {
        return true;
    }
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) else { return true };
    let p = place(&dir);
    if !p.work().exists() && !p.work().is_symlink() {
        return true;
    }
    if p.others() {
        crate::viewer_log!("update: another user's update isn't finished; it is theirs");
        return true;
    }
    let job = p.read();
    crate::viewer_log!("update: found {:?}, helper {}", job.as_ref().map(|j| j.as_ref().map(|j| (j.phase, &j.to))), helper_runs());
    if let Ok(Some(j)) = &job {
        let found = p.found(j);
        let what = found.as_ref().map(|f| resume(j.phase, *f));
        // Another version that was installed meanwhile has nothing to do with it.
        if !started_by && !matches!(found, Ok(Found::Foreign)) {
            if helper_runs() {
                if !matches!(j.phase, Phase::Proving | Phase::Done) {
                    return false;
                }
            } else if matches!(what, Ok(Resume::Prove | Resume::Undo)) {
                match start_helper(&p, j, false) {
                    Ok(_) => return false,
                    Err(e) => crate::viewer_log!("update: the helper doesn't start: {e}"),
                }
            }
        }
    }
    SETTLING.store(true, Ordering::SeqCst);
    run("glide-update-end", move || {
        if watch(&p) {
            SETTLING.store(false, Ordering::SeqCst);
        }
    });
    true
}

fn tell(j: &Job, why: Option<String>, old: OldOne) {
    let news = News { version: j.to.clone(), by: j.by.clone(), by_key: j.by_key.clone(), at: crate::update::now(), why, old };
    crate::viewer_log!("update: {news:?}");
    let (title, text) = crate::update::words::news(&news, &clock(news.at));
    if let Err(e) = updater().ended(news) {
        crate::viewer_log!("update: {e}");
    }
    app::updates_changed();
    app::update_notice(&title, &text);
}

/// Waits until the helper is through, says how it went and tidies up. False: it isn't over, and the
/// way back stays where it is. The next start of Glide and the next sign-in go on with it.
fn watch(p: &Place) -> bool {
    let start = Instant::now();
    let mut alone: Option<Instant> = None;
    let mut started = 0;
    loop {
        let job = p.read();
        let found = match &job {
            Ok(Some(j)) => p.found(j),
            _ => Ok(Found::Old),
        };
        let runs = helper_runs();
        match (&job, &found) {
            (Ok(None), _) => break,
            (Ok(Some(j)), _) if j.phase == Phase::Done => {
                tell(j, j.why.clone(), j.old);
                break;
            }
            (Ok(Some(j)), Ok(Found::Foreign)) if !runs => {
                crate::viewer_log!("update: another version was installed instead of {}", j.to);
                break;
            }
            // It never began.
            (Ok(Some(j)), _) if j.phase == Phase::Ready && !runs => break,
            (Ok(Some(j)), Ok(found)) if !runs => {
                let j = p.job().unwrap_or_else(|| j.clone());
                if j.old == OldOne::Later {
                    tell(&j, j.why.clone(), OldOne::Later);
                    return false;
                }
                if alone.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(5) {
                    // It was ended: another one goes on where it stopped.
                    alone = None;
                    started += 1;
                    let again = if started > 3 { Err(io::Error::other("it ended again and again")) } else { start_helper(p, &j, false).map(|_| ()) };
                    if let Err(e) = again {
                        crate::viewer_log!("update: the helper doesn't start: {e}");
                        // All new, and this program runs: nothing the user has to know.
                        if *found != Found::New {
                            tell(&j, Some("it couldn’t be finished".into()), OldOne::Later);
                        }
                        return false;
                    }
                }
            }
            _ if runs => alone = None,
            // It can't be read right now.
            _ => {}
        }
        if start.elapsed() > Duration::from_secs(300) {
            crate::viewer_log!("update: it isn't over: {:?}, {found:?}", job.map(|j| j.map(|j| j.phase)));
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Err(e) = run_once(None) {
        crate::viewer_log!("update: RunOnce: {e}");
    }
    // The helper's own file goes when it has ended.
    for _ in 0..60 {
        if !helper_runs() && p.clear().is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    crate::viewer_log!("update: the working folder couldn't be removed; the next start tries again");
    true
}

/// In the app, once its pipe is there.
pub fn start() {
    updater();
    if matches!(owner(), Updates::Itself) {
        run("glide-update-daily", daily);
    }
    // tests/update.ps1 "clicks" Install by putting a file there.
    #[cfg(feature = "test-hooks")]
    if let Some(file) = crate::util::test_hook("GLIDE_TEST_UPDATE_NOW") {
        run("glide-update-test", move || loop {
            let click = std::fs::read_to_string(&file).ok().filter(|_| std::fs::remove_file(&file).is_ok());
            if let Some(request) = click {
                if request == "viewer" {
                    asked_by("Laptop".into(), "1f".repeat(32));
                } else {
                    choose(Do::Install);
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        });
    }
}

// ---------------------------------------------------------------------------------------------
// The helper

fn once_command(helper: &Path) -> String {
    format!("\"{}\" {FINISH_FLAG}", helper.display())
}

/// Has Windows start the helper at the next sign-in, if this one is cut off. Windows takes the entry
/// away when it does, so each helper makes it again until all is over.
fn run_once(helper: Option<&Path>) -> io::Result<()> {
    let r = unsafe {
        match helper {
            Some(h) => {
                let v = wide(once_command(h));
                RegSetKeyValueW(HKEY_CURRENT_USER, RUN_ONCE, RUN_ONCE_NAME, REG_SZ.0, Some(v.as_ptr().cast()), (v.len() * 2) as u32).ok()?;
                // Registry writes can lag behind the job on disk. Flush the user's hive
                // before exchanging files, including Glide's regular sign-in entry.
                RegFlushKey(HKEY_CURRENT_USER)
            }
            None => match RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_ONCE, RUN_ONCE_NAME) {
                ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                r => r,
            },
        }
    };
    Ok(r.ok()?)
}

/// All of Glide's roles run as Glide.exe. A portable copy can share its folder with unrelated
/// programs. Never wait for those, count them as proof of life, or end them on rollback.
fn running_from(dir: &Path) -> bool {
    glide_processes(dir, false).running
}

#[derive(Default)]
struct ProcessScan {
    running: bool,
    uncertain: bool,
}

impl ProcessScan {
    // Only a confirmed match may be stopped. An incomplete scan must block file replacement
    // without counting as a live app when the helper needs to relaunch the old version.
    fn matches(&mut self, exe: &Path, image: Option<&[u16]>) -> bool {
        let Some(path) = image.filter(|p| !p.is_empty()).and_then(|p| String::from_utf16(p).ok()) else {
            self.uncertain = true;
            return false;
        };
        let same = crate::setup::same_path(Path::new(&path), exe);
        self.running |= same;
        same
    }

    fn gone(&self) -> bool {
        !self.running && !self.uncertain
    }
}

fn glide_processes(dir: &Path, stop: bool) -> ProcessScan {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let exe = dir.join("Glide.exe");
    let mut scan = ProcessScan::default();
    let mut rights = PROCESS_QUERY_LIMITED_INFORMATION;
    if stop {
        rights |= PROCESS_TERMINATE;
    }
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return ProcessScan { uncertain: true, ..Default::default() };
        };
        let mut buf = vec![0u16; 32_768];
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e);
        while more.is_ok() {
            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("Glide.exe") {
                if let Ok(h) = OpenProcess(rights, false, e.th32ProcessID) {
                    let mut len = buf.len() as u32;
                    let image = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                        .ok().and_then(|_| buf.get(..len as usize));
                    if scan.matches(&exe, image) && stop {
                        // Use the very handle we checked. A PID can be reused.
                        let _ = TerminateProcess(h, 1);
                    }
                    let _ = CloseHandle(h);
                } else {
                    scan.uncertain = true;
                }
            }
            more = Process32NextW(snap, &mut e);
        }
        scan.uncertain |= more.is_err_and(|e| e.code() != ERROR_NO_MORE_FILES.to_hresult());
        let _ = CloseHandle(snap);
    }
    scan
}

fn all_gone(dir: &Path, wait: Duration) -> bool {
    let end = Instant::now() + wait;
    while !glide_processes(dir, false).gone() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    true
}

/// Ends the new version, which didn't prove itself.
fn end_all(dir: &Path) -> bool {
    glide_processes(dir, true);
    all_gone(dir, Duration::from_secs(10))
}

/// A program that can't run (a damaged file, a missing library) is an error here, not a window
/// (`dispatch::no_questions_from_windows`).
fn start_glide(dir: &Path, args: &[String]) -> io::Result<Child> {
    let mut c = Command::new(dir.join("Glide.exe"));
    c.args(args).env(STARTED_BY, "1").current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    super::console::no_parent_console(&mut c);
    c.spawn()
}

/// How the running Glide stands. It may be another version, so what it sends is read leniently.
fn health() -> Option<Standing> {
    let c = pipe::connect(1000).ok()?;
    let hello = Msg::Hello { v: ipc::VERSION, role: Role::Launch, pid: std::process::id(), id: None, version: env!("CARGO_PKG_VERSION").into() };
    c.send(&hello).and_then(|_| c.send(&Msg::QueryHealth {})).ok()?;
    let v: serde_json::Value = serde_json::from_str(&c.read_line(2000).ok()?).ok()?;
    serde_json::from_value(v.get("standing")?.clone()).ok()
}

fn prove(dir: &Path, job: &Job) -> Result<(), String> {
    let good = || -> Result<(), String> {
        let h = health().ok_or("it doesn’t answer")?;
        match wrong(&job.before, &h, &job.to) {
            Some(w) => Err(w),
            None if job.before.listening.is_empty() => Ok(()),
            None => reachable(&h, Duration::from_secs(5)),
        }
    };
    let end = Instant::now() + PROVE;
    let mut quiet = None;
    loop {
        match good() {
            Ok(()) => break,
            Err(e) if Instant::now() >= end => return Err(e),
            Err(_) => {}
        }
        // Nothing runs any more: it won't get better.
        if !running_from(dir) {
            if quiet.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(5) {
                return Err("it ended by itself".into());
            }
        } else {
            quiet = None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(STAY);
    // Once more, with a little patience: it may be answering somebody else.
    good().or_else(|_| {
        std::thread::sleep(Duration::from_secs(1));
        good()
    })
}

/// What the folder has, with some patience: a virus scanner may have a file open.
fn look(p: &Place, job: &Job) -> io::Result<Found> {
    let mut tries = 0;
    loop {
        match p.found(job) {
            Err(_) if tries < 20 => tries += 1,
            r => return r,
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// How it ended.
#[derive(Debug, PartialEq)]
enum End {
    New,
    /// The old version is there, or as much of it as is left.
    Old,
    /// The old version isn't there yet.
    Later,
    /// Another version was installed meanwhile: whatever is there stays, and nothing is ended or started.
    Foreign,
}

/// `--finish-update`.
pub fn finish() -> ExitCode {
    crate::viewer_log::start_as("update.log", &format!("{} (update)", crate::version::banner()));
    let keys = keys();
    if !keys.complete() {
        crate::viewer_log!("update: this Glide doesn't update itself, or it runs as administrator");
        return ExitCode::FAILURE;
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let Some(dir) = exe.ancestors().nth(3).map(Path::to_path_buf) else { return ExitCode::FAILURE };
    let p = place(&dir);
    if !crate::setup::same_path(&p.helper(), &exe) {
        crate::viewer_log!("update: this isn't an update's helper");
        return ExitCode::FAILURE;
    }
    // tests/update.ps1: it ends before it has said anything.
    #[cfg(feature = "test-hooks")]
    if crate::util::test_hook("GLIDE_TEST_HELPER_ENDS").is_some_and(|f| Path::new(&f).exists()) {
        return ExitCode::FAILURE;
    }
    let Some(name) = helper_mutex() else { return ExitCode::FAILURE };
    // Held until this process ends.
    let first = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.is_ok_and(|_| unsafe { GetLastError() } != ERROR_ALREADY_EXISTS);
    if !first {
        return ExitCode::SUCCESS;
    }
    let Some(mut job) = p.job() else {
        crate::viewer_log!("update: nothing to do");
        return ExitCode::FAILURE;
    };
    crate::viewer_log!("update: {} to {}, {:?}", job.from, job.to, job.phase);
    if job.phase == Phase::Done {
        return ExitCode::SUCCESS;
    }
    // A fresh exchange requires a durable way back. If the exchange already
    // started, finish it even if another sign-in cannot be arranged.
    let once = run_once(Some(&p.helper()));
    if let Err(e) = &once {
        crate::viewer_log!("update: RunOnce: {e}");
    }
    let end = if job.phase == Phase::Ready {
        let signed = check_prepared(&dir, &p, &job, &keys);
        let fine = once.map_err(|e| format!("Windows wouldn’t go on with it after a restart: {e}")).and(signed).and_then(|_| p.ready(&job).map_err(|e| e.to_string()));
        // Glide waits for this word before it leaves.
        let say = |what: &str| {
            let mut out = io::stdout();
            let _ = writeln!(out, "{what}").and_then(|_| out.flush());
        };
        if let Err(why) = fine {
            crate::viewer_log!("update: not installed: {why}");
            say(&why);
            let _ = run_once(None);
            // After a restart of the computer nobody waits, and Glide may have left it to this one.
            if !running_from(&dir) {
                let _ = start_glide(&dir, &job.args);
            }
            return ExitCode::FAILURE;
        }
        say(READY);
        match exchange(&dir, &p, &mut job, &keys) {
            Ok(()) => prove_or_back(&dir, &p, &mut job),
            // Nothing was exchanged.
            Err(why) if job.phase == Phase::Ready => {
                crate::viewer_log!("update: not installed: {why}");
                let _ = p.give_up(&mut job, &why);
                End::Old
            }
            Err(why) => back(&dir, &p, &mut job, why),
        }
    } else {
        match look(&p, &job).map(|f| (f, resume(job.phase, f))) {
            Ok((Found::Foreign, _)) => End::Foreign,
            Ok((_, Resume::Prove)) => prove_or_back(&dir, &p, &mut job),
            Err(e) => {
                crate::viewer_log!("update: Glide's files can't be read: {e}");
                End::Later
            }
            // The reason from the last try, if there was one.
            _ => {
                let why = job.why.clone().unwrap_or_else(|| "it was stopped half way".into());
                back(&dir, &p, &mut job, why)
            }
        }
    };
    crate::viewer_log!("update: over: {end:?}");
    if end != End::Later {
        if let Err(e) = run_once(None) {
            crate::viewer_log!("update: RunOnce: {e}");
        }
    }
    if matches!(end, End::Old | End::Later) && !running_from(&dir) {
        if let Err(e) = start_glide(&dir, &job.args) {
            crate::viewer_log!("update: Glide doesn't start: {e}");
        }
    }
    if end == End::New { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The new files are there.
fn prove_or_back(dir: &Path, p: &Place, job: &mut Job) -> End {
    if !running_from(dir) {
        if let Err(e) = start_glide(dir, &job.args) {
            crate::viewer_log!("update: Glide {} doesn't start: {e}", job.to);
        }
    }
    let Err(why) = prove(dir, job) else {
        crate::viewer_log!("update: Glide {} runs well", job.to);
        for _ in 0..20 {
            match p.keep(job, &swap::go) {
                Ok(()) => return End::New,
                Err(e) => crate::viewer_log!("update: {e}"),
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        // The next start finds out again.
        return if matches!(p.found(job), Ok(Found::Foreign)) { End::Foreign } else { End::Later };
    };
    back(dir, p, job, why)
}

fn check_prepared(dir: &Path, p: &Place, job: &Job, keys: &Keys) -> Result<(), String> {
    if policy() || app::msi_installed(&dir.join("Glide.exe")) {
        return Err("this copy is managed elsewhere".into());
    }
    if job.from != crate::update::running() {
        return Err("the update was prepared for another version".into());
    }
    // Without both stores nobody knows which keys still count.
    let store = store().ok_or("the settings folder isn't available")?;
    let memory = store.read(memory::PATIENCE).map_err(|e| format!("the settings can’t be read: {e}"))?;
    p.signed(job, keys, &memory)
}

fn exchange(dir: &Path, p: &Place, job: &mut Job, keys: &Keys) -> Result<(), String> {
    if !all_gone(dir, END) {
        return Err("Glide was still running".into());
    }
    // The old app may have saved newer state while closing. The paired reader
    // checks again here, before swap rechecks the files. Recovery needs no list.
    check_prepared(dir, p, job, keys)?;
    p.swap(job, &swap::go).map_err(|e| format!("its files couldn’t be replaced: {e}"))
}

fn back(dir: &Path, p: &Place, job: &mut Job, why: String) -> End {
    crate::viewer_log!("update: going back to {}: {why}", job.from);
    // Before anything is ended: it may be another version that somebody has just installed.
    match look(p, job) {
        Ok(Found::Foreign) => return End::Foreign,
        Ok(_) => {}
        Err(e) => {
            crate::viewer_log!("update: Glide's files can't be read: {e}");
            return End::Later;
        }
    }
    // The new version, which didn't prove itself.
    if !end_all(dir) {
        crate::viewer_log!("update: can't confirm Glide stopped, deferring rollback");
        return End::Later;
    }
    // A program that was just ended may keep its file for a moment, and a virus scanner may look at it.
    let mut last = String::new();
    for _ in 0..20 {
        if !all_gone(dir, Duration::from_secs(1)) {
            return End::Later;
        }
        match p.undo(job, &why, &swap::go) {
            Ok(()) => return End::Old,
            Err(_) if matches!(p.found(job), Ok(Found::Foreign)) => return End::Foreign,
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    crate::viewer_log!("update: can't go back now: {last}");
    if let Err(e) = p.stuck(job, &why) {
        crate::viewer_log!("update: {e}");
    }
    if job.old == OldOne::Gone { End::Old } else { End::Later }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_images_neither_authorize_stopping_nor_prove_the_app_is_gone() {
        let long = format!(r"C:\{}Glide.exe", "folder\\".repeat(160));
        let exe = Path::new(&long);
        for image in [None, Some(&[][..]), Some(&[0xd800][..])] {
            let mut scan = ProcessScan::default();
            assert!(!scan.matches(exe, image));
            assert!(!scan.running && !scan.gone());
        }
        let mut scan = ProcessScan::default();
        assert!(!scan.matches(exe, Some(&r"C:\Other\Glide.exe".encode_utf16().collect::<Vec<_>>())));
        assert!(scan.gone());
        assert!(scan.matches(exe, Some(&long.encode_utf16().collect::<Vec<_>>())));
        assert!(scan.running && !scan.gone());
    }

    #[test]
    fn asking_whether_a_folder_can_be_changed_leaves_nothing_there() {
        let dir = std::env::temp_dir().join(format!("glide-writable-{}", std::process::id()));
        assert!(!writable(&dir), "there is no such folder");
        std::fs::create_dir(&dir).unwrap();
        let (first, second) = (writable(&dir), writable(&dir));
        let left = std::fs::read_dir(&dir).unwrap().count();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((first, second, left), (true, true, 0));
    }

    /// Two copies of this test program, both waiting on their parent's pipe. Only the one
    /// named Glide.exe belongs to the update, even in the very same folder.
    #[test]
    fn rollback_leaves_neighbors_running() {
        use std::os::windows::process::CommandExt;
        const CHILD: &str = "GLIDE_TEST_ROLLBACK_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let mut line = String::new();
            let _ = io::stdin().read_line(&mut line);
            return;
        }
        let dir = std::env::temp_dir().join(format!("glide-neighbors-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let start = |name: &str| {
            let path = dir.join(name);
            std::fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
            Command::new(path).env(CHILD, "1").args(["--exact", "win::update::tests::rollback_leaves_neighbors_running"])
                .creation_flags(CREATE_NO_WINDOW.0).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap()
        };
        let mut other = start("Other.exe");
        assert!(!running_from(&dir));
        let mut glide = start("Glide.exe");
        assert!(running_from(&dir));
        assert!(end_all(&dir));
        assert!(!running_from(&dir));
        assert!(!glide.wait().unwrap().success());
        assert!(other.try_wait().unwrap().is_none());
        assert!(other.wait().unwrap().success());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn closing_windows_cannot_override_other_activity() {
        let mut u = app::InUse { host: HostSession::None, windows: true, prompt: false, hold: false };
        assert!(busy(&u, &Asked::Here));
        assert!(!busy(&u, &Asked::HereNow));
        for host in [HostSession::Direct, HostSession::Cloud, HostSession::Files] {
            u.host = host;
            assert!(busy(&u, &Asked::HereNow));
        }
        let viewer = Asked::Viewer("Laptop".into(), "key".into());
        u.windows = false;
        u.host = HostSession::Direct;
        assert!(!busy(&u, &viewer));
        u.hold = true;
        assert!(busy(&u, &viewer));
        u.host = HostSession::None;
        assert!(busy(&u, &Asked::HereNow));
        u.hold = false;
        u.prompt = true;
        assert!(busy(&u, &Asked::HereNow));
    }

    #[test]
    fn old_keys_in_the_registry() {
        let name = w!("WithdrawnUpdateKeysTest");
        let r = Registry(name);
        let clear = || {
            let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, OWN, name) };
        };
        clear();
        assert!(r.read().unwrap().is_empty());
        let (a, b) = ("a+/=".to_string(), "b".repeat(44));
        r.add(std::slice::from_ref(&a)).unwrap();
        r.add(&[a.clone(), b.clone()]).unwrap();
        r.add(&[]).unwrap();
        assert_eq!(r.read().unwrap(), [a.clone(), b]);
        // Something else under this name: nothing is known, and the next key makes it right.
        let text = wide("x");
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, OWN, name, REG_SZ.0, Some(text.as_ptr().cast()), 4) }.ok().unwrap();
        assert!(r.read().unwrap().is_empty());
        r.add(std::slice::from_ref(&a)).unwrap();
        assert_eq!(r.read().unwrap(), [a]);
        clear();
    }
}

//! File transfer UI glue (docs/PROTOCOL.md §6; the logic is in `crate::files`):
//!
//! - PC → Mac: files/folders dropped onto the viewer window (`win::drop`, or `DragAcceptFiles` /
//!   WM_DROPFILES without it) are queued on the `files::Service`.
//! - Mac → PC: Ctrl+Alt+Shift+V asks the host for the files copied in Finder (FilePull); the Mac
//!   menu "Send Files to Viewer…" pushes offers directly. Files land in `<Downloads>\Glide`
//!   (config `download_dir`), marked with Mark-of-the-Web, and are never opened: the completion
//!   notification only opens the folder in Explorer (with the item selected).
//! - Files copied in Explorer can be pasted there (§6.8, `viewer::copied`; `win::clipboard` reads them).
//! - Files copied in Finder are also on the Windows clipboard (§6.7, `crate::paste`,
//!   `win::paste`): Ctrl+V in Explorer pastes them there.
//! - Progress is shown as a toast line; Ctrl+Alt+Shift+X or the tray menu cancels.
//!
//! Notices from the service threads are queued and handled on the UI thread (WM_APP_FILES).

use crate::config::Config;
use crate::drops::Folder;
use crate::files::kept::{Who, PAUSED};
use crate::files::{self, count_files, human_bytes, Limits, Notice, Service, ServiceConfig, Transferred};
use crate::net::Sender;
use crate::paste::{self, Paste};
use crate::host::clipboard::CopiedFiles;
use crate::viewer::copied::{CopiedHere, Hooks};
use crate::protocol::{FileMsg, HostType, FILE_CAPS_RECEIVE, FILE_CAPS_SEND};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Posted to the viewer window when notices are queued.
pub const WM_APP_FILES: u32 = WM_APP + 0x70;

struct Ctx {
    service: Service,
    limits: Limits,
    paste: Paste,
    /// Files copied here, for the other computer to paste.
    copied: CopiedHere,
    /// Puts copied files on the clipboard (None: the thread didn't start).
    placer: OnceLock<super::paste::Placer>,
    hwnd: AtomicIsize,
    notices: Mutex<VecDeque<Notice>>,
    /// What the "open folder" action shows: the last received items (or the download folder).
    last_received: Mutex<Option<(PathBuf, Vec<PathBuf>)>>,
    enabled: bool,
    test_sent: AtomicBool,
}

static CTX: OnceLock<Ctx> = OnceLock::new();

/// A folder of the user, wherever they moved it.
pub(crate) fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    // SAFETY: the string is Windows' until it is freed, after it was copied.
    let known = unsafe {
        SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok().map(|p| {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            PathBuf::from(s)
        })
    };
    known.filter(|p| !p.as_os_str().is_empty())
}

/// `<Downloads>\Glide` (the user's real Downloads folder, even if relocated).
pub(crate) fn default_download_dir() -> PathBuf {
    let downloads = known_folder(&FOLDERID_Downloads)
        .or_else(|| std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join("Downloads")));
    files::default_download_dir(downloads).unwrap_or_else(|| PathBuf::from("Glide"))
}

pub fn service_config(c: &Config) -> ServiceConfig {
    let dir = c.download_dir.as_deref().map(|d| PathBuf::from(expand_env(d))).unwrap_or_else(default_download_dir);
    ServiceConfig {
        download_dir: dir,
        limits: Limits { max_total_bytes: c.file_max_total_bytes, max_files: c.file_max_files },
        receive: c.file_receive,
        mark: files::mark_downloaded,
        host_role: false,
    }
}

/// `%USERPROFILE%\...` style variables in the configured folder.
pub(crate) fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) => {
                let name = &after[..j];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[j + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Is this process elevated (UAC "Run as administrator")?
fn elevated() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
        let _ = CloseHandle(tok);
        ok && e.TokenIsElevated != 0
    }
}

/// UI thread, once, after the window exists. Returns a message for the user, if any.
pub fn init(hwnd: HWND, c: &Config) -> Option<String> {
    let cfg = service_config(c);
    crate::viewer_log!(
        "files: transfer {} — receive {} into {}, limits {} / {} files",
        if c.file_transfer { "on" } else { "off" },
        if c.file_receive { "on" } else { "off" },
        cfg.download_dir.display(),
        human_bytes(cfg.limits.max_total_bytes),
        cfg.limits.max_files
    );
    let hooks = Hooks { limits: cfg.limits, locked: Box::new(|| crate::host::win::desktop::lock().is_locked("files")), settled: Box::new(super::clipboard::settled), notify: Box::new(on_notice) };
    let copied = CopiedHere::new(hooks, super::clipboard::is_active());
    let paste = Paste::new(paste::End::Viewer, cfg.limits, cfg.receive, on_paste_event);
    let limits = cfg.limits;
    let service = Service::start(cfg, on_notice);
    paste.switch(super::clipboard::is_active());
    let _ = CTX.set(Ctx {
        service,
        limits,
        paste: paste.clone(),
        copied,
        placer: OnceLock::new(),
        hwnd: AtomicIsize::new(hwnd.0 as isize),
        notices: Mutex::new(VecDeque::new()),
        last_received: Mutex::new(None),
        enabled: c.file_transfer,
        test_sent: AtomicBool::new(false),
    });
    if !c.file_transfer {
        return None;
    }
    // It may have got the keyboard before.
    set_keyboard(unsafe { GetForegroundWindow() } == hwnd);
    if c.file_receive {
        match super::paste::Placer::start(paste) {
            Ok(p) => {
                let _ = CTX.get().map(|c| c.placer.set(p));
            }
            Err(e) => crate::viewer_log!("paste: no clipboard thread: {e}"),
        }
    }
    accept(hwnd);
    std::thread::spawn(Folder::clean);
    // The UIPI message filter is deliberately left strict: relaxing it for an elevated viewer
    // would let any lower-integrity process post WM_DROPFILES and make us send arbitrary files to
    // the Mac. Elevated, drops from a normal Explorer are blocked by Windows; say so.
    if elevated() {
        crate::viewer_log!("files: running elevated: drag & drop from Explorer is blocked by Windows (UIPI); use the Glide menu's Send files…");
        return Some("Drag & drop is disabled while Glide runs as administrator — use the Glide menu → Files → Send files…".into());
    }
    None
}

/// UI thread: files can be dropped onto this window.
pub(super) fn accept(hwnd: HWND) {
    unsafe { DragAcceptFiles(hwnd, true) };
    super::drop::register(hwnd);
}

impl Ctx {
    /// Hands a notice to the UI thread.
    fn notify(&self, n: Notice) {
        self.notices.lock().unwrap().push_back(n);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd.load(Ordering::Relaxed) as *mut _)), WM_APP_FILES, WPARAM(0), LPARAM(0));
        }
    }
}

/// Any thread.
fn on_notice(n: Notice) {
    let Some(ctx) = CTX.get() else { return };
    if let Notice::Audit { session, sent, what, .. } = n {
        return audit(session, sent, &what);
    }
    ctx.notify(n);
}

/// Records what went over, for the session it belongs to: that one may have ended, and the next
/// one begun.
fn audit(session: Option<String>, sent: bool, what: &Transferred) {
    if let (Some(a), Some(sid)) = (super::managed::agent(), session) {
        a.audit.files(&sid, sent, what.files, what.bytes, &what.names, what.partial);
    }
}

/// Any thread: files copied on the Mac, and what became of pasting them.
fn on_paste_event(e: paste::Event) {
    let Some(ctx) = CTX.get() else { return };
    match e {
        paste::Event::Changed => {
            if let Some(p) = ctx.placer.get() {
                p.changed();
            }
        }
        paste::Event::Failed(m) => ctx.notify(Notice::Failed(m)),
        paste::Event::Info(m) => ctx.notify(Notice::Info(m)),
        paste::Event::Quiet => ctx.notify(Notice::Info(paste::QUIET_TEXT.into())),
        paste::Event::Pasted { files, bytes, names, session } => {
            crate::viewer_log!("paste: {} pasted ({})", count_files(files), human_bytes(bytes));
            audit(session, false, &Transferred { files, bytes, names, partial: false });
        }
    }
}

fn ctx() -> Option<&'static Ctx> {
    CTX.get().filter(|c| c.enabled)
}

/// Queue `paths`, unless a managed session doesn't allow files toward the host (the transport
/// filter would refuse them anyway; this says why). Returns the refusal to show.
fn send_checked(c: &Ctx, paths: Vec<PathBuf>) -> Option<String> {
    let refused = refused();
    if refused.is_none() {
        c.service.send_paths(paths);
    }
    refused
}

fn refused() -> Option<String> {
    let no = super::managed::active().is_some_and(|a| !a.permissions.effective().files.to_host());
    no.then(|| "Your organization doesn't allow sending files in this session".into())
}

/// Session thread: a connection is up.
pub fn connected(sender: Sender, host_key: [u8; 32]) {
    let Some(c) = ctx() else { return };
    let send: files::SendFn = Arc::new(move |m: &FileMsg, bulk: bool| {
        let pt = m.encode();
        if bulk {
            sender.send_bulk_plaintext(&pt)
        } else {
            sender.send_plaintext(&pt)
        }
    });
    let session = super::managed::active().map(|a| a.session_id);
    c.paste.connected(send.clone(), session.clone());
    let allowed = super::managed::active().is_none_or(|a| a.permissions.allows_copied_files_to_host());
    // A managed session goes on only with what the same signed-in user's session left, never with a direct
    // connection's. Without a user the session's own id: that matches nothing.
    let who = Who { key: host_key, user: session.as_ref().map(|s| super::managed::user_id().unwrap_or_else(|| s.clone())) };
    c.copied.connected(send.clone(), session.clone(), allowed, who.clone());
    // Where the host's files can't be pasted, nothing that waited goes on.
    if super::managed::active().is_none_or(|a| a.permissions.allows_copied_files_to_viewer()) {
        c.paste.identify(who.clone());
    }
    c.service.connected_to(send, session, Some(who));
}

/// The connection is gone. Transfers and pastes go on when it is back, if the host can (§6.9).
pub fn lost() {
    if let Some(c) = ctx() {
        c.paste.lost();
        c.copied.lost();
        c.service.lost();
    }
}

/// The user disconnected or quits: transfers and pastes end, also those that wait for the connection.
pub fn left() {
    if let Some(c) = ctx() {
        c.paste.disconnected();
        c.copied.disconnected();
        c.service.disconnected();
    }
}

/// The app is quitting and the connection is closed: waits, at most `wait`, until what it
/// transferred is in the audit queue.
pub(super) fn settle(wait: std::time::Duration) {
    if let Some(c) = ctx() {
        c.paste.disconnected();
        c.copied.disconnected();
        c.service.disconnected();
        c.service.settle(wait);
    }
}

/// Clipboard sync was switched: when off, files copied on the host leave the clipboard, those copied here
/// are taken back, and a paste of them ends.
pub(super) fn switch_copied(on: bool) {
    if let Some(c) = ctx() {
        c.paste.switch(on);
        c.copied.switch(on);
    }
}

/// UI thread: the viewer window got or lost the keyboard. Files copied while another window had it are
/// announced now, if they are still on the clipboard.
pub(super) fn set_keyboard(on: bool) {
    if let Some(c) = ctx() {
        c.copied.set_keyboard(on);
        if on {
            super::clipboard::look();
        }
    }
}

/// The host can paste files copied here.
pub(super) fn announces() -> bool {
    ctx().is_some_and(|c| c.copied.announces())
}

// These three on `win::clipboard`'s thread.

pub(super) fn copied_here(paths: Vec<PathBuf>) {
    if let Some(c) = ctx() {
        c.copied.announce(paths);
    }
}

/// Something else is on the clipboard now.
pub(super) fn replaced_here() {
    if let Some(c) = ctx() {
        c.copied.withdraw();
    }
}

pub(super) fn look_here() {
    if let Some(c) = ctx() {
        c.copied.look();
    }
}

/// UI thread, at exit: nothing may stay on the clipboard that only this process can deliver.
pub(super) fn shutdown() {
    let Some(c) = ctx() else { return };
    c.service.disconnected();
    c.copied.disconnected();
    c.paste.disconnected();
    if let Some(p) = c.placer.get() {
        p.stop();
    }
}

/// Receive thread: a file message from the host.
pub fn incoming(m: FileMsg) {
    let Some(c) = ctx() else { return };
    if c.paste.wants(&m) {
        if let FileMsg::Clip { items: 1.., .. } = m {
            if !super::clipboard::is_active() {
                return; // like other clipboard contents while sync is off
            }
            super::clipboard::files_copied();
        }
        return c.paste.on_message(m);
    }
    if c.copied.incoming(&m) {
        return;
    }
    if let FileMsg::Caps { flags, max_total_bytes, max_files } = &m {
        crate::viewer_log!("files: host caps flags {flags:#x}, accepts up to {} / {max_files} files", human_bytes(*max_total_bytes));
        // Test hook: GLIDE_TEST_SEND_FILES="C:\a;C:\b" sends these once the host is ready
        // (drag & drop can't be scripted over SSH).
        if let Some(v) = crate::util::test_hook("GLIDE_TEST_SEND_FILES") {
            if !c.test_sent.swap(true, Ordering::Relaxed) {
                let paths: Vec<PathBuf> = v.split(';').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
                let svc = c.service.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    crate::viewer_log!("files: test hook sending {} item(s)", paths.len());
                    svc.send_paths(paths);
                });
            }
        }
    }
    if let FileMsg::Caps { flags, max_total_bytes, max_files } = m {
        c.paste.set_caps(flags);
        c.copied.caps(flags, Limits { max_total_bytes, max_files });
    }
    c.service.on_message(m);
}

/// The files and folders in a drop or on the clipboard (`CF_HDROP`).
///
/// # Safety
/// `hdrop` is valid.
pub(crate) unsafe fn dropped(hdrop: HDROP) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    (0..DragQueryFileW(hdrop, u32::MAX, None))
        .map(|i| {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
            PathBuf::from(std::ffi::OsString::from_wide(&buf[..got.min(len)]))
        })
        .collect()
}

/// WM_DROPFILES: send the dropped files/folders to the Mac.
pub fn on_drop(hdrop: HDROP) -> Option<String> {
    // SAFETY: the message hands it over, and it isn't used after this.
    let paths = unsafe {
        let paths = dropped(hdrop);
        DragFinish(hdrop);
        paths
    };
    send_dropped(paths)
}

/// UI thread: paths dropped onto the window (`win::drop`).
pub(super) fn on_paths(paths: Vec<PathBuf>) {
    if let (Some(c), Some(said)) = (ctx(), send_dropped(paths)) {
        c.notify(Notice::Info(said));
    }
}

/// UI thread: files that aren't on the disk are dropped, and this much may be fetched. None: they can't be
/// sent, and the user hears why. Else also the number for `on_fetched`.
pub(super) fn may_fetch() -> Option<(u64, Limits)> {
    let c = ctx()?;
    let no = match c.service.peer_flags() {
        None => Some("Not connected — files not sent".into()),
        Some(f) if f & FILE_CAPS_RECEIVE == 0 => Some(format!("{} doesn't accept files", capital(the_host()))),
        Some(_) => refused(),
    };
    let said = no.clone().unwrap_or_else(|| "Getting the files from that program…".into());
    c.notify(Notice::Info(said));
    no.is_none().then(|| (c.service.fetching(), c.limits))
}

/// Any thread: they were fetched, or not.
pub(super) fn on_fetched(id: u64, got: super::drop::Fetched) {
    let Some(c) = ctx() else { return };
    crate::viewer_log!("files: a drop of files that aren't on the disk: {} item(s) fetched", got.as_ref().map_or(0, |g| g.0.len()));
    // Again: getting them may have taken a while.
    c.service.fetched(id, got.and_then(|g| refused().map_or(Ok(g), Err)));
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn send_dropped(paths: Vec<PathBuf>) -> Option<String> {
    let c = ctx()?;
    crate::viewer_log!("files: dropped {} item(s)", paths.len());
    if paths.is_empty() {
        return None;
    }
    let first = paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let what = if paths.len() == 1 { format!("“{first}”") } else { format!("{} items", paths.len()) };
    if let Some(refused) = send_checked(c, paths) {
        return Some(refused);
    }
    Some(format!("Sending {what} to {}…", the_host()))
}

/// "the Mac", "the other PC" or "the other computer". On the UI thread.
fn the_host() -> &'static str {
    HostType::the(super::app::host_type())
}

/// Ctrl+Alt+Shift+V: ask the Mac for the files copied in Finder.
pub fn pull() -> String {
    let Some(c) = ctx() else { return "File transfer is turned off (config file_transfer)".into() };
    if c.service.peer_flags().is_some_and(|f| f & FILE_CAPS_SEND == 0) {
        return "This host can't send files".into();
    }
    match c.service.pull() {
        Ok(()) if HostType::is_mac(super::app::host_type()) => "Asking the Mac for the files copied in Finder…".into(),
        Ok(()) => format!("Asking {} for the files copied there…", the_host()),
        Err(e) => format!("Can't paste files: {e}"),
    }
}

/// Ctrl+Alt+Shift+X / tray: cancel transfers.
pub fn cancel() -> String {
    match ctx() {
        // All, always: pastes and a transfer can run at once.
        Some(c) if c.service.cancel_all() | c.paste.cancel_all() | c.copied.cancel_all() => "File transfer cancelled".into(),
        _ => "No file transfer in progress".into(),
    }
}

/// FileCaps flags of the connected host (None: not negotiated).
pub fn peer_flags() -> Option<u32> {
    ctx()?.service.peer_flags()
}

/// Menu "Send files…" / "Send folder…": native picker (multi-select) → send to the Mac.
/// Returns a toast, or None if the user cancelled.
pub fn pick_and_send(hwnd: HWND, folders: bool) -> Option<String> {
    let c = ctx()?;
    let paths = match pick(hwnd, folders) {
        Ok(p) => p,
        Err(e) => return Some(format!("Can't open the file picker: {e}")),
    };
    if paths.is_empty() {
        return None;
    }
    crate::viewer_log!("files: picked {} item(s)", paths.len());
    let what = match paths.as_slice() {
        [one] => format!("“{}”", one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        many => format!("{} items", many.len()),
    };
    if let Some(refused) = send_checked(c, paths) {
        return Some(refused);
    }
    Some(format!("Sending {what} to {}…", the_host()))
}

/// IFileOpenDialog with FOS_ALLOWMULTISELECT (+ FOS_PICKFOLDERS for folders), file-system items only.
fn pick(hwnd: HWND, folders: bool) -> windows::core::Result<Vec<PathBuf>> {
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    unsafe {
        // The UI thread is (or becomes) an STA; S_FALSE / RPC_E_CHANGED_MODE are fine here.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let mut opts = dlg.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        if folders {
            opts |= FOS_PICKFOLDERS;
        } else {
            opts |= FOS_FILEMUSTEXIST;
        }
        dlg.SetOptions(opts)?;
        let title: Vec<u16> =
            format!("Send {} to {}", if folders { "folders" } else { "files" }, the_host()).encode_utf16().chain(std::iter::once(0)).collect();
        dlg.SetTitle(PCWSTR(title.as_ptr()))?;
        dlg.SetOkButtonLabel(w!("Send"))?;
        if let Err(e) = dlg.Show(Some(hwnd)) {
            return if e.code() == HRESULT::from(ERROR_CANCELLED) {
                Ok(Vec::new())
            } else {
                Err(e)
            };
        }
        let items = dlg.GetResults()?;
        let mut out = Vec::new();
        for i in 0..items.GetCount()? {
            let p = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            if !s.is_empty() {
                out.push(PathBuf::from(s));
            }
        }
        Ok(out)
    }
}

pub fn busy() -> bool {
    ctx().is_some_and(|c| c.service.busy() || c.paste.busy() || !c.copied.progress().is_empty())
}

pub fn enabled() -> bool {
    ctx().is_some()
}

/// One status line while transfers run (shown as a toast).
pub fn progress_line() -> Option<String> {
    let c = ctx()?;
    let mut p = c.service.progress();
    p.extend(c.paste.progress());
    p.extend(c.copied.progress());
    files::progress_line(&p, the_host())
}

/// What the UI should show for one notice: (toast text, optional balloon (title, body)), and the
/// line for the log, which never names a file.
pub struct Shown {
    pub toast: String,
    pub log: String,
    pub balloon: Option<(String, String)>,
}

/// UI thread (WM_APP_FILES): drain the queued notices.
pub fn take_notices() -> Vec<Shown> {
    let Some(c) = CTX.get() else { return Vec::new() };
    let drained: Vec<Notice> = c.notices.lock().unwrap().drain(..).collect();
    drained
        .into_iter()
        .filter_map(|n| {
            if let Notice::Received { dir, items, .. } = &n {
                *c.last_received.lock().unwrap() = Some((dir.clone(), items.clone()));
            }
            shown(n, the_host())
        })
        .collect()
}

/// `host`: `the_host()`.
fn shown(n: Notice, host: &str) -> Option<Shown> {
    Some(match n {
        Notice::Received { files, bytes, dir, .. } => Shown {
            log: format!("received {} ({})", count_files(files), human_bytes(bytes)),
            toast: format!("Received {} ({}) — click the Glide notification or use the tray to open the folder", count_files(files), human_bytes(bytes)),
            balloon: Some((format!("Received {} from {host}", count_files(files)), format!("Saved to {}. Click to show in Explorer.", dir.display()))),
        },
        Notice::Sent { files, bytes } => Shown {
            log: format!("sent {} ({})", count_files(files), human_bytes(bytes)),
            toast: format!("Sent {} ({}) to {host}", count_files(files), human_bytes(bytes)),
            balloon: None,
        },
        // The progress line takes over.
        Notice::Started { .. } | Notice::GoesOn { .. } | Notice::Audit { .. } => return None,
        Notice::Paused => Shown { log: "transfers wait for the connection".into(), toast: PAUSED.into(), balloon: None },
        Notice::Failed(m) => {
            Shown { log: "a transfer failed; the reason was shown".into(), toast: m.clone(), balloon: Some(("Glide file transfer".into(), m)) }
        }
        Notice::Info(m) => Shown { log: "a note was shown".into(), toast: m, balloon: None },
    })
}

/// Show the received files in Explorer (selected), never open them.
pub fn open_folder() {
    let Some(c) = CTX.get() else { return };
    let last = c.last_received.lock().unwrap().clone();
    let dir = c.service.download_dir();
    let (folder, select) = match last {
        Some((d, items)) => (d, items.into_iter().next()),
        None => (dir, None),
    };
    let _ = std::fs::create_dir_all(&folder);
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    unsafe {
        match select {
            Some(item) => {
                let args = wide(&format!("/select,\"{}\"", item.display()));
                ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(args.as_ptr()), None, SW_SHOWNORMAL);
            }
            None => {
                let f = wide(&folder.display().to_string());
                // "explore" opens the folder itself in Explorer (a folder is never "run").
                ShellExecuteW(None, w!("explore"), PCWSTR(f.as_ptr()), None, None, SW_SHOWNORMAL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_names_no_file() {
        let p = PathBuf::from(r"C:\dl\secret.txt");
        for n in [
            Notice::Received { files: 1, bytes: 5, dir: r"C:\dl\secret".into(), items: vec![p] },
            Notice::Failed("secret.txt changed".into()),
            Notice::Info("Skipped 1 file: secret.lnk".into()),
        ] {
            let s = shown(n, "the Mac").unwrap();
            assert!(!s.log.is_empty() && !s.log.contains("secret"), "{}", s.log);
        }
    }

    #[test]
    fn env_expansion() {
        std::env::set_var("GLIDE_T_X", "C:\\Users\\me");
        assert_eq!(super::expand_env("%GLIDE_T_X%\\Downloads"), "C:\\Users\\me\\Downloads");
        assert_eq!(super::expand_env("100%"), "100%");
        assert_eq!(super::expand_env("%NOPE_NOT_SET_X%\\a"), "%NOPE_NOT_SET_X%\\a");
    }
}

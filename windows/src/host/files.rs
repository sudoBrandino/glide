//! The host's side of file transfer (docs/PROTOCOL.md §6) without anything platform-specific, for
//! one session: transfers both ways (`files::Service`), files copied here for the viewer to paste
//! (`copied::Copied`), files copied on the viewer to paste here (`paste::Paste`), the settings, the
//! session's permissions and the audit record. The platform's part is a `FileDesk`.

use super::clipboard::ClipOptions;
use super::file_window::{FileWindow, Ways};
use super::folders::Places;
use super::log;
use super::person::{Person, Visitor};
use crate::cloud::audit::AuditQueue;
use crate::cloud::{Direction, Permissions};
use super::clipboard::CopiedFiles;
use crate::copied::{self, Copied, LOCKED};
use crate::files::kept::{Kept, Who};
use crate::files::{self, count_files, human_bytes, status, Limits, MarkFn, Notice, SendFn, Service, ServiceConfig, Transferred};
use crate::net::Sender;
use crate::paste::{self, End, Paste};
use crate::protocol::{FileMsg, FolderMsg, HostMsg, CAP_CLIPBOARD, CAP_CLIPBOARD_SWITCH, CAP_FILES, CAP_FILE_CLIP, CAP_VIEWER_FILE_CLIP, FILE_CAPS_CLIP, FILE_CAPS_FOLDERS, FILE_CAPS_PASTE, FILE_CAPS_PASTE_RESUME, FILE_CAPS_RECEIVE, FILE_CAPS_RESUME, FILE_CAPS_SEND};
use crate::tailscale::clean_display;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// How long the end of a session waits for the last transfers to be recorded.
const SETTLE: Duration = Duration::from_secs(3);

/// host.json `"files": {"enabled": true, "receive": true, "downloadDir": "…", "maxTotalBytes": …, "maxFiles": …}`, as
/// on the Mac. Its `folders` counts at once (`folders_on`).
#[derive(Debug, Clone, PartialEq)]
pub struct FileOptions {
    pub enabled: bool,
    pub receive: bool,
    pub download_dir: Option<String>,
    pub limits: Limits,
}

impl Default for FileOptions {
    fn default() -> FileOptions {
        FileOptions { enabled: true, receive: true, download_dir: None, limits: Limits::default() }
    }
}

impl FileOptions {
    pub fn from_config(c: &super::trust::HostConfig) -> FileOptions {
        let get = |k: &str| c.extra.get("files").and_then(|v| v.get(k));
        let on = |k: &str| get(k).and_then(|v| v.as_bool()).unwrap_or(true);
        let d = Limits::default();
        FileOptions {
            enabled: on("enabled"),
            receive: on("receive"),
            download_dir: get("downloadDir").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            limits: Limits {
                max_total_bytes: get("maxTotalBytes").and_then(|v| v.as_u64())
                    .filter(|n| *n <= Limits::MAX_CONFIGURED.max_total_bytes).unwrap_or(d.max_total_bytes),
                max_files: get("maxFiles").and_then(|v| v.as_u64()).and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n <= Limits::MAX_CONFIGURED.max_files).unwrap_or(d.max_files),
            },
        }
    }
}

/// Paired computers may look through the folders here (§15): host.json `"files": {"folders": true}`. On unless it was
/// turned off, or file transfer was.
pub fn folders_on(c: &super::trust::HostConfig) -> bool {
    let on = |k: &str| c.extra.get("files").and_then(|v| v.get(k)).and_then(|v| v.as_bool()).unwrap_or(true);
    on("enabled") && on("folders")
}

/// The files on the clipboard; none = something else is on it.
#[derive(Debug, Default, PartialEq)]
pub struct OnClipboard {
    pub paths: Vec<PathBuf>,
    /// The program that copied them marked them as a secret (`ClipSync::changed_to_files`).
    pub concealed: bool,
}

/// Keeps the clipboard in step with `Paste::current`: it holds a promise of those files, or not.
pub trait Promise: Send + Sync {
    /// `Paste::current` changed. Returns at once.
    fn changed(&self);
    /// Takes the promise off the clipboard if it is still there. Waits briefly for it.
    fn stop(&self);
}

/// What only the platform knows. Called from any thread.
pub trait FileDesk: Send + Sync {
    /// Where received files go: `configured` (host.json `downloadDir`) or `Glide` in the user's
    /// Downloads folder.
    fn download_dir(&self, configured: Option<&str>) -> PathBuf;
    /// The files on the clipboard now. May take a while.
    fn copied(&self) -> Result<OnClipboard, String>;
    /// This computer is locked now (`Screen::locked`), or a screen saver that asks for a password
    /// runs: nobody may take files that were copied here, however they ask.
    fn locked(&self) -> bool;
    /// Marks received files as downloaded (§6.6).
    fn mark(&self) -> MarkFn {
        crate::files::mark_downloaded
    }
    /// Starts to offer the files of `paste` to this computer's programs. None: this platform can't
    /// promise files before they are here (§6.8), so the viewer isn't asked to announce any.
    fn promise(&self, _paste: Paste) -> Option<Result<Box<dyn Promise>, String>> {
        None
    }
    /// A promise that an earlier session's desk made goes on in this session (§6.9).
    fn take_over(&self) {}
    /// The folders that a viewer may look through (§15). None: this platform has no file window yet.
    fn places(&self) -> Option<Places> {
        None
    }
    /// Something the person at this computer may want to see. Logged already.
    fn notice(&self, _viewer: &str, _n: &Notice) {}
}

/// Why `gate` keeps something out.
pub const NOBODY: &str = "Nobody at the other computer has allowed it";

/// Who a session is with, and what it may do.
pub struct SessionInfo {
    pub id: u64,
    pub viewer: String,
    /// The viewer's `codec_caps`.
    pub caps: u32,
    /// Managed sessions only.
    pub perms: Option<Permissions>,
    pub audit: Option<(Arc<AuditQueue>, String)>,
    /// Whose transfers these are, for the next session (§6.9).
    pub who: Who,
    /// The connection is only for files (§15.1).
    pub files_only: bool,
}

/// Adds to a session's audit record. True: this computer sent them.
type Record = Arc<dyn Fn(bool, &Transferred) + Send + Sync>;

/// Files copied on the viewer's computer, for programs here. After a lost connection the next session with that
/// viewer has it, so that what they are pasting goes on (§6.9).
struct Pasting {
    paste: Paste,
    promise: Arc<OnceLock<Box<dyn Promise>>>,
    /// The session that has it, and its record. None: it waits for the next one.
    session: Arc<Mutex<Option<(u64, Record)>>>,
}

/// A session's part of it.
struct HasPasting {
    shared: Arc<Pasting>,
    /// For `Paste::ended` and `Kept::leave_pasting`.
    gen: u64,
    by: u64,
}

pub struct SessionFiles {
    service: Service,
    /// None = the viewer doesn't announce its copied files, this desktop can't promise them, or the
    /// session doesn't allow it.
    pasting: Option<HasPasting>,
    /// None = the viewer can't paste them, or the session doesn't allow it.
    copied: Option<Copied>,
    /// None = the session doesn't allow it, or it is turned off here.
    window: Option<FileWindow>,
    desk: Arc<dyn FileDesk>,
    send: SendFn,
    /// The FileCaps flags, until they are sent.
    flags: Mutex<Option<u32>>,
    limits: Limits,
    to_viewer: bool,
    /// host.json `clipboard.syncConcealed`.
    sync_concealed: bool,
    /// What the next session with this viewer may go on with (§6.9), and whose it is.
    kept: Kept,
    who: Who,
    /// A `FilePull` is being answered.
    pulling: AtomicBool,
    id: u64,
}

impl CopiedFiles for SessionFiles {
    fn announces(&self) -> bool {
        self.copied.is_some()
    }
    fn announce(&self, paths: Vec<PathBuf>) {
        if let Some(c) = &self.copied {
            c.announce(paths);
        }
    }
    fn withdraw(&self) {
        if let Some(c) = &self.copied {
            c.withdraw();
        }
    }
    fn begin(&self) {
        SessionFiles::begin(self, true);
    }
}

impl SessionFiles {
    /// None = not negotiated, turned off here, or not allowed in this session. `kept`: what the session before
    /// left there may go on.
    pub fn start(desk: Arc<dyn FileDesk>, o: &FileOptions, clip: ClipOptions, tx: &Sender, s: SessionInfo, kept: Kept, person: Arc<dyn Person>) -> Option<Arc<SessionFiles>> {
        let perms = s.perms.map(Permissions::effective);
        let dir = perms.map_or(Direction::Both, |p| p.files);
        let receive = o.receive && dir.to_host();
        // What is on the clipboard here, which may be told to keep that to itself. A connection for files has no
        // clipboard.
        let to_viewer = dir.to_viewer() && clip.enabled && !s.files_only;
        let ways = Ways { get: dir.to_viewer(), put: receive };
        let places = (person.allows_files() && (ways.get || ways.put) && perms.is_none_or(|p| p.folders())).then(|| desk.places()).flatten();
        let flags = if receive { FILE_CAPS_RECEIVE } else { 0 } | if to_viewer { FILE_CAPS_SEND } else { 0 } | if places.is_some() { FILE_CAPS_FOLDERS } else { 0 };
        if s.caps & CAP_FILES == 0 || !o.enabled || flags == 0 {
            // Nor does anything go on that was allowed before.
            kept.forget(Some(&s.who));
            kept.forget_pasting(&s.who, s.files_only);
            return None;
        }
        let tx = tx.clone();
        let tell = tx.clone();
        let send: SendFn = Arc::new(move |m: &FileMsg, bulk| {
            let pt = HostMsg::File(m.clone()).encode();
            if bulk {
                tx.send_bulk_plaintext(&pt)
            } else {
                tx.send_plaintext(&pt)
            }
        });
        let (id, audit, who) = (s.id, s.audit, s.who);
        // What isn't allowed in this session doesn't wait for another one.
        let rest = kept.take_pastes(&who);
        let visitor = Visitor { id, key: who.key, name: s.viewer };
        let record = move |sent: bool, t: &Transferred| {
            if let Some((q, session)) = &audit {
                q.files(session, sent, t.files, t.bytes, &t.names, t.partial);
            }
        };
        let record = Arc::new(record);

        // Without sync in the end, `begin` says so.
        let syncs = s.caps & (CAP_CLIPBOARD | CAP_CLIPBOARD_SWITCH) != 0;
        let pastes = s.caps & CAP_FILE_CLIP != 0 && syncs;
        let allowed = to_viewer && perms.is_none_or(|p| p.clipboard.to_viewer());
        let copied = (pastes && allowed).then(|| {
            let record = record.clone();
            let d = desk.clone();
            let notify = move |e| match e {
                copied::Event::Sent(t) => record(true, &t),
                // Told when it arrived.
                copied::Event::Started { .. } => {}
                copied::Event::Pasted { files, bytes } => log(&format!("session {id}: files: pasted on the viewer: {} ({})", count_files(files), human_bytes(bytes))),
                // The text can name a file, which no log may.
                copied::Event::Failed(_) => log(&format!("session {id}: files: a paste of this computer's copied files failed on the viewer")),
                copied::Event::Info(m) => log(&format!("session {id}: files: {}", clean_display(&m))),
            };
            Copied::start_with(End::Viewer, o.limits, send.clone(), move || d.locked(), || true, notify, rest)
        });
        let copied = copied.and_then(|c| c.map_err(|e| log(&format!("session {id}: files: no thread for copied files: {e}"))).ok());

        let announced = s.caps & CAP_VIEWER_FILE_CLIP != 0 && syncs && clip.enabled && !s.files_only;
        let allowed = receive && perms.is_none_or(|p| p.control && p.clipboard.to_host());
        let pasting = if announced && allowed {
            HasPasting::start(id, desk.as_ref(), o.limits, send.clone(), record.clone(), &kept, &who)
        } else {
            kept.forget_pasting(&who, s.files_only);
            None
        };

        let cfg = ServiceConfig { download_dir: desk.download_dir(o.download_dir.as_deref()), limits: o.limits, receive, mark: desk.mark(), host_role: true };
        let d = desk.clone();
        let (from, there) = (visitor.clone(), person.clone());
        let service = Service::start_with(cfg, kept.clone(), move |n| {
            let line = match &n {
                Notice::Audit { sent, what, dir, .. } => {
                    record(*sent, what);
                    // They stay, also when the rest of them didn't come.
                    let Some(dir) = dir else { return };
                    there.got_files(&from, what.files, dir);
                    return log(&format!("session {id}: files: received {} ({})", count_files(what.files), human_bytes(what.bytes)));
                }
                Notice::Received { .. } => return d.notice(&from.name, &n),
                Notice::Sent { files, bytes } => format!("the viewer saved {} ({})", count_files(*files), human_bytes(*bytes)),
                Notice::Started { incoming, files, bytes } => format!("{} {} ({})", if *incoming { "receiving" } else { "sending" }, count_files(*files), human_bytes(*bytes)),
                Notice::Paused => return log(&format!("session {id}: files: the connection is gone, transfers wait for the viewer to come back")),
                Notice::GoesOn { incoming, files, bytes } => {
                    return log(&format!("session {id}: files: a transfer goes on: {} {} ({})", if *incoming { "receiving" } else { "sending" }, count_files(*files), human_bytes(*bytes)))
                }
                Notice::Failed(why) if why == files::KEPT => "this computer is locked, the copied files weren't sent".into(),
                // Their text can name a file, which no log may: the notice on this computer has it.
                Notice::Failed(_) => "a transfer failed (this computer's notice says why)".into(),
                Notice::Info(_) => "a note about a transfer (in this computer's notice)".into(),
            };
            log(&format!("session {id}: files: {line}"));
            d.notice(&from.name, &n);
        });
        let d = desk.clone();
        let locked: files::LockedFn = Arc::new(move || d.locked());
        service.set_locked(locked.clone());
        service.connected_to(send.clone(), None, Some(who.clone()));
        // The viewer has no limits to tell: it declines what it won't take.
        let any = Limits { max_total_bytes: u64::MAX, max_files: u32::MAX };
        service.set_peer_caps(if to_viewer || (places.is_some() && ways.get) { FILE_CAPS_RECEIVE } else { 0 }, any);
        let window = places.and_then(|p| {
            let tell = Arc::new(move |m: &FolderMsg, bulk: bool| {
                let say = |m: FolderMsg| match bulk {
                    true => tell.send_bulk_plaintext(&HostMsg::Folder(m).encode()),
                    false => tell.send_plaintext(&HostMsg::Folder(m).encode()),
                };
                let said = say(m.clone());
                if said.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) {
                    // The connection stays, so the viewer still gets an answer.
                    let (status, detail) = (status::LATER, files::NOT_ALLOWED.to_string());
                    let _ = match *m {
                        FolderMsg::Listing { request, .. } => say(FolderMsg::Listing { request, status, detail, more: false, entries: vec![] }),
                        FolderMsg::Result { request, .. } => say(FolderMsg::Result { request, status, detail, id: 0 }),
                        _ => Ok(()),
                    };
                }
                said
            });
            FileWindow::start(visitor, !s.files_only, p, ways, service.clone(), locked, person, tell)
        });
        let flags = if window.is_some() { flags } else { flags & !FILE_CAPS_FOLDERS };
        let flags = flags | FILE_CAPS_RESUME | if copied.is_some() { FILE_CAPS_CLIP | FILE_CAPS_PASTE_RESUME } else { 0 } | if pasting.is_some() { FILE_CAPS_PASTE | FILE_CAPS_PASTE_RESUME } else { 0 };
        Some(Arc::new(SessionFiles { service, pasting, copied, window, desk, send, flags: Mutex::new(Some(flags)), limits: o.limits, to_viewer, sync_concealed: clip.sync_concealed, kept, who, pulling: AtomicBool::new(false), id }))
    }

    /// Files are on their way that somebody sent.
    pub fn busy(&self) -> bool {
        self.service.busy()
    }

    /// Sends FileCaps, once. `clipboard`: clipboard sync runs, and has said so to the viewer: only
    /// then are copied files announced, either way.
    pub fn begin(&self, clipboard: bool) {
        let Some(flags) = self.flags.lock().unwrap().take() else { return };
        let flags = if clipboard { flags } else { flags & !(FILE_CAPS_CLIP | FILE_CAPS_PASTE | FILE_CAPS_PASTE_RESUME) };
        if let Some(c) = self.copied.as_ref().filter(|_| !clipboard) {
            c.forget();
        }
        if let Some(p) = &self.pasting {
            p.shared.paste.set_caps(flags);
        }
        let _ = (self.send)(&FileMsg::Caps { flags, max_total_bytes: self.limits.max_total_bytes, max_files: self.limits.max_files }, false);
    }

    /// The viewer turned clipboard sync off or on (§5): off ends every paste, either way, and forgets
    /// what was announced. Transfers that a person started go on.
    pub fn switch(&self, on: bool) {
        if let Some(c) = &self.copied {
            c.switch(on);
        }
        if let Some(p) = &self.pasting {
            p.shared.paste.switch(on);
        }
    }

    /// A message from the viewer (receive thread; returns quickly).
    pub fn on_message(self: &Arc<Self>, m: FileMsg) {
        match m {
            FileMsg::Pull => self.pull(),
            // Only a host sends these.
            FileMsg::Caps { .. } | FileMsg::PullResult { .. } => {}
            m => match (&self.copied, &self.pasting) {
                (Some(c), _) if c.wants(&m) => c.on_message(m),
                (_, Some(p)) if p.shared.paste.wants(&m) => p.shared.paste.on_message(m),
                // About pastes (§6.9): files that can't be pasted in this session, in that direction. A list that
                // isn't kept gets the same answer.
                _ if matches!(m, FileMsg::Resume { id, .. } if End::Viewer.is_fetch(id) || End::Host.is_fetch(id)) => {
                    let FileMsg::Resume { id, .. } = m else { return };
                    let _ = (self.send)(&FileMsg::ResumeAt { id, status: status::NOTHING, detail: String::new(), index: 0, offset: 0 }, false);
                }
                _ => self.service.on_message(m),
            },
        }
    }

    /// For what `gate` keeps out, so that the viewer doesn't wait for an answer.
    pub fn refuse_folder(&self, m: &FolderMsg) {
        if let Some(w) = &self.window {
            w.refuse(m, status::LATER, NOBODY);
        }
    }

    /// The same.
    pub fn refuse(&self, m: &FileMsg) {
        let (status, detail) = (status::DECLINED, NOBODY.to_string());
        let no = match *m {
            FileMsg::Offer { id, .. } => FileMsg::Answer { id, status, detail },
            FileMsg::Pull => FileMsg::PullResult { status, detail },
            FileMsg::ClipList { clip } => FileMsg::ClipListing { clip, status, detail, total_bytes: 0, files: vec![] },
            FileMsg::ClipFetch { id, .. } => FileMsg::Cancel { id, reason: status, detail },
            // It goes on once somebody has.
            FileMsg::Resume { id, .. } => FileMsg::ResumeAt { id, status: status::LATER, detail, index: 0, offset: 0 },
            _ => return,
        };
        let _ = (self.send)(&no, false);
    }

    /// It isn't allowed any more: ends what is on its way. (`copied` asks for itself, `FileDesk::locked`.)
    pub fn cancel(&self) {
        self.service.cancel_all();
        if let Some(p) = &self.pasting {
            p.shared.paste.cancel_all();
            // Nor is anything promised to the programs here any more.
            p.shared.paste.on_message(FileMsg::Clip { clip: 0, items: 0 });
        }
    }

    /// A transfer runs, or is about to.
    pub fn moves(&self) -> bool {
        self.service.busy()
    }

    /// The viewer may look through the folders here.
    pub fn has_window(&self) -> bool {
        self.window.is_some()
    }

    /// A message of the file window (receive thread; returns quickly).
    pub fn on_folder(&self, m: FolderMsg) {
        if let Some(w) = &self.window {
            w.on_message(m);
        }
    }

    /// The viewer asks for the files copied here.
    fn pull(self: &Arc<Self>) {
        let answer = |f: &SessionFiles, status, detail: &str| {
            let _ = (f.send)(&FileMsg::PullResult { status, detail: detail.into() }, false);
        };
        if !self.to_viewer {
            return answer(self, status::DECLINED, "The other computer doesn't send files in this session");
        }
        if self.pulling.swap(true, Ordering::SeqCst) {
            return; // one answer is on its way
        }
        let f = self.clone();
        let started = std::thread::Builder::new().name("glide-files-pull".into()).spawn(move || {
            // Whoever connects to a locked computer sees nothing and can't type, so what was copied
            // before the lock isn't theirs to take either.
            if f.desk.locked() {
                f.pulling.store(false, Ordering::SeqCst);
                log(&format!("session {}: files: this computer is locked, the copied files weren't sent", f.id));
                return answer(&f, status::DECLINED, LOCKED);
            }
            let mut copied = f.desk.copied();
            if let Ok(c) = &mut copied {
                c.paths.retain(|p| p.symlink_metadata().is_ok());
            }
            f.pulling.store(false, Ordering::SeqCst);
            // Reading delayed clipboard data may outlast the unlocked session.
            if f.desk.locked() {
                return answer(&f, status::DECLINED, LOCKED);
            }
            match copied {
                Ok(c) if c.paths.is_empty() => answer(&f, status::NOTHING, "No files on the other computer's clipboard. Copy them there first"),
                Ok(c) if c.concealed && !f.sync_concealed => {
                    log(&format!("session {}: files: the copied files are marked as a secret, not sent", f.id));
                    answer(&f, status::DECLINED, "The files copied on the other computer are marked as private");
                }
                Ok(OnClipboard { paths, .. }) => {
                    log(&format!("session {}: files: the viewer asked for {} copied item(s)", f.id, paths.len()));
                    // The sender answers once it knows whether it can offer the copied files.
                    let d = f.desk.clone();
                    f.service.send_copied(paths, Arc::new(move || d.locked()));
                }
                Err(_) => answer(&f, status::IO, "The other computer's clipboard can't be read"),
            }
        });
        if started.is_err() {
            self.pulling.store(false, Ordering::SeqCst);
            answer(self, status::IO, "The other computer is out of resources");
        }
    }

    /// The connection is closed. Waits until what was sent and received is in the audit record. `lost`: not on
    /// purpose, so transfers may go on in the next session.
    fn stop(&self, lost: bool) {
        if lost {
            self.service.lost();
        } else {
            self.service.disconnected();
        }
        if let Some(p) = &self.pasting {
            // First, so that no program waits for a viewer that doesn't come back.
            p.stop(&self.kept, self.id, lost);
        }
        match &self.copied {
            Some(c) if lost => {
                let since = self.kept.forgotten();
                if let Some(rest) = c.lost(SETTLE, self.kept.pastes_for()) {
                    self.kept.put_pastes(self.who.clone(), rest, since);
                }
            }
            Some(c) => c.stop(SETTLE),
            None => {}
        }
        self.service.settle(SETTLE);
        self.service.stop();
    }
}

impl HasPasting {
    /// What the session before left, or a new one. None: nothing can be pasted.
    fn start(id: u64, desk: &dyn FileDesk, limits: Limits, send: SendFn, record: Record, kept: &Kept, who: &Who) -> Option<HasPasting> {
        let (shared, by) = match kept.take_pasting::<Pasting>(who) {
            Some(left) => {
                desk.take_over();
                left
            }
            None => {
                let new = Arc::new(Pasting::new(id, desk, limits)?);
                let p = new.clone();
                let by = kept.have_pasting(who.clone(), new.clone(), Box::new(move || p.end()));
                (new, by)
            }
        };
        let paste = &shared.paste;
        // The session before may not have noticed yet that its connection is gone. What was pasted in it is its own.
        paste.lost();
        *shared.session.lock().unwrap() = Some((id, record));
        paste.set_limits(limits);
        let gen = paste.connected(send, None);
        paste.identify(who.clone());
        Some(HasPasting { shared, gen, by })
    }

    fn stop(&self, kept: &Kept, id: u64, lost: bool) {
        let since = kept.forgotten();
        let paste = &self.shared.paste;
        if !paste.ended(self.gen, lost) && !lost {
            // The next session has it already, but this one ended on purpose, and what waited was its.
            paste.cancel_all();
        }
        kept.leave_pasting(self.by, lost && paste.waits(), since);
        let mut session = self.shared.session.lock().unwrap();
        if session.as_ref().is_some_and(|s| s.0 == id) {
            *session = None;
        }
    }
}

impl Pasting {
    fn new(id: u64, desk: &dyn FileDesk, limits: Limits) -> Option<Pasting> {
        let promise = Arc::<OnceLock<Box<dyn Promise>>>::default();
        let session = Arc::<Mutex<Option<(u64, Record)>>>::default();
        let (p, s) = (promise.clone(), session.clone());
        let paste = Paste::new(End::Host, limits, true, move |e| {
            let session = s.lock().unwrap().clone();
            let say = |line: std::fmt::Arguments| match &session {
                Some((id, _)) => log(&format!("session {id}: files: {line}")),
                None => log(&format!("files: {line}")),
            };
            match e {
                paste::Event::Changed => {
                    if let Some(p) = p.get() {
                        p.changed();
                    }
                }
                paste::Event::Pasted { files, bytes, names, .. } => {
                    say(format_args!("pasted {} ({}) copied on the viewer", count_files(files), human_bytes(bytes)));
                    if let Some((_, record)) = &session {
                        record(false, &Transferred { files, bytes, names, partial: false });
                    }
                }
                // The program that pastes says so itself. The text can name a file, which no log may.
                paste::Event::Failed(_) => say(format_args!("a paste of files copied on the viewer failed")),
                paste::Event::Info(_) => say(format_args!("the viewer left out some of the copied files")),
                paste::Event::Quiet => say(format_args!("still waiting for the viewer to send copied files")),
            }
        });
        match desk.promise(paste.clone())? {
            Ok(started) => {
                let _ = promise.set(started);
                Some(Pasting { paste, promise, session })
            }
            Err(e) => {
                log(&format!("session {id}: files: files copied on the viewer can't be pasted: {e}"));
                None
            }
        }
    }

    /// Nothing goes on, and the promise leaves the clipboard.
    fn end(&self) {
        self.paste.disconnected();
        if let Some(p) = self.promise.get() {
            p.stop();
        }
    }
}

/// Ends the session's transfers when dropped.
pub struct Ending {
    pub files: Option<Arc<SessionFiles>>,
    /// Whether the connection was lost. Else this computer ended the session.
    pub lost: Box<dyn Fn() -> bool>,
}

impl Drop for Ending {
    fn drop(&mut self) {
        if let Some(f) = &self.files {
            f.stop((self.lost)());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::trust::HostConfig;
    use crate::paste::{PasteError, ThreadWaiter};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::AtomicUsize;
    use std::thread::JoinHandle;

    #[test]
    fn options_from_host_json() {
        let o = |s: &str| FileOptions::from_config(&HostConfig::parse(s).unwrap());
        assert_eq!(o("{}"), FileOptions::default());
        assert_eq!(o(r#"{"files":{"maxFiles":0,"maxTotalBytes":0}}"#).limits, Limits { max_files: 0, max_total_bytes: 0 });
        assert_eq!(o(r#"{"files":{"maxFiles":4294967296,"maxTotalBytes":42}}"#).limits, Limits { max_total_bytes: 42, ..Limits::default() });
        assert_eq!(o(r#"{"files":{"maxFiles":3,"maxTotalBytes":17592186044417}}"#).limits, Limits { max_files: 3, ..Limits::default() });
        assert_eq!(o(r#"{"files": {"receive": false, "downloadDir": " "}}"#), FileOptions { receive: false, ..FileOptions::default() });
        let folders = |s: &str| folders_on(&HostConfig::parse(s).unwrap());
        assert!(folders("{}") && folders(r#"{"files": {"folders": true, "receive": false}}"#));
        assert!(!folders(r#"{"files": {"folders": false}}"#) && !folders(r#"{"files": {"enabled": false}}"#));
        assert_eq!(
            o(r#"{"files": {"enabled": false, "downloadDir": "D:\\In", "maxTotalBytes": 5, "maxFiles": 6}}"#),
            FileOptions { enabled: false, receive: true, download_dir: Some("D:\\In".into()), limits: Limits { max_total_bytes: 5, max_files: 6 } }
        );
    }

    /// Its folder, whether it is locked, and what it promises, if it can.
    struct Desk(PathBuf, AtomicBool, Option<Promised>);

    /// Every `Paste` that was promised, and how many of the promises were taken back.
    #[derive(Clone, Default)]
    struct Promised(Arc<(Mutex<Vec<Paste>>, AtomicUsize)>);

    impl Promised {
        fn made(&self) -> usize {
            self.0 .0.lock().unwrap().len()
        }
        fn stopped(&self) -> usize {
            self.0 .1.load(Ordering::SeqCst)
        }
        fn last(&self) -> Paste {
            self.0 .0.lock().unwrap().last().unwrap().clone()
        }
    }

    impl Promise for Promised {
        fn changed(&self) {}
        fn stop(&self) {
            self.0 .1.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl FileDesk for Desk {
        fn download_dir(&self, _: Option<&str>) -> PathBuf {
            self.0.join("in")
        }
        fn copied(&self) -> Result<OnClipboard, String> {
            Ok(Default::default())
        }
        fn locked(&self) -> bool {
            self.1.load(Ordering::SeqCst)
        }
        fn promise(&self, paste: Paste) -> Option<Result<Box<dyn Promise>, String>> {
            let p = self.2.clone()?;
            p.0 .0.lock().unwrap().push(paste);
            Some(Ok(Box::new(p)))
        }
    }

    /// A session that a viewer with every ability asks for.
    #[derive(Clone)]
    struct As {
        id: u64,
        key: u8,
        user: Option<&'static str>,
        perms: Option<Permissions>,
        clip: bool,
        /// Clipboard sync says that it runs.
        begins: bool,
        files_only: bool,
        enabled: bool,
    }

    const PLAIN: As = As { id: 1, key: 1, user: None, perms: None, clip: true, begins: true, files_only: false, enabled: true };

    struct Session {
        files: Option<Arc<SessionFiles>>,
        peer: crate::host::clipboard::tests::Peer,
        got: Vec<FileMsg>,
    }

    impl Session {
        fn start(desk: &Arc<Desk>, kept: &Kept, a: As) -> Session {
            let (tx, peer) = crate::host::clipboard::tests::Peer::link();
            let caps = CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP | CAP_VIEWER_FILE_CLIP;
            let who = Who { key: [a.key; 32], user: a.user.map(String::from) };
            let info = SessionInfo { id: a.id, viewer: "test".into(), caps, perms: a.perms, audit: None, who, files_only: a.files_only };
            let (o, clip) = (FileOptions { enabled: a.enabled, ..Default::default() }, ClipOptions { enabled: a.clip, ..Default::default() });
            let files = SessionFiles::start(desk.clone(), &o, clip, &tx, info, kept.clone(), Arc::new(crate::host::person::Nobody));
            files.iter().for_each(|f| f.begin(a.begins));
            Session { files, peer, got: vec![] }
        }
        fn wait<T>(&mut self, what: impl Fn(&FileMsg) -> Option<T>) -> T {
            for _ in 0..1000 {
                self.got.extend(self.peer.records().into_iter().filter_map(|m| if let HostMsg::File(m) = HostMsg::decode(m).unwrap() { Some(m) } else { None }));
                if let Some(t) = self.got.iter().find_map(&what) {
                    return t;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("not in {:?}", self.got);
        }
        fn asks(&mut self, m: FileMsg) {
            self.got.clear();
            self.files.as_ref().unwrap().on_message(m);
        }
        fn goes_on(&mut self, id: u32, offer: [u8; 32]) -> u8 {
            self.asks(FileMsg::Resume { id, offer, index: 0, offset: 0 });
            self.wait(|m| if let FileMsg::ResumeAt { id: i, status, .. } = m { (*i == id).then_some(*status) } else { None })
        }
        fn end(self, lost: bool) {
            self.files.iter().for_each(|f| f.stop(lost));
        }

        /// The viewer copied "hello", and a program here has read two bytes of it. The hash of the list, and what the
        /// program gets.
        fn pastes(&mut self, paste: &Paste) -> ([u8; 32], JoinHandle<Result<Vec<u8>, PasteError>>) {
            self.asks(FileMsg::Clip { clip: 1, items: 1 });
            let (gen, clip) = paste.current().unwrap();
            let p = paste.clone();
            let program = std::thread::spawn(move || {
                let l = p.listing(gen, clip, &ThreadWaiter::new())?;
                let mut buf = vec![0; 9];
                let n = p.reader(&l, 0).unwrap().read(&mut buf, &ThreadWaiter::new())?;
                buf.truncate(n);
                Ok(buf)
            });
            self.wait(|m| matches!(m, FileMsg::ClipList { clip: 1 }).then_some(()));
            let files = vec![crate::protocol::FileEntry { path: "a.txt".into(), size: 5, mtime_ms: 1 }];
            let list = FileMsg::ClipListing { clip: 1, status: 0, detail: String::new(), total_bytes: 5, files };
            let sha256 = list.fingerprint();
            self.asks(list);
            let (id, offset) = self.fetched();
            assert_eq!(offset, 0);
            self.asks(FileMsg::Chunk { id, index: 0, offset: 0, data: b"he".to_vec() });
            // Taken, so that it goes on from there.
            for _ in 0..1000 {
                if paste.progress().iter().any(|p| p.done == 2) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            (sha256, program)
        }
        fn fetched(&mut self) -> (u32, u64) {
            self.wait(|m| if let FileMsg::ClipFetch { id, clip: 1, first: 0, offset } = m { Some((*id, *offset)) } else { None })
        }
        /// The rest of it, for the fetch that comes.
        fn gives_the_rest(&mut self) {
            let (id, offset) = self.fetched();
            assert_eq!(offset, 2);
            self.asks(FileMsg::Chunk { id, index: 0, offset, data: b"llo".to_vec() });
            self.asks(FileMsg::End { id, index: 0, sha256: Sha256::digest(b"hello").into() });
        }
    }

    #[test]
    fn a_paste_goes_on_only_where_it_would_have() {
        use crate::cloud::Direction::{Both, ToHost};
        let dir = std::env::temp_dir().join(format!("glide-host-pastes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        let desk = Arc::new(Desk(dir.clone(), AtomicBool::new(false), None));
        let all = Permissions { control: true, clipboard: Both, files: Both, ..Default::default() };
        let managed = As { user: Some("u"), perms: Some(all), ..PLAIN };
        let id = 0xC000_0001;
        // The first session, how it ended, the next one, and whether the paste goes on there.
        let cases: [(&str, As, bool, As, bool); 12] = [
            ("lost", PLAIN, true, PLAIN, true),
            ("ended here", PLAIN, false, PLAIN, false),
            ("another computer", PLAIN, true, As { key: 2, ..PLAIN }, false),
            ("the same user", managed.clone(), true, managed.clone(), true),
            ("another user", managed.clone(), true, As { user: Some("v"), ..managed.clone() }, false),
            ("only to watch, as before", As { perms: Some(Permissions { control: false, ..all }), ..managed.clone() }, true, As { perms: Some(Permissions { control: false, ..all }), ..managed.clone() }, true),
            ("no files to the viewer any more", managed.clone(), true, As { perms: Some(Permissions { files: ToHost, ..all }), ..managed.clone() }, false),
            ("no clipboard to the viewer any more", managed.clone(), true, As { perms: Some(Permissions { clipboard: ToHost, ..all }), ..managed.clone() }, false),
            ("clipboard sync is off here", PLAIN, true, As { clip: false, begins: false, ..PLAIN }, false),
            ("clipboard sync doesn't run", PLAIN, true, As { begins: false, ..PLAIN }, false),
            ("files are off here", PLAIN, true, As { enabled: false, ..PLAIN }, false),
            ("a connection for files", PLAIN, true, As { files_only: true, begins: false, ..PLAIN }, false),
        ];
        for (name, first, lost, next, goes_on) in cases {
            let kept = Kept::default();
            let mut s = Session::start(&desk, &kept, first.clone());
            assert!(s.wait(|m| if let FileMsg::Caps { flags, .. } = m { Some(flags & FILE_CAPS_PASTE_RESUME != 0) } else { None }), "{name}");
            s.files.as_ref().unwrap().announce(vec![dir.join("a.txt")]);
            s.asks(FileMsg::ClipList { clip: 1 });
            let list = s.wait(|m| matches!(m, FileMsg::ClipListing { status: 0, .. }).then(|| m.fingerprint()));
            s.end(lost);

            let mut s = Session::start(&desk, &kept, next.clone());
            if s.files.is_some() {
                let can = s.wait(|m| if let FileMsg::Caps { flags, .. } = m { Some(flags & FILE_CAPS_PASTE_RESUME != 0) } else { None });
                assert!(can || !goes_on, "{name}");
                assert_eq!(s.goes_on(0x4000_0001, list), status::NOTHING, "{name}: this computer can't paste");
                assert_eq!(s.goes_on(id, list), if goes_on { 0 } else { status::NOTHING }, "{name}");
                // The answer alone lets nobody read.
                s.asks(FileMsg::ClipFetch { id: id + 1, clip: 1, first: 0, offset: 2 });
                if goes_on {
                    assert_eq!(s.wait(|m| if let FileMsg::Chunk { data, .. } = m { Some(data.clone()) } else { None }), b"llo", "{name}");
                } else if can {
                    s.wait(|m| matches!(m, FileMsg::Cancel { reason: status::NOTHING, .. }).then_some(()));
                }
            }
            s.end(true);
            // Nor is it there for the session after that, unless it was somebody else's.
            let mut s = Session::start(&desk, &kept, first);
            assert_eq!(s.goes_on(id, list) == 0, goes_on || name.starts_with("another"), "{name}: later");
            s.end(false);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The viewer is often back before this computer has noticed the loss. `SessionSlot::enter` lets the new session
    /// begin only when the old one has left, and that is after its `Ending` has put away what goes on.
    #[test]
    fn a_paste_goes_on_for_a_viewer_that_is_back_at_once() {
        let dir = std::env::temp_dir().join(format!("glide-host-back-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        let desk = Arc::new(Desk(dir.clone(), AtomicBool::new(false), None));
        let slot = Arc::new(crate::host::stream::SessionSlot::default());
        let long = Duration::from_secs(10);
        let stop = slot.enter(1, long).unwrap();
        let mut s = Session::start(&desk, &slot.kept, PLAIN);
        s.files.as_ref().unwrap().announce(vec![dir.join("a.txt")]);
        s.asks(FileMsg::ClipList { clip: 1 });
        let list = s.wait(|m| matches!(m, FileMsg::ClipListing { status: 0, .. }).then(|| m.fingerprint()));
        let left = Arc::new(AtomicBool::new(false));
        let old = std::thread::spawn({
            let (slot, left) = (slot.clone(), left.clone());
            move || {
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                // The new one waits already, and this one takes its time.
                std::thread::sleep(Duration::from_millis(300));
                let lost = slot.was_replaced(1);
                drop(Ending { files: s.files.take(), lost: Box::new(move || lost) });
                left.store(true, Ordering::SeqCst);
                slot.leave(1);
            }
        });
        slot.enter(2, long).unwrap();
        assert!(left.load(Ordering::SeqCst), "not before the old one has left");
        let mut s = Session::start(&desk, &slot.kept, PLAIN);
        assert_eq!(s.goes_on(0xC000_0001, list), 0);
        s.end(false);
        old.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The other way (§6.8): a program here pastes files of the viewer's.
    #[test]
    fn a_paste_here_goes_on_only_where_it_would_have() {
        use crate::cloud::Direction::{Both, ToViewer};
        let all = Permissions { control: true, clipboard: Both, files: Both, ..Default::default() };
        let managed = As { user: Some("u"), perms: Some(all), ..PLAIN };
        let id = 0x4000_0001;
        let cases: [(&str, As, bool, As, bool); 13] = [
            ("lost", PLAIN, true, PLAIN, true),
            ("ended here", PLAIN, false, PLAIN, false),
            ("another computer", PLAIN, true, As { key: 2, ..PLAIN }, false),
            ("the same user", managed.clone(), true, managed.clone(), true),
            ("another user", managed.clone(), true, As { user: Some("v"), ..managed.clone() }, false),
            ("only to watch now", managed.clone(), true, As { perms: Some(Permissions { control: false, ..all }), ..managed.clone() }, false),
            ("no files to here any more", managed.clone(), true, As { perms: Some(Permissions { files: ToViewer, ..all }), ..managed.clone() }, false),
            ("no clipboard to here any more", managed.clone(), true, As { perms: Some(Permissions { clipboard: ToViewer, ..all }), ..managed.clone() }, false),
            ("clipboard sync is off here", PLAIN, true, As { clip: false, begins: false, ..PLAIN }, false),
            ("clipboard sync doesn't run", PLAIN, true, As { begins: false, ..PLAIN }, false),
            ("files are off here", PLAIN, true, As { enabled: false, ..PLAIN }, false),
            ("a connection for files", PLAIN, true, As { files_only: true, begins: false, ..PLAIN }, false),
            ("a direct connection", managed.clone(), true, As { user: None, ..managed.clone() }, false),
        ];
        for (name, first, lost, next, goes_on) in cases {
            let (kept, promised) = (Kept::default(), Promised::default());
            let desk = Arc::new(Desk(std::env::temp_dir().join("glide-host-pastes-here"), AtomicBool::new(false), Some(promised.clone())));
            let mut s = Session::start(&desk, &kept, first.clone());
            assert!(s.wait(|m| if let FileMsg::Caps { flags, .. } = m { Some(flags & FILE_CAPS_PASTE_RESUME != 0) } else { None }), "{name}");
            let (list, program) = s.pastes(&promised.last());
            s.end(lost);
            assert_eq!(promised.stopped(), usize::from(!lost), "{name}");
            // Whose it isn't neither gets it nor ends it.
            let others = next.key != first.key || next.user != first.user;

            let mut s = Session::start(&desk, &kept, next);
            if s.files.is_some() {
                assert_eq!(s.goes_on(id, list), if goes_on { status::OK } else { status::NOTHING }, "{name}");
            }
            let program = if goes_on {
                s.gives_the_rest();
                assert_eq!(program.join().unwrap().unwrap(), b"hello", "{name}");
                assert_eq!((promised.made(), promised.stopped()), (1, 0), "{name}: the same promise");
                None
            } else if others {
                assert!(!program.is_finished(), "{name}");
                Some(program)
            } else {
                assert_eq!(program.join().unwrap(), Err(PasteError::Lost), "{name}");
                None
            };
            s.end(true);
            let mut s = Session::start(&desk, &kept, first);
            assert_eq!(s.goes_on(id, list) == status::OK, goes_on || others, "{name}: later");
            if let Some(program) = program {
                s.gives_the_rest();
                assert_eq!(program.join().unwrap().unwrap(), b"hello", "{name}: later");
            }
            s.end(false);
            assert_eq!(promised.made(), promised.stopped(), "{name}: no promise is left");
        }
    }

    /// The next session has it, though the one before hasn't ended.
    #[test]
    fn a_session_that_was_replaced_ends_no_paste_of_the_next() {
        for lost in [true, false] {
            let (kept, promised) = (Kept::default(), Promised::default());
            let desk = Arc::new(Desk(std::env::temp_dir().join("glide-host-pastes-here"), AtomicBool::new(false), Some(promised.clone())));
            let mut old = Session::start(&desk, &kept, PLAIN);
            let (list, program) = old.pastes(&promised.last());
            let mut new = Session::start(&desk, &kept, As { id: 2, ..PLAIN });
            assert_eq!(new.goes_on(0x4000_0001, list), status::OK);
            new.fetched();
            old.end(lost);
            assert_eq!((promised.made(), promised.stopped()), (1, 0));
            if lost {
                new.gives_the_rest();
                assert_eq!(program.join().unwrap().unwrap(), b"hello");
            } else {
                assert_eq!(program.join().unwrap(), Err(PasteError::Cancelled), "it was ended on purpose");
            }
            let hears = new.files.as_ref().unwrap().pasting.as_ref().unwrap().shared.session.lock().unwrap().as_ref().map(|s| s.0);
            assert_eq!(hears, Some(2));
            new.end(false);
            assert_eq!(promised.stopped(), 1);
        }
    }

    /// A connection for files leaves the session with the screen alone, whether files are on or not.
    #[test]
    fn a_connection_for_files_ends_no_paste_of_a_session() {
        let (kept, promised) = (Kept::default(), Promised::default());
        let desk = Arc::new(Desk(std::env::temp_dir().join("glide-host-pastes-here"), AtomicBool::new(false), Some(promised.clone())));
        let mut s = Session::start(&desk, &kept, PLAIN);
        let (_, program) = s.pastes(&promised.last());
        for enabled in [true, false] {
            Session::start(&desk, &kept, As { id: 2, files_only: true, begins: false, enabled, ..PLAIN }).end(false);
        }
        assert_eq!(promised.stopped(), 0);
        let id = 0x4000_0001; // its first fetch
        s.asks(FileMsg::Chunk { id, index: 0, offset: 2, data: b"llo".to_vec() });
        s.asks(FileMsg::End { id, index: 0, sha256: Sha256::digest(b"hello").into() });
        assert_eq!(program.join().unwrap().unwrap(), b"hello");
        s.end(false);
        assert_eq!(promised.stopped(), 1);
    }
}

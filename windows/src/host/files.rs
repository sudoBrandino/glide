//! The host's side of file transfer (docs/PROTOCOL.md §6) without anything platform-specific, for
//! one session: transfers both ways (`files::Service`), files copied here for the viewer to paste
//! (`copied::Copied`), the settings, the session's permissions and the audit record. The platform's
//! part is a `FileDesk`.

use super::clipboard::ClipOptions;
use super::log;
use crate::cloud::audit::AuditQueue;
use crate::cloud::{Direction, Permissions};
use crate::copied::{self, Copied};
use crate::files::{count_files, human_bytes, status, Limits, MarkFn, Notice, SendFn, Service, ServiceConfig, Transferred};
use crate::net::Sender;
use crate::protocol::{FileMsg, HostMsg, CAP_CLIPBOARD, CAP_FILES, CAP_FILE_CLIP, FILE_CAPS_CLIP, FILE_CAPS_RECEIVE, FILE_CAPS_SEND};
use crate::tailscale::clean_display;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long the end of a session waits for the last transfers to be recorded.
const SETTLE: Duration = Duration::from_secs(3);

/// host.json `"files": {"enabled": true, "receive": true, "downloadDir": "…", "maxTotalBytes": …,
/// "maxFiles": …}`, as on the Mac.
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
                max_total_bytes: get("maxTotalBytes").and_then(|v| v.as_u64()).unwrap_or(d.max_total_bytes),
                max_files: get("maxFiles").and_then(|v| v.as_u64()).map_or(d.max_files, |n| n.try_into().unwrap_or(u32::MAX)),
            },
        }
    }
}

/// The files on the clipboard; none = something else is on it.
#[derive(Debug, Default, PartialEq)]
pub struct OnClipboard {
    pub paths: Vec<PathBuf>,
    /// The program that copied them marked them as a secret (`ClipSync::changed_to_files`).
    pub concealed: bool,
}

/// What only the platform knows. Called from any thread.
pub trait FileDesk: Send + Sync {
    /// Where received files go: `configured` (host.json `downloadDir`) or `Glide` in the user's
    /// Downloads folder.
    fn download_dir(&self, configured: Option<&str>) -> PathBuf;
    /// The files on the clipboard now. May take a while.
    fn copied(&self) -> Result<OnClipboard, String>;
    /// This computer is locked now (`Screen::locked`). False if that can't be told.
    fn locked(&self) -> bool;
    /// Marks received files as downloaded (§6.6).
    fn mark(&self) -> MarkFn {
        crate::files::mark_downloaded
    }
    /// Something the person at this computer may want to see. Logged already.
    fn notice(&self, _viewer: &str, _n: &Notice) {}
}

/// Who a session is with, and what it may do.
pub struct SessionInfo {
    pub id: u64,
    pub viewer: String,
    /// The viewer's `codec_caps`.
    pub caps: u32,
    /// Managed sessions only.
    pub perms: Option<Permissions>,
    pub audit: Option<(Arc<AuditQueue>, String)>,
}

pub struct SessionFiles {
    service: Service,
    /// None = the viewer can't paste them, or the session doesn't allow it.
    copied: Option<Copied>,
    desk: Arc<dyn FileDesk>,
    send: SendFn,
    /// The FileCaps flags, until they are sent.
    flags: Mutex<Option<u32>>,
    limits: Limits,
    to_viewer: bool,
    /// host.json `clipboard.syncConcealed`.
    sync_concealed: bool,
    /// A `FilePull` is being answered.
    pulling: AtomicBool,
    id: u64,
}

impl SessionFiles {
    /// None = not negotiated, turned off here, or not allowed in this session.
    pub fn start(desk: Arc<dyn FileDesk>, o: &FileOptions, clip: ClipOptions, tx: &Sender, s: SessionInfo) -> Option<Arc<SessionFiles>> {
        let perms = s.perms.map(Permissions::effective);
        let dir = perms.map_or(Direction::Both, |p| p.files);
        let receive = o.receive && dir.to_host();
        // A host sends only what is on its clipboard, and may be told to keep that to itself.
        let to_viewer = dir.to_viewer() && clip.enabled;
        let flags = if receive { FILE_CAPS_RECEIVE } else { 0 } | if to_viewer { FILE_CAPS_SEND } else { 0 };
        if s.caps & CAP_FILES == 0 || !o.enabled || flags == 0 {
            return None;
        }
        let tx = tx.clone();
        let send: SendFn = Arc::new(move |m: &FileMsg, bulk| {
            let pt = HostMsg::File(m.clone()).encode();
            if bulk {
                tx.send_bulk_plaintext(&pt)
            } else {
                tx.send_plaintext(&pt)
            }
        });
        let (id, viewer, audit) = (s.id, s.viewer, s.audit);
        let record = move |sent: bool, t: &Transferred| {
            if let Some((q, session)) = &audit {
                q.files(session, sent, t.files, t.bytes, &t.names, t.partial);
            }
        };
        let record = Arc::new(record);

        let pastes = s.caps & CAP_FILE_CLIP != 0 && s.caps & CAP_CLIPBOARD != 0;
        let allowed = to_viewer && perms.is_none_or(|p| p.clipboard.to_viewer());
        let copied = (pastes && allowed).then(|| {
            let record = record.clone();
            Copied::start(o.limits, send.clone(), move |e| match e {
                copied::Event::Sent(t) => record(true, &t),
                copied::Event::Pasted { files, bytes } => log(&format!("session {id}: files: pasted on the viewer: {} ({})", count_files(files), human_bytes(bytes))),
                // The text can name a file, which no log may.
                copied::Event::Failed(_) => log(&format!("session {id}: files: a paste of this computer's copied files failed on the viewer")),
                copied::Event::Info(m) => log(&format!("session {id}: files: {}", clean_display(&m))),
            })
        });
        let copied = copied.and_then(|c| c.map_err(|e| log(&format!("session {id}: files: no thread for copied files: {e}"))).ok());

        let cfg = ServiceConfig { download_dir: desk.download_dir(o.download_dir.as_deref()), limits: o.limits, receive, mark: desk.mark(), host_role: true };
        let d = desk.clone();
        let service = Service::start(cfg, move |n| {
            let line = match &n {
                Notice::Audit { sent, what, .. } => return record(*sent, what),
                Notice::Received { files, bytes, .. } => format!("received {} ({})", count_files(*files), human_bytes(*bytes)),
                Notice::Sent { files, bytes } => format!("the viewer saved {} ({})", count_files(*files), human_bytes(*bytes)),
                Notice::Started { incoming, files, bytes } => format!("{} {} ({})", if *incoming { "receiving" } else { "sending" }, count_files(*files), human_bytes(*bytes)),
                // Their text can name a file, which no log may: the notice on this computer has it.
                Notice::Failed(_) => "a transfer failed (this computer's notice says why)".into(),
                Notice::Info(_) => "a note about a transfer (in this computer's notice)".into(),
            };
            log(&format!("session {id}: files: {line}"));
            d.notice(&viewer, &n);
        });
        service.connected(send.clone(), None);
        // The viewer has no limits to tell: it declines what it won't take.
        let any = Limits { max_total_bytes: u64::MAX, max_files: u32::MAX };
        service.set_peer_caps(if to_viewer { FILE_CAPS_RECEIVE } else { 0 }, any);
        let flags = flags | if copied.is_some() { FILE_CAPS_CLIP } else { 0 };
        Some(Arc::new(SessionFiles { service, copied, desk, send, flags: Mutex::new(Some(flags)), limits: o.limits, to_viewer, sync_concealed: clip.sync_concealed, pulling: AtomicBool::new(false), id }))
    }

    /// Copied files can be announced, if clipboard sync runs.
    pub fn announces(&self) -> bool {
        self.copied.is_some()
    }

    /// Sends FileCaps, once. `clipboard`: clipboard sync runs, and has said so to the viewer: only
    /// then are copied files announced.
    pub fn begin(&self, clipboard: bool) {
        let Some(flags) = self.flags.lock().unwrap().take() else { return };
        let flags = if clipboard { flags } else { flags & !FILE_CAPS_CLIP };
        let _ = (self.send)(&FileMsg::Caps { flags, max_total_bytes: self.limits.max_total_bytes, max_files: self.limits.max_files }, false);
    }

    /// `paths` were copied here.
    pub fn announce(&self, paths: Vec<PathBuf>) {
        if let Some(c) = &self.copied {
            c.announce(paths);
        }
    }

    /// The announced files are no longer on the clipboard.
    pub fn withdraw(&self) {
        if let Some(c) = &self.copied {
            c.withdraw();
        }
    }

    /// A message from the viewer (receive thread; returns quickly).
    pub fn on_message(self: &Arc<Self>, m: FileMsg) {
        match m {
            FileMsg::Pull => self.pull(),
            m if Copied::wants(&m) => {
                if let Some(c) = &self.copied {
                    c.on_message(m);
                }
            }
            // Only a host sends these.
            FileMsg::Caps { .. } | FileMsg::PullResult { .. } | FileMsg::Clip { .. } | FileMsg::ClipListing { .. } => {}
            m => self.service.on_message(m),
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
                return answer(&f, status::DECLINED, "The other computer is locked");
            }
            let mut copied = f.desk.copied();
            if let Ok(c) = &mut copied {
                c.paths.retain(|p| p.symlink_metadata().is_ok());
            }
            f.pulling.store(false, Ordering::SeqCst);
            match copied {
                Ok(c) if c.paths.is_empty() => answer(&f, status::NOTHING, "No files on the other computer's clipboard. Copy them there first"),
                Ok(c) if c.concealed && !f.sync_concealed => {
                    log(&format!("session {}: files: the copied files are marked as a secret, not sent", f.id));
                    answer(&f, status::DECLINED, "The files copied on the other computer are marked as private");
                }
                Ok(OnClipboard { paths, .. }) => {
                    log(&format!("session {}: files: the viewer asked for {} copied item(s)", f.id, paths.len()));
                    answer(&f, status::OK, "");
                    f.service.send_paths(paths);
                }
                Err(e) => answer(&f, status::IO, &format!("The other computer's clipboard can't be read: {e}")),
            }
        });
        if started.is_err() {
            self.pulling.store(false, Ordering::SeqCst);
            answer(self, status::IO, "The other computer is out of resources");
        }
    }

    /// The connection is closed. Waits until what was sent and received is in the audit record.
    fn stop(&self) {
        self.service.disconnected();
        if let Some(c) = &self.copied {
            c.stop(SETTLE);
        }
        self.service.settle(SETTLE);
        self.service.stop();
    }
}

/// Ends the session's transfers when dropped.
pub struct Ending(pub Option<Arc<SessionFiles>>);

impl Drop for Ending {
    fn drop(&mut self) {
        if let Some(f) = &self.0 {
            f.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::trust::HostConfig;

    #[test]
    fn options_from_host_json() {
        let o = |s: &str| FileOptions::from_config(&HostConfig::parse(s).unwrap());
        assert_eq!(o("{}"), FileOptions::default());
        assert_eq!(o(r#"{"files": {"receive": false, "downloadDir": " "}}"#), FileOptions { receive: false, ..FileOptions::default() });
        assert_eq!(
            o(r#"{"files": {"enabled": false, "downloadDir": "D:\\In", "maxTotalBytes": 5, "maxFiles": 6}}"#),
            FileOptions { enabled: false, receive: true, download_dir: Some("D:\\In".into()), limits: Limits { max_total_bytes: 5, max_files: 6 } }
        );
    }
}

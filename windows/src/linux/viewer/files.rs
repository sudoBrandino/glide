//! Files to and from the other computer (docs/PROTOCOL.md §6; the logic is in `crate::files`): the ones
//! dropped on the window or copied on this computer go there, the ones copied there come here on request
//! or when a program here pastes them (`crate::paste`).
//! They land in the Downloads folder and are never opened.

use crate::config::Config;
use crate::files::kept::{Who, PAUSED};
use crate::files::{count_files, human_bytes, mark_downloaded, progress_line, Limits, Notice, SendFn, Service, ServiceConfig};
use crate::host::files::FileDesk;
use crate::host::linux::{clipboard, files::Desk};
use crate::menu_model::MenuState;
use crate::paste::{self, End, Paste};
use crate::viewer::copied::{CopiedHere, Hooks};
use crate::net::Sender;
use crate::protocol::{FileMsg, HostType, CAP_FILES, CAP_FILE_CLIP, CAP_VIEWER_FILE_CLIP, FILE_CAPS_RECEIVE, FILE_CAPS_SEND};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How long closing waits for a transfer to clean up after itself.
const SETTLE: Duration = Duration::from_secs(2);

pub struct Files {
    service: Service,
    /// Files copied here, for the other computer to paste.
    pub copied: Arc<CopiedHere>,
    /// Files copied there, for programs here (§6.7).
    paste: Paste,
    /// Empty: they can't be pasted here.
    placer: Arc<OnceLock<clipboard::Placer>>,
}

impl Files {
    /// None: file transfer is turned off in the settings. `notify` hears from other threads. `settled`: see
    /// `Copied::start_with`. `sync`: the clipboard is shared.
    pub fn start(c: &Config, sync: bool, settled: impl Fn() -> bool + Send + Sync + 'static, notify: impl Fn(Notice) + Send + Sync + 'static) -> Option<Arc<Files>> {
        if !c.file_transfer {
            return None;
        }
        let cfg = ServiceConfig {
            download_dir: Desk.download_dir(c.download_dir.as_deref()),
            limits: Limits { max_total_bytes: c.file_max_total_bytes, max_files: c.file_max_files },
            receive: c.file_receive,
            mark: mark_downloaded,
            host_role: false,
        };
        let notify = Arc::new(notify);
        let hears = notify.clone();
        let hooks = Hooks { limits: cfg.limits, locked: Box::new(|| Desk.locked()), settled: Box::new(settled), notify: Box::new(move |n| hears(n)) };
        let placer = Arc::<OnceLock<clipboard::Placer>>::default();
        let (p, tells) = (placer.clone(), notify.clone());
        let paste = Paste::new(End::Viewer, cfg.limits, cfg.receive, move |e| match e {
            paste::Event::Changed => p.get().iter().for_each(|p| p.changed()),
            paste::Event::Failed(m) => tells(Notice::Failed(m)),
            paste::Event::Info(m) => tells(Notice::Info(m)),
            paste::Event::Quiet => tells(Notice::Info(paste::QUIET_TEXT.into())),
            paste::Event::Pasted { files, bytes, .. } => crate::viewer_log!("paste: {} pasted ({})", count_files(files), human_bytes(bytes)),
        });
        paste.switch(sync);
        if c.file_receive {
            match clipboard::Placer::start(paste.clone()) {
                Ok(p) => drop(placer.set(p)),
                Err(e) => crate::viewer_log!("files copied on the other computer can't be pasted here: {e}"),
            }
        }
        Some(Arc::new(Files { service: Service::start(cfg, move |n| notify(n)), copied: Arc::new(CopiedHere::new(hooks, sync)), paste, placer }))
    }

    /// What the host hears in `codec_caps`.
    pub fn caps(&self) -> u32 {
        CAP_FILES | CAP_VIEWER_FILE_CLIP | if self.placer.get().is_some() { CAP_FILE_CLIP } else { 0 }
    }

    /// Clipboard sync goes on or off.
    pub fn switch(&self, on: bool) {
        self.copied.switch(on);
        self.paste.switch(on);
    }

    pub fn connected(&self, sender: Sender, host_key: [u8; 32]) {
        let send: SendFn = Arc::new(move |m: &FileMsg, bulk: bool| {
            let m = m.encode();
            if bulk { sender.send_bulk_plaintext(&m) } else { sender.send_plaintext(&m) }
        });
        let who = Who { key: host_key, user: None };
        self.copied.connected(send.clone(), None, true, who.clone());
        self.paste.connected(send.clone(), None);
        self.paste.identify(who.clone());
        self.service.connected_to(send, None, Some(who));
    }

    pub fn incoming(&self, m: FileMsg) {
        if self.copied.incoming(&m) {
            return;
        }
        if self.paste.wants(&m) {
            return self.paste.on_message(m);
        }
        if let FileMsg::Caps { flags, max_total_bytes, max_files } = m {
            self.paste.set_caps(flags);
            self.copied.caps(flags, Limits { max_total_bytes, max_files });
        }
        self.service.on_message(m);
    }

    /// The connection is gone. Transfers and pastes go on when it is back, if the host can (§6.9).
    pub fn lost(&self) {
        self.copied.lost();
        self.paste.lost();
        self.service.lost();
    }

    /// The user disconnected or quits: transfers and pastes end, also those that wait for the connection.
    pub fn left(&self) {
        self.copied.disconnected();
        self.paste.disconnected();
        self.service.disconnected();
    }

    /// The window is closed: no half a file stays.
    pub fn finish(&self) {
        self.copied.disconnected();
        self.paste.disconnected();
        self.placer.get().iter().for_each(|p| p.stop());
        self.service.disconnected();
        self.service.settle(SETTLE);
        self.service.stop();
    }

    fn host_can(&self, flag: u32) -> bool {
        self.service.peer_flags().is_some_and(|f| f & flag != 0)
    }

    pub fn host_takes_files(&self) -> bool {
        self.host_can(FILE_CAPS_RECEIVE)
    }

    pub fn menu(&self, s: MenuState) -> MenuState {
        MenuState { files_on: true, file_transfer: self.host_takes_files(), file_pull: self.host_can(FILE_CAPS_SEND), files_busy: self.service.busy() || self.paste.busy() || !self.copied.progress().is_empty(), ..s }
    }

    /// The files that came with a drop.
    pub fn send_dropped(&self, paths: Vec<PathBuf>) -> Result<(), String> {
        if paths.is_empty() {
            return Err("There are no files of this computer in that".into());
        }
        self.service.send_paths(paths);
        Ok(())
    }

    /// The files copied on this computer. May take a while.
    pub fn send_copied(&self, selection: &super::Focused) -> Result<(), String> {
        if Desk.locked() {
            return Err("Unlock this computer to send files".into());
        }
        let copied = match clipboard::open() {
            Ok(b) => clipboard::copied_files_on(b.as_ref()),
            Err(e) if crate::host::linux::shows_clipboard() => Err(e),
            Err(_) => {
                let files = clipboard::copied_files_on(selection);
                if !selection.current() {
                    return Err("Copy the files again and try again".into());
                }
                files
            }
        };
        let paths = copied.map_err(|e| format!("Can’t read the clipboard: {e}"))?.paths;
        if paths.is_empty() {
            return Err("Copy files in this computer’s file manager first, or drag them onto this window".into());
        }
        if Desk.locked() {
            return Err("Unlock this computer to send files".into());
        }
        self.service.send_paths(paths);
        Ok(())
    }

    /// Asks for the files copied on the other computer. What to say about it.
    pub fn pull(&self, host: Option<HostType>) -> String {
        match self.service.pull() {
            Ok(()) => format!("Asking {} for the files copied there…", HostType::the(host)),
            Err(e) => format!("Can’t get files: {e}"),
        }
    }

    pub fn cancel(&self) -> &'static str {
        // All, always: pastes and a transfer can run at once.
        if self.service.cancel_all() | self.paste.cancel_all() | self.copied.cancel_all() { "File transfer cancelled" } else { "No file transfer in progress" }
    }

    pub fn progress(&self, host: Option<HostType>) -> Option<String> {
        let mut p = self.service.progress();
        p.extend(self.paste.progress());
        p.extend(self.copied.progress());
        progress_line(&p, HostType::the(host))
    }

    /// Shows where received files are, in the file manager.
    pub fn open_folder(&self) -> Result<(), String> {
        let dir = self.service.download_dir();
        crate::files::create_download_dir(&dir).map_err(|e| format!("Can’t open the folder: {e}"))?;
        crate::linux::notify::show_folder(&dir).map_err(|e| format!("Can’t open the folder: xdg-open: {e}"))
    }
}

/// What to tell the user, and the line for the log, which never names a file.
pub fn told(n: Notice, host: Option<HostType>) -> Option<(String, String)> {
    let host = HostType::the(host);
    Some(match n {
        Notice::Received { files, bytes, dir, .. } => {
            let what = format!("{} ({})", count_files(files), human_bytes(bytes));
            (format!("Received {what} — in {}", short(&dir)), format!("received {what}"))
        }
        Notice::Sent { files, bytes } => {
            let what = format!("{} ({})", count_files(files), human_bytes(bytes));
            (format!("Sent {what} to {host}"), format!("sent {what}"))
        }
        // The progress line says it; there is no audit log here.
        Notice::Started { .. } | Notice::GoesOn { .. } | Notice::Audit { .. } => return None,
        Notice::Paused => (PAUSED.into(), "transfers wait for the connection".into()),
        Notice::Failed(m) => (m, "a transfer failed; the reason was shown".into()),
        Notice::Info(m) => (m, "a note was shown".into()),
    })
}

/// `dir` with `~` for the home folder.
fn short(dir: &Path) -> String {
    let home = std::env::var_os("HOME").filter(|h| h.len() > 1);
    match home.and_then(|h| Some(dir.strip_prefix(h).ok()?.display().to_string())) {
        Some(d) => format!("~/{d}"),
        None => dir.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_names_no_file() {
        for n in [
            Notice::Received { files: 1, bytes: 5, dir: "/h/secret".into(), items: vec!["/h/secret/secret.txt".into()] },
            Notice::Sent { files: 2, bytes: 5 },
            Notice::Failed("secret.txt changed".into()),
            Notice::Info("Skipped 1 file: secret.lnk".into()),
        ] {
            let (text, log) = told(n, Some(HostType::Mac)).unwrap();
            assert!(!text.is_empty() && !log.is_empty() && !log.contains("secret"), "{log}");
        }
        assert_eq!(told(Notice::Sent { files: 1, bytes: 5 }, Some(HostType::Mac)).unwrap().0, "Sent 1 file (5 bytes) to the Mac");
    }

    #[test]
    fn turned_off_there_is_none() {
        let off = Config { file_transfer: false, ..Config::default() };
        assert!(Files::start(&off, true, || true, |_| {}).is_none());
        let on = Files::start(&Config::default(), true, || true, |_| {}).unwrap();
        let s = on.menu(MenuState::default());
        assert!(s.files_on && !s.file_transfer && !s.file_pull && !s.files_busy, "nobody is connected");
        assert!(on.send_dropped(Vec::new()).is_err());
        on.finish();
    }
}

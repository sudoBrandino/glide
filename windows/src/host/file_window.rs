//! The host's end of the file window (docs/PROTOCOL.md §15): answers what the viewer asks about this computer's folders,
//! and starts what it gets and puts. `folders` knows what may be seen, and `files::Service` moves the files.

use super::folders::{Folders, Places};
use super::log;
use super::person::{Person, Visitor};
use crate::copied::LOCKED;
use crate::files::{status, Fail, LockedFn, Pick, Service, Target};
use crate::protocol::FolderMsg;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;

/// Questions that wait for their turn. A person asks one at a time.
const WAITING_MAX: usize = 32;

/// The switch is off (`Person::allows_files`).
pub const OFF: &str = "looking through files is turned off on that computer";

/// Sends a message to the viewer. `true`: a part of a listing, which lets everything else go first.
pub type TellFn = Arc<dyn Fn(&FolderMsg, bool) -> io::Result<()> + Send + Sync>;

/// What the viewer may do besides looking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ways {
    pub get: bool,
    pub put: bool,
}

pub struct FileWindow {
    inner: Arc<Inner>,
    jobs: SyncSender<(FolderMsg, u64)>,
}

struct Inner {
    folders: Folders,
    service: Service,
    locked: LockedFn,
    person: Arc<dyn Person>,
    who: Visitor,
    /// The connection has the screen too. Else the person here knows about it already.
    screen: bool,
    tell: TellFn,
    ways: Ways,
    /// Counts the `FolderOpen`s: a new one ends the one that still runs.
    opens: AtomicU64,
}

impl FileWindow {
    pub fn start(who: Visitor, screen: bool, places: Places, ways: Ways, service: Service, locked: LockedFn, person: Arc<dyn Person>, tell: TellFn) -> Option<FileWindow> {
        let inner = Arc::new(Inner { folders: Folders::new(places), service, locked, person, who, screen, tell, ways, opens: AtomicU64::new(0) });
        let (jobs, rx) = sync_channel(WAITING_MAX);
        let (i, id) = (inner.clone(), inner.who.id);
        let started = std::thread::Builder::new().name("glide-file-window".into()).spawn(move || i.work(rx));
        started.map_err(|e| log(&format!("session {id}: files: no thread for the file window: {e}"))).ok()?;
        Some(FileWindow { inner, jobs })
    }

    /// `m` has no effect: tells the viewer.
    pub fn refuse(&self, m: &FolderMsg, status: u8, why: &str) {
        self.inner.refuse(m, status, why);
    }

    /// A message from the viewer (receive thread; returns quickly).
    pub fn on_message(&self, m: FolderMsg) {
        let i = &self.inner;
        let open = match m {
            FolderMsg::Open { .. } => i.opens.fetch_add(1, Ordering::SeqCst) + 1,
            // Its offer comes right after it, and waits for the answer.
            FolderMsg::Put { request, folder, transfer } => return i.put(request, folder, transfer),
            FolderMsg::Get { .. } | FolderMsg::New { .. } => 0,
            // Only a host sends these.
            FolderMsg::Listing { .. } | FolderMsg::Result { .. } => return,
        };
        if let Err(TrySendError::Full((m, _))) = self.jobs.try_send((m, open)) {
            i.refuse(&m, status::BUSY, "");
        }
    }
}

impl Inner {
    fn work(&self, jobs: Receiver<(FolderMsg, u64)>) {
        // An empty card reader is an error to answer, not a question for the person here.
        #[cfg(windows)]
        // SAFETY: about this thread only.
        unsafe {
            use windows::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS};
            let _ = SetThreadErrorMode(SEM_FAILCRITICALERRORS, None);
        }
        let mut looked = false;
        for (m, open) in jobs {
            if let Err((s, why)) = self.check() {
                self.refuse(&m, s, why);
                continue;
            }
            if !std::mem::replace(&mut looked, true) {
                log(&format!("session {}: files: the viewer looks through this computer's folders", self.who.id));
                if self.screen {
                    self.person.looked(&self.who);
                }
            }
            match m {
                FolderMsg::Open { request, folder, flags } => self.list(request, folder, flags, open),
                FolderMsg::Get { request, ids } => self.get(request, &ids),
                FolderMsg::New { request, folder, name } => self.new_folder(request, folder, &name),
                _ => {}
            }
        }
    }

    /// Nothing may be seen or taken now: the switch, or the lock. Asked again wherever something takes a while.
    fn check(&self) -> Result<(), (u8, &'static str)> {
        match () {
            _ if !self.person.allows_files() => Err((status::DECLINED, OFF)),
            _ if (self.locked)() => Err((status::LATER, LOCKED)),
            _ => Ok(()),
        }
    }

    fn result(&self, request: u32, status: u8, detail: &str, id: u32) {
        let _ = (self.tell)(&FolderMsg::Result { request, status, detail: detail.into(), id }, false);
    }

    fn refuse(&self, m: &FolderMsg, status: u8, why: &str) {
        match m {
            FolderMsg::Open { request, .. } => {
                let _ = (self.tell)(&FolderMsg::Listing { request: *request, status, detail: why.into(), more: false, entries: vec![] }, true);
            }
            FolderMsg::Get { request, .. } | FolderMsg::New { request, .. } | FolderMsg::Put { request, .. } => self.result(*request, status, why, 0),
            _ => {}
        }
    }

    fn list(&self, request: u32, folder: u32, flags: u8, open: u64) {
        let current = || self.opens.load(Ordering::SeqCst) == open;
        if !current() {
            return;
        }
        let part = |status: u8, detail: &str, more: bool, entries| (self.tell)(&FolderMsg::Listing { request, status, detail: detail.into(), more, entries }, true);
        let mut over = Ok(());
        let last = self.folders.list(folder, flags, &mut |entries| {
            // A large folder takes a while.
            over = self.check();
            over.is_ok() && current() && part(status::OK, "", true, entries).is_ok()
        });
        // Nothing for one that a new question ended. Asked again at the end, as nothing may be shown after the lock.
        match last {
            Some((s, entries)) if current() => {
                let _ = match self.check() {
                    Ok(()) => part(s, "", false, entries),
                    Err((s, why)) => part(s, why, false, vec![]),
                };
            }
            Some(_) => {}
            None => drop(over.map_err(|(s, why)| part(s, why, false, vec![]))),
        }
    }

    fn get(self: &Inner, request: u32, ids: &[u32]) {
        if !self.ways.get {
            return self.result(request, status::DECLINED, "that computer doesn't send files", 0);
        }
        let items = match self.folders.picked(ids) {
            Ok(p) if !p.is_empty() => p,
            Ok(_) => return self.result(request, status::NOTHING, "", 0),
            Err(s) => return self.result(request, s, "", 0),
        };
        log(&format!("session {}: files: the viewer picked {} item(s)", self.who.id, items.len()));
        let tell = self.tell.clone();
        let tell = move |status: u8, detail: String, id: u32| drop(tell(&FolderMsg::Result { request, status, detail, id }, false));
        // The switch counts for each file: one that is on its way may finish.
        let (person, here) = (self.person.clone(), self.folders.may_send());
        let may = move |f: &std::fs::File| if person.allows_files() { Ok(here(f)) } else { Err(OFF) };
        self.service.send_picked(Pick { items, enter: Box::new(self.folders.inside()), may: Arc::new(may), tell: Box::new(tell) }, Some(self.locked.clone()));
    }

    fn put(self: &Arc<Inner>, request: u32, folder: u32, transfer: u32) {
        let i = self.clone();
        let open = move || -> Result<Target, Fail> {
            let r = match i.ways.put {
                false => Err((status::DECLINED, "receiving files is turned off on that computer")),
                true => i.check().and_then(|()| i.folders.folder(folder).map_err(|s| (s, status::text(s)))),
            };
            let (s, why) = r.as_ref().err().copied().unwrap_or((status::OK, ""));
            i.result(request, s, why, 0);
            let person = i.person.clone();
            let still = move || if person.allows_files() { Ok(()) } else { Err(OFF) };
            r.map(|o| Target { dir: o.path(), shown: o.shown(), open: Box::new(o), still: Box::new(still) }).map_err(|(s, why)| (s, why.to_string()))
        };
        self.service.put(transfer, Box::new(open));
    }

    fn new_folder(&self, request: u32, folder: u32, name: &str) {
        if !self.ways.put {
            return self.result(request, status::DECLINED, "receiving files is turned off on that computer", 0);
        }
        match self.folders.new_folder(folder, name) {
            Ok(id) => {
                // (Glide Cloud's audit log knows files only.)
                log(&format!("session {}: files: the viewer made a folder", self.who.id));
                self.result(request, status::OK, "", id)
            }
            Err(s) => self.result(request, s, "", 0),
        }
    }
}

//! Files copied on this computer, for the other one to paste (docs/PROTOCOL.md §6.7, §6.8): the sending
//! side of `crate::paste`, and what `FileClipHost.swift` is on the Mac. Copying only announces them.
//! The other side asks for the list, and then for contents, when something there pastes.
//!
//! The host uses it for its viewer (§6.7), and the viewer for the computer it controls (§6.8). There the
//! side that asks is the controlled one, so less is given away: only what is on the clipboard now or was
//! listed before gets listed, and nothing more of a copy whose paste was cancelled here.
//!
//! After a lost connection a paste goes on (§6.9): the lists that were read are kept for a moment (`Rest`), and
//! what the next connection finds there can be fetched again, from the middle of a file too.
//!
//! Independent of `files::Service`: up to `MAX_FETCHES` fetches run at once, in turn. One thread
//! reads the files and sends; the acknowledgements bound what is on its way.

use crate::files::{collect_known, count_files, human_bytes, status, Limits, Outgoing, Progress, SendFn, SourceFile, Transferred, NOT_ALLOWED, ASK_AGAIN};
use crate::paste::End;
use crate::protocol::{FileMsg, FILE_CHUNK_MAX, FILE_FETCH_ID_BITS, FILE_SEND_WINDOW};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Fetches open at once, and copies remembered so that a running paste goes on (§6.7).
const MAX_FETCHES: usize = 4;
const CLIPS_KEPT: usize = 4;
/// Most files in the lists that wait for a connection. Newer ones count first.
const FILES_KEPT: usize = if cfg!(test) { 6 } else { 50_000 };
/// The person is told again that a clip is being read, at the earliest after this long.
const TOLD_EVERY: Duration = Duration::from_secs(10);
const CANCELLED: &str = "cancelled on the other computer";
const GONE: &str = "those files are no longer on the other computer's clipboard";
/// The answer to whoever asks for copied files while this computer is locked.
pub const LOCKED: &str = "The other computer is locked";
/// A paste of many small files doesn't ask before each one.
pub(crate) const LOCK_ASKED_EVERY: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Something on the computer that is controlled from here started to read these files (§6.8).
    Started { files: u32, bytes: u64 },
    /// These files' contents were sent, whatever the other side says about them: for the audit.
    Sent(Transferred),
    /// The other side says a program there read this many files to the end.
    Pasted { files: u32, bytes: u64 },
    Failed(String),
    Info(String),
}

enum Job {
    Copied(u32, Vec<PathBuf>),
    List(u32),
    Fetch { id: u32, clip: u32, first: u32, offset: u64 },
    /// The viewer asks whether the pastes of a list go on (§6.9).
    GoOn { id: u32, list: [u8; 32] },
    /// What the host says to that.
    At { id: u32, status: u8 },
    /// No list of the last connection goes on.
    Forget,
    /// `Inbox::acks` has something.
    Acks,
    Done { id: u32, files: u32 },
    Cancel { id: u32, reason: u8 },
    /// The other side sent more than may wait: its fetches end.
    Overflow,
    /// Clipboard sync went off: every fetch ends and every clip is forgotten.
    Off,
    /// The user cancelled.
    CancelAll,
    Stop,
    /// The connection is lost: what goes on is sent there, if it is kept for this long.
    Lost(mpsc::Sender<Rest>, Duration),
}

/// Most messages of the other side that may wait for the worker, which waits itself while the line is slow. Who pastes
/// needs a few for each fetch, and only `MAX_FETCHES` run at once.
const JOBS_MAX: usize = 4096;
/// Most fetches whose acknowledgement may wait. Only the last one of each counts.
const ACKS_MAX: usize = 4 * MAX_FETCHES;

/// What the other side sent and the worker hasn't taken yet.
#[derive(Default)]
struct Inbox {
    jobs: AtomicUsize,
    acks: Mutex<Vec<(u32, u64)>>,
    /// `Job::Overflow` waits: what comes until then is dropped.
    overflowed: AtomicBool,
}

/// What a lost connection leaves for the next one with the same side: the lists that were read. In memory only.
#[derive(Default)]
pub struct Rest {
    /// The number of the last clip. The next connection counts on, so that no number means two things.
    last: u32,
    lists: Vec<Waiting>,
}

/// A list whose pastes may go on, if the viewer asks for it.
struct Waiting {
    clip: Clip,
    /// The SHA-256 of the message that it was sent in.
    sha256: [u8; 32],
    until: Instant,
    /// When to ask the host (the viewer's side).
    ask: Option<Instant>,
}

impl Rest {
    /// When the last of them is over. None: there is nothing to keep.
    pub(crate) fn until(&self) -> Option<Instant> {
        self.lists.iter().map(|w| w.until).max()
    }
}

/// The clips announced so far.
struct Clips {
    /// The number of the last one.
    last: u32,
    /// The one whose files are on the clipboard now.
    current: Option<u32>,
    /// Clipboard sync is on.
    on: bool,
}

struct Shared {
    /// The end that pastes: the other one.
    pasting: End,
    send: SendFn,
    jobs: mpsc::Sender<Job>,
    inbox: Arc<Inbox>,
    clips: Arc<Mutex<Clips>>,
    /// The fetches that run.
    progress: Arc<Mutex<Vec<Progress>>>,
    /// Clips whose list was asked for and isn't being answered yet. Asking again changes nothing then: lists are
    /// long, and a peer that reads slowly could make them pile up here.
    listing: Arc<Mutex<HashSet<u32>>>,
    /// Closed when the thread has ended.
    ended: Mutex<mpsc::Receiver<()>>,
}

/// The copied files of one session.
#[derive(Clone)]
pub struct Copied(Arc<Shared>);

impl Copied {
    /// `locked`: nobody may take files from this computer now (`host::files::FileDesk::locked`).
    pub fn start(pasting: End, limits: Limits, send: SendFn, locked: impl Fn() -> bool + Send + 'static, notify: impl Fn(Event) + Send + 'static) -> std::io::Result<Copied> {
        Copied::start_with(pasting, limits, send, locked, || true, notify, Rest::default())
    }

    /// `settled`: asked before files are listed for the first time. Returns once `announce` and `withdraw`
    /// were called for what is on the clipboard at that moment; false = that can't be found out.
    /// `rest`: what the last connection with the same side left. The viewer asks the host for it at once.
    pub fn start_with(
        pasting: End,
        limits: Limits,
        send: SendFn,
        locked: impl Fn() -> bool + Send + 'static,
        settled: impl Fn() -> bool + Send + 'static,
        notify: impl Fn(Event) + Send + 'static,
        rest: Rest,
    ) -> std::io::Result<Copied> {
        let (jobs, rx) = mpsc::channel();
        let (alive, ended) = mpsc::channel();
        let listing = Arc::<Mutex<HashSet<u32>>>::default();
        let inbox = Arc::<Inbox>::default();
        let clips = Arc::new(Mutex::new(Clips { last: rest.last, current: None, on: true }));
        let progress = Arc::<Mutex<Vec<Progress>>>::default();
        let mut waiting = rest.lists;
        waiting.iter_mut().for_each(|w| w.ask = (pasting == End::Host).then(Instant::now));
        let mut w = Worker {
            pasting,
            limits,
            send: send.clone(),
            locked: Box::new(locked),
            settled: Box::new(settled),
            announced: clips.clone(),
            cancelled: HashSet::new(),
            progress: progress.clone(),
            open_at: None,
            notify: Box::new(notify),
            listing: listing.clone(),
            inbox: inbox.clone(),
            clips: VecDeque::new(),
            waiting,
            fetches: vec![],
        };
        std::thread::Builder::new().name("glide-copied".into()).spawn(move || {
            let _alive = alive;
            w.run(&rx);
        })?;
        Ok(Copied(Arc::new(Shared { pasting, send, jobs, inbox, clips, progress, listing, ended: Mutex::new(ended) })))
    }

    /// Is `m` for this module (rather than for `files::Service`)?
    pub fn wants(&self, m: &FileMsg) -> bool {
        match m {
            FileMsg::ClipList { .. } | FileMsg::ClipFetch { .. } => true,
            FileMsg::Ack { id, .. } | FileMsg::Done { id, .. } | FileMsg::Cancel { id, .. } => self.0.pasting.is_fetch(*id),
            // Only a viewer asks, only a host answers.
            FileMsg::Resume { id, .. } => self.0.pasting == End::Viewer && End::Viewer.is_fetch(*id),
            FileMsg::ResumeAt { id, .. } => self.0.pasting == End::Host && End::Host.is_fetch(*id),
            _ => false,
        }
    }

    /// `paths` were copied. The message goes out on the calling thread, so it keeps its place among
    /// the clipboard messages sent from there.
    pub fn announce(&self, paths: Vec<PathBuf>) {
        let items = paths.len().try_into().unwrap_or(u32::MAX);
        let mut c = self.0.clips.lock().unwrap();
        if !c.on {
            return;
        }
        c.last = c.last.checked_add(1).unwrap_or(1);
        c.current = Some(c.last);
        // Before the message: the answer to it must find the clip.
        self.job(Job::Copied(c.last, paths));
        let _ = (self.0.send)(&FileMsg::Clip { clip: c.last, items }, false);
    }

    /// Clipboard sync goes on or off (§5). Once this returns after an off, no announcement goes out.
    pub fn switch(&self, on: bool) {
        let mut c = self.0.clips.lock().unwrap();
        if std::mem::replace(&mut c.on, on) && !on {
            c.current = None;
            self.job(Job::Off);
        }
    }

    /// Something else is on the clipboard now. Running pastes go on.
    pub fn withdraw(&self) {
        let mut c = self.0.clips.lock().unwrap();
        if !c.on {
            return;
        }
        c.last = c.last.checked_add(1).unwrap_or(1);
        c.current = None;
        let _ = (self.0.send)(&FileMsg::Clip { clip: c.last, items: 0 }, false);
    }

    /// The user cancelled: every fetch ends, and nothing more is given of what was listed until now.
    /// False = nothing was on its way.
    pub fn cancel_all(&self) -> bool {
        let busy = !self.progress().is_empty();
        // Always: between two files of a paste nothing may be on its way.
        self.job(Job::CancelAll);
        busy
    }

    pub fn progress(&self) -> Vec<Progress> {
        self.0.progress.lock().unwrap().clone()
    }

    /// A message from the other side (receive thread; returns quickly).
    pub fn on_message(&self, m: FileMsg) {
        let job = match m {
            FileMsg::ClipList { clip } => {
                let mut l = self.0.listing.lock().unwrap();
                if !l.contains(&clip) && self.take(Job::List(clip)) {
                    l.insert(clip);
                }
                return;
            }
            FileMsg::ClipFetch { id, clip, first, offset } => Job::Fetch { id, clip, first, offset },
            FileMsg::Resume { id, offer, .. } => Job::GoOn { id, list: offer },
            FileMsg::ResumeAt { id, status, .. } => Job::At { id, status },
            FileMsg::Ack { id, bytes } => {
                let mut acks = self.0.inbox.acks.lock().unwrap();
                if let Some(a) = acks.iter_mut().find(|a| a.0 == id) {
                    a.1 = a.1.max(bytes);
                } else if acks.len() < ACKS_MAX {
                    acks.push((id, bytes));
                    if acks.len() == 1 {
                        self.job(Job::Acks);
                    }
                }
                return;
            }
            FileMsg::Done { id, files } => Job::Done { id, files },
            FileMsg::Cancel { id, reason, .. } => Job::Cancel { id, reason },
            _ => return,
        };
        self.take(job);
    }

    /// A job from the other side. False = too many wait.
    fn take(&self, j: Job) -> bool {
        let i = &self.0.inbox;
        if i.overflowed.load(Ordering::Relaxed) {
            return false;
        }
        if i.jobs.load(Ordering::Relaxed) >= JOBS_MAX {
            i.overflowed.store(true, Ordering::Relaxed);
            self.job(Job::Overflow);
            return false;
        }
        i.jobs.fetch_add(1, Ordering::Relaxed);
        self.job(j);
        true
    }

    /// Nothing goes on that the last connection left.
    pub fn forget(&self) {
        self.job(Job::Forget);
    }

    /// The connection is lost: as `stop`, and what may go on for so long on the next one.
    pub fn lost(&self, wait: Duration, keep_for: Duration) -> Option<Rest> {
        let (tx, rx) = mpsc::channel();
        self.job(Job::Lost(tx, keep_for));
        rx.recv_timeout(wait).ok()
    }

    /// The connection is closed: waits, at most `wait`, until everything sent was reported.
    pub fn stop(&self, wait: Duration) {
        self.job(Job::Stop);
        let _ = self.0.ended.lock().unwrap().recv_timeout(wait);
    }

    fn job(&self, j: Job) {
        let _ = self.0.jobs.send(j);
    }
}

struct Clip {
    id: u32,
    paths: Vec<PathBuf>,
    /// Fixed when it is first asked for: every answer and every fetch sees the same files.
    files: Option<List>,
    /// When the person was last told that they are being read, and from which file on.
    told: Option<(Instant, usize)>,
}

#[derive(Clone)]
struct List {
    files: Arc<Vec<SourceFile>>,
    total: u64,
    /// What was left out.
    note: String,
}

impl List {
    /// How the other side hears of it, always the same.
    fn message(&self, clip: u32) -> FileMsg {
        let files = self.files.iter().map(|f| f.entry.clone()).collect();
        FileMsg::ClipListing { clip, status: status::OK, detail: self.note.clone(), total_bytes: self.total, files }
    }
}

struct Fetch {
    out: Outgoing,
    acked: u64,
    /// Already present before this fetch. Acknowledgements count only new bytes.
    offset: u64,
    progress: Progress,
    /// Every file was sent; only the other side's last word is left.
    all_sent: bool,
}

impl Fetch {
    fn ready(&self) -> bool {
        !self.all_sent && self.out.sent - self.acked + FILE_CHUNK_MAX as u64 <= FILE_SEND_WINDOW
    }
}

struct Worker {
    pasting: End,
    limits: Limits,
    send: SendFn,
    locked: Box<dyn Fn() -> bool + Send>,
    settled: Box<dyn Fn() -> bool + Send>,
    announced: Arc<Mutex<Clips>>,
    /// Clips whose paste was cancelled here.
    cancelled: HashSet<u32>,
    progress: Arc<Mutex<Vec<Progress>>>,
    /// When this computer was last seen not to be locked.
    open_at: Option<Instant>,
    notify: Box<dyn Fn(Event) + Send>,
    listing: Arc<Mutex<HashSet<u32>>>,
    inbox: Arc<Inbox>,
    clips: VecDeque<Clip>,
    /// Of the last connection, until the other side has said that they go on.
    waiting: Vec<Waiting>,
    fetches: Vec<Fetch>,
}

impl Worker {
    fn run(&mut self, rx: &mpsc::Receiver<Job>) {
        let mut lost = None;
        loop {
            let next = self.look_at_waiting();
            let job = if self.fetches.iter().any(Fetch::ready) {
                match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {
                        self.pump();
                        continue;
                    }
                    j => j.ok(),
                }
            } else if let Some(at) = next {
                match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    j => j.ok(),
                }
            } else {
                rx.recv().ok()
            };
            match job {
                None | Some(Job::Stop) => break,
                Some(Job::Lost(tx, keep_for)) => {
                    lost = Some((tx, keep_for));
                    break;
                }
                Some(j) => self.handle(j),
            }
            self.show();
        }
        for f in std::mem::take(&mut self.fetches) {
            self.end(f, 0);
        }
        self.show();
        if let Some((tx, keep_for)) = lost {
            let _ = tx.send(self.rest(keep_for));
        }
    }

    /// What may go on: the lists that would still be read if the connection were there.
    fn rest(&mut self, keep_for: Duration) -> Rest {
        let until = Instant::now() + keep_for;
        let mut lists = std::mem::take(&mut self.waiting);
        for clip in std::mem::take(&mut self.clips) {
            // A larger number has no name in `Resume`.
            if clip.id & FILE_FETCH_ID_BITS != 0 || self.cancelled.contains(&clip.id) {
                continue;
            }
            let Some(l) = &clip.files else { continue };
            let sha256 = l.message(clip.id).fingerprint();
            lists.push(Waiting { clip, sha256, until, ask: None });
        }
        let mut files = 0;
        let mut fits = |w: &Waiting| {
            files += w.clip.files.as_ref().map_or(0, |l| l.files.len());
            files <= FILES_KEPT
        };
        let n = lists.iter().rev().take_while(|w| fits(w)).count();
        lists.drain(..lists.len() - n);
        Rest { last: self.announced.lock().unwrap().last, lists }
    }

    /// Drops what waited too long, and asks the host about the rest. When to look again.
    fn look_at_waiting(&mut self) -> Option<Instant> {
        if self.waiting.is_empty() {
            return None;
        }
        let now = Instant::now();
        self.waiting.retain(|w| w.until > now);
        for w in self.waiting.iter_mut().filter(|w| w.ask.is_some_and(|at| at <= now)) {
            w.ask = None;
            let _ = (self.send)(&FileMsg::Resume { id: self.pasting.list_id(w.clip.id), offer: w.sha256, index: 0, offset: 0 }, false);
        }
        self.waiting.iter().map(|w| w.ask.map_or(w.until, |a| a.min(w.until))).min()
    }

    /// The pastes of `w` go on.
    fn goes_on(&mut self, w: Waiting) {
        let at = self.clips.iter().position(|c| c.id > w.clip.id).unwrap_or(self.clips.len());
        self.clips.insert(at, w.clip);
        (self.notify)(Event::Info("pastes of files copied before the connection was lost go on".into()));
    }

    /// Host: the viewer asks for a list of the last connection. Whatever is wrong gets one answer, so nobody learns
    /// what is kept. Whether something may be sent is asked for each fetch.
    fn go_on_as_asked(&mut self, id: u32, list: [u8; 32]) {
        let i = self.waiting.iter().position(|w| self.pasting.list_id(w.clip.id) == id && w.sha256 == list);
        let status = if i.is_some() { status::OK } else { status::NOTHING };
        if let Some(i) = i {
            let w = self.waiting.remove(i);
            self.goes_on(w);
        }
        self.say(&FileMsg::ResumeAt { id, status, detail: String::new(), index: 0, offset: 0 });
    }

    /// Viewer: what the host says about list `id`.
    fn answered(&mut self, id: u32, status: u8) {
        let Some(i) = self.waiting.iter().position(|w| self.pasting.list_id(w.clip.id) == id) else { return };
        match status {
            status::LATER => self.waiting[i].ask = Some(Instant::now() + ASK_AGAIN),
            status::OK => {
                let w = self.waiting.remove(i);
                self.goes_on(w);
            }
            _ => drop(self.waiting.remove(i)),
        }
    }

    /// For `Copied::progress`.
    fn show(&self) {
        let mut p = self.progress.lock().unwrap();
        p.clear();
        p.extend(self.fetches.iter().map(|f| f.progress));
    }

    fn say(&self, m: &FileMsg) {
        let _ = (self.send)(m, false);
    }

    fn refuse(&self, id: u32, reason: u8, detail: &str) {
        self.say(&FileMsg::Cancel { id, reason, detail: detail.into() });
    }

    fn take(&mut self, id: u32) -> Option<Fetch> {
        let i = self.fetches.iter().position(|f| f.out.id == id)?;
        Some(self.fetches.remove(i))
    }

    fn handle(&mut self, j: Job) {
        if matches!(j, Job::List(_) | Job::Fetch { .. } | Job::GoOn { .. } | Job::At { .. } | Job::Done { .. } | Job::Cancel { .. }) {
            self.inbox.jobs.fetch_sub(1, Ordering::Relaxed);
        }
        match j {
            Job::Copied(id, paths) => {
                self.clips.push_back(Clip { id, paths, files: None, told: None });
                if self.waiting.len() + self.clips.len() > CLIPS_KEPT {
                    // Those that wait are older.
                    if !self.waiting.is_empty() {
                        self.waiting.remove(0);
                    } else if let Some(c) = self.clips.pop_front() {
                        self.cancelled.remove(&c.id);
                    }
                }
            }
            Job::List(clip) => {
                // Before the answer: who has it may ask again at once.
                self.listing.lock().unwrap().remove(&clip);
                self.list(clip);
            }
            Job::Fetch { id, clip, first, offset } => self.fetch(id, clip, first as usize, offset),
            Job::GoOn { id, list } => self.go_on_as_asked(id, list),
            Job::At { id, status } => self.answered(id, status),
            Job::Forget => self.waiting.clear(),
            Job::Acks => {
                for (id, bytes) in std::mem::take(&mut *self.inbox.acks.lock().unwrap()) {
                    if let Some(f) = self.fetches.iter_mut().find(|f| f.out.id == id) {
                        f.acked = f.acked.max(bytes.min(f.out.sent));
                        f.progress.confirm(f.offset + f.acked, Instant::now());
                    }
                }
            }
            Job::Overflow => {
                self.inbox.overflowed.store(false, Ordering::Relaxed);
                (self.notify)(Event::Info("the other side sent more messages about pastes than may wait".into()));
                for f in std::mem::take(&mut self.fetches) {
                    self.refuse(f.out.id, status::PROTOCOL, "flow control ignored");
                    self.end(f, 0);
                }
            }
            Job::Done { id, files } => {
                if let Some(f) = self.take(id) {
                    self.end(f, files);
                }
            }
            Job::Cancel { id, reason } => {
                if let Some(f) = self.take(id) {
                    (self.notify)(Event::Info(format!("the other side stopped a paste ({})", status::text(reason))));
                    self.end(f, 0);
                }
            }
            Job::CancelAll => {
                self.waiting.clear();
                self.cancelled.extend(self.clips.iter().filter(|c| c.files.is_some()).map(|c| c.id));
                for f in std::mem::take(&mut self.fetches) {
                    self.refuse(f.out.id, status::CANCELLED, CANCELLED);
                    self.end(f, 0);
                }
            }
            Job::Off => {
                self.waiting.clear();
                self.clips.clear();
                self.cancelled.clear();
                for f in std::mem::take(&mut self.fetches) {
                    self.refuse(f.out.id, status::CANCELLED, "clipboard sync was turned off");
                    self.end(f, 0);
                }
            }
            Job::Stop | Job::Lost(..) => {}
        }
    }

    fn is_locked(&mut self) -> bool {
        let locked = (self.locked)();
        self.open_at = (!locked).then(Instant::now);
        locked
    }

    fn not_sent(&self) {
        (self.notify)(Event::Info("this computer is locked, the copied files weren't sent".into()));
    }

    /// Its files were listed, and are fixed since.
    fn listed(&self, clip: u32) -> bool {
        self.clips.iter().any(|c| c.id == clip && c.files.is_some())
    }

    /// Why the computer that is controlled from here gets nothing of `clip` (§6.8, privacy 2 and 3).
    fn withheld(&self, clip: u32) -> Option<crate::files::Fail> {
        if self.pasting == End::Viewer {
            return None;
        }
        if self.cancelled.contains(&clip) {
            return Some((status::CANCELLED, CANCELLED.into()));
        }
        let current = || (self.settled)() && self.announced.lock().unwrap().current == Some(clip);
        (!self.listed(clip) && !current()).then(|| (status::NOTHING, GONE.into()))
    }

    fn list(&mut self, clip: u32) {
        let known = self.listed(clip);
        // Asked again afterwards: a large folder takes a while to read, and its names stay here too.
        let list = if self.is_locked() {
            None
        } else if let Some((status, why)) = self.withheld(clip) {
            // Nobody here did anything, so this is no notice.
            (self.notify)(Event::Info(format!("a list of files copied earlier was refused ({})", status::text(status))));
            return self.say(&FileMsg::ClipListing { clip, status, detail: why, total_bytes: 0, files: vec![] });
        } else {
            let files = self.files_of(clip);
            (!self.is_locked()).then_some(files)
        };
        let Some(list) = list else {
            // It doesn't count as listed then.
            for c in self.clips.iter_mut().filter(|c| c.id == clip && !known) {
                c.files = None;
            }
            self.not_sent();
            return self.say(&FileMsg::ClipListing { clip, status: status::DECLINED, detail: LOCKED.into(), total_bytes: 0, files: vec![] });
        };
        let m = match list {
            Ok(l) => {
                // For the log: the note itself names files.
                let note = if l.note.is_empty() { "" } else { " (some left out)" };
                (self.notify)(Event::Info(format!("the other side asked for the copied files: {}, {}{note}", count_files(l.files.len() as u32), human_bytes(l.total))));
                l.message(clip)
            }
            Err((status, why)) => {
                (self.notify)(Event::Failed(format!("Copied files not pasted: {why}")));
                FileMsg::ClipListing { clip, status, detail: why, total_bytes: 0, files: vec![] }
            }
        };
        self.say(&m);
    }

    fn files_of(&mut self, clip: u32) -> Result<List, crate::files::Fail> {
        let Some(c) = self.clips.iter_mut().find(|c| c.id == clip) else { return Err((status::NOTHING, GONE.into())) };
        if let Some(l) = &c.files {
            return Ok(l.clone());
        }
        for p in &c.paths {
            if std::fs::symlink_metadata(p).is_err() {
                let name = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy();
                return Err((status::NOTHING, format!("“{name}” is no longer where it was copied")));
            }
        }
        let got = collect_known(&c.paths, &self.limits)?;
        let mut note = String::new();
        if !got.skipped.is_empty() {
            note = format!("Left out: {}", got.skipped[..got.skipped.len().min(3)].join(", "));
            if got.skipped.len() > 3 {
                note += &format!(" and {} more", got.skipped.len() - 3);
            }
        }
        if got.files.is_empty() {
            return Err((status::NOTHING, if note.is_empty() { "only empty folders were copied".into() } else { note }));
        }
        Ok(c.files.insert(List { files: Arc::new(got.files), total: got.total, note }).clone())
    }

    fn fetch(&mut self, id: u32, clip: u32, first: usize, offset: u64) {
        if !self.pasting.is_fetch(id) || self.fetches.iter().any(|f| f.out.id == id) {
            return self.refuse(id, status::PROTOCOL, "bad fetch id");
        }
        if self.is_locked() {
            self.not_sent();
            return self.refuse(id, status::DECLINED, LOCKED);
        }
        let list = self.clips.iter().find(|c| c.id == clip).and_then(|c| c.files.clone());
        let Some(l) = list.filter(|l| first < l.files.len()) else { return self.refuse(id, status::NOTHING, GONE) };
        if offset > l.files[first].entry.size {
            return self.refuse(id, status::PROTOCOL, "bad position");
        }
        if let Some((reason, why)) = self.withheld(clip) {
            return self.refuse(id, reason, &why);
        }
        if self.fetches.len() >= MAX_FETCHES {
            return self.refuse(id, status::BUSY, "too many pastes at once");
        }
        let (all, total) = (l.files.len() as u32, l.total);
        let out = Outgoing::fetch(id, l.files, first, offset);
        // Once for all fetches of a paste, also when the other computer starts and cancels them again and again.
        // But never less than what it reads: if it comes back for more, the person hears of the whole clip.
        if let Some(c) = self.clips.iter_mut().find(|c| c.id == clip).filter(|_| self.pasting == End::Host) {
            let told = c.told.filter(|(at, _)| at.elapsed() < TOLD_EVERY).map(|(_, from)| from);
            if told.is_none_or(|from| first < from) {
                // With an offset too it hears of the whole file: the rest may be fetched right after.
                let (from, files, bytes) = if told.is_some() { (0, all, total) } else { (first, out.wanted(), out.total + offset) };
                c.told = Some((Instant::now(), from));
                (self.notify)(Event::Started { files, bytes });
            }
        }
        let progress = Progress::new(false, out.wanted(), offset, offset + out.total);
        self.fetches.push(Fetch { out, acked: 0, offset, progress, all_sent: false });
    }

    /// Sends one message of every fetch that may.
    fn pump(&mut self) {
        let before = self.fetches.len();
        for mut f in std::mem::take(&mut self.fetches) {
            if f.ready() {
                // A file on its way may finish. The next one isn't started on a locked computer. What another
                // computer pastes from its viewer arrives whole (§6.8).
                if self.pasting == End::Viewer && f.out.between_files() && self.open_at.is_none_or(|t| t.elapsed() >= LOCK_ASKED_EVERY) && self.is_locked() {
                    self.not_sent();
                    self.refuse(f.out.id, status::DECLINED, LOCKED);
                    self.end(f, 0);
                    continue;
                }
                let next = match f.out.catch_up() {
                    // The start of a large file is read once more. Others have their turn meanwhile.
                    Ok(true) => {
                        self.fetches.push(f);
                        continue;
                    }
                    Ok(false) => f.out.next_msg(),
                    Err(e) => Err(e),
                };
                match next {
                    Ok(Some(m)) => {
                        let sent = (self.send)(&m, matches!(m, FileMsg::Chunk { .. }));
                        if let FileMsg::Chunk { data, .. } = m {
                            f.out.recycle(data);
                        }
                        if let Err(e) = sent {
                            // Otherwise the connection is gone.
                            if e.kind() == std::io::ErrorKind::PermissionDenied {
                                self.refuse(f.out.id, status::DECLINED, NOT_ALLOWED);
                            }
                            self.end(f, 0);
                            continue;
                        }
                    }
                    Ok(None) => {
                        f.all_sent = true;
                        self.report(&f);
                    }
                    Err((reason, why)) => {
                        self.refuse(f.out.id, reason, &why);
                        let why = if reason == status::SOURCE_CHANGED { format!("“{why}” changed since it was copied") } else { why };
                        (self.notify)(Event::Failed(format!("A paste on the other computer stopped: {why}")));
                        self.end(f, 0);
                        continue;
                    }
                }
            }
            self.fetches.push(f);
        }
        // A local failure ends a fetch without another job to refresh its progress.
        if self.fetches.len() != before {
            self.show();
        }
    }

    fn report(&self, f: &Fetch) {
        for t in f.out.transferred() {
            (self.notify)(Event::Sent(t));
        }
    }

    /// `f` is over. `pasted`: how many files the other side says were used. Its acknowledgements
    /// don't tell: it reads ahead of the program that pastes.
    fn end(&self, f: Fetch, pasted: u32) {
        if !f.all_sent {
            self.report(&f);
        }
        let (files, bytes) = f.out.used(pasted);
        if files > 0 {
            (self.notify)(Event::Pasted { files, bytes });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paste::{Paste, PasteError, ThreadWaiter};
    use crate::protocol::FILE_CAPS_CLIP;
    use std::sync::OnceLock;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("glide-copied-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn file(&self, path: &str, data: &[u8]) -> PathBuf {
            let p = self.0.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn contents(seed: usize, size: usize) -> Vec<u8> {
        (0..size).map(|i| ((i * 13) ^ (i >> 9) ^ (seed * 57)) as u8).collect()
    }

    /// A host's messages and events, with nobody answering.
    struct Raw {
        c: Copied,
        msgs: mpsc::Receiver<FileMsg>,
        events: mpsc::Receiver<Event>,
        locked: Arc<AtomicBool>,
        /// Contents aren't let out any more.
        kept: Arc<AtomicBool>,
    }

    impl Raw {
        fn new() -> Raw {
            Raw::with(End::Viewer, true, Rest::default())
        }
        fn with(pasting: End, settled: bool, rest: Rest) -> Raw {
            let ((tx, msgs), (etx, events)) = (mpsc::channel(), mpsc::channel());
            let locked = Arc::new(AtomicBool::new(false));
            let kept = Arc::new(AtomicBool::new(false));
            let (l, k) = (locked.clone(), kept.clone());
            let send: SendFn = Arc::new(move |m: &FileMsg, bulk| match bulk && k.load(Ordering::SeqCst) {
                true => Err(std::io::ErrorKind::PermissionDenied.into()),
                false => tx.send(m.clone()).map_err(|_| std::io::ErrorKind::BrokenPipe.into()),
            });
            let limits = Limits { max_total_bytes: 10 << 20, max_files: 100 };
            let c = Copied::start_with(pasting, limits, send, move || l.load(Ordering::SeqCst), move || settled, move |e| drop(etx.send(e)), rest).unwrap();
            Raw { c, msgs, events, locked, kept }
        }
        fn next(&self) -> FileMsg {
            self.msgs.recv_timeout(Duration::from_secs(10)).expect("a message")
        }
        fn list(&self, clip: u32) -> (u8, String, usize) {
            self.c.on_message(FileMsg::ClipList { clip });
            match self.next() {
                FileMsg::ClipListing { status, detail, files, .. } => (status, detail, files.len()),
                m => panic!("{m:?}"),
            }
        }
        fn refused(&self, id: u32, clip: u32, first: u32) -> (u8, String) {
            self.c.on_message(FileMsg::ClipFetch { id, clip, first, offset: 0 });
            match self.next() {
                FileMsg::Cancel { id: i, reason, detail } if i == id => (reason, detail),
                m => panic!("{m:?}"),
            }
        }
        /// Asks for `clip` from byte `offset` of file `first` on.
        fn fetch(&self, id: u32, clip: u32, first: u32, offset: u64) {
            self.c.on_message(FileMsg::ClipFetch { id, clip, first, offset });
        }
        /// Copies `paths` and reads the list, as a program that pastes does. Its number and its hash.
        fn read(&self, paths: Vec<PathBuf>) -> (u32, [u8; 32]) {
            self.c.announce(paths);
            let FileMsg::Clip { clip, .. } = self.next() else { panic!() };
            self.c.on_message(FileMsg::ClipList { clip });
            let m = self.next();
            assert!(matches!(m, FileMsg::ClipListing { status: status::OK, .. }), "{m:?}");
            (clip, m.fingerprint())
        }
        fn lost(&self) -> Rest {
            self.lost_for(Duration::from_secs(60))
        }
        fn lost_for(&self, keep: Duration) -> Rest {
            self.c.lost(Duration::from_secs(10), keep).unwrap()
        }
        /// The viewer asks whether pastes of `clip` go on.
        fn asks(&self, clip: u32, list: [u8; 32]) -> u8 {
            let id = FILE_FETCH_ID_BITS | clip;
            let m = FileMsg::Resume { id, offer: list, index: 0, offset: 0 };
            assert!(self.c.wants(&m));
            self.c.on_message(m);
            match self.next() {
                FileMsg::ResumeAt { id: i, status, index: 0, offset: 0, detail } if i == id && detail.is_empty() => status,
                m => panic!("{m:?}"),
            }
        }
        /// The rest of a file, from `offset` on, and its hash.
        fn file(&self, id: u32, mut offset: u64, size: usize) -> (Vec<u8>, [u8; 32]) {
            let mut got = vec![];
            loop {
                match self.next() {
                    FileMsg::Chunk { id: i, offset: at, data, .. } => {
                        assert_eq!((i, at), (id, offset));
                        offset += data.len() as u64;
                        got.extend(data);
                        self.c.on_message(FileMsg::Ack { id, bytes: got.len() as u64 });
                    }
                    FileMsg::End { id: i, sha256, .. } => {
                        assert_eq!((i, offset), (id, size as u64));
                        return (got, sha256);
                    }
                    m => panic!("{m:?}"),
                }
            }
        }
        fn ended(self) -> Vec<Event> {
            self.c.stop(Duration::from_secs(10));
            self.events.try_iter().collect()
        }
    }

    const ID: u32 = FILE_FETCH_ID_BITS | 1;

    /// Windows' own pasting side at the other end, as in a real session.
    #[test]
    fn a_paste_gets_every_file() {
        let d = Dir::new("paste");
        let files = [("Photos/a.jpg", 3 * FILE_CHUNK_MAX + 5), ("Photos/2024/b.jpg", 0), ("note.txt", 17), ("Photos/z", 2 << 20)];
        for (i, (p, n)) in files.iter().enumerate() {
            d.file(p, &contents(i, *n));
        }
        let paste = Paste::new(crate::paste::End::Viewer, Limits::default(), true, |_| {});
        let (etx, events) = mpsc::channel();
        let p = paste.clone();
        let host = Copied::start(End::Viewer, Limits::default(), Arc::new(move |m: &FileMsg, _| { p.on_message(m.clone()); Ok(()) }), || false, move |e| drop(etx.send(e))).unwrap();
        let h = host.clone();
        paste.connected(Arc::new(move |m: &FileMsg, _| { assert!(h.wants(m), "{m:?}"); h.on_message(m.clone()); Ok(()) }), None);
        paste.set_caps(FILE_CAPS_CLIP);
        host.announce(vec![d.0.join("Photos"), d.0.join("note.txt")]);
        let (gen, clip) = paste.current().unwrap();
        let l = paste.listing(gen, clip, &ThreadWaiter::new()).unwrap();
        let mut got = 0;
        for (i, item) in l.items.iter().enumerate() {
            let Some(mut r) = paste.reader(&l, i) else { continue };
            let k = files.iter().position(|f| f.0.replace('/', "\\") == item.name).unwrap();
            let mut data = vec![0; files[k].1 + 1];
            assert_eq!(r.read(&mut data, &ThreadWaiter::new()), Ok(files[k].1));
            data.pop();
            assert!(data == contents(k, files[k].1), "{}", item.name);
            got += 1;
        }
        assert_eq!(got, files.len());
        host.withdraw();
        assert_eq!(paste.current(), None);
        let bytes = files.iter().map(|f| f.1 as u64).sum();
        let until = Instant::now() + Duration::from_secs(10);
        let mut seen = vec![];
        while !matches!(seen.last(), Some(Event::Pasted { .. })) {
            seen.push(events.recv_timeout(until - Instant::now()).unwrap());
        }
        assert_eq!(seen[1..], [Event::Sent(Transferred { files: 4, bytes, names: vec!["Photos".into(), "note.txt".into()], partial: false }), Event::Pasted { files: 4, bytes }]);
        host.stop(Duration::from_secs(10));
        assert_eq!(events.try_iter().count(), 0, "reported once");
    }

    /// The same after a lost connection (§6.9), whichever side has the files. Only the viewer asks.
    #[test]
    fn a_paste_goes_on_with_the_next_connection() {
        const SIZE: usize = 3 << 20;
        let d = Dir::new("next-connection");
        let (file, data) = (d.file("a.bin", &contents(1, SIZE)), contents(1, SIZE));
        for pasting in [End::Viewer, End::Host] {
            let paste = Paste::new(pasting, Limits::default(), true, |_| {});
            let offsets = Arc::<Mutex<Vec<u64>>>::default();
            // `most`: what lies further on in the file is lost on the way.
            let connect = |rest: Rest, most: u64| {
                let there = Arc::new(OnceLock::<Copied>::new());
                let (t, o) = (there.clone(), offsets.clone());
                let send: SendFn = Arc::new(move |m: &FileMsg, _| {
                    if let FileMsg::ClipFetch { offset, .. } = m {
                        o.lock().unwrap().push(*offset);
                    }
                    let c = t.wait();
                    assert!(c.wants(m), "{m:?}");
                    c.on_message(m.clone());
                    Ok(())
                });
                paste.connected(send, None);
                paste.identify(crate::files::kept::Who { key: [1; 32], user: None });
                paste.set_caps(FILE_CAPS_CLIP | crate::protocol::FILE_CAPS_PASTE | crate::protocol::FILE_CAPS_PASTE_RESUME);
                let p = paste.clone();
                let send: SendFn = Arc::new(move |m: &FileMsg, _| {
                    let lost = match m {
                        FileMsg::Chunk { offset, data, .. } => offset + data.len() as u64 > most,
                        FileMsg::End { .. } => most < SIZE as u64,
                        _ => false,
                    };
                    if !lost {
                        p.on_message(m.clone());
                    }
                    Ok(())
                });
                let c = Copied::start_with(pasting, Limits::default(), send, || false, || true, |_| {}, rest).unwrap();
                assert!(there.set(c.clone()).is_ok());
                c
            };
            let first = connect(Rest::default(), 1 << 20);
            first.announce(vec![file.clone()]);
            let (gen, clip) = paste.current().unwrap();
            let l = paste.listing(gen, clip, &ThreadWaiter::new()).unwrap();
            let mut r = paste.reader(&l, 0).unwrap();
            let (mut start, mut rest) = (vec![0; 500_000], vec![0; SIZE]);
            assert_eq!(r.read(&mut start, &ThreadWaiter::new()), Ok(500_000));
            let left = first.lost(Duration::from_secs(10), Duration::from_secs(60)).unwrap();
            paste.lost();
            let second = connect(left, u64::MAX);
            assert_eq!(r.read(&mut rest, &ThreadWaiter::new()), Ok(SIZE - 500_000), "{pasting:?}");
            assert!(start == data[..500_000] && rest[..SIZE - 500_000] == data[500_000..], "{pasting:?}");
            let offsets = offsets.lock().unwrap().clone();
            assert!(matches!(offsets[..], [0, 500_000..=u64::MAX]), "{pasting:?}: {offsets:?}");
            paste.disconnected();
            second.stop(Duration::from_secs(10));
        }
    }

    #[test]
    fn a_file_changed_since_the_list_fails_the_paste() {
        let d = Dir::new("changed");
        let f = d.file("a.txt", b"first");
        let r = Raw::new();
        r.c.announce(vec![f.clone()]);
        assert_eq!(r.next(), FileMsg::Clip { clip: 1, items: 1 });
        assert_eq!(r.list(1), (status::OK, String::new(), 1));
        // The same size, another time.
        std::fs::write(&f, b"other").unwrap();
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000)).unwrap();
        assert_eq!(r.refused(ID, 1, 0), (status::SOURCE_CHANGED, "a.txt".into()));
        std::fs::remove_file(&f).unwrap();
        assert_eq!(r.refused(ID, 1, 0), (status::SOURCE_CHANGED, "a.txt".into()));
        assert_eq!(r.list(1), (status::OK, String::new(), 1), "the same answer as before");
        assert!(!r.ended().iter().any(|e| matches!(e, Event::Sent(_))));
    }

    #[test]
    fn bad_requests_are_refused() {
        let d = Dir::new("refused");
        let f = d.file("a.txt", &contents(1, 1 << 20));
        let r = Raw::new();
        assert_eq!(r.list(1).0, status::NOTHING, "never announced");
        r.c.announce(vec![f.clone()]);
        r.next();
        assert_eq!(r.refused(ID, 1, 0).0, status::NOTHING, "not listed yet");
        r.list(1);
        assert_eq!(r.refused(ID, 1, 1).0, status::NOTHING);
        for id in [1, 0x8000_0001, FILE_FETCH_ID_BITS] {
            assert_eq!(r.refused(id, 1, 0).0, status::PROTOCOL, "{id:x}");
        }
        r.c.announce(vec![d.0.join("gone")]);
        r.next();
        let (s, why, _) = r.list(2);
        assert_eq!((s, why.as_str()), (status::NOTHING, "“gone” is no longer where it was copied"));
        for _ in 0..CLIPS_KEPT {
            r.c.announce(vec![f.clone()]);
            r.next();
        }
        assert_eq!(r.list(1).0, status::NOTHING, "only the last copies are kept");
        // Four at once; each stops at its window.
        r.list(6);
        for i in 0..MAX_FETCHES as u32 {
            r.c.on_message(FileMsg::ClipFetch { id: ID + i, clip: 6, first: 0, offset: 0 });
        }
        r.c.on_message(FileMsg::ClipFetch { id: ID + 9, clip: 6, first: 0, offset: 0 });
        let mut sent = 0;
        let mut busy = false;
        while !busy || sent < MAX_FETCHES as u64 * FILE_SEND_WINDOW {
            match r.next() {
                FileMsg::Chunk { data, .. } => sent += data.len() as u64,
                FileMsg::Cancel { id, reason, .. } => busy = (id, reason) == (ID + 9, status::BUSY),
                m => panic!("{m:?}"),
            }
        }
        assert!(r.msgs.recv_timeout(Duration::from_millis(100)).is_err(), "nothing beyond the window");
        // One is given up, one ends with the connection: both parts count.
        r.c.on_message(FileMsg::Cancel { id: ID, reason: status::CANCELLED, detail: String::new() });
        let parts = r.ended().iter().filter(|e| matches!(e, Event::Sent(t) if t.partial && t.bytes == FILE_SEND_WINDOW)).count();
        assert_eq!(parts, MAX_FETCHES);
    }

    #[test]
    fn the_other_side_is_told_when_the_rest_may_not_be_sent() {
        let d = Dir::new("kept");
        let r = Raw::new();
        r.c.announce(vec![d.file("a.bin", b"first")]);
        r.next();
        assert_eq!(r.list(1).0, status::OK);
        r.kept.store(true, Ordering::SeqCst);
        assert_eq!(r.refused(ID, 1, 0), (status::DECLINED, NOT_ALLOWED.to_string()));
    }

    #[test]
    fn a_locked_computer_starts_no_file() {
        let d = Dir::new("locked");
        let files = [d.file("a.bin", &contents(1, 2 * FILE_CHUNK_MAX)), d.file("b.txt", b"second")];
        let r = Raw::new();
        r.c.announce(files.to_vec());
        r.next();
        let refused = (status::DECLINED, LOCKED.to_string());
        let lock = |on| r.locked.store(on, Ordering::SeqCst);
        lock(true);
        assert_eq!(r.list(1), (refused.0, refused.1.clone(), 0));
        assert_eq!(r.refused(ID, 1, 0), refused);
        lock(false);
        assert_eq!(r.list(1), (status::OK, String::new(), 2), "open again: the same copy works");
        lock(true);
        assert_eq!(r.refused(ID, 1, 0), refused, "also what was listed before");
        lock(false);

        // Locked while the first file is on its way.
        r.c.on_message(FileMsg::ClipFetch { id: ID, clip: 1, first: 0, offset: 0 });
        for _ in 0..2 {
            assert!(matches!(r.next(), FileMsg::Chunk { index: 0, .. }));
        }
        lock(true);
        std::thread::sleep(LOCK_ASKED_EVERY);
        // Its last part waits for this: the window is full.
        r.c.on_message(FileMsg::Ack { id: ID, bytes: 2 * FILE_CHUNK_MAX as u64 });
        assert!(matches!(r.next(), FileMsg::End { index: 0, .. }), "it finishes");
        assert_eq!(r.next(), FileMsg::Cancel { id: ID, reason: refused.0, detail: refused.1 }, "the next one isn't started");
        lock(false);
        r.c.on_message(FileMsg::ClipFetch { id: ID + 1, clip: 1, first: 1, offset: 0 });
        assert!(matches!(r.next(), FileMsg::Chunk { index: 1, .. }));
        assert!(matches!(r.next(), FileMsg::End { index: 1, .. }));
        let sent = r.ended().into_iter().filter_map(|e| if let Event::Sent(t) = e { Some((t.names, t.partial)) } else { None }).collect::<Vec<_>>();
        assert_eq!(sent, [(vec!["a.bin".to_string()], false), (vec!["b.txt".to_string()], false)], "the record has what really left");
    }

    #[test]
    fn a_list_that_is_read_while_the_computer_locks_stays_there() {
        let d = Dir::new("locks");
        let ((tx, rx), asked) = (mpsc::channel(), std::sync::atomic::AtomicU32::new(0));
        let send: SendFn = Arc::new(move |m: &FileMsg, _| { let _ = tx.send(m.clone()); Ok(()) });
        // Open at the first question only.
        let c = Copied::start(End::Viewer, Limits::default(), send, move || asked.fetch_add(1, Ordering::SeqCst) > 0, |_| {}).unwrap();
        c.announce(vec![d.file("a.txt", b"first")]);
        let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(next(), FileMsg::Clip { .. }));
        c.on_message(FileMsg::ClipList { clip: 1 });
        assert_eq!(next(), FileMsg::ClipListing { clip: 1, status: status::DECLINED, detail: LOCKED.into(), total_bytes: 0, files: vec![] });
    }

    /// The viewer's side (§6.8): a computer that is controlled from here pastes.
    fn viewer(settled: bool) -> Raw {
        Raw::with(End::Host, settled, Rest::default())
    }

    const HOST_ID: u32 = crate::protocol::FILE_HOST_FETCH_ID_BIT | 1;

    #[test]
    fn the_controlled_computer_gets_only_what_is_on_the_clipboard() {
        let d = Dir::new("current");
        let f = d.file("a.txt", b"first");
        let r = viewer(true);
        for clip in [1, 2] {
            r.c.announce(vec![f.clone()]);
            assert_eq!(r.next(), FileMsg::Clip { clip, items: 1 });
        }
        assert_eq!(r.list(1).0, status::NOTHING, "something else was copied since");
        assert_eq!(r.list(2).0, status::OK);
        r.c.withdraw();
        assert_eq!(r.next(), FileMsg::Clip { clip: 3, items: 0 });
        assert_eq!(r.list(2).0, status::OK, "a paste that began can finish");
        assert_eq!(r.refused(ID, 2, 0).0, status::PROTOCOL, "an id of the other direction");
        r.c.on_message(FileMsg::ClipFetch { id: HOST_ID, clip: 2, first: 0, offset: 0 });
        assert!(matches!(r.next(), FileMsg::Chunk { .. }));
        assert!(matches!(r.next(), FileMsg::End { .. }));
        r.c.on_message(FileMsg::Done { id: HOST_ID, files: 1 });
        // Again and again, it is said once.
        for id in HOST_ID + 1..HOST_ID + 4 {
            r.c.on_message(FileMsg::ClipFetch { id, clip: 2, first: 0, offset: 0 });
            assert!(matches!(r.next(), FileMsg::Chunk { .. }));
            assert!(matches!(r.next(), FileMsg::End { .. }));
            r.c.on_message(FileMsg::Cancel { id, reason: status::CANCELLED, detail: String::new() });
        }
        // Sync goes off: nothing of all that any more.
        r.c.switch(false);
        assert_eq!(r.list(2).0, status::NOTHING);
        let got: Vec<Event> = r.ended().into_iter().filter(|e| !matches!(e, Event::Info(_) | Event::Sent(_))).collect();
        assert_eq!(got[..2], [Event::Started { files: 1, bytes: 5 }, Event::Pasted { files: 1, bytes: 5 }], "it is shown: {got:?}");
        assert!(!got[2..].iter().any(|e| matches!(e, Event::Failed(_) | Event::Started { .. })), "nobody here did anything: {got:?}");

        let r = viewer(false);
        r.c.announce(vec![f]);
        r.next();
        assert_eq!(r.list(1).0, status::NOTHING, "it isn't clear what is on the clipboard");
    }

    #[test]
    fn the_person_hears_of_everything_that_is_read_but_not_again_and_again() {
        let d = Dir::new("told");
        let r = viewer(true);
        r.c.announce((0..4).map(|i| d.file(&format!("{i}"), b"12345")).collect());
        r.next();
        assert_eq!(r.list(1).0, status::OK);
        for (n, first) in [3, 3, 2, 1, 0, 3, 0].into_iter().enumerate() {
            let id = HOST_ID + n as u32;
            // The first only asks for the end of its file. The rest of that one is no news then.
            r.fetch(id, 1, first, if n == 0 { 4 } else { 0 });
            for _ in first..4 {
                assert!(matches!(r.next(), FileMsg::Chunk { .. }));
                assert!(matches!(r.next(), FileMsg::End { .. }));
            }
            r.c.on_message(FileMsg::Cancel { id, reason: status::CANCELLED, detail: String::new() });
        }
        let got: Vec<Event> = r.ended().into_iter().filter(|e| matches!(e, Event::Started { .. })).collect();
        assert_eq!(got, [Event::Started { files: 1, bytes: 5 }, Event::Started { files: 4, bytes: 20 }], "the last file first, then more of them");
    }

    #[test]
    fn cancel_ends_a_paste_and_what_is_left_of_it() {
        let d = Dir::new("cancel");
        let files = [d.file("a.bin", &contents(1, 8 << 20)), d.file("b.txt", b"second")];
        let r = viewer(true);
        r.c.announce(files.to_vec());
        r.next();
        assert_eq!(r.list(1).0, status::OK);
        assert!(!r.c.cancel_all(), "nothing is on its way");
        assert_eq!(r.list(1).0, status::CANCELLED, "but it was listed");
        assert_eq!(r.refused(HOST_ID, 1, 1).0, status::CANCELLED);

        r.c.announce(files.to_vec());
        r.next();
        assert_eq!(r.list(2).0, status::OK, "copied again, it works again");
        r.c.on_message(FileMsg::ClipFetch { id: HOST_ID, clip: 2, first: 0, offset: 0 });
        assert!(matches!(r.next(), FileMsg::Chunk { .. }));
        let until = Instant::now() + Duration::from_secs(10);
        while r.c.progress().is_empty() {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        assert_eq!((r.c.progress()[0].files, r.c.progress()[0].total), (2, (8 << 20) + 6));
        assert!(r.c.cancel_all());
        let last = loop {
            match r.next() {
                FileMsg::Chunk { .. } => {}
                m => break m,
            }
        };
        assert!(matches!(last, FileMsg::Cancel { id: HOST_ID, reason: status::CANCELLED, .. }), "{last:?}");
        assert_eq!(r.refused(HOST_ID + 1, 2, 1).0, status::CANCELLED);
        assert!(r.c.progress().is_empty());
    }

    #[test]
    fn what_another_computer_pastes_from_its_viewer_arrives_whole() {
        let d = Dir::new("whole");
        let files = [d.file("a.bin", &contents(1, 2 * FILE_CHUNK_MAX)), d.file("b.txt", b"second")];
        let r = viewer(true);
        r.c.announce(files.to_vec());
        r.next();
        r.locked.store(true, Ordering::SeqCst);
        assert_eq!(r.list(1).0, status::DECLINED);
        r.locked.store(false, Ordering::SeqCst);
        r.list(1);
        r.c.on_message(FileMsg::ClipFetch { id: HOST_ID, clip: 1, first: 0, offset: 0 });
        assert!(matches!(r.next(), FileMsg::Chunk { index: 0, .. }));
        r.locked.store(true, Ordering::SeqCst);
        std::thread::sleep(LOCK_ASKED_EVERY);
        // Both chunks: the next file's bytes must fit into the window.
        r.c.on_message(FileMsg::Ack { id: HOST_ID, bytes: 2 * FILE_CHUNK_MAX as u64 });
        let ends = std::iter::from_fn(|| Some(r.next())).filter(|m| !matches!(m, FileMsg::Chunk { .. })).take(2).collect::<Vec<_>>();
        assert!(matches!(ends[..], [FileMsg::End { index: 0, .. }, FileMsg::End { index: 1, .. }]), "{ends:?}");
        assert_eq!(r.refused(HOST_ID + 1, 1, 0).0, status::DECLINED, "but a new one isn't begun");
    }

    #[test]
    fn a_lost_connection_fails_the_paste_that_runs() {
        let d = Dir::new("lost");
        let f = d.file("a.bin", &contents(1, 4 << 20));
        let paste = Paste::new(crate::paste::End::Viewer, Limits::default(), true, |_| {});
        let (p, host) = (paste.clone(), Arc::new(OnceLock::<Copied>::new()));
        let h = host.clone();
        paste.connected(Arc::new(move |m: &FileMsg, _| { h.get().unwrap().on_message(m.clone()); Ok(()) }), None);
        paste.set_caps(FILE_CAPS_CLIP);
        let _ = host.set(Copied::start(End::Viewer, Limits::default(), Arc::new(move |m: &FileMsg, _| { p.on_message(m.clone()); Ok(()) }), || false, |_| {}).unwrap());
        host.get().unwrap().announce(vec![f]);
        let (gen, clip) = paste.current().unwrap();
        let l = paste.listing(gen, clip, &ThreadWaiter::new()).unwrap();
        let mut r = (0..l.items.len()).find_map(|i| paste.reader(&l, i)).unwrap();
        assert_eq!(r.read(&mut [0; 1000], &ThreadWaiter::new()), Ok(1000));
        host.get().unwrap().stop(Duration::from_secs(10));
        paste.disconnected();
        assert_eq!(r.read(&mut vec![0; 4 << 20], &ThreadWaiter::new()), Err(PasteError::Lost));
    }

    fn sha(data: &[u8]) -> [u8; 32] {
        use sha2::Digest;
        sha2::Sha256::digest(data).into()
    }

    #[test]
    fn a_paste_goes_on_in_the_middle_of_a_file() {
        let d = Dir::new("goes-on");
        let data = contents(1, 3 * FILE_CHUNK_MAX);
        let paths = vec![d.file("big", &data), d.file("small", b"small")];
        let r = Raw::new();
        let (clip, list) = r.read(paths.clone());
        r.fetch(ID, clip, 0, 0);
        assert!(matches!(r.next(), FileMsg::Chunk { offset: 0, .. }));
        let rest = r.lost();
        assert!(r.events.try_iter().any(|e| matches!(e, Event::Sent(t) if t.partial)), "what went over is recorded");

        let r = Raw::with(End::Viewer, true, rest);
        assert_eq!(r.refused(ID, clip, 0).0, status::NOTHING, "not before it was asked for");
        assert_eq!(r.list(clip).0, status::NOTHING);
        for (clip, list) in [(clip, [1; 32]), (clip + 1, list)] {
            assert_eq!(r.asks(clip, list), status::NOTHING, "the same answer to everything that isn't kept");
        }
        assert_eq!(r.asks(clip, list), status::OK);
        let at = FILE_CHUNK_MAX as u64 + 7;
        r.fetch(ID + 1, clip, 0, at);
        assert_eq!(r.file(ID + 1, at, data.len()), (data[at as usize..].to_vec(), sha(&data)), "the hash is of the whole file");
        crate::files::tests::eventually("progress includes the resumed prefix and the acknowledged suffix", || {
            r.c.progress().first().is_some_and(|p| p.done == data.len() as u64 && p.total == p.done + 5)
        });
        r.file_after(ID + 1, b"small");
        r.c.on_message(FileMsg::Done { id: ID + 1, files: 2 });
        // Everything but the hash had arrived.
        r.fetch(ID + 2, clip, 0, data.len() as u64);
        assert_eq!(r.file(ID + 2, data.len() as u64, data.len()), (vec![], sha(&data)));
        r.c.on_message(FileMsg::Cancel { id: ID + 2, reason: status::CANCELLED, detail: String::new() });
        while let Ok(m) = r.msgs.recv_timeout(Duration::from_millis(50)) {
            assert!(matches!(m, FileMsg::Chunk { index: 1, .. } | FileMsg::End { index: 1, .. }), "{m:?}");
        }
        // The listed size counts.
        r.fetch(ID + 3, clip, 1, 6);
        assert!(matches!(r.next(), FileMsg::Cancel { reason: status::PROTOCOL, .. }));
        // No number means two things.
        assert!(r.read(paths).0 > clip);

        // Locked meanwhile: the list stays, and nothing of it is sent.
        let r = Raw::with(End::Viewer, true, r.lost());
        r.locked.store(true, Ordering::SeqCst);
        assert_eq!(r.asks(clip, list), status::OK);
        assert_eq!(r.refused(ID, clip, 0).0, status::DECLINED);
        r.locked.store(false, Ordering::SeqCst);
        r.fetch(ID + 1, clip, 1, 2);
        assert_eq!(r.file(ID + 1, 2, 5).0, b"all");
    }

    impl Raw {
        /// All of the next file.
        fn file_after(&self, id: u32, data: &[u8]) {
            assert!(matches!(self.next(), FileMsg::Chunk { id: i, offset: 0, data: d, .. } if i == id && d == data));
            assert!(matches!(self.next(), FileMsg::End { id: i, sha256, .. } if i == id && sha256 == sha(data)));
        }
    }

    #[test]
    fn no_file_is_put_together_from_two() {
        let d = Dir::new("two");
        let time = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let put = |name: &str, data: &[u8]| {
            let p = d.file(name, data);
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(time).unwrap();
            p
        };
        let r = Raw::new();
        let (clip, list) = r.read(vec![put("a", b"the first"), put("b", b"the first"), put("c", b"the first")]);
        // The same size and the same time, but another file.
        let new = put("new", b"not first");
        std::fs::rename(new, d.0.join("a")).unwrap();
        // The same file, written again.
        std::fs::write(d.0.join("b"), b"not first").unwrap();
        std::fs::write(d.0.join("c"), b"shorter").unwrap();
        let r = Raw::with(End::Viewer, true, r.lost());
        assert_eq!(r.asks(clip, list), status::OK);
        for (first, name) in ["a", "b", "c"].into_iter().enumerate() {
            let id = ID + first as u32;
            r.fetch(id, clip, first as u32, 4);
            assert_eq!(r.next(), FileMsg::Cancel { id, reason: status::SOURCE_CHANGED, detail: name.into() });
            crate::files::tests::eventually("the failed paste leaves the progress note", || r.c.progress().is_empty());
        }
        // Only which file it is gave the first one away: from its start it is sent.
        r.fetch(ID + 3, clip, 0, 0);
        assert_eq!(r.file(ID + 3, 0, 9).0, b"not first");
    }

    #[test]
    fn only_lists_that_would_still_be_good_are_kept() {
        let d = Dir::new("still-good");
        let some = |n: usize| (0..n).map(|i| d.file(&format!("{n}/{i}"), b"x")).collect::<Vec<_>>();
        let kept = |r: Rest| r.lists.iter().map(|w| w.clip.id).collect::<Vec<_>>();

        let r = Raw::new();
        r.c.announce(some(1));
        r.next();
        let rest = r.lost();
        assert_eq!((rest.last, rest.until().is_none()), (1, true), "nobody has read it");

        for end in [|c: &Copied| _ = c.cancel_all(), |c: &Copied| c.switch(false)] {
            // Before the loss, and after it on the next connection.
            let r = Raw::new();
            r.read(some(1));
            end(&r.c);
            assert!(kept(r.lost()).is_empty());
            let r = Raw::new();
            let (clip, list) = r.read(some(1));
            let r = Raw::with(End::Viewer, true, r.lost());
            end(&r.c);
            assert_eq!(r.asks(clip, list), status::NOTHING);
            assert!(kept(r.lost()).is_empty());
        }
        let r = Raw::new();
        let (clip, list) = r.read(some(1));
        let r = Raw::with(End::Viewer, true, r.lost());
        r.c.forget();
        assert_eq!(r.asks(clip, list), status::NOTHING);

        // As many as without a loss, and not too many files.
        let r = Raw::new();
        (0..5).for_each(|_| _ = r.read(some(1)));
        let rest = r.lost();
        assert_eq!(rest.lists.iter().map(|w| w.clip.id).collect::<Vec<_>>(), [2, 3, 4, 5]);
        let r = Raw::with(End::Viewer, true, rest);
        assert_eq!(r.read(some(1)).0, 6);
        r.read(some(4));
        assert_eq!(kept(r.lost()), [5, 6, 7], "6 files at most");

        // For a time.
        let r = Raw::new();
        let (clip, list) = r.read(some(1));
        let r = Raw::with(End::Viewer, true, r.lost_for(Duration::from_millis(30)));
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(r.asks(clip, list), status::NOTHING);
    }

    #[test]
    fn a_second_loss_gives_no_more_time() {
        let d = Dir::new("second-loss");
        let r = Raw::new();
        let (clip, list) = r.read(vec![d.file("a", b"a")]);
        let rest = r.lost_for(Duration::from_secs(5));
        let until = rest.until();
        let r = Raw::with(End::Viewer, true, rest);
        let rest = r.lost_for(Duration::from_secs(50));
        assert_eq!(rest.until(), until, "nobody asked for it");
        let r = Raw::with(End::Viewer, true, rest);
        assert_eq!(r.asks(clip, list), status::OK);
        assert!(r.lost_for(Duration::from_secs(50)).until() > until);
    }

    #[test]
    fn the_viewer_asks_whether_a_paste_goes_on() {
        let d = Dir::new("viewer-asks");
        let r = viewer(true);
        let (clip, list) = r.read(vec![d.file("a", b"hello")]);
        let (id, ask) = (crate::protocol::FILE_HOST_FETCH_ID_BIT | clip, |id| FileMsg::Resume { id, offer: list, index: 0, offset: 0 });
        let says = |r: &Raw, status| {
            let m = FileMsg::ResumeAt { id, status, detail: String::new(), index: 0, offset: 0 };
            assert!(r.c.wants(&m) && !r.c.wants(&ask(id)), "only a viewer asks");
            r.c.on_message(m);
        };
        let r = Raw::with(End::Host, true, r.lost());
        assert_eq!(r.next(), ask(id));
        assert_eq!(r.refused(HOST_ID, clip, 0).0, status::NOTHING, "not without an answer");
        says(&r, status::LATER);
        assert_eq!(r.next(), ask(id), "asked again");
        says(&r, status::OK);
        r.fetch(HOST_ID, clip, 0, 2);
        assert_eq!(r.file(HOST_ID, 2, 5), (b"llo".to_vec(), sha(b"hello")));

        // Refused, or cancelled here: it is over.
        let r = Raw::with(End::Host, true, r.lost());
        assert_eq!(r.next(), ask(id));
        says(&r, status::NOTHING);
        says(&r, status::OK);
        assert_eq!(r.refused(HOST_ID, clip, 0).0, status::NOTHING);
        assert!(r.lost().until().is_none());
    }

    #[test]
    fn what_waits_for_the_worker_has_a_limit() {
        let d = Dir::new("queue-limit");
        let hold = Arc::new((Mutex::new(true), std::sync::Condvar::new()));
        let ((tx, msgs), h) = (mpsc::channel(), hold.clone());
        let send = move |m: &FileMsg, _| {
            let _ = tx.send(m.clone());
            drop(h.1.wait_while(h.0.lock().unwrap(), |h| *h).unwrap());
            Ok(())
        };
        let c = Copied::start(End::Viewer, Limits::default(), Arc::new(send), || false, |_| {}).unwrap();
        c.on_message(FileMsg::ClipList { clip: 99 });
        let next = || msgs.recv_timeout(Duration::from_secs(10)).expect("a message");
        assert!(matches!(next(), FileMsg::ClipListing { clip: 99, status: status::NOTHING, .. }));
        // The line is slow, and the worker waits for it.
        let id = 0xC000_0001;
        for i in 0..2 * JOBS_MAX as u32 {
            c.on_message(FileMsg::Ack { id: id + i, bytes: 1 });
            c.on_message(FileMsg::ClipFetch { id: id + i, clip: 99, first: 0, offset: 0 });
        }
        let inbox = &c.0.inbox;
        assert_eq!((inbox.jobs.load(Ordering::Relaxed), inbox.acks.lock().unwrap().len()), (JOBS_MAX, ACKS_MAX));
        *hold.0.lock().unwrap() = false;
        hold.1.notify_all();
        for _ in 0..JOBS_MAX {
            assert!(matches!(next(), FileMsg::Cancel { reason: status::NOTHING, .. }));
        }
        while inbox.overflowed.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        // Then all is as before.
        c.announce(vec![d.file("a.txt", b"abc")]);
        assert!(matches!(next(), FileMsg::Clip { clip: 1, .. }));
        c.on_message(FileMsg::ClipList { clip: 1 });
        assert!(matches!(next(), FileMsg::ClipListing { clip: 1, status: status::OK, .. }));
        c.on_message(FileMsg::ClipFetch { id, clip: 1, first: 0, offset: 0 });
        assert!(matches!(next(), FileMsg::Chunk { .. }) && matches!(next(), FileMsg::End { .. }));
        c.stop(Duration::from_secs(10));
    }
}

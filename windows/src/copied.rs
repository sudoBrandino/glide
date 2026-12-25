//! Files copied on this computer, for the other one to paste (docs/PROTOCOL.md §6.7, §6.8): the sending
//! side of `crate::paste`, and what `FileClipHost.swift` is on the Mac. Copying only announces them.
//! The other side asks for the list, and then for contents, when something there pastes.
//!
//! Independent of `files::Service`: up to `MAX_FETCHES` fetches run at once, in turn. One thread
//! reads the files and sends; the acknowledgements bound what is on its way.

use crate::files::{collect, count_files, human_bytes, status, Limits, Outgoing, SendFn, SourceFile, Transferred, NOT_ALLOWED};
use crate::paste::End;
use crate::protocol::{FileMsg, FILE_CHUNK_MAX, FILE_SEND_WINDOW};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Fetches open at once, and copies remembered so that a running paste goes on (§6.7).
const MAX_FETCHES: usize = 4;
const CLIPS_KEPT: usize = 4;
const GONE: &str = "those files are no longer on the other computer's clipboard";
/// The answer to whoever asks for copied files while this computer is locked.
pub const LOCKED: &str = "The other computer is locked";
/// A paste of many small files doesn't ask before each one.
pub(crate) const LOCK_ASKED_EVERY: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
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
    Fetch { id: u32, clip: u32, first: u32 },
    Ack { id: u32, bytes: u64 },
    Done { id: u32, files: u32 },
    Cancel { id: u32, reason: u8 },
    /// Clipboard sync went off: every fetch ends and every clip is forgotten.
    Off,
    Stop,
}

struct Shared {
    /// The end that pastes: the other one.
    pasting: End,
    send: SendFn,
    jobs: mpsc::Sender<Job>,
    /// The number of the last clip, and whether clipboard sync is on.
    last_clip: Mutex<(u32, bool)>,
    /// Clips whose list is on its way out. Asking again gets no second copy: lists are long, and a
    /// peer that reads slowly could make them pile up here.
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
        let (jobs, rx) = mpsc::channel();
        let (alive, ended) = mpsc::channel();
        let listing = Arc::<Mutex<HashSet<u32>>>::default();
        let mut w = Worker {
            pasting,
            limits,
            send: send.clone(),
            locked: Box::new(locked),
            open_at: None,
            notify: Box::new(notify),
            listing: listing.clone(),
            clips: VecDeque::new(),
            fetches: vec![],
        };
        std::thread::Builder::new().name("glide-copied".into()).spawn(move || {
            let _alive = alive;
            w.run(&rx);
        })?;
        Ok(Copied(Arc::new(Shared { pasting, send, jobs, last_clip: Mutex::new((0, true)), listing, ended: Mutex::new(ended) })))
    }

    /// Is `m` for this module (rather than for `files::Service`)?
    pub fn wants(&self, m: &FileMsg) -> bool {
        match m {
            FileMsg::ClipList { .. } | FileMsg::ClipFetch { .. } => true,
            FileMsg::Ack { id, .. } | FileMsg::Done { id, .. } | FileMsg::Cancel { id, .. } => self.0.pasting.is_fetch(*id),
            _ => false,
        }
    }

    /// `paths` were copied. The message goes out on the calling thread, so it keeps its place among
    /// the clipboard messages sent from there.
    pub fn announce(&self, paths: Vec<PathBuf>) {
        let items = paths.len().try_into().unwrap_or(u32::MAX);
        let mut last = self.0.last_clip.lock().unwrap();
        if !last.1 {
            return;
        }
        last.0 = last.0.checked_add(1).unwrap_or(1);
        // Before the message: the answer to it must find the clip.
        self.job(Job::Copied(last.0, paths));
        let _ = (self.0.send)(&FileMsg::Clip { clip: last.0, items }, false);
    }

    /// Clipboard sync goes on or off (§5). Once this returns after an off, no announcement goes out.
    pub fn switch(&self, on: bool) {
        let mut last = self.0.last_clip.lock().unwrap();
        if std::mem::replace(&mut last.1, on) && !on {
            self.job(Job::Off);
        }
    }

    /// Something else is on the clipboard now. Running pastes go on.
    pub fn withdraw(&self) {
        let mut last = self.0.last_clip.lock().unwrap();
        if !last.1 {
            return;
        }
        last.0 = last.0.checked_add(1).unwrap_or(1);
        let _ = (self.0.send)(&FileMsg::Clip { clip: last.0, items: 0 }, false);
    }

    /// A message from the other side (receive thread; returns quickly).
    pub fn on_message(&self, m: FileMsg) {
        self.job(match m {
            FileMsg::ClipList { clip } => {
                if !self.0.listing.lock().unwrap().insert(clip) {
                    return;
                }
                Job::List(clip)
            }
            FileMsg::ClipFetch { id, clip, first } => Job::Fetch { id, clip, first },
            FileMsg::Ack { id, bytes } => Job::Ack { id, bytes },
            FileMsg::Done { id, files } => Job::Done { id, files },
            FileMsg::Cancel { id, reason, .. } => Job::Cancel { id, reason },
            _ => return,
        });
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
}

#[derive(Clone)]
struct List {
    files: Arc<Vec<SourceFile>>,
    total: u64,
    /// What was left out.
    note: String,
}

struct Fetch {
    out: Outgoing,
    acked: u64,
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
    /// When this computer was last seen not to be locked.
    open_at: Option<Instant>,
    notify: Box<dyn Fn(Event) + Send>,
    listing: Arc<Mutex<HashSet<u32>>>,
    clips: VecDeque<Clip>,
    fetches: Vec<Fetch>,
}

impl Worker {
    fn run(&mut self, rx: &mpsc::Receiver<Job>) {
        loop {
            let job = if self.fetches.iter().any(Fetch::ready) {
                match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {
                        self.pump();
                        continue;
                    }
                    j => j.ok(),
                }
            } else {
                rx.recv().ok()
            };
            match job {
                None | Some(Job::Stop) => break,
                Some(j) => self.handle(j),
            }
        }
        for f in std::mem::take(&mut self.fetches) {
            self.end(f, 0);
        }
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
        match j {
            Job::Copied(id, paths) => {
                self.clips.push_back(Clip { id, paths, files: None });
                if self.clips.len() > CLIPS_KEPT {
                    self.clips.pop_front();
                }
            }
            Job::List(clip) => {
                self.list(clip);
                self.listing.lock().unwrap().remove(&clip);
            }
            Job::Fetch { id, clip, first } => self.fetch(id, clip, first as usize),
            Job::Ack { id, bytes } => {
                if let Some(f) = self.fetches.iter_mut().find(|f| f.out.id == id) {
                    f.acked = f.acked.max(bytes.min(f.out.sent));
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
            Job::Off => {
                self.clips.clear();
                for f in std::mem::take(&mut self.fetches) {
                    self.refuse(f.out.id, status::CANCELLED, "clipboard sync was turned off");
                    self.end(f, 0);
                }
            }
            Job::Stop => {}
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

    fn list(&mut self, clip: u32) {
        // Asked again afterwards: a large folder takes a while to read, and its names stay here too.
        let list = (!self.is_locked()).then(|| self.files_of(clip)).filter(|_| !self.is_locked());
        let Some(list) = list else {
            self.not_sent();
            return self.say(&FileMsg::ClipListing { clip, status: status::DECLINED, detail: LOCKED.into(), total_bytes: 0, files: vec![] });
        };
        let m = match list {
            Ok(l) => {
                // For the log: the note itself names files.
                let note = if l.note.is_empty() { "" } else { " (some left out)" };
                (self.notify)(Event::Info(format!("the other side asked for the copied files: {}, {}{note}", count_files(l.files.len() as u32), human_bytes(l.total))));
                FileMsg::ClipListing { clip, status: status::OK, detail: l.note, total_bytes: l.total, files: l.files.iter().map(|f| f.entry.clone()).collect() }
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
        let got = collect(&c.paths, &self.limits)?;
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

    fn fetch(&mut self, id: u32, clip: u32, first: usize) {
        if !self.pasting.is_fetch(id) || self.fetches.iter().any(|f| f.out.id == id) {
            return self.refuse(id, status::PROTOCOL, "bad fetch id");
        }
        if self.is_locked() {
            self.not_sent();
            return self.refuse(id, status::DECLINED, LOCKED);
        }
        let list = self.clips.iter().find(|c| c.id == clip).and_then(|c| c.files.as_ref());
        let Some(l) = list.filter(|l| first < l.files.len()) else { return self.refuse(id, status::NOTHING, GONE) };
        if self.fetches.len() >= MAX_FETCHES {
            return self.refuse(id, status::BUSY, "too many pastes at once");
        }
        self.fetches.push(Fetch { out: Outgoing::fetch(id, l.files.clone(), first), acked: 0, all_sent: false });
    }

    /// Sends one message of every fetch that may.
    fn pump(&mut self) {
        for mut f in std::mem::take(&mut self.fetches) {
            if f.ready() {
                // A file on its way may finish. The next one isn't started on a locked computer.
                if f.out.between_files() && self.open_at.is_none_or(|t| t.elapsed() >= LOCK_ASKED_EVERY) && self.is_locked() {
                    self.not_sent();
                    self.refuse(f.out.id, status::DECLINED, LOCKED);
                    self.end(f, 0);
                    continue;
                }
                match f.out.next_msg() {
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
    use crate::protocol::{FILE_CAPS_CLIP, FILE_FETCH_ID_BITS};
    use std::sync::atomic::{AtomicBool, Ordering};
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
            let ((tx, msgs), (etx, events)) = (mpsc::channel(), mpsc::channel());
            let locked = Arc::new(AtomicBool::new(false));
            let kept = Arc::new(AtomicBool::new(false));
            let (l, k) = (locked.clone(), kept.clone());
            let send: SendFn = Arc::new(move |m: &FileMsg, bulk| match bulk && k.load(Ordering::SeqCst) {
                true => Err(std::io::ErrorKind::PermissionDenied.into()),
                false => tx.send(m.clone()).map_err(|_| std::io::ErrorKind::BrokenPipe.into()),
            });
            let c = Copied::start(End::Viewer, Limits { max_total_bytes: 10 << 20, max_files: 100 }, send, move || l.load(Ordering::SeqCst), move |e| drop(etx.send(e))).unwrap();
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
            self.c.on_message(FileMsg::ClipFetch { id, clip, first });
            match self.next() {
                FileMsg::Cancel { id: i, reason, detail } if i == id => (reason, detail),
                m => panic!("{m:?}"),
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
            r.c.on_message(FileMsg::ClipFetch { id: ID + i, clip: 6, first: 0 });
        }
        r.c.on_message(FileMsg::ClipFetch { id: ID + 9, clip: 6, first: 0 });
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
        assert!(r.ended().iter().all(|e| !matches!(e, Event::Sent(_))));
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
        r.c.on_message(FileMsg::ClipFetch { id: ID, clip: 1, first: 0 });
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
        r.c.on_message(FileMsg::ClipFetch { id: ID + 1, clip: 1, first: 1 });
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
}

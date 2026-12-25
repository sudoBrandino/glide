//! Files copied on the other computer, as files of this one (docs/PROTOCOL.md §6.7 and §6.8).
//!
//! On Wayland a program that copies files offers their paths, so files that aren't here yet need paths too.
//! This is a small read-only file system for them, served by this process (FUSE, linux/fuse.h). A file
//! manager copies from it as from any folder, and `paste::Reader` fetches the contents while it reads.
//!
//! - Only this user's programs get in: the kernel refuses everybody else, root too, without `allow_other`.
//! - The names are there once somebody asked for the list (`Promised::place`), the contents never before
//!   somebody reads the file.
//! - What can't be read whole is a read error, never a shorter file (`paste`).
//! - One thread answers everything but reads, which wait for the network on a thread per open file. So a
//!   slow connection never holds up a program that only looks at the folder.
//! - If this process dies, the kernel fails every access at once. The next start removes what is left.

use crate::paste::{Listing, Paste, PasteError, Reader, Waiter, Waker};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// Clips whose files stay: a paste of an older one may still run (as `paste` keeps them).
const CLIPS_KEPT: usize = 4;
/// Files open at once. A file manager reads a few at a time.
const MAX_OPEN: usize = 64;
/// The longest read (the kernel's default without FUSE_MAX_PAGES).
const READ_MAX: u32 = 128 << 10;
/// A program that a signal reached is let go after this long. It may be about to end, and the kernel
/// makes it wait for the answer. Many signals mean nothing, so an answer that is on its way comes first.
const LET_GO: Duration = Duration::from_secs(1);
/// How long the mount helper may take.
const MOUNT_LIMIT: Duration = Duration::from_secs(10);
/// The kernel may keep names and sizes this long. They never change.
const VALID_SECS: u64 = 10;
const ROOT: u64 = 1;

// ------------------------------------------------------------------ the tree

struct Node {
    parent: u64,
    name: Vec<u8>,
    mtime_ms: i64,
    kind: Kind,
}

enum Kind {
    /// In order, and by name.
    Dir(Vec<u64>, HashMap<Vec<u8>, u64>),
    File { listing: Arc<Listing>, item: usize, size: u64 },
}

/// The root holds one numbered folder per clip, which holds what was copied. No number of a file is ever
/// used again.
struct Tree {
    nodes: HashMap<u64, Node>,
    last: u64,
    clips: VecDeque<(Arc<Listing>, u64)>,
    count: u64,
}

impl Tree {
    fn new() -> Tree {
        let root = Node { parent: ROOT, name: Vec::new(), mtime_ms: 0, kind: Kind::Dir(Vec::new(), HashMap::new()) };
        Tree { nodes: HashMap::from([(ROOT, root)]), last: ROOT, clips: VecDeque::new(), count: 0 }
    }

    fn add(&mut self, parent: u64, name: &[u8], mtime_ms: i64, kind: Kind) -> u64 {
        self.last += 1;
        let Some(Kind::Dir(order, by_name)) = self.nodes.get_mut(&parent).map(|n| &mut n.kind) else { unreachable!("a folder comes before its files") };
        order.push(self.last);
        by_name.insert(name.to_vec(), self.last);
        self.nodes.insert(self.last, Node { parent, name: name.to_vec(), mtime_ms, kind });
        self.last
    }

    fn child(&self, dir: u64, name: &[u8]) -> Option<u64> {
        match &self.nodes.get(&dir)?.kind {
            Kind::Dir(_, by_name) => by_name.get(name).copied(),
            Kind::File { .. } => None,
        }
    }

    fn children(&self, dir: u64) -> &[u64] {
        match self.nodes.get(&dir).map(|n| &n.kind) {
            Some(Kind::Dir(order, _)) => order,
            _ => &[],
        }
    }

    /// The folder of that clip, which is made if it isn't there.
    fn place(&mut self, listing: &Arc<Listing>) -> u64 {
        if let Some((_, dir)) = self.clips.iter().find(|(l, _)| Arc::ptr_eq(l, listing)) {
            return *dir;
        }
        self.count += 1;
        let top = self.add(ROOT, self.count.to_string().as_bytes(), 0, Kind::Dir(Vec::new(), HashMap::new()));
        for (i, item) in listing.items.iter().enumerate() {
            // Every folder comes before what is in it (`Listing`).
            let mut parts: Vec<&[u8]> = item.name.split('\\').map(str::as_bytes).collect();
            let name = parts.pop().unwrap_or_default();
            let parent = parts.iter().try_fold(top, |d, p| self.child(d, p)).unwrap_or(top);
            let kind = match item.file {
                Some(_) => Kind::File { listing: listing.clone(), item: i, size: item.size },
                None => Kind::Dir(Vec::new(), HashMap::new()),
            };
            self.add(parent, name, item.mtime_ms, kind);
        }
        self.clips.push_back((listing.clone(), top));
        while self.clips.len() > CLIPS_KEPT {
            let (_, old) = self.clips.pop_front().expect("more than none");
            self.remove(old);
        }
        top
    }

    fn remove(&mut self, id: u64) {
        let Some(n) = self.nodes.remove(&id) else { return };
        if let Some(Kind::Dir(order, by_name)) = self.nodes.get_mut(&n.parent).map(|p| &mut p.kind) {
            order.retain(|c| *c != id);
            by_name.remove(&n.name);
        }
        let mut gone = vec![n.kind];
        while let Some(k) = gone.pop() {
            if let Kind::Dir(order, _) = k {
                gone.extend(order.iter().filter_map(|c| self.nodes.remove(c)).map(|n| n.kind));
            }
        }
    }
}

// ------------------------------------------------------------------ what the kernel sends and gets

/// The part of linux/fuse.h that a read-only file system needs. Numbers are in this computer's byte order.
mod op {
    pub const LOOKUP: u32 = 1;
    pub const FORGET: u32 = 2;
    pub const GETATTR: u32 = 3;
    pub const OPEN: u32 = 14;
    pub const READ: u32 = 15;
    pub const STATFS: u32 = 17;
    pub const RELEASE: u32 = 18;
    pub const INIT: u32 = 26;
    pub const OPENDIR: u32 = 27;
    pub const READDIR: u32 = 28;
    pub const RELEASEDIR: u32 = 29;
    pub const INTERRUPT: u32 = 36;
    pub const DESTROY: u32 = 38;
    pub const BATCH_FORGET: u32 = 42;
}

const MAJOR: u32 = 7;
/// The version whose answers are written here. The kernel takes the lower one of both.
const MINOR: u32 = 31;
/// The oldest one whose answers look the same (Linux 3.15).
const MINOR_LEAST: u32 = 23;
const IN_HEADER: usize = 40;
/// Bigger than any request here: the longest carries a name.
const REQUEST_MAX: usize = 64 << 10;
/// Reads come as the program makes them, in order, and nothing of the file stays in memory.
const DIRECT_IO: u32 = 1;

struct Request<'a> {
    op: u32,
    unique: u64,
    node: u64,
    body: &'a [u8],
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

impl Request<'_> {
    fn parse(b: &[u8]) -> Option<Request<'_>> {
        let len = u32_at(b, 0)? as usize;
        Some(Request { op: u32_at(b, 4)?, unique: u64_at(b, 8)?, node: u64_at(b, 16)?, body: b.get(IN_HEADER..len)? })
    }
}

#[derive(Default)]
struct Answer(Vec<u8>);

impl Answer {
    fn u64(mut self, v: u64) -> Self {
        self.0.extend(v.to_ne_bytes());
        self
    }
    fn u32(mut self, v: u32) -> Self {
        self.0.extend(v.to_ne_bytes());
        self
    }
    fn u16(mut self, v: u16) -> Self {
        self.0.extend(v.to_ne_bytes());
        self
    }

    /// `fuse_attr`
    fn attr(self, id: u64, n: &Node) -> Self {
        let (mode, size, links) = match &n.kind {
            // As if it could be written, because programs give the copy the same mode.
            Kind::Dir(..) => (libc::S_IFDIR | 0o755, 0, 2),
            Kind::File { size, .. } => (libc::S_IFREG | 0o644, *size, 1),
        };
        let ms = n.mtime_ms.max(0) as u64;
        let (secs, nanos) = (ms / 1000, (ms % 1000) as u32 * 1_000_000);
        // SAFETY: both only return a number.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let a = self.u64(id).u64(size).u64(size.div_ceil(512)).u64(secs).u64(secs).u64(secs);
        a.u32(nanos).u32(nanos).u32(nanos).u32(mode).u32(links).u32(uid).u32(gid).u32(0).u32(4096).u32(0)
    }
}

type Reply = Result<Answer, i32>;

/// What is written to the kernel.
struct Kernel {
    dev: OwnedFd,
    /// Reads that somebody waits for. Whoever takes one out answers it, once.
    waiting: Mutex<HashMap<u64, Arc<Waiting>>>,
}

impl Kernel {
    fn send(&self, unique: u64, r: Reply) {
        let (error, body) = match r {
            Ok(a) => (0, a.0),
            Err(e) => (-e, Vec::new()),
        };
        let mut m = Vec::with_capacity(16 + body.len());
        m.extend((16 + body.len() as u32).to_ne_bytes());
        m.extend(i32::to_ne_bytes(error));
        m.extend(unique.to_ne_bytes());
        m.extend(body);
        // SAFETY: `m` is valid for its length. An error means that nobody waits for it any more.
        unsafe { libc::write(self.dev.as_raw_fd(), m.as_ptr().cast(), m.len()) };
    }

    fn answer(&self, unique: u64, r: Reply) {
        if self.waiting.lock().unwrap().remove(&unique).is_some() {
            self.send(unique, r);
        }
    }
}

// ------------------------------------------------------------------ reading

/// A read that waits for the network. It can be given up.
#[derive(Default)]
struct Waiting {
    woken: Mutex<bool>,
    changed: Condvar,
    given_up: AtomicBool,
}

impl Waiting {
    fn wake(&self) {
        *self.woken.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn give_up(&self) {
        self.given_up.store(true, Ordering::SeqCst);
        self.wake();
    }
}

struct ReadWaiter(Arc<Waiting>);

impl Waiter for ReadWaiter {
    fn waker(&self) -> Waker {
        let w = self.0.clone();
        Arc::new(move || w.wake())
    }
    fn wait(&self, timeout: Duration) {
        let g = self.0.woken.lock().unwrap();
        *self.0.changed.wait_timeout_while(g, timeout, |set| !*set).unwrap().0 = false;
    }
    fn given_up(&self) -> bool {
        self.0.given_up.load(Ordering::SeqCst)
    }
}

struct Job {
    unique: u64,
    offset: u64,
    size: usize,
    waiting: Arc<Waiting>,
}

/// One open file.
struct Open {
    reader: Reader,
    /// What was read last, from there. Programs look at the start of a file and then begin again, and a read
    /// that nobody waited for any more comes again too.
    last: (u64, Vec<u8>),
}

impl Open {
    fn read(&mut self, offset: u64, size: usize, w: &dyn Waiter) -> Result<Vec<u8>, PasteError> {
        let mut out = Vec::new();
        let (from, data) = &self.last;
        if let Some(rest) = offset.checked_sub(*from).and_then(|skip| data.get(usize::try_from(skip).ok()?..)) {
            out.extend(&rest[..rest.len().min(size)]);
        }
        // On from the end of `last`, or from further on: what lies between is fetched and dropped.
        let at = offset + out.len() as u64;
        if out.len() < size && self.reader.position() > at {
            // Read before, or taken by a read that failed: never pass that off as the end of the file.
            self.reader.rewind();
        }
        let mut buf = vec![0; READ_MAX as usize];
        while out.len() < size && self.reader.position() < at {
            let skip = (at - self.reader.position()).min(buf.len() as u64) as usize;
            if self.reader.read(&mut buf[..skip], w)? == 0 {
                break; // past the end
            }
        }
        if out.len() < size && self.reader.position() == at {
            let n = self.reader.read(&mut buf[..size - out.len()], w)?;
            out.extend(&buf[..n]);
        } else if out.len() < size && at < self.reader.size() {
            return Err(PasteError::Lost);
        }
        self.last = (offset, out.clone());
        Ok(out)
    }
}

fn errno(e: &PasteError) -> i32 {
    match e {
        PasteError::Lost => libc::ENOTCONN,
        PasteError::Cancelled => libc::ECANCELED,
        PasteError::TimedOut => libc::ETIMEDOUT,
        PasteError::Verify | PasteError::Failed(..) => libc::EIO,
    }
}

/// The reads of one open file, in order.
fn read_file(kernel: &Kernel, mut open: Open, jobs: mpsc::Receiver<Job>) {
    for j in jobs {
        let r = open.read(j.offset, j.size, &ReadWaiter(j.waiting));
        kernel.answer(j.unique, r.map(Answer).map_err(|e| errno(&e)));
    }
}

// ------------------------------------------------------------------ serving

/// An open file, as the kernel's requests name it.
struct Opened {
    jobs: mpsc::Sender<Job>,
    /// Its reads that aren't over yet, also those that were answered because a signal came.
    reads: Vec<Weak<Waiting>>,
}

impl Drop for Opened {
    /// Closed: nobody wants the rest. Else a killed program would keep a place among the fetches until the
    /// other computer is given up.
    fn drop(&mut self) {
        for w in self.reads.iter().filter_map(Weak::upgrade) {
            w.give_up();
        }
    }
}

struct Server {
    paste: Paste,
    tree: Arc<Mutex<Tree>>,
    kernel: Arc<Kernel>,
    open: HashMap<u64, Opened>,
    last_open: u64,
    /// Reads that a signal should end, and since when.
    interrupted: Vec<(u64, Instant)>,
}

impl Server {
    /// Until the file system is gone or `stop` is closed.
    fn run(mut self, stop: UnixStream) {
        let mut buf = vec![0; REQUEST_MAX];
        loop {
            let pollfd = |fd: i32| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let mut fds = [pollfd(self.kernel.dev.as_raw_fd()), pollfd(stop.as_raw_fd())];
            let timeout = if self.interrupted.is_empty() { -1 } else { 100 };
            // SAFETY: a valid array of that length.
            unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
            if fds[1].revents != 0 {
                break;
            }
            self.let_go();
            // SAFETY: `buf` is valid for its length.
            let n = unsafe { libc::read(self.kernel.dev.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                let Some(r) = Request::parse(&buf[..n as usize]) else { continue };
                if let Some(a) = self.answer(&r) {
                    self.kernel.send(r.unique, a);
                }
            } else if n == 0 || !matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN | libc::EINTR | libc::ENOENT)) {
                break; // unmounted
            }
        }
        for w in self.kernel.waiting.lock().unwrap().values() {
            w.give_up();
        }
    }

    fn let_go(&mut self) {
        let k = &self.kernel;
        self.interrupted.retain(|(unique, since)| {
            if since.elapsed() < LET_GO {
                return true;
            }
            let waiting = k.waiting.lock().unwrap().remove(unique);
            if waiting.is_some() {
                k.send(*unique, Err(libc::EINTR));
            }
            false
        });
    }

    /// None: it isn't to be answered, or later.
    fn answer(&mut self, r: &Request) -> Option<Reply> {
        Some(match r.op {
            op::FORGET | op::BATCH_FORGET | op::DESTROY => return None,
            op::INTERRUPT => {
                let which = u64_at(r.body, 0)?;
                if self.kernel.waiting.lock().unwrap().contains_key(&which) {
                    self.interrupted.push((which, Instant::now()));
                }
                return None;
            }
            op::INIT => self.init(r.body),
            op::LOOKUP => {
                let name = r.body.split(|b| *b == 0).next().unwrap_or_default();
                let t = self.tree.lock().unwrap();
                let found = t.child(r.node, name).and_then(|id| Some((id, t.nodes.get(&id)?)));
                found.map(|(id, n)| Answer::default().u64(id).u64(0).u64(VALID_SECS).u64(VALID_SECS).u32(0).u32(0).attr(id, n)).ok_or(libc::ENOENT)
            }
            op::GETATTR => {
                let t = self.tree.lock().unwrap();
                t.nodes.get(&r.node).map(|n| Answer::default().u64(VALID_SECS).u32(0).u32(0).attr(r.node, n)).ok_or(libc::ENOENT)
            }
            op::OPENDIR => Ok(Answer::default().u64(0).u32(0).u32(0)),
            op::READDIR => self.list(r),
            op::OPEN => self.open(r),
            op::READ => return self.read(r).err().map(Err),
            op::RELEASE => {
                // Its reads are given up, and then its thread ends.
                self.open.remove(&u64_at(r.body, 0)?);
                Ok(Answer::default())
            }
            op::RELEASEDIR => Ok(Answer::default()),
            // `fuse_kstatfs`: no space, and names as long as elsewhere.
            op::STATFS => Ok(Answer(vec![0; 40]).u32(4096).u32(255).u32(4096).u32(0).u64(0).u64(0).u64(0)),
            // Nothing else is there. What would write never comes here: the mount is read-only.
            _ => Err(libc::ENOSYS),
        })
    }

    /// `fuse_init_in` → `fuse_init_out`. No feature is turned on: reads come one after the other then.
    fn init(&self, b: &[u8]) -> Reply {
        let v = |at| u32_at(b, at).ok_or(libc::EPROTO);
        let (major, minor, ahead) = (v(0)?, v(4)?, v(8)?);
        if major != MAJOR || minor < MINOR_LEAST {
            return Err(libc::EPROTO);
        }
        let a = Answer::default().u32(MAJOR).u32(MINOR).u32(ahead.min(READ_MAX)).u32(0).u16(0).u16(0).u32(4096).u32(1);
        Ok(Answer([a.0, vec![0; 36]].concat()))
    }

    /// `fuse_dirent`s from the offset on: the folder itself, the one above, and what is in it.
    fn list(&self, r: &Request) -> Reply {
        let offset = u64_at(r.body, 8).ok_or(libc::EINVAL)?;
        let size = u32_at(r.body, 16).ok_or(libc::EINVAL)? as usize;
        let t = self.tree.lock().unwrap();
        let dir = t.nodes.get(&r.node).ok_or(libc::ENOENT)?;
        let above = [(r.node, &b"."[..]), (dir.parent, b"..")];
        let all = above.into_iter().chain(t.children(r.node).iter().filter_map(|c| Some((*c, &t.nodes.get(c)?.name[..]))));
        let mut a = Answer::default();
        for (i, (id, name)) in all.enumerate().skip(offset as usize) {
            let len = (24 + name.len()).next_multiple_of(8);
            if a.0.len() + len > size {
                break;
            }
            let is_dir = t.nodes.get(&id).is_some_and(|n| matches!(n.kind, Kind::Dir(..)));
            let kind = if is_dir { libc::DT_DIR } else { libc::DT_REG };
            let end = a.0.len() + len;
            a = a.u64(id).u64(i as u64 + 1).u32(name.len() as u32).u32(kind.into());
            a.0.extend(name);
            a.0.resize(end, 0);
        }
        Ok(a)
    }

    fn open(&mut self, r: &Request) -> Reply {
        let reader = {
            let t = self.tree.lock().unwrap();
            match &t.nodes.get(&r.node).ok_or(libc::ENOENT)?.kind {
                Kind::Dir(..) => return Err(libc::EISDIR),
                Kind::File { listing, item, .. } => self.paste.reader(listing, *item).ok_or(libc::EIO)?,
            }
        };
        if self.open.len() >= MAX_OPEN {
            return Err(libc::EMFILE);
        }
        let (tx, jobs) = mpsc::channel();
        let (kernel, open) = (self.kernel.clone(), Open { reader, last: (0, Vec::new()) });
        std::thread::Builder::new().name("glide-paste-read".into()).spawn(move || read_file(&kernel, open, jobs)).map_err(|_| libc::EAGAIN)?;
        self.last_open += 1;
        self.open.insert(self.last_open, Opened { jobs: tx, reads: Vec::new() });
        Ok(Answer::default().u64(self.last_open).u32(DIRECT_IO).u32(0))
    }

    /// `fuse_read_in`. The file's thread answers.
    fn read(&mut self, r: &Request) -> Result<(), i32> {
        let v = |at| u64_at(r.body, at).ok_or(libc::EINVAL);
        let (file, offset, size) = (v(0)?, v(8)?, u32_at(r.body, 16).ok_or(libc::EINVAL)?.min(READ_MAX) as usize);
        let open = self.open.get_mut(&file).ok_or(libc::EBADF)?;
        let waiting = Arc::<Waiting>::default();
        open.reads.retain(|w| w.strong_count() > 0);
        open.reads.push(Arc::downgrade(&waiting));
        self.kernel.waiting.lock().unwrap().insert(r.unique, waiting.clone());
        if open.jobs.send(Job { unique: r.unique, offset, size, waiting }).is_err() {
            self.kernel.waiting.lock().unwrap().remove(&r.unique);
            return Err(libc::EIO);
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ mounting

/// The mounted file system. Dropped, it is gone, and a program that still reads from it gets an error.
pub struct Promised {
    dir: PathBuf,
    /// Locked for as long as `dir` is in use, by a lock that ends with this process.
    lock: Option<File>,
    tree: Arc<Mutex<Tree>>,
    /// Closed, it ends the serving thread.
    stop: Option<UnixStream>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Promised {
    /// `base`: a folder of this user only, such as `$XDG_RUNTIME_DIR/glide`.
    pub fn mount(base: &Path, paste: Paste) -> Result<Promised, String> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        remove_left(base);
        let dir = base.join(format!("{DIR}{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::SeqCst)));
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        // The lock comes first, so that `remove_left` never sees a folder in use without it.
        let lock = b.create(base).and_then(|()| File::create(lock_of(&dir))).and_then(|l| Ok(l.try_lock().map(|()| l)?));
        let lock = lock.and_then(|l| b.create(&dir).map(|()| l)).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut p = Promised { dir, lock: Some(lock), tree: Arc::new(Mutex::new(Tree::new())), stop: None, thread: None };
        // (An error ends `p`, which takes the folder away again.)
        let (tree, stop, thread) = mount(&p.dir).and_then(|dev| serve(dev, paste))?;
        (p.tree, p.stop, p.thread) = (tree, Some(stop), Some(thread));
        Ok(p)
    }

    /// Where the files of this clip are now: what was copied, without what is in the folders.
    pub fn place(&self, listing: &Arc<Listing>) -> Vec<PathBuf> {
        let mut t = self.tree.lock().unwrap();
        let top = t.place(listing);
        let name = |id: u64| t.nodes.get(&id).map(|n| OsString::from_vec(n.name.clone())).unwrap_or_default();
        let dir = self.dir.join(name(top));
        t.children(top).iter().map(|c| dir.join(name(*c))).collect()
    }
}

impl Drop for Promised {
    fn drop(&mut self) {
        // First, so that the helper finds nothing that somebody uses. Then the kernel's end closes with the thread.
        unmount(&self.dir);
        self.stop = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.lock = None;
        let _ = std::fs::remove_file(lock_of(&self.dir));
    }
}

type Served = (Arc<Mutex<Tree>>, UnixStream, std::thread::JoinHandle<()>);

fn serve(dev: OwnedFd, paste: Paste) -> Result<Served, String> {
    let (stop, stopped) = UnixStream::pair().map_err(|e| format!("socket: {e}"))?;
    let tree = Arc::new(Mutex::new(Tree::new()));
    let kernel = Arc::new(Kernel { dev, waiting: Mutex::default() });
    let server = Server { paste, tree: tree.clone(), kernel, open: HashMap::new(), last_open: 0, interrupted: Vec::new() };
    let thread = std::thread::Builder::new().name("glide-paste-files".into()).spawn(move || server.run(stopped)).map_err(|e| format!("thread: {e}"))?;
    Ok((tree, stop, thread))
}

/// Before the process number in the folder's name.
const DIR: &str = "files-";
const LOCK: &str = ".lock";

fn lock_of(dir: &Path) -> PathBuf {
    let mut l = dir.as_os_str().to_owned();
    l.push(LOCK);
    l.into()
}

/// Removes what a Glide that is gone left mounted. It goes by the lock files: the process number may be
/// somebody else's by now, or this one's.
fn remove_left(base: &Path) {
    let Ok(all) = std::fs::read_dir(base) else { return };
    for e in all.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())) {
        let name = e.file_name();
        let Some(dir) = name.to_str().filter(|n| n.starts_with(DIR)).and_then(|n| n.strip_suffix(LOCK)) else { continue };
        let Ok(lock) = File::open(e.path()) else { continue };
        if lock.try_lock().is_err() {
            continue;
        }
        if !unmount(&base.join(dir)) {
            return; // the helper hangs, and would for the next one too
        }
        let _ = std::fs::remove_file(e.path());
    }
}

/// Mounting takes a helper with more rights (fuse3's `fusermount3`), which looks after what a user may do.
/// The host's service can't start such programs itself (`NoNewPrivileges`), so there systemd starts it for
/// the user, as it would for any other program of theirs.
fn helper() -> Command {
    // SAFETY: only returns a number.
    let limited = unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) } == 1;
    let mut c = Command::new(if limited { "systemd-run" } else { "fusermount3" });
    if limited {
        c.args(["--user", "--pipe", "--quiet", "--collect", "--setenv=_FUSE_COMMFD=0", "fusermount3"]);
    }
    c.env("_FUSE_COMMFD", "0").stdout(Stdio::null());
    c
}

/// Waits until the helper has ended. False: it didn't within `limit`, and was killed.
fn ended(child: &mut Child, limit: Duration) -> bool {
    let since = Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if since.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// False: the helper didn't answer.
fn unmount(dir: &Path) -> bool {
    // Lazily: a program may still have a file of it open.
    let child = helper().args(["-u", "-z", "-q", "--"]).arg(dir).stdin(Stdio::null()).stderr(Stdio::null()).spawn();
    let answered = child.map_or(true, |mut c| ended(&mut c, MOUNT_LIMIT));
    // Only removes an empty folder.
    let _ = std::fs::remove_dir(dir);
    answered
}

/// Mounts and returns the kernel's end, which the helper hands over on its standard input, a socket.
fn mount(dir: &Path) -> Result<OwnedFd, String> {
    let (ours, theirs) = UnixStream::pair().map_err(|e| format!("socket: {e}"))?;
    let options = format!("ro,nosuid,nodev,noexec,fsname=glide,subtype=glide,max_read={READ_MAX}");
    let mut c = helper();
    c.args(["-o", &options, "--"]).arg(dir).stdin(OwnedFd::from(theirs)).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("{}: {e}", c.get_program().to_string_lossy()))?;
    drop(c); // its end of the socket too, so that the wait ends with the helper
    let _ = ours.set_read_timeout(Some(MOUNT_LIMIT));
    let dev = receive_fd(&ours);
    let mut said = String::new();
    // Without the descriptor it has ended, or was waited for already. What it says is read only then: if it
    // was killed, something it started may still hold the other end.
    if ended(&mut child, if dev.is_some() { MOUNT_LIMIT } else { Duration::from_secs(2) }) {
        let _ = child.stderr.take().map(|e| e.take(500).read_to_string(&mut said));
    }
    let dev = dev.ok_or_else(|| format!("fusermount3 didn't mount it ({})", said.trim()))?;
    // SAFETY: changes only the flags of a valid descriptor.
    unsafe {
        let flags = libc::fcntl(dev.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(dev.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    Ok(dev)
}

/// One descriptor, sent over the socket (SCM_RIGHTS).
fn receive_fd(s: &UnixStream) -> Option<OwnedFd> {
    let mut byte = [0u8];
    // Room for one, aligned as `cmsghdr` needs it.
    let mut control = [0u64; 4];
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
    // SAFETY: a zeroed msghdr is valid, and what it points to outlives the calls. The kernel writes at most
    // `msg_controllen` bytes, and the header is only read where CMSG_FIRSTHDR says that there is a whole one.
    unsafe {
        let mut m: libc::msghdr = std::mem::zeroed();
        (m.msg_iov, m.msg_iovlen) = (&mut iov, 1);
        (m.msg_control, m.msg_controllen) = (control.as_mut_ptr().cast(), std::mem::size_of_val(&control) as _);
        let n = loop {
            let n = libc::recvmsg(s.as_raw_fd(), &mut m, libc::MSG_CMSG_CLOEXEC);
            if n >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break n;
            }
        };
        let c = libc::CMSG_FIRSTHDR(&m);
        if n <= 0 || c.is_null() || (*c).cmsg_level != libc::SOL_SOCKET || (*c).cmsg_type != libc::SCM_RIGHTS || (*c).cmsg_len < libc::CMSG_LEN(4) as _ {
            return None;
        }
        let fd = libc::CMSG_DATA(c).cast::<i32>().read_unaligned();
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
    }
}

/// The list that programs get for copied files, as one of `host::linux::files::FILE_LISTS`.
pub fn uri_list(paths: &[PathBuf], gnome: bool) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    let mut out = if gnome { b"copy".to_vec() } else { Vec::new() };
    for p in paths {
        if gnome {
            out.push(b'\n');
        }
        out.extend(b"file://");
        for b in p.as_os_str().as_bytes() {
            match b {
                b'/' | b'-' | b'.' | b'_' | b'~' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => out.push(*b),
                _ => drop(write!(out, "%{b:02X}")),
            }
        }
        if !gnome {
            out.extend(b"\r\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paste::tests::{contents, rig, Fault, Rig};
    use crate::paste::ThreadWaiter;
    use std::os::unix::net::UnixDatagram;

    const FILES: [(&str, usize); 5] = [("a b.txt", 5), ("folder/ü.bin", 300_000), ("folder/deep/c", 0), ("folder/deep/d", 40_000), ("last", 1)];

    fn listing(r: &Rig) -> Arc<Listing> {
        let (gen, clip) = r.paste.current().unwrap();
        r.paste.listing(gen, clip, &ThreadWaiter::new()).unwrap()
    }

    /// Asks as the kernel does.
    struct Kernel {
        s: UnixDatagram,
        last: u64,
        tree: Arc<Mutex<Tree>>,
        stop: Option<UnixStream>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Kernel {
        fn new(r: &Rig) -> Kernel {
            let (s, theirs) = UnixDatagram::pair().unwrap();
            theirs.set_nonblocking(true).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let (tree, stop, thread) = serve(theirs.into(), r.paste.clone()).unwrap();
            Kernel { s, last: 0, tree, stop: Some(stop), thread: Some(thread) }
        }
        fn say(&mut self, op: u32, node: u64, body: &[u8]) -> u64 {
            self.last += 2;
            let a = Answer::default().u32((IN_HEADER + body.len()) as u32).u32(op).u64(self.last).u64(node).u32(0).u32(0).u32(0).u32(0);
            self.s.send(&[&a.0, body].concat()).unwrap();
            self.last
        }
        fn hear(&self) -> (u64, Result<Vec<u8>, i32>) {
            let mut b = vec![0; 200_000];
            let n = self.s.recv(&mut b).unwrap();
            assert_eq!(u32_at(&b, 0).unwrap() as usize, n);
            let e = u32_at(&b, 4).unwrap() as i32;
            (u64_at(&b, 8).unwrap(), if e == 0 { Ok(b[16..n].to_vec()) } else { Err(-e) })
        }
        fn ask(&mut self, op: u32, node: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
            let unique = self.say(op, node, body);
            let (to, r) = self.hear();
            assert_eq!(to, unique);
            r
        }
        /// The number of what is at that path below the root.
        fn find(&mut self, path: &str) -> Result<u64, i32> {
            path.split('/').try_fold(ROOT, |dir, name| Ok(u64_at(&self.ask(op::LOOKUP, dir, &[name.as_bytes(), &[0]].concat())?, 0).unwrap()))
        }
        fn open(&mut self, path: &str) -> u64 {
            let node = self.find(path).unwrap();
            u64_at(&self.ask(op::OPEN, node, &[0; 8]).unwrap(), 0).unwrap()
        }
        fn read(&mut self, file: u64, offset: u64, size: u32) -> Result<Vec<u8>, i32> {
            self.ask(op::READ, 0, &wanted(file, offset, size))
        }
        fn names(&mut self, dir: u64, size: u32) -> Vec<(String, u64)> {
            let (mut all, mut offset) = (Vec::new(), 0);
            loop {
                let b = self.ask(op::READDIR, dir, &wanted(0, offset, size)).unwrap();
                assert!(b.len() <= size as usize);
                let mut at = 0;
                while at < b.len() {
                    let len = u32_at(&b, at + 16).unwrap() as usize;
                    all.push((String::from_utf8(b[at + 24..at + 24 + len].to_vec()).unwrap(), u64_at(&b, at).unwrap()));
                    offset = u64_at(&b, at + 8).unwrap();
                    at += (24 + len).next_multiple_of(8);
                }
                if b.is_empty() {
                    return all;
                }
            }
        }
    }

    impl Drop for Kernel {
        fn drop(&mut self) {
            self.stop = None;
            let _ = self.thread.take().unwrap().join();
        }
    }

    fn wanted(file: u64, offset: u64, size: u32) -> Vec<u8> {
        Answer::default().u64(file).u64(offset).u32(size).u32(0).u64(0).u32(0).u32(0).0
    }

    #[test]
    fn copied_files_are_a_folder_of_their_own() {
        let r = rig(&FILES, Fault::None);
        let mut k = Kernel::new(&r);
        let init = k.ask(op::INIT, 0, &Answer::default().u32(7).u32(45).u32(1 << 20).u32(u32::MAX).0).unwrap();
        assert_eq!((init.len(), u32_at(&init, 0), u32_at(&init, 8), u32_at(&init, 12)), (64, Some(7), Some(READ_MAX), Some(0)));
        assert_eq!(k.ask(op::INIT, 0, &Answer::default().u32(7).u32(8).u32(0).u32(0).0), Err(libc::EPROTO), "too old");
        assert_eq!(k.names(ROOT, 4096).len(), 2, "nothing before somebody asked for the names");

        let l = listing(&r);
        let top = k.tree.lock().unwrap().place(&l);
        assert_eq!(k.tree.lock().unwrap().place(&l), top, "the same one again");
        let names = |v: Vec<(String, u64)>| v.into_iter().map(|n| n.0).collect::<Vec<_>>();
        for size in [4096, 40] {
            assert_eq!(names(k.names(top, size)), [".", "..", "a b.txt", "folder", "last"]);
        }
        let deep = k.find("1/folder/deep").unwrap();
        assert_eq!(names(k.names(deep, 4096)), [".", "..", "c", "d"]);
        assert_eq!(k.names(deep, 4096)[1].1, k.find("1/folder").unwrap());
        for none in ["2", "1/a", "1/folder/deep/c/x"] {
            assert_eq!(k.find(none), Err(libc::ENOENT), "{none}");
        }

        let mut attr = |path: &str| {
            let node = k.find(path).unwrap();
            let a = k.ask(op::GETATTR, node, &[0; 16]).unwrap();
            assert_eq!(a.len(), 104);
            // ino, size, mode
            (u64_at(&a, 16).unwrap() == node, u64_at(&a, 24).unwrap(), u32_at(&a, 16 + 60).unwrap())
        };
        assert_eq!(attr("1/folder/ü.bin"), (true, 300_000, libc::S_IFREG | 0o644));
        assert_eq!(attr("1/folder"), (true, 0, libc::S_IFDIR | 0o755));
        assert_eq!(k.ask(op::STATFS, ROOT, &[]).unwrap().len(), 80);
        assert_eq!(k.ask(22, ROOT, &[0; 16]), Err(libc::ENOSYS), "no extended attributes");
        assert!(!r.paste.busy(), "nothing was fetched");
    }

    #[test]
    fn a_file_reads_like_any_other() {
        let r = rig(&FILES, Fault::None);
        let mut k = Kernel::new(&r);
        k.tree.lock().unwrap().place(&listing(&r));
        let big = contents(1, 300_000);
        let f = k.open("1/folder/ü.bin");
        // Its start is looked at first. Then it is read from there, and past the end.
        assert_eq!(k.read(f, 0, 4096).unwrap(), big[..4096]);
        let mut got = Vec::new();
        loop {
            let b = k.read(f, got.len() as u64, READ_MAX).unwrap();
            if b.is_empty() {
                break;
            }
            got.extend(b);
        }
        assert!(got == big);
        assert!(k.read(f, 1 << 40, 10).unwrap().is_empty());
        // Anywhere else, in both directions.
        for at in [250_000, 100, 299_990] {
            assert_eq!(k.read(f, at, 1000).unwrap(), big[at as usize..(at as usize + 1000).min(big.len())], "{at}");
        }
        assert_eq!(k.ask(op::RELEASE, 0, &wanted(f, 0, 0)), Ok(vec![]));
        assert_eq!(k.read(f, 0, 1), Err(libc::EBADF));
        let empty = k.open("1/folder/deep/c");
        assert!(k.read(empty, 0, 100).unwrap().is_empty());
        let node = k.find("1/folder").unwrap();
        assert_eq!(k.ask(op::OPEN, node, &[0; 8]), Err(libc::EISDIR));
    }

    #[test]
    fn a_damaged_file_is_an_error_and_never_looks_whole() {
        // With the second size a read has some of its data already when the error comes.
        for size in [READ_MAX, 100_000] {
            let r = rig(&FILES, Fault::Corrupt(1));
            let mut k = Kernel::new(&r);
            k.tree.lock().unwrap().place(&listing(&r));
            let f = k.open("1/folder/ü.bin");
            let mut got = 0;
            let e = loop {
                match k.read(f, got, size) {
                    Ok(b) if b.is_empty() => panic!("it looks whole at {got}"),
                    Ok(b) => got += b.len() as u64,
                    Err(e) => break e,
                }
            };
            assert_eq!(e, libc::EIO);
            assert!(got < 300_000);
            for _ in 0..2 {
                assert_eq!(k.read(f, got, size), Err(libc::EIO), "again, {size} bytes");
            }
            let other = k.open("1/a b.txt");
            assert_eq!(k.read(other, 0, 100).unwrap(), contents(0, 5));
        }
    }

    #[test]
    fn a_slow_file_holds_up_nobody_else() {
        let r = rig(&FILES, Fault::Stall(1));
        let mut k = Kernel::new(&r);
        k.tree.lock().unwrap().place(&listing(&r));
        let f = k.open("1/folder/ü.bin");
        let waits = k.say(op::READ, 0, &wanted(f, 200_000, 100_000));
        assert!(k.find("1/folder/deep/d").is_ok());
        // Its program is asked to end.
        k.say(op::INTERRUPT, 0, &waits.to_ne_bytes());
        let started = Instant::now();
        assert_eq!(k.hear(), (waits, Err(libc::EINTR)));
        assert!(started.elapsed() >= LET_GO / 2);

        // It has ended. Then nothing is read for it any more, though the other computer is still there.
        assert!(r.paste.busy(), "it may come back for more");
        assert_eq!(k.ask(op::RELEASE, 0, &wanted(f, 0, 0)), Ok(vec![]));
        let since = Instant::now();
        while r.paste.busy() {
            assert!(since.elapsed() < Duration::from_secs(5), "it still has its place among the fetches");
            std::thread::sleep(Duration::from_millis(5));
        }

        // The connection ends.
        let f = k.open("1/folder/ü.bin");
        let waits = k.say(op::READ, 0, &wanted(f, 200_000, 100_000));
        r.paste.disconnected();
        assert_eq!(k.hear(), (waits, Err(libc::ENOTCONN)));
        let other = k.open("1/a b.txt");
        assert_eq!(k.read(other, 0, 100), Err(libc::ENOTCONN));
    }

    #[test]
    fn a_helper_that_hangs_is_not_waited_for() {
        let mut c = Command::new("sleep").arg("60").spawn().unwrap();
        let since = Instant::now();
        assert!(!ended(&mut c, Duration::from_millis(50)));
        assert!(since.elapsed() < Duration::from_secs(10));
        assert!(ended(&mut Command::new("true").spawn().unwrap(), Duration::from_secs(10)));
    }

    #[test]
    fn older_clips_go() {
        let r = rig(&FILES, Fault::None);
        let k = Kernel::new(&r);
        let first = listing(&r);
        let mut t = k.tree.lock().unwrap();
        t.place(&first);
        let size = t.nodes.len();
        for clip in 2..=CLIPS_KEPT as u32 + 2 {
            r.paste.on_message(crate::protocol::FileMsg::Clip { clip, items: 1 });
            t.place(&listing(&r));
        }
        assert_eq!((t.clips.len(), t.nodes.len()), (CLIPS_KEPT, (size - 1) * CLIPS_KEPT + 1));
        assert!(t.child(ROOT, b"2").is_none() && t.child(ROOT, b"3").is_some());
        let again = t.place(&first);
        assert_eq!(t.child(ROOT, b"7"), Some(again), "a new place");
    }

    #[test]
    fn lists_that_file_managers_read() {
        let paths = ["/run/user/1/glide/files-1-0/1/a b.txt", "/x/ü%\n"].map(PathBuf::from);
        let l = uri_list(&paths, false);
        assert_eq!(l, b"file:///run/user/1/glide/files-1-0/1/a%20b.txt\r\nfile:///x/%C3%BC%25%0A\r\n");
        assert_eq!(uri_list(&paths, true), b"copy\nfile:///run/user/1/glide/files-1-0/1/a%20b.txt\nfile:///x/%C3%BC%25%0A");
        assert_eq!(uri_list(&[], true), b"copy");
    }

    /// With the real kernel and real programs. Needs `fusermount3` and /dev/fuse.
    #[test]
    #[ignore = "mounts a file system"]
    fn programs_copy_from_the_mounted_folder() {
        let tmp = std::env::temp_dir().join(format!("glide-promised-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let base = tmp.join("run");
        // What a Glide that ended badly left. Its number belongs to another process now.
        let left = base.join(format!("{DIR}1-0"));
        std::fs::create_dir_all(&left).unwrap();
        File::create(lock_of(&left)).unwrap();
        drop(mount(&left).unwrap());
        // Linux 7.2 and later say ECONNREFUSED when the other end closed before the first answer, older ones ENOTCONN.
        let e = std::fs::read_dir(&left).unwrap_err();
        assert!(matches!(e.raw_os_error(), Some(libc::ENOTCONN | libc::ECONNREFUSED)), "it fails at once: {e}");

        let r = rig(&FILES, Fault::None);
        let at = Promised::mount(&base, r.paste.clone()).unwrap();
        assert!(!left.exists() && !lock_of(&left).exists());
        remove_left(&base);
        assert!(at.dir.exists(), "it is in use");
        let paths = at.place(&listing(&r));
        assert_eq!(paths.len(), 3);
        let to = tmp.join("copy");
        std::fs::create_dir(&to).unwrap();
        let cp = |paths: &[PathBuf]| Command::new("cp").arg("-r").args(paths).arg(&to).output().unwrap();
        let o = cp(&paths);
        assert!(o.status.success(), "{o:?}");
        for (i, (name, size)) in FILES.iter().enumerate() {
            assert!(std::fs::read(to.join(name)).unwrap() == contents(i, *size), "{name}");
        }
        assert!(std::fs::write(paths[0].join("x"), b"x").is_err() && std::fs::write(&paths[0], b"x").is_err(), "nobody writes there");
        // As a file manager may do it.
        let mut out = std::fs::File::create(to.join("spliced")).unwrap();
        std::io::copy(&mut std::fs::File::open(paths[1].join("ü.bin")).unwrap(), &mut out).unwrap();
        assert!(std::fs::read(to.join("spliced")).unwrap() == contents(1, 300_000));

        let open = std::fs::File::open(&paths[0]).unwrap();
        let dir = at.dir.clone();
        drop(at);
        assert!(!dir.exists() && !lock_of(&dir).exists(), "unmounted, though a file is open");
        assert!((&open).read(&mut [0; 10]).is_err());

        let bad = rig(&FILES, Fault::Corrupt(3));
        let at = Promised::mount(&base, bad.paste.clone()).unwrap();
        let o = cp(&at.place(&listing(&bad)));
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("/d"), "{o:?}");
        drop(at);

        // A killed program ends, though its file never comes.
        let slow = rig(&FILES, Fault::Stall(1));
        let at = Promised::mount(&base, slow.paste.clone()).unwrap();
        let mut c = Command::new("cat").arg(at.place(&listing(&slow))[1].join("ü.bin")).stdout(Stdio::null()).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        c.kill().unwrap();
        let started = Instant::now();
        c.wait().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(at);
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}

//! What the viewer may see of this computer's folders (docs/PROTOCOL.md §15.2, §15.3). The viewer never sends a
//! path: it names things by the numbers that a listing gave them, on its own connection. Every use of a number is
//! checked again, on the open folder or file and not on its path. Nothing here opens a file's contents.

use crate::files::status;
use crate::protocol::{FolderEntry, FolderKind, FOLDER_HIDDEN, FOLDER_START};
use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

/// Numbers that are kept. When there are more, the oldest listings go.
const IDS_MAX: usize = 200_000;
/// Entries of one listing.
const LISTED_MAX: usize = 100_000;
/// One part of a listing: entries, and bytes of the whole message.
const PART_ENTRIES: usize = 1000;
const PART_BYTES: usize = 250 << 10;
/// Links on the way to one thing.
const LINKS_MAX: usize = 40;
/// A folder called "glide" with one of these in it has Glide's keys, wherever it is: a snapshot, a backup, the folder
/// of another system on this computer.
const KEYS: [&str; 10] = [
    crate::identity::IDENTITY_FILE_PLAIN, crate::identity::IDENTITY_FILE_DPAPI, super::trust::IDENTITY_FILE_PLAIN, super::trust::IDENTITY_FILE_DPAPI,
    crate::cloud::store::HOST_FILE, crate::cloud::store::VIEWER_FILE,
    // On a Mac.
    "host-key", "viewer-key", "cloud-host.json", "cloud-viewer.json",
];

/// Where looking starts, and what is never shown.
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// Name and folder: home, Desktop, …, and the drives.
    pub starts: Vec<(String, PathBuf)>,
    /// Glide's own folders with settings and keys.
    pub own: Vec<PathBuf>,
}

impl Places {
    /// The person's own folders, by the name they get, then this computer's disks. What isn't there isn't shown.
    pub fn new(home: Vec<(&str, Option<PathBuf>)>, own: Vec<PathBuf>) -> Places {
        let mut starts: Vec<(String, PathBuf)> = Vec::new();
        for (name, path) in home {
            // Without such a folder, Windows and Linux say that it is the home folder.
            if let Some(p) = path.filter(|p| starts.iter().all(|(_, s)| s != p)) {
                starts.push((name.into(), p));
            }
        }
        starts.extend(os::disks());
        Places { starts, own }
    }
}

/// A folder or file that passed the checks. It stays the same one for as long as this lives, whatever happens to
/// its name.
#[derive(Debug)]
pub struct Opened {
    file: File,
    /// Where it was at that moment, without links.
    pub real: PathBuf,
    pub is_dir: bool,
}

impl Opened {
    /// A path that leads to this very folder.
    pub fn path(&self) -> PathBuf {
        os::through(&self.file, &self.real)
    }

    /// Where it is, as people write it.
    pub fn shown(&self) -> PathBuf {
        let s = self.real.to_string_lossy();
        s.strip_prefix(r"\\?\").map_or_else(|| self.real.clone(), PathBuf::from)
    }
}

struct Item {
    name: OsString,
    kind: FolderKind,
}

/// One part of a listing. Its numbers follow each other.
struct Part {
    first: u32,
    /// None: the names are whole paths (the starting points).
    dir: Option<Arc<PathBuf>>,
    items: Vec<Item>,
}

struct Ids {
    next: u32,
    parts: VecDeque<Part>,
    count: usize,
}

pub struct Folders {
    places: Places,
    ids: Mutex<Ids>,
    ids_max: usize,
    listed_max: usize,
}

/// The state of this computer for one request.
struct Look {
    signing_folders: Arc<SigningFolders>,
    mounts: os::Mounts,
    starts: Vec<PathBuf>,
    own: Vec<PathBuf>,
    /// Glide's own folders and what is in them, whatever path leads there.
    own_ids: Vec<os::Id>,
}

// Include interrupted writes and backup suffixes, even outside a folder called Glide.
fn signing_key(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    let bytes = bytes.strip_prefix(b".").unwrap_or(bytes);
    let prefix = crate::own_key::PREFIX.as_bytes();
    bytes.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix))
}

// A request can send thousands of files from Downloads/Glide. Scan each such
// directory once per request. Always check the actual file name independently.
#[derive(Default)]
struct SigningFolders(Mutex<HashMap<PathBuf, bool>>);

impl SigningFolders {
    fn has_keys(&self, dir: &Path) -> bool {
        if !dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("glide")) {
            return false;
        }
        if KEYS.iter().any(|k| fs::symlink_metadata(dir.join(k)).is_ok()) {
            return true;
        }
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *cache.entry(dir.to_owned()).or_insert_with(|| {
            fs::read_dir(dir).is_ok_and(|mut entries| entries.any(|e| e.is_ok_and(|e| signing_key(&e.file_name()))))
        })
    }
}

fn why(e: &io::Error) -> u8 {
    match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => status::NOTHING,
        io::ErrorKind::PermissionDenied => status::NO_ACCESS,
        _ => status::IO,
    }
}

/// Where `path` leads, with all links on the way resolved, and the last one if `last`. It stops before it touches
/// anything on the network: a computer there may be gone, or be one that wants this user's password.
fn resolve(path: &Path, last: bool, mounts: &os::Mounts) -> Result<PathBuf, u8> {
    let parts = |p: &Path| -> Vec<Option<OsString>> {
        let c = p.components().rev().filter_map(|c| match c {
            Component::Normal(n) => Some(Some(n.to_os_string())),
            Component::ParentDir => Some(None),
            _ => None,
        });
        c.collect()
    };
    let mut at = os::root_of(path, None).ok_or(status::NO_ACCESS)?;
    let mut todo = parts(path);
    let mut links = 0;
    if mounts.away(&at) {
        return Err(status::NO_ACCESS);
    }
    while let Some(next) = todo.pop() {
        let Some(name) = next else {
            at.pop();
            continue;
        };
        let to = at.join(name);
        if mounts.away(&to) {
            return Err(status::NO_ACCESS);
        }
        let m = fs::symlink_metadata(&to).map_err(|e| why(&e))?;
        if !m.file_type().is_symlink() || (todo.is_empty() && !last) {
            at = to;
            continue;
        }
        links += 1;
        if links > LINKS_MAX {
            return Err(status::NOTHING);
        }
        let target = fs::read_link(&to).map_err(|e| why(&e))?;
        if target.has_root() || target.is_absolute() {
            at = os::root_of(&target, Some(&at)).ok_or(status::NO_ACCESS)?;
        }
        todo.extend(parts(&target));
    }
    Ok(at)
}

impl Look {
    fn new(places: &Places) -> Look {
        Self::with_cache(places, Arc::default())
    }

    fn with_cache(places: &Places, signing_folders: Arc<SigningFolders>) -> Look {
        let mounts = os::Mounts::now();
        let real = |p: &PathBuf| {
            let p = resolve(p, true, &mounts).ok()?;
            Some(os::open(&p).and_then(|f| os::real(&f)).unwrap_or(p))
        };
        let starts = places.starts.iter().filter_map(|(_, p)| real(p)).collect();
        // One that isn't there yet can appear under this name.
        let own: Vec<PathBuf> = places.own.iter().map(|p| real(p).unwrap_or_else(|| p.clone())).collect();
        let mut own_ids = Vec::new();
        for o in own.iter().filter(|o| os::MANY_PATHS && !mounts.away(o)) {
            own_ids.extend(fs::symlink_metadata(o).ok().and_then(|m| os::id(&m)));
            own_ids.extend(fs::read_dir(o).into_iter().flatten().flatten().filter_map(|e| os::id(&e.metadata().ok()?)));
        }
        Look { mounts, starts, own, own_ids, signing_folders }
    }

    fn is_own(&self, m: &Metadata) -> bool {
        os::id(m).is_some_and(|i| self.own_ids.contains(&i))
    }

    /// `f`, which is open and is at `real`, may be seen: neither its path nor what it is and what it is in are Glide's
    /// own. A folder can be at a second path too, with a mount of its own.
    fn may(&self, f: &File, real: &Path) -> bool {
        self.allowed(real)
            && f.metadata().is_ok_and(|m| !self.is_own(&m))
            && !real.ancestors().any(|p| self.signing_folders.has_keys(p) || (os::MANY_PATHS && fs::symlink_metadata(p).is_ok_and(|m| self.is_own(&m))))
    }

    /// `real` has no links in it.
    fn allowed(&self, real: &Path) -> bool {
        !real.file_name().is_some_and(signing_key) && !self.mounts.away(real) && !self.own.iter().any(|o| os::inside(real, o)) && self.starts.iter().any(|s| os::inside(real, s))
    }

    /// `last`: what a link leads to, else not the link itself either.
    fn open(&self, path: &Path, last: bool) -> Result<Opened, u8> {
        let to = resolve(path, last, &self.mounts)?;
        let file = os::open(&to).map_err(|e| why(&e))?;
        // From here on it is about what is open.
        let m = file.metadata().map_err(|e| why(&e))?;
        let real = os::real(&file).map_err(|e| why(&e))?;
        if m.file_type().is_symlink() || !(m.is_dir() || m.is_file()) {
            return Err(status::NOTHING);
        }
        if !self.may(&file, &real) {
            return Err(status::NO_ACCESS);
        }
        Ok(Opened { file, real, is_dir: m.is_dir() })
    }

    /// What a listing says about one thing. None: it isn't shown.
    fn entry(&self, dir: &Path, e: &fs::DirEntry, hidden: bool) -> Option<(FolderKind, Metadata)> {
        let path = dir.join(e.file_name());
        // Not `e.path()`, which can be the way through the open folder.
        if signing_key(&e.file_name()) || self.own.iter().any(|o| os::inside(&path, o)) {
            return None;
        }
        let m = e.metadata().ok()?;
        if self.is_own(&m) || (m.is_dir() && self.signing_folders.has_keys(&path)) {
            return None;
        }
        if !hidden && os::hidden(&e.file_name(), &m) {
            return None;
        }
        let t = m.file_type();
        if t.is_symlink() {
            let there = resolve(&path, true, &self.mounts).ok().filter(|p| self.allowed(p) && !p.ancestors().any(|dir| self.signing_folders.has_keys(dir))).and_then(|p| fs::symlink_metadata(p).ok()).filter(|m| !self.is_own(m));
            return Some(match there {
                Some(m) if m.is_dir() => (FolderKind::LinkToFolder, m),
                Some(m) if m.is_file() => (FolderKind::LinkToFile, m),
                _ => (FolderKind::Other, m),
            });
        }
        let kind = if t.is_dir() {
            if self.mounts.away(&path) { FolderKind::Other } else { FolderKind::Folder }
        } else if t.is_file() {
            FolderKind::File
        } else {
            FolderKind::Other
        };
        Some((kind, m))
    }
}

impl Folders {
    pub fn new(places: Places) -> Folders {
        Folders { places, ids: Mutex::new(Ids { next: 1, parts: VecDeque::new(), count: 0 }), ids_max: IDS_MAX, listed_max: LISTED_MAX }
    }

    /// Gives numbers to `items`, which follow each other. None: there are no more numbers.
    fn number(&self, dir: Option<Arc<PathBuf>>, items: Vec<Item>) -> Option<u32> {
        let mut i = self.ids.lock().unwrap();
        let first = i.next;
        i.next = first.checked_add(items.len() as u32)?;
        i.count += items.len();
        i.parts.push_back(Part { first, dir, items });
        while i.count > self.ids_max && i.parts.len() > 1 {
            let old = i.parts.pop_front().map_or(0, |p| p.items.len());
            i.count -= old;
        }
        Some(first)
    }

    fn named(&self, id: u32) -> Option<(PathBuf, FolderKind)> {
        let i = self.ids.lock().unwrap();
        let part = i.parts.get(i.parts.partition_point(|p| p.first <= id).checked_sub(1)?)?;
        let item = part.items.get((id - part.first) as usize)?;
        Some((part.dir.as_ref().map_or_else(|| PathBuf::from(&item.name), |d| d.join(&item.name)), item.kind))
    }

    fn open(&self, look: &Look, id: u32) -> Result<Opened, u8> {
        let (path, kind) = self.named(id).ok_or(status::NOTHING)?;
        let (link, dir) = match kind {
            FolderKind::Folder => (false, true),
            FolderKind::File => (false, false),
            FolderKind::LinkToFolder | FolderKind::Start => (true, true),
            FolderKind::LinkToFile => (true, false),
            FolderKind::Other => return Err(status::NO_ACCESS),
        };
        let o = look.open(&path, link)?;
        // Something else has its name now.
        if o.is_dir == dir { Ok(o) } else { Err(status::NOTHING) }
    }

    /// The folder with this number, to put something into it.
    pub fn folder(&self, id: u32) -> Result<Opened, u8> {
        self.folder_as(&Look::new(&self.places), id)
    }

    fn folder_as(&self, look: &Look, id: u32) -> Result<Opened, u8> {
        self.open(look, id).and_then(|o| if o.is_dir { Ok(o) } else { Err(status::NOTHING) })
    }

    /// The folders and files with these numbers, to send them: where they are now. They are checked again on the way,
    /// with `inside` and `may_send`. Each has the name that it was listed with: the viewer takes nothing else.
    pub fn picked(&self, ids: &[u32]) -> Result<Vec<(PathBuf, String)>, u8> {
        let name = |id| self.named(id).and_then(|(p, _)| Some(p.file_name()?.to_string_lossy().into_owned()));
        let look = Look::new(&self.places);
        ids.iter().map(|id| Ok((self.open(&look, *id)?.real, name(*id).ok_or(status::NOTHING)?))).collect()
    }

    /// May what is in this folder be sent? A folder that is shown can hold some that aren't.
    pub fn inside(&self) -> impl Fn(&Path) -> bool + use<> {
        let look = Look::new(&self.places);
        // First by its name: one on the network isn't even opened.
        let open = move |p: &Path| {
            let f = os::open(p)?;
            // A link that took its place is open itself here, and reading the folder would follow it.
            if f.metadata()?.is_dir() { Ok((os::real(&f)?, f)) } else { Err(io::Error::from(io::ErrorKind::NotADirectory)) }
        };
        move |p| look.allowed(p) && open(p).is_ok_and(|(real, f)| look.may(&f, &real))
    }

    /// May this file, which is open, be sent? The mounts and folders are looked at again each time: it can be long
    /// after `picked`.
    pub fn may_send(&self) -> impl Fn(&File) -> bool + use<> {
        let places = self.places.clone();
        let cache = Arc::default();
        move |f| os::real(f).is_ok_and(|real| Look::with_cache(&places, Arc::clone(&cache)).may(f, &real))
    }

    /// Makes a folder with this name, or with a number after it if there is one. The name is made safe first.
    pub fn new_folder(&self, folder: u32, name: &str) -> Result<u32, u8> {
        let dir = self.folder(folder)?;
        let name = crate::files::sanitize_path(&name.replace('/', "_")).map_err(|_| status::BAD_NAME)?.remove(0);
        let name = crate::files::inert_dir_name(&name);
        for n in 1..1000 {
            let name = crate::files::with_suffix(&name, n, true);
            match fs::create_dir(dir.path().join(&name)) {
                Ok(()) => return self.number(Some(Arc::new(dir.real.clone())), vec![Item { name: name.into(), kind: FolderKind::Folder }]).ok_or(status::IO),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) if e.kind() == io::ErrorKind::StorageFull => return Err(status::NO_SPACE),
                Err(e) => return Err(why(&e)),
            }
        }
        Err(status::IO)
    }

    /// Reads a folder. `part` gets every part but the last, and says whether to go on. The last one is returned
    /// with the status for all of it. None: it was stopped.
    pub fn list(&self, folder: u32, flags: u8, part: &mut dyn FnMut(Vec<FolderEntry>) -> bool) -> Option<(u8, Vec<FolderEntry>)> {
        let look = Look::new(&self.places);
        let mut out = Vec::new();
        if folder == FOLDER_START {
            let mut items = Vec::new();
            for (name, path) in &self.places.starts {
                let Ok(o) = look.open(path, true) else { continue };
                if o.is_dir {
                    items.push(Item { name: path.clone().into(), kind: FolderKind::Start });
                    out.push(FolderEntry { id: 0, kind: FolderKind::Start, size: 0, mtime_ms: 0, name: name.clone() });
                }
            }
            return Some(self.give(None, items, out).map_or((status::IO, vec![]), |e| (status::OK, e)));
        }
        let dir = match self.folder_as(&look, folder) {
            Ok(d) => d,
            Err(s) => return Some((s, vec![])),
        };
        let all = match fs::read_dir(dir.path()) {
            Ok(a) => a,
            Err(e) => return Some((why(&e), vec![])),
        };
        let real = Arc::new(dir.real.clone());
        let (mut items, mut bytes, mut listed) = (Vec::new(), 0, 0);
        for e in all.flatten() {
            let Some((kind, m)) = look.entry(&real, &e, flags & FOLDER_HIDDEN != 0) else { continue };
            if listed == self.listed_max {
                return Some(self.give(Some(real), items, out).map_or((status::IO, vec![]), |e| (status::TOO_LARGE, e)));
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let size = if matches!(kind, FolderKind::File | FolderKind::LinkToFile) { m.len() } else { 0 };
            if out.len() == PART_ENTRIES || bytes + 23 + name.len() > PART_BYTES {
                let Some(full) = self.give(Some(real.clone()), std::mem::take(&mut items), std::mem::take(&mut out)) else { return Some((status::IO, vec![])) };
                if !part(full) {
                    return None;
                }
                bytes = 0;
            }
            bytes += 23 + name.len();
            listed += 1;
            items.push(Item { name: e.file_name(), kind });
            out.push(FolderEntry { id: 0, kind, size, mtime_ms: changed(&m), name });
        }
        Some(self.give(Some(real), items, out).map_or((status::IO, vec![]), |e| (status::OK, e)))
    }

    fn give(&self, dir: Option<Arc<PathBuf>>, items: Vec<Item>, mut out: Vec<FolderEntry>) -> Option<Vec<FolderEntry>> {
        if !items.is_empty() {
            let first = self.number(dir, items)?;
            for (e, id) in out.iter_mut().zip(first..) {
                e.id = id;
            }
        }
        Some(out)
    }
}

fn changed(m: &Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
}

#[cfg(not(windows))]
mod os {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    #[cfg(target_os = "linux")]
    const ONLY_THE_PATH: i32 = libc::O_PATH;
    #[cfg(not(target_os = "linux"))]
    const ONLY_THE_PATH: i32 = 0;

    /// File systems that aren't this computer's own, or aren't files.
    const AWAY: [&str; 32] = [
        "nfs", "nfs4", "cifs", "smb3", "smbfs", "ncpfs", "afs", "9p", "ceph", "glusterfs", "lustre", "orangefs", "ocfs2", "gfs2", "autofs", "proc", "sysfs", "devtmpfs",
        "devpts", "cgroup", "cgroup2", "securityfs", "debugfs", "tracefs", "configfs", "pstore", "bpf", "efivarfs", "mqueue", "binfmt_misc", "fusectl", "nsfs",
    ];

    /// A folder can be mounted at a second place, or be in a file system that is: only this tells that it is the same.
    pub const MANY_PATHS: bool = true;
    pub type Id = (u64, u64);

    pub fn id(m: &Metadata) -> Option<Id> {
        Some((m.dev(), m.ino()))
    }

    pub struct Mounts(Vec<(PathBuf, bool)>);

    impl Mounts {
        pub fn now() -> Mounts {
            Mounts::parse(&fs::read("/proc/self/mountinfo").unwrap_or_default())
        }

        /// `36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw`, with `\040` for a space.
        pub fn parse(info: &[u8]) -> Mounts {
            let plain = |s: &[u8]| {
                let (mut out, mut i) = (Vec::new(), 0);
                while i < s.len() {
                    let code = (s[i] == b'\\').then(|| s.get(i + 1..i + 4).and_then(|o| u8::from_str_radix(std::str::from_utf8(o).ok()?, 8).ok())).flatten();
                    out.push(code.unwrap_or(s[i]));
                    i += if code.is_some() { 4 } else { 1 };
                }
                PathBuf::from(OsString::from_vec(out))
            };
            let line = |l: &[u8]| {
                let w: Vec<&[u8]> = l.split(|b| *b == b' ').collect();
                let dash = w.iter().skip(6).position(|x| *x == b"-")? + 6;
                let (kind, from) = (std::str::from_utf8(w.get(dash + 1)?).ok()?, w.get(dash + 2)?);
                // A driver for a disk of this computer says which.
                let fuse = kind == "fuse" || kind.starts_with("fuse.");
                Some((plain(w[4]), AWAY.contains(&kind) || (fuse && !from.starts_with(b"/dev/"))))
            };
            Mounts(info.split(|b| *b == b'\n').filter_map(line).collect())
        }

        /// Sticks and other disks that a desktop or a person mounted, by their names.
        pub fn disks(&self) -> Vec<(String, PathBuf)> {
            let at = |p: &Path| ["/run/media", "/media", "/mnt"].iter().any(|d| p.starts_with(d));
            let mut all: Vec<_> = self.0.iter().filter(|(p, away)| !away && at(p)).map(|(p, _)| p.clone()).collect();
            all.sort();
            all.dedup();
            all.into_iter().filter_map(|p| Some((p.file_name()?.to_string_lossy().into_owned(), p))).collect()
        }

        pub fn away(&self, p: &Path) -> bool {
            // The later one of two at the same place is on top.
            self.0.iter().filter(|(at, _)| p.starts_with(at)).max_by_key(|(at, _)| at.as_os_str().len()).is_some_and(|(_, away)| *away)
        }
    }

    pub fn disks() -> Vec<(String, PathBuf)> {
        let mut all = vec![("Computer".into(), PathBuf::from("/"))];
        all.extend(Mounts::now().disks());
        all
    }

    pub fn root_of(p: &Path, _from: Option<&Path>) -> Option<PathBuf> {
        p.has_root().then(|| PathBuf::from("/"))
    }

    pub fn inside(p: &Path, of: &Path) -> bool {
        p.starts_with(of)
    }

    pub fn hidden(name: &OsStr, _m: &Metadata) -> bool {
        name.as_bytes().starts_with(b".")
    }

    /// Never waits for a pipe, and reads nothing.
    pub fn open(p: &Path) -> io::Result<File> {
        fs::OpenOptions::new().read(true).custom_flags(ONLY_THE_PATH | libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p)
    }

    pub fn real(f: &File) -> io::Result<PathBuf> {
        if f.metadata()?.nlink() == 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd()))
    }

    pub fn through(f: &File, _real: &Path) -> PathBuf {
        format!("/proc/self/fd/{}", f.as_raw_fd()).into()
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::Prefix;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetFinalPathNameByHandleW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GETFINALPATHNAMEBYHANDLE_FLAGS,
    };

    fn drive(p: &Path) -> Option<u8> {
        match p.components().next()? {
            Component::Prefix(x) => match x.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some(d.to_ascii_uppercase()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whichever way a folder was opened (a volume in a folder, SUBST, a short name), `real` asks Windows for its one
    /// path.
    pub const MANY_PATHS: bool = false;
    pub type Id = ();

    pub fn id(_m: &Metadata) -> Option<Id> {
        None
    }

    pub struct Mounts;

    impl Mounts {
        pub fn now() -> Mounts {
            Mounts
        }

        /// Only a drive letter can be this computer's own disk.
        pub fn away(&self, p: &Path) -> bool {
            const DRIVE_REMOVABLE: u32 = 2;
            const DRIVE_REMOTE: u32 = 4;
            drive(p).is_none_or(|d| {
                let root: Vec<u16> = [d as u16, b':'.into(), b'\\'.into(), 0].into();
                // SAFETY: `root` ends with a 0 and lives through the call.
                let t = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
                t < DRIVE_REMOVABLE || t == DRIVE_REMOTE
            })
        }
    }

    pub fn disks() -> Vec<(String, PathBuf)> {
        let all = (b'A'..=b'Z').map(|d| (format!("{}:", d as char), PathBuf::from(format!(r"{}:\", d as char))));
        all.filter(|(_, p)| !Mounts.away(p)).collect()
    }

    /// `\\?\C:\`, so that a path can be as long as it likes.
    pub fn root_of(p: &Path, from: Option<&Path>) -> Option<PathBuf> {
        let d = match p.components().next()? {
            Component::Prefix(_) => drive(p)?,
            // `\folder`: on the same drive.
            _ => drive(from?)?,
        };
        Some(format!(r"\\?\{}:\", d as char).into())
    }

    pub fn inside(p: &Path, of: &Path) -> bool {
        // As Windows compares names: without regard to case.
        let low = |p: &Path| p.components().filter(|c| !matches!(c, Component::Prefix(_))).map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect::<Vec<_>>();
        drive(p) == drive(of) && low(p).starts_with(&low(of))
    }

    pub fn hidden(_name: &OsStr, m: &Metadata) -> bool {
        m.file_attributes() & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0
    }

    /// The thing itself, never what a link leads to. While a folder is open it can't be moved or deleted. Of a file
    /// nothing is read, so one that is only in the cloud stays there.
    pub fn open(p: &Path) -> io::Result<File> {
        let flags = (FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0;
        let dir = fs::symlink_metadata(p)?.is_dir();
        let access = if dir { FILE_LIST_DIRECTORY.0 | FILE_READ_ATTRIBUTES.0 } else { FILE_READ_ATTRIBUTES.0 };
        fs::OpenOptions::new().access_mode(access).share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0).custom_flags(flags).open(p)
    }

    pub fn real(f: &File) -> io::Result<PathBuf> {
        let mut buf = vec![0u16; 1024];
        loop {
            // SAFETY: the handle is open, and the buffer is as long as the call is told.
            let n = unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) } as usize;
            match n {
                0 => return Err(io::Error::last_os_error()),
                n if n < buf.len() => return Ok(OsString::from_wide(&buf[..n]).into()),
                n => buf.resize(n + 1, 0),
            }
        }
    }

    /// The open folder keeps its place (`open`).
    pub fn through(_f: &File, real: &Path) -> PathBuf {
        real.into()
    }
}

#[cfg(test)]
#[path = "folders_tests.rs"]
mod tests;

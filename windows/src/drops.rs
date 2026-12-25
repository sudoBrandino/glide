//! Dropped files that aren't on this computer's disk: a mail, its attachments, what is inside a zip. The program
//! they come from hands over names first (a file group descriptor) and then the contents, one by one. They are
//! written to a private temporary folder and sent from there like any other files, because an offer needs every
//! size (docs/PROTOCOL.md §6.2) and such programs often don't know them. The folder goes once nobody needs
//! it any more. `win::drop` asks for all that. Platform independent and unit-tested.

use crate::files::{human_bytes, sanitize_path, with_suffix, Limits};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, UNIX_EPOCH};

/// In the temporary folder; one below it per drop.
const DIR: &str = "glide-drops";
const LOCK: &str = ".lock";

/// Deleted with everything in it when dropped.
pub struct Folder {
    dir: PathBuf,
    /// Locked for as long as the folder is in use, by a lock that ends with this process.
    lock: Option<File>,
}

impl Folder {
    pub fn new() -> io::Result<Folder> {
        Folder::below(&std::env::temp_dir().join(DIR))
    }

    fn below(base: &Path) -> io::Result<Folder> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let dir = base.join(format!("{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::SeqCst)));
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.recursive(true).create(base)?;
        if !ours(base) {
            return Err(io::Error::other(format!("{} is not a folder", base.display())));
        }
        // First, so that `clean` never sees a folder in use without it.
        let lock = File::create(lock_of(&dir))?;
        lock.try_lock()?;
        let _ = fs::remove_dir_all(&dir); // of an earlier process with this number
        b.recursive(false).create(&dir)?;
        Ok(Folder { dir, lock: Some(lock) })
    }

    /// Deletes what a Glide that ended badly left. Takes a while if that is a lot.
    pub fn clean() {
        clean(&std::env::temp_dir().join(DIR));
    }
}

fn lock_of(dir: &Path) -> PathBuf {
    let mut l = dir.as_os_str().to_owned();
    l.push(LOCK);
    l.into()
}

/// A real folder: a link or junction that somebody put there is never followed.
fn ours(base: &Path) -> bool {
    fs::symlink_metadata(base).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Goes by the lock files. What has none, or another name, isn't ours.
fn clean(base: &Path) {
    let Some(all) = ours(base).then(|| fs::read_dir(base).ok()).flatten() else { return };
    for e in all.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())) {
        let name = e.file_name();
        let Some(dir) = name.to_str().and_then(|n| n.strip_suffix(LOCK)) else { continue };
        let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !dir.split_once('-').is_some_and(|(p, n)| number(p) && number(n)) {
            continue;
        }
        if File::open(e.path()).is_ok_and(|l| l.try_lock().is_ok()) {
            let _ = fs::remove_dir_all(base.join(dir)); // (a link there is only unlinked)
            let _ = fs::remove_file(e.path());
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        self.lock = None;
        let _ = fs::remove_file(lock_of(&self.dir));
    }
}

/// One entry of a file group descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Virtual {
    /// Its place in the descriptor.
    pub index: i32,
    /// Safe names (§6.3), the last one its own.
    pub path: Vec<String>,
    pub is_dir: bool,
    /// Often missing.
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
}

const ENTRY: usize = 592;
const FD_ATTRIBUTES: u32 = 0x4;
const FD_WRITESTIME: u32 = 0x20;
const FD_FILESIZE: u32 = 0x40;
const DIRECTORY: u32 = 0x10;
/// Between 1601 and 1970, in ms.
const EPOCH_MS: i64 = 11_644_473_600_000;

/// A FILEGROUPDESCRIPTORW: how many, then packed FILEDESCRIPTORWs. The memory may be longer.
pub fn entries(b: &[u8], limits: &Limits) -> Result<Vec<Virtual>, String> {
    let bad = || "the program describes its files in a way that Glide doesn't understand".to_string();
    let count = u32::from_le_bytes(b.get(..4).ok_or_else(bad)?.try_into().unwrap());
    if count > limits.max_files {
        return Err(format!("more than {} files", limits.max_files));
    }
    let all = b[4..].get(..count as usize * ENTRY).ok_or_else(bad)?;
    all.chunks_exact(ENTRY)
        .zip(0..)
        .filter_map(|(e, index)| {
            let v = |at: usize| u32::from_le_bytes(e[at..at + 4].try_into().unwrap());
            let has = |flag: u32| v(0) & flag != 0;
            let units: Vec<u16> = e[72..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|u| *u != 0).collect();
            let name = String::from_utf16_lossy(&units).replace('\\', "/");
            // Where a file came from, as a part of that file (Glide and browsers list it like this).
            if name.to_ascii_lowercase().ends_with(":zone.identifier") {
                return None;
            }
            let time = (v(56) as u64 | (v(60) as u64) << 32) / 10_000;
            let Ok(path) = sanitize_path(&name) else { return Some(Err("one of the files has a name that Glide can't use".into())) };
            Some(Ok(Virtual {
                index,
                path,
                is_dir: has(FD_ATTRIBUTES) && v(36) & DIRECTORY != 0,
                size: has(FD_FILESIZE).then(|| (v(64) as u64) << 32 | v(68) as u64),
                mtime_ms: has(FD_WRITESTIME).then(|| time as i64 - EPOCH_MS).filter(|t| *t > 0),
            }))
        })
        .collect()
}

/// Writes the files into a folder of their own.
pub struct Store {
    folder: Folder,
    left: u64,
    limits: Limits,
    top: Vec<PathBuf>,
    taken: HashSet<PathBuf>,
}

impl Store {
    pub fn new(limits: Limits) -> io::Result<Store> {
        Ok(Store { folder: Folder::new()?, left: limits.max_total_bytes, limits, top: Vec::new(), taken: HashSet::new() })
    }

    /// Where that one goes. Nothing is there yet.
    fn place(&mut self, v: &Virtual) -> io::Result<PathBuf> {
        let (name, folders) = v.path.split_last().expect("`sanitize_path` gives at least one name");
        let dir = folders.iter().fold(self.folder.dir.clone(), |d, f| d.join(f));
        fs::create_dir_all(&dir)?;
        // Two mails may have the same subject. Windows doesn't tell upper and lower case apart.
        let key = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        let free = (1..).map(|n| dir.join(with_suffix(name, n, v.is_dir))).find(|p| (v.is_dir && p.is_dir()) || !self.taken.contains(&key(p)) && !p.exists());
        let path = free.expect("some number is free");
        self.taken.insert(key(&path));
        let top = self.folder.dir.join(path.strip_prefix(&self.folder.dir).expect("below it").iter().next().expect("a name"));
        if !self.top.contains(&top) {
            self.top.push(top);
        }
        Ok(path)
    }

    fn too_much(&self) -> String {
        format!("more than {}", human_bytes(self.limits.max_total_bytes))
    }

    pub fn folder(&mut self, v: &Virtual) -> Result<(), String> {
        let p = self.place(v).map_err(|e| e.to_string())?;
        fs::create_dir_all(p).map_err(|e| e.to_string())
    }

    /// The contents, from `read`, which fills a buffer and says how much; 0 = the end.
    pub fn file(&mut self, v: &Virtual, mut read: impl FnMut(&mut [u8]) -> Result<usize, String>) -> Result<(), String> {
        if v.size.is_some_and(|s| s > self.left) {
            return Err(self.too_much());
        }
        let path = self.place(v).map_err(|e| e.to_string())?;
        let mut f = File::create_new(&path).map_err(|e| e.to_string())?;
        let mut buf = vec![0; 256 << 10];
        let mut got = 0;
        loop {
            let n = read(&mut buf)?;
            if n == 0 {
                break;
            }
            let part = buf.get(..n).ok_or("the program they come from says that it handed over more than was asked for")?;
            self.left = self.left.checked_sub(n as u64).ok_or_else(|| self.too_much())?;
            f.write_all(part).map_err(|e| e.to_string())?;
            got += n as u64;
        }
        // A part of a file must never look like the whole.
        if v.size.is_some_and(|s| got < s) {
            return Err(format!("the program they come from stopped in the middle of “{}”", v.path.last().expect("a name")));
        }
        if let Some(t) = v.mtime_ms {
            let _ = f.set_modified(UNIX_EPOCH + Duration::from_millis(t as u64));
        }
        Ok(())
    }

    /// The contents, from `write`, which makes the file itself at that path.
    pub fn written(&mut self, v: &Virtual, write: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
        let path = self.place(v).map_err(|e| e.to_string())?;
        write(&path)?;
        let size = fs::metadata(&path).map_err(|e| e.to_string())?.len();
        self.left = self.left.checked_sub(size).ok_or_else(|| self.too_much())?;
        Ok(())
    }

    /// What to send, and what holds it until it is sent.
    pub fn finish(self) -> (Vec<PathBuf>, Folder) {
        (self.top, self.folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, flags: u32, attributes: u32, size: u64) -> Vec<u8> {
        let mut e = vec![0; ENTRY];
        e[..4].copy_from_slice(&flags.to_le_bytes());
        e[36..40].copy_from_slice(&attributes.to_le_bytes());
        // 2023-11-14 22:13:20 UTC
        e[56..64].copy_from_slice(&((1_700_000_000_000 + EPOCH_MS) as u64 * 10_000).to_le_bytes());
        e[64..68].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
        e[68..72].copy_from_slice(&(size as u32).to_le_bytes());
        for (i, u) in name.encode_utf16().enumerate() {
            e[72 + 2 * i..74 + 2 * i].copy_from_slice(&u.to_le_bytes());
        }
        e
    }

    fn group(all: &[Vec<u8>]) -> Vec<u8> {
        [&(all.len() as u32).to_le_bytes()[..], &all.concat(), &[0; 7]].concat()
    }

    fn file(path: &str, size: Option<u64>) -> Virtual {
        Virtual { index: 0, path: path.split('/').map(String::from).collect(), is_dir: false, size, mtime_ms: None }
    }

    /// Hands out `data` in pieces.
    fn from(data: &[u8]) -> impl FnMut(&mut [u8]) -> Result<usize, String> + '_ {
        let mut left = data;
        move |buf| {
            let n = left.len().min(buf.len()).min(3);
            buf[..n].copy_from_slice(&left[..n]);
            left = &left[n..];
            Ok(n)
        }
    }

    #[test]
    fn what_a_program_describes() {
        let l = Limits { max_total_bytes: 100, max_files: 4 };
        let all = group(&[entry("Re: plan.msg", 0, 0, 0), entry("Re: plan.msg:Zone.Identifier", 0, 0, 0), entry("zip\\Bücher", FD_ATTRIBUTES, DIRECTORY, 0), entry("zip\\Bücher\\a.txt", FD_FILESIZE | FD_WRITESTIME, 0, 5 << 32 | 7)]);
        let got = entries(&all, &l).unwrap();
        assert_eq!(got[0], file("Re_ plan.msg", None));
        assert_eq!(got[1], Virtual { index: 2, is_dir: true, ..file("zip/Bücher", None) }, "the mark isn't a file");
        assert_eq!(got[2], Virtual { index: 3, mtime_ms: Some(1_700_000_000_000), ..file("zip/Bücher/a.txt", Some(5 << 32 | 7)) });
        for (what, b) in [
            ("cut off", all[..all.len() - 8].to_vec()),
            ("nothing", vec![1, 0]),
            ("many", group(&vec![entry("a", 0, 0, 0); 5])),
            ("out of its folder", group(&[entry("..\\a", 0, 0, 0)])),
            ("anywhere", group(&[entry("C:\\a", 0, 0, 0)])),
            ("no name", group(&[entry("", 0, 0, 0)])),
        ] {
            assert!(entries(&b, &l).is_err(), "{what}");
        }
    }

    #[test]
    fn files_are_written_and_go_again() {
        let mut s = Store::new(Limits { max_total_bytes: 20, max_files: 10 }).unwrap();
        s.file(&file("Plan.msg", None), from(b"first")).unwrap();
        s.file(&file("plan.msg", Some(6)), from(b"second")).unwrap();
        s.folder(&Virtual { is_dir: true, ..file("zip", None) }).unwrap();
        s.file(&Virtual { mtime_ms: Some(1_700_000_000_000), ..file("zip/a/b.txt", None) }, from(b"")).unwrap();
        s.written(&file("mail", None), |p| fs::write(p, b"123").map_err(|e| e.to_string())).unwrap();
        assert_eq!(s.file(&file("big", None), from(b"1234567")), Err("more than 20 bytes".into()));
        assert!(s.file(&file("known", Some(30)), |_| panic!("not even asked for")).is_err());
        let (top, folder) = s.finish();
        let names: Vec<_> = top.iter().map(|p| p.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["Plan.msg", "plan (2).msg", "zip", "mail", "big"]);
        assert_eq!(fs::read(&top[1]).unwrap(), b"second");
        let time = fs::metadata(top[2].join("a/b.txt")).unwrap().modified().unwrap();
        assert_eq!(time.duration_since(UNIX_EPOCH).unwrap().as_secs(), 1_700_000_000);
        let dir = folder.dir.clone();
        drop(folder);
        assert!(!dir.exists() && !lock_of(&dir).exists());
    }

    #[test]
    fn a_part_never_looks_like_the_whole() {
        let mut s = Store::new(Limits { max_total_bytes: 20, max_files: 10 }).unwrap();
        assert_eq!(s.file(&file("short", Some(2)), from(b"1")), Err("the program they come from stopped in the middle of “short”".into()));
        s.file(&file("longer than announced", Some(2)), from(b"123")).unwrap();
        assert!(s.file(&file("wrong", None), |b| Ok(b.len() + 1)).is_err(), "more than the buffer holds");
    }

    #[test]
    fn what_was_left_is_deleted_and_what_is_in_use_is_not() {
        let base = std::env::temp_dir().join(format!("glide-drops-test-{}", std::process::id()));
        let used = Folder::below(&base).unwrap();
        fs::write(used.dir.join("a"), b"a").unwrap();
        for left in ["1-0", "2-0", "mine"] {
            fs::create_dir_all(base.join(left).join("deep")).unwrap();
        }
        for lock in ["1-0", "3-0", "mine"] {
            fs::write(lock_of(&base.join(lock)), b"").unwrap();
        }
        clean(&base);
        #[cfg(unix)]
        {
            let link = base.with_extension("link");
            std::os::unix::fs::symlink(&base, &link).unwrap();
            assert!(Folder::below(&link).is_err());
            fs::write(lock_of(&base.join("4-0")), b"").unwrap();
            clean(&link);
            fs::remove_file(link).unwrap();
            fs::remove_file(lock_of(&base.join("4-0"))).expect("nothing is deleted through a link");
        }
        let mut there: Vec<_> = fs::read_dir(&base).unwrap().map(|e| e.unwrap().path()).collect();
        there.sort();
        let mut stays = vec![base.join("2-0"), base.join("mine"), lock_of(&base.join("mine")), used.dir.clone(), lock_of(&used.dir)];
        stays.sort();
        assert_eq!(there, stays, "without a lock file, or with another name, it isn't ours");
        drop(used);
        fs::remove_dir_all(&base).unwrap();
    }
}

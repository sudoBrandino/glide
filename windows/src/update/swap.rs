//! Exchanges the files of an installed Glide (Windows), so that whatever stops it, the folder ends up
//! with all old or all new files (docs/design/UPDATES.md, "Stopped half way").
//!
//! In the installed folder, `.update` has: `new\` the unpacked files, `old\` copies of the installed
//! ones, `run\Glide.exe` the copy that does the work, and `job.json`, the note about how far it got.
//! What is really there is told by the files' hashes, never by the note alone.
//!
//! Every file is put in place with one rename, so a name always has a whole file, and nothing needs
//! room on the disk once the exchange has begun.

use super::list::{self, Member};
use super::memory::Memory;
use super::proof::Standing;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const FOLDER: &str = ".update";
const JOB: &str = "job.json";
const LIST: &str = "glide-update.txt";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Everything is prepared, nothing is exchanged.
    Ready,
    Swapping,
    /// The new files are there. The new version still has to prove itself.
    Proving,
    /// Putting the old files back.
    Back,
    /// Over: the new version runs well, or (`Job::why`) the old one is back.
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub name: String,
    /// SHA-256 in hex. None: the old version had no such file.
    pub old: Option<String>,
    pub new: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub phase: Phase,
    /// The version before, and the new one.
    pub from: String,
    pub to: String,
    pub files: Vec<File>,
    pub before: Standing,
    /// How Glide is started afterwards.
    pub args: Vec<String>,
    /// The computer that asked for the update, and its key. None: somebody here.
    pub by: Option<String>,
    #[serde(default)]
    pub by_key: Option<String>,
    /// Why the new version isn't kept.
    pub why: Option<String>,
    /// Then: where the old one is.
    #[serde(default)]
    pub old: OldOne,
}

/// The old version, after the new one didn't run well.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OldOne {
    #[default]
    Back,
    /// Not all of its files could be put back yet. The way back stays, and Glide tries again when it
    /// starts and when somebody signs in.
    Later,
    /// Its copies are damaged or gone.
    Gone,
}

/// What the installed folder has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Old,
    New,
    /// Some old, some new, some missing or damaged.
    Mixed,
    /// Somebody installed another version since. It is theirs now, and nothing here touches it any more.
    Foreign,
}

/// Called before every change; an error stops there, as a power cut would. For the tests.
pub type Stop<'a> = &'a dyn Fn(&str) -> io::Result<()>;

pub fn go(_: &str) -> io::Result<()> {
    Ok(())
}

pub struct Place {
    /// The installed folder.
    dir: PathBuf,
    access: Access,
}

/// Who may do what with the files, which only the system knows.
#[derive(Clone, Copy)]
pub struct Access {
    /// Does this folder belong to the user Glide runs as?
    pub mine: fn(&Path) -> bool,
    /// Creates a folder nobody else can use.
    pub private: fn(&Path) -> io::Result<()>,
    /// Gives a file (first) the access rights of another: a file that is moved out of the working
    /// folder keeps the ones it had there.
    pub like: fn(&Path, &Path) -> io::Result<()>,
}

/// A link (on Windows also a junction): never followed.
fn is_link(path: &Path) -> bool {
    let Ok(m) = fs::symlink_metadata(path) else { return false };
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x400 != 0 {
        return true; // FILE_ATTRIBUTE_REPARSE_POINT
    }
    m.file_type().is_symlink()
}

impl Job {
    /// Only what `prepare` could have written: the note names files that get moved and removed.
    fn sound(&self) -> bool {
        let release = |v: &str| super::version::Version::parse(v).is_some();
        let twice = |i: usize| self.files[..i].iter().any(|o| o.name.eq_ignore_ascii_case(&self.files[i].name));
        let file = |f: &File| list::member_name(&f.name) && list::hash(&f.new).is_some() && f.old.as_ref().is_none_or(|h| list::hash(h).is_some());
        release(&self.from) && release(&self.to) && self.files.iter().enumerate().all(|(i, f)| file(f) && !twice(i))
    }
}

fn hash(path: &Path) -> io::Result<Option<String>> {
    match fs::File::open(path) {
        Ok(f) => hash_file(&f).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn hash_file(mut f: &fs::File) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match io::Read::read(&mut f, &mut buf)? {
            0 => return Ok(crate::util::hex(&h.finalize())),
            n => h.update(&buf[..n]),
        }
    }
}

/// Open for reading, and on Windows nobody can change it meanwhile.
fn open_fixed(path: &Path) -> io::Result<fs::File> {
    let mut o = fs::File::options();
    o.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1); // FILE_SHARE_READ
    o.open(path)
}

/// A new file, on the disk when this returns.
fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = fs::File::options().write(true).create_new(true).open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    write(to, &fs::read(from)?)
}

impl Place {
    pub fn new(dir: &Path, access: Access) -> Place {
        Place { dir: dir.to_path_buf(), access }
    }

    pub fn work(&self) -> PathBuf {
        self.dir.join(FOLDER)
    }

    /// The copy of the old version that does the exchange.
    pub fn helper(&self) -> PathBuf {
        self.work().join("run").join("Glide.exe")
    }

    /// The working folder is there, and is another user's: they may have an update that isn't over.
    pub fn others(&self) -> bool {
        let work = self.work();
        !is_link(&work) && work.exists() && !(self.access.mine)(&work)
    }

    /// The note, if it is ours and makes sense. None: nothing to finish (`clear` tidies up). An error:
    /// it can't be told right now.
    pub fn read(&self) -> io::Result<Option<Job>> {
        let work = self.work();
        if is_link(&work) || !(self.access.mine)(&work) {
            return Ok(None);
        }
        let text = match fs::read(work.join(JOB)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            r => r?,
        };
        Ok(serde_json::from_slice(&text).ok().filter(Job::sound))
    }

    pub fn job(&self) -> Option<Job> {
        self.read().ok().flatten()
    }

    /// The helper, if it is the old version's program: checked, and nobody can change it as long as the
    /// file is held. If it is gone or something else, it is made again from the old version's copy.
    pub fn checked_helper(&self, job: &Job) -> io::Result<fs::File> {
        let old = job.files.iter().find(|f| f.name == "Glide.exe").and_then(|f| f.old.as_ref()).ok_or_else(|| io::Error::other("there was no Glide.exe"))?;
        let check = || -> io::Result<fs::File> {
            let f = open_fixed(&self.helper())?;
            if hash_file(&f)? == *old { Ok(f) } else { Err(io::Error::other("the helper isn't the old Glide.exe")) }
        };
        if let Ok(f) = check() {
            return Ok(f);
        }
        let copies = [self.work().join("old").join("Glide.exe"), self.dir.join("Glide.exe")];
        let from = copies.iter().find(|p| hash(p).is_ok_and(|h| h.as_ref() == Some(old))).ok_or_else(|| io::Error::other("no copy of the old Glide.exe is left"))?;
        fs::create_dir_all(self.work().join("run"))?;
        gone(fs::remove_file(self.helper()))?;
        copy(from, &self.helper())?;
        check()
    }

    fn save(&self, job: &Job) -> io::Result<()> {
        let tmp = self.work().join("job.tmp");
        let _ = fs::remove_file(&tmp);
        write(&tmp, &serde_json::to_vec_pretty(job)?)?;
        fs::rename(&tmp, self.work().join(JOB))
    }

    fn phase(&self, job: &mut Job, p: Phase, stop: Stop) -> io::Result<()> {
        job.phase = p;
        stop("job")?;
        self.save(job)
    }

    /// Fills the working folder: this user's alone. Nothing installed changes. `list`: the signed
    /// text, for the helper; `files`: checked already (`zip::take`).
    pub fn prepare(&self, list: &str, files: &[(Member, Vec<u8>)], job: Job, stop: Stop) -> io::Result<Job> {
        if self.others() {
            return Err(io::Error::other("another user of this computer has an update here that isn't finished"));
        }
        self.clear()?;
        stop("folder")?;
        (self.access.private)(&self.work())?;
        for d in ["new", "old", "run"] {
            fs::create_dir(self.work().join(d))?;
        }
        let mut job = Job { files: Vec::new(), ..job };
        for (m, data) in files {
            stop("new file")?;
            write(&self.work().join("new").join(&m.name), data)?;
            let here = self.dir.join(&m.name);
            let old = hash(&here)?;
            if old.is_some() {
                stop("old file")?;
                copy(&here, &self.work().join("old").join(&m.name))?;
            }
            job.files.push(File { name: m.name.clone(), old, new: crate::util::hex(&m.sha256) });
        }
        stop("list")?;
        write(&self.work().join(LIST), list.as_bytes())?;
        stop("helper")?;
        copy(&self.dir.join("Glide.exe"), &self.helper())?;
        self.phase(&mut job, Phase::Ready, stop)?;
        self.ready(&job)?;
        Ok(job)
    }

    /// Is what the note names what the project signed? The helper asks before it does anything.
    pub fn signed(&self, job: &Job, keys: &list::Keys, memory: &Memory) -> Result<(), String> {
        let text = list::read_file(&self.work().join(LIST), keys).map_err(|e| format!("the signed list is gone: {e}"))?;
        let l = list::open(&text, &keys.without(&memory.withdrawn)).map_err(|e| format!("the signed list can't be used: {e}"))?;
        // A prepared update can wait for a session to end, or survive a restart. Apply the
        // same freshness checks as detection, with the latest settings from disk.
        let seen = memory.seen.get(&l.key).cloned().unwrap_or_default();
        if l.version != job.to || !list::newer(&l, &job.from, &seen, super::now()).map_err(|e| e.to_string())? {
            return Err(format!("the signed list is for {}", l.version));
        }
        if job.by.is_some() && !memory.from_viewers() {
            return Err("updates from other computers are turned off".into());
        }
        let d = l.windows().ok_or("the signed list has nothing for Windows")?;
        let same = d.contents.len() == job.files.len() && d.contents.iter().zip(&job.files).all(|(m, f)| m.name == f.name && crate::util::hex(&m.sha256) == f.new);
        if same { Ok(()) } else { Err("the note names other files than the signed list".into()) }
    }

    /// Checks once more, right before the exchange, that what will be installed is what the
    /// signed list names (`job.files[..].new` comes from there) and that the way back is there.
    pub fn ready(&self, job: &Job) -> io::Result<()> {
        for f in &job.files {
            let (new, old, here) = (hash(&self.work().join("new").join(&f.name))?, hash(&self.work().join("old").join(&f.name))?, hash(&self.dir.join(&f.name))?);
            if new.as_ref() != Some(&f.new) || old != f.old || here != f.old {
                return Err(io::Error::other(format!("{} changed in the meantime", f.name)));
            }
        }
        Ok(())
    }

    /// Puts the new files in place. After an error, `undo`.
    pub fn swap(&self, job: &mut Job, stop: Stop) -> io::Result<()> {
        self.ready(job)?;
        self.phase(job, Phase::Swapping, stop)?;
        for f in &job.files {
            let (new, here) = (self.work().join("new").join(&f.name), self.dir.join(&f.name));
            let model = if f.old.is_some() { here.clone() } else { self.dir.join("Glide.exe") };
            (self.access.like)(&new, &model)?;
            stop("swap")?;
            fs::rename(new, here)?;
        }
        self.phase(job, Phase::Proving, stop)
    }

    /// The old version's files that are neither installed nor in `old\` as they were. Empty: there is a
    /// way back.
    pub fn lost(&self, job: &Job) -> io::Result<Vec<String>> {
        let mut lost = Vec::new();
        for f in job.files.iter().filter(|f| f.old.is_some()) {
            if hash(&self.dir.join(&f.name))? != f.old && hash(&self.work().join("old").join(&f.name))? != f.old {
                lost.push(f.name.clone());
            }
        }
        Ok(lost)
    }

    /// Puts the old files back. Can be repeated after it was stopped. Changes nothing if one of the
    /// old files isn't what it was, or if somebody installed another version.
    pub fn undo(&self, job: &mut Job, why: &str, stop: Stop) -> io::Result<()> {
        if self.found(job)? == Found::Foreign {
            return Err(foreign());
        }
        if let Some(name) = self.lost(job)?.first() {
            return Err(io::Error::other(format!("the old {name} can't be put back")));
        }
        job.why = Some(why.into());
        self.phase(job, Phase::Back, stop)?;
        for f in &job.files {
            let here = self.dir.join(&f.name);
            let now = hash(&here)?;
            if now == f.old {
                continue;
            }
            // Neither of the two: damaged, or somebody is installing another version right now.
            if now.is_some_and(|h| h != f.new) && self.found(job)? == Found::Foreign {
                return Err(foreign());
            }
            stop("back")?;
            if f.old.is_some() {
                let old = self.work().join("old").join(&f.name);
                // Better with other rights than not at all.
                let _ = (self.access.like)(&old, &here);
                fs::rename(old, here)?;
            } else {
                gone(fs::remove_file(here))?;
            }
        }
        if self.found(job)? != Found::Old {
            return Err(io::Error::other("the old files are not all back"));
        }
        job.old = OldOne::Back;
        self.phase(job, Phase::Done, stop)
    }

    /// The old files couldn't be put back. If their copies are still good, the way back stays for the
    /// next try; if not, this is the end.
    pub fn stuck(&self, job: &mut Job, why: &str) -> io::Result<()> {
        job.why = Some(why.into());
        // Can't be told: then not now.
        job.old = if self.lost(job).is_ok_and(|l| !l.is_empty()) { OldOne::Gone } else { OldOne::Later };
        let phase = if job.old == OldOne::Gone { Phase::Done } else { Phase::Back };
        self.phase(job, phase, &go)
    }

    /// Writes the note as it is now.
    pub fn note(&self, job: &Job) -> io::Result<()> {
        self.save(job)
    }

    /// It ended without an exchange: nothing more to do about it.
    pub fn give_up(&self, job: &mut Job, why: &str) -> io::Result<()> {
        job.why = Some(why.into());
        self.phase(job, Phase::Done, &go)
    }

    /// The new version runs well.
    pub fn keep(&self, job: &mut Job, stop: Stop) -> io::Result<()> {
        if self.found(job)? != Found::New {
            return Err(io::Error::other("the new files are not all there"));
        }
        job.why = None;
        self.phase(job, Phase::Done, stop)
    }

    pub fn found(&self, job: &Job) -> io::Result<Found> {
        let (mut old, mut new, mut foreign) = (true, true, false);
        for f in &job.files {
            let h = hash(&self.dir.join(&f.name))?;
            let (is_old, is_new) = (h == f.old, h.as_ref() == Some(&f.new));
            old &= is_old;
            new &= is_new;
            foreign |= h.is_some() && !is_old && !is_new;
        }
        // A file alone may be damaged, or somebody's own. Another version says which one it is.
        foreign = foreign && super::version_of(&self.dir.join("Glide.exe")).is_some_and(|v| v != job.from && v != job.to);
        Ok(if foreign { Found::Foreign } else if new { Found::New } else if old { Found::Old } else { Found::Mixed })
    }

    /// Removes the working folder. Not while it has the only way back: until the new version has proved
    /// itself, or the old one is there again.
    pub fn clear(&self) -> io::Result<()> {
        if is_link(&self.work()) {
            // The link alone, never what it points to.
            return gone(fs::remove_dir(self.work()).or_else(|_| fs::remove_file(self.work())));
        }
        if self.others() {
            return Err(io::Error::other("the folder is another user's"));
        }
        if let Some(j) = self.read()? {
            if !matches!(j.phase, Phase::Ready | Phase::Done) && matches!(self.found(&j)?, Found::New | Found::Mixed) {
                return Err(io::Error::other("the last update isn't over"));
            }
        }
        // The note last: without it nobody knows what the rest is.
        for d in ["new", "old", "run"] {
            gone(fs::remove_dir_all(self.work().join(d)))?;
        }
        gone(fs::remove_dir_all(self.work()))
    }
}

fn foreign() -> io::Error {
    io::Error::other("another version was installed meanwhile")
}

fn gone(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// What to do about a note found when nobody is working on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    /// Nothing was exchanged, or all is over: tidy up.
    Clear,
    /// All new files are there: the new version has to prove itself, or the old one comes back.
    Prove,
    /// Put the old files back.
    Undo,
}

pub fn resume(phase: Phase, found: Found) -> Resume {
    match (phase, found) {
        (Phase::Ready | Phase::Done, _) | (_, Found::Foreign) => Resume::Clear,
        (Phase::Swapping | Phase::Proving, Found::New) => Resume::Prove,
        _ => Resume::Undo,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::program;
    use super::*;
    use std::cell::Cell;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const OLD: [(&str, &[u8]); 3] = [("Glide.exe", b"old app"), ("glide-host.exe", b"old forwarder"), ("README.txt", b"same")];
    /// One file changes, one doesn't, one is new; the old forwarder isn't in it any more.
    const NEW: [(&str, &[u8]); 3] = [("glide-new.exe", b"added"), ("Glide.exe", b"new app"), ("README.txt", b"same")];

    fn installed(name: &str) -> Dir {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = Dir(std::env::temp_dir().join(format!("glide-swap-{name}-{}-{n}", std::process::id())));
        fs::create_dir_all(&d.0).unwrap();
        for (n, b) in OLD {
            fs::write(d.0.join(n), b).unwrap();
        }
        fs::write(d.0.join("app.log"), b"the user's").unwrap();
        d
    }

    fn files() -> Vec<(Member, Vec<u8>)> {
        NEW.iter().map(|(n, b)| (super::super::zip::tests::member(n, b), b.to_vec())).collect()
    }

    fn job() -> Job {
        Job { phase: Phase::Ready, from: "1.0.0".into(), to: "1.1.0".into(), files: vec![], before: Standing::default(), args: vec!["--background".into()], by: None, by_key: None, why: None, old: OldOne::Back }
    }

    fn state(d: &Dir) -> Vec<(String, Vec<u8>)> {
        let mut v: Vec<_> = fs::read_dir(&d.0).unwrap().map(|e| e.unwrap()).filter(|e| e.file_name() != FOLDER).map(|e| (e.file_name().into_string().unwrap(), fs::read(e.path()).unwrap())).collect();
        v.sort();
        v
    }

    fn whole(d: &Dir) -> Found {
        let has = |list: &[(&str, &[u8])]| list.iter().all(|(n, b)| fs::read(d.0.join(n)).is_ok_and(|x| x == *b));
        assert_eq!(fs::read(d.0.join("app.log")).unwrap(), b"the user's");
        match (has(&OLD) && !d.0.join("glide-new.exe").exists(), has(&NEW)) {
            (true, false) => Found::Old,
            (false, true) => Found::New,
            _ => Found::Mixed,
        }
    }

    const YES: Access = Access { mine: |_| true, private: |p| fs::create_dir(p), like: |_, _| Ok(()) };

    #[test]
    fn without_keys_the_job_and_reply_omit_both_digests() {
        let d = installed("no keys");
        let dir = d.0.join("settings");
        let mut j = job();
        j.before.check_signers(Some(&dir), Some(&dir));
        assert!(!serde_json::to_string(&j).unwrap().contains("mldsa65"));
        assert!(!serde_json::to_string(&j.before).unwrap().contains("mldsa65"));
        assert!(!dir.exists());
    }

    #[test]
    fn recovery_keeps_the_old_viewer_signing_requirement_without_a_listener() {
        let d = installed("viewer");
        let p = Place::new(&d.0, YES);
        // A job from before the capability field still requires its saved hash.
        let j: Job = serde_json::from_str(r#"{"phase":"ready","from":"1.0.0","to":"1.1.0","files":[],"args":[],
            "before":{"viewer_mldsa65":"viewer"}}"#).unwrap();
        let mut j = p.prepare("list", &files(), j, &go).unwrap();
        p.swap(&mut j, &go).unwrap();
        let mut recovered = p.job().unwrap();
        let now = Standing { version: recovered.to.clone(), checks_signing_keys: true, ..Default::default() };
        let why = super::super::proof::wrong(&recovered.before, &now, &recovered.to).unwrap();
        assert!(why.contains("viewer"));
        p.undo(&mut recovered, &why, &go).unwrap();
        assert_eq!(whole(&d), Found::Old);
        assert_eq!(p.job().unwrap().why, Some(why));
    }

    #[test]
    fn there_and_back() {
        let d = installed("both");
        let start = state(&d);
        let p = Place::new(&d.0, YES);
        let mut j = p.prepare("list", &files(), job(), &go).unwrap();
        assert_eq!(state(&d), start, "nothing installed changes while it is prepared");
        assert_eq!(fs::read(p.helper()).unwrap(), b"old app");
        p.swap(&mut j, &go).unwrap();
        assert_eq!((whole(&d), p.found(&j).unwrap(), p.job().unwrap().phase), (Found::New, Found::New, Phase::Proving));
        p.undo(&mut j, "it didn't start", &go).unwrap();
        assert_eq!(state(&d), start);
        assert_eq!(p.job().unwrap(), j);
        assert_eq!((j.phase, j.why.as_deref()), (Phase::Done, Some("it didn't start")));
        p.clear().unwrap();
        assert!(!p.work().exists());

        let mut j = p.prepare("list", &files(), job(), &go).unwrap();
        p.swap(&mut j, &go).unwrap();
        p.keep(&mut j, &go).unwrap();
        p.clear().unwrap();
        assert_eq!(whole(&d), Found::New);
        assert_eq!(state(&d).len(), 5, "files of an older version stay: {:?}", state(&d));
    }

    /// Stopped before the n-th change, for every n, and again while it is being repaired: all old or
    /// all new, never a mix.
    #[test]
    fn stopped_anywhere() {
        let at = |n: u32| {
            let left = Cell::new(n);
            move |_: &str| {
                left.set(left.get().wrapping_sub(1));
                if left.get() == u32::MAX { Err(io::Error::other("power cut")) } else { Ok(()) }
            }
        };
        let update = |d: &Dir, stop: Stop| -> io::Result<()> {
            let p = Place::new(&d.0, YES);
            let mut j = p.prepare("list", &files(), job(), stop)?;
            p.swap(&mut j, stop)
        };
        // What the next start does; `good`: the new version proves itself.
        let repair = |d: &Dir, good: bool, stop: Stop| -> io::Result<()> {
            let p = Place::new(&d.0, YES);
            let Some(mut j) = p.job() else { return p.clear() };
            match resume(j.phase, p.found(&j)?) {
                Resume::Clear => {}
                Resume::Prove if good => p.keep(&mut j, stop)?,
                Resume::Prove | Resume::Undo => p.undo(&mut j, "stopped", stop)?,
            }
            p.clear()
        };
        let (mut n, mut finished, mut mixed) = (0, false, 0);
        while !finished {
            for good in [true, false] {
                let mut again = 0;
                loop {
                    let d = installed("cut");
                    finished = update(&d, &at(n)).is_ok();
                    mixed += u32::from(whole(&d) == Found::Mixed);
                    let whole_repair = repair(&d, good, &at(again)).is_ok();
                    if !whole_repair {
                        // Once more, soon.
                        if repair(&d, good, &at(again / 2)).is_err() {
                            repair(&d, good, &go).unwrap();
                        }
                    }
                    let end = whole(&d);
                    assert!(end == Found::Old || (good && end == Found::New), "stopped at {n}, repair at {again}, good {good}: {end:?}");
                    assert!(!Place::new(&d.0, YES).work().exists());
                    if whole_repair {
                        break;
                    }
                    again += 1;
                }
            }
            n += 1;
        }
        assert!(n > 10 && mixed > 0, "{n} stops, {mixed} of them between two files");
    }

    #[test]
    fn changed_files_are_not_installed() {
        for spoil in ["new/Glide.exe", "old/Glide.exe"] {
            let d = installed("spoil");
            let p = Place::new(&d.0, YES);
            let mut j = p.prepare("list", &files(), job(), &go).unwrap();
            fs::write(p.work().join(spoil), b"something else").unwrap();
            assert!(p.swap(&mut j, &go).unwrap_err().to_string().contains("Glide.exe changed"), "{spoil}");
            assert_eq!(whole(&d), Found::Old);
        }
        // Somebody else updated Glide meanwhile.
        let d = installed("other");
        let p = Place::new(&d.0, YES);
        let mut j = p.prepare("list", &files(), job(), &go).unwrap();
        fs::write(d.0.join("Glide.exe"), b"by hand").unwrap();
        assert!(p.swap(&mut j, &go).is_err());
        assert_eq!(fs::read(d.0.join("Glide.exe")).unwrap(), b"by hand");
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_folder_is_removed_not_followed() {
        let d = installed("link");
        let elsewhere = installed("elsewhere");
        for n in ["new", "old", "run"] {
            fs::create_dir(elsewhere.0.join(n)).unwrap();
            fs::write(elsewhere.0.join(n).join("precious"), b"keep").unwrap();
        }
        fs::write(elsewhere.0.join(JOB), serde_json::to_vec(&job()).unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere.0, d.0.join(FOLDER)).unwrap();
        let p = Place::new(&d.0, YES);
        assert_eq!(p.job(), None, "the note behind a link is somebody else's");
        p.clear().unwrap();
        assert!(!d.0.join(FOLDER).is_symlink());
        std::os::unix::fs::symlink(&elsewhere.0, d.0.join(FOLDER)).unwrap();
        p.prepare("list", &files(), job(), &go).unwrap();
        assert!(!d.0.join(FOLDER).is_symlink());
        assert_eq!(whole(&elsewhere), Found::Old);
        for n in ["new", "old", "run"] {
            assert_eq!(fs::read(elsewhere.0.join(n).join("precious")).unwrap(), b"keep");
        }
    }

    #[test]
    fn a_strange_note_is_not_followed() {
        let d = installed("note");
        let p = Place::new(&d.0, YES);
        let good = p.prepare("list", &files(), job(), &go).unwrap();
        assert_eq!(p.job(), Some(good.clone()));
        assert_eq!(Place::new(&d.0, Access { mine: |_| false, ..YES }).job(), None, "another user's folder");
        let spoil: [fn(&mut Job); 7] = [
            |j| j.files[0].name = "../app.log".into(),
            |j| j.files[0].name = "C:\\x".into(),
            |j| j.files[0].name = "/etc/x".into(),
            |j| j.files[0].name = "GLIDE.exe".into(),
            |j| j.files[0].new = "x".into(),
            |j| j.files[1].old = Some("../x".into()),
            |j| j.to = "../../x".into(),
        ];
        for (i, f) in spoil.iter().enumerate() {
            let mut j = good.clone();
            f(&mut j);
            p.save(&j).unwrap();
            assert_eq!(p.job(), None, "{i}");
        }
    }

    #[test]
    fn a_spoiled_old_file_is_not_put_back() {
        let d = installed("back");
        let p = Place::new(&d.0, YES);
        let mut j = p.prepare("list", &files(), job(), &go).unwrap();
        p.swap(&mut j, &go).unwrap();
        fs::write(p.work().join("old/Glide.exe"), b"something else").unwrap();
        assert!(p.undo(&mut j, "it didn't start", &go).is_err());
        assert_eq!((whole(&d), p.job().unwrap().phase), (Found::New, Phase::Proving), "nothing was changed");
        // No later try can help.
        p.stuck(&mut j, "it didn't start").unwrap();
        assert_eq!((j.phase, j.old), (Phase::Done, OldOne::Gone));
        p.clear().unwrap();
    }

    /// Whatever goes wrong while going back, the old files stay until they are all in place again.
    #[test]
    fn the_way_back_stays() {
        let d = installed("stuck");
        let p = Place::new(&d.0, YES);
        let mut j = p.prepare("list", &files(), job(), &go).unwrap();
        p.swap(&mut j, &go).unwrap();
        assert!(p.clear().is_err(), "the new version hasn't proved itself");
        // The second file is locked.
        let n = Cell::new(0);
        let locked = |what: &str| {
            n.set(n.get() + u32::from(what == "back"));
            if n.get() == 2 { Err(io::Error::other("in use")) } else { Ok(()) }
        };
        assert!(p.undo(&mut j, "it didn't start", &locked).is_err());
        p.stuck(&mut j, "it didn't start").unwrap();
        assert_eq!((whole(&d), j.phase, j.old), (Found::Mixed, Phase::Back, OldOne::Later));
        assert!(p.clear().is_err());
        assert!(p.prepare("list", &files(), job(), &go).is_err(), "nor does another update take it away");
        // At the next start.
        let mut j = p.job().unwrap();
        assert_eq!(resume(j.phase, p.found(&j).unwrap()), Resume::Undo);
        p.undo(&mut j, "it didn't start", &go).unwrap();
        assert_eq!((whole(&d), j.phase, j.old), (Found::Old, Phase::Done, OldOne::Back));
        p.clear().unwrap();
    }

    /// Somebody installs another version while an update isn't over: it stays, whatever the phase.
    #[test]
    fn another_version_stays() {
        for phase in [Phase::Swapping, Phase::Proving, Phase::Back] {
            let d = installed("foreign");
            let p = Place::new(&d.0, YES);
            let mut j = p.prepare("list", &files(), job(), &go).unwrap();
            p.swap(&mut j, &go).unwrap();
            j.phase = phase;
            p.note(&j).unwrap();
            fs::write(d.0.join("Glide.exe"), program("1.2.0")).unwrap();
            let all = state(&d);
            assert_eq!(p.found(&j).unwrap(), Found::Foreign);
            assert_eq!(resume(phase, Found::Foreign), Resume::Clear);
            assert!(p.undo(&mut j, "it didn't start", &go).is_err() && p.keep(&mut j, &go).is_err());
            p.clear().unwrap();
            assert_eq!(state(&d), all, "{phase:?}");
        }
        // It comes while the old files are put back.
        let d = installed("race");
        let p = Place::new(&d.0, YES);
        let mut j = p.prepare("list", &files(), job(), &go).unwrap();
        p.swap(&mut j, &go).unwrap();
        let install = |what: &str| if what == "job" { fs::write(d.0.join("Glide.exe"), program("1.2.0")) } else { Ok(()) };
        assert!(p.undo(&mut j, "it didn't start", &install).is_err());
        assert_eq!(fs::read(d.0.join("Glide.exe")).unwrap(), program("1.2.0"));
        // A file that is gone is no other version.
        fs::remove_file(d.0.join("Glide.exe")).unwrap();
        assert_eq!(p.found(&j).unwrap(), Found::Mixed);
        p.undo(&mut j, "it didn't start", &go).unwrap();
        assert_eq!(whole(&d), Found::Old);
    }

    /// A program that says no other version isn't one: it is damaged, and the old one comes back.
    #[test]
    fn a_damaged_file_is_no_other_version() {
        let cut = program("1.2.0")[..40].to_vec();
        for (name, bytes) in [("Glide.exe", b"".to_vec()), ("Glide.exe", b"new apq".to_vec()), ("Glide.exe", cut), ("Glide.exe", program("1.0.0")), ("Glide.exe", program("1.1.0")), ("README.txt", b"damaged".to_vec()), ("glide-new.exe", b"damaged".to_vec())] {
            for phase in [Phase::Swapping, Phase::Proving, Phase::Back] {
                let d = installed("damaged");
                let start = state(&d);
                let p = Place::new(&d.0, YES);
                let mut j = p.prepare("list", &files(), job(), &go).unwrap();
                p.swap(&mut j, &go).unwrap();
                p.phase(&mut j, phase, &go).unwrap();
                fs::write(d.0.join(name), &bytes).unwrap();
                assert_eq!(p.found(&j).unwrap(), Found::Mixed, "{name}");
                assert_eq!(resume(phase, Found::Mixed), Resume::Undo);
                assert!(p.clear().is_err(), "the way back stays");
                assert!(p.keep(&mut j, &go).is_err());
                p.undo(&mut j, "it didn't start", &go).unwrap();
                assert_eq!((state(&d), j.phase, j.old), (start, Phase::Done, OldOne::Back), "{name}");
            }
        }
    }

    #[test]
    fn the_helper_is_the_old_version() {
        let d = installed("helper");
        let p = Place::new(&d.0, YES);
        let mut j = p.prepare("list", &files(), job(), &go).unwrap();
        p.swap(&mut j, &go).unwrap();
        for spoil in [|f: &Path| fs::write(f, b"something else"), |f: &Path| fs::remove_file(f), |f: &Path| fs::remove_dir_all(f.parent().unwrap())] {
            spoil(&p.helper()).unwrap();
            p.checked_helper(&j).unwrap();
            assert_eq!(fs::read(p.helper()).unwrap(), b"old app");
        }
        fs::write(p.helper(), b"something else").unwrap();
        fs::write(p.work().join("old/Glide.exe"), b"something else").unwrap();
        assert!(p.checked_helper(&j).is_err(), "no copy of it is left");
    }

    #[test]
    fn another_users_update_stays() {
        let d = installed("others");
        Place::new(&d.0, YES).prepare("list", &files(), job(), &go).unwrap();
        let p = Place::new(&d.0, Access { mine: |_| false, ..YES });
        assert!(p.others() && p.clear().is_err());
        assert!(p.prepare("list", &files(), job(), &go).unwrap_err().to_string().contains("another user"));
        assert!(Place::new(&d.0, YES).job().is_some());
    }

    #[test]
    fn the_helper_installs_only_what_was_signed() {
        let s = super::super::tests::Signer::new();
        let d = installed("signed");
        let p = Place::new(&d.0, YES);
        let text = String::from_utf8(s.list("1.1.0", 5, b"zip", &NEW)).unwrap();
        let good = p.prepare(&text, &files(), job(), &go).unwrap();
        let mut memory = Memory::default();
        let (l, _) = memory.take(text.as_bytes(), &s.keys, &good.from, 5).unwrap();
        assert_eq!(p.signed(&good, &s.keys, &memory), Ok(()));
        assert!(p.signed(&good, &list::Keys::default(), &memory).is_err(), "other keys");
        let mut changed = memory.clone();
        changed.seen.get_mut(&l.key).unwrap().number += 1;
        assert!(p.signed(&good, &s.keys, &changed).is_err(), "superseded while waiting");
        let withdrawn = Memory { withdrawn: vec![l.key], ..memory.clone() };
        assert!(p.signed(&good, &s.keys, &withdrawn).is_err());
        let local_only = Memory { from_viewers: Some(false), ..memory.clone() };
        assert!(p.signed(&good, &s.keys, &local_only).is_ok());
        let remote = Job { by: Some("Laptop".into()), ..good.clone() };
        assert!(p.signed(&remote, &s.keys, &local_only).is_err());
        let spoil: [fn(&mut Job); 4] = [
            |j| j.files[1].new = j.files[2].new.clone(),
            |j| drop(j.files.pop()),
            |j| j.to = "1.2.0".into(),
            |j| j.from = "1.1.0".into(),
        ];
        for (i, f) in spoil.iter().enumerate() {
            let mut j = good.clone();
            f(&mut j);
            assert!(p.signed(&j, &s.keys, &memory).is_err(), "{i}");
        }
        let older = String::from_utf8(s.list("1.0.5", 4, b"zip", &NEW)).unwrap();
        fs::write(p.work().join(LIST), older).unwrap();
        assert!(p.signed(&good, &s.keys, &memory).is_err(), "another version's list");
    }
}

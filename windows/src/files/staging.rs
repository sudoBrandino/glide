//! The hidden folder that partial files are in, and what a crash leaves there. While a transfer writes into a folder,
//! a small list in Glide's own folder says so. A process holds its list locked, so at the next start a list that isn't
//! locked is one of a process that crashed: its partial files are deleted, wherever they are.
use super::*;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Lists of folders, in Glide's own folder.
const LISTS_DIR: &str = "unfinished";
/// Held for a moment to start or end a list.
const LISTS_LOCK: &str = "lock";
/// A folder that isn't there (a drive that is unplugged) is looked for again at each start for this long.
const FORGET_AFTER: Duration = Duration::from_secs(30 * 86_400);

#[derive(serde::Serialize, serde::Deserialize)]
struct List {
    /// The partial files of that process have it in their names.
    tag: u32,
    folders: Vec<String>,
}

/// The folders that this process writes partial files for.
#[derive(Default)]
pub(super) struct Used {
    /// Glide's own folder. None: nothing is written down.
    lists: Option<PathBuf>,
    /// How many transfers go into each.
    folders: BTreeMap<String, usize>,
    /// This process's list, while there is one.
    open: Option<(PathBuf, File)>,
}

fn used() -> MutexGuard<'static, Used> {
    static USED: OnceLock<Mutex<Used>> = OnceLock::new();
    USED.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the partial files of this process from those of another one.
pub(super) fn tag() -> u32 {
    static TAG: OnceLock<u32> = OnceLock::new();
    *TAG.get_or_init(|| {
        let mut b = [0; 4];
        let _ = getrandom::fill(&mut b);
        u32::from_le_bytes(b)
    })
}

/// At the start of a process, with Glide's own folder: from now on it is written down where partial files are, and what
/// a crash left is deleted in the background (a drive can take a while to answer).
pub fn start(own: &Path) {
    let lists = own.join(LISTS_DIR);
    used().lists = Some(lists.clone());
    if lists.is_dir() {
        let _ = std::thread::Builder::new().name("glide-leftovers".into()).spawn(move || clear(&lists));
    }
}

fn lock(lists: &Path) -> io::Result<File> {
    let l = fs::OpenOptions::new().create(true).truncate(false).write(true).open(lists.join(LISTS_LOCK))?;
    l.lock()?;
    Ok(l)
}

/// Deletes what crashed processes left in the folders of their lists, and the lists.
fn clear(lists: &Path) {
    let old: Vec<(PathBuf, File)> = {
        let Ok(_lock) = lock(lists) else { return };
        let Ok(rd) = fs::read_dir(lists) else { return };
        let ours = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json"));
        ours.filter_map(|p| File::open(&p).ok().filter(|f| f.try_lock().is_ok()).map(|f| (p, f))).collect()
    };
    for (p, f) in old {
        let list: Option<List> = serde_json::from_reader(&f).ok();
        let written = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        // Each is asked: `all` would stop at the first that isn't there.
        let gone = list.map_or(0, |l| l.folders.iter().filter(|d| !clear_folder(Path::new(d), l.tag)).count());
        if gone == 0 || written.is_none_or(|t| t > FORGET_AFTER) {
            drop(f); // Windows deletes no open file
            let _ = fs::remove_file(&p);
        }
    }
}

/// False: the folder isn't there now.
fn clear_folder(root: &Path, tag: u32) -> bool {
    if !root.is_dir() {
        return false;
    }
    sweep(root, &|name, _| part_tag(name) == Some(tag));
    true
}

/// The process that a partial file belongs to. None: made before there were tags, or not ours.
fn part_tag(name: &str) -> Option<u32> {
    let random = is_part_name(name).then(|| name.split('-').nth(3)).flatten()?;
    u32::from_str_radix(random.get(..8)?, 16).ok()
}

impl Used {
    fn begin(&mut self, folder: &str) {
        *self.folders.entry(folder.into()).or_default() += 1;
        if self.folders[folder] == 1 {
            self.write();
        }
    }

    fn end(&mut self, folder: &str) {
        let Some(n) = self.folders.get_mut(folder) else { return };
        *n -= 1;
        if *n == 0 {
            self.folders.remove(folder);
            self.write();
        }
    }

    fn write(&mut self) {
        if let Err(e) = self.try_write() {
            eprintln!("files: can't write down where partial files are: {}", e.kind());
        }
    }

    fn try_write(&mut self) -> io::Result<()> {
        use std::io::{Seek, Write};
        let Some(lists) = &self.lists else { return Ok(()) };
        if self.folders.is_empty() {
            if let Some((p, f)) = self.open.take() {
                let _lock = lock(lists)?;
                drop(f); // Windows deletes no open file
                fs::remove_file(p)?;
            }
            return Ok(());
        }
        if self.open.is_none() {
            folder_builder().recursive(true).create(lists)?;
            let _lock = lock(lists)?;
            let p = lists.join(format!("{}-{:08x}.json", std::process::id(), tag()));
            let f = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&p)?;
            f.try_lock()?;
            self.open = Some((p, f));
        }
        let text = serde_json::to_vec(&List { tag: tag(), folders: self.folders.keys().cloned().collect() })?;
        let (_, f) = self.open.as_mut().unwrap();
        f.rewind()?;
        f.write_all(&text)?;
        f.set_len(text.len() as u64)?;
        f.sync_data()
    }
}

/// The staging folder of one transfer.
pub(super) struct Staging {
    root: PathBuf,
    /// What was written down for it.
    noted: Option<String>,
}

impl Staging {
    pub fn new(root: &Path) -> Staging {
        Staging { root: root.to_path_buf(), noted: None }
    }

    /// Creates the temp file for file `index` of transfer `id`. The random part of its name keeps a leftover from a
    /// crashed session (transfer ids restart every session) from blocking it.
    pub fn part(&mut self, id: u32, index: u32) -> io::Result<(PathBuf, File)> {
        if self.noted.is_none() {
            // `root` can be a path through an open folder, which means nothing later. A path that isn't text isn't
            // written down: what a crash leaves there goes with the next transfer into that folder.
            if let Some(real) = fs::canonicalize(&self.root).ok().and_then(|p| Some(p.to_str()?.to_string())) {
                used().begin(&real);
                self.noted = Some(real);
            }
        }
        // Twice: another transfer's cleanup may remove the (empty) folder in between.
        match create_part(&ensure_staging(&self.root)?, id, index) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => create_part(&ensure_staging(&self.root)?, id, index),
            r => r,
        }
    }

    /// Nothing of this transfer is in the folder any more, so it goes, unless something else is in it. Not after each
    /// file: OneDrive and the like would see it come and go a thousand times.
    pub fn done(&mut self) {
        remove_staging_if_empty(&self.root);
        if let Some(n) = self.noted.take() {
            used().end(&n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Seek;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("glide-left-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::canonicalize(d).unwrap()
    }

    #[test]
    fn what_a_crash_left_goes_at_the_next_start() {
        let d = dir("crash");
        let lists = d.join(LISTS_DIR);
        let text = |p: &Path| p.to_str().unwrap().to_string();
        let part = |root: &str, tag: u32| {
            let s = d.join(root).join(STAGING_DIR);
            fs::create_dir_all(&s).unwrap();
            let p = s.join(format!("{PART_PREFIX}00000001-0-{tag:08x}00000000{PART_SUFFIX}"));
            fs::write(&p, b"half").unwrap();
            p
        };
        let mut u = Used { lists: Some(lists.clone()), ..Default::default() };
        let list = |n: &str, tag, folders: &[&str]| {
            fs::create_dir_all(&lists).unwrap();
            fs::write(lists.join(n), serde_json::to_vec(&List { tag, folders: folders.iter().map(|f| text(&d.join(f))).collect() }).unwrap()).unwrap();
        };

        // This process runs, and one that crashed used the same folder and another one.
        let (mine, theirs, other) = (part("a", tag()), part("a", !tag()), part("b", !tag()));
        u.begin(&text(&d.join("a")));
        list("1-crashed.json", !tag(), &["a", "b"]);
        list("2-unplugged.json", !tag(), &["not there", "b"]);
        fs::write(lists.join("3-cut.json"), b"{\"tag\":").unwrap();
        clear(&lists);
        assert!(mine.exists() && !theirs.exists() && !other.exists());
        assert!(!d.join("b").join(STAGING_DIR).exists(), "it was empty");
        let left = || {
            let mut v: Vec<_> = fs::read_dir(&lists).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| n != LISTS_LOCK).collect();
            v.sort();
            v
        };
        assert_eq!(left().len(), 2, "this process's, and the one with a folder that may come back: {:?}", left());
        assert!(left().contains(&"2-unplugged.json".into()));
        // It doesn't come back.
        let old = File::options().write(true).open(lists.join("2-unplugged.json")).unwrap();
        old.set_modified(SystemTime::now() - FORGET_AFTER - Duration::from_secs(60)).unwrap();
        drop(old);
        clear(&lists);
        assert_eq!(left().len(), 1);

        // Two transfers into one folder, and one into another.
        let now = |u: &Used| {
            // On Windows only this handle can read it while it is locked.
            let mut f = &u.open.as_ref().unwrap().1;
            f.rewind().unwrap();
            serde_json::from_reader::<_, List>(f).unwrap().folders
        };
        u.begin(&text(&d.join("a")));
        u.begin(&text(&d.join("a folder with a longer name")));
        assert_eq!(now(&u).len(), 2);
        u.end(&text(&d.join("a folder with a longer name")));
        u.end(&text(&d.join("a")));
        assert_eq!(now(&u), [text(&d.join("a"))]);
        u.end(&text(&d.join("a")));
        assert!(left().is_empty(), "nothing says where files went once they are there");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn partial_files_say_whose_they_are() {
        let d = dir("tag");
        let mut s = Staging::new(&d);
        let (p, f) = s.part(1, 2).unwrap();
        let name = p.file_name().unwrap().to_str().unwrap().to_string();
        assert!(name.ends_with(".tmp") && is_part_name(&name), "{name}");
        assert_eq!(part_tag(&name), Some(tag()));
        assert_eq!((part_tag(".glide-00000001-0.part"), part_tag("a-b-c-0123456789abcdef.tmp")), (None, None));
        drop(f);
        s.done();
        assert!(d.join(STAGING_DIR).exists(), "a partial file is still in it");
        fs::remove_file(p).unwrap();
        s.done();
        assert!(!d.join(STAGING_DIR).exists());
        fs::remove_dir_all(&d).unwrap();
    }
}

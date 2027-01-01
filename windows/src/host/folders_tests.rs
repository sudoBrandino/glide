use super::*;

/// Its real path, and gone at the end.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        TempDir(fs::canonicalize(crate::cloud::store::temp_dir(tag)).unwrap())
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn folders(starts: &[&Path], own: &[&Path]) -> Folders {
    let starts = starts.iter().map(|p| (format!("start {}", p.file_name().unwrap().to_string_lossy()), p.to_path_buf())).collect();
    Folders::new(Places { starts, own: own.iter().map(|p| p.to_path_buf()).collect() })
}

/// All parts of a listing, sorted by name, and its status.
fn all(f: &Folders, id: u32, flags: u8) -> (u8, Vec<FolderEntry>) {
    let mut got = Vec::new();
    let (s, last) = f
        .list(id, flags, &mut |p| {
            got.extend(p);
            true
        })
        .unwrap();
    got.extend(last);
    got.sort_by(|a, b| a.name.cmp(&b.name));
    (s, got)
}

fn names(l: &[FolderEntry]) -> Vec<&str> {
    l.iter().map(|e| e.name.as_str()).collect()
}

fn id(l: &[FolderEntry], name: &str) -> u32 {
    l.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("no {name} in {:?}", names(l))).id
}

fn first(f: &Folders) -> u32 {
    all(f, FOLDER_START, 0).1[0].id
}

#[test]
fn a_folder_and_what_is_in_it() {
    let t = TempDir::new("folders");
    let home = t.path().join("home");
    fs::create_dir_all(home.join("Photos/2024")).unwrap();
    fs::write(home.join("a ü.txt"), "hello").unwrap();
    fs::write(home.join("Photos/b.jpg"), "12").unwrap();
    let f = folders(&[&home, &t.path().join("not there")], &[]);
    let (s, starts) = all(&f, FOLDER_START, 0);
    assert_eq!((s, starts.len(), starts[0].name.as_str(), starts[0].kind), (0, 1, "start home", FolderKind::Start));
    let (s, l) = all(&f, starts[0].id, 0);
    assert_eq!((s, names(&l)), (0, vec!["Photos", "a ü.txt"]));
    assert_eq!((l[0].kind, l[0].size, l[1].kind, l[1].size), (FolderKind::Folder, 0, FolderKind::File, 5));
    assert!(l[1].mtime_ms > 1_600_000_000_000);
    let (_, l2) = all(&f, id(&l, "Photos"), 0);
    assert_eq!(names(&l2), ["2024", "b.jpg"]);
    assert_eq!(all(&f, id(&l2, "2024"), 0), (0, vec![]));
    // The numbers from before still count, and a file isn't a folder.
    assert_eq!(all(&f, starts[0].id, 0).0, 0);
    assert_eq!(all(&f, id(&l, "a ü.txt"), 0), (status::NOTHING, vec![]));
    let p = f.picked(&[id(&l, "a ü.txt"), id(&l2, "2024")]).unwrap();
    assert_eq!(p.iter().map(|(p, _)| (p.is_dir(), p.file_name().unwrap().to_str().unwrap())).collect::<Vec<_>>(), [(false, "a ü.txt"), (true, "2024")]);
    // Numbers that nobody gave out.
    for n in [9999, u32::MAX] {
        assert_eq!(all(&f, n, 0).0, status::NOTHING);
        assert_eq!(f.picked(&[n]).unwrap_err(), status::NOTHING);
    }
    assert_eq!(folders(&[&home], &[]).folder(1).unwrap_err(), status::NOTHING, "another connection's numbers");
}

#[test]
fn what_is_gone_or_replaced_is_not_used() {
    let t = TempDir::new("folders");
    let home = t.path().join("home");
    fs::create_dir_all(home.join("d/e")).unwrap();
    fs::write(home.join("f"), "1").unwrap();
    fs::write(home.join("g"), "1").unwrap();
    let f = folders(&[&home], &[]);
    let (_, l) = all(&f, first(&f), 0);
    fs::remove_file(home.join("f")).unwrap();
    fs::create_dir(home.join("f")).unwrap();
    fs::remove_file(home.join("g")).unwrap();
    fs::remove_dir_all(home.join("d")).unwrap();
    fs::write(home.join("d"), "1").unwrap();
    for n in ["f", "g", "d"] {
        assert_eq!(f.picked(&[id(&l, n)]).unwrap_err(), status::NOTHING, "{n}");
    }
}

#[test]
fn the_oldest_numbers_go_first() {
    let t = TempDir::new("folders");
    for i in 0..30 {
        fs::write(t.path().join(format!("{i:02}")), "").unwrap();
    }
    let mut f = folders(&[t.path()], &[]);
    f.ids_max = 65;
    let start = first(&f);
    let lists: Vec<_> = (0..3)
        .map(|_| {
            let s = first(&f);
            all(&f, s, 0).1
        })
        .collect();
    assert_eq!(f.picked(&[id(&lists[0], "00")]).unwrap_err(), status::NOTHING);
    assert_eq!(f.folder(start).unwrap_err(), status::NOTHING);
    for l in &lists[1..] {
        assert!(f.picked(&[id(l, "00"), id(l, "29")]).is_ok());
    }
    f.listed_max = 12;
    let s = first(&f);
    let (st, l) = all(&f, s, 0);
    assert_eq!((st, l.len()), (status::TOO_LARGE, 12));
    assert!(f.picked(&[l[11].id]).is_ok());
}

#[test]
fn a_big_folder_comes_in_parts_and_can_be_stopped() {
    let t = TempDir::new("folders");
    for i in 0..PART_ENTRIES + 5 {
        fs::write(t.path().join(format!("{i}")), "").unwrap();
    }
    let f = folders(&[t.path()], &[]);
    let s = first(&f);
    let mut parts = Vec::new();
    let (st, last) = f
        .list(s, 0, &mut |p| {
            parts.push(p);
            true
        })
        .unwrap();
    assert_eq!((st, parts.len(), parts[0].len(), last.len()), (0, 1, PART_ENTRIES, 5));
    let ids: std::collections::HashSet<u32> = parts[0].iter().chain(&last).map(|e| e.id).collect();
    assert_eq!(ids.len(), PART_ENTRIES + 5);
    assert!(f.picked(&[last[4].id, parts[0][0].id]).is_ok());
    assert!(f.list(s, 0, &mut |_| false).is_none());
}

#[test]
fn a_new_folder() {
    let t = TempDir::new("folders");
    let f = folders(&[t.path()], &[]);
    let s = first(&f);
    for (name, got) in [("New", "New"), ("New", "New (2)"), ("../x", ".._x"), ("CON", "_CON")] {
        let n = f.new_folder(s, name).unwrap();
        let o = f.folder(n).unwrap();
        assert_eq!(o.real.parent().unwrap(), f.folder(s).unwrap().real, "{name}");
        assert_eq!(o.real.file_name().unwrap().to_str().unwrap(), got);
    }
    for bad in ["", "..", "."] {
        assert_eq!(f.new_folder(s, bad).unwrap_err(), status::BAD_NAME, "{bad}");
    }
    assert_eq!(f.new_folder(9999, "x").unwrap_err(), status::NOTHING);
}

#[test]
fn glides_own_folders_are_never_shown() {
    let t = TempDir::new("folders");
    let (home, own) = (t.path().join("home"), t.path().join("home/conf/glide"));
    fs::create_dir_all(own.join("keys")).unwrap();
    fs::write(own.join("host.json"), "").unwrap();
    fs::create_dir_all(home.join("conf/other")).unwrap();
    let f = folders(&[&home, &own], &[&own]);
    let (_, starts) = all(&f, FOLDER_START, 0);
    assert_eq!(names(&starts), ["start home"]);
    let (_, l) = all(&f, starts[0].id, 0);
    let (_, l) = all(&f, id(&l, "conf"), FOLDER_HIDDEN);
    assert_eq!(names(&l), ["other"]);
    // Not by moving it to where something else was, either.
    fs::remove_dir(home.join("conf/other")).unwrap();
    fs::create_dir(home.join("conf/other")).unwrap();
    let may = f.inside();
    let real = fs::canonicalize(&home).unwrap();
    assert!(may(&real.join("conf")) && may(&real.join("conf/other")));
    assert!(!may(&real.join("conf/glide")) && !may(&real.join("conf/glide/keys")) && !may(t.path().parent().unwrap()));
}

/// The folder in a snapshot, on a backup disk or of another system here has other numbers, but the same keys.
#[test]
fn a_glide_folder_with_keys_is_never_shown() {
    let t = TempDir::new("folders");
    for (dir, file) in [("snap/glide", "identity.key"), ("mac/Glide", "host-key"), ("host/GLIDE", "host-identity.key"), ("mine/glide", "main.rs"), ("keys", "identity.key")] {
        fs::create_dir_all(t.path().join(dir).join("logs")).unwrap();
        fs::write(t.path().join(dir).join(file), "x").unwrap();
    }
    let f = folders(&[t.path(), &t.path().join("snap/glide")], &[]);
    let (_, starts) = all(&f, FOLDER_START, 0);
    assert_eq!(starts.len(), 1);
    let (_, l) = all(&f, starts[0].id, 0);
    for (n, shown) in [("snap", vec![]), ("mac", vec![]), ("host", vec![]), ("mine", vec!["glide"]), ("keys", vec!["identity.key", "logs"])] {
        assert_eq!(names(&all(&f, id(&l, n), 0).1), shown, "{n}");
    }
    let (may, inside) = (f.may_send(), f.inside());
    assert!(!inside(&t.path().join("snap/glide")) && !inside(&t.path().join("mac/Glide/logs")) && inside(&t.path().join("mine/glide/logs")));
    assert!(!may(&File::open(t.path().join("snap/glide/identity.key")).unwrap()) && may(&File::open(t.path().join("keys/identity.key")).unwrap()));
}

/// Everything below `dir`, with `/` between.
fn below(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        out.extend(below(&e.path()).iter().map(|n| format!("{name}/{n}")));
        out.push(name);
    }
    out.sort();
    out
}

/// Files that were picked by number go into a folder of the viewer, and files of the viewer into one with a number.
#[test]
fn files_go_over_by_number() {
    use crate::files::tests::{eventually, pair, pseudo_random, wait_for};
    use crate::files::{Notice, Pick, Target};
    use std::sync::mpsc;
    let t = TempDir::new("folders");
    let at = |s: &str| t.path().join(s);
    for d in ["home/Album/deep", "home/Album/glide", "home/In", "mine/New/deep", "chosen", "a", "b"] {
        fs::create_dir_all(at(d)).unwrap();
    }
    let big = pseudo_random(1_500_000, 5);
    fs::write(at("home/Album/big.bin"), &big).unwrap();
    fs::write(at("home/Album/deep/x.txt"), "x").unwrap();
    fs::write(at("home/Album/glide/key"), "secret").unwrap();
    fs::write(at("home/one.txt"), "one").unwrap();
    fs::write(at("mine/New/deep/y.txt"), "y").unwrap();
    fs::write(at("mine/one.txt"), "mine").unwrap();
    fs::write(at("home/In/one.txt"), "was here").unwrap();
    let (viewer, host, viewer_says, host_says) = pair(&at("a"), &at("b"));
    let f = Arc::new(folders(&[&at("home")], &[&at("home/Album/glide")]));
    let (_, l) = all(&f, first(&f), 0);
    let open = |dir: PathBuf| -> crate::files::PutFn { Box::new(move || Ok(Target { dir: dir.clone(), shown: dir, open: Box::new(()), still: Box::new(|| Ok(())) })) };

    // Get. The answer comes before the offer.
    let pick = |ids: &[u32]| {
        let (tx, answer) = mpsc::channel();
        let may = f.may_send();
        let to = viewer.clone();
        let into = open(at("chosen"));
        let into = Mutex::new(Some(into));
        let tell = move |s: u8, why: String, id: u32| {
            if s == status::OK {
                to.put(id, into.lock().unwrap().take().unwrap());
            }
            let _ = tx.send((s, why, id));
        };
        (Pick { items: f.picked(ids).unwrap(), enter: Box::new(f.inside()), may: Arc::new(move |f| Ok(may(f))), tell: Box::new(tell) }, answer)
    };
    let (p, answer) = pick(&[id(&l, "Album"), id(&l, "one.txt")]);
    host.send_picked(p, Some(Arc::new(|| false)));
    let (s, left_out, _) = answer.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
    assert_eq!((s, left_out.as_str()), (status::OK, "1 file left out (links, special files, or not available)"));
    let Notice::Received { files, dir, items, .. } = wait_for(&viewer_says, |n| matches!(n, Notice::Received { .. })) else { unreachable!() };
    assert_eq!((files, dir, items), (3, at("chosen"), vec![at("chosen/Album"), at("chosen/one.txt")]));
    assert_eq!(below(&at("chosen")), ["Album", "Album/big.bin", "Album/deep", "Album/deep/x.txt", "one.txt"], "not what is Glide's own, and nothing is left behind");
    assert_eq!(fs::read(at("chosen/Album/big.bin")).unwrap(), big);
    eventually("the host is done", || !host.busy());

    // A locked host starts nothing.
    let (p, answer) = pick(&[id(&l, "one.txt")]);
    host.send_picked(p, Some(Arc::new(|| true)));
    assert_eq!(answer.recv_timeout(std::time::Duration::from_secs(20)).unwrap().0, status::LATER);

    // Put, with a number that leads to a folder.
    let put = |folder: u32| {
        let (f, h, tried) = (f.clone(), host.clone(), mpsc::channel());
        let tell = move |s: u8, _: String, transfer: u32| {
            assert_eq!(s, status::OK);
            let f = f.clone();
            h.put(transfer, Box::new(move || f.folder(folder).map(|o| Target { dir: o.path(), shown: o.real.clone(), open: Box::new(o), still: Box::new(|| Ok(())) }).map_err(|s| (s, String::new()))));
            tried.0.send(()).unwrap();
        };
        let items = vec![(at("mine/New"), "New".into()), (at("mine/one.txt"), "one.txt".into())];
        viewer.send_picked(Pick { items, enter: Box::new(|_| true), may: Arc::new(|_| Ok(true)), tell: Box::new(tell) }, None);
        tried.1.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
    };
    put(id(&l, "In"));
    let Notice::Received { files, dir, items, .. } = wait_for(&host_says, |n| matches!(n, Notice::Received { .. })) else { unreachable!() };
    assert_eq!((files, dir, items), (2, at("home/In"), vec![at("home/In/New"), at("home/In/one (2).txt")]));
    assert_eq!(below(&at("home/In")), ["New", "New/deep", "New/deep/y.txt", "one (2).txt", "one.txt"]);
    assert_eq!(fs::read(at("home/In/one.txt")).unwrap(), b"was here");
    wait_for(&viewer_says, |n| matches!(n, Notice::Sent { files: 2, .. }));
    // One that doesn't gets nothing, and the files go nowhere else.
    put(4_000_000);
    wait_for(&viewer_says, |n| matches!(n, Notice::Failed(m) if m.contains("declined")));
    assert_eq!(below(&at("b")), [""; 0]);
}

/// Something else took a file's place after it was picked.
#[test]
fn a_picked_file_is_checked_when_it_is_open() {
    let t = TempDir::new("folders");
    for d in ["home/sub", "home/own", "out"] {
        fs::create_dir_all(t.path().join(d)).unwrap();
    }
    for n in ["home/sub/a.txt", "home/own/key", "out/a.txt"] {
        fs::write(t.path().join(n), "x").unwrap();
    }
    let f = folders(&[&t.path().join("home")], &[&t.path().join("home/own")]);
    let may = f.may_send();
    let sent = |n: &str| may(&File::open(t.path().join(n)).unwrap());
    assert!(sent("home/sub/a.txt"));
    assert!(!sent("home/own/key") && !sent("out/a.txt"));
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{symlink, PermissionsExt};

    /// The folder that was picked is a link to another place by the time its files are opened.
    #[test]
    fn a_folder_that_became_a_link_leads_nowhere() {
        let t = TempDir::new("folders");
        for d in ["home/sub/deep", "out/deep"] {
            fs::create_dir_all(t.path().join(d)).unwrap();
            fs::write(t.path().join(d).join("a.txt"), "x").unwrap();
        }
        let f = folders(&[&t.path().join("home")], &[]);
        let (_, l) = all(&f, first(&f), 0);
        let picked = f.picked(&[id(&l, "sub")]).unwrap().remove(0).0;
        let (inside, may) = (f.inside(), f.may_send());
        assert!(inside(&picked) && inside(&picked.join("deep")));
        fs::rename(t.path().join("home/sub"), t.path().join("home/old")).unwrap();
        symlink(t.path().join("out"), t.path().join("home/sub")).unwrap();
        assert!(!inside(&picked) && !inside(&picked.join("deep")));
        assert!(!may(&File::open(picked.join("deep/a.txt")).unwrap()));
    }

    /// A second path to Glide's own folder: a mount of its own needs an administrator, but a link to a file is the same
    /// case, as only the numbers of what is open tell.
    #[test]
    fn glides_own_things_have_no_second_path() {
        let t = TempDir::new("folders");
        let (home, own) = (t.path().join("home"), t.path().join("home/.config/glide-own"));
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("secret"), "x").unwrap();
        fs::write(home.join("a"), "x").unwrap();
        fs::hard_link(own.join("secret"), home.join("b")).unwrap();
        let f = folders(&[&home], &[&own]);
        let (_, l) = all(&f, first(&f), 0);
        assert_eq!(names(&l), ["a"]);
        let may = f.may_send();
        assert!(may(&File::open(home.join("a")).unwrap()) && !may(&File::open(home.join("b")).unwrap()));
        // What is in such a folder, whatever its path says.
        let places = Places { starts: vec![("home".into(), home.clone())], own: vec![own.clone()] };
        let mut look = Look::new(&places);
        fs::create_dir(own.join("sub")).unwrap();
        fs::write(own.join("sub/deep"), "x").unwrap();
        look.own.clear();
        for p in [own.clone(), own.join("secret"), own.join("sub"), own.join("sub/deep")] {
            assert!(look.allowed(&p) && !look.may(&File::open(&p).unwrap(), &p), "{}", p.display());
        }
        assert!(look.may(&File::open(home.join("a")).unwrap(), &home.join("a")));
    }

    /// The folder that files go into is moved, and something else gets its name.
    #[test]
    fn a_folder_that_files_go_into_stays_the_same_one() {
        let t = TempDir::new("folders");
        fs::create_dir_all(t.path().join("home/In")).unwrap();
        fs::create_dir_all(t.path().join("out")).unwrap();
        let f = folders(&[&t.path().join("home")], &[]);
        let (_, l) = all(&f, first(&f), 0);
        let o = f.folder(id(&l, "In")).unwrap();
        fs::rename(t.path().join("home/In"), t.path().join("home/Moved")).unwrap();
        symlink(t.path().join("out"), t.path().join("home/In")).unwrap();
        fs::write(o.path().join("a.txt"), "x").unwrap();
        assert_eq!(below(&t.path().join("home/Moved")), ["a.txt"]);
        assert!(below(&t.path().join("out")).is_empty());
    }

    #[test]
    fn links_lead_only_to_what_may_be_seen() {
        let t = TempDir::new("folders");
        let (home, own, out) = (t.path().join("home"), t.path().join("home/.glide"), t.path().join("outside"));
        for d in [&home.join("docs/deep"), &own, &out] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(home.join("docs/a"), "123").unwrap();
        fs::write(own.join("key"), "").unwrap();
        fs::write(out.join("secret"), "").unwrap();
        for (to, at) in [
            ("docs", "to docs"), ("docs/a", "to a"), ("../outside", "out"), (".glide", "own"), (".glide/key", "own key"), ("nowhere", "broken"), ("loop", "loop"),
            ("to docs/deep/../a", "around"), ("/proc/self/environ", "proc"), ("../outside/../home/docs", "back"),
        ] {
            symlink(to, home.join(at)).unwrap();
        }
        let f = folders(&[&home], &[&own]);
        let (_, l) = all(&f, first(&f), FOLDER_HIDDEN);
        let kind = |n: &str| l.iter().find(|e| e.name == n).unwrap().kind;
        assert!(!names(&l).contains(&".glide"));
        for (n, k) in [
            ("to docs", FolderKind::LinkToFolder), ("back", FolderKind::LinkToFolder), ("to a", FolderKind::LinkToFile), ("around", FolderKind::LinkToFile), ("out", FolderKind::Other),
            ("own", FolderKind::Other), ("own key", FolderKind::Other), ("broken", FolderKind::Other), ("loop", FolderKind::Other), ("proc", FolderKind::Other),
        ] {
            assert_eq!(kind(n), k, "{n}");
            assert_eq!(f.picked(&[id(&l, n)]).is_ok(), k != FolderKind::Other, "{n}");
        }
        assert_eq!(l.iter().find(|e| e.name == "to a").unwrap().size, 3);
        // The same for what is in a Glide folder somewhere else, however deep.
        fs::create_dir_all(home.join("snap/glide/logs/old")).unwrap();
        fs::write(home.join("snap/glide/identity.key"), "x").unwrap();
        for (i, to) in ["snap/glide", "snap/glide/identity.key", "snap/glide/logs", "snap/glide/logs/old"].iter().enumerate() {
            symlink(to, home.join(format!("snap link {i}"))).unwrap();
        }
        let (_, s) = all(&f, first(&f), 0);
        let snap: Vec<_> = s.iter().filter(|e| e.name.starts_with("snap link")).map(|e| e.kind).collect();
        assert_eq!(snap, [FolderKind::Other; 4]);
        let (path, name) = f.picked(&[id(&l, "to a")]).unwrap().remove(0);
        assert_eq!((path.file_name().unwrap().to_str().unwrap(), name.as_str()), ("a", "to a"), "what it leads to, under its own name");
        assert_eq!(names(&all(&f, id(&l, "to docs"), 0).1), ["a", "deep"]);

        // A link that leads elsewhere now, and a folder that became a link.
        fs::remove_file(home.join("to docs")).unwrap();
        symlink("../outside", home.join("to docs")).unwrap();
        assert_eq!(all(&f, id(&l, "to docs"), 0), (status::NO_ACCESS, vec![]));
        fs::rename(home.join("docs"), home.join("docs2")).unwrap();
        symlink("../outside", home.join("docs")).unwrap();
        assert_eq!(all(&f, id(&l, "docs"), 0), (status::NOTHING, vec![]));
        // The same for a folder on the way.
        fs::remove_file(home.join("docs")).unwrap();
        fs::rename(home.join("docs2"), home.join("docs")).unwrap();
        let (_, d) = all(&f, id(&l, "docs"), 0);
        fs::rename(home.join("docs"), home.join("docs2")).unwrap();
        fs::write(out.join("a"), "").unwrap();
        symlink("../outside", home.join("docs")).unwrap();
        assert_eq!(f.picked(&[id(&d, "a")]).unwrap_err(), status::NO_ACCESS);
    }

    #[test]
    fn an_open_folder_stays_the_same_one() {
        let t = TempDir::new("folders");
        let (home, out) = (t.path().join("home"), t.path().join("outside"));
        fs::create_dir_all(home.join("in")).unwrap();
        fs::create_dir(&out).unwrap();
        let f = folders(&[&home], &[]);
        let (_, l) = all(&f, first(&f), 0);
        let o = f.folder(id(&l, "in")).unwrap();
        fs::rename(home.join("in"), home.join("moved")).unwrap();
        symlink(&out, home.join("in")).unwrap();
        fs::write(o.path().join("x"), "").unwrap();
        assert!(home.join("moved/x").exists() && !out.join("x").exists());
    }

    #[test]
    fn odd_things_are_shown_and_never_opened() {
        let t = TempDir::new("folders");
        let odd = OsString::from_vec(b"bad \xff".to_vec());
        fs::write(t.path().join(&odd), "1").unwrap();
        fs::write(t.path().join(".hidden"), "").unwrap();
        fs::create_dir(t.path().join("closed")).unwrap();
        let pipe = std::ffi::CString::new(t.path().join("pipe").into_os_string().into_vec()).unwrap();
        // SAFETY: a path that ends with a 0.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        fs::set_permissions(t.path().join("closed"), fs::Permissions::from_mode(0o000)).unwrap();
        let f = folders(&[t.path()], &[]);
        let (_, l) = all(&f, first(&f), 0);
        assert_eq!(names(&l), ["bad \u{fffd}", "closed", "pipe"]);
        assert_eq!(f.picked(&[id(&l, "bad \u{fffd}")]).unwrap()[0].0.file_name().unwrap(), odd);
        assert_eq!((l[2].kind, f.picked(&[l[2].id]).unwrap_err()), (FolderKind::Other, status::NO_ACCESS));
        // Root may read everything.
        if fs::read_dir(t.path().join("closed")).is_err() {
            assert_eq!(all(&f, id(&l, "closed"), 0), (status::NO_ACCESS, vec![]));
        }
        assert_eq!(names(&all(&f, first(&f), FOLDER_HIDDEN).1), [".hidden", "bad \u{fffd}", "closed", "pipe"]);
        fs::set_permissions(t.path().join("closed"), fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn other_computers_disks_are_known() {
        let m = os::Mounts::parse(
            b"1 0 8:1 / / rw - ext4 /dev/sda1 rw\n2 1 0:5 / /proc rw - proc proc rw\n3 1 0:6 / /mnt/a\\040b rw,noatime shared:1 master:2 - nfs4 nas:/x rw\n\
              4 1 8:2 / /mnt/disk rw - fuseblk /dev/sdb1 rw\n5 1 0:7 / /srv/u/s rw - fuse.sshfs u@h:/ rw\n6 1 8:3 / /mnt/n rw - fuse.ntfs-3g /dev/sdc1 rw\n\
              7 3 8:4 / /mnt/a\\040b/local rw - ext4 /dev/sdd1 rw\nnonsense\n",
        );
        for (p, away) in [
            ("/", false), ("/home/u", false), ("/proc/1", true), ("/procx", false), ("/mnt/a b", true), ("/mnt/a b/c", true), ("/mnt/a b/local/x", false), ("/mnt/disk/x", false),
            ("/srv/u/s/x", true), ("/srv/u/sx", false), ("/mnt/n", false),
        ] {
            assert_eq!(m.away(Path::new(p)), away, "{p}");
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;

    #[test]
    fn an_open_folder_cannot_be_moved() {
        let t = TempDir::new("folders");
        fs::create_dir_all(t.path().join("in/deep")).unwrap();
        let f = folders(&[t.path()], &[]);
        let (_, l) = all(&f, first(&f), 0);
        let o = f.folder(id(&l, "in")).unwrap();
        assert!(fs::rename(t.path().join("in"), t.path().join("moved")).is_err());
        fs::write(o.path().join("x"), "").unwrap();
        drop(o);
        fs::rename(t.path().join("in"), t.path().join("moved")).unwrap();
    }

    #[test]
    fn a_junction_leads_only_to_what_may_be_seen() {
        let t = TempDir::new("folders");
        let (home, out) = (t.path().join("home"), t.path().join("outside"));
        fs::create_dir_all(home.join("docs")).unwrap();
        fs::create_dir(&out).unwrap();
        for (at, to) in [("to docs", &home.join("docs")), ("out", &out)] {
            let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(home.join(at)).arg(to).output().unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        let f = folders(&[&home], &[]);
        let (_, l) = all(&f, first(&f), 0);
        assert_eq!(l.iter().map(|e| (e.name.as_str(), e.kind)).collect::<Vec<_>>(), [("docs", FolderKind::Folder), ("out", FolderKind::Other), ("to docs", FolderKind::LinkToFolder)]);
        assert!(f.folder(id(&l, "to docs")).is_ok());
        assert_eq!(f.folder(id(&l, "out")).unwrap_err(), status::NO_ACCESS);
    }

    #[test]
    fn nothing_on_the_network() {
        for p in [r"\\server\share\x", r"\\?\UNC\server\share", r"\\.\pipe\x", r"\\?\Volume{00000000-0000-0000-0000-000000000000}\x", r"relative"] {
            assert!(resolve(Path::new(p), true, &os::Mounts::now()).is_err(), "{p}");
        }
        assert!(os::inside(Path::new(r"\\?\C:\Users\A\b"), Path::new(r"c:\users\a")) && !os::inside(Path::new(r"\\?\C:\Users\Ab"), Path::new(r"c:\users\a")));
        assert!(!os::inside(Path::new(r"\\?\D:\Users"), Path::new(r"C:\")));
    }
}

#[test]
fn signing_key_backups_and_interrupted_writes_are_private() {
    let t = TempDir::new("signing-backup");
    let hash = "a".repeat(64);
    let names = [
        format!("glide-mldsa65-host-{hash}.key"),
        format!("glide-mldsa65-viewer-{hash}.dpapi.bak"),
        format!("GLIDE-MLDSA65-host-{hash}.dpapi.123.tmp"),
        format!(".glide-mldsa65-viewer-{hash}.key.ABC123"),
    ];
    for name in names {
        let snapshot = t.path().join("Glide");
        fs::create_dir(&snapshot).unwrap();
        fs::write(snapshot.join(&name), "fixture").unwrap();
        let path = t.path().join(&name);
        fs::write(&path, "fixture").unwrap();
        let f = folders(&[t.path()], &[]);
        assert_eq!(all(&f, first(&f), FOLDER_HIDDEN).1.len(), 0);
        assert!(!f.inside()(&snapshot));
        assert!(!f.may_send()(&File::open(&path).unwrap()));
        fs::remove_file(path).unwrap();
        fs::remove_dir_all(snapshot).unwrap();
    }
}

#[test]
fn signing_key_scan_is_reused_only_within_one_transfer() {
    let t = TempDir::new("signing-cache");
    let dir = t.path().join("Glide");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("download"), "fixture").unwrap();
    let f = folders(&[t.path()], &[]);
    let may = f.may_send();
    let download = File::open(dir.join("download")).unwrap();
    assert!(may(&download));
    let key = dir.join(format!("glide-mldsa65-host-{}.key", "a".repeat(64)));
    fs::write(&key, "fixture").unwrap();
    assert!(may(&download));
    assert!(!may(&File::open(key).unwrap()));
    assert!(!f.may_send()(&download));
}

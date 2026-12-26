//! An update replaces Glide's files while a host or a window runs from the old ones. It goes on, but some desktops
//! (KDE, by version) know a program by its file and don't let it show the screen any more, and nobody gets the new
//! version. So the host starts again with it, when that disturbs nobody.

use super::host_command::{systemctl, SERVICE};
use crate::host::log;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

const LOOK: Duration = Duration::from_secs(5);
/// For so long the new files don't change, no package is being installed and nobody uses the host.
const SETTLED: Duration = Duration::from_secs(15);
/// Until it is tried again, if the new version doesn't start or systemd refuses.
const AGAIN: Duration = Duration::from_secs(60);
/// The .deb and the .rpm have Glide in a library here (packaging/linux/any/starter.rs).
const LIBRARIES: &str = "/usr/lib/glide";
/// A lock file of pacman's that is older was left behind.
const LEFT_BEHIND: Duration = Duration::from_secs(3600);

/// What this process was started from, each with its number on the disk.
#[derive(Clone)]
pub struct Files(Vec<(PathBuf, u64)>);

/// The new files, to see whether they still change.
type Look = Vec<(PathBuf, u64, u64, i64, i64)>;

impl Files {
    /// Early: what is replaced before this isn't lost, but costs a restart too many at worst.
    pub fn here() -> Files {
        let program = super::program().unwrap_or_default();
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        Files::of(&program, Path::new(LIBRARIES), &maps)
    }

    fn of(program: &Path, libraries: &Path, maps: &str) -> Files {
        let mut files = Vec::new();
        for l in maps.lines() {
            // "7f12…-7f13… r-xp 00001000 fd:01 1234      /usr/lib/glide/glide-63.so (deleted)"
            let Some(path) = l.splitn(6, ' ').nth(5).map(str::trim_start) else { continue };
            let (path, gone) = path.strip_suffix(" (deleted)").map_or((path, false), |p| (p, true));
            let path = Path::new(path);
            if (path == program || path.parent() == Some(libraries)) && !files.iter().any(|(p, _)| p == path) {
                files.push((path.to_path_buf(), if gone { 0 } else { inode(path).unwrap_or(0) }));
            }
        }
        // The program itself first.
        files.sort_by_key(|(p, _)| p != program);
        Files(files)
    }

    /// There is another version, or the same one again, in place of the files that this process runs from. Not after
    /// an uninstall.
    pub fn replaced(&self) -> bool {
        self.0.first().is_some_and(|(program, _)| program.exists()) && self.0.iter().any(|(p, i)| inode(p) != Some(*i))
    }

    fn there(&self, libraries: &Path) -> Look {
        let program = self.0.first().map(|(p, _)| p.clone());
        let others = std::fs::read_dir(libraries).into_iter().flatten().flatten().map(|e| e.path());
        let mut all: Look = program.into_iter().chain(others).filter_map(|p| std::fs::metadata(&p).ok().map(|m| (p, m.ino(), m.size(), m.ctime(), m.ctime_nsec()))).collect();
        all.sort();
        all
    }
}

fn inode(p: &Path) -> Option<u64> {
    std::fs::metadata(p).ok().map(|m| m.ino())
}

/// apt, dnf, pacman or a software center is at work: Glide or what it needs may be there only in part.
fn installing(root: &Path, locks: &str) -> bool {
    let pacman = std::fs::metadata(root.join("var/lib/pacman/db.lck")).and_then(|m| m.modified());
    if pacman.is_ok_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() < LEFT_BEHIND) {
        return true;
    }
    // The others lock a file that stays. Only root can open it, but which files are locked, everybody can read:
    // "1: POSIX  ADVISORY  WRITE 1234 fd:01:5678 0 EOF"
    let locked = |file: &str| {
        let Some(i) = inode(&root.join(file)) else { return false };
        locks.lines().filter_map(|l| l.split_whitespace().find(|w| w.matches(':').count() == 2)?.rsplit(':').next()?.parse().ok()).any(|n: u64| n == i)
    };
    ["var/lib/dpkg/lock-frontend", "var/lib/dpkg/lock", "var/lib/rpm/.rpm.lock", "usr/lib/sysimage/rpm/.rpm.lock"].iter().any(|f| locked(f))
}

/// When it is time.
#[derive(Default)]
struct Patience {
    quiet: Option<(Look, Instant)>,
}

impl Patience {
    /// `new`: what is there now. `busy`: somebody uses the host, or something is being installed.
    fn over(&mut self, new: Look, busy: bool, now: Instant) -> bool {
        if busy {
            self.quiet = None;
            return false;
        }
        match &self.quiet {
            Some((was, since)) if *was == new => now.duration_since(*since) >= SETTLED,
            _ => {
                self.quiet = Some((new, now));
                false
            }
        }
    }
}

/// systemd started this process as Glide's host, and not somebody in a terminal.
fn is_service(cgroup: &str) -> bool {
    cgroup.lines().any(|l| l.rsplit('/').next() == Some(SERVICE))
}

/// The new version is complete enough to start.
fn starts(program: &Path) -> Result<(), String> {
    let mut c = Command::new(program).arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        match c.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(s.to_string()),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = c.kill();
                let _ = c.wait();
                return Err("it doesn't answer".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// What systemd says to the restart. Stopping the service ends this `systemctl` too, often before it is done.
fn taken(systemctl: &Output) -> Result<(), String> {
    if systemctl.status.success() || systemctl.status.signal().is_some() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&systemctl.stderr).trim().to_string())
}

static OUTDATED: AtomicBool = AtomicBool::new(false);

/// This host runs from files that an update has replaced.
pub fn outdated() -> bool {
    OUTDATED.load(Ordering::SeqCst)
}

/// What the host runs from, if it is one that starts again by itself.
static FILES: OnceLock<Files> = OnceLock::new();
/// The new version didn't start.
static BROKEN: AtomicBool = AtomicBool::new(false);
static SHUT_OUT: AtomicBool = AtomicBool::new(false);

/// The desktop refuses to show this program the screen. true = because of an update, and only until the host starts
/// again, which then doesn't wait for whoever is connected: they have no picture.
pub fn shuts_out() -> bool {
    let r = goes_away(FILES.get(), BROKEN.load(Ordering::SeqCst));
    SHUT_OUT.store(r, Ordering::SeqCst);
    r
}

fn goes_away(files: Option<&Files>, broken: bool) -> bool {
    !broken && files.is_some_and(Files::replaced)
}

/// What `shuts_out` said last.
pub fn is_shut_out() -> bool {
    SHUT_OUT.load(Ordering::SeqCst)
}

/// For the host. `used`: somebody is connected, pairs, or left something that a restart would end. `tell`: `outdated`
/// has changed.
pub fn watch(used: impl Fn() -> bool + Send + 'static, tell: impl Fn() + Send + 'static) {
    let files = Files::here();
    let service = std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|c| is_service(&c));
    if service {
        let _ = FILES.set(files.clone());
    }
    let run = move || {
        let mut patience = Patience::default();
        // When it was tried, and why it failed.
        let mut tried: Option<(Instant, Option<String>)> = None;
        loop {
            std::thread::sleep(LOOK);
            let replaced = files.replaced();
            if OUTDATED.swap(replaced, Ordering::SeqCst) != replaced {
                if replaced {
                    log(if service {
                        "Glide was updated: this host starts again with the new version once nobody is connected"
                    } else {
                        "Glide was updated: this host goes on with the old version until you end it and start it again"
                    });
                }
                tell();
            }
            if !replaced || !service || tried.as_ref().is_some_and(|(t, _)| t.elapsed() < AGAIN) {
                continue;
            }
            let locks = std::fs::read_to_string("/proc/locks").unwrap_or_default();
            if !patience.over(files.there(Path::new(LIBRARIES)), used() || installing(Path::new("/"), &locks), Instant::now()) {
                continue;
            }
            let ready = super::program().and_then(|p| starts(&p)).map_err(|e| format!("the new version of Glide doesn't start ({e})"));
            BROKEN.store(ready.is_err(), Ordering::SeqCst);
            if ready.is_err() {
                // The next one who connects gets what else this desktop has.
                SHUT_OUT.store(false, Ordering::SeqCst);
            }
            // That took a moment.
            if ready.is_ok() && used() {
                continue;
            }
            let asked = ready.and_then(|()| {
                log("starting again with the new version");
                // The service's file may be new as well.
                let _ = systemctl(&["daemon-reload"]);
                // Only if it still runs: somebody may be turning it off.
                let r = Command::new("systemctl").args(["--user", "--no-block", "try-restart", SERVICE]).stdin(Stdio::null()).output();
                r.map_err(|e| e.to_string()).and_then(|o| taken(&o)).map_err(|e| format!("this host can't start again ({e})"))
            });
            // That ends this process within a moment. One line for each reason why not.
            let why = asked.err();
            if let Some(w) = why.as_ref().filter(|w| tried.as_ref().and_then(|(_, b)| b.as_ref()) != Some(*w)) {
                log(&format!("{w}: the old one goes on"));
            }
            tried = Some((Instant::now(), why));
        }
    };
    if let Err(e) = std::thread::Builder::new().name("glide-replaced".into()).spawn(run) {
        log(&format!("an update of Glide won't be noticed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("glide-replaced-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        d
    }

    /// As package managers do it: the new file gets the name of the old one.
    fn put(p: &Path, text: &str) {
        let new = p.with_extension("new");
        std::fs::write(&new, text).unwrap();
        std::fs::rename(new, p).unwrap();
    }

    #[test]
    fn an_update_is_seen_and_an_uninstall_is_none() {
        let d = folder("files");
        let (program, lib) = (d.join("glide"), d.join("lib/glide-63.so"));
        put(&program, "1");
        put(&lib, "1");
        let maps = format!(
            "55a0-55a1 r--p 00000000 fd:01 11                         {0}\n55a1-55a2 r-xp 00001000 fd:01 11                         {0}\n\
             7f00-7f01 r-xp 00000000 fd:01 12                         {1}\n7f02-7f03 r-xp 00000000 fd:01 13                         /usr/lib/libc.so.6\n\
             7f04-7f05 rw-p 00000000 00:00 0 \n7ffd-7ffe rw-p 00000000 00:00 0                          [stack]",
            program.display(),
            lib.display()
        );
        let files = Files::of(&program, &d.join("lib"), &maps);
        assert_eq!(files.0.iter().map(|(p, _)| p).collect::<Vec<_>>(), [&program, &lib]);
        assert!(!files.replaced());
        // The starter can be the same in the new package: then only the library changes.
        assert!(!goes_away(Some(&files), false));
        put(&lib, "2");
        assert!(files.replaced());
        // A host that starts again soon, one whose new version doesn't start, and one that nobody starts again.
        assert!(goes_away(Some(&files), false) && !goes_away(Some(&files), true) && !goes_away(None, false));
        let files = Files::of(&program, &d.join("lib"), &maps);
        put(&program, "2");
        assert!(files.replaced());
        // Replaced before it was looked at.
        assert!(Files::of(&program, &d.join("lib"), &maps.replace("glide\n", "glide (deleted)\n")).replaced());
        // The new version has another library.
        let files = Files::of(&program, &d.join("lib"), &maps);
        std::fs::remove_file(&lib).unwrap();
        assert!(files.replaced());
        // Removed.
        std::fs::remove_file(&program).unwrap();
        assert!(!files.replaced());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn this_process_is_found() {
        let files = Files::here();
        assert_eq!(files.0.first().map(|(p, _)| p.clone()), Some(super::super::program().unwrap()));
        assert!(!files.replaced());
    }

    #[test]
    fn it_waits_until_everything_is_quiet() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let look = |n| vec![(PathBuf::from("/usr/bin/glide"), n, 1, 1, 1)];
        let mut p = Patience::default();
        assert!(!p.over(look(1), false, t));
        assert!(!p.over(look(1), false, t + SETTLED - s(1)));
        // Another file: from the beginning.
        assert!(!p.over(look(2), false, t + SETTLED));
        assert!(!p.over(look(2), false, t + SETTLED * 2 - s(1)));
        // Somebody comes, for hours, and goes.
        assert!(!p.over(look(2), true, t + SETTLED * 2));
        assert!(!p.over(look(2), true, t + s(9000)));
        assert!(!p.over(look(2), false, t + s(9001)));
        assert!(!p.over(look(2), false, t + s(9000) + SETTLED));
        assert!(p.over(look(2), false, t + s(9001) + SETTLED));
    }

    #[test]
    fn a_package_manager_at_work() {
        let d = folder("locks");
        for f in ["var/lib/dpkg", "var/lib/pacman", "usr/lib/sysimage/rpm"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
        }
        let locks = |i: u64| format!("1: FLOCK  ADVISORY  WRITE 812 00:1a:77 0 EOF\n2: POSIX  ADVISORY  WRITE 4711 fd:01:{i} 0 EOF\n2: -> POSIX  ADVISORY  WRITE 4712 fd:01:{i} 0 EOF\n");
        assert!(!installing(&d, &locks(5)));
        for f in ["var/lib/dpkg/lock-frontend", "usr/lib/sysimage/rpm/.rpm.lock"] {
            std::fs::write(d.join(f), "").unwrap();
            let i = inode(&d.join(f)).unwrap();
            assert!(!installing(&d, &locks(i + 1_000_000)), "{f} is there and nobody has locked it");
            assert!(installing(&d, &locks(i)), "{f}");
        }
        let lock = d.join("var/lib/pacman/db.lck");
        std::fs::write(&lock, "").unwrap();
        assert!(installing(&d, ""));
        std::fs::File::options().write(true).open(&lock).unwrap().set_modified(SystemTime::now() - LEFT_BEHIND * 2).unwrap();
        assert!(!installing(&d, ""), "left behind");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn only_the_service_starts_again() {
        assert!(is_service("0::/user.slice/user-1000.slice/user@1000.service/app.slice/glide-host.service\n"));
        assert!(!is_service("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole-1.scope\n"));
        assert!(!is_service("0::/user.slice/user-1000.slice/session-2.scope\n"));
    }

    #[test]
    fn a_broken_version_is_not_started() {
        assert!(starts(Path::new("/bin/true")).is_ok());
        assert!(starts(Path::new("/bin/false")).is_err());
        assert!(starts(Path::new("/nowhere/glide")).is_err());
    }

    #[test]
    fn a_restart_ends_the_one_who_asks_for_it() {
        let sh = |c: &str| taken(&Command::new("sh").args(["-c", c]).output().unwrap());
        assert_eq!(sh("true"), Ok(()));
        assert_eq!(sh("kill -TERM $$"), Ok(()));
        assert_eq!(sh("echo refused >&2; exit 1"), Err("refused".into()));
    }
}

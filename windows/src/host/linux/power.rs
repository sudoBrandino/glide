//! Lock, sleep, sign out, restart and shut down on Linux, through systemd-logind and only what it lets
//! this user do without a question (docs/PROTOCOL.md §12.2); the network cards.

use super::curtain::{self, Gamma};
use super::desktop::Way;
use super::{hyprland, lock as saver};
use crate::host::log;
use crate::host::power::PowerDesk;
use crate::host::privacy::{Curtain, LockScreen};
use crate::power::*;
use std::ffi::{OsStr, OsString};
use std::net::Ipv4Addr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// How this desktop is shown (`desktop::way`).
pub struct Desk(pub Option<Way>);

/// Whether the screen here can go black. GNOME, KDE and the portal have nothing that makes the displays black,
/// tells when somebody uses the computer, and ends by itself with Glide. So they don't offer it at all.
pub fn can_hide(way: Option<Way>) -> bool {
    way == Some(Way::Protocols) && curtain::possible()
}

impl PowerDesk for Desk {
    fn actions(&self) -> u8 {
        let mut all = 0;
        for (a, ask) in [(Action::Sleep, "CanSuspend"), (Action::Restart, "CanReboot"), (Action::ShutDown, "CanPowerOff")] {
            if login1(&[ask]).is_some_and(|o| allowed(&o)) {
                all |= a.bit();
            }
        }
        if own_session().is_some() {
            all |= Action::SignOut.bit();
        }
        if can_lock() {
            all |= Action::Lock.bit();
        }
        all
    }

    fn act(&self, a: Action) -> Result<(), u8> {
        let system = |what: &str| run(Command::new("systemctl").args(["--no-ask-password", what]));
        let r = match a {
            Action::Lock => lock(),
            Action::Sleep => system("suspend"),
            Action::Restart => system("reboot"),
            Action::ShutDown => system("poweroff"),
            Action::SignOut => match own_session() {
                Some(s) => run(Command::new("loginctl").args(["--no-ask-password", "terminate-session", &s])),
                None => return Err(STATUS_NOT_POSSIBLE),
            },
        };
        r.map_err(|e| {
            log(&format!("{}: {e}", a.name()));
            STATUS_FAILED
        })
    }

    fn privacy(&self) -> u8 {
        if !can_hide(self.0) {
            return 0;
        }
        PRIVACY_AVAILABLE | PRIVACY_ENDS_ON_USE | if can_lock() { PRIVACY_LOCKS } else { 0 }
    }

    fn curtain(&self) -> Box<dyn Curtain> {
        Box::new(Gamma::default())
    }

    fn cards(&self) -> Vec<Card> {
        cards_in(Path::new("/sys/class/net"), &addresses())
    }
}

/// Each of these programs only asks another one, which may hang.
const ANSWER: Duration = Duration::from_secs(5);

/// Its output, if it ends in time. It is little: it fits into the pipe.
fn output(c: &mut Command) -> Result<Output, String> {
    let name = c.get_program().display().to_string();
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("{name}: {e}"))?;
    let end = Instant::now() + ANSWER;
    loop {
        match child.try_wait() {
            // What it started may keep the pipes open: only what is there already is read.
            Ok(Some(status)) => return Ok(Output { status, stdout: there(child.stdout.take()), stderr: there(child.stderr.take()) }),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            r => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(r.map_or_else(|e| format!("{name}: {e}"), |_| format!("{name} doesn't answer")));
            }
        }
    }
}

fn there(from: Option<impl std::io::Read + std::os::fd::AsRawFd>) -> Vec<u8> {
    let Some(mut from) = from else { return Vec::new() };
    let mut out = vec![0; 1 << 16];
    // SAFETY: an open descriptor and numbers.
    let ready = unsafe { libc::fcntl(from.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == 0;
    let mut n = 0;
    while let Ok(more @ 1..) = if ready { from.read(&mut out[n..]) } else { Ok(0) } {
        n += more;
    }
    out.truncate(n);
    out
}

fn run(c: &mut Command) -> Result<(), String> {
    let out = output(c)?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(said.lines().next().map_or_else(|| out.status.to_string(), str::to_string))
}

fn login1(call: &[&str]) -> Option<String> {
    let to = ["--no-pager", "call", "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager"];
    let out = output(Command::new("busctl").args(to).args(call)).ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `s "yes"`; "challenge" would ask for a password, "na" = this computer can't.
fn allowed(answer: &str) -> bool {
    answer.trim() == "s \"yes\""
}

/// The session at the screen. The host's service runs outside of it.
fn own_session() -> Option<String> {
    // SAFETY: no arguments, can't fail.
    let uid = unsafe { libc::geteuid() }.to_string();
    let out = output(Command::new("loginctl").args(["show-user", &uid, "--property=Display", "--value"])).ok()?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!id.is_empty()).then_some(id)
}

/// GNOME and KDE lock themselves; others need a program.
fn can_lock() -> bool {
    locker().is_some() || saver::own().is_some_and(|able| able && own_session().is_some())
}

/// The program that locks this desktop, if it doesn't do that itself.
fn locker() -> Option<&'static str> {
    if locks_itself() { None } else { locker_here() }
}

fn locks_itself() -> bool {
    !hyprland::is_here() && saver::own().is_some()
}

/// `locker` where the privacy screen is possible, so neither on GNOME nor on KDE.
fn locker_here() -> Option<&'static str> {
    locker_of(hyprland::is_here(), installed)
}

/// Omarchy's own shell locks since version 4, and hyprlock isn't there any more.
fn locker_of(hyprland: bool, installed: impl Fn(&str) -> bool) -> Option<&'static str> {
    let known: &[&str] = if hyprland { &["hyprlock", "omarchy-system-lock"] } else { &["swaylock"] };
    known.iter().copied().find(|name| installed(name))
}

fn installed(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(name).is_file()))
}

/// Its process is there, on this desktop.
fn locker_runs(name: &str) -> bool {
    // SAFETY: no arguments, can't fail.
    let uid = unsafe { libc::getuid() };
    runs_in(Path::new("/proc"), name, uid, display(|k| std::env::var_os(k)))
}

/// The socket of a program's desktop, from its environment.
pub(super) fn display(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    // An absolute name stands for itself.
    Some(PathBuf::from(get("XDG_RUNTIME_DIR")?).join(get("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into())))
}

/// Only a process of this user counts, and none of another desktop of theirs: another account could give
/// any program this name, or lock its own desktop.
fn runs_in(proc: &Path, name: &str, uid: u32, here: Option<PathBuf>) -> bool {
    let Ok(all) = std::fs::read_dir(proc) else { return false };
    // The name in /proc is the program's, cut off after 15 characters.
    let short = name.get(..15).unwrap_or(name);
    // Then others may share it (Omarchy's all begin alike). A script's own name is an argument of its shell.
    let whole = |p: &Path| std::fs::read(p.join("cmdline")).is_ok_and(|c| c.split(|b| *b == 0).take(2).any(|a| Path::new(OsStr::from_bytes(a)).file_name() == Some(OsStr::new(name))));
    all.flatten().map(|p| p.path()).any(|p| {
        if !std::fs::read_to_string(p.join("comm")).is_ok_and(|c| c.trim_end() == short) || short != name && !whole(&p) {
            return false;
        }
        // The file's owner isn't enough: it is root for a program that may check passwords.
        let status = std::fs::read_to_string(p.join("status")).unwrap_or_default();
        let real = status.lines().find_map(|l| l.strip_prefix("Uid:")?.split_whitespace().next()?.parse::<u32>().ok());
        if real != Some(uid) {
            return false;
        }
        // The system doesn't tell the environment of such a program.
        let Ok(env) = std::fs::read(p.join("environ")) else { return true };
        let var = |k: &str| env.split(|b| *b == 0).find_map(|v| v.strip_prefix(k.as_bytes())?.strip_prefix(b"=")).map(|v| OsStr::from_bytes(v).to_owned());
        env.is_empty() || display(var) == here
    })
}

fn locked() -> bool {
    let itself = if hyprland::is_here() { None } else { saver::answer() };
    itself.map_or_else(locked_here, |r| r == Ok(true))
}

/// For the privacy screen and its second process, which ask all the time and must not wait: without the session bus,
/// so not for GNOME and KDE, which have no privacy screen.
pub fn says_locked() -> Option<bool> {
    if hyprland::is_here() {
        hyprland::locked()
    } else {
        // Sway doesn't say. swaylock leaves the process that started it once the screen is locked.
        Some(locker_runs("swaylock") && !starting())
    }
}

fn locked_here() -> bool {
    says_locked() == Some(true)
}

/// For the privacy screen. On Sway, a swaylock that somebody else started may not have drawn anything yet.
pub fn lock_screen() -> LockScreen {
    if !hyprland::is_here() {
        return LockScreen::Unknown;
    }
    match hyprland::lock_drawn() {
        Some(true) => LockScreen::FadingUntil(Instant::now() + FADE),
        Some(false) => LockScreen::NotYet,
        None => LockScreen::Unknown,
    }
}

/// hyprlock can start with a picture of the desktop. Its default fade took up to 1.3 s on a busy desktop.
const FADE: Duration = Duration::from_millis(1500);

/// `swaylock -f` runs until the screen is locked; what stays after that is its child.
fn starting() -> bool {
    STARTING.load(std::sync::atomic::Ordering::SeqCst)
}
static STARTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Asks the desktop's own setup first (hypridle and the like, which may do more than lock), then
/// starts the locker itself. Returns once it is known which.
fn lock() -> Result<(), String> {
    if locks_itself() { ask_for_lock(ANSWER, locked) } else { lock_here() }
}

fn lock_here() -> Result<(), String> {
    ask_for_lock(Duration::from_secs(2), locked_here).or_else(|_| {
        let name = locker_here().ok_or("this desktop didn't lock, and there is no program that does it (hyprlock, swaylock or Omarchy's own)")?;
        // Or it is about to.
        if locker_runs(name) { Ok(()) } else { start(name) }
    })
}

fn ask_for_lock(within: Duration, locked: fn() -> bool) -> Result<(), String> {
    if locked() {
        return Ok(());
    }
    if let Some(s) = own_session() {
        let _ = run(Command::new("loginctl").args(["--no-ask-password", "lock-session", &s]));
        let end = Instant::now() + within;
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
            if locked() {
                return Ok(());
            }
        }
    }
    Err("this desktop didn't lock".into())
}

/// For the privacy screen, which has to be sure: the second time the locker itself, without asking the
/// desktop's setup and waiting for it; then another locker, if this desktop takes it and there is one.
pub fn try_lock(again: u32) -> Result<(), String> {
    if again == 0 {
        return lock_here();
    }
    if locked_here() {
        return Ok(());
    }
    let other = again >= 2 && hyprland::is_here() && installed("swaylock");
    let name = if other { Some("swaylock") } else { locker_here() }.ok_or("no program that locks this desktop")?;
    if locker_runs(name) {
        return Ok(()); // about to
    }
    start(name)
}

/// The host is gone, and the desktop shows: the locker itself comes first, because the desktop's own setup
/// may take seconds or not be there.
pub fn lock_after_crash(again: u32) -> Result<(), String> {
    try_lock([1, 0].get(again as usize).copied().unwrap_or(again))
}

/// What a locker needs to find this desktop. Glide's service has it from systemd, a Glide started by hand may not.
const DESKTOP: [&str; 7] = ["WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "HYPRLAND_INSTANCE_SIGNATURE", "SWAYSOCK", "OMARCHY_PATH", "XDG_CONFIG_HOME", "PATH"];

/// systemd starts the locker, as a service of its own. When Glide's stops, systemd ends everything in it, and a
/// desktop whose locker dies stays locked without a way to unlock it. And a locker that Glide starts itself
/// (also with `--scope`) may do no more than Glide's service (`NoNewPrivileges`): it can't check a password then.
fn locker_command(name: &str, is_set: impl Fn(&str) -> bool) -> Command {
    let mut c = Command::new("systemd-run");
    // What a locker started may go on after it, as after a scope's first program.
    c.args(["--user", "--quiet", "--collect", "--property=ExitType=cgroup"]);
    // Only the names: systemd-run takes the values from its own environment.
    c.args(DESKTOP.iter().filter(|k| is_set(k)).map(|k| format!("--setenv={k}")));
    if name == "swaylock" {
        // It has started when the screen is locked, however long that takes.
        c.args(["--property=Type=forking", "--property=TimeoutStartSec=infinity", "--", name, "-f", "-c", "000000"]);
    } else {
        c.args(["--property=Type=exec", "--", name]);
    }
    c
}

fn start(name: &'static str) -> Result<(), String> {
    let mut c = locker_command(name, |k| std::env::var_os(k).is_some());
    if name == "swaylock" {
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        STARTING.store(true, std::sync::atomic::Ordering::SeqCst);
        let (tx, done) = std::sync::mpsc::channel();
        let wait = move || {
            let r = c.status().map_err(|e| format!("systemd-run: {e}")).and_then(|s| if s.success() { Ok(()) } else { Err(format!("swaylock: {s}")) });
            STARTING.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = tx.send(r);
        };
        std::thread::Builder::new().name("glide-locker".into()).spawn(wait).map_err(|e| e.to_string())?;
        return done.recv_timeout(ANSWER).unwrap_or_else(|_| Err("swaylock doesn't answer".into()));
    }
    run(&mut c)
}

/// The IPv4 addresses by network interface.
fn addresses() -> Vec<(String, Ipv4Addr)> {
    crate::power::interfaces().into_iter().map(|i| (i.name, i.ip)).collect()
}

/// Only real cards: they have a `device`. A bridge over one has the card's address, but not that.
fn cards_in(net: &Path, addresses: &[(String, Ipv4Addr)]) -> Vec<Card> {
    let card = |(name, ip): &(String, Ipv4Addr)| {
        let d = net.join(name);
        let read = |f: &str| std::fs::read_to_string(d.join(f)).ok().map(|s| s.trim().to_string());
        let bridged = d.join("bridge").is_dir();
        if !d.join("device").exists() && !bridged {
            return None;
        }
        let wake = match read("device/power/wakeup").as_deref() {
            Some("enabled") => WAKE_ON,
            Some("disabled") => WAKE_OFF,
            _ => WAKE_UNKNOWN,
        };
        let kind = if d.join("wireless").exists() || d.join("phy80211").exists() { CARD_WIFI } else if bridged { CARD_UNKNOWN } else { CARD_WIRED };
        Some(Card { mac: parse_mac(&read("address")?)?, kind, wake, ip: *ip })
    };
    addresses.iter().filter_map(card).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It has to be covered safely, or not at all.
    #[test]
    fn only_a_desktop_with_the_protocols_hides_its_screen() {
        for way in [None, Some(Way::Gnome), Some(Way::Kde), Some(Way::Portal)] {
            assert_eq!(Desk(way).privacy(), 0, "{way:?}");
        }
    }

    #[test]
    fn only_a_yes_counts() {
        assert!(allowed("s \"yes\"\n"));
        assert!(!["s \"challenge\"", "s \"na\"", "s \"no\"", ""].iter().any(|a| allowed(a)));
    }

    #[test]
    fn only_a_locker_on_this_desktop_counts() {
        let proc = std::env::temp_dir().join(format!("glide-proc-{}", std::process::id()));
        let here = || Some(PathBuf::from("/run/user/1000/wayland-1"));
        let counts = |comm: &str, uid: u32, env: Option<&str>| {
            let p = proc.join("42");
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(p.join("status"), format!("Name:\t{comm}\nUid:\t{uid}\t0\t0\t0\n")).unwrap();
            if let Some(e) = env {
                std::fs::write(p.join("environ"), e).unwrap();
            }
            let r = runs_in(&proc, "swaylock", 1000, here());
            std::fs::remove_dir_all(&proc).unwrap();
            r
        };
        let env = "HOME=/home/a\0XDG_RUNTIME_DIR=/run/user/1000\0WAYLAND_DISPLAY=wayland-1\0";
        assert!(counts("swaylock", 1000, Some(env)));
        assert!(counts("swaylock", 1000, Some("XDG_RUNTIME_DIR=/run/user/1000\0WAYLAND_DISPLAY=/run/user/1000/wayland-1\0")));
        assert!(counts("swaylock", 1000, None), "the system doesn't tell");
        assert!(!counts("swaylock", 1001, Some(env)), "another account's program with that name");
        assert!(!counts("swaylock", 1000, Some("XDG_RUNTIME_DIR=/run/user/1000\0WAYLAND_DISPLAY=wayland-2\0")), "another desktop");
        assert!(!counts("sway", 1000, Some(env)));
    }

    #[test]
    fn a_long_name_is_found_and_not_mistaken() {
        let proc = std::env::temp_dir().join(format!("glide-proc-long-{}", std::process::id()));
        let runs = |cmdline: &str| {
            let p = proc.join("42");
            std::fs::create_dir_all(&p).unwrap();
            // As the kernel cuts it off.
            std::fs::write(p.join("comm"), "omarchy-system-\n").unwrap();
            std::fs::write(p.join("status"), "Uid:\t1000\t1000\t1000\t1000\n").unwrap();
            std::fs::write(p.join("cmdline"), cmdline).unwrap();
            let r = runs_in(&proc, "omarchy-system-lock", 1000, None);
            std::fs::remove_dir_all(&proc).unwrap();
            r
        };
        assert!(runs("/bin/bash\0/usr/bin/omarchy-system-lock\0"));
        assert!(!runs("/bin/bash\0/usr/bin/omarchy-system-lid-close\0"));
        assert!(!runs("/bin/bash\0/usr/bin/omarchy-system-wake\0omarchy-system-lock\0"));
    }

    /// Never a child of Glide's own service: neither its end nor its limits are the locker's.
    #[test]
    fn systemd_starts_the_locker() {
        let args = |name: &str| locker_command(name, |k| k != "SWAYSOCK").get_args().map(|a| a.to_str().unwrap().to_string()).collect::<Vec<_>>();
        for name in ["hyprlock", "omarchy-system-lock", "swaylock"] {
            let a = args(name);
            let own = a.iter().position(|x| x == "--").unwrap();
            assert_eq!(a[own + 1], name);
            assert!(a.contains(&"--user".into()) && !a.contains(&"--scope".into()), "{a:?}");
            assert!(a.contains(&"--setenv=WAYLAND_DISPLAY".into()) && !a.contains(&"--setenv=SWAYSOCK".into()), "{a:?}");
            // swaylock's first process ends when the screen is locked, and that must not end the rest.
            assert_eq!(a.contains(&"--property=Type=forking".into()), name == "swaylock");
        }
    }

    #[test]
    fn every_desktop_has_its_own_lockers() {
        let all = |_: &str| true;
        assert_eq!((locker_of(true, all), locker_of(false, all)), (Some("hyprlock"), Some("swaylock")));
        let omarchy = |n: &str| n == "omarchy-system-lock";
        assert_eq!((locker_of(true, omarchy), locker_of(false, omarchy)), (Some("omarchy-system-lock"), None));
    }

    #[test]
    fn a_program_that_hangs_is_not_waited_for() {
        let since = Instant::now();
        assert_eq!(output(Command::new("sh").args(["-c", "echo yes; sleep 60 & exit 0"])).unwrap().stdout, b"yes\n");
        assert!(since.elapsed() < ANSWER);
        assert!(run(Command::new("sh").args(["-c", "echo no >&2; exit 1"])).is_err_and(|e| e == "no"));
        assert!(run(Command::new("sleep").arg("60")).is_err_and(|e| e == "sleep doesn't answer"));
        assert!(since.elapsed() < Duration::from_secs(15), "Esc waits for it");
    }

    #[test]
    fn finds_the_real_cards() {
        let net = std::env::temp_dir().join(format!("glide-net-{}", std::process::id()));
        let make = |name: &str, dirs: &[&str], wake: Option<&str>| {
            let d = net.join(name);
            for x in dirs {
                std::fs::create_dir_all(d.join(x)).unwrap();
            }
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("address"), "02:00:5e:10:20:30\n").unwrap();
            if let Some(w) = wake {
                std::fs::write(d.join("device/power/wakeup"), format!("{w}\n")).unwrap();
            }
        };
        make("eth0", &["device/power"], Some("enabled"));
        make("wlan0", &["device/power", "wireless"], Some("disabled"));
        make("tun0", &[], None);
        make("br0", &["bridge"], None);
        let ip = Ipv4Addr::new(10, 0, 0, 1);
        let all = cards_in(&net, &["eth0", "wlan0", "tun0", "br0", "gone"].map(|n| (n.to_string(), ip)));
        std::fs::remove_dir_all(&net).unwrap();
        assert_eq!(all.iter().map(|c| (c.kind, c.wake)).collect::<Vec<_>>(), [(CARD_WIRED, WAKE_ON), (CARD_WIFI, WAKE_OFF), (CARD_UNKNOWN, WAKE_UNKNOWN)]);
        assert_eq!(all[0].mac, [2, 0, 0x5E, 0x10, 0x20, 0x30]);
    }
}

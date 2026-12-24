//! Lock, sleep, sign out, restart and shut down on Linux, through systemd-logind and only what it lets
//! this user do without a question (docs/PROTOCOL.md §12.2); the network cards.

use super::curtain::{self, Gamma};
use super::hyprland;
use crate::host::log;
use crate::host::power::PowerDesk;
use crate::host::privacy::Curtain;
use crate::power::*;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct Desk;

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
        if locker().is_some() {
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
        if !curtain::possible() {
            return 0;
        }
        PRIVACY_AVAILABLE | PRIVACY_ENDS_ON_USE | if locker().is_some() { PRIVACY_LOCKS } else { 0 }
    }

    fn curtain(&self) -> Box<dyn Curtain> {
        Box::new(Gamma::default())
    }

    fn cards(&self) -> Vec<Card> {
        cards_in(Path::new("/sys/class/net"), &addresses())
    }
}

fn run(c: &mut Command) -> Result<(), String> {
    let out = c.stdin(Stdio::null()).output().map_err(|e| format!("{}: {e}", c.get_program().display()))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(said.lines().next().map_or_else(|| out.status.to_string(), str::to_string))
}

fn login1(call: &[&str]) -> Option<String> {
    let to = ["--no-pager", "call", "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager"];
    let out = Command::new("busctl").args(to).args(call).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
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
    let out = Command::new("loginctl").args(["show-user", &uid, "--property=Display", "--value"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!id.is_empty()).then_some(id)
}

/// The program that locks this desktop.
fn locker() -> Option<&'static str> {
    let name = if hyprland::is_here() { "hyprlock" } else { "swaylock" };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).any(|d| d.join(name).is_file()).then_some(name)
}

/// Its process is there. The name in /proc is the program's, cut off after 15 characters.
fn locker_runs(name: &str) -> bool {
    let Ok(all) = std::fs::read_dir("/proc") else { return false };
    all.flatten().any(|p| std::fs::read_to_string(p.path().join("comm")).is_ok_and(|c| c.trim_end() == name))
}

pub fn locked() -> bool {
    if hyprland::is_here() {
        hyprland::locked() == Some(true)
    } else {
        // Sway doesn't say. swaylock leaves the process that started it once the screen is locked.
        locker_runs("swaylock") && !starting()
    }
}

/// `swaylock -f` runs until the screen is locked; what stays after that is its child.
fn starting() -> bool {
    STARTING.load(std::sync::atomic::Ordering::SeqCst)
}
static STARTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Asks the desktop's own setup first (hypridle and the like, which may do more than lock), then
/// starts the locker itself. Returns once it is known which.
pub fn lock() -> Result<(), String> {
    if locked() {
        return Ok(());
    }
    if let Some(s) = own_session() {
        let _ = run(Command::new("loginctl").args(["--no-ask-password", "lock-session", &s]));
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
            if locked() {
                return Ok(());
            }
        }
    }
    let name = locker().ok_or("no program that locks this desktop (hyprlock or swaylock)")?;
    if locker_runs(name) {
        return Ok(()); // about to
    }
    start(name)
}

/// Outside of Glide's own service: when that stops, systemd ends everything in it, and a desktop whose
/// locker dies stays locked without a way to unlock it.
fn start(name: &'static str) -> Result<(), String> {
    let args: &[&str] = if name == "swaylock" { &["-f", "-c", "000000"] } else { &[] };
    let scope = ["--user", "--scope", "--quiet", "--collect", "--", name];
    let mut c = Command::new("systemd-run");
    c.args(scope).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if name == "swaylock" {
        STARTING.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = run(&mut c);
        STARTING.store(false, std::sync::atomic::Ordering::SeqCst);
        return r;
    }
    let mut child = c.spawn().map_err(|e| format!("systemd-run: {e}"))?;
    // It stays until somebody signs in.
    let _ = std::thread::Builder::new().name("glide-locker".into()).spawn(move || drop(child.wait()));
    Ok(())
}

/// The IPv4 addresses by network interface.
fn addresses() -> Vec<(String, Ipv4Addr)> {
    let mut out = Vec::new();
    let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: as in `crate::power::networks`; the name is a C string in the same list.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return out;
        }
        let mut at = first;
        while let Some(a) = at.as_ref() {
            if !a.ifa_addr.is_null() && i32::from((*a.ifa_addr).sa_family) == libc::AF_INET && a.ifa_flags & libc::IFF_UP as u32 != 0 {
                let ip = Ipv4Addr::from(u32::from_be((*a.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr));
                out.push((std::ffi::CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned(), ip));
            }
            at = a.ifa_next;
        }
        libc::freeifaddrs(first);
    }
    out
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

    #[test]
    fn only_a_yes_counts() {
        assert!(allowed("s \"yes\"\n"));
        assert!(!["s \"challenge\"", "s \"na\"", "s \"no\"", ""].iter().any(|a| allowed(a)));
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

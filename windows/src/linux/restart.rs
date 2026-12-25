//! What happens after a restart: Glide's host starts with the user's desktop, so until somebody is signed
//! in nobody can reach this computer. What can't be found out as a normal user is said to be unknown.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// For somebody who reads it at this computer.
pub fn outlook() -> String {
    says(disk_is_encrypted(), asks_for_sign_in()).into()
}

/// `disk`: it is encrypted. Whether it unlocks by itself (the security chip, a key next to it), only root
/// can find out. `sign_in`: somebody has to sign in. None = unknown.
fn says(disk: Option<bool>, sign_in: Option<bool>) -> &'static str {
    match (disk, sign_in) {
        (Some(true), Some(true)) => "After a restart, nobody can reach this computer until somebody there types the disk password, if it asks for one, and signs in.",
        (Some(true), Some(false)) => "After a restart, nobody can reach this computer until somebody there types the disk password. If it doesn’t ask for one, it signs in by itself, and its desktop is open to whoever sits there.",
        (Some(true), None) => "After a restart, nobody can reach this computer until somebody there types the disk password, if it asks for one. Glide can’t tell whether somebody also has to sign in.",
        (Some(false), Some(true)) => "After a restart, nobody can reach this computer until somebody signs in there.",
        (Some(false), Some(false)) => "After a restart, this computer signs in by itself and can be reached again. Its desktop is then open to whoever sits there.",
        (None, Some(true)) => "After a restart, nobody can reach this computer until somebody signs in there. Glide can’t tell whether it also asks for a disk password.",
        (None, Some(false)) => "After a restart, this computer signs in by itself, and its desktop is then open to whoever sits there. Glide can’t tell whether it asks for a disk password first.",
        (Some(false), None) | (None, None) => "After a restart, nobody can reach this computer until somebody is signed in there. Glide can’t tell whether that happens by itself.",
    }
}

// ---- the disk

/// The system's or the user's files are on an encrypted disk.
fn disk_is_encrypted() -> Option<bool> {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let on = |folder: &Path| encrypted(Path::new("/sys/dev/block"), &device_of(&mounts, folder)?, 0);
    either(on(Path::new("/")), home.map_or(Some(false), |h| on(&h)))
}

/// Yes if one of them is; no only if both certainly aren't.
fn either(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

/// The device with the files in `folder`, as `major:minor`. None = no block device, or an unknown one.
fn device_of(mounts: &str, folder: &Path) -> Option<String> {
    // "36 35 98:0 /root / rw,noatime master:1 - ext4 /dev/sda1 rw". Of two mounts on one folder the last counts.
    let fields = |l: &str| {
        let (l, r) = l.split_once(" - ")?;
        let mut l = l.split(' ').skip(2);
        Some((l.next()?.to_string(), PathBuf::from(plain(l.nth(1)?)), plain(r.split(' ').nth(1)?)))
    };
    let fits = mounts.lines().filter_map(fields).filter(|(_, at, _)| folder.starts_with(at));
    let (number, _, source) = fits.max_by_key(|(_, at, _)| at.components().count())?;
    if !number.starts_with("0:") {
        return Some(number);
    }
    // btrfs has a number of its own, which says nothing about the disk.
    let m = std::fs::metadata(source.starts_with("/dev/").then_some(source)?).ok()?;
    let d = m.rdev();
    (d != 0).then(|| format!("{}:{}", libc::major(d), libc::minor(d)))
}

/// Spaces and the like are written as `\040` there.
fn plain(s: &str) -> String {
    [("\\040", " "), ("\\011", "\t"), ("\\012", "\n"), ("\\134", "\\")].iter().fold(s.into(), |s: String, (a, b)| s.replace(a, b))
}

/// This device, or one that it lies on (volume groups, RAID), is an encrypted one.
fn encrypted(devices: &Path, number: &str, depth: u32) -> Option<bool> {
    let d = devices.join(number);
    if depth > 8 || !d.exists() {
        return None;
    }
    if std::fs::read_to_string(d.join("dm/uuid")).is_ok_and(|u| u.starts_with("CRYPT-")) {
        return Some(true);
    }
    // A partition has none, but a disk under it isn't encrypted by Linux either.
    let Ok(below) = std::fs::read_dir(d.join("slaves")) else { return Some(false) };
    let mut all = Some(false);
    for e in below.flatten() {
        let number = std::fs::read_to_string(e.path().join("dev")).ok();
        all = either(all, number.and_then(|n| encrypted(devices, n.trim(), depth + 1)));
    }
    all
}

// ---- signing in

/// How this session began tells how the next one will, unless that was changed since.
fn asks_for_sign_in() -> Option<bool> {
    let user = std::env::var("USER").ok()?;
    asks(&service_of_session()?, &user, |file| std::fs::read_to_string(file).ok(), getty_signs_in)
}

/// `service`: the PAM service that opened the session, which is the login manager's.
fn asks(service: &str, user: &str, read: impl Fn(&str) -> Option<String>, getty: impl Fn() -> Option<bool>) -> Option<bool> {
    match service {
        s if s.ends_with("-autologin") => Some(false),
        "gdm-password" | "gdm-fingerprint" | "gdm-smartcard" | "gdm-passkey" | "sddm" | "plasmalogin" | "lightdm" => Some(true),
        // It uses one name for both. "omarchy-login" is what Omarchy calls it.
        "greetd" | "omarchy-login" => greetd_asks(&read("/etc/greetd/config.toml")?, user),
        "login" => getty().map(|by_itself| !by_itself),
        _ => None,
    }
}

/// `[initial_session]` starts without a question, once after each start of the computer.
fn greetd_asks(config: &str, user: &str) -> Option<bool> {
    let mut part = "";
    let mut screen_is_users = false;
    for l in config.lines().map(str::trim) {
        if l.starts_with('[') {
            part = l.split('#').next().unwrap_or(l).trim();
        }
        let Some(value) = l.strip_prefix("user").and_then(|l| l.trim_start().strip_prefix('=')) else { continue };
        let is_user = value.trim_start().trim_start_matches(['"', '\'']).split(['"', '\'']).next() == Some(user);
        match part {
            "[initial_session]" => return Some(!is_user),
            "[default_session]" => screen_is_users = is_user,
            _ => {}
        }
    }
    // The sign-in screen runs as the user: then it may be the desktop itself.
    (!screen_is_users).then_some(true)
}

/// The text console was told to sign somebody in. None = its settings can't be read.
fn getty_signs_in() -> Option<bool> {
    let mut found = false;
    for dir in ["/etc/systemd/system/getty@tty1.service.d", "/etc/systemd/system/getty@.service.d"] {
        let files = match std::fs::read_dir(dir) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for f in files.flatten() {
            let text = std::fs::read_to_string(f.path()).ok()?;
            found |= text.lines().any(|l| l.trim_start().starts_with("ExecStart") && l.split_whitespace().any(|w| w == "-a" || w.starts_with("--autologin")));
        }
    }
    Some(found)
}

/// Of this user's desktop session, from systemd-logind. Its library is loaded at run time, so Glide also
/// starts without it.
fn service_of_session() -> Option<String> {
    type Display = unsafe extern "C" fn(libc::uid_t, *mut *mut c_char) -> c_int;
    type Service = unsafe extern "C" fn(*const c_char, *mut *mut c_char) -> c_int;
    // SAFETY: a system library without load-time side effects, which stays loaded; the two functions
    // have the types sd-login(3) documents, and `take` frees what they allocate.
    unsafe {
        let lib = libc::dlopen(c"libsystemd.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return None;
        }
        let (display, service) = (libc::dlsym(lib, c"sd_uid_get_display".as_ptr()), libc::dlsym(lib, c"sd_session_get_service".as_ptr()));
        if display.is_null() || service.is_null() {
            return None;
        }
        let (display, service) = (std::mem::transmute::<*mut c_void, Display>(display), std::mem::transmute::<*mut c_void, Service>(service));
        let session = CString::new(take(|p| display(libc::geteuid(), p))?).ok()?;
        take(|p| service(session.as_ptr(), p))
    }
}

/// The string that `f` puts into a new piece of memory. Its result is negative when it failed.
unsafe fn take(f: impl FnOnce(*mut *mut c_char) -> c_int) -> Option<String> {
    let mut p = std::ptr::null_mut();
    if f(&mut p) < 0 || p.is_null() {
        return None;
    }
    // SAFETY: a string with a NUL at its end, allocated with malloc for the caller.
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { libc::free(p.cast()) };
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    const YES_NO_UNKNOWN: [Option<bool>; 3] = [Some(true), Some(false), None];

    #[test]
    fn never_promises_what_is_unknown() {
        for disk in YES_NO_UNKNOWN {
            for sign_in in YES_NO_UNKNOWN {
                let s = says(disk, sign_in);
                assert!(s.starts_with("After a restart, "), "{s}");
                assert_eq!(s.contains("can be reached again"), (disk, sign_in) == (Some(false), Some(false)), "{s}");
                assert_eq!(s.contains("can’t tell"), disk.is_none() || sign_in.is_none(), "{s}");
                assert_eq!(s.contains("open to whoever sits there"), sign_in == Some(false), "{s}");
            }
        }
        // Whatever this computer is.
        assert!(!outlook().is_empty());
    }

    #[test]
    fn finds_the_device_of_a_folder() {
        let mounts = "22 1 8:2 / / rw - ext4 /dev/sda2 rw\n30 22 253:1 / /home rw,noatime shared:2 - ext4 /dev/mapper/h rw\n31 22 0:40 / /tmp rw - tmpfs tmpfs rw\n32 22 8:9 / /my\\040disk rw - ext4 /dev/sdb1 rw\n";
        let of = |f: &str| device_of(mounts, Path::new(f));
        assert_eq!([of("/"), of("/home/a"), of("/homes"), of("/tmp"), of("/my disk/x")], [Some("8:2"), Some("253:1"), Some("8:2"), None, Some("8:9")].map(|s| s.map(str::to_string)));
        assert_eq!(device_of("22 1 0:30 /@ / rw - btrfs /dev/no-such-disk rw\n", Path::new("/")), None);
        assert_eq!(device_of("22 1 0:30 / / rw - zfs rpool/root rw\n", Path::new("/")), None);
    }

    #[test]
    fn looks_under_volumes_for_encryption() {
        let t = std::env::temp_dir().join(format!("glide-restart-{}", std::process::id()));
        let device = |n: &str, uuid: Option<&str>, below: &[&str]| {
            let d = t.join(n);
            std::fs::create_dir_all(d.join("dm")).unwrap();
            if let Some(u) = uuid {
                std::fs::write(d.join("dm/uuid"), u).unwrap();
            }
            for b in below {
                std::fs::create_dir_all(d.join("slaves").join(b)).unwrap();
                std::fs::write(d.join("slaves").join(b).join("dev"), format!("{b}\n")).unwrap();
            }
        };
        device("8:1", None, &[]);
        device("253:0", Some("CRYPT-LUKS2-0123-root\n"), &["8:1"]);
        device("253:1", Some("LVM-abc\n"), &["253:0"]);
        device("253:2", Some("LVM-abc\n"), &["8:1"]);
        device("253:3", Some("LVM-abc\n"), &["8:1", "9:9"]);
        device("253:4", Some("LVM-abc\n"), &["9:9", "253:0"]);
        let found = ["8:1", "253:0", "253:1", "253:2", "253:3", "253:4", "7:7"].map(|n| encrypted(&t, n, 0));
        std::fs::remove_dir_all(&t).unwrap();
        assert_eq!(found, [Some(false), Some(true), Some(true), Some(false), None, Some(true), None]);
    }

    #[test]
    fn knows_the_login_managers() {
        const OMARCHY: &str = "[terminal]\nvt = 1\n[default_session]\ncommand = \"greeter a\"\nuser = \"greeter\"\n\n[initial_session]\ncommand = \"login-session\"\nuser = \"a\"\n";
        let with = |service: &str, greetd: Option<&str>| asks(service, "a", |_| greetd.map(str::to_string), || Some(true));
        assert_eq!(["gdm-autologin", "sddm-autologin", "gdm-password", "sddm", "login", "xrdp"].map(|s| with(s, None)), [Some(false), Some(false), Some(true), Some(true), Some(false), None]);
        assert_eq!(with("greetd", Some(OMARCHY)), Some(false));
        assert_eq!(with("omarchy-login", Some(OMARCHY)), Some(false));
        assert_eq!(asks("greetd", "b", |_| Some(OMARCHY.into()), || None), Some(true), "it signs in somebody else");
        assert_eq!(with("greetd", Some(OMARCHY.split("\n\n").next().unwrap())), Some(true));
        assert_eq!(with("greetd", Some("[default_session]\ncommand = \"Hyprland\"\nuser='a'")), None);
        assert_eq!(with("greetd", None), None, "its settings can't be read");
        service_of_session();
    }
}

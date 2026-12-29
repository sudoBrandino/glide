//! The Linux half of the host's file transfer (`host::files`): the files copied in a file manager, and
//! where received ones go.

use super::clipboard::{self, Placer};
use super::{gnome, gnome_clipboard};
use crate::host::files::{FileDesk, OnClipboard, Promise};
use crate::host::folders::Places;
use crate::lock::Lock;
use crate::paste::Paste;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

pub struct Desk;

/// Where Glide keeps settings and keys. The host's stay in ~/.config also when XDG_CONFIG_HOME names another
/// folder (`host::trust::config_dir`), the viewer's go there (`config::config_dir`).
fn own_folders(env: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let home = env("HOME").filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".config/glide"));
    crate::config::config_dir_from(env).into_iter().chain(home).collect()
}

impl Promise for Placer {
    fn changed(&self) {
        Placer::changed(self);
    }
    fn stop(&self) {
        Placer::stop(self);
    }
}

impl FileDesk for Desk {
    fn download_dir(&self, configured: Option<&str>) -> PathBuf {
        let home = home();
        match configured {
            Some(d) => in_home(&home, d),
            None => user_dir(&home, &user_dirs(&home), "DOWNLOAD", "Downloads").join("Glide"),
        }
    }

    fn places(&self) -> Option<Places> {
        let home = home();
        let dirs = user_dirs(&home);
        let of = |key: &str, name: &str| Some(user_dir(&home, &dirs, key, name));
        let named = vec![("Home", Some(home.clone())), ("Desktop", of("DESKTOP", "Desktop")), ("Documents", of("DOCUMENTS", "Documents")), ("Downloads", of("DOWNLOAD", "Downloads"))];
        Some(Places::new(named, own_folders(|k| std::env::var(k).ok())))
    }

    fn copied(&self) -> Result<OnClipboard, String> {
        clipboard::copied_files().or_else(|e| match gnome_clipboard::Shell::new() {
            Ok(gnome) => clipboard::copied_files_on(&gnome),
            Err(_) => Err(e),
        })
    }

    fn promise(&self, paste: Paste) -> Option<Result<Box<dyn Promise>, String>> {
        Some(Placer::start(paste).map(|p| Box::new(p) as Box<dyn Promise>))
    }

    fn locked(&self) -> bool {
        super::lock().is_locked("files")
    }
}

/// On GNOME: promises files through Mutter's clipboard session while screen sharing is allowed.
pub struct Gnome(pub Arc<gnome::Link>);

/// The running session's. A promise outlives its session (`FileDesk::take_over`), and must not hold on to its link.
static LINK: Mutex<Weak<gnome::Link>> = Mutex::new(Weak::new());

impl FileDesk for Gnome {
    fn download_dir(&self, configured: Option<&str>) -> PathBuf {
        Desk.download_dir(configured)
    }

    fn places(&self) -> Option<Places> {
        Desk.places()
    }

    fn copied(&self) -> Result<OnClipboard, String> {
        Desk.copied()
    }

    fn promise(&self, paste: Paste) -> Option<Result<Box<dyn Promise>, String>> {
        self.take_over();
        let open = || {
            clipboard::open().or_else(|_| {
                let link = LINK.lock().unwrap().upgrade().ok_or("the session is over")?;
                link.guarded()?;
                Ok(Box::new(gnome_clipboard::Shell::new()?) as _)
            })
        };
        Some(Placer::start_on(paste, Box::new(open), true).map(|p| Box::new(p) as Box<dyn Promise>))
    }

    fn take_over(&self) {
        *LINK.lock().unwrap() = Arc::downgrade(&self.0);
    }

    fn locked(&self) -> bool {
        Desk.locked()
    }
}

/// The same on a desktop that asks somebody first. The question also covers the lock.
pub struct Asking(pub Arc<dyn Fn() -> Lock + Send + Sync>);

impl FileDesk for Asking {
    fn download_dir(&self, configured: Option<&str>) -> PathBuf {
        Desk.download_dir(configured)
    }

    fn places(&self) -> Option<Places> {
        Desk.places()
    }

    fn copied(&self) -> Result<OnClipboard, String> {
        Desk.copied()
    }

    fn promise(&self, paste: Paste) -> Option<Result<Box<dyn Promise>, String>> {
        Desk.promise(paste)
    }

    fn locked(&self) -> bool {
        (self.0)().is_locked("files")
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| "/".into())
}

/// A folder from the settings; `~` and `$HOME` are the home folder, which is also where a relative one is.
fn in_home(home: &Path, dir: &str) -> PathBuf {
    let rest = ["~", "$HOME"].iter().find_map(|h| dir.strip_prefix(h).filter(|r| r.is_empty() || r.starts_with('/')));
    home.join(rest.map_or(dir, |r| r.trim_start_matches('/')))
}

/// xdg-user-dirs' file.
fn user_dirs(home: &Path) -> String {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    std::fs::read_to_string(config.unwrap_or_else(|| home.join(".config")).join("user-dirs.dirs")).unwrap_or_default()
}

/// The Downloads folder or another one, whatever it is called here. `dirs`: `user_dirs`.
fn user_dir(home: &Path, dirs: &str, key: &str, name: &str) -> PathBuf {
    let key = format!("XDG_{key}_DIR=");
    let of = |l: &str| Some(l.trim().strip_prefix(&key)?.trim_matches('"').trim_end_matches('/').to_string());
    // The home folder itself means that there is none.
    let own = dirs.lines().rev().find_map(of).filter(|d| !d.is_empty()).map(|d| in_home(home, &d)).filter(|d| d != home);
    own.unwrap_or_else(|| home.join(name))
}

/// What file managers offer copied files as; the first is the standard, the second GNOME's own.
pub const FILE_LISTS: [&str; 2] = ["text/uri-list", "x-special/gnome-copied-files"];

/// The files in such a list. What isn't a file on this computer is left out: a browser lists the
/// address of a copied picture the same way.
pub fn listed(list: &[u8]) -> Vec<PathBuf> {
    list.split(|b| matches!(b, b'\n' | b'\r' | 0)).filter_map(path).collect()
}

fn path(uri: &[u8]) -> Option<PathBuf> {
    let (scheme, rest) = uri.split_at_checked(7)?;
    if !scheme.eq_ignore_ascii_case(b"file://") {
        return None;
    }
    let slash = rest.iter().position(|b| *b == b'/')?;
    let (host, path) = rest.split_at(slash);
    let here = host.is_empty() || host.eq_ignore_ascii_case(b"localhost") || std::fs::read("/proc/sys/kernel/hostname").is_ok_and(|h| h.trim_ascii().eq_ignore_ascii_case(host));
    let path = unescaped(path)?;
    (here && !path.contains(&0)).then(|| PathBuf::from(OsString::from_vec(path)))
}

/// Without the %XX. Names needn't be UTF-8.
fn unescaped(s: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'%' {
            let hex = |b: u8| (b as char).to_digit(16);
            out.push((hex(*s.get(i + 1)?)? * 16 + hex(*s.get(i + 2)?)?) as u8);
            i += 3;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_folders_with_keys_are_glides_own() {
        let own = |v: &'static [(&'static str, &'static str)]| own_folders(move |k| v.iter().find(|p| p.0 == k).map(|p| p.1.to_string()));
        let host = PathBuf::from("/h/.config/glide");
        assert!(own(&[("HOME", "/h")]).contains(&host));
        let moved = own(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "/x")]);
        assert!(moved.contains(&host) && moved.contains(&"/x/glide".into()), "{moved:?}");
        let named = own(&[("HOME", "/h"), ("GLIDE_CONFIG_DIR", "/g")]);
        assert!(named.contains(&host) && named.contains(&"/g".into()), "{named:?}");
        // What the host really uses is one of them.
        let real = own_folders(|k| std::env::var(k).ok());
        assert!(crate::host::trust::config_dir().is_none_or(|d| real.contains(&d)), "{real:?}");
    }

    #[test]
    fn lists_of_file_managers() {
        let p = |l: &str| listed(l.as_bytes());
        // Dolphin and the standard, Nautilus' own, and a cut instead of a copy.
        assert_eq!(p("file:///h/me/a%20b.txt\r\nfile:///h/me/%C3%A4\r\n"), [PathBuf::from("/h/me/a b.txt"), "/h/me/ä".into()]);
        assert_eq!(p("copy\nfile:///tmp/x\nfile://localhost/tmp/100%25"), [PathBuf::from("/tmp/x"), "/tmp/100%".into()]);
        assert_eq!(p("cut\nFILE:///tmp/x\0"), [PathBuf::from("/tmp/x")]);
        assert_eq!(listed(b"file:///tmp/%FF")[0].as_os_str().as_encoded_bytes(), b"/tmp/\xff", "a name that isn't UTF-8");
        for none in ["", "# a comment\r\n", "https://example.org/a.png\r\n", "file://elsewhere.example/a", "file:///a%", "file:///a%zz", "file:///a%00b", "file://", "/tmp/x"] {
            assert_eq!(p(none), Vec::<PathBuf>::new(), "{none}");
        }
    }

    #[test]
    fn received_files_go_to_the_downloads_folder() {
        let home = Path::new("/h/me");
        let d = |s: &str| user_dir(home, s, "DOWNLOAD", "Downloads");
        assert_eq!(d(""), Path::new("/h/me/Downloads"));
        assert_eq!(d("# made by xdg-user-dirs-update\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n"), Path::new("/h/me/Téléchargements"));
        assert_eq!(d("XDG_DOWNLOAD_DIR=\"/data/in/\""), Path::new("/data/in"));
        assert_eq!(d("XDG_DOWNLOAD_DIR=\"$HOME/\""), Path::new("/h/me/Downloads"), "none chosen");
        assert_eq!(["~/In", "$HOME/In", "In", "/data/In", "~", "~other/In"].map(|s| in_home(home, s)), ["/h/me/In", "/h/me/In", "/h/me/In", "/data/In", "/h/me/", "/h/me/~other/In"].map(PathBuf::from));
        assert!(Desk.download_dir(None).ends_with("Glide"));
        assert_eq!(Desk.download_dir(Some("/data/In")), Path::new("/data/In"));
    }
}

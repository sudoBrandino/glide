//! The Linux half of the host's file transfer (`host::files`): the files copied in a file manager, and
//! where received ones go.

use super::{clipboard, gnome_clipboard, hyprland, lock};
use crate::host::files::{FileDesk, OnClipboard};
use crate::host::log;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

pub struct Desk;

impl FileDesk for Desk {
    fn download_dir(&self, configured: Option<&str>) -> PathBuf {
        let home = home();
        match configured {
            Some(d) => in_home(&home, d),
            None => {
                let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
                let dirs = config.unwrap_or_else(|| home.join(".config")).join("user-dirs.dirs");
                downloads(&home, &std::fs::read_to_string(dirs).unwrap_or_default()).join("Glide")
            }
        }
    }

    fn copied(&self) -> Result<OnClipboard, String> {
        clipboard::copied_files().or_else(|e| match gnome_clipboard::Shell::new() {
            Ok(gnome) => clipboard::copied_files_on(&gnome),
            Err(_) => Err(e),
        })
    }

    fn locked(&self) -> bool {
        let ask = || hyprland::locked().or_else(lock::locked_now);
        locked(super::screen().locked(), hyprland::is_here() || lock::can_tell(), || ask().or_else(ask))
    }
}

/// Hyprland, GNOME and KDE can always tell, so their silence is no reason to give files away. Other
/// desktops can't.
fn locked(screen: bool, can_tell: bool, answer: impl FnOnce() -> Option<bool>) -> bool {
    screen
        || can_tell
            && answer().unwrap_or_else(|| {
                log("files: the desktop doesn't say whether the screen is locked, so it counts as locked");
                true
            })
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| "/".into())
}

/// A folder from the settings; `~` and `$HOME` are the home folder, which is also where a relative one is.
fn in_home(home: &Path, dir: &str) -> PathBuf {
    let rest = ["~", "$HOME"].iter().find_map(|h| dir.strip_prefix(h).filter(|r| r.is_empty() || r.starts_with('/')));
    home.join(rest.map_or(dir, |r| r.trim_start_matches('/')))
}

/// The Downloads folder, whatever it is called here. `dirs`: xdg-user-dirs' file.
fn downloads(home: &Path, dirs: &str) -> PathBuf {
    let of = |l: &str| Some(l.trim().strip_prefix("XDG_DOWNLOAD_DIR=")?.trim_matches('"').trim_end_matches('/').to_string());
    // The home folder itself means that there is none.
    let own = dirs.lines().rev().find_map(of).filter(|d| !d.is_empty()).map(|d| in_home(home, &d)).filter(|d| d != home);
    own.unwrap_or_else(|| home.join("Downloads"))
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
    fn no_files_while_hyprland_is_locked_or_silent() {
        for (screen, hyprland, answer, want) in [
            (true, false, None, true),
            (false, false, None, false),
            (false, true, Some(false), false),
            (false, true, Some(true), true),
            (false, true, None, true),
        ] {
            assert_eq!(locked(screen, hyprland, || answer), want, "{screen} {hyprland} {answer:?}");
        }
    }

    #[test]
    fn received_files_go_to_the_downloads_folder() {
        let home = Path::new("/h/me");
        let d = |s: &str| downloads(home, s);
        assert_eq!(d(""), Path::new("/h/me/Downloads"));
        assert_eq!(d("# made by xdg-user-dirs-update\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n"), Path::new("/h/me/Téléchargements"));
        assert_eq!(d("XDG_DOWNLOAD_DIR=\"/data/in/\""), Path::new("/data/in"));
        assert_eq!(d("XDG_DOWNLOAD_DIR=\"$HOME/\""), Path::new("/h/me/Downloads"), "none chosen");
        assert_eq!(["~/In", "$HOME/In", "In", "/data/In", "~", "~other/In"].map(|s| in_home(home, s)), ["/h/me/In", "/h/me/In", "/h/me/In", "/data/In", "/h/me/", "/h/me/~other/In"].map(PathBuf::from));
        assert!(Desk.download_dir(None).ends_with("Glide"));
        assert_eq!(Desk.download_dir(Some("/data/In")), Path::new("/data/In"));
    }
}

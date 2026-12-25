//! The Windows half of the host's file transfer (`host::files`).

use crate::host::files::{FileDesk, OnClipboard, Promise};
use crate::host::folders::Places;
use crate::paste::Paste;
use crate::win::clipboard::Formats;
use crate::win::files::{default_download_dir, expand_env, known_folder};
use crate::win::paste::Placer;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};

/// How long another program may keep the clipboard to itself.
const OPEN_LIMIT: Duration = Duration::from_secs(2);

pub struct Desk;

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
        configured.map_or_else(default_download_dir, |d| PathBuf::from(expand_env(d)))
    }

    fn places(&self) -> Option<Places> {
        use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Profile};
        let named = [("Home", FOLDERID_Profile), ("Desktop", FOLDERID_Desktop), ("Documents", FOLDERID_Documents), ("Downloads", FOLDERID_Downloads)];
        Some(Places::new(named.iter().map(|(n, id)| (*n, known_folder(id))).collect(), own_folders()))
    }

    fn promise(&self, paste: Paste) -> Option<Result<Box<dyn Promise>, String>> {
        Some(Placer::start(paste).map(|p| Box::new(p) as Box<dyn Promise>))
    }

    fn copied(&self) -> Result<OnClipboard, String> {
        let until = Instant::now() + OPEN_LIMIT;
        // SAFETY: closed below, on this thread.
        while let Err(e) = unsafe { OpenClipboard(None) } {
            if Instant::now() >= until {
                return Err(format!("another program keeps it locked ({})", super::hr(&e)));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: the clipboard is open.
        unsafe {
            let formats = Formats::register();
            let on = OnClipboard { concealed: formats.private().is_some(), paths: formats.files().unwrap_or_default() };
            let _ = CloseClipboard();
            Ok(on)
        }
    }

    fn locked(&self) -> bool {
        super::desktop::lock().is_locked("files")
    }
}

/// Where Glide keeps settings and keys: also those of an install from the Store, whose folders Windows puts elsewhere.
fn own_folders() -> Vec<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut own: Vec<PathBuf> = crate::config::config_dir().into_iter().chain(env("APPDATA").map(|p| p.join("Glide"))).collect();
    if let Some(local) = env("LOCALAPPDATA") {
        let packages = std::fs::read_dir(local.join("Packages")).into_iter().flatten().flatten().map(|e| e.path());
        own.extend(packages.filter(|p| ["Roaming", "Local"].iter().any(|k| p.join("LocalCache").join(k).join("Glide").is_dir())));
        own.push(local.join("Glide"));
    }
    own
}

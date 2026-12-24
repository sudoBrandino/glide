//! The Windows half of the host's file transfer (`host::files`).

use super::{desktop, saver};
use crate::host::files::{FileDesk, OnClipboard, Promise};
use crate::host::log;
use crate::host::screen::Screen;
use crate::paste::Paste;
use crate::win::clipboard::Formats;
use crate::win::files::{default_download_dir, expand_env};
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
        // The saver first: if it ends meanwhile, what comes after it is seen below.
        if saver::asks_for_password() {
            return true;
        }
        // Protected: a moment ago Windows switched to a screen of its own, and it isn't clear yet
        // whether that is the lock screen.
        let screen = desktop::screen();
        if screen.locked() || screen == Screen::Protected {
            return true;
        }
        desktop::lock_state().unwrap_or_else(|| {
            log("files: Windows doesn't say whether this PC is locked, so it counts as locked");
            true
        })
    }
}

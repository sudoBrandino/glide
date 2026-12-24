//! GNOME's clipboard, through a Mutter remote desktop session of its own: GNOME has no protocol for
//! it, and the session with the picture ends with every change of the display.
//!
//! GNOME keeps copies of text and pictures by itself, so what the viewer copied stays without Glide.
//! That goes for secrets too, so those are replaced before the session ends.

use super::bus::{options, Bus};
use super::clipboard::{paste, Board, Copied};
use super::gnome::{REMOTE, REMOTE_PATH, REMOTE_SESSION};
use super::wl::{wait_fd, Wake};
use dbus::arg::{PropMap, RefArg};
use dbus::message::MatchRule;
use dbus::Path;
use std::io::PipeReader;
use std::os::fd::OwnedFd;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// What clears the clipboard: without any owner GNOME would put its copy back.
const NOTHING: &str = "application/x-glide-nothing";
const IDLE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Seen {
    changes: u64,
    types: Vec<String>,
    /// Pastes to serve: the type and Mutter's number.
    wanted: Vec<(String, u32)>,
    closed: bool,
}

pub struct Shell {
    bus: Arc<Bus>,
    path: Path<'static>,
    seen: Arc<Mutex<Seen>>,
    content: Option<Copied>,
    secret: bool,
    pastes: Arc<AtomicUsize>,
}

fn lock(s: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    s.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shell {
    pub fn new() -> Result<Shell, String> {
        let bus = Bus::session()?;
        let (path,): (Path,) = bus.call(REMOTE, REMOTE_PATH, REMOTE, "CreateSession", ())?;
        let seen = Arc::new(Mutex::new(Seen::default()));
        let rule = |signal| MatchRule::new_signal(REMOTE_SESSION, signal).with_path(path.clone());
        let failed = |e: dbus::Error| e.to_string();
        let s = seen.clone();
        bus.0.add_match(rule("SelectionOwnerChanged"), move |(about,): (PropMap,), _, _| {
            let mut s = lock(&s);
            s.types = about.get("mime-types").map(|v| texts(&*v.0)).unwrap_or_default();
            s.changes += 1;
            true
        }).map_err(failed)?;
        let s = seen.clone();
        bus.0.add_match(rule("SelectionTransfer"), move |(mime, serial): (String, u32), _, _| {
            lock(&s).wanted.push((mime, serial));
            true
        }).map_err(failed)?;
        let s = seen.clone();
        bus.0.add_match(rule("Closed"), move |(): (), _, _| {
            lock(&s).closed = true;
            true
        }).map_err(failed)?;
        bus.call::<()>(REMOTE, &path, REMOTE_SESSION, "Start", ())?;
        bus.call::<()>(REMOTE, &path, REMOTE_SESSION, "EnableClipboard", (options([]),))?;
        // Mutter reports the current content first; this answer comes after it.
        let _: String = bus.get(REMOTE, &path, REMOTE_SESSION, "SessionId")?;
        Ok(Shell { bus: Arc::new(bus), path, seen, content: None, secret: false, pastes: Arc::default() })
    }

    fn call<R: dbus::arg::ReadAll>(&self, method: &str, args: impl dbus::arg::AppendAll) -> Result<R, String> {
        self.bus.call(REMOTE, &self.path, REMOTE_SESSION, method, args)
    }

    fn select(&self, types: Vec<String>) -> Result<(), String> {
        self.call("SetSelection", (options([("mime-types", Box::new(types))]),))
    }

    /// Hands Glide's content to the apps that paste. True = there were some.
    fn serve(&self) -> bool {
        let wanted = std::mem::take(&mut lock(&self.seen).wanted);
        for (mime, serial) in &wanted {
            // Err = the app has given up.
            let Ok((fd,)) = self.call::<(std::fs::File,)>("SelectionWrite", (*serial,)) else { continue };
            let data = self.content.as_ref().map_or_else(|| Arc::from(&[][..]), |c| c.get(mime));
            let (bus, path, serial) = (self.bus.clone(), self.path.clone(), *serial);
            paste(data, OwnedFd::from(fd), &self.pastes, move |whole| {
                let _ = bus.tell(REMOTE, &path, REMOTE_SESSION, "SelectionWriteDone", (serial, whole));
            });
        }
        !wanted.is_empty()
    }
}

/// The strings in a value, however deep.
fn texts(v: &dyn RefArg) -> Vec<String> {
    match (v.as_str(), v.as_iter()) {
        (Some(s), _) => vec![s.to_string()],
        (None, Some(all)) => all.flat_map(|v| texts(v)).collect(),
        _ => Vec::new(),
    }
}

impl Board for Shell {
    fn changes(&self) -> u64 {
        lock(&self.seen).changes
    }

    fn types(&self) -> Option<Vec<String>> {
        Some(lock(&self.seen).types.clone()).filter(|t| !t.is_empty() && !t.iter().any(|t| t == NOTHING))
    }

    fn ask(&self, mime: &str) -> Result<PipeReader, String> {
        match self.call::<(std::fs::File,)>("SelectionRead", (mime,)) {
            Ok((f,)) => Ok(PipeReader::from(OwnedFd::from(f))),
            // Something else was copied meanwhile, or nothing is there any more: an empty content.
            Err(_) if self.bus.0.channel().is_connected() => std::io::pipe().map(|(r, _)| r).map_err(|e| format!("pipe: {e}")),
            Err(e) => Err(e),
        }
    }

    fn clear(&mut self) -> Result<(), String> {
        (self.content, self.secret) = (None, false);
        self.select(vec![NOTHING.into()])
    }

    fn set(&mut self, types: Vec<String>, content: Copied, secret: bool) -> Result<(), String> {
        (self.content, self.secret) = (Some(content), secret);
        self.select(types)
    }

    fn stays(&self) -> bool {
        false
    }

    fn wait(&mut self, wake: &Wake) -> Result<(), String> {
        let before = self.changes();
        self.bus.read()?;
        if lock(&self.seen).closed {
            return Err("GNOME ended the clipboard connection, as it does when it locks".into());
        }
        if self.serve() || self.changes() != before {
            return Ok(());
        }
        wait_fd(self.bus.socket(), IDLE, wake)
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // Only what is still there: `types` names it.
        if self.secret && self.types().is_some_and(|t| super::clipboard::is_own(&t)) {
            let _ = self.select(vec![NOTHING.into()]);
        }
        let _ = self.call::<()>("Stop", ());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::Variant;

    #[test]
    fn finds_the_types_in_mutters_answer() {
        // `<(['a', 'b'],)>`
        let v = Variant(Box::new((vec!["a".to_string(), "b".to_string()],)) as Box<dyn RefArg>);
        assert_eq!(texts(&v), ["a", "b"]);
        assert_eq!(texts(&Variant(Box::new(true) as Box<dyn RefArg>)), [""; 0]);
    }
}

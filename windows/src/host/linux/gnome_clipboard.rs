//! GNOME's clipboard, through a Mutter remote desktop session of its own: GNOME has no protocol for
//! it, and the session with the picture ends with every change of the display.
//!
//! GNOME keeps copies of text and pictures by itself, so what the viewer copied stays without Glide.
//! That goes for secrets too, so those are replaced before the session ends.

use super::bus::{options, Bus};
use super::clipboard::{is_secret, paste, read, Board, Copied, PNG, PROMISED, READ_LIMIT, SECRET, TEXT};
use super::gnome::{REMOTE, REMOTE_PATH, REMOTE_SESSION};
use super::wl::{wait_fd, Wake};
use dbus::arg::{PropMap, RefArg};
use dbus::Path;
use crate::protocol::CLIPBOARD_MAX_BYTES;
use std::cell::Cell;
use std::io::PipeReader;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// What clears the clipboard: without any owner GNOME would put its copy back.
const NOTHING: &str = "application/x-glide-nothing";
const IDLE: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Seen {
    changes: u64,
    types: Vec<String>,
    kept: Kept,
    /// Pastes to serve: the type and Mutter's number.
    wanted: Vec<(String, u32)>,
    closed: bool,
}

/// When the program ends that something was copied in, GNOME puts its own copy there, in one form only. The
/// mark of a secret is lost with the others.
#[derive(Default)]
pub struct Kept {
    secret: bool,
}

impl Kept {
    /// What is there now comes in `types`: marks GNOME's copy of a secret again.
    pub fn look(&mut self, types: &mut Vec<String>) {
        if types.iter().any(|t| t == PROMISED) {
            // Marked only to keep it out of clipboard histories. GNOME makes no copy of files, but may still
            // have one of what was there before.
        } else if is_secret(types) {
            self.secret = true;
        } else if self.secret && types.len() == 1 && types[0] != NOTHING {
            types.push(SECRET.into());
        } else if !types.is_empty() {
            self.secret = false;
        }
    }
}

pub struct Shell {
    bus: Arc<Bus>,
    path: Path<'static>,
    seen: Arc<Mutex<Seen>>,
    content: Option<Copied>,
    secret: bool,
    /// `changes` when `types` was asked last: what `ask` reads has to be the same content.
    described: Cell<u64>,
    pastes: Arc<AtomicUsize>,
}

fn lock(s: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    s.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shell {
    pub fn new() -> Result<Shell, String> {
        super::stop::check()?;
        Shell::open()
    }

    /// Also after somebody stopped the sharing: a secret still has to go.
    fn open() -> Result<Shell, String> {
        let bus = Bus::session()?;
        let (path,): (Path,) = bus.call(REMOTE, REMOTE_PATH, REMOTE, "CreateSession", ())?;
        // The next one goes on counting: `ClipSync` must not take its content for the last one's.
        static OPENED: AtomicU64 = AtomicU64::new(0);
        let seen = Arc::new(Mutex::new(Seen { changes: OPENED.fetch_add(1 << 32, Ordering::Relaxed), ..Seen::default() }));
        let s = seen.clone();
        bus.on(REMOTE, Some(&path), REMOTE_SESSION, "SelectionOwnerChanged", move |(about,): (PropMap,), _| {
            let mut s = lock(&s);
            let mut types = about.get("mime-types").map(|v| texts(&*v.0)).unwrap_or_default();
            s.kept.look(&mut types);
            s.types = types;
            s.changes += 1;
        })?;
        let s = seen.clone();
        bus.on(REMOTE, Some(&path), REMOTE_SESSION, "SelectionTransfer", move |(mime, serial): (String, u32), _| lock(&s).wanted.push((mime, serial)))?;
        let s = seen.clone();
        bus.on(REMOTE, Some(&path), REMOTE_SESSION, "Closed", move |(): (), _| lock(&s).closed = true)?;
        bus.call::<()>(REMOTE, &path, REMOTE_SESSION, "Start", ())?;
        bus.call::<()>(REMOTE, &path, REMOTE_SESSION, "EnableClipboard", (options([]),))?;
        // Mutter reports the current content before this answer. It isn't a change.
        let _: String = bus.get(REMOTE, &path, REMOTE_SESSION, "SessionId")?;
        bus.read()?;
        Ok(Shell { bus: Arc::new(bus), path, seen, content: None, secret: false, described: Cell::new(0), pastes: Arc::default() })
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
            let data = self.content.as_ref().map_or_else(|| Box::new(|| Arc::from(&[][..])) as _, |c| c.get(mime));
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
        (None, Some(all)) => all.flat_map(texts).collect(),
        _ => Vec::new(),
    }
}

impl Board for Shell {
    fn changes(&self) -> u64 {
        lock(&self.seen).changes
    }

    fn types(&self) -> Option<Vec<String>> {
        let seen = lock(&self.seen);
        self.described.set(seen.changes);
        Some(seen.types.clone()).filter(|t| !t.is_empty() && !t.iter().any(|t| t == NOTHING))
    }

    fn ask(&self, mime: &str) -> Result<PipeReader, String> {
        match self.call::<(std::fs::File,)>("SelectionRead", (mime,)) {
            // Mutter reports a change before it answers. What was copied since `types` can be a secret,
            // so it isn't read as if it were what `types` said.
            Ok((f,)) if self.changes() == self.described.get() => Ok(PipeReader::from(OwnedFd::from(f))),
            // That, or nothing is there any more: an empty content.
            Ok(_) => std::io::pipe().map(|(r, _)| r).map_err(|e| format!("pipe: {e}")),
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

    fn clear_promise(&mut self) -> Result<(), String> {
        // Round-trip so any `SelectionOwnerChanged` from our own `SetSelection` or a user copy
        // since then has arrived before we check whether our promise is still on the clipboard.
        let _: String = self.bus.get(REMOTE, &self.path, REMOTE_SESSION, "SessionId")?;
        self.bus.read()?;
        if self.types().is_some_and(|t| t.iter().any(|m| m == PROMISED)) {
            self.clear()?;
        }
        Ok(())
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

    fn arrived(&mut self) -> Result<(), String> {
        self.bus.read()
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // Without the session GNOME may already say that the content is its own copy.
        let closed = lock(&self.seen).closed;
        let there = || self.types().is_some_and(|t| super::clipboard::is_own(&t));
        if self.secret && (closed || there() && self.select(vec![NOTHING.into()]).is_err()) {
            // GNOME ended the session because the screen went blank. It clears the clipboard when it
            // locks, but not then.
            self.content.take().into_iter().for_each(forget);
        }
        let _ = self.call::<()>("Stop", ());
    }
}

/// Takes `secret` out of GNOME's copy of the clipboard, as soon as GNOME lets Glide at it.
pub fn forget(secret: Copied) {
    // Content of an app that doesn't hand it over isn't GNOME's copy.
    let mut unread = 0;
    // Without a session bus the desktop is gone, and the clipboard with it.
    while unread < 5 && Bus::session().is_ok_and(|b| b.has(REMOTE)) {
        if let Ok(s) = Shell::open() {
            let types = s.types().unwrap_or_default();
            let Some(mime) = [TEXT[0], PNG].into_iter().find(|m| types.iter().any(|t| t == m)) else { return };
            match s.ask(mime).and_then(|r| read(r, CLIPBOARD_MAX_BYTES + 1, READ_LIMIT, &AtomicBool::new(false))) {
                Ok(t) if !t.is_empty() && t == *secret.get(mime)() => {
                    if s.select(vec![NOTHING.into()]).is_ok() {
                        return;
                    }
                }
                // Something else was copied.
                Ok(t) if !t.is_empty() => return,
                _ => unread += 1,
            }
        }
        std::thread::sleep(RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::Variant;

    #[test]
    fn gnomes_copy_of_a_secret_is_one_too() {
        let mut k = Kept::default();
        let mut look = |t: &[&str]| {
            let mut t = t.iter().map(|t| t.to_string()).collect();
            k.look(&mut t);
            is_secret(&t)
        };
        assert!(!look(&[TEXT[0]]));
        assert!(look(&[TEXT[0], TEXT[2], SECRET]));
        assert!(!look(&[]), "for a moment nothing is there");
        assert!(look(&[TEXT[0]]) && look(&[TEXT[0]]));
        assert!(!look(&[TEXT[0], TEXT[2]]), "something else was copied");
        assert!(!look(&[TEXT[0]]));
        assert!(look(&[PNG, SECRET]) && !look(&[NOTHING]) && !look(&[TEXT[0]]));
        look(&[PROMISED, SECRET, "text/uri-list"]);
        assert!(!look(&[PNG]), "a screenshot after files of the other computer");
        assert!(look(&[TEXT[0], SECRET]));
        look(&[PROMISED, SECRET, "text/uri-list"]);
        assert!(look(&[TEXT[0]]), "GNOME's copy of the secret before them");
    }

    #[test]
    fn finds_the_types_in_mutters_answer() {
        // `<(['a', 'b'],)>`
        let v = Variant(Box::new((vec!["a".to_string(), "b".to_string()],)) as Box<dyn RefArg>);
        assert_eq!(texts(&v), ["a", "b"]);
        assert_eq!(texts(&Variant(Box::new(true) as Box<dyn RefArg>)), [""; 0]);
    }
}

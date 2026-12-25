//! The desktop's clipboard, through `ext-data-control-v1`: it needs no focused window. A thread of
//! its own waits for changes; nothing polls. GNOME doesn't have that protocol: `Board` is what its
//! own way (`gnome_clipboard.rs`) and this one have in common.
//!
//! On Wayland the app that content was copied in hands it out itself, on every paste. For what the
//! viewer copied that is Glide, so the thread stays after the session for as long as the clipboard
//! holds that content.

use super::files::{listed, FILE_LISTS};
use super::wl::{connect, take_arrived, wait, wait_until, Wake};
use crate::clipboard::{png_trim, to_wire_text, LocalClip};
use crate::host::clipboard::{Apply, ClipSync};
use crate::host::files::OnClipboard;
use crate::host::log;
use crate::host::session::ClipboardTask;
use crate::protocol::{ClipboardData, ClipboardPrivacy, CLIPBOARD_MAX_BYTES};
use std::io::{PipeReader, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

/// Text, best first.
pub const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub const PNG: &str = "image/png";
/// Password managers mark secrets with it (value `secret`), and clipboard histories skip those.
/// The type alone counts, whatever its value: when in doubt, it is a secret.
pub const SECRET: &str = "x-kde-passwordManagerHint";
/// Marks what Glide itself put on the clipboard; the number names the content.
const OWN: &str = "application/x-glide-copy-";

/// A desktop's clipboard, however it is reached.
pub trait Board: Send {
    /// Counts what the desktop reported.
    fn changes(&self) -> u64;
    /// The types its content comes in; None = empty.
    fn types(&self) -> Option<Vec<String>>;
    /// Has the app that something was copied in hand it over. Err = the desktop is gone.
    fn ask(&self, mime: &str) -> Result<PipeReader, String>;
    fn clear(&mut self) -> Result<(), String>;
    /// Puts Glide's content there. `secret`: it goes with this object.
    fn set(&mut self, types: Vec<String>, content: Copied, secret: bool) -> Result<(), String>;
    /// Ordinary content of Glide's is there, and would be gone without this object.
    fn stays(&self) -> bool;
    /// Something else may be there since this was asked last, which can't be read and isn't a change.
    fn unknown(&mut self) -> bool {
        false
    }
    /// Whether anything of it is sent, and secrets too. What isn't sent has no reason to be read.
    fn sends(&mut self, _any: bool, _secrets: bool) {}
    /// This computer was locked since the content before this one, which the desktop reported only now.
    fn was_locked(&mut self) -> bool {
        false
    }
    /// Takes in what the desktop has reported so far, without waiting.
    fn arrived(&mut self) -> Result<(), String>;
    /// Waits for a change, a paste or `wake`. Err = the desktop is gone.
    fn wait(&mut self, wake: &Wake) -> Result<(), String>;
}

pub type Open = Box<dyn Fn() -> Result<Box<dyn Board>, String> + Send>;

/// The clipboard on a desktop that shows it to every program.
pub fn open() -> Result<Box<dyn Board>, String> {
    Ok(Box::new(Link::new()?))
}

/// Names the clipboard's current content.
fn marker(b: &dyn Board) -> u64 {
    b.types().and_then(|t| own_marker(&t)).unwrap_or(b.changes())
}

const START: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(1);
const IDLE: Duration = Duration::from_secs(60);
/// The app that content was copied in has to hand it over within this time.
pub const READ_LIMIT: Duration = Duration::from_secs(5);
/// The longest list of files, in bytes.
const FILE_LIST_MAX: usize = CLIPBOARD_MAX_BYTES;
/// An app that stops reading what it pastes is given up on after this long.
const WRITE_STALL: Duration = Duration::from_secs(10);
/// Pastes served at the same time.
const MAX_PASTES: usize = 16;

/// Markers of Glide's own contents (`ClipSync`), apart from those of the changes others made.
const OWN_MARKER: u64 = 1 << 63;

/// Numbers Glide's contents. They start somewhere random: the host and a viewer on the same computer
/// must not take each other's for their own.
fn next_own() -> u64 {
    static COUNT: OnceLock<AtomicU64> = OnceLock::new();
    let start = || AtomicU64::new(u64::from_le_bytes(crate::handshake::random32()[..8].try_into().unwrap()));
    COUNT.get_or_init(start).fetch_add(1, Ordering::SeqCst) & !OWN_MARKER
}

#[derive(Default)]
struct Shared {
    /// The latest from the viewer, not applied yet.
    incoming: Mutex<Option<(ClipboardData, ClipboardPrivacy)>>,
    /// A changed setting, not applied yet: sync at all, and secrets too.
    sharing: Mutex<Option<(bool, bool)>>,
    ended: AtomicBool,
}

pub struct Clipboard {
    shared: Arc<Shared>,
    wake: Arc<Wake>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Clipboard {
    pub fn start(sync: ClipSync) -> Result<Clipboard, String> {
        Clipboard::start_on(sync, Box::new(open), false)
    }

    /// On the clipboard that `open` opens, again whenever the desktop is gone. `later`: also when it
    /// can't be opened yet.
    pub fn start_on(mut sync: ClipSync, open: Open, later: bool) -> Result<Clipboard, String> {
        let shared = Arc::new(Shared::default());
        let wake = Arc::new(Wake::new().map_err(|e| format!("eventfd: {e}"))?);
        let mut board = open();
        if !later {
            board = Ok(board?);
        }
        sync.on_wayland();
        sync.start(board.as_ref().map_or(0, |b| marker(b.as_ref())));
        let (s, w) = (shared.clone(), wake.clone());
        let thread = std::thread::Builder::new()
            .name("glide-clipboard".into())
            .spawn(move || {
                let mut last_error = String::new();
                loop {
                    let had = board.is_ok();
                    let e = match &mut board {
                        Ok(b) => match run(b.as_mut(), &s, &w, &mut sync) {
                            Err(e) => e,
                            Ok(()) => return,
                        },
                        Err(e) => std::mem::take(e),
                    };
                    // The desktop is gone, and what it held for the viewer with it.
                    board = loop {
                        if s.ended.load(Ordering::SeqCst) {
                            return;
                        }
                        if e != last_error {
                            log(&format!("clipboard: {e}; retrying"));
                            last_error.clone_from(&e);
                        }
                        std::thread::sleep(RETRY);
                        if let Ok(b) = open() {
                            break Ok(b);
                        }
                    };
                    // What was copied meanwhile stays here: GNOME ends this one when it locks.
                    if let Some(b) = board.as_ref().ok().filter(|_| had) {
                        sync.locked_meanwhile(marker(b.as_ref()));
                    }
                }
            })
            .map_err(|e| format!("thread: {e}"))?;
        Ok(Clipboard { shared, wake, thread: Some(thread) })
    }

    /// The setting changed: see `ClipSync::set_sharing`.
    pub fn set_sharing(&self, on: bool, concealed: bool) {
        *self.shared.sharing.lock().unwrap() = Some((on, concealed));
        self.wake.wake();
    }

    /// Ends the sync. The thread stays for as long as the clipboard holds what the other computer copied.
    pub fn end(&self) {
        self.shared.ended.store(true, Ordering::SeqCst);
        self.wake.wake();
    }

    /// Ended, and nothing of it is on the clipboard any more.
    pub fn done(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Ends the sync. Content of the other computer that is still on the clipboard would go with this
    /// process: waits until something else is copied. `holding` hears that it does.
    pub fn finish(mut self, holding: impl FnOnce()) {
        let thread = self.thread.take();
        drop(self);
        let Some(t) = thread else { return };
        let soon = Instant::now() + Duration::from_millis(300);
        while !t.is_finished() && Instant::now() < soon {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !t.is_finished() {
            holding();
        }
        let _ = t.join();
    }
}

impl Shared {
    fn apply_sharing(&self, sync: &mut ClipSync) {
        if let Some((on, concealed)) = self.sharing.lock().unwrap().take() {
            sync.set_sharing(on, concealed);
        }
    }
}

impl ClipboardTask for Clipboard {
    fn apply(&self, d: ClipboardData, privacy: ClipboardPrivacy) {
        *self.shared.incoming.lock().unwrap() = Some((d, privacy));
        self.wake.wake();
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.end();
    }
}

/// What Glide hands out when an app pastes.
#[derive(Clone, Default)]
pub struct Copied {
    text: Option<Arc<[u8]>>,
    png: Option<Arc<[u8]>>,
}

impl Copied {
    pub fn get(&self, mime: &str) -> Arc<[u8]> {
        let c = match mime {
            PNG => self.png.clone(),
            SECRET => Some(Arc::from(&b"secret"[..])),
            m if TEXT.contains(&m) => self.text.clone(),
            _ => None,
        };
        c.unwrap_or_else(|| Arc::from(&[][..]))
    }
}

type Mimes = Mutex<Vec<String>>;

#[derive(Default)]
struct State {
    /// The clipboard's content; None = empty.
    offer: Option<ExtDataControlOfferV1>,
    /// Counts what the desktop reported.
    changes: u64,
    /// Glide's content while it is on the clipboard.
    source: Option<ExtDataControlSourceV1>,
    /// `source` is a secret of the viewer's.
    secret: bool,
    pastes: Arc<AtomicUsize>,
    finished: bool,
}

fn own_marker(mimes: &[String]) -> Option<u64> {
    mimes.iter().find_map(|m| m.strip_prefix(OWN)?.parse::<u64>().ok()).map(|n| n | OWN_MARKER)
}

/// A password manager marked it.
pub fn is_secret(types: &[String]) -> bool {
    types.iter().any(|t| t == SECRET)
}

/// Glide put it there.
pub fn is_own(types: &[String]) -> bool {
    own_marker(types).is_some()
}

fn mimes(o: &ExtDataControlOfferV1) -> Vec<String> {
    o.data::<Mimes>().map(|m| m.lock().unwrap().clone()).unwrap_or_default()
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtDataControlDeviceV1, ()> for State {
    fn event(s: &mut Self, _: &ExtDataControlDeviceV1, ev: ext_data_control_device_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use ext_data_control_device_v1::Event;
        match ev {
            Event::Selection { id } => {
                if let Some(old) = std::mem::replace(&mut s.offer, id) {
                    old.destroy();
                }
                s.changes += 1;
            }
            // Text selected with the mouse isn't copied.
            Event::PrimarySelection { id: Some(o) } => o.destroy(),
            Event::Finished => s.finished = true,
            _ => {}
        }
    }
    event_created_child!(State, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, Mimes::default()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, Mimes> for State {
    fn event(_: &mut Self, _: &ExtDataControlOfferV1, ev: ext_data_control_offer_v1::Event, mimes: &Mimes, _: &Connection, _: &QueueHandle<Self>) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = ev {
            let mut m = mimes.lock().unwrap();
            // Far more than any app offers.
            if m.len() < 1000 {
                m.push(mime_type);
            }
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, Copied> for State {
    fn event(s: &mut Self, source: &ExtDataControlSourceV1, ev: ext_data_control_source_v1::Event, copied: &Copied, _: &Connection, _: &QueueHandle<Self>) {
        use ext_data_control_source_v1::Event;
        match ev {
            Event::Send { mime_type, fd } => paste(copied.get(&mime_type), fd, &s.pastes, |_| ()),
            // Something else was copied.
            Event::Cancelled => {
                source.destroy();
                if s.source.as_ref() == Some(source) {
                    s.source = None;
                }
            }
            _ => {}
        }
    }
}
delegate_noop!(State: ExtDataControlManagerV1);
delegate_noop!(State: ignore wl_seat::WlSeat);

struct Link {
    q: EventQueue<State>,
    state: State,
    manager: ExtDataControlManagerV1,
    device: ExtDataControlDeviceV1,
}

impl Link {
    fn new() -> Result<Link, String> {
        let conn = connect()?;
        let (globals, mut q) = registry_queue_init::<State>(&conn).map_err(|e| format!("no Wayland desktop: {e}"))?;
        let qh = q.handle();
        let need = |e: wayland_client::globals::BindError| format!("this desktop doesn't share its clipboard ({e})");
        let manager: ExtDataControlManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(need)?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).map_err(need)?;
        let device = manager.get_data_device(&seat, &qh, ());
        let mut state = State::default();
        // The desktop reports the current content first.
        wait_until(&mut q, &mut state, START, "clipboard", |s| s.changes > 0 || s.finished)?;
        Ok(Link { q, state, manager, device })
    }
}

impl Board for Link {
    fn changes(&self) -> u64 {
        self.state.changes
    }

    fn types(&self) -> Option<Vec<String>> {
        self.state.offer.as_ref().map(mimes)
    }

    fn ask(&self, mime: &str) -> Result<PipeReader, String> {
        let (r, w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
        if let Some(offer) = &self.state.offer {
            offer.receive(mime.into(), w.as_fd());
        }
        self.q.flush().map_err(|e| format!("the Wayland connection ended: {e}"))?;
        Ok(r)
    }

    fn clear(&mut self) -> Result<(), String> {
        self.device.set_selection(None);
        self.q.flush().map_err(|e| format!("the Wayland connection ended: {e}"))
    }

    fn set(&mut self, types: Vec<String>, content: Copied, secret: bool) -> Result<(), String> {
        let source = self.manager.create_data_source(&self.q.handle(), content);
        types.into_iter().for_each(|t| source.offer(t));
        self.device.set_selection(Some(&source));
        self.state.source = Some(source);
        self.state.secret = secret;
        self.q.flush().map_err(|e| format!("the Wayland connection ended: {e}"))
    }

    fn stays(&self) -> bool {
        self.state.source.is_some() && !self.state.secret
    }

    fn wait(&mut self, wake: &Wake) -> Result<(), String> {
        if self.state.finished {
            return Err("the desktop ended the clipboard connection".into());
        }
        wait(&mut self.q, &mut self.state, IDLE, Some(wake))
    }

    fn arrived(&mut self) -> Result<(), String> {
        take_arrived(&mut self.q, &mut self.state)
    }
}

/// Runs until the session has ended and the clipboard holds nothing of it any more, or the desktop is
/// gone (Err). A secret doesn't outlive the session, because the viewer can't clear it any more: it
/// goes with this connection to the desktop.
fn run(board: &mut dyn Board, shared: &Shared, wake: &Wake, sync: &mut ClipSync) -> Result<(), String> {
    let mut seen = board.changes();
    loop {
        let ended = shared.ended.load(Ordering::SeqCst);
        if ended && !board.stays() {
            return Ok(());
        }
        if !ended {
            shared.apply_sharing(sync);
            let (any, secrets) = sync.sends();
            board.sends(any, secrets);
            if let Some((d, privacy)) = shared.incoming.lock().unwrap().take() {
                apply(board, sync, d, privacy)?;
            }
            if board.unknown() {
                sync.unsent();
            }
            if seen != board.changes() {
                seen = board.changes();
                if board.was_locked() && sync.locked_meanwhile(marker(board)) {
                    continue;
                }
                let watch = sync.watch();
                changed(board, shared, sync)?;
                if watch.is_some_and(|w| w.was_locked()) {
                    board.arrived()?;
                    if sync.locked_meanwhile(marker(board)) {
                        seen = board.changes();
                    }
                }
                continue; // it may have changed again meanwhile
            }
        }
        board.wait(wake)?;
    }
}

fn apply(board: &mut dyn Board, sync: &mut ClipSync, d: ClipboardData, privacy: ClipboardPrivacy) -> Result<(), String> {
    let Some(a) = sync.incoming(d, privacy, marker(board)) else { return Ok(()) };
    match a {
        Apply::Clear => {
            board.clear()?;
            sync.applied(marker(board));
        }
        Apply::Set { text, png, concealed } => {
            let n = next_own();
            let mut types = vec![format!("{OWN}{n}")];
            if text.is_some() {
                types.extend(TEXT.map(String::from));
            }
            if png.is_some() {
                types.push(PNG.into());
            }
            if concealed {
                types.push(SECRET.into());
            }
            let copied = Copied { text: text.map(|t| Arc::from(t.into_bytes())), png: png.map(Arc::from) };
            board.set(types, copied, concealed)?;
            sync.applied(n | OWN_MARKER);
        }
    }
    Ok(())
}

/// The clipboard's content changed: sends it if the viewer should have it.
fn changed(board: &dyn Board, shared: &Shared, sync: &mut ClipSync) -> Result<(), String> {
    let marker = marker(board);
    if !sync.may_look(marker) {
        return Ok(());
    }
    let Some(types) = board.types() else {
        sync.emptied(marker);
        return Ok(());
    };
    let concealed = is_secret(&types);
    let list = FILE_LISTS.iter().find(|t| types.iter().any(|m| m == *t));
    let announce = list.is_some() && sync.changed_to_files(marker, concealed);
    if !announce && !sync.changed(marker, concealed) {
        return Ok(());
    }
    let files = match list {
        Some(l) => read_files(board.ask(l)?, &shared.ended),
        None => Ok(Vec::new()),
    };
    let files = files.inspect_err(|e| log(&format!("clipboard: copied files not read: {e}")));
    if announce && !files.as_ref().is_ok_and(|f| f.is_empty()) {
        sync.files(files.unwrap_or_default(), marker);
        return Ok(());
    }
    if files.is_ok_and(|f| !f.is_empty()) {
        // File managers offer the paths as text too, which mean nothing on the other computer.
        sync.unsent();
        return Ok(());
    }
    if announce && !sync.not_files(concealed) {
        return Ok(());
    }
    let text = TEXT.iter().find(|t| types.iter().any(|m| m == *t)).copied();
    let png = types.iter().any(|t| t == PNG).then_some(PNG);
    for mime in text.into_iter().chain(png) {
        // One byte more than allowed if it is too much.
        let bytes = match read(board.ask(mime)?, CLIPBOARD_MAX_BYTES + 1, READ_LIMIT, &shared.ended) {
            Ok(b) => b,
            Err(e) => {
                log(&format!("clipboard: {mime} not sent: {e}"));
                break;
            }
        };
        let clip = match mime {
            _ if bytes.is_empty() => continue,
            PNG => LocalClip::Png(png_trim(&bytes).to_vec()),
            _ => LocalClip::Text(to_wire_text(&String::from_utf8_lossy(&bytes))),
        };
        shared.apply_sharing(sync);
        sync.local(clip, concealed, marker);
        return Ok(());
    }
    sync.unsent();
    Ok(())
}

/// The files in a list that an app hands over, copied or dropped. A list that is too long is refused
/// as a whole: cut off, its last path could name something else, such as the folder around it.
pub fn read_files(r: PipeReader, ended: &AtomicBool) -> Result<Vec<PathBuf>, String> {
    let list = read(r, FILE_LIST_MAX + 1, READ_LIMIT, ended)?;
    if list.len() > FILE_LIST_MAX {
        return Err("too many files at once".into());
    }
    Ok(listed(&list))
}

/// The files on the clipboard now.
pub fn copied_files() -> Result<OnClipboard, String> {
    copied_files_on(open()?.as_ref())
}

pub fn copied_files_on(board: &dyn Board) -> Result<OnClipboard, String> {
    let Some(types) = board.types() else { return Ok(OnClipboard::default()) };
    let Some(list) = FILE_LISTS.iter().find(|t| types.iter().any(|m| m == *t)) else { return Ok(OnClipboard::default()) };
    let paths = read_files(board.ask(list)?, &AtomicBool::new(false))?;
    Ok(OnClipboard { paths, concealed: types.iter().any(|t| t == SECRET) })
}

/// Reads until the end, `max` bytes, or `limit`.
pub fn read(mut r: PipeReader, max: usize, limit: Duration, ended: &AtomicBool) -> Result<Vec<u8>, String> {
    let end = Instant::now() + limit;
    let mut out = Vec::new();
    let mut buf = vec![0; 64 << 10];
    while out.len() < max {
        if ended.load(Ordering::SeqCst) {
            return Err("the session ended".into());
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("the app it was copied in didn't hand it over".into());
        }
        if !super::wl::ready(r.as_fd(), libc::POLLIN, left.min(Duration::from_millis(200)))? {
            continue;
        }
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n.min(max - out.len())]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(out)
}

/// Hands content to an app that pastes, on a thread of its own: the app may read slowly. `done` hears
/// at the end whether it took all of it.
pub fn paste(data: Arc<[u8]>, fd: OwnedFd, running: &Arc<AtomicUsize>, done: impl FnOnce(bool) + Send + 'static) {
    if running.fetch_add(1, Ordering::SeqCst) >= MAX_PASTES {
        running.fetch_sub(1, Ordering::SeqCst);
        return done(false);
    }
    let r = running.clone();
    let spawned = std::thread::Builder::new().name("glide-paste".into()).spawn(move || {
        done(write(&data, fd));
        r.fetch_sub(1, Ordering::SeqCst);
    });
    if spawned.is_err() {
        running.fetch_sub(1, Ordering::SeqCst);
    }
}

fn write(mut data: &[u8], fd: OwnedFd) -> bool {
    if !super::wl::set_nonblocking(fd.as_fd()) {
        return false;
    }
    let mut f = std::fs::File::from(fd);
    while !data.is_empty() && super::wl::ready(f.as_fd(), libc::POLLOUT, WRITE_STALL) == Ok(true) {
        match f.write(data) {
            Ok(n) => data = &data[n..],
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {}
            Err(_) => return false, // the app closed it
        }
    }
    data.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::HostMsg;

    #[test]
    fn own_content_is_recognised() {
        let v = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(own_marker(&v(&["text/plain", "application/x-glide-copy-7"])), Some(7 | OWN_MARKER));
        assert_eq!(own_marker(&v(&["text/plain", "application/x-glide-copy-x"])), None);
    }

    #[test]
    fn what_was_copied_while_locked_stays_here_when_it_is_noticed_later() {
        use crate::host::clipboard::tests::Peer;
        // A desktop that reports a copy only after the unlocking, as GNOME does to a window.
        struct Late<'a>(u64, bool, &'a Shared);
        impl Board for Late<'_> {
            fn changes(&self) -> u64 {
                self.0
            }
            fn types(&self) -> Option<Vec<String>> {
                Some(vec![TEXT[0].into()])
            }
            fn ask(&self, _: &str) -> Result<PipeReader, String> {
                let (r, mut w) = std::io::pipe().unwrap();
                w.write_all(b"new").unwrap();
                Ok(r)
            }
            fn clear(&mut self) -> Result<(), String> {
                panic!("it isn't Glide's")
            }
            fn set(&mut self, _: Vec<String>, _: Copied, _: bool) -> Result<(), String> {
                panic!("nothing came")
            }
            fn stays(&self) -> bool {
                false
            }
            fn was_locked(&mut self) -> bool {
                self.1
            }
            fn arrived(&mut self) -> Result<(), String> {
                Ok(())
            }
            fn wait(&mut self, _: &Wake) -> Result<(), String> {
                self.2.ended.store(self.0 == 3, Ordering::SeqCst);
                self.0 = 3;
                Ok(())
            }
        }
        for (locked, secret) in [(false, false), (true, false), (true, true)] {
            let (mut sync, mut peer) = Peer::new(true, true, true);
            sync.start(1);
            assert!(sync.changed(2, secret));
            sync.local(LocalClip::Text("copied".into()), secret, 2);
            peer.got();
            let shared = Shared::default();
            run(&mut Late(2, locked, &shared), &shared, &Wake::new().unwrap(), &mut sync).unwrap();
            let got = peer.got();
            let cleared = matches!(&got[..], [HostMsg::ClipboardWithPrivacy(_, ClipboardPrivacy::Clear)]);
            assert_eq!((cleared, got.len()), (secret, if locked && !secret { 0 } else { 1 }), "{locked} {secret}: {got:?}");
        }
    }

    /// A board where something that can't be read replaces what was there.
    struct Unread<'a>(bool, &'a Shared);

    impl Board for Unread<'_> {
        fn changes(&self) -> u64 {
            2
        }
        fn types(&self) -> Option<Vec<String>> {
            Some(vec![TEXT[0].into()])
        }
        fn ask(&self, _: &str) -> Result<PipeReader, String> {
            panic!("nobody may read it")
        }
        fn clear(&mut self) -> Result<(), String> {
            panic!("it isn't Glide's")
        }
        fn set(&mut self, _: Vec<String>, _: Copied, _: bool) -> Result<(), String> {
            panic!("nothing came")
        }
        fn stays(&self) -> bool {
            false
        }
        fn unknown(&mut self) -> bool {
            // Asked a second time: that was all.
            self.1.ended.store(!self.0, Ordering::SeqCst);
            std::mem::take(&mut self.0)
        }
        fn arrived(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn wait(&mut self, _: &Wake) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_secret_goes_from_the_other_computer_when_something_unreadable_replaced_it() {
        use crate::host::clipboard::tests::Peer;
        for secret in [true, false] {
            let (mut sync, mut peer) = Peer::new(true, true, true);
            sync.start(1);
            assert!(sync.changed(2, secret));
            sync.local(LocalClip::Text("copied".into()), secret, 2);
            peer.got();
            let shared = Shared::default();
            run(&mut Unread(true, &shared), &shared, &Wake::new().unwrap(), &mut sync).unwrap();
            let got = peer.got();
            let cleared = matches!(&got[..], [HostMsg::ClipboardWithPrivacy(_, ClipboardPrivacy::Clear)]);
            assert_eq!((cleared, got.is_empty()), (secret, !secret), "{got:?}");
        }
    }

    /// What copied and dropped files are both read with.
    #[test]
    fn a_list_of_files_that_is_too_long_is_refused_whole() {
        let hand_over = |len: usize| {
            let mut list = b"file:///a/b\r\nfile:///folder/".to_vec();
            list.resize(len, b'x');
            let (r, w) = std::io::pipe().unwrap();
            paste(list.into(), w.into(), &Arc::new(AtomicUsize::new(0)), |_| ());
            read_files(r, &AtomicBool::new(false))
        };
        let all = hand_over(FILE_LIST_MAX).unwrap();
        assert_eq!((all.len(), all[1].as_os_str().len()), (2, FILE_LIST_MAX - 20), "to the last byte");
        assert_eq!(hand_over(FILE_LIST_MAX + 1), Err("too many files at once".into()));
        assert_eq!(hand_over(FILE_LIST_MAX + 100_000), Err("too many files at once".into()));
    }

    #[test]
    fn a_large_paste_arrives_whole_and_a_stuck_app_is_given_up() {
        let data: Arc<[u8]> = (0..3_000_000u32).map(|i| i as u8).collect();
        let (r, w) = std::io::pipe().unwrap();
        let running = Arc::new(AtomicUsize::new(0));
        paste(data.clone(), w.into(), &running, |_| ());
        let go = AtomicBool::new(false);
        assert_eq!(read(r, usize::MAX, Duration::from_secs(5), &go).unwrap(), *data);

        // Nobody writes, and nobody closes: the limit ends it.
        let (r, _w) = std::io::pipe().unwrap();
        assert!(read(r, 10, Duration::from_millis(30), &go).is_err());
        // No more than `max`.
        let (r, w) = std::io::pipe().unwrap();
        paste(data, w.into(), &running, |_| ());
        assert_eq!(read(r, 10, Duration::from_secs(5), &go).unwrap().len(), 10);
    }
}

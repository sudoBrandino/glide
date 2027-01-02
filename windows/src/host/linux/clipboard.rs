//! The desktop's clipboard, through ext or wlr data control, without a focused window. A thread of
//! its own waits for changes; nothing polls. GNOME offers neither: `Board` is what its
//! own way (`gnome_clipboard.rs`) and this one have in common.
//!
//! On Wayland the app that content was copied in hands it out itself, on every paste. For what the
//! viewer copied that is Glide, so the thread stays after the session for as long as the clipboard
//! holds that content.
//!
//! Files copied on the other computer are offered by a connection of their own (`Placer`).

use super::files::{listed, FILE_LISTS};
use super::wl::{connect, take_arrived, wait, wait_until, Wake};
use crate::clipboard::{png_trim, to_wire_text, Formatted, LocalClip};
use crate::formatted::{html_document, to_utf8, FORMATTED_MAX};
use crate::host::clipboard::{Apply, ClipSync};
use crate::host::files::OnClipboard;
use crate::host::log;
use crate::host::session::ClipboardTask;
use crate::linux::promised::{uri_list, Promised};
use crate::paste::{Paste, ThreadWaiter};
use crate::protocol::{ClipboardData, ClipboardPrivacy, CLIPBOARD_MAX_BYTES, CLIP_CAPS_HTML, CLIP_CAPS_PNG, CLIP_CAPS_RTF};
use std::io::{PipeReader, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, Global, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

/// Text, best first.
pub const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub const PNG: &str = "image/png";
/// The text formatted (§5.1).
const HTML: &str = "text/html";
const RTF: [&str; 2] = ["text/rtf", "application/rtf"];
/// Password managers mark secrets with it (value `secret`), and clipboard histories skip those.
/// The type alone counts, whatever its value: when in doubt, it is a secret.
pub const SECRET: &str = "x-kde-passwordManagerHint";
/// Klipper adds this when it refills an empty clipboard, including after the owner quits.
const REFILL: &str = "application/x-kde-onlyReplaceEmpty";
/// Marks what Glide itself put on the clipboard; the number names the content.
const OWN: &str = "application/x-glide-copy-";
/// Marks Glide's promise of files copied on the other computer (§6.7, §6.8). They are never sent back.
pub const PROMISED: &str = "application/x-glide-files";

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
    /// Takes Glide's promised files off the clipboard if they are still what is there.
    fn clear_promise(&mut self) -> Result<(), String> {
        self.arrived()?;
        if self.types().is_some_and(|t| t.iter().any(|m| m == PROMISED)) {
            self.clear()?;
        }
        Ok(())
    }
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
/// The same for everything that comes next to the text (§5.1). Without it only the text is sent.
const FORMATTED_LIMIT: Duration = Duration::from_secs(1);
/// How long `Look::done` waits: such an app may be read from.
const LOOK_LIMIT: Duration = Duration::from_secs(6);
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
    /// How often somebody asked for every change until then to be looked at, and up to which of these
    /// questions that is done.
    looks: Mutex<(u64, u64)>,
    looked: Condvar,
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

    /// Asks for every change until now to be looked at.
    pub fn look(&self) -> Look {
        let mut l = self.shared.looks.lock().unwrap();
        l.0 += 1;
        self.wake.wake();
        Look(self.shared.clone(), l.0)
    }

    /// Has the board look again at where it is (`Board::wait` returns).
    pub fn look_again(&self) {
        self.wake.wake();
    }

    /// Ends the sync. The thread stays for as long as the clipboard holds what the other computer copied.
    pub fn end(&self) {
        self.shared.ended.store(true, Ordering::SeqCst);
        // Under the lock, so that nobody misses it who is about to wait.
        drop(self.shared.looks.lock().unwrap());
        self.shared.looked.notify_all();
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

/// Somebody asked (`Clipboard::look`).
pub struct Look(Arc<Shared>, u64);

impl Look {
    /// Waits until it was done; false = it takes too long, or the sync has ended.
    pub fn done(self) -> bool {
        let end = Instant::now() + LOOK_LIMIT;
        let mut l = self.0.looks.lock().unwrap();
        while l.1 < self.1 {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || self.0.ended.load(Ordering::SeqCst) {
                return false;
            }
            l = self.0.looked.wait_timeout(l, left).unwrap().0;
        }
        true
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
    html: Option<Arc<[u8]>>,
    rtf: Option<Arc<[u8]>>,
    files: Option<Files>,
}

/// Files copied on the other computer: clip `clip` of connection `gen` (`Paste::current`).
#[derive(Clone)]
struct Files {
    paste: Paste,
    at: Arc<Promised>,
    gen: u64,
    clip: u32,
}

impl Files {
    /// Asks the other computer for the names, the first time. None: `Paste` told why.
    fn list(&self, gnome: bool) -> Option<Vec<u8>> {
        let l = self.paste.listing(self.gen, self.clip, &ThreadWaiter::new()).ok()?;
        Some(uri_list(&self.at.place(&l), gnome))
    }
}

/// May take a while: called on the thread of that paste.
type Content = Box<dyn FnOnce() -> Arc<[u8]> + Send>;

impl Copied {
    pub fn get(&self, mime: &str) -> Content {
        let c = match mime {
            PNG => self.png.clone(),
            HTML => self.html.clone(),
            m if RTF.contains(&m) => self.rtf.clone(),
            SECRET => Some(Arc::from(&b"secret"[..])),
            m if TEXT.contains(&m) => self.text.clone(),
            m if FILE_LISTS.contains(&m) => {
                let (files, gnome) = (self.files.clone(), m != FILE_LISTS[0]);
                return Box::new(move || files.and_then(|f| f.list(gnome)).unwrap_or_default().into());
            }
            _ => None,
        };
        Box::new(move || c.unwrap_or_else(|| Arc::from(&[][..])))
    }
}

/// Older versions of KWin offer only the wlroots interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Protocol {
    Ext,
    Wlr,
}

pub(super) fn protocol(globals: &[Global]) -> Option<Protocol> {
    let has = |name: &str| globals.iter().any(|g| g.interface == name && g.version >= 1);
    if has(ExtDataControlManagerV1::interface().name) {
        Some(Protocol::Ext)
    } else if has(ZwlrDataControlManagerV1::interface().name) {
        Some(Protocol::Wlr)
    } else {
        None
    }
}

enum Control {
    Ext(ExtDataControlManagerV1, ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlManagerV1, ZwlrDataControlDeviceV1),
}

enum Offer {
    Ext(ExtDataControlOfferV1),
    Wlr(ZwlrDataControlOfferV1),
}

enum Source {
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

type Mimes = Mutex<Vec<String>>;

#[derive(Default)]
struct State {
    /// The clipboard's content; None = empty.
    offer: Option<Offer>,
    /// Counts what the desktop reported.
    changes: u64,
    /// Glide's content while it is on the clipboard.
    source: Option<Source>,
    /// `source` is a secret of the viewer's.
    secret: bool,
    /// The last copy carried a password hint, including Glide's own.
    marked: bool,
    pastes: Arc<AtomicUsize>,
    finished: bool,
}

impl State {
    /// Klipper can put the text back without its password hint. Only an explicit hint counts
    /// for the next refill, or an app reusing the refill type could keep the mark indefinitely.
    fn selection(&mut self, types: &mut Vec<String>) {
        if types.is_empty() || types.iter().any(|t| t == PROMISED) {
            return; // File promises use the hint only to stay out of clipboard history.
        }
        let marked = is_secret(types);
        if self.marked && !marked && types.iter().any(|t| t == REFILL) {
            types.push(SECRET.into());
        }
        self.marked = marked;
    }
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

fn mimes(o: &Offer) -> Vec<String> {
    let types = match o {
        Offer::Ext(o) => o.data::<Mimes>(),
        Offer::Wlr(o) => o.data::<Mimes>(),
    };
    types.map(|m| m.lock().unwrap().clone()).unwrap_or_default()
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

// The two protocols use different proxy and event types for the same requests and events.
// Only the Wayland bindings differ. In particular, both feed exactly the same MIME list to Board.
macro_rules! data_control {
    ($kind:ident, $manager:ty, $device:ident, $device_ty:ty, $offer:ident, $offer_ty:ty, $source:ident, $source_ty:ty) => {
        impl Dispatch<$device_ty, ()> for State {
            fn event(s: &mut Self, _: &$device_ty, ev: $device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
                use $device::Event;
                match ev {
                    Event::Selection { id } => {
                        // Several selections can arrive before the next call to Board::types.
                        if let Some(types) = id.as_ref().and_then(|o| o.data::<Mimes>()) {
                            s.selection(&mut types.lock().unwrap());
                        }
                        if let Some(old) = std::mem::replace(&mut s.offer, id.map(Offer::$kind)) {
                            match old {
                                Offer::Ext(o) => o.destroy(),
                                Offer::Wlr(o) => o.destroy(),
                            }
                        }
                        s.changes += 1;
                    }
                    // Text selected with the mouse isn't copied.
                    Event::PrimarySelection { id: Some(o) } => o.destroy(),
                    Event::Finished => s.finished = true,
                    _ => {}
                }
            }
            event_created_child!(State, $device_ty, [
                $device::EVT_DATA_OFFER_OPCODE => ($offer_ty, Mimes::default()),
            ]);
        }

        impl Dispatch<$offer_ty, Mimes> for State {
            fn event(_: &mut Self, _: &$offer_ty, ev: $offer::Event, mimes: &Mimes, _: &Connection, _: &QueueHandle<Self>) {
                if let $offer::Event::Offer { mime_type } = ev {
                    let mut m = mimes.lock().unwrap();
                    // Far more than any app offers.
                    if m.len() < 1000 {
                        m.push(mime_type);
                    }
                }
            }
        }

        impl Dispatch<$source_ty, Copied> for State {
            fn event(s: &mut Self, source: &$source_ty, ev: $source::Event, copied: &Copied, _: &Connection, _: &QueueHandle<Self>) {
                use $source::Event;
                match ev {
                    Event::Send { mime_type, fd } => paste(copied.get(&mime_type), fd, &s.pastes, |_| ()),
                    // Something else was copied.
                    Event::Cancelled => {
                        source.destroy();
                        if matches!(&s.source, Some(Source::$kind(current)) if current == source) {
                            s.source = None;
                        }
                    }
                    _ => {}
                }
            }
        }
        delegate_noop!(State: $manager);
    };
}

data_control!(
    Ext, ExtDataControlManagerV1,
    ext_data_control_device_v1, ExtDataControlDeviceV1,
    ext_data_control_offer_v1, ExtDataControlOfferV1,
    ext_data_control_source_v1, ExtDataControlSourceV1
);
data_control!(
    Wlr, ZwlrDataControlManagerV1,
    zwlr_data_control_device_v1, ZwlrDataControlDeviceV1,
    zwlr_data_control_offer_v1, ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1, ZwlrDataControlSourceV1
);
delegate_noop!(State: ignore wl_seat::WlSeat);

struct Link {
    q: EventQueue<State>,
    state: State,
    control: Control,
}

impl Link {
    fn new() -> Result<Link, String> {
        let conn = connect()?;
        let (globals, mut q) = registry_queue_init::<State>(&conn).map_err(|e| format!("no Wayland desktop: {e}"))?;
        let qh = q.handle();
        let need = |e: wayland_client::globals::BindError| format!("this desktop doesn't share its clipboard ({e})");
        let which = globals.contents().with_list(protocol).ok_or("this desktop doesn’t share its clipboard")?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).map_err(need)?;
        let control = match which {
            Protocol::Ext => {
                let m: ExtDataControlManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(need)?;
                let d = m.get_data_device(&seat, &qh, ());
                Control::Ext(m, d)
            }
            Protocol::Wlr => {
                let m: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(need)?;
                let d = m.get_data_device(&seat, &qh, ());
                Control::Wlr(m, d)
            }
        };
        let mut state = State::default();
        // The desktop reports the current content first.
        wait_until(&mut q, &mut state, START, "clipboard", |s| s.changes > 0 || s.finished)?;
        Ok(Link { q, state, control })
    }

    /// Puts it on the clipboard, as those types.
    fn offer(&mut self, copied: Copied, types: Vec<String>) {
        let qh = self.q.handle();
        self.state.source = Some(match &self.control {
            Control::Ext(m, d) => {
                let source = m.create_data_source(&qh, copied);
                types.into_iter().for_each(|t| source.offer(t));
                d.set_selection(Some(&source));
                Source::Ext(source)
            }
            Control::Wlr(m, d) => {
                let source = m.create_data_source(&qh, copied);
                types.into_iter().for_each(|t| source.offer(t));
                d.set_selection(Some(&source));
                Source::Wlr(source)
            }
        });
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
        match &self.state.offer {
            Some(Offer::Ext(o)) => o.receive(mime.into(), w.as_fd()),
            Some(Offer::Wlr(o)) => o.receive(mime.into(), w.as_fd()),
            None => {}
        }
        self.q.flush().map_err(|e| format!("the Wayland connection ended: {e}"))?;
        Ok(r)
    }

    fn clear(&mut self) -> Result<(), String> {
        match &self.control {
            Control::Ext(_, d) => d.set_selection(None),
            Control::Wlr(_, d) => d.set_selection(None),
        }
        self.q.flush().map_err(|e| format!("the Wayland connection ended: {e}"))
    }

    fn set(&mut self, types: Vec<String>, content: Copied, secret: bool) -> Result<(), String> {
        self.offer(content, types);
        self.state.secret = secret;
        self.q.flush().map_err(|e| format!("the Wayland connection ended: {e}"))
    }

    fn clear_promise(&mut self) -> Result<(), String> {
        // The desktop empties the clipboard with it, but only if nothing else was copied since.
        match self.state.source.take() {
            Some(Source::Ext(s)) => s.destroy(),
            Some(Source::Wlr(s)) => s.destroy(),
            None => {}
        }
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
    let mut answered = shared.looks.lock().unwrap().1;
    loop {
        let ended = shared.ended.load(Ordering::SeqCst);
        if ended && !board.stays() {
            return Ok(());
        }
        if !ended {
            shared.apply_sharing(sync);
            let (any, secrets) = sync.sends();
            board.sends(any, secrets);
            // Applying can wait for the window. Don't block the next delivery with its lock held.
            let incoming = shared.incoming.lock().unwrap().take();
            if let Some((d, privacy)) = incoming {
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
            let asked = shared.looks.lock().unwrap().0;
            if asked != answered {
                // What the desktop said before the question may not have been read yet.
                board.arrived()?;
                if board.unknown() {
                    sync.unsent();
                }
                if seen != board.changes() {
                    continue;
                }
                sync.up_to_date();
                answered = asked;
                shared.looks.lock().unwrap().1 = asked;
                shared.looked.notify_all();
                continue;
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
        Apply::Set { text, png, html, rtf, concealed } => {
            let n = next_own();
            let mut types = vec![format!("{OWN}{n}")];
            if text.is_some() {
                types.extend(TEXT.map(String::from));
            }
            if html.is_some() {
                types.push(HTML.into());
            }
            if rtf.is_some() {
                types.extend(RTF.map(String::from));
            }
            if png.is_some() {
                types.push(PNG.into());
            }
            if concealed {
                types.push(SECRET.into());
            }
            let copied = Copied {
                text: text.map(|t| Arc::from(t.into_bytes())),
                png: png.map(Arc::from),
                html: html.map(|h| Arc::from(html_document(&h).into_bytes())),
                rtf: rtf.map(Arc::from),
                files: None,
            };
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
    if types.iter().any(|t| t == PROMISED) {
        sync.promised(marker);
        return Ok(());
    }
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
            _ => {
                let text = to_wire_text(&String::from_utf8_lossy(&bytes));
                // A secret is never sent formatted (§5.1), so that isn't even read.
                let formats = if concealed { 0 } else { sync.takes().load(Ordering::SeqCst) };
                formatted(board, &types, text, formats, &shared.ended)?
            }
        };
        shared.apply_sharing(sync);
        sync.local(clip, concealed, marker);
        return Ok(());
    }
    sync.unsent();
    Ok(())
}

/// The text with what else the app offers of the same, of the kinds in `formats` (CLIP_CAPS_*).
fn formatted(board: &dyn Board, types: &[String], text: String, formats: u32, ended: &AtomicBool) -> Result<LocalClip, String> {
    let mut f = Formatted { text, ..Default::default() };
    if !Formatted::wanted(&f.text, formats) {
        return Ok(LocalClip::Text(f.text));
    }
    let until = Instant::now() + FORMATTED_LIMIT;
    // What is too long or doesn't come in time is left out. Err = the desktop is gone.
    let get = |kind: u32, names: &[&str], max: usize| -> Result<Option<Vec<u8>>, String> {
        let Some(mime) = names.iter().find(|n| formats & kind != 0 && types.iter().any(|t| t == *n)) else { return Ok(None) };
        let bytes = read(board.ask(mime)?, max + 1, until.saturating_duration_since(Instant::now()), ended);
        Ok(bytes.ok().filter(|b| !b.is_empty() && b.len() <= max))
    };
    f.html = get(CLIP_CAPS_HTML, &[HTML], CLIPBOARD_MAX_BYTES)?.map(|b| to_utf8(&b));
    f.rtf = get(CLIP_CAPS_RTF, &RTF, CLIPBOARD_MAX_BYTES)?;
    if f.html.is_some() || f.rtf.is_some() {
        f.png = get(CLIP_CAPS_PNG, &[PNG], FORMATTED_MAX)?.map(|b| png_trim(&b).to_vec());
    }
    Ok(f.into())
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
    if types.iter().any(|t| t == PROMISED) {
        return Ok(OnClipboard::default()); // they come from there
    }
    let Some(list) = FILE_LISTS.iter().find(|t| types.iter().any(|m| m == *t)) else { return Ok(OnClipboard::default()) };
    let paths = read_files(board.ask(list)?, &AtomicBool::new(false))?;
    Ok(OnClipboard { paths, concealed: types.iter().any(|t| t == SECRET) })
}

/// The text on the clipboard, also a secret: the user has just chosen to have it typed (`viewer::typing`). Empty: none.
pub fn text_on(board: &dyn Board) -> Result<String, String> {
    let types = board.types().unwrap_or_default();
    let Some(mime) = TEXT.iter().find(|t| types.iter().any(|m| m == *t)) else { return Ok(String::new()) };
    let b = read(board.ask(mime)?, CLIPBOARD_MAX_BYTES, Duration::from_secs(2), &AtomicBool::new(false))?;
    Ok(String::from_utf8_lossy(&b).into_owned())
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

/// Keeps the clipboard in step with `Paste::current`: files copied on the other computer are on it as
/// paths that lead into a file system of Glide's (`linux::promised`).
pub struct Placer {
    wake: Arc<Wake>,
    quit: Arc<AtomicBool>,
    done: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Placer {
    /// Err: this computer can't promise files that aren't here yet.
    pub fn start(paste: Paste) -> Result<Placer, String> {
        Placer::start_on(paste, Box::new(open), false)
    }

    /// On the clipboard that `open` opens, again whenever the desktop is gone. `later`: open only
    /// while files are actually promised, and retry when it can't be opened yet (GNOME).
    pub fn start_on(paste: Paste, open: Open, later: bool) -> Result<Placer, String> {
        let at = Arc::new(Promised::mount(&crate::linux::socket::folder()?, paste.clone())?);
        let board = if later { None } else { Some(open()?) };
        let wake = Arc::new(Wake::new().map_err(|e| format!("eventfd: {e}"))?);
        let quit = Arc::new(AtomicBool::new(false));
        let (tx, done) = std::sync::mpsc::channel();
        let (w, q) = (wake.clone(), quit.clone());
        std::thread::Builder::new()
            .name("glide-paste".into())
            .spawn(move || {
                let p = paste.clone();
                let a = at.clone();
                keep_promise(board, open, later, &paste, move |gen, clip| Copied {
                    files: Some(Files { paste: p.clone(), at: a.clone(), gen, clip }),
                    ..Copied::default()
                }, &w, &q);
                // Unmounted before `stop` returns, if no paste holds on to it.
                drop(at);
                let _ = tx.send(());
            })
            .map_err(|e| format!("thread: {e}"))?;
        Ok(Placer { wake, quit, done: Mutex::new(done) })
    }

    /// `Paste::current` changed.
    pub fn changed(&self) {
        self.wake.wake();
    }

    /// Takes the files off the clipboard and ends the thread; waits briefly for it. Call
    /// `Paste::disconnected` first, so that no program waits for the other computer.
    pub fn stop(&self) {
        self.quit.store(true, Ordering::SeqCst);
        self.wake.wake();
        let _ = self.done.lock().unwrap().recv_timeout(Duration::from_secs(2));
    }
}

/// When GNOME locks, it empties the clipboard by putting an empty text there, this long before it ends the
/// session at most. (When the screen only goes blank, it ends the session and leaves the clipboard alone.)
const EMPTIED: Duration = Duration::from_secs(1);

/// Whether something else was copied here since a promise was put on the clipboard.
#[derive(Default)]
struct Replaced {
    /// The promise has been there.
    there: bool,
    since: Option<Instant>,
    /// In several forms: GNOME's empty text has only one.
    surely: bool,
}

impl Replaced {
    fn look(&mut self, types: &[String]) {
        if types.iter().any(|t| t == PROMISED) {
            *self = Replaced { there: true, ..Replaced::default() };
        } else if self.there && !types.is_empty() {
            self.since.get_or_insert_with(Instant::now);
            self.surely |= types.iter().filter(|t| *t != SECRET).count() > 1;
        }
    }

    /// Asked when the desktop ended the connection.
    fn by_somebody(&self) -> bool {
        self.surely || self.since.is_some_and(|t| t.elapsed() > EMPTIED)
    }
}

/// Promises files of the other computer on `board`, or takes that promise back.
fn promise(board: &mut dyn Board, content: Option<Copied>) -> Result<(), String> {
    let Some(copied) = content else {
        return board.clear_promise();
    };
    // Clipboard histories skip secrets: they would keep paths that lead nowhere tomorrow.
    let types = [PROMISED, SECRET].into_iter().chain(FILE_LISTS).map(String::from).collect();
    board.set(types, copied, false)
}

fn keep_promise(
    mut board: Option<Box<dyn Board>>,
    open: Open,
    later: bool,
    paste: &Paste,
    make: impl Fn(u64, u32) -> Copied,
    wake: &Wake,
    quit: &AtomicBool,
) {
    let mut placed = None;
    let mut replaced = Replaced::default();
    // A promise that was replaced isn't made again when the session comes back: the newer content stays.
    let mut over = None;
    let mut last_error = String::new();
    loop {
        let quitting = quit.load(Ordering::SeqCst);
        let want = if quitting { None } else { paste.current().filter(|w| over != Some(*w)) };
        if quitting {
            if let Some(b) = &mut board {
                if placed.is_some() {
                    let _ = promise(b.as_mut(), None);
                }
            }
            return;
        }
        if want.is_none() && placed.is_none() && later {
            // Release any temporary clipboard session (e.g. GNOME) when no files are promised.
            board = None;
            let _ = wake.wait(IDLE);
            continue;
        }
        let b = match &mut board {
            Some(b) => b,
            None => match open() {
                Ok(b) => {
                    last_error.clear();
                    board.insert(b)
                }
                Err(e) => {
                    if e != last_error {
                        paste.end().log(format_args!("clipboard: {e}; retrying"));
                        last_error = e;
                    }
                    let _ = wake.wait(RETRY);
                    continue;
                }
            },
        };
        let mut went = Ok(());
        if want != placed {
            went = promise(b.as_mut(), want.map(|(gen, clip)| make(gen, clip)));
            if went.is_ok() {
                placed = want;
                replaced = Replaced::default();
            }
        }
        if went.is_ok() {
            if later && placed.is_none() {
                board = None;
                continue;
            }
            went = b.wait(wake);
            replaced.look(&b.types().unwrap_or_default());
        }
        if let Err(e) = went {
            if replaced.by_somebody() {
                over = placed;
            }
            if e != last_error {
                paste.end().log(format_args!("clipboard: {e}; retrying"));
                last_error = e;
            }
            board = None;
            placed = None;
            let _ = wake.wait(RETRY);
        }
    }
}

/// Hands content to an app that pastes, on a thread of its own: the app may read slowly. `done` hears
/// at the end whether it took all of it.
pub fn paste(data: Content, fd: OwnedFd, running: &Arc<AtomicUsize>, done: impl FnOnce(bool) + Send + 'static) {
    if running.fetch_add(1, Ordering::SeqCst) >= MAX_PASTES {
        running.fetch_sub(1, Ordering::SeqCst);
        return done(false);
    }
    let r = running.clone();
    let spawned = std::thread::Builder::new().name("glide-paste".into()).spawn(move || {
        done(write(&data(), fd));
        r.fetch_sub(1, Ordering::SeqCst);
    });
    if spawned.is_err() {
        running.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn write(mut data: &[u8], fd: OwnedFd) -> bool {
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
    fn prefers_ext_even_when_wlr_comes_first() {
        let ext = Global { name: 1, interface: "ext_data_control_manager_v1".into(), version: 1 };
        let wlr = Global { name: 2, interface: "zwlr_data_control_manager_v1".into(), version: 2 };
        assert_eq!(protocol(&[]), None);
        assert_eq!(protocol(std::slice::from_ref(&ext)), Some(Protocol::Ext));
        assert_eq!(protocol(std::slice::from_ref(&wlr)), Some(Protocol::Wlr));
        assert_eq!(protocol(&[wlr, ext]), Some(Protocol::Ext));
    }

    // Use local proxies on a socket pair. No connection to the user's desktop.
    delegate_noop!(State: ignore wl_registry::WlRegistry);

    #[test]
    fn both_interfaces_keep_passwords_and_mouse_selections_out_of_sync() {
        use crate::host::clipboard::tests::Peer;
        let (client, _server) = std::os::unix::net::UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client).unwrap();
        let q = conn.new_event_queue::<State>();
        let qh = q.handle();
        let registry = conn.display().get_registry(&qh, ());

        macro_rules! check {
            ($device:ident, $device_ty:ty, $offer:ident, $offer_ty:ty, $version:literal) => {{
                let mut state = State::default();
                let device: $device_ty = registry.bind(1, $version, &qh, ());
                let primary: $offer_ty = registry.bind(2, 1, &qh, Mimes::default());
                State::event(&mut state, &device, $device::Event::PrimarySelection { id: Some(primary) }, &(), &conn, &qh);
                assert_eq!(state.changes, 0);
                assert!(state.offer.is_none());

                let select = |state: &mut State, types: &[&str]| {
                    let offer: $offer_ty = registry.bind(3, 1, &qh, Mimes::default());
                    for &t in types {
                        let event = $offer::Event::Offer { mime_type: t.into() };
                        State::event(state, &offer, event, offer.data::<Mimes>().unwrap(), &conn, &qh);
                    }
                    State::event(state, &device, $device::Event::Selection { id: Some(offer) }, &(), &conn, &qh);
                    is_secret(&mimes(state.offer.as_ref().unwrap()))
                };
                let refill = [TEXT[2], REFILL, TEXT[0]];
                assert!(!select(&mut state, &refill), "already there at startup");
                assert!(select(&mut state, &[TEXT[0], SECRET]));
                State::event(&mut state, &device, $device::Event::Selection { id: None }, &(), &conn, &qh);
                assert!(state.offer.is_none());
                let concealed = select(&mut state, &refill);
                assert!(concealed);
                assert_eq!(state.changes, 4);
                for (privacy, secrets) in [(false, true), (true, false), (true, true)] {
                    let (mut sync, mut peer) = Peer::new(privacy, secrets, true);
                    sync.start(1);
                    peer.got();
                    let read = sync.changed(state.changes, concealed);
                    assert_eq!(read, privacy && secrets);
                    if read {
                        sync.local(LocalClip::Text("example".into()), concealed, state.changes);
                    }
                    let got = peer.got();
                    if privacy && secrets {
                        assert!(matches!(&got[..], [HostMsg::ClipboardWithPrivacy(_, ClipboardPrivacy::Concealed)]));
                    } else {
                        assert!(got.is_empty());
                    }
                }
                assert!(!select(&mut state, &refill), "the type alone cannot renew the mark");
                assert!(select(&mut state, &["application/x-glide-copy-7", TEXT[0], SECRET]));
                assert!(select(&mut state, &refill), "Glide's own source went away");
                assert!(select(&mut state, &[TEXT[0], SECRET]));
                assert!(!select(&mut state, &[TEXT[0]]), "a new copy or history pick");
                assert!(!select(&mut state, &refill));
                select(&mut state, &[PROMISED, SECRET, "text/uri-list"]);
                assert!(!select(&mut state, &refill), "a file promise isn't a password");
            }};
        }
        check!(ext_data_control_device_v1, ExtDataControlDeviceV1, ext_data_control_offer_v1, ExtDataControlOfferV1, 1);
        check!(zwlr_data_control_device_v1, ZwlrDataControlDeviceV1, zwlr_data_control_offer_v1, ZwlrDataControlOfferV1, 2);
    }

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

    /// An app's clipboard: what it offers, and what Glide puts there.
    #[derive(Default)]
    struct App(Vec<(&'static str, Vec<u8>)>, Option<(Vec<String>, Copied)>, Mutex<Vec<String>>);

    impl Board for App {
        fn changes(&self) -> u64 {
            2
        }
        fn types(&self) -> Option<Vec<String>> {
            Some(self.0.iter().map(|t| t.0.into()).collect())
        }
        fn ask(&self, mime: &str) -> Result<PipeReader, String> {
            self.2.lock().unwrap().push(mime.into());
            let (r, w) = std::io::pipe().unwrap();
            let data = self.0.iter().find(|t| t.0 == mime).unwrap().1.clone();
            paste(Box::new(move || data.into()), w.into(), &Arc::default(), |_| ());
            Ok(r)
        }
        fn clear(&mut self) -> Result<(), String> {
            panic!("nobody asked")
        }
        fn set(&mut self, types: Vec<String>, c: Copied, _: bool) -> Result<(), String> {
            self.1 = Some((types, c));
            Ok(())
        }
        fn stays(&self) -> bool {
            false
        }
        fn arrived(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn wait(&mut self, _: &Wake) -> Result<(), String> {
            Ok(())
        }
    }

    /// §5.1.
    #[test]
    fn formatted_text_goes_both_ways() {
        use crate::host::clipboard::{tests::Peer, viewer_takes};
        let utf16: Vec<u8> = "\u{feff}<b>hi</b>".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let png = crate::clipboard::rgba_to_png(&crate::clipboard::Rgba { w: 1, h: 1, px: vec![0; 4] }).unwrap();
        let offers = |more: &[(&'static str, Vec<u8>)]| App([&[(TEXT[0], b"hi".to_vec()), (HTML, utf16.clone()), (RTF[1], b"{\\rtf1 \\b hi}".to_vec()), (PNG, png.clone())], more].concat(), None, Mutex::default());
        for (takes, secret, asked) in [(!0, false, 4), (CLIP_CAPS_RTF, false, 3), (0, false, 1), (!0, true, 1)] {
            let (mut sync, mut peer) = Peer::new(true, true, true);
            sync.start(1);
            peer.got();
            viewer_takes(&sync.takes(), takes);
            let mark = [(SECRET, vec![])];
            let app = offers(&mark[..usize::from(secret)]);
            changed(&app, &Shared::default(), &mut sync).unwrap();
            assert_eq!(app.2.lock().unwrap().len(), asked, "nothing else is even read");
            let [HostMsg::Clipboard(d) | HostMsg::ClipboardWithPrivacy(d, _)] = &peer.got()[..] else { panic!() };
            let rich = takes != 0 && !secret;
            assert_eq!(d.text.as_deref(), Some("hi"));
            assert_eq!((d.html.as_deref(), d.rtf.is_some(), d.png.is_some()), ((rich && takes == !0).then_some("<b>hi</b>"), rich, rich), "{takes} {secret}");
        }
        let (mut sync, _peer) = Peer::new(true, true, true);
        let mut app = offers(&[]);
        let d = ClipboardData { seq: 1, text: Some("é".into()), html: Some("<i>é</i>".into()), rtf: Some(b"{\\rtf1 \\i x}".to_vec()), ..Default::default() };
        apply(&mut app, &mut sync, d, ClipboardPrivacy::Ordinary).unwrap();
        let (types, c) = app.1.unwrap();
        for t in TEXT.iter().chain(&[HTML]).chain(&RTF) {
            assert!(types.iter().any(|m| m == t), "{t}");
        }
        assert_eq!(*c.get(TEXT[2])(), *"é".as_bytes());
        assert!(String::from_utf8(c.get(HTML)().to_vec()).unwrap().contains("charset=\"utf-8\"></head><body><i>é</i>"));
        assert_eq!(c.get(RTF[0])(), c.get(RTF[1])());
        assert!(c.get(RTF[0])().starts_with(b"{\\rtf1"));
    }

    /// An app that hands over its text, but never the rest.
    #[test]
    fn an_app_that_is_slow_with_the_formatted_text_only_costs_that() {
        struct Slow(App, Mutex<Vec<std::io::PipeWriter>>);
        let app = Slow(App(vec![(HTML, vec![]), (RTF[0], vec![])], None, Mutex::default()), Mutex::default());
        impl Board for Slow {
            fn changes(&self) -> u64 { 2 }
            fn types(&self) -> Option<Vec<String>> { self.0.types() }
            fn ask(&self, _: &str) -> Result<PipeReader, String> {
                let (r, w) = std::io::pipe().unwrap();
                self.1.lock().unwrap().push(w);
                Ok(r)
            }
            fn clear(&mut self) -> Result<(), String> { Ok(()) }
            fn set(&mut self, _: Vec<String>, _: Copied, _: bool) -> Result<(), String> { Ok(()) }
            fn stays(&self) -> bool { false }
            fn arrived(&mut self) -> Result<(), String> { Ok(()) }
            fn wait(&mut self, _: &Wake) -> Result<(), String> { Ok(()) }
        }
        let started = Instant::now();
        let clip = formatted(&app, &app.types().unwrap(), "hi".into(), !0, &AtomicBool::new(false)).unwrap();
        assert_eq!(clip, LocalClip::Text("hi".into()));
        assert!(started.elapsed() < 2 * FORMATTED_LIMIT, "one limit for all of it");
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
            paste(Box::new(move || list.into()), w.into(), &Arc::new(AtomicUsize::new(0)), |_| ());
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
        let content = data.clone();
        paste(Box::new(move || content), w.into(), &running, |_| ());
        let go = AtomicBool::new(false);
        assert_eq!(read(r, usize::MAX, Duration::from_secs(5), &go).unwrap(), *data);

        // Nobody writes, and nobody closes: the limit ends it.
        let (r, _w) = std::io::pipe().unwrap();
        assert!(read(r, 10, Duration::from_millis(30), &go).is_err());
        // No more than `max`.
        let (r, w) = std::io::pipe().unwrap();
        paste(Box::new(move || data), w.into(), &running, |_| ());
        assert_eq!(read(r, 10, Duration::from_secs(5), &go).unwrap().len(), 10);
    }

    #[test]
    fn promise_on_board_clears_only_own_offer_and_reoffers_after_lock() {
        use crate::files::Limits;
        use crate::paste::End;
        use crate::protocol::{FileMsg, FILE_CAPS_PASTE};

        #[derive(Default)]
        struct Log {
            opened: usize,
            dropped: usize,
            sets: Vec<Vec<String>>,
            clears: usize,
            current_types: Option<Vec<String>>,
            fail_wait_once: bool,
        }
        struct FakeBoard(Arc<Mutex<Log>>);
        impl Drop for FakeBoard {
            fn drop(&mut self) {
                self.0.lock().unwrap().dropped += 1;
            }
        }
        impl Board for FakeBoard {
            fn changes(&self) -> u64 { 0 }
            fn types(&self) -> Option<Vec<String>> {
                self.0.lock().unwrap().current_types.clone()
            }
            fn ask(&self, _: &str) -> Result<PipeReader, String> {
                Err("unused".into())
            }
            fn clear(&mut self) -> Result<(), String> {
                let mut l = self.0.lock().unwrap();
                l.clears += 1;
                l.current_types = None;
                Ok(())
            }
            fn set(&mut self, types: Vec<String>, _: Copied, secret: bool) -> Result<(), String> {
                assert!(!secret);
                let mut l = self.0.lock().unwrap();
                l.current_types = Some(types.clone());
                l.sets.push(types);
                Ok(())
            }
            fn stays(&self) -> bool { false }
            fn arrived(&mut self) -> Result<(), String> { Ok(()) }
            fn wait(&mut self, wake: &Wake) -> Result<(), String> {
                if std::mem::take(&mut self.0.lock().unwrap().fail_wait_once) {
                    return Err("GNOME ended the clipboard connection, as it does when it locks".into());
                }
                wake.wait(Duration::from_millis(50))
            }
        }

        // First: `clear_promise` clears only while `PROMISED` is still on the clipboard.
        let log = Arc::new(Mutex::new(Log::default()));
        let mut b = FakeBoard(log.clone());
        promise(&mut b, Some(Copied::default())).unwrap();
        assert_eq!(log.lock().unwrap().sets[0], [PROMISED, SECRET, FILE_LISTS[0], FILE_LISTS[1]]);
        promise(&mut b, None).unwrap();
        assert_eq!(log.lock().unwrap().clears, 1, "clears own promise");
        promise(&mut b, Some(Copied::default())).unwrap();
        // User copied ordinary text in the meantime: clearing our promise must NOT wipe it.
        log.lock().unwrap().current_types = Some(vec![TEXT[0].into()]);
        promise(&mut b, None).unwrap();
        assert_eq!(log.lock().unwrap().clears, 1, "leaves user clipboard untouched");
        drop(b);

        // Second: `keep_promise` with `later = true` opens lazily, re-offers after GNOME lock,
        // and drops its temporary board once the promise clears.
        let log = Arc::new(Mutex::new(Log { fail_wait_once: true, ..Log::default() }));
        let wake = Arc::new(Wake::new().unwrap());
        let quit = Arc::new(AtomicBool::new(false));
        let w = wake.clone();
        let paste = Paste::new(End::Host, Limits::default(), true, move |_| w.wake());
        paste.connected(Arc::new(|_, _| Ok(())), None);
        paste.set_caps(FILE_CAPS_PASTE);

        let l = log.clone();
        let open: Open = Box::new(move || {
            l.lock().unwrap().opened += 1;
            Ok(Box::new(FakeBoard(l.clone())))
        });
        let (p, wk, q) = (paste.clone(), wake.clone(), quit.clone());
        let handle = std::thread::spawn(move || keep_promise(None, open, true, &p, |_, _| Copied::default(), &wk, &q));

        // While nothing is promised, no board is opened.
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(log.lock().unwrap().opened, 0, "no idle GNOME session before files are copied");

        // Viewer copies files: board opens, offers promise, simulates lock-disconnect, re-opens and re-offers.
        paste.on_message(FileMsg::Clip { clip: 1, items: 2 });
        let until = Instant::now() + Duration::from_secs(3);
        while log.lock().unwrap().sets.len() < 2 && Instant::now() < until {
            wake.wake();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(log.lock().unwrap().opened, 2, "re-opened after lock disconnect");
        assert_eq!(log.lock().unwrap().sets.len(), 2, "re-offered after lock disconnect");

        // GNOME locks, and empties the clipboard with an empty text just before.
        std::thread::sleep(Duration::from_millis(120));
        {
            let mut l = log.lock().unwrap();
            (l.current_types, l.fail_wait_once) = (Some(vec![TEXT[0].into()]), true);
        }
        let until = Instant::now() + Duration::from_secs(4);
        while log.lock().unwrap().sets.len() < 3 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(log.lock().unwrap().sets.len(), 3, "GNOME's empty text doesn't count as newer");

        // Something else is copied here, then the screen goes blank: that stays, until the viewer copies files again.
        let when = |what: &str, done: &dyn Fn(&Log) -> bool| {
            let until = Instant::now() + Duration::from_secs(4);
            while !done(&log.lock().unwrap()) {
                assert!(Instant::now() < until, "{what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        std::thread::sleep(Duration::from_millis(120));
        log.lock().unwrap().current_types = Some(TEXT.map(String::from).to_vec());
        std::thread::sleep(Duration::from_millis(120));
        log.lock().unwrap().fail_wait_once = true;
        when("the session ends", &|l| l.dropped == 3);
        std::thread::sleep(RETRY + Duration::from_millis(200));
        when("the newer text stays", &|l| (l.opened, l.sets.len()) == (3, 3));
        paste.on_message(FileMsg::Clip { clip: 2, items: 1 });
        when("newly copied files are offered", &|l| l.sets.len() == 4);

        // Promise ends (clipboard sync turned off): clears promise and drops the temporary board.
        paste.switch(false);
        let until = Instant::now() + Duration::from_secs(2);
        while log.lock().unwrap().dropped < 4 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(log.lock().unwrap().clears, 1, "cleared promise on switch off");
        assert_eq!(log.lock().unwrap().dropped, 4, "dropped temporary board when idle");

        quit.store(true, Ordering::SeqCst);
        wake.wake();
        handle.join().unwrap();
    }
}

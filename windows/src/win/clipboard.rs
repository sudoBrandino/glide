//! Windows clipboard I/O for clipboard sync (docs/PROTOCOL.md §5).
//!
//! - UI thread: `AddClipboardFormatListener` on the viewer window; on `WM_CLIPBOARDUPDATE`, and
//!   once the program that copied is done (`SETTLE_MS`), read
//!   CF_UNICODETEXT (with "HTML Format", "Rich Text Format" and "PNG" next to it, if the host takes
//!   formatted text, §5.1), else the registered "PNG" format, else CF_DIB (raw bytes only, quick), and
//!   apply received clipboards with `OpenClipboard`/`SetClipboardData`. `EchoGuard` (sequence number + content hash) lives here, UI-thread only.
//! - Worker thread (`glide-clip`): DIB -> PNG encoding and sending (a 16 MiB send must not block
//!   the UI thread), and PNG -> DIB preparation of received images.
//! - Receiver thread: `enable` on ClipboardCaps, `incoming` on Clipboard.
//!
//! Sync is active only while a connection is up, the host has sent ClipboardCaps, and the user
//! switch (`set_active`, menu → Clipboard sync / config "clipboard") is on. The host is told about
//! the switch if it can follow it (`ClipboardSwitch`).

use crate::clipboard::{prepare_incoming, prepare_with_privacy, privacy_marker, utf16_to_wire, EchoGuard, Formatted, LocalClip, Prepared, PRIVACY_FORMATS};
use crate::cloud::Direction;
use crate::formatted::FORMATTED_MAX;
use crate::lock::{Ask, Lock, Question, Sent, AGAIN, TRIES};
use crate::net::Sender;
use crate::protocol::{ClientMsg, ClipboardData, ClipboardPrivacy, CLIP_CAPS_PRIVACY, CLIPBOARD_MAX_BYTES, CLIP_CAPS_FORMATTED, CLIP_CAPS_HTML, CLIP_CAPS_PNG, CLIP_CAPS_RTF, CLIP_CAPS_SWITCH, CLIP_CAPS_TEXT};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Posted to the viewer window when a prepared incoming clipboard is ready to apply.
pub const WM_APP_CLIPBOARD: u32 = WM_APP + 0x50;
/// Posted to it when every change until then has to be looked at (`look`).
pub const WM_APP_LOOK: u32 = WM_APP + 0x51;
const READ_TIMER: usize = 0x50;
const APPLY_TIMER: usize = 0x51;
const SECRET_TIMER: usize = 0x52;
const MAX_TRIES: u32 = 65;
/// The same while Glide quits.
const QUIT_TRIES: u32 = 33;
/// How long `settled` waits. Another program can keep the clipboard open for `MAX_TRIES`.
const LOOK_LIMIT: Duration = Duration::from_secs(5);
/// How long the clipboard must be left alone before Glide reads what a program copied. Many programs
/// copy in two steps, promising the content and then handing it over. Whoever asks for it in between
/// makes the program wait for itself: it hangs for a second and reports that copying failed.
pub(crate) const SETTLE_MS: u32 = 100;

pub(crate) const CF_UNICODETEXT: u32 = 13;
const CF_DIB: u32 = 8;
pub(crate) const CF_HDROP: u32 = 15;
/// Don't copy clipboard blobs bigger than this (8K RGBA DIB ~ 133 MB).
const MAX_READ_BYTES: usize = 160 << 20;

struct Peer {
    sender: Sender,
    max_bytes: usize,
    formats: u32,
    /// A notification for this copy can still be in the window's queue when sync starts.
    baseline: u64,
    /// Of this connection, and since sync was last switched off: older jobs are dropped.
    generation: u32,
    /// What the host takes the user's switch for.
    told: bool,
    /// The last content it got was a secret, so it may still hold that.
    has_secret: Arc<AtomicBool>,
}

enum Job {
    Outgoing { clip: LocalClip, seq: u32, max_bytes: usize, formats: u32, generation: u32, privacy: ClipboardPrivacy },
    /// Something that isn't sent took the place of what was sent (generation).
    Unsent(u32),
    /// Files were copied here (…, generation).
    Files(Vec<PathBuf>, u32),
    /// What the host copied took the place of what was copied here.
    Replaced,
    /// Every change until this question (`Clip::looks`) was handed on.
    Looked(u64),
    /// (…, generation, order)
    Incoming(ClipboardData, ClipboardPrivacy, u32, u64),
}

/// The registered clipboard formats, and what the viewer and the host (`host::win::clipboard`) do
/// with an open clipboard.
pub(crate) struct Formats {
    png: u32,
    html: u32,
    rtf: u32,
    /// (name, registered id) of the clipboard privacy markers.
    privacy: Vec<(&'static str, u32)>,
}

impl Formats {
    pub(crate) fn register() -> Formats {
        Formats {
            png: unsafe { RegisterClipboardFormatW(w!("PNG")) },
            html: unsafe { RegisterClipboardFormatW(w!("HTML Format")) },
            rtf: unsafe { RegisterClipboardFormatW(w!("Rich Text Format")) },
            privacy: PRIVACY_FORMATS
                .iter()
                .map(|&n| {
                    let wide: Vec<u16> = n.encode_utf16().chain(std::iter::once(0)).collect();
                    (n, unsafe { RegisterClipboardFormatW(windows::core::PCWSTR(wide.as_ptr())) })
                })
                .collect(),
        }
    }

    /// The marker that makes the open clipboard's content private, if any (`clipboard::privacy_marker`).
    pub(crate) unsafe fn private(&self) -> Option<&'static str> {
        let present: Vec<(&str, Option<u32>)> = self
            .privacy
            .iter()
            .filter(|&&(_, id)| id != 0 && IsClipboardFormatAvailable(id).is_ok())
            .map(|&(name, id)| (name, read_global(id, 64).filter(|b| b.len() >= 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))))
            .collect();
        privacy_marker(&present)
    }

    /// What the open clipboard holds, of the kinds in `formats` (CLIP_CAPS_*): text (if not empty)
    /// before an image, and with its formatting (§5.1) if that is asked for.
    pub(crate) unsafe fn content(&self, formats: u32, max_bytes: usize) -> Option<LocalClip> {
        if formats & CLIP_CAPS_TEXT != 0 {
            if let Some(b) = read_global(CF_UNICODETEXT, 4 * max_bytes + 8) {
                let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                let text = utf16_to_wire(&units);
                if !text.is_empty() {
                    if !Formatted::wanted(&text, formats) {
                        return Some(LocalClip::Text(text));
                    }
                    let read = |id, kind, max| if id != 0 && formats & kind != 0 { read_global(id, max) } else { None };
                    let html = read(self.html, CLIP_CAPS_HTML, max_bytes).and_then(|b| crate::formatted::from_windows(&b));
                    let rtf = read(self.rtf, CLIP_CAPS_RTF, max_bytes);
                    let formatted = html.is_some() || rtf.is_some();
                    let png = if formatted { read(self.png, CLIP_CAPS_PNG, FORMATTED_MAX) } else { None };
                    return Some(Formatted { text, html, rtf, png: png.map(|b| crate::clipboard::png_trim(&b).to_vec()) }.into());
                }
            }
        }
        if formats & CLIP_CAPS_PNG != 0 {
            if self.png != 0 {
                if let Some(b) = read_global(self.png, MAX_READ_BYTES) {
                    let n = crate::clipboard::png_trim(&b).len();
                    let mut b = b;
                    b.truncate(n);
                    return Some(LocalClip::Png(b));
                }
            }
            if let Some(b) = read_global(CF_DIB, MAX_READ_BYTES) {
                return Some(LocalClip::Dib(b));
            }
        }
        None
    }

    pub(crate) unsafe fn has_files(&self) -> bool {
        IsClipboardFormatAvailable(CF_HDROP).is_ok()
    }

    /// None if absent or unreadable. An empty list can have ordinary text next to it.
    pub(crate) unsafe fn files(&self) -> Option<Vec<PathBuf>> {
        if !self.has_files() {
            return None;
        }
        let h = GetClipboardData(CF_HDROP).ok()?;
        let paths = super::files::dropped(windows::Win32::UI::Shell::HDROP(h.0));
        // DragQueryFileW also returns zero on failure. Don't expose the accompanying
        // text (often file names) unless the block actually contains an empty list.
        if paths.is_empty() && !empty_drop(&read_global(CF_HDROP, 4096)?) {
            return None;
        }
        if paths.iter().any(|p| p.as_os_str().is_empty()) {
            return None;
        }
        Some(paths)
    }

    /// Replaces what the open clipboard holds, and closes it. Returns whether every format was set,
    /// and the marker of the clipboard as it is now. Err = not written.
    pub(crate) unsafe fn write_and_close(&self, hwnd: HWND, p: &Prepared) -> Result<(bool, u64), &'static str> {
        // A concealed item needs every exclusion format: if one failed to register, leave the
        // clipboard as it is instead of emptying it for nothing.
        if p.privacy == ClipboardPrivacy::Concealed && self.privacy.iter().any(|&(_, fmt)| fmt == 0) {
            let _ = CloseClipboard();
            return Err("a privacy clipboard format isn't registered");
        }
        let mut ok = EmptyClipboard().is_ok();
        // Install the history/cloud exclusions while locked, before publishing any secret.
        if p.privacy == ClipboardPrivacy::Concealed && ok {
            ok = self.privacy.iter().all(|&(_, fmt)| set_global(fmt, &0u32.to_le_bytes()));
        }
        if !ok {
            let _ = CloseClipboard();
            return Err("the clipboard refused it");
        }
        // The richest first, as Windows asks for it.
        if let Some(h) = p.html.as_ref().filter(|_| self.html != 0) {
            ok &= set_global(self.html, h);
        }
        if let Some(r) = p.rtf.as_ref().filter(|_| self.rtf != 0) {
            ok &= set_global(self.rtf, r);
        }
        if let Some(t) = &p.text_utf16 {
            ok &= set_global(CF_UNICODETEXT, std::slice::from_raw_parts(t.as_ptr() as *const u8, t.len() * 2));
        }
        if let Some(png) = &p.png {
            if self.png != 0 {
                ok &= set_global(self.png, png);
            }
        }
        if let Some(dib) = &p.dib {
            ok &= set_global(CF_DIB, dib);
        }
        // The marker is read after CloseClipboard (closing a clipboard that was written bumps the
        // sequence number; a marker read before it would never match, so a later guarded clear
        // (`owns`) of a synced secret would never apply). Read first, then check we are still the
        // owner: another app that wrote meanwhile would have emptied the clipboard and taken
        // ownership, and its write must not be taken for ours; then the pre-close marker is kept,
        // which matches nothing.
        let inside = GetClipboardSequenceNumber() as u64;
        let _ = CloseClipboard();
        let after = GetClipboardSequenceNumber() as u64;
        let still_ours = GetClipboardOwner().ok() == Some(hwnd);
        Ok((ok, if still_ours { after } else { inside }))
    }
}

/// DROPFILES starts with the offset of the names and ends with a BOOL for wide names.
/// An empty list has only its two NUL terminators.
fn empty_drop(block: &[u8]) -> bool {
    let Some(header) = block.get(..20) else { return false };
    let offset = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    let wide = header[16..20] != [0; 4];
    if offset < header.len() || (wide && !offset.is_multiple_of(2)) {
        return false;
    }
    let terminators: &[u8] = if wide { &[0; 4] } else { &[0; 2] };
    block.get(offset..).is_some_and(|names| names.starts_with(terminators))
}

struct Clip {
    peer: Mutex<Option<Peer>>,
    pending: Mutex<Option<Prepared>>,
    jobs: Mutex<mpsc::Sender<Job>>,
    hwnd: AtomicIsize,
    formats: Formats,
    seq: AtomicU32,
    generation: AtomicU32,
    /// Counts what arrives from the host (contents and "files copied"), so that the newest wins.
    order: AtomicU64,
    /// `order` of the last "files copied".
    files_order: AtomicU64,
    /// The connection ended: a secret it left on the clipboard has to go.
    drop_secret: AtomicBool,
    /// Held while the host is told about the switch, so that it hears the newest state last.
    telling: Mutex<()>,
    /// Whether this PC is locked: then nothing that is copied on it is sent, now or later (§5).
    lock: Question,
    /// What `guard` holds as sent wasn't, because this PC locked.
    not_sent: AtomicBool,
    /// How often somebody asked for every change until then to be looked at, and up to which of these
    /// questions that is done.
    looks: Mutex<(u64, u64)>,
    looked: Condvar,
}

static CLIP: OnceLock<Clip> = OnceLock::new();

/// `--clipboard-sync-secrets` / GLIDE_CLIPBOARD_SYNC_SECRETS=1: also send content marked private
/// by its source app (password managers). Default false. (Moves to config.json later.)
static SYNC_SECRETS: AtomicBool = AtomicBool::new(false);

pub fn set_sync_secrets(on: bool) {
    SYNC_SECRETS.store(on, Ordering::Relaxed);
}

/// User switch (runtime). Off = no listener, nothing sent, incoming clipboards dropped.
static ACTIVE: AtomicBool = AtomicBool::new(true);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

/// What the last ClientHello said about the switch.
static HELLO: AtomicBool = AtomicBool::new(true);

/// A ClientHello is being made that says sync is `on`.
pub fn for_hello(on: bool) -> bool {
    HELLO.store(on, Ordering::SeqCst);
    on
}

/// UI thread: turn sync on/off at runtime. Turning it on doesn't send what was copied while it
/// was off (only later changes are synced).
pub fn set_active(hwnd: HWND, on: bool) {
    if ACTIVE.swap(on, Ordering::SeqCst) == on {
        return;
    }
    unsafe {
        if on {
            UI.with(|u| {
                let mut u = u.borrow_mut();
                u.guard.baseline(GetClipboardSequenceNumber() as u64);
                // Copying what was synced last is a new copy.
                u.guard.forget();
            });
            let _ = AddClipboardFormatListener(hwnd);
        } else {
            let _ = RemoveClipboardFormatListener(hwnd);
            let _ = KillTimer(Some(hwnd), READ_TIMER);
            let _ = KillTimer(Some(hwnd), APPLY_TIMER);
            UNREAD.set(None);
        }
    }
    super::files::switch_copied(on);
    if let Some(c) = CLIP.get() {
        if !on {
            // What is on its way in either direction stays there, also if sync goes on again soon.
            let mut peer = c.peer.lock().unwrap();
            let generation = c.generation.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(p) = peer.as_mut() {
                p.generation = generation;
                // A host that follows the switch removes a secret itself. An older one has to be asked.
                if p.formats & CLIP_CAPS_SWITCH == 0 {
                    let _ = c.jobs.lock().unwrap().send(Job::Unsent(generation));
                }
            }
            *c.pending.lock().unwrap() = None;
            drop(peer);
            remove_secret(hwnd);
        }
        tell_host(c);
    }
    eprintln!("clipboard: sync switched {}", if on { "on" } else { "off" });
}

/// Sends `ClipboardSwitch` if the host can follow the switch and doesn't know its state.
fn tell_host(c: &Clip) {
    let _turn = c.telling.lock().unwrap();
    let on = is_active();
    let sender = c.peer.lock().unwrap().as_mut().filter(|p| p.formats & CLIP_CAPS_SWITCH != 0 && p.told != on).map(|p| {
        p.told = on;
        p.sender.clone()
    });
    if let Some(s) = sender {
        if let Err(e) = s.send(&ClientMsg::ClipboardSwitch { on: on.into() }) {
            eprintln!("clipboard: send failed: {e}");
        }
    }
}

/// Sync is on, but this connection has none: the host's Glide is older and only looks at the
/// ClientHello. Not where the session doesn't allow it anyway.
pub fn needs_reconnect() -> bool {
    let forbidden = || super::managed::active().is_some_and(|a| a.permissions.effective().clipboard == Direction::Off);
    is_active() && !negotiated() && !forbidden()
}

/// The current connection negotiated clipboard sync (the host sent ClipboardCaps).
fn negotiated() -> bool {
    CLIP.get().is_some_and(|c| c.peer.lock().unwrap().is_some())
}

#[derive(Default)]
struct UiClip {
    generation: u32,
    guard: EchoGuard,
    read_tries: u32,
    /// This PC was locked when Windows reported the change that is read next.
    noticed_locked: bool,
    lock_tries: u32,
    /// The log says that copies stay here; until one is sent again.
    said_locked: bool,
    apply_tries: u32,
    secret_tries: u32,
}

thread_local! {
    /// Which connection and clipboard change started the settle/retry timer.
    static UNREAD: Cell<Option<(u32, u64)>> = const { Cell::new(None) };
    static UI: RefCell<UiClip> = RefCell::new(UiClip::default());
    /// The marker at which the clipboard holds a secret of the host's.
    static SECRET: Cell<Option<u64>> = const { Cell::new(None) };
}

/// UI thread, once, after the window exists.
pub fn init(hwnd: HWND) {
    init_on(hwnd, Box::new(crate::host::win::desktop::lock));
}

fn init_on(hwnd: HWND, lock: Ask) {
    let (tx, rx) = mpsc::channel::<Job>();
    let clip = Clip {
        peer: Mutex::new(None),
        pending: Mutex::new(None),
        jobs: Mutex::new(tx),
        hwnd: AtomicIsize::new(hwnd.0 as isize),
        formats: Formats::register(),
        seq: AtomicU32::new(0),
        generation: AtomicU32::new(0),
        order: AtomicU64::new(0),
        files_order: AtomicU64::new(0),
        drop_secret: AtomicBool::new(false),
        telling: Mutex::new(()),
        lock: Question::new(lock),
        not_sent: AtomicBool::new(false),
        looks: Mutex::default(),
        looked: Condvar::new(),
    };
    if CLIP.set(clip).is_err() {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("glide-clip".into()).spawn(move || worker(rx)) {
        eprintln!("clipboard: worker thread failed: {e}");
        return;
    }
    // Track the sequence number from the start: only changes made during a session are sent.
    UI.with(|u| u.borrow_mut().guard.baseline(unsafe { GetClipboardSequenceNumber() } as u64));
    if !is_active() {
        return; // switched off (config); set_active(true) adds the listener later
    }
    if let Err(e) = unsafe { AddClipboardFormatListener(hwnd) } {
        eprintln!("clipboard: AddClipboardFormatListener failed: {e}");
    }
}

pub fn shutdown(hwnd: HWND) {
    disable();
    super::files::shutdown();
    // No timer runs any more: wait here for a program that keeps the clipboard open.
    for _ in 0..QUIT_TRIES {
        if try_remove_secret(hwnd) {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
    }
}

/// Receiver thread: the host sent ClipboardCaps on this connection.
pub fn enable(sender: Sender, formats: u32, max_bytes: u32) {
    let Some(c) = CLIP.get() else { return };
    let max_bytes = (max_bytes as usize).min(CLIPBOARD_MAX_BYTES);
    let told = HELLO.load(Ordering::SeqCst);
    eprintln!("clipboard: negotiated, {} (host formats {formats:#x}, max {max_bytes} bytes)", if is_active() { "on" } else { "off" });
    {
        let mut peer = c.peer.lock().unwrap();
        let generation = c.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let baseline = unsafe { GetClipboardSequenceNumber() } as u64;
        *peer = Some(Peer { sender, max_bytes, formats, baseline, generation, told, has_secret: Arc::default() });
    }
    if formats & CLIP_CAPS_FORMATTED != 0 {
        let takes = ClientMsg::ClipboardTakes { formats: CLIP_CAPS_TEXT | CLIP_CAPS_PNG | CLIP_CAPS_FORMATTED };
        if let Some(Err(e)) = c.peer.lock().unwrap().as_ref().map(|p| p.sender.send(&takes)) {
            eprintln!("clipboard: send failed: {e}");
        }
    }
    // The user may have changed it since the ClientHello.
    tell_host(c);
}

/// Session thread: the connection ended.
pub fn disable() {
    let Some(c) = CLIP.get() else { return };
    {
        let mut peer = c.peer.lock().unwrap();
        c.generation.fetch_add(1, Ordering::SeqCst);
        *peer = None;
        *c.pending.lock().unwrap() = None;
    }
    // On the UI thread, before anything the next connection brings.
    c.drop_secret.store(true, Ordering::SeqCst);
    wake_ui(c);
}

/// Has the UI thread call `on_app_clipboard`.
fn wake_ui(c: &Clip) {
    let hwnd = c.hwnd.load(Ordering::Relaxed);
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_CLIPBOARD, WPARAM(0), LPARAM(0));
    }
}

/// UI thread: sync went off or the connection ended, so nobody is left to clear a secret that it put on
/// the clipboard (§5, "Secrets don't outlive the sync").
fn remove_secret(hwnd: HWND) {
    if try_remove_secret(hwnd) {
        return UI.with(|u| u.borrow_mut().secret_tries = 0);
    }
    let tries = UI.with(|u| {
        let mut u = u.borrow_mut();
        u.secret_tries += 1;
        u.secret_tries
    });
    retry(hwnd, SECRET_TIMER, tries, "removing a secret");
}

/// False = another program has the clipboard open.
fn try_remove_secret(hwnd: HWND) -> bool {
    let Some(at) = SECRET.get() else { return true };
    let marker = || u64::from(unsafe { GetClipboardSequenceNumber() });
    if marker() == at {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
            return false;
        }
        // Something may have been copied until it was open.
        let gone = marker() == at && unsafe { EmptyClipboard() }.is_ok();
        unsafe {
            let _ = CloseClipboard();
        }
        if gone {
            UI.with(|u| u.borrow_mut().guard.baseline(marker()));
            eprintln!("clipboard: a secret from the host was removed, because its sync ended");
        }
    }
    SECRET.set(None);
    true
}

/// Receiver thread: capture the negotiation and connection that authorized this job.
pub fn incoming(data: ClipboardData, privacy: ClipboardPrivacy) {
    let Some(c) = CLIP.get() else { return };
    let peer = c.peer.lock().unwrap();
    let Some(peer) = peer.as_ref() else { return };
    if !is_active() || (privacy != ClipboardPrivacy::Ordinary && peer.formats & CLIP_CAPS_PRIVACY == 0) { return; }
    let order = c.order.fetch_add(1, Ordering::Relaxed) + 1;
    let _ = c.jobs.lock().unwrap().send(Job::Incoming(data, privacy, peer.generation, order));
}

/// Receiver thread: files were copied on the Mac (`win::paste` puts them on the clipboard). Contents
/// that arrived before must not replace them.
pub fn files_copied() {
    let Some(c) = CLIP.get() else { return };
    c.files_order.store(c.order.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
}

/// Any thread: asks for every change until now to be looked at. Files that were copied while another window
/// had the keyboard are announced then, if they are still on the clipboard. Returns the question's number.
pub fn look() -> Option<u64> {
    let c = CLIP.get()?;
    let n = {
        let mut l = c.looks.lock().unwrap();
        l.0 += 1;
        l.0
    };
    // SAFETY: the viewer's window, or none any more: then it fails.
    let posted = unsafe { PostMessageW(Some(HWND(c.hwnd.load(Ordering::Relaxed) as *mut _)), WM_APP_LOOK, WPARAM(0), LPARAM(0)) };
    posted.is_ok().then_some(n)
}

/// `look`, and waits until it was done; false = it takes too long, or sync ended. Not on the UI thread.
pub fn settled() -> bool {
    let (Some(c), Some(n)) = (CLIP.get(), look()) else { return false };
    let end = Instant::now() + LOOK_LIMIT;
    let mut l = c.looks.lock().unwrap();
    while l.1 < n {
        let left = end.saturating_duration_since(Instant::now());
        // Without a connection nobody waits for the answer.
        if left.is_zero() || !negotiated() {
            return false;
        }
        l = c.looked.wait_timeout(l, left.min(Duration::from_millis(200))).unwrap().0;
    }
    true
}

/// UI thread: WM_APP_LOOK, and after every look at the clipboard.
pub fn on_look() {
    let Some(c) = CLIP.get() else { return };
    let asked = c.looks.lock().unwrap().0;
    // A request to list previously copied files can beat WM_CLIPBOARDUPDATE to
    // the window. Check for their replacement before releasing the waiting paste.
    on_clipboard_update(HWND(c.hwnd.load(Ordering::Relaxed) as *mut _));
    if UNREAD.get().is_none() {
        let _ = c.jobs.lock().unwrap().send(Job::Looked(asked));
    }
}

pub fn is_timer(id: usize) -> bool {
    matches!(id, READ_TIMER | APPLY_TIMER | SECRET_TIMER)
}

pub fn on_timer(hwnd: HWND, id: usize) {
    unsafe {
        let _ = KillTimer(Some(hwnd), id);
    }
    match id {
        READ_TIMER => read_and_send(hwnd),
        APPLY_TIMER => apply_pending(hwnd),
        SECRET_TIMER => remove_secret(hwnd),
        _ => {}
    }
}

/// UI thread: WM_CLIPBOARDUPDATE.
pub fn on_clipboard_update(hwnd: HWND) {
    let Some(c) = CLIP.get() else { return };
    if !is_active() {
        return;
    }
    let Some((generation, baseline)) = c.peer.lock().unwrap().as_ref().map(|p| (p.generation, p.baseline)) else { return };
    let marker = unsafe { GetClipboardSequenceNumber() } as u64;
    if marker == baseline {
        return; // copied before this connection
    }
    if !UI.with(|u| u.borrow_mut().guard.changed(marker)) {
        return; // our own write (or nothing new)
    }
    if unsafe { GetClipboardOwner() }.is_ok_and(super::paste::owns) {
        // Files copied on the host: nothing to send, and they replaced what was synced last.
        UI.with(|u| u.borrow_mut().guard.forget());
        let _ = c.jobs.lock().unwrap().send(Job::Replaced);
        return;
    }
    if unsafe { GetClipboardOwner() }.ok().map(|o| o.0) == Some(hwnd.0) {
        return; // our own write
    }
    let locked = c.lock.now() == Lock::Locked;
    UI.with(|u| {
        let mut u = u.borrow_mut();
        (u.read_tries, u.lock_tries, u.noticed_locked) = (0, 0, locked);
    });
    UNREAD.set(Some((generation, marker)));
    // SAFETY: this thread's window; a timer that is already running starts again.
    if unsafe { SetTimer(Some(hwnd), READ_TIMER, SETTLE_MS, None) } == 0 {
        read_and_send(hwnd);
    }
}

/// False = given up.
fn retry(hwnd: HWND, timer: usize, tries: u32, what: &str) -> bool {
    if tries < MAX_TRIES {
        if unsafe { SetTimer(Some(hwnd), timer, 30, None) } != 0 {
            return true;
        }
        eprintln!("clipboard: {what}: couldn't schedule another try");
        return false;
    }
    eprintln!("clipboard: {what}: clipboard stayed locked by another app, giving up");
    false
}

/// UI thread: what was copied here isn't sent. The host must not keep a secret that it replaced (§5).
fn unsent(c: &Clip, generation: u32) {
    // The same content copied again is a new copy.
    UI.with(|u| u.borrow_mut().guard.forget());
    let _ = c.jobs.lock().unwrap().send(Job::Unsent(generation));
}

/// UI thread, before anything on the clipboard is looked at. False = this PC is locked, so what is there
/// stays here for good. None = it doesn't say, and is asked again in a moment.
fn may_read(hwnd: HWND, c: &Clip, generation: u32) -> Option<bool> {
    let answer = if UI.with(|u| std::mem::take(&mut u.borrow_mut().noticed_locked)) { Lock::Locked } else { c.lock.now() };
    let again = UI.with(|u| {
        let mut u = u.borrow_mut();
        match answer {
            Lock::Open => u.said_locked = false,
            Lock::Unknown(_) if u.lock_tries < TRIES => {
                u.lock_tries += 1;
                return true;
            }
            _ => {}
        }
        false
    });
    // SAFETY: this thread's window.
    if again && unsafe { SetTimer(Some(hwnd), READ_TIMER, AGAIN.as_millis() as u32, None) } != 0 {
        return None;
    }
    if answer != Lock::Open {
        if !UI.with(|u| std::mem::replace(&mut u.borrow_mut().said_locked, true)) {
            eprintln!("clipboard: this PC is locked, so what is copied on it isn't sent");
        }
        unsent(c, generation);
    }
    Some(answer == Lock::Open)
}

fn read_and_send(hwnd: HWND) {
    let Some((generation, marker)) = UNREAD.get() else { return };
    if read_now(hwnd, generation, marker) && UNREAD.get() == Some((generation, marker)) {
        UNREAD.set(None);
        on_look();
    }
}

/// False = the timer asks again.
fn read_now(hwnd: HWND, generation: u32, expected: u64) -> bool {
    let Some(c) = CLIP.get() else { return true };
    if !is_active() {
        return true;
    }
    let Some((formats, max_bytes)) = c.peer.lock().unwrap().as_ref().filter(|p| p.generation == generation).map(|p| (p.formats, p.max_bytes))
    else {
        return true;
    };
    if super::managed::active().is_some_and(|a| !a.permissions.effective().clipboard.to_host()) { return true; }
    match may_read(hwnd, c, generation) {
        Some(true) => {}
        Some(false) => return true,
        None => return false,
    }
    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        let tries = UI.with(|u| {
            let mut u = u.borrow_mut();
            u.read_tries += 1;
            u.read_tries
        });
        let again = retry(hwnd, READ_TIMER, tries, "read");
        if !again {
            unsent(c, generation);
        }
        return !again;
    }
    // A second copy may already be there, ahead of its notification. Let on_look
    // give it its own settling time and lock check.
    if unsafe { GetClipboardSequenceNumber() } as u64 != expected {
        unsafe { let _ = CloseClipboard(); }
        return true;
    }
    if unsafe { GetClipboardOwner() }.is_ok_and(|o| o == hwnd || super::paste::owns(o)) {
        unsafe { let _ = CloseClipboard(); }
        return true;
    }
    // SAFETY: the clipboard is open, and closed here.
    if super::files::announces() && unsafe { c.formats.has_files() } {
        let paths = unsafe {
            let secret = c.formats.private().is_some() && !SYNC_SECRETS.load(Ordering::Relaxed);
            if secret {
                eprintln!("clipboard: files marked private, not announced");
            }
            if secret { None } else { c.formats.files() }
        };
        // Only a successfully read, empty list falls through to ordinary clipboard sync.
        if !matches!(&paths, Some(p) if p.is_empty()) {
            let marker = unsafe { GetClipboardSequenceNumber() } as u64;
            unsafe { let _ = CloseClipboard(); }
            UI.with(|u| u.borrow_mut().guard.baseline(marker));
            if let Some(paths) = paths {
                UI.with(|u| u.borrow_mut().guard.forget());
                let _ = c.jobs.lock().unwrap().send(Job::Files(paths, generation));
            } else {
                unsent(c, generation);
            }
            return true;
        }
    }
    let clip = unsafe { read_open_clipboard(c, formats, SYNC_SECRETS.load(Ordering::Relaxed), max_bytes) };
    let marker = unsafe { GetClipboardSequenceNumber() } as u64;
    unsafe {
        let _ = CloseClipboard();
    }
    // Rendering delayed text can advance the sequence number while the clipboard is open.
    UI.with(|u| {
        let mut u = u.borrow_mut();
        if u.generation != generation { *u = UiClip { generation, ..Default::default() }; }
        u.guard.baseline(marker);
    });
    let (clip, privacy) = match clip {
        Ok(Some(clip)) => clip,
        Ok(None) => {
            unsent(c, generation);
            return true;
        }
        Err(why) => {
            eprintln!("clipboard: {why}");
            unsent(c, generation);
            return true;
        }
    };
    let hash = if privacy == ClipboardPrivacy::Concealed { !clip.hash() } else { clip.hash() };
    if c.not_sent.swap(false, Ordering::SeqCst) {
        UI.with(|u| u.borrow_mut().guard.forget());
    }
    if !UI.with(|u| u.borrow_mut().guard.should_send(hash, clip.look(), marker)) {
        // The same content as last sent or applied. No copied files, which make the guard forget.
        return true;
    }
    let seq = next_seq(c);
    let _ = c.jobs.lock().unwrap().send(Job::Outgoing { clip, seq, max_bytes, formats, generation, privacy });
    true
}

/// The text on the clipboard, also one that is marked private: the user has just chosen to have it typed
/// (`viewer::typing`). Empty: none.
pub fn text(hwnd: HWND) -> Result<String, &'static str> {
    // SAFETY: opened for this window of this thread, and closed again.
    unsafe {
        let open = (0..5).any(|i| {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(20));
            }
            OpenClipboard(Some(hwnd)).is_ok()
        });
        if !open {
            return Err("Another program is using the clipboard. Try again");
        }
        let b = read_global(CF_UNICODETEXT, 4 * crate::protocol::CLIPBOARD_MAX_BYTES);
        let _ = CloseClipboard();
        Ok(b.map_or_else(String::new, |b| utf16_to_wire(&b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())))
    }
}

fn next_seq(c: &Clip) -> u32 {
    c.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1).max(1)
}

/// Copy a clipboard format's HGLOBAL contents. Clipboard must be open.
unsafe fn read_global(fmt: u32, limit: usize) -> Option<Vec<u8>> {
    if IsClipboardFormatAvailable(fmt).is_err() {
        return None;
    }
    let h = GetClipboardData(fmt).ok()?;
    let hg = HGLOBAL(h.0);
    let size = GlobalSize(hg);
    if size == 0 {
        return None;
    }
    if size > limit {
        eprintln!("clipboard: local clipboard item is {} MiB, not sent", size >> 20);
        return None;
    }
    let p = GlobalLock(hg) as *const u8;
    if p.is_null() {
        return None;
    }
    let v = std::slice::from_raw_parts(p, size).to_vec();
    let _ = GlobalUnlock(hg);
    Some(v)
}

/// Text (if non-empty) wins; else PNG, else DIB (§5 sender rules). Err = not sent, with the reason
/// (never the content). Clipboard must be open.
unsafe fn read_open_clipboard(c: &Clip, formats: u32, sync_secrets: bool, max_bytes: usize) -> Result<Option<(LocalClip, ClipboardPrivacy)>, String> {
    let mut privacy = ClipboardPrivacy::Ordinary;
    let mut kinds = formats;
    if let Some(m) = c.formats.private() {
        if !sync_secrets || formats & CLIP_CAPS_PRIVACY == 0 {
            return Err(format!("local content is marked private ({m}), not sent"));
        }
        privacy = ClipboardPrivacy::Concealed;
        kinds &= !CLIP_CAPS_FORMATTED; // never of a secret (§5.1)
    }
    if formats & CLIP_CAPS_PRIVACY != 0 && CountClipboardFormats() == 0 {
        return Ok(Some((LocalClip::Clear, ClipboardPrivacy::Clear)));
    }
    Ok(c.formats.content(kinds, max_bytes).map(|clip| (clip, privacy)))
}

/// UI thread: WM_APP_CLIPBOARD.
pub fn on_app_clipboard(hwnd: HWND) {
    if CLIP.get().is_some_and(|c| c.drop_secret.swap(false, Ordering::SeqCst)) {
        remove_secret(hwnd);
    }
    UI.with(|u| u.borrow_mut().apply_tries = 0);
    apply_pending(hwnd);
}

fn apply_pending(hwnd: HWND) {
    let Some(c) = CLIP.get() else { return };
    if !is_active() {
        *c.pending.lock().unwrap() = None; // prepared before sync was switched off
        return;
    }
    if c.pending.lock().unwrap().is_none() {
        return;
    }
    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        let tries = UI.with(|u| {
            let mut u = u.borrow_mut();
            u.apply_tries += 1;
            u.apply_tries
        });
        retry(hwnd, APPLY_TIMER, tries, "apply");
        return;
    }
    let Some(p) = c.pending.lock().unwrap().take() else {
        unsafe {
            let _ = CloseClipboard();
        }
        return;
    };
    let before = unsafe { GetClipboardSequenceNumber() } as u64;
    let current = c.generation.load(Ordering::Relaxed);
    if p.order < c.files_order.load(Ordering::Relaxed) {
        unsafe {
            let _ = CloseClipboard();
        }
        return; // files were copied on the Mac since
    }
    if p.generation != current || !UI.with(|u| {
        let mut u = u.borrow_mut();
        if u.generation != current { *u = UiClip { generation: current, ..Default::default() }; }
        (p.privacy != ClipboardPrivacy::Clear || u.guard.owns(before)) && u.guard.should_apply(p.hash, p.is_formatted(), before)
    }) {
        unsafe {
            let _ = CloseClipboard();
        }
        eprintln!("clipboard <- host: same content as the local clipboard (seq {}), kept as is", p.seq);
        return;
    }
    let (ok, marker) = match unsafe { c.formats.write_and_close(hwnd, &p) } {
        Ok(r) => r,
        Err(why) => return eprintln!("clipboard <- host: seq {} not applied: {why}", p.seq),
    };
    UI.with(|u| u.borrow_mut().guard.did_apply(p.hash, p.is_formatted(), marker));
    let _ = c.jobs.lock().unwrap().send(Job::Replaced);
    SECRET.set((p.privacy == ClipboardPrivacy::Concealed).then_some(marker));
    unsafe {
        let _ = KillTimer(Some(hwnd), SECRET_TIMER); // what it was for is gone
    }
    let what = match (&p.text_utf16, &p.png) {
        (Some(t), _) => format!("text, {} UTF-16 units", t.len().saturating_sub(1)),
        (None, Some(png)) => format!("image, {} bytes PNG", png.len()),
        _ => "nothing".into(),
    };
    if ok {
        super::managed::audit(|q, sid| q.clipboard(sid, false, p.text_utf16.is_none() && p.png.is_some(), p.applied_bytes));
        eprintln!("clipboard <- host: {what} (seq {})", p.seq);
    } else {
        eprintln!("clipboard <- host: {what} (seq {}) — some formats failed to set", p.seq);
    }
}

/// Copy `bytes` into a movable HGLOBAL.
pub(super) unsafe fn global_from(bytes: &[u8]) -> Option<HGLOBAL> {
    let hg = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).ok()?;
    let p = GlobalLock(hg) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(hg));
        return None;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    let _ = GlobalUnlock(hg);
    Some(hg)
}

/// Copy `bytes` into a movable HGLOBAL and hand it to the clipboard (which then owns it).
pub(crate) unsafe fn set_global(fmt: u32, bytes: &[u8]) -> bool {
    let Some(hg) = global_from(bytes) else { return false };
    if SetClipboardData(fmt, Some(HANDLE(hg.0))).is_err() {
        let _ = GlobalFree(Some(hg));
        return false;
    }
    true
}

/// Worker: sends a secret's clear if the host may still hold one.
fn clear_there(c: &Clip, sender: &Sender, has_secret: &AtomicBool, generation: u32) {
    if !has_secret.load(Ordering::SeqCst) {
        return;
    }
    let clear = ClientMsg::ClipboardWithPrivacy(ClipboardData { seq: next_seq(c), ..Default::default() }, ClipboardPrivacy::Clear);
    match sender.send_bulk_plaintext_if(&clear.encode(), || c.generation.load(Ordering::SeqCst) == generation) {
        Ok(true) => {
            has_secret.store(false, Ordering::SeqCst);
            eprintln!("clipboard -> host: the secret sent before is no longer on this clipboard, cleared");
        }
        Ok(false) => {}
        Err(e) => eprintln!("clipboard: send failed: {e}"),
    }
}

fn worker(rx: mpsc::Receiver<Job>) {
    while let Ok(first) = rx.recv() {
        // Coalesce bursts: only the newest outgoing and newest incoming clipboard matter.
        let mut out = None;
        let mut inc = None;
        // Copied files: None = nothing happened, Some(None) = something else is there now.
        let mut files = None;
        let mut looked = None;
        for job in std::iter::once(first).chain(std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(1)).ok())) {
            match job {
                j @ (Job::Outgoing { .. } | Job::Unsent(_)) => (out, files) = (Some(j), Some(None)),
                // The host must not keep a secret that they replaced.
                Job::Files(paths, generation) => (out, files) = (Some(Job::Unsent(generation)), Some(Some((paths, generation)))),
                Job::Replaced => files = Some(None),
                Job::Looked(n) => looked = Some(n),
                Job::Incoming(d, privacy, generation, order) => inc = Some((d, privacy, generation, order)),
            }
        }
        let Some(c) = CLIP.get() else { return };
        let peer = |generation| c.peer.lock().unwrap().as_ref().filter(|p| p.generation == generation).map(|p| (p.sender.clone(), p.has_secret.clone()));
        if files == Some(None) {
            super::files::replaced_here();
        }
        match out {
            Some(Job::Outgoing { clip, seq, max_bytes, formats, generation, privacy }) => {
                let data = clip.into_data(seq, max_bytes, formats);
                match (data, peer(generation)) {
                    (Ok(data), Some((s, has_secret))) => {
                        let what = data.describe();
                        let (image, bytes) = (data.text.is_none() && data.png.is_some(), data.payload_len());
                        let msg = match privacy {
                            ClipboardPrivacy::Ordinary => ClientMsg::Clipboard(data),
                            _ => ClientMsg::ClipboardWithPrivacy(data, privacy),
                        };
                        let secret = privacy == ClipboardPrivacy::Concealed;
                        let had_secret = has_secret.load(Ordering::SeqCst);
                        if secret {
                            has_secret.store(true, Ordering::SeqCst); // also if sending it breaks off
                        }
                        // Behind input, and not at all once sync is off.
                        match c.lock.send(&s, &msg.encode(), || c.generation.load(Ordering::SeqCst) == generation) {
                            Ok(Sent::Yes) => {
                                has_secret.store(secret, Ordering::SeqCst);
                                eprintln!("clipboard -> host: {what}");
                                super::managed::audit(|q, sid| q.clipboard(sid, true, image, bytes));
                            }
                            Ok(Sent::Locked) => {
                                eprintln!("clipboard: this PC locked before what was copied on it could be sent; it stays here");
                                c.not_sent.store(true, Ordering::SeqCst);
                                has_secret.store(had_secret, Ordering::SeqCst);
                                clear_there(c, &s, &has_secret, generation);
                            }
                            Ok(Sent::Stopped) => {}
                            Err(e) => eprintln!("clipboard: send failed: {e}"),
                        }
                    }
                    (Ok(_), None) => {}
                    (Err(e), peer) => {
                        eprintln!("clipboard: {e}");
                        if let Some((s, has_secret)) = peer {
                            clear_there(c, &s, &has_secret, generation);
                        }
                    }
                }
            }
            Some(Job::Unsent(generation)) => {
                if let Some((s, has_secret)) = peer(generation) {
                    clear_there(c, &s, &has_secret, generation);
                }
            }
            _ => {}
        }
        if let Some((paths, generation)) = files.flatten() {
            if peer(generation).is_some() {
                super::files::copied_here(paths);
            }
        }
        if let Some(n) = looked {
            super::files::look_here();
            c.looks.lock().unwrap().1 = n;
            c.looked.notify_all();
        }
        if let Some((d, privacy, generation, order)) = inc {
            match prepare_with_privacy(&d, privacy) {
                Ok(mut p) => {
                    p.generation = generation;
                    p.order = order;
                    if c.generation.load(Ordering::Relaxed) != generation {
                        continue;
                    }
                    *c.pending.lock().unwrap() = Some(p);
                    wake_ui(c);
                }
                Err(e) => eprintln!("clipboard: {e} (seq {})", d.seq),
            }
        }
    }
}

// ------------------------------------------------------------------ headless self-test

static TEST_UPDATES: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        TEST_UPDATES.fetch_add(1, Ordering::Relaxed);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn pump(ms: u64) {
    let end = std::time::Instant::now() + Duration::from_millis(ms);
    unsafe {
        let mut msg = MSG::default();
        while std::time::Instant::now() < end {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Write `items` to the clipboard as another app would (owner = `hwnd`).
unsafe fn external_write(hwnd: HWND, items: &[(u32, Vec<u8>)]) -> Result<(), String> {
    for _ in 0..MAX_TRIES {
        if OpenClipboard(Some(hwnd)).is_ok() {
            let _ = EmptyClipboard();
            let ok = items.iter().all(|(f, b)| set_global(*f, b));
            let _ = CloseClipboard();
            return if ok { Ok(()) } else { Err("SetClipboardData failed".into()) };
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Err("OpenClipboard failed".into())
}

unsafe fn read_back(hwnd: HWND, fmt: u32) -> Result<(Option<LocalClip>, Option<Vec<u8>>), String> {
    let c = CLIP.get().ok_or("not initialized")?;
    OpenClipboard(Some(hwnd)).map_err(|e| format!("OpenClipboard: {e}"))?;
    let clip = read_open_clipboard(c, CLIP_CAPS_TEXT | CLIP_CAPS_PNG, false, CLIPBOARD_MAX_BYTES).ok().flatten().map(|(clip, _)| clip);
    let raw = read_global(fmt, MAX_READ_BYTES);
    let _ = CloseClipboard();
    Ok((clip, raw))
}

/// `glide-client --clipboard-selftest`: exercises the real Win32 clipboard path (apply, read back,
/// echo suppression, external changes) on hidden windows. Run it over SSH: session 0 has its own
/// clipboard, so the interactive user's clipboard is untouched. Prints one line per check.
pub fn selftest() -> Result<(), String> {
    use crate::clipboard::{dib_to_rgba, png_to_rgba, rgba_to_dib, rgba_to_png, Rgba};
    let mut failures = 0;
    let mut check = |ok: bool, what: &str| {
        println!("  {} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
    };
    unsafe {
        let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = w!("GlideClipboardTest");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(test_wndproc),
            hInstance: HINSTANCE(hinst.0),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let mk = || {
            CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("t"), WS_OVERLAPPED, 0, 0, 10, 10, None, None, Some(HINSTANCE(hinst.0)), None)
                .map_err(|e| format!("CreateWindowExW: {e}"))
        };
        let hwnd = mk()?;
        let other = mk()?; // "another app"
        init(hwnd);
        let c = CLIP.get().ok_or("init failed")?;
        check(c.formats.png != 0, "registered \"PNG\" clipboard format");
        pump(100);

        // 1. Text from the host: CRLF on the clipboard, LF when read back, own write not echoed.
        let before = TEST_UPDATES.load(Ordering::Relaxed);
        let sent = ClipboardData { seq: 1, text: Some("line1\nline2 ✓ 🎉".into()), ..Default::default() };
        *c.pending.lock().unwrap() = Some(prepare_incoming(&sent)?);
        apply_pending(hwnd);
        pump(150);
        check(TEST_UPDATES.load(Ordering::Relaxed) > before, "WM_CLIPBOARDUPDATE delivered for our write");
        let marker = GetClipboardSequenceNumber() as u64;
        check(!UI.with(|u| u.borrow_mut().guard.changed(marker)), "own write suppressed by sequence number");
        check(UI.with(|u| u.borrow().guard.owns(marker)), "own write: the post-close marker is ours (a guarded clear applies)");
        check(GetClipboardOwner().ok().map(|o| o.0) == Some(hwnd.0), "own write: clipboard owner is the viewer window");
        let (clip, raw) = read_back(hwnd, CF_UNICODETEXT)?;
        let raw16: Vec<u16> = raw.unwrap_or_default().chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        let end = raw16.iter().position(|&u| u == 0).unwrap_or(raw16.len());
        check(String::from_utf16_lossy(&raw16[..end]) == "line1\r\nline2 ✓ 🎉", "CF_UNICODETEXT has CRLF");
        let back = clip.clone();
        check(back == Some(LocalClip::Text("line1\nline2 ✓ 🎉".into())), "read back as LF text");
        check(!UI.with(|u| u.borrow_mut().guard.should_send(back.unwrap().hash(), None, marker)), "own content suppressed by hash");

        // 2. Image from the host: "PNG" (exact bytes) + CF_DIB.
        let mut px = Vec::new();
        for i in 0..12u8 {
            px.extend_from_slice(&[i * 20, 255 - i * 20, i, if i == 5 { 128 } else { 255 }]);
        }
        let img = Rgba { w: 4, h: 3, px };
        let png = rgba_to_png(&img)?;
        *c.pending.lock().unwrap() = Some(prepare_incoming(&ClipboardData { seq: 2, text: None, png: Some(png.clone()), ..Default::default() })?);
        apply_pending(hwnd);
        pump(100);
        let marker = GetClipboardSequenceNumber() as u64;
        check(!UI.with(|u| u.borrow_mut().guard.changed(marker)), "own image write suppressed");
        let (clip, dib) = read_back(hwnd, CF_DIB)?;
        check(clip == Some(LocalClip::Png(png.clone())), "image read back as the exact PNG bytes");
        let d = dib.map(|d| dib_to_rgba(&d));
        check(matches!(&d, Some(Ok(r)) if r.w == 4 && r.h == 3 && r.px[..4] == img.px[..4]), "CF_DIB set and decodable");

        // 3. Another app copies text: detected, read, sent.
        let ext: Vec<u8> = "ext\r\ntext\0".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        external_write(other, &[(CF_UNICODETEXT, ext)])?;
        pump(100);
        let marker = GetClipboardSequenceNumber() as u64;
        check(UI.with(|u| u.borrow_mut().guard.changed(marker)), "external change detected");
        check(GetClipboardOwner().ok().map(|o| o.0) != Some(hwnd.0), "external change: owner is not the viewer");
        let (clip, _) = read_back(hwnd, CF_UNICODETEXT)?;
        check(clip == Some(LocalClip::Text("ext\ntext".into())), "external CRLF text read as LF");
        check(UI.with(|u| u.borrow_mut().guard.should_send(clip.unwrap().hash(), None, marker)), "external text would be sent");
        // The host echoing that text back must not rewrite the (unchanged) clipboard.
        let echo = ClipboardData { seq: 3, text: Some("ext\ntext".into()), ..Default::default() };
        *c.pending.lock().unwrap() = Some(prepare_incoming(&echo)?);
        apply_pending(hwnd);
        pump(50);
        check(GetClipboardSequenceNumber() as u64 == marker, "echo of just-sent content not re-applied");

        // 4. Another app copies a DIB only (e.g. Paint): DIB -> PNG.
        external_write(other, &[(CF_DIB, rgba_to_dib(&Rgba { w: 2, h: 2, px: vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 9, 9, 9, 255] }))])?;
        pump(100);
        let (clip, _) = read_back(hwnd, CF_DIB)?;
        let ok = match clip {
            Some(dib @ LocalClip::Dib(_)) => match dib.into_data(3, CLIPBOARD_MAX_BYTES, 0) {
                Ok(ClipboardData { png: Some(p), .. }) => png_to_rgba(&p).map(|r| r.px[..8] == [255, 0, 0, 255, 0, 255, 0, 255]).unwrap_or(false),
                _ => false,
            },
            _ => false,
        };
        check(ok, "external DIB read and converted to PNG");

        // 5. Text wins over an image when both are present (Excel-style).
        let t: Vec<u8> = "cells\0".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        external_write(other, &[(CF_UNICODETEXT, t), (CF_DIB, rgba_to_dib(&img))])?;
        pump(50);
        let (clip, _) = read_back(hwnd, CF_UNICODETEXT)?;
        check(clip == Some(LocalClip::Text("cells".into())), "text preferred over image");

        // 6. Privacy markers (password managers): not sent unless --clipboard-sync-secrets.
        let fmt = |n: &str| {
            let wide: Vec<u16> = n.encode_utf16().chain(std::iter::once(0)).collect();
            RegisterClipboardFormatW(windows::core::PCWSTR(wide.as_ptr()))
        };
        let secret: Vec<u8> = "hunter2\0".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let cases: [(&str, Vec<u8>, bool); 5] = [
            ("ExcludeClipboardContentFromMonitorProcessing", vec![], true),
            ("Clipboard Viewer Ignore", vec![], true),
            ("CanIncludeInClipboardHistory", 0u32.to_le_bytes().to_vec(), true),
            ("CanUploadToCloudClipboard", 0u32.to_le_bytes().to_vec(), true),
            ("CanIncludeInClipboardHistory", 1u32.to_le_bytes().to_vec(), false),
        ];
        for (name, value, private) in cases {
            external_write(other, &[(CF_UNICODETEXT, secret.clone()), (fmt(name), value)])?;
            OpenClipboard(Some(hwnd)).map_err(|e| format!("OpenClipboard: {e}"))?;
            let respected = read_open_clipboard(c, CLIP_CAPS_TEXT, false, CLIPBOARD_MAX_BYTES);
            let opted_in = read_open_clipboard(c, CLIP_CAPS_TEXT | CLIP_CAPS_PRIVACY, true, CLIPBOARD_MAX_BYTES);
            let _ = CloseClipboard();
            let ok = if private {
                respected.as_ref().is_err_and(|e| e.contains(name) && !e.contains("hunter2"))
            } else {
                respected == Ok(Some((LocalClip::Text("hunter2".into()), ClipboardPrivacy::Ordinary)))
            };
            check(ok, &format!("{name}{} -> {}", if private { "" } else { "=1" }, if private { "not sent" } else { "sent" }));
            check(opted_in == Ok(Some((LocalClip::Text("hunter2".into()), if private { ClipboardPrivacy::Concealed } else { ClipboardPrivacy::Ordinary }))), &format!("{name}: sent with --clipboard-sync-secrets"));
        }

        shutdown(hwnd);
        let _ = DestroyWindow(other);
        let _ = DestroyWindow(hwnd);
    }
    if failures == 0 {
        println!("CLIPBOARD SELFTEST PASSED");
        Ok(())
    } else {
        Err(format!("{failures} clipboard check(s) failed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::clipboard::tests::Peer as Host;
    use crate::host::win::clipboard::tests::{text, App};

    #[test]
    fn only_an_empty_file_list_allows_the_text_alongside_it() {
        let mut drop = [0u8; 24];
        drop[0] = 20;
        drop[16] = 1;
        assert!(empty_drop(&drop));
        assert!(!empty_drop(&drop[..22]));
        let mut misaligned = [0u8; 25];
        misaligned[0] = 21;
        misaligned[16] = 1;
        assert!(!empty_drop(&misaligned));
        drop[16] = 0;
        assert!(empty_drop(&drop[..22]));
        drop[20] = b'C';
        assert!(!empty_drop(&drop));
        drop[0] = 4;
        assert!(!empty_drop(&drop));
        drop[..4].fill(255);
        assert!(!empty_drop(&drop));
        assert!(!empty_drop(&[]));
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_CLIPBOARDUPDATE => on_clipboard_update(hwnd),
            WM_APP_CLIPBOARD => on_app_clipboard(hwnd),
            WM_APP_LOOK => on_look(),
            WM_TIMER if is_timer(wp.0) => on_timer(hwnd, wp.0),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }

    fn window() -> HWND {
        unsafe {
            let hinst = HINSTANCE(windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap().0);
            let class = w!("GlideViewerClipboardTest");
            let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class, ..Default::default() };
            RegisterClassExW(&wc);
            CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("t"), WS_OVERLAPPED, 0, 0, 10, 10, None, None, Some(hinst), None).unwrap()
        }
    }

    fn sent(h: &mut Host) -> Vec<ClientMsg> {
        h.records().iter().map(|r| ClientMsg::decode(r).unwrap()).collect()
    }

    /// Everything the viewer sends within a moment, without the numbers of the contents.
    fn after_a_moment(h: &mut Host) -> Vec<ClientMsg> {
        pump(400);
        let plain = |d| ClipboardData { seq: 0, ..d };
        sent(h)
            .into_iter()
            .map(|m| match m {
                ClientMsg::Clipboard(d) => ClientMsg::Clipboard(plain(d)),
                ClientMsg::ClipboardWithPrivacy(d, p) => ClientMsg::ClipboardWithPrivacy(plain(d), p),
                m => m,
            })
            .collect()
    }

    fn wait(app: &App, what: &str, want: (Option<ClipboardData>, bool)) {
        let until = Instant::now() + Duration::from_secs(5);
        while app.paste() != want {
            assert!(Instant::now() < until, "{what}: {:?}", app.paste());
            pump(10);
        }
    }

    /// Replaces what is on this PC's clipboard, so it is ignored elsewhere than in CI.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn the_switch_and_the_real_clipboard() {
        use ClipboardPrivacy::*;
        const FORMATS: u32 = CLIP_CAPS_TEXT | CLIP_CAPS_PNG | CLIP_CAPS_PRIVACY | CLIP_CAPS_SWITCH;
        let copy = |s: &str| ClientMsg::Clipboard(text(s));
        let switch = |on: bool| ClientMsg::ClipboardSwitch { on: on.into() };
        let connect = |hello: bool, formats: u32| {
            let (tx, h) = Host::link();
            for_hello(hello);
            enable(tx, formats, CLIPBOARD_MAX_BYTES as u32);
            h
        };
        let (app, hwnd, pc) = (App::new(), window(), crate::lock::tests::Says::default());
        init_on(hwnd, pc.ask());
        // A notification in the queue at negotiation belongs to the old clipboard.
        app.copy(&text("before the session"), Ordinary);
        let mut h = connect(true, FORMATS);
        assert_eq!(after_a_moment(&mut h), []);
        // Likewise a read that has already been scheduled when the connection changes.
        app.copy(&text("old connection"), Ordinary);
        on_clipboard_update(hwnd);
        assert!(UNREAD.get().is_some());
        disable();
        let mut h = connect(true, FORMATS);
        assert_eq!(after_a_moment(&mut h), []);
        assert!(UNREAD.get().is_none());

        // A file-list request beats the first notification, then the first timer
        // beats the second notification. Only the second copy should be sent.
        app.copy(&text("first"), Ordinary);
        on_look();
        assert!(UNREAD.get().is_some());
        // Another application has the clipboard open when the timer first fires.
        std::thread::scope(|s| {
            let (ready, opened) = mpsc::channel();
            let (release, done) = mpsc::channel();
            s.spawn(move || {
                let app = App::new();
                app.open();
                ready.send(()).unwrap();
                let _ = done.recv();
                unsafe { CloseClipboard() }.unwrap();
            });
            opened.recv().unwrap();
            on_timer(hwnd, READ_TIMER);
            release.send(()).unwrap();
        });
        assert_eq!(UI.with(|u| u.borrow().read_tries), 1);
        app.copy(&text("second ✓"), Ordinary);
        on_timer(hwnd, READ_TIMER);
        assert!(UNREAD.get().is_some());
        assert_eq!(UI.with(|u| u.borrow().read_tries), 0);
        assert_eq!(after_a_moment(&mut h), [copy("second ✓")]);
        app.copy(&text("one"), Ordinary);
        assert_eq!(after_a_moment(&mut h), [copy("one")], "the host knows that sync is on");

        // Formatted text (§5.1), with a host that knows it.
        let look = |s: &str| ClipboardData { html: Some(format!("<b>{s}</b>")), rtf: Some(b"{\\rtf1 \\b x}".to_vec()), ..text(s) };
        app.copy(&look("plain here"), Ordinary);
        assert_eq!(after_a_moment(&mut h), [copy("plain here")]);
        disable();
        h = connect(true, FORMATS | CLIP_CAPS_FORMATTED);
        assert_eq!(after_a_moment(&mut h), [ClientMsg::ClipboardTakes { formats: 0x33 }]);
        app.copy(&look("rich"), Ordinary);
        assert_eq!(after_a_moment(&mut h), [ClientMsg::Clipboard(look("rich"))]);
        incoming(look("theirs"), Ordinary);
        wait(&app, "formatted text", (Some(text("theirs")), false));
        assert_eq!(app.look(), look("theirs"));
        assert_eq!(after_a_moment(&mut h), []);
        disable();
        h = connect(true, FORMATS);

        // Off, while a copy still waits and a secret of the host's is on the clipboard.
        incoming(text("secret"), Concealed);
        wait(&app, "secret", (Some(text("secret")), true));
        set_active(hwnd, false);
        assert_eq!(app.paste(), (None, false));
        assert_eq!(after_a_moment(&mut h), [switch(false)]);
        app.copy(&text("two"), Ordinary);
        incoming(text("too late"), Ordinary);
        assert_eq!(after_a_moment(&mut h), []);
        assert_eq!(app.paste().0, Some(text("two")));
        set_active(hwnd, true);
        assert!(!needs_reconnect());
        assert_eq!(after_a_moment(&mut h), [switch(true)], "only new copies");
        app.copy(&text("one"), Ordinary);
        assert_eq!(after_a_moment(&mut h), [copy("one")], "the same as before the off");
        app.copy(&text("waits"), Ordinary);
        pump(20);
        set_active(hwnd, false);
        set_active(hwnd, true);
        assert_eq!(after_a_moment(&mut h), [switch(false), switch(true)]);

        // Ordinary content stays, and so does a secret that something else replaced.
        incoming(text("from the host"), Ordinary);
        wait(&app, "text", (Some(text("from the host")), false));
        disable();
        pump(100);
        assert_eq!(app.paste().0, Some(text("from the host")));

        // The connection ends, and the choice changes before the next one is negotiated.
        let mut h = connect(true, FORMATS);
        incoming(text("secret"), Concealed);
        wait(&app, "secret", (Some(text("secret")), true));
        disable();
        wait(&app, "the connection is over", (None, false));
        assert_eq!(after_a_moment(&mut h), []);
        set_active(hwnd, false);
        let mut h = connect(true, FORMATS);
        assert_eq!(after_a_moment(&mut h), [switch(false)]);
        disable();
        let mut h = connect(false, FORMATS);
        assert_eq!(after_a_moment(&mut h), []);
        disable();

        // An older host isn't told, and has no clipboard at all if sync was off in the hello.
        let mut h = connect(true, FORMATS & !CLIP_CAPS_SWITCH);
        set_active(hwnd, true);
        assert!(!needs_reconnect());
        set_active(hwnd, false);
        assert_eq!(after_a_moment(&mut h), []);
        disable();
        assert!(!needs_reconnect());
        set_active(hwnd, true);
        assert!(needs_reconnect());

        // A secret of this PC's that is replaced here goes there too, also by something that isn't sent.
        let clear = || ClientMsg::ClipboardWithPrivacy(ClipboardData::default(), Clear);
        let secret = |s: &str| ClientMsg::ClipboardWithPrivacy(text(s), Concealed);
        set_sync_secrets(true);
        let (tx, mut h) = Host::link();
        for_hello(true);
        enable(tx, FORMATS, 100);
        let large = text(&"x".repeat(150));
        let replace: [(&str, &dyn Fn()); 3] = [
            ("another one, and they are no longer sent", &|| {
                set_sync_secrets(false);
                app.copy(&text("other"), Concealed);
            }),
            ("too large", &|| app.copy(&large, Ordinary)),
            ("files", &|| app.copy_files(&[r"C:\Windows\notepad.exe".into()])),
        ];
        for (what, replace) in replace {
            for _ in 0..2 {
                app.copy(&text("hunter2"), Concealed);
                assert_eq!(after_a_moment(&mut h), [secret("hunter2")], "{what}: also the same one again");
                app.copy(&text("hunter2"), Concealed);
                assert_eq!(after_a_moment(&mut h), [], "{what}: still there");
                replace();
                assert_eq!(after_a_moment(&mut h), [clear()], "{what}");
                set_sync_secrets(true);
            }
            app.copy(&text("ordinary"), Ordinary);
            assert_eq!(after_a_moment(&mut h), [copy("ordinary")]);
            replace();
            assert_eq!(after_a_moment(&mut h), [], "{what}: ordinary content stays there");
            set_sync_secrets(true);
        }
        // Sync goes off: a host that isn't told gets the clear.
        for (formats, want) in [(FORMATS, switch(false)), (FORMATS & !CLIP_CAPS_SWITCH, clear())] {
            let mut h = connect(true, formats);
            app.copy(&text("hunter2"), Concealed);
            assert_eq!(after_a_moment(&mut h), [secret("hunter2")]);
            set_active(hwnd, false);
            assert_eq!(after_a_moment(&mut h), [want]);
            app.copy(&text("mine"), Ordinary);
            assert_eq!(after_a_moment(&mut h), []);
            disable();
            set_active(hwnd, true);
        }

        // This PC locks: nothing that is copied on it goes there, only the clear of a secret.
        let mut h = connect(true, FORMATS);
        app.copy(&text("hunter2"), Concealed);
        assert_eq!(after_a_moment(&mut h), [secret("hunter2")]);
        pc.set(Lock::Locked);
        app.copy(&text("while locked"), Ordinary);
        assert_eq!(after_a_moment(&mut h), [clear()]);
        app.copy(&text("the last"), Ordinary);
        assert_eq!(after_a_moment(&mut h), []);
        incoming(text("from the host"), Ordinary);
        wait(&app, "a locked PC still takes it", (Some(text("from the host")), false));
        app.copy(&text("the last"), Ordinary);
        pump(30);
        pc.set(Lock::Open); // before Glide reads it
        assert_eq!(after_a_moment(&mut h), []);
        app.copy(&text("the last"), Ordinary);
        assert_eq!(after_a_moment(&mut h), [copy("the last")]);
        // It locks once it was read, and doesn't say for a moment.
        let no_answer = Lock::Unknown("a test doesn't say");
        for (what, answers, want) in [
            ("on its way", [Lock::Open, Lock::Open, Lock::Locked], vec![]),
            ("on its way", [no_answer, no_answer, Lock::Open], vec![copy("on its way")]),
            ("never", [no_answer; 3], vec![]),
        ] {
            pc.next(&answers);
            app.copy(&text(what), Ordinary);
            assert_eq!(after_a_moment(&mut h), want, "{answers:?}");
        }
        pc.set(Lock::Open);
        disable();
        set_sync_secrets(false);

        // Glide quits.
        let _h = connect(true, FORMATS);
        incoming(text("secret"), Concealed);
        wait(&app, "secret", (Some(text("secret")), true));
        shutdown(hwnd);
        assert_eq!(app.paste(), (None, false));
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
}

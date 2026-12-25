//! The host's side of clipboard sync (docs/PROTOCOL.md §5), and that of the viewer on Linux, without
//! anything platform-specific: what
//! is sent and applied, echo suppression and the privacy rules. The platform reads and writes the
//! clipboard, and names each state of it with a marker that changes when the content does.

use super::log;
use crate::clipboard::{content_hash, data_hash, png_refusal, take_formatted, EchoGuard, LocalClip};
use crate::lock::{Ask, Lock, Question, Sent, Watch};
use crate::net::Sender;
use crate::protocol::{
    ClipboardData, ClipboardPrivacy, HostMsg, CLIPBOARD_MAX_BYTES, CLIP_CAPS_FORMATTED, CLIP_CAPS_PNG, CLIP_CAPS_PRIVACY, CLIP_CAPS_SWITCH, CLIP_CAPS_TEXT, CLIP_FORMAT_PNG,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// host.json `"clipboard": {"enabled": true, "syncConcealed": false}`, as on the Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipOptions {
    pub enabled: bool,
    /// Also send what a password manager marked as a secret, marked as one.
    pub sync_concealed: bool,
}

impl Default for ClipOptions {
    fn default() -> ClipOptions {
        ClipOptions { enabled: true, sync_concealed: false }
    }
}

impl ClipOptions {
    pub fn from_config(c: &super::trust::HostConfig) -> ClipOptions {
        let get = |k: &str| c.extra.get("clipboard").and_then(|v| v.get(k)).and_then(|v| v.as_bool());
        let d = ClipOptions::default();
        ClipOptions { enabled: get("enabled").unwrap_or(d.enabled), sync_concealed: get("syncConcealed").unwrap_or(d.sync_concealed) }
    }
}

/// What the platform puts on the clipboard.
#[derive(Debug, Clone, PartialEq)]
pub enum Apply {
    Set {
        /// LF line endings.
        text: Option<String>,
        png: Option<Vec<u8>>,
        /// The text formatted (§5.1), cleaned: an HTML fragment and an RTF document.
        html: Option<String>,
        rtf: Option<Vec<u8>>,
        /// To be marked as a secret, so that clipboard histories skip it.
        concealed: bool,
    },
    Clear,
}

/// What the viewer chose with `ClipboardSwitch` (§5), set by the receive thread. Every change gets a
/// number, odd while sync is on: what was read from the clipboard before a change never goes out
/// after it, however soon the viewer turns sync on again.
pub struct ClipSwitch(AtomicU32);

impl ClipSwitch {
    pub fn new(on: bool) -> Arc<ClipSwitch> {
        Arc::new(ClipSwitch(AtomicU32::new(on.into())))
    }

    /// Called by the receive thread only. False = it was so already. After an off, `ClipSync` sends
    /// nothing more; the platform's `ClipboardTask::switched` does the rest.
    pub fn set(&self, on: bool) -> bool {
        let new = is_on(self.now()) != on;
        if new {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        new
    }

    fn now(&self) -> u32 {
        self.0.load(Ordering::SeqCst)
    }
}

/// The viewer said what it takes (`ClipboardTakes`). Formatted text only goes to one that did; text and
/// pictures always do.
pub fn viewer_takes(takes: &AtomicU32, formats: u32) {
    takes.store(CLIP_CAPS_TEXT | CLIP_CAPS_PNG | formats & CLIP_CAPS_FORMATTED, Ordering::SeqCst);
}

fn is_on(change: u32) -> bool {
    change % 2 == 1
}

/// How many clipboards hold a secret that a running session put there.
static SECRETS: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// One of them, at this marker.
struct Secret(u64);

impl Secret {
    fn new(marker: u64) -> Secret {
        *SECRETS.0.lock().unwrap() += 1;
        Secret(marker)
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        *SECRETS.0.lock().unwrap() -= 1;
        SECRETS.1.notify_all();
    }
}

/// Before Glide quits: waits, at most `limit`, until the sessions that end have taken their secrets
/// off the clipboard.
pub fn secrets_gone(limit: Duration) {
    let _ = SECRETS.1.wait_timeout_while(SECRETS.0.lock().unwrap(), limit, |n| *n > 0);
}

/// Who tells the other computer about files copied here (§6.7, §6.8). Called on the clipboard's thread.
pub trait CopiedFiles: Send + Sync {
    /// The other computer can paste them.
    fn announces(&self) -> bool;
    fn announce(&self, paths: Vec<PathBuf>);
    /// They are no longer on the clipboard.
    fn withdraw(&self);
    /// Clipboard sync has begun, and said so.
    fn begin(&self) {}
    /// Everything that was copied until now was reported.
    fn look(&self) {}
}

/// Clipboard sync of one session.
pub struct ClipSync {
    tx: Sender,
    /// None = the viewer or this platform doesn't have it: sync stays on.
    switch: Option<Arc<ClipSwitch>>,
    /// The change of `switch` that this follows.
    follows: u32,
    /// The clipboard holds this secret of the viewer's.
    secret: Option<Secret>,
    guard: EchoGuard,
    seq: u32,
    /// Negotiated: concealed items and clears.
    privacy: bool,
    sync_concealed: bool,
    /// The session allows content toward the viewer.
    to_viewer: bool,
    /// See `on_wayland`.
    wayland: bool,
    /// The viewer may still hold a secret this session sent, copied at this marker.
    sent_secret: Option<u64>,
    /// Of what `incoming` returned, for `applied`.
    incoming: Option<Incoming>,
    on_transfer: Option<OnTransfer>,
    /// This is the viewer's side.
    viewer: bool,
    /// What the other side takes, as CLIP_CAPS_* and bytes. The viewer's answer about formatted text comes on
    /// the receive thread (`takes`).
    takes: Arc<AtomicU32>,
    max: usize,
    /// The user turned sync off meanwhile (`set_sharing`).
    off: bool,
    /// The session's files, with either direction of pasting (§6.7, §6.8) negotiated or not.
    files: Option<Arc<dyn CopiedFiles>>,
    /// The viewer was told about files that are still on the clipboard.
    announced: bool,
    /// Whether this computer is locked: then nothing that is copied here goes out, now or later.
    lock: Arc<Question>,
    /// It was when the change was reported that `may_look` is asked about next.
    noticed_locked: bool,
    /// The log says that copies stay here; until one is sent again.
    said_locked: bool,
}

struct Incoming {
    hash: u64,
    formatted: bool,
    image: bool,
    bytes: usize,
    concealed: bool,
}

/// Told about content that was sent or applied, for the audit of managed sessions
/// (`AuditQueue::clipboard`): toward this computer, an image (else text), bytes.
pub type OnTransfer = Box<dyn Fn(bool, bool, usize) + Send>;

impl ClipSync {
    /// `privacy`: the viewer has CAP_CLIPBOARD_PRIVACY. `lock`: whether this computer is locked.
    pub fn new(tx: Sender, lock: Ask, privacy: bool, sync_concealed: bool, to_viewer: bool) -> ClipSync {
        ClipSync { tx, switch: None, follows: 1, secret: None, guard: EchoGuard::default(), seq: 0, privacy, sync_concealed, to_viewer, wayland: false, sent_secret: None, incoming: None, on_transfer: None, viewer: false, takes: Arc::new((CLIP_CAPS_TEXT | CLIP_CAPS_PNG).into()), max: CLIPBOARD_MAX_BYTES, off: false, files: None, announced: false, lock: Arc::new(Question::new(lock)), noticed_locked: false, said_locked: false }
    }

    /// The viewer's side, once the host has sent its ClipboardCaps.
    pub fn of_viewer(tx: Sender, lock: Ask, formats: u32, max_bytes: u32, sync_concealed: bool) -> ClipSync {
        ClipSync { viewer: true, takes: Arc::new(formats.into()), max: (max_bytes as usize).min(CLIPBOARD_MAX_BYTES), ..ClipSync::new(tx, lock, formats & CLIP_CAPS_PRIVACY != 0, sync_concealed, true) }
    }

    /// What the other side takes, as CLIP_CAPS_*: a platform reads only these. The receive thread keeps it, to
    /// put in what the viewer says (`viewer_takes`).
    pub fn takes(&self) -> Arc<AtomicU32> {
        self.takes.clone()
    }

    /// The setting changed during the session. Nothing new goes either way while it is off, and what is
    /// copied meanwhile isn't sent later. Clears still do: a secret that was shared before must not
    /// stay on one side when the other loses it, by something else copied there too.
    pub fn set_sharing(&mut self, on: bool, concealed: bool) {
        (self.off, self.sync_concealed) = (!on, concealed);
    }

    /// Whether anything that is copied here is sent, and secrets too.
    pub fn sends(&self) -> (bool, bool) {
        let any = self.on() && !self.off && self.to_viewer;
        (any, any && self.sync_concealed && self.privacy)
    }

    pub fn on_transfer(&mut self, f: OnTransfer) {
        self.on_transfer = Some(f);
    }

    /// The viewer can turn sync off and on, and `s` says how it starts.
    pub fn with_switch(&mut self, s: Arc<ClipSwitch>) {
        self.follows = s.now();
        self.switch = Some(s);
    }

    /// Sync is on, and nothing changed about that since `switched`.
    fn on(&self) -> bool {
        is_on(self.follows) && self.switch.as_ref().is_none_or(|s| s.now() == self.follows)
    }

    /// The viewer turned sync off or on. `marker`: the clipboard as it is now; what was copied
    /// meanwhile isn't sent. True = empty the clipboard if it is still at `marker`, and call `cleared`.
    pub fn switched(&mut self, marker: u64) -> bool {
        let Some(now) = self.switch.as_ref().map(|s| s.now()).filter(|n| *n != self.follows) else { return false };
        // Also when it is on again already.
        let was_on = is_on(self.follows) || now.wrapping_sub(self.follows) > 1;
        self.follows = now;
        self.guard.baseline(marker);
        self.guard.forget();
        self.announced = false;
        // The viewer removed it, unless it was still on its way while sync was off for a moment.
        if is_on(now) && self.sent_secret.is_some_and(|m| m != marker) {
            self.clear();
        }
        was_on && self.ended(marker)
    }

    /// The session is over: whether to empty the clipboard, which is at `marker`. Nobody is left to
    /// clear a secret there (§5, "Secrets don't outlive the sync").
    pub fn ended(&mut self, marker: u64) -> bool {
        let still = self.secret.as_ref().is_some_and(|s| s.0 == marker);
        if !still {
            self.secret = None;
        }
        still
    }

    /// The clipboard was emptied as `switched` or `ended` asked, and is at `marker` (None = it couldn't be).
    pub fn cleared(&mut self, marker: Option<u64>) {
        self.secret = None;
        if let Some(m) = marker {
            log("clipboard: a secret from the viewer was removed, because its sync ended");
            self.guard.baseline(m);
        }
    }

    pub fn with_files(&mut self, files: Arc<dyn CopiedFiles>) {
        self.files = Some(files);
    }

    /// The files, if those copied here are announced.
    fn announces(&self) -> Option<&Arc<dyn CopiedFiles>> {
        self.files.as_ref().filter(|f| self.to_viewer && !self.off && f.announces())
    }

    fn transferred(&self, to_host: bool, image: bool, bytes: usize) {
        if let Some(f) = &self.on_transfer {
            f(to_host, image, bytes);
        }
    }

    /// On Wayland the clipboard also empties when the app closes that the content was copied in, and
    /// a clipboard history may put the content back (Omarchy's does). So the viewer keeps ordinary
    /// content then and only loses secrets (PROTOCOL.md §5), and what comes back isn't a new copy.
    pub fn on_wayland(&mut self) {
        self.wayland = true;
    }

    /// Tells the viewer that this host takes part. `marker`: the clipboard as it is now, which
    /// isn't sent.
    pub fn start(&mut self, marker: u64) {
        self.guard.baseline(marker);
        if self.viewer {
            return;
        }
        let formats = CLIP_CAPS_TEXT | CLIP_CAPS_PNG | CLIP_CAPS_FORMATTED | if self.privacy { CLIP_CAPS_PRIVACY } else { 0 } | if self.switch.is_some() { CLIP_CAPS_SWITCH } else { 0 };
        let _ = self.tx.send_plaintext(&HostMsg::ClipboardCaps { formats, max_bytes: CLIPBOARD_MAX_BYTES as u32 }.encode());
        if let Some(f) = &self.files {
            f.begin();
        }
    }

    /// A change was reported that will be looked at in a moment (`may_look`). Once for every report:
    /// the last one counts.
    pub fn noticed(&mut self) {
        self.noticed_locked = self.on() && self.to_viewer && self.lock.now() == Lock::Locked;
    }

    /// The clipboard may have changed, and is at `marker`: asked before anything on it is looked at.
    /// False = this computer is locked. What is there stays here for good, but the other side loses a
    /// secret or files that it replaced. Can take a moment.
    pub fn may_look(&mut self, marker: u64) -> bool {
        let noticed = std::mem::take(&mut self.noticed_locked);
        if !self.on() || !self.to_viewer || !self.guard.is_news(marker) {
            return true; // nothing goes out anyway
        }
        if !noticed && !self.lock.locked() {
            self.said_locked = false;
            return true;
        }
        self.guard.baseline(marker);
        self.stays_here();
        false
    }

    /// Every change until now was looked at.
    pub fn up_to_date(&self) {
        if let Some(f) = &self.files {
            f.look();
        }
    }

    /// Before something that can hold this thread up: until it is done, no change is noticed. None =
    /// nothing goes out anyway.
    pub fn watch(&self) -> Option<Watch> {
        (self.on() && self.to_viewer).then(|| self.lock.watch())
    }

    /// The computer was locked meanwhile (`Watch::was_locked`), and the clipboard is at `marker` now. True =
    /// something was copied in that time, perhaps while it was locked: it stays here for good.
    pub fn locked_meanwhile(&mut self, marker: u64) -> bool {
        let copied = self.on() && self.to_viewer && self.guard.is_news(marker);
        if copied {
            self.guard.baseline(marker);
            self.stays_here();
        }
        copied
    }

    /// What was copied isn't sent, because this computer is locked.
    fn stays_here(&mut self) {
        if !std::mem::replace(&mut self.said_locked, true) {
            log("clipboard: this computer is locked, so what is copied on it isn't sent");
        }
        self.withdraw();
        self.unsent();
    }

    /// The clipboard changed, to copied files, marked as a secret or not. True = read their paths
    /// and call `files`. False also where `changed` should be asked instead: this viewer can't paste
    /// them.
    pub fn changed_to_files(&mut self, marker: u64, concealed: bool) -> bool {
        if !self.on() {
            self.guard.baseline(marker);
            return false;
        }
        if self.announces().is_none() || !self.guard.changed(marker) {
            return false;
        }
        if concealed && !self.sync_concealed {
            log("clipboard: files marked as a secret, not announced");
            self.withdraw();
            self.unsent();
            return false;
        }
        true
    }

    /// The clipboard holds these files (none = they couldn't be read) at `marker`.
    pub fn files(&mut self, paths: Vec<PathBuf>, marker: u64) {
        self.guard.baseline(marker);
        if !self.on() {
            return;
        }
        // Before they are announced: a viewer may put them where the secret was.
        self.unsent();
        if self.announces().is_none() || paths.is_empty() {
            return self.withdraw();
        }
        if self.lock.locked() {
            return self.stays_here();
        }
        let Some(f) = self.announces() else { return };
        f.announce(paths);
        self.announced = true;
        // The viewer's clipboard has them now: the content before them would be a new copy.
        self.guard.forget();
    }

    /// The clipboard holds Glide's own promise of files copied on the viewer (§6.8) at `marker`, or
    /// was just emptied of it: nothing to send, but a copy made here before is gone.
    pub fn promised(&mut self, marker: u64) {
        self.guard.baseline(marker);
        self.guard.forget();
        self.sent_secret = None;
        self.withdraw();
    }

    fn withdraw(&mut self) {
        if std::mem::take(&mut self.announced) {
            if let Some(f) = &self.files {
                f.withdraw();
            }
        }
    }

    /// The clipboard changed, to content marked as a secret or not. True = read it and call
    /// `local`, or `unsent` if there is nothing to send; a secret that isn't sent is never read.
    pub fn changed(&mut self, marker: u64, concealed: bool) -> bool {
        if !self.on() {
            self.guard.baseline(marker);
            return false;
        }
        if !self.guard.changed(marker) || !self.to_viewer {
            return false;
        }
        self.not_files(concealed)
    }

    /// After `changed_to_files` said yes, but what is there turned out to be something else: goes on
    /// like `changed`.
    pub fn not_files(&mut self, concealed: bool) -> bool {
        self.withdraw();
        if self.off {
            self.unsent();
            return false;
        }
        if concealed && !(self.sync_concealed && self.privacy) {
            log("clipboard: content marked as a secret, not sent");
            self.unsent();
            return false;
        }
        true
    }

    /// The clipboard changed to something that the other side doesn't get. It must not keep a secret
    /// that this has replaced.
    pub fn unsent(&mut self) {
        if self.sent_secret.is_some() {
            self.clear();
        }
    }

    fn clear(&mut self) {
        let secret = self.sent_secret.take();
        if self.privacy {
            // The same content copied again is a new copy.
            self.guard.forget();
            // Also while this computer is locked: it says nothing but that.
            if !self.send(ClipboardData { seq: self.seq + 1, ..Default::default() }, ClipboardPrivacy::Clear) {
                self.sent_secret = secret; // see `switched`
            }
        }
    }

    /// What the clipboard holds at `marker`.
    pub fn local(&mut self, clip: LocalClip, concealed: bool, marker: u64) {
        if self.off || concealed && !self.sync_concealed {
            return self.unsent(); // turned off while it was read
        }
        // A secret is never sent formatted (§5.1).
        let clip = if concealed { clip.plain() } else { clip };
        let formats = self.takes.load(Ordering::SeqCst);
        if formats & if matches!(clip, LocalClip::Text(_) | LocalClip::Formatted(_)) { CLIP_CAPS_TEXT } else { CLIP_CAPS_PNG } == 0 {
            return self.unsent();
        }
        let h = if concealed { !clip.hash() } else { clip.hash() };
        if !self.on() || !self.guard.should_send(h, clip.look(), marker) {
            return;
        }
        match clip.into_data(self.seq + 1, self.max, formats) {
            Ok(d) => {
                let (image, bytes) = (d.text.is_none(), d.payload_len());
                let m = self.message(d, if concealed { ClipboardPrivacy::Concealed } else { ClipboardPrivacy::Ordinary });
                match self.lock.send(&self.tx, &m, || self.on()) {
                    Ok(Sent::Yes) => {
                        self.sent_secret = concealed.then_some(marker);
                        self.transferred(false, image, bytes);
                    }
                    Ok(Sent::Locked) => {
                        self.guard.forget(); // the same content copied again is a new copy
                        self.stays_here();
                    }
                    Ok(Sent::Stopped) | Err(_) => {}
                }
            }
            Err(e) => {
                log(&format!("clipboard: {e}"));
                self.unsent();
            }
        }
    }

    /// The clipboard is empty.
    pub fn emptied(&mut self, marker: u64) {
        if !self.on() {
            return self.guard.baseline(marker);
        }
        if !self.guard.changed(marker) || !self.to_viewer {
            return;
        }
        self.withdraw();
        if self.sent_secret.is_some() || !self.wayland {
            self.clear();
        }
    }

    /// False = the viewer turned sync off before its turn came, or the connection is gone.
    fn send(&mut self, d: ClipboardData, privacy: ClipboardPrivacy) -> bool {
        let m = self.message(d, privacy);
        self.tx.send_bulk_plaintext_if(&m, || self.on()).unwrap_or(false)
    }

    /// To be sent behind input and video: an image can be 16 MiB.
    fn message(&mut self, d: ClipboardData, privacy: ClipboardPrivacy) -> Vec<u8> {
        self.seq += 1;
        HostMsg::ClipboardWithPrivacy(d, privacy).encode()
    }

    /// Content from the viewer: what to put on the clipboard, which is at `marker`. After doing so
    /// the platform calls `applied`. A managed session that doesn't allow content toward this
    /// computer never gets here: `stream::dispatch_permitted` drops the message.
    pub fn incoming(&mut self, d: ClipboardData, privacy: ClipboardPrivacy, marker: u64) -> Option<Apply> {
        if !self.on() || privacy != ClipboardPrivacy::Ordinary && !self.privacy {
            return None; // off, or not agreed on
        }
        if privacy == ClipboardPrivacy::Clear {
            // Only what this session put there.
            self.incoming = None;
            return self.guard.owns(marker).then_some(Apply::Clear);
        }
        if self.off {
            // A secret that the other side has replaced goes here too; what replaced it doesn't come.
            self.incoming = None;
            return (self.secret.is_some() && self.guard.owns(marker)).then_some(Apply::Clear);
        }
        let mut d = d;
        if d.payload_len() > CLIPBOARD_MAX_BYTES {
            log(&format!("clipboard: ignoring {} bytes, more than allowed", d.payload_len()));
            return None;
        }
        if let Some(why) = d.png.as_deref().and_then(png_refusal) {
            log(&format!("clipboard: {why}, ignored"));
            d.png = None;
        }
        take_formatted(&mut d, privacy);
        let concealed = privacy == ClipboardPrivacy::Concealed;
        // None = nothing (usable) in it.
        let hash = data_hash(&d)?;
        let hash = if concealed { !hash } else { hash };
        if !self.guard.should_apply(Some(hash), d.is_formatted(), marker) {
            return None;
        }
        self.incoming = Some(Incoming { hash, formatted: d.is_formatted(), image: d.text.is_none(), bytes: d.payload_len(), concealed });
        Some(Apply::Set { text: d.text, png: d.png, html: d.html, rtf: d.rtf, concealed })
    }

    /// The clipboard now holds what `incoming` returned, at `marker`.
    pub fn applied(&mut self, marker: u64) {
        self.sent_secret = None;
        self.withdraw();
        self.secret = None;
        let formatted = self.incoming.as_ref().is_some_and(|i| i.formatted);
        let hash = match self.incoming.take() {
            Some(i) => {
                self.secret = i.concealed.then(|| Secret::new(marker));
                self.transferred(true, i.image, i.bytes);
                Some(i.hash)
            }
            // A clear. What a clipboard history puts back must not return to the viewer.
            None if self.wayland => None,
            None => Some(content_hash(CLIP_FORMAT_PNG, &[])),
        };
        self.guard.did_apply(hash, formatted, marker);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crypto::{Opener, Sealer};
    use crate::host::trust::HostConfig;
    use crate::lock::tests::Says;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Wire(Arc<Mutex<Vec<u8>>>);

    impl Write for Wire {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    pub(crate) struct Peer {
        wire: Wire,
        opener: Opener,
    }

    impl Peer {
        /// A started sync with the clipboard at marker 1, and what its viewer gets.
        fn sync(privacy: bool, secrets: bool, to_viewer: bool) -> (ClipSync, Peer) {
            let (mut c, mut p) = Peer::new(privacy, secrets, to_viewer);
            c.start(1);
            let formats = if privacy { 0x37 } else { 0x33 };
            assert!(matches!(&p.got()[..], [HostMsg::ClipboardCaps { formats: f, .. }] if *f == formats));
            (c, p)
        }

        pub(crate) fn new(privacy: bool, secrets: bool, to_viewer: bool) -> (ClipSync, Peer) {
            Peer::on(&Says::default(), privacy, secrets, to_viewer)
        }

        /// `new`, on a computer that can be locked.
        pub(crate) fn on(computer: &Says, privacy: bool, secrets: bool, to_viewer: bool) -> (ClipSync, Peer) {
            let (tx, p) = Peer::link();
            (ClipSync::new(tx, computer.ask(), privacy, secrets, to_viewer), p)
        }

        /// A connection, and its other side.
        pub(crate) fn link() -> (Sender, Peer) {
            let wire = Wire::default();
            let key = crate::identity::Identity::generate().public();
            (Sender::with_writer(Box::new(wire.clone()), None, Sealer::new(&key)), Peer { wire, opener: Opener::new(&key) })
        }

        /// The connection takes nothing until this is dropped: a write that has begun waits.
        #[cfg(windows)]
        pub(crate) fn stall(&self) -> impl Drop + '_ {
            self.wire.0.lock().unwrap()
        }

        pub(crate) fn got(&mut self) -> Vec<HostMsg> {
            self.records().into_iter().map(|r| HostMsg::decode(r).unwrap()).collect()
        }

        /// What has arrived completely. A large record is written in pieces: the start of one stays for the next look.
        pub(crate) fn records(&mut self) -> Vec<Vec<u8>> {
            let mut wire = self.wire.0.lock().unwrap();
            let mut v = vec![];
            while let Some(len) = wire.first_chunk::<4>() {
                let end = 4 + u32::from_le_bytes(*len) as usize;
                if wire.len() < end {
                    break;
                }
                let record: Vec<u8> = wire.drain(..end).collect();
                v.push(self.opener.read_record(&mut &record[..], &mut Vec::new()).unwrap());
            }
            v
        }
    }

    struct NoDesk;

    impl crate::host::files::FileDesk for NoDesk {
        fn download_dir(&self, _: Option<&str>) -> PathBuf {
            std::env::temp_dir()
        }
        fn copied(&self) -> Result<crate::host::files::OnClipboard, String> {
            Ok(Default::default())
        }
        fn locked(&self) -> bool {
            false
        }
    }

    /// Lets the viewer of `c`, not started yet, paste copied files.
    pub(crate) fn with_files(c: &mut ClipSync) -> crate::host::files::Ending {
        use crate::host::files::*;
        let caps = crate::protocol::CAP_CLIPBOARD | crate::protocol::CAP_FILES | crate::protocol::CAP_FILE_CLIP;
        let info = SessionInfo { id: 1, viewer: "test".into(), caps, perms: None, audit: None, who: crate::files::kept::Who { key: [1; 32], user: None }, files_only: false };
        let f = SessionFiles::start(Arc::new(NoDesk), &FileOptions::default(), ClipOptions::default(), &c.tx, info, Default::default(), Arc::new(crate::host::person::Nobody)).unwrap();
        c.with_files(f.clone());
        Ending { files: Some(f), lost: Box::new(|| false) }
    }

    fn text(s: &str) -> LocalClip {
        LocalClip::Text(s.into())
    }
    fn data(s: &str) -> ClipboardData {
        ClipboardData { seq: 1, text: Some(s.into()), ..Default::default() }
    }
    fn set(s: &str, concealed: bool) -> Option<Apply> {
        Some(Apply::Set { text: Some(s.into()), png: None, html: None, rtf: None, concealed })
    }

    #[test]
    fn half_a_record_waits_for_the_rest() {
        let (tx, mut p) = Peer::link();
        for pt in [&b"first"[..], &[7; 100_000], b"last"] {
            tx.send_plaintext(pt).unwrap();
        }
        let all = std::mem::take(&mut *p.wire.0.lock().unwrap());
        let mut got = vec![];
        for piece in all.chunks(30_001) {
            p.wire.0.lock().unwrap().extend_from_slice(piece);
            got.extend(p.records());
        }
        assert!(got == [b"first".to_vec(), vec![7; 100_000], b"last".to_vec()]);
    }

    #[test]
    fn sends_new_copies_once_and_never_the_first_content() {
        let (mut c, mut p) = Peer::sync(true, false, true);
        assert!(!c.changed(1, false), "what was there when the session started stays here");
        assert!(c.changed(2, false));
        c.local(text("hi"), false, 2);
        assert_eq!(p.got(), [HostMsg::Clipboard(data("hi"))]);
        // A clipboard history writes the same content again.
        assert!(c.changed(3, false));
        c.local(text("hi"), false, 3);
        assert_eq!(p.got(), []);
    }

    #[test]
    fn received_content_is_not_sent_back() {
        let (mut c, mut p) = Peer::sync(true, false, true);
        assert_eq!(c.incoming(data("from the Mac"), ClipboardPrivacy::Ordinary, 1), set("from the Mac", false));
        c.applied(100);
        assert!(!c.changed(100, false));
        assert!(c.changed(2, false), "copied by a clipboard history");
        c.local(text("from the Mac"), false, 2);
        assert_eq!(p.got(), []);
    }

    #[test]
    fn secrets_stay_unless_both_sides_agree() {
        for (privacy, secrets) in [(true, false), (false, true), (false, false)] {
            let (mut c, mut p) = Peer::sync(privacy, secrets, true);
            c.on_wayland();
            assert!(!c.changed(2, true));
            c.emptied(3);
            assert_eq!(p.got(), []);
        }
        let (mut c, mut p) = Peer::sync(true, true, true);
        c.on_wayland();
        assert!(c.changed(2, true));
        c.local(text("hunter2"), true, 2);
        assert_eq!(p.got(), [HostMsg::ClipboardWithPrivacy(data("hunter2"), ClipboardPrivacy::Concealed)]);
        // The password manager empties the clipboard: the viewer's copy goes too, once.
        c.emptied(3);
        c.emptied(4);
        assert_eq!(p.got(), [HostMsg::ClipboardWithPrivacy(ClipboardData { seq: 2, ..Default::default() }, ClipboardPrivacy::Clear)]);
    }

    #[test]
    fn the_promise_of_the_viewers_files_is_not_a_copy_made_here() {
        use crate::protocol::FileMsg;
        let (mut c, mut p) = Peer::new(true, false, true);
        let _files = with_files(&mut c);
        c.start(1);
        assert!(c.changed(2, false));
        c.local(text("hi"), false, 2);
        assert!(c.changed_to_files(3, false));
        c.files(vec!["/tmp".into()], 3);
        p.got();
        c.promised(4);
        assert_eq!(p.got(), [HostMsg::File(FileMsg::Clip { clip: 2, items: 0 })], "the files copied here are gone");
        c.promised(5); // taken off again
        assert!(!c.changed(5, false));
        assert_eq!(p.got(), []);
        assert!(c.changed(6, false));
        c.local(text("hi"), false, 6);
        assert_eq!(p.got().len(), 1, "a new copy: the viewer has its files since");
    }

    #[test]
    fn turning_it_off_stops_new_content_but_not_the_clearing_of_secrets() {
        let (mut c, mut p) = Peer::sync(true, true, true);
        c.on_wayland();
        assert!(c.changed(2, true));
        c.local(text("hunter2"), true, 2);
        p.got();
        c.set_sharing(false, true);
        assert_eq!(c.incoming(data("from there"), ClipboardPrivacy::Ordinary, 2), None);
        assert_eq!(p.got(), []);
        c.emptied(4);
        assert_eq!(p.got(), [HostMsg::ClipboardWithPrivacy(ClipboardData { seq: 2, ..Default::default() }, ClipboardPrivacy::Clear)]);
        c.set_sharing(true, false);
        assert!(!c.changed(4, false), "what was copied meanwhile isn't sent later");
        assert!(!c.changed(5, true), "secrets are off now");
        assert!(c.changed(6, false));
        c.local(text("again"), false, 6);
        assert_eq!(p.got().len(), 1);
        // The other side's secret goes here too when it is cleared there.
        assert!(c.incoming(data("theirs"), ClipboardPrivacy::Concealed, 6).is_some());
        c.applied(100);
        c.set_sharing(false, false);
        assert_eq!(c.incoming(ClipboardData::default(), ClipboardPrivacy::Clear, 100), Some(Apply::Clear));
        assert_eq!(c.incoming(data("next"), ClipboardPrivacy::Ordinary, 100), Some(Apply::Clear), "the secret was replaced there");
        c.applied(101);
        assert_eq!(c.incoming(data("next"), ClipboardPrivacy::Ordinary, 101), None);
    }

    #[test]
    fn a_secret_replaced_by_something_that_isnt_sent_goes_there_too() {
        type Replace = fn(&mut ClipSync);
        let cases: [(&str, Replace); 9] = [
            ("sync is off", |c| {
                c.set_sharing(false, true);
                assert!(!c.changed(3, false));
            }),
            ("secrets are off, and it is another one", |c| {
                c.set_sharing(true, false);
                assert!(!c.changed(3, true));
            }),
            ("sync went off while it was read", |c| {
                assert!(c.changed(3, false));
                c.set_sharing(false, true);
                c.local(text("new"), false, 3);
            }),
            ("secrets went off while it was read", |c| {
                assert!(c.changed(3, true));
                c.set_sharing(true, false);
                c.local(text("new"), true, 3);
            }),
            ("too large", |c| {
                assert!(c.changed(3, false));
                c.local(text(&"x".repeat(CLIPBOARD_MAX_BYTES + 1)), false, 3);
            }),
            ("an image that the other side doesn't take", |c| {
                c.takes().store(CLIP_CAPS_TEXT, Ordering::SeqCst);
                assert!(c.changed(3, false));
                c.local(LocalClip::Png(b"png".to_vec()), false, 3);
            }),
            ("nothing in it that can be sent", |c| {
                assert!(c.changed(3, false));
                c.unsent();
            }),
            ("files marked as a secret", |c| {
                c.set_sharing(true, false);
                assert!(!c.changed_to_files(3, true));
            }),
            ("files that can't be read", |c| {
                assert!(c.changed_to_files(3, false));
                c.files(vec![], 3);
            }),
        ];
        let clear = |seq| HostMsg::ClipboardWithPrivacy(ClipboardData { seq, ..Default::default() }, ClipboardPrivacy::Clear);
        for (what, replace) in cases {
            for secret in [true, false] {
                let (mut c, mut p) = Peer::new(true, true, true);
                let _files = with_files(&mut c);
                c.on_wayland();
                c.start(1);
                assert!(c.changed(2, secret));
                c.local(text("hunter2"), secret, 2);
                assert_eq!(p.got().len(), 3, "caps of both, and the content");
                replace(&mut c);
                assert_eq!(p.got(), if secret { vec![clear(2)] } else { vec![] }, "{what}");
                c.emptied(4);
                c.set_sharing(true, true);
                assert_eq!(p.got(), [], "{what}: once");
                if secret {
                    assert!(c.changed(5, true));
                    c.local(text("hunter2"), true, 5);
                    assert_eq!(p.got().len(), 1, "{what}: the same secret again is a new copy");
                }
            }
        }
    }

    #[test]
    fn a_secret_stays_while_it_is_on_the_clipboard() {
        let (mut c, mut p) = Peer::sync(true, true, true);
        assert!(c.changed(2, true));
        c.local(text("hunter2"), true, 2);
        p.got();
        assert!(!c.changed(2, true));
        // Written again, the same.
        assert!(c.changed(3, true));
        c.local(text("hunter2"), true, 3);
        c.set_sharing(false, false);
        assert!(!c.changed(3, true));
        assert_eq!(p.got(), []);
    }

    #[test]
    fn a_secret_goes_before_the_files_that_replace_it_are_announced() {
        use crate::protocol::FileMsg;
        let (mut c, mut p) = Peer::new(true, true, true);
        let _files = with_files(&mut c);
        c.start(1);
        assert!(c.changed(2, true));
        c.local(text("hunter2"), true, 2);
        p.got();
        assert!(c.changed_to_files(3, false));
        c.files(vec!["a".into()], 3);
        assert_eq!(
            p.got(),
            [
                HostMsg::ClipboardWithPrivacy(ClipboardData { seq: 2, ..Default::default() }, ClipboardPrivacy::Clear),
                HostMsg::File(FileMsg::Clip { clip: 1, items: 1 })
            ]
        );
    }

    #[test]
    fn an_emptied_clipboard_clears_the_viewers_copy() {
        for privacy in [true, false] {
            let (mut c, mut p) = Peer::sync(privacy, false, true);
            assert!(c.changed(2, false));
            c.local(text("hi"), false, 2);
            p.got();
            c.emptied(3);
            let clear = HostMsg::ClipboardWithPrivacy(ClipboardData { seq: 2, ..Default::default() }, ClipboardPrivacy::Clear);
            assert_eq!(p.got(), if privacy { vec![clear] } else { vec![] });
        }
    }

    #[test]
    fn closing_an_app_keeps_the_viewers_copy() {
        let (mut c, mut p) = Peer::sync(true, false, true);
        c.on_wayland();
        assert!(c.changed(2, false));
        c.local(text("hi"), false, 2);
        p.got();
        c.emptied(3);
        assert!(c.changed(4, false), "a clipboard history puts it back");
        c.local(text("hi"), false, 4);
        assert_eq!(p.got(), []);
        // The viewer has something else since: it is a new copy.
        assert_eq!(c.incoming(data("other"), ClipboardPrivacy::Ordinary, 4), set("other", false));
        c.applied(100);
        assert!(c.changed(5, false));
        c.local(text("hi"), false, 5);
        assert_eq!(p.got().len(), 1);
    }

    #[test]
    fn what_the_viewer_cleared_does_not_come_back_to_it() {
        let (mut c, mut p) = Peer::sync(true, false, true);
        c.on_wayland();
        c.incoming(data("hi"), ClipboardPrivacy::Ordinary, 1);
        c.applied(100);
        assert_eq!(c.incoming(ClipboardData::default(), ClipboardPrivacy::Clear, 100), Some(Apply::Clear));
        c.applied(100);
        c.emptied(2);
        assert!(c.changed(3, false), "a clipboard history puts it back");
        c.local(text("hi"), false, 3);
        assert_eq!(p.got(), []);
    }

    #[test]
    fn what_was_read_before_an_off_never_goes_out() {
        let sent = Arc::new(Mutex::new(vec![]));
        for on_again in [false, true] {
            let (mut c, mut p) = Peer::new(true, false, true);
            let (switch, log) = (ClipSwitch::new(true), sent.clone());
            c.with_switch(switch.clone());
            c.on_transfer(Box::new(move |_, _, n| log.lock().unwrap().push(n)));
            c.start(1);
            assert!(matches!(p.got()[..], [HostMsg::ClipboardCaps { formats: 0x3F, .. }]));
            assert!(c.changed(2, false));
            assert!(switch.set(false) && !switch.set(false));
            if on_again {
                switch.set(true);
            }
            c.local(text("hi"), false, 2);
            assert_eq!(c.incoming(data("too late"), ClipboardPrivacy::Ordinary, 2), None);
            assert!(!c.switched(2) && !c.switched(2));
            assert!(!c.changed(2, false), "copied before it went on again");
            assert_eq!(p.got(), []);
            assert_eq!(c.changed(3, false), on_again);
        }
        assert!(sent.lock().unwrap().is_empty(), "nothing to record");
    }

    #[test]
    fn a_secret_does_not_outlive_the_sync() {
        let (mut c, _p) = Peer::new(true, false, true);
        let switch = ClipSwitch::new(true);
        c.with_switch(switch.clone());
        c.start(1);
        let secret = |c: &mut ClipSync, m| {
            assert_eq!(c.incoming(data("secret"), ClipboardPrivacy::Concealed, m), set("secret", true));
            c.applied(m + 1);
        };
        secret(&mut c, 1);
        assert!(!c.ended(3), "something was copied here since");
        assert!(!c.ended(2), "then it isn't ours any more");
        secret(&mut c, 3);
        // Off and on again before this side looked.
        switch.set(false);
        switch.set(true);
        assert!(c.switched(4));
        c.cleared(Some(5));
        assert!(!c.ended(5) && !c.changed(5, false));
        secret(&mut c, 5);
        assert!(c.ended(6));
        c.cleared(None);
        // Ordinary content in its place.
        secret(&mut c, 7);
        assert!(c.incoming(data("hi"), ClipboardPrivacy::Ordinary, 8).is_some());
        c.applied(9);
        assert!(!c.ended(9));
        // The viewer cleared it itself.
        secret(&mut c, 9);
        assert_eq!(c.incoming(ClipboardData::default(), ClipboardPrivacy::Clear, 10), Some(Apply::Clear));
        c.applied(11);
        assert!(!c.ended(11));
    }

    #[test]
    fn a_secret_replaced_while_sync_was_off_goes_once_it_is_on() {
        let clear = |seq| HostMsg::ClipboardWithPrivacy(ClipboardData { seq, ..Default::default() }, ClipboardPrivacy::Clear);
        for secret in [true, false] {
            let (mut c, mut p) = Peer::new(true, true, true);
            let switch = ClipSwitch::new(true);
            c.with_switch(switch.clone());
            c.start(1);
            assert!(c.changed(2, secret));
            c.local(text("hunter2"), secret, 2);
            p.got();
            let flip = |c: &mut ClipSync, on, marker| {
                assert!(switch.set(on));
                assert!(!c.switched(marker));
            };
            // Still there.
            flip(&mut c, false, 2);
            flip(&mut c, true, 2);
            assert_eq!(p.got(), []);
            // Replaced while it is off: nothing is said until it is on again, then once.
            flip(&mut c, false, 2);
            assert!(!c.changed(3, false));
            assert_eq!(p.got(), []);
            flip(&mut c, true, 3);
            assert_eq!(p.got(), if secret { vec![clear(2)] } else { vec![] });
            flip(&mut c, false, 3);
            flip(&mut c, true, 4);
            assert_eq!(p.got(), []);
        }
        // The off comes between the copy that replaced it and the clear.
        let (mut c, mut p) = Peer::new(true, true, true);
        let switch = ClipSwitch::new(true);
        c.with_switch(switch.clone());
        c.start(1);
        assert!(c.changed(2, true));
        c.local(text("hunter2"), true, 2);
        p.got();
        assert!(c.changed(3, false));
        switch.set(false);
        c.unsent();
        assert_eq!(p.got(), []);
        switch.set(true);
        assert!(!c.switched(3));
        assert!(matches!(p.got()[..], [HostMsg::ClipboardWithPrivacy(_, ClipboardPrivacy::Clear)]));
    }

    /// What a platform does with a change, and what the other side gets.
    fn copy(c: &mut ClipSync, p: &mut Peer, s: &str, concealed: bool, marker: u64) -> Vec<HostMsg> {
        c.noticed();
        if c.may_look(marker) && c.changed(marker, concealed) {
            c.local(text(s), concealed, marker);
        }
        p.got()
    }
    fn empty(c: &mut ClipSync, p: &mut Peer, marker: u64) -> Vec<HostMsg> {
        c.noticed();
        if c.may_look(marker) {
            c.emptied(marker);
        }
        p.got()
    }
    fn cleared(got: &[HostMsg]) -> bool {
        matches!(got, [HostMsg::ClipboardWithPrivacy(ClipboardData { text: None, png: None, .. }, ClipboardPrivacy::Clear)])
    }

    #[test]
    fn a_locked_computer_sends_nothing_that_is_copied_on_it() {
        use Lock::*;
        let pc = Says::default();
        let (mut c, mut p) = Peer::on(&pc, true, false, true);
        c.start(1);
        p.got();
        assert_eq!(copy(&mut c, &mut p, "before", false, 2).len(), 1);
        pc.set(Locked);
        assert_eq!(copy(&mut c, &mut p, "while locked", false, 3), []);
        assert_eq!(empty(&mut c, &mut p, 4), [], "the viewer keeps what it has");
        assert_eq!(copy(&mut c, &mut p, "the last", false, 5), []);
        // The viewer's copies still arrive, and don't come back.
        assert_eq!(c.incoming(data("from the Mac"), ClipboardPrivacy::Ordinary, 5), set("from the Mac", false));
        c.applied(100);
        assert_eq!(copy(&mut c, &mut p, "from the Mac", false, 100), []);
        assert_eq!(copy(&mut c, &mut p, "the last", false, 6), []);

        pc.set(Open);
        assert_eq!(copy(&mut c, &mut p, "the last", false, 6), [], "not after unlocking either");
        assert_eq!(copy(&mut c, &mut p, "the last", false, 7).len(), 1, "but copied again it is a new copy");
        // Locked when the change was reported, and unlocked when Glide looks.
        pc.next(&[Locked, Open]);
        assert_eq!(copy(&mut c, &mut p, "just before unlocking", false, 8), []);
        // The next copy is reported before Glide looked at the last one.
        pc.set(Locked);
        c.noticed();
        pc.set(Open);
        assert_eq!(copy(&mut c, &mut p, "after unlocking", false, 10).len(), 1);
        // The other way round.
        pc.next(&[Open, Locked]);
        assert_eq!(copy(&mut c, &mut p, "just before locking", false, 11), []);
    }

    #[test]
    fn locked_between_reading_and_sending() {
        use Lock::*;
        let pc = Says::default();
        let (mut c, mut p) = Peer::on(&pc, true, true, true);
        c.start(1);
        p.got();
        for (marker, secret) in [(2, false), (4, true)] {
            assert_eq!(copy(&mut c, &mut p, "sent", secret, marker).len(), 1);
            // Reported, looked at, and when it is to be sent.
            pc.next(&[Open, Open, Locked]);
            let got = copy(&mut c, &mut p, "on its way", secret, marker + 1);
            assert!(if secret { cleared(&got) } else { got.is_empty() }, "{got:?}");
            pc.set(Open);
            assert_eq!(copy(&mut c, &mut p, "on its way", secret, marker + 10).len(), 1, "copied again");
        }
    }

    #[test]
    fn copied_while_locked_and_noticed_after_unlocking() {
        use Lock::*;
        let pc = Says::default();
        let (mut c, mut p) = Peer::on(&pc, true, true, true);
        c.start(1);
        p.got();
        // A large copy, and what the computer says while it is sent. Then it is open.
        let hold_up = |c: &mut ClipSync, p: &mut Peer, meanwhile: Lock, marker| {
            let w = c.watch().unwrap();
            assert_eq!(copy(c, p, &format!("large {marker}"), true, marker).len(), 1);
            pc.next(&[meanwhile]);
            pc.heard();
            let was_locked = w.was_locked();
            pc.set(Open);
            was_locked
        };
        // Nothing else was copied: the next copy goes out as always.
        assert!(hold_up(&mut c, &mut p, Locked, 2));
        assert!(!c.locked_meanwhile(2));
        assert_eq!(p.got(), []);
        assert_eq!(copy(&mut c, &mut p, "after unlocking", false, 3).len(), 1);
        // Something was.
        assert!(hold_up(&mut c, &mut p, Locked, 4));
        assert!(c.locked_meanwhile(5));
        assert!(cleared(&p.got()));
        assert_eq!(copy(&mut c, &mut p, "while locked", false, 5), []);
        assert_eq!(copy(&mut c, &mut p, "after unlocking", false, 6).len(), 1);
        // It wasn't locked.
        assert!(!hold_up(&mut c, &mut p, Open, 7));
        assert_eq!(copy(&mut c, &mut p, "meanwhile", false, 8).len(), 1);
        // Nothing goes out anyway.
        let (c, _p) = Peer::on(&pc, true, false, false);
        assert!(c.watch().is_none());
    }

    #[test]
    fn a_secret_goes_there_too_when_a_locked_computer_replaces_it() {
        type Replace = fn(&mut ClipSync, &mut Peer) -> Vec<HostMsg>;
        let cases: [(&str, Replace); 3] = [
            ("text", |c, p| copy(c, p, "new", false, 3)),
            ("another secret", |c, p| copy(c, p, "new", true, 3)),
            ("emptied", |c, p| empty(c, p, 3)),
        ];
        for (what, replace) in cases {
            for secret in [true, false] {
                let pc = Says::default();
                let (mut c, mut p) = Peer::on(&pc, true, true, true);
                c.start(1);
                p.got();
                assert_eq!(copy(&mut c, &mut p, "hunter2", secret, 2).len(), 1);
                pc.set(Lock::Locked);
                let got = replace(&mut c, &mut p);
                assert!(if secret { cleared(&got) } else { got.is_empty() }, "{what}: {got:?}");
                assert_eq!(empty(&mut c, &mut p, 4), [], "{what}: once");
            }
        }
    }

    #[test]
    fn files_copied_while_locked_are_not_announced() {
        use crate::protocol::FileMsg;
        use Lock::*;
        let clip = |clip, items| HostMsg::File(FileMsg::Clip { clip, items });
        let pc = Says::default();
        let (mut c, mut p) = Peer::on(&pc, true, false, true);
        let _files = with_files(&mut c);
        c.start(1);
        p.got();
        let files = |c: &mut ClipSync, p: &mut Peer, marker| {
            c.noticed();
            if c.may_look(marker) && c.changed_to_files(marker, false) {
                c.files(vec!["a".into()], marker);
            }
            p.got()
        };
        assert_eq!(files(&mut c, &mut p, 2), [clip(1, 1)]);
        pc.set(Locked);
        assert_eq!(files(&mut c, &mut p, 2), [], "the offer from before the lock stays");
        assert_eq!(files(&mut c, &mut p, 3), [clip(2, 0)], "until something else is copied");
        assert_eq!(files(&mut c, &mut p, 4), []);
        pc.set(Open);
        assert_eq!(files(&mut c, &mut p, 4), []);
        assert_eq!(files(&mut c, &mut p, 5), [clip(3, 1)]);
        pc.next(&[Open, Open, Locked]);
        assert_eq!(files(&mut c, &mut p, 6), [clip(4, 0)], "locked while they were read");
    }

    #[test]
    fn a_computer_that_does_not_say_whether_it_is_locked() {
        use Lock::*;
        const NO_ANSWER: Lock = Unknown("a test doesn't say");
        let pc = Says::default();
        let (mut c, mut p) = Peer::on(&pc, true, false, true);
        c.start(1);
        p.got();
        pc.next(&[NO_ANSWER, NO_ANSWER, NO_ANSWER, Open]);
        assert_eq!(copy(&mut c, &mut p, "a moment later it does", false, 2).len(), 1);
        pc.next(&[NO_ANSWER, NO_ANSWER, Locked]);
        assert_eq!(copy(&mut c, &mut p, "locked", false, 3), []);
        pc.set(NO_ANSWER);
        assert_eq!(copy(&mut c, &mut p, "never", false, 4), []);
        pc.set(Open);
        assert_eq!(copy(&mut c, &mut p, "never", false, 4), []);
        assert_eq!(copy(&mut c, &mut p, "the next copy", false, 5).len(), 1);
        // Nothing is asked about what doesn't go out anyway.
        let asked = pc.asked();
        let (mut c, _p) = Peer::on(&pc, true, false, false);
        c.start(1);
        c.noticed();
        assert!(c.may_look(2) && !c.changed(2, false));
        assert_eq!(pc.asked(), asked);
    }

    /// The viewer's side is the same code; so is this.
    #[test]
    fn a_locked_viewer_sends_nothing_either() {
        let (tx, mut p) = Peer::link();
        let pc = Says::default();
        let mut c = ClipSync::of_viewer(tx, pc.ask(), CLIP_CAPS_TEXT, 100, false);
        c.start(1);
        pc.set(Lock::Locked);
        assert_eq!(copy(&mut c, &mut p, "mine", false, 2), []);
        assert_eq!(c.incoming(data("theirs"), ClipboardPrivacy::Ordinary, 2), set("theirs", false));
        c.applied(100);
        pc.set(Lock::Open);
        assert_eq!(copy(&mut c, &mut p, "mine", false, 3).len(), 1);
    }

    #[test]
    fn a_clear_only_removes_what_this_session_wrote() {
        let (mut c, _p) = Peer::sync(true, false, true);
        let clear = |c: &mut ClipSync, m| c.incoming(ClipboardData::default(), ClipboardPrivacy::Clear, m);
        assert_eq!(clear(&mut c, 1), None);
        assert_eq!(c.incoming(data("secret"), ClipboardPrivacy::Concealed, 1), set("secret", true));
        c.applied(100);
        assert_eq!(clear(&mut c, 2), None, "something was copied here since");
        assert_eq!(clear(&mut c, 100), Some(Apply::Clear));
    }

    #[test]
    fn transfers_are_reported_once_they_happened() {
        let (mut c, _p) = Peer::sync(true, false, true);
        let seen = Arc::new(Mutex::new(vec![]));
        let s = seen.clone();
        c.on_transfer(Box::new(move |to_host, image, bytes| s.lock().unwrap().push((to_host, image, bytes))));
        assert!(c.changed(2, false));
        c.local(text("hi"), false, 2);
        c.incoming(data("from the Mac"), ClipboardPrivacy::Ordinary, 2);
        assert_eq!(*seen.lock().unwrap(), [(false, false, 2)]);
        c.applied(100);
        c.incoming(ClipboardData::default(), ClipboardPrivacy::Clear, 100);
        c.applied(101);
        assert_eq!(*seen.lock().unwrap(), [(false, false, 2), (true, false, 12)]);
    }

    #[test]
    fn the_viewers_side_sends_what_the_host_takes() {
        let wire = Wire::default();
        let key = crate::identity::Identity::generate().public();
        let mut p = Peer { wire: wire.clone(), opener: Opener::new(&key) };
        let tx = Sender::with_writer(Box::new(wire), None, Sealer::new(&key));
        let mut c = ClipSync::of_viewer(tx, Says::default().ask(), CLIP_CAPS_TEXT, 5, false);
        c.start(1);
        assert_eq!(p.got(), [], "only hosts send caps");
        assert!(c.changed(2, false));
        c.local(LocalClip::Png(b"png".to_vec()), false, 2);
        assert!(c.changed(3, false));
        c.local(text("too long"), false, 3);
        assert_eq!(p.got(), []);
        assert!(c.changed(4, false));
        c.local(text("hi"), false, 4);
        // The same bytes from either side.
        assert_eq!(p.got(), [HostMsg::Clipboard(data("hi"))]);
        assert_eq!(HostMsg::Clipboard(data("hi")).encode(), crate::protocol::ClientMsg::Clipboard(data("hi")).encode());
        assert_eq!(c.incoming(data("x"), ClipboardPrivacy::Concealed, 4), None, "the host didn't agree to secrets");
        assert_eq!(c.incoming(data("x"), ClipboardPrivacy::Ordinary, 4), set("x", false));
    }

    #[test]
    fn unusable_content_is_ignored() {
        let (mut c, _p) = Peer::sync(true, false, true);
        let bad = Some(b"not a png".to_vec());
        assert_eq!(c.incoming(ClipboardData { seq: 1, text: None, png: bad.clone(), ..Default::default() }, ClipboardPrivacy::Ordinary, 1), None);
        assert_eq!(c.incoming(ClipboardData::default(), ClipboardPrivacy::Ordinary, 1), None);
        // The text next to a bad image is still good.
        assert_eq!(c.incoming(ClipboardData { seq: 1, text: Some("t".into()), png: bad, ..Default::default() }, ClipboardPrivacy::Ordinary, 1), set("t", false));
    }

    #[test]
    fn a_session_without_clipboard_to_the_viewer_reads_nothing() {
        let (mut c, mut p) = Peer::sync(true, true, false);
        assert!(!c.changed(2, false));
        c.emptied(3);
        assert_eq!(p.got(), []);
    }

    #[test]
    fn a_clipboard_kept_to_itself_gives_no_files() {
        use crate::host::files::*;
        use crate::protocol::FileMsg;
        let (c, mut p) = Peer::sync(true, false, true);
        let caps = crate::protocol::CAP_CLIPBOARD | crate::protocol::CAP_FILES | crate::protocol::CAP_FILE_CLIP;
        let start = |receive| {
            let info = SessionInfo { id: 1, viewer: "test".into(), caps, perms: None, audit: None, who: crate::files::kept::Who { key: [1; 32], user: None }, files_only: false };
            let clip = ClipOptions { enabled: false, ..ClipOptions::default() };
            SessionFiles::start(Arc::new(NoDesk), &FileOptions { receive, ..FileOptions::default() }, clip, &c.tx, info, Default::default(), Arc::new(crate::host::person::Nobody))
        };
        assert!(start(false).is_none(), "nothing left to do");
        let f = start(true).unwrap();
        let _end = Ending { files: Some(f.clone()), lost: Box::new(|| false) };
        assert!(!f.announces());
        f.begin(false);
        f.on_message(FileMsg::Pull); // it asks anyway
        assert!(matches!(
            &p.got()[..],
            [HostMsg::File(FileMsg::Caps { flags: 0b1_0001, .. }), HostMsg::File(FileMsg::PullResult { status: crate::files::status::DECLINED, .. })]
        ));
    }

    fn formatted(text: &str, html: &str) -> LocalClip {
        crate::clipboard::Formatted { text: text.into(), html: Some(html.into()), rtf: Some(b"{\\rtf1 \\b hi}".to_vec()), png: None }.into()
    }

    /// §5.1.
    #[test]
    fn formatted_text_goes_only_to_a_viewer_that_takes_it() {
        let html = |got: Vec<HostMsg>| match &got[..] {
            [HostMsg::Clipboard(d)] => (d.text.clone().unwrap(), d.html.clone(), d.rtf.is_some()),
            m => panic!("{m:?}"),
        };
        let (mut c, mut p) = Peer::sync(true, true, true);
        assert!(c.changed(2, false));
        c.local(formatted("hi", "<b onclick=x>hi</b>"), false, 2);
        assert_eq!(html(p.got()), ("hi".into(), None, false), "it said nothing: an older one");
        viewer_takes(&c.takes(), !0);
        assert_eq!(c.takes().load(Ordering::SeqCst), 0x33, "nothing else");
        assert!(c.changed(3, false));
        c.local(formatted("one", "<b onclick=x>one</b>"), false, 3);
        assert_eq!(html(p.got()), ("one".into(), Some("<b>one</b>".into()), true));
        // The same again, with another look, and without any.
        for (marker, clip, sent) in [(4, formatted("one", "<b onclick=x>one</b>"), false), (5, formatted("one", "<i>one</i>"), true), (6, text("one"), false)] {
            assert!(c.changed(marker, false));
            c.local(clip, false, marker);
            assert_eq!(p.got().len(), usize::from(sent), "{marker}");
        }
        // The viewer takes only HTML now; and then nothing formatted.
        for (takes, marker, want) in [(CLIP_CAPS_FORMATTED & !crate::protocol::CLIP_CAPS_RTF, 7, (Some("<b>x</b>".to_string()), false)), (0, 8, (None, false))] {
            viewer_takes(&c.takes(), takes);
            let s = marker.to_string();
            assert!(c.changed(marker, false));
            c.local(formatted(&s, "<b>x</b>"), false, marker);
            assert_eq!(html(p.got()), (s, want.0, want.1));
        }
    }

    #[test]
    fn a_secret_is_never_formatted() {
        let (mut c, mut p) = Peer::sync(true, true, true);
        viewer_takes(&c.takes(), !0);
        assert!(c.changed(2, true));
        c.local(formatted("hunter2", "<b>hunter2</b>"), true, 2);
        assert_eq!(p.got(), [HostMsg::ClipboardWithPrivacy(data("hunter2"), ClipboardPrivacy::Concealed)]);
        // Nor one that comes, whoever sends it.
        let d = ClipboardData { html: Some("<b>x</b>".into()), rtf: Some(b"{\\rtf1 x}".to_vec()), ..data("x") };
        assert_eq!(c.incoming(d.clone(), ClipboardPrivacy::Concealed, 3), set("x", true));
        // And there is none without its text.
        assert_eq!(c.incoming(ClipboardData { text: None, ..d }, ClipboardPrivacy::Ordinary, 3), None);
    }

    #[test]
    fn formatted_text_that_comes_is_cleaned_and_not_sent_back() {
        let (mut c, mut p) = Peer::sync(true, false, true);
        viewer_takes(&c.takes(), !0);
        let come = |html: &str, rtf: &[u8]| ClipboardData { html: Some(html.into()), rtf: Some(rtf.to_vec()), ..data("hi") };
        let evil = come("<img src=http://x/><b style='background:url(http://x/)'>hi</b><script>x</script>", b"{\\rtf1 {\\field{\\*\\fldinst INCLUDEPICTURE \"http://x/\"}{\\fldrslt hi}}}");
        let Some(Apply::Set { text: Some(t), png: None, html: Some(h), rtf, concealed: false }) = c.incoming(evil, ClipboardPrivacy::Ordinary, 1) else { panic!() };
        assert_eq!((t.as_str(), h.as_str()), ("hi", "<b>hi</b>"));
        assert!(rtf.is_none_or(|r| !String::from_utf8(r).unwrap().contains("http")));
        c.applied(2);
        // A clipboard history puts the same back, written in another way.
        assert!(c.changed(3, false));
        c.local(formatted("hi", "<p><b>hi</b></p>"), false, 3);
        assert_eq!(p.got(), []);
        // Nonsense leaves the text.
        assert!(matches!(c.incoming(ClipboardData { text: Some("t".into()), ..come("<", b"rtf") }, ClipboardPrivacy::Ordinary, 3), Some(Apply::Set { text: Some(_), html: None, rtf: None, .. })));
        // The same plain text is here already, but not its look.
        c.local(text("plain"), false, 4);
        p.got();
        assert_eq!(c.incoming(data("plain"), ClipboardPrivacy::Ordinary, 4), None);
        let look = ClipboardData { text: Some("plain".into()), ..come("<b>plain</b>", b"") };
        assert!(c.incoming(look, ClipboardPrivacy::Ordinary, 4).is_some());
    }

    #[test]
    fn copied_files_are_announced_until_something_replaces_them() {
        use crate::protocol::FileMsg;
        let clip = |clip, items| HostMsg::File(FileMsg::Clip { clip, items });
        let (mut c, mut p) = Peer::new(true, false, true);
        let _files = with_files(&mut c);
        c.start(1);
        assert!(matches!(&p.got()[..], [HostMsg::ClipboardCaps { .. }, HostMsg::File(FileMsg::Caps { flags: 0b101_0111, .. })]));
        assert!(!c.changed_to_files(1, false), "copied before the session");
        assert!(c.changed(2, false));
        c.local(text("hi"), false, 2);
        p.got();
        assert!(c.changed_to_files(3, false));
        c.files(vec!["a".into(), "b".into()], 4);
        assert!(!c.changed_to_files(4, false), "reading them changed the marker");
        assert_eq!(p.got(), [clip(1, 2)]);
        // The same text as before the files is a new copy.
        assert!(c.changed(5, false));
        c.local(text("hi"), false, 5);
        assert_eq!(p.got(), [clip(2, 0), HostMsg::Clipboard(ClipboardData { seq: 2, ..data("hi") })]);

        let announce = |c: &mut ClipSync, m| {
            assert!(c.changed_to_files(m, false));
            c.files(vec!["a".into()], m);
        };
        // Replaced by files that can't be read, a secret, secret files, nothing, or the viewer's copy.
        announce(&mut c, 10);
        assert!(c.changed_to_files(11, false));
        c.files(vec![], 11);
        assert_eq!(p.got(), [clip(3, 1), clip(4, 0)]);
        announce(&mut c, 12);
        assert!(!c.changed(13, true));
        assert_eq!(p.got(), [clip(5, 1), clip(6, 0)]);
        announce(&mut c, 14);
        assert!(!c.changed_to_files(15, true));
        assert_eq!(p.got(), [clip(7, 1), clip(8, 0)]);
        announce(&mut c, 16);
        c.emptied(17);
        assert_eq!(p.got()[..2], [clip(9, 1), clip(10, 0)]);
        announce(&mut c, 18);
        assert!(c.incoming(data("new"), ClipboardPrivacy::Ordinary, 18).is_some());
        c.applied(100);
        assert_eq!(p.got(), [clip(11, 1), clip(12, 0)]);

        // A list of files that holds none is content like any other.
        announce(&mut c, 101);
        assert!(c.changed_to_files(102, false));
        assert!(c.not_files(false));
        c.local(text("https://example.org"), false, 102);
        assert_eq!(p.got(), [clip(13, 1), clip(14, 0), HostMsg::Clipboard(ClipboardData { seq: 4, ..data("https://example.org") })]);

        // Not negotiated: the platform goes on as if they weren't files.
        let (mut c, _p) = Peer::sync(true, false, true);
        assert!(!c.changed_to_files(2, false));
        assert!(c.changed(2, false));
    }

    #[test]
    fn options_from_host_json() {
        let o = |s: &str| ClipOptions::from_config(&HostConfig::parse(s).unwrap());
        assert_eq!(o("{}"), ClipOptions { enabled: true, sync_concealed: false });
        assert_eq!(o(r#"{"clipboard": {"enabled": false}}"#), ClipOptions { enabled: false, sync_concealed: false });
        assert_eq!(o(r#"{"clipboard": {"syncConcealed": true}}"#), ClipOptions { enabled: true, sync_concealed: true });
        assert_eq!(o(r#"{"clipboard": "on"}"#), ClipOptions::default());
    }
}

//! Pasting files copied on the Mac (docs/PROTOCOL.md §6.7), platform independent so it is
//! unit-tested anywhere. The Mac only announces that files were copied. `win::paste` puts a
//! promise of files on the Windows clipboard, and when Explorer (or another program) pastes:
//!
//! Both ends of a session use this (`End`): the viewer for files copied on the Mac it controls, the
//! host for files copied on the viewer's Mac (§6.8).
//!
//! - `Paste::listing` asks the Mac for names and sizes and makes them safe (`build_listing`);
//! - `Reader`, one per pasted file, streams that file's contents. Nothing is fetched before its
//!   first `read`, so looking at the clipboard never moves file data.
//!
//! One fetch streams consecutive files, so pasting many small files doesn't wait for the network
//! between them: a finished `Reader` leaves the fetch behind for the `Reader` of the next file.
//!
//! The last piece of every file is held back until its SHA-256 matches. A broken connection, a
//! cancel or a changed file therefore ends in a read error, never in a file that looks complete.
//!
//! If the connection is lost, the lists that programs have are kept for a while (§6.9). Their reads wait, and go
//! on with the next byte once the other computer has said that it still has the list.
//!
//! No call here waits for the network while it holds the lock or writes to the connection itself:
//! messages go through a small sender thread (`outbox`).

use crate::files::kept::Who;
use crate::files::{self, count_files, human_bytes, status, Fail, Limits, Progress, SendFn, RECEIVE_QUEUE_MAX};
use crate::protocol::{FileEntry, FileMsg, FILE_CAPS_CLIP, FILE_CAPS_PASTE, FILE_CAPS_PASTE_RESUME, FILE_CHUNK_MAX, FILE_FETCH_ID_BITS, FILE_HOST_FETCH_ID_BIT, FILE_HOST_ID_BIT};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// Received data that may wait for the pasting program: it keeps a fast link busy between two
/// reads, and bounds the memory when the paste is paused.
const READ_AHEAD: u64 = 2 << 20;
/// Fetches open at once (§6.7).
const MAX_FETCHES: usize = 4;
/// A fetch nobody reads from is ended after this long (the next file wasn't wanted after all).
const IDLE_FETCH: Duration = Duration::from_secs(10);
/// A read fails when nothing arrived for this long.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const LISTING_TIMEOUT: Duration = Duration::from_secs(20);
/// Tell the user after this long without data that a Mac may be asking for permission (matches `FilePaste.quiet`).
const QUIET_AFTER: Duration = Duration::from_secs(5);
pub const QUIET_TEXT: &str = "The other computer hasn't sent the copied files yet. If it's a Mac, it may be asking there whether Glide may read them";
/// A failed listing is remembered this long: one paste may ask several times.
const FAILURE_KEPT: Duration = Duration::from_secs(2);
/// Unwanted files are received and dropped, instead of starting a new fetch, up to this size.
const SKIP_MAX: u64 = 1 << 20;
/// Tell the user about failures of one clip at most this often (Explorer goes on with the next file).
const FAILURE_NOTICE_EVERY: Duration = Duration::from_secs(10);
/// Longest name in a file group descriptor, in UTF-16 units: `cFileName` is MAX_PATH with its NUL.
const NAME_UNITS_MAX: usize = 259;
/// The stream that carries Mark of the Web, and what goes in it (as `files::mark_downloaded`).
const MARK_STREAM: &str = ":Zone.Identifier";
pub const MARK: &[u8] = b"[ZoneTransfer]\r\nZoneId=3\r\n";
/// Longest path of a file: its mark must fit too, so that no file arrives without one.
const PATH_UNITS_MAX: usize = NAME_UNITS_MAX - MARK_STREAM.len();
/// Clips whose listing is remembered (a paste of an older one may still be starting).
const CLIPS_KEPT: usize = 4;
/// The numbers of clips that can go on after a lost connection. The upper bits say whose they are.
const CLIP_MASK: u32 = 0x3FFF_FFFF;
/// Most files in all lists that wait for the connection.
const FILES_KEPT: usize = 50_000;
/// A list is kept this long without a connection, and a read waits this long for one.
const KEPT_FOR: Duration = Duration::from_secs(120);
const AWAY_TIMEOUT: Duration = Duration::from_secs(60);
/// How much of a file the other computer surely reads in a second (a slow disk), to find where to go on.
const REREAD_RATE: u64 = 20_000_000;

/// The end of the session that pastes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum End {
    /// Files copied on the host (§6.7).
    #[default]
    Viewer,
    /// Files copied on the viewer's computer (§6.8).
    Host,
}

impl End {
    /// Is `id` one that this end picks for its fetches?
    pub fn is_fetch(self, id: u32) -> bool {
        id & FILE_FETCH_ID_BITS == self.id_bits() && id != self.id_bits()
    }

    /// What a list that it has read is called when a paste goes on (§6.9).
    pub fn list_id(self, clip: u32) -> u32 {
        self.id_bits() | clip
    }

    /// The upper two bits of its fetch ids: bit 31 says that the host sends the data.
    fn id_bits(self) -> u32 {
        match self {
            End::Viewer => FILE_FETCH_ID_BITS,
            End::Host => FILE_HOST_FETCH_ID_BIT,
        }
    }

    /// The bit of the host's FileCaps that turns this on.
    fn caps_bit(self) -> u32 {
        match self {
            End::Viewer => FILE_CAPS_CLIP,
            End::Host => FILE_CAPS_PASTE,
        }
    }

    /// The computer the files were copied on.
    fn source(self) -> &'static str {
        "the other computer"
    }

    /// To this end's log. Never names a file.
    pub fn log(self, line: std::fmt::Arguments) {
        match self {
            End::Viewer => crate::viewer_log!("paste: {line}"),
            End::Host => crate::host::log(&format!("paste: {line}")),
        }
    }
}

/// Why a paste or one of its files failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteError {
    /// The connection ended, or the clip belongs to an earlier one.
    Lost,
    Cancelled,
    TimedOut,
    /// The contents don't match their SHA-256.
    Verify,
    /// `files::status` code and detail, from the Mac or from our own checks.
    Failed(u8, String),
}

impl PasteError {
    /// The Win32 error Explorer shows its own text for.
    pub fn win32(&self) -> u32 {
        match self {
            PasteError::Lost => 64,                                // ERROR_NETNAME_DELETED
            PasteError::Cancelled => 1223,                         // ERROR_CANCELLED
            PasteError::TimedOut => 121,                           // ERROR_SEM_TIMEOUT
            PasteError::Verify => 23,                              // ERROR_CRC
            PasteError::Failed(status::SOURCE_CHANGED, _) => 1006, // ERROR_FILE_INVALID
            PasteError::Failed(..) => 30,                          // ERROR_READ_FAULT
        }
    }

    /// For the log: without the detail, which may be a file's name.
    fn for_log(&self) -> String {
        match self {
            PasteError::Failed(s, _) => status::text(*s).to_string(),
            e => format!("{e:?}"),
        }
    }

    /// What to tell the user (None: they did it themselves).
    fn notice(&self, end: End) -> Option<String> {
        let mac = end.source();
        Some(match self {
            PasteError::Cancelled | PasteError::Failed(status::CANCELLED, _) => return None,
            PasteError::Lost => format!("Paste stopped: the connection to {mac} ended"),
            PasteError::TimedOut => format!("Paste stopped: {mac} stopped answering"),
            PasteError::Verify => "Paste stopped: a file arrived damaged".into(),
            PasteError::Failed(status::SOURCE_CHANGED, d) if !d.is_empty() => {
                format!("Paste stopped: “{}” changed on {mac} since it was copied. Copy it again.", short(d))
            }
            PasteError::Failed(status::SOURCE_CHANGED, _) => format!("Paste stopped: a file changed on {mac} since it was copied. Copy it again."),
            PasteError::Failed(s, d) if d.is_empty() => format!("Can't paste from {mac}: {}", status::text(*s)),
            PasteError::Failed(_, d) => format!("Can't paste from {mac}: {}", short(d)),
        })
    }
}

/// Text from the Mac for a notification: one line, bounded, without control characters.
fn short(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() > 160 {
        clean.chars().take(160).collect::<String>() + "…"
    } else {
        clean
    }
}

// ------------------------------------------------------------------ listing

/// What is pasted: a folder, or file `file` of the Mac's listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Relative path, `\`-separated; every component is safe (§6.3) and inert (§6.6).
    pub name: String,
    /// Index in the Mac's listing; None for a folder.
    pub file: Option<u32>,
    pub size: u64,
    pub mtime_ms: i64,
}

/// The files of one clip, ready to offer to the pasting program.
#[derive(Debug, PartialEq, Eq)]
pub struct Listing {
    gen: u64,
    clip: u32,
    pub items: Vec<Item>,
    /// (size, item index) of every file, in the Mac's order.
    files: Vec<(u64, u32)>,
}

/// One entry of the file group descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// `Listing::items[.0]`.
    Item(usize),
    /// The Mark of the Web of that item, as a stream of the file. The clipboard's own format for
    /// it (`ZoneIdentifier`) isn't enough: the shell applies that to the first entry only.
    Mark(usize),
}

impl Listing {
    /// The descriptor's entries, in order: a file's mark comes right after the file. Always the
    /// same: programs go by these indexes, whatever another one does meanwhile.
    pub fn entries(&self) -> impl Iterator<Item = Entry> + '_ {
        self.items.iter().enumerate().flat_map(|(i, it)| [Some(Entry::Item(i)), it.file.map(|_| Entry::Mark(i))]).flatten()
    }

    fn total_from(&self, first: u32) -> u64 {
        self.files.iter().skip(first as usize).map(|f| f.0).sum()
    }
}

/// A thread of another program. The default is an unknown one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Caller {
    pub process: u32,
    pub thread: u32,
}

/// The pastes that announce themselves (Explorer's), to know which marks to leave out. Explorer says
/// that a paste starts from its window's thread; then one other thread asks for the descriptor and
/// reads everything. Whoever isn't known here gets every mark.
#[derive(Default)]
pub struct Pastes {
    /// Started, but the descriptor wasn't asked for yet: the process and its window in front (0:
    /// another program's is, or it can't be told).
    starting: Vec<(u32, isize)>,
    running: HashMap<Caller, Going>,
}

#[derive(Default)]
struct Going {
    /// It writes to a drive that can't store marks.
    unmarkable: bool,
    /// Items whose contents were asked for and didn't fail.
    copied: HashSet<usize>,
}

impl Pastes {
    /// Two of one program that start at once can't be told apart until they ask for the descriptor,
    /// so neither's window counts.
    pub fn start(&mut self, by: Caller, mut window: isize) {
        if by == Caller::default() {
            return;
        }
        for other in self.starting.iter_mut().filter(|s| s.0 == by.process) {
            other.1 = 0;
            window = 0;
        }
        self.starting.push((by.process, window));
    }

    /// The descriptor was asked for. True: by a paste that started while the same window of its
    /// program was in front, so that window tells where it goes.
    pub fn asked(&mut self, by: Caller, window: isize) -> bool {
        let Some(i) = self.starting.iter().position(|s| s.0 == by.process) else { return false };
        let started_in = self.starting.remove(i).1;
        self.running.insert(by, Going::default());
        window != 0 && started_in == window
    }

    /// This paste writes to a drive that can't store marks.
    pub fn unmarkable(&mut self, by: Caller) {
        if let Some(g) = self.running.get_mut(&by) {
            g.unmarkable = true;
        }
    }

    /// An item's contents are read (again), or that failed.
    pub fn reading(&mut self, by: Caller, item: usize) {
        if let Some(g) = self.running.get_mut(&by) {
            g.copied.insert(item);
        }
    }
    pub fn failed(&mut self, by: Caller, item: usize) {
        if let Some(g) = self.running.get_mut(&by) {
            g.copied.remove(&item);
        }
    }

    /// Whether to hand out the mark of an item. Not where it can't be stored, and not for a file
    /// this paste didn't copy: Explorer asks for that one too, and would write it to the file the
    /// user kept, or make an empty one.
    pub fn wants_mark(&self, by: Caller, item: usize) -> bool {
        self.running.get(&by).is_none_or(|g| !g.unmarkable && g.copied.contains(&item))
    }

    pub fn end(&mut self, by: Caller) {
        if self.running.remove(&by).is_none() {
            if let Some(i) = self.starting.iter().position(|s| s.0 == by.process) {
                self.starting.remove(i);
            }
        }
    }

    pub fn any(&self) -> bool {
        !self.starting.is_empty() || !self.running.is_empty()
    }
}

/// The Mac's list as items for Explorer: checked like an offer, names sanitized and inert, every
/// folder listed before its files, no two entries with the same name.
fn build_listing(end: End, gen: u64, clip: u32, total: u64, entries: &[FileEntry], limits: &Limits) -> Result<Listing, Fail> {
    let from_host = end == End::Viewer;
    let mut rel = files::validate_offer(if from_host { FILE_HOST_ID_BIT | 1 } else { 1 }, total, entries, limits, from_host)?;
    let instead = match end {
        End::Viewer => "Ctrl+Alt+Shift+V receives these files instead.",
        End::Host => "Drag these files onto the session's window instead.",
    };
    let too_long = |name: &str| (status::BAD_NAME, format!("“{name}” is nested too deeply for a paste. {instead}"));
    for comps in &mut rel {
        let last = comps.len() - 1;
        for (i, c) in comps.iter_mut().enumerate() {
            *c = if i == last { files::inert_name(c) } else { files::inert_dir_name(c) };
        }
        if comps.iter().map(|c| c.encode_utf16().count() + 1).sum::<usize>() - 1 > PATH_UNITS_MAX {
            return Err(too_long(&comps[last]));
        }
    }
    // Every folder by its lowercase path. Folders that differ only in case are one on Windows:
    // the first spelling wins.
    let mut dirs: HashMap<String, String> = HashMap::new();
    let dirs_max = entries.len() * 8 + 1000; // a real tree has far fewer; bounds the descriptor
    for comps in &rel {
        let (mut key, mut path) = (String::new(), String::new());
        for c in &comps[..comps.len() - 1] {
            if !key.is_empty() {
                key.push('\\');
                path.push('\\');
            }
            key.push_str(&c.to_lowercase());
            path.push_str(c);
            path = dirs.entry(key.clone()).or_insert(path).clone();
        }
        if dirs.len() > dirs_max {
            return Err((status::TOO_LARGE, "too many folders".into()));
        }
    }
    let (mut items, mut file_items) = (Vec::with_capacity(entries.len() + dirs.len()), Vec::with_capacity(entries.len()));
    let (mut listed, mut taken): (HashSet<String>, HashSet<String>) = Default::default();
    let mut next_suffix: HashMap<String, u32> = HashMap::new();
    for (i, (comps, e)) in rel.iter().zip(entries).enumerate() {
        let (name, folders) = comps.split_last().expect("validate_offer refuses empty paths");
        let mut key = String::new();
        for c in folders {
            if !key.is_empty() {
                key.push('\\');
            }
            key.push_str(&c.to_lowercase());
            if listed.insert(key.clone()) {
                items.push(Item { name: dirs[&key].clone(), file: None, size: 0, mtime_ms: 0 });
            }
        }
        let place = |name: &str| if key.is_empty() { name.to_string() } else { format!("{}\\{name}", dirs[&key]) };
        let mut path = place(name);
        let first_key = path.to_lowercase();
        let mut path_key = first_key.clone();
        while taken.contains(&path_key) || dirs.contains_key(&path_key) {
            let n = next_suffix.entry(first_key.clone()).or_insert(1);
            *n += 1;
            path = place(&files::with_suffix(name, *n, false));
            path_key = path.to_lowercase();
        }
        if path.encode_utf16().count() > PATH_UNITS_MAX {
            return Err(too_long(name));
        }
        taken.insert(path_key);
        file_items.push((e.size, items.len() as u32));
        items.push(Item { name: path, file: Some(i as u32), size: e.size, mtime_ms: e.mtime_ms });
    }
    Ok(Listing { gen, clip, items, files: file_items })
}

const FILEDESCRIPTOR_SIZE: usize = 592;

/// The listing as a FILEGROUPDESCRIPTORW: `UINT cItems`, then packed FILEDESCRIPTORWs.
pub fn file_group_descriptor(l: &Listing) -> Vec<u8> {
    const FD_ATTRIBUTES: u32 = 0x4;
    const FD_WRITESTIME: u32 = 0x20;
    const FD_FILESIZE: u32 = 0x40;
    const FD_PROGRESSUI: u32 = 0x4000;
    const FD_UNICODE: u32 = 0x8000_0000;
    const ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const ATTRIBUTE_NORMAL: u32 = 0x80;
    let entries = l.items.len() + l.files.len();
    let mut out = Vec::with_capacity(4 + entries * FILEDESCRIPTOR_SIZE);
    out.extend_from_slice(&(entries as u32).to_le_bytes());
    for entry in l.entries() {
        let (it, size, stream) = match entry {
            Entry::Item(i) => (&l.items[i], l.items[i].size, ""),
            // With the file's time: writing a stream changes the time of the file.
            Entry::Mark(i) => (&l.items[i], MARK.len() as u64, MARK_STREAM),
        };
        let mut d = [0u8; FILEDESCRIPTOR_SIZE];
        let mut put = |at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let mut flags = FD_UNICODE | FD_ATTRIBUTES | FD_PROGRESSUI;
        put(36, if it.file.is_some() { ATTRIBUTE_NORMAL } else { ATTRIBUTE_DIRECTORY });
        if it.file.is_some() {
            flags |= FD_FILESIZE;
            put(64, (size >> 32) as u32);
            put(68, size as u32);
            if files::mtime_from_ms(it.mtime_ms).is_some() {
                flags |= FD_WRITESTIME;
                // FILETIME: 100 ns since 1601.
                let t = (it.mtime_ms as u64 + 11_644_473_600_000) * 10_000;
                put(56, t as u32);
                put(60, (t >> 32) as u32);
            }
        }
        put(0, flags);
        for (i, u) in it.name.encode_utf16().chain(stream.encode_utf16()).take(NAME_UNITS_MAX).enumerate() {
            d[72 + 2 * i..74 + 2 * i].copy_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&d);
    }
    out
}

// ------------------------------------------------------------------ state

/// Wakes one waiting call. Called with the lock held: must not block or call back.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// How a call waits for the network. On the clipboard thread waiting must keep COM calls flowing.
pub trait Waiter {
    fn waker(&self) -> Waker;
    /// Returns after `waker` was called (possibly before this call) or `timeout`.
    fn wait(&self, timeout: Duration);
    /// Nobody waits for the answer any more: a read ends as if the user had cancelled it.
    fn given_up(&self) -> bool {
        false
    }
}

/// Something the rest of the viewer should do or tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The announcement changed (`Paste::current`).
    Changed,
    Failed(String),
    Info(String),
    /// A paste has waited past `QUIET_AFTER` without data (`QUIET_TEXT`).
    Quiet,
    /// These files were pasted (for the audit log), in this managed session.
    Pasted { files: u32, bytes: u64, names: Vec<String>, session: Option<String> },
}

enum ListingState {
    New,
    Requested(Instant),
    /// Arrived; the next `listing` call checks it.
    Raw { status: u8, detail: String, total: u64, files: Vec<FileEntry> },
    Building,
    Ready(Arc<Listing>),
    Failed(Instant, PasteError),
}

enum Piece {
    Data(Vec<u8>),
    End([u8; 32]),
}

struct Fetch {
    id: u32,
    listing: Arc<Listing>,
    progress: Progress,
    /// Where in the first file it starts.
    offset: u64,
    /// Where the next message from the Mac must continue.
    rx_index: u32,
    rx_offset: u64,
    queue: VecDeque<Piece>,
    /// The file at the front of the queue.
    read_index: u32,
    received: u64,
    consumed: u64,
    acked: u64,
    /// A `Reader` is reading from it. Between two readers the queue is at the start of a file.
    attached: bool,
    /// Why nothing more comes; reported once the queue is drained. The Mac knows already.
    failed: Option<PasteError>,
    /// Last time data arrived or was read, or a reader left.
    active: Instant,
    last_rx: Instant,
    /// How long the next data may take. The other computer reads everything before `offset` again.
    patience: Duration,
    used: u32,
    used_bytes: u64,
    names: Vec<String>,
    session: Option<String>,
}

impl Fetch {
    /// Of this very list: a clip that is announced again has another one.
    fn is_of(&self, l: &Arc<Listing>) -> bool {
        Arc::ptr_eq(&self.listing, l)
    }
}

/// What is known of a list that somebody here may still have, also of a clip that is no longer in `clips`.
struct ListEntry {
    list: Weak<Listing>,
    clip: u32,
    /// The connection it is good for.
    gen: u64,
    /// What names it after a lost connection: the SHA-256 of its message. None: it doesn't go on.
    offer: Option<[u8; 32]>,
    /// Why nothing more can be fetched for it, though it was kept or the connection is still there.
    over: Option<PasteError>,
}

/// A list whose connection was lost.
struct KeptListing {
    listing: Arc<Listing>,
    offer: [u8; 32],
    until: Instant,
    /// The other computer was asked on this connection.
    asked: bool,
    /// It couldn't say yet: when to ask again.
    ask_at: Option<Instant>,
}

/// Where a list that a program has stands.
enum Standing {
    Good,
    /// For the connection, or for the other computer's word that it still has the list.
    Waits,
    Over(PasteError),
}

/// Fields, so that tests needn't wait.
struct Bounds {
    quiet_after: Duration,
    kept_for: Duration,
    away_timeout: Duration,
    files_kept: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Bounds { quiet_after: QUIET_AFTER, kept_for: KEPT_FOR, away_timeout: AWAY_TIMEOUT, files_kept: FILES_KEPT }
    }
}

#[derive(Default)]
struct State {
    end: End,
    /// Bumped on every connect and disconnect.
    gen: u64,
    outbox: Option<mpsc::Sender<FileMsg>>,
    /// The managed session this connection is.
    session: Option<String>,
    /// The other side of this connection, once it is known.
    who: Option<Who>,
    /// The Mac's FileCaps had bit 2.
    negotiated: bool,
    /// They also had bit 6: pastes go on after a lost connection (§6.9).
    goes_on: bool,
    /// Clipboard sync is off: announcements count for nothing.
    off: bool,
    current: Option<u32>,
    clips: VecDeque<(u32, ListingState)>,
    lists: Vec<ListEntry>,
    /// The oldest first. All of them are `kept_who`'s.
    kept: Vec<KeptListing>,
    kept_who: Option<Who>,
    /// The thread of `Paste::watch` runs.
    watching: bool,
    /// Cancelled in Glide: the rest of that paste fails too, until the clip is pasted again.
    cancelled: HashSet<u32>,
    fetches: Vec<Fetch>,
    last_fetch: u32,
    wakers: Vec<(u64, Waker)>,
    last_waker: u64,
    last_failure: Option<(u32, Instant)>,
    quiet_told: HashSet<u32>,
    bounds: Bounds,
    events: Vec<Event>,
}

impl State {
    fn quiet(&mut self, clip: u32) {
        if self.quiet_told.insert(clip) {
            self.end.log(format_args!("clip {clip}: still waiting for {}", self.end.source()));
            self.events.push(Event::Quiet);
        }
    }
    fn send(&self, m: FileMsg) {
        if let Some(o) = &self.outbox {
            let _ = o.send(m);
        }
    }

    fn wake(&self) {
        for (_, w) in &self.wakers {
            w();
        }
    }

    fn clip(&mut self, clip: u32) -> Option<&mut ListingState> {
        self.clips.iter_mut().find(|c| c.0 == clip).map(|c| &mut c.1)
    }

    fn entry(&self, l: &Arc<Listing>) -> Option<&ListEntry> {
        self.lists.iter().find(|e| std::ptr::eq(e.list.as_ptr(), Arc::as_ptr(l)))
    }

    fn entry_mut(&mut self, l: &Arc<Listing>) -> Option<&mut ListEntry> {
        self.lists.iter_mut().find(|e| std::ptr::eq(e.list.as_ptr(), Arc::as_ptr(l)))
    }

    fn standing(&self, l: &Arc<Listing>) -> Standing {
        let Some(e) = self.entry(l) else { return Standing::Over(PasteError::Lost) };
        match &e.over {
            Some(why) => Standing::Over(why.clone()),
            None if e.gen == self.gen && self.outbox.is_some() => Standing::Good,
            None if self.kept.iter().any(|k| Arc::ptr_eq(&k.listing, l)) => Standing::Waits,
            None => Standing::Over(PasteError::Lost),
        }
    }

    /// `clip` is the number of another copy now. A fetch names only the number, so nothing more may be
    /// fetched for a list that had it before: that would be files of the new one.
    fn replace(&mut self, clip: u32) {
        let gen = self.gen;
        for e in self.lists.iter_mut().filter(|e| e.clip == clip && e.gen == gen && e.over.is_none()) {
            e.over = Some(PasteError::Failed(status::SOURCE_CHANGED, String::new()));
        }
    }

    /// Ends the fetches of lists that are over, once nobody reads from them.
    fn end_replaced(&mut self) {
        while let Some(i) = self.fetches.iter().position(|f| !f.attached && self.entry(&f.listing).is_some_and(|e| e.over.is_some())) {
            self.close_done(i);
        }
    }

    /// The connection is over. `lost`: the lists that programs have wait for the next one (§6.9).
    fn leave(&mut self, lost: bool) {
        if lost {
            self.keep();
        } else {
            self.forget(PasteError::Lost);
        }
        self.gen += 1;
        self.outbox = None;
        self.session = None;
        self.who = None;
        self.negotiated = false;
        self.goes_on = false;
        self.clips.clear();
        self.cancelled.clear();
        self.quiet_told.clear();
        for i in (0..self.fetches.len()).rev() {
            // Now, while the session is there whose audit it belongs to. So nothing of it may be complete later
            // either: what no program has read yet is fetched again.
            self.tell_used(i);
            self.fetches[i].queue.clear();
            self.fail(i, PasteError::Lost, None);
        }
        self.wake();
        if self.current.take().is_some() {
            self.events.push(Event::Changed);
        }
    }

    fn keep(&mut self) {
        if self.goes_on && self.who.is_some() {
            let until = Instant::now() + self.bounds.kept_for;
            let lists = self.clips.iter().filter(|(clip, _)| *clip <= CLIP_MASK && !self.cancelled.contains(clip));
            let ready: Vec<KeptListing> = lists
                .filter_map(|(_, s)| {
                    let ListingState::Ready(l) = s else { return None };
                    let offer = self.entry(l)?.offer?;
                    Some(KeptListing { listing: l.clone(), offer, until, asked: false, ask_at: None })
                })
                .collect();
            if !ready.is_empty() {
                self.kept_who = self.who.clone();
                self.kept.extend(ready);
            }
        }
        for k in &mut self.kept {
            k.asked = false;
            k.ask_at = None;
        }
        while self.kept.len() > CLIPS_KEPT || self.kept.iter().map(|k| k.listing.files.len()).sum::<usize>() > self.bounds.files_kept {
            self.drop_kept(0);
        }
    }

    /// Nothing that was kept goes on.
    fn forget(&mut self, why: PasteError) {
        for k in std::mem::take(&mut self.kept) {
            if let Some(e) = self.entry_mut(&k.listing) {
                e.over = Some(why.clone());
            }
        }
        self.kept_who = None;
        self.wake();
    }

    fn drop_kept(&mut self, i: usize) {
        let k = self.kept.remove(i);
        if let Some(e) = self.entry_mut(&k.listing) {
            e.over = Some(PasteError::Lost);
        }
        self.wake();
    }

    /// Asks the host about every list that waits. Only the viewer asks.
    fn ask(&mut self) {
        if self.end != End::Viewer || !self.goes_on {
            return;
        }
        let mut asks = Vec::new();
        for k in self.kept.iter_mut().filter(|k| !k.asked) {
            k.asked = true;
            asks.push(FileMsg::Resume { id: End::Viewer.list_id(k.listing.clip), offer: k.offer, index: 0, offset: 0 });
        }
        asks.into_iter().for_each(|m| self.send(m));
    }

    /// Both sides have the list again, as if the connection had never been away.
    fn go_on(&mut self, i: usize) {
        let l = self.kept.remove(i).listing;
        let (gen, clip) = (self.gen, l.clip);
        if let Some(e) = self.entry_mut(&l) {
            e.gen = gen;
        }
        let at = self.clips.iter().position(|c| c.0 > clip).unwrap_or(self.clips.len());
        self.clips.insert(at, (clip, ListingState::Ready(l)));
        while self.clips.len() > CLIPS_KEPT {
            self.clips.pop_front();
        }
        self.end.log(format_args!("clip {clip} goes on"));
        self.wake();
    }

    /// Ends what has waited too long, and asks again where it is time. When to look again; None: nothing waits.
    fn due(&mut self) -> Option<Instant> {
        let now = Instant::now();
        while let Some(i) = self.kept.iter().position(|k| k.until <= now) {
            self.drop_kept(i);
        }
        for k in self.kept.iter_mut().filter(|k| k.ask_at.is_some_and(|t| t <= now)) {
            k.ask_at = None;
            k.asked = false;
        }
        self.ask();
        let next = self.kept.iter().map(|k| k.ask_at.map_or(k.until, |t| t.min(k.until))).min();
        self.watching = next.is_some();
        next
    }

    fn report(&mut self, clip: u32, e: &PasteError) {
        let recent = self.last_failure.is_some_and(|(c, t)| c == clip && t.elapsed() < FAILURE_NOTICE_EVERY);
        if let (Some(text), false) = (e.notice(self.end), recent) {
            self.last_failure = Some((clip, Instant::now()));
            self.events.push(Event::Failed(text));
        }
    }

    /// Forget a fetch, telling the Mac with `last` unless it knows.
    fn close(&mut self, i: usize, last: impl FnOnce(&Fetch) -> FileMsg) {
        if self.fetches[i].failed.is_none() {
            self.send(last(&self.fetches[i]));
        }
        self.tell_used(i);
        self.fetches.remove(i);
        self.wake(); // a reader may wait for a free slot
    }

    /// The files of it that programs have, once.
    fn tell_used(&mut self, i: usize) {
        let f = &mut self.fetches[i];
        if f.used > 0 {
            let (files, bytes) = (std::mem::take(&mut f.used), std::mem::take(&mut f.used_bytes));
            self.events.push(Event::Pasted { files, bytes, names: std::mem::take(&mut f.names), session: f.session.clone() });
        }
    }

    fn close_done(&mut self, i: usize) {
        self.close(i, |f| FileMsg::Done { id: f.id, files: f.used });
    }

    /// Nothing more comes for a fetch: `e`, once what arrived is read.
    fn fail(&mut self, i: usize, e: PasteError, tell: Option<u8>) {
        if self.fetches[i].failed.is_none() {
            if let Some(reason) = tell {
                let detail = match &e {
                    PasteError::Failed(_, d) => d.clone(),
                    _ => String::new(),
                };
                self.send(FileMsg::Cancel { id: self.fetches[i].id, reason, detail });
            }
            self.fetches[i].failed = Some(e);
        }
        if !self.fetches[i].attached && self.fetches[i].queue.is_empty() {
            self.close(i, |_| unreachable!("failed"));
        }
        self.wake();
    }

    /// Acknowledge what arrived, as far as the read-ahead allows.
    fn ack(&mut self, i: usize) {
        let f = &mut self.fetches[i];
        let acked = f.received.min(f.consumed + READ_AHEAD);
        if f.failed.is_none() && acked > f.acked && (acked == f.received || acked - f.acked >= FILE_CHUNK_MAX as u64 / 4) {
            f.acked = acked;
            let id = f.id;
            self.send(FileMsg::Ack { id, bytes: acked });
        }
    }

    fn end_idle(&mut self) {
        while let Some(i) = self.fetches.iter().position(|f| !f.attached && f.active.elapsed() >= IDLE_FETCH) {
            self.close_done(i);
        }
    }
}

struct Config {
    limits: Limits,
    receive: bool,
}

struct Shared {
    end: End,
    st: Mutex<State>,
    cfg: Mutex<Config>,
    /// Rung when something waits that the thread of `Paste::watch` doesn't know, or when all of this goes.
    bell: Arc<(Mutex<bool>, Condvar)>,
    notify: Box<dyn Fn(Event) + Send + Sync>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        ring(&self.bell);
    }
}

fn ring(bell: &(Mutex<bool>, Condvar)) {
    *bell.0.lock().unwrap() = true;
    bell.1.notify_all();
}

impl Shared {
    /// Runs `f` with the state locked, then delivers its events unlocked.
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut st = self.st.lock().unwrap();
        let r = f(&mut st);
        let events = std::mem::take(&mut st.events);
        drop(st);
        for e in events {
            (self.notify)(e);
        }
        r
    }
}

/// Sends the messages of one connection, and ends idle fetches while there are any.
fn outbox(end: End, rx: mpsc::Receiver<FileMsg>, send: SendFn, sh: Weak<Shared>) {
    loop {
        let fetching = sh.upgrade().is_some_and(|sh| {
            sh.with(|st| {
                st.end_idle();
                !st.fetches.is_empty()
            })
        });
        let m = if fetching {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(m) => m,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            let Ok(m) = rx.recv() else { return };
            m
        };
        if let Err(e) = send(&m, false) {
            end.log(format_args!("send failed: {e}"));
        }
    }
}

/// Removes its waker when dropped.
struct Waking<'a>(&'a Shared, u64);

impl Drop for Waking<'_> {
    fn drop(&mut self) {
        self.0.st.lock().unwrap().wakers.retain(|w| w.0 != self.1);
    }
}

/// Files copied on the Mac, over successive connections.
#[derive(Clone)]
pub struct Paste {
    sh: Arc<Shared>,
}

impl Paste {
    pub fn new(end: End, limits: Limits, receive: bool, notify: impl Fn(Event) + Send + Sync + 'static) -> Paste {
        Paste { sh: Arc::new(Shared { end, st: Mutex::new(State { end, ..State::default() }), cfg: Mutex::new(Config { limits, receive }), bell: Arc::default(), notify: Box::new(notify) }) }
    }

    pub fn end(&self) -> End {
        self.sh.end
    }

    /// The number of this connection, for `ended`.
    pub fn connected(&self, send: SendFn, session: Option<String>) -> u64 {
        let (tx, rx) = mpsc::channel();
        let gen = self.sh.with(|st| {
            if st.outbox.is_some() {
                st.leave(false);
            }
            st.outbox = Some(tx);
            st.session = session;
            st.who = None;
            st.gen
        });
        let (end, sh) = (self.sh.end, Arc::downgrade(&self.sh));
        if let Err(e) = std::thread::Builder::new().name("glide-paste-tx".into()).spawn(move || outbox(end, rx, send, sh)) {
            end.log(format_args!("no sender thread: {e}"));
        }
        gen
    }

    /// Connection `gen` ended. False: another one took its place, or it had ended already, and nothing happens.
    pub fn ended(&self, gen: u64, lost: bool) -> bool {
        let ended = self.sh.with(|st| {
            let its = st.gen == gen && st.outbox.is_some();
            if its {
                st.leave(lost);
            }
            its
        });
        self.watch();
        ended
    }

    /// Who is at the other end, before `set_caps`. What another one left is over.
    pub fn identify(&self, who: Who) {
        self.sh.with(|st| {
            if st.kept_who.as_ref() != Some(&who) {
                st.forget(PasteError::Lost);
            }
            st.who = Some(who);
        });
    }

    /// The connection ended on purpose: every read fails, and nothing goes on.
    pub fn disconnected(&self) {
        self.sh.with(|st| st.leave(false));
    }

    /// The connection was lost. Reads wait for the next one, if the host goes on with pastes.
    pub fn lost(&self) {
        self.sh.with(|st| st.leave(true));
        self.watch();
    }

    /// Something waits for the connection.
    pub fn waits(&self) -> bool {
        !self.sh.st.lock().unwrap().kept.is_empty()
    }

    /// The limits of this connection. A list that is over them doesn't go on.
    pub fn set_limits(&self, limits: Limits) {
        self.sh.cfg.lock().unwrap().limits = limits;
        self.sh.with(|st| {
            let over = |l: &Listing| l.files.len() > limits.max_files as usize || l.total_from(0) > limits.max_total_bytes;
            while let Some(i) = st.kept.iter().position(|k| over(&k.listing)) {
                st.drop_kept(i);
            }
        });
    }

    /// While something waits, a thread ends it in time and asks about it again.
    fn watch(&self) {
        {
            let mut st = self.sh.st.lock().unwrap();
            if st.kept.is_empty() {
                return;
            }
            if std::mem::replace(&mut st.watching, true) {
                drop(st);
                return ring(&self.sh.bell);
            }
        }
        let (sh, bell) = (Arc::downgrade(&self.sh), self.sh.bell.clone());
        let run = move || {
            // It holds on to nothing while it waits.
            while let Some(next) = sh.upgrade().and_then(|sh| sh.with(|st| st.due())) {
                let g = bell.0.lock().unwrap();
                let left = next.saturating_duration_since(Instant::now());
                *bell.1.wait_timeout_while(g, left, |rung| !*rung).unwrap().0 = false;
            }
        };
        if let Err(e) = std::thread::Builder::new().name("glide-paste-wait".into()).spawn(run) {
            self.sh.end.log(format_args!("no thread for what waits: {e}"));
            self.sh.with(|st| {
                st.watching = false;
                st.forget(PasteError::Lost);
            });
        }
    }

    /// What the Mac announced last, as (connection, clip) for `listing`.
    pub fn current(&self) -> Option<(u64, u32)> {
        let st = self.sh.st.lock().unwrap();
        st.current.map(|c| (st.gen, c))
    }

    /// Clipboard sync goes on or off (§5). Off ends every paste and forgets what was announced.
    pub fn switch(&self, on: bool) {
        self.sh.with(|st| {
            st.off = !on;
            if on {
                return;
            }
            // A program that already has the list gets no further file of it.
            st.cancelled.extend(st.clips.drain(..).map(|c| c.0));
            st.forget(PasteError::Cancelled);
            st.quiet_told.clear();
            for i in (0..st.fetches.len()).rev() {
                st.fetches[i].queue.clear();
                st.fail(i, PasteError::Cancelled, Some(status::CANCELLED));
            }
            st.wake();
            if st.current.take().is_some() {
                st.events.push(Event::Changed);
            }
        });
    }

    /// Is `m` for this module (rather than for `files::Service`)?
    pub fn wants(&self, m: &FileMsg) -> bool {
        match m {
            FileMsg::Clip { .. } | FileMsg::ClipListing { .. } => true,
            FileMsg::Chunk { id, .. } | FileMsg::End { id, .. } | FileMsg::Cancel { id, .. } => self.sh.end.is_fetch(*id),
            FileMsg::Resume { id, .. } => self.sh.end == End::Host && End::Host.is_fetch(*id),
            FileMsg::ResumeAt { id, .. } => self.sh.end == End::Viewer && End::Viewer.is_fetch(*id),
            _ => false,
        }
    }

    /// The host's FileCaps on this connection.
    pub fn set_caps(&self, flags: u32) {
        self.sh.with(|st| {
            st.negotiated = flags & st.end.caps_bit() != 0;
            st.goes_on = st.negotiated && flags & FILE_CAPS_PASTE_RESUME != 0;
            if st.goes_on && st.who.is_some() && st.who == st.kept_who {
                st.ask();
            } else {
                // A program that waits is told at once.
                st.forget(PasteError::Lost);
            }
        });
    }

    /// A message from the Mac (receive thread; returns quickly).
    pub fn on_message(&self, m: FileMsg) {
        let receive = self.sh.cfg.lock().unwrap().receive;
        let answer = matches!(m, FileMsg::ResumeAt { .. });
        self.sh.with(|st| match m {
            FileMsg::Resume { id, offer, .. } => {
                // One answer to everything that isn't here, so nobody learns what is.
                let now = Instant::now();
                let found = st.kept.iter().position(|k| st.goes_on && k.until > now && st.end.list_id(k.listing.clip) == id && k.offer == offer);
                let status = if found.is_some() { status::OK } else { status::NOTHING };
                st.send(FileMsg::ResumeAt { id, status, detail: String::new(), index: 0, offset: 0 });
                if let Some(i) = found {
                    st.go_on(i);
                }
            }
            _ if !st.negotiated => {}
            FileMsg::ResumeAt { id, status: said, .. } => {
                let Some(i) = st.kept.iter().position(|k| k.asked && st.end.list_id(k.listing.clip) == id) else { return };
                match said {
                    status::OK => st.go_on(i),
                    status::LATER => st.kept[i].ask_at = Some(Instant::now() + files::ASK_AGAIN),
                    _ => st.drop_kept(i),
                }
            }
            FileMsg::Clip { .. } if st.off => {}
            FileMsg::Clip { clip, items } => {
                if let Some(i) = st.kept.iter().position(|k| k.listing.clip == clip) {
                    st.drop_kept(i);
                }
                let new = (items > 0 && receive).then_some(clip);
                if let Some(c) = new {
                    st.replace(c);
                    st.clips.retain(|k| k.0 != c);
                    st.quiet_told.remove(&c);
                    st.clips.push_back((c, ListingState::New));
                    while st.clips.len() > CLIPS_KEPT {
                        st.clips.pop_front();
                    }
                    st.end_replaced();
                }
                if new.is_some() || st.current.is_some() {
                    st.current = new;
                    st.events.push(Event::Changed);
                }
            }
            FileMsg::ClipListing { clip, status, detail, total_bytes, files } => {
                if let Some(s @ ListingState::Requested(_)) = st.clip(clip) {
                    *s = ListingState::Raw { status, detail, total: total_bytes, files };
                    st.wake();
                }
            }
            FileMsg::Chunk { id, index, offset, data } => {
                let Some(i) = st.fetches.iter().position(|f| f.id == id && f.failed.is_none()) else { return };
                let f = &mut st.fetches[i];
                let size = f.listing.files.get(index as usize).map_or(0, |e| e.0);
                let n = data.len() as u64;
                let in_order = index == f.rx_index && offset == f.rx_offset && n > 0 && data.len() <= FILE_CHUNK_MAX && n <= size - offset.min(size);
                if !in_order || f.received - f.consumed + n > RECEIVE_QUEUE_MAX {
                    let why = if in_order { "flow control ignored" } else { "data out of order" };
                    return st.fail(i, PasteError::Failed(status::PROTOCOL, why.into()), Some(status::PROTOCOL));
                }
                f.rx_offset += n;
                f.received += n;
                f.active = Instant::now();
                f.last_rx = f.active;
                f.patience = READ_TIMEOUT;
                match f.queue.back_mut() {
                    // Together, so tiny chunks don't cost more memory than their data.
                    Some(Piece::Data(last)) if last.len() + data.len() <= FILE_CHUNK_MAX => last.extend_from_slice(&data),
                    _ => f.queue.push_back(Piece::Data(data)),
                }
                st.ack(i);
                st.wake();
            }
            FileMsg::End { id, index, sha256 } => {
                let Some(i) = st.fetches.iter().position(|f| f.id == id && f.failed.is_none()) else { return };
                let f = &mut st.fetches[i];
                if index != f.rx_index || f.listing.files.get(index as usize).map(|e| e.0) != Some(f.rx_offset) {
                    return st.fail(i, PasteError::Failed(status::PROTOCOL, "file end out of order".into()), Some(status::PROTOCOL));
                }
                f.rx_index += 1;
                f.rx_offset = 0;
                f.last_rx = Instant::now();
                f.patience = READ_TIMEOUT;
                f.queue.push_back(Piece::End(sha256));
                st.wake();
            }
            FileMsg::Cancel { id, reason, detail } => {
                if let Some(i) = st.fetches.iter().position(|f| f.id == id) {
                    st.fail(i, PasteError::Failed(reason, detail), None);
                }
            }
            _ => {}
        });
        if answer {
            self.watch();
        }
    }

    fn waking(&self, w: Waker) -> Waking<'_> {
        let mut st = self.sh.st.lock().unwrap();
        st.last_waker += 1;
        let id = st.last_waker;
        st.wakers.push((id, w));
        Waking(&self.sh, id)
    }

    /// The names and sizes of clip `clip` of connection `gen`: the start of a paste. Asks the Mac
    /// the first time and waits for the answer.
    pub fn listing(&self, gen: u64, clip: u32, w: &dyn Waiter) -> Result<Arc<Listing>, PasteError> {
        let _waking = self.waking(w.waker());
        let started = Instant::now();
        loop {
            enum Next {
                Wait,
                Build(u8, String, u64, Vec<FileEntry>, bool),
                Done(Result<Arc<Listing>, PasteError>),
            }
            let next = self.sh.with(|st| {
                let lost = st.gen != gen || st.outbox.is_none();
                let Some(s) = st.clip(clip).filter(|_| !lost) else { return Next::Done(Err(PasteError::Lost)) };
                match s {
                    ListingState::Failed(at, e) if at.elapsed() < FAILURE_KEPT => Next::Done(Err(e.clone())),
                    ListingState::New | ListingState::Failed(..) => {
                        *s = ListingState::Requested(Instant::now());
                        st.send(FileMsg::ClipList { clip });
                        Next::Wait
                    }
                    ListingState::Requested(at) if at.elapsed() >= LISTING_TIMEOUT => {
                        *s = ListingState::Failed(Instant::now(), PasteError::TimedOut);
                        st.report(clip, &PasteError::TimedOut);
                        Next::Done(Err(PasteError::TimedOut))
                    }
                    ListingState::Raw { .. } => {
                        let ListingState::Raw { status, detail, total, files } = std::mem::replace(s, ListingState::Building) else { unreachable!() };
                        Next::Build(status, detail, total, files, st.goes_on)
                    }
                    ListingState::Requested(at) => {
                        let elapsed = at.elapsed();
                        if elapsed >= st.bounds.quiet_after {
                            st.quiet(clip);
                        }
                        Next::Wait
                    }
                    ListingState::Building => Next::Wait,
                    ListingState::Ready(l) => {
                        let l = l.clone();
                        st.cancelled.remove(&clip);
                        Next::Done(Ok(l))
                    }
                }
            });
            match next {
                Next::Done(r) => return r,
                Next::Wait if started.elapsed() > LISTING_TIMEOUT * 2 => return Err(PasteError::TimedOut),
                Next::Wait => w.wait(Duration::from_millis(500).min(self.quiet_after())),
                Next::Build(s, detail, total, files, goes_on) => {
                    let limits = self.sh.cfg.lock().unwrap().limits;
                    let r = if s == status::OK { build_listing(self.sh.end, gen, clip, total, &files, &limits) } else { Err((s, detail.clone())) };
                    let count = files.len() as u32;
                    // Of the message as it came. A long one takes a while: without the lock.
                    let offer = (goes_on && r.is_ok()).then(|| FileMsg::ClipListing { clip, status: s, detail: detail.clone(), total_bytes: total, files }.fingerprint());
                    self.sh.with(|st| {
                        if st.gen != gen {
                            return;
                        }
                        let new = match r {
                            Ok(l) => {
                                self.sh.end.log(format_args!("{} listed {} ({})", self.sh.end.source(), count_files(count), human_bytes(total)));
                                if !detail.is_empty() {
                                    st.events.push(Event::Info(short(&detail)));
                                }
                                ListingState::Ready(Arc::new(l))
                            }
                            Err((s, d)) => {
                                self.sh.end.log(format_args!("can't list the copied files: {}", status::text(s)));
                                let e = PasteError::Failed(s, d);
                                st.report(clip, &e);
                                ListingState::Failed(Instant::now(), e)
                            }
                        };
                        // If it was announced again meanwhile, this is the list of before.
                        if let Some(slot @ ListingState::Building) = st.clip(clip) {
                            let list = if let ListingState::Ready(l) = &new { Some(l.clone()) } else { None };
                            *slot = new;
                            st.lists.retain(|e| e.list.strong_count() > 0);
                            st.lists.extend(list.map(|l| ListEntry { list: Arc::downgrade(&l), clip, gen: l.gen, offer, over: None }));
                        }
                        st.wake();
                    });
                }
            }
        }
    }

    /// The contents of item `item`, or None for a folder or a bad index. Fetches nothing yet.
    pub fn reader(&self, listing: &Arc<Listing>, item: usize) -> Option<Reader> {
        let index = listing.items.get(item)?.file?;
        Some(Reader {
            size: listing.files[index as usize].0,
            p: self.clone(),
            listing: listing.clone(),
            index,
            fetch: None,
            hash: Sha256::new(),
            taken: 0,
            read: 0,
            piece: Vec::new(),
            at: 0,
            held: Vec::new(),
            verified: false,
            failed: None,
        })
    }

    /// Cancel every paste that is running (Ctrl+Alt+Shift+X). Returns whether there was one.
    pub fn cancel_all(&self) -> bool {
        self.sh.with(|st| {
            let any = !st.fetches.is_empty() || !st.kept.is_empty();
            st.forget(PasteError::Cancelled);
            for i in (0..st.fetches.len()).rev() {
                let clip = st.fetches[i].listing.clip;
                st.cancelled.insert(clip);
                st.fetches[i].queue.clear();
                st.fail(i, PasteError::Cancelled, Some(status::CANCELLED));
            }
            any
        })
    }

    /// Pastes that are moving right now (not a paused one, or a program that keeps a file open).
    pub fn progress(&self) -> Vec<Progress> {
        let st = self.sh.st.lock().unwrap();
        st.fetches
            .iter()
            .filter(|f| f.failed.is_none() && f.active.elapsed() < Duration::from_secs(3))
            .map(|f| f.progress)
            .collect()
    }

    pub fn busy(&self) -> bool {
        !self.sh.st.lock().unwrap().fetches.is_empty()
    }

    fn quiet_after(&self) -> Duration {
        self.sh.st.lock().unwrap().bounds.quiet_after
    }
}

// ------------------------------------------------------------------ reading

/// The contents of one pasted file.
pub struct Reader {
    p: Paste,
    listing: Arc<Listing>,
    index: u32,
    size: u64,
    fetch: Option<u32>,
    hash: Sha256,
    /// Bytes taken from the fetch, and handed to the caller.
    taken: u64,
    read: u64,
    /// What `read` hands out next, from `at`.
    piece: Vec<u8>,
    at: usize,
    /// The end of the file, until it is verified.
    held: Vec<u8>,
    verified: bool,
    failed: Option<PasteError>,
}

enum Step {
    /// More of the file.
    Got(Vec<u8>),
    /// That was all of it, and it is what was copied.
    Done,
    /// Nothing yet; when something last arrived, and how long the next may take.
    Wait(Option<Instant>, Duration),
    /// The connection was lost, and the list waits for the next one.
    Away,
    Failed(PasteError),
}

impl Reader {
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Bytes handed out so far.
    pub fn position(&self) -> u64 {
        self.read
    }

    /// Fills `buf`, less only at the end of the file. Waits for the network. After an error, every
    /// further call fails the same way.
    pub fn read(&mut self, buf: &mut [u8], w: &dyn Waiter) -> Result<usize, PasteError> {
        let mut n = self.take_ready(buf);
        if n == buf.len() || self.verified {
            return Ok(n);
        }
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let p = self.p.clone();
        let _waking = p.waking(w.waker());
        let mut since = Instant::now();
        let mut away = None;
        loop {
            let step = self.step();
            if !matches!(step, Step::Away) {
                away = None;
            }
            match step {
                Step::Got(d) => {
                    since = Instant::now();
                    self.hash.update(&d);
                    self.taken += d.len() as u64;
                    if self.taken == self.size {
                        self.held = d;
                        continue;
                    }
                    (self.piece, self.at) = (d, 0);
                }
                Step::Done => (self.piece, self.at) = (std::mem::take(&mut self.held), 0),
                Step::Away => {
                    if w.given_up() {
                        return Err(self.fail(PasteError::Cancelled, None));
                    }
                    let limit = self.p.sh.st.lock().unwrap().bounds.away_timeout;
                    since = Instant::now();
                    if since.duration_since(*away.get_or_insert(since)) >= limit {
                        return Err(self.fail(PasteError::Lost, None));
                    }
                    w.wait(Duration::from_millis(500).min(limit));
                    continue;
                }
                Step::Wait(last_rx, patience) => {
                    if w.given_up() {
                        return Err(self.fail(PasteError::Cancelled, Some(status::CANCELLED)));
                    }
                    let waited = last_rx.unwrap_or(since).max(since).elapsed();
                    if waited >= patience {
                        return Err(self.fail(PasteError::TimedOut, Some(status::CANCELLED)));
                    }
                    let quiet_after = self.p.quiet_after();
                    if waited >= quiet_after {
                        self.p.sh.with(|st| st.quiet(self.listing.clip));
                    }
                    w.wait(Duration::from_millis(500).min(quiet_after));
                    continue;
                }
                Step::Failed(e) => {
                    let tell = (e == PasteError::Verify).then_some(status::VERIFY);
                    return Err(self.fail(e, tell));
                }
            }
            n += self.take_ready(&mut buf[n..]);
            if n == buf.len() || self.verified {
                return Ok(n);
            }
        }
    }

    fn take_ready(&mut self, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.piece.len() - self.at);
        buf[..n].copy_from_slice(&self.piece[self.at..self.at + n]);
        self.at += n;
        self.read += n as u64;
        n
    }

    /// Start over, for a caller that reads a file twice.
    pub fn rewind(&mut self) {
        if self.taken > 0 || self.verified || self.failed.is_some() {
            if let Some(new) = self.p.reader(&self.listing, self.listing.files[self.index as usize].1 as usize) {
                *self = new; // drops the running fetch
            }
        }
    }

    /// The next piece of this file. Whether it is complete is decided here, with the state locked: so the end of
    /// the connection comes before that or after it.
    fn step(&mut self) -> Step {
        let sh = self.p.sh.clone();
        sh.with(|st| -> Step {
            loop {
                let i = match self.fetch {
                    Some(id) => match st.fetches.iter().position(|f| f.id == id) {
                        Some(i) => i,
                        None => return Step::Failed(PasteError::Lost),
                    },
                    None => match st.standing(&self.listing) {
                        Standing::Good => match self.attach(st) {
                            Ok(Some(i)) => i,
                            Ok(None) => return Step::Wait(None, READ_TIMEOUT),
                            Err(e) => return Step::Failed(e),
                        },
                        Standing::Waits => return Step::Away,
                        Standing::Over(e) => return Step::Failed(e),
                    },
                };
                loop {
                    let f = &mut st.fetches[i];
                    let wanted = f.read_index == self.index;
                    match f.queue.pop_front() {
                        Some(Piece::Data(d)) => {
                            f.consumed += d.len() as u64;
                            f.active = Instant::now();
                            f.progress.confirm(f.offset + f.consumed, f.active);
                            st.ack(i);
                            if wanted {
                                return Step::Got(d);
                            }
                        }
                        Some(Piece::End(sha)) => {
                            f.read_index += 1;
                            if !wanted {
                                continue;
                            }
                            if self.taken != self.size || self.hash.finalize_reset()[..] != sha {
                                return Step::Failed(PasteError::Verify);
                            }
                            self.verified = true;
                            self.finished(st);
                            return Step::Done;
                        }
                        None => match f.failed.clone() {
                            Some(PasteError::Lost) => break,
                            Some(e) => return Step::Failed(e),
                            None => return Step::Wait(Some(f.last_rx), f.patience),
                        },
                    }
                }
                // Its connection is gone. The file goes on with a new one, or it doesn't.
                st.close(i, |_| unreachable!("failed"));
                self.fetch = None;
            }
        })
    }

    /// Take over the fetch that comes to this file next, or start one, from the byte that is missing. None: too
    /// many are open.
    fn attach(&mut self, st: &mut State) -> Result<Option<usize>, PasteError> {
        let l = &self.listing;
        let skipped = |f: &Fetch| l.files[f.read_index as usize..self.index as usize].iter().map(|e| e.0).sum::<u64>();
        let usable = |f: &Fetch| self.taken == 0 && !f.attached && f.is_of(l) && f.read_index <= self.index && skipped(f) <= SKIP_MAX;
        let found = (0..st.fetches.len()).filter(|&i| usable(&st.fetches[i])).max_by_key(|&i| st.fetches[i].read_index);
        let i = match found {
            Some(i) => i,
            None => {
                if st.cancelled.contains(&l.clip) {
                    return Err(PasteError::Cancelled);
                }
                // The files another fetch of this paste would bring next were skipped.
                while let Some(i) = st.fetches.iter().position(|f| !f.attached && f.is_of(l) && f.read_index < self.index) {
                    st.close_done(i);
                }
                // (One that a lost connection left, whose program doesn't read just now, holds nothing.)
                if st.fetches.iter().filter(|f| f.failed.is_none() || !f.queue.is_empty()).count() >= MAX_FETCHES {
                    let Some(i) = (0..st.fetches.len()).filter(|&i| !st.fetches[i].attached).min_by_key(|&i| st.fetches[i].active) else {
                        return Ok(None);
                    };
                    st.close_done(i);
                }
                let next = st.last_fetch.wrapping_add(1);
                st.last_fetch = if st.end.is_fetch(next) { next } else { st.end.id_bits() | 1 };
                let id = st.last_fetch;
                st.send(FileMsg::ClipFetch { id, clip: l.clip, first: self.index, offset: self.taken });
                let now = Instant::now();
                st.fetches.push(Fetch {
                    id,
                    listing: l.clone(),
                    progress: Progress::new(true, l.files.len() as u32 - self.index, self.taken, l.total_from(self.index)),
                    offset: self.taken,
                    rx_index: self.index,
                    rx_offset: self.taken,
                    queue: VecDeque::new(),
                    read_index: self.index,
                    received: 0,
                    consumed: 0,
                    acked: 0,
                    attached: false,
                    failed: None,
                    active: now,
                    last_rx: now,
                    patience: READ_TIMEOUT + Duration::from_secs(self.taken / REREAD_RATE),
                    used: 0,
                    used_bytes: 0,
                    names: Vec::new(),
                    session: st.session.clone(),
                });
                st.fetches.len() - 1
            }
        };
        st.fetches[i].attached = true;
        self.fetch = Some(st.fetches[i].id);
        Ok(Some(i))
    }

    /// The file is complete: leave the fetch to the next file, or end it after the last one.
    fn finished(&mut self, st: &mut State) {
        let Some(id) = self.fetch.take() else { return };
        let item = &self.listing.items[self.listing.files[self.index as usize].1 as usize];
        let top = item.name.split('\\').next().unwrap_or_default();
        let Some(i) = st.fetches.iter().position(|f| f.id == id) else { return };
        let f = &mut st.fetches[i];
        f.used += 1;
        f.used_bytes += self.size;
        if f.names.last().map(String::as_str) != Some(top) {
            f.names.push(top.into());
        }
        f.attached = false;
        f.active = Instant::now();
        if f.read_index as usize == f.listing.files.len() || (f.failed.is_some() && f.queue.is_empty()) {
            st.close_done(i);
        }
        st.end_replaced();
    }

    fn fail(&mut self, e: PasteError, tell: Option<u8>) -> PasteError {
        self.p.sh.end.log(format_args!("file {} of clip {} failed: {}", self.index, self.listing.clip, e.for_log()));
        let id = self.fetch.take();
        self.p.sh.with(|st| {
            st.report(self.listing.clip, &e);
            if let Some(i) = st.fetches.iter().position(|f| Some(f.id) == id) {
                let reason = tell.unwrap_or(status::CANCELLED);
                st.close(i, |f| FileMsg::Cancel { id: f.id, reason, detail: String::new() });
            }
        });
        self.held = Vec::new();
        self.failed = Some(e.clone());
        e
    }
}

impl Drop for Reader {
    /// Closed before the end: the user cancelled in Explorer, or it couldn't write the file.
    fn drop(&mut self) {
        let Some(id) = self.fetch.take() else { return };
        self.p.sh.with(|st| {
            if let Some(i) = st.fetches.iter().position(|f| f.id == id) {
                st.close(i, |f| FileMsg::Cancel { id: f.id, reason: status::CANCELLED, detail: String::new() });
            }
        });
    }
}

/// A `Waiter` for ordinary threads.
#[derive(Default)]
pub struct ThreadWaiter(Arc<(Mutex<bool>, Condvar)>);

impl ThreadWaiter {
    pub fn new() -> Self {
        ThreadWaiter::default()
    }
}

impl Waiter for ThreadWaiter {
    fn waker(&self) -> Waker {
        let s = self.0.clone();
        Arc::new(move || {
            *s.0.lock().unwrap() = true;
            s.1.notify_all();
        })
    }
    fn wait(&self, timeout: Duration) {
        let g = self.0 .0.lock().unwrap();
        *self.0 .1.wait_timeout_while(g, timeout, |set| !*set).unwrap().0 = false;
    }
}

#[cfg(test)]
pub(crate) mod fuzz;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::protocol::{FILE_CAPS_SEND, FILE_SEND_WINDOW};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn entry(path: &str, size: usize) -> FileEntry {
        FileEntry { path: path.into(), size: size as u64, mtime_ms: 1_700_000_000_000 }
    }

    pub(crate) fn contents(seed: usize, size: usize) -> Vec<u8> {
        (0..size).map(|i| ((i * 31) ^ (i >> 8) ^ (seed * 101)) as u8).collect()
    }

    /// What the fake Mac does wrong.
    #[derive(Clone, Copy, PartialEq)]
    pub(crate) enum Fault {
        None,
        /// Wrong SHA-256 for file `.0`.
        Corrupt(u32),
        /// File `.0` changed: cancel before its data, or after all of it.
        ChangedBefore(u32),
        ChangedAfter(u32),
        /// Stop sending in the middle of file `.0`.
        Stall(u32),
        IgnoreWindow,
        SkipBytes,
    }

    struct Mac {
        paste: Paste,
        rx: mpsc::Receiver<FileMsg>,
        files: Vec<(String, Vec<u8>)>,
        fault: Fault,
        log: Arc<Mutex<Vec<FileMsg>>>,
        max_unacked: Arc<Mutex<u64>>,
    }

    pub(crate) struct Rig {
        pub(crate) paste: Paste,
        pub(crate) events: Arc<Mutex<Vec<Event>>>,
        log: Arc<Mutex<Vec<FileMsg>>>,
        max_unacked: Arc<Mutex<u64>>,
    }

    pub(crate) fn rig(files: &[(&str, usize)], fault: Fault) -> Rig {
        let events: Arc<Mutex<Vec<Event>>> = Arc::default();
        let ev = events.clone();
        let paste = Paste::new(End::Viewer, Limits::default(), true, move |e| ev.lock().unwrap().push(e));
        let (tx, rx) = mpsc::channel();
        paste.connected(Arc::new(move |m: &FileMsg, bulk| {
            assert!(!bulk);
            tx.send(m.clone()).map_err(std::io::Error::other)
        }), Some("ses_1".into()));
        paste.set_caps(FILE_CAPS_SEND | FILE_CAPS_CLIP);
        let (log, max_unacked): (Arc<Mutex<Vec<FileMsg>>>, Arc<Mutex<u64>>) = Default::default();
        let mac = Mac {
            paste: paste.clone(),
            rx,
            files: files.iter().enumerate().map(|(i, (n, s))| (n.to_string(), contents(i, *s))).collect(),
            fault,
            log: log.clone(),
            max_unacked: max_unacked.clone(),
        };
        std::thread::spawn(move || mac.run());
        paste.on_message(FileMsg::Clip { clip: 1, items: 1 });
        Rig { paste, events, log, max_unacked }
    }

    struct Out {
        id: u32,
        index: usize,
        offset: usize,
        sent: u64,
        acked: u64,
    }

    impl Mac {
        fn run(self) {
            let mut outs: Vec<Out> = Vec::new();
            loop {
                // Send whatever the windows allow, one message per fetch in turn.
                let mut sent = false;
                outs.retain_mut(|o| {
                    let before = (o.index, o.offset);
                    let keep = self.send_one(o);
                    sent |= !keep || (o.index, o.offset) != before;
                    keep
                });
                let m = if sent {
                    match self.rx.try_recv() {
                        Ok(m) => m,
                        Err(mpsc::TryRecvError::Empty) => continue,
                        Err(_) => return,
                    }
                } else {
                    let Ok(m) = self.rx.recv() else { return };
                    m
                };
                self.log.lock().unwrap().push(m.clone());
                match m {
                    FileMsg::ClipList { clip } => self.paste.on_message(FileMsg::ClipListing {
                        clip,
                        status: 0,
                        detail: String::new(),
                        total_bytes: self.files.iter().map(|f| f.1.len() as u64).sum(),
                        files: self.files.iter().map(|f| entry(&f.0, f.1.len())).collect(),
                    }),
                    FileMsg::ClipFetch { id, first, .. } => outs.push(Out { id, index: first as usize, offset: 0, sent: 0, acked: 0 }),
                    FileMsg::Ack { id, bytes } => {
                        for o in outs.iter_mut().filter(|o| o.id == id) {
                            assert!(bytes > o.acked && bytes <= o.sent, "ack {bytes} after {} of {}", o.acked, o.sent);
                            o.acked = bytes;
                        }
                    }
                    FileMsg::Done { id, .. } | FileMsg::Cancel { id, .. } => outs.retain(|o| o.id != id),
                    m => panic!("the viewer sent {m:?}"),
                }
            }
        }

        /// False: this fetch is over.
        fn send_one(&self, o: &mut Out) -> bool {
            let Some((_, data)) = self.files.get(o.index) else { return true };
            let (id, index) = (o.id, o.index as u32);
            let changed = |detail: &str| {
                self.paste.on_message(FileMsg::Cancel { id, reason: status::SOURCE_CHANGED, detail: detail.into() });
                false
            };
            if self.fault == Fault::ChangedBefore(index) || (self.fault == Fault::ChangedAfter(index) && o.offset == data.len()) {
                return changed("x.txt");
            }
            if self.fault == Fault::Stall(index) && o.offset > 0 {
                return true;
            }
            if o.offset == data.len() {
                let mut sha: [u8; 32] = Sha256::digest(data).into();
                if self.fault == Fault::Corrupt(index) {
                    sha[0] ^= 1;
                }
                self.paste.on_message(FileMsg::End { id, index, sha256: sha });
                (o.index, o.offset) = (o.index + 1, 0);
                return true;
            }
            let n = (data.len() - o.offset).min(FILE_CHUNK_MAX);
            let mut m = self.max_unacked.lock().unwrap();
            if o.sent + n as u64 - o.acked > FILE_SEND_WINDOW && self.fault != Fault::IgnoreWindow {
                return true;
            }
            *m = (*m).max(o.sent + n as u64 - o.acked);
            drop(m);
            let gap = (self.fault == Fault::SkipBytes && o.offset > 0) as u64;
            self.paste.on_message(FileMsg::Chunk { id, index, offset: o.offset as u64 + gap, data: data[o.offset..o.offset + n].to_vec() });
            o.offset += n;
            o.sent += n as u64;
            true
        }
    }

    impl Rig {
        fn list(&self) -> Result<Arc<Listing>, PasteError> {
            let (gen, clip) = self.paste.current().ok_or(PasteError::Lost)?;
            self.paste.listing(gen, clip, &ThreadWaiter::new())
        }
        fn reader(&self, l: &Arc<Listing>, name: &str) -> Reader {
            self.paste.reader(l, l.items.iter().position(|i| i.name == name).unwrap()).unwrap()
        }
        fn sent(&self, f: impl Fn(&FileMsg) -> bool) -> usize {
            self.log.lock().unwrap().iter().filter(|m| f(m)).count()
        }
        pub(crate) fn fetches(&self) -> usize {
            self.sent(|m| matches!(m, FileMsg::ClipFetch { .. }))
        }
        /// Waits until the Mac got such a message.
        fn await_sent(&self, f: impl Fn(&FileMsg) -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            while self.sent(&f) == 0 {
                assert!(Instant::now() < end, "not sent; the Mac got {:?}", self.log.lock().unwrap());
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        fn failures(&self) -> Vec<String> {
            self.events.lock().unwrap().iter().filter_map(|e| if let Event::Failed(m) = e { Some(m.clone()) } else { None }).collect()
        }
        fn pasted(&self) -> Vec<(u32, u64, Vec<String>)> {
            let ev = self.events.lock().unwrap();
            let of = |e: &Event| {
                let Event::Pasted { files, bytes, names, session } = e else { return None };
                assert_eq!(session.as_deref(), Some("ses_1"), "the session it was fetched in");
                Some((*files, *bytes, names.clone()))
            };
            ev.iter().filter_map(of).collect()
        }
    }

    /// Everything until the end of the file or an error, in reads of `step` bytes.
    fn read_all(r: &mut Reader, step: usize) -> (Vec<u8>, Result<(), PasteError>) {
        let w = ThreadWaiter::new();
        let (mut out, mut buf) = (Vec::new(), vec![0u8; step]);
        loop {
            match r.read(&mut buf, &w) {
                Ok(0) => return (out, Ok(())),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) => return (out, Err(e)),
            }
        }
    }

    /// Part of `files::tests::no_log_names_a_file`.
    #[test]
    #[ignore = "no_log_names_a_file runs it"]
    fn telltale_pastes() {
        let name = format!("{}.txt", crate::files::tests::TELLTALE);
        for fault in [Fault::None, Fault::Corrupt(0), Fault::ChangedBefore(0)] {
            let r = rig(&[(&name, 5)], fault);
            let l = r.list().unwrap();
            let (_, read) = read_all(&mut r.reader(&l, &name), 100);
            assert_eq!(read.is_ok(), fault == Fault::None, "{read:?}");
        }
    }

    #[test]
    fn the_log_has_no_file_names() {
        let e = PasteError::Failed(status::SOURCE_CHANGED, "Secret plan.txt".into());
        assert!(e.notice(End::Viewer).unwrap().contains("Secret plan.txt"));
        assert_eq!(e.for_log(), status::text(status::SOURCE_CHANGED));
        assert_eq!(PasteError::Lost.for_log(), "Lost");
    }

    const EXPLORER: Caller = Caller { process: 7, thread: 1 };

    /// A paste from window `window` of Explorer that asks for the descriptor on thread `thread`.
    fn announced(p: &mut Pastes, thread: u32, window: isize) -> Caller {
        let by = Caller { thread, ..EXPLORER };
        p.start(EXPLORER, window);
        assert!(p.asked(by, window));
        by
    }

    #[test]
    fn only_copied_files_are_marked() {
        let mut p = Pastes::default();
        let a = announced(&mut p, 10, 500);
        p.reading(a, 0);
        assert!(p.wants_mark(a, 0));
        assert!(!p.wants_mark(a, 1), "the user kept their own file");
        p.failed(a, 0);
        assert!(!p.wants_mark(a, 0), "its read failed");
        p.reading(a, 0);
        assert!(p.wants_mark(a, 0), "a retry");
        // Another paste of the same files doesn't change that.
        let b = announced(&mut p, 11, 501);
        assert!(p.wants_mark(a, 0) && !p.wants_mark(b, 0));
        p.end(b);
        assert!(p.any() && p.wants_mark(a, 0));
        p.end(a);
        assert!(!p.any());
    }

    #[test]
    fn marks_are_left_out_only_for_the_paste_that_cant_store_them() {
        let mut p = Pastes::default();
        let other = Caller { process: 8, thread: 80 };
        assert!(!p.asked(other, 500), "a program that doesn't say it pastes");
        let a = announced(&mut p, 10, 500);
        p.unmarkable(a);
        p.reading(a, 0);
        assert!(!p.wants_mark(a, 0));
        // Meanwhile: that program, and a paste to another drive.
        assert!(!p.asked(other, 500));
        p.unmarkable(other);
        p.reading(other, 0);
        assert!(p.wants_mark(other, 0) && p.wants_mark(other, 1));
        let b = announced(&mut p, 11, 501);
        p.reading(b, 0);
        assert!(p.wants_mark(b, 0) && !p.wants_mark(a, 0));
        p.end(a);
        p.end(b);
        assert!(p.wants_mark(a, 0), "over: whoever asks now is unknown");
    }

    #[test]
    fn the_window_must_be_the_one_the_paste_started_in() {
        let mut p = Pastes::default();
        let by = Caller { thread: 10, ..EXPLORER };
        p.start(EXPLORER, 500);
        assert!(!p.asked(by, 501), "the user switched windows");
        p.end(by);
        p.start(EXPLORER, 0);
        assert!(!p.asked(by, 0), "another program was in front");
        p.end(by);
        // A program that reads the names in between doesn't take the place of the paste.
        p.start(EXPLORER, 500);
        assert!(!p.asked(Caller { process: 8, thread: 80 }, 500));
        assert!(p.asked(by, 500));
        p.end(by);
        // Two at once: which of them asks isn't known, nor then where it goes.
        let second = Caller { thread: 11, ..EXPLORER };
        p.start(EXPLORER, 500);
        p.start(EXPLORER, 501);
        assert!(!p.asked(second, 501) && !p.asked(by, 501));
        p.end(by);
        p.end(second);
        // Started, never asked.
        p.start(EXPLORER, 500);
        p.end(EXPLORER);
        assert!(!p.any());
        // Nobody knows who calls: every mark.
        p.start(Caller::default(), 500);
        assert!(!p.asked(Caller::default(), 500) && p.wants_mark(Caller::default(), 0));
    }

    #[test]
    fn pastes_files_in_one_stream() {
        let files = [("Photos/a.jpg", 700_000), ("Photos/2024/empty", 0), ("Photos/2024/b.jpg", 5), ("c.bin", 3_000_000)];
        let r = rig(&files, Fault::None);
        let l = r.list().unwrap();
        let names: Vec<(&str, bool)> = l.items.iter().map(|i| (i.name.as_str(), i.file.is_none())).collect();
        assert_eq!(
            names,
            [("Photos", true), (r"Photos\a.jpg", false), (r"Photos\2024", true), (r"Photos\2024\empty", false), (r"Photos\2024\b.jpg", false), ("c.bin", false)]
        );
        assert_eq!(r.fetches(), 0, "a listing fetches nothing");
        for (i, (name, size)) in files.iter().enumerate() {
            let mut rd = r.reader(&l, &name.replace('/', "\\"));
            assert_eq!(rd.size(), *size as u64);
            // Every odd file in small reads.
            let (got, end) = read_all(&mut rd, if i % 2 == 0 { 1 << 20 } else { 777 });
            assert_eq!(end, Ok(()));
            assert!(got == contents(i, *size), "{name}");
            assert_eq!(rd.position(), *size as u64);
        }
        r.await_sent(|m| matches!(m, FileMsg::Done { files: 4, .. }));
        assert_eq!(r.fetches(), 1, "one round trip for all files");
        assert_eq!(r.pasted(), [(4, 3_700_005, vec!["Photos".to_string(), "c.bin".to_string()])]);
        assert!(!r.paste.busy() && r.failures().is_empty());
        assert_eq!(r.sent(|m| matches!(m, FileMsg::ClipList { .. })), 1, "the listing is asked for once");
    }

    #[test]
    fn nothing_is_fetched_before_the_first_read() {
        let r = rig(&[("a", 100)], Fault::None);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(r.log.lock().unwrap().len(), 0, "copying alone asks for nothing");
        let l = r.list().unwrap();
        let rd = r.reader(&l, "a");
        let _ = file_group_descriptor(&l);
        drop(rd);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(r.sent(|m| !matches!(m, FileMsg::ClipList { .. })), 0, "opening a file asks for nothing");
        assert!(r.paste.reader(&l, 5).is_none());
    }

    #[test]
    fn a_slow_program_holds_the_mac_back() {
        let r = rig(&[("big", 20_000_000)], Fault::None);
        let l = r.list().unwrap();
        let mut rd = r.reader(&l, "big");
        let mut first = [0u8; 1000];
        rd.read(&mut first, &ThreadWaiter::new()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let buffered = {
            let st = r.paste.sh.st.lock().unwrap();
            st.fetches[0].received - st.fetches[0].consumed
        };
        assert!(buffered >= READ_AHEAD, "reads ahead: {buffered}");
        assert!(buffered <= READ_AHEAD + FILE_SEND_WINDOW, "the rest waits on the Mac: {buffered}");
        let (rest, end) = read_all(&mut rd, 300_000);
        assert_eq!(end, Ok(()));
        assert!([&first[..], &rest].concat() == contents(0, 20_000_000));
        assert!(*r.max_unacked.lock().unwrap() <= FILE_SEND_WINDOW);
    }

    /// The bytes handed out never reach the full size unless the file is verified.
    fn fails_short(fault: Fault, size: usize, want: PasteError) -> Rig {
        let r = rig(&[("ok.txt", 10), ("x.txt", size), ("later.txt", 10)], fault);
        let l = r.list().unwrap();
        assert_eq!(read_all(&mut r.reader(&l, "ok.txt"), 4096).1, Ok(()));
        let mut rd = r.reader(&l, "x.txt");
        let (got, end) = read_all(&mut rd, 4096);
        assert_eq!(end, Err(want.clone()));
        assert!(got.len() < size, "{} of {size} bytes handed out", got.len());
        assert_eq!(rd.read(&mut [0; 10], &ThreadWaiter::new()), Err(want), "stays failed");
        r
    }

    #[test]
    fn failed_files_never_look_complete() {
        for size in [1, 100, 300_000, 1_000_000] {
            let r = fails_short(Fault::Corrupt(1), size, PasteError::Verify);
            r.await_sent(|m| matches!(m, FileMsg::Cancel { reason: status::VERIFY, .. }));
            assert_eq!(r.failures(), ["Paste stopped: a file arrived damaged"]);
            let changed = PasteError::Failed(status::SOURCE_CHANGED, "x.txt".into());
            for f in [Fault::ChangedBefore(1), Fault::ChangedAfter(1)] {
                let r = fails_short(f, size, changed.clone());
                assert_eq!(r.failures(), ["Paste stopped: “x.txt” changed on the other computer since it was copied. Copy it again."]);
                assert_eq!(r.sent(|m| matches!(m, FileMsg::Cancel { .. })), 0, "the Mac knows already");
                // Explorer's Skip: the other files still arrive.
                let l = r.list().unwrap();
                assert_eq!(read_all(&mut r.reader(&l, "later.txt"), 4096), (contents(2, 10), Ok(())));
            }
        }
        let r = fails_short(Fault::SkipBytes, 900_000, PasteError::Failed(status::PROTOCOL, "data out of order".into()));
        r.await_sent(|m| matches!(m, FileMsg::Cancel { reason: status::PROTOCOL, .. }));
    }

    #[test]
    fn memory_is_bounded_against_a_host_that_ignores_the_window() {
        let r = rig(&[("big", 30_000_000)], Fault::IgnoreWindow);
        let l = r.list().unwrap();
        let mut rd = r.reader(&l, "big");
        rd.read(&mut [0; 10], &ThreadWaiter::new()).unwrap();
        r.await_sent(|m| matches!(m, FileMsg::Cancel { reason: status::PROTOCOL, .. }));
        let (got, end) = read_all(&mut rd, 1 << 20);
        assert_eq!(end, Err(PasteError::Failed(status::PROTOCOL, "flow control ignored".into())));
        assert!(got.len() as u64 <= RECEIVE_QUEUE_MAX + FILE_CHUNK_MAX as u64);
    }

    /// A paste that outlives its connection is recorded for the session it belongs to.
    #[test]
    fn a_cut_paste_is_recorded_for_its_session() {
        let r = rig(&[("a", 10), ("b", 1_000_000)], Fault::None);
        let l = r.list().unwrap();
        assert_eq!(read_all(&mut r.reader(&l, "a"), 100).1, Ok(()));
        let mut rd = r.reader(&l, "b");
        rd.read(&mut [0; 100], &ThreadWaiter::new()).unwrap();
        r.paste.connected(Arc::new(|_, _| Ok(())), Some("ses_2".into()));
        drop(rd);
        assert_eq!(r.pasted(), [(1, 10, vec!["a".to_string()])]);
    }

    #[test]
    fn a_lost_connection_ends_the_paste() {
        let r = rig(&[("a", 1_000_000), ("b", 10)], Fault::Stall(0));
        let l = r.list().unwrap();
        let mut rd = r.reader(&l, "a");
        let p = r.paste.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            p.disconnected();
        });
        let (got, end) = read_all(&mut rd, 1000);
        assert_eq!(end, Err(PasteError::Lost));
        assert!(got.len() < 1_000_000);
        t.join().unwrap();
        // The next file fails at once, with no second notification.
        assert_eq!(read_all(&mut r.reader(&l, "b"), 10).1, Err(PasteError::Lost));
        assert_eq!(r.failures(), ["Paste stopped: the connection to the other computer ended"]);
        assert_eq!(r.paste.current(), None);
        assert!(!r.paste.busy());
        // A clip of the old connection stays dead on the next one.
        r.paste.connected(Arc::new(|_, _| Ok(())), None);
        r.paste.set_caps(FILE_CAPS_CLIP);
        assert_eq!(read_all(&mut r.reader(&l, "b"), 10).1, Err(PasteError::Lost));
        assert_eq!(r.paste.listing(l.gen, 1, &ThreadWaiter::new()), Err(PasteError::Lost));
    }

    #[test]
    fn cancel_in_explorer_and_in_glide() {
        let r = rig(&[("a", 5_000_000), ("b", 10)], Fault::None);
        let l = r.list().unwrap();
        // Explorer: closes the file early.
        let mut rd = r.reader(&l, "a");
        rd.read(&mut [0; 100], &ThreadWaiter::new()).unwrap();
        assert!(r.paste.busy());
        assert_eq!(r.paste.progress()[0].total, 5_000_010);
        drop(rd);
        r.await_sent(|m| matches!(m, FileMsg::Cancel { reason: status::CANCELLED, .. }));
        assert!(!r.paste.busy());
        assert!(!r.paste.cancel_all());
        // Glide: the running file and the rest of that paste fail; pasting again works.
        let mut rd = r.reader(&l, "a");
        rd.read(&mut [0; 100], &ThreadWaiter::new()).unwrap();
        assert!(r.paste.cancel_all());
        assert_eq!(read_all(&mut rd, 100).1, Err(PasteError::Cancelled));
        assert_eq!(read_all(&mut r.reader(&l, "b"), 100).1, Err(PasteError::Cancelled));
        assert!(r.failures().is_empty(), "no error for what the user asked for");
        let l = r.list().unwrap();
        assert_eq!(read_all(&mut r.reader(&l, "b"), 100), (contents(1, 10), Ok(())));
    }

    #[test]
    fn skipped_and_reread_files() {
        let r = rig(&[("a", 10), ("small", 50_000), ("b", 10), ("large", 4_000_000), ("c", 10)], Fault::None);
        let l = r.list().unwrap();
        assert_eq!(read_all(&mut r.reader(&l, "a"), 100).1, Ok(()));
        assert_eq!(read_all(&mut r.reader(&l, "b"), 100), (contents(2, 10), Ok(())));
        assert_eq!(r.fetches(), 1, "a small skipped file is read over");
        assert_eq!(read_all(&mut r.reader(&l, "c"), 100), (contents(4, 10), Ok(())));
        assert_eq!(r.fetches(), 2, "a large one isn't");
        r.await_sent(|m| matches!(m, FileMsg::Done { files: 2, .. }));
        // Twice, and out of order.
        let mut rd = r.reader(&l, "small");
        for _ in 0..2 {
            assert_eq!(read_all(&mut rd, 999), (contents(1, 50_000), Ok(())));
            rd.rewind();
            assert_eq!(rd.position(), 0);
        }
    }

    #[test]
    fn parallel_readers_share_the_slots() {
        let names: Vec<String> = (0..12).map(|i| format!("f{i}")).collect();
        let files: Vec<(&str, usize)> = names.iter().map(|n| (n.as_str(), 600_000)).collect();
        let r = rig(&files, Fault::None);
        let l = r.list().unwrap();
        let most = AtomicU32::new(0);
        std::thread::scope(|s| {
            for (i, n) in names.iter().enumerate() {
                let (r, l, most) = (&r, &l, &most);
                s.spawn(move || {
                    let mut rd = r.reader(l, n);
                    let (w, mut got, mut buf) = (ThreadWaiter::new(), Vec::new(), vec![0; 100_000]);
                    loop {
                        let n = rd.read(&mut buf, &w).unwrap();
                        most.fetch_max(r.paste.sh.st.lock().unwrap().fetches.len() as u32, Ordering::Relaxed);
                        if n == 0 {
                            break;
                        }
                        got.extend_from_slice(&buf[..n]);
                    }
                    assert!(got == contents(i, 600_000));
                });
            }
        });
        assert!(most.load(Ordering::Relaxed) as usize <= MAX_FETCHES);
    }

    #[test]
    fn an_unused_fetch_is_ended() {
        let r = rig(&[("a", 10), ("b", 10)], Fault::None);
        let l = r.list().unwrap();
        assert_eq!(read_all(&mut r.reader(&l, "a"), 100).1, Ok(()));
        assert!(r.paste.busy(), "kept for the next file");
        // "b" is sent ahead, and its arrival counts as activity: only then is nothing left to come.
        r.await_sent(|m| matches!(m, FileMsg::Ack { bytes: 20, .. }));
        r.paste.sh.st.lock().unwrap().fetches[0].active -= IDLE_FETCH;
        r.await_sent(|m| matches!(m, FileMsg::Done { files: 1, .. }));
        assert_eq!(r.pasted(), [(1, 10, vec!["a".to_string()])]);
    }

    #[test]
    fn announcements() {
        let events: Arc<Mutex<Vec<Event>>> = Arc::default();
        let ev = events.clone();
        let p = Paste::new(End::Viewer, Limits::default(), true, move |e| ev.lock().unwrap().push(e));
        let changes = || events.lock().unwrap().drain(..).filter(|e| *e == Event::Changed).count();
        let clip = |clip, items| p.on_message(FileMsg::Clip { clip, items });
        p.connected(Arc::new(|_, _| Ok(())), None);
        clip(1, 2);
        assert_eq!((p.current(), changes()), (None, 0), "not negotiated");
        p.set_caps(FILE_CAPS_CLIP);
        clip(1, 2);
        let gen = p.current().unwrap().0;
        assert_eq!((p.current(), changes()), (Some((gen, 1)), 1));
        clip(2, 1);
        assert_eq!((p.current(), changes()), (Some((gen, 2)), 1));
        clip(3, 0);
        assert_eq!((p.current(), changes()), (None, 1));
        clip(4, 0);
        assert_eq!(changes(), 0, "nothing to withdraw");
        clip(5, 1);
        p.switch(false);
        assert_eq!((p.current(), changes()), (None, 2));
        p.switch(true);
        clip(6, 1);
        p.disconnected();
        assert_eq!((p.current(), changes()), (None, 2));
        // Receiving switched off.
        let p = Paste::new(End::Viewer, Limits::default(), false, |_| {});
        p.connected(Arc::new(|_, _| Ok(())), None);
        p.set_caps(FILE_CAPS_CLIP);
        p.on_message(FileMsg::Clip { clip: 1, items: 1 });
        assert_eq!(p.current(), None);
    }

    #[test]
    fn a_failed_listing_is_told_once() {
        let events: Arc<Mutex<Vec<Event>>> = Arc::default();
        let ev = events.clone();
        let p = Paste::new(End::Viewer, Limits::default(), true, move |e| ev.lock().unwrap().push(e));
        let slot: Arc<Mutex<Option<Paste>>> = Arc::new(Mutex::new(Some(p.clone())));
        let asked = Arc::new(AtomicU32::new(0));
        let (s2, a2) = (slot.clone(), asked.clone());
        p.connected(Arc::new(move |m, _| {
            let FileMsg::ClipList { clip } = m else { panic!("{m:?}") };
            a2.fetch_add(1, Ordering::Relaxed);
            let reply = FileMsg::ClipListing { clip: *clip, status: status::NOTHING, detail: "The copied files\nare gone".into(), total_bytes: 0, files: vec![] };
            s2.lock().unwrap().as_ref().unwrap().on_message(reply);
            Ok(())
        }), None);
        p.set_caps(FILE_CAPS_CLIP);
        p.on_message(FileMsg::Clip { clip: 9, items: 1 });
        let (gen, clip) = p.current().unwrap();
        for _ in 0..3 {
            assert!(matches!(p.listing(gen, clip, &ThreadWaiter::new()), Err(PasteError::Failed(status::NOTHING, _))));
        }
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        let failed: Vec<Event> = events.lock().unwrap().iter().filter(|e| matches!(e, Event::Failed(_))).cloned().collect();
        assert_eq!(failed, [Event::Failed("Can't paste from the other computer: The copied filesare gone".into())]);
        assert!(p.listing(gen, 8, &ThreadWaiter::new()).is_err(), "never announced");
        slot.lock().unwrap().take();
    }

    fn build(paths: &[&str]) -> Result<Vec<String>, Fail> {
        let e: Vec<FileEntry> = paths.iter().map(|p| entry(p, 1)).collect();
        let l = build_listing(End::Viewer, 1, 1, e.len() as u64, &e, &Limits::default())?;
        for (i, (_, item)) in l.files.iter().enumerate() {
            assert_eq!(l.items[*item as usize].file, Some(i as u32));
        }
        Ok(l.items.into_iter().map(|i| i.name + if i.file.is_none() { "\\" } else { "" }).collect())
    }

    #[test]
    fn listed_names_are_safe_inert_and_unique() {
        assert_eq!(
            build(&["D/con.txt", "D/x:y", "D/link.lnk", "D/desktop.ini", "a.{20D04FE0-3AEA-1069-A2D8-08002B30309D}/z"]).unwrap(),
            [r"D\", r"D\_con.txt", r"D\x_y", r"D\link.lnk.txt", r"D\desktop.ini.txt", r"a.{20D04FE0-3AEA-1069-A2D8-08002B30309D}_\", r"a.{20D04FE0-3AEA-1069-A2D8-08002B30309D}_\z"]
        );
        // Equal once sanitized, and on Windows.
        assert_eq!(build(&["aa:b", "aa?b", "AA_B", "aa_b (2)"]).unwrap(), ["aa_b", "aa_b (2)", "AA_B (3)", "aa_b (2) (2)"]);
        assert_eq!(build(&["Src/a", "src/A", "SRC/b"]).unwrap(), ["Src\\", r"Src\a", r"Src\A (2)", r"Src\b"]);
        assert_eq!(build(&["x.lnk", "x.lnk.txt/y"]).unwrap(), ["x.lnk (2).txt", "x.lnk.txt\\", r"x.lnk.txt\y"]);
        for bad in ["../x", "/x", "C:x", "a//b", ""] {
            assert_eq!(build(&["ok", bad]).unwrap_err().0, status::BAD_NAME, "{bad}");
        }
        assert_eq!(build(&["a", "a/b"]).unwrap_err().0, status::BAD_NAME);
        // cFileName holds 259 units, with the 16 of the mark's stream.
        let deep = |n: usize| format!("{}/{}", "d".repeat(150), "f".repeat(n));
        assert_eq!(build(&[&deep(92)]).unwrap()[1].len(), 243);
        let e = build(&[&deep(93)]).unwrap_err();
        assert!(e.1.contains("Ctrl+Alt+Shift+V"), "{e:?}");
        assert!(build(&[&deep(92), &deep(92)]).is_err(), "no room for the suffix");
        // Limits, and a hostile number of folders.
        let small = Limits { max_total_bytes: 10, max_files: 2 };
        assert_eq!(build_listing(End::Viewer, 1, 1, 11, &[entry("a", 11)], &small).unwrap_err().0, status::TOO_LARGE);
        assert_eq!(build_listing(End::Viewer, 1, 1, 3, &[entry("a", 1), entry("b", 1), entry("c", 1)], &small).unwrap_err().0, status::TOO_LARGE);
        let many: Vec<String> = (0..2000).map(|i| format!("{i}/{}f", "d/".repeat(30))).collect();
        assert_eq!(build(&many.iter().map(String::as_str).collect::<Vec<_>>()).unwrap_err(), (status::TOO_LARGE, "too many folders".to_string()));
    }

    #[test]
    fn many_equal_names_are_quick() {
        let paths = vec!["same"; 10_000];
        let t = Instant::now();
        let names = build(&paths).unwrap();
        assert_eq!(names[9_999], "same (10000)");
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    #[test]
    fn descriptor_layout() {
        let e = [FileEntry { path: "D/é.bin".into(), size: 0x1_2345_6789, mtime_ms: 1_700_000_000_123 }, FileEntry { path: "n".into(), size: 0, mtime_ms: -1 }];
        let l = build_listing(End::Viewer, 1, 1, 0x1_2345_6789, &e, &Limits::default()).unwrap();
        let d = file_group_descriptor(&l);
        assert_eq!(l.entries().collect::<Vec<_>>(), [Entry::Item(0), Entry::Item(1), Entry::Mark(1), Entry::Item(2), Entry::Mark(2)]);
        assert_eq!(d.len(), 4 + 5 * 592);
        let u32_at = |i: usize, at: usize| u32::from_le_bytes(d[4 + i * 592 + at..][..4].try_into().unwrap());
        let name = |i: usize| -> String {
            let u: Vec<u16> = d[4 + i * 592 + 72..][..520].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
            String::from_utf16(&u).unwrap()
        };
        assert_eq!(u32::from_le_bytes(d[..4].try_into().unwrap()), 5);
        assert_eq!((name(0), u32_at(0, 0), u32_at(0, 36)), ("D".into(), 0x8000_4004, 0x10));
        assert_eq!((name(1), u32_at(1, 0), u32_at(1, 36)), (r"D\é.bin".into(), 0x8000_4064, 0x80));
        assert_eq!((u32_at(1, 64), u32_at(1, 68)), (1, 0x2345_6789));
        // 1700000000.123 s after 1970 = 133444736001230000 * 100 ns after 1601.
        assert_eq!(u64::from(u32_at(1, 60)) << 32 | u64::from(u32_at(1, 56)), 133_444_736_001_230_000);
        assert_eq!((name(2), u32_at(2, 0), u32_at(2, 68)), (r"D\é.bin:Zone.Identifier".into(), 0x8000_4064, 26));
        assert_eq!((u32_at(2, 56), u32_at(2, 60)), (u32_at(1, 56), u32_at(1, 60)), "the mark must not change the file's time");
        assert_eq!((name(3), u32_at(3, 0)), ("n".into(), 0x8000_4044), "no time for a file without one");
        assert_eq!(name(4), "n:Zone.Identifier");
    }

    #[test]
    fn ids_and_routing() {
        let picks = |id: u32| (End::Viewer.is_fetch(id), End::Host.is_fetch(id));
        for id in [0xC000_0001, u32::MAX] {
            assert_eq!(picks(id), (true, false), "{id:#x}");
        }
        for id in [0x4000_0001, 0x7FFF_FFFF] {
            assert_eq!(picks(id), (false, true), "{id:#x}");
        }
        for id in [0, 1, 0x3FFF_FFFF, 0x4000_0000, 0x8000_0001, 0xBFFF_FFFF, 0xC000_0000] {
            assert_eq!(picks(id), (false, false), "{id:#x}");
        }
        let [viewer, host] = [End::Viewer, End::Host].map(|e| Paste::new(e, Limits::default(), true, |_| {}));
        let chunk = |id| FileMsg::Chunk { id, index: 0, offset: 0, data: vec![1] };
        assert!(viewer.wants(&chunk(0xC000_0001)) && !viewer.wants(&chunk(0x8000_0001)) && !viewer.wants(&chunk(0x4000_0001)));
        assert!(host.wants(&chunk(0x4000_0001)) && !host.wants(&chunk(1)) && !host.wants(&chunk(0xC000_0001)));
        assert!(viewer.wants(&FileMsg::Clip { clip: 1, items: 0 }) && !viewer.wants(&FileMsg::Pull));
        // Only a viewer asks what goes on, only a host answers.
        let ask = |id| FileMsg::Resume { id, offer: [0; 32], index: 0, offset: 0 };
        let answer = |id| FileMsg::ResumeAt { id, status: 0, detail: String::new(), index: 0, offset: 0 };
        assert!(host.wants(&ask(0x4000_0001)) && !host.wants(&ask(0xC000_0001)) && !host.wants(&answer(0x4000_0001)));
        assert!(viewer.wants(&answer(0xC000_0001)) && !viewer.wants(&answer(0x4000_0001)) && !viewer.wants(&ask(0xC000_0001)));
        // An ordinary offer can't take a fetch id.
        assert!(files::validate_offer(0xC000_0001, 1, &[entry("a", 1)], &Limits::default(), true).is_err());
    }

    /// Hears these messages one by one, and then gives up.
    struct Then(Paste, std::cell::RefCell<VecDeque<FileMsg>>);

    impl Waiter for Then {
        fn waker(&self) -> Waker {
            Arc::new(|| {})
        }
        fn wait(&self, _: Duration) {
            let next = self.1.borrow_mut().pop_front();
            next.into_iter().for_each(|m| self.0.on_message(m));
        }
        fn given_up(&self) -> bool {
            self.1.borrow().is_empty()
        }
    }

    #[test]
    fn the_same_number_again_starts_anew() {
        let p = Paste::new(End::Viewer, Limits::default(), true, |_| {});
        let (tx, sent) = mpsc::channel();
        p.sh.st.lock().unwrap().outbox = Some(tx);
        p.set_caps(u32::MAX);
        let then = |m: Vec<FileMsg>| Then(p.clone(), std::cell::RefCell::new(m.into()));
        // Clip 1 with "a", which is empty, and "b".
        let announce = |size| {
            p.on_message(FileMsg::Clip { clip: 1, items: 2 });
            let answer = FileMsg::ClipListing { clip: 1, status: 0, detail: String::new(), total_bytes: size as u64, files: vec![entry("a", 0), entry("b", size)] };
            let (gen, clip) = p.current().unwrap();
            let l = p.listing(gen, clip, &then(vec![answer])).unwrap();
            let mut before: Vec<_> = sent.try_iter().collect();
            assert_eq!(before.pop(), Some(FileMsg::ClipList { clip: 1 }));
            (l, before)
        };
        let end = |id, index, data: &[u8]| FileMsg::End { id, index, sha256: Sha256::digest(data).into() };
        let fetches = || p.sh.st.lock().unwrap().fetches.len();
        let id = 0xC000_0001;
        let (first, _) = announce(80);
        let mut a = p.reader(&first, 0).unwrap();
        let mut buf = [0; 100];
        assert_eq!(a.read(&mut buf, &then(vec![end(id, 0, &[])])), Ok(0));
        assert_eq!(sent.try_recv(), Ok(FileMsg::ClipFetch { id, clip: 1, first: 0, offset: 0 }));
        p.on_message(FileMsg::Chunk { id, index: 1, offset: 0, data: vec![7; 80] });
        assert_eq!((fetches(), sent.try_recv()), (1, Ok(FileMsg::Ack { id, bytes: 80 })));
        // Nobody reads from the first list's fetch now, so it ends with what it holds.
        let (second, told) = announce(10);
        assert_eq!((fetches(), told), (0, vec![FileMsg::Done { id, files: 1 }]));
        let mut b = p.reader(&second, 1).unwrap();
        let new = [FileMsg::Chunk { id: id + 1, index: 1, offset: 0, data: vec![8; 10] }, end(id + 1, 1, &[8; 10])];
        assert_eq!((b.read(&mut buf, &then(new.into())), &buf[..10]), (Ok(10), &[8; 10][..]));
        assert_eq!(fetches(), 0);
        // One that is being read from goes on to the end of its file, and isn't left to anybody.
        let mut a = p.reader(&second, 0).unwrap();
        let _ = sent.try_iter().count();
        assert!(matches!(a.step(), Step::Wait(..)));
        p.on_message(FileMsg::Clip { clip: 1, items: 2 });
        assert_eq!((fetches(), a.read(&mut buf, &then(vec![end(id + 2, 0, &[])]))), (1, Ok(0)));
        assert_eq!(fetches(), 0);
        assert_eq!(sent.try_iter().collect::<Vec<_>>(), [FileMsg::ClipFetch { id: id + 2, clip: 1, first: 0, offset: 0 }, FileMsg::Done { id: id + 2, files: 1 }]);
        // Its other files are no longer to be had.
        let mut b = p.reader(&second, 1).unwrap();
        assert_eq!(b.read(&mut buf, &then(vec![])), Err(PasteError::Failed(status::SOURCE_CHANGED, String::new())));
        assert_eq!(sent.try_iter().next(), None, "nothing is asked for");
    }

    #[test]
    fn quiet_notice_fires_once_per_clip_when_paste_waits() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let p = Paste::new(End::Viewer, Limits::default(), true, move |e| seen.lock().unwrap().push(e));
        let (tx, _sent) = mpsc::channel();
        {
            let mut st = p.sh.st.lock().unwrap();
            st.outbox = Some(tx);
            st.bounds.quiet_after = Duration::from_millis(20);
        }
        p.set_caps(u32::MAX);
        // 1. Slow listing fires Event::Quiet once; a subsequent slow read on the same clip does not repeat it.
        p.on_message(FileMsg::Clip { clip: 1, items: 1 });
        let (gen, clip) = p.current().unwrap();
        let p2 = p.clone();
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            p2.on_message(FileMsg::ClipListing { clip: 1, status: 0, detail: String::new(), total_bytes: 4, files: vec![entry("a", 4)] });
        });
        let l = p.listing(gen, clip, &ThreadWaiter::new()).unwrap();
        answer.join().unwrap();
        assert_eq!(events.lock().unwrap().iter().filter(|e| matches!(e, Event::Quiet)).count(), 1);
        let mut r = p.reader(&l, 0).unwrap();
        let p3 = p.clone();
        let data = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            let id = 0xC000_0001;
            p3.on_message(FileMsg::Chunk { id, index: 0, offset: 0, data: b"abcd".to_vec() });
            p3.on_message(FileMsg::End { id, index: 0, sha256: Sha256::digest(b"abcd").into() });
        });
        let mut buf = [0; 4];
        assert_eq!(r.read(&mut buf, &ThreadWaiter::new()), Ok(4));
        data.join().unwrap();
        assert_eq!(events.lock().unwrap().iter().filter(|e| matches!(e, Event::Quiet)).count(), 1);
        // 2. A new clip with a fast listing and slow read fires Event::Quiet once during the read.
        p.on_message(FileMsg::Clip { clip: 2, items: 1 });
        let (gen, clip) = p.current().unwrap();
        let l2 = p
            .listing(
                gen,
                clip,
                &Then(
                    p.clone(),
                    std::cell::RefCell::new(VecDeque::from([FileMsg::ClipListing { clip: 2, status: 0, detail: String::new(), total_bytes: 4, files: vec![entry("b", 4)] }])),
                ),
            )
            .unwrap();
        assert_eq!(events.lock().unwrap().iter().filter(|e| matches!(e, Event::Quiet)).count(), 1);
        let mut r2 = p.reader(&l2, 0).unwrap();
        let p4 = p.clone();
        let data2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            let id = 0xC000_0002;
            p4.on_message(FileMsg::Chunk { id, index: 0, offset: 0, data: b"efgh".to_vec() });
            p4.on_message(FileMsg::End { id, index: 0, sha256: Sha256::digest(b"efgh").into() });
        });
        assert_eq!(r2.read(&mut buf, &ThreadWaiter::new()), Ok(4));
        data2.join().unwrap();
        assert_eq!(events.lock().unwrap().iter().filter(|e| matches!(e, Event::Quiet)).count(), 2);
    }

    // -------------------------------------------------------------- going on after a lost connection (§6.9)

    const ME: Who = Who { key: [1; 32], user: None };
    const GO_ON: u32 = FILE_CAPS_CLIP | FILE_CAPS_PASTE | FILE_CAPS_PASTE_RESUME;

    /// The other computer, which can go on. It answers on the thread that sends.
    struct There {
        files: Vec<Vec<u8>>,
        /// What it answers to a `Resume`. None: nothing.
        says: Option<u8>,
        /// Sends only so many bytes of the contents on a connection.
        stops_after: usize,
        left: usize,
        /// Sends the hash of a file. Wrong: of another one.
        ends: bool,
        wrong: bool,
        /// The connection, and whether it is there.
        line: (u32, bool),
        runs: Vec<Out>,
        asked: Vec<FileMsg>,
    }

    impl There {
        fn listing(&self, clip: u32) -> FileMsg {
            let files: Vec<FileEntry> = self.files.iter().enumerate().map(|(i, f)| entry(&format!("f{i}"), f.len())).collect();
            FileMsg::ClipListing { clip, status: 0, detail: String::new(), total_bytes: files.iter().map(|f| f.size).sum(), files }
        }

        fn hears(&mut self, m: &FileMsg) -> Vec<FileMsg> {
            self.asked.push(m.clone());
            match *m {
                FileMsg::ClipList { clip } => return vec![self.listing(clip)],
                FileMsg::Resume { id, .. } => return self.says.iter().map(|&status| FileMsg::ResumeAt { id, status, detail: String::new(), index: 0, offset: 0 }).collect(),
                FileMsg::ClipFetch { id, first, offset, .. } => self.runs.push(Out { id, index: first as usize, offset: offset as usize, sent: 0, acked: 0 }),
                FileMsg::Ack { id, bytes } => self.runs.iter_mut().filter(|o| o.id == id).for_each(|o| o.acked = bytes),
                FileMsg::Cancel { id, .. } | FileMsg::Done { id, .. } => self.runs.retain(|o| o.id != id),
                _ => {}
            }
            let mut out = Vec::new();
            for o in &mut self.runs {
                while o.index < self.files.len() && o.sent - o.acked < FILE_SEND_WINDOW / 2 {
                    let (f, id, index) = (&self.files[o.index], o.id, o.index as u32);
                    if o.offset == f.len() {
                        if !self.ends {
                            break;
                        }
                        let mut sha256: [u8; 32] = Sha256::digest(f).into();
                        sha256[0] ^= u8::from(self.wrong);
                        out.push(FileMsg::End { id, index, sha256 });
                        (o.index, o.offset) = (o.index + 1, 0);
                        continue;
                    }
                    let n = (f.len() - o.offset).min(100_000).min(self.left);
                    if n == 0 {
                        break;
                    }
                    out.push(FileMsg::Chunk { id, index, offset: o.offset as u64, data: f[o.offset..o.offset + n].to_vec() });
                    self.left -= n;
                    o.offset += n;
                    o.sent += n as u64;
                }
            }
            out
        }
    }

    struct Both {
        paste: Paste,
        there: Arc<Mutex<There>>,
        events: Arc<Mutex<Vec<Event>>>,
    }

    impl Drop for Both {
        fn drop(&mut self) {
            self.paste.disconnected();
        }
    }

    fn until(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    impl Both {
        fn new(end: End, sizes: &[usize]) -> Both {
            let events: Arc<Mutex<Vec<Event>>> = Arc::default();
            let ev = events.clone();
            let paste = Paste::new(end, Limits::default(), true, move |e| ev.lock().unwrap().push(e));
            let files = sizes.iter().enumerate().map(|(i, n)| contents(i, *n)).collect();
            let there = There { files, says: Some(status::OK), stops_after: usize::MAX, left: 0, ends: true, wrong: false, line: (0, false), runs: vec![], asked: vec![] };
            Both { paste, there: Arc::new(Mutex::new(there)), events }
        }
        /// Connected, and in the middle of file 0: `n` bytes of it were taken.
        fn broken_off(end: End, sizes: &[usize], n: usize) -> (Both, Arc<Listing>, std::thread::JoinHandle<Read>) {
            let b = Both::new(end, sizes);
            b.there().stops_after = n;
            b.connect();
            let l = b.list(1);
            let got = b.in_background(&l, 0);
            b.arrived(n);
            b.there().stops_after = usize::MAX;
            (b, l, got)
        }
        fn there(&self) -> std::sync::MutexGuard<'_, There> {
            self.there.lock().unwrap()
        }
        fn state(&self) -> std::sync::MutexGuard<'_, State> {
            self.paste.sh.st.lock().unwrap()
        }
        fn connect(&self) -> u64 {
            self.connect_as(ME, GO_ON)
        }
        fn connect_as(&self, who: Who, caps: u32) -> u64 {
            let line = {
                let mut t = self.there();
                t.line = (t.line.0 + 1, true);
                t.left = t.stops_after;
                t.runs.clear();
                t.asked.clear();
                t.line
            };
            let (there, paste) = (self.there.clone(), self.paste.clone());
            let send: SendFn = Arc::new(move |m: &FileMsg, _| {
                let said = {
                    let mut t = there.lock().unwrap();
                    if t.line == line { t.hears(m) } else { vec![] }
                };
                said.into_iter().for_each(|m| paste.on_message(m));
                Ok(())
            });
            let gen = self.paste.connected(send, Some(format!("ses_{}", line.0)));
            self.paste.identify(who);
            self.paste.set_caps(caps);
            gen
        }
        fn lose(&self) {
            self.there().line.1 = false;
            self.paste.lost();
        }
        fn list(&self, clip: u32) -> Arc<Listing> {
            self.paste.on_message(FileMsg::Clip { clip, items: 1 });
            let (gen, now) = self.paste.current().unwrap();
            assert_eq!(now, clip);
            self.paste.listing(gen, clip, &ThreadWaiter::new()).unwrap()
        }
        fn read(&self, l: &Arc<Listing>, i: usize) -> Read {
            read_all(&mut self.paste.reader(l, i).unwrap(), 100_000)
        }
        fn in_background(&self, l: &Arc<Listing>, i: usize) -> std::thread::JoinHandle<Read> {
            let mut r = self.paste.reader(l, i).unwrap();
            std::thread::spawn(move || read_all(&mut r, 100_000))
        }
        fn whole(&self, i: usize) -> Read {
            (self.there().files[i].clone(), Ok(()))
        }
        /// Waits until so much of a file was taken.
        fn arrived(&self, n: usize) {
            until("a part of it is there", || self.state().fetches.iter().any(|f| f.offset + f.consumed == n as u64));
        }
        /// What it was asked on this connection, all of it.
        fn asked(&self) -> Vec<FileMsg> {
            let pulls = || self.there().asked.iter().filter(|m| **m == FileMsg::Pull).count();
            let before = pulls();
            let connected = {
                let st = self.state();
                st.send(FileMsg::Pull);
                st.outbox.is_some()
            };
            if connected {
                until("it hears everything", || pulls() > before);
            }
            self.there().asked.clone()
        }
        fn resumes(&self) -> usize {
            self.asked().iter().filter(|m| matches!(m, FileMsg::Resume { .. })).count()
        }
        fn fetches(&self) -> Vec<(u32, u64)> {
            self.asked().iter().filter_map(|m| if let FileMsg::ClipFetch { first, offset, .. } = m { Some((*first, *offset)) } else { None }).collect()
        }
        /// The viewer asks about a list, and this host answers.
        fn host_says(&self, id: u32, offer: [u8; 32]) -> Vec<u8> {
            let m = FileMsg::Resume { id, offer, index: 0, offset: 0 };
            assert!(self.paste.wants(&m));
            self.paste.on_message(m);
            let answer = |m: &FileMsg| if let FileMsg::ResumeAt { status, index: 0, offset: 0, .. } = m { Some(*status) } else { None };
            self.asked().iter().filter_map(answer).collect()
        }
        fn told(&self, f: impl Fn(&Event) -> bool) -> Vec<Event> {
            self.events.lock().unwrap().iter().filter(|e| f(e)).cloned().collect()
        }
        fn pasted(&self) -> Vec<Event> {
            self.told(|e| matches!(e, Event::Pasted { .. }))
        }
    }

    type Read = (Vec<u8>, Result<(), PasteError>);

    fn pasted(files: u32, bytes: u64, names: &[&str], session: &str) -> Event {
        Event::Pasted { files, bytes, names: names.iter().map(|n| n.to_string()).collect(), session: Some(session.into()) }
    }

    #[test]
    fn it_goes_on_in_the_middle_of_a_file() {
        for end in [End::Viewer, End::Host] {
            let (b, l, got) = Both::broken_off(end, &[3_000_000, 50], 1_000_000);
            assert_eq!(b.paste.progress()[0].done, 1_000_000);
            b.lose();
            assert!(b.paste.progress().is_empty());
            assert!(b.paste.current().is_none() && b.paste.waits(), "nothing new can be pasted meanwhile");
            std::thread::sleep(Duration::from_millis(100));
            assert!(!got.is_finished(), "it waits");
            b.connect();
            if end == End::Host {
                let offer = b.there().listing(1).fingerprint();
                assert_eq!(b.host_says(end.list_id(1), offer), [status::OK]);
            }
            assert!(got.join().unwrap() == b.whole(0));
            assert_eq!(b.fetches(), [(0, 1_000_000)], "from the next byte on");
            let progress = b.paste.progress()[0];
            assert_eq!((progress.done, progress.total), (3_000_000, 3_000_050));
            assert_eq!(b.resumes(), usize::from(end == End::Viewer), "a host never asks");
            // Another program, with the list of before: the next file.
            assert!(b.read(&l, 1) == b.whole(1));
            assert!(!b.paste.waits());
            assert_eq!(b.told(|e| matches!(e, Event::Failed(_) | Event::Quiet)), [], "nobody hears of an error");
            assert_eq!(b.pasted(), [pasted(2, 3_000_050, &["f0", "f1"], "ses_2")]);
        }
    }

    /// Everything arrived but the last message, which says that the file is right.
    #[test]
    fn it_goes_on_at_the_end_of_a_file() {
        let b = Both::new(End::Viewer, &[200_000]);
        b.there().ends = false;
        b.connect();
        let got = b.in_background(&b.list(1), 0);
        b.arrived(200_000);
        b.lose();
        assert!(!got.is_finished());
        b.there().ends = true;
        b.connect();
        assert!(got.join().unwrap() == b.whole(0));
        assert_eq!(b.fetches(), [(0, 200_000)]);
    }

    /// The file is another one now, and the sender didn't notice.
    #[test]
    fn a_file_made_of_two_is_never_complete() {
        let (b, _, got) = Both::broken_off(End::Viewer, &[1_000_000], 300_000);
        b.lose();
        b.there().wrong = true;
        b.connect();
        let (data, end) = got.join().unwrap();
        assert_eq!(end, Err(PasteError::Verify));
        assert!(data.len() < 1_000_000);
        assert!(b.asked().iter().any(|m| matches!(m, FileMsg::Cancel { reason: status::VERIFY, .. })));
    }

    /// The read ends at once, not when a time is over.
    #[test]
    fn where_it_doesnt_go_on() {
        type Case = (&'static str, fn(&Both), PasteError);
        let cases: [Case; 10] = [
            ("the host can't go on", |b| { b.connect_as(ME, FILE_CAPS_CLIP); }, PasteError::Lost),
            ("the list is gone", |b| { b.there().says = Some(status::NOTHING); b.connect(); }, PasteError::Lost),
            ("another computer", |b| { b.connect_as(Who { key: [2; 32], user: None }, GO_ON); }, PasteError::Lost),
            ("another user", |b| { b.connect_as(Who { user: Some("u".into()), ..ME }, GO_ON); }, PasteError::Lost),
            ("cancelled", |b| assert!(b.paste.cancel_all()), PasteError::Cancelled),
            ("switched off", |b| b.paste.switch(false), PasteError::Cancelled),
            ("on purpose", |b| b.paste.disconnected(), PasteError::Lost),
            ("no pastes", |b| { b.connect_as(ME, FILE_CAPS_PASTE_RESUME); }, PasteError::Lost),
            ("smaller limits", |b| b.paste.set_limits(Limits { max_total_bytes: 999_999, ..Limits::default() }), PasteError::Lost),
            ("a new clip with that number", |b| { b.there().says = None; b.connect(); b.paste.on_message(FileMsg::Clip { clip: 1, items: 1 }); }, PasteError::Lost),
        ];
        for (name, how, why) in cases {
            let (b, l, got) = Both::broken_off(End::Viewer, &[1_000_000], 300_000);
            b.lose();
            assert!(b.paste.waits(), "{name}");
            let t = Instant::now();
            how(&b);
            assert_eq!(got.join().unwrap().1, Err(why), "{name}");
            assert!(t.elapsed() < Duration::from_secs(5), "{name}");
            assert!(!b.paste.waits(), "{name}");
            assert!(b.fetches().iter().all(|f| f.1 == 0), "{name}");
            // Nor later.
            b.paste.lost();
            b.there().says = Some(status::OK);
            b.connect();
            assert_eq!(b.resumes(), 0, "{name}");
            assert!(b.read(&l, 0).1.is_err(), "{name}");
        }
    }

    /// An older host: as before, at once.
    #[test]
    fn without_the_bit_nothing_waits() {
        let b = Both::new(End::Viewer, &[1_000_000]);
        b.there().stops_after = 300_000;
        b.connect_as(ME, FILE_CAPS_CLIP);
        let got = b.in_background(&b.list(1), 0);
        b.arrived(300_000);
        b.lose();
        assert_eq!(got.join().unwrap().1, Err(PasteError::Lost));
        assert!(!b.paste.waits());
        b.connect();
        assert_eq!(b.resumes(), 0);
    }

    #[test]
    fn no_program_waits_for_ever() {
        let b = Both::new(End::Viewer, &[1_000_000]);
        b.state().bounds.away_timeout = Duration::from_millis(300);
        b.connect();
        let l = b.list(1);
        b.lose();
        let t = Instant::now();
        assert_eq!(b.read(&l, 0).1, Err(PasteError::Lost));
        assert!(t.elapsed() >= Duration::from_millis(300) && t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        assert!(b.paste.waits(), "the next connection may still have it");
        // Nor longer than it wants to.
        let gives_up = Then(b.paste.clone(), Default::default());
        assert_eq!(b.paste.reader(&l, 0).unwrap().read(&mut [0; 9], &gives_up), Err(PasteError::Cancelled));
    }

    #[test]
    fn a_list_is_dropped_in_time() {
        let b = Both::new(End::Viewer, &[10]);
        b.state().bounds.kept_for = Duration::from_millis(300);
        b.connect();
        let l = b.list(1);
        b.lose();
        assert_eq!(b.read(&l, 0).1, Err(PasteError::Lost));
        assert!(!b.paste.waits());
        until("its thread ends", || !b.state().watching);
        // A connection on which nobody answers gives no more time.
        b.state().bounds.kept_for = Duration::from_secs(60);
        b.connect();
        b.list(2);
        b.lose();
        let over = b.state().kept[0].until;
        b.there().says = None;
        for _ in 0..3 {
            b.connect();
            b.lose();
        }
        assert_eq!(b.state().kept.iter().map(|k| k.until).collect::<Vec<_>>(), [over]);
        // Everything goes, and so does the thread that would have ended it.
        let (gone, bell) = (Arc::downgrade(&b.paste.sh), b.paste.sh.bell.clone());
        drop(b);
        until("nothing holds on to it", || gone.upgrade().is_none() && Arc::strong_count(&bell) == 1);
    }

    #[test]
    fn it_asks_again_when_the_host_cant_say_yet() {
        let b = Both::new(End::Viewer, &[10]);
        b.connect();
        let l = b.list(1);
        b.lose();
        b.there().says = Some(status::LATER);
        b.connect();
        until("it asks again", || b.there().asked.iter().filter(|m| matches!(m, FileMsg::Resume { .. })).count() >= 2);
        b.there().says = Some(status::OK);
        assert!(b.read(&l, 0) == b.whole(0));
    }

    /// Only lists that a program has asked for, and only a few.
    #[test]
    fn what_is_kept() {
        let b = Both::new(End::Viewer, &[1, 1, 1]);
        b.connect();
        b.paste.on_message(FileMsg::Clip { clip: 9, items: 3 });
        b.lose();
        assert!(!b.paste.waits(), "nobody has asked which files those are");
        b.connect();
        b.list(CLIP_MASK + 1);
        b.lose();
        assert!(!b.paste.waits(), "that number leaves no room for whose it is");
        b.state().bounds.files_kept = 6;
        b.connect();
        let l: Vec<_> = (1..=3).map(|c| b.list(c)).collect();
        b.lose();
        b.connect();
        assert_eq!(b.resumes(), 2);
        assert_eq!(b.read(&l[0], 0).1, Err(PasteError::Lost));
        assert!(b.read(&l[1], 0) == b.whole(0) && b.read(&l[2], 2) == b.whole(2));
    }

    /// The host answers 11 to everything that it doesn't have, whatever is wrong.
    #[test]
    fn the_host_gives_nothing_away() {
        let b = Both::new(End::Host, &[10]);
        b.connect();
        b.list(1);
        let (id, right) = (End::Host.list_id(1), b.there().listing(1).fingerprint());
        b.lose();
        b.connect();
        assert_eq!(b.host_says(id + 1, right), [11]);
        assert_eq!(b.host_says(id, [0; 32]), [11, 11]);
        assert!(!b.paste.wants(&FileMsg::Resume { id: 0xC000_0001, offer: right, index: 0, offset: 0 }), "not its own");
        assert_eq!(b.host_says(id, right), [11, 11, 0]);
        assert_eq!(b.host_says(id, right), [11, 11, 0, 11], "once");
        // Where nothing can be pasted, or doesn't go on.
        for caps in [0, FILE_CAPS_PASTE] {
            b.connect();
            b.list(1);
            b.lose();
            b.connect_as(ME, caps);
            assert_eq!(b.host_says(id, right), [11], "{caps}");
        }
    }

    /// The audit of a session gets everything before the session is over.
    #[test]
    fn what_was_pasted_is_told_at_once() {
        for lost in [true, false] {
            let b = Both::new(End::Host, &[10, 3_000_000]);
            b.connect();
            let l = b.list(1);
            assert_eq!(b.read(&l, 0).1, Ok(()));
            let mut next = b.paste.reader(&l, 1).unwrap();
            next.read(&mut [0; 10], &ThreadWaiter::new()).unwrap();
            assert_eq!(b.pasted(), []);
            let n = b.connect(); // another connection took over
            let first = [pasted(1, 10, &["f0"], "ses_1")];
            assert_eq!(b.pasted(), first);
            assert!(!b.paste.ended(n - 1, lost), "the earlier one ends nothing any more");
            assert!(b.paste.ended(n, lost) && !b.paste.ended(n, lost));
            drop(next);
            assert_eq!(b.pasted(), first, "once");
        }
    }

    /// Programs that don't read just now keep their files open. That mustn't hold up the others.
    #[test]
    fn a_lost_fetch_takes_no_place() {
        let b = Both::new(End::Viewer, &[1_000_000; MAX_FETCHES + 1]);
        b.connect();
        let l = b.list(1);
        let mut open: Vec<Reader> = (0..MAX_FETCHES).map(|i| b.paste.reader(&l, i).unwrap()).collect();
        for r in &mut open {
            r.read(&mut [0; 10], &ThreadWaiter::new()).unwrap();
        }
        b.lose();
        b.connect();
        assert!(b.read(&l, MAX_FETCHES) == b.whole(MAX_FETCHES));
        for (i, r) in open.iter_mut().enumerate() {
            let (rest, end) = read_all(r, 100_000);
            assert!(end == Ok(()) && rest == b.whole(i).0[10..], "{i}");
        }
    }
}

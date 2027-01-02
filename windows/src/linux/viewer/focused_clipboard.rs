//! The clipboard of a desktop that shows it only to the window with the keyboard (GNOME): what is
//! copied in other windows arrives when the user comes back to Glide's, in time to paste it there.
//! What the other computer copies meanwhile goes on the clipboard at that moment too.
//!
//! It shares the connections of the session's windows to the desktop, because the keyboard belongs to
//! those: every display can have a window (docs/PROTOCOL.md §13).

use crate::host::linux::clipboard::{is_own, is_secret, paste, read, Board, Copied, PNG, READ_LIMIT, TEXT};
use crate::host::linux::files::FILE_LISTS;
use crate::host::linux::gnome_clipboard;
use crate::host::linux::lock::Saw;
use crate::host::linux::wl::{take_arrived, wait_shared, Wake};
use crate::protocol::CLIPBOARD_MAX_BYTES;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::PipeReader;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use wayland_client::protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};

const START: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(60);
/// While GNOME's lock screen slides away.
const SLIDING: Duration = Duration::from_millis(100);
/// Takes the place of a secret: GNOME keeps a copy of what it knows, but not of this.
const NOTHING: &str = "application/x-glide-nothing";

/// One selection event, including an empty clipboard. Only the window replaces or destroys it.
/// No content is read until sync needs it or the user asks.
#[derive(Default)]
struct Selection {
    offer: Option<wl_data_offer::WlDataOffer>,
    types: Option<Vec<String>>,
}

#[derive(Default)]
struct Seat {
    serial: Option<u32>,
    selection: Option<Arc<Selection>>,
    /// The mark of the replacement. GNOME can offer its saved copy in between, without any marks.
    waiting: Option<Waiting>,
    waits: u64,
}

struct Waiting {
    id: u64,
    mark: String,
    done: mpsc::Sender<()>,
}

impl Seat {
    fn replace(&mut self, next: Option<Arc<Selection>>) {
        if let Some(o) = self.selection.as_ref().and_then(|s| s.offer.as_ref()) {
            o.destroy();
        }
        self.selection = next;
        let types = self.selection.as_ref().and_then(|s| s.types.as_ref());
        if let Some(w) = self.waiting.take_if(|w| types.is_some_and(|t| t.contains(&w.mark))) {
            let _ = w.done.send(());
        }
    }

    fn expect(&mut self, mark: &str) -> (u64, mpsc::Receiver<()>) {
        let (done, heard) = mpsc::channel();
        self.waits += 1;
        self.waiting = Some(Waiting { id: self.waits, mark: mark.into(), done });
        (self.waits, heard)
    }

    /// Only this wait. A later connection's reader may have begun its own by now, for the same mark too.
    fn give_up(&mut self, id: u64) {
        self.waiting.take_if(|w| w.id == id);
    }

    fn focus(&mut self, serial: Option<u32>) -> bool {
        if serial.is_none() {
            self.replace(None);
            self.waiting = None;
        }
        std::mem::replace(&mut self.serial, serial).is_some() != serial.is_some()
    }

    /// A click gives a newer serial, but doesn't give the window the keyboard.
    fn input(&mut self, serial: u32) {
        if self.serial.is_some() {
            self.serial = Some(serial);
        }
    }

    fn current(&self) -> Option<&Arc<Selection>> {
        self.serial.filter(|_| self.waiting.is_none()).and(self.selection.as_ref())
    }

    fn still(&self, selection: &Arc<Selection>) -> bool {
        self.current().is_some_and(|s| Arc::ptr_eq(s, selection))
    }
}

/// The window listens even between connections. Each reader borrows the current offer.
#[derive(Clone)]
pub(super) struct Device {
    conn: Connection,
    window: QueueHandle<super::window::State>,
    manager: wl_data_device_manager::WlDataDeviceManager,
    proxy: wl_data_device::WlDataDevice,
    seat: Arc<Mutex<Seat>>,
}

impl Device {
    pub fn new(conn: Connection, window: QueueHandle<super::window::State>, manager: wl_data_device_manager::WlDataDeviceManager, device: wl_data_device::WlDataDevice) -> Self {
        Self { conn, window, manager, proxy: device, seat: Arc::default() }
    }

    pub fn select(&self, offer: Option<wl_data_offer::WlDataOffer>, types: Option<Vec<String>>) {
        self.seat.lock().unwrap().replace(Some(Arc::new(Selection { offer, types })));
    }

    pub fn focus(&self, serial: Option<u32>) -> bool {
        self.seat.lock().unwrap().focus(serial)
    }

    pub fn input(&self, serial: u32) {
        self.seat.lock().unwrap().input(serial);
    }

    /// Wait for the window to handle the selection and keyboard events up to here.
    fn caught_up(&self) -> bool {
        let (done, heard) = mpsc::channel();
        self.conn.display().sync(&self.window, done);
        self.conn.flush().is_ok() && heard.recv_timeout(START).is_ok()
    }
}

/// The connections of the session's windows, by `Win::id`.
#[derive(Clone, Default)]
pub struct Windows(Arc<Mutex<Vec<(u32, Device)>>>);

impl Windows {
    pub fn new(id: u32, device: Option<Device>) -> Windows {
        Windows(Arc::new(Mutex::new(device.into_iter().map(|d| (id, d)).collect())))
    }

    /// Those there are now. True = that is something new.
    pub fn set(&self, now: Vec<(u32, Device)>) -> bool {
        let mut all = self.0.lock().unwrap();
        let same = all.iter().map(|w| w.0).eq(now.iter().map(|w| w.0));
        *all = now;
        !same
    }

    fn all(&self) -> Vec<(u32, Device)> {
        self.0.lock().unwrap().clone()
    }
}

/// What belongs to the window with this id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Of(u32);

struct Content {
    types: Vec<String>,
    copied: Copied,
    secret: bool,
}

struct Source {
    of: Of,
    serial: u32,
    proxy: wl_data_source::WlDataSource,
    secret: bool,
}

/// Mutter ignores even a new source with the same serial until the old one is gone.
/// Requests are ordered only on the same window's connection.
fn release_first(old: Option<(Of, u32)>, of: Of, serial: u32) -> bool {
    old == Some((of, serial))
}

#[derive(Default)]
struct State {
    /// The selection this reader has seen, while its window still has the keyboard.
    at: Option<(Of, Arc<Selection>)>,
    /// The types of what is there, or was when the last window lost the keyboard.
    types: Option<Vec<String>>,
    changes: u64,
    /// The desktop has told what is there. It does whenever the window gets the keyboard, so that alone
    /// isn't a change.
    told: bool,
    /// What was there when it could be looked at last (`Focused::look`). None = it never could: the
    /// next isn't sent, as it can be from before this connection.
    known: Option<Vec<u64>>,
    /// What was read of it then, by its types, until it was sent (`Board::ask`): the window can lose the
    /// keyboard any moment, and then nothing comes any more.
    read: Vec<(String, Arc<[u8]>)>,
    /// See `Board::unknown`.
    unknown: bool,
    /// See `Board::sends`.
    sends: (bool, bool),
    kept: gnome_clipboard::Kept,
    /// The computer was locked since `known`; and since what was `known` before.
    locked: bool,
    was_locked: bool,
    focused: Option<Of>,
    /// Glide's, not on the clipboard yet: no window has had the keyboard since.
    pending: Option<Content>,
    source: Option<Source>,
    pastes: Arc<AtomicUsize>,
}

/// One window's part.
struct Line {
    of: Of,
    q: EventQueue<State>,
    device: Device,
}

pub struct Focused {
    lines: Vec<Line>,
    st: State,
    windows: Windows,
    saw: Option<Saw>,
    /// A window has been told what is there, and GNOME still says locked: its lock screen slides away.
    sliding: bool,
}

impl Focused {
    pub fn new(windows: &Windows) -> Result<Focused, String> {
        let mut f = Self::snapshot(windows);
        if f.lines.is_empty() {
            return Err("this desktop has no clipboard".into());
        }
        f.saw = Saw::new();
        Ok(f)
    }

    /// Capture the offer, not the contents. A menu request can use this without starting sync.
    pub fn snapshot(windows: &Windows) -> Focused {
        let mut f = Focused { lines: Vec::new(), st: State::default(), windows: windows.clone(), saw: None, sliding: false };
        f.follow();
        f
    }

    /// Windows have come and gone.
    fn follow(&mut self) {
        let now = self.windows.all();
        while let Some(i) = self.lines.iter().position(|l| !now.iter().any(|w| Of(w.0) == l.of)) {
            // GNOME keeps a copy of what came over it.
            if self.st.source.as_ref().is_some_and(|s| s.of == self.lines[i].of) {
                // What waits for the keyboard goes on waiting. An emptying that had to wait doesn't: by then
                // something else can be there.
                let waits = self.st.pending.take();
                self.forget();
                self.st.pending = waits;
            }
            self.lines.remove(i);
        }
        for (id, device) in now {
            if !self.lines.iter().any(|l| l.of == Of(id)) {
                self.lines.push(Line { of: Of(id), q: device.conn.new_event_queue(), device });
            }
        }
        self.refresh();
    }

    fn refresh(&mut self) {
        let focused = self.lines.iter().find_map(|l| {
            let seat = l.device.seat.lock().unwrap();
            seat.serial.map(|_| (l.of, seat.current().cloned()))
        });
        self.st.focused = focused.as_ref().map(|(of, _)| *of);
        match focused {
            Some((of, Some(s))) => self.st.selected(of, &s),
            _ => self.st.at = None,
        }
    }

    pub fn current(&self) -> bool {
        self.st.at.as_ref().is_some_and(|(of, s)| self.lines.iter().any(|l| l.of == *of && l.device.seat.lock().unwrap().still(s)))
    }

    fn flush(&self) -> Result<(), String> {
        self.lines.iter().try_for_each(|l| l.q.flush()).map_err(|e| format!("the Wayland connection ended: {e}"))
    }

    fn hear(&mut self, limit: Duration, wake: Option<&Wake>) -> Result<(), String> {
        wait_shared(&mut self.lines.iter_mut().map(|l| &mut l.q).collect::<Vec<_>>(), &mut self.st, limit, wake)?;
        self.refresh();
        Ok(())
    }

    /// Puts what waits for the keyboard on the clipboard, if a window has it now.
    fn settle(&mut self) {
        let Some(of) = self.st.focused else { return };
        let Some(l) = self.lines.iter().find(|l| l.of == of) else { return };
        let mut seat = l.device.seat.lock().unwrap();
        let Some(serial) = seat.serial else { return };
        let Some(c) = self.st.pending.take() else { return };
        let source = l.device.manager.create_data_source(&l.q.handle(), c.copied);
        c.types.iter().for_each(|t| source.offer(t.clone()));
        let old = self.st.source.take();
        let release = release_first(old.as_ref().map(|s| (s.of, s.serial)), of, serial);
        // The first type is Glide's mark of this particular copy, or NOTHING for a clear.
        let wait = (release || old.as_ref().is_some_and(|s| s.secret)).then(|| seat.expect(&c.types[0]));
        if let Some(s) = old.as_ref().filter(|_| release) {
            s.proxy.destroy();
        }
        l.device.proxy.set_selection(Some(&source), serial);
        drop(seat);
        self.st.source = Some(Source { of, serial, proxy: source, secret: c.secret });
        self.st.types = Some(c.types);
        self.st.known = Some(Vec::new());
        if let Some((id, heard)) = wait {
            // Destroying the source ourselves doesn't prove the desktop took its replacement.
            // A window that just lost the keyboard gets no offer.
            let taken = l.q.flush().is_ok() && heard.recv_timeout(START).is_ok();
            if !taken {
                l.device.seat.lock().unwrap().give_up(id);
                self.st.known = None;
            }
            if let Some(old) = old.filter(|s| s.secret) {
                self.retire(old, taken);
            }
        }
    }

    /// Whether what the desktop told is something else than before.
    fn look(&mut self) {
        if !std::mem::take(&mut self.st.told) {
            return;
        }
        self.st.locked |= self.saw.as_ref().is_some_and(Saw::locked);
        self.sliding = self.saw.as_ref().is_some_and(Saw::on);
        let mut types = self.st.types.clone().unwrap_or_default();
        self.st.kept.look(&mut types);
        let (any, secrets) = self.st.sends;
        if !any {
            // The first after this counts as copied meanwhile.
            self.st.known = None;
        }
        let read = any && (secrets || !is_secret(&types));
        let read = if is_own(&types) { Some(Vec::new()) } else { read.then(|| self.read(&types)).flatten() };
        let now = read.as_deref().map(sums);
        self.st.read = read.unwrap_or_default();
        self.st.types = self.st.types.as_ref().map(|_| types);
        if is_new(self.st.known.as_deref(), now.as_deref()) {
            self.st.changes += 1;
        }
        match now {
            Some(now) => {
                self.st.known = Some(now);
                self.st.was_locked = std::mem::take(&mut self.st.locked);
            }
            None => self.st.unknown = true,
        }
    }

    /// Once the lock is over, what is copied next isn't from then. Only if a window still has the keyboard
    /// and all have seen everything until here: otherwise the lock counts for what comes.
    fn slid(&mut self) {
        let Some(saw) = self.saw.as_ref().filter(|_| self.sliding) else { return };
        let locked = saw.locked();
        self.sliding = saw.on();
        let caught_up = self.lines.iter().all(|l| l.device.caught_up());
        self.refresh();
        self.st.locked |= locked && (!caught_up || self.st.told || self.st.focused.is_none());
        self.look();
    }

    /// Each form that Glide sends. None = the app didn't hand it over.
    fn read(&self, types: &[String]) -> Option<Vec<(String, Arc<[u8]>)>> {
        let forms = [&FILE_LISTS[..], &TEXT[..], &[PNG]];
        let forms = forms.iter().filter_map(|f| f.iter().find(|t| types.iter().any(|m| m == *t)));
        forms.map(|t| {
            let data = read(self.receive(t).ok()?, CLIPBOARD_MAX_BYTES + 1, READ_LIMIT, &AtomicBool::new(false)).ok()?;
            (!data.is_empty()).then(|| (t.to_string(), data.into()))
        }).collect()
    }

    /// Nothing comes when the window has lost the keyboard meanwhile. What is there is told again when
    /// it has it back, or another one has it.
    fn receive(&self, mime: &str) -> Result<PipeReader, String> {
        let (r, w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
        let Some((of, s)) = &self.st.at else { return Ok(r) };
        let Some(l) = self.lines.iter().find(|l| l.of == *of) else { return Ok(r) };
        let seat = l.device.seat.lock().unwrap();
        if let Some(o) = s.offer.as_ref().filter(|_| seat.still(s)) {
            o.receive(mime.into(), w.as_fd());
        }
        self.flush()?;
        Ok(r)
    }

    /// A secret doesn't outlive the connection it came over, in GNOME's copy either.
    fn forget(&mut self) {
        if self.st.source.as_ref().is_some_and(|s| s.secret) {
            let _ = self.clear();
        }
        // The window can stay open without this reader. Let GNOME serve its saved copy instead
        // of asking a source nobody listens to. A secret is still here only without the keyboard.
        // Once GNOME has taken NOTHING, it has no saved copy that could come back (meta-clipboard-manager.c).
        if let Some(old) = self.st.source.take() {
            self.retire(old, false);
        }
    }

    /// On disconnect there may be nobody left to handle the old source's cancellation.
    fn retire(&self, old: Source, taken: bool) {
        if old.proxy.is_alive() {
            old.proxy.destroy();
            let _ = self.flush();
        }
        if old.secret && !taken {
            old.proxy.data::<Copied>().cloned().into_iter().for_each(gnome_clipboard::forget);
        }
    }
}

fn sums(read: &[(String, Arc<[u8]>)]) -> Vec<u64> {
    let sum = |data: &Arc<[u8]>| {
        let mut h = DefaultHasher::new();
        data.hash(&mut h);
        h.finish()
    };
    read.iter().map(|(_, data)| sum(data)).collect()
}

/// `now` is something else than `known`, for sure. When the app closes that it was copied in, GNOME
/// offers a copy with fewer forms.
fn is_new(known: Option<&[u64]>, now: Option<&[u64]>) -> bool {
    match (known, now) {
        (Some(known), Some(now)) => known != now && !now.iter().any(|n| known.contains(n)),
        _ => false,
    }
}

impl Board for Focused {
    fn changes(&self) -> u64 {
        self.st.changes
    }

    fn types(&self) -> Option<Vec<String>> {
        let types = self.st.pending.as_ref().map(|p| &p.types).or(self.st.types.as_ref())?;
        Some(types.clone()).filter(|t| !t.iter().any(|t| t == NOTHING))
    }

    /// What was compared is what is sent.
    fn ask(&self, mime: &str) -> Result<PipeReader, String> {
        let Some((_, data)) = self.st.read.iter().find(|(t, _)| t == mime) else { return self.receive(mime) };
        let (r, w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
        let data = data.clone();
        paste(Box::new(move || data), w.into(), &self.st.pastes, |_| ());
        Ok(r)
    }

    fn clear(&mut self) -> Result<(), String> {
        self.set(vec![NOTHING.into()], Copied::default(), false)
    }

    fn set(&mut self, types: Vec<String>, copied: Copied, secret: bool) -> Result<(), String> {
        self.st.pending = Some(Content { types, copied, secret });
        self.settle();
        self.flush()
    }

    /// GNOME keeps a copy.
    fn stays(&self) -> bool {
        false
    }

    fn unknown(&mut self) -> bool {
        std::mem::take(&mut self.st.unknown)
    }

    fn sends(&mut self, any: bool, secrets: bool) {
        if self.st.sends_now(any, secrets) && self.current() {
            // What is there now is from before.
            self.st.told = true;
            self.look();
        }
    }

    fn was_locked(&mut self) -> bool {
        std::mem::take(&mut self.st.was_locked)
    }

    fn arrived(&mut self) -> Result<(), String> {
        self.follow();
        self.lines.iter_mut().try_for_each(|l| take_arrived(&mut l.q, &mut self.st))?;
        self.look();
        Ok(())
    }

    fn wait(&mut self, wake: &Wake) -> Result<(), String> {
        // It was sent, or never will be.
        self.st.read = Vec::new();
        self.follow();
        self.hear(if self.sliding { SLIDING } else { IDLE }, Some(wake))?;
        self.look();
        self.slid();
        if self.st.pending.is_some() {
            self.settle();
            self.flush()?;
        }
        Ok(())
    }
}

impl Drop for Focused {
    fn drop(&mut self) {
        self.forget();
    }
}

impl State {
    /// True = more is sent than before. What was copied until then stays here, also if a window learns of
    /// it only later.
    fn sends_now(&mut self, any: bool, secrets: bool) -> bool {
        let before = std::mem::replace(&mut self.sends, (any, secrets));
        let more = any && !before.0 || secrets && !before.1;
        if more {
            self.known = None;
        }
        more
    }

    fn selected(&mut self, of: Of, selection: &Arc<Selection>) {
        if self.at.as_ref().is_some_and(|(_, s)| Arc::ptr_eq(s, selection)) {
            return;
        }
        self.types.clone_from(&selection.types);
        self.at = Some((of, selection.clone()));
        self.told = true;
    }
}

impl Dispatch<wl_data_source::WlDataSource, Copied> for State {
    fn event(s: &mut Self, source: &wl_data_source::WlDataSource, ev: wl_data_source::Event, copied: &Copied, _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_data_source::Event::Send { mime_type, fd } => paste(copied.get(&mime_type), fd, &s.pastes, |_| ()),
            // Something else was copied.
            wl_data_source::Event::Cancelled => {
                source.destroy();
                if s.source.as_ref().is_some_and(|s| s.proxy == *source) {
                    s.source = None;
                    // Without the keyboard nothing says so: what was Glide's is still in `types`.
                    if s.focused.is_none() && s.types.as_ref().is_some_and(|t| is_own(t)) {
                        s.types = None;
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_update_the_serial_only_with_the_keyboard() {
        let mut seat = Seat::default();
        seat.input(3);
        assert_eq!(seat.serial, None);
        assert!(seat.focus(Some(4)));
        assert_eq!(seat.serial, Some(4));
        let old = Some((Of(1), 4));
        assert!(release_first(old, Of(1), 4));
        assert!(!release_first(None, Of(1), 4));
        assert!(!release_first(old, Of(2), 4));
        seat.input(5);
        assert_eq!(seat.serial, Some(5));
        assert!(!release_first(old, Of(1), seat.serial.unwrap()));
        assert!(seat.focus(None));
        seat.input(6);
        assert_eq!(seat.serial, None);
    }

    #[test]
    fn only_the_replacement_confirms_that_the_secret_is_gone() {
        let mut seat = Seat::default();
        let offer = |t: &str| Some(Arc::new(Selection { types: Some(vec![t.into()]), ..Selection::default() }));
        for mark in [NOTHING, "application/x-glide-copy-2"] {
            seat.focus(Some(1));
            let (_, heard) = seat.expect(mark);
            seat.replace(Some(Arc::new(Selection::default())));
            assert!(seat.current().is_none());
            seat.replace(offer(TEXT[0]));
            assert!(seat.current().is_none());
            assert_eq!(heard.try_recv(), Err(mpsc::TryRecvError::Empty));
            seat.replace(offer(mark));
            assert!(seat.current().is_some());
            assert_eq!(heard.try_recv(), Ok(()));

            let (old, first) = seat.expect(mark);
            let (new, second) = seat.expect(mark);
            assert_eq!(first.try_recv(), Err(mpsc::TryRecvError::Disconnected));
            seat.give_up(old);
            assert_eq!(second.try_recv(), Err(mpsc::TryRecvError::Empty), "the other reader still waits");
            seat.give_up(new);
            assert!(seat.current().is_some());

            let (_, heard) = seat.expect(mark);
            seat.focus(None);
            assert_eq!(heard.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        }
    }

    #[test]
    fn the_menu_and_a_reconnect_can_see_the_same_offer_without_sharing() {
        let mut seat = Seat::default();
        let files = Arc::new(Selection { types: Some(vec![FILE_LISTS[0].into()]), ..Selection::default() });
        seat.replace(Some(files.clone()));
        assert!(seat.current().is_none());
        assert!(seat.focus(Some(1)));
        for _ in 0..3 {
            let mut reader = State::default();
            reader.selected(Of(2), seat.current().unwrap());
            assert_eq!(reader.types, files.types);
            assert_eq!(reader.changes, 0);
            assert!(reader.read.is_empty());
            reader.told = false;
            assert!(!seat.focus(Some(2)));
            reader.selected(Of(2), seat.current().unwrap());
            assert!(!reader.told);
        }
        seat.replace(Some(Arc::new(Selection::default())));
        assert!(!seat.still(&files));
        assert!(seat.focus(None));
        seat.focus(Some(3));
        assert!(seat.current().is_none());
    }

    #[test]
    fn coming_back_to_the_window_is_not_a_new_copy() {
        assert!(!is_new(None, Some(&[1])), "from before the connection");
        assert!(!is_new(Some(&[1]), Some(&[1])));
        assert!(!is_new(Some(&[1, 2]), Some(&[1])), "GNOME's copy, without the picture");
        assert!(!is_new(Some(&[1]), None), "not handed over");
        assert!(is_new(Some(&[1]), Some(&[2])));
        assert!(is_new(Some(&[]), Some(&[2])), "after what the other computer copied");
        assert!(is_new(Some(&[1]), Some(&[])), "emptied");
    }

    #[test]
    fn what_was_copied_while_nothing_was_sent_stays_here() {
        let mut s = State { sends: (true, false), known: Some(vec![1]), ..State::default() };
        assert!(!s.sends_now(true, false) && s.known.is_some());
        // Turned off and on while another window had the keyboard: it copied 2 meanwhile.
        assert!(!s.sends_now(false, false) && s.sends_now(true, false));
        assert!(!is_new(s.known.as_deref(), Some(&[2])));
        // The same for secrets alone.
        s.known = Some(vec![2]);
        assert!(s.sends_now(true, true) && s.known.is_none());
    }
}

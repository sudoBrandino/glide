//! The clipboard of a desktop that shows it only to the window with the keyboard (GNOME): what is
//! copied in other windows arrives when the user comes back to Glide's, in time to paste it there.
//! What the other computer copies meanwhile goes on the clipboard at that moment too.
//!
//! It shares the window's connection to the desktop, because the keyboard belongs to that.

use crate::host::linux::clipboard::{is_own, is_secret, paste, read, Board, Copied, PNG, READ_LIMIT, TEXT};
use crate::host::linux::files::FILE_LISTS;
use crate::host::linux::gnome_clipboard;
use crate::host::linux::lock::Saw;
use crate::host::linux::wl::{take_arrived, wait, wait_until, Wake};
use crate::protocol::CLIPBOARD_MAX_BYTES;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::PipeReader;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_keyboard, wl_registry, wl_seat};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};

const START: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(60);
/// While GNOME's lock screen slides away.
const SLIDING: Duration = Duration::from_millis(100);
/// Takes the place of a secret: GNOME keeps a copy of what it knows, but not of this.
const NOTHING: &str = "application/x-glide-nothing";

type Mimes = Mutex<Vec<String>>;

struct Content {
    types: Vec<String>,
    copied: Copied,
    secret: bool,
}

#[derive(Default)]
struct State {
    /// The other programs' content, as long as the window has the keyboard.
    offer: Option<wl_data_offer::WlDataOffer>,
    /// The types of what is there, or was when the window lost the keyboard.
    types: Option<Vec<String>>,
    changes: u64,
    /// The desktop has told what is there. It does whenever the window gets the keyboard, so that alone
    /// isn't a change.
    told: bool,
    /// What `offer` was when it could be looked at last (`Focused::look`). None = it never could: the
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
    /// With the number of the last event, which taking the clipboard over needs.
    focused: Option<u32>,
    /// Glide's, not on the clipboard yet: the window hasn't had the keyboard since.
    pending: Option<Content>,
    source: Option<wl_data_source::WlDataSource>,
    secret: bool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pastes: Arc<AtomicUsize>,
}

pub struct Focused {
    q: EventQueue<State>,
    st: State,
    conn: Connection,
    manager: wl_data_device_manager::WlDataDeviceManager,
    device: wl_data_device::WlDataDevice,
    seat: wl_seat::WlSeat,
    saw: Option<Saw>,
    /// The window has been told what is there, and GNOME still says locked: its lock screen slides away.
    sliding: bool,
}

impl Focused {
    pub fn new(conn: &Connection) -> Result<Focused, String> {
        let (globals, mut q) = registry_queue_init::<State>(conn).map_err(|e| format!("no Wayland desktop: {e}"))?;
        let qh = q.handle();
        let need = |e: wayland_client::globals::BindError| format!("this desktop has no clipboard ({e})");
        let manager: wl_data_device_manager::WlDataDeviceManager = globals.bind(&qh, 1..=3, ()).map_err(need)?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 5..=7, ()).map_err(need)?;
        let device = manager.get_data_device(&seat, &qh, ());
        let mut st = State::default();
        // With the keyboard it is told what is there. Two answers: what the seat has, then whether
        // this window has its keyboard.
        for _ in 0..2 {
            let sync = conn.display().sync(&qh, ());
            wait_until(&mut q, &mut st, START, "clipboard", |_| !sync.is_alive())?;
        }
        Ok(Focused { q, st, conn: conn.clone(), manager, device, seat, saw: Saw::new(), sliding: false })
    }

    fn flush(&self) -> Result<(), String> {
        self.q.flush().map_err(|e| format!("the Wayland connection ended: {e}"))
    }

    /// Puts what waits for the keyboard on the clipboard, if the window has it now.
    fn settle(&mut self) {
        let Some(serial) = self.st.focused else { return };
        let Some(c) = self.st.pending.take() else { return };
        let source = self.manager.create_data_source(&self.q.handle(), c.copied);
        c.types.iter().for_each(|t| source.offer(t.clone()));
        self.device.set_selection(Some(&source), serial);
        (self.st.source, self.st.secret, self.st.types) = (Some(source), c.secret, Some(c.types));
        self.st.known = Some(Vec::new());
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

    /// Once the lock is over, what is copied next isn't from then. Only if this window still has the keyboard
    /// and has seen everything until here: otherwise the lock counts for what comes.
    fn slid(&mut self) {
        let Some(saw) = self.saw.as_ref().filter(|_| self.sliding) else { return };
        let locked = saw.locked();
        self.sliding = saw.on();
        let sync = self.conn.display().sync(&self.q.handle(), ());
        let told = wait_until(&mut self.q, &mut self.st, START, "clipboard", |_| !sync.is_alive());
        self.st.locked |= locked && (told.is_err() || self.st.told || self.st.focused.is_none());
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
    /// it has it back.
    fn receive(&self, mime: &str) -> Result<PipeReader, String> {
        let (r, w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
        if let Some(o) = &self.st.offer {
            o.receive(mime.into(), w.as_fd());
        }
        self.flush()?;
        Ok(r)
    }

    /// A secret doesn't outlive the connection it came over, in GNOME's copy either.
    fn forget(&mut self) {
        let Some(old) = self.st.source.clone().filter(|_| self.st.secret) else { return };
        // The desktop says so when it has taken it.
        let taken = |s: &mut Focused| s.st.pending.is_none() && wait_until(&mut s.q, &mut s.st, START, "clipboard", |_| !old.is_alive()).is_ok();
        if self.clear().is_err() || !taken(self) {
            // Without the keyboard this window can't.
            old.data::<Copied>().cloned().into_iter().for_each(gnome_clipboard::forget);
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
        if self.st.sends_now(any, secrets) && self.st.offer.is_some() {
            // What is there now is from before.
            self.st.told = true;
            self.look();
        }
    }

    fn was_locked(&mut self) -> bool {
        std::mem::take(&mut self.st.was_locked)
    }

    fn arrived(&mut self) -> Result<(), String> {
        take_arrived(&mut self.q, &mut self.st)?;
        self.look();
        Ok(())
    }

    fn wait(&mut self, wake: &Wake) -> Result<(), String> {
        // It was sent, or never will be.
        self.st.read = Vec::new();
        wait(&mut self.q, &mut self.st, if self.sliding { SLIDING } else { IDLE }, Some(wake))?;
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
        // The window may live on, for the next connection.
        if let Some(k) = self.st.keyboard.take() {
            k.release();
        }
        if self.device.version() >= 2 {
            self.device.release();
        }
        self.seat.release();
        let _ = self.conn.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(s: &mut Self, seat: &wl_seat::WlSeat, ev: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = ev else { return };
        let has = c.contains(wl_seat::Capability::Keyboard);
        if has && s.keyboard.is_none() {
            s.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if let Some(k) = s.keyboard.take_if(|_| !has) {
            k.release();
            s.lost();
        }
    }
}

impl State {
    /// True = more is sent than before. What was copied until then stays here, also if this window learns of
    /// it only later.
    fn sends_now(&mut self, any: bool, secrets: bool) -> bool {
        let before = std::mem::replace(&mut self.sends, (any, secrets));
        let more = any && !before.0 || secrets && !before.1;
        if more {
            self.known = None;
        }
        more
    }

    fn lost(&mut self) {
        self.focused = None;
        if let Some(o) = self.offer.take() {
            o.destroy();
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(s: &mut Self, _: &wl_keyboard::WlKeyboard, ev: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_keyboard::Event::Enter { serial, .. } | wl_keyboard::Event::Key { serial, .. } => s.focused = Some(serial),
            wl_keyboard::Event::Leave { .. } => s.lost(),
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(s: &mut Self, _: &wl_data_device::WlDataDevice, ev: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        // Things dragged over the window are the window's business.
        match ev {
            wl_data_device::Event::Selection { id } => {
                s.types = id.as_ref().and_then(|o| o.data::<Mimes>()).map(|m| m.lock().unwrap().clone());
                if let Some(old) = std::mem::replace(&mut s.offer, id) {
                    old.destroy();
                }
                s.told = true;
            }
            wl_data_device::Event::Enter { id: Some(o), .. } => o.destroy(),
            _ => {}
        }
    }
    event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, Mimes::default()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, Mimes> for State {
    fn event(_: &mut Self, _: &wl_data_offer::WlDataOffer, ev: wl_data_offer::Event, mimes: &Mimes, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_data_offer::Event::Offer { mime_type } = ev {
            let mut m = mimes.lock().unwrap();
            // Far more than any app offers.
            if m.len() < 1000 {
                m.push(mime_type);
            }
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, Copied> for State {
    fn event(s: &mut Self, source: &wl_data_source::WlDataSource, ev: wl_data_source::Event, copied: &Copied, _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_data_source::Event::Send { mime_type, fd } => paste(copied.get(&mime_type), fd, &s.pastes, |_| ()),
            // Something else was copied.
            wl_data_source::Event::Cancelled => {
                source.destroy();
                if s.source.as_ref() == Some(source) {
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

impl Dispatch<wayland_client::protocol::wl_callback::WlCallback, ()> for State {
    fn event(_: &mut Self, _: &wayland_client::protocol::wl_callback::WlCallback, _: wayland_client::protocol::wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(State: wl_data_device_manager::WlDataDeviceManager);

#[cfg(test)]
mod tests {
    use super::*;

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

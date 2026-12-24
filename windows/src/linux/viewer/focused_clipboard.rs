//! The clipboard of a desktop that shows it only to the window with the keyboard (GNOME): what is
//! copied in other windows arrives when the user comes back to Glide's, in time to paste it there.
//! What the other computer copies meanwhile goes on the clipboard at that moment too.
//!
//! It shares the window's connection to the desktop, because the keyboard belongs to that.

use crate::host::linux::clipboard::{is_own, paste, Board, Copied};
use crate::host::linux::wl::{wait, wait_until, Wake};
use std::io::PipeReader;
use std::os::fd::AsFd;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_keyboard, wl_registry, wl_seat};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};

const START: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(60);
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
    /// The desktop has told what is there.
    told: bool,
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
        Ok(Focused { q, st, conn: conn.clone(), manager, device, seat })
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

    /// Nothing comes when the window has lost the keyboard meanwhile. What is there is told again when
    /// it has it back.
    fn ask(&self, mime: &str) -> Result<PipeReader, String> {
        let (r, w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
        if let Some(o) = &self.st.offer {
            o.receive(mime.into(), w.as_fd());
        }
        self.flush()?;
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

    fn wait(&mut self, wake: &Wake) -> Result<(), String> {
        wait(&mut self.q, &mut self.st, IDLE, Some(wake))?;
        if self.st.pending.is_some() {
            self.settle();
            self.flush()?;
        }
        Ok(())
    }
}

impl Drop for Focused {
    fn drop(&mut self) {
        self.st.pending = None;
        if self.st.secret && self.st.source.is_some() {
            let _ = self.clear();
        }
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
                // What was there before this connection isn't sent, also when it is only seen now.
                if std::mem::replace(&mut s.told, true) {
                    s.changes += 1;
                }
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

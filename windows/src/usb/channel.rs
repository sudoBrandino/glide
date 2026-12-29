//! The viewer's side of the USB device channels (PROTOCOL.md §8.1–8.5), sans-IO: the session
//! feeds it the host's §8 messages (`receive`), the user's attach and detach (`attach`,
//! `detach`), usbipd's replies (`from_usbipd`) and the clock (`tick`); the driver writes the
//! checked commands to usbipd (`take_commands`), and the session writes what it hands back
//! (`poll_control` with the control messages, `poll_data` by the device's priority, §8.4). No
//! sockets, no clocks of its own: one instance per session, dropped when the session ends (which
//! detaches everything, §8.3 "Session end").
//!
//! What it enforces:
//! - Negotiation (§8.1, §8.6): nothing before the first `UsbCaps`, messages in the wrong direction
//!   ignored; an attach only for a speed the latest offer has, and at most its `max_devices`
//!   (never more than `USB_MAX_DEVICES`); none while the offer is withdrawn. A repeated `UsbCaps`
//!   doesn't detach anything here: the host sends a `UsbDetach` for each device it drops.
//! - Devices (§8.3): ids nonzero and strictly increasing, never reused; the attach timeout (no
//!   `UsbData` or `UsbDetach` within `USB_ATTACH_TIMEOUT`: reason 3); stale messages ignored.
//! - The stream (§8.5): every command goes through the device's `usbip::Gate` before usbipd sees
//!   it, usbipd's replies through its reply check before the host does.
//! - Flow control (§8.4): `USB_WINDOW` per device and direction both ways, `USB_DATA_MAX` per
//!   `UsbData`, violations detaching with reason 6. A submit the gate holds back is not consumed,
//!   so the window stops a host that keeps too much pending.
//! - Bounded replies: at most one `UsbAck` queued per device (a newer one replaces it), and one
//!   `UsbDetach` per attached device, whatever the host sends.

use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

use super::caps::{caps_effect, Attached, Offer};
use super::proto::*;
use super::usbip::Gate;

/// Ack at least every this many consumed bytes (§8.4).
const ACK_EVERY: u64 = 64 << 10;

/// What the driver has to act on, in order (`ViewerDevices::poll_event`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The host's offer changed (the first `UsbCaps` included). The session menu shows the item
    /// once an offer that isn't withdrawn has arrived.
    Offered(Offer),
    /// The host answered an attach (its first `UsbData`): "Connecting…" becomes attached.
    Answered { device: u32 },
    /// Checked commands are waiting for usbipd (`take_commands`).
    Commands { device: u32 },
    /// The device is gone and its usbipd connection should close (Windows gets it back): the
    /// host detached it (`by_host`), or this side did on a failed check, a protocol error or the
    /// attach timeout. Not sent for the driver's own `detach` / `local_closed`.
    Detached { device: u32, reason: u8, detail: String, by_host: bool },
}

struct Device {
    info: UsbDeviceInfo,
    /// `USB_CAT_*` bits of its interfaces, as the PC's picker saw them.
    categories: u32,
    attached_at: Instant,
    /// The host sent something for it (the attach timeout no longer runs).
    answered: bool,
    gate: Gate,
    /// Stream bytes received from the host.
    received: u64,
    /// Stream bytes consumed (written to usbipd): what `UsbAck` reports.
    consumed: u64,
    ack_queued: Option<u64>,
    ack_sent: u64,
    /// Checked usbipd replies not in a `UsbData` yet.
    outbox: VecDeque<u8>,
    /// Stream bytes sent to the host.
    sent: u64,
    /// The host's latest `UsbAck`.
    acked: u64,
    /// The gate has held a submit back since then with no reply from usbipd (§8.5 rule 7).
    blocked_since: Option<Instant>,
}

impl Device {
    fn window_left(&self) -> u64 {
        USB_WINDOW - (self.sent - self.acked)
    }

    /// A security key or smart card: queued with control messages (§8.4 "Priority").
    fn urgent(&self) -> bool {
        self.categories != 0 && self.categories & !(USB_CAT_HID | USB_CAT_SMART_CARD) == 0
    }
}

/// An attached device, for the menu and the connection bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceView {
    pub device: u32,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    /// The host has answered (else "Connecting…").
    pub answered: bool,
    /// Its configuration descriptor, as the gate saw usbipd return it, has a HID boot interface
    /// (keyboard, mouse) or a mass-storage one: never attached again automatically.
    pub boot_or_storage: bool,
}

/// The USB devices of one viewer session (see the module comment).
pub struct ViewerDevices {
    /// This session may use USB redirection (`usb::usable`).
    usable: bool,
    offer: Option<Offer>,
    /// The last id this side gave a device.
    last_id: u32,
    open: BTreeMap<u32, Device>,
    /// `UsbDetach` for devices that were attached (at most one per device).
    detaches: VecDeque<UsbMsg>,
    /// `UsbAttach` messages not written yet.
    attaches: VecDeque<UsbMsg>,
    events: VecDeque<Event>,
    /// An `Event::Offered` is queued: a changed offer updates it instead of queueing another (a
    /// host repeating `UsbCaps` with alternating values queues one event, not one per message).
    offered_queued: bool,
    /// The device `poll_data` served last (round robin).
    last_data: u32,
}

impl ViewerDevices {
    pub fn new(usable: bool) -> ViewerDevices {
        ViewerDevices { usable, offer: None, last_id: 0, open: BTreeMap::new(), detaches: VecDeque::new(), attaches: VecDeque::new(), events: VecDeque::new(), offered_queued: false, last_data: 0 }
    }

    /// The latest offer (None before `UsbCaps`, or when this session can't use USB).
    pub fn offer(&self) -> Option<Offer> {
        self.offer.filter(|_| self.usable)
    }

    /// Devices may be attached now (an offer that isn't withdrawn).
    pub fn available(&self) -> bool {
        self.offer().is_some_and(|o| !o.withdrawn())
    }

    pub fn devices(&self) -> Vec<DeviceView> {
        self.open.iter().map(|(&device, d)| DeviceView { device, name: d.info.name.clone(), vendor: d.info.vendor, product: d.info.product, answered: d.answered, boot_or_storage: d.gate.saw_boot_or_storage() }).collect()
    }

    pub fn is_attached(&self, device: u32) -> bool {
        self.open.contains_key(&device)
    }

    /// Why a device of this speed can't be attached now (a detach reason), or None if it can.
    pub fn refusal(&self, speed: u8) -> Option<u8> {
        let Some(o) = self.offer() else { return Some(USB_NOT_ENABLED) };
        if o.withdrawn() {
            Some(USB_NOT_ENABLED)
        } else if !o.speed_ok(speed) {
            Some(USB_UNSUPPORTED)
        } else if self.open.len() + self.detaches.len() >= o.max() {
            // A device whose UsbDetach isn't written yet is still attached on the host's side.
            Some(USB_TOO_MANY)
        } else {
            None
        }
    }

    /// The user attached a device that usbipd has imported (its `OP_REP_IMPORT` fields in
    /// `info`; `categories` its interfaces' `USB_CAT_*` bits). Queues `UsbAttach` and starts the
    /// attach timeout. Returns the new device id, or the reason it can't be attached now.
    pub fn attach(&mut self, info: UsbDeviceInfo, categories: u32, now: Instant) -> Result<u32, u8> {
        if let Some(r) = self.refusal(info.speed) {
            return Err(r);
        }
        let device = self.last_id.checked_add(1).ok_or(USB_TOO_MANY)?;
        self.last_id = device;
        self.attaches.push_back(UsbMsg::Attach { device, info: info.clone() });
        let gate = Gate::new(info.devid);
        self.open.insert(device, Device { info, categories, attached_at: now, answered: false, gate, received: 0, consumed: 0, ack_queued: None, ack_sent: 0, outbox: VecDeque::new(), sent: 0, acked: 0, blocked_since: None });
        Ok(device)
    }

    /// The devices a repeated offer would detach, as the host decides (§8.1 step 3).
    pub fn would_detach(&self, offer: Offer) -> BTreeMap<u32, u8> {
        let attached: Vec<Attached> = self.open.iter().map(|(&device, d)| Attached { device, speed: d.info.speed, categories: d.categories }).collect();
        caps_effect(offer, &attached)
    }

    /// One §8 message from the host. Messages in the wrong direction, before `UsbCaps`, or for a
    /// device that isn't attached are ignored (§8.3, §8.6).
    pub fn receive(&mut self, msg: UsbMsg, now: Instant) {
        if !self.usable {
            return;
        }
        match msg {
            UsbMsg::Caps { speeds, max_devices, categories } => {
                let o = Offer { speeds, max_devices, categories };
                if self.offer != Some(o) {
                    self.offer = Some(o);
                    if !self.offered_queued {
                        self.offered_queued = true;
                        self.events.push_back(Event::Offered(o));
                    }
                }
            }
            _ if self.offer.is_none() => {}
            UsbMsg::Attach { .. } => {} // C→H only
            UsbMsg::Data { device, data } => self.on_data(device, &data, now),
            UsbMsg::Ack { device, bytes } => self.on_ack(device, bytes),
            UsbMsg::Detach { device, reason, detail } => {
                if self.open.remove(&device).is_some() {
                    self.events.push_back(Event::Detached { device, reason, detail, by_host: true });
                }
            }
        }
    }

    fn on_data(&mut self, device: u32, data: &[u8], now: Instant) {
        let Some(d) = self.open.get_mut(&device) else { return };
        if !d.answered {
            d.answered = true;
            self.events.push_back(Event::Answered { device });
        }
        if data.is_empty() || data.len() > USB_DATA_MAX {
            return self.detach_with_event(device, USB_PROTOCOL, "bad data size");
        }
        let received = d.received + data.len() as u64;
        if received - d.ack_sent > USB_WINDOW {
            return self.detach_with_event(device, USB_PROTOCOL, "window exceeded");
        }
        d.received = received;
        let before = d.gate.commands_ready();
        d.gate.feed_commands(data);
        if let Some(c) = d.gate.close() {
            return self.detach_with_event(device, c.reason, "USB stream check failed");
        }
        if !d.gate.blocked() {
            d.blocked_since = None;
        } else if d.blocked_since.is_none() {
            d.blocked_since = Some(now);
        }
        if before == 0 && d.gate.commands_ready() > 0 {
            self.events.push_back(Event::Commands { device });
        }
    }

    fn on_ack(&mut self, device: u32, bytes: u64) {
        let Some(d) = self.open.get_mut(&device) else { return };
        if bytes < d.acked || bytes > d.sent {
            return self.detach_with_event(device, USB_PROTOCOL, "bad ack");
        }
        d.acked = bytes;
    }

    /// Checked commands for usbipd. They count as consumed (the driver writes them to the
    /// device's usbipd connection), and a `UsbAck` is queued (§8.4).
    pub fn take_commands(&mut self, device: u32) -> Vec<u8> {
        let Some(d) = self.open.get_mut(&device) else { return Vec::new() };
        let out = d.gate.take_commands();
        d.consumed += out.len() as u64;
        let last = d.ack_queued.unwrap_or(d.ack_sent);
        if d.consumed > last {
            // Everything consumable was just taken ("nothing more waits"), so ack now; ACK_EVERY
            // bounds what a slow writer leaves unacked when the driver takes in pieces.
            if d.gate.commands_ready() == 0 || d.consumed - last >= ACK_EVERY {
                d.ack_queued = Some(d.consumed);
            }
        }
        out
    }

    /// How many bytes of usbipd's replies the driver may read for `device` now: what the window
    /// leaves after what is already queued. Reading only this far keeps everything bounded.
    pub fn reply_room(&self, device: u32) -> usize {
        match self.open.get(&device) {
            Some(d) => (d.window_left() as usize).saturating_sub(d.outbox.len() + d.gate.replies_held()),
            None => 0,
        }
    }

    /// Bytes usbipd answered for `device`, at most `reply_room` (more detaches it with reason 7:
    /// the driver read past what it was allowed). Checked (a bad reply detaches it with reason 7),
    /// then queued for the host; a reply may also let a held-back submit through.
    pub fn from_usbipd(&mut self, device: u32, bytes: &[u8], now: Instant) {
        if bytes.len() > self.reply_room(device) {
            return self.detach_with_event(device, USB_IO, "read more of the USB sharing service's replies than the window allows");
        }
        let Some(d) = self.open.get_mut(&device) else { return };
        let before = d.gate.commands_ready();
        d.gate.feed_replies(bytes);
        if let Some(c) = d.gate.close() {
            let detail = if c.reason == USB_IO { "the USB sharing service sent an invalid reply" } else { "USB stream check failed" };
            return self.detach_with_event(device, c.reason, detail);
        }
        // Reply progress restarts the hold timer; a hold that ended stops it.
        if !d.gate.blocked() {
            d.blocked_since = None;
        } else if !bytes.is_empty() {
            d.blocked_since = Some(now);
        }
        let checked = d.gate.take_replies();
        d.outbox.extend(checked);
        if before == 0 && d.gate.commands_ready() > 0 {
            self.events.push_back(Event::Commands { device });
        }
    }

    /// The user detached the device (reason 0), or its local end ended: usbipd closed the
    /// connection (4 when the device was unplugged, else 7). Drops whatever is queued for it;
    /// no `Event::Detached` follows.
    pub fn detach(&mut self, device: u32, reason: u8, detail: &str) {
        if self.open.remove(&device).is_some() {
            self.detaches.push_back(UsbMsg::Detach { device, reason, detail: detail.into() });
        }
    }

    fn detach_with_event(&mut self, device: u32, reason: u8, detail: &str) {
        if self.open.contains_key(&device) {
            self.detach(device, reason, detail);
            self.events.push_back(Event::Detached { device, reason, detail: detail.into(), by_host: false });
        }
    }

    /// The timers: the attach timeout (§8.3; devices the host hasn't answered within
    /// `USB_ATTACH_TIMEOUT` are detached with reason 3), and the hold timeout (§8.5 rule 7; a
    /// device whose gate has held a submit back for `USB_HOLD_TIMEOUT` with no reply from usbipd
    /// meanwhile is detached with reason 6). Even a timeout loop can hit the limits. Anything
    /// queued behind the held submit, unlinks included, would otherwise wait indefinitely.
    pub fn tick(&mut self, now: Instant) {
        let late: Vec<u32> = self.open.iter().filter(|(_, d)| !d.answered && now.saturating_duration_since(d.attached_at) >= USB_ATTACH_TIMEOUT).map(|(&id, _)| id).collect();
        for device in late {
            self.detach_with_event(device, USB_UNAVAILABLE, "the Mac didn't answer");
        }
        let stuck: Vec<u32> = self.open.iter().filter(|(_, d)| d.blocked_since.is_some_and(|t| now.saturating_duration_since(t) >= USB_HOLD_TIMEOUT)).map(|(&id, _)| id).collect();
        for device in stuck {
            self.detach_with_event(device, USB_PROTOCOL, "USB requests stayed at the limit for 10 seconds without a reply");
        }
    }

    /// When `tick` next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let attach = self.open.values().filter(|d| !d.answered).map(|d| d.attached_at + USB_ATTACH_TIMEOUT);
        let hold = self.open.values().filter_map(|d| d.blocked_since).map(|t| t + USB_HOLD_TIMEOUT);
        attach.chain(hold).min()
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        match self.events.pop_front()? {
            // The offer as it is now, whatever changed since the event was queued.
            Event::Offered(o) => {
                self.offered_queued = false;
                Some(Event::Offered(self.offer.unwrap_or(o)))
            }
            e => Some(e),
        }
    }

    /// The next small message to write (`UsbAttach`, `UsbDetach`, `UsbAck`), with the control
    /// messages. An attach goes before anything about it.
    pub fn poll_control(&mut self) -> Option<UsbMsg> {
        if let Some(m) = self.attaches.pop_front().or_else(|| self.detaches.pop_front()) {
            return Some(m);
        }
        for (&device, d) in self.open.iter_mut() {
            if let Some(bytes) = d.ack_queued.take() {
                d.ack_sent = bytes;
                return Some(UsbMsg::Ack { device, bytes });
            }
        }
        None
    }

    /// The next `UsbData` (at most `USB_DATA_MAX`, within the window), devices served in turn,
    /// and whether it goes with the control messages (a security key or smart card) or with file
    /// chunks (§8.4 "Priority"). Nothing while an attach is still unwritten.
    pub fn poll_data(&mut self) -> Option<(UsbMsg, bool)> {
        if !self.attaches.is_empty() {
            return None;
        }
        let ids: Vec<u32> = self.open.range(self.last_data.saturating_add(1)..).chain(self.open.range(..=self.last_data)).map(|(&id, _)| id).collect();
        for device in ids {
            let d = self.open.get_mut(&device).expect("listed above");
            let n = d.outbox.len().min(USB_DATA_MAX).min(d.window_left() as usize);
            if n == 0 {
                continue;
            }
            let data: Vec<u8> = d.outbox.drain(..n).collect();
            d.sent += n as u64;
            self.last_data = device;
            return Some((UsbMsg::Data { device, data }, d.urgent()));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    mod idle_reads;

    use super::super::usbip::{build, USBIP_HEADER};
    use super::*;
    use std::time::Duration;

    const DEVID: u32 = 0x0001_000F;

    fn caps(max: u8) -> UsbMsg {
        UsbMsg::Caps { speeds: USB_SPEEDS_V1, max_devices: max, categories: USB_CATS_DEFAULT }
    }

    fn key(speed: u8) -> UsbDeviceInfo {
        UsbDeviceInfo { devid: DEVID, speed, vendor: 0x1050, product: 0x0407, num_interfaces: 3, configuration: 1, num_configurations: 1, name: "YubiKey".into(), ..Default::default() }
    }

    fn drain_control(v: &mut ViewerDevices) -> Vec<UsbMsg> {
        std::iter::from_fn(|| v.poll_control()).collect()
    }

    fn drain_events(v: &mut ViewerDevices) -> Vec<Event> {
        std::iter::from_fn(|| v.poll_event()).collect()
    }

    fn get_desc(seq: u32) -> Vec<u8> {
        build::submit(seq, DEVID, 1, 0, 18, [0x80, 6, 0, 1, 0, 0, 18, 0], &[], 0)
    }

    /// A session with one key attached and its UsbAttach written.
    fn attached(now: Instant) -> (ViewerDevices, u32) {
        let mut v = ViewerDevices::new(true);
        v.receive(caps(8), Instant::now());
        drain_events(&mut v);
        let id = v.attach(key(USB_SPEED_FULL), USB_CAT_HID | USB_CAT_SMART_CARD, now).unwrap();
        assert!(matches!(drain_control(&mut v)[..], [UsbMsg::Attach { device, .. }] if device == id));
        (v, id)
    }

    #[test]
    fn nothing_before_caps_and_nothing_when_unusable() {
        let now = Instant::now();
        let mut v = ViewerDevices::new(true);
        assert_eq!(v.attach(key(USB_SPEED_FULL), USB_CAT_HID, now), Err(USB_NOT_ENABLED));
        v.receive(UsbMsg::Data { device: 1, data: vec![1] }, Instant::now());
        assert_eq!((v.poll_event(), v.poll_control(), v.available()), (None, None, false));
        v.receive(caps(8), Instant::now());
        assert_eq!(drain_events(&mut v), vec![Event::Offered(Offer { speeds: USB_SPEEDS_V1, max_devices: 8, categories: USB_CATS_DEFAULT })]);
        v.receive(caps(8), Instant::now());
        assert_eq!(v.poll_event(), None, "the same offer again changes nothing");
        // A viewer whose switch is off ignores everything.
        let mut off = ViewerDevices::new(false);
        off.receive(caps(8), Instant::now());
        assert_eq!((off.poll_event(), off.offer(), off.attach(key(USB_SPEED_FULL), USB_CAT_HID, now)), (None, None, Err(USB_NOT_ENABLED)));
        // Wrong direction: UsbAttach from the host is ignored.
        v.receive(UsbMsg::Attach { device: 9, info: key(USB_SPEED_FULL) }, Instant::now());
        assert_eq!((v.poll_event(), v.devices().len()), (None, 0));
    }

    #[test]
    fn attach_follows_the_offer_and_ids_only_go_up() {
        let now = Instant::now();
        let mut v = ViewerDevices::new(true);
        v.receive(caps(2), Instant::now());
        assert_eq!(v.attach(key(USB_SPEED_SUPER), USB_CAT_HID, now), Err(USB_UNSUPPORTED));
        assert_eq!(v.attach(key(USB_SPEED_FULL), USB_CAT_HID, now), Ok(1));
        assert_eq!(v.attach(key(USB_SPEED_HIGH), USB_CAT_HID, now), Ok(2));
        assert_eq!(v.attach(key(USB_SPEED_LOW), USB_CAT_HID, now), Err(USB_TOO_MANY));
        v.detach(1, USB_DETACHED, "");
        assert_eq!(v.attach(key(USB_SPEED_LOW), USB_CAT_HID, now), Err(USB_TOO_MANY), "until its UsbDetach is written");
        let ctl = drain_control(&mut v);
        assert_eq!(ctl.len(), 3);
        assert_eq!(ctl[2], UsbMsg::Detach { device: 1, reason: USB_DETACHED, detail: String::new() });
        assert_eq!(v.attach(key(USB_SPEED_LOW), USB_CAT_HID, now), Ok(3), "a new id, never 1 again");
        // Withdrawn: nothing until an offer with both fields nonzero.
        v.receive(UsbMsg::Caps { speeds: USB_SPEEDS_V1, max_devices: 0, categories: USB_CATS_DEFAULT }, Instant::now());
        assert!(!v.available());
        assert_eq!(v.attach(key(USB_SPEED_FULL), USB_CAT_HID, now), Err(USB_NOT_ENABLED));
        assert_eq!(v.devices().len(), 2, "the host detaches them, not the viewer");
        assert_eq!(v.would_detach(v.offer().unwrap()).len(), 2);
    }

    #[test]
    fn commands_are_checked_relayed_and_acked() {
        let now = Instant::now();
        let (mut v, id) = attached(now);
        let mut cmd = get_desc(1);
        v.receive(UsbMsg::Data { device: id, data: cmd[..30].to_vec() }, Instant::now());
        assert_eq!(drain_events(&mut v), vec![Event::Answered { device: id }]);
        assert_eq!((v.take_commands(id), v.poll_control()), (Vec::new(), None), "an incomplete header is held, unconsumed");
        v.receive(UsbMsg::Data { device: id, data: cmd[30..].to_vec() }, Instant::now());
        assert_eq!(drain_events(&mut v), vec![Event::Commands { device: id }]);
        assert_eq!(v.take_commands(id), cmd);
        assert_eq!(v.poll_control(), Some(UsbMsg::Ack { device: id, bytes: USBIP_HEADER as u64 }));
        // usbipd's reply goes back to the host once checked.
        let reply = build::ret_submit(1, 0, 18, &[0x12; 18]);
        assert!(v.reply_room(id) >= reply.len());
        v.from_usbipd(id, &reply, Instant::now());
        assert_eq!(v.poll_data(), Some((UsbMsg::Data { device: id, data: reply.clone() }, true)), "a security key goes with control messages");
        // Another device's devid: detached with reason 9, and the host is told.
        cmd = build::submit(2, DEVID + 1, 1, 0, 8, [0; 8], &[], 0);
        v.receive(UsbMsg::Data { device: id, data: cmd }, Instant::now());
        assert_eq!(drain_events(&mut v), vec![Event::Detached { device: id, reason: USB_BAD_USBIP, detail: "USB stream check failed".into(), by_host: false }]);
        assert!(matches!(v.poll_control(), Some(UsbMsg::Detach { reason: USB_BAD_USBIP, .. })));
        // Stale messages for it are ignored.
        v.receive(UsbMsg::Data { device: id, data: get_desc(3) }, Instant::now());
        v.receive(UsbMsg::Detach { device: id, reason: 0, detail: String::new() }, Instant::now());
        assert_eq!((v.poll_event(), v.poll_control()), (None, None));
    }

    #[test]
    fn a_bad_usbipd_reply_detaches_with_reason_7() {
        let now = Instant::now();
        let (mut v, id) = attached(now);
        v.receive(UsbMsg::Data { device: id, data: get_desc(1) }, Instant::now());
        v.take_commands(id);
        drain_events(&mut v);
        v.from_usbipd(id, &build::ret_submit(9, 0, 0, &[]), Instant::now());
        assert!(matches!(drain_events(&mut v)[..], [Event::Detached { reason: USB_IO, by_host: false, .. }]));
        assert_eq!(v.poll_data(), None, "nothing unchecked reaches the host");
    }

    #[test]
    fn attach_timeout_is_ten_seconds_without_an_answer() {
        let t0 = Instant::now();
        let (mut v, id) = attached(t0);
        let other = v.attach(key(USB_SPEED_HIGH), USB_CAT_OTHER, t0 + Duration::from_secs(4)).unwrap();
        drain_control(&mut v);
        assert_eq!(v.next_deadline(), Some(t0 + USB_ATTACH_TIMEOUT));
        v.tick(t0 + Duration::from_millis(9_999));
        assert_eq!(v.poll_event(), None);
        v.receive(UsbMsg::Data { device: other, data: get_desc(1) }, Instant::now());
        drain_events(&mut v);
        v.tick(t0 + USB_ATTACH_TIMEOUT);
        assert_eq!(drain_events(&mut v), vec![Event::Detached { device: id, reason: USB_UNAVAILABLE, detail: "the Mac didn't answer".into(), by_host: false }]);
        assert_eq!(drain_control(&mut v), vec![UsbMsg::Detach { device: id, reason: USB_UNAVAILABLE, detail: "the Mac didn't answer".into() }]);
        assert_eq!(v.next_deadline(), None, "the answered device has no deadline");
        v.tick(t0 + Duration::from_secs(60));
        assert!(v.is_attached(other));
        // A host's refusal counts as an answer too.
        let (mut v, id) = attached(t0);
        v.receive(UsbMsg::Detach { device: id, reason: USB_NOT_ALLOWED, detail: "hid_input not allowed".into() }, Instant::now());
        assert!(matches!(drain_events(&mut v)[..], [Event::Detached { reason: USB_NOT_ALLOWED, by_host: true, .. }]));
        v.tick(t0 + Duration::from_secs(11));
        assert_eq!((v.poll_event(), v.poll_control()), (None, None), "nothing is sent in reply to UsbDetach");
    }

    #[test]
    fn flow_control_violations_detach_with_reason_6() {
        let now = Instant::now();
        for bad in [UsbMsg::Data { device: 1, data: Vec::new() }, UsbMsg::Data { device: 1, data: vec![0; USB_DATA_MAX + 1] }, UsbMsg::Ack { device: 1, bytes: 1 }] {
            let (mut v, id) = attached(now);
            assert_eq!(id, 1);
            v.receive(bad.clone(), Instant::now());
            assert!(matches!(v.poll_control(), Some(UsbMsg::Detach { device: 1, reason: USB_PROTOCOL, .. })), "{bad:?}");
        }
        // The host may be USB_WINDOW past the last ack, and no further: a long OUT whose bytes the
        // driver doesn't take stays unconsumed.
        let (mut v, id) = attached(now);
        v.receive(UsbMsg::Data { device: id, data: build::submit(1, DEVID, 0, 2, USB_URB_MAX, [0; 8], &[], 0) }, Instant::now());
        let mut total = USBIP_HEADER as u64;
        while total + USB_DATA_MAX as u64 <= USB_WINDOW {
            v.receive(UsbMsg::Data { device: id, data: vec![1; USB_DATA_MAX] }, Instant::now());
            total += USB_DATA_MAX as u64;
        }
        let room = (USB_WINDOW - total) as usize;
        v.receive(UsbMsg::Data { device: id, data: vec![1; room] }, Instant::now());
        assert!(v.is_attached(id), "exactly USB_WINDOW is allowed");
        assert_eq!(v.take_commands(id).len() as u64, USB_WINDOW);
        assert_eq!(v.poll_control(), Some(UsbMsg::Ack { device: id, bytes: USB_WINDOW }));
        v.receive(UsbMsg::Data { device: id, data: vec![1; USB_DATA_MAX] }, Instant::now());
        v.receive(UsbMsg::Data { device: id, data: vec![1; USB_DATA_MAX] }, Instant::now());
        assert!(v.is_attached(id), "the ack opened the window again");
        let (mut v, id) = attached(now);
        for _ in 0..16 {
            v.receive(UsbMsg::Data { device: id, data: vec![0; USB_DATA_MAX] }, Instant::now()); // not USB/IP: closes at once
        }
        assert!(!v.is_attached(id));
    }

    #[test]
    fn pending_limit_holds_back_and_the_window_pushes_back() {
        let now = Instant::now();
        let (mut v, id) = attached(now);
        // 65 interrupt INs: 64 go to usbipd, the 65th waits unconsumed.
        let mut cmds = Vec::new();
        for seq in 1..=65u32 {
            cmds.extend(build::submit(seq, DEVID, 1, 1, 8, [0; 8], &[], 4));
        }
        for chunk in cmds.chunks(USB_DATA_MAX) {
            v.receive(UsbMsg::Data { device: id, data: chunk.to_vec() }, Instant::now());
        }
        assert_eq!(v.take_commands(id).len(), 64 * USBIP_HEADER);
        assert_eq!(v.poll_control(), Some(UsbMsg::Ack { device: id, bytes: (64 * USBIP_HEADER) as u64 }));
        // A reply lets it through.
        v.from_usbipd(id, &build::ret_submit(1, 0, 0, &[]), Instant::now());
        assert!(drain_events(&mut v).contains(&Event::Commands { device: id }));
        assert_eq!(v.take_commands(id).len(), USBIP_HEADER);
        // Replies only as far as the window: the driver reads usbipd up to reply_room.
        assert_eq!(v.reply_room(id), USB_WINDOW as usize - USBIP_HEADER);
        while v.poll_data().is_some() {}
        assert_eq!(v.reply_room(id), USB_WINDOW as usize - USBIP_HEADER, "sent but not acked");
        v.receive(UsbMsg::Ack { device: id, bytes: USBIP_HEADER as u64 }, Instant::now());
        assert_eq!(v.reply_room(id), USB_WINDOW as usize);
    }

    #[test]
    fn data_from_other_devices_goes_with_file_chunks_round_robin() {
        let now = Instant::now();
        let mut v = ViewerDevices::new(true);
        v.receive(UsbMsg::Caps { speeds: USB_SPEEDS_V1, max_devices: 8, categories: USB_CATS_DEFINED }, Instant::now());
        let a = v.attach(key(USB_SPEED_FULL), USB_CAT_HID, now).unwrap();
        let b = v.attach(UsbDeviceInfo { devid: DEVID + 1, ..key(USB_SPEED_HIGH) }, USB_CAT_OTHER, now).unwrap();
        assert!(v.poll_data().is_none());
        drain_control(&mut v);
        for (dev, devid) in [(a, DEVID), (b, DEVID + 1)] {
            let mut c = Vec::new();
            for seq in 1..=40u32 {
                c.extend(build::submit(seq, devid, 1, 2, 1024, [0; 8], &[], 0));
            }
            v.receive(UsbMsg::Data { device: dev, data: c }, Instant::now());
            v.take_commands(dev);
            for seq in 1..=40u32 {
                v.from_usbipd(dev, &build::ret_submit(seq, 0, 1024, &[9; 1024]), Instant::now());
            }
        }
        let order: Vec<(u32, usize, bool)> = std::iter::from_fn(|| v.poll_data()).map(|(m, urgent)| match m {
            UsbMsg::Data { device, data } => (device, data.len(), urgent),
            _ => unreachable!(),
        })
        .collect();
        assert_eq!(order[..4], [(a, USB_DATA_MAX, true), (b, USB_DATA_MAX, false), (a, USB_DATA_MAX, true), (b, USB_DATA_MAX, false)]);
        let total: usize = order.iter().map(|o| o.1).sum();
        assert_eq!(total, 2 * 40 * (USBIP_HEADER + 1024));
    }

    #[test]
    fn host_flood_cannot_grow_the_reply_queues() {
        let now = Instant::now();
        let (mut v, id) = attached(now);
        for seq in 1..=10_000u32 {
            v.receive(UsbMsg::Data { device: id, data: build::submit(seq, DEVID, 1, 1, 8, [0; 8], &[], 4) }, Instant::now());
            v.take_commands(id);
            v.from_usbipd(id, &build::ret_submit(seq, 0, 0, &[]), Instant::now());
            while v.poll_data().is_some() {}
            v.receive(UsbMsg::Ack { device: id, bytes: seq as u64 * USBIP_HEADER as u64 }, Instant::now());
        }
        assert_eq!(drain_control(&mut v).len(), 1, "one ack per device");
    }

    #[test]
    fn a_hold_without_reply_progress_detaches_with_reason_6() {
        let t0 = Instant::now();
        let (mut v, id) = attached(t0);
        // 4 MiB pending, then a submit the gate holds and an unlink stuck behind it.
        let mut c: Vec<u8> = (1..=4u32).flat_map(|seq| build::submit(seq, DEVID, 1, 2, USB_URB_MAX, [0; 8], &[], 0)).collect();
        c.extend(build::submit(5, DEVID, 1, 2, 1, [0; 8], &[], 0));
        c.extend(build::unlink(6, DEVID, 1));
        v.receive(UsbMsg::Data { device: id, data: c }, t0);
        v.take_commands(id);
        drain_events(&mut v);
        assert_eq!(v.next_deadline(), Some(t0 + USB_HOLD_TIMEOUT));
        v.tick(t0 + Duration::from_secs(9));
        // Part of a reply is progress: the timer starts again.
        v.from_usbipd(id, &build::ret_submit(1, 0, 0, &[])[..20], t0 + Duration::from_secs(9));
        v.tick(t0 + Duration::from_secs(15));
        assert!(v.is_attached(id));
        assert_eq!(v.next_deadline(), Some(t0 + Duration::from_secs(9) + USB_HOLD_TIMEOUT));
        v.tick(t0 + Duration::from_secs(19));
        assert!(matches!(&drain_events(&mut v)[..], [Event::Detached { reason: USB_PROTOCOL, by_host: false, .. }]));
        assert!(matches!(drain_control(&mut v)[..], [UsbMsg::Detach { reason: USB_PROTOCOL, .. }]));
        // A hold that ends stops the timer.
        let (mut v, id) = attached(t0);
        let c: Vec<u8> = (1..=65u32).flat_map(|seq| build::submit(seq, DEVID, 1, 1, 8, [0; 8], &[], 4)).collect();
        v.receive(UsbMsg::Data { device: id, data: c }, t0);
        assert!(v.next_deadline().is_some());
        v.take_commands(id);
        v.from_usbipd(id, &build::ret_submit(1, 0, 0, &[]), t0);
        assert_eq!(v.next_deadline(), None);
    }

    #[test]
    fn the_gate_notices_a_keyboard_in_the_configuration() {
        let now = Instant::now();
        let (mut v, id) = attached(now);
        let config_read = |seq| build::submit(seq, DEVID, 1, 0, 255, [0x80, 6, 0, 2, 0, 0, 255, 0], &[], 0);
        let mut config = vec![9u8, 2, 34, 0, 1, 1, 0, 0x80, 50];
        config.extend([9, 4, 0, 0, 1, 3, 1, 1, 0]); // HID boot keyboard
        // The 9-byte header read first, then the full one, the reply fed a byte at a time.
        v.receive(UsbMsg::Data { device: id, data: config_read(1) }, now);
        v.take_commands(id);
        v.from_usbipd(id, &build::ret_submit(1, 0, 9, &config[..9]), now);
        assert!(!v.devices()[0].boot_or_storage);
        v.receive(UsbMsg::Data { device: id, data: config_read(2) }, now);
        v.take_commands(id);
        for b in build::ret_submit(2, 0, config.len() as u32, &config) {
            v.from_usbipd(id, &[b], now);
        }
        assert!(v.devices()[0].boot_or_storage);
        // Another read (not a configuration) with the same bytes: not looked at.
        let (mut v, id) = attached(now);
        v.receive(UsbMsg::Data { device: id, data: build::submit(1, DEVID, 1, 0, 255, [0x80, 6, 0, 1, 0, 0, 255, 0], &[], 0) }, now);
        v.take_commands(id);
        v.from_usbipd(id, &build::ret_submit(1, 0, config.len() as u32, &config), now);
        assert!(!v.devices()[0].boot_or_storage);
    }

    #[test]
    fn reading_past_reply_room_detaches_with_reason_7() {
        let now = Instant::now();
        let (mut v, id) = attached(now);
        v.receive(UsbMsg::Data { device: id, data: get_desc(1) }, now);
        drain_events(&mut v);
        let room = v.reply_room(id);
        v.from_usbipd(id, &vec![0; room + 1], now);
        assert!(matches!(&drain_events(&mut v)[..], [Event::Detached { reason: USB_IO, .. }]));
        assert!(!v.is_attached(id));
    }

    #[test]
    fn repeated_offers_queue_one_event() {
        let mut v = ViewerDevices::new(true);
        let t = Instant::now();
        for k in 0..1000u32 {
            let max_devices = if k % 2 == 0 { 8 } else { 4 };
            v.receive(UsbMsg::Caps { speeds: USB_SPEEDS_V1, max_devices, categories: USB_CATS_DEFAULT }, t);
        }
        assert_eq!(drain_events(&mut v), vec![Event::Offered(Offer { speeds: USB_SPEEDS_V1, max_devices: 4, categories: USB_CATS_DEFAULT })], "one event, with the offer as it is now");
        v.receive(UsbMsg::Caps { speeds: USB_SPEEDS_V1, max_devices: 8, categories: USB_CATS_DEFAULT }, t);
        assert_eq!(drain_events(&mut v).len(), 1, "a later change queues one again");
    }
}

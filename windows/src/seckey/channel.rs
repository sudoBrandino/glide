//! The viewer's side of the security-key channels (PROTOCOL.md §7.2–7.5), sans-IO: the session
//! feeds it the host's §7 messages (`receive`) and the user's choice (`set_user_kinds`), the
//! endpoint driver moves stream bytes in and out (`consume`, `send`, `finish`, `close`), and the
//! session writes what it hands back (`poll_control` first, `poll_data` only when no input or
//! control message is waiting, §7.5 "Priority"). No sockets, no clocks: one instance per session,
//! dropped when the session ends (which closes everything, §7.4 "Session end").
//!
//! What it enforces:
//! - Negotiation (§7.2): nothing before the first `SkCaps`; the user's kinds are kept within the
//!   latest offer, a kind the host withdraws is forgotten (the user has to switch it on again), and
//!   the enabled set is the latest `SkCaps` ∩ the latest `SkEnable`. A kind leaving it closes its
//!   channels with reason 1 on this side too.
//! - Channels (§7.4): ids strictly increasing over every `SkOpen` seen (accepted or refused),
//!   `SK_MAX_CHANNELS`, refusals with reasons 1 and 5, stale messages ignored.
//! - Flow control (§7.5): `SK_WINDOW` per channel and direction both ways, `SK_DATA_MAX` per
//!   `SkData`, an ack once the channel's input is drained or every `SK_WINDOW / 4` consumed, and
//!   violations closing the channel with reason 6.
//! - Bounded replies (§7.5): at most one `SkAck` queued per channel (a newer one replaces it), at
//!   most `SK_MAX_CHANNELS` refusals queued (an `SkOpen` beyond that is ignored without a reply),
//!   and at most one `SkClose` per open channel, so nothing the host sends makes the queues grow
//!   without bound.
//!
//! The endpoint (the local agent, later `webauthn.dll` or the key) and everything a kind reads
//! from the stream (confirmation, filtering) sit outside, in the driver.

use std::collections::{BTreeMap, VecDeque};

use super::proto::*;

/// Ack at least every this many consumed bytes (§7.5).
const ACK_EVERY: u64 = SK_WINDOW / 4;

/// What the driver has to act on, in order (`ViewerChannels::poll_event`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The host's offer changed (`SkCaps`): `kinds` is what the user may switch on now (already
    /// limited to what this viewer may use). The session menu shows the switch for these.
    Offered { kinds: u32 },
    /// The host opened a channel. Connect its endpoint (stream data waits in the channel until it
    /// is consumed), or refuse it with `close` and a reason (3 no endpoint, 4 declined, 2 policy,
    /// 8 rate limited). `label` is informational: never show it as fact (§7.3).
    Opened { channel: u32, kind: u8, label: String },
    /// Stream bytes are waiting on a channel that had none (`consume` them).
    Readable { channel: u32 },
    /// The channel is gone and its local end should close: the host closed it (`by_host`), or
    /// this side did on a protocol error (reason 6) or because its kind was disabled (reason 1).
    /// Not sent for the driver's own `close` / `finish`.
    Closed { channel: u32, reason: u8, detail: String, by_host: bool },
}

struct Channel {
    kind: u8,
    /// Received stream bytes not consumed yet. At most `SK_WINDOW` (larger is a violation).
    inbox: VecDeque<u8>,
    /// Stream bytes received on this channel.
    received: u64,
    /// Stream bytes consumed (passed to the endpoint): what `SkAck` reports.
    consumed: u64,
    /// The `SkAck` waiting to be written, if any (one per channel: a newer one replaces it).
    ack_queued: Option<u64>,
    /// The last `SkAck` written: the host may be `SK_WINDOW` ahead of it.
    ack_sent: u64,
    /// Bytes the endpoint gave us that aren't in an `SkData` yet.
    outbox: VecDeque<u8>,
    /// Stream bytes sent (in `SkData` handed to the session).
    sent: u64,
    /// The host's latest `SkAck` for this channel.
    acked: u64,
    /// `finish` was called: send what is left of `outbox`, then `SkClose` reason 0.
    finishing: bool,
}

impl Channel {
    fn new(kind: u8) -> Channel {
        Channel {
            kind,
            inbox: VecDeque::new(),
            received: 0,
            consumed: 0,
            ack_queued: None,
            ack_sent: 0,
            outbox: VecDeque::new(),
            sent: 0,
            acked: 0,
            finishing: false,
        }
    }

    /// Bytes this side may still put on the wire before the host acks more.
    fn window_left(&self) -> u64 {
        SK_WINDOW - (self.sent - self.acked)
    }
}

/// The security-key channels of one viewer session (see the module comment).
pub struct ViewerChannels {
    /// Kinds this viewer may enable at all (`seckey::usable_kinds`: its switch, the session's
    /// permissions, what is implemented).
    usable: u32,
    /// The latest `SkCaps.kinds`; None until the first one (§7.7: ignore everything before).
    caps: Option<u32>,
    /// The latest `SkEnable.kinds` this side sent (or queued): the user's choice, always within
    /// the latest offer.
    enable: u32,
    /// An `SkEnable` with `enable` is waiting to be written.
    enable_queued: bool,
    /// Highest `SkOpen` id seen, accepted or refused (§7.4).
    max_id: u32,
    open: BTreeMap<u32, Channel>,
    /// `SkClose` for channels that were open (at most one per channel, so at most
    /// `SK_MAX_CHANNELS` + the ones closed since the last poll).
    closes: VecDeque<SkMsg>,
    /// `SkClose` refusing an `SkOpen` (at most `SK_MAX_CHANNELS`).
    refusals: VecDeque<SkMsg>,
    events: VecDeque<Event>,
    /// The channel `poll_data` served last (round robin).
    last_data: u32,
}

impl ViewerChannels {
    /// `usable`: the kinds this viewer may enable in this session (`seckey::usable_kinds`).
    pub fn new(usable: u32) -> ViewerChannels {
        ViewerChannels {
            usable: usable & SK_KINDS_DEFINED,
            caps: None,
            enable: 0,
            enable_queued: false,
            max_id: 0,
            open: BTreeMap::new(),
            closes: VecDeque::new(),
            refusals: VecDeque::new(),
            events: VecDeque::new(),
            last_data: 0,
        }
    }

    /// The kinds the user may switch on now: the latest offer this viewer may use (0 before
    /// `SkCaps`).
    pub fn offered(&self) -> u32 {
        self.caps.unwrap_or(0) & self.usable
    }

    /// The kinds the user switched on (and that are still offered).
    pub fn user_kinds(&self) -> u32 {
        self.enable
    }

    /// The enabled set (§7.2): the latest `SkCaps` ∩ the latest `SkEnable`.
    pub fn enabled(&self) -> u32 {
        self.caps.unwrap_or(0) & self.enable
    }

    /// Open channels and their kinds.
    pub fn channels(&self) -> impl Iterator<Item = (u32, u8)> + '_ {
        self.open.iter().map(|(&id, c)| (id, c.kind))
    }

    pub fn is_open(&self, channel: u32) -> bool {
        self.open.contains_key(&channel)
    }

    /// The user switched kinds on or off for this session (the session menu). Kept within the
    /// latest offer; ignored before `SkCaps` (nothing to enable yet, §7.2 step 4). Channels of a
    /// kind switched off close with reason 1.
    pub fn set_user_kinds(&mut self, kinds: u32) {
        if self.caps.is_none() {
            return;
        }
        self.set_enable(kinds & self.offered());
    }

    fn set_enable(&mut self, kinds: u32) {
        if kinds == self.enable {
            return;
        }
        self.enable = kinds;
        self.enable_queued = true;
        self.close_disabled();
    }

    /// Close every channel whose kind left the enabled set (§7.2 step 5: both sides send reason 1).
    fn close_disabled(&mut self) {
        let enabled = self.enabled();
        let gone: Vec<u32> = self.open.iter().filter(|(_, c)| enabled & kind_bit(c.kind) == 0).map(|(&id, _)| id).collect();
        for id in gone {
            self.close_with_event(id, SK_CLOSE_NOT_ENABLED, "kind not enabled");
        }
    }

    /// One §7 message from the host. Messages in the wrong direction, before `SkCaps`, or for a
    /// channel that isn't open are ignored (§7.4, §7.7).
    pub fn receive(&mut self, msg: SkMsg) {
        match msg {
            SkMsg::Caps { kinds } => self.on_caps(kinds),
            _ if self.caps.is_none() => {}
            SkMsg::Enable { .. } => {} // C→H only
            SkMsg::Open { channel, kind, label } => self.on_open(channel, kind, label),
            SkMsg::Data { channel, data } => self.on_data(channel, &data),
            SkMsg::Ack { channel, bytes } => self.on_ack(channel, bytes),
            SkMsg::Close { channel, reason, detail } => {
                if self.open.remove(&channel).is_some() {
                    self.events.push_back(Event::Closed { channel, reason, detail, by_host: true });
                }
            }
        }
    }

    fn on_caps(&mut self, kinds: u32) {
        let before = self.offered();
        self.caps = Some(kinds);
        let offered = self.offered();
        if offered != before {
            self.events.push_back(Event::Offered { kinds: offered });
        }
        // A withdrawn kind loses the user's choice, and its channels close (§7.2 steps 4–5).
        self.set_enable(self.enable & offered);
        self.close_disabled();
    }

    fn on_open(&mut self, channel: u32, kind: u8, label: String) {
        if channel == 0 || channel <= self.max_id {
            return; // not newer than every id seen: stale or bogus, no reply (§7.4)
        }
        self.max_id = channel;
        if self.enabled() & kind_bit(kind) == 0 {
            self.refuse(channel, SK_CLOSE_NOT_ENABLED, "kind not enabled");
        } else if self.open.len() + self.closes.len() >= SK_MAX_CHANNELS {
            // A channel whose SkClose isn't written yet is still open on the host's side, so it
            // counts: this also keeps `closes` at most SK_MAX_CHANNELS (closing moves a channel
            // from `open` to `closes`), whatever a host that never reads sends (§7.5).
            self.refuse(channel, SK_CLOSE_TOO_MANY, "too many channels");
        } else {
            self.open.insert(channel, Channel::new(kind));
            self.events.push_back(Event::Opened { channel, kind, label });
        }
    }

    /// Queue a refusal, unless `SK_MAX_CHANNELS` are already waiting: then the `SkOpen` gets no
    /// reply (§7.5 "Bounded replies").
    fn refuse(&mut self, channel: u32, reason: u8, detail: &str) {
        if self.refusals.len() < SK_MAX_CHANNELS {
            self.refusals.push_back(SkMsg::Close { channel, reason, detail: detail.into() });
        }
    }

    fn on_data(&mut self, channel: u32, data: &[u8]) {
        let Some(c) = self.open.get_mut(&channel) else { return };
        if data.is_empty() || data.len() > SK_DATA_MAX {
            return self.close_with_event(channel, SK_CLOSE_PROTOCOL, "bad data size");
        }
        let received = c.received + data.len() as u64;
        if received - c.ack_sent > SK_WINDOW {
            return self.close_with_event(channel, SK_CLOSE_PROTOCOL, "window exceeded");
        }
        c.received = received;
        if c.finishing {
            return; // the endpoint is gone: nothing will consume it, and nothing is acked
        }
        let was_empty = c.inbox.is_empty();
        c.inbox.extend(data);
        if was_empty {
            self.events.push_back(Event::Readable { channel });
        }
    }

    fn on_ack(&mut self, channel: u32, bytes: u64) {
        let Some(c) = self.open.get_mut(&channel) else { return };
        if bytes < c.acked || bytes > c.sent {
            return self.close_with_event(channel, SK_CLOSE_PROTOCOL, "bad ack");
        }
        c.acked = bytes;
    }

    /// Stream bytes waiting on `channel`. `Event::Readable` comes only when a channel with nothing
    /// waiting gets data, so the driver checks this again whenever its endpoint can take more.
    pub fn pending(&self, channel: u32) -> usize {
        self.open.get(&channel).map_or(0, |c| c.inbox.len())
    }

    /// Take up to `max` waiting bytes of `channel` for its endpoint. They count as consumed, and
    /// an `SkAck` is queued once the channel has nothing more waiting or `SK_WINDOW / 4` were
    /// consumed since the last one (§7.5).
    pub fn consume(&mut self, channel: u32, max: usize) -> Vec<u8> {
        let Some(c) = self.open.get_mut(&channel) else { return Vec::new() };
        let n = max.min(c.inbox.len());
        let out: Vec<u8> = c.inbox.drain(..n).collect();
        c.consumed += n as u64;
        let last = c.ack_queued.unwrap_or(c.ack_sent);
        if c.consumed > last && (c.inbox.is_empty() || c.consumed - last >= ACK_EVERY) {
            c.ack_queued = Some(c.consumed);
        }
        out
    }

    /// How many bytes `send` would take for `channel` now: what the window leaves after what is
    /// already queued. The driver reads its endpoint only this far, so nothing grows unbounded.
    pub fn send_room(&self, channel: u32) -> usize {
        match self.open.get(&channel) {
            Some(c) if !c.finishing => (c.window_left() as usize).saturating_sub(c.outbox.len()),
            _ => 0,
        }
    }

    /// Queue stream bytes from the endpoint for the host. Takes at most `send_room` bytes and
    /// returns how many it took (0 for a channel that isn't open or is finishing).
    pub fn send(&mut self, channel: u32, data: &[u8]) -> usize {
        let n = data.len().min(self.send_room(channel));
        if let Some(c) = self.open.get_mut(&channel) {
            c.outbox.extend(&data[..n]);
        }
        n
    }

    /// The endpoint closed its end (EOF): send what is queued, then `SkClose` reason 0. Data the
    /// host sends meanwhile is dropped.
    pub fn finish(&mut self, channel: u32) {
        let Some(c) = self.open.get_mut(&channel) else { return };
        c.finishing = true;
        c.inbox.clear();
        c.ack_queued = None;
        if c.outbox.is_empty() {
            self.close_quiet(channel, SK_CLOSE_CLOSED, "");
        }
    }

    /// Close (or refuse, right after `Event::Opened`) a channel now, dropping whatever is queued
    /// on it: an endpoint error, the user declining, a rate limit. No `Event::Closed` follows.
    pub fn close(&mut self, channel: u32, reason: u8, detail: &str) {
        self.close_quiet(channel, reason, detail);
    }

    fn close_quiet(&mut self, channel: u32, reason: u8, detail: &str) {
        if self.open.remove(&channel).is_some() {
            self.closes.push_back(SkMsg::Close { channel, reason, detail: detail.into() });
        }
    }

    fn close_with_event(&mut self, channel: u32, reason: u8, detail: &str) {
        if self.open.contains_key(&channel) {
            self.close_quiet(channel, reason, detail);
            self.events.push_back(Event::Closed { channel, reason, detail: detail.into(), by_host: false });
        }
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// The next small message to write (`SkEnable`, `SkClose`, refusals, `SkAck`), queued with
    /// control messages (§7.5 "Priority").
    pub fn poll_control(&mut self) -> Option<SkMsg> {
        if self.enable_queued {
            self.enable_queued = false;
            return Some(SkMsg::Enable { kinds: self.enable });
        }
        if let Some(m) = self.closes.pop_front().or_else(|| self.refusals.pop_front()) {
            return Some(m);
        }
        for (&channel, c) in self.open.iter_mut() {
            if let Some(bytes) = c.ack_queued.take() {
                c.ack_sent = bytes;
                return Some(SkMsg::Ack { channel, bytes });
            }
        }
        None
    }

    /// The next `SkData` (at most `SK_DATA_MAX`, within the window), channels served in turn. A
    /// finishing channel whose queue drained is closed here (its `SkClose` comes from the next
    /// `poll_control`).
    pub fn poll_data(&mut self) -> Option<SkMsg> {
        let ids: Vec<u32> = self.open.range(self.last_data.saturating_add(1)..).chain(self.open.range(..=self.last_data)).map(|(&id, _)| id).collect();
        for channel in ids {
            let c = self.open.get_mut(&channel).expect("listed above");
            let n = c.outbox.len().min(SK_DATA_MAX).min(c.window_left() as usize);
            if n == 0 {
                continue;
            }
            let data: Vec<u8> = c.outbox.drain(..n).collect();
            c.sent += n as u64;
            if c.finishing && c.outbox.is_empty() {
                self.close_quiet(channel, SK_CLOSE_CLOSED, "");
            }
            self.last_data = channel;
            return Some(SkMsg::Data { channel, data });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: u32 = kind_bit(SK_KIND_SSH_AGENT);
    const CTAP: u32 = kind_bit(SK_KIND_CTAP);

    fn open(channel: u32) -> SkMsg {
        SkMsg::Open { channel, kind: SK_KIND_SSH_AGENT, label: "ssh".into() }
    }

    fn data(channel: u32, n: usize) -> SkMsg {
        SkMsg::Data { channel, data: vec![0x5a; n] }
    }

    fn drain_control(v: &mut ViewerChannels) -> Vec<SkMsg> {
        std::iter::from_fn(|| v.poll_control()).collect()
    }

    fn drain_events(v: &mut ViewerChannels) -> Vec<Event> {
        std::iter::from_fn(|| v.poll_event()).collect()
    }

    /// A session with ssh-agent offered and switched on, control queue drained.
    fn enabled() -> ViewerChannels {
        let mut v = ViewerChannels::new(AGENT);
        v.receive(SkMsg::Caps { kinds: AGENT });
        v.set_user_kinds(AGENT);
        assert_eq!(drain_control(&mut v), vec![SkMsg::Enable { kinds: AGENT }]);
        drain_events(&mut v);
        v
    }

    #[test]
    fn nothing_before_caps_and_nothing_enabled_until_the_user_says_so() {
        let mut v = ViewerChannels::new(AGENT);
        v.set_user_kinds(AGENT);
        v.receive(open(1));
        v.receive(data(1, 5));
        assert_eq!((v.offered(), v.enabled(), v.poll_control(), v.poll_event()), (0, 0, None, None));

        v.receive(SkMsg::Caps { kinds: AGENT | CTAP });
        assert_eq!(drain_events(&mut v), vec![Event::Offered { kinds: AGENT }], "ctap isn't usable here");
        assert_eq!((v.enabled(), v.poll_control()), (0, None), "the choice before SkCaps is not kept");
        // An SkOpen before the user switched the kind on is refused, reason 1.
        v.receive(open(1));
        assert_eq!(drain_control(&mut v), vec![SkMsg::Close { channel: 1, reason: SK_CLOSE_NOT_ENABLED, detail: "kind not enabled".into() }]);
        v.set_user_kinds(AGENT | CTAP);
        assert_eq!(drain_control(&mut v), vec![SkMsg::Enable { kinds: AGENT }], "only offered, usable kinds");
        v.set_user_kinds(AGENT);
        assert_eq!(v.poll_control(), None, "no change, no SkEnable");
        // Wrong direction: SkEnable from the host is ignored.
        v.receive(SkMsg::Enable { kinds: 0 });
        assert_eq!(v.enabled(), AGENT);
    }

    #[test]
    fn open_then_close_churn_without_reading_stays_bounded() {
        let mut v = enabled();
        for id in 1..=10_000u32 {
            v.receive(open(id));
            v.receive(SkMsg::Data { channel: id, data: Vec::new() }); // reason 6 closes it
            drain_events(&mut v);
        }
        let queued = drain_control(&mut v);
        assert!(queued.len() <= 2 * SK_MAX_CHANNELS, "{} replies queued", queued.len());
        // Once read, channels open again.
        v.receive(open(20_000));
        assert!(drain_events(&mut v).contains(&Event::Opened { channel: 20_000, kind: SK_KIND_SSH_AGENT, label: "ssh".into() }));
    }

    #[test]
    fn withdrawn_kind_forgets_the_choice_and_closes_its_channels() {
        let mut v = enabled();
        v.receive(open(1));
        v.receive(open(2));
        drain_events(&mut v);
        v.receive(SkMsg::Caps { kinds: 0 });
        let ctl = drain_control(&mut v);
        assert_eq!(ctl[0], SkMsg::Enable { kinds: 0 });
        assert_eq!(ctl[1..].iter().map(|m| m.channel().unwrap()).collect::<Vec<_>>(), vec![1, 2]);
        assert!(ctl[1..].iter().all(|m| matches!(m, SkMsg::Close { reason: SK_CLOSE_NOT_ENABLED, .. })));
        let ev = drain_events(&mut v);
        assert_eq!(ev[0], Event::Offered { kinds: 0 });
        assert!(matches!(ev[1], Event::Closed { channel: 1, reason: SK_CLOSE_NOT_ENABLED, by_host: false, .. }));
        // Offered again: it stays off until the user switches it on again.
        v.receive(SkMsg::Caps { kinds: AGENT });
        assert_eq!((v.enabled(), v.user_kinds(), v.poll_control()), (0, 0, None));
        v.receive(open(3));
        assert!(matches!(v.poll_control(), Some(SkMsg::Close { channel: 3, reason: SK_CLOSE_NOT_ENABLED, .. })));
    }

    #[test]
    fn user_switching_off_closes_from_this_side_and_crossing_messages_are_stale() {
        let mut v = enabled();
        v.receive(open(4));
        drain_events(&mut v);
        v.set_user_kinds(0);
        assert_eq!(drain_control(&mut v), vec![SkMsg::Enable { kinds: 0 }, SkMsg::Close { channel: 4, reason: SK_CLOSE_NOT_ENABLED, detail: "kind not enabled".into() }]);
        // The host's own SkClose, data and acks for it cross ours: ignored.
        v.receive(data(4, 10));
        v.receive(SkMsg::Ack { channel: 4, bytes: 0 });
        v.receive(SkMsg::Close { channel: 4, reason: SK_CLOSE_NOT_ENABLED, detail: String::new() });
        assert_eq!((v.poll_control(), drain_events(&mut v).len()), (None, 1), "only the local Closed event");
        // Switched off and on again: an SkOpen accepted in between is closed by the host's SkClose.
        v.set_user_kinds(AGENT);
        v.receive(open(5));
        drain_control(&mut v);
        drain_events(&mut v);
        v.receive(SkMsg::Close { channel: 5, reason: SK_CLOSE_NOT_ENABLED, detail: String::new() });
        assert!(!v.is_open(5));
        assert_eq!(drain_events(&mut v), vec![Event::Closed { channel: 5, reason: SK_CLOSE_NOT_ENABLED, detail: String::new(), by_host: true }]);
        assert_eq!(v.poll_control(), None, "nothing is sent in reply to SkClose");
    }

    #[test]
    fn ids_only_go_up_including_refused_ones() {
        let mut v = enabled();
        v.receive(open(0));
        v.receive(SkMsg::Open { channel: 3, kind: SK_KIND_CTAP, label: String::new() });
        assert!(matches!(v.poll_control(), Some(SkMsg::Close { channel: 3, reason: SK_CLOSE_NOT_ENABLED, .. })));
        for id in [3, 2, 0] {
            v.receive(open(id));
        }
        assert_eq!((v.poll_control(), v.channels().count()), (None, 0), "id 0 and ids not above 3 get no reply");
        v.receive(open(7));
        assert_eq!(drain_events(&mut v), vec![Event::Opened { channel: 7, kind: SK_KIND_SSH_AGENT, label: "ssh".into() }]);
        v.close(7, SK_CLOSE_UNAVAILABLE, "no agent");
        v.receive(open(7));
        assert_eq!(drain_control(&mut v), vec![SkMsg::Close { channel: 7, reason: SK_CLOSE_UNAVAILABLE, detail: "no agent".into() }], "a closed id is never reopened");
        assert_eq!(v.poll_event(), None, "the driver's own close has no event");
    }

    #[test]
    fn at_most_eight_channels_and_eight_queued_refusals() {
        let mut v = enabled();
        for id in 1..=8 {
            v.receive(open(id));
        }
        assert_eq!(v.channels().count(), SK_MAX_CHANNELS);
        for id in 9..=20 {
            v.receive(open(id));
        }
        let ctl = drain_control(&mut v);
        assert_eq!(ctl.len(), SK_MAX_CHANNELS, "refusals beyond 8 queued are dropped");
        assert!(ctl.iter().all(|m| matches!(m, SkMsg::Close { reason: SK_CLOSE_TOO_MANY, .. })));
        assert_eq!(ctl.iter().map(|m| m.channel().unwrap()).collect::<Vec<_>>(), (9..=16).collect::<Vec<_>>());
        // Once written, refusals are answered again; a freed slot accepts.
        v.receive(open(21));
        assert!(matches!(v.poll_control(), Some(SkMsg::Close { channel: 21, reason: SK_CLOSE_TOO_MANY, .. })));
        v.receive(SkMsg::Close { channel: 1, reason: SK_CLOSE_CLOSED, detail: String::new() });
        v.receive(open(22));
        assert!(v.is_open(22));
    }

    #[test]
    fn data_waits_for_the_endpoint_and_acks_follow_the_rules() {
        let mut v = enabled();
        v.receive(open(1));
        v.receive(SkMsg::Data { channel: 1, data: b"\0\0\0\x01\x0b".to_vec() });
        v.receive(data(1, 3));
        assert_eq!(drain_events(&mut v), vec![Event::Opened { channel: 1, kind: SK_KIND_SSH_AGENT, label: "ssh".into() }, Event::Readable { channel: 1 }], "one Readable until drained");
        assert_eq!(v.poll_control(), None, "nothing consumed, nothing acked");
        assert_eq!(v.consume(1, 5), b"\0\0\0\x01\x0b");
        assert_eq!(v.poll_control(), None, "bytes still waiting, < 64 KiB consumed");
        assert_eq!(v.consume(1, 100).len(), 3);
        assert_eq!(v.poll_control(), Some(SkMsg::Ack { channel: 1, bytes: 8 }), "drained");
        assert_eq!(v.poll_control(), None);
        v.receive(data(1, 1));
        assert_eq!(v.poll_event(), Some(Event::Readable { channel: 1 }));

        // A full window: an ack every 64 KiB consumed, and the newest replaces a queued one.
        let mut v = enabled();
        v.receive(open(1));
        for _ in 0..16 {
            v.receive(data(1, SK_DATA_MAX));
        }
        assert!(v.is_open(1), "exactly SK_WINDOW is allowed");
        v.consume(1, 64 << 10);
        v.consume(1, 64 << 10);
        assert_eq!(drain_control(&mut v), vec![SkMsg::Ack { channel: 1, bytes: 128 << 10 }], "one ack queued per channel");
        v.consume(1, 1000);
        assert_eq!(v.poll_control(), None);
        // The host may now be SK_WINDOW past the 128 KiB ack.
        for _ in 0..8 {
            v.receive(data(1, SK_DATA_MAX));
        }
        assert!(v.is_open(1));
        v.receive(data(1, 1));
        assert!(!v.is_open(1), "one byte past the window");
        assert_eq!(v.poll_control(), Some(SkMsg::Close { channel: 1, reason: SK_CLOSE_PROTOCOL, detail: "window exceeded".into() }));
    }

    #[test]
    fn violations_close_with_reason_6() {
        for bad in [data(1, 0), data(1, SK_DATA_MAX + 1), SkMsg::Ack { channel: 1, bytes: 1 }] {
            let mut v = enabled();
            v.receive(open(1));
            drain_events(&mut v);
            v.receive(bad.clone());
            assert!(matches!(v.poll_control(), Some(SkMsg::Close { channel: 1, reason: SK_CLOSE_PROTOCOL, .. })), "{bad:?}");
            assert!(matches!(v.poll_event(), Some(Event::Closed { reason: SK_CLOSE_PROTOCOL, by_host: false, .. })));
        }
        // An ack lower than an earlier one.
        let mut v = enabled();
        v.receive(open(1));
        v.send(1, &[1; 100]);
        v.poll_data().unwrap();
        v.receive(SkMsg::Ack { channel: 1, bytes: 60 });
        v.receive(SkMsg::Ack { channel: 1, bytes: 100 });
        assert!(v.is_open(1));
        v.receive(SkMsg::Ack { channel: 1, bytes: 99 });
        assert!(!v.is_open(1));
    }

    #[test]
    fn sending_stays_in_the_window_and_in_bounded_chunks() {
        let mut v = enabled();
        v.receive(open(1));
        v.receive(open(2));
        assert_eq!(v.send_room(1), SK_WINDOW as usize);
        assert_eq!(v.send(1, &vec![1; 300 << 10]), 256 << 10, "only what fits the window");
        assert_eq!((v.send_room(1), v.send(1, b"x")), (0, 0));
        v.send(2, b"answer");
        let mut sizes = Vec::new();
        while let Some(SkMsg::Data { channel, data }) = v.poll_data() {
            sizes.push((channel, data.len()));
        }
        assert_eq!(sizes[..3], [(1, SK_DATA_MAX), (2, 6), (1, SK_DATA_MAX)], "round robin");
        assert_eq!(sizes.len(), 17);
        assert_eq!(v.poll_data(), None, "window full until the host acks");
        v.receive(SkMsg::Ack { channel: 1, bytes: 20000 });
        assert_eq!(v.send_room(1), 20000);
        assert_eq!(v.send(9, b"x"), 0, "not open");
    }

    #[test]
    fn finish_flushes_then_closes() {
        let mut v = enabled();
        v.receive(open(1));
        v.send(1, &[7; SK_DATA_MAX + 10]);
        v.finish(1);
        assert_eq!(v.send(1, b"late"), 0);
        v.receive(data(1, 4)); // the host's data after the endpoint is gone is dropped
        assert_eq!(v.pending(1), 0);
        assert!(matches!(v.poll_data(), Some(SkMsg::Data { channel: 1, ref data }) if data.len() == SK_DATA_MAX));
        assert_eq!(v.poll_control(), None, "not closed while data is queued");
        assert!(matches!(v.poll_data(), Some(SkMsg::Data { channel: 1, ref data }) if data.len() == 10));
        assert_eq!(drain_control(&mut v), vec![SkMsg::Close { channel: 1, reason: SK_CLOSE_CLOSED, detail: String::new() }]);
        assert!(!v.is_open(1) && v.poll_event().is_some_and(|e| !matches!(e, Event::Closed { .. })));
        // With nothing queued it closes at once; acks for it are no longer sent.
        v.receive(open(2));
        v.receive(data(2, 3));
        v.consume(2, 3);
        v.finish(2);
        assert_eq!(drain_control(&mut v), vec![SkMsg::Close { channel: 2, reason: SK_CLOSE_CLOSED, detail: String::new() }]);
    }

    #[test]
    fn host_flood_cannot_grow_the_reply_queues() {
        let mut v = enabled();
        for id in 1..=8 {
            v.receive(open(id));
        }
        for round in 0..1000u32 {
            v.receive(open(100 + round)); // refused: too many
            for id in 1..=8 {
                v.receive(data(id, 1));
                v.consume(id, 1); // drained: an ack each time, replacing the queued one
            }
        }
        let ctl = drain_control(&mut v);
        assert_eq!(ctl.len(), SK_MAX_CHANNELS + 8, "8 refusals + one ack per channel");
        assert!(ctl[8..].iter().all(|m| matches!(m, SkMsg::Ack { bytes: 1000, .. })));
    }
}

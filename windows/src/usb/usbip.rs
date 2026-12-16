//! The USB/IP URB phase (Linux `Documentation/usb/usbip_protocol.rst`, big-endian 48-byte headers)
//! and the two stream checks of PROTOCOL.md §8.5, sans-IO:
//!
//! - `Gate`: the viewer's check of the host's commands, before any byte reaches usbipd. It also
//!   reads usbipd's replies (`ReplyParser`, the host's rules) to know which requests are pending,
//!   and holds a submit back, unconsumed, while the device has `USB_MAX_PENDING` requests or
//!   `USB_MAX_PENDING_BYTES` of submit buffers pending: usbipd-win queues every submit and
//!   allocates its whole buffer at once, so the window, not a detach, stops a host that keeps too
//!   much pending.
//! - `ReplyParser`: the host's check of the replies (here: of what usbipd answers).
//!
//! Both are stream checks: fed in any pieces they reach the same result as fed whole, and they
//! pass on only bytes they have checked (`take_*`). Reference: `UsbGate`, `UsbReplyParser` in
//! `tools/mock_host.py`, the `gate` and `replies` cases of `docs/usb-vectors.json`.

use std::collections::{HashMap, HashSet, VecDeque};

use super::proto::*;

pub const USBIP_CMD_SUBMIT: u32 = 1;
pub const USBIP_CMD_UNLINK: u32 = 2;
pub const USBIP_RET_SUBMIT: u32 = 3;
pub const USBIP_RET_UNLINK: u32 = 4;
/// Every URB-phase header is this long.
pub const USBIP_HEADER: usize = 48;
/// `-ECONNRESET`: the unlink won.
pub const USBIP_ECONNRESET: i32 = -104;
/// `number_of_packets` of a non-isochronous transfer: `0xFFFFFFFF` per the spec, 0 as Linux
/// often sends it.
fn not_iso(npackets: u32) -> bool {
    npackets == 0 || npackets == 0xFFFF_FFFF
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// A submit's direction (`USBIP_DIR_OUT` 0, `USBIP_DIR_IN` 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Out,
    In,
}

/// A failed check: the detach reason and where in the checked stream it happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Close {
    pub reason: u8,
    /// Offset of the offending header in the stream that was checked (§8.5 vectors' `at`).
    pub at: u64,
}

/// One checked reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Submit { seqnum: u32, status: i32, actual: u32 },
    Unlink { seqnum: u32, status: i32 },
}

/// One device's pending requests, as a side that tracks them sees them.
///
/// Cancelled submits (§8.5 rule 7) still count against both limits: an unlink reply ends a submit
/// for the stream, but usbipd-win can't cancel one transfer, so it keeps the buffer until the
/// endpoint is aborted (`AttachedEndpoint.HandleUnlinkAsync`: once it has had an unlink for every
/// submit pending there) or the transfer completes. A submit's endpoint is its `ep` with 0x80 for
/// IN (usbipd's `RawEndpoint`).
///
/// An abort is inferred, not seen: usbipd can lose a race (its reader queues the unlink, its
/// writer answers -ECONNRESET before the reader looks the target up, and that unlink then never
/// counts toward an abort). So what inferred aborts released stays in `unconfirmed` until a later
/// `RET_SUBMIT` on that endpoint proves it gone, and past `USB_UNCONFIRMED_BYTES` or
/// `USB_UNCONFIRMED` no abort is inferred: the cancelled submits count, and the gate holds back.
#[derive(Default, Debug)]
pub struct Pending {
    /// Pending submits: seqnum → (direction, `transfer_buffer_length`).
    submits: HashMap<u32, (Dir, u32)>,
    /// Pending unlinks: seqnum → the submit it names.
    unlinks: HashMap<u32, u32>,
    /// The last `USB_RECENT` submits that completed, oldest first.
    recent: VecDeque<u32>,
    /// Sum of the pending and cancelled submits' lengths.
    bytes: u64,
    /// Pending submits' endpoint and order (None: a known state given whole).
    at: HashMap<u32, (Option<u8>, u64)>,
    /// Cancelled submits: seqnum → (endpoint, length, order).
    cancelled: HashMap<u32, (Option<u8>, u32, u64)>,
    /// Pending submits an unlink has named.
    unlinked: HashSet<u32>,
    /// Unlink seqnum → what its endpoint held, when that unlink aborts the endpoint (if it wins).
    aborts: HashMap<u32, Vec<u32>>,
    /// Pending submits whose endpoint was aborted (usbipd freed their buffers).
    aborted: HashSet<u32>,
    /// What inferred aborts released, (endpoint, length, order), until a later `RET_SUBMIT` there.
    unconfirmed: Vec<(Option<u8>, u32, u64)>,
    order: u64,
}

impl Pending {
    /// A known state (the reply vectors start from one).
    pub fn with(submits: &[(u32, Dir, u32)], unlinks: &[(u32, u32)], recent: &[u32]) -> Pending {
        let mut p = Pending::default();
        for &(seq, dir, len) in submits {
            p.add_submit(seq, dir, len);
        }
        p.unlinks.extend(unlinks.iter().copied());
        for &s in recent {
            p.push_recent(s);
        }
        p
    }

    fn add_submit(&mut self, seq: u32, dir: Dir, len: u32) {
        if let Some((_, old)) = self.submits.insert(seq, (dir, len)) {
            self.bytes -= u64::from(old);
        }
        self.bytes += u64::from(len);
    }

    /// A submit goes to usbipd on `endpoint`.
    fn submit(&mut self, seq: u32, dir: Dir, len: u32, endpoint: u8) {
        self.add_submit(seq, dir, len);
        self.at.insert(seq, (Some(endpoint), self.order));
        self.order += 1;
    }

    fn endpoint(&self, seq: u32) -> (Option<u8>, u64) {
        self.at.get(&seq).copied().unwrap_or((None, 0))
    }

    /// An unlink goes to usbipd. If it names a pending submit and every submit its endpoint holds
    /// (pending or cancelled) has now been named by an unlink, usbipd aborts the endpoint, provided
    /// the unlink wins (its reply is -ECONNRESET: usbipd still had the submit when it read it).
    fn unlink(&mut self, seq: u32, target: u32) {
        self.unlinks.insert(seq, target);
        if !self.submits.contains_key(&target) {
            return;
        }
        self.unlinked.insert(target);
        let (e, _) = self.endpoint(target);
        if e.is_some_and(|e| e & 0x7F == 0) {
            return; // endpoint 0: whether aborting 0x00 or 0x80 frees the control pipe's transfers isn't known
        }
        let live: Vec<u32> = self.submits.keys().copied().filter(|&s| self.endpoint(s).0 == e).collect();
        if live.iter().all(|s| self.unlinked.contains(s)) {
            let mut held = live;
            held.extend(self.cancelled.iter().filter(|(_, c)| c.0 == e).map(|(&s, _)| s));
            self.aborts.insert(seq, held);
        }
    }

    /// The reply to unlink `seq`.
    fn unlink_reply(&mut self, seq: u32, target: u32, status: i32) {
        if let Some(held) = self.aborts.remove(&seq).filter(|_| status == USBIP_ECONNRESET) {
            // What of `held` the gate still counts: the abort releases it, within the caps.
            let freed: Vec<(Option<u8>, u32, u64)> = held
                .iter()
                .filter_map(|s| {
                    self.cancelled.get(s).copied().or_else(|| {
                        let (e, order) = *self.at.get(s)?;
                        Some((e, self.submits.get(s)?.1, order))
                    })
                })
                .collect();
            let total = |v: &[(Option<u8>, u32, u64)]| v.iter().map(|u| u64::from(u.1)).sum::<u64>();
            if !freed.is_empty()
                && self.unconfirmed.len() + freed.len() <= USB_UNCONFIRMED
                && total(&self.unconfirmed) + total(&freed) <= USB_UNCONFIRMED_BYTES
            {
                self.unconfirmed.extend(freed);
                for s in held {
                    if let Some((_, len, _)) = self.cancelled.remove(&s) {
                        self.bytes -= u64::from(len);
                    } else if self.submits.contains_key(&s) {
                        self.aborted.insert(s);
                    }
                }
            }
        }
        if let Some(&(_, len)) = self.submits.get(&target) {
            if !self.aborted.contains(&target) {
                let (e, order) = self.endpoint(target);
                self.cancelled.insert(target, (e, len, order));
                self.bytes += u64::from(len);
            }
            self.retire(target);
        }
    }

    /// A `RET_SUBMIT`: transfers complete in order on an endpoint, so every cancelled submit
    /// before it there is done too, and so is what an inferred abort there released before it.
    fn submit_reply(&mut self, seq: u32) {
        let (e, order) = self.endpoint(seq);
        self.unconfirmed.retain(|u| !(u.0 == e && u.2 < order));
        let done: Vec<u32> = self.cancelled.iter().filter(|(_, c)| c.0 == e && c.2 < order).map(|(&s, _)| s).collect();
        for s in done {
            if let Some((_, len, _)) = self.cancelled.remove(&s) {
                self.bytes -= u64::from(len);
            }
        }
        self.retire(seq);
    }

    fn push_recent(&mut self, seq: u32) {
        if self.recent.len() == USB_RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(seq);
    }

    /// The submit `seq` is done (its reply, or a reply to an unlink naming it).
    fn retire(&mut self, seq: u32) {
        if let Some((_, len)) = self.submits.remove(&seq) {
            self.bytes -= u64::from(len);
            self.push_recent(seq);
        }
        self.at.remove(&seq);
        self.unlinked.remove(&seq);
        self.aborted.remove(&seq);
    }

    /// Requests counted against `USB_MAX_PENDING`: pending submits and unlinks, and cancelled
    /// submits.
    pub fn requests(&self) -> usize {
        self.submits.len() + self.unlinks.len() + self.cancelled.len()
    }

    /// Submits pending or cancelled.
    pub fn submits(&self) -> usize {
        self.submits.len() + self.cancelled.len()
    }

    /// Cancelled submits usbipd may still hold.
    pub fn cancelled(&self) -> usize {
        self.cancelled.len()
    }

    /// Sum of the pending and cancelled submits' buffer lengths.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// A checked stream's buffer: bytes not checked yet (`held`), and checked bytes not taken yet.
#[derive(Default, Debug)]
struct Stream {
    /// Bytes received; those before `pos` are checked (and copied to `out`).
    held: Vec<u8>,
    pos: usize,
    /// Checked bytes the caller hasn't taken.
    out: Vec<u8>,
    /// Bytes checked so far (taken or not).
    at: u64,
    /// Data bytes still to come after the last checked header.
    body: u32,
}

impl Stream {
    /// Appends received bytes, first dropping those already checked (once per feed, not per
    /// header: a stream of small requests isn't copied over and over).
    fn push(&mut self, b: &[u8]) {
        self.held.drain(..self.pos);
        self.pos = 0;
        self.held.extend_from_slice(b);
    }

    /// Bytes received and not checked yet.
    fn unchecked(&self) -> usize {
        self.held.len() - self.pos
    }

    /// Moves the next `n` held bytes to `out`.
    fn pass(&mut self, n: usize) {
        self.out.extend_from_slice(&self.held[self.pos..self.pos + n]);
        self.pos += n;
        self.at += n as u64;
    }

    /// Passes as much of the current body as has arrived. True when the body is complete.
    fn pass_body(&mut self) -> bool {
        let n = (self.body as usize).min(self.unchecked());
        self.pass(n);
        self.body -= n as u32;
        self.body == 0
    }

    fn header(&self) -> Option<&[u8]> {
        self.held.get(self.pos..self.pos + USBIP_HEADER)
    }
}

/// The replies of one device's stream (§8.5, "The host, on the viewer's replies"). A failed check
/// is reason 9 (the gate turns it into 7: its own usbipd misbehaved). An unlink reply ends the
/// request it named if that is still pending, whatever its status.
#[derive(Default, Debug)]
pub struct ReplyParser {
    s: Stream,
    close: Option<Close>,
    /// Submits whose IN data is a configuration descriptor (`Gate` marks them).
    watch: HashSet<u32>,
    /// The configuration descriptor being received.
    capture: Option<Vec<u8>>,
    /// A configuration descriptor seen so far had a HID boot or mass-storage interface.
    boot_or_storage: bool,
}

/// A configuration descriptor is captured up to this many bytes.
const CAPTURE_MAX: usize = 4096;

impl ReplyParser {
    pub fn new() -> ReplyParser {
        ReplyParser::default()
    }

    /// Check more of the stream against `p`, calling `reply` for each reply checked.
    pub fn feed(&mut self, p: &mut Pending, b: &[u8], mut reply: impl FnMut(Reply)) {
        if self.close.is_some() {
            return;
        }
        self.s.push(b);
        while self.close.is_none() {
            if self.s.body > 0 {
                let start = self.s.pos;
                let done = self.s.pass_body();
                if let Some(c) = self.capture.as_mut() {
                    let got = &self.s.held[start..self.s.pos];
                    c.extend_from_slice(&got[..got.len().min(CAPTURE_MAX.saturating_sub(c.len()))]);
                    if done {
                        let c = self.capture.take().unwrap_or_default();
                        self.boot_or_storage |= super::devices::config_has_boot_or_storage(&c);
                    }
                }
                if !done {
                    return;
                }
                continue;
            }
            let Some(h) = self.s.header() else { return };
            let (cmd, seq) = (be32(h, 0), be32(h, 4));
            let status = be32(h, 20) as i32;
            if cmd == USBIP_RET_UNLINK {
                let Some(target) = p.unlinks.remove(&seq) else {
                    self.close = Some(Close { reason: USB_BAD_USBIP, at: self.s.at });
                    return;
                };
                p.unlink_reply(seq, target, status);
                self.watch.remove(&target);
                reply(Reply::Unlink { seqnum: seq, status });
                self.s.pass(USBIP_HEADER);
                continue;
            }
            let pending = if cmd == USBIP_RET_SUBMIT { p.submits.get(&seq).copied() } else { None };
            let Some((dir, len)) = pending else {
                self.close = Some(Close { reason: USB_BAD_USBIP, at: self.s.at });
                return;
            };
            let (actual, npackets) = (be32(h, 24), be32(h, 32));
            if !not_iso(npackets) || actual > len {
                self.close = Some(Close { reason: USB_BAD_USBIP, at: self.s.at });
                return;
            }
            p.submit_reply(seq);
            reply(Reply::Submit { seqnum: seq, status, actual });
            self.s.pass(USBIP_HEADER);
            self.s.body = if dir == Dir::In { actual } else { 0 };
            if self.watch.remove(&seq) && self.s.body > 0 {
                self.capture = Some(Vec::new());
            }
        }
    }

    /// Checked bytes, ready to pass on.
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.s.out)
    }

    pub fn close(&self) -> Option<Close> {
        self.close
    }

    /// Bytes checked so far.
    pub fn consumed(&self) -> u64 {
        self.s.at
    }

    /// Bytes received and not checked yet (an incomplete header).
    pub fn held(&self) -> usize {
        self.s.unchecked()
    }

    /// Capture the IN data of the reply to submit `seq` (a configuration descriptor read).
    pub fn watch(&mut self, seq: u32) {
        self.watch.insert(seq);
    }

    /// A configuration descriptor read through this stream had a HID boot interface (keyboard,
    /// mouse) or a mass-storage one.
    pub fn saw_boot_or_storage(&self) -> bool {
        self.boot_or_storage
    }
}

/// The viewer's check of the host's command stream for one device (see the module comment).
#[derive(Debug)]
pub struct Gate {
    devid: u32,
    p: Pending,
    replies: ReplyParser,
    s: Stream,
    commands: u64,
    close: Option<Close>,
    blocked: bool,
}

impl Gate {
    /// `devid`: `UsbAttach.devid`, the only one the host's commands may name.
    pub fn new(devid: u32) -> Gate {
        Gate { devid, p: Pending::default(), replies: ReplyParser::new(), s: Stream::default(), commands: 0, close: None, blocked: false }
    }

    /// More of the host's command stream.
    pub fn feed_commands(&mut self, b: &[u8]) {
        if self.close.is_some() {
            return;
        }
        self.s.push(b);
        self.run();
    }

    /// More of usbipd's reply stream (what is relayed to the host). One that doesn't parse, or
    /// answers nothing pending, closes the device with reason 7.
    pub fn feed_replies(&mut self, b: &[u8]) {
        if self.close.is_some() {
            return;
        }
        self.replies.feed(&mut self.p, b, |_| {});
        if self.replies.close().is_some() {
            self.close = Some(Close { reason: USB_IO, at: self.s.at });
        }
        self.run();
    }

    fn fail(&mut self, reason: u8) {
        self.close = Some(Close { reason, at: self.s.at });
    }

    fn run(&mut self) {
        self.blocked = false;
        while self.close.is_none() {
            if self.s.body > 0 {
                if !self.s.pass_body() {
                    return;
                }
                continue;
            }
            let Some(h) = self.s.header() else { return };
            let (cmd, seq, dev, dir, ep) = (be32(h, 0), be32(h, 4), be32(h, 8), be32(h, 12), be32(h, 16));
            if !(cmd == USBIP_CMD_SUBMIT || cmd == USBIP_CMD_UNLINK) || dev != self.devid {
                return self.fail(USB_BAD_USBIP);
            }
            if self.p.submits.contains_key(&seq) || self.p.unlinks.contains_key(&seq) || self.p.recent.contains(&seq) || self.p.cancelled.contains_key(&seq) {
                return self.fail(USB_BAD_USBIP); // a request number already in use
            }
            if cmd == USBIP_CMD_UNLINK {
                let target = be32(h, 20);
                if !self.p.submits.contains_key(&target) && !self.p.recent.contains(&target) {
                    return self.fail(USB_BAD_USBIP); // never submitted
                }
                if self.p.unlinks.values().any(|&t| t == target) {
                    return self.fail(USB_BAD_USBIP); // already being unlinked
                }
                self.p.unlink(seq, target);
                self.commands += 1;
                self.s.pass(USBIP_HEADER);
                continue;
            }
            if dir > 1 || ep > 15 {
                return self.fail(USB_BAD_USBIP);
            }
            let (len, npackets) = (be32(h, 24), be32(h, 32));
            if !not_iso(npackets) {
                return self.fail(USB_UNSUPPORTED);
            }
            if len > USB_URB_MAX {
                return self.fail(USB_BAD_USBIP);
            }
            if self.p.requests() >= USB_MAX_PENDING || self.p.bytes() + u64::from(len) > USB_MAX_PENDING_BYTES {
                self.blocked = true; // held back, unconsumed, until replies make room (§8.5 rule 7)
                return;
            }
            let dir = if dir == 0 { Dir::Out } else { Dir::In };
            // GET_DESCRIPTOR(configuration or other-speed configuration) on endpoint 0: watch
            // what the device answers (the reconnect window leaves keyboards and disks out).
            let setup = &h[40..48];
            if ep == 0 && dir == Dir::In && setup[0] == 0x80 && setup[1] == 6 && matches!(setup[3], 2 | 7) {
                self.replies.watch(seq);
            }
            self.p.submit(seq, dir, len, ep as u8 | if dir == Dir::In { 0x80 } else { 0 });
            self.commands += 1;
            self.s.pass(USBIP_HEADER);
            self.s.body = if dir == Dir::Out { len } else { 0 };
        }
    }

    /// Checked command bytes, to write to usbipd.
    pub fn take_commands(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.s.out)
    }

    /// Checked command bytes waiting to be taken.
    pub fn commands_ready(&self) -> usize {
        self.s.out.len()
    }

    /// Checked reply bytes, to relay to the host.
    pub fn take_replies(&mut self) -> Vec<u8> {
        self.replies.take()
    }

    /// A check failed: the device must be detached with this reason.
    pub fn close(&self) -> Option<Close> {
        self.close
    }

    /// The next submit is held back by the pending limits.
    pub fn blocked(&self) -> bool {
        self.blocked
    }

    /// Commands checked so far.
    pub fn commands(&self) -> u64 {
        self.commands
    }

    /// Command bytes checked so far.
    pub fn forwarded(&self) -> u64 {
        self.s.at
    }

    /// Command bytes received and not checked (an incomplete or held-back header, and what
    /// follows it).
    pub fn held(&self) -> usize {
        self.s.unchecked()
    }

    /// usbipd reply bytes received and not checked yet.
    pub fn replies_held(&self) -> usize {
        self.replies.held()
    }

    /// The device's configuration descriptor, as usbipd answered a read of it, had a HID boot
    /// interface (keyboard, mouse) or a mass-storage one.
    pub fn saw_boot_or_storage(&self) -> bool {
        self.replies.saw_boot_or_storage()
    }

    pub fn pending(&self) -> &Pending {
        &self.p
    }
}

/// URB-phase builders (tests, fuzzing and `tools`-style tooling).
pub mod build {
    use super::*;

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_be_bytes()).collect()
    }

    /// `USBIP_CMD_SUBMIT` with `npackets` 0xFFFFFFFF; `data` follows (an OUT's payload).
    pub fn submit(seqnum: u32, devid: u32, direction: u32, ep: u32, length: u32, setup: [u8; 8], data: &[u8], interval: u32) -> Vec<u8> {
        submit_with(seqnum, devid, direction, ep, length, setup, data, interval, 0xFFFF_FFFF)
    }

    pub fn submit_with(seqnum: u32, devid: u32, direction: u32, ep: u32, length: u32, setup: [u8; 8], data: &[u8], interval: u32, npackets: u32) -> Vec<u8> {
        let mut b = words(&[USBIP_CMD_SUBMIT, seqnum, devid, direction, ep, 0, length, 0, npackets, interval]);
        b.extend_from_slice(&setup);
        b.extend_from_slice(data);
        b
    }

    pub fn unlink(seqnum: u32, devid: u32, unlink_seqnum: u32) -> Vec<u8> {
        let mut b = words(&[USBIP_CMD_UNLINK, seqnum, devid, 0, 0, unlink_seqnum]);
        b.resize(USBIP_HEADER, 0);
        b
    }

    pub fn ret_submit(seqnum: u32, status: i32, actual: u32, data: &[u8]) -> Vec<u8> {
        let mut b = words(&[USBIP_RET_SUBMIT, seqnum, 0, 0, 0, status as u32, actual, 0, 0xFFFF_FFFF, 0]);
        b.resize(USBIP_HEADER, 0);
        b.extend_from_slice(data);
        b
    }

    pub fn ret_unlink(seqnum: u32, status: i32) -> Vec<u8> {
        let mut b = words(&[USBIP_RET_UNLINK, seqnum, 0, 0, 0, status as u32]);
        b.resize(USBIP_HEADER, 0);
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::unhex;
    use serde_json::{json, Value};

    /// Feeds `events` (("c" | "r", bytes)) in pieces of `step` bytes (0: whole).
    fn run_gate(devid: u32, events: &[(String, Vec<u8>)], step: usize) -> (Value, Gate) {
        let mut g = Gate::new(devid);
        for (kind, b) in events {
            let pieces: Vec<&[u8]> = if step == 0 || b.is_empty() { vec![b] } else { b.chunks(step).collect() };
            for p in pieces {
                if kind == "c" {
                    g.feed_commands(p);
                } else {
                    g.feed_replies(p);
                }
            }
        }
        let v = match g.close() {
            Some(c) => json!({"close": c.reason, "at": c.at}),
            None => json!({"commands": g.commands(), "forward": g.forwarded(), "held": g.held(), "blocked": g.blocked()}),
        };
        (v, g)
    }

    /// docs/usb-vectors.json "gate", whole and in pieces of 1, 7, 48 and 49 bytes (as
    /// `mock_host.py --selftest` does).
    #[test]
    fn gate_vectors() {
        let v = super::super::proto::tests::vectors();
        let cases = v["gate"].as_array().unwrap();
        assert!(cases.len() >= 26);
        for c in cases {
            let what = c["what"].as_str().unwrap();
            let devid = u32::try_from(c["devid"].as_u64().unwrap()).unwrap();
            let events: Vec<(String, Vec<u8>)> = c["events"].as_array().unwrap().iter().map(|e| (e[0].as_str().unwrap().to_string(), unhex(e[1].as_str().unwrap()))).collect();
            for step in [0, 1, 7, 48, 49] {
                let (got, mut g) = run_gate(devid, &events, step);
                assert_eq!(got, c["result"], "{what} (pieces of {step})");
                if g.close().is_none() {
                    // What is passed on is exactly the checked prefix of the command stream.
                    let all: Vec<u8> = events.iter().filter(|(k, _)| k == "c").flat_map(|(_, b)| b.clone()).collect();
                    let fwd = g.take_commands();
                    assert_eq!(fwd[..], all[..fwd.len()], "{what}");
                    assert_eq!(fwd.len() as u64, g.forwarded(), "{what}");
                }
            }
        }
    }

    /// docs/usb-vectors.json "replies", whole and in pieces.
    #[test]
    fn reply_vectors() {
        let v = super::super::proto::tests::vectors();
        let cases = v["replies"].as_array().unwrap();
        assert!(cases.len() >= 13);
        let dir = |s: &str| if s == "in" { Dir::In } else { Dir::Out };
        for c in cases {
            let what = c["what"].as_str().unwrap();
            let submits: Vec<(u32, Dir, u32)> = c["submits"].as_array().unwrap().iter().map(|s| (s[0].as_u64().unwrap() as u32, dir(s[1].as_str().unwrap()), s[2].as_u64().unwrap() as u32)).collect();
            let unlinks: Vec<(u32, u32)> = c["unlinks"].as_array().unwrap().iter().map(|u| (u[0].as_u64().unwrap() as u32, u[1].as_u64().unwrap() as u32)).collect();
            let stream = unhex(c["stream"].as_str().unwrap());
            for step in [0, 1, 7, 48, 49] {
                let mut p = Pending::with(&submits, &unlinks, &[]);
                let mut r = ReplyParser::new();
                let mut replies = Vec::new();
                let pieces: Vec<&[u8]> = if step == 0 || stream.is_empty() { vec![&stream] } else { stream.chunks(step).collect() };
                for piece in pieces {
                    r.feed(&mut p, piece, |x| {
                        replies.push(match x {
                            Reply::Submit { seqnum, status, actual } => json!({"ret": "submit", "seqnum": seqnum, "status": status, "actual": actual}),
                            Reply::Unlink { seqnum, status } => json!({"ret": "unlink", "seqnum": seqnum, "status": status}),
                        })
                    });
                }
                let got = match r.close() {
                    Some(cl) => json!({"close": cl.reason, "at": cl.at}),
                    None => json!({"replies": replies, "consumed": r.consumed(), "held": r.held()}),
                };
                assert_eq!(got, c["result"], "{what} (pieces of {step})");
                if r.close().is_none() {
                    assert_eq!(r.take(), stream[..r.consumed() as usize], "{what}: passes on the checked bytes");
                }
            }
        }
    }

    #[test]
    fn held_submit_flows_once_replies_make_room() {
        const D: u32 = 0x0001_000F;
        let mut g = Gate::new(D);
        let mut ins = Vec::new();
        for seq in 1..=65u32 {
            ins.extend(build::submit(seq, D, 1, 1, 8, [0; 8], &[], 4));
        }
        g.feed_commands(&ins);
        assert!(g.blocked() && g.commands() == 64 && g.held() == USBIP_HEADER);
        assert_eq!(g.take_commands().len(), 64 * USBIP_HEADER);
        assert_eq!((g.pending().requests(), g.pending().bytes()), (64, 64 * 8));
        // usbipd answers request 1 (4 bytes of IN data, in two pieces): the 65th goes.
        let reply = build::ret_submit(1, 0, 4, b"abcd");
        g.feed_replies(&reply[..50]);
        assert!(!g.blocked() && g.commands() == 65 && g.held() == 0);
        assert_eq!(g.take_commands(), build::submit(65, D, 1, 1, 8, [0; 8], &[], 4));
        assert_eq!(g.take_replies(), reply[..50], "the checked header and the data so far");
        g.feed_replies(&reply[50..]);
        assert_eq!(g.take_replies(), reply[50..]);
        // An unlink of a request that just completed is fine; usbipd answers it with status 0.
        g.feed_commands(&build::unlink(66, D, 1));
        assert!(g.close().is_none() && g.commands() == 66);
        g.feed_replies(&build::ret_unlink(66, 0));
        assert_eq!(g.pending().requests(), 64);
        // A large OUT flows as it arrives even though it is bigger than the window.
        let mut g = Gate::new(D);
        g.feed_commands(&build::submit(1, D, 0, 2, USB_URB_MAX, [0; 8], &[], 0));
        assert_eq!(g.take_commands().len(), USBIP_HEADER);
        for _ in 0..64 {
            g.feed_commands(&[7; 16 << 10]);
            assert_eq!(g.take_commands().len(), 16 << 10);
        }
        g.feed_commands(&build::submit(2, D, 1, 1, 8, [0; 8], &[], 4));
        assert_eq!((g.commands(), g.take_commands().len(), g.close()), (2, USBIP_HEADER, None));
        // Once closed, nothing more is checked or passed on.
        g.feed_commands(&build::ret_submit(1, 0, 0, &[]));
        assert_eq!(g.close(), Some(Close { reason: USB_BAD_USBIP, at: (2 * USBIP_HEADER) as u64 + u64::from(USB_URB_MAX) }));
        g.feed_commands(&build::submit(3, D, 1, 1, 8, [0; 8], &[], 4));
        assert_eq!((g.take_commands().len(), g.commands()), (0, 2));
    }

    #[test]
    fn a_bad_usbipd_reply_is_reason_7_and_recent_numbers_roll_over() {
        const D: u32 = 5;
        let mut g = Gate::new(D);
        g.feed_commands(&build::submit(1, D, 1, 0, 18, [0x80, 6, 0, 1, 0, 0, 18, 0], &[], 0));
        g.feed_replies(&build::ret_submit(1, 0, 19, &[0; 19]));
        assert_eq!(g.close(), Some(Close { reason: USB_IO, at: 48 }), "actual above the request");
        // A request number is free again once USB_RECENT later submits completed.
        let mut g = Gate::new(D);
        for seq in 1..=(USB_RECENT as u32 + 1) {
            g.feed_commands(&build::submit(seq, D, 1, 1, 8, [0; 8], &[], 4));
            g.feed_replies(&build::ret_submit(seq, 0, 0, &[]));
        }
        g.feed_commands(&build::submit(1, D, 1, 1, 8, [0; 8], &[], 4));
        assert!(g.close().is_none());
        g.feed_commands(&build::submit(2, D, 1, 1, 8, [0; 8], &[], 4));
        assert_eq!(g.close().map(|c| c.reason), Some(USB_BAD_USBIP));
    }
}

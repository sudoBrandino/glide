//! TCP transport: connect + session handshake (Noise XX or XXhfs, key pinning, pairing — docs/PROTOCOL.md
//! §1–2), a shared encrypted writer (single send counter), a dedicated receive thread, and a
//! 1 Hz ping thread with RTT / clock-offset tracking. Platform independent (std::net only).

use crate::util::StopFlag;
use crate::crypto::{CryptoError, Opener, Sealer};
use crate::handshake::{
    commitment, fingerprint, read_msg2_frame, sas_code, sas_text, HsError, ViewerHandshake, HOST_PREAMBLE_LEN, VIEWER_FLAG_PAIR_REQUEST,
};
use crate::identity::Identity;
use crate::identity_details::Outcome;
use crate::identity_proof::{self as proof, Incoming, Transcript};
use crate::own_key::Role;
use crate::protocol::{ClientMsg, HostMsg, VideoConfig};
use crate::util::now_us;
use std::io::{BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// A blocked socket write that makes no progress for this long fails and ends the connection.
/// Records are written in `WRITE_PIECE` pieces, so this measures a stalled link (less than
/// `WRITE_PIECE` accepted by the kernel in the whole interval), not a slow one.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest single socket write (see `WRITE_TIMEOUT`): a link counts as stalled below ~3 KB/s
/// (16 KiB in 5 s). Keep it small: a bigger piece raises that floor, and a slow-but-moving link
/// (a file upload on a weak uplink) would end the whole session.
const WRITE_PIECE: usize = 16 << 10;
/// The reusable record buffer is dropped after a record larger than this (a 16 MiB clipboard
/// image) instead of being kept for the rest of the session.
const MAX_RETAINED_SCRATCH: usize = 4 << 20;

/// Thread-safe encrypted message writer. Cloning shares the same socket and counter.
///
/// Two priorities share the one record counter:
/// - `send` (input, control, acks): written immediately, on the caller's thread.
/// - `send_bulk` (file chunks, §6): yields to every pending `send`. A bulk record is only started
///   while no normal send is waiting, so an input event never queues behind more than the one
///   chunk (≤ FILE_CHUNK_MAX) already being written. Bulk senders also bound what sits in the
///   kernel socket buffer with the FileAck window (FILE_WINDOW), see `files`.
///
/// `shutdown` and the state queries (`is_closed`, `write_stalled`) never take the writer lock, so
/// they never wait behind a write blocked on a full socket buffer (a silently dropped link). Such a
/// write fails after `WRITE_TIMEOUT` and closes the connection.
#[derive(Clone)]
pub struct Sender {
    inner: Arc<Mutex<SenderInner>>,
    /// Normal-priority sends waiting for (or holding) the lock.
    urgent: Arc<AtomicUsize>,
    state: Arc<SenderState>,
}

struct SenderInner {
    out: Box<dyn Write + Send>,
    sealer: Sealer,
    scratch: Vec<u8>,
}

/// Lock-free side of a `Sender`.
struct SenderState {
    /// Same socket, for shutdown (None for in-memory test writers).
    closer: Option<TcpStream>,
    /// Bytes of all records so far, and those of them the system took.
    sealed: AtomicU64,
    written: AtomicU64,
    unacked: Option<crate::unacked::Unacked>,
    dead: AtomicBool,
    /// When the write in progress started (µs since `epoch`, at least 1); 0 when idle.
    writing_since: AtomicU64,
    epoch: Instant,
    /// Why the connection closed on the send side (first write error).
    error: Mutex<Option<String>>,
    /// Managed session: which plaintexts may be sent (`cloud::perms`); unset = everything.
    filter: std::sync::OnceLock<crate::cloud::perms::PlainFilter>,
    gate: std::sync::OnceLock<crate::host::gate::Gate>,
}

impl Sender {
    fn new(stream: TcpStream, sealer: Sealer, write_timeout: Duration) -> std::io::Result<Sender> {
        stream.set_write_timeout(Some(write_timeout))?;
        let closer = stream.try_clone()?;
        Ok(Sender::with_writer(Box::new(stream), Some(closer), sealer))
    }

    /// A sender over any writer (tests and tooling).
    pub fn with_writer(out: Box<dyn Write + Send>, closer: Option<TcpStream>, sealer: Sealer) -> Sender {
        Sender {
            inner: Arc::new(Mutex::new(SenderInner { out, sealer, scratch: Vec::new() })),
            urgent: Arc::new(AtomicUsize::new(0)),
            state: Arc::new(SenderState {
                sealed: AtomicU64::new(0),
                written: AtomicU64::new(0),
                unacked: closer.as_ref().map(crate::unacked::Unacked::new),
                closer,
                dead: AtomicBool::new(false),
                writing_since: AtomicU64::new(0),
                epoch: Instant::now(),
                error: Mutex::new(None),
                filter: std::sync::OnceLock::new(),
                gate: std::sync::OnceLock::new(),
            }),
        }
    }

    /// Restricts what this connection may send (all clones share it; set once, before use).
    /// A refused message fails with `PermissionDenied` and the connection stays up.
    pub fn set_filter(&self, f: crate::cloud::perms::PlainFilter) {
        let _ = self.state.filter.set(f);
    }

    /// As `set_filter`, for what somebody at this computer has to allow first.
    pub fn set_gate(&self, g: crate::host::gate::Gate) {
        let _ = self.state.gate.set(g);
    }

    fn write_locked(&self, g: &mut SenderInner, pt: &[u8]) -> std::io::Result<()> {
        if self.is_closed() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "connection closed"));
        }
        if self.state.filter.get().is_some_and(|f| !f(pt)) {
            // Not allowed in this (managed) session: nothing is written, the connection stays up.
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "not allowed in this session"));
        }
        if self.state.gate.get().is_some_and(|g| !g.lets_out(pt)) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "nobody at this computer has allowed it"));
        }
        // Seal under the lock so record order on the wire == counter order.
        let st = &self.state;
        if let Err(e) = g.sealer.seal_into(pt, &mut g.scratch) {
            st.error.lock().unwrap().get_or_insert_with(|| e.to_string());
            self.shutdown();
            return Err(std::io::Error::other(e));
        }
        st.writing_since.store((st.epoch.elapsed().as_micros() as u64).max(1), Ordering::SeqCst);
        st.sealed.fetch_add(g.scratch.len() as u64, Ordering::SeqCst);
        let r: std::io::Result<()> = g.scratch.chunks(WRITE_PIECE).try_for_each(|piece| {
            g.out.write_all(piece)?;
            st.written.fetch_add(piece.len() as u64, Ordering::SeqCst);
            Ok(())
        });
        st.writing_since.store(0, Ordering::SeqCst);
        if g.scratch.capacity() > MAX_RETAINED_SCRATCH {
            g.scratch = Vec::new();
        }
        if let Err(e) = &r {
            // A partial record can't be continued: end the connection (the receive thread sees it).
            let msg = if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                "send timed out (network stalled)".to_string()
            } else {
                format!("send failed: {}", io_reason(e))
            };
            st.error.lock().unwrap().get_or_insert(msg);
            self.shutdown();
        }
        r
    }

    /// Send one message now (input, control). Never waits behind more than one bulk record.
    pub fn send(&self, msg: &ClientMsg) -> std::io::Result<()> {
        self.send_plaintext(&msg.encode())
    }

    /// `send` for an already encoded message (`type || payload`).
    pub fn send_plaintext(&self, pt: &[u8]) -> std::io::Result<()> {
        self.urgent.fetch_add(1, Ordering::SeqCst);
        let mut g = self.inner.lock().unwrap();
        self.urgent.fetch_sub(1, Ordering::SeqCst);
        self.write_locked(&mut g, pt)
    }

    /// `send`, unless `still` says no when its turn has come: Ok(false), and nothing was sent.
    pub fn send_if(&self, msg: &ClientMsg, still: impl FnOnce() -> bool) -> std::io::Result<bool> {
        self.urgent.fetch_add(1, Ordering::SeqCst);
        let mut g = self.inner.lock().unwrap();
        self.urgent.fetch_sub(1, Ordering::SeqCst);
        if still() { self.write_locked(&mut g, &msg.encode()).map(|()| true) } else { Ok(false) }
    }

    /// Send a low-priority message (a file chunk): waits until no normal send is pending.
    pub fn send_bulk(&self, msg: &ClientMsg) -> std::io::Result<()> {
        self.send_bulk_plaintext(&msg.encode())
    }

    /// `send_bulk` for an already encoded message.
    pub fn send_bulk_plaintext(&self, pt: &[u8]) -> std::io::Result<()> {
        self.send_bulk_plaintext_if(pt, || true).map(|_| ())
    }

    /// `send_bulk_plaintext`, unless `still` says no when its turn has come: Ok(false), and nothing was sent.
    pub fn send_bulk_plaintext_if(&self, pt: &[u8], still: impl Fn() -> bool) -> std::io::Result<bool> {
        let mut spins = 0u32;
        loop {
            if self.is_closed() {
                return Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "connection closed"));
            }
            if self.urgent.load(Ordering::SeqCst) == 0 {
                let mut g = self.inner.lock().unwrap();
                // Re-check under the lock: a normal send that arrived meanwhile goes first.
                if self.urgent.load(Ordering::SeqCst) == 0 {
                    return if still() { self.write_locked(&mut g, pt).map(|()| true) } else { Ok(false) };
                }
            }
            if !still() {
                return Ok(false);
            }
            spins += 1;
            if spins < 64 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Bulk messages wait until this is dropped.
    #[cfg(test)]
    pub(crate) fn hold(&self) -> impl Drop {
        struct Hold(Arc<AtomicUsize>);
        impl Drop for Hold {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.urgent.fetch_add(1, Ordering::SeqCst);
        Hold(self.urgent.clone())
    }

    /// Close the connection. Never waits for a writer: later sends fail at once, and the socket
    /// is shut down so a blocked write (and the peer) see it.
    pub fn shutdown(&self) {
        let st = &self.state;
        if st.dead.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(c) = &st.closer {
            let _ = c.shutdown(Shutdown::Both);
        }
    }

    /// Bytes sent so far, and those the other end hasn't confirmed. None = the system doesn't say.
    pub fn under_way(&self) -> Option<(u64, u64)> {
        let st = &self.state;
        let confirmed = st.unacked.as_ref()?.confirmed(st.closer.as_ref()?, &st.written, &st.sealed)?;
        // Read last: more may have been sealed since, never less.
        let sealed = st.sealed.load(Ordering::SeqCst);
        Some((sealed, sealed.saturating_sub(confirmed)))
    }

    /// `shutdown` was called or a write failed.
    pub fn is_closed(&self) -> bool {
        self.state.dead.load(Ordering::SeqCst)
    }

    /// Why the send side closed (once `is_closed`): a write failed, or this side shut it down.
    pub fn closed(&self) -> Closed {
        self.state.error.lock().unwrap().clone().map_or(Closed::Local, Closed::Lost)
    }

    /// A write has been blocked for at least `min` (the link is stalled).
    pub fn write_stalled(&self, min: Duration) -> bool {
        let st = &self.state;
        let since = st.writing_since.load(Ordering::SeqCst);
        since != 0 && (st.epoch.elapsed().as_micros() as u64).saturating_sub(since) >= min.as_micros() as u64
    }
}

/// One Ping/Pong exchange.
#[derive(Debug, Clone, Copy)]
struct PongSample {
    /// Client time halfway between Ping send and Pong receipt.
    t_mid: u64,
    rtt: u64,
    /// host_time_us - t_mid.
    offset: i64,
}

/// RTT + host clock offset estimation from Ping/Pong.
///
/// The offset (host_time_us - client_time_us) is estimated from the **lowest-RTT samples in a
/// sliding window** (default 30 s): queueing only ever adds delay, so the fastest exchanges carry
/// the least asymmetry (error ≤ rtt_min / 2). The window is split into buckets; when the minima
/// of at least four buckets span ≥ 20 s, a least-squares line through them also tracks the drift
/// between the two crystals (tens of ppm = several ms per minute), so the estimate never goes
/// stale the way a single all-time-best sample does.
pub struct ClockSync {
    pub rtts_ms: Vec<f64>,
    pub last_rtt_ms: Option<f64>,
    /// When the last Pong came in.
    pub last_pong_us: Option<u64>,
    /// host_time_us - client_time_us at the most recent sample time (see `offset_at`).
    pub offset_us: Option<i64>,
    window: std::collections::VecDeque<PongSample>,
    /// (t0, offset at t0, drift in µs per µs). Drift is 0 until there is enough data.
    fit: Option<(u64, f64, f64)>,
    pub window_us: u64,
    pub bucket_us: u64,
}

impl Default for ClockSync {
    fn default() -> Self {
        ClockSync {
            rtts_ms: Vec::new(),
            last_rtt_ms: None,
            last_pong_us: None,
            offset_us: None,
            window: std::collections::VecDeque::new(),
            fit: None,
            window_us: 30_000_000,
            bucket_us: 5_000_000,
        }
    }
}

impl ClockSync {
    pub fn on_pong(&mut self, client_time_us: u64, host_time_us: u64, now: u64) {
        if now < client_time_us {
            return;
        }
        let rtt = now - client_time_us;
        self.last_rtt_ms = Some(rtt as f64 / 1000.0);
        self.last_pong_us = Some(now);
        self.rtts_ms.push(rtt as f64 / 1000.0);
        if self.rtts_ms.len() > 10_000 {
            self.rtts_ms.drain(..5_000);
        }
        let t_mid = client_time_us + rtt / 2;
        // host_time_us and the echoed client time are host-supplied: wrap, never overflow.
        self.window.push_back(PongSample { t_mid, rtt, offset: (host_time_us as i64).wrapping_sub(t_mid as i64) });
        while self.window.front().is_some_and(|s| t_mid.saturating_sub(s.t_mid) > self.window_us) {
            self.window.pop_front();
        }
        // Real pings give ~60 samples per window; a host flooding Pongs must not make refit O(n²).
        while self.window.len() > MAX_PONG_SAMPLES {
            self.window.pop_front();
        }
        self.refit();
        self.offset_us = self.offset_at(t_mid);
    }

    fn refit(&mut self) {
        let Some(best) = self.window.iter().min_by_key(|s| s.rtt).copied() else {
            self.fit = None;
            return;
        };
        // Minimum-RTT sample of each bucket.
        let mut mins: Vec<PongSample> = Vec::new();
        for s in &self.window {
            let b = s.t_mid / self.bucket_us;
            match mins.last_mut() {
                Some(m) if m.t_mid / self.bucket_us == b => {
                    if s.rtt < m.rtt {
                        *m = *s;
                    }
                }
                _ => mins.push(*s),
            }
        }
        // A bucket whose best exchange was still slow (e.g. a partial, newest bucket) would pull
        // the line by its asymmetry: only fit near-minimal exchanges.
        let limit = best.rtt + (best.rtt / 2).max(100);
        mins.retain(|m| m.rtt <= limit);
        // Samples are in arrival order; t_mid isn't monotonic (RTTs vary, and Pongs are untrusted).
        let span = mins.last().unwrap().t_mid.saturating_sub(mins[0].t_mid);
        if mins.len() >= 4 && span >= 20_000_000 {
            let n = mins.len() as f64;
            let t0 = mins[0].t_mid;
            let xs: Vec<f64> = mins.iter().map(|m| m.t_mid as f64 - t0 as f64).collect();
            let ys: Vec<f64> = mins.iter().map(|m| m.offset as f64).collect();
            let mx = xs.iter().sum::<f64>() / n;
            let my = ys.iter().sum::<f64>() / n;
            let sxx: f64 = xs.iter().map(|x| (x - mx) * (x - mx)).sum();
            let sxy: f64 = xs.iter().zip(&ys).map(|(x, y)| (x - mx) * (y - my)).sum();
            let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
            // Two crystals differ by tens of ppm at most; a steeper line is noise (or a clock step).
            if slope.abs() <= 100e-6 {
                self.fit = Some((t0, my - slope * mx, slope));
                return;
            }
        }
        // Not enough spread for a fit right now: anchor on the best recent exchange and keep the
        // last fitted drift (it changes slowly), so the estimate doesn't jump back to drift-free.
        let slope = self.fit.map_or(0.0, |f| f.2);
        self.fit = Some((best.t_mid, best.offset as f64, slope));
    }

    /// host - client offset at client time `t`.
    pub fn offset_at(&self, t: u64) -> Option<i64> {
        self.fit.map(|(t0, a, b)| (a + b * (t as f64 - t0 as f64)).round() as i64)
    }

    /// Estimated drift of the host clock relative to the client's, in ppm (0 until fitted).
    pub fn drift_ppm(&self) -> f64 {
        self.fit.map_or(0.0, |f| f.2 * 1e6)
    }

    /// Lowest RTT in the current window (the offset's error bound is half of it).
    pub fn min_rtt_us(&self) -> Option<u64> {
        self.window.iter().map(|s| s.rtt).min()
    }

    pub fn window_samples(&self) -> usize {
        self.window.len()
    }

    /// Convert a host monotonic timestamp into client `now_us()` time, if synced.
    pub fn host_to_client_us(&self, host_us: u64) -> Option<i64> {
        let o = self.offset_us?;
        // Evaluate the (slowly varying) offset at the event's own time.
        let approx = (host_us as i64).saturating_sub(o).max(0) as u64;
        self.offset_at(approx).map(|o| (host_us as i64).saturating_sub(o))
    }

    /// Convert a client `now_us()` timestamp into host time, if synced.
    pub fn client_to_host_us(&self, client_us: u64) -> Option<i64> {
        self.offset_at(client_us).map(|o| (client_us as i64).saturating_add(o))
    }
}

/// Clock-sync samples kept (2 Hz pings over the 30 s window need ~60).
const MAX_PONG_SAMPLES: usize = 256;

/// Pings sent 50 ms apart right after connecting (fast initial clock sync).
pub const PING_BURST: u32 = 8;
/// Default ping interval after the burst: 2 Hz keeps several samples per clock-sync bucket.
pub const PING_INTERVAL: Duration = Duration::from_millis(500);
/// A streaming connection that delivers nothing (not even Pong) for this long is dead.
pub const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(15);
/// After this long without a Pong the window says that the connection is unsteady.
pub const UNSTEADY_AFTER: Duration = Duration::from_secs(3);

/// Per-read timeout during the handshake (an idle pre-auth peer is dropped after this).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Total time for the user part of a pairing (both users compare + the host's verdict), counted
/// from a verified PairReveal. The host gives up after 60 s (AuthResult 4); this bounds a host
/// that goes silent. Matches the host's 2-minute pairing window.
pub const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);

pub enum NetEvent {
    VideoPath(bool),
    /// The UDP receiver gave up on this many frames, and asked the host for this many keyframes
    /// to recover (§9.4), since the last event.
    UdpLoss { abandoned: u64, resyncs: u64 },
    Msg(HostMsg),
    /// The host sends this many displays next to the main one (§13).
    StreamCaps(u8),
    /// Another display's stream is open, or closed for this reason.
    StreamState { stream: u8, open: bool, display: u32, reason: u8 },
    /// `VideoPath`, `UdpLoss` or `Msg` of another display's stream; only while that is open.
    Stream(u8, Box<NetEvent>),
    Closed(Closed),
}

/// How a connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closed {
    /// This side closed it (`Sender::shutdown`). The error that then breaks the pending read is
    /// only its echo.
    Local,
    /// The other side closed it in order.
    ByHost,
    /// The network gave out, or the host vanished.
    Lost(String),
    /// The host sent something this viewer can't accept.
    Error(String),
}

impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Closed::Local => write!(f, "closed by {HERE}"),
            Closed::ByHost => write!(f, "closed by the host"),
            Closed::Lost(why) => write!(f, "connection lost ({why})"),
            Closed::Error(why) => write!(f, "error ({why})"),
        }
    }
}

impl Closed {
    /// Why reading failed. `sender` closed first: its reason, not the read error that followed.
    pub(crate) fn from_read(e: &CryptoError, sender: &Sender) -> Closed {
        if sender.is_closed() {
            return sender.closed();
        }
        match e {
            CryptoError::Io(io) => match io.kind() {
                std::io::ErrorKind::UnexpectedEof => Closed::ByHost,
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => {
                    Closed::Lost(format!("no data from the host for {} s", STREAM_READ_TIMEOUT.as_secs()))
                }
                _ => Closed::Lost(io_reason(io)),
            },
            _ => Closed::Error(e.to_string()),
        }
    }
}

/// "connection reset (os error 10054)": the kind, not the system's own (localized) sentence.
fn io_reason(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => format!("{} (os error {code})", e.kind()),
        None => e.kind().to_string(),
    }
}

/// What the viewer shows while pairing (docs/PROTOCOL.md §2.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairPrompt {
    /// The 6-digit code, "123 456"; must match what the Mac shows.
    pub code: String,
    pub host_fingerprint: String,
    pub viewer_fingerprint: String,
    /// The pin-store target being paired ("192.168.50.4:7420", "listen:7420").
    pub target: String,
    /// Who is on the other end (`peer_label`): the address dialed, or for a connection the Mac
    /// made to this PC, the IP it came from. This is what the prompt names.
    pub peer: String,
    /// The Mac connected to this PC (rather than this PC dialing the Mac).
    pub inbound: bool,
}

/// The address the pairing prompt names: for a connection the Mac made to this PC, the IP it
/// actually came from (never the configured Mac address, which says nothing about who connected);
/// for a connection this PC dialed, the target it dialed.
pub fn peer_label(target: &str, inbound: Option<std::net::IpAddr>) -> String {
    match inbound {
        Some(ip) => crate::peers::canonical(ip).to_string(),
        None => target.to_string(),
    }
}

/// What to do with the code. A Mac shows one to compare, the others ask for it to be typed; which it
/// is isn't known before they have paired.
pub const PAIR_CODE: &str = "Type this code on the other computer, or check that it shows the same one.";
pub const PAIR_NOTE: &str = "If the codes differ, or the other computer refuses the code, choose Cancel: something may be intercepting the connection.";

/// The pairing prompt's headline.
pub fn pair_headline(p: &PairPrompt) -> String {
    if p.inbound {
        format!("The computer at {} connected to {HERE} and asks to pair.\nContinue only if you started pairing there. {PAIR_CODE}", p.peer)
    } else {
        format!("Pair {HERE} with the computer at {}?\n{PAIR_CODE}", p.peer)
    }
}

/// What happens after msg2 when this viewer would ask to pair (docs/PROTOCOL.md §2.3–2.4).
/// Ok(()) = no pairing needed, or go ahead and send the pair request.
/// - A connection the Mac made to this PC may only start pairing a *new* host key (nothing
///   pinned) while this PC's inbound pairing window is open (`Auth::inbound_pairing`), so a
///   random LAN host can't raise the prompt whenever it likes.
/// - msg2 says the Mac's pairing window is closed: the host would only answer AuthResult 2, so
///   don't send the pair request at all.
pub fn pairing_gate(
    wants_pairing: bool,
    pinned: bool,
    host_window_open: bool,
    inbound: Option<std::net::IpAddr>,
    inbound_allowed: &dyn Fn() -> bool,
) -> Result<(), ConnectError> {
    if !wants_pairing {
        return Ok(());
    }
    if let Some(ip) = inbound {
        if !pinned && !inbound_allowed() {
            return Err(ConnectError::InboundPairingClosed { peer: crate::peers::canonical(ip).to_string() });
        }
    }
    if !host_window_open {
        return Err(ConnectError::HostPairingClosed);
    }
    Ok(())
}

/// Asks the user to compare the pairing code. Implemented by the GUI (a dialog) and the console.
pub trait PairingUi: Send + Sync {
    /// Show `p` and block until the user answers: true = the codes match.
    fn confirm(&self, p: &PairPrompt) -> bool;
    /// The host ended the pairing (declined on the Mac, timed out, disconnected) while the
    /// prompt may still be open: close it (confirm then returns false).
    fn dismiss(&self) {}
}

/// Decided by the caller, never inferred from a pin, address or tunnel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    Ordinary,
    Managed,
}

/// Viewer identity and trust state for one connection attempt.
#[derive(Clone)]
pub struct Auth {
    pub kind: SessionKind,
    pub identity: Identity,
    /// Viewer name sent in msg3 (shown in the Mac's paired-viewer list).
    pub name: String,
    /// Pin-store target (`config::pin_target`), shown while pairing.
    pub target: String,
    /// The host key pinned for this target, if paired.
    pub pinned: Option<[u8; 32]>,
    /// Every key pinned by this viewer: one of them needs no new pairing at another address (`pins`).
    pub known: std::collections::HashSet<[u8; 32]>,
    /// Ask to pair even though a key is pinned (the host said it no longer knows this viewer).
    /// The host key must still equal the pin.
    pub request_pairing: bool,
    pub pairing: Arc<dyn PairingUi>,
    /// Whether a connection the Mac made to this PC may pair a new host key right now (this PC's
    /// inbound pairing window, see `pairing_gate`). Asked only when it matters.
    pub inbound_pairing: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// For two attempts to reach the same host at once: from where the host has proven its key, one goes on
/// at a time, and none after one has succeeded. A host takes the newer session, so a late second one
/// would end the first.
#[derive(Default)]
pub struct Turn {
    over: std::sync::atomic::AtomicBool,
    one: Mutex<()>,
}

impl Turn {
    pub fn too_late() -> ConnectError {
        ConnectError::Io(std::io::Error::new(std::io::ErrorKind::Interrupted, "not needed any more"))
    }
    fn take(&self) -> Result<std::sync::MutexGuard<'_, ()>, ConnectError> {
        let g = self.one.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_over() { Err(Self::too_late()) } else { Ok(g) }
    }
    /// The one with the turn is through. Err = given up meanwhile.
    fn won(&self) -> Result<(), ConnectError> {
        if self.over.swap(true, std::sync::atomic::Ordering::SeqCst) { Err(Self::too_late()) } else { Ok(()) }
    }
    #[cfg(test)]
    pub fn run<T>(&self, f: impl FnOnce() -> Result<T, ConnectError>) -> Result<T, ConnectError> {
        let _turn = self.take()?;
        let done = f()?;
        self.won().map(|()| done)
    }
    pub fn give_up(&self) {
        self.over.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn is_over(&self) -> bool {
        self.over.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub struct Connection {
    pub sender: Sender,
    pub host_name: String,
    pub config: VideoConfig,
    pub clock: Arc<Mutex<ClockSync>>,
    /// The host's static public key (equal to the pin, or newly paired).
    pub host_key: [u8; 32],
    /// Which identity keys the viewer could check on this connection.
    #[cfg_attr(not(any(windows, test, all(target_os = "linux", feature = "linux-desktop"))), expect(dead_code, reason = "only the desktop viewer displays this"))]
    pub(crate) identity_check: Outcome,
    /// This connection completed a pairing: the caller pins `host_key` for the target.
    pub paired: bool,
    /// No key was pinned for the target, but this one is for another address: the caller pins it here too (`pins`).
    pub known: bool,
    udp_video: bool,
    reader: Option<(BufReader<TcpStream>, Opener)>,
    stop: Arc<StopFlag>,
    /// It came through a meeting point (docs/AWAY_PROTOCOL.md): the other end of `stream`.
    away: Option<Arc<crate::away::Carrier>>,
    /// It took a direct way (`direct_way`), from this address.
    direct: Option<std::net::Ipv4Addr>,
    /// Managed session: which host records are accepted (`cloud::perms`); None = all.
    inbound_filter: Option<crate::cloud::perms::PlainFilter>,
}

#[derive(Debug)]
pub enum ConnectError {
    Resolve(String),
    Io(std::io::Error),
    Crypto(CryptoError),
    Protocol(String),
    /// Do not let another route silently retry without the announced key.
    SigningFailed,
    /// Only the type byte of an out-of-order record is safe to show.
    UnexpectedMessage { expected: &'static str, tag: u8 },
    Handshake(HsError),
    /// The response carried the v1 magic.
    HostIsV1,
    ClosedBeforeHandshake,
    /// HostPreamble status != 0: 1 unsupported version, 2 paused, 3 rate limited.
    Refused { status: u16, version: u16 },
    /// The host presented a different key than the one pinned for this target.
    HostKeyChanged { pinned: [u8; 32], presented: [u8; 32] },
    /// AuthResult with a nonzero code (protocol::AUTH_*).
    Rejected(u8),
    /// The user on this PC said the codes don't match (or closed the dialog).
    PairingCancelled,
    /// Pairing broke off (bad commitment, connection dropped, timeout).
    PairingFailed(String),
    /// This viewer would ask to pair, but msg2 says the Mac's pairing window is closed: it closed
    /// the connection instead of sending a pair request the host would refuse (AuthResult 2).
    HostPairingClosed,
    /// A Mac connected to this unpaired PC to pair while this PC's inbound pairing window was
    /// closed (`pairing_gate`); `peer` is the IP it came from.
    InboundPairingClosed { peer: String },
    /// Not at its address, and the call through the meeting point didn't come about either. `silent`:
    /// nothing answered at the address (`nobody_there`).
    Away { why: crate::away::viewer::NoCall, silent: bool },
}

/// The computer Glide runs on, as its messages call it.
pub const HERE: &str = if cfg!(target_os = "linux") { "this computer" } else { "this PC" };

pub const PAIRING_DISABLED: &str = "Your organization disabled local pairing. Ask your administrator for access to this computer.";

/// How to let the other computer accept a new one. It hasn't said what it is before the two are paired.
const ALLOW_PAIRING: &str = "There, choose Settings → This Computer → Pair New Viewer… (Mac) or This computer → Pair a computer (Windows), or run “glide host pair” (Linux)";

/// How to forget the one that was paired.
const FORGET: &str = if cfg!(target_os = "linux") { "run “glide forget ADDRESS” in a terminal, then pair again" } else { "choose Unpair… for it in Glide’s list of computers, then pair again" };

/// Still an I/O timeout for retry and fallback, but the port did answer.
#[derive(Debug)]
struct HandshakeTimeout;

impl std::fmt::Display for HandshakeTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the host accepted the connection but never started the handshake (is a firewall on the host holding it?)")
    }
}

impl std::error::Error for HandshakeTimeout {}

fn handshake_timeout(e: &std::io::Error) -> bool {
    e.get_ref().is_some_and(|cause| cause.is::<HandshakeTimeout>())
}

#[derive(Debug)]
struct SlowConnection;

impl std::fmt::Display for SlowConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the host answered, but the connection is too slow")
    }
}

impl std::error::Error for SlowConnection {}

/// After the host's selection, keep network fallback but don't wake it.
fn after_answer(e: std::io::Error) -> ConnectError {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    match e.kind() {
        TimedOut | WouldBlock => ConnectError::slow(),
        _ => ConnectError::Io(e),
    }
}

impl ConnectError {
    pub(crate) fn slow() -> Self {
        Self::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, SlowConnection))
    }

    pub(crate) fn slow_connection(&self) -> bool {
        matches!(self, Self::Io(e) if e.get_ref().is_some_and(|cause| cause.is::<SlowConnection>()))
    }

    /// Local diagnostics, separate from the status card. Resolver input and transport errors can
    /// include an address, a full link or server-supplied text. Keep only their kind and OS code.
    pub fn log_reason(&self) -> String {
        use crate::away::{viewer::NoCall, NoLine};
        match self {
            Self::Resolve(_) => "address lookup failed".into(),
            Self::Io(_) if self.slow_connection() => "host answered but connection timed out".into(),
            Self::Io(e) if handshake_timeout(e) => "handshake timed out".into(),
            Self::Io(e) | Self::Crypto(CryptoError::Io(e)) => io_reason(e),
            Self::Away { why, silent } => {
                let reason = match why {
                    NoCall::Failed(_) => "call failed".into(),
                    NoCall::Line(NoLine::Network(_)) => "server unreachable".into(),
                    _ => why.to_string(),
                };
                format!("meeting point: {reason} (address silent: {silent})")
            }
            Self::HostKeyChanged { .. } => "host key changed".into(),
            Self::InboundPairingClosed { .. } => "inbound pairing closed".into(),
            Self::Refused { status, version } => {
                let why = match *status {
                    crate::handshake::ST_UNSUPPORTED_VERSION => "unsupported version",
                    crate::handshake::ST_PAUSED => "paused",
                    crate::handshake::ST_RATE_LIMITED => "rate limited",
                    _ => "refused",
                };
                format!("handshake: {why} (status {status}, version {version})")
            }
            Self::Rejected(code) => {
                use crate::protocol::*;
                let why = match *code {
                    AUTH_UNKNOWN_VIEWER => "unknown viewer",
                    AUTH_PAIRING_CLOSED => "pairing closed",
                    AUTH_DECLINED => "declined",
                    AUTH_TIMEOUT => "pairing timed out",
                    AUTH_BUSY => "busy",
                    proof::REFUSED => "identity proof refused",
                    _ => "rejected",
                };
                format!("authentication: {why} (AuthResult {code})")
            }
            // Only report known conditions from free-form descriptions. Never copy the text.
            Self::Protocol(s) if s == "host closed the connection after the handshake" => "closed while waiting for ServerHello".into(),
            Self::Protocol(s) if s.starts_with("handshake timed out") => "handshake timed out".into(),
            Self::Protocol(_) => "protocol error during handshake".into(),
            Self::PairingFailed(s) if s.starts_with("timed out waiting") => "pairing confirmation timed out".into(),
            Self::PairingFailed(s) if s == "the host closed the connection" => "host disconnected during pairing".into(),
            Self::PairingFailed(s) if s.contains("doesn't match its commitment") => "pairing commitment mismatch".into(),
            Self::PairingFailed(_) => "pairing failed".into(),
            Self::SigningFailed | Self::UnexpectedMessage { .. } | Self::PairingCancelled | Self::HostPairingClosed
            | Self::Handshake(_) | Self::Crypto(_) | Self::HostIsV1 | Self::ClosedBeforeHandshake => self.to_string(),
        }
    }

    /// The attempt got an answer, not a connection failure: the host's AuthResult, or a pairing
    /// that reached the code prompt and was declined / cancelled / timed out / broke off. Retrying
    /// the same Mac on another address would not change it (and would spend another of the
    /// host's failed-attempt slots), so `try_substitutes` doesn't fall through on these.
    pub fn is_final(&self) -> bool {
        matches!(self, ConnectError::SigningFailed | ConnectError::Rejected(_) | ConnectError::PairingCancelled | ConnectError::PairingFailed(_))
    }

    /// Nothing answered: the computer may be off or asleep. A refused connection is an answer.
    pub fn nobody_there(&self) -> bool {
        match self {
            ConnectError::Resolve(_) => true,
            ConnectError::Io(e) => e.kind() != std::io::ErrorKind::ConnectionRefused && !handshake_timeout(e) && !self.slow_connection(),
            ConnectError::Away { why, silent } => *silent && !why.shows_it_is_on(),
            _ => false,
        }
    }

    /// The host doesn't accept this viewer's key (unknown / not paired): retrying without
    /// pairing won't help.
    pub fn is_unknown_viewer(&self) -> bool {
        matches!(self, ConnectError::Rejected(crate::protocol::AUTH_UNKNOWN_VIEWER))
    }

    /// One-line status for the viewer window. `host` names the target.
    pub fn user_message(&self, host: &str) -> String {
        use crate::protocol::*;
        use std::io::ErrorKind;
        match self {
            ConnectError::Resolve(addr) => format!("Can't find {addr}. Check the spelling or use the computer's IP address"),
            ConnectError::Io(e) => match e.kind() {
                ErrorKind::ConnectionRefused => format!("{host} refused the connection. Open Glide there, check “Allow this computer to be controlled” and verify the port"),
                ErrorKind::TimedOut if self.slow_connection() => format!("{host} answered, but the connection is too slow"),
                ErrorKind::TimedOut if handshake_timeout(e) => {
                    format!("{host} accepted the connection but never started the handshake. Check that its firewall allows Glide")
                }
                ErrorKind::TimedOut | ErrorKind::WouldBlock => format!("{host} didn't answer in time. Check that it's awake and its firewall allows Glide"),
                ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable | ErrorKind::NetworkDown => {
                    format!("Can't reach {host}. Check your network or VPN and verify the address")
                }
                ErrorKind::PermissionDenied => format!("Network access denied on {HERE}. Check Glide's firewall permissions or ask your administrator"),
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof => {
                    format!("The connection to {host} closed. Check your network and make sure Glide is running there")
                }
                _ => format!("Can't connect to {host}. Check the address and network"),
            },
            ConnectError::Handshake(HsError::BadMagic { .. }) => format!("The service at {host} doesn't appear to be Glide. Check the address and port"),
            ConnectError::Handshake(_) | ConnectError::Crypto(_) => format!("Couldn't establish a secure connection to {host}. Verify the address and update Glide on both computers"),
            ConnectError::SigningFailed => "Could not sign this viewer’s identity proof. Restart Glide to try the signing key again".into(),
            ConnectError::Protocol(_) | ConnectError::UnexpectedMessage { .. } => format!("Unexpected response from {host}. Check the port and make sure Glide is up to date on both computers"),
            ConnectError::HostIsV1 => {
                format!("{host} uses Glide v1. Update Glide there")
            }
            ConnectError::ClosedBeforeHandshake => {
                format!("{host} closed the connection before the handshake. Check that Glide accepts LAN connections and that the address and port are correct")
            }
            ConnectError::Refused { status: 1, version } => {
                format!("{host} and this viewer could not agree on a Glide handshake version (host reported v{version}). Update the older side")
            }
            ConnectError::Refused { status: 2, .. } => format!("{host} isn't accepting connections. Resume Glide there if paused, or ask its administrator about local access"),
            ConnectError::Refused { status: 3, .. } => format!("{host} blocked new attempts after too many failures. Wait a moment before trying again"),
            ConnectError::Refused { status, .. } => format!("{host} refused the connection (status {status}). Check whether Glide allows connections there"),
            ConnectError::HostKeyChanged { presented, .. } => format!(
                "HOST KEY CHANGED for {host} (now {}). This could be an impersonation attempt. If you reset or reinstalled Glide, {}",
                crate::handshake::fingerprint(presented),
                FORGET
            ),
            ConnectError::Rejected(AUTH_UNKNOWN_VIEWER) => {
                format!("{host} doesn't recognize {HERE}. {ALLOW_PAIRING}; a code will appear here")
            }
            ConnectError::Rejected(AUTH_PAIRING_CLOSED) | ConnectError::HostPairingClosed => {
                format!("Not paired with {host} yet, and it isn't accepting pairing. {ALLOW_PAIRING}; a code will appear here")
            }
            ConnectError::InboundPairingClosed { peer } => format!(
                "A Mac at {peer} asked to pair, but this PC accepts pairing from the Mac only in the first {} minutes after Glide starts. To allow it, choose “Allow the Mac to pair” in the tray icon menu",
                crate::peers::INBOUND_PAIRING_WINDOW.as_secs() / 60
            ),
            ConnectError::Rejected(AUTH_DECLINED) => format!("{host} declined pairing. Check with the person there before trying again"),
            ConnectError::Rejected(AUTH_TIMEOUT) => format!("Pairing timed out. Start pairing again on {host} and confirm the new code on both devices"),
            ConnectError::Rejected(AUTH_BUSY) => format!(
                "{host} is busy: another device asked to pair at the same time (so {host} stopped pairing), or another session is running. If you were pairing, start pairing there again; if that wasn't you, someone else may be trying to pair"
            ),
            ConnectError::Rejected(proof::REFUSED) => format!("{host} could not verify this viewer’s identity proof"),
            ConnectError::Rejected(c) => format!("{host} rejected this viewer (code {c}). Ask the person there to check access in Glide"),
            ConnectError::PairingCancelled => format!("Pairing cancelled on {HERE}"),
            ConnectError::PairingFailed(s) if s.contains("doesn't match its commitment") => {
                format!("The pairing details from {host} didn't match. Verify the other computer's identity before pairing again")
            }
            ConnectError::PairingFailed(_) => format!("Pairing with {host} failed. Verify the other computer's identity before pairing again"),
            ConnectError::Away { why, .. } => {
                use crate::away::{viewer::NoCall, NoLine};
                match why {
                    NoCall::Failed(_) | NoCall::Line(NoLine::Network(_)) => format!("Can't reach {host}. Check your network and meeting point settings"),
                    _ => format!("Can't reach {host} at its address or through the server ({why})"),
                }
            }
        }
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Resolve(s) => write!(f, "cannot resolve {s}"),
            ConnectError::Io(e) => write!(f, "{e}"),
            ConnectError::Crypto(e) => write!(f, "{e}"),
            ConnectError::SigningFailed => write!(f, "identity signing failed"),
            ConnectError::Protocol(s) => write!(f, "{s}"),
            ConnectError::UnexpectedMessage { expected, tag } => write!(f, "expected {expected}, got message type 0x{tag:02x}"),
            ConnectError::Handshake(e) => write!(f, "{e}"),
            ConnectError::HostIsV1 => write!(f, "host answered with Glide v1"),
            ConnectError::ClosedBeforeHandshake => write!(f, "host closed the connection before the handshake"),
            ConnectError::Refused { status, version } => write!(f, "host refused the handshake (status {status}, version {version})"),
            ConnectError::HostKeyChanged { pinned, presented } => write!(
                f,
                "host key changed: pinned {}, presented {}",
                crate::handshake::fingerprint(pinned),
                crate::handshake::fingerprint(presented)
            ),
            ConnectError::Rejected(c) => write!(f, "host rejected the viewer (AuthResult {c})"),
            ConnectError::PairingCancelled => write!(f, "pairing cancelled by the user"),
            ConnectError::PairingFailed(s) => write!(f, "pairing failed: {s}"),
            ConnectError::Away { why: e, .. } => write!(f, "not at its address, and from away: {e}"),
            ConnectError::HostPairingClosed => write!(f, "the host's pairing window is closed (no pair request sent)"),
            ConnectError::InboundPairingClosed { peer } => write!(f, "{peer} asked to pair while this PC's inbound pairing window is closed"),
        }
    }
}

impl std::error::Error for ConnectError {}

impl From<std::io::Error> for ConnectError {
    fn from(e: std::io::Error) -> Self {
        ConnectError::Io(e)
    }
}

fn is_eof(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
    )
}

/// A host record a managed session doesn't allow was dropped. A file offer gets a polite decline
/// (status 1, receiving turned off) so the host doesn't wait for an answer.
fn refused_inbound(pt: &[u8], sender: &Sender) {
    use crate::protocol::{FileMsg, MSG_FILE_OFFER};
    if pt.first() == Some(&MSG_FILE_OFFER) && pt.len() >= 5 {
        let id = u32::from_le_bytes([pt[1], pt[2], pt[3], pt[4]]);
        let _ = sender.send(&ClientMsg::File(FileMsg::Answer { id, status: 1, detail: "not allowed by your organization".into() }));
    }
}

/// Parse `host`, `host:port`, `[v6]:port`; default port 7420.
pub fn parse_addr(s: &str) -> String {
    let has_port = if s.starts_with('[') { s.contains("]:") } else { s.matches(':').count() == 1 };
    if has_port {
        s.to_string()
    } else if s.contains(':') && !s.starts_with('[') {
        format!("[{s}]:{}", crate::protocol::DEFAULT_PORT) // bare IPv6
    } else {
        format!("{s}:{}", crate::protocol::DEFAULT_PORT)
    }
}

/// The handshake's additional writes share the read deadline, including after short writes.
/// Restore the socket's timeout for subsequent user confirmation and streaming.
pub(crate) fn write_handshake(mut s: &TcpStream, mut data: &[u8], until: Instant) -> std::io::Result<()> {
    use std::io::ErrorKind;
    let previous = s.write_timeout()?;
    let result = (|| {
        while !data.is_empty() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            s.set_write_timeout(Some(left.max(Duration::from_millis(1))))?;
            match s.write(data) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    })();
    result.and(s.set_write_timeout(previous))
}

/// Shared by every viewer path and the update probe. The optional XXhfs exchange uses the
/// original deadline. Neither pattern sends the viewer's static identity until msg3.
pub(crate) fn read_host_key(stream: &mut TcpStream, hs: &mut ViewerHandshake, preauth: Instant) -> Result<([u8; 32], crate::handshake::HostInfo), ConnectError> {
    read_host_reply(stream, hs, preauth, &|_| {})
}

pub(crate) enum Progress {
    Answered,
    Proofs(Duration),
    /// A computer paired at another address proved its key in msg2.
    #[cfg_attr(not(any(windows, test, all(target_os = "linux", feature = "linux-desktop"))), expect(dead_code, reason = "only the desktop viewer recognizes other addresses"))]
    Known([u8; 32], Option<u16>),
    Pairing,
}

fn read_host_reply(stream: &mut TcpStream, hs: &mut ViewerHandshake, preauth: Instant, progress: &dyn Fn(Progress)) -> Result<([u8; 32], crate::handshake::HostInfo), ConnectError> {
    if let Err(e) = write_handshake(stream, &hs.first_flight(), preauth) {
        // Already closed by the peer (e.g. a connection the Mac gave up on while it waited in
        // the listen backlog): like closing before the preamble, nothing came from the host.
        return Err(if is_eof(&e) || e.kind() == std::io::ErrorKind::BrokenPipe { ConnectError::ClosedBeforeHandshake } else { ConnectError::Io(e) });
    }
    let mut pre = [0u8; HOST_PREAMBLE_LEN];
    let mut reading = timed(stream, preauth);
    let closed = |e: std::io::Error| {
        if is_eof(&e) {
            ConnectError::ClosedBeforeHandshake
        } else if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
            // The OS reports a read deadline as WouldBlock ("Resource temporarily unavailable") on
            // macOS and Linux, which reads like a failed connect. Say what happened instead: the TCP
            // connection opened but the host never answered (often a firewall holding it on the Mac).
            ConnectError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, HandshakeTimeout))
        } else {
            ConnectError::Io(e)
        }
    };
    reading.read_exact(&mut pre[..4]).map_err(closed)?;
    if &pre[..4] == b"GLD1" {
        return Err(ConnectError::HostIsV1);
    }
    reading.read_exact(&mut pre[4..]).map_err(closed)?;
    let (version, extra) = match hs.read_selection(&pre) {
        Ok(v) => v,
        Err(HsError::BadMagic { v1: true }) => return Err(ConnectError::HostIsV1),
        Err(HsError::Status { version, status }) => return Err(ConnectError::Refused { status, version }),
        Err(e) => return Err(ConnectError::Handshake(e)),
    };
    progress(Progress::Answered);
    if let Some(msg1) = extra {
        write_handshake(stream, &msg1, preauth).map_err(after_answer)?;
    }
    let msg2 = read_msg2_frame(&mut timed(stream, preauth), version).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidData { ConnectError::Protocol(e.to_string()) } else { after_answer(e) }
    })?;
    hs.read_msg2(&msg2, version).map_err(ConnectError::Handshake)
}

/// Reverse connect, asking first (`win::reverse`): check that the Mac that dialed in on `stream`
/// holds the `pinned` key, then hang up before msg3. A throwaway key stands in for this viewer's,
/// which msg3 would carry, so the Mac learns nothing about this PC; it sees a dial that ended
/// before authenticating and redials later, backing off (PROTOCOL.md §0, §2.5).
pub fn check_host_key(mut stream: TcpStream, pinned: [u8; 32], timeout: Duration) -> Result<(), ConnectError> {
    stream.set_nodelay(true).map_err(ConnectError::Io)?;
    let preauth = Instant::now() + timeout.min(HANDSHAKE_TIMEOUT).max(Duration::from_millis(50));
    let mut hs = ViewerHandshake::new(Identity::generate().secret(), "", None, None);
    let r = read_host_key(&mut stream, &mut hs, preauth);
    let _ = stream.shutdown(Shutdown::Both);
    match r? {
        (presented, _) if presented == pinned => Ok(()),
        (presented, _) => Err(ConnectError::HostKeyChanged { pinned, presented }),
    }
}

/// Largest record body before the session is authenticated (ServerHello carries a name; the
/// auth-phase messages are tiny).
pub const PREAUTH_MAX_RECORD: usize = 64 * 1024;
/// The first record of a pairing: PairReveal (1 + 32 bytes) or AuthResult (2), + 16-byte tag.
pub const PAIR_REVEAL_MAX_RECORD: usize = 1 + 32 + crate::crypto::TAG_LEN;
/// AuthResult after the codes were compared: 2 bytes + tag.
pub const AUTH_RESULT_MAX_RECORD: usize = 2 + crate::crypto::TAG_LEN;

/// A socket handle whose read timeout can be set (TcpStream, or the BufReader around one).
trait HasSocket: Read {
    fn socket(&self) -> &TcpStream;
}
impl HasSocket for TcpStream {
    fn socket(&self) -> &TcpStream {
        self
    }
}
impl HasSocket for BufReader<TcpStream> {
    fn socket(&self) -> &TcpStream {
        self.get_ref()
    }
}

/// Reads with a wall-clock deadline: every read() gets only the time left, so a peer that drips
/// bytes can't stretch the phase (a per-read timeout alone would restart on every byte).
struct Timed<'a, R: HasSocket> {
    r: &'a mut R,
    until: Instant,
    cancelled: Option<&'a std::sync::atomic::AtomicBool>,
}

impl<R: HasSocket> Read for Timed<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let left = self.until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "connection read deadline exceeded"));
            }
            if self.cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(std::io::Error::new(std::io::ErrorKind::ConnectionAborted, "pairing cancelled"));
            }
            let timeout = if self.cancelled.is_some() { left.min(Duration::from_millis(200)) } else { left };
            self.r.socket().set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
            let read = self.r.read(buf);
            if self.cancelled.is_some() && read.as_ref().is_err_and(|e| matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock)) {
                continue;
            }
            return read;
        }
    }
}

fn timed<R: HasSocket>(r: &mut R, until: Instant) -> Timed<'_, R> {
    Timed { r, until, cancelled: None }
}

/// Keep the wire type for diagnostics. Never format a decoded message, even on a pairing error:
/// it could be a nonce, clipboard data, a file or a meeting point link.
fn read_host_msg(opener: &mut Opener, r: &mut BufReader<TcpStream>, buf: &mut Vec<u8>, max: usize, until: Instant) -> Result<(HostMsg, u8), ConnectError> {
    read_host_record(opener, timed(r, until), buf, max).map_err(|e| match e {
        ConnectError::Io(e) => after_answer(e),
        other => other,
    })
}

fn read_host_record(opener: &mut Opener, mut reader: impl Read, buf: &mut Vec<u8>, max: usize) -> Result<(HostMsg, u8), ConnectError> {
    match opener.read_record_max_into(&mut reader, buf, max) {
        Ok(()) => {}
        Err(CryptoError::Io(e)) => return Err(ConnectError::Io(e)),
        Err(e) => return Err(ConnectError::Crypto(e)),
    }
    let msg = HostMsg::decode_slice(buf).map_err(|e| ConnectError::Protocol(format!("bad host message: {e}")))?;
    Ok((msg, buf[0]))
}

fn proof_error(reason: &'static str) -> ConnectError {
    crate::viewer_log!("identity: {reason}");
    match reason {
        proof::DEADLINE => ConnectError::slow(),
        _ => ConnectError::Protocol(reason.into()),
    }
}

fn read_host_proof(reader: impl Read, opener: &mut Opener) -> Result<Incoming, ConnectError> {
    proof::receive(reader, opener, Role::Host).map_err(|e| match e {
        proof::ReceiveError::Io(e) => {
            crate::viewer_log!("identity: reading host proof failed ({})", io_reason(&e));
            after_answer(e)
        }
        proof::ReceiveError::Protocol(reason) => proof_error(reason),
    })
}

fn unexpected_host_message(expected: &'static str, tag: u8) -> ConnectError {
    ConnectError::UnexpectedMessage { expected, tag }
}

/// The port each system's host listens on, in the order in which an answer counts when an address
/// has none (`tcp_connect`): Windows, Linux, Mac. 7420 comes last because a Windows or Linux
/// computer's viewer can listen there too, for a Mac that connects to it.
pub const HOST_PORTS: [u16; 3] = [7421, 7422, crate::protocol::DEFAULT_PORT];
/// How long an answer waits for one that comes before it in `HOST_PORTS`.
const PORT_GRACE: Duration = Duration::from_millis(300);

/// Is there a port in `addr`? (`parse_addr` adds one otherwise.)
pub fn has_port(addr: &str) -> bool {
    parse_addr(addr) == addr
}

/// Resolve `addr` and open a TCP connection within `timeout`, before any
/// handshake. Without a port, the ports of all three systems are tried at once (`HOST_PORTS`). Both mode uses a short timeout so it can turn to its listener quickly when the
/// network blocks PC → Mac, and tells "can't reach the Mac" (Resolve / Io here) apart from
/// handshake errors.
pub fn tcp_connect(addr: &str, timeout: Duration) -> Result<TcpStream, ConnectError> {
    let start = Instant::now();
    let addresses = resolve_within(&parse_addr(addr), timeout).map_err(|e| match e {
        ConnectError::Resolve(_) => ConnectError::Resolve(addr.to_string()),
        e => e,
    })?;
    let left = timeout.saturating_sub(start.elapsed());
    if has_port(addr) {
        connect_any(addresses, left)
    } else {
        connect_ports(&addresses, &HOST_PORTS, left)
    }
}

/// Connects to every one of `ports` at once. The first in their order that answers counts, if it does
/// so within `PORT_GRACE` of the first answer; the others are closed before anything is sent.
fn connect_ports(addresses: &[std::net::SocketAddr], ports: &[u16], timeout: Duration) -> Result<TcpStream, ConnectError> {
    let (tx, rx) = std::sync::mpsc::channel();
    for (i, port) in ports.iter().enumerate() {
        let (tx, port) = (tx.clone(), *port);
        let to: Vec<_> = addresses.iter().map(|a| std::net::SocketAddr::new(a.ip(), port)).collect();
        thread::Builder::new().name("glide-port".into()).spawn(move || {
            let _ = tx.send((i, connect_any(to, timeout)));
        }).map_err(ConnectError::Io)?;
    }
    drop(tx);
    let mut waiting: Vec<usize> = (0..ports.len()).collect();
    let mut best: Option<(usize, TcpStream)> = None;
    let mut error: Option<std::io::Error> = None;
    let mut until = Instant::now() + timeout + PORT_GRACE;
    while let Ok((i, r)) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        waiting.retain(|w| *w != i);
        match r {
            Ok(s) if best.as_ref().is_none_or(|(b, _)| i < *b) => {
                until = until.min(Instant::now() + PORT_GRACE);
                best = Some((i, s));
            }
            Ok(_) => {}
            // "Refused" says more than silence: the computer is there.
            Err(ConnectError::Io(e)) if error.is_none() || e.kind() == std::io::ErrorKind::ConnectionRefused => error = Some(e),
            Err(_) => {}
        }
        if best.as_ref().is_some_and(|(b, _)| waiting.iter().all(|w| w > b)) {
            break;
        }
    }
    best.map(|(_, s)| s).ok_or_else(|| ConnectError::Io(error.unwrap_or_else(|| std::io::ErrorKind::TimedOut.into())))
}

fn connect_any(addresses: Vec<std::net::SocketAddr>, timeout: Duration) -> Result<TcpStream, ConnectError> {
    let start = Instant::now();
    let prefer_v6 = addresses[0].is_ipv6();
    let (primary, secondary): (Vec<_>, Vec<_>) = addresses.into_iter().partition(|a| a.is_ipv6() == prefer_v6);
    let mut primary = primary.into_iter();
    let mut secondary = secondary.into_iter();
    let count = primary.len() + secondary.len();
    let mut last = std::io::Error::new(std::io::ErrorKind::TimedOut, "TCP connect deadline exceeded");
    for i in 0..count {
        let address = if i % 2 == 0 { primary.next().or_else(|| secondary.next()) } else { secondary.next().or_else(|| primary.next()) };
        let Some(address) = address else { break };
        let left = timeout.saturating_sub(start.elapsed());
        if left.is_zero() {
            break;
        }
        let slice = (left / (count - i) as u32).max(Duration::from_millis(1)).min(left);
        match TcpStream::connect_timeout(&address, slice) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(ConnectError::Io(last))
}

/// Resolve all addresses within the caller's deadline. A slow lookup finishes on its own thread.
pub(crate) fn resolve_within(addr: &str, timeout: Duration) -> Result<Vec<std::net::SocketAddr>, ConnectError> {
    if let Ok(sa) = addr.parse::<std::net::SocketAddr>() {
        return Ok(vec![sa]);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let a = addr.to_string();
    thread::Builder::new().name("glide-resolve".into()).spawn(move || {
        let mut seen = std::collections::HashSet::new();
        let result = a.to_socket_addrs().map(|it| it.filter(|addr| seen.insert(*addr)).collect::<Vec<_>>());
        let _ = tx.send(result);
    }).map_err(ConnectError::Io)?;
    rx.recv_timeout(timeout).ok().and_then(Result::ok).filter(|list| !list.is_empty()).ok_or_else(|| ConnectError::Resolve(addr.to_string()))
}

pub fn bind_listener(port: u16) -> std::io::Result<std::net::TcpListener> {
    fn dual_stack(port: u16) -> std::io::Result<std::net::TcpListener> {
        let socket = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
        socket.set_only_v6(false)?;
        socket.bind(&std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)).into())?;
        socket.listen(128)?;
        Ok(socket.into())
    }
    dual_stack(port).or_else(|_| std::net::TcpListener::bind(("0.0.0.0", port)))
}

/// Time a substituted Tailscale address gets to connect before the target is tried.
pub const SUBSTITUTE_TIMEOUT: Duration = Duration::from_secs(3);

/// Tries the substituted addresses of `candidates` (`tailscale::resolve_dial`: all but the last,
/// which is the target) unless `*skip_substitute`, running `attempt` (the handshake) on each that
/// connects within `SUBSTITUTE_TIMEOUT`. A failure there before the host gave a verdict (transport,
/// handshake, a different key) is not reported: only the target's own result counts (so only it
/// can report a changed host key), and the substitute is skipped for the rest of the session
/// (`*skip_substitute`, which the caller keeps). A verdict that came through the substitute
/// (`ConnectError::is_final`: an AuthResult, a pairing declined or timed out) is returned as is:
/// it came from the same Mac, so redialing its fallback address would only prompt again and
/// spend another of its failed-attempt slots. None = go on with the target.
pub fn try_substitutes<T>(
    candidates: &[String],
    timeout: Duration,
    skip_substitute: &mut bool,
    attempt: &mut impl FnMut(TcpStream) -> Result<T, ConnectError>,
) -> Option<Result<T, ConnectError>> {
    let (_, substitutes) = candidates.split_last()?;
    if *skip_substitute {
        return None;
    }
    for cand in substitutes {
        if let Ok(stream) = tcp_connect(cand, timeout.min(SUBSTITUTE_TIMEOUT)) {
            match attempt(stream) {
                Ok(v) => return Some(Ok(v)),
                Err(e) if e.is_final() => return Some(Err(e)),
                Err(e) => {
                    crate::viewer_log!("alternate address failed before authentication ({}), trying the saved address", e.log_reason());
                    *skip_substitute = true;
                }
            }
        }
    }
    None
}

/// `try_substitutes`, then the target (the last candidate) with the full `timeout`.
pub fn dial_candidates<T>(
    candidates: &[String],
    timeout: Duration,
    skip_substitute: &mut bool,
    mut attempt: impl FnMut(TcpStream) -> Result<T, ConnectError>,
) -> Result<T, ConnectError> {
    let Some(target) = candidates.last() else {
        return Err(ConnectError::Resolve("empty target".into()));
    };
    if let Some(r) = try_substitutes(candidates, timeout, skip_substitute, &mut attempt) {
        return r;
    }
    attempt(tcp_connect(target, timeout)?)
}

impl Connection {
    /// The address this session is connected to.
    pub fn peer(&self) -> Option<std::net::SocketAddr> {
        self.reader.as_ref().and_then(|(r, _)| r.get_ref().peer_addr().ok())
    }

    /// Connect, handshake (pairing if needed), send `hello`, and wait for `ServerHello`.
    pub fn connect(addr: &str, auth: &Auth, hello: &ClientMsg) -> Result<Connection, ConnectError> {
        Self::from_stream(tcp_connect(addr, Duration::from_secs(5))?, auth, hello)
    }

    /// `connect` over `tailscale::resolve_dial` candidates (`dial_candidates`).
    pub fn connect_candidates(candidates: &[String], auth: &Auth, hello: &ClientMsg) -> Result<Connection, ConnectError> {
        dial_candidates(candidates, Duration::from_secs(5), &mut false, |s| Self::from_stream(s, auth, hello))
    }

    /// Reverse-connect mode: listen on `0.0.0.0:port`, accept ONE TCP connection from the
    /// host, then run the normal client protocol on it (the viewer still sends first).
    pub fn listen(port: u16, auth: &Auth, hello: &ClientMsg) -> Result<Connection, ConnectError> {
        let l = bind_listener(port).map_err(ConnectError::Io)?;
        eprintln!("listening on port {port}, waiting for the host to connect...");
        let (stream, peer) = l.accept().map_err(ConnectError::Io)?;
        drop(l);
        eprintln!("host connected from {peer}");
        Self::from_stream_timeout(stream, auth, hello, HANDSHAKE_TIMEOUT, &|| {}, Some(peer.ip()))
    }

    /// Run the client handshake on a stream this viewer dialed.
    pub fn from_stream(stream: TcpStream, auth: &Auth, hello: &ClientMsg) -> Result<Connection, ConnectError> {
        Self::from_stream_timeout(stream, auth, hello, HANDSHAKE_TIMEOUT, &|| {}, None)
    }

    /// `from_stream` for one of two attempts at once.
    pub fn from_stream_in_turn(stream: TcpStream, auth: &Auth, hello: &ClientMsg, turn: &Turn) -> Result<Connection, ConnectError> {
        Self::handshake(stream, auth, hello, HANDSHAKE_TIMEOUT, &|_| {}, None, turn)
    }

    /// Like `from_stream`, with an explicit pre-auth deadline. Everything up to the first
    /// authenticated host record (ServerHello, or PairReveal with a valid commitment) must arrive
    /// within `read_timeout` (plus three seconds for negotiated proofs), enforced through the socket read timeout (on
    /// Windows, shutting a socket down from another thread does not interrupt a blocked recv()).
    /// Only once the host has proven its pairing commitment does the user prompt start; it has its
    /// own total deadline (`PAIRING_TIMEOUT`), and `on_pairing` runs then (listen mode lifts its
    /// pre-auth timer there). `inbound` is the peer's IP when the Mac connected to this PC (None
    /// when this viewer dialed): it decides what the prompt names and `pairing_gate`.
    pub fn from_stream_timeout(
        stream: TcpStream,
        auth: &Auth,
        hello: &ClientMsg,
        read_timeout: Duration,
        on_pairing: &dyn Fn(),
        inbound: Option<std::net::IpAddr>,
    ) -> Result<Connection, ConnectError> {
        let progress = |step| {
            if matches!(step, Progress::Pairing) {
                on_pairing();
            }
        };
        Self::handshake(stream, auth, hello, read_timeout, &progress, inbound, &Turn::default())
    }

    pub(crate) fn handshake(
        mut stream: TcpStream,
        auth: &Auth,
        hello: &ClientMsg,
        read_timeout: Duration,
        progress: &dyn Fn(Progress),
        inbound: Option<std::net::IpAddr>,
        turn: &Turn,
    ) -> Result<Connection, ConnectError> {
        stream.set_nodelay(true).map_err(ConnectError::Io)?;
        let preauth = Instant::now() + read_timeout.min(HANDSHAKE_TIMEOUT).max(Duration::from_millis(50));
        let mut hs = ViewerHandshake::new(auth.identity.secret(), &auth.name, None, None);
        let (host_key, info) = read_host_reply(&mut stream, &mut hs, preauth, progress)?;
        // Who may call this computer isn't about an address: only the pin counts there.
        let known = if inbound.is_none() { &auth.known } else { &Default::default() };
        let verdict = crate::pins::judge(&host_key, auth.pinned.as_ref(), known, auth.request_pairing);
        if verdict == crate::pins::Verdict::Known && auth.kind == SessionKind::Ordinary {
            progress(Progress::Known(host_key, stream.peer_addr().ok().map(|p| p.port())));
        }
        if let (crate::pins::Verdict::Refused, Some(pinned)) = (verdict, auth.pinned) {
            // Abort before msg3: an impostor learns nothing about this viewer.
            let _ = stream.shutdown(Shutdown::Both);
            return Err(ConnectError::HostKeyChanged { pinned, presented: host_key });
        }
        let pairing = verdict == crate::pins::Verdict::Pair;
        if let Err(e) = pairing_gate(pairing, auth.pinned.is_some(), info.pairing_open(), inbound, &*auth.inbound_pairing) {
            // Before msg3: no pair request, and this viewer's identity isn't revealed.
            let _ = stream.shutdown(Shutdown::Both);
            return Err(e);
        }
        // Until this returns.
        let _turn = turn.take()?;
        if proof::ENABLED || auth.identity.proofs.is_some() {
            proof::negotiated(info.version, info.flags, 0).map_err(proof_error)?;
        }
        let signer = match auth.kind {
            SessionKind::Ordinary if !pairing && info.flags & proof::SESSION != 0 => auth.identity.signer(),
            _ => None,
        };
        let flags = if pairing { VIEWER_FLAG_PAIR_REQUEST } else if signer.is_some() { proof::SESSION } else { 0 };
        // Only a pinned revision 3 exchange pays for two extra 5,283-byte records.
        // Never restart the clock or revive an attempt that lost its turn.
        let mut preauth = preauth;
        if signer.is_some() {
            proof::in_time(preauth).map_err(proof_error)?;
            let extra = Duration::from_secs(3);
            preauth += extra;
            progress(Progress::Proofs(extra));
        }
        let mut out = hs.write_msg3(flags);
        let n_v = hs.nonce();
        let est = hs.finish();
        let mut sealer = Sealer::new(est.send_key());
        let mut opener = Opener::new(est.recv_key());
        let exchange = if let Some(signer) = signer {
            let t = Transcript { h: est.handshake_hash, viewer: auth.identity.public(), host: host_key };
            proof::in_time(preauth).map_err(proof_error)?;
            let entry = signer.pairing(Role::Viewer, host_key);
            let frame = signer.sign(&t, None, preauth).map_err(|reason| {
                if auth.identity.signer().is_none() {
                    turn.give_up();
                    ConnectError::SigningFailed
                } else {
                    proof_error(reason)
                }
            })?;
            out.extend(sealer.seal(&frame));
            Some((signer, t, entry))
        } else {
            None
        };
        if !pairing {
            out.extend(sealer.seal(&hello.encode()));
        }
        write_handshake(&stream, &out, preauth).map_err(after_answer)?;
        let mut reader = BufReader::with_capacity(1 << 20, stream.try_clone().map_err(ConnectError::Io)?);
        let mut buf = Vec::new();
        let mut hello_deadline = preauth;

        if pairing {
            // Still pre-auth: PairReveal must come within the same short deadline, and be small.
            let n_h = match read_host_msg(&mut opener, &mut reader, &mut buf, PAIR_REVEAL_MAX_RECORD, preauth) {
                Ok((HostMsg::PairReveal { nonce }, _)) => nonce,
                Ok((HostMsg::AuthResult { code }, _)) => return Err(ConnectError::Rejected(code)),
                Ok((_, tag)) => return Err(unexpected_host_message("PairReveal", tag)),
                Err(ConnectError::Io(e)) if is_eof(&e) => return Err(ConnectError::PairingFailed("the host closed the connection".into())),
                Err(e) => return Err(e),
            };
            if commitment(&n_h) != info.commitment {
                let _ = stream.shutdown(Shutdown::Both);
                return Err(ConnectError::PairingFailed("the host's pairing nonce doesn't match its commitment".into()));
            }
            // The host has committed to this pairing: now (and only now) involve the user.
            progress(Progress::Pairing);
            let pairing_deadline = Instant::now() + PAIRING_TIMEOUT;
            let prompt = PairPrompt {
                code: sas_text(sas_code(&est.handshake_hash, &n_v, &n_h)),
                host_fingerprint: fingerprint(&host_key),
                viewer_fingerprint: auth.identity.fingerprint(),
                target: auth.target.clone(),
                peer: peer_label(&auth.target, inbound),
                inbound: inbound.is_some(),
            };
            crate::viewer_log!("pairing: waiting for confirmation");
            // The host's verdict may arrive while the prompt is open (declined/timeout on the Mac),
            // and the whole pairing has a total deadline: a helper thread reads the verdict until
            // then and closes the prompt as soon as it has one (or time is up).
            let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
            let ui = auth.pairing.clone();
            let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let reading_cancelled = cancelled.clone();
            let watcher = thread::spawn(move || {
                let mut b = Vec::new();
                let reading = Timed { r: &mut reader, until: pairing_deadline, cancelled: Some(&reading_cancelled) };
                let r = read_host_record(&mut opener, reading, &mut b, AUTH_RESULT_MAX_RECORD);
                let _ = done_tx.send(());
                ui.dismiss();
                (r, opener, reader)
            });
            let matched = auth.pairing.confirm(&prompt);
            if done_rx.try_recv().is_ok() {
                // The host ended it first, or the deadline passed.
                let (r, _, _) = watcher.join().expect("pairing watcher");
                let _ = stream.shutdown(Shutdown::Both);
                return Err(match r {
                    Ok((HostMsg::AuthResult { code }, _)) if code != 0 => ConnectError::Rejected(code),
                    // The prompt was already shown. A premature success or an unrelated
                    // reply must stop this attempt, including all alternate addresses.
                    Ok((_, tag)) => ConnectError::PairingFailed(format!("unexpected message type 0x{tag:02x} before confirmation")),
                    Err(ConnectError::Io(e)) if is_eof(&e) => ConnectError::PairingFailed("the host closed the connection".into()),
                    Err(ConnectError::Io(e)) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                        ConnectError::PairingFailed("timed out waiting for the codes to be confirmed".into())
                    }
                    // The prompt was up: whatever broke, it is a pairing that failed (final).
                    Err(e) => ConnectError::PairingFailed(e.to_string()),
                });
            }
            let confirm = sealer.seal(&ClientMsg::PairConfirm { matched }.encode());
            let wrote = stream.write_all(&confirm);
            if !matched || wrote.is_err() {
                cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = stream.shutdown(Shutdown::Both);
                let _ = watcher.join();
                wrote.map_err(|e| ConnectError::PairingFailed(format!("could not send the confirmation: {e}")))?;
                return Err(ConnectError::PairingCancelled);
            }
            let (r, op, rd) = watcher.join().expect("pairing watcher");
            opener = op;
            reader = rd;
            match r {
                Ok((HostMsg::AuthResult { code: 0 }, _)) => {}
                Ok((HostMsg::AuthResult { code }, _)) => return Err(ConnectError::Rejected(code)),
                Ok((_, tag)) => return Err(ConnectError::PairingFailed(format!("expected AuthResult, got message type 0x{tag:02x}"))),
                Err(ConnectError::Io(e)) if is_eof(&e) => return Err(ConnectError::PairingFailed("the host closed the connection".into())),
                Err(ConnectError::Io(e)) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                    let _ = stream.shutdown(Shutdown::Both);
                    return Err(ConnectError::PairingFailed("timed out waiting for the other computer to confirm".into()));
                }
                Err(e) => return Err(ConnectError::PairingFailed(e.to_string())),
            }
            crate::viewer_log!("pairing: confirmed on both computers");
            hello_deadline = Instant::now() + HANDSHAKE_TIMEOUT;
            stream.write_all(&sealer.seal(&hello.encode())).map_err(after_answer)?;
        }

        let mut identity_check = Outcome::One;
        if let Some((signer, transcript, entry)) = exchange {
            match read_host_proof(timed(&mut reader, preauth), &mut opener)? {
                Incoming::Refusal(code) => return Err(ConnectError::Rejected(code)),
                Incoming::Proof(frame) => {
                    if turn.is_over() {
                        return Err(Turn::too_late());
                    }
                    identity_check = signer.check(&transcript, &frame, entry, Role::Viewer, preauth).map_err(proof_error)?.1;
                }
            }
        }
        // <- ServerHello (or AuthResult != 0)
        let (host_name, config) = match read_host_msg(&mut opener, &mut reader, &mut buf, PREAUTH_MAX_RECORD, hello_deadline) {
            Ok((HostMsg::ServerHello { version, host_name, config }, _)) => {
                if version != crate::protocol::PROTOCOL_VERSION {
                    return Err(ConnectError::Protocol(format!("host speaks protocol version {version}")));
                }
                (crate::util::shown_name(&host_name), config)
            }
            Ok((HostMsg::AuthResult { code }, _)) => return Err(ConnectError::Rejected(code)),
            Ok((_, tag)) => return Err(unexpected_host_message("ServerHello", tag)),
            Err(ConnectError::Io(e)) if is_eof(&e) => {
                return Err(ConnectError::Protocol("host closed the connection after the handshake".into()))
            }
            Err(e) => return Err(e),
        };
        if signer.is_some() {
            proof::in_time(preauth).map_err(proof_error)?;
        }
        // Streaming: the host answers the viewer's pings (PING_INTERVAL) even on a static screen,
        // so silence this long means a dead link. Without a timeout, a peer that vanished (Wi-Fi
        // drop, sleep) leaves the receiver blocked forever: Windows' shutdown() doesn't wake recv().
        stream.set_read_timeout(Some(STREAM_READ_TIMEOUT)).map_err(ConnectError::Io)?;
        reader.get_ref().set_read_timeout(Some(STREAM_READ_TIMEOUT)).map_err(ConnectError::Io)?;
        let sender = Sender::new(stream, sealer, WRITE_TIMEOUT).map_err(ConnectError::Io)?;
        turn.won()?;
        crate::viewer_log!("authenticated session handshake revision {}", info.version);
        Ok(Connection {
            sender,
            host_name,
            config,
            clock: Arc::new(Mutex::new(ClockSync::default())),
            host_key,
            identity_check,
            paired: pairing,
            known: verdict == crate::pins::Verdict::Known,
            udp_video: matches!(hello, ClientMsg::ClientHello { codec_caps, .. } if codec_caps & crate::protocol::CAP_UDP_VIDEO != 0),
            reader: Some((reader, opener)),
            stop: StopFlag::new(),
            away: None,
            direct: None,
            inbound_filter: None,
        })
    }

    /// A connection whose handshake a test did, to a viewer that takes video over UDP.
    #[cfg(test)]
    pub(crate) fn after_handshake(stream: TcpStream, sealer: Sealer, opener: Opener) -> Connection {
        let reader = BufReader::new(stream.try_clone().unwrap());
        Connection {
            sender: Sender::new(stream, sealer, WRITE_TIMEOUT).unwrap(),
            host_name: String::new(),
            config: VideoConfig { width: 0, height: 0, codec: crate::protocol::Codec::H264, chroma: 0, color: 0, scale: 1.0 },
            clock: Arc::new(Mutex::new(ClockSync::default())),
            host_key: [0; 32],
            identity_check: Outcome::One,
            paired: false,
            known: false,
            udp_video: true,
            reader: Some((reader, opener)),
            stop: StopFlag::new(),
            away: None,
            direct: None,
            inbound_filter: None,
        }
    }

    /// It took this direct way: its video does, too. Call before `spawn_receiver`.
    pub fn came_directly(&mut self, w: crate::direct_way::Way) {
        self.direct = Some(w.from);
    }

    pub fn direct(&self) -> bool {
        self.direct.is_some()
    }

    /// Its stream was the end of this tunnel. Call before `spawn_receiver`.
    pub fn came_through(&mut self, tunnel: Arc<crate::away::Carrier>) {
        self.away = Some(tunnel);
    }

    pub fn away(&self) -> Option<&Arc<crate::away::Carrier>> {
        self.away.as_ref()
    }

    /// Managed session (docs/ENTERPRISE.md §6.3): enforce `perms` on what this viewer sends and
    /// what it accepts. Call before `spawn_receiver`.
    pub fn restrict(&mut self, perms: crate::cloud::Permissions) {
        use crate::cloud::perms::{filter, Flow};
        self.sender.set_filter(filter(perms, Flow::FromViewer));
        self.inbound_filter = Some(filter(perms, Flow::FromHost));
    }

    /// Start the receive thread. Pongs are folded into `self.clock` before being
    /// passed on. TCP and UDP calls to the handler are serialized. It must be quick or hand off.
    pub fn spawn_receiver<F>(&mut self, handler: F) -> JoinHandle<()>
    where
        F: FnMut(NetEvent) + Send + 'static,
    {
        let (mut reader, mut opener) = self.reader.take().expect("receiver already started");
        let clock = self.clock.clone();
        let stop = self.stop.clone();
        let sender = self.sender.clone();
        let inbound = self.inbound_filter.clone();
        let can_offer = self.udp_video;
        let (away, direct) = (self.away.clone(), self.direct);
        let handler = Arc::new(Mutex::new(handler));
        thread::Builder::new()
            .name("glide-recv".into())
            .spawn(move || {
                let peer = reader.get_ref().peer_addr();
                let mut main = Route { stream: 0, udp: None, last_epoch: 0 };
                let mut others: std::collections::BTreeMap<u8, Route> = Default::default();
                let net = Net { peer: peer.ok(), away: &away, direct, can_offer, sender: &sender, inbound: &inbound, handler: &handler };
                let mut buf = Vec::with_capacity(1 << 20);
                loop {
                    let r = opener.read_record_into(&mut reader, &mut buf);
                    if stop.is_stopped() {
                        // The session ended (it may already run a new connection): stay silent.
                        sender.shutdown();
                        return;
                    }
                    if let Err(e) = r {
                        let why = Closed::from_read(&e, &sender);
                        drop((main, others));
                        handler.lock().unwrap()(NetEvent::Closed(why));
                        sender.shutdown();
                        return;
                    }
                    if inbound.as_ref().is_some_and(|f| !f(&buf)) {
                        refused_inbound(&buf, &sender);
                        continue;
                    }
                    if crate::streams::is_ours(&buf) {
                        use crate::streams::{From, Msg};
                        match Msg::decode(&buf, From::Host) {
                            Some(Msg::Caps { max }) => handler.lock().unwrap()(NetEvent::StreamCaps(max)),
                            Some(Msg::State { stream, open, display, reason }) => {
                                // Its path ends before anyone hears that the stream has.
                                others.remove(&stream);
                                if open && stream != 0 {
                                    others.insert(stream, Route { stream, udp: None, last_epoch: 0 });
                                }
                                handler.lock().unwrap()(NetEvent::StreamState { stream, open, display, reason });
                            }
                            Some(Msg::Data { stream, inner }) => {
                                if let Some(route) = others.get_mut(&stream) {
                                    if net.about_path(route, inner) {
                                        zeroize_offer(&mut buf);
                                        continue;
                                    }
                                    match HostMsg::decode_slice(inner) {
                                        Ok(msg) => handler.lock().unwrap()(route.event(NetEvent::Msg(msg))),
                                        Err(e) => crate::viewer_log!("display stream {stream}: dropped a message ({e})"),
                                    }
                                }
                            }
                            _ => crate::viewer_log!("dropped a message about the other displays that doesn't parse"),
                        }
                        continue;
                    }
                    if net.about_path(&mut main, &buf) {
                        zeroize_offer(&mut buf);
                        continue;
                    }
                    match HostMsg::decode_slice(&buf) {
                        Ok(msg) => {
                            if let HostMsg::Pong { client_time_us, host_time_us } = msg {
                                clock.lock().unwrap().on_pong(client_time_us, host_time_us, now_us());
                            }
                            handler.lock().unwrap()(NetEvent::Msg(msg));
                        }
                        Err(e) => {
                            drop((main, others));
                            handler.lock().unwrap()(NetEvent::Closed(Closed::Error(format!("protocol error: {e}"))));
                            sender.shutdown();
                            return;
                        }
                    }
                }
            })
            .expect("spawn receiver")
    }

    /// Send a Ping every `interval` until the connection closes or `stop()` is called. The first
    /// `PING_BURST` pings go out 50 ms apart so the clock offset is usable within a second.
    pub fn spawn_pinger(&self, interval: Duration) -> JoinHandle<()> {
        let sender = self.sender.clone();
        let stop = self.stop.clone();
        thread::Builder::new()
            .name("glide-ping".into())
            .spawn(move || {
                let mut n = 0u32;
                while !stop.is_stopped() {
                    if sender.send(&ClientMsg::Ping { client_time_us: now_us() }).is_err() {
                        return;
                    }
                    n += 1;
                    let wait = if n < PING_BURST { Duration::from_millis(50) } else { interval };
                    if !stop.sleep(wait) {
                        return;
                    }
                }
            })
            .expect("spawn pinger")
    }

    pub fn stop(&self) {
        self.stop.stop();
        self.sender.shutdown();
    }
}

/// A new path's keys don't stay in memory.
fn zeroize_offer(buf: &mut Vec<u8>) {
    let inner = crate::streams::inner(buf).map_or(&buf[..], |(_, m)| m);
    if inner.first() == Some(&crate::udp::wire::OFFER) {
        zeroize::Zeroize::zeroize(buf);
    }
}

/// How one display's video comes (§9): each has a UDP path of its own.
struct Route {
    /// 0 = the main one.
    stream: u8,
    udp: Option<crate::udp::Path>,
    last_epoch: u16,
}

impl Route {
    fn event(&self, e: NetEvent) -> NetEvent {
        if self.stream == 0 { e } else { NetEvent::Stream(self.stream, Box::new(e)) }
    }

    fn change(&mut self, c: crate::udp::Change) {
        if self.udp.as_ref().is_some_and(|p| p.change(c, &mut self.last_epoch)) {
            self.udp = None;
        }
    }
}

struct Net<'a, F> {
    peer: Option<SocketAddr>,
    away: &'a Option<Arc<crate::away::Carrier>>,
    direct: Option<std::net::Ipv4Addr>,
    can_offer: bool,
    sender: &'a Sender,
    inbound: &'a Option<crate::cloud::perms::PlainFilter>,
    handler: &'a Arc<Mutex<F>>,
}

impl<F: FnMut(NetEvent) + Send + 'static> Net<'_, F> {
    /// Takes messages about the stream's path, and tells the path of others. False = the message
    /// is still to be handled.
    fn about_path(&self, r: &mut Route, pt: &[u8]) -> bool {
        use crate::protocol::{MSG_VIDEO_CONFIG, MSG_VIDEO_FRAME};
        use crate::udp::{wire, Change, Path};
        let tell = |c: wire::Control| {
            let _ = self.sender.send_plaintext(&wire::on_stream(r.stream, c.encode()));
        };
        match pt.first().copied() {
            Some(wire::OFFER) if self.can_offer => {
                if let Some(old) = r.udp.take() {
                    let was_udp = old.shown();
                    drop(old);
                    if was_udp {
                        crate::viewer_log!("video path: TCP (new offer)");
                        self.handler.lock().unwrap()(r.event(NetEvent::VideoPath(false)));
                    }
                }
                let peer = match self.away {
                    None => self.peer.ok_or_else(|| "the host's address is unknown".to_string()),
                    // Through a tunnel, the video goes to it and it passes it on: that of one stream.
                    Some(a) if r.stream == 0 => a.video_address().map_err(|e| e.to_string()),
                    Some(_) => Err("the tunnel carries only the main display's".into()),
                };
                let peer = peer.inspect_err(|e| crate::viewer_log!("display stream {}: no UDP: {e}", r.stream)).ok();
                if let (Some(wire::Control::Offer(o)), Some(mut peer)) = (wire::Control::decode(pt), peer) {
                    if o.acceptable() {
                        let (h, stream) = (self.handler.clone(), r.stream);
                        let handle = move |ev| h.lock().unwrap()(if stream == 0 { ev } else { NetEvent::Stream(stream, Box::new(ev)) });
                        if self.away.is_none() {
                            peer.set_port(o.port);
                        }
                        let bound = |port| {
                            if let Some(a) = self.away {
                                a.set_video_port(port);
                            }
                        };
                        match Path::start(peer, self.direct, bound, o, r.last_epoch, stream, self.sender.clone(), self.inbound.clone(), handle) {
                            Ok(path) => r.udp = Some(path),
                            Err(e) => crate::viewer_log!("UDP setup failed: {e}"),
                        }
                    }
                }
                if r.udp.is_none() {
                    tell(wire::Control::Answer(0));
                }
                true
            }
            Some(wire::PATH) if self.can_offer => {
                if r.udp.is_some() {
                    r.change(match wire::Control::decode(pt) {
                        Some(wire::Control::Path(path)) => Change::Path(path),
                        _ => Change::ProtocolError,
                    });
                } else {
                    tell(wire::Control::Close { epoch: 0, reason: 3 });
                }
                true
            }
            Some(MSG_VIDEO_CONFIG) => {
                if let Some(path) = &r.udp {
                    path.change(Change::Config, &mut r.last_epoch);
                }
                false
            }
            Some(MSG_VIDEO_FRAME) => r.udp.as_ref().is_some_and(Path::active),
            _ => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testhost::{serve, HostCfg, Outcome};
    use std::sync::atomic::AtomicUsize;

    /// Scripted user at the pairing prompt.
    pub(crate) struct TestUi {
        pub answer: bool,
        /// Answer after this long (unless dismissed first).
        pub delay: Duration,
        pub dismissed: AtomicBool,
        pub shown: Mutex<Vec<PairPrompt>>,
        pub dismiss_calls: AtomicUsize,
    }
    impl TestUi {
        pub fn new(answer: bool) -> Arc<TestUi> {
            Arc::new(TestUi { answer, delay: Duration::ZERO, dismissed: AtomicBool::new(false), shown: Mutex::new(vec![]), dismiss_calls: AtomicUsize::new(0) })
        }
    }
    impl PairingUi for TestUi {
        fn confirm(&self, p: &PairPrompt) -> bool {
            self.shown.lock().unwrap().push(p.clone());
            let end = std::time::Instant::now() + self.delay;
            while std::time::Instant::now() < end {
                if self.dismissed.load(Ordering::SeqCst) {
                    return false;
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.answer && !self.dismissed.load(Ordering::SeqCst)
        }
        fn dismiss(&self) {
            self.dismiss_calls.fetch_add(1, Ordering::SeqCst);
            self.dismissed.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn hello() -> ClientMsg {
        ClientMsg::ClientHello { version: 2, codec_caps: 1, view_w: 1, view_h: 1, mode: 0, max_fps: 60, client_name: "t".into() }
    }

    pub(crate) fn auth(id: &Identity, pinned: Option<[u8; 32]>, ui: Arc<TestUi>) -> Auth {
        Auth {
            kind: crate::net::SessionKind::Ordinary,
            identity: id.clone(),
            name: "test-pc".into(),
            target: "test:1".into(),
            pinned,
            known: Default::default(),
            request_pairing: false,
            pairing: ui,
            inbound_pairing: Arc::new(|| true),
        }
    }

    #[test]
    fn host_proof_io_failures_still_allow_network_fallback() {
        use std::io::ErrorKind;
        struct Failed(ErrorKind);
        impl Read for Failed {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(self.0.into())
            }
        }
        let mut open = Opener::new(&[0; 32]);
        for kind in [ErrorKind::ConnectionReset, ErrorKind::TimedOut, ErrorKind::WouldBlock] {
            for prefix in [&[][..], &(2 + crate::crypto::TAG_LEN as u32).to_le_bytes()[..]] {
                let reader = prefix.chain(Failed(kind));
                let error = read_host_proof(reader, &mut open).err().unwrap();
                assert!(!error.is_final() && crate::find_again::worth_looking(&error));
                assert_eq!(error.nobody_there(), kind == ErrorKind::ConnectionReset);
                if kind != ErrorKind::ConnectionReset {
                    assert!(error.user_message("Studio").contains("answered, but"));
                }
            }
        }
        let expired = proof_error(proof::in_time(Instant::now()).unwrap_err());
        assert!(!expired.nobody_there() && !expired.is_final() && expired.slow_connection());
        assert!(matches!(read_host_proof(&[0; 4][..], &mut open), Err(ConnectError::Protocol(_))));
    }

    #[test]
    fn connection_log_omits_free_text_and_keys() {
        use crate::away::{viewer::NoCall, NoLine};
        let secret = "https://example.invalid/?token=sensitive\nforged";
        for e in [
            ConnectError::Resolve(secret.into()),
            ConnectError::Protocol(secret.into()),
            ConnectError::PairingFailed(secret.into()),
            ConnectError::Io(std::io::Error::other(secret)),
            ConnectError::Away { why: NoCall::Failed(secret.into()), silent: true },
            ConnectError::Away { why: NoCall::Line(NoLine::Network(secret.into())), silent: false },
            ConnectError::InboundPairingClosed { peer: secret.into() },
        ] {
            let line = e.log_reason();
            assert!(!line.contains("sensitive") && !line.contains('\n'), "{line}");
        }
        let changed = ConnectError::HostKeyChanged { pinned: [1; 32], presented: [2; 32] };
        assert_eq!(changed.log_reason(), "host key changed");
        let timeout = ConnectError::PairingFailed(format!("timed out waiting for {secret}"));
        assert_eq!(timeout.log_reason(), "pairing confirmation timed out");
        assert_eq!(ConnectError::Refused { status: 3, version: 2 }.log_reason(), "handshake: rate limited (status 3, version 2)");
        assert_eq!(ConnectError::Rejected(crate::protocol::AUTH_BUSY).log_reason(), "authentication: busy (AuthResult 5)");
    }

    #[test]
    fn unexpected_host_message_reports_only_the_type() {
        let key = crate::handshake::random32();
        let record = Sealer::new(&key).seal(&HostMsg::PairReveal { nonce: [77; 32] }.encode());
        let (_, tag) = read_host_record(&mut Opener::new(&key), &record[..], &mut vec![], PREAUTH_MAX_RECORD).unwrap();
        let e = unexpected_host_message("ServerHello", tag);
        assert_eq!(e.log_reason(), "expected ServerHello, got message type 0x09");
        assert_eq!(e.to_string(), e.log_reason());
    }

    /// Run the fake host on a loopback listener and connect the viewer to it.
    fn run(cfg: HostCfg, a: &Auth) -> (Result<Connection, ConnectError>, Outcome) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let h = thread::spawn(move || serve(l.accept().unwrap().0, &cfg));
        let r = Connection::connect(&addr.to_string(), a, &hello());
        let out = h.join().unwrap();
        (r, out)
    }

    /// Reverse connect, asking first: the host dials in and the viewer only checks its key.
    fn check_dialed(cfg: HostCfg, pinned: [u8; 32]) -> (Result<(), ConnectError>, Outcome) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let h = thread::spawn(move || serve(TcpStream::connect(addr).unwrap(), &cfg));
        let r = check_host_key(l.accept().unwrap().0, pinned, HANDSHAKE_TIMEOUT);
        (r, h.join().unwrap())
    }

    #[test]
    fn key_check_hangs_up_before_msg3() {
        let host = Identity::generate();
        for legacy in [true, false] {
            let (r, out) = check_dialed(HostCfg { legacy, ..HostCfg::new(host.clone()) }, host.public());
            assert!(r.is_ok(), "{r:?}");
            assert!(matches!(&out, Outcome::Closed(why) if why.starts_with("viewer left before msg3")), "nothing about this PC is sent: {out:?}");
            let other = Identity::generate();
            let (r, out) = check_dialed(HostCfg { legacy, ..HostCfg::new(other.clone()) }, host.public());
            assert!(matches!(r, Err(ConnectError::HostKeyChanged { presented, .. }) if presented == other.public()), "{r:?}");
            assert!(matches!(out, Outcome::Closed(_)));
        }
        let (r, _) = check_dialed(HostCfg { status: 3, ..HostCfg::new(host.clone()) }, host.public());
        assert!(matches!(r, Err(ConnectError::Refused { status: 3, .. })), "{r:?}");
    }

    #[test]
    fn probe_rejects_bad_hybrid_length_without_reading_or_retrying() {
        use crate::handshake::{host_preamble, read_fixed_frame, HFS_MSG1_LEN, HFS_MSG2_LEN, HFS_VERSION, ST_OK};
        for size in [HFS_MSG2_LEN - 1, HFS_MSG2_LEN + 1] {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let h = thread::spawn(move || {
                let mut s = TcpStream::connect(addr).unwrap();
                s.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
                let mut offer = [0; 58];
                s.read_exact(&mut offer).unwrap();
                assert_eq!(&offer[..24], &crate::handshake::client_preamble());
                for byte in host_preamble(HFS_VERSION, ST_OK) {
                    s.write_all(&[byte]).unwrap();
                }
                read_fixed_frame(&mut s, HFS_MSG1_LEN).unwrap();
                s.write_all(&(size as u16).to_le_bytes()).unwrap();
                assert_eq!(s.read(&mut [0]).unwrap(), 0, "no retry or identity after a malformed length");
            });
            let result = check_host_key(l.accept().unwrap().0, [0; 32], HANDSHAKE_TIMEOUT);
            assert!(matches!(result, Err(ConnectError::Protocol(_))), "{result:?}");
            h.join().unwrap();
        }
    }

    #[test]
    fn handshake_write_respects_expired_deadline_and_restores_timeout() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (mut other, _) = l.accept().unwrap();
        s.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
        let before = s.write_timeout().unwrap();
        let e = write_handshake(&s, &[1], Instant::now()).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        write_handshake(&s, &[2], Instant::now() + HANDSHAKE_TIMEOUT).unwrap();
        assert_eq!(s.write_timeout().unwrap(), before);
        let mut b = [0];
        other.read_exact(&mut b).unwrap();
        assert_eq!(b, [2]);
    }

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn records(buf: &Shared, key: &[u8; 32]) -> Vec<ClientMsg> {
        let mut o = crate::crypto::Opener::new(key);
        let data = buf.0.lock().unwrap().clone();
        let mut r = &data[..];
        let mut out = Vec::new();
        let mut b = Vec::new();
        while !r.is_empty() {
            out.push(ClientMsg::decode(&o.read_record(&mut r, &mut b).unwrap()).unwrap());
        }
        out
    }

    #[test]
    fn managed_session_send_filter_and_inbound_decline() {
        use crate::cloud::{perms, Direction, Permissions};
        let key = [9u8; 32];
        let buf = Shared::default();
        let s = Sender::with_writer(Box::new(buf.clone()), None, Sealer::new(&key));
        let p = Permissions { control: false, clipboard: Direction::ToViewer, files: Direction::ToViewer, audio: true, ..Default::default() };
        s.set_filter(perms::filter(p, perms::Flow::FromViewer));
        let e = s.send(&ClientMsg::Key { hid_usage: 4, down: true }).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(!s.is_closed(), "a refused message doesn't end the connection");
        s.send(&ClientMsg::Ping { client_time_us: 1 }).unwrap();
        // A host file offer the session refuses gets a decline, which the filter lets through.
        let offer = crate::protocol::HostMsg::File(crate::protocol::FileMsg::Offer { id: crate::protocol::FILE_HOST_ID_BIT | 3, total_bytes: 1, files: vec![] }).encode();
        let p2 = Permissions { control: true, clipboard: Direction::Off, files: Direction::ToHost, audio: false, ..Default::default() };
        assert!(!p2.allows(perms::Flow::FromHost, &offer));
        let s2 = Sender::with_writer(Box::new(buf.clone()), None, Sealer::new(&key));
        s2.set_filter(perms::filter(p2, perms::Flow::FromViewer));
        // (s2 has its own counter: read its records separately)
        buf.0.lock().unwrap().clear();
        refused_inbound(&offer, &s2);
        match &records(&buf, &key)[..] {
            [ClientMsg::File(crate::protocol::FileMsg::Answer { id, status: 1, .. })] => assert_eq!(*id, crate::protocol::FILE_HOST_ID_BIT | 3),
            other => panic!("{:?}", other.len()),
        }
    }

    #[test]
    fn a_session_says_how_it_ended() {
        use crate::testhost::serve_with;
        // `host` gets the connection once the session is up; `local` closes it from this side.
        let ended = |host: fn(TcpStream, Sealer), local: bool| {
            let (id, viewer) = (Identity::generate(), Identity::generate());
            let mut cfg = HostCfg::new(id.clone());
            cfg.paired = vec![viewer.public()];
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap().to_string();
            let h = thread::spawn(move || serve_with(l.accept().unwrap().0, &cfg, |s, seal, _| host(s, seal)));
            let mut c = Connection::connect(&addr, &auth(&viewer, Some(id.public()), TestUi::new(true)), &hello()).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            c.spawn_receiver(move |ev| {
                if let NetEvent::Closed(c) = ev {
                    let _ = tx.send(c);
                }
            });
            if local {
                c.sender.shutdown();
            }
            let end = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            h.join().unwrap();
            end
        };
        let wait = |mut s: TcpStream, _: Sealer| drop(std::io::copy(&mut s, &mut std::io::sink()));
        assert_eq!(ended(wait, true), Closed::Local);
        // (The host reads what the viewer sent first: closing with unread data is a reset.)
        assert_eq!(
            ended(
                |mut s, _| {
                    s.shutdown(std::net::Shutdown::Write).unwrap();
                    drop(std::io::copy(&mut s, &mut std::io::sink()));
                },
                false
            ),
            Closed::ByHost
        );
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        let up = Sender::with_writer(Box::new(std::io::sink()), None, Sealer::new(&crate::handshake::random32()));
        assert_eq!(Closed::from_read(&CryptoError::Io(reset), &up), Closed::Lost("connection reset".into()));
        let silent = Closed::from_read(&CryptoError::Io(std::io::ErrorKind::TimedOut.into()), &up);
        assert!(matches!(&silent, Closed::Lost(why) if why.starts_with("no data from the host for")), "{silent}");
        // A record that isn't the host's: an error, not the network.
        let garbage = ended(
            |mut s, _| {
                let _ = s.write_all(&Sealer::new(&crate::handshake::random32()).seal(&[1, 2, 3]));
                let _ = std::io::copy(&mut s, &mut std::io::sink());
            },
            false,
        );
        assert!(matches!(garbage, Closed::Error(_)), "{garbage}");
    }

    #[test]
    fn paired_viewer_connects_without_prompt() {
        let (host, viewer) = (Identity::generate(), Identity::generate());
        for legacy in [true, false] {
            let cfg = HostCfg { legacy, paired: vec![viewer.public()], ..HostCfg::new(host.clone()) };
            let ui = TestUi::new(true);
            let (r, out) = run(cfg, &auth(&viewer, Some(host.public()), ui.clone()));
            let c = r.unwrap();
            assert_eq!((c.host_name.as_str(), c.host_key, c.paired), ("fake", host.public(), false));
            assert_eq!(out, Outcome::Streaming { viewer_key: viewer.public(), name: "test-pc".into(), paired_now: false });
            assert!(ui.shown.lock().unwrap().is_empty(), "no pairing prompt for a pinned host");
        }
    }

    #[test]
    fn unknown_viewer_is_rejected() {
        let (host, viewer) = (Identity::generate(), Identity::generate());
        let (r, out) = run(HostCfg::new(host.clone()), &auth(&viewer, Some(host.public()), TestUi::new(true)));
        let e = r.err().unwrap();
        assert!(e.is_unknown_viewer(), "{e:?}");
        assert!(e.user_message("mac").contains("Pair New Viewer"));
        assert_eq!(out, Outcome::Rejected(crate::protocol::AUTH_UNKNOWN_VIEWER));
    }

    #[test]
    fn connection_advice_matches_the_failure() {
        use std::io::ErrorKind;
        let name = ConnectError::Resolve("studio.local".into()).user_message("Studio");
        assert!(name.contains("studio.local") && name.contains("IP address") && !name.contains("firewall"));
        for (kind, advice) in [
            (ErrorKind::ConnectionRefused, "Allow this computer to be controlled"),
            (ErrorKind::TimedOut, "awake"),
            (ErrorKind::NetworkUnreachable, "VPN"),
            (ErrorKind::PermissionDenied, "administrator"),
            (ErrorKind::ConnectionReset, "running there"),
            (ErrorKind::Other, "address and network"),
        ] {
            let error = ConnectError::Io(std::io::Error::new(kind, "technical detail"));
            let text = error.user_message("Studio");
            assert!(text.contains(advice) && !text.contains("technical detail"), "{text}");
            assert_eq!(error.to_string(), "technical detail");
        }
        for error in [
            ConnectError::PairingFailed("technical detail".into()),
            ConnectError::Away { why: crate::away::viewer::NoCall::Failed("technical detail".into()), silent: true },
            ConnectError::Protocol("technical detail".into()),
        ] {
            assert!(!error.user_message("Studio").contains("technical detail"));
        }
        let unexpected = unexpected_host_message("ServerHello", 0x09);
        assert!(unexpected.user_message("Studio").contains("Unexpected response"));
        assert!(unexpected.log_reason().contains("0x09"));
        let paused = ConnectError::Refused { status: crate::handshake::ST_PAUSED, version: 2 }.user_message("Studio");
        assert!(paused.contains("Resume") && paused.contains("administrator"));
        assert!(ConnectError::Rejected(crate::protocol::AUTH_DECLINED).user_message("Studio").contains("Check with"));
        assert!(ConnectError::Rejected(crate::protocol::AUTH_TIMEOUT).user_message("Studio").contains("new code"));
    }

    /// Before the first pairing nothing says whether the other computer is a Mac, a PC or a Linux
    /// computer, so the advice has to fit all three.
    #[test]
    fn advice_fits_any_other_computer() {
        use crate::protocol::{AUTH_BUSY, AUTH_DECLINED, AUTH_PAIRING_CLOSED, AUTH_TIMEOUT, AUTH_UNKNOWN_VIEWER};
        for e in [ConnectError::Rejected(AUTH_UNKNOWN_VIEWER), ConnectError::Rejected(AUTH_PAIRING_CLOSED), ConnectError::HostPairingClosed] {
            let m = e.user_message("studio");
            for way in ["Pair New Viewer… (Mac)", "Pair a computer (Windows)", "“glide host pair” (Linux)"] {
                assert!(m.contains(way), "{m}");
            }
        }
        for e in [
            ConnectError::HostIsV1,
            ConnectError::HostKeyChanged { pinned: [1; 32], presented: [2; 32] },
            ConnectError::Rejected(AUTH_PAIRING_CLOSED),
            ConnectError::Rejected(AUTH_DECLINED),
            ConnectError::Rejected(AUTH_TIMEOUT),
            ConnectError::Rejected(AUTH_BUSY),
        ] {
            let m = e.user_message("studio");
            assert!(!m.contains("the Mac"), "{m}");
        }
    }

    #[test]
    fn pairing_flow_both_confirm() {
        let (host, viewer) = (Identity::generate(), Identity::generate());
        let mut cfg = HostCfg::new(host.clone());
        cfg.pairing_open = true;
        cfg.confirm_delay = Duration::from_millis(100);
        let ui = TestUi::new(true);
        let (r, out) = run(cfg, &auth(&viewer, None, ui.clone()));
        let c = r.unwrap();
        assert!(c.paired && c.host_key == host.public());
        assert_eq!(out, Outcome::Streaming { viewer_key: viewer.public(), name: "test-pc".into(), paired_now: true });
        let shown = ui.shown.lock().unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].code.len(), 7);
        assert_eq!(shown[0].host_fingerprint, host.fingerprint());
        assert_eq!(shown[0].viewer_fingerprint, viewer.fingerprint());
        // dialed: the prompt names the target that was dialed
        assert_eq!((shown[0].peer.as_str(), shown[0].inbound), ("test:1", false));
    }

    #[test]
    fn prompt_names_the_actual_peer() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        // Both mode stores the pin under the configured Mac address; a connection that came in
        // from somewhere else must be shown with its own address, not that one.
        assert_eq!(peer_label("192.168.50.4:7420", Some(ip("192.168.50.66"))), "192.168.50.66");
        assert_eq!(peer_label("listen:7420", Some(ip("::ffff:192.168.50.66"))), "192.168.50.66");
        assert_eq!(peer_label("listen:7420", Some(ip("fd00::66"))), "fd00::66");
        assert_eq!(peer_label("mac.local:7420", None), "mac.local:7420");
        let mut p = PairPrompt {
            code: "123 456".into(),
            host_fingerprint: "aaaa".into(),
            viewer_fingerprint: "bbbb".into(),
            target: "192.168.50.4:7420".into(),
            peer: "192.168.50.66".into(),
            inbound: true,
        };
        let h = pair_headline(&p);
        assert!(h.contains("192.168.50.66") && !h.contains("192.168.50.4"), "{h}");
        assert!(h.contains(&format!("connected to {HERE}")) && h.contains("only if you started pairing there") && h.ends_with(PAIR_CODE), "{h}");
        p.inbound = false;
        p.peer = "192.168.50.4:7420".into();
        assert!(pair_headline(&p).starts_with(&format!("Pair {HERE} with the computer at 192.168.50.4:7420?")));
    }

    #[test]
    fn pairing_gate_rules() {
        let ip: std::net::IpAddr = "192.168.50.66".parse().unwrap();
        let open = || true;
        let closed = || false;
        let gate = |want, pinned, host_open, inbound, allowed: &dyn Fn() -> bool| pairing_gate(want, pinned, host_open, inbound, allowed);
        // no pairing wanted: nothing to check
        assert!(gate(false, true, false, Some(ip), &closed).is_ok());
        // dialed, Mac window open/closed
        assert!(gate(true, false, true, None, &closed).is_ok(), "the PC's inbound window doesn't apply to dialing");
        assert!(matches!(gate(true, false, false, None, &open), Err(ConnectError::HostPairingClosed)));
        // inbound, nothing pinned: needs this PC's window
        assert!(gate(true, false, true, Some(ip), &open).is_ok());
        match gate(true, false, true, Some(ip), &closed) {
            Err(e @ ConnectError::InboundPairingClosed { .. }) => {
                assert!(e.user_message("x").contains("192.168.50.66") && e.user_message("x").contains("Allow the Mac to pair"), "{}", e.user_message("x"));
            }
            other => panic!("{other:?}"),
        }
        // the PC's window is checked first (that's what the user can act on here)
        assert!(matches!(gate(true, false, false, Some(ip), &closed), Err(ConnectError::InboundPairingClosed { .. })));
        // re-pairing a pinned key (the Mac forgot us) doesn't need the PC's window
        assert!(gate(true, true, true, Some(ip), &closed).is_ok());
        assert!(matches!(gate(true, true, false, Some(ip), &closed), Err(ConnectError::HostPairingClosed)));
    }

    #[test]
    fn inbound_pairing_needs_the_pcs_window() {
        // An unpaired listening viewer: a Mac (or anyone) dials in to pair while this PC's inbound
        // pairing window is closed. No prompt; the host never gets msg3.
        let host = Identity::generate();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let mut cfg = HostCfg::new(host.clone());
        cfg.pairing_open = true;
        let h = thread::spawn(move || serve(TcpStream::connect(addr).unwrap(), &cfg));
        let (s, peer) = l.accept().unwrap();
        let ui = TestUi::new(true);
        let mut a = auth(&Identity::generate(), None, ui.clone());
        a.inbound_pairing = Arc::new(|| false);
        let r = Connection::from_stream_timeout(s, &a, &hello(), HANDSHAKE_TIMEOUT, &|| {}, Some(peer.ip()));
        assert!(matches!(r, Err(ConnectError::InboundPairingClosed { ref peer }) if peer == "127.0.0.1"), "{:?}", r.err());
        assert!(matches!(h.join().unwrap(), Outcome::Closed(ref s) if s.contains("before msg3")));
        assert!(ui.shown.lock().unwrap().is_empty());
    }

    #[test]
    fn repair_with_same_pinned_key() {
        // The Mac forgot this viewer: request_pairing re-pairs, but only with the pinned key.
        let (host, viewer) = (Identity::generate(), Identity::generate());
        let mut cfg = HostCfg::new(host.clone());
        cfg.pairing_open = true;
        let mut a = auth(&viewer, Some(host.public()), TestUi::new(true));
        a.request_pairing = true;
        let (r, out) = run(cfg.clone(), &a);
        assert!(r.unwrap().paired);
        assert!(matches!(out, Outcome::Streaming { paired_now: true, .. }));
        a.pinned = Some([7; 32]);
        let (r, out) = run(cfg, &a);
        assert!(matches!(r, Err(ConnectError::HostKeyChanged { .. })));
        assert!(matches!(out, Outcome::Closed(ref s) if s.contains("before msg3")), "{out:?}");
    }

    #[test]
    fn pairing_rejections() {
        let (host, viewer) = (Identity::generate(), Identity::generate());
        // window closed: msg2 says so, so the viewer doesn't send a pair request (nor msg3)
        let ui = TestUi::new(true);
        let (r, out) = run(HostCfg::new(host.clone()), &auth(&viewer, None, ui.clone()));
        let e = r.err().unwrap();
        assert!(matches!(e, ConnectError::HostPairingClosed), "{e:?}");
        assert!(e.user_message("mac").contains("isn't accepting pairing") && e.user_message("mac").contains("Pair New Viewer"));
        assert!(matches!(out, Outcome::Closed(ref s) if s.contains("before msg3")), "{out:?}");
        assert!(ui.shown.lock().unwrap().is_empty());
        // same when re-pairing with the pinned key (the Mac forgot this viewer)
        let mut a = auth(&viewer, Some(host.public()), TestUi::new(true));
        a.request_pairing = true;
        let (r, _) = run(HostCfg::new(host.clone()), &a);
        assert!(matches!(r, Err(ConnectError::HostPairingClosed)), "{:?}", r.err());
        // the Mac says no
        let mut cfg = HostCfg::new(host.clone());
        cfg.pairing_open = true;
        cfg.confirm = false;
        let (r, _) = run(cfg.clone(), &auth(&viewer, None, TestUi::new(true)));
        assert!(matches!(r, Err(ConnectError::Rejected(crate::protocol::AUTH_DECLINED))), "{:?}", r.err());
        // the PC says no
        cfg.confirm = true;
        let (r, out) = run(cfg.clone(), &auth(&viewer, None, TestUi::new(false)));
        assert!(matches!(r, Err(ConnectError::PairingCancelled)));
        assert_eq!(out, Outcome::ViewerDeclined);
        // The host cannot approve on the viewer's behalf. Neither a premature OK nor
        // a malformed result should trigger a second prompt via a fallback address.
        for code in [crate::protocol::AUTH_OK, 0xff] {
            cfg.abort_after_reveal = Some(code);
            let ui = Arc::new(TestUi { delay: Duration::from_secs(20), ..Arc::try_unwrap(TestUi::new(true)).ok().unwrap() });
            let (r, _) = run(cfg.clone(), &auth(&viewer, None, ui.clone()));
            let error = r.err().expect("no local confirmation");
            assert!(matches!(error, ConnectError::PairingFailed(_)) && error.is_final(), "{error:?}");
            assert_eq!(ui.shown.lock().unwrap().len(), 1);
            assert!(ui.dismissed.load(Ordering::SeqCst));
        }
        // the Mac gives up while the PC's prompt is open: the prompt is dismissed
        cfg.abort_after_reveal = Some(crate::protocol::AUTH_TIMEOUT);
        let ui = Arc::new(TestUi { delay: Duration::from_secs(20), ..Arc::try_unwrap(TestUi::new(true)).ok().unwrap() });
        let t0 = std::time::Instant::now();
        let (r, _) = run(cfg, &auth(&viewer, None, ui.clone()));
        assert!(matches!(r, Err(ConnectError::Rejected(crate::protocol::AUTH_TIMEOUT))), "{:?}", r.err());
        assert!(ui.dismiss_calls.load(Ordering::SeqCst) >= 1);
        assert!(t0.elapsed() < Duration::from_secs(5), "prompt closed when the host gave up");
    }

    /// Security review: an unpaired / unauthenticated peer must not be able to hold the
    /// connection for the pairing timeout. Until PairReveal arrives (small, with a valid
    /// commitment) the short wall-clock pre-auth deadline applies and no prompt is shown.
    #[test]
    fn preauth_deadline_holds_until_a_valid_pair_reveal() {
        let (host, viewer) = (Identity::generate(), Identity::generate());
        let connect_with = |cfg: HostCfg, ui: Arc<TestUi>, deadline: Duration| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let h = thread::spawn(move || serve(l.accept().unwrap().0, &cfg));
            let paired_phase = Arc::new(AtomicBool::new(false));
            let pp = paired_phase.clone();
            let t0 = std::time::Instant::now();
            let s = TcpStream::connect(addr).unwrap();
            let r = Connection::from_stream_timeout(s, &auth(&viewer, None, ui), &hello(), deadline, &move || pp.store(true, Ordering::SeqCst), None);
            let took = t0.elapsed();
            let _ = h.join();
            (r, took, paired_phase.load(Ordering::SeqCst))
        };
        let mut cfg = HostCfg::new(host.clone());
        cfg.pairing_open = true;
        // 1. silent after msg3: cut off by the 300 ms pre-auth deadline, not PAIRING_TIMEOUT
        let mut c = cfg.clone();
        c.stall_after_msg3 = Some(PAIRING_TIMEOUT);
        let ui = TestUi::new(true);
        let (r, took, lifted) = connect_with(c, ui.clone(), Duration::from_millis(300));
        assert!(matches!(r, Err(ConnectError::Io(ref e)) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock), "{:?}", r.err());
        assert!(!r.as_ref().err().unwrap().nobody_there());
        assert!(took < HANDSHAKE_TIMEOUT, "pre-auth deadline enforced ({took:?})");
        assert!(!lifted && ui.shown.lock().unwrap().is_empty(), "no pairing phase, no prompt");
        // 2. oversized first record: rejected by size before it is read
        let mut c = cfg.clone();
        c.oversize_reveal = true;
        let ui = TestUi::new(true);
        let (r, _, lifted) = connect_with(c, ui.clone(), HANDSHAKE_TIMEOUT);
        assert!(matches!(r, Err(ConnectError::Crypto(CryptoError::BadRecordLength(n))) if n > PAIR_REVEAL_MAX_RECORD), "{:?}", r.err());
        assert!(!lifted && ui.shown.lock().unwrap().is_empty());
        // 3. a reveal that doesn't open the commitment: no prompt
        let mut c = cfg.clone();
        c.wrong_reveal = true;
        let ui = TestUi::new(true);
        let (r, _, lifted) = connect_with(c, ui.clone(), HANDSHAKE_TIMEOUT);
        assert!(matches!(r, Err(ConnectError::PairingFailed(ref s)) if s.contains("commitment")), "{:?}", r.err());
        assert!(!lifted && ui.shown.lock().unwrap().is_empty());
        // 4. a valid reveal lifts the pre-auth deadline: a user slower than it still pairs. Everything before the
        // prompt has to fit into the deadline, also on a busy computer.
        let deadline = Duration::from_secs(4);
        let ui = Arc::new(TestUi { delay: deadline + Duration::from_millis(400), ..Arc::try_unwrap(TestUi::new(true)).ok().unwrap() });
        let (r, took, lifted) = connect_with(cfg, ui, deadline);
        assert!(r.unwrap().paired && lifted && took > deadline);
    }

    #[test]
    fn host_key_change_and_old_or_refusing_hosts() {
        let (host, viewer) = (Identity::generate(), Identity::generate());
        let (r, out) = run(HostCfg::new(host.clone()), &auth(&viewer, Some(Identity::generate().public()), TestUi::new(true)));
        let e = r.err().unwrap();
        assert!(matches!(e, ConnectError::HostKeyChanged { presented, .. } if presented == host.public()));
        assert!(e.user_message("mac").contains("HOST KEY CHANGED"));
        assert!(e.user_message("mac").contains(&format!("If you reset or reinstalled Glide, {FORGET}")), "{}", e.user_message("mac"));
        assert!(matches!(out, Outcome::Closed(_)));
        // v1 host: reads 54 bytes and hangs up
        let mut cfg = HostCfg::new(host.clone());
        cfg.v1 = true;
        let (r, _) = run(cfg, &auth(&viewer, None, TestUi::new(true)));
        let e = r.err().unwrap();
        assert!(matches!(e, ConnectError::ClosedBeforeHandshake), "{e:?}");
        assert!(e.user_message("mac").contains("before the handshake"));
        assert!(e.user_message("mac").contains("Check that Glide accepts LAN connections"), "{}", e.user_message("mac"));
        // 0.8 has one app on the Mac: no "Glide Host" in what the user reads.
        assert!(!ConnectError::HostIsV1.user_message("mac").contains("Glide Host"));
        assert!(ConnectError::HostIsV1.user_message("mac").ends_with("Update Glide there"));
        // Unsupported version reports the highest supported handshake revision.
        for legacy in [false, true] {
            let mut cfg = HostCfg::new(host.clone());
            cfg.status = crate::handshake::ST_UNSUPPORTED_VERSION;
            cfg.legacy = legacy;
            let (r, _) = run(cfg, &auth(&viewer, None, TestUi::new(true)));
            let e = r.err().unwrap();
            let highest = if legacy { 2 } else { 3 };
            assert!(matches!(e, ConnectError::Refused { status: 1, version } if version == highest));
            assert!(e.user_message("mac").contains(&format!("host reported v{highest}")));
        }
        // rate limited / paused
        for st in [crate::handshake::ST_RATE_LIMITED, crate::handshake::ST_PAUSED] {
            let mut cfg = HostCfg::new(host.clone());
            cfg.status = st;
            let (r, _) = run(cfg, &auth(&viewer, None, TestUi::new(true)));
            assert!(matches!(r, Err(ConnectError::Refused { status, .. }) if status == st));
        }
    }

    #[test]
    fn addr_parsing() {
        assert_eq!(parse_addr("192.168.50.4"), "192.168.50.4:7420");
        assert_eq!(parse_addr("192.168.50.4:7421"), "192.168.50.4:7421");
        assert_eq!(parse_addr("mac.local"), "mac.local:7420");
        assert_eq!(parse_addr("[::1]:9"), "[::1]:9");
        assert_eq!(parse_addr("::1"), "[::1]:7420");
        for (addr, typed) in [("mac.local", false), ("::1", false), ("[::1]", false), ("10.0.0.5:7420", true), ("[::1]:9", true)] {
            assert_eq!(has_port(addr), typed, "{addr}");
        }
    }

    /// An address without a port: all systems' ports at once, and the first in their order counts.
    #[test]
    fn an_address_without_a_port_is_looked_for_on_every_systems_port() {
        let here = |p| std::net::SocketAddr::from(([127, 0, 0, 1], p));
        let listen = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = |l: &std::net::TcpListener| l.local_addr().unwrap().port();
        let closed = || port(&listen());
        // Windows tries a refused port for two seconds before it says so.
        let find = |ports: &[u16]| connect_ports(&[here(0)], ports, Duration::from_secs(10)).map(|s| s.peer_addr().unwrap().port());
        let (a, b) = (listen(), listen());
        for i in 0..3 {
            let mut ports = [closed(), closed(), closed()];
            ports[i] = port(&a);
            assert_eq!(find(&ports).unwrap(), port(&a), "the only one that answers, {i}");
        }
        for _ in 0..if cfg!(windows) { 5 } else { 20 } {
            assert_eq!(find(&[closed(), port(&a), port(&b)]).unwrap(), port(&a));
            assert_eq!(find(&[port(&b), closed(), port(&a)]).unwrap(), port(&b));
        }
        let refused = find(&[closed(), closed(), closed()]);
        assert!(matches!(&refused, Err(ConnectError::Io(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused), "{refused:?}");
        assert_eq!(HOST_PORTS.len(), 3);
        assert_eq!(HOST_PORTS[2], crate::protocol::DEFAULT_PORT, "a viewer can listen there too: it comes last");
        assert!(HOST_PORTS.contains(&crate::host::DEFAULT_PORT));
    }

    /// In-memory "link": records which kind of record was written and how many bulk bytes had
    /// been written before it; sleeps per byte to model a slow network.
    /// Logs one entry per complete record (the Sender writes a record in several pieces):
    /// (is bulk, bulk bytes written before it). Records over 4 KiB count as bulk.
    struct SlowLink {
        log: Arc<Mutex<Vec<(bool, usize)>>>,
        bulk_written: Arc<AtomicUsize>,
        ns_per_byte: u64,
        /// Bytes of the current record still to come, and its total length.
        left: usize,
        len: usize,
    }

    impl SlowLink {
        fn new(log: Arc<Mutex<Vec<(bool, usize)>>>, bulk_written: Arc<AtomicUsize>, ns_per_byte: u64) -> SlowLink {
            SlowLink { log, bulk_written, ns_per_byte, left: 0, len: 0 }
        }
    }

    impl Write for SlowLink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.left == 0 {
                // A record starts: u32 LE ciphertext length, then the ciphertext.
                assert!(b.len() >= 4, "a record's length prefix was split");
                self.len = 4 + u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
                self.left = self.len;
            }
            assert!(b.len() <= self.left, "a write spans two records");
            std::thread::sleep(Duration::from_nanos(self.ns_per_byte * b.len() as u64));
            self.left -= b.len();
            if self.left == 0 {
                let bulk = self.len > 4096;
                self.log.lock().unwrap().push((bulk, self.bulk_written.load(Ordering::SeqCst)));
                if bulk {
                    self.bulk_written.fetch_add(self.len, Ordering::SeqCst);
                }
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Chunk scheduler fairness: while a file streams as fast as the link allows, every input
    /// event goes out with at most one chunk (256 KiB + record overhead) written after it was
    /// queued, and the file still completes.
    #[test]
    fn input_never_waits_behind_more_than_one_chunk() {
        use crate::protocol::{FileMsg, FILE_CHUNK_MAX};
        let log = Arc::new(Mutex::new(Vec::new()));
        let bulk_written = Arc::new(AtomicUsize::new(0));
        // ~250 MB/s: a 256 KiB chunk takes ~1 ms.
        let link = SlowLink::new(log.clone(), bulk_written.clone(), 4);
        let s = Sender::with_writer(Box::new(link), None, Sealer::new(&[7u8; 32]));
        const CHUNKS: usize = 40;
        let bulk = {
            let s = s.clone();
            thread::spawn(move || {
                for i in 0..CHUNKS {
                    let m = ClientMsg::File(FileMsg::Chunk { id: 1, index: 0, offset: (i * FILE_CHUNK_MAX) as u64, data: vec![0xAB; FILE_CHUNK_MAX] });
                    s.send_bulk(&m).unwrap();
                }
            })
        };
        let mut worst = 0usize;
        let mut sent = 0;
        while !bulk.is_finished() || sent < 10 {
            thread::sleep(Duration::from_micros(700));
            let before = bulk_written.load(Ordering::SeqCst);
            s.send(&ClientMsg::Key { hid_usage: 0x04, down: sent % 2 == 0 }).unwrap();
            // The key record is in the log once send() returns: find how much bulk preceded it.
            let at = log.lock().unwrap().iter().rev().find(|e| !e.0).unwrap().1;
            worst = worst.max(at - before);
            sent += 1;
            assert!(sent < 100_000);
        }
        bulk.join().unwrap();
        let rec = FILE_CHUNK_MAX + 17 + 16 + 4; // payload + header + tag + length
        assert!(worst <= rec, "an input event waited behind {worst} bulk bytes (max one chunk = {rec})");
        assert_eq!(bulk_written.load(Ordering::SeqCst), CHUNKS * rec);
        // Interleaving actually happened (inputs were not all deferred to the end).
        let l = log.lock().unwrap();
        let first_bulk_after_input = l.iter().position(|e| !e.0).map(|i| l[i..].iter().any(|e| e.0));
        assert_eq!(first_bulk_after_input, Some(true));
    }

    #[test]
    fn a_bulk_message_can_be_taken_back_while_it_waits() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let s = Sender::with_writer(Box::new(SlowLink::new(log.clone(), Arc::default(), 0)), None, Sealer::new(&crate::handshake::random32()));
        assert!(s.send_bulk_plaintext_if(&[1], || true).unwrap());
        assert!(!s.send_bulk_plaintext_if(&[1], || false).unwrap());
        s.urgent.fetch_add(1, Ordering::SeqCst);
        let wanted = Arc::new(AtomicBool::new(true));
        let waiting = {
            let (s, wanted) = (s.clone(), wanted.clone());
            thread::spawn(move || s.send_bulk_plaintext_if(&[1; 8192], || wanted.load(Ordering::SeqCst)).unwrap())
        };
        thread::sleep(Duration::from_millis(20));
        wanted.store(false, Ordering::SeqCst);
        assert!(!waiting.join().unwrap());
        s.urgent.fetch_sub(1, Ordering::SeqCst);
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn bulk_yields_to_pending_urgent_sends() {
        // With an urgent sender registered, a bulk send must not start.
        let log = Arc::new(Mutex::new(Vec::new()));
        let link = SlowLink::new(log.clone(), Arc::new(AtomicUsize::new(0)), 0);
        let s = Sender::with_writer(Box::new(link), None, Sealer::new(&[1u8; 32]));
        s.urgent.fetch_add(1, Ordering::SeqCst);
        let b = {
            let s = s.clone();
            thread::spawn(move || s.send_bulk(&ClientMsg::File(crate::protocol::FileMsg::Chunk { id: 1, index: 0, offset: 0, data: vec![0; 8192] })))
        };
        thread::sleep(Duration::from_millis(30));
        assert!(log.lock().unwrap().is_empty(), "bulk wrote while an urgent send was pending");
        s.urgent.fetch_sub(1, Ordering::SeqCst);
        b.join().unwrap().unwrap();
        assert_eq!(log.lock().unwrap().len(), 1);
        s.shutdown();
        assert!(s.send(&ClientMsg::ReleaseAll).is_err());
    }

    /// A writer stuck like a full socket buffer on a dead link, until `release` is set.
    struct StuckLink {
        entered: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    impl Write for StuckLink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.entered.store(true, Ordering::SeqCst);
            while !self.release.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(1));
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Finding: the UI thread's shutdown() waited for the writer lock held by a write blocked on a
    /// stalled link, freezing the UI and the keyboard hook. shutdown() must return at once, and
    /// every later send must fail fast instead of queueing behind the stuck write.
    #[test]
    fn shutdown_never_waits_for_a_blocked_writer() {
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let link = StuckLink { entered: entered.clone(), release: release.clone() };
        let s = Sender::with_writer(Box::new(link), None, Sealer::new(&[3u8; 32]));
        let w = {
            let s = s.clone();
            thread::spawn(move || s.send(&ClientMsg::Key { hid_usage: 4, down: true }))
        };
        let t0 = Instant::now();
        while !entered.load(Ordering::SeqCst) {
            assert!(t0.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(30));
        assert!(s.write_stalled(Duration::from_millis(20)));
        assert!(!s.write_stalled(Duration::from_secs(60)));
        assert!(!s.is_closed());

        // Run it on another thread, so a regression fails the test instead of hanging it.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        {
            let s = s.clone();
            thread::spawn(move || {
                s.shutdown();
                let _ = done_tx.send(s.send_bulk(&ClientMsg::ReleaseAll).is_err());
            });
        }
        let r = done_rx.recv_timeout(Duration::from_millis(500));
        release.store(true, Ordering::SeqCst);
        assert_eq!(r, Ok(true), "shutdown/send waited behind a stuck write (or the send succeeded)");
        assert!(s.is_closed());

        // The stuck write itself completes (it was already under way); nothing after it is sent.
        w.join().unwrap().unwrap();
        assert!(!s.write_stalled(Duration::ZERO));
        assert!(s.send(&ClientMsg::ReleaseAll).is_err());
    }

    /// A peer that stops reading (silently dropped link): the blocked write fails after the write
    /// timeout and closes the connection, instead of blocking forever.
    #[test]
    fn stalled_write_times_out_and_closes() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (peer, _) = l.accept().unwrap(); // never reads
        let s = Sender::new(client, Sealer::new(&[5u8; 32]), Duration::from_millis(200)).unwrap();
        let chunk = vec![0x50u8; 64 << 10];
        let t0 = Instant::now();
        let mut sent = 0usize;
        let err = loop {
            match s.send_plaintext(&chunk) {
                Ok(()) => sent += 1,
                Err(e) => break e,
            }
            assert!(sent < 4096, "256 MiB went into a socket nobody reads");
            assert!(t0.elapsed() < Duration::from_secs(20));
        };
        assert!(s.is_closed(), "failed write must close the connection ({err})");
        assert!(matches!(s.closed(), Closed::Lost(r) if r.contains("timed out")), "{:?} ({err})", s.closed());
        assert!(s.send(&ClientMsg::ReleaseAll).is_err());
        drop(peer);
    }

    #[test]
    fn clock_sync_prefers_lowest_rtt() {
        let mut c = ClockSync::default();
        // client sent at 1000, host stamped 501000 (offset ~ +500000), reply at 3000 (rtt 2000)
        c.on_pong(1000, 502000, 3000);
        assert_eq!(c.offset_us, Some(500000));
        // a slower sample must not override the better estimate
        c.on_pong(10_000, 600_000, 30_000);
        assert_eq!(c.offset_us, Some(500000));
        assert_eq!(c.host_to_client_us(600_000), Some(100_000));
        assert_eq!(c.rtts_ms.len(), 2);
        assert_eq!(c.client_to_host_us(100_000), Some(600_000));
    }

    /// Simulated host clock: offset 7 s, drifting +40 ppm, random asymmetric queueing on both
    /// legs. The windowed min-RTT fit must track it to well under 100 µs; the old all-time-best
    /// estimator would be off by 40 ppm × elapsed (2.4 ms after a minute).
    #[test]
    fn clock_sync_tracks_drift_with_sliding_window() {
        for seed in [0x1234_5678u64, 0xDEAD_BEEF, 0x0BAD_F00D, 42] {
            drift_case(seed, 40.0);
            drift_case(seed, -25.0);
        }
    }

    fn drift_case(seed: u64, ppm: f64) {
        let mut c = ClockSync::default();
        let mut rng = seed;
        let mut rand = move |n: u64| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng % n
        };
        let host = |t: u64| -> u64 { (7_000_000.0 + t as f64 * (1.0 + ppm * 1e-6)) as u64 };
        let mut t = 1_000_000u64;
        let mut worst_late = 0i64;
        for i in 0..240 {
            // 2 Hz pings for 2 minutes; base one-way 300 µs, plus 0..2 ms queueing per leg
            // (only occasionally small on both legs).
            let up = 300 + if i % 7 == 0 { rand(40) } else { rand(2000) };
            let down = 300 + if i % 7 == 0 { rand(40) } else { rand(2000) };
            let ht = host(t + up);
            c.on_pong(t, ht, t + up + down);
            if t > 40_000_000 {
                let est = c.host_to_client_us(host(t)).unwrap();
                worst_late = worst_late.max((est - t as i64).abs());
            }
            t += 500_000;
        }
        assert!(worst_late < 100, "seed {seed:#x} {ppm} ppm: offset error {worst_late} µs");
        assert!((c.drift_ppm() - ppm).abs() < 5.0, "seed {seed:#x}: drift {} ppm vs {ppm}", c.drift_ppm());
        assert!(c.window_samples() <= 61);
        assert!(c.min_rtt_us().unwrap() < 700);
    }

    #[test]
    fn clock_sync_ignores_bogus_samples() {
        let mut c = ClockSync::default();
        c.on_pong(5000, 1, 4000); // reply "before" the ping: ignored
        assert_eq!(c.offset_us, None);
        assert_eq!(c.host_to_client_us(1), None);
    }

    #[test]
    fn dial_candidates_falls_back_from_a_substitute_and_remembers_it() {
        use std::net::TcpListener;
        let accept_all = |l: TcpListener| {
            thread::spawn(move || {
                for c in l.incoming() {
                    drop(c);
                }
            })
        };
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_addr = target.local_addr().unwrap().to_string();
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
        let sub = TcpListener::bind("127.0.0.1:0").unwrap();
        let sub_addr = sub.local_addr().unwrap().to_string();
        let _a = accept_all(target);
        let _b = accept_all(sub);
        let peer = |s: TcpStream| Ok::<_, ConnectError>(s.peer_addr().unwrap().to_string());

        // Unreachable substitute: the target answers; nothing remembered.
        let mut skip = false;
        assert_eq!(dial_candidates(&[closed, target_addr.clone()], Duration::from_secs(2), &mut skip, peer).unwrap(), target_addr);
        assert!(!skip);

        // The substitute connects but fails before authenticating (e.g. a different key): the
        // target is used, its result counts, and the substitute is skipped from now on.
        let mut tried = Vec::new();
        let r = dial_candidates(&[sub_addr.clone(), target_addr.clone()], Duration::from_secs(2), &mut skip, |s: TcpStream| {
            let p = s.peer_addr().unwrap().to_string();
            tried.push(p.clone());
            if p == sub_addr { Err(ConnectError::HostKeyChanged { pinned: [1; 32], presented: [2; 32] }) } else { Ok(p) }
        });
        assert_eq!(r.unwrap(), target_addr);
        assert_eq!(tried, [sub_addr.clone(), target_addr.clone()]);
        assert!(skip);
        let mut tried = Vec::new();
        let _ = dial_candidates(&[sub_addr.clone(), target_addr.clone()], Duration::from_secs(2), &mut skip, |s: TcpStream| {
            tried.push(s.peer_addr().unwrap().to_string());
            Ok::<_, ConnectError>(())
        });
        assert_eq!(tried, std::slice::from_ref(&target_addr));

        // The host answered through the substitute (declined / AuthResult / pairing cancelled or
        // broke off at the prompt): that verdict is final. The fallback address (the same Mac) is
        // not dialed (no second prompt, no second failed attempt), and the substitute is kept.
        for verdict in [
            ConnectError::Rejected(crate::protocol::AUTH_DECLINED),
            ConnectError::Rejected(crate::protocol::AUTH_UNKNOWN_VIEWER),
            ConnectError::PairingCancelled,
            ConnectError::PairingFailed("timed out waiting for the other computer to confirm".into()),
        ] {
            let mut skip = false;
            let mut tried = Vec::new();
            let mut verdict = Some(verdict);
            let r = dial_candidates(&[sub_addr.clone(), target_addr.clone()], Duration::from_secs(2), &mut skip, |s: TcpStream| {
                tried.push(s.peer_addr().unwrap().to_string());
                Err::<(), _>(verdict.take().unwrap())
            });
            assert!(r.as_ref().is_err_and(ConnectError::is_final), "{r:?}");
            assert_eq!(tried, std::slice::from_ref(&sub_addr));
            assert!(!skip);
        }
        // Pre-verdict failures (transport, handshake, preamble refusals) still fall through.
        for e in [
            ConnectError::ClosedBeforeHandshake,
            ConnectError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, "t")),
            ConnectError::Refused { status: 3, version: 2 },
            ConnectError::HostPairingClosed,
            ConnectError::Protocol("host closed the connection after the handshake".into()),
        ] {
            assert!(!e.is_final(), "{e:?}");
        }

        // Only the target reports its own error.
        let r = dial_candidates(&[target_addr], Duration::from_secs(2), &mut false, |_| {
            Err::<(), _>(ConnectError::HostKeyChanged { pinned: [1; 32], presented: [3; 32] })
        });
        assert!(matches!(r, Err(ConnectError::HostKeyChanged { presented: [3, ..], .. })));
    }

    #[test]
    fn only_a_connect_timeout_suggests_waking_the_host() {
        let timeout = std::io::ErrorKind::TimedOut;
        assert!(ConnectError::Io(timeout.into()).nobody_there());
        let accepted = ConnectError::Io(std::io::Error::new(timeout, HandshakeTimeout));
        assert!(!accepted.nobody_there());
        assert_eq!(accepted.log_reason(), "handshake timed out");
        assert!(!accepted.is_final());
    }

    /// A host that accepts the TCP connection but never answers (a firewall holding it on the Mac):
    /// the error says that, not the OS's WouldBlock text ("Resource temporarily unavailable").
    #[test]
    fn a_silent_host_is_named_as_such() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _held = l.accept().unwrap();
        let viewer = Identity::generate();
        let r = Connection::from_stream_timeout(s, &auth(&viewer, None, TestUi::new(true)), &hello(), Duration::from_millis(100), &|| {}, None);
        let e = r.err().unwrap();
        assert!(matches!(e, ConnectError::Io(ref io) if io.kind() == std::io::ErrorKind::TimedOut), "{e:?}");
        assert!(e.user_message("mac").contains("never started the handshake"), "{}", e.user_message("mac"));
        assert!(!e.is_final(), "other addresses are still tried");
    }

    #[test]
    fn tcp_connect_gives_up_on_unresolvable_names_within_the_timeout() {
        let t = Instant::now();
        assert!(matches!(tcp_connect("no-such-host.invalid.:7420", Duration::from_millis(300)), Err(ConnectError::Resolve(_))));
        assert!(t.elapsed() < Duration::from_secs(3));
    }

}

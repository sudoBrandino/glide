//! Host side of the Glide session handshake and auth phase (docs/PROTOCOL.md §1–§2.5) over a blocking
//! TCP stream: offer → admission (rate limit, version) → selection → optional XXhfs msg1 → msg2 →
//! msg3 → transport keys → paired key (ClientHello) or pairing (PairReveal, both users confirm,
//! AuthResult 0) or rejection (AuthResult 1–5). Platform independent; the PC-side confirmation is
//! behind `LocalConfirm` (a dialog on Windows, a script in tests).

use super::trust::{display_name, Claim, PairingVote, PairingWindow, TrustStore, VoteOutcome, CONFIRM_TIMEOUT};
use crate::cloud::grants::{Grant, GrantStore};
use crate::crypto::{CryptoError, Opener, Sealer};
use crate::handshake::*;
use crate::identity::Identity;
use crate::identity_details::Outcome;
use crate::identity_proof::{self as proof, Incoming, Transcript};
use crate::own_key::Role;
use crate::net::write_handshake;
use crate::peers::{backoff_key, canonical, Backoff};
use crate::protocol::{ClientMsg, HostMsg, AUTH_BUSY, AUTH_DECLINED, AUTH_OK, AUTH_PAIRING_CLOSED, AUTH_TIMEOUT, AUTH_UNKNOWN_VIEWER};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Pre-auth deadline: everything up to ClientHello (outside the user part of a pairing), total.
pub const PREAUTH_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest record body before authentication (§2.4).
pub const PREAUTH_MAX_RECORD: usize = 64 * 1024;
/// During pairing the only viewer record is a type byte, a vote and the tag.
const PAIR_CONFIRM_MAX_RECORD: usize = 2 + crate::crypto::TAG_LEN;
/// Most handshakes in progress at once; more connections are closed right after accept().
pub const MAX_PREAUTH_CONNECTIONS: usize = 16;
/// Most of those from one address (IPv4) or /64 (IPv6), so one peer can't hold them all.
pub const MAX_PREAUTH_PER_ADDRESS: usize = 4;
/// Allow a TCP retransmission of the 58-byte offer (§2.5). A silent connection
/// still gives its slot back before the full `PREAUTH_TIMEOUT`.
pub const FIRST_FLIGHT_TIMEOUT: Duration = Duration::from_millis(2500);
/// Most rate-limited connections being answered (status 3, then a graceful close) at once; more
/// are closed without an answer.
const MAX_REFUSING: usize = 16;

/// What the PC user is asked while pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairRequest {
    /// "123 456"
    pub code: String,
    pub viewer_name: String,
    pub viewer_fingerprint: String,
    pub host_fingerprint: String,
    /// The address the connection came from.
    pub peer: String,
    /// The pairing's claim number (`PairingWindow::claim_seq`): larger = newer. A prompt for a
    /// newer pairing is never replaced by a delayed older one.
    pub seq: u64,
}

/// Asks the PC user to compare the pairing code (dialog on Windows).
pub trait LocalConfirm: Send + Sync {
    /// Show `req` and block until the user answers (true = the codes match). Must return
    /// (false) soon after `cancel` becomes true: the viewer declined, left or the time ran out.
    fn confirm(&self, req: &PairRequest, cancel: Arc<AtomicBool>) -> bool;
}

/// Bounds the log lines peers can cause before they authenticate (anyone who reaches the port can
/// open connections). Within each `window`, an address may log `per_key` lines and all addresses
/// together `total`; later lines are counted, and the next line after the window ends is preceded
/// by one summary ("N more … suppressed: A from x, B from y"). Suppressed counts are kept for the
/// first `max_tracked` addresses, the rest are lumped together. Mirrors the Mac's LogCoalescer.
pub struct LogBudget {
    window: Duration,
    per_key: u32,
    total: u32,
    max_tracked: usize,
    max_listed: usize,
    /// What the summary line counts ("log lines about unauthenticated connections").
    subject: &'static str,
    start: Option<Instant>,
    logged: std::collections::HashMap<IpAddr, u32>,
    logged_total: u32,
    suppressed: std::collections::HashMap<IpAddr, u32>,
    suppressed_other: u32,
}

impl Default for LogBudget {
    fn default() -> LogBudget {
        LogBudget::new(Duration::from_secs(60), 6, 30)
    }
}

impl LogBudget {
    pub fn new(window: Duration, per_key: u32, total: u32) -> LogBudget {
        LogBudget {
            window,
            per_key,
            total,
            max_tracked: 64,
            max_listed: 4,
            subject: "log lines about unauthenticated connections",
            start: None,
            logged: Default::default(),
            logged_total: 0,
            suppressed: Default::default(),
            suppressed_other: 0,
        }
    }

    /// The same budget with another subject in its summary line.
    pub fn with_subject(mut self, subject: &'static str) -> LogBudget {
        self.subject = subject;
        self
    }

    /// Whether a line about `peer` may be logged at `now`, and a summary of the previous window to
    /// log first.
    pub fn admit(&mut self, peer: IpAddr, now: Instant) -> (bool, Option<String>) {
        let summary = self.flush(now);
        self.start.get_or_insert(now);
        // Only admitted lines create an entry, so `logged` holds at most `total` addresses.
        let n = self.logged.get(&peer).copied().unwrap_or(0);
        if n < self.per_key && self.logged_total < self.total {
            self.logged.insert(peer, n + 1);
            self.logged_total += 1;
            return (true, summary);
        }
        if self.suppressed.contains_key(&peer) || self.suppressed.len() < self.max_tracked {
            *self.suppressed.entry(peer).or_insert(0) += 1;
        } else {
            self.suppressed_other += 1;
        }
        (false, summary)
    }

    /// The summary of a window that is over (and starts afresh), if it suppressed anything.
    pub fn flush(&mut self, now: Instant) -> Option<String> {
        if !self.start.is_some_and(|s| now.saturating_duration_since(s) >= self.window) {
            return None;
        }
        let mut ranked: Vec<(IpAddr, u32)> = self.suppressed.drain().collect();
        let other = std::mem::take(&mut self.suppressed_other);
        self.start = None;
        self.logged.clear();
        self.logged_total = 0;
        let count = ranked.iter().map(|r| r.1).sum::<u32>() + other;
        if count == 0 {
            return None;
        }
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut parts: Vec<String> = ranked.iter().take(self.max_listed).map(|(ip, n)| format!("{n} from {ip}")).collect();
        let rest = ranked.iter().skip(self.max_listed).map(|r| r.1).sum::<u32>() + other;
        if rest > 0 {
            parts.push(format!("{rest} from other addresses"));
        }
        Some(format!(
            "{count} more {} suppressed ({} s window): {}",
            self.subject,
            self.window.as_secs(),
            parts.join(", ")
        ))
    }
}

/// Shared host state for all connections.
pub struct HostCtx {
    pub identity: Identity,
    pub trust: TrustStore,
    proof_slots: AtomicUsize,
    pub window: Arc<PairingWindow>,
    /// Announces this computer while `window` is open (unset: never).
    pub announcer: std::sync::OnceLock<Arc<super::announce::Announcer>>,
    pub backoff: Mutex<Backoff>,
    pub confirm: Arc<dyn LocalConfirm>,
    pub preauth_timeout: Duration,
    pub confirm_timeout: Duration,
    next_id: AtomicU64,
    /// Managed mode: viewer keys the cloud granted for one session each (docs/ENTERPRISE.md §6.3).
    /// In memory only; never written to host.json.
    pub grants: Arc<GrantStore>,
    /// The one streaming session (LAN or managed). A managed session that holds or reserved it
    /// makes LAN logins answer busy (docs/ENTERPRISE.md §6.7).
    pub slot: Arc<super::stream::SessionSlot>,
    /// Org setting `allow_local_pairing` (and LAN mode): false = the pairing window can't open.
    local_pairing: AtomicBool,
    /// Org setting `lan_mode` / `DisableLANMode`: false = LAN connections are refused.
    lan: AtomicBool,
    /// Somebody at this computer ended the sharing there (`linux::stopped`): nobody may connect.
    pub stopped: fn() -> bool,
    /// Failed pre-auth connections are logged within this budget.
    pub log_budget: Mutex<LogBudget>,
    /// Security events before authentication (unknown viewers, pair requests), within their own
    /// budget so routine noise can't hide them (PROTOCOL.md §2.5).
    pub event_budget: Mutex<LogBudget>,
}

impl HostCtx {
    pub fn new(identity: Identity, trust: TrustStore, confirm: Arc<dyn LocalConfirm>) -> HostCtx {
        HostCtx {
            identity,
            trust,
            proof_slots: AtomicUsize::new(0),
            window: Arc::default(),
            announcer: std::sync::OnceLock::new(),
            backoff: Mutex::new(Backoff::default()),
            confirm,
            preauth_timeout: PREAUTH_TIMEOUT,
            confirm_timeout: CONFIRM_TIMEOUT,
            next_id: AtomicU64::new(1),
            grants: Arc::new(GrantStore::default()),
            slot: Arc::new(super::stream::SessionSlot::default()),
            local_pairing: AtomicBool::new(true),
            lan: AtomicBool::new(true),
            stopped: || false,
            log_budget: Mutex::new(LogBudget::default()),
            event_budget: Mutex::new(LogBudget::default().with_subject("unknown-viewer and pairing-request log lines")),
        }
    }

    /// Opens the pairing window ("Pair New Mac…", `--pair`) and forgets all rate limiting: the
    /// viewer about to pair may have been refused a moment ago (§2.5). Returns false (and opens
    /// nothing) when the organization turned local pairing off.
    pub fn open_pairing(&self, duration: Duration) -> bool {
        if !self.local_pairing_allowed() {
            super::log("pairing is turned off by your organization (Glide Cloud setting allow_local_pairing)");
            return false;
        }
        self.window.open(Instant::now(), duration);
        self.backoff.lock().unwrap().reset();
        if let Some(a) = self.announcer.get() {
            a.follow(&self.window);
        }
        true
    }

    /// "Stop pairing" (tray, console `stop`): closes the window; a pairing in progress stops too.
    pub fn close_pairing(&self) {
        if self.window.is_open(Instant::now()) {
            super::log("pairing window closed");
        }
        self.window.close();
    }

    pub fn local_pairing_allowed(&self) -> bool {
        self.local_pairing.load(Ordering::SeqCst) && self.lan_allowed()
    }

    pub fn lan_allowed(&self) -> bool {
        self.lan.load(Ordering::SeqCst)
    }

    /// Applies org settings (managed mode). Turning pairing off closes an open window.
    pub fn set_policy(&self, lan: bool, local_pairing: bool) {
        self.lan.store(lan, Ordering::SeqCst);
        self.local_pairing.store(local_pairing, Ordering::SeqCst);
        if !self.local_pairing_allowed() {
            self.window.close();
        }
    }

    pub fn next_conn_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }
}

// A meeting point has no address budget. Bound proof work across all
// transports together, including loopback, without changing listener slots.
struct ProofSlot<'a>(&'a AtomicUsize);

impl<'a> ProofSlot<'a> {
    fn take(ctx: &'a HostCtx) -> Option<Self> {
        ctx.proof_slots.try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_PREAUTH_CONNECTIONS).then_some(n + 1)
        }).ok().map(|_| Self(&ctx.proof_slots))
    }
}

impl Drop for ProofSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// The viewer's ClientHello.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub version: u16,
    pub codec_caps: u32,
    pub view_w: u16,
    pub view_h: u16,
    pub mode: u8,
    pub max_fps: u8,
    pub client_name: String,
    /// It was a `FilesHello` (§15.1): only the file window, no screen, sound or input.
    pub files_only: bool,
}

impl Hello {
    /// What a viewer may say first once it is authenticated, for a screen or only for files. The one place for both, so
    /// that every check before it counts for both.
    fn decode(pt: &[u8]) -> Result<Hello, String> {
        match ClientMsg::decode(pt) {
            Ok(ClientMsg::ClientHello { version, codec_caps, view_w, view_h, mode, max_fps, client_name }) => {
                Ok(Hello { version, codec_caps, view_w, view_h, mode, max_fps, client_name, files_only: false })
            }
            Ok(ClientMsg::FilesHello { version, client_name, .. }) => {
                Ok(Hello { version, codec_caps: crate::protocol::CAP_FILES, view_w: 0, view_h: 0, mode: 0, max_fps: 0, client_name, files_only: true })
            }
            // Only the type byte is safe to report. A different message can contain typed text.
            Ok(_) => Err(format!("expected ClientHello or FilesHello, got message type 0x{:02x}", pt[0])),
            Err(e) => Err(format!("bad message instead of ClientHello: {e}")),
        }
    }
}

/// An authenticated viewer that sent ClientHello; the caller answers with ServerHello.
pub struct Authed {
    pub stream: TcpStream,
    pub sealer: Sealer,
    pub opener: Opener,
    pub peer: IpAddr,
    pub viewer_key: [u8; 32],
    pub(crate) identity_check: Outcome,
    /// Sanitized (`display_name`).
    pub viewer_name: String,
    pub hello: Hello,
    /// The authenticated session handshake revision, independent of hello.version.
    pub handshake_version: u16,
    /// This connection paired the viewer.
    pub paired_now: bool,
    pub conn_id: u64,
    /// The connection's round trip, µs, with the viewer's part of the handshake in it.
    pub rtt: u64,
    /// Managed session: the grant this viewer was admitted with (permissions, user).
    pub grant: Option<Grant>,
    /// Managed session: where what was transferred is recorded.
    pub audit: Option<Arc<crate::cloud::audit::AuditQueue>>,
    /// The session came through a meeting point: its tunnel.
    pub away: Option<Arc<crate::away::Carrier>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// A Glide v1 viewer; it got the v1-style "unsupported version 2" answer.
    V1Viewer,
    /// HostPreamble status != 0 was sent (1 version, 2 paused, 3 rate limited).
    Refused(u16),
    /// The host stopped accepting this connection after sending a successful selection.
    PausedAfterSelection,
    /// AuthResult(code != 0) was sent.
    Rejected(u8),
    /// The viewer's user declined the pairing.
    ViewerDeclined,
    /// A paired viewer was answered busy (AuthResult 5): a managed session is running.
    Busy,
    /// The pairing stopped because the window closed or another device asked to pair
    /// (AuthResult 2, pairing closed, was sent). Not the viewer's fault.
    PairingStopped,
    /// Local work failed after advertising proof support. Never charge the peer.
    LocalProof(&'static str),
    /// Handshake error, timeout, protocol violation, disconnect.
    Error(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::V1Viewer => write!(f, "Glide v1 viewer (told to update)"),
            Failure::Refused(s) => write!(f, "refused with HostPreamble status {s}"),
            Failure::PausedAfterSelection => write!(f, "host paused during handshake"),
            Failure::Rejected(c) => write!(f, "rejected with AuthResult {c}"),
            Failure::ViewerDeclined => write!(f, "pairing declined on the viewer"),
            Failure::Busy => write!(f, "busy with a managed session (AuthResult 5)"),
            Failure::PairingStopped => write!(f, "pairing stopped (window closed, another device asked to pair, or turned off by policy)"),
            Failure::LocalProof(e) => write!(f, "{e}"),
            Failure::Error(e) => write!(f, "{e}"),
        }
    }
}

impl Failure {
    /// Counted by the rate limiter (§2.5): everything except our own refusals, a viewer that
    /// declined a pairing, a pairing we stopped, "busy" because a managed session runs (the viewer
    /// did nothing wrong), and "busy" from contested pairing (the second of two devices asking to
    /// pair is as likely the real viewer as the attacker; the window's failure budget and
    /// contention rule limit retries instead).
    pub fn charged(&self) -> bool {
        !matches!(
            self,
            Failure::LocalProof(_) | Failure::Refused(_) | Failure::PausedAfterSelection | Failure::ViewerDeclined | Failure::Busy | Failure::PairingStopped | Failure::Rejected(AUTH_BUSY)
        )
    }
}

fn err(e: impl std::fmt::Display) -> Failure {
    Failure::Error(e.to_string())
}

/// Reads with a wall-clock deadline: each read() gets only the time left, so a peer that drips
/// bytes can't stretch the phase.
struct Deadline<'a> {
    s: &'a TcpStream,
    until: Instant,
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "deadline exceeded"));
        }
        self.s.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
        let mut s = self.s;
        s.read(buf)
    }
}

fn read_exact(s: &TcpStream, until: Instant, buf: &mut [u8]) -> Result<(), Failure> {
    Deadline { s, until }.read_exact(buf).map_err(|e| err(format!("read: {e}")))
}

fn read_record(s: &TcpStream, opener: &mut Opener, until: Instant, max: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    opener.read_record_max(&mut Deadline { s, until }, &mut buf, max).map_err(|e| match e {
        CryptoError::Io(e) => format!("read: {e}"),
        e => e.to_string(),
    })
}

fn write_all(s: &TcpStream, b: &[u8]) -> Result<(), Failure> {
    let mut w = s;
    w.write_all(b).map_err(|e| err(format!("write: {e}")))
}

fn send(s: &TcpStream, sealer: &mut Sealer, m: &HostMsg) -> Result<(), Failure> {
    write_all(s, &sealer.seal(&m.encode()))
}

/// Half-close and drain briefly, so data still unread on our side doesn't turn the close into a
/// reset that could destroy the answer we just sent (Windows does that).
pub fn close_gracefully(s: &TcpStream) {
    let _ = s.shutdown(Shutdown::Write);
    let until = Instant::now() + Duration::from_millis(500);
    let mut sink = [0u8; 1024];
    while let Ok(n) = (Deadline { s, until }).read(&mut sink) {
        if n == 0 {
            break;
        }
    }
    let _ = s.shutdown(Shutdown::Both);
}

/// v1 viewer: answer `"GLD1"`, `u16 2`, 64 zero bytes (it reports "unsupported version 2").
pub fn v1_rejection() -> [u8; V1_HOST_HS_LEN] {
    let mut b = [0u8; V1_HOST_HS_LEN];
    b[..4].copy_from_slice(MAGIC_V1);
    b[4..6].copy_from_slice(&VERSION.to_le_bytes());
    b
}

/// Runs the host side of one connection up to (and including) the viewer's ClientHello and
/// updates the rate limiter. The caller sends ServerHello next.
pub fn accept(stream: TcpStream, peer: IpAddr, ctx: &HostCtx) -> Result<Authed, Failure> {
    let started = Instant::now();
    let id = ctx.next_conn_id();
    let peer = canonical(peer);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let r = accept_inner(&stream, peer, ctx, id, Via::Network);
    match r {
        Ok((sealer, opener, viewer_key, viewer_name, hello, paired_now, grant, rtt, handshake_version, identity_check)) => {
            ctx.backoff.lock().unwrap().succeeded(peer);
            if let Some(s) = ctx.log_budget.lock().unwrap().flush(Instant::now()) {
                super::log(&s);
            }
            let _ = stream.set_read_timeout(None);
            Ok(Authed {
                stream, sealer, opener, peer, viewer_key, viewer_name, hello, handshake_version, identity_check, paired_now,
                conn_id: id, rtt, grant, audit: None, away: None,
            })
        }
        Err(f) => {
            let now = Instant::now();
            let elapsed = now.duration_since(started).as_millis();
            let line = if f.charged() {
                let d = ctx.backoff.lock().unwrap().failed(peer, now);
                format!("conn {id}: {peer}: {f} after {elapsed} ms (next attempt from it refused for {} s)", d.as_secs())
            } else {
                format!("conn {id}: {peer}: {f} after {elapsed} ms")
            };
            // Any peer can cause these: bounded per address (and in total) per minute.
            log_preauth(ctx, peer, &line);
            close_gracefully(&stream);
            Err(f)
        }
    }
}

/// Managed session (docs/ENTERPRISE.md §6.3, §6.6): runs the host side on the loopback end of the
/// relay bridge for `session_id`. Only the viewer key granted for that session is accepted (the
/// grant is used up), never a pairing and never a key from host.json. A connection the host
/// dialed out: nothing is charged to the inbound rate limiter (PROTOCOL.md §2.5).
pub fn accept_relay(stream: TcpStream, session_id: &str, ctx: &HostCtx) -> Result<Authed, Failure> {
    let started = Instant::now();
    let id = ctx.next_conn_id();
    let peer = IpAddr::from([127, 0, 0, 1]);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    match accept_inner(&stream, peer, ctx, id, Via::Relay(session_id)) {
        Ok((sealer, opener, viewer_key, viewer_name, hello, paired_now, grant, rtt, handshake_version, identity_check)) => {
            let _ = stream.set_read_timeout(None);
            Ok(Authed {
                stream, sealer, opener, peer, viewer_key, viewer_name, hello, handshake_version, identity_check, paired_now,
                conn_id: id, rtt, grant, audit: None, away: None,
            })
        }
        Err(f) => {
            super::log(&format!("conn {id}: managed handshake failed after {} ms: {f}", started.elapsed().as_millis()));
            ctx.grants.cancel(session_id);
            close_gracefully(&stream);
            Err(f)
        }
    }
}

/// A session through a meeting point (docs/AWAY_PROTOCOL.md §5) on the local end of its tunnel. Only
/// the paired viewer that rang is accepted. Pairing counts as closed, and nothing is charged to the
/// rate limiter: nobody but that viewer gets this far.
pub fn accept_away(stream: TcpStream, viewer: &[u8; 32], ctx: &HostCtx) -> Result<Authed, Failure> {
    let started = Instant::now();
    let id = ctx.next_conn_id();
    let peer = IpAddr::from([127, 0, 0, 1]);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    match accept_inner(&stream, peer, ctx, id, Via::Away(viewer)) {
        Ok((sealer, opener, viewer_key, viewer_name, hello, paired_now, grant, rtt, handshake_version, identity_check)) => {
            let _ = stream.set_read_timeout(None);
            Ok(Authed {
                stream, sealer, opener, peer, viewer_key, viewer_name, hello, handshake_version, identity_check, paired_now,
                conn_id: id, rtt, grant, audit: None, away: None,
            })
        }
        Err(f) => {
            super::log(&format!("conn {id}: meeting point handshake failed after {} ms: {f}", started.elapsed().as_millis()));
            close_gracefully(&stream);
            Err(f)
        }
    }
}

/// How a connection came in.
#[derive(Clone, Copy)]
enum Via<'a> {
    Network,
    /// Glide Cloud's relay, for this session.
    Relay(&'a str),
    /// A meeting point, from this paired viewer.
    Away(&'a [u8; 32]),
}

type Accepted = (Sealer, Opener, [u8; 32], String, Hello, bool, Option<Grant>, u64, u16, Outcome);

fn accept_inner(s: &TcpStream, peer: IpAddr, ctx: &HostCtx, id: u64, via: Via) -> Result<Accepted, Failure> {
    let relay = if let Via::Relay(session) = via { Some(session) } else { None };
    let network = matches!(via, Via::Network);
    let start = Instant::now();
    let until = start + ctx.preauth_timeout;
    // A LAN viewer sends its first flight at once. Relay sessions get the whole deadline (the
    // bridge may be up before the viewer is).
    let first = if !network { until } else { start + ctx.preauth_timeout.min(FIRST_FLIGHT_TIMEOUT) };
    // The inbound rate limiter is for LAN peers only. A relay connection arrives from 127.0.0.1
    // through the host's own bridge: LAN failures from 127.0.0.1 (any local process) must never
    // refuse a managed session, which is admitted by its single-use grant instead.
    let blocked = || if !network { None } else { ctx.backoff.lock().unwrap().blocked(peer, Instant::now()) };
    let mut pre = [0u8; CLIENT_PREAMBLE_LEN];
    let preamble = |e| err(format!("waiting for viewer preamble: {e}"));
    read_exact(s, first, &mut pre[..4]).map_err(preamble)?;
    if &pre[..4] == MAGIC_V1 {
        let mut rest = [0u8; V1_CLIENT_HS_LEN - 4];
        read_exact(s, first, &mut rest).map_err(preamble)?;
        if blocked().is_some() {
            return Err(Failure::Refused(ST_RATE_LIMITED));
        }
        write_all(s, &v1_rejection())?;
        return Err(Failure::V1Viewer);
    }
    if &pre[..4] != MAGIC_V2 {
        return Err(err("not a Glide viewer (bad magic)"));
    }
    read_exact(s, first, &mut pre[4..]).map_err(preamble)?;
    let msg1 = read_fixed_frame(&mut Deadline { s, until: first }, TRIAL_MSG1_LEN).map_err(|e| err(format!("waiting for msg1: {e}")))?;
    // Admission, before any DH.
    if blocked().is_some() {
        // Logged by `accept`, within the log budget.
        write_all(s, &host_preamble(VERSION, ST_RATE_LIMITED))?;
        return Err(Failure::Refused(ST_RATE_LIMITED));
    }
    // LAN mode turned off (managed mode) after this connection was accepted: answer "paused"
    // before any DH, like a host that isn't taking connections (not charged). So is one that was
    // stopped at its computer.
    let paused = || (ctx.stopped)() || relay.is_none() && !ctx.lan_allowed();
    if paused() {
        write_all(s, &host_preamble(VERSION, ST_PAUSED))?;
        return Err(Failure::Refused(ST_PAUSED));
    }
    let mut hs = match HostHandshake::read_first(ctx.identity.secret(), &pre, &msg1, None, None) {
        Ok(h) => h,
        Err(HsError::Status { version, status }) => {
            write_all(s, &host_preamble(version, status))?;
            return Err(Failure::Refused(status));
        }
        Err(e) => return Err(err(format!("handshake: {e}"))),
    };
    if let Some(selection) = hs.hfs_selection() {
        write_handshake(s, &selection, until).map_err(err)?;
        let msg = read_fixed_frame(&mut Deadline { s, until }, HFS_MSG1_LEN).map_err(|e| err(format!("waiting for XXhfs msg1: {e}")))?;
        // A full round trip may have passed since admission. Status 0 is already on
        // the wire, so close without a second preamble or charging a policy change.
        if paused() {
            return Err(Failure::PausedAfterSelection);
        }
        hs.read_hfs_msg1(&msg).map_err(|e| err(format!("handshake: {e}")))?;
    }
    let n_h = hs.nonce;
    // A relay or a meeting point's connection never pairs: its msg2 says the window is closed.
    let open = network && ctx.local_pairing_allowed() && ctx.window.is_open(Instant::now());
    // A low-order ephemeral key in msg1 fails the `ee` DH here: a charged handshake error.
    let signer = match via {
        Via::Network | Via::Away(_) if hs.version() == HFS_VERSION => ctx.identity.signer(),
        _ => None,
    };
    let flags = if open { HOST_FLAG_PAIRING_OPEN } else { 0 } | if signer.is_some() { proof::SESSION } else { 0 };
    let msg2 = hs.write_msg2(flags).map_err(|e| err(format!("handshake: {e}")))?;
    // Estimate only msg2 → msg3, independent of the time spent waiting for e, e1.
    let sent = Instant::now();
    write_handshake(s, &msg2, until).map_err(err)?;
    // EOF here = the viewer has another key pinned for this address (or its pairing gate said no).
    let msg3 = read_bounded_frame(&mut Deadline { s, until }).map_err(|e| err(format!("viewer left after msg2 (read: {e})")))?;
    let rtt = sent.elapsed().min(Duration::from_secs(2)).as_micros() as u64;
    let (vkey, info) = hs.read_msg3(&msg3).map_err(|e| err(format!("handshake: {e}")))?;
    let revision = hs.version();
    let exchange = if proof::ENABLED || signer.is_some() {
        proof::negotiated(revision, flags, info.flags).map_err(err)?
    } else {
        false
    };
    let est = hs.finish();
    let mut sealer = Sealer::new(est.send_key());
    let mut opener = Opener::new(est.recv_key());
    let mut name = display_name(&info.name);
    let fp = fingerprint(&vkey);
    let reject = |sealer: &mut Sealer, code: u8| -> Failure {
        let _ = send(s, sealer, &HostMsg::AuthResult { code });
        Failure::Rejected(code)
    };
    let mut paired_now = false;
    let mut hello_until = until;
    let mut grant = None;
    if let Some(sid) = relay {
        if info.pair_request() {
            log_event(ctx, peer, &format!("conn {id}: managed session {sid}: viewer “{name}” ({fp}) asked to pair; refused"));
            return Err(reject(&mut sealer, AUTH_PAIRING_CLOSED));
        }
        match ctx.grants.take(sid, &vkey, Instant::now()) {
            Ok(g) => {
                super::log(&format!("conn {id}: managed session {sid}: “{name}” ({fp}) admitted by grant for {}", g.user.log_label()));
                grant = Some(g);
            }
            Err(e) => {
                log_event(ctx, peer, &format!("conn {id}: managed session {sid}: rejected viewer “{name}” ({fp}): {e}"));
                return Err(reject(&mut sealer, AUTH_UNKNOWN_VIEWER));
            }
        }
    } else if matches!(via, Via::Away(v) if *v != vkey) || !network && info.pair_request() {
        log_event(ctx, peer, &format!("conn {id}: from away: refused “{name}” ({fp}): not the viewer that rang, or it asked to pair"));
        return Err(reject(&mut sealer, AUTH_UNKNOWN_VIEWER));
    } else if info.pair_request() {
        let who = format!("“{name}” ({fp}) at {peer}");
        match ctx.window.claim_as(id, Some(&vkey), &who, Instant::now()) {
            (Claim::Closed, _) => {
                log_event(ctx, peer, &format!("conn {id}: viewer “{name}” ({fp}) at {peer} asked to pair, but pairing isn't open (glide-host --pair)"));
                return Err(reject(&mut sealer, AUTH_PAIRING_CLOSED));
            }
            (Claim::Busy, holder) => {
                // Always logged (not budgeted): this is the visible sign of a pairing race. Both
                // devices are named: if both are yours (a second PC), pair them one at a time.
                let holder = holder.filter(|h| !h.is_empty()).unwrap_or_else(|| "another device".into());
                super::log(&format!(
                    "conn {id}: viewer {who} asked to pair while {holder} was pairing; \
                     pairing stopped for both (possible attack: if you started pairing on only one computer, \
                     someone else tried too; if both are yours, pair them one at a time). \
                     Open pairing again to retry."
                ));
                return Err(reject(&mut sealer, AUTH_BUSY));
            }
            (Claim::Granted, _) => {}
            (Claim::Replaced, _) => {
                // The same viewer key (it retried after a network drop): not a second device.
                log_event(ctx, peer, &format!("conn {id}: {who} asked to pair again; its earlier attempt ends"));
            }
        }
        // Frees the pairing slot on every exit from here on (errors, `?`, panics).
        let mut slot = PairingSlotGuard { window: &ctx.window, id, paired: false };
        let code = sas_text(sas_code(&est.handshake_hash, &info.nonce, &n_h));
        // Not the code: the console asks the user to type it, so it must not be shown just above.
        super::log(&format!("conn {id}: pairing with “{name}” ({fp}) at {peer}; type the code it shows"));
        let req = PairRequest {
            code,
            viewer_name: name.clone(),
            viewer_fingerprint: fp.clone(),
            host_fingerprint: ctx.identity.fingerprint(),
            peer: peer.to_string(),
            // 0 if the slot is already gone (a retry took it): this pairing stops at once anyway.
            seq: ctx.window.claim_seq(id).unwrap_or(0),
        };
        // The slot guard releases the claim if this (or anything below) fails.
        opener = pairing(s, ctx, id, req, &mut sealer, opener, n_h)?;
        // The organization may have turned pairing off while both sides were confirming.
        if !ctx.local_pairing_allowed() {
            super::log(&format!("conn {id}: pairing with “{name}” turned off by your organization; not paired"));
            let _ = send(s, &mut sealer, &HostMsg::AuthResult { code: AUTH_PAIRING_CLOSED });
            return Err(Failure::PairingStopped); // stopped by the host: not charged (§2.4)
        }
        // Cancelled or contested after both users said yes, but before we pinned the key.
        // `commit` takes the slot and closes the window in one step, so nothing can race in
        // between the check and the pin; if saving then fails, the window stays closed.
        if !ctx.window.commit(id) {
            if ctx.window.was_replaced(id) {
                log_event(ctx, peer, &format!("conn {id}: “{name}” connected again to pair; this earlier attempt ends"));
            } else {
                super::log(&format!("conn {id}: pairing with “{name}” stopped (window closed, or another device asked to pair); not paired"));
            }
            let _ = send(s, &mut sealer, &HostMsg::AuthResult { code: AUTH_PAIRING_CLOSED });
            return Err(Failure::PairingStopped);
        }
        if let Err(e) = ctx.trust.add(&name, &vkey) {
            super::log(&format!("conn {id}: cannot save host.json, so “{name}” is not paired: {e}"));
            return Err(reject(&mut sealer, AUTH_DECLINED));
        }
        slot.paired = true;
        drop(slot);
        super::log(&format!("conn {id}: paired viewer “{name}” ({fp})"));
        send(s, &mut sealer, &HostMsg::AuthResult { code: AUTH_OK })?;
        paired_now = true;
        hello_until = Instant::now() + ctx.preauth_timeout;
    } else if !ctx.lan_allowed() {
        // LAN mode turned off during the handshake: a paired (or unknown) viewer is told busy,
        // not charged; it is never streamed to.
        super::log(&format!("conn {id}: “{name}” ({fp}) from {peer}: LAN connections were turned off during the handshake; refused"));
        let _ = send(s, &mut sealer, &HostMsg::AuthResult { code: AUTH_BUSY });
        return Err(Failure::Busy);
    } else if let Some(saved) = ctx.trust.name_of(&vkey) {
        // What the person here confirmed, not what the viewer calls itself today.
        name = saved;
    } else {
        log_event(ctx, peer, &format!("conn {id}: rejected unknown viewer “{name}” ({fp}) from {peer}"));
        return Err(reject(&mut sealer, AUTH_UNKNOWN_VIEWER));
    }
    if relay.is_none() && !paired_now && ctx.slot.managed_busy() {
        // A managed session was accepted here: it is never replaced by a LAN viewer.
        super::log(&format!("conn {id}: “{name}” ({fp}) from {peer} answered busy: a managed session is running"));
        let _ = send(s, &mut sealer, &HostMsg::AuthResult { code: AUTH_BUSY });
        return Err(Failure::Busy);
    }
    let mut identity_check = Outcome::One;
    let reply = if let Some(signer) = signer.filter(|_| exchange) {
        let Some(slot) = ProofSlot::take(ctx) else {
            return Err(reject(&mut sealer, AUTH_BUSY));
        };
        proof::in_time(until).map_err(Failure::LocalProof)?;
        let transcript = Transcript { h: est.handshake_hash, viewer: vkey, host: ctx.identity.public() };
        let pairing = signer.pairing(Role::Host, vkey);
        proof::in_time(until).map_err(Failure::LocalProof)?;
        let Incoming::Proof(frame) = proof::receive(Deadline { s, until }, &mut opener, Role::Viewer).map_err(|e| match e {
            proof::ReceiveError::Io(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => err("viewer proof timed out"),
            proof::ReceiveError::Io(e) => err(format!("reading viewer proof: {e}")),
            proof::ReceiveError::Protocol(reason) => err(reason),
        })? else {
            return Err(err("expected viewer proof"));
        };
        let (hash, outcome) = signer.check(&transcript, &frame, pairing, Role::Host, until).map_err(Failure::LocalProof)?;
        identity_check = outcome;
        // A may ignore the signature, never an unpair or a policy change.
        let Some(saved) = ctx.trust.name_of(&vkey) else {
            return Err(reject(&mut sealer, AUTH_UNKNOWN_VIEWER));
        };
        name = saved;
        proof::in_time(until).map_err(Failure::LocalProof)?;
        let reply = move |sealer: &mut Sealer| -> Result<(), Failure> {
            let _slot = slot;
            let frame = signer.sign(&transcript, Some(hash), until).map_err(Failure::LocalProof)?;
            write_handshake(s, &sealer.seal(&frame), until).map_err(err)?;
            proof::in_time(until).map_err(Failure::LocalProof)
        };
        if paused() || ctx.slot.managed_busy() {
            reply(&mut sealer)?;
            return Err(reject(&mut sealer, AUTH_BUSY));
        }
        Some(reply)
    } else {
        None
    };
    let pt = read_record(s, &mut opener, hello_until, PREAUTH_MAX_RECORD).map_err(|e| err(format!("waiting for ClientHello: {e}")))?;
    let hello = Hello::decode(&pt).map_err(err)?;
    if let Some(reply) = reply {
        // Every answer, including files refusals and a late busy in the
        // session slot, uses the next counter after this proof.
        reply(&mut sealer)?;
    }
    super::log(&format!("conn {id}: authenticated session handshake revision {revision}"));
    Ok((sealer, opener, vkey, name, hello, paired_now, grant, rtt, revision, identity_check))
}

/// Releases connection `id`'s claim on the pairing window when dropped; `paired` closes the window.
struct PairingSlotGuard<'a> {
    window: &'a PairingWindow,
    id: u64,
    paired: bool,
}

impl Drop for PairingSlotGuard<'_> {
    fn drop(&mut self) {
        if self.window.release(self.id, self.paired) {
            super::log(&format!("pairing: {} failed or declined pairings; pairing closed until you allow pairing again", super::trust::MAX_FAILED_PAIRINGS));
        }
    }
}

fn pair_confirm(pt: &[u8]) -> Result<bool, Failure> {
    match ClientMsg::decode(pt) {
        Ok(ClientMsg::PairConfirm { matched }) => Ok(matched),
        Ok(_) => Err(err(format!("expected PairConfirm, got message type 0x{:02x}", pt[0]))),
        Err(e) => Err(err(format!("bad message instead of PairConfirm: {e}"))),
    }
}

enum Event {
    Local(bool),
    Viewer(Result<Vec<u8>, String>, Opener),
}

/// The pairing state (§2.4): PairReveal, then both confirmations within `confirm_timeout`.
/// Ok(opener) = both users said yes (the caller pins the viewer and sends AuthResult 0).
/// How often a pending pairing rechecks the organization's `allow_local_pairing`.
const POLICY_POLL: Duration = Duration::from_millis(250);

fn pairing(s: &TcpStream, ctx: &HostCtx, id: u64, req: PairRequest, sealer: &mut Sealer, opener: Opener, n_h: [u8; 32]) -> Result<Opener, Failure> {
    let until = Instant::now() + ctx.confirm_timeout;
    send(s, sealer, &HostMsg::PairReveal { nonce: n_h })?;
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Event>();
    {
        let (tx, cancel, confirm) = (tx.clone(), cancel.clone(), ctx.confirm.clone());
        thread::spawn(move || {
            let ok = confirm.confirm(&req, cancel);
            let _ = tx.send(Event::Local(ok));
        });
    }
    {
        let s2 = s.try_clone().map_err(err)?;
        thread::spawn(move || {
            let mut opener = opener;
            let r = read_record(&s2, &mut opener, until, PAIR_CONFIRM_MAX_RECORD);
            let _ = tx.send(Event::Viewer(r, opener));
        });
    }
    let mut vote = PairingVote::default();
    let mut opener = None;
    let result = loop {
        match vote.outcome() {
            VoteOutcome::Paired => break Ok(()),
            VoteOutcome::DeclinedHere => {
                super::log(&format!("conn {id}: pairing declined on this PC"));
                let _ = send(s, sealer, &HostMsg::AuthResult { code: AUTH_DECLINED });
                break Err(Failure::Rejected(AUTH_DECLINED));
            }
            VoteOutcome::DeclinedByViewer => break Err(Failure::ViewerDeclined),
            VoteOutcome::Pending => {}
        }
        // Org policy can turn pairing off at any time (set_policy): stop a pending pairing then.
        if !ctx.local_pairing_allowed() {
            super::log(&format!("conn {id}: pairing turned off by your organization; cancelled"));
            let _ = send(s, sealer, &HostMsg::AuthResult { code: AUTH_PAIRING_CLOSED });
            break Err(Failure::PairingStopped); // stopped by the host: not charged (§2.4)
        }
        // The window was closed ("Stop pairing", tray, console) or another device asked to pair.
        if !ctx.window.holds(id) {
            if ctx.window.was_replaced(id) {
                super::log(&format!("conn {id}: the same viewer connected again to pair; this earlier attempt ends"));
            } else {
                super::log(&format!("conn {id}: pairing stopped (window closed, or another device asked to pair)"));
            }
            let _ = send(s, sealer, &HostMsg::AuthResult { code: AUTH_PAIRING_CLOSED });
            break Err(Failure::PairingStopped);
        }
        let left = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(POLICY_POLL)) {
            Ok(Event::Local(ok)) => vote.local = Some(ok),
            Ok(Event::Viewer(r, o)) => {
                opener = Some(o);
                match r.map_err(|e| err(format!("viewer left during pairing: {e}"))).and_then(|pt| pair_confirm(&pt)) {
                    Ok(matched) => vote.viewer = Some(matched),
                    Err(e) => break Err(e),
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < until => {}
            Err(_) => {
                super::log(&format!("conn {id}: pairing timed out"));
                let _ = send(s, sealer, &HostMsg::AuthResult { code: AUTH_TIMEOUT });
                break Err(Failure::Rejected(AUTH_TIMEOUT));
            }
        }
    };
    cancel.store(true, Ordering::SeqCst); // closes the dialog if it is still open
    result.and_then(|()| opener.ok_or_else(|| err("internal: no opener")))
}

/// Handshakes in progress, in total and per `backoff_key`.
#[derive(Default)]
struct Slots {
    total: usize,
    per_key: std::collections::HashMap<IpAddr, usize>,
    /// From this computer itself.
    own: usize,
}

/// One of the `MAX_PREAUTH_CONNECTIONS` handshake slots (at most `MAX_PREAUTH_PER_ADDRESS` per
/// address); given back when dropped (also on unwind). This computer has its own ones (`own`): however
/// many strangers hold a slot, Glide can still find out whether it answers (`update::proof`).
struct PreauthSlot {
    slots: Arc<Mutex<Slots>>,
    /// None: this computer's own.
    key: Option<IpAddr>,
}

impl PreauthSlot {
    fn take(slots: &Arc<Mutex<Slots>>, peer: IpAddr, own: bool) -> Result<PreauthSlot, &'static str> {
        let key = backoff_key(peer);
        let mut g = slots.lock().unwrap_or_else(|e| e.into_inner());
        if own {
            if g.own >= MAX_PREAUTH_PER_ADDRESS {
                return Err("too many handshakes from this address");
            }
            g.own += 1;
            return Ok(PreauthSlot { slots: slots.clone(), key: None });
        }
        if g.total >= MAX_PREAUTH_CONNECTIONS {
            return Err("too many handshakes in progress");
        }
        let n = g.per_key.entry(key).or_insert(0);
        if *n >= MAX_PREAUTH_PER_ADDRESS {
            return Err("too many handshakes from this address");
        }
        *n += 1;
        g.total += 1;
        Ok(PreauthSlot { slots: slots.clone(), key: Some(key) })
    }
}

/// `peer` is this computer: nobody else can have the address the connection came in at.
fn is_own(stream: &TcpStream, peer: IpAddr) -> bool {
    peer.is_loopback() || stream.local_addr().is_ok_and(|a| canonical(a.ip()) == peer)
}

impl Drop for PreauthSlot {
    fn drop(&mut self) {
        let mut g = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let Some(key) = self.key else {
            g.own -= 1;
            return;
        };
        g.total -= 1;
        if let Some(n) = g.per_key.get_mut(&key) {
            *n -= 1;
            if *n == 0 {
                g.per_key.remove(&key);
            }
        }
    }
}

/// Gives a refusal thread back to `MAX_REFUSING` when dropped.
struct RefusingGuard(Arc<AtomicUsize>);

impl Drop for RefusingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Logs a line about an unauthenticated peer within the routine-connection budget.
fn log_preauth(ctx: &HostCtx, peer: IpAddr, line: &str) {
    let (log_it, summary) = ctx.log_budget.lock().unwrap().admit(peer, Instant::now());
    if let Some(s) = summary {
        super::log(&s);
    }
    if log_it {
        super::log(line);
    }
}

/// Logs a security event before authentication (unknown viewer, pair request) within its own
/// budget (§2.5).
fn log_event(ctx: &HostCtx, peer: IpAddr, line: &str) {
    let (log_it, summary) = ctx.event_budget.lock().unwrap().admit(peer, Instant::now());
    if let Some(s) = summary {
        super::log(&s);
    }
    if log_it {
        super::log(line);
    }
}

/// Accept loop: one thread per connection (at most `MAX_PREAUTH_CONNECTIONS` handshakes at a
/// time, `MAX_PREAUTH_PER_ADDRESS` per address); each authenticated viewer goes to `on_authed` on
/// its connection's thread. A rate-limited address is answered status 3 without taking a slot.
pub fn serve(listener: TcpListener, ctx: Arc<HostCtx>, on_authed: Arc<dyn Fn(Authed) + Send + Sync>) -> std::io::Result<()> {
    serve_until(listener, ctx, on_authed, None)
}

/// How often a `serve_until` listener with a stop flag looks at it while no connection comes.
pub const LISTENER_POLL: Duration = Duration::from_millis(200);

/// `serve`, until `stop` is set (then it returns and the listener closes). With a stop flag the
/// listener polls (non-blocking accept, every `LISTENER_POLL`): a listener bound to an address
/// that went away (a Tailscale IP that changed) can't be woken by connecting to it, and on Windows
/// closing a socket from another thread doesn't wake a blocked accept() either.
pub fn serve_until(
    listener: TcpListener,
    ctx: Arc<HostCtx>,
    on_authed: Arc<dyn Fn(Authed) + Send + Sync>,
    stop: Option<Arc<AtomicBool>>,
) -> std::io::Result<()> {
    let slots = Arc::new(Mutex::new(Slots::default()));
    let refusing = Arc::new(AtomicUsize::new(0));
    let mut errors = AcceptErrors::default();
    let stopped = || stop.as_ref().is_some_and(|s| s.load(Ordering::SeqCst));
    if stop.is_some() {
        listener.set_nonblocking(true)?;
    }
    loop {
        if stopped() {
            return Ok(());
        }
        let (stream, addr) = match listener.accept() {
            Ok(x) => {
                errors.ok();
                // An accepted socket inherits the listener's non-blocking mode on Windows. If it
                // can't be made blocking, drop that one connection, not the listener.
                if stop.is_some() {
                    if let Err(e) = x.0.set_nonblocking(false) {
                        super::log(&format!("{}: cannot use the connection ({e}); closing it", x.1));
                        continue;
                    }
                }
                x
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(LISTENER_POLL);
                continue;
            }
            Err(e) => {
                let (line, pause) = errors.failed(&e.to_string(), Instant::now());
                if let Some(line) = line {
                    super::log(&line);
                }
                thread::sleep(pause);
                continue;
            }
        };
        if stopped() {
            drop(stream);
            return Ok(());
        }
        if !ctx.lan_allowed() {
            // LAN mode turned off (managed mode): stop listening. The caller woke us up.
            drop(stream);
            super::log("LAN connections are turned off by your organization; not listening");
            return Ok(());
        }
        let peer = canonical(addr.ip());
        if let Some(d) = ctx.backoff.lock().unwrap().blocked(peer, Instant::now()) {
            // Before any slot: a rate-limited address must not hold handshakes open (§2.5).
            log_preauth(&ctx, peer, &format!("{peer}: rate-limited for {} more s; refused", d.as_secs_f32().ceil() as u64));
            if refusing.fetch_add(1, Ordering::SeqCst) < MAX_REFUSING {
                let guard = RefusingGuard(refusing.clone());
                thread::spawn(move || {
                    let _guard = guard;
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let _ = (&stream).write_all(&host_preamble(VERSION, ST_RATE_LIMITED));
                    close_gracefully(&stream);
                });
            } else {
                refusing.fetch_sub(1, Ordering::SeqCst);
                drop(stream);
            }
            continue;
        }
        let slot = match PreauthSlot::take(&slots, peer, is_own(&stream, peer)) {
            Ok(s) => s,
            Err(why) => {
                log_preauth(&ctx, peer, &format!("{peer}: {why}; closing"));
                drop(stream);
                continue;
            }
        };
        let (ctx, on_authed) = (ctx.clone(), on_authed.clone());
        thread::spawn(move || {
            #[cfg(target_os = "linux")]
            let local = stream.local_addr();
            let r = accept(stream, peer, &ctx);
            // Released on every exit, a panic included (else 16 bad peers would block the listener).
            drop(slot);
            if let Ok(a) = r {
                #[cfg(target_os = "linux")]
                if let Ok(local) = local {
                    crate::linux::host_command::came_in(peer, local);
                }
                super::log(&format!(
                    "conn {}: “{}” ({}) authenticated from {} (caps {:#x}, view {}x{}, mode {}, fps {})",
                    a.conn_id,
                    a.viewer_name,
                    fingerprint(&a.viewer_key),
                    a.peer,
                    a.hello.codec_caps,
                    a.hello.view_w,
                    a.hello.view_h,
                    a.hello.mode,
                    a.hello.max_fps
                ));
                on_authed(a);
            }
        });
    }
}

/// A listener whose accept() keeps failing (out of handles, a network stack in trouble): log the
/// first error, then at most one line per `LOG_EVERY` with how many were not logged, and pause
/// longer after each consecutive failure (100 ms doubling to 2 s) instead of spinning.
#[derive(Default)]
struct AcceptErrors {
    consecutive: u32,
    last_logged: Option<Instant>,
    unlogged: u32,
}

impl AcceptErrors {
    const LOG_EVERY: Duration = Duration::from_secs(30);

    fn ok(&mut self) {
        self.consecutive = 0;
    }

    /// The line to log now (if any) and how long to pause before the next accept.
    fn failed(&mut self, err: &str, now: Instant) -> (Option<String>, Duration) {
        self.consecutive = self.consecutive.saturating_add(1);
        let pause = Duration::from_millis(100 << self.consecutive.saturating_sub(1).min(5)).min(Duration::from_secs(2));
        let due = self.last_logged.is_none_or(|t| now.duration_since(t) >= Self::LOG_EVERY);
        if !due {
            self.unlogged += 1;
            return (None, pause);
        }
        self.last_logged = Some(now);
        let more = std::mem::take(&mut self.unlogged);
        let line = if more > 0 { format!("accept failed: {err} ({more} more since the last report)") } else { format!("accept failed: {err}") };
        (Some(line), pause)
    }
}

#[cfg(test)]
mod fuzz;

#[cfg(test)]
mod tests {
    mod proofs;
    use super::*;
    use crate::host::trust::HostConfig;

    #[test]
    fn a_polling_listener_stops_on_its_flag_without_a_connection() {
        // Nothing ever connects (as when its address went away): the stop flag alone ends it.
        let (c, _) = ctx(Some(true));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let h = thread::spawn(move || serve_until(l, c, Arc::new(|_| {}), Some(s2)));
        thread::sleep(LISTENER_POLL);
        stop.store(true, Ordering::SeqCst);
        let t = Instant::now();
        while !h.is_finished() && t.elapsed() < Duration::from_secs(3) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(h.is_finished(), "serve_until didn't return");
        assert!(h.join().unwrap().is_ok());
        // The listener was closed: its port is free again.
        assert!(TcpListener::bind(addr).is_ok());
    }

    #[test]
    fn accept_errors_are_rate_limited_and_back_off() {
        let mut e = AcceptErrors::default();
        let t0 = Instant::now();
        let (line, pause) = e.failed("boom", t0);
        assert_eq!(line.as_deref(), Some("accept failed: boom"));
        assert_eq!(pause, Duration::from_millis(100));
        // A persistent error: no more lines for 30 s, and the pause grows to 2 s.
        let mut pauses = Vec::new();
        for i in 1..100u64 {
            let (line, pause) = e.failed("boom", t0 + Duration::from_millis(100 * i));
            assert!(line.is_none());
            pauses.push(pause.as_millis());
        }
        assert_eq!(pauses[..6], [200, 400, 800, 1600, 2000, 2000]);
        let (line, _) = e.failed("boom", t0 + AcceptErrors::LOG_EVERY);
        assert_eq!(line.as_deref(), Some("accept failed: boom (99 more since the last report)"));
        // A successful accept resets the pause (not the log budget).
        e.ok();
        assert_eq!(e.failed("boom", t0 + AcceptErrors::LOG_EVERY + Duration::from_secs(1)), (None, Duration::from_millis(100)));
    }
    use crate::net::tests::{auth as viewer_auth, hello, TestUi};
    use crate::net::{ConnectError, Connection};

    /// Scripted PC user.
    struct Script {
        answer: Option<bool>,
        delay: Duration,
        asked: Mutex<Vec<PairRequest>>,
    }
    impl LocalConfirm for Script {
        fn confirm(&self, req: &PairRequest, cancel: Arc<AtomicBool>) -> bool {
            self.asked.lock().unwrap().push(req.clone());
            let end = Instant::now() + self.delay;
            while Instant::now() < end || self.answer.is_none() {
                if cancel.load(Ordering::SeqCst) {
                    return false;
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.answer.unwrap()
        }
    }

    /// Waits (generously) until the pairing prompt is up: the pairing is then pending for sure.
    fn until_prompted(s: &Script) {
        let end = Instant::now() + Duration::from_secs(30);
        while s.asked.lock().unwrap().is_empty() {
            assert!(Instant::now() < end, "the pairing never reached the prompt");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn ctx(answer: Option<bool>) -> (Arc<HostCtx>, Arc<Script>) {
        let s = Arc::new(Script { answer, delay: Duration::from_millis(50), asked: Mutex::new(vec![]) });
        let c = HostCtx::new(Identity::generate(), TrustStore::new(None, HostConfig::default()), s.clone());
        (Arc::new(c), s)
    }

    /// One connection of the real Rust viewer (`net::Connection`) against `accept`; the host
    /// answers ServerHello like the real host does and returns the outcome.
    fn run(ctx: &Arc<HostCtx>, a: &crate::net::Auth) -> (Result<Connection, ConnectError>, Result<(String, bool), Failure>) {
        run_with(ctx, a, &hello())
    }

    fn run_with(ctx: &Arc<HostCtx>, a: &crate::net::Auth, hello: &ClientMsg) -> (Result<Connection, ConnectError>, Result<(String, bool), Failure>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c2 = ctx.clone();
        let h = thread::spawn(move || {
            let (s, peer) = l.accept().unwrap();
            answer_hello(s, peer.ip(), &c2)
        });
        let r = Connection::connect(&addr.to_string(), a, hello);
        if let Ok(c) = &r {
            c.stop();
        }
        (r, h.join().unwrap())
    }

    fn answer_hello(s: TcpStream, peer: IpAddr, ctx: &HostCtx) -> Result<(String, bool), Failure> {
        accept(s, peer, ctx).map(|mut au| {
            assert_eq!((au.handshake_version, au.hello.version), (HFS_VERSION, 2));
            let cfg =
                crate::protocol::VideoConfig { width: 1920, height: 1080, codec: crate::protocol::Codec::H264, chroma: 0, color: 0, scale: 1.5 };
            let m = HostMsg::ServerHello { version: 2, host_name: "WIN-PC".into(), config: cfg };
            (&au.stream).write_all(&au.sealer.seal(&m.encode())).unwrap();
            // Keep the socket open until the viewer has read it.
            let _ = au.opener.read_record(&mut au.stream, &mut Vec::new());
            (au.viewer_name, au.paired_now)
        })
    }

    /// A connection for files goes through the same door as one for the screen (§15.1): whatever the host's state, both
    /// get the same answer, and are charged the same.
    #[test]
    fn a_connection_for_files_gets_in_where_one_for_the_screen_does() {
        type Setup = fn(&Arc<HostCtx>, &Identity);
        let states: [(&str, Setup, Result<(), Failure>); 7] = [
            ("paired", |c, v| c.trust.add("pc", &v.public()).unwrap(), Ok(())),
            ("not paired", |_, _| {}, Err(Failure::Rejected(AUTH_UNKNOWN_VIEWER))),
            ("LAN connections off", |c, v| (c.trust.add("pc", &v.public()).unwrap(), c.set_policy(false, false)).1, Err(Failure::Refused(ST_PAUSED))),
            ("a managed session runs", |c, v| (c.trust.add("pc", &v.public()).unwrap(), assert!(c.slot.reserve_managed())).1, Err(Failure::Busy)),
            // The host says so before the viewer's turn, and this one leaves then.
            ("pairing isn't open", |_, _| {}, Err(Failure::Error("viewer left after msg2 (read: failed to fill whole buffer)".into()))),
            ("the person here says no", |c, _| assert!(c.open_pairing(Duration::from_secs(60))), Err(Failure::Rejected(AUTH_DECLINED))),
            ("pairing", |c, _| assert!(c.open_pairing(Duration::from_secs(60))), Ok(())),
        ];
        let files = ClientMsg::FilesHello { version: 2, flags: 0, client_name: "PC".into() };
        for (state, setup, want) in states {
            for hello in [hello(), files.clone()] {
                let (ctx, _) = ctx(Some(state != "the person here says no"));
                let viewer = Identity::generate();
                setup(&ctx, &viewer);
                let asks = matches!(state, "pairing isn't open" | "the person here says no" | "pairing");
                let (r, out) = run_with(&ctx, &viewer_auth(&viewer, (!asks).then(|| ctx.identity.public()), TestUi::new(true)), &hello);
                assert_eq!((r.is_ok(), out.map(|_| ())), (want.is_ok(), want.clone()), "{state}: {hello:?}");
                let charged = ctx.backoff.lock().unwrap().blocked("127.0.0.1".parse().unwrap(), Instant::now()).is_some();
                assert_eq!(charged, want.as_ref().is_err_and(|e| e.charged()), "{state}: {hello:?}");
            }
        }
    }

    #[test]
    fn unexpected_viewer_messages_only_report_the_type() {
        let pt = ClientMsg::Text(crate::protocol::InputText::new("secret typed text".into()).unwrap()).encode();
        let tag = format!("message type 0x{:02x}", pt[0]);
        assert_eq!(Hello::decode(&pt).err().unwrap(), format!("expected ClientHello or FilesHello, got {tag}"));
        assert_eq!(pair_confirm(&pt).unwrap_err().to_string(), format!("expected PairConfirm, got {tag}"));
        assert!(pair_confirm(&[]).is_err());
    }

    #[test]
    fn only_a_hello_comes_first() {
        let first = |m: &ClientMsg| Hello::decode(&m.encode());
        assert!(!first(&hello()).unwrap().files_only);
        let f = first(&ClientMsg::FilesHello { version: 2, flags: 7, client_name: "PC".into() }).unwrap();
        assert!(f.files_only && (f.codec_caps, f.view_w, f.view_h) == (crate::protocol::CAP_FILES, 0, 0));
        assert!(first(&ClientMsg::ReleaseAll).is_err() && first(&ClientMsg::Folder(crate::protocol::FolderMsg::Open { request: 1, folder: 0, flags: 0 })).is_err());
        assert!(Hello::decode(&[]).is_err());
    }

    #[test]
    fn pairing_then_pinned_reconnect() {
        let (ctx, script) = ctx(Some(true));
        let viewer = Identity::generate();
        ctx.open_pairing(Duration::from_secs(120));
        let ui = TestUi::new(true);
        let (r, out) = run(&ctx, &viewer_auth(&viewer, None, ui.clone()));
        let c = r.unwrap();
        assert!(c.paired);
        assert_eq!(c.host_key, ctx.identity.public());
        assert_eq!((c.host_name.as_str(), c.config.width, c.config.scale), ("WIN-PC", 1920, 1.5));
        assert_eq!(out.unwrap(), ("test-pc".to_string(), true));
        // Both sides showed the same code and fingerprints.
        let asked = script.asked.lock().unwrap().clone();
        let shown = ui.shown.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].code, shown[0].code);
        assert_eq!(asked[0].viewer_fingerprint, viewer.fingerprint());
        assert_eq!(asked[0].host_fingerprint, shown[0].host_fingerprint);
        assert_eq!(asked[0].peer, "127.0.0.1");
        assert!(ctx.trust.is_paired(&viewer.public()));
        assert!(!ctx.window.is_open(Instant::now()), "a successful pairing closes the window");
        // Pinned reconnect: no prompt on either side, ClientHello pipelined after msg3.
        let ui2 = TestUi::new(true);
        let (r, out) = run(&ctx, &viewer_auth(&viewer, Some(ctx.identity.public()), ui2.clone()));
        assert!(!r.unwrap().paired);
        assert_eq!(out.unwrap(), ("test-pc".to_string(), false));
        assert!(ui2.shown.lock().unwrap().is_empty());
        assert_eq!(script.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn unknown_viewer_gets_auth_result_1_and_is_rate_limited() {
        let (ctx, _) = ctx(Some(true));
        let viewer = Identity::generate();
        let a = viewer_auth(&viewer, Some(ctx.identity.public()), TestUi::new(true));
        let (r, out) = run(&ctx, &a);
        assert!(r.err().unwrap().is_unknown_viewer());
        assert_eq!(out.err(), Some(Failure::Rejected(AUTH_UNKNOWN_VIEWER)));
        // Next attempt within the backoff: HostPreamble status 3 before any DH.
        let (r, out) = run(&ctx, &a);
        assert!(matches!(r.err(), Some(ConnectError::Refused { status: 3, .. })));
        assert_eq!(out.err(), Some(Failure::Refused(ST_RATE_LIMITED)));
        // Opening the pairing window clears the limiter.
        ctx.open_pairing(Duration::from_secs(1));
        ctx.window.close();
        let (_, out) = run(&ctx, &a);
        assert_eq!(out.err(), Some(Failure::Rejected(AUTH_UNKNOWN_VIEWER)));
    }

    #[test]
    fn pair_request_with_window_closed_gets_2() {
        let (ctx, _) = ctx(Some(true));
        let viewer = Identity::generate();
        // The real viewer doesn't even send the pair request when msg2 says closed; force it.
        let mut a = viewer_auth(&viewer, Some(ctx.identity.public()), TestUi::new(true));
        a.request_pairing = true;
        let (r, out) = run(&ctx, &a);
        assert!(matches!(r.err(), Some(ConnectError::HostPairingClosed)));
        // The viewer closed after msg2 without sending msg3: a charged failure on the host.
        assert!(matches!(out.err(), Some(Failure::Error(_))));
        // Raw: msg3 with the pair bit while the window is closed → AuthResult 2.
        let (ctx, _) = self::ctx(Some(true));
        assert_eq!(raw_pair_attempt(&ctx, viewer.clone()), Some(AUTH_PAIRING_CLOSED));
    }

    /// A hand-driven viewer up through msg3 with the pair request bit set.
    fn raw_pair_connection(ctx: &Arc<HostCtx>, viewer: Identity) -> (TcpStream, Established, thread::JoinHandle<Option<Failure>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c2 = ctx.clone();
        let h = thread::spawn(move || {
            let (s, p) = l.accept().unwrap();
            accept(s, p.ip(), &c2).err()
        });
        let mut s = TcpStream::connect(addr).unwrap();
        let mut v = ViewerHandshake::new(viewer.secret(), "raw", None, None);
        s.write_all(&v.first_flight()).unwrap();
        let mut pre = [0u8; HOST_PREAMBLE_LEN];
        s.read_exact(&mut pre).unwrap();
        let (ver, extra) = v.read_selection(&pre).unwrap();
        assert_eq!(ver, HFS_VERSION);
        s.write_all(&extra.unwrap()).unwrap();
        let m2 = read_msg2_frame(&mut s, ver).unwrap();
        v.read_msg2(&m2, ver).unwrap();
        s.write_all(&v.write_msg3(VIEWER_FLAG_PAIR_REQUEST)).unwrap();
        (s, v.finish(), h)
    }

    fn raw_pair_attempt(ctx: &Arc<HostCtx>, viewer: Identity) -> Option<u8> {
        let (mut s, est, h) = raw_pair_connection(ctx, viewer);
        let mut o = Opener::new(est.recv_key());
        let pt = o.read_record(&mut s, &mut Vec::new()).ok()?;
        let _ = h.join();
        match HostMsg::decode(pt).ok()? {
            HostMsg::AuthResult { code } => Some(code),
            _ => None,
        }
    }

    #[test]
    fn invalid_encrypted_confirmation_never_pins_the_viewer() {
        for vote in [vec![0x0a, 2], vec![0x0a, 1, 0]] {
            let (ctx, _) = ctx(Some(true)); // local approval alone cannot pair
            ctx.open_pairing(Duration::from_secs(120));
            let viewer = Identity::generate();
            let (mut s, est, host) = raw_pair_connection(&ctx, viewer.clone());
            let reveal = Opener::new(est.recv_key()).read_record(&mut s, &mut Vec::new()).unwrap();
            assert!(matches!(HostMsg::decode(reveal), Ok(HostMsg::PairReveal { .. })));
            s.write_all(&Sealer::new(est.send_key()).seal(&vote)).unwrap();
            s.shutdown(Shutdown::Write).unwrap();
            let failure = host.join().unwrap().unwrap();
            assert!(matches!(failure, Failure::Error(_)), "{failure}");
            assert!(!ctx.trust.is_paired(&viewer.public()));
        }
    }

    #[test]
    fn busy_while_another_pairing_runs() {
        let (ctx, _) = ctx(Some(true));
        ctx.open_pairing(Duration::from_secs(120));
        assert_eq!(ctx.window.claim(999, Instant::now()), Claim::Granted);
        assert_eq!(raw_pair_attempt(&ctx, Identity::generate()), Some(AUTH_BUSY));
        // Two devices at once: the window closes and the pairing in progress loses its slot;
        // the second device isn't charged (it may well be the real viewer).
        assert!(!ctx.window.is_open(Instant::now()) && !ctx.window.holds(999));
        assert!(ctx.backoff.lock().unwrap().blocked("127.0.0.1".parse().unwrap(), Instant::now()).is_none());
    }

    /// End to end: a second device asks while the first is waiting for the PC user. The second
    /// gets AuthResult 5, the first AuthResult 2; neither is charged, nothing is pinned.
    #[test]
    fn contention_stops_the_first_pairing_with_auth_result_2() {
        let (ctx, script) = ctx(None); // the PC user never answers
        ctx.open_pairing(Duration::from_secs(120));
        let first = Identity::generate();
        let (c1, f1) = (ctx.clone(), first.clone());
        let t1 = thread::spawn(move || run(&c1, &viewer_auth(&f1, None, TestUi::new(true))));
        let t = Instant::now();
        while script.asked.lock().unwrap().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(5), "first pairing never reached the prompt");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(raw_pair_attempt(&ctx, Identity::generate()), Some(AUTH_BUSY));
        let (r, out) = t1.join().unwrap();
        assert!(matches!(r, Err(ConnectError::Rejected(AUTH_PAIRING_CLOSED))), "{:?}", r.err());
        assert_eq!(out.err(), Some(Failure::PairingStopped));
        assert!(!ctx.trust.is_paired(&first.public()));
        assert!(!ctx.window.is_open(Instant::now()));
        assert!(ctx.backoff.lock().unwrap().blocked("127.0.0.1".parse().unwrap(), Instant::now()).is_none());
    }

    /// The same viewer asks to pair again while its earlier connection still holds the slot (it
    /// retried after a silent network drop): the new connection takes over; the stale one ends
    /// with AuthResult 2, uncharged; the window stays open, with no contention warning.
    #[test]
    fn the_same_viewer_retrying_replaces_its_stale_pairing() {
        let (ctx, script) = ctx(None); // the PC user never answers
        ctx.open_pairing(Duration::from_secs(120));
        let viewer = Identity::generate();
        let wait_asked = |n: usize| {
            let t = Instant::now();
            while script.asked.lock().unwrap().len() < n {
                assert!(t.elapsed() < Duration::from_secs(5), "pairing {n} never reached the prompt");
                thread::sleep(Duration::from_millis(10));
            }
        };
        let (c1, v1) = (ctx.clone(), viewer.clone());
        let stale = thread::spawn(move || run(&c1, &viewer_auth(&v1, None, TestUi::new(true))));
        wait_asked(1);
        let (c2, v2) = (ctx.clone(), viewer.clone());
        let retry = thread::spawn(move || run(&c2, &viewer_auth(&v2, None, TestUi::new(true))));
        let (r, out) = stale.join().unwrap();
        assert!(matches!(r, Err(ConnectError::Rejected(AUTH_PAIRING_CLOSED))), "{:?}", r.err());
        assert_eq!(out.err(), Some(Failure::PairingStopped));
        wait_asked(2);
        assert!(ctx.window.is_open(Instant::now()), "not contention: the window stays open");
        assert!(ctx.backoff.lock().unwrap().blocked("127.0.0.1".parse().unwrap(), Instant::now()).is_none());
        // A different device would still contest the retry.
        assert_eq!(raw_pair_attempt(&ctx, Identity::generate()), Some(AUTH_BUSY));
        let (r, _) = retry.join().unwrap();
        assert!(matches!(r, Err(ConnectError::Rejected(AUTH_PAIRING_CLOSED))), "{:?}", r.err());
    }

    /// "Stop Pairing" while both users are still deciding: the viewer gets AuthResult 2 and is
    /// not charged, nothing is pinned, the dialog closes.
    #[test]
    fn closing_the_window_stops_a_pairing_in_progress() {
        let (ctx, script) = ctx(None); // the PC user never answers
        ctx.open_pairing(Duration::from_secs(120));
        let (c2, s2) = (ctx.clone(), script.clone());
        let closer = thread::spawn(move || {
            until_prompted(&s2);
            c2.close_pairing();
        });
        let viewer = Identity::generate();
        let (r, out) = run(&ctx, &viewer_auth(&viewer, None, TestUi::new(true)));
        closer.join().unwrap();
        assert!(matches!(r, Err(ConnectError::Rejected(AUTH_PAIRING_CLOSED))), "{:?}", r.err());
        assert_eq!(out.err(), Some(Failure::PairingStopped));
        assert!(!ctx.trust.is_paired(&viewer.public()));
        assert_eq!(script.asked.lock().unwrap().len(), 1);
        assert!(ctx.backoff.lock().unwrap().blocked("127.0.0.1".parse().unwrap(), Instant::now()).is_none());
    }

    #[test]
    fn declined_on_this_pc_gets_3() {
        let (ctx, _) = ctx(Some(false));
        ctx.open_pairing(Duration::from_secs(120));
        let viewer = Identity::generate();
        let ui = TestUi::new(true);
        let (r, out) = run(&ctx, &viewer_auth(&viewer, None, ui.clone()));
        assert!(r.is_err());
        assert_eq!(out.err(), Some(Failure::Rejected(AUTH_DECLINED)));
        assert!(!ctx.trust.is_paired(&viewer.public()));
        assert!(ctx.window.is_open(Instant::now()), "a failed pairing leaves the window open");
    }

    /// host.json can't be saved: the viewer is told no, the pairing slot is freed and the window
    /// stays closed (the commit closed it before the save); re-opening it lets the next attempt
    /// reach the PC prompt again, not AUTH_BUSY.
    #[test]
    fn save_failure_frees_the_pairing_slot() {
        let blocker = std::env::temp_dir().join(format!("glide-host-savefail-{}-{:?}", std::process::id(), thread::current().id()));
        std::fs::write(&blocker, b"a file, not a folder").unwrap();
        let s = Arc::new(Script { answer: Some(true), delay: Duration::from_millis(50), asked: Mutex::new(vec![]) });
        let trust = TrustStore::new(Some(blocker.join("host.json")), HostConfig::default());
        let ctx = Arc::new(HostCtx::new(Identity::generate(), trust, s.clone()));
        ctx.open_pairing(Duration::from_secs(120));
        let viewer = Identity::generate();
        let (r, out) = run(&ctx, &viewer_auth(&viewer, None, TestUi::new(true)));
        assert!(r.is_err());
        assert_eq!(out.err(), Some(Failure::Rejected(AUTH_DECLINED)));
        assert!(!ctx.window.is_open(Instant::now()), "the commit closed the window; a failed save doesn't re-open it");
        assert_eq!(ctx.window.claim(12345, Instant::now()), Claim::Closed);
        ctx.open_pairing(Duration::from_secs(120));
        assert_eq!(ctx.window.claim(12345, Instant::now()), Claim::Granted, "the pairing slot stayed held");
        ctx.window.release(12345, false);
        // A second attempt (past the failure backoff) reaches the PC prompt again, not AUTH_BUSY.
        *ctx.backoff.lock().unwrap() = Backoff::default();
        let (_, out) = run(&ctx, &viewer_auth(&Identity::generate(), None, TestUi::new(true)));
        assert_eq!(out.err(), Some(Failure::Rejected(AUTH_DECLINED)));
        assert_eq!(s.asked.lock().unwrap().len(), 2);
        let _ = std::fs::remove_file(&blocker);
    }

    #[test]
    fn declined_on_viewer_closes_dialog() {
        let (ctx, script) = ctx(None); // the PC user never answers
        ctx.open_pairing(Duration::from_secs(120));
        let viewer = Identity::generate();
        let (r, out) = run(&ctx, &viewer_auth(&viewer, None, TestUi::new(false)));
        assert!(r.is_err());
        assert_eq!(out.err(), Some(Failure::ViewerDeclined));
        // The dialog has its own thread, which may start only after the viewer has already declined.
        until_prompted(&script);
        assert_eq!(script.asked.lock().unwrap().len(), 1);
        assert!(!ctx.trust.is_paired(&viewer.public()));
    }

    #[test]
    fn pairing_times_out_with_4() {
        let s = Arc::new(Script { answer: None, delay: Duration::ZERO, asked: Mutex::new(vec![]) });
        let mut c = HostCtx::new(Identity::generate(), TrustStore::new(None, HostConfig::default()), s);
        c.confirm_timeout = Duration::from_millis(400);
        let ctx = Arc::new(c);
        ctx.open_pairing(Duration::from_secs(120));
        let (r, out) = run(&ctx, &viewer_auth(&Identity::generate(), None, TestUi::new(true)));
        assert!(r.is_err());
        assert_eq!(out.err(), Some(Failure::Rejected(AUTH_TIMEOUT)));
    }

    #[test]
    fn preauth_log_budget() {
        let t0 = Instant::now();
        let (a, b) = (IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2]));
        let mut lb = LogBudget::new(Duration::from_secs(60), 3, 5);
        let logged = (0..10).filter(|_| lb.admit(a, t0).0).count();
        assert_eq!(logged, 3, "per address");
        assert_eq!((0..10).filter(|_| lb.admit(b, t0).0).count(), 2, "total");
        assert_eq!(lb.flush(t0 + Duration::from_secs(59)), None, "window not over");
        // The next line after the window carries the summary, and a fresh budget.
        let (ok, summary) = lb.admit(b, t0 + Duration::from_secs(60));
        assert!(ok);
        assert_eq!(summary.as_deref(), Some("15 more log lines about unauthenticated connections suppressed (60 s window): 8 from 10.0.0.2, 7 from 10.0.0.1"));
        assert_eq!(lb.flush(t0 + Duration::from_secs(200)), None, "nothing suppressed: no summary");
        // Tracking is bounded; the rest is lumped together.
        let mut lb = LogBudget::new(Duration::from_secs(60), 0, 0);
        for i in 0..100u8 {
            lb.admit(IpAddr::from([10, 1, 0, i]), t0);
        }
        assert!(lb.logged.is_empty(), "refused lines don't create entries");
        let s = lb.flush(t0 + Duration::from_secs(60)).unwrap();
        assert!(s.starts_with("100 more") && s.ends_with("96 from other addresses"), "{s}");
        // With the total spent, new addresses don't grow the per-address map.
        let mut lb = LogBudget::new(Duration::from_secs(60), 6, 2);
        for i in 0..1000u16 {
            lb.admit(IpAddr::from([0xfd00, 0, 0, 0, 0, 0, 0, i]), t0);
        }
        assert_eq!(lb.logged.len(), 2);
        assert!(lb.suppressed.len() <= 64);
        // The security-event budget is separate and says what it counted.
        let (ctx, _) = ctx(Some(true));
        let p = IpAddr::from([10, 2, 0, 1]);
        for _ in 0..40 {
            ctx.log_budget.lock().unwrap().admit(p, t0);
        }
        let mut ev = ctx.event_budget.lock().unwrap();
        assert!(ev.admit(p, t0).0, "routine lines don't spend the event budget");
        for _ in 0..10 {
            ev.admit(p, t0);
        }
        let s = ev.flush(t0 + Duration::from_secs(60)).unwrap();
        assert!(s.starts_with("5 more unknown-viewer and pairing-request log lines suppressed"), "{s}");
    }

    /// Sends ClientPreamble + msg1 with ephemeral `e` and reads until the host closes.
    fn low_order_attempt(addr: std::net::SocketAddr, e: &[u8; 32]) -> Vec<u8> {
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(&[SESSION.client_preamble().to_vec(), crate::handshake::frame(e)].concat()).unwrap();
        let mut got = Vec::new();
        let _ = c.read_to_end(&mut got);
        got
    }

    #[test]
    fn low_order_ephemeral_is_a_charged_error() {
        for (i, e) in crate::handshake::low_order_points().iter().enumerate() {
            let (ctx, _) = ctx(Some(true));
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let c2 = ctx.clone();
            let h = thread::spawn(move || {
                let (s, peer) = l.accept().unwrap();
                accept(s, peer.ip(), &c2).err()
            });
            assert!(low_order_attempt(addr, e).is_empty(), "point {i}: no msg2");
            let f = h.join().expect("accept must not panic").expect("must fail");
            assert!(matches!(&f, Failure::Error(m) if m.contains("invalid public key")), "point {i}: {f}");
            assert!(f.charged());
            assert!(ctx.backoff.lock().unwrap().blocked(IpAddr::from([127, 0, 0, 1]), Instant::now()).is_some(), "point {i}: charged");
        }
    }

    #[test]
    fn low_order_ephemerals_never_use_up_the_preauth_slots() {
        let (ctx, _) = ctx(Some(true));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c2 = ctx.clone();
        thread::spawn(move || serve(l, c2, Arc::new(|_| {})));
        let points = crate::handshake::low_order_points();
        for i in 0..MAX_PREAUTH_CONNECTIONS + 4 {
            // Forget the charge so every attempt reaches the DH (the rate limiter isn't under test).
            *ctx.backoff.lock().unwrap() = Backoff::default();
            low_order_attempt(addr, &points[i % points.len()]);
        }
        *ctx.backoff.lock().unwrap() = Backoff::default();
        // An honest viewer still gets msg2 (a leaked slot would close it at once: "too many handshakes").
        assert!(honest_viewer_eventually_gets_msg2(addr, &ctx), "listener blocked after low-order handshakes");
    }

    /// Opens a connection to `addr` and reads the HostPreamble it gets within `wait`, if any.
    fn preamble_within(c: &mut TcpStream, wait: Duration) -> Option<[u8; crate::handshake::HOST_PREAMBLE_LEN]> {
        c.set_read_timeout(Some(wait)).unwrap();
        let mut b = [0u8; crate::handshake::HOST_PREAMBLE_LEN];
        c.read_exact(&mut b).ok().map(|_| b)
    }

    fn honest_viewer_gets_msg2(addr: std::net::SocketAddr) -> bool {
        let viewer = Identity::generate();
        let mut c = TcpStream::connect(addr).unwrap();
        let mut v = crate::handshake::ViewerHandshake::new(viewer.secret(), "t", None, None);
        crate::net::read_host_key(&mut c, &mut v, Instant::now() + Duration::from_secs(10)).is_ok_and(|(_, info)| info.version == HFS_VERSION)
    }

    /// Like `honest_viewer_gets_msg2`, retried (with the backoff forgotten) until slots given back
    /// on another thread are free again, within a generous deadline.
    fn honest_viewer_eventually_gets_msg2(addr: std::net::SocketAddr, ctx: &HostCtx) -> bool {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            *ctx.backoff.lock().unwrap() = Backoff::default();
            if honest_viewer_gets_msg2(addr) {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn rate_limited_address_is_refused_without_taking_slots() {
        let (ctx, _) = ctx(Some(true));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c2 = ctx.clone();
        thread::spawn(move || serve(l, c2, Arc::new(|_| {})));
        let local = IpAddr::from([127, 0, 0, 1]);
        for _ in 0..6 {
            ctx.backoff.lock().unwrap().failed(local, Instant::now()); // blocked for 32 s
        }
        // Silent connections from the blocked address, all held open: each is answered status 3
        // at once (it doesn't wait for the first flight; past MAX_REFUSING it is just closed) and
        // none holds a handshake slot. Each one's answer or close is awaited before the block
        // ends: one still unaccepted then would be served unblocked and take one of the
        // address's slots.
        let mut held = vec![];
        for i in 0..MAX_PREAUTH_CONNECTIONS + 4 {
            let mut c = TcpStream::connect(addr).unwrap();
            if i < 8 {
                // Status 3 at all proves it didn't take a slot (a slot waits for the first flight,
                // which never comes, and then closes without a preamble); "promptly" = well before
                // that first-flight deadline.
                let t = Instant::now();
                assert_eq!(preamble_within(&mut c, Duration::from_secs(10)), Some(host_preamble(VERSION, ST_RATE_LIMITED)), "conn {i}");
                assert!(t.elapsed() < FIRST_FLIGHT_TIMEOUT, "conn {i}: answered promptly ({:?})", t.elapsed());
            } else {
                c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut b = [0u8; crate::handshake::HOST_PREAMBLE_LEN];
                let r = c.read(&mut b);
                let timed_out = matches!(&r, Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut));
                assert!(!timed_out, "conn {i}: neither answered nor closed");
                if let Ok(n) = r {
                    assert!(n == 0 || b[..n] == host_preamble(VERSION, ST_RATE_LIMITED)[..n], "conn {i}: only status 3 or a close");
                }
            }
            held.push(c);
        }
        // The block ends: the next viewer from that address gets msg2 while all of those are open.
        *ctx.backoff.lock().unwrap() = Backoff::default();
        assert!(honest_viewer_gets_msg2(addr), "blocked connections must not hold slots");
        drop(held);
    }

    #[test]
    fn one_address_holds_at_most_four_slots() {
        check_address_slots(false);
    }

    #[test]
    fn waiting_for_hfs_msg1_still_holds_each_slot() {
        check_address_slots(true);
    }

    fn check_address_slots(after_selection: bool) {
        let (ctx, _) = ctx(Some(true));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c2 = ctx.clone();
        thread::spawn(move || serve(l, c2, Arc::new(|_| {})));
        // The accept loop takes slots in connection order, on its own thread: by the time it gets
        // to the fifth connection the four before it hold their slots (no sleep needed).
        let mut held: Vec<TcpStream> = (0..MAX_PREAUTH_PER_ADDRESS).map(|_| TcpStream::connect(addr).unwrap()).collect();
        if after_selection {
            // Leave all four peers waiting for the second viewer flight.
            for s in &mut held {
                let mut v = ViewerHandshake::new(Identity::generate().secret(), "pending", None, None);
                s.write_all(&v.first_flight()).unwrap();
                assert_eq!(preamble_within(s, PREAUTH_TIMEOUT), Some(host_preamble(HFS_VERSION, ST_OK)));
            }
        }
        // The fifth is refused a slot: closed without a HostPreamble even though it sends a valid
        // first flight (with a slot it would get a selection).
        let mut c = TcpStream::connect(addr).unwrap();
        let viewer = Identity::generate();
        let mut v = crate::handshake::ViewerHandshake::new(viewer.secret(), "t", None, None);
        let _ = c.write_all(&v.first_flight()); // may already be closed
        c.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let mut got = vec![];
        let r = c.read_to_end(&mut got);
        assert!(got.is_empty(), "the fifth connection got {} bytes: it held a slot", got.len());
        assert!(r.is_ok() || r.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::WouldBlock && e.kind() != std::io::ErrorKind::TimedOut), "{r:?}");
        drop(held);
        // Their slots come back once those connections end.
        assert!(honest_viewer_eventually_gets_msg2(addr, &ctx));
    }

    /// Link-local IPv6 shares fe80::/64 across the whole LAN, so its handshake slots are per
    /// address, not per /64: one device holding its four slots doesn't shut out a neighbour.
    #[test]
    fn preauth_slots_link_local_per_address() {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let a: IpAddr = "fe80::1".parse().unwrap();
        let held: Vec<PreauthSlot> = (0..MAX_PREAUTH_PER_ADDRESS).map(|_| PreauthSlot::take(&slots, a, false).unwrap()).collect();
        assert!(PreauthSlot::take(&slots, a, false).is_err());
        let neighbour = PreauthSlot::take(&slots, "fe80::2".parse().unwrap(), false);
        assert!(neighbour.is_ok(), "a neighbour on the link still gets a slot");
        drop((held, neighbour));
        assert_eq!(slots.lock().unwrap().total, 0);
    }

    /// Strangers that hold every slot don't keep this computer from finding out whether it answers.
    #[test]
    fn preauth_slots_of_this_computer() {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let held: Vec<PreauthSlot> = (0..MAX_PREAUTH_CONNECTIONS as u8).map(|n| PreauthSlot::take(&slots, IpAddr::from([10, 0, n, 1]), false).unwrap()).collect();
        assert!(PreauthSlot::take(&slots, IpAddr::from([10, 0, 99, 1]), false).is_err());
        let here = IpAddr::from([10, 0, 0, 7]);
        let own: Vec<PreauthSlot> = (0..MAX_PREAUTH_PER_ADDRESS).map(|_| PreauthSlot::take(&slots, here, true).unwrap()).collect();
        assert!(PreauthSlot::take(&slots, here, true).is_err(), "but not without end");
        drop((held, own));
        let g = slots.lock().unwrap();
        assert_eq!((g.total, g.own, g.per_key.len()), (0, 0, 0));
        drop(g);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let _c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, a) = l.accept().unwrap();
        assert!(is_own(&s, a.ip()) && !is_own(&s, IpAddr::from([10, 0, 0, 1])));
    }

    #[test]
    fn preauth_slots_total_and_per_address() {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let a = IpAddr::from([10, 0, 0, 1]);
        let mut held: Vec<PreauthSlot> = (0..MAX_PREAUTH_PER_ADDRESS).map(|_| PreauthSlot::take(&slots, a, false).unwrap()).collect();
        assert_eq!(PreauthSlot::take(&slots, a, false).err(), Some("too many handshakes from this address"));
        // IPv4-mapped is the same address; an IPv6 /64 is one address.
        let mapped: IpAddr = "::ffff:10.0.0.1".parse().unwrap();
        assert!(PreauthSlot::take(&slots, mapped, false).is_err());
        let v6: Vec<IpAddr> = ["2001:db8::1", "2001:db8::2:3", "2001:db8::ffff", "2001:db8::4", "2001:db8::5"].iter().map(|s| s.parse().unwrap()).collect();
        for ip in &v6[..4] {
            held.push(PreauthSlot::take(&slots, *ip, false).unwrap());
        }
        assert!(PreauthSlot::take(&slots, v6[4], false).is_err(), "one /64");
        // Tailscale IPv6 (fd7a:115c:a1e0::/48): every tailnet node is in one /64, so slots are per
        // address there (one busy node can't take its peers' slots).
        let ts: IpAddr = "fd7a:115c:a1e0::1".parse().unwrap();
        for _ in 0..MAX_PREAUTH_PER_ADDRESS {
            held.push(PreauthSlot::take(&slots, ts, false).unwrap());
        }
        assert!(PreauthSlot::take(&slots, ts, false).is_err());
        held.push(PreauthSlot::take(&slots, "fd7a:115c:a1e0::2".parse().unwrap(), false).expect("another tailnet node"));
        // Fill the rest from distinct addresses.
        let mut i = 2u8;
        while held.len() < MAX_PREAUTH_CONNECTIONS {
            held.push(PreauthSlot::take(&slots, IpAddr::from([10, 0, 0, i]), false).unwrap());
            i += 1;
        }
        assert_eq!(PreauthSlot::take(&slots, IpAddr::from([10, 0, 1, 1]), false).err(), Some("too many handshakes in progress"));
        held.pop();
        assert!(PreauthSlot::take(&slots, IpAddr::from([10, 0, 1, 1]), false).is_ok());
        held.clear();
        let g = slots.lock().unwrap();
        assert_eq!(g.total, 0);
        assert!(g.per_key.is_empty(), "no entries left behind");
    }

    #[test]
    fn silent_peer_gives_its_slot_back_after_the_first_flight_deadline() {
        let (ctx, _) = ctx(Some(true));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c2 = ctx.clone();
        let h = thread::spawn(move || {
            let (s, p) = l.accept().unwrap();
            accept(s, p.ip(), &c2).err().unwrap()
        });
        let t = Instant::now();
        let mut c = TcpStream::connect(addr).unwrap();
        // Measure the close seen by the viewer, before the host's half-second drain.
        c.set_read_timeout(Some(PREAUTH_TIMEOUT)).unwrap();
        assert_eq!(c.read(&mut [0]).unwrap(), 0);
        let e = t.elapsed();
        drop(c);
        let f = h.join().unwrap();
        assert!(matches!(f, Failure::Error(_)), "{f:?}");
        assert!(f.charged());
        assert!(ctx.backoff.lock().unwrap().blocked(addr.ip(), t + e).is_some());
        assert!(e >= Duration::from_millis(2250) && e < PREAUTH_TIMEOUT - Duration::from_millis(500), "{e:?}");
    }

    #[test]
    fn org_turning_pairing_off_cancels_a_pending_pairing() {
        let (ctx, script) = ctx(None); // the PC user never answers
        ctx.open_pairing(Duration::from_secs(120));
        let (c2, s2) = (ctx.clone(), script.clone());
        let t = thread::spawn(move || {
            until_prompted(&s2);
            c2.set_policy(true, false);
        });
        let viewer = Identity::generate();
        let (r, out) = run(&ctx, &viewer_auth(&viewer, None, TestUi::new(true)));
        t.join().unwrap();
        assert!(r.is_err());
        assert_eq!(out.err(), Some(Failure::PairingStopped), "a host-stopped pairing isn't charged");
        assert!(!Failure::PairingStopped.charged());
        assert!(!ctx.trust.is_paired(&viewer.public()), "no trust after the org turned pairing off");
    }

    fn start_auth(ctx: &Arc<HostCtx>) -> (TcpStream, thread::JoinHandle<Result<Authed, Failure>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let c = ctx.clone();
        let host = thread::spawn(move || {
            let (stream, peer) = l.accept().unwrap();
            accept(stream, peer.ip(), &c)
        });
        (s, host)
    }

    fn select_hfs(s: &mut TcpStream, v: &mut ViewerHandshake) -> Vec<u8> {
        s.write_all(&v.first_flight()).unwrap();
        let mut selection = [0; HOST_PREAMBLE_LEN];
        s.read_exact(&mut selection).unwrap();
        let (version, extra) = v.read_selection(&selection).unwrap();
        assert_eq!(version, HFS_VERSION);
        extra.unwrap()
    }

    #[test]
    fn old_viewer_reaches_a_new_host_and_keeps_its_pin() {
        let (ctx, _) = ctx(None);
        let viewer = Identity::generate();
        ctx.trust.add("old", &viewer.public()).unwrap();
        let (mut s, host) = start_auth(&ctx);
        let mut v = ViewerHandshake::legacy(viewer.secret(), "old", None, None);
        s.write_all(&v.first_flight()).unwrap();
        let mut selection = [0; HOST_PREAMBLE_LEN];
        s.read_exact(&mut selection).unwrap();
        assert_eq!(selection, host_preamble(VERSION, ST_OK));
        let m2 = read_msg2_frame(&mut s, VERSION).unwrap();
        assert_eq!(v.read_msg2(&m2, VERSION).unwrap().0, ctx.identity.public());
        let mut out = v.write_msg3(0);
        out.extend(Sealer::new(v.finish().send_key()).seal(&hello().encode()));
        s.write_all(&out).unwrap();
        let a = host.join().unwrap().unwrap();
        assert_eq!((a.handshake_version, a.hello.version), (VERSION, 2));
        assert_eq!(a.viewer_key, viewer.public());
    }

    #[test]
    fn pause_or_lan_off_after_selection_closes_without_a_second_preamble_or_charge() {
        static STOPPED: AtomicBool = AtomicBool::new(false);
        for stop in [false, true] {
            let (mut ctx, _) = ctx(None);
            Arc::get_mut(&mut ctx).unwrap().stopped = || STOPPED.load(Ordering::SeqCst);
            let (mut s, host) = start_auth(&ctx);
            let mut v = ViewerHandshake::new(Identity::generate().secret(), "viewer", None, None);
            let mut msg1 = select_hfs(&mut s, &mut v);
            if stop {
                STOPPED.store(true, Ordering::SeqCst);
            } else {
                ctx.set_policy(false, false);
            }
            // A bad real e would be charged if DH ran before the policy recheck.
            msg1[2..34].fill(0);
            s.write_all(&msg1).unwrap();
            assert_eq!(s.read(&mut [0]).unwrap(), 0);
            drop(s);
            let f = host.join().unwrap().err().unwrap();
            assert_eq!(f, Failure::PausedAfterSelection);
            assert!(!f.charged());
            assert!(ctx.backoff.lock().unwrap().blocked(IpAddr::from([127, 0, 0, 1]), Instant::now()).is_none());
        }
    }

    #[test]
    fn pairing_flag_and_rtt_start_at_msg2_after_the_extra_round_trip() {
        for was_open in [true, false] {
            let (ctx, _) = ctx(None);
            let viewer = Identity::generate();
            ctx.trust.add("paired", &viewer.public()).unwrap();
            if was_open {
                assert!(ctx.open_pairing(Duration::from_secs(30)));
            }
            let (mut s, host) = start_auth(&ctx);
            let mut v = ViewerHandshake::new(viewer.secret(), "viewer", None, None);
            let msg1 = select_hfs(&mut s, &mut v);
            if was_open {
                ctx.close_pairing();
            } else {
                assert!(ctx.open_pairing(Duration::from_secs(30)));
            }
            thread::sleep(Duration::from_millis(100));
            let after_wait = Instant::now();
            // Split the length itself, then cross an Away stream-fragment boundary.
            for chunk in [&msg1[..1], &msg1[1..1164], &msg1[1164..]] {
                s.write_all(chunk).unwrap();
            }
            let m2 = read_msg2_frame(&mut s, HFS_VERSION).unwrap();
            let (key, info) = v.read_msg2(&m2, HFS_VERSION).unwrap();
            assert_eq!(key, ctx.identity.public());
            assert_eq!(info.pairing_open(), !was_open);
            let mut out = v.write_msg3(0);
            out.extend(Sealer::new(v.finish().send_key()).seal(&hello().encode()));
            s.write_all(&out).unwrap();
            let a = host.join().unwrap().unwrap();
            assert_eq!((a.handshake_version, a.hello.version), (HFS_VERSION, 2));
            assert!(a.rtt <= after_wait.elapsed().as_micros() as u64, "RTT included the wait for hybrid msg1");
        }
    }

    #[test]
    fn stalled_or_truncated_hfs_msg1_is_charged() {
        for disconnect in [true, false] {
            let (mut ctx, _) = ctx(None);
            Arc::get_mut(&mut ctx).unwrap().preauth_timeout = Duration::from_millis(500);
            let (mut s, host) = start_auth(&ctx);
            let mut v = ViewerHandshake::new(Identity::generate().secret(), "viewer", None, None);
            let msg1 = select_hfs(&mut s, &mut v);
            s.write_all(&msg1[..10]).unwrap();
            if disconnect {
                s.shutdown(Shutdown::Write).unwrap();
            }
            let start = Instant::now();
            assert_eq!(s.read(&mut [0]).unwrap(), 0);
            assert!(start.elapsed() < Duration::from_secs(2));
            drop(s);
            let f = host.join().unwrap().err().unwrap();
            assert!(matches!(&f, Failure::Error(why) if why.contains("XXhfs msg1")), "{f}");
            assert!(f.charged());
            assert!(ctx.backoff.lock().unwrap().blocked(IpAddr::from([127, 0, 0, 1]), Instant::now()).is_some());
        }
    }

    #[test]
    fn preauth_deadline_and_bad_peers() {
        let (c, _) = ctx(Some(true));
        let mut c = Arc::try_unwrap(c).ok().unwrap();
        c.preauth_timeout = Duration::from_millis(300);
        let ctx = Arc::new(c);
        let attempt = |bytes: &[u8]| -> (Failure, Vec<u8>) {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let c2 = ctx.clone();
            let h = thread::spawn(move || {
                let (s, p) = l.accept().unwrap();
                accept(s, p.ip(), &c2).err().unwrap()
            });
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(bytes).unwrap();
            let f = h.join().unwrap();
            let mut got = vec![];
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = s.read_to_end(&mut got);
            *ctx.backoff.lock().unwrap() = Backoff::default();
            (f, got)
        };
        // Silent peer: closed at the deadline.
        let t = Instant::now();
        let (f, _) = attempt(b"GLD2");
        assert!(matches!(f, Failure::Error(_)), "{f:?}");
        assert!(t.elapsed() < Duration::from_secs(2));
        // Not Glide.
        let (f, _) = attempt(b"GET / HTTP/1.1\r\n\r\n");
        assert!(matches!(f, Failure::Error(ref e) if e.contains("bad magic")), "{f:?}");
        // v1 viewer gets the 70-byte v1 answer.
        let mut v1 = b"GLD1".to_vec();
        v1.resize(V1_CLIENT_HS_LEN, 0);
        let (f, got) = attempt(&v1);
        assert_eq!(f, Failure::V1Viewer);
        assert_eq!(got, v1_rejection().to_vec());
        // Oversized handshake frame.
        let mut big = client_preamble().to_vec();
        big.extend_from_slice(&2000u16.to_le_bytes());
        let (f, _) = attempt(&big);
        assert!(matches!(f, Failure::Error(ref e) if e.contains("too large")), "{f:?}");
        // Malformed version ranges close without a status or selection.
        for (max, min) in [(2u16, 3u16), (3, 0)] {
            let mut flight = ViewerHandshake::new(Identity::generate().secret(), "x", None, None).first_flight();
            flight[4..6].copy_from_slice(&max.to_le_bytes());
            flight[6..8].copy_from_slice(&min.to_le_bytes());
            let (f, got) = attempt(&flight);
            assert!(matches!(f, Failure::Error(_)) && got.is_empty());
        }
        // Unsupported version range → status 1.
        let mut p = client_preamble();
        p[4..6].copy_from_slice(&4u16.to_le_bytes());
        p[6..8].copy_from_slice(&4u16.to_le_bytes());
        let mut v = ViewerHandshake::new(Identity::generate().secret(), "x", None, None);
        let ff = v.first_flight();
        let mut flight = p.to_vec();
        flight.extend_from_slice(&ff[CLIENT_PREAMBLE_LEN..]);
        let (f, got) = attempt(&flight);
        assert_eq!(f, Failure::Refused(ST_UNSUPPORTED_VERSION));
        assert_eq!(&got[..], &host_preamble(HFS_VERSION, ST_UNSUPPORTED_VERSION));
    }

    /// The host side reproduces the Python reference transcript (docs/test-vectors.json): with
    /// the transcript's fixed keys and nonces, `HostHandshake` (which `accept` drives) writes
    /// exactly the host flights, and the auth-phase records `accept` writes match byte for byte.
    #[test]
    fn host_flights_match_reference_transcript() {
        use crate::util::{hex, unhex};
        use x25519_dalek::StaticSecret;
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/test-vectors.json");
        let doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let sk = |h: &str| StaticSecret::from(<[u8; 32]>::try_from(unhex(h)).unwrap());
        for s in doc["sessions"].as_array().unwrap() {
            let g = |k: &str| s[k].as_str().unwrap().to_string();
            let flights = s["flights"].as_array().unwrap();
            let f1 = unhex(flights[0]["bytes"].as_str().unwrap());
            let n_h: [u8; 32] = unhex(&g("host_nonce")).try_into().unwrap();
            let mut h = HostHandshake::read_first(
                sk(doc["host_static"].as_str().unwrap()),
                &f1[..CLIENT_PREAMBLE_LEN],
                &f1[CLIENT_PREAMBLE_LEN + 2..],
                Some(sk(&g("host_ephemeral"))),
                Some(n_h),
            )
            .unwrap();
            let f2 = h.write_msg2(s["host_flags"].as_u64().unwrap() as u8).unwrap();
            assert_eq!(hex(&f2), flights[1]["bytes"].as_str().unwrap());
            let f3 = unhex(flights[2]["bytes"].as_str().unwrap());
            let n = u16::from_le_bytes([f3[0], f3[1]]) as usize;
            let (_, info) = h.read_msg3(&f3[2..2 + n]).unwrap();
            assert_eq!(info.name, g("viewer_name"));
            let est = h.finish();
            assert_eq!(hex(est.send_key()), g("s2c_key"));
            let mut sealer = Sealer::new(est.send_key());
            // Host records in order: what our encoders produce for the decoded plaintexts.
            for r in s["records"].as_array().unwrap().iter().filter(|r| r["dir"] == "s2c") {
                let pt = unhex(r["plaintext"].as_str().unwrap());
                let m = HostMsg::decode(pt.clone()).unwrap();
                assert_eq!(m.encode(), pt, "host encoder");
                assert_eq!(hex(&sealer.seal(&pt)), r["record"].as_str().unwrap());
            }
            if info.pair_request() {
                assert_eq!(g("sas"), sas_text(sas_code(&est.handshake_hash, &info.nonce, &n_h)));
            }
        }
    }

    // ---------------------------------------------------------------- managed sessions (grants)

    fn grant_for(session_id: &str, key: [u8; 32]) -> Grant {
        Grant {
            session_id: session_id.into(),
            viewer_key: key,
            viewer_name: "Viewer PC".into(),
            user: crate::cloud::api::User { id: "usr_1".into(), email: "ada@example.com".into(), name: "Ada".into(), groups: None },
            permissions: crate::cloud::Permissions { control: false, ..Default::default() },
            expires: Instant::now() + Duration::from_secs(60),
        }
    }

    /// The real viewer through two relay bridges (fake relay in between) against `accept_relay`.
    fn run_relay(ctx: &Arc<HostCtx>, session_id: &str, a: &crate::net::Auth) -> (Result<Connection, ConnectError>, Result<Option<Grant>, Failure>) {
        use crate::cloud::bridge;
        use crate::cloud::transport::{fake::pair, WebSocket, WsMsg};
        let (viewer_ws, host_ws) = pair();
        host_ws.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap(); // to the viewer
        viewer_ws.send(WsMsg::Text(r#"{"type":"peer_joined"}"#.into())).unwrap(); // to the host
        let (c2, sid) = (ctx.clone(), session_id.to_string());
        let h = thread::spawn(move || {
            let (stream, b) = bridge::open(host_ws, &|| {}).unwrap();
            let r = accept_relay(stream, &sid, &c2).map(|mut au| {
                assert_eq!((au.handshake_version, au.hello.version), (HFS_VERSION, 2));
                let cfg = crate::protocol::VideoConfig { width: 1280, height: 720, codec: crate::protocol::Codec::H264, chroma: 0, color: 0, scale: 1.0 };
                let m = HostMsg::ServerHello { version: 2, host_name: "WIN-PC".into(), config: cfg };
                (&au.stream).write_all(&au.sealer.seal(&m.encode())).unwrap();
                let _ = au.opener.read_record(&mut au.stream, &mut Vec::new());
                au.grant
            });
            b.close();
            r
        });
        let (stream, b) = bridge::open(viewer_ws, &|| {}).unwrap();
        let r = Connection::from_stream(stream, a, &hello());
        if let Ok(c) = &r {
            c.stop();
        }
        let out = h.join().unwrap();
        b.close();
        (r, out)
    }

    #[test]
    fn granted_viewer_is_accepted_once_without_pairing_and_never_persisted() {
        let (ctx, script) = ctx(Some(true));
        let viewer = Identity::generate();
        ctx.grants.insert(grant_for("ses_1", viewer.public()), Instant::now());
        let mut a = viewer_auth(&viewer, Some(ctx.identity.public()), TestUi::new(true));
        a.target = crate::cloud::relay_target("ses_1");
        let (r, out) = run_relay(&ctx, "ses_1", &a);
        let c = r.unwrap();
        assert!(!c.paired, "no pairing");
        assert_eq!(c.host_key, ctx.identity.public());
        let g = out.unwrap().expect("admitted by grant");
        assert_eq!((g.user.email.as_str(), g.permissions.control), ("ada@example.com", false));
        assert!(script.asked.lock().unwrap().is_empty(), "nobody was asked");
        assert!(!ctx.trust.is_paired(&viewer.public()), "never written to the paired viewers");
        assert!(ctx.trust.list().is_empty());
        assert!(ctx.grants.is_empty(), "the grant is used up");
        // Single use: the same session again is refused as an unknown viewer.
        let (r, out) = run_relay(&ctx, "ses_1", &a);
        assert!(r.err().unwrap().is_unknown_viewer());
        assert_eq!(out.err(), Some(Failure::Rejected(AUTH_UNKNOWN_VIEWER)));
        // Relay failures are not charged to the inbound rate limiter.
        assert!(ctx.backoff.lock().unwrap().blocked("127.0.0.1".parse().unwrap(), Instant::now()).is_none());
    }

    /// Relay sessions have their own admission (the single-use grant): LAN failures charged to
    /// 127.0.0.1 by any local process never refuse a managed session, and the relay never
    /// clears or adds to the LAN limiter.
    #[test]
    fn relay_sessions_ignore_the_lan_rate_limiter() {
        let (ctx, _) = ctx(Some(true));
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        for _ in 0..5 {
            ctx.backoff.lock().unwrap().failed(local, Instant::now());
        }
        assert!(ctx.backoff.lock().unwrap().blocked(local, Instant::now()).is_some());
        let viewer = Identity::generate();
        ctx.grants.insert(grant_for("ses_rl", viewer.public()), Instant::now());
        let mut a = viewer_auth(&viewer, Some(ctx.identity.public()), TestUi::new(true));
        a.target = crate::cloud::relay_target("ses_rl");
        let (r, out) = run_relay(&ctx, "ses_rl", &a);
        assert!(r.is_ok(), "{:?}", r.err());
        assert!(out.unwrap().is_some(), "admitted by grant despite the LAN backoff on 127.0.0.1");
        // The LAN limiter is untouched: a LAN viewer from 127.0.0.1 is still refused.
        assert!(ctx.backoff.lock().unwrap().blocked(local, Instant::now()).is_some());
        let lan = Identity::generate();
        ctx.trust.add("lan", &lan.public()).unwrap();
        let (r, out) = run(&ctx, &viewer_auth(&lan, Some(ctx.identity.public()), TestUi::new(true)));
        assert!(r.is_err());
        assert_eq!(out.err(), Some(Failure::Refused(ST_RATE_LIMITED)));
    }

    /// LAN mode turned off after the listener accepted a connection: the handshake is answered
    /// "paused" before any DH, never authenticated, and not charged.
    #[test]
    fn lan_off_refuses_in_flight_lan_handshakes() {
        let (ctx, _) = ctx(Some(true));
        let lan = Identity::generate();
        ctx.trust.add("lan", &lan.public()).unwrap();
        ctx.set_policy(false, false);
        let (r, out) = run(&ctx, &viewer_auth(&lan, Some(ctx.identity.public()), TestUi::new(true)));
        assert!(r.is_err());
        assert_eq!(out.err(), Some(Failure::Refused(ST_PAUSED)));
        assert!(ctx.backoff.lock().unwrap().blocked("127.0.0.1".parse().unwrap(), Instant::now()).is_none(), "not charged");
        ctx.set_policy(true, true);
        let (r, out) = run(&ctx, &viewer_auth(&lan, Some(ctx.identity.public()), TestUi::new(true)));
        assert!(r.is_ok() && out.is_ok());
    }

    /// While a managed session holds or reserved the session slot, a paired LAN viewer is
    /// answered busy (AuthResult 5) and not charged; afterwards it gets in again.
    #[test]
    fn lan_viewer_is_busy_while_a_managed_session_runs() {
        let (ctx, _) = ctx(Some(true));
        let lan = Identity::generate();
        ctx.trust.add("lan", &lan.public()).unwrap();
        assert!(ctx.slot.reserve_managed());
        let (r, out) = run(&ctx, &viewer_auth(&lan, Some(ctx.identity.public()), TestUi::new(true)));
        assert!(matches!(r, Err(ConnectError::Rejected(AUTH_BUSY))), "{:?}", r.err());
        assert_eq!(out.err(), Some(Failure::Busy));
        assert!(ctx.backoff.lock().unwrap().blocked("127.0.0.1".parse().unwrap(), Instant::now()).is_none(), "not charged");
        ctx.slot.release_managed();
        let (r, out) = run(&ctx, &viewer_auth(&lan, Some(ctx.identity.public()), TestUi::new(true)));
        assert!(r.is_ok() && out.is_ok());
    }

    #[test]
    fn relay_refuses_other_keys_paired_keys_and_pairing() {
        let (ctx, _) = ctx(Some(true));
        let granted = Identity::generate();
        let other = Identity::generate();
        // A key paired over the LAN doesn't get in through the relay without a grant.
        ctx.trust.add("lan", &other.public()).unwrap();
        ctx.grants.insert(grant_for("ses_2", granted.public()), Instant::now());
        let mut a = viewer_auth(&other, Some(ctx.identity.public()), TestUi::new(true));
        a.target = crate::cloud::relay_target("ses_2");
        let (r, out) = run_relay(&ctx, "ses_2", &a);
        assert!(r.err().unwrap().is_unknown_viewer());
        assert_eq!(out.err(), Some(Failure::Rejected(AUTH_UNKNOWN_VIEWER)));
        assert!(ctx.grants.is_empty(), "a wrong key uses the grant up");
        // A grant for another session doesn't help.
        ctx.grants.insert(grant_for("ses_3", granted.public()), Instant::now());
        let mut a = viewer_auth(&granted, Some(ctx.identity.public()), TestUi::new(true));
        a.target = crate::cloud::relay_target("ses_4");
        let (r, _) = run_relay(&ctx, "ses_4", &a);
        assert!(r.err().unwrap().is_unknown_viewer());
        // An unpinned viewer asking to pair over the relay: the window reads closed even if open.
        ctx.open_pairing(Duration::from_secs(60));
        let a = viewer_auth(&granted, None, TestUi::new(true));
        let (r, _) = run_relay(&ctx, "ses_3", &a);
        assert!(matches!(r.err().unwrap(), ConnectError::HostPairingClosed));
    }

    #[test]
    fn org_settings_gate_pairing_and_lan() {
        let (ctx, _) = ctx(Some(true));
        assert!(ctx.open_pairing(Duration::from_secs(60)));
        ctx.set_policy(true, false);
        assert!(!ctx.window.is_open(Instant::now()), "turning pairing off closes the window");
        assert!(!ctx.open_pairing(Duration::from_secs(60)));
        assert!(!ctx.window.is_open(Instant::now()));
        ctx.set_policy(false, true);
        assert!(!ctx.local_pairing_allowed(), "no LAN, no LAN pairing");
        assert!(!ctx.lan_allowed());
        // serve() stops listening once LAN mode is off (woken by a connection).
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c2 = ctx.clone();
        let h = thread::spawn(move || serve(l, c2, Arc::new(|_| {})));
        let _wake = TcpStream::connect(addr).unwrap();
        assert!(h.join().unwrap().is_ok());
        assert!(TcpStream::connect(addr).is_err(), "no longer listening");
        ctx.set_policy(true, true);
        assert!(ctx.open_pairing(Duration::from_secs(60)));
    }
}

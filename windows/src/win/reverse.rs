//! Reverse connect in the Glide app (the rules: `crate::reverse`).
//!
//! - **App** (`start`): a thread that listens on the viewer's port (7420) while `reverse::listen_port`
//!   says so, admits a Mac that dials in (`peers::admit`: `allowed_peers`, back-off) and picks the
//!   saved computer. Then, as `reverse::Calls` answers:
//!   - **Ask** (the default): check the Mac's key against the computer's pin and hang up
//!     (`net::check_host_key`, on a thread of its own, one call at a time), then show "<computer>
//!     wants to connect" from the tray icon (`Side::ask`). A click opens the computer's window
//!     (`clicked`). A key that doesn't match counts against the peer's address.
//!   - **Open** ("Open automatically when this computer calls"): start `Glide.exe --session ID
//!     --incoming` and hand it the accepted socket (`WSADuplicateSocketW` for that process, the
//!     description on its stdin). Then it stays off the port: the session window listens itself
//!     (both mode) until it closes.
//!   - **Ignore**: asked about this computer a moment ago; hang up.
//! - **Session** (`incoming`): takes the socket and runs the handshake against the computer's
//!   pinned key before the window opens. A failure ends the process with `reverse::EXIT_*`, which
//!   the app counts against the peer's address.

use crate::net::{Auth, ConnectError, Connection, PairPrompt, PairingUi};
use crate::peers::{self, Admission, Backoff};
use crate::protocol::ClientMsg;
use crate::reverse::{self as rc, Answer, Caller, Calls};
use std::io::{BufRead, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::windows::io::{AsRawSocket, FromRawSocket, RawSocket};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Networking::WinSock::{WSADuplicateSocketW, WSAGetLastError, WSASocketW, WSAStartup, FROM_PROTOCOL_INFO, SOCKET, WSADATA, WSAPROTOCOL_INFOW, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED};

/// How often the listener re-reads the config and the open windows.
const RECHECK: Duration = Duration::from_secs(2);
/// After the port couldn't be bound, try again this often.
const BIND_RETRY: Duration = Duration::from_secs(10);
/// Accept poll interval.
const POLL: Duration = Duration::from_millis(100);

/// What the listener needs from the app (`win::glide_app`).
pub struct Side {
    pub exe: PathBuf,
    /// Ids of the session windows open or starting.
    pub open: fn() -> Vec<String>,
    /// Reserve a session before spawn (true), or release it (false). Refuse during a switch.
    pub launched: fn(&str, bool) -> bool,
    pub quitting: fn() -> bool,
    /// Listening on a port the app's start-up firewall check didn't cover (reverse connect was
    /// turned on, or the port changed, while Glide ran): check Windows Firewall again.
    pub listening: fn(u16),
    /// A notification from the tray icon (title, text).
    pub warn: fn(&str, &str),
    /// "<computer> wants to connect" from the tray icon (id, name); a click calls `clicked`.
    pub ask: fn(&str, &str),
    /// Re-reads the managed policy and the organization's cached settings, before each
    /// decision to listen (`win::managed::lan_allowed` then reflects them).
    pub policy: fn(),
}

/// The calls asked about (any thread: the listener, the UI thread's clicks and Connects).
static CALLS: std::sync::LazyLock<Mutex<Calls>> = std::sync::LazyLock::new(Mutex::default);
/// A key check runs (one at a time; a call that comes meanwhile is hung up on).
static CHECKING: AtomicBool = AtomicBool::new(false);

fn calls() -> MutexGuard<'static, Calls> {
    CALLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The user opened saved computer `id`'s window: its next call asks again.
pub fn opened(id: &str) {
    calls().opened(id);
}

/// The "wants to connect" notification was clicked: the computer to open, while its offer lasts.
pub fn clicked() -> Option<String> {
    calls().clicked(Instant::now())
}

/// Starts the app's listener thread.
pub fn start(side: Side) {
    let spawned = std::thread::Builder::new().name("glide-reverse-connect".into()).spawn(move || run(side));
    if let Err(e) = spawned {
        crate::viewer_log!("reverse connect: no listener thread: {e}");
    }
}

fn config() -> crate::config::Config {
    crate::config::Store::open(crate::config::config_dir()).0.config
}

fn run(side: Side) {
    let backoff = Arc::new(Mutex::new(Backoff::default()));
    let mut bound: Option<(u16, TcpListener)> = None;
    // The port that couldn't be bound, and when to try again.
    let mut problem: Option<(u16, Instant)> = None;
    let mut cfg = config();
    // The port the firewall was checked for: the app's own check at start covers this one.
    let mut announced = crate::connections::uses_reverse_connect(&cfg).then_some(cfg.listen_port);
    let mut checked = Instant::now();
    let mut want: Option<u16> = None;
    let mut first = true;
    loop {
        if (side.quitting)() {
            // A failed handover resumes the same app. Release the port now and
            // keep the worker available until either it resumes or the app exits.
            bound = None;
            first = true;
            std::thread::sleep(POLL);
            continue;
        }
        if first || checked.elapsed() >= RECHECK {
            first = false;
            cfg = config();
            checked = Instant::now();
            (side.policy)();
            want = rc::listen_port(&cfg, super::managed::lan_allowed(), &(side.open)());
        }
        match (want, bound.as_ref().map(|(p, _)| *p)) {
            (None, Some(p)) => {
                crate::viewer_log!("reverse connect: stopped listening on port {p}");
                bound = None;
            }
            (Some(w), Some(p)) if w != p => {
                crate::viewer_log!("reverse connect: the port changed to {w}");
                bound = None;
                problem = None;
            }
            (Some(w), None) if problem.is_none_or(|(p, at)| p != w || at.elapsed() >= BIND_RETRY) => match bind(w) {
                Ok(l) => {
                    let names: Vec<String> = rc::callers(&cfg).into_iter().map(|c| c.name).collect();
                    crate::viewer_log!("reverse connect: listening on port {w} for {}", names.join(", "));
                    bound = Some((w, l));
                    problem = None;
                    if announced != Some(w) {
                        announced = Some(w);
                        (side.listening)(w);
                    }
                }
                Err(e) => {
                    if problem.is_none_or(|(p, _)| p != w) {
                        crate::viewer_log!("reverse connect: can't listen on port {w}: {e}; trying again every {} s", BIND_RETRY.as_secs());
                        let names: Vec<String> = rc::callers(&cfg).into_iter().map(|c| c.name).collect();
                        let what = if e.kind() == std::io::ErrorKind::AddrInUse { format!("Another program uses TCP port {w}") } else { format!("Glide can't listen on TCP port {w} ({e})") };
                        (side.warn)("A computer can't connect to this PC", &format!("{what}, so {} can't connect to this PC. Glide keeps trying.", names.join(", ")));
                    }
                    problem = Some((w, Instant::now()));
                }
            },
            _ => {}
        }
        let Some((_, listener)) = bound.as_ref() else {
            std::thread::sleep(POLL * 5);
            continue;
        };
        match listener.accept() {
            Ok((stream, peer)) => {
                let started = answer(&side, &cfg, &backoff, stream, peer.ip());
                if started {
                    // The new session window listens from now on: let go of the port at once.
                    want = None;
                    checked = Instant::now();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(POLL),
            Err(e) => {
                crate::viewer_log!("reverse connect: accept: {e}");
                std::thread::sleep(POLL);
            }
        }
    }
}

fn bind(port: u16) -> std::io::Result<TcpListener> {
    let l = crate::net::bind_listener(port)?;
    l.set_nonblocking(true)?;
    Ok(l)
}

/// A Mac dialed in: admit it, then ask (or, if the computer is set to, start its session with the
/// socket). Returns whether a session was started.
fn answer(side: &Side, cfg: &crate::config::Config, backoff: &Arc<Mutex<Backoff>>, stream: TcpStream, peer: IpAddr) -> bool {
    let ip = peers::canonical(peer);
    let callers = rc::callers(cfg);
    let Some(caller) = rc::pick(&callers, cfg.active_connection.as_deref(), ip, resolve).cloned() else { return false };
    let weight = match peers::admit(&cfg.allowed_peers, ip, true, &backoff.lock().unwrap(), Instant::now()) {
        Admission::Admit => 1,
        Admission::Roaming => peers::ROAMING_FAILURE_WEIGHT,
        Admission::Refuse(r) => {
            crate::viewer_log!("reverse connect: {}", r.describe(ip));
            return false; // dropping the stream closes it
        }
    };
    let exact = peers::is_pinned_address(&cfg.allowed_peers, ip);
    match calls().answer(&caller, Instant::now()) {
        Answer::Open => {}
        Answer::Ask => {
            ask(side, cfg, backoff, caller, stream, Peer { ip, exact, weight });
            return false;
        }
        Answer::Ignore => {
            crate::viewer_log!("reverse connect: {ip} called again for {}; already asked, hanging up", caller.name);
            return false;
        }
    }
    crate::viewer_log!("reverse connect: {ip} connected; opening a window for {} ({}), as set for it", caller.name, caller.id);
    if !(side.launched)(&caller.id, true) {
        return false;
    }
    match hand_over(&side.exe, &caller, &stream) {
        Ok(mut child) => {
            let (launched, backoff, id) = (side.launched, backoff.clone(), caller.id.clone());
            let waiter = std::thread::Builder::new().name("glide-reverse-session".into()).spawn(move || {
                // Keep our descriptor until the session has its own (it says so on stdout, or
                // exits), then read the rest of its output so it never blocks writing.
                if let Some(out) = child.stdout.take() {
                    let mut out = std::io::BufReader::new(out);
                    let mut ack = String::new();
                    let _ = out.read_line(&mut ack);
                    drop(stream);
                    let _ = std::io::copy(&mut out, &mut std::io::sink());
                } else {
                    drop(stream);
                }
                let code = child.wait().ok().and_then(|s| s.code());
                match code.and_then(|c| u8::try_from(c).ok()) {
                    Some(rc::EXIT_REFUSED) => {
                        let d = backoff.lock().unwrap().failed_in(ip, exact, Instant::now(), weight);
                        crate::viewer_log!("reverse connect: the connection from {ip} failed; ignoring {ip} for {} s", d.as_secs());
                    }
                    Some(rc::EXIT_NEUTRAL) => crate::viewer_log!("reverse connect: the connection from {ip} ended before a session"),
                    Some(0) => backoff.lock().unwrap().succeeded_in(ip, exact),
                    _ => crate::viewer_log!("reverse connect: viewer (process {}) exited: {}; see viewer.log", child.id(), crate::viewer_log::exit_reason(code)),
                }
                launched(&id, false);
            });
            if let Err(e) = waiter {
                crate::viewer_log!("reverse connect: {e}");
            }
            true
        }
        Err(e) => {
            (side.launched)(&caller.id, false);
            crate::viewer_log!("reverse connect: can't open a window for {}: {e}", caller.name);
            false
        }
    }
}

/// Who called, for the back-off (`peers::Backoff::failed_in`).
#[derive(Clone, Copy)]
struct Peer {
    ip: IpAddr,
    exact: bool,
    weight: u32,
}

/// Check the calling Mac's key and hang up; if it is the computer's Mac, ask with a notification.
fn ask(side: &Side, cfg: &crate::config::Config, backoff: &Arc<Mutex<Backoff>>, caller: Caller, stream: TcpStream, peer: Peer) {
    let pinned = crate::connections::get(cfg, &caller.id).and_then(|s| s.pairing(cfg)).and_then(|p| p.key_bytes());
    let Some(pinned) = pinned else { return };
    if CHECKING.swap(true, Ordering::SeqCst) {
        crate::viewer_log!("reverse connect: {} called while another call is checked; hanging up", peer.ip);
        return;
    }
    let roaming = !peers::is_allowed(&cfg.allowed_peers, peer.ip);
    let (backoff, notify) = (backoff.clone(), side.ask);
    let check = move || {
        let _ = stream.set_nonblocking(false);
        let r = crate::net::check_host_key(stream, pinned, crate::net::HANDSHAKE_TIMEOUT);
        CHECKING.store(false, Ordering::SeqCst);
        let ip = peer.ip;
        match r {
            Ok(()) if calls().ask(&caller.id, Instant::now()) => {
                crate::viewer_log!("reverse connect: {ip} ({}) wants to connect; asking", caller.name);
                notify(&caller.id, &caller.name);
            }
            Ok(()) => crate::viewer_log!("reverse connect: {ip} ({}) called again; already asked", caller.name),
            Err(e) => {
                if let crate::net::ConnectError::HostKeyChanged { .. } = e {
                    crate::viewer_log!("reverse connect: {ip} isn't the Mac paired as {}", caller.name);
                }
                match peers::classify(&e, roaming) {
                    peers::Outcome::Failure => {
                        let d = backoff.lock().unwrap().failed_in(ip, peer.exact, Instant::now(), peer.weight);
                        crate::viewer_log!("reverse connect: the call from {ip} failed: {e}; ignoring {ip} for {} s", d.as_secs());
                    }
                    peers::Outcome::Neutral => crate::viewer_log!("reverse connect: the call from {ip} ended: {e}"),
                }
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("glide-reverse-ask".into()).spawn(check) {
        CHECKING.store(false, Ordering::SeqCst);
        crate::viewer_log!("reverse connect: {e}");
    }
}

/// The address's IPs (for `reverse::pick`, only with several computers).
fn resolve(host: &str) -> Vec<IpAddr> {
    (host, 0u16).to_socket_addrs().map(|a| a.map(|a| a.ip()).collect()).unwrap_or_default()
}

/// Starts `Glide.exe --session ID --incoming` and gives it `stream`.
fn hand_over(exe: &std::path::Path, caller: &Caller, stream: &TcpStream) -> Result<std::process::Child, String> {
    let mut cmd = Command::new(exe);
    cmd.args([crate::app_args::SESSION_FLAG, caller.id.as_str(), rc::INCOMING_FLAG]);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    super::console::no_parent_console(&mut cmd);
    if let Some(d) = exe.parent() {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn().map_err(|e| format!("can't start {}: {e}", exe.display()))?;
    let sent = duplicate_for(stream, child.id()).and_then(|line| {
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        stdin.write_all(line.as_bytes()).map_err(|e| e.to_string())
        // dropped: the session reads to the end of the line
    });
    if let Err(e) = sent {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    Ok(child)
}

/// `WSADuplicateSocketW` for process `pid`: the line `reverse::encode_socket` makes of it.
fn duplicate_for(stream: &TcpStream, pid: u32) -> Result<String, String> {
    let mut info = WSAPROTOCOL_INFOW::default();
    let r = unsafe { WSADuplicateSocketW(SOCKET(stream.as_raw_socket() as usize), pid, &mut info) };
    if r != 0 {
        return Err(format!("WSADuplicateSocket failed ({:?})", unsafe { WSAGetLastError() }));
    }
    // SAFETY: a plain C struct (integers and arrays), read as bytes.
    let bytes = unsafe { std::slice::from_raw_parts((&info as *const WSAPROTOCOL_INFOW).cast::<u8>(), std::mem::size_of::<WSAPROTOCOL_INFOW>()) };
    Ok(rc::encode_socket(bytes))
}

/// Session side: the socket the app duplicated for this process, from stdin.
fn take_socket() -> Result<TcpStream, String> {
    let mut line = String::new();
    std::io::stdin().lock().take(16 * 1024).read_line(&mut line).map_err(|e| format!("reading stdin: {e}"))?;
    let n = std::mem::size_of::<WSAPROTOCOL_INFOW>();
    let bytes = rc::decode_socket(&line, n).ok_or("no socket from Glide on stdin")?;
    let mut info = WSAPROTOCOL_INFOW::default();
    // SAFETY: exactly size_of::<WSAPROTOCOL_INFOW>() bytes into a plain C struct.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (&mut info as *mut WSAPROTOCOL_INFOW).cast::<u8>(), n) };
    unsafe {
        // std starts Winsock on its first socket call; this one comes first. Counted, so harmless.
        let mut data = WSADATA::default();
        let r = WSAStartup(0x0202, &mut data);
        if r != 0 {
            return Err(format!("WSAStartup failed ({r})"));
        }
        let s = WSASocketW(FROM_PROTOCOL_INFO, FROM_PROTOCOL_INFO, FROM_PROTOCOL_INFO, Some(&info), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT).map_err(|e| format!("WSASocket: {e}"))?;
        let stream = TcpStream::from_raw_socket(s.0 as RawSocket);
        // The app may close its descriptor now.
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{}", rc::SOCKET_TAKEN);
        let _ = out.flush();
        Ok(stream)
    }
}

/// No pairing from here: only a Mac whose key is pinned gets a window this way.
struct NoPairing;

impl PairingUi for NoPairing {
    fn confirm(&self, _: &PairPrompt) -> bool {
        false
    }
}

/// What an `--incoming` session needs for its handshake.
pub struct Incoming<'a> {
    pub identity: &'a crate::identity::Identity,
    pub name: String,
    pub pin_target: &'a str,
    pub pinned: Option<[u8; 32]>,
    pub allowed_peers: &'a [String],
    pub hello: ClientMsg,
}

/// `--session ID --incoming`: take the app's socket and authenticate the Mac on it. Err: the exit
/// code to end the process with (`reverse::EXIT_*`), without a window.
pub fn incoming(i: Incoming) -> Result<(Connection, IpAddr), ExitCode> {
    let stream = take_socket().map_err(|e| {
        crate::viewer_log!("reverse connect: {e}");
        ExitCode::from(rc::EXIT_NEUTRAL)
    })?;
    let ip = match stream.peer_addr() {
        Ok(a) => peers::canonical(a.ip()),
        Err(e) => {
            crate::viewer_log!("reverse connect: the Mac's connection is gone: {e}");
            return Err(ExitCode::from(rc::EXIT_NEUTRAL));
        }
    };
    if i.pinned.is_none() {
        crate::viewer_log!("reverse connect: {ip} connected, but {} isn't paired; pair from its window (Connect)", i.pin_target);
        return Err(ExitCode::from(rc::EXIT_NEUTRAL));
    }
    if !super::managed::lan_allowed() {
        crate::viewer_log!("reverse connect: LAN connections are turned off by your organization");
        return Err(ExitCode::from(rc::EXIT_NEUTRAL));
    }
    let roaming = !peers::is_allowed(i.allowed_peers, ip);
    let _ = stream.set_nonblocking(false);
    let auth = Auth {
        kind: crate::net::SessionKind::Ordinary,
        identity: i.identity.clone(),
        name: i.name,
        target: i.pin_target.to_string(),
        pinned: i.pinned,
        known: Default::default(),
        request_pairing: false,
        pairing: Arc::new(NoPairing),
        inbound_pairing: Arc::new(|| false),
    };
    crate::viewer_log!("reverse connect: {ip} connected to this PC");
    match Connection::from_stream_timeout(stream, &auth, &i.hello, crate::net::HANDSHAKE_TIMEOUT, &|| {}, Some(ip)) {
        Ok(conn) => Ok((conn, ip)),
        Err(e) => {
            crate::viewer_log!("reverse connect: the connection from {ip} failed: {e}");
            let code = rc::exit_code(peers::classify(&e, roaming));
            if let ConnectError::HostKeyChanged { .. } = e {
                crate::viewer_log!("reverse connect: {ip} isn't the Mac paired as {}", i.pin_target);
            }
            Err(ExitCode::from(code))
        }
    }
}

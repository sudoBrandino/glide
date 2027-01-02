//! The host agent: `Glide.exe --host-agent` (what `glide-host.exe` forwards to) — lets another
//! computer (a Mac running Glide) control this PC (docs/WINDOWS_HOST.md).
//!
//! The Glide app starts it while "Allow this computer to be controlled" is on, and restarts it if
//! it exits. It has no window, tray icon or dialog: its status goes to the app, and the app shows
//! its pairing and managed-session prompts (`host::agent_link`). One agent per user session.
//!
//! Usage: Glide.exe --host-agent [--port N] [--bind ADDR] [--pair] [--name NAME] [--bitrate KBPS] [--test-mode]
//!        Glide.exe --host-agent --paired | --unpair NAME|KEY | --identity | --firewall-status | --version
//! Listens on TCP 7421 (7422 on Linux). Console commands while running from a terminal: `pair`, `stop` (close
//! the pairing window), `paired`, `unpair NAME|KEY`, `quit`; while a pairing is waiting and Glide
//! isn't running, type the 6-digit code shown on the Mac (or `no`).
//!
//! Started by the app (or from the Startup folder) it logs to %LOCALAPPDATA%\Glide\host.log.
//! Run from a terminal it attaches to the terminal's console, so the printing flags and the
//! console commands still work there (`win::console`).

use crate::host::auth::{serve_until, Authed, HostCtx, LocalConfirm, PairRequest};
#[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
use crate::host::person::Person;
use crate::host::stream::{run_test_session, SessionSlot};
use crate::host::trust::{config_dir, load_or_create_identity, HostConfig, TrustStore, CONFIG_FILE, PAIRING_WINDOW};
use crate::host::updates::HostUpdates;
use crate::host::{log, DEFAULT_PORT};
use std::io::BufRead;
use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(not(windows))]
const USAGE: &str = "usage: glide --host-agent [options]

Lets another computer running Glide see and control this one while this runs.

  --port N          TCP port to listen on (default 7422; host.json \"port\")
  --bind ADDR       address to listen on (default all: 0.0.0.0 and [::]; host.json \"bind\")
  --tailscale-only  listen only on this computer's Tailscale IP(s) (host.json \"tailscaleOnly\")
  --no-tailscale    disable Tailscale-first status/display preference for this run
  --tailscale-status print local Tailscale status and discovered peers, then exit
  --pair            open the pairing window for 2 minutes at start (also: type `pair`)
  --name NAME       name shown on the other computer (default: this one's name; host.json \"name\")
  --bitrate KBPS    fixed video bitrate (default: automatic, ~30 Mbps at 1440p)
  --test-mode       handshake and ServerHello only: no screen capture, no input (diagnostics)
  --paired          list paired computers and exit
  --unpair NAME|KEY remove a paired computer (by name or 64-hex key) and exit
  --identity        print this computer's key fingerprint and exit
  --version         print the version and exit

Files: ~/.config/glide/host.json (paired computers, port) and this computer's key next to it, readable
only by you. GLIDE_CONFIG_DIR overrides the folder.
Commands while running from a terminal: pair, stop, paired, unpair NAME|KEY, status, tailscale, end,
quit.";

#[cfg(windows)]
const USAGE: &str = "usage: Glide.exe --host-agent [options]   (also: glide-host.exe [options])

Lets another computer running Glide see and control this PC. The Glide app runs this for you while
Settings → This computer → \"Allow this computer to be controlled\" is on.

  --port N          TCP port to listen on (default 7421; host.json \"port\")
  --bind ADDR       address to listen on (default all: 0.0.0.0 and [::]; host.json \"bind\")
  --tailscale-only  listen only on this PC's Tailscale IP(s) (host.json \"tailscaleOnly\")
  --no-tailscale    disable Tailscale-first status/display preference for this run
  --tailscale-status print local Tailscale status and the computers found there, then exit
  --firewall-status print whether Windows Firewall lets others reach this exe on its port
                    (allow=N block=N public=0|1 custom=0|1 and a summary), then exit
  --setup           ignored (Settings → This computer in the Glide app)
  --pair            open the pairing window for 2 minutes at start (also: type `pair`)
  --name NAME       name shown on the other computer (default: this one's; host.json \"name\")
  --bitrate KBPS    fixed video bitrate (default: automatic, ~30 Mbps at 1440p)
  --test-mode       handshake and ServerHello only: no screen capture, no input (diagnostics)
  --allow-elevated  run even as administrator (paired computers could then control elevated
                    windows)
  --paired          list paired computers and exit
  --unpair NAME|KEY remove a paired computer (by name or 64-hex key) and exit
  --identity        print this PC's key fingerprint and exit
  --version         print the version and exit

Files: %APPDATA%\\Glide\\host.json (paired viewers, port), %APPDATA%\\Glide\\host-identity.dpapi
(this PC's key, DPAPI-protected). GLIDE_CONFIG_DIR overrides the folder.
Pairing prompts and status: the Glide app (Settings → This computer).
Console commands while running from a terminal: pair, stop, paired, unpair NAME|KEY, status,
tailscale, end, quit. The terminal doesn't wait for glide-host: to type commands, start it with
`start /wait glide-host.exe` (cmd) or `Start-Process -Wait -NoNewWindow glide-host.exe`
(PowerShell), and stop it with `quit` (Ctrl+C is left to the terminal).";

#[derive(Debug, Default, PartialEq)]
struct Args {
    port: Option<u16>,
    bind: Option<String>,
    tailscale_only: bool,
    no_tailscale: bool,
    tailscale_status: bool,
    firewall_status: bool,
    setup: bool,
    pair: bool,
    name: Option<String>,
    bitrate: Option<u32>,
    test_mode: bool,
    allow_elevated: bool,
    paired: bool,
    unpair: Option<String>,
    identity: bool,
    version: bool,
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = argv.iter();
    while let Some(s) = it.next() {
        let mut val = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} needs a value"));
        match s.as_str() {
            "--port" => a.port = Some(val("--port")?.parse().map_err(|_| "bad --port".to_string())?),
            "--bind" => a.bind = Some(val("--bind")?),
            "--tailscale-only" => a.tailscale_only = true,
            "--no-tailscale" => a.no_tailscale = true,
            "--tailscale-status" => a.tailscale_status = true,
            "--firewall-status" => a.firewall_status = true,
            "--setup" => a.setup = true,
            "--pair" => a.pair = true,
            "--name" => a.name = Some(val("--name")?),
            "--bitrate" => a.bitrate = Some(val("--bitrate")?.parse().map_err(|_| "bad --bitrate".to_string())?),
            "--test-mode" => a.test_mode = true,
            "--allow-elevated" => a.allow_elevated = true,
            "--paired" => a.paired = true,
            "--unpair" => a.unpair = Some(val("--unpair")?),
            "--identity" => a.identity = true,
            "--version" | "-V" => a.version = true,
            "--help" | "-h" | "/?" => return Err(String::new()),
            x => return Err(format!("unknown argument {x}")),
        }
    }
    if a.tailscale_only && a.no_tailscale {
        return Err("--tailscale-only and --no-tailscale cannot be combined".into());
    }
    if a.tailscale_only && a.bind.is_some() {
        return Err("--tailscale-only and --bind cannot be combined".into());
    }
    Ok(a)
}

/// Pairing confirmation on the console: the user types the code the other computer shows (or "no").
#[derive(Default)]
struct ConsoleConfirm {
    /// The waiting pairing: (its claim number `PairRequest::seq`, code, answer channel).
    pending: Mutex<Option<(u64, String, mpsc::Sender<bool>)>>,
    /// No console to type on (started from Explorer, the Startup folder or the Run key): a pairing
    /// that reaches the console (its dialog couldn't be shown) is declined at once.
    unavailable: bool,
}

/// What a typed line says about a pairing `code`: the right six digits, others or `no`, or (None)
/// neither.
pub(crate) fn typed_answer(line: &str, code: &str) -> Option<bool> {
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let typed = digits(line);
    if line.trim().eq_ignore_ascii_case("no") {
        return Some(false);
    }
    if typed.len() != 6 {
        return None;
    }
    Some(typed == digits(code))
}

impl ConsoleConfirm {
    /// A console line while a pairing waits. Returns true if it was consumed as the answer.
    fn answer(&self, line: &str) -> bool {
        let mut g = self.pending.lock().unwrap();
        let Some((_, code, tx)) = g.as_ref() else { return false };
        let Some(ok) = typed_answer(line, code) else { return false };
        if !ok && !line.trim().eq_ignore_ascii_case("no") {
            eprintln!("The code doesn't match: declining.");
        }
        let _ = tx.send(ok);
        *g = None;
        true
    }
}

impl LocalConfirm for ConsoleConfirm {
    fn confirm(&self, req: &PairRequest, cancel: Arc<AtomicBool>) -> bool {
        if self.unavailable {
            log(&format!("pairing with “{}” at {} declined: the pairing dialog couldn't be shown and there is no console to confirm on", req.viewer_name, req.peer));
            return false;
        }
        let (tx, rx) = mpsc::channel();
        {
            let mut g = self.pending.lock().unwrap();
            // A newer pairing (the same viewer retrying) already owns the prompt: this older one
            // is about to be stopped, and its thread starting late must not replace that prompt.
            if g.as_ref().is_some_and(|(seq, _, _)| *seq > req.seq) {
                drop(g);
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                return false;
            }
            *g = Some((req.seq, req.code.clone(), tx));
        }
        eprintln!(
            "\nPairing request from “{}” at {}\n  Its key: {}\n  This computer: {}\nType the 6-digit code it shows to allow it, or `no`:",
            req.viewer_name, req.peer, req.viewer_fingerprint, req.host_fingerprint
        );
        let r = loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(v) => break v,
                Err(mpsc::RecvTimeoutError::Timeout) if !cancel.load(Ordering::SeqCst) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // A newer pairing took the prompt: no answer is coming for this one, which
                    // is being stopped. Wait for that rather than answering "declined".
                    while !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    break false;
                }
                Err(_) => break false,
            }
        };
        // Only our own entry: a newer pairing may have registered since, and its prompt must stay.
        let mut g = self.pending.lock().unwrap();
        if g.as_ref().is_some_and(|(seq, _, _)| *seq == req.seq) {
            *g = None;
        }
        r
    }
}

fn join_addrs(a: &[std::net::SocketAddr]) -> String {
    a.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

fn on_off(b: bool) -> &'static str {
    if b {
        "on"
    } else {
        "off"
    }
}

/// The LAN listeners. Managed mode can turn LAN mode off (and on again) at runtime: then the host
/// stops listening altogether (docs/ENTERPRISE.md §7), not just refusing connections.
struct Lan {
    /// Where to listen (unless `tailscale_only`).
    addrs: Vec<String>,
    /// `--tailscale-only` on this port: the address is this PC's Tailscale IP, looked up again
    /// each time listening starts (Tailscale may come up after Glide Host).
    tailscale_only: Option<u16>,
    explicit_bind: bool,
    /// The last reason listening could not start (logged once, not every retry).
    last_err: Mutex<Option<String>>,
    /// User-facing reason the host couldn't bind its port (e.g., TCP 7421 held by another Glide
    /// copy), surfaced in `AgentStatus::listen_error` while not listening.
    user_err: Mutex<Option<String>>,
    /// The running listeners (empty = not listening).
    bound: Mutex<Vec<Listening>>,
    ctx: Arc<HostCtx>,
    on_authed: Arc<dyn Fn(Authed) + Send + Sync>,
    /// The port the Mac connects to (for the Tailscale address shown in the tray).
    port: u16,
    /// Tailscale is used at all (preferTailscale or tailscale-only): show its address.
    show_tailscale: bool,
    /// This PC's Tailscale address for the tray ("host:port (ipv4)"), kept current by every
    /// Tailscale probe (`note_probe`); None while LAN mode is off or Tailscale isn't running.
    ts_addr: Mutex<Option<String>>,
}

/// This PC's Tailscale address as the tray shows it: the preferred address (MagicDNS name or IP)
/// and port, IPv6 bracketed, plus the IPv4 address when that differs.
fn tray_tailscale_addr(probe: &crate::tailscale::Probe, port: u16) -> Option<String> {
    let st = probe.status()?;
    let pref = st.self_preferred_address()?;
    let mut s = crate::tailscale::format_host_port(pref, port);
    if let Some(ip) = st.self_node.as_ref().and_then(|n| n.ipv4()) {
        if !ip.eq_ignore_ascii_case(pref) {
            s.push_str(&format!(" ({ip})"));
        }
    }
    Some(s)
}

/// One running listener: its local address, and the flag that stops its `serve_until` thread.
struct Listening {
    addr: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
}

/// What the minute re-check does with a tailscale-only host that is listening.
#[derive(Debug, PartialEq)]
enum TailscaleCheck {
    /// Still this PC's Tailscale address.
    Keep,
    /// The Tailscale address changed: stop the old listener and listen on the new one.
    Rebind,
    /// Tailscale stopped (or has no address): stop listening (fail closed), and say why.
    Stop(String),
}

/// `bound`: what the listeners are bound to; `want`: `tailscale::host_bind_addrs` now.
fn tailscale_check(bound: &[std::net::SocketAddr], want: Result<Vec<String>, String>) -> TailscaleCheck {
    let want = match want {
        Ok(w) => w,
        Err(e) => return TailscaleCheck::Stop(e),
    };
    let mut want: Vec<std::net::SocketAddr> = want.iter().filter_map(|a| a.parse().ok()).collect();
    let mut have = bound.to_vec();
    want.sort();
    have.sort();
    if want == have {
        TailscaleCheck::Keep
    } else {
        TailscaleCheck::Rebind
    }
}

/// User-facing explanation when `listen` gets `AddrInUse`, identifying the Store vs non-Store
/// Glide build or other program holding `port` on Windows.
fn port_in_use_note(port: u16) -> String {
    #[cfg(windows)]
    {
        let holder = crate::win::packaged::tcp_listener_holder(port);
        crate::packaged::port_in_use_message(port, crate::win::packaged::is_packaged(), holder.as_ref())
    }
    #[cfg(not(windows))]
    {
        crate::packaged::port_in_use_message(port, false, None)
    }
}

/// `TcpListener::bind`, but `[::]` is IPv6 only everywhere, as Windows has it: elsewhere it would
/// claim IPv4 too, which `0.0.0.0` has already.
fn listen(addr: &str) -> std::io::Result<TcpListener> {
    let v6 = addr.parse::<std::net::SocketAddr>().ok().filter(|a| cfg!(unix) && a.is_ipv6() && a.ip().is_unspecified());
    let Some(a) = v6 else { return TcpListener::bind(addr) };
    let s = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::STREAM, None)?;
    s.set_only_v6(true)?;
    s.set_reuse_address(true)?; // as std does on Unix: a restarted host gets its port back at once
    s.bind(&a.into())?;
    s.listen(128)?;
    Ok(s.into())
}

impl Lan {
    /// Binds and serves every address (once; empty Ok = already listening). Returns what it
    /// listens on, or why nothing is listening (never Ok with nothing bound). The lock is held
    /// throughout, so concurrent calls can't both bind.
    fn start(&self) -> Result<Vec<String>, String> {
        let addrs = match self.tailscale_only {
            Some(port) => {
                let probe = crate::tailscale::probe();
                self.note_probe(&probe);
                crate::tailscale::host_bind_addrs(&probe, port)?
            }
            None => self.addrs.clone(),
        };
        self.start_on(addrs)
    }

    fn start_on(&self, addrs: Vec<String>) -> Result<Vec<String>, String> {
        let mut bound = self.bound.lock().unwrap();
        if !bound.is_empty() {
            return Ok(Vec::new());
        }
        // Checked again under `bound`: LAN mode may have been turned off since the caller looked
        // (the settings hook turns the policy off first, then calls `sync`, which needs this
        // lock to stop): never bind after that.
        if !self.ctx.lan_allowed() {
            return Err("LAN connections are turned off by your organization; not listening".into());
        }
        let mut listeners = Vec::new();
        let mut names = Vec::new();
        for a in &addrs {
            match listen(a) {
                Ok(l) => {
                    listeners.push(l);
                    names.push(a.clone());
                }
                // [::] may share 0.0.0.0's port (dual-stack) or IPv6 may be off: not fatal.
                Err(e) if !self.explicit_bind && a.starts_with('[') => log(&format!("not listening on {a}: {e}")),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    let port = a.parse::<std::net::SocketAddr>().map(|s| s.port()).unwrap_or(self.port);
                    let note = port_in_use_note(port);
                    *self.user_err.lock().unwrap() = Some(note.clone());
                    return Err(format!("cannot listen on {a}: {note}"));
                }
                Err(e) => {
                    *self.user_err.lock().unwrap() = None;
                    return Err(format!("cannot listen on {a}: {e}"));
                }
            }
        }
        if listeners.is_empty() {
            return Err(format!("not listening: could not bind {}", addrs.join(", ")));
        }
        *self.user_err.lock().unwrap() = None;
        for l in listeners {
            let stop = Arc::new(AtomicBool::new(false));
            if let Ok(addr) = l.local_addr() {
                bound.push(Listening { addr, stop: stop.clone() });
            }
            // A tailscale-only listener polls its stop flag: its address can vanish, and then
            // nothing could wake a blocked accept() (`serve_until`).
            let poll = self.tailscale_only.is_some().then_some(stop.clone());
            let (ctx, on_authed) = (self.ctx.clone(), self.on_authed.clone());
            std::thread::spawn(move || {
                if let Err(e) = serve_until(l, ctx, on_authed, poll) {
                    log(&format!("listener stopped: {e}"));
                }
            });
        }
        Ok(names)
    }

    /// What the listeners are bound to now (empty = not listening).
    fn listening(&self) -> Vec<std::net::SocketAddr> {
        self.bound.lock().unwrap().iter().map(|l| l.addr).collect()
    }

    /// Stops listening. Each `serve_until` returns at its next accept once its stop flag is set:
    /// a polling (tailscale-only) listener sees it within `LISTENER_POLL`; a blocking one is woken
    /// by connecting to it.
    fn stop(&self) {
        let bound: Vec<_> = self.bound.lock().unwrap().drain(..).collect();
        for l in bound {
            l.stop.store(true, Ordering::SeqCst);
            if self.tailscale_only.is_some() {
                continue;
            }
            let mut a = l.addr;
            if a.ip().is_unspecified() {
                a.set_ip(if a.is_ipv4() { std::net::Ipv4Addr::LOCALHOST.into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
            }
            let _ = std::net::TcpStream::connect_timeout(&a, Duration::from_secs(1));
        }
    }

    /// Tailscale-only and listening: follow this PC's Tailscale address (it can change, e.g.
    /// after the node is re-added to the tailnet), and stop listening when Tailscale stops.
    /// True when it acted (rebound, or stopped): the caller then doesn't try `start` again
    /// right away (it would probe once more and repeat the same failure).
    fn recheck_tailscale(&self) -> bool {
        let Some(port) = self.tailscale_only else { return false };
        let have = self.listening();
        if have.is_empty() {
            return false;
        }
        let probe = crate::tailscale::probe();
        self.note_probe(&probe);
        let want = crate::tailscale::host_bind_addrs(&probe, port);
        match tailscale_check(&have, want.clone()) {
            TailscaleCheck::Keep => false,
            TailscaleCheck::Rebind => {
                let want = want.unwrap_or_default();
                log(&format!("this PC's Tailscale address changed: listening on {} instead of {}", want.join(", "), join_addrs(&have)));
                self.stop();
                if let Err(e) = self.start_on(want) {
                    self.note_err(format!("{e}; retrying every minute"));
                }
                true
            }
            TailscaleCheck::Stop(e) => {
                self.stop();
                log(&format!("stopped listening on {}", join_addrs(&have)));
                self.note_err(format!("{e}; retrying every minute"));
                true
            }
        }
    }

    /// Remembers what a Tailscale probe found, for the tray.
    fn note_probe(&self, probe: &crate::tailscale::Probe) {
        *self.ts_addr.lock().unwrap() = tray_tailscale_addr(probe, self.port);
    }

    /// Probes Tailscale again for the tray (not while LAN mode is off: nothing about Tailscale
    /// is probed then).
    fn refresh_tailscale(&self) {
        if self.show_tailscale && self.ctx.lan_allowed() {
            self.note_probe(&crate::tailscale::probe());
        } else {
            *self.ts_addr.lock().unwrap() = None;
        }
    }

    /// This PC's Tailscale address for the tray (None while LAN mode is off).
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    fn tailscale_address(&self) -> Option<String> {
        if self.ctx.lan_allowed() {
            self.ts_addr.lock().unwrap().clone()
        } else {
            None
        }
    }

    /// User-facing port-bind error while not listening, if any.
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    fn user_error(&self) -> Option<String> {
        self.user_err.lock().unwrap().clone()
    }

    /// Listen exactly while LAN mode is allowed.
    fn sync(&self) {
        if self.ctx.lan_allowed() {
            if self.recheck_tailscale() {
                return;
            }
            match self.start() {
                Ok(n) if !n.is_empty() => {
                    *self.last_err.lock().unwrap() = None;
                    *self.user_err.lock().unwrap() = None;
                    log(&format!("LAN connections are on: listening on {}", n.join(", ")));
                    // Just turned on: the tray's Tailscale address (tailscale-only probed it in `start`).
                    if self.tailscale_only.is_none() {
                        self.refresh_tailscale();
                    }
                }
                Ok(_) => {}
                Err(e) => self.note_err(e),
            }
        } else {
            let was = !self.bound.lock().unwrap().is_empty();
            self.stop();
            *self.ts_addr.lock().unwrap() = None;
            *self.user_err.lock().unwrap() = None;
            if was {
                log("LAN connections are off: stopped listening");
            }
        }
    }

    fn note_err(&self, e: String) {
        let mut last = self.last_err.lock().unwrap();
        if last.as_deref() != Some(e.as_str()) {
            log(&format!("LAN connections: {e}"));
            *last = Some(e);
        }
    }
}

/// LAN mode allowed by this PC's managed policy (DisableLANMode) and the organization's settings
/// cached at the last enrollment: for CLI listings before the host runs.
fn cli_lan_allowed(dir: &std::path::Path) -> bool {
    use crate::cloud::{enroll, managed, settings, store};
    let st = store::Store::new(dir, enroll::Kind::Host.file(), store::platform_seal());
    settings::cached_policy(managed::load().as_ref(), Some(&st)).0
}

/// Managed-mode prompt where there is no app: every request needing approval is declined.
#[cfg(not(any(windows, target_os = "linux")))]
struct NoPrompt;

#[cfg(not(any(windows, target_os = "linux")))]
impl crate::cloud::host::HostUi for NoPrompt {
    fn approve(&self, _o: &crate::cloud::api::SessionOffer, _cancel: Arc<AtomicBool>) -> crate::cloud::host::Approval {
        crate::cloud::host::Approval::Decline
    }
}

fn default_name() -> String {
    #[cfg(windows)]
    {
        crate::host::win::computer_name()
    }
    #[cfg(not(windows))]
    {
        // $HOSTNAME is a shell variable: a service doesn't have it.
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok().or_else(|| std::env::var("HOSTNAME").ok());
        name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "glide-host".into())
    }
}

fn print_paired(list: &[crate::host::trust::PairedViewer]) {
    if list.is_empty() {
        println!("{}", if cfg!(target_os = "linux") { "No paired computers. Pair one with: glide host pair" } else { "No paired computers. Run `glide-host --pair` and connect from the other computer." });
    }
    for v in list {
        println!("{}  {}  paired {}  key {}", v.name, v.fingerprint(), v.paired, v.key);
    }
}

/// A session's hold on the slot: `leave` (and the watcher's end) on drop, also on a panic. The
/// session is told to stop first: once nobody watches its authorization any more, no thread of it
/// may still apply the viewer's input.
struct SlotLease {
    slot: Arc<SessionSlot>,
    id: u64,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

impl Drop for SlotLease {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.done.store(true, Ordering::SeqCst);
        self.slot.leave(self.id);
    }
}

#[cfg(windows)]
const ELEVATED_REFUSAL: &str = "the host agent was started as administrator (\"Run as administrator\", or a scheduled task set to \"Run with highest privileges\") and did not start. Running elevated would let paired computers control administrator windows. Start Glide as a normal user, or add --allow-elevated to accept that.";

/// Started with "Run as administrator" while UAC is on (a full token with a linked limited one).
/// With UAC off every process is elevated and there is no UIPI boundary to lose, so that case is
/// left alone rather than silently failing to start at sign-in.
#[cfg(windows)]
fn run_as_administrator() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevationType, TokenElevationTypeFull, TOKEN_ELEVATION_TYPE, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut t = TOKEN_ELEVATION_TYPE::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(tok, TokenElevationType, Some(&mut t as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32, &mut len).is_ok();
        let _ = CloseHandle(tok);
        ok && t == TokenElevationTypeFull
    }
}

/// How often a running session re-checks that its viewer is still authorized.
const AUTHORIZATION_CHECK: Duration = Duration::from_secs(1);

/// Ask `authorized` every second on its own thread and set `stop` once it says no (the Mac was
/// unpaired, LAN mode was turned off, or the managed session ended): the session's input thread
/// checks `stop` before every message, so injection ends within about a second even while the
/// video loop is busy.
fn watch_authorization(id: u64, authorized: Box<dyn Fn() -> bool + Send>, stop: Arc<AtomicBool>, done: Arc<AtomicBool>) {
    let watched = stop.clone();
    let spawned = std::thread::Builder::new().name("glide-authz".into()).spawn(move || {
        let stop = watched;
        let tick = Duration::from_millis(100);
        let mut waited = Duration::ZERO;
        while !done.load(Ordering::SeqCst) && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(tick);
            waited += tick;
            if waited < AUTHORIZATION_CHECK {
                continue;
            }
            waited = Duration::ZERO;
            if !done.load(Ordering::SeqCst) && !authorized() {
                log(&format!("session {id}: the viewer is no longer authorized (unpaired, LAN mode off, stopped at this computer, or the managed session ended); ending the session"));
                stop.store(true, Ordering::SeqCst);
            }
        }
    });
    if let Err(e) = spawned {
        log(&format!("session {id}: can't watch authorization ({e}); ending the session"));
        stop.store(true, Ordering::SeqCst);
    }
}

/// glide-host's log in %LOCALAPPDATA%\Glide when it has no console of its own.
#[cfg(windows)]
const HOST_LOG: &str = "host.log";

/// Console commands can be typed (a terminal) or piped in (tests).
fn console_input() -> bool {
    #[cfg(windows)]
    {
        crate::win::console::stdin_usable()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Someone can type a pairing code here. On Linux only at a terminal, so that no script can confirm.
fn can_confirm_here() -> bool {
    if cfg!(target_os = "linux") && !cfg!(feature = "test-hooks") {
        std::io::IsTerminal::is_terminal(&std::io::stdin())
    } else {
        console_input()
    }
}

/// `--firewall-status`: the read-only firewall check (as in This computer), printed.
fn firewall_status(port: u16) -> ExitCode {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().unwrap_or_default();
        match crate::win::firewall::host_check(&exe, port) {
            Ok(c) => {
                println!("{}", c.line());
                println!("{} (TCP {port}, {})", c.summary(), exe.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("glide-host: {e}");
                ExitCode::FAILURE
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = port;
        eprintln!("glide-host: --firewall-status is only available on Windows");
        ExitCode::FAILURE
    }
}

/// What the app's requests act on, once the agent has started serving.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))] // no app link there
struct Late {
    ctx: Arc<HostCtx>,
    lan: Arc<Lan>,
    cloud: Option<Arc<crate::cloud::host::HostCloud>>,
    away: Option<Arc<crate::away::host::Agent>>,
    slot: Arc<SessionSlot>,
    local_address: String,
    explicit_bind: bool,
    fingerprint: String,
    updates: Arc<HostUpdates>,
}

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
impl Late {
    /// For Settings → This computer and the tray menu.
    fn status(&self, port: u16, host_name: &str) -> crate::ipc::AgentStatus {
        let lan = self.ctx.lan_allowed();
        let listening: Vec<String> = self.lan.listening().iter().take(crate::ipc::MAX_LIST).map(ToString::to_string).collect();
        let listen_error = if lan && listening.is_empty() { self.lan.user_error() } else { None };
        crate::ipc::AgentStatus {
            port,
            lan_allowed: lan,
            pairing_allowed: lan && self.ctx.local_pairing_allowed(),
            listening,
            local_address: self.local_address.clone(),
            tailscale: if self.explicit_bind { None } else { self.lan.tailscale_address() },
            pairing_left: self.ctx.window.remaining(std::time::Instant::now()).map(|d| d.as_secs()),
            cloud_status: self.cloud.as_ref().map(|c| c.status()),
            cloud_session: self.cloud.as_ref().and_then(|c| c.active()).map(|a| a.label()),
            host_session: if self.slot.managed_busy() || self.cloud.as_ref().is_some_and(|c| c.active().is_some()) {
                crate::ipc::HostSession::Cloud
            } else if self.slot.screen_busy() {
                crate::ipc::HostSession::Direct
            } else if self.slot.busy() {
                crate::ipc::HostSession::Files
            } else {
                crate::ipc::HostSession::None
            },
            away: self.away.as_ref().and_then(|a| a.reach().in_words()),
            files_open: self.slot.files_open().into_iter().map(|(id, name)| crate::ipc::FilesOpen { id, name }).collect(),
            hold: self.updates.hold() || self.slot.copies_files(),
            #[cfg(target_os = "linux")]
            outdated: crate::linux::replaced::outdated(),
            #[cfg(not(target_os = "linux"))]
            outdated: false,
            listen_error,
            name: host_name.to_string(),
            key: self.fingerprint.clone(),
        }
    }

    fn quit(&self) -> ! {
        log("quitting");
        if let Some(c) = &self.cloud {
            c.send_audit_now(); // locking can take longer than whoever waits for this
        }
        // Before any session goes: until then the viewer hears why, and the organization, too.
        crate::host::privacy::quit();
        if let Some(c) = &self.cloud {
            // Ends the managed session and sends queued audit events (bounded).
            c.shutdown(Duration::from_secs(2));
        }
        self.slot.stop_current();
        std::thread::sleep(Duration::from_millis(300));
        crate::host::fit::keeper::finish();
        crate::host::clipboard::secrets_gone(Duration::from_secs(2));
        std::process::exit(0);
    }
}

#[cfg(target_os = "linux")]
use crate::linux::host_command::tell_about_server;
#[cfg(not(target_os = "linux"))]
fn tell_about_server(_: &crate::away::settings::News) {}

/// Who updates Glide here, and how a viewer's request gets to the app (`ask`, once the link exists).
fn host_updates(ask: Arc<std::sync::OnceLock<crate::host::updates::Ask>>) -> HostUpdates {
    #[cfg(windows)]
    {
        let memory = || crate::update::memory::path().map(|p| crate::update::memory::Memory::load(&p)).unwrap_or_default();
        HostUpdates::new(crate::win::update::who, move |by, key| ask.get().is_some_and(|a| a(by, key)), memory)
    }
    #[cfg(not(windows))]
    {
        let _ = ask;
        HostUpdates::elsewhere(crate::protocol::Updates::Packages)
    }
}

/// The link to the app: status, prompts, and what the app asks for.
#[cfg(any(windows, target_os = "linux"))]
fn start_link(late: Arc<std::sync::OnceLock<Late>>, updates: Arc<HostUpdates>, port: u16, host_name: String) -> Arc<crate::host::agent_link::AppLink> {
    use crate::host::agent_link::{AppLink, Handlers};
    #[cfg(windows)]
    let handover = late.clone();
    let (l1, l2, l3, l4, l5, l6) = (late.clone(), late.clone(), late.clone(), late.clone(), late.clone(), late);
    AppLink::start(Handlers {
        open_pairing: Box::new(move || {
            if let Some(l) = l1.get() {
                if l.ctx.local_pairing_allowed() && l.ctx.open_pairing(PAIRING_WINDOW) {
                    log("pairing window open for 2 minutes (Pair a computer…): connect from the other computer now");
                }
            }
        }),
        close_pairing: Box::new(move || {
            if let Some(l) = l2.get() {
                l.ctx.close_pairing();
            }
        }),
        end_cloud_session: Box::new(move || {
            if let Some(c) = l3.get().and_then(|l| l.cloud.as_ref()) {
                c.end_session();
            }
        }),
        end_files: Box::new(move |id| {
            if let Some(l) = l6.get() {
                l.slot.end_files(id);
            }
        }),
        update_state: Box::new(move |step, percent, version| updates.tell(step, percent, version)),
        #[cfg(windows)]
        hand_over: Box::new(move || {
            if let Some(l) = handover.get() {
                if l.slot.retire_if_idle(|| {
                    let now = std::time::Instant::now();
                    l.ctx.window.in_use(now) || crate::host::privacy::in_use(now) || l.updates.hold()
                }) {
                    l.quit();
                }
            }
        }),
        quit: Box::new(move || match l4.get() {
            Some(l) => l.quit(),
            None => std::process::exit(0),
        }),
        status: Box::new(move || match l5.get() {
            Some(l) => l.status(port, &host_name),
            None => crate::ipc::AgentStatus { port, name: host_name.clone(), ..Default::default() },
        }),
    })
}

/// The organization's AllowControl policy is 0: control of this PC is off, however the agent was
/// started (the app doesn't start one then; this covers `Glide.exe --host-agent` by hand, and a
/// policy set while the agent runs).
#[cfg(windows)]
fn control_forced_off() -> bool {
    use crate::cloud::managed::registry::RegSource;
    crate::app_migrate::allow_control_policy(&[&RegSource::machine(), &RegSource::user()]) == Some(false)
}

#[cfg(windows)]
const POLICY_REFUSAL: &str = "your organization turned off control of this PC (AllowControl policy), so the host agent did not start.";

/// Holds the agent's single-instance mutex for the life of the process (`Err`: exit with this).
#[cfg(windows)]
fn agent_mutex() -> Result<windows::Win32::Foundation::HANDLE, ExitCode> {
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    let name = crate::win::pipe::current_user_sid().ok().and_then(|sid| crate::ipc::agent_mutex_name(&sid));
    let Some(name) = name else { return Err(ExitCode::FAILURE) };
    let w: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        let h = windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::PCWSTR(w.as_ptr())).map_err(|_| ExitCode::FAILURE)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            crate::viewer_log!("glide-host: another host agent already runs for this user");
            return Err(ExitCode::from(crate::ipc::AGENT_ALREADY_RUNNING));
        }
        Ok(h)
    }
}

/// The agent's `main`, with its arguments (after `--host-agent`). The Glide.exe dispatcher has
/// already handled `--repair-firewall` and attached to the parent console.
pub fn main(argv: Vec<String>) -> ExitCode {
    let args = match parse(&argv) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("glide-host: {e}\n");
            }
            eprintln!("{USAGE}");
            return if e.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(2) };
        }
    };
    if args.version {
        println!("{}", crate::version::banner());
        return ExitCode::SUCCESS;
    }
    // Running as the agent (not a one-shot command such as --paired): from here on, everything
    // goes to host.log when stderr would be lost (started by the app, which has no console for
    // it), so a failure below says why in the log. The app treats these failures' exit codes
    // (`ipc::AGENT_*`) as permanent and doesn't restart the agent for them.
    let agent = !(args.tailscale_status || args.firewall_status || args.paired || args.unpair.is_some() || args.identity);
    #[cfg(windows)]
    if agent {
        crate::viewer_log::start_as(HOST_LOG, &format!("{} (host agent)", crate::version::banner()));
    }
    let config_error = if agent { ExitCode::from(crate::ipc::AGENT_CONFIG_ERROR) } else { ExitCode::FAILURE };
    let Some(dir) = config_dir() else {
        crate::viewer_log!("glide-host: no configuration folder ({} not set; set GLIDE_CONFIG_DIR)", if cfg!(windows) { "%APPDATA%" } else { "$HOME" });
        return config_error;
    };
    if args.tailscale_status {
        if !cli_lan_allowed(&dir) {
            println!("LAN connections are turned off by policy, and Tailscale connections with them.");
            return ExitCode::SUCCESS;
        }
        let probe = crate::tailscale::probe_for_cli();
        print!(
            "{}",
            crate::tailscale::format_status_report(&probe, |_| false)
        );
        return ExitCode::SUCCESS;
    }
    let cfg_path = dir.join(CONFIG_FILE);
    if args.firewall_status {
        return firewall_status(args.port.or(HostConfig::load(&cfg_path).ok().and_then(|c| c.port)).unwrap_or(DEFAULT_PORT));
    }
    let cfg = match HostConfig::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            crate::viewer_log!("glide-host: {e} (fix or delete the file)");
            return config_error;
        }
    };
    if args.paired {
        print_paired(&cfg.paired_viewers);
        return ExitCode::SUCCESS;
    }
    if let Some(what) = &args.unpair {
        // Locked read-modify-write: a running glide-host may be pairing at the same time.
        let removed = match TrustStore::new(Some(cfg_path.clone()), cfg).remove(what) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("glide-host: {e}");
                return ExitCode::FAILURE;
            }
        };
        if removed.is_empty() {
            eprintln!("glide-host: no paired computer named or keyed {what:?}");
            return ExitCode::FAILURE;
        }
        for v in removed {
            println!("Removed {} ({}). A running glide-host ends its session within about a second.", v.name, v.fingerprint());
        }
        // Its server goes with it. A running glide-host would see that, too, but maybe none does.
        let trust = TrustStore::new(Some(cfg_path.clone()), Default::default());
        match cfg_path.parent().map(|d| crate::away::settings::check_giver(&d.join(crate::away::settings::FILE), |k| trust.is_paired(k))) {
            Some(Ok(Some((server, from)))) => println!("“{from}” had given this computer its server, {server}. It isn't used any more."),
            Some(Err(e)) => eprintln!("glide-host: {e}"),
            _ => {}
        }
        return ExitCode::SUCCESS;
    }
    // A network-facing host running as administrator would let paired Macs drive elevated
    // windows, past the UIPI boundary the non-elevated host relies on (docs/SECURITY).
    #[cfg(windows)]
    if run_as_administrator() {
        if !args.allow_elevated {
            crate::viewer_log!("glide-host: {ELEVATED_REFUSAL}");
            return ExitCode::from(crate::ipc::AGENT_ELEVATED);
        }
        log("warning: running as administrator (--allow-elevated): paired computers can control elevated windows");
    }
    #[cfg(windows)]
    if !args.identity && control_forced_off() {
        crate::viewer_log!("glide-host: {POLICY_REFUSAL}");
        return ExitCode::from(crate::ipc::AGENT_POLICY_OFF);
    }
    let (mut identity, new_key) = match load_or_create_identity(&dir) {
        Ok((id, created)) => {
            if created {
                log(&format!("created this PC's key in {}", dir.display()));
            }
            (id, created)
        }
        Err(e) => {
            crate::viewer_log!("glide-host: {e}");
            return config_error;
        }
    };
    if args.identity {
        println!("{}", identity.fingerprint());
        return ExitCode::SUCCESS;
    }
    // One agent per user session: the app restarts its agent, and an agent from before the app
    // restarted keeps serving (it reconnects to the new app by itself).
    #[cfg(windows)]
    let _single = match agent_mutex() {
        Ok(m) => m,
        Err(code) => return code,
    };
    #[cfg(target_os = "linux")]
    let _single = match crate::linux::socket::only_one(&dir.join("host-agent.lock")) {
        Ok(Some(l)) => l,
        Ok(None) => {
            eprintln!("glide-host: another host agent already runs for this user");
            return ExitCode::from(crate::ipc::AGENT_ALREADY_RUNNING);
        }
        Err(e) => {
            eprintln!("glide-host: {e}");
            return config_error;
        }
    };
    // What the app asks of the agent works once everything below exists.
    let late: Arc<std::sync::OnceLock<Late>> = Arc::new(std::sync::OnceLock::new());
    #[cfg(windows)]
    {
        let late = late.clone();
        crate::win::glide_app::msi::on_uninstall(move || match late.get() {
            Some(l) => l.quit(),
            None => std::process::exit(0),
        });
    }
    // Early: until then, being asked to end ends Glide at once.
    #[cfg(target_os = "linux")]
    {
        let late = late.clone();
        crate::linux::on_end(move || match late.get() {
            Some(l) => l.quit(),
            None => std::process::exit(0),
        });
    }
    let console_input = console_input();
    #[cfg(windows)]
    crate::win::console::ignore_ctrl_c();
    // A policy set while the agent runs stops it within half a minute.
    #[cfg(windows)]
    std::thread::spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(30));
        if control_forced_off() {
            log(&format!("stopping: {POLICY_REFUSAL}"));
            crate::host::fit::keeper::finish();
            std::process::exit(i32::from(crate::ipc::AGENT_POLICY_OFF));
        }
    });

    #[cfg(windows)]
    crate::host::win::set_dpi_awareness();
    let port = args.port.or(cfg.port).unwrap_or(DEFAULT_PORT);
    let bind = args.bind.clone().or(cfg.bind.clone());
    let prefer_tailscale = !args.no_tailscale && cfg.prefer_tailscale.unwrap_or(true);
    let tailscale_only = args.tailscale_only || cfg.tailscale_only.unwrap_or(false);
    #[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
    let (clipboard, audio, microphone, files, udp, pads, power) = (
        crate::host::clipboard::ClipOptions::from_config(&cfg),
        crate::host::audio::enabled_in(&cfg),
        crate::host::microphone::enabled_in(&cfg),
        crate::host::files::FileOptions::from_config(&cfg),
        crate::host::udp::UdpOptions::from_config(&cfg),
        crate::host::pads::enabled_in(&cfg),
        crate::host::power::switches(cfg_path.clone(), crate::host::power::PowerOptions::from_config(&cfg)),
    );
    // Also puts a display back that an earlier run left changed.
    #[cfg(windows)]
    let fit = (!args.test_mode).then(|| crate::host::fit::keeper::Keeper::start(Box::new(crate::host::fit::switch::Switch(crate::host::win::fit::Pc)), Some(dir.join("display-restore.json")), crate::host::fit::pref_from_config(&cfg)));
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    let fit = if args.test_mode { None } else { crate::host::linux::fit::Hyprland::here() }
        .map(|h| crate::host::fit::keeper::Keeper::start(Box::new(h), Some(dir.join("display-restore.json")), crate::host::fit::pref_from_config(&cfg)));
    let host_name = args.name.clone().or(cfg.name.clone()).unwrap_or_else(default_name);
    let console = Arc::new(ConsoleConfirm { unavailable: !can_confirm_here(), ..Default::default() });
    let asks: Arc<std::sync::OnceLock<crate::host::updates::Ask>> = Arc::default();
    let updates = Arc::new(host_updates(asks.clone()));
    #[cfg(any(windows, target_os = "linux"))]
    let link = start_link(late.clone(), updates.clone(), port, host_name.clone());
    #[cfg(any(windows, target_os = "linux"))]
    {
        let link = link.clone();
        let _ = asks.set(Box::new(move |by, key| link.ask_update(by, key)));
    }
    #[cfg(any(windows, target_os = "linux"))]
    let confirm: Arc<dyn LocalConfirm> = Arc::new(crate::host::agent_link::PipeConfirm { link: link.clone(), fallback: console.clone() });
    #[cfg(not(any(windows, target_os = "linux")))]
    let confirm: Arc<dyn LocalConfirm> = console.clone();
    let fp = identity.fingerprint();
    identity.start_proofs(&dir, crate::own_key::Role::Host, new_key);
    #[allow(unused_mut)]
    let mut ctx = HostCtx::new(identity, TrustStore::new(Some(cfg_path.clone()), cfg), confirm);
    #[cfg(target_os = "linux")]
    {
        use crate::linux::stopped;
        stopped::begin();
        ctx.stopped = stopped::is;
        if stopped::is() {
            log("Glide was stopped at this computer: nobody can connect until it is allowed again (glide host on)");
            #[cfg(feature = "linux-desktop")]
            crate::host::linux::stop::tell();
        }
    }
    let ctx = Arc::new(ctx);

    // Tailscale-only fails closed: with Tailscale down nothing listens (Lan::start says why and
    // is retried); a managed host with LAN mode off still serves through Glide Cloud.
    let tailscale_only = tailscale_only && args.bind.is_none();
    let addrs = match &bind {
        Some(b) if b.contains(':') && !b.starts_with('[') => vec![format!("[{b}]:{port}")],
        Some(b) => vec![format!("{b}:{port}")],
        None => vec![format!("0.0.0.0:{port}"), format!("[::]:{port}")],
    };
    let explicit_bind = bind.is_some() && !tailscale_only;
    #[cfg(any(windows, target_os = "linux"))]
    if !args.test_mode && crate::host::announce::reachable_nearby(tailscale_only, bind.as_deref()) {
        let _ = ctx.announcer.set(crate::host::announce::Announcer::new(crate::host::announce::system(&host_name, port)));
    }
    // Managed mode (Glide Cloud, docs/ENTERPRISE.md): the organization's policy, if any.
    let managed = crate::cloud::managed::load();
    if let Some(e) = managed.as_ref().and_then(|m| m.cloud_url_error.as_ref()) {
        // Still managed: a broken CloudURL must not turn LAN mode back on (fail closed, §6.7).
        log(&format!("managed CloudURL ignored ({e}); LAN connections stay off until it is fixed"));
    } else if !managed.as_ref().is_some_and(|m| m.has_cloud()) {
        // No CloudURL (any more): a revocation record from an earlier one stops applying (§6.7).
        use crate::cloud::{enroll, store};
        store::Store::new(&dir, enroll::Kind::Host.file(), store::platform_seal()).forget_revoked();
    }
    if managed.as_ref().is_some_and(|m| m.disable_lan_mode) {
        log("LAN connections are turned off by policy (DisableLANMode)");
    }
    // A managed host starts with LAN mode off: the org's cached settings (applied when the agent
    // starts) or the hub's turn it on if the org allows it. Unknown settings keep it off.
    if managed.is_some() {
        ctx.set_policy(false, false);
    }
    log(&format!("config: {}", cfg_path.display()));
    if args.test_mode {
        log("TEST MODE: no screen capture and no input injection");
    }

    // Not on a managed computer: its organization decides how it is reached (docs/ENTERPRISE.md).
    let handover = crate::away::settings::path().filter(|_| managed.is_none()).map(|path| {
        let ctx = ctx.clone();
        crate::away::settings::Handover { path, closed: tailscale_only || explicit_bind, paired: Arc::new(move |k| ctx.trust.is_paired(k)), tell: tell_about_server }
    });
    crate::files::staging::start(&dir);
    let slot: Arc<SessionSlot> = ctx.slot.clone();
    {
        // As for a running session, below. A managed one asks Glide Cloud when it comes back.
        let ctx = ctx.clone();
        let allowed = Arc::new(move |w: &crate::files::kept::Who| w.user.is_some() || (ctx.trust.is_paired(&w.key) && ctx.lan_allowed()));
        for kept in [&slot.kept, &slot.files_kept] {
            let allowed = allowed.clone();
            kept.only_for(move |w| allowed(w));
        }
    }
    #[cfg(windows)]
    let person: Arc<dyn Person> = {
        let (tell, sign) = (link.clone(), link.clone());
        let tell = Arc::new(move |title: &str, text: &str, button| {
            let _ = tell.notice(title, text, button);
        });
        // The app shows it in the notification area and in its windows.
        let sign = Box::new(move |_: &crate::host::person::Visitor, _| {
            sign.push_status(true);
            Box::new(()) as Box<dyn Send>
        });
        Arc::new(crate::host::person::Here::new(ctx.clone(), slot.clone(), tell, sign))
    };
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    let person: Arc<dyn Person> = {
        let ends = slot.clone();
        let tell = Arc::new(|title: &str, text: &str, button| crate::linux::notify::tell(title, text, button));
        let sign = Box::new(move |who: &crate::host::person::Visitor, again| {
            let (ends, id, name) = (ends.clone(), who.id, &who.name);
            let after = crate::host::person::looked_at(name);
            Box::new(crate::linux::notify::sign("Glide", &crate::host::person::looks(name), &after, again, move || ends.end_files(id))) as Box<dyn Send>
        });
        Arc::new(crate::host::person::Here::new(ctx.clone(), slot.clone(), tell, sign))
    };
    #[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
    let opts = Arc::new(crate::host::session::SessionOpts { host_name: host_name.clone(), bitrate_kbps: args.bitrate, clipboard, audio, microphone, files, udp, pads, power, fit, slot: slot.clone(), person: person.clone(), handover: handover.clone(), updates: Some(updates.clone()) });
    // Runs one authenticated session (LAN or managed) in the slot. `authorized` is asked every
    // second while it runs (`watch_authorization`).
    let run_session: Arc<dyn Fn(Authed, Box<dyn Fn() -> bool + Send>) + Send + Sync> = {
        let (slot, test_mode, host_name, stopped) = (slot.clone(), args.test_mode, host_name.clone(), ctx.stopped);
        #[cfg(any(windows, all(target_os = "linux", feature = "linux-desktop")))]
        let opts = opts.clone();
        Arc::new(move |mut a: Authed, authorized: Box<dyn Fn() -> bool + Send>| {
            let id = a.conn_id;
            // A managed session takes the slot its agent reserved; a LAN session replaces a LAN
            // session but is refused while a managed one holds or reserved the slot. A connection that is only for
            // files leaves the screen to whoever has it. Glide Cloud grants a session with a screen, never one of these.
            let stop = match (a.grant.is_some(), a.hello.files_only) {
                (false, false) => slot.enter(id, Duration::from_secs(10)),
                (false, true) => slot.enter_files(id, a.viewer_key, Duration::from_secs(5)),
                (true, false) => slot.enter_managed(id),
                (true, true) => None,
            };
            // From the moment the slot is ours: leaves it even if the session panics (else busy() stays
            // true and managed offers are declined), and ends the watcher.
            let lease = stop.map(|stop| SlotLease { slot: slot.clone(), id, stop, done: Arc::new(AtomicBool::new(false)) });
            // It may have been stopped at this computer during the handshake.
            let Some(lease) = lease.filter(|_| !stopped()) else {
                log(&format!("session {id}: refused ({})", if stopped() { "stopped at this computer" } else { "busy with a managed session, or too many" }));
                // Where ServerHello would come: AuthResult 5 (busy).
                let rec = a.sealer.seal(&crate::protocol::HostMsg::AuthResult { code: crate::protocol::AUTH_BUSY }.encode());
                let _ = std::io::Write::write_all(&mut &a.stream, &rec);
                crate::host::auth::close_gracefully(&a.stream);
                return;
            };
            let stop = lease.stop.clone();
            watch_authorization(id, Box::new(move || !stopped() && authorized()), stop.clone(), lease.done.clone());
            if test_mode {
                run_test_session(a, &host_name, stop);
            } else if a.hello.files_only {
                #[cfg(windows)]
                crate::host::win::session::run_files(a, &opts, stop);
                #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
                crate::host::session::run_files(&crate::host::linux::Linux::for_files(), a, &opts, stop);
                #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-desktop"))))]
                log("this build has no files to show");
            } else {
                #[cfg(windows)]
                crate::host::win::session::run(a, &opts, stop);
                #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
                crate::host::session::run(&crate::host::linux::Linux::new(), a, &opts, stop);
                #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-desktop"))))]
                {
                    log("this build has no screen capture; running as --test-mode");
                    run_test_session(a, &host_name, stop);
                }
            }
        })
    };
    let on_authed: Arc<dyn Fn(Authed) + Send + Sync> = {
        let (ctx, run_session) = (ctx.clone(), run_session.clone());
        Arc::new(move |mut a: Authed| {
            // LAN mode may have been turned off while this handshake was in flight: refuse it
            // where ServerHello would come (AuthResult 5, busy; not charged).
            if !ctx.lan_allowed() {
                log(&format!("conn {}: LAN connections were turned off during the handshake; refused", a.conn_id));
                let rec = a.sealer.seal(&crate::protocol::HostMsg::AuthResult { code: crate::protocol::AUTH_BUSY }.encode());
                let _ = std::io::Write::write_all(&mut &a.stream, &rec);
                crate::host::auth::close_gracefully(&a.stream);
                return;
            }
            let (ctx2, key, files) = (ctx.clone(), a.viewer_key, a.hello.files_only);
            // Turned off, the file window closes, and what it moves ends.
            run_session(a, Box::new(move || ctx2.trust.is_paired(&key) && ctx2.lan_allowed() && (!files || crate::host::files::folders_on(&ctx2.trust.current()))));
        })
    };
    let lan = Arc::new(Lan {
        addrs,
        tailscale_only: tailscale_only.then_some(port),
        explicit_bind,
        last_err: Mutex::new(None),
        user_err: Mutex::new(None),
        bound: Mutex::new(Vec::new()),
        ctx: ctx.clone(),
        on_authed: on_authed.clone(),
        port,
        show_tailscale: prefer_tailscale || tailscale_only,
        ts_addr: Mutex::new(None),
    });

    // From anywhere, through a meeting point (docs/AWAY_PROTOCOL.md).
    let away = handover.as_ref().and_then(|h| {
        use crate::away::host::{Agent, Hooks};
        let (h, ctx1, ctx2, on_authed) = (h.clone(), ctx.clone(), ctx.clone(), on_authed.clone());
        #[cfg(any(windows, target_os = "linux"))]
        let link = link.clone();
        let hooks = Hooks {
            link: Box::new(move || {
                h.check();
                h.link()
            }),
            viewers: Box::new(move || if ctx1.lan_allowed() { ctx1.trust.list().iter().filter_map(|v| v.key_bytes()).collect() } else { Vec::new() }),
            session: Box::new(move |stream, tunnel, viewer| {
                // A failed handshake is logged there.
                if let Ok(mut a) = crate::host::auth::accept_away(stream, &viewer, &ctx2) {
                    a.away = Some(tunnel);
                    on_authed(a);
                }
            }),
            changed: Box::new(move || {
                #[cfg(any(windows, target_os = "linux"))]
                link.push_status(true);
            }),
        };
        Agent::start(Arc::new(ctx.identity.clone()), hooks).map_err(|e| log(&format!("away: {e}"))).ok()
    });

    // Managed mode: enroll, hub, approval prompts, relayed sessions.
    let local_disable = managed.as_ref().is_some_and(|m| m.disable_lan_mode);
    let cloud = match (managed.filter(|m| m.has_cloud()), crate::cloud::platform_http()) {
        (Some(m), Some(http)) => {
            use crate::cloud::{enroll, host as chost, settings, store};
            let facts = enroll::DeviceFacts {
                kind: enroll::Kind::Host,
                identity: ctx.identity.clone(),
                name: m.device_name.clone().unwrap_or_else(|| host_name.clone()),
                os_version: crate::cloud::os_version(),
                app_version: settings::app_version().into(),
            };
            log(&format!("managed by Glide Cloud at {}", m.cloud_url));
            let st = store::Store::new(&dir, enroll::Kind::Host.file(), store::platform_seal());
            #[cfg(any(windows, target_os = "linux"))]
            let ui: Arc<dyn chost::HostUi> = Arc::new(crate::host::agent_link::PipeCloudPrompt { link: link.clone() });
            #[cfg(not(any(windows, target_os = "linux")))]
            let ui: Arc<dyn chost::HostUi> = Arc::new(NoPrompt);
            let hooks = chost::HostHooks {
                busy: Box::new({
                    let (slot, stopped) = (slot.clone(), ctx.stopped);
                    move || slot.busy() || stopped()
                }),
                reserve: Box::new({
                    let slot = slot.clone();
                    move || slot.reserve_managed()
                }),
                release: Box::new({
                    let slot = slot.clone();
                    move || slot.release_managed()
                }),
                run_session: Box::new({
                    let (ctx, run_session) = (ctx.clone(), run_session.clone());
                    // A handshake failure is logged and reported as client.error by the agent.
                    move |stream, active: Arc<chost::ActiveSession>| {
                        let mut a = crate::host::auth::accept_relay(stream, &active.session_id, &ctx).map_err(|e| e.to_string())?;
                        a.audit = Some(active.audit.clone());
                        log(&format!("managed session {}: {} is connected", active.session_id, active.user.log_label()));
                        active.authenticated();
                        let live = active.clone();
                        run_session(a, Box::new(move || live.live()));
                        Ok(())
                    }
                }),
                settings: Box::new({
                    let (ctx, lan) = (ctx.clone(), lan.clone());
                    move |s: &crate::cloud::Settings| {
                        let (l, p) = (settings::lan_allowed(Some(s), local_disable), settings::local_pairing_allowed(Some(s), local_disable));
                        if l != ctx.lan_allowed() || p != ctx.local_pairing_allowed() {
                            log(&format!("organization settings: LAN connections {}, local pairing {}", on_off(l), on_off(p)));
                        }
                        ctx.set_policy(l, p);
                        lan.sync();
                    }
                }),
            };
            Some(chost::start(m, st, http, facts, ctx.grants.clone(), ui, hooks))
        }
        (Some(_), None) => {
            log("managed mode needs Windows (WinHTTP); LAN connections stay off (the organization's settings are unknown)");
            None
        }
        _ => None,
    };

    // Only now that the policy is known (the managed agent applied the organization's cached
    // settings in `chost::start`): nothing about Tailscale is probed while LAN mode is off.
    let ts_probe = if (prefer_tailscale || tailscale_only) && ctx.lan_allowed() {
        crate::tailscale::probe()
    } else {
        crate::tailscale::Probe::NotInstalled
    };
    lan.note_probe(&ts_probe);

    if ctx.lan_allowed() {
        match lan.start() {
            Ok(bound) => {
                // Empty = already listening: the managed agent's first settings (lan.sync) got
                // there first. Name what is actually bound then.
                let bound = if bound.is_empty() { join_addrs(&lan.listening()) } else { bound.join(", ") };
                log(&format!(
                    "glide-host {} “{host_name}” listening on {}{} (key {fp})",
                    env!("CARGO_PKG_VERSION"),
                    bound,
                    if tailscale_only { " [tailscale-only]" } else { "" }
                ));
                let lan_ip = if tailscale_only { None } else { crate::setup::local_ipv4_toward(None) };
                let summary = crate::tailscale::format_this_pc_summary(&ts_probe, lan_ip, &host_name, Some(port));
                log(&format!("connect from the other computer: {summary}"));
            }
            Err(e) if tailscale_only => lan.note_err(format!("{e}; retrying every minute")),
            Err(e) => {
                crate::viewer_log!("glide-host: {e}");
                return ExitCode::FAILURE;
            }
        }
        let paired = ctx.trust.list();
        if paired.is_empty() && !args.pair {
            let typed = if console_input { ", type `pair` here" } else { "" };
            log(&if cfg!(target_os = "linux") {
                "no paired computer yet: run `glide host pair` in a terminal, then connect from the other computer".into()
            } else {
                format!("no paired computer yet: choose Pair a computer… in the tray menu{typed} (or start with --pair), then connect from the other computer")
            });
        }
    } else {
        log(&format!("glide-host {} “{host_name}” (key {fp}): LAN connections are off; managed sessions only", env!("CARGO_PKG_VERSION")));
    }
    if tailscale_only {
        // Tailscale may start (or come back) after Glide Host: keep trying to listen on it, and
        // follow its address when it changes (Lan::recheck_tailscale). Each probe also updates
        // the tray's Tailscale address.
        let lan = lan.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            lan.sync();
        });
    } else if prefer_tailscale {
        // The tray's Tailscale address follows Tailscale starting, stopping or changing address.
        let lan = lan.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            lan.refresh_tailscale();
        });
    }
    if args.pair && ctx.open_pairing(PAIRING_WINDOW) {
        log("pairing window open for 2 minutes");
    }
    let local_address = if !ctx.lan_allowed() {
        host_name.clone()
    } else if tailscale_only {
        "Tailscale only".to_string()
    } else if explicit_bind {
        // Bound to many sockets: cut to fit the status message (`AgentStatus` validation).
        // Routable first, so a cut list still has the address Copy address should offer.
        let mut socks = lan.listening();
        crate::ipc::reachable_first(&mut socks);
        crate::ipc::local_address_list(&socks)
    } else {
        crate::setup::local_ipv4_toward(None).map(|ip| ip.to_string()).unwrap_or_else(|| host_name.clone())
    };
    let _ = late.set(Late { ctx: ctx.clone(), lan: lan.clone(), cloud: cloud.clone(), away: away.clone(), slot: slot.clone(), local_address, explicit_bind, fingerprint: fp.clone(), updates });
    #[cfg(any(windows, target_os = "linux"))]
    link.push_status(true);
    #[cfg(target_os = "linux")]
    {
        let (slot, ctx, link) = (slot.clone(), ctx.clone(), link.clone());
        use crate::linux::{replaced, stopped};
        // Also what somebody at this computer decided and only this process knows.
        let used = move || {
            let now = std::time::Instant::now();
            slot.in_use(replaced::is_shut_out()) || ctx.window.in_use(now) || crate::host::privacy::in_use(now) || stopped::only_here()
        };
        replaced::watch(used, move || link.push_status(true));
    }

    // Console commands (and typed pairing codes), when there is a console (or input from the caller).
    let stdin = std::io::stdin();
    let lines: Box<dyn Iterator<Item = std::io::Result<String>>> = if console_input { Box::new(stdin.lock().lines()) } else { Box::new(std::iter::empty()) };
    for line in lines {
        let Ok(line) = line else { break };
        if console.answer(&line) {
            continue;
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "" => {}
            "pair" => {
                if ctx.open_pairing(PAIRING_WINDOW) {
                    log("pairing window open for 2 minutes: connect from the other computer now");
                }
            }
            "stop" => ctx.close_pairing(),
            "end" => match cloud.as_ref().and_then(|c| c.active()) {
                Some(_) => cloud.as_ref().unwrap().end_session(),
                None => eprintln!("no managed session is running"),
            },
            "status" => {
                if ctx.lan_allowed() {
                    let probe = if prefer_tailscale || tailscale_only { crate::tailscale::probe() } else { crate::tailscale::Probe::NotInstalled };
                    let lan_ip = if tailscale_only { None } else { crate::setup::local_ipv4_toward(None) };
                    println!("address: {}", crate::tailscale::format_this_pc_summary(&probe, lan_ip, &host_name, Some(port)));
                } else {
                    println!("address: LAN connections are turned off by policy");
                }
                match &cloud {
                    Some(c) => {
                        println!("{}", c.status());
                        if let Some(a) = c.active() {
                            println!("{}", a.label());
                        }
                    }
                    None => println!("not managed (no Glide Cloud policy)"),
                }
                println!("from anywhere: {}", away.as_ref().and_then(|a| a.reach().in_words()).map_or_else(|| "off".into(), |w| w.text));
            }
            "tailscale" | "peers" if !ctx.lan_allowed() => println!("LAN connections are turned off by policy, and Tailscale connections with them."),
            "tailscale" | "peers" => {
                let probe = crate::tailscale::probe_for_cli();
                print!(
                    "{}",
                    crate::tailscale::format_status_report(&probe, |_| false)
                );
            }
            "paired" => print_paired(&ctx.trust.list()),
            x if x.starts_with("unpair ") => match ctx.trust.remove(line.trim()[7..].trim()) {
                Ok(r) if r.is_empty() => eprintln!("no paired computer by that name or key"),
                Ok(r) => r.iter().for_each(|v| log(&format!("unpaired {} ({})", v.name, v.fingerprint()))),
                Err(e) => eprintln!("{e}"),
            },
            "quit" | "exit" => {
                // As in `Late::quit`.
                if let Some(c) = &cloud {
                    c.send_audit_now();
                }
                crate::host::privacy::quit();
                if let Some(c) = &cloud {
                    c.shutdown(Duration::from_secs(2));
                }
                slot.stop_current();
                std::thread::sleep(Duration::from_millis(300));
                crate::host::clipboard::secrets_gone(Duration::from_secs(2));
                return ExitCode::SUCCESS;
            }
            other => eprintln!("unknown command {other:?} (pair, paired, unpair NAME|KEY, status, tailscale, end, quit)"),
        }
    }
    // No console (stdin closed, e.g. started detached): keep serving.
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &[&str]) -> Result<Args, String> {
        parse(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn args() {
        assert_eq!(p(&[]).unwrap(), Args::default());
        let setup = p(&["--setup"]).unwrap();
        assert!(setup.setup && !setup.pair && !setup.allow_elevated);
        let a = p(&["--port", "7500", "--pair", "--bind", "192.168.1.5", "--bitrate", "20000", "--test-mode"]).unwrap();
        assert_eq!((a.port, a.pair, a.bind.as_deref(), a.bitrate, a.test_mode), (Some(7500), true, Some("192.168.1.5"), Some(20000), true));
        assert_eq!(p(&["--unpair", "MacBook"]).unwrap().unpair.as_deref(), Some("MacBook"));
        assert!(p(&["--tailscale-status"]).unwrap().tailscale_status);
        assert!(p(&["--tailscale-only"]).unwrap().tailscale_only);
        assert!(p(&["--no-tailscale"]).unwrap().no_tailscale);
        assert!(p(&["--allow-elevated"]).unwrap().allow_elevated);
        assert!(p(&["--tailscale-only", "--no-tailscale"]).is_err());
        assert!(p(&["--tailscale-only", "--bind", "192.168.1.5"]).is_err());
        assert!(p(&["--port"]).is_err());
        assert!(p(&["--port", "x"]).is_err());
        assert!(p(&["--bogus"]).is_err());
        assert_eq!(p(&["--help"]), Err(String::new()));
    }

    #[test]
    fn listens_on_ipv4_and_ipv6_with_one_port() {
        // On somebody's own PC, Windows would ask whether this program may listen on the network.
        if cfg!(windows) && std::env::var_os("CI").is_none() {
            return;
        }
        let v4 = listen("0.0.0.0:0").unwrap();
        let port = v4.local_addr().unwrap().port();
        if std::net::TcpListener::bind("[::1]:0").is_err() {
            return; // no IPv6 on this computer
        }
        let v6 = listen(&format!("[::]:{port}")).unwrap();
        assert_eq!(v6.local_addr().unwrap().port(), port);
        std::net::TcpStream::connect(("::1", port)).unwrap();
        v6.accept().unwrap();
    }

    #[test]
    fn tailscale_only_follows_the_address() {
        let a = |s: &str| s.parse::<std::net::SocketAddr>().unwrap();
        let v4 = [a("100.64.1.2:7421")];
        assert_eq!(tailscale_check(&v4, Ok(vec!["100.64.1.2:7421".into()])), TailscaleCheck::Keep);
        // The tailnet gave this PC a new address: rebind (the old listener is stopped first).
        assert_eq!(tailscale_check(&v4, Ok(vec!["100.64.9.9:7421".into()])), TailscaleCheck::Rebind);
        assert_eq!(tailscale_check(&v4, Ok(vec!["[fd7a:115c:a1e0::1]:7421".into()])), TailscaleCheck::Rebind);
        let v6 = [a("[fd7a:115c:a1e0::1]:7421")];
        assert_eq!(tailscale_check(&v6, Ok(vec!["[fd7a:115c:a1e0::1]:7421".into()])), TailscaleCheck::Keep);
        // Tailscale stopped: fail closed.
        assert_eq!(tailscale_check(&v4, Err("Tailscale is stopped".into())), TailscaleCheck::Stop("Tailscale is stopped".into()));
    }

    fn console_req(code: &str, seq: u64) -> PairRequest {
        PairRequest { code: code.into(), viewer_name: "Mac".into(), viewer_fingerprint: "f".into(), host_fingerprint: "h".into(), peer: "p".into(), seq }
    }

    /// Waits (bounded) until the console prompt belongs to pairing `seq`.
    fn wait_for_prompt(c: &ConsoleConfirm, seq: u64) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while c.pending.lock().unwrap().as_ref().map(|(s, _, _)| *s) != Some(seq) {
            assert!(std::time::Instant::now() < deadline, "prompt {seq} never registered");
            std::thread::yield_now();
        }
    }

    #[test]
    fn console_retry_keeps_its_prompt() {
        // Ordering 1: stale pairing S (claim 1) registers first; the same viewer retries (R,
        // claim 2) and then S is cancelled (it noticed it was replaced): S must not clear R's prompt.
        let c = Arc::new(ConsoleConfirm::default());
        let cancel_s = Arc::new(AtomicBool::new(false));
        let (c1, cs) = (c.clone(), cancel_s.clone());
        let s = std::thread::spawn(move || c1.confirm(&console_req("111 111", 1), cs));
        wait_for_prompt(&c, 1);
        let c2 = c.clone();
        let r = std::thread::spawn(move || c2.confirm(&console_req("222 222", 2), Arc::new(AtomicBool::new(false))));
        wait_for_prompt(&c, 2);
        cancel_s.store(true, Ordering::SeqCst);
        assert!(!s.join().unwrap());
        assert!(c.answer("222222"), "the retry's console prompt was wiped by the stale one");
        assert!(r.join().unwrap());
        assert!(c.pending.lock().unwrap().is_none());
    }

    #[test]
    fn console_delayed_older_confirm_keeps_the_retrys_prompt() {
        // Ordering 2: the retry R (claim 2) registers first; the stale pairing's confirm thread
        // (claim 1) only starts afterwards. It must not replace R's prompt.
        let c = Arc::new(ConsoleConfirm::default());
        let c2 = c.clone();
        let r = std::thread::spawn(move || c2.confirm(&console_req("222 222", 2), Arc::new(AtomicBool::new(false))));
        wait_for_prompt(&c, 2);
        // Already cancelled (it was replaced): returns once it has run its registration logic.
        assert!(!c.confirm(&console_req("111 111", 1), Arc::new(AtomicBool::new(true))));
        wait_for_prompt(&c, 2);
        // The prompt is still R's: the stale code is compared against R's and declines it.
        assert!(c.answer("111111"));
        assert!(!r.join().unwrap(), "R's prompt checked R's code, not the stale pairing's");
        // And with the right code:
        let c3 = c.clone();
        let r2 = std::thread::spawn(move || c3.confirm(&console_req("333 333", 4), Arc::new(AtomicBool::new(false))));
        wait_for_prompt(&c, 4);
        assert!(!c.confirm(&console_req("999 999", 3), Arc::new(AtomicBool::new(true))));
        assert!(c.answer("333 333"));
        assert!(r2.join().unwrap());
    }

    #[test]
    fn console_code_entry() {
        let c = Arc::new(ConsoleConfirm::default());
        assert!(!c.answer("123456"), "nothing pending");
        let req = PairRequest {
            code: "123 456".into(),
            viewer_name: "m".into(),
            viewer_fingerprint: "a".into(),
            host_fingerprint: "b".into(),
            peer: "x".into(),
            seq: 1,
        };
        let c2 = c.clone();
        let h = std::thread::spawn(move || c2.confirm(&req, Arc::new(AtomicBool::new(false))));
        while c.pending.lock().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!c.answer("pair"), "not an answer");
        assert!(c.answer("123 456"));
        assert!(h.join().unwrap());
    }
}

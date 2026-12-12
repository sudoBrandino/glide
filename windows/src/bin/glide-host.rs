//! glide-host: the Windows host — lets a Mac (glide-viewer) control this PC (docs/WINDOWS_HOST.md).
//!
//! Usage: glide-host [--port N] [--bind ADDR] [--pair] [--name NAME] [--bitrate KBPS] [--test-mode]
//!        glide-host --paired | --unpair NAME|KEY | --identity | --firewall-status | --version
//! Listens on TCP 7421. Tray menu: Pair New Mac…, Paired Macs, Quit. Console commands while
//! running: `pair`, `stop` (close the pairing window), `paired`, `unpair NAME|KEY`, `quit`; while a
//! pairing is waiting, type the 6-digit code shown on the Mac (or `no`) if no dialog appeared.
//!
//! A GUI-subsystem program: no console window, ever (from the Start menu, the Startup folder or
//! the Run key it logs to %LOCALAPPDATA%\Glide\host.log). Run from a terminal it attaches to the
//! terminal's console, so the printing flags and the console commands still work there
//! (`win::console`).
#![cfg_attr(windows, windows_subsystem = "windows")]

use glide::host::auth::{serve_until, Authed, HostCtx, LocalConfirm, PairRequest};
use glide::host::stream::{run_test_session, SessionSlot};
use glide::host::trust::{config_dir, load_or_create_identity, HostConfig, TrustStore, CONFIG_FILE, PAIRING_WINDOW};
use glide::host::{log, DEFAULT_PORT};
use std::io::BufRead;
use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const USAGE: &str = "usage: glide-host [options]

Lets a Mac running Glide Viewer see and control this PC.

  --port N          TCP port to listen on (default 7421; host.json \"port\")
  --bind ADDR       address to listen on (default all: 0.0.0.0 and [::]; host.json \"bind\")
  --tailscale-only  listen only on this PC's Tailscale IP(s) (host.json \"tailscaleOnly\")
  --no-tailscale    disable Tailscale-first status/display preference for this run
  --tailscale-status print local Tailscale status and discovered Mac peers, then exit
  --firewall-status print whether Windows Firewall lets a Mac reach this exe on its port
                    (allow=N block=N public=0|1 custom=0|1 and a summary), then exit
  --setup           show the Windows host setup dialog
  --pair            open the pairing window for 2 minutes at start (also: type `pair`)
  --name NAME       name shown on the Mac (default: the computer name; host.json \"name\")
  --bitrate KBPS    fixed video bitrate (default: automatic, ~30 Mbps at 1440p)
  --test-mode       handshake and ServerHello only: no screen capture, no input (diagnostics)
  --allow-elevated  run even as administrator (paired Macs could then control elevated windows)
  --paired          list paired Macs and exit
  --unpair NAME|KEY remove a paired Mac (by name or 64-hex key) and exit
  --identity        print this PC's key fingerprint and exit
  --version         print the version and exit

Files: %APPDATA%\\Glide\\host.json (paired viewers, port), %APPDATA%\\Glide\\host-identity.dpapi
(this PC's key, DPAPI-protected). GLIDE_CONFIG_DIR overrides the folder.
Tray icon: Pair New Mac…, Stop Pairing (while open), Paired Macs ▸ Remove…, Open config file, Quit.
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

/// Pairing confirmation on the console: the user types the code the Mac shows (or "no").
#[derive(Default)]
struct ConsoleConfirm {
    /// The waiting pairing: (its claim number `PairRequest::seq`, code, answer channel).
    pending: Mutex<Option<(u64, String, mpsc::Sender<bool>)>>,
    /// No console to type on (started from Explorer, the Startup folder or the Run key): a pairing
    /// that reaches the console (its dialog couldn't be shown) is declined at once.
    unavailable: bool,
}

impl ConsoleConfirm {
    /// A console line while a pairing waits. Returns true if it was consumed as the answer.
    fn answer(&self, line: &str) -> bool {
        let mut g = self.pending.lock().unwrap();
        let Some((_, code, tx)) = g.as_ref() else { return false };
        let typed: String = line.chars().filter(|c| c.is_ascii_digit()).collect();
        let want: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
        let ok = if line.trim().eq_ignore_ascii_case("no") {
            false
        } else if typed.len() == 6 {
            if typed != want {
                eprintln!("The code doesn't match: declining.");
            }
            typed == want
        } else {
            return false;
        };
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
            "\nPairing request from “{}” at {}\n  Mac key: {}\n  This PC: {}\nType the 6-digit code the Mac shows to allow it, or `no`:",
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
fn tray_tailscale_addr(probe: &glide::tailscale::Probe, port: u16) -> Option<String> {
    let st = probe.status()?;
    let pref = st.self_preferred_address()?;
    let mut s = glide::tailscale::format_host_port(pref, port);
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

impl Lan {
    /// Binds and serves every address (once; empty Ok = already listening). Returns what it
    /// listens on, or why nothing is listening (never Ok with nothing bound). The lock is held
    /// throughout, so concurrent calls can't both bind.
    fn start(&self) -> Result<Vec<String>, String> {
        let addrs = match self.tailscale_only {
            Some(port) => {
                let probe = glide::tailscale::probe();
                self.note_probe(&probe);
                glide::tailscale::host_bind_addrs(&probe, port)?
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
            match TcpListener::bind(a) {
                Ok(l) => {
                    listeners.push(l);
                    names.push(a.clone());
                }
                // [::] may share 0.0.0.0's port (dual-stack) or IPv6 may be off: not fatal.
                Err(e) if !self.explicit_bind && a.starts_with('[') => log(&format!("not listening on {a}: {e}")),
                Err(e) => return Err(format!("cannot listen on {a}: {e}")),
            }
        }
        if listeners.is_empty() {
            return Err(format!("not listening: could not bind {}", addrs.join(", ")));
        }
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
        let probe = glide::tailscale::probe();
        self.note_probe(&probe);
        let want = glide::tailscale::host_bind_addrs(&probe, port);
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
    fn note_probe(&self, probe: &glide::tailscale::Probe) {
        *self.ts_addr.lock().unwrap() = tray_tailscale_addr(probe, self.port);
    }

    /// Probes Tailscale again for the tray (not while LAN mode is off: nothing about Tailscale
    /// is probed then).
    fn refresh_tailscale(&self) {
        if self.show_tailscale && self.ctx.lan_allowed() {
            self.note_probe(&glide::tailscale::probe());
        } else {
            *self.ts_addr.lock().unwrap() = None;
        }
    }

    /// This PC's Tailscale address for the tray (None while LAN mode is off).
    #[cfg_attr(not(windows), allow(dead_code))] // the tray is Windows-only
    fn tailscale_address(&self) -> Option<String> {
        if self.ctx.lan_allowed() {
            self.ts_addr.lock().unwrap().clone()
        } else {
            None
        }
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
    use glide::cloud::{enroll, managed, settings, store};
    let Some(m) = managed::load() else { return true };
    if m.lan_forced_off() {
        return false;
    }
    let cached = m.has_cloud().then(|| {
        store::Store::new(dir, enroll::Kind::Host.file(), store::platform_seal())
            .load()
            .ok()
            .flatten()
            .filter(|e| e.cloud_url == m.cloud_url)
            .and_then(|e| e.settings)
    });
    settings::lan_allowed(cached.flatten().as_ref(), m.disable_lan_mode)
}

/// Managed-mode prompt where there is no dialog (non-Windows builds): every request needing
/// approval is declined.
#[cfg(not(windows))]
struct NoPrompt;

#[cfg(not(windows))]
impl glide::cloud::host::HostUi for NoPrompt {
    fn approve(&self, _o: &glide::cloud::api::SessionOffer, _cancel: Arc<AtomicBool>) -> glide::cloud::host::Approval {
        glide::cloud::host::Approval::Decline
    }
}

fn default_name() -> String {
    #[cfg(windows)]
    {
        glide::host::win::computer_name()
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "glide-host".into())
    }
}

fn print_paired(list: &[glide::host::trust::PairedViewer]) {
    if list.is_empty() {
        println!("No paired Macs. Run `glide-host --pair` and connect from the Mac.");
    }
    for v in list {
        println!("{}  {}  paired {}  key {}", v.name, v.fingerprint(), v.paired, v.key);
    }
}

/// A session's hold on the slot: `leave` (and the watcher's end) on drop, also on a panic.
struct SlotLease {
    slot: Arc<SessionSlot>,
    id: u64,
    done: Arc<AtomicBool>,
}

impl Drop for SlotLease {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        self.slot.leave(self.id);
    }
}

#[cfg(windows)]
const ELEVATED_REFUSAL: &str = "Glide Host was started as administrator (\"Run as administrator\", or a scheduled task set to \"Run with highest privileges\") and did not start.\n\nRunning elevated would let paired Macs control administrator windows. Start it as a normal user, or add --allow-elevated to its command line to accept that.";

#[cfg(windows)]
fn refusal_box(text: &str) {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND};
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Glide Host"), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
    }
}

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
                log(&format!("session {id}: the viewer is no longer authorized (unpaired, LAN mode off, or the managed session ended); ending the session"));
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
        glide::win::console::stdin_usable()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// `--firewall-status`: the setup window's read-only check, printed.
fn firewall_status(port: u16) -> ExitCode {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().unwrap_or_default();
        match glide::win::firewall::host_check(&exe, port) {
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

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    {
        // The setup window's elevated firewall step (one UAC prompt), before anything else: it
        // runs as administrator, which the host itself refuses.
        if argv.first().is_some_and(|a| a == glide::win::firewall::REPAIR_FLAG) {
            return ExitCode::from(glide::win::firewall::repair_main(&argv) as u8);
        }
        // Started from a terminal: print (and read console commands) there.
        glide::win::console::attach_parent();
    }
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
        println!("glide-host {} (protocol v{})", env!("CARGO_PKG_VERSION"), glide::protocol::PROTOCOL_VERSION);
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    if args.setup && glide::host::win::tray::request_setup() { return ExitCode::SUCCESS; }
    let Some(dir) = config_dir() else {
        eprintln!("glide-host: no configuration folder (%APPDATA% not set; set GLIDE_CONFIG_DIR)");
        return ExitCode::FAILURE;
    };
    if args.tailscale_status {
        if !cli_lan_allowed(&dir) {
            println!("LAN connections are turned off by policy, and Tailscale connections with them.");
            return ExitCode::SUCCESS;
        }
        let probe = glide::tailscale::probe_for_cli();
        print!(
            "{}",
            glide::tailscale::format_status_report(&probe, Some(&glide::tailscale::Os::MacOS), DEFAULT_PORT, |_| false)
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
            eprintln!("glide-host: {e} (fix or delete the file)");
            return ExitCode::FAILURE;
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
            eprintln!("glide-host: no paired Mac named or keyed {what:?}");
            return ExitCode::FAILURE;
        }
        for v in removed {
            println!("Removed {} ({}). A running glide-host ends its session within about a second.", v.name, v.fingerprint());
        }
        return ExitCode::SUCCESS;
    }
    // A network-facing host running as administrator would let paired Macs drive elevated
    // windows, past the UIPI boundary the non-elevated host relies on (docs/SECURITY).
    #[cfg(windows)]
    if run_as_administrator() {
        if !args.allow_elevated {
            eprintln!("glide-host: {ELEVATED_REFUSAL}");
            // Started from a shortcut, the Run key or a scheduled task there is no console to read.
            refusal_box(ELEVATED_REFUSAL);
            return ExitCode::FAILURE;
        }
        log("warning: running as administrator (--allow-elevated): paired Macs can control elevated windows");
    }
    let identity = match load_or_create_identity(&dir) {
        Ok((id, created)) => {
            if created {
                log(&format!("created this PC's key in {}", dir.display()));
            }
            id
        }
        Err(e) => {
            eprintln!("glide-host: {e}");
            return ExitCode::FAILURE;
        }
    };
    if args.identity {
        println!("{}", identity.fingerprint());
        return ExitCode::SUCCESS;
    }
    // Started from the Start menu, a Startup shortcut or the viewer there is no console: log to
    // %LOCALAPPDATA%\Glide\host.log (only the tray icon shows). From a terminal, log there.
    #[cfg(windows)]
    glide::viewer_log::start_as(HOST_LOG, &format!("glide-host {} (protocol v{})", env!("CARGO_PKG_VERSION"), glide::protocol::PROTOCOL_VERSION));
    let console_input = console_input();
    #[cfg(windows)]
    glide::win::console::ignore_ctrl_c();

    #[cfg(windows)]
    glide::host::win::set_dpi_awareness();
    let port = args.port.or(cfg.port).unwrap_or(DEFAULT_PORT);
    let bind = args.bind.clone().or(cfg.bind.clone());
    let prefer_tailscale = !args.no_tailscale && cfg.prefer_tailscale.unwrap_or(true);
    let tailscale_only = args.tailscale_only || cfg.tailscale_only.unwrap_or(false);
    let host_name = args.name.clone().or(cfg.name.clone()).unwrap_or_else(default_name);
    let console = Arc::new(ConsoleConfirm { unavailable: !console_input, ..Default::default() });
    #[cfg(windows)]
    let confirm: Arc<dyn LocalConfirm> = Arc::new(glide::host::win::confirm::DialogConfirm { fallback: console.clone() });
    #[cfg(not(windows))]
    let confirm: Arc<dyn LocalConfirm> = console.clone();
    let fp = identity.fingerprint();
    let ctx = Arc::new(HostCtx::new(identity, TrustStore::new(Some(cfg_path.clone()), cfg), confirm));

    // Tailscale-only fails closed: with Tailscale down nothing listens (Lan::start says why and
    // is retried); a managed host with LAN mode off still serves through Glide Cloud.
    let tailscale_only = tailscale_only && args.bind.is_none();
    let addrs = match &bind {
        Some(b) if b.contains(':') && !b.starts_with('[') => vec![format!("[{b}]:{port}")],
        Some(b) => vec![format!("{b}:{port}")],
        None => vec![format!("0.0.0.0:{port}"), format!("[::]:{port}")],
    };
    let explicit_bind = bind.is_some() && !tailscale_only;
    // Managed mode (Glide Cloud, docs/ENTERPRISE.md): the organization's policy, if any.
    let managed = glide::cloud::managed::load();
    if let Some(e) = managed.as_ref().and_then(|m| m.cloud_url_error.as_ref()) {
        // Still managed: a broken CloudURL must not turn LAN mode back on (fail closed, §6.7).
        log(&format!("managed CloudURL ignored ({e}); LAN connections stay off until it is fixed"));
    } else if !managed.as_ref().is_some_and(|m| m.has_cloud()) {
        // No CloudURL (any more): a revocation record from an earlier one stops applying (§6.7).
        use glide::cloud::{enroll, store};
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

    let slot: Arc<SessionSlot> = ctx.slot.clone();
    #[cfg(windows)]
    let opts = Arc::new(glide::host::win::session::SessionOpts { host_name: host_name.clone(), bitrate_kbps: args.bitrate });
    // Runs one authenticated session (LAN or managed) in the slot. `authorized` is asked every
    // second while it runs (`watch_authorization`).
    let run_session: Arc<dyn Fn(Authed, Box<dyn Fn() -> bool + Send>) + Send + Sync> = {
        let (slot, test_mode, host_name) = (slot.clone(), args.test_mode, host_name.clone());
        #[cfg(windows)]
        let opts = opts.clone();
        Arc::new(move |mut a: Authed, authorized: Box<dyn Fn() -> bool + Send>| {
            let id = a.conn_id;
            // A managed session takes the slot its agent reserved; a LAN session replaces a LAN
            // session but is refused while a managed one holds or reserved the slot.
            let stop = if a.grant.is_some() { slot.enter_managed(id) } else { slot.enter(id, Duration::from_secs(10)) };
            let Some(stop) = stop else {
                log(&format!("session {id}: refused (busy with a managed session)"));
                // Where ServerHello would come: AuthResult 5 (busy).
                let rec = a.sealer.seal(&glide::protocol::HostMsg::AuthResult { code: glide::protocol::AUTH_BUSY }.encode());
                let _ = std::io::Write::write_all(&mut &a.stream, &rec);
                glide::host::auth::close_gracefully(&a.stream);
                return;
            };
            // Only once the slot is ours: leaves it even if the session panics (else busy() stays
            // true and managed offers are declined), and ends the watcher.
            let _lease = SlotLease { slot: slot.clone(), id, done: Arc::new(AtomicBool::new(false)) };
            watch_authorization(id, authorized, stop.clone(), _lease.done.clone());
            if test_mode {
                run_test_session(a, &host_name, stop);
            } else {
                #[cfg(windows)]
                glide::host::win::session::run(a, &opts, &|| true, stop);
                #[cfg(not(windows))]
                {
                    log("screen capture is only implemented on Windows; running as --test-mode");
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
                let rec = a.sealer.seal(&glide::protocol::HostMsg::AuthResult { code: glide::protocol::AUTH_BUSY }.encode());
                let _ = std::io::Write::write_all(&mut &a.stream, &rec);
                glide::host::auth::close_gracefully(&a.stream);
                return;
            }
            let (ctx2, key) = (ctx.clone(), a.viewer_key);
            run_session(a, Box::new(move || ctx2.trust.is_paired(&key) && ctx2.lan_allowed()));
        })
    };
    let lan = Arc::new(Lan {
        addrs,
        tailscale_only: tailscale_only.then_some(port),
        explicit_bind,
        last_err: Mutex::new(None),
        bound: Mutex::new(Vec::new()),
        ctx: ctx.clone(),
        on_authed: on_authed.clone(),
        port,
        show_tailscale: prefer_tailscale || tailscale_only,
        ts_addr: Mutex::new(None),
    });

    // Managed mode: enroll, hub, approval prompts, relayed sessions.
    let local_disable = managed.as_ref().is_some_and(|m| m.disable_lan_mode);
    let cloud = match (managed.filter(|m| m.has_cloud()), glide::cloud::platform_http()) {
        (Some(m), Some(http)) => {
            use glide::cloud::{enroll, host as chost, settings, store};
            let facts = enroll::DeviceFacts {
                kind: enroll::Kind::Host,
                public_key: ctx.identity.public(),
                name: m.device_name.clone().unwrap_or_else(|| host_name.clone()),
                os_version: glide::cloud::os_version(),
                app_version: settings::app_version().into(),
            };
            log(&format!("managed by Glide Cloud at {}", m.cloud_url));
            let st = store::Store::new(&dir, enroll::Kind::Host.file(), store::platform_seal());
            #[cfg(windows)]
            let ui: Arc<dyn chost::HostUi> = Arc::new(glide::host::win::confirm::CloudPrompt);
            #[cfg(not(windows))]
            let ui: Arc<dyn chost::HostUi> = Arc::new(NoPrompt);
            let hooks = chost::HostHooks {
                busy: Box::new({
                    let slot = slot.clone();
                    move || slot.busy()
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
                        let a = glide::host::auth::accept_relay(stream, &active.session_id, &ctx).map_err(|e| e.to_string())?;
                        log(&format!("managed session {}: {} is connected", active.session_id, active.user.log_label()));
                        active.authenticated();
                        let live = active.clone();
                        run_session(a, Box::new(move || live.live()));
                        Ok(())
                    }
                }),
                settings: Box::new({
                    let (ctx, lan) = (ctx.clone(), lan.clone());
                    move |s: &glide::cloud::Settings| {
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
        glide::tailscale::probe()
    } else {
        glide::tailscale::Probe::NotInstalled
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
                let lan_ip = if tailscale_only { None } else { glide::setup::local_ipv4_toward(None) };
                let summary = glide::tailscale::format_this_pc_summary(&ts_probe, lan_ip, &host_name, Some(port));
                log(&format!("connect from your Mac: {summary}"));
            }
            Err(e) if tailscale_only => lan.note_err(format!("{e}; retrying every minute")),
            Err(e) => {
                eprintln!("glide-host: {e}");
                #[cfg(windows)]
                if args.setup { refusal_box(&e); }
                return ExitCode::FAILURE;
            }
        }
        let paired = ctx.trust.list();
        if paired.is_empty() && !args.pair {
            let typed = if console_input { ", type `pair` here" } else { "" };
            log(&format!("no paired Mac yet: choose Pair New Mac… in the tray menu{typed} (or start with --pair), then connect from the Mac"));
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
    #[cfg(windows)]
    {
        use glide::host::win::tray::{start, TrayActions};
        let (c1, c2, c3, c4, c5, c7, slot2) = (ctx.clone(), ctx.clone(), ctx.clone(), ctx.clone(), ctx.clone(), ctx.clone(), slot.clone());
        let (k1, k2, k3, k4) = (cloud.clone(), cloud.clone(), cloud.clone(), cloud.clone());
        let lan_tray = lan.clone();
        let listener = lan.clone();
        let policy = ctx.clone();
        let local_address = if !ctx.lan_allowed() {
            host_name.clone()
        } else if tailscale_only {
            "Tailscale only".to_string()
        } else if explicit_bind {
            join_addrs(&lan.listening())
        } else {
            glide::setup::local_ipv4_toward(None).map(|ip| ip.to_string()).unwrap_or_else(|| host_name.clone())
        };
        start(TrayActions {
            port,
            local_address,
            lan_allowed: Box::new(move || policy.lan_allowed()),
            listening: Box::new(move || !listener.listening().is_empty()),
            show_setup: args.setup || args.pair,
            custom_start: std::env::args_os().skip(1).any(|arg| arg != "--setup" && arg != "--pair"),
            pair: Box::new(move || {
                if c1.open_pairing(PAIRING_WINDOW) {
                    log("pairing window open for 2 minutes (Pair New Mac…): connect from the Mac now");
                }
            }),
            stop_pairing: Box::new(move || c7.close_pairing()),
            pairing_allowed: Box::new(move || c5.local_pairing_allowed()),
            tailscale_address: Box::new(move || if explicit_bind { None } else { lan_tray.tailscale_address() }),
            cloud_status: Box::new(move || k1.as_ref().map(|c| c.status())),
            cloud_session: Box::new(move || k2.as_ref().and_then(|c| c.active()).map(|a| a.label())),
            end_session: Box::new(move || {
                if let Some(c) = &k3 {
                    c.end_session();
                }
            }),
            pairing_left: Box::new(move || c2.window.remaining(std::time::Instant::now()).map(|d| d.as_secs())),
            paired: Box::new(move || c3.trust.list().into_iter().map(|v| (v.name.clone(), v.fingerprint(), v.key.clone())).collect()),
            unpair: Box::new(move |key| match c4.trust.remove(key) {
                Ok(r) => r.iter().for_each(|v| log(&format!("unpaired {} ({})", v.name, v.fingerprint()))),
                Err(e) => log(&format!("unpair failed: {e}")),
            }),
            config_path: cfg_path.clone(),
            quit: Box::new(move || {
                log("quitting");
                if let Some(c) = &k4 {
                    // Ends the managed session and sends queued audit events (bounded).
                    c.shutdown(Duration::from_secs(2));
                }
                slot2.stop_current();
                std::thread::sleep(Duration::from_millis(300));
                std::process::exit(0);
            }),
        });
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
                    log("pairing window open for 2 minutes: connect from the Mac now");
                }
            }
            "stop" => ctx.close_pairing(),
            "end" => match cloud.as_ref().and_then(|c| c.active()) {
                Some(_) => cloud.as_ref().unwrap().end_session(),
                None => eprintln!("no managed session is running"),
            },
            "status" => {
                if ctx.lan_allowed() {
                    let probe = if prefer_tailscale || tailscale_only { glide::tailscale::probe() } else { glide::tailscale::Probe::NotInstalled };
                    let lan_ip = if tailscale_only { None } else { glide::setup::local_ipv4_toward(None) };
                    println!("address: {}", glide::tailscale::format_this_pc_summary(&probe, lan_ip, &host_name, Some(port)));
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
            }
            "tailscale" | "peers" if !ctx.lan_allowed() => println!("LAN connections are turned off by policy, and Tailscale connections with them."),
            "tailscale" | "peers" => {
                let probe = glide::tailscale::probe_for_cli();
                print!(
                    "{}",
                    glide::tailscale::format_status_report(&probe, Some(&glide::tailscale::Os::MacOS), DEFAULT_PORT, |_| false)
                );
            }
            "paired" => print_paired(&ctx.trust.list()),
            x if x.starts_with("unpair ") => match ctx.trust.remove(line.trim()[7..].trim()) {
                Ok(r) if r.is_empty() => eprintln!("no paired Mac by that name or key"),
                Ok(r) => r.iter().for_each(|v| log(&format!("unpaired {} ({})", v.name, v.fingerprint()))),
                Err(e) => eprintln!("{e}"),
            },
            "quit" | "exit" => {
                if let Some(c) = &cloud {
                    c.shutdown(Duration::from_secs(2));
                }
                slot.stop_current();
                std::thread::sleep(Duration::from_millis(300));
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

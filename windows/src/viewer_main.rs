//! The viewer: `Glide.exe --session <id>` (one saved computer, started by the app on Connect) and
//! `Glide.exe --viewer [options]` (the old glide-client command line, which `glide-client.exe`
//! forwards to). One connection per process.
//!
//! Usage: Glide.exe --viewer [host[:port] [--no-listen] | --listen [PORT] | --connection NAME]
//!                     [--mode fast|sharp|hybrid] [--no-ctrl-as-cmd] [--bench SECONDS] [--probe]
//!                     [--forget-host] [--identity] [--list-connections]
//! With no target, the viewer uses %APPDATA%\Glide\config.json (default: listen on 7420). With
//! the Mac's address it dials the Mac, and also listens where that computer uses reverse connect.
//! Security v2: no passwords; the viewer pairs with the host once (docs/PROTOCOL.md §2).
//!
//! Glide.exe is a GUI-subsystem program: no console window, ever. Run from a terminal it attaches
//! to the terminal's console, so the printing flags still print (`win::console`).

use crate::config::{self, Store, TargetSpec};
use crate::connections;
use crate::net::{Auth, Connection, PairPrompt, PairingUi};
use crate::protocol::{self, ClientMsg, Mode};
use std::process::ExitCode;
use std::sync::Arc;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Args {
    host: Option<String>,
    /// None = config, else automatic (hybrid if this machine decodes HEVC 4:4:4, else fast).
    mode: Option<Mode>,
    /// None = config (default on).
    ctrl_as_cmd: Option<bool>,
    bench: Option<f64>,
    /// Start in latency test mode (docs/LATENCY.md).
    latency_test: bool,
    probe: bool,
    /// Reverse-connect: listen on this port and let the host dial in (with a host: the port
    /// both mode listens on).
    listen: Option<u16>,
    /// With a host: dial only, don't also listen for the Mac.
    no_listen: bool,
    /// Open the setup dialog (also opens by itself when nothing is set up yet).
    setup: bool,
    /// Started by the setup dialog (install / new settings): don't open it again.
    after_setup: bool,
    /// Remove the pinned host key for the target (unpair) and exit.
    forget_host: bool,
    /// Print this viewer's key fingerprint and exit.
    identity: bool,
    /// Clipboard sync (GUI viewer only). None = config ("clipboard", default on); --no-clipboard.
    clipboard: Option<bool>,
    /// Headless Win32 clipboard self-test (no connection).
    clipboard_selftest: bool,
    /// Also sync clipboard content marked private (password managers).
    clipboard_sync_secrets: bool,
    /// Audio playback. None = config ("audio", default on); --no-audio.
    audio: Option<bool>,
    no_udp: bool,
    /// Headless WASAPI check (plays digital silence only), seconds.
    audio_selftest: Option<f64>,
    /// Use this saved connection (id, name or address) and make it the active one.
    connection: Option<String>,
    /// Print the saved connections and exit.
    list_connections: bool,
    /// Started by Windows at sign-in (the Run value): open paused unless config
    /// `connect_at_signin` (see `signin`).
    startup: bool,
    /// Print discovered Tailscale peers (or prefer Tailscale when combined with a target).
    tailscale: bool,
    /// Print what Windows Firewall says about this exe and the listen port, then exit.
    firewall_status: bool,
    /// Disable Tailscale-first resolution for this run.
    no_tailscale: bool,
    /// `--session ID`: started by the Glide app on Connect. Connects to the saved computer at once
    /// (no setup dialog, no tray icon: the app owns those), reports to the app over its pipe.
    /// `org` = the organization's computers (managed mode): opens this process's own
    /// Connections window with the organization list.
    session: Option<String>,
    /// `--session ID --incoming`: started by the app for a Mac that dialed this PC; the socket
    /// comes on stdin (`win::reverse`). Hidden: only the app passes it.
    incoming: bool,
}

const USAGE: &str = "usage: Glide.exe --viewer [host[:port] [--no-listen] | --listen [PORT] | --connection NAME] [options...]
       (glide-client.exe [options...] runs this; with no options it opens the Glide app)

  (no target)        dial the saved host, also listening if \"accept_incoming\" is true.
                     Without a saved host, listen on \"listen_port\" (default 7420)
  host[:port]        dial a Glide host (default port 7420) and also listen on 7420 (or
                     --listen PORT), so the Mac can connect when the network only allows Mac -> PC;
                     one connection at a time
  --no-listen        with a host: dial only
  --listen [PORT]    reverse connect: listen on 0.0.0.0:PORT (default 7420) and let the host
                     dial in (glide-host --connect); same protocol
  --connection NAME  use a saved connection (name, id or address; see the Connections window)
                     and make it the default for later launches too
  --list-connections print the saved connections and exit
  --tailscale        print local Tailscale status and the computers found there, then exit
                     (with a host: prefer Tailscale for this run)
  --no-tailscale     don't use Tailscale-first address resolution for this run
  --firewall-status  print whether Windows Firewall lets others reach this exe on the listen
                     port (allow=N block=N public=0|1 and a summary), then exit
  --mode M           fast = 4:2:0 only; sharp = 4:4:4 every frame; hybrid = 4:2:0 while moving +
                     4:4:4 refinement at rest. Default: config, else hybrid if this PC decodes
                     HEVC 4:4:4, else fast
  --no-ctrl-as-cmd   don't map Ctrl->Cmd / Win->Control (also --ctrl-as-cmd to force it on)
  --no-clipboard     don't sync the clipboard (text + images) with the host (config: \"clipboard\")
  --forget-host      unpair: forget the host key pinned for the target, then exit (the next
                     connection pairs again; pairing must be allowed there)
  --identity         print this viewer's key fingerprint (shown on the other computer while pairing) and exit
  --version          print the version and protocol version, then exit
  --no-udp           keep video on TCP (config udp_video)
  --no-audio         don't stream the other computer's sound (config \"audio\"; Ctrl+Alt+Shift+A mutes)
  --audio-selftest [SECONDS]
                     headless: open the default output device and run the audio path on
                     digital silence (inaudible) for N seconds (default 3); print JSON
  --clipboard-sync-secrets  also send clipboard content that password managers mark private
                     (default: respected, not sent). Env GLIDE_CLIPBOARD_SYNC_SECRETS=1, or config
                     \"clipboard_sync_secrets\": true
  --bench SECONDS    headless: connect, decode for N seconds, print one JSON line
  --probe            print decoder capabilities as JSON (no connection)
  --latency-test     start in latency test mode: read the host's block-code test pattern
                     (glide-probe --pattern-only on a Mac) back from the decoded picture and
                     report true glass-to-glass latency (Ctrl+Alt+Shift+L toggles; docs/LATENCY.md)
  --clipboard-selftest  exercise the Win32 clipboard path headlessly (no connection; run over SSH)

Config: %APPDATA%\\Glide\\config.json (GLIDE_CONFIG_DIR overrides the folder). Pairing: the
first connection to a host shows a 6-digit code: type it there, or check that the host shows the same
one, and confirm here.
The viewer's key is identity.dpapi next to the config (only this Windows account can use it).
Builds with the `test-hooks` feature only: GLIDE_PAIR_CONFIRM=yes|no answers the pairing prompt
non-interactively (tests, --bench); release builds ignore it (pipe `y` into --bench instead).

Viewer hotkeys (handled locally, never sent to the other computer; F11 / Alt+Enter also toggle fullscreen):";

/// `--session org`: the organization's computers (managed mode), picked in this process.
pub const ORG_SESSION: &str = "org";

fn parse_args_from(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.into_iter().peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--password" => {
                // v1 option: accepted (old launchers) but ignored.
                let _ = it.next();
                eprintln!("note: --password is ignored: Glide v2 pairs keys instead of using a password");
            }
            "--mode" => {
                let v = it.next().unwrap_or_default();
                a.mode = Some(config::mode_from_str(&v).ok_or("--mode must be fast, sharp or hybrid")?);
            }
            "--no-ctrl-as-cmd" => a.ctrl_as_cmd = Some(false),
            "--ctrl-as-cmd" => a.ctrl_as_cmd = Some(true),
            "--forget-host" => a.forget_host = true,
            "--identity" => a.identity = true,
            "--no-clipboard" => a.clipboard = Some(false),
            "--clipboard-selftest" => a.clipboard_selftest = true,
            "--clipboard-sync-secrets" => a.clipboard_sync_secrets = true,
            "--bench" => {
                let v = it.next().ok_or("--bench needs SECONDS")?;
                a.bench = Some(v.parse::<f64>().map_err(|_| format!("bad --bench value {v}"))?);
            }
            "--probe" => a.probe = true,
            "--no-listen" => a.no_listen = true,
            "--setup" => a.setup = true,
            "--after-setup" => a.after_setup = true,
            "--latency-test" => a.latency_test = true,
            "--no-udp" => a.no_udp = true,
            "--no-audio" => a.audio = Some(false),
            "--audio-selftest" => {
                let secs = match it.peek() {
                    Some(v) if v.parse::<f64>().is_ok() => it.next().unwrap().parse().unwrap(),
                    _ => 3.0,
                };
                a.audio_selftest = Some(secs);
            }
            "--listen" => {
                // Optional PORT argument.
                let port = match it.peek() {
                    Some(v) if v.parse::<u16>().is_ok() => it.next().unwrap().parse().unwrap(),
                    _ => protocol::DEFAULT_PORT,
                };
                a.listen = Some(port);
            }
            crate::reverse::INCOMING_FLAG => a.incoming = true,
            "--session" => a.session = Some(it.next().filter(|v| !v.trim().is_empty()).ok_or("--session needs a computer id")?),
            "--connection" => a.connection = Some(it.next().filter(|v| !v.trim().is_empty()).ok_or("--connection needs NAME")?),
            "--list-connections" => a.list_connections = true,
            "--tailscale" => a.tailscale = true,
            "--firewall-status" => a.firewall_status = true,
            "--no-tailscale" => a.no_tailscale = true,
            crate::signin::STARTUP_FLAG => a.startup = true,
            "-h" | "--help" | "/?" => return Err(String::new()),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s => {
                if a.host.is_some() {
                    return Err(format!("unexpected argument {s}"));
                }
                a.host = Some(s.to_string());
            }
        }
    }
    if let Some(id) = a.session.clone() {
        if a.connection.is_some() || a.host.is_some() || a.listen.is_some() {
            return Err("--session picks the target: don't also give a host, --listen or --connection".into());
        }
        if id != ORG_SESSION {
            a.connection = Some(id);
        }
    }
    if a.incoming && a.session.as_deref().is_none_or(|id| id == ORG_SESSION) {
        return Err(format!("{} is only for a saved computer's --session", crate::reverse::INCOMING_FLAG));
    }
    if a.connection.is_some() && (a.host.is_some() || a.listen.is_some()) {
        return Err("--connection picks the target: don't also give a host or --listen".into());
    }
    if a.tailscale && a.no_tailscale {
        return Err("--tailscale and --no-tailscale cannot be combined".into());
    }
    Ok(a)
}

/// `--connection`: make the saved connection matching `query` the active one (so it is also the
/// default for later launches). Returns its name; the error lists what is saved.
fn use_connection(c: &mut config::Config, query: &str) -> Result<String, String> {
    let Some(s) = connections::find(c, query) else {
        let names: Vec<String> = c.connections.iter().filter(|s| s.is_supported()).map(|s| format!("“{}”", s.name)).collect();
        return Err(if names.is_empty() {
            format!("no saved connection “{query}” (none saved yet: add one with Computers… in the Glide or tray menu)")
        } else {
            format!("no saved connection “{query}”; saved: {}", names.join(", "))
        });
    };
    let (id, name) = (s.id.clone(), s.name.clone());
    connections::activate(c, &id)?;
    Ok(name)
}

/// `--list-connections`: one line per saved connection, `*` marking the active one.
fn connections_text(c: &config::Config) -> String {
    if c.connections.is_empty() {
        return "no saved connections (add one with Computers… in the Glide or tray menu)\n".into();
    }
    let mut out = String::new();
    for s in &c.connections {
        let active = if c.active_connection.as_deref() == Some(s.id.as_str()) { '*' } else { ' ' };
        let mut notes = Vec::new();
        if let Some(g) = &s.group {
            notes.push(format!("group {g}"));
        }
        if !s.is_supported() {
            notes.push(format!("{} (not supported here)", s.platform));
        } else if s.pairing(c).is_some() {
            notes.push("paired".into());
        } else {
            notes.push("not paired".into());
        }
        out.push_str(&format!("{active} {:<4} {}  —  {}  ({})\n", s.id, s.name, s.address_label(), notes.join(", ")));
    }
    out
}

/// Console pairing prompt (headless --bench, non-Windows). GLIDE_PAIR_CONFIRM=yes|no answers it
/// in `test-hooks` builds.
struct ConsolePairing;

impl PairingUi for ConsolePairing {
    fn confirm(&self, p: &PairPrompt) -> bool {
        eprintln!("PAIRING with {} — code {}  (host key {}, this viewer {})", p.peer, p.code, p.host_fingerprint, p.viewer_fingerprint);
        if let Some(v) = crate::util::test_hook("GLIDE_PAIR_CONFIRM") {
            let yes = matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "y" | "yes");
            eprintln!("GLIDE_PAIR_CONFIRM={v}: {}", if yes { "codes match" } else { "declined" });
            return yes;
        }
        use std::io::Write;
        eprint!("{} Was it accepted, or the same? [y/N] ", crate::net::PAIR_CODE);
        let _ = std::io::stderr().flush();
        let mut s = String::new();
        let _ = std::io::stdin().read_line(&mut s);
        matches!(s.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }
}

/// Managed mode (Glide Cloud, docs/ENTERPRISE.md): with a Glide policy, enroll this viewer and
/// connect to the organization in the background (sign-in and hosts are in the tray and the
/// Connections window). `DisableLANMode` alone just turns LAN connections off.
#[cfg(windows)]
fn start_managed_mode(cfg_dir: Option<&std::path::Path>, identity: &crate::identity::Identity) {
    use crate::cloud::{enroll, managed, settings, store, viewer::ViewerAgent};
    // No CloudURL (any more): a revocation record from an earlier one stops applying (§6.7).
    let forget_revoked = || {
        if let Some(dir) = cfg_dir {
            store::Store::new(dir, enroll::Kind::Viewer.file(), store::platform_seal()).forget_revoked();
        }
    };
    let Some(m) = managed::load() else { return forget_revoked() };
    // Fail closed (§6.7): with a CloudURL that can't be used, the org's settings are unknown.
    let no_cloud_service = m.has_cloud() && (cfg_dir.is_none() || crate::cloud::platform_http().is_none());
    crate::win::managed::set_local_lan_off(m.lan_forced_off() || no_cloud_service);
    if m.disable_lan_mode {
        eprintln!("LAN connections are turned off by policy (DisableLANMode)");
    }
    if let Some(e) = &m.cloud_url_error {
        // Not unmanaged: a broken CloudURL must not turn LAN mode back on.
        eprintln!("warning: managed CloudURL ignored ({e}); LAN connections stay off until it is fixed");
        return;
    }
    if !m.has_cloud() {
        return forget_revoked();
    }
    let (Some(dir), Some(http)) = (cfg_dir, crate::cloud::platform_http()) else { return };
    eprintln!("managed by Glide Cloud at {}", m.cloud_url);
    let facts = enroll::DeviceFacts {
        kind: enroll::Kind::Viewer,
        identity: identity.clone(),
        name: m.device_name.clone().unwrap_or_else(client_name),
        os_version: crate::cloud::os_version(),
        app_version: settings::app_version().into(),
    };
    let st = store::Store::new(dir, enroll::Kind::Viewer.file(), store::platform_seal());
    let agent = ViewerAgent::new(m, st, http);
    agent.start(facts);
    crate::win::managed::init(Some(agent));
}

/// `--bench`: the same organization limits as the window, from the managed configuration and the
/// cached org settings (no cloud connection here). (LAN allowed, pairing a new host allowed).
pub(crate) fn bench_policy(cfg_dir: Option<&std::path::Path>) -> (bool, bool) {
    bench_policy_with(crate::cloud::managed::load().as_ref(), cfg_dir, crate::cloud::store::platform_seal())
}

/// `bench_policy` for a given managed configuration and sealing (tests). Cached settings count
/// only from a usable enrollment or a revocation record for the CloudURL (`cached_policy`).
fn bench_policy_with(m: Option<&crate::cloud::managed::ManagedConfig>, cfg_dir: Option<&std::path::Path>, seal: std::sync::Arc<dyn crate::cloud::store::Seal>) -> (bool, bool) {
    use crate::cloud::{enroll, settings, store};
    let st = cfg_dir.map(|dir| store::Store::new(dir, enroll::Kind::Viewer.file(), seal));
    settings::cached_policy(m, st.as_ref())
}

fn client_name() -> String {
    // Shells on Linux don't pass HOSTNAME on to programs.
    #[cfg(target_os = "linux")]
    if let Some(n) = std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) {
        return n;
    }
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "glide-client".into())
}

/// What the arguments and the config file say about the clipboard. The file is read again when it has
/// changed, so a session under way follows it. A setting that can't be understood means: don't share.
#[cfg(all(target_os = "linux", feature = "linux-desktop"))]
fn clipboard_sharing(path: Option<std::path::PathBuf>, c: &config::Config, mut on: Option<bool>, secrets: bool) -> impl FnMut(bool) -> crate::linux::viewer::ClipboardSharing {
    /// The file may be in the middle of being written: that long it stays as it was.
    const TRIES: u32 = 3;
    let sharing = move |on: Option<bool>, c_on: bool, c_secrets: bool| crate::linux::viewer::ClipboardSharing { on: on.unwrap_or(c_on), secrets: secrets || c_secrets };
    // Inode and size too: two changes can be within the clock's resolution.
    let stamp = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.modified().ok(), std::os::unix::fs::MetadataExt::ino(&m), m.len()));
    // Only these two: something wrong elsewhere in the file changes nothing about them.
    let read = |p: &std::path::Path| {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()?;
        let v = v.as_object()?;
        Some((v.get("clipboard").map_or(Some(true), |b| b.as_bool()).unwrap_or(false), v.get("clipboard_sync_secrets").and_then(|b| b.as_bool()).unwrap_or(false)))
    };
    let (c_on, c_secrets) = match path.as_deref().filter(|p| p.try_exists().unwrap_or(true)) {
        Some(p) => read(p).unwrap_or((false, false)),
        None => (c.clipboard, c.clipboard_sync_secrets),
    };
    let mut now = sharing(on, c_on, c_secrets);
    let mut seen = path.as_deref().and_then(stamp);
    let mut tries = 0;
    move |switched| {
        // The switch in the menu, which is in the file, has the last word.
        if switched && on.take().is_some() {
            seen = None;
        }
        let Some(p) = path.as_deref() else { return now };
        let Some(s) = stamp(p).filter(|s| Some(*s) != seen) else { return now };
        match read(p) {
            Some((c_on, c_secrets)) => now = sharing(on, c_on, c_secrets),
            None if tries + 1 < TRIES => {
                tries += 1;
                return now;
            }
            None => {
                crate::viewer_log!("the settings can't be read any more: clipboard sync is off");
                now = sharing(on, false, false);
            }
        }
        (seen, tries) = (Some(s), 0);
        now
    }
}

/// Shows the other computer in a window (Linux).
#[cfg(all(target_os = "linux", feature = "linux-desktop"))]
fn linux_window(
    store: Store,
    identity: crate::identity::Identity,
    (target, pin_target, pin_fallback): (TargetSpec, String, Option<String>),
    (label, id): (String, Option<String>),
    prefer_tailscale: bool,
    ctrl_as_cmd: bool,
    hello: ClientMsg,
    (clipboard_arg, secrets_arg): (Option<bool>, bool),
) -> ExitCode {
    use crate::linux::viewer;
    let (TargetSpec::Connect(host) | TargetSpec::Both { host, .. }) = target else {
        eprintln!("say which computer to connect to: glide connect ADDRESS");
        return ExitCode::from(2);
    };
    let (lan_allowed, pairing_allowed) = bench_policy(store.dir.as_deref());
    let caps = if let ClientMsg::ClientHello { codec_caps, .. } = &hello { *codec_caps } else { 0 };
    let o = viewer::Options {
        label,
        id,
        ctrl_as_cmd,
        udp_video: caps & protocol::CAP_UDP_VIDEO != 0,
        clipboard: Box::new(clipboard_sharing(store.path(), &store.config, clipboard_arg, secrets_arg)),
        audio: caps & protocol::CAP_AUDIO_PCM != 0,
        store,
        lan_allowed,
        pairing_allowed,
    };
    let connector = viewer::Connector { target: viewer::Target::Connect(host), identity, pin_target, pin_fallback, hello, prefer_tailscale, incoming: None };
    let mut held = viewer::Held::default();
    let ended = viewer::run(connector, o, &mut held);
    if let Err(e) = &ended {
        eprintln!("{e}");
    }
    held.wait(|| eprintln!("What you copied on the other computer can still be pasted. Glide ends when you copy something else (or press Ctrl+C)."));
    if ended.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The viewer's `main`, with its arguments (`Glide.exe --viewer ARGS…` / `--session ID ARGS…`).
/// The caller (the Glide.exe dispatcher) has already handled `--repair-firewall` and attached to
/// the parent console.
pub fn main(argv: Vec<String>) -> ExitCode {
    // Physical pixels everywhere (monitor sizes for ClientHello/ViewSize, window, swap chain).
    #[cfg(windows)]
    crate::win::set_dpi_awareness();
    if argv.iter().any(|a| a == "--version" || a == "-V") {
        println!("{}", crate::version::banner());
        return ExitCode::SUCCESS;
    }
    let args = match parse_args_from(argv) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("error: {e}");
            }
            eprintln!("{USAGE}\n{}", crate::hotkeys::help());
            return ExitCode::from(2);
        }
    };

    #[cfg(windows)]
    crate::win::clipboard::set_sync_secrets(
        args.clipboard_sync_secrets || std::env::var("GLIDE_CLIPBOARD_SYNC_SECRETS").is_ok_and(|v| v == "1"),
    );

    if args.clipboard_selftest {
        #[cfg(windows)]
        {
            return match crate::win::clipboard::selftest() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::from(1)
                }
            };
        }
        #[cfg(not(windows))]
        {
            eprintln!("--clipboard-selftest is only available on Windows");
            return ExitCode::from(1);
        }
    }

    if args.probe {
        #[cfg(windows)]
        {
            println!("{}", crate::win::probe::run_json());
            return ExitCode::SUCCESS;
        }
        #[cfg(not(windows))]
        {
            eprintln!("--probe is only available on Windows");
            return ExitCode::from(1);
        }
    }

    if args.firewall_status {
        #[cfg(windows)]
        {
            let port = Store::open(config::config_dir()).0.config.listen_port;
            let exe = std::env::current_exe().unwrap_or_default();
            return match crate::win::firewall::viewer_check(&exe, port) {
                Ok(st) => {
                    println!("allow={} block={} public={}", st.allow, st.block, u8::from(st.public));
                    println!("{} (TCP {port}, {})", st.describe(), exe.display());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::from(1)
                }
            };
        }
        #[cfg(not(windows))]
        {
            eprintln!("--firewall-status is only available on Windows");
            return ExitCode::from(1);
        }
    }

    if let Some(secs) = args.audio_selftest {
        #[cfg(windows)]
        {
            println!("{}", crate::win::audio::selftest_json(secs));
            return ExitCode::SUCCESS;
        }
        #[cfg(not(windows))]
        {
            let _ = secs;
            eprintln!("--audio-selftest is only available on Windows");
            return ExitCode::from(1);
        }
    }

    #[cfg_attr(not(windows), allow(unused_variables))]
    let gui = args.bench.is_none() && !args.list_connections && !args.forget_host && !args.identity;
    #[cfg_attr(not(windows), allow(unused_variables))]
    let explicit_target = args.host.is_some() || args.listen.is_some() || args.connection.is_some() || args.session.is_some();
    // No target, no printing flag: the old glide-client.exe opened from the Start menu or at
    // sign-in. That is the Glide app now (its computer list, its tray icon).
    #[cfg(windows)]
    if gui && !explicit_target && !args.tailscale {
        let launch = crate::app_args::AppLaunch { background: args.startup, ..Default::default() };
        return crate::win::glide_app::main(launch);
    }
    #[cfg(windows)]
    if gui {
        crate::viewer_log::start();
    }

    if gui {
        config::config_dir().inspect(|d| crate::files::staging::start(d));
    }

    // Persistent settings.
    let (mut store, warnings) = Store::open(config::config_dir());
    for w in &warnings {
        crate::viewer_log!("warning: {w}");
    }
    #[cfg(windows)]
    if store.read_only() && args.bench.is_none() && !args.list_connections && !args.forget_host && !args.identity {
        crate::win::setup::show_config_warning(&warnings.join("\n"));
    }
    let cfg_dir = store.dir.clone();
    for v in crate::util::ignored_test_hooks() {
        eprintln!("note: {v} is ignored (test hooks are only in builds with the test-hooks feature)");
    }
    #[cfg(windows)]
    if store.config.clipboard_sync_secrets {
        crate::win::clipboard::set_sync_secrets(true);
    }
    // v1 leftovers: left in place (a rollback to v1 still finds them) but no longer used.
    if cfg_dir.as_deref().is_some_and(|d| d.join(config::LEGACY_PASSWORD_FILE).exists()) {
        eprintln!("note: {} (v1 saved password) is no longer used; Glide v2 pairs keys. It is left in place for a rollback", config::LEGACY_PASSWORD_FILE);
    }
    if std::env::var_os("GLIDE_PASSWORD").is_some() {
        eprintln!("note: GLIDE_PASSWORD is ignored: Glide v2 pairs keys instead of using a password");
    }
    if args.list_connections {
        print!("{}", connections_text(&store.config));
        return ExitCode::SUCCESS;
    }
    if args.tailscale && args.host.is_none() && args.listen.is_none() && args.connection.is_none() && !args.forget_host && !args.identity {
        // LAN mode off (DisableLANMode or the org's cached settings) turns Tailscale off too.
        if !bench_policy(crate::config::config_dir().as_deref()).0 {
            println!("LAN connections are turned off by policy, and Tailscale connections with them.");
            return ExitCode::SUCCESS;
        }
        let probe = crate::tailscale::probe_for_cli();
        print!(
            "{}",
            crate::tailscale::format_status_report(&probe, |k| {
                store.config.pinned_key(k).is_some()
            })
        );
        return ExitCode::SUCCESS;
    }
    // Before resolving the target, which reads the active connection through `host`.
    if let Some(q) = &args.connection {
        let mut res = Ok(String::new());
        store.update(|c| res = use_connection(c, q));
        match res {
            Ok(name) => crate::viewer_log!("using saved connection “{name}”"),
            Err(e) => {
                crate::viewer_log!("error: {e}");
                return ExitCode::from(2);
            }
        }
    }

    // Every window session has a target now (sign-in and the setup dialog belong to the app):
    // connect at once. `--session org` opens paused on this process's own Connections window,
    // which lists the organization's computers (managed mode).
    let org_session = args.session.as_deref() == Some(ORG_SESSION);
    #[cfg_attr(not(windows), allow(unused_variables))]
    let start_paused = org_session;
    let _ = (args.setup, args.after_setup);
    // Tailscale only changes which address is dialed first (tailscale::resolve_dial); the target
    // and its pin stay what the user gave.
    let prefer_tailscale = (args.tailscale || store.config.prefer_tailscale) && !args.no_tailscale;
    let target = config::resolve_target(args.host.as_deref(), args.listen, args.no_listen, &store.config);
    let pin_target = config::pin_target(&target);
    // Saved connections carry their own pins; the listen-mode fallback only still applies to a
    // target that isn't one (a host on the command line).
    let pin_fallback = config::pin_fallback(&target).filter(|_| crate::connections::use_pin_fallback(&store.config, &pin_target));
    if args.forget_host {
        match store.forget_host(&pin_target) {
            Ok(Some(p)) => eprintln!("forgot host key {} for {pin_target} ({})", p.key, p.name),
            Ok(None) => eprintln!("no host key pinned for {pin_target}"),
            Err(e) => {
                eprintln!("error: could not save config, so the host key for {pin_target} is still pinned: {e}");
                return ExitCode::from(1);
            }
        }
        return ExitCode::SUCCESS;
    }
    let (mut identity, new_key) = match crate::identity::load_or_create(cfg_dir.as_deref()) {
        Ok((id, how)) => {
            match how {
                crate::identity::Loaded::Created => crate::viewer_log!("created this viewer's key ({})", id.fingerprint()),
                crate::identity::Loaded::Ephemeral => crate::viewer_log!("warning: no config folder; using a temporary key (pairing won't be remembered)"),
                crate::identity::Loaded::Existing => {}
            }
            (id, how == crate::identity::Loaded::Created)
        }
        Err(e) => {
            crate::viewer_log!("error: {e}\n(move the file away to create a new key; the viewer must then be paired again)");
            return ExitCode::from(1);
        }
    };
    if args.identity {
        println!("{}", identity.fingerprint());
        return ExitCode::SUCCESS;
    }
    if let Some(dir) = cfg_dir.as_deref() {
        identity.start_proofs(dir, crate::own_key::Role::Viewer, new_key);
    }
    let host = match &target {
        TargetSpec::Connect(h) | TargetSpec::Both { host: h, .. } => h.clone(),
        TargetSpec::Listen(p) => format!("listen:{p}"),
    };
    #[cfg_attr(not(windows), allow(unused_variables))]
    let connect_label = crate::signin::connect_label(&store.config, args.host.is_some() || args.listen.is_some(), &host);
    let ctrl_as_cmd = args.ctrl_as_cmd.unwrap_or(store.config.ctrl_as_cmd);

    // Capabilities: the video this PC decodes, found by trying.
    #[cfg(windows)]
    let found = crate::win::decoders::found();
    #[cfg(windows)]
    let mut caps = found.caps();
    #[cfg(not(windows))]
    let mut caps = protocol::CAP_HEVC_420 | protocol::CAP_H264_420;
    #[cfg(windows)]
    {
        // Clipboard sync (§5) needs the viewer window; the headless bench never advertises it.
        // The GUI viewer drops the clipboard bit from each ClientHello while sync is switched off
        // (menu), and says that it can be switched during the session.
        if args.bench.is_none() {
            caps |= protocol::CAP_CLIPBOARD | protocol::CAP_CLIPBOARD_SWITCH;
        }
        // File transfer (§6): GUI viewer only (drag & drop, hotkeys, notifications).
        if store.config.file_transfer && args.bench.is_none() {
            // Files copied here paste in any folder there (§6.8).
            caps |= protocol::CAP_FILES | protocol::CAP_VIEWER_FILE_CLIP;
            // Files copied on the Mac paste in Explorer (§6.7).
            if store.config.file_receive {
                caps |= protocol::CAP_FILE_CLIP;
            }
        }
        // The display picker (§3.5) and every display at once (§13): GUI viewer only (menu, hotkeys, windows).
        if args.bench.is_none() {
            caps |= protocol::CAP_DISPLAYS | crate::streams::CAP_STREAMS;
        }
        // Input extensions (§3.6): the GUI viewer.
        if args.bench.is_none() {
            caps |= protocol::CAP_INPUT_EXT;
            // What its screen shows, where the stream or the input ends (§3.7).
            caps |= protocol::CAP_HOST_STATE;
            // Power commands, waking and the privacy screen (§12).
            caps |= protocol::CAP_POWER;
            // Controllers (§11), touch and pen (§3.10). Controllers can be turned on during a session, so this
            // doesn't depend on the setting.
            caps |= protocol::CAP_GAMEPADS | protocol::CAP_POINTER_INPUT;
        }
        // Security keys (§7): the GUI viewer, with config `security_keys` on, once a kind is
        // implemented (none yet: the bit stays clear). Managed sessions also filter it by grant.
        if args.bench.is_none() {
            caps = crate::seckey::viewer_caps(caps, store.config.security_keys, None);
        }
        // USB redirection (§8): the GUI viewer, with config `usb_redirection` on. Glide Cloud
        // sessions clear the bit (`usb::usable`, and `win::app`'s managed hello).
        if args.bench.is_none() {
            caps = crate::usb::viewer_caps(caps, store.config.usb_redirection && !crate::win::usb::policy().disabled, None);
        }
    }
    if store.config.udp_video && !args.no_udp {
        caps |= protocol::CAP_UDP_VIDEO;
    }
    let audio_on = args.audio.unwrap_or(store.config.audio);
    if audio_on {
        caps |= protocol::CAP_AUDIO_PCM | protocol::CAP_AUDIO_OPUS;
    }
    // (Only where a window can show that it is on.)
    if cfg!(windows) && args.bench.is_none() {
        caps |= protocol::CAP_MICROPHONE;
    }
    let has444 = caps & protocol::CAP_HEVC_444 != 0;
    let (mode, note) = config::resolve_mode(args.mode, &store.config, has444);
    if let Some(n) = note {
        eprintln!("note: {n}");
    }

    #[cfg(windows)]
    let (view_w, view_h, max_fps) = match crate::win::display_info() {
        (w, h, fps) if found.on_processor() => {
            let (w, h) = crate::pace::at_most((w, h), Some(crate::decoding::PROCESSOR_WIDTH));
            (w, h, fps.min(60))
        }
        all => all,
    };
    #[cfg(not(windows))]
    let (view_w, view_h, max_fps) = (3840u16, 2160u16, 120u8);

    // GLIDE_VIEW=WxH overrides the reported view size (e.g. to bench at 4K from an SSH session).
    let (view_w, view_h) = std::env::var("GLIDE_VIEW")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((view_w, view_h));

    let hello = ClientMsg::ClientHello {
        version: protocol::PROTOCOL_VERSION,
        codec_caps: caps,
        view_w,
        view_h,
        mode: mode as u8,
        max_fps,
        client_name: client_name(),
    };

    // GUI viewer: the window appears immediately and (re)connects/listens forever.
    if args.bench.is_none() {
        #[cfg(windows)]
        {
            start_managed_mode(cfg_dir.as_deref(), &identity);
            crate::win::console::ignore_ctrl_c();
            use crate::win::app::{Connector, Options, Target};
            let target = match target {
                TargetSpec::Listen(port) => Target::Listen(port),
                TargetSpec::Connect(h) => Target::Connect(h),
                TargetSpec::Both { host, port } => Target::Both { addr: host, port },
            };
            // A Mac dialed this PC and the app handed the socket over: authenticate it before
            // any window opens (a port scan or another Mac opens nothing).
            let incoming = if args.incoming {
                let clipboard = args.clipboard.unwrap_or(store.config.clipboard);
                let pinned = store.config.pinned_key_or(&pin_target, pin_fallback.as_deref());
                let i = crate::win::reverse::Incoming {
                    identity: &identity,
                    name: client_name(),
                    pin_target: &pin_target,
                    pinned,
                    allowed_peers: &store.config.allowed_peers,
                    hello: crate::win::app::incoming_hello(&hello, clipboard),
                };
                match crate::win::reverse::incoming(i) {
                    Ok(c) => Some(c),
                    Err(code) => {
                        crate::win::managed::shutdown(std::time::Duration::from_secs(2));
                        return code;
                    }
                }
            } else {
                None
            };
            let opts = Options {
                ctrl_as_cmd,
                mode,
                host_label: host,
                found,
                audio: audio_on,
                audio_muted: store.config.audio_muted,
                latency_test: args.latency_test,
                clipboard: args.clipboard.unwrap_or(store.config.clipboard),
                start_paused,
                pick_connection: org_session,
                connect_label,
                session: args.session.clone(),
                store,
            };
            let r = crate::win::app::run(Connector { target, identity, pin_target, pin_fallback, hello, prefer_tailscale, incoming }, opts);
            // Audit events from the last seconds must reach the organization's cloud.
            crate::win::managed::shutdown(std::time::Duration::from_secs(2));
            return match r {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    crate::viewer_log!("error: {e}");
                    ExitCode::from(1)
                }
            };
        }
        #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
        return linux_window(store, identity, (target, pin_target, pin_fallback), (connect_label, args.session), prefer_tailscale, ctrl_as_cmd, hello, (args.clipboard, args.clipboard_sync_secrets));
        #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-desktop"))))]
        {
            eprintln!("this build has no viewer window (use --bench here)");
            return ExitCode::from(1);
        }
    }

    // Bench: one-shot connection (pairing on the console if needed), within the organization's
    // limits like the window.
    let _ = ctrl_as_cmd;
    let (lan_ok, pairing_ok) = bench_policy(cfg_dir.as_deref());
    let bench_refuse = |why: &str| -> ExitCode {
        eprintln!("error: {why}");
        if let Some(secs) = args.bench {
            println!("{{\"host\":{},\"seconds\":{secs},\"frames\":0,\"errors\":[{}]}}", crate::util::json_str(&host), crate::util::json_str(why));
        }
        ExitCode::from(1)
    };
    if !lan_ok {
        return bench_refuse("LAN connections are turned off by your organization");
    }
    let auth = Auth {
        kind: crate::net::SessionKind::Ordinary,
        identity,
        name: client_name(),
        target: pin_target.clone(),
        pinned: store.config.pinned_key_or(&pin_target, pin_fallback.as_deref()),
        known: Default::default(),
        request_pairing: false,
        pairing: Arc::new(ConsolePairing),
        // One-shot --bench --listen: started by hand for this connection, and the console asks.
        inbound_pairing: Arc::new(move || pairing_ok),
    };
    if auth.pinned.is_none() && !pairing_ok {
        return bench_refuse(&format!("not paired with {host}, and your organization turned off pairing with new computers"));
    }
    // One-shot: dial (both mode doesn't wait for the host to dial in here).
    let res = match &target {
        TargetSpec::Listen(port) => Connection::listen(*port, &auth, &hello),
        TargetSpec::Connect(h) | TargetSpec::Both { host: h, .. } => {
            let probe = if prefer_tailscale && lan_ok { crate::tailscale::probe() } else { crate::tailscale::Probe::NotInstalled };
            let port = auth.pinned.map(|_| store.config.dial_port(&pin_target));
            let r = crate::tailscale::resolve_dial(h, port, probe.status(), prefer_tailscale);
            Connection::connect_candidates(&r.candidates, &auth, &hello)
        }
    };
    let conn = match res {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: connect to {host}: {}", e.user_message(&host));
            if let Some(secs) = args.bench {
                println!(
                    "{{\"host\":{},\"seconds\":{secs},\"frames\":0,\"errors\":[{}]}}",
                    crate::util::json_str(&host),
                    crate::util::json_str(&format!("connect: {e}"))
                );
            }
            return ExitCode::from(1);
        }
    };
    if conn.paired && pairing_ok {
        if let Err(e) = store.pin_host(&pin_target, &conn.host_key, &conn.host_name) {
            crate::viewer_log!("warning: could not save the pairing; you may need to pair again next time ({e})");
        }
    }
    // For an address without a port, the next connection dials the one that answered now.
    if let Some(peer) = conn.peer().filter(|_| !matches!(target, TargetSpec::Listen(_)) && conn.away().is_none()) {
        store.remember_host(&pin_target, &conn.host_key, Some(peer.port()), None);
    }
    eprintln!(
        "connected to {} ({}x{} {} {}, scale {}), caps={:#05b}, mode={}",
        conn.host_name,
        conn.config.width,
        conn.config.height,
        conn.config.codec.name(),
        conn.config.chroma_name(),
        conn.config.scale,
        caps,
        mode.name()
    );

    if let Some(secs) = args.bench {
        #[cfg(windows)]
        let line = {
            let (mut dec, mut sharp) =
                match (crate::win::bench_decoder::MfBenchDecoder::new(), crate::win::bench_decoder::MfBenchDecoder::new()) {
                    (Ok(d), Ok(s)) => (d, s),
                    (Err(e), _) | (_, Err(e)) => {
                        eprintln!("error: D3D11/MF init failed: {e}");
                        return ExitCode::from(1);
                    }
                };
            crate::bench::run(conn, secs, &mut dec, &mut sharp)
        };
        #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
        let kind = crate::linux::decode::choose_here(&crate::linux::decode::Kind::ALL).kind;
        #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
        let new = || crate::linux::decode::Decoder::new(kind);
        #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
        let line = match (new(), new()) {
            (Ok(mut d), Ok(mut s)) => crate::bench::run(conn, secs, &mut d, &mut s),
            (Err(e), _) | (_, Err(e)) => {
                eprintln!("error: {e}");
                return ExitCode::from(1);
            }
        };
        #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-desktop"))))]
        let line = crate::bench::run(conn, secs, &mut crate::bench::NullDecoder, &mut crate::bench::NullDecoder);
        println!("{line}");
        return ExitCode::SUCCESS;
    }

    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Result<Args, String> {
        parse_args_from(v.iter().map(|s| s.to_string()))
    }

    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    #[test]
    fn a_session_follows_the_clipboard_setting() {
        use crate::linux::viewer::ClipboardSharing;
        let d = std::env::temp_dir().join(format!("glide-sharing-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("config.json");
        let sharing = |on, secrets| ClipboardSharing { on, secrets };
        let c = config::Config { clipboard: true, ..Default::default() };
        let mut now = clipboard_sharing(Some(f.clone()), &c, None, false);
        let mut never = clipboard_sharing(Some(f.clone()), &c, Some(false), false);
        assert_eq!((now(false), never(false)), (sharing(true, false), sharing(false, false)), "no file yet");
        let write = |c: config::Config| std::fs::write(&f, config::to_json(&c)).unwrap();
        write(config::Config { clipboard: false, ..c.clone() });
        assert_eq!(now(false), sharing(false, false));
        write(c.clone());
        assert_eq!(now(false), sharing(true, false));
        std::fs::write(&f, "{\"clip").unwrap();
        assert_eq!([now(false), now(false), now(false), now(false)].map(|s| s.on), [true, true, false, false], "half written: as before, but not for ever");
        std::fs::write(&f, r#"{"version":99,"clipboard":false,"host":5}"#).unwrap();
        assert_eq!(now(false), sharing(false, false), "other mistakes don't matter");
        std::fs::write(&f, r#"{"clipboard":"no","clipboard_sync_secrets":"no"}"#).unwrap();
        assert_eq!(now(false), sharing(false, false));
        write(config::Config { clipboard_sync_secrets: true, ..c.clone() });
        assert_eq!((now(false), never(false)), (sharing(true, true), sharing(false, true)), "--no-clipboard stays");
        std::fs::write(&f, r#"{"clipboard":"no"}"#).unwrap();
        assert_eq!(clipboard_sharing(Some(f.clone()), &c, None, false)(false), sharing(false, false), "from the start too");
        write(config::Config { clipboard_sync_secrets: true, ..c.clone() });
        assert_eq!(now(false), sharing(true, true));
        assert_eq!(never(true), sharing(true, true), "until the switch in the window is used");
        assert_eq!(never(false), sharing(true, true));
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(now(false), sharing(true, true));
    }

    /// `--bench` uses the shared cache check: cached org settings count only from a usable
    /// enrollment or a revocation record for the managed CloudURL.
    #[test]
    fn bench_policy_loads_only_a_usable_cache() {
        use crate::cloud::api::Settings;
        use crate::cloud::managed::ManagedConfig;
        use crate::cloud::store::{temp_dir, Enrollment, Plain, Store};
        let url = "https://c.example.com";
        let m = ManagedConfig { cloud_url: url.into(), ..Default::default() };
        let dir = temp_dir("bench-policy");
        let seal = || -> Arc<dyn crate::cloud::store::Seal> { Arc::new(Plain) };
        let st = Store::new(&dir, crate::cloud::enroll::Kind::Viewer.file(), seal());
        let on = Settings { lan_mode: true, allow_local_pairing: true, ..Settings::default() };
        let live = Enrollment { cloud_url: url.into(), device_id: "dev_v".into(), device_token: "gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(), settings: Some(on.clone()), ..Default::default() };
        assert_eq!(bench_policy_with(None, Some(&dir), seal()), (true, true), "unmanaged");
        assert_eq!(bench_policy_with(Some(&m), None, seal()), (false, false), "no config folder");
        assert_eq!(bench_policy_with(Some(&m), Some(&dir), seal()), (false, false), "nothing cached");
        st.save(&live).unwrap();
        assert_eq!(bench_policy_with(Some(&m), Some(&dir), seal()), (true, true), "a usable enrollment's settings");
        assert_eq!(bench_policy_with(Some(&ManagedConfig { disable_lan_mode: true, ..m.clone() }), Some(&dir), seal()), (false, false));
        for bad in [
            Enrollment { device_token: String::new(), ..live.clone() },
            Enrollment { device_token: "gd_".into(), ..live.clone() },
            Enrollment { device_id: String::new(), ..live.clone() },
            Enrollment { cloud_url: "https://other.example.com".into(), ..live.clone() },
        ] {
            st.save(&bad).unwrap();
            assert_eq!(bench_policy_with(Some(&m), Some(&dir), seal()), (false, false), "invalid record trusted: {bad:?}");
        }
        st.mark_revoked(url, Some(Settings { lan_mode: true, ..Settings::default() }), "Acme").unwrap();
        assert_eq!(bench_policy_with(Some(&m), Some(&dir), seal()), (true, false), "a revocation record's settings");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_args_is_valid() {
        assert_eq!(p(&[]).unwrap(), Args::default());
    }

    #[test]
    fn flags_override() {
        let a = p(&["--listen", "--mode", "sharp", "--no-ctrl-as-cmd"]).unwrap();
        assert_eq!(a.listen, Some(protocol::DEFAULT_PORT));
        assert_eq!(a.mode, Some(Mode::Sharp));
        assert_eq!(a.ctrl_as_cmd, Some(false));
        let a = p(&["--listen", "7421", "--password", "x"]).unwrap();
        assert_eq!(a.listen, Some(7421), "v1 --password is accepted and ignored");
        assert!(p(&["--identity"]).unwrap().identity);
        let a = p(&["mac.local:7420", "--ctrl-as-cmd", "--forget-host", "--no-clipboard", "--no-audio", "--no-udp"]).unwrap();
        assert_eq!(a.clipboard, Some(false));
        assert_eq!(a.audio, Some(false));
        assert!(a.no_udp);
        assert_eq!(p(&["--audio-selftest"]).unwrap().audio_selftest, Some(3.0));
        assert_eq!(p(&["--audio-selftest", "5"]).unwrap().audio_selftest, Some(5.0));
        assert_eq!(a.host.as_deref(), Some("mac.local:7420"));
        assert_eq!(a.ctrl_as_cmd, Some(true));
        assert!(a.forget_host);
        assert!(p(&["--mode", "ultra"]).is_err());
        assert!(p(&["a", "b"]).is_err());
        assert!(p(&["--nope"]).is_err());
        assert_eq!(p(&["--help"]), Err(String::new()));
    }

    #[test]
    fn incoming_only_with_a_saved_computer_session() {
        let a = p(&["--session", "c1", "--incoming"]).unwrap();
        assert!(a.incoming);
        assert_eq!(a.connection.as_deref(), Some("c1"));
        assert!(!p(&["--session", "c1"]).unwrap().incoming);
        assert!(p(&["--incoming"]).is_err());
        assert!(p(&["--session", "org", "--incoming"]).is_err(), "the organization's window has no computer yet");
        assert!(p(&["mac.local", "--incoming"]).is_err());
        assert!(p(&["--connection", "c1", "--incoming"]).is_err());
    }

    #[test]
    fn cli_overrides_config() {
        let mut c = config::Config { host: Some("cfg-host".into()), accept_incoming: true, ..config::Config::default() };
        c.set_mode(Mode::Fast);
        let a = p(&["--listen", "--mode", "hybrid"]).unwrap();
        assert_eq!(config::resolve_target(a.host.as_deref(), a.listen, a.no_listen, &c), TargetSpec::Listen(7420));
        assert_eq!(config::resolve_mode(a.mode, &c, true).0, Mode::Hybrid);
        let a = p(&[]).unwrap();
        assert_eq!(config::resolve_target(a.host.as_deref(), a.listen, a.no_listen, &c), TargetSpec::Both { host: "cfg-host".into(), port: 7420 });
        let a = p(&["mac", "--no-listen"]).unwrap();
        assert!(a.no_listen);
        assert_eq!(config::resolve_target(a.host.as_deref(), a.listen, a.no_listen, &c), TargetSpec::Connect("mac".into()));
        assert!(p(&["--setup"]).unwrap().setup);
        assert_eq!(config::resolve_mode(a.mode, &c, true).0, Mode::Fast);
        assert!(a.ctrl_as_cmd.unwrap_or(c.ctrl_as_cmd));
    }

    #[test]
    fn connection_args() {
        let a = p(&["--connection", "Studio Mac", "--mode", "fast"]).unwrap();
        assert_eq!(a.connection.as_deref(), Some("Studio Mac"));
        assert!(p(&["--connection", "x", "--no-listen"]).is_ok(), "dial only still applies");
        assert!(p(&["--connection"]).is_err());
        assert!(p(&["--connection", " "]).is_err());
        assert!(p(&["--connection", "x", "mac.local"]).is_err(), "two targets");
        assert!(p(&["mac.local", "--connection", "x"]).is_err());
        assert!(p(&["--connection", "x", "--listen"]).is_err());
        assert!(p(&["--list-connections"]).unwrap().list_connections);
    }

    #[test]
    fn startup_flag() {
        assert!(!p(&[]).unwrap().startup);
        let a = p(&["--startup"]).unwrap();
        assert!(a.startup && a.host.is_none());
        // An old install.ps1 shortcut put the Mac's address in front of it.
        let a = p(&["192.168.1.50", "--startup"]).unwrap();
        assert!(a.startup);
        assert_eq!(a.host.as_deref(), Some("192.168.1.50"));
        // What the Run value passes is exactly what the parser takes.
        let v = crate::setup::run_value(std::path::Path::new("C:\\x\\glide-client.exe"));
        let (_, rest) = crate::signin::split_run_value(&v).unwrap();
        assert!(p(&rest.split_whitespace().collect::<Vec<_>>()).unwrap().startup);
    }

    #[test]
    fn use_connection_activates_and_lists() {
        use crate::connections::{add, Draft};
        let mut c = config::Config::default();
        assert!(use_connection(&mut c, "x").unwrap_err().contains("none saved yet"));
        assert!(connections_text(&c).starts_with("no saved connections"));
        let d = |name: &str, addr: &str| Draft { name: name.into(), address: addr.into(), accept_incoming: true, ..Draft::new_default() };
        let studio = add(&mut c, &d("Studio Mac", "192.168.1.20")).unwrap();
        let laptop = add(&mut c, &Draft { group: "Home".into(), accept_incoming: false, ..d("Laptop", "10.0.0.5:7421") }).unwrap();
        assert_eq!(c.active_connection.as_deref(), Some(studio.as_str()), "the first one added is active");
        // By name (any case), then the target follows it.
        assert_eq!(use_connection(&mut c, "laptop").unwrap(), "Laptop");
        assert_eq!(c.active_connection.as_deref(), Some(laptop.as_str()));
        assert_eq!(config::resolve_target(None, None, false, &c), TargetSpec::Connect("10.0.0.5:7421".into()));
        // By address and by id.
        assert_eq!(use_connection(&mut c, "192.168.1.20").unwrap(), "Studio Mac");
        assert_eq!(config::resolve_target(None, None, false, &c), TargetSpec::Both { host: "192.168.1.20".into(), port: 7420 });
        assert_eq!(use_connection(&mut c, &laptop).unwrap(), "Laptop");
        let e = use_connection(&mut c, "nope").unwrap_err();
        assert!(e.contains("“Studio Mac”") && e.contains("“Laptop”"), "{e}");
        let text = connections_text(&c);
        assert!(text.contains("  c1   Studio Mac  —  192.168.1.20  (not paired)"), "{text}");
        assert!(text.contains("* c2   Laptop  —  10.0.0.5:7421  (group Home, not paired)"), "{text}");
    }

    #[test]
    fn tailscale_flags() {
        let a = p(&["--tailscale"]).unwrap();
        assert!(a.tailscale && !a.no_tailscale && a.host.is_none());
        let b = p(&["--tailscale", "studio-mac"]).unwrap();
        assert!(b.tailscale && b.host.as_deref() == Some("studio-mac"));
        let c = p(&["--no-tailscale", "192.168.1.20"]).unwrap();
        assert!(c.no_tailscale && !c.tailscale && c.host.as_deref() == Some("192.168.1.20"));
        assert!(p(&["--tailscale", "--no-tailscale"]).is_err());
    }
}

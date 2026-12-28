//! `glide host …`: turns the host on and off (a systemd user service, off by default) and pairs
//! computers. The window (`linux::app`) offers the same; both use the link in `linux::socket`.

use super::socket::{self, Conn};
use super::stopped;
use crate::away::link::Link;
use crate::away::settings::{self as away, Away, News};
use crate::host::trust::{config_dir, HostConfig, CONFIG_FILE};
use crate::host_main::typed_answer;
use crate::ipc::{AgentStatus, HostSession, Msg, Role, VERSION};
use crate::peers::canonical;
use std::io::{BufRead, IsTerminal, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

pub const SERVICE: &str = "glide-host.service";

pub const USAGE: &str = "usage: glide host [status]
       glide host on | off
       glide host pair
       glide host paired
       glide host unpair NAME|KEY
       glide host anywhere [LINK | off]
       glide host files on | off

  on        let paired computers see and control this one, now and whenever you log in
  off       stop that; nothing listens any more
  pair      pair another computer: confirm it here with the 6-digit code it shows
  paired    list the paired computers
  anywhere  reach paired computers away from home too, through the Glide server with this link
  files     whether paired computers can look through the folders here and copy files";

/// `println!` that doesn't mind when nobody reads on (`glide host | head -1`).
macro_rules! say {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}

pub fn main(args: &[String]) -> ExitCode {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match args[..] {
        [] | ["status"] => status(),
        ["on"] => on(),
        ["off"] => off(),
        ["pair"] => pair(),
        ["paired"] => return crate::host_main::main(vec!["--paired".into()]),
        ["unpair", who] => return crate::host_main::main(vec!["--unpair".into(), who.into()]),
        ["anywhere"] => anywhere(),
        ["anywhere", "off"] => anywhere_off(),
        ["anywhere", link] => anywhere_through(link),
        ["files", on @ ("on" | "off")] => files(on == "on"),
        ["--help" | "-h"] => {
            say!("{USAGE}");
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

pub fn systemctl(args: &[&str]) -> Result<(), String> {
    let out = Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).output().map_err(|e| format!("can't run systemctl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

pub fn is_on() -> bool {
    systemctl(&["is-enabled", "--quiet", SERVICE]).is_ok()
}

pub fn is_running() -> bool {
    systemctl(&["is-active", "--quiet", SERVICE]).is_ok()
}

/// A host runs that systemd didn't start: `glide --host-agent`, in a terminal or a script. Only asked
/// while the service isn't running: a host that starts in this very moment would find the lock taken.
/// Err = that can't be found out, which must never be told as "nobody can control this computer".
pub fn runs_by_hand(dir: Option<&Path>) -> Result<bool, String> {
    let lock = dir.ok_or("$HOME is not set")?.join("host-agent.lock");
    let unknown = |e: String| format!("Glide can't find out whether a host that was started by hand still runs: {e}");
    match lock.try_exists() {
        Ok(true) => socket::only_one(&lock).map(|free| free.is_none()).map_err(unknown),
        Ok(false) => Ok(false),
        Err(e) => Err(unknown(format!("{}: {e}", lock.display()))),
    }
}

fn config() -> Result<HostConfig, String> {
    HostConfig::load(&config_dir().ok_or("$HOME is not set")?.join(CONFIG_FILE))
}

fn on() -> Result<(), String> {
    stopped::allow();
    systemctl(&["enable", "--now", SERVICE]).map_err(|e| format!("Glide couldn't be turned on: {e}"))?;
    // Its status, not only the running process: the host ends right after its start when it can't
    // listen, for example because another program has the port.
    let status = Agent::wait(Duration::from_secs(8)).and_then(|mut a| a.status(Duration::from_secs(5)));
    if status.is_err() && !is_running() {
        return Err(format!("Glide is turned on, but it can't start. The reason is in: journalctl --user -u {SERVICE} -n 20"));
    }
    say!("Paired computers can now control this one, also after you log in again.\n{}", super::restart::outlook());
    let port = match status {
        Ok(s) => {
            say!("{}", address(&s));
            s.port
        }
        Err(_) => config()?.port.unwrap_or(crate::host::DEFAULT_PORT),
    };
    if let Some(f) = firewall().filter(|f| !f.lets_in(port) && let_in() != Some(port)) {
        say!("\nThe firewall of this computer may block incoming connections. Allow Glide once, only from\nprivate networks and Tailscale:\n\n  {}", allow_command(f.name, port));
    }
    #[cfg(feature = "linux-desktop")]
    if let Some(why) = super::h264::cant_send() {
        say!("\n{why}");
    }
    if let Some(n) = desktop_notes() {
        say!("\n{n}");
    }
    if config()?.paired_viewers.is_empty() {
        say!("\nThen pair the other computer: glide host pair");
    }
    Ok(())
}

fn off() -> Result<(), String> {
    systemctl(&["disable", "--now", SERVICE]).map_err(|e| format!("Glide couldn't be turned off: {e}"))?;
    let dir = config_dir();
    if runs_by_hand(dir.as_deref())? {
        if let Ok(a) = Agent::wait(Duration::from_secs(4)) {
            let _ = a.conn.send(&Msg::Quit {});
            let until = Instant::now() + Duration::from_secs(8);
            while runs_by_hand(dir.as_deref())? && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if runs_by_hand(dir.as_deref())? {
            return Err("Glide won't start at login any more, but a host that was started by hand (glide --host-agent) still runs,\nand paired computers can still control this one. End it where it was started.".into());
        }
    }
    #[cfg(feature = "linux-desktop")]
    crate::host::linux::portal::forget();
    say!("This computer can't be controlled any more. Paired computers stay paired for the next time.");
    Ok(())
}

/// What the user should know about this desktop. A build without the desktop's code can't tell.
fn desktop_notes() -> Option<String> {
    #[cfg(feature = "linux-desktop")]
    {
        crate::host::linux::desktop::notes()
    }
    #[cfg(not(feature = "linux-desktop"))]
    {
        None
    }
}

fn files(on: bool) -> Result<(), String> {
    crate::host::trust::set_files_shown(&config_dir().ok_or("$HOME is not set")?.join(CONFIG_FILE), on)?;
    say!("{}", if on { "Paired computers can look through the folders here and copy files both ways." } else { "Paired computers can't look through the folders here any more." });
    Ok(())
}

fn status() -> Result<(), String> {
    let (on, service) = (is_on(), is_running());
    let by_hand = !service && runs_by_hand(config_dir().as_deref())?;
    let running = service || by_hand;
    say!(
        "{}",
        match (on, service) {
            _ if running && stopped::is() => "Stopped at this computer: nobody can connect. Allow it again with: glide host on",
            _ if by_hand => "Running, started by hand (glide --host-agent): paired computers can control this one. End it with: glide host off",
            (true, true) => "On: paired computers can control this one.",
            (true, false) => "On, but not running. It starts with your desktop session (see: journalctl --user -u glide-host.service -n 20).",
            (false, true) => "Running until you log out, but not turned on for good (glide host on).",
            (false, false) => "Off: nobody can control this computer. Turn it on with: glide host on",
        }
    );
    if running {
        if let Some(s) = fetch_status() {
            say!("{}", address(&s));
            say!("Key: {}", s.key);
            if let Some(a) = &s.away {
                say!("{}", a.text);
            }
            for f in &s.files_open {
                say!("{} is looking at files here.", f.name);
            }
            if !matches!(s.host_session, HostSession::None | HostSession::Files) {
                say!("Somebody is connected right now.");
            }
            if s.outdated {
                say!("{}", outdated(service));
            }
        }
    }
    say!("Paired computers: {}", config()?.paired_viewers.len());
    if on {
        say!("{}", super::restart::outlook());
    }
    let a = away::load(&away_file()?)?;
    if let Some(n) = news(&a) {
        say!("\n{n}");
    }
    if let Some(n) = desktop_notes().filter(|_| on || running) {
        say!("{n}");
    }
    Ok(())
}

/// Gets the host's live status: from the open Glide window when one owns the socket, or directly
/// from the host agent otherwise.
fn fetch_status() -> Option<AgentStatus> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match socket::query_agent_status() {
            socket::StatusQuery::Status(s) => return Some(*s),
            socket::StatusQuery::Waiting if Instant::now() < until => std::thread::sleep(Duration::from_millis(200)),
            socket::StatusQuery::Waiting => return None,
            socket::StatusQuery::NoApp => return Agent::wait(Duration::from_secs(3)).and_then(|mut a| a.status(Duration::from_secs(3))).ok(),
        }
    }
}

/// An update has replaced the files the host runs from.
fn outdated(service: bool) -> &'static str {
    if service {
        "Glide was updated. The host still runs the old version, and starts again with the new one once nobody is connected."
    } else {
        "Glide was updated. The host still runs the old version, until you end it and start it again."
    }
}

fn away_file() -> Result<std::path::PathBuf, String> {
    away::path().ok_or("$HOME is not set".into())
}

/// Another computer gave this one a server, or was removed with it, and nobody here has seen that yet.
fn news(a: &Away) -> Option<String> {
    if let Some(from) = &a.gone {
        return Some(format!(
            "New: this computer can't be reached from anywhere any more. It used the server of “{from}”, which was removed.\nWith a server of your own: glide host anywhere LINK"
        ));
    }
    a.unseen.then(|| format!(
        "New: “{}” gave this computer its server, {}. Your paired computers can now reach this one\nover the internet, and nobody else can. To turn that off: glide host anywhere off",
        a.from.as_deref().unwrap_or("A paired computer"),
        a.link().map(|l| l.name()).unwrap_or_default()
    ))
}

/// On the desktop, until somebody closes it. `glide host` says it too, for a desktop without notices.
pub fn tell_about_server(news: &News) {
    let plain = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let (title, text) = match news {
        News::Given { server, from } => (
            "This computer can now be reached from anywhere",
            format!("“{}” gave it the server {}. Only paired computers can connect. To turn it off: glide host anywhere off", plain(from), plain(server)),
        ),
        News::Gone { server, from } => (
            "This computer can no longer be reached from anywhere",
            format!("It used the server {} of “{}”, which was removed. With a server of your own: glide host anywhere LINK", plain(server), plain(from)),
        ),
    };
    let shown = Command::new("notify-send")
        .args(["--app-name=Glide", "--urgency=critical", "--", title, &text])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut c) = shown {
        std::thread::spawn(move || c.wait());
    }
}

fn anywhere() -> Result<(), String> {
    let path = away_file()?;
    let a = away::load(&path)?;
    if let Some(n) = news(&a) {
        say!("{n}");
        return away::seen(&path);
    }
    match a.link() {
        Some(l) => {
            let from = a.from.map(|f| format!(", which “{f}” gave to this computer")).unwrap_or_default();
            say!("Paired computers reach each other from anywhere through {}{from}.\nTurn it off with: glide host anywhere off", l.name());
        }
        None => say!("Off: paired computers reach this one only at its address.\nWith a Glide server: glide host anywhere LINK"),
    }
    Ok(())
}

fn anywhere_through(link: &str) -> Result<(), String> {
    let l = Link::parse(link).ok_or("This isn't the link of a Glide server. It looks like https://meet.example.org/#KEY.")?;
    away::set(&away_file()?, &l)?;
    say!("Paired computers now reach each other from anywhere through {}. They get the link by themselves\nthe next time they connect at home.", l.name());
    Ok(())
}

fn anywhere_off() -> Result<(), String> {
    away::turn_off(&away_file()?)?;
    say!("Off. No other computer can turn it on again, only you: glide host anywhere LINK");
    Ok(())
}

/// Where the other computer finds this one.
fn address(s: &AgentStatus) -> String {
    if s.listening.is_empty() {
        return "Not listening: connections from the network are turned off, or Tailscale isn't running.".into();
    }
    let mut at = Vec::new();
    if let Ok(ip) = s.local_address.parse::<std::net::IpAddr>() {
        at.push(std::net::SocketAddr::new(ip, s.port).to_string());
    } else if s.local_address.parse::<std::net::SocketAddr>().is_ok() || s.local_address.contains(", ") {
        at.push(s.local_address.clone()); // bound to certain addresses
    }
    if let Some(t) = &s.tailscale {
        at.push(format!("{t} over Tailscale"));
    }
    if at.is_empty() {
        at.push(format!("port {}", s.port));
    }
    format!("“{}” is at {}", s.name, at.join(", or "))
}

/// A firewall that is on here.
pub struct Firewall {
    pub name: &'static str,
    /// What firewalld lets in, where this account may look. With ufw only root can see that.
    zones: Option<Vec<Zone>>,
}

/// One of firewalld's zones that a network of this computer is in.
#[derive(Debug, Default, PartialEq)]
struct Zone {
    ports: Vec<(u16, u16)>,
    rules: Vec<String>,
}

impl Firewall {
    #[cfg(all(test, feature = "linux-desktop"))]
    pub fn ufw() -> Firewall {
        Firewall { name: "ufw", zones: None }
    }

    /// Others certainly get in on this port, from all private networks.
    pub fn lets_in(&self, port: u16) -> bool {
        self.zones.as_ref().is_some_and(|z| z.iter().all(|z| z.lets_in(port)))
    }
}

impl Zone {
    fn lets_in(&self, port: u16) -> bool {
        let ours = |net| self.rules.iter().any(|r| r.contains(&format!("source address=\"{net}\" port port=\"{port}\" protocol=\"tcp\" accept")));
        self.ports.iter().any(|&(from, to)| (from..=to).contains(&port)) || NETWORKS.split(' ').all(ours)
    }
}

/// The firewall that may keep others out. Asks firewalld, which takes a moment, but never makes it ask
/// for a password.
pub fn firewall() -> Option<Firewall> {
    if ufw() {
        return Some(Firewall { name: "ufw", zones: None });
    }
    let hidden = Firewall { name: "firewalld", zones: None };
    match firewalld() {
        Firewalld::Off => return None,
        Firewalld::Hidden => return Some(hidden),
        Firewalld::Open => {}
    }
    let out = Command::new("firewall-cmd").arg("--list-all-zones").env("LC_ALL", "C").stdin(Stdio::null()).output().ok()?;
    match out.status.code() {
        Some(0) => Some(Firewall { name: "firewalld", zones: Some(zones(&String::from_utf8_lossy(&out.stdout))) }),
        // Its number for "not running".
        Some(252) => None,
        _ => Some(hidden),
    }
}

#[derive(Debug, PartialEq)]
enum Firewalld {
    Off,
    /// It runs, but this account may not look. `firewall-cmd` would then have the desktop ask for an
    /// administrator's password, even for `--state`. So on Fedora Server and small installations.
    Hidden,
    Open,
}

fn firewalld() -> Firewalld {
    if !["/usr/bin/firewall-cmd", "/usr/sbin/firewall-cmd"].iter().any(|p| Path::new(p).exists()) {
        return Firewalld::Off;
    }
    firewalld_by(|cmd, args| {
        Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    })
}

/// `ok` runs a command. systemd and polkit answer these without a question to anybody.
fn firewalld_by(ok: impl Fn(&str, &[&str]) -> bool) -> Firewalld {
    let me = std::process::id().to_string();
    if !ok("systemctl", &["is-active", "-q", "firewalld.service"]) {
        Firewalld::Off
    } else if ok("pkcheck", &["--action-id", "org.fedoraproject.FirewallD1.config.info", "--process", &me]) {
        Firewalld::Open
    } else {
        Firewalld::Hidden
    }
}

/// Those that count in `firewall-cmd --list-all-zones`: in use, or the default one, which also gets every
/// network that isn't in any other. Not those that let everything in (Docker, virtual machines).
fn zones(all: &str) -> Vec<Zone> {
    let mut out = Vec::new();
    let mut zone: Option<Zone> = None;
    for l in all.lines() {
        if !l.is_empty() && !l.starts_with([' ', '\t']) {
            out.extend(zone.take());
            let marks = l.split_once('(').map_or("", |(_, m)| m.trim_end_matches(')'));
            zone = marks.split(", ").any(|m| m == "active" || m == "default").then(Zone::default);
        }
        let Some(z) = &mut zone else { continue };
        match l.trim().split_once(": ") {
            Some(("target", "ACCEPT")) => zone = None,
            Some(("ports", list)) => z.ports = list.split(' ').filter_map(|p| p.strip_suffix("/tcp")).filter_map(range).collect(),
            _ if l.trim().starts_with("rule ") => z.rules.push(l.trim().into()),
            _ => {}
        }
    }
    out.extend(zone);
    out
}

fn range(s: &str) -> Option<(u16, u16)> {
    let (from, to) = s.split_once('-').unwrap_or((s, s));
    Some((from.parse().ok()?, to.parse().ok()?))
}

/// ufw is on. Whether it lets Glide in is only root's to know.
fn ufw() -> bool {
    std::fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|c| ufw_on(&c))
}

fn ufw_on(conf: &str) -> bool {
    conf.lines().any(|l| l.trim().strip_prefix("ENABLED=").is_some_and(|v| v.trim_matches('"').eq_ignore_ascii_case("yes")))
}

/// Private networks (IPv4, IPv6 link-local and unique local) and Tailscale's own range.
const NETWORKS: &str = "10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 fe80::/10 fc00::/7";

/// What lets Glide through, for a terminal: the package's script, or what it does.
pub fn allow_command(firewall: &str, port: u16) -> String {
    allow_command_with(firewall, port, roots(ALLOW_SCRIPT))
}

fn allow_command_with(firewall: &str, port: u16, has_script: bool) -> String {
    if has_script {
        return format!("sudo {ALLOW_SCRIPT} {port}");
    }
    let each = if firewall == "ufw" {
        format!("sudo ufw allow proto tcp from $net to any port {port} comment Glide; done")
    } else {
        format!("case $net in *:*) f=ipv6 ;; *) f=ipv4 ;; esac\n    sudo firewall-cmd -q --permanent --add-rich-rule=\"rule family=$f source address=$net port port={port} protocol=tcp accept\"; done\n  sudo firewall-cmd --reload")
    };
    format!("for net in {NETWORKS}; do\n    {each}")
}

/// The package's own script, which does the same as administrator and nothing else, and what lets polkit
/// ask for the password for it. No other copy will do: polkit goes by this path.
pub const ALLOW_SCRIPT: &str = "/usr/lib/glide/allow-firewall";
const ALLOW_POLICY: &str = "/usr/share/polkit-1/actions/dev.brandino.glide.policy";

/// It is there and nobody but root can change it.
fn roots(file: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(file).is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0)
}

/// Glide can offer to do it.
pub fn can_allow(port: u16) -> bool {
    port >= 1024 && roots(ALLOW_SCRIPT) && roots(ALLOW_POLICY) && Path::new("/usr/bin/pkexec").exists()
}

/// Notes the port that the firewall lets others in on, as far as Glide can know: it was told to, or
/// somebody came in.
const LET_IN: &str = "firewall-allowed";

pub fn let_in() -> Option<u16> {
    std::fs::read_to_string(config_dir()?.join(LET_IN)).ok()?.trim().parse().ok()
}

pub fn remember_let_in(port: u16) {
    if let Some(d) = config_dir() {
        let _ = std::fs::write(d.join(LET_IN), port.to_string());
    }
}

/// A paired computer has connected from `peer` to `local`. That counts where the firewall doesn't say what it
/// lets in: ufw, and firewalld when this account may not look.
pub fn came_in(peer: IpAddr, local: SocketAddr) {
    let port = local.port();
    if !through_firewall(peer, local.ip()) || let_in() == Some(port) {
        return;
    }
    if ufw() {
        remember_let_in(port);
    } else {
        // Not on this thread: the connection waits for it.
        std::thread::spawn(move || {
            if firewalld() == Firewalld::Hidden {
                remember_let_in(port);
            }
        });
    }
}

/// Whether that says something about the firewall. This computer itself doesn't pass it, and Tailscale puts
/// rules of its own before those of ufw.
fn through_firewall(peer: IpAddr, local: IpAddr) -> bool {
    let (peer, local) = (canonical(peer), canonical(local));
    !peer.is_loopback() && peer != local && !crate::tailscale::is_tailscale_peer_ip(peer)
}

#[allow(clippy::large_enum_variant)] // a handful in the whole run of a command
enum Event {
    Agent(Arc<Conn>),
    Msg(Msg),
    Gone,
    Line(String),
    /// The terminal was closed.
    NoMoreLines,
}

/// The running host, connected to this command.
struct Agent {
    conn: Arc<Conn>,
    rx: mpsc::Receiver<Event>,
    tx: mpsc::Sender<Event>,
    _server: socket::Server,
}

impl Agent {
    /// The host connects within a second when it runs.
    fn wait(limit: Duration) -> Result<Agent, String> {
        let (tx, rx) = mpsc::channel();
        let to = tx.clone();
        let server = socket::serve(move |c| {
            let mut known = false;
            let _ = c.read_loop(|m| match (known, m) {
                (false, Msg::Hello { v: VERSION, role: Role::Agent, .. }) => {
                    known = true;
                    let _ = to.send(Event::Agent(c.clone()));
                }
                (false, _) => c.close(),
                (true, m) => {
                    let _ = to.send(Event::Msg(m));
                }
            });
            if known {
                let _ = to.send(Event::Gone);
            }
        })?;
        match rx.recv_timeout(limit) {
            Ok(Event::Agent(conn)) => Ok(Agent { conn, rx, tx, _server: server }),
            _ => Err("The host isn't running.".into()),
        }
    }

    /// The first status that says something: right after its start the host has none yet.
    fn status(&mut self, limit: Duration) -> Result<AgentStatus, String> {
        let until = Instant::now() + limit;
        loop {
            match self.rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Event::Msg(Msg::AgentStatus { status })) if !status.key.is_empty() => return Ok(status),
                Ok(Event::Gone) | Err(_) => return Err("The host doesn't answer.".into()),
                Ok(_) => {}
            }
        }
    }
}

fn pair() -> Result<(), String> {
    if stopped::is() {
        return Err("Glide was stopped at this computer. Allow it again first: glide host on".into());
    }
    // The code is the proof that a person is at both computers. Nothing else can answer here.
    if !std::io::stdin().is_terminal() {
        return Err("Pairing needs someone at this computer: run this in a terminal.".into());
    }
    // Its window is open: pairing goes on there.
    if socket::hand_over(crate::app_args::AppLaunch { this_computer: true, pair: true, ..Default::default() }, None) {
        say!("Glide is open. Pair the other computer in its window.");
        return Ok(());
    }
    let mut agent = Agent::wait(Duration::from_secs(4)).map_err(|e| if is_running() { e } else { "This computer can't be controlled yet. Turn it on first: glide host on".into() })?;
    let s = agent.status(Duration::from_secs(5))?;
    if !s.pairing_allowed {
        return Err("Pairing is turned off by your organization.".into());
    }
    let lines = agent.tx.clone();
    std::thread::spawn(move || {
        for l in std::io::stdin().lock().lines().map_while(Result::ok) {
            if lines.send(Event::Line(l)).is_err() {
                return;
            }
        }
        let _ = lines.send(Event::NoMoreLines);
    });
    let paired = |key: &str| config().is_ok_and(|c| c.paired_viewers.iter().any(|v| v.fingerprint() == key));
    let send = |m| agent.conn.send(&m).map_err(|_| "The host stopped.".to_string());
    send(Msg::OpenPairing {})?;
    say!("{}\nConnect to it from the other computer within 2 minutes.", address(&s));
    let mut p = Pairing::default();
    loop {
        let step = match agent.rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Event::Msg(m)) => p.message(m),
            Ok(Event::Line(l)) => p.line(&l),
            Ok(Event::Gone | Event::NoMoreLines) | Err(mpsc::RecvTimeoutError::Disconnected) => Step::End("Not paired: the host or this terminal ended.".into()),
            Ok(Event::Agent(_)) | Err(mpsc::RecvTimeoutError::Timeout) => Step::Wait,
        };
        match step {
            Step::Wait => {}
            Step::Say(t) => say!("{t}"),
            Step::Answer { seq, ok } => send(Msg::PairAnswer { seq, ok })?,
            Step::End(e) => return Err(e),
        }
        if let Some((name, key, since)) = &p.confirmed {
            if paired(key) {
                say!("Paired with “{name}”. It can connect from now on.");
                return Ok(());
            }
            if since.elapsed() > Duration::from_secs(60) {
                return Err("Not paired: the other computer didn't confirm the code.".into());
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    Say(String),
    Answer { seq: u64, ok: bool },
    End(String),
}

/// The conversation of `glide host pair`.
#[derive(Default)]
struct Pairing {
    /// The host's 2 minutes have begun.
    open: bool,
    /// The question on the screen: its number, code, and the other computer's name and key.
    asked: Option<(u64, String, String, String)>,
    /// The right code was typed here: name, key, when.
    confirmed: Option<(String, String, Instant)>,
}

impl Pairing {
    fn message(&mut self, m: Msg) -> Step {
        match m {
            Msg::PairPrompt { seq, code, name, peer, viewer_key, .. } => {
                let t = format!("\n“{name}” at {peer} wants to control this computer.\n  Its key: {viewer_key}\nType the 6-digit code it shows, or `no`:");
                self.asked = Some((seq, code, name, viewer_key));
                self.confirmed = None;
                Step::Say(t)
            }
            Msg::PromptDone { seq } if self.asked.as_ref().is_some_and(|a| a.0 == seq) => {
                self.asked = None;
                Step::Say("The other computer gave up. You can try again there.".into())
            }
            Msg::AgentStatus { status } => match status.pairing_left {
                Some(_) => {
                    self.open = true;
                    Step::Wait
                }
                None if self.open && self.asked.is_none() && self.confirmed.is_none() => Step::End("Not paired: the time is over. Start again with: glide host pair".into()),
                None => Step::Wait,
            },
            _ => Step::Wait,
        }
    }

    fn line(&mut self, line: &str) -> Step {
        let Some((seq, code, name, key)) = &self.asked else { return Step::Wait };
        let Some(ok) = typed_answer(line, code) else { return Step::Say("Type the 6 digits, or `no`:".into()) };
        let answer = Step::Answer { seq: *seq, ok };
        if ok {
            self.confirmed = Some((name.clone(), key.clone(), Instant::now()));
        } else {
            let why = if line.trim().eq_ignore_ascii_case("no") { "" } else { "That isn't the code. " };
            say!("{why}Declined. Try again from the other computer, or press Ctrl+C.");
        }
        self.asked = None;
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(seq: u64) -> Msg {
        let t = String::from;
        Msg::PairPrompt { seq, code: t("123 456"), name: t("MacBook"), peer: t("192.168.1.5"), viewer_key: t("ab cd"), host_key: t("ef") }
    }

    fn left(s: Option<u64>) -> Msg {
        Msg::AgentStatus { status: AgentStatus { pairing_left: s, ..Default::default() } }
    }

    #[test]
    fn only_the_right_code_confirms() {
        let mut p = Pairing::default();
        assert_eq!(p.line("123456"), Step::Wait, "nothing was asked");
        let Step::Say(t) = p.message(prompt(1)) else { panic!() };
        assert!(t.contains("MacBook") && !t.contains("123"), "the code is not given away: {t}");
        assert!(matches!(p.line("yes"), Step::Say(_)));
        assert_eq!(p.line("654321"), Step::Answer { seq: 1, ok: false });
        assert!(p.confirmed.is_none());
        p.message(prompt(2));
        assert_eq!(p.line("no"), Step::Answer { seq: 2, ok: false });
        p.message(prompt(3));
        assert_eq!(p.line(" 123 456 "), Step::Answer { seq: 3, ok: true });
        assert_eq!(p.confirmed.as_ref().unwrap().1, "ab cd");
    }

    #[test]
    fn ends_when_the_time_is_over_but_not_during_a_question() {
        let mut p = Pairing::default();
        assert_eq!(p.message(left(None)), Step::Wait, "not open yet");
        p.message(left(Some(119)));
        p.message(prompt(1));
        assert_eq!(p.message(left(None)), Step::Wait);
        assert_eq!(p.message(Msg::PromptDone { seq: 9 }), Step::Wait, "another question");
        assert!(matches!(p.message(Msg::PromptDone { seq: 1 }), Step::Say(_)));
        assert!(matches!(p.message(left(None)), Step::End(_)));
    }

    #[test]
    fn a_host_started_by_hand_is_noticed() {
        let d = std::env::temp_dir().join(format!("glide-by-hand-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(runs_by_hand(None).is_err());
        assert_eq!(runs_by_hand(Some(&d)), Ok(false));
        assert!(!d.join("host-agent.lock").exists(), "asking creates nothing");
        let held = socket::only_one(&d.join("host-agent.lock")).unwrap();
        assert!(held.is_some() && runs_by_hand(Some(&d)) == Ok(true));
        // Not just closed: a program that another test starts has a copy of it for a moment.
        held.unwrap().unlock().unwrap();
        assert_eq!(runs_by_hand(Some(&d)), Ok(false), "the file stays, the host is gone");
        std::fs::remove_file(d.join("host-agent.lock")).unwrap();
        std::fs::create_dir(d.join("host-agent.lock")).unwrap();
        assert!(runs_by_hand(Some(&d)).is_err(), "unreadable: not taken for off");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn address_line() {
        let mut s = AgentStatus { port: 7422, name: "omarchy".into(), local_address: "192.168.1.9".into(), listening: vec!["0.0.0.0:7422".into()], ..Default::default() };
        assert_eq!(address(&s), "“omarchy” is at 192.168.1.9:7422");
        s.tailscale = Some("omarchy.tail.ts.net:7422 (100.64.0.9)".into());
        assert_eq!(address(&s), "“omarchy” is at 192.168.1.9:7422, or omarchy.tail.ts.net:7422 (100.64.0.9) over Tailscale");
        s.local_address = "Tailscale only".into();
        assert!(address(&s).starts_with("“omarchy” is at omarchy.tail"));
        s.listening.clear();
        assert!(address(&s).starts_with("Not listening"));
    }

    #[test]
    fn firewall() {
        assert!(ufw_on("# x\nENABLED=yes\nLOGLEVEL=low\n"));
        assert!(!ufw_on("ENABLED=no\n") && !ufw_on("#ENABLED=yes\n") && !ufw_on(""));
        for (f, tool) in [("ufw", "ufw allow"), ("firewalld", "firewall-cmd")] {
            let c = allow_command_with(f, 7500, false);
            assert!(c.contains(tool) && c.contains("7500 ") && c.contains(NETWORKS) && !c.contains("0.0.0.0/0") && !c.contains(" /0"), "{c}");
            assert_eq!(allow_command_with(f, 7500, true), format!("sudo {ALLOW_SCRIPT} 7500"));
        }
        // The script does what the command does, and polkit knows it by its path.
        let script = include_str!("../../../packaging/linux/allow-firewall");
        assert!(script.contains(&format!("nets=({NETWORKS})\n")));
        assert!(include_str!("../../../packaging/linux/dev.brandino.glide.policy").contains(&format!(">{ALLOW_SCRIPT}<")));
        assert!(!can_allow(80));
    }

    #[test]
    fn what_firewalld_lets_in() {
        // As firewalld 2.5 prints it.
        let zone = |head: &str, target: &str, ports: &str, rules: &[String]| format!("{head}\n  target: {target}\n  ingress-priority: 0\n  interfaces: \n  services: dhcpv6-client ssh\n  ports: {ports}\n  protocols: \n  forward: yes\n  rich rules: \n{}\n", rules.iter().map(|r| format!("\t{r}\n")).collect::<String>());
        let all = |list: &[String]| Firewall { name: "firewalld", zones: Some(zones(&list.join(""))) };
        let rules = |port: u16| -> Vec<String> { NETWORKS.split(' ').map(|n| format!("rule family=\"ipv4\" source address=\"{n}\" port port=\"{port}\" protocol=\"tcp\" accept")).collect() };
        let workstation = zone("FedoraWorkstation (default, active)", "default", "1025-65535/udp 1025-65535/tcp", &[]);
        let public = zone("public (active)", "default", "", &[]);
        let unused = zone("block", "%%REJECT%%", "", &[]);
        let docker = zone("docker (active)", "ACCEPT", "", &[]);
        assert!(all(&[unused.clone(), workstation.clone(), docker.clone()]).lets_in(7422));
        assert!(!all(std::slice::from_ref(&workstation)).lets_in(1024));
        assert!(!all(&[workstation.clone(), public.clone()]).lets_in(7422), "a network in a stricter zone");
        assert!(!all(&[zone("public (default)", "default", "7422/udp 7000/tcp", &[])]).lets_in(7422));
        assert!(all(&[zone("public (default)", "default", "7422/tcp", &[])]).lets_in(7422));
        // Glide's own rules, all of them.
        assert!(all(&[zone("public (default, active)", "default", "", &rules(7422))]).lets_in(7422));
        assert!(!all(&[zone("public (default, active)", "default", "", &rules(7000))]).lets_in(7422));
        assert!(!all(&[zone("public (default, active)", "default", "", &rules(7422)[1..])]).lets_in(7422));
        assert!(!Firewall { name: "ufw", zones: None }.lets_in(7422), "nobody knows");
    }

    #[test]
    fn firewalld_is_never_made_to_ask_for_a_password() {
        let with = |runs: bool, may: bool| {
            firewalld_by(|cmd, args| match cmd {
                "systemctl" => runs && args.contains(&"firewalld.service"),
                // Without -u: that one would ask.
                "pkcheck" => may && !args.iter().any(|a| *a == "-u" || *a == "--allow-user-interaction"),
                _ => panic!("{cmd} can ask for a password"),
            })
        };
        assert_eq!(with(false, true), Firewalld::Off);
        assert_eq!(with(true, false), Firewalld::Hidden);
        assert_eq!(with(true, true), Firewalld::Open);
    }

    #[test]
    fn who_came_through_the_firewall() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let from = |peer, local| through_firewall(ip(peer), ip(local));
        assert!(from("192.168.1.20", "192.168.1.9") && from("::ffff:10.0.0.2", "::ffff:10.0.0.9") && from("fe80::1", "fe80::2"));
        assert!(!from("127.0.0.1", "127.0.0.1") && !from("::1", "::1") && !from("::ffff:127.0.0.1", "::ffff:127.0.0.1"));
        assert!(!from("192.168.1.9", "::ffff:192.168.1.9"), "this computer itself");
        assert!(!from("100.101.1.2", "100.64.0.9") && !from("fd7a:115c:a1e0::2", "fd7a:115c:a1e0::9"), "past ufw");
    }
}

//! `glide host …`: turns the host on and off (a systemd user service, off by default) and pairs
//! computers. The app window will offer the same; both use the link in `linux::socket`.

use super::socket::{self, Conn};
use super::stopped;
use crate::away::link::Link;
use crate::away::settings::{self as away, Away, News};
use crate::host::trust::{config_dir, HostConfig, CONFIG_FILE};
use crate::host_main::typed_answer;
use crate::ipc::{AgentStatus, HostSession, Msg, Role, VERSION};
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const SERVICE: &str = "glide-host.service";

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

fn systemctl(args: &[&str]) -> Result<(), String> {
    let out = Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).output().map_err(|e| format!("can't run systemctl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

fn is_on() -> bool {
    systemctl(&["is-enabled", "--quiet", SERVICE]).is_ok()
}

fn is_running() -> bool {
    systemctl(&["is-active", "--quiet", SERVICE]).is_ok()
}

/// A host runs that systemd didn't start: `glide --host-agent`, in a terminal or a script. Only asked
/// while the service isn't running: a host that starts in this very moment would find the lock taken.
/// Err = that can't be found out, which must never be told as "nobody can control this computer".
fn runs_by_hand(dir: Option<&Path>) -> Result<bool, String> {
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
    say!("Paired computers can now control this one, also after you log in again.");
    let port = match status {
        Ok(s) => {
            say!("{}", address(&s));
            s.port
        }
        Err(_) => config()?.port.unwrap_or(crate::host::DEFAULT_PORT),
    };
    if std::fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|c| ufw_on(&c)) {
        say!("\nThe firewall of this computer blocks incoming connections. Allow Glide once, only from\nprivate networks and Tailscale:\n\n  {}", ufw_command(port));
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
        if let Ok(s) = Agent::wait(Duration::from_secs(3)).and_then(|mut a| a.status(Duration::from_secs(3))) {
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
        }
    }
    say!("Paired computers: {}", config()?.paired_viewers.len());
    let a = away::load(&away_file()?)?;
    if let Some(n) = news(&a) {
        say!("\n{n}");
    }
    if let Some(n) = desktop_notes().filter(|_| on || running) {
        say!("{n}");
    }
    Ok(())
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

fn ufw_on(conf: &str) -> bool {
    conf.lines().any(|l| l.trim().strip_prefix("ENABLED=").is_some_and(|v| v.trim_matches('"').eq_ignore_ascii_case("yes")))
}

/// Private networks (IPv4, IPv6 link-local and unique local) and Tailscale's own range.
fn ufw_command(port: u16) -> String {
    format!(
        "for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 fe80::/10 fc00::/7; do\n    \
         sudo ufw allow proto tcp from $net to any port {port} comment Glide; done"
    )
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
        assert!(ufw_command(7500).contains("port 7500 ") && !ufw_command(7500).contains("0.0.0.0/0"));
    }
}

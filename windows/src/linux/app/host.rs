//! This computer, as one that can be controlled: what the settings show of it and do. The host is a
//! service of the user's systemd; this turns it on and off as `glide host on` does.

use super::{News, Post};
use crate::away::settings as away;
use crate::host::linux::{desktop, portal};
use crate::host::linux::power::can_hide;
use crate::host::power::{save_switch, PowerOptions};
use crate::host::trust::{config_dir, HostConfig, PairedViewer, TrustStore, CONFIG_FILE};
use crate::ipc::{AgentStatus, HostSession};
use crate::linux::host_command::{self as service, SERVICE};
use crate::linux::restart::outlook;
use crate::linux::stopped;
use crate::ui::computers::Tone;
use crate::ui::settings::{Anywhere, Firewall, Host, Managed, Paired};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long the host may take to say something after it was started.
const START_LIMIT: Duration = Duration::from_secs(8);

/// What systemd says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Service {
    /// It lets others in, or will after the next login.
    pub on: bool,
    /// Why Glide can't tell whether a host runs.
    pub unknown: Option<String>,
}

pub fn look() -> Service {
    if service::is_running() {
        return Service { on: true, unknown: None };
    }
    // One that was started by hand lets others in as well.
    match by_hand() {
        Ok(runs) => Service { on: runs || service::is_on(), unknown: None },
        Err(e) => Service { on: service::is_on(), unknown: Some(e) },
    }
}

/// One question at a time: asking takes the host's lock for a moment, which another one would take
/// for a host.
fn by_hand() -> Result<bool, String> {
    static ASKING: Mutex<()> = Mutex::new(());
    let _one = ASKING.lock().unwrap_or_else(|e| e.into_inner());
    service::runs_by_hand(config_dir().as_deref())
}

/// After systemd has ended its host: no other one runs either. `end` tells one to end.
/// Only a certain no is a yes here.
fn all_ended(runs: impl Fn() -> Result<bool, String>, end: impl FnOnce(), limit: Duration) -> Result<(), String> {
    if runs() == Ok(false) {
        return Ok(());
    }
    end();
    let until = Instant::now() + limit;
    loop {
        let r = runs();
        if r == Ok(false) {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(match r {
                Err(e) => format!("This computer may still be controlled. {e}"),
                Ok(_) => "This computer can still be controlled: a host that was started by hand (glide --host-agent) still runs. End it where it was started.".into(),
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// As `glide host off` does: once no host runs, the desktop's permission to see and control this screen goes too.
/// Any program of this user could use it.
fn forget_if(ended: &Result<(), String>, forget: impl FnOnce()) {
    if ended.is_ok() {
        forget();
    }
}

/// What to show of it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum State<'a> {
    On,
    /// It has been told to end, and may still let others in.
    Ending,
    /// Somebody at this computer ended the sharing, with the desktop's button.
    Stopped,
    Off,
    Unknown(&'a str),
}

pub struct ThisComputer {
    service: Service,
    /// What the user has just asked for, until systemd has done it.
    asked: Option<bool>,
    /// The host is connected, and since when it should be.
    there: bool,
    since: Instant,
    /// The one that is on here.
    firewall: Option<service::Firewall>,
    /// The port it is being told to let in; how that ended.
    allowing: Option<u16>,
    allowed: Option<Result<(), String>>,
    /// The port it lets others in on, as far as Glide can know (`service::let_in`).
    let_in: Option<u16>,
    /// Why its screen can't be sent.
    mute: Option<String>,
    /// Its screen can be hidden from the people here; what to know about its desktop.
    hides: bool,
    note: Option<String>,
    /// Somebody at this computer ended the sharing (`linux::stopped`).
    stopped: bool,
    /// What happens after a restart.
    restart: String,
    post: Post,
}

fn config_file() -> Result<PathBuf, String> {
    Ok(config_dir().ok_or("$HOME is not set")?.join(CONFIG_FILE))
}

/// Err = the list can't be read, which must never be shown as "nobody is paired": the host goes on
/// with the last one it could read.
fn paired(file: &Path) -> Result<Vec<PairedViewer>, String> {
    HostConfig::load(file).map(|c| c.paired_viewers)
}

/// In doubt they are: the host goes on with what it could read last.
fn files_shown() -> bool {
    config_file().and_then(|f| HostConfig::load(&f)).map_or(true, |c| crate::host::files::folders_on(&c))
}

pub fn show_files(on: bool) -> Result<(), String> {
    crate::host::trust::set_files_shown(&config_file()?, on)
}

/// What a computer that controls this one may do (`host::power`). The host looks by itself.
pub fn switch(key: &str, on: bool) -> Result<(), String> {
    save_switch(&TrustStore::new(Some(config_file()?), Default::default()), key, on).map_err(|e| format!("This change wasn’t saved. {e}"))
}

/// Changes how paired computers reach this one from anywhere. The host sees it within a few seconds.
pub fn anywhere(f: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    f(&away::path().ok_or("$HOME is not set")?)
}

/// Ok = the computer with this key is certainly not in the list any more.
fn unpair(file: PathBuf, key: &str) -> Result<(), String> {
    let name = paired(&file).ok().and_then(|l| l.into_iter().find(|p| p.key == key)).map_or("The computer".into(), |p| p.name);
    TrustStore::new(Some(file), Default::default()).remove(key).map(|_| ()).map_err(|e| format!("{name} couldn’t be unpaired, and can still control this computer. {e}"))
}

/// A few words, and more to read below them.
type Says = ((&'static str, Tone), String);

fn says(state: State, status: Option<&AgentStatus>, late: bool, mute: Option<&str>, wall: bool) -> Says {
    match state {
        State::Off => return (("This computer can’t be controlled", Tone::Idle), "The switch above is off, so no other computer can see or control this one. Turn it on to use this computer from another one.".into()),
        State::Ending => return (("Turning off…", Tone::Idle), "Until that is done, other computers may still control this one.".into()),
        State::Stopped => return (("Stopped at this computer", Tone::Attention), "Somebody ended the screen sharing here, so no other computer can connect. Turn on the switch above to allow it again. Signing in again allows it too.".into()),
        // The host itself answers: then it is known.
        State::Unknown(why) if status.is_none() => return (("This computer may be controllable", Tone::Attention), why.into()),
        State::Unknown(_) | State::On => {}
    }
    let Some(s) = status else {
        return if late {
            (("Controlling this computer doesn’t work", Tone::Attention), format!("Glide’s host doesn’t start. The reason is in: journalctl --user -u {SERVICE} -n 20"))
        } else {
            (("Getting ready…", Tone::Idle), "This takes a few seconds.".into())
        };
    };
    let name = if s.name.is_empty() { String::new() } else { format!(" Others see it as {}.", s.name) };
    if !s.lan_allowed {
        (("This computer can’t be reached", Tone::Attention), "Your organization has turned off direct connections.".into())
    } else if s.listening.is_empty() {
        (("This computer can’t be reached yet", Tone::Attention), format!("Check its network or Tailscale connection.{name}"))
    } else if !matches!(s.host_session, HostSession::None | HostSession::Files) {
        (("This computer is being controlled", Tone::Good), name.trim().into())
    } else if let Some(why) = mute {
        (("This computer’s screen can’t be shown", Tone::Attention), why.into())
    } else if wall {
        (("Other computers may not get through yet", Tone::Attention), "This computer’s firewall is on, and Glide can’t see that it lets them in. Allow Glide below.".into())
    } else {
        let how = if s.tailscale.is_some() { "On this network and through Tailscale." } else { "On this network." };
        (("Ready to be controlled", Tone::Good), format!("{how}{name}"))
    }
}

fn pairing_note(on: bool, status: Option<&AgentStatus>, none: bool) -> String {
    match status.filter(|_| on) {
        None if on => "This is possible as soon as this computer is ready.".into(),
        None => "Turn on the switch above first.".into(),
        Some(s) if !s.lan_allowed || !s.pairing_allowed => crate::net::PAIRING_DISABLED.into(),
        Some(s) => match s.pairing_left {
            Some(_) => "Connect to this computer in Glide on the other one. If it isn’t listed, choose Add computer. Then type the code shown there into this computer.".into(),
            None if s.listening.is_empty() => "Pairing will be available when this computer is ready.".into(),
            None if none => "Open Glide on the other computer first. When you choose Pair a computer, you’ll have two minutes to connect from there.".into(),
            None => "Pairing stays open for two minutes. The other computer shows a code to type here.".into(),
        },
    }
}

impl ThisComputer {
    pub fn new(service: Service, post: Post) -> ThisComputer {
        let to = post.clone();
        std::thread::spawn(move || {
            to.send(News::Wall(service::firewall()));
            let way = desktop::way();
            let note = desktop::notes();
            let (blind, note) = if way.is_err() { (note, None) } else { (None, note) };
            to.send(News::Mute(crate::linux::h264::cant_send().or(blind)));
            to.send(News::Desk { hides: can_hide(way.ok()), note });
        });
        ThisComputer { service, asked: None, there: false, since: Instant::now(), firewall: None, allowing: None, allowed: None, let_in: service::let_in(), mute: None, hides: false, note: None, stopped: stopped::is(), restart: outlook(), post }
    }

    /// The switch. Off only when it is certain that nobody gets in, or when that was just asked for.
    fn on(&self) -> bool {
        self.asked.unwrap_or(!self.stopped && (self.service.on || self.service.unknown.is_some() || self.there))
    }

    fn state(&self) -> State<'_> {
        match (self.asked, &self.service.unknown) {
            (Some(false), _) => State::Ending,
            (None, _) if self.stopped && (self.service.on || self.there) => State::Stopped,
            (None, Some(why)) => State::Unknown(why),
            _ if self.on() => State::On,
            _ => State::Off,
        }
    }

    /// The host doesn't say anything although it had the time.
    fn late(&self) -> bool {
        self.asked.is_none() && self.since.elapsed() > START_LIMIT
    }

    /// Whether the host is connected. One that has just gone may be starting again.
    pub fn follow(&mut self, there: bool) {
        self.stopped = stopped::is();
        if std::mem::replace(&mut self.there, there) && !there {
            self.since = Instant::now();
        }
        // The host notes it when somebody comes in.
        if self.firewall.is_some() && self.let_in.is_none() {
            self.let_in = service::let_in();
        }
    }

    /// The firewall may keep others out: it is on, and nothing says that it lets them in.
    fn wall(&self, s: &AgentStatus) -> bool {
        self.let_in != Some(s.port) && self.firewall.as_ref().is_some_and(|f| !f.lets_in(s.port))
    }

    pub fn mute_seen(&mut self, why: Option<String>) {
        self.mute = why;
    }

    pub fn desk_seen(&mut self, hides: bool, note: Option<String>) {
        (self.hides, self.note) = (hides, note);
    }

    pub fn wall_seen(&mut self, f: Option<service::Firewall>) {
        self.firewall = f;
    }

    /// Something changes soon without anybody telling.
    pub fn waits(&self, status: Option<&AgentStatus>) -> bool {
        // Allowed again in the notification.
        self.stopped || self.on() && if status.is_none() { !self.late() } else { status.is_some_and(|s| s.pairing_left.is_some()) }
    }

    pub fn facts(&self, status: Option<&AgentStatus>) -> Host {
        let on = self.on();
        let status = status.filter(|_| on);
        let (list, unreadable) = match config_file().and_then(|f| paired(&f)) {
            Ok(l) => (l, None),
            Err(e) => (Vec::new(), Some(format!("Computers that were paired before may still control this one. {e}"))),
        };
        let ((head, tone), mut detail) = says(self.state(), status, self.late(), self.mute.as_deref(), status.is_some_and(|s| self.wall(s)));
        // Once all is well, and only if it starts with the desktop.
        if tone == Tone::Good && self.service.on && status.is_some_and(|s| s.host_session == HostSession::None) {
            detail = format!("{detail} {}", self.restart);
        }
        if let Some(n) = self.note.as_ref().filter(|_| tone == Tone::Good) {
            detail = format!("{detail}\n\n{n}");
        }
        let may = config_file().and_then(|f| HostConfig::load(&f)).map(|c| PowerOptions::from_config(&c)).ok();
        let identity = crate::identity_details::host();
        Host {
            own_identity: crate::identity_details::own_problem(crate::own_key::Role::Host),
            viewer_identity: crate::identity_details::own_problem(crate::own_key::Role::Viewer),
            power: may.is_none_or(|m| m.commands),
            privacy: self.hides.then(|| may.is_none_or(|m| m.privacy)),
            anywhere: away::path().map(|p| Anywhere::of(&away::current(&p), on, status.and_then(|s| s.away.as_ref()))),
            updates: None,
            allow: on,
            forced: false,
            status: (head.into(), tone),
            detail,
            address: status.and_then(AgentStatus::address),
            key: status.map(|s| s.key.trim().to_string()).filter(|k| !k.is_empty()),
            pairing_left: status.and_then(|s| s.pairing_left),
            can_pair: unreadable.is_none() && status.is_some_and(|s| s.lan_allowed && s.pairing_allowed && !s.listening.is_empty()),
            pairing_note: pairing_note(on, status, list.is_empty()),
            paired: list.iter().map(|p| Paired { identity: identity(&p.key, &p.name), key: p.key.clone(), name: p.name.clone(), day: p.paired.get(..10).unwrap_or(&p.paired).into(), fingerprint: p.fingerprint() }).collect(),
            unreadable,
            secure: None,
            files: files_shown(),
            files_open: status.map(|s| s.files_open.iter().map(|f| (f.id, f.name.clone())).collect()).unwrap_or_default(),
            // While nothing listens there is nothing to let in.
            firewall: status.filter(|s| s.lan_allowed && !s.listening.is_empty()).and_then(|s| self.firewall(s, service::can_allow(s.port))),
            firewall_move: None,
        }
    }

    /// `can_allow`: Glide can change it, once the user has given a password.
    fn firewall(&self, s: &AgentStatus, can_allow: bool) -> Option<Firewall> {
        let (text, tone) = match &self.allowed {
            _ if self.allowing.is_some() => ("Waiting for your password…".into(), Tone::Idle),
            // Said once. After the next start there is nothing to say.
            Some(Ok(())) if !self.wall(s) => ("The firewall lets Glide in from private networks and Tailscale.".into(), Tone::Good),
            _ if !self.wall(s) => return None,
            Some(Err(e)) if can_allow => (e.clone(), Tone::Attention),
            _ if can_allow => ("Let other computers reach Glide from private networks and Tailscale. This is needed once.".into(), Tone::Attention),
            _ => ("Let other computers reach Glide from private networks and Tailscale. This is needed once. Copy this command and run it in a terminal:".into(), Tone::Attention),
        };
        let open = self.wall(s);
        Some(Firewall { text, tone, busy: self.allowing.is_some(), can_repair: open && can_allow, can_check: false, command: self.firewall.as_ref().filter(|_| open && !can_allow).map(|f| service::allow_command(f.name, s.port)) })
    }

    /// The line below “This computer” on the page of the computers, which has little room.
    pub fn sharing(&self, status: Option<&AgentStatus>) -> (String, Tone) {
        let state = self.state();
        let (text, tone) = match status {
            _ if state == State::Ending => ("Turning off…", Tone::Idle),
            _ if state == State::Off => ("Can’t be controlled", Tone::Idle),
            _ if state == State::Stopped => ("Stopped at this computer", Tone::Attention),
            None if matches!(state, State::Unknown(_)) => ("May be controllable", Tone::Attention),
            None if self.late() => ("Control doesn’t work", Tone::Attention),
            None => ("Getting ready…", Tone::Idle),
            Some(s) if !s.lan_allowed => ("Managed for you", Tone::Idle),
            Some(s) if s.listening.is_empty() => ("Can’t be reached yet", Tone::Attention),
            Some(s) if !matches!(s.host_session, HostSession::None | HostSession::Files) => ("Being controlled now", Tone::Good),
            Some(_) if self.mute.is_some() => ("Its screen can’t be shown", Tone::Attention),
            Some(s) if self.wall(s) => ("May not be reachable yet", Tone::Attention),
            Some(s) if s.pairing_left.is_some() => ("A new computer can pair now", Tone::Good),
            Some(_) => ("Can be controlled", Tone::Good),
        };
        (text.into(), tone)
    }

    /// Asks systemd again, on another thread.
    pub fn refresh(&mut self) {
        let post = self.post.clone();
        std::thread::spawn(move || {
            post.send(News::Service(look(), None));
            post.send(News::Wall(service::firewall()));
        });
    }

    /// What it says. The error of a change, if it failed.
    pub fn learned(&mut self, now: Service, changed: Option<Result<(), String>>) -> Option<String> {
        // An answer from before the user's last word.
        if self.asked.is_some() && changed.is_none() {
            return None;
        }
        if now.on && !self.service.on {
            self.since = Instant::now();
        }
        (self.service, self.asked) = (now, None);
        changed?.err()
    }

    /// Whether other computers may control this one, now and after the next login.
    pub fn allow(&mut self, on: bool, end_by_hand: impl FnOnce() + Send + 'static) {
        if self.asked.is_some() {
            return;
        }
        (self.asked, self.since) = (Some(on), Instant::now());
        let post = self.post.clone();
        std::thread::spawn(move || {
            if on {
                stopped::allow();
            }
            let r = service::systemctl(&[if on { "enable" } else { "disable" }, "--now", SERVICE]);
            let mut r = r.map_err(|e| format!("Glide couldn’t be turned {}: {e}", if on { "on" } else { "off" }));
            if !on && r.is_ok() {
                r = all_ended(by_hand, end_by_hand, START_LIMIT);
                forget_if(&r, portal::forget);
            }
            let now = look();
            // Never leave it unsaid when it is on after all.
            if !on && r.is_ok() && (now.on || now.unknown.is_some()) {
                r = Err("Glide was turned on again by something else. This computer can still be controlled.".into());
            }
            post.send(News::Service(now, Some(r)));
        });
    }

    /// Ends the access of the paired computer with this key.
    pub fn remove(&self, key: &str) -> Result<(), String> {
        let file = config_file()?;
        unpair(file.clone(), key)?;
        // Its server goes with it; the page says so. While nobody can say who is paired, it stays.
        let left = HostConfig::load(&file).ok();
        if let Some(Err(e)) = away::path().map(|f| away::check_giver(&f, |k| left.as_ref().is_none_or(|c| c.is_paired(k)))) {
            crate::viewer_log!("away: {e}");
        }
        Ok(())
    }

    /// What allowing Glide in the firewall does, to ask first.
    pub fn firewall_question(&self, port: u16) -> String {
        format!(
            "Other computers can then reach Glide on TCP port {port}, but only from private networks (10.x, 172.16–31.x, 192.168.x and their IPv6 counterparts) and from Tailscale.\n\nGlide adds one firewall rule per private network. Your computer asks for your password."
        )
    }

    pub fn allow_in_firewall(&mut self, port: u16) {
        if self.allowing.replace(port).is_some() {
            return;
        }
        let post = self.post.clone();
        std::thread::spawn(move || {
            // Without its own agent, which asks in a terminal: a window has none.
            let run = Command::new("pkexec").args(["--disable-internal-agent", service::ALLOW_SCRIPT, &port.to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).output();
            post.send(News::Firewall(match run {
                Ok(o) if o.status.success() => {
                    service::remember_let_in(port);
                    Ok(())
                }
                // Its own numbers: dismissed, and not allowed.
                Ok(o) if matches!(o.status.code(), Some(126)) => Err("Nothing was changed, so the firewall may still block other computers.".into()),
                Ok(o) if String::from_utf8_lossy(&o.stderr).contains("No authentication agent") => Err("Your desktop has nothing that asks for a password. In a terminal, glide host on shows the command that lets Glide through.".into()),
                Ok(o) if matches!(o.status.code(), Some(127)) => Err("Nothing was changed: the password wasn’t accepted.".into()),
                Ok(o) => Err(format!("The firewall couldn’t be changed. {} You can do it in a terminal: glide host on shows the command.", String::from_utf8_lossy(&o.stderr).trim())),
                Err(e) => Err(format!("The firewall couldn’t be changed: pkexec: {e}. You can do it in a terminal: glide host on shows the command.")),
            }));
        });
    }

    pub fn firewall_told(&mut self, r: Result<(), String>) {
        let port = self.allowing.take();
        if r.is_ok() {
            self.let_in = port;
        }
        self.allowed = Some(r);
    }
}

// ---------------------------------------------------------------------------------------------
// "Open Glide when I sign in": an entry that desktops start by themselves.

fn entry() -> Option<PathBuf> {
    let var = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let config = var.or_else(|| Some(PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?).join(".config")))?;
    Some(config.join("autostart").join(format!("{}.desktop", super::APP_ID)))
}

/// Desktops turn an entry off by hiding it.
fn starts(entry: &str) -> bool {
    !entry.lines().any(|l| matches!(l.split_once('=').map(|(k, v)| (k.trim(), v.trim())), Some(("Hidden", "true")) | Some(("X-GNOME-Autostart-enabled", "false"))))
}

pub fn signin() -> Managed {
    let on = entry().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|e| starts(&e));
    Managed { on, enabled: true, note: "Opens this window. Whether this computer can be controlled doesn’t depend on it.".into() }
}

pub fn set_signin(on: bool) -> Result<(), String> {
    let path = entry().ok_or("$HOME is not set")?;
    let said = |e: std::io::Error| format!("{}: {e}", path.display());
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(said(e)),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(said)?;
    std::fs::write(&path, desktop_entry(&crate::linux::program()?.display().to_string())).map_err(said)
}

fn desktop_entry(program: &str) -> String {
    // In quotes, with what has a meaning there escaped; and % is written twice.
    let mut quoted = String::new();
    for c in program.chars() {
        match c {
            '"' | '`' | '$' | '\\' => quoted.extend(["\\\\", &c.to_string()]),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    format!("[Desktop Entry]\nType=Application\nName=Glide\nComment=Your computers\nExec=\"{quoted}\"\nIcon={}\n", super::APP_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listening() -> AgentStatus {
        AgentStatus { port: 7422, lan_allowed: true, pairing_allowed: true, listening: vec!["0.0.0.0:7422".into()], local_address: "192.168.1.9".into(), name: "omarchy".into(), key: "ab12".into(), ..Default::default() }
    }

    fn this() -> ThisComputer {
        ThisComputer { service: Service { on: true, unknown: None }, asked: None, there: false, since: Instant::now(), firewall: Some(service::Firewall::ufw()), allowing: None, allowed: None, let_in: Some(7422), mute: None, hides: false, note: None, stopped: false, restart: "After a restart, somebody signs in.".into(), post: Post::nowhere() }
    }

    #[test]
    fn what_it_says_about_itself() {
        let s = listening();
        assert_eq!(says(State::Off, None, true, None, true).0 .1, Tone::Idle);
        assert_eq!(says(State::On, None, false, None, true).0 .0, "Getting ready…");
        assert!(says(State::On, None, true, None, true).1.contains("journalctl"));
        assert_eq!(says(State::On, Some(&s), false, None, false), (("Ready to be controlled", Tone::Good), "On this network. Others see it as omarchy.".into()));
        let busy = AgentStatus { host_session: HostSession::Direct, ..s.clone() };
        assert_eq!(says(State::On, Some(&busy), false, None, true).0 .0, "This computer is being controlled");
        let deaf = AgentStatus { listening: vec![], ..s.clone() };
        assert_eq!(says(State::On, Some(&deaf), false, None, true).0 .1, Tone::Attention);
        assert!(pairing_note(true, Some(&AgentStatus { pairing_left: Some(95), ..s }), true).contains("type the code"));
        assert!(pairing_note(false, Some(&listening()), true).contains("switch"));
        assert!(!pairing_note(true, None, true).contains("switch"), "it is on");
    }

    #[test]
    fn the_switch_shows_what_was_asked_until_it_is_done() {
        let mut t = this();
        assert!(t.on());
        t.asked = Some(false);
        assert!(!t.on() && t.sharing(Some(&listening())).0.contains("Turning off"), "not done yet");
        assert_eq!(t.learned(Service { on: true, unknown: None }, None), None, "asked before");
        assert!(!t.on());
        assert_eq!(t.learned(Service { on: true, unknown: None }, Some(Err("no".into()))), Some("no".into()));
        assert!(t.on(), "it couldn't be turned off, and the switch says so");
        assert_eq!(t.learned(Service::default(), None), None);
        assert!(!t.on());
        assert!(!t.waits(None), "off: nothing to wait for");
    }

    #[test]
    fn stopped_at_this_computer_is_neither_on_nor_ready() {
        let (mut t, s) = (this(), listening());
        t.stopped = true;
        let f = t.facts(Some(&s));
        assert!(!f.allow && !f.can_pair && f.firewall.is_none() && f.status == ("Stopped at this computer".into(), Tone::Attention));
        assert_eq!(t.sharing(Some(&s)).1, Tone::Attention);
        assert!(t.waits(Some(&s)), "it may be allowed again elsewhere");
        t.asked = Some(true);
        assert!(t.facts(Some(&s)).allow, "the switch allows it again");
        // Turned off as well: then nothing comes back by itself.
        (t.asked, t.service.on) = (None, false);
        assert_eq!(t.facts(None).status.0, "This computer can’t be controlled");
    }

    #[test]
    fn looking_at_files_isnt_controlling() {
        let s = AgentStatus { host_session: HostSession::Files, files_open: vec![crate::ipc::FilesOpen { id: 4, name: "dino-mbp".into() }], ..listening() };
        let f = this().facts(Some(&s));
        assert_eq!((f.status.0.as_str(), f.files_open), ("Ready to be controlled", vec![(4, "dino-mbp".to_string())]));
        assert_eq!(this().sharing(Some(&s)).0, "Can be controlled");
    }

    #[test]
    fn says_what_comes_after_a_restart_once_all_is_well() {
        let (mut t, s) = (this(), listening());
        let said = |t: &ThisComputer, s: &AgentStatus| t.facts(Some(s)).detail.contains("After a restart");
        assert!(said(&t, &s));
        assert!(!said(&t, &AgentStatus { host_session: HostSession::Direct, ..s.clone() }));
        t.let_in = None;
        assert!(!said(&t, &s), "first the firewall");
        t = this();
        t.service.on = false;
        t.there = true;
        assert!(!said(&t, &s), "it doesn't start by itself");
    }

    #[test]
    fn what_the_desktop_can_do_and_what_to_know_about_it() {
        let (mut t, s) = (this(), listening());
        assert!(t.facts(Some(&s)).privacy.is_none(), "this desktop can't hide its screen");
        t.desk_seen(true, Some("This desktop asks each time.".into()));
        let f = t.facts(Some(&s));
        assert!(f.privacy.is_some() && f.detail.ends_with("\n\nThis desktop asks each time."), "{}", f.detail);
        t.let_in = None;
        assert!(!t.facts(Some(&s)).detail.contains("each time"), "first the firewall");
        assert!(!t.facts(None).detail.contains("each time"));
    }

    #[test]
    fn the_status_never_contradicts_the_firewall() {
        let s = listening();
        let mut t = this();
        assert!(t.facts(Some(&s)).firewall.is_none() && t.sharing(Some(&s)).1 == Tone::Good, "somebody came in, or it was allowed before");
        // Allowed for another port, or never.
        for before in [Some(7000), None] {
            t.let_in = before;
            assert_eq!(t.sharing(Some(&s)), ("May not be reachable yet".into(), Tone::Attention));
            let f = t.facts(Some(&s));
            assert!(f.status == ("Other computers may not get through yet".into(), Tone::Attention) && f.firewall.is_some());
            assert_eq!(t.sharing(Some(&AgentStatus { pairing_left: Some(9), ..s.clone() })).1, Tone::Attention);
        }
        let busy = AgentStatus { host_session: HostSession::Direct, ..s.clone() };
        assert_eq!(t.sharing(Some(&busy)).0, "Being controlled now");
        // The button, or without the package the command.
        let (with, without) = (t.firewall(&s, true).unwrap(), t.firewall(&s, false).unwrap());
        assert!(with.can_repair && with.command.is_none());
        let cmd = without.command.unwrap();
        assert!(!without.can_repair && (cmd.contains("sudo ufw allow") || cmd.contains(service::ALLOW_SCRIPT)) && without.text.contains("terminal"), "{cmd}");
        // While it asks for the password, dismissed, and done.
        t.allowing = Some(7422);
        assert!(t.firewall(&s, true).unwrap().busy);
        t.firewall_told(Err("dismissed".into()));
        assert!(t.firewall(&s, true).unwrap().can_repair && t.sharing(Some(&s)).1 == Tone::Attention);
        t.allowing = Some(7422);
        t.firewall_told(Ok(()));
        let f = t.firewall(&s, true).unwrap();
        assert!(f.tone == Tone::Good && !f.can_repair && f.command.is_none());
        assert_eq!(t.facts(Some(&s)).status.0, "Ready to be controlled");
        // Off, or no firewall: nothing to say about it.
        assert!(t.facts(None).firewall.is_none());
        (t.firewall, t.let_in, t.allowed) = (None, None, None);
        assert!(t.facts(Some(&s)).firewall.is_none() && t.sharing(Some(&s)).1 == Tone::Good);
        // Nobody would see anything.
        t.mute_seen(Some("no H.264".into()));
        assert!(t.facts(Some(&s)).detail == "no H.264" && t.sharing(Some(&s)).1 == Tone::Attention && t.sharing(None).0 != t.sharing(Some(&s)).0);
    }

    /// Nothing here may say that nobody gets in, or that somebody was removed, unless that is certain.
    #[test]
    fn never_calls_it_off_without_knowing() {
        let mut t = this();
        t.service = Service { on: false, unknown: Some("the lock can't be read".into()) };
        assert!(t.on() && t.sharing(None).1 == Tone::Attention);
        assert!(t.facts(None).detail.contains("the lock"));
        assert_eq!(t.sharing(Some(&listening())).0, "Can be controlled", "the host answers");
        // A host that is connected runs, whatever systemd says.
        t.service = Service::default();
        t.follow(true);
        assert!(t.on() && t.sharing(Some(&listening())).0 == "Can be controlled");
        t.follow(false);
        assert_eq!((t.on(), t.sharing(None).0.as_str()), (false, "Can’t be controlled"));
    }

    #[test]
    fn off_means_that_no_host_runs() {
        use std::cell::Cell;
        let told = Cell::new(false);
        let end = || told.set(true);
        assert_eq!(all_ended(|| Ok(false), end, Duration::ZERO), Ok(()));
        assert!(!told.get());
        assert_eq!(all_ended(|| Ok(!told.get()), end, Duration::ZERO), Ok(()));
        assert!(told.replace(false));
        assert!(all_ended(|| Ok(true), end, Duration::ZERO).unwrap_err().contains("by hand"));
        told.set(false);
        assert!(all_ended(|| Err("no access".into()), end, Duration::ZERO).unwrap_err().contains("no access"));
        assert!(told.get(), "told to end although it isn't certain that it runs");
    }

    #[test]
    fn the_desktops_permission_goes_once_no_host_runs() {
        use std::cell::Cell;
        let gone = Cell::new(false);
        forget_if(&all_ended(|| Ok(true), || {}, Duration::ZERO), || gone.set(true));
        assert!(!gone.get(), "a host still uses it");
        forget_if(&all_ended(|| Ok(false), || {}, Duration::ZERO), || gone.set(true));
        assert!(gone.get());
    }

    #[test]
    fn a_list_that_cannot_be_read_is_an_error() {
        let dir = std::env::temp_dir().join(format!("glide-unpair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(CONFIG_FILE);
        assert_eq!(paired(&file), Ok(vec![]), "none yet");
        let t = TrustStore::new(Some(file.clone()), Default::default());
        t.add("Mac", &[7; 32]).unwrap();
        let key = paired(&file).unwrap()[0].key.clone();
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, "{").unwrap();
        assert!(paired(&file).is_err());
        assert!(unpair(file.clone(), &key).unwrap_err().contains("can still control"));
        std::fs::write(&file, good).unwrap();
        assert_eq!(unpair(file.clone(), &key), Ok(()));
        assert_eq!(paired(&file), Ok(vec![]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_entry_for_the_desktop() {
        let e = desktop_entry("/opt/my glide/100%/$x");
        assert!(e.contains("Exec=\"/opt/my glide/100%%/\\\\$x\"\n"), "{e}");
        assert!(starts(&e) && !starts(&format!("{e}Hidden=true\n")) && !starts(&format!("{e}X-GNOME-Autostart-enabled=false\n")));
    }
}

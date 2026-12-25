//! This computer, as one that can be controlled: what Settings → This computer shows and does, in
//! the Glide app. What it looks like is `crate::ui::settings`.
//!
//! - **Allow this computer to be controlled**: starts / stops the host agent and the sign-in
//!   entry (`glide_app::set_allow`). Greyed out when the AllowControl policy sets it.
//! - The agent's status, with this PC's address and key fingerprint once the agent knows them.
//! - **Paired computers** (host.json, read directly), with **Remove**, and the agent's two-minute
//!   pairing window with its countdown.
//! - **Windows Firewall**: a read-only check of Glide.exe's rules (the agent's port, reverse
//!   connect's while a saved computer uses it, the old programs' leftovers) and **Repair**: one
//!   UAC prompt for Windows' own firewall object (`win::firewall::repair`). Not in the Microsoft Store
//!   package, whose manifest owns Glide's rule (`win::packaged`).

use super::glide_app as app;
use crate::firewall::{AppCheck, Repaired};
use crate::host::power::PowerOptions;
use crate::ipc::HostSession;
use crate::ui::computers::Tone;
use crate::ui::settings::{Anywhere, Firewall, Host, Paired};
use crate::win::firewall as fw;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::mpsc;
use windows::Win32::Foundation::HWND;

/// How the repair ended (Err: Windows didn't allow it, and what to say), the check, the agent's
/// port and reverse connect's (when used).
type Checked = (Option<Result<Repaired, &'static str>>, Option<AppCheck>, u16, Option<u16>);

pub struct ThisComputer {
    exe: PathBuf,
    /// The repair's exit code (None: no repair, or it didn't finish), the check after it, and the
    /// ports it checked.
    pending: RefCell<Option<mpsc::Receiver<Checked>>>,
    repairable: Cell<bool>,
    firewall: RefCell<(String, Tone)>,
    #[cfg(feature = "secure-screens")]
    pub secure: super::secure_screens::SecureScreens,
}

fn trust() -> Option<crate::host::trust::TrustStore> {
    let path = crate::host::trust::config_dir()?.join(crate::host::trust::CONFIG_FILE);
    Some(crate::host::trust::TrustStore::new(Some(path), Default::default()))
}

fn config() -> crate::host::trust::HostConfig {
    let path = crate::host::trust::config_dir().map(|d| d.join(crate::host::trust::CONFIG_FILE));
    path.and_then(|p| crate::host::trust::HostConfig::load(&p).ok()).unwrap_or_default()
}

/// How it is, in a few words, and what there is to add.
fn status(v: &app::View) -> ((String, Tone), String) {
    let mut lines = Vec::new();
    let head = if !v.allow {
        lines.push(
            if v.forced {
                "Your organization has turned this off, so no other computer can see or control this PC."
            } else {
                "The switch above is off, so no other computer can see or control this PC. Turn it on to use this PC from another computer."
            }
            .to_string(),
        );
        ("This PC can’t be controlled", Tone::Idle)
    } else if let Some(s) = &v.status {
        let session = s.cloud_session.is_some() || matches!(s.host_session, HostSession::Direct | HostSession::Cloud);
        let head = if !s.lan_allowed {
            lines.push("Your organization has turned off direct connections.".into());
            if s.cloud_session.is_some() || s.cloud_status.is_some() { ("Ready through your organization", Tone::Good) } else { ("This PC can’t be reached", Tone::Attention) }
        } else if s.listening.is_empty() {
            lines.push("Check this PC’s network or Tailscale connection.".into());
            ("This PC can’t be reached yet", Tone::Attention)
        } else {
            lines.push(if s.tailscale.is_some() { "On this network and through Tailscale." } else { "On this network." }.into());
            ("Ready to be controlled", Tone::Good)
        };
        if !s.name.is_empty() {
            lines.push(format!("Others see it as {}.", s.name));
        }
        if let Some(c) = s.cloud_session.as_ref().or(s.cloud_status.as_ref()) {
            lines.push(format!("{}.", c.trim_end_matches('.')));
        }
        if session {
            ("This PC is being controlled", Tone::Good)
        } else if v.firewall.is_some() && head.1 == Tone::Good {
            // In place of how it can be reached.
            lines[0] = "Windows Firewall keeps them out: see below.".into();
            ("Other computers can’t connect yet", Tone::Attention)
        } else {
            head
        }
    } else {
        lines.push(v.agent_note.clone().unwrap_or_else(|| "This takes a few seconds.".into()));
        ("Getting ready…", Tone::Attention)
    };
    ((head.0.into(), head.1), lines.join(" "))
}

fn pairing_text(v: &app::View, paired: usize) -> String {
    let Some(s) = v.status.as_ref().filter(|_| v.allow) else {
        return if v.forced && !v.allow { "Your organization has turned this off." } else { "Turn on the switch above first." }.into();
    };
    if !s.lan_allowed || !s.pairing_allowed {
        return "Your organization has turned off pairing.".into();
    }
    match s.pairing_left {
        Some(left) => format!("Open for {}:{:02}. Open Glide on the other computer, select this PC, then type the code it shows here.", left / 60, left % 60),
        None if paired == 0 => "Choose Pair a computer, then open Glide on the other computer and choose this PC. It shows a code to type here.".into(),
        None => "Pairing stays open for two minutes. The other computer shows a code to type here.".into(),
    }
}

/// A paired device's name, the day it was paired, and its key's fingerprint.
fn paired_cells(p: &crate::host::trust::PairedViewer) -> [String; 3] {
    let day = p.paired.get(..10).unwrap_or(&p.paired);
    [p.name.clone(), day.to_string(), p.fingerprint()]
}

/// What a Mac can type to reach this PC ("pc.tailnet.ts.net:7421", "192.168.1.50:7421"), when
/// the agent listens and knows it. Tailscale first: it works away from home too.
fn copy_address(v: &app::View) -> Option<String> {
    let s = v.status.as_ref().filter(|s| v.allow && s.lan_allowed && !s.listening.is_empty())?;
    if let Some(ts) = &s.tailscale {
        // "pc.tailnet.ts.net:7421 (100.64.0.1)"
        let name = ts.split(" (").next().unwrap_or(ts).trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    // An IP address ("192.168.1.50"), or with an explicit bind the listening sockets
    // ("192.168.1.50:7421, [fe80::1%12]:7421"): the first one a Mac could reach, preferring a
    // routable address over a link-local one, whose Windows interface number means nothing there.
    use std::net::{IpAddr, SocketAddr};
    let link_local = |ip: IpAddr| match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.segments()[0] & 0xffc0 == 0xfe80,
    };
    let usable: Vec<SocketAddr> = s
        .local_address
        .split(',')
        .map(str::trim)
        .filter_map(|a| a.parse::<SocketAddr>().ok().or_else(|| a.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, s.port))))
        .filter(|a| !a.ip().is_unspecified() && !a.ip().is_loopback())
        .collect();
    let mut a = usable.iter().find(|a| !link_local(a.ip())).or(usable.first()).copied()?;
    if let SocketAddr::V6(v6) = &mut a {
        v6.set_scope_id(0);
    }
    Some(a.to_string())
}

/// This PC's key fingerprint, as the Mac shows it when they pair.
fn copy_key(v: &app::View) -> Option<String> {
    v.status.as_ref().filter(|_| v.allow).map(|s| s.key.trim().to_string()).filter(|k| !k.is_empty())
}

/// None: an organization manages this computer, and it uses no server of the user's.
pub(super) fn anywhere(v: &app::View) -> Option<Anywhere> {
    let s = v.status.as_ref();
    if s.is_some_and(|s| s.cloud_status.is_some()) {
        return None;
    }
    let a = crate::away::settings::current(&crate::away::settings::path()?);
    Some(Anywhere::of(&a, v.allow, s.and_then(|s| s.away.as_ref())))
}

impl ThisComputer {
    pub fn new() -> Option<ThisComputer> {
        Some(ThisComputer {
            exe: std::env::current_exe().ok()?,
            pending: RefCell::default(),
            repairable: Cell::new(false),
            firewall: RefCell::default(),
            #[cfg(feature = "secure-screens")]
            secure: Default::default(),
        })
    }

    pub fn facts(&self) -> Host {
        let v = app::view();
        let list = trust().map(|t| t.list()).unwrap_or_default();
        let may = PowerOptions::from_config(&config());
        let (status, detail) = status(&v);
        let open = v.status.as_ref().and_then(|s| s.pairing_left).filter(|_| v.allow);
        let busy = self.pending.borrow().is_some();
        let (text, tone) = self.firewall.borrow().clone();
        Host {
            allow: v.allow,
            forced: v.forced,
            status,
            detail,
            address: copy_address(&v),
            key: copy_key(&v),
            pairing_left: open,
            power: may.commands,
            privacy: may.privacy,
            can_pair: v.allow && v.status.as_ref().is_some_and(|s| s.lan_allowed && s.pairing_allowed && !s.listening.is_empty()),
            pairing_note: pairing_text(&v, list.len()),
            updates: super::update::from_viewers(),
            paired: list
                .iter()
                .map(|p| {
                    let [name, day, fingerprint] = paired_cells(p);
                    Paired { key: p.key.clone(), name, day, fingerprint }
                })
                .collect(),
            anywhere: anywhere(&v),
            #[cfg(feature = "secure-screens")]
            secure: self.secure.facts(),
            #[cfg(not(feature = "secure-screens"))]
            secure: None,
            // While nothing listens there is nothing to let in.
            files: trust().is_none_or(|t| crate::host::files::folders_on(&t.current())),
            files_open: v.status.as_ref().map(|s| s.files_open.iter().map(|f| (f.id, f.name.clone())).collect()).unwrap_or_default(),
            firewall: (v.allow || app::firewall_ports().1.is_some()).then(|| Firewall { text, tone, busy, can_repair: self.repairable.get() }),
        }
    }

    pub fn allow(&self, on: bool) -> Result<(), String> {
        app::set_allow(on)
    }

    /// Changes `away.json`. The host agent sees it within a few seconds.
    pub fn anywhere(&self, f: impl FnOnce(&std::path::Path) -> Result<(), String>) -> Result<(), String> {
        f(&crate::away::settings::path().ok_or("Glide has no folder for its settings.")?)
    }

    /// Whether paired computers may look through the folders here. The agent asks each time.
    pub fn show_files(&self, on: bool) -> Result<(), String> {
        let Some(dir) = crate::host::trust::config_dir() else { return Err("Glide’s settings folder can’t be found.".into()) };
        crate::host::trust::set_files_shown(&dir.join(crate::host::trust::CONFIG_FILE), on)
    }

    /// What a computer that controls this one may do (`host::power`). The agent looks by itself.
    pub fn switch(&self, key: &str, on: bool) -> Result<(), String> {
        let Some(t) = trust() else { return Err("Glide’s settings folder wasn’t found.".into()) };
        crate::host::power::save_switch(&t, key, on).map_err(|e| format!("This change wasn’t saved. {e}"))?;
        crate::viewer_log!("{key}: {}", if on { "on" } else { "off" });
        Ok(())
    }

    /// End the access of the paired computer with this key.
    pub fn remove(&self, key: &str) -> Result<(), String> {
        let Some(t) = trust() else { return Ok(()) };
        let Some(p) = t.list().into_iter().find(|p| p.key == key) else { return Ok(()) };
        t.remove(key).map_err(|e| format!("{} couldn’t be removed, and can still control this PC. {e}", p.name))?;
        crate::viewer_log!("removed the paired device {} ({})", p.name, p.fingerprint());
        // Its server goes with it; the page says so.
        if let Some(Err(e)) = crate::away::settings::path().map(|f| crate::away::settings::check_giver(&f, |k| t.is_paired(k))) {
            crate::viewer_log!("away: {e}");
        }
        Ok(())
    }

    /// What Repair will do, to ask first. None: there is nothing it could.
    pub fn repair_question(&self) -> Option<String> {
        if super::packaged::is_packaged() || !self.repairable.get() || self.pending.borrow().is_some() {
            return None;
        }
        let (port, reverse) = app::firewall_ports();
        let mut what = format!("inbound TCP port {port}");
        if let Some(r) = reverse {
            what.push_str(&format!(" (and {r} for reverse connect)"));
        }
        let text = format!(
            "This allows {what} for {} on Private and Domain networks.\n\nIt also removes the old Glide Viewer and Glide Host rules for this folder, and may disable a block created by a Windows Firewall prompt for this program. Windows asks for administrator approval for its firewall, not for Glide.",
            self.exe.display()
        );
        Some(super::approval::with_note(&text))
    }

    /// Check the rules, after repairing them (`repair`, once `repair_question` was answered). The
    /// result arrives with [`ThisComputer::poll`].
    pub fn check_firewall(&self, h: HWND, repair: bool) {
        if self.pending.borrow().is_some() || (repair && (super::packaged::is_packaged() || !self.repairable.get())) {
            return;
        }
        let (port, reverse) = app::firewall_ports();
        let exe = self.exe.clone();
        let (tx, rx) = mpsc::channel();
        self.pending.replace(Some(rx));
        self.repairable.set(false);
        self.firewall.replace((if repair { "Updating Windows Firewall and checking again…" } else { "Checking whether Windows Firewall lets Glide in…" }.into(), Tone::Idle));
        let owner = h.0 as isize;
        std::thread::spawn(move || {
            // What Repair finds and does goes to the log, between our checks before and after it.
            let log = |when: &str| {
                let checked = fw::app_check_rules(&exe, port, reverse);
                for line in crate::firewall::check_log(when, &checked, reverse.unwrap_or(crate::protocol::DEFAULT_PORT)) {
                    crate::viewer_log!("{line}");
                }
                checked.ok().map(|(c, _)| c)
            };
            let repaired = repair.then(|| {
                log("before Repair");
                // This window owns the UAC prompt (closed meanwhile, the prompt just has no owner).
                fw::repair(HWND(owner as *mut _), &exe, port, reverse)
            });
            if let Some(Err(e)) = repaired {
                crate::viewer_log!("firewall repair: {e}");
                let _ = tx.send((repaired, None, port, reverse));
                return;
            }
            let result = if repaired.is_some() { log("after Repair") } else { fw::app_check(&exe, port, reverse).ok() };
            let _ = tx.send((repaired, result, port, reverse));
        });
    }

    /// Take what a check found.
    pub fn poll(&self) {
        let result = self.pending.borrow().as_ref().and_then(|rx| match rx.try_recv() {
            Ok(value) => Some(value),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some((None, None, 0, None)),
        });
        let Some((repaired, result, port, reverse)) = result else { return };
        self.pending.take();
        if let Some(Err(e)) = repaired {
            // Windows didn't allow it (UAC cancelled): nothing changed, Repair stays.
            self.firewall.replace((e.into(), Tone::Attention));
            self.repairable.set(true);
            return;
        }
        let repaired = repaired.and_then(Result::ok);
        // The app's note (status line, tray) follows what this window found.
        if let Some(r) = result {
            app::note_firewall(r, port, reverse, false);
        }
        let reverse_port = reverse.unwrap_or(crate::protocol::DEFAULT_PORT);
        let refused = repaired == Some(Repaired::Refused);
        self.repairable.set(!refused && result.is_some_and(AppCheck::can_repair));
        let text = match result {
            None => "Glide couldn’t check Windows Firewall. Check again or ask your administrator.".into(),
            Some(r) if refused && !r.ok() => "A custom or managed firewall rule may block Glide, so Repair couldn't fix it. Ask your administrator to review it.".into(),
            Some(_) if matches!(repaired, Some(Repaired::Refused | Repaired::Failed)) => "Repair did not finish successfully. Check again or ask your administrator.".into(),
            Some(r) => r.summary(reverse_port),
        };
        let good = result.is_some_and(|r| r.ok() && !r.can_repair()) && !matches!(repaired, Some(Repaired::Refused | Repaired::Failed));
        self.firewall.replace((text, if good { Tone::Good } else { Tone::Attention }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::AgentStatus;

    fn view(status: AgentStatus) -> app::View {
        app::View { allow: true, forced: false, open_at_signin: false, machine_run: false, status: Some(status), agent_note: None, firewall: None, startup_state: None }
    }

    fn listening() -> AgentStatus {
        AgentStatus {
            port: 7421,
            lan_allowed: true,
            pairing_allowed: true,
            listening: vec!["0.0.0.0:7421".into()],
            local_address: "192.168.1.50".into(),
            name: "PC".into(),
            key: "ab12 cd34 ef56 7890".into(),
            ..Default::default()
        }
    }

    #[test]
    fn copy_address_prefers_tailscale_then_the_lan_address() {
        let mut s = listening();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("192.168.1.50:7421"));
        s.tailscale = Some("pc.tailnet.ts.net:7421 (100.64.0.1)".into());
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("pc.tailnet.ts.net:7421"));
        s.tailscale = None;
        s.local_address = "fe80::1".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("[fe80::1]:7421"));
        // A routable address wins over a link-local one; a link-local one loses its interface number.
        s.local_address = "[fe80::1%12]:7500, 169.254.3.4:7500, 192.168.1.5:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("192.168.1.5:7500"));
        s.local_address = "[fe80::1%12]:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("[fe80::1]:7500"));
        // Nothing a Mac could type: a name, "Tailscale only", not listening, LAN off, turned off.
        for local in ["PC", "Tailscale only", ""] {
            s.local_address = local.into();
            assert_eq!(copy_address(&view(s.clone())), None, "{local}");
        }
        let mut s = listening();
        s.listening.clear();
        assert_eq!(copy_address(&view(s)), None);
        let mut s = listening();
        s.lan_allowed = false;
        assert_eq!(copy_address(&view(s)), None);
        let mut v = view(listening());
        v.allow = false;
        assert_eq!(copy_address(&v), None);
    }

    #[test]
    fn copy_address_works_with_an_explicit_bind() {
        // the agent reports its bound sockets, with their own port
        let mut s = listening();
        s.local_address = "192.168.1.50:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("192.168.1.50:7500"));
        s.local_address = "192.168.1.50:7500, [fe80::1]:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("192.168.1.50:7500"));
        s.local_address = "[fd00::5]:7500, 10.0.0.2:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("[fd00::5]:7500"));
        // a wildcard or loopback bind isn't something a Mac can type: skip to the next, or none
        s.local_address = "0.0.0.0:7500, 10.0.0.2:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("10.0.0.2:7500"));
        for local in ["0.0.0.0:7500", "[::]:7500", "127.0.0.1:7500", "0.0.0.0", "::1"] {
            s.local_address = local.into();
            assert_eq!(copy_address(&view(s.clone())), None, "{local}");
        }
        // bound to more sockets than the status has room for: the list is cut (", …") and the
        // kept entries still work, the routable one preferred
        let many: Vec<std::net::SocketAddr> =
            (1..=40u16).map(|i| format!("[fe80::{i:x}%12]:7500").parse().unwrap()).chain(["10.0.0.2:7500".parse().unwrap()]).collect();
        s.local_address = crate::ipc::local_address_list(&many);
        assert!(s.local_address.ends_with(", …"), "{}", s.local_address);
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("[fe80::1]:7500"));
        // the host agent lists routable sockets first, so the cut keeps the one a Mac can reach
        let mut routable = many.clone();
        crate::ipc::reachable_first(&mut routable);
        s.local_address = crate::ipc::local_address_list(&routable);
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("10.0.0.2:7500"));
    }

    #[test]
    fn copy_key_needs_a_known_key() {
        assert_eq!(copy_key(&view(listening())).as_deref(), Some("ab12 cd34 ef56 7890"));
        assert_eq!(copy_key(&view(AgentStatus { key: " ".into(), ..listening() })), None);
        let mut v = view(listening());
        v.allow = false;
        assert_eq!(copy_key(&v), None);
    }

    #[test]
    fn pairing_text_names_the_0_8_mac_app() {
        let s = AgentStatus { pairing_left: Some(95), ..listening() };
        let t = pairing_text(&view(s), 0);
        assert_eq!(t, "Open for 1:35. Open Glide on the other computer, select this PC, then type the code it shows here.");
        assert!(!t.contains("Control a Windows PC"));
    }

    #[test]
    fn paired_cells_are_name_day_and_fingerprint() {
        let p = crate::host::trust::PairedViewer { name: "Ada's Mac".into(), key: "00".repeat(32), paired: "2026-12-14T20:25:00Z".into() };
        let [name, day, key] = paired_cells(&p);
        assert_eq!((name.as_str(), day.as_str()), ("Ada's Mac", "2026-12-14"));
        assert_eq!(key, p.fingerprint());
        assert_eq!(key.len(), "0000 0000 0000 0000".len());
    }
}

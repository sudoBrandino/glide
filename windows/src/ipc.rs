//! The messages between Glide.exe's processes (docs/design/ONE_APP.md §2): the app, the host agent
//! (`--host-agent`) and the viewer sessions (`--session`) talk over one per-user named pipe,
//! `\\.\pipe\glide-<user SID>` (`win::pipe`: DACL for the current user only, remote clients
//! rejected, and each side checks the other runs as the same user).
//!
//! One JSON object per line, at most [`MAX_LINE`] bytes, like the Mac host's control socket
//! (mac/Sources/GlideCore/ControlSocket.swift). Every line is parsed strictly (unknown types and
//! fields are errors) and then validated ([`Msg::validate`]): lengths, characters, the pairing
//! code's shape. A connection that sends something invalid is closed. Platform independent and
//! unit-tested.
//!
//! | From → to | Messages |
//! |---|---|
//! | any client → app | `hello` (first, once: its role, pid, version) |
//! | second launch → app | `activate` (bring a window forward, see `app_args::activation`) |
//! | agent → app | `agent_status` (every 2 s and on changes), `pair_prompt`, `cloud_prompt`, `prompt_done` |
//! | agent → app | `update_asked` (the viewer wants Glide updated here) |
//! | app → agent | `update_state` (how that goes) |
//! | update helper → app | `query_health`; answer `health` |
//! | app → agent | `pair_answer`, `cloud_answer`, `open_pairing`, `close_pairing`, `end_cloud_session`, `end_files`, `quit` |
//! | session → app | `open_app` (the session window's Computers… / Open Glide) |
//! | app → session | `focus` (Connect on a computer whose session is already open), `settings` |
//!
//! On Linux the link is a Unix socket (`linux::socket`), and a session opened with an address instead
//! of a saved computer (`glide connect`) has no id.

use serde::{Deserialize, Serialize};

/// The longest line accepted (bytes, without the newline). Nothing in this protocol comes close.
pub const MAX_LINE: usize = 64 * 1024;
/// Clients one app serves at once; more are closed unread.
pub const MAX_CLIENTS: usize = 32;
/// The message format's version (`hello.v`). The app refuses another.
pub const VERSION: u32 = 1;

const MAX_NAME: usize = 256;
const MAX_TEXT: usize = 4096;
/// Most entries in a list field (`AgentStatus::listening`).
pub const MAX_LIST: usize = 64;

/// `AgentStatus::local_address` for an explicit bind: the listening sockets, `a, b, c`, cut after
/// the last whole entry that fits with `, …` so the status always passes [`Msg::validate`] however
/// many sockets the host is bound to. Every entry shown parses back as a socket address.
/// The order to list listening sockets in, so a cut list (`local_address_list`) keeps what a Mac
/// can reach: routable addresses first, then link-local, then wildcard and loopback. Stable.
pub fn reachable_first(addrs: &mut [std::net::SocketAddr]) {
    use std::net::IpAddr;
    addrs.sort_by_key(|a| match a.ip() {
        ip if ip.is_unspecified() || ip.is_loopback() => 2,
        IpAddr::V4(v4) if v4.is_link_local() => 1,
        IpAddr::V6(v6) if v6.segments()[0] & 0xffc0 == 0xfe80 => 1,
        _ => 0,
    });
}

pub fn local_address_list<T: ToString>(addrs: &[T]) -> String {
    const MORE: &str = ", …";
    let more = MORE.chars().count();
    let mut out = String::new();
    let mut len = 0;
    for (k, a) in addrs.iter().enumerate() {
        let a = a.to_string();
        let sep = if out.is_empty() { 0 } else { 2 };
        let room = if k + 1 == addrs.len() { MAX_NAME } else { MAX_NAME - more };
        if len + sep + a.chars().count() > room {
            out.push_str(if out.is_empty() { "…" } else { MORE });
            break;
        }
        if sep > 0 {
            out.push_str(", ");
        }
        out.push_str(&a);
        len += sep + a.chars().count();
    }
    out
}

/// Who is on the other end of a connection.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Agent,
    Session,
    /// A second launch of the app handing over its command line.
    Launch,
}

/// What host session the agent is running right now (`AgentStatus::host_session`,
/// `Msg::Sessions`, #104).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostSession {
    #[default]
    None,
    Direct,
    Cloud,
    /// Nobody has the screen, but somebody has the files here open (`AgentStatus::files_open`).
    Files,
}

impl HostSession {
    pub fn as_str(self) -> &'static str {
        match self {
            HostSession::None => "none",
            HostSession::Direct => "direct",
            HostSession::Cloud => "cloud",
            HostSession::Files => "files",
        }
    }
}

/// One-line machine-readable summary printed by `Glide.exe --sessions` for `install.ps1` (#104).
pub fn sessions_reply(host: HostSession, viewers: u32) -> String {
    format!("sessions host={} viewers={viewers}", host.as_str())
}

/// Parses a `Glide.exe --sessions` line back into `(host, viewers)`.
pub fn parse_sessions_reply(line: &str) -> Option<(HostSession, u32)> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "sessions" {
        return None;
    }
    let mut host = None;
    let mut viewers = None;
    for tok in parts {
        if let Some(v) = tok.strip_prefix("host=") {
            host = match v {
                "none" => Some(HostSession::None),
                "direct" => Some(HostSession::Direct),
                "cloud" => Some(HostSession::Cloud),
                _ => return None,
            };
        } else if let Some(v) = tok.strip_prefix("viewers=") {
            viewers = Some(v.parse::<u32>().ok()?);
        }
    }
    Some((host?, viewers?))
}

/// The button of a notification (`Msg::Notice`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NoticeButton {
    /// End this connection that is only for files, like `Msg::EndFiles`.
    /// `after`: what the notification says once the connection is over.
    Disconnect { id: u64, after: String },
    /// Show this folder in the file manager.
    Show { dir: std::path::PathBuf },
}

impl NoticeButton {
    pub fn label(&self) -> &'static str {
        match self {
            NoticeButton::Disconnect { .. } => "Disconnect",
            NoticeButton::Show { .. } => "Show",
        }
    }
}

/// Somebody who has the files of this computer open, without its screen (docs/PROTOCOL.md §15.1).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FilesOpen {
    /// The agent's number of the connection, for `Msg::EndFiles`.
    pub id: u64,
    pub name: String,
}

/// What the agent reports for Settings → This computer and the tray menu.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentStatus {
    /// The TCP port it listens on (7421).
    pub port: u16,
    /// LAN connections allowed (managed mode can turn them off).
    pub lan_allowed: bool,
    /// Local pairing allowed (managed mode can turn it off).
    pub pairing_allowed: bool,
    /// What it listens on ("0.0.0.0:7421"); empty = not listening.
    pub listening: Vec<String>,
    /// This PC's LAN address (or its name) for the status line. With an explicit bind, its
    /// listening sockets (`local_address_list`: cut to fit, ending `, …`).
    pub local_address: String,
    /// This PC's Tailscale address ("pc.tailnet.ts.net:7421 (100.64.0.1)"), when Tailscale runs.
    pub tailscale: Option<String>,
    /// Seconds left in the pairing window (None = closed).
    pub pairing_left: Option<u64>,
    /// Managed mode status ("Managed by Acme (Glide Cloud)"); None = not managed.
    pub cloud_status: Option<String>,
    /// The managed session running now ("Ada (ada@example.com) is connected").
    pub cloud_session: Option<String>,
    /// Live host session kind (direct, Glide Cloud relayed/reserved, or none).
    #[serde(default)]
    pub host_session: HostSession,
    /// Whether paired computers can reach this one from anywhere (`away::host::Reach`); None = no server
    /// is set. Left out then: an app of another version may not know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away: Option<AwayStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_open: Vec<FilesOpen>,
    /// An update a viewer asked for has to wait: files are on their way, also without the screen, or
    /// the session isn't the one that asked.
    #[serde(default)]
    pub hold: bool,
    /// An update has replaced the files this host runs from (`linux::replaced`). Left out otherwise: an app of another
    /// version may not know it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outdated: bool,
    /// Why the host couldn't bind its listening port (e.g., another Glide copy holds TCP 7421).
    /// Left out when listening or unknown: an app of another version may not know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_error: Option<String>,
    /// This PC's name as the other computer sees it.
    pub name: String,
    /// This PC's key fingerprint.
    pub key: String,
}

impl AgentStatus {
    /// What another computer can type to reach this one ("pc.tailnet.ts.net:7421",
    /// "192.168.1.50:7421"), when it listens and knows it. Tailscale first: it works away from home too.
    pub fn address(&self) -> Option<String> {
        if !self.lan_allowed || self.listening.is_empty() {
            return None;
        }
        if let Some(ts) = &self.tailscale {
            // "pc.tailnet.ts.net:7421 (100.64.0.1)"
            let name = ts.split(" (").next().unwrap_or(ts).trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
        // An IP address ("192.168.1.50"), or with an explicit bind the listening sockets
        // ("192.168.1.50:7421, [fe80::1%12]:7421"): the first one a Mac could reach, preferring a
        // routable address over a link-local one, whose interface number means nothing there.
        use std::net::{IpAddr, SocketAddr};
        let link_local = |ip: IpAddr| match ip {
            IpAddr::V4(v4) => v4.is_link_local(),
            IpAddr::V6(v6) => v6.segments()[0] & 0xffc0 == 0xfe80,
        };
        let usable: Vec<SocketAddr> = self
            .local_address
            .split(',')
            .map(str::trim)
            .filter_map(|a| a.parse::<SocketAddr>().ok().or_else(|| a.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, self.port))))
            .filter(|a| !a.ip().is_unspecified() && !a.ip().is_loopback())
            .collect();
        let mut a = usable.iter().find(|a| !link_local(a.ip())).or(usable.first()).copied()?;
        if let SocketAddr::V6(v6) = &mut a {
            v6.set_scope_id(0);
        }
        Some(a.to_string())
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AwayStatus {
    pub ready: bool,
    /// A sentence.
    pub text: String,
}

/// What a session window is doing.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Trying to reach its computer, the first time or again.
    Connecting,
    Connected,
    /// Disconnected by the user.
    Paused,
}

/// One message (one line). Variants without data are empty structs, so that unknown fields are
/// refused for them too.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Msg {
    /// First message of every client.
    Hello {
        v: u32,
        role: Role,
        pid: u32,
        /// The saved computer's id (sessions). A Linux session may have none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The app version (`CARGO_PKG_VERSION`).
        version: String,
    },
    /// A second launch: see `app_args::activation`.
    Activate {
        #[serde(default)]
        background: bool,
        #[serde(default)]
        this_computer: bool,
        #[serde(default)]
        pair: bool,
        /// Linux: open Settings.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        settings: bool,
        /// Linux: what the desktop gave the launch to bring a window forward with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    /// Local only. The app subscribes to processes running its own version.
    WatchIdentities {},
    IdentityStatus { report: crate::identity_details::Report },
    AgentStatus {
        status: AgentStatus,
    },
    /// A device asks to pair with this computer: show the code dialog. `seq` is the agent's claim
    /// number (`host::auth::PairRequest::seq`), unique per prompt.
    PairPrompt {
        seq: u64,
        /// "123 456"
        code: String,
        /// The other computer's name.
        name: String,
        /// Its address.
        peer: String,
        /// Its key fingerprint.
        viewer_key: String,
        /// This computer's key fingerprint.
        host_key: String,
    },
    /// Managed mode: someone in the organization asks for a session (docs/ENTERPRISE.md §6.4).
    CloudPrompt {
        seq: u64,
        text: String,
        detail: String,
        /// Declines by itself after this many seconds.
        timeout_s: u32,
    },
    /// The prompt `seq` is over (answered elsewhere, timed out, or the device gave up): close it.
    PromptDone {
        seq: u64,
    },
    PairAnswer {
        seq: u64,
        ok: bool,
    },
    CloudAnswer {
        seq: u64,
        accept: bool,
    },
    /// Open the pairing window (2 minutes).
    OpenPairing {},
    ClosePairing {},
    /// End the managed session.
    EndCloudSession {},
    /// End a connection that is only for files (`FilesOpen::id`).
    EndFiles {
        id: u64,
    },
    /// Agent → app: show the person here a notification.
    Notice {
        title: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        button: Option<NoticeButton>,
    },
    /// Stop (the switch was turned off, Glide quits, or a session was cancelled in the app).
    Quit {},
    /// Session → app: open the main window (the session's Computers… / Open Glide).
    OpenApp {
        #[serde(default)]
        this_computer: bool,
    },
    /// App → session: bring the window forward.
    Focus {
        /// Linux: the desktop's permission for it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    /// App → session of the same version: the user changed these, and they hold at once.
    Settings {
        live: Vec<crate::settings::Live>,
    },
    /// App → session of the same version: say what you are doing, now and whenever it changes
    /// (`SessionState`). An older session doesn't know the question, so it isn't asked.
    Follow {},
    /// Session → app: the answer to `Follow`.
    SessionState {
        state: SessionState,
    },
    /// Agent → app: the computer `by`, with this key (in hex), controls this one and wants its Glide
    /// updated (PROTOCOL.md §3.11).
    UpdateAsked {
        by: String,
        key: String,
    },
    /// App → agent: how an update goes, for that computer.
    UpdateState {
        step: crate::protocol::UpdateStep,
        percent: u8,
        version: String,
    },
    /// Update helper → app: how do you stand? Another version asks, so this and `hello` stay as they
    /// are, and the answer (`Health`) may only grow.
    QueryHealth {},
    Health {
        standing: crate::update::proof::Standing,
    },
    /// The installed app asks the old app to yield its mutex when idle.
    /// The app also asks its Windows host to stop only if still idle.
    HandOver {},
    /// Both false means the caller was refused.
    HandOverReply { accepted: bool, busy: bool },
    /// Launch (`Glide.exe --sessions`) → app: ask whether any host or viewer session is live (#104).
    QuerySessions {},
    /// App → launch: answer to `QuerySessions`.
    Sessions {
        host: HostSession,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cloud_session: Option<String>,
        viewers: u32,
    },
    /// Launch (`glide host`) → app: ask for the host agent's latest status while the window owns the socket.
    QueryAgentStatus {},
    /// App → launch: answer to `QueryAgentStatus` (`None` when the agent hasn't reported yet).
    AgentStatusReply {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<AgentStatus>,
    },
}

fn text_ok(s: &str, max: usize) -> Result<(), String> {
    if s.chars().count() > max {
        return Err(format!("text longer than {max} characters"));
    }
    if s.chars().any(|c| c.is_control() && c != '\n') {
        return Err("control character in text".into());
    }
    Ok(())
}

fn line_ok(s: &str, max: usize) -> Result<(), String> {
    text_ok(s, max)?;
    if s.contains('\n') {
        return Err("line break in a one-line field".into());
    }
    Ok(())
}

fn validate_agent_status(s: &AgentStatus) -> Result<(), String> {
    if s.listening.len() > MAX_LIST {
        return Err("too many listening addresses".into());
    }
    for a in &s.listening {
        line_ok(a, 64)?;
    }
    line_ok(&s.local_address, MAX_NAME)?;
    line_ok(&s.name, MAX_NAME)?;
    line_ok(&s.key, 128)?;
    if s.files_open.len() > MAX_LIST {
        return Err("too many connections".into());
    }
    for f in &s.files_open {
        line_ok(&f.name, MAX_NAME)?;
    }
    for t in [&s.tailscale, &s.cloud_status, &s.cloud_session, &s.listen_error, &s.away.as_ref().map(|a| a.text.clone())].into_iter().flatten() {
        line_ok(t, MAX_NAME * 2)?;
    }
    Ok(())
}

/// A pairing code as both screens show it: six digits, "123 456".
pub fn code_ok(code: &str) -> bool {
    let b = code.as_bytes();
    b.len() == 7 && b[3] == b' ' && b[..3].iter().chain(&b[4..]).all(u8::is_ascii_digit)
}

/// A saved computer's id (`connections::next_id`: "c1") or `org`.
pub fn id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

impl Msg {
    /// Checks what serde can't: lengths, characters, shapes.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Msg::Hello { v, pid, id, version, role } => {
                if *v != VERSION {
                    return Err(format!("message version {v}, expected {VERSION}"));
                }
                if *pid == 0 {
                    return Err("pid 0".into());
                }
                line_ok(version, 32)?;
                match (role, id) {
                    (Role::Session, Some(id)) if !id_ok(id) => Err("not a computer id".into()),
                    // The Windows app knows a session by its computer, and goes by that everywhere.
                    (Role::Session, None) if !cfg!(target_os = "linux") => Err("a session needs its computer id".into()),
                    (Role::Session, _) => Ok(()),
                    (_, Some(_)) => Err("only sessions have an id".into()),
                    _ => Ok(()),
                }
            }
            Msg::WatchIdentities {} => Ok(()),
            Msg::IdentityStatus { report } => report.validate(),
            Msg::AgentStatus { status: s } => validate_agent_status(s),
            Msg::AgentStatusReply { status } => status.as_ref().map_or(Ok(()), validate_agent_status),
            Msg::PairPrompt { seq, code, name, peer, viewer_key, host_key } => {
                if *seq == 0 {
                    return Err("seq 0".into());
                }
                if !code_ok(code) {
                    return Err("not a pairing code".into());
                }
                line_ok(name, MAX_NAME)?;
                line_ok(peer, MAX_NAME)?;
                line_ok(viewer_key, 128)?;
                line_ok(host_key, 128)
            }
            Msg::CloudPrompt { seq, text, detail, timeout_s } => {
                if *seq == 0 {
                    return Err("seq 0".into());
                }
                if *timeout_s == 0 || *timeout_s > 600 {
                    return Err("timeout out of range".into());
                }
                text_ok(text, MAX_TEXT)?;
                text_ok(detail, MAX_TEXT)
            }
            Msg::Notice { title, text, button } => {
                line_ok(title, MAX_NAME)?;
                if let Some(NoticeButton::Show { dir }) = button {
                    if !dir.is_absolute() || dir.as_os_str().len() > MAX_LINE / 4 {
                        return Err("not a folder".into());
                    }
                }
                text_ok(text, MAX_TEXT)
            }
            Msg::HandOverReply { accepted: true, busy: true } => Err("a busy app cannot hand over".into()),
            Msg::Sessions { cloud_session, .. } => {
                if let Some(t) = cloud_session {
                    line_ok(t, MAX_NAME * 2)?;
                }
                Ok(())
            }
            Msg::UpdateAsked { by, key } => {
                line_ok(key, 64)?;
                line_ok(by, MAX_NAME)
            }
            Msg::UpdateState { percent, version, .. } => {
                if *percent > 100 {
                    return Err("percent out of range".into());
                }
                line_ok(version, 64)
            }
            Msg::Activate { token: Some(t), .. } | Msg::Focus { token: Some(t) } => line_ok(t, MAX_NAME),
            Msg::Settings { live } if live.len() > MAX_LIST => Err("too many settings".into()),
            Msg::PromptDone { seq } | Msg::PairAnswer { seq, .. } | Msg::CloudAnswer { seq, .. } if *seq == 0 => Err("seq 0".into()),
            _ => Ok(()),
        }
    }

    /// The line to send (with its newline).
    pub fn encode(&self) -> String {
        let mut s = serde_json::to_string(self).expect("ipc message serializes");
        s.push('\n');
        s
    }
}

/// Parses and validates one line (without its newline).
pub fn parse(line: &str) -> Result<Msg, String> {
    if line.len() > MAX_LINE {
        return Err("line too long".into());
    }
    let m: Msg = serde_json::from_str(line).map_err(|e| format!("bad message: {e}"))?;
    m.validate()?;
    Ok(m)
}

/// Splits a byte stream into lines, refusing one longer than [`MAX_LINE`].
#[derive(Default)]
pub struct LineReader {
    buf: Vec<u8>,
}

impl LineReader {
    /// Adds `bytes`; returns the complete lines (without newlines, `\r\n` accepted). An error
    /// (too long, not UTF-8) means the connection must be closed.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, String> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=i).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > MAX_LINE {
                return Err("line too long".into());
            }
            out.push(String::from_utf8(line).map_err(|_| "line is not UTF-8".to_string())?);
        }
        if self.buf.len() > MAX_LINE {
            return Err("line too long".into());
        }
        Ok(out)
    }
}

/// `\\.\pipe\glide-<SID>`. None when `sid` doesn't look like a SID string ("S-1-5-21-…").
pub fn pipe_name(sid: &str) -> Option<String> {
    let rest = sid.strip_prefix("S-1-")?;
    let ok = !rest.is_empty() && sid.len() <= 184 && rest.split('-').all(|p| !p.is_empty() && p.len() <= 20 && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| format!(r"\\.\pipe\glide-{sid}"))
}

/// The app's single-instance mutex (per user, per session: `Local\`).
pub fn mutex_name(sid: &str) -> Option<String> {
    pipe_name(sid).map(|_| format!(r"Local\Glide-App-{sid}"))
}

/// The host agent's mutex: one agent per user session (a second one exits at once with
/// [`AGENT_ALREADY_RUNNING`]).
pub fn agent_mutex_name(sid: &str) -> Option<String> {
    pipe_name(sid).map(|_| format!(r"Local\Glide-Agent-{sid}"))
}

/// A pipe client talks to a server (same user, checked separately) only when the server's
/// integrity level (its mandatory label's RID: 0x1000 low, 0x2000 medium, 0x3000 high) is at
/// least the client's: a low-integrity process of the same user may have created the pipe before
/// the app started, and must not receive the agent's pairing prompts.
pub fn server_trusted(server_level: u32, client_level: u32) -> bool {
    server_level >= client_level
}

/// The agent's exit code when another agent already runs for this user.
pub const AGENT_ALREADY_RUNNING: u8 = 3;
/// The host agent's exit code when the AllowControl policy turns control of this PC off.
pub const AGENT_POLICY_OFF: u8 = 4;
/// The host agent's exit code when it runs as administrator (without `--allow-elevated`): the app
/// was started elevated. Starting it again won't help.
pub const AGENT_ELEVATED: u8 = 5;
/// The host agent's exit code when its settings (host.json) or this PC's key can't be read, or
/// there is no settings folder. Starting it again won't help until the file is fixed.
pub const AGENT_CONFIG_ERROR: u8 = 6;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Mode;
    use crate::settings::Live;
    use crate::view_size::StreamResolution;

    fn hello(role: Role, id: Option<&str>) -> Msg {
        Msg::Hello { v: VERSION, role, pid: 42, id: id.map(Into::into), version: "0.8.0".into() }
    }

    #[test]
    fn switching_has_no_path_and_no_ambiguous_answers() {
        assert_eq!(parse(r#"{"type":"hand_over"}"#).unwrap(), Msg::HandOver {});
        for line in [
            r#"{"type":"hand_over","path":"other"}"#,
            r#"{"type":"hand_over_reply","accepted":true}"#,
            r#"{"type":"hand_over_reply","accepted":true,"busy":true}"#,
            r#"{"type":"hand_over_reply","accepted":false,"busy":0}"#,
            r#"{"type":"hand_over_reply","accepted":false,"busy":false,"pid":12}"#,
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }

    #[test]
    fn server_integrity() {
        const LOW: u32 = 0x1000;
        const MEDIUM: u32 = 0x2000;
        const HIGH: u32 = 0x3000;
        assert!(server_trusted(MEDIUM, MEDIUM));
        assert!(server_trusted(HIGH, MEDIUM), "an elevated app may serve a normal agent");
        assert!(!server_trusted(LOW, MEDIUM), "a low-integrity squatter is refused");
        assert!(!server_trusted(MEDIUM, HIGH));
        assert!(server_trusted(LOW, LOW));
        assert!(!server_trusted(MEDIUM + 0x100, MEDIUM + 0x101));
    }

    #[test]
    fn reachable_first_orders_routable_then_link_local() {
        use std::net::SocketAddr;
        let mut a: Vec<SocketAddr> = ["0.0.0.0:1", "[fe80::1%3]:1", "169.254.0.9:1", "10.0.0.2:1", "127.0.0.1:1", "[fd00::5]:1"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        reachable_first(&mut a);
        let s: Vec<String> = a.iter().map(|x| x.to_string()).collect();
        assert_eq!(s, ["10.0.0.2:1", "[fd00::5]:1", "[fe80::1%3]:1", "169.254.0.9:1", "0.0.0.0:1", "127.0.0.1:1"]);
    }

    #[test]
    fn local_address_list_always_fits() {
        use std::net::SocketAddr;
        let a: Vec<SocketAddr> = ["192.168.1.50:7421", "[fe80::1%12]:7421"].iter().map(|s| s.parse().unwrap()).collect();
        assert_eq!(local_address_list(&a), "192.168.1.50:7421, [fe80::1%12]:7421");
        assert_eq!(local_address_list::<SocketAddr>(&[]), "");
        // many long sockets: whole entries only, then ", …", and the status still validates
        let many: Vec<SocketAddr> = (0..200u16).map(|i| format!("[fd12:3456:789a:bcde:f012:3456:789a:{i:04x}%4294967295]:65535").parse().unwrap()).collect();
        for n in [1, 4, 5, 6, 7, 200] {
            let l = local_address_list(&many[..n]);
            assert!(l.chars().count() <= MAX_NAME, "{n}: {} chars", l.chars().count());
            let status = AgentStatus { local_address: l.clone(), ..Default::default() };
            assert_eq!(Msg::AgentStatus { status }.validate(), Ok(()), "{n}");
            let (kept, cut) = l.strip_suffix(", …").map_or((l.as_str(), false), |k| (k, true));
            let kept: Vec<SocketAddr> = kept.split(", ").map(|e| e.parse().unwrap()).collect();
            assert_eq!(kept, many[..kept.len()], "{n}: a prefix of whole entries");
            assert_eq!(cut, kept.len() < n, "{n}: \", …\" exactly when some were left out");
        }
        // exactly at the limit: the last entry doesn't need room for ", …"
        let exact: Vec<String> = vec!["x".repeat(127), "y".repeat(127)];
        assert_eq!(local_address_list(&exact).chars().count(), MAX_NAME);
        // one entry too long on its own (never a real socket address): just "…"
        assert_eq!(local_address_list(&["z".repeat(MAX_NAME + 1)]), "…");
    }

    #[test]
    fn round_trip() {
        let all = [
            hello(Role::Agent, None),
            hello(Role::Session, Some("c1")),
            Msg::Activate { background: false, this_computer: true, pair: true, settings: false, token: None },
            Msg::Activate { background: false, this_computer: false, pair: false, settings: true, token: Some("abc-1".into()) },
            Msg::AgentStatus {
                status: AgentStatus {
                    hold: true,
                    outdated: true,
                    listen_error: None,
                    port: 7421,
                    lan_allowed: true,
                    pairing_allowed: true,
                    listening: vec!["0.0.0.0:7421".into()],
                    local_address: "192.168.1.50".into(),
                    tailscale: Some("pc.example.ts.net:7421 (100.64.0.1)".into()),
                    pairing_left: Some(119),
                    cloud_status: None,
                    cloud_session: None,
                    host_session: HostSession::Files,
                    files_open: vec![FilesOpen { id: 4, name: "dino-mbp".into() }],
                    away: Some(AwayStatus { ready: true, text: "Ready.".into() }),
                    name: "Gaming PC".into(),
                    key: "ab12-cd34".into(),
                },
            },
            Msg::PairPrompt { seq: 3, code: "123 456".into(), name: "dino-mbp".into(), peer: "100.64.0.2:53000".into(), viewer_key: "aa".into(), host_key: "bb".into() },
            Msg::CloudPrompt { seq: 1, text: "Ada asks…\nAccept?".into(), detail: "d".into(), timeout_s: 50 },
            Msg::PromptDone { seq: 3 },
            Msg::PairAnswer { seq: 3, ok: true },
            Msg::CloudAnswer { seq: 1, accept: false },
            Msg::OpenPairing {},
            Msg::ClosePairing {},
            Msg::EndCloudSession {},
            Msg::EndFiles { id: 4 },
            Msg::Notice { title: "dino-mbp is looking at files on this computer".into(), text: "You can turn this off.".into(), button: Some(NoticeButton::Disconnect { id: 4, after: "dino-mbp looked at files on this computer".into() }) },
            Msg::Notice { title: "Glide".into(), text: "Mac put 1 file into Documents".into(), button: Some(NoticeButton::Show { dir: std::env::temp_dir() }) },
            Msg::Notice { title: "Glide".into(), text: "t".into(), button: None },
            Msg::Quit {},
            Msg::OpenApp { this_computer: false },
            Msg::Focus { token: None },
            Msg::Focus { token: Some("abc-1".into()) },
            Msg::Settings { live: vec![Live::Hud(true), Live::Mode(None), Live::Mode(Some(Mode::Fast)), Live::Bitrate(crate::bitrate::BitratePreset::Balanced), Live::StreamResolution(StreamResolution::Max2560), Live::UsbOff] },
            Msg::Follow {},
            Msg::SessionState { state: SessionState::Connecting },
            Msg::HandOver {},
            Msg::HandOverReply { accepted: true, busy: false },
            Msg::HandOverReply { accepted: false, busy: true },
            Msg::HandOverReply { accepted: false, busy: false },
            Msg::QuerySessions {},
            Msg::Sessions { host: HostSession::Cloud, cloud_session: Some("Ada".into()), viewers: 2 },
            Msg::Sessions { host: HostSession::None, cloud_session: None, viewers: 0 },
            Msg::QueryAgentStatus {},
            Msg::AgentStatusReply { status: None },
            Msg::AgentStatusReply { status: Some(AgentStatus { port: 7422, name: "Box".into(), key: "ab12".into(), ..Default::default() }) },
        ];
        for m in all {
            let line = m.encode();
            assert!(line.ends_with('\n') && !line[..line.len() - 1].contains('\n'), "{line}");
            assert_eq!(parse(line.trim_end()).unwrap(), m, "{line}");
        }
        for (h, v) in [(HostSession::None, 0), (HostSession::Direct, 1), (HostSession::Cloud, 3)] {
            let s = sessions_reply(h, v);
            assert_eq!(parse_sessions_reply(&s), Some((h, v)), "{s}");
        }
        assert_eq!(parse_sessions_reply("sessions host=bogus viewers=0"), None);
        assert_eq!(parse_sessions_reply("error unknown command"), None);
        assert_eq!(Msg::Quit {}.encode(), "{\"type\":\"quit\"}\n");
        assert_eq!(parse(r#"{"type":"pair_answer","seq":7,"ok":false}"#).unwrap(), Msg::PairAnswer { seq: 7, ok: false });
        assert_eq!(parse(r#"{"type":"activate"}"#).unwrap(), Msg::Activate { background: false, this_computer: false, pair: false, settings: false, token: None });
        // As every version so far understands them.
        assert_eq!(Msg::Focus { token: None }.encode(), "{\"type\":\"focus\"}\n");
        assert!(!Msg::Activate { background: true, this_computer: false, pair: false, settings: false, token: None }.encode().contains("settings"));
        // listen_error is omitted when None and round-trips when Some.
        assert!(!Msg::AgentStatus { status: AgentStatus::default() }.encode().contains("listen_error"));
        let err_msg = Msg::AgentStatus { status: AgentStatus { listen_error: Some("TCP port 7421 is already used by Glide from the Microsoft Store.".into()), ..Default::default() } };
        assert_eq!(parse(err_msg.encode().trim_end()).unwrap(), err_msg);
    }

    #[test]
    fn strict_parsing() {
        for bad in [
            "",
            "{}",
            "[]",
            "not json",
            r#"{"type":"nope"}"#,
            r#"{"type":"quit","extra":1}"#,
            r#"{"type":"pair_answer","seq":7}"#,
            r#"{"type":"pair_answer","seq":"7","ok":true}"#,
            r#"{"type":"pair_answer","seq":-1,"ok":true}"#,
            r#"{"type":"agent_status","status":{"port":7421}}"#,
            r#"{"type":"hello","v":1,"role":"root","pid":1,"version":"x"}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad} parsed");
        }
    }

    #[test]
    fn validation() {
        assert_eq!(hello(Role::Session, None).validate().is_ok(), cfg!(target_os = "linux"), "`glide connect` has none; Windows takes none");
        let bad_hellos = [
            Msg::Hello { v: 2, role: Role::Agent, pid: 1, id: None, version: "x".into() },
            Msg::Hello { v: VERSION, role: Role::Agent, pid: 0, id: None, version: "x".into() },
            hello(Role::Session, Some("c1/../x")),
            hello(Role::Session, Some("")),
            hello(Role::Agent, Some("c1")),
            Msg::Hello { v: VERSION, role: Role::Agent, pid: 1, id: None, version: "x\u{7}".into() },
        ];
        for m in bad_hellos {
            assert!(m.validate().is_err(), "{m:?}");
            assert!(parse(m.encode().trim_end()).is_err());
        }
        let prompt = |code: &str, name: &str| Msg::PairPrompt { seq: 1, code: code.into(), name: name.into(), peer: "p".into(), viewer_key: "v".into(), host_key: "h".into() };
        assert!(prompt("123 456", "Mac").validate().is_ok());
        for code in ["123456", "12 3456", "abc def", "123 4567", "", "١٢٣ ٤٥٦"] {
            assert!(prompt(code, "Mac").validate().is_err(), "{code}");
        }
        assert!(prompt("123 456", "evil\nname").validate().is_err(), "line break in a name");
        assert!(prompt("123 456", "evil\u{1b}[2J").validate().is_err(), "escape in a name");
        assert!(prompt("123 456", &"x".repeat(257)).validate().is_err(), "name too long");
        assert!(prompt("123 456", "Brandon’s MacBook").validate().is_ok());
        assert!(Msg::Focus { token: Some("a\nb".into()) }.validate().is_err());
        assert!(Msg::Settings { live: vec![Live::UsbOff; MAX_LIST + 1] }.validate().is_err());
        assert!(Msg::PairAnswer { seq: 0, ok: true }.validate().is_err());
        assert!(Msg::PromptDone { seq: 0 }.validate().is_err());
        assert!(Msg::CloudPrompt { seq: 1, text: "t".into(), detail: "d".into(), timeout_s: 0 }.validate().is_err());
        assert!(Msg::CloudPrompt { seq: 1, text: "x".repeat(MAX_TEXT + 1), detail: "d".into(), timeout_s: 50 }.validate().is_err());
        let mut st = AgentStatus { listening: vec!["0.0.0.0:7421".into(); MAX_LIST + 1], ..Default::default() };
        assert!(Msg::AgentStatus { status: st.clone() }.validate().is_err());
        st.listening.clear();
        st.listen_error = Some("bad\nline".into());
        assert!(Msg::AgentStatus { status: st.clone() }.validate().is_err());
        st.listen_error = None;
        st.name = "PC\r".into();
        assert!(Msg::AgentStatus { status: st }.validate().is_err());
        assert!(parse(&"x".repeat(MAX_LINE + 1)).is_err());
    }

    #[test]
    fn line_reader() {
        let mut r = LineReader::default();
        assert_eq!(r.push(b"{\"type\":\"qu").unwrap(), Vec::<String>::new());
        assert_eq!(r.push(b"it\"}\r\n{\"type\":\"focus\"}\n{\"ty").unwrap(), vec!["{\"type\":\"quit\"}", "{\"type\":\"focus\"}"]);
        assert_eq!(r.push(b"pe\":\"focus\"}\n").unwrap(), vec!["{\"type\":\"focus\"}"]);
        // A line that never ends is cut off at MAX_LINE.
        let mut r = LineReader::default();
        assert!(r.push(&vec![b'x'; MAX_LINE]).is_ok());
        assert!(r.push(b"x").is_err());
        let mut r = LineReader::default();
        assert!(r.push(&[0xff, 0xfe, b'\n']).is_err(), "not UTF-8");
    }

    #[test]
    fn names() {
        let sid = "S-1-5-21-1004336348-1177238915-682003330-1001";
        assert_eq!(pipe_name(sid).unwrap(), format!(r"\\.\pipe\glide-{sid}"));
        assert_eq!(mutex_name(sid).unwrap(), format!(r"Local\Glide-App-{sid}"));
        assert_eq!(agent_mutex_name(sid).unwrap(), format!(r"Local\Glide-Agent-{sid}"));
        for bad in ["", "S-1-", "S-1-5-", "S-1-5--21", "S-1-5-x", r"S-1-5\..\x", "s-1-5-21", "S-1-5-21 ", "1-5-21"] {
            assert!(pipe_name(bad).is_none(), "{bad}");
        }
        assert!(id_ok("c12") && id_ok("org") && !id_ok("a b") && !id_ok(&"c".repeat(65)));
        assert!(code_ok("000 999") && !code_ok("000-999"));
    }
}

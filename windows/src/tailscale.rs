//! Tailscale detection, peer discovery, and Tailscale-first address resolution.
//!
//! Shared by both `glide-client.exe` (Windows viewer) and `glide-host.exe` (Windows host).
//! Zero hard dependency: queries `tailscale status --json` when Tailscale is installed and
//! running, and falls back gracefully to LAN/manual addressing when absent or logged out.
//!
//! Security: Tailscale never weakens Glide's Noise XX + pinned-key trust model. Discovered peers
//! still authenticate with their pinned X25519 keys (or 6-digit SAS pairing), and managed-mode
//! LAN restrictions (`lan_mode: false`, `DisableLANMode`) apply to Tailscale sessions too.

use crate::config::Config;
use crate::connections::Row;
use serde::Deserialize;
use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

/// Row id prefix for discovered Tailscale peers in the Connections window.
pub const TS_ROW_PREFIX: &str = "ts:";

/// Default timeout for querying `tailscale status --json`.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(2500);

/// Tailscale daemon backend state (`BackendState` in `tailscale status --json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendState {
    Running,
    Stopped,
    NeedsLogin,
    NeedsMachineAuth,
    Starting,
    NoState,
    Unknown(String),
}

impl BackendState {
    pub fn parse(raw: &str) -> BackendState {
        match raw.trim() {
            "Running" => BackendState::Running,
            "Stopped" => BackendState::Stopped,
            "NeedsLogin" => BackendState::NeedsLogin,
            "NeedsMachineAuth" => BackendState::NeedsMachineAuth,
            "Starting" => BackendState::Starting,
            "NoState" | "" => BackendState::NoState,
            other => BackendState::Unknown(other.to_string()),
        }
    }

    pub fn is_running(&self) -> bool {
        *self == BackendState::Running
    }

    pub fn label(&self) -> &str {
        match self {
            BackendState::Running => "Running",
            BackendState::Stopped => "Stopped",
            BackendState::NeedsLogin => "Logged out (needs login)",
            BackendState::NeedsMachineAuth => "Needs machine approval",
            BackendState::Starting => "Starting",
            BackendState::NoState => "Not started",
            BackendState::Unknown(s) => s.as_str(),
        }
    }
}

/// Normalized peer OS reported by Tailscale (`OS` field).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Os {
    MacOS,
    Windows,
    Linux,
    Ios,
    Android,
    Other(String),
}

impl Os {
    pub fn parse(raw: &str) -> Os {
        let s = raw.trim();
        match s.to_ascii_lowercase().as_str() {
            "macos" | "darwin" => Os::MacOS,
            "windows" => Os::Windows,
            "linux" => Os::Linux,
            "ios" => Os::Ios,
            "android" => Os::Android,
            _ => Os::Other(s.to_string()),
        }
    }

    /// As `protocol::HostType::id`.
    pub fn id(&self) -> &'static str {
        match self {
            Os::MacOS => "mac",
            Os::Windows => "windows",
            Os::Linux => "linux",
            _ => "",
        }
    }

    /// Can Glide run there and be controlled?
    pub fn has_host(&self) -> bool {
        matches!(self, Os::MacOS | Os::Windows | Os::Linux)
    }

    pub fn display_name(&self) -> &str {
        match self {
            Os::MacOS => "macOS",
            Os::Windows => "Windows",
            Os::Linux => "Linux",
            Os::Ios => "iOS",
            Os::Android => "Android",
            Os::Other(s) if !s.is_empty() => s.as_str(),
            Os::Other(_) => "Unknown",
        }
    }
}

/// Whether Tailscale currently has a direct peer-to-peer path or is routing via a DERP relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionKind {
    Direct(String),
    Relay(String),
    Unknown,
}

impl ConnectionKind {
    pub fn is_direct(&self) -> bool {
        matches!(self, ConnectionKind::Direct(_))
    }

    pub fn is_relayed(&self) -> bool {
        matches!(self, ConnectionKind::Relay(_))
    }

    pub fn short_label(&self) -> String {
        match self {
            ConnectionKind::Direct(_) => "direct".into(),
            ConnectionKind::Relay(d) if !d.is_empty() => format!("relay ({d})"),
            ConnectionKind::Relay(_) => "relay".into(),
            ConnectionKind::Unknown => String::new(),
        }
    }
}

/// One node in a Tailscale tailnet (`Self` or an entry in `Peer`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: String,
    pub host_name: String,
    /// MagicDNS FQDN with trailing dots removed (e.g. `"studio-mac.tail12345.ts.net"`).
    pub dns_name: Option<String>,
    pub os: Os,
    pub tailscale_ips: Vec<String>,
    pub online: bool,
    pub active: bool,
    pub cur_addr: Option<String>,
    pub relay: Option<String>,
    pub last_seen: Option<String>,
    pub tags: Vec<String>,
}

impl Node {
    /// First Tailscale IPv4 address (preferring 100.64.0.0/10).
    pub fn ipv4(&self) -> Option<&str> {
        self.tailscale_ips
            .iter()
            .find(|ip| is_tailscale_ipv4(ip))
            .or_else(|| self.tailscale_ips.iter().find(|ip| !ip.contains(':') && !ip.is_empty()))
            .map(String::as_str)
    }

    /// First Tailscale IPv6 address (preferring fd7a:115c:a1e0::/48).
    pub fn ipv6(&self) -> Option<&str> {
        self.tailscale_ips
            .iter()
            .find(|ip| is_tailscale_ipv6(ip))
            .or_else(|| self.tailscale_ips.iter().find(|ip| ip.contains(':')))
            .map(String::as_str)
    }

    /// First DNS label of `dns_name` (e.g. `"studio-mac"` from `"studio-mac.tail12345.ts.net"`).
    pub fn short_dns_name(&self) -> Option<&str> {
        self.dns_name.as_deref().and_then(|d| d.split('.').next()).filter(|s| !s.is_empty())
    }

    /// Name for lists and the CLI: the MagicDNS label (assigned by the tailnet), else the
    /// self-reported HostName, else an IP.
    pub fn display_name(&self) -> &str {
        if let Some(s) = self.short_dns_name() {
            return s;
        }
        if !self.host_name.is_empty() {
            return &self.host_name;
        }
        if let Some(ip) = self.ipv4() {
            return ip;
        }
        &self.id
    }

    pub fn connection_kind(&self) -> ConnectionKind {
        if let Some(cur) = self.cur_addr.as_deref().filter(|s| !s.is_empty()) {
            return ConnectionKind::Direct(cur.to_string());
        }
        if let Some(r) = self.relay.as_deref().filter(|s| !s.is_empty()) {
            return ConnectionKind::Relay(r.to_string());
        }
        ConnectionKind::Unknown
    }

    /// Best stable address to show and store: MagicDNS FQDN when enabled and present, else
    /// Tailscale IPv4, else IPv6, else DNS name.
    pub fn preferred_address(&self, magic_dns_enabled: bool) -> Option<&str> {
        if magic_dns_enabled {
            if let Some(d) = self.dns_name.as_deref().filter(|s| !s.is_empty()) {
                return Some(d);
            }
        }
        self.ipv4().or_else(|| self.ipv6()).or(self.dns_name.as_deref())
    }

    /// Whether `raw_host` names this node by tailnet data the user can rely on: one of its
    /// Tailscale IPs, its full MagicDNS name, or the bare first label of that name when the node
    /// is in this tailnet (`own_suffix`, the tailnet's MagicDNS suffix). The self-reported
    /// HostName, mDNS (`.local`) names and `CurAddr` never match: any node can claim a HostName,
    /// a node shared in from another tailnet has the same labels, and peers behind one NAT share
    /// a `CurAddr`.
    pub fn is_named_by(&self, raw_host: &str, own_suffix: Option<&str>) -> bool {
        let q = normalize_host(raw_host);
        if q.is_empty() {
            return false;
        }
        let q_ip = q.split('%').next().unwrap_or(&q);
        if self.tailscale_ips.iter().any(|ip| ip.eq_ignore_ascii_case(q_ip)) {
            return true;
        }
        let Some(dns) = self.dns_name.as_deref().filter(|d| !d.is_empty()) else { return false };
        if dns.eq_ignore_ascii_case(&q) {
            return true;
        }
        match own_suffix.filter(|s| !s.is_empty()) {
            Some(sfx) if !q.contains('.') && !q.contains(':') => dns.eq_ignore_ascii_case(&format!("{q}.{sfx}")),
            _ => false,
        }
    }

    /// Search a single peer outside the context of a tailnet.
    pub fn matches_filter(&self, filter: &str) -> bool {
        crate::connections::Search::new(filter).matches(self.search_fields(""))
    }

    fn search_fields<'a>(&'a self, tailnet: &'a str) -> impl Iterator<Item = &'a str> {
        let fields = ["tailscale", tailnet, self.display_name(), &self.host_name, self.dns_name.as_deref().unwrap_or_default(), self.os.display_name()];
        fields.into_iter().chain(self.tailscale_ips.iter().chain(&self.tags).map(String::as_str))
    }
}

/// Parsed snapshot from `tailscale status --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub backend_state: BackendState,
    pub magic_dns_suffix: Option<String>,
    pub magic_dns_enabled: bool,
    pub tailnet_name: Option<String>,
    pub self_node: Option<Node>,
    pub peers: Vec<Node>,
}

impl Status {
    pub fn is_running(&self) -> bool {
        self.backend_state.is_running() && self.self_node.is_some()
    }

    pub fn self_preferred_address(&self) -> Option<&str> {
        self.self_node.as_ref()?.preferred_address(self.magic_dns_enabled)
    }

    /// Ordered display addresses for this machine: MagicDNS name first (if enabled), then
    /// Tailscale IPv4, else IPv6.
    pub fn self_display_addresses(&self) -> Vec<(String, &'static str)> {
        if !self.is_running() {
            return Vec::new();
        }
        let Some(me) = self.self_node.as_ref() else { return Vec::new() };
        let mut out: Vec<(String, &'static str)> = Vec::new();
        if self.magic_dns_enabled {
            if let Some(dns) = me.dns_name.as_deref().filter(|s| !s.is_empty()) {
                out.push((dns.to_string(), "Tailscale MagicDNS"));
            }
        }
        if let Some(v4) = me.ipv4() {
            if !out.iter().any(|(a, _)| a.eq_ignore_ascii_case(v4)) {
                out.push((v4.to_string(), "Tailscale"));
            }
        } else if out.is_empty() {
            if let Some(v6) = me.ipv6() {
                out.push((v6.to_string(), "Tailscale IPv6"));
            }
        }
        out
    }

    /// Peers filtered and ranked: online before offline, direct before relay before unknown,
    /// then alphabetically by display name.
    /// The peers that Glide can control, online ones first. Whether Glide runs there isn't known.
    pub fn computers(&self, include_offline: bool, filter: &str) -> Vec<&Node> {
        let mut v = self.ranked_peers(None, include_offline, filter);
        v.retain(|p| p.os.has_host());
        v
    }

    pub fn ranked_peers(&self, os_filter: Option<&Os>, include_offline: bool, filter: &str) -> Vec<&Node> {
        let search = crate::connections::Search::new(filter);
        let tailnet = self.tailnet_name.as_deref().unwrap_or_default();
        let mut out: Vec<&Node> = self
            .peers
            .iter()
            .filter(|p| {
                os_filter.is_none_or(|want| &p.os == want)
                    && (include_offline || p.online)
                    && search.matches(p.search_fields(tailnet))
            })
            .collect();
        out.sort_by(|a, b| {
            (!a.online)
                .cmp(&!b.online)
                .then_with(|| path_rank(a).cmp(&path_rank(b)))
                .then_with(|| a.display_name().to_lowercase().cmp(&b.display_name().to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    /// The peer `raw_host` names (`Node::is_named_by`), preferring an online one.
    pub fn find_peer(&self, raw_host: &str) -> Option<&Node> {
        let sfx = self.magic_dns_suffix.as_deref();
        self.ranked_peers(None, true, "").into_iter().find(|p| p.is_named_by(raw_host, sfx))
    }
}

fn path_rank(n: &Node) -> u8 {
    match n.connection_kind() {
        ConnectionKind::Direct(_) => 0,
        ConnectionKind::Relay(_) => if n.active { 1 } else { 2 },
        ConnectionKind::Unknown => 3,
    }
}

/// Result of probing local Tailscale availability (never fails hard).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    NotInstalled,
    NotRunning { state: BackendState, detail: Option<String> },
    Running(Box<Status>),
}

impl Probe {
    pub fn status(&self) -> Option<&Status> {
        match self {
            Probe::Running(s) => Some(s),
            _ => None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.status().is_some()
    }
}

/// Tailscale-first resolution result for dialing a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// Canonical `host:port` target for display and key pinning.
    pub canonical_target: String,
    /// Ordered `host:port` dial candidates: at most the peer's Tailscale IPv4, then
    /// `canonical_target`, which is always last.
    pub candidates: Vec<String>,
    /// Matched Tailscale peer, if any.
    pub peer: Option<Node>,
    /// True when a Tailscale IP was put ahead of `canonical_target`.
    pub uses_tailscale_first: bool,
}

// ------------------------------------------------------------------ classification & hygiene

/// Strip control and bidirectional-override characters from untrusted peer strings.
pub fn clean_display(raw: &str) -> String {
    raw.chars()
        .filter(|&c| {
            let v = c as u32;
            if c.is_control() {
                return false;
            }
            !matches!(v, 0x202A..=0x202E | 0x2066..=0x2069 | 0x200E | 0x200F | 0x061C)
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Normalize a host (without port) for matching: trimmed, brackets stripped, trailing dots removed, lowercased.
pub fn normalize_host(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        s = inner;
    }
    s.trim_end_matches('.').to_ascii_lowercase()
}

/// Split `host`, `host:port`, `[v6]`, `[v6]:port`, or bare `v6` into `(host, Option<port>)`.
pub fn split_host_port(raw: &str) -> (String, Option<u16>) {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some(close) = rest.find(']') {
            let host = rest[..close].to_string();
            let port = rest[close + 1..].strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).filter(|&p| p != 0);
            return (host, port);
        }
    }
    if s.matches(':').count() == 1 {
        if let Some((h, p)) = s.split_once(':') {
            if let Ok(port) = p.parse::<u16>() {
                if port != 0 {
                    return (h.to_string(), Some(port));
                }
            }
        }
    }
    (s.to_string(), None)
}

/// Format `host` and `port` into `host:port` or `[v6]:port`.
pub fn format_host_port(host: &str, port: u16) -> String {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    if h.contains(':') {
        format!("[{h}]:{port}")
    } else {
        format!("{h}:{port}")
    }
}

/// True if `addr` is an IPv4 address in Tailscale's CGNAT range (`100.64.0.0/10`).
pub fn is_tailscale_ipv4(addr: &str) -> bool {
    addr.trim().parse::<Ipv4Addr>().is_ok_and(|ip| {
        let [a, b, _, _] = ip.octets();
        a == 100 && (b & 0xC0) == 64
    })
}

/// True if `addr` is an IPv6 address in Tailscale's ULA prefix (`fd7a:115c:a1e0::/48`).
pub fn is_tailscale_ipv6(addr: &str) -> bool {
    let s = addr.trim().trim_start_matches('[').trim_end_matches(']');
    let s = s.split('%').next().unwrap_or(s);
    s.parse::<Ipv6Addr>().is_ok_and(|ip| {
        let o = ip.octets();
        o[..6] == [0xFD, 0x7A, 0x11, 0x5C, 0xA1, 0xE0]
    })
}

/// True if `addr` is a Tailscale IPv4, Tailscale IPv6, or `.ts.net` MagicDNS hostname.
pub fn is_tailscale_address(addr: &str) -> bool {
    let host = normalize_host(addr);
    if is_tailscale_ipv4(&host) || is_tailscale_ipv6(&host) {
        return true;
    }
    host.ends_with(".ts.net") && host.len() > ".ts.net".len()
}

/// True if `ip` (handling IPv4-mapped IPv6) belongs to a Tailscale address range.
pub fn is_tailscale_peer_ip(ip: IpAddr) -> bool {
    match crate::peers::canonical(ip) {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 100 && (b & 0xC0) == 64
        }
        IpAddr::V6(v6) => {
            let o = v6.octets();
            o[..6] == [0xFD, 0x7A, 0x11, 0x5C, 0xA1, 0xE0]
        }
    }
}

// ------------------------------------------------------------------ JSON parsing

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawStatus {
    backend_state: Option<String>,
    #[serde(rename = "MagicDNSSuffix")]
    magic_dns_suffix: Option<String>,
    current_tailnet: Option<RawTailnet>,
    #[serde(rename = "Self")]
    self_node: Option<RawNode>,
    peer: Option<HashMap<String, RawNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawTailnet {
    name: Option<String>,
    #[serde(rename = "MagicDNSSuffix")]
    magic_dns_suffix: Option<String>,
    #[serde(rename = "MagicDNSEnabled")]
    magic_dns_enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawNode {
    #[serde(rename = "ID")]
    id: Option<String>,
    host_name: Option<String>,
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "OS")]
    os: Option<String>,
    #[serde(rename = "TailscaleIPs")]
    tailscale_ips: Option<Vec<String>>,
    online: Option<bool>,
    active: Option<bool>,
    cur_addr: Option<String>,
    relay: Option<String>,
    last_seen: Option<String>,
    tags: Option<Vec<String>>,
}

fn clean_dns_name(raw: Option<&str>) -> Option<String> {
    let s = clean_display(raw?);
    let trimmed = s.trim_end_matches('.');
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn convert_node(r: RawNode, fallback_id: &str) -> Node {
    let ips = r
        .tailscale_ips
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let cur_addr = r.cur_addr.map(|s| clean_display(&s)).filter(|s| !s.is_empty());
    let relay = r.relay.map(|s| clean_display(&s)).filter(|s| !s.is_empty());
    let tags = r.tags.unwrap_or_default().into_iter().map(|s| clean_display(&s)).filter(|s| !s.is_empty()).collect();
    let last_seen = r
        .last_seen
        .map(|s| clean_display(&s))
        .filter(|s| !s.is_empty() && !s.starts_with("0001-01-01"));
    Node {
        id: clean_display(r.id.as_deref().unwrap_or(fallback_id)),
        host_name: crate::util::shown_name(r.host_name.as_deref().unwrap_or("")), // each computer names itself
        dns_name: clean_dns_name(r.dns_name.as_deref()),
        os: Os::parse(r.os.as_deref().unwrap_or("")),
        tailscale_ips: ips,
        online: r.online.unwrap_or(false),
        active: r.active.unwrap_or(false),
        cur_addr,
        relay,
        last_seen,
        tags,
    }
}

/// Parse the JSON output of `tailscale status --json`. Returns None on invalid JSON.
pub fn parse_status_json(text: &str) -> Option<Status> {
    let raw: RawStatus = serde_json::from_str(text).ok()?;
    let backend_state = BackendState::parse(raw.backend_state.as_deref().unwrap_or(""));
    let magic_dns_suffix = clean_dns_name(
        raw.current_tailnet
            .as_ref()
            .and_then(|t| t.magic_dns_suffix.as_deref())
            .or(raw.magic_dns_suffix.as_deref()),
    );
    let tailnet_name = raw
        .current_tailnet
        .as_ref()
        .and_then(|t| t.name.as_deref())
        .map(clean_display)
        .filter(|s| !s.is_empty());
    let self_node = raw.self_node.map(|n| convert_node(n, "self"));
    let magic_dns_enabled = raw
        .current_tailnet
        .as_ref()
        .and_then(|t| t.magic_dns_enabled)
        .unwrap_or_else(|| magic_dns_suffix.is_some() && self_node.as_ref().and_then(|n| n.dns_name.as_ref()).is_some());
    let peers = raw.peer.unwrap_or_default().into_iter().map(|(k, n)| convert_node(n, &k)).collect();
    Some(Status { backend_state, magic_dns_suffix, magic_dns_enabled, tailnet_name, self_node, peers })
}

// ------------------------------------------------------------------ CLI discovery & probing

fn join_cli_path(base: &str, parts: &[&str], is_windows: bool) -> PathBuf {
    let sep = if is_windows { '\\' } else { '/' };
    let mut s = base.trim_end_matches(['/', '\\']).to_string();
    for part in parts {
        if !s.is_empty() {
            s.push(sep);
        }
        s.push_str(part);
    }
    PathBuf::from(s)
}

/// Whether user-controlled CLI locations are searched by default: only in debug builds.
pub const USER_CLI_PATHS_BY_DEFAULT: bool = cfg!(debug_assertions);

/// Candidate executable paths for the local `tailscale` CLI (unit-tested for both Windows and
/// Unix). Without `allow_user_paths` only system locations: `%ProgramFiles%` (writable by
/// administrators only) on Windows, the app and `/usr/local/bin` on macOS, `/usr/bin` (where the
/// packages of Linux put it) and `/usr/local/bin` on Linux. With it also `GLIDE_TAILSCALE_CLI`,
/// `%LOCALAPPDATA%`, Homebrew and `PATH`, which the user (or anything running as the user) controls:
/// debug builds and CLI listings the user typed.
pub fn candidate_cli_paths(env: impl Fn(&str) -> Option<String>, is_windows: bool, allow_user_paths: bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    let var = |k: &str| env(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if allow_user_paths {
        if let Some(custom) = var("GLIDE_TAILSCALE_CLI") {
            push(PathBuf::from(custom));
        }
    }
    if is_windows {
        for v in ["ProgramFiles", "ProgramW6432"] {
            if let Some(base) = var(v) {
                push(join_cli_path(&base, &["Tailscale", "tailscale.exe"], true));
            }
        }
        if allow_user_paths {
            if let Some(base) = var("LOCALAPPDATA") {
                push(join_cli_path(&base, &["Tailscale", "tailscale.exe"], true));
            }
            for dir in var("PATH").unwrap_or_default().split(';').map(str::trim).filter(|s| !s.is_empty()) {
                push(join_cli_path(dir, &["tailscale.exe"], true));
            }
        }
    } else {
        push(PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"));
        push(PathBuf::from("/usr/bin/tailscale"));
        push(PathBuf::from("/usr/local/bin/tailscale"));
        if allow_user_paths {
            push(PathBuf::from("/opt/homebrew/bin/tailscale"));
            for dir in var("PATH").unwrap_or_default().split(':').map(str::trim).filter(|s| !s.is_empty()) {
                push(join_cli_path(dir, &["tailscale"], false));
            }
        }
    }
    out
}

pub fn find_cli_with(env: impl Fn(&str) -> Option<String>, is_windows: bool, allow_user_paths: bool, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    candidate_cli_paths(env, is_windows, allow_user_paths).into_iter().find(|p| exists(p))
}

pub fn find_cli(allow_user_paths: bool) -> Option<PathBuf> {
    find_cli_with(|k| std::env::var(k).ok(), cfg!(windows), allow_user_paths, |p| p.is_file())
}

/// Probe the local Tailscale daemon with the default timeout (zero hard dependency; never panics).
pub fn probe() -> Probe {
    probe_with(PROBE_TIMEOUT, USER_CLI_PATHS_BY_DEFAULT)
}

/// `probe` for a CLI listing the user typed (`--tailscale`): user CLI locations count too.
pub fn probe_for_cli() -> Probe {
    probe_with(PROBE_TIMEOUT, true)
}

pub fn probe_timeout(timeout: Duration) -> Probe {
    probe_with(timeout, USER_CLI_PATHS_BY_DEFAULT)
}

fn probe_with(timeout: Duration, allow_user_paths: bool) -> Probe {
    let Some(cli) = find_cli(allow_user_paths) else {
        return Probe::NotInstalled;
    };
    let Some((code, stdout, stderr)) = run_cli(&cli, &["status", "--json"], timeout) else {
        return Probe::NotRunning { state: BackendState::NoState, detail: Some("tailscale status timed out".into()) };
    };
    interpret(code, &stdout, &stderr)
}

/// Longest `detail` kept from the CLI's error output (in characters).
pub const MAX_DETAIL: usize = 200;

/// What a `tailscale status --json` run means (pure; mirrored in GlideCore `Tailscale.interpret`).
pub fn interpret(code: i32, stdout: &str, stderr: &str) -> Probe {
    if let Some(st) = parse_status_json(stdout) {
        return if st.is_running() {
            Probe::Running(Box::new(st))
        } else {
            let detail = Some(st.backend_state.label().to_string());
            Probe::NotRunning { state: st.backend_state, detail }
        };
    }
    let err_text: String = clean_display(if stderr.trim().is_empty() { stdout } else { stderr }).chars().take(MAX_DETAIL).collect();
    if code != 0 {
        let state = if err_text.to_ascii_lowercase().contains("logged out") { BackendState::NeedsLogin } else { BackendState::Stopped };
        let detail = Some(if err_text.is_empty() { format!("exit {code}") } else { err_text });
        return Probe::NotRunning { state, detail };
    }
    let detail = Some(if err_text.is_empty() { "invalid tailscale status output".into() } else { err_text });
    Probe::NotRunning { state: BackendState::NoState, detail }
}

/// Output kept per stream; the rest is read and dropped so the CLI never blocks on a full pipe.
const MAX_OUTPUT: usize = 4 << 20;

fn read_capped(mut r: impl Read) -> String {
    let mut kept = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = MAX_OUTPUT.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Runs the CLI with a hard timeout. The pipe readers are never joined: after a kill, a
/// grandchild may still hold the pipes, so their output is awaited only until the deadline.
fn run_cli(exe: &Path, args: &[&str], timeout: Duration) -> Option<(i32, String, String)> {
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(p) = pipe {
            std::thread::spawn(move || {
                let _ = tx.send(read_capped(p));
            });
        }
        rx
    };
    let out_rx = reader(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err_rx = reader(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let left = |now: Instant| deadline.saturating_duration_since(now).max(Duration::from_millis(200));
    let out = out_rx.recv_timeout(left(Instant::now())).ok()?;
    let err = err_rx.recv_timeout(left(Instant::now())).unwrap_or_default();
    Some((status.code().unwrap_or(-1), out, err))
}

// ------------------------------------------------------------------ resolution & binding

/// Dial candidates (`host:port`) for `target_addr`, Tailscale first. Only when its host names an
/// online peer by MagicDNS name or bare label (`Node::is_named_by`) does the peer's Tailscale
/// IPv4 go first (no DNS lookup, and it works when the resolver doesn't know MagicDNS). The
/// target itself is always the last candidate: it is what the user gave and what the key is
/// pinned under, and the dialers fall back to it when the substitute fails in any way before
/// authentication (only the target reports a changed host key). Otherwise just the target.
/// `port` is for a target without one; None leaves it without, for `net::tcp_connect` to find.
/// Mirrors GlideCore `Tailscale.resolveDial`.
pub fn resolve_dial(target_addr: &str, port: Option<u16>, status: Option<&Status>, prefer_tailscale: bool) -> Resolution {
    let (host, opt_port) = split_host_port(target_addr);
    let at = |h: &str| match opt_port.or(port) {
        Some(p) => format_host_port(h, p),
        None => h.trim().to_string(),
    };
    let canonical = at(&host);
    let peer = status
        .filter(|s| prefer_tailscale && s.is_running())
        .and_then(|s| s.find_peer(&host))
        .filter(|p| p.online)
        .filter(|p| p.ipv4().is_some_and(|v4| !v4.eq_ignore_ascii_case(&normalize_host(&host))));
    match peer {
        Some(p) => Resolution {
            canonical_target: canonical.clone(),
            candidates: vec![at(p.ipv4().unwrap_or_default()), canonical],
            peer: Some(p.clone()),
            uses_tailscale_first: true,
        },
        None => Resolution { canonical_target: canonical.clone(), candidates: vec![canonical], peer: None, uses_tailscale_first: false },
    }
}

/// Bind address for `glide-host.exe --tailscale-only`: this PC's Tailscale IPv4, else IPv6 (as
/// Glide Host on the Mac). Fails closed if Tailscale is not running or has no Tailscale IP.
pub fn host_bind_addrs(probe: &Probe, port: u16) -> Result<Vec<String>, String> {
    let st = match probe {
        Probe::Running(s) => s,
        Probe::NotInstalled => return Err("tailscale-only mode requested, but Tailscale is not installed".into()),
        Probe::NotRunning { state, detail } => {
            let extra = detail.as_deref().map(|d| format!(" ({d})")).unwrap_or_default();
            return Err(format!("tailscale-only mode requested, but Tailscale is {}{extra}", state.label()));
        }
    };
    let Some(me) = st.self_node.as_ref() else {
        return Err("tailscale-only mode requested, but Tailscale reported no local node".into());
    };
    match me.ipv4().or_else(|| me.ipv6()) {
        Some(ip) => Ok(vec![format_host_port(ip, port)]),
        None => Err("tailscale-only mode requested, but Tailscale reported no local IP address".into()),
    }
}

// ------------------------------------------------------------------ UI & CLI formatting

/// The picker keeps saved names, favorites, groups and last-use dates. Fold in discovery only
/// for the same endpoint that Connect would reuse. A different alias or port may have its own
/// trust record. Presence says nothing about whether Glide is listening on the peer.
pub fn picker_rows(cfg: &Config, status: Option<&Status>, filter: &str, favorites: bool, now: SystemTime) -> Vec<Row> {
    let Some(st) = status.filter(|s| s.is_running()) else {
        return crate::connections::saved_rows(cfg, filter, favorites, now);
    };
    let search = crate::connections::Search::new(filter);
    let mut rows = crate::connections::saved_rows(cfg, "", favorites, now);
    let mut peers = HashMap::new();
    for peer in st.computers(true, "") {
        if let Some(addr) = peer.preferred_address(st.magic_dns_enabled) {
            peers.entry(crate::net::parse_addr(addr).to_ascii_lowercase()).or_insert(peer);
        }
    }
    let mut represented = std::collections::HashSet::new();
    rows.retain_mut(|r| {
        let saved = [r.name.as_str(), &r.address, &r.group];
        let key = crate::net::parse_addr(&r.address).to_ascii_lowercase();
        let Some(peer) = peers.get(&key).filter(|_| r.supported) else { return search.matches(saved) };
        represented.insert(format!("{TS_ROW_PREFIX}{}", peer.id));
        let presence = if peer.online { "Online" } else { "Offline" };
        r.online = Some(peer.online);
        r.status = format!("{presence} on Tailscale · {}", r.status);
        // One computer: a saved name and a Tailscale IP may each match a different word.
        search.matches(saved.into_iter().chain(peer.search_fields(st.tailnet_name.as_deref().unwrap_or_default())))
    });
    if !favorites {
        rows.extend(peer_rows(st, cfg, filter, true, now).into_iter().filter(|r| !represented.contains(&r.id)));
    }
    rows
}

/// Build Connections-window rows for the computers on Tailscale (`TS_ROW_PREFIX`).
/// Respects managed-mode `lan_allowed`.
pub fn peer_rows(status: &Status, cfg: &Config, filter: &str, lan_allowed: bool, now: SystemTime) -> Vec<Row> {
    if !status.is_running() {
        return Vec::new();
    }
    let group = match status.tailnet_name.as_deref() {
        Some(tn) if !tn.is_empty() => format!("Tailscale ({tn})"),
        _ => "Tailscale".to_string(),
    };
    status
        .computers(true, filter)
        .into_iter()
        .filter_map(|p| {
            let pref = p.preferred_address(status.magic_dns_enabled)?;
            let pin_key = crate::net::parse_addr(pref).to_ascii_lowercase();
            let pin = cfg.pin_entry(&pin_key, None).map(|(_, entry)| entry);
            let address = match p.ipv4() {
                Some(ip) if !ip.eq_ignore_ascii_case(pref) => format!("{pref} ({ip})"),
                _ => pref.to_string(),
            };
            let status_text = if !lan_allowed {
                "LAN turned off by policy".to_string()
            } else {
                let mut parts = vec![crate::connections::system_name(p.os.id()).unwrap_or(p.os.display_name()).to_string()];
                if p.online {
                    let path = p.connection_kind().short_label();
                    if path.is_empty() {
                        parts.push("Online".to_string());
                    } else {
                        parts.push(format!("Online · {path}"));
                    }
                } else {
                    parts.push("Offline".to_string());
                }
                match pin {
                    Some(entry) if !entry.name.trim().is_empty() => parts.push(format!("Paired with {}", entry.name.trim())),
                    Some(_) => parts.push("Paired".to_string()),
                    None => parts.push("Not paired".to_string()),
                }
                parts.join(" · ")
            };
            let last_used = if p.online {
                "Online".to_string()
            } else if let Some(ts) = p.last_seen.as_deref() {
                // Trim fractional seconds if present so `relative_time` parses cleanly.
                let normalized = normalize_rfc3339(ts);
                crate::connections::relative_time(&normalized, now)
            } else {
                "Offline".to_string()
            };
            Some(Row {
                id: format!("{TS_ROW_PREFIX}{}", p.id),
                name: p.display_name().to_string(),
                address,
                group: group.clone(),
                status: status_text,
                paired: pin.is_some(),
                last_used,
                active: false,
                favorite: false,
                supported: lan_allowed,
                online: Some(p.online),
                wakes: false,
                system: crate::connections::system_name(p.os.id()),
                twin: None,
            })
        })
        .collect()
}

/// The saved connection for a Tailscale peer at `address` (its MagicDNS name or IP): an existing
/// one with the same pin key, else a new one in the "Tailscale" group (named after the peer, made
/// unique). Returns its id. Connecting to a discovered peer goes through a saved connection so it
/// gets the usual pin, history and quick-connect entry; nothing is trusted until paired.
pub fn find_or_save_peer(c: &mut Config, name: &str, address: &str) -> Result<String, String> {
    let key = crate::net::parse_addr(address.trim()).to_ascii_lowercase();
    if let Some(s) = c
        .connections
        .iter()
        .find(|s| !s.address.trim().is_empty() && crate::net::parse_addr(s.address.trim()).eq_ignore_ascii_case(&key))
    {
        return Ok(s.id.clone());
    }
    let base = if name.trim().is_empty() { address.trim() } else { name.trim() };
    let mut unique = base.to_string();
    let mut n = 2usize;
    while c.connections.iter().any(|s| s.name.eq_ignore_ascii_case(&unique)) {
        unique = if n == 2 { format!("{base} (Tailscale)") } else { format!("{base} (Tailscale {n})") };
        n += 1;
    }
    let draft = crate::connections::Draft {
        name: unique,
        address: address.trim().to_string(),
        group: "Tailscale".into(),
        ..crate::connections::Draft::new_default()
    };
    crate::connections::add(c, &draft).map_err(|(_, e)| e)
}

/// Normalize `"2026-12-05T14:00:00.123456Z"` to `"2026-12-05T14:00:00Z"`.
fn normalize_rfc3339(ts: &str) -> String {
    let t = ts.trim();
    if let Some((prefix, rest)) = t.split_once('.') {
        if rest.ends_with('Z') {
            return format!("{prefix}Z");
        }
    }
    t.to_string()
}

/// Format a human-readable status report for `--tailscale` / `--tailscale-status`.
pub fn format_status_report(
    probe: &Probe,
    is_paired: impl Fn(&str) -> bool,
) -> String {
    match probe {
        Probe::NotInstalled => {
            "Tailscale: not installed (using LAN / manual addresses).\nInstall Tailscale from https://tailscale.com/download for automatic peer discovery and encrypted cross-network connections.\n".into()
        }
        Probe::NotRunning { state, detail } => {
            let extra = detail.as_deref().filter(|d| *d != state.label()).map(|d| format!(" ({d})")).unwrap_or_default();
            format!("Tailscale: {}{extra} — using LAN / manual addresses.\n", state.label())
        }
        Probe::Running(st) => {
            let mut lines = Vec::new();
            if let Some(me) = st.self_node.as_ref() {
                let addr = st.self_preferred_address().unwrap_or_else(|| me.display_name());
                let ip_note = me.ipv4().filter(|ip| !ip.eq_ignore_ascii_case(addr)).map(|ip| format!(" ({ip})")).unwrap_or_default();
                let tn_note = st.tailnet_name.as_deref().map(|t| format!(" · tailnet {t}")).unwrap_or_default();
                lines.push(format!("Tailscale: connected as {addr}{ip_note}{tn_note}"));
            }
            let (peers, heading) = (st.computers(true, ""), "Computers");
            if peers.is_empty() {
                lines.push(format!("{heading}: none found on this tailnet."));
            } else {
                let online_count = peers.iter().filter(|p| p.online).count();
                lines.push(format!("{heading} ({online_count} online / {} total):", peers.len()));
                for p in peers {
                    let state = if p.online { "online" } else { "offline" };
                    let path = if p.online { p.connection_kind().short_label() } else { String::new() };
                    let addr = p.preferred_address(st.magic_dns_enabled).unwrap_or("?");
                    let ip_note = p.ipv4().filter(|ip| !ip.eq_ignore_ascii_case(addr)).map(|ip| format!(" ({ip})")).unwrap_or_default();
                    let paired = if is_paired(&crate::net::parse_addr(addr).to_ascii_lowercase()) { ", paired" } else { "" };
                    let mut meta = vec![p.os.display_name().to_string(), state.to_string()];
                    if !path.is_empty() {
                        meta.push(path);
                    }
                    lines.push(format!("  {}  —  {addr}{ip_note}  [{}{paired}]", p.display_name(), meta.join(", ")));
                }
            }
            lines.join("\n") + "\n"
        }
    }
}

/// One-line summary of this PC's addresses, showing Tailscale MagicDNS & IP first and LAN IP
/// as secondary fallback (used in Setup dialog and `glide-host.exe` startup logs).
pub fn format_this_pc_summary(probe: &Probe, lan_ip: Option<Ipv4Addr>, computer_name: &str, port: Option<u16>) -> String {
    let with_port = |a: &str| match port {
        Some(p) => format_host_port(a, p),
        None => a.to_string(),
    };
    let lan = lan_ip.filter(|ip| !is_tailscale_ipv4(&ip.to_string()));
    if let Some(st) = probe.status() {
        if let Some(pref) = st.self_preferred_address() {
            let mut ts = with_port(pref);
            if let Some(v4) = st.self_node.as_ref().and_then(Node::ipv4) {
                if !v4.eq_ignore_ascii_case(pref) {
                    ts.push_str(&format!(" ({v4})"));
                }
            }
            return match lan {
                Some(ip) => format!("Tailscale: {ts} · LAN: {}", with_port(&ip.to_string())),
                None => format!("Tailscale: {ts}"),
            };
        }
    }
    match lan_ip {
        Some(ip) => {
            let suffix = if computer_name.is_empty() { String::new() } else { format!(" ({computer_name})") };
            format!("{}{suffix}", with_port(&ip.to_string()))
        }
        None => "not connected to a network".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PinnedHost;
    use std::time::UNIX_EPOCH;

    const SAMPLE_STATUS: &str = r#"{
        "Version": "1.78.1",
        "BackendState": "Running",
        "MagicDNSSuffix": "tail9876.ts.net",
        "CurrentTailnet": {
            "Name": "example.com",
            "MagicDNSSuffix": "tail9876.ts.net",
            "MagicDNSEnabled": true
        },
        "Self": {
            "ID": "nSelf",
            "HostName": "gaming-pc",
            "DNSName": "gaming-pc.tail9876.ts.net.",
            "OS": "windows",
            "TailscaleIPs": ["100.64.0.20", "fd7a:115c:a1e0::20"],
            "Online": true,
            "Active": true,
            "Relay": "nyc"
        },
        "Peer": {
            "nodekey:mac1": {
                "ID": "nMac1",
                "HostName": "studio-mac",
                "DNSName": "studio-mac.tail9876.ts.net.",
                "OS": "macOS",
                "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::10"],
                "Online": true,
                "Active": true,
                "CurAddr": "192.168.1.50:41641",
                "Relay": "nyc",
                "LastSeen": "2026-12-05T14:00:00Z"
            },
            "nodekey:mac2": {
                "ID": "nMac2",
                "HostName": "air-mac",
                "DNSName": "air-mac.tail9876.ts.net.",
                "OS": "macOS",
                "TailscaleIPs": ["100.64.0.11"],
                "Online": true,
                "Active": false,
                "CurAddr": "",
                "Relay": "sfo"
            },
            "nodekey:mac3": {
                "ID": "nMac3",
                "HostName": "old-mac",
                "DNSName": "old-mac.tail9876.ts.net.",
                "OS": "macOS",
                "TailscaleIPs": ["100.64.0.12"],
                "Online": false,
                "LastSeen": "2026-12-05T12:00:00.500Z"
            },
            "nodekey:shared": {
                "ID": "nShared",
                "HostName": "old-mac",
                "DNSName": "nas.other7777.ts.net.",
                "OS": "linux",
                "TailscaleIPs": ["100.64.0.50"],
                "Online": true,
                "Active": true,
                "CurAddr": "203.0.113.5:41641"
            },
            "nodekey:linux1": {
                "ID": "nLin1",
                "HostName": "server",
                "DNSName": "server.tail9876.ts.net.",
                "OS": "linux",
                "TailscaleIPs": ["100.64.0.99"],
                "Online": true,
                "CurAddr": "10.0.0.5:41641"
            }
        }
    }"#;

    #[test]
    fn parses_status_self_and_peers() {
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        assert!(st.is_running());
        assert!(st.magic_dns_enabled);
        assert_eq!(st.tailnet_name.as_deref(), Some("example.com"));
        assert_eq!(st.self_preferred_address(), Some("gaming-pc.tail9876.ts.net"));
        let me = st.self_node.as_ref().unwrap();
        assert_eq!(me.os, Os::Windows);
        assert_eq!(me.ipv4(), Some("100.64.0.20"));
        assert_eq!(me.ipv6(), Some("fd7a:115c:a1e0::20"));
        assert_eq!(me.short_dns_name(), Some("gaming-pc"));
        let disp = st.self_display_addresses();
        assert_eq!(disp, vec![("gaming-pc.tail9876.ts.net".into(), "Tailscale MagicDNS"), ("100.64.0.20".into(), "Tailscale")]);
        assert_eq!(st.peers.len(), 5);
    }

    #[test]
    fn only_tailnet_assigned_names_match() {
        // Review H1: the shared-in node claims HostName "old-mac" and sits behind a NAT address;
        // neither, nor mDNS names, nor its foreign label match. Mirrors the Swift selftest.
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        let id = |h: &str| st.find_peer(h).map(|p| p.id.as_str());
        assert_eq!(id("old-mac"), Some("nMac3"), "HostName can't impersonate a tailnet label");
        assert_eq!(id("studio-mac.local"), None, ".local never matches");
        assert_eq!(id("nas"), None, "bare label of another tailnet's node doesn't match");
        assert_eq!(id("nas.other7777.ts.net"), Some("nShared"), "full MagicDNS name of a shared-in node matches");
        assert_eq!(id("203.0.113.5"), None, "CurAddr never matches");
        assert_eq!(id("192.168.1.50"), None, "CurAddr never matches");
        assert_eq!(id("STUDIO-MAC.tail9876.ts.net."), Some("nMac1"));
        assert_eq!(id("100.64.0.10"), Some("nMac1"));
        assert_eq!(st.find_peer("100.64.0.50").unwrap().display_name(), "nas", "lists show the DNS label, not HostName");
    }

    #[test]
    fn ranks_and_filters_peers() {
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        let macs = st.ranked_peers(Some(&Os::MacOS), true, "");
        let names: Vec<_> = macs.iter().map(|p| p.display_name()).collect();
        // studio-mac (online+direct) -> air-mac (online+relay) -> old-mac (offline)
        assert_eq!(names, ["studio-mac", "air-mac", "old-mac"]);
        assert!(macs[0].connection_kind().is_direct());
        assert_eq!(macs[0].connection_kind().short_label(), "direct");
        assert!(macs[1].connection_kind().is_relayed());
        assert_eq!(macs[1].connection_kind().short_label(), "relay (sfo)");
        // Online-only filter drops old-mac
        assert_eq!(st.ranked_peers(Some(&Os::MacOS), false, "").len(), 2);
        // Search filter matches hostname, IP, DNS, and "tailscale"
        assert_eq!(st.ranked_peers(Some(&Os::MacOS), true, "100.64.0.11").len(), 1);
        assert_eq!(st.ranked_peers(Some(&Os::MacOS), true, "tailscale").len(), 3);
        assert!(st.ranked_peers(Some(&Os::MacOS), true, "nonexistent").is_empty());
    }

    #[test]
    fn handles_logged_out_and_malformed_json_gracefully() {
        let logged_out = r#"{"BackendState":"NeedsLogin","Self":null,"Peer":null}"#;
        let st = parse_status_json(logged_out).unwrap();
        assert!(!st.is_running());
        assert_eq!(st.backend_state, BackendState::NeedsLogin);
        assert!(st.self_display_addresses().is_empty());
        assert!(st.ranked_peers(None, true, "").is_empty());
        assert!(parse_status_json("not json").is_none());
        // Control/bidi sanitization on peer names
        let dirty = r#"{"BackendState":"Running","Self":{"ID":"1","HostName":"pc\u0007\u202E\u200Bevil","DNSName":"pc.ts.net.","OS":"windows","TailscaleIPs":["100.64.0.1"],"Online":true}}"#;
        let st = parse_status_json(dirty).unwrap();
        assert_eq!(st.self_node.unwrap().host_name, "pcevil");
    }

    #[test]
    fn classifies_tailscale_ips_and_addresses() {
        assert!(is_tailscale_ipv4("100.64.0.1"));
        assert!(is_tailscale_ipv4("100.127.255.254"));
        assert!(!is_tailscale_ipv4("100.63.255.255"));
        assert!(!is_tailscale_ipv4("100.128.0.1"));
        assert!(!is_tailscale_ipv4("192.168.1.20"));
        assert!(is_tailscale_ipv6("fd7a:115c:a1e0::1"));
        assert!(!is_tailscale_ipv6("fe80::1"));
        assert!(is_tailscale_address("studio.tail9876.ts.net."));
        assert!(is_tailscale_address("100.100.100.100"));
        assert!(!is_tailscale_address("studio.local"));
        assert!(!is_tailscale_address(".ts.net"));
        assert!(is_tailscale_peer_ip("::ffff:100.64.0.10".parse().unwrap()));
        assert!(is_tailscale_peer_ip("::ffff:6440:1".parse().unwrap()), "hex IPv4-mapped form (as Swift)");
        assert!(!is_tailscale_ipv4("100.064.0.1") && !is_tailscale_ipv4("+100.64.0.1") && !is_tailscale_ipv4("100.64.1"), "strict dotted quad (as Swift)");
        assert!(!is_tailscale_peer_ip("192.168.1.50".parse().unwrap()));
    }

    #[test]
    fn tailscale_first_resolution_only_for_tailnet_names() {
        // At most the peer's Tailscale IPv4 ahead of the target, which stays last. Mirrors Swift.
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        let dial = |h: &str| resolve_dial(h, Some(7420), Some(&st), true).candidates;
        let r = resolve_dial("studio-mac", Some(7420), Some(&st), true);
        assert!(r.uses_tailscale_first);
        assert_eq!(r.canonical_target, "studio-mac:7420");
        assert_eq!(r.candidates, ["100.64.0.10:7420", "studio-mac:7420"]);
        assert_eq!(dial("studio-mac.tail9876.ts.net:7500"), ["100.64.0.10:7500", "studio-mac.tail9876.ts.net:7500"]);
        assert_eq!(dial("studio-mac.local"), ["studio-mac.local:7420"], ".local never redirected");
        assert_eq!(dial("192.168.1.50"), ["192.168.1.50:7420"], "LAN address never redirected");
        assert_eq!(dial("203.0.113.5"), ["203.0.113.5:7420"], "NAT address never redirected");
        assert_eq!(dial("nas"), ["nas:7420"], "other tailnet's label never redirected");
        assert_eq!(dial("old-mac"), ["old-mac:7420"], "offline peer: target only");
        assert_eq!(dial("100.64.0.10"), ["100.64.0.10:7420"], "Tailscale IP unchanged");
        assert_eq!(resolve_dial("studio-mac", Some(7420), Some(&st), false).candidates, ["studio-mac:7420"]);
        assert_eq!(resolve_dial("studio-mac", Some(7420), None, true).candidates, ["studio-mac:7420"]);
        // Not known yet: left open for `net::tcp_connect`, but a typed one stays.
        let open = |h: &str| resolve_dial(h, None, Some(&st), true).candidates;
        assert_eq!(open("studio-mac"), ["100.64.0.10", "studio-mac"]);
        assert_eq!(open("studio-mac:7500"), ["100.64.0.10:7500", "studio-mac:7500"]);
        assert_eq!(open("192.168.1.50"), ["192.168.1.50"]);
        assert!(open("[fd7a:115c:a1e0::10]").iter().all(|a| !crate::net::has_port(a)));
    }

    /// Parity with the Mac selftest (`tailscaleResolutionCoverageTests`): an IPv6 Tailscale target
    /// still dials the peer's IPv4 first and keeps the bracketed target last; an IPv6-only peer, a
    /// tailnet that isn't running, or one with no self node dial only the target.
    #[test]
    fn resolution_edges_match_the_mac() {
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        let dial = |s: &Status, h: &str| resolve_dial(h, Some(7420), Some(s), true).candidates;
        assert_eq!(dial(&st, "[fd7a:115c:a1e0::10]:7420"), ["100.64.0.10:7420", "[fd7a:115c:a1e0::10]:7420"]);
        assert_eq!(dial(&st, "fd7a:115c:a1e0::10"), ["100.64.0.10:7420", "[fd7a:115c:a1e0::10]:7420"], "unbracketed, default port");
        assert_eq!(dial(&st, "STUDIO-MAC"), ["100.64.0.10:7420", "STUDIO-MAC:7420"], "names are case-insensitive; the target keeps its spelling");

        let mut v6only = st.clone();
        v6only.peers.iter_mut().find(|p| p.id == "nMac1").unwrap().tailscale_ips = vec!["fd7a:115c:a1e0::10".into()];
        let r = resolve_dial("studio-mac", Some(7420), Some(&v6only), true);
        assert_eq!((r.candidates, r.uses_tailscale_first), (vec!["studio-mac:7420".to_string()], false), "no IPv4 to put first");

        for state in [BackendState::Stopped, BackendState::NeedsLogin, BackendState::Starting] {
            let mut s = st.clone();
            s.backend_state = state.clone();
            assert_eq!(dial(&s, "studio-mac"), ["studio-mac:7420"], "{state:?}");
        }
        let mut no_self = st.clone();
        no_self.self_node = None;
        assert_eq!(dial(&no_self, "studio-mac"), ["studio-mac:7420"], "no self node: not running");
    }

    /// `--tailscale-only` bind address: IPv6 when the PC has no Tailscale IPv4, and fails closed
    /// with a reason for every state that leaves nothing to bind.
    #[test]
    fn tailscale_only_bind_edges() {
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        let mut v6 = st.clone();
        v6.self_node.as_mut().unwrap().tailscale_ips = vec!["fd7a:115c:a1e0::20".into()];
        assert_eq!(host_bind_addrs(&Probe::Running(Box::new(v6)), 7421).unwrap(), ["[fd7a:115c:a1e0::20]:7421"]);
        let mut none = st.clone();
        none.self_node.as_mut().unwrap().tailscale_ips.clear();
        assert!(host_bind_addrs(&Probe::Running(Box::new(none)), 7421).unwrap_err().contains("no local IP"));
        let mut no_self = st.clone();
        no_self.self_node = None;
        assert!(host_bind_addrs(&Probe::Running(Box::new(no_self)), 7421).unwrap_err().contains("no local node"));
        let stopped = host_bind_addrs(&Probe::NotRunning { state: BackendState::Stopped, detail: None }, 7421).unwrap_err();
        assert!(stopped.ends_with("Tailscale is Stopped"), "{stopped}");
        assert!(host_bind_addrs(&Probe::NotInstalled, 7421).unwrap_err().contains("not installed"));
    }

    #[test]
    fn interprets_cli_output_like_swift() {
        assert!(matches!(interpret(0, "garbage", ""), Probe::NotRunning { state: BackendState::NoState, .. }));
        let long = format!("Logged out.{}", "x".repeat(500));
        match interpret(1, "", &long) {
            Probe::NotRunning { state: BackendState::NeedsLogin, detail: Some(d) } => assert_eq!(d.chars().count(), MAX_DETAIL),
            other => panic!("{other:?}"),
        }
        assert!(matches!(interpret(1, "", ""), Probe::NotRunning { state: BackendState::Stopped, detail: Some(d) } if d == "exit 1"));
        assert!(interpret(0, SAMPLE_STATUS, "").is_running());
    }

    #[test]
    fn cli_path_discovery_windows_and_unix() {
        // Review M4: system locations only unless user paths are allowed.
        let win_env = |k: &str| match k {
            "ProgramFiles" => Some(r"C:\Program Files".into()),
            "LOCALAPPDATA" => Some(r"C:\Users\me\AppData\Local".into()),
            "PATH" => Some(r"C:\Windows\System32;C:\Tools".into()),
            "GLIDE_TAILSCALE_CLI" => Some(r"D:\bin\tailscale.exe".into()),
            _ => None,
        };
        assert_eq!(candidate_cli_paths(win_env, true, false), [PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe")]);
        let user = candidate_cli_paths(win_env, true, true);
        assert_eq!(user[0], PathBuf::from(r"D:\bin\tailscale.exe"));
        assert!(user.contains(&PathBuf::from(r"C:\Users\me\AppData\Local\Tailscale\tailscale.exe")));
        assert!(user.contains(&PathBuf::from(r"C:\Tools\tailscale.exe")));
        assert_eq!(find_cli_with(win_env, true, false, |p| p == Path::new(r"C:\Tools\tailscale.exe")), None);
        assert_eq!(
            find_cli_with(win_env, true, false, |p| p == Path::new(r"C:\Program Files\Tailscale\tailscale.exe")),
            Some(PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"))
        );

        let mac_env = |k: &str| (k == "PATH").then(|| "/usr/bin:/custom/bin".into());
        assert_eq!(
            candidate_cli_paths(mac_env, false, false),
            ["/Applications/Tailscale.app/Contents/MacOS/Tailscale", "/usr/bin/tailscale", "/usr/local/bin/tailscale"].map(PathBuf::from)
        );
        // A released Glide finds what a Linux distribution's package installs, with no help from PATH.
        assert_eq!(find_cli_with(|_| None, false, false, |p| p == Path::new("/usr/bin/tailscale")), Some("/usr/bin/tailscale".into()));
        let mac_user = candidate_cli_paths(mac_env, false, true);
        assert!(mac_user.contains(&PathBuf::from("/opt/homebrew/bin/tailscale")));
        assert!(mac_user.contains(&PathBuf::from("/custom/bin/tailscale")));
    }

    #[test]
    fn magic_dns_disabled_prefers_ipv4_and_logged_out_bind_fails_closed() {
        let json = SAMPLE_STATUS.replace("\"MagicDNSEnabled\": true", "\"MagicDNSEnabled\": false");
        let st = parse_status_json(&json).unwrap();
        assert!(!st.magic_dns_enabled);
        assert_eq!(st.self_preferred_address(), Some("100.64.0.20"));

        let logged_out = Probe::NotRunning { state: BackendState::NeedsLogin, detail: Some("logged out".into()) };
        let err = host_bind_addrs(&logged_out, 7421).unwrap_err();
        assert!(err.contains("logged out"));
        let report = format_status_report(&logged_out, |_| false);
        assert!(report.contains("Logged out (needs login)"));
        let absent = format_status_report(&Probe::NotInstalled, |_| false);
        assert!(absent.contains("not installed"));
    }

    #[test]
    fn bind_addrs_and_peer_rows_respect_policy() {
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        let bind = host_bind_addrs(&Probe::Running(Box::new(st.clone())), 7421).unwrap();
        assert_eq!(bind, vec!["100.64.0.20:7421"], "IPv4, else IPv6 (as the Mac host)");
        assert!(host_bind_addrs(&Probe::NotInstalled, 7421).is_err());

        let mut cfg = Config::default();
        cfg.pinned_hosts.insert(
            "studio-mac.tail9876.ts.net:7420".into(),
            PinnedHost { key: "ab".repeat(32), name: "Studio Mac".into(), paired: "2026-12-01T00:00:00Z".into(), ..Default::default() },
        );
        let now = UNIX_EPOCH + Duration::from_secs(crate::connections::parse_rfc3339("2026-12-05T14:00:00Z").unwrap() as u64);
        let rows = peer_rows(&st, &cfg, "", true, now);
        let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["ts:nShared", "ts:nLin1", "ts:nMac1", "ts:nMac2", "ts:nMac3"], "every system");
        assert!(rows[2].paired && rows[2].supported);
        assert_eq!(rows[2].address, "studio-mac.tail9876.ts.net (100.64.0.10)");
        assert_eq!(rows[2].status, "Mac · Online · direct · Paired with Studio Mac");
        assert_eq!(peer_rows(&st, &cfg, "Example.com studio 100.64.0.10", true, now), rows[2..3]);
        assert!(peer_rows(&st, &cfg, "studio 100.64.0.11", true, now).is_empty());
        assert_eq!(rows[1].status, "Linux · Online · direct · Not paired");
        assert_eq!(rows[3].status, "Mac · Online · relay (sfo) · Not paired");
        assert_eq!(rows[4].last_used, "2 hours ago");
        let mut other = st.clone();
        other.peers[0].os = Os::Windows;
        other.peers[1].os = Os::Ios;
        let of = |id: &str| peer_rows(&other, &cfg, "", true, now).into_iter().find(|r| r.id == format!("ts:{id}"));
        assert!(of(&other.peers[0].id).unwrap().status.starts_with("Windows · "));
        assert!(of(&other.peers[1].id).is_none(), "nothing to control on a phone");

        // Managed mode with LAN disabled marks Tailscale peers unsupported!
        let blocked = peer_rows(&st, &cfg, "", false, now);
        assert!(blocked.iter().all(|r| !r.supported && r.status.contains("policy")));
    }

    #[test]
    fn picker_combines_only_matching_endpoints_and_preserves_saved_actions() {
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        let mut cfg = Config::default();
        let id = find_or_save_peer(&mut cfg, "Work", "STUDIO-MAC.tail9876.ts.net:7420").unwrap();
        cfg.connections[0].favorite = true;
        cfg.connections[0].group = Some("Office".into());
        let other = find_or_save_peer(&mut cfg, "Other port", "studio-mac.tail9876.ts.net:9000").unwrap();
        let rows = picker_rows(&cfg, Some(&st), "", false, UNIX_EPOCH);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0].id, id);
        assert!(rows[0].favorite && !rows[0].paired);
        assert_eq!(rows[0].name, "Work");
        assert_eq!(rows[0].status, "Online on Tailscale · Not paired yet");
        assert_eq!(rows[1].id, other);
        assert_eq!(rows[1].status, "Not paired yet");
        assert_eq!(picker_rows(&cfg, Some(&st), "100.64.0.10", false, UNIX_EPOCH), rows[..1]);
        assert_eq!(picker_rows(&cfg, Some(&st), "100.64.0.10  WORK", true, UNIX_EPOCH), rows[..1]);
        assert_eq!(picker_rows(&cfg, Some(&st), "office example.com", false, UNIX_EPOCH), rows[..1]);
        assert!(picker_rows(&cfg, Some(&st), "Work 100.64.0.11", false, UNIX_EPOCH).is_empty());
        assert!(picker_rows(&cfg, Some(&st), "Other 100.64.0.10", false, UNIX_EPOCH).is_empty());
        assert_eq!(picker_rows(&cfg, Some(&st), "Work", true, UNIX_EPOCH), rows[..1]);
        assert_eq!(picker_rows(&cfg, Some(&st), "", true, UNIX_EPOCH), rows[..1]);
        assert_eq!(picker_rows(&cfg, None, "", false, UNIX_EPOCH), crate::connections::saved_rows(&cfg, "", false, UNIX_EPOCH));
    }

    #[test]
    fn formats_pc_summary_and_status_report() {
        let st = parse_status_json(SAMPLE_STATUS).unwrap();
        let summary = format_this_pc_summary(&Probe::Running(Box::new(st.clone())), Some(Ipv4Addr::new(192, 168, 1, 20)), "GAMING-PC", Some(7421));
        assert_eq!(summary, "Tailscale: gaming-pc.tail9876.ts.net:7421 (100.64.0.20) · LAN: 192.168.1.20:7421");
        let fallback = format_this_pc_summary(&Probe::NotInstalled, Some(Ipv4Addr::new(192, 168, 1, 20)), "GAMING-PC", None);
        assert_eq!(fallback, "192.168.1.20 (GAMING-PC)");

        let report = format_status_report(&Probe::Running(Box::new(st)), |k| k == "studio-mac.tail9876.ts.net:7420");
        assert!(report.contains("gaming-pc.tail9876.ts.net (100.64.0.20)"));
        assert!(report.contains("studio-mac") && report.contains("server"));
        assert!(report.contains("direct, paired"));
        assert!(report.contains("relay (sfo)"));
        assert!(format_status_report(&Probe::NotInstalled, |_| false).contains("not installed"));
    }

    #[test]
    fn find_or_save_peer_reuses_matching_connection_and_names_new_ones_uniquely() {
        let mut c = Config::default();
        let id = find_or_save_peer(&mut c, "studio-mac", "studio-mac.tail9876.ts.net").unwrap();
        assert_eq!(c.connections.len(), 1);
        let s = &c.connections[0];
        assert_eq!((s.name.as_str(), s.address.as_str(), s.group.as_deref()), ("studio-mac", "studio-mac.tail9876.ts.net", Some("Tailscale")));
        // Same pin key (default port implied or explicit, any case): the existing one is reused.
        assert_eq!(find_or_save_peer(&mut c, "x", "Studio-Mac.tail9876.ts.net:7420").unwrap(), id);
        assert_eq!(c.connections.len(), 1);
        // A different peer with a clashing name gets a unique one.
        let id2 = find_or_save_peer(&mut c, "studio-mac", "100.64.0.11").unwrap();
        assert_ne!(id2, id);
        assert_eq!(c.connections[1].name, "studio-mac (Tailscale)");
        let id3 = find_or_save_peer(&mut c, "studio-mac", "100.64.0.12").unwrap();
        assert_eq!(c.connections.iter().find(|s| s.id == id3).unwrap().name, "studio-mac (Tailscale 3)");
    }
}

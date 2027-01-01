//! Persistent viewer settings: `%APPDATA%\Glide\config.json` (override the directory with
//! `GLIDE_CONFIG_DIR`). Platform independent so load/save/migration and the "what does a
//! no-argument launch do" logic are unit-tested on macOS.
//!
//! Security v2 (docs/PROTOCOL.md §1–2): `pinned_hosts` holds the host public key pinned for each
//! target after pairing. The viewer's own private key is NOT stored here: it lives
//! DPAPI-encrypted next to it (`identity.dpapi`, see `identity`). Passwords are gone: a v1
//! `password.dpapi` file is left alone (so the v1 viewer still works after a rollback) but no
//! longer read, and a plaintext `"password"` key is dropped from the file.

use crate::bitrate::BitratePreset;
use crate::files::Limits;
use crate::peer_identity::{self, PeerIdentity};
use crate::protocol::{Mode, DEFAULT_PORT};
use crate::view_size::StreamResolution;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use serde_json::{Map, Value};

pub const CONFIG_VERSION: u32 = 1;
pub const CONFIG_FILE: &str = "config.json";
/// v1 saved password (DPAPI). No longer read; only mentioned once in the log if present.
pub const LEGACY_PASSWORD_FILE: &str = "password.dpapi";

/// A host public key pinned by pairing (docs/PROTOCOL.md §2.3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct PinnedHost {
    /// X25519 static public key, 64 hex chars.
    pub key: String,
    /// Host name from ServerHello at pairing time (display only). Cleaned when read as well:
    /// versions up to 0.9.5 saved it as the host sent it.
    #[serde(deserialize_with = "de_shown_name")]
    pub name: String,
    /// When it was paired (RFC 3339 UTC).
    pub paired: String,
    /// The meeting point where this host can be reached from anywhere, as it said itself (its link).
    /// Used for this host only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub away: Option<String>,
    /// Its names on the local network, for when its address changes (`find_again`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub network_names: Vec<String>,
    /// Where it was found the last time when the saved address wasn't its own: `IP:PORT`, tried first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found_at: Option<String>,
    /// The port it answered on, for an address saved without one (`net::HOST_PORTS`). None (paired
    /// before 1.0): 7420, the only port that was tried.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// What it runs, once it has said so (`HostType::id`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
}

fn de_shown_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(crate::util::shown_name(&String::deserialize(d)?))
}

impl PinnedHost {
    pub fn key_bytes(&self) -> Option<[u8; 32]> {
        let k = self.key.trim();
        if k.len() != 64 || !k.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        crate::util::unhex(k).try_into().ok()
    }
}

/// Remembered window state on one monitor. Position is relative to that monitor's top-left
/// (so it survives monitor re-arrangement); `mon_w`/`mon_h` record the monitor size at save time.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
#[serde(default)]
pub struct WindowState {
    /// Normal (restored) outer window rect, relative to the monitor origin, physical pixels.
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
    pub fullscreen: bool,
    pub mon_w: i32,
    pub mon_h: i32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// Port the viewer listens on so the Mac can connect to it: listen-only mode (no `host`), and
    /// "both" mode (`host` set and `accept_incoming`).
    pub listen_port: u16,
    /// The Mac's address. If set (and no CLI target is given), the viewer dials it, and also
    /// listens on `listen_port` while `accept_incoming` is on (whichever direction the network
    /// allows wins).
    pub host: Option<String>,
    /// With `host` set: also listen on `listen_port`, so the Mac can connect to this PC when the
    /// network blocks PC → Mac. Off = dial only (`--no-listen`).
    pub accept_incoming: bool,
    /// The user chose to run the viewer from this exe without installing it (setup dialog), so
    /// starting it from there doesn't offer to install again.
    pub portable_exe: Option<String>,
    /// When Windows starts the viewer at sign-in (the Run value passes `--startup`), connect right
    /// away. Off (the default): it opens disconnected — no dialing, no listening for the Mac —
    /// until Connect (Glide menu, tray, Enter or a click in the window). See `signin::launch_paused`.
    pub connect_at_signin: bool,
    /// When the viewer is opened by hand with no target (Start menu, double-click), connect to the
    /// active connection right away. Off (the default): it opens disconnected with the
    /// Connections window on top, and connects to the one picked there.
    pub connect_on_open: bool,
    /// "fast" | "sharp" | "hybrid"; None = automatic (hybrid if 4:4:4 decode works).
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "BitratePreset::is_automatic")]
    pub bitrate_preset: BitratePreset,
    /// Stream resolution (`view_size::StreamResolution`): "2560" or "1920" caps the width the Mac
    /// is asked for; absent = match the window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_resolution: Option<String>,
    /// Ctrl → Command, Win → Control, Alt → Option (menu → Input; `--no-ctrl-as-cmd`).
    pub ctrl_as_cmd: bool,
    /// Invert the wheel / touchpad scroll direction sent to the Mac (menu → Input).
    pub natural_scrolling: bool,
    /// Game controllers connected here work on the other computer (§11).
    pub controllers: bool,
    /// Stats overlay (Ctrl+Alt+Shift+H).
    pub hud: bool,
    /// Connection bar always shown (menu → Pin connection bar).
    pub bar_pinned: bool,
    /// Play the Mac's audio (`--no-audio` overrides to off).
    pub audio: bool,
    /// Offer UDP video on direct connections unless --no-udp is set.
    pub udp_video: bool,
    /// Audio muted (Ctrl+Alt+Shift+A / tray / window menu); persists across restarts.
    pub audio_muted: bool,
    /// Clipboard sync with the host (`--no-clipboard` overrides to off).
    pub clipboard: bool,
    /// Also sync clipboard items marked secret/concealed (password managers). Off by default.
    pub clipboard_sync_secrets: bool,
    /// File transfer with the host (drag & drop onto the window, Ctrl+Alt+Shift+V; §6).
    pub file_transfer: bool,
    /// Accept files the Mac sends (menu "Send Files to Viewer…", Ctrl+Alt+Shift+V).
    pub file_receive: bool,
    /// Where received files go; None = `<Downloads>\Glide`.
    pub download_dir: Option<String>,
    /// Largest transfer (bytes) accepted or sent.
    pub file_max_total_bytes: u64,
    /// Most files per transfer.
    pub file_max_files: u32,
    /// Listen mode: only these IPs / CIDRs may connect (checked before any handshake byte).
    /// Empty = trust on first use: the first host that authenticates is pinned here.
    pub allowed_peers: Vec<String>,
    /// Host keys pinned by pairing, keyed by target (`pin_target`): "host:port" when dialing,
    /// "listen:PORT" in listen mode.
    pub pinned_hosts: BTreeMap<String, PinnedHost>,
    /// Monitor (device name, e.g. `\\.\DISPLAY1`) the window was last on.
    pub last_monitor: Option<String>,
    /// Per-monitor window state, keyed by monitor device name.
    pub windows: BTreeMap<String, WindowState>,
    /// The Mac display last chosen in the display picker, per target (`pin_target`), by stable
    /// identity (PROTOCOL.md §3.5). Absent = the host's default display.
    pub last_display: BTreeMap<String, crate::displays::DisplayIdentity>,
    /// Targets (`pin_target`) that are shown with every display at once (§13). Absent = one.
    pub all_displays: BTreeMap<String, bool>,
    /// The network cards of paired computers, per target (`pin_target`), to wake them (PROTOCOL.md
    /// §12.3). They go with the pairing (`Store::try_update`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub wake: BTreeMap<String, Vec<Value>>,
    /// Saved connections (Connections window, `--connection`; see `connections`). The active
    /// one is mirrored into `host` / `accept_incoming`.
    pub connections: Vec<crate::connections::SavedConnection>,
    /// Id of the saved connection `host` came from (None = no saved connection in use).
    pub active_connection: Option<String>,
    /// Prefer Tailscale peer addresses when connecting (docs/TAILSCALE.md; default on).
    pub prefer_tailscale: bool,
    /// Windows: start the Glide app (tray icon) at sign-in even while "Allow this computer to be
    /// controlled" is off. None = not chosen yet (the first app run decides from the old Glide
    /// Viewer sign-in entry, see `app_migrate`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_at_signin: Option<bool>,
    /// The user turned "Open Glide when I sign in" off themselves (Settings),
    /// not a migration: the package's startup task is then turned off again at start, never
    /// adopted as "on" (`packaged::startup_action`), until a start finds it off; then this goes
    /// (`packaged::off_by_user_settled`). Absent while false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub open_at_signin_off_by_user: bool,
    /// Security-key forwarding (PROTOCOL.md §7, docs/SECURITY_KEYS.md): whether this PC lets a
    /// session use its security keys at all. Off by default; nothing uses it until a kind ships
    /// (`seckey::IMPLEMENTED_KINDS`). Absent in older configs, which aren't rewritten for it.
    pub security_keys: bool,
    /// USB redirection (PROTOCOL.md §8, docs/USB_REDIRECTION.md): whether this PC lets a Mac use
    /// USB devices plugged into it. Off by default; with it off the viewer doesn't advertise the
    /// feature. Attaching a device is still a separate choice, per device and session. Absent in
    /// older configs, which aren't rewritten for it.
    pub usb_redirection: bool,
    /// USB devices Glide shared with usbipd-win (Windows instance ids, `win::usb`): turning
    /// `usb_redirection` off offers to stop sharing them. Absent while empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub usb_shared: Vec<String>,
    /// The answer to "Keep WSL working?" when Glide first added its firewall rule for usbipd-win
    /// (`win::usb`): Repair keeps it, and a rule that blocks WSL while WSL runs is out of date
    /// when it is true. Absent until asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usb_keep_wsl: Option<bool>,
    /// Reverse connect was reviewed once (`reverse::review`, Glide 0.8.1): absent in a config from
    /// 0.7 or 0.8.0, which turns it off for computers that had it on by 0.7's default. A config
    /// made by this version needs no review.
    pub reverse_connect_reviewed: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        let limits = Limits::default();
        Config {
            version: CONFIG_VERSION,
            listen_port: DEFAULT_PORT,
            host: None,
            accept_incoming: false,
            portable_exe: None,
            connect_at_signin: false,
            connect_on_open: false,
            mode: None,
            bitrate_preset: BitratePreset::Automatic,
            stream_resolution: None,
            ctrl_as_cmd: true,
            natural_scrolling: false,
            controllers: true,
            hud: false,
            bar_pinned: false,
            audio: true,
            udp_video: true,
            audio_muted: false,
            clipboard: true,
            clipboard_sync_secrets: false,
            file_transfer: true,
            file_receive: true,
            download_dir: None,
            file_max_total_bytes: limits.max_total_bytes,
            file_max_files: limits.max_files,
            allowed_peers: Vec::new(),
            pinned_hosts: BTreeMap::new(),
            last_monitor: None,
            windows: BTreeMap::new(),
            last_display: BTreeMap::new(),
            all_displays: BTreeMap::new(),
            wake: BTreeMap::new(),
            connections: Vec::new(),
            active_connection: None,
            prefer_tailscale: true,
            open_at_signin: None,
            open_at_signin_off_by_user: false,
            security_keys: false,
            usb_redirection: false,
            usb_shared: Vec::new(),
            usb_keep_wsl: None,
            reverse_connect_reviewed: true,
            extra: Map::new(),
        }
    }
}

pub fn mode_from_str(s: &str) -> Option<Mode> {
    match s.trim().to_ascii_lowercase().as_str() {
        "fast" => Some(Mode::Fast),
        "sharp" => Some(Mode::Sharp),
        "hybrid" => Some(Mode::Hybrid),
        _ => None,
    }
}

impl Config {
    fn prune_identities(&mut self) -> io::Result<()> {
        peer_identity::prune(&mut self.extra, || self.pinned_hosts.values().filter_map(PinnedHost::key_bytes).collect())
    }

    pub fn mode(&self) -> Option<Mode> {
        self.mode.as_deref().and_then(mode_from_str)
    }
    pub fn set_mode(&mut self, m: Mode) {
        self.mode = Some(m.name().to_string());
    }
    pub fn stream_resolution(&self) -> StreamResolution {
        self.stream_resolution.as_deref().and_then(StreamResolution::from_name).unwrap_or_default()
    }
    /// Match window is the default, so it isn't written.
    pub fn set_stream_resolution(&mut self, r: StreamResolution) {
        self.stream_resolution = (r != StreamResolution::Window).then(|| r.name().to_string());
    }
    /// The host key pinned for `target` (`pin_target`), if any and valid.
    pub fn pinned_key(&self, target: &str) -> Option<[u8; 32]> {
        self.pinned_hosts.get(target).and_then(PinnedHost::key_bytes)
    }
    /// The port of the computer paired as `target`, if its address has none. An unpaired one is looked
    /// for on every system's port (`net::HOST_PORTS`).
    pub fn dial_port(&self, target: &str) -> u16 {
        self.pinned_hosts.get(target).and_then(|p| p.port).unwrap_or(DEFAULT_PORT)
    }
    /// The pin for `target`, else the one for `fallback` (`pin_fallback`: a viewer that used to
    /// listen keeps its pairing after the Mac's address is entered).
    pub fn pin_entry(&self, target: &str, fallback: Option<&str>) -> Option<(&str, &PinnedHost)> {
        let valid = |k: &str| self.pinned_hosts.get_key_value(k).filter(|(_, p)| p.key_bytes().is_some());
        valid(target).or_else(|| fallback.and_then(valid)).map(|(k, p)| (k.as_str(), p))
    }
    /// `pinned_key` with the `pin_fallback` target.
    pub fn pinned_key_or(&self, target: &str, fallback: Option<&str>) -> Option<[u8; 32]> {
        self.pin_entry(target, fallback).and_then(|(_, p)| p.key_bytes())
    }
    /// Nothing set up yet: no Mac address and no paired Mac (the setup dialog opens at startup).
    pub fn needs_setup(&self) -> bool {
        self.host.as_deref().is_none_or(|h| h.trim().is_empty()) && self.pinned_hosts.is_empty()
    }
}

/// Pin-store key for a connection target: "host:port" (normalized, lowercase) when dialing,
/// also in both mode (whichever direction connects, the Mac must present that key),
/// "listen:PORT" in listen mode (whoever dials in must present that key).
pub fn pin_target(t: &TargetSpec) -> String {
    match t {
        TargetSpec::Connect(h) | TargetSpec::Both { host: h, .. } => crate::net::parse_addr(h.trim()).to_ascii_lowercase(),
        TargetSpec::Listen(p) => format!("listen:{p}"),
    }
}

/// Second pin-store key tried when `pin_target` has no pin: in both mode the listen-mode pin
/// ("listen:PORT"), so a viewer paired while listening stays paired once it knows the address.
pub fn pin_fallback(t: &TargetSpec) -> Option<String> {
    match t {
        TargetSpec::Both { port, .. } => Some(format!("listen:{port}")),
        _ => None,
    }
}

/// RFC 3339 UTC timestamp ("2026-11-06T13:05:09Z") for `pinned_hosts[..].paired`.
pub fn rfc3339_utc(t: std::time::SystemTime) -> String {
    let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Devices `usb_shared` records at most (a PC has far fewer; past it, Glide logs and stops
/// recording rather than forget one that is still shared).
pub const USB_SHARED_MAX: usize = 256;

/// Result of loading a config file.
#[derive(Debug, Default)]
pub struct Loaded {
    pub config: Config,
    /// The file had a plaintext v1 `"password"` key (dropped; passwords are no longer used).
    pub legacy_password: bool,
    /// The on-disk file should be rewritten (migrated, or missing fields filled in).
    pub needs_save: bool,
    /// Non-fatal problem (e.g. unparsable file, which was moved aside).
    pub warning: Option<String>,
    /// Saved computers whose reverse connect `reverse::review` turned off just now.
    pub reverse_connect_off: Vec<String>,
    needs_backup: bool,
    read_only: bool,
}

/// Parse + migrate config JSON text. Never fails: bad input yields defaults plus a warning.
pub fn parse(text: &str) -> Loaded {
    let mut v: serde_json::Value = match serde_json::from_str(text) {
        Ok(v @ serde_json::Value::Object(_)) => v,
        Ok(_) => return Loaded { warning: Some("config is not a JSON object; using defaults".into()), needs_backup: true, needs_save: true, ..Default::default() },
        Err(e) => return Loaded { warning: Some(format!("config parse error: {e}; using defaults")), needs_backup: true, needs_save: true, ..Default::default() },
    };
    let obj = v.as_object_mut().unwrap();
    let mut out = Loaded::default();
    let version = obj.get("version").and_then(|x| x.as_u64()).unwrap_or(0);

    // --- migrations (version 0 = hand-written / pre-release files)
    if version < 1 {
        // "port" / "listen" → "listen_port"
        for legacy in ["port", "listen"] {
            if let Some(p) = obj.remove(legacy) {
                if !obj.contains_key("listen_port") {
                    if let Some(n) = p.as_u64().filter(|n| (1..=65535).contains(n)) {
                        obj.insert("listen_port".into(), n.into());
                    }
                }
            }
        }
        // "connect" → "host"
        if let Some(h) = obj.remove("connect") {
            if !obj.contains_key("host") && h.is_string() {
                obj.insert("host".into(), h);
            }
        }
        // "no_ctrl_as_cmd": true → "ctrl_as_cmd": false
        if let Some(b) = obj.remove("no_ctrl_as_cmd").and_then(|b| b.as_bool()) {
            obj.entry("ctrl_as_cmd").or_insert((!b).into());
        }
        out.needs_save = true;
    }
    // A plaintext password never stays in the file (any version); v2 doesn't use passwords.
    if obj.remove("password").is_some() {
        out.legacy_password = true;
        out.needs_save = true;
    }
    obj.remove("version");

    // Field-by-field so one bad value doesn't discard everything else.
    let d = Config::default();
    let mut c = d.clone();
    let mut bad = Vec::new();
    macro_rules! field {
        ($name:ident) => {
            if let Some(x) = obj.remove(stringify!($name)) {
                match serde_json::from_value(x) {
                    Ok(val) => c.$name = val,
                    Err(_) => bad.push(stringify!($name)),
                }
            } else {
                out.needs_save = true;
            }
        };
    }
    field!(listen_port);
    field!(host);
    let missing_accept = !obj.contains_key("accept_incoming");
    field!(accept_incoming);
    field!(portable_exe);
    field!(connect_at_signin);
    field!(connect_on_open);
    field!(mode);
    if obj.contains_key("bitrate_preset") {
        field!(bitrate_preset);
    }
    field!(ctrl_as_cmd);
    field!(natural_scrolling);
    field!(controllers);
    field!(hud);
    field!(bar_pinned);
    field!(audio);
    field!(audio_muted);
    field!(clipboard);
    field!(clipboard_sync_secrets);
    field!(file_transfer);
    field!(file_receive);
    field!(download_dir);
    field!(file_max_total_bytes);
    field!(file_max_files);
    // An empty list admits everyone, and a single plain address can roam. Preserve
    // the number of rows. Settings would drop blanks or split a multi-line entry.
    let invalid_peer = || Value::from("<invalid address>");
    match obj.get_mut("allowed_peers") {
        Some(Value::Array(peers)) => {
            let mut repaired = false;
            for peer in peers {
                if peer.as_str().is_none_or(|s| s.trim().is_empty() || s.contains(['\r', '\n'])) {
                    *peer = invalid_peer();
                    repaired = true;
                }
            }
            if repaired {
                bad.push("allowed_peers");
            }
        }
        Some(value) => {
            *value = Value::Array(vec![invalid_peer()]);
            bad.push("allowed_peers");
        }
        None => {}
    }
    field!(allowed_peers);
    // Decode each record separately. One malformed record mustn't unpair or forget
    // the other computers when the repaired file is saved.
    match obj.remove("pinned_hosts") {
        None => out.needs_save = true,
        Some(Value::Object(pins)) => {
            let count = pins.len();
            let mut bad_port = false;
            for (target, value) in pins {
                let Value::Object(mut fields) = value else { continue };
                // A bad cached port shouldn't cost the pairing its key.
                if fields.get("port").is_some_and(|p| !p.is_null() && !matches!(p.as_u64(), Some(1..=65535))) {
                    fields.remove("port");
                    bad_port = true;
                }
                let Ok(pin) = serde_json::from_value::<PinnedHost>(Value::Object(fields)) else { continue };
                if pin.key_bytes().is_some() {
                    c.pinned_hosts.insert(target, pin);
                }
            }
            if bad_port || c.pinned_hosts.len() != count {
                bad.push("pinned_hosts");
            }
        }
        Some(_) => bad.push("pinned_hosts"),
    }
    field!(last_monitor);
    field!(windows);
    field!(last_display);
    field!(all_displays);
    match obj.remove("connections") {
        None => out.needs_save = true,
        Some(Value::Array(entries)) => {
            let count = entries.len();
            c.connections = entries.into_iter().filter(Value::is_object)
                .filter_map(|v| serde_json::from_value::<crate::connections::SavedConnection>(v).ok())
                .filter(|s| !s.id.trim().is_empty())
                .collect();
            if c.connections.len() != count {
                bad.push("connections");
            }
        }
        Some(_) => bad.push("connections"),
    }
    field!(active_connection);
    field!(prefer_tailscale);
    if c.listen_port == 0 {
        c.listen_port = d.listen_port;
        bad.push("listen_port");
    }
    if c.file_max_total_bytes > Limits::MAX_CONFIGURED.max_total_bytes {
        c.file_max_total_bytes = d.file_max_total_bytes;
        bad.push("file_max_total_bytes");
    }
    if c.file_max_files > Limits::MAX_CONFIGURED.max_files {
        c.file_max_files = d.file_max_files;
        bad.push("file_max_files");
    }
    // Optional (absent = match the window), so a config without it needn't be rewritten.
    match obj.remove("stream_resolution") {
        None | Some(Value::Null) => {}
        Some(Value::String(r)) if StreamResolution::from_name(&r).is_some() => c.set_stream_resolution(StreamResolution::from_name(&r).unwrap_or_default()),
        Some(_) => bad.push("stream_resolution"),
    }
    // Optional (absent = not chosen yet, `app_migrate`).
    match obj.remove("open_at_signin") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(b)) => c.open_at_signin = Some(b),
        Some(_) => bad.push("open_at_signin"),
    }
    // Optional (absent = false).
    match obj.remove("open_at_signin_off_by_user") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(b)) => c.open_at_signin_off_by_user = b,
        Some(_) => bad.push("open_at_signin_off_by_user"),
    }
    // Optional (absent = off), so a config without it needn't be rewritten.
    match obj.remove("security_keys") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(b)) => c.security_keys = b,
        Some(_) => bad.push("security_keys"),
    }
    // Optional (absent = off), so a config without it needn't be rewritten.
    match obj.remove("usb_redirection") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(b)) => c.usb_redirection = b,
        Some(_) => bad.push("usb_redirection"),
    }
    match obj.remove("udp_video") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(b)) => c.udp_video = b,
        Some(_) => bad.push("udp_video"),
    }
    // Optional (absent = none): instance ids only, at most `USB_SHARED_MAX`.
    match obj.remove("usb_shared") {
        None | Some(Value::Null) => {}
        Some(Value::Array(a)) if a.len() <= USB_SHARED_MAX && a.iter().all(|v| v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 200)) => {
            c.usb_shared = a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
        }
        Some(_) => bad.push("usb_shared"),
    }
    // Optional (absent = none).
    match obj.remove("wake").map(serde_json::from_value) {
        None => {}
        Some(Ok(w)) => c.wake = w,
        Some(Err(_)) => bad.push("wake"),
    }
    // Optional (absent = not asked yet).
    match obj.remove("usb_keep_wsl") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(b)) => c.usb_keep_wsl = Some(b),
        Some(_) => bad.push("usb_keep_wsl"),
    }
    let reviewed = obj.remove("reverse_connect_reviewed");
    if c.mode.as_deref().is_some_and(|m| mode_from_str(m).is_none()) {
        c.mode = None;
        bad.push("mode");
    }
    if c.host.as_deref().is_some_and(|h| h.trim().is_empty()) {
        c.host = None;
    }
    if c.portable_exe.as_deref().is_some_and(|h| h.trim().is_empty()) {
        c.portable_exe = None;
    }
    if c.download_dir.as_deref().is_some_and(|h| h.trim().is_empty()) {
        c.download_dir = None;
    }
    // Renumber a later duplicate id.
    let mut seen = std::collections::HashSet::new();
    for i in 0..c.connections.len() {
        if !seen.insert(c.connections[i].id.clone()) {
            c.connections[i].id = crate::connections::next_id(&c);
            seen.insert(c.connections[i].id.clone());
            out.needs_save = true;
        }
    }
    // If only the mirror is missing, keep the active computer's choice. Don't
    // transfer it to another host when someone edited the address by hand.
    if let (true, Some(host), Some(active)) = (missing_accept, &c.host, crate::connections::active(&c)) {
        if active.is_supported() && crate::net::parse_addr(host.trim()).eq_ignore_ascii_case(&crate::net::parse_addr(active.address.trim())) {
            c.accept_incoming = active.accept_incoming;
        }
    }
    // A `host` from the Set up dialog, a hand edit or an older viewer becomes a saved connection.
    if crate::connections::sync_from_host(&mut c) {
        out.needs_save = true;
    }
    // Once, after `sync_from_host` (a `host` from 0.7 is a saved computer by now).
    if reviewed != Some(Value::Bool(true)) {
        if reviewed.as_ref().is_some_and(|v| !v.is_boolean()) {
            bad.push("reverse_connect_reviewed");
        }
        out.reverse_connect_off = crate::reverse::review(&mut c);
        c.reverse_connect_reviewed = true;
        out.needs_save = true;
    }
    c.version = version.max(u64::from(CONFIG_VERSION)).min(u64::from(u32::MAX)) as u32;
    c.extra = std::mem::take(obj);
    if !bad.is_empty() {
        out.needs_backup = true;
        out.needs_save = true;
    }
    // A malformed address stays visible for correction. Warn without rewriting the
    // same file and making a fresh backup every time it is opened.
    if !bad.contains(&"allowed_peers") && c.allowed_peers.iter().any(|s| crate::peers::parse_net(s).is_err()) {
        bad.push("allowed_peers");
    }
    if !bad.is_empty() {
        out.warning = Some(format!("ignored invalid config value(s): {}", bad.join(", ")));
    }
    if c.version > CONFIG_VERSION {
        out.warning = Some(format!("config version {version} requires a newer Glide viewer; changes will not be saved"));
        out.read_only = true;
        out.needs_save = false;
    }
    if let Err(e) = c.prune_identities() {
        out.warning = Some(format!("{e}; changes will not be saved"));
        out.read_only = true;
        out.needs_save = false;
    }
    out.config = c;
    out
}

pub fn to_json(c: &Config) -> String {
    serde_json::to_string_pretty(c).expect("config serializes") + "\n"
}

/// Retry temporary sharing or access errors before giving up on a config read or replace.
pub(crate) fn retry_access<T>(until: Option<Instant>, mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let delay = Duration::from_millis(30);
    let mut retries = 3;
    loop {
        if until.is_some_and(|end| Instant::now() >= end) {
            return Err(ErrorKind::TimedOut.into());
        }
        match operation() {
            Err(e) if e.kind() == ErrorKind::PermissionDenied || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))) => {
                if retries == 0 || until.is_some_and(|end| end.saturating_duration_since(Instant::now()) <= delay) {
                    return Err(e);
                }
                retries -= 1;
                std::thread::sleep(delay);
            }
            result => return result,
        }
    }
}

fn read_config(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match retry_access(None, || fs::read(path)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn parse_file(bytes: Option<&[u8]>) -> Loaded {
    match bytes {
        Some(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => parse(text),
            Err(e) => Loaded {
                warning: Some(format!("config is not UTF-8 ({e}); using defaults")),
                needs_backup: true,
                needs_save: true,
                ..Default::default()
            },
        },
        None => Loaded { needs_save: true, ..Default::default() },
    }
}

#[cfg(test)]
fn load(path: &Path) -> Loaded {
    parse_file(read_config(path).unwrap().as_deref())
}

/// Write and sync data to a new file in the same directory. Never replace an existing backup or
/// share a staging file with another viewer.
fn write_new(path: &Path, suffix: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = path.with_extension(format!("json.{suffix}.{time}.{}.{id}", std::process::id()));
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = match options.open(&name) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            result => result?,
        };
        let result = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = result {
            let _ = fs::remove_file(&name);
            return Err(e);
        }
        return Ok(name);
    }
}

fn save(path: &Path, c: &Config) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = write_new(path, "tmp", to_json(c).as_bytes())?;
    let result = retry_access(None, || fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub(crate) fn lock_config(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let lock = File::options().read(true).write(true).create(true).truncate(false).open(path.with_extension("lock"))?;
    lock.lock()?;
    Ok(lock)
}

// For the proof path, read the file itself. Store::open can migrate, fall back
// to defaults and wait for a writer, none of which belongs on that path.
pub(crate) fn identity_config(path: &Path) -> io::Result<Config> {
    identity_settings(read_config(path)?.as_deref())
}

pub(crate) fn identity_settings(bytes: Option<&[u8]>) -> io::Result<Config> {
    let loaded = parse_file(bytes);
    if loaded.read_only || loaded.needs_backup {
        return Err(io::Error::new(ErrorKind::InvalidData, loaded.warning.unwrap_or_else(|| "invalid config".into())));
    }
    Ok(loaded.config)
}

pub fn peer_identity(path: &Path, key: &[u8; 32]) -> io::Result<Option<PeerIdentity>> {
    peer_identity::read(&identity_config(path)?.extra, key)
}

/// True only if this session saved a new identity for a still-paired host.
#[cfg(test)]
pub fn try_learn_identity(path: &Path, key: &[u8; 32], public: &[u8; crate::mldsa::PUBLIC]) -> io::Result<bool> {
    peer_identity::try_learn(path, crate::own_key::Role::Viewer, *key, public)
}

/// `GLIDE_CONFIG_DIR`, else `%APPDATA%\Glide` (Windows) / `$XDG_CONFIG_HOME|~/.config/glide`.
pub fn config_dir_from(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(d) = env("GLIDE_CONFIG_DIR").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(d));
    }
    if cfg!(windows) {
        return env("APPDATA").filter(|s| !s.is_empty()).map(|a| PathBuf::from(a).join("Glide"));
    }
    if let Some(x) = env("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(x).join("glide"));
    }
    env("HOME").map(|h| PathBuf::from(h).join(".config").join("glide"))
}

pub fn config_dir() -> Option<PathBuf> {
    config_dir_from(|k| std::env::var(k).ok())
}

/// The live config plus where it is saved. `update` writes the file only when something changed.
#[derive(Debug, Clone, Default)]
pub struct Store {
    /// Config directory; None = not persisted (no APPDATA).
    pub dir: Option<PathBuf>,
    pub config: Config,
    read_only: bool,
    /// What the file held before the first change that couldn't be saved, until one can.
    unsaved: Option<Config>,
}

impl Store {
    /// Load from `dir` (or defaults if None), applying migrations. Returns the store and
    /// warnings/notices to print.
    pub fn open(dir: Option<PathBuf>) -> (Store, Vec<String>) {
        let mut warnings = Vec::new();
        let Some(d) = dir else { return (Store::default(), warnings) };
        let path = d.join(CONFIG_FILE);
        let mut st = Store { dir: Some(d), ..Store::default() };
        let read = || -> io::Result<_> {
            let lock = lock_config(&path)?;
            let bytes = read_config(&path)?;
            Ok((lock, bytes))
        };
        let (_lock, bytes) = match read() {
            Ok(data) => data,
            Err(e) => {
                st.read_only = true;
                warnings.push(format!("cannot read {}: {e}; settings changes will not be saved", path.display()));
                return (st, warnings);
            }
        };
        let l = parse_file(bytes.as_deref());
        if !l.reverse_connect_off.is_empty() && !l.read_only {
            warnings.push(format!(
                "reverse connect is now off for {}: a Mac that calls this PC no longer opens a window (turn it back on in Edit…)",
                l.reverse_connect_off.join(", ")
            ));
        }
        st.config = l.config;
        st.read_only = l.read_only;
        warnings.extend(l.warning);
        if l.needs_save {
            if let Some(bytes) = bytes.as_deref().filter(|_| l.needs_backup) {
                match write_new(&path, "bad", bytes) {
                    Ok(backup) => warnings.push(format!("original config backed up to {}", backup.display())),
                    Err(e) => {
                        st.read_only = true;
                        warnings.push(format!("cannot back up {}: {e}; settings changes will not be saved", path.display()));
                        return (st, warnings);
                    }
                }
            }
            match save(&path, &st.config) {
                Ok(()) if l.legacy_password => warnings.push("removed the plaintext v1 password from config.json".into()),
                Ok(()) => {}
                Err(e) => warnings.push(format!("cannot write config: {e}")),
            }
        }
        (st, warnings)
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(CONFIG_FILE))
    }

    /// After pairing: save the host key or report why the pairing could not be remembered.
    pub fn pin_host(&mut self, target: &str, key: &[u8; 32], host_name: &str) -> io::Result<()> {
        if self.dir.is_none() || self.read_only {
            return Err(io::Error::other("config is unavailable for writing"));
        }
        let before = self.unsaved.as_ref().unwrap_or(&self.config).clone();
        let pin = PinnedHost { key: crate::util::hex(key), name: host_name.to_string(), paired: rfc3339_utc(SystemTime::now()), ..Default::default() };
        // Even an identical pin is a confirmed pairing. Apply it to the current
        // file under the lock, including any identity learned since we opened it.
        self.write(&before, |c| {
            c.pinned_hosts.insert(target.to_string(), pin);
            c.settle();
            c.wake.retain(|target, _| c.pinned_hosts.contains_key(target));
            peer_identity::remove(&mut c.extra, key);
        })?;
        self.unsaved = None;
        crate::viewer_log!("pinned host key {} for {target} (config pinned_hosts)", crate::handshake::fingerprint(key));
        Ok(())
    }

    /// Keeps where the computer pinned for `target` can be found (`find_again`). Only for `key`.
    pub fn remember_place(&mut self, target: &str, key: &[u8; 32], names: Vec<String>, found_at: Option<String>) {
        if self.read_only || self.config.pinned_key(target) != Some(*key) {
            return;
        }
        self.update(|c| {
            if let Some(p) = c.pinned_hosts.get_mut(target) {
                (p.network_names, p.found_at) = (names, found_at);
            }
        });
    }

    /// Keeps what a session with the computer pinned for `target` showed about it: the port it answers
    /// on, what it runs. Only for `key`.
    pub fn remember_host(&mut self, target: &str, key: &[u8; 32], port: Option<u16>, system: Option<&str>) {
        if self.read_only || self.config.pinned_key(target) != Some(*key) {
            return;
        }
        self.update(|c| {
            if let Some(p) = c.pinned_hosts.get_mut(target) {
                p.port = port.or(p.port);
                p.system = system.map(str::to_string).or(p.system.take());
            }
        });
    }

    /// Unpair: forget the computer pinned for `target`, at every address (`pins`). Returns the removed pin. Err when the
    /// removal couldn't be saved: this process no longer trusts the key, but the file still
    /// does, so a later viewer would (callers must say so instead of reporting success).
    pub fn forget_host(&mut self, target: &str) -> io::Result<Option<PinnedHost>> {
        let mut had = None;
        self.try_update(|c| had = c.forget(target))?;
        Ok(had)
    }

    /// Apply `f`; save if the config changed. Keep in-memory settings if a write fails.
    pub fn update(&mut self, f: impl FnOnce(&mut Config)) {
        if let Err(e) = self.try_update(f) {
            crate::viewer_log!("warning: cannot save config: {e}");
        }
    }

    /// `update` that reports a failed save. The change stays in memory either way, and the next
    /// update tries to save it again.
    pub fn try_update(&mut self, f: impl FnOnce(&mut Config)) -> io::Result<()> {
        let pending = self.unsaved.is_some();
        let before = self.unsaved.take().unwrap_or_else(|| self.config.clone());
        f(&mut self.config);
        let c = &mut self.config;
        c.settle();
        c.wake.retain(|target, _| c.pinned_hosts.contains_key(target));
        if self.config == before && !pending {
            return Ok(());
        }
        let r = self.write(&before, |_| {});
        if r.is_err() {
            self.unsaved = Some(before);
        }
        r
    }

    /// `try_update` that is undone when it can't be saved: neither used nor saved later.
    pub fn update_or_undo(&mut self, f: impl FnOnce(&mut Config)) -> io::Result<()> {
        let (config, unsaved) = (self.config.clone(), self.unsaved.clone());
        let r = self.try_update(f);
        if r.is_err() {
            (self.config, self.unsaved) = (config, unsaved);
        }
        r
    }

    /// Save what differs from `before`, on top of what other processes changed.
    fn write(&mut self, before: &Config, finish: impl FnOnce(&mut Config)) -> io::Result<()> {
        let Some(path) = self.path() else { return Ok(()) };
        if self.read_only {
            return Err(io::Error::other("config is read-only for this process"));
        }
        let _lock = lock_config(&path)?;
        let bytes = read_config(&path)?;
        let disk = parse_file(bytes.as_deref());
        if disk.read_only || disk.needs_backup {
            return Err(io::Error::other("config changed on disk and could not be safely updated"));
        }
        let mut config = if bytes.is_some() && disk.config != *before {
            merge_config(before, &self.config, &disk.config)?
        } else {
            self.config.clone()
        };
        finish(&mut config);
        config.prune_identities()?;
        save(&path, &config)?;
        self.config = config;
        Ok(())
    }
}

/// Apply only changed fields to the current file. Lists and keyed maps aren't one field: only what changed in them.
fn merge_config(before: &Config, after: &Config, disk: &Config) -> io::Result<Config> {
    fn object(config: &Config) -> Map<String, Value> {
        serde_json::to_value(config).expect("config serializes").as_object_mut().map(std::mem::take).expect("config object")
    }
    fn merge(before: &Map<String, Value>, after: &Map<String, Value>, disk: &mut Map<String, Value>) {
        for key in before.keys().filter(|key| !after.contains_key(*key)) {
            disk.remove(key);
        }
        for (key, value) in after {
            if before.get(key) != Some(value) {
                disk.insert(key.clone(), value.clone());
            }
        }
    }
    let was = (before, after, disk);
    let kept = after.paired_keys();
    let forgotten: Vec<_> = before.paired_keys().into_iter().filter(|k| !kept.contains(k)).collect();
    let mut before = object(before);
    let mut after = object(after);
    let mut disk = object(disk);
    // These have their own rules (below); until then they are as in the file.
    for key in ["connections", "pinned_hosts", "allowed_peers", "usb_shared", peer_identity::FIELD] {
        before.remove(key);
        after.remove(key);
    }
    for key in ["windows", "last_display", "all_displays"] {
        let prior = before.remove(key).expect("config map");
        let updated = after.remove(key).expect("config map");
        let current = disk.get_mut(key).and_then(Value::as_object_mut).expect("config map");
        merge(prior.as_object().expect("config map"), updated.as_object().expect("config map"), current);
    }
    // The same for one that is only there if it holds something.
    let map = |o: &mut Map<String, Value>| o.remove("wake").and_then(|mut v| v.as_object_mut().map(std::mem::take)).unwrap_or_default();
    let (prior, updated, mut current) = (map(&mut before), map(&mut after), map(&mut disk));
    merge(&prior, &updated, &mut current);
    if !current.is_empty() {
        disk.insert("wake".into(), Value::Object(current));
    }
    merge(&before, &after, &mut disk);
    let mut merged: Config = serde_json::from_value(Value::Object(disk))?;
    let (before, after, disk) = was;
    crate::connections::merge(before, after, disk, &mut merged);
    merged.merge_pins(before, after);
    merged.allowed_peers = crate::peers::merge_allowed(&before.allowed_peers, &after.allowed_peers, &disk.allowed_peers);
    // Each device is shared or not by itself.
    let has = |list: &[String], id: &String| list.iter().any(|i| i.eq_ignore_ascii_case(id));
    merged.usb_shared.retain(|id| has(&after.usb_shared, id) || !has(&before.usb_shared, id));
    let shared = after.usb_shared.iter().filter(|id| !has(&before.usb_shared, id) && !has(&disk.usb_shared, id));
    merged.usb_shared.extend(shared.cloned());
    merged.usb_shared.truncate(USB_SHARED_MAX);
    // A computer forgotten here is forgotten at the addresses, too, that another process has added meanwhile.
    for key in forgotten {
        merged.forget_key(&key);
    }
    Ok(merged)
}

// ------------------------------------------------------------------ connection target

/// Where the viewer connects, after merging CLI and config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetSpec {
    /// Listen only: the Mac must connect to this PC (no address known).
    Listen(u16),
    /// Dial only (`--no-listen`, or config `accept_incoming: false`).
    Connect(String),
    /// Dial `host` and listen on `port`, one connection at a time: works whichever direction
    /// the network allows.
    Both { host: String, port: u16 },
}

/// CLI wins: a positional host (both mode, listening on `--listen PORT` or the configured port;
/// dial only with `--no-listen`), then `--listen [PORT]` alone (listen only); else the config's
/// `host` (dial only unless `accept_incoming` is on); else listen on the configured port. So
/// `glide-client.exe` with no arguments and no config = listen on 7420.
pub fn resolve_target(cli_host: Option<&str>, cli_listen: Option<u16>, no_listen: bool, c: &Config) -> TargetSpec {
    let both = |h: &str, accept: bool| {
        if accept && !no_listen {
            TargetSpec::Both { host: h.to_string(), port: cli_listen.unwrap_or(c.listen_port) }
        } else {
            TargetSpec::Connect(h.to_string())
        }
    };
    if let Some(h) = cli_host {
        return both(h, true);
    }
    if let Some(p) = cli_listen {
        return TargetSpec::Listen(p);
    }
    match c.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        Some(h) => both(h, c.accept_incoming),
        None => TargetSpec::Listen(c.listen_port),
    }
}

/// Effective stream mode: CLI, then config, then auto; 4:4:4 modes need `has444`.
/// Returns (mode, note) where note explains a fallback.
pub fn resolve_mode(cli: Option<Mode>, c: &Config, has444: bool) -> (Mode, Option<String>) {
    match cli.or_else(|| c.mode()) {
        None => (if has444 { Mode::Hybrid } else { Mode::Fast }, None),
        Some(m @ (Mode::Sharp | Mode::Hybrid)) if !has444 => {
            (Mode::Fast, Some(format!("mode {} requested but this PC can't decode HEVC 4:4:4; using fast", m.name())))
        }
        Some(m) => (m, None),
    }
}

// ------------------------------------------------------------------ window placement

/// Plain rectangle (left, top, right, bottom), screen coordinates, physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Rect {
    pub fn w(&self) -> i32 {
        self.r.saturating_sub(self.l)
    }
    pub fn h(&self) -> i32 {
        self.b.saturating_sub(self.t)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorDesc {
    pub key: String,
    pub rect: Rect,
    pub work: Rect,
}

/// The window state to restore at startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub monitor: usize,
    /// Normal outer window rect, absolute screen coordinates, guaranteed mostly on `monitor`.
    pub rect: Rect,
    pub maximized: bool,
    pub fullscreen: bool,
}

/// Pick the monitor + saved state to restore: the last-used monitor if it still exists and has
/// saved state, else the saved state of the monitor under the cursor. None = no saved state
/// (use the default: centered on the cursor monitor).
pub fn choose_placement(c: &Config, monitors: &[MonitorDesc], cursor_monitor: Option<usize>) -> Option<Placement> {
    let find = |key: &str| monitors.iter().position(|m| m.key == key);
    let pick = c
        .last_monitor
        .as_deref()
        .and_then(|k| Some((find(k)?, c.windows.get(k)?)))
        .or_else(|| {
            let i = cursor_monitor?;
            Some((i, c.windows.get(&monitors.get(i)?.key)?))
        })?;
    let (i, ws) = pick;
    let m = &monitors[i];
    if m.work.w() <= 0 || m.work.h() <= 0 || ws.mon_w > 0 && ws.mon_w != m.rect.w() || ws.mon_h > 0 && ws.mon_h != m.rect.h() {
        return None;
    }
    let l = m.rect.l.saturating_add(ws.x);
    let t = m.rect.t.saturating_add(ws.y);
    Some(Placement {
        monitor: i,
        rect: fit_rect(Rect { l, t, r: l.saturating_add(ws.w), b: t.saturating_add(ws.h) }, m.work),
        maximized: ws.maximized,
        fullscreen: ws.fullscreen,
    })
}

/// Fit a saved rect inside the monitor's work area.
pub fn fit_rect(r: Rect, work: Rect) -> Rect {
    let (ww, wh) = (work.w(), work.h());
    if ww <= 0 || wh <= 0 {
        return r;
    }
    let w = r.w().clamp(320.min(ww), ww);
    let h = r.h().clamp(200.min(wh), wh);
    let l = r.l.clamp(work.l, work.r - w);
    let t = r.t.clamp(work.t, work.b - h);
    Rect { l, t, r: l + w, b: t + h }
}

/// The left and top of a dialog of this size: in the middle of `around`, but on the monitor.
pub fn center(size: (i32, i32), around: Rect, work: Rect) -> (i32, i32) {
    let l = (around.l + around.r - size.0) / 2;
    let t = (around.t + around.b - size.1) / 2;
    (l.clamp(work.l, (work.r - size.0).max(work.l)), t.clamp(work.t, (work.b - size.1).max(work.t)))
}

/// Where a window for another `display` opens on a monitor with `n` of them already: as large as fits
/// comfortably, in the display's shape. `frame` = what the window's frame adds.
pub fn place_beside(work: Rect, n: usize, display: (i32, i32), frame: (i32, i32)) -> Rect {
    let room = |all: i32, frame: i32| (all * 4 / 5 - frame).max(1) as u32;
    let (_, _, w, h) = crate::util::letterbox(room(work.w(), frame.0), room(work.h(), frame.1), display.0.max(1) as u32, display.1.max(1) as u32);
    let (w, h) = (w.max(320) + frame.0, h.max(180) + frame.1);
    // Beside the ones before it, as far as there is room.
    let step = work.h() / 24 * n.min(8) as i32;
    let (l, t) = (work.l + (work.w() - w) / 2 + step, work.t + (work.h() - h) / 2 + step);
    fit_rect(Rect { l, t, r: l + w, b: t + h }, work)
}

/// Record the window's state on monitor `m`. Returns true if the config changed.
pub fn record_placement(c: &mut Config, m: &MonitorDesc, normal: Rect, maximized: bool, fullscreen: bool) -> bool {
    let ws = WindowState {
        x: normal.l - m.rect.l,
        y: normal.t - m.rect.t,
        w: normal.w(),
        h: normal.h(),
        maximized,
        fullscreen,
        mon_w: m.rect.w(),
        mon_h: m.rect.h(),
    };
    let changed = c.windows.get(&m.key) != Some(&ws) || c.last_monitor.as_deref() != Some(m.key.as_str());
    c.windows.insert(m.key.clone(), ws);
    c.last_monitor = Some(m.key.clone());
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_rename_retries_only_while_there_is_time() {
        let mut calls = 0;
        let result = retry_access(Some(Instant::now() + Duration::from_secs(5)), || {
            calls += 1;
            if calls == 1 { Err(ErrorKind::PermissionDenied.into()) } else { Ok(()) }
        });
        result.unwrap();
        assert_eq!(calls, 2);
        let expired: io::Result<()> = retry_access(Some(Instant::now()), || panic!("tried to publish after expiry"));
        assert_eq!(expired.unwrap_err().kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn dialogs_are_in_the_middle_and_on_the_monitor() {
        let work = Rect { l: -2560, t: 100, r: 0, b: 1500 };
        for k in [1, 2, 3] {
            let (w, h) = (440 * k, 200 * k);
            assert_eq!(center((w, h), work, work), (-1280 - w / 2, 800 - h / 2));
        }
        // Around a window at the edge.
        assert_eq!(center((400, 200), Rect { l: -100, t: 1400, r: 0, b: 1500 }, work), (-400, 1300));
        // Larger than the monitor: its title bar can be reached.
        assert_eq!(center((3000, 2000), work, work), (-2560, 100));
    }

    #[test]
    fn defaults_and_roundtrip() {
        let l = parse("{}");
        assert!(l.warning.is_none());
        assert!(l.needs_save, "missing fields → write them out");
        assert_eq!(l.config, Config::default());
        let mut c = Config { hud: true, bar_pinned: true, ..Config::default() };
        c.set_mode(Mode::Sharp);
        c.host = Some("mac.local:7420".into());
        c.clipboard = false;
        c.audio = false;
        c.audio_muted = true;
        c.clipboard_sync_secrets = true;
        c.file_receive = false;
        c.download_dir = Some(r"D:\Inbox".into());
        c.file_max_total_bytes = 1 << 30;
        c.allowed_peers = vec!["192.168.50.4".into(), "192.168.50.0/24".into()];
        record_placement(
            &mut c,
            &MonitorDesc { key: r"\\.\DISPLAY2".into(), rect: Rect { l: 3840, t: 0, r: 6912, b: 1728 }, work: Rect { l: 3840, t: 0, r: 6912, b: 1680 } },
            Rect { l: 4000, t: 100, r: 5000, b: 700 },
            false,
            true,
        );
        // Loading turns `host` into the active saved connection; a synced config round-trips.
        assert!(crate::connections::sync_from_host(&mut c));
        assert_eq!(c.connections.len(), 1);
        let back = parse(&to_json(&c));
        assert_eq!(back.config, c);
        assert!(!back.needs_save);
        assert!(!back.legacy_password);
        assert_eq!(back.config.mode(), Some(Mode::Sharp));
        assert_eq!(back.config.windows[r"\\.\DISPLAY2"].x, 160);
        // new keys default sensibly when missing from an older file
        let old = parse(r#"{"version":1,"hud":true}"#).config;
        assert!(old.clipboard && !old.clipboard_sync_secrets && old.allowed_peers.is_empty());
        assert!(old.audio && !old.audio_muted);
        assert!(old.file_transfer && old.file_receive && old.download_dir.is_none());
        assert_eq!((old.file_max_total_bytes, old.file_max_files), (8 << 30, 10_000));
        assert_eq!(parse(r#"{"version":1,"download_dir":"  "}"#).config.download_dir, None);
        // Security keys: off unless switched on; an old config isn't rewritten just for it.
        assert!(!old.security_keys && !Config::default().security_keys);
        let mut full = parse(&to_json(&Config::default())).config;
        assert!(!full.security_keys);
        full.security_keys = true;
        let back = parse(&to_json(&full));
        assert!(back.config.security_keys && !back.needs_save && back.warning.is_none());
        let mut obj: Map<String, Value> = serde_json::from_str(&to_json(&Config::default())).unwrap();
        obj.remove("security_keys");
        assert!(!parse(&Value::Object(obj).to_string()).needs_save, "absent security_keys needs no rewrite");
        let bad = parse(r#"{"version":1,"security_keys":"yes"}"#);
        assert!(!bad.config.security_keys && bad.warning.is_some_and(|w| w.contains("security_keys")));
        assert!(old.udp_video && Config::default().udp_video);
        assert!(!parse(r#"{"version":1,"udp_video":false}"#).config.udp_video);
        // USB redirection: the same rules.
        assert!(!old.usb_redirection && !Config::default().usb_redirection);
        let mut full = parse(&to_json(&Config::default())).config;
        full.usb_redirection = true;
        let back = parse(&to_json(&full));
        assert!(back.config.usb_redirection && !back.needs_save && back.warning.is_none());
        let mut obj: Map<String, Value> = serde_json::from_str(&to_json(&Config::default())).unwrap();
        obj.remove("usb_redirection");
        assert!(!parse(&Value::Object(obj).to_string()).needs_save, "absent usb_redirection needs no rewrite");
        let bad = parse(r#"{"version":1,"usb_redirection":1}"#);
        assert!(!bad.config.usb_redirection && bad.warning.is_some_and(|w| w.contains("usb_redirection")));
        assert!(!to_json(&Config::default()).contains("usb_shared"), "absent while empty");
        let shared = Config { usb_shared: vec![r"USB\VID_1050&PID_0407\5&1A2B".into()], ..Default::default() };
        let back = parse(&to_json(&shared));
        assert!(back.config.usb_shared == shared.usb_shared && !back.needs_save);
        assert!(!to_json(&Config::default()).contains("usb_keep_wsl"), "absent until asked");
        assert!(!to_json(&Config::default()).contains("open_at_signin_off_by_user"), "absent while false");
        let off = Config { open_at_signin: Some(false), open_at_signin_off_by_user: true, ..Default::default() };
        let back = parse(&to_json(&off));
        assert!(back.config.open_at_signin_off_by_user && !back.needs_save);
        let wsl = Config { usb_keep_wsl: Some(true), ..Default::default() };
        let back = parse(&to_json(&wsl));
        assert!(back.config.usb_keep_wsl == Some(true) && !back.needs_save);
        assert!(parse(r#"{"version":1,"usb_keep_wsl":"yes"}"#).warning.is_some_and(|w| w.contains("usb_keep_wsl")));
        let bad = parse(r#"{"version":1,"usb_shared":[1]}"#);
        assert!(bad.config.usb_shared.is_empty() && bad.warning.is_some_and(|w| w.contains("usb_shared")));
    }

    #[test]
    fn migrates_legacy_v0() {
        let l = parse(r#"{"port": 7500, "password": "hunter2", "no_ctrl_as_cmd": true, "connect": "192.168.50.4"}"#);
        assert!(l.legacy_password);
        assert!(l.needs_save);
        assert_eq!(l.config.listen_port, 7500);
        assert_eq!(l.config.host.as_deref(), Some("192.168.50.4"));
        assert!(!l.config.ctrl_as_cmd);
        assert_eq!(l.config.version, CONFIG_VERSION);
        // the rewritten file never contains the password
        let j = to_json(&l.config);
        assert!(!j.contains("hunter2") && !j.contains("password"));
        // and it reloads cleanly
        let again = parse(&j);
        assert!(!again.needs_save && !again.legacy_password);
        assert_eq!(again.config, l.config);
    }

    /// A 0.7 viewer's config: two saved computers, reverse connect on by 0.7's default.
    const V07: &str = r#"{"version":1,"listen_port":7420,"host":"192.168.1.20","accept_incoming":true,
        "pinned_hosts":{"192.168.1.20:7420":{"key":"0101010101010101010101010101010101010101010101010101010101010101","name":"Studio","paired":"2026-11-01T00:00:00Z"}},
        "connections":[{"id":"c1","name":"Studio","platform":"mac","address":"192.168.1.20","accept_incoming":true},
                       {"id":"c2","name":"Waits","platform":"mac","address":"","accept_incoming":true}],
        "active_connection":"c1"}"#;

    #[test]
    fn reverse_connect_turned_off_once_from_0_7() {
        let l = parse(V07);
        assert!(l.needs_save && l.warning.is_none());
        assert_eq!(l.reverse_connect_off, vec!["Studio".to_string()]);
        let c = &l.config;
        assert!(c.reverse_connect_reviewed && !c.accept_incoming);
        assert!(!c.connections[0].accept_incoming && !c.connections[0].open_when_called);
        assert!(c.connections[0].pairing(c).is_some(), "still paired");
        assert_eq!(resolve_target(None, None, false, c), TargetSpec::Connect("192.168.1.20".into()));
        assert!(c.connections[1].accept_incoming, "one without an address only waits for its Mac");
        // Saved, it stays as the user leaves it from now on.
        let again = parse(&to_json(c));
        assert!(!again.needs_save && again.reverse_connect_off.is_empty());
        assert_eq!(&again.config, c);
        let mut on = c.clone();
        crate::connections::update(&mut on, "c1", &crate::connections::Draft { accept_incoming: true, open_when_called: true, ..crate::connections::Draft::from_saved(&c.connections[0]) }).unwrap();
        let l = parse(&to_json(&on));
        assert!(l.reverse_connect_off.is_empty() && !l.needs_save);
        assert!(l.config.connections[0].accept_incoming && l.config.connections[0].open_when_called && l.config.accept_incoming);
    }

    #[test]
    fn reverse_connect_turned_off_once_from_0_8_0() {
        // 0.8.0 had already migrated this 0.7 config (open_at_signin decided) and kept reverse
        // connect on; it has no marker, so 0.8.1 reviews it once too.
        let mut v: Value = serde_json::from_str(V07).unwrap();
        v["open_at_signin"] = true.into();
        let l = parse(&v.to_string());
        assert_eq!(l.reverse_connect_off, vec!["Studio".to_string()]);
        assert_eq!(l.config.open_at_signin, Some(true));
        assert!(!l.config.extra.contains_key("open_at_signin"));
        let j = to_json(&l.config);
        assert_eq!(j.matches("\"open_at_signin\"").count(), 1, "{j}");
        // A marker that isn't a boolean counts as missing.
        v["reverse_connect_reviewed"] = "yes".into();
        let l = parse(&v.to_string());
        assert!(l.warning.as_deref().unwrap().contains("reverse_connect_reviewed"));
        assert!(l.config.reverse_connect_reviewed && !l.config.connections[0].accept_incoming);
        v["reverse_connect_reviewed"] = false.into();
        assert_eq!(parse(&v.to_string()).reverse_connect_off, vec!["Studio".to_string()]);
    }

    #[test]
    fn new_config_needs_no_review() {
        assert!(Config::default().reverse_connect_reviewed);
        let l = parse("{}");
        assert!(l.config.reverse_connect_reviewed && l.reverse_connect_off.is_empty());
        let l = parse(&to_json(&Config::default()));
        assert!(!l.needs_save, "{:?}", l.warning);
    }

    #[test]
    fn password_removed_even_in_current_version() {
        let mut c = serde_json::to_value(Config::default()).unwrap();
        c["password"] = "x".into();
        let l = parse(&c.to_string());
        assert!(l.legacy_password);
        assert!(l.needs_save);
    }

    #[test]
    fn bad_values_fall_back_individually() {
        let l = parse(r#"{"version":1,"listen_port":"nope","mode":"ultra","hud":true,"host":"  "}"#);
        assert!(l.warning.as_deref().unwrap().contains("listen_port"));
        assert!(l.warning.as_deref().unwrap().contains("mode"));
        assert_eq!(l.config.listen_port, DEFAULT_PORT);
        assert_eq!(l.config.mode, None);
        assert!(l.config.hud, "valid fields survive");
        assert_eq!(l.config.host, None);
        let l = parse("[1,2]");
        assert!(l.warning.is_some());
        assert_eq!(l.config, Config::default());
        let l = parse("{not json");
        assert!(l.warning.as_deref().unwrap().contains("parse error"));
        // future version with unknown keys: tolerated
        let l = parse(r#"{"version":7,"hud":true,"new_thing":{"a":1}}"#);
        assert!(l.read_only);
        assert_eq!(l.config.version, 7);
        assert_eq!(l.config.extra["new_thing"]["a"], 1);
        assert!(l.config.hud);
    }

    #[test]
    fn transfer_limits_are_checked_independently() {
        let max = Limits::MAX_CONFIGURED;
        for (size, count) in [(0, 0), (1, 1), (max.max_total_bytes, max.max_files)] {
            let c = Config { file_max_total_bytes: size, file_max_files: count, ..Config::default() };
            let loaded = parse(&to_json(&c));
            assert_eq!(loaded.config, c);
            assert!(!loaded.needs_save && loaded.warning.is_none());
        }
        for (field, invalid) in [
            ("file_max_total_bytes", max.max_total_bytes + 1),
            ("file_max_files", u64::from(max.max_files) + 1),
        ] {
            let mut c = Config { file_max_total_bytes: 42, file_max_files: 3, hud: true, ..Config::default() };
            let mut json = serde_json::to_value(&c).unwrap();
            json[field] = invalid.into();
            let loaded = parse(&json.to_string());
            assert!(loaded.needs_save && loaded.needs_backup);
            assert!(loaded.warning.unwrap().contains(field));
            if field == "file_max_files" {
                c.file_max_files = Limits::default().max_files;
            } else {
                c.file_max_total_bytes = Limits::default().max_total_bytes;
            }
            assert_eq!(loaded.config, c);
            assert!(!parse(&to_json(&loaded.config)).needs_save);
        }
    }

    #[test]
    fn a_bad_peer_never_opens_the_allowlist() {
        use crate::peers::{is_allowed, is_roamable};
        let other = "192.168.1.51".parse().unwrap();
        for peers in [r#""private""#, "null", "[42]", r#"[" "]"#, r#"["192.168.1.50\n192.168.1.51"]"#, r#"["192.168.1.50/33"]"#] {
            let loaded = parse(&format!(r#"{{"allowed_peers":{peers}}}"#));
            assert!(loaded.warning.unwrap().contains("allowed_peers"));
            let allowed = &loaded.config.allowed_peers;
            assert!(!is_allowed(allowed, other) && !is_roamable(allowed));
            let settings = crate::settings::Settings::from_config(&loaded.config, false);
            let draft = crate::settings::Draft::from_settings(&settings);
            assert_eq!(crate::settings::validate(&draft).unwrap_err().0, crate::settings::Field::AllowedPeers);
            let again = parse(&to_json(&loaded.config));
            assert_eq!(&again.config.allowed_peers, allowed);
            assert!(!again.needs_save && !again.needs_backup);
        }
        let mixed = parse(r#"{"allowed_peers":["192.168.1.50",false]}"#);
        let allowed = &mixed.config.allowed_peers;
        assert!(is_allowed(allowed, "192.168.1.50".parse().unwrap()));
        assert!(!is_allowed(allowed, other) && !is_roamable(allowed));
        let empty = parse(r#"{"allowed_peers":[]}"#);
        assert!(empty.warning.is_none() && empty.config.allowed_peers.is_empty());
    }

    #[test]
    fn malformed_records_leave_other_computers_and_pairings_intact() {
        let loaded = parse(&serde_json::json!({
            "version": 1, "reverse_connect_reviewed": true,
            "connections": [{"id":"c1","address":42}, {"id":"c2","address":"studio.local"}],
            "pinned_hosts": {
                "bad": {"key":false},
                "studio.local:7420": {"key":"ab".repeat(32), "port":0},
                "other.local:7420": {"key":"cd".repeat(32), "port":7421}
            }
        }).to_string());
        let warning = loaded.warning.unwrap();
        assert!(warning.contains("connections") && warning.contains("pinned_hosts"));
        assert!(loaded.needs_save && loaded.needs_backup);
        let c = loaded.config;
        assert_eq!(c.connections.len(), 1);
        assert_eq!(c.connections[0].id, "c2");
        assert!(!c.connections[0].accept_incoming);
        assert_eq!(c.pinned_hosts.len(), 2);
        assert_eq!(c.pinned_key("studio.local:7420"), Some([0xab; 32]));
        assert_eq!(c.dial_port("studio.local:7420"), DEFAULT_PORT);
        assert_eq!(c.dial_port("other.local:7420"), 7421);
        let again = parse(&to_json(&c));
        assert_eq!(again.config, c);
        assert!(again.warning.is_none() && !again.needs_save);
    }

    #[test]
    fn repair_backs_up_a_bad_allowlist_and_leaves_newer_files_untouched() {
        let dir = crate::cloud::store::temp_dir("repair-peers");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CONFIG_FILE);
        let original = r#"{"version":1,"allowed_peers":[null],"hud":true}"#;
        fs::write(&path, original).unwrap();
        let (store, warnings) = Store::open(Some(dir.clone()));
        assert!(!store.read_only() && store.config.hud);
        assert!(warnings.iter().any(|w| w.contains("backed up")));
        let backup = fs::read_dir(&dir).unwrap().flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("config.json.bad.")).unwrap();
        assert_eq!(fs::read_to_string(backup.path()).unwrap(), original);
        let repaired = load(&path);
        assert!(!repaired.needs_save && !repaired.needs_backup);
        assert!(!crate::peers::is_allowed(&repaired.config.allowed_peers, "192.0.2.1".parse().unwrap()));

        let future = original.replace("version\":1", "version\":999");
        fs::write(&path, &future).unwrap();
        let (newer, _) = Store::open(Some(dir.clone()));
        assert!(newer.read_only());
        assert_eq!(fs::read_to_string(&path).unwrap(), future);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn duplicate_ids_at_the_counter_limit_are_repaired_once() {
        let loaded = parse(r#"{"connections":[{"id":"c1"},{"id":"c18446744073709551615"},{"id":"c1"}]}"#);
        assert_eq!(loaded.config.connections[2].id, "c2");
        assert_eq!(crate::connections::next_id(&loaded.config), "c3");
        assert!(!parse(&to_json(&loaded.config)).needs_save);
    }

    #[test]
    fn a_saved_address_needs_an_explicit_reverse_connect_choice() {
        let mut json = serde_json::json!({"version":1, "host":"studio.local", "reverse_connect_reviewed":true});
        assert!(!parse(&json.to_string()).config.accept_incoming);
        for (value, accept, invalid) in [(Value::from("yes"), false, true), (false.into(), false, false), (true.into(), true, false)] {
            json["accept_incoming"] = value;
            let loaded = parse(&json.to_string());
            assert_eq!(loaded.warning.is_some(), invalid);
            let c = loaded.config;
            assert_eq!(c.accept_incoming, accept);
            assert_eq!(crate::connections::active(&c).unwrap().accept_incoming, accept);
        }
        let mut saved = serde_json::to_value(parse(&json.to_string()).config).unwrap();
        saved.as_object_mut().unwrap().remove("accept_incoming");
        saved["host"] = "Studio.local:7420".into();
        assert!(parse(&saved.to_string()).config.accept_incoming);
        saved["host"] = "other.local".into();
        assert!(!parse(&saved.to_string()).config.accept_incoming);
    }

    #[test]
    fn load_save_files() {
        let dir = std::env::temp_dir().join(format!("glide-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("sub").join(CONFIG_FILE);
        let l = load(&path);
        assert!(l.needs_save && l.warning.is_none());
        let mut c = l.config;
        c.hud = true;
        save(&path, &c).unwrap();
        let l = load(&path);
        assert_eq!(l.config, c);
        assert!(!l.needs_save);
        std::fs::write(&path, "{oops").unwrap();
        let (store, warnings) = Store::open(path.parent().map(Path::to_path_buf));
        assert_eq!(store.config, Config::default());
        assert!(warnings.iter().any(|message| message.contains("backed up")));
        let backup = fs::read_dir(path.parent().unwrap()).unwrap().flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("config.json.bad.")).unwrap();
        assert_eq!(fs::read(backup.path()).unwrap(), b"{oops");
        assert!(parse(&fs::read_to_string(&path).unwrap()).warning.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_open_update() {
        let dir = std::env::temp_dir().join(format!("glide-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // first run: defaults are written out
        let (mut st, warn) = Store::open(Some(dir.clone()));
        assert!(warn.is_empty());
        assert!(dir.join(CONFIG_FILE).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(dir.join(CONFIG_FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let (mut other, _) = Store::open(Some(dir.clone()));
        st.update(|c| c.hud = true);
        other.pin_host("listen:7420", &[1; 32], "Mac").unwrap();
        st.update(|c| c.bar_pinned = true);
        let saved = load(&dir.join(CONFIG_FILE)).config;
        assert!(saved.hud && saved.bar_pinned);
        assert_eq!(saved.pinned_key("listen:7420"), Some([1; 32]));
        // legacy plaintext password: dropped from the file with a notice
        std::fs::write(dir.join(CONFIG_FILE), r#"{"port": 7444, "password": "pw"}"#).unwrap();
        let (st, warn) = Store::open(Some(dir.clone()));
        assert!(warn.iter().any(|w| w.contains("password")));
        assert_eq!(st.config.listen_port, 7444);
        let text = std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(!text.contains("pw\"") && text.contains("7444"));
        // no dir: in-memory only
        let (mut st, _) = Store::open(None);
        st.update(|c| c.hud = true);
        assert!(st.config.hud && st.path().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Forgotten in one process, it is forgotten at an address that another one has just added, too.
    #[test]
    fn a_forgotten_computer_doesnt_come_back_from_another_process() {
        let dir = crate::cloud::store::temp_dir("store-forget");
        let mut one = Store::open(Some(dir.clone())).0;
        one.pin_host("a:7420", &[7; 32], "Studio").unwrap();
        one.pin_host("other:7420", &[8; 32], "Other").unwrap();
        let mut two = Store::open(Some(dir.clone())).0;
        two.update(|c| _ = c.recognize("b:7420", &[7; 32], Some(7421)));
        assert!(one.forget_host("a:7420").unwrap().is_some());
        let left = |s: &Store| s.config.pinned_hosts.keys().cloned().collect::<Vec<_>>();
        assert_eq!(left(&Store::open(Some(dir.clone())).0), ["other:7420"]);
        assert_eq!(left(&one), ["other:7420"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The app's store and those of two sessions, all opened with the computers Studio (10.0.0.1, the active one) and
    /// Office (10.0.0.2), both paired.
    fn three_stores(tag: &str) -> (PathBuf, [Store; 3]) {
        let dir = crate::cloud::store::temp_dir(tag);
        let mut app = Store::open(Some(dir.clone())).0;
        for (i, name) in [(1, "Studio"), (2, "Office")] {
            app.update(|c| _ = saved(c, name, &format!("10.0.0.{i}")));
            app.pin_host(&format!("10.0.0.{i}:7420"), &[i; 32], name).unwrap();
        }
        let again = || Store::open(Some(dir.clone())).0;
        let stores = [again(), again(), again()];
        (dir, stores)
    }

    fn saved(c: &mut Config, name: &str, address: &str) -> String {
        crate::connections::add(c, &crate::connections::Draft { name: name.into(), address: address.into(), ..Default::default() }).unwrap()
    }

    fn change(c: &mut Config, id: &str, f: impl FnOnce(&mut crate::connections::Draft)) {
        let mut d = crate::connections::Draft::from_saved(crate::connections::get(c, id).unwrap());
        f(&mut d);
        crate::connections::update(c, id, &d).unwrap();
    }

    /// A session with the computer at `address` starts, `secs` after some time.
    fn used(s: &mut Store, address: &str, secs: u64) {
        s.update(|c| crate::connections::touch(c, &format!("{address}:7420"), std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000 + secs)));
    }

    /// Each computer as "id name address", with "*" for a star and the last seconds of when it was used.
    fn list(dir: &Path) -> Vec<String> {
        let c = Store::open(Some(dir.to_path_buf())).0.config;
        c.connections.iter().map(|s| format!("{} {} {}{}{}", s.id, s.name, s.address, if s.favorite { " *" } else { "" }, s.last_connected.as_ref().map(|t| format!(" {}", &t[14..19])).unwrap_or_default())).collect()
    }

    fn in_use(dir: &Path) -> (Option<String>, Option<String>) {
        let c = Store::open(Some(dir.to_path_buf())).0.config;
        (c.active_connection, c.host)
    }

    /// A window to a computer had the list of when it was opened, and wrote that back: what was added meanwhile was gone.
    #[test]
    fn a_session_keeps_what_was_added_and_changed_meanwhile() {
        let (dir, [mut app, mut one, _]) = three_stores("store-added");
        app.update(|c| _ = saved(c, "Laptop", "10.0.0.3"));
        app.update(|c| change(c, "c1", |d| (d.name, d.favorite, d.group) = ("Big Mac".into(), true, "Home".into())));
        app.update(|c| change(c, "c2", |d| d.address = "10.0.0.22".into()));
        used(&mut one, "10.0.0.1", 1);
        used(&mut one, "10.0.0.2", 2);
        let all = ["c1 Big Mac 10.0.0.1 * 00:01", "c2 Office 10.0.0.22", "c3 Laptop 10.0.0.3"];
        assert_eq!(list(&dir), all, "it isn't at 10.0.0.2 any more, and the session has seen that by then");
        assert_eq!(one.config, load(&dir.join(CONFIG_FILE)).config, "the session has them too");
        assert_eq!(one.config.connections[1].moved_from.as_deref(), Some("10.0.0.2:7420"));
        // The newer name wins, wherever it was given; what else changed there stays.
        one.update(|c| change(c, "c1", |d| d.name = "Studio 2".into()));
        app.update(|c| change(c, "c1", |d| d.favorite = false));
        assert_eq!(list(&dir)[0], "c1 Studio 2 10.0.0.1 00:01");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_computer_stays_deleted() {
        let (dir, [mut app, mut one, mut two]) = three_stores("store-deleted");
        app.update(|c| _ = crate::connections::remove(c, "c1").unwrap());
        used(&mut one, "10.0.0.1", 1);
        // Another session of it begins at that moment.
        two.update(|c| _ = crate::connections::activate(c, "c2"));
        two.update(|c| _ = crate::connections::activate(c, "c1"));
        assert_eq!(list(&dir), ["c2 Office 10.0.0.2"]);
        assert_eq!(in_use(&dir), (Some("c2".into()), Some("10.0.0.2".into())));
        // The last one, while the other process still has it in use and changes it.
        let mut one = Store::open(Some(dir.clone())).0;
        app.update(|c| _ = crate::connections::remove(c, "c2").unwrap());
        one.update(|c| change(c, "c2", |d| d.address = "10.0.0.9".into()));
        assert_eq!((list(&dir), in_use(&dir)), (vec![], (None, None)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_the_computer_that_another_window_made_the_active_one() {
        let (dir, [mut app, mut one, _]) = three_stores("store-deleted-active");
        one.update(|c| _ = crate::connections::activate(c, "c2").unwrap());
        app.update(|c| _ = crate::connections::remove(c, "c2").unwrap());
        assert_eq!(list(&dir), ["c1 Studio 10.0.0.1"]);
        assert_eq!(in_use(&dir), (Some("c1".into()), Some("10.0.0.1".into())));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_sessions_both_count_as_used() {
        let (dir, [_, mut one, mut two]) = three_stores("store-two");
        two.update(|c| _ = crate::connections::activate(c, "c2").unwrap());
        used(&mut two, "10.0.0.2", 2);
        used(&mut one, "10.0.0.1", 1);
        // Its store says by now that the other one is active.
        used(&mut one, "10.0.0.1", 5);
        assert_eq!(list(&dir), ["c1 Studio 10.0.0.1 00:05", "c2 Office 10.0.0.2 00:02"]);
        assert_eq!(in_use(&dir), (Some("c2".into()), Some("10.0.0.2".into())));
        // Two with the same one: the later time, whichever is saved last.
        used(&mut two, "10.0.0.1", 3);
        assert_eq!(list(&dir)[0], "c1 Studio 10.0.0.1 00:05");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Ids are counted up from those in the list, so two processes can give the same one, and a deleted one comes again.
    #[test]
    fn the_same_id_isnt_always_the_same_computer() {
        let (dir, [mut app, mut one, mut two]) = three_stores("store-ids");
        app.update(|c| _ = saved(c, "Laptop", "10.0.0.3"));
        one.update(|c| {
            let id = saved(c, "Desk", "10.0.0.4");
            crate::connections::activate(c, &id).unwrap();
        });
        // Both found the same one.
        two.update(|c| _ = saved(c, "Laptop", "10.0.0.3"));
        let all = ["c1 Studio 10.0.0.1", "c2 Office 10.0.0.2", "c3 Laptop 10.0.0.3", "c4 Desk 10.0.0.4"];
        assert_eq!(list(&dir), all);
        assert_eq!(in_use(&dir), (Some("c4".into()), Some("10.0.0.4".into())));
        let mut app = Store::open(Some(dir.clone())).0;
        app.update(|c| {
            crate::connections::remove(c, "c4").unwrap();
        });
        app.update(|c| _ = saved(c, "New", "10.0.0.5"));
        used(&mut one, "10.0.0.4", 1);
        assert_eq!(list(&dir), ["c1 Studio 10.0.0.1", "c2 Office 10.0.0.2", "c3 Laptop 10.0.0.3", "c4 New 10.0.0.5"], "the new one wasn't used");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A session goes on for a while after its computer was unpaired, and notes things about it.
    #[test]
    fn an_unpaired_computer_stays_unpaired() {
        let (dir, [mut app, mut one, mut two]) = three_stores("store-unpaired");
        let pins = || Store::open(Some(dir.clone())).0.config.pinned_hosts;
        app.forget_host("10.0.0.1:7420").unwrap();
        one.remember_host("10.0.0.1:7420", &[1; 32], Some(7421), Some("mac"));
        one.update(|c| _ = c.wake.insert("10.0.0.1:7420".into(), vec![Value::from("card")]));
        two.update(|c| _ = c.recognize("10.8.0.1:7420", &[1; 32], None).unwrap());
        assert_eq!(pins().keys().collect::<Vec<_>>(), ["10.0.0.2:7420"]);
        assert!(Store::open(Some(dir.clone())).0.config.wake.is_empty());
        // What two sessions note about the same one both stays.
        let again = || Store::open(Some(dir.clone())).0;
        let (mut one, mut two) = (again(), again());
        one.remember_host("10.0.0.2:7420", &[2; 32], Some(7421), Some("windows"));
        two.remember_place("10.0.0.2:7420", &[2; 32], vec!["office.local".into()], None);
        let p = pins()["10.0.0.2:7420"].clone();
        assert_eq!((p.port, p.system.as_deref(), p.network_names.len()), (Some(7421), Some("windows"), 1));
        // Paired again with a new key: an old session doesn't bring the old one back, a new pairing counts.
        let mut one = again();
        app.forget_host("10.0.0.2:7420").unwrap();
        app.pin_host("10.0.0.2:7420", &[9; 32], "Office").unwrap();
        one.remember_host("10.0.0.2:7420", &[2; 32], Some(7430), None);
        assert_eq!((pins().len(), pins()["10.0.0.2:7420"].key_bytes()), (1, Some([9; 32])));
        two.pin_host("10.0.0.2:7420", &[8; 32], "Office").unwrap();
        assert_eq!(pins()["10.0.0.2:7420"].key_bytes(), Some([8; 32]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_processes_keep_each_others_usb_devices() {
        let (dir, [mut app, mut one, mut two]) = three_stores("store-usb");
        app.update(|c| c.usb_shared = vec!["USB\\A".into(), "USB\\B".into()]);
        one.update(|c| c.usb_shared.push("usb\\b".into()));
        two.update(|c| c.usb_shared.push("USB\\C".into()));
        app.update(|c| c.usb_shared.retain(|i| i != "USB\\A"));
        assert_eq!(Store::open(Some(dir.clone())).0.config.usb_shared, ["USB\\B", "USB\\C"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// What wakes a computer is kept with its pairing, goes with it, and two processes don't lose each
    /// other's.
    #[test]
    fn network_cards_go_with_the_pairing() {
        let dir = crate::cloud::store::temp_dir("store-wake");
        let mut one = Store::open(Some(dir.clone())).0;
        for host in ["a:7420", "b:7420"] {
            one.pin_host(host, &[7; 32], "Studio").unwrap();
        }
        let mut two = Store::open(Some(dir.clone())).0;
        let card = |m: &str| vec![Value::from(m)];
        one.update(|c| _ = c.wake.insert("a:7420".into(), card("one")));
        two.update(|c| _ = c.wake.insert("b:7420".into(), card("two")));
        one.update(|c| _ = c.wake.insert("stranger:7420".into(), card("no pairing")));
        let saved = Store::open(Some(dir.clone())).0.config.wake;
        assert_eq!(saved, [("a:7420".into(), card("one")), ("b:7420".into(), card("two"))].into());
        one.update(|c| _ = c.pinned_hosts.remove("a:7420"));
        two.update(|c| c.wake.clear());
        let text = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(!text.contains("wake"), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Keys this version doesn't know survive every save path: present at open, and added on disk
    /// by another process between open and update (the merge keeps them). A file that became
    /// unparseable or a newer version on disk refuses the save and is left byte for byte; a
    /// read-only store refuses `pin_host` without changing memory, and `forget_host` reports the
    /// failed save.
    #[test]
    fn store_keeps_unknown_keys_and_refuses_unsafe_saves() {
        let dir = std::env::temp_dir().join(format!("glide-store-extra-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CONFIG_FILE);
        fs::write(&path, format!(r#"{{"version":{CONFIG_VERSION},"future_flag":{{"a":[1,2]}}}}"#)).unwrap();
        let (mut st, warn) = Store::open(Some(dir.clone()));
        assert!(warn.is_empty() && !st.read_only(), "{warn:?}");
        st.update(|c| c.hud = true);
        let disk: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(disk["future_flag"]["a"][1], 2, "unknown key kept on save");
        assert_eq!(disk["hud"], true);

        // Another process adds a key it knows and we don't, then we save.
        let mut obj = disk.as_object().unwrap().clone();
        obj.insert("other_process".into(), Value::from("x"));
        fs::write(&path, serde_json::to_vec(&obj).unwrap()).unwrap();
        st.try_update(|c| c.bar_pinned = true).unwrap();
        let disk: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((disk["other_process"].as_str(), disk["bar_pinned"].as_bool(), disk["future_flag"]["a"][0].as_i64()),
                   (Some("x"), Some(true), Some(1)));

        // A change that couldn't be saved is written by the next save that can, also when that
        // one changes nothing more.
        let good = fs::read(&path).unwrap();
        fs::write(&path, "{torn").unwrap();
        assert!(st.try_update(|c| c.audio_muted = true).is_err());
        assert!(st.try_update(|c| c.audio_muted = true).is_err(), "still not saved");
        fs::write(&path, &good).unwrap();
        st.try_update(|c| c.audio_muted = true).unwrap();
        let disk: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((disk["audio_muted"].as_bool(), disk["other_process"].as_str()), (Some(true), Some("x")));

        // One that is undone when it can't be saved doesn't come back with the next save.
        fs::write(&path, "{torn").unwrap();
        assert!(st.update_or_undo(|c| c.allowed_peers = vec!["10.0.0.0/8".into()]).is_err());
        assert!(st.config.allowed_peers.is_empty(), "not used either");
        fs::write(&path, &good).unwrap();
        st.try_update(|c| c.natural_scrolling = !c.natural_scrolling).unwrap();
        let disk: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(disk["allowed_peers"].as_array().is_none_or(|a| a.is_empty()), "{disk}");
        assert!(!disk["natural_scrolling"].is_null());

        for bad in ["{torn", r#"{"version":99,"hud":false}"#] {
            fs::write(&path, bad).unwrap();
            let err = st.try_update(|c| c.hud = !c.hud).unwrap_err();
            assert!(err.to_string().contains("could not be safely updated"), "{bad}: {err}");
            assert_eq!(fs::read_to_string(&path).unwrap(), bad, "left as it was");
        }

        // Newer version at open: read-only for this process.
        let (mut ro, _) = Store::open(Some(dir.clone()));
        assert!(ro.read_only());
        let before = ro.config.clone();
        assert!(ro.pin_host("mac:7420", &[7; 32], "Mac").is_err());
        assert_eq!(ro.config, before, "a refused pin isn't kept in memory");
        ro.config.pinned_hosts.insert("mac:7420".into(), PinnedHost { key: "07".repeat(32), name: "Mac".into(), paired: "2026-12-01T00:00:00Z".into(), ..Default::default() });
        assert!(ro.forget_host("mac:7420").is_err(), "a removal that wasn't saved is reported");
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"version":99,"hud":false}"#);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_dir_resolution() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|p| p.0 == k).map(|p| p.1.to_string());
        assert_eq!(config_dir_from(env(&[("GLIDE_CONFIG_DIR", "/x"), ("APPDATA", "/a")])), Some(PathBuf::from("/x")));
        if cfg!(windows) {
            assert_eq!(config_dir_from(env(&[("APPDATA", "/a")])), Some(PathBuf::from("/a").join("Glide")));
        } else {
            assert_eq!(config_dir_from(env(&[("HOME", "/h")])), Some(PathBuf::from("/h/.config/glide")));
        }
    }

    #[test]
    fn where_a_computer_is_found_is_kept_with_its_pin() {
        let mut st = Store::default();
        st.config.pinned_hosts.insert("192.168.1.20:7420".into(), PinnedHost { key: "ab".repeat(32), name: "Mac".into(), ..Default::default() });
        // Files stay as they were for computers that never moved.
        assert!(!to_json(&st.config).contains("network_names") && !to_json(&st.config).contains("found_at"));
        let mut c = st.config.clone();
        let pin = c.pinned_hosts.get_mut("192.168.1.20:7420").unwrap();
        (pin.network_names, pin.found_at) = (vec!["mac.local".into()], Some("192.168.1.35:7420".into()));
        assert_eq!(parse(&to_json(&c)).config, c);
        // Another key than the pinned one, or no pin: nothing is kept.
        let before = st.config.clone();
        st.remember_place("192.168.1.20:7420", &[1; 32], vec!["x.local".into()], None);
        st.remember_place("192.168.1.21:7420", &[0xab; 32], vec!["x.local".into()], None);
        st.remember_host("192.168.1.20:7420", &[1; 32], Some(7421), Some("windows"));
        st.remember_host("192.168.1.21:7420", &[0xab; 32], Some(7421), Some("windows"));
        assert_eq!(st.config, before);
    }

    #[test]
    fn a_computers_port_and_system_are_kept_with_its_pin() {
        let mut st = Store::default();
        let (at, key) = ("192.168.1.20:7420", [0xab; 32]);
        st.config.pinned_hosts.insert(at.into(), PinnedHost { key: "ab".repeat(32), ..Default::default() });
        assert_eq!(st.config.dial_port(at), 7420, "paired before the port was kept: the only one it can be");
        st.remember_host(at, &key, Some(7421), None);
        st.remember_host(at, &key, None, Some("windows"));
        // A host that doesn't say what it is changes nothing.
        st.remember_host(at, &key, None, None);
        let pin = &parse(&to_json(&st.config)).config.pinned_hosts[at];
        assert_eq!((pin.port, pin.system.as_deref()), (Some(7421), Some("windows")));
        assert_eq!(st.config.dial_port(at), 7421);
    }

    #[test]
    fn a_saved_host_name_is_only_text() {
        let v = serde_json::json!({ "name": format!("Studio\u{1b}[2J\u{202e}\n{}", "x".repeat(500)), "key": "00", "paired": "" });
        let p: PinnedHost = serde_json::from_value(v).unwrap();
        assert!(p.name.starts_with("Studio[2Jxxx") && p.name.chars().count() == 128, "{:?}", p.name);
        assert_eq!(serde_json::from_str::<PinnedHost>("{}").unwrap(), PinnedHost::default());
        // Copied into the list of computers by those versions. Names people choose keep their emoji.
        let l = parse(&serde_json::json!({ "version": 1, "connections": [{ "id": "c1", "name": "Stu\u{1b}dio\n👨\u{200d}👩\u{200d}👧" }] }).to_string());
        assert_eq!(l.config.connections[0].name, "Studio👨\u{200d}👩\u{200d}👧");
    }

    #[test]
    fn pinned_hosts_roundtrip_and_validation() {
        let mut c = Config::default();
        let key = "ab".repeat(32);
        c.pinned_hosts.insert("192.168.50.4:7420".into(), PinnedHost { key: key.clone(), name: "Mac".into(), paired: "2026-11-06T13:00:00Z".into(), ..Default::default() });
        let back = parse(&to_json(&c));
        assert_eq!(back.config, c);
        assert_eq!(back.config.pinned_key("192.168.50.4:7420"), Some([0xab; 32]));
        assert_eq!(back.config.pinned_key("listen:7420"), None);
        // a malformed key is dropped (fail closed: treated as not paired), others survive
        let l = parse(r#"{"version":1,"hud":true,"pinned_hosts":{"a:1":{"key":"zz","name":"x"},"b:2":{"key":"cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"}}}"#);
        assert!(l.warning.as_deref().unwrap().contains("pinned_hosts"));
        assert_eq!(l.config.pinned_hosts.len(), 1);
        assert_eq!(l.config.pinned_key("b:2"), Some([0xcd; 32]));
        assert!(l.config.hud);
        // targets
        assert_eq!(pin_target(&TargetSpec::Connect("Mac.Local".into())), "mac.local:7420");
        assert_eq!(pin_target(&TargetSpec::Connect("192.168.50.4:7421".into())), "192.168.50.4:7421");
        assert_eq!(pin_target(&TargetSpec::Listen(7420)), "listen:7420");
        let both = TargetSpec::Both { host: "192.168.50.4".into(), port: 7420 };
        assert_eq!(pin_target(&both), "192.168.50.4:7420");
        assert_eq!(pin_fallback(&both).as_deref(), Some("listen:7420"));
        assert_eq!(pin_fallback(&TargetSpec::Connect("x".into())), None);
        // timestamps
        assert_eq!(rfc3339_utc(std::time::UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_793_970_309)), "2026-11-06T13:05:09Z");
        assert_eq!(rfc3339_utc(std::time::UNIX_EPOCH + std::time::Duration::from_secs(951_782_400)), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn target_precedence() {
        let mut c = Config::default();
        assert_eq!(resolve_target(None, None, false, &c), TargetSpec::Listen(7420));
        c.listen_port = 7500;
        assert_eq!(resolve_target(None, None, false, &c), TargetSpec::Listen(7500));
        c.host = Some("mac:7420".into());
        assert_eq!(resolve_target(None, None, false, &c), TargetSpec::Connect("mac:7420".into()));
        c.accept_incoming = true;
        assert_eq!(resolve_target(None, None, false, &c), TargetSpec::Both { host: "mac:7420".into(), port: 7500 });
        assert_eq!(resolve_target(None, None, true, &c), TargetSpec::Connect("mac:7420".into()));
        c.accept_incoming = false;
        assert_eq!(resolve_target(None, None, false, &c), TargetSpec::Connect("mac:7420".into()));
        assert_eq!(resolve_target(None, Some(7421), false, &c), TargetSpec::Listen(7421));
        assert_eq!(resolve_target(Some("other"), Some(7421), false, &c), TargetSpec::Both { host: "other".into(), port: 7421 });
        assert_eq!(resolve_target(Some("other"), None, true, &c), TargetSpec::Connect("other".into()));
    }

    #[test]
    fn pin_fallback_and_setup_state() {
        let mut c = Config::default();
        assert!(c.needs_setup());
        let (a, b) = ("ab".repeat(32), "cd".repeat(32));
        c.pinned_hosts.insert("listen:7420".into(), PinnedHost { key: a, name: "Mac".into(), paired: String::new(), ..Default::default() });
        assert!(!c.needs_setup());
        assert_eq!(c.pinned_key_or("192.168.50.4:7420", Some("listen:7420")), Some([0xab; 32]));
        assert_eq!(c.pin_entry("192.168.50.4:7420", Some("listen:7420")).unwrap().0, "listen:7420");
        assert_eq!(c.pinned_key_or("192.168.50.4:7420", None), None);
        c.pinned_hosts.insert("192.168.50.4:7420".into(), PinnedHost { key: b, name: "Mac".into(), paired: String::new(), ..Default::default() });
        assert_eq!(c.pinned_key_or("192.168.50.4:7420", Some("listen:7420")), Some([0xcd; 32]), "the address pin wins");
        let mut c = Config { host: Some(" ".into()), ..Config::default() };
        assert!(c.needs_setup());
        c.host = Some("mac".into());
        assert!(!c.needs_setup());
        // new keys round-trip and default sensibly in old files
        let l = parse(r#"{"version":1,"host":"mac"}"#);
        assert!(l.config.portable_exe.is_none());
        assert!(!l.config.accept_incoming, "an old file's reverse connect is reviewed once (reverse::review)");
        let c = Config { accept_incoming: false, portable_exe: Some("C:\\x\\glide-client.exe".into()), ..Config::default() };
        assert_eq!(parse(&to_json(&c)).config, c);
    }

    #[test]
    fn bitrate_preset_setting() {
        let mut c = Config::default();
        assert!(!to_json(&c).contains("bitrate_preset"));
        for preset in BitratePreset::ALL {
            c.bitrate_preset = preset;
            let loaded = parse(&to_json(&c));
            assert_eq!(loaded.config.bitrate_preset, preset);
            assert!(loaded.warning.is_none());
        }
        let loaded = parse(r#"{"version":1,"bitrate_preset":"turbo","hud":true}"#);
        assert_eq!(loaded.config.bitrate_preset, BitratePreset::Automatic);
        assert!(loaded.config.hud && loaded.warning.unwrap().contains("bitrate_preset"));
    }

    #[test]
    fn stream_resolution_setting() {
        let mut c = Config::default();
        assert_eq!(c.stream_resolution(), StreamResolution::Window);
        assert!(!to_json(&c).contains("stream_resolution"), "the default isn't written");
        c.set_stream_resolution(StreamResolution::Max1920);
        assert!(to_json(&c).contains(r#""stream_resolution": "1920""#));
        let back = parse(&to_json(&c));
        assert_eq!(back.config.stream_resolution(), StreamResolution::Max1920);
        assert!(!back.needs_save && back.warning.is_none());
        c.set_stream_resolution(StreamResolution::Window);
        assert_eq!(c.stream_resolution, None);
        // A config without it needs no rewrite; a bad value is reported and dropped.
        let plain = parse(&to_json(&Config::default()));
        assert!(!plain.needs_save);
        let l = parse(r#"{"version":1,"stream_resolution":"8k"}"#);
        assert!(l.warning.as_deref().unwrap().contains("stream_resolution"));
        assert_eq!(l.config.stream_resolution, None);
        assert!(!l.config.extra.contains_key("stream_resolution"));
        assert_eq!(parse(r#"{"version":1,"stream_resolution":" 2560 "}"#).config.stream_resolution.as_deref(), Some("2560"));
    }

    #[test]
    fn mode_precedence() {
        let mut c = Config::default();
        assert_eq!(resolve_mode(None, &c, true).0, Mode::Hybrid);
        assert_eq!(resolve_mode(None, &c, false).0, Mode::Fast);
        c.set_mode(Mode::Sharp);
        assert_eq!(resolve_mode(None, &c, true).0, Mode::Sharp);
        assert_eq!(resolve_mode(Some(Mode::Fast), &c, true).0, Mode::Fast);
        let (m, note) = resolve_mode(None, &c, false);
        assert_eq!(m, Mode::Fast);
        assert!(note.is_some());
    }

    fn mons() -> Vec<MonitorDesc> {
        vec![
            MonitorDesc { key: "A".into(), rect: Rect { l: 0, t: 0, r: 3840, b: 2160 }, work: Rect { l: 0, t: 0, r: 3840, b: 2112 } },
            MonitorDesc { key: "B".into(), rect: Rect { l: 3840, t: 0, r: 5760, b: 1080 }, work: Rect { l: 3840, t: 0, r: 5760, b: 1040 } },
        ]
    }

    #[test]
    fn placement_restore() {
        let ms = mons();
        let mut c = Config::default();
        assert_eq!(choose_placement(&c, &ms, Some(0)), None, "nothing saved");
        // windowed on A, fullscreen on B (last)
        assert!(record_placement(&mut c, &ms[0], Rect { l: 100, t: 100, r: 1700, b: 1000 }, false, false));
        assert!(record_placement(&mut c, &ms[1], Rect { l: 4000, t: 50, r: 5000, b: 650 }, false, true));
        assert!(!record_placement(&mut c, &ms[1], Rect { l: 4000, t: 50, r: 5000, b: 650 }, false, true), "unchanged");
        let p = choose_placement(&c, &ms, Some(0)).unwrap();
        assert_eq!(p, Placement { monitor: 1, rect: Rect { l: 4000, t: 50, r: 5000, b: 650 }, maximized: false, fullscreen: true });
        // monitor B unplugged → fall back to the cursor monitor's saved state
        let p = choose_placement(&c, &ms[..1], Some(0)).unwrap();
        assert_eq!(p.monitor, 0);
        assert_eq!(p.rect, Rect { l: 100, t: 100, r: 1700, b: 1000 });
        assert!(!p.fullscreen);
        // B moved to the left of A: relative position follows it
        let moved = vec![
            ms[0].clone(),
            MonitorDesc { key: "B".into(), rect: Rect { l: -1920, t: 0, r: 0, b: 1080 }, work: Rect { l: -1920, t: 0, r: 0, b: 1040 } },
        ];
        let p = choose_placement(&c, &moved, None).unwrap();
        assert_eq!(p.rect, Rect { l: -1760, t: 50, r: -760, b: 650 });
    }

    #[test]
    fn another_displays_window_fits_beside_the_others() {
        let work = Rect { l: 1920, t: 0, r: 3840, b: 1040 };
        let first = place_beside(work, 0, (1920, 1080), (16, 39));
        assert_eq!((first.w() - 16) * 9 / 16, first.h() - 39, "in the display's shape");
        assert_eq!((first.l - work.l, first.t - work.t), (work.r - first.r, work.b - first.b), "in the middle");
        assert!(first.h() > 700, "of a good size");
        let second = place_beside(work, 1, (1920, 1080), (16, 39));
        assert!(second.l > first.l && second.t > first.t, "both can be seen");
        // An upright one, many of them, and a monitor too small for any: never outside.
        for (work, n, display) in [(work, 0, (1080, 1920)), (work, 30, (3840, 2160)), (Rect { l: 0, t: 0, r: 300, b: 200 }, 2, (1920, 1080)), (work, 0, (0, 0))] {
            let r = place_beside(work, n, display, (16, 39));
            assert!(r.l >= work.l && r.t >= work.t && r.r <= work.r && r.b <= work.b, "{r:?}");
        }
    }

    #[test]
    fn fit_rect_clamps() {
        let work = Rect { l: 0, t: 0, r: 1920, b: 1040 };
        // fully inside: unchanged
        let r = Rect { l: 10, t: 10, r: 810, b: 610 };
        assert_eq!(fit_rect(r, work), r);
        // hanging off the right/bottom: moved in
        assert_eq!(fit_rect(Rect { l: 1500, t: 900, r: 2300, b: 1500 }, work), Rect { l: 1120, t: 440, r: 1920, b: 1040 });
        // bigger than the work area: shrunk
        assert_eq!(fit_rect(Rect { l: -50, t: -50, r: 3000, b: 2000 }, work), work);
        // degenerate saved size: minimum size
        assert_eq!(fit_rect(Rect { l: 0, t: 0, r: 5, b: 5 }, work), Rect { l: 0, t: 0, r: 320, b: 200 });
    }

    #[test]
    fn prefer_tailscale_defaults_true_and_roundtrips() {
        let def = parse("{}").config;
        assert!(def.prefer_tailscale);
        let off = parse(r#"{"prefer_tailscale":false,"host":"192.168.1.20"}"#).config;
        assert!(!off.prefer_tailscale);
        assert_eq!(off.host.as_deref(), Some("192.168.1.20"));
        let back = parse(&to_json(&off)).config;
        assert!(!back.prefer_tailscale);
    }
}

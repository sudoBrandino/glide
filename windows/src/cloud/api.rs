//! Glide Cloud wire formats (docs/ENTERPRISE.md §6–§9): request and response bodies of the device
//! API, hub frames, relay control frames, org settings, session permissions and the error
//! envelope. JSON, with unknown fields ignored (§6). Where a field is missing the most restrictive
//! value is assumed for permissions; settings fall back to the documented defaults (§7).
//!
//! Display strings from the cloud (names, emails, device and org names, error messages) are
//! cleaned of control and bidirectional-override characters as they are decoded (§6.7), so no UI
//! or tray text can be spoofed with them.

use serde::{Deserialize, Deserializer, Serialize};

// ------------------------------------------------------------------ display strings (§6.7)

/// Unicode `General_Category=Cf` (format characters, Unicode 15.1), as ranges. Among them: the
/// soft hyphen, zero-width space / non-joiner / joiner (U+200B–200D), the bidirectional marks,
/// embeddings, overrides and isolates (U+200E/200F, U+202A–202E, U+2066–2069, U+061C), the
/// invisible operators (U+2060–2064), the deprecated format controls (U+206A–206F), the BOM
/// (U+FEFF), interlinear annotation controls and the tag characters.
const FORMAT_CHARS: &[(u32, u32)] = &[
    (0x00AD, 0x00AD),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x180E, 0x180E),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x2064),
    (0x2066, 0x206F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0001, 0xE0001),
    (0xE0020, 0xE007F),
];

/// Other invisible characters that can disguise text: the line and paragraph separators
/// (`Zl`/`Zp`, U+2028/2029), the whole tag block (U+E0000–E007F), variation selectors
/// (U+FE00–FE0F, U+E0100–E01EF, and the Mongolian free variation selectors U+180B–180F), and
/// letters that render blank (combining grapheme joiner U+034F, Hangul fillers U+115F/1160,
/// U+3164, U+FFA0, braille blank U+2800, object replacement U+FFFC), so a visually empty name
/// still falls back to a placeholder. Same set as `CloudText.swift`.
const INVISIBLE_CHARS: &[(u32, u32)] = &[
    (0x034F, 0x034F),
    (0x115F, 0x1160),
    (0x180B, 0x180F),
    (0x2028, 0x2029),
    (0x2800, 0x2800),
    (0x3164, 0x3164),
    (0xFE00, 0xFE0F),
    (0xFFA0, 0xFFA0),
    (0xFFFC, 0xFFFC),
    (0xE0000, 0xE007F),
    (0xE0100, 0xE01EF),
];

/// Combining marks kept after one base character (the Mac's `CloudText.maxMarks`): the length
/// caps count characters, so a stack of marks ("zalgo") would make a short name very tall.
pub const MAX_MARKS: usize = 4;

/// The combining-mark blocks (diacritical marks and their extensions, Cyrillic, Hebrew and
/// Arabic marks, marks for symbols, half marks): what stacked-mark text uses.
const COMBINING_MARKS: &[(u32, u32)] = &[
    (0x0300, 0x036F),
    (0x0483, 0x0489),
    (0x0591, 0x05BD),
    (0x05BF, 0x05C7),
    (0x0610, 0x061A),
    (0x064B, 0x065F),
    (0x06D6, 0x06ED),
    (0x1AB0, 0x1AFF),
    (0x1DC0, 0x1DFF),
    (0x20D0, 0x20FF),
    (0xFE20, 0xFE2F),
];

fn in_ranges(c: char, ranges: &[(u32, u32)]) -> bool {
    let c = c as u32;
    ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&c))
}

/// A character that must never reach a label (§6.7): C0 and C1 controls and DEL (`Cc`), every
/// format character (`Cf`: bidirectional controls and marks, zero-width characters, BOM, soft
/// hyphen, tags…), line and paragraph separators, and variation selectors.
pub fn unsafe_display_char(c: char) -> bool {
    c.is_control() || in_ranges(c, FORMAT_CHARS) || in_ranges(c, INVISIBLE_CHARS)
}

/// `s` without the characters of `unsafe_display_char`, with each run of whitespace collapsed to
/// one space, trimmed, and at most `MAX_MARKS` combining marks after each character. Every
/// display string from the cloud goes through this.
pub fn clean_display(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    let mut marks = 0;
    for c in s.chars().filter(|&c| !unsafe_display_char(c)) {
        if in_ranges(c, COMBINING_MARKS) {
            marks += 1;
            if marks > MAX_MARKS {
                continue;
            }
        } else {
            marks = 0;
        }
        if c.is_whitespace() {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(c);
        }
    }
    out
}

/// `s` cut to at most `max` characters, the last one an ellipsis when it was longer (on a char
/// boundary, like `host::trust::display_name`).
pub fn truncate_display(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        s.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
    } else {
        s.to_string()
    }
}

/// Longest user name or email shown in a label.
pub const LABEL_PART_MAX: usize = 64;

/// An email cut to at most `max` characters without ever hiding its real domain: the whole
/// domain is kept and only the local part is shortened (`loc…@example.com`). A domain that alone
/// is too long keeps its end, the registrable part (`…@…company.example`). Without an `@` the
/// end is kept the same way (`…tail`).
pub fn truncate_email(e: &str, max: usize) -> String {
    let n = e.chars().count();
    if n <= max {
        return e.to_string();
    }
    let tail = |s: &str, keep: usize| -> String {
        let len = s.chars().count();
        s.chars().skip(len.saturating_sub(keep)).collect()
    };
    let Some((local, domain)) = e.rsplit_once('@') else {
        return format!("…{}", tail(e, max.saturating_sub(1)));
    };
    let domain_len = domain.chars().count();
    if domain_len + 2 <= max {
        // local part + "…" + "@" + domain
        let keep = max - 2 - domain_len;
        format!("{}…@{domain}", local.chars().take(keep).collect::<String>())
    } else {
        format!("…@…{}", tail(domain, max.saturating_sub(3)))
    }
}

/// serde: a display string, cleaned; `null` reads as empty.
fn de_display<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.map(|s| clean_display(&s)).unwrap_or_default())
}

/// Org, device and host names and tags are capped at this many characters (like the Mac).
pub const NAME_MAX: usize = 64;

/// serde: a name (org, device, host, viewer), cleaned and capped at `NAME_MAX`.
fn de_name<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(truncate_display(&de_display(d)?, NAME_MAX))
}

/// serde: an error message from the cloud, cleaned and capped at 200 (like the Mac).
fn de_message<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(truncate_display(&de_display(d)?, 200))
}

/// serde: a list of display strings (tags), cleaned, each capped at `NAME_MAX`, at most 32;
/// `null` reads as empty.
fn de_display_list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::<Vec<String>>::deserialize(d)?
        .unwrap_or_default()
        .iter()
        .map(|s| truncate_display(&clean_display(s), NAME_MAX))
        .filter(|s| !s.is_empty())
        .take(32)
        .collect())
}

// ------------------------------------------------------------------ errors

/// `{ "error": { "code": "host_offline", "message": "The host is not connected." } }`
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ErrorBody {
    pub code: String,
    #[serde(deserialize_with = "de_message")]
    pub message: String,
}

// ------------------------------------------------------------------ settings (§7)

/// Effective org settings for a device. A key the cloud leaves out takes its §7 default, except
/// `lan_mode` and `allow_local_pairing`: those stay off until the org says otherwise (fail closed,
/// docs/ENTERPRISE.md §6.7). `Default` is that base, used only when nothing is known yet.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub lan_mode: bool,
    pub allow_local_pairing: bool,
    pub owner_access: bool,
    pub user_session_hours: u32,
    pub session_max_minutes: u32,
    pub audit_file_names: bool,
    pub audit_retention_days: u32,
    pub min_app_version: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            lan_mode: false,
            allow_local_pairing: false,
            owner_access: true,
            user_session_hours: 12,
            session_max_minutes: 480,
            audit_file_names: true,
            audit_retention_days: 365,
            min_app_version: None,
        }
    }
}

/// Settings as the cloud sends them (`hello`, a hub `settings` frame, the `/v1/enroll` answer):
/// the keys it carries replace the current ones; a key it leaves out keeps its current value
/// (never the permissive §7 default: a partial or empty object must not turn LAN mode back on).
/// With nothing known yet, `Settings::default()` is the base (LAN mode and LAN pairing off).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(transparent)]
pub struct SettingsUpdate(pub serde_json::Map<String, serde_json::Value>);

impl SettingsUpdate {
    /// The update over `base`; an error when a key has the wrong type (the frame is ignored).
    pub fn apply(&self, base: Option<&Settings>) -> Result<Settings, serde_json::Error> {
        let mut v = serde_json::to_value(base.cloned().unwrap_or_default())?;
        if let serde_json::Value::Object(m) = &mut v {
            for (k, x) in &self.0 {
                m.insert(k.clone(), x.clone());
            }
        }
        serde_json::from_value(v)
    }
}

// ------------------------------------------------------------------ permissions (§6.3)

/// Direction of clipboard / file data, from the data's point of view (`to_host` = viewer → host).
/// An unknown value reads as `off`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Direction {
    #[serde(rename = "both")]
    Both,
    #[serde(rename = "to_host")]
    ToHost,
    #[serde(rename = "to_viewer")]
    ToViewer,
    #[default]
    #[serde(rename = "off", other)]
    Off,
}

impl Direction {
    pub fn to_host(self) -> bool {
        matches!(self, Direction::Both | Direction::ToHost)
    }
    pub fn to_viewer(self) -> bool {
        matches!(self, Direction::Both | Direction::ToViewer)
    }
    pub fn from_flags(to_host: bool, to_viewer: bool) -> Direction {
        match (to_host, to_viewer) {
            (true, true) => Direction::Both,
            (true, false) => Direction::ToHost,
            (false, true) => Direction::ToViewer,
            (false, false) => Direction::Off,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Direction::Both => "both",
            Direction::ToHost => "to_host",
            Direction::ToViewer => "to_viewer",
            Direction::Off => "off",
        }
    }
}

/// What a session allows. Missing fields are the most restrictive value.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Permissions {
    pub control: bool,
    pub clipboard: Direction,
    pub files: Direction,
    pub audio: bool,
    /// Security-key forwarding (docs/PROTOCOL.md §7). A grant without it allows none.
    #[serde(deserialize_with = "de_security_keys")]
    pub security_keys: SecurityKeyGrant,
}

/// `"security_keys": {"webauthn", "ctap", "agents", "smartcard"}` (SECURITY_KEYS.md §7.4). Each is
/// allowed only when it is `true`: a missing key, another type or a non-object means false.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SecurityKeyGrant {
    pub webauthn: bool,
    pub ctap: bool,
    pub agents: bool,
    pub smartcard: bool,
}

impl SecurityKeyGrant {
    /// The §7 kinds this grant allows (`smartcard` has none yet: PIV forwarding isn't specified).
    pub fn kinds(self) -> u32 {
        use crate::seckey::{kind_bit, SK_KIND_CTAP, SK_KIND_SSH_AGENT, SK_KIND_WEBAUTHN_PROXY};
        let mut k = 0;
        if self.agents {
            k |= kind_bit(SK_KIND_SSH_AGENT);
        }
        if self.webauthn {
            k |= kind_bit(SK_KIND_WEBAUTHN_PROXY);
        }
        if self.ctap {
            k |= kind_bit(SK_KIND_CTAP);
        }
        k
    }
}

/// serde: `security_keys`, leniently (default deny; never fails the whole grant).
fn de_security_keys<'de, D: Deserializer<'de>>(d: D) -> Result<SecurityKeyGrant, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let on = |k: &str| v.get(k).and_then(serde_json::Value::as_bool).unwrap_or(false);
    Ok(SecurityKeyGrant { webauthn: on("webauthn"), ctap: on("ctap"), agents: on("agents"), smartcard: on("smartcard") })
}

// ------------------------------------------------------------------ shared objects

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Org {
    pub id: String,
    #[serde(deserialize_with = "de_name")]
    pub slug: String,
    #[serde(deserialize_with = "de_name")]
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct User {
    pub id: String,
    #[serde(deserialize_with = "de_display")]
    pub email: String,
    #[serde(deserialize_with = "de_display")]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<String>>,
}

impl User {
    /// "Ada Lovelace (ada@example.com)", or just the email; "an organization user" without
    /// either. Cleaned with `clean_display` (§6.7); name and email are each cut to
    /// `LABEL_PART_MAX` characters (the name at its end, the email in its local part, so the
    /// domain shown is always the real one: `truncate_email`).
    pub fn label(&self) -> String {
        let (n, e) = self.parts(LABEL_PART_MAX, LABEL_PART_MAX);
        match (n.is_empty(), e.is_empty()) {
            (false, false) if n != e => format!("{n} ({e})"),
            (false, _) => n,
            (true, false) => e,
            (true, true) => "an organization user".into(),
        }
    }

    /// The cleaned name and email, capped at `name_max` / `email_max` characters (the email
    /// keeps its whole domain, `truncate_email`). Either may be empty.
    pub fn parts(&self, name_max: usize, email_max: usize) -> (String, String) {
        (truncate_display(&clean_display(&self.name), name_max), truncate_email(&clean_display(&self.email), email_max))
    }

    /// For local log files: the name and the user id, never the email address (the cloud's audit
    /// log has the full record; logs end up in bug reports).
    pub fn log_label(&self) -> String {
        let n = truncate_display(&clean_display(&self.name), LABEL_PART_MAX);
        let ok = !self.id.is_empty() && self.id.len() <= 64 && self.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        let id = if ok { self.id.as_str() } else { "" };
        match (n.is_empty(), id.is_empty()) {
            (false, false) => format!("{n} [{id}]"),
            (false, true) => n,
            (true, false) => format!("user [{id}]"),
            (true, true) => "an organization user".into(),
        }
    }
}

// ------------------------------------------------------------------ device API (§6.2)

/// What a secret field shows in `Debug` output (never the value; empty is told apart).
pub(crate) fn redacted(secret: &str) -> &'static str {
    if secret.is_empty() {
        "<empty>"
    } else {
        "<redacted>"
    }
}

/// `url` for `Debug` output: user information, query values and the fragment become
/// `<redacted>` (query names stay, so `?ticket=<redacted>` still says what was sent).
pub(crate) fn redact_url(url: &str) -> String {
    let (url, fragment) = match url.split_once('#') {
        Some((u, _)) => (u, "#<redacted>"),
        None => (url, ""),
    };
    let (base, query) = match url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (url, None),
    };
    let mut out = String::with_capacity(url.len() + fragment.len());
    let authority_start = base.find("://").map_or(0, |i| i + 3);
    let authority_end = base[authority_start..].find('/').map_or(base.len(), |i| authority_start + i);
    match base[authority_start..authority_end].rfind('@') {
        Some(at) => {
            out.push_str(&base[..authority_start]);
            out.push_str("<redacted>");
            out.push_str(&base[authority_start + at..]);
        }
        None => out.push_str(base),
    }
    if let Some(q) = query {
        out.push('?');
        for (i, pair) in q.split('&').enumerate() {
            if i > 0 {
                out.push('&');
            }
            match pair.split_once('=') {
                Some((name, value)) => {
                    out.push_str(name);
                    out.push('=');
                    out.push_str(redacted(value));
                }
                None => out.push_str(redacted(pair)),
            }
        }
    }
    out.push_str(fragment);
    out
}

/// Only the origin of `url` for `Debug` output and logs (`scheme://host[:port]`, user information
/// dropped), with `/<redacted>` standing for any path, query or fragment: for URLs that may carry
/// a secret anywhere after the origin (a verification URI can put the user code in its path).
/// Anything that doesn't start with `http(s)://` or `ws(s)://` and a plain host (a relative URL,
/// one whose only `://` is in its query, or an authority with odd characters) becomes
/// `<redacted>` as a whole: the text before a stray `://` can itself hold the secret.
pub(crate) fn redact_url_origin(url: &str) -> String {
    let scheme_end = match url.find(':') {
        Some(i) if url[i..].starts_with("://") => i,
        _ => return redacted(url).to_string(),
    };
    let scheme = &url[..scheme_end];
    // A fixed set, not any well-formed scheme: the "scheme" of a malformed URL can be the secret.
    let scheme_ok = ["https", "http", "wss", "ws"].iter().any(|k| scheme.eq_ignore_ascii_case(k));
    let start = scheme_end + 3;
    let end = url[start..].find(['/', '?', '#', '\\']).map_or(url.len(), |i| start + i);
    let host = url[start..end].rsplit('@').next().unwrap_or("");
    let host_ok = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'));
    if !scheme_ok || !host_ok {
        return redacted(url).to_string();
    }
    let rest = if end < url.len() { "/<redacted>" } else { "" };
    format!("{scheme}://{host}{rest}")
}

/// `POST /v1/enroll` (no bearer). `Debug` redacts the enrollment token.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct EnrollRequest {
    pub enrollment_token: String,
    /// "host" | "viewer"
    pub kind: String,
    /// 64 hex chars.
    pub public_key: String,
    pub name: String,
    /// "macos" | "windows"
    pub platform: String,
    pub os_version: String,
    pub app_version: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tags: Option<Vec<String>>,
    /// Proof of the device key (§5.1): the answer to `POST /v1/enroll/challenge`. Required to
    /// enroll a key that is already enrolled (`401 proof_required` without it); checked when sent.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub proof: Option<EnrollProof>,
}

/// `proof` on `POST /v1/enroll`: the challenge answered and the MAC (64 lowercase hex) only the
/// holder of the device's private key can compute (`cloud::enroll::proof_mac`). Single use.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct EnrollProof {
    pub challenge_id: String,
    pub mac: String,
}

/// `POST /v1/enroll/challenge` (no bearer). `Debug` redacts the enrollment token.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct EnrollChallengeRequest {
    pub enrollment_token: String,
    /// "host" | "viewer"
    pub kind: String,
    /// 64 hex chars.
    pub public_key: String,
}

impl std::fmt::Debug for EnrollChallengeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollChallengeRequest")
            .field("enrollment_token", &redacted(&self.enrollment_token))
            .field("kind", &self.kind)
            .field("public_key", &self.public_key)
            .finish()
    }
}

/// `201` from `POST /v1/enroll/challenge`: answer it within 120 s, once.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct EnrollChallenge {
    pub challenge_id: String,
    /// The server's ephemeral X25519 public key, 64 lowercase hex.
    pub server_public_key: String,
    /// RFC 3339; informational (the server judges expiry by its own clock).
    #[serde(default)]
    pub expires_at: String,
}

impl std::fmt::Debug for EnrollRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollRequest")
            .field("enrollment_token", &redacted(&self.enrollment_token))
            .field("kind", &self.kind)
            .field("public_key", &self.public_key)
            .field("name", &self.name)
            .field("platform", &self.platform)
            .field("os_version", &self.os_version)
            .field("app_version", &self.app_version)
            .field("tags", &self.tags)
            .field("proof", &self.proof)
            .finish()
    }
}

/// `Debug` redacts the device token.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct EnrollResponse {
    pub device_id: String,
    pub device_token: String,
    #[serde(default)]
    pub org: Org,
    /// Applied over what is known (nothing, for a first enrollment): see `SettingsUpdate`.
    #[serde(default)]
    pub settings: SettingsUpdate,
}

impl std::fmt::Debug for EnrollResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollResponse")
            .field("device_id", &self.device_id)
            .field("device_token", &redacted(&self.device_token))
            .field("org", &self.org)
            .field("settings", &self.settings)
            .finish()
    }
}

/// `GET /v1/device`. Its `settings` are not read: the hub's `hello` and `settings` frames are the
/// source (§6.7), so an answer racing a newer frame can't roll the settings back.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct DeviceInfo {
    pub device_id: String,
    pub kind: String,
    #[serde(deserialize_with = "de_name")]
    pub name: String,
    #[serde(deserialize_with = "de_display_list")]
    pub tags: Vec<String>,
    pub org: Org,
}

/// `POST /v1/device/heartbeat`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HeartbeatRequest {
    pub app_version: String,
    pub os_version: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
}

/// One client audit event (§9). `detail` depends on `type`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AuditEvent {
    #[serde(rename = "type")]
    pub kind: String,
    pub ts: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub detail: serde_json::Value,
}

/// `POST /v1/audit` (≤ 100 events).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AuditBatch {
    pub events: Vec<AuditEvent>,
}

/// `POST /v1/auth/device/start`. `Debug` redacts the device and user codes, and shows only the
/// origin of `verification_uri` and `verification_uri_complete` (either can carry the user code,
/// in its query or its path).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct DeviceStartResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    /// Optional: `verification_uri` is opened without it (§6.7 tolerant decoding).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    #[serde(default = "default_interval")]
    pub interval: u64,
    #[serde(default = "default_expires")]
    pub expires_in: u64,
}

impl std::fmt::Debug for DeviceStartResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceStartResponse")
            .field("device_code", &redacted(&self.device_code))
            .field("user_code", &redacted(&self.user_code))
            // Origin only, like the complete URI: `browser_uri` falls back to this one, and a
            // service may put the user code in its path.
            .field("verification_uri", &redact_url_origin(&self.verification_uri))
            .field("verification_uri_complete", &self.verification_uri_complete.as_deref().map(redact_url_origin))
            .field("interval", &self.interval)
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

impl DeviceStartResponse {
    /// The page to open: `verification_uri_complete`, else `verification_uri`.
    pub fn browser_uri(&self) -> &str {
        self.verification_uri_complete.as_deref().map(str::trim).filter(|u| !u.is_empty()).unwrap_or(&self.verification_uri)
    }
}

fn default_interval() -> u64 {
    5
}
fn default_expires() -> u64 {
    600
}

/// `POST /v1/auth/device/token`. `Debug` redacts the device code.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct DeviceTokenRequest {
    pub device_code: String,
}

impl std::fmt::Debug for DeviceTokenRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceTokenRequest").field("device_code", &redacted(&self.device_code)).finish()
    }
}

/// `Debug` redacts the user token.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct DeviceTokenResponse {
    pub user_token: String,
    pub expires_in: u64,
    #[serde(default)]
    pub user: User,
}

impl std::fmt::Debug for DeviceTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceTokenResponse")
            .field("user_token", &redacted(&self.user_token))
            .field("expires_in", &self.expires_in)
            .field("user", &self.user)
            .finish()
    }
}

/// `GET /v1/me`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct MeResponse {
    pub user: User,
    pub org: Org,
}

/// One entry of `GET /v1/hosts`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct HostEntry {
    pub id: String,
    #[serde(deserialize_with = "de_name")]
    pub name: String,
    #[serde(deserialize_with = "de_string")]
    pub platform: String,
    #[serde(deserialize_with = "de_display_list")]
    pub tags: Vec<String>,
    pub online: bool,
    pub last_seen: Option<String>,
    pub permissions: Permissions,
    /// "none" | "required"
    #[serde(deserialize_with = "de_string")]
    pub approval: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct HostsResponse {
    pub hosts: Vec<HostEntry>,
}

/// `POST /v1/sessions`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SessionRequest {
    pub host_id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub view_only: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SessionHost {
    #[serde(deserialize_with = "de_string")]
    pub id: String,
    #[serde(deserialize_with = "de_name")]
    pub name: String,
    #[serde(deserialize_with = "de_string")]
    pub public_key: String,
}

/// Security fields decode as empty when missing; `missing_security_field` names the first one
/// that is, and such a response is rejected (§6.7). `Debug` redacts the relay ticket.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SessionResponse {
    #[serde(deserialize_with = "de_string")]
    pub session_id: String,
    #[serde(deserialize_with = "de_string")]
    pub relay_url: String,
    #[serde(deserialize_with = "de_string")]
    pub ticket: String,
    pub host: SessionHost,
    pub permissions: Permissions,
    pub approval_required: bool,
    #[serde(deserialize_with = "de_string")]
    pub expires_at: String,
}

impl std::fmt::Debug for SessionResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionResponse")
            .field("session_id", &self.session_id)
            .field("relay_url", &redact_url(&self.relay_url))
            .field("ticket", &redacted(&self.ticket))
            .field("host", &self.host)
            .field("permissions", &self.permissions)
            .field("approval_required", &self.approval_required)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl SessionResponse {
    pub fn missing_security_field(&self) -> Option<&'static str> {
        [
            ("session_id", &self.session_id),
            ("relay_url", &self.relay_url),
            ("ticket", &self.ticket),
            ("host.public_key", &self.host.public_key),
            ("host.id", &self.host.id),
        ]
        .into_iter()
        .find(|(_, v)| v.trim().is_empty())
        .map(|(k, _)| k)
    }
}

/// serde: a string where `null` reads as empty, so the caller can handle it like a missing value.
fn de_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

/// serde: `null` reads as the default (e.g. the most restrictive permissions).
fn de_or_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

// ------------------------------------------------------------------ hub (§6.4)

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct OfferViewer {
    pub device_id: String,
    #[serde(deserialize_with = "de_name")]
    pub name: String,
    #[serde(deserialize_with = "de_string")]
    pub public_key: String,
}

/// A `session_offer`. The security fields (`session_id`, `viewer.public_key`, `relay_url`,
/// `ticket`) decode as empty when missing; the host declines such an offer with `policy` (§6.7).
/// `Debug` redacts the relay ticket (also inside a `ServerFrame::SessionOffer`).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
pub struct SessionOffer {
    #[serde(default, deserialize_with = "de_string")]
    pub session_id: String,
    #[serde(default, deserialize_with = "de_or_default")]
    pub viewer: OfferViewer,
    #[serde(default, deserialize_with = "de_or_default")]
    pub user: User,
    #[serde(default, deserialize_with = "de_or_default")]
    pub permissions: Permissions,
    /// "none" | "required"; anything else (or missing) is treated as "required".
    #[serde(default, deserialize_with = "de_string")]
    pub approval: String,
    #[serde(default, deserialize_with = "de_string")]
    pub relay_url: String,
    #[serde(default, deserialize_with = "de_string")]
    pub ticket: String,
    #[serde(default, deserialize_with = "de_string")]
    pub expires_at: String,
}

impl std::fmt::Debug for SessionOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionOffer")
            .field("session_id", &self.session_id)
            .field("viewer", &self.viewer)
            .field("user", &self.user)
            .field("permissions", &self.permissions)
            .field("approval", &self.approval)
            .field("relay_url", &redact_url(&self.relay_url))
            .field("ticket", &redacted(&self.ticket))
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl SessionOffer {
    pub fn approval_required(&self) -> bool {
        self.approval != "none"
    }

    /// The first security field the offer lacks (it is then declined with `policy`).
    pub fn missing_security_field(&self) -> Option<&'static str> {
        [("session_id", &self.session_id), ("viewer.public_key", &self.viewer.public_key), ("relay_url", &self.relay_url), ("ticket", &self.ticket)]
            .into_iter()
            .find(|(_, v)| v.trim().is_empty())
            .map(|(k, _)| k)
    }
}

/// The `session_id` of a `session_offer` frame that doesn't decode at all (a field of the wrong
/// type), so the host can still decline it with `policy` (§6.7).
pub fn undecodable_offer_session_id(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    if v.get("type")?.as_str()? != "session_offer" {
        return None;
    }
    v.get("session_id")?.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Server → device hub frames. Unknown types parse as `Unknown` (ignored).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    Hello {
        #[serde(default, deserialize_with = "de_string")]
        device_id: String,
        /// Applied over the current settings, like a `settings` frame.
        #[serde(default)]
        settings: SettingsUpdate,
        #[serde(default, deserialize_with = "de_string")]
        server_time: String,
    },
    SessionOffer(Box<SessionOffer>),
    SessionCancel {
        session_id: String,
        #[serde(default, deserialize_with = "de_string")]
        reason: String,
    },
    Settings {
        settings: SettingsUpdate,
    },
    Revoked {
        #[serde(default, deserialize_with = "de_display")]
        reason: String,
    },
    Ping {
        #[serde(default)]
        t: serde_json::Value,
    },
    #[serde(other)]
    Unknown,
}

/// Device → server hub frames.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeviceFrame {
    SessionAnswer {
        session_id: String,
        accept: bool,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        reason: Option<String>,
    },
    SessionState {
        session_id: String,
        /// "connected" | "ended"
        state: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        detail: Option<String>,
    },
    Pong {
        t: serde_json::Value,
    },
}

/// Why a host declines an offer (`session_answer.reason`).
pub mod decline {
    pub const DECLINED: &str = "declined";
    pub const BUSY: &str = "busy";
    pub const TIMEOUT: &str = "timeout";
    pub const POLICY: &str = "policy";
}

// ------------------------------------------------------------------ relay (§6.5)

/// Relay → client text frames.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayControl {
    Waiting,
    PeerJoined,
    PeerLeft,
    #[serde(other)]
    Unknown,
}

/// Relay close codes.
pub mod close {
    pub const NORMAL: u16 = 1000;
    pub const TICKET_INVALID: u16 = 4001;
    pub const PROTOCOL: u16 = 4002;
    pub const ENDED_BY_ADMIN: u16 = 4003;
    pub const PEER_DID_NOT_JOIN: u16 = 4004;
    pub const TIME_LIMIT: u16 = 4005;

    /// What the user is told when the relay closes a session with `code`.
    pub fn describe(code: u16) -> &'static str {
        match code {
            NORMAL => "the session ended",
            TICKET_INVALID => "the relay refused the session ticket",
            PROTOCOL => "the relay closed the session (protocol error)",
            ENDED_BY_ADMIN => "an administrator ended the session",
            PEER_DID_NOT_JOIN => "the other computer didn't join the session",
            TIME_LIMIT => "the session reached its time limit",
            _ => "the relay closed the session",
        }
    }
}

// ------------------------------------------------------------------ audit types (§9)

pub mod audit_type {
    pub const FILE_SENT: &str = "session.file_sent";
    pub const FILE_RECEIVED: &str = "session.file_received";
    pub const CLIPBOARD: &str = "session.clipboard";
    pub const LOCAL_END: &str = "session.local_end";
    pub const POWER: &str = "session.power";
    pub const PRIVACY_SCREEN: &str = "session.privacy_screen";
    pub const CLIENT_ERROR: &str = "client.error";
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn debug_redacts_tokens() {
        const ENROLL: &str = "enroll-secret-9f3a";
        const DEVICE: &str = "device-secret-77b1";
        const USER: &str = "user-secret-c2d4";
        let req = EnrollRequest {
            enrollment_token: ENROLL.into(),
            kind: "viewer".into(),
            public_key: "ab".repeat(32),
            name: "pc".into(),
            platform: "windows".into(),
            os_version: "11".into(),
            app_version: "1.0".into(),
            tags: Some(vec!["t".into()]),
            proof: None,
        };
        let resp = EnrollResponse { device_id: "dev_1".into(), device_token: DEVICE.into(), org: Org::default(), settings: SettingsUpdate::default() };
        let tok = DeviceTokenResponse { user_token: USER.into(), expires_in: 60, user: User::default() };
        // (type, field, secret, compact, pretty, a non-secret value that must stay visible).
        // Assertion messages name only the type, field and mode: never the secret or the output.
        let cases = [
            ("EnrollRequest", "enrollment_token", ENROLL, format!("{req:?}"), format!("{req:#?}"), "viewer"),
            ("EnrollResponse", "device_token", DEVICE, format!("{resp:?}"), format!("{resp:#?}"), "dev_1"),
            ("DeviceTokenResponse", "user_token", USER, format!("{tok:?}"), format!("{tok:#?}"), "60"),
        ];
        for (ty, field, secret, compact, pretty, visible) in &cases {
            for (mode, r) in [("{:?}", compact), ("{:#?}", pretty)] {
                assert!(!r.contains(secret), "{ty}.{field} is not redacted in {mode} output");
                assert!(r.contains("<redacted>"), "{ty}.{field} has no redaction marker in {mode} output");
                assert!(r.contains(visible), "{ty} {mode} output lost a non-secret field");
            }
        }
    }

    #[test]
    fn debug_redacts_device_codes_and_tickets() {
        const DEVICE_CODE: &str = "devcode-secret-4b6e";
        const USER_CODE: &str = "WXYZ-K7Q2";
        const TICKET: &str = "relay-ticket-secret-d01f";
        let start = DeviceStartResponse {
            device_code: DEVICE_CODE.into(),
            user_code: USER_CODE.into(),
            verification_uri: "https://c/auth/device".into(),
            verification_uri_complete: Some(format!("https://c/auth/device?user_code={USER_CODE}")),
            interval: 5,
            expires_in: 600,
        };
        let start_path = DeviceStartResponse { verification_uri_complete: Some(format!("https://c/auth/device/{USER_CODE}")), ..start.clone() };
        // No complete URI: `browser_uri` opens `verification_uri`, which here carries the code.
        let start_plain = DeviceStartResponse { verification_uri: format!("https://c/auth/device/{USER_CODE}"), verification_uri_complete: None, ..start.clone() };
        let poll = DeviceTokenRequest { device_code: DEVICE_CODE.into() };
        let session = SessionResponse {
            session_id: "ses_1".into(),
            relay_url: "wss://c/v1/relay/ses_1".into(),
            ticket: TICKET.into(),
            ..SessionResponse::default()
        };
        let offer = SessionOffer { session_id: "ses_2".into(), ticket: TICKET.into(), ..SessionOffer::default() };
        let frame = ServerFrame::SessionOffer(Box::new(offer.clone()));
        // (type, compact, pretty, secrets, a non-secret value that must stay visible).
        // Assertion messages name only the type and mode: never a secret or the output.
        let cases: [(&str, String, String, &[&str], &str); 7] = [
            ("DeviceStartResponse (code in query)", format!("{start:?}"), format!("{start:#?}"), &[DEVICE_CODE, USER_CODE], "https://c/<redacted>"),
            ("DeviceStartResponse (code in path)", format!("{start_path:?}"), format!("{start_path:#?}"), &[DEVICE_CODE, USER_CODE], "https://c/<redacted>"),
            ("DeviceStartResponse (code in verification_uri)", format!("{start_plain:?}"), format!("{start_plain:#?}"), &[DEVICE_CODE, USER_CODE], "https://c/<redacted>"),
            ("DeviceTokenRequest", format!("{poll:?}"), format!("{poll:#?}"), &[DEVICE_CODE], "device_code"),
            ("SessionResponse", format!("{session:?}"), format!("{session:#?}"), &[TICKET], "ses_1"),
            ("SessionOffer", format!("{offer:?}"), format!("{offer:#?}"), &[TICKET], "ses_2"),
            ("ServerFrame::SessionOffer", format!("{frame:?}"), format!("{frame:#?}"), &[TICKET], "ses_2"),
        ];
        for (ty, compact, pretty, secrets, visible) in &cases {
            for (mode, r) in [("{:?}", compact), ("{:#?}", pretty)] {
                for (i, secret) in secrets.iter().enumerate() {
                    assert!(!r.contains(secret), "{ty} leaks secret #{i} in {mode} output");
                }
                assert!(r.contains("<redacted>"), "{ty} has no redaction marker in {mode} output");
                assert!(r.contains(visible), "{ty} {mode} output lost a non-secret field");
            }
        }
    }

    #[test]
    fn redact_url_keeps_structure() {
        let cases = [
            ("https://c/v1/relay/ses_1?ticket=t.k&x=1#frag", "https://c/v1/relay/ses_1?ticket=<redacted>&x=<redacted>#<redacted>"),
            ("https://user:pw@c:8443/p?flag", "https://<redacted>@c:8443/p?<redacted>"),
            ("https://c/a?e=", "https://c/a?e=<empty>"),
            ("https://c/v1/device", "https://c/v1/device"),
            ("/v1/hosts?q=s", "/v1/hosts?q=<redacted>"),
        ];
        // Compared without printing: a regression must not put a fixture value in panic output.
        for (i, (url, want)) in cases.iter().enumerate() {
            assert!(redact_url(url) == *want, "redact_url case #{i}");
        }
    }

    #[test]
    fn redact_url_origin_keeps_only_the_origin() {
        let cases = [
            ("https://c/auth/device/WXYZ-K7Q2", "https://c/<redacted>"),
            ("https://c/auth/device?user_code=WXYZ-K7Q2", "https://c/<redacted>"),
            ("https://c:8443#WXYZ", "https://c:8443/<redacted>"),
            ("https://user:pw@c", "https://c"),
            ("https://c", "https://c"),
            ("c/WXYZ-K7Q2", "<redacted>"),
            ("", "<empty>"),
            // A relative URL whose only `://` is in its query: nothing before it is an origin.
            ("/auth/device/WXYZ-K7Q2?return=https://c/done", "<redacted>"),
            ("auth/WXYZ-K7Q2:https://c", "<redacted>"),
            ("WXYZ-K7Q2://c/x", "<redacted>"),
            ("HTTPS://c/WXYZ", "HTTPS://c/<redacted>"),
            // A malformed authority (control characters, a code in the "host") isn't echoed.
            ("https://c\u{1b}[2J\nfake/x", "<redacted>"),
            ("https://c WXYZ-K7Q2/x", "<redacted>"),
            ("https:///WXYZ-K7Q2", "<redacted>"),
            ("https://c\\WXYZ-K7Q2", "https://c/<redacted>"),
            ("https://[::1]:8443/WXYZ", "https://[::1]:8443/<redacted>"),
        ];
        for (i, (url, want)) in cases.iter().enumerate() {
            assert!(redact_url_origin(url) == *want, "redact_url_origin case #{i}");
        }
    }

    fn rt<T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug>(text: &str) -> T {
        let v: T = serde_json::from_str(text).expect("parses");
        let again: T = serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap();
        assert_eq!(v, again, "round trip");
        v
    }

    // Examples verbatim from docs/ENTERPRISE.md.

    #[test]
    fn error_envelope() {
        let e: ErrorEnvelope = rt(r#"{ "error": { "code": "host_offline", "message": "The host is not connected." } }"#);
        assert_eq!(e.error.code, "host_offline");
        assert_eq!(e.error.message, "The host is not connected.");
    }

    #[test]
    fn permissions_example() {
        let p: Permissions = rt(r#"{ "control": true, "clipboard": "both", "files": "both", "audio": true }"#);
        assert_eq!(p, Permissions { control: true, clipboard: Direction::Both, files: Direction::Both, audio: true, ..Default::default() });
        // From the §8 policy example.
        let p: Permissions = rt(r#"{ "control": true, "clipboard": "both", "files": "to_host", "audio": false }"#);
        assert_eq!((p.files, p.audio), (Direction::ToHost, false));
        // Missing fields and unknown directions are the most restrictive.
        let p: Permissions = serde_json::from_str(r#"{"clipboard":"sideways"}"#).unwrap();
        assert_eq!(p, Permissions::default());
        assert_eq!(p.clipboard, Direction::Off);
        assert!(!p.control && !p.audio);
        assert_eq!(serde_json::to_value(Direction::ToViewer).unwrap(), json!("to_viewer"));
        // security_keys (§6.3, SECURITY_KEYS.md §7.4): only `true` allows; anything else denies
        // without failing the grant.
        let p: Permissions = rt(r#"{ "control": true, "clipboard": "both", "files": "both", "audio": true,
            "security_keys": { "webauthn": false, "ctap": false, "agents": true, "smartcard": false } }"#);
        assert_eq!(p.security_keys, SecurityKeyGrant { agents: true, ..Default::default() });
        assert_eq!(p.security_keys.kinds(), crate::seckey::kind_bit(crate::seckey::SK_KIND_SSH_AGENT));
        for odd in [r#"true"#, r#""all""#, r#"null"#, r#"[1]"#, r#"{"agents":"yes","ctap":1}"#] {
            let p: Permissions = serde_json::from_str(&format!(r#"{{"control":true,"audio":true,"security_keys":{odd}}}"#)).unwrap();
            assert_eq!((p.security_keys, p.control, p.audio), (SecurityKeyGrant::default(), true, true), "{odd}");
        }
    }

    #[test]
    fn settings_example() {
        let s: Settings = rt(r#"{
  "lan_mode": true,
  "allow_local_pairing": true,
  "owner_access": true,
  "user_session_hours": 12,
  "session_max_minutes": 480,
  "audit_file_names": true,
  "audit_retention_days": 365,
  "min_app_version": null
}"#);
        assert_eq!(s, Settings { lan_mode: true, allow_local_pairing: true, ..Settings::default() });
        let s: Settings = serde_json::from_str(r#"{"lan_mode":true,"min_app_version":"0.4.0","extra":1}"#).unwrap();
        assert!(s.lan_mode && !s.allow_local_pairing, "a key left out: LAN pairing stays off");
        assert_eq!((s.owner_access, s.user_session_hours), (true, 12), "other keys: the §7 defaults");
        assert_eq!(s.min_app_version.as_deref(), Some("0.4.0"));
    }

    #[test]
    fn enroll_round_trip() {
        let req = EnrollRequest {
            enrollment_token: "enr_tok".into(),
            kind: "host".into(),
            public_key: "ab".repeat(32),
            name: "GAMING-PC".into(),
            platform: "windows".into(),
            os_version: "10.0.26100".into(),
            app_version: "0.3.1".into(),
            tags: None,
            proof: None,
        };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(
            v,
            json!({"enrollment_token":"enr_tok","kind":"host","public_key":"ab".repeat(32),"name":"GAMING-PC","platform":"windows","os_version":"10.0.26100","app_version":"0.3.1"})
        );
        // With a key proof (§5.1), and the challenge request and answer.
        let proved = EnrollRequest { proof: Some(EnrollProof { challenge_id: "chl_1".into(), mac: "cd".repeat(32) }), ..req.clone() };
        assert_eq!(serde_json::to_value(&proved).unwrap()["proof"], json!({"challenge_id":"chl_1","mac":"cd".repeat(32)}));
        let creq = EnrollChallengeRequest { enrollment_token: "enr_tok".into(), kind: "host".into(), public_key: "ab".repeat(32) };
        assert_eq!(serde_json::to_value(&creq).unwrap(), json!({"enrollment_token":"enr_tok","kind":"host","public_key":"ab".repeat(32)}));
        assert!(!format!("{creq:?}").contains("enr_tok"), "Debug redacts the enrollment token");
        let ch: EnrollChallenge = rt(r#"{"challenge_id":"chl_1","server_public_key":"ef","expires_at":"2026-12-13T00:02:00.000Z"}"#);
        assert_eq!((ch.challenge_id.as_str(), ch.server_public_key.as_str()), ("chl_1", "ef"));
        let r: EnrollResponse = rt(r#"{"device_id":"dev_01","device_token":"gd_x","org":{"id":"org_1","slug":"acme","name":"Acme"},"settings":{"lan_mode":false}}"#);
        let st = r.settings.apply(None).unwrap();
        assert_eq!((r.org.slug.as_str(), st.lan_mode, st.user_session_hours), ("acme", false, 12));
    }

    #[test]
    fn missing_settings_fail_closed() {
        // No `settings`, or an empty object, with nothing known: LAN mode and pairing stay off.
        let r: EnrollResponse = rt(r#"{"device_id":"dev_01","device_token":"gd_x"}"#);
        let st = r.settings.apply(None).unwrap();
        assert!(!st.lan_mode && !st.allow_local_pairing);
        let f: ServerFrame = serde_json::from_str(r#"{"type":"hello","device_id":"dev_1"}"#).unwrap();
        let ServerFrame::Hello { settings: u, .. } = f else { panic!() };
        let st = u.apply(None).unwrap();
        assert!(!st.lan_mode && !st.allow_local_pairing);
        // A partial hello over known settings: only the keys it carries change.
        let cur = Settings { lan_mode: true, allow_local_pairing: true, min_app_version: Some("0.4.0".into()), ..Settings::default() };
        let f: ServerFrame = serde_json::from_str(r#"{"type":"hello","settings":{"allow_local_pairing":false}}"#).unwrap();
        let ServerFrame::Hello { settings: u, .. } = f else { panic!() };
        let st = u.apply(Some(&cur)).unwrap();
        assert!(st.lan_mode && !st.allow_local_pairing);
        assert_eq!(st.min_app_version.as_deref(), Some("0.4.0"));
        // A hello without settings keeps what is known.
        assert_eq!(SettingsUpdate::default().apply(Some(&cur)).unwrap(), cur);
    }

    #[test]
    fn device_api_bodies() {
        let d: DeviceInfo = rt(r#"{"device_id":"dev_1","kind":"viewer","name":"PC","tags":["a"],"org":{"id":"org_1","slug":"s","name":"N"},"settings":{}}"#);
        assert_eq!(d.tags, vec!["a"]);
        let hb = serde_json::to_value(HeartbeatRequest { app_version: "0.3.1".into(), os_version: "10".into(), name: None }).unwrap();
        assert_eq!(hb, json!({"app_version":"0.3.1","os_version":"10"}));
        let ds: DeviceStartResponse = rt(r#"{"device_code":"dc","user_code":"ABCD-EFGH","verification_uri":"https://c/auth/device","verification_uri_complete":"https://c/auth/device?user_code=ABCD-EFGH","interval":5,"expires_in":600}"#);
        assert_eq!(ds.user_code, "ABCD-EFGH");
        let tok: DeviceTokenResponse = rt(r#"{"user_token":"gu_x","expires_in":43200,"user":{"id":"usr_1","email":"ada@example.com","name":"Ada"}}"#);
        assert_eq!(tok.user.label(), "Ada (ada@example.com)");
        let u = User { id: "usr_1".into(), email: "ada@example.com".into(), name: "Ada".into(), groups: None };
        assert_eq!(u.log_label(), "Ada [usr_1]", "logs: name and id, never the email");
        let u = User { id: "bad id!".into(), email: "ada@example.com".into(), name: String::new(), groups: None };
        assert_eq!(u.log_label(), "an organization user");
        let me: MeResponse = rt(r#"{"user":{"id":"usr_1","email":"a@b","name":"A","groups":["g"]},"org":{"id":"o","slug":"s","name":"Acme"}}"#);
        assert_eq!(me.user.groups.as_deref(), Some(&["g".to_string()][..]));
        let hosts: HostsResponse = rt(r#"{"hosts":[{"id":"dev_h","name":"Studio","platform":"macos","tags":["staff-macs"],"online":true,"last_seen":"2026-11-25T10:00:00Z","permissions":{"control":true,"clipboard":"both","files":"to_host","audio":false},"approval":"required"}]}"#);
        assert_eq!(hosts.hosts[0].permissions.files, Direction::ToHost);
        let sr = serde_json::to_value(SessionRequest { host_id: "dev_h".into(), view_only: None }).unwrap();
        assert_eq!(sr, json!({"host_id":"dev_h"}));
        let s: SessionResponse = rt(r#"{"session_id":"ses_1","relay_url":"wss://glide.example.com/v1/relay/ses_1","ticket":"a.b","host":{"id":"dev_h","name":"Studio","public_key":"00"},"permissions":{"control":false,"clipboard":"off","files":"off","audio":true},"approval_required":true,"expires_at":"2026-11-25T10:02:00Z"}"#);
        assert!(s.approval_required && !s.permissions.control);
        let batch = AuditBatch {
            events: vec![AuditEvent { kind: audit_type::LOCAL_END.into(), ts: "2026-11-25T10:00:00Z".into(), session_id: Some("ses_1".into()), detail: json!({"by":"viewer_user"}) }],
        };
        assert_eq!(
            serde_json::to_value(&batch).unwrap(),
            json!({"events":[{"type":"session.local_end","ts":"2026-11-25T10:00:00Z","session_id":"ses_1","detail":{"by":"viewer_user"}}]})
        );
    }

    #[test]
    fn null_session_and_host_metadata() {
        let session: SessionResponse = rt(r#"{"session_id":"ses_1","relay_url":"wss://c/v1/relay/ses_1","ticket":"t","host":{"id":"dev_h","public_key":"00"},"expires_at":null}"#);
        assert!(session.expires_at.is_empty());
        assert_eq!(session.missing_security_field(), None);

        let hosts: HostsResponse = rt(r#"{"hosts":[{"id":"dev_h","platform":null,"approval":null,"last_seen":null}]}"#);
        let host = &hosts.hosts[0];
        assert_eq!(host.id, "dev_h");
        assert!(host.platform.is_empty() && host.approval.is_empty());
        assert_eq!(host.last_seen, None);
    }

    #[test]
    fn null_hub_metadata() {
        let hello: ServerFrame = serde_json::from_str(r#"{"type":"hello","device_id":null,"settings":{"lan_mode":true},"server_time":null}"#).unwrap();
        assert!(matches!(hello, ServerFrame::Hello { device_id, settings, server_time }
            if device_id.is_empty() && settings.apply(None).unwrap().lan_mode && server_time.is_empty()));

        let cancel: ServerFrame = serde_json::from_str(r#"{"type":"session_cancel","session_id":"ses_1","reason":null}"#).unwrap();
        assert!(matches!(cancel, ServerFrame::SessionCancel { session_id, reason } if session_id == "ses_1" && reason.is_empty()));
    }

    #[test]
    fn hub_frames() {
        let f: ServerFrame = serde_json::from_str(r#"{"type":"hello","device_id":"dev_1","settings":{"lan_mode":false},"server_time":"2026-11-25T10:00:00Z"}"#).unwrap();
        assert!(matches!(f, ServerFrame::Hello { ref settings, .. } if !settings.apply(None).unwrap().lan_mode));
        let f: ServerFrame = serde_json::from_str(
            r#"{"type":"session_offer","session_id":"ses_1","viewer":{"device_id":"dev_v","name":"PC","public_key":"aa"},"user":{"id":"usr_1","email":"a@example.com","name":"A"},"permissions":{"control":true,"clipboard":"both","files":"both","audio":true},"approval":"required","relay_url":"wss://c/v1/relay/ses_1","ticket":"t.s","expires_at":"2026-11-25T10:02:00Z"}"#,
        )
        .unwrap();
        match f {
            ServerFrame::SessionOffer(o) => {
                assert!(o.approval_required());
                assert_eq!(o.viewer.device_id, "dev_v");
            }
            other => panic!("{other:?}"),
        }
        let f: ServerFrame = serde_json::from_str(r#"{"type":"session_cancel","session_id":"ses_1","reason":"timeout"}"#).unwrap();
        assert_eq!(f, ServerFrame::SessionCancel { session_id: "ses_1".into(), reason: "timeout".into() });
        let f: ServerFrame = serde_json::from_str(r#"{"type":"settings","settings":{"allow_local_pairing":false}}"#).unwrap();
        match f {
            ServerFrame::Settings { settings: u } => {
                let s = u.apply(None).unwrap();
                assert!(!s.allow_local_pairing && !s.lan_mode, "nothing known: LAN mode stays off (§6.7)");
                // A partial frame keeps the keys it leaves out (never the permissive defaults).
                let cur = Settings { lan_mode: false, min_app_version: Some("0.4.0".into()), ..Settings::default() };
                let s = u.apply(Some(&cur)).unwrap();
                assert!(!s.lan_mode && !s.allow_local_pairing && s.min_app_version.as_deref() == Some("0.4.0"));
            }
            other => panic!("{other:?}"),
        }
        let f: ServerFrame = serde_json::from_str(r#"{"type":"settings","settings":{"lan_mode":"yes"}}"#).unwrap();
        assert!(matches!(f, ServerFrame::Settings { settings: ref u } if u.apply(None).is_err()), "wrong type: frame ignored");
        let f: ServerFrame = serde_json::from_str(r#"{"type":"revoked","reason":"admin"}"#).unwrap();
        assert_eq!(f, ServerFrame::Revoked { reason: "admin".into() });
        let f: ServerFrame = serde_json::from_str(r#"{"type":"ping","t":1732530000000}"#).unwrap();
        assert_eq!(f, ServerFrame::Ping { t: json!(1732530000000u64) });
        let f: ServerFrame = serde_json::from_str(r#"{"type":"something_new","x":1}"#).unwrap();
        assert_eq!(f, ServerFrame::Unknown);
        // An offer with approval missing or unknown asks the user.
        let o: SessionOffer = serde_json::from_str(r#"{"session_id":"s","viewer":{},"relay_url":"u","ticket":"t"}"#).unwrap();
        assert!(o.approval_required());

        let out = |f: DeviceFrame| serde_json::to_value(f).unwrap();
        assert_eq!(out(DeviceFrame::SessionAnswer { session_id: "ses_1".into(), accept: true, reason: None }), json!({"type":"session_answer","session_id":"ses_1","accept":true}));
        assert_eq!(
            out(DeviceFrame::SessionAnswer { session_id: "ses_1".into(), accept: false, reason: Some(decline::BUSY.into()) }),
            json!({"type":"session_answer","session_id":"ses_1","accept":false,"reason":"busy"})
        );
        assert_eq!(out(DeviceFrame::SessionState { session_id: "ses_1".into(), state: "connected".into(), detail: None }), json!({"type":"session_state","session_id":"ses_1","state":"connected"}));
        assert_eq!(out(DeviceFrame::Pong { t: json!(5) }), json!({"type":"pong","t":5}));
    }

    #[test]
    fn relay_control() {
        assert_eq!(serde_json::from_str::<RelayControl>(r#"{"type":"waiting"}"#).unwrap(), RelayControl::Waiting);
        assert_eq!(serde_json::from_str::<RelayControl>(r#"{"type":"peer_joined"}"#).unwrap(), RelayControl::PeerJoined);
        assert_eq!(serde_json::from_str::<RelayControl>(r#"{"type":"peer_left"}"#).unwrap(), RelayControl::PeerLeft);
        assert_eq!(serde_json::from_str::<RelayControl>(r#"{"type":"later"}"#).unwrap(), RelayControl::Unknown);
        assert_eq!(close::describe(4005), "the session reached its time limit");
    }

    #[test]
    fn tolerant_decoding() {
        // verification_uri_complete is optional.
        let ds: DeviceStartResponse = rt(r#"{"device_code":"dc","user_code":"ABCD-EFGH","verification_uri":"https://c/auth/device","interval":5,"expires_in":600}"#);
        assert_eq!((ds.verification_uri_complete.clone(), ds.browser_uri()), (None, "https://c/auth/device"));
        let ds: DeviceStartResponse = serde_json::from_str(r#"{"device_code":"dc","user_code":"U","verification_uri":"https://c/a","verification_uri_complete":" "}"#).unwrap();
        assert_eq!(ds.browser_uri(), "https://c/a");
        let ds: DeviceStartResponse = serde_json::from_str(r#"{"device_code":"dc","user_code":"U","verification_uri":"https://c/a","verification_uri_complete":"https://c/a?user_code=U"}"#).unwrap();
        assert_eq!(ds.browser_uri(), "https://c/a?user_code=U");

        // An offer missing security fields still decodes (so it can be declined), and says which.
        let o: SessionOffer = serde_json::from_str(r#"{"session_id":"ses_1","viewer":{"device_id":"v","name":"PC","public_key":"aa"},"relay_url":"wss://c/v1/relay/ses_1","ticket":"t"}"#).unwrap();
        assert_eq!(o.missing_security_field(), None);
        assert_eq!(o.user.label(), "an organization user", "no user: shown generically");
        assert_eq!(o.permissions, Permissions::default(), "no permissions: most restrictive");
        assert!(o.approval_required(), "no approval: required");
        for (body, missing) in [
            (r#"{"session_id":"ses_1","viewer":{"name":"PC"},"relay_url":"u","ticket":"t"}"#, "viewer.public_key"),
            (r#"{"session_id":"ses_1","relay_url":"u","ticket":"t"}"#, "viewer.public_key"),
            (r#"{"session_id":"ses_1","viewer":{"public_key":"aa"},"ticket":"t"}"#, "relay_url"),
            (r#"{"session_id":"ses_1","viewer":{"public_key":"aa"},"relay_url":"u","ticket":null}"#, "ticket"),
            (r#"{"viewer":{"public_key":"aa"},"relay_url":"u","ticket":"t"}"#, "session_id"),
        ] {
            let o: SessionOffer = serde_json::from_str(body).unwrap_or_else(|e| panic!("{body}: {e}"));
            assert_eq!(o.missing_security_field(), Some(missing), "{body}");
        }
        let o: SessionOffer = serde_json::from_str(r#"{"session_id":"s","viewer":null,"user":null,"permissions":null,"approval":null,"relay_url":"u","ticket":"t"}"#).unwrap();
        assert_eq!((o.missing_security_field(), o.permissions, o.approval_required()), (Some("viewer.public_key"), Permissions::default(), true));
        // As a hub frame.
        let f: ServerFrame = serde_json::from_str(r#"{"type":"session_offer","session_id":"ses_2","viewer":{"name":"PC"}}"#).unwrap();
        assert!(matches!(f, ServerFrame::SessionOffer(ref o) if o.missing_security_field() == Some("viewer.public_key")));
        // A frame that doesn't decode at all still yields its session id.
        let bad = r#"{"type":"session_offer","session_id":"ses_3","ticket":7}"#;
        assert!(serde_json::from_str::<ServerFrame>(bad).is_err());
        assert_eq!(undecodable_offer_session_id(bad).as_deref(), Some("ses_3"));
        assert_eq!(undecodable_offer_session_id(r#"{"type":"session_offer","session_id":5}"#), None);
        assert_eq!(undecodable_offer_session_id(r#"{"type":"settings","session_id":"x"}"#), None);
        assert_eq!(undecodable_offer_session_id("nope"), None);

        // A session response missing a security field is rejected by the viewer.
        let s: SessionResponse = serde_json::from_str(r#"{"session_id":"ses_9","relay_url":"wss://c/v1/relay/ses_9","ticket":"tk","host":{"id":"h","name":"S"}}"#).unwrap();
        assert_eq!(s.missing_security_field(), Some("host.public_key"));
        assert_eq!(s.permissions, Permissions::default());
        let s: SessionResponse = serde_json::from_str(r#"{"session_id":"ses_9","relay_url":"wss://c/v1/relay/ses_9","ticket":"tk","host":{"id":null,"name":"S","public_key":"00"}}"#).unwrap();
        assert_eq!(s.missing_security_field(), Some("host.id"));
        let s: SessionResponse = serde_json::from_str(r#"{"session_id":"ses_9","relay_url":"wss://c/v1/relay/ses_9","ticket":"tk","host":{"name":"S","public_key":"00"}}"#).unwrap();
        assert_eq!(s.missing_security_field(), Some("host.id"));
        let s: SessionResponse = serde_json::from_str(r#"{"session_id":"ses_9"}"#).unwrap();
        assert_eq!(s.missing_security_field(), Some("relay_url"));
        let s: SessionResponse = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(s.missing_security_field(), Some("session_id"));
    }

    #[test]
    fn display_strings_are_cleaned() {
        // RLO / isolates / marks / C0 / C1 / DEL never reach a label.
        assert_eq!(clean_display("  Ada\u{202E}gnp.exe\u{202C} "), "Adagnp.exe");
        assert_eq!(clean_display("a\u{2066}b\u{2067}c\u{2068}d\u{2069}e\u{200E}f\u{200F}g\u{061C}h"), "abcdefgh");
        assert_eq!(clean_display("x\u{0}\u{7}\n\r\t\u{1b}[31my\u{7f}\u{85}\u{9b}z"), "x[31myz");
        assert_eq!(clean_display("Zoë 日本 😀"), "Zoë 日本 😀", "ordinary text is kept");
        let zalgo = format!("a{}b\u{0301}c", "\u{0301}\u{0489}\u{1DC0}".repeat(5));
        assert_eq!(clean_display(&zalgo), format!("a{}b\u{0301}c", "\u{0301}\u{0489}\u{1DC0}\u{0301}"), "at most 4 marks per character");
        assert_eq!(clean_display("e\u{0301}\u{0301}\u{0301}\u{0301}"), "e\u{0301}\u{0301}\u{0301}\u{0301}");
        for c in ['\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2069}', '\u{200E}', '\u{200F}', '\u{0}', '\u{1f}', '\u{80}', '\u{9f}'] {
            assert!(unsafe_display_char(c), "{:04x}", c as u32);
        }
        // Every format character, separators, tags and variation selectors too.
        for c in [
            '\u{AD}', '\u{600}', '\u{6DD}', '\u{70F}', '\u{180B}', '\u{180E}', '\u{200B}', '\u{200C}', '\u{200D}', '\u{2028}', '\u{2029}', '\u{2060}', '\u{2061}', '\u{2064}',
            '\u{206A}', '\u{206F}', '\u{FE00}', '\u{FE0F}', '\u{FEFF}', '\u{FFF9}', '\u{FFFB}', '\u{110BD}', '\u{13430}', '\u{1BCA0}', '\u{1D173}', '\u{E0000}', '\u{E0001}',
            '\u{E0020}', '\u{E0041}', '\u{E007F}', '\u{E0100}', '\u{E01EF}',
        ] {
            assert!(unsafe_display_char(c), "{:04x}", c as u32);
        }
        for c in ['a', ' ', 'é', '日', '😀', '\u{2065}', '\u{FE10}', '\u{E0080}', '\u{E01F0}', '\u{2027}', '\u{202F}', '\u{FFFD}'] {
            assert!(!unsafe_display_char(c), "{:04x}", c as u32);
        }
        // Letters that render blank: a visually empty name falls back to a placeholder.
        for c in ['\u{34F}', '\u{115F}', '\u{1160}', '\u{2800}', '\u{3164}', '\u{FFA0}', '\u{FFFC}'] {
            assert!(unsafe_display_char(c), "{:04x}", c as u32);
        }
        assert_eq!(clean_display("\u{3164}\u{2800}\u{FFA0}"), "");
        assert_eq!(clean_display("pay\u{200B}pal\u{FEFF}.com\u{AD}"), "paypal.com");
        assert_eq!(clean_display("ad\u{E0061}\u{E0064}min\u{FE0F}\u{E0100}"), "admin", "tags and variation selectors");
        assert_eq!(clean_display("Ada\u{2028}\u{2029}Lovelace"), "AdaLovelace", "separators are removed");
        // Whitespace runs collapse to one space; the ends are trimmed.
        assert_eq!(clean_display("  Ada \u{3000}\u{A0}  Lovelace\u{2003} "), "Ada Lovelace");
        assert_eq!(clean_display(" \u{200B} \u{2066} "), "");
        // Truncation on a char boundary with an ellipsis.
        assert_eq!(truncate_display("abcdef", 4), "abc…");
        assert_eq!(truncate_display("abcd", 4), "abcd");
        assert_eq!(truncate_display("日本語テキスト", 3), "日本…");

        let u: User = serde_json::from_str("{\"id\":\"usr_1\",\"email\":\"ada@example.com\\u202e\",\"name\":\"\\u202eecalevoL adA\\u0007\"}").unwrap();
        assert_eq!((u.name.as_str(), u.email.as_str()), ("ecalevoL adA", "ada@example.com"));
        assert_eq!(u.label(), "ecalevoL adA (ada@example.com)");
        // label() cleans even a User built by hand.
        let u = User { name: "\u{2067}Bo\u{2069}".into(), email: "\u{202d}".into(), ..Default::default() };
        assert_eq!(u.label(), "Bo");
        assert_eq!(User { name: "\u{202e}".into(), ..Default::default() }.label(), "an organization user");
        let u: User = serde_json::from_str(r#"{"id":"u","email":null,"name":null}"#).unwrap();
        assert_eq!(u.label(), "an organization user", "null display fields are empty");
        // Name and email are each capped at 64 characters.
        let long = User { name: "N".repeat(100), email: format!("{}@example.com", "e".repeat(80)), ..Default::default() };
        let l = long.label();
        assert_eq!(l, format!("{}… ({}…@example.com)", "N".repeat(63), "e".repeat(51)));
        // A long email never hides its real domain.
        let spoof = format!("it{}@yourcompany.com.evil.example", "x".repeat(60));
        let shown = User { email: spoof.clone(), ..Default::default() }.label();
        assert!(shown.ends_with("@yourcompany.com.evil.example"), "{shown}");
        assert_eq!(shown.chars().count(), LABEL_PART_MAX);
        assert_eq!(shown, format!("it{}…@yourcompany.com.evil.example", "x".repeat(32)));
        // The domain alone too long: its end (the registrable part) is kept.
        let long_domain = format!("it@{}.yourcompany.com.evil.example", "sub.".repeat(20));
        let shown = User { email: long_domain, ..Default::default() }.label();
        assert!(shown.starts_with("…@…") && shown.ends_with(".evil.example"), "{shown}");
        assert_eq!(shown.chars().count(), LABEL_PART_MAX);
        assert_eq!(truncate_email("it@yourcompany.com.evil.example", 20), "…@….com.evil.example");
        assert_eq!(truncate_email("ada@example.com", 64), "ada@example.com");
        assert_eq!(truncate_email("lovelace@example.com", 16), "lov…@example.com");
        assert_eq!(truncate_email("ab@example.com", 13), "…@example.com", "no room for the local part");
        assert_eq!(truncate_email("a@b@company.example", 16), "…@…mpany.example", "the last @ starts the domain");
        assert_eq!(truncate_email("no-at-sign-but-very-long", 10), "…very-long");
        assert_eq!(truncate_email("Zoë.日本@例え.テスト", 9), "Z…@例え.テスト", "char boundaries");
        let u: User = serde_json::from_str("{\"name\":\"Ada\\u200b\\u2028  Lovelace\",\"email\":\"ada\\ufeff@example.com\"}").unwrap();
        assert_eq!(u.label(), "Ada Lovelace (ada@example.com)");
        let d: DeviceInfo = serde_json::from_str("{\"name\":\"Front\\u00a0\\u00a0desk\\ufe0f\",\"tags\":[\"\\udb40\\udc01\"]}").unwrap();
        assert_eq!((d.name.as_str(), d.tags.len()), ("Front desk", 0), "tags-only tag is dropped");

        let d: DeviceInfo = serde_json::from_str("{\"name\":\"PC\\u202e1\",\"tags\":[\"lab\\u0000\",\"\\u2066\"],\"org\":{\"id\":\"o\",\"slug\":\"s\",\"name\":\"Acme\\u202e\"}}").unwrap();
        assert_eq!((d.name.as_str(), d.tags.clone(), d.org.name.as_str()), ("PC1", vec!["lab".to_string()], "Acme"));
        let h: HostsResponse = serde_json::from_str("{\"hosts\":[{\"id\":\"dev_h\",\"name\":\"Stu\\u202edio\"}]}").unwrap();
        assert_eq!(h.hosts[0].name, "Studio");
        let o: SessionOffer = serde_json::from_str("{\"session_id\":\"s\",\"viewer\":{\"name\":\"\\u202eCP\"},\"relay_url\":\"u\",\"ticket\":\"t\"}").unwrap();
        assert_eq!(o.viewer.name, "CP");
        let e: ErrorEnvelope = serde_json::from_str("{\"error\":{\"code\":\"x\",\"message\":\"bad\\u202e\\u001b[0m\"}}").unwrap();
        assert_eq!(e.error.message, "bad[0m");
        let f: ServerFrame = serde_json::from_str("{\"type\":\"revoked\",\"reason\":\"gone\\u202e\"}").unwrap();
        assert_eq!(f, ServerFrame::Revoked { reason: "gone".into() });
    }

    #[test]
    fn names_tags_and_messages_are_capped_like_the_mac() {
        let long = "n".repeat(100);
        let tags: Vec<String> = (0..40).map(|i| format!("t{i}")).collect();
        let h: HostEntry = serde_json::from_value(json!({"id":"dev_h","name": long, "tags": tags})).unwrap();
        assert_eq!(h.name.chars().count(), NAME_MAX);
        assert_eq!(h.tags.len(), 32);
        let e: ErrorEnvelope = serde_json::from_value(json!({"error":{"code":"x","message":"m".repeat(300)}})).unwrap();
        assert_eq!(e.error.message.chars().count(), 200);
        let o: Org = serde_json::from_value(json!({"id":"org_1","name": long})).unwrap();
        assert_eq!(o.name.chars().count(), NAME_MAX);
    }
}

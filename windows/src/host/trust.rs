//! Host-side trust state (docs/PROTOCOL.md §2.3–§2.4), UI-free: the host identity file, host.json
//! (paired viewers, port), the pairing window with its single pairing slot, and the two-party
//! confirmation. Mirrors `mac/Sources/GlideCore/Pairing.swift`.

use crate::handshake::fingerprint;
use crate::identity::Identity;
use crate::peer_identity::{self, PeerIdentity};
use crate::util::{hex, unhex};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CONFIG_FILE: &str = "host.json";
/// DPAPI-protected host key (Windows).
pub const IDENTITY_FILE_DPAPI: &str = "host-identity.dpapi";
/// Plain hex host key, mode 0600 (other OSes: tests and `--test-mode` only).
pub const IDENTITY_FILE_PLAIN: &str = "host-identity.key";
/// DPAPI extra entropy for the host key (distinct from the viewer's).
pub const IDENTITY_ENTROPY: &[u8] = b"glide windows host identity key v2";

/// How long "Pair New Mac…" / `--pair` keeps the pairing window open.
pub const PAIRING_WINDOW: Duration = Duration::from_secs(120);
/// How long one pairing may wait for both confirmations (then AuthResult 4).
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// Failed or declined pairings that close the pairing window (the user reopens it from the tray).
/// Without a limit, anyone on the LAN could keep claiming the slot (and raising the prompt) for
/// the whole window while the real Mac gets "busy".
pub const MAX_FAILED_PAIRINGS: u32 = 3;

/// `%APPDATA%\Glide` (or `GLIDE_CONFIG_DIR`). Elsewhere `$HOME/.config/glide`.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("GLIDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Glide"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").join("glide"))
    }
}

/// ISO 8601 UTC with seconds, e.g. `2026-11-15T22:00:00Z`.
pub fn iso8601(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil_from_days (H. Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem / 60) % 60, rem % 60)
}

/// Display name for a viewer: the cloud display rules (`cloud::api::clean_display`: control,
/// bidirectional, format and invisible characters removed, whitespace collapsed; the Mac uses
/// `CloudText` for the same), trimmed, at most 40 characters
/// (`truncate_display`). The name comes from an
/// unauthenticated peer and is shown in the pairing prompt, host.json and the tray.
pub fn display_name(raw: &str) -> String {
    let clean = crate::cloud::api::clean_display(raw);
    crate::cloud::api::truncate_display(if clean.is_empty() { "unnamed viewer" } else { &clean }, 40)
}

/// One viewer allowed to connect: host.json `"pairedViewers": [...]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedViewer {
    pub name: String,
    /// X25519 static public key, 64 hex chars.
    pub key: String,
    /// When it was paired (ISO 8601 UTC).
    pub paired: String,
}

impl PairedViewer {
    pub fn key_bytes(&self) -> Option<[u8; 32]> {
        key_from_hex(&self.key)
    }
    pub fn fingerprint(&self) -> String {
        self.key_bytes().map(|k| fingerprint(&k)).unwrap_or_else(|| "invalid key".into())
    }
}

/// A public key written as 64 hex digits.
pub fn key_from_hex(k: &str) -> Option<[u8; 32]> {
    let k = k.trim();
    if k.len() != 64 || !k.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    unhex(k).try_into().ok()
}

/// `%APPDATA%\Glide\host.json`. Unknown fields are kept when the file is rewritten.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostConfig {
    #[serde(default)]
    pub paired_viewers: Vec<PairedViewer>,
    /// TCP port to listen on (default 7421).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Address to bind (default all interfaces, `0.0.0.0` + `[::]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind: Option<String>,
    /// Name sent in ServerHello (default: the computer name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Prefer showing Tailscale addresses first (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_tailscale: Option<bool>,
    /// Bind only to Tailscale interface IPs (default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_only: Option<bool>,
    /// Windows: "Allow this computer to be controlled" (the Glide app starts the host agent while
    /// on). None = not chosen yet (the first app run decides, see `app_migrate`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_control: Option<bool>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl HostConfig {
    pub fn parse(text: &str) -> Result<HostConfig, String> {
        let mut config: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        config.prune_identities()?;
        Ok(config)
    }

    fn prune_identities(&mut self) -> Result<(), String> {
        peer_identity::prune(&mut self.extra, || self.paired_viewers.iter().filter_map(PairedViewer::key_bytes).collect()).map_err(|e| e.to_string())
    }

    /// Missing file = defaults; an unreadable or invalid file is an error (never overwritten).
    pub fn load(path: &Path) -> Result<HostConfig, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => HostConfig::parse(&t).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HostConfig::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Atomic write: a new, uniquely named temp file in the same folder (owner-only on Unix),
    /// synced, then renamed over `path` (retried while another process briefly has the file
    /// open on Windows). The temp file is removed on any failure; `path` is either the old file
    /// or the complete new one.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut config = self.clone();
        config.prune_identities()?;
        let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())? + "\n";
        replace_private(path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn is_paired(&self, key: &[u8; 32]) -> bool {
        self.paired_viewers.iter().any(|v| v.key_bytes().as_ref() == Some(key))
    }

    /// Adds or refreshes (same key → new name and date) a viewer.
    pub fn add(&mut self, name: &str, key: &[u8; 32], at: SystemTime) {
        peer_identity::remove(&mut self.extra, key);
        self.paired_viewers.retain(|v| v.key_bytes().as_ref() != Some(key));
        self.paired_viewers.push(PairedViewer { name: display_name(name), key: hex(key), paired: iso8601(at) });
    }

    /// Removes viewers whose name (case-insensitive) or key (hex, case-insensitive) is `what`.
    /// Returns the removed entries.
    pub fn remove(&mut self, what: &str) -> Vec<PairedViewer> {
        let w = what.trim();
        let hit = |v: &PairedViewer| v.key.eq_ignore_ascii_case(w) || v.name.to_lowercase() == w.to_lowercase();
        let removed: Vec<PairedViewer> = self.paired_viewers.iter().filter(|v| hit(v)).cloned().collect();
        self.paired_viewers.retain(|v| !hit(v));
        for key in removed.iter().filter_map(PairedViewer::key_bytes) {
            if !self.is_paired(&key) {
                peer_identity::remove(&mut self.extra, &key);
            }
        }
        removed
    }
}

/// Read fresh for an identity decision, bypassing TrustStore's last-good fallback.
pub fn peer_identity(path: &Path, key: &[u8; 32]) -> Result<Option<PeerIdentity>, String> {
    peer_identity::read(&HostConfig::load(path)?.extra, key).map_err(|e| e.to_string())
}

/// No wait on either the TrustStore mutex or another process.
#[cfg(test)]
pub fn try_learn_identity(path: &Path, key: &[u8; 32], public: &[u8; crate::mldsa::PUBLIC]) -> Result<bool, String> {
    peer_identity::try_learn(path, crate::own_key::Role::Host, *key, public).map_err(|e| e.to_string())
}

/// Writes and syncs `bytes` to a new file next to `path` with a unique name (never shared with
/// another writer, never an existing file), owner read/write only on Unix. Removed on failure.
pub(crate) fn write_new_private(path: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = path.with_extension(format!("json.tmp.{time}.{}.{id}", std::process::id()));
        let mut opts = std::fs::File::options();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = match opts.open(&name) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            r => r?,
        };
        let result = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = result {
            let _ = std::fs::remove_file(&name);
            return Err(e);
        }
        return Ok(name);
    }
}

/// Replaces `path` with `bytes` in one step, or leaves it as it is (`HostConfig::save`).
pub(crate) fn replace_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = write_new_private(path, bytes)?;
    retry_sharing(|| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Retries `op` a few times on a sharing violation or access denial (an antivirus scanner or
/// backup tool briefly holding host.json open on Windows).
fn retry_sharing<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for _ in 0..5 {
        match op() {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))) => {
                std::thread::sleep(Duration::from_millis(30));
            }
            r => return r,
        }
    }
    op()
}

/// The paired-viewer list, re-read from host.json on every query so `glide-host --unpair` from
/// another console takes effect for the next connection (and ends a running session, see the
/// session loop). `path` None = in memory (tests, `--test-mode` without a config folder).
pub struct TrustStore {
    path: Option<PathBuf>,
    mem: Mutex<HostConfig>,
}

impl TrustStore {
    pub fn new(path: Option<PathBuf>, initial: HostConfig) -> TrustStore {
        TrustStore { path, mem: Mutex::new(initial) }
    }

    /// host.json as it is now.
    pub fn current(&self) -> HostConfig {
        let mut g = self.mem.lock().unwrap();
        if let Some(p) = &self.path {
            match HostConfig::load(p) {
                Ok(c) => *g = c,
                Err(e) => crate::host::log(&format!("trust: keeping the last good config: {e}")),
            }
        }
        g.clone()
    }

    pub fn is_paired(&self, key: &[u8; 32]) -> bool {
        self.current().is_paired(key)
    }

    /// The name that this paired viewer had when the person here confirmed it. None: it isn't paired.
    pub fn name_of(&self, key: &[u8; 32]) -> Option<String> {
        self.current().paired_viewers.iter().find(|v| v.key_bytes().as_ref() == Some(key)).map(|v| display_name(&v.name))
    }

    pub fn list(&self) -> Vec<PairedViewer> {
        self.current().paired_viewers
    }

    /// Pins a viewer (and saves host.json).
    pub fn add(&self, name: &str, key: &[u8; 32]) -> Result<(), String> {
        self.update(|c| {
            c.add(name, key, SystemTime::now());
            ((), true)
        })
    }

    /// Unpairs viewers by name or key (and saves host.json); returns the removed entries.
    pub fn remove(&self, what: &str) -> Result<Vec<PairedViewer>, String> {
        self.update(|c| {
            let removed = c.remove(what);
            let changed = !removed.is_empty();
            (removed, changed)
        })
    }

    /// Read-modify-write of host.json under an interprocess lock (`host.json.lock`), so pairing
    /// here, the tray / console, and `glide-host --unpair` in another process never lose each
    /// other's changes. `f` returns (result, changed); the file is written only when changed. A
    /// host.json that can't be read is an error (never replaced with the last good copy).
    pub(super) fn update<T>(&self, f: impl FnOnce(&mut HostConfig) -> (T, bool)) -> Result<T, String> {
        let _lock = match &self.path {
            Some(p) => Some(lock_config(p)?),
            None => None,
        };
        let mut mem = self.mem.lock().unwrap();
        let mut c = match &self.path {
            Some(p) => HostConfig::load(p)?,
            None => mem.clone(),
        };
        let (r, changed) = f(&mut c);
        if changed {
            if let Some(p) = &self.path {
                c.save(p)?;
            }
        }
        *mem = c;
        Ok(r)
    }
}

/// Whether paired computers may look through the folders here: host.json `files.folders` (locked read-modify-write;
/// everything else is kept).
pub fn set_files_shown(path: &Path, on: bool) -> Result<(), String> {
    TrustStore::new(Some(path.to_path_buf()), HostConfig::default()).update(|c| {
        let f = c.extra.entry("files").or_insert_with(|| serde_json::json!({}));
        let Some(f) = f.as_object_mut() else { return (Err("“files” in host.json isn’t what Glide expects there".to_string()), false) };
        // Not written while it is what everybody has.
        let changed = if on { f.remove("folders").is_some() } else { f.insert("folders".into(), false.into()) != Some(false.into()) };
        (Ok(()), changed)
    })?
}

/// Sets `allowControl` in host.json (locked read-modify-write; everything else is kept).
pub fn set_allow_control(path: &Path, on: bool) -> Result<(), String> {
    TrustStore::new(Some(path.to_path_buf()), HostConfig::default()).update(|c| {
        let changed = c.allow_control != Some(on);
        c.allow_control = Some(on);
        ((), changed)
    })
}

/// Takes the exclusive interprocess lock that guards changes to `config` (a sidecar
/// `<config>.lock`: LockFileEx on Windows, flock elsewhere). Released when the file is dropped.
pub fn lock_config(config: &Path) -> Result<std::fs::File, String> {
    if let Some(d) = config.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let path = config.with_extension("json.lock");
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.lock().map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    Ok(f)
}

/// The two confirmations a pairing needs: the PC user (dialog) and the viewer (PairConfirm).
/// Either "no" ends it; both "yes" pairs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PairingVote {
    pub local: Option<bool>,
    pub viewer: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoteOutcome {
    Pending,
    Paired,
    DeclinedHere,
    DeclinedByViewer,
}

impl PairingVote {
    pub fn outcome(&self) -> VoteOutcome {
        match (self.local, self.viewer) {
            (Some(false), _) => VoteOutcome::DeclinedHere,
            (_, Some(false)) => VoteOutcome::DeclinedByViewer,
            (Some(true), Some(true)) => VoteOutcome::Paired,
            _ => VoteOutcome::Pending,
        }
    }
}

/// Replaced connections remembered by `PairingWindow::was_replaced` (more than one opening's cap).
const REPLACED_KEPT: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    Granted,
    /// Granted, taking the slot from an earlier connection of the same viewer key (it retried
    /// after its network dropped). The earlier one stops quietly at its next `holds` check; it
    /// isn't a rival, isn't charged and doesn't count as a failed pairing.
    Replaced,
    Closed,
    Busy,
}

/// The pairing window ("Pair New Mac…" / `--pair`, 2 minutes) and its single pairing slot.
#[derive(Default)]
pub struct PairingWindow {
    inner: Mutex<WindowState>,
}

#[derive(Default)]
struct WindowState {
    until: Option<Instant>,
    holder: Option<u64>,
    /// Bumped whenever the window closes (cancelled, contested, paired or out of tries). A
    /// pairing whose claim is from an older generation no longer holds the slot. Re-opening an
    /// open window doesn't bump it, so a pairing in progress carries on.
    generation: u64,
    holder_generation: u64,
    /// Who holds the slot (name, address, fingerprint), for the contention warning.
    holder_label: String,
    /// The holder's viewer key: the same key asking again replaces it (`Claim::Replaced`).
    holder_key: Option<[u8; 32]>,
    /// The most recent connections replaced that way (`was_replaced`; the last `REPLACED_KEPT`).
    replaced: std::collections::VecDeque<u64>,
    /// Replacements since the window was opened: at most `MAX_FAILED_PAIRINGS`, so one key
    /// can't re-raise the prompt without limit (each replacement isn't a failed pairing).
    replacements: u32,
    /// Failed pairings since the window was opened.
    failures: u32,
    /// Granted claims so far (never reset): each claim gets the next number, so a newer pairing
    /// (a retry replacing an older one) always has a larger `claim_seq`.
    claims: u64,
    holder_seq: u64,
}

impl WindowState {
    fn shut(&mut self) {
        self.until = None;
        self.generation += 1;
    }
}

impl PairingWindow {
    pub fn open(&self, now: Instant, duration: Duration) {
        let mut g = self.inner.lock().unwrap();
        g.until = Some(now + duration);
        g.failures = 0;
        g.replacements = 0;
    }
    /// Closes the window. A pairing in progress stops at its next check (`holds`).
    pub fn close(&self) {
        self.inner.lock().unwrap().shut();
    }
    pub fn is_open(&self, now: Instant) -> bool {
        self.remaining(now).is_some()
    }
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        let g = self.inner.lock().unwrap();
        g.until.filter(|u| now < *u).map(|u| u - now)
    }
    /// It is open, or somebody still pairs.
    pub fn in_use(&self, now: Instant) -> bool {
        let g = self.inner.lock().unwrap();
        g.until.is_some_and(|u| now < u) || (g.holder.is_some() && g.holder_generation == g.generation)
    }
    /// Connection `id` asks to pair. A second device asking while another one is pairing gets
    /// `Busy`, and the window closes: two devices pairing at once may be an attack (the first
    /// one may be an impostor that raced the real viewer), so both stop and the user opens
    /// pairing again.
    pub fn claim(&self, id: u64, now: Instant) -> Claim {
        self.claim_as(id, None, "", now).0
    }
    /// `claim`, remembering `label` (who is asking) and `key` (its viewer key, proven by the
    /// handshake) for the holder. On `Busy` also returns the label of the device that was
    /// pairing, so the warning can name both: two legitimate devices asking at once (the user's
    /// second PC) look the same as an attack. The holder's own key asking again is not a second
    /// device: it replaces the holder (`Claim::Replaced`, §2.4).
    pub fn claim_as(&self, id: u64, key: Option<&[u8; 32]>, label: &str, now: Instant) -> (Claim, Option<String>) {
        let mut g = self.inner.lock().unwrap();
        match g.until {
            Some(u) if now < u => {}
            _ => return (Claim::Closed, None),
        }
        // A holder from an earlier opening (closed since) is gone, not a rival.
        let current = g.holder.filter(|_| g.holder_generation == g.generation);
        let mut claim = Claim::Granted;
        if let Some(h) = current.filter(|h| *h != id) {
            if key.is_none() || g.holder_key.as_ref() != key || g.replacements >= MAX_FAILED_PAIRINGS {
                g.shut();
                return (Claim::Busy, Some(g.holder_label.clone()));
            }
            g.replacements += 1;
            if g.replaced.len() >= REPLACED_KEPT {
                g.replaced.pop_front();
            }
            g.replaced.push_back(h);
            claim = Claim::Replaced;
        }
        g.claims += 1;
        g.holder = Some(id);
        g.holder_seq = g.claims;
        g.holder_generation = g.generation;
        g.holder_label = label.to_string();
        g.holder_key = key.copied();
        (claim, None)
    }
    /// The claim number of connection `id`'s pairing (larger = newer), if it still holds the slot.
    /// Lets the confirmation prompt tell a newer pairing from a delayed older one.
    pub fn claim_seq(&self, id: u64) -> Option<u64> {
        let g = self.inner.lock().unwrap();
        (g.holder == Some(id) && g.holder_generation == g.generation).then_some(g.holder_seq)
    }
    /// Connection `id` is about to pin its viewer key: atomically checks that it still holds the
    /// slot of the opening it claimed (as `holds`) and, if so, gives up the slot and closes the
    /// window, under one lock. A cancel, a rival or a retry arriving afterwards finds the window
    /// closed instead of racing the pin. False = the slot was lost; pin nothing. The window stays
    /// closed even if saving the key then fails (the user opens pairing again).
    pub fn commit(&self, id: u64) -> bool {
        let mut g = self.inner.lock().unwrap();
        if g.holder != Some(id) || g.holder_generation != g.generation {
            return false;
        }
        g.holder = None;
        g.holder_key = None;
        g.shut();
        true
    }
    /// Connection `id` lost the slot to a newer connection of the same viewer (`Claim::Replaced`).
    pub fn was_replaced(&self, id: u64) -> bool {
        self.inner.lock().unwrap().replaced.contains(&id)
    }
    /// Connection `id` still holds the slot of the opening it claimed: the window wasn't
    /// closed or contested since. Expiry alone doesn't stop a pairing that started.
    pub fn holds(&self, id: u64) -> bool {
        let g = self.inner.lock().unwrap();
        g.holder == Some(id) && g.holder_generation == g.generation
    }
    /// Connection `id` finished pairing. Success closes the window (one viewer per opening); a
    /// failure leaves it open for another try, up to `MAX_FAILED_PAIRINGS`. Returns true when
    /// this release closed the window because of failures.
    pub fn release(&self, id: u64, paired: bool) -> bool {
        let mut g = self.inner.lock().unwrap();
        if g.holder != Some(id) {
            return false;
        }
        g.holder = None;
        if g.holder_generation != g.generation {
            return false; // stopped already; not a failure of the current opening
        }
        if paired {
            g.shut();
            return false;
        }
        g.failures += 1;
        if g.failures >= MAX_FAILED_PAIRINGS && g.until.is_some() {
            g.shut();
            return true;
        }
        false
    }
}

// ---------------------------------------------------------------- identity

pub fn identity_path(dir: &Path) -> PathBuf {
    dir.join(if cfg!(windows) { IDENTITY_FILE_DPAPI } else { IDENTITY_FILE_PLAIN })
}

#[cfg(windows)]
fn seal(secret: &[u8; 32]) -> Result<Vec<u8>, String> {
    crate::win::dpapi::protect(secret, IDENTITY_ENTROPY, "Glide host identity")
}
#[cfg(windows)]
fn unseal(blob: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
    crate::win::dpapi::unprotect(blob, IDENTITY_ENTROPY)
}
#[cfg(not(windows))]
fn seal(secret: &[u8; 32]) -> Result<Vec<u8>, String> {
    Ok((hex(secret) + "\n").into_bytes())
}
#[cfg(not(windows))]
fn unseal(blob: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
    let s = std::str::from_utf8(blob).map_err(|e| e.to_string())?.trim();
    if s.len() != 64 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("not a 64-hex-digit key".into());
    }
    Ok(zeroize::Zeroizing::new(unhex(s)))
}

/// The updater must not create a missing identity or enable session proofs.
#[cfg(any(windows, test))]
pub(crate) fn existing_public(dir: &Path) -> Option<[u8; 32]> {
    let blob = zeroize::Zeroizing::new(std::fs::read(identity_path(dir)).ok()?);
    Some(Identity::from_slice(&unseal(&blob).ok()?)?.public())
}

/// Load the host key from `dir`, creating it on first start. An existing file that can't be read
/// or decrypted is fatal: never silently replaced (every paired Mac would see a changed key).
/// Returns (identity, created).
pub fn load_or_create_identity(dir: &Path) -> Result<(Identity, bool), String> {
    let path = identity_path(dir);
    let load = |blob: Vec<u8>| -> Result<Identity, String> {
        let blob = zeroize::Zeroizing::new(blob);
        let raw = unseal(&blob).map_err(|e| format!("cannot read {}: {e} (delete it to make this computer a new, unpaired host)", path.display()))?;
        Identity::from_slice(&raw).ok_or_else(|| format!("{}: wrong key length", path.display()))
    };
    match std::fs::read(&path) {
        Ok(blob) => Ok((load(blob)?, false)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let id = Identity::generate();
            let blob = zeroize::Zeroizing::new(seal(&zeroize::Zeroizing::new(id.secret().to_bytes()))?);
            if crate::identity::publish(&path, &blob)? {
                return Ok((id, true));
            }
            // Another process published first: use its key (read once, never loop).
            let blob = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            Ok((load(blob)?, false))
        }
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("glide-host-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn iso8601_known_dates() {
        assert_eq!(iso8601(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(UNIX_EPOCH + Duration::from_secs(951_782_400)), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(UNIX_EPOCH + Duration::from_secs(1_794_780_000)), "2026-11-15T22:00:00Z");
    }

    #[test]
    fn the_switch_for_files_and_what_was_told_keep_the_rest() {
        let d = tmpdir("files-switch");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(CONFIG_FILE);
        std::fs::write(&p, r#"{"port": 7500, "files": {"receive": false}}"#).unwrap();
        let read = || serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&p).unwrap()).unwrap();
        set_files_shown(&p, false).unwrap();
        assert_eq!((&read()["files"], &read()["port"]), (&serde_json::json!({"receive": false, "folders": false}), &7500.into()));
        set_files_shown(&p, true).unwrap();
        assert_eq!(read()["files"], serde_json::json!({"receive": false}));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn display_names() {
        assert_eq!(display_name("  MacBook\u{7}  "), "MacBook");
        assert_eq!(display_name("\n"), "unnamed viewer");
        // Bidi overrides and isolates can't reorder the prompt or the fingerprint.
        assert_eq!(display_name("Ada\u{202E}cod.exe"), "Adacod.exe");
        assert_eq!(display_name("\u{2066}Mac\u{2069}\u{200B} Book"), "Mac Book");
        assert_eq!(display_name("\u{3164}\u{2800}"), "unnamed viewer", "visually blank");
        // Bidi overrides, isolates and zero-width characters can't disguise the name.
        assert_eq!(display_name("Mac\u{202E}koob\u{200B}\u{2066}\u{FEFF}"), "Mackoob");
        assert_eq!(display_name("\u{200F}\u{061C}"), "unnamed viewer");
        let long = "x".repeat(50);
        assert_eq!(display_name(&long).chars().count(), 40);
        assert!(display_name(&long).ends_with('…'));
    }

    #[test]
    fn config_roundtrip_keeps_unknown_fields() {
        let text = r#"{"pairedViewers":[{"name":"Mac","key":"0101010101010101010101010101010101010101010101010101010101010101","paired":"2026-11-15T22:00:00Z"}],"port":7500,"preferTailscale":false,"tailscaleOnly":true,"future":{"a":1}}"#;
        let mut c = HostConfig::parse(text).unwrap();
        assert_eq!(c.port, Some(7500));
        assert_eq!(c.prefer_tailscale, Some(false));
        assert_eq!(c.tailscale_only, Some(true));
        assert!(c.is_paired(&[1; 32]));
        assert!(!c.is_paired(&[2; 32]));
        c.add("Other\u{0}", &[2; 32], UNIX_EPOCH);
        c.add("Mac renamed", &[1; 32], UNIX_EPOCH);
        assert_eq!(c.paired_viewers.len(), 2);
        assert_eq!(c.paired_viewers[1].name, "Mac renamed");
        assert_eq!(c.paired_viewers[0].name, "Other");
        let back = HostConfig::parse(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert_eq!(back.extra["future"]["a"], 1);
        // remove by name (case-insensitive) and by key
        let mut d = back.clone();
        assert_eq!(d.remove("other").len(), 1);
        assert_eq!(d.remove(&"01".repeat(32).to_uppercase()).len(), 1);
        assert!(d.paired_viewers.is_empty());
        assert!(d.remove("nobody").is_empty());
        // an invalid key never matches
        let bad = PairedViewer { name: "x".into(), key: "zz".into(), paired: String::new() };
        assert_eq!(bad.key_bytes(), None);
        assert_eq!(bad.fingerprint(), "invalid key");
        assert!(HostConfig::parse("{").is_err());
        assert_eq!(HostConfig::parse("{}").unwrap(), HostConfig::default());
    }

    #[test]
    fn trust_store_persists_and_rereads() {
        let dir = tmpdir("trust");
        let path = dir.join(CONFIG_FILE);
        let t = TrustStore::new(Some(path.clone()), HostConfig::default());
        assert!(!t.is_paired(&[3; 32]));
        t.add("Mac", &[3; 32]).unwrap();
        assert!(t.is_paired(&[3; 32]));
        t.add("Other", &[4; 32]).unwrap();
        assert_eq!(t.remove("other").unwrap().len(), 1);
        assert!(!t.is_paired(&[4; 32]));
        // another process unpairs: the next query sees it
        let mut c = HostConfig::load(&path).unwrap();
        c.remove("mac");
        c.save(&path).unwrap();
        assert!(!t.is_paired(&[3; 32]));
        // a corrupt file is not overwritten by a query
        std::fs::write(&path, "{broken").unwrap();
        assert!(HostConfig::load(&path).is_err());
        assert!(!t.is_paired(&[3; 32]));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{broken");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Concurrent read-modify-writes from separate stores (as separate processes would be) on
    /// one host.json: none is lost, and a remove never brings back or drops another's entry.
    #[test]
    fn concurrent_updates_from_separate_stores_are_not_lost() {
        let dir = tmpdir("trust-race");
        let path = dir.join(CONFIG_FILE);
        TrustStore::new(Some(path.clone()), HostConfig::default()).add("victim", &[0xEE; 32]).unwrap();
        let mut hs = Vec::new();
        for t in 0..8u8 {
            let path = path.clone();
            hs.push(std::thread::spawn(move || {
                let store = TrustStore::new(Some(path), HostConfig::default());
                for i in 0..10u8 {
                    store.add(&format!("mac-{t}-{i}"), &[t * 16 + i + 1; 32]).unwrap();
                }
                if t == 0 {
                    store.remove("victim").unwrap();
                }
            }));
        }
        for h in hs {
            h.join().unwrap();
        }
        let c = HostConfig::load(&path).unwrap();
        assert_eq!(c.paired_viewers.len(), 80, "lost updates: {:?}", c.paired_viewers.iter().map(|v| &v.name).collect::<Vec<_>>());
        assert!(!c.is_paired(&[0xEE; 32]), "a removed key came back");
        // A corrupt host.json is refused, not replaced.
        std::fs::write(&path, "{broken").unwrap();
        assert!(TrustStore::new(Some(path.clone()), HostConfig::default()).add("x", &[1; 32]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{broken");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vote_outcomes() {
        let v = |l, r| PairingVote { local: l, viewer: r }.outcome();
        assert_eq!(v(None, None), VoteOutcome::Pending);
        assert_eq!(v(Some(true), None), VoteOutcome::Pending);
        assert_eq!(v(None, Some(true)), VoteOutcome::Pending);
        assert_eq!(v(Some(true), Some(true)), VoteOutcome::Paired);
        assert_eq!(v(Some(false), Some(true)), VoteOutcome::DeclinedHere);
        assert_eq!(v(None, Some(false)), VoteOutcome::DeclinedByViewer);
        assert_eq!(v(Some(false), Some(false)), VoteOutcome::DeclinedHere);
    }

    #[test]
    fn pairing_window_slot() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        assert_eq!(w.claim(1, t0), Claim::Closed);
        w.open(t0, PAIRING_WINDOW);
        assert!(w.is_open(t0));
        assert_eq!(w.claim(1, t0), Claim::Granted);
        assert_eq!(w.claim(1, t0), Claim::Granted, "same connection again");
        assert!(w.holds(1));
        w.release(1, false); // failed: stays open
        assert!(w.is_open(t0) && !w.holds(1));
        assert_eq!(w.claim(2, t0), Claim::Granted);
        w.release(3, true); // not the holder: no effect
        assert!(w.holds(2));
        w.release(2, true); // success closes it
        assert!(!w.is_open(t0));

        // A second device while one is pairing: busy, the window closes, the first one stops.
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim(1, t0), Claim::Granted);
        assert_eq!(w.claim(2, t0), Claim::Busy);
        assert!(!w.is_open(t0) && !w.holds(1), "contention stops the pairing in progress");
        assert_eq!(w.claim(2, t0), Claim::Closed);
        w.release(1, false);

        // Cancelling stops a pairing that already started; expiry doesn't.
        w.open(t0, Duration::from_secs(1));
        assert_eq!(w.claim(4, t0), Claim::Granted);
        assert!(w.holds(4) && !w.is_open(t0 + Duration::from_secs(2)), "expired, still held");
        w.close();
        assert!(!w.holds(4), "cancelled");
        w.release(4, false);

        // Failed pairings per opening are limited.
        w.open(t0, PAIRING_WINDOW);
        for id in 10..10 + MAX_FAILED_PAIRINGS as u64 {
            assert!(w.is_open(t0));
            assert_eq!(w.claim(id, t0), Claim::Granted);
            w.release(id, false);
        }
        assert!(!w.is_open(t0), "closed after {MAX_FAILED_PAIRINGS} failures");
        w.open(t0, PAIRING_WINDOW);
        assert!(w.is_open(t0), "re-opening resets the budget");
        w.open(t0, Duration::from_secs(1));
        assert!(!w.is_open(t0 + Duration::from_secs(2)));
        assert_eq!(w.claim(3, t0 + Duration::from_secs(2)), Claim::Closed);
        w.close();
        assert_eq!(w.remaining(t0), None);
    }

    /// A host that starts again after an update asks this first.
    #[test]
    fn a_pairing_uses_it_also_after_its_time() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        let late = t0 + PAIRING_WINDOW * 2;
        assert!(!w.in_use(t0));
        w.open(t0, PAIRING_WINDOW);
        assert!(w.in_use(t0) && !w.in_use(late));
        assert_eq!(w.claim(1, t0), Claim::Granted);
        assert!(w.in_use(late), "somebody still compares the code");
        w.release(1, true);
        w.close();
        assert!(!w.in_use(late));
    }

    #[test]
    fn a_stopped_pairing_does_not_contest_the_next_opening() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        // Opened, claimed, cancelled while the first device is still connected: the next
        // opening belongs to whoever asks next, and the stale holder can't fail it.
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim(1, t0), Claim::Granted);
        w.close();
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim(2, t0), Claim::Granted, "a stale holder is not a rival");
        assert!(w.is_open(t0) && w.holds(2) && !w.holds(1));
        assert!(!w.release(1, false), "stale release: no effect");
        assert!(w.holds(2));
        // The same after contention closed the window.
        w.release(2, false);
        assert_eq!(w.claim(3, t0), Claim::Granted);
        assert_eq!(w.claim(4, t0), Claim::Busy);
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim(5, t0), Claim::Granted);
        w.release(3, false);
        w.release(4, false);
        assert!(w.holds(5) && w.is_open(t0));
        // Stale releases never count against the new opening's failure budget.
        for id in [1, 2, 3] {
            assert!(!w.release(id, false));
        }
        assert!(w.is_open(t0));
    }

    #[test]
    fn contention_names_the_device_that_was_pairing() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim_as(1, Some(&[1; 32]), "“Laptop” at 10.0.0.5", t0), (Claim::Granted, None));
        assert_eq!(w.claim_as(2, Some(&[2; 32]), "“Desk” at 10.0.0.6", t0), (Claim::Busy, Some("“Laptop” at 10.0.0.5".into())));
    }

    #[test]
    fn the_same_key_replaces_its_own_stale_claim() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim_as(1, Some(&[1; 32]), "“Laptop”", t0).0, Claim::Granted);
        // The same viewer key on a new connection (a retry after a network drop): not a rival.
        assert_eq!(w.claim_as(2, Some(&[1; 32]), "“Laptop”", t0).0, Claim::Replaced);
        assert!(w.holds(2) && !w.holds(1) && w.was_replaced(1) && !w.was_replaced(2));
        assert_eq!(w.claim_as(5, Some(&[1; 32]), "“Laptop”", t0).0, Claim::Replaced);
        assert!(w.was_replaced(1) && w.was_replaced(2), "every replaced connection is remembered, not just the last");
        assert!(w.is_open(t0), "no contention");
        // The stale connection's release is not a failed pairing of this opening.
        for _ in 0..MAX_FAILED_PAIRINGS {
            assert!(!w.release(1, false));
        }
        assert!(w.holds(5) && w.is_open(t0));
        // Another key (or none) still contests.
        assert_eq!(w.claim_as(3, None, "?", t0).0, Claim::Busy);
        assert!(!w.is_open(t0) && !w.holds(5));
        // Replacements are capped per opening (else one key could re-raise the prompt forever).
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim_as(10, Some(&[1; 32]), "“Laptop”", t0).0, Claim::Granted);
        for id in 11..11 + MAX_FAILED_PAIRINGS as u64 {
            assert_eq!(w.claim_as(id, Some(&[1; 32]), "“Laptop”", t0).0, Claim::Replaced);
        }
        assert_eq!(w.claim_as(99, Some(&[1; 32]), "“Laptop”", t0).0, Claim::Busy);
        assert!(!w.is_open(t0));
    }

    #[test]
    fn commit_checks_and_closes_in_one_step() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        w.open(t0, PAIRING_WINDOW);
        let k1 = [1u8; 32];
        assert_eq!(w.claim_as(1, Some(&k1), "a", t0).0, Claim::Granted);
        assert!(!w.commit(2), "a non-holder can't commit");
        assert!(w.commit(1) && !w.is_open(t0) && !w.holds(1), "the holder commits; the window closes");
        assert!(!w.commit(1), "only once");
        assert_eq!(w.claim_as(2, Some(&k1), "a", t0).0, Claim::Closed, "a retry after the commit finds the window closed");
        assert_eq!(w.claim_as(3, Some(&[2; 32]), "b", t0).0, Claim::Closed, "so does a rival");
        // A failed save after the commit: the slot guard's release doesn't re-open anything.
        assert!(!w.release(1, false));
        assert!(!w.is_open(t0));
        // Cancelled, replaced or contested pairings can't commit.
        w.open(t0, PAIRING_WINDOW);
        w.claim_as(5, Some(&k1), "a", t0);
        w.close();
        assert!(!w.commit(5));
        w.open(t0, PAIRING_WINDOW);
        w.claim_as(6, Some(&k1), "a", t0);
        assert_eq!(w.claim_as(7, Some(&k1), "a", t0).0, Claim::Replaced);
        assert!(!w.commit(6) && w.commit(7));
        w.open(t0, PAIRING_WINDOW);
        w.claim_as(8, Some(&k1), "a", t0);
        assert_eq!(w.claim_as(9, Some(&[2; 32]), "b", t0).0, Claim::Busy);
        assert!(!w.commit(8) && !w.commit(9));
    }

    #[test]
    fn commit_racing_close_is_atomic() {
        for _ in 0..200 {
            let w = std::sync::Arc::new(PairingWindow::default());
            let t0 = Instant::now();
            w.open(t0, PAIRING_WINDOW);
            w.claim_as(1, Some(&[1; 32]), "a", t0);
            let w2 = w.clone();
            let closer = std::thread::spawn(move || w2.close());
            let committed = w.commit(1);
            closer.join().unwrap();
            assert!(!(committed && w.holds(1)));
            assert!(!w.commit(1) && !w.is_open(t0));
        }
    }

    #[test]
    fn claim_seq_orders_retries() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        w.open(t0, PAIRING_WINDOW);
        w.claim_as(1, Some(&[1; 32]), "a", t0);
        let s1 = w.claim_seq(1).unwrap();
        w.claim_as(2, Some(&[1; 32]), "a", t0);
        let s2 = w.claim_seq(2).unwrap();
        assert!(s2 > s1, "a retry has a larger claim number");
        assert_eq!(w.claim_seq(1), None, "the replaced claim no longer holds");
        w.close();
        assert_eq!(w.claim_seq(2), None);
        w.open(t0, PAIRING_WINDOW);
        w.claim_as(3, None, "c", t0);
        assert!(w.claim_seq(3).unwrap() > s2, "never reset by re-opening");
    }

    #[test]
    fn reopening_an_open_window_keeps_the_pairing_in_progress() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim(1, t0), Claim::Granted);
        w.open(t0 + Duration::from_secs(5), PAIRING_WINDOW); // "Pair New Mac…" again, or --pair twice
        assert!(w.holds(1), "re-opening doesn't stop it");
        assert_eq!(w.claim(2, t0 + Duration::from_secs(6)), Claim::Busy, "still contested by a second device");
        // Re-opening after the window expired, while the first pairing still confirms.
        w.open(t0, Duration::from_secs(1));
        assert_eq!(w.claim(7, t0), Claim::Granted);
        w.open(t0 + Duration::from_secs(2), PAIRING_WINDOW);
        assert!(w.holds(7));
        assert!(!w.release(7, true));
        assert!(!w.is_open(t0 + Duration::from_secs(3)), "success closes it");
    }

    #[test]
    fn repeated_failed_pairings_close_the_window() {
        let w = PairingWindow::default();
        let t0 = Instant::now();
        w.open(t0, PAIRING_WINDOW);
        for id in 1..MAX_FAILED_PAIRINGS as u64 {
            assert_eq!(w.claim(id, t0), Claim::Granted);
            assert!(!w.release(id, false), "failure {id} leaves it open");
        }
        assert_eq!(w.claim(99, t0), Claim::Granted);
        assert!(w.release(99, false), "the last allowed failure closes it");
        assert_eq!(w.claim(100, t0), Claim::Closed);
        // Reopening (tray) starts the count again.
        w.open(t0, PAIRING_WINDOW);
        assert_eq!(w.claim(101, t0), Claim::Granted);
        assert!(!w.release(101, false));
        assert!(w.is_open(t0));
    }

    #[test]
    fn save_is_atomic_private_and_leaves_no_temp_files() {
        let dir = tmpdir("save");
        let path = dir.join("host.json");
        let mut c = HostConfig::default();
        c.add("Mac", &[3; 32], SystemTime::now());
        c.save(&path).unwrap();
        c.add("Mac 2", &[4; 32], SystemTime::now());
        c.save(&path).unwrap();
        let back: HostConfig = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.paired_viewers.len(), 2);
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["host.json".to_string()], "no temp files left behind");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // A rename that can't happen (the target is a non-empty folder) fails and cleans up.
        let blocked = dir.join("blocked.json");
        std::fs::create_dir_all(blocked.join("x")).unwrap();
        assert!(c.save(&blocked).is_err());
        let left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".tmp.")).collect();
        assert!(left.is_empty(), "temp file removed after a failed rename: {left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_created_once_and_corrupt_is_fatal() {
        let dir = tmpdir("id");
        let (a, created) = load_or_create_identity(&dir).unwrap();
        assert!(created);
        let (b, created) = load_or_create_identity(&dir).unwrap();
        assert!(!created);
        assert_eq!(a.public(), b.public());
        std::fs::write(identity_path(&dir), b"garbage").unwrap();
        assert!(load_or_create_identity(&dir).is_err());
        assert_eq!(std::fs::read(identity_path(&dir)).unwrap(), b"garbage", "never replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

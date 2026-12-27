//! Enrollment state (docs/ENTERPRISE.md §11.3): `cloud-host.dpapi` / `cloud-viewer.dpapi` next to
//! the app's config, DPAPI-protected for the current user (like the identity key). Content:
//! `{"cloud_url", "org_id", "device_id", "device_token", "enrolled_at"}`, plus `user_token` and
//! `user_token_expires` on the viewer. This app also keeps the org name, the signed-in user and the
//! last settings it received there (display, and the LAN-mode decision at startup before the hub
//! has answered; settings from the cloud always replace them). After revocation the file holds
//! only `{cloud_url, revoked: true, settings}` (and the org name), §6.7.

use super::api::{Settings, User};
use crate::util::StopFlag;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

pub const HOST_FILE: &str = "cloud-host.dpapi";
pub const VIEWER_FILE: &str = "cloud-viewer.dpapi";
/// DPAPI extra entropy for enrollment files.
pub const ENTROPY: &[u8] = b"glide cloud enrollment v1";

/// An empty wiped-on-drop buffer with capacity for exactly the JSON of `e`. A first pass into a
/// counting writer (which keeps no bytes) gives the length.
fn exact_buffer<T: Serialize>(e: &T) -> Result<Zeroizing<Vec<u8>>, String> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut n = Count(0);
    serde_json::to_writer(&mut n, e).map_err(|e| e.to_string())?;
    Ok(Zeroizing::new(Vec::with_capacity(n.0)))
}

/// Serializes `e` into one buffer allocated at its exact size and wiped on drop. A plain
/// `serde_json::to_vec` grows by reallocation, and each freed earlier buffer would keep an
/// un-zeroized JSON prefix (with the device token) in the heap. The output is deterministic, so
/// the second pass never exceeds the counted length and the buffer never reallocates.
fn serialize_zeroizing<T: Serialize>(e: &T) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut out = exact_buffer(e)?;
    serde_json::to_writer(&mut *out, e).map_err(|e| e.to_string())?;
    Ok(out)
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Enrollment {
    pub cloud_url: String,
    pub org_id: String,
    pub device_id: String,
    pub device_token: String,
    pub enrolled_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_token: Option<String>,
    /// RFC 3339 UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_token_expires: Option<String>,
    // Local extensions (display / startup decisions only).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub org_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<User>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    /// The device's name and tags as the cloud knows them (`GET /v1/device` on each hub
    /// connection; an admin may rename or retag it).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub device_name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The device was revoked (§6.7): the record keeps only `cloud_url`, `settings` (still
    /// applied, across restarts, until the managed CloudURL is removed or changes) and the org
    /// name; the credentials are gone.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub revoked: bool,
}

impl Enrollment {
    /// What is kept after revocation: `{cloud_url, revoked: true, settings}` (and the org name,
    /// for the status line). No credentials.
    pub fn revoked_record(cloud_url: &str, settings: Option<Settings>, org_name: &str) -> Enrollment {
        Enrollment { cloud_url: cloud_url.into(), settings, org_name: org_name.into(), revoked: true, ..Default::default() }
    }

    /// A user token that hasn't expired at `now` (seconds since the Unix epoch).
    pub fn live_user_token(&self, now: i64) -> Option<&str> {
        let t = self.user_token.as_deref().filter(|t| !t.is_empty())?;
        let exp = self.user_token_expires.as_deref().and_then(crate::connections::parse_rfc3339)?;
        (now + 30 < exp).then_some(t)
    }

    pub fn clear_user(&mut self) {
        if let Some(t) = self.user_token.as_mut() {
            t.zeroize();
        }
        self.user_token = None;
        self.user_token_expires = None;
        self.user = None;
    }

    /// The device token looks like one (`gd_` + 43 base64url characters, §6.1).
    pub fn plausible(&self) -> bool {
        !self.revoked && !self.device_id.is_empty() && self.device_token.starts_with("gd_") && self.device_token.len() >= 10
    }

    /// This record may stand in for the cloud at `cloud_url` before it answers (its settings
    /// decide LAN mode at startup): it is for that CloudURL, and it is either a usable enrollment
    /// (`plausible`) or an explicit revocation record (§6.7). A record that merely decodes (no
    /// or a damaged device token, another CloudURL) never authorizes anything.
    pub fn usable_cache_for(&self, cloud_url: &str) -> bool {
        !cloud_url.is_empty() && self.cloud_url == cloud_url && (self.plausible() || self.revoked)
    }
}

impl std::fmt::Debug for Enrollment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let device_token = if self.device_token.is_empty() { "<empty>" } else { "<redacted>" };
        let user_token = match self.user_token.as_deref() {
            None => None,
            Some("") => Some("<empty>"),
            Some(_) => Some("<redacted>"),
        };
        f.debug_struct("Enrollment")
            .field("cloud_url", &self.cloud_url)
            .field("org_id", &self.org_id)
            .field("device_id", &self.device_id)
            .field("device_token", &device_token)
            .field("enrolled_at", &self.enrolled_at)
            .field("user_token", &user_token)
            .field("user_token_expires", &self.user_token_expires)
            .field("org_name", &self.org_name)
            .field("user", &self.user)
            .field("settings", &self.settings)
            .field("device_name", &self.device_name)
            .field("tags", &self.tags)
            .field("revoked", &self.revoked)
            .finish()
    }
}

impl Zeroize for Enrollment {
    fn zeroize(&mut self) {
        self.device_token.zeroize();
        if let Some(t) = self.user_token.as_mut() {
            t.zeroize();
        }
        self.user_token = None;
    }
}

/// Why the enrollment file couldn't be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// The file exists but can't be read now: retry.
    Unreadable(String),
    /// The file can't be decrypted or parsed: it will never load.
    Damaged(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Unreadable(e) | LoadError::Damaged(e) => write!(f, "{e}"),
        }
    }
}

/// Encrypts the file at rest (DPAPI on Windows; identity in tests).
pub trait Seal: Send + Sync {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String>;
    fn open(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, String>;
}

/// DPAPI, current user (Windows).
#[cfg(windows)]
pub struct Dpapi;

#[cfg(windows)]
impl Seal for Dpapi {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
        crate::win::dpapi::protect(plain, ENTROPY, "Glide Cloud enrollment")
    }
    fn open(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        crate::win::dpapi::unprotect(blob, ENTROPY)
    }
}

/// No encryption: tests, and non-Windows builds (file mode 0600).
pub struct Plain;

impl Seal for Plain {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
        Ok(plain.to_vec())
    }
    fn open(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        Ok(Zeroizing::new(blob.to_vec()))
    }
}

/// The platform's sealing (DPAPI on Windows).
pub fn platform_seal() -> Arc<dyn Seal> {
    #[cfg(windows)]
    {
        Arc::new(Dpapi)
    }
    #[cfg(not(windows))]
    {
        Arc::new(Plain)
    }
}

/// Serializes enrollment saves and deletes within the process (see `Store::save`); the file lock
/// (`Store::lock`) does the same between processes.
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A transaction on the enrollment file: this process's `WRITE_LOCK` and an exclusive OS lock on
/// the file's `.lock` companion (`LockFileEx` on Windows, `flock` elsewhere), held from the load
/// through the change to the atomic replacement or deletion. The viewer's session processes
/// and the app share one enrollment file, so a process-local mutex alone lets one process save
/// a stale copy over another's newer settings or sign-out. The companion is never deleted: the
/// enrollment file itself is replaced by rename, so a lock on it would guard the old inode.
struct Txn<'a> {
    _file: std::fs::File,
    _process: std::sync::MutexGuard<'a, ()>,
}

/// Held while enrolling (`Store::enroll_lock`); dropping it releases the OS lock.
pub struct EnrollLock {
    _file: std::fs::File,
}

/// Opens (creating it 0600, and its directory) and exclusively locks a lock companion file
/// (`LockFileEx` on Windows, `flock` elsewhere): blocks until no other handle holds it. The file is
/// never deleted.
fn lock_file(path: &Path) -> Result<std::fs::File, String> {
    let file = open_lock_file(path)?;
    file.lock().map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    Ok(file)
}

/// Opens (creating it 0600, and its directory) a lock companion file, without locking it.
fn open_lock_file(path: &Path) -> Result<std::fs::File, String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))
}

/// How often a waiter for the enrollment lock looks again (it wakes at once on `stop`).
const ENROLL_LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Clone)]
pub struct Store {
    pub path: PathBuf,
    seal: Arc<dyn Seal>,
}

impl Store {
    pub fn new(dir: &Path, file: &str, seal: Arc<dyn Seal>) -> Store {
        Store { path: dir.join(file), seal }
    }

    /// The companion file whose OS lock serializes transactions between processes.
    pub fn lock_path(&self) -> PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".lock");
        PathBuf::from(p)
    }

    /// The companion file whose OS lock serializes first-time enrollments between processes
    /// (`Store::enroll_lock`).
    pub fn enroll_lock_path(&self) -> PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".enroll.lock");
        PathBuf::from(p)
    }

    /// Starts a transaction (`Txn`): blocks until no other thread or process holds one.
    fn lock(&self) -> Result<Txn<'static>, String> {
        let process = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let file = lock_file(&self.lock_path())?;
        Ok(Txn { _file: file, _process: process })
    }

    /// Serializes enrollment (challenge, `/v1/enroll`, save) across threads and processes, so two
    /// session processes enrolling at once don't both call the cloud and the slower one save its
    /// device token over the newer one. Held across the network call, so it is its own file, never
    /// the transaction's `.lock`: take it before any transaction (`.enroll.lock`, then `.lock`),
    /// never inside one. Released when the returned guard is dropped.
    ///
    /// Waits for another holder (whose network call can take the client's whole timeout) only
    /// until `stop`: Ok(None) when it was stopped first, so quitting is never held up by another
    /// process's enrollment.
    pub fn enroll_lock(&self, stop: &StopFlag) -> Result<Option<EnrollLock>, String> {
        let path = self.enroll_lock_path();
        let file = open_lock_file(&path)?;
        loop {
            if stop.is_stopped() {
                return Ok(None);
            }
            match file.try_lock() {
                Ok(()) => return Ok(Some(EnrollLock { _file: file })),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if !stop.sleep(ENROLL_LOCK_POLL) {
                        return Ok(None);
                    }
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(format!("cannot lock {}: {e}", path.display())),
            }
        }
    }

    /// Ok(None) = not enrolled. Err = the file exists but can't be read (kept, not replaced).
    pub fn load(&self) -> Result<Option<Enrollment>, String> {
        self.load_checked().map_err(|e| e.to_string())
    }

    /// `load`, telling a file that can't be read right now (sharing violation, antivirus,
    /// permissions: try again later) from one that will never decode (DPAPI can't open it, or
    /// the JSON is damaged: enroll again). Readers take no lock: the file is only ever replaced
    /// whole (rename), so a read sees the old or the new record.
    pub fn load_checked(&self) -> Result<Option<Enrollment>, LoadError> {
        let blob = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(LoadError::Unreadable(format!("cannot read {}: {e}", self.path.display()))),
        };
        let plain: Zeroizing<Vec<u8>> = self.seal.open(&blob).map_err(|e| LoadError::Damaged(format!("cannot decrypt {}: {e}", self.path.display())))?;
        let e: Enrollment = serde_json::from_slice(&plain).map_err(|e| LoadError::Damaged(format!("{} is damaged: {e}", self.path.display())))?;
        Ok(Some(e))
    }

    /// The stored record for `cloud_url` if it may stand in for the cloud
    /// (`Enrollment::usable_cache_for`): a usable enrollment or a revocation record. The one
    /// check every startup path uses (the viewer agent, the host agent, `--bench`, the app's
    /// listener, CLI listings) before trusting cached settings.
    pub fn cached_for(&self, cloud_url: &str) -> Option<Enrollment> {
        let e = Zeroizing::new(self.load().ok().flatten()?);
        e.usable_cache_for(cloud_url).then(|| (*e).clone())
    }

    /// The org settings cached for `cloud_url` (`cached_for`), without the credentials.
    pub fn cached_settings_for(&self, cloud_url: &str) -> Option<Settings> {
        self.cached_for(cloud_url).map(Zeroizing::new).and_then(|e| e.settings.clone())
    }

    /// Atomic write (temp file + rename) in a transaction (`Txn`: one at a time across threads
    /// and processes), and each save writes its own temporary file, so concurrent saves can't
    /// damage the sealed file.
    pub fn save(&self, e: &Enrollment) -> Result<(), String> {
        let _t = self.lock()?;
        self.save_locked(e)
    }

    /// Changes some fields of the stored enrollment as one transaction (load, `change`, save,
    /// all under the lock of every thread and process), so concurrent updates of different
    /// fields (settings from the hub, the device refresh, sign-in, another session's sign-out)
    /// never undo each other. `change` returns false to leave the file as it is. Ok(false) when
    /// nothing was stored or nothing changed.
    pub fn update(&self, change: impl FnOnce(&mut Enrollment) -> bool) -> Result<bool, String> {
        let _t = self.lock()?;
        let Some(e) = self.load()? else { return Ok(false) };
        let mut e = Zeroizing::new(e);
        if !change(&mut e) {
            return Ok(false);
        }
        self.save_locked(&e)?;
        Ok(true)
    }

    fn save_locked(&self, e: &Enrollment) -> Result<(), String> {
        let plain = serialize_zeroizing(e)?;
        let blob = self.seal.seal(&plain)?;
        drop(plain);
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
        }
        write_private(&self.path, &blob)
    }

    /// Revoked (§6.7): replace the enrollment with `Enrollment::revoked_record`. The credentials
    /// must go even if that record can't be written, so the file is then deleted (the record
    /// is still written if the lock can't be taken: a revocation must never wait on it).
    pub fn mark_revoked(&self, cloud_url: &str, settings: Option<Settings>, org_name: &str) -> Result<(), String> {
        let _t = self.lock().inspect_err(|e| crate::host::log(&format!("cloud: {e}; revoking anyway")));
        self.save_locked(&Enrollment::revoked_record(cloud_url, settings, org_name)).or_else(|e| {
            self.wipe_locked()?;
            Err(format!("{e} (the enrollment was deleted instead)"))
        })
    }

    /// The revocation record for `cloud_url`, if this device was revoked there.
    pub fn revoked_for(&self, cloud_url: &str) -> Option<Enrollment> {
        let e = self.load().ok().flatten()?;
        if e.revoked && e.cloud_url == cloud_url {
            Some(e)
        } else {
            drop(Zeroizing::new(e));
            None
        }
    }

    /// The managed CloudURL was removed: a revocation record stops applying, so it is deleted
    /// (a live enrollment is kept). Errors are ignored.
    pub fn forget_revoked(&self) {
        let Ok(_t) = self.lock() else { return };
        if let Ok(Some(e)) = self.load() {
            let e = Zeroizing::new(e);
            if e.revoked {
                let _ = self.wipe_locked();
            }
        }
    }

    /// Deletes the stored record unless, checked again inside the transaction, it is usable for
    /// `cloud_url` (`Enrollment::usable_cache_for`): enrollment replaces a record for another
    /// CloudURL or a damaged one, but never one another process has just written for this
    /// CloudURL. Ok(Some) = that record, kept.
    pub fn wipe_unless_usable(&self, cloud_url: &str) -> Result<Option<Enrollment>, String> {
        let _t = self.lock()?;
        if let Ok(Some(e)) = self.load_checked() {
            if e.usable_cache_for(cloud_url) {
                return Ok(Some(e));
            }
            drop(Zeroizing::new(e));
        }
        self.wipe_locked().map(|()| None)
    }

    /// Delete the enrollment (re-enrolling elsewhere).
    pub fn wipe(&self) -> Result<(), String> {
        let _t = self.lock()?;
        self.wipe_locked()
    }

    fn wipe_locked(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot delete {}: {e}", self.path.display())),
        }
    }
}

fn unique_tmp_path(path: &Path) -> std::io::Result<PathBuf> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| std::io::Error::other(format!("CSPRNG failed: {e}")))?;
    Ok(path.with_extension(format!("{}.tmp", crate::util::hex(&nonce))))
}

#[cfg(windows)]
fn is_transient_rename_error(e: &std::io::Error) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    e.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION))
}

#[cfg(not(windows))]
fn is_transient_rename_error(_e: &std::io::Error) -> bool {
    false
}

fn retry_rename_with(
    mut op: impl FnMut() -> std::io::Result<()>,
    is_transient: impl Fn(&std::io::Error) -> bool,
    delay: std::time::Duration,
) -> std::io::Result<()> {
    const MAX_RETRIES: usize = 5;
    for _ in 0..MAX_RETRIES {
        match op() {
            Err(e) if is_transient(&e) => {
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            res => return res,
        }
    }
    op()
}

fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    write_private_with(path, data, unique_tmp_path, |from, to| {
        retry_rename_with(|| std::fs::rename(from, to), is_transient_rename_error, std::time::Duration::from_millis(30))
    })
}

fn write_private_with(
    path: &Path,
    data: &[u8],
    mut make_tmp: impl FnMut(&Path) -> std::io::Result<PathBuf>,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), String> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let (tmp, mut f) = {
        let mut attempts = 0u32;
        loop {
            let candidate = make_tmp(path).map_err(|e| format!("cannot choose temp file for {}: {e}", path.display()))?;
            match opts.open(&candidate) {
                Ok(f) => break (candidate, f),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 8 => {
                    attempts += 1;
                }
                Err(e) => return Err(format!("cannot create {}: {e}", candidate.display())),
            }
        }
    };

    let write_res = f.write_all(data).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
    }

    if let Err(e) = rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot replace {}: {e}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn temp_dir(tag: &str) -> PathBuf {
    use std::sync::{Mutex, Once};
    static DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    static REGISTERED: Once = Once::new();
    extern "C" fn cleanup() {
        if let Ok(mut dirs) = DIRS.lock() {
            for d in dirs.drain(..) {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }
    unsafe extern "C" {
        fn atexit(cb: extern "C" fn()) -> std::ffi::c_int;
    }
    REGISTERED.call_once(|| {
        // SAFETY: `cleanup` is a plain C-ABI function that only removes temp test dirs at exit.
        unsafe { atexit(cleanup) };
    });
    let d = std::env::temp_dir().join(format!("glide-cloud-{tag}-{}-{}", std::process::id(), super::backoff::random_unit().to_bits()));
    std::fs::create_dir_all(&d).unwrap();
    DIRS.lock().unwrap_or_else(|e| e.into_inner()).push(d.clone());
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reversible stand-in for DPAPI, to prove the file isn't plaintext.
    struct Xor;
    impl Seal for Xor {
        fn seal(&self, p: &[u8]) -> Result<Vec<u8>, String> {
            Ok(p.iter().map(|b| b ^ 0x5a).collect())
        }
        fn open(&self, b: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
            Ok(Zeroizing::new(b.iter().map(|b| b ^ 0x5a).collect()))
        }
    }

    #[test]
    fn save_load_wipe() {
        let dir = temp_dir("store");
        let s = Store::new(&dir, VIEWER_FILE, Arc::new(Xor));
        assert_eq!(s.load(), Ok(None));
        let e = Enrollment {
            cloud_url: "https://c.example.com".into(),
            org_id: "org_1".into(),
            device_id: "dev_1".into(),
            device_token: "gd_0123456789012345678901234567890123456789012".into(),
            enrolled_at: "2026-11-25T10:00:00Z".into(),
            user_token: Some("gu_x".into()),
            user_token_expires: Some("2026-11-25T22:00:00Z".into()),
            ..Default::default()
        };
        s.save(&e).unwrap();
        let raw = std::fs::read(&s.path).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("gd_"), "sealed at rest");
        assert_eq!(s.load().unwrap(), Some(e.clone()));
        // The fields §11.3 names, by name.
        let v: serde_json::Value = serde_json::from_slice(&Xor.open(&raw).unwrap()).unwrap();
        for k in ["cloud_url", "org_id", "device_id", "device_token", "enrolled_at", "user_token", "user_token_expires"] {
            assert!(v.get(k).is_some(), "{k}");
        }
        s.wipe().unwrap();
        assert_eq!(s.load(), Ok(None));
        s.wipe().unwrap();
        // A file that doesn't decode is an error, not "not enrolled".
        std::fs::write(&s.path, b"\x00garbage").unwrap();
        assert!(s.load().is_err());
        assert!(matches!(s.load_checked(), Err(LoadError::Damaged(_))));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_saves_leave_a_readable_file() {
        let dir = temp_dir("concurrent");
        let s = Store::new(&dir, HOST_FILE, Arc::new(Xor));
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let s = s.clone();
                std::thread::spawn(move || {
                    for j in 0..25 {
                        let e = Enrollment { cloud_url: "https://c.example.com".into(), device_id: format!("dev_{i}_{j}"), ..Default::default() };
                        s.save(&e).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(s.load().unwrap().unwrap().device_id.starts_with("dev_"));
        let leftovers = std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "tmp")).count();
        assert_eq!(leftovers, 0, "no temporary files left behind");
    }

    #[test]
    fn concurrent_updates_of_different_fields_all_stick() {
        let dir = temp_dir("update");
        let s = Store::new(&dir, HOST_FILE, Arc::new(Xor));
        s.save(&Enrollment { cloud_url: "https://c.example.com".into(), device_id: "dev_1".into(), ..Default::default() }).unwrap();
        let (a, b) = (s.clone(), s.clone());
        let t1 = std::thread::spawn(move || {
            for i in 0..50 {
                a.update(|e| {
                    e.device_name = format!("pc-{i}");
                    true
                })
                .unwrap();
            }
        });
        let t2 = std::thread::spawn(move || {
            for i in 0..50 {
                b.update(|e| {
                    e.org_name = format!("org-{i}");
                    true
                })
                .unwrap();
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();
        let e = s.load().unwrap().unwrap();
        assert_eq!((e.device_name.as_str(), e.org_name.as_str()), ("pc-49", "org-49"), "neither writer undid the other");
        assert!(!s.update(|_| false).unwrap(), "no change, no write");
    }

    #[test]
    fn revocation_record() {
        let dir = temp_dir("revoked");
        let s = Store::new(&dir, HOST_FILE, Arc::new(Xor));
        let e = Enrollment {
            cloud_url: "https://c.example.com".into(),
            device_id: "dev_1".into(),
            device_token: "gd_0123456789012345678901234567890123456789012".into(),
            user_token: Some("gu_x".into()),
            ..Default::default()
        };
        assert!(e.plausible());
        s.save(&e).unwrap();
        let lan_off = Settings { lan_mode: false, ..Settings::default() };
        s.mark_revoked("https://c.example.com", Some(lan_off.clone()), "Acme").unwrap();
        let r = s.load().unwrap().unwrap();
        assert!(r.revoked && !r.plausible());
        assert_eq!((r.cloud_url.as_str(), r.settings.as_ref(), r.org_name.as_str()), ("https://c.example.com", Some(&lan_off), "Acme"));
        assert!(r.device_token.is_empty() && r.device_id.is_empty() && r.user_token.is_none(), "credentials deleted");
        let v: serde_json::Value = serde_json::from_slice(&Xor.open(&std::fs::read(&s.path).unwrap()).unwrap()).unwrap();
        assert_eq!(v["revoked"], true);
        assert!(v.get("device_token").is_none_or(|t| t == ""), "{v}");
        assert_eq!(s.revoked_for("https://c.example.com"), Some(r));
        assert_eq!(s.revoked_for("https://other.example.com"), None, "only for the same CloudURL");
        // CloudURL removed: the record goes; a live enrollment would stay.
        s.forget_revoked();
        assert_eq!(s.load(), Ok(None));
        s.save(&e).unwrap();
        s.forget_revoked();
        assert_eq!(s.load().unwrap(), Some(e));
        // A normal enrollment doesn't serialize the flag.
        assert!(serde_json::to_value(Enrollment::default()).unwrap().get("revoked").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn user_token_lifetime() {
        let mut e = Enrollment { user_token: Some("gu_x".into()), user_token_expires: Some("2026-11-25T22:00:00Z".into()), ..Default::default() };
        let exp = crate::connections::parse_rfc3339("2026-11-25T22:00:00Z").unwrap();
        assert_eq!(e.live_user_token(exp - 3600), Some("gu_x"));
        assert_eq!(e.live_user_token(exp - 10), None, "about to expire");
        assert_eq!(e.live_user_token(exp + 1), None);
        e.user_token_expires = None;
        assert_eq!(e.live_user_token(0), None, "no expiry known: not trusted");
        e.clear_user();
        assert!(e.user_token.is_none());
    }

    #[test]
    fn serialize_zeroizing_never_reallocates() {
        let e = Enrollment {
            cloud_url: "https://c.example.com".into(),
            device_token: "gd_".to_string() + &"x".repeat(5000),
            user_token: Some("gu_é\"quoted\"".into()),
            ..Default::default()
        };
        // A Vec never shrinks by itself, so an unchanged capacity (and address) after the write
        // means it never grew, which is what would have left freed copies behind.
        let mut buf = exact_buffer(&e).unwrap();
        let (ptr, cap) = (buf.as_ptr(), buf.capacity());
        serde_json::to_writer(&mut *buf, &e).unwrap();
        assert_eq!(buf.capacity(), cap, "capacity changed while serializing");
        assert_eq!(buf.as_ptr(), ptr, "buffer moved while serializing");

        // The helper's output is byte-identical to `to_vec` (without printing either on failure).
        let out = serialize_zeroizing(&e).unwrap();
        assert!(*out == serde_json::to_vec(&e).unwrap(), "serialize_zeroizing differs from to_vec");
    }

    #[test]
    fn debug_redacts_tokens_and_zeroize_clears_them() {
        let mut e = Enrollment {
            cloud_url: "https://c.example.com".into(),
            org_id: "org_1".into(),
            device_id: "dev_1".into(),
            device_token: "gd_super_secret_device_token_0123456789012345".into(),
            enrolled_at: "2026-11-25T10:00:00Z".into(),
            user_token: Some("gu_super_secret_user_token_9876543210987654".into()),
            user_token_expires: Some("2026-11-25T22:00:00Z".into()),
            org_name: "Acme".into(),
            ..Default::default()
        };
        let compact = format!("{e:?}");
        let pretty = format!("{e:#?}");
        for rendered in [&compact, &pretty] {
            assert!(!rendered.contains("gd_super_secret_device_token"), "device_token leaked: {rendered}");
            assert!(!rendered.contains("gu_super_secret_user_token"), "user_token leaked: {rendered}");
            assert!(rendered.contains("<redacted>"), "expected redaction marker: {rendered}");
            assert!(rendered.contains("org_1") && rendered.contains("dev_1"), "non-secret fields preserved: {rendered}");
        }
        e.zeroize();
        assert!(e.device_token.is_empty());
        assert!(e.user_token.is_none());
        let after = format!("{e:?}");
        assert!(after.contains("<empty>"), "empty token marker expected: {after}");
    }

    #[test]
    fn clear_user_wipes_user_token_and_metadata() {
        let mut e = Enrollment {
            device_id: "dev_1".into(),
            device_token: "gd_keep_this_device_token_012345678901234567".into(),
            user_token: Some("gu_secret_user_token_to_clear".into()),
            user_token_expires: Some("2026-11-25T22:00:00Z".into()),
            user: Some(User { id: "u1".into(), email: "ada@example.com".into(), name: "Ada".into(), groups: None }),
            ..Default::default()
        };
        e.clear_user();
        assert!(e.user_token.is_none());
        assert!(e.user_token_expires.is_none());
        assert!(e.user.is_none());
        assert_eq!(e.device_token, "gd_keep_this_device_token_012345678901234567");
    }

    #[test]
    fn forget_revoked_does_not_clobber_concurrent_save() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        struct HookSeal {
            armed: AtomicBool,
            entered: std::sync::Mutex<Option<mpsc::Sender<()>>>,
        }
        impl Seal for HookSeal {
            fn seal(&self, p: &[u8]) -> Result<Vec<u8>, String> {
                Xor.seal(p)
            }
            fn open(&self, b: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
                if self.armed.swap(false, Ordering::SeqCst) {
                    if let Some(tx) = self.entered.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    // Hold inside load() long enough for a racing save() to overtake if
                    // forget_revoked() failed to hold WRITE_LOCK across load + wipe.
                    std::thread::sleep(Duration::from_millis(60));
                }
                Xor.open(b)
            }
        }

        let dir = temp_dir("forget-race");
        let (tx, rx) = mpsc::channel();
        let seal = Arc::new(HookSeal { armed: AtomicBool::new(false), entered: std::sync::Mutex::new(Some(tx)) });
        let s = Store::new(&dir, HOST_FILE, seal.clone());

        s.mark_revoked("https://c.example.com", None, "Acme").unwrap();
        let live = Enrollment {
            cloud_url: "https://c.example.com".into(),
            org_id: "org_1".into(),
            device_id: "dev_fresh".into(),
            device_token: "gd_0123456789012345678901234567890123456789012".into(),
            ..Default::default()
        };

        seal.armed.store(true, Ordering::SeqCst);
        let s1 = s.clone();
        let t_forget = std::thread::spawn(move || s1.forget_revoked());

        // Long: other tests write at the same time, and every store in this process takes turns
        // on WRITE_LOCK. On a busy machine its turn can take seconds to come.
        rx.recv_timeout(Duration::from_secs(60)).expect("forget_revoked entered load()");
        let s2 = s.clone();
        let live2 = live.clone();
        let t_save = std::thread::spawn(move || s2.save(&live2).unwrap());

        t_forget.join().unwrap();
        t_save.join().unwrap();
        assert_eq!(s.load().unwrap(), Some(live.clone()), "fresh live enrollment must survive concurrent forget_revoked");

        // Additional rapid concurrent stress rounds.
        for _ in 0..25 {
            s.mark_revoked("https://c.example.com", None, "Acme").unwrap();
            let (a, b, live_b) = (s.clone(), s.clone(), live.clone());
            let tf = std::thread::spawn(move || a.forget_revoked());
            let ts = std::thread::spawn(move || b.save(&live_b).unwrap());
            tf.join().unwrap();
            ts.join().unwrap();
            // Whether forget_revoked ran before save (file has live) or after save (file still has live),
            // a live enrollment must always remain stored.
            assert_eq!(s.load().unwrap(), Some(live.clone()));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn write_private_unique_temp_files_cleanup_and_retry() {
        use std::collections::HashSet;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let dir = temp_dir("write-private");
        let target = dir.join(HOST_FILE);

        // 1. CSPRNG temp names are unique and not predictable `{pid}.{seq}.tmp`.
        let mut names = HashSet::new();
        let predictable = target.with_extension(format!("{}.0.tmp", std::process::id()));
        for _ in 0..16 {
            let p = unique_tmp_path(&target).unwrap();
            assert_ne!(p, predictable);
            assert!(p.extension().is_some_and(|x| x == "tmp"));
            assert!(names.insert(p), "temp filename collision");
        }

        // 2. `create_new(true)` never clobbers an existing file on name collision, and retries.
        let existing = dir.join("colliding.tmp");
        std::fs::write(&existing, b"keep-me").unwrap();
        let mut first = true;
        write_private_with(
            &target,
            b"payload",
            |p| {
                if first {
                    first = false;
                    Ok(existing.clone())
                } else {
                    unique_tmp_path(p)
                }
            },
            |from, to| std::fs::rename(from, to),
        )
        .unwrap();
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep-me", "pre-existing file not clobbered");
        assert_eq!(std::fs::read(&target).unwrap(), b"payload");
        let _ = std::fs::remove_file(&existing);

        // 3. Temp file is cleaned up when rename fails.
        let err = write_private_with(&target, b"new-payload", unique_tmp_path, |_, _| Err(std::io::Error::other("injected rename failure")));
        assert!(err.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"payload", "original file preserved on failed rename");
        let leftovers = std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "tmp")).count();
        assert_eq!(leftovers, 0, "temp file removed after failed rename");

        // 4. Bounded retry retries transient rename errors and stops on permanent errors or cap.
        let calls = AtomicUsize::new(0);
        retry_rename_with(
            || {
                if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                } else {
                    Ok(())
                }
            },
            |e| e.kind() == std::io::ErrorKind::PermissionDenied,
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        let perm_calls = AtomicUsize::new(0);
        let perm_err = retry_rename_with(
            || {
                perm_calls.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::other("permanent"))
            },
            |e| e.kind() == std::io::ErrorKind::PermissionDenied,
            Duration::ZERO,
        );
        assert!(perm_err.is_err());
        assert_eq!(perm_calls.load(Ordering::SeqCst), 1, "non-transient error is not retried");

        let cap_calls = AtomicUsize::new(0);
        let cap_err = retry_rename_with(
            || {
                cap_calls.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            },
            |e| e.kind() == std::io::ErrorKind::PermissionDenied,
            Duration::ZERO,
        );
        assert!(cap_err.is_err());
        assert_eq!(cap_calls.load(Ordering::SeqCst), 6, "bounded to 1 initial attempt + 5 retries");

        let _ = std::fs::remove_dir_all(dir);
    }

    fn live(url: &str) -> Enrollment {
        Enrollment {
            cloud_url: url.into(),
            org_id: "org_1".into(),
            device_id: "dev_1".into(),
            device_token: "gd_0123456789012345678901234567890123456789012".into(),
            settings: Some(Settings { lan_mode: true, ..Settings::default() }),
            ..Default::default()
        }
    }

    /// The one cache check: the same CloudURL and a usable enrollment or a revocation record.
    #[test]
    fn cache_validation() {
        let url = "https://c.example.com";
        let dir = temp_dir("cache-validation");
        let s = Store::new(&dir, VIEWER_FILE, Arc::new(Xor));
        assert!(s.cached_for(url).is_none(), "nothing stored");
        s.save(&live(url)).unwrap();
        assert_eq!(s.cached_for(url), Some(live(url)));
        assert!(s.cached_settings_for(url).is_some_and(|x| x.lan_mode));
        assert!(s.cached_for("https://other.example.com").is_none(), "another CloudURL");
        assert!(s.cached_for("").is_none(), "no CloudURL");
        for bad in [
            Enrollment { device_token: String::new(), ..live(url) },
            Enrollment { device_token: "gd_".into(), ..live(url) },
            Enrollment { device_token: "xx_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(), ..live(url) },
            Enrollment { device_id: String::new(), ..live(url) },
        ] {
            assert!(!bad.usable_cache_for(url));
            s.save(&bad).unwrap();
            assert!(s.cached_for(url).is_none() && s.cached_settings_for(url).is_none(), "{bad:?}");
        }
        s.mark_revoked(url, Some(Settings::default()), "Acme").unwrap();
        assert!(s.cached_for(url).is_some_and(|e| e.revoked), "a revocation record counts");
        std::fs::write(&s.path, b"garbage").unwrap();
        assert!(s.cached_for(url).is_none(), "damaged");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Enrollment deletes a stale record only if it is still stale inside the transaction.
    #[test]
    fn wipe_unless_usable_keeps_a_fresh_enrollment() {
        let url = "https://c.example.com";
        let dir = temp_dir("wipe-unless");
        let s = Store::new(&dir, HOST_FILE, Arc::new(Xor));
        s.save(&live(url)).unwrap();
        assert_eq!(s.wipe_unless_usable(url).unwrap(), Some(live(url)), "kept");
        assert_eq!(s.load().unwrap(), Some(live(url)));
        assert_eq!(s.wipe_unless_usable("https://other.example.com").unwrap(), None);
        assert_eq!(s.load(), Ok(None), "another CloudURL's record is deleted");
        std::fs::write(&s.path, b"garbage").unwrap();
        assert_eq!(s.wipe_unless_usable(url).unwrap(), None);
        assert_eq!(s.load(), Ok(None), "a damaged file is deleted");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Every transaction holds the OS file lock from the load to the replacement: another handle
    /// (as another process would have) cannot take it meanwhile, and gets it right after.
    #[test]
    fn transactions_hold_the_os_file_lock() {
        let dir = temp_dir("os-lock");
        let s = Store::new(&dir, VIEWER_FILE, Arc::new(Xor));
        s.save(&live("https://c.example.com")).unwrap();
        let other = || std::fs::OpenOptions::new().read(true).write(true).open(s.lock_path()).unwrap();
        let mut seen = false;
        s.update(|e| {
            assert!(matches!(other().try_lock(), Err(std::fs::TryLockError::WouldBlock)), "locked during the change");
            seen = true;
            e.org_name = "Acme".into();
            true
        })
        .unwrap();
        assert!(seen);
        let f = other();
        f.try_lock().expect("released after the transaction");
        // While another holder has it, a transaction waits for it.
        let (s2, done) = (s.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let d2 = done.clone();
        let t = std::thread::spawn(move || {
            s2.wipe().unwrap();
            d2.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(!done.load(std::sync::atomic::Ordering::SeqCst), "the delete waits for the lock");
        assert!(s.load().unwrap().is_some());
        f.unlock().unwrap();
        t.join().unwrap();
        assert_eq!(s.load(), Ok(None));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two processes updating different fields of one enrollment file: with the file lock,
    /// neither saves a stale copy over the other (this test runs itself as the second process).
    #[test]
    fn interprocess_updates_of_different_fields_all_stick() {
        const ROUNDS: usize = 40;
        if let Some(dir) = std::env::var_os("GLIDE_STORE_LOCK_CHILD") {
            let s = Store::new(Path::new(&dir), HOST_FILE, Arc::new(Xor));
            for i in 0..ROUNDS {
                s.update(|e| {
                    e.device_name = format!("pc-{i}");
                    true
                })
                .unwrap();
            }
            return;
        }
        let dir = temp_dir("interprocess");
        let s = Store::new(&dir, HOST_FILE, Arc::new(Xor));
        s.save(&live("https://c.example.com")).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cloud::store::tests::interprocess_updates_of_different_fields_all_stick", "--test-threads=1", "--quiet"])
            .env("GLIDE_STORE_LOCK_CHILD", &dir)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        for i in 0..ROUNDS {
            s.update(|e| {
                e.org_name = format!("org-{i}");
                std::thread::sleep(std::time::Duration::from_millis(2));
                true
            })
            .unwrap();
        }
        assert!(child.wait().unwrap().success(), "the second process failed");
        let e = s.load().unwrap().unwrap();
        let last = ROUNDS - 1;
        assert_eq!((e.device_name, e.org_name), (format!("pc-{last}"), format!("org-{last}")), "neither process undid the other");
        let _ = std::fs::remove_dir_all(dir);
    }
}

//! Enrollment state (docs/ENTERPRISE.md §11.3): `cloud-host.dpapi` / `cloud-viewer.dpapi` next to
//! the app's config, DPAPI-protected for the current user (like the identity key). Content:
//! `{"cloud_url", "org_id", "device_id", "device_token", "enrolled_at"}`, plus `user_token` and
//! `user_token_expires` on the viewer. This app also keeps the org name, the signed-in user and the
//! last settings it received there (display, and the LAN-mode decision at startup before the hub
//! has answered; settings from the cloud always replace them). After revocation the file holds
//! only `{cloud_url, revoked: true, settings}` (and the org name), §6.7.

use super::api::{Settings, User};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const HOST_FILE: &str = "cloud-host.dpapi";
pub const VIEWER_FILE: &str = "cloud-viewer.dpapi";
/// DPAPI extra entropy for enrollment files.
pub const ENTROPY: &[u8] = b"glide cloud enrollment v1";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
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
        self.user_token = None;
        self.user_token_expires = None;
        self.user = None;
    }

    /// The device token looks like one (`gd_` + 43 base64url characters, §6.1).
    pub fn plausible(&self) -> bool {
        !self.revoked && !self.device_id.is_empty() && self.device_token.starts_with("gd_") && self.device_token.len() >= 10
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
    fn open(&self, blob: &[u8]) -> Result<Vec<u8>, String>;
}

/// DPAPI, current user (Windows).
#[cfg(windows)]
pub struct Dpapi;

#[cfg(windows)]
impl Seal for Dpapi {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
        crate::win::dpapi::protect(plain, ENTROPY, "Glide Cloud enrollment")
    }
    fn open(&self, blob: &[u8]) -> Result<Vec<u8>, String> {
        crate::win::dpapi::unprotect(blob, ENTROPY)
    }
}

/// No encryption: tests, and non-Windows builds (file mode 0600).
pub struct Plain;

impl Seal for Plain {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
        Ok(plain.to_vec())
    }
    fn open(&self, blob: &[u8]) -> Result<Vec<u8>, String> {
        Ok(blob.to_vec())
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

/// Serializes enrollment saves and deletes within the process (see `Store::save`).
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Makes each save's temporary file name unique.
static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone)]
pub struct Store {
    pub path: PathBuf,
    seal: Arc<dyn Seal>,
}

impl Store {
    pub fn new(dir: &Path, file: &str, seal: Arc<dyn Seal>) -> Store {
        Store { path: dir.join(file), seal }
    }

    /// Ok(None) = not enrolled. Err = the file exists but can't be read (kept, not replaced).
    pub fn load(&self) -> Result<Option<Enrollment>, String> {
        self.load_checked().map_err(|e| e.to_string())
    }

    /// `load`, telling a file that can't be read right now (sharing violation, antivirus,
    /// permissions: try again later) from one that will never decode (DPAPI can't open it, or
    /// the JSON is damaged: enroll again).
    pub fn load_checked(&self) -> Result<Option<Enrollment>, LoadError> {
        let blob = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(LoadError::Unreadable(format!("cannot read {}: {e}", self.path.display()))),
        };
        let plain = self.seal.open(&blob).map_err(|e| LoadError::Damaged(format!("cannot decrypt {}: {e}", self.path.display())))?;
        let e: Enrollment = serde_json::from_slice(&plain).map_err(|e| LoadError::Damaged(format!("{} is damaged: {e}", self.path.display())))?;
        Ok(Some(e))
    }

    /// Atomic write (temp file + rename). Saves and deletes are serialized in this process (the
    /// hub's settings handler and the device refresh may save at once), and each save writes its
    /// own temporary file, so concurrent saves can't damage the sealed file.
    pub fn save(&self, e: &Enrollment) -> Result<(), String> {
        let _g = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        self.save_locked(e)
    }

    /// Changes some fields of the stored enrollment as one transaction (load, `change`, save
    /// under the write lock), so concurrent updates of different fields (settings from the hub,
    /// the device refresh, sign-in) never undo each other. `change` returns false to leave the
    /// file as it is. Ok(false) when nothing was stored or nothing changed.
    pub fn update(&self, change: impl FnOnce(&mut Enrollment) -> bool) -> Result<bool, String> {
        let _g = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mut e) = self.load()? else { return Ok(false) };
        if !change(&mut e) {
            return Ok(false);
        }
        self.save_locked(&e)?;
        Ok(true)
    }

    fn save_locked(&self, e: &Enrollment) -> Result<(), String> {
        let plain = serde_json::to_vec(e).map_err(|e| e.to_string())?;
        let blob = self.seal.seal(&plain)?;
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
        }
        let n = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = self.path.with_extension(format!("{}.{n}.tmp", std::process::id()));
        if let Err(e) = write_private(&tmp, &blob) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("cannot write {}: {e}", tmp.display()));
        }
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("cannot replace {}: {e}", self.path.display())
        })
    }

    /// Revoked (§6.7): replace the enrollment with `Enrollment::revoked_record`. The credentials
    /// must go even if that record can't be written, so the file is then deleted.
    pub fn mark_revoked(&self, cloud_url: &str, settings: Option<Settings>, org_name: &str) -> Result<(), String> {
        self.save(&Enrollment::revoked_record(cloud_url, settings, org_name)).or_else(|e| {
            self.wipe()?;
            Err(format!("{e} (the enrollment was deleted instead)"))
        })
    }

    /// The revocation record for `cloud_url`, if this device was revoked there.
    pub fn revoked_for(&self, cloud_url: &str) -> Option<Enrollment> {
        self.load().ok().flatten().filter(|e| e.revoked && e.cloud_url == cloud_url)
    }

    /// The managed CloudURL was removed: a revocation record stops applying, so it is deleted
    /// (a live enrollment is kept). Errors are ignored.
    pub fn forget_revoked(&self) {
        if self.load().ok().flatten().is_some_and(|e| e.revoked) {
            let _ = self.wipe();
        }
    }

    /// Delete the enrollment (re-enrolling elsewhere).
    pub fn wipe(&self) -> Result<(), String> {
        let _g = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot delete {}: {e}", self.path.display())),
        }
    }
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.write_all(data)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, data)
    }
}

#[cfg(test)]
pub(crate) fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("glide-cloud-{tag}-{}-{}", std::process::id(), super::backoff::random_unit().to_bits()));
    std::fs::create_dir_all(&d).unwrap();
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
        fn open(&self, b: &[u8]) -> Result<Vec<u8>, String> {
            Ok(b.iter().map(|b| b ^ 0x5a).collect())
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
}

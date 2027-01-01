//! The viewer's long-term identity: an X25519 static key pair (docs/PROTOCOL.md §2.3).
//!
//! Stored next to config.json: on Windows `identity.dpapi`, the private key encrypted with DPAPI
//! (`CryptProtectData`, current user, extra entropy) so only this Windows account on this PC can
//! use it; elsewhere (tests, the headless bench on macOS/Linux) `identity.key`, hex, mode 0600.
//! Created on first use. Deleting it makes the viewer a new, unpaired device.

use crate::handshake::fingerprint;
use crate::noise::public_key;
use crate::crypto::os_rng;
use std::path::{Path, PathBuf};
use x25519_dalek::StaticSecret;
use zeroize::Zeroizing;

pub const IDENTITY_FILE_DPAPI: &str = "identity.dpapi";
pub const IDENTITY_FILE_PLAIN: &str = "identity.key";

/// The private key is wiped from memory when the last copy is dropped.
#[derive(Clone)]
pub struct Identity {
    secret: Zeroizing<[u8; 32]>,
    pub(crate) proofs: Option<std::sync::Arc<crate::identity_proof::Proofs>>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Identity({})", self.fingerprint())
    }
}

impl Identity {
    pub fn generate() -> Identity {
        Identity::from_bytes(StaticSecret::random_from_rng(&mut os_rng()).to_bytes())
    }
    /// Takes `b` by value; the caller's copy is its own to wipe (`from_slice` does it for you).
    pub fn from_bytes(b: [u8; 32]) -> Identity {
        Identity { secret: Zeroizing::new(b), proofs: None }
    }
    /// From an unsealed key (exactly 32 bytes), copying it straight into wiped storage.
    pub fn from_slice(raw: &[u8]) -> Option<Identity> {
        let mut secret = Zeroizing::new([0u8; 32]);
        if raw.len() != 32 {
            return None;
        }
        secret.copy_from_slice(raw);
        Some(Identity { secret, proofs: None })
    }
    pub fn secret(&self) -> StaticSecret {
        StaticSecret::from(*self.secret)
    }
    pub fn public(&self) -> [u8; 32] {
        public_key(&self.secret())
    }
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public())
    }
}

/// Where the identity lives in `dir` on this platform.
pub fn identity_path(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        dir.join(IDENTITY_FILE_DPAPI)
    } else {
        dir.join(IDENTITY_FILE_PLAIN)
    }
}

#[cfg(windows)]
fn seal(secret: &[u8; 32]) -> Result<Vec<u8>, String> {
    crate::win::dpapi::protect(secret, crate::win::dpapi::IDENTITY_ENTROPY, "Glide viewer identity")
}
#[cfg(windows)]
fn unseal(blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    crate::win::dpapi::unprotect(blob, crate::win::dpapi::IDENTITY_ENTROPY)
}
#[cfg(not(windows))]
fn seal(secret: &[u8; 32]) -> Result<Vec<u8>, String> {
    Ok((crate::util::hex(secret) + "\n").into_bytes())
}
#[cfg(not(windows))]
fn unseal(blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    let s = std::str::from_utf8(blob).map_err(|e| e.to_string())?.trim();
    if s.len() != 64 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("not a 64-hex-digit key".into());
    }
    Ok(Zeroizing::new(crate::util::unhex(s)))
}

/// Publish only a fully written private file. If two processes start together the loser
/// reads the winner's key. Never reuse a stale temporary file.
pub(crate) fn publish(path: &Path, blob: &[u8]) -> Result<bool, String> {
    publish_with(path, blob, |from, to| std::fs::hard_link(from, to))
}

/// `publish`, linking with `link`. A volume without hard links (exFAT, FAT32, some network
/// shares) falls back to a rename that never replaces (`MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING` on Windows).
fn publish_with(path: &Path, blob: &[u8], link: impl Fn(&Path, &Path) -> std::io::Result<()>) -> Result<bool, String> {
    use std::io::Write;
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("{}.tmp", crate::util::hex(&nonce)));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp).map_err(|e| e.to_string())?;
    let result = (|| {
        f.write_all(blob)?;
        f.sync_all()?;
        drop(f);
        match link(&tmp, path) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                crate::files::rename_dir_noreplace(&tmp, path).map_err(|e2| if e2.kind() == std::io::ErrorKind::AlreadyExists { e2 } else { e })
            }
            r => r,
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    match result {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    Existing,
    Created,
    /// No config folder: a throwaway identity (pairing will not survive a restart).
    Ephemeral,
}

/// The updater must not create a missing identity or enable session proofs.
#[cfg(any(windows, test))]
pub(crate) fn existing_public(dir: &Path) -> Option<[u8; 32]> {
    let blob = zeroize::Zeroizing::new(std::fs::read(identity_path(dir)).ok()?);
    Some(Identity::from_slice(&unseal(&blob).ok()?)?.public())
}

/// Load the identity from `dir`, creating it on first use. An existing file that can't be
/// read/decrypted is an error (never silently replaced: that would unpair the viewer).
pub fn load_or_create(dir: Option<&Path>) -> Result<(Identity, Loaded), String> {
    let Some(dir) = dir else { return Ok((Identity::generate(), Loaded::Ephemeral)) };
    let path = identity_path(dir);
    let load = |blob: Vec<u8>| -> Result<Identity, String> {
        let blob = Zeroizing::new(blob);
        let raw = unseal(&blob).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Identity::from_slice(&raw).ok_or_else(|| format!("{}: wrong key length", path.display()))
    };
    match std::fs::read(&path) {
        Ok(blob) => Ok((load(blob)?, Loaded::Existing)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let id = Identity::generate();
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            if publish(&path, &Zeroizing::new(seal(&id.secret)?))? {
                return Ok((id, Loaded::Created));
            }
            // Another process published first: use its key. Read once only: a name that exists
            // but can't be read (a dangling link) is an error, not a retry loop.
            let blob = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            Ok((load(blob)?, Loaded::Existing))
        }
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_then_reload_same_key() {
        let dir = std::env::temp_dir().join(format!("glide-id-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, how) = load_or_create(Some(&dir)).unwrap();
        assert_eq!(how, Loaded::Created);
        let (b, how) = load_or_create(Some(&dir)).unwrap();
        assert_eq!(how, Loaded::Existing);
        assert_eq!(a.public(), b.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(identity_path(&dir)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // a corrupt file is an error, not silently replaced
        std::fs::write(identity_path(&dir), b"garbage").unwrap();
        assert!(load_or_create(Some(&dir)).is_err());
        assert_eq!(load_or_create(None).unwrap().1, Loaded::Ephemeral);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(a.fingerprint().len(), 19);
    }

    #[test]
    fn publish_never_replaces_and_leaves_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("glide-id-publish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key");
        assert!(publish(&path, b"first").unwrap());
        assert!(!publish(&path, b"second").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "temp files removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn publish_without_hard_links_still_never_replaces() {
        let dir = std::env::temp_dir().join(format!("glide-id-nolink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key");
        let no_links = |_: &Path, _: &Path| Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
        assert!(publish_with(&path, b"first", no_links).unwrap());
        assert!(!publish_with(&path, b"second", no_links).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "temp files removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A dangling link reads as NotFound but blocks publishing: one error, no endless retry.
    #[cfg(unix)]
    #[test]
    fn dangling_link_is_an_error_not_a_loop() {
        let dir = std::env::temp_dir().join(format!("glide-id-dangling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), identity_path(&dir)).unwrap();
        assert!(load_or_create(Some(&dir)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

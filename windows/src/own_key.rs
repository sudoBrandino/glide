//! The signing key for one local X25519 identity. Future callers in host_main and
//! viewer_main pass the directory used to load that role's persistent X key.
//! Skip ephemeral identities. No signing key is needed to run Glide today.

use crate::mldsa::SigningKey;
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::fs::File;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use zeroize::Zeroizing;

pub(crate) const PREFIX: &str = "glide-mldsa65-";

#[derive(Clone, Copy)]
pub(crate) enum Role {
    Host,
    Viewer,
}

impl Role {
    fn name(self, public: &[u8; 32]) -> String {
        let role = match self {
            Self::Host => "host",
            Self::Viewer => "viewer",
        };
        let ext = if cfg!(windows) { "dpapi" } else { "key" };
        format!("{PREFIX}{role}-{}.{ext}", crate::util::hex(&Sha256::digest(public)))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Loaded {
    Existing,
    Created,
    AnotherWriter,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Unreadable,
    Damaged,
    Random,
    Write,
    ReadBack,
    Key,
}

pub(crate) fn load_or_create(dir: &Path, role: Role, public: &[u8; 32]) -> Result<(SigningKey, Loaded), Failure> {
    load(dir, role, public, |bytes| getrandom::fill(bytes).map_err(|_| Failure::Random), |_| {})
}

fn load(
    dir: &Path,
    role: Role,
    public: &[u8; 32],
    random: impl FnOnce(&mut [u8]) -> Result<(), Failure>,
    step: impl Fn(&str),
) -> Result<(SigningKey, Loaded), Failure> {
    let name = role.name(public);
    let path = dir.join(&name);
    // The X key already has a directory. Don't create one for a missing identity.
    #[cfg(unix)]
    let folder = private_directory(dir).map_err(|_| Failure::Unreadable)?;
    let (mut seed, how) = if let Some(seed) = read(&path, &name)? {
        (seed, Loaded::Existing)
    } else {
        let mut candidate = Zeroizing::new(vec![0; 32]);
        random(&mut candidate)?;
        step("drawn");
        let won = publish(&path, &name, &candidate, &step)?;
        #[cfg(unix)]
        folder.sync_all().map_err(|_| Failure::Write)?;
        step("published");
        let seed = read(&path, &name)?.ok_or(Failure::ReadBack)?;
        if won && seed[..] != candidate[..] {
            return Err(Failure::ReadBack);
        }
        step("verified");
        (seed, if won { Loaded::Created } else { Loaded::AnotherWriter })
    };
    Ok((SigningKey::from_seed(&mut seed).map_err(|_| Failure::Key)?, how))
}

#[cfg(unix)]
fn private_directory(dir: &Path) -> io::Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let folder = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(dir)?;
    let m = folder.metadata()?;
    // SAFETY: geteuid takes no arguments.
    if m.uid() != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Older installs can have a 0755 Glide folder. Never chmod an arbitrary override.
    if m.mode() & 0o7777 != 0o700 {
        if dir.file_name().is_none_or(|n| !n.eq_ignore_ascii_case("glide")) || m.mode() & 0o700 != 0o700 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        folder.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(folder)
}

// The checksum detects accidental damage, including copying a record under a
// different role or X key. On Windows it covers the ciphertext, so a damaged
// file is distinguishable from intact data DPAPI can no longer unlock.
fn checksum(name: &str, bytes: &[u8]) -> [u8; 32] {
    Sha256::new().chain_update(name.as_bytes()).chain_update(bytes).finalize().into()
}

const MAX_RECORD: usize = 4096;
type Secret = Zeroizing<Vec<u8>>;

fn read(path: &Path, name: &str) -> Result<Option<Secret>, Failure> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let mut file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Failure::Unreadable),
    };
    let m = file.metadata().map_err(|_| Failure::Unreadable)?;
    if !m.is_file() {
        return Err(Failure::Unreadable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid takes no arguments.
        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o7777 != 0o600 {
            return Err(Failure::Unreadable);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(Failure::Unreadable);
        }
    }
    if !(64..=MAX_RECORD as u64).contains(&m.len()) {
        return Err(Failure::Damaged);
    }
    let mut record = Zeroizing::new(vec![0; m.len() as usize]);
    file.read_exact(&mut record).map_err(|_| Failure::Unreadable)?;
    let size = record.len() - 32;
    if record[size..] != checksum(name, &record[..size]) {
        return Err(Failure::Damaged);
    }
    record.truncate(size);
    #[cfg(windows)]
    let record = crate::win::dpapi::unprotect(&record, name.as_bytes()).map_err(|_| Failure::Unreadable)?;
    if record.len() != 32 {
        return Err(Failure::Damaged);
    }
    Ok(Some(record))
}

fn publish(path: &Path, name: &str, seed: &[u8], step: &impl Fn(&str)) -> Result<bool, Failure> {
    #[cfg(windows)]
    let sealed = crate::win::dpapi::protect(seed, name.as_bytes(), "Glide ML-DSA-65 identity").map_err(|_| Failure::Write)?;
    #[cfg(windows)]
    let seed = sealed.as_slice();
    if seed.len() + 32 > MAX_RECORD {
        return Err(Failure::Write);
    }
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| Failure::Random)?;
    let tmp = path.with_file_name(format!("{name}.{}.tmp", crate::util::hex(&nonce)));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp).map_err(|_| Failure::Write)?;
    let result = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // A restrictive umask must not leave an unreadable permanent key.
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        step("opened");
        f.write_all(seed)?;
        step("partial");
        f.write_all(&checksum(name, seed))?;
        step("written");
        f.sync_all()?;
        drop(f);
        step("flushed");
        // No check-then-rename fallback, even on volumes without hard links.
        #[cfg(unix)]
        fs::hard_link(&tmp, path)?;
        #[cfg(windows)]
        crate::files::rename_dir_noreplace(&tmp, path)?;
        step("linked");
        Ok::<_, io::Error>(())
    })();
    let _ = fs::remove_file(&tmp);
    match result {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => Err(Failure::Write),
    }
}

#[cfg(test)]
mod tests;

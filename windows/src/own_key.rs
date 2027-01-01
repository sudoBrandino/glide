//! The signing key for one persistent X25519 identity.

use crate::mldsa::SigningKey;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use zeroize::Zeroizing;

pub(crate) const PREFIX: &str = "glide-mldsa65-";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Host,
    Viewer,
}

impl Role {
    fn prefix(self) -> String {
        let role = match self {
            Self::Host => "host",
            Self::Viewer => "viewer",
        };
        format!("{PREFIX}{role}-")
    }

    fn name(self, public: &[u8; 32]) -> String {
        format!("{}{}.{}", self.prefix(), crate::util::hex(&Sha256::digest(public)), EXT)
    }
}

const EXT: &str = if cfg!(windows) { "dpapi" } else { "key" };

// Leave a day for a concurrent publisher, including older versions that
// don't take a lock. Never run this from the updater's read-only check.
fn remove_stale(dir: &Path, folder: &Directory, role: Role) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let prefix = role.prefix();
    let hex = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(rest) = name.strip_prefix(&prefix) else { continue };
        let Some((hash, rest)) = rest.split_once('.') else { continue };
        let Some((ext, rest)) = rest.split_once('.') else { continue };
        let Some(nonce) = rest.strip_suffix(".tmp") else { continue };
        if ext == EXT && hex(hash, 64) && hex(nonce, 32) && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = folder.remove_if_stale(name);
        }
    }
}

fn stale(m: &fs::Metadata) -> bool {
    m.is_file() && m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() >= 86_400)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Loaded {
    Existing,
    /// Log creation for an existing X key. After a partial restore, peers see a new identity.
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

/// Reopen the current role's key without publishing or repairing anything.
/// from_seed signs and verifies a fresh self-test before returning the key.
#[cfg(any(windows, test))]
pub(crate) fn signing_digest(dir: &Path, role: Role) -> Option<String> {
    let public = match role {
        Role::Host => crate::host::trust::existing_public(dir)?,
        Role::Viewer => crate::identity::existing_public(dir)?,
    };
    let folder = Directory::open(dir, false).ok()?;
    let (mut seed, file) = read(&folder, &role.name(&public), false).ok()??;
    // Require the same flush as startup, including on read-only volumes.
    #[cfg(windows)]
    file.sync_all().ok()?;
    #[cfg(unix)]
    {
        drop(file);
        folder.0.sync_all().ok()?;
    }
    let key = SigningKey::from_seed(&mut seed).ok()?;
    Some(crate::util::hex(&Sha256::digest(key.public_key())))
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
    load_with_sync(dir, role, public, random, step, File::sync_all)
}

fn load_with_sync(
    dir: &Path,
    role: Role,
    public: &[u8; 32],
    random: impl FnOnce(&mut [u8]) -> Result<(), Failure>,
    step: impl Fn(&str),
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(SigningKey, Loaded), Failure> {
    let name = role.name(public);
    // The X key already has a directory. Don't create one for a missing identity.
    let folder = Directory::open(dir, true).map_err(|_| Failure::Unreadable)?;
    remove_stale(dir, &folder, role);
    let ((mut seed, file), how) = if let Some(record) = read(&folder, &name, true)? {
        (record, Loaded::Existing)
    } else {
        let mut candidate = Zeroizing::new(vec![0; 32]);
        random(&mut candidate)?;
        step("drawn");
        let won = publish(&folder, &name, &candidate, &step)?;
        step("published");
        let record = read(&folder, &name, true)?.ok_or(Failure::ReadBack)?;
        if won && record.0[..] != candidate[..] {
            return Err(Failure::ReadBack);
        }
        (record, if won { Loaded::Created } else { Loaded::AnotherWriter })
    };
    step("verified");
    // Even an existing name may have just appeared, or its writer's sync failed.
    #[cfg(unix)]
    let target = {
        drop(file);
        &folder.0
    };
    #[cfg(windows)]
    let target = &file;
    sync(target).map_err(|_| Failure::Write)?;
    step("synced");
    Ok((SigningKey::from_seed(&mut seed).map_err(|_| Failure::Key)?, how))
}

#[cfg(unix)]
struct Directory(File);

#[cfg(unix)]
impl Directory {
    fn open(dir: &Path, repair: bool) -> io::Result<Self> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        let folder = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(dir)?;
        let m = folder.metadata()?;
        // SAFETY: geteuid takes no arguments.
        if m.uid() != unsafe { libc::geteuid() } {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // A default Glide directory can start as 0755 or 0775 depending on umask.
        // Only tighten it if the name still points directly to this directory.
        if repair && m.mode() & 0o077 != 0
            && dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("glide"))
            && dir.symlink_metadata().is_ok_and(|entry| entry.dev() == m.dev() && entry.ino() == m.ino())
        {
            folder.set_permissions(std::fs::Permissions::from_mode(m.mode() & 0o700))?;
        }
        // A linked folder or arbitrary override can also serve other programs.
        // Do not chmod those, but never use a directory writable by others.
        if folder.metadata()?.mode() & 0o022 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self(folder))
    }

    // All names are generated here. Keep using the same directory descriptor
    // even if the user repoints the settings link during publication.
    fn file(&self, name: &str, create: bool) -> io::Result<File> {
        use std::os::fd::{AsRawFd, FromRawFd};
        let name = std::ffi::CString::new(name)?;
        let flags = if create { libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL } else { libc::O_RDONLY | libc::O_NONBLOCK };
        // SAFETY: the directory and terminated name outlive openat. A successful
        // call transfers one new descriptor to File.
        let fd =
            unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600_u32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd was just opened and has no other owner.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn publish(&self, tmp: &str, name: &str) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let (tmp, name) = (std::ffi::CString::new(tmp)?, std::ffi::CString::new(name)?);
        let fd = self.0.as_raw_fd();
        // SAFETY: both names are terminated and the directory stays open.
        if unsafe { libc::linkat(fd, tmp.as_ptr(), fd, name.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn remove_if_stale(&self, name: &str) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let file = self.file(name, false)?;
        let m = file.metadata()?;
        // SAFETY: geteuid takes no arguments. The directory is private to this user.
        if m.uid() == unsafe { libc::geteuid() } && stale(&m) {
            self.remove(name);
        }
        Ok(())
    }

    fn remove(&self, tmp: &str) {
        use std::os::fd::AsRawFd;
        if let Ok(tmp) = std::ffi::CString::new(tmp) {
            // SAFETY: the directory and terminated name outlive unlinkat.
            unsafe { libc::unlinkat(self.0.as_raw_fd(), tmp.as_ptr(), 0) };
        }
    }
}

#[cfg(windows)]
struct Directory(std::path::PathBuf);

// An elevated token can assign a different default owner to newly created files.
#[cfg(windows)]
fn owns_temporary_file(owner: &str, user: &str, default_owner: Option<&str>) -> bool {
    owner == user || Some(owner) == default_owner
}

#[cfg(windows)]
impl Directory {
    fn open(dir: &Path, _repair: bool) -> io::Result<Self> {
        std::path::absolute(dir).map(Self)
    }

    fn file(&self, name: &str, create: bool) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        // FlushFileBuffers needs write access. A read-only file is unavailable,
        // never missing. Flush the same handle we validated and read.
        OpenOptions::new()
            .read(!create)
            .write(true)
            .create_new(create)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.0.join(name))
    }

    fn publish(&self, tmp: &str, name: &str) -> io::Result<()> {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
        let wide = |n: &str| -> io::Result<_> {
            let mut path = crate::files::verbatim(&self.0.join(n))?;
            path.push(0);
            Ok(path)
        };
        let (from, to) = (wide(tmp)?, wide(name)?);
        // SAFETY: both paths are terminated and live through the move. No replacement.
        unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_WRITE_THROUGH) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xffff))
    }

    fn remove_if_stale(&self, name: &str) -> io::Result<()> {
        use std::os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle};
        use windows::core::PWSTR;
        use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
        use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT};
        use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
        use windows::Win32::Storage::FileSystem::{
            DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FileDispositionInfo, READ_CONTROL, SetFileInformationByHandle,
        };
        // Exclusive access also skips an open writer. Check and delete by
        // handle so a path change cannot redirect the deletion.
        let file = OpenOptions::new().access_mode((READ_CONTROL | FILE_READ_ATTRIBUTES | DELETE).0)
            .share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(self.0.join(name))?;
        let m = file.metadata()?;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || !stale(&m) {
            return Ok(());
        }
        let me = crate::win::pipe::current_user_sid().map_err(io::Error::other)?;
        let default_owner = crate::win::pipe::current_default_owner_sid().ok();
        let handle = HANDLE(file.as_raw_handle());
        let (mut owner, mut sd, mut sid) = (PSID::default(), PSECURITY_DESCRIPTOR::default(), PWSTR::null());
        // SAFETY: the handle stays open. The owner lives in sd until LocalFree.
        unsafe {
            GetSecurityInfo(handle, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut sd)).ok()?;
            let mine = !owner.0.is_null()
                && ConvertSidToStringSidW(owner, &mut sid).is_ok()
                && sid.to_string().is_ok_and(|s| owns_temporary_file(&s, &me, default_owner.as_deref()));
            let _ = LocalFree(Some(HLOCAL(sid.0.cast())));
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            if mine {
                let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
                SetFileInformationByHandle(handle, FileDispositionInfo, (&raw const info).cast(), std::mem::size_of_val(&info) as u32)?;
            }
        }
        Ok(())
    }

    fn remove(&self, tmp: &str) {
        let _ = fs::remove_file(self.0.join(tmp));
    }
}

// The checksum detects accidental damage, including copying a record under a
// different role or X key. On Windows it covers the ciphertext, so a damaged
// file is distinguishable from intact data DPAPI can no longer unlock.
fn checksum(name: &str, bytes: &[u8]) -> [u8; 32] {
    Sha256::new().chain_update(name.as_bytes()).chain_update(bytes).finalize().into()
}

const MAX_RECORD: usize = 4096;
type Secret = Zeroizing<Vec<u8>>;

fn read(folder: &Directory, name: &str, _repair: bool) -> Result<Option<(Secret, File)>, Failure> {
    let mut file = match folder.file(name, false) {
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
        if m.uid() != unsafe { libc::geteuid() } {
            return Err(Failure::Unreadable);
        }
        if m.mode() & 0o7777 != 0o600 {
            if !_repair {
                return Err(Failure::Unreadable);
            }
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(|_| Failure::Unreadable)?;
            if file.metadata().map_err(|_| Failure::Unreadable)?.mode() & 0o7777 != 0o600 {
                return Err(Failure::Unreadable);
            }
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
    Ok(Some((record, file)))
}

fn publish(folder: &Directory, name: &str, seed: &[u8], step: &impl Fn(&str)) -> Result<bool, Failure> {
    #[cfg(windows)]
    let sealed = crate::win::dpapi::protect(seed, name.as_bytes(), "Glide ML-DSA-65 identity").map_err(|_| Failure::Write)?;
    #[cfg(windows)]
    let seed = sealed.as_slice();
    if seed.len() + 32 > MAX_RECORD {
        return Err(Failure::Write);
    }
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| Failure::Random)?;
    let tmp = format!("{name}.{}.tmp", crate::util::hex(&nonce));
    let mut f = folder.file(&tmp, true).map_err(|_| Failure::Write)?;
    let result = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // A restrictive umask must not leave an unreadable permanent key.
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        step("opened");
        f.write_all(seed)?;
        step("partial");
        f.write_all(&checksum(name, seed))?;
        step("written");
        f.sync_all()?;
        drop(f);
        step("flushed");
        folder.publish(&tmp, name)?;
        step("linked");
        Ok::<_, io::Error>(())
    })();
    folder.remove(&tmp);
    match result {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => Err(Failure::Write),
    }
}

#[cfg(test)]
mod tests;

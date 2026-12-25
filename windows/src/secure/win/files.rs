//! Key and list on the disk: `Data` in the program's folder. Only SYSTEM and administrators can write
//! there, only the broker can read as well, and it inherits nothing. Both sides check that SYSTEM is the
//! owner, because an owner can always change who has access.

use super::io::{owner, Access, Handle};
use super::{is, ok, wide, Result, BROKER_SID, SYSTEM_SID};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::{SetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY};

pub const KEY: &str = "broker.key";
pub const LIST: &str = "viewers.json";

fn folder_access() -> String {
    format!("O:SYG:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;{BROKER_SID})")
}
fn file_access() -> String {
    format!("O:SYG:SYD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{BROKER_SID})")
}

/// `Data` beside this program.
pub fn folder() -> Result<PathBuf> {
    Ok(program()?.with_file_name("Data"))
}

/// Where the installer puts the program. Only administrators can write there.
pub fn home() -> Result<PathBuf> {
    let (mut buf, mut len) = ([0u16; 260], 520u32);
    let (key, name) = (wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion"), wide("ProgramFilesDir"));
    // From the registry: an environment variable can be set for one service.
    // SAFETY: both names end with 0; the buffer has the size that is passed.
    ok(unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) })
        .map_err(|e| format!("Program Files: {e}"))?;
    let text = String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]);
    Ok(Path::new(&text).join("Glide Secure"))
}

/// This program's own path. An error if it isn't in the one folder it may run from: any other could be one that
/// users can write to.
pub fn program() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| format!("own path: {e}"))?;
    let right = home()?;
    let own = exe.parent().unwrap_or(Path::new(""));
    if !own.as_os_str().eq_ignore_ascii_case(right.as_os_str()) {
        return Err(format!("it runs from {}, not from {}", own.display(), right.display()));
    }
    Ok(exe)
}

fn open(path: &Path, rights: u32, how: FILE_CREATION_DISPOSITION, flags: FILE_FLAGS_AND_ATTRIBUTES, access: Option<&Access>) -> windows::core::Result<Handle> {
    let (name, sa) = (wide(&path.to_string_lossy()), access.map(Access::attributes));
    // Never through a link.
    let flags = flags | FILE_FLAG_OPEN_REPARSE_POINT;
    let share = FILE_SHARE_READ | FILE_SHARE_DELETE;
    // SAFETY: name and access list outlive the call.
    unsafe { CreateFileW(PCWSTR(name.as_ptr()), rights, share, sa.as_ref().map(|s| s as *const _), how, flags, None) }.map(Handle)
}

/// Attributes and size.
fn about(h: &Handle) -> Result<(u32, u64)> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: a valid out pointer.
    unsafe { GetFileInformationByHandle(h.0, &mut i) }.map_err(|e| e.to_string())?;
    if i.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("it is a link".into());
    }
    Ok((i.dwFileAttributes, u64::from(i.nFileSizeHigh) << 32 | u64::from(i.nFileSizeLow)))
}

/// Creates the folder, or gives an existing one its owner and access list again. For the service.
pub fn prepare(folder: &Path) -> Result<()> {
    let failed = |e: &dyn std::fmt::Display| format!("{}: {e}", folder.display());
    let access = Access::new(&folder_access())?;
    let (name, sa) = (wide(&folder.to_string_lossy()), access.attributes());
    // SAFETY: name and access list outlive the call.
    match unsafe { CreateDirectoryW(PCWSTR(name.as_ptr()), Some(&sa)) } {
        Ok(()) => return Ok(()),
        Err(e) if is(&e, ERROR_ALREADY_EXISTS) => {}
        Err(e) => return Err(failed(&e)),
    }
    let rights = (READ_CONTROL | WRITE_DAC | WRITE_OWNER).0 | FILE_READ_ATTRIBUTES.0;
    let h = open(folder, rights, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None).map_err(|e| failed(&e))?;
    if about(&h).map_err(|e| failed(&e))?.0 & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Err(failed(&"not a folder"));
    }
    let (sid, acl) = access.parts()?;
    // SAFETY: owner and list point into `access`.
    ok(unsafe { SetSecurityInfo(h.0, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, Some(sid), None, Some(acl), None) })
        .map_err(|e| failed(&e))
}

/// None: there is no such file. A file that SYSTEM doesn't own, or a larger one, is an error.
pub fn read(folder: &Path, name: &str, max: usize) -> Result<Option<Vec<u8>>> {
    let failed = |e: &dyn std::fmt::Display| format!("{name}: {e}");
    let h = match open(&folder.join(name), FILE_GENERIC_READ.0, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) {
        Err(e) if is(&e, ERROR_FILE_NOT_FOUND) => return Ok(None),
        h => h.map_err(|e| failed(&e))?,
    };
    let by = owner(&h, SE_FILE_OBJECT).map_err(|e| failed(&e))?;
    if by != SYSTEM_SID {
        return Err(failed(&format!("it belongs to {by}")));
    }
    let (kind, size) = about(&h).map_err(|e| failed(&e))?;
    if kind & FILE_ATTRIBUTE_DIRECTORY.0 != 0 || size > max as u64 {
        return Err(failed(&"not a file of ours"));
    }
    let (mut bytes, mut at) = (vec![0u8; size as usize], 0);
    while at < bytes.len() {
        let mut n = 0;
        // SAFETY: the buffer is valid for its length.
        unsafe { ReadFile(h.0, Some(&mut bytes[at..]), Some(&mut n), None) }.map_err(|e| failed(&e))?;
        if n == 0 {
            return Err(failed(&"it ends early"));
        }
        at += n as usize;
    }
    Ok(Some(bytes))
}

/// For one program at a time, until this is dropped. None: another one has it. Nobody but administrators and SYSTEM may open
/// the file: whoever could read one that was left behind after a power cut could keep all others away.
pub fn alone(path: &Path) -> Result<Option<Handle>> {
    let access = Access::new("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)")?;
    let (name, sa) = (wide(&path.to_string_lossy()), access.attributes());
    // Windows deletes it, whatever ends this program.
    let flags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT;
    // SAFETY: name and access list outlive the call.
    match unsafe { CreateFileW(PCWSTR(name.as_ptr()), GENERIC_WRITE.0 | DELETE.0, FILE_SHARE_NONE, Some(&sa), OPEN_ALWAYS, flags, None) } {
        Ok(h) => Ok(Some(Handle(h))),
        Err(e) if is(&e, ERROR_SHARING_VIOLATION) => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// How long it waits for somebody who reads the old file.
const READERS: Duration = Duration::from_millis(100);

/// The whole new file or the old one, never half of it. For the service.
pub fn write(folder: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let failed = |e: &dyn std::fmt::Display| format!("{name}: {e}");
    let (to, new) = (folder.join(name), folder.join(format!("{name}.new")));
    let _ = std::fs::remove_file(&new);
    let access = Access::new(&file_access())?;
    let h = open(&new, FILE_GENERIC_WRITE.0, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, Some(&access)).map_err(|e| failed(&e))?;
    let (mut rest, wto, wnew) = (bytes, wide(&to.to_string_lossy()), wide(&new.to_string_lossy()));
    // SAFETY: the buffer is valid for its length, both names end with 0.
    unsafe {
        while !rest.is_empty() {
            let mut n = 0;
            WriteFile(h.0, Some(rest), Some(&mut n), None).map_err(|e| failed(&e))?;
            rest = &rest[(n as usize).min(rest.len())..];
        }
        FlushFileBuffers(h.0).map_err(|e| failed(&e))?;
        drop(h);
    }
    let start = Instant::now();
    loop {
        // SAFETY: both names end with 0.
        match unsafe { MoveFileExW(PCWSTR(wnew.as_ptr()), PCWSTR(wto.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } {
            // The broker reads it just now.
            Err(e) if (is(&e, ERROR_ACCESS_DENIED) || is(&e, ERROR_SHARING_VIOLATION)) && start.elapsed() < READERS => std::thread::sleep(Duration::from_millis(10)),
            r => return r.map_err(|e| failed(&e)),
        }
    }
}

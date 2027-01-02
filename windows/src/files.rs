//! File transfer (docs/PROTOCOL.md §6), platform independent so it is unit-tested anywhere:
//!
//! - path sanitizing (`sanitize_path`) and offer validation (`validate_offer`): every received
//!   name is untrusted;
//! - the receiver (`Incoming`): temp file → SHA-256 verify → rename, never overwriting, marked
//!   as downloaded (`mark_downloaded`: Mark-of-the-Web on Windows);
//! - the sender (`collect`, `Outgoing`): directory walk that refuses symlinks/special files,
//!   chunking + hashing;
//! - `Service`: runs one outgoing and one incoming transfer at a time for a connection, with
//!   FileAck flow control, over any transport (`SendFn`). `win::files` adds drag & drop,
//!   notifications and the UI for the viewer, `host::files` serves a session of the host.
//!
//! Received files are never opened or executed.

use crate::protocol::{FileEntry, FileMsg, FILE_CAPS_RECEIVE, FILE_CAPS_RESUME, FILE_CAPS_SEND, FILE_CHUNK_MAX, FILE_HOST_FETCH_ID_BIT, FILE_HOST_ID_BIT, FILE_SEND_WINDOW, FILE_WINDOW};
use crate::copied::{LOCKED, LOCK_ASKED_EVERY};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod kept;
mod progress;
pub mod staging;
#[cfg(test)]
mod kept_tests;
use kept::{Kept, KeptIn, KeptOut, Who};
pub use progress::{progress_line, Progress};

/// Status / reason codes of FileAnswer, FileCancel and FilePullResult (§6).
pub mod status {
    pub const OK: u8 = 0;
    pub const DECLINED: u8 = 1;
    pub const TOO_LARGE: u8 = 2;
    pub const BAD_NAME: u8 = 3;
    pub const BUSY: u8 = 4;
    pub const NO_SPACE: u8 = 5;
    pub const IO: u8 = 6;
    pub const CANCELLED: u8 = 7;
    pub const VERIFY: u8 = 8;
    pub const PROTOCOL: u8 = 9;
    pub const SOURCE_CHANGED: u8 = 10;
    pub const NOTHING: u8 = 11;
    /// FileResumeAt: not now, ask again (§6.9).
    pub const LATER: u8 = 12;
    /// The operating system doesn't let the person signed in there have it (§15).
    pub const NO_ACCESS: u8 = 13;

    pub fn text(s: u8) -> &'static str {
        match s {
            OK => "ok",
            DECLINED => "declined",
            TOO_LARGE => "too large",
            BAD_NAME => "unsafe file name",
            BUSY => "another transfer is in progress",
            NO_SPACE => "disk full",
            IO => "I/O error",
            CANCELLED => "cancelled",
            VERIFY => "verification failed",
            PROTOCOL => "protocol error",
            SOURCE_CHANGED => "a file changed while it was being sent",
            NOTHING => "nothing to send",
            LATER => "not now",
            NO_ACCESS => "no access",
            _ => "error",
        }
    }
}

/// A failed step: (status code, human-readable detail).
pub type Fail = (u8, String);

// ------------------------------------------------------------------ names

pub const MAX_PATH_BYTES: usize = 4096;
pub const MAX_DEPTH: usize = 32;
/// Sanitized components are cut to this many UTF-8 bytes (room for " (9999)" and a "_" prefix
/// under the 255-unit limit of NTFS/APFS).
pub const MAX_COMPONENT_BYTES: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathError {
    Empty,
    TooLong,
    Absolute,
    TooDeep,
    EmptyComponent,
    DotComponent,
}

impl std::fmt::Display for PathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PathError::Empty => "empty path",
            PathError::TooLong => "path too long",
            PathError::Absolute => "absolute path",
            PathError::TooDeep => "too deeply nested",
            PathError::EmptyComponent => "empty path component",
            PathError::DotComponent => "'.' or '..' in path",
        })
    }
}

/// Bidi overrides, zero-width and other invisible format characters (extension spoofing).
fn is_format_char(c: char) -> bool {
    matches!(c as u32, 0x061C | 0xFEFF | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x2069)
}

/// Text the other computer sent, safe to show and to log: one short line, without characters that
/// control the terminal or reorder text.
pub(crate) fn peer_text(s: &str) -> String {
    let line = s.split(|c: char| c.is_control()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    line.chars().filter(|&c| !is_format_char(c)).take(300).collect::<String>().trim().to_string()
}

/// Windows device names (also with an extension: "con.txt").
fn is_reserved(base: &str) -> bool {
    let up = base.to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&up.as_str()) {
        return true;
    }
    ["COM", "LPT"].iter().any(|p| {
        up.strip_prefix(p).is_some_and(|rest| {
            let mut it = rest.chars();
            matches!((it.next(), it.next()), (Some(c), None) if c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'))
        })
    })
}

fn trim_trailing(s: &str) -> String {
    let t = s.trim_end_matches(['.', ' ']);
    if t.is_empty() {
        "_".into()
    } else {
        t.into()
    }
}

/// One received path component → a name that is safe on Windows and macOS (§6.3).
pub fn sanitize_component(c: &str) -> String {
    let mapped: String = c
        .chars()
        .map(|ch| if (ch as u32) < 0x20 || ch == '\u{7f}' || "\\:*?\"<>|".contains(ch) || is_format_char(ch) { '_' } else { ch })
        .collect();
    let mut s = trim_trailing(&mapped);
    if is_reserved(s.split('.').next().unwrap_or("").trim_end_matches(' ')) {
        s.insert(0, '_');
    }
    if s.len() > MAX_COMPONENT_BYTES {
        let ext = match s.rfind('.') {
            Some(i) if i > 0 && s.len() - i <= 32 => s[i..].to_string(),
            _ => String::new(),
        };
        let stem = &s[..s.len() - ext.len()];
        let mut cut = MAX_COMPONENT_BYTES - ext.len();
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        s = trim_trailing(&format!("{}{}", &stem[..cut], ext));
        // Cutting can expose a device name ("CON" + 197 spaces + "x" -> "CON"): check again.
        if is_reserved(s.split('.').next().unwrap_or("").trim_end_matches(' ')) {
            s.insert(0, '_');
        }
    }
    s
}

/// A wire path ('/'-separated, relative) → safe components, or an error for paths that must be
/// refused outright (traversal, absolute, too long/deep).
pub fn sanitize_path(p: &str) -> Result<Vec<String>, PathError> {
    if p.is_empty() {
        return Err(PathError::Empty);
    }
    if p.len() > MAX_PATH_BYTES {
        return Err(PathError::TooLong);
    }
    let b = p.as_bytes();
    if b[0] == b'/' || b[0] == b'\\' || (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()) {
        return Err(PathError::Absolute);
    }
    let comps: Vec<&str> = p.split('/').collect();
    if comps.len() > MAX_DEPTH {
        return Err(PathError::TooDeep);
    }
    for c in &comps {
        if c.is_empty() {
            return Err(PathError::EmptyComponent);
        }
        if *c == "." || *c == ".." {
            return Err(PathError::DotComponent);
        }
    }
    Ok(comps.iter().map(|c| sanitize_component(c)).collect())
}

/// Collision rename: ("a.txt", 2) → "a (2).txt"; folders and dotfiles get the suffix at the end.
pub fn with_suffix(name: &str, n: u32, is_dir: bool) -> String {
    if n <= 1 {
        return name.to_string();
    }
    match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => format!("{} ({n}){}", &name[..i], &name[i..]),
        _ => format!("{name} ({n})"),
    }
}

// ------------------------------------------------------------------ offers

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_total_bytes: u64,
    pub max_files: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_total_bytes: 8 << 30, max_files: 10_000 }
    }
}

impl Limits {
    /// Upper bounds for local settings. A config file can specify an exact byte count,
    /// including a smaller transfer than the Settings window can express in GB.
    pub const MAX_CONFIGURED: Self = Self { max_total_bytes: 16_384 << 30, max_files: 1_000_000 };

    pub fn min(self, o: Limits) -> Limits {
        Limits { max_total_bytes: self.max_total_bytes.min(o.max_total_bytes), max_files: self.max_files.min(o.max_files) }
    }
}

/// Transfer ids: the host's have bit 31 set, the viewer's don't; 0 is invalid.
pub fn id_is_hosts(id: u32) -> bool {
    id & FILE_HOST_ID_BIT != 0
}

/// Checks a received offer; returns the sanitized components of every file.
pub fn validate_offer(id: u32, total: u64, files: &[FileEntry], limits: &Limits, from_host: bool) -> Result<Vec<Vec<String>>, Fail> {
    if id == 0 || id_is_hosts(id) != from_host || crate::paste::End::Viewer.is_fetch(id) {
        return Err((status::PROTOCOL, "transfer id outside the sender's range".into()));
    }
    if files.is_empty() {
        return Err((status::PROTOCOL, "empty offer".into()));
    }
    let sum = files.iter().try_fold(0u64, |a, f| a.checked_add(f.size));
    if sum != Some(total) {
        return Err((status::PROTOCOL, "file sizes don't add up to the total".into()));
    }
    if files.len() as u64 > limits.max_files as u64 {
        return Err((status::TOO_LARGE, format!("{} files (limit {})", files.len(), limits.max_files)));
    }
    if total > limits.max_total_bytes {
        return Err((status::TOO_LARGE, format!("{} (limit {})", human_bytes(total), human_bytes(limits.max_total_bytes))));
    }
    let mut rel = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        match sanitize_path(&f.path) {
            Ok(c) => rel.push(c),
            Err(e) => return Err((status::BAD_NAME, format!("file {}: {e}", i + 1))),
        }
    }
    // A name can't be both a file and a folder (case-insensitively, as on Windows/macOS).
    if let Some(c) = file_folder_conflict(&rel) {
        return Err((status::BAD_NAME, format!("'{}' is both a file and a folder", c.join("/"))));
    }
    Ok(rel)
}

/// The first file whose path is also a folder of another file (case-insensitively), if any.
/// Sorted keys plus one binary search per file: O(n log n) in time and O(total bytes) in memory.
/// (Collecting every folder prefix in a set costs O(depth²·length) per file, which a hostile
/// 10 000-file, 4 KiB-path offer turns into ~1 GB and seconds of work.)
fn file_folder_conflict(rel: &[Vec<String>]) -> Option<&Vec<String>> {
    let mut keys: Vec<(String, usize)> = rel.iter().enumerate().map(|(i, c)| (c.join("/").to_lowercase(), i)).collect();
    keys.sort_unstable();
    for (k, i) in &keys {
        let dir = format!("{k}/");
        let at = keys.partition_point(|(o, _)| o.as_str() < dir.as_str());
        if keys.get(at).is_some_and(|(o, _)| o.starts_with(&dir)) {
            return Some(&rel[*i]);
        }
    }
    None
}

/// Latest modification time a receiver applies: 9999-12-31T23:59:59.999Z.
pub const MAX_MTIME_MS: i64 = 253_402_300_799_999;

/// An offer's `mtime_ms` as a time to apply, or None (unknown, negative or absurd: ignored).
pub fn mtime_from_ms(ms: i64) -> Option<SystemTime> {
    if !(1..=MAX_MTIME_MS).contains(&ms) {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::from_millis(ms as u64))
}

pub fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if n < 1000 {
        return format!("{n} bytes");
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.0} {}", U[i])
    }
}

pub fn count_files(n: u32) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

// ------------------------------------------------------------------ receiving

/// Marks a received file (or folder) as downloaded from the internet. Windows: the
/// `Zone.Identifier` stream with ZoneId=3 (Mark-of-the-Web), so SmartScreen / Office Protected
/// View treat it like a browser download.
pub fn mark_downloaded(path: &Path, is_dir: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        if is_dir {
            return Ok(());
        }
        let mut s = path.as_os_str().to_owned();
        s.push(":Zone.Identifier");
        fs::write(PathBuf::from(s), b"[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=glide:remote\r\n")
    }
    #[cfg(not(windows))]
    {
        let _ = (path, is_dir);
        Ok(())
    }
}

pub type MarkFn = fn(&Path, bool) -> io::Result<()>;

/// Received data is written to `<PART_PREFIX><id>-<index>-<random><PART_SUFFIX>` in the
/// receiver's own staging folder `<download folder>/<STAGING_DIR>`, then renamed into its final
/// folder (same volume). Only the receiver writes there, so cleaning up can never remove a
/// received or a user's file, whatever its name. The folder is removed again once empty.
/// `.tmp`: OneDrive and iCloud Drive leave such files alone, and take the finished one when it gets its name.
const STAGING_DIR: &str = ".glide-staging";
const PART_PREFIX: &str = ".glide-";
const PART_SUFFIX: &str = ".tmp";
/// Until 0.9.8.
const PART_SUFFIX_OLD: &str = ".part";
/// Temp files untouched this long are leftovers of a crashed transfer (`Incoming::new` removes them).
const STALE_PART_AGE: Duration = Duration::from_secs(10 * 60 + kept::KEEP_FOR.as_secs());

fn part_options() -> fs::OpenOptions {
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_WRITE, FILE_SHARE_READ};
        // Nobody else can write, rename or delete it between verification and the rename, which
        // goes through this handle (DELETE access).
        o.access_mode(FILE_GENERIC_WRITE.0 | DELETE.0).share_mode(FILE_SHARE_READ.0);
    }
    o
}

/// Creates folders for received files: on Linux closed to the computer's other users.
fn folder_builder() -> fs::DirBuilder {
    #[allow(unused_mut)] // only changed on Unix
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b
}

/// Creates the folder for received files, if it isn't there yet.
pub fn create_download_dir(dir: &Path) -> io::Result<()> {
    folder_builder().recursive(true).create(dir)
}

/// `root`'s staging folder, created if needed. Must be a real folder (not a link or junction).
fn ensure_staging(root: &Path) -> io::Result<PathBuf> {
    let d = root.join(STAGING_DIR);
    match folder_builder().create(&d) {
        Ok(()) => {
            #[cfg(windows)]
            hide(&d);
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let m = fs::symlink_metadata(&d)?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err(io::Error::other(format!("{STAGING_DIR} is not a folder")));
    }
    // In a folder that others can write to, it could be theirs, and so would be what is in it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: no arguments, can't fail.
        let me = unsafe { libc::geteuid() };
        let seen = |m: &fs::Metadata| (m.uid(), m.gid(), m.mode() & 0o7777);
        let mut m = m;
        if m.uid() == me && m.mode() & 0o022 != 0 {
            let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
            m = fs::symlink_metadata(&d)?;
        }
        if !staging_is_safe(me, seen(&m), seen(&fs::metadata(root)?)) {
            return Err(io::Error::other(format!("{STAGING_DIR} belongs to somebody else")));
        }
    }
    Ok(d)
}

/// May parts be written in this staging folder? (owner, group, mode), also of the folder it is in.
/// Only the user may be able to change it. A drive without permissions of its own (exFAT, NTFS, some network
/// drives) gives every folder the same ones: there it may be as open as the folder that the files end up in,
/// because whoever can change that one can change the finished files as well. Not in a folder like `/tmp`,
/// where each user's things are safe from the others.
#[cfg(unix)]
fn staging_is_safe(me: u32, staging: (u32, u32, u32), root: (u32, u32, u32)) -> bool {
    (staging.0 == me && staging.2 & 0o022 == 0) || (staging == root && root.2 & 0o1000 == 0)
}

/// Removes `root`'s staging folder if it is empty (it stays while anything is in it).
fn remove_staging_if_empty(root: &Path) {
    let _ = fs::remove_dir(root.join(STAGING_DIR));
}

#[cfg(windows)]
fn hide(p: &Path) {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
    if let Ok(w) = verbatim(p) {
        let w = [w, vec![0]].concat();
        let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_HIDDEN) };
    }
}

fn create_part(dir: &Path, id: u32, index: u32) -> io::Result<(PathBuf, File)> {
    for _ in 0..8 {
        let mut r = [0u8; 4];
        getrandom::fill(&mut r).map_err(|e| io::Error::other(format!("OS RNG unavailable: {e}")))?;
        let tmp = dir.join(format!("{PART_PREFIX}{id:08x}-{index}-{:08x}{:08x}{PART_SUFFIX}", staging::tag(), u32::from_le_bytes(r)));
        match part_options().open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free temp file name"))
}

/// A temp file name this code generates: `.glide-<8 hex>-<index>-<16 hex>.tmp`, or an older one, with `.part` and
/// without the last number. Anything else (e.g. a received file named `.glide-x.part`) is not.
fn is_part_name(name: &str) -> bool {
    let Some(mid) = name.strip_prefix(PART_PREFIX).and_then(|n| n.strip_suffix(PART_SUFFIX).or_else(|| n.strip_suffix(PART_SUFFIX_OLD))) else { return false };
    let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
    let fields: Vec<&str> = mid.split('-').collect();
    let index_ok = |s: &str| !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit());
    match fields[..] {
        [id, index] => hex(id, 8) && index_ok(index),
        [id, index, rand] => hex(id, 8) && index_ok(index) && hex(rand, 16),
        _ => false,
    }
}

/// Removes temp files (not links or folders) older than `age` from `root`'s staging folder only:
/// what a crash left behind. Nothing in `root` itself is ever touched. Then removes the staging
/// folder if that left it empty.
fn sweep_stale_parts(root: &Path, age: Duration) {
    let now = SystemTime::now();
    sweep(root, &|_, m| m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|d| d >= age));
}

/// The same for the temp files that `stale` picks.
fn sweep(root: &Path, stale: &dyn Fn(&str, &fs::Metadata) -> bool) {
    let dir = root.join(STAGING_DIR);
    // Not a real folder (a link or junction someone put there): not ours, never followed.
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
        return;
    }
    for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str().filter(|n| is_part_name(n)) else { continue };
        // DirEntry::metadata doesn't follow links.
        if e.metadata().is_ok_and(|m| m.is_file() && stale(name, &m)) && fs::remove_file(e.path()).is_ok() {
            eprintln!("files: removed a stale incomplete file");
        }
    }
    remove_staging_if_empty(root);
}

/// `\\?\` form of `p` (absolute), so Win32 calls taking it aren't limited to MAX_PATH.
#[cfg(windows)]
pub(crate) fn verbatim(p: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let abs: Vec<u16> = std::path::absolute(p)?.as_os_str().encode_wide().collect();
    let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    Ok(if abs.starts_with(&w(r"\\?\")) || abs.starts_with(&w(r"\\.\")) {
        abs
    } else if abs.starts_with(&w(r"\\")) {
        [w(r"\\?\UNC\"), abs[2..].to_vec()].concat()
    } else {
        [w(r"\\?\"), abs].concat()
    })
}

/// Renames the open temp file to `to`, failing (AlreadyExists) instead of replacing anything.
#[cfg(windows)]
fn rename_noreplace(file: &File, _from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FileRenameInfo, SetFileInformationByHandle, FILE_RENAME_INFO};
    let name = verbatim(to)?;
    let head = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = head + (name.len() + 1) * 2;
    let mut buf = vec![0u64; size.div_ceil(8)]; // 8-aligned, zeroed: ReplaceIfExists = FALSE, no root
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buf` holds the header plus the name and its terminator; the handle is open with
    // DELETE access (part_options).
    unsafe {
        (*info).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(), name.len());
        SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileRenameInfo, info.cast(), size as u32)
    }
    .map_err(|e| {
        // A Win32 error as HRESULT (0x8007xxxx) → the plain code, so ERROR_ALREADY_EXISTS maps to
        // ErrorKind::AlreadyExists.
        let hr = e.code().0 as u32;
        io::Error::from_raw_os_error((if hr & 0xFFFF_0000 == 0x8007_0000 { hr & 0xFFFF } else { hr }) as i32)
    })
}

/// Renames the temp file to `to`, failing (AlreadyExists) instead of replacing anything.
#[cfg(not(windows))]
fn rename_noreplace(_file: &File, from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if let Some(r) = renameat2_noreplace(from, to) {
        return r;
    }
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

/// Also on a USB stick, which has no hard links. None = this file system or kernel doesn't know how.
#[cfg(target_os = "linux")]
fn renameat2_noreplace(from: &Path, to: &Path) -> Option<io::Result<()>> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
    let (Ok(f), Ok(t)) = (c(from), c(to)) else { return Some(Err(io::ErrorKind::InvalidInput.into())) };
    // SAFETY: both are NUL-terminated and outlive the call.
    if unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Some(Ok(()));
    }
    let e = io::Error::last_os_error();
    (!matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS))).then_some(Err(e))
}

/// File types Explorer acts on just by listing or selecting them (icons or targets fetched from a
/// path the file names, possibly `\\attacker\share`, which can leak the user's NTLM hash). The
/// Windows receiver saves them with `.txt` appended, so they are inert until the user renames them.
const EXPLORER_ACTIVE_EXTENSIONS: &[&str] = &[
    // `pif` is a shortcut too (the `.lnk` handler; CVE-2010-2568).
    "url", "lnk", "pif", "scf", "library-ms", "searchconnector-ms", "search-ms", "settingcontent-ms", "website", "appref-ms",
    // Theme files: Explorer's preview loads their wallpaper/cursor paths (CVE-2023-38146 class).
    "theme", "themepack", "deskthemepack", "msstyles",
];

/// A `.{CLSID}` extension (`name.{20D04FE0-3AEA-1069-A2D8-08002B30309D}`): Explorer opens such a
/// folder as that shell object (a junction point), and hides the extension of such a file.
fn clsid_extension(ext: &str) -> bool {
    let b = ext.as_bytes();
    b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && b[1..37].iter().enumerate().all(|(i, &c)| if [8, 13, 18, 23].contains(&i) { c == b'-' } else { c.is_ascii_hexdigit() })
}

/// `name` as the Windows receiver saves a file: `desktop.ini`, `EXPLORER_ACTIVE_EXTENSIONS` and
/// `.{CLSID}` extensions get `.txt` appended. Not part of `sanitize_component`, which both
/// platforms share byte for byte.
pub fn inert_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e);
    if lower == "desktop.ini" || ext.is_some_and(|e| EXPLORER_ACTIVE_EXTENSIONS.contains(&e) || clsid_extension(e)) {
        format!("{name}.txt")
    } else {
        name.to_string()
    }
}

/// `name` as the Windows receiver saves a folder: a `.{CLSID}` extension gets `_` appended, so
/// the folder is a plain folder, not a shell junction.
pub fn inert_dir_name(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, e)) if clsid_extension(e) => format!("{name}_"),
        _ => name.to_string(),
    }
}

/// Renames file or folder `from` to `to`, failing (AlreadyExists) instead of replacing anything.
#[cfg(windows)]
pub(crate) fn rename_dir_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
    let (f, t) = (verbatim(from)?, verbatim(to)?);
    let (f, t) = ([f, vec![0]].concat(), [t, vec![0]].concat());
    // SAFETY: both are NUL-terminated wide strings that outlive the call. No REPLACE_EXISTING.
    unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), MOVE_FILE_FLAGS(0)) }.map_err(|e| {
        let hr = e.code().0 as u32;
        io::Error::from_raw_os_error((if hr & 0xFFFF_0000 == 0x8007_0000 { hr & 0xFFFF } else { hr }) as i32)
    })
}

/// Renames `from` to `to` unless `to` exists.
#[cfg(not(windows))]
pub(crate) fn rename_dir_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if let Some(r) = renameat2_noreplace(from, to) {
        return r;
    }
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    fs::rename(from, to)
}

/// Moves `tmp` (open as `file`) to `dir/name`, or `dir/name (2)` … if taken. Never replaces anything.
fn finalize(file: &File, tmp: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    for n in 1..=9999 {
        let cand = dir.join(with_suffix(name, n, false));
        if fs::symlink_metadata(&cand).is_ok() {
            continue;
        }
        match rename_noreplace(file, tmp, &cand) {
            Ok(()) => return Ok(cand),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free file name"))
}

/// Free bytes (for this user) on the volume holding `dir` or its nearest existing parent;
/// None if unknown.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut p = dir;
        while !p.is_dir() {
            p = p.parent()?;
        }
        let mut w: Vec<u16> = p.as_os_str().encode_wide().collect();
        if w.last() != Some(&(b'\\' as u16)) {
            w.push(b'\\' as u16); // required for UNC roots
        }
        w.push(0);
        let mut free = 0u64;
        unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) }.ok()?;
        Some(free)
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut p = dir;
        while !p.is_dir() {
            p = p.parent()?;
        }
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        // SAFETY: all zeros is a valid value of this plain struct.
        let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: the path is NUL-terminated, and `v` is what the call fills.
        // Some network and FUSE file systems say 0 of 0: unknown.
        (unsafe { libc::statvfs(c.as_ptr(), &mut v) } == 0 && v.f_blocks > 0).then(|| v.f_bavail as u64 * v.f_frsize as u64)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = dir;
        None
    }
}

/// Headroom beyond the offer's bytes: file system overhead (≥ one cluster per file) plus a margin.
fn space_needed(total: u64, files: usize) -> u64 {
    total.saturating_add(64 << 20).saturating_add(files as u64 * 4096)
}

/// Before accepting an offer: remove crash leftovers from `dir` (they may be what fills the disk),
/// then check there is room for it. `free` is `free_space` (injectable for tests).
fn check_room(dir: &Path, total: u64, files: usize, free: &dyn Fn(&Path) -> Option<u64>) -> Result<(), Fail> {
    sweep_stale_parts(dir, STALE_PART_AGE);
    let need = space_needed(total, files);
    match free(dir) {
        Some(f) if f < need => Err((status::NO_SPACE, format!("not enough free space ({} needed, {} free)", human_bytes(need), human_bytes(f)))),
        _ => Ok(()),
    }
}

/// A flush of already renamed (visible) files failed.
fn saved_flush_fail(e: &io::Error) -> Fail {
    io_fail("files were saved, but writing them to disk failed (they may be incomplete)", e)
}

fn io_fail(what: &str, e: &io::Error) -> Fail {
    let st = if e.kind() == io::ErrorKind::StorageFull { status::NO_SPACE } else { status::IO };
    (st, format!("{what}: {e}"))
}

struct Current {
    tmp: PathBuf,
    dir: PathBuf,
    file: File,
    written: u64,
    hash: Sha256,
}

/// One incoming transfer, written under `root`. Files are written to a hidden temp file in their
/// final folder, verified (size + SHA-256), marked, then renamed into place without
/// overwriting. Each top-level folder of the offer becomes a new folder, so nothing is ever
/// merged into an existing folder. It is created as "Photos (incomplete)" and renamed to
/// "Photos" ("Photos (2)" if taken) once its last file arrived: a transfer cut off at any point,
/// or a rename that fails (a scanner holding a handle), leaves it marked incomplete.
pub struct Incoming {
    pub id: u32,
    root: PathBuf,
    staging: staging::Staging,
    entries: Vec<FileEntry>,
    fingerprint: OnceLock<[u8; 32]>,
    rel: Vec<Vec<String>>,
    /// Top-level folder (as offered) → its folder on disk, while it is still incomplete.
    tops: HashMap<String, String>,
    /// Top-level folder → index of its last file.
    top_last: HashMap<String, usize>,
    cur: Option<Current>,
    next: u32,
    received: u64,
    total: u64,
    /// Top-level items created (files and folders), in order.
    pub saved: Vec<PathBuf>,
    mark: MarkFn,
    /// Small completed (verified, renamed) files not flushed to disk yet. Their handles stay open
    /// (which keeps others from changing them), so they are flushed together, and closed, soon:
    /// see `flush_saved`. Files of `SYNC_NOW_BYTES` or more are flushed before their rename.
    unsynced: Vec<File>,
    /// When the oldest of `unsynced` was saved.
    unsynced_since: Option<Instant>,
    sync_batch: usize,
    sync_age: Duration,
    /// Completed files that `transferred` already told about (an earlier connection's).
    told: usize,
    /// `root` is a path through this folder, which stays open (§15.4).
    target: Option<Target>,
}

/// An open folder that a transfer goes into.
pub struct Target {
    /// A path that leads to it whatever happens to its name.
    pub dir: PathBuf,
    /// Where the user finds it.
    pub shown: PathBuf,
    /// It is open for as long as this lives.
    pub open: Box<dyn std::any::Any + Send>,
    /// Asked before each file: why nothing more may go into it.
    pub still: Box<dyn Fn() -> Result<(), &'static str> + Send>,
}

/// Files at least this big are flushed (and closed) on their own, before the rename.
const SYNC_NOW_BYTES: u64 = 1 << 20;
/// Most small saved files waiting for one flush pass...
const SYNC_BATCH: usize = 64;
/// ...and the longest one waits (checked on each chunk and file end).
const SYNC_MAX_AGE: Duration = Duration::from_secs(2);
/// The longest of the waits, each twice the one before, for a folder that can't get its name yet. Only Windows refuses
/// that for an open file.
const RENAME_WAIT_MAX: Duration = Duration::from_millis(if cfg!(windows) { 3200 } else { 400 });
/// Threads flushing a batch (FlushFileBuffers / fsync calls overlap).
const SYNC_THREADS: usize = 8;

/// Flushes every file to disk (in parallel), returning the first error.
fn sync_files(files: Vec<File>) -> io::Result<()> {
    if files.len() <= 1 {
        return files.iter().try_for_each(File::sync_all);
    }
    let per = files.len().div_ceil(SYNC_THREADS);
    std::thread::scope(|s| {
        let workers: Vec<_> = files.chunks(per).map(|part| s.spawn(move || part.iter().try_for_each(File::sync_all))).collect();
        workers.into_iter().map(|w| w.join().unwrap_or_else(|_| Err(io::Error::other("flush thread panicked")))).collect::<io::Result<Vec<()>>>()
    })?;
    Ok(())
}

impl Incoming {
    pub fn new(id: u32, root: &Path, entries: Vec<FileEntry>, rel: Vec<Vec<String>>, mark: MarkFn) -> io::Result<Incoming> {
        create_download_dir(root)?;
        let total = entries.iter().map(|e| e.size).sum();
        let top_last = rel.iter().enumerate().filter(|(_, r)| r.len() > 1).map(|(i, r)| (r[0].clone(), i)).collect();
        Ok(Incoming {
            id,
            root: root.to_path_buf(),
            staging: staging::Staging::new(root),
            entries,
            fingerprint: OnceLock::new(),
            rel,
            tops: HashMap::new(),
            top_last,
            cur: None,
            next: 0,
            received: 0,
            total,
            saved: Vec::new(),
            mark,
            unsynced: Vec::new(),
            unsynced_since: None,
            sync_batch: SYNC_BATCH,
            sync_age: SYNC_MAX_AGE,
            told: 0,
            target: None,
        })
    }

    /// The folder it goes into and what is there now, as the user finds them.
    fn shown(&self) -> (PathBuf, Vec<PathBuf>) {
        let Some(t) = &self.target else { return (self.root.clone(), self.saved.clone()) };
        (t.shown.clone(), self.saved.iter().map(|p| p.strip_prefix(&self.root).map_or_else(|_| p.clone(), |rest| t.shown.join(rest))).collect())
    }

    /// Where it is: the file that is next to complete, and how much of it is here (§6.9).
    pub fn position(&self) -> (u32, u64) {
        (self.next, self.cur.as_ref().map_or(0, |c| c.written))
    }

    /// What the other side calls this transfer by (§6.9). A long list takes a moment, so it is hashed once.
    fn fingerprint(&self) -> &[u8; 32] {
        self.fingerprint.get_or_init(|| FileMsg::Offer { id: self.id, total_bytes: self.total, files: self.entries.clone() }.fingerprint())
    }

    /// The connection is gone, but the transfer may go on: what is complete is flushed to disk, and the list is
    /// hashed before it is in the store, where others would wait for that.
    fn pause(&mut self) {
        self.fingerprint();
        if let Err((s, _)) = self.flush_saved(true) {
            eprintln!("files: can't keep what has arrived: {}", status::text(s));
        }
    }

    pub fn received(&self) -> u64 {
        self.received
    }
    pub fn total(&self) -> u64 {
        self.total
    }
    pub fn file_count(&self) -> u32 {
        self.entries.len() as u32
    }

    fn dir_for(&mut self, index: usize) -> io::Result<PathBuf> {
        let comps = self.rel[index].clone();
        if comps.len() == 1 {
            return Ok(self.root.clone());
        }
        let top = &comps[0];
        if !self.tops.contains_key(top) {
            let mut n = 1;
            let incomplete = format!("{} (incomplete)", inert_dir_name(top));
            let made = loop {
                let cand = with_suffix(&incomplete, n, true);
                let p = self.root.join(&cand);
                if fs::symlink_metadata(&p).is_err() {
                    match folder_builder().create(&p) {
                        Ok(()) => break cand,
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e),
                    }
                }
                n += 1;
                if n > 9999 {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free folder name"));
                }
            };
            let p = self.root.join(&made);
            if let Err(e) = (self.mark)(&p, true) {
                eprintln!("files: cannot mark an item as downloaded: {}", e.kind());
            }
            self.saved.push(p);
            self.tops.insert(top.clone(), made);
        }
        let mut d = self.root.join(&self.tops[top]);
        for c in &comps[1..comps.len() - 1] {
            d.push(inert_dir_name(c));
            match folder_builder().create(&d) {
                Ok(()) => {
                    if let Err(e) = (self.mark)(&d, true) {
                        eprintln!("files: cannot mark a folder as downloaded: {}", e.kind());
                    }
                }
                // Existing (e.g. "X" vs "x" on a case-insensitive disk): must be a real folder, not a link.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(d)
    }

    fn open(&mut self, index: u32) -> Result<(), Fail> {
        if let Some(t) = &self.target {
            (t.still)().map_err(|why| (status::DECLINED, why.to_string()))?;
        }
        let dir = self.dir_for(index as usize).map_err(|e| io_fail("cannot create folder", &e))?;
        let (tmp, file) = self.staging.part(self.id, index).map_err(|e| io_fail("cannot create file", &e))?;
        self.cur = Some(Current { tmp, dir, file, written: 0, hash: Sha256::new() });
        Ok(())
    }

    fn check_index(&self, index: u32) -> Result<(), Fail> {
        if index != self.next || index as usize >= self.entries.len() {
            return Err((status::PROTOCOL, format!("data for file {index}, expected {}", self.next)));
        }
        Ok(())
    }

    pub fn chunk(&mut self, index: u32, offset: u64, data: &[u8]) -> Result<(), Fail> {
        self.check_index(index)?;
        if self.cur.is_none() {
            self.open(index)?;
        }
        let size = self.entries[index as usize].size;
        let cur = self.cur.as_mut().unwrap();
        if offset != cur.written || data.is_empty() || data.len() > FILE_CHUNK_MAX || cur.written + data.len() as u64 > size {
            return Err((status::PROTOCOL, format!("bad chunk (file {index}, offset {offset}, {} bytes)", data.len())));
        }
        use std::io::Write;
        cur.file.write_all(data).map_err(|e| io_fail("write failed", &e))?;
        cur.hash.update(data);
        cur.written += data.len() as u64;
        self.received += data.len() as u64;
        self.flush_saved(false)
    }

    /// Flushes the small saved files to disk and closes them: always with `all`, else once there
    /// are `sync_batch` of them or the oldest waited `sync_age`.
    fn flush_saved(&mut self, all: bool) -> Result<(), Fail> {
        let Some(since) = self.unsynced_since else { return Ok(()) };
        if !(all || self.unsynced.len() >= self.sync_batch || since.elapsed() >= self.sync_age) {
            return Ok(());
        }
        self.unsynced_since = None;
        sync_files(std::mem::take(&mut self.unsynced)).map_err(|err| saved_flush_fail(&err))
    }

    /// File `index` is complete. Returns the saved path; `all_done()` tells if it was the last.
    pub fn end(&mut self, index: u32, sha256: &[u8; 32]) -> Result<PathBuf, Fail> {
        self.check_index(index)?;
        if self.cur.is_none() {
            self.open(index)?; // empty file
        }
        let e = self.entries[index as usize].clone();
        let cur = self.cur.take().unwrap();
        let Current { tmp, dir, file, written, hash, .. } = cur;
        let ok = written == e.size && hash.finalize().as_slice() == sha256;
        let res = (|| {
            if !ok {
                return Err((status::VERIFY, format!("'{}' does not match its SHA-256 / size", e.path)));
            }
            if let Err(err) = (self.mark)(&tmp, false) {
                eprintln!("files: cannot mark a file as downloaded: {}", err.kind());
            }
            // After the mark: writing its stream makes NTFS set the file's modified time to now.
            if let Some(t) = mtime_from_ms(e.mtime_ms) {
                let _ = file.set_modified(t);
            }
            // A big file costs one flush either way: do it before the rename (as a failure then
            // leaves nothing behind) and close it at once.
            let big = e.size >= SYNC_NOW_BYTES;
            if big {
                file.sync_all().map_err(|err| io_fail("flush failed", &err))?;
            }
            let name = inert_name(self.rel[index as usize].last().unwrap());
            // Renamed through the open handle (on Windows nothing else can open it for writing,
            // renaming or deleting meanwhile).
            finalize(&file, &tmp, &dir, &name).map(|p| (p, (!big).then_some(file))).map_err(|err| io_fail("cannot save file", &err))
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        if res.is_err() || index as usize + 1 == self.entries.len() {
            self.staging.done();
        }
        match res {
            Ok((p, mut small)) => {
                if self.rel[index as usize].len() == 1 {
                    self.saved.push(p.clone());
                }
                self.next += 1;
                let rel = &self.rel[index as usize];
                let p = if rel.len() > 1 && self.top_last.get(&rel[0]) == Some(&(index as usize)) {
                    let top = rel[0].clone();
                    // Its last file: close the folder's open handles, then give it its real name.
                    if let Some(f) = small.take() {
                        self.unsynced.push(f);
                    }
                    self.flush_saved_now()?;
                    self.complete_top(&top, p)
                } else {
                    p
                };
                // The verified temp file + no-replace rename keep partial files out of the
                // destination; the flush makes saved files durable before the peer is told
                // `Done`, a pass for many small files instead of a blocking flush per file.
                if let Some(f) = small {
                    self.unsynced.push(f);
                    self.unsynced_since.get_or_insert_with(Instant::now);
                }
                self.flush_saved(self.all_done())?;
                Ok(p)
            }
            Err(f) => {
                let _ = fs::remove_file(&tmp);
                Err(f)
            }
        }
    }

    fn flush_saved_now(&mut self) -> Result<(), Fail> {
        self.unsynced_since = None;
        sync_files(std::mem::take(&mut self.unsynced)).map_err(|err| saved_flush_fail(&err))
    }

    /// Every file of top-level folder `top` arrived: rename "<top> (incomplete)" to "<top>" (or
    /// "<top> (2)" …), retrying a while if something (a scanner, OneDrive uploading) holds a handle inside. If it still
    /// fails the folder keeps its "(incomplete)" name: safe, if pessimistic. Returns `file` (a
    /// path inside it) moved along.
    fn complete_top(&mut self, top: &str, file: PathBuf) -> PathBuf {
        let Some(made) = self.tops.remove(top) else { return file };
        let from = self.root.join(&made);
        let mut delay = Duration::from_millis(50);
        let renamed = loop {
            let r = (1..=9999).find_map(|n| {
                let to = self.root.join(with_suffix(&inert_dir_name(top), n, true));
                if fs::symlink_metadata(&to).is_ok() {
                    return None;
                }
                match rename_dir_noreplace(&from, &to) {
                    Ok(()) => Some(Ok(to)),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => None,
                    Err(e) => Some(Err(e)),
                }
            });
            match r {
                Some(Err(_)) if delay <= RENAME_WAIT_MAX => {
                    std::thread::sleep(delay);
                    delay *= 2;
                }
                other => break other,
            }
        };
        match renamed {
            Some(Ok(to)) => {
                if let Some(s) = self.saved.iter_mut().find(|s| **s == from) {
                    *s = to.clone();
                }
                file.strip_prefix(&from).map(|rest| to.join(rest)).unwrap_or(file)
            }
            Some(Err(e)) => {
                eprintln!("files: a file is complete but keeps its \"(incomplete)\" name: {}", e.kind());
                file
            }
            None => file,
        }
    }

    pub fn all_done(&self) -> bool {
        self.next as usize == self.entries.len()
    }

    /// What has arrived since it was asked last, and stays on disk: the completed files.
    fn transferred(&mut self) -> Option<Transferred> {
        let n = self.next as usize;
        let from = std::mem::replace(&mut self.told, n);
        let names = if self.all_done() && from == 0 {
            self.saved.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect()
        } else {
            top_names(self.rel[from..n].iter().map(|r| r[0].as_str()))
        };
        (n > from).then(|| Transferred { files: (n - from) as u32, bytes: self.entries[from..n].iter().map(|e| e.size).sum(), names, partial: false })
    }

    /// Stop: delete the partial file (completed files stay, flushed to disk). Folders whose
    /// files didn't all arrive keep their "(incomplete)" name, so a cut-off folder never passes
    /// for a complete one; finished folders already have their real names.
    pub fn abort(&mut self) {
        if let Some(c) = self.cur.take() {
            drop(c.file);
            let _ = fs::remove_file(&c.tmp);
        }
        self.staging.done();
        if let Err((s, _)) = self.flush_saved(true) {
            eprintln!("files: can't keep what has arrived: {}", status::text(s));
        }
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        self.abort();
    }
}

/// What went over in one transfer, however it ended (for the audit log).
#[derive(Debug, Clone, PartialEq)]
pub struct Transferred {
    pub files: u32,
    pub bytes: u64,
    /// The top-level files and folders these belong to.
    pub names: Vec<String>,
    /// One file that was cut short; `bytes` is the part that was sent.
    pub partial: bool,
}

/// `tops` without repeats, in order.
fn top_names<'a>(tops: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    tops.filter(|t| seen.insert(*t)).map(str::to_string).collect()
}

// ------------------------------------------------------------------ sending

pub struct SourceFile {
    pub abs: PathBuf,
    pub entry: FileEntry,
    /// Which file it was, if `collect_known` was asked and the file system says so.
    known: Option<FileId>,
}

/// The same for as long as the file exists, whatever its name, and not the same for another one that took its place.
type FileId = (u64, u64);

#[cfg(unix)]
pub(crate) fn file_id(_: &File, m: &fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    Some((m.dev(), m.ino()))
}

#[cfg(windows)]
pub(crate) fn file_id(f: &File, _: &fs::Metadata) -> Option<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `f` is open during the call, and `i` is a valid out pointer.
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i) }.ok()?;
    let index = u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow);
    // Some network drives have no numbers.
    (index != 0 && index != u64::MAX).then_some((i.dwVolumeSerialNumber.into(), index))
}

/// What is at `p`, not following a link, and which file that is if `known`.
#[cfg(unix)]
fn look_at(p: &Path, known: bool) -> io::Result<(fs::Metadata, Option<FileId>)> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(p)?;
    let id = known.then(|| (m.dev(), m.ino()));
    Ok((m, id))
}

#[cfg(windows)]
fn look_at(p: &Path, known: bool) -> io::Result<(fs::Metadata, Option<FileId>)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES};
    if known {
        // As `symlink_metadata` opens it: no contents are read, and nobody is kept from the file.
        let flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;
        let open = fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES.0).custom_flags(flags.0).open(p);
        if let Some((f, m)) = open.ok().and_then(|f| f.metadata().ok().map(|m| (f, m))) {
            let id = file_id(&f, &m);
            return Ok((m, id));
        }
    }
    Ok((fs::symlink_metadata(p)?, None))
}

#[derive(Default)]
pub struct Collected {
    pub files: Vec<SourceFile>,
    /// What was left out and why (symlinks, special files, too deep).
    pub skipped: Vec<String>,
    pub total: u64,
}

fn mtime_ms(m: &fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
}

/// Dropped/picked paths → the files to send, folders recursively with relative paths. Symlinks
/// (and junctions) and special files are refused, never followed.
pub fn collect(paths: &[PathBuf], limits: &Limits) -> Result<Collected, Fail> {
    collect_from(paths.iter().map(|p| (p, None)), limits, &|_| true, false)
}

/// The same, and remembers which files they were: a paste may go on in the middle of one (§6.9).
pub fn collect_known(paths: &[PathBuf], limits: &Limits) -> Result<Collected, Fail> {
    collect_from(paths.iter().map(|p| (p, None)), limits, &|_| true, true)
}

/// Each path with the name it is sent under, if that isn't its own. `enter`: may what is in this folder be sent? Else
/// it is left out.
fn collect_from<'a>(paths: impl Iterator<Item = (&'a PathBuf, Option<&'a String>)>, limits: &Limits, enter: &dyn Fn(&Path) -> bool, known: bool) -> Result<Collected, Fail> {
    fn add(out: &mut Collected, abs: PathBuf, rel: String, (m, known): (&fs::Metadata, Option<FileId>), limits: &Limits) -> Result<(), Fail> {
        out.total += m.len();
        out.files.push(SourceFile { abs, entry: FileEntry { path: rel, size: m.len(), mtime_ms: mtime_ms(m) }, known });
        if out.files.len() as u64 > limits.max_files as u64 {
            return Err((status::TOO_LARGE, format!("more than {}", count_files(limits.max_files))));
        }
        if out.total > limits.max_total_bytes {
            return Err((status::TOO_LARGE, format!("more than {}", human_bytes(limits.max_total_bytes))));
        }
        Ok(())
    }
    fn walk(out: &mut Collected, dir: &Path, rel: &str, depth: usize, limits: &Limits, enter: &dyn Fn(&Path) -> bool, known: bool) -> Result<(), Fail> {
        if !enter(dir) {
            out.skipped.push(format!("{rel} (not available)"));
            return Ok(());
        }
        let rd = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(e) => {
                out.skipped.push(format!("{rel} (can't read: {e})"));
                return Ok(());
            }
        };
        // file_name() allocates. Sort the native names once, keeping lossy text out of path lookups.
        let mut names: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
        names.sort_unstable();
        for name in names {
            let path = dir.join(&name);
            let Ok((m, id)) = look_at(&path, known) else { continue };
            let r = format!("{rel}/{}", name.to_string_lossy());
            let ft = m.file_type();
            // On Windows is_symlink() also covers junctions/mount points (name-surrogate reparse points).
            if ft.is_symlink() {
                out.skipped.push(format!("{r} (link)"));
            } else if ft.is_dir() {
                if depth + 1 >= MAX_DEPTH {
                    out.skipped.push(format!("{r} (too deeply nested)"));
                } else {
                    walk(out, &path, &r, depth + 1, limits, enter, known)?;
                }
            } else if ft.is_file() {
                add(out, path, r, (&m, id), limits)?;
            } else {
                out.skipped.push(format!("{r} (not a regular file)"));
            }
        }
        Ok(())
    }
    let mut out = Collected::default();
    for (p, name) in paths {
        let Some(name) = name.cloned().or_else(|| p.file_name().map(|n| n.to_string_lossy().into_owned())) else {
            out.skipped.push(format!("{} (no name)", p.display()));
            continue;
        };
        let (m, id) = match look_at(p, known) {
            Ok(m) => m,
            Err(e) => {
                out.skipped.push(format!("{name} ({e})"));
                continue;
            }
        };
        let ft = m.file_type();
        if ft.is_symlink() {
            out.skipped.push(format!("{name} (link)"));
        } else if ft.is_dir() {
            walk(&mut out, p, &name, 1, limits, enter, known)?;
        } else if ft.is_file() {
            add(&mut out, p.clone(), name, (&m, id), limits)?;
        } else {
            out.skipped.push(format!("{name} (not a regular file)"));
        }
    }
    Ok(out)
}

/// Opens a collected source file for reading without following a link: it may have been replaced
/// by a symlink (or junction) since `collect`, which must not make the sender stream whatever it
/// points to. Refuses anything but a regular file.
fn open_source_nofollow(p: &Path) -> io::Result<File> {
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        // The handle is the reparse point itself, never its target. (Cloud placeholders are not
        // name surrogates: they open as files and their data reads as usual.)
        fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(p)?
    };
    // A pipe that took its place would keep a plain open waiting for a writer.
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p)?
    };
    let m = file.metadata()?;
    // On Windows `is_symlink` covers symlinks, junctions and mount points (name surrogates).
    if m.file_type().is_symlink() || !m.is_file() {
        return Err(io::Error::other("not a regular file (a link or folder now)"));
    }
    #[cfg(unix)]
    {
        // The path must still be the very file the handle has open.
        use std::os::unix::fs::MetadataExt;
        let l = fs::symlink_metadata(p)?;
        if l.file_type().is_symlink() || !l.is_file() || l.dev() != m.dev() || l.ino() != m.ino() {
            return Err(io::Error::other("replaced by a link while being sent"));
        }
    }
    Ok(file)
}

/// One outgoing transfer: yields Chunk/End messages in order, hashing as it reads.
pub struct Outgoing {
    pub id: u32,
    files: Arc<Vec<SourceFile>>,
    fingerprint: OnceLock<[u8; 32]>,
    /// Starts with this file (of this connection, §6.9).
    first: usize,
    /// §6.7, where the list may be older than the reading: the modification time must match the
    /// list too, before and after, and a changed or missing file is reported by its path alone.
    strict: bool,
    /// It went on after a lost connection: the modification time must match the list here too.
    resumed: bool,
    idx: usize,
    cur: Option<(File, Sha256, u64)>,
    /// The other side has this much of file `idx` already: it is read, but not sent again.
    skip: u64,
    /// Chunk bytes produced so far.
    pub sent: u64,
    pub total: u64,
    buf: Vec<u8>,
    /// `Notice::Audit` was given.
    reported: bool,
    /// May this file, which is open now, be sent?
    may: Option<MayFn>,
    /// Kept for as long as this is.
    _held: Held,
}

impl Outgoing {
    pub fn new(id: u32, c: Collected) -> Outgoing {
        Outgoing { id, total: c.total, files: Arc::new(c.files), fingerprint: OnceLock::new(), first: 0, strict: false, resumed: false, idx: 0, cur: None, skip: 0, sent: 0, buf: Vec::new(), reported: false, may: None, _held: None }
    }

    /// The files of an earlier list from byte `offset` of `first` on, exactly as they were then (§6.7). `offset` is at
    /// most that file's size.
    pub fn fetch(id: u32, files: Arc<Vec<SourceFile>>, first: usize, offset: u64) -> Outgoing {
        let total = files[first..].iter().map(|f| f.entry.size).sum::<u64>() - offset;
        Outgoing { id, total, files, fingerprint: OnceLock::new(), first, strict: true, resumed: false, idx: first, cur: None, skip: offset, sent: 0, buf: Vec::new(), reported: false, may: None, _held: None }
    }

    /// Of a `fetch`: how many files it asked for.
    pub fn wanted(&self) -> u32 {
        (self.files.len() - self.first) as u32
    }

    /// Of a `fetch`: how many files are out completely, and the bytes of the first `n` of them.
    pub fn used(&self, n: u32) -> (u32, u64) {
        let used = &self.files[self.first..self.idx];
        let used = &used[..used.len().min(n as usize)];
        (used.len() as u32, used.iter().map(|f| f.entry.size).sum())
    }

    pub fn file_count(&self) -> u32 {
        self.files.len() as u32
    }

    pub fn offer(&self) -> FileMsg {
        FileMsg::Offer { id: self.id, total_bytes: self.total, files: self.files.iter().map(|f| f.entry.clone()).collect() }
    }

    /// What `Resume` calls this transfer by, hashed once (`Incoming::fingerprint`).
    fn fingerprint(&self) -> &[u8; 32] {
        self.fingerprint.get_or_init(|| self.offer().fingerprint())
    }

    /// Goes on at byte `offset` of file `index`, on a new connection (§6.9). False = that can't be: nothing
    /// changes then.
    fn go_on(&mut self, index: u32, offset: u64) -> bool {
        let i = index as usize;
        let fits = i < self.files.len() && offset <= self.files[i].entry.size || i == self.files.len() && offset == 0;
        if !fits {
            return false;
        }
        let at = self.files[..i].iter().map(|f| f.entry.size).sum::<u64>() + offset;
        // Empty files don't move the bytes, so the files count too. The next one's start is as far as
        // the end of this one.
        if at > self.sent || i > self.idx {
            return false;
        }
        (self.first, self.idx, self.cur, self.skip) = (i, i, None, offset);
        (self.sent, self.resumed, self.reported) = (at, true, false);
        true
    }

    /// No file is held open while it waits for a connection, and the list is hashed before others wait for that.
    fn pause(&mut self) {
        self.cur = None;
        self.fingerprint();
    }

    /// Opens the next file and checks that it is still the one in the list.
    fn open(&mut self) -> Result<(), Fail> {
        let f = &self.files[self.idx];
        let file = match open_source_nofollow(&f.abs) {
            Ok(file) => file,
            Err(_) if self.strict && !fs::symlink_metadata(&f.abs).is_ok_and(|m| m.is_file()) => return Err(self.changed("is gone")),
            Err(e) => return Err((status::IO, format!("cannot read '{}': {e}", f.entry.path))),
        };
        if !self.may.as_ref().map_or(Ok(true), |may| may(&file)).map_err(|why| (status::DECLINED, why.to_string()))? {
            return Err((status::NO_ACCESS, format!("'{}' is not where it was", f.entry.path)));
        }
        // In the middle of a list's file only if it is the one that the first part came from.
        let same = |m: &fs::Metadata| self.skip == 0 || !self.strict || f.known.is_some() && f.known == file_id(&file, m);
        if !file.metadata().is_ok_and(|m| m.len() == f.entry.size && self.same_time(&m) && same(&m)) {
            return Err(self.changed("changed"));
        }
        self.cur = Some((file, Sha256::new(), 0));
        Ok(())
    }

    fn changed(&self, what: &str) -> Fail {
        let path = &self.files[self.idx].entry.path;
        (status::SOURCE_CHANGED, if self.strict { path.clone() } else { format!("'{path}' {what}") })
    }

    fn same_time(&self, m: &fs::Metadata) -> bool {
        !(self.strict || self.resumed) || mtime_ms(m) == self.files[self.idx].entry.mtime_ms
    }

    /// Reads a piece of what the other side has already, for the hash. True = call again.
    pub fn catch_up(&mut self) -> Result<bool, Fail> {
        if self.skip == 0 {
            return Ok(false);
        }
        if self.cur.is_none() {
            self.open()?;
        }
        let (file, hash, pos) = self.cur.as_mut().unwrap();
        self.buf.resize((self.skip - *pos).min(1 << 20) as usize, 0);
        match file.read(&mut self.buf) {
            Ok(0) => return Err(self.changed("got shorter while being sent")),
            Ok(n) => {
                hash.update(&self.buf[..n]);
                *pos += n as u64;
                if *pos == self.skip {
                    self.skip = 0;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err((status::IO, format!("cannot read '{}': {e}", self.files[self.idx].entry.path))),
        }
        Ok(self.skip > 0)
    }

    /// What has been sent so far, whether or not the peer confirmed it: the files whose contents
    /// are out completely, and the one that was cut short.
    pub fn transferred(&self) -> Vec<Transferred> {
        let at = self.cur.as_ref().filter(|_| self.skip == 0).map_or(0, |c| c.2);
        // All of its bytes are out; only its `End` is missing.
        let whole = self.idx + self.files.get(self.idx).is_some_and(|f| at > 0 && at == f.entry.size) as usize;
        let of = |files: &[SourceFile], bytes, partial| Transferred {
            files: files.len() as u32,
            bytes,
            names: top_names(files.iter().map(|f| f.entry.path.split('/').next().unwrap_or_default())),
            partial,
        };
        let mut out = Vec::new();
        if whole > self.first {
            let done = &self.files[self.first..whole];
            out.push(of(done, done.iter().map(|f| f.entry.size).sum(), false));
        }
        if whole == self.idx && at > 0 {
            out.push(of(&self.files[whole..=whole], at, true));
        }
        out
    }

    /// Return a `FileMsg::Chunk`'s data buffer so the next `next_msg()` reuses its allocation.
    pub fn recycle(&mut self, mut buf: Vec<u8>) {
        if buf.capacity() > self.buf.capacity() {
            buf.clear();
            self.buf = buf;
        }
    }

    /// The next message would start another file.
    pub fn between_files(&self) -> bool {
        self.cur.is_none() && self.idx < self.files.len()
    }

    /// The next Chunk or End message; None once every file has been sent.
    pub fn next_msg(&mut self) -> Result<Option<FileMsg>, Fail> {
        if self.idx >= self.files.len() {
            return Ok(None);
        }
        while self.catch_up()? {}
        if self.cur.is_none() {
            self.open()?;
        }
        let size = self.files[self.idx].entry.size;
        let (file, hash, pos) = self.cur.as_mut().unwrap();
        if *pos < size {
            let want = (size - *pos).min(FILE_CHUNK_MAX as u64) as usize;
            self.buf.resize(want, 0);
            let mut got = 0;
            while got < want {
                match file.read(&mut self.buf[got..]) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err((status::IO, format!("cannot read '{}': {e}", self.files[self.idx].entry.path))),
                }
            }
            if got == 0 {
                return Err(self.changed("got shorter while being sent"));
            }
            hash.update(&self.buf[..got]);
            self.buf.truncate(got);
            let data = std::mem::take(&mut self.buf);
            let offset = *pos;
            *pos += got as u64;
            self.sent += got as u64;
            return Ok(Some(FileMsg::Chunk { id: self.id, index: self.idx as u32, offset, data }));
        }
        let mut one = [0u8; 1];
        if matches!(file.read(&mut one), Ok(n) if n > 0) {
            return Err(self.changed("grew while being sent"));
        }
        let (now, hash) = (file.metadata(), std::mem::take(hash));
        if !now.is_ok_and(|m| self.same_time(&m)) {
            return Err(self.changed("changed while being sent"));
        }
        let sha256: [u8; 32] = hash.finalize().into();
        self.cur = None;
        let index = self.idx as u32;
        self.idx += 1;
        Ok(Some(FileMsg::End { id: self.id, index, sha256 }))
    }
}

// ------------------------------------------------------------------ service

/// Sends a file message to the peer; `bulk` = a chunk (low priority, `Sender::send_bulk`).
pub type SendFn = Arc<dyn Fn(&FileMsg, bool) -> io::Result<()> + Send + Sync>;

/// Whether this computer is locked, so that nobody may take what was copied on it.
pub type LockedFn = Arc<dyn Fn() -> bool + Send + Sync>;

/// Whether an open file may be sent, or why nothing may be sent any more.
pub type MayFn = Arc<dyn Fn(&File) -> Result<bool, &'static str> + Send + Sync>;

/// What goes over because of the file window (§15.4). Host: what the viewer picked. Viewer: what goes into a folder
/// of the host.
pub struct Pick {
    /// Each with the name that it has for the other side: a link's own, not its target's.
    pub items: Vec<(PathBuf, String)>,
    /// May what is in this folder be sent? Asked for each one on the way.
    pub enter: Box<dyn Fn(&Path) -> bool + Send + Sync>,
    /// Asked for each file once it is open.
    pub may: MayFn,
    /// Told right before the offer: a status, what to say, and the id of the transfer. Or why there is no offer.
    pub tell: Box<dyn Fn(u8, String, u32) + Send + Sync>,
}

/// Opens the folder that an offer goes into, or says why not.
pub type PutFn = Box<dyn FnOnce() -> Result<Target, Fail> + Send>;

/// Answers to `FilesPut` that wait for their offer. A sender runs one transfer at a time.
const PUTS_MAX: usize = 4;

/// What a transfer that ended because of `LockedFn` says on this computer.
pub const KEPT: &str = "This computer is locked, so the copied files weren\u{2019}t sent";

/// Why a transfer ends whose messages the connection no longer lets out (`Sender::set_gate`, `set_filter`).
pub const NOT_ALLOWED: &str = "it isn\u{2019}t allowed any more";

#[derive(Clone)]
pub struct ServiceConfig {
    /// Where received files go (created on demand).
    pub download_dir: PathBuf,
    /// Largest transfer accepted or sent.
    pub limits: Limits,
    /// Accept offers from the peer.
    pub receive: bool,
    pub mark: MarkFn,
    /// We are the host (our transfer ids have bit 31 set). The viewer passes false.
    pub host_role: bool,
}

/// Something the UI should tell the user.
#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    /// A transfer from the peer completed: `items` = top-level files/folders created in `dir`.
    Received { files: u32, bytes: u64, dir: PathBuf, items: Vec<PathBuf> },
    /// Our transfer was verified and saved by the peer.
    Sent { files: u32, bytes: u64 },
    /// For the audit log, not the user: what was sent or received in `session`, however the
    /// transfer ended and whatever the peer said about it.
    /// `dir`: where files that arrived are now, as the user finds them.
    Audit { session: Option<String>, sent: bool, what: Transferred, dir: Option<PathBuf> },
    /// A transfer started (incoming = from the peer).
    Started { incoming: bool, files: u32, bytes: u64 },
    Failed(String),
    Info(String),
    /// The connection is gone; the transfers go on once it is back (§6.9).
    Paused,
    /// A transfer goes on after a lost connection.
    GoesOn { incoming: bool, files: u32, bytes: u64 },
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    /// Waits for `ResumeAt`.
    Asked,
    GoesOn(u32, u64),
    Later,
    /// The host has nothing to go on with.
    Over,
    Offered,
    Sending,
    WaitDone,
    Declined(u8, String),
    PeerCancelled(u8, String),
    Done,
}

struct Out {
    id: u32,
    total: u64,
    gen: u64,
    progress: Progress,
    /// Flow control can start ahead of the confirmed position when asking to resume.
    acked: u64,
    phase: Phase,
}

struct Peer {
    send: SendFn,
    /// The managed session this connection is (`Notice::Audit`).
    session: Option<String>,
    caps: Option<(u32, Limits)>,
    /// None = nothing goes on after this connection is lost.
    who: Option<Who>,
}

impl Peer {
    /// Whose transfer to keep when the connection is lost (§6.9). A viewer asks only a host that can.
    fn keeps(&self, host_role: bool) -> Option<Who> {
        self.who.clone().filter(|_| host_role || self.can(FILE_CAPS_RESUME))
    }

    fn can(&self, flags: u32) -> bool {
        self.caps.is_some_and(|(f, _)| f & flags == flags)
    }
}

/// A temporary folder that files are sent from. It goes with the last one who holds it.
type Held = Option<Arc<crate::drops::Folder>>;

/// Files to send.
struct Given {
    paths: Vec<PathBuf>,
    /// The other side asked for them (`send_copied`).
    locked: Option<LockedFn>,
    held: Held,
    pick: Option<Pick>,
}

struct Fetching {
    id: u64,
    gen: u64,
    who: Option<Who>,
}

/// What the outgoing worker does next.
enum Work {
    Send(Given),
    /// Host: the viewer wants a transfer to go on.
    GoOn { id: u32, offer: [u8; 32], index: u32, offset: u64 },
}

struct State {
    peer: Option<Peer>,
    /// Bumped on every connect/disconnect: work from an older connection is dropped.
    gen: u64,
    /// Everything up to this `gen` ended on purpose: nothing of it is kept.
    ended: u64,
    queue: VecDeque<Work>,
    /// The connection was lost: the queue waits for this one, until then.
    queue_for: Option<(Who, Instant)>,
    /// Files that are still being fetched from another program, for the computer that was connected then.
    fetching: Vec<Fetching>,
    /// On this connection a question about a kept transfer (`IncJob::Ask`, `GoOn`) waits for the writer thread.
    asked: Option<u64>,
    /// Viewer: when to ask about a kept transfer to the host. None = not on this connection (yet).
    ask_out: Option<Instant>,
    out: Option<Out>,
    /// The user cancelled the outgoing transfer.
    out_cancel: bool,
    inc: Option<Progress>,
    inc_id: u32,
    /// The writer thread has a transfer that isn't recorded yet (`settle`).
    inc_open: bool,
    next_id: u32,
    /// `stop` was called.
    stopped: bool,
}

enum IncJob {
    Offer { gen: u64, id: u32, total: u64, files: Vec<FileEntry> },
    Chunk { gen: u64, id: u32, index: u32, offset: u64, data: Vec<u8> },
    End { gen: u64, id: u32, index: u32, sha256: [u8; 32] },
    /// The peer cancelled transfer `id`.
    PeerCancel { id: u32, reason: u8, detail: String },
    /// The peer ignored flow control (messages piling up unprocessed): cancel what it sends on this connection.
    Overflow { gen: u64 },
    /// Drop whatever is in progress (user cancel or disconnect); tell the peer if `notify`.
    Abort { notify: bool },
    /// The connection is lost: keeps what is in progress, if it can go on (§6.9).
    Lost,
    /// Viewer: the host's caps are here, so ask about the kept transfer.
    Ask { gen: u64 },
    /// Viewer: the host's answer.
    At { gen: u64, id: u32, status: u8, detail: String, index: u32, offset: u64 },
    /// Host: the viewer wants its transfer to go on.
    GoOn { gen: u64, id: u32, offer: [u8; 32] },
    Stop,
}

/// What a waiting message takes beside its data, at most.
const JOB_BYTES: u64 = 128;

impl IncJob {
    /// What it counts against `receive_queue_max`. An offer's list has its own limit (`MAX_PENDING_OFFERS`).
    fn cost(&self) -> u64 {
        JOB_BYTES
            + match self {
                IncJob::Chunk { data, .. } => data.len() as u64,
                IncJob::PeerCancel { detail, .. } | IncJob::At { detail, .. } => detail.len() as u64,
                _ => 0,
            }
    }
}

struct Shared {
    /// What messages for the user call the other side.
    peer: &'static str,
    st: Mutex<State>,
    cv: Condvar,
    cfg: Mutex<ServiceConfig>,
    notify: Box<dyn Fn(Notice) + Send + Sync>,
    /// Each job with what it counts in `queued`.
    inc_tx: Mutex<mpsc::Sender<(IncJob, u64)>>,
    /// What the peer sent and the writer thread hasn't taken yet (`IncJob::cost`).
    queued: AtomicU64,
    /// `IncJob::Overflow` waits: what comes until then is dropped.
    overflowed: AtomicBool,
    /// Offers handed to the worker but not yet answered. A sender runs one transfer at a time
    /// (§6.4), so more than a couple means it ignores that; extra offers are dropped instead of
    /// queueing up to 32 MiB each.
    pending_offers: AtomicU32,
    kept: Kept,
    /// Whether this computer is locked now, for kept transfers of what was copied here.
    locked: Mutex<Option<LockedFn>>,
    /// Transfers that are about to be offered, and where they go.
    puts: Mutex<VecDeque<(u32, PutFn)>>,
}

impl Shared {
    /// For the writer thread, from this computer.
    fn tell(&self, j: IncJob) {
        let _ = self.inc_tx.lock().unwrap().send((j, 0));
    }

    /// For the writer thread, from the peer on connection `gen`, whose transfer has `files` files.
    fn take(&self, j: IncJob, gen: u64, files: u32) {
        let cost = j.cost();
        // Of these only a few wait at once.
        if !matches!(j, IncJob::Offer { .. } | IncJob::Ask { .. } | IncJob::GoOn { .. }) {
            if self.overflowed.load(Ordering::Relaxed) {
                return;
            }
            if self.queued.load(Ordering::Relaxed) + cost > receive_queue_max(files) {
                self.overflowed.store(true, Ordering::Relaxed);
                return self.tell(IncJob::Overflow { gen });
            }
        }
        self.queued.fetch_add(cost, Ordering::Relaxed);
        let _ = self.inc_tx.lock().unwrap().send((j, cost));
    }

    fn host_role(&self) -> bool {
        self.cfg.lock().unwrap().host_role
    }

    /// The connection `gen` is gone: keeps the transfer that ran on it, or ends it if the connection ended
    /// on purpose or nothing goes on with this side.
    fn keep_out(self: &Arc<Shared>, gen: u64, who: Option<Who>, mut og: Outgoing, copied: bool) {
        let Some(who) = who else { return };
        og.pause();
        let old = {
            // Under the lock, so that `disconnected` either sees it in the store or is seen here.
            let st = self.st.lock().unwrap();
            if gen <= st.ended {
                return;
            }
            self.kept.put_out(KeptOut { who, og, copied, until: self.kept.deadline(), sh: self.clone() })
        };
        old.into_iter().for_each(kept::over_out);
    }

    fn keep_in(self: &Arc<Shared>, gen: u64, who: Option<Who>, mut inc: Incoming) {
        let Some(who) = who else { return };
        inc.pause();
        let old = {
            let st = self.st.lock().unwrap();
            if gen <= st.ended {
                drop(st);
                return; // deletes the half file
            }
            self.kept.put_in(KeptIn { who, inc, until: self.kept.deadline(), sh: self.clone() })
        };
        old.into_iter().for_each(kept::over_in);
    }

    /// The connection `gen` went before `paths` were accepted: they are offered anew on the next one
    /// to the same computer.
    fn requeue(&self, gen: u64, who: Option<Who>, given: Given) {
        let Some(who) = who.filter(|_| !self.host_role()) else { return };
        let mut st = self.st.lock().unwrap();
        let other = st.peer.as_ref().is_some_and(|p| p.who.as_ref() != Some(&who));
        if gen <= st.ended || other {
            return;
        }
        if st.peer.is_none() && st.queue_for.is_none() {
            st.queue_for = Some((who, self.kept.deadline()));
        }
        st.queue.push_front(Work::Send(given));
        self.cv.notify_all();
    }
}

/// How long the viewer waits before it asks a host again that said "not now".
pub(crate) const ASK_AGAIN: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(5) };

/// Offers that may wait for the worker at once (one being validated, one queued).
const MAX_PENDING_OFFERS: u32 = 2;

/// Unwritten chunk bytes a receiver tolerates before it cancels (a sender honoring the window
/// never gets near this; bounds memory against one that doesn't).
pub const RECEIVE_QUEUE_MAX: u64 = 4 * FILE_WINDOW;

/// The same with what the messages themselves take. A sender waits only for its data to be acknowledged, so of
/// small or empty files all chunks and ends may be on their way at once.
fn receive_queue_max(files: u32) -> u64 {
    RECEIVE_QUEUE_MAX + 2 * JOB_BYTES * u64::from(files)
}

/// File transfers for one viewer (or, in tests, host) over successive connections.
#[derive(Clone)]
pub struct Service {
    sh: Arc<Shared>,
}

impl Service {
    pub fn start(cfg: ServiceConfig, notify: impl Fn(Notice) + Send + Sync + 'static) -> Service {
        Service::start_with(cfg, Kept::default(), notify)
    }

    /// `kept`: what earlier sessions of this host left there may go on.
    pub fn start_with(cfg: ServiceConfig, kept: Kept, notify: impl Fn(Notice) + Send + Sync + 'static) -> Service {
        let (tx, rx) = mpsc::channel();
        let sh = Arc::new(Shared {
            peer: if cfg.host_role { "viewer" } else { "host" },
            st: Mutex::new(State {
                peer: None,
                gen: 0,
                ended: 0,
                queue: VecDeque::new(),
                queue_for: None,
                fetching: Vec::new(),
                asked: None,
                ask_out: None,
                out: None,
                out_cancel: false,
                inc: None,
                inc_id: 0,
                inc_open: false,
                next_id: 1,
                stopped: false,
            }),
            cv: Condvar::new(),
            cfg: Mutex::new(cfg),
            notify: Box::new(notify),
            inc_tx: Mutex::new(tx),
            queued: AtomicU64::new(0),
            overflowed: AtomicBool::new(false),
            pending_offers: AtomicU32::new(0),
            kept,
            locked: Mutex::new(None),
            puts: Mutex::new(VecDeque::new()),
        });
        {
            let sh = sh.clone();
            let worker = sh.kept.worker();
            std::thread::Builder::new().name("glide-files-out".into()).spawn(move || {
                let _worker = worker;
                out_worker(&sh);
            }).expect("spawn files-out");
        }
        {
            let sh = sh.clone();
            let worker = sh.kept.worker();
            std::thread::Builder::new().name("glide-files-in".into()).spawn(move || {
                let _worker = worker;
                in_worker(&sh, rx);
            }).expect("spawn files-in");
        }
        Service { sh }
    }

    pub fn set_config(&self, cfg: ServiceConfig) {
        *self.sh.cfg.lock().unwrap() = cfg;
    }

    pub fn download_dir(&self) -> PathBuf {
        self.sh.cfg.lock().unwrap().download_dir.clone()
    }

    /// A new authenticated connection; file messages may flow once the peer's caps are known.
    /// `session`: the managed session it is, if any. Nothing goes on after it is lost.
    pub fn connected(&self, send: SendFn, session: Option<String>) {
        self.connected_to(send, session, None);
    }

    /// `connected`, to the computer `who`: what an earlier connection to it left goes on (§6.9), and
    /// what this one leaves is kept.
    pub fn connected_to(&self, send: SendFn, session: Option<String>, who: Option<Who>) {
        let dropped = {
            let mut st = self.sh.st.lock().unwrap();
            st.gen += 1;
            st.ask_out = None;
            // What waits in the queue is for the computer it was for.
            let waits = st.queue_for.take().is_some_and(|(w, until)| who.as_ref() == Some(&w) && until > Instant::now());
            let dropped = !waits && !st.queue.is_empty();
            if !waits {
                st.queue.clear();
            }
            st.peer = Some(Peer { send, session, caps: None, who });
            self.sh.cv.notify_all();
            dropped
        };
        if dropped {
            (self.sh.notify)(Notice::Failed(kept::LOST.into()));
        }
    }

    /// Says whether this computer is locked now: then nothing goes on that was copied here (§6.9).
    pub fn set_locked(&self, locked: LockedFn) {
        *self.sh.locked.lock().unwrap() = Some(locked);
    }

    /// The connection ended on purpose, or for good: active and kept transfers end (partial files are
    /// deleted).
    pub fn disconnected(&self) {
        let host_role = self.sh.host_role();
        let (had, who) = {
            let mut st = self.sh.st.lock().unwrap();
            st.ended = st.gen;
            st.gen += 1;
            let who = st.peer.take().and_then(|p| p.who);
            let had = st.out.is_some() || st.inc.is_some() || st.inc_open || (st.queue_for.is_some() && !st.queue.is_empty());
            st.inc = None;
            st.queue.clear();
            st.queue_for = None;
            st.fetching.iter_mut().for_each(|f| f.who = None); // that connection is over for them
            self.sh.cv.notify_all();
            (had, who)
        };
        self.sh.puts.lock().unwrap().clear();
        self.sh.tell(IncJob::Abort { notify: false });
        // A viewer has one host at a time. A host's other viewers may still come back.
        let kept = match (&who, host_role) {
            (_, false) => self.sh.kept.forget(None),
            (Some(w), true) => self.sh.kept.forget(Some(w)),
            (None, true) => Vec::new(),
        };
        if had || !kept.is_empty() {
            (self.sh.notify)(Notice::Failed(kept::LOST.into()));
        }
    }

    /// The connection was lost: what runs is kept, if the other side can go on with it (§6.9). Else as
    /// `disconnected`.
    pub fn lost(&self) {
        let host_role = self.sh.host_role();
        let had = {
            let mut st = self.sh.st.lock().unwrap();
            let Some(who) = st.peer.as_ref().and_then(|p| p.keeps(host_role)) else {
                drop(st);
                return self.disconnected();
            };
            st.gen += 1;
            st.peer = None;
            st.ask_out = None;
            if host_role {
                st.queue.clear(); // the viewer asks again
            } else if !st.queue.is_empty() {
                st.queue_for = Some((who, self.sh.kept.deadline()));
            }
            let had = st.out.is_some() || st.inc.is_some() || !st.queue.is_empty();
            st.inc = None;
            self.sh.cv.notify_all();
            had
        };
        self.sh.puts.lock().unwrap().clear();
        self.sh.tell(IncJob::Lost);
        if had {
            (self.sh.notify)(Notice::Paused);
        }
    }

    /// After `disconnected`: waits, at most `wait`, until what the transfers sent and received was
    /// reported (`Notice::Audit`).
    pub fn settle(&self, wait: Duration) {
        let st = self.sh.st.lock().unwrap();
        let _ = self.sh.cv.wait_timeout_while(st, wait, |st| st.out.is_some() || st.inc_open);
    }

    /// Ends the service's threads, after `disconnected`.
    pub fn stop(&self) {
        self.sh.st.lock().unwrap().stopped = true;
        self.sh.cv.notify_all();
        self.sh.tell(IncJob::Stop);
    }

    /// The host's FileCaps (viewer) — or, for a host-role service, the caps we advertise.
    pub fn set_peer_caps(&self, flags: u32, limits: Limits) {
        let mut st = self.sh.st.lock().unwrap();
        if let Some(p) = st.peer.as_mut() {
            p.caps = Some((flags, limits));
        }
        self.sh.cv.notify_all();
    }

    /// FileCaps flags of the peer (None: not negotiated / not connected).
    pub fn peer_flags(&self) -> Option<u32> {
        self.sh.st.lock().unwrap().peer.as_ref().and_then(|p| p.caps.map(|c| c.0))
    }

    /// Queue files/folders to send to the peer. Somebody at this computer chose them, so they are sent
    /// even if it is locked meanwhile.
    pub fn send_paths(&self, paths: Vec<PathBuf>) {
        self.send(Given { paths, locked: None, held: None, pick: None }, None);
    }

    /// Files are about to be fetched from another program, to be sent to the computer that is connected now.
    /// Its number, for `fetched`.
    pub fn fetching(&self) -> u64 {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let id = COUNT.fetch_add(1, Ordering::Relaxed);
        let mut st = self.sh.st.lock().unwrap();
        let (gen, who) = (st.gen, st.peer.as_ref().and_then(|p| p.who.clone()));
        st.fetching.push(Fetching { id, gen, who });
        id
    }

    /// They are in this temporary folder, which is deleted once it isn't needed any more; or why they aren't.
    /// Nothing is sent if the user cancelled meanwhile, or if another computer is connected now.
    pub fn fetched(&self, id: u64, got: Result<(Vec<PathBuf>, crate::drops::Folder), String>) {
        let mut st = self.sh.st.lock().unwrap();
        let Some(at) = st.fetching.iter().position(|f| f.id == id) else { return };
        let f = st.fetching.remove(at);
        drop(st);
        match got {
            Ok((paths, _)) if paths.is_empty() => (self.sh.notify)(Notice::Failed("Nothing to send".into())),
            Ok((paths, folder)) => self.send(Given { paths, locked: None, held: Some(Arc::new(folder)), pick: None }, Some(f)),
            Err(why) => (self.sh.notify)(Notice::Failed(format!("Files not sent: {why}"))),
        }
    }

    /// Queue what was copied here and answer the viewer's FilePull (§6.2). While this computer is
    /// locked, no further file of it is started.
    pub fn send_copied(&self, paths: Vec<PathBuf>, locked: LockedFn) {
        self.send(Given { paths, locked: Some(locked), held: None, pick: None }, None);
    }

    /// Queue what was picked in the file window. While `locked` says so, no further file of it is started.
    pub fn send_picked(&self, pick: Pick, locked: Option<LockedFn>) {
        self.send(Given { paths: Vec::new(), locked, held: None, pick: Some(pick) }, None);
    }

    /// The offer `id`, which comes next, goes into the folder that `open` opens, and nowhere if it doesn't.
    pub fn put(&self, id: u32, open: PutFn) {
        let mut p = self.sh.puts.lock().unwrap();
        p.retain(|(i, _)| *i != id);
        if p.len() == PUTS_MAX {
            p.pop_front();
        }
        p.push_back((id, open));
    }

    /// `only`: to the computer these files were fetched for.
    fn send(&self, given: Given, only: Option<Fetching>) {
        if given.paths.is_empty() && given.pick.is_none() {
            return;
        }
        let msg = {
            let mut st = self.sh.st.lock().unwrap();
            let same = |p: &&Peer| only.as_ref().is_none_or(|f| f.gen == st.gen || f.who.is_some() && f.who == p.who);
            let why = match st.peer.as_ref().filter(same).map(|p| p.caps) {
                None => Some("Not connected — files not sent".to_string()),
                Some(None) | Some(Some((0, _))) => Some(format!("This {} doesn't support file transfer", self.sh.peer)),
                Some(Some((f, _))) if f & FILE_CAPS_RECEIVE == 0 => Some(format!("This {} doesn't accept files", self.sh.peer)),
                Some(_) => None,
            };
            let Some(why) = why else {
                st.queue.push_back(Work::Send(given));
                self.sh.cv.notify_all();
                return;
            };
            why
        };
        match given.pick {
            Some(p) => (p.tell)(status::DECLINED, msg, 0),
            None => (self.sh.notify)(Notice::Failed(msg)),
        }
    }

    /// Ask the host for the files on its pasteboard (Ctrl+Alt+Shift+V).
    pub fn pull(&self) -> Result<(), String> {
        let send = {
            let st = self.sh.st.lock().unwrap();
            match st.peer.as_ref() {
                None => return Err("Not connected".into()),
                Some(p) => match p.caps {
                    Some((f, _)) if f & FILE_CAPS_SEND != 0 => p.send.clone(),
                    _ => return Err("This host can't send files".into()),
                },
            }
        };
        send(&FileMsg::Pull, false).map_err(|e| e.to_string())
    }

    /// Cancel everything (both directions and the queue). Returns true if anything was active.
    pub fn cancel_all(&self) -> bool {
        let (any, inc, send) = {
            let mut st = self.sh.st.lock().unwrap();
            let q = !st.queue.is_empty() || !st.fetching.is_empty();
            st.queue.clear();
            st.fetching.clear();
            st.queue_for = None;
            if st.peer.is_none() {
                st.ended = st.gen; // what is on its way into the store ends too
            }
            let send = st.peer.as_ref().map(|p| p.send.clone());
            let out = st.out.is_some();
            if out {
                st.out_cancel = true;
            }
            let inc = st.inc.is_some();
            self.sh.cv.notify_all();
            (q || out || inc || st.inc_open, inc, send)
        };
        // The host drops its half too, if it can hear it.
        let kept = if self.sh.host_role() { Vec::new() } else { self.sh.kept.forget(None) };
        for id in &kept {
            if let Some(send) = &send {
                let _ = send(&FileMsg::Cancel { id: *id, reason: status::CANCELLED, detail: "cancelled by the user".into() }, false);
            }
        }
        if inc {
            self.sh.tell(IncJob::Abort { notify: true });
        }
        any || !kept.is_empty()
    }

    /// Active transfers (outgoing first).
    pub fn progress(&self) -> Vec<Progress> {
        let st = self.sh.st.lock().unwrap();
        let mut v = Vec::new();
        if let Some(o) = &st.out {
            if o.gen == st.gen && !st.out_cancel && matches!(o.phase, Phase::Offered | Phase::Sending | Phase::WaitDone) {
                v.push(o.progress);
            }
        }
        if let Some(i) = st.inc {
            v.push(i);
        }
        v
    }

    /// Something runs, or waits for the connection or another program.
    pub fn busy(&self) -> bool {
        let st = self.sh.st.lock().unwrap();
        !st.fetching.is_empty() || st.out.is_some() || st.inc.is_some() || st.inc_open || !st.queue.is_empty() || (!self.sh.host_role() && self.sh.kept.any())
    }

    /// A file message from the peer (receive thread; returns quickly).
    pub fn on_message(&self, m: FileMsg) {
        let host_role = self.sh.cfg.lock().unwrap().host_role;
        let mut st = self.sh.st.lock().unwrap();
        let gen = st.gen;
        let ours = |id: u32| id != 0 && id_is_hosts(id) == host_role;
        let job = match m {
            FileMsg::Caps { flags, max_total_bytes, max_files } => {
                if let Some(p) = st.peer.as_mut() {
                    p.caps = Some((flags, Limits { max_total_bytes, max_files }));
                }
                if !host_role {
                    st.ask_out.get_or_insert_with(Instant::now);
                }
                // One that waits already will see these.
                (!host_role && st.asked.replace(gen) != Some(gen)).then_some(IncJob::Ask { gen })
            }
            // Only a viewer asks, only a host answers.
            FileMsg::Resume { id, offer, index, offset } if host_role && id != 0 => {
                if ours(id) {
                    // One question at a time.
                    if !st.queue.iter().any(|w| matches!(w, Work::GoOn { .. })) {
                        st.queue.push_back(Work::GoOn { id, offer, index, offset });
                    }
                    None
                } else {
                    (st.asked.replace(gen) != Some(gen)).then_some(IncJob::GoOn { gen, id, offer })
                }
            }
            FileMsg::ResumeAt { id, status: s, detail, index, offset } if !host_role => {
                if ours(id) {
                    if let Some(o) = st.out.as_mut().filter(|o| o.id == id && o.phase == Phase::Asked) {
                        o.phase = match s {
                            status::OK => Phase::GoesOn(index, offset),
                            status::LATER => Phase::Later,
                            _ => Phase::Over,
                        };
                    }
                    None
                } else {
                    Some(IncJob::At { gen, id, status: s, detail: peer_text(&detail), index, offset })
                }
            }
            FileMsg::Resume { .. } | FileMsg::ResumeAt { .. } => None,
            FileMsg::Offer { id, total_bytes, files } => {
                if self.sh.pending_offers.fetch_add(1, Ordering::Relaxed) >= MAX_PENDING_OFFERS {
                    self.sh.pending_offers.fetch_sub(1, Ordering::Relaxed);
                    eprintln!("files: dropping offer {id:#x}: the peer sent offers faster than they can be answered");
                    None
                } else {
                    Some(IncJob::Offer { gen, id, total: total_bytes, files })
                }
            }
            FileMsg::Chunk { id, index, offset, data } => Some(IncJob::Chunk { gen, id, index, offset, data }),
            FileMsg::End { id, index, sha256 } => Some(IncJob::End { gen, id, index, sha256 }),
            FileMsg::Cancel { id, reason, detail } if !ours(id) => Some(IncJob::PeerCancel { id, reason, detail: peer_text(&detail) }),
            FileMsg::Answer { id, status: s, detail } => {
                if let Some(o) = st.out.as_mut().filter(|o| o.id == id && o.phase == Phase::Offered) {
                    o.phase = if s == status::OK { Phase::Sending } else { Phase::Declined(s, peer_text(&detail)) };
                }
                None
            }
            FileMsg::Ack { id, bytes } => {
                if let Some(o) = st.out.as_mut().filter(|o| o.id == id) {
                    o.acked = o.acked.max(bytes.min(o.total));
                    if matches!(o.phase, Phase::Sending | Phase::WaitDone) {
                        o.progress.confirm(bytes, Instant::now());
                    }
                }
                None
            }
            FileMsg::Done { id, .. } => {
                if let Some(o) = st.out.as_mut().filter(|o| o.id == id) {
                    o.phase = Phase::Done;
                }
                None
            }
            FileMsg::Cancel { id, reason, detail } => {
                if let Some(o) = st.out.as_mut().filter(|o| o.id == id) {
                    o.phase = Phase::PeerCancelled(reason, peer_text(&detail));
                } else if let Some(who) = st.peer.as_ref().and_then(|p| p.who.clone()) {
                    self.sh.kept.take_out(&who, |o| o.id == id);
                }
                None
            }
            FileMsg::PullResult { status: s, detail } => {
                drop(st);
                let detail = peer_text(&detail);
                if s != status::OK {
                    let d = if detail.is_empty() { status::text(s).to_string() } else { detail };
                    (self.sh.notify)(Notice::Info(d));
                }
                return;
            }
            FileMsg::Pull => None, // host-side request; a viewer never receives it
            // Pasting copied files: `paste::Paste` (the viewer routes these there).
            FileMsg::Clip { .. } | FileMsg::ClipList { .. } | FileMsg::ClipListing { .. } | FileMsg::ClipFetch { .. } => None,
        };
        let files = st.inc.map_or(0, |p| p.files);
        self.sh.cv.notify_all();
        drop(st);
        if let Some(j) = job {
            self.sh.take(j, gen, files);
        }
    }
}

/// Why an outgoing transfer stopped.
enum Stopped {
    /// The connection went away.
    Lost,
    /// The host says "not now" (§6.9).
    Later,
    Failed(String),
}

/// How an outgoing transfer begins.
enum Begin {
    Offer { pulled: bool },
    /// Viewer: asks the host where to go on.
    Ask,
    /// Host: the viewer asked, and this is the answer.
    GoOn { index: u32, offset: u64 },
}

/// The connection that an outgoing transfer runs on.
struct Line {
    send: SendFn,
    session: Option<String>,
    who: Option<Who>,
    gen: u64,
}

/// Outgoing transfers, one at a time.
fn out_worker(sh: &Arc<Shared>) {
    let host_role = sh.host_role();
    loop {
        // Wait for work: connected, caps known, queue non-empty. None = ask the host about the kept
        // transfer, before anything new is offered.
        let (work, line, peer_limits, can_go_on, may_send) = {
            let mut st = sh.st.lock().unwrap();
            loop {
                if st.stopped {
                    return;
                }
                let mut again = None;
                if let Some(Peer { send, session, caps: Some((_, l)), who }) = st.peer.as_ref() {
                    let line = Line { send: send.clone(), session: session.clone(), who: who.clone(), gen: st.gen };
                    let peer = st.peer.as_ref().unwrap();
                    let (l, can, may) = (*l, peer.can(FILE_CAPS_RESUME | FILE_CAPS_RECEIVE), peer.can(FILE_CAPS_RECEIVE));
                    let waits = !host_role && who.as_ref().is_some_and(|w| sh.kept.has_out(w));
                    let now = Instant::now();
                    match st.ask_out {
                        Some(t) if waits && t <= now => {
                            st.ask_out = None;
                            st.out_cancel = false;
                            break (None, line, l, can, may);
                        }
                        Some(t) if waits => again = Some(t - now),
                        _ if waits => {}
                        _ => {
                            if let Some(next) = st.queue.pop_front() {
                                st.out_cancel = false;
                                break (Some(next), line, l, can, may);
                            }
                        }
                    }
                } else if st.peer.is_none() && st.queue_for.is_none() {
                    st.queue.clear();
                }
                st = match again {
                    Some(t) => sh.cv.wait_timeout(st, t).unwrap().0,
                    None => sh.cv.wait(st).unwrap(),
                };
            }
        };
        match work {
            Some(Work::Send(given)) => send_new(sh, line, given, peer_limits),
            Some(Work::GoOn { id, offer, index, offset }) => go_on_as_asked(sh, line, may_send, id, offer, index, offset),
            None => {
                let Some(k) = line.who.as_ref().and_then(|w| sh.kept.take_out(w, |_| true)) else { continue };
                if !can_go_on {
                    kept::over_out(k);
                } else {
                    let until = k.until;
                    run(sh, line, k.og, k.copied, None, Begin::Ask, Some(until));
                }
            }
        }
    }
}

/// Sends them as a new transfer.
fn send_new(sh: &Arc<Shared>, line: Line, given: Given, peer_limits: Limits) {
    let Given { paths, locked, held, pick } = &given;
    let limits = sh.cfg.lock().unwrap().limits.min(peer_limits);
    let pull_result = |status, detail: &str| {
        if locked.is_some() && pick.is_none() {
            let _ = (line.send)(&FileMsg::PullResult { status, detail: detail.into() }, false);
        }
    };
    // File window requests have their own reply. Pull replies contain only the limit or
    // a generic reason, never the list of skipped names.
    let failed = |s: u8, why: String, note: String| match pick {
        Some(p) => (p.tell)(s, why, 0),
        None => {
            pull_result(s, &note);
            (sh.notify)(Notice::Failed(note));
        }
    };
    let c = match pick {
        Some(p) => collect_from(p.items.iter().map(|(p, n)| (p, Some(n))), &limits, &p.enter, false),
        None => collect(paths, &limits),
    };
    // A request may have waited in the queue or spent time walking a folder. Check again
    // before telling the viewer anything about the selection, even a limit failure.
    if locked.as_ref().is_some_and(|l| l()) {
        if pick.is_some() {
            return failed(status::LATER, LOCKED.into(), String::new());
        }
        pull_result(status::DECLINED, LOCKED);
        return (sh.notify)(Notice::Failed(KEPT.into()));
    }
    let c = match c {
        Ok(c) => c,
        Err((s, why)) => return failed(s, why.clone(), format!("Files not sent: {why}")),
    };
    let skipped = c.skipped.len() as u32;
    if skipped > 0 {
        let count = count_files(skipped);
        eprintln!("files: skipped {count}");
        if pick.is_none() {
            (sh.notify)(Notice::Info(format!("Skipped {count}: {}", c.skipped.join(", "))));
        }
    }
    if c.files.is_empty() {
        let why = if c.skipped.is_empty() { "Nothing to send (only empty folders)" } else { "Nothing to send (no available regular files)" };
        return failed(status::NOTHING, why.into(), why.into());
    }
    let id = if sh.host_role() {
        FILE_HOST_ID_BIT | sh.kept.next_id()
    } else {
        let mut st = sh.st.lock().unwrap();
        let id = st.next_id;
        // The ids from there on are those of the host's fetches (§6.8).
        st.next_id = if id >= FILE_HOST_FETCH_ID_BIT - 1 { 1 } else { id + 1 };
        id
    };
    let og = Outgoing { _held: held.clone(), may: pick.as_ref().map(|p| p.may.clone()), ..Outgoing::new(id, c) };
    if let Some(p) = pick {
        let left_out = if skipped > 0 { format!("{} left out (links, special files, or not available)", count_files(skipped)) } else { String::new() };
        (p.tell)(status::OK, left_out, id);
    }
    eprintln!("files: offering {} ({}) as transfer {id:#x}", count_files(og.file_count()), human_bytes(og.total));
    let (gen, who, copied) = (line.gen, line.who.clone(), locked.is_some());
    // The numbers of the file window were that connection's.
    let begin = Begin::Offer { pulled: copied && pick.is_none() };
    if !run(sh, line, og, copied, locked.clone(), begin, None) && given.pick.is_none() {
        sh.requeue(gen, who, given);
    }
}

/// Host: the viewer is back and wants transfer `id` to go on (§6.9). That is a new request, so what counts is what
/// is allowed now. `may_send`: files may go to this viewer.
fn go_on_as_asked(sh: &Arc<Shared>, line: Line, may_send: bool, id: u32, offer: [u8; 32], index: u32, offset: u64) {
    let answer = |s: u8, detail: &str| {
        let _ = (line.send)(&FileMsg::ResumeAt { id, status: s, detail: detail.into(), index: 0, offset: 0 }, false);
    };
    let same = |o: &Outgoing| o.id == id && *o.fingerprint() == offer;
    let Some(mut k) = line.who.as_ref().and_then(|w| sh.kept.take_out(w, same)) else {
        return answer(status::NOTHING, "");
    };
    if !may_send {
        kept::over_out(k);
        return answer(status::DECLINED, "");
    }
    let locked = sh.locked.lock().unwrap().clone().filter(|_| k.copied);
    // A locked computer keeps what was copied on it.
    if k.copied && locked.as_ref().is_none_or(|l| l()) {
        sh.kept.put_out(k).into_iter().for_each(kept::over_out);
        return answer(status::LATER, LOCKED);
    }
    if !k.og.go_on(index, offset) {
        return answer(status::PROTOCOL, "bad position");
    }
    run(sh, line, k.og, k.copied, locked, Begin::GoOn { index, offset }, None);
}

/// Runs one outgoing transfer until it is over, or keeps it if the connection is lost. `until`: it was kept
/// until then. False = the connection was lost before the other side accepted it.
fn run(sh: &Arc<Shared>, line: Line, mut og: Outgoing, copied: bool, locked: Option<LockedFn>, begin: Begin, until: Option<Instant>) -> bool {
    let (files, total) = (og.file_count(), og.total);
    {
        let mut st = sh.st.lock().unwrap();
        let phase = match begin {
            Begin::Offer { .. } => Phase::Offered,
            Begin::Ask => Phase::Asked,
            Begin::GoOn { .. } => Phase::Sending,
        };
        let progress = Progress::new(false, files, og.sent, total);
        st.out = Some(Out { id: og.id, total, gen: line.gen, progress, acked: og.sent, phase });
    }
    let offered = matches!(begin, Begin::Offer { .. });
    let result = run_outgoing(sh, &line, &mut og, locked.as_ref(), begin);
    report_sent(sh, &line.session, &mut og); // if it ended before everything was sent
    let mut accepted = true;
    let result = match result {
        Ok(()) => Some(Notice::Sent { files, bytes: total }),
        Err(Stopped::Failed(why)) => Some(Notice::Failed(why)),
        Err(Stopped::Later) => {
            let who = line.who.clone().unwrap(); // only a kept transfer is asked about
            let k = KeptOut { who, og, copied, until: until.unwrap_or_else(|| sh.kept.deadline()), sh: sh.clone() };
            sh.kept.put_out(k).into_iter().for_each(kept::over_out);
            sh.st.lock().unwrap().ask_out = Some(Instant::now() + ASK_AGAIN);
            None
        }
        // `lost` or `disconnected` told the user.
        Err(Stopped::Lost) => {
            // A send can fail before they are called: only they know whether it was on purpose.
            let st = sh.st.lock().unwrap();
            accepted = !offered || st.out.as_ref().is_some_and(|o| o.phase != Phase::Offered);
            let (st, _) = sh.cv.wait_timeout_while(st, Duration::from_secs(60), |st| st.gen == line.gen && !st.stopped).unwrap();
            let gone = st.gen != line.gen;
            drop(st);
            if gone && accepted {
                sh.keep_out(line.gen, line.who.clone(), og, copied);
            }
            None
        }
    };
    let mut st = sh.st.lock().unwrap();
    st.out = None;
    sh.cv.notify_all();
    drop(st);
    if let Some(n) = result {
        (sh.notify)(n);
    }
    accepted
}

/// Reports what `og` has sent, once.
fn report_sent(sh: &Shared, session: &Option<String>, og: &mut Outgoing) {
    if !std::mem::replace(&mut og.reported, true) {
        for what in og.transferred() {
            (sh.notify)(Notice::Audit { session: session.clone(), sent: true, what, dir: None });
        }
    }
}

/// Offer → wait for the answer → stream chunks within the ack window → wait for Done; or goes on in the
/// middle (§6.9). `locked`: see `Service::send_copied`.
fn run_outgoing(sh: &Shared, line: &Line, og: &mut Outgoing, locked: Option<&LockedFn>, begin: Begin) -> Result<(), Stopped> {
    let Line { send, session, gen, .. } = line;
    let id = og.id;
    let lost = |e: io::Error| {
        eprintln!("files: send failed: {e}");
        if e.kind() != io::ErrorKind::PermissionDenied {
            return Stopped::Lost;
        }
        // The connection stays, so the other side has to be told.
        let _ = send(&FileMsg::Cancel { id, reason: status::DECLINED, detail: NOT_ALLOWED.into() }, false);
        Stopped::Failed(format!("File transfer stopped: {NOT_ALLOWED}"))
    };
    let fail = |s: u8, why: String| {
        let _ = send(&FileMsg::Cancel { id, reason: s, detail: why.clone() }, false);
        Err(Stopped::Failed(format!("File transfer failed: {why}")))
    };
    // Wait until `pred` holds for the current phase/acks; returns the phase.
    let wait = |pred: &dyn Fn(&Out) -> bool, timeout: Duration| -> Result<Phase, Stopped> {
        let deadline = Instant::now() + timeout;
        let mut st = sh.st.lock().unwrap();
        loop {
            if st.gen != *gen {
                return Err(Stopped::Lost);
            }
            if st.out_cancel {
                drop(st);
                let _ = send(&FileMsg::Cancel { id, reason: status::CANCELLED, detail: "cancelled by the user".into() }, false);
                return Err(Stopped::Failed("File transfer cancelled".into()));
            }
            let o = st.out.as_ref().unwrap();
            let why = |s: u8, d: &str| if d.is_empty() { status::text(s).to_string() } else { format!("{} — {d}", status::text(s)) };
            match &o.phase {
                Phase::Declined(s, d) => return Err(Stopped::Failed(format!("Files not sent: the {} declined ({})", sh.peer, why(*s, d)))),
                Phase::PeerCancelled(s, d) => return Err(Stopped::Failed(format!("File transfer stopped by the {} ({})", sh.peer, why(*s, d)))),
                _ if pred(o) => return Ok(o.phase.clone()),
                _ => {}
            }
            let now = Instant::now();
            if now >= deadline {
                drop(st);
                let _ = send(&FileMsg::Cancel { id, reason: status::CANCELLED, detail: "timed out".into() }, false);
                return Err(Stopped::Failed("File transfer timed out".into()));
            }
            st = sh.cv.wait_timeout(st, (deadline - now).min(Duration::from_millis(500))).unwrap().0;
        }
    };
    let answered = Duration::from_secs(60);
    match begin {
        Begin::Offer { pulled } => {
            let offer = og.offer();
            if pulled {
                send(&FileMsg::PullResult { status: status::OK, detail: String::new() }, false).map_err(lost)?;
            }
            // Either reply (PullResult or the file window's Result) can block.
            // If the desktop locked meanwhile, withdraw it before sending names.
            if locked.map_or(pulled, |l| l()) {
                if pulled {
                    let _ = send(&FileMsg::PullResult { status: status::DECLINED, detail: LOCKED.into() }, false);
                } else {
                    let _ = send(&FileMsg::Cancel { id, reason: status::DECLINED, detail: LOCKED.into() }, false);
                }
                return Err(Stopped::Failed(KEPT.into()));
            }
            send(&offer, false).map_err(lost)?;
            wait(&|o| o.phase != Phase::Offered, answered)?;
            (sh.notify)(Notice::Started { incoming: false, files: og.file_count(), bytes: og.total });
        }
        Begin::Ask => {
            send(&FileMsg::Resume { id, offer: *og.fingerprint(), index: 0, offset: 0 }, false).map_err(lost)?;
            match wait(&|o| o.phase != Phase::Asked, answered)? {
                Phase::GoesOn(index, offset) => {
                    if !og.go_on(index, offset) {
                        return fail(status::PROTOCOL, "bad position".into());
                    }
                }
                Phase::Later => return Err(Stopped::Later),
                Phase::Over => return Err(Stopped::Failed(kept::LOST.into())),
                _ => return Ok(()), // everything had arrived, and `FileDone` came right after the answer
            }
            let mut st = sh.st.lock().unwrap();
            if let Some(o) = st.out.as_mut() {
                o.acked = o.acked.max(og.sent);
                if matches!(o.phase, Phase::GoesOn(..)) {
                    // The receiver may have less than we sent before the connection was lost.
                    o.progress = Progress::new(false, og.file_count(), og.sent, og.total);
                    o.phase = Phase::Sending;
                }
            }
            drop(st);
            eprintln!("files: transfer {id:#x} goes on");
            (sh.notify)(Notice::GoesOn { incoming: false, files: og.file_count(), bytes: og.total });
        }
        Begin::GoOn { index, offset } => {
            send(&FileMsg::ResumeAt { id, status: status::OK, detail: String::new(), index, offset }, false).map_err(lost)?;
            eprintln!("files: transfer {id:#x} goes on");
            (sh.notify)(Notice::GoesOn { incoming: false, files: og.file_count(), bytes: og.total });
        }
    }
    let mut open_at: Option<Instant> = None;
    loop {
        // Flow control: at most FILE_SEND_WINDOW unacknowledged (bounds what sits ahead of input).
        let sent = og.sent;
        wait(&|o| sent.saturating_sub(o.acked) + FILE_CHUNK_MAX as u64 <= FILE_SEND_WINDOW, Duration::from_secs(60))?;
        // A file on its way may finish. The next one isn't started on a locked computer.
        if let Some(locked) = locked.filter(|_| og.between_files() && open_at.is_none_or(|t| t.elapsed() >= LOCK_ASKED_EVERY)) {
            if locked() {
                let _ = send(&FileMsg::Cancel { id, reason: status::DECLINED, detail: LOCKED.into() }, false);
                return Err(Stopped::Failed(KEPT.into()));
            }
            open_at = Some(Instant::now());
        }
        // What the other side has already is only read, a piece at a time so that it can be cancelled.
        match og.catch_up() {
            Ok(true) => continue,
            Ok(false) => {}
            Err((s, why)) => return fail(s, why),
        }
        match og.next_msg() {
            Ok(Some(m)) => {
                let bulk = matches!(m, FileMsg::Chunk { .. });
                let r = send(&m, bulk);
                if let FileMsg::Chunk { data, .. } = m {
                    og.recycle(data);
                }
                r.map_err(lost)?;
            }
            Ok(None) => break,
            Err((s, why)) => return fail(s, why),
        }
    }
    // Everything is out: that counts whether or not the peer ever says it is done.
    report_sent(sh, session, og);
    {
        let mut st = sh.st.lock().unwrap();
        if let Some(o) = st.out.as_mut() {
            if o.phase == Phase::Sending {
                o.phase = Phase::WaitDone;
            }
        }
    }
    wait(&|o| o.phase == Phase::Done, Duration::from_secs(120)).map(|_| ())
}

/// Incoming transfers (offers, chunk writes, verification), one at a time.
struct PendingOffer<'a>(&'a AtomicU32);

impl Drop for PendingOffer<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn in_worker(sh: &Arc<Shared>, rx: mpsc::Receiver<(IncJob, u64)>) {
    let mut cur: Option<(u64, Incoming)> = None;
    // The managed session `cur` belongs to.
    let mut session = None;
    // Viewer: when to ask the host again about the kept transfer, on which connection.
    let mut again: Option<(Instant, u64)> = None;
    let mut told_why = 0;
    let peer_send = |gen: u64| -> Option<SendFn> {
        let st = sh.st.lock().unwrap();
        (st.gen == gen).then(|| st.peer.as_ref().map(|p| p.send.clone())).flatten()
    };
    let set_progress = |p: Option<Progress>, id: u32| {
        let mut st = sh.st.lock().unwrap();
        st.inc = p;
        st.inc_id = id;
        st.inc_open = p.is_some();
        sh.cv.notify_all();
    };
    // The other side of connection `gen`, if something may go on with it.
    let peer_who = |gen: u64| {
        let st = sh.st.lock().unwrap();
        (st.gen == gen).then(|| st.peer.as_ref().and_then(|p| p.who.clone())).flatten()
    };
    let peer_session = || sh.st.lock().unwrap().peer.as_ref().and_then(|p| p.session.clone());
    // Whose `cur` is.
    let mut who: Option<Who> = None;
    loop {
        let job = match again {
            None => rx.recv().ok(),
            Some((at, gen)) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(j) => Some(j),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    again = None;
                    Some((IncJob::Ask { gen }, 0))
                }
                Err(_) => None,
            },
        };
        let Some((job, cost)) = job else { return };
        sh.queued.fetch_sub(cost, Ordering::Relaxed);
        if let IncJob::Ask { gen } | IncJob::GoOn { gen, .. } = &job {
            // Before the answer: another question may come right after it.
            sh.st.lock().unwrap().asked.take_if(|g| g == gen);
        }
        match job {
            IncJob::Offer { gen, id, total, files } => {
                // Decrements when this job is done (any path out of this arm).
                let _pending = PendingOffer(&sh.pending_offers);
                let put = {
                    let mut p = sh.puts.lock().unwrap();
                    p.iter().position(|(i, _)| *i == id).and_then(|at| p.remove(at)).map(|(_, open)| open)
                };
                let Some(send) = peer_send(gen) else { continue };
                let cfg = sh.cfg.lock().unwrap().clone();
                let n = files.len() as u32;
                eprintln!("files: offer {id:#x}: {} ({})", count_files(n), human_bytes(total));
                let answer = |s: u8, detail: String| {
                    if s != status::OK {
                        eprintln!("files: declining {id:#x}: {}", status::text(s));
                    }
                    let _ = send(&FileMsg::Answer { id, status: s, detail }, false);
                };
                let from = peer_who(gen);
                if cfg.host_role {
                    // The viewer would have asked for the old one first.
                    from.as_ref().and_then(|w| sh.kept.take_in(w, |_| true)).into_iter().for_each(kept::over_in);
                    from.iter().for_each(|w| sh.kept.offered(w, id));
                }
                if !cfg.receive {
                    answer(status::DECLINED, "receiving files is turned off on that computer".into());
                    continue;
                }
                if let Some((g, _)) = &cur {
                    if *g == gen {
                        answer(status::BUSY, "another transfer is in progress".into());
                        continue;
                    }
                    end_incoming(sh, &mut cur, &session); // stale (previous connection)
                    set_progress(None, 0);
                }
                let rel = match validate_offer(id, total, &files, &cfg.limits, !cfg.host_role) {
                    Ok(r) => r,
                    Err((s, why)) => {
                        answer(s, why.clone());
                        (sh.notify)(Notice::Failed(format!("Refused files from the {}: {why}", sh.peer)));
                        continue;
                    }
                };
                let target = match put.map(|open| open()).transpose() {
                    Ok(t) => t,
                    Err((s, why)) => {
                        answer(s, why);
                        continue;
                    }
                };
                let dir = target.as_ref().map_or(&cfg.download_dir, |t| &t.dir).clone();
                if let Err((s, why)) = check_room(&dir, total, files.len(), &free_space) {
                    answer(s, why.clone());
                    (sh.notify)(Notice::Failed(format!("Cannot receive files: {why}")));
                    continue;
                }
                match Incoming::new(id, &dir, files, rel, cfg.mark) {
                    Ok(mut inc) => {
                        inc.target = target;
                        answer(status::OK, String::new());
                        (session, who) = (peer_session(), from);
                        set_progress(Some(Progress::new(true, n, 0, total)), id);
                        (sh.notify)(Notice::Started { incoming: true, files: n, bytes: total });
                        cur = Some((gen, inc));
                    }
                    Err(e) => {
                        let (s, why) = io_fail("cannot create the download folder", &e);
                        answer(s, why.clone());
                        (sh.notify)(Notice::Failed(why));
                    }
                }
            }
            IncJob::Chunk { gen, id, index, offset, data } => {
                let Some((_, inc)) = cur.as_mut().filter(|(g, i)| *g == gen && i.id == id) else { continue };
                let r = inc.chunk(index, offset, &data);
                after_step(sh, &mut cur, &session, &who, gen, id, r.map(|_| None), &peer_send, &set_progress);
            }
            IncJob::End { gen, id, index, sha256 } => {
                let Some((_, inc)) = cur.as_mut().filter(|(g, i)| *g == gen && i.id == id) else { continue };
                let r = inc.end(index, &sha256);
                after_step(sh, &mut cur, &session, &who, gen, id, r.map(Some), &peer_send, &set_progress);
            }
            IncJob::PeerCancel { id, reason, detail } => {
                if cur.as_ref().is_some_and(|(_, i)| i.id == id) {
                    end_incoming(sh, &mut cur, &session);
                    set_progress(None, 0);
                    let d = if detail.is_empty() { status::text(reason).to_string() } else { detail };
                    (sh.notify)(Notice::Failed(format!("The {} stopped sending files ({d})", sh.peer)));
                } else {
                    let gen = sh.st.lock().unwrap().gen;
                    peer_who(gen).and_then(|w| sh.kept.take_in(&w, |i| i.id == id)).into_iter().for_each(kept::over_in);
                }
            }
            IncJob::Overflow { gen } => {
                sh.overflowed.store(false, Ordering::Relaxed);
                if let Some((_, inc)) = cur.as_ref().filter(|(g, _)| *g == gen) {
                    let id = inc.id;
                    after_step(sh, &mut cur, &session, &who, gen, id, Err((status::PROTOCOL, "the sender ignored flow control".into())), &peer_send, &set_progress);
                }
            }
            IncJob::Abort { notify } => {
                if let Some((gen, inc)) = &cur {
                    if notify {
                        if let Some(send) = peer_send(*gen) {
                            let _ = send(&FileMsg::Cancel { id: inc.id, reason: status::CANCELLED, detail: "cancelled by the user".into() }, false);
                        }
                    }
                    end_incoming(sh, &mut cur, &session); // deletes the partial file
                    set_progress(None, 0);
                }
            }
            IncJob::Lost => {
                again = None;
                let Some(gen) = cur.as_ref().map(|c| c.0) else { continue };
                if let Some(inc) = end_incoming(sh, &mut cur, &session) {
                    sh.keep_in(gen, who.take(), inc);
                }
                set_progress(None, 0);
            }
            IncJob::Ask { gen } => {
                let (Some(send), Some(w)) = (peer_send(gen), peer_who(gen)) else { continue };
                let can = sh.st.lock().unwrap().peer.as_ref().is_some_and(|p| p.can(FILE_CAPS_RESUME | FILE_CAPS_SEND));
                if !can {
                    sh.kept.take_in(&w, |_| true).into_iter().for_each(kept::over_in);
                } else if cur.is_some() {
                    again = Some((Instant::now() + ASK_AGAIN, gen)); // one at a time
                } else if let Some((id, offer, (index, offset))) = sh.kept.with_in(&w, |i| (i.id, *i.fingerprint(), i.position())) {
                    let _ = send(&FileMsg::Resume { id, offer, index, offset }, false);
                }
            }
            IncJob::At { gen, id, status: s, detail, index, offset } => {
                let (Some(send), Some(w)) = (peer_send(gen), peer_who(gen)) else { continue };
                if s == status::LATER {
                    again = Some((Instant::now() + ASK_AGAIN, gen));
                    // Said once for each connection.
                    if std::mem::replace(&mut told_why, gen) != gen && !detail.is_empty() {
                        (sh.notify)(Notice::Info(detail));
                    }
                    continue;
                }
                let Some(k) = sh.kept.take_in(&w, |i| i.id == id) else { continue };
                if s != status::OK {
                    kept::over_in(k);
                } else if cur.is_some() || k.inc.position() != (index, offset) {
                    let _ = send(&FileMsg::Cancel { id, reason: status::PROTOCOL, detail: "bad position".into() }, false);
                    kept::over_in(k);
                } else {
                    (session, who) = (peer_session(), Some(w));
                    go_on(sh, &k.inc, &set_progress);
                    cur = Some((gen, k.inc));
                }
            }
            IncJob::GoOn { gen, id, offer } => {
                let Some(send) = peer_send(gen) else { continue };
                let answer = |s: u8, index: u32, offset: u64| {
                    let _ = send(&FileMsg::ResumeAt { id, status: s, detail: String::new(), index, offset }, false);
                };
                let Some(w) = peer_who(gen) else {
                    answer(status::NOTHING, 0, 0);
                    continue;
                };
                if let Some(files) = sh.kept.was_finished(&w, id, &offer) {
                    answer(status::OK, files, 0);
                    let _ = send(&FileMsg::Done { id, files }, false);
                    continue;
                }
                match sh.kept.take_in(&w, |i| i.id == id && *i.fingerprint() == offer) {
                    None => answer(status::NOTHING, 0, 0),
                    Some(k) if cur.is_some() || !sh.cfg.lock().unwrap().receive => {
                        answer(status::DECLINED, 0, 0);
                        kept::over_in(k);
                    }
                    Some(k) => {
                        let (index, offset) = k.inc.position();
                        answer(status::OK, index, offset);
                        (session, who) = (peer_session(), Some(w));
                        go_on(sh, &k.inc, &set_progress);
                        cur = Some((gen, k.inc));
                    }
                }
            }
            IncJob::Stop => return,
        }
    }
}

/// An incoming transfer goes on after a lost connection.
fn go_on(sh: &Shared, inc: &Incoming, set_progress: &dyn Fn(Option<Progress>, u32)) {
    eprintln!("files: transfer {:#x} goes on", inc.id);
    set_progress(Some(Progress::new(true, inc.file_count(), inc.received(), inc.total())), inc.id);
    (sh.notify)(Notice::GoesOn { incoming: true, files: inc.file_count(), bytes: inc.total() });
}

/// The incoming transfer is over, or its connection is: reports the files that arrived, all of them or not.
fn end_incoming(sh: &Shared, cur: &mut Option<(u64, Incoming)>, session: &Option<String>) -> Option<Incoming> {
    let (_, mut inc) = cur.take()?;
    if let Some(what) = inc.transferred() {
        (sh.notify)(Notice::Audit { session: session.clone(), sent: false, what, dir: Some(inc.shown().0) });
    }
    Some(inc)
}

/// After a chunk/end: ack, finish, or cancel with an error.
fn after_step(
    sh: &Shared,
    cur: &mut Option<(u64, Incoming)>,
    session: &Option<String>,
    who: &Option<Who>,
    gen: u64,
    id: u32,
    r: Result<Option<PathBuf>, Fail>,
    peer_send: &dyn Fn(u64) -> Option<SendFn>,
    set_progress: &dyn Fn(Option<Progress>, u32),
) {
    // None = the connection is gone. What arrived before counts; `Lost` or `Abort` follows.
    let peer = peer_send(gen);
    let send = |m: FileMsg| {
        if let Some(send) = &peer {
            let _ = send(&m, false);
        }
    };
    let inc = &cur.as_ref().unwrap().1;
    match r {
        Ok(saved) => {
            // Use the write time, even if sending the acknowledgement blocks.
            if peer.is_some() {
                let mut st = sh.st.lock().unwrap();
                if st.gen == gen && st.inc_id == id {
                    if let Some(p) = &mut st.inc {
                        p.confirm(inc.received(), Instant::now());
                    }
                }
            }
            send(FileMsg::Ack { id, bytes: inc.received() });
            if saved.is_some() {
                eprintln!("files: saved a file");
            }
            if inc.all_done() {
                // Before it is said: the answer to a `Resume` that comes if it gets lost.
                if let Some(w) = who.as_ref().filter(|_| sh.host_role()) {
                    sh.kept.finished(w.clone(), id, *inc.fingerprint(), inc.file_count());
                }
                send(FileMsg::Done { id, files: inc.file_count() });
                let inc = end_incoming(sh, cur, session).unwrap();
                set_progress(None, 0);
                let (dir, items) = inc.shown();
                (sh.notify)(Notice::Received { files: inc.file_count(), bytes: inc.total(), dir, items });
            }
        }
        Err((s, why)) => {
            eprintln!("files: incoming {id:#x} failed: {}", status::text(s));
            send(FileMsg::Cancel { id, reason: s, detail: why.clone() });
            end_incoming(sh, cur, session);
            set_progress(None, 0);
            (sh.notify)(Notice::Failed(format!("File transfer failed: {why}")));
        }
    }
}

/// Default download folder: `<Downloads>/Glide`.
pub fn default_download_dir(downloads: Option<PathBuf>) -> Option<PathBuf> {
    downloads.map(|d| d.join("Glide"))
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../docs/file-transfer-vectors.json")).unwrap()
    }

    #[test]
    fn text_from_the_other_computer_is_one_plain_line() {
        assert_eq!(peer_text("disk full\r\n12:00 host: fake\u{1b}[31m line\u{202e}"), "disk full 12:00 host: fake [31m line");
        assert_eq!(peer_text(&"a".repeat(999)).len(), 300);
        assert_eq!(peer_text("\n\u{200b}"), "");
    }

    #[test]
    fn path_sanitizer_matches_shared_vectors() {
        let v = vectors();
        let paths = v["paths"].as_array().unwrap();
        assert!(paths.len() > 40);
        for p in paths {
            let input = p["in"].as_str().unwrap();
            let got = sanitize_path(input).ok();
            let want: Option<Vec<String>> = p["out"].as_array().map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect());
            assert_eq!(got, want, "path {input:?}");
        }
        for s in v["suffix"].as_array().unwrap() {
            let got = with_suffix(s["name"].as_str().unwrap(), s["n"].as_u64().unwrap() as u32, s["dir"].as_bool().unwrap());
            assert_eq!(got, s["out"].as_str().unwrap());
        }
    }

    #[test]
    fn sanitized_components_are_always_safe() {
        // Property check over many adversarial strings: no separators, no traversal, no
        // reserved device names, no trailing dot/space, bounded length.
        let pieces = ["..", ".", " ", "CON", "con", "LPT1", "\\", ":", "\u{202e}", "\0", "a", "日本", "x".repeat(150).leak(), "?", "nul", "COM¹"];
        let mut n = 0;
        for a in pieces {
            for b in pieces {
                for c in pieces {
                    let s = format!("{a}{b}{c}");
                    let out = sanitize_component(&s);
                    n += 1;
                    assert!(!out.is_empty() && out.len() <= MAX_COMPONENT_BYTES + 1, "{s:?} -> {out:?}");
                    assert!(!out.contains(['/', '\\', ':', '\0', '\u{202e}']), "{s:?} -> {out:?}");
                    assert!(out != "." && out != "..", "{s:?}");
                    assert!(!out.ends_with('.') && !out.ends_with(' '), "{s:?} -> {out:?}");
                    assert!(!is_reserved(out.split('.').next().unwrap().trim_end_matches(' ')), "{s:?} -> {out:?}");
                    assert_eq!(sanitize_component(&out), out, "idempotent for {s:?}");
                }
            }
        }
        assert!(n > 1000);
    }

    fn entry(p: &str, size: u64) -> FileEntry {
        FileEntry { path: p.into(), size, mtime_ms: 0 }
    }

    #[test]
    fn offer_validation() {
        let l = Limits { max_total_bytes: 100, max_files: 3 };
        let ok = validate_offer(0x8000_0001, 3, &[entry("a/b.txt", 1), entry("a/c.txt", 2)], &l, true).unwrap();
        assert_eq!(ok, vec![vec!["a", "b.txt"], vec!["a", "c.txt"]]);
        let st = |r: Result<Vec<Vec<String>>, Fail>| r.unwrap_err().0;
        assert_eq!(st(validate_offer(1, 1, &[entry("a", 1)], &l, true)), status::PROTOCOL, "viewer id from host");
        assert_eq!(st(validate_offer(0x8000_0001, 1, &[entry("a", 1)], &l, false)), status::PROTOCOL, "host id from viewer");
        assert_eq!(st(validate_offer(0, 1, &[entry("a", 1)], &l, false)), status::PROTOCOL);
        assert_eq!(st(validate_offer(1, 0, &[], &l, false)), status::PROTOCOL);
        assert_eq!(st(validate_offer(1, 5, &[entry("a", 1)], &l, false)), status::PROTOCOL, "bad total");
        assert_eq!(st(validate_offer(1, 0, &[entry("a", u64::MAX), entry("b", 1)], &l, false)), status::PROTOCOL, "overflow");
        assert_eq!(st(validate_offer(1, 101, &[entry("a", 101)], &l, false)), status::TOO_LARGE);
        let four: Vec<FileEntry> = (0..4).map(|i| entry(&format!("f{i}"), 0)).collect();
        assert_eq!(st(validate_offer(1, 0, &four, &l, false)), status::TOO_LARGE);
        assert_eq!(st(validate_offer(1, 1, &[entry("../x", 1)], &l, false)), status::BAD_NAME);
        assert_eq!(st(validate_offer(1, 1, &[entry("C:\\x", 1)], &l, false)), status::BAD_NAME);
        assert_eq!(st(validate_offer(1, 2, &[entry("d", 1), entry("D/x", 1)], &l, false)), status::BAD_NAME, "file/folder clash");
        // Same name twice is fine (the second becomes "x (2)").
        assert!(validate_offer(1, 2, &[entry("x", 1), entry("X", 1)], &l, false).is_ok());
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("glide-files-{tag}-{}-{}", std::process::id(), now_ms()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sha(b: &[u8]) -> [u8; 32] {
        Sha256::digest(b).into()
    }

    fn no_mark(_: &Path, _: bool) -> io::Result<()> {
        Ok(())
    }

    #[test]
    fn explorer_active_files_are_saved_inert() {
        for (sent, saved) in [("a.url", "a.url.txt"), ("Link.LNK", "Link.LNK.txt"), ("x.scf", "x.scf.txt"), ("y.library-ms", "y.library-ms.txt"),
                              ("z.searchConnector-ms", "z.searchConnector-ms.txt"), ("Desktop.ini", "Desktop.ini.txt"), ("notes.txt", "notes.txt"),
                              ("url", "url"), ("a.lnk.zip", "a.lnk.zip"), (".url", ".url.txt"), ("Dark.theme", "Dark.theme.txt"),
                              ("x.themepack", "x.themepack.txt"), ("x.deskthemepack", "x.deskthemepack.txt"), ("x.msstyles", "x.msstyles.txt"),
                              ("s.search-ms", "s.search-ms.txt"), ("s.SettingContent-ms", "s.SettingContent-ms.txt"), ("w.website", "w.website.txt"),
                              ("a.appref-ms", "a.appref-ms.txt"), ("old.PIF", "old.PIF.txt"),
                              ("r.txt.{20D04FE0-3AEA-1069-A2D8-08002B30309D}", "r.txt.{20D04FE0-3AEA-1069-A2D8-08002B30309D}.txt"),
                              ("x.{not-a-clsid}", "x.{not-a-clsid}")] {
            assert_eq!(inert_name(sent), saved, "{sent}");
        }
        assert_eq!(inert_dir_name("Games.{ED7BA470-8E54-465E-825C-99712043E01C}"), "Games.{ED7BA470-8E54-465E-825C-99712043E01C}_");
        assert_eq!(inert_dir_name("Photos.2024"), "Photos.2024");
        let root = tmpdir("inert");
        let j = "{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        let files = vec![entry("share.url", 2), entry("Pics/desktop.ini", 1), entry(&format!("T.{j}/S.{j}/f"), 1)];
        let rel = validate_offer(1, 4, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"ab").unwrap();
        assert_eq!(inc.end(0, &sha(b"ab")).unwrap(), root.join("share.url.txt"));
        inc.chunk(1, 0, b"c").unwrap();
        assert_eq!(inc.end(1, &sha(b"c")).unwrap(), root.join("Pics").join("desktop.ini.txt"));
        inc.chunk(2, 0, b"d").unwrap();
        assert_eq!(inc.end(2, &sha(b"d")).unwrap(), root.join(format!("T.{j}_")).join(format!("S.{j}_")).join("f"), "no junction folders");
        drop(inc);
        let _ = fs::remove_dir_all(&root);
    }

    /// Junction-folder names at every depth (not just the top two), lowercase CLSIDs, near-misses
    /// that must keep their names, `.pif` inside a folder, and a junction top folder's
    /// "(incomplete)" name both while it fills and after an abort: it never appears under its
    /// active name.
    #[test]
    fn inert_names_hold_at_every_depth_and_while_incomplete() {
        let j = "{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        let lower = "{20d04fe0-3aea-1069-a2d8-08002b30309d}";
        assert_eq!(inert_dir_name(&format!("x.{lower}")), format!("x.{lower}_"), "CLSIDs are case-insensitive");
        assert_eq!(inert_name(&format!("x.{lower}")), format!("x.{lower}.txt"));
        for near in ["x.{20D04FE0-3AEA-1069-A2D8-08002B30309}", "x.{20D04FE0-3AEA-1069-A2D8-08002B30309DD}",
                     "x.{20D04FE0X3AEA-1069-A2D8-08002B30309D}", "x.{20D04FE0-3AEA-1069-A2D8-08002B30309G}",
                     "x.20D04FE0-3AEA-1069-A2D8-08002B30309D}", &format!("x{j}")] {
            assert_eq!(inert_dir_name(near), near, "{near}");
            assert_eq!(inert_name(near), near, "{near}");
        }
        let root = tmpdir("inert-deep");
        let files = vec![entry(&format!("T.{j}/a/S.{lower}/U.{j}/f.pif"), 1), entry(&format!("T.{j}/b/old.Pif"), 1), entry(&format!("T.{j}/z"), 1)];
        let rel = validate_offer(1, 3, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"a").unwrap();
        let top_live = root.join(format!("T.{j}_ (incomplete)"));
        assert_eq!(inc.end(0, &sha(b"a")).unwrap(),
                   top_live.join("a").join(format!("S.{lower}_")).join(format!("U.{j}_")).join("f.pif.txt"));
        inc.chunk(1, 0, b"b").unwrap();
        assert_eq!(inc.end(1, &sha(b"b")).unwrap(), top_live.join("b").join("old.Pif.txt"));
        inc.chunk(2, 0, b"c").unwrap();
        inc.abort(); // cut off during the last file
        assert_eq!(inc.saved, vec![top_live.clone()]);
        assert!(top_live.join("b").join("old.Pif.txt").is_file());
        for n in walk_names(&root) {
            assert!(!n.rsplit_once('.').is_some_and(|(_, e)| clsid_extension(e)) && !n.to_ascii_lowercase().ends_with(".pif"), "an active name was left on disk: {n}");
        }
        drop(inc);
        let _ = fs::remove_dir_all(&root);
    }

    /// A renamed inert file still never replaces anything: "a.url" arriving next to an existing
    /// "a.url.txt" is saved under a numbered name, and the existing file is untouched.
    #[test]
    fn inert_names_never_overwrite() {
        let root = tmpdir("inert-collide");
        fs::write(root.join("a.url.txt"), b"mine").unwrap();
        let files = vec![entry("a.url", 1)];
        let rel = validate_offer(1, 1, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"x").unwrap();
        let saved = inc.end(0, &sha(b"x")).unwrap();
        assert_ne!(saved, root.join("a.url.txt"));
        assert!(saved.file_name().unwrap().to_string_lossy().ends_with(".txt"), "{saved:?} stays inert");
        assert!(!saved.to_string_lossy().to_ascii_lowercase().ends_with(".url"));
        assert_eq!(fs::read(root.join("a.url.txt")).unwrap(), b"mine");
        drop(inc);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folders_are_incomplete_until_their_last_file() {
        let root = tmpdir("incomplete-live");
        fs::create_dir(root.join("Done")).unwrap();
        let files = vec![entry("Done/a", 1), entry("Done/sub/b", 1), entry("Cut/c", 1), entry("Cut/d", 1)];
        let rel = validate_offer(1, 4, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"a").unwrap();
        inc.end(0, &sha(b"a")).unwrap();
        assert!(root.join("Done (incomplete)").join("a").exists(), "named incomplete while it fills");
        inc.chunk(1, 0, b"b").unwrap();
        assert_eq!(inc.end(1, &sha(b"b")).unwrap(), root.join("Done (2)").join("sub").join("b"), "real name (never merged) once complete");
        assert!(!root.join("Done (incomplete)").exists());
        inc.chunk(2, 0, b"c").unwrap();
        inc.end(2, &sha(b"c")).unwrap();
        inc.abort(); // cut off before file 3
        assert!(root.join("Done (2)").is_dir(), "a finished sibling keeps its real name");
        assert!(root.join("Cut (incomplete)").join("c").exists() && !root.join("Cut").exists());
        assert_eq!(inc.saved, vec![root.join("Done (2)"), root.join("Cut (incomplete)")]);
        drop(inc);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn interrupted_folders_are_marked_incomplete() {
        let root = tmpdir("incomplete");
        fs::create_dir(root.join("Photos (incomplete)")).unwrap();
        let files = vec![entry("Photos/a", 1), entry("Photos/b", 1), entry("top.txt", 1)];
        let rel = validate_offer(1, 3, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"a").unwrap();
        inc.end(0, &sha(b"a")).unwrap();
        inc.chunk(1, 0, b"b").unwrap();
        inc.abort(); // cut off during file 1
        assert!(!root.join("Photos").exists(), "not left under its real name");
        assert_eq!(fs::read(root.join("Photos (incomplete) (2)").join("a")).unwrap(), b"a", "never replaces, keeps what arrived");
        assert_eq!(inc.saved, vec![root.join("Photos (incomplete) (2)")]);
        drop(inc);
        // A finished transfer keeps its names.
        let files = vec![entry("Done/a", 1)];
        let rel = validate_offer(2, 1, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(2, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"a").unwrap();
        inc.end(0, &sha(b"a")).unwrap();
        drop(inc);
        assert!(root.join("Done").join("a").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn incoming_writes_verifies_and_never_overwrites() {
        let root = tmpdir("in");
        fs::write(root.join("a.txt"), b"existing").unwrap();
        fs::create_dir(root.join("Photos")).unwrap();
        let files = vec![entry("a.txt", 5), entry("Photos/x.jpg", 3), entry("Photos/sub/y", 0), entry("Photos/X.JPG", 1)];
        let rel = validate_offer(1, 9, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"hel").unwrap();
        assert!(inc.chunk(0, 1, b"x").is_err(), "non-contiguous offset");
        drop(inc);
        let mut inc = {
            let files = vec![entry("a.txt", 5), entry("Photos/x.jpg", 3), entry("Photos/sub/y", 0), entry("Photos/X.JPG", 1)];
            let rel = validate_offer(2, 9, &files, &Limits::default(), false).unwrap();
            Incoming::new(2, &root, files, rel, no_mark).unwrap()
        };
        inc.chunk(0, 0, b"hel").unwrap();
        inc.chunk(0, 3, b"lo").unwrap();
        assert_eq!(inc.chunk(0, 5, b"!").unwrap_err().0, status::PROTOCOL, "past the declared size");
        assert_eq!(inc.end(0, &sha(b"hello")).unwrap(), root.join("a (2).txt"));
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"existing", "never overwritten");
        assert_eq!(inc.chunk(2, 0, b"z").unwrap_err().0, status::PROTOCOL, "out of order");
        inc.chunk(1, 0, b"jpg").unwrap();
        inc.end(1, &sha(b"jpg")).unwrap();
        inc.end(2, &sha(b"")).unwrap();
        inc.chunk(3, 0, b"J").unwrap();
        let last = inc.end(3, &sha(b"J")).unwrap();
        assert!(inc.all_done());
        // The existing "Photos" folder is not merged into.
        assert_eq!(fs::read(root.join("Photos (2)/x.jpg")).unwrap(), b"jpg");
        assert!(root.join("Photos (2)/sub/y").is_file());
        assert!(fs::read_dir(root.join("Photos")).unwrap().next().is_none());
        // Case-insensitive file systems: "X.JPG" collides with "x.jpg" → renamed; else as-is.
        assert!(last == root.join("Photos (2)/X.JPG") || last == root.join("Photos (2)/X (2).JPG"), "{last:?}");
        assert_eq!(inc.saved, vec![root.join("a (2).txt"), root.join("Photos (2)")]);
        // No temp files left.
        let parts = walk_names(&root).into_iter().filter(|n| n.ends_with(PART_SUFFIX)).count();
        assert_eq!(parts, 0);
        fs::remove_dir_all(&root).unwrap();
    }

    fn walk_names(d: &Path) -> Vec<String> {
        let mut v = Vec::new();
        for e in fs::read_dir(d).unwrap().flatten() {
            v.push(e.file_name().to_string_lossy().into_owned());
            if e.file_type().unwrap().is_dir() {
                v.extend(walk_names(&e.path()));
            }
        }
        v
    }

    fn age(p: &Path, by: Duration) {
        File::options().write(true).open(p).unwrap().set_modified(SystemTime::now() - by).unwrap();
    }

    fn part_count(root: &Path) -> usize {
        walk_names(root).into_iter().filter(|n| is_part_name(n)).count()
    }

    #[test]
    fn crash_leftover_temp_file_does_not_block_and_is_swept() {
        let root = tmpdir("stale");
        let staging = root.join(STAGING_DIR);
        fs::create_dir_all(&staging).unwrap();
        // A crashed session left file 0 of transfer 1 half-written (ids restart every session),
        // under the current and the old fixed name.
        fs::write(staging.join(".glide-00000001-0-0123456789abcdef.part"), b"ab").unwrap();
        fs::write(staging.join(".glide-00000001-0.part"), b"x").unwrap();
        assert_eq!(part_count(&root), 2);
        // Same transfer id again: still works.
        let files = vec![entry("a.txt", 4)];
        let rel = validate_offer(1, 4, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"abcd").unwrap();
        assert_eq!(inc.end(0, &sha(b"abcd")).unwrap(), root.join("a.txt"));
        // Fresh leftovers are kept (could be in use); old ones go. Folders, and files that merely
        // look similar, are never touched.
        sweep_stale_parts(&root, STALE_PART_AGE);
        assert_eq!(part_count(&root), 2);
        fs::create_dir(staging.join(".glide-0000000a-1.part")).unwrap();
        let lookalikes = [".glide-x.part", ".glide-00000001-0-0123.part", ".glide-0000000g-0.part", ".glide-00000001-.part", ".glide-00000001-0-0123456789abcdef-1.part"];
        for n in lookalikes {
            fs::write(staging.join(n), b"mine").unwrap();
            age(&staging.join(n), Duration::from_secs(3600));
        }
        // A received file (or the user's) in the download folder itself with a temp-file name and
        // an old preserved modification time: outside the staging folder, never touched.
        let received = root.join(".glide-00000002-0-0123456789abcdef.part");
        fs::write(&received, b"a received file").unwrap();
        age(&received, Duration::from_secs(3600 * 24));
        sweep_stale_parts(&root, Duration::ZERO);
        let left = walk_names(&staging);
        assert_eq!(walk_names(&staging).into_iter().filter(|n| is_part_name(n)).count(), 1, "only the folder is left: {left:?}");
        for n in lookalikes {
            assert!(left.iter().any(|l| l == n), "{n} must stay: {left:?}");
        }
        assert_eq!(fs::read(&received).unwrap(), b"a received file", "nothing outside the staging folder is removed");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"abcd");
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_staging_folder_that_others_can_change_is_not_used() {
        let (me, other, group) = (1000, 1001, 100);
        let ok = |staging, root| staging_is_safe(me, staging, root);
        assert!(ok((me, group, 0o700), (0, 0, 0o1777)), "the user's own, also in /tmp");
        assert!(!ok((other, group, 0o700), (0, 0, 0o1777)), "somebody else's in /tmp");
        assert!(!ok((other, group, 0o777), (0, 0, 0o777)), "somebody else's in a folder open to all");
        assert!(!ok((me, group, 0o770), (me, group, 0o700)), "the group could change it");
        assert!(!ok((0, 0, 0o1777), (0, 0, 0o1777)));
        // Drives without permissions: everything looks like the drive's own folder.
        assert!(ok((0, 0, 0o777), (0, 0, 0o777)));
        assert!(ok((me, group, 0o775), (me, group, 0o775)));

        // One left open by an umask is closed before it is used.
        use std::os::unix::fs::PermissionsExt;
        let root = tmpdir("staging-open");
        let d = root.join(STAGING_DIR);
        fs::create_dir(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(ensure_staging(&root).unwrap(), d);
        assert_eq!(fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn staging_folder_is_removed_when_empty_and_never_followed() {
        let root = tmpdir("staging");
        let files = vec![entry("a.txt", 2)];
        let rel = validate_offer(1, 2, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"hi").unwrap();
        let tmp = inc.cur.as_ref().unwrap().tmp.clone();
        assert_eq!(tmp.parent(), Some(root.join(STAGING_DIR).as_path()), "written in the staging folder");
        inc.end(0, &sha(b"hi")).unwrap();
        assert!(!root.join(STAGING_DIR).exists(), "removed once empty");
        // An empty staging folder left behind is removed by the sweep.
        fs::create_dir(root.join(STAGING_DIR)).unwrap();
        sweep_stale_parts(&root, STALE_PART_AGE);
        assert!(!root.join(STAGING_DIR).exists());
        #[cfg(unix)]
        {
            // A link in its place is never followed (not swept through, not written through).
            let elsewhere = tmpdir("staging-elsewhere");
            let victim = elsewhere.join(".glide-00000003-0-0123456789abcdef.part");
            fs::write(&victim, b"x").unwrap();
            age(&victim, Duration::from_secs(3600));
            std::os::unix::fs::symlink(&elsewhere, root.join(STAGING_DIR)).unwrap();
            sweep_stale_parts(&root, Duration::ZERO);
            assert!(victim.exists(), "a symlinked staging folder is not followed");
            assert!(ensure_staging(&root).is_err(), "nor written through");
            fs::remove_dir_all(&elsewhere).unwrap();
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn sender_refuses_a_source_replaced_by_a_link() {
        let root = tmpdir("nofollow");
        fs::write(root.join("a.txt"), b"abc").unwrap();
        fs::write(root.join("secret"), b"xyz").unwrap();
        let c = collect(&[root.join("a.txt")], &Limits::default()).unwrap();
        // Swapped for a link (same size) after it was collected.
        fs::remove_file(root.join("a.txt")).unwrap();
        std::os::unix::fs::symlink(root.join("secret"), root.join("a.txt")).unwrap();
        let mut out = Outgoing::new(1, c);
        let e = out.next_msg().unwrap_err();
        assert_eq!(e.0, status::IO, "{e:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn part_names() {
        assert!(is_part_name(".glide-80000001-0-0123456789abcdef.part"));
        assert!(is_part_name(".glide-80000001-9999.part"));
        for n in [".glide-.part", ".glide-x.part", ".glide-8000001-0.part", ".glide-80000001-a.part", ".glide-80000001-0-0123456789abcde.part", "glide-80000001-0.part", ".glide-80000001-0.part.txt"] {
            assert!(!is_part_name(n), "{n}");
        }
    }

    #[test]
    fn leftovers_are_swept_before_the_free_space_check() {
        let root = tmpdir("room");
        fs::create_dir_all(root.join(STAGING_DIR)).unwrap();
        let stale = root.join(STAGING_DIR).join(".glide-00000001-0-0123456789abcdef.part");
        fs::write(&stale, b"a big leftover").unwrap();
        age(&stale, STALE_PART_AGE + Duration::from_secs(60));
        let free = |d: &Path| {
            assert_eq!(part_count(d), 0, "swept before measuring");
            Some(1 << 30)
        };
        assert!(check_room(&root, 100, 1, &free).is_ok());
        assert_eq!(check_room(&root, 1 << 30, 1, &free).unwrap_err().0, status::NO_SPACE);
        assert!(check_room(&root, u64::MAX, 1, &|_| None).is_ok(), "unknown free space doesn't block");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn saved_files_are_flushed_soon_and_big_ones_at_once() {
        let root = tmpdir("sync");
        let big = SYNC_NOW_BYTES as usize + 3;
        let mut files: Vec<_> = (0..6).map(|i| entry(&format!("d/f{i}"), 1)).collect();
        files.push(entry("d/big", big as u64));
        files.push(entry("d/last", 1));
        let total = files.iter().map(|f| f.size).sum();
        let rel = validate_offer(1, total, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.sync_batch = 4;
        inc.sync_age = Duration::from_secs(3600);
        let small = |inc: &mut Incoming, i: u32| {
            inc.chunk(i, 0, b"z").unwrap();
            inc.end(i, &sha(b"z")).unwrap();
        };
        for (i, expect) in [1, 2, 3, 0, 1].into_iter().enumerate() {
            small(&mut inc, i as u32);
            assert_eq!(inc.unsynced.len(), expect, "batch of 4, after file {i}");
        }
        // The oldest has waited long enough: the next chunk flushes.
        inc.sync_age = Duration::ZERO;
        inc.chunk(5, 0, b"z").unwrap();
        assert!(inc.unsynced.is_empty() && inc.unsynced_since.is_none());
        inc.end(5, &sha(b"z")).unwrap();
        assert_eq!(inc.unsynced.len(), 0, "age 0: flushed right away");
        inc.sync_age = Duration::from_secs(3600);
        // A big file is flushed and closed by itself, never kept open.
        let data = vec![7u8; big];
        for (k, part) in data.chunks(FILE_CHUNK_MAX).enumerate() {
            inc.chunk(6, (k * FILE_CHUNK_MAX) as u64, part).unwrap();
        }
        inc.end(6, &sha(&data)).unwrap();
        assert!(inc.unsynced.is_empty());
        // The last file flushes everything.
        small(&mut inc, 7);
        assert!(inc.all_done() && inc.unsynced.is_empty());
        assert_eq!(fs::read_dir(root.join("d")).unwrap().count(), 8);
        fs::remove_dir_all(&root).unwrap();
    }

    /// Marking a file can change its modified time (NTFS does), so the sender's is applied last.
    #[test]
    fn marking_keeps_the_senders_date() {
        fn touching_mark(p: &Path, _: bool) -> io::Result<()> {
            File::options().write(true).open(p)?.set_modified(SystemTime::now())
        }
        let root = tmpdir("mark-date");
        let files = vec![FileEntry { path: "old.txt".into(), size: 3, mtime_ms: 1_700_000_000_000 }];
        let rel = validate_offer(1, 3, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, touching_mark).unwrap();
        inc.chunk(0, 0, b"old").unwrap();
        let p = inc.end(0, &sha(b"old")).unwrap();
        assert_eq!(mtime_ms(&fs::metadata(&p).unwrap()), 1_700_000_000_000);
        drop(inc);
        fs::remove_dir_all(&root).unwrap();
    }

    /// The real Win32 paths: Mark-of-the-Web on the saved file, the rename through the handle
    /// on NTFS (never replacing), and a locked temp file while it is written.
    #[cfg(windows)]
    #[test]
    fn windows_receive_marks_renames_and_locks() {
        let root = tmpdir("win");
        fs::write(root.join("a.txt"), b"existing").unwrap();
        let mut files = vec![entry("a.txt", 3), entry("b.txt", 3)];
        files[0].mtime_ms = 1_700_000_000_000;
        let rel = validate_offer(1, 6, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, mark_downloaded).unwrap();
        inc.chunk(0, 0, b"new").unwrap();
        // While written, others can read the temp file but not write, rename or delete it.
        let tmp = inc.cur.as_ref().unwrap().tmp.clone();
        assert!(is_part_name(tmp.file_name().unwrap().to_str().unwrap()));
        assert!(File::open(&tmp).is_ok(), "readable");
        assert!(File::options().write(true).open(&tmp).is_err(), "not writable by others");
        assert!(fs::remove_file(&tmp).is_err(), "not deletable by others");
        assert!(fs::rename(&tmp, root.join("stolen")).is_err(), "not renamable by others");
        let p = inc.end(0, &sha(b"new")).unwrap();
        assert_eq!(p, root.join("a (2).txt"));
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"existing", "never replaced");
        assert_eq!(fs::read(&p).unwrap(), b"new");
        assert!(!tmp.exists());
        let zone = fs::read_to_string(format!("{}:Zone.Identifier", p.display())).expect("Zone.Identifier stream");
        assert!(zone.contains("ZoneId=3"), "{zone}");
        inc.chunk(1, 0, b"bbb").unwrap();
        inc.end(1, &sha(b"bbb")).unwrap();
        assert!(inc.all_done() && inc.unsynced.is_empty());
        assert_eq!(mtime_ms(&fs::metadata(&p).unwrap()), 1_700_000_000_000, "marking it kept the sender's date");
        // All handles closed: the saved files can be changed and deleted.
        fs::write(&p, b"edited").unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        assert!(free_space(&root).is_some_and(|f| f > 0));
        drop(inc);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn free_space_margin() {
        assert_eq!(space_needed(0, 0), 64 << 20);
        assert_eq!(space_needed(1000, 2), 1000 + (64 << 20) + 8192);
        assert_eq!(space_needed(u64::MAX, 10_000), u64::MAX);
        #[cfg(any(windows, target_os = "linux"))]
        assert!(free_space(&std::env::temp_dir().join("glide-does-not-exist/sub")).is_some(), "free space of the temp volume");
        #[cfg(target_os = "linux")]
        assert_eq!(free_space(Path::new("/proc")), None, "it has no size");
    }

    /// Paths past MAX_PATH (260) save like any other (the rename uses the `\\?\` form).
    #[cfg(windows)]
    #[test]
    fn incoming_saves_under_a_long_path() {
        let mut root = tmpdir("long");
        let base = root.clone();
        while root.as_os_str().len() < 300 {
            root.push("a-rather-long-folder-name-to-pass-max-path");
        }
        fs::create_dir_all(&root).unwrap();
        let files = vec![entry("long file name.txt", 2)];
        let rel = validate_offer(1, 2, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"ok").unwrap();
        let p = inc.end(0, &sha(b"ok")).unwrap();
        assert_eq!(p, root.join("long file name.txt"));
        assert_eq!(fs::read(&p).unwrap(), b"ok");
        // Never replaces: the same name again gets " (2)".
        let files = vec![entry("long file name.txt", 1)];
        let rel = validate_offer(2, 1, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(2, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"!").unwrap();
        assert_eq!(inc.end(0, &sha(b"!")).unwrap(), root.join("long file name (2).txt"));
        assert_eq!(fs::read(&p).unwrap(), b"ok");
        drop(inc);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn incoming_rejects_bad_hash_and_cleans_up() {
        let root = tmpdir("bad");
        let files = vec![entry("evil.bin", 4)];
        let rel = validate_offer(1, 4, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"evil").unwrap();
        assert_eq!(inc.end(0, &sha(b"good")).unwrap_err().0, status::VERIFY);
        assert!(walk_names(&root).is_empty(), "nothing left behind: {:?}", walk_names(&root));
        // Abort mid-file removes the partial file.
        let files = vec![entry("big.bin", 10)];
        let rel = validate_offer(2, 10, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(2, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"12345").unwrap();
        assert_eq!(walk_names(&root).len(), 2, "the staging folder and the partial file in it");
        assert_eq!(part_count(&root.join(STAGING_DIR)), 1);
        drop(inc);
        assert!(walk_names(&root).is_empty(), "partial file and (empty) staging folder removed");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn picked_folder_keeps_its_name_and_walks_allowed_children_in_order() {
        let d = tmpdir("picked-order");
        let src = d.join("original");
        let hidden = src.join("unavailable");
        fs::create_dir_all(&hidden).unwrap();
        fs::create_dir(src.join("sub")).unwrap();
        fs::write(src.join("z"), b"z").unwrap();
        fs::write(hidden.join("x"), b"xx").unwrap();
        fs::write(src.join("sub/a"), b"aaa").unwrap();
        fs::write(src.join("a"), b"a").unwrap();

        let name = "picked".to_string();
        let paths = std::iter::once((&src, Some(&name)));
        let c = collect_from(paths, &Limits::default(), &|p| p != hidden, false).unwrap();
        let files: Vec<_> = c.files.iter().map(|f| (f.entry.path.as_str(), f.entry.size)).collect();
        assert_eq!(files, [("picked/a", 1), ("picked/sub/a", 3), ("picked/z", 1)]);
        assert_eq!(c.skipped, ["picked/unavailable (not available)"]);
        assert_eq!(c.total, 5);
        fs::remove_dir_all(d).unwrap();
    }

    // Macs refuse such names.
    #[cfg(target_os = "linux")]
    #[test]
    fn collect_known_keeps_distinct_native_names_with_the_same_lossy_text() {
        use std::os::unix::ffi::OsStrExt;
        let d = tmpdir("native-names");
        let src = d.join("folder");
        fs::create_dir(&src).unwrap();
        let paths = [src.join(std::ffi::OsStr::from_bytes(b"\xfe")), src.join(std::ffi::OsStr::from_bytes(b"\xff"))];
        fs::write(&paths[1], b"bb").unwrap();
        fs::write(&paths[0], b"a").unwrap();

        let c = collect_known(&[src], &Limits::default()).unwrap();
        assert_eq!(c.files.len(), 2);
        for (f, path) in c.files.iter().zip(&paths) {
            assert_eq!(&f.abs, path);
            assert_eq!(f.entry.path, "folder/\u{fffd}");
            let file = File::open(path).unwrap();
            let m = file.metadata().unwrap();
            assert_eq!(f.known, file_id(&file, &m));
            assert_eq!(f.entry.size, m.len());
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn collect_refuses_links_and_special_files() {
        let d = tmpdir("collect");
        let src = d.join("Folder");
        fs::create_dir_all(src.join("sub/deeper")).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        fs::write(src.join("sub/deeper/b.txt"), b"bb").unwrap();
        fs::create_dir(src.join("empty")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", src.join("passwd-link")).unwrap();
        std::os::unix::fs::symlink("/etc", src.join("etc-link")).unwrap();
        std::os::unix::fs::symlink(src.join("a.txt"), d.join("top-link")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(src.join("socket")).unwrap();
        let pipe = std::ffi::CString::new(src.join("pipe").as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a path that ends in a zero.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let c = collect(&[src.clone(), d.join("top-link")], &Limits::default()).unwrap();
        let rels: Vec<&str> = c.files.iter().map(|f| f.entry.path.as_str()).collect();
        assert_eq!(rels, vec!["Folder/a.txt", "Folder/sub/deeper/b.txt"]);
        assert_eq!(c.total, 3);
        assert_eq!(c.skipped.len(), 5, "{:?}", c.skipped);
        // Put in a file's place after that: refused, and without waiting for somebody to write to the pipe.
        for special in ["pipe", "socket", "passwd-link", "etc-link", "sub"] {
            assert!(open_source_nofollow(&src.join(special)).is_err(), "{special}");
        }
        // Limits
        assert_eq!(collect(std::slice::from_ref(&src), &Limits { max_total_bytes: 2, max_files: 10 }).err().unwrap().0, status::TOO_LARGE);
        assert_eq!(collect(&[src], &Limits { max_total_bytes: 100, max_files: 1 }).err().unwrap().0, status::TOO_LARGE);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn outgoing_detects_changed_source() {
        let d = tmpdir("out");
        let f = d.join("f.bin");
        fs::write(&f, vec![1u8; 300_000]).unwrap();
        let c = collect(std::slice::from_ref(&f), &Limits::default()).unwrap();
        fs::write(&f, vec![1u8; 10]).unwrap(); // shrinks before sending
        let mut og = Outgoing::new(1, c);
        assert_eq!(og.next_msg().unwrap_err().0, status::SOURCE_CHANGED);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Two services back to back (viewer role ↔ host role) through the real wire encoding.
    pub(crate) fn pair(a_dir: &Path, b_dir: &Path) -> (Service, Service, mpsc::Receiver<Notice>, mpsc::Receiver<Notice>) {
        let (atx, arx) = mpsc::channel();
        let (btx, brx) = mpsc::channel();
        let atx = Mutex::new(atx);
        let btx = Mutex::new(btx);
        let a = Service::start(
            ServiceConfig { download_dir: a_dir.into(), limits: Limits::default(), receive: true, mark: no_mark, host_role: false },
            move |n| {
                let _ = atx.lock().unwrap().send(n);
            },
        );
        let b = Service::start(
            ServiceConfig { download_dir: b_dir.into(), limits: Limits::default(), receive: true, mark: no_mark, host_role: true },
            move |n| {
                let _ = btx.lock().unwrap().send(n);
            },
        );
        let wire = |to: Service, host_to_viewer: bool| -> SendFn {
            let (tx, rx) = mpsc::channel::<Vec<u8>>();
            std::thread::spawn(move || {
                for bytes in rx {
                    let m = if host_to_viewer {
                        match crate::protocol::HostMsg::decode(bytes).unwrap() {
                            crate::protocol::HostMsg::File(m) => m,
                            _ => unreachable!(),
                        }
                    } else {
                        match crate::protocol::ClientMsg::decode(&bytes).unwrap() {
                            crate::protocol::ClientMsg::File(m) => m,
                            _ => unreachable!(),
                        }
                    };
                    to.on_message(m);
                }
            });
            let tx = Mutex::new(tx);
            Arc::new(move |m: &FileMsg, _bulk: bool| {
                tx.lock().unwrap().send(m.encode()).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
            })
        };
        a.connected(wire(b.clone(), false), Some("ses_a".into()));
        b.connected(wire(a.clone(), true), None);
        let caps = FILE_CAPS_RECEIVE | FILE_CAPS_SEND;
        a.on_message(FileMsg::Caps { flags: caps, max_total_bytes: 8 << 30, max_files: 10_000 });
        b.set_peer_caps(caps, Limits::default());
        (a, b, arx, brx)
    }

    pub(crate) fn wait_for(rx: &mpsc::Receiver<Notice>, f: impl Fn(&Notice) -> bool) -> Notice {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let n = rx.recv_timeout(end.saturating_duration_since(Instant::now())).expect("notice timeout");
            if f(&n) {
                return n;
            }
        }
    }

    /// Polls `cond` until it holds, failing after a generous deadline (cleanup runs on the
    /// engine's threads, after the notice that triggered it).
    pub(crate) fn eventually(what: &str, cond: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !cond() {
            assert!(Instant::now() < end, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(crate) fn pseudo_random(n: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    /// A host that sends and the real viewer, with every message in the test's hands.
    struct ByHand {
        viewer: Service,
        host: Service,
        from_viewer: mpsc::Receiver<FileMsg>,
        from_host: mpsc::Receiver<FileMsg>,
        viewer_says: mpsc::Receiver<Notice>,
        host_says: mpsc::Receiver<Notice>,
    }

    impl ByHand {
        fn new(dir: &Path) -> ByHand {
            let start = |host_role: bool| {
                let ((tx, says), (out, sent)) = (mpsc::channel(), mpsc::channel());
                let cfg = ServiceConfig { download_dir: dir.into(), limits: Limits::default(), receive: true, mark: no_mark, host_role };
                let s = Service::start(cfg, move |n| drop(tx.send(n)));
                s.connected(Arc::new(move |m: &FileMsg, _| out.send(m.clone()).map_err(|_| io::ErrorKind::BrokenPipe.into())), None);
                s.set_peer_caps(FILE_CAPS_RECEIVE | FILE_CAPS_SEND, Limits::default());
                (s, sent, says)
            };
            let ((viewer, from_viewer, viewer_says), (host, from_host, host_says)) = (start(false), start(true));
            ByHand { viewer, host, from_viewer, from_host, viewer_says, host_says }
        }

        /// The host's next message, passed on to the viewer.
        fn host_sends(&self) -> FileMsg {
            let m = self.from_host.recv_timeout(Duration::from_secs(10)).expect("a message of the host");
            self.viewer.on_message(m.clone());
            m
        }

        /// Passes on what the viewer says until the host goes on.
        fn until_host_sends(&self) -> FileMsg {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                while let Ok(m) = self.from_viewer.try_recv() {
                    self.host.on_message(m);
                }
                if let Ok(m) = self.from_host.recv_timeout(Duration::from_millis(5)) {
                    self.viewer.on_message(m.clone());
                    return m;
                }
                assert!(Instant::now() < end, "the host doesn't go on");
            }
        }
    }

    #[test]
    fn the_other_side_is_told_when_the_rest_may_not_be_sent() {
        let base = tmpdir("not-allowed");
        fs::write(base.join("a.txt"), b"first").unwrap();
        let ((tx, msgs), (ntx, says)) = (mpsc::channel(), mpsc::channel());
        let limits = Limits { max_total_bytes: 1 << 20, max_files: 10 };
        let s = Service::start(ServiceConfig { download_dir: base.join("in"), limits, receive: true, mark: no_mark, host_role: true }, move |n| drop(ntx.send(n)));
        let send: SendFn = Arc::new(move |m: &FileMsg, _| match m {
            FileMsg::Chunk { .. } => Err(io::ErrorKind::PermissionDenied.into()),
            m => tx.send(m.clone()).map_err(|_| io::ErrorKind::BrokenPipe.into()),
        });
        s.connected(send, None);
        s.set_peer_caps(FILE_CAPS_RECEIVE, limits);
        s.send_paths(vec![base.join("a.txt")]);
        let next = || msgs.recv_timeout(Duration::from_secs(10)).expect("a message");
        let FileMsg::Offer { id, .. } = next() else { panic!("an offer") };
        s.on_message(FileMsg::Answer { id, status: status::OK, detail: String::new() });
        assert_eq!(next(), FileMsg::Cancel { id, reason: status::DECLINED, detail: NOT_ALLOWED.into() });
        wait_for(&says, |n| matches!(n, Notice::Failed(_)));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn files_that_arrived_are_told_when_the_rest_is_cancelled() {
        let base = tmpdir("cancel-after-one");
        let (src, dir) = (base.join("src"), base.join("in"));
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), b"first").unwrap();
        fs::write(src.join("b.txt"), b"second").unwrap();
        let t = ByHand::new(&dir);
        t.viewer.send_paths(vec![src.join("a.txt"), src.join("b.txt")]);
        // The viewer goes on only after the host's answer, which may take a while on a busy computer.
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < end, "the first file doesn't arrive");
            while let Ok(m) = t.from_host.try_recv() {
                t.viewer.on_message(m);
            }
            let Ok(m) = t.from_viewer.recv_timeout(Duration::from_millis(20)) else { continue };
            let first = matches!(m, FileMsg::End { index: 0, .. });
            t.host.on_message(m);
            if first {
                break;
            }
        }
        assert!(t.viewer.cancel_all());
        while let Ok(m) = t.from_viewer.recv_timeout(Duration::from_millis(300)) {
            if matches!(m, FileMsg::Cancel { .. }) {
                t.host.on_message(m);
            }
        }
        let n = wait_for(&t.host_says, |n| matches!(n, Notice::Audit { .. } | Notice::Received { .. }));
        let what = Transferred { files: 1, bytes: 5, names: vec!["a.txt".into()], partial: false };
        assert_eq!(n, Notice::Audit { session: None, sent: false, what, dir: Some(dir.clone()) });
        wait_for(&t.host_says, |n| matches!(n, Notice::Failed(_)));
        assert!(fs::read(dir.join("a.txt")).unwrap() == b"first" && !dir.join("b.txt").exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_pull_that_cannot_be_offered_tells_the_viewer_why() {
        let base = tmpdir("pull-result");
        let empty = base.join("empty");
        let file = base.join("private.txt");
        fs::create_dir(&empty).unwrap();
        fs::write(&file, b"hello").unwrap();
        let t = ByHand::new(&base.join("in"));
        t.host.set_peer_caps(FILE_CAPS_RECEIVE, Limits { max_total_bytes: 4, max_files: 1 });

        let refused = |paths, locked, status, why: &str| {
            t.host.send_copied(paths, Arc::new(move || locked));
            assert_eq!(t.host_sends(), FileMsg::PullResult { status, detail: why.into() });
            assert_eq!(wait_for(&t.viewer_says, |n| matches!(n, Notice::Info(_))), Notice::Info(why.into()));
        };
        refused(vec![empty], false, status::NOTHING, "Nothing to send (only empty folders)");
        refused(vec![base.join("gone.txt")], false, status::NOTHING, "Nothing to send (no available regular files)");
        refused(vec![file.clone()], false, status::TOO_LARGE, "Files not sent: more than 4 bytes");
        refused(vec![file.clone()], true, status::DECLINED, LOCKED);
        refused(vec![base.join("private-missing.txt")], true, status::DECLINED, LOCKED);
        fs::write(&file, b"").unwrap();
        refused(vec![file.clone(), file.clone()], false, status::TOO_LARGE, "Files not sent: more than 1 file");

        // Unlocked after collection, locked by the time the OK has been sent.
        let checked = AtomicBool::new(false);
        t.host.send_copied(vec![file.clone()], Arc::new(move || checked.swap(true, Ordering::SeqCst)));
        assert!(matches!(t.host_sends(), FileMsg::PullResult { status: status::OK, .. }));
        assert_eq!(t.host_sends(), FileMsg::PullResult { status: status::DECLINED, detail: LOCKED.into() });

        // No stray offer from a failed request. An empty file is transferable.
        t.host.send_copied(vec![file], Arc::new(|| false));
        assert_eq!(t.host_sends(), FileMsg::PullResult { status: status::OK, detail: String::new() });
        assert!(matches!(t.host_sends(), FileMsg::Offer { total_bytes: 0, .. }));
        assert!(matches!(t.until_host_sends(), FileMsg::End { .. }));
        wait_for(&t.viewer_says, |n| matches!(n, Notice::Received { files: 1, .. }));
        for m in t.from_viewer.try_iter() {
            t.host.on_message(m);
        }
        wait_for(&t.host_says, |n| matches!(n, Notice::Sent { files: 1, .. }));
        for service in [&t.host, &t.viewer] {
            service.disconnected();
            service.stop();
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn locking_during_the_file_window_reply_withholds_the_offer() {
        let base = tmpdir("picked-lock");
        let file = base.join("private.txt");
        fs::write(&file, b"hello").unwrap();
        let t = ByHand::new(&base.join("in"));
        let locked = Arc::new(AtomicBool::new(false));
        let screen = locked.clone();
        let (tx, rx) = mpsc::channel();
        let pick = Pick {
            items: vec![(file, "private.txt".into())],
            enter: Box::new(|_| true),
            may: Arc::new(|_| Ok(true)),
            tell: Box::new(move |status, _, id| {
                screen.store(true, Ordering::SeqCst);
                tx.send((status, id)).unwrap();
            }),
        };
        t.host.send_picked(pick, Some(Arc::new(move || locked.load(Ordering::SeqCst))));
        let (result, id) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(result, status::OK);
        assert_ne!(id, 0);
        assert_eq!(t.host_sends(), FileMsg::Cancel { id, reason: status::DECLINED, detail: LOCKED.into() });
        wait_for(&t.host_says, |n| matches!(n, Notice::Failed(why) if why == KEPT));
        assert!(t.from_host.try_recv().is_err());
        for service in [&t.host, &t.viewer] {
            service.disconnected();
            service.stop();
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn what_a_viewer_pulls_ends_with_the_file_on_its_way_when_the_host_is_locked() {
        let base = tmpdir("pull-lock");
        let src = base.join("src");
        fs::create_dir_all(src.join("Album/nested")).unwrap();
        let big = pseudo_random(2 * FILE_CHUNK_MAX + 7, 3);
        fs::write(src.join("Album/a.bin"), &big).unwrap();
        fs::write(src.join("Album/nested/b.txt"), b"second").unwrap();
        fs::write(src.join("c.txt"), b"third").unwrap();
        // Pulled, or sent by somebody at the host.
        for pulled in [true, false] {
            let dir = base.join(format!("in-{pulled}"));
            let t = ByHand::new(&dir);
            let locked = Arc::new(AtomicBool::new(false));
            let paths = vec![src.join("Album"), src.join("c.txt")];
            let l = locked.clone();
            if pulled {
                t.host.send_copied(paths, Arc::new(move || l.load(Ordering::SeqCst)));
                assert!(matches!(t.host_sends(), FileMsg::PullResult { status: status::OK, .. }));
            } else {
                t.host.send_paths(paths);
            }
            assert!(matches!(t.host_sends(), FileMsg::Offer { files, .. } if files.len() == 3));
            assert!(matches!(t.until_host_sends(), FileMsg::Chunk { index: 0, .. }));
            assert!(matches!(t.host_sends(), FileMsg::Chunk { index: 0, .. }));
            // The window is full: the rest of the first file waits for the viewer.
            locked.store(true, Ordering::SeqCst);
            std::thread::sleep(LOCK_ASKED_EVERY);
            assert!(matches!(t.until_host_sends(), FileMsg::Chunk { index: 0, .. }), "it finishes");
            assert!(matches!(t.until_host_sends(), FileMsg::End { index: 0, .. }));
            let next = t.until_host_sends();
            let sent = |t: &ByHand| match wait_for(&t.host_says, |n| matches!(n, Notice::Audit { .. })) {
                Notice::Audit { what, .. } => what,
                _ => unreachable!(),
            };
            if !pulled {
                assert!(matches!(next, FileMsg::Chunk { index: 1, .. }), "somebody there chose to send them");
                while !matches!(t.until_host_sends(), FileMsg::End { index: 2, .. }) {}
                wait_for(&t.viewer_says, |n| matches!(n, Notice::Received { files: 3, .. }));
                assert_eq!(sent(&t).files, 3);
                continue;
            }
            let FileMsg::Cancel { reason, detail, .. } = next else { panic!("{next:?}") };
            assert_eq!((reason, detail.as_str()), (status::DECLINED, LOCKED));
            assert_eq!(wait_for(&t.host_says, |n| matches!(n, Notice::Failed(_))), Notice::Failed(KEPT.into()));
            let says = wait_for(&t.viewer_says, |n| matches!(n, Notice::Failed(_)));
            assert_eq!(says, Notice::Failed(format!("The host stopped sending files ({LOCKED})")));
            assert_eq!(fs::read(dir.join("Album (incomplete)/a.bin")).unwrap(), big, "the viewer keeps what arrived");
            assert!(!dir.join("Album (incomplete)/nested/b.txt").exists() && !dir.join("c.txt").exists());

            // Several at once: the one that waited starts nothing, not even its list.
            for _ in 0..2 {
                let l = locked.clone();
                t.host.send_copied(vec![src.join("c.txt")], Arc::new(move || l.load(Ordering::SeqCst)));
                assert!(matches!(t.host_sends(), FileMsg::PullResult { status: status::DECLINED, detail } if detail == LOCKED));
            }
            locked.store(false, Ordering::SeqCst);
            t.host.send_copied(vec![src.join("c.txt")], Arc::new(|| false));
            assert!(matches!(t.host_sends(), FileMsg::PullResult { status: status::OK, .. }));
            assert!(matches!(t.host_sends(), FileMsg::Offer { .. }));
            while !matches!(t.until_host_sends(), FileMsg::End { index: 0, .. }) {}
            wait_for(&t.viewer_says, |n| matches!(n, Notice::Received { files: 1, .. }));
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn loopback_transfer_both_directions() {
        let base = tmpdir("loop");
        let (a_dir, b_dir, src) = (base.join("viewer-dl"), base.join("host-dl"), base.join("src"));
        fs::create_dir_all(src.join("Album/nested")).unwrap();
        let big = pseudo_random(3_000_000 + 12_345, 7);
        fs::write(src.join("Album/big.bin"), &big).unwrap();
        fs::write(src.join("Album/nested/small.txt"), b"small").unwrap();
        fs::write(src.join("Album/empty.dat"), b"").unwrap();
        fs::write(src.join("single.txt"), b"one").unwrap();
        let (a, b, arx, brx) = pair(&a_dir, &b_dir);

        // viewer → host
        a.send_paths(vec![src.join("Album"), src.join("single.txt")]);
        let n = wait_for(&brx, |n| matches!(n, Notice::Received { .. }));
        let Notice::Received { files, bytes, items, .. } = n else { unreachable!() };
        assert_eq!((files, bytes), (4, big.len() as u64 + 5 + 3));
        assert_eq!(items, vec![b_dir.join("Album"), b_dir.join("single.txt")]);
        assert_eq!(fs::read(b_dir.join("Album/big.bin")).unwrap(), big);
        assert_eq!(fs::read(b_dir.join("Album/nested/small.txt")).unwrap(), b"small");
        assert_eq!(fs::read(b_dir.join("Album/empty.dat")).unwrap(), b"");
        let Notice::Audit { session, sent, what, .. } = wait_for(&arx, |n| matches!(n, Notice::Audit { .. })) else { unreachable!() };
        assert_eq!((session.as_deref(), sent), (Some("ses_a"), true));
        let names = vec!["Album".to_string(), "single.txt".to_string()];
        assert_eq!(what, Transferred { files: 4, bytes: big.len() as u64 + 5 + 3, names, partial: false }, "the transfer's own top-level names");
        let n = wait_for(&arx, |n| matches!(n, Notice::Sent { .. }));
        assert_eq!(n, Notice::Sent { files: 4, bytes: big.len() as u64 + 5 + 3 });
        #[cfg(unix)]
        for (path, want) in [("", 0o700), ("Album", 0o700), ("Album/nested", 0o700), ("Album/nested/small.txt", 0o600), ("single.txt", 0o600)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(b_dir.join(path)).unwrap().permissions().mode() & 0o777, want, "{path:?} is for this user only");
        }
        // mtime preserved
        let src_m = fs::metadata(src.join("Album/big.bin")).unwrap().modified().unwrap();
        let dst_m = fs::metadata(b_dir.join("Album/big.bin")).unwrap().modified().unwrap();
        let diff = src_m.duration_since(dst_m).unwrap_or_else(|e| e.duration());
        assert!(diff < Duration::from_millis(2), "{diff:?}");

        // Again: new names, nothing overwritten.
        a.send_paths(vec![src.join("Album"), src.join("single.txt")]);
        wait_for(&brx, |n| matches!(n, Notice::Received { .. }));
        assert_eq!(fs::read(b_dir.join("Album (2)/big.bin")).unwrap(), big);
        assert_eq!(fs::read(b_dir.join("single (2).txt")).unwrap(), b"one");

        // host → viewer
        b.send_paths(vec![src.join("Album/big.bin")]);
        wait_for(&arx, |n| matches!(n, Notice::Received { .. }));
        assert_eq!(fs::read(a_dir.join("big.bin")).unwrap(), big);
        wait_for(&brx, |n| matches!(n, Notice::Sent { .. }));
        eventually("both sides idle after the transfer", || !a.busy() && !b.busy());

        // Cancel mid-transfer from the receiving side: partial file removed, sender told.
        let huge = pseudo_random(40 << 20, 3);
        fs::write(src.join("huge.bin"), &huge).unwrap();
        b.send_paths(vec![src.join("huge.bin")]);
        wait_for(&arx, |n| matches!(n, Notice::Started { incoming: true, .. }));
        assert!(a.cancel_all());
        wait_for(&brx, |n| matches!(n, Notice::Failed(m) if m.contains("stopped by the host") || m.contains("cancelled")));
        eventually("partial file removed", || walk_names(&a_dir).iter().all(|n| !n.ends_with(".part")));
        assert!(!a_dir.join("huge.bin").exists());
        // The receiver finishes tidying up the cancelled transfer on its own thread.
        eventually("receiver idle after the cancel", || !a.busy());
        fs::remove_dir_all(&base).unwrap();
    }

    /// PRIVACY.md promises that no log names a file. This runs transfers that go well and transfers
    /// that fail in every way, with one word in every name, in a process of its own, and reads
    /// everything it logged: both ends of a session are in there. (`paste` has its own part.)
    #[test]
    fn no_log_names_a_file() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["telltale", "--ignored", "--nocapture", "--test-threads=1"])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        assert!(out.status.success(), "{log}");
        // It did log, and about each of these.
        for line in [
            "files: offering",
            "files: saved a file",
            "files: skipped 1 file",
            "files: declining",
            "files: cannot mark an item",
            "files: cannot mark a file",
            "files: removed a stale",
            "failed: ",
            "paste: the other computer listed",
            "paste: file 0 of clip 1 failed",
            "files: received 1 file",
            "files: the viewer saved 1 file",
            "files: a transfer failed",
            "files: pasted 1 file (15 bytes) copied on the viewer",
            "files: a paste of files copied on the viewer failed",
        ] {
            assert!(log.contains(line), "nothing logged {line:?}:\n{log}");
        }
        assert!(!log.to_lowercase().contains(TELLTALE), "a log names a file:\n{log}");
    }

    /// In every file and folder name of the `telltale` tests, and in no name of a test.
    pub(crate) const TELLTALE: &str = "divorce-papers";

    #[test]
    #[ignore = "no_log_names_a_file runs it"]
    fn telltale_transfers() {
        let base = tmpdir("tt");
        let name = |s: &str| format!("{TELLTALE}{s}");
        let (a_dir, b_dir, src) = (base.join(name("-viewer")), base.join(name("-host")), base.join(name("-src")));
        let album = src.join(name("-album"));
        fs::create_dir_all(&album).unwrap();
        fs::write(album.join(name(".txt")), b"text").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hosts", album.join(name("-link"))).unwrap();
        #[cfg(windows)]
        eprintln!("files: skipped 1 file (needs a link, which needs administrator rights here)");
        let (a, b, arx, brx) = pair(&a_dir, &b_dir);
        // The error has the path, as some of Windows' do.
        let mark: MarkFn = |p, _| Err(io::Error::other(format!("can't mark {}", p.display())));
        let cfg = |dir: &Path, limits, host_role| ServiceConfig { download_dir: dir.into(), limits, receive: true, mark, host_role };
        a.set_config(cfg(&a_dir, Limits::default(), false));
        b.set_config(cfg(&b_dir, Limits::default(), true));
        // A part file left by a crash.
        let staging = b_dir.join(STAGING_DIR);
        fs::create_dir_all(&staging).unwrap();
        File::create(staging.join(".glide-00000001-0.part")).unwrap().set_modified(SystemTime::now() - Duration::from_secs(30 * 86_400)).unwrap();

        a.send_paths(vec![album.clone()]);
        wait_for(&arx, |n| matches!(n, Notice::Sent { .. }));
        b.send_paths(vec![album.join(name(".txt"))]);
        wait_for(&brx, |n| matches!(n, Notice::Sent { .. }));
        // Not there, declined, and stopped half way.
        a.send_paths(vec![src.join(name("-gone"))]);
        wait_for(&arx, |n| matches!(n, Notice::Failed(_)));
        b.set_config(cfg(&b_dir, Limits { max_total_bytes: 1, max_files: 1 }, true));
        a.send_paths(vec![album.clone()]);
        wait_for(&arx, |n| matches!(n, Notice::Failed(_)));
        b.set_config(cfg(&b_dir, Limits::default(), true));
        let huge = src.join(name(".bin"));
        fs::write(&huge, vec![7u8; 40 << 20]).unwrap();
        b.send_paths(vec![huge]);
        wait_for(&arx, |n| matches!(n, Notice::Started { incoming: true, .. }));
        a.cancel_all();
        wait_for(&brx, |n| matches!(n, Notice::Failed(_)));
        // Damaged on the way.
        let file = name(".doc");
        a.on_message(FileMsg::Offer { id: FILE_HOST_ID_BIT | 77, total_bytes: 1, files: vec![entry(&file, 1)] });
        a.on_message(FileMsg::Chunk { id: FILE_HOST_ID_BIT | 77, index: 0, offset: 0, data: vec![1] });
        a.on_message(FileMsg::End { id: FILE_HOST_ID_BIT | 77, index: 0, sha256: [0; 32] });
        wait_for(&arx, |n| matches!(n, Notice::Failed(m) if m.contains(&file)));
        let offer = FileMsg::Offer { id: 1, total_bytes: 1, files: vec![entry(&file, 1)] };
        eprintln!("{offer:?} {:?}", FileMsg::Cancel { id: 1, reason: status::IO, detail: file });
        eventually("both sides idle", || !a.busy() && !b.busy());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn disconnect_mid_transfer_cleans_up() {
        let base = tmpdir("disc");
        let (a_dir, b_dir) = (base.join("a"), base.join("b"));
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("f.bin"), pseudo_random(30 << 20, 9)).unwrap();
        let (a, b, arx, _brx) = pair(&a_dir, &b_dir);
        b.send_paths(vec![base.join("f.bin")]);
        wait_for(&arx, |n| matches!(n, Notice::Started { incoming: true, .. }));
        a.disconnected();
        b.disconnected();
        wait_for(&arx, |n| matches!(n, Notice::Failed(_)));
        eventually("receiver folder emptied", || walk_names(&a_dir).is_empty());
        // A host has a service per session: nothing may stay behind.
        for s in [a, b] {
            s.stop();
            eventually("both threads end", || Arc::strong_count(&s.sh) == 1);
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn hostile_mtimes_are_ignored() {
        for ms in [i64::MAX, i64::MIN, -1, 0, MAX_MTIME_MS + 1, u64::MAX as i64] {
            assert_eq!(mtime_from_ms(ms), None, "{ms}");
        }
        assert!(mtime_from_ms(1_700_000_000_123).is_some());
        assert!(mtime_from_ms(MAX_MTIME_MS).is_some());
        // End to end: a file with a hostile mtime is still saved (mtime just not applied).
        let root = tmpdir("mtime");
        let files = vec![FileEntry { path: "t.txt".into(), size: 1, mtime_ms: i64::MAX }, FileEntry { path: "u.txt".into(), size: 0, mtime_ms: -5 }];
        let rel = validate_offer(1, 1, &files, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(1, &root, files, rel, no_mark).unwrap();
        inc.chunk(0, 0, b"x").unwrap();
        inc.end(0, &sha(b"x")).unwrap();
        inc.end(1, &sha(b"")).unwrap();
        assert!(inc.all_done() && root.join("t.txt").is_file() && root.join("u.txt").is_file());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(999), "999 bytes");
        assert_eq!(human_bytes(1500), "1.5 KB");
        assert_eq!(human_bytes(27_100_000), "27 MB");
        assert_eq!(count_files(1), "1 file");
    }

    /// A peer that takes files and never says it is done, stops, or drops the connection: what it
    /// was sent is reported all the same, once, for the session it was sent in.
    #[test]
    fn what_was_sent_is_reported_however_it_ends() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum End {
            Disconnect,
            PeerCancels,
            UserCancels,
            EarlyDone,
        }
        let base = tmpdir("sent-audit");
        fs::create_dir_all(base.join("Set")).unwrap();
        fs::write(base.join("Set/a.bin"), pseudo_random(1000, 1)).unwrap();
        fs::write(base.join("Set/b.bin"), pseudo_random(2000, 2)).unwrap();
        fs::write(base.join("big.bin"), pseudo_random(20 << 20, 3)).unwrap();
        for (end, all) in [(End::Disconnect, true), (End::PeerCancels, true), (End::Disconnect, false), (End::PeerCancels, false), (End::UserCancels, false), (End::EarlyDone, false)] {
            let (tx, rx) = mpsc::channel();
            let (tx, sent) = (Mutex::new(tx), Arc::new(AtomicU64::new(0)));
            let cfg = ServiceConfig { download_dir: base.join("dl"), limits: Limits::default(), receive: true, mark: no_mark, host_role: false };
            let a = Service::start(cfg, move |n| {
                let _ = tx.lock().unwrap().send(n);
            });
            let (peer, count) = (a.clone(), sent.clone());
            // Acknowledges nothing: `big.bin` stops after one window.
            let send: SendFn = Arc::new(move |m: &FileMsg, _| {
                match m {
                    FileMsg::Offer { id, .. } => peer.on_message(FileMsg::Answer { id: *id, status: status::OK, detail: String::new() }),
                    FileMsg::Chunk { data, .. } => _ = count.fetch_add(data.len() as u64, Ordering::SeqCst),
                    _ => {}
                }
                Ok(())
            });
            a.connected(send, Some("ses_1".into()));
            a.on_message(FileMsg::Caps { flags: FILE_CAPS_RECEIVE, max_total_bytes: 8 << 30, max_files: 100 });
            let mut paths = vec![base.join("Set")];
            if !all {
                paths.push(base.join("big.bin"));
            }
            a.send_paths(paths);
            let full = 3000 + if all { 0 } else { FILE_SEND_WINDOW - FILE_CHUNK_MAX as u64 };
            eventually("what the window allows is sent", || sent.load(Ordering::SeqCst) >= full);
            assert_eq!(a.progress()[0].done, 0, "unacknowledged chunks don't advance viewer progress");
            let whole = Transferred { files: 2, bytes: 3000, names: vec!["Set".into()], partial: false };
            let audit = |what| Notice::Audit { session: Some("ses_1".into()), sent: true, what, dir: None };
            if all {
                // Reported as soon as it is out, not when the peer gets round to confirming it.
                assert_eq!(wait_for(&rx, |n| matches!(n, Notice::Audit { .. })), audit(whole.clone()));
            }
            match end {
                End::Disconnect => {
                    a.disconnected();
                    // The next connection is another session.
                    a.connected(Arc::new(|_: &FileMsg, _| Ok(())), Some("ses_2".into()));
                }
                End::PeerCancels => a.on_message(FileMsg::Cancel { id: 1, reason: status::CANCELLED, detail: String::new() }),
                End::UserCancels => assert!(a.cancel_all()),
                End::EarlyDone => {
                    a.on_message(FileMsg::Done { id: 1, files: 3 });
                    a.disconnected();
                }
            }
            a.settle(Duration::from_secs(20));
            let left: Vec<Notice> = rx.try_iter().filter(|n| matches!(n, Notice::Audit { .. } | Notice::Sent { .. })).collect();
            if all {
                assert_eq!(left, [], "{end:?}: once");
            } else {
                let cut = Transferred { files: 1, bytes: sent.load(Ordering::SeqCst) - 3000, names: vec!["big.bin".into()], partial: true };
                assert!(cut.bytes > 0 && cut.bytes < 20 << 20);
                assert_eq!(left, [audit(whole), audit(cut)], "{end:?}");
            }
        }
        fs::remove_dir_all(&base).unwrap();
    }

    /// Files that arrived before a transfer was cut off stay on disk, so they are reported.
    #[test]
    fn what_arrived_is_reported_however_it_ends() {
        for by_peer in [true, false] {
            let base = tmpdir("recv-audit");
            let (tx, rx) = mpsc::channel();
            let tx = Mutex::new(tx);
            let cfg = ServiceConfig { download_dir: base.clone(), limits: Limits::default(), receive: true, mark: no_mark, host_role: false };
            let a = Service::start(cfg, move |n| {
                let _ = tx.lock().unwrap().send(n);
            });
            a.connected(Arc::new(|_: &FileMsg, _| Ok(())), Some("ses_1".into()));
            let id = 0x8000_0001;
            a.on_message(FileMsg::Offer { id, total_bytes: 9, files: vec![entry("one.txt", 2), entry("Dir/two.txt", 3), entry("Dir/three.txt", 4)] });
            for (index, data) in [(0u32, &b"ab"[..]), (1, b"cde")] {
                a.on_message(FileMsg::Chunk { id, index, offset: 0, data: data.to_vec() });
                a.on_message(FileMsg::End { id, index, sha256: sha(data) });
            }
            a.on_message(FileMsg::Chunk { id, index: 2, offset: 0, data: b"fg".to_vec() });
            if by_peer {
                a.on_message(FileMsg::Cancel { id, reason: status::CANCELLED, detail: String::new() });
            } else {
                eventually("the chunks are written", || a.progress().first().is_some_and(|p| p.done == 7));
                a.disconnected();
            }
            let what = Transferred { files: 2, bytes: 5, names: vec!["one.txt".into(), "Dir".into()], partial: false };
            assert_eq!(wait_for(&rx, |n| matches!(n, Notice::Audit { .. })), Notice::Audit { session: Some("ses_1".into()), sent: false, what, dir: Some(base.clone()) });
            a.settle(Duration::from_secs(20));
            assert!(!a.busy() && !rx.try_iter().any(|n| matches!(n, Notice::Audit { .. } | Notice::Received { .. })));
            fs::remove_dir_all(&base).unwrap();
        }
    }

    /// The files copied on the other computer were asked for, and it is locked while it sends the
    /// first one (docs/PROTOCOL.md §6.7).
    #[test]
    fn a_computer_that_is_locked_in_between_keeps_the_rest() {
        let base = tmpdir("recv-locked");
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let cfg = ServiceConfig { download_dir: base.clone(), limits: Limits::default(), receive: true, mark: no_mark, host_role: false };
        let a = Service::start(cfg, move |n| {
            let _ = tx.lock().unwrap().send(n);
        });
        a.connected(Arc::new(|_: &FileMsg, _| Ok(())), None);
        a.on_message(FileMsg::PullResult { status: status::OK, detail: String::new() });
        let id = 0x8000_0001;
        a.on_message(FileMsg::Offer { id, total_bytes: 9, files: vec![entry("first.txt", 5), entry("second.txt", 4)] });
        a.on_message(FileMsg::Chunk { id, index: 0, offset: 0, data: b"first".to_vec() });
        a.on_message(FileMsg::End { id, index: 0, sha256: sha(b"first") });
        let locked = "The other computer is locked".to_string();
        a.on_message(FileMsg::Cancel { id, reason: status::DECLINED, detail: locked.clone() });
        let Notice::Failed(why) = wait_for(&rx, |n| matches!(n, Notice::Failed(_))) else { unreachable!() };
        assert!(why.ends_with("stopped sending files (The other computer is locked)"), "{why}");
        a.settle(Duration::from_secs(20));
        assert!(!a.busy());
        // The first file, whole, and nothing else: no part of the second, no folder for unfinished files.
        let there: Vec<_> = fs::read_dir(&base).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(there, ["first.txt"]);
        assert_eq!(fs::read(base.join("first.txt")).unwrap(), b"first");

        // Locked before anything was offered: refused after all.
        a.on_message(FileMsg::PullResult { status: status::OK, detail: String::new() });
        a.on_message(FileMsg::PullResult { status: status::DECLINED, detail: locked.clone() });
        assert_eq!(wait_for(&rx, |n| matches!(n, Notice::Info(_))), Notice::Info(locked));
        fs::remove_dir_all(&base).unwrap();
    }


    #[test]
    fn a_file_list_is_hashed_once() {
        let d = tmpdir("hashed-once");
        let list = vec![entry("a/b.txt", 1), entry("c.txt", 2)];
        let offer = FileMsg::Offer { id: 7, total_bytes: 3, files: list.clone() }.fingerprint();
        let rel = validate_offer(7, 3, &list, &Limits::default(), false).unwrap();
        let mut inc = Incoming::new(7, &d, list, rel, no_mark).unwrap();
        assert!(inc.fingerprint.get().is_none(), "not before it is needed");
        inc.pause();
        assert_eq!(inc.fingerprint.get(), Some(&offer), "a transfer that is kept has it");
        assert!(std::ptr::eq(inc.fingerprint(), inc.fingerprint()));
        fs::write(d.join("c.txt"), b"cc").unwrap();
        let mut og = Outgoing::new(8, collect(&[d.join("c.txt")], &Limits::default()).unwrap());
        og.pause();
        assert_eq!(og.fingerprint.get(), Some(&og.offer().fingerprint()));
        drop(inc);
        fs::remove_dir_all(&d).unwrap();
    }

    /// A host whose first message to the viewer after `hold` waits for `go_on`, and its writer thread with it.
    struct Held {
        s: Service,
        dir: PathBuf,
        hold: Arc<(Mutex<bool>, Condvar)>,
        msgs: mpsc::Receiver<FileMsg>,
        tx: mpsc::Sender<FileMsg>,
    }

    impl Held {
        fn new(name: &str) -> Held {
            let dir = tmpdir(name);
            let cfg = ServiceConfig { download_dir: dir.clone(), limits: Limits::default(), receive: true, mark: no_mark, host_role: true };
            let (tx, msgs) = mpsc::channel();
            let h = Held { s: Service::start(cfg, |_| {}), dir, hold: Arc::default(), msgs, tx };
            h.connect();
            h
        }
        fn connect(&self) {
            let (tx, hold) = (self.tx.clone(), self.hold.clone());
            let send = move |m: &FileMsg, _| {
                // Before it is sent: whoever gets it may call `hold` at once, and that is for the next one.
                let held = *hold.0.lock().unwrap();
                let _ = tx.send(m.clone());
                if held {
                    drop(hold.1.wait_while(hold.0.lock().unwrap(), |h| *h).unwrap());
                }
                Ok(())
            };
            self.s.connected_to(Arc::new(send), None, Some(Who { key: [9; 32], user: None }));
            self.s.set_peer_caps(FILE_CAPS_RECEIVE | FILE_CAPS_SEND | FILE_CAPS_RESUME, Limits::default());
        }
        fn hold(&self) {
            *self.hold.0.lock().unwrap() = true;
        }
        fn go_on(&self) {
            *self.hold.0.lock().unwrap() = false;
            self.hold.1.notify_all();
        }
        fn next(&self) -> FileMsg {
            self.msgs.recv_timeout(Duration::from_secs(20)).expect("a message of the host")
        }
        fn offer(&self, id: u32, files: Vec<FileEntry>) -> FileMsg {
            let m = FileMsg::Offer { id, total_bytes: files.iter().map(|f| f.size).sum(), files };
            self.s.on_message(m.clone());
            assert_eq!(self.next(), FileMsg::Answer { id, status: status::OK, detail: String::new() });
            m
        }
        /// One file of `data`.
        fn file(&self, id: u32, index: u32, data: &[u8]) {
            self.s.on_message(FileMsg::Chunk { id, index, offset: 0, data: data.into() });
            self.s.on_message(FileMsg::End { id, index, sha256: Sha256::digest(data).into() });
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            self.go_on();
            self.s.disconnected();
            self.s.stop();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn one_question_about_a_kept_transfer_waits() {
        let h = Held::new("one-question");
        let offer = h.offer(1, (0..50).map(|i| entry(&format!("f{i}"), 1)).collect()).fingerprint();
        h.s.lost();
        h.connect();
        h.hold();
        let ask = |offer| h.s.on_message(FileMsg::Resume { id: 1, offer, index: 0, offset: 0 });
        ask([1; 32]);
        let nothing = FileMsg::ResumeAt { id: 1, status: status::NOTHING, detail: String::new(), index: 0, offset: 0 };
        assert_eq!(h.next(), nothing);
        // While that answer is on its way.
        (0..100).for_each(|_| ask([2; 32]));
        h.go_on();
        assert_eq!(h.next(), nothing);
        eventually("the queue is empty", || h.s.sh.queued.load(Ordering::Relaxed) == 0);
        assert!(h.msgs.try_recv().is_err(), "one of them waited");
        ask(offer);
        assert_eq!(h.next(), FileMsg::ResumeAt { id: 1, status: status::OK, detail: String::new(), index: 0, offset: 0 });
    }

    #[test]
    fn what_waits_for_the_writer_has_a_limit() {
        let h = Held::new("queue-limit");
        h.offer(1, vec![entry("a", 1), entry("b", 1)]);
        h.hold();
        h.file(1, 0, b"a");
        assert_eq!(h.next(), FileMsg::Ack { id: 1, bytes: 1 });
        let queued = || h.s.sh.queued.load(Ordering::Relaxed);
        for _ in 0..50_000 {
            h.s.on_message(FileMsg::End { id: 1, index: 0, sha256: [0; 32] });
        }
        assert!(queued() <= receive_queue_max(2) && queued() > RECEIVE_QUEUE_MAX - 1024, "{}", queued());
        h.go_on();
        while !matches!(h.next(), FileMsg::Cancel { id: 1, reason: status::PROTOCOL, .. }) {}
        // That transfer ended. The next one is like any other.
        h.offer(2, vec![entry("c", 1)]);
        h.file(2, 0, b"c");
        while h.next() != (FileMsg::Done { id: 2, files: 1 }) {}
        eventually("the queue is empty", || queued() == 0);
    }

    /// The sender waits only for data to be acknowledged, and so few bytes are all sent at once.
    #[test]
    fn many_small_files_are_not_too_many_messages() {
        for files in [0, 10_000, 1_000_000] {
            assert!(FILE_WINDOW + u64::from(files) * 2 * JOB_BYTES <= receive_queue_max(files));
        }
        let h = Held::new("small-files");
        const N: u32 = 1000;
        h.offer(1, (0..N).map(|i| entry(&format!("f{i}"), u64::from(i % 2))).collect());
        h.hold();
        for i in 0..N {
            if i % 2 == 0 {
                h.s.on_message(FileMsg::End { id: 1, index: i, sha256: Sha256::digest([]).into() });
            } else {
                h.file(1, i, b"x");
            }
        }
        h.go_on();
        while h.next() != (FileMsg::Done { id: 1, files: N }) {}
    }
}

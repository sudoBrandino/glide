//! The per-user named pipe between Glide.exe's processes (`crate::ipc` has the messages and why).
//!
//! - Name `\\.\pipe\glide-<SID>`; the app is the server, the agent, the sessions and a second
//!   launch are clients.
//! - The pipe's DACL grants the current user only (`D:P(A;;GA;;;<SID>)`), it rejects remote
//!   clients (`PIPE_REJECT_REMOTE_CLIENTS`), and the first instance is created with
//!   `FILE_FLAG_FIRST_PIPE_INSTANCE`, so nobody else can own the name while the app runs.
//! - Both ends check that the other process runs as the same user (its token's SID), so a pipe
//!   squatted by another user before the app started is never talked to.
//! - A client also checks the server's integrity level: at least its own. A low-integrity process
//!   of the same user (a sandboxed browser or document viewer) could create the pipe while the app
//!   isn't running (the pipe namespace lets it, and a mandatory label on our pipe can't stop a
//!   name being taken first), and the agent, which reconnects every second, would then take
//!   pairing prompts from it. The other way round needs nothing extra: the pipe has no explicit
//!   label, so Windows gives it the default medium no-write-up label, and a low-integrity client
//!   can't open it for writing.
//! - Overlapped I/O: one thread reads while others write on the same handle (synchronous pipe
//!   handles serialize their I/O). A write that a peer doesn't drain within
//!   [`WRITE_TIMEOUT_MS`] drops that peer.

use crate::ipc::{self, LineReader, Msg};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_INFORMATION_CLASS,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken, WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// A write the peer doesn't take within this long drops the peer.
pub const WRITE_TIMEOUT_MS: u32 = 5_000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// One `GetTokenInformation` class, in a buffer aligned for the structure it holds.
unsafe fn token_info(token: HANDLE, class: TOKEN_INFORMATION_CLASS, what: &str) -> Result<Vec<u64>, String> {
    let mut len = 0u32;
    let _ = GetTokenInformation(token, class, None, 0, &mut len);
    if len == 0 {
        return Err(format!("can't read the token's {what}"));
    }
    // u64 elements: the structures need pointer alignment.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    GetTokenInformation(token, class, Some(buf.as_mut_ptr().cast()), len, &mut len).map_err(|e| format!("token {what}: {e}"))?;
    Ok(buf)
}

/// The integrity level of a token: its mandatory label's RID (`0x1000` low, `0x2000` medium,
/// `0x3000` high).
unsafe fn token_integrity(token: HANDLE) -> Result<u32, String> {
    let buf = token_info(token, TokenIntegrityLevel, "integrity level")?;
    let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
    let sid = label.Label.Sid;
    let count = GetSidSubAuthorityCount(sid);
    if count.is_null() || *count == 0 {
        return Err("the token's integrity label is empty".into());
    }
    let rid = GetSidSubAuthority(sid, u32::from(*count) - 1);
    if rid.is_null() {
        return Err("the token's integrity label is unreadable".into());
    }
    Ok(*rid)
}

/// The image Windows reports for the pipe peer. Never trust a path supplied by a launch.
pub(crate) fn process_exe_path(pid: u32) -> Result<std::path::PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|e| e.to_string())?;
        let result = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        result.map_err(|e| e.to_string())?;
    }
    Ok(std::ffi::OsString::from_wide(&buf[..len as usize]).into())
}

/// Runs `f` on the token of process `pid`.
fn with_process_token<T>(pid: u32, f: impl FnOnce(HANDLE) -> Result<T, String>) -> Result<T, String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|e| format!("process {pid}: {e}"))?;
        let mut tok = HANDLE::default();
        let r = OpenProcessToken(p, TOKEN_QUERY, &mut tok).map_err(|e| format!("process {pid} token: {e}")).and_then(|_| {
            let r = f(tok);
            let _ = CloseHandle(tok);
            r
        });
        let _ = CloseHandle(p);
        r
    }
}

/// The integrity level ([`token_integrity`]) this process runs at.
pub(crate) fn current_integrity() -> Result<u32, String> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).map_err(|e| format!("process token: {e}"))?;
        let r = token_integrity(tok);
        let _ = CloseHandle(tok);
        r
    }
}

/// The SID string of the user a token belongs to.
unsafe fn token_sid(token: HANDLE) -> Result<String, String> {
    let buf = token_info(token, TokenUser, "user")?;
    let user = &*(buf.as_ptr() as *const TOKEN_USER);
    sid_string(user.User.Sid)
}

unsafe fn sid_string(sid: windows::Win32::Security::PSID) -> Result<String, String> {
    let mut s = PWSTR::null();
    ConvertSidToStringSidW(sid, &mut s).map_err(|e| format!("SID: {e}"))?;
    let out = s.to_string().map_err(|e| e.to_string());
    let _ = LocalFree(Some(HLOCAL(s.0.cast())));
    out
}

/// The default owner Windows assigns to files this process creates.
pub(crate) fn current_default_owner_sid() -> Result<String, String> {
    use windows::Win32::Security::{TokenOwner, TOKEN_OWNER};
    with_process_token(std::process::id(), |token| unsafe {
        let buf = token_info(token, TokenOwner, "default owner")?;
        // The SID points into the aligned token buffer. Copy it before dropping buf.
        let owner = &*buf.as_ptr().cast::<TOKEN_OWNER>();
        sid_string(owner.Owner)
    })
}

/// The SID string of the user this process runs as.
pub fn current_user_sid() -> Result<String, String> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).map_err(|e| format!("process token: {e}"))?;
        let r = token_sid(tok);
        let _ = CloseHandle(tok);
        r
    }
}

/// The SID string of the user process `pid` runs as.
pub fn process_user_sid(pid: u32) -> Result<String, String> {
    with_process_token(pid, |t| unsafe { token_sid(t) })
}

/// The user (SID string) and integrity level of process `pid`.
fn process_identity(pid: u32) -> Result<(String, u32), String> {
    with_process_token(pid, |t| unsafe { Ok((token_sid(t)?, token_integrity(t)?)) })
}

/// The integrity level of process `pid`.
pub(crate) fn process_integrity(pid: u32) -> Result<u32, String> {
    with_process_token(pid, |t| unsafe { token_integrity(t) })
}

/// This user's pipe name.
pub fn pipe_name() -> Result<String, String> {
    let sid = current_user_sid()?;
    ipc::pipe_name(&sid).ok_or_else(|| format!("unexpected SID {sid}"))
}

/// A manual-reset event for one overlapped operation.
struct Event(HANDLE);

impl Event {
    fn new() -> Result<Event, String> {
        unsafe { CreateEventW(None, true, false, PCWSTR::null()).map(Event).map_err(|e| format!("event: {e}")) }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Waits for an overlapped operation that `start` began. Cancels it on timeout.
unsafe fn finish(h: HANDLE, ov: &mut OVERLAPPED, started: windows::core::Result<()>, timeout_ms: u32) -> Result<u32, String> {
    if let Err(e) = started {
        if e.code() != ERROR_IO_PENDING.to_hresult() {
            return Err(e.message());
        }
    }
    let mut n = 0u32;
    if WaitForSingleObject(ov.hEvent, timeout_ms) != WAIT_OBJECT_0 {
        let _ = CancelIoEx(h, Some(ov));
        let _ = GetOverlappedResult(h, ov, &mut n, true);
        return Err("timed out".into());
    }
    GetOverlappedResult(h, ov, &mut n, false).map_err(|e| e.message())?;
    Ok(n)
}

/// One connected end of the pipe.
pub struct Conn {
    h: HANDLE,
    /// The other process.
    pub peer_pid: u32,
    write: Mutex<()>,
    closed: AtomicBool,
}

// The handle is used with overlapped I/O only (each operation has its own OVERLAPPED and event),
// which may run on several threads at once; writes are serialized by `write`.
unsafe impl Send for Conn {}
unsafe impl Sync for Conn {}

impl Conn {
    /// Sends one message. An error means the peer is gone (or stuck): drop it.
    pub fn send(&self, m: &Msg) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("closed".into());
        }
        let line = m.encode();
        let _g = self.write.lock().unwrap();
        let mut rest = line.as_bytes();
        while !rest.is_empty() {
            let ev = Event::new()?;
            let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
            let n = unsafe {
                let started = WriteFile(self.h, Some(rest), None, Some(&mut ov));
                finish(self.h, &mut ov, started, WRITE_TIMEOUT_MS)
            };
            match n {
                Ok(0) | Err(_) => {
                    self.close();
                    return Err(n.err().unwrap_or_else(|| "nothing written".into()));
                }
                Ok(n) => rest = &rest[(n as usize).min(rest.len())..],
            }
        }
        Ok(())
    }

    /// Reads one message, failing after `timeout_ms` or when the peer closes.
    pub fn read_one(&self, timeout_ms: u32) -> Result<Msg, String> {
        ipc::parse(&self.read_line(timeout_ms)?).inspect_err(|_| self.close())
    }

    /// The same, but the line as it is: from another version of Glide.
    pub fn read_line(&self, timeout_ms: u32) -> Result<String, String> {
        let mut lines = LineReader::default();
        let mut buf = vec![0u8; 4096];
        let ev = Event::new()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(u64::from(timeout_ms));
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return Err("closed".into());
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                self.close();
                return Err("timed out".into());
            }
            unsafe {
                let _ = windows::Win32::System::Threading::ResetEvent(ev.0);
            }
            let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
            let wait = left.as_millis().min(u128::from(u32::MAX - 1)) as u32;
            let n = unsafe {
                let started = ReadFile(self.h, Some(&mut buf), None, Some(&mut ov));
                finish(self.h, &mut ov, started, wait.max(1))
            };
            let n = match n {
                Ok(0) => continue,
                Ok(n) => n as usize,
                Err(e) => {
                    self.close();
                    return Err(e);
                }
            };
            match lines.push(&buf[..n]) {
                Ok(mut v) if !v.is_empty() => return Ok(v.remove(0)),
                Ok(_) => continue,
                Err(e) => {
                    self.close();
                    return Err(e);
                }
            }
        }
    }

    /// Reads messages until the peer goes away (Ok) or sends something invalid (Err; the
    /// connection is closed then). `on` gets each one.
    pub fn read_loop(&self, mut on: impl FnMut(Msg)) -> Result<(), String> {
        let mut lines = LineReader::default();
        let mut buf = vec![0u8; 8192];
        let ev = Event::new()?;
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return Ok(());
            }
            unsafe {
                let _ = windows::Win32::System::Threading::ResetEvent(ev.0);
            }
            let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
            let n = unsafe {
                let started = ReadFile(self.h, Some(&mut buf), None, Some(&mut ov));
                finish(self.h, &mut ov, started, INFINITE)
            };
            let n = match n {
                Ok(0) => continue,
                Ok(n) => n as usize,
                // Broken pipe, closed by us, cancelled: the peer is gone.
                Err(_) => {
                    self.close();
                    return Ok(());
                }
            };
            let parsed = lines.push(&buf[..n]).and_then(|ls| ls.iter().map(|l| ipc::parse(l)).collect::<Result<Vec<_>, _>>());
            match parsed {
                Ok(msgs) => msgs.into_iter().for_each(&mut on),
                Err(e) => {
                    self.close();
                    return Err(e);
                }
            }
        }
    }

    /// Ends the connection: a blocked `read_loop` returns.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            unsafe {
                let _ = CancelIoEx(self.h, None);
            }
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.h);
        }
    }
}

/// Connects to the app's pipe (waiting up to `wait_ms` while all instances are busy). Fails when
/// no app runs, or when the pipe's server isn't this user's, or runs at a lower integrity level
/// than this process (see the module notes).
pub fn connect(wait_ms: u32) -> Result<Arc<Conn>, String> {
    let name = pipe_name()?;
    let w = wide(&name);
    let me = current_user_sid()?;
    let my_level = current_integrity()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(u64::from(wait_ms));
    loop {
        let flags = FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0);
        let r = unsafe { CreateFileW(PCWSTR(w.as_ptr()), (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, flags, None) };
        match r {
            Ok(h) => {
                let mut pid = 0u32;
                let owner = unsafe { GetNamedPipeServerProcessId(h, &mut pid) }.map_err(|e| e.message()).and_then(|_| process_identity(pid));
                let refused = match &owner {
                    Ok((sid, _)) if *sid != me => Some(format!("process {pid} runs as another user")),
                    Ok((_, level)) if !ipc::server_trusted(*level, my_level) => {
                        Some(format!("process {pid} runs at a lower integrity level ({level:#x} < {my_level:#x})"))
                    }
                    Ok(_) => None,
                    Err(e) => Some(e.clone()),
                };
                if let Some(why) = refused {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    return Err(format!("{name} is not served by this user's Glide: {why}"));
                }
                return Ok(Arc::new(Conn { h, peer_pid: pid, write: Mutex::new(()), closed: AtomicBool::new(false) }));
            }
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() && std::time::Instant::now() < deadline => unsafe {
                let _ = WaitNamedPipeW(PCWSTR(w.as_ptr()), 500);
            },
            Err(e) => return Err(format!("{name}: {}", e.message())),
        }
    }
}

/// The security attributes for the pipe: this user only, nobody else (not even Administrators or
/// SYSTEM; they don't need it).
struct OwnerOnly {
    sd: PSECURITY_DESCRIPTOR,
    sa: SECURITY_ATTRIBUTES,
}

// The descriptor is owned (freed on drop) and only read by CreateNamedPipeW on the accept thread.
unsafe impl Send for OwnerOnly {}

impl OwnerOnly {
    fn new(sid: &str) -> Result<OwnerOnly, String> {
        let sddl = wide(&format!("D:P(A;;GA;;;{sid})"));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None) }.map_err(|e| format!("pipe security: {e}"))?;
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
        Ok(OwnerOnly { sd, sa })
    }
}

impl Drop for OwnerOnly {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.sd.0)));
        }
    }
}

fn new_instance(name: &[u16], sec: &OwnerOnly, first: bool) -> Result<HANDLE, String> {
    let mut open = PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0;
    if first {
        open |= FILE_FLAG_FIRST_PIPE_INSTANCE.0;
    }
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let h = unsafe { CreateNamedPipeW(PCWSTR(name.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(open), mode, PIPE_UNLIMITED_INSTANCES, 16 * 1024, 16 * 1024, 0, Some(&sec.sa)) };
    if h.is_invalid() {
        return Err(format!("can't create the pipe: {}", windows::core::Error::from_thread().message()));
    }
    Ok(h)
}

/// Serves the pipe: `on_client` runs on a thread of its own for each same-user client (at most
/// `ipc::MAX_CLIENTS` at once). Fails at once when the pipe can't be created (another app owns
/// it); otherwise returns after starting the accept thread.
pub fn serve(on_client: impl Fn(Arc<Conn>) + Send + Sync + 'static) -> Result<(), String> {
    let sid = current_user_sid()?;
    let name = wide(&ipc::pipe_name(&sid).ok_or("unexpected SID")?);
    let sec = OwnerOnly::new(&sid)?;
    let first = new_instance(&name, &sec, true)?;
    let on_client = Arc::new(on_client);
    let clients = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first_raw = first.0 as isize;
    std::thread::Builder::new()
        .name("glide-pipe".into())
        .spawn(move || {
            let mut next = Some(HANDLE(first_raw as *mut _));
            loop {
                let h = match next.take() {
                    Some(h) => h,
                    None => match new_instance(&name, &sec, false) {
                        Ok(h) => h,
                        Err(e) => {
                            crate::viewer_log!("pipe: {e}");
                            std::thread::sleep(std::time::Duration::from_secs(1));
                            continue;
                        }
                    },
                };
                let Ok(ev) = Event::new() else {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    continue;
                };
                let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
                let connected = unsafe {
                    let started = ConnectNamedPipe(h, Some(&mut ov));
                    match started {
                        Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(0),
                        started => finish(h, &mut ov, started, INFINITE),
                    }
                };
                if connected.is_err() {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    continue;
                }
                let mut pid = 0u32;
                let same_user = unsafe { GetNamedPipeClientProcessId(h, &mut pid) }.is_ok() && process_user_sid(pid).as_deref() == Ok(sid.as_str());
                if !same_user || clients.load(Ordering::SeqCst) >= ipc::MAX_CLIENTS {
                    unsafe {
                        let _ = DisconnectNamedPipe(h);
                        let _ = CloseHandle(h);
                    }
                    continue;
                }
                let conn = Arc::new(Conn { h, peer_pid: pid, write: Mutex::new(()), closed: AtomicBool::new(false) });
                let (on_client, count) = (on_client.clone(), clients.clone());
                clients.fetch_add(1, Ordering::SeqCst);
                let spawned = std::thread::Builder::new().name("glide-pipe-client".into()).spawn(move || {
                    on_client(conn);
                    count.fetch_sub(1, Ordering::SeqCst);
                });
                if spawned.is_err() {
                    // The closure (and the connection with it) was dropped unrun.
                    clients.fetch_sub(1, Ordering::SeqCst);
                    crate::viewer_log!("pipe: can't start a client thread");
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

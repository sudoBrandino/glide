//! Handles, access lists and named pipes.

use super::{is, wide, Result};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{Error, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT, SE_OBJECT_TYPE,
};
use windows::Win32::Security::{
    AclSizeInformation, GetAclInformation, ACL_SIZE_INFORMATION, GetAce, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, RevertToSelf, TokenSessionId, TokenUser, ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WRITE_DAC,
};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentThread, OpenThreadToken, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// How long a client waits while the server makes room for it.
const BUSY: Duration = Duration::from_secs(2);

/// Of a pipe, for each direction.
const BUFFER: u32 = 65536;

/// Closed when dropped.
pub struct Handle(pub HANDLE);

// SAFETY: a handle is a number that any thread may use.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this is the only owner.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// An access list with its owner, from Windows' text form.
pub struct Access(PSECURITY_DESCRIPTOR);

// SAFETY: never changed after it was made.
unsafe impl Send for Access {}

impl Access {
    pub fn new(sddl: &str) -> Result<Access> {
        let (text, mut sd) = (wide(sddl), PSECURITY_DESCRIPTOR::default());
        // SAFETY: the text ends with 0; Windows allocates the result, which `drop` frees.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(text.as_ptr()), SDDL_REVISION_1, &mut sd, None) }.map_err(|e| format!("access list: {e}"))?;
        Ok(Access(sd))
    }

    /// Valid as long as `self`.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: self.0 .0, bInheritHandle: false.into() }
    }

    /// Owner and list, valid as long as `self`.
    pub fn parts(&self) -> Result<(PSID, *const ACL)> {
        let (mut owner, mut acl, mut there, mut default) = (PSID::default(), std::ptr::null_mut(), false.into(), false.into());
        // SAFETY: a valid descriptor and out pointers.
        unsafe { GetSecurityDescriptorOwner(self.0, &mut owner, &mut default).and_then(|_| GetSecurityDescriptorDacl(self.0, &mut there, &mut acl, &mut default)) }
            .map_err(|e| format!("access list: {e}"))?;
        // Without a list, everyone would have access.
        if owner.is_invalid() || acl.is_null() {
            return Err("the access list is incomplete".into());
        }
        Ok((owner, acl))
    }
}

/// Nobody opens this process but the service, to give it a handle, and that right is only the service's: with it,
/// a program could take every handle out of here. Everyone else can at most see that the process runs.
pub fn close_to_others() -> Result<()> {
    use windows::Win32::System::Threading::{GetCurrentProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};
    let see = (PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE).0;
    let access = Access::new(&format!("O:SYG:SYD:P(A;;{:#x};;;{})(A;;{see:#x};;;SY)(A;;{see:#x};;;BA)", PROCESS_DUP_HANDLE.0, super::SERVICE_SID))?;
    let (_, acl) = access.parts()?;
    // SAFETY: this process's own handle has every right; the list points into `access`.
    super::ok(unsafe { SetSecurityInfo(GetCurrentProcess(), SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(acl), None) }).map_err(|e| format!("access to this process: {e}"))
}

impl Drop for Access {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows in `new`.
        unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
    }
}

/// # Safety
/// `sid` must be valid.
unsafe fn sid_text(sid: PSID) -> Result<String> {
    let mut s = PWSTR::null();
    ConvertSidToStringSidW(sid, &mut s).map_err(|e| format!("SID: {e}"))?;
    let text = s.to_string();
    LocalFree(Some(HLOCAL(s.0.cast())));
    text.map_err(|e| format!("SID: {e}"))
}

/// Who owns the file, folder or pipe behind this handle, as a SID.
pub fn owner(h: &Handle, kind: SE_OBJECT_TYPE) -> Result<String> {
    let (mut owner, mut sd) = (PSID::default(), PSECURITY_DESCRIPTOR::default());
    // SAFETY: valid out pointers; the owner points into the descriptor, which is freed after its use.
    unsafe {
        super::ok(GetSecurityInfo(h.0, kind, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut sd))).map_err(|e| format!("owner: {e}"))?;
        let text = if owner.is_invalid() { Err("no owner".into()) } else { sid_text(owner) };
        LocalFree(Some(HLOCAL(sd.0)));
        text
    }
}

/// Who owns the object, and who gets in: the accounts that its list names, as SIDs. An error if it has no list, or one that
/// does anything else than allow.
pub fn security(h: HANDLE, kind: SE_OBJECT_TYPE) -> Result<(String, Vec<String>)> {
    let (mut owner, mut acl, mut sd) = (PSID::default(), std::ptr::null_mut::<ACL>(), PSECURITY_DESCRIPTOR::default());
    let about = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    // SAFETY: valid out pointers; owner and list point into the descriptor, which is freed after their use. An entry that
    // allows has its SID behind the header and the rights.
    unsafe {
        super::ok(GetSecurityInfo(h, kind, about, Some(&mut owner), None, Some(&mut acl), None, Some(&mut sd))).map_err(|e| format!("access list: {e}"))?;
        let read = || {
            if owner.is_invalid() || acl.is_null() {
                return Err("no owner or no access list".to_string());
            }
            let mut size = ACL_SIZE_INFORMATION::default();
            GetAclInformation(acl, (&raw mut size).cast(), size_of_val(&size) as u32, AclSizeInformation).map_err(|e| format!("access list: {e}"))?;
            let allowed = (0..size.AceCount).map(|i| {
                let mut ace = std::ptr::null_mut();
                GetAce(acl, i, &mut ace).map_err(|e| format!("access list: {e}"))?;
                let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                if ace.is_null() {
                    return Err("an entry that isn't there".to_string());
                }
                // ACCESS_ALLOWED_ACE_TYPE
                if (*ace).Header.AceType != 0 {
                    return Err(format!("an entry of the kind {}", (*ace).Header.AceType));
                }
                sid_text(PSID((&raw mut (*ace).SidStart).cast()))
            });
            Ok((sid_text(owner)?, allowed.collect::<Result<_>>()?))
        };
        let found = read();
        LocalFree(Some(HLOCAL(sd.0)));
        found
    }
}

/// What this process has, for `rights`.
pub fn own_token() -> Result<crate::secure::rights::Token> {
    use windows::Win32::Security::{TokenGroups, TokenPrivileges, TokenRestrictedSids, SID_AND_ATTRIBUTES, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_PRIVILEGES};
    use windows::Win32::System::SystemServices::{SE_GROUP_ENABLED, SE_GROUP_USE_FOR_DENY_ONLY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let why = |e: Error| format!("own token: {e}");
    let mut token = HANDLE::default();
    // SAFETY: this process and a valid out pointer; `Handle` closes the token.
    let token = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.map(|()| Handle(token)).map_err(why)?;
    let ask = |what: TOKEN_INFORMATION_CLASS| {
        // Far more than a service's token has. If it isn't enough, that is an error. u64 for the alignment.
        let (mut buf, mut len) = (vec![0u64; 8192], 0);
        // SAFETY: the buffer has the size that is passed.
        unsafe { GetTokenInformation(token.0, what, Some(buf.as_mut_ptr().cast()), 65536, &mut len) }.map(|()| buf).map_err(why)
    };
    let sids = |buf: &[u64], counts: fn(u32) -> bool| -> Result<Vec<String>> {
        let list = buf.as_ptr().cast::<TOKEN_GROUPS>();
        // SAFETY: the buffer begins with the structure, which says how many entries it has. Their SIDs are in the same buffer.
        unsafe {
            let first = (&raw const (*list).Groups).cast::<SID_AND_ATTRIBUTES>();
            (0..(*list).GroupCount as usize).map(|i| *first.add(i)).filter(|g| counts(g.Attributes)).map(|g| sid_text(g.Sid)).collect()
        }
    };
    let privileges = ask(TokenPrivileges)?;
    let list = privileges.as_ptr().cast::<TOKEN_PRIVILEGES>();
    // SAFETY: the same.
    let privileges = unsafe {
        let first = (&raw const (*list).Privileges).cast::<windows::Win32::Security::LUID_AND_ATTRIBUTES>();
        (0..(*list).PrivilegeCount as usize).map(|i| (*first.add(i)).Luid).map(|l| (l.HighPart as u32 as u64) << 32 | u64::from(l.LowPart)).collect()
    };
    // One that is turned off, or that only forbids, gives the process nothing.
    let groups = sids(&ask(TokenGroups)?, |a| a & SE_GROUP_ENABLED as u32 != 0 && a & SE_GROUP_USE_FOR_DENY_ONLY as u32 == 0)?;
    Ok(crate::secure::rights::Token { groups, restricting: sids(&ask(TokenRestrictedSids)?, |_| true)?, privileges })
}

/// The account and the Windows session of a token.
pub fn who(token: &Handle) -> Result<(String, u32)> {
    // Room for the longest SID; u64 for the alignment.
    let (mut user, mut session, mut n) = ([0u64; 32], 0u32, 0u32);
    // SAFETY: the buffers have the sizes that are passed, and the SID points into `user`.
    unsafe {
        GetTokenInformation(token.0, TokenUser, Some(user.as_mut_ptr().cast()), size_of_val(&user) as u32, &mut n).map_err(|e| format!("token: {e}"))?;
        GetTokenInformation(token.0, TokenSessionId, Some((&raw mut session).cast()), 4, &mut n).map_err(|e| format!("token: {e}"))?;
        Ok((sid_text((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid)?, session))
    }
}

fn event() -> Result<Handle> {
    // SAFETY: no pointers.
    unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map(Handle).map_err(|e| format!("event: {e}"))
}

/// Why reading or writing stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// Nothing came, or nothing was taken, for this long.
    TimedOut,
    /// `Conn::close`.
    Closed,
    /// The other side is gone.
    Gone(String),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::TimedOut => write!(f, "timed out"),
            Stop::Closed => write!(f, "closed"),
            Stop::Gone(why) => write!(f, "{why}"),
        }
    }
}

/// Keeps the name of a pipe, and says who can open it. It is an instance that nobody can connect to.
pub struct Name(Handle);

impl Name {
    /// Fails if someone else has the name already.
    pub fn take(name: &str, access: &Access) -> Result<Name> {
        let h = instance(name, access, INSTANCES, FILE_FLAG_FIRST_PIPE_INSTANCE.0 | WRITE_DAC.0)?;
        // A new instance waits for a client, and one that was disconnected doesn't.
        // SAFETY: a valid handle.
        unsafe { DisconnectNamedPipe(h.0) }.map_err(|e| format!("{name}: {e}"))?;
        Ok(Name(h))
    }

    /// The list counts for all instances of the pipe, for whoever connects from now on.
    pub fn allow(&self, access: &Access) -> Result<()> {
        let (_, acl) = access.parts()?;
        // SAFETY: the list points into `access`.
        super::ok(unsafe { SetSecurityInfo(self.0 .0, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(acl), None) }).map_err(|e| format!("access to a pipe: {e}"))
    }
}

/// Windows' limit. The real one is the front's, and nobody else can create an instance.
pub const INSTANCES: u32 = 255;

fn instance(name: &str, access: &Access, instances: u32, flags: u32) -> Result<Handle> {
    let open = PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0 | flags;
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let (wname, sa) = (wide(name), access.attributes());
    // SAFETY: the name ends with 0; name and access list outlive the call.
    let h = unsafe { CreateNamedPipeW(PCWSTR(wname.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(open), mode, instances, BUFFER, BUFFER, 0, Some(&sa)) };
    if h.is_invalid() {
        let e = Error::from_thread();
        let taken = if flags & FILE_FLAG_FIRST_PIPE_INSTANCE.0 != 0 && is(&e, ERROR_ACCESS_DENIED) { " Another program has this name." } else { "" };
        return Err(format!("can't create {name}: {e}{taken}"));
    }
    Ok(Handle(h))
}

pub fn connect(name: &str) -> windows::core::Result<Handle> {
    // The other side may only learn who we are, not act as us.
    let flags = FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0);
    let wname = wide(name);
    // SAFETY: the name ends with 0 and outlives the call.
    unsafe { CreateFileW(PCWSTR(wname.as_ptr()), super::PIPE_CLIENT, FILE_SHARE_NONE, None, OPEN_EXISTING, flags, None) }.map(Handle)
}

/// One end of a pipe. One thread may read while another writes.
pub struct Conn {
    h: Handle,
    /// Set by `close`: it ends whatever waits.
    end: Handle,
    write: Mutex<()>,
}

impl Conn {
    /// For one end of a pipe that is open already.
    pub fn new(h: Handle) -> Result<Conn> {
        Ok(Conn { h, end: event()?, write: Mutex::new(()) })
    }

    /// A new instance of a pipe that only this process serves. `first`: it fails if someone else has
    /// the name already.
    pub fn serve(name: &str, access: &Access, instances: u32, first: bool) -> Result<Conn> {
        Conn::new(instance(name, access, instances, if first { FILE_FLAG_FIRST_PIPE_INSTANCE.0 } else { 0 })?)
    }

    /// Connects to a pipe that this account must own: anyone can create one with the name while the real
    /// one isn't there.
    pub fn open(name: &str, by: &str) -> Result<Conn> {
        Conn::open_if_free(name, by)?.ok_or_else(|| format!("{name}: {}", Error::from(ERROR_PIPE_BUSY)))
    }

    /// The same. None: it is there, but serves others.
    pub fn open_if_free(name: &str, by: &str) -> Result<Option<Conn>> {
        let start = Instant::now();
        let h = loop {
            match connect(name) {
                Ok(h) => break h,
                // Somebody else has just connected, and the next instance isn't there yet.
                Err(e) if is(&e, ERROR_PIPE_BUSY) && start.elapsed() < BUSY => std::thread::sleep(Duration::from_millis(10)),
                Err(e) if is(&e, ERROR_PIPE_BUSY) => return Ok(None),
                Err(e) => return Err(format!("{name}: {e}")),
            }
        };
        match owner(&h, SE_KERNEL_OBJECT)? {
            o if o == by => Conn::new(h).map(Some),
            o => Err(format!("{name} belongs to {o}")),
        }
    }

    /// Waits for a client.
    pub fn accept(&self) -> std::result::Result<(), Stop> {
        // SAFETY: `run` keeps `ov` in place until the operation is over.
        match self.run(None, true, |ov| match unsafe { ConnectNamedPipe(self.h.0, Some(ov)) } {
            Err(e) if is(&e, ERROR_PIPE_CONNECTED) => Ok(true),
            r => r.map(|_| false),
        }) {
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Whether the client has gone, and left nothing to read. Only while nobody reads.
    pub fn is_gone(&self) -> bool {
        // SAFETY: a valid handle, and nothing is asked for but the answer itself.
        unsafe { PeekNamedPipe(self.h.0, None, 0, None, None, None) }.is_err()
    }

    /// Ends the connection to this client; `accept` waits for the next one.
    pub fn next_client(&self) {
        // SAFETY: a valid handle.
        let _ = unsafe { DisconnectNamedPipe(self.h.0) };
    }

    /// Account and session of the client, from its token as it was when it connected. It never uses the
    /// process ID, which a program can fake. A client that doesn't let its token be read is an error.
    pub fn client(&self) -> Result<(String, u32)> {
        let mut token = HANDLE::default();
        // SAFETY: this thread acts as the client between the two calls only, and does nothing then but
        // open the token, with the rights of this process (`openasself`).
        let opened = unsafe {
            ImpersonateNamedPipeClient(self.h.0).map_err(|e| format!("client: {e}"))?;
            let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
            if RevertToSelf().is_err() {
                // Nothing may go on as somebody else.
                std::process::abort();
            }
            opened
        };
        opened.map_err(|e| format!("client's token: {e}"))?;
        who(&Handle(token))
    }

    /// The next bytes, at least one.
    pub fn read(&self, buf: &mut [u8], wait: Option<Duration>) -> std::result::Result<usize, Stop> {
        loop {
            // SAFETY: `run` keeps `ov` in place until the operation is over, and `buf` outlives it.
            let n = self.run(wait, true, |ov| unsafe { ReadFile(self.h.0, Some(&mut *buf), None, Some(ov)) }.map(|_| false))?;
            // 0: the other side wrote nothing, which means nothing.
            if n > 0 {
                return Ok(n as usize);
            }
        }
    }

    pub fn read_exact(&self, buf: &mut [u8], wait: Option<Duration>) -> std::result::Result<(), Stop> {
        let mut at = 0;
        while at < buf.len() {
            at += self.read(&mut buf[at..], wait)?;
        }
        Ok(())
    }

    /// All of it, in this time.
    pub fn write(&self, mut bytes: &[u8], wait: Duration) -> std::result::Result<(), Stop> {
        let _one = self.write.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + wait;
        while !bytes.is_empty() {
            // SAFETY: as in `read`.
            let n = self.run(Some(until.saturating_duration_since(Instant::now())), true, |ov| unsafe { WriteFile(self.h.0, Some(bytes), None, Some(ov)) }.map(|_| false))?;
            if n == 0 {
                return Err(Stop::Gone("nothing written".into()));
            }
            bytes = &bytes[n as usize..];
        }
        Ok(())
    }

    /// Whoever reads or writes stops, now and later.
    pub fn close(&self) {
        // SAFETY: a valid handle.
        let _ = unsafe { SetEvent(self.end.0) };
    }

    /// The end, from the server's side, also after `close`. The client has this long to read what is still
    /// there and to go. Then it is cut off: a client that keeps its end open would keep the instance, and
    /// there are only so many. It is cut off at once if it goes on writing. Nobody else may read at the
    /// same time.
    pub fn hang_up(&self, grace: Duration) {
        let (until, mut buf, mut room) = (Instant::now() + grace, [0u8; 4096], BUFFER);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            // SAFETY: as in `read`.
            match self.run(Some(left), false, |ov| unsafe { ReadFile(self.h.0, Some(&mut buf), None, Some(ov)) }.map(|_| false)) {
                // What it had already written, and little more.
                Ok(n) if n < room => room -= n,
                _ => break,
            }
        }
        self.next_client();
    }

    /// Runs one overlapped operation to its end, or to `close` if it is `closable`. `start` returns true if
    /// it was over before it began.
    fn run(&self, wait: Option<Duration>, closable: bool, start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<bool>) -> std::result::Result<u32, Stop> {
        let gone = |e: Error| Stop::Gone(e.to_string());
        // Asked before each one: a program that writes without a pause gives every read its bytes at once, and
        // the wait below would never see the end.
        // SAFETY: a valid handle.
        if closable && unsafe { WaitForSingleObject(self.end.0, 0) } == WAIT_OBJECT_0 {
            return Err(Stop::Closed);
        }
        let done = event().map_err(Stop::Gone)?;
        let mut ov = OVERLAPPED { hEvent: done.0, ..Default::default() };
        match start(&mut ov) {
            Ok(true) => return Ok(0),
            Ok(false) => {}
            Err(e) if is(&e, ERROR_IO_PENDING) => {}
            Err(e) => return Err(gone(e)),
        }
        let ms = wait.map_or(INFINITE, |d| d.as_millis().min(u128::from(INFINITE - 1)) as u32);
        let mut n = 0;
        // SAFETY: `ov` and its event stay in place until the operation is over: it has ended, or it is
        // cancelled and waited for.
        unsafe {
            let first = WaitForMultipleObjects(&[done.0, self.end.0][..1 + closable as usize], false, ms);
            if first != WAIT_OBJECT_0 {
                let _ = CancelIoEx(self.h.0, Some(&ov));
            }
            match GetOverlappedResult(self.h.0, &ov, &mut n, true) {
                // It can end in the moment before it is cancelled. Then the bytes were moved.
                Ok(()) => Ok(n),
                Err(e) if first == WAIT_OBJECT_0 => Err(gone(e)),
                Err(_) if first == WAIT_TIMEOUT => Err(Stop::TimedOut),
                Err(_) => Err(Stop::Closed),
            }
        }
    }
}

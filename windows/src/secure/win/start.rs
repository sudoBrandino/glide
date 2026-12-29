//! What the service starts in the user's session: the helper, as SYSTEM on the desktop with the prompt or the
//! lock screen, and the program that presses one key at the clock or locks the PC, with the user's own rights.

use super::io::{connect, owner, who, Access, Conn, Handle};
use super::lib::library;
use super::{wide, wts, Result, BROKER, BROKER_SID, SERVICE_SID, SYSTEM_SID};
use crate::secure::broker::Session;
use crate::secure::pipe_b::SIZE;
use crate::secure::pipe_h::{FromHelper, ToHelper};
use crate::secure::picture::MEMORY;
use crate::secure::watch::PastClock;
use std::ffi::c_void;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use zeroize::Zeroizing;
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::SE_KERNEL_OBJECT;
use windows::Win32::Security::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, PAGE_READWRITE};
use windows::Win32::System::Services::{CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_HANDLE, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_STATUS_PROCESS};
use windows::Win32::System::Threading::*;

/// The other side has this long to take a message.
const PATIENCE: Duration = Duration::from_secs(2);
/// The program that presses the key or locks has this long. It needs a few milliseconds.
const PRESS: u32 = 1500;
/// And the helper this long to clear up and end.
const LAST: Duration = Duration::from_millis(500);

library!(Sas, "sas.dll", {
    SendSAS: fn(BOOL),
});

/// Ends when this is dropped, with everything it started.
pub struct Helper {
    pub session: Session,
    conn: Arc<Conn>,
    memory: Handle,
    process: Handle,
    job: Handle,
    /// The thread that reads what it says.
    reader: Option<JoinHandle<()>>,
}

impl Drop for Helper {
    /// The process first: once the connection has ended, the next helper may start.
    fn drop(&mut self) {
        self.kill(LAST.as_millis() as u32);
        self.conn.close();
    }
}

impl Helper {
    /// `heard` runs on a thread of its own, until it gets None: the helper is gone.
    pub fn start(session: Session, heard: impl Fn(Option<FromHelper>) + Send + 'static) -> Result<Helper> {
        let system = Access::new("O:SYG:SYD:P(A;;GA;;;SY)")?;
        // Nobody can guess the name, and nobody but SYSTEM could open it.
        let mut n = [0u8; 16];
        getrandom::fill(&mut n).map_err(|e| format!("random numbers: {e}"))?;
        let name = format!(r"\\.\pipe\GlideSecureHelper-{:032x}", u128::from_le_bytes(n));
        let conn = Arc::new(Conn::serve(&name, &system, 1, true)?);
        let theirs = connect(&name).map_err(|e| format!("pipe to the helper: {e}"))?;
        if owner(&theirs, SE_KERNEL_OBJECT)? != SYSTEM_SID {
            return Err("somebody else has the pipe to the helper".into());
        }
        // The broker gets a handle that can only read. The list keeps it from getting another one with that.
        let access = Access::new(&format!("O:SYG:SYD:P(A;;GA;;;SY)(A;;{:#x};;;{BROKER_SID})", FILE_MAP_READ.0))?;
        // SAFETY: the access list outlives the call. The memory has no name.
        let memory = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&access.attributes()), PAGE_READWRITE, 0, MEMORY as u32, PCWSTR::null()) }.map(Handle).map_err(|e| format!("memory: {e}"))?;
        let token = own_token(session)?;
        for h in [&theirs, &memory] {
            // SAFETY: valid handles. They are passed on below by name, to this one program.
            unsafe { SetHandleInformation(h.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }.map_err(|e| format!("handle: {e}"))?;
        }
        let args = format!("--helper {} {}", theirs.0 .0 as usize, memory.0 .0 as usize);
        let (process, job) = run(Some(&token), &args, r"winsta0\Winlogon", &[theirs.0, memory.0])?;
        drop(theirs);
        // SAFETY: a valid handle.
        unsafe { SetHandleInformation(memory.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }.map_err(|e| format!("handle: {e}"))?;
        let c = conn.clone();
        let reader = std::thread::Builder::new()
            .name("helper".into())
            .spawn(move || {
                let mut buf = [0u8; SIZE];
                while c.read_exact(&mut buf, None).is_ok() {
                    let Ok(m) = FromHelper::decode(&buf) else { break };
                    heard(Some(m));
                }
                heard(None);
            })
            .map_err(|e| format!("thread: {e}"))?;
        Ok(Helper { session, conn, memory, process, job, reader: Some(reader) })
    }

    pub fn tell(&self, m: ToHelper) -> bool {
        self.conn.write(&*Zeroizing::new(m.encode()), PATIENCE).is_ok()
    }

    /// It isn't needed any more, or it hangs. With a last message it clears what the viewer had typed, says whether that
    /// worked, and ends. Not for long: then it is ended.
    pub fn end(mut self, last: Option<ToHelper>) {
        if last.is_some_and(|m| self.conn.write(&m.encode(), LAST).is_ok()) {
            // SAFETY: a valid handle.
            unsafe { WaitForSingleObject(self.process.0, LAST.as_millis() as u32) };
        }
        self.kill(INFINITE);
        // What it said last is still in the pipe.
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }

    /// `wait`: so long for its end, in ms.
    fn kill(&self, wait: u32) {
        // SAFETY: valid handles. If it has ended already, nothing happens.
        unsafe {
            let _ = TerminateJobObject(self.job.0, 1);
            WaitForSingleObject(self.process.0, wait);
        }
    }

    /// Gives the broker's process a handle for reading the pictures, and returns its number there.
    pub fn share(&self) -> Result<u64> {
        let (broker, mut h) = (broker_process()?, HANDLE::default());
        // SAFETY: valid handles and out pointer.
        unsafe { DuplicateHandle(GetCurrentProcess(), self.memory.0, broker.0, &mut h, FILE_MAP_READ.0, false, DUPLICATE_HANDLE_OPTIONS(0)) }.map_err(|e| format!("memory for the broker: {e}"))?;
        Ok(h.0 as u64)
    }
}

/// The broker's process, as Windows' service manager knows it: the number that a pipe gives can be faked.
fn broker_process() -> Result<Handle> {
    struct Closed(SC_HANDLE);
    impl Drop for Closed {
        fn drop(&mut self) {
            // SAFETY: this is the only owner.
            let _ = unsafe { CloseServiceHandle(self.0) };
        }
    }
    let name = wide(BROKER);
    // SAFETY: the name ends with 0, and the handles are open. The buffer is the structure that this question
    // returns. `Handle` closes the process.
    unsafe {
        let manager = Closed(OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT).map_err(|e| format!("service manager: {e}"))?);
        let service = Closed(OpenServiceW(manager.0, PCWSTR(name.as_ptr()), SERVICE_QUERY_STATUS).map_err(|e| format!("broker's service: {e}"))?);
        let id = || {
            let (mut status, mut n) = (SERVICE_STATUS_PROCESS::default(), 0);
            let to = std::slice::from_raw_parts_mut((&raw mut status).cast::<u8>(), size_of::<SERVICE_STATUS_PROCESS>());
            QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, Some(to), &mut n).map_err(|e| format!("broker's service: {e}"))?;
            Ok::<u32, String>(status.dwProcessId)
        };
        let before = id()?;
        let process = OpenProcess(PROCESS_DUP_HANDLE, false, before).map(Handle).map_err(|e| format!("broker's process: {e}"))?;
        // While the handle is open, no other process can get the number. So the same answer again means that
        // this is the broker, not a program that got the number after the broker had ended.
        if before == 0 || id()? != before {
            return Err("the broker has just ended".into());
        }
        Ok(process)
    }
}

/// SYSTEM without any privilege but the one that every program has, in this session. And without the service's
/// own SID, which opens the broker's process.
fn own_token(session: Session) -> Result<Handle> {
    let (mut own, mut less) = (HANDLE::default(), HANDLE::default());
    // SAFETY: valid out pointers; `Handle` closes both tokens. The session is the four bytes that are passed.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own).map_err(|e| format!("own token: {e}"))?;
        let own = Handle(own);
        let service = Access::new(&format!("O:{SERVICE_SID}G:SYD:P"))?;
        let not = SID_AND_ATTRIBUTES { Sid: service.parts()?.0, Attributes: 0 };
        CreateRestrictedToken(own.0, DISABLE_MAX_PRIVILEGE, Some(&[not]), None, None, &mut less).map_err(|e| format!("helper's token: {e}"))?;
        let less = Handle(less);
        SetTokenInformation(less.0, TokenSessionId, (&raw const session).cast(), 4).map_err(|e| format!("helper's session: {e}"))?;
        Ok(less)
    }
}

/// The user's own token, not an administrator's: Windows gives the one of their ordinary programs. Where it
/// doesn't tell the two apart, it is made into one.
fn user_token(session: Session) -> Result<Handle> {
    let token = wts::user(session).ok_or("the user's token can't be read")?;
    let (mut elevated, mut n) = (TOKEN_ELEVATION::default(), 0);
    // SAFETY: the buffer is the structure that this question returns.
    unsafe { GetTokenInformation(token.0, TokenElevation, Some((&raw mut elevated).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut n) }.map_err(|e| format!("the user's token: {e}"))?;
    if elevated.TokenIsElevated == 0 {
        return Ok(token);
    }
    let mut less = HANDLE::default();
    // SAFETY: a valid out pointer; `Handle` closes the token.
    unsafe { CreateRestrictedToken(token.0, LUA_TOKEN | DISABLE_MAX_PRIVILEGE, None, None, None, &mut less) }.map_err(|e| format!("the user's token: {e}"))?;
    let less = Handle(less);
    // Medium, as any ordinary program.
    let (mut sid, mut len) = ([0u64; 9], 72);
    // SAFETY: the buffer has room for any SID, and the label points into it.
    unsafe {
        let sid = PSID(sid.as_mut_ptr().cast());
        CreateWellKnownSid(WinMediumLabelSid, None, Some(sid), &mut len).map_err(|e| format!("label: {e}"))?;
        // SE_GROUP_INTEGRITY
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: 0x20 } };
        SetTokenInformation(less.0, TokenIntegrityLevel, (&raw const label).cast(), size_of_val(&label) as u32 + len).map_err(|e| format!("label: {e}"))?;
    }
    // What it makes itself would belong to the administrators, and only they could open it. Without these rights it
    // couldn't open its own things, and wouldn't even start.
    let user = who(&less)?.0;
    let own = Access::new(&format!("O:{user}G:{user}D:(A;;GA;;;SY)(A;;GA;;;{user})"))?;
    let (sid, acl) = own.parts()?;
    let (owner, list) = (TOKEN_OWNER { Owner: sid }, TOKEN_DEFAULT_DACL { DefaultDacl: acl as *mut _ });
    // SAFETY: both structures point into `own`, which outlives the calls.
    unsafe {
        SetTokenInformation(less.0, TokenOwner, (&raw const owner).cast(), size_of_val(&owner) as u32).map_err(|e| format!("owner: {e}"))?;
        SetTokenInformation(less.0, TokenDefaultDacl, (&raw const list).cast(), size_of_val(&list) as u32).map_err(|e| format!("access list: {e}"))?;
    }
    Ok(less)
}

/// This program, by its full path in the protected folder, in the token's session, or as this process itself without one. It gets these handles and no
/// others, may start nothing itself, and ends when the job that is returned is closed.
pub fn run(token: Option<&Handle>, args: &str, desktop: &str, handles: &[HANDLE]) -> Result<(Handle, Handle)> {
    let exe = super::files::program()?;
    let text = exe.to_string_lossy();
    let (path, mut line, mut desktop) = (wide(&text), wide(&format!("\"{text}\" {args}")), wide(desktop));
    // SAFETY: everything that is pointed to outlives the calls; the sizes are those of the values.
    unsafe {
        let job = Handle(CreateJobObjectW(None, PCWSTR::null()).map_err(|e| format!("job: {e}"))?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32).map_err(|e| format!("job: {e}"))?;

        let mut len = 0;
        let _ = InitializeProcThreadAttributeList(None, 3, None, &mut len);
        let mut room = vec![0u64; len.div_ceil(8)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(room.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 3, None, &mut len).map_err(|e| format!("start: {e}"))?;
        // No programs that hook into others, no input methods: PROCESS_CREATION_MITIGATION_POLICY_EXTENSION_POINT_DISABLE_ALWAYS_ON.
        let (jobs, policy) = ([job.0], 1u64 << 32);
        let add = |what: u32, from: *const c_void, size: usize| UpdateProcThreadAttribute(list, 0, what as usize, Some(from), size, None, None);
        let mut set = add(PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs.as_ptr().cast(), size_of_val(&jobs)).and_then(|_| add(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, (&raw const policy).cast(), 8));
        if !handles.is_empty() {
            set = set.and_then(|_| add(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles.as_ptr().cast(), size_of_val(handles)));
        }
        let mut si = STARTUPINFOEXW { lpAttributeList: list, ..Default::default() };
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.lpDesktop = PWSTR(desktop.as_mut_ptr());
        let mut pi = PROCESS_INFORMATION::default();
        let started = set.and_then(|_| {
            CreateProcessAsUserW(token.map(|t| t.0), PCWSTR(path.as_ptr()), Some(PWSTR(line.as_mut_ptr())), None, None, !handles.is_empty(), EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW, None, None, &si.StartupInfo, &mut pi)
        });
        DeleteProcThreadAttributeList(list);
        // Not the handles behind it: they are others each time, and every reason goes to the event log once.
        let what = args.split(' ').next().unwrap_or_default();
        started.map_err(|e| format!("start {what}: {e}"))?;
        drop(Handle(pi.hThread));
        Ok((Handle(pi.hProcess), job))
    }
}

/// Brings up the sign-in field, in the way that Windows wants. Whether it worked, the next look shows.
pub fn past_the_clock(session: Session, how: PastClock) -> Result<()> {
    match how {
        PastClock::AtThePc => Ok(()),
        PastClock::Attention => {
            let sas = Sas::load()?;
            // SAFETY: no pointers. false: a service asks, not a program of the user.
            unsafe { (sas.SendSAS)(false.into()) };
            Ok(())
        }
        PastClock::AnyKey => as_user(session, "--key", "default"),
        PastClock::Saver => as_user(session, "--key", "Screen-saver"),
    }
}

/// Locks the session with the rights of whoever is signed in to it, as Windows+L does. Nothing of Glide runs as
/// SYSTEM on their desktop. Whether it worked, the next look shows.
pub fn lock(session: Session) -> Result<()> {
    as_user(session, "--lock", "default")
}

/// Starts this program for a moment on one of the user's desktops, with their ordinary rights.
fn as_user(session: Session, what: &str, desktop: &str) -> Result<()> {
    let (process, _job) = run(Some(&user_token(session)?), what, &format!(r"winsta0\{desktop}"), &[])?;
    let mut code = 0;
    // SAFETY: a valid handle and out pointer. Afterwards the job ends it, if it is still there.
    let ended = unsafe { WaitForSingleObject(process.0, PRESS) == WAIT_OBJECT_0 && GetExitCodeProcess(process.0, &mut code).is_ok() };
    // For the log only.
    if ended && code != 0 { Err(format!("{what} ended with {code:#x}")) } else { Ok(()) }
}

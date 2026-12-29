//! What the service asks Windows about sessions, and the machine policy. Everything that fails counts as
//! unknown, and `watch` never takes that for the desktop.

use super::io::{who, Access, Handle};
use super::{is, ok, wide};
use super::program::identify;
use crate::secure::again::Seen;
use crate::secure::helper::Program;
use crate::secure::watch::{Facts, PastClock, Policy, Programs};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::core::{s, w, Error, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_FAIL, ERROR_FILE_NOT_FOUND, ERROR_NO_TOKEN, HANDLE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY, REG_DWORD, REG_OPTION_VOLATILE,
    REG_ROUTINE_FLAGS, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_ANY, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY,
};
use windows::Win32::System::RemoteDesktop::{
    WTSActive, WTSClientProtocolType, WTSGetActiveConsoleSessionId, WTSSessionInfoEx, WTSINFOEXW, WTSINFOEX_LEVEL1_W, WTS_INFO_CLASS, WTS_PROCESS_INFOW, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK,
    WTS_SESSION_INFOW,
};

/// Loaded from System32 when needed, as in `host::win::desktop`: a program that is linked to
/// wtsapi32.dll makes Windows look for sspicli.dll in the program's own folder.
#[derive(Clone, Copy)]
struct Wts {
    sessions: ListSessions,
    list: ListPrograms,
    query: QuerySession,
    token: QueryToken,
    disconnect: Disconnect,
    free: FreeMemory,
}
type ListSessions = unsafe extern "system" fn(HANDLE, u32, u32, *mut *mut WTS_SESSION_INFOW, *mut u32) -> BOOL;
type ListPrograms = unsafe extern "system" fn(HANDLE, u32, u32, *mut *mut WTS_PROCESS_INFOW, *mut u32) -> BOOL;
type QuerySession = unsafe extern "system" fn(HANDLE, u32, WTS_INFO_CLASS, *mut PWSTR, *mut u32) -> BOOL;
type QueryToken = unsafe extern "system" fn(u32, *mut HANDLE) -> BOOL;
type Disconnect = unsafe extern "system" fn(HANDLE, u32, BOOL) -> BOOL;
type FreeMemory = unsafe extern "system" fn(*mut c_void);

fn wts() -> Option<Wts> {
    static WTS: OnceLock<Option<Wts>> = OnceLock::new();
    // SAFETY: the library is never unloaded, and the functions have the types Windows documents for them.
    *WTS.get_or_init(|| unsafe {
        let lib = LoadLibraryExW(w!("wtsapi32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let sessions: ListSessions = std::mem::transmute(GetProcAddress(lib, s!("WTSEnumerateSessionsW"))?);
        let list: ListPrograms = std::mem::transmute(GetProcAddress(lib, s!("WTSEnumerateProcessesW"))?);
        let query: QuerySession = std::mem::transmute(GetProcAddress(lib, s!("WTSQuerySessionInformationW"))?);
        let token: QueryToken = std::mem::transmute(GetProcAddress(lib, s!("WTSQueryUserToken"))?);
        let disconnect: Disconnect = std::mem::transmute(GetProcAddress(lib, s!("WTSDisconnectSession"))?);
        let free: FreeMemory = std::mem::transmute(GetProcAddress(lib, s!("WTSFreeMemory"))?);
        Some(Wts { sessions, list, query, token, disconnect, free })
    })
}

/// One piece of information about a session. `T` is a plain structure of Windows'.
fn ask<T: Copy>(wts: &Wts, session: u32, what: WTS_INFO_CLASS) -> Option<T> {
    let (mut p, mut len) = (PWSTR::null(), 0u32);
    // SAFETY: valid out pointers. The buffer holds `len` bytes, is read only if that is a whole `T`, and
    // is freed.
    unsafe {
        if !(wts.query)(HANDLE::default(), session, what, &mut p, &mut len).as_bool() || p.is_null() {
            return None;
        }
        let v = (len as usize >= size_of::<T>()).then(|| p.0.cast::<T>().read_unaligned());
        (wts.free)(p.0.cast());
        v
    }
}

fn programs(wts: &Wts, session: u32) -> Option<Programs> {
    let (mut list, mut n, mut found) = (std::ptr::null_mut::<WTS_PROCESS_INFOW>(), 0u32, Programs::default());
    // SAFETY: valid out pointers. Windows returns `n` entries whose names live as long as the list, which
    // is freed after they were read.
    unsafe {
        if !(wts.list)(HANDLE::default(), 0, 1, &mut list, &mut n).as_bool() || list.is_null() {
            return None;
        }
        for p in std::slice::from_raw_parts(list, n as usize) {
            // Any program with such a name counts: at worst one of the user's makes the screen look secure,
            // which only blocks.
            if p.SessionId == session && !p.pProcessName.is_null() {
                let name = String::from_utf16_lossy(p.pProcessName.as_wide());
                found.prompt |= name.eq_ignore_ascii_case("consent.exe");
                found.lock |= name.eq_ignore_ascii_case("LogonUI.exe");
                found.saver |= name.to_ascii_lowercase().ends_with(".scr");
            }
        }
        (wts.free)(list.cast());
    }
    Some(found)
}

/// The token of the user who is signed in to the session. Only SYSTEM may ask.
fn token(wts: &Wts, session: u32) -> Result<Handle, Error> {
    let mut token = HANDLE::default();
    // SAFETY: a valid out pointer; `Handle` closes the token.
    unsafe { (wts.token)(session, &mut token) }.ok().map(|_| Handle(token))
}

/// The token that the user's ordinary programs in this session have.
pub fn user(session: u32) -> Option<Handle> {
    token(&wts()?, session).ok()
}

/// Whose token it is. The session is asked for again: it is the token's that counts.
fn account(token: Result<Handle, Error>, session: u32) -> Option<String> {
    who(&token.ok()?).ok().filter(|(_, s)| *s == session).map(|(sid, _)| sid)
}

/// The session at the PC's screen. None: none at the moment.
pub fn at_the_screen() -> Option<u32> {
    // SAFETY: no arguments.
    Some(unsafe { WTSGetActiveConsoleSessionId() }).filter(|s| *s != u32::MAX)
}

/// Everyone who is signed in, at the screen or not. None: Windows didn't say, about all or about this session.
pub fn signed_in() -> Option<BTreeMap<u32, Option<String>>> {
    let wts = wts()?;
    let (mut list, mut n) = (std::ptr::null_mut::<WTS_SESSION_INFOW>(), 0u32);
    // SAFETY: valid out pointers. Windows returns `n` entries, and the list is freed after they were read.
    let sessions: Vec<u32> = unsafe {
        if !(wts.sessions)(HANDLE::default(), 0, 1, &mut list, &mut n).as_bool() || list.is_null() {
            return None;
        }
        let all = std::slice::from_raw_parts(list, n as usize).iter().map(|s| s.SessionId).collect();
        (wts.free)(list.cast());
        all
    };
    let answer = |s| match token(&wts, s) {
        // Only this one says that nobody is signed in there, as in the services' session.
        Err(e) if is(&e, ERROR_NO_TOKEN) => None,
        t => Some((s, account(t, s))),
    };
    Some(sessions.into_iter().filter_map(answer).collect())
}

fn info(wts: &Wts, session: u32) -> Option<WTSINFOEX_LEVEL1_W> {
    let info = ask::<WTSINFOEXW>(wts, session, WTSSessionInfoEx).filter(|i| i.Level == 1);
    // SAFETY: level 1 is this member.
    info.map(|i| unsafe { i.Data.WTSInfoExLevel1 }).filter(|i| i.SessionId == session)
}

fn locked(i: WTSINFOEX_LEVEL1_W) -> Option<bool> {
    match i.SessionFlags as u32 {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

/// What people call the account that is signed in to this session, for the set-up window. From Windows' own notes about the
/// session: to translate a SID, it might ask a server.
pub fn name(session: u32) -> Option<String> {
    let i = info(&wts()?, session)?;
    let text = |t: &[u16]| String::from_utf16_lossy(&t[..t.iter().position(|c| *c == 0).unwrap_or(t.len())]);
    let (domain, user) = (text(&i.DomainName), text(&i.UserName));
    (!user.is_empty()).then(|| if domain.is_empty() { user } else { format!("{domain}\\{user}") })
}

/// Whether a session is locked, at the PC's screen or not. None: nobody is signed in to it.
pub fn lock_state(session: u32) -> Option<Seen> {
    let wts = wts()?;
    if token(&wts, session).is_err_and(|e| is(&e, ERROR_NO_TOKEN)) {
        return None;
    }
    Some(Seen { at_the_screen: at_the_screen() == Some(session), locked: info(&wts, session).and_then(locked) })
}

/// Takes the session off the PC's screen. Whoever wants it back has to sign in, unless Windows does that itself.
pub fn disconnect(session: u32) -> Result<(), Error> {
    let wts = wts().ok_or_else(Error::from_thread)?;
    // SAFETY: no pointers.
    unsafe { (wts.disconnect)(HANDLE::default(), session, false.into()) }.ok()
}

/// No policy turns off locking for this account. What can't be read counts as one that does.
fn can_lock(account: &str) -> bool {
    const POLICIES: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
    let free = |root, key: &str| matches!(value_in(root, key, "DisableLockWorkstation"), Ok(None | Some((_, Some(0)))));
    free(HKEY_LOCAL_MACHINE, POLICIES) && free(HKEY_USERS, &format!(r"{account}\{POLICIES}"))
}

/// Windows signs in by itself. Asked right before it matters.
pub fn automatic_sign_in() -> bool {
    ["AutoAdminLogon", "ForceAutoLogon"].iter().any(|name| is_on(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon", name))
}

/// After a screen saver Windows wants this account's password, by the person's own setting or somebody's rule for them.
fn saver_asks(account: &str) -> bool {
    [r"Control Panel\Desktop", r"Software\Policies\Microsoft\Windows\Control Panel\Desktop"].iter().any(|key| is_on(HKEY_USERS, &format!(r"{account}\{key}"), "ScreenSaverIsSecure"))
        || !matches!(value(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System", "InactivityTimeoutSecs"), Ok(None | Some((_, Some(0)))))
}

/// For settings that are kept as text. What can't be read counts as yes.
fn is_on(root: HKEY, key: &str, name: &str) -> bool {
    let (key, name) = (wide(key), wide(name));
    let (mut text, mut len) = ([0u16; 8], 16u32);
    let flags = REG_ROUTINE_FLAGS(RRF_RT_REG_SZ.0 | RRF_SUBKEY_WOW6464KEY.0);
    // SAFETY: both names end with 0, and the buffer is as long as `len` says.
    let r = ok(unsafe { RegGetValueW(root, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), flags, None, Some(text.as_mut_ptr().cast()), Some(&mut len)) });
    match r {
        Ok(()) => !matches!(String::from_utf16_lossy(&text).trim_end_matches('\0').trim(), "" | "0"),
        Err(e) => !is(&e, ERROR_FILE_NOT_FOUND),
    }
}

/// Where the service keeps what it still has to lock, until the PC restarts. Not under its own entry: an update of Glide
/// removes that and makes it anew. Only administrators and SYSTEM may write there and in what is above it, and read it.
fn note_key() -> Result<HKEY, Error> {
    let (name, mut key) = (wide(r"SOFTWARE\Glide Secure\Again"), HKEY::default());
    let access = Access::new("D:P(A;;GA;;;SY)(A;;GA;;;BA)").map_err(|e| Error::new(E_FAIL, e))?;
    let access = (&access, access.attributes());
    // SAFETY: the name ends with 0, and name and access list outlive the call; a valid out pointer. The caller closes the key.
    ok(unsafe { RegCreateKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(name.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE, KEY_QUERY_VALUE | KEY_SET_VALUE, Some(&access.1), &mut key, None) }).map(|_| key)
}

pub fn keep_notes(notes: &BTreeMap<u32, u32>) -> Result<(), Error> {
    let key = note_key()?;
    let bytes: Vec<u8> = notes.iter().flat_map(|(s, n)| [s.to_le_bytes(), n.to_le_bytes()].concat()).collect();
    // SAFETY: an open key that is closed after its use.
    unsafe {
        let r = ok(RegSetValueExW(key, w!("Sessions"), None, REG_BINARY, Some(&bytes)));
        let _ = RegCloseKey(key);
        r
    }
}

/// Empty after a restart of the PC.
pub fn kept_notes() -> Result<BTreeMap<u32, u32>, Error> {
    let key = note_key()?;
    let (mut bytes, mut len) = ([0u8; 1024], 1024u32);
    // SAFETY: an open key that is closed after its use. The buffer is as long as `len` says.
    let r = unsafe {
        let r = ok(RegQueryValueExW(key, w!("Sessions"), None, None, Some(bytes.as_mut_ptr()), Some(&mut len)));
        let _ = RegCloseKey(key);
        r
    };
    match r {
        Err(e) if is(&e, ERROR_FILE_NOT_FOUND) => return Ok(BTreeMap::new()),
        r => r?,
    }
    let number = |b: &[u8]| u32::from_le_bytes(b.try_into().expect("four bytes"));
    Ok(bytes[..len as usize].chunks_exact(8).map(|c| (number(&c[..4]), number(&c[4..]))).collect())
}

/// `named`: the program and process that the helper sees in front.
pub fn facts(session: u32, named: Option<(Program, u32)>) -> Facts {
    let nothing = Facts { at_the_screen: at_the_screen(), active: false, remote: true, account: None, locked: None, programs: None, confirmed: None, clock: None, can_lock: false, saver_asks: true };
    // Another session is at the screen: nothing else is asked about this one.
    if nothing.at_the_screen != Some(session) {
        return nothing;
    }
    let Some(wts) = wts() else { return nothing };
    let info = info(&wts, session);
    let account = account(token(&wts, session), session);
    Facts {
        can_lock: account.as_deref().is_some_and(can_lock),
        saver_asks: account.as_deref().is_none_or(saver_asks),
        active: info.is_some_and(|i| i.SessionState == WTSActive),
        remote: ask::<u16>(&wts, session, WTSClientProtocolType) != Some(0),
        account,
        locked: info.and_then(locked),
        programs: programs(&wts, session),
        confirmed: named.filter(|(p, pid)| identify(*pid, session).is_some_and(|f| f.program == Some(*p))),
        clock: past_the_clock(),
        ..nothing
    }
}

/// How Windows lets somebody past the clock of the lock screen.
fn past_the_clock() -> Option<PastClock> {
    const SYSTEM: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
    let number = |key, name| match value(key, name) {
        Ok(None) => Some(None),
        Ok(Some((_, n))) => n.map(Some),
        Err(_) => None,
    };
    // "Do not require CTRL+ALT+DEL": the policy, then what the PC's own setting says. Without either, a key is enough.
    let free = match number(SYSTEM, "DisableCAD")? {
        None => number(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon", "DisableCAD")?,
        n => n,
    };
    if free != Some(0) {
        return Some(PastClock::AnyKey);
    }
    // "Disable or enable software Secure Attention Sequence": 1 and 3 allow services.
    Some(match number(SYSTEM, "SoftwareSASGeneration")? {
        Some(1 | 3) => PastClock::Attention,
        _ => PastClock::AtThePc,
    })
}

fn policy_value(name: &str) -> Result<Option<(REG_VALUE_TYPE, Option<u32>)>, Error> {
    value(r"SOFTWARE\Policies\Glide", name)
}

/// A value of the PC's in the registry: its type and, if it is a number, that.
fn value(key: &str, name: &str) -> Result<Option<(REG_VALUE_TYPE, Option<u32>)>, Error> {
    value_in(HKEY_LOCAL_MACHINE, key, name)
}

fn value_in(root: HKEY, key: &str, name: &str) -> Result<Option<(REG_VALUE_TYPE, Option<u32>)>, Error> {
    let (key, name) = (wide(key), wide(name));
    let (mut kind, mut value, mut len) = (REG_VALUE_TYPE::default(), 0u32, 4u32);
    let flags = REG_ROUTINE_FLAGS(RRF_RT_ANY.0 | RRF_NOEXPAND.0 | RRF_SUBKEY_WOW6464KEY.0);
    let r = |data: Option<*mut c_void>, kind: &mut REG_VALUE_TYPE, len: &mut u32| {
        // SAFETY: both names end with 0; `data` is four bytes, as `len` says, or nothing.
        ok(unsafe { RegGetValueW(root, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), flags, Some(kind), data, Some(len)) })
    };
    match r(None, &mut kind, &mut len) {
        Err(e) if is(&e, ERROR_FILE_NOT_FOUND) => return Ok(None),
        r => r?,
    }
    if kind != REG_DWORD {
        return Ok(Some((kind, None)));
    }
    len = 4;
    r(Some((&raw mut value).cast()), &mut kind, &mut len)?;
    Ok(Some((kind, (kind == REG_DWORD && len == 4).then_some(value))))
}

/// The machine policy now. What can't be read forbids.
pub fn policy() -> Policy {
    Policy {
        secure_screens: match policy_value("SecureScreens") {
            Ok(None) => None,
            Ok(Some((_, value))) => Some(value.unwrap_or(0)),
            Err(_) => Some(0),
        },
        managed: !matches!(policy_value("CloudURL"), Ok(None)),
    }
}

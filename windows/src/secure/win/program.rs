//! Whose window it is: Windows' own program, by its file in System32 and its account, never by a name alone.
//! Service and helper both ask here, each for itself.

use super::io::{who, Handle};
use super::SYSTEM_SID;
use crate::secure::helper::Program;
use windows::core::PWSTR;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::Security::TOKEN_QUERY;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

/// A running program. While this exists, Windows doesn't give its number to another one.
pub struct Found {
    _process: Handle,
    pub began: u64,
    /// None: any other program than the three that matter.
    pub program: Option<Program>,
}

/// None: there is no such process, or it can't be opened.
pub fn identify(pid: u32, session: u32) -> Option<Found> {
    // SAFETY: a plain open; `Handle` closes it.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map(Handle).ok()?;
    let (mut began, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [exit, kernel, user] = &mut other;
    // SAFETY: valid out pointers.
    unsafe { GetProcessTimes(process.0, &mut began, exit, kernel, user) }.ok()?;
    let program = path(&process).and_then(|p| known(&p)).filter(|_| runs_as_system(&process, session));
    Some(Found { _process: process, began: u64::from(began.dwHighDateTime) << 32 | u64::from(began.dwLowDateTime), program })
}

fn path(process: &Handle) -> Option<String> {
    let (mut buf, mut len) = ([0u16; 1024], 1024u32);
    // SAFETY: the buffer has the length that is passed.
    unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    buf.get(..len as usize).map(String::from_utf16_lossy)
}

fn known(path: &str) -> Option<Program> {
    let mut buf = [0u16; 260];
    // SAFETY: the length goes with the buffer.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let folder = String::from_utf16_lossy(buf.get(..n).filter(|d| !d.is_empty())?);
    let (own, file) = path.rsplit_once('\\')?;
    if !own.eq_ignore_ascii_case(&folder) {
        return None;
    }
    [("consent.exe", Program::Prompt), ("LogonUI.exe", Program::Lock), ("Utilman.exe", Program::AccessibilityMenu)].into_iter().find(|(n, _)| n.eq_ignore_ascii_case(file)).map(|(_, p)| p)
}

fn runs_as_system(process: &Handle, session: u32) -> bool {
    let mut token = HANDLE::default();
    // SAFETY: a valid out pointer; `Handle` closes the token.
    let opened = unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) }.map(|_| Handle(token));
    opened.is_ok_and(|t| who(&t).is_ok_and(|(sid, s)| sid == SYSTEM_SID && s == session))
}

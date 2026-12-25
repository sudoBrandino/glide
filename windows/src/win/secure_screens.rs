//! Administrator prompts and the lock screen in Settings → This computer. **Unreleased**, as `crate::secure`.
//! It asks on threads of its own, because the answers can take seconds, and the window looks at what is there.

use crate::secure::settings::{key, said, shown, End, State};
use crate::secure::win::settings as ask;
use crate::ui::settings::Secure;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HWND};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Shared {
    /// None: not known yet.
    state: Option<Result<State, String>>,
    looked: Option<Instant>,
    looking: bool,
    /// Windows' question or the set-up window is open.
    open: bool,
    /// For the person, and whether it is a problem.
    note: Option<(String, bool)>,
}

#[derive(Default, Clone)]
pub struct SecureScreens(Arc<Mutex<Shared>>);

impl SecureScreens {
    fn with<T>(&self, what: impl FnOnce(&mut Shared) -> T) -> T {
        what(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn facts(&self) -> Option<Secure> {
        self.with(|s| shown(s.state.as_ref()?, s.open))
    }

    /// Looks again now and then. What there is to say since the last time.
    pub fn poll(&self) -> Option<(String, bool)> {
        let look = self.with(|s| {
            let now = !s.looking && s.looked.is_none_or(|t| t.elapsed() >= EVERY);
            s.looking |= now;
            now
        });
        if look {
            let me = self.clone();
            std::thread::spawn(move || me.look());
        }
        self.with(|s| s.note.take())
    }

    fn look(&self) {
        let new = ask::state();
        self.with(|s| {
            if let (Err(e), false) = (&new, matches!(s.state, Some(Err(_)))) {
                crate::viewer_log!("administrator prompts and lock screen: {e}");
            }
            (s.state, s.looked, s.looking) = (Some(new), Some(Instant::now()), false);
        });
    }

    pub fn remove(&self, row: &str) {
        let Some(k) = key(row) else { return };
        let me = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = ask::remove(k) {
                crate::viewer_log!("administrator prompts and lock screen: remove: {e}");
                me.with(|s| s.note = Some(("This computer couldn\u{2019}t be removed, so it is still allowed. Try again, or restart this PC.".into(), true)));
            }
            me.look();
        });
    }

    /// Windows asks for an administrator, and then the set-up window opens on a desktop of its own.
    pub fn set_up(&self, owner: HWND) {
        if self.with(|s| std::mem::replace(&mut s.open, true)) {
            return;
        }
        let (me, owner) = (self.clone(), owner.0 as isize);
        std::thread::spawn(move || {
            let end = run(HWND(owner as *mut _)).unwrap_or_else(|e| {
                crate::viewer_log!("administrator prompts and lock screen: set-up: {e}");
                End::Failed
            });
            me.look();
            me.with(|s| {
                s.open = false;
                s.note = said(end);
            });
        });
    }
}

/// Until that window is closed.
fn run(owner: HWND) -> Result<End, String> {
    let program = ask::program()?;
    let (file, folder) = (HSTRING::from(program.as_path()), HSTRING::from(program.parent().unwrap_or(&program)));
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: owner,
        lpVerb: w!("runas"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: w!("--setup"),
        lpDirectory: windows::core::PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: a valid structure whose strings outlive the call, and the handle is closed after its use.
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut i) {
            return if e.code() == ERROR_CANCELLED.to_hresult() { Ok(End::Refused) } else { Err(e.to_string()) };
        }
        if i.hProcess.is_invalid() {
            return Err("Windows gives no process".into());
        }
        let mut code = 0;
        WaitForSingleObject(i.hProcess, INFINITE);
        let known = GetExitCodeProcess(i.hProcess, &mut code);
        let _ = CloseHandle(i.hProcess);
        known.map(|()| ask::ended(code)).map_err(|e| e.to_string())
    }
}

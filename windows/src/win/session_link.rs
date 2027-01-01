//! A viewer session's side of the app pipe (`win::pipe`, messages in `crate::ipc`): the session
//! (`Glide.exe --session <id>`) tells the app which computer it shows, so Connect on that computer
//! brings this window forward (`focus`) instead of opening a second one, and the window's
//! Computers… / This computer… open the app (`open_app`).
//!
//! The link reconnects by itself while the app isn't running or restarts. Without an app, those
//! menu items start one.

use crate::ipc::{Msg, Role, SessionState};
use crate::win::pipe::{self, Conn};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, PostMessageW};

static CONN: Mutex<Option<Arc<Conn>>> = Mutex::new(None);
/// What this session is doing, and whether the app wants to know.
static STATE: Mutex<(SessionState, bool)> = Mutex::new((SessionState::Connecting, false));
static STARTED: OnceLock<()> = OnceLock::new();

fn conn() -> Option<Arc<Conn>> {
    CONN.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|c| !c.is_closed())
}

/// The session is doing `now`. Cheap: call it as often as you like.
pub fn report(now: SessionState) {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if std::mem::replace(&mut st.0, now) != now && st.1 {
        if let Some(c) = conn() {
            let _ = c.send(&Msg::SessionState { state: now });
        }
    }
}

/// Starts the link for saved computer `id`; `focus_msg` is posted to `hwnd` when the app asks
/// for this window, `end_msg` when it ends the session.
pub fn start(id: String, hwnd: isize, focus_msg: u32, end_msg: u32) {
    if STARTED.set(()).is_err() || !crate::ipc::id_ok(&id) {
        return;
    }
    let spawned = std::thread::Builder::new().name("glide-session-link".into()).spawn(move || loop {
        if let Ok(c) = pipe::connect(2000) {
            let hello = Msg::Hello { v: crate::ipc::VERSION, role: Role::Session, pid: std::process::id(), id: Some(id.clone()), version: env!("CARGO_PKG_VERSION").into() };
            if c.send(&hello).is_ok() {
                *CONN.lock().unwrap_or_else(|e| e.into_inner()) = Some(c.clone());
                let mut subscription = None;
                let r = c.read_loop(|m| match m {
                    Msg::WatchIdentities {} if subscription.is_none() => {
                        let pipe = c.clone();
                        subscription = crate::identity_details::subscribe(crate::own_key::Role::Viewer, move |msg| pipe.send(&msg).is_ok());
                    }
                    Msg::Focus { .. } => unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), focus_msg, WPARAM(0), LPARAM(0));
                    },
                    Msg::Follow {} => {
                        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
                        st.1 = true;
                        let _ = c.send(&Msg::SessionState { state: st.0 });
                    }
                    // Cancel in the app's list: as if all its windows were closed.
                    Msg::Quit {} => unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), end_msg, WPARAM(0), LPARAM(0));
                    },
                    other => crate::viewer_log!("app link: ignored {other:?}"),
                });
                if let Err(e) = r {
                    crate::viewer_log!("app link: {e}");
                }
                *CONN.lock().unwrap_or_else(|e| e.into_inner()) = None;
                STATE.lock().unwrap_or_else(|e| e.into_inner()).1 = false;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    });
    if let Err(e) = spawned {
        crate::viewer_log!("app link: {e}");
    }
}

/// Opens the Glide app's main window (or, `this_computer`, Settings → This computer): through
/// the running app, else by starting it.
pub fn open_app(this_computer: bool) -> Result<(), String> {
    if let Some(c) = conn() {
        unsafe {
            let _ = AllowSetForegroundWindow(c.peer_pid);
        }
        if c.send(&Msg::OpenApp { this_computer }).is_ok() {
            return Ok(());
        }
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let args: Vec<String> = if this_computer { vec![crate::app_args::THIS_COMPUTER_FLAG.into()] } else { Vec::new() };
    super::setup::spawn_args(&exe, &args)
}

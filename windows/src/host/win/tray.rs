//! The host's notification-area icon (own hidden window and message loop on a dedicated thread):
//! right click → "Pair New Mac…" (the label the Mac viewer tells users to look for), "Paired
//! Macs" ▸ name ▸ Remove…, "Open config file", "Quit Glide Host". Left click opens the menu too.
//!
//! No timer: the menu is built when it opens, and the managed-session tooltip is refreshed when
//! the cloud agent reports a session change (`refresh`, from `HostUi::session_changed`).
//! Modal loops (the menu, "Remove …?", ShellExecute) dispatch our messages re-entrantly, so the
//! state is never borrowed across them, and handlers use `try_borrow*` (a refresh that finds the
//! state busy is redone afterwards).

use crate::host::log;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// What the menu does; called on the tray thread.
pub struct TrayActions {
    pub port: u16,
    pub local_address: String,
    pub lan_allowed: Box<dyn Fn() -> bool + Send>,
    pub listening: Box<dyn Fn() -> bool + Send>,
    pub show_setup: bool,
    pub custom_start: bool,
    /// Opens the pairing window.
    pub pair: Box<dyn Fn() + Send>,
    /// Closes it ("Stop Pairing"); a pairing in progress stops too.
    pub stop_pairing: Box<dyn Fn() + Send>,
    /// Seconds left in the pairing window (None = closed).
    pub pairing_left: Box<dyn Fn() -> Option<u64> + Send>,
    /// (name, fingerprint, key hex) of each paired Mac.
    pub paired: Box<dyn Fn() -> Vec<(String, String, String)> + Send>,
    /// Unpair by key hex.
    pub unpair: Box<dyn Fn(&str) + Send>,
    pub config_path: std::path::PathBuf,
    pub quit: Box<dyn Fn() + Send>,
    /// The organization's pairing setting allows "Pair New Mac…" (managed mode).
    pub pairing_allowed: Box<dyn Fn() -> bool + Send>,
    /// Managed mode status line ("Managed by Acme (Glide Cloud)"); None = not managed.
    pub cloud_status: Box<dyn Fn() -> Option<String> + Send>,
    /// The managed session's indicator ("Ada (ada@example.com) is connected"), if one runs.
    pub cloud_session: Box<dyn Fn() -> Option<String> + Send>,
    /// End the managed session.
    pub end_session: Box<dyn Fn() + Send>,
    /// This PC's Tailscale address (MagicDNS / IP) when running and LAN is allowed; None otherwise.
    pub tailscale_address: Box<dyn Fn() -> Option<String> + Send>,
}

const WM_TRAY: u32 = WM_APP + 1;
/// Posted by `refresh`: recompute the tooltip.
const WM_REFRESH: u32 = WM_APP + 2;
const ID_SETUP: usize = 6;
const ID_PAIR: usize = 1;
const ID_CONFIG: usize = 2;
const ID_QUIT: usize = 3;
const ID_END_SESSION: usize = 4;
const ID_STOP_PAIRING: usize = 5;
const DEFAULT_TIP: &str = "Glide Host — this PC can be controlled from a paired Mac";
const ID_UNPAIR_BASE: usize = 100;

struct State {
    actions: Rc<TrayActions>,
    keys: Vec<(String, String)>,
    icon: HICON,
    tip: String,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// The tray window (0 = not created yet), for `refresh` from other threads.
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
/// A tooltip refresh found the state busy (inside a modal loop): redo it afterwards.
static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);

/// Recomputes the tray tooltip (managed session started or ended). Any thread; returns at once.
pub fn refresh() {
    let h = TRAY_HWND.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut std::ffi::c_void)), WM_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copies `s` into a fixed UTF-16 field, cut on a character boundary (never half a surrogate
/// pair) with "…" when it doesn't fit.
fn wcopy(dst: &mut [u16], s: &str) {
    let n = dst.len() - 1;
    let all: Vec<u16> = s.encode_utf16().collect();
    let mut i = 0;
    if all.len() <= n {
        dst[..all.len()].copy_from_slice(&all);
        i = all.len();
    } else {
        let mut buf = [0u16; 2];
        for c in s.chars() {
            let u = c.encode_utf16(&mut buf);
            if i + u.len() > n - 1 {
                break;
            }
            dst[i..i + u.len()].copy_from_slice(u);
            i += u.len();
        }
        dst[i] = 0x2026;
        i += 1;
    }
    dst[i] = 0;
}

fn icon_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    icon_data_tip(hwnd, icon, DEFAULT_TIP)
}

fn icon_data_tip(hwnd: HWND, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut d = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    wcopy(&mut d.szTip, tip);
    d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    d
}

/// Starts the tray thread. Returns at once; failures are logged (the console still works).
pub fn start(actions: TrayActions) {
    std::thread::spawn(move || unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let class = w!("GlideHostTray");
        let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("Glide Host"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(hinst.into()), None)
        {
            Ok(h) => h,
            Err(e) => {
                log(&format!("tray: no window ({e}); use the console commands"));
                return;
            }
        };
        let size = GetSystemMetrics(SM_CXSMICON);
        let icon = crate::win::prompt::app_icon(size).or_else(|| LoadIconW(None, IDI_APPLICATION).ok()).unwrap_or_default();
        let show_setup = actions.show_setup;
        if !show_setup && (actions.lan_allowed)() && (actions.listening)() {
            crate::win::setup::host::check_at_startup(actions.port);
        }
        STATE.with(|s| *s.borrow_mut() = Some(State { actions: Rc::new(actions), keys: Vec::new(), icon, tip: DEFAULT_TIP.into() }));
        let d = icon_data(hwnd, icon);
        if Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
        } else {
            log("tray: couldn't add the notification icon (no shell?); use the console commands");
        }
        TRAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        // A managed session may have started before the tray existed.
        update_tip(hwnd);
        if show_setup {
            let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(ID_SETUP), LPARAM(0));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

fn taskbar_created() -> u32 {
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lp.0 & 0xFFFF) as u32;
            if matches!(ev, WM_CONTEXTMENU | WM_RBUTTONUP | WM_LBUTTONUP) || ev == NIN_SELECT || ev == NIN_SELECT | 1 {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_REFRESH => {
            update_tip(hwnd);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wp.0 & 0xFFFF;
            // Copy what's needed and let go of the state: the actions, MessageBoxW and
            // ShellExecuteW below may run modal loops that dispatch messages back to us.
            let Some((actions, keys)) = STATE.with(|s| s.try_borrow().ok().and_then(|s| s.as_ref().map(|st| (st.actions.clone(), st.keys.clone()))))
            else {
                return LRESULT(0);
            };
            match id {
                ID_END_SESSION => (actions.end_session)(),
                ID_SETUP => crate::win::setup::host::show_setup(hwnd, actions),
                ID_PAIR => {
                    (actions.pair)();
                    crate::win::setup::host::show_setup(hwnd, actions);
                }
                ID_STOP_PAIRING => (actions.stop_pairing)(),
                ID_CONFIG => {
                    let p = wide(&format!("\"{}\"", actions.config_path.display()));
                    ShellExecuteW(None, w!("open"), w!("notepad.exe"), PCWSTR(p.as_ptr()), None, SW_SHOWNORMAL);
                }
                ID_QUIT => (actions.quit)(),
                n if n >= ID_UNPAIR_BASE => {
                    if let Some((name, key)) = keys.get(n - ID_UNPAIR_BASE) {
                        let text =
                            wide(&format!("Remove “{name}”? That Mac will have to pair again to control this PC, and its session (if any) ends."));
                        if MessageBoxW(Some(hwnd), PCWSTR(text.as_ptr()), w!("Glide Host"), MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2) == IDOK {
                            (actions.unpair)(key);
                        }
                    }
                }
                _ => {}
            }
            redo_pending_refresh(hwnd);
            LRESULT(0)
        }
        m if m == taskbar_created() && m != 0 => {
            // Explorer restarted: add the icon again.
            if let Some(icon) = icon_of() {
                let _ = Shell_NotifyIconW(NIM_ADD, &icon_data(hwnd, icon));
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            TRAY_HWND.store(0, Ordering::SeqCst);
            if let Some(icon) = icon_of() {
                let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd, icon));
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn icon_of() -> Option<HICON> {
    STATE.with(|s| s.try_borrow().ok().and_then(|s| s.as_ref().map(|st| st.icon)))
}

/// Shows the managed session indicator ("Glide Host — NAME (email) is connected") in the tooltip,
/// and says it once in a notification when it appears.
unsafe fn update_tip(hwnd: HWND) {
    let Some(actions) = STATE.with(|s| s.try_borrow().ok().and_then(|s| s.as_ref().map(|st| st.actions.clone()))) else {
        REFRESH_PENDING.store(true, Ordering::SeqCst);
        return;
    };
    let tip = match (actions.cloud_session)() {
        Some(label) => format!("Glide Host — {label}"),
        None => DEFAULT_TIP.to_string(),
    };
    let changed = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => s.as_mut().and_then(|st| {
            (st.tip != tip).then(|| {
                st.tip = tip.clone();
                st.icon
            })
        }),
        Err(_) => {
            REFRESH_PENDING.store(true, Ordering::SeqCst);
            None
        }
    });
    if let Some(icon) = changed {
        let mut d = icon_data_tip(hwnd, icon, &tip);
        if tip != DEFAULT_TIP {
            d.uFlags |= NIF_INFO;
            wcopy(&mut d.szInfoTitle, "Glide Host");
            wcopy(&mut d.szInfo, &format!("{} — you can end the session from this icon.", tip.trim_start_matches("Glide Host — ")));
        }
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

/// After a modal loop: redo a tooltip refresh that found the state busy.
unsafe fn redo_pending_refresh(hwnd: HWND) {
    if REFRESH_PENDING.swap(false, Ordering::SeqCst) {
        let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(0), LPARAM(0));
    }
}

unsafe fn show_menu(hwnd: HWND) {
    let Ok(m) = CreatePopupMenu() else { return };
    let add = |menu: HMENU, id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
        let t = wide(text);
        let _ = AppendMenuW(menu, MF_STRING | flags, id, PCWSTR(t.as_ptr()));
    };
    // Built under a short borrow (the callbacks don't pump messages); TrackPopupMenu's modal loop
    // runs after it is released.
    let built = STATE.with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return false };
        let Some(st) = s.as_mut() else { return false };
        if let Some(status) = (st.actions.cloud_status)() {
            add(m, 0, &status.replace('&', "&&"), MF_GRAYED);
            if let Some(label) = (st.actions.cloud_session)() {
                add(m, 0, &label.replace('&', "&&"), MF_GRAYED);
                add(m, ID_END_SESSION, "End session", MF_ENABLED);
            }
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        }
        if let Some(ts) = (st.actions.tailscale_address)() {
            add(m, 0, &format!("Tailscale: {}", ts.replace('&', "&&")), MF_GRAYED);
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        }
        let needs_setup = (st.actions.lan_allowed)() && crate::win::setup::host::firewall_attention();
        add(m, ID_SETUP, if needs_setup { "Set up Glide Host… (check firewall)" } else { "Set up Glide Host…" }, MF_ENABLED);
        if !(st.actions.pairing_allowed)() {
            add(m, ID_PAIR, "Pair New Mac… (turned off by your organization)", MF_GRAYED);
        } else {
            match (st.actions.pairing_left)() {
                Some(left) => {
                    add(m, ID_PAIR, &format!("Pair New Mac… (open, {}:{:02} left)", left / 60, left % 60), MF_ENABLED);
                    add(m, ID_STOP_PAIRING, "Stop Pairing", MF_ENABLED);
                }
                None => add(m, ID_PAIR, "Pair New Mac…", MF_ENABLED),
            }
        }
        let paired = (st.actions.paired)();
        st.keys = paired.iter().map(|(n, _, k)| (n.clone(), k.clone())).collect();
        if let Ok(sub) = CreatePopupMenu() {
            if paired.is_empty() {
                add(sub, 0, "(none)", MF_GRAYED);
            }
            for (i, (name, fp, _)) in paired.iter().enumerate() {
                add(sub, ID_UNPAIR_BASE + i, &format!("Remove “{}” ({fp})…", name.replace('&', "&&")), MF_ENABLED);
            }
            let t = wide("Paired Macs");
            let _ = AppendMenuW(m, MF_POPUP, sub.0 as usize, PCWSTR(t.as_ptr()));
        }
        add(m, ID_CONFIG, "Open config file", MF_ENABLED);
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        add(m, 0, &format!("Glide Host {}", env!("CARGO_PKG_VERSION")), MF_GRAYED);
        add(m, ID_QUIT, "Quit Glide Host", MF_ENABLED);
        true
    });
    if !built {
        let _ = DestroyMenu(m);
        return;
    }
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    // Required so the menu closes when clicking elsewhere (KB135788).
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(m, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(m);
    redo_pending_refresh(hwnd);
}

/// The viewer can bring an existing host to the foreground without starting a second listener.
pub fn request_setup() -> bool {
    unsafe {
        let Ok(h) = FindWindowW(w!("GlideHostTray"), w!("Glide Host")) else { return false };
        PostMessageW(Some(h), WM_COMMAND, WPARAM(ID_SETUP), LPARAM(0)).is_ok()
    }
}

//! Settings → This computer (`IDD_THIS_PC` in res/glide.rc), in the Glide app:
//!
//! - **Allow this computer to be controlled**: starts / stops the host agent and the sign-in
//!   entry (`glide_app::set_allow`). Greyed out when the AllowControl policy sets it.
//! - The agent's status: listening address, Tailscale, a managed session.
//! - **Paired devices** (host.json, read directly) with **Remove**, and **Pair New Mac…** (the
//!   agent's two-minute pairing window, with its countdown).
//! - **Windows Firewall**: a read-only check of Glide.exe's rules (the agent's port, reverse
//!   connect's while a saved computer uses it, the old programs' leftovers) and **Repair**: one
//!   UAC prompt (`Glide.exe --repair-firewall`, see `win::firewall`).
//! - **Open Glide when I sign in** (config `open_at_signin`).
//!
//! One window at a time, on the app's UI thread; it polls the app's state twice a second.

use super::glide_app as app;
use crate::firewall::AppCheck;
use crate::win::firewall::{self as fw, EXIT_OK, EXIT_REFUSED};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{CheckDlgButton, IsDlgButtonChecked, BCM_SETSHIELD, BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

const IDD_THIS_PC: usize = 108;
const ALLOW: i32 = 1801;
const STATUS: i32 = 1802;
const PAIRED: i32 = 1803;
const REMOVE: i32 = 1804;
const PAIRING: i32 = 1805;
const PAIR: i32 = 1806;
const RULES: i32 = 1807;
const REFRESH: i32 = 1808;
const REPAIR: i32 = 1809;
const SIGNIN: i32 = 1810;
const SIGNIN_NOTE: i32 = 1811;
const TIMER: usize = 1;

/// The repair's exit code, the check, the agent's port and reverse connect's (when used).
type Checked = (Option<Option<i32>>, Option<AppCheck>, u16, Option<u16>);

struct Dialog {
    exe: PathBuf,
    /// The repair's exit code (None: no repair, or it didn't finish), the check after it, and the
    /// ports it checked.
    pending: RefCell<Option<mpsc::Receiver<Checked>>>,
    repairable: Cell<bool>,
    window: Cell<HWND>,
    /// The paired devices shown (host.json), to refresh the list only when it changes.
    shown: RefCell<Vec<crate::host::trust::PairedViewer>>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Rc<Dialog>>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn message(owner: Option<HWND>, text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    unsafe { MessageBoxW(owner, PCWSTR(t.as_ptr()), w!("Glide"), flags) }
}

unsafe fn set_text(h: HWND, id: i32, s: &str) {
    let _ = SetDlgItemTextW(h, id, PCWSTR(wide(s).as_ptr()));
}

unsafe fn enable(h: HWND, id: i32, on: bool) {
    if let Ok(c) = GetDlgItem(Some(h), id) {
        let _ = EnableWindow(c, on);
    }
}

unsafe fn check(h: HWND, id: i32, on: bool) {
    let _ = CheckDlgButton(h, id, if on { BST_CHECKED } else { BST_UNCHECKED });
}

unsafe fn checked(h: HWND, id: i32) -> bool {
    IsDlgButtonChecked(h, id) == BST_CHECKED.0
}

fn trust() -> Option<crate::host::trust::TrustStore> {
    let path = crate::host::trust::config_dir()?.join(crate::host::trust::CONFIG_FILE);
    Some(crate::host::trust::TrustStore::new(Some(path), Default::default()))
}

/// Bring the open window forward. False when none is open.
pub fn bring_forward() -> bool {
    let Some(d) = ACTIVE.with(|a| a.borrow().clone()) else { return false };
    unsafe {
        let h = d.window.get();
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
    true
}

/// The app's state changed: update the open window now (it also polls).
pub fn refresh() {
    if let Some(d) = ACTIVE.with(|a| a.borrow().clone()).filter(|d| !d.window.get().is_invalid()) {
        unsafe { d.update(d.window.get()) };
    }
}

/// Shows the window (modal to `owner`); returns once it closes.
pub fn show(owner: Option<HWND>) {
    if bring_forward() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let dialog = Rc::new(Dialog { exe, pending: RefCell::new(None), repairable: Cell::new(false), window: Cell::default(), shown: RefCell::new(Vec::new()) });
    ACTIVE.with(|a| *a.borrow_mut() = Some(dialog));
    let result = unsafe { DialogBoxParamW(GetModuleHandleW(None).ok().map(Into::into), PCWSTR(IDD_THIS_PC as *const u16), owner, Some(dialog_proc), LPARAM(0)) };
    ACTIVE.with(|a| *a.borrow_mut() = None);
    if result == -1 {
        crate::viewer_log!("This computer window unavailable: {}", windows::core::Error::from_thread());
        message(owner, "Could not open Glide's This computer window.", MB_ICONERROR);
    }
}

/// "Listening on TCP 7421 · Tailscale: pc.tailnet.ts.net" and friends.
fn status_text(v: &app::View) -> String {
    let mut lines = Vec::new();
    if !v.allow {
        lines.push("Off. Your Macs can't see or control this PC.".to_string());
    } else if let Some(s) = &v.status {
        lines.push(if !s.lan_allowed {
            "Direct connections are turned off by your organization.".to_string()
        } else if s.listening.is_empty() {
            "Not listening. Check this PC's network or Tailscale connection.".to_string()
        } else if let Some(ts) = &s.tailscale {
            format!("Listening on TCP {}   •   Tailscale: {ts}", s.port)
        } else {
            format!("Listening on TCP {}   •   {}", s.port, s.local_address)
        });
        if let Some(c) = s.cloud_session.as_ref().or(s.cloud_status.as_ref()) {
            lines.push(c.clone());
        } else if !s.name.is_empty() {
            lines.push(format!("This PC: {}   •   key {}", s.name, s.key));
        }
    } else if let Some(n) = &v.agent_note {
        lines.push(n.clone());
    }
    // The details (and Repair) are in the Windows Firewall part below; the status has little room.
    if v.firewall.is_some() {
        lines.push("Windows Firewall keeps your Mac out: see Windows Firewall below.".into());
    }
    if v.forced {
        lines.push("Your organization sets whether this computer can be controlled.".into());
    }
    lines.join("\n")
}

fn pairing_text(v: &app::View, paired: usize) -> String {
    let Some(s) = v.status.as_ref().filter(|_| v.allow) else {
        return "Turn on “Allow this computer to be controlled” to pair a Mac.".into();
    };
    if !s.lan_allowed || !s.pairing_allowed {
        return "Pairing a new Mac is turned off by your organization.".into();
    }
    match s.pairing_left {
        Some(left) => format!("Open for {}:{:02}. On the Mac choose Control a Windows PC, select this PC, then type the code it shows here.", left / 60, left % 60),
        None if paired == 0 => "No Mac is paired yet. Choose Pair New Mac to allow pairing for two minutes.".into(),
        None => "Choose Pair New Mac to allow pairing for two minutes. Both screens must confirm the same code.".into(),
    }
}

fn paired_label(p: &crate::host::trust::PairedViewer) -> String {
    let day = p.paired.get(..10).unwrap_or(&p.paired);
    format!("{}   —   paired {day}   —   {}", p.name, p.fingerprint())
}

impl Dialog {
    unsafe fn scan(&self, h: HWND, repair: bool) {
        if self.pending.borrow().is_some() {
            return;
        }
        let (port, reverse) = app::firewall_ports();
        let proc = if repair {
            if !self.repairable.replace(false) {
                return;
            }
            let mut what = format!("inbound TCP port {port}");
            if let Some(r) = reverse {
                what.push_str(&format!(" (and {r} for reverse connect)"));
            }
            let prompt = format!(
                "Allow {what} for {} on Private and Domain networks?\n\nThis also removes the old Glide Viewer and Glide Host rules for this folder, and may disable a block created by a Windows Firewall prompt for this program. Only this change needs administrator approval.",
                self.exe.display()
            );
            if message(Some(h), &prompt, MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2) != IDOK {
                self.repairable.set(true);
                return;
            }
            let mut args = format!("{} --port {port}", fw::REPAIR_FLAG);
            if let Some(r) = reverse {
                args.push_str(&format!(" {} {r}", fw::REVERSE_PORT_FLAG));
            }
            match fw::elevate(h, &args) {
                Ok(p) => Some(p),
                Err(e) => {
                    set_text(h, RULES, e);
                    self.repairable.set(true);
                    return;
                }
            }
        } else {
            None
        };
        let exe = self.exe.clone();
        let (tx, rx) = mpsc::channel();
        self.pending.replace(Some(rx));
        self.repairable.set(false);
        set_text(h, RULES, if repair { "Updating Windows Firewall and checking again…" } else { "Checking Glide’s inbound rules…" });
        std::thread::spawn(move || {
            let repaired = proc.map(fw::Elevated::wait);
            let result = fw::app_check(&exe, port, reverse).ok();
            let _ = tx.send((repaired, result, port, reverse));
        });
    }

    unsafe fn update_paired(&self, h: HWND) {
        let list = trust().map(|t| t.list()).unwrap_or_default();
        if *self.shown.borrow() == list {
            return;
        }
        let lb = GetDlgItem(Some(h), PAIRED).unwrap_or_default();
        let keep = SendMessageW(lb, LB_GETCURSEL, None, None).0;
        SendMessageW(lb, LB_RESETCONTENT, None, None);
        for p in &list {
            let t = wide(&paired_label(p));
            SendMessageW(lb, LB_ADDSTRING, None, Some(LPARAM(t.as_ptr() as isize)));
        }
        if keep >= 0 && !list.is_empty() {
            SendMessageW(lb, LB_SETCURSEL, Some(WPARAM((keep as usize).min(list.len() - 1))), None);
        }
        *self.shown.borrow_mut() = list;
    }

    unsafe fn update(&self, h: HWND) {
        let v = app::view();
        check(h, ALLOW, v.allow);
        enable(h, ALLOW, !v.forced);
        set_text(h, STATUS, &status_text(&v));
        self.update_paired(h);
        let paired = self.shown.borrow().len();
        let lb = GetDlgItem(Some(h), PAIRED).unwrap_or_default();
        let sel = SendMessageW(lb, LB_GETCURSEL, None, None).0;
        enable(h, REMOVE, sel >= 0 && (sel as usize) < paired);
        set_text(h, PAIRING, &pairing_text(&v, paired));
        let open = v.status.as_ref().is_some_and(|s| s.pairing_left.is_some());
        let can_pair = v.allow && v.status.as_ref().is_some_and(|s| s.lan_allowed && s.pairing_allowed && !s.listening.is_empty());
        set_text(h, PAIR, if open { "Stop pairing" } else { "&Pair New Mac…" });
        enable(h, PAIR, open || can_pair);

        let result = self.pending.borrow().as_ref().and_then(|rx| match rx.try_recv() {
            Ok(value) => Some(value),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some((None, None, 0, None)),
        });
        if let Some((repaired, result, port, reverse)) = result {
            self.pending.take();
            // The app's note (status line, tray) follows what this window found.
            if let Some(r) = result {
                app::note_firewall(r, port, reverse, false);
            }
            let reverse_port = reverse.unwrap_or(crate::protocol::DEFAULT_PORT);
            let refused = repaired == Some(Some(EXIT_REFUSED));
            self.repairable.set(!refused && result.is_some_and(AppCheck::can_repair));
            let text = match result {
                None => "Could not check Windows Firewall. Check again or ask your administrator.".into(),
                Some(r) if refused && !r.ok() => "A custom or managed firewall rule may block Glide, so Repair couldn't fix it. Ask your administrator to review it.".into(),
                Some(_) if repaired.is_some_and(|code| code != Some(EXIT_OK)) => "Repair did not finish successfully. Check again or ask your administrator.".into(),
                Some(r) => r.summary(reverse_port),
            };
            set_text(h, RULES, &text);
        }
        enable(h, REFRESH, self.pending.borrow().is_none());
        enable(h, REPAIR, self.repairable.get());

        check(h, SIGNIN, v.open_at_signin || v.machine_run);
        enable(h, SIGNIN, !v.machine_run);
        let note = if v.machine_run {
            "Your installer starts Glide for everyone at sign-in."
        } else if v.allow {
            "While this computer can be controlled, Glide always starts at sign-in, in the notification area."
        } else {
            ""
        };
        set_text(h, SIGNIN_NOTE, note);
    }

    unsafe fn remove(&self, h: HWND) {
        let lb = GetDlgItem(Some(h), PAIRED).unwrap_or_default();
        let sel = SendMessageW(lb, LB_GETCURSEL, None, None).0;
        let Some(p) = usize::try_from(sel).ok().and_then(|i| self.shown.borrow().get(i).cloned()) else { return };
        let text = format!("Remove “{}”?\n\nIt can't control this PC any more until it pairs again, and a session from it ends now.", p.name);
        if message(Some(h), &text, MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2) != IDOK {
            return;
        }
        match trust().map(|t| t.remove(&p.key)) {
            Some(Ok(_)) => crate::viewer_log!("removed the paired device {} ({})", p.name, p.fingerprint()),
            Some(Err(e)) => {
                message(Some(h), &format!("Glide couldn't remove it.\n\n{e}"), MB_ICONWARNING);
            }
            None => {}
        }
        self.shown.borrow_mut().clear();
        self.update(h);
    }
}

unsafe extern "system" fn dialog_proc(h: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> isize {
    let Some(d) = ACTIVE.with(|a| a.borrow().clone()) else { return 0 };
    match msg {
        WM_INITDIALOG => {
            d.window.set(h);
            if let Ok(b) = GetDlgItem(Some(h), REPAIR) {
                SendMessageW(b, BCM_SETSHIELD, Some(WPARAM(0)), Some(LPARAM(1)));
            }
            let _ = SetWindowTextW(h, w!("Glide — This computer"));
            d.scan(h, false);
            SetTimer(Some(h), TIMER, 500, None);
            let _ = SetForegroundWindow(h);
        }
        WM_COMMAND => {
            let code = ((wp.0 >> 16) & 0xffff) as u32;
            match (wp.0 & 0xffff) as i32 {
                ALLOW => {
                    let on = checked(h, ALLOW);
                    if let Err(e) = app::set_allow(on) {
                        message(Some(h), &e, MB_ICONWARNING);
                    } else if on {
                        // The rules matter now: check them again.
                        d.scan(h, false);
                    }
                }
                PAIRED if code == LBN_SELCHANGE => {}
                PAIRED => return 0,
                REMOVE => d.remove(h),
                REFRESH => d.scan(h, false),
                REPAIR => d.scan(h, true),
                PAIR => {
                    let open = app::view().status.is_some_and(|s| s.pairing_left.is_some());
                    app::pairing(!open);
                }
                SIGNIN => {
                    if let Err(e) = app::set_open_at_signin(checked(h, SIGNIN)) {
                        message(Some(h), &format!("Glide couldn't save this.\n\n{e}"), MB_ICONWARNING);
                    }
                }
                id if id == IDCANCEL.0 => {
                    let _ = KillTimer(Some(h), TIMER);
                    let _ = EndDialog(h, 0);
                    return 1;
                }
                _ => return 0,
            }
        }
        WM_TIMER => {}
        _ => return 0,
    }
    d.update(h);
    1
}

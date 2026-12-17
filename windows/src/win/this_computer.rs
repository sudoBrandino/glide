//! Settings → This computer (`IDD_THIS_PC` in res/glide.rc), in the Glide app:
//!
//! - **Allow this computer to be controlled**: starts / stops the host agent and the sign-in
//!   entry (`glide_app::set_allow`). Greyed out when the AllowControl policy sets it.
//! - The agent's status: listening address, Tailscale, a managed session, with **Copy address**
//!   and **Copy key** (this PC's key fingerprint) once the agent knows them.
//! - **Paired devices** (host.json, read directly): a Mac / Paired / Key table with **Remove**,
//!   and **Pair New Mac…** (the agent's two-minute pairing window, with its countdown).
//! - **Windows Firewall**: a read-only check of Glide.exe's rules (the agent's port, reverse
//!   connect's while a saved computer uses it, the old programs' leftovers) and **Repair**: one
//!   UAC prompt (`Glide.exe --repair-firewall`, see `win::firewall`). Not in the Microsoft Store
//!   package, whose manifest owns Glide's rule (`win::packaged`).
//! - **Open Glide when I sign in** (config `open_at_signin`; in the package, its startup task,
//!   which Windows may have turned off or an organization may set: `crate::packaged::signin_ui`).
//!
//! One window at a time, on the app's UI thread; it polls the app's state twice a second.

use super::glide_app as app;
use crate::firewall::AppCheck;
use crate::win::firewall::{self as fw, EXIT_OK, EXIT_REFUSED};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, DeleteObject, GetObjectW, HFONT, HGDIOBJ, LOGFONTW};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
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
const HEADING: i32 = 1812;
const COPY_ADDRESS: i32 = 1813;
const COPY_KEY: i32 = 1814;
const TIMER: usize = 1;
/// Puts the Copy buttons' labels back after "Copied".
const COPY_TIMER: usize = 2;
const COPY_ADDRESS_LABEL: &str = "Copy a&ddress";
const COPY_KEY_LABEL: &str = "Copy &key";
/// The paired devices table: title and share of the width (percent) of each column.
const PAIRED_COLUMNS: [(&str, i32); 3] = [("Mac", 42), ("Paired", 22), ("Key", 36)];

/// The repair's exit code (Err: it didn't start, and why), the check, the agent's port and
/// reverse connect's (when used).
type Checked = (Option<Result<Option<i32>, &'static str>>, Option<AppCheck>, u16, Option<u16>);

struct Dialog {
    exe: PathBuf,
    /// The repair's exit code (None: no repair, or it didn't finish), the check after it, and the
    /// ports it checked.
    pending: RefCell<Option<mpsc::Receiver<Checked>>>,
    repairable: Cell<bool>,
    window: Cell<HWND>,
    /// The paired devices shown (host.json), to refresh the list only when it changes. Each
    /// table item's lParam is its index here (-1: the "No Mac paired yet" placeholder).
    shown: RefCell<Vec<crate::host::trust::PairedViewer>>,
    /// Set while the table is rebuilt (its LVN_ITEMCHANGED storm is ignored).
    refreshing: Cell<bool>,
    /// The window's icons and heading font: the dialog owns them until it closes.
    icons: RefCell<Vec<HICON>>,
    heading: Cell<HFONT>,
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

unsafe fn item(h: HWND, id: i32) -> HWND {
    GetDlgItem(Some(h), id).unwrap_or_default()
}

unsafe fn send(w: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    SendMessageW(w, msg, Some(WPARAM(wp)), Some(LPARAM(lp))).0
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
    init_common_controls();
    let dialog = Rc::new(Dialog {
        exe,
        pending: RefCell::new(None),
        repairable: Cell::new(false),
        window: Cell::default(),
        shown: RefCell::new(Vec::new()),
        refreshing: Cell::new(false),
        icons: RefCell::new(Vec::new()),
        heading: Cell::default(),
    });
    ACTIVE.with(|a| *a.borrow_mut() = Some(dialog.clone()));
    let result = unsafe { DialogBoxParamW(GetModuleHandleW(None).ok().map(Into::into), PCWSTR(IDD_THIS_PC as *const u16), owner, Some(dialog_proc), LPARAM(0)) };
    ACTIVE.with(|a| *a.borrow_mut() = None);
    // The dialog and its controls are gone: free what it showed.
    unsafe {
        for i in dialog.icons.borrow_mut().drain(..) {
            let _ = DestroyIcon(i);
        }
        let font = dialog.heading.take();
        if !font.is_invalid() {
            let _ = DeleteObject(font.into());
        }
    }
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
        Some(left) => format!("Open for {}:{:02}. Open Glide on the Mac, select this PC, then type the code it shows here.", left / 60, left % 60),
        None if paired == 0 => "No Mac is paired yet. Choose Pair New Mac to allow pairing for two minutes.".into(),
        None => "Choose Pair New Mac to allow pairing for two minutes. Both screens must confirm the same code.".into(),
    }
}

/// A paired device's Mac, Paired (the day) and Key (fingerprint) cells.
fn paired_cells(p: &crate::host::trust::PairedViewer) -> [String; 3] {
    let day = p.paired.get(..10).unwrap_or(&p.paired);
    [p.name.clone(), day.to_string(), p.fingerprint()]
}

/// What a Mac can type to reach this PC ("pc.tailnet.ts.net:7421", "192.168.1.50:7421"), when
/// the agent listens and knows it. Tailscale first: it works away from home too.
fn copy_address(v: &app::View) -> Option<String> {
    let s = v.status.as_ref().filter(|s| v.allow && s.lan_allowed && !s.listening.is_empty())?;
    if let Some(ts) = &s.tailscale {
        // "pc.tailnet.ts.net:7421 (100.64.0.1)"
        let name = ts.split(" (").next().unwrap_or(ts).trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    // An IP address ("192.168.1.50"), or with an explicit bind the listening sockets
    // ("192.168.1.50:7421, [fe80::1%12]:7421"): the first one a Mac could reach, preferring a
    // routable address over a link-local one, whose Windows interface number means nothing there.
    use std::net::{IpAddr, SocketAddr};
    let link_local = |ip: IpAddr| match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.segments()[0] & 0xffc0 == 0xfe80,
    };
    let usable: Vec<SocketAddr> = s
        .local_address
        .split(',')
        .map(str::trim)
        .filter_map(|a| a.parse::<SocketAddr>().ok().or_else(|| a.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, s.port))))
        .filter(|a| !a.ip().is_unspecified() && !a.ip().is_loopback())
        .collect();
    let mut a = usable.iter().find(|a| !link_local(a.ip())).or(usable.first()).copied()?;
    if let SocketAddr::V6(v6) = &mut a {
        v6.set_scope_id(0);
    }
    Some(a.to_string())
}

/// This PC's key fingerprint, as the Mac shows it when they pair.
fn copy_key(v: &app::View) -> Option<String> {
    v.status.as_ref().filter(|_| v.allow).map(|s| s.key.trim().to_string()).filter(|k| !k.is_empty())
}

fn init_common_controls() {
    let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES };
    unsafe {
        let _ = InitCommonControlsEx(&icc);
    }
}

unsafe fn set_icons(h: HWND, d: &Dialog) {
    let dpi = GetDpiForWindow(h).max(96);
    let big = GetSystemMetricsForDpi(SM_CXICON, dpi);
    let small = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
    super::prompt::dialog_icons(h, big, small, &d.icons);
}

/// The heading in the dialog's font, a third larger and semibold (as the Computers window's).
unsafe fn set_heading_font(h: HWND, d: &Dialog) {
    let base = HGDIOBJ(send(h, WM_GETFONT, 0, 0) as *mut _);
    if base.is_invalid() {
        return;
    }
    let mut font = LOGFONTW::default();
    if GetObjectW(base, std::mem::size_of::<LOGFONTW>() as i32, Some(&mut font as *mut LOGFONTW as *mut _)) == 0 {
        return;
    }
    font.lfHeight = font.lfHeight * 4 / 3;
    font.lfWeight = 600;
    let heading = CreateFontIndirectW(&font);
    if heading.is_invalid() {
        return;
    }
    send(item(h, HEADING), WM_SETFONT, heading.0 as usize, 1);
    let old = d.heading.replace(heading);
    if !old.is_invalid() {
        let _ = DeleteObject(old.into());
    }
}

/// The paired devices table's columns, sized to its width (dialog units scale with the DPI).
unsafe fn setup_paired(h: HWND) {
    let lv = item(h, PAIRED);
    let _ = SetWindowTheme(lv, w!("Explorer"), None);
    let ex = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize;
    send(lv, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex);
    let mut rc = RECT::default();
    let _ = GetClientRect(lv, &mut rc);
    let dpi = GetDpiForWindow(h).max(96);
    let width = (rc.right - rc.left - GetSystemMetricsForDpi(SM_CXVSCROLL, dpi)).max(120);
    for (i, (title, pct)) in PAIRED_COLUMNS.iter().enumerate() {
        let mut t = wide(title);
        let col =
            LVCOLUMNW { mask: LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM | LVCF_FMT, fmt: LVCFMT_LEFT, cx: width * pct / 100, pszText: PWSTR(t.as_mut_ptr()), iSubItem: i as i32, ..Default::default() };
        send(lv, LVM_INSERTCOLUMNW, i, &col as *const LVCOLUMNW as isize);
    }
}

impl Dialog {
    unsafe fn scan(&self, h: HWND, repair: bool) {
        if self.pending.borrow().is_some() {
            return;
        }
        let (port, reverse) = app::firewall_ports();
        let repair_args = if repair {
            if super::packaged::is_packaged() {
                return;
            }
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
            Some(args)
        } else {
            None
        };
        let exe = self.exe.clone();
        let (tx, rx) = mpsc::channel();
        self.pending.replace(Some(rx));
        self.repairable.set(false);
        set_text(h, RULES, if repair { "Updating Windows Firewall and checking again…" } else { "Checking Glide’s inbound rules…" });
        let owner = h.0 as isize;
        std::thread::spawn(move || {
            // The elevated step writes no log of its own (`fw::repair_main`): what it found and
            // did shows in our checks before and after it, and what its exit code means.
            let log = |when: &str| {
                let checked = fw::app_check_rules(&exe, port, reverse);
                for line in crate::firewall::check_log(when, &checked, reverse.unwrap_or(crate::protocol::DEFAULT_PORT)) {
                    crate::viewer_log!("{line}");
                }
                checked.ok().map(|(c, _)| c)
            };
            let repaired = repair_args.map(|args| {
                log("before Repair");
                // This window owns the UAC prompt (closed meanwhile, the prompt just has no owner).
                let p = fw::elevate(HWND(owner as *mut _), &args)?;
                let code = p.wait();
                crate::viewer_log!("firewall repair (administrator step): {}", crate::firewall::repair_exit_text(code));
                Ok(code)
            });
            if let Some(Err(e)) = repaired {
                crate::viewer_log!("firewall repair: {e}");
                let _ = tx.send((repaired, None, port, reverse));
                return;
            }
            let result = if repaired.is_some() { log("after Repair") } else { fw::app_check(&exe, port, reverse).ok() };
            let _ = tx.send((repaired, result, port, reverse));
        });
    }

    /// The selected paired device's index in `shown` (None: nothing, or the placeholder).
    unsafe fn selected(&self, h: HWND) -> Option<usize> {
        let lv = item(h, PAIRED);
        let idx = send(lv, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
        if idx < 0 {
            return None;
        }
        let mut it = LVITEMW { mask: LVIF_PARAM, iItem: idx as i32, ..Default::default() };
        if send(lv, LVM_GETITEMW, 0, &mut it as *mut LVITEMW as isize) == 0 {
            return None;
        }
        usize::try_from(it.lParam.0).ok().filter(|i| *i < self.shown.borrow().len())
    }

    /// Rebuild the table when host.json changed, keeping the selected Mac selected.
    unsafe fn update_paired(&self, h: HWND) {
        let list = trust().map(|t| t.list()).unwrap_or_default();
        if *self.shown.borrow() == list && send(item(h, PAIRED), LVM_GETITEMCOUNT, 0, 0) > 0 {
            return;
        }
        let keep = self.selected(h).and_then(|i| self.shown.borrow().get(i).map(|p| p.key.clone()));
        let lv = item(h, PAIRED);
        self.refreshing.set(true);
        send(lv, LVM_DELETEALLITEMS, 0, 0);
        if list.is_empty() {
            let mut t = wide("No Mac paired yet");
            let it = LVITEMW { mask: LVIF_TEXT | LVIF_PARAM, pszText: PWSTR(t.as_mut_ptr()), lParam: LPARAM(-1), ..Default::default() };
            send(lv, LVM_INSERTITEMW, 0, &it as *const LVITEMW as isize);
        }
        for (i, p) in list.iter().enumerate() {
            let [name, day, key] = paired_cells(p);
            let mut t = wide(&name);
            let it = LVITEMW { mask: LVIF_TEXT | LVIF_PARAM, iItem: i as i32, pszText: PWSTR(t.as_mut_ptr()), lParam: LPARAM(i as isize), ..Default::default() };
            let idx = send(lv, LVM_INSERTITEMW, 0, &it as *const LVITEMW as isize);
            if idx < 0 {
                continue;
            }
            for (sub, text) in [(1, day), (2, key)] {
                let mut t = wide(&text);
                let si = LVITEMW { iSubItem: sub, pszText: PWSTR(t.as_mut_ptr()), ..Default::default() };
                send(lv, LVM_SETITEMTEXTW, idx as usize, &si as *const LVITEMW as isize);
            }
            if keep.as_deref() == Some(p.key.as_str()) {
                let st = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
                let it = LVITEMW { stateMask: st, state: st, ..Default::default() };
                send(lv, LVM_SETITEMSTATE, idx as usize, &it as *const LVITEMW as isize);
            }
        }
        *self.shown.borrow_mut() = list;
        self.refreshing.set(false);
    }

    /// Remove is for a selected paired Mac (not the placeholder).
    unsafe fn sync_remove(&self, h: HWND) {
        enable(h, REMOVE, self.selected(h).is_some());
    }

    unsafe fn update(&self, h: HWND) {
        let v = app::view();
        check(h, ALLOW, v.allow);
        enable(h, ALLOW, !v.forced);
        set_text(h, STATUS, &status_text(&v));
        enable(h, COPY_ADDRESS, copy_address(&v).is_some());
        enable(h, COPY_KEY, copy_key(&v).is_some());
        self.update_paired(h);
        let paired = self.shown.borrow().len();
        self.sync_remove(h);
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
        if let Some((Some(Err(e)), _, _, _)) = result {
            // The elevated step didn't start (UAC cancelled): nothing changed, Repair stays.
            self.pending.take();
            set_text(h, RULES, e);
            self.repairable.set(true);
        } else if let Some((repaired, result, port, reverse)) = result {
            let repaired = repaired.map(|r| r.unwrap_or(None));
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

        let ui = crate::packaged::signin_ui(v.open_at_signin, v.allow, v.machine_run, v.startup_state);
        check(h, SIGNIN, ui.checked);
        enable(h, SIGNIN, ui.enabled);
        set_text(h, SIGNIN_NOTE, &ui.note);
    }

    unsafe fn remove(&self, h: HWND) {
        let Some(p) = self.selected(h).and_then(|i| self.shown.borrow().get(i).cloned()) else { return };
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

    /// Copy the address or the key; the button says "Copied" for two seconds.
    unsafe fn copy(&self, h: HWND, id: i32) {
        let v = app::view();
        let Some(text) = (if id == COPY_ADDRESS { copy_address(&v) } else { copy_key(&v) }) else { return };
        let ok = super::settings::copy_text(h, &text);
        set_text(h, COPY_ADDRESS, COPY_ADDRESS_LABEL);
        set_text(h, COPY_KEY, COPY_KEY_LABEL);
        set_text(h, id, if ok { "Copied" } else { "Not copied" });
        SetTimer(Some(h), COPY_TIMER, 2000, None);
    }
}

unsafe extern "system" fn dialog_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    let Some(d) = ACTIVE.with(|a| a.borrow().clone()) else { return 0 };
    match msg {
        WM_INITDIALOG => {
            d.window.set(h);
            if let Ok(b) = GetDlgItem(Some(h), REPAIR) {
                SendMessageW(b, BCM_SETSHIELD, Some(WPARAM(0)), Some(LPARAM(1)));
            }
            let _ = SetWindowTextW(h, w!("Glide — This computer"));
            set_icons(h, &d);
            set_heading_font(h, &d);
            // Texts with characters this ASCII-only .rc can't hold.
            set_text(h, REMOVE, "&Remove…");
            set_text(h, REPAIR, "R&epair firewall…");
            if super::packaged::is_packaged() {
                let _ = ShowWindow(item(h, REPAIR), SW_HIDE);
            }
            setup_paired(h);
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
                REMOVE => d.remove(h),
                COPY_ADDRESS | COPY_KEY if code == BN_CLICKED => d.copy(h, (wp.0 & 0xffff) as i32),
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
                    let _ = KillTimer(Some(h), COPY_TIMER);
                    let _ = EndDialog(h, 0);
                    return 1;
                }
                _ => return 0,
            }
        }
        WM_NOTIFY => {
            let hdr = &*(lp.0 as *const NMHDR);
            if hdr.idFrom == PAIRED as usize && hdr.code == LVN_ITEMCHANGED && !d.refreshing.get() {
                let nm = &*(lp.0 as *const NMLISTVIEW);
                if (nm.uChanged.0 & LVIF_STATE.0) != 0 && ((nm.uNewState ^ nm.uOldState) & LVIS_SELECTED.0) != 0 {
                    d.sync_remove(h);
                }
            }
            return 0;
        }
        WM_TIMER if wp.0 == COPY_TIMER => {
            let _ = KillTimer(Some(h), COPY_TIMER);
            set_text(h, COPY_ADDRESS, COPY_ADDRESS_LABEL);
            set_text(h, COPY_KEY, COPY_KEY_LABEL);
            return 1;
        }
        WM_TIMER => {}
        _ => return 0,
    }
    d.update(h);
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::AgentStatus;

    fn view(status: AgentStatus) -> app::View {
        app::View { allow: true, forced: false, open_at_signin: false, machine_run: false, status: Some(status), agent_note: None, firewall: None, startup_state: None }
    }

    fn listening() -> AgentStatus {
        AgentStatus {
            port: 7421,
            lan_allowed: true,
            pairing_allowed: true,
            listening: vec!["0.0.0.0:7421".into()],
            local_address: "192.168.1.50".into(),
            name: "PC".into(),
            key: "ab12 cd34 ef56 7890".into(),
            ..Default::default()
        }
    }

    #[test]
    fn copy_address_prefers_tailscale_then_the_lan_address() {
        let mut s = listening();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("192.168.1.50:7421"));
        s.tailscale = Some("pc.tailnet.ts.net:7421 (100.64.0.1)".into());
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("pc.tailnet.ts.net:7421"));
        s.tailscale = None;
        s.local_address = "fe80::1".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("[fe80::1]:7421"));
        // A routable address wins over a link-local one; a link-local one loses its interface number.
        s.local_address = "[fe80::1%12]:7500, 169.254.3.4:7500, 192.168.1.5:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("192.168.1.5:7500"));
        s.local_address = "[fe80::1%12]:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("[fe80::1]:7500"));
        // Nothing a Mac could type: a name, "Tailscale only", not listening, LAN off, turned off.
        for local in ["PC", "Tailscale only", ""] {
            s.local_address = local.into();
            assert_eq!(copy_address(&view(s.clone())), None, "{local}");
        }
        let mut s = listening();
        s.listening.clear();
        assert_eq!(copy_address(&view(s)), None);
        let mut s = listening();
        s.lan_allowed = false;
        assert_eq!(copy_address(&view(s)), None);
        let mut v = view(listening());
        v.allow = false;
        assert_eq!(copy_address(&v), None);
    }

    #[test]
    fn copy_address_works_with_an_explicit_bind() {
        // the agent reports its bound sockets, with their own port
        let mut s = listening();
        s.local_address = "192.168.1.50:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("192.168.1.50:7500"));
        s.local_address = "192.168.1.50:7500, [fe80::1]:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("192.168.1.50:7500"));
        s.local_address = "[fd00::5]:7500, 10.0.0.2:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("[fd00::5]:7500"));
        // a wildcard or loopback bind isn't something a Mac can type: skip to the next, or none
        s.local_address = "0.0.0.0:7500, 10.0.0.2:7500".into();
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("10.0.0.2:7500"));
        for local in ["0.0.0.0:7500", "[::]:7500", "127.0.0.1:7500", "0.0.0.0", "::1"] {
            s.local_address = local.into();
            assert_eq!(copy_address(&view(s.clone())), None, "{local}");
        }
        // bound to more sockets than the status has room for: the list is cut (", …") and the
        // kept entries still work, the routable one preferred
        let many: Vec<std::net::SocketAddr> =
            (1..=40u16).map(|i| format!("[fe80::{i:x}%12]:7500").parse().unwrap()).chain(["10.0.0.2:7500".parse().unwrap()]).collect();
        s.local_address = crate::ipc::local_address_list(&many);
        assert!(s.local_address.ends_with(", …"), "{}", s.local_address);
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("[fe80::1]:7500"));
        // the host agent lists routable sockets first, so the cut keeps the one a Mac can reach
        let mut routable = many.clone();
        crate::ipc::reachable_first(&mut routable);
        s.local_address = crate::ipc::local_address_list(&routable);
        assert_eq!(copy_address(&view(s.clone())).as_deref(), Some("10.0.0.2:7500"));
    }

    #[test]
    fn copy_key_needs_a_known_key() {
        assert_eq!(copy_key(&view(listening())).as_deref(), Some("ab12 cd34 ef56 7890"));
        assert_eq!(copy_key(&view(AgentStatus { key: " ".into(), ..listening() })), None);
        let mut v = view(listening());
        v.allow = false;
        assert_eq!(copy_key(&v), None);
    }

    #[test]
    fn pairing_text_names_the_0_8_mac_app() {
        let s = AgentStatus { pairing_left: Some(95), ..listening() };
        let t = pairing_text(&view(s), 0);
        assert_eq!(t, "Open for 1:35. Open Glide on the Mac, select this PC, then type the code it shows here.");
        assert!(!t.contains("Control a Windows PC"));
    }

    #[test]
    fn paired_cells_are_name_day_and_fingerprint() {
        let p = crate::host::trust::PairedViewer { name: "Ada's Mac".into(), key: "00".repeat(32), paired: "2026-12-14T20:25:00Z".into() };
        let [name, day, key] = paired_cells(&p);
        assert_eq!((name.as_str(), day.as_str()), ("Ada's Mac", "2026-12-14"));
        assert_eq!(key, p.fingerprint());
        assert_eq!(key.len(), "0000 0000 0000 0000".len());
    }
}

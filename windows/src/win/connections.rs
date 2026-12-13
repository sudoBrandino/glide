//! Connections window: the saved Macs, with Connect, Add, Edit, Duplicate, Remove and Unpair.
//! The model and its rules live in `crate::connections`; this is the Win32 UI on top of it.
//!
//! Two homes:
//! - The Glide app's main window ([`app_window`], `win::glide_app`): computers saved and found on
//!   Tailscale. Connect opens (or brings forward) a viewer session process for the computer
//!   (`Glide.exe --session <id>`); the window stays open. Config changes are read from and merged
//!   into config.json directly (sessions write it too).
//! - A viewer session's own window (`--session org`, Glide Cloud): Connect switches that viewer to
//!   another computer, restarting it when the target changes (the session thread resolves its
//!   target once, at startup).
//!
//! - `IDD_CONNS` (res/glide.rc): a search box, a report list view (grouped by the connection's
//!   group when a named group is visible), the actions, and a status line about the
//!   selection. Connect is IDOK (Enter, double-click); Delete removes, F2 edits.
//! - `IDD_CONN_EDIT`: Add / Edit one connection (name, address + Test, group, accept incoming,
//!   favorite), validated with `logic::validate`.
//!
//! Anything that needs a restart (Connect, removing / unpairing / retargeting the active
//! connection) happens after `DialogBoxParamW` returns, never inside the modal loop.
//!
//! Test hook (`test-hooks` builds only, see `util::test_hook`): `GLIDE_CONNS_DUMP=x.bmp` saves a
//! capture of the window after ~0.5 s and closes it.

mod layout;

use crate::connections::{self as logic, Draft, Field, Row};
use std::cell::{Cell, RefCell};
use std::time::{Duration, SystemTime};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetSysColorBrush, InvalidateRect, SetBkMode, SetTextColor, COLOR_BTNFACE, HDC, TRANSPARENT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled, SetFocus, VK_DELETE, VK_F2};
use windows::Win32::UI::WindowsAndMessaging::*;

const IDD_CONNS: u16 = 104;
const IDC_CN_SEARCH: i32 = 1300;
const IDC_CN_LIST: i32 = 1301;
const IDC_CN_ADD: i32 = 1302;
const IDC_CN_EDIT: i32 = 1303;
const IDC_CN_DUPLICATE: i32 = 1304;
const IDC_CN_REMOVE: i32 = 1305;
const IDC_CN_UNPAIR: i32 = 1306;
const IDC_CN_STATUS: i32 = 1307;
/// Managed mode: Sign in… / Sign out of the organization.
const IDC_CN_ORG: i32 = 1308;
/// Managed mode: Connect (view only) to an organization host.
const IDC_CN_VIEWONLY: i32 = 1309;
const IDC_CN_FAVORITES: i32 = 1310;
const IDC_CN_CLEAR: i32 = 1311;
const IDC_CN_FAVORITE: i32 = 1312;
const IDC_CN_COUNT: i32 = 1313;
const IDC_CN_HEADING: i32 = 1315;
const IDC_CN_MORE: i32 = 1316;
const IDC_CN_EMPTY: i32 = 1317;
const IDC_CN_HINT: i32 = 1318;
const IDC_CN_DIVIDER: i32 = 1319;
const IDC_CN_SHARING: i32 = 1320;
const IDC_CN_REFRESH: i32 = 1321;
const WM_CN_LAYOUT: u32 = WM_APP + 4;
/// The organization's host list arrived (background refresh).
const WM_CN_ORG: u32 = WM_APP + 2;
/// Discovered Tailscale peers arrived (background refresh).
const WM_CN_TS: u32 = WM_APP + 3;

const IDD_CONN_EDIT: u16 = 105;
const IDC_CE_NAME: i32 = 1400;
const IDC_CE_ADDR: i32 = 1401;
const IDC_CE_TEST: i32 = 1402;
const IDC_CE_TEST_RESULT: i32 = 1403;
const IDC_CE_GROUP: i32 = 1404;
const IDC_CE_ACCEPT: i32 = 1405;
const IDC_CE_FAVORITE: i32 = 1406;
const IDC_CE_ERROR: i32 = 1407;
const IDC_CE_AUTO_OPEN: i32 = 1408;

/// Background → edit form: Box<(generation, Result<text, text>, address)> of a Test.
const WM_CE_TESTED: u32 = WM_APP + 1;
const HOOK_TIMER: usize = 1;

const TITLE: PCWSTR = w!("Glide — Connections");
const APP_TITLE: PCWSTR = w!("Glide");
const RESTART_NOTE: &str = "Glide will reconnect when you close this window.";
/// App mode: "This computer…" (the main window's way to Settings → This computer).
const IDC_CN_THIS: i32 = 1314;

/// What the Glide app gives its main window ([`app_window`]).
pub struct AppSide {
    /// Open a session window for saved connection `id`, or bring its open one forward.
    pub connect: Box<dyn Fn(&str) + Send + Sync>,
    /// Ids of the saved connections with an open session window.
    pub open: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Glide Cloud: the organization's computers (a `--session org` window), None when unmanaged.
    pub org: Option<Box<dyn Fn() + Send + Sync>>,
    /// This computer… (Settings → This computer), modal to the given window.
    pub this_computer: Box<dyn Fn(HWND) + Send + Sync>,
}

static APP_SIDE: std::sync::OnceLock<AppSide> = std::sync::OnceLock::new();
/// The app's main window while it is open (0 = closed).
static APP_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn app_side() -> Option<&'static AppSide> {
    APP_SIDE.get()
}

/// The app's main window, if it is open.
pub fn app_window_handle() -> Option<HWND> {
    let h = APP_WINDOW.load(std::sync::atomic::Ordering::SeqCst);
    (h != 0).then_some(HWND(h as *mut _))
}

/// The Glide app's main window (modal loop; returns once it closes). `side` is installed on the
/// first call. A second call while it is open brings it forward instead.
pub fn app_window(side: impl FnOnce() -> AppSide) {
    if let Some(h) = app_window_handle() {
        unsafe {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    if APP_SIDE.get().is_none() {
        let _ = APP_SIDE.set(side());
    }
    manage(HWND::default());
}

/// Refresh the app's main window (a session window opened or closed).
pub fn app_window_changed() {
    if let Some(h) = app_window_handle() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_CN_ORG, WPARAM(0), LPARAM(0));
        }
    }
}

/// Agent changes need only update the footer. Keep focus, scroll and search intact.
pub(super) fn update_sharing(v: &super::glide_app::View) {
    let Some(h) = app_window_handle() else { return };
    let label = match (&v.status, v.allow) {
        _ if v.firewall.is_some() => "Windows Firewall needs attention",
        (_, false) => "Remote control is off",
        (None, true) if v.agent_note.as_deref() == Some("Starting…") => "Starting remote control…",
        (None, true) => "Remote control is unavailable",
        (Some(s), true) if s.cloud_session.is_some() => "Remote session in progress",
        (Some(s), true) if s.pairing_left.is_some() => "Pairing is open",
        (Some(s), true) if !s.lan_allowed => "Managed by your organization",
        (Some(s), true) if s.listening.is_empty() => "Waiting for a listening address",
        _ => "Remote control is on",
    };
    unsafe {
        if get_text(h, IDC_CN_SHARING) != label {
            set_text(h, IDC_CN_SHARING, label);
        }
    }
}

/// Config access: the viewer's live store in a session, config.json itself in the app.
fn update_store(f: impl FnOnce(&mut crate::config::Config)) {
    if app_side().is_some() {
        crate::config::Store::open(crate::config::config_dir()).0.update(f);
    } else {
        super::app::update_store(f);
    }
}

fn try_update_store(f: impl FnOnce(&mut crate::config::Config)) -> std::io::Result<()> {
    if app_side().is_some() {
        crate::config::Store::open(crate::config::config_dir()).0.try_update(f)
    } else {
        super::app::try_update_store(f)
    }
}

/// The restart a session needs after a change to its target (never in the app: sessions there
/// resolve their computer when they start).
fn note_restart(ctx: &Ctx) {
    if app_side().is_none() {
        ctx.restart.set(true);
    }
}

/// Make `id` the active connection; restart the viewer onto it if the target changed.
/// Errors are shown to the user.
pub fn switch_to(hwnd: HWND, id: &str) {
    let mut res = Ok(false);
    update_store(|c| res = logic::activate(c, id).map(|changed| changed || !is_running(c, id)));
    match res {
        Ok(true) => restart(hwnd),
        // Already running this target: connect if it is waiting (opened without connecting).
        Ok(false) => super::app::connect_now(hwnd),
        Err(e) => error_box(Some(hwnd), &e),
    }
}

/// Whether this viewer is running with connection `id`'s target. It may not be even when `id` is
/// the active connection: a host or `--listen` on the command line overrides it for this run.
fn is_running(c: &crate::config::Config, id: &str) -> bool {
    logic::get(c, id).is_some_and(|s| s.pin_key(c.listen_port) == super::app::running_pin_target())
}

/// Connect makes sense for this row: a supported connection this viewer isn't already using
/// (or is running but not connected to, while paused). In the app: any supported one (an open
/// one comes forward).
fn can_connect(r: &Row) -> bool {
    r.supported && (app_side().is_some() || !r.active || !is_running(&snapshot(), &r.id) || super::app::is_paused())
}

/// Start a fresh viewer on the active connection (a session window of its own) and close this
/// one. Without an active connection, open the Glide app instead.
pub(super) fn restart(hwnd: HWND) {
    let args: Vec<String> = match snapshot().active_connection {
        Some(id) => vec![crate::app_args::SESSION_FLAG.into(), id],
        None => Vec::new(),
    };
    match super::setup::spawn_args(&super::setup::current_exe(), &args) {
        Ok(()) => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        Err(e) => error_box(Some(hwnd), &e),
    }
}

fn unpair_not_saved(e: &std::io::Error) -> String {
    format!("The pairing was forgotten for now, but Glide couldn't save that, so it comes back the next time Glide starts.\n\n{e}")
}

fn error_box(owner: Option<HWND>, text: &str) {
    let t: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = MessageBoxW(owner, windows::core::PCWSTR(t.as_ptr()), windows::core::w!("Glide"), MB_OK | MB_ICONWARNING);
    }
}

/// Show the Connections window (modal to `hwnd`). Returns after it closes; any switch it made
/// has already restarted the viewer.
pub fn manage(hwnd: HWND) {
    init_common_controls();
    let ctx = Ctx {
        layout: std::cell::OnceCell::new(),
        rows: RefCell::new(Vec::new()),
        refreshing: Cell::new(false),
        restart: Cell::new(false),
        connect: RefCell::new(None),
        connect_org: RefCell::new(None),
        ts_status: RefCell::new(None),
        icons: RefCell::new(Vec::new()),
    };
    let r = unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        DialogBoxParamW(Some(HINSTANCE(hinst.0)), PCWSTR(IDD_CONNS as usize as *const u16), Some(hwnd), Some(conns_proc), LPARAM(&ctx as *const Ctx as isize))
    };
    unsafe {
        for i in ctx.icons.borrow_mut().drain(..) {
            let _ = DestroyIcon(i);
        }
    }
    if r == -1 {
        crate::viewer_log!("connections window unavailable: {}", windows::core::Error::from_thread());
        return;
    }
    if let Some((host, view_only)) = ctx.connect_org.borrow_mut().take() {
        // A managed session (Glide Cloud): runs in this viewer, no restart. A pending restart
        // (edited saved connections) waits until the session thread is back to LAN mode.
        super::managed::start(host, view_only);
        return;
    }
    let connect = ctx.connect.borrow_mut().take();
    match (connect, ctx.restart.get()) {
        (Some(id), false) => switch_to(hwnd, &id),
        (Some(id), true) => {
            // Something else already needs a restart: activate, then restart either way.
            let mut res = Ok(false);
            update_store(|c| res = logic::activate(c, &id));
            if let Err(e) = res {
                error_box(Some(hwnd), &e);
            }
            restart(hwnd);
        }
        (None, true) => restart(hwnd),
        (None, false) => {}
    }
}

fn init_common_controls() {
    let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES };
    unsafe {
        let _ = InitCommonControlsEx(&icc);
    }
}

/// The Connections window's state. Shared (`&Ctx`) with interior mutability: list view calls made
/// while handling a message send notifications back into the dialog procedure.
struct Ctx {
    layout: std::cell::OnceCell<layout::Layout>,
    /// The rows shown, in list order; each item's lParam is its index here.
    rows: RefCell<Vec<Row>>,
    /// Set while the list is rebuilt (its LVN_ITEMCHANGED storm is ignored).
    refreshing: Cell<bool>,
    /// The active connection's target changed: restart the viewer after the window closes.
    restart: Cell<bool>,
    /// Connect was chosen: switch to this id after the window closes.
    connect: RefCell<Option<String>>,
    /// Connect to an organization host (managed mode) after the window closes; true = view only.
    connect_org: RefCell<Option<(crate::cloud::api::HostEntry, bool)>>,
    /// Latest Tailscale status (discovered in the background).
    ts_status: RefCell<Option<crate::tailscale::Status>>,
    icons: RefCell<Vec<HICON>>,
}

/// An organization host's row (managed mode).
fn is_org(r: &Row) -> bool {
    r.id.starts_with(crate::cloud::viewer::ROW_PREFIX)
}

/// A discovered Tailscale peer's row.
fn is_ts(r: &Row) -> bool {
    r.id.starts_with(crate::tailscale::TS_ROW_PREFIX)
}

/// Probe local Tailscale status in the background, then refresh the list (WM_CN_TS).
fn refresh_tailscale(h: HWND) {
    if !super::managed::lan_allowed() {
        return;
    }
    let hh = h.0 as isize;
    std::thread::spawn(move || {
        let st = crate::tailscale::probe().status().cloned();
        post_box(hh, WM_CN_TS, st);
    });
}

/// Fetch the organization's hosts in the background, then refresh the list (WM_CN_ORG).
fn refresh_org_hosts(h: HWND) {
    let Some(a) = super::managed::agent().cloned() else { return };
    if a.signed_in().is_none() {
        return;
    }
    let hh = h.0 as isize;
    std::thread::spawn(move || {
        if let Err(e) = a.refresh_hosts() {
            crate::viewer_log!("organization hosts: {e}");
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(hh as *mut _)), WM_CN_ORG, WPARAM(0), LPARAM(0));
        }
    });
}

/// The Organization button: Sign in… / Sign out, and Connect (view only) (hidden when not
/// managed).
unsafe fn sync_org_button(h: HWND) {
    if let Some(side) = app_side() {
        show(h, IDC_CN_ORG, side.org.is_some());
        show(h, IDC_CN_VIEWONLY, false);
        set_text(h, IDC_CN_ORG, "&Organization…");
        return;
    }
    match super::managed::agent() {
        None => {
            show(h, IDC_CN_ORG, false);
            show(h, IDC_CN_VIEWONLY, false);
        }
        Some(a) => {
            show(h, IDC_CN_ORG, true);
            show(h, IDC_CN_VIEWONLY, true);
            set_text(h, IDC_CN_ORG, if a.signed_in().is_some() { "Sign &out" } else { "Sign &in…" });
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn snapshot() -> crate::config::Config {
    if app_side().is_some() {
        // Sessions change it too (pairings, last used): read it each time.
        crate::config::Store::open(crate::config::config_dir()).0.config
    } else {
        super::app::store_snapshot().config
    }
}

unsafe fn ctx_of<T>(h: HWND) -> Option<&'static T> {
    let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *const T;
    p.as_ref()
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

unsafe fn get_text(h: HWND, id: i32) -> String {
    let mut buf = [0u16; 512];
    let n = GetDlgItemTextW(h, id, &mut buf) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

unsafe fn checked(h: HWND, id: i32) -> bool {
    IsDlgButtonChecked(h, id) == BST_CHECKED.0
}

unsafe fn check(h: HWND, id: i32, on: bool) {
    let _ = CheckDlgButton(h, id, if on { BST_CHECKED } else { BST_UNCHECKED });
}

unsafe fn enable(h: HWND, id: i32, on: bool) {
    if let Ok(c) = GetDlgItem(Some(h), id) {
        let _ = EnableWindow(c, on);
    }
}

unsafe fn show(h: HWND, id: i32, on: bool) {
    if let Ok(c) = GetDlgItem(Some(h), id) {
        let _ = ShowWindow(c, if on { SW_SHOW } else { SW_HIDE });
    }
}

/// Move the keyboard focus to control `id` the dialog way (default button, edit text selected).
unsafe fn focus(h: HWND, id: i32) {
    let c = item(h, id);
    if !c.is_invalid() {
        send(h, WM_NEXTDLGCTL, c.0 as usize, 1);
    }
}

unsafe fn cue(h: HWND, id: i32, text: &str, when_focused: bool) {
    let t = wide(text);
    send(item(h, id), EM_SETCUEBANNER, when_focused as usize, t.as_ptr() as isize);
}

fn confirm(owner: HWND, text: &str) -> bool {
    let t = wide(text);
    unsafe { MessageBoxW(Some(owner), PCWSTR(t.as_ptr()), TITLE, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES }
}

/// Hand `v` to a window's UI thread (see `uimsg`), or drop it if the window is gone.
fn post_box<T: Send + 'static>(h: isize, msg: u32, v: T) {
    super::uimsg::post(h, msg, v);
}

/// "Last used 2 hours ago" / "Never used".
fn last_used_phrase(r: &Row) -> String {
    match r.last_used.as_str() {
        "Never" => "Never used".into(),
        // A date ("2026-11-02"; `relative_time` for older uses), not "5 days ago" (also 10 chars).
        s if s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' => format!("Last used on {s}"),
        s => {
            let mut c = s.chars();
            let lower = c.next().map(|f| f.to_lowercase().chain(c).collect::<String>()).unwrap_or_default();
            format!("Last used {lower}")
        }
    }
}

/// The list's first column: "★ Studio Mac (current)" ("(open)" in the app: `active` marks the
/// computers with a session window there).
fn name_label(r: &Row) -> String {
    let mark = match (r.active, app_side().is_some()) {
        (false, _) => "",
        (true, false) => " (current)",
        (true, true) => " (open)",
    };
    format!("{}{}{mark}", if r.favorite { "★ " } else { "" }, r.name)
}

// ---------------------------------------------------------------------------------------------
// Connections window

unsafe fn list(h: HWND) -> HWND {
    item(h, IDC_CN_LIST)
}

unsafe fn setup_list(h: HWND) {
    let lv = list(h);
    let _ = SetWindowTheme(lv, w!("Explorer"), None);
    let ex = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP) as isize;
    send(lv, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex);
    for (i, title) in ["Computer", "Address", "Status", "Last activity"].iter().enumerate() {
        let mut t = wide(title);
        let col = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM | LVCF_FMT,
            fmt: LVCFMT_LEFT,
            cx: 100,
            pszText: PWSTR(t.as_mut_ptr()),
            iSubItem: i as i32,
            ..Default::default()
        };
        send(lv, LVM_INSERTCOLUMNW, i, &col as *const LVCOLUMNW as isize);
    }
}

/// The row whose item is selected in the list.
unsafe fn selected(h: HWND, ctx: &Ctx) -> Option<Row> {
    let lv = list(h);
    let idx = send(lv, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
    if idx < 0 {
        return None;
    }
    let mut it = LVITEMW { mask: LVIF_PARAM, iItem: idx as i32, ..Default::default() };
    if send(lv, LVM_GETITEMW, 0, &mut it as *mut LVITEMW as isize) == 0 {
        return None;
    }
    ctx.rows.borrow().get(it.lParam.0 as usize).cloned()
}

/// Rebuild the list from the live config and the search text. Selects `prefer` if it is shown,
/// else the active connection, else the first row.
unsafe fn refresh(h: HWND, ctx: &Ctx, prefer: Option<String>) {
    let c = snapshot();
    let filter = get_text(h, IDC_CN_SEARCH);
    let favorites = checked(h, IDC_CN_FAVORITES);
    let now = SystemTime::now();
    let ts = ctx.ts_status.borrow();
    let mut rows = crate::tailscale::picker_rows(&c, ts.as_ref().filter(|_| super::managed::lan_allowed()), &filter, favorites, now);
    drop(ts);
    if let Some(side) = app_side() {
        let open = (side.open)();
        for r in rows.iter_mut().filter(|r| !is_ts(r)) {
            r.active = open.contains(&r.id);
        }
    }
    if !favorites {
        if let Some(a) = super::managed::agent().filter(|a| a.signed_in().is_some()) {
            rows.extend(crate::cloud::viewer::host_rows(&a.hosts(), &a.org_name(), &filter, now));
        }
    }
    enable(h, IDC_CN_CLEAR, favorites || !filter.is_empty());
    let count = rows.len();
    set_text(h, IDC_CN_COUNT, &format!("{count} result{}", if count == 1 { "" } else { "s" }));
    *ctx.rows.borrow_mut() = rows.clone();
    let lv = list(h);
    ctx.refreshing.set(true);
    let _ = SendMessageW(lv, WM_SETREDRAW, Some(WPARAM(0)), None);
    send(lv, LVM_DELETEALLITEMS, 0, 0);
    send(lv, LVM_REMOVEALLGROUPS, 0, 0);

    // Groups in row order (ungrouped first, then A→Z: the order `rows` sorts by).
    let mut groups: Vec<String> = Vec::new();
    for r in &rows {
        if !groups.iter().any(|g| g.eq_ignore_ascii_case(&r.group)) {
            groups.push(r.group.clone());
        }
    }
    let grouped = groups.len() > 1 || groups.first().is_some_and(|g| !g.is_empty());
    send(lv, LVM_ENABLEGROUPVIEW, grouped as usize, 0);
    if grouped {
        for (i, g) in groups.iter().enumerate() {
            let mut t = wide(if g.is_empty() { "Saved computers" } else { g });
            let lg = LVGROUP {
                cbSize: std::mem::size_of::<LVGROUP>() as u32,
                mask: LVGF_HEADER | LVGF_GROUPID | LVGF_STATE,
                pszHeader: PWSTR(t.as_mut_ptr()),
                iGroupId: i as i32 + 1,
                stateMask: LVGS_COLLAPSIBLE,
                state: LVGS_COLLAPSIBLE,
                ..Default::default()
            };
            send(lv, LVM_INSERTGROUP, usize::MAX, &lg as *const LVGROUP as isize);
        }
    }

    for (i, r) in rows.iter().enumerate() {
        let mut name = wide(&name_label(r));
        let gid = groups.iter().position(|g| g.eq_ignore_ascii_case(&r.group)).map_or(0, |p| p as i32 + 1);
        let it = LVITEMW {
            mask: LVIF_TEXT | LVIF_PARAM | LVIF_IMAGE | if grouped { LVIF_GROUPID } else { LIST_VIEW_ITEM_FLAGS(0) },
            iImage: if is_org(r) { 2 } else if is_ts(r) { 1 } else { 0 },
            iItem: i as i32,
            pszText: PWSTR(name.as_mut_ptr()),
            lParam: LPARAM(i as isize),
            iGroupId: gid,
            ..Default::default()
        };
        let idx = send(lv, LVM_INSERTITEMW, 0, &it as *const LVITEMW as isize);
        if idx < 0 {
            continue;
        }
        for (sub, text) in [(1, &r.address), (2, &r.status), (3, &r.last_used)] {
            let mut t = wide(text);
            let si = LVITEMW { iSubItem: sub, pszText: PWSTR(t.as_mut_ptr()), ..Default::default() };
            send(lv, LVM_SETITEMTEXTW, idx as usize, &si as *const LVITEMW as isize);
        }
    }

    let want = prefer
        .and_then(|id| rows.iter().position(|r| r.id == id))
        .or_else(|| rows.iter().position(|r| r.active))
        .or(if rows.is_empty() { None } else { Some(0) });
    if let Some(i) = want {
        let st = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let it = LVITEMW { stateMask: st, state: st, ..Default::default() };
        send(lv, LVM_SETITEMSTATE, i, &it as *const LVITEMW as isize);
        send(lv, LVM_ENSUREVISIBLE, i, 0);
    }
    let _ = SendMessageW(lv, WM_SETREDRAW, Some(WPARAM(1)), None);
    show(h, IDC_CN_LIST, count > 0);
    show(h, IDC_CN_EMPTY, count == 0);
    show(h, IDC_CN_HINT, count == 0);
    if count == 0 && GetFocus() == lv {
        focus(h, if favorites || !filter.is_empty() { IDC_CN_CLEAR } else { IDC_CN_ADD });
    }
    let _ = InvalidateRect(Some(lv), None, true);
    ctx.refreshing.set(false);
    update_selection(h, ctx);
}

/// Enable the buttons and describe the selection in the status line.
unsafe fn update_selection(h: HWND, ctx: &Ctx) {
    let sel = selected(h, ctx);
    let org_sel = sel.as_ref().is_some_and(is_org);
    let ts_sel = sel.as_ref().is_some_and(is_ts);
    let saved = sel.is_some() && !org_sel && !ts_sel;
    enable(h, IDOK.0, sel.as_ref().is_some_and(|r| if is_org(r) || is_ts(r) { r.supported } else { can_connect(r) }));
    enable(h, IDC_CN_VIEWONLY, sel.as_ref().is_some_and(|r| is_org(r) && r.supported));
    let bring_forward = app_side().is_some() && saved && sel.as_ref().is_some_and(|r| r.active);
    set_text(h, IDOK.0, if bring_forward { "Show &window" } else { "&Connect" });
    enable(h, IDC_CN_MORE, saved || (ts_sel && sel.as_ref().is_some_and(|r| r.paired)));
    enable(h, IDC_CN_FAVORITE, saved);
    set_text(h, IDC_CN_FAVORITE, if sel.as_ref().is_some_and(|r| r.favorite) { "Unfavori&te" } else { "Favori&te" });
    sync_org_button(h);

    let shown = ctx.rows.borrow().len();
    let org_line = super::managed::status_line();
    let mut text = match &sel {
        Some(r) if is_org(r) => [Some(r.name.clone()), Some(r.status.clone()), org_line].into_iter().flatten().collect::<Vec<_>>().join(" · "),
        Some(r) if bring_forward => format!("{} already has an open session. Choose Show window to return to it.", r.name),
        Some(r) if !r.supported => format!("{} · {}", r.name, r.status),
        Some(r) if !r.paired && !super::managed::local_pairing_allowed() => "Your organization has turned off local pairing.".into(),
        Some(r) if !r.paired => "On the Mac, choose Pair New Viewer in Glide. Then choose Connect here and compare the codes.".into(),
        Some(r) if is_ts(r) => format!("{} · {} · {}", r.name, r.address, r.status),
        Some(r) => format!("{} · {} · {} · {}", r.name, r.address, r.status, last_used_phrase(r)),
        None if shown == 0 => {
            let (title, hint) = if !get_text(h, IDC_CN_SEARCH).trim().is_empty() {
                ("No matching computers", "Try a different name or address, or choose Clear to reset the filters.")
            } else if checked(h, IDC_CN_FAVORITES) {
                ("No favorites yet", "Choose Clear, select a saved computer, then choose Favorite.")
            } else if super::managed::agent().is_some_and(|a| a.signed_in().is_some()) {
                ("No computers available", "Choose Refresh to check for new computers.")
            } else if org_line.is_some() {
                ("No computers yet", "Sign in to see your organization’s computers.")
            } else {
                ("Add your first computer", "Choose Add computer to enter your Mac’s address. Macs found on Tailscale appear here automatically.")
            };
            set_text(h, IDC_CN_EMPTY, title);
            set_text(h, IDC_CN_HINT, hint);
            org_line.unwrap_or_default()
        }
        None => "Choose a computer to see its details.".into(),
    };
    if ctx.restart.get() {
        text.push('\n');
        text.push_str(RESTART_NOTE);
    }
    set_text(h, IDC_CN_STATUS, &text);

    // A button that just got disabled can't keep the keyboard focus.
    let f = GetFocus();
    if !f.is_invalid() && !IsWindowEnabled(f).as_bool() {
        focus(h, if shown > 0 { IDC_CN_LIST } else { IDC_CN_ADD });
    }
}

/// Open the menu below its button. Discovery can finish during the nested menu loop.
/// Never apply a choice to a different computer if the selection changed in the meantime.
unsafe fn more(h: HWND, ctx: &Ctx) {
    let Some(row) = selected(h, ctx) else { return };
    let saved = !is_ts(&row) && !is_org(&row);
    if !saved && (!is_ts(&row) || !row.paired) {
        return;
    }
    let mut rect = RECT::default();
    let _ = GetWindowRect(item(h, IDC_CN_MORE), &mut rect);
    let Ok(menu) = CreatePopupMenu() else { return };
    if saved {
        let _ = AppendMenuW(menu, MF_STRING, IDC_CN_EDIT as usize, w!("&Edit…\tF2"));
        let _ = AppendMenuW(menu, MF_STRING, IDC_CN_DUPLICATE as usize, w!("&Duplicate"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    }
    if row.paired {
        let _ = AppendMenuW(menu, MF_STRING, IDC_CN_UNPAIR as usize, w!("&Unpair…"));
    }
    if saved {
        let _ = AppendMenuW(menu, MF_STRING, IDC_CN_REMOVE as usize, w!("&Remove…\tDelete"));
    }
    let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0, rect.left, rect.bottom, h, None);
    let _ = DestroyMenu(menu);
    if cmd.0 != 0 && selected(h, ctx).is_some_and(|now| now.id == row.id) {
        send(h, WM_COMMAND, cmd.0 as usize, 0);
    }
}

/// Connect (`view_only`: Connect (view only), organization hosts only).
unsafe fn do_connect(h: HWND, ctx: &Ctx, view_only: bool) {
    let Some(r) = selected(h, ctx) else { return };
    if is_org(&r) {
        let id = &r.id[crate::cloud::viewer::ROW_PREFIX.len()..];
        let host = super::managed::agent().and_then(|a| a.hosts().into_iter().find(|x| x.id == id));
        if let Some(host) = host.filter(|x| x.online) {
            *ctx.connect_org.borrow_mut() = Some((host, view_only));
            let _ = EndDialog(h, IDOK.0 as isize);
        }
        return;
    }
    if is_ts(&r) {
        if view_only || !r.supported || !super::managed::lan_allowed() {
            return;
        }
        let peer_id = &r.id[crate::tailscale::TS_ROW_PREFIX.len()..];
        let target = {
            let st_ref = ctx.ts_status.borrow();
            st_ref.as_ref().and_then(|st| {
                let peer = st.peers.iter().find(|p| p.id == peer_id)?;
                let pref = peer.preferred_address(st.magic_dns_enabled)?.to_string();
                Some((peer.display_name().to_string(), pref))
            })
        };
        let Some((display_name, address)) = target else { return };
        let mut saved: Result<String, String> = Err(String::new());
        update_store(|c| saved = crate::tailscale::find_or_save_peer(c, &display_name, &address));
        match saved {
            Ok(id) if app_side().is_some() => {
                open_session(&id);
                refresh(h, ctx, Some(id));
            }
            Ok(id) => {
                *ctx.connect.borrow_mut() = Some(id);
                let _ = EndDialog(h, IDOK.0 as isize);
            }
            Err(e) => error_box(Some(h), &e),
        }
        return;
    }
    if view_only || !can_connect(&r) {
        return;
    }
    if app_side().is_some() {
        open_session(&r.id);
        return;
    }
    *ctx.connect.borrow_mut() = Some(r.id);
    let _ = EndDialog(h, IDOK.0 as isize);
}

/// The app: open (or bring forward) the session window for saved connection `id`.
fn open_session(id: &str) {
    if let Some(side) = app_side() {
        (side.connect)(id);
    }
}

/// Reset both filters in one rebuild. Setting the search text sends EN_CHANGE synchronously.
unsafe fn clear_filters(h: HWND, ctx: &Ctx, prefer: Option<String>) {
    ctx.refreshing.set(true);
    check(h, IDC_CN_FAVORITES, false);
    set_text(h, IDC_CN_SEARCH, "");
    ctx.refreshing.set(false);
    refresh(h, ctx, prefer);
}

unsafe fn do_favorite(h: HWND, ctx: &Ctx) {
    let Some(r) = selected(h, ctx).filter(|r| !is_org(r) && !is_ts(r)) else { return };
    if let Err(e) = try_update_store(|c| logic::set_favorite(c, &r.id, !r.favorite)) {
        error_box(Some(h), &format!("Glide couldn't save this favorite change. It applies only until you quit.\n\n{e}"));
    }
    refresh(h, ctx, Some(r.id));
    if checked(h, IDC_CN_FAVORITES) {
        // The row just disappeared. Move focus off the toggle for the next favorite.
        focus(h, if ctx.rows.borrow().is_empty() { IDC_CN_FAVORITES } else { IDC_CN_LIST });
    }
}

unsafe fn do_add(h: HWND, ctx: &Ctx) {
    if let Some((id, changed)) = edit_dialog(h, None) {
        if changed {
            note_restart(ctx);
        }
        // Show the new one even if the search would hide it.
        clear_filters(h, ctx, Some(id));
    }
}

unsafe fn do_edit(h: HWND, ctx: &Ctx) {
    let Some(r) = selected(h, ctx) else { return };
    if let Some((id, changed)) = edit_dialog(h, Some(r.id)) {
        if changed {
            note_restart(ctx);
        }
        refresh(h, ctx, Some(id.clone()));
        // A rename or unchecking Favorite can hide the very row the user just saved.
        let hidden = !ctx.rows.borrow().iter().any(|row| row.id == id);
        if hidden {
            clear_filters(h, ctx, Some(id));
        }
    }
}

unsafe fn do_duplicate(h: HWND, ctx: &Ctx) {
    let Some(r) = selected(h, ctx) else { return };
    let mut new = None;
    update_store(|c| new = logic::duplicate(c, &r.id));
    if new.is_some() {
        clear_filters(h, ctx, new);
    } else {
        refresh(h, ctx, Some(r.id));
    }
}

unsafe fn do_remove(h: HWND, ctx: &Ctx) {
    let Some(r) = selected(h, ctx) else { return };
    let c = snapshot();
    let Some(s) = logic::get(&c, &r.id) else {
        refresh(h, ctx, None);
        return;
    };
    let key = s.pin_key(c.listen_port);
    let shared = c.connections.iter().any(|o| o.id != s.id && o.pin_key(c.listen_port) == key);
    let mut text = format!("Remove “{}”?", s.name);
    if r.paired {
        text.push_str(if shared {
            "\n\nIts pairing is kept: another saved connection uses the same address."
        } else {
            "\n\nIts pairing is forgotten too: if you add this Mac again, both screens show a code to confirm."
        });
    }
    if r.active && app_side().is_none() {
        let next = c.connections.iter().find(|o| o.id != s.id && o.is_supported());
        text.push_str(&match next {
            Some(n) => format!("\n\nIt is the current connection: when you close this window, Glide switches to “{}”.", n.name),
            None => "\n\nIt is the current connection: when you close this window, Glide waits for the Mac to connect to this PC.".into(),
        });
    }
    if !confirm(h, &text) {
        return;
    }
    // Keep the selection in place: the next row, else the previous one.
    let neighbour = {
        let rows = ctx.rows.borrow();
        rows.iter().position(|x| x.id == r.id).and_then(|i| rows.get(i + 1).or(i.checked_sub(1).and_then(|p| rows.get(p)))).map(|x| x.id.clone())
    };
    let mut removed = None;
    update_store(|c| removed = logic::remove(c, &r.id));
    if removed.is_some_and(|x| x.was_active) {
        note_restart(ctx);
    }
    refresh(h, ctx, neighbour);
}

unsafe fn do_unpair(h: HWND, ctx: &Ctx) {
    let Some(r) = selected(h, ctx) else { return };
    if !r.paired {
        return;
    }
    if is_ts(&r) {
        let peer_id = &r.id[crate::tailscale::TS_ROW_PREFIX.len()..];
        let pin_key = {
            let st_ref = ctx.ts_status.borrow();
            st_ref.as_ref().and_then(|st| {
                let peer = st.peers.iter().find(|p| p.id == peer_id)?;
                let pref = peer.preferred_address(st.magic_dns_enabled)?;
                Some(crate::net::parse_addr(pref).to_ascii_lowercase())
            })
        };
        let Some(key) = pin_key else { return };
        let text = format!("Forget the pairing with “{}”?\n\nThe next time Glide connects to it, both screens show a code to confirm.", r.name);
        if !confirm(h, &text) {
            return;
        }
        let mut removed = false;
        if let Err(e) = try_update_store(|c| removed = c.pinned_hosts.remove(&key).is_some()) {
            error_box(Some(h), &unpair_not_saved(&e));
        }
        if removed && app_side().is_none() && key == super::app::running_pin_target() {
            note_restart(ctx);
        }
        refresh(h, ctx, Some(r.id));
        return;
    }
    let mut text = format!("Forget the pairing with “{}”?\n\nThe next time Glide connects to it, both screens show a code to confirm.", r.name);
    if r.active && app_side().is_none() {
        text.push_str("\n\nIt is the current connection: Glide reconnects when you close this window.");
    }
    if !confirm(h, &text) {
        return;
    }
    let mut any = false;
    if let Err(e) = try_update_store(|c| any = logic::unpair(c, &r.id)) {
        error_box(Some(h), &unpair_not_saved(&e));
    }
    if any && r.active {
        // The running session holds the old pin; a fresh viewer pairs cleanly.
        note_restart(ctx);
    }
    refresh(h, ctx, Some(r.id));
}

unsafe fn set_icons(h: HWND, ctx: &Ctx) {
    let dpi = GetDpiForWindow(h).max(96);
    let big = GetSystemMetricsForDpi(SM_CXICON, dpi);
    let small = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
    super::prompt::dialog_icons(h, big, small, &ctx.icons);
}

unsafe extern "system" fn conns_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(h, GWLP_USERDATA, lp.0);
            let ctx = &*(lp.0 as *const Ctx);
            if app_side().is_some() {
                APP_WINDOW.store(h.0 as isize, std::sync::atomic::Ordering::SeqCst);
                let _ = SetWindowTextW(h, APP_TITLE);
                // A main window: minimizes to the taskbar.
                let style = GetWindowLongPtrW(h, GWL_STYLE);
                SetWindowLongPtrW(h, GWL_STYLE, style | WS_MINIMIZEBOX.0 as isize);
                let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
            } else {
                let _ = SetWindowTextW(h, TITLE);
            }
            show(h, IDC_CN_THIS, app_side().is_some());
            set_text(h, IDC_CN_ADD, "+  &Add computer…");
            set_text(h, IDC_CN_MORE, "&More…");
            set_text(h, IDC_CN_THIS, "T&his computer…");
            if app_side().is_some() {
                update_sharing(&super::glide_app::view());
            }
            cue(h, IDC_CN_SEARCH, "Name, address, group or tag", true);
            send(item(h, IDC_CN_SEARCH), EM_SETLIMITTEXT, 511, 0);
            set_icons(h, ctx);
            setup_list(h);
            let layout = ctx.layout.get_or_init(|| layout::Layout::capture(h));
            layout.resize(h);
            refresh(h, ctx, None);
            refresh_org_hosts(h);
            enable(h, IDC_CN_REFRESH, !super::managed::lan_allowed());
            refresh_tailscale(h);
            let _ = SetForegroundWindow(h);
            if crate::util::test_hook("GLIDE_CONNS_DUMP").is_some() {
                SetTimer(Some(h), HOOK_TIMER, 500, None);
            }
            // Focus the list (return 0: we set the focus ourselves).
            let target = if ctx.rows.borrow().is_empty() { IDC_CN_ADD } else { IDC_CN_LIST };
            let _ = SetFocus(Some(item(h, target)));
            0
        }
        WM_GETMINMAXINFO => {
            if let Some(layout) = ctx_of::<Ctx>(h).and_then(|c| c.layout.get()) {
                (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = layout.minimum(h);
                return 1;
            }
            0
        }
        WM_DPICHANGED => {
            // Let the per-monitor-aware dialog manager update its fonts and frame first.
            let _ = PostMessageW(Some(h), WM_CN_LAYOUT, WPARAM(0), LPARAM(0));
            0
        }
        WM_SIZE | WM_CN_LAYOUT => {
            if let Some(layout) = ctx_of::<Ctx>(h).and_then(|c| c.layout.get()) {
                layout.resize(h);
            }
            0
        }
        WM_DESTROY => {
            super::uimsg::discard(h);
            let _ = APP_WINDOW.compare_exchange(h.0 as isize, 0, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst);
            0
        }
        WM_CN_ORG => {
            if let Some(ctx) = ctx_of::<Ctx>(h) {
                let keep = selected(h, ctx).map(|r| r.id);
                refresh(h, ctx, keep);
            }
            1
        }
        WM_CN_TS => {
            enable(h, IDC_CN_REFRESH, true);
            let Some(st) = super::uimsg::take::<Option<crate::tailscale::Status>>(h, WM_CN_TS) else { return 1 };
            if let Some(ctx) = ctx_of::<Ctx>(h) {
                let keep = selected(h, ctx).map(|r| r.id);
                *ctx.ts_status.borrow_mut() = st;
                refresh(h, ctx, keep);
            }
            1
        }
        WM_TIMER if wp.0 == HOOK_TIMER => {
            let _ = KillTimer(Some(h), HOOK_TIMER);
            if let Some(p) = crate::util::test_hook("GLIDE_CONNS_DUMP") {
                match super::prompt::dump_window(h, &p) {
                    Ok((w, hh)) => crate::viewer_log!("connections: dumped {w}x{hh} window to {p}"),
                    Err(e) => crate::viewer_log!("connections: dump failed: {e}"),
                }
                let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(IDCANCEL.0 as usize), LPARAM(0));
            }
            1
        }
        WM_NOTIFY => {
            let Some(ctx) = ctx_of::<Ctx>(h) else { return 0 };
            let hdr = &*(lp.0 as *const NMHDR);
            if hdr.idFrom != IDC_CN_LIST as usize {
                return 0;
            }
            // Actions that open a window are posted, so they don't run inside the notification.
            let post = |id: i32| {
                let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(id as usize), LPARAM(0));
            };
            match hdr.code {
                LVN_ITEMCHANGED => {
                    let nm = &*(lp.0 as *const NMLISTVIEW);
                    if !ctx.refreshing.get() && (nm.uChanged.0 & LVIF_STATE.0) != 0 && ((nm.uNewState ^ nm.uOldState) & LVIS_SELECTED.0) != 0 {
                        update_selection(h, ctx);
                    }
                }
                NM_DBLCLK => {
                    let nm = &*(lp.0 as *const NMITEMACTIVATE);
                    if nm.iItem >= 0 {
                        post(IDOK.0);
                    }
                }
                LVN_KEYDOWN => {
                    let nm = &*(lp.0 as *const NMLVKEYDOWN);
                    if nm.wVKey == VK_DELETE.0 {
                        post(IDC_CN_REMOVE);
                    } else if nm.wVKey == VK_F2.0 {
                        post(IDC_CN_EDIT);
                    }
                }
                _ => return 0,
            }
            // These notifications ignore the result; say so explicitly.
            SetWindowLongPtrW(h, WINDOW_LONG_PTR_INDEX(DWLP_MSGRESULT as i32), 0);
            1
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            let code = ((wp.0 >> 16) & 0xFFFF) as u32;
            let Some(ctx) = ctx_of::<Ctx>(h) else { return 0 };
            match id {
                IDC_CN_SEARCH if code == EN_CHANGE && !ctx.refreshing.get() => {
                    let keep = selected(h, ctx).map(|r| r.id);
                    refresh(h, ctx, keep);
                }
                IDC_CN_SEARCH => return 0,
                IDC_CN_FAVORITES => refresh(h, ctx, selected(h, ctx).map(|r| r.id)),
                IDC_CN_CLEAR => {
                    let keep = selected(h, ctx).map(|r| r.id);
                    focus(h, IDC_CN_SEARCH);
                    clear_filters(h, ctx, keep);
                }
                IDC_CN_REFRESH => {
                    let keep = selected(h, ctx).map(|r| r.id);
                    refresh(h, ctx, keep);
                    refresh_org_hosts(h);
                    if super::managed::lan_allowed() {
                        focus(h, if ctx.rows.borrow().is_empty() { IDC_CN_SEARCH } else { IDC_CN_LIST });
                        enable(h, IDC_CN_REFRESH, false);
                        refresh_tailscale(h);
                    }
                }
                IDC_CN_MORE => more(h, ctx),
                IDC_CN_FAVORITE => do_favorite(h, ctx),
                x if x == IDOK.0 => do_connect(h, ctx, false),
                IDC_CN_VIEWONLY => do_connect(h, ctx, true),
                IDC_CN_ADD => do_add(h, ctx),
                IDC_CN_EDIT | IDC_CN_DUPLICATE | IDC_CN_REMOVE if selected(h, ctx).is_none_or(|r| is_org(&r) || is_ts(&r)) => {}
                IDC_CN_EDIT => do_edit(h, ctx),
                IDC_CN_DUPLICATE => do_duplicate(h, ctx),
                IDC_CN_REMOVE => do_remove(h, ctx),
                IDC_CN_UNPAIR => do_unpair(h, ctx),
                IDC_CN_THIS => {
                    if let Some(side) = app_side() {
                        (side.this_computer)(h);
                    }
                }
                IDC_CN_ORG if app_side().is_some() => {
                    if let Some(org) = app_side().and_then(|s| s.org.as_ref()) {
                        org();
                    }
                }
                IDC_CN_ORG => {
                    match super::managed::agent().map(|a| a.signed_in().is_some()) {
                        Some(true) => super::managed::sign_out(h),
                        Some(false) => super::managed::sign_in(h),
                        None => {}
                    }
                    // Sign-out runs in the background: refresh now and once it is through.
                    refresh(h, ctx, None);
                    refresh_org_hosts(h);
                    let hh = h.0 as isize;
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(1500));
                        let _ = PostMessageW(Some(HWND(hh as *mut _)), WM_CN_ORG, WPARAM(0), LPARAM(0));
                    });
                }
                x if x == IDCANCEL.0 => {
                    let _ = EndDialog(h, IDCANCEL.0 as isize);
                }
                _ => return 0,
            }
            1
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------------------------
// Add / edit form

struct EditCtx {
    /// The id being edited; None = Add.
    editing: Option<String>,
    init: Draft,
    groups: Vec<String>,
    /// Test generation: a late answer for an address that has since changed is ignored.
    test_gen: Cell<u64>,
    /// Saved: (id, whether the viewer must restart to use the new target).
    outcome: RefCell<Option<(String, bool)>>,
}

/// Run the Add (`editing` None) / Edit form, modal to `owner`. Saves on Save and returns the
/// connection's id and whether the active target changed.
unsafe fn edit_dialog(owner: HWND, editing: Option<String>) -> Option<(String, bool)> {
    let c = snapshot();
    let init = match &editing {
        Some(id) => Draft::from_saved(logic::get(&c, id)?),
        None => Draft::new_default(),
    };
    let ctx = EditCtx { editing, init, groups: logic::groups(&c), test_gen: Cell::new(0), outcome: RefCell::new(None) };
    let hinst = GetModuleHandleW(None).ok()?;
    let r = DialogBoxParamW(Some(HINSTANCE(hinst.0)), PCWSTR(IDD_CONN_EDIT as usize as *const u16), Some(owner), Some(edit_proc), LPARAM(&ctx as *const EditCtx as isize));
    if r == -1 {
        crate::viewer_log!("connection form unavailable: {}", windows::core::Error::from_thread());
        return None;
    }
    ctx.outcome.into_inner()
}

/// "Let the Mac send its screen" needs an address (without one the Mac always calls); "Open
/// automatically when this computer calls" needs the Mac to call.
unsafe fn sync_accept(h: HWND) {
    let address = !get_text(h, IDC_CE_ADDR).trim().is_empty();
    enable(h, IDC_CE_ACCEPT, address);
    enable(h, IDC_CE_AUTO_OPEN, !address || checked(h, IDC_CE_ACCEPT));
}

unsafe fn start_test(h: HWND, ctx: &EditCtx) {
    let text = get_text(h, IDC_CE_ADDR);
    if text.trim().is_empty() {
        set_text(h, IDC_CE_TEST_RESULT, "Enter the Mac's address to test it. Without one, Glide waits for the Mac to connect to this PC.");
        return;
    }
    let addr = match crate::setup::normalize_address(&text) {
        Ok(a) => a,
        Err(e) => {
            set_text(h, IDC_CE_TEST_RESULT, &e);
            return;
        }
    };
    ctx.test_gen.set(ctx.test_gen.get() + 1);
    let gen = ctx.test_gen.get();
    set_text(h, IDC_CE_TEST_RESULT, &format!("Trying {addr}…"));
    enable(h, IDC_CE_TEST, false);
    let hh = h.0 as isize;
    std::thread::spawn(move || {
        let r = match crate::setup::test_reachable(&addr, Duration::from_secs(3)) {
            Ok(sa) => Ok(format!("The Mac answers on port {}.", sa.port())),
            Err(e) => Err(format!("No answer from {addr} ({e}). The Mac can still connect to this PC if you let it.")),
        };
        post_box(hh, WM_CE_TESTED, (gen, r, addr));
    });
}

unsafe fn save(h: HWND, ctx: &EditCtx) {
    let draft = Draft {
        name: get_text(h, IDC_CE_NAME),
        address: get_text(h, IDC_CE_ADDR),
        accept_incoming: checked(h, IDC_CE_ACCEPT),
        open_when_called: checked(h, IDC_CE_AUTO_OPEN) && (get_text(h, IDC_CE_ADDR).trim().is_empty() || checked(h, IDC_CE_ACCEPT)),
        group: get_text(h, IDC_CE_GROUP),
        favorite: checked(h, IDC_CE_FAVORITE),
    };
    let editing = ctx.editing.as_deref();
    let mut res = logic::validate(&snapshot(), &draft, editing).map(|_| (String::new(), false));
    if res.is_ok() {
        update_store(|c| {
            res = match editing {
                Some(id) => logic::update(c, id, &draft).map(|changed| (id.to_string(), changed)),
                None => {
                    // The first connection becomes the active one, which may change the target.
                    let before = (c.host.clone(), c.accept_incoming);
                    logic::add(c, &draft).map(|id| (id, before != (c.host.clone(), c.accept_incoming)))
                }
            }
        });
    }
    match res {
        Ok(out) => {
            *ctx.outcome.borrow_mut() = Some(out);
            let _ = EndDialog(h, IDOK.0 as isize);
        }
        Err((field, msg)) => {
            set_text(h, IDC_CE_ERROR, &msg);
            show(h, IDC_CE_ERROR, true);
            focus(
                h,
                match field {
                    Field::Name => IDC_CE_NAME,
                    Field::Address => IDC_CE_ADDR,
                    Field::Group => IDC_CE_GROUP,
                },
            );
        }
    }
}

unsafe extern "system" fn edit_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(h, GWLP_USERDATA, lp.0);
            let ctx = &*(lp.0 as *const EditCtx);
            let _ = SetWindowTextW(h, if ctx.editing.is_some() { w!("Glide — Edit connection") } else { w!("Glide — Add connection") });
            send(item(h, IDC_CE_NAME), EM_LIMITTEXT, logic::MAX_NAME, 0);
            send(item(h, IDC_CE_GROUP), CB_LIMITTEXT, logic::MAX_NAME, 0);
            cue(h, IDC_CE_NAME, "Studio Mac", false);
            cue(h, IDC_CE_ADDR, "mac.tailnet.ts.net, 100.x.y.z, 192.168.1.20 or mac.local — leave empty to wait", false);
            let combo = item(h, IDC_CE_GROUP);
            for g in &ctx.groups {
                let t = wide(g);
                send(combo, CB_ADDSTRING, 0, t.as_ptr() as isize);
            }
            let ct = wide("None");
            send(combo, CB_SETCUEBANNER, 0, ct.as_ptr() as isize);
            set_text(h, IDC_CE_NAME, &ctx.init.name);
            set_text(h, IDC_CE_ADDR, &ctx.init.address);
            set_text(h, IDC_CE_GROUP, &ctx.init.group);
            check(h, IDC_CE_ACCEPT, ctx.init.accept_incoming);
            check(h, IDC_CE_AUTO_OPEN, ctx.init.open_when_called);
            check(h, IDC_CE_FAVORITE, ctx.init.favorite);
            show(h, IDC_CE_ERROR, false);
            sync_accept(h);
            // Setting the address text above fired EN_CHANGE; nothing to clear yet.
            set_text(h, IDC_CE_TEST_RESULT, "");
            let _ = SetFocus(Some(item(h, IDC_CE_NAME)));
            send(item(h, IDC_CE_NAME), EM_SETSEL, 0, -1);
            0
        }
        WM_DESTROY => {
            super::uimsg::discard(h);
            0
        }
        WM_CE_TESTED => {
            let Some((gen, r, addr)) = super::uimsg::take::<(u64, Result<String, String>, String)>(h, WM_CE_TESTED) else { return 1 };
            if let Some(ctx) = ctx_of::<EditCtx>(h) {
                let current = crate::setup::normalize_address(&get_text(h, IDC_CE_ADDR)).ok();
                if gen == ctx.test_gen.get() && current.as_deref() == Some(addr.as_str()) {
                    enable(h, IDC_CE_TEST, true);
                    set_text(h, IDC_CE_TEST_RESULT, &r.unwrap_or_else(|e| e));
                }
            }
            1
        }
        WM_CTLCOLORSTATIC => {
            // The validation message in red.
            if HWND(lp.0 as *mut _) == item(h, IDC_CE_ERROR) {
                let dc = HDC(wp.0 as *mut _);
                SetTextColor(dc, COLORREF(0x0000_20C0));
                SetBkMode(dc, TRANSPARENT);
                return GetSysColorBrush(COLOR_BTNFACE).0 as isize;
            }
            0
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            let code = ((wp.0 >> 16) & 0xFFFF) as u32;
            let Some(ctx) = ctx_of::<EditCtx>(h) else { return 0 };
            match id {
                IDC_CE_TEST => start_test(h, ctx),
                IDC_CE_ADDR if code == EN_CHANGE => {
                    ctx.test_gen.set(ctx.test_gen.get().wrapping_add(1));
                    enable(h, IDC_CE_TEST, true);
                    set_text(h, IDC_CE_TEST_RESULT, "");
                    sync_accept(h);
                }
                IDC_CE_ACCEPT => sync_accept(h),
                x if x == IDOK.0 => save(h, ctx),
                x if x == IDCANCEL.0 => {
                    let _ = EndDialog(h, IDCANCEL.0 as isize);
                }
                _ => return 0,
            }
            1
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(last_used: &str) -> Row {
        Row {
            id: "c1".into(),
            name: "Studio Mac".into(),
            address: "192.168.1.20".into(),
            group: String::new(),
            status: "Not paired yet".into(),
            paired: false,
            last_used: last_used.into(),
            active: false,
            favorite: false,
            supported: true,
        }
    }

    #[test]
    fn phrases() {
        assert_eq!(last_used_phrase(&row("Never")), "Never used");
        assert_eq!(last_used_phrase(&row("Just now")), "Last used just now");
        assert_eq!(last_used_phrase(&row("2 hours ago")), "Last used 2 hours ago");
        assert_eq!(last_used_phrase(&row("Yesterday")), "Last used yesterday");
        assert_eq!(last_used_phrase(&row("2026-01-02")), "Last used on 2026-01-02");
        let mut r = row("Never");
        assert_eq!(name_label(&r), "Studio Mac");
        r.favorite = true;
        r.active = true;
        assert_eq!(name_label(&r), "★ Studio Mac (current)");
    }
}

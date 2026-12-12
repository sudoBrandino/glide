//! The Windows host owns this dialog, even when opened from the viewer. Only the firewall
//! change is elevated (this exe again, `--repair-firewall`). The listener and pairing state come
//! from the running host itself.
use super::*;
use crate::firewall::HostCheck as Check;
use crate::win::firewall::{self as fw, EXIT_OK, EXIT_REFUSED};
use crate::host::win::tray::TrayActions;
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;

// The startup worker may publish only until the first dialog check takes precedence.
const UNCHECKED: u8 = 0;
const ATTENTION: u8 = 1;
const CHECKED: u8 = 2;
static STATUS: AtomicU8 = AtomicU8::new(UNCHECKED);

fn status(result: Option<Check>) -> u8 {
    if result.is_some_and(|r| r.rules.ok()) { CHECKED } else { ATTENTION }
}

pub fn firewall_attention() -> bool {
    STATUS.load(Ordering::Relaxed) == ATTENTION
}

/// Read only. Opening setup supersedes this check even if the startup worker is still running.
pub fn check_at_startup(port: u16) {
    std::thread::spawn(move || {
        let Ok(exe) = std::env::current_exe() else { return };
        let result = fw::host_check(&exe, port).ok();
        let _ = STATUS.compare_exchange(UNCHECKED, status(result), Ordering::Relaxed, Ordering::Relaxed);
    });
}

const IDD_HOST_SETUP: usize = 107;
const ADDRESS: i32 = 1701;
const STARTUP: i32 = 1702;
const RULES: i32 = 1703;
const REFRESH: i32 = 1704;
const REPAIR: i32 = 1705;
const PAIRING: i32 = 1706;
const PAIR: i32 = 1707;

struct Dialog {
    actions: Rc<TrayActions>,
    exe: PathBuf,
    managed: bool,
    /// The repair's exit code (None: no repair, or it didn't finish) and the check after it.
    pending: RefCell<Option<mpsc::Receiver<(Option<Option<i32>>, Option<Check>)>>>,
    repairable: Cell<bool>,
    window: Cell<HWND>,
}

// One modal dialog on the tray thread. No pointers or results are accepted from window messages.
thread_local! {
    static ACTIVE: RefCell<Option<Rc<Dialog>>> = const { RefCell::new(None) };
}

pub fn show_setup(owner: HWND, actions: Rc<TrayActions>) {
    if let Some(dialog) = ACTIVE.with(|a| a.borrow().clone()) {
        unsafe {
            let _ = SetForegroundWindow(dialog.window.get());
        }
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let dialog = Rc::new(Dialog {
        actions,
        exe,
        managed: deployed(),
        pending: RefCell::new(None),
        repairable: Cell::new(false),
        window: Cell::default(),
    });
    ACTIVE.with(|a| *a.borrow_mut() = Some(dialog));
    let result = unsafe {
        DialogBoxParamW(GetModuleHandleW(None).ok().map(Into::into), PCWSTR(IDD_HOST_SETUP as *const u16), Some(owner), Some(dialog_proc), LPARAM(0))
    };
    ACTIVE.with(|a| *a.borrow_mut() = None);
    if result == -1 {
        message(Some(owner), "Could not open Glide Host setup.", MB_ICONERROR);
    }
}

fn startup_link() -> Option<PathBuf> {
    appdata_path(r"Microsoft\Windows\Start Menu\Programs\Startup").map(|d| d.join("Glide Host.lnk"))
}

impl Dialog {
    fn shortcut(&self) -> Option<(PathBuf, bool)> {
        let path = startup_link()?;
        if !path.try_exists().ok()? {
            return Some((path, false));
        }
        let (target, args) = read_shortcut(path.clone())?;
        (logic::same_path(&target, &self.exe) && args.trim().is_empty()).then_some((path, true))
    }

    unsafe fn startup(&self, h: HWND, change: bool) {
        if self.actions.custom_start {
            set_text(h, STARTUP, "Custom launch options. Start without options to manage sign-in.");
            enable(h, STARTUP, false);
            return;
        }
        if self.managed {
            check(h, STARTUP, registry_string(HKEY_LOCAL_MACHINE, RUN_KEY, w!("Glide Host")).is_some());
            set_text(h, STARTUP, "Start at sign-in is managed by the installer or your organization.");
            enable(h, STARTUP, false);
            return;
        }
        let Some((path, on)) = self.shortcut() else {
            set_text(h, STARTUP, "Check the Glide Host shortcut in your Windows Startup folder.");
            enable(h, STARTUP, false);
            return;
        };
        if change && checked(h, STARTUP) != on {
            let result = if on { remove_shortcut(&path) } else { write_shortcut(path, self.exe.clone()) };
            if let Err(e) = result {
                message(Some(h), &e, MB_ICONWARNING);
            }
            check(h, STARTUP, self.shortcut().is_some_and(|(_, enabled)| enabled));
        } else {
            check(h, STARTUP, on);
        }
    }

    unsafe fn scan(&self, h: HWND, repair: bool) {
        let a = &self.actions;
        if self.pending.borrow().is_some() || !(a.lan_allowed)() {
            return;
        }
        let path = self.exe.display();
        let port = a.port;
        let proc = if repair {
            if self.managed || !(a.listening)() || !self.repairable.replace(false) {
                return;
            }
            let prompt = format!("Allow inbound TCP port {port} for {path} on Private and Domain networks?\n\nThis may disable a block created by a Windows Firewall prompt for this program. Only this change needs administrator approval.");
            if message(Some(h), &prompt, MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2) != IDOK || !(a.lan_allowed)() {
                self.repairable.set(true);
                return;
            }
            match fw::elevate(h, &format!("{} --port {port}", fw::REPAIR_FLAG)) {
                Ok(proc) => Some(proc),
                Err(err) => {
                    set_text(h, RULES, err);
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
        set_text(h, RULES, if repair { "Updating Windows Firewall and checking again…" } else { "Checking this program’s inbound TCP rules…" });
        std::thread::spawn(move || {
            let repaired = proc.map(fw::Elevated::wait);
            let result = fw::host_check(&exe, port).ok();
            let _ = tx.send((repaired, result));
        });
    }

    unsafe fn update(&self, h: HWND) {
        let a = &self.actions;
        let allowed = (a.lan_allowed)();
        let listening = allowed && (a.listening)();
        let address = if !allowed {
            "Direct connections are turned off by your organization.".into()
        } else if !listening {
            "Not listening. Check the host’s network or Tailscale connection.".into()
        } else if let Some(ts) = (a.tailscale_address)() {
            format!("Listening on TCP {}   •   Tailscale: {ts}", a.port)
        } else {
            format!("Listening on TCP {}   •   {}", a.port, a.local_address)
        };
        set_text(h, ADDRESS, &address);
        let left = (a.pairing_left)();
        let pairing = if !allowed || !(a.pairing_allowed)() {
            "Local pairing is turned off by your organization.".into()
        } else if let Some(s) = left {
            format!(
                "Open for {}:{:02}. On the Mac choose Control a Windows PC, select this PC and compare the six digits on both screens.",
                s / 60,
                s % 60
            )
        } else {
            format!(
                "Paired Macs: {}. Choose Pair New Mac to allow pairing for two minutes. Both screens must confirm the same code.",
                (a.paired)().len()
            )
        };
        set_text(h, PAIRING, &pairing);
        set_text(h, PAIR, if left.is_some() { "Stop pairing" } else { "Pair New Mac…" });
        enable(h, PAIR, left.is_some() || (listening && (a.pairing_allowed)()));
        let result = self.pending.borrow().as_ref().and_then(|rx| match rx.try_recv() {
            Ok(value) => Some(value),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some((None, None)),
        });
        if let Some((repaired, result)) = result {
            self.pending.take();
            STATUS.store(status(result), Ordering::Relaxed);
            let refused = repaired == Some(Some(EXIT_REFUSED));
            self.repairable.set(!refused && result.is_some_and(Check::can_repair));
            let text = match result {
                None => "Could not check Windows Firewall. Check again or ask your administrator.".into(),
                Some(r) if refused && !r.rules.ok() => {
                    "A custom or managed firewall rule may block Glide Host, so Repair changed nothing. Ask your administrator to review it.".into()
                }
                Some(_) if repaired.is_some_and(|code| code != Some(EXIT_OK)) => {
                    "Repair did not finish successfully. Check again or ask your administrator.".into()
                }
                Some(r) if self.managed && !r.rules.ok() => {
                    "The rules may block this host. Ask your administrator to check the installer’s firewall settings.".into()
                }
                Some(r) => r.summary(),
            };
            set_text(h, RULES, &text);
        }
        if !allowed {
            set_text(h, RULES, "Firewall setup is unavailable while direct connections are off.");
        }
        enable(h, REFRESH, allowed && self.pending.borrow().is_none());
        enable(h, REPAIR, listening && !self.managed && self.repairable.get());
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
            d.startup(h, false);
            d.scan(h, false);
            SetTimer(Some(h), 1, 500, None);
        }
        WM_COMMAND => match (wp.0 & 0xffff) as i32 {
            STARTUP => d.startup(h, true),
            REFRESH => d.scan(h, false),
            REPAIR => d.scan(h, true),
            PAIR => {
                let a = &d.actions;
                if (a.pairing_left)().is_some() {
                    (a.stop_pairing)();
                } else if (a.lan_allowed)() && (a.listening)() && (a.pairing_allowed)() {
                    (a.pair)();
                }
            }
            id if id == IDCANCEL.0 => {
                let _ = EndDialog(h, 0);
                return 1;
            }
            _ => return 0,
        },
        WM_TIMER => {}
        _ => return 0,
    }
    d.update(h);
    1
}

pub fn from_viewer(owner: HWND) {
    if crate::host::win::tray::request_setup() {
        return;
    }
    let Ok(viewer) = std::env::current_exe() else { return };
    let exe = viewer.with_file_name("glide-host.exe");
    if !exe.is_file() {
        message(Some(owner), "Glide Host is missing. Install both programs from the Glide Windows release, then try again.", MB_ICONWARNING);
        return;
    }
    if message(
        Some(owner),
        &format!("Start {}?\n\nOnly continue if this is the Glide Host you installed. It will listen for connections from paired Macs until you quit it from the notification area.", exe.display()),
        MB_OKCANCEL | MB_DEFBUTTON2,
    ) != IDOK
    {
        return;
    }
    let mut cmd = std::process::Command::new(exe);
    // Not our handles: glide-host opens its own log (host.log) when it has none.
    cmd.arg("--setup").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::win::console::no_parent_console(&mut cmd);
    if let Err(e) = cmd.spawn() {
        message(Some(owner), &format!("Could not start Glide Host: {e}"), MB_ICONERROR);
    }
}

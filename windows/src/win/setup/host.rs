//! The Windows host owns this dialog, even when opened from the viewer. Only the firewall
//! change is elevated. The listener and pairing state come from the running host itself.
use super::*;
use crate::host::setup::{firewall_script, Check};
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
        let Some(path) = exe.to_str() else { return };
        let result = run_check(&firewall_script(path, port, false)).and_then(|s| Check::parse(&s));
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
    pending: RefCell<Option<mpsc::Receiver<(bool, Option<Check>)>>>,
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
        let Some(path) = self.exe.to_str() else {
            set_text(h, RULES, "Cannot read this program's path.");
            return;
        };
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
            match elevate(h, &firewall_script(path, port, true)) {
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
        let script = firewall_script(path, port, false);
        let (tx, rx) = mpsc::channel();
        self.pending.replace(Some(rx));
        self.repairable.set(false);
        set_text(h, RULES, if repair { "Updating Windows Firewall and checking again…" } else { "Checking this program’s inbound TCP rules…" });
        std::thread::spawn(move || {
            let ok = proc.is_none_or(wait_for_repair);
            let result = run_check(&script).and_then(|s| Check::parse(&s));
            let _ = tx.send((ok, result));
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
            Err(mpsc::TryRecvError::Disconnected) => Some((false, None)),
        });
        if let Some((ok, result)) = result {
            self.pending.take();
            STATUS.store(status(result), Ordering::Relaxed);
            self.repairable.set(result.is_some_and(Check::can_repair));
            let text = match result {
                None => "Could not check Windows Firewall. Check again or ask your administrator.".into(),
                Some(_) if !ok => "Repair did not finish successfully. Check again or ask your administrator.".into(),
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
    use std::os::windows::process::CommandExt;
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
    if let Err(e) = std::process::Command::new(exe).arg("--setup").creation_flags(CREATE_NO_WINDOW).spawn() {
        message(Some(owner), &format!("Could not start Glide Host: {e}"), MB_ICONERROR);
    }
}

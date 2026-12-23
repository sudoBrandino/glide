//! USB redirection in the viewer (USB_REDIRECTION.md §2, §5; PROTOCOL.md §8): the I/O around
//! `usb::channel::ViewerDevices` for the connected session, the picker, and usbipd-win.
//!
//! - **Receive thread:** the host's §8 messages go straight into `ViewerDevices` (`Link::incoming`),
//!   under its lock; its state is bounded whatever the host sends. The session thread is poked.
//! - **Session thread** (`glide-usb`, one per connection): writes what `ViewerDevices` hands back
//!   (`UsbAttach` / `UsbDetach` / `UsbAck` with the control messages, `UsbData` by the device's
//!   priority, §8.4), runs the timers (`tick`), passes checked commands to each device's usbipd
//!   connection and its replies back, and posts what the user should see (`WM_APP_USB`). It writes
//!   every control message before any `UsbData`, and both synchronously, so a device's
//!   `UsbAttach` is on the wire before its first `UsbData` whichever queue that takes.
//! - **Per device:** the viewer imports the device from usbipd itself, over loopback only
//!   (`127.0.0.1`, never another address), then a reader thread (`glide-usb-rx`) reads usbipd's
//!   replies only as far as `ViewerDevices::reply_room` allows, and a writer thread
//!   (`glide-usb-tx`) writes the checked commands. When usbipd closes the connection, `usbipd state`
//!   says whether the device was unplugged (reason 4) or not (7).
//! - **Attaching** (`glide-usb-attach`, from the menu): the consent dialog (once per device and
//!   session), the firewall check, then, if the device isn't shared yet or Glide's rule isn't in
//!   effect, `Glide.exe --usb-setup` elevated (one UAC prompt: the rule first, then the bind), the
//!   check again, and the import. Nothing is imported while the rule isn't in effect.
//! - **Everything ends with the session** (`disconnected`): every usbipd connection closes, so
//!   Windows gets the devices back. Devices the host had answered are remembered for
//!   `usb::reconnect::REATTACH_WINDOW`: a session to the same host (same key) within it attaches
//!   them again without asking (never a keyboard, mouse or storage device, and never after
//!   reasons 6, 7 or 9).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::usb_setup;
use crate::menu_model::{UsbMenu, UsbMenuDevice};
use crate::net::Sender;
use crate::usb::channel::{Event, ViewerDevices};
use crate::usb::devices::{self, Classified, Group, Iface};
use crate::usb::fwrule::{self, RuleStatus, WslChoice};
use crate::usb::proto::*;
use crate::usb::reconnect::{Reconnect, Remembered};
use crate::usb::setup::{Bind, SetupArgs};
use crate::usb::usbipd::{self, Import, StateDevice};

/// Posted to the viewer window with a `Vec<Notice>` (`uimsg`).
pub const WM_APP_USB: u32 = WM_APP + 0xA0;

/// What the window shows.
pub enum Notice {
    Toast(String),
    /// The menu, the connection bar's mark or the title changed.
    Changed,
}

/// The import (connect, `OP_REQ_IMPORT`, `OP_REP_IMPORT`) must finish within this.
const IMPORT_TIMEOUT: Duration = Duration::from_secs(5);
/// usbipd's replies are read in pieces of at most this.
const READ_MAX: usize = 16 * 1024;
/// The device list is read again when the menu opens, at most this often.
const REFRESH_EVERY: Duration = Duration::from_secs(3);

enum Wake {
    /// `ViewerDevices` has something to write or do.
    Poke,
    /// The session ended.
    Stop,
    /// A device was imported (`attach_flow`); the session attaches it.
    Imported { stream: TcpStream, info: UsbDeviceInfo, pc: PcDevice },
    /// usbipd's reply bytes for `device`.
    Reply { device: u32, bytes: Vec<u8> },
    /// usbipd closed `device`'s connection (reason 4 or 7).
    Closed { device: u32, reason: u8, detail: &'static str },
}

/// A device on this PC, as the picker shows it.
#[derive(Clone, Debug)]
struct PcDevice {
    instance_id: String,
    name: String,
    /// Vendor and product, from the instance id.
    vid: u16,
    pid: u16,
    /// Another client (WSL, another computer) has it attached.
    elsewhere: bool,
    class: Classified,
}

/// The picker's view of this PC: what usbipd-win and Windows say.
#[derive(Default)]
struct PcState {
    /// None until read the first time.
    devices: Option<Vec<PcDevice>>,
    usbipd_missing: bool,
    rule: Option<RuleStatus>,
    shared: usize,
    read_at: Option<Instant>,
    reading: bool,
}

/// How far one device's reader may read: `room` (`reply_room`), less what it reserved or read
/// and the session hasn't taken yet (`inflight`).
#[derive(Default)]
struct Credit {
    state: Mutex<(usize, usize, bool)>,
    cv: Condvar,
}

impl Credit {
    fn set_room(&self, room: usize) {
        self.state.lock().unwrap().0 = room;
        self.cv.notify_all();
    }

    /// The session took `n` bytes.
    fn taken(&self, n: usize, room: usize) {
        let mut s = self.state.lock().unwrap();
        s.1 = s.1.saturating_sub(n);
        s.0 = room;
        self.cv.notify_all();
    }

    fn stop(&self) {
        self.state.lock().unwrap().2 = true;
        self.cv.notify_all();
    }

    /// Waits for room, reserves up to `max`. None once stopped.
    fn reserve(&self, max: usize) -> Option<usize> {
        let mut s = self.state.lock().unwrap();
        loop {
            if s.2 {
                return None;
            }
            if s.0 > s.1 {
                let n = (s.0 - s.1).min(max);
                s.1 += n;
                return Some(n);
            }
            s = self.cv.wait(s).unwrap();
        }
    }

    /// `unused` of a reservation wasn't read.
    fn unreserve(&self, unused: usize) {
        let mut s = self.state.lock().unwrap();
        s.1 = s.1.saturating_sub(unused);
    }
}

/// One attached device's usbipd connection.
struct DevIo {
    stream: TcpStream,
    writer: mpsc::Sender<Vec<u8>>,
    credit: Arc<Credit>,
    closing: Arc<AtomicBool>,
}

impl DevIo {
    fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.credit.stop();
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// One connection's USB redirection: what the receive thread and the window talk to.
pub struct Link {
    devices: Mutex<ViewerDevices>,
    wake: Mutex<mpsc::Sender<Wake>>,
    poked: AtomicBool,
    /// Set when the session ends: it also cancels an open consent dialog.
    stopped: Arc<AtomicBool>,
    /// The user ended the session (Disconnect, Reconnect, quit): the reconnect window forgets the
    /// devices instead of attaching them again.
    deliberate: AtomicBool,
    host_label: String,
    host_key: Vec<u8>,
    hwnd: isize,
    pc: Mutex<PcState>,
    /// Instance ids being attached (consent, setup, import): "connecting…" before `UsbAttach`.
    pending: Mutex<HashSet<String>>,
    /// Attached devices: id → the PC device.
    attached: Mutex<BTreeMap<u32, PcDevice>>,
    /// Devices the user agreed to attach in this session (instance ids).
    consented: Mutex<HashSet<String>>,
    /// What the last menu listed, so `Cmd::UsbDevice(i)` finds its device.
    listed: Mutex<Vec<PcDevice>>,
}

impl Link {
    /// A §8 message from the host (the receive thread).
    pub fn incoming(&self, msg: UsbMsg) {
        if self.stopped.load(Ordering::SeqCst) {
            return; // the session is over: nothing reads what would queue up
        }
        self.devices.lock().unwrap().receive(msg, Instant::now());
        self.poke();
    }

    fn poke(&self) {
        if !self.poked.swap(true, Ordering::SeqCst) {
            let _ = self.wake.lock().unwrap().send(Wake::Poke);
        }
    }

    fn send(&self, w: Wake) {
        let _ = self.wake.lock().unwrap().send(w);
    }

    fn notify(&self, n: Vec<Notice>) {
        if !n.is_empty() && !self.stopped.load(Ordering::SeqCst) {
            let _ = super::uimsg::post(self.hwnd, WM_APP_USB, n);
        }
    }

    fn toast(&self, t: impl Into<String>) {
        let t = t.into();
        crate::viewer_log!("usb: {t}");
        self.notify(vec![Notice::Toast(t), Notice::Changed]);
    }

    fn host(&self) -> String {
        crate::seckey::confirm::display_safe(&self.host_label, 40)
    }
}

/// The connected session's link, for the window (menu, indicator).
static CURRENT: Mutex<Option<Arc<Link>>> = Mutex::new(None);
/// The reconnect window, across sessions.
static RECONNECT: Mutex<Option<Reconnect>> = Mutex::new(None);
/// The bound-without-rule warning shows once per launch.
static WARNED: AtomicBool = AtomicBool::new(false);

/// The managed USB policy (`usb::policy`), read now from HKLM and HKCU.
pub fn policy() -> crate::usb::policy::Policy {
    use crate::cloud::managed::registry::RegSource;
    crate::usb::policy::read(&[&RegSource::machine(), &RegSource::user()])
}

fn current() -> Option<Arc<Link>> {
    CURRENT.lock().unwrap().clone()
}

/// A connection started. `usable`: the ClientHello carried bit 18 (`usb::viewer_caps`) and this
/// session may use USB (not a Glide Cloud session); None, and nothing runs, otherwise.
/// `host_label`: the viewer's own record of the host. `host_key`: its key (the reconnect window).
pub fn connected(sender: Sender, usable: bool, host_label: String, host_key: Vec<u8>, hwnd: isize) -> Option<Arc<Link>> {
    if !usable {
        return None;
    }
    crate::viewer_log!("usb: USB redirection available in this session if the host offers it");
    let (tx, rx) = mpsc::channel();
    let link = Arc::new(Link {
        devices: Mutex::new(ViewerDevices::new(true)),
        wake: Mutex::new(tx),
        poked: AtomicBool::new(false),
        stopped: Arc::new(AtomicBool::new(false)),
        deliberate: AtomicBool::new(false),
        host_label,
        host_key,
        hwnd,
        pc: Mutex::new(PcState::default()),
        pending: Mutex::new(HashSet::new()),
        attached: Mutex::new(BTreeMap::new()),
        consented: Mutex::new(HashSet::new()),
        listed: Mutex::new(Vec::new()),
    });
    let l = link.clone();
    if let Err(e) = std::thread::Builder::new().name("glide-usb".into()).spawn(move || run(l, rx, sender)) {
        crate::viewer_log!("usb: can't start the session thread: {e}");
        return None;
    }
    *CURRENT.lock().unwrap() = Some(link.clone());
    Some(link)
}

/// The connection ended: every device goes back to Windows. `deliberate`: the user ended it
/// (only a session that dropped on its own attaches its devices again when it comes back).
pub fn disconnected(deliberate: bool) {
    if let Some(l) = CURRENT.lock().unwrap().take() {
        l.deliberate.store(deliberate, Ordering::SeqCst);
        l.stopped.store(true, Ordering::SeqCst);
        l.send(Wake::Stop);
    }
}

/// Devices attached in this session (the connection bar's mark and count).
pub fn attached_count() -> usize {
    current().map_or(0, |l| l.devices.lock().unwrap().devices().len())
}

/// The session menu's submenu: None while the host offers nothing (no item). `record`: this build
/// is the menu about to open, so `select(i)` finds the device it shows at `i`; other builds (the
/// system menu, the test dump) leave that list alone.
pub fn menu(record: bool) -> Option<UsbMenu> {
    let l = current()?;
    let offer = l.devices.lock().unwrap().offer()?;
    refresh(&l, false);
    let pc = l.pc.lock().unwrap();
    let pending = l.pending.lock().unwrap().clone();
    let views = l.devices.lock().unwrap().devices();
    let attached = l.attached.lock().unwrap().clone();
    let mut listed: Vec<PcDevice> = pc.devices.clone().unwrap_or_default();
    listed.sort_by(|a, b| a.class.group.cmp(&b.class.group).then_with(|| a.name.cmp(&b.name)));
    listed.truncate(crate::menu_model::USB_MENU_MAX);
    let policy = policy();
    let devices = listed
        .iter()
        .map(|d| {
            let mine = attached.iter().find(|(_, p)| p.instance_id.eq_ignore_ascii_case(&d.instance_id)).map(|(&id, _)| id);
            let state = match mine {
                Some(id) => Some(views.iter().any(|v| v.device == id && v.answered)),
                None if pending.contains(&d.instance_id) => Some(false),
                None => None,
            };
            let disabled = if let Some(n) = d.class.note.as_ref().filter(|_| d.class.group == Group::CantShare) {
                Some(n.clone())
            } else if !policy.allows(d.vid, d.pid) {
                Some("your organization doesn't allow this device".to_string())
            } else if d.elsewhere {
                Some("in use by another computer or WSL".to_string())
            } else if !devices::host_accepts(offer.categories, d.class.categories) {
                Some(format!("{} doesn't accept this kind of device", l.host()))
            } else {
                None
            };
            UsbMenuDevice { label: d.name.clone(), group: d.class.group, attached: state, disabled }
        })
        .collect();
    if record {
        *l.listed.lock().unwrap() = listed;
    }
    Some(UsbMenu {
        host: l.host_label.clone(),
        unavailable: offer.withdrawn().then(|| format!("{} isn't accepting USB devices now", l.host())),
        needs_usbipd: pc.usbipd_missing,
        needs_repair: pc.shared > 0 && pc.rule.as_ref().is_some_and(|r| !r.ok() && r.repairable()),
        stop_sharing: pc.rule.as_ref().filter(|r| pc.shared > 0 && !r.ok() && !r.repairable()).map(|r| r.describe()),
        hint: pc.rule.as_ref().and_then(|r| r.menu_hint(pc.shared)).map(str::to_string),
        loading: pc.devices.is_none(),
        packaged: super::packaged::is_packaged(),
        devices,
    })
}

/// `Cmd::UsbDevice(i)`: attach the device the last menu listed at `i`, or detach it.
pub fn select(i: usize) {
    let Some(l) = current() else { return };
    let Some(d) = l.listed.lock().unwrap().get(i).cloned() else { return };
    let mine = l.attached.lock().unwrap().iter().find(|(_, p)| p.instance_id.eq_ignore_ascii_case(&d.instance_id)).map(|(&id, _)| id);
    if let Some(device) = mine {
        detach(&l, device);
        return;
    }
    if !l.pending.lock().unwrap().insert(d.instance_id.clone()) {
        return; // already on its way
    }
    l.notify(vec![Notice::Changed]);
    spawn_attach(l, d, false);
}

/// The user detached a device (reason 0).
fn detach(l: &Arc<Link>, device: u32) {
    l.devices.lock().unwrap().detach(device, USB_DETACHED, "");
    if let Some(p) = l.attached.lock().unwrap().remove(&device) {
        with_reconnect(|r| r.forget(&p.instance_id));
        l.toast(format!("{} is back on this PC", crate::seckey::confirm::display_safe(&p.name, 40)));
    }
    l.poke();
}

fn with_reconnect<T>(f: impl FnOnce(&mut Reconnect) -> T) -> T {
    f(RECONNECT.lock().unwrap().get_or_insert_with(Reconnect::default))
}

fn spawn_attach(l: Arc<Link>, d: PcDevice, again: bool) {
    let id = d.instance_id.clone();
    let l2 = l.clone();
    let spawned = std::thread::Builder::new().name("glide-usb-attach".into()).spawn(move || {
        if let Err(e) = attach_flow(&l2, d, again) {
            l2.pending.lock().unwrap().remove(&id);
            if !e.is_empty() {
                l2.toast(e);
            } else {
                l2.notify(vec![Notice::Changed]);
            }
        }
    });
    if spawned.is_err() {
        l.toast("Can't attach the device: no thread");
    }
}

/// Consent, firewall check, setup if needed, import. Err: what to tell the user ("" for nothing).
fn attach_flow(l: &Arc<Link>, d: PcDevice, again: bool) -> Result<(), String> {
    let name = crate::seckey::confirm::display_safe(&d.name, 60);
    let owner = HWND(l.hwnd as *mut _);
    let fail = |why: &str| format!("Can't attach {name}: {why}");
    let offer = l.devices.lock().unwrap().offer().filter(|o| !o.withdrawn()).ok_or_else(|| fail(&format!("{} isn't accepting USB devices now", l.host())))?;
    if !devices::host_accepts(offer.categories, d.class.categories) {
        return Err(fail(&format!("{} doesn't accept this kind of device", l.host())));
    }
    // Checked again here: the reconnect window attaches without the menu.
    if !policy().allows(d.vid, d.pid) {
        return Err(fail("your organization doesn't allow this device (USBAllowedDevices)"));
    }
    if !again && !l.consented.lock().unwrap().contains(&d.instance_id) {
        let mut text = devices::consent_text(&name, &l.host());
        if let Some(n) = &d.class.note {
            text.push_str("\n\n");
            text.push_str(n);
        }
        let spec = super::prompt::PromptSpec {
            title: "Glide — attach a USB device".into(),
            t: super::prompt::PairText { text: format!("Attach {name} to {}?", l.host()), code: name.clone(), detail: text },
            confirm: "&Attach".into(),
            cancel: "Cancel".into(),
            code_pt: 14,
            on_confirm: None,
            live_code: None,
        };
        // The dialog closes by itself when the session ends.
        if !super::prompt::ask(Some(owner), spec, l.stopped.clone()).unwrap_or(false) || l.stopped.load(Ordering::SeqCst) {
            return Err(String::new());
        }
        l.consented.lock().unwrap().insert(d.instance_id.clone());
    }
    if l.stopped.load(Ordering::SeqCst) {
        return Err(String::new());
    }
    let exe = usb_setup::usbipd_exe().ok_or_else(|| fail("usbipd-win isn't installed (USB devices menu → Install usbipd-win)"))?;
    let mut status = usb_setup::rule_status(&exe, keep_wsl()).map_err(|e| fail(&e))?;
    let mut st = usb_setup::state(&exe).map_err(|e| fail(&e))?;
    let mut dev = st.by_instance(&d.instance_id).filter(|x| x.present()).cloned().ok_or_else(|| fail("it isn't plugged in"))?;
    if !dev.shared() || !status.ok() {
        if again {
            return Err(fail(&status.describe()));
        }
        if !status.repairable() {
            return Err(fail(&status.describe()));
        }
        let rule = wsl_choice(owner).ok_or_else(String::new)?;
        // The device the user picked, by vendor and product: the step checks that it is still
        // the one at that bus id (another may have been plugged in during the UAC prompt).
        let bind: Vec<Bind> = if dev.shared() { Vec::new() } else { dev.bus_id.as_deref().and_then(|b| Bind::new(b, d.vid, d.pid)).into_iter().collect() };
        if let Some(note) = usb_setup::elevate(owner, &SetupArgs { rule: Some(rule), bind: bind.clone(), ..Default::default() }).map_err(|e| fail(&e))? {
            l.toast(note);
        }
        if !bind.is_empty() {
            remember_shared(&d.instance_id);
        }
        status = usb_setup::rule_status(&exe, keep_wsl()).map_err(|e| fail(&e))?;
        st = usb_setup::state(&exe).map_err(|e| fail(&e))?;
        dev = st.by_instance(&d.instance_id).filter(|x| x.present()).cloned().ok_or_else(|| fail("it isn't plugged in"))?;
    }
    // Before every attach: nothing is imported unless the rule keeps usbipd local (§4.2).
    if !status.ok() {
        return Err(fail(&status.describe()));
    }
    if !dev.shared() {
        return Err(fail("usbipd-win didn't share it"));
    }
    if dev.attached() {
        return Err(fail("another computer or WSL is using it"));
    }
    let busid = dev.bus_id.clone().unwrap_or_default();
    // The session may have ended during setup: nothing is imported for a session that's gone.
    if l.stopped.load(Ordering::SeqCst) {
        return Err(String::new());
    }
    let (stream, mut info) = import(&busid).map_err(|e| fail(&e))?;
    if (info.vendor, info.product) != (d.vid, d.pid) {
        let _ = stream.shutdown(Shutdown::Both);
        return Err(fail(&format!("usbipd-win has {:04x}:{:04x} at that port now; pick the device again", info.vendor, info.product)));
    }
    info.name = d.name.clone();
    l.send(Wake::Imported { stream, info, pc: d });
    Ok(())
}

/// The user chose "Keep WSL working" (config `usb_keep_wsl`).
fn keep_wsl() -> bool {
    super::app::store_snapshot().config.usb_keep_wsl == Some(true)
}

/// The answer to "Keep WSL working?": as given before (config `usb_keep_wsl`), else asked now
/// when WSL runs and kept; else block everything. None: cancelled.
fn wsl_choice(owner: HWND) -> Option<WslChoice> {
    match super::app::store_snapshot().config.usb_keep_wsl {
        Some(true) => return Some(WslChoice::KeepWsl),
        Some(false) => return Some(WslChoice::BlockAll),
        None => {}
    }
    if usb_setup::wsl_subnet().is_none() {
        return Some(WslChoice::BlockAll);
    }
    let text = "WSL is running on this PC. Glide is about to add a Windows Firewall rule so that other computers can't reach usbipd-win, the USB sharing service.\n\nKeep `usbipd attach --wsl` working? Choose Yes to let WSL's network reach usbipd, or No to block everything but this PC itself.";
    // SAFETY: plain modal message box.
    let r = unsafe { MessageBoxW(Some(owner), &HSTRING::from(text), &HSTRING::from("Glide — USB sharing"), MB_YESNOCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2) };
    let choice = match r {
        IDYES => WslChoice::KeepWsl,
        IDNO => WslChoice::BlockAll,
        _ => return None,
    };
    super::app::update_store(|c| c.usb_keep_wsl = Some(choice == WslChoice::KeepWsl));
    Some(choice)
}

/// Remembers that Glide shared this device (turning the feature off offers to stop sharing it).
fn remember_shared(instance_id: &str) {
    let id = instance_id.to_string();
    super::app::update_store(|c| {
        if c.usb_shared.iter().any(|s| s.eq_ignore_ascii_case(&id)) {
            return;
        }
        // Never drop an id that is still shared: past the cap, log (turning the feature off
        // won't offer to stop sharing this one; `usbipd unbind` does).
        if c.usb_shared.len() >= crate::config::USB_SHARED_MAX {
            crate::viewer_log!("usb: not recording {id} as shared by Glide: already {} recorded", c.usb_shared.len());
            return;
        }
        c.usb_shared.push(id);
    });
}

/// `OP_REQ_IMPORT` to usbipd on 127.0.0.1: the connection and the device's fields. Only to the
/// usbipd service's own process: the port is the one it listens on, and the connection's far
/// end must be that process (another program listening there would get the device).
fn import(busid: &str) -> Result<(TcpStream, UsbDeviceInfo), String> {
    let req = usbipd::import_request(busid).ok_or("bad bus id")?;
    let pid = usb_setup::usbipd_pid()?;
    let port = usbipd::usbipd_port(&usb_setup::tcp_rows(), pid).ok_or("the USB sharing service isn't listening on this PC's loopback address, or another program is listening on its port")?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let s = TcpStream::connect_timeout(&addr, IMPORT_TIMEOUT).map_err(|e| format!("can't reach the USB sharing service ({e}); is it running?"))?;
    let ours = s.local_addr().map_err(|e| e.to_string())?.port();
    let mut server = None;
    for _ in 0..5 {
        server = usbipd::server_pid(&usb_setup::tcp_rows(), port, ours);
        if server.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if server != Some(pid) {
        let _ = s.shutdown(Shutdown::Both);
        crate::viewer_log!("usb: port {port} answered by pid {server:?}, not usbipd ({pid})");
        return Err("another program answered on the USB sharing service's port".into());
    }
    let _ = s.set_nodelay(true);
    s.set_read_timeout(Some(IMPORT_TIMEOUT)).map_err(|e| e.to_string())?;
    (&s).write_all(&req).map_err(|e| e.to_string())?;
    let mut got = Vec::new();
    loop {
        let need = usbipd::import_reply_needs(&got);
        if need == 0 {
            break;
        }
        let at = got.len();
        got.resize(at + need, 0);
        (&s).read_exact(&mut got[at..]).map_err(|e| format!("the USB sharing service didn't answer ({e})"))?;
    }
    s.set_read_timeout(None).map_err(|e| e.to_string())?;
    match usbipd::parse_import_reply(&got, busid)? {
        Import::Ok(info) => Ok((s, info)),
        Import::Refused(st) => Err(usbipd::import_refusal_text(st).to_string()),
    }
}

/// Reads the PC's devices again (on its own thread) unless it did so lately.
fn refresh(l: &Arc<Link>, force: bool) {
    {
        let mut pc = l.pc.lock().unwrap();
        if pc.reading || (!force && pc.read_at.is_some_and(|t| t.elapsed() < REFRESH_EVERY)) {
            return;
        }
        pc.reading = true;
    }
    let l = l.clone();
    let spawned = std::thread::Builder::new().name("glide-usb-list".into()).spawn(move || {
        let read = read_pc();
        let mut pc = l.pc.lock().unwrap();
        pc.reading = false;
        pc.read_at = Some(Instant::now());
        match read {
            Ok((devices, rule, shared)) => {
                pc.usbipd_missing = false;
                pc.devices = Some(devices);
                pc.rule = rule;
                pc.shared = shared;
            }
            Err(None) => {
                pc.usbipd_missing = true;
                pc.devices = Some(Vec::new());
            }
            Err(Some(e)) => {
                crate::viewer_log!("usb: can't list devices: {e}");
                pc.devices.get_or_insert_with(Vec::new);
            }
        }
        drop(pc);
        l.notify(vec![Notice::Changed]);
    });
    if spawned.is_err() {
        // Nothing to do: the next menu tries again.
    }
}

/// The PC's devices, Glide's rule and how many devices are shared. Err(None): no usbipd-win.
fn read_pc() -> Result<(Vec<PcDevice>, Option<RuleStatus>, usize), Option<String>> {
    let exe = usb_setup::usbipd_exe().ok_or(None)?;
    let st = usb_setup::state(&exe).map_err(Some)?;
    let rule = usb_setup::rule_status(&exe, keep_wsl()).ok();
    let mine: Vec<String> = current().map(|l| l.attached.lock().unwrap().values().map(|p| p.instance_id.clone()).collect()).unwrap_or_default();
    let devices = st.devices.iter().filter(|d| d.present()).map(|d| pc_device(d, &mine)).collect();
    Ok((devices, rule, st.shared().count()))
}

fn pc_device(d: &StateDevice, mine: &[String]) -> PcDevice {
    let (vid, pid) = d.vid_pid().unwrap_or_default();
    let (device_class, ifaces) = interfaces(&d.instance_id);
    // Names come from the device (its descriptors) via usbipd: shown only once made safe.
    let name = if d.description.trim().is_empty() { devices::id_string(vid, pid) } else { crate::seckey::confirm::display_safe(&d.description, 60) };
    PcDevice {
        instance_id: d.instance_id.clone(),
        name,
        vid,
        pid,
        elsewhere: d.attached() && !mine.iter().any(|m| m.eq_ignore_ascii_case(&d.instance_id)),
        class: devices::classify(vid, pid, device_class, &ifaces),
    }
}

/// The device's class and its interfaces' class triples, from the device node and its children
/// (cfgmgr32, unelevated). A device usbipd has taken over lists none: it is `Other` until it
/// comes back.
fn interfaces(instance_id: &str) -> (u8, Vec<Iface>) {
    let id: Vec<u16> = instance_id.encode_utf16().chain([0]).collect();
    let mut dn = 0u32;
    // SAFETY: `id` is NUL-terminated.
    if unsafe { CM_Locate_DevNodeW(&mut dn, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) } != CR_SUCCESS {
        return (0, Vec::new());
    }
    let (class, own) = devices::node_classes(&compatible_ids(dn));
    let mut ifaces: Vec<Iface> = own.into_iter().collect();
    let mut child = 0u32;
    // SAFETY: plain devnode walks.
    if unsafe { CM_Get_Child(&mut child, dn, 0) } == CR_SUCCESS {
        for _ in 0..32 {
            if let (_, Some(i)) = devices::node_classes(&compatible_ids(child)) {
                ifaces.push(i);
            }
            let mut next = 0u32;
            if unsafe { CM_Get_Sibling(&mut next, child, 0) } != CR_SUCCESS {
                break;
            }
            child = next;
        }
    }
    (class.unwrap_or(0), ifaces)
}

fn compatible_ids(dn: u32) -> Vec<String> {
    let mut buf = vec![0u16; 2048];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds `len` bytes.
    let r = unsafe { CM_Get_DevNode_Registry_PropertyW(dn, CM_DRP_COMPATIBLEIDS, None, Some(buf.as_mut_ptr().cast()), &mut len, 0) };
    if r != CR_SUCCESS {
        return Vec::new();
    }
    let n = (len as usize / 2).min(buf.len());
    buf[..n].split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

/// The session thread (see the module comment).
fn run(link: Arc<Link>, rx: mpsc::Receiver<Wake>, sender: Sender) {
    let mut io: HashMap<u32, DevIo> = HashMap::new();
    let mut offered = false;
    let mut refused_logged = false;
    loop {
        let deadline = link.devices.lock().unwrap().next_deadline();
        let w = match deadline {
            Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        link.poked.store(false, Ordering::SeqCst);
        let now = Instant::now();
        let mut notices = Vec::new();
        match w {
            Err(RecvTimeoutError::Timeout) | Ok(Wake::Poke) => {}
            Err(RecvTimeoutError::Disconnected) | Ok(Wake::Stop) => break,
            Ok(Wake::Imported { stream, info, pc }) => {
                link.pending.lock().unwrap().remove(&pc.instance_id);
                let r = link.devices.lock().unwrap().attach(info, pc.class.categories, now);
                match r {
                    Ok(device) => match start_io(&link, device, stream, &pc.instance_id) {
                        Some(d) => {
                            crate::viewer_log!("usb: attaching {} ({:04x}:{:04x}) as device {device}", pc.name, pc.vid, pc.pid);
                            link.attached.lock().unwrap().insert(device, pc);
                            io.insert(device, d);
                            notices.push(Notice::Changed);
                        }
                        None => link.devices.lock().unwrap().detach(device, USB_IO, "can't start"),
                    },
                    Err(reason) => notices.push(Notice::Toast(format!("Can't attach {}: {}", pc.name, reason_text(reason)))),
                }
            }
            Ok(Wake::Reply { device, bytes }) => {
                let mut d = link.devices.lock().unwrap();
                d.from_usbipd(device, &bytes, now);
                if let Some(x) = io.get(&device) {
                    x.credit.taken(bytes.len(), d.reply_room(device));
                }
            }
            Ok(Wake::Closed { device, reason, detail }) => {
                link.devices.lock().unwrap().detach(device, reason, detail);
                if let Some(x) = io.remove(&device) {
                    x.close();
                }
                if let Some(p) = link.attached.lock().unwrap().remove(&device) {
                    with_reconnect(|r| r.detached(&p.instance_id, reason));
                    let what = if reason == USB_UNPLUGGED { "was unplugged" } else { "was disconnected by the USB sharing service" };
                    notices.push(Notice::Toast(format!("{} {what}", p.name)));
                }
                notices.push(Notice::Changed);
            }
        }
        link.devices.lock().unwrap().tick(now);
        // Events, then what to write.
        loop {
            let e = link.devices.lock().unwrap().poll_event();
            let Some(e) = e else { break };
            match e {
                Event::Offered(o) => {
                    notices.push(Notice::Changed);
                    if !o.withdrawn() && !offered {
                        offered = true;
                        first_offer(&link);
                    }
                }
                Event::Answered { device } => {
                    if let Some(p) = link.attached.lock().unwrap().get(&device) {
                        notices.push(Notice::Toast(format!("{} is now on {}", crate::seckey::confirm::display_safe(&p.name, 40), link.host())));
                    }
                    notices.push(Notice::Changed);
                }
                Event::Commands { device } => {
                    let bytes = link.devices.lock().unwrap().take_commands(device);
                    if let Some(x) = io.get(&device) {
                        let _ = x.writer.send(bytes);
                    }
                }
                Event::Detached { device, reason, detail, by_host } => {
                    if let Some(x) = io.remove(&device) {
                        x.close();
                    }
                    if let Some(p) = link.attached.lock().unwrap().remove(&device) {
                        with_reconnect(|r| r.detached(&p.instance_id, reason));
                        let who = if by_host { link.host() } else { "Glide".into() };
                        crate::viewer_log!("usb: device {device} detached by {who}: reason {reason} ({})", crate::seckey::confirm::display_safe(&detail, 80));
                        let name = crate::seckey::confirm::display_safe(&p.name, 40);
                        notices.push(Notice::Toast(if by_host && reason == USB_DETACHED {
                            format!("{name} is back on this PC")
                        } else {
                            format!("{name} is back on this PC ({})", reason_text(reason))
                        }));
                    }
                    notices.push(Notice::Changed);
                }
            }
        }
        link.notify(notices);
        // Control messages first, then UsbData by priority (§8.4).
        loop {
            let ctl = link.devices.lock().unwrap().poll_control();
            let (msg, bulk) = match ctl {
                Some(m) => (m, false),
                None => match link.devices.lock().unwrap().poll_data() {
                    Some((m, urgent)) => (m, !urgent),
                    None => break,
                },
            };
            let pt = msg.encode();
            let r = if bulk { sender.send_bulk_plaintext(&pt) } else { sender.send_plaintext(&pt) };
            match r {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    if !refused_logged {
                        crate::viewer_log!("usb: not allowed in this session ({msg:?})");
                        refused_logged = true;
                    }
                }
                Err(_) => break,
            }
        }
        // A device detached from the window (the user, the switch) closes its usbipd connection
        // here: Windows gets it back.
        let d = link.devices.lock().unwrap();
        io.retain(|&device, x| {
            let keep = d.is_attached(device);
            if !keep {
                x.close();
            }
            keep
        });
        // What each reader may read now (acks and sends change it).
        for (&device, x) in &io {
            x.credit.set_room(d.reply_room(device));
        }
    }
    // Session end (§8.3): every device goes back to Windows; answered ones are remembered, but
    // never one that is NotByDefault or whose configuration (as the gate saw it) has a boot
    // keyboard or mouse, or storage.
    let views = link.devices.lock().unwrap().devices();
    let attached = std::mem::take(&mut *link.attached.lock().unwrap());
    let keep: Vec<Remembered> = views
        .iter()
        .filter(|v| v.answered && !v.boot_or_storage)
        .filter_map(|v| attached.get(&v.device))
        .filter(|p| p.class.group != Group::NotByDefault)
        .map(|p| Remembered { instance_id: p.instance_id.clone(), name: p.name.clone() })
        .collect();
    if link.deliberate.load(Ordering::SeqCst) {
        with_reconnect(Reconnect::clear);
    } else {
        with_reconnect(|r| r.dropped(&link.host_key, keep, Instant::now()));
    }
    for (_, x) in io.drain() {
        x.close();
    }
    crate::viewer_log!("usb: session ended");
}

/// The host's first offer: read the device list, warn about devices shared without the rule
/// (once per launch), and attach again what the reconnect window remembers.
fn first_offer(link: &Arc<Link>) {
    refresh(link, true);
    let again = with_reconnect(|r| r.take_for(&link.host_key, Instant::now()));
    let l = link.clone();
    let _ = std::thread::Builder::new().name("glide-usb-check".into()).spawn(move || {
        let Some(exe) = usb_setup::usbipd_exe() else { return };
        let st = match usb_setup::state(&exe) {
            Ok(s) => s,
            Err(e) => return crate::viewer_log!("usb: {e}"),
        };
        if let Ok(status) = usb_setup::rule_status(&exe, keep_wsl()) {
            if let Some(w) = fwrule::bound_warning(st.shared().count(), &status) {
                if !WARNED.swap(true, Ordering::SeqCst) {
                    l.toast(w);
                }
            }
        }
        let mine: Vec<String> = Vec::new();
        for r in again {
            let Some(d) = st.by_instance(&r.instance_id).filter(|d| d.present()) else { continue };
            let pc = pc_device(d, &mine);
            if pc.class.group == Group::NotByDefault || !l.pending.lock().unwrap().insert(pc.instance_id.clone()) {
                continue;
            }
            crate::viewer_log!("usb: attaching {} again (reconnect)", pc.name);
            spawn_attach(l.clone(), pc, true);
        }
    });
}

/// Starts the reader and writer threads for an imported device.
fn start_io(link: &Arc<Link>, device: u32, stream: TcpStream, instance_id: &str) -> Option<DevIo> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let credit = Arc::new(Credit::default());
    credit.set_room(link.devices.lock().unwrap().reply_room(device));
    let closing = Arc::new(AtomicBool::new(false));
    let mut w = stream.try_clone().ok()?;
    let mut r = stream.try_clone().ok()?;
    std::thread::Builder::new()
        .name("glide-usb-tx".into())
        .spawn(move || {
            while let Ok(b) = rx.recv() {
                if w.write_all(&b).is_err() {
                    let _ = w.shutdown(Shutdown::Both);
                    return;
                }
            }
        })
        .ok()?;
    let (l, c, cl, instance) = (link.clone(), credit.clone(), closing.clone(), instance_id.to_string());
    std::thread::Builder::new()
        .name("glide-usb-rx".into())
        .spawn(move || {
            let mut buf = vec![0u8; READ_MAX];
            loop {
                let Some(n) = c.reserve(READ_MAX) else { return };
                match r.read(&mut buf[..n]) {
                    Ok(k) if k > 0 => {
                        c.unreserve(n - k);
                        l.send(Wake::Reply { device, bytes: buf[..k].to_vec() });
                    }
                    _ => {
                        c.unreserve(n);
                        if cl.load(Ordering::SeqCst) {
                            return; // we closed it
                        }
                        // Unplugged (its bus id is gone), or usbipd ended the connection.
                        let gone = usb_setup::usbipd_exe().and_then(|e| usb_setup::state(&e).ok()).is_some_and(|s| !s.by_instance(&instance).is_some_and(|d| d.present()));
                        let (reason, detail) = if gone { (USB_UNPLUGGED, "unplugged") } else { (USB_IO, "the USB sharing service closed the connection") };
                        l.send(Wake::Closed { device, reason, detail });
                        return;
                    }
                }
            }
        })
        .ok()?;
    Some(DevIo { stream, writer: tx, credit, closing })
}

/// Menu: install usbipd-win (winget, else the release page), after saying what it is.
pub fn install(owner: HWND) {
    if super::packaged::is_packaged() {
        return message(owner, crate::usb::setup::exit_text(Some(crate::usb::setup::EXIT_PACKAGED)));
    }
    let text = super::approval::with_note(&format!("{}\n\nInstall it now?", usbipd::ABOUT));
    // SAFETY: plain modal message box.
    let r = unsafe { MessageBoxW(Some(owner), &HSTRING::from(text), &HSTRING::from("Glide — USB sharing"), MB_OKCANCEL | MB_ICONINFORMATION) };
    if r != IDOK {
        return;
    }
    let (file, params) = match usb_setup::winget_exe() {
        Some(w) => (w.to_string_lossy().into_owned(), usbipd::winget_install_args().join(" ")),
        None => (usbipd::RELEASES_URL.to_string(), String::new()),
    };
    crate::viewer_log!("usb: installing usbipd-win: {file} {params}");
    // SAFETY: strings outlive the call.
    unsafe { ShellExecuteW(Some(owner), &HSTRING::from("open"), &HSTRING::from(file), &HSTRING::from(params), PCWSTR::null(), SW_SHOWNORMAL) };
    if let Some(l) = current() {
        l.pc.lock().unwrap().read_at = None;
    }
}

/// A plain modal message.
fn message(owner: HWND, text: &str) {
    // SAFETY: plain modal message box.
    unsafe { MessageBoxW(Some(owner), &HSTRING::from(text), &HSTRING::from("Glide — USB sharing"), MB_OK | MB_ICONINFORMATION) };
}

/// Tells the user: a toast while a session runs, else a message.
fn report(owner: HWND, text: String) {
    match current() {
        Some(l) => l.toast(text),
        None => {
            crate::viewer_log!("usb: {text}");
            message(owner, &text);
        }
    }
}

/// Menu: repair Glide's rule for usbipd (one UAC prompt).
pub fn repair(owner: HWND) {
    let owner_raw = owner.0 as isize;
    let _ = std::thread::Builder::new().name("glide-usb-repair".into()).spawn(move || repair_now(HWND(owner_raw as *mut _)));
}

/// Repairs the rule now (this thread waits for the elevated step) and says how it went.
fn repair_now(owner: HWND) {
    let Some(rule) = wsl_choice(owner) else { return };
    let text = match usb_setup::elevate(owner, &SetupArgs { rule: Some(rule), ..Default::default() }) {
        Ok(None) => "USB sharing repaired: usbipd is reachable from this PC only".to_string(),
        Ok(Some(note)) => format!("USB sharing repaired. {note}"),
        Err(e) => format!("USB sharing: {e}"),
    };
    report(owner, text);
    if let Some(l) = current() {
        refresh(&l, true);
    }
}

/// Devices Glide shared and the rule isn't in effect (§4.2 rule 3): checked on a thread of its
/// own when the app starts (`once`: at most one warning per launch, here and in a session) and
/// each time Settings opens. Offers Repair and Stop sharing.
pub fn check_shared(owner: HWND, once: bool) {
    if super::packaged::is_packaged() || super::app::store_snapshot().config.usb_shared.is_empty() {
        return;
    }
    let owner_raw = owner.0 as isize;
    let _ = std::thread::Builder::new().name("glide-usb-warn".into()).spawn(move || {
        let owner = HWND(owner_raw as *mut _);
        let Some(exe) = usb_setup::usbipd_exe() else { return };
        let st = match usb_setup::state(&exe) {
            Ok(s) => s,
            Err(e) => return crate::viewer_log!("usb: {e}"),
        };
        let status = match usb_setup::rule_status(&exe, keep_wsl()) {
            Ok(s) => s,
            Err(e) => RuleStatus::Wrong(e),
        };
        let Some(w) = fwrule::bound_warning(st.shared().count(), &status) else { return };
        crate::viewer_log!("usb: {w}");
        if once && WARNED.swap(true, Ordering::SeqCst) {
            return;
        }
        // Repair can't help when Windows Firewall is off or another firewall is in charge.
        let buttons: &[(i32, &str)] = if status.repairable() { &[(ID_REPAIR, "&Repair"), (ID_STOP_SHARING, "&Stop sharing")] } else { &[(ID_STOP_SHARING, "&Stop sharing")] };
        match choose(owner, "Shared USB devices aren't protected", &w, buttons) {
            Some(ID_REPAIR) => repair_now(owner),
            Some(ID_STOP_SHARING) => stop_sharing(owner, false),
            _ => {}
        }
    });
}

const ID_REPAIR: i32 = 100;
const ID_STOP_SHARING: i32 = 101;

/// A warning with `buttons` and Not now. The button pressed, or None.
fn choose(owner: HWND, heading: &str, body: &str, buttons: &[(i32, &str)]) -> Option<i32> {
    use windows::Win32::UI::Controls::*;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let (title, heading, body, later) = (wide("Glide — USB sharing"), wide(heading), wide(body), wide("&Not now"));
    let labels: Vec<Vec<u16>> = buttons.iter().map(|(_, l)| wide(l)).collect();
    let mut b: Vec<TASKDIALOG_BUTTON> = buttons.iter().zip(&labels).map(|((id, _), l)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: PCWSTR(l.as_ptr()) }).collect();
    b.push(TASKDIALOG_BUTTON { nButtonID: IDCANCEL.0, pszButtonText: PCWSTR(later.as_ptr()) });
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: TD_WARNING_ICON },
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(body.as_ptr()),
        cButtons: b.len() as u32,
        pButtons: b.as_ptr(),
        nDefaultButton: IDCANCEL.0,
        ..Default::default()
    };
    let mut pressed = 0i32;
    // SAFETY: every pointer in `config` outlives the modal call.
    unsafe { TaskDialogIndirect(&config, Some(&mut pressed), None, None) }.ok()?;
    buttons.iter().any(|(id, _)| *id == pressed).then_some(pressed)
}

/// Settings turned USB redirection off: offer to stop sharing the devices Glide shared (one UAC
/// prompt), so nothing stays reachable on usbipd's port.
pub fn turned_off(owner: HWND) {
    if let Some(l) = CURRENT.lock().unwrap().take() {
        // Detach everything now (reason 1) and stop: the menu item goes with it.
        let ids: Vec<u32> = l.devices.lock().unwrap().devices().iter().map(|d| d.device).collect();
        for device in ids {
            l.devices.lock().unwrap().detach(device, USB_NOT_ENABLED, "turned off on this PC");
        }
        l.attached.lock().unwrap().clear();
        l.poke();
        l.deliberate.store(true, Ordering::SeqCst);
        l.stopped.store(true, Ordering::SeqCst);
        l.send(Wake::Stop);
    }
    if super::app::store_snapshot().config.usb_shared.is_empty() {
        return;
    }
    let owner_raw = owner.0 as isize;
    let _ = std::thread::Builder::new().name("glide-usb-unbind".into()).spawn(move || stop_sharing(HWND(owner_raw as *mut _), true));
}

/// `Cmd::UsbStopSharing`: stop sharing the devices Glide shared, after asking.
pub fn stop_sharing_cmd(owner: HWND) {
    let owner_raw = owner.0 as isize;
    let _ = std::thread::Builder::new().name("glide-usb-unbind".into()).spawn(move || {
        let owner = HWND(owner_raw as *mut _);
        stop_sharing(owner, true);
        if let Some(l) = current() {
            refresh(&l, true);
        }
    });
}

/// Stops sharing the devices Glide shared (config `usb_shared`), by persisted GUID (a device
/// that's unplugged now is still shared, and has no bus id): one UAC prompt. `ask`: confirm first.
/// Forgets only the ids usbipd no longer shares afterwards.
fn stop_sharing(owner: HWND, ask: bool) {
    if super::packaged::is_packaged() {
        return report(owner, crate::usb::setup::exit_text(Some(crate::usb::setup::EXIT_PACKAGED)).to_string());
    }
    let shared = super::app::store_snapshot().config.usb_shared;
    let Some(exe) = usb_setup::usbipd_exe() else { return };
    let Ok(st) = usb_setup::state(&exe) else { return };
    let still = |st: &usbipd::State, id: &str| st.by_instance(id).filter(|d| d.shared()).and_then(|d| d.persisted_guid.clone()).filter(|g| crate::usb::setup::valid_guid(g));
    let mut guids: Vec<String> = shared.iter().filter_map(|i| still(&st, i)).collect();
    let settle = |st: &usbipd::State| super::app::update_store(|c| c.usb_shared.retain(|i| still(st, i).is_some()));
    if guids.is_empty() {
        return settle(&st);
    }
    if guids.len() > crate::usb::setup::MAX_DEVICES {
        crate::viewer_log!("usb: stop sharing: {} devices; the first {} now, the rest next time", guids.len(), crate::usb::setup::MAX_DEVICES);
        guids.truncate(crate::usb::setup::MAX_DEVICES);
    }
    if ask {
        let n = guids.len();
        let text = format!("Glide shared {n} USB device{} with usbipd-win for the Mac. Stop sharing {} now?", if n == 1 { "" } else { "s" }, if n == 1 { "it" } else { "them" });
        // SAFETY: plain modal message box.
        let r = unsafe { MessageBoxW(Some(owner), &HSTRING::from(text), &HSTRING::from("Glide — USB sharing"), MB_YESNO | MB_ICONQUESTION) };
        if r != IDYES {
            return;
        }
    }
    if let Err(e) = usb_setup::elevate(owner, &SetupArgs { unbind_guid: guids, ..Default::default() }) {
        report(owner, format!("USB sharing: {e}"));
    }
    // Whatever the step did: read usbipd again and keep every id it still shares.
    match usb_setup::state(&exe) {
        Ok(st) => settle(&st),
        Err(e) => crate::viewer_log!("usb: stop sharing: {e}"),
    }
}

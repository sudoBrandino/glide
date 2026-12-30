//! The viewer's context menu as data: commands, their ids, labels with hotkey hints, and the
//! checked/enabled state for a given `MenuState`. `win::menu` turns this into a Win32 popup (and
//! the window's system menu); keeping it pure makes the contents unit-testable on any OS.

use crate::bitrate::BitratePreset;
use crate::power::Action;
use crate::protocol::{HostType, Mode, DISPLAY_PREF_AUTOMATIC, DISPLAY_PREF_CRISP, DISPLAY_PREF_MANUAL, DISPLAY_PREF_RETINA, DISPLAY_PREF_SMOOTH};
use crate::view_size::StreamResolution;

/// The Glide on the other computer, if it is older (`viewer::host_app`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostUpdate {
    /// From this version.
    Offer(String),
    /// Under way.
    Busy(String),
    /// Something else updates it there.
    Info(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cmd {
    ModeFast,
    ModeHybrid,
    ModeSharp,
    DisplayAutomatic,
    DisplayCrisp,
    DisplayRetina,
    DisplaySmooth,
    DisplayManual,
    SendSpotlight,
    SendMissionControl,
    SendAppSwitcher,
    SendForceQuit,
    SendLockScreen,
    SendScreenshot,
    ToggleMute,
    ToggleClipboard,
    ToggleHud,
    ToggleFullscreen,
    ToggleKeyboard,
    PinBar,
    RefreshPicture,
    Reconnect,
    Disconnect,
    Connect,
    Settings,
    /// File transfer (PROTOCOL.md §6): pick files (multi-select) → Mac.
    SendFiles,
    /// System menu only: open the full Glide menu at the cursor.
    OpenMenu,
    /// Pick folders → Mac.
    SendFolder,
    /// FilePull: the files copied in Finder (= Ctrl+Alt+Shift+V).
    ReceiveFiles,
    CancelFiles,
    OpenReceived,
    /// Latency test mode (docs/LATENCY.md).
    LatencyTest,
    /// Stream the host's default Mac display (SelectDisplay 0, PROTOCOL.md §3.5).
    ShowDefaultDisplay,
    /// Stream the Mac display at this index of the host's DisplayList (ids are dynamic; see `id`).
    ShowDisplay(u8),
    /// Input submenu: Ctrl → Command / Win → Control on or off.
    ToggleCtrlAsCmd,
    /// Input submenu: invert scrolling.
    ToggleNaturalScroll,
    /// Input submenu: relative mouse (pointer lock, PROTOCOL.md §3.6).
    ToggleRelativeMouse,
    /// The setup dialog (Mac address, firewall, start at sign-in, install).
    /// Not in a menu any more (*Computers…* opens the same window); the ids after it stay.
    SetUp,
    /// The Connections window (saved Macs: switch, add, edit, remove).
    Connections,
    /// Stream resolution: match the window, at most 2560 or at most 1920 wide.
    ResolutionWindow,
    Resolution2560,
    Resolution1920,
    /// Display submenu: stream the next Mac display to the right (= Ctrl+Alt+Shift+→).
    NextDisplay,
    /// Display submenu: stream the previous Mac display to the left (= Ctrl+Alt+Shift+←).
    PrevDisplay,
    /// "Use this PC's security keys on <host>" for this session (PROTOCOL.md §7, ssh-agent).
    ToggleSecurityKeys,
    /// USB devices submenu: attach (or, when attached, detach) the PC device at this index of
    /// `UsbMenu::devices` (PROTOCOL.md §8).
    UsbDevice(u8),
    /// USB devices submenu: install usbipd-win (winget, or the release page).
    UsbInstall,
    /// USB devices submenu: repair Glide's firewall rule for usbipd (one UAC prompt).
    UsbRepair,
    /// USB devices submenu: stop sharing the devices Glide shared (one UAC prompt), when Repair
    /// can't help (Windows Firewall off, another firewall in charge).
    UsbStopSharing,
    /// Display submenu: every display at once, each in a window of its own (PROTOCOL.md §13).
    ShowAllDisplays,
    /// Power submenu (PROTOCOL.md §12.2): what the host offers.
    PowerLock,
    PowerSleep,
    PowerSignOut,
    PowerRestart,
    PowerShutDown,
    /// The host's own screens go black (§12.4).
    TogglePrivacy,
    /// This computer's microphone, for programs on the host, in this session (PROTOCOL.md §14).
    ToggleMicrophone,
    /// A newer Glide on the other computer (PROTOCOL.md §3.11).
    UpdateHost,
    /// This computer's clipboard, typed there as if by hand (`viewer::typing`).
    TypeClipboard,
    Bitrate(BitratePreset),
}

// New commands go at the end: ids are positions in this list.
const ALL: [Cmd; 61] = [
    Cmd::ModeFast,
    Cmd::ModeHybrid,
    Cmd::ModeSharp,
    Cmd::DisplayAutomatic,
    Cmd::DisplayCrisp,
    Cmd::DisplayRetina,
    Cmd::DisplaySmooth,
    Cmd::DisplayManual,
    Cmd::SendSpotlight,
    Cmd::SendMissionControl,
    Cmd::SendAppSwitcher,
    Cmd::SendForceQuit,
    Cmd::SendLockScreen,
    Cmd::SendScreenshot,
    Cmd::ToggleMute,
    Cmd::ToggleClipboard,
    Cmd::ToggleHud,
    Cmd::ToggleFullscreen,
    Cmd::ToggleKeyboard,
    Cmd::PinBar,
    Cmd::RefreshPicture,
    Cmd::Reconnect,
    Cmd::Disconnect,
    Cmd::Connect,
    Cmd::Settings,
    Cmd::SendFiles,
    Cmd::OpenMenu,
    Cmd::SendFolder,
    Cmd::ReceiveFiles,
    Cmd::CancelFiles,
    Cmd::OpenReceived,
    Cmd::LatencyTest,
    Cmd::ShowDefaultDisplay,
    Cmd::ToggleCtrlAsCmd,
    Cmd::ToggleNaturalScroll,
    Cmd::ToggleRelativeMouse,
    Cmd::SetUp,
    Cmd::Connections,
    Cmd::ResolutionWindow,
    Cmd::Resolution2560,
    Cmd::Resolution1920,
    Cmd::NextDisplay,
    Cmd::PrevDisplay,
    Cmd::ToggleSecurityKeys,
    Cmd::UsbInstall,
    Cmd::UsbRepair,
    Cmd::UsbStopSharing,
    Cmd::ShowAllDisplays,
    Cmd::PowerLock,
    Cmd::PowerSleep,
    Cmd::PowerSignOut,
    Cmd::PowerRestart,
    Cmd::PowerShutDown,
    Cmd::TogglePrivacy,
    Cmd::ToggleMicrophone,
    Cmd::UpdateHost,
    Cmd::TypeClipboard,
    Cmd::Bitrate(BitratePreset::Automatic),
    Cmd::Bitrate(BitratePreset::LowLatency),
    Cmd::Bitrate(BitratePreset::Balanced),
    Cmd::Bitrate(BitratePreset::HighDetail),
];

/// Menu ids: 0x2000 + 16·index. Low nibble zero and below 0xF000, so the same ids work as
/// WM_SYSCOMMAND values in the window's system menu.
const ID_BASE: u32 = 0x2000;
/// `ShowDisplay(i)`: 0xE000 + 16·i (≤ 0xEFF0, still below the system's SC_* range).
const DISPLAY_ID_BASE: u32 = 0xE000;
/// `UsbDevice(i)`: 0xD000 + 16·i, i < `USB_MENU_MAX`.
const USB_ID_BASE: u32 = 0xD000;
/// Devices the USB submenu lists at most.
pub const USB_MENU_MAX: usize = 64;

impl Cmd {
    pub fn id(self) -> u32 {
        if let Cmd::ShowDisplay(i) = self {
            return DISPLAY_ID_BASE + 16 * i as u32;
        }
        if let Cmd::UsbDevice(i) = self {
            return USB_ID_BASE + 16 * (i as u32 % USB_MENU_MAX as u32);
        }
        ID_BASE + 16 * ALL.iter().position(|c| *c == self).unwrap() as u32
    }
    pub fn from_id(id: u32) -> Option<Cmd> {
        if (DISPLAY_ID_BASE..0xF000).contains(&id) {
            return id.is_multiple_of(16).then(|| Cmd::ShowDisplay(((id - DISPLAY_ID_BASE) / 16) as u8));
        }
        if (USB_ID_BASE..USB_ID_BASE + 16 * USB_MENU_MAX as u32).contains(&id) {
            return id.is_multiple_of(16).then(|| Cmd::UsbDevice(((id - USB_ID_BASE) / 16) as u8));
        }
        let off = id.checked_sub(ID_BASE)?;
        if off % 16 != 0 {
            return None;
        }
        ALL.get((off / 16) as usize).copied()
    }
    /// Name for the `GLIDE_TEST_ACTIONS=menu:<name>` test hook.
    pub fn name(self) -> String {
        format!("{self:?}").to_ascii_lowercase()
    }
    pub fn from_name(s: &str) -> Option<Cmd> {
        let s = s.trim().to_ascii_lowercase();
        if let Some(i) = s.strip_prefix("showdisplay(").and_then(|r| r.strip_suffix(')')).and_then(|n| n.parse().ok()) {
            return Some(Cmd::ShowDisplay(i));
        }
        if let Some(i) = s.strip_prefix("usbdevice(").and_then(|r| r.strip_suffix(')')).and_then(|n| n.parse().ok()) {
            return Some(Cmd::UsbDevice(i));
        }
        ALL.iter().copied().find(|c| c.name() == s)
    }
    pub fn mode(self) -> Option<Mode> {
        match self {
            Cmd::ModeFast => Some(Mode::Fast),
            Cmd::ModeHybrid => Some(Mode::Hybrid),
            Cmd::ModeSharp => Some(Mode::Sharp),
            _ => None,
        }
    }
    pub fn stream_resolution(self) -> Option<StreamResolution> {
        match self {
            Cmd::ResolutionWindow => Some(StreamResolution::Window),
            Cmd::Resolution2560 => Some(StreamResolution::Max2560),
            Cmd::Resolution1920 => Some(StreamResolution::Max1920),
            _ => None,
        }
    }
    pub fn power(self) -> Option<Action> {
        Some(match self {
            Cmd::PowerLock => Action::Lock,
            Cmd::PowerSleep => Action::Sleep,
            Cmd::PowerSignOut => Action::SignOut,
            Cmd::PowerRestart => Action::Restart,
            Cmd::PowerShutDown => Action::ShutDown,
            _ => return None,
        })
    }
    /// SetDisplayPreference value.
    pub fn display_pref(self) -> Option<u8> {
        match self {
            Cmd::DisplayAutomatic => Some(DISPLAY_PREF_AUTOMATIC),
            Cmd::DisplayCrisp => Some(DISPLAY_PREF_CRISP),
            Cmd::DisplayRetina => Some(DISPLAY_PREF_RETINA),
            Cmd::DisplaySmooth => Some(DISPLAY_PREF_SMOOTH),
            Cmd::DisplayManual => Some(DISPLAY_PREF_MANUAL),
            _ => None,
        }
    }
}

// HID usages (keyboard page) for the Mac shortcuts. On the Mac side GUI = Command.
const CTRL: u16 = 0xE0;
const SHIFT: u16 = 0xE1;
const OPT: u16 = 0xE2;
const CMD: u16 = 0xE3;

/// The key sequence for a "Send to Mac" command: modifiers down, key down, key up, modifiers up
/// (reverse order). Usages are Mac-side (sent as-is, no Ctrl→Cmd remap).
pub fn mac_shortcut(c: Cmd) -> Option<Vec<(u16, bool)>> {
    let keys: &[u16] = match c {
        Cmd::SendSpotlight => &[CMD, 0x2C],            // Cmd+Space
        Cmd::SendMissionControl => &[CTRL, 0x52],      // Ctrl+Up
        Cmd::SendAppSwitcher => &[CMD, 0x2B],          // Cmd+Tab
        Cmd::SendForceQuit => &[CMD, OPT, 0x29],       // Cmd+Opt+Esc
        Cmd::SendLockScreen => &[CTRL, CMD, 0x14],     // Ctrl+Cmd+Q
        Cmd::SendScreenshot => &[CMD, SHIFT, 0x22],    // Cmd+Shift+5
        _ => return None,
    };
    let mut v: Vec<(u16, bool)> = keys.iter().map(|&k| (k, true)).collect();
    v.extend(keys.iter().rev().map(|&k| (k, false)));
    Some(v)
}

/// Mac display info from the host (DisplayInfo, PROTOCOL.md §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DisplayInfo {
    pub preference: u8,
    pub mode_w: u16,
    pub mode_h: u16,
    pub hidpi: bool,
}

impl DisplayInfo {
    pub fn describe(&self) -> String {
        if self.mode_w == 0 {
            return "unknown".into();
        }
        format!("{}×{}{}", self.mode_w, self.mode_h, if self.hidpi { " Retina" } else { "" })
    }
}

pub fn display_pref_name(p: u8) -> &'static str {
    match p {
        DISPLAY_PREF_AUTOMATIC => "automatic",
        DISPLAY_PREF_CRISP => "crisp",
        DISPLAY_PREF_SMOOTH => "smooth",
        DISPLAY_PREF_RETINA => "retina",
        DISPLAY_PREF_MANUAL => "don't change",
        _ => "?",
    }
}

/// Tells the user what they chose for the host's display.
pub fn display_pref_note(host: Option<HostType>, p: u8) -> String {
    if HostType::is_mac(host) {
        return format!("Mac display: {}", display_pref_name(p));
    }
    let what = match p {
        DISPLAY_PREF_AUTOMATIC => "fits this one",
        DISPLAY_PREF_CRISP => "text at 100 %",
        DISPLAY_PREF_SMOOTH => "text at 150 %",
        DISPLAY_PREF_RETINA => "text at 200 %",
        _ => "stays as it is",
    };
    format!("Screen of {}: {what}", HostType::the(host))
}

/// Everything the menu needs to know.
#[derive(Debug, Clone, Default)]
pub struct MenuState {
    pub host_name: String,
    /// What the host says it is (§3.8); None = it doesn't say (before 0.9.6).
    pub host_type: Option<HostType>,
    pub connected: bool,
    /// Tray "Disconnect" / menu Disconnect: not connecting until Connect.
    pub paused: bool,
    pub mode: Option<Mode>,
    pub bitrate_preset: BitratePreset,
    pub stream_resolution: StreamResolution,
    pub has444: bool,
    /// None = the host never sent DisplayInfo (old host): submenu disabled.
    pub display: Option<DisplayInfo>,
    /// None = audio disabled (--no-audio); Some(muted).
    pub audio_muted: Option<bool>,
    /// None = the connected host takes no microphone (no item); Some(on for this session).
    pub microphone: Option<bool>,
    pub clipboard_on: bool,
    /// Typing the clipboard there: None = not with this host or in this session (no item); Some(possible now).
    pub types_clipboard: Option<bool>,
    pub hud: bool,
    pub fullscreen: bool,
    pub keyboard_released: bool,
    pub bar_pinned: bool,
    /// File transfer is on in this viewer (config `file_transfer`).
    pub files_on: bool,
    /// The connected host accepts files (FileCaps bit 0).
    pub file_transfer: bool,
    /// The connected host can send files (FileCaps bit 1: "Receive files copied on the Mac").
    pub file_pull: bool,
    /// A file transfer is running (or queued).
    pub files_busy: bool,
    /// Latency test mode is on (Ctrl+Alt+Shift+L).
    pub latency_test: bool,
    /// The Mac's displays (DisplayList, §3.5); None = this host doesn't support choosing.
    pub displays: Option<crate::displays::DisplayState>,
    /// Every display at once (§13): None = not possible with this host, or it has only one display.
    pub all_displays: Option<bool>,
    /// The displays that have a window then.
    pub open_displays: Vec<u32>,
    /// Ctrl → Command, Win → Control.
    pub ctrl_as_cmd: bool,
    pub natural_scrolling: bool,
    /// None = the connected host doesn't take relative motion (or not connected); Some(on).
    pub relative_mouse: Option<bool>,
    /// Security-key forwarding (SECURITY_KEYS.md §7.2 requirement 1): None = the connected host
    /// doesn't offer it (or this PC doesn't allow it): no item. Some((the host's name as this
    /// viewer saved it, on for this session)).
    pub security_keys: Option<(String, bool)>,
    /// USB redirection (PROTOCOL.md §8): None = this PC's switch is off or not connected (no
    /// item); else the submenu's contents.
    pub usb: Option<UsbMenu>,
    /// Power commands and the privacy screen; None = the connected host offers neither.
    pub power: Option<PowerMenu>,
    /// The Glide on the other computer is older, or is being updated.
    pub host_update: Option<HostUpdate>,
}

/// What the connected host offers (PROTOCOL.md §12).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PowerMenu {
    /// Its power commands, and whether they ask first.
    pub actions: Vec<(Action, bool)>,
    /// None: this host has no privacy screen. Some(on).
    pub hidden: Option<bool>,
}

/// The "USB devices on <host>" submenu (USB_REDIRECTION.md §2.2): the picker's groups.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsbMenu {
    /// The host as this viewer saved it.
    pub host: String,
    /// Why nothing can be attached now (the Mac can't present devices, …), or None.
    pub unavailable: Option<String>,
    /// usbipd-win isn't installed: offer it.
    pub needs_usbipd: bool,
    /// Glide's firewall rule for usbipd isn't in effect: offer Repair.
    pub needs_repair: bool,
    /// Devices are shared and Repair can't protect them (the reason): offer Stop sharing only.
    pub stop_sharing: Option<String>,
    /// A note that blocks nothing ("WSL can't reach usbipd until you Repair"): shown with Repair.
    pub hint: Option<String>,
    /// The device list hasn't been read yet.
    pub loading: bool,
    /// The Microsoft Store package: it can't run the elevated setup step, so it offers neither
    /// Install nor Repair, and says so.
    pub packaged: bool,
    /// `Cmd::UsbDevice(i)` is `devices[i]`.
    pub devices: Vec<UsbMenuDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbMenuDevice {
    pub label: String,
    pub group: crate::usb::devices::Group,
    /// None: not attached; Some(false): connecting; Some(true): attached.
    pub attached: Option<bool>,
    /// Why it can't be attached (greyed out), or None.
    pub disabled: Option<String>,
}

fn usb_items(u: &UsbMenu, live: bool) -> Vec<Item> {
    use crate::usb::devices::Group;
    let mut v = Vec::new();
    if let Some(why) = &u.unavailable {
        v.push(Item::Info(why.clone()));
    }
    if u.needs_usbipd && u.packaged {
        v.push(Item::Info("usbipd-win isn't installed (the Microsoft Store version can't set up USB sharing)".into()));
    } else if u.needs_usbipd {
        v.push(cmd(Cmd::UsbInstall, "&Install usbipd-win (USB sharing)…", false, true));
    }
    if u.needs_repair && u.packaged {
        v.push(Item::Info("Glide's firewall rule for usbipd isn't in effect (the Microsoft Store version can't repair it)".into()));
    } else if u.needs_repair {
        v.push(cmd(Cmd::UsbRepair, "&Repair USB sharing (firewall)…", false, true));
    }
    if let Some(why) = u.stop_sharing.as_ref().filter(|_| !u.packaged) {
        v.push(Item::Info(crate::seckey::confirm::display_safe(why, 120)));
        v.push(cmd(Cmd::UsbStopSharing, "&Stop sharing USB devices…", false, true));
    }
    if let Some(hint) = u.hint.as_ref().filter(|_| !u.packaged && !u.needs_repair) {
        v.push(Item::Info(hint.clone()));
        v.push(cmd(Cmd::UsbRepair, "&Repair USB sharing (firewall)…", false, true));
    }
    let usable = live && u.unavailable.is_none() && !u.needs_usbipd;
    let entry = |i: usize, d: &UsbMenuDevice| {
        let mut label = crate::seckey::confirm::display_safe(&d.label, 60).replace('&', "&&");
        if d.attached == Some(false) {
            label.push_str(" — connecting…");
        } else if let Some(why) = d.disabled.as_ref().filter(|_| d.attached.is_none()) {
            label.push_str(&format!(" — {why}"));
        }
        let enabled = usable && (d.attached.is_some() || d.disabled.is_none());
        cmd(Cmd::UsbDevice(i as u8), &label, d.attached.is_some(), enabled)
    };
    let listed: Vec<(usize, &UsbMenuDevice)> = u.devices.iter().enumerate().take(USB_MENU_MAX).collect();
    let first: Vec<Item> = listed.iter().filter(|(_, d)| matches!(d.group, Group::SecurityKey | Group::SmartCard)).map(|&(i, d)| entry(i, d)).collect();
    let rest: Vec<Item> = listed.iter().filter(|(_, d)| !matches!(d.group, Group::SecurityKey | Group::SmartCard)).map(|&(i, d)| entry(i, d)).collect();
    if !v.is_empty() && (!first.is_empty() || !rest.is_empty() || u.loading) {
        v.push(Item::Separator);
    }
    if u.loading && u.devices.is_empty() {
        v.push(Item::Info("Looking for USB devices…".into()));
    } else if first.is_empty() {
        v.push(Item::Info("No security keys or smart cards found".into()));
    }
    v.extend(first);
    if !rest.is_empty() {
        v.push(Item::Sub { label: "Show &all devices".into(), enabled: true, items: rest });
    }
    v
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item<C = Cmd> {
    Cmd { cmd: C, label: String, checked: bool, radio: bool, enabled: bool },
    /// Disabled informational line.
    Info(String),
    Sub { label: String, enabled: bool, items: Vec<Item<C>> },
    Separator,
}

fn cmd(cmd: Cmd, label: &str, checked: bool, enabled: bool) -> Item {
    Item::Cmd { cmd, label: label.to_string(), checked, radio: false, enabled }
}

pub(crate) fn file_send_items(host: Option<HostType>, connected: bool, host_receives: bool) -> [Item; 2] {
    let (enabled, the) = (connected && host_receives, HostType::the(host));
    [
        cmd(Cmd::SendFiles, &format!("Send &files to {the}…"), false, enabled),
        cmd(Cmd::SendFolder, &format!("Send f&older to {the}…"), false, enabled),
    ]
}

fn radio(cmd: Cmd, label: &str, checked: bool, enabled: bool) -> Item {
    Item::Cmd { cmd, label: label.to_string(), checked, radio: true, enabled }
}

fn power_items(p: &PowerMenu) -> Vec<Item> {
    let item = |&(a, asks): &(Action, bool)| {
        let (c, label) = match a {
            Action::Lock => (Cmd::PowerLock, "&Lock"),
            Action::Sleep => (Cmd::PowerSleep, "&Sleep"),
            Action::SignOut => (Cmd::PowerSignOut, "Sign &out"),
            Action::Restart => (Cmd::PowerRestart, "&Restart"),
            Action::ShutDown => (Cmd::PowerShutDown, "Shut &down"),
        };
        cmd(c, &format!("{label}{}", if asks { "…" } else { "" }), false, true)
    };
    p.actions.iter().map(item).collect()
}

fn stream_mode_items(s: &MenuState) -> Vec<Item> {
    let item = |cmd, mode, enabled| radio(cmd, &format!("&{}", crate::hotkeys::mode_label(mode)), s.mode == Some(mode), enabled);
    vec![
        item(Cmd::ModeFast, Mode::Fast, true),
        item(Cmd::ModeHybrid, Mode::Hybrid, s.has444),
        item(Cmd::ModeSharp, Mode::Sharp, s.has444),
        Item::Separator,
        Item::Info("Cycle: Ctrl+Alt+Shift+M".into()),
    ]
}

fn bitrate_items(s: &MenuState) -> Vec<Item> {
    BitratePreset::ALL.into_iter().map(|r| radio(Cmd::Bitrate(r), &r.title(), r == s.bitrate_preset, true)).collect()
}

fn stream_resolution_items(s: &MenuState) -> Vec<Item> {
    let item = |c: Cmd, label: &str| radio(c, label, c.stream_resolution() == Some(s.stream_resolution), true);
    vec![
        item(Cmd::ResolutionWindow, "&Match window"),
        item(Cmd::Resolution2560, "Up to &2560 wide"),
        item(Cmd::Resolution1920, "Up to &1920 wide"),
    ]
}

/// "Display" submenu, which Mac display to show: automatic + one radio item per Mac display
/// (§3.5), then next / previous (the Ctrl+Alt+Shift+→ / ← hotkeys) when there is more than one.
fn display_picker_items(s: &MenuState) -> Vec<Item> {
    let Some(st) = s.displays.as_ref().filter(|_| s.connected) else {
        return vec![Item::Info(if s.connected { "Not supported by this host".into() } else { "Not connected".into() })];
    };
    let all = s.all_displays == Some(true);
    let mut v = vec![Item::Info(if all { "Showing all displays".into() } else { format!("Showing: {}", st.name(st.streamed)) }), Item::Separator];
    if !all {
        let automatic = if HostType::is_mac(s.host_type) { "&Automatic (Mac's main display)" } else { "&Automatic (main display)" };
        v.push(radio(Cmd::ShowDefaultDisplay, automatic, st.selected == 0, true));
    }
    for (i, d) in st.displays.iter().enumerate().take(255) {
        let accel = if i < 9 { format!("&{}  ", i + 1) } else { String::new() };
        let label = format!("{accel}{}", crate::displays::label(d, i + 1).replace('&', "&&"));
        // With all of them: which have a window. Choosing one brings it to the front, or back.
        v.push(if all { cmd(Cmd::ShowDisplay(i as u8), &label, s.open_displays.contains(&d.id), true) } else { radio(Cmd::ShowDisplay(i as u8), &label, st.selected != 0 && st.streamed == d.id, true) });
    }
    if let Some(on) = s.all_displays {
        v.extend([Item::Separator, cmd(Cmd::ShowAllDisplays, "Show a&ll displays", on, true)]);
    }
    let several = st.displays.len() >= 2;
    v.push(Item::Separator);
    v.push(cmd(Cmd::NextDisplay, "&Next display\tCtrl+Alt+Shift+→", false, several));
    v.push(cmd(Cmd::PrevDisplay, "&Previous display\tCtrl+Alt+Shift+←", false, several));
    v
}

fn display_picker(s: &MenuState) -> Item {
    Item::Sub { label: "&Display".into(), enabled: true, items: display_picker_items(s) }
}

fn input_items(s: &MenuState) -> Vec<Item> {
    let mut v = Vec::new();
    // Other computers get the keys as they are.
    if HostType::is_mac(s.host_type) {
        v.push(cmd(Cmd::ToggleCtrlAsCmd, "&Ctrl as Command (Win as Control)", s.ctrl_as_cmd, true));
    }
    v.extend([
        cmd(Cmd::ToggleNaturalScroll, "&Natural scrolling (reverse direction)", s.natural_scrolling, true),
        cmd(Cmd::ToggleRelativeMouse, "&Relative mouse (games, 3D)\tCtrl+Alt+Shift+G", s.relative_mouse == Some(true), s.relative_mouse.is_some()),
    ]);
    v
}

/// The full context menu (connection bar / Ctrl+Alt+Shift+Space).
pub fn build(s: &MenuState) -> Vec<Item> {
    let live = s.connected;
    let d = s.display;
    let dp = d.map(|d| d.preference);
    let mut display = vec![Item::Info(match d {
        Some(d) => format!("Now: {}", d.describe()),
        None => "Not supported by this host".into(),
    })];
    let mac = HostType::is_mac(s.host_type);
    // §13: a PC fits its screen to this one, or shows every display as it is.
    let own_size = !mac && s.all_displays == Some(true);
    if own_size {
        display.push(Item::Info("With all displays shown, each keeps its own".into()));
    }
    display.push(Item::Separator);
    let choices = if mac {
        [
            (Cmd::DisplayAutomatic, "&Automatic (keep Mac's resolution)"),
            (Cmd::DisplayCrisp, "&Crisp (switch Mac to 1:1 pixels)"),
            (Cmd::DisplayRetina, "&Retina (switch Mac to HiDPI 1:1)"),
            (Cmd::DisplaySmooth, "&Smooth (switch Mac to HiDPI, more space)"),
            (Cmd::DisplayManual, "&Don't change Mac's resolution"),
        ]
    } else {
        [
            (Cmd::DisplayAutomatic, "&Automatic (fits this screen)"),
            (Cmd::DisplayCrisp, "Fits, text at &100 %"),
            (Cmd::DisplaySmooth, "Fits, text at 1&50 %"),
            (Cmd::DisplayRetina, "Fits, text at &200 %"),
            (Cmd::DisplayManual, "&Don't change it"),
        ]
    };
    for (c, label) in choices {
        display.push(radio(c, label, dp.is_some() && dp == c.display_pref(), live && d.is_some() && !own_size));
    }
    let send = vec![
        cmd(Cmd::SendSpotlight, "&Spotlight\tCmd+Space", false, live),
        cmd(Cmd::SendMissionControl, "&Mission Control\tCtrl+Up", false, live),
        cmd(Cmd::SendAppSwitcher, "&App switcher\tCmd+Tab", false, live),
        cmd(Cmd::SendForceQuit, "&Force Quit…\tCmd+Opt+Esc", false, live),
        cmd(Cmd::SendLockScreen, "&Lock screen\tCtrl+Cmd+Q", false, live),
        cmd(Cmd::SendScreenshot, "Screens&hot…\tCmd+Shift+5", false, live),
    ];
    let mut picture = vec![Item::Info("Stream mode (Ctrl+Alt+Shift+M for the next one)".into())];
    picture.extend(stream_mode_items(s).into_iter().take_while(|i| *i != Item::Separator));
    picture.extend([Item::Separator, Item::Info("Video bitrate per display".into())]);
    picture.extend(bitrate_items(s));
    picture.extend([Item::Separator, Item::Info("Stream resolution".into())]);
    picture.extend(stream_resolution_items(s));
    picture.extend([
        Item::Separator,
        cmd(Cmd::RefreshPicture, "Re&fresh picture\tCtrl+Alt+Shift+R", false, live),
        cmd(Cmd::ToggleHud, "S&tats overlay\tCtrl+Alt+Shift+H", s.hud, true),
        cmd(Cmd::LatencyTest, "&Latency test\tCtrl+Alt+Shift+L", s.latency_test, true),
    ]);
    let mut v = vec![
        Item::Info(if live { format!("Connected to {}", s.host_name) } else if s.paused { "Disconnected".into() } else { "Not connected".into() }),
    ];
    match s.host_update.as_ref().filter(|_| live) {
        // Opening the submenu and choosing there is the question and the answer.
        Some(HostUpdate::Offer(version)) => v.push(Item::Sub {
            label: "Update &Glide there".into(),
            enabled: true,
            items: vec![
                Item::Info(format!("It has {version}. A newer one is out.")),
                Item::Info("The connection closes for a moment and comes back by itself.".into()),
                Item::Separator,
                cmd(Cmd::UpdateHost, "&Update now", false, true),
            ],
        }),
        Some(HostUpdate::Busy(text) | HostUpdate::Info(text)) => v.push(Item::Info(text.clone())),
        None => {}
    }
    v.extend([
        Item::Separator,
        display_picker(s),
        Item::Sub { label: "&Picture".into(), enabled: true, items: picture },
    ]);
    if mac {
        v.push(Item::Sub { label: "Mac displa&y mode".into(), enabled: true, items: display });
        v.push(Item::Sub { label: "Send to &Mac".into(), enabled: live, items: send });
    } else if d.is_some() {
        // Only from a host that can.
        v.push(Item::Sub { label: "Displa&y mode".into(), enabled: true, items: display });
    }
    if s.files_on {
        let mut files: Vec<Item> = file_send_items(s.host_type, live, s.file_transfer).into();
        files.extend([
            cmd(Cmd::ReceiveFiles, &format!("Recei&ve files copied on {}\tCtrl+Alt+Shift+V", HostType::the(s.host_type)), false, live && s.file_pull),
            Item::Separator,
            cmd(Cmd::CancelFiles, "&Cancel file transfer\tCtrl+Alt+Shift+X", false, s.files_busy),
            cmd(Cmd::OpenReceived, "Open &received files folder", false, true),
        ]);
        v.push(Item::Sub { label: "&Files".into(), enabled: true, items: files });
    }
    if let Some(u) = &s.usb {
        let host = crate::seckey::confirm::display_safe(&u.host, 40).replace('&', "&&");
        v.push(Item::Sub { label: format!("USB de&vices on {host}"), enabled: true, items: usb_items(u, live) });
    }
    let power = s.power.as_ref().filter(|_| live);
    if let Some(p) = power.filter(|p| !p.actions.is_empty()) {
        v.push(Item::Sub { label: "Po&wer".into(), enabled: true, items: power_items(p) });
    }
    let mut input = input_items(s);
    input.extend([Item::Separator, cmd(Cmd::ToggleKeyboard, "Release &keyboard\tCtrl+Alt+Shift+K", s.keyboard_released, true)]);
    v.extend([Item::Sub { label: "&Input".into(), enabled: true, items: input }, Item::Separator]);
    if let Some((host, on)) = &s.security_keys {
        let host = crate::seckey::confirm::display_safe(host, 40).replace('&', "&&");
        v.push(cmd(Cmd::ToggleSecurityKeys, &format!("Use t&his PC's security keys on {host}"), *on, live));
    }
    if let Some(on) = s.microphone {
        v.push(cmd(Cmd::ToggleMicrophone, &format!("Use your micropho&ne on {}", HostType::the(s.host_type)), on, live));
    }
    if let Some(hidden) = power.and_then(|p| p.hidden) {
        v.push(cmd(Cmd::TogglePrivacy, &format!("Hid&e the screen of {}", HostType::the(s.host_type)), hidden, true));
    }
    v.push(cmd(Cmd::ToggleClipboard, "&Clipboard sync", s.clipboard_on, true));
    if let Some(now) = s.types_clipboard {
        v.push(cmd(Cmd::TypeClipboard, "T&ype the clipboard", false, live && now));
    }
    v.extend([
        cmd(Cmd::ToggleMute, "M&ute audio\tCtrl+Alt+Shift+A", s.audio_muted == Some(true), s.audio_muted.is_some()),
        cmd(Cmd::ToggleFullscreen, "Fu&llscreen\tCtrl+Alt+Shift+F", s.fullscreen, true),
        cmd(Cmd::PinBar, "Pin connection &bar", s.bar_pinned, true),
        Item::Separator,
        cmd(Cmd::Reconnect, "&Reconnect\tCtrl+Alt+Shift+D", false, !s.paused),
    ]);
    if s.paused {
        v.push(cmd(Cmd::Connect, "C&onnect", false, true));
    } else {
        v.push(cmd(Cmd::Disconnect, "Disc&onnect", false, true));
    }
    v.push(Item::Separator);
    v.push(cmd(Cmd::Connections, "Compu&ters…", false, true));
    v.push(cmd(Cmd::Settings, "&Settings…", false, true));
    v
}

/// The items appended to the window's system menu (title-bar right-click / Alt+Space).
pub fn system_items(s: &MenuState) -> Vec<Item> {
    vec![
        Item::Separator,
        cmd(Cmd::OpenMenu, "&Glide menu…\tCtrl+Alt+Shift+Space", false, true),
        display_picker(s),
        Item::Sub { label: "Stream &mode".into(), enabled: true, items: stream_mode_items(s) },
        Item::Sub { label: "Video &bitrate".into(), enabled: true, items: bitrate_items(s) },
        Item::Sub { label: "&Stream resolution".into(), enabled: true, items: stream_resolution_items(s) },
        cmd(Cmd::ToggleMute, "M&ute audio\tCtrl+Alt+Shift+A", s.audio_muted == Some(true), s.audio_muted.is_some()),
        cmd(Cmd::ToggleHud, "S&tats overlay\tCtrl+Alt+Shift+H", s.hud, true),
        cmd(Cmd::ToggleFullscreen, "F&ullscreen\tCtrl+Alt+Shift+F", s.fullscreen, true),
        cmd(Cmd::RefreshPicture, "Re&fresh picture\tCtrl+Alt+Shift+R", false, s.connected),
        cmd(Cmd::Reconnect, "&Reconnect\tCtrl+Alt+Shift+D", false, !s.paused),
        cmd(Cmd::Connections, "&Computers…", false, true),
        cmd(Cmd::Settings, "S&ettings…", false, true),
    ]
}

/// Plain-text rendering (test hook `GLIDE_DUMP_MENU=1`, and unit tests).
pub fn to_text(items: &[Item]) -> String {
    fn go(items: &[Item], depth: usize, out: &mut String) {
        for it in items {
            let pad = "  ".repeat(depth);
            match it {
                Item::Cmd { label, checked, radio, enabled, .. } => {
                    let mark = match (checked, radio) {
                        (true, true) => "(•) ",
                        (true, false) => "[x] ",
                        (false, true) => "( ) ",
                        (false, false) => "",
                    };
                    let dis = if *enabled { "" } else { "  (disabled)" };
                    out.push_str(&format!("{pad}{mark}{}{dis}\n", label.replace('&', "").replace('\t', "    ")));
                }
                Item::Info(t) => out.push_str(&format!("{pad}— {t}\n")),
                Item::Sub { label, enabled, items } => {
                    out.push_str(&format!("{pad}{} ▸{}\n", label.replace('&', ""), if *enabled { "" } else { "  (disabled)" }));
                    go(items, depth + 1, out);
                }
                Item::Separator => out.push_str(&format!("{pad}----\n")),
            }
        }
    }
    let mut s = String::new();
    go(items, 0, &mut s);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(items: &[Item], c: Cmd) -> Option<&Item> {
        for it in items {
            match it {
                Item::Cmd { cmd, .. } if *cmd == c => return Some(it),
                Item::Sub { items, .. } => {
                    if let Some(x) = find(items, c) {
                        return Some(x);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn state(items: &[Item], c: Cmd) -> (bool, bool) {
        match find(items, c) {
            Some(Item::Cmd { checked, enabled, .. }) => (*checked, *enabled),
            _ => panic!("{c:?} missing"),
        }
    }

    #[test]
    fn power_only_where_it_is_offered() {
        let mut s = MenuState { connected: true, host_type: Some(HostType::Mac), ..MenuState::default() };
        assert!(!to_text(&build(&s)).contains("Power"));
        s.power = Some(PowerMenu { actions: vec![(Action::Lock, false), (Action::Restart, true)], hidden: Some(true) });
        let m = build(&s);
        assert!(to_text(&m).contains("Power ▸\n  Lock\n  Restart…\n"), "{}", to_text(&m));
        assert_eq!(state(&m, Cmd::TogglePrivacy), (true, true));
        assert!(find(&m, Cmd::PowerSleep).is_none());
        s.power = Some(PowerMenu { actions: Vec::new(), hidden: Some(false) });
        assert!(!to_text(&build(&s)).contains("Power"), "turned off there");
        assert_eq!(state(&build(&s), Cmd::TogglePrivacy), (false, true));
        s.connected = false;
        assert!(find(&build(&s), Cmd::TogglePrivacy).is_none());
        for a in Action::ALL {
            assert_eq!(ALL.iter().filter(|c| c.power() == Some(a)).count(), 1);
        }
    }

    #[test]
    fn ids_roundtrip_and_fit_syscommand() {
        for c in ALL {
            let id = c.id();
            assert_eq!(id & 0xF, 0, "{c:?}: WM_SYSCOMMAND needs the low 4 bits clear");
            assert!(id < 0xF000);
            assert_eq!(Cmd::from_id(id), Some(c));
            assert_eq!(Cmd::from_name(&c.name()), Some(c));
        }
        assert_eq!(Cmd::from_id(ID_BASE + 1), None);
        assert_eq!(Cmd::from_id(0xF100), None);
        assert_eq!(Cmd::from_id(0), None);
    }

    #[test]
    fn an_older_glide_there() {
        let mut s = MenuState { host_name: "Studio".into(), connected: true, host_update: Some(HostUpdate::Offer("1.1.0".into())), ..Default::default() };
        assert!(to_text(&build(&s)).starts_with("— Connected to Studio\nUpdate Glide there ▸\n  — It has 1.1.0. A newer one is out.\n"), "{}", to_text(&build(&s)));
        assert_eq!(state(&build(&s), Cmd::UpdateHost), (false, true));
        s.connected = false;
        assert!(find(&build(&s), Cmd::UpdateHost).is_none());
        s.connected = true;
        for h in [HostUpdate::Busy("Updating".into()), HostUpdate::Info("Updating".into())] {
            s.host_update = Some(h);
            assert!(find(&build(&s), Cmd::UpdateHost).is_none() && to_text(&build(&s)).contains("— Updating\n"));
        }
        s.host_update = None;
        assert!(find(&build(&s), Cmd::UpdateHost).is_none());
    }

    /// SECURITY_KEYS.md §7.2 requirement 1: the switch shows only when the host offers forwarding,
    /// names the host as this viewer saved it, and is off unless switched on.
    #[test]
    fn security_keys_switch() {
        let mut s = MenuState { host_name: "evil-claims-to-be-github".into(), connected: true, ..Default::default() };
        assert!(find(&build(&s), Cmd::ToggleSecurityKeys).is_none(), "not offered: no item");
        s.security_keys = Some(("Studio & Mac".into(), false));
        let m = build(&s);
        assert_eq!(state(&m, Cmd::ToggleSecurityKeys), (false, true));
        let Some(Item::Cmd { label, .. }) = find(&m, Cmd::ToggleSecurityKeys) else { panic!() };
        assert_eq!(label, "Use t&his PC's security keys on Studio && Mac");
        s.security_keys = Some(("Studio\u{202E}Mac".into(), true));
        let m = build(&s);
        assert_eq!(state(&m, Cmd::ToggleSecurityKeys), (true, true));
        assert!(to_text(&m).contains("[x] Use this PC's security keys on Studio\u{FFFD}Mac"));
        s.connected = false;
        assert_eq!(state(&build(&s), Cmd::ToggleSecurityKeys), (true, false));
        assert!(find(&system_items(&s), Cmd::ToggleSecurityKeys).is_none(), "the full menu only");
    }

    /// Only where the host takes one, and off until it is turned on.
    #[test]
    fn microphone_switch() {
        let mut s = MenuState { host_type: Some(HostType::Linux), connected: true, ..Default::default() };
        assert!(find(&build(&s), Cmd::ToggleMicrophone).is_none());
        s.microphone = Some(false);
        assert_eq!(state(&build(&s), Cmd::ToggleMicrophone), (false, true));
        s.microphone = Some(true);
        assert!(to_text(&build(&s)).contains(&format!("[x] Use your microphone on {}\n", HostType::the(s.host_type))));
    }

    /// Only for a host that takes text, and not while it shows something else than its desktop.
    #[test]
    fn typing_the_clipboard() {
        let mut s = MenuState { connected: true, ..Default::default() };
        assert!(find(&build(&s), Cmd::TypeClipboard).is_none());
        for now in [true, false] {
            s.types_clipboard = Some(now);
            assert_eq!(state(&build(&s), Cmd::TypeClipboard), (false, now));
        }
        assert!(to_text(&build(&s)).contains("Type the clipboard"));
    }

    /// USB_REDIRECTION.md §2.2: security keys and smart cards first, the rest behind "Show all
    /// devices", what can't be shared greyed out with the reason; attached ones checked.
    #[test]
    fn usb_submenu() {
        use crate::usb::devices::Group;
        for i in [0u8, 1, 63] {
            assert_eq!(Cmd::from_id(Cmd::UsbDevice(i).id()), Some(Cmd::UsbDevice(i)));
            assert_eq!(Cmd::from_name(&Cmd::UsbDevice(i).name()), Some(Cmd::UsbDevice(i)));
        }
        assert_eq!(Cmd::from_id(USB_ID_BASE + 16 * 64), None);
        let mut s = MenuState { connected: true, ..Default::default() };
        assert!(!to_text(&build(&s)).contains("USB"), "switch off: no item");
        let dev = |label: &str, group, attached, disabled: Option<&str>| UsbMenuDevice { label: label.into(), group, attached, disabled: disabled.map(String::from) };
        s.usb = Some(UsbMenu {
            host: "Studio & Mac".into(),
            devices: vec![
                dev("Logi receiver", Group::NotByDefault, None, None),
                dev("YubiKey OTP+FIDO+CCID", Group::SecurityKey, Some(true), None),
                dev("Webcam", Group::CantShare, None, Some("can't be shared")),
                dev("Reader", Group::SmartCard, Some(false), None),
            ],
            ..Default::default()
        });
        let m = build(&s);
        let t = to_text(&m);
        assert!(t.contains("USB devices on Studio  Mac ▸\n  [x] YubiKey OTP+FIDO+CCID\n  [x] Reader — connecting…\n  Show all devices ▸\n    Logi receiver\n    Webcam — can't be shared  (disabled)\n"), "{t}");
        assert_eq!(state(&m, Cmd::UsbDevice(1)), (true, true), "click to detach");
        // The Mac can't present devices yet / usbipd missing: said, and nothing attachable.
        s.usb.as_mut().unwrap().unavailable = Some("This Mac's Glide can't present USB devices yet".into());
        let m = build(&s);
        assert!(to_text(&m).contains("— This Mac's Glide can't present USB devices yet"));
        assert_eq!(state(&m, Cmd::UsbDevice(0)), (false, false));
        let u = s.usb.as_mut().unwrap();
        u.unavailable = None;
        u.needs_usbipd = true;
        u.devices.clear();
        u.loading = true;
        let m = build(&s);
        assert_eq!(state(&m, Cmd::UsbInstall), (false, true));
        assert!(to_text(&m).contains("Looking for USB devices…"));
        // The Store package can't install or repair: it says so instead.
        let u = s.usb.as_mut().unwrap();
        u.packaged = true;
        u.needs_repair = true;
        let t = to_text(&build(&s));
        assert!(!t.contains("Install usbipd") && !t.contains("Repair USB") && t.contains("Microsoft Store version can't"), "{t}");
        // Repair can't help (firewall off, another firewall): Stop sharing only.
        let u = s.usb.as_mut().unwrap();
        u.packaged = false;
        u.needs_repair = false;
        u.stop_sharing = Some("Windows Firewall is off for this network".into());
        let m = build(&s);
        assert_eq!(state(&m, Cmd::UsbStopSharing), (false, true));
        assert!(!to_text(&m).contains("Repair USB"));
        // A hint that blocks nothing comes with Repair.
        let u = s.usb.as_mut().unwrap();
        u.stop_sharing = None;
        u.hint = Some("WSL can't reach usbipd until you Repair".into());
        let m = build(&s);
        assert_eq!(state(&m, Cmd::UsbRepair), (false, true));
        assert!(to_text(&m).contains("WSL can't reach usbipd"));
        // WSL stopped while its subnet is exempt (#123): the hint, with Repair, blocks nothing.
        let stopped = crate::usb::fwrule::RuleStatus::WslStopped;
        s.usb.as_mut().unwrap().hint = stopped.menu_hint(1).map(str::to_string);
        let m = build(&s);
        let t = to_text(&m);
        assert_eq!(state(&m, Cmd::UsbRepair), (false, true));
        assert!(t.contains("WSL isn't running, but its network can still reach usbipd until you Repair"), "{t}");
        // Nothing shared: no hint, so no Repair.
        s.usb.as_mut().unwrap().hint = stopped.menu_hint(0).map(str::to_string);
        assert!(!to_text(&build(&s)).contains("Repair USB"));
    }

    #[test]
    fn both_menus_check_only_the_selected_rate_even_before_connecting() {
        for bitrate_preset in BitratePreset::ALL {
            let s = MenuState { bitrate_preset, ..Default::default() };
            for m in [build(&s), system_items(&s)] {
                for r in BitratePreset::ALL {
                    let cmd = Cmd::Bitrate(r);
                    assert_eq!(state(&m, cmd), (r == bitrate_preset, true));
                    assert_eq!(Cmd::from_id(cmd.id()), Some(cmd));
                    assert!(to_text(&m).contains(&r.title()));
                }
            }
        }
    }

    #[test]
    fn connected_menu_state() {
        let s = MenuState {
            host_name: "mac".into(),
            connected: true,
            mode: Some(Mode::Hybrid),
            has444: true,
            display: Some(DisplayInfo { preference: DISPLAY_PREF_RETINA, mode_w: 1920, mode_h: 1080, hidpi: true }),
            audio_muted: Some(false),
            clipboard_on: true,
            hud: true,
            ..Default::default()
        };
        let m = build(&s);
        assert_eq!(state(&m, Cmd::ModeHybrid), (true, true));
        assert_eq!(state(&m, Cmd::ModeFast), (false, true));
        assert_eq!(state(&m, Cmd::DisplayRetina), (true, true));
        assert_eq!(state(&m, Cmd::ResolutionWindow), (true, true));
        assert_eq!(state(&m, Cmd::Resolution1920), (false, true));
        let capped = build(&MenuState { stream_resolution: StreamResolution::Max1920, ..s.clone() });
        assert_eq!(state(&capped, Cmd::Resolution1920), (true, true));
        assert_eq!(state(&capped, Cmd::ResolutionWindow), (false, true));
        assert_eq!(state(&system_items(&s), Cmd::ResolutionWindow), (true, true));
        assert_eq!(Cmd::Resolution2560.stream_resolution(), Some(StreamResolution::Max2560));
        assert_eq!(Cmd::ModeFast.stream_resolution(), None);
        assert_eq!(state(&m, Cmd::DisplayAutomatic), (false, true));
        assert_eq!(state(&m, Cmd::ToggleMute), (false, true));
        assert_eq!(state(&m, Cmd::ToggleClipboard), (true, true));
        assert_eq!(state(&m, Cmd::ToggleHud), (true, true));
        assert_eq!(state(&m, Cmd::LatencyTest), (false, true));
        assert!(to_text(&m).contains("Latency test    Ctrl+Alt+Shift+L"));
        assert_eq!(state(&build(&MenuState { latency_test: true, ..s.clone() }), Cmd::LatencyTest), (true, true));
        assert_eq!(state(&m, Cmd::SendSpotlight), (false, true));
        assert!(find(&m, Cmd::SendFiles).is_none(), "file transfer off in this viewer → no file items");
        assert!(find(&m, Cmd::Disconnect).is_some() && find(&m, Cmd::Connect).is_none());
        let text = to_text(&m);
        assert!(text.contains("— Now: 1920×1080 Retina"), "{text}");
        assert!(text.contains("(•) Retina (switch Mac to HiDPI 1:1)"), "{text}");
        assert!(text.contains("( ) Automatic (keep Mac's resolution)"), "{text}");
        assert!(text.contains("( ) Don't change Mac's resolution"), "{text}");
        assert!(text.contains("Mute audio    Ctrl+Alt+Shift+A"), "{text}");
    }

    #[test]
    fn display_picker() {
        use crate::displays::DisplayState;
        use crate::protocol::MacDisplay;
        let d = |id: u32, name: &str, flags: u8| MacDisplay {
            id,
            flags,
            width: 1920,
            height: 1080,
            pixel_width: 1920,
            pixel_height: 1080,
            refresh: 6000,
            name: name.into(),
            ..Default::default()
        };
        let mut st = DisplayState::default();
        st.apply_list(7, 0, vec![d(7, "Built-in", 1 | 2 | 8), d(9, "DELL", 0)]);
        let base = MenuState { connected: true, displays: Some(st.clone()), ..Default::default() };
        let m = build(&base);
        assert_eq!(state(&m, Cmd::ShowDefaultDisplay), (true, true), "no selection → automatic checked");
        assert_eq!(state(&m, Cmd::ShowDisplay(0)), (false, true));
        assert_eq!(state(&m, Cmd::ShowDisplay(1)), (false, true));
        let text = to_text(&m);
        assert!(text.contains("— Showing: Built-in"), "{text}");
        assert!(text.contains("( ) 2  DELL — 1920×1080 @ 60 Hz"), "{text}");
        assert!(text.contains("Next display    Ctrl+Alt+Shift+→\n"), "{text}");
        assert!(text.contains("Previous display    Ctrl+Alt+Shift+←\n"), "{text}");
        // two displays: next / previous are live, in both the Glide menu and the system menu
        for m in [&m, &system_items(&base)] {
            assert_eq!(state(m, Cmd::NextDisplay), (false, true));
            assert_eq!(state(m, Cmd::PrevDisplay), (false, true));
            assert_eq!(state(m, Cmd::ShowDisplay(1)), (false, true));
        }
        // one display: nothing to cycle to
        let mut one = st.clone();
        one.apply_list(7, 0, vec![d(7, "Built-in", 1 | 2 | 8)]);
        let single = MenuState { displays: Some(one), ..base.clone() };
        for m in [build(&single), system_items(&single)] {
            assert_eq!(state(&m, Cmd::NextDisplay), (false, false));
            assert_eq!(state(&m, Cmd::PrevDisplay), (false, false));
            assert_eq!(state(&m, Cmd::ShowDefaultDisplay), (true, true));
        }
        st.apply_list(9, 9, st.displays.clone());
        let m = build(&MenuState { displays: Some(st), ..base.clone() });
        assert_eq!(state(&m, Cmd::ShowDisplay(1)), (true, true));
        assert_eq!(state(&m, Cmd::ShowDefaultDisplay), (false, true));
        // every display at once: only offered where it can be done
        assert!(find(&build(&base), Cmd::ShowAllDisplays).is_none());
        let m = build(&MenuState { all_displays: Some(false), ..base.clone() });
        assert_eq!((state(&m, Cmd::ShowAllDisplays), state(&m, Cmd::ShowDefaultDisplay)), ((false, true), (true, true)));
        let m = build(&MenuState { all_displays: Some(true), open_displays: vec![9], ..base.clone() });
        assert_eq!((state(&m, Cmd::ShowAllDisplays), state(&m, Cmd::ShowDisplay(0)), state(&m, Cmd::ShowDisplay(1))), ((true, true), (false, true), (true, true)));
        assert!(find(&m, Cmd::ShowDefaultDisplay).is_none());
        assert!(to_text(&m).contains("— Showing all displays"));
        // old host / disconnected: an explanation instead of items
        let m = build(&MenuState { displays: None, ..base.clone() });
        assert!(find(&m, Cmd::ShowDefaultDisplay).is_none());
        assert!(to_text(&m).contains("Not supported by this host"));
        assert!(to_text(&build(&MenuState { connected: false, ..base })).contains("— Not connected"));
        // dynamic ids
        for i in [0u8, 1, 8, 255] {
            let id = Cmd::ShowDisplay(i).id();
            assert!(id & 0xF == 0 && id < 0xF000);
            assert_eq!(Cmd::from_id(id), Some(Cmd::ShowDisplay(i)));
            assert_eq!(Cmd::from_name(&Cmd::ShowDisplay(i).name()), Some(Cmd::ShowDisplay(i)));
        }
        assert_eq!(Cmd::from_id(0xE001), None);
    }

    fn sub_labels(items: &[Item]) -> Vec<String> {
        items.iter().filter_map(|it| if let Item::Sub { label, .. } = it { Some(label.clone()) } else { None }).collect()
    }

    #[test]
    fn display_submenus_are_named_apart() {
        let s = MenuState { connected: true, host_name: "mac".into(), ..Default::default() };
        // the picker comes first, right under "Connected to …"; the mode switcher says what it does
        let m = build(&s);
        assert!(matches!(&m[2], Item::Sub { label, .. } if label == "&Display"), "{m:?}");
        assert_eq!(sub_labels(&m), ["&Display", "&Picture", "Mac displa&y mode", "Send to &Mac", "&Input"]);
        let sys = system_items(&s);
        assert_eq!(sub_labels(&sys), ["&Display", "Stream &mode", "Video &bitrate", "&Stream resolution"]);
        let text = to_text(&m);
        assert!(text.contains("\nDisplay ▸\n"), "{text}");
        assert!(text.contains("\nMac display mode ▸\n"), "{text}");
        assert!(!text.contains("Show Mac display"), "{text}");
        // no display list (old host): the picker explains instead of offering next / previous
        assert!(find(&m, Cmd::NextDisplay).is_none() && find(&sys, Cmd::PrevDisplay).is_none());
    }

    #[test]
    fn next_prev_display_ids_are_appended() {
        // Appended after Resolution1920, so the ids of older commands keep their values.
        assert_eq!(Cmd::Resolution1920.id(), ID_BASE + 16 * 40);
        assert_eq!(Cmd::NextDisplay.id(), ID_BASE + 16 * 41);
        assert_eq!(Cmd::PrevDisplay.id(), ID_BASE + 16 * 42);
        for c in [Cmd::NextDisplay, Cmd::PrevDisplay] {
            assert_eq!(Cmd::from_id(c.id()), Some(c));
            assert_eq!(Cmd::from_name(&c.name()), Some(c));
            assert!(c.id() < DISPLAY_ID_BASE, "clear of the ShowDisplay range");
        }
        assert_eq!(Cmd::from_name("nextdisplay"), Some(Cmd::NextDisplay));
        assert_eq!(Cmd::from_name("prevdisplay"), Some(Cmd::PrevDisplay));
    }

    #[test]
    fn input_items() {
        let s = MenuState { connected: true, ctrl_as_cmd: true, ..Default::default() };
        let m = build(&s);
        assert_eq!(state(&m, Cmd::ToggleCtrlAsCmd), (true, true));
        assert_eq!(state(&m, Cmd::ToggleNaturalScroll), (false, true));
        assert_eq!(state(&m, Cmd::ToggleRelativeMouse), (false, false), "host without relative motion");
        let m = build(&MenuState { relative_mouse: Some(true), natural_scrolling: true, ..s });
        assert_eq!(state(&m, Cmd::ToggleRelativeMouse), (true, true));
        assert_eq!(state(&m, Cmd::ToggleNaturalScroll), (true, true));
        assert!(to_text(&m).contains("Relative mouse (games, 3D)    Ctrl+Alt+Shift+G"));
    }

    /// What only a Mac has isn't offered for other computers, and nothing calls them a Mac.
    #[test]
    fn the_menu_fits_the_other_computer() {
        let of = |host_type| {
            let displays = Some(crate::displays::DisplayState::default());
            let s = MenuState { host_type, connected: true, files_on: true, file_transfer: true, file_pull: true, displays, ..Default::default() };
            (to_text(&build(&s)), to_text(&system_items(&s)))
        };
        // A host that doesn't say what it is keeps today's menu.
        assert_eq!(of(None), of(Some(HostType::Mac)));
        let (menu, _) = of(None);
        for has in ["\nMac display mode ▸", "\nSend to Mac ▸", "Ctrl as Command", "Send files to the Mac…", "Automatic (Mac's main display)"] {
            assert!(menu.contains(has), "{has}: {menu}");
        }
        for (host, the) in [(HostType::Windows, "the other PC"), (HostType::Linux, "the other computer"), (HostType::Unknown, "the other computer")] {
            let (menu, system) = of(Some(host));
            assert!(!menu.contains("Mac") && !menu.contains("Command") && !system.contains("Mac"), "{menu}{system}");
            assert!(menu.contains(&format!("Send files to {the}…")) && menu.contains(&format!("Receive files copied on {the} ")), "{menu}");
            assert!(menu.contains("Natural scrolling") && menu.contains("Automatic (main display)"), "{menu}");
            assert!(!menu.contains("Display mode"), "it can't: {menu}");
        }
    }

    #[test]
    fn a_pc_that_can_fit_its_screen_offers_the_choices_a_mac_has() {
        let d = DisplayInfo { preference: DISPLAY_PREF_SMOOTH, mode_w: 1920, mode_h: 1080, hidpi: false };
        let s = MenuState { connected: true, host_type: Some(HostType::Windows), display: Some(d), ..Default::default() };
        let m = build(&s);
        let text = to_text(&m);
        assert!(text.contains("\nDisplay mode ▸") && text.contains("Now: 1920×1080") && !text.contains("Mac"), "{text}");
        for c in [Cmd::DisplayAutomatic, Cmd::DisplayCrisp, Cmd::DisplaySmooth, Cmd::DisplayRetina, Cmd::DisplayManual] {
            assert_eq!(state(&m, c), (c == Cmd::DisplaySmooth, true), "{c:?}");
        }
        // Not while every display is shown; a Mac takes the choice for the one the main window shows.
        for (host_type, all_displays, can) in [(HostType::Windows, true, false), (HostType::Windows, false, true), (HostType::Mac, true, true)] {
            let m = build(&MenuState { host_type: Some(host_type), all_displays: Some(all_displays), ..s.clone() });
            assert_eq!((state(&m, Cmd::DisplayCrisp).1, to_text(&m).contains("each keeps its own")), (can, !can), "{host_type:?}");
        }
        assert_eq!(state(&build(&MenuState { connected: false, ..s }), Cmd::DisplayCrisp), (false, false));
        assert_eq!(display_pref_note(Some(HostType::Windows), 0), "Screen of the other PC: fits this one");
        assert_eq!(display_pref_note(None, 1), "Mac display: crisp");
    }

    #[test]
    fn shared_send_items_require_a_connected_host_that_receives_files() {
        for (connected, host_receives, enabled) in [(false, false, false), (false, true, false), (true, false, false), (true, true, true)] {
            let items = file_send_items(None, connected, host_receives);
            assert_eq!(state(&items, Cmd::SendFiles), (false, enabled));
            assert_eq!(state(&items, Cmd::SendFolder), (false, enabled));
        }
    }

    #[test]
    fn file_items() {
        let base = MenuState { connected: true, files_on: true, ..Default::default() };
        // Host without file transfer: send/receive disabled, the folder is always reachable.
        let m = build(&base);
        assert_eq!(state(&m, Cmd::SendFiles), (false, false));
        assert_eq!(state(&m, Cmd::SendFolder), (false, false));
        assert_eq!(state(&m, Cmd::ReceiveFiles), (false, false));
        assert_eq!(state(&m, Cmd::CancelFiles), (false, false));
        assert_eq!(state(&m, Cmd::OpenReceived), (false, true));
        let m = build(&MenuState { file_transfer: true, file_pull: true, ..base.clone() });
        assert_eq!(state(&m, Cmd::SendFiles), (false, true));
        assert_eq!(state(&m, Cmd::SendFolder), (false, true));
        assert_eq!(state(&m, Cmd::ReceiveFiles), (false, true));
        assert_eq!(state(&m, Cmd::CancelFiles), (false, false), "cancel only while a transfer runs");
        let m = build(&MenuState { file_transfer: true, files_busy: true, ..base.clone() });
        assert_eq!(state(&m, Cmd::CancelFiles), (false, true));
        assert_eq!(state(&m, Cmd::ReceiveFiles), (false, false), "host can't send");
        // Disconnected: nothing to send to.
        let m = build(&MenuState { connected: false, file_transfer: true, file_pull: true, ..base });
        assert_eq!(state(&m, Cmd::SendFiles), (false, false));
        assert!(to_text(&m).contains("Receive files copied on the Mac    Ctrl+Alt+Shift+V"));
    }

    #[test]
    fn disconnected_old_host_no_444_no_audio() {
        let s = MenuState { paused: true, mode: Some(Mode::Fast), has444: false, audio_muted: None, ..Default::default() };
        let m = build(&s);
        assert_eq!(state(&m, Cmd::ModeHybrid), (false, false));
        assert_eq!(state(&m, Cmd::ModeSharp), (false, false));
        assert_eq!(state(&m, Cmd::DisplayAutomatic), (false, false), "no DisplayInfo → disabled");
        assert_eq!(state(&m, Cmd::ToggleMute), (false, false));
        assert_eq!(state(&m, Cmd::RefreshPicture), (false, false));
        assert_eq!(state(&m, Cmd::Reconnect), (false, false));
        assert!(find(&m, Cmd::Connect).is_some() && find(&m, Cmd::Disconnect).is_none());
        assert!(to_text(&m).contains("Not supported by this host"));
        let sys = system_items(&s);
        assert!(matches!(sys[0], Item::Separator));
        assert!(find(&sys, Cmd::OpenMenu).is_some() && find(&sys, Cmd::ModeFast).is_some());
    }

    #[test]
    fn computers_item_next_to_settings() {
        // Always available (it's how you switch Macs), connected or not, in both menus.
        for s in [MenuState::default(), MenuState { connected: true, ..Default::default() }, MenuState { paused: true, ..Default::default() }] {
            for m in [build(&s), system_items(&s)] {
                assert_eq!(state(&m, Cmd::Connections), (false, true));
                let text = to_text(&m);
                assert!(text.contains("Computers…\nSettings…"), "{text}");
            }
        }
        // Appended, so older ids keep their values.
        assert_eq!(Cmd::SetUp.id(), ID_BASE + 16 * 36);
        assert_eq!(Cmd::Connections.id(), ID_BASE + 16 * 37);
        assert_eq!(Cmd::from_name("connections"), Some(Cmd::Connections));
    }

    #[test]
    fn mac_shortcuts() {
        assert_eq!(
            mac_shortcut(Cmd::SendSpotlight).unwrap(),
            vec![(0xE3, true), (0x2C, true), (0x2C, false), (0xE3, false)]
        );
        assert_eq!(
            mac_shortcut(Cmd::SendForceQuit).unwrap(),
            vec![(0xE3, true), (0xE2, true), (0x29, true), (0x29, false), (0xE2, false), (0xE3, false)]
        );
        assert_eq!(mac_shortcut(Cmd::SendLockScreen).unwrap()[..3], [(0xE0, true), (0xE3, true), (0x14, true)]);
        assert_eq!(mac_shortcut(Cmd::SendScreenshot).unwrap()[2], (0x22, true));
        assert_eq!(mac_shortcut(Cmd::SendMissionControl).unwrap()[1], (0x52, true));
        assert_eq!(mac_shortcut(Cmd::SendAppSwitcher).unwrap()[1], (0x2B, true));
        assert_eq!(mac_shortcut(Cmd::Settings), None);
        // every shortcut releases what it pressed
        for c in ALL {
            if let Some(seq) = mac_shortcut(c) {
                let downs: Vec<u16> = seq.iter().filter(|k| k.1).map(|k| k.0).collect();
                let mut ups: Vec<u16> = seq.iter().filter(|k| !k.1).map(|k| k.0).collect();
                ups.reverse();
                assert_eq!(downs, ups, "{c:?}");
            }
        }
    }

    #[test]
    fn display_prefs() {
        assert_eq!(Cmd::DisplayRetina.display_pref(), Some(3));
        assert_eq!(Cmd::DisplayManual.display_pref(), Some(4));
        assert_eq!(display_pref_name(2), "smooth");
        assert_eq!(DisplayInfo::default().describe(), "unknown");
        assert_eq!(DisplayInfo { preference: 1, mode_w: 2560, mode_h: 1440, hidpi: false }.describe(), "2560×1440");
    }
}

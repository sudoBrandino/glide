//! The viewer: Win32 window + message loop (input, cursor, fullscreen) on the UI thread,
//! a render thread that owns D3D11 / the MF decoders / the swap chain, and the session thread
//! (`viewer::session`), which reaches this window through `Win`. Frames go network → render thread
//! over a bounded video queue and are presented as soon as they decode. With *Show all displays* there
//! are more windows, each with a render thread of its own (`views`); the rest is there once.
//!
//! UX layer: local hotkeys (`hotkeys`), a stats HUD and toasts drawn by the renderer, persisted
//! preferences / per-monitor window placement (`config::Store`), the pairing dialog (`prompt`,
//! security v2: key pinning + a 6-digit code confirmed on both screens), and a tray icon (`tray`).

use super::clipboard;
use super::files;
use super::audio::Audio;
use super::cursor::{create_cursor, destroy_cursor};
use super::d3d::Gpu;
use super::decoder::Decoder;
use super::prompt::{Kind, Mark, Middle, Prompt};
use super::render::{FrameStatsEvent, Readback, Renderer};
use super::scanout::ScanoutClock;
use super::{connbar as cbar, menu, placement, prompt, seckey, touch, tray, usb, views};
use crate::menu_model::{self, Cmd};
use crate::config::{self, Store};
use crate::decoding::{Fault, Found, Next, Part as VideoPart, Showing, Watch, HOPELESS, PROCESSOR_WIDTH};
use crate::displays::{self, DisplayState};
use crate::hid;
use crate::hotkeys::{self, Action};
use crate::input::{self, KeyCtx, KeyOutcome, KeyRouter, MediaKey, WheelState};
use crate::blockcode;
use crate::held_picture::{HeldPicture, NOT_LIVE};
use crate::hud;
use crate::pace::{self, Pace, Totals};
use crate::net::{Auth, Connection, PairPrompt, PairingUi, Sender};
use crate::peers;
use crate::pointer::Phase;
use crate::protocol::{self, ClientMsg, HostMsg, HostType, Mode, VideoConfig};
use crate::render_queue::{DecoderRetry, RenderQueue, RenderReceiver, SharpRetry};
use crate::ui::session::{Bar, Part};
use crate::session_log::{Decoded, LocalClose};
use crate::util::{letterbox, now_us, present_rect};
use crate::view_size;
use crate::viewer::microphone::{Here, Microphone};
use crate::viewer::panes::Pane;
use crate::viewer::session::{
    hello_for, hello_name, run_connection, session_thread, set_status, short_error, sk_usable, start_input_thread, usb_usable, Event, Extras,
    ManagedRun, Platform, RenderCmd, Session, Shared, SkSetup, Sound, Source, Start, FINISH_LIMIT,
};
pub use crate::viewer::session::{Connector, Target};
use crate::viewer::typing::{self, Typing};
use crate::viewer::pads;
use crate::viewer::pointer::Do;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::{
    GetCurrentInputMessageSource, GetRawInputData, RegisterRawInputDevices, HRAWINPUT, IMDT_TOUCHPAD, INPUT_MESSAGE_SOURCE, MOUSE_MOVE_ABSOLUTE,
    RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct Options {
    pub ctrl_as_cmd: bool,
    pub mode: Mode,
    pub host_label: String,
    /// What this PC decodes (`decoders::found`).
    pub found: Found,
    /// Persisted preferences (HUD, mode, window placement).
    pub store: Store,
    /// Play the host's audio (§3.2); false with --no-audio / config "audio": false.
    pub audio: bool,
    /// Start muted (config "audio_muted").
    pub audio_muted: bool,
    /// Start in latency test mode (--latency-test / GLIDE_LATENCY_TEST=1; Ctrl+Alt+Shift+L).
    pub latency_test: bool,
    /// Clipboard sync switch at startup (config "clipboard" / --no-clipboard); toggled at runtime
    /// from the menu. ClientHello advertises clipboard support only while it is on.
    pub clipboard: bool,
    /// Open Disconnected (no dialing, no listening) until Connect (`signin::launch_paused`): started
    /// at sign-in, or by hand with no target. The window opens at normal size.
    pub start_paused: bool,
    /// Open the Connections window once the main window is up, so the user picks whom to connect
    /// to (`signin::pick_on_open`).
    pub pick_connection: bool,
    /// The Mac's saved name or address, for the paused status line (`signin::connect_label`).
    pub connect_label: String,
    /// `--session ID`: a session window of the Glide app (no tray icon of its own; Computers…
    /// and This computer… open the app, see `session_link`). None = `--viewer` (glide-client.exe).
    pub session: Option<String>,
}

const WM_APP_CURSOR: u32 = WM_APP + 1;
const WM_APP_CLOSED: u32 = WM_APP + 2;
const WM_APP_CONNECTED: u32 = WM_APP + 4;
const WM_APP_DISCONNECTED: u32 = WM_APP + 5;
/// wParam = `hotkeys::Action as u8`.
const WM_APP_HOTKEY: u32 = WM_APP + 6;
/// lParam = Box<PairRequest> (session thread → UI thread: show the pairing dialog).
const WM_APP_PAIR: u32 = WM_APP + 7;
/// Tray icon callback (see `tray`).
pub(super) const WM_APP_TRAY: u32 = WM_APP + 8;
/// Enter while paused (posted from the keyboard hook): Connect.
const WM_APP_CONNECT: u32 = WM_APP + 9;
const WM_APP_CONFIG_WARNING: u32 = WM_APP + 10;
/// Opened by hand without a target: show Connections (`Options::pick_connection`).
const WM_APP_PICK: u32 = WM_APP + 11;
/// The app asks for this session window (Connect on its computer, `session_link`).
const WM_APP_FOCUS: u32 = WM_APP + 12;
/// DisplayList / DisplayChanged arrived (session thread): refresh the connection bar label.
const WM_APP_DISPLAYS: u32 = WM_APP + 13;
/// Other windows are needed than there are (session thread, `Event::Panes`).
const WM_APP_PANES: u32 = WM_APP + 14;
/// A window beside the main one: its render thread has ended.
pub(super) const WM_APP_DRAWN: u32 = WM_APP + 15;
/// The same: it can't show anything. The text for the log is in `uimsg`.
const WM_APP_FAILED: u32 = WM_APP + 16;
/// The app ends this session (`session_link`).
const WM_APP_END: u32 = WM_APP + 17;
const TITLE_TIMER: usize = 1;
const EXIT_TIMER: usize = 2;
const VIEW_TIMER: usize = 3;
/// Debounced save of the window placement after moves/resizes.
const PLACEMENT_TIMER: usize = 4;
/// `GLIDE_TEST_ACTIONS` test hook: fires one queued action per tick.
const TEST_ACTION_TIMER: usize = 5;
/// The host's InputCaps arrived (§3.6): send the lock-key state.
const WM_APP_INPUTCAPS: u32 = WM_APP + 0x40;
/// Not all of a typed text was seen on the host (§3.6).
const WM_APP_TEXTMISSING: u32 = WM_APP + 0x4F;
/// What the host's screen shows changed (§3.7).
const WM_APP_HOST_SCREEN: u32 = WM_APP + 0x41;
/// The host is open to anyone there (§12.4).
const WM_APP_NOT_LOCKED: u32 = WM_APP + 0x42;
/// This PC's microphone went on or off for the other computer, or somebody listens now (§14).
const WM_APP_MICROPHONE: u32 = WM_APP + 0x4E;
/// A lock key changed: read and send the new state once Windows has applied it.
const LOCK_TIMER: usize = 0x40;
/// While focused: notice the secure desktop (Ctrl+Alt+Del, UAC) taking the keyboard mid-chord.
const DESKTOP_TIMER: usize = 0x41;
const DESKTOP_TICK_MS: u32 = 500;
/// What is due for fingers and the pen.
const TOUCH_TIMER: usize = 0x42;
/// What is due of a text that is being typed on the other computer.
const TYPE_TIMER: usize = 0x43;
/// How far two fingers move for one notch of the protocol, in logical units. As a touchpad on Linux.
const TOUCH_NOTCH: f64 = 48.0;
/// A DESKTOP_TIMER gap this long: the UI thread stalled past `LowLevelHooksTimeout` (≤ 1 s).
const UI_STALL: Duration = Duration::from_millis(1000);

/// Wake the session thread (managed-session progress from `managed.rs`).
pub(super) fn wake_session() {
    if let Some(ctx) = UI.get() {
        ctx.shared.wake_session();
    }
}

/// Process-wide UI context (the low-level keyboard hook has no user pointer).
struct UiCtx {
    /// Ctrl → Command, Win → Control (menu → Input toggles it; read by the keyboard hook).
    ctrl_as_cmd: AtomicBool,
    natural_scrolling: AtomicBool,
    /// Of the window in use, for what Glide says there.
    front_tx: Mutex<Arc<RenderQueue<RenderCmd>>>,
    shared: Arc<Shared>,
    store: Mutex<Store>,
    /// Audio output (None with --no-audio).
    audio: Option<Arc<Audio>>,
    pads: Option<pads::Running>,
    /// What this PC decodes, less what failed since.
    found: Mutex<Found>,
    /// This PC's microphone, off until the user turns it on.
    microphone: Option<Arc<Microphone>>,
    /// The main window, for the microphone's threads; 0 until it exists.
    microphone_tells: AtomicIsize,
}

static UI: OnceLock<UiCtx> = OnceLock::new();

/// One `GLIDE_TEST_ACTIONS` step: a hotkey action, `menu:<cmd>`, or `bar` (reveal the bar).
#[derive(Debug, Clone, Copy)]
enum TestStep {
    Action(Action),
    Menu(Cmd),
    Bar,
}

impl TestStep {
    fn parse(s: &str) -> Option<TestStep> {
        let s = s.trim();
        if s == "bar" {
            return Some(TestStep::Bar);
        }
        if let Some(c) = s.strip_prefix("menu:") {
            return Cmd::from_name(c).map(TestStep::Menu);
        }
        Action::from_name(s).map(TestStep::Action)
    }
}

/// UI-thread-only mutable state of the session. What each window has of its own is a `views::View`.
#[derive(Default)]
struct UiState {
    hook: Option<HHOOK>,
    keys: KeyRouter,
    wheel: WheelState,
    /// Relative mouse mode (§3.6 MouseDelta): raw input registered, cursor hidden and confined to
    /// this window.
    relative: Option<HWND>,
    /// Last LockState sent (None: not since connect / focus gain).
    sent_locks: Option<u8>,
    buttons_down: u8,
    /// Local shape revision and the actual raster dimensions.
    cursor_cache: HashMap<(u64, u32, u32), HCURSOR>,
    /// The window with the keyboard.
    focused: Option<HWND>,
    /// The tray icon's text.
    tip: String,
    /// Ctrl+Alt+Shift+K: keyboard released to Windows (no LL hook, nothing forwarded).
    kb_released: bool,
    /// Last DESKTOP_TIMER tick (None while unfocused): a long gap means this thread stalled.
    desktop_tick: Option<Instant>,
    hud_on: bool,
    /// The main window's.
    last_hud: Vec<String>,
    test_actions: Vec<TestStep>,
    /// Mouse buttons whose down went to the connection bar (their ups aren't forwarded either).
    bar_buttons: u8,
    /// Enter connected while paused: its repeats and key-up are ours too.
    enter_connects: bool,
    /// The current left press is the one that activated the window (it doesn't Connect).
    activation_click: bool,
    /// Started at sign-in over a remembered fullscreen/maximized placement, shown windowed: don't
    /// save that as the new placement until the user resizes, maximizes or toggles fullscreen.
    placement_hold: bool,
    tray: Option<tray::Tray>,
    /// The last tray balloon was "files received": clicking it shows them in Explorer.
    balloon_shows_files: bool,
    last_latency_report: Option<Instant>,
    last_latency_log: Option<Instant>,
    /// The pictures a second that the host was last asked for, while the processor decodes (`check_pace`).
    asked_fps: u8,
    typing: Typing,
}

thread_local! {
    static STATE: RefCell<UiState> = RefCell::new(UiState::default());
}

fn ui() -> &'static UiCtx {
    UI.get().expect("UI context")
}

/// What this PC decodes now.
fn found() -> Found {
    *ui().found.lock().unwrap()
}

/// The mode before a decoder failed and `use_less` chose Fast.
static MODE_BEFORE: Mutex<Option<Mode>> = Mutex::new(None);

/// The PC woke up at this time: its graphics driver may need a moment (`Watch::disturbed`).
static WOKE: Mutex<Option<Instant>> = Mutex::new(None);

/// What the windows show now.
static SHOWING: Mutex<Showing> = Mutex::new(Showing::none());

/// In a window whose display the graphics card has no room for beside the others.
const NO_ROOM: &str = "This PC can’t show one more display. Close another window to make room.";

/// The person starts a new session: what failed in the last one gets another chance, unless it keeps
/// failing (`decoding::went`). On the UI thread.
fn use_all_again() {
    let new = super::decoders::known();
    let old = std::mem::replace(&mut *ui().found.lock().unwrap(), new);
    let before = MODE_BEFORE.lock().unwrap().take();
    if new == old {
        return;
    }
    crate::viewer_log!("decoder: a new session, trying again what works here: {new:?}");
    if let Some(m) = before.filter(|_| new.sharp()) {
        ui().shared.mode.store(m as u8, Ordering::Relaxed);
    }
    if old.on_processor() && !new.on_processor() {
        STATE.with(|s| s.borrow_mut().asked_fps = 0);
        views::each(|v| v.pace = None);
        views::all().into_iter().for_each(check_view);
    }
}

/// The config of a process without a viewer (the app): the file itself, read for each use, as
/// session windows change it too.
fn store_on_disk() -> Store {
    Store::open(config::config_dir()).0
}

/// This process is a viewer (a session window), not the app.
pub(super) fn is_viewer() -> bool {
    UI.get().is_some()
}

/// A copy of the live config store (setup dialog).
pub(super) fn store_snapshot() -> Store {
    UI.get().map_or_else(store_on_disk, |ui| ui.store.lock().unwrap().clone())
}

/// Pin-store key of the target this viewer is running with (may be a command-line override of
/// the saved active connection).
pub(super) fn running_pin_target() -> String {
    ui().shared.pin_target.clone()
}

/// Not connected and not trying to (paused): Connect on the running target resumes it.
pub(super) fn is_paused() -> bool {
    ui().shared.paused.load(Ordering::Relaxed)
}

/// Connect to the running target (Connections → Connect on the connection already in use while
/// paused): the same as the tray's Connect.
pub(super) fn connect_now() {
    if is_paused() {
        set_paused(false);
    }
}

/// Change and save the live config (setup dialog).
pub(super) fn update_store(f: impl FnOnce(&mut config::Config)) {
    match UI.get() {
        Some(ui) => ui.store.lock().unwrap().update(f),
        None => store_on_disk().update(f),
    }
}

/// `update_store` for changes the user must hear about when they can't be saved (unpairing).
pub(super) fn try_update_store(f: impl FnOnce(&mut config::Config)) -> std::io::Result<()> {
    match UI.get() {
        Some(ui) => ui.store.lock().unwrap().try_update(f),
        None => store_on_disk().try_update(f),
    }
}

/// For Settings: all of the change, or an error and nothing of it.
pub(super) fn update_store_or_undo(f: impl FnOnce(&mut config::Config)) -> std::io::Result<()> {
    match UI.get() {
        Some(ui) => ui.store.lock().unwrap().update_or_undo(f),
        None => store_on_disk().update_or_undo(f),
    }
}

/// This viewer's key fingerprint (Settings → Network & security).
static VIEWER_FINGERPRINT: OnceLock<String> = OnceLock::new();

pub(super) fn viewer_fingerprint() -> String {
    let load = || crate::identity::load_or_create(config::config_dir().as_deref()).map(|(i, _)| i.fingerprint()).unwrap_or_default();
    VIEWER_FINGERPRINT.get().cloned().unwrap_or_else(load)
}

/// What the Settings window needs to know about this run: its pin targets, whether audio
/// playback is running, and what this PC decodes.
pub(super) fn settings_running() -> (crate::settings::Running, Found) {
    let Some(ui) = UI.get() else {
        return (crate::settings::Running { pins: Vec::new(), audio: true }, super::decoders::known());
    };
    let sh = &ui.shared;
    let pins = std::iter::once(sh.pin_target.clone()).chain(sh.pin_fallback.clone()).collect();
    (crate::settings::Running { pins, audio: ui.audio.is_some() }, found())
}

/// Settings window (OK / Apply): the config is already saved; switch what applies at once.
pub(super) fn apply_live_settings(hwnd: HWND, changes: &[crate::settings::Live]) {
    use crate::settings::Live;
    if !is_viewer() {
        return;
    }
    for &l in changes {
        match l {
            Live::Hud(on) => {
                set_hud_on(on);
            }
            Live::BarPinned(on) => set_bars_pinned(on),
            Live::Mode(m) => {
                let (next, _) = config::resolve_mode(m, &config::Config::default(), found().sharp());
                if next != current_mode() {
                    switch_mode(next, false);
                }
            }
            // The config is saved already.
            Live::StreamResolution(r) => set_stream_resolution(r, false),
            Live::Bitrate(rate) => {
                if connected() {
                    send(rate.set_mode(current_mode(), 0));
                }
            }
            Live::CtrlAsCmd(on) => {
                if ui().ctrl_as_cmd.load(Ordering::Relaxed) != on {
                    release_all(); // held keys were sent with the old mapping
                    ui().ctrl_as_cmd.store(on, Ordering::Relaxed);
                }
            }
            Live::NaturalScrolling(on) => ui().natural_scrolling.store(on, Ordering::Relaxed),
            Live::Controllers(on) => ui().pads.iter().for_each(|p| p.turn(on)),
            Live::AudioMuted(muted) => {
                if let Some(a) = ui().audio.as_ref().filter(|a| a.muted() != muted) {
                    a.set_muted(muted);
                    send(ClientMsg::AudioEnable { enabled: !muted });
                    update_titles();
                }
            }
            Live::Clipboard(on) => {
                if clipboard::is_active() != on {
                    clipboard::set_active(views::main(), on);
                    if connected() && clipboard::needs_reconnect() {
                        do_action(hwnd, Action::Reconnect);
                    }
                }
            }
            Live::ClipboardSecrets(on) => clipboard::set_sync_secrets(on),
            Live::UsbOff => {
                usb::turned_off(hwnd);
                show_marks();
            }
        }
    }
    if !changes.is_empty() {
        toast("Settings saved");
    }
}

fn send(msg: ClientMsg) {
    ui().shared.send(msg);
}

/// Something about the picture in `hwnd`. Nothing, if that has no stream now.
fn send_about(hwnd: HWND, msg: ClientMsg) -> bool {
    let m = views::source(hwnd).and_then(|s| s.about(msg));
    m.map(send).is_some()
}

/// `Shared::close_connection`.
fn close_connection(s: Sender, why: LocalClose, wait: Option<Duration>) {
    ui().shared.close_connection(s, why, wait);
}

fn host_has(flag: u32) -> bool {
    ui().shared.input_caps.load(Ordering::Relaxed) & flag != 0
}

/// Paused and not connected: Enter or a click in the window connects (`signin::paused_status`).
fn paused_idle() -> bool {
    ui().shared.paused.load(Ordering::Relaxed) && !connected()
}

/// Ctrl, Alt, Shift or Win is down (Alt+Enter is fullscreen, not Connect).
fn modifier_held() -> bool {
    [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } as u16 & 0x8000 != 0)
}

/// Keys go to the Mac (connected, keyboard not released, and not a view-only managed session).
fn forwarding() -> bool {
    connected() && !STATE.with(|s| s.borrow().kb_released) && super::managed::keyboard_control()
}

fn connected() -> bool {
    ui().shared.sender.lock().unwrap().is_some()
}

/// What the host says it is; None for hosts before 0.9.6, and before it has said it.
pub(super) fn host_type() -> Option<HostType> {
    *ui().shared.host_type.lock().unwrap()
}

fn host_receives_files() -> bool {
    files::peer_flags().is_some_and(|f| f & protocol::FILE_CAPS_RECEIVE != 0)
}

pub(super) fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    ((rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32)
}

fn video_rect(hwnd: HWND) -> (i32, i32, i32, i32) {
    let (cw, ch) = client_size(hwnd);
    let c = views::source(hwnd).map(|s| *s.feed().config.lock().unwrap());
    c.map_or((0, 0, 0, 0), |c| present_rect(cw, ch, c.width as u32, c.height as u32))
}

/// Measure the window again soon (coalesces a burst of WM_SIZE / WM_MOVE).
fn schedule_view_check(hwnd: HWND) {
    unsafe {
        SetTimer(Some(hwnd), VIEW_TIMER, 100, None);
    }
}

/// The view size for the window's client area now, within Stream resolution (None: minimized).
fn measure_view(hwnd: HWND) -> Option<(u16, u16)> {
    let (cw, ch) = client_size(hwnd);
    if unsafe { IsIconic(hwnd).as_bool() } {
        return None;
    }
    let pace = views::with(hwnd, |v| v.pace.as_ref().map(|p| p.level())).flatten();
    view_size::request(cw, ch, stream_resolution()).map(|v| pace::at_most(v, pace.and_then(|l| l.width)))
}

/// Stream resolution as chosen, or what the processor decodes in time.
fn stream_resolution() -> view_size::StreamResolution {
    if found().on_processor() {
        return view_size::StreamResolution::Max1920;
    }
    ui().store.lock().unwrap().config.stream_resolution()
}

/// The refresh rate of the window's monitor.
fn monitor_rate(hwnd: HWND) -> u8 {
    unsafe { super::monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) }.map_or(60, |m| m.fps)
}

/// While the processor decodes, the video may come faster than it can: asks the host for fewer
/// pictures then, and for smaller ones if that isn't enough (`Pace`). `rate`: the monitor's. Each
/// window has a decoder and a pace of its own.
fn check_pace(hwnd: HWND, rate: u8) {
    if !found().on_processor() {
        return;
    }
    let Some(source) = views::source(hwnd) else { return };
    let (n, st) = (|c: &AtomicU64| c.load(Ordering::Relaxed), &source.feed().stats);
    let totals = Totals { pictures: n(&st.decoded), busy: Duration::from_micros(n(&st.decode_us_total)), skips: n(&st.session.overflows) };
    let width = (client_size(hwnd).0).min(PROCESSOR_WIDTH);
    let windows = views::shown().len();
    let changed = views::with(hwnd, |v| {
        let first = v.pace.is_none();
        let now = Instant::now();
        let pace = v.pace.get_or_insert_with(|| Pace::new(rate.min(60), now));
        let new = pace.share(windows, crate::util::cores(), now);
        let new = new.or_else(|| pace.look(now, totals, width).filter(|_| connected()));
        new.or(first.then(|| pace.level()))
    });
    if let Some(l) = changed.flatten() {
        crate::viewer_log!("the processor decodes: asking for {} pictures a second{}", l.fps, l.width.map(|w| format!(", at most {w} wide")).unwrap_or_default());
        check_view_as(hwnd, true);
    }
    // How many pictures a second the host sends holds for all displays.
    if let Some(fps) = paced_rate().filter(|_| connected()) {
        if STATE.with(|s| std::mem::replace(&mut s.borrow_mut().asked_fps, fps)) != fps {
            send(bitrate_preset().set_mode(current_mode(), fps));
        }
    }
}

/// While the processor decodes: the pictures a second that the slowest of the open windows can take.
fn paced_rate() -> Option<u8> {
    views::shown().into_iter().filter_map(|h| views::with(h, |v| v.pace.as_ref().map(|p| p.level().fps)).flatten()).min()
}

/// Update the view size from the window's client area and tell the host once it has settled
/// (`view_size::Debounce`): the host rebuilds its virtual display for every new size.
pub(super) fn check_view(hwnd: HWND) {
    check_view_as(hwnd, false);
}

/// `check_view`; `now`: send a changed size at once (Stream resolution was changed, not the window).
fn check_view_as(hwnd: HWND, now: bool) {
    let sh = &ui().shared;
    let Some(source) = views::source(hwnd) else { return };
    let feed = source.feed();
    let main = source.pane == Pane::Main;
    let monitor = unsafe { super::monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) };
    let rate = monitor.as_ref().map_or(60, |m| m.fps);
    check_pace(hwnd, rate);
    let fps = paced_rate().unwrap_or(rate);
    if let (Some(m), None, true) = (monitor, sh.view_override, main) {
        let percent = unsafe { GetDpiForWindow(hwnd) } * 100 / 96;
        *sh.screen.lock().unwrap() = view_size::screen(m.w as u32, m.h as u32, percent, stream_resolution());
    }
    let measured = sh.view_override.or_else(|| measure_view(hwnd));
    let sent = *feed.sent_view.lock().unwrap();
    let t = Instant::now();
    let (latest, poll) = views::with(hwnd, |v| {
        v.view_debounce.observe(measured, t);
        (v.view_debounce.latest(), v.view_debounce.poll((sent != (0, 0)).then_some(sent), t))
    })
    .unwrap_or((None, view_size::Poll::Idle));
    let first = {
        let mut view = feed.view.lock().unwrap();
        let first = view.0 == 0 && latest.is_some();
        let (w, h) = latest.unwrap_or((view.0, view.1));
        *view = (w, h, fps);
        first
    };
    if first && !main {
        sh.panes(|_| ()); // now its stream can start
    }
    let poll = match poll {
        view_size::Poll::Wait(_) if now => latest.map_or(view_size::Poll::Idle, view_size::Poll::Send),
        p => p,
    };
    // The main window's stream is paused while that is closed.
    if sh.view_override.is_none() && connected() && unsafe { IsWindowVisible(hwnd) }.as_bool() {
        match poll {
            view_size::Poll::Send((w, h)) => {
                // A stream that doesn't run hears it when it starts.
                let sent = if main {
                    sh.send_view((w, h));
                    true
                } else {
                    send_about(hwnd, ClientMsg::ViewSize { view_w: w, view_h: h })
                };
                if sent {
                    *feed.sent_view.lock().unwrap() = (w, h);
                    let (cw, ch) = client_size(hwnd);
                    let res = stream_resolution();
                    crate::viewer_log!("view size -> {w}x{h} (window {cw}x{ch}, {}); sent ViewSize", res.label());
                }
            }
            view_size::Poll::Wait(d) => unsafe {
                SetTimer(Some(hwnd), VIEW_TIMER, d.as_millis().clamp(10, 1000) as u32, None);
            },
            // The window may be as large on another screen.
            view_size::Poll::Idle if main => sh.tell_screen(),
            view_size::Poll::Idle => {}
        }
    }
    update_titles();
}

/// Stream resolution (menu or Settings): remembered in the config, sent to the host at once.
fn set_stream_resolution(r: view_size::StreamResolution, persist: bool) {
    if persist {
        ui().store.lock().unwrap().update(|c| c.set_stream_resolution(r));
    }
    for h in views::shown() {
        check_view_as(h, true);
    }
    if persist {
        toast(format!("Stream resolution: {}{}", r.label(), if connected() { "" } else { " — applies when connected" }));
    }
}

// ------------------------------------------------------------------ render thread

/// What the render thread does with one command of a drained batch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FramePlan {
    Normal,
    /// Base frame: decode (the decoder's reference chain needs it) but don't copy the output or
    /// touch the canvas — a later full base frame in the same batch repaints everything.
    SkipCopy,
    /// Don't decode at all: a sharp-layer IDR a later full frame (base or sharp) repaints, or a
    /// base frame before a Config (which resets the decoder and canvas anyway).
    SkipDecode,
}

/// A batch command as `plan_batch` sees it.
#[derive(Clone, Copy, Debug)]
enum BatchItem {
    Config,
    /// `full`: repaints the whole canvas (keyframe, or no dirty rects).
    Base { keyframe: bool, full: bool },
    Sharp,
    Other,
}

/// Plans a batch of render commands drained together (decode bursts after a stall). Only a full
/// base frame (or a Config) supersedes earlier base frames: if it fails to decode, the decoder is
/// reset and a keyframe requested, so the picture heals. A sharp frame never supersedes base
/// frames — if its decode failed, the dirty rects of skipped base frames would be lost from the
/// canvas until the next full frame. `need_key`/`has_dec`: the base decoder's state before the
/// batch; `can_sharp`: a sharp decoder exists or can be created.
fn plan_batch(items: &[BatchItem], need_key: bool, has_dec: bool, can_sharp: bool, out: &mut Vec<FramePlan>) {
    out.clear();
    out.resize(items.len(), FramePlan::Normal);
    // Forward: which base frames the decoder will take (after a Config only from a keyframe on).
    let mut accepted = vec![false; items.len()];
    let (mut sim_need_key, mut sim_has_dec) = (need_key, has_dec);
    for (i, it) in items.iter().enumerate() {
        match *it {
            BatchItem::Config => {
                sim_need_key = true;
                sim_has_dec = true;
            }
            BatchItem::Base { keyframe, .. } => {
                accepted[i] = sim_has_dec && (!sim_need_key || keyframe);
                if accepted[i] {
                    sim_need_key = false;
                }
            }
            _ => {}
        }
    }
    // Backward: what a later command repaints.
    let (mut later_base_full, mut later_config, mut later_sharp) = (false, false, false);
    for i in (0..items.len()).rev() {
        match items[i] {
            BatchItem::Config => {
                later_base_full = true;
                later_config = true;
            }
            BatchItem::Sharp => {
                if later_base_full || later_sharp {
                    out[i] = FramePlan::SkipDecode;
                } else if can_sharp {
                    later_sharp = true;
                }
            }
            BatchItem::Base { full, .. } => {
                if later_config {
                    out[i] = FramePlan::SkipDecode;
                } else if later_base_full {
                    out[i] = FramePlan::SkipCopy;
                }
                if accepted[i] && full {
                    later_base_full = true;
                }
            }
            BatchItem::Other => {}
        }
    }
}

/// What the base decoder's latest output changes on the canvas.
#[derive(Debug, PartialEq, Eq)]
enum Repaint {
    Rects(Vec<protocol::Rect>),
    Full,
}

/// Dirty rects (§3.1) by the sample time of the access unit they came with. A decoder may output
/// a frame later than its input, or two at once, so an output's rects are the union over every
/// access unit up to the one it shows (each output copied over the previous one).
#[derive(Default)]
struct RectQueue {
    /// (input sample time, rects; None = a full change).
    q: std::collections::VecDeque<(i64, Option<Vec<protocol::Rect>>)>,
    /// Logged once that this decoder restamps its outputs.
    warned: bool,
}

impl RectQueue {
    /// More than any decoder's delay; the oldest entry goes first.
    const MAX: usize = 16;

    fn push(&mut self, t: i64, rects: Option<Vec<protocol::Rect>>) {
        if self.q.len() >= Self::MAX {
            self.q.pop_front();
        }
        self.q.push_back((t, rects));
    }

    fn clear(&mut self) {
        self.q.clear();
    }

    /// The change for the decoder's latest output, stamped `out` (None: not stamped). Also
    /// returns true when `out` matches no queued input (the decoder restamps its outputs).
    fn take(&mut self, out: Option<i64>) -> (Repaint, bool) {
        // Unstamped, it is one of the queued units: outside the union of all of them nothing
        // changed since the canvas, so that union covers it (and later outputs repaint fully).
        let upto = match out {
            Some(t) if !self.q.iter().any(|(it, _)| *it == t) => {
                self.q.clear();
                return (Repaint::Full, true);
            }
            Some(t) => t,
            None => i64::MAX,
        };
        if self.q.is_empty() {
            return (Repaint::Full, false);
        }
        let mut union = Some(Vec::new());
        while self.q.front().is_some_and(|(it, _)| *it <= upto) {
            let (_, r) = self.q.pop_front().unwrap();
            union = match (union, r) {
                (Some(mut u), Some(rs)) => {
                    u.extend(rs);
                    Some(u)
                }
                _ => None,
            };
        }
        (union.map_or(Repaint::Full, Repaint::Rects), false)
    }
}

/// The D3D device is gone (TDR, driver update or crash, GPU removed): why. Every object on it
/// fails from now on, so the render thread rebuilds instead of retrying.
fn device_lost(gpu: &Gpu) -> Option<String> {
    unsafe { gpu.device.GetDeviceRemovedReason() }.err().map(|e| e.to_string())
}

/// The base decoder fails at what the host sends: do without what failed, until the person starts a
/// new session (`use_all_again`).
/// `failures`: what this counts for (`decoding::went`).
/// Only a stream without HEVC needs a new connection, which the session thread makes at once.
fn use_less(shared: &Shared, next: Next, failures: u32) {
    let Some(part) = next.gives_up() else { return };
    let has_less = {
        let mut f = ui().found.lock().unwrap();
        let before = *f;
        match part {
            VideoPart::H264Card => f.h264_card = false,
            VideoPart::Hevc444 => f.hevc444 = false,
            VideoPart::Hevc => f.hevc = false,
        }
        *f != before
    };
    // The same answer again (a host that sends HEVC all the same) changes nothing.
    if !has_less {
        return;
    }
    crate::viewer_log!("decoder: {}", match next {
        Next::Processor => "the graphics card fails at H.264; the processor takes over",
        Next::Fast => "4:4:4 fails; asking for Fast mode",
        _ => "HEVC fails; connecting again for H.264",
    });
    // A Glide Cloud session can't be dialed again from here: `run_managed` tells the person to connect
    // again, and that must work then.
    let managed = super::managed::active().is_some();
    super::decoders::went(vec![part], if managed { HOPELESS } else { failures });
    if next == Next::Processor {
        return; // `check_pace` asks for what the processor can do
    }
    MODE_BEFORE.lock().unwrap().get_or_insert(current_mode());
    shared.mode.store(Mode::Fast as u8, Ordering::Relaxed);
    if let Some(sender) = shared.codec_sender(next) {
        apply_codec_fallback(shared, sender, next);
    }
}

fn apply_codec_fallback(shared: &Shared, s: Sender, next: Next) {
    if next == Next::Fast {
        let _ = s.send(&bitrate_preset().set_mode(Mode::Fast, 0));
        return;
    }
    if super::managed::active().is_none() {
        shared.reconnect.store(true, Ordering::Relaxed);
        toast("This PC can’t show that kind of video. Switching to another…");
    }
    shared.close_connection(s, LocalClose::Codec, None);
}

/// Draws one window: what comes through `rx`, which is about `source`.
pub(super) fn render_thread(hwnd_raw: isize, rx: RenderReceiver<RenderCmd>, source: Source, init: (u32, u32)) {
    super::use_physical_pixels();
    let hwnd = HWND(hwnd_raw as *mut _);
    let (shared, feed, is_main) = (&source.shared, source.feed(), source.pane == Pane::Main);
    let fail = |e: String| {
        if !is_main {
            super::uimsg::post(hwnd_raw, WM_APP_FAILED, e);
            return;
        }
        crate::viewer_log!("fatal: {e}");
        *shared.status.lock().unwrap() = Some(e);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_CLOSED, WPARAM(0), LPARAM(0));
        }
    };
    let request_keyframe = || {
        let sender = shared.sender.lock().unwrap().clone();
        if let (Some(s), Some(m)) = (sender, source.about(ClientMsg::RequestKeyframe)) {
            feed.stats.session.keyframe_requests.fetch_add(1, Ordering::Relaxed);
            let _ = s.send(&m);
        }
    };
    let mut gpu = match Gpu::new() {
        Ok(g) => g,
        Err(e) => return fail(format!("D3D11 init failed: {e}")),
    };
    let tearing = std::env::var("GLIDE_TEARING").map(|v| v == "1").unwrap_or(false);
    let mut renderer = match Renderer::new(&gpu, hwnd, init.0, init.1, tearing) {
        Ok(r) => r,
        Err(e) => return fail(format!("renderer init failed: {e}")),
    };
    let mut cfg = *feed.config.lock().unwrap(); // zero-sized until the first VideoConfig
    let mut sharp_cfg: Option<VideoConfig> = None;
    let mut dim = 1.0f32;
    let scale = || unsafe { GetDpiForWindow(hwnd).max(96) as f32 / 96.0 };
    // Toast: fully visible for TOAST_HOLD, then fades out over TOAST_FADE.
    const TOAST_HOLD: Duration = Duration::from_millis(1400);
    const TOAST_FADE: Duration = Duration::from_millis(350);
    let mut toast_since: Option<Instant> = None;
    let mut toast_text: Option<String> = None;
    let mut hud_lines: Option<Vec<String>> = None;
    // Base layer decoder (continuous 4:2:0 stream) and sharp-layer decoder (standalone 4:4:4 IDRs).
    let mut sdec: Option<Decoder> = None;
    let mut need_key = true;
    let describe = |d: &Option<Decoder>, s: &Option<Decoder>| {
        let one = |d: &Decoder| format!("{} {}", if d.d3d { "hw" } else { "sw" }, d.out_fmt.map(|f| f.name()).unwrap_or("?"));
        let mut t = d.as_ref().map(one).unwrap_or_else(|| "no decoder".into());
        if let Some(s) = s {
            t.push_str(&format!(" + {}", s.out_fmt.map(|f| f.name()).unwrap_or("?")));
        }
        t
    };
    // The HUD's decoder line. Only recomputed when a decoder is created or its output format
    // changes (not per frame); a "decoder error" stays until the next configuration.
    let update_decoder_desc = |d: &Option<Decoder>, s: &Option<Decoder>| {
        let want = describe(d, s);
        let mut desc = feed.decoder_desc.lock().unwrap();
        if !desc.starts_with("decoder error") && *desc != want {
            *desc = want;
        }
    };
    let mut watch = Watch::default();
    // What this window shows is known to the others, which may have no room beside it: then that isn't
    // given up for all of them, and this one says so (`no_room`) until it has a picture.
    struct Mark(isize, Cell<bool>);
    impl Mark {
        fn set(&self, kind: Option<(protocol::Codec, bool)>) {
            if self.1.replace(kind.is_some()) != kind.is_some() {
                SHOWING.lock().unwrap().set(self.0, kind, Instant::now());
            }
        }
    }
    impl Drop for Mark {
        fn drop(&mut self) {
            self.set(None);
        }
    }
    let showing = Mark(hwnd_raw, Cell::new(false));
    let no_room = Cell::new(false);
    let failed = |watch: &mut Watch, c: &VideoConfig, card: bool, fault: Fault| {
        let (kind, now) = ((c.codec, c.chroma == 1), Instant::now());
        let next = watch.failed(kind, card, fault, now);
        let instead = SHOWING.lock().unwrap().unless_elsewhere(hwnd_raw, kind, fault, next, now);
        if instead != next && !no_room.replace(true) {
            crate::viewer_log!("decoder: {} works in another window; no room for one more", c.codec.name());
        }
        instead
    };
    // The device turned out to be lost when a decoder couldn't be made on it: why.
    let gone: RefCell<Option<String>> = RefCell::default();
    let new_decoder = |gpu: &Gpu, c: &VideoConfig, watch: &mut Watch| -> Option<Decoder> {
        showing.set(None);
        loop {
            let card = found().h264_card;
            match Decoder::new(gpu, c, card || c.codec != protocol::Codec::H264) {
                Ok(d) => {
                    watch.start();
                    return Some(d);
                }
                Err(e) => {
                    crate::viewer_log!("decoder create failed ({} {}): {e}", c.codec.name(), c.chroma_name());
                    let why = device_lost(gpu);
                    let fault = if why.is_some() { Fault::Device } else { Fault::Making };
                    if why.is_some() {
                        gone.replace(why);
                    }
                    if let Some(t) = *WOKE.lock().unwrap() {
                        watch.woke(t);
                    }
                    let next = failed(watch, c, card, fault);
                    use_less(shared, next, 1);
                    if next == Next::Processor {
                        continue;
                    }
                    *feed.decoder_desc.lock().unwrap() = format!("decoder error: {e}");
                    return None;
                }
            }
        }
    };
    // Sharp-layer decoder creation failures back off (see `SharpRetry`) instead of retrying on
    // every sharp frame. Its errors are logged only, so the HUD keeps the base decoder's line
    // (the base layer still plays).
    let mut sdec_retry = SharpRetry::default();
    let new_sharp_decoder = |gpu: &Gpu, c: &VideoConfig, retry: &mut SharpRetry| -> Option<Decoder> {
        let r = Decoder::new(gpu, c, true);
        let wait = retry.record(r.is_ok(), Instant::now());
        match r {
            Ok(d) => Some(d),
            Err(e) => {
                let wait = wait.unwrap_or_default().as_secs();
                crate::viewer_log!("sharp decoder create failed ({} {}): {e}; retrying in {wait}s", c.codec.name(), c.chroma_name());
                if let Some(why) = device_lost(gpu) {
                    gone.replace(Some(why));
                }
                None
            }
        }
    };
    let reset_canvas = |renderer: &mut Renderer, c: &VideoConfig| {
        if let Err(e) = renderer.reset_canvas(c.width as u32, c.height as u32) {
            crate::viewer_log!("canvas create failed: {e}");
        }
    };
    let mut dec: Option<Decoder> = None;
    // The base decoder couldn't be created: retried about once a second (see `DecoderRetry`).
    let mut dec_retry = DecoderRetry::default();
    update_decoder_desc(&dec, &sdec);
    // What the panels show, kept to rebuild them after a device loss.
    let mut status_text: Option<String> = source.card();
    let mut said_no_room = false;
    let mut bar_shown: Option<Bar> = None;
    if let Some(s) = &status_text {
        let _ = renderer.set_overlay(Some(s), scale());
    }
    // Graphics device lost (TDR, driver update): why. Rebuilt at the top of the next iteration.
    let mut lost: Option<String> = None;
    let mut recovered = false;
    let mut last_rebuild: Option<Instant> = None;
    const MIN_REBUILD: Duration = Duration::from_secs(1);
    // While a driver is replaced, Windows draws in software. Wait this long for the card.
    const CARD_BACK: Duration = Duration::from_secs(60);
    // Dirty rects by access unit, matched to the decoder's output (see `RectQueue`).
    let mut rect_q = RectQueue::default();
    // Latency instrumentation: present -> scan-out from DXGI frame statistics, and (test mode)
    // canvas readback of the host's block-code pattern.
    let mut scan = ScanoutClock::new();
    let mut lt = LatencyTest::default();
    let mut last_info = Instant::now() - Duration::from_secs(10);

    // Direct back-buffer render path: when Some, the latest full frame lives in `dec.frame` or
    // `sdec.frame` and has not been applied to the RGB10A2 canvas yet. Full-frame un-dimmed
    // presents render YUV directly to the back buffer in one GPU pass; dirty-rect updates,
    // dimming, latency-test readback, or decoder teardown materialize the canvas lazily.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DirectSrc {
        Base,
        Sharp,
    }
    let mut direct_src: Option<DirectSrc> = None;
    let sync_canvas = |renderer: &mut Renderer, direct_src: &mut Option<DirectSrc>, dec: &Option<Decoder>, sdec: &Option<Decoder>| {
        if let Some(src) = direct_src.take() {
            let frame = match src {
                DirectSrc::Base => dec.as_ref().and_then(|d| d.frame.as_ref()),
                DirectSrc::Sharp => sdec.as_ref().and_then(|d| d.frame.as_ref()),
            };
            if let Some(f) = frame {
                renderer.apply(f, None);
            }
        }
    };

    // The last stream's picture, kept in the canvas (at its size) while the stream restarts.
    let mut held = HeldPicture::default();
    // Call right before a decoded frame of the current stream becomes the picture: ends the hold
    // and gives the canvas the new stream's size. The same iteration presents that frame.
    let start_picture = |renderer: &mut Renderer, held: &mut HeldPicture, c: &VideoConfig| {
        if let Some(t) = held.end(Instant::now()) {
            reset_canvas(renderer, c);
            crate::viewer_log!("video restarted ({}x{} {} {}); the last picture stayed up for {} ms", c.width, c.height, c.codec.name(), c.chroma_name(), t.as_millis());
        }
    };

    let mut cmds: Vec<RenderCmd> = Vec::new();
    let mut shown: Vec<u32> = Vec::new();
    let mut decoded: Vec<Decoded> = Vec::new();
    let mut batch_items: Vec<BatchItem> = Vec::new();
    let mut frame_plan: Vec<FramePlan> = Vec::new();

    let dump = crate::util::test_hook("GLIDE_DUMP_FRAME");
    // GLIDE_LOSE_DEVICE=N (test hook): acts N times as if the graphics device were lost, every 60 pictures.
    let mut lose: u32 = crate::util::test_hook("GLIDE_LOSE_DEVICE").and_then(|n| n.parse().ok()).unwrap_or(0);
    let mut seen = 0u32;
    // GLIDE_STUCK_DRAWING=1 (test hook): from here on a graphics driver that never answers.
    if crate::util::test_hook("GLIDE_STUCK_DRAWING").is_some() {
        crate::viewer_log!("test hook: drawing stands still for good");
        loop {
            std::thread::park();
        }
    }
    let finish = |renderer: &Renderer| {
        if let Some(p) = &dump {
            match renderer.dump_bmp(p) {
                Ok(()) => crate::viewer_log!("dumped last rendered frame to {p} (offscreen={})", renderer.is_offscreen()),
                Err(e) => crate::viewer_log!("dump failed: {e}"),
            }
        }
    };
    loop {
        if let Some(why) = lost.take().or_else(|| gone.take()) {
            gone.take(); // the same device
            // Everything on the old device is dead: decoders, renderer (swap chain, canvas,
            // panels), readbacks. Rebuild it all, backing off while the driver comes back.
            crate::viewer_log!("graphics device lost ({why}); rebuilding the renderer and decoders");
            direct_src = None;
            held = HeldPicture::default(); // it was on the lost device
            if let Some(t) = *WOKE.lock().unwrap() {
                watch.woke(t);
            }
            let next = watch.device_lost(Instant::now());
            if next != Next::Again {
                crate::viewer_log!("graphics device: lost again and again while decoding {}", cfg.codec.name());
                // The next session shouldn't go through that again: it rests at once.
                use_less(shared, next, HOPELESS);
            }
            if next == Next::H264 {
                // Nothing more of this stream: the new connection sends its own configuration.
                (cfg.width, cfg.height, sharp_cfg) = (0, 0, None);
            }
            showing.set(None);
            drop(dec.take());
            drop(sdec.take());
            sdec_retry = SharpRetry::default();
            lt = LatencyTest::default();
            scan = ScanoutClock::new();
            let (old_card, had_card, since) = ((gpu.vendor_id, gpu.device_id), !gpu.is_software(), Instant::now());
            drop(renderer);
            drop(gpu);
            let mut backoff = [250u64, 1000, 5000].into_iter().map(Duration::from_millis);
            // A device that keeps dying right after each rebuild isn't rebuilt more than once
            // per MIN_REBUILD.
            let mut delay = last_rebuild.map_or(Duration::ZERO, |t| MIN_REBUILD.saturating_sub(t.elapsed()));
            loop {
                // Wait, keeping what the panels and the next decoders need; frames are dropped
                // (a keyframe is requested once the device is back).
                let until = Instant::now() + delay;
                while let Some(left) = until.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()) {
                    rx.recv_batch(&mut cmds, Some(left));
                    for cmd in cmds.drain(..) {
                        match cmd {
                            RenderCmd::Quit => return,
                            RenderCmd::Config { cfg: c, .. } => {
                                cfg = c;
                                sharp_cfg = None;
                            }
                            RenderCmd::SharpConfig(c) => sharp_cfg = Some(c),
                            RenderCmd::Status(t) => {
                                dim = if t.is_some() { NOT_LIVE } else { 1.0 };
                                status_text = t;
                            }
                            RenderCmd::Hud(l) => hud_lines = l,
                            RenderCmd::Bar(t) => bar_shown = t,
                            _ => {}
                        }
                    }
                }
                let made = Gpu::new().and_then(|g| {
                    if had_card && g.is_software() && since.elapsed() < CARD_BACK {
                        return Err(windows::core::Error::new(E_FAIL, "the graphics card isn't back yet"));
                    }
                    let (w, h) = client_size(hwnd);
                    Renderer::new(&g, hwnd, w, h, tearing).map(|r| (g, r))
                });
                match made {
                    Ok((g, r)) => {
                        gpu = g;
                        renderer = r;
                        break;
                    }
                    Err(e) => {
                        delay = backoff.next().unwrap_or(Duration::from_secs(5));
                        crate::viewer_log!("graphics device: still unavailable ({e}); retrying in {} ms", delay.as_millis());
                        *feed.decoder_desc.lock().unwrap() = format!("decoder error: graphics device lost, retrying ({e})");
                    }
                }
            }
            last_rebuild = Some(Instant::now());
            if (gpu.vendor_id, gpu.device_id) == old_card {
                watch.disturbed(Instant::now());
            } else {
                // Another card (an external one was unplugged): what worked on the last one says nothing.
                crate::viewer_log!("graphics device: now {}", gpu.adapter_name);
                let new = super::decoders::look_again();
                let hevc = cfg.width > 0 && cfg.codec == protocol::Codec::Hevc;
                let (no_hevc, no_444) = (hevc && !new.hevc, hevc && cfg.chroma == 1 && !new.hevc444);
                // `use_less` takes away what this stream needs and the card can't do.
                *ui().found.lock().unwrap() = Found { hevc: new.hevc || no_hevc, hevc444: new.hevc444 || no_444, ..new };
                if no_hevc || no_444 {
                    use_less(shared, if no_hevc { Next::H264 } else { Next::Fast }, 1);
                }
            }
            if cfg.width > 0 && cfg.height > 0 {
                reset_canvas(&mut renderer, &cfg);
            }
            no_room.set(false);
            said_no_room = false;
            let _ = renderer.set_overlay(status_text.as_deref(), scale());
            let _ = renderer.set_hud(hud_lines.as_deref(), scale());
            if let Ok(Some((w, h))) = renderer.set_bar(bar_shown.as_ref(), scale()) {
                cbar::set_size(hwnd, w, h);
            }
            feed.decoder_desc.lock().unwrap().clear();
            rect_q.clear();
            dec = (cfg.width > 0).then(|| new_decoder(&gpu, &cfg, &mut watch)).flatten();
            dec_retry.record(cfg.width == 0 || dec.is_some(), Instant::now());
            update_decoder_desc(&dec, &sdec);
            need_key = true;
            feed.stats.showing_sharp.store(0, Ordering::Relaxed);
            request_keyframe();
            toast_text = Some("Graphics driver reset — video restored".into());
            let _ = renderer.set_toast(toast_text.as_deref(), scale());
            toast_since = Some(Instant::now());
            recovered = true;
            crate::viewer_log!("graphics device: rebuilt");
        }
        // Poll every 2 ms only while HUD or latency test awaits scan-out (or readbacks are in
        // flight); while a toast is fading, wake up ~30x/s to animate it; otherwise block cleanly.
        let latency_on = source.latency_active();
        let awaiting = latency_on && !renderer.is_offscreen() && shared.latency.lock().unwrap().awaiting_scanout(now_us());
        let wait = if recovered {
            Some(Duration::ZERO)
        } else if awaiting || !lt.pending.is_empty() {
            Some(Duration::from_millis(2))
        } else if toast_since.is_some() {
            Some(Duration::from_millis(33))
        } else {
            None
        };
        // A base frame was discarded for lack of a decoder: wake for the retry it is owed.
        let retry_wait = if dec.is_none() && cfg.width > 0 { dec_retry.wake_in(Instant::now()) } else { None };
        let wait = match (wait, retry_wait) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // Likewise for a sharp IDR discarded while the sharp decoder couldn't be created.
        let sharp_wait = if sdec.is_none() && lost.is_none() { sdec_retry.wake_in(Instant::now()) } else { None };
        let wait = match (wait, sharp_wait) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // Something Glide draws over the picture moves.
        let wait = match (wait, renderer.moves_in()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // Likewise to dim a held picture whose stream doesn't restart.
        let wait = match (wait, held.wake_in(Instant::now())) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let mut desc_dirty = false;
        if rx.recv_batch(&mut cmds, wait) {
            // Keep the last good picture. Replace the old decoder and its buffered output now
            // so the next base keyframe starts a clean reference chain without waiting on
            // decoder creation, and burst skipping (`plan_batch`) sees a decoder. If creation
            // fails, `dec_retry` takes over.
            if direct_src == Some(DirectSrc::Base) {
                sync_canvas(&mut renderer, &mut direct_src, &dec, &sdec);
            }
            rect_q.clear();
            if dec.take().is_some() && cfg.width > 0 {
                dec = new_decoder(&gpu, &cfg, &mut watch);
                dec_retry.record(dec.is_some(), Instant::now());
                desc_dirty = true;
            }
            need_key = true;
        }
        // The frame discarded inside the retry window may have been the only keyframe (a static
        // screen sends nothing after it): retry now and ask for a replacement.
        if dec.is_none() && cfg.width > 0 && lost.is_none() && dec_retry.owed(Instant::now()) {
            dec = new_decoder(&gpu, &cfg, &mut watch);
            dec_retry.record(dec.is_some(), Instant::now());
            if dec.is_some() {
                crate::viewer_log!("base decoder created on retry; requesting a keyframe");
                rect_q.clear();
                feed.decoder_desc.lock().unwrap().clear();
                desc_dirty = true;
                need_key = true;
                rx.request_keyframe();
            }
        }
        // A discarded sharp IDR may have been the host's last one for a settled screen: retry
        // now and ask for a keyframe, which makes the host re-send the sharp layer.
        if sdec.is_none() && lost.is_none() && sdec_retry.owed(Instant::now()) {
            let c = *sharp_cfg.get_or_insert(VideoConfig { codec: protocol::Codec::Hevc, chroma: 1, ..cfg });
            sdec = new_sharp_decoder(&gpu, &c, &mut sdec_retry);
            if sdec.is_some() {
                crate::viewer_log!("sharp decoder created on retry");
                desc_dirty = true;
            }
        }
        // Burst frame skipping (several frames drained in one batch): frames a later full frame
        // in the same batch repaints entirely skip the canvas work; see `plan_batch`.
        frame_plan.clear();
        if cmds.len() > 1 {
            batch_items.clear();
            batch_items.extend(cmds.iter().map(|c| match c {
                RenderCmd::Config { .. } => BatchItem::Config,
                RenderCmd::Frame { sharp: true, .. } => BatchItem::Sharp,
                RenderCmd::Frame { keyframe, rects, .. } => BatchItem::Base { keyframe: *keyframe, full: *keyframe || rects.is_none() },
                _ => BatchItem::Other,
            }));
            let sdec_waiting = sdec.is_none() && !sdec_retry.due(Instant::now());
            let can_sharp = !sdec_waiting && (sdec.is_some() || sharp_cfg.is_some() || found().sharp());
            plan_batch(&batch_items, need_key, dec.is_some(), can_sharp, &mut frame_plan);
        }
        let mut redraw = std::mem::take(&mut recovered);
        let mut new_frame = false;
        let mut resize = None;
        // Frames whose canvas/screen updates the next present shows (latency tracking).
        shown.clear();
        decoded.clear();
        let latency_on = source.latency_active();
        for (idx, c) in cmds.drain(..).enumerate() {
            let plan = frame_plan.get(idx).copied().unwrap_or(FramePlan::Normal);
            match c {
                RenderCmd::Quit => return finish(&renderer),
                RenderCmd::Config { cfg: c, restart } => {
                    // New base configuration: reset the base decoder and canvas, and the sharp
                    // layer with them (the host sends a SharpLayerConfig again, §3.1). On a
                    // restart the canvas keeps the last picture until the first new frame
                    // (`start_picture`); it may still be in a decoder dropped below.
                    if restart && lost.is_none() {
                        sync_canvas(&mut renderer, &mut direct_src, &dec, &sdec);
                    }
                    let keep = held.begin(restart, renderer.has_canvas(), Instant::now());
                    if (c.width, c.height) != (cfg.width, cfg.height) {
                        post(hwnd_raw, WM_APP_CURSOR);
                    }
                    cfg = c;
                    direct_src = None;
                    drop(dec.take()); // release the old MFT before creating a new one
                    rect_q.clear();
                    drop(sdec.take());
                    sdec_retry = SharpRetry::default();
                    sharp_cfg = None;
                    feed.stats.showing_sharp.store(0, Ordering::Relaxed);
                    if lost.is_none() {
                        // A new configuration gets a fresh HUD decoder line: an earlier
                        // "decoder error" (another codec, size or session) no longer applies.
                        // `new_decoder` sets it again if this one fails too.
                        feed.decoder_desc.lock().unwrap().clear();
                        dec = new_decoder(&gpu, &cfg, &mut watch);
                        dec_retry.record(dec.is_some(), Instant::now());
                    }
                    desc_dirty = true;
                    need_key = true;
                    if !keep {
                        reset_canvas(&mut renderer, &cfg);
                        redraw = true;
                    }
                }
                RenderCmd::DropHeldPicture => {
                    if held.end(Instant::now()).is_some() {
                        reset_canvas(&mut renderer, &cfg);
                        redraw = true;
                    }
                }
                RenderCmd::Status(text) => {
                    if let Err(e) = renderer.set_overlay(text.as_deref(), scale()) {
                        crate::viewer_log!("overlay failed: {e}");
                    }
                    dim = if text.is_some() { NOT_LIVE } else { 1.0 };
                    (status_text, said_no_room) = (text, false);
                    redraw = true;
                }
                RenderCmd::Hud(lines) => {
                    // Re-rasterize only when the text changed (≤ 2x/s).
                    if lines != hud_lines {
                        if let Err(e) = renderer.set_hud(lines.as_deref(), scale()) {
                            crate::viewer_log!("hud failed: {e}");
                        }
                        hud_lines = lines;
                        redraw = true;
                    }
                }
                RenderCmd::Bar(text) => {
                    match renderer.set_bar(text.as_ref(), scale()) {
                        Ok(Some((w, h))) => cbar::set_size(hwnd, w, h),
                        Ok(None) => {}
                        Err(e) => crate::viewer_log!("connection bar failed: {e}"),
                    }
                    bar_shown = text;
                    redraw = true;
                }
                RenderCmd::Toast(text) => {
                    if let Err(e) = renderer.set_toast(Some(&text), scale()) {
                        crate::viewer_log!("toast failed: {e}");
                    }
                    toast_since = Some(Instant::now());
                    toast_text = Some(text);
                    redraw = true;
                }
                RenderCmd::SharpConfig(c) => {
                    if direct_src == Some(DirectSrc::Sharp) {
                        sync_canvas(&mut renderer, &mut direct_src, &dec, &sdec);
                    }
                    sharp_cfg = Some(c);
                    drop(sdec.take());
                    sdec_retry = SharpRetry::default();
                    if lost.is_none() {
                        sdec = new_sharp_decoder(&gpu, &c, &mut sdec_retry);
                    }
                    desc_dirty = true;
                }
                RenderCmd::Resize(w, h) => resize = Some((w, h)),
                RenderCmd::Redraw => redraw = true,
                RenderCmd::Frame { frame_id, data, sharp: true, .. } => {
                    if plan == FramePlan::SkipDecode || lost.is_some() {
                        continue;
                    }
                    // Sharp layer: standalone IDR → whole frame. Independent of the base decoder's
                    // reference chain.
                    if sdec.is_none() && sdec_retry.due(Instant::now()) {
                        let c = *sharp_cfg.get_or_insert(VideoConfig { codec: protocol::Codec::Hevc, chroma: 1, ..cfg });
                        sdec = new_sharp_decoder(&gpu, &c, &mut sdec_retry);
                        desc_dirty = true;
                    }
                    let Some(d) = sdec.as_mut() else {
                        // Discarded for lack of a decoder (cooling down or creation failed): owed
                        // a retry plus a keyframe request once the backoff ends.
                        sdec_retry.dropped_frame();
                        continue;
                    };
                    let prev_sc = d.stream_changes;
                    let t0 = now_us();
                    watch.feeds(d.codec, d.d3d, Instant::now());
                    let res = d.decode(&data, true);
                    let sc_changed = d.stream_changes != prev_sc;
                    match res {
                        Ok(n) => {
                            let t1 = now_us();
                            // Resets the backoff only if the decoder produced a frame.
                            sdec_retry.decode_ok(n);
                            desc_dirty |= sc_changed;
                            feed.stats.decode_us_total.fetch_add(t1 - t0, Ordering::Relaxed);
                            if n > 0 {
                                start_picture(&mut renderer, &mut held, &cfg);
                                direct_src = Some(DirectSrc::Sharp);
                                if latency_on {
                                    let mut l = shared.latency.lock().unwrap();
                                    l.on_decode(frame_id, t0, t1);
                                    l.on_canvas(frame_id, now_us());
                                    drop(l);
                                    shown.push(frame_id);
                                }
                                feed.stats.decoded.fetch_add(n as u64, Ordering::Relaxed);
                                feed.stats.sharp.fetch_add(1, Ordering::Relaxed);
                                feed.stats.showing_sharp.store(1, Ordering::Relaxed);
                                new_frame = true;
                            }
                        }
                        Err(e) => {
                            feed.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                            if let Some(why) = device_lost(&gpu) {
                                crate::viewer_log!("sharp-layer decode error: {e}");
                                lost = Some(why);
                                continue;
                            }
                            if direct_src == Some(DirectSrc::Sharp) {
                                sync_canvas(&mut renderer, &mut direct_src, &dec, &sdec);
                            }
                            // Drop the decoder; the failed IDR is owed a retry and a keyframe
                            // request. The first failure in a row retries at once (the owed
                            // retry at the top of the loop, or the next sharp frame); further
                            // ones back off so a decoder that can't decode isn't rebuilt on
                            // every sharp frame. The base layer keeps playing meanwhile.
                            sdec = None;
                            desc_dirty = true;
                            match sdec_retry.decode_failed(Instant::now()) {
                                None => crate::viewer_log!("sharp-layer decode error: {e}; recreating sharp decoder"),
                                Some(wait) => crate::viewer_log!(
                                    "sharp-layer decode error: {e}; {} in a row, retrying in {}s",
                                    sdec_retry.decode_failures(),
                                    wait.as_secs()
                                ),
                            }
                        }
                    }
                }
                RenderCmd::Frame { frame_id, arrival, data, keyframe, sharp: false, rects } => {
                    if plan == FramePlan::SkipDecode || lost.is_some() {
                        continue;
                    }
                    // No base decoder (creation failed): try again about once a second, else
                    // video stays frozen until the next VideoConfig.
                    if dec.is_none() && cfg.width > 0 && dec_retry.due(Instant::now()) {
                        dec = new_decoder(&gpu, &cfg, &mut watch);
                        dec_retry.record(dec.is_some(), Instant::now());
                        rect_q.clear();
                        if dec.is_some() {
                            crate::viewer_log!("base decoder created on retry");
                            feed.decoder_desc.lock().unwrap().clear();
                            desc_dirty = true;
                            need_key = true;
                            if !keyframe {
                                rx.request_keyframe();
                            }
                        }
                    }
                    if need_key && !keyframe {
                        continue;
                    }
                    let copy_output = plan != FramePlan::SkipCopy;
                    let is_rect_update = copy_output && rects.is_some() && !keyframe;
                    if is_rect_update {
                        // Materialize any pending direct full frame into the canvas before
                        // `d.decode_opt()` overwrites `dec.frame`.
                        sync_canvas(&mut renderer, &mut direct_src, &dec, &sdec);
                    }
                    let Some(d) = dec.as_mut() else {
                        if cfg.width > 0 {
                            dec_retry.dropped_frame();
                        }
                        continue;
                    };
                    need_key = false;
                    let prev_sc = d.stream_changes;
                    let t0 = now_us();
                    watch.feeds(d.codec, d.d3d, Instant::now());
                    let res = d.decode_opt(&data, keyframe, copy_output).and_then(|n| {
                        if watch.took(n > 0, Instant::now()) {
                            return Err(windows::core::Error::new(E_FAIL, "it takes the video but shows nothing"));
                        }
                        Ok(n)
                    });
                    if watch.proven() {
                        match (d.codec, cfg.chroma == 1) {
                            (protocol::Codec::H264, _) if d.d3d => super::decoders::went(vec![VideoPart::H264Card], 0),
                            (protocol::Codec::H264, _) => {}
                            (_, true) => super::decoders::went(vec![VideoPart::Hevc, VideoPart::Hevc444], 0),
                            (_, false) => super::decoders::went(vec![VideoPart::Hevc], 0),
                        }
                    }
                    let sc_changed = d.stream_changes != prev_sc;
                    // What this access unit changes, for whichever output shows it. A superseded
                    // burst frame's output is never copied: count it as a full change.
                    let changed = if keyframe || !copy_output { None } else { rects.clone() };
                    rect_q.push(d.last_input_time, changed);
                    match res {
                        Ok(n) => {
                            let t1 = now_us();
                            if lose > 0 && n > 0 {
                                seen += 1;
                                if seen.is_multiple_of(60) {
                                    lose -= 1;
                                    lost = Some("test hook".into());
                                }
                            }
                            desc_dirty |= sc_changed;
                            feed.stats.decode_us_total.fetch_add(t1 - t0, Ordering::Relaxed);
                            if n > 0 {
                                if cfg.codec != protocol::Codec::H264 || d.d3d {
                                    showing.set(Some((cfg.codec, cfg.chroma == 1)));
                                }
                                no_room.set(false);
                                feed.stats.decoded.fetch_add(n as u64, Ordering::Relaxed);
                                decoded.push(Decoded { arrival, start: t0, done: t1 });
                                if !copy_output {
                                    // Superseded burst frame: decoded for the reference chain
                                    // only. For latency it counts as shown by this present (as
                                    // when it was drawn and then overdrawn in the canvas).
                                    if latency_on {
                                        let mut l = shared.latency.lock().unwrap();
                                        l.on_decode(frame_id, t0, t1);
                                        l.on_canvas(frame_id, t1);
                                        drop(l);
                                        shown.push(frame_id);
                                    }
                                    continue;
                                }
                                // The frame copied out may not be this access unit's (delayed
                                // output, two outputs after NOTACCEPTING): repaint the union of the
                                // rects of every access unit up to the one it shows, or all of it.
                                let (repaint, unmatched) = rect_q.take(d.last_output_time);
                                if unmatched && !std::mem::replace(&mut rect_q.warned, true) {
                                    crate::viewer_log!("decoder output times don't match the input: dirty rects become full repaints");
                                }
                                // (Rects only onto a canvas brought up to date before the decode,
                                // never onto the last stream's held picture.)
                                let rect_union = match repaint {
                                    Repaint::Rects(rs) if is_rect_update && !held.holding() => Some(rs),
                                    _ => None,
                                };
                                if let Some(rs) = rect_union {
                                    if let Some(f) = d.frame.as_ref() {
                                        let clamped: Vec<(u32, u32, u32, u32)> =
                                            rs.iter().filter_map(|r| r.clamped(f.w, f.h)).collect();
                                        renderer.apply(f, Some(&clamped));
                                        feed.stats.rect_frames.fetch_add(1, Ordering::Relaxed);
                                    }
                                } else {
                                    // Full base update replaces any sharp pixels; defer canvas
                                    // write so un-dimmed presents can render YUV directly.
                                    start_picture(&mut renderer, &mut held, &cfg);
                                    direct_src = Some(DirectSrc::Base);
                                    feed.stats.showing_sharp.store(0, Ordering::Relaxed);
                                }
                                new_frame = true;
                                if latency_on {
                                    let mut l = shared.latency.lock().unwrap();
                                    l.on_decode(frame_id, t0, t1);
                                    l.on_canvas(frame_id, now_us());
                                    drop(l);
                                    shown.push(frame_id);
                                }
                            }
                        }
                        Err(e) => {
                            feed.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                            if let Some(why) = device_lost(&gpu) {
                                // Not the stream's fault: rebuild (and request one keyframe) then.
                                crate::viewer_log!("decode error: {e}");
                                lost = Some(why);
                                continue;
                            }
                            crate::viewer_log!("decode error: {e}; requesting keyframe");
                            if let Some(t) = *WOKE.lock().unwrap() {
                                watch.woke(t);
                            }
                            use_less(shared, failed(&mut watch, &cfg, found().h264_card, Fault::Decoding), 1);
                            if direct_src == Some(DirectSrc::Base) {
                                sync_canvas(&mut renderer, &mut direct_src, &dec, &sdec);
                            }
                            drop(dec.take());
                            rect_q.clear();
                            if no_room.get() {
                                // Again in a second, not at once and all the time.
                                showing.set(None);
                                dec_retry.record(false, Instant::now());
                                dec_retry.dropped_frame();
                            } else {
                                request_keyframe();
                                dec = new_decoder(&gpu, &cfg, &mut watch);
                                dec_retry.record(dec.is_some(), Instant::now());
                            }
                            desc_dirty = true;
                            need_key = true;
                        }
                    }
                }
            }
        }
        // A retry replaced the sharp decoder for a discarded IDR and no sharp frame has shown
        // since: ask for a keyframe, which makes the host re-send the sharp layer.
        if sdec_retry.take_keyframe_request() {
            crate::viewer_log!("sharp layer owed a frame; requesting a keyframe");
            rx.request_keyframe();
        }
        if desc_dirty {
            update_decoder_desc(&dec, &sdec);
        }
        // What the session has to say comes first.
        if status_text.is_none() && said_no_room != no_room.get() {
            said_no_room = no_room.get();
            if let Err(e) = renderer.set_overlay(said_no_room.then_some(NO_ROOM), scale()) {
                crate::viewer_log!("overlay failed: {e}");
            }
            dim = if said_no_room { NOT_LIVE } else { 1.0 };
            redraw = true;
        }
        if let Some(t0) = toast_since {
            let age = t0.elapsed();
            if age >= TOAST_HOLD + TOAST_FADE {
                let _ = renderer.set_toast(None, 1.0);
                (toast_since, toast_text) = (None, None);
                redraw = true;
            } else if age > TOAST_HOLD {
                renderer.set_toast_opacity(1.0 - (age - TOAST_HOLD).as_secs_f32() / TOAST_FADE.as_secs_f32());
                redraw = true;
            }
        }
        if let Some((w, h)) = resize.filter(|_| lost.is_none()) {
            let before = renderer.size.0;
            if let Err(e) = renderer.resize(w, h) {
                crate::viewer_log!("resize failed: {e}");
                lost = device_lost(&gpu);
            } else if renderer.size.0 != before {
                match renderer.fit_width(status_text.as_deref().or(said_no_room.then_some(NO_ROOM)), hud_lines.as_deref(), toast_text.as_deref(), bar_shown.as_ref(), scale()) {
                    Ok(Some((w, h))) => cbar::set_size(hwnd, w, h),
                    Ok(None) => {}
                    Err(e) => crate::viewer_log!("text over the picture failed: {e}"),
                }
            }
            redraw = true;
        }
        if lost.is_some() {
            continue; // rebuilt at the top of the loop
        }
        redraw |= held.expire(Instant::now());
        redraw |= renderer.animate();
        // Present the picture (also on resize/expose, without needing a new frame).
        let latency_test_on = is_main && shared.latency_test.load(Ordering::Relaxed);
        if (new_frame || redraw) && !unsafe { IsIconic(hwnd) }.as_bool() {
            renderer.wait_ready(100);
            let (bw, bh) = renderer.size;
            let (vw, vh) = renderer.canvas_size().unwrap_or((cfg.width as u32, cfg.height as u32));
            // Match input mapping, including any border around a whole-pixel enlargement.
            let rect = present_rect(bw, bh, vw, vh);
            let direct_frame = if dim == 1.0 && !latency_test_on {
                match direct_src {
                    Some(DirectSrc::Base) => dec.as_ref().and_then(|d| d.frame.as_ref()),
                    Some(DirectSrc::Sharp) => sdec.as_ref().and_then(|d| d.frame.as_ref()),
                    None => None,
                }
            } else {
                None
            };
            let present_res = if let Some(f) = direct_frame {
                renderer.present_frame(f, rect)
            } else {
                sync_canvas(&mut renderer, &mut direct_src, &dec, &sdec);
                renderer.present(rect, dim.min(held.brightness()))
            };
            match present_res {
                Err(e) => {
                    crate::viewer_log!("present failed: {e}");
                    if let Some(why) = device_lost(&gpu) {
                        lost = Some(why);
                        continue;
                    }
                }
                Ok(t_call) => {
                    if new_frame {
                        feed.stats.presented.fetch_add(1, Ordering::Relaxed);
                        feed.stats.session.presented(&decoded, t_call);
                    }
                    if !shown.is_empty() {
                        let present_id = renderer.last_present_count().map(|c| c as u64);
                        shared.latency.lock().unwrap().on_present(&shown, t_call, present_id);
                        if latency_test_on {
                            lt.after_present(&renderer, t_call, present_id, shown.last().copied());
                        }
                    }
                }
            }
        }
        // Scan-out times of earlier presents (only while HUD or latency test is active).
        if source.latency_active() && !renderer.is_offscreen() {
            match renderer.frame_stats() {
                Some(FrameStatsEvent::Stats(st)) => {
                    let hz = feed.view.lock().unwrap().2.max(1) as f64;
                    if let Some((pc, t)) = scan.poll(st, hz) {
                        shared.latency.lock().unwrap().on_scanout(pc, t);
                    }
                }
                Some(FrameStatsEvent::Disjoint) => scan.on_disjoint(),
                None => {}
            }
        }
        if !lt.pending.is_empty() {
            lt.poll(&renderer, shared);
        }
        if latency_test_on && last_info.elapsed() > Duration::from_secs(2) {
            last_info = Instant::now();
            *shared.present_info.lock().unwrap() = format!(
                "{{\"offscreen\":{},\"tearing\":{},\"refresh_hz_measured\":{},\"monitor_hz\":{}}}",
                renderer.is_offscreen(),
                renderer.tearing(),
                crate::util::json_opt(scan.refresh_hz()),
                feed.view.lock().unwrap().2
            );
        }
    }
}

/// Latency test mode (render thread): copies the block-code region of the canvas after each
/// present that showed new frames, maps it a few ms later without stalling, decodes the host
/// clock in it and records the first present that showed each value (docs/LATENCY.md).
#[derive(Default)]
struct LatencyTest {
    loc: Option<blockcode::Loc>,
    misses: u32,
    last_locate: Option<Instant>,
    pending: std::collections::VecDeque<(Readback, RbMeta)>,
    spare: Option<Readback>,
    last_value: Option<u32>,
}

struct RbMeta {
    full: bool,
    present_t: u64,
    present_id: Option<u64>,
    last_frame: Option<u32>,
}

impl LatencyTest {
    fn after_present(&mut self, r: &Renderer, present_t: u64, present_id: Option<u64>, last_frame: Option<u32>) {
        if self.pending.len() >= 8 {
            return;
        }
        let meta = |full| RbMeta { full, present_t, present_id, last_frame };
        if let Some(loc) = self.loc {
            let cell = loc.cell.max(1.0);
            let x = (loc.x0 - 2.0 * cell).max(0.0) as u32;
            let w = (60.0 * cell) as u32;
            let y = loc.y.saturating_sub(1) as u32;
            if let Some(rb) = r.read_canvas(x, y, w, 3, self.spare.take()) {
                self.pending.push_back((rb, meta(false)));
            }
        } else if self.last_locate.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) && !self.pending.iter().any(|p| p.1.full) {
            // Full-canvas search (≤ 2x/s until found).
            self.last_locate = Some(Instant::now());
            if let Some((cw, ch)) = r.canvas_size() {
                if let Some(rb) = r.read_canvas(0, 0, cw, ch, None) {
                    self.pending.push_back((rb, meta(true)));
                }
            }
        }
    }

    fn poll(&mut self, r: &Renderer, shared: &Shared) {
        while let Some((rb, _)) = self.pending.front() {
            let Some(luma) = r.try_read_luma(rb) else { return }; // GPU not done: keep order
            let (rb, m) = self.pending.pop_front().unwrap();
            let (w, h) = (rb.w as usize, rb.h as usize);
            let code = if m.full {
                let found = blockcode::locate(&luma, w, h, w);
                if let Some((loc, _)) = found {
                    crate::viewer_log!("latency test: pattern found at x={:.0} y={} cell {:.1}px", loc.x0, loc.y, loc.cell);
                    self.loc = Some(loc);
                    self.misses = 0;
                }
                found.map(|f| f.1)
            } else {
                let loc = self.loc;
                let c = loc.and_then(|loc| [1usize, 0, 2].iter().filter(|&&y| y < h).find_map(|&y| blockcode::read_at(&luma[y * w..(y + 1) * w], &loc, rb.x as usize)));
                self.spare = Some(rb);
                c
            };
            match code {
                Some(c) => {
                    self.misses = 0;
                    if self.last_value != Some(c.value) {
                        self.last_value = Some(c.value);
                        let clock = shared.clock.lock().unwrap().clone();
                        let host_now = clock.and_then(|c| c.lock().unwrap().client_to_host_us(m.present_t));
                        if let Some(hn) = host_now {
                            let host_us = blockcode::unwrap32(c.value, hn.max(0) as u64);
                            shared.latency.lock().unwrap().on_ground_truth(host_us, c.kind, m.present_t, m.present_id, m.last_frame);
                        }
                    }
                }
                None if !m.full => {
                    self.misses += 1;
                    if self.misses > 30 {
                        crate::viewer_log!("latency test: pattern lost; searching again");
                        self.loc = None;
                        self.misses = 0;
                    }
                }
                None => {}
            }
        }
    }
}

// ------------------------------------------------------------------ input

pub(super) fn release_all() {
    views::all().into_iter().for_each(let_go);
    views::each(|v| v.last_move = None); // the pointer can move elsewhere while focus is away
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.keys.reset();
        s.buttons_down = 0;
    });
    unsafe {
        let _ = ReleaseCapture();
    }
    send(ClientMsg::ReleaseAll);
}

// ------------------------------------------------------------------ controllers, touch, pen (§11, §3.10)

/// Controllers play on the other computer while one of the windows has the keyboard. Their thread wants to hear
/// again and again that the windows are alive, too.
fn look_at_pads() {
    if let Some(p) = &ui().pads {
        p.host_type(host_type());
        // A lock screen can take the keyboard without a word to the window; see also `Source::ours`.
        // SAFETY: no arguments.
        let in_front = views::is_one(unsafe { GetForegroundWindow() });
        p.focus(in_front && STATE.with(|s| s.borrow().focused.is_some() && !s.borrow().kb_released) && !MENU_OPEN.load(Ordering::Relaxed));
    }
}

/// `WM_POINTER…`. False: Windows makes mouse messages of it.
fn on_pointer(hwnd: HWND, msg: u32, wparam: WPARAM) -> bool {
    let Some(input) = touch::read(hwnd, msg, wparam) else { return false };
    let scale = touch::scale(hwnd);
    let touches = match &input {
        touch::Input::Fingers(f) => f.iter().any(|f| f.phase == Phase::Down),
        touch::Input::Pen(p) => p.iter().any(|(p, _)| p.touches()),
    };
    if touches && STATE.with(|s| s.borrow_mut().typing.stop()) {
        typing_stopped();
    }
    let first = match &input {
        touch::Input::Fingers(f) => f.iter().find(|f| f.phase == Phase::Down).map(|f| f.at),
        touch::Input::Pen(p) => p.last().filter(|(p, _)| p.in_range()).map(|(_, at)| *at),
    };
    // Something of Glide's own is there; the bar comes when its place is touched.
    let here = first.is_some_and(|(x, y)| {
        let held = STATE.with(|s| s.borrow().buttons_down != 0);
        !connected() || MENU_OPEN.load(Ordering::Relaxed) || cbar::on_mouse_move(hwnd, (x * scale) as i32, (y * scale) as i32, held)
    });
    let (vx, vy, vw, vh) = video_rect(hwnd);
    let place = |(x, y): (f64, f64)| {
        let part = |v: f64, from: i32, len: i32| if len > 0 { ((v * scale - f64::from(from)) / f64::from(len)).clamp(0.0, 1.0) as f32 } else { 0.5 };
        (part(x, vx, vw), part(y, vy, vh))
    };
    let (now, caps, mut todo) = (Instant::now(), ui().shared.input_caps.load(Ordering::Relaxed), vec![]);
    views::with(hwnd, |v| {
        let t = &mut v.touch;
        t.set_host(caps);
        match input {
            touch::Input::Fingers(f) => t.touch(&f, here, place, now, &mut todo),
            touch::Input::Pen(p) => p.into_iter().for_each(|(p, at)| t.pen(p, at, here, place, now, &mut todo)),
        }
    });
    act_touched(hwnd, todo);
    set_touch_timer(hwnd);
    true
}

fn set_touch_timer(hwnd: HWND) {
    if let Some(d) = views::with(hwnd, |v| v.touch.due_in(Instant::now())).flatten() {
        unsafe {
            SetTimer(Some(hwnd), TOUCH_TIMER, d.as_millis().clamp(10, 1000) as u32, None);
        }
    }
}

/// What touches the window means nothing until it was lifted.
pub(super) fn let_go(hwnd: HWND) {
    let mut todo = vec![];
    views::with(hwnd, |v| v.touch.release(&mut todo));
    act_touched(hwnd, todo);
}

fn act_touched(hwnd: HWND, todo: Vec<Do>) {
    let scale = touch::scale(hwnd);
    for d in todo {
        // Nowhere: a button of the bar that was let go of isn't clicked.
        let (x, y) = views::with(hwnd, |v| v.touched).flatten().unwrap_or((-1, -1));
        let at = |x: i32, y: i32| LPARAM(((x as u16 as u32) | (y as u16 as u32) << 16) as isize);
        match d {
            Do::Send(m) => drop(send_about(hwnd, m)),
            Do::Point(p) => {
                let p = p.map(|(x, y)| ((x * scale) as i32, (y * scale) as i32));
                views::with(hwnd, |v| v.touched = p);
                if let Some((x, y)) = p {
                    mouse_move(hwnd, at(x, y));
                }
            }
            Do::Button(b, down) => button(hwnd, at(x, y), b, down),
            // The page goes with the fingers, whatever the setting for wheels says.
            Do::Drag(x, y) => {
                let (dx, dy) = ((-x / TOUCH_NOTCH) as f32, (y / TOUCH_NOTCH) as f32);
                send(if host_has(protocol::INPUT_CAPS_SCROLL) { ClientMsg::Scroll { flags: protocol::SCROLL_PRECISE, dx, dy } } else { ClientMsg::MouseWheel { dx, dy } });
            }
        }
    }
}

/// Translate one key event (from the LL hook or WM_KEY*). Returns true if consumed.
fn handle_key(hwnd: HWND, vk: u32, scan: u32, extended: bool, down: bool) -> bool {
    // The same number for the hook and for the window's messages, which name some keys differently.
    if stops_typing(if scan & 0xFF != 0 { (scan & 0xFF) | u32::from(extended) << 8 } else { vk << 16 }, down) {
        return true;
    }
    // AltGr produces a fake LCtrl with scancode 0x21D: drop it (RAlt is sent on its own). The
    // fallback path (WM_KEYDOWN) can't see that bit and sends the fake down as a real LCtrl; if
    // the up then arrives through the hook, release that LCtrl instead of leaving it stuck.
    if scan & 0x200 != 0 {
        if STATE.with(|s| s.borrow_mut().keys.on_altgr_ctrl(down)) {
            return handle_key(hwnd, VK_LCONTROL.0 as u32, 0x1D, false, false);
        }
        return true;
    }
    // Paused (Disconnected, e.g. started at sign-in): a plain Enter connects. Nothing is forwarded
    // while paused, so this never takes a key from the Mac.
    if vk == VK_RETURN.0 as u32 {
        if down && paused_idle() && !modifier_held() {
            STATE.with(|s| s.borrow_mut().enter_connects = true);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_CONNECT, WPARAM(0), LPARAM(0));
            }
            return true;
        }
        if STATE.with(|s| s.borrow().enter_connects) {
            if !down {
                STATE.with(|s| s.borrow_mut().enter_connects = false);
            }
            return true; // its repeats and release
        }
    }
    // Media keys (reported by virtual key): volume stays on this PC, where the Mac's audio plays;
    // play/pause/next/previous/stop go to the Mac when the host takes them (§3.6 ConsumerKey).
    if let Some(m) = input::media_key(vk) {
        return match m {
            MediaKey::Transport(usage) if forwarding() && host_has(protocol::INPUT_CAPS_CONSUMER) => {
                send(ClientMsg::ConsumerKey { usage, down });
                true
            }
            _ => false,
        };
    }
    let sc = (scan & 0xFF) as u16 | if extended { hid::EXT } else { 0 };
    let usage = match (input::keypad_nav(sc, vk), VIRTUAL_KEY(vk as u16)) {
        // Num Lock off: keypad keys are navigation keys (keypad 5 does nothing: usage 0).
        (Some(u), _) => Some(u),
        (None, VK_PAUSE) => Some(hid::HID_PAUSE),
        (None, VK_NUMLOCK) => Some(hid::HID_NUMLOCK),
        (None, VK_SNAPSHOT) => Some(hid::HID_PRINTSCREEN),
        (None, VK_RSHIFT) => Some(hid::HID_RSHIFT),
        (None, VK_LSHIFT) => Some(hid::HID_LSHIFT),
        _ => hid::scancode_to_hid(sc).or_else(|| match vk {
            0x41..=0x5A => Some(0x04 + (vk - 0x41) as u16), // A-Z without a scancode
            0x31..=0x39 => Some(0x1E + (vk - 0x31) as u16),
            0x30 => Some(0x27),
            _ => None,
        }),
    };
    // A key the Mac has no use for: swallow it while forwarding (no local launcher keys firing).
    let Some(usage) = usage else { return forwarding() };

    let ctx = KeyCtx {
        forwarding: forwarding(),
        // Only a Mac has Command. A PC would take Ctrl+C for Win+C.
        ctrl_as_cmd: ui().ctrl_as_cmd.load(Ordering::Relaxed) && HostType::is_mac(host_type()),
        locks_local: host_has(protocol::INPUT_CAPS_LOCKS),
    };
    // Matched on physical keys; a hotkey's action runs later on the UI thread (we may be in the LL hook).
    let key = input::physical_key(scan, extended, vk);
    match STATE.with(|s| s.borrow_mut().keys.on_key(key, usage, down, ctx)) {
        KeyOutcome::Hotkey(a) => {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_HOTKEY, WPARAM(a as usize), LPARAM(0));
            }
            true
        }
        KeyOutcome::Swallow => true,
        // Typematic repeats are forwarded as additional down events (the Mac doesn't repeat injected keys).
        KeyOutcome::Send(out) => {
            send(ClientMsg::Key { hid_usage: out, down });
            true
        }
        KeyOutcome::Local => {
            if ctx.forwarding && ctx.locks_local && (usage == input::HID_CAPSLOCK || usage == hid::HID_NUMLOCK) {
                // Windows toggles the lock after the hook returns: read it a moment later.
                unsafe {
                    SetTimer(Some(hwnd), LOCK_TIMER, 30, None);
                }
            }
            false
        }
    }
}

/// Send the lock-key state if the host takes it and it changed (`force`: send anyway).
fn sync_locks(force: bool) {
    if !forwarding() || !host_has(protocol::INPUT_CAPS_LOCKS) {
        return;
    }
    let on = |vk: VIRTUAL_KEY| unsafe { GetKeyState(vk.0 as i32) } & 1 != 0;
    let locks = input::lock_bits(on(VK_CAPITAL), on(VK_NUMLOCK), on(VK_SCROLL));
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let c = force || s.sent_locks != Some(locks);
        s.sent_locks = Some(locks);
        c
    });
    if changed {
        send(ClientMsg::LockState { locks });
    }
}

/// The keyboard was taken mid-chord by the secure desktop (Ctrl+Alt+Del, UAC): its key-ups never
/// reach us, so release everything instead of leaving Command/Option held on the Mac.
fn check_input_desktop() {
    let held = STATE.with(|s| {
        let s = s.borrow();
        !s.keys.down.is_empty() || s.buttons_down != 0
    });
    if !held || !connected() {
        return;
    }
    if !input_desktop_is_ours() {
        crate::viewer_log!("input: secure desktop has the keyboard; releasing held keys");
        release_all();
    }
}

/// Not the lock screen's, not an admin prompt's: those Windows doesn't let us open.
pub(super) fn input_desktop_is_ours() -> bool {
    // SAFETY: opened and closed here.
    unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).map(|d| CloseDesktop(d)).is_ok() }
}

// ------------------------------------------------------------------ relative mouse (§3.6)

fn set_relative(hwnd: HWND, on: bool) {
    if on == relative() {
        return;
    }
    if on {
        let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RAWINPUTDEVICE_FLAGS(0), hwndTarget: hwnd };
        if let Err(e) = unsafe { RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32) } {
            toast(format!("Relative mouse unavailable: {e}"));
            return;
        }
        STATE.with(|s| s.borrow_mut().relative = Some(hwnd));
        lock_pointer(hwnd);
        toast("Relative mouse on (games, 3D) — Ctrl+Alt+Shift+G to exit");
    } else {
        STATE.with(|s| s.borrow_mut().relative = None);
        views::each(|v| v.last_move = None); // raw motion changed the host position
        let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
        unsafe {
            let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
            let _ = ClipCursor(None);
        }
        apply_cursor();
        toast("Relative mouse off");
    }
    update_titles();
}

fn relative() -> bool {
    STATE.with(|s| s.borrow().relative.is_some())
}

/// The relative mouse has the pointer, in this window.
fn pointer_locked_in(hwnd: HWND) -> bool {
    pointer_locked() && STATE.with(|s| s.borrow().relative) == Some(hwnd)
}

/// The relative mouse has the pointer. A host's screen that takes no input (§3.7) gives it back for as
/// long as it lasts.
fn pointer_locked() -> bool {
    relative() && host_takes_input()
}

fn host_takes_input() -> bool {
    ui().shared.host_screen.lock().unwrap().input
}

fn lock_pointer(hwnd: HWND) {
    if pointer_locked_in(hwnd) {
        confine_cursor(hwnd);
        unsafe {
            SetCursor(None);
        }
    }
}

/// The host shows another screen or its desktop again (§3.7). The session shows the card and holds
/// the input back.
fn host_screen_changed() {
    if relative() && !host_takes_input() {
        unsafe {
            let _ = ClipCursor(None);
        }
    } else if let Some(h) = STATE.with(|s| s.borrow().focused).filter(|_| !MENU_OPEN.load(Ordering::Relaxed)) {
        lock_pointer(h);
    }
    if !pointer_locked() {
        apply_cursor();
    }
    views::each(|v| v.last_move = None); // where it has been meanwhile wasn't sent
    let screen = *ui().shared.host_screen.lock().unwrap();
    if let Some(note) = screen.note(host_type(), super::managed::keyboard_control()) {
        toast(note);
    }
}

/// Keep the hidden cursor in a small box at the window center (never on the connection bar or
/// outside the window), while raw input keeps reporting motion.
fn confine_cursor(hwnd: HWND) {
    let (w, h) = client_size(hwnd);
    let mut c = POINT { x: (w / 2) as i32, y: (h / 2) as i32 };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut c);
        let r = RECT { left: c.x - 1, top: c.y - 1, right: c.x + 1, bottom: c.y + 1 };
        let _ = ClipCursor(Some(&r));
    }
}

fn on_raw_input(hwnd: HWND, lparam: LPARAM) {
    if MENU_OPEN.load(Ordering::Relaxed) || !pointer_locked_in(hwnd) || !connected() {
        return;
    }
    let mut ri = RAWINPUT::default();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let n = unsafe {
        GetRawInputData(HRAWINPUT(lparam.0 as *mut _), RID_INPUT, Some(&mut ri as *mut _ as *mut _), &mut size, std::mem::size_of::<RAWINPUTHEADER>() as u32)
    };
    if n == u32::MAX || n == 0 || ri.header.dwType != RIM_TYPEMOUSE.0 {
        return;
    }
    let m = unsafe { ri.data.mouse };
    // Absolute devices (pen tablets, remote sessions) have no counts to forward.
    if m.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 != 0 {
        return;
    }
    for msg in input::delta_chunks(m.lLastX as i64, m.lLastY as i64) {
        send(msg);
    }
}

fn wheel_from_touchpad() -> bool {
    let mut src = INPUT_MESSAGE_SOURCE::default();
    unsafe { GetCurrentInputMessageSource(&mut src) }.is_ok() && src.deviceType.0 & IMDT_TOUCHPAD.0 != 0
}

/// A Glide menu (context or system menu) is open: the LL hook lets keys through to it.
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ll_keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && UI.get().is_some() {
        let fg = GetForegroundWindow();
        // While a Glide menu is open, keys navigate the menu (not the Mac).
        // View-only managed session: keys stay with Windows (hotkeys still reach the window).
        if views::is_one(fg) && !MENU_OPEN.load(Ordering::Relaxed) && super::managed::keyboard_control() {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let msg = wparam.0 as u32;
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let ext = kb.flags.0 & LLKHF_EXTENDED.0 != 0;
            if handle_key(fg, kb.vkCode, kb.scanCode, ext, down) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// The keyboard came to one of Glide's windows, or left it.
fn set_focus_state(hwnd: HWND, active: bool) {
    let before = STATE.with(|s| s.borrow().focused);
    if active == (before == Some(hwnd)) {
        return;
    }
    STATE.with(|s| s.borrow_mut().focused = active.then_some(hwnd));
    if active {
        if let Some(tx) = views::queue(hwnd) {
            *ui().front_tx.lock().unwrap() = tx;
        }
        if let Some(s) = views::source(hwnd) {
            ui().shared.panes(|p| p.focus(s.pane));
        }
    }
    if let Some(from) = before.filter(|_| active) {
        // Between two windows of the session: what is held stays held, as on one desk.
        unsafe {
            let _ = KillTimer(Some(from), DESKTOP_TIMER);
        }
        set_relative(from, false);
    }
    STATE.with(|s| s.borrow_mut().typing.forget_held());
    look_at_pads();
    files::set_keyboard(active);
    if active {
        if !STATE.with(|s| s.borrow().kb_released) {
            install_hook();
        }
        // Lock keys may have changed while another window had the keyboard.
        sync_locks(true);
        STATE.with(|s| s.borrow_mut().desktop_tick = Some(Instant::now()));
        unsafe {
            SetTimer(Some(hwnd), DESKTOP_TIMER, DESKTOP_TICK_MS, None);
        }
    } else {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.desktop_tick = None;
            s.enter_connects = false; // its key-up goes elsewhere now
        });
        unsafe {
            let _ = KillTimer(Some(hwnd), DESKTOP_TIMER);
        }
        set_relative(hwnd, false);
        remove_hook();
        release_all();
    }
}

/// `hwnd` loses the keyboard to `to`. If that is another window of the session, it says so itself, and
/// nothing is let go of.
fn focus_lost(hwnd: HWND, to: HWND) {
    if to == hwnd || !views::is_one(to) {
        set_focus_state(hwnd, false);
    }
}

fn install_hook() {
    // Installed during a view-only managed session too: `ll_keyboard` lets every key through
    // then, and capture resumes by itself when the session ends.
    if STATE.with(|s| s.borrow().hook.is_some()) {
        return;
    }
    let hook = unsafe {
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard), GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0)), 0).ok()
    };
    STATE.with(|s| s.borrow_mut().hook = hook);
}

fn remove_hook() {
    if let Some(h) = STATE.with(|s| s.borrow_mut().hook.take()) {
        unsafe {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}

/// Install the LL hook again if it is supposed to be installed. Windows silently removes a
/// low-level hook whose thread misses `LowLevelHooksTimeout` (at most 1 s), and there is no API
/// to ask whether it still is installed; `hook` stays `Some`. Unhooking a removed hook just fails,
/// and a needless reinstall is harmless.
fn reinstall_hook(why: &str) {
    if STATE.with(|s| s.borrow().hook.is_none()) {
        return;
    }
    crate::viewer_log!("input: reinstalling the keyboard hook ({why})");
    remove_hook();
    install_hook();
}

/// DESKTOP_TIMER tick (every `DESKTOP_TICK_MS` while focused): a late tick means this thread
/// was blocked long enough for Windows to have removed the keyboard hook.
fn check_ui_stall() {
    let now = Instant::now();
    let gap = STATE.with(|s| s.borrow_mut().desktop_tick.replace(now)).map(|t| now - t);
    if let Some(g) = gap.filter(|g| *g >= UI_STALL) {
        reinstall_hook(&format!("UI thread stalled for {} ms", g.as_millis()));
    }
}

/// Where a point of the window is on its picture: 0..1, or outside that beside it.
fn on_picture(hwnd: HWND, x: i32, y: i32) -> Option<(f64, f64)> {
    let (rx, ry, rw, rh) = video_rect(hwnd);
    let at = |v: i32, start: i32, len: i32| (f64::from(v - start) + 0.5) / f64::from(len);
    (rw > 0 && rh > 0).then(|| (at(x, rx, rw), at(y, ry, rh)))
}

/// The other window of the session under a point of this one, and where it is there.
fn over_another(hwnd: HWND, x: i32, y: i32) -> Option<(HWND, f64, f64)> {
    let mut p = POINT { x, y };
    let other = unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut p);
        WindowFromPoint(p)
    };
    if other == hwnd || !views::is_one(other) {
        return None;
    }
    let _ = unsafe { ScreenToClient(other, &mut p) };
    let (x, y) = on_picture(other, p.x, p.y)?;
    ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((other, x, y))
}

fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// WM_MOUSEMOVE: the connection bar sees it first; over the tab nothing goes to the Mac.
fn mouse_move(hwnd: HWND, lparam: LPARAM) {
    if pointer_locked() {
        return; // motion goes as raw deltas (WM_INPUT)
    }
    if MENU_OPEN.load(Ordering::Relaxed) {
        return; // the pointer is the menu's
    }
    let (x, y) = lparam_xy(lparam);
    let held = STATE.with(|s| s.borrow().buttons_down != 0);
    if !cbar::on_mouse_move(hwnd, x, y, held) {
        send_move(hwnd, x, y, held);
    }
}

/// The pointer is there. A drag may leave the window: it goes on in the one it is over, else on the
/// display that is beside this one on the other computer's desk (`streams::cross`).
fn send_move(hwnd: HWND, x: i32, y: i32, dragging: bool) {
    // Only a drag needs the screen conversion and WindowFromPoint hit test.
    let other = if dragging { over_another(hwnd, x, y) } else { None };
    let (over, x, y) = match other {
        Some(o) => o,
        None => match on_picture(hwnd, x, y) {
            Some((x, y)) if dragging => (hwnd, x, y),
            Some((x, y)) => (hwnd, x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)),
            None => (hwnd, 0.5, 0.5),
        },
    };
    if views::with(over, |v| v.last_move) == Some(Some((x, y))) {
        return;
    }
    // None: there is no picture to point at.
    let Some(m) = views::source(over).and_then(|s| s.pointer(x, y)) else { return };
    // Where it was over any other picture doesn't count any more.
    views::each(|v| v.last_move = v.is(over).then_some((x, y)));
    send(m);
}

/// A button of the connection bar was clicked.
fn bar_button(hwnd: HWND, part: Option<Part>) {
    match part {
        Some(Part::Minimize) => unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        },
        Some(Part::Fullscreen) => do_action(hwnd, Action::ToggleFullscreen),
        Some(Part::Close) => post(hwnd.0 as isize, WM_CLOSE),
        Some(Part::Menu) | None => {}
    }
}

fn button(hwnd: HWND, lparam: LPARAM, b: u8, down: bool) {
    if stops_typing(u32::MAX - u32::from(b), down) {
        // Its release belongs to it, wherever it happens.
        unsafe {
            if down {
                SetCapture(hwnd);
            } else if STATE.with(|s| s.borrow().buttons_down == 0) {
                let _ = ReleaseCapture();
            }
        }
        return;
    }
    // Connection bar: a press on the tab is ours (left opens the menu); so is its release.
    let (x, y) = lparam_xy(lparam);
    let nothing_held = STATE.with(|s| s.borrow().buttons_down == 0);
    let rel = pointer_locked();
    if down {
        // A press of a button whose swallowed release never arrived (released outside the
        // window without capture): forget it, so this press's release isn't swallowed instead.
        STATE.with(|s| s.borrow_mut().bar_buttons &= !(1 << b));
    }
    if down && MENU_OPEN.load(Ordering::Relaxed) {
        // Beside the open menu: it only closes the menu, as with any other.
        STATE.with(|s| s.borrow_mut().bar_buttons |= 1 << b);
        return;
    }
    if down && nothing_held && !rel && cbar::hit(hwnd, x, y) {
        STATE.with(|s| s.borrow_mut().bar_buttons |= 1 << b);
        if b == protocol::MOUSE_LEFT && cbar::press(hwnd, x) == Part::Menu {
            open_menu(hwnd, menu::Anchor::Below(cbar::menu_anchor(hwnd)));
        }
        return;
    }
    if !down && STATE.with(|s| {
        let mut s = s.borrow_mut();
        let local = s.bar_buttons & (1 << b) != 0;
        s.bar_buttons &= !(1 << b);
        local
    }) {
        if b == protocol::MOUSE_LEFT {
            bar_button(hwnd, cbar::lift(hwnd, x, y));
        }
        if STATE.with(|s| s.borrow().buttons_down == 0) {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        return;
    }
    // Paused: a left click in the window connects, except the click that activated the window
    // (someone just bringing it to the front). Its release is eaten like a bar click's.
    if down && b == protocol::MOUSE_LEFT && nothing_held && !rel {
        let activating = STATE.with(|s| std::mem::take(&mut s.borrow_mut().activation_click));
        if paused_idle() {
            if !activating {
                STATE.with(|s| s.borrow_mut().bar_buttons |= 1 << b);
                // Capture until the release, so it is swallowed even if it happens outside the
                // window (otherwise it would swallow the first forwarded release instead).
                unsafe {
                    SetCapture(hwnd);
                }
                set_paused(false);
            }
            return;
        }
    }
    if !down && STATE.with(|s| s.borrow().buttons_down & (1 << b) == 0) {
        return; // already released on loss of capture, or pressed elsewhere
    }
    if !rel {
        send_move(hwnd, x, y, !nothing_held);
    }
    // Update state first; never hold the RefCell borrow across Win32 calls that may re-enter wndproc.
    let any_down = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if down {
            s.buttons_down |= 1 << b;
        } else {
            s.buttons_down &= !(1 << b);
        }
        s.buttons_down != 0
    });
    send(ClientMsg::MouseButton { button: b, down });
    unsafe {
        if down {
            SetCapture(hwnd);
        } else if !any_down {
            let _ = ReleaseCapture();
        }
    }
}

// ------------------------------------------------------------------ cursor

/// Use the same rules on mouse movement, shape changes and resizes of a stationary pointer.
fn client_cursor(hwnd: HWND, pt: POINT) -> Option<HCURSOR> {
    let arrow = || unsafe { LoadCursorW(None, IDC_ARROW).ok() };
    if pointer_locked() {
        return None;
    }
    let Some(source) = views::source(hwnd) else { return arrow() };
    let cfg = *source.feed().config.lock().unwrap();
    let (cw, ch) = client_size(hwnd);
    let (x, y, w, h) = present_rect(cw, ch, cfg.width.into(), cfg.height.into());
    if pt.x < x || pt.x >= x + w || pt.y < y || pt.y >= y + h || cbar::hit(hwnd, pt.x, pt.y) || !connected() || !host_takes_input() {
        return arrow();
    }
    let image = {
        let c = ui().shared.cursor.lock().unwrap();
        if !c.visible {
            return None;
        }
        c.image()
    };
    let Some((revision, img)) = image else { return arrow() };
    let vw = cfg.width.max(1) as f32;
    let (nw, nh) = img.view_size((w as f32 / vw).clamp(0.25, 4.0));
    let key = (revision, nw, nh);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(c) = s.cursor_cache.get(&key) {
            return Some(*c);
        }
        let made = if (nw, nh) == (img.w, img.h) { create_cursor(&img) } else { create_cursor(&img.resized(nw, nh)) };
        let Some(c) = made else { return arrow() };
        if s.cursor_cache.len() >= 64 {
            // Deselect the previous cursor before destroying its handle.
            unsafe { SetCursor(Some(c)) };
            for (_, old) in s.cursor_cache.drain() {
                destroy_cursor(old);
            }
        }
        s.cursor_cache.insert(key, c);
        Some(c)
    })
}

fn apply_cursor() {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return;
        }
        let hwnd = WindowFromPoint(pt);
        if !views::is_one(hwnd) || !ScreenToClient(hwnd, &mut pt).as_bool() {
            return;
        }
        let (w, h) = client_size(hwnd);
        if (0..w as i32).contains(&pt.x) && (0..h as i32).contains(&pt.y) {
            SetCursor(client_cursor(hwnd, pt));
        }
    }
}

// ------------------------------------------------------------------ window

fn current_mode() -> Mode {
    Mode::from_u8(ui().shared.mode.load(Ordering::Relaxed))
}

/// Sample the stats (every 500 ms) → window titles + HUDs. With the HUD hidden only the titles are
/// kept current: no HUD text is built and the render threads aren't woken.
fn update_titles() {
    let ctx = ui();
    let sh = &ctx.shared;
    let host_name = sh.host_name.lock().unwrap().clone();
    let status = sh.status.lock().unwrap().clone();
    let (hud_on, kb_released) = STATE.with(|s| (s.borrow().hud_on, s.borrow().kb_released));
    // The latency test runs without the HUD too (its report needs the tick).
    let mut latency = if hud_on || sh.latency_test.load(Ordering::Relaxed) { latency_tick() } else { None };
    for h in views::all() {
        if hud_on {
            // It is measured for the main window's stream.
            let latency = if h == views::main() { latency.take() } else { None };
            update_hud(h, latency, kb_released);
        } else if views::with(h, |v| v.hud_sent.replace(false)) != Some(Some(false)) {
            // Hidden: tell the render thread once, then leave it alone.
            views::send(h, RenderCmd::Hud(None));
        }
    }
    // Keep a toast line up while the connection doesn't answer, or transfers run (this runs every 500 ms).
    if let Some(line) = sh.unsteady().or_else(files::progress_line) {
        toast(line);
    }

    // Title: just who we're looking at (stats live in the HUD, Ctrl+Alt+Shift+H).
    let base = match &status {
        // The first line: the paused status has a second one for the window only.
        Some(st) => format!("Glide — {}", st.lines().next().unwrap_or_default()),
        None => format!("{host_name} — Glide"),
    };
    let (mut before, mut after) = (String::new(), String::new());
    if status.is_none() {
        if kb_released {
            after.push_str(" — keyboard released (Ctrl+Alt+Shift+K)");
        }
        if seckey::forwarding() {
            before.insert_str(0, SECKEY_MARK);
            after.push_str(" — security keys on");
        }
        let usb_n = usb::attached_count();
        if usb_n > 0 {
            before.insert_str(0, USB_MARK);
            after.push_str(&format!(" — {usb_n} USB device{} attached", if usb_n == 1 { "" } else { "s" }));
        }
    }
    let single = sh.panes(|p| p.single());
    for h in views::all() {
        // With several windows, each says which display it is.
        let name = views::source(h).filter(|_| !single && status.is_none()).and_then(|s| sh.name_of(&s.pane));
        let t = format!("{before}{}{base}{after}", name.map(|n| format!("{n} — ")).unwrap_or_default());
        if views::with(h, |v| std::mem::replace(&mut v.title, t.clone()) != t) == Some(true) {
            let wide: Vec<u16> = t.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SetWindowTextW(h, PCWSTR(wide.as_ptr()));
            }
        }
    }
    let tip = format!("{before}{base}{after}");
    if STATE.with(|s| std::mem::replace(&mut s.borrow_mut().tip, tip.clone()) != tip) {
        if let Some(tr) = STATE.with(|s| s.borrow().tray.clone()) {
            tr.set_tip(&tip);
        }
    }
}

/// Build a window's HUD lines and hand them to its render thread (which re-rasterizes only on change).
fn update_hud(hwnd: HWND, latency: Option<crate::latency::Summary>, kb_released: bool) {
    let Some(source) = views::source(hwnd) else { return };
    let now = source.counters();
    let prev = views::with(hwnd, |v| {
        v.hud_sent = Some(true);
        v.stats_last.replace(now)
    });
    let rates = prev.flatten().map(|p| hud::rates(&p, &now)).unwrap_or_default();
    let info = source.hud_info(rates, audio_hud(), latency, !kb_released);
    let lines = hud::lines(&info);
    if source.pane == Pane::Main {
        // Keep the connection's time and total out of the GLIDE_EXIT_AFTER diagnostic.
        let mut diagnostic = lines.clone();
        if info.status.is_none() {
            diagnostic.remove(1);
        }
        STATE.with(|s| s.borrow_mut().last_hud = diagnostic);
    }
    views::send(hwnd, RenderCmd::Hud(Some(lines)));
}

/// Finalize latency records, send the viewer's breakdown to the host every 2 s (§3.4), and in
/// test mode log it every 10 s. Returns the HUD summary once the host sends FrameTiming.
fn latency_tick() -> Option<crate::latency::Summary> {
    let sh = &ui().shared;
    let (summary, report) = sh.latency_tick()?;
    let (send_report, log) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let due = |t: &mut Option<Instant>, every: u64| {
            let d = t.is_none_or(|t| t.elapsed() >= Duration::from_secs(every));
            if d {
                *t = Some(Instant::now());
            }
            d
        };
        (due(&mut s.last_latency_report, 2), due(&mut s.last_latency_log, 10))
    });
    if send_report && summary.n > 0 {
        send(ClientMsg::LatencyReport(report));
    }
    if log && sh.latency_test.load(Ordering::Relaxed) {
        crate::viewer_log!("latency: {}", hud::latency_lines(&summary, true).join(" | "));
    }
    Some(summary)
}

/// Write the latency test report (all samples since the test started) and return its path.
fn write_latency_report() -> Option<String> {
    let sh = &ui().shared;
    let clock = sh.clock.lock().unwrap().clone();
    let clock_json = sh.clock_info.lock().unwrap().clone();
    let cfg = *sh.config.lock().unwrap();
    let mut l = sh.latency.lock().unwrap();
    if let Some(c) = &clock {
        let c = c.lock().unwrap();
        l.tick(now_us() + crate::latency::SCANOUT_WAIT_US, c.offset_us.is_some().then_some(&*c));
    }
    let json = format!(
        "{{\"host\":{},\"video\":\"{}x{} {} {}\",\"mode\":\"{}\",\"present\":{},\"clock\":{},\"latency\":{}}}",
        crate::util::json_str(&sh.host_name.lock().unwrap()),
        cfg.width,
        cfg.height,
        cfg.codec.name(),
        cfg.chroma_name(),
        current_mode().name(),
        sh.present_info.lock().unwrap(),
        clock_json,
        l.report_json()
    );
    drop(l);
    crate::viewer_log!("latency report: {json}");
    let path = std::env::var("GLIDE_LATENCY_OUT").unwrap_or_else(|_| {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        std::env::temp_dir().join(format!("glide-latency-{secs}.json")).to_string_lossy().into_owned()
    });
    match std::fs::write(&path, json + "\n") {
        Ok(()) => Some(path),
        Err(e) => {
            crate::viewer_log!("latency report: cannot write {path}: {e}");
            None
        }
    }
}

fn set_latency_test(on: bool) {
    let sh = &ui().shared;
    sh.latency_test.store(on, Ordering::Relaxed);
    {
        let mut l = sh.latency.lock().unwrap();
        l.keep_all = on;
        if on {
            l.all.clear();
            l.all_gt.clear();
        }
    }
    sh.sync_latency_enable();
}

/// Show or hide the stats HUD (hotkey, menu, settings). Per-frame latency timing from the host
/// runs only while something shows it.
fn set_hud_on(on: bool) {
    STATE.with(|s| s.borrow_mut().hud_on = on);
    let sh = &ui().shared;
    sh.hud_on.store(on, Ordering::Relaxed);
    sh.sync_latency_enable();
    update_titles();
}

/// Says something for a moment, in the window in use.
pub(super) fn toast(text: impl Into<String>) {
    let tx = ui().front_tx.lock().unwrap().clone();
    tx.send(RenderCmd::Toast(text.into()));
}

/// Run a hotkey / tray / test action on the UI thread.
fn do_action(hwnd: HWND, a: Action) {
    let sh = &ui().shared;
    match a {
        Action::ToggleHud => {
            let on = !STATE.with(|s| s.borrow().hud_on);
            ui().store.lock().unwrap().update(|c| c.hud = on);
            set_hud_on(on);
            toast(if on { "Stats overlay on" } else { "Stats overlay off" });
        }
        Action::CycleMode => {
            let cur = current_mode();
            let next = hotkeys::next_mode(cur, found().sharp());
            if next == cur {
                toast("Only Fast mode — this PC can't decode HEVC 4:4:4");
                return;
            }
            set_mode(next);
        }
        Action::OpenMenu => open_menu(hwnd, menu::Anchor::Cursor),
        Action::ToggleFullscreen => {
            STATE.with(|s| s.borrow_mut().placement_hold = false);
            views::full_screen(!views::is_fullscreen(hwnd), hwnd);
            views::shown().into_iter().for_each(schedule_view_check);
            remember_placement();
            toast(if views::is_fullscreen(hwnd) { "Fullscreen — F11 or Ctrl+Alt+Shift+F to exit" } else { "Windowed" });
        }
        Action::ToggleKeyboardCapture => {
            let released = STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.kb_released = !s.kb_released;
                s.kb_released
            });
            if released {
                remove_hook();
                // Modifiers of the hotkey itself (and anything else held) were forwarded as downs.
                send(ClientMsg::ReleaseAll);
                views::all().into_iter().for_each(let_go);
                toast("Keyboard released — shortcuts go to Windows · Ctrl+Alt+Shift+K to recapture");
            } else {
                if STATE.with(|s| s.borrow().focused.is_some()) {
                    install_hook();
                }
                sync_locks(true); // Caps Lock may have changed while Windows had the keyboard
                toast(format!("Keyboard captured — shortcuts go to {}", HostType::the(host_type())));
            }
            look_at_pads();
            update_titles();
        }
        Action::RequestKeyframe => {
            if connected() {
                send_about(hwnd, ClientMsg::RequestKeyframe);
                toast("Keyframe requested");
            } else {
                toast("Not connected");
            }
        }
        Action::ToggleMute => toggle_mute(),
        Action::ToggleRelativeMouse => {
            if relative() {
                set_relative(hwnd, false);
            } else if !connected() {
                toast("Relative mouse: not connected");
            } else if !host_has(protocol::INPUT_CAPS_RELATIVE) {
                toast(format!("Relative mouse needs a newer Glide on {}", HostType::the(host_type())));
            } else {
                set_relative(hwnd, true);
            }
        }
        Action::PullFiles => toast(files::pull()),
        Action::CancelFiles => toast(files::cancel()),
        Action::NextDisplay => cycle_display(hwnd, 1),
        Action::PrevDisplay => cycle_display(hwnd, -1),
        Action::LatencyTest => {
            if sh.latency_test.load(Ordering::Relaxed) {
                let path = write_latency_report();
                set_latency_test(false);
                toast(match path {
                    Some(p) => format!("Latency test off — report: {p}"),
                    None => "Latency test off".to_string(),
                });
            } else {
                set_latency_test(true);
                // The breakdown is in the HUD: make sure it's visible.
                if !STATE.with(|s| s.borrow().hud_on) {
                    do_action(hwnd, Action::ToggleHud);
                }
                toast(format!("Latency test on — run glide-probe --pattern-only on {} · Ctrl+Alt+Shift+L to stop", HostType::the(host_type())));
            }
            update_titles();
        }
        Action::Reconnect => {
            resume(sh);
            let cur = sh.sender.lock().unwrap().clone();
            match cur {
                Some(s) => {
                    sh.reconnect.store(true, Ordering::Relaxed);
                    close_connection(s, LocalClose::Reconnect, None);
                    toast("Reconnecting…");
                }
                None => toast("Not connected — retrying"),
            }
        }
    }
}

/// Ctrl+Alt+Shift+→/←: stream the next/previous display (§3.5). The host answers with
/// DisplayChanged, whose toast replaces this one. While all are shown: to the window of the one beside.
fn cycle_display(hwnd: HWND, step: i32) {
    if !connected() {
        toast("Not connected");
        return;
    }
    let mut st = ui().shared.displays.lock().unwrap().clone();
    if let (Some(st), Some(s)) = (&mut st, views::source(hwnd).filter(|s| s.pane != Pane::Main)) {
        st.streamed = ui().shared.panes(|p| p.display_of(&s.pane));
    }
    match st {
        None => toast(format!("Can't switch displays — update Glide on {}", HostType::the(host_type()))),
        Some(st) => match st.cycle(step) {
            Some(id) => select_display(id, &st),
            None => toast(format!("There is only one display (“{}”)", st.name(st.streamed))),
        },
    }
}

/// The connection bars' labels: the host, plus the display when it has several, behind a key while this
/// PC's security keys are forwarded (SECURITY_KEYS.md §7.2 requirement 6).
fn refresh_bar_labels() {
    let sh = &ui().shared;
    let host = sh.host_name.lock().unwrap().clone();
    let on = connected();
    let st = sh.displays.lock().unwrap().clone();
    let single = sh.panes(|p| p.single());
    for h in views::all() {
        let shown = views::source(h).filter(|_| !single).map(|s| sh.panes(|p| p.display_of(&s.pane)));
        let label = match (on, shown) {
            (false, _) => format!("{host} — disconnected"),
            (true, None) => displays::bar_label(&host, st.as_ref()),
            (true, Some(streamed)) => displays::bar_label(&host, st.clone().map(|l| DisplayState { streamed, ..l }).as_ref()),
        };
        cbar::set_label(h, &label, on);
        if on {
            // Security keys in use there, and USB devices attached (USB_REDIRECTION.md §2.2).
            cbar::set_marks(h, seckey::forwarding(), usb::attached_count());
        }
    }
}

/// Security keys or USB devices went there, or came back.
fn show_marks() {
    if connected() {
        refresh_bar_labels();
    }
    update_titles();
}

/// Windows were opened or closed, or show other displays (`views::follow`).
pub(super) fn windows_changed() {
    if STATE.with(|s| s.borrow().focused).is_none() {
        // What Glide says needs a window that is there.
        if let Some(tx) = views::queue(views::visible(views::main())) {
            *ui().front_tx.lock().unwrap() = tx;
        }
    }
    if connected() {
        refresh_bar_labels();
    }
    update_titles();
}

/// This PC's microphone is on for the other computer: in every window.
pub(super) fn show_microphone(hwnd: HWND) {
    cbar::set_microphone(hwnd, ui().microphone.as_ref().and_then(|m| m.sign()));
}

fn set_bars_pinned(on: bool) {
    for h in views::all() {
        cbar::set_pinned(h, on);
    }
}

/// Bring one of the session's windows to the front.
fn come_forward(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// In front of the window title while security keys are forwarded.
const SECKEY_MARK: &str = "\u{1F511} ";
/// In front of them while this PC's USB devices are attached to the Mac.
const USB_MARK: &str = "\u{1F50C} ";

/// Ask the host to stream display `id` (0 = its default). While all are shown it has a window, or gets
/// one.
fn select_display(id: u32, st: &DisplayState) {
    let sh = &ui().shared;
    if id != 0 && sh.all_displays().0 == Some(true) {
        let pane = sh.panes(|p| p.show(id));
        views::follow(sh);
        match pane.and_then(|p| views::of(&p)) {
            Some(h) => come_forward(h),
            None => toast("No more displays can be shown at the same time"),
        }
        return;
    }
    crate::viewer_log!("display: SelectDisplay {id}");
    send(ClientMsg::SelectDisplay { display_id: id });
    toast(if id == 0 { "Switching to the main display…".to_string() } else { format!("Switching to “{}”…", st.name(id)) });
}

fn bitrate_preset() -> crate::bitrate::BitratePreset {
    ui().store.lock().unwrap().config.bitrate_preset
}

/// Switch the stream mode (SetMode), remembered in the config and used for reconnects.
fn set_mode(next: Mode) {
    switch_mode(next, true);
}

/// `set_mode`; `persist` false when the config already says what to use (Settings: Automatic).
fn switch_mode(next: Mode, persist: bool) {
    let sh = &ui().shared;
    if next != Mode::Fast && !found().sharp() {
        toast("Only Fast mode — this PC can't decode HEVC 4:4:4");
        return;
    }
    sh.mode.store(next as u8, Ordering::Relaxed);
    MODE_BEFORE.lock().unwrap().take(); // this is the choice now
    for s in views::all().into_iter().filter_map(views::source) {
        s.feed().stats.showing_sharp.store(0, Ordering::Relaxed);
    }
    if persist {
        ui().store.lock().unwrap().update(|c| c.set_mode(next));
    }
    if connected() {
        crate::viewer_log!("mode -> {} (SetMode)", next.name());
        send(bitrate_preset().set_mode(next, 0));
        toast(format!("Mode: {}", hotkeys::mode_label(next)));
    } else {
        toast(format!("Mode: {} — applies when connected", hotkeys::mode_label(next)));
    }
    update_titles();
}

// ------------------------------------------------------------------ context menu

/// The Glide items of a window's system menu.
pub(super) fn system_items(hwnd: HWND) -> Vec<menu_model::Item> {
    menu_model::system_items(&menu_state(hwnd, false))
}

/// The menu's state. `popup`: for the Glide menu about to open, the one build whose USB device
/// indexes `Cmd::UsbDevice` refers to (other builds don't replace that list).
fn menu_state(hwnd: HWND, popup: bool) -> menu_model::MenuState {
    let sh = &ui().shared;
    let (all_displays, open_displays) = sh.all_displays();
    let (bitrate_preset, stream_resolution) = {
        let store = ui().store.lock().unwrap();
        (store.config.bitrate_preset, store.config.stream_resolution())
    };
    STATE.with(|s| {
        let s = s.borrow();
        menu_model::MenuState {
            host_name: sh.host_name.lock().unwrap().clone(),
            host_type: host_type(),
            connected: connected(),
            paused: sh.paused.load(Ordering::Relaxed),
            mode: Some(current_mode()),
            bitrate_preset,
            stream_resolution,
            has444: found().sharp(),
            display: *sh.display_info.lock().unwrap(),
            microphone: ui().microphone.as_ref().and_then(|m| m.switch()),
            audio_muted: ui().audio.as_ref().map(|a| a.muted()),
            clipboard_on: clipboard::is_active(),
            types_clipboard: may_type(),
            hud: s.hud_on,
            fullscreen: views::is_fullscreen(hwnd),
            keyboard_released: s.kb_released,
            bar_pinned: cbar::pinned(hwnd),
            files_on: files::enabled(),
            file_transfer: host_receives_files(),
            file_pull: files::peer_flags().is_some_and(|f| f & protocol::FILE_CAPS_SEND != 0),
            files_busy: files::busy(),
            latency_test: sh.latency_test.load(Ordering::Relaxed),
            displays: sh.displays.lock().unwrap().clone(),
            all_displays,
            open_displays,
            ctrl_as_cmd: ui().ctrl_as_cmd.load(Ordering::Relaxed),
            natural_scrolling: ui().natural_scrolling.load(Ordering::Relaxed),
            relative_mouse: (connected() && sh.input_caps.load(Ordering::Relaxed) & protocol::INPUT_CAPS_RELATIVE != 0).then_some(s.relative.is_some()),
            security_keys: seckey::menu_item(),
            usb: usb::menu(popup),
            power: sh.power.lock().unwrap().menu(),
            host_update: sh.host_app.lock().unwrap().menu(),
        }
    })
}

/// Show the Glide menu (connection bar click, Ctrl+Alt+Shift+Space) and run the choice.
fn open_menu(hwnd: HWND, anchor: menu::Anchor) {
    // Held modifiers (e.g. from Ctrl+Alt+Shift+Space) were forwarded: release them on the Mac, and
    // forget them here too: their key-ups go to the menu, never to us.
    STATE.with(|s| s.borrow_mut().keys.reset());
    if connected() {
        send(ClientMsg::ReleaseAll);
    }
    cbar::hold(hwnd);
    let items = menu_model::build(&menu_state(hwnd, true));
    MENU_OPEN.store(true, Ordering::Relaxed);
    let choice = menu::track(hwnd, items, anchor);
    MENU_OPEN.store(false, Ordering::Relaxed);
    cbar::release(hwnd);
    if let Some(c) = choice {
        run_menu_cmd(hwnd, c);
    }
}

/// A command from the context menu, the system menu or the test hook.
fn run_menu_cmd(hwnd: HWND, c: Cmd) {
    crate::viewer_log!("menu: {}", c.name());
    if let Some(m) = c.mode() {
        if m != current_mode() {
            set_mode(m);
        }
        return;
    }
    if let Cmd::Bitrate(rate) = c {
        if rate != bitrate_preset() {
            update_store(|c| c.bitrate_preset = rate);
            if connected() {
                send(rate.set_mode(current_mode(), 0));
            }
            toast(format!("Video bitrate: {}", rate.title()));
        }
        return;
    }
    if let Some(r) = c.stream_resolution() {
        if r != ui().store.lock().unwrap().config.stream_resolution() {
            set_stream_resolution(r, true);
        }
        return;
    }
    if let Some(p) = c.display_pref() {
        if connected() {
            send(ClientMsg::SetDisplayPreference { mode: p });
            toast(menu_model::display_pref_note(*ui().shared.host_type.lock().unwrap(), p));
        }
        return;
    }
    if let Some(keys) = menu_model::mac_shortcut(c) {
        if connected() {
            send(ClientMsg::ReleaseAll);
            for (usage, down) in keys {
                send(ClientMsg::Key { hid_usage: usage, down });
            }
        }
        return;
    }
    match c {
        Cmd::ToggleMute => toggle_mute(),
        Cmd::ToggleMicrophone => {
            if let Some(m) = &ui().microphone {
                m.toggle();
            }
        }
        Cmd::ToggleClipboard => toggle_clipboard(hwnd),
        Cmd::TypeClipboard => type_clipboard(hwnd),
        Cmd::ToggleHud => do_action(hwnd, Action::ToggleHud),
        Cmd::LatencyTest => do_action(hwnd, Action::LatencyTest),
        Cmd::ToggleFullscreen => do_action(hwnd, Action::ToggleFullscreen),
        Cmd::ToggleKeyboard => do_action(hwnd, Action::ToggleKeyboardCapture),
        Cmd::RefreshPicture => do_action(hwnd, Action::RequestKeyframe),
        Cmd::Reconnect => do_action(hwnd, Action::Reconnect),
        Cmd::UpdateHost => ui().shared.update_host(),
        Cmd::Disconnect => set_paused(true),
        Cmd::Connect => set_paused(false),
        Cmd::PinBar => {
            let pinned = !cbar::pinned(hwnd);
            set_bars_pinned(pinned);
            ui().store.lock().unwrap().update(|c| c.bar_pinned = pinned);
            toast(if pinned { "Connection bar pinned" } else { "Connection bar unpinned" });
        }
        Cmd::SetUp => set_up(hwnd),
        Cmd::Connections => manage_connections(hwnd),
        Cmd::Settings => super::settings::show(hwnd),
        Cmd::OpenMenu => open_menu(hwnd, menu::Anchor::Cursor),
        Cmd::SendFiles | Cmd::SendFolder if connected() && host_receives_files() => {
            if let Some(t) = files::pick_and_send(hwnd, c == Cmd::SendFolder) {
                toast(t);
            }
        }
        Cmd::ReceiveFiles => do_action(hwnd, Action::PullFiles),
        Cmd::CancelFiles => do_action(hwnd, Action::CancelFiles),
        Cmd::OpenReceived => files::open_folder(),
        Cmd::NextDisplay => cycle_display(hwnd, 1),
        Cmd::PrevDisplay => cycle_display(hwnd, -1),
        Cmd::ShowDefaultDisplay | Cmd::ShowDisplay(_) => {
            let Some(st) = ui().shared.displays.lock().unwrap().clone().filter(|_| connected()) else { return };
            match c {
                Cmd::ShowDisplay(i) => match st.displays.get(i as usize) {
                    Some(d) => select_display(d.id, &st),
                    None => toast("That display is gone"),
                },
                _ => select_display(0, &st),
            }
        }
        Cmd::ShowAllDisplays => {
            let sh = &ui().shared;
            sh.show_all_displays(sh.all_displays().0 != Some(true), &ui().store);
            views::follow(sh);
        }
        Cmd::ToggleRelativeMouse => do_action(hwnd, Action::ToggleRelativeMouse),
        Cmd::UsbDevice(i) => usb::select(i as usize),
        Cmd::UsbInstall => usb::install(hwnd),
        Cmd::UsbRepair => usb::repair(hwnd),
        Cmd::UsbStopSharing => usb::stop_sharing_cmd(hwnd),
        c if connected() && (c == Cmd::TogglePrivacy || c.power().is_some()) => {
            let sh = &ui().shared;
            let host = sh.host_name.lock().unwrap().clone();
            let on = *sh.host_type.lock().unwrap();
            let (question, chosen) = sh.power.lock().unwrap().chosen(c, &host, on);
            power(hwnd, question, chosen);
        }
        Cmd::ToggleSecurityKeys => {
            // The indicator follows with the driver's `Notice::Changed`.
            if let Some(t) = seckey::toggle() {
                toast(t);
            }
        }
        Cmd::ToggleCtrlAsCmd => {
            let on = !ui().ctrl_as_cmd.load(Ordering::Relaxed);
            // Held keys were sent with the old mapping: release them before switching.
            release_all();
            ui().ctrl_as_cmd.store(on, Ordering::Relaxed);
            ui().store.lock().unwrap().update(|c| c.ctrl_as_cmd = on);
            toast(if on { "Ctrl → Command, Win → Control" } else { "Ctrl → Control, Win → Command" });
        }
        Cmd::ToggleNaturalScroll => {
            let on = !ui().natural_scrolling.load(Ordering::Relaxed);
            ui().natural_scrolling.store(on, Ordering::Relaxed);
            ui().store.lock().unwrap().update(|c| c.natural_scrolling = on);
            toast(if on { "Natural scrolling on (reversed)" } else { "Natural scrolling off" });
        }
        _ => {}
    }
}

fn wants(hwnd: HWND, q: crate::viewer::power::Question) -> bool {
    let kind = if q.danger { Kind::Danger } else { Kind::Primary };
    prompt::confirm(Some(hwnd), Mark::Attention, &q.title, &q.text, (q.yes, kind), "Cancel")
}

/// Whether the clipboard could be typed on the other computer now. None: not with this one, or not in this session:
/// an organization decides about input and about the clipboard.
fn may_type() -> Option<bool> {
    let allowed = super::managed::active().is_none_or(|a| {
        let p = a.permissions.effective();
        p.control && p.clipboard.to_host()
    });
    if allowed { ui().shared.takes_typed_text() } else { None }
}

/// Menu → Type the clipboard.
fn type_clipboard(hwnd: HWND) {
    let sh = &ui().shared;
    let Some(connection) = sh.connection().filter(|_| may_type() == Some(true)) else { return };
    let text = match clipboard::text(hwnd).map_err(String::from).and_then(|t| typing::Text::new(&t)) {
        Ok(t) => t,
        Err(why) => return toast(why),
    };
    let host = sh.host_name.lock().unwrap().clone();
    if text.question(&host).is_some_and(|q| !wants(hwnd, q)) || sh.connection() != Some(connection) {
        return;
    }
    super::managed::audit(|q, session| q.clipboard(session, true, false, text.bytes()));
    STATE.with(|s| s.borrow_mut().typing.start(text, hwnd.0 as isize, connection, Instant::now()));
    toast(typing::STARTED);
    type_on(hwnd);
}

/// What is due of it.
fn type_on(hwnd: HWND) {
    // A lock screen can take the keyboard without a word to the window.
    // SAFETY: no arguments.
    let in_front = unsafe { GetForegroundWindow() };
    let window = STATE.with(|s| s.borrow().focused).filter(|w| *w == in_front && !MENU_OPEN.load(Ordering::Relaxed)).map(|w| w.0 as isize);
    let here = typing::Now { window, takes: may_type() == Some(true), connection: ui().shared.connection(), host: *ui().shared.host_type.lock().unwrap() };
    let next = STATE.with(|s| s.borrow_mut().typing.step(here, Instant::now()));
    match next {
        typing::Next::Wait => {}
        typing::Next::Send(m) => m.into_iter().for_each(send),
        typing::Next::Stopped => typing_stopped(),
    }
    if STATE.with(|s| s.borrow_mut().typing.over_with_gaps()) {
        toast(typing::MISSING);
    }
    let due = STATE.with(|s| s.borrow().typing.due_in(Instant::now()));
    // SAFETY: a timer of this window, on its thread.
    unsafe {
        match due {
            Some(d) => drop(SetTimer(Some(hwnd), TYPE_TIMER, (d.as_millis() as u32).max(10), None)),
            None => drop(KillTimer(Some(hwnd), TYPE_TIMER)),
        }
    }
}

fn typing_stopped() {
    send(ClientMsg::ReleaseAll);
    toast(typing::STOPPED);
}

/// Whether a key or a button only stopped the typing.
fn stops_typing(what: u32, down: bool) -> bool {
    let p = STATE.with(|s| s.borrow_mut().typing.press(what, down, Instant::now()));
    if p == typing::Press::Stops {
        typing_stopped();
    }
    p != typing::Press::Passes
}

/// Something on the other computer, once the person said yes.
fn power(hwnd: HWND, question: Option<crate::viewer::power::Question>, chosen: crate::viewer::power::Chosen) {
    let yes = question.is_none_or(|q| wants(hwnd, q));
    // The connection it was asked for may have been lost meanwhile.
    let m = if yes && connected() { ui().shared.power.lock().unwrap().confirmed(chosen) } else { None };
    if let Some(m) = m {
        send(m);
    }
}

/// Menu → Clipboard sync: on/off at runtime, persisted. Turning it on mid-session reconnects to a
/// computer whose Glide can't switch it (`clipboard::needs_reconnect`).
fn toggle_clipboard(hwnd: HWND) {
    let on = !clipboard::is_active();
    clipboard::set_active(views::main(), on);
    ui().store.lock().unwrap().update(|c| c.clipboard = on);
    if connected() && clipboard::needs_reconnect() {
        toast("Clipboard sync on — reconnecting to enable it");
        do_action(hwnd, Action::Reconnect);
    } else {
        toast(if on { "Clipboard sync on" } else { "Clipboard sync off" });
    }
}

/// Tray "Disconnect" / "Connect".
fn set_paused(paused: bool) {
    let sh = &ui().shared;
    sh.paused.store(paused, Ordering::Relaxed);
    sh.wake_session();
    if paused {
        sh.abort_accept.store(true, Ordering::Relaxed);
        if let Some(s) = sh.sender.lock().unwrap().clone() {
            close_connection(s, LocalClose::Disconnect, None);
        }
        toast("Disconnected");
    } else {
        resume(sh);
        toast("Connecting…");
    }
    update_titles();
}

/// Leave the paused state (Connect, Enter / click, the reconnect hotkey or menu item). The first
/// resume after a paused start opens the inbound pairing window that startup deferred.
fn resume(sh: &Shared) {
    use_all_again();
    sh.paused.store(false, Ordering::Relaxed);
    sh.wake_session();
    if sh.open_pairing_on_connect.swap(false, Ordering::Relaxed) {
        sh.inbound_pairing.lock().unwrap().open(Instant::now());
    }
}

/// Save the main window's normal rect, maximized and fullscreen state for its current monitor.
fn remember_placement() {
    let hwnd = views::main();
    if STATE.with(|s| s.borrow().placement_hold) {
        return;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return;
        }
        let Some(mon) = placement::monitor_desc(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) else { return };
        let Some((saved_wp, normal)) = views::with(hwnd, |v| (v.fullscreen.map(|f| f.1), v.normal_rect)) else { return };
        let maximized = match saved_wp {
            Some(wp) => wp.showCmd == SW_SHOWMAXIMIZED.0 as u32,
            None => IsZoomed(hwnd).as_bool(),
        };
        let normal = match normal {
            Some(r) => r,
            None => {
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                r
            }
        };
        ui().store.lock().unwrap().update(|c| {
            config::record_placement(c, &mon, placement::rect(normal), maximized, saved_wp.is_some());
        });
    }
}

/// Track the normal (restored, windowed) rect as the window moves/resizes.
pub(super) fn track_normal_rect(hwnd: HWND) {
    unsafe {
        if views::is_fullscreen(hwnd) || IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            return;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            views::with(hwnd, |v| v.normal_rect = Some(r));
        }
    }
}

/// Session thread → UI thread: show the pairing dialog, answer on `reply`.
struct PairRequest {
    prompt: PairPrompt,
    cancel: Arc<AtomicBool>,
    reply: mpsc::Sender<bool>,
}

/// `PairingUi` for the GUI: the dialog runs modally on the UI thread (WM_APP_PAIR); the
/// session thread blocks in `confirm` until it is answered or dismissed.
struct GuiPairing {
    hwnd: isize,
    cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl PairingUi for GuiPairing {
    fn confirm(&self, p: &PairPrompt) -> bool {
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.lock().unwrap() = Some(cancel.clone());
        let (tx, rx) = mpsc::channel();
        let req = PairRequest { prompt: p.clone(), cancel: cancel.clone(), reply: tx };
        if !super::uimsg::post(self.hwnd, WM_APP_PAIR, req) {
            return false;
        }
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(v) => return v && !cancel.load(Ordering::SeqCst),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if UI.get().is_some_and(|u| u.shared.quit.load(Ordering::Relaxed)) {
                        cancel.store(true, Ordering::SeqCst);
                        return false;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    fn dismiss(&self) {
        if let Some(c) = self.cancel.lock().unwrap().as_ref() {
            c.store(true, Ordering::SeqCst);
        }
    }
}

/// WM_APP_PAIR: show the pairing dialog for the session thread's request.
fn show_pairing(req: PairRequest) {
    let p = &req.prompt;
    let hwnd = views::visible(views::main());
    set_focus_state(hwnd, false); // the LL keyboard hook must not swallow the dialog's keys
    unsafe {
        if IsIconic(hwnd).as_bool() {
            // Restore without activating: the prompt must not take the keyboard from another app
            // (it flashes in the taskbar instead, see `prompt`).
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
    let headline = crate::net::pair_headline(p);
    let (heading, text) = headline.split_once('\n').unwrap_or((&headline, ""));
    let ask = Prompt {
        heading: heading.into(),
        text: text.into(),
        mark: Mark::Pair,
        middle: Middle::Code(p.code.clone()),
        facts: vec![("Its key".into(), p.host_fingerprint.clone()), ("This PC’s key".into(), p.viewer_fingerprint.clone())],
        note: crate::net::PAIR_NOTE.into(),
        answers: vec![("The codes match".into(), Kind::Primary)],
        no: "Cancel".into(),
        ..Default::default()
    };
    let ok = match prompt::request(Some(hwnd), "Glide — Pair", ask, prompt::Ask { cancel: Some(&req.cancel), ..Default::default() }) {
        Ok(v) => v,
        Err(e) => {
            crate::viewer_log!("{e}");
            false
        }
    };
    crate::viewer_log!("pairing dialog: {}", if ok { "codes match" } else { "cancelled" });
    let _ = req.reply.send(ok);
    if unsafe { GetForegroundWindow() } == hwnd {
        set_focus_state(hwnd, true);
    }
}

/// Tray "Forget host (unpair)…": after a confirmation, forget the pinned host key (and the
/// TOFU IP pin) and drop the connection; the next connection pairs again.
fn forget_host(hwnd: HWND) {
    let target = ui().shared.pin_target.clone();
    let name = ui().store.lock().unwrap().config.pin_entry(&target, ui().shared.pin_fallback.as_deref()).map(|(_, p)| p.name.clone());
    let Some(name) = name else {
        toast("Not paired");
        return;
    };
    let about = format!("{target}\n\nThis PC stops trusting its key, at every address that computer was reached at. To connect again you pair again: allow pairing on that computer (on a Mac: Settings → This Computer → Pair New Viewer…), then type the code there or compare it.\n\nAlso remove this PC there (on a Mac: Settings → This Computer) if you are retiring it.");
    if !prompt::confirm(Some(hwnd), Mark::Attention, &format!("Forget “{name}”?"), &about, ("Forget", Kind::Danger), "Cancel") {
        return;
    }
    let mut saved = ui().store.lock().unwrap().forget_host(&target);
    if let Some(fb) = ui().shared.pin_fallback.as_deref() {
        let r = ui().store.lock().unwrap().forget_host(fb);
        if saved.is_ok() {
            if let Err(e) = r {
                saved = Err(e);
            }
        }
    }
    let had = match saved {
        Ok(had) => had,
        Err(e) => {
            crate::viewer_log!("warning: unpair not saved: {e}");
            prompt::say(Some(hwnd), Mark::Attention, "This couldn’t be saved", &format!("Glide stopped trusting “{name}” for now, but it will be trusted again the next time Glide starts.\n\n{e}"));
            None
        }
    };
    if ui().shared.listening {
        let mut old = Vec::new();
        ui().store.lock().unwrap().update(|c| old = std::mem::take(&mut c.allowed_peers));
        if !old.is_empty() {
            crate::viewer_log!("also forgot pinned host addresses");
        }
    }
    crate::viewer_log!("unpaired computer (had a saved key: {})", had.is_some());
    ui().shared.repair.store(false, Ordering::Relaxed);
    // Pairing again from the Mac must work right away (the toast says to).
    ui().shared.inbound_pairing.lock().unwrap().open(Instant::now());
    if let Some(s) = ui().shared.sender.lock().unwrap().clone() {
        ui().shared.reconnect.store(true, Ordering::Relaxed);
        close_connection(s, LocalClose::ForgetHost, None);
    }
    toast(format!("Forgot “{name}” — to connect again, pair again"));
}

/// "Open Glide" (tray).
fn set_up(hwnd: HWND) {
    open_app(hwnd, false);
}

/// The Glide app's main window (Open Glide / Computers… in a session) or This computer.
fn open_app(hwnd: HWND, this_computer: bool) {
    if let Err(e) = super::session_link::open_app(this_computer) {
        prompt::say(Some(hwnd), Mark::Attention, "Glide couldn’t open its main window", &e.to_string());
    }
}

/// This window is the Glide app's session for a saved computer (not the organization's list,
/// which picks in its own Connections window).
fn app_session() -> bool {
    SESSION.get().is_some_and(|s| s.as_deref().is_some_and(|id| id != crate::viewer_main::ORG_SESSION))
}

/// `Options::session`, for the menu handlers.
static SESSION: OnceLock<Option<String>> = OnceLock::new();

/// "Computers…" (Glide menu / tray). Adding a Mac there is usually followed by
/// pairing from the Mac, so this PC accepts inbound pairing while it is open and for a while after.
fn manage_connections(hwnd: HWND) {
    if app_session() {
        open_app(hwnd, false);
        return;
    }
    allow_inbound_pairing(false);
    super::connections::manage(hwnd);
    allow_inbound_pairing(false);
}

/// Tray "Allow the Mac to pair" (and Set up…): (re)open this PC's inbound pairing window, so a
/// Mac that connects to this PC may start pairing for the next `INBOUND_PAIRING_WINDOW`.
fn allow_inbound_pairing(announce: bool) {
    ui().shared.inbound_pairing.lock().unwrap().open(Instant::now());
    let mins = peers::INBOUND_PAIRING_WINDOW.as_secs() / 60;
    crate::viewer_log!("inbound pairing allowed for {mins} min");
    if announce {
        toast(format!("The Mac can pair with this PC for {mins} minutes: on the Mac choose Settings → This Computer → Pair New Viewer…"));
    }
}

/// Minutes left in the inbound pairing window for the tray menu: None = hide the item (not
/// listening, or already paired), Some(0) = closed.
fn inbound_pairing_minutes() -> Option<u64> {
    let sh = &ui().shared;
    let paired = ui().store.lock().unwrap().config.pin_entry(&sh.pin_target, sh.pin_fallback.as_deref()).is_some();
    if !sh.listening || paired {
        return None;
    }
    let left = sh.inbound_pairing.lock().unwrap().remaining(Instant::now());
    Some(left.map_or(0, |d| d.as_secs().div_ceil(60)))
}

/// Mute/unmute: stops local playback and tells the host to stop/start sending (AudioEnable).
/// Persisted in the config (`audio_muted`).
fn toggle_mute() {
    let Some(a) = &ui().audio else {
        toast("Audio is off (--no-audio or config \"audio\": false)");
        return;
    };
    let muted = a.set_muted(!a.muted());
    crate::viewer_log!("audio: {}", if muted { "muted" } else { "unmuted" });
    send(ClientMsg::AudioEnable { enabled: !muted });
    ui().store.lock().unwrap().update(|c| c.audio_muted = muted);
    toast(if muted { "Audio muted" } else { "Audio on" });
    update_titles();
}

fn audio_hud() -> Option<hud::AudioHud> {
    let a = ui().audio.as_ref()?;
    let st = a.status();
    let muted = a.muted();
    Some(hud::AudioHud {
        muted,
        // status_text() is empty exactly when no AudioConfig has arrived (and not muted).
        streaming: muted || !a.status_text().is_empty(),
        e2e_ms: st.e2e_ms,
        buffer_ms: st.jitter_ms + st.device_ms,
        underruns: st.underruns,
        error: st.error.clone(),
    })
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if UI.get().is_none() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_APP_DRAWN {
        views::on_drawn(hwnd);
        return LRESULT(0);
    }
    // Still being made, or closed: nothing of the session is in it.
    if !views::is_one(hwnd) {
        return if msg == WM_CLOSE { LRESULT(0) } else { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    match msg {
        WM_SIZE => {
            let (w, h) = ((lparam.0 & 0xFFFF) as u32, ((lparam.0 >> 16) & 0xFFFF) as u32);
            if w > 0 && h > 0 {
                views::send(hwnd, RenderCmd::Resize(w, h));
            }
            schedule_view_check(hwnd);
            track_normal_rect(hwnd);
            if wparam.0 as u32 == SIZE_MAXIMIZED {
                STATE.with(|s| s.borrow_mut().placement_hold = false);
            }
            SetTimer(Some(hwnd), PLACEMENT_TIMER, 1000, None);
            if pointer_locked_in(hwnd) {
                confine_cursor(hwnd);
            }
            LRESULT(0)
        }
        WM_ENTERSIZEMOVE => {
            // A resize drag: no ViewSize until it ends (the host rebuilds its display each time).
            views::with(hwnd, |v| v.view_debounce.set_dragging(true));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_POWERBROADCAST => {
            if wparam.0 as u32 == PBT_APMRESUMEAUTOMATIC {
                *WOKE.lock().unwrap() = Some(Instant::now());
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOVE | WM_DISPLAYCHANGE | WM_EXITSIZEMOVE => {
            if msg == WM_EXITSIZEMOVE {
                views::with(hwnd, |v| v.view_debounce.set_dragging(false));
            }
            if msg != WM_MOVE {
                // The shell can reposition windows during dock/undock or an RDP switch.
                STATE.with(|s| s.borrow_mut().placement_hold = msg == WM_DISPLAYCHANGE);
            }
            if pointer_locked_in(hwnd) {
                confine_cursor(hwnd);
            }
            schedule_view_check(hwnd);
            track_normal_rect(hwnd);
            SetTimer(Some(hwnd), PLACEMENT_TIMER, 1000, None);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER if wparam.0 == VIEW_TIMER => {
            let _ = KillTimer(Some(hwnd), VIEW_TIMER);
            check_view(hwnd);
            apply_cursor();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == LOCK_TIMER => {
            let _ = KillTimer(Some(hwnd), LOCK_TIMER);
            sync_locks(false);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == DESKTOP_TIMER => {
            check_ui_stall();
            check_input_desktop();
            // Windows resets the cursor clip (Ctrl+Alt+Del, UAC, another app's ClipCursor): put
            // it back, or the hidden cursor wanders out of the window.
            if pointer_locked_in(hwnd) && !MENU_OPEN.load(Ordering::Relaxed) {
                confine_cursor(hwnd);
            }
            LRESULT(0)
        }
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERLEAVE | WM_POINTERCAPTURECHANGED if on_pointer(hwnd, msg, wparam) => LRESULT(0),
        WM_TIMER if wparam.0 == TOUCH_TIMER => {
            let _ = KillTimer(Some(hwnd), TOUCH_TIMER);
            let mut todo = vec![];
            views::with(hwnd, |v| v.touch.tick(Instant::now(), &mut todo));
            act_touched(hwnd, todo);
            set_touch_timer(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TYPE_TIMER => {
            type_on(hwnd);
            LRESULT(0)
        }
        WM_APP_TEXTMISSING => {
            if STATE.with(|s| s.borrow_mut().typing.missed()) {
                toast(typing::MISSING);
            }
            LRESULT(0)
        }
        WM_APP_INPUTCAPS => {
            STATE.with(|s| s.borrow_mut().sent_locks = None);
            sync_locks(true);
            LRESULT(0)
        }
        WM_APP_HOST_SCREEN => {
            host_screen_changed();
            LRESULT(0)
        }
        WM_APP_NOT_LOCKED => {
            let sh = &ui().shared;
            let host = sh.host_name.lock().unwrap().clone();
            let asked = sh.power.lock().unwrap().not_locked(&host);
            if let Some((question, chosen)) = asked {
                power(hwnd, Some(question), chosen);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PLACEMENT_TIMER => {
            let _ = KillTimer(Some(hwnd), PLACEMENT_TIMER);
            remember_placement();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TEST_ACTION_TIMER => {
            match STATE.with(|s| s.borrow_mut().test_actions.pop()) {
                Some(step) => {
                    crate::viewer_log!("test action: {step:?}");
                    match step {
                        TestStep::Action(a) => do_action(hwnd, a),
                        TestStep::Menu(c) => run_menu_cmd(hwnd, c),
                        TestStep::Bar => cbar::reveal(hwnd),
                    }
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TEST_ACTION_TIMER);
                }
            }
            LRESULT(0)
        }
        WM_APP_CONNECT => {
            if paused_idle() {
                set_paused(false);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => {
            // A left click in the client area of an inactive window: it only activates (doesn't
            // Connect). Sent before that click's WM_LBUTTONDOWN.
            let left_in_client = (lparam.0 & 0xFFFF) as u32 == HTCLIENT && ((lparam.0 >> 16) & 0xFFFF) as u32 == WM_LBUTTONDOWN;
            STATE.with(|s| s.borrow_mut().activation_click = left_in_client);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_APP_HOTKEY => {
            if let Some(a) = Action::from_u8(wparam.0 as u8) {
                do_action(hwnd, a);
            }
            LRESULT(0)
        }
        WM_APP_PAIR => {
            if let Some(req) = super::uimsg::take::<PairRequest>(hwnd, WM_APP_PAIR) {
                show_pairing(req);
            }
            LRESULT(0)
        }
        WM_APP_TRAY if (lparam.0 & 0xFFFF) as u32 == windows::Win32::UI::Shell::NIN_BALLOONUSERCLICK => {
            if STATE.with(|s| s.borrow().balloon_shows_files) {
                files::open_folder();
            }
            LRESULT(0)
        }
        WM_APP_TRAY => {
            // Separate statements: a store guard taken inside the struct literal would live until
            // the end of it, and inbound_pairing_minutes() locks the store too (std Mutex isn't
            // reentrant: the UI thread would deadlock).
            let (paired, connections) = {
                let store = ui().store.lock().unwrap();
                let paired = store.config.pin_entry(&ui().shared.pin_target, ui().shared.pin_fallback.as_deref()).map(|(_, p)| p.name.clone());
                (paired, crate::connections::quick_list(&store.config, 10))
            };
            let allow_pairing = inbound_pairing_minutes();
            let st = tray::MenuState {
                host_type: host_type(),
                audio: ui().audio.as_ref().map(|a| a.muted()),
                paused: ui().shared.paused.load(Ordering::Relaxed),
                connected: connected(),
                hud_on: STATE.with(|s| s.borrow().hud_on),
                paired,
                files: files::enabled().then(files::busy),
                host_receives_files: host_receives_files(),
                allow_pairing: allow_pairing.filter(|_| super::managed::local_pairing_allowed()),
                connections,
                org: super::managed::agent().map(|a| tray::OrgState {
                    line: a.status_line(),
                    signed_in: a.signed_in().is_some(),
                    session: super::managed::active().map(|s| s.host_name),
                }),
            };
            tray::on_notify(hwnd, lparam, &st);
            LRESULT(0)
        }
        WM_COMMAND if lparam.0 == 0 => {
            let id = (wparam.0 & 0xFFFF) as u16;
            if let Some(c @ (Cmd::SendFiles | Cmd::SendFolder)) = Cmd::from_id(u32::from(id)) {
                run_menu_cmd(hwnd, c);
                return LRESULT(0);
            }
            match tray::MenuCmd::from_id(id) {
                Some(tray::MenuCmd::Connect) => set_paused(false),
                Some(tray::MenuCmd::Disconnect) => set_paused(true),
                Some(tray::MenuCmd::Reconnect) => do_action(hwnd, Action::Reconnect),
                Some(tray::MenuCmd::ToggleHud) => do_action(hwnd, Action::ToggleHud),
                Some(tray::MenuCmd::Settings) => super::settings::show(hwnd),
                Some(tray::MenuCmd::ToggleMute) => toggle_mute(),
                Some(tray::MenuCmd::ForgetHost) => forget_host(hwnd),
                Some(tray::MenuCmd::CancelFiles) => do_action(hwnd, Action::CancelFiles),
                Some(tray::MenuCmd::OpenDownloads) => files::open_folder(),
                Some(tray::MenuCmd::Quit) => {
                    let _ = DestroyWindow(hwnd);
                }
                Some(tray::MenuCmd::SetUp) => set_up(hwnd),
                Some(tray::MenuCmd::HostSetup) => open_app(hwnd, true),
                Some(tray::MenuCmd::AllowPairing) => allow_inbound_pairing(true),
                Some(tray::MenuCmd::Connections) => manage_connections(hwnd),
                Some(tray::MenuCmd::OrgSignIn) => super::managed::sign_in(hwnd),
                Some(tray::MenuCmd::OrgSignOut) => super::managed::sign_out(hwnd),
                None => {
                    if let Some(id) = tray::connection_for_id(id) {
                        super::connections::switch_to(hwnd, &id);
                    } else {
                        return DefWindowProcW(hwnd, msg, wparam, lparam);
                    }
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            views::send(hwnd, RenderCmd::Redraw);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            mouse_move(hwnd, lparam);
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            button(hwnd, lparam, protocol::MOUSE_LEFT, true);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            button(hwnd, lparam, protocol::MOUSE_LEFT, false);
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            button(hwnd, lparam, protocol::MOUSE_RIGHT, true);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            button(hwnd, lparam, protocol::MOUSE_RIGHT, false);
            LRESULT(0)
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
            button(hwnd, lparam, protocol::MOUSE_MIDDLE, true);
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            button(hwnd, lparam, protocol::MOUSE_MIDDLE, false);
            LRESULT(0)
        }
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
            let x = ((wparam.0 >> 16) & 0xFFFF) as u16;
            let b = if x == XBUTTON1 { protocol::MOUSE_BACK } else { protocol::MOUSE_FORWARD };
            button(hwnd, lparam, b, msg != WM_XBUTTONUP);
            LRESULT(1)
        }
        WM_CAPTURECHANGED => {
            // A drag can lose capture without losing keyboard focus. Release only
            // the mouse, unless another window of this session took over the drag.
            if !views::is_one(HWND(lparam.0 as *mut _)) {
                let held = STATE.with(|s| std::mem::take(&mut s.borrow_mut().buttons_down));
                for msg in input::button_releases(held) {
                    send(msg);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL if MENU_OPEN.load(Ordering::Relaxed) => LRESULT(0),
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // Wheel coordinates are screen pixels at event time. The live cursor may
            // already be over a different pane (or the bar) by the time we get here.
            if !pointer_locked() {
                let (x, y) = lparam_xy(lparam);
                let mut p = POINT { x, y };
                if ScreenToClient(hwnd, &mut p).as_bool() {
                    let dragging = STATE.with(|s| s.borrow().buttons_down != 0);
                    if !dragging && cbar::hit(hwnd, p.x, p.y) {
                        return LRESULT(0);
                    }
                    // Windows can route the wheel to the focused window even with the
                    // pointer outside it. Leave the host pointer alone in that case.
                    let (w, h) = client_size(hwnd);
                    if dragging || ((p.x as u32) < w && (p.y as u32) < h) {
                        send_move(hwnd, p.x, p.y, dragging);
                    }
                }
            }
            // Positive = wheel rotated away from the user (scroll up) / tilted right (scroll right).
            // Sub-notch deltas come from touchpads and high-resolution wheels (§3.6 Scroll).
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            let touchpad = wheel_from_touchpad();
            let natural = ui().natural_scrolling.load(Ordering::Relaxed);
            let scroll_msg = host_has(protocol::INPUT_CAPS_SCROLL);
            let m = STATE.with(|s| s.borrow_mut().wheel.message(delta, msg == WM_MOUSEHWHEEL, touchpad, natural, scroll_msg, now_us()));
            send(m);
            LRESULT(0)
        }
        WM_INPUT => {
            on_raw_input(hwnd, lparam);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                SetCursor(client_cursor(hwnd, pt));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE {
                set_focus_state(hwnd, true);
            } else {
                focus_lost(hwnd, HWND(lparam.0 as *mut _));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_KILLFOCUS => {
            focus_lost(hwnd, HWND(wparam.0 as *mut _));
            LRESULT(0)
        }
        WM_SETFOCUS => {
            set_focus_state(hwnd, true);
            LRESULT(0)
        }
        // Fallback keyboard path (only reached if the LL hook isn't installed).
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let sc = hid::scancode_from_lparam(lparam.0);
            if handle_key(hwnd, wparam.0 as u32, (sc & 0xFF) as u32, sc & hid::EXT != 0, down) {
                // The hook would have consumed this key: it is gone (Windows removed it). (In a
                // view-only session the hook lets keys through on purpose.)
                if down && !MENU_OPEN.load(Ordering::Relaxed) && super::managed::keyboard_control() {
                    reinstall_hook("a key it should have taken reached the window");
                }
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_SYSCHAR | WM_CHAR => LRESULT(0),
        // Alt alone must not enter menu mode (it's Option on the Mac); Alt+Space (keyboard
        // released) opens the system menu as usual.
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU && lparam.0 != 0x20 => LRESULT(0),
        WM_ENTERMENULOOP => {
            MENU_OPEN.store(true, Ordering::Relaxed);
            look_at_pads();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_EXITMENULOOP => {
            MENU_OPEN.store(false, Ordering::Relaxed);
            look_at_pads();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SYSCOMMAND if Cmd::from_id((wparam.0 & 0xFFF0) as u32).is_some() => {
            run_menu_cmd(hwnd, Cmd::from_id((wparam.0 & 0xFFF0) as u32).unwrap());
            LRESULT(0)
        }
        WM_INITMENU => {
            // The system menu is about to open: refresh the Glide items' check marks.
            menu::refresh_system_menu(hwnd, &system_items(hwnd));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == cbar::BAR_TIMER => {
            cbar::on_timer(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TITLE_TIMER => {
            update_titles();
            look_at_pads();
            views::shown().into_iter().for_each(|h| check_pace(h, monitor_rate(h)));
            use crate::ipc::SessionState;
            super::session_link::report(if connected() {
                SessionState::Connected
            } else if is_paused() {
                SessionState::Paused
            } else {
                SessionState::Connecting
            });
            LRESULT(0)
        }
        WM_TIMER if clipboard::is_timer(wparam.0) => {
            clipboard::on_timer(hwnd, wparam.0);
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            clipboard::on_clipboard_update(hwnd);
            LRESULT(0)
        }
        clipboard::WM_APP_CLIPBOARD => {
            clipboard::on_app_clipboard(hwnd);
            LRESULT(0)
        }
        clipboard::WM_APP_LOOK => {
            clipboard::on_look();
            LRESULT(0)
        }
        WM_DROPFILES => {
            if let Some(t) = files::on_drop(windows::Win32::UI::Shell::HDROP(wparam.0 as *mut _)) {
                toast(t);
            }
            LRESULT(0)
        }
        seckey::WM_APP_SECKEY => {
            use crate::seckey::driver::Notice;
            for n in super::uimsg::take::<Vec<Notice>>(hwnd, seckey::WM_APP_SECKEY).unwrap_or_default() {
                match n {
                    Notice::Toast(t) => {
                        crate::viewer_log!("security keys: {t}");
                        toast(t);
                    }
                    Notice::Changed => {
                        // The key indicator (SECURITY_KEYS.md §7.2 requirement 6).
                        show_marks();
                    }
                }
            }
            LRESULT(0)
        }
        usb::WM_APP_USB => {
            for n in super::uimsg::take::<Vec<usb::Notice>>(hwnd, usb::WM_APP_USB).unwrap_or_default() {
                match n {
                    usb::Notice::Toast(t) => toast(t),
                    usb::Notice::Changed => show_marks(),
                }
            }
            LRESULT(0)
        }
        files::WM_APP_FILES => {
            let tray = STATE.with(|s| s.borrow().tray.clone());
            for n in files::take_notices() {
                crate::viewer_log!("files: {}", n.log);
                toast(n.toast);
                if let (Some((title, body)), Some(t)) = (n.balloon, &tray) {
                    STATE.with(|s| s.borrow_mut().balloon_shows_files = title.starts_with("Received"));
                    t.notify(&title, &body);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == EXIT_TIMER => {
            if crate::util::test_hook("GLIDE_DUMP_MENU").as_deref() == Some("1") {
                // Test hook: the menu as text (session 0 can't show real menus).
                let st = menu_state(hwnd, false);
                crate::viewer_log!("context menu:\n{}", menu_model::to_text(&menu_model::build(&st)));
                crate::viewer_log!("system menu additions:\n{}", menu_model::to_text(&menu_model::system_items(&st)));
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(r) = (lparam.0 as *const RECT).as_ref() {
                let to = views::at_new_scale(hwnd, config::Rect { l: r.left, t: r.top, r: r.right, b: r.bottom });
                let _ = SetWindowPos(hwnd, None, to.l, to.t, to.w(), to.h(), SWP_NOZORDER | SWP_NOACTIVATE);
            }
            cbar::dpi_changed(hwnd);
            schedule_view_check(hwnd);
            LRESULT(0)
        }
        WM_APP_CURSOR => {
            apply_cursor();
            LRESULT(0)
        }
        WM_APP_CLOSED => {
            update_titles();
            LRESULT(0)
        }
        WM_APP_DISCONNECTED => {
            // No stuck keys/buttons: drop all local held state (the host side is gone anyway).
            ui().shared.input_caps.store(0, Ordering::Relaxed);
            if let Some(h) = STATE.with(|s| s.borrow().relative) {
                set_relative(h, false);
            }
            release_all();
            refresh_bar_labels();
            apply_cursor();
            update_titles();
            LRESULT(0)
        }
        WM_APP_DISPLAYS => {
            // Not yet (or no longer) connected: WM_APP_CONNECTED sets it, or "— disconnected" stays.
            if connected() {
                refresh_bar_labels();
            }
            LRESULT(0)
        }
        WM_APP_MICROPHONE => {
            views::all().into_iter().for_each(show_microphone);
            if let Some(Some(text)) = super::uimsg::take::<Option<String>>(hwnd, WM_APP_MICROPHONE) {
                toast(text);
            }
            LRESULT(0)
        }
        WM_APP_PANES => {
            views::follow(&ui().shared);
            LRESULT(0)
        }
        WM_APP_FAILED => {
            let why = super::uimsg::take::<String>(hwnd, WM_APP_FAILED).unwrap_or_default();
            crate::viewer_log!("a display's window can't show its picture: {why}");
            if !end_window(hwnd) {
                end_session();
            } else {
                toast("A display’s window couldn’t be opened");
            }
            LRESULT(0)
        }
        // Only the display it shows, unless it is the last one.
        WM_CLOSE => {
            if !end_window(hwnd) {
                end_session();
            }
            LRESULT(0)
        }
        WM_APP_END => {
            end_session();
            LRESULT(0)
        }
        WM_APP_FOCUS => {
            come_forward(views::visible(hwnd));
            LRESULT(0)
        }
        WM_APP_PICK => {
            // Still waiting for a choice (not connected from the window in the meantime).
            if paused_idle() {
                manage_connections(views::visible(hwnd));
            }
            LRESULT(0)
        }
        WM_APP_CONFIG_WARNING => {
            if let Some(message) = super::uimsg::take::<String>(hwnd, WM_APP_CONFIG_WARNING) {
                prompt::say(Some(views::visible(hwnd)), Mark::Attention, "A setting needs your attention", &message);
            }
            LRESULT(0)
        }
        WM_APP_CONNECTED => {
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.keys.reset();
                s.sent_locks = None;
            });
            views::each(|v| (v.last_move, v.stats_last) = (None, None));
            // InputCaps may have arrived before the connection was published (WM_APP_INPUTCAPS then
            // found nothing to send on).
            sync_locks(false);
            // The hello carried the view at connect time; re-check in case the window moved since.
            views::all().into_iter().for_each(check_view);
            apply_cursor();
            update_titles();
            refresh_bar_labels();
            let host = ui().shared.host_name.lock().unwrap().clone();
            let paired = ui().shared.just_paired.lock().unwrap().take();
            let known = ui().shared.just_known.lock().unwrap().take();
            match (paired, ui().shared.just_pinned.lock().unwrap().take()) {
                (Some(fp), _) => toast(format!("Paired with {host} (key {fp}) — connected")),
                (None, Some(note)) => toast(format!("Connected to {host} · {note}")),
                (None, None) => toast(known.unwrap_or_else(|| format!("Connected to {host}"))),
            }
            LRESULT(0)
        }
        WM_DESTROY if hwnd != views::main() => LRESULT(0),
        WM_DESTROY => {
            views::hide_all();
            set_focus_state(hwnd, false);
            remember_placement();
            if let Some(t) = STATE.with(|s| s.borrow_mut().tray.take()) {
                t.remove();
            }
            clipboard::shutdown(hwnd);
            super::uimsg::discard(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m == tray::taskbar_created_msg() => {
            // Explorer restarted: re-add the tray icon.
            if let Some(t) = STATE.with(|s| s.borrow().tray.clone()) {
                t.add();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

const CLASS: PCWSTR = w!("GlideViewer");

/// Another window of the session, at an outer rect.
pub(super) fn create_window(title: &str, at: config::Rect) -> Result<HWND, String> {
    create_window_at(title, (at.l, at.t, at.w(), at.h()))
}

fn create_window_at(title: &str, (x, y, w, h): (i32, i32, i32, i32)) -> Result<HWND, String> {
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, PCWSTR(title.as_ptr()), WS_OVERLAPPEDWINDOW, x, y, w, h, None, None, Some(HINSTANCE(hinst.0)), None)
            .map_err(|e| format!("CreateWindowExW: {e}"))
    }
}

/// Initial window client size: the video at 1:1 if it fits in ~90% of the work area,
/// otherwise aspect-fit into it.
fn initial_client_size(vw: u32, vh: u32) -> (i32, i32) {
    unsafe {
        let mut wa = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let aw = ((wa.right - wa.left) as f32 * 0.9) as u32;
        let ah = ((wa.bottom - wa.top) as f32 * 0.9) as u32;
        if vw <= aw && vh <= ah {
            (vw as i32, vh as i32)
        } else {
            let (_, _, w, h) = letterbox(aw.max(320), ah.max(240), vw.max(1), vh.max(1));
            (w, h)
        }
    }
}

/// All windows go, and with them the session. The main one's end ends the message loop.
pub(super) fn end_session() {
    let _ = unsafe { DestroyWindow(views::main()) };
}

/// The user closes one window, or it can't show anything. False = it was the last one.
fn end_window(hwnd: HWND) -> bool {
    let sh = &ui().shared;
    // While its stream is still there to say so.
    let_go(hwnd);
    let more = views::source(hwnd).is_some_and(|s| sh.panes(|p| p.close(&s.pane)));
    if more {
        views::follow(sh);
    }
    more
}

pub(super) fn post(hwnd_raw: isize, m: u32) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), m, WPARAM(0), LPARAM(0));
    }
}

/// Make the session thread drop what it is doing (a LAN connection, dialing, listening) so a
/// managed session can start (`managed::start`).
pub(super) fn begin_managed() {
    let sh = &ui().shared;
    use_all_again();
    sh.abort_accept.store(true, Ordering::Relaxed);
    if let Some(s) = sh.sender.lock().unwrap().clone() {
        sh.reconnect.store(true, Ordering::Relaxed);
        close_connection(s, LocalClose::ManagedSession, None);
    }
    sh.wake_session();
}

/// Runs one managed (relayed) session on the bridge's loopback stream: the handshake with the host
/// key Glide Cloud named pinned for `relay:<session_id>` (memory only, no pairing), the session's
/// permissions enforced on both directions, then the normal session. Returns true on quit.
fn run_managed(ms: crate::cloud::viewer::ManagedSession, s: &Session) -> bool {
    let (connector, shared) = (&s.connector, &s.shared);
    let crate::cloud::viewer::ManagedSession { stream, session_id, host_key, host_name, permissions, bridge } = ms;
    set_status(s, Some(format!("Connecting to {host_name} through Glide Cloud…")));
    let auth = Auth {
        kind: crate::net::SessionKind::Managed,
        identity: connector.identity.clone(),
        name: hello_name(&connector.hello),
        target: crate::cloud::relay_target(&session_id),
        pinned: Some(host_key),
        known: Default::default(),
        request_pairing: false,
        pairing: s.platform.pairing(),
        inbound_pairing: Arc::new(|| false),
    };
    let hello = match hello_for(s) {
        ClientMsg::ClientHello { version, codec_caps, view_w, view_h, mode, max_fps, client_name } => {
            // Clipboard privacy (bit 16) is dropped with clipboard (bit 8) in filter_caps.
            // Security keys stay off in Glide Cloud sessions until the `session.security_key`
            // audit events exist (SECURITY_KEYS.md §7.4): no bit 17, so nothing is forwarded.
            // USB redirection likewise (no bit 18 until the grant and audit events exist).
            let codec_caps = permissions.filter_caps(codec_caps) & !protocol::CAP_SECURITY_KEYS & !protocol::CAP_USB;
            ClientMsg::ClientHello { version, codec_caps, view_w, view_h, mode, max_fps, client_name }
        }
        other => other,
    };
    let started = std::time::Instant::now();
    let mut conn = match Connection::from_stream(stream, &auth, &hello) {
        Ok(c) => c,
        Err(e) => {
            crate::viewer_log!("{}: managed handshake failed after {} ms: {}", shared.log_id, started.elapsed().as_millis(), e.log_reason());
            bridge.close();
            let reason = bridge.close_reason().filter(|(c, _)| *c >= 4000).map(|(c, _)| crate::cloud::api::close::describe(c).to_string());
            let text = reason.unwrap_or_else(|| e.user_message(&host_name));
            if let Some(a) = super::managed::agent() {
                a.audit.client_error(Some(&session_id), "handshake", &e.log_reason());
            }
            super::managed::ended(&session_id, false);
            super::managed::set_note(format!("Couldn't connect to {host_name}: {text}"));
            return false;
        }
    };
    conn.restrict(permissions);
    crate::viewer_log!("{}: managed session: {}", shared.log_id, permissions_line(permissions));
    super::managed::set_active(Some(super::managed::Active { session_id: session_id.clone(), host_name: host_name.clone(), permissions }));
    // The dialog names the computer as Glide Cloud does, not as the host calls itself.
    let sk = SkSetup { usable: sk_usable(s, &hello, Some(&permissions)), usb: usb_usable(s, &hello, Some(&permissions)), host_label: host_name.clone() };
    let hevc = found().hevc;
    let reason = run_connection(s, conn, sk);
    // `active` stays set until `managed::ended` below takes it: a quit meanwhile still finds the
    // session and reports its end (managed::shutdown).
    bridge.close();
    bridge.join();
    if let Some((c, _)) = bridge.close_reason().filter(|(c, _)| *c >= 4000) {
        crate::viewer_log!("{}: the relay closed the managed session: {} ({c})", shared.log_id, crate::cloud::api::close::describe(c));
    }
    let by_user = shared.paused.load(Ordering::Relaxed) || shared.reconnect.swap(false, Ordering::Relaxed) || super::managed::busy() || reason.is_none();
    super::managed::ended(&session_id, by_user);
    match reason {
        None => true,
        Some(r) => {
            let why = match bridge.close_reason() {
                Some((c, _)) if c >= 4000 => crate::cloud::api::close::describe(c).to_string(),
                _ if found().hevc != hevc => "this PC couldn’t show that kind of video; connect again, and Glide uses another".into(),
                _ if by_user => "you ended it".into(),
                _ => short_error(&r),
            };
            if !super::managed::busy() {
                super::managed::set_note(format!("The session with {host_name} ended ({why})."));
            }
            false
        }
    }
}

/// What a managed session allows, from the viewer's side (log line).
fn permissions_line(p: crate::cloud::Permissions) -> String {
    let p = p.effective();
    format!("control {}, clipboard {}, files {}, audio {}", p.control, p.clipboard.name(), p.files.name(), p.audio)
}

/// The session's way to this window and to Windows.
struct Win {
    hwnd: isize,
    pairing: Arc<GuiPairing>,
}

impl Platform for Win {
    fn post(&self, e: Event) {
        let m = match e {
            Event::Title => WM_APP_CLOSED,
            Event::Connected => WM_APP_CONNECTED,
            Event::Disconnected => WM_APP_DISCONNECTED,
            Event::Cursor => WM_APP_CURSOR,
            Event::InputCaps => WM_APP_INPUTCAPS,
            Event::TextMissing => WM_APP_TEXTMISSING,
            Event::Displays => WM_APP_DISPLAYS,
            Event::Panes => WM_APP_PANES,
            Event::HostScreen => WM_APP_HOST_SCREEN,
            Event::NotLocked => WM_APP_NOT_LOCKED,
            // Read when it is needed.
            Event::HostType => return,
            Event::PairingNotSaved(text) => {
                let _ = super::uimsg::post(self.hwnd, WM_APP_CONFIG_WARNING, text);
                return;
            }
        };
        post(self.hwnd, m);
    }

    fn store(&self) -> &Mutex<Store> {
        &ui().store
    }

    fn pairing(&self) -> Arc<dyn PairingUi> {
        self.pairing.clone()
    }

    fn codec_caps(&self, caps: u32) -> u32 {
        caps & !(protocol::CAP_HEVC_420 | protocol::CAP_HEVC_444) | found().caps()
    }

    fn keyboard_caps(&self) -> u32 {
        keyboard_caps(HWND(self.hwnd as *mut _))
    }

    fn clipboard_on(&self) -> bool {
        clipboard::for_hello(clipboard::is_active())
    }

    fn sound(&self) -> Option<Arc<dyn Sound>> {
        ui().audio.clone().map(|a| a as Arc<dyn Sound>)
    }

    fn microphone(&self) -> Option<Arc<Microphone>> {
        ui().microphone.clone()
    }

    fn connected(&self, conn: &Connection, sk: SkSetup) -> Arc<dyn Extras> {
        let usb = usb::connected(conn.sender.clone(), sk.usb, sk.host_label.clone(), conn.host_key.to_vec(), self.hwnd, ui().shared.at_work());
        let seckey = seckey::connected(conn.sender.clone(), sk.usable, sk.host_label, self.hwnd, ui().shared.at_work());
        ui().pads.iter().for_each(|p| p.connected());
        Arc::new(WinExtras { sender: conn.sender.clone(), host_key: conn.host_key, usb, seckey })
    }

    /// The DisableUSBRedirection policy turns it off whatever Settings say.
    fn usb_allowed(&self) -> bool {
        !usb::policy().disabled
    }

    fn lan_allowed(&self) -> bool {
        super::managed::lan_allowed()
    }

    fn elsewhere_allowed(&self) -> bool {
        !super::managed::managed()
    }

    fn pairing_allowed(&self) -> bool {
        super::managed::local_pairing_allowed()
    }

    fn idle_line(&self) -> String {
        super::managed::idle_line()
    }

    fn take_managed(&self) -> Option<ManagedRun> {
        let ms = super::managed::take_pending()?;
        Some(Box::new(move |s| run_managed(ms, s)))
    }

    fn managed_status(&self) -> Option<String> {
        super::managed::status()
    }

    fn managed_active(&self) -> bool {
        super::managed::active().is_some()
    }
    fn left(&self) {
        files::left();
    }
}

/// Clipboard, files, security keys and USB devices of one connection.
struct WinExtras {
    sender: Sender,
    host_key: [u8; 32],
    usb: Option<Arc<usb::Link>>,
    seckey: Option<Arc<seckey::Link>>,
}

impl Extras for WinExtras {
    fn incoming(&self, m: HostMsg) {
        match m {
            HostMsg::ClipboardCaps { formats, max_bytes } => clipboard::enable(self.sender.clone(), formats, max_bytes),
            HostMsg::Clipboard(c) => clipboard::incoming(c, protocol::ClipboardPrivacy::Ordinary),
            HostMsg::ClipboardWithPrivacy(c, privacy) => clipboard::incoming(c, privacy),
            HostMsg::File(m) => files::incoming(m),
            HostMsg::Pad(m) => ui().pads.iter().for_each(|p| p.host(m)),
            // Ignored unless this connection negotiated them (bit 17, §7.7).
            HostMsg::Sk(m) => {
                if let Some(l) = &self.seckey {
                    l.incoming(m);
                }
            }
            // Ignored unless this connection negotiated them (bit 18, §8.6).
            HostMsg::Usb(m) => {
                if let Some(l) = &self.usb {
                    l.incoming(m);
                }
            }
            _ => {}
        }
    }

    fn ready(&self) {
        files::connected(self.sender.clone(), self.host_key);
        ui().pads.iter().for_each(|p| p.ready());
        let shared = &ui().shared;
        if let Some(next) = shared.take_pending_codec() {
            apply_codec_fallback(shared, self.sender.clone(), next);
        }
    }

    fn ended(&self, deliberate: bool) {
        ui().pads.iter().for_each(|p| p.disconnected());
        clipboard::disable();
        files::lost();
        seckey::disconnected();
        usb::disconnected(deliberate);
    }
}

/// The active layout of the viewer window is a proxy for physical geometry. Leave
/// unrecognized layouts unspecified so the host can use its own keyboard settings.
fn keyboard_caps(hwnd: HWND) -> u32 {
    layout_caps(unsafe { GetKeyboardLayout(GetWindowThreadProcessId(hwnd, None)).0 as usize as u16 })
}

fn layout_caps(lang: u16) -> u32 {
    match lang {
        0x0411 => protocol::CAP_KEYBOARD_JIS, // Japanese
        0x0409 => protocol::CAP_KEYBOARD_ANSI, // US
        0x0809 | 0x1809 | 0x0407 | 0x0807 | 0x0c07 | 0x040c | 0x080c | 0x100c |
        0x0406 | 0x040b | 0x0410 | 0x0414 | 0x0416 | 0x0816 | 0x040a | 0x0c0a | 0x041d => protocol::CAP_KEYBOARD_ISO,
        _ => 0,
    }
}

/// `--incoming`: the ClientHello for the handshake the session runs before its window exists
/// (`win::reverse`), as `hello_for` would make it with clipboard sync `clipboard` and this thread's
/// keyboard layout. The next connection uses the window's.
pub fn incoming_hello(template: &ClientMsg, clipboard: bool) -> ClientMsg {
    match template {
        ClientMsg::ClientHello { version, codec_caps, view_w, view_h, mode, max_fps, client_name } => {
            let codec_caps = crate::clipboard::viewer_caps(*codec_caps, clipboard::for_hello(clipboard));
            let layout = unsafe { GetKeyboardLayout(0).0 as usize as u16 };
            ClientMsg::ClientHello {
                version: *version,
                codec_caps: codec_caps | layout_caps(layout),
                view_w: *view_w,
                view_h: *view_h,
                mode: *mode,
                max_fps: *max_fps,
                client_name: client_name.clone(),
            }
        }
        other => other.clone(),
    }
}

pub fn run(connector: Connector, opts: Options) -> Result<(), String> {
    let _ = VIEWER_FINGERPRINT.set(connector.identity.fingerprint());
    super::set_dpi_awareness();
    unsafe {
        // The UI thread is an STA: the file dialog and shell calls expect one. (Media Foundation
        // runs on the render and probe threads, in the MTA.) Never OleUninitialize'd, on purpose:
        // COM stays up for the life of the process and the OS tears it down at exit.
        if let Err(e) = windows::Win32::System::Ole::OleInitialize(None) {
            crate::viewer_log!("warning: OleInitialize: {e}");
        }
    }
    let shared = Arc::new(Shared::new(
        &connector,
        Start {
            host_label: opts.host_label.clone(),
            connect_label: opts.connect_label.clone(),
            mode: opts.mode,
            paused: opts.start_paused,
            view_override: std::env::var("GLIDE_VIEW").ok().and_then(|v| {
                let (w, h) = v.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?))
            }),
        },
    ));
    let audio = opts.audio.then(|| Arc::new(Audio::start()));
    let tell = |text| {
        super::uimsg::post(ui().microphone_tells.load(Ordering::Relaxed), WM_APP_MICROPHONE, text);
    };
    let microphone = Microphone::start(super::microphone::open(), Here::new(Box::new(crate::host::win::desktop::lock)), Box::new(tell)).inspect_err(|e| crate::viewer_log!("no microphone: {e}")).ok().map(Arc::new);
    let (render_tx, render_rx) = RenderQueue::channel();
    let latency_test = opts.latency_test || std::env::var("GLIDE_LATENCY_TEST").is_ok_and(|v| v == "1");
    // The latency test lives in the HUD.
    let hud_on = opts.store.config.hud || latency_test;
    let opts_audio_muted = opts.audio_muted;
    let opts_bar_pinned = opts.store.config.bar_pinned;
    let opts_clipboard = opts.clipboard;
    let opts_pick = opts.pick_connection;
    let session = opts.session.clone();
    let _ = SESSION.set(session.clone());
    let restore = {
        let ms = placement::monitors();
        config::choose_placement(&opts.store.config, &ms, placement::cursor_monitor_index(&ms))
    };
    // Started at sign-in without connecting: the remembered monitor and size, but never
    // fullscreen or maximized over the desktop someone just signed in to.
    let mut placement_hold = false;
    let restore = restore.map(|mut p| {
        if opts.start_paused && (p.fullscreen || p.maximized) {
            p.fullscreen = false;
            p.maximized = false;
            placement_hold = true;
        }
        p
    });
    let pads = super::pads::source().inspect_err(|e| crate::viewer_log!("no game controllers: {e}")).ok().map(|(wake, source)| {
        let to = shared.clone();
        // Not before `UI` is set: the host has to say something first.
        let note = |t: &str| if UI.get().is_some() { toast(t) };
        pads::start(opts.store.config.controllers, wake, source, move |m| to.send(m), note)
    });
    let _ = UI.set(UiCtx {
        pads,
        ctrl_as_cmd: AtomicBool::new(opts.ctrl_as_cmd),
        natural_scrolling: AtomicBool::new(opts.store.config.natural_scrolling),
        front_tx: Mutex::new(render_tx.clone()),
        shared: shared.clone(),
        store: Mutex::new(opts.store),
        audio: audio.clone(),
        found: Mutex::new(opts.found),
        microphone,
        microphone_tells: AtomicIsize::new(0),
    });
    start_input_thread(shared.clone(), || unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    });
    if latency_test {
        set_latency_test(true);
    }
    shared.hud_on.store(hud_on, Ordering::Relaxed);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.hud_on = hud_on;
        s.placement_hold = placement_hold;
        // GLIDE_TEST_ACTIONS=hud,mode,... (test hook): run these actions one per tick.
        s.test_actions = crate::util::test_hook("GLIDE_TEST_ACTIONS")
            .map(|v| v.split(',').filter_map(TestStep::parse).rev().collect())
            .unwrap_or_default();
    });

    // --- window (shown immediately, before any connection)
    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(hinst.0),
            hCursor: HCURSOR::default(), // we set it per WM_SETCURSOR
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: CLASS,
            hIcon: prompt::app_icon(GetSystemMetrics(SM_CXICON))
                .or_else(|| LoadIconW(None, IDI_APPLICATION).ok())
                .unwrap_or_default(),
            hIconSm: prompt::app_icon(GetSystemMetrics(SM_CXSMICON)).unwrap_or_default(),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err("RegisterClassExW failed".into());
        }
        // Video size is unknown until the host connects: start at 16:9 within the work area of
        // the monitor under the cursor (the same monitor ClientHello reports).
        let mon = super::cursor_monitor();
        let (cw, ch) = match mon {
            Some(m) => {
                let (aw, ah) = ((m.work.right - m.work.left) as f32 * 0.8, (m.work.bottom - m.work.top) as f32 * 0.8);
                let (_, _, w, h) = letterbox(aw as u32, ah as u32, 16, 9);
                (w.max(320), h.max(180))
            }
            None => initial_client_size(2560, 1440),
        };
        let style = WS_OVERLAPPEDWINDOW;
        let mut rc = RECT { left: 0, top: 0, right: cw, bottom: ch };
        // The frame for the monitor the window opens on (cursor's, or the restored one), not
        // the primary's: on mixed-DPI setups the system DPI made the client area ~20 px off.
        let dpi = {
            use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
            use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
            let mut pt = POINT::default();
            match &restore {
                Some(p) => pt = POINT { x: p.rect.l + p.rect.w() / 2, y: p.rect.t + p.rect.h() / 2 },
                None => {
                    let _ = GetCursorPos(&mut pt);
                }
            }
            let (mut dx, mut dy) = (0u32, 0u32);
            match GetDpiForMonitor(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut dx, &mut dy) {
                Ok(()) if dx > 0 => dx,
                _ => GetDpiForSystem(),
            }
        };
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), dpi);
        let title = format!("Glide — {}", shared.status.lock().unwrap().as_deref().unwrap_or_default().lines().next().unwrap_or_default());
        // Restore the remembered placement (last monitor) if any, else centered on the cursor monitor.
        let (x, y, w, h) = match &restore {
            Some(p) => (p.rect.l, p.rect.t, p.rect.w(), p.rect.h()),
            None => (
                mon.map_or(CW_USEDEFAULT, |m| m.work.left + ((m.work.right - m.work.left) - (rc.right - rc.left)) / 2),
                mon.map_or(CW_USEDEFAULT, |m| m.work.top + ((m.work.bottom - m.work.top) - (rc.bottom - rc.top)) / 2),
                rc.right - rc.left,
                rc.bottom - rc.top,
            ),
        };
        create_window_at(&title, (x, y, w, h))?
    };
    let hwnd_raw = hwnd.0 as isize;
    let source = Source { shared: shared.clone(), pane: Pane::Main };
    views::add(hwnd, source.clone(), render_tx.clone());
    track_normal_rect(hwnd);
    let show = match &restore {
        Some(p) if p.fullscreen => {
            views::full_screen(true, hwnd);
            if p.maximized {
                // Leaving fullscreen later returns to a maximized window.
                views::with(hwnd, |v| {
                    if let Some(f) = v.fullscreen.as_mut() {
                        f.1.showCmd = SW_SHOWMAXIMIZED.0 as u32;
                    }
                });
            }
            SW_SHOW
        }
        Some(p) if p.maximized => SW_SHOWMAXIMIZED,
        _ => SW_SHOW,
    };
    if let Some(p) = &restore {
        crate::viewer_log!("restored window on monitor {} (fullscreen={}, maximized={})", p.monitor, p.fullscreen, p.maximized);
    }
    if opts_audio_muted {
        if let Some(a) = &audio {
            a.set_muted(true); // run_connection tells the host (AudioEnable false) on connect
        }
    }
    menu::init_dark_mode();
    menu::refresh_system_menu(hwnd, &system_items(hwnd));
    super::ui_window::dark_title(hwnd);
    touch::no_circles(hwnd);
    // Devices Glide shared with usbipd-win and Glide's rule not in effect: say so now, not only
    // when a session starts.
    usb::check_shared(hwnd, true);
    {
        let tx = render_tx.clone();
        cbar::init(hwnd, opts_bar_pinned, "Glide — not connected", Box::new(move |t| {
            tx.send(RenderCmd::Bar(t));
        }));
        cbar::set_fullscreen(hwnd, views::is_fullscreen(hwnd)); // restored that way
        ui().microphone_tells.store(hwnd.0 as isize, Ordering::Relaxed);
    }
    check_view(hwnd); // the monitor's refresh rate and the window's size (again once it is shown)
    clipboard::set_active(hwnd, opts_clipboard);
    clipboard::init(hwnd);
    if let Some(m) = files::init(hwnd, &ui().store.lock().unwrap().config.clone()) {
        toast(m);
    }
    let pairing = Arc::new(GuiPairing { hwnd: hwnd_raw, cancel: Mutex::new(None) });
    if let Some(a) = super::managed::agent() {
        let pairing = pairing.clone();
        // Sign-in, settings or the host list changed: refresh the title (and the status line). LAN
        // mode turned off: stop listening / dialing now, and end a LAN session.
        a.set_on_change(Box::new(move || {
            if !super::managed::local_pairing_allowed() {
                // Pairing turned off (or LAN mode): a code comparison in progress ends now.
                pairing.dismiss();
            }
            if !super::managed::lan_allowed() {
                let sh = &ui().shared;
                sh.abort_accept.store(true, Ordering::Relaxed);
                if super::managed::active().is_none() {
                    if let Some(s) = sh.sender.lock().unwrap().clone() {
                        sh.reconnect.store(true, Ordering::Relaxed);
                        close_connection(s, LocalClose::Policy, None);
                    }
                }
            }
            post(hwnd_raw, WM_APP_CLOSED);
        }));
    }

    let idle = || !connected() && super::managed::active().is_none();
    super::decoders::settle_doubt(idle, |f| *ui().found.lock().unwrap() = f);

    // --- render thread
    let init = client_size(hwnd);
    let rt = std::thread::Builder::new()
        .name("glide-render".into())
        .spawn(move || render_thread(hwnd_raw, render_rx, source, init))
        .map_err(|e| e.to_string())?;

    // Shown before the session starts: the first ClientHello asks for the size of the window as
    // it opens (maximized or fullscreen included), not of the hidden one.
    super::ui_window::show_new(hwnd, show);
    check_view(hwnd);

    // --- session thread (connect/listen, reconnect forever)
    {
        let platform = Arc::new(Win { hwnd: hwnd_raw, pairing });
        let session = Session { connector, shared: shared.clone(), tx: render_tx.clone(), platform };
        std::thread::Builder::new()
            .name("glide-session".into())
            .spawn(move || session_thread(session))
            .map_err(|e| e.to_string())?;
    }

    unsafe {
        let _ = UpdateWindow(hwnd);
        SetTimer(Some(hwnd), TITLE_TIMER, 500, None);
        if STATE.with(|s| !s.borrow().test_actions.is_empty()) {
            let ms = std::env::var("GLIDE_TEST_ACTIONS_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
            SetTimer(Some(hwnd), TEST_ACTION_TIMER, ms, None);
        }
    }
    super::glide_app::msi::on_uninstall(move || post(hwnd_raw, WM_APP_END));
    // A session window of the app has no icon of its own: the app's is the one.
    if let Some(id) = &session {
        super::session_link::start(id.clone(), hwnd_raw, WM_APP_FOCUS, WM_APP_END);
    } else if std::env::var("GLIDE_NO_TRAY").as_deref() != Ok("1") {
        let t = tray::Tray::new(hwnd, WM_APP_TRAY);
        t.add();
        STATE.with(|s| s.borrow_mut().tray = Some(t));
    }
    update_titles();
    if opts_pick {
        // After the window and tray are up, so Connections opens on top of them, modal to the window.
        post(hwnd_raw, WM_APP_PICK);
    }
    // Test hook: GLIDE_EXIT_AFTER=SECONDS closes the window automatically (smoke tests).
    let exit_after = std::env::var("GLIDE_EXIT_AFTER").ok().and_then(|v| v.parse::<f64>().ok());
    if let Some(secs) = exit_after {
        unsafe {
            SetTimer(Some(hwnd), EXIT_TIMER, (secs * 1000.0) as u32, None);
        }
    }

    // --- message loop
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // User closed the window: stop everything (the session thread notices `quit`).
    shared.quit();
    ui().pads.iter().for_each(|p| p.stop());
    render_tx.send(RenderCmd::Quit);
    if let Some(a) = &audio {
        a.shutdown();
    }
    views::end(rt);
    // The process ends right after this. Without waiting, the log lacked how the session ended.
    shared.finish_work(FINISH_LIMIT);
    if shared.latency_test.load(Ordering::Relaxed) {
        if let Some(p) = write_latency_report() {
            crate::viewer_log!("latency report written to {p}");
        }
    }
    if exit_after.is_some() {
        let st = &shared.stats;
        crate::viewer_log!(
            "viewer exit: decoded={} sharp={} rect_frames={} presented={} bytes={} decode_errors={} decoder={:?} status={:?} last_title={:?} mode={} hud={:?}",
            st.decoded.load(Ordering::Relaxed),
            st.sharp.load(Ordering::Relaxed),
            st.rect_frames.load(Ordering::Relaxed),
            st.presented.load(Ordering::Relaxed),
            st.bytes.load(Ordering::Relaxed),
            st.decode_errors.load(Ordering::Relaxed),
            shared.decoder_desc.lock().unwrap(),
            shared.status.lock().unwrap(),
            STATE.with(|s| s.borrow().tip.clone()),
            Mode::from_u8(shared.mode.load(Ordering::Relaxed)).name(),
            STATE.with(|s| s.borrow().last_hud.clone())
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{plan_batch, protocol, BatchItem, FramePlan, RectQueue, Repaint};
    use BatchItem::*;
    use FramePlan::*;

    const KEY: BatchItem = Base { keyframe: true, full: true };
    const FULL_P: BatchItem = Base { keyframe: false, full: true };
    const RECTS: BatchItem = Base { keyframe: false, full: false };

    fn plan(items: &[BatchItem], need_key: bool) -> Vec<FramePlan> {
        let mut out = Vec::new();
        plan_batch(items, need_key, true, true, &mut out);
        out
    }

    #[test]
    fn last_frame_always_drawn() {
        assert_eq!(plan(&[RECTS], false), [Normal]);
        assert_eq!(plan(&[RECTS, RECTS, RECTS], false), [Normal, Normal, Normal]);
        assert_eq!(plan(&[Sharp], false), [Normal]);
    }

    #[test]
    fn full_base_frame_supersedes_earlier_base_frames() {
        assert_eq!(plan(&[RECTS, FULL_P, RECTS], false), [SkipCopy, Normal, Normal]);
        assert_eq!(plan(&[FULL_P, RECTS, KEY], false), [SkipCopy, SkipCopy, Normal]);
    }

    #[test]
    fn sharp_frame_never_supersedes_base_frames() {
        // A failed sharp decode must not lose the base frames' dirty rects.
        assert_eq!(plan(&[RECTS, Sharp], false), [Normal, Normal]);
        assert_eq!(plan(&[FULL_P, Sharp], false), [Normal, Normal]);
    }

    #[test]
    fn superseded_sharp_frames_are_not_decoded() {
        assert_eq!(plan(&[Sharp, Sharp], false), [SkipDecode, Normal]);
        assert_eq!(plan(&[Sharp, FULL_P], false), [SkipDecode, Normal]);
        assert_eq!(plan(&[Sharp, RECTS], false), [Normal, Normal]);
        // No sharp decoder possible: a later sharp frame repaints nothing.
        let mut out = Vec::new();
        plan_batch(&[Sharp, Sharp], false, true, false, &mut out);
        assert_eq!(out, [Normal, Normal]);
    }

    #[test]
    fn frames_before_config_are_not_decoded() {
        assert_eq!(plan(&[RECTS, Sharp, Config, KEY], false), [SkipDecode, SkipDecode, Normal, Normal]);
        assert_eq!(plan(&[FULL_P, Config], false), [SkipDecode, Normal]);
    }

    #[test]
    fn frames_the_decoder_drops_supersede_nothing() {
        // Waiting for a keyframe: the full P-frame is dropped, so the rects frame before it (also
        // dropped by the decoder, but planned normally) isn't counted as repainted.
        assert_eq!(plan(&[RECTS, FULL_P], true), [Normal, Normal]);
        // After a Config only a keyframe is taken.
        assert_eq!(plan(&[Config, FULL_P, RECTS], false), [Normal, Normal, Normal]);
        assert_eq!(plan(&[Config, KEY, RECTS, FULL_P], false), [Normal, SkipCopy, SkipCopy, Normal]);
        // No decoder: nothing repaints.
        let mut out = Vec::new();
        plan_batch(&[RECTS, KEY], false, false, true, &mut out);
        assert_eq!(out, [Normal, Normal]);
    }

    fn r(x: u16) -> protocol::Rect {
        protocol::Rect { x, y: 0, w: 1, h: 1 }
    }

    #[test]
    fn rects_of_the_shown_unit() {
        let mut q = RectQueue::default();
        q.push(10, Some(vec![r(1)]));
        assert_eq!(q.take(Some(10)), (Repaint::Rects(vec![r(1)]), false));
        assert!(q.q.is_empty());
    }

    #[test]
    fn delayed_output_takes_the_union_up_to_its_unit() {
        let mut q = RectQueue::default();
        q.push(10, Some(vec![r(1)]));
        q.push(20, Some(vec![r(2)]));
        q.push(30, Some(vec![r(3)]));
        // Output for 20 arrives after input 30: rects of 10 and 20, 30 stays queued.
        assert_eq!(q.take(Some(20)), (Repaint::Rects(vec![r(1), r(2)]), false));
        assert_eq!(q.take(Some(30)), (Repaint::Rects(vec![r(3)]), false));
    }

    #[test]
    fn a_full_unit_in_the_span_repaints_fully() {
        let mut q = RectQueue::default();
        q.push(10, None);
        q.push(20, Some(vec![]));
        assert_eq!(q.take(Some(20)), (Repaint::Full, false));
        // An empty-rect unit on its own changes nothing.
        q.push(30, Some(vec![]));
        assert_eq!(q.take(Some(30)), (Repaint::Rects(vec![]), false));
    }

    #[test]
    fn restamped_output_repaints_fully_and_says_so() {
        let mut q = RectQueue::default();
        q.push(10, Some(vec![r(1)]));
        assert_eq!(q.take(Some(12345)), (Repaint::Full, true));
        assert!(q.q.is_empty());
        q.push(20, Some(vec![r(2)]));
        assert_eq!(q.take(Some(20)), (Repaint::Rects(vec![r(2)]), false));
    }

    #[test]
    fn unstamped_output_takes_everything_queued() {
        let mut q = RectQueue::default();
        q.push(10, Some(vec![r(1)]));
        q.push(20, Some(vec![r(2)]));
        assert_eq!(q.take(None), (Repaint::Rects(vec![r(1), r(2)]), false));
        assert_eq!(q.take(None), (Repaint::Full, false));
    }

    #[test]
    fn queue_is_bounded() {
        let mut q = RectQueue::default();
        for t in 0..40 {
            q.push(t, Some(vec![]));
        }
        assert_eq!(q.q.len(), RectQueue::MAX);
        // The dropped units' rects are unknown: their outputs repaint fully.
        assert_eq!(q.take(Some(0)), (Repaint::Full, true));
    }
}

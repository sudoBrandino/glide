//! The viewer: Win32 window + message loop (input, cursor, fullscreen) on the UI thread,
//! a render thread that owns D3D11 / the MF decoders / the swap chain, and a session thread
//! that (re)connects or (re)listens, runs one connection at a time (with its own receive
//! thread from `net`) and survives disconnects. Frames go network → render thread over a
//! bounded video queue and are presented as soon as they decode.
//!
//! UX layer: local hotkeys (`hotkeys`), a stats HUD and toasts drawn by the renderer, persisted
//! preferences / per-monitor window placement (`config::Store`), the pairing dialog (`prompt`,
//! security v2: key pinning + a 6-digit code confirmed on both screens), and a tray icon (`tray`).

use super::clipboard;
use super::files;
use super::audio::Audio;
use super::cursor::{create_cursor, destroy_cursor, scale_image, CursorImage};
use super::d3d::Gpu;
use super::decoder::Decoder;
use super::prompt::{Kind, Mark, Middle, Prompt};
use super::render::{FrameStatsEvent, Readback, Renderer};
use super::scanout::ScanoutClock;
use super::{connbar as cbar, menu, placement, prompt, seckey, tray, usb};
use crate::menu_model::{self, Cmd};
use crate::config::{self, Store};
use crate::displays::{self, DisplayState};
use crate::hid;
use crate::hotkeys::{self, Action};
use crate::input::{self, KeyCtx, KeyOutcome, KeyRouter, MediaKey, WheelState};
use crate::blockcode;
use crate::held_picture::{HeldPicture, NOT_LIVE};
use crate::hud;
use crate::identity::Identity;
use crate::latency::Tracker;
use crate::net::{Auth, ClockSync, Closed, ConnectError, Connection, NetEvent, PairPrompt, PairingUi, Sender};
use crate::peers;
use crate::protocol::{self, ClientMsg, HostMsg, HostType, Mode, VideoConfig, FRAME_FLAG_KEYFRAME, FRAME_FLAG_REFRESH, FRAME_FLAG_SHARP};
use crate::render_queue::{DecoderRetry, RenderQueue, RenderReceiver, SharpRetry};
use crate::ui::session::{Bar, Part};
use crate::session_log::{self, Arrival, Decoded, LocalClose, SessionLog, SessionStats};
use crate::util::{letterbox, now_us, present_rect};
use crate::view_size;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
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
    /// This PC decodes HEVC 4:4:4 (sharp/hybrid modes available).
    pub has444: bool,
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

/// How the viewer reaches the host. The session thread retries forever.
pub enum Target {
    /// Reverse connect: listen on 0.0.0.0:port and accept the host's connection.
    Listen(u16),
    /// Dial `host[:port]`, retrying every 2 s.
    Connect(String),
    /// Dial `addr` and listen on 0.0.0.0:`port`, one connection at a time (`both_round`).
    Both { addr: String, port: u16 },
}

pub struct Connector {
    pub target: Target,
    /// This viewer's static key (identity.dpapi).
    pub identity: Identity,
    /// Pin-store key of the target (`config::pin_target`).
    pub pin_target: String,
    /// Pin-store key tried when `pin_target` has none (`config::pin_fallback`).
    pub pin_fallback: Option<String>,
    pub hello: ClientMsg,
    /// Prefer Tailscale addresses before LAN when resolving dial targets.
    pub prefer_tailscale: bool,
    /// `--incoming`: the Mac dialed this PC, the app handed the socket over and the handshake
    /// already succeeded (`win::reverse`); the first round runs this connection.
    pub incoming: Option<(Connection, std::net::IpAddr)>,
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
const TITLE_TIMER: usize = 1;
const EXIT_TIMER: usize = 2;
const VIEW_TIMER: usize = 3;
/// Debounced save of the window placement after moves/resizes.
const PLACEMENT_TIMER: usize = 4;
/// `GLIDE_TEST_ACTIONS` test hook: fires one queued action per tick.
const TEST_ACTION_TIMER: usize = 5;
/// The host's InputCaps arrived (§3.6): send the lock-key state.
const WM_APP_INPUTCAPS: u32 = WM_APP + 0x40;
/// A lock key changed: read and send the new state once Windows has applied it.
const LOCK_TIMER: usize = 0x40;
/// While focused: notice the secure desktop (Ctrl+Alt+Del, UAC) taking the keyboard mid-chord.
const DESKTOP_TIMER: usize = 0x41;
const DESKTOP_TICK_MS: u32 = 500;
/// A DESKTOP_TIMER gap this long: the UI thread stalled past `LowLevelHooksTimeout` (≤ 1 s).
const UI_STALL: Duration = Duration::from_millis(1000);

enum RenderCmd {
    Frame { frame_id: u32, arrival: Arrival, data: Vec<u8>, keyframe: bool, sharp: bool, rects: Option<Vec<protocol::Rect>> },
    /// `restart`: the stream restarts within the connection, so the last picture may stay up until
    /// the new stream's first frame (`HeldPicture`). False for a connection's first config.
    Config { cfg: VideoConfig, restart: bool },
    /// Another display is streamed now: a picture held from before isn't what the host shows.
    DropHeldPicture,
    SharpConfig(VideoConfig),
    /// Status overlay text (None = connected, no overlay). Some dims the canvas.
    Status(Option<String>),
    /// Stats HUD lines (None = hidden).
    Hud(Option<Vec<String>>),
    /// Brief hotkey feedback, fades out by itself.
    Toast(String),
    /// Connection bar (None = hidden).
    Bar(Option<Bar>),
    Resize(u32, u32),
    Redraw,
    Quit,
}

/// Largest cursor side accepted from the host (the Mac host never sends more, §3).
const CURSOR_MAX_SIDE: u16 = 256;
/// Cursor cache bounds: far above any real session, low enough that a hostile host can't
/// exhaust memory with an endless stream of new shape ids.
const CURSOR_CACHE_SHAPES: usize = 1024;
const CURSOR_CACHE_BYTES: usize = 64 << 20;

#[derive(Default)]
struct CursorState {
    shapes: HashMap<u32, CursorImage>,
    current: Option<u32>,
    visible: bool,
}

#[derive(Default)]
struct Stats {
    udp_video: AtomicBool,
    decoded: AtomicU64,
    presented: AtomicU64,
    bytes: AtomicU64,
    decode_us_total: AtomicU64,
    decode_errors: AtomicU64,
    sharp: AtomicU64,
    rect_frames: AtomicU64,
    /// 1 if the most recent canvas update came from the sharp (4:4:4) layer.
    showing_sharp: AtomicU64,
    /// For the log's summary lines.
    session: SessionStats,
}

struct Shared {
    host_name: Mutex<String>,
    /// Current stream mode (`Mode as u8`); changed by Ctrl+Alt+Shift+M, used for (re)connects.
    mode: AtomicU8,
    has444: bool,
    /// Ask the host to pair again even though a key is pinned (it said it doesn't know us).
    repair: AtomicBool,
    /// Ctrl+Alt+Shift+D: the current connection was dropped on purpose; reconnect immediately.
    reconnect: AtomicBool,
    /// Why this PC closed the current connection (`close_connection`), for the log.
    local_close: Mutex<Option<LocalClose>>,
    /// Tray "Disconnect" (or started at sign-in): stay disconnected (and stop listening) until
    /// "Connect".
    paused: AtomicBool,
    /// Started paused: the inbound pairing window opens on the first Connect instead of at startup.
    open_pairing_on_connect: AtomicBool,
    /// The Mac's saved name or address, for the paused status line until a connection names it.
    connect_label: String,
    /// Interrupts a pending accept (quit or pause).
    abort_accept: AtomicBool,
    /// Listen or both mode: inbound peers are untrusted until authenticated.
    listening: bool,
    /// Set by the session thread when trust on first use pinned the host's IP, or the pin moved
    /// to the paired Mac's new address: the text for the "Connected" toast.
    just_pinned: Mutex<Option<String>>,
    /// Listen or both mode, nothing paired: while open, a Mac that connects to this PC may start
    /// pairing (`net::pairing_gate`). Opens at startup, with Set up…, and from the tray.
    inbound_pairing: Mutex<peers::PairingWindow>,
    /// Set by the session thread when this connection paired (toast on connect).
    just_paired: Mutex<Option<String>>,
    /// Pin-store key of the target (`config::pin_target`).
    pin_target: String,
    /// Pin-store key tried when `pin_target` has none (`config::pin_fallback`).
    pin_fallback: Option<String>,
    /// Zero-sized until the first connection.
    config: Mutex<VideoConfig>,
    /// Current connection's writer; None while disconnected.
    sender: Mutex<Option<Sender>>,
    clock: Mutex<Option<Arc<Mutex<ClockSync>>>>,
    /// Status text shown in the window while not connected.
    status: Mutex<Option<String>>,
    quit: AtomicBool,
    /// (w, h, max_fps): the view size to ask the host for (`view_size::request`: the window's
    /// client area, physical pixels, within Stream resolution) and the window's monitor refresh
    /// rate. What the next ClientHello carries. UI-thread owned.
    view: Mutex<(u16, u16, u8)>,
    /// Last view size the host was told (ClientHello or ViewSize).
    sent_view: Mutex<(u16, u16)>,
    /// GLIDE_VIEW override: report a fixed view size and never send ViewSize.
    view_override: Option<(u16, u16)>,
    decoder_desc: Mutex<String>,
    cursor: Mutex<CursorState>,
    stats: Stats,
    hwnd: AtomicIsize,
    /// Mac display preference/mode from the host (DisplayInfo, §3.3); None until received.
    display_info: Mutex<Option<menu_model::DisplayInfo>>,
    /// The Mac's displays (DisplayList, §3.5); None until received (old hosts never send it).
    displays: Mutex<Option<DisplayState>>,
    /// This connection already tried to re-select the remembered display.
    display_restore_done: AtomicBool,
    /// The display id re-selected from memory, until the host answers (toast "remembered").
    display_restoring: Mutex<Option<u32>>,
    /// Audio output (None with --no-audio).
    audio: Option<Audio>,
    /// Per-frame latency breakdown (docs/LATENCY.md). Written by the receive and render
    /// threads, summarized by the UI thread.
    latency: Mutex<Tracker>,
    /// Mirror of the UI thread's `hud_on`: per-frame latency tracking (and the host's per-frame
    /// FrameTiming) runs only while the HUD or the latency test shows it.
    hud_on: AtomicBool,
    /// Latency test mode: read the host's block-code test pattern back from the canvas.
    latency_test: AtomicBool,
    /// What the current connection was last told with `LatencyEnable` (false for a new one).
    /// Locked before `sender` (see `sync_latency_enable`).
    latency_enabled: Mutex<bool>,
    /// Present path facts for latency reports (set by the render thread).
    present_info: Mutex<String>,
    /// Clock-sync facts for latency reports (kept after a disconnect).
    clock_info: Mutex<String>,
    /// The connected host's InputCaps flags (§3.6); 0 while disconnected or for older hosts.
    input_caps: AtomicU32,
    /// What the connected host says it is (§3.8); None while disconnected or for hosts before 0.9.6.
    host_type: Mutex<Option<protocol::HostType>>,
    /// Wakes `sleep_or_quit` (session thread) on quit, pause/resume and managed-session progress.
    /// Wake-up generation for `sleep_or_quit` (bumped by every `wake_session`).
    session_wake: (Mutex<u64>, Condvar),
}

impl Shared {
    /// Per-frame latency tracking is wanted: the HUD is visible or the latency test runs.
    fn latency_active(&self) -> bool {
        self.hud_on.load(Ordering::Relaxed) || self.latency_test.load(Ordering::Relaxed)
    }

    /// Wake the session thread out of `sleep_or_quit`. Call after changing what it waits on.
    fn wake_session(&self) {
        *self.session_wake.0.lock().unwrap() += 1;
        self.session_wake.1.notify_all();
    }

    /// Tell the connected host to start/stop per-frame FrameTiming (§3.4) to match
    /// `latency_active()`. Without it the host sends a second record per video frame for
    /// nothing. Starting also resets the tracker so stale half-records don't linger; stopping
    /// sends an all-unknown LatencyReport so the host stops showing the last breakdown.
    /// Queued on the input thread (`send`): the UI thread never writes to the socket, and the
    /// messages stay in order with everything else this viewer sends.
    fn sync_latency_enable(&self) {
        let mut enabled = self.latency_enabled.lock().unwrap();
        let want = self.latency_active();
        if *enabled == want || self.sender.lock().unwrap().is_none() {
            return;
        }
        if want {
            self.latency.lock().unwrap().reset();
        }
        send(ClientMsg::LatencyEnable { flags: want as u8 });
        if !want {
            let u = protocol::TIMING_UNKNOWN;
            send(ClientMsg::LatencyReport(protocol::LatencyReport {
                samples: 0,
                flags: 0,
                host_us: u,
                network_us: u,
                queue_us: u,
                decode_us: u,
                render_us: u,
                scanout_us: u,
                total_us: u,
                ground_truth_us: u,
            }));
        }
        *enabled = want;
    }
}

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
    render_tx: Arc<RenderQueue<RenderCmd>>,
    shared: Arc<Shared>,
    store: Mutex<Store>,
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

/// UI-thread-only mutable state.
#[derive(Default)]
struct UiState {
    hook: Option<HHOOK>,
    fullscreen_saved: Option<(isize, WINDOWPLACEMENT)>,
    last_move: Option<(f32, f32)>,
    keys: KeyRouter,
    wheel: WheelState,
    /// Relative mouse mode (§3.6 MouseDelta): raw input registered, cursor hidden and confined.
    relative: bool,
    /// Last LockState sent (None: not since connect / focus gain).
    sent_locks: Option<u8>,
    buttons_down: u8,
    cursor_cache: HashMap<(u32, u32), HCURSOR>,
    stats_last: Option<hud::Counters>,
    focused: bool,
    last_title: String,
    /// Ctrl+Alt+Shift+K: keyboard released to Windows (no LL hook, nothing forwarded).
    kb_released: bool,
    /// Last DESKTOP_TIMER tick (None while unfocused): a long gap means this thread stalled.
    desktop_tick: Option<Instant>,
    hud_on: bool,
    last_hud: Vec<String>,
    /// What the render thread was last sent: Some(true) = HUD lines, Some(false) = hidden.
    hud_sent: Option<bool>,
    /// Last normal (not maximized / fullscreen / minimized) outer window rect.
    normal_rect: Option<RECT>,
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
    /// Holds a new view size back until the window has kept it a moment and no resize drag is on.
    view_debounce: view_size::Debounce,
}

thread_local! {
    static STATE: RefCell<UiState> = RefCell::new(UiState::default());
}

fn ui() -> &'static UiCtx {
    UI.get().expect("UI context")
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
pub(super) fn connect_now(hwnd: HWND) {
    if is_paused() {
        set_paused(hwnd, false);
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
/// playback is running, and whether this PC decodes HEVC 4:4:4.
pub(super) fn settings_running() -> (crate::settings::Running, bool) {
    let Some(ui) = UI.get() else {
        return (crate::settings::Running { pins: Vec::new(), audio: true }, super::probe::hevc444_supported());
    };
    let sh = &ui.shared;
    let pins = std::iter::once(sh.pin_target.clone()).chain(sh.pin_fallback.clone()).collect();
    (crate::settings::Running { pins, audio: sh.audio.is_some() }, sh.has444)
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
                set_hud_on(hwnd, on);
            }
            Live::BarPinned(on) => cbar::set_pinned(hwnd, on),
            Live::Mode(m) => {
                let (next, _) = config::resolve_mode(m, &config::Config::default(), ui().shared.has444);
                if next != current_mode() {
                    switch_mode(hwnd, next, false);
                }
            }
            // The config is saved already.
            Live::StreamResolution(r) => set_stream_resolution(hwnd, r, false),
            Live::CtrlAsCmd(on) => {
                if ui().ctrl_as_cmd.load(Ordering::Relaxed) != on {
                    release_all(hwnd); // held keys were sent with the old mapping
                    ui().ctrl_as_cmd.store(on, Ordering::Relaxed);
                }
            }
            Live::NaturalScrolling(on) => ui().natural_scrolling.store(on, Ordering::Relaxed),
            Live::AudioMuted(muted) => {
                if let Some(a) = ui().shared.audio.as_ref().filter(|a| a.muted() != muted) {
                    a.set_muted(muted);
                    send(ClientMsg::AudioEnable { enabled: !muted });
                    update_title(hwnd);
                }
            }
            Live::Clipboard(on) => {
                if clipboard::is_active() != on {
                    clipboard::set_active(hwnd, on);
                    if on && connected() && !clipboard::negotiated() {
                        do_action(hwnd, Action::Reconnect);
                    }
                }
            }
            Live::ClipboardSecrets(on) => clipboard::set_sync_secrets(on),
            Live::UsbOff => {
                usb::turned_off(hwnd);
                if connected() {
                    refresh_bar_label(hwnd);
                }
                update_title(hwnd);
            }
        }
    }
    if !changes.is_empty() {
        toast("Settings saved");
    }
}

/// Messages from the UI thread go through this queue to the "glide-input" thread, so neither the
/// UI thread nor the low-level keyboard hook running on it ever blocks on a full socket (behind a
/// file upload, or a link that silently dropped). A hook that stalls freezes the keyboard of the
/// whole PC, and Windows silently removes it after `LowLevelHooksTimeout`. One queue keeps
/// everything in order.
static INPUT_TX: OnceLock<mpsc::Sender<InputCmd>> = OnceLock::new();

enum InputCmd {
    /// Send to the current connection.
    Msg(ClientMsg),
    /// After the input queued before it: send `ReleaseAll` on `sender`, shut it down, and
    /// signal `ack`. See `close_connection`.
    Close { sender: Sender, ack: Option<mpsc::Sender<()>> },
}

/// Most queued commands handled (and their input merged) in one go.
const INPUT_BATCH_MAX: usize = 4096;
/// A write blocked this long means the link is stalled: closing doesn't queue a ReleaseAll behind it.
const STALL_SHUTDOWN: Duration = Duration::from_millis(250);

fn send(msg: ClientMsg) {
    if let Some(tx) = INPUT_TX.get() {
        let _ = tx.send(InputCmd::Msg(msg));
        return;
    }
    let s = ui().shared.sender.lock().unwrap().clone();
    if let Some(s) = s {
        let _ = s.send(&msg);
    }
}

/// Release everything on the Mac and close the connection `s` (Reconnect, Disconnect, Forget
/// host, exit) without the UI thread, and the keyboard hook on it, ever waiting on the network:
/// the ReleaseAll and the shutdown go through the input queue, behind the input already queued.
/// If a write is already stuck (a stalled link), the socket is shut down at once instead: nothing
/// would get through, and the host releases everything when the connection drops anyway.
/// With `wait`, waits up to that long for the queue to get there (only at exit, when the hook is
/// gone), then shuts down regardless. `why` goes into the log.
fn close_connection(s: Sender, why: LocalClose, wait: Option<Duration>) {
    ui().shared.local_close.lock().unwrap().get_or_insert(why);
    let tx = INPUT_TX.get().filter(|_| !s.write_stalled(STALL_SHUTDOWN));
    let Some(tx) = tx else {
        s.shutdown();
        return;
    };
    let (ack_tx, ack_rx) = mpsc::channel();
    if tx.send(InputCmd::Close { sender: s.clone(), ack: Some(ack_tx) }).is_err() {
        s.shutdown();
        return;
    }
    if let Some(w) = wait {
        let _ = ack_rx.recv_timeout(w);
        s.shutdown();
    }
}

fn start_input_thread(shared: Arc<Shared>) {
    let (tx, rx) = mpsc::channel::<InputCmd>();
    if INPUT_TX.set(tx).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("glide-input".into()).spawn(move || {
        unsafe {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
        while let Ok(first) = rx.recv() {
            // Everything queued meanwhile (while the previous write was blocked) goes out merged.
            let mut batch = vec![first];
            while batch.len() < INPUT_BATCH_MAX {
                match rx.try_recv() {
                    Ok(c) => batch.push(c),
                    Err(_) => break,
                }
            }
            if !run_input_batch(&shared, batch) {
                // The connection failed (e.g. a write timed out on a stalled link): input queued for
                // it is stale; never replay it on the next connection. Closes still run.
                let stale: Vec<InputCmd> = rx.try_iter().filter(|c| matches!(c, InputCmd::Close { .. })).collect();
                run_input_batch(&shared, stale);
            }
        }
    });
}

/// Send one batch from the input queue in order, with runs of motion merged (`input::coalesce`).
/// Returns false if a send failed (the rest of the batch's input is dropped).
fn run_input_batch(shared: &Shared, batch: Vec<InputCmd>) -> bool {
    let mut ok = true;
    let mut pending: Vec<ClientMsg> = Vec::new();
    let flush = |pending: &mut Vec<ClientMsg>, ok: &mut bool| {
        if pending.is_empty() {
            return;
        }
        let msgs = input::coalesce(pending.drain(..));
        if !*ok {
            return;
        }
        let Some(s) = shared.sender.lock().unwrap().clone() else { return };
        for m in &msgs {
            if s.send(m).is_err() {
                *ok = false;
                return;
            }
        }
    };
    for c in batch {
        match c {
            InputCmd::Msg(m) => pending.push(m),
            InputCmd::Close { sender, ack } => {
                flush(&mut pending, &mut ok);
                let _ = sender.send(&ClientMsg::ReleaseAll);
                sender.shutdown();
                if let Some(a) = ack {
                    let _ = a.send(());
                }
            }
        }
    }
    flush(&mut pending, &mut ok);
    ok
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

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    ((rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32)
}

fn video_rect(hwnd: HWND) -> (i32, i32, i32, i32) {
    let (cw, ch) = client_size(hwnd);
    let c = *ui().shared.config.lock().unwrap();
    present_rect(cw, ch, c.width as u32, c.height as u32)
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
    let res = ui().store.lock().unwrap().config.stream_resolution();
    view_size::request(cw, ch, res)
}

/// Update the view size from the window's client area and tell the host once it has settled
/// (`view_size::Debounce`): the host rebuilds its virtual display for every new size.
fn check_view(hwnd: HWND) {
    check_view_as(hwnd, false);
}

/// `check_view`; `now`: send a changed size at once (Stream resolution was changed, not the window).
fn check_view_as(hwnd: HWND, now: bool) {
    let sh = &ui().shared;
    let fps = unsafe { super::monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) }.map_or(60, |m| m.fps);
    let measured = sh.view_override.or_else(|| measure_view(hwnd));
    let t = Instant::now();
    let poll = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.view_debounce.observe(measured, t);
        let latest = s.view_debounce.latest();
        if let Some((w, h)) = latest {
            *sh.view.lock().unwrap() = (w, h, fps);
        } else {
            sh.view.lock().unwrap().2 = fps;
        }
        let sent = *sh.sent_view.lock().unwrap();
        match s.view_debounce.poll((sent != (0, 0)).then_some(sent), t) {
            view_size::Poll::Wait(_) if now => latest.map_or(view_size::Poll::Idle, view_size::Poll::Send),
            p => p,
        }
    });
    if sh.view_override.is_none() && connected() {
        match poll {
            view_size::Poll::Send((w, h)) => {
                *sh.sent_view.lock().unwrap() = (w, h);
                let (cw, ch) = client_size(hwnd);
                let res = ui().store.lock().unwrap().config.stream_resolution();
                crate::viewer_log!("view size -> {w}x{h} (window {cw}x{ch}, {}); sending ViewSize", res.label());
                send(ClientMsg::ViewSize { view_w: w, view_h: h });
            }
            view_size::Poll::Wait(d) => unsafe {
                SetTimer(Some(hwnd), VIEW_TIMER, d.as_millis().clamp(10, 1000) as u32, None);
            },
            view_size::Poll::Idle => {}
        }
    }
    update_title(hwnd);
}

/// Stream resolution (menu or Settings): remembered in the config, sent to the host at once.
fn set_stream_resolution(hwnd: HWND, r: view_size::StreamResolution, persist: bool) {
    if persist {
        ui().store.lock().unwrap().update(|c| c.set_stream_resolution(r));
    }
    check_view_as(hwnd, true);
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

fn render_thread(hwnd_raw: isize, rx: RenderReceiver<RenderCmd>, shared: Arc<Shared>, init: (u32, u32)) {
    let hwnd = HWND(hwnd_raw as *mut _);
    let fail = |e: String| {
        crate::viewer_log!("fatal: {e}");
        *shared.status.lock().unwrap() = Some(e);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_CLOSED, WPARAM(0), LPARAM(0));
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
    let mut cfg = *shared.config.lock().unwrap(); // zero-sized until the first VideoConfig
    let mut sharp_cfg: Option<VideoConfig> = None;
    let mut dim = 1.0f32;
    let scale = || unsafe { GetDpiForWindow(hwnd).max(96) as f32 / 96.0 };
    // Toast: fully visible for TOAST_HOLD, then fades out over TOAST_FADE.
    const TOAST_HOLD: Duration = Duration::from_millis(1400);
    const TOAST_FADE: Duration = Duration::from_millis(350);
    let mut toast_since: Option<Instant> = None;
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
        let mut desc = shared.decoder_desc.lock().unwrap();
        if !desc.starts_with("decoder error") && *desc != want {
            *desc = want;
        }
    };
    let new_decoder = |gpu: &Gpu, c: &VideoConfig| -> Option<Decoder> {
        match Decoder::new(gpu, c) {
            Ok(d) => Some(d),
            Err(e) => {
                crate::viewer_log!("decoder create failed ({} {}): {e}", c.codec.name(), c.chroma_name());
                *shared.decoder_desc.lock().unwrap() = format!("decoder error: {e}");
                None
            }
        }
    };
    // Sharp-layer decoder creation failures back off (see `SharpRetry`) instead of retrying on
    // every sharp frame. Its errors are logged only, so the HUD keeps the base decoder's line
    // (the base layer still plays).
    let mut sdec_retry = SharpRetry::default();
    let new_sharp_decoder = |gpu: &Gpu, c: &VideoConfig, retry: &mut SharpRetry| -> Option<Decoder> {
        let r = Decoder::new(gpu, c);
        let wait = retry.record(r.is_ok(), Instant::now());
        match r {
            Ok(d) => Some(d),
            Err(e) => {
                let wait = wait.unwrap_or_default().as_secs();
                crate::viewer_log!("sharp decoder create failed ({} {}): {e}; retrying in {wait}s", c.codec.name(), c.chroma_name());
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
    let mut status_text: Option<String> = shared.status.lock().unwrap().clone();
    let mut bar_shown: Option<Bar> = None;
    if let Some(s) = &status_text {
        let _ = renderer.set_overlay(Some(s), scale());
    }
    // Graphics device lost (TDR, driver update): why. Rebuilt at the top of the next iteration.
    let mut lost: Option<String> = None;
    let mut recovered = false;
    let mut last_rebuild: Option<Instant> = None;
    const MIN_REBUILD: Duration = Duration::from_secs(1);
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
    let finish = |renderer: &Renderer| {
        if let Some(p) = &dump {
            match renderer.dump_bmp(p) {
                Ok(()) => crate::viewer_log!("dumped last rendered frame to {p} (offscreen={})", renderer.is_offscreen()),
                Err(e) => crate::viewer_log!("dump failed: {e}"),
            }
        }
    };
    loop {
        if let Some(why) = lost.take() {
            // Everything on the old device is dead: decoders, renderer (swap chain, canvas,
            // panels), readbacks. Rebuild it all, backing off while the driver comes back.
            crate::viewer_log!("graphics device lost ({why}); rebuilding the renderer and decoders");
            direct_src = None;
            held = HeldPicture::default(); // it was on the lost device
            drop(dec.take());
            drop(sdec.take());
            sdec_retry = SharpRetry::default();
            lt = LatencyTest::default();
            scan = ScanoutClock::new();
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
                        *shared.decoder_desc.lock().unwrap() = format!("decoder error: graphics device lost, retrying ({e})");
                    }
                }
            }
            last_rebuild = Some(Instant::now());
            if cfg.width > 0 && cfg.height > 0 {
                reset_canvas(&mut renderer, &cfg);
            }
            let _ = renderer.set_overlay(status_text.as_deref(), scale());
            let _ = renderer.set_hud(hud_lines.as_deref(), scale());
            if let Ok(Some((w, h))) = renderer.set_bar(bar_shown.as_ref(), scale()) {
                cbar::set_size(w, h);
            }
            shared.decoder_desc.lock().unwrap().clear();
            rect_q.clear();
            dec = (cfg.width > 0).then(|| new_decoder(&gpu, &cfg)).flatten();
            dec_retry.record(cfg.width == 0 || dec.is_some(), Instant::now());
            update_decoder_desc(&dec, &sdec);
            need_key = true;
            shared.stats.showing_sharp.store(0, Ordering::Relaxed);
            if let Some(s) = shared.sender.lock().unwrap().clone() {
                shared.stats.session.keyframe_requests.fetch_add(1, Ordering::Relaxed);
                let _ = s.send(&ClientMsg::RequestKeyframe);
            }
            let _ = renderer.set_toast(Some("Graphics driver reset — video restored"), scale());
            toast_since = Some(Instant::now());
            recovered = true;
            crate::viewer_log!("graphics device: rebuilt");
        }
        // Poll every 2 ms only while HUD or latency test awaits scan-out (or readbacks are in
        // flight); while a toast is fading, wake up ~30x/s to animate it; otherwise block cleanly.
        let latency_on = shared.latency_active();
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
                dec = new_decoder(&gpu, &cfg);
                dec_retry.record(dec.is_some(), Instant::now());
                desc_dirty = true;
            }
            need_key = true;
        }
        // The frame discarded inside the retry window may have been the only keyframe (a static
        // screen sends nothing after it): retry now and ask for a replacement.
        if dec.is_none() && cfg.width > 0 && lost.is_none() && dec_retry.owed(Instant::now()) {
            dec = new_decoder(&gpu, &cfg);
            dec_retry.record(dec.is_some(), Instant::now());
            if dec.is_some() {
                crate::viewer_log!("base decoder created on retry; requesting a keyframe");
                rect_q.clear();
                shared.decoder_desc.lock().unwrap().clear();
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
            let can_sharp = !sdec_waiting && (sdec.is_some() || sharp_cfg.is_some() || shared.has444);
            plan_batch(&batch_items, need_key, dec.is_some(), can_sharp, &mut frame_plan);
        }
        let mut redraw = std::mem::take(&mut recovered);
        let mut new_frame = false;
        let mut resize = None;
        // Frames whose canvas/screen updates the next present shows (latency tracking).
        shown.clear();
        decoded.clear();
        let latency_on = shared.latency_active();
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
                    cfg = c;
                    direct_src = None;
                    drop(dec.take()); // release the old MFT before creating a new one
                    rect_q.clear();
                    drop(sdec.take());
                    sdec_retry = SharpRetry::default();
                    sharp_cfg = None;
                    shared.stats.showing_sharp.store(0, Ordering::Relaxed);
                    if lost.is_none() {
                        // A new configuration gets a fresh HUD decoder line: an earlier
                        // "decoder error" (another codec, size or session) no longer applies.
                        // `new_decoder` sets it again if this one fails too.
                        shared.decoder_desc.lock().unwrap().clear();
                        dec = new_decoder(&gpu, &cfg);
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
                    status_text = text;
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
                        Ok(Some((w, h))) => cbar::set_size(w, h),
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
                    let res = d.decode(&data, true);
                    let sc_changed = d.stream_changes != prev_sc;
                    match res {
                        Ok(n) => {
                            let t1 = now_us();
                            // Resets the backoff only if the decoder produced a frame.
                            sdec_retry.decode_ok(n);
                            desc_dirty |= sc_changed;
                            shared.stats.decode_us_total.fetch_add(t1 - t0, Ordering::Relaxed);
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
                                shared.stats.decoded.fetch_add(n as u64, Ordering::Relaxed);
                                shared.stats.sharp.fetch_add(1, Ordering::Relaxed);
                                shared.stats.showing_sharp.store(1, Ordering::Relaxed);
                                new_frame = true;
                            }
                        }
                        Err(e) => {
                            shared.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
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
                        dec = new_decoder(&gpu, &cfg);
                        dec_retry.record(dec.is_some(), Instant::now());
                        rect_q.clear();
                        if dec.is_some() {
                            crate::viewer_log!("base decoder created on retry");
                            shared.decoder_desc.lock().unwrap().clear();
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
                    let res = d.decode_opt(&data, keyframe, copy_output);
                    let sc_changed = d.stream_changes != prev_sc;
                    // What this access unit changes, for whichever output shows it. A superseded
                    // burst frame's output is never copied: count it as a full change.
                    let changed = if keyframe || !copy_output { None } else { rects.clone() };
                    rect_q.push(d.last_input_time, changed);
                    match res {
                        Ok(n) => {
                            let t1 = now_us();
                            desc_dirty |= sc_changed;
                            shared.stats.decode_us_total.fetch_add(t1 - t0, Ordering::Relaxed);
                            if n > 0 {
                                shared.stats.decoded.fetch_add(n as u64, Ordering::Relaxed);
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
                                        shared.stats.rect_frames.fetch_add(1, Ordering::Relaxed);
                                    }
                                } else {
                                    // Full base update replaces any sharp pixels; defer canvas
                                    // write so un-dimmed presents can render YUV directly.
                                    start_picture(&mut renderer, &mut held, &cfg);
                                    direct_src = Some(DirectSrc::Base);
                                    shared.stats.showing_sharp.store(0, Ordering::Relaxed);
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
                            shared.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                            if let Some(why) = device_lost(&gpu) {
                                // Not the stream's fault: rebuild (and request one keyframe) then.
                                crate::viewer_log!("decode error: {e}");
                                lost = Some(why);
                                continue;
                            }
                            crate::viewer_log!("decode error: {e}; requesting keyframe");
                            if direct_src == Some(DirectSrc::Base) {
                                sync_canvas(&mut renderer, &mut direct_src, &dec, &sdec);
                            }
                            if let Some(s) = shared.sender.lock().unwrap().clone() {
                                shared.stats.session.keyframe_requests.fetch_add(1, Ordering::Relaxed);
                                let _ = s.send(&ClientMsg::RequestKeyframe);
                            }
                            drop(dec.take());
                            rect_q.clear();
                            dec = new_decoder(&gpu, &cfg);
                            dec_retry.record(dec.is_some(), Instant::now());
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
        if let Some(t0) = toast_since {
            let age = t0.elapsed();
            if age >= TOAST_HOLD + TOAST_FADE {
                let _ = renderer.set_toast(None, 1.0);
                toast_since = None;
                redraw = true;
            } else if age > TOAST_HOLD {
                renderer.set_toast_opacity(1.0 - (age - TOAST_HOLD).as_secs_f32() / TOAST_FADE.as_secs_f32());
                redraw = true;
            }
        }
        if let Some((w, h)) = resize.filter(|_| lost.is_none()) {
            if let Err(e) = renderer.resize(w, h) {
                crate::viewer_log!("resize failed: {e}");
                lost = device_lost(&gpu);
            }
            redraw = true;
        }
        if lost.is_some() {
            continue; // rebuilt at the top of the loop
        }
        redraw |= held.expire(Instant::now());
        redraw |= renderer.animate();
        // Present the picture (also on resize/expose, without needing a new frame).
        let latency_test_on = shared.latency_test.load(Ordering::Relaxed);
        if (new_frame || redraw) && !unsafe { IsIconic(hwnd) }.as_bool() {
            renderer.wait_ready(100);
            let (bw, bh) = renderer.size;
            let (vw, vh) = renderer.canvas_size().unwrap_or((cfg.width as u32, cfg.height as u32));
            // 1:1 when the video matches the window/monitor (no resample blur), else filtered fit.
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
                        shared.stats.presented.fetch_add(1, Ordering::Relaxed);
                        shared.stats.session.presented(&decoded, t_call);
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
        if shared.latency_active() && !renderer.is_offscreen() {
            match renderer.frame_stats() {
                Some(FrameStatsEvent::Stats(st)) => {
                    let hz = shared.view.lock().unwrap().2.max(1) as f64;
                    if let Some((pc, t)) = scan.poll(st, hz) {
                        shared.latency.lock().unwrap().on_scanout(pc, t);
                    }
                }
                Some(FrameStatsEvent::Disjoint) => scan.on_disjoint(),
                None => {}
            }
        }
        if !lt.pending.is_empty() {
            lt.poll(&renderer, &shared);
        }
        if latency_test_on && last_info.elapsed() > Duration::from_secs(2) {
            last_info = Instant::now();
            *shared.present_info.lock().unwrap() = format!(
                "{{\"offscreen\":{},\"tearing\":{},\"refresh_hz_measured\":{},\"monitor_hz\":{}}}",
                renderer.is_offscreen(),
                renderer.tearing(),
                crate::util::json_opt(scan.refresh_hz()),
                shared.view.lock().unwrap().2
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

fn release_all(hwnd: HWND) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.keys.reset();
        s.buttons_down = 0;
    });
    unsafe {
        let _ = ReleaseCapture();
    }
    let _ = hwnd;
    send(ClientMsg::ReleaseAll);
}

/// Translate one key event (from the LL hook or WM_KEY*). Returns true if consumed.
fn handle_key(hwnd: HWND, vk: u32, scan: u32, extended: bool, down: bool) -> bool {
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
fn check_input_desktop(hwnd: HWND) {
    let held = STATE.with(|s| {
        let s = s.borrow();
        !s.keys.down.is_empty() || s.buttons_down != 0
    });
    if !held || !connected() {
        return;
    }
    match unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) } {
        Ok(d) => unsafe {
            let _ = CloseDesktop(d);
        },
        Err(_) => {
            crate::viewer_log!("input: secure desktop has the keyboard; releasing held keys");
            release_all(hwnd);
        }
    }
}

// ------------------------------------------------------------------ relative mouse (§3.6)

fn set_relative(hwnd: HWND, on: bool) {
    let was = STATE.with(|s| s.borrow().relative);
    if on == was {
        return;
    }
    if on {
        let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RAWINPUTDEVICE_FLAGS(0), hwndTarget: hwnd };
        if let Err(e) = unsafe { RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32) } {
            toast(format!("Relative mouse unavailable: {e}"));
            return;
        }
        STATE.with(|s| s.borrow_mut().relative = true);
        confine_cursor(hwnd);
        unsafe {
            SetCursor(None);
        }
        toast("Relative mouse on (games, 3D) — Ctrl+Alt+Shift+G to exit");
    } else {
        STATE.with(|s| s.borrow_mut().relative = false);
        let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
        unsafe {
            let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
            let _ = ClipCursor(None);
        }
        apply_cursor_if_inside(hwnd);
        toast("Relative mouse off");
    }
    update_title(hwnd);
}

fn relative() -> bool {
    STATE.with(|s| s.borrow().relative)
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

fn on_raw_input(lparam: LPARAM) {
    if !relative() || !connected() {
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
    for msg in input::mouse_deltas(m.lLastX as i64, m.lLastY as i64) {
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
    if code == HC_ACTION as i32 {
        if let Some(ctx) = UI.get() {
            let ours = ctx.shared.hwnd.load(Ordering::Relaxed);
            let fg = GetForegroundWindow();
            // While a Glide menu is open, keys navigate the menu (not the Mac).
            // View-only managed session: keys stay with Windows (hotkeys still reach the window).
            if fg.0 as isize == ours && ours != 0 && !MENU_OPEN.load(Ordering::Relaxed) && super::managed::keyboard_control() {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                let msg = wparam.0 as u32;
                let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let ext = kb.flags.0 & LLKHF_EXTENDED.0 != 0;
                if handle_key(HWND(ours as *mut _), kb.vkCode, kb.scanCode, ext, down) {
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn set_focus_state(hwnd: HWND, active: bool) {
    let was = STATE.with(|s| s.borrow().focused);
    if active == was {
        return;
    }
    STATE.with(|s| s.borrow_mut().focused = active);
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
        release_all(hwnd);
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

fn mouse_pos(hwnd: HWND, lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let (rx, ry, rw, rh) = video_rect(hwnd);
    if rw <= 0 || rh <= 0 {
        return (0.5, 0.5);
    }
    (((x + 0.5 - rx as f32) / rw as f32).clamp(0.0, 1.0), ((y + 0.5 - ry as f32) / rh as f32).clamp(0.0, 1.0))
}

fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// WM_MOUSEMOVE: the connection bar sees it first; over the tab nothing goes to the Mac.
fn mouse_move(hwnd: HWND, lparam: LPARAM) {
    if relative() {
        return; // motion goes as raw deltas (WM_INPUT)
    }
    if MENU_OPEN.load(Ordering::Relaxed) {
        return; // the pointer is the menu's
    }
    let (x, y) = lparam_xy(lparam);
    let held = STATE.with(|s| s.borrow().buttons_down != 0);
    if !cbar::on_mouse_move(hwnd, x, y, held) {
        send_move(hwnd, lparam);
    }
}

fn send_move(hwnd: HWND, lparam: LPARAM) {
    let p = mouse_pos(hwnd, lparam);
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let c = s.last_move != Some(p);
        s.last_move = Some(p);
        c
    });
    if changed {
        send(ClientMsg::MouseMove { x: p.0, y: p.1 });
    }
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
    // Connection bar: a press on the tab is ours (left opens the menu); so is its release.
    let (x, y) = lparam_xy(lparam);
    let nothing_held = STATE.with(|s| s.borrow().buttons_down == 0);
    let rel = relative();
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
    if !down && STATE.with(|s| std::mem::take(&mut s.borrow_mut().bar_buttons) & (1 << b) != 0) {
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
                set_paused(hwnd, false);
            }
            return;
        }
    }
    if !rel {
        send_move(hwnd, lparam);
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
    unsafe {
        if down {
            SetCapture(hwnd);
        } else if !any_down {
            let _ = ReleaseCapture();
        }
    }
    send(ClientMsg::MouseButton { button: b, down });
}

// ------------------------------------------------------------------ cursor

fn current_cursor(hwnd: HWND) -> Option<HCURSOR> {
    let ctx = ui();
    if !connected() {
        return unsafe { LoadCursorW(None, IDC_ARROW).ok() };
    }
    let (id, img, visible) = {
        let c = ctx.shared.cursor.lock().unwrap();
        match c.current {
            Some(id) => (id, c.shapes.get(&id).cloned(), c.visible),
            None => return unsafe { LoadCursorW(None, IDC_ARROW).ok() },
        }
    };
    if !visible {
        return None;
    }
    let img = img?;
    let (_, _, rw, _) = video_rect(hwnd);
    let vw = ctx.shared.config.lock().unwrap().width.max(1) as f32;
    let scale = (rw as f32 / vw).clamp(0.25, 4.0);
    let key = (id, (scale * 1000.0) as u32);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(c) = s.cursor_cache.get(&key) {
            return Some(*c);
        }
        let c = create_cursor(&scale_image(&img, scale))?;
        if s.cursor_cache.len() > 64 {
            for (_, old) in s.cursor_cache.drain() {
                destroy_cursor(old);
            }
        }
        s.cursor_cache.insert(key, c);
        Some(c)
    })
}

fn apply_cursor_if_inside(hwnd: HWND) {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return;
        }
        if WindowFromPoint(pt) != hwnd {
            return;
        }
        let _ = ScreenToClient(hwnd, &mut pt);
        let (x, y, w, h) = video_rect(hwnd);
        if pt.x >= x && pt.x < x + w && pt.y >= y && pt.y < y + h {
            SetCursor(current_cursor(hwnd));
        }
    }
}

// ------------------------------------------------------------------ window

fn toggle_fullscreen(hwnd: HWND) {
    unsafe {
        let saved = STATE.with(|s| s.borrow_mut().fullscreen_saved.take());
        if let Some((style, wp)) = saved {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style);
            let _ = SetWindowPlacement(hwnd, &wp);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
        } else {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(hwnd, &mut wp);
            // Never restore into a hidden/minimized state (the window may not be shown yet).
            if wp.showCmd != SW_SHOWMAXIMIZED.0 as u32 {
                wp.showCmd = SW_SHOWNORMAL.0 as u32;
            }
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                // Mark fullscreen first: the WM_SIZE below must not be taken as the normal rect.
                STATE.with(|s| s.borrow_mut().fullscreen_saved = Some((style, wp)));
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as isize));
                let r = mi.rcMonitor;
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
        }
    }
    cbar::set_fullscreen(hwnd, is_fullscreen());
}

fn is_fullscreen() -> bool {
    STATE.with(|s| s.borrow().fullscreen_saved.is_some())
}

fn current_mode() -> Mode {
    Mode::from_u8(ui().shared.mode.load(Ordering::Relaxed))
}

/// Sample the stats (every 500 ms) → window title + HUD. With the HUD hidden only the title is
/// kept current: no HUD text is built and the render thread isn't woken.
fn update_title(hwnd: HWND) {
    let ctx = ui();
    let sh = &ctx.shared;
    let host_name = sh.host_name.lock().unwrap().clone();
    let status = sh.status.lock().unwrap().clone();
    let kb_released = STATE.with(|s| s.borrow().kb_released);
    let hud_on = STATE.with(|s| s.borrow().hud_on);
    if hud_on {
        update_hud(sh, &host_name, &status, kb_released);
    } else {
        // Hidden: tell the render thread once, then leave it alone.
        let was_shown = STATE.with(|s| s.borrow_mut().hud_sent.replace(false)).unwrap_or(true);
        if was_shown {
            render_cmd(RenderCmd::Hud(None));
        }
        // The latency test runs without the HUD too (its report needs the tick).
        if sh.latency_test.load(Ordering::Relaxed) {
            let _ = latency_tick();
        }
    }
    // File transfer progress: keep a toast line up while transfers run (this runs every 500 ms).
    if let Some(line) = files::progress_line() {
        toast(line);
    }

    // Title: just who we're looking at (stats live in the HUD, Ctrl+Alt+Shift+H).
    let mut t = match &status {
        // The first line: the paused status has a second one for the window only.
        Some(st) => format!("Glide — {}", st.lines().next().unwrap_or_default()),
        None => format!("{host_name} — Glide"),
    };
    if kb_released && status.is_none() {
        t.push_str(" — keyboard released (Ctrl+Alt+Shift+K)");
    }
    if status.is_none() && seckey::forwarding() {
        t.insert_str(0, SECKEY_MARK);
        t.push_str(" — security keys on");
    }
    let usb_n = if status.is_none() { usb::attached_count() } else { 0 };
    if usb_n > 0 {
        t.insert_str(0, USB_MARK);
        t.push_str(&format!(" — {usb_n} USB device{} attached", if usb_n == 1 { "" } else { "s" }));
    }
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let c = s.last_title != t;
        s.last_title = t.clone();
        c
    });
    if changed {
        let wide: Vec<u16> = t.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
        }
        if let Some(tr) = STATE.with(|s| s.borrow().tray.clone()) {
            tr.set_tip(&t);
        }
    }
}

/// Build the HUD lines and hand them to the render thread (which re-rasterizes only on change).
fn update_hud(sh: &Shared, host_name: &str, status: &Option<String>, kb_released: bool) {
    let now = hud::Counters {
        t_us: now_us(),
        decoded: sh.stats.decoded.load(Ordering::Relaxed),
        presented: sh.stats.presented.load(Ordering::Relaxed),
        bytes: sh.stats.bytes.load(Ordering::Relaxed),
        decode_us: sh.stats.decode_us_total.load(Ordering::Relaxed),
    };
    let prev = STATE.with(|s| s.borrow_mut().stats_last.replace(now));
    let cfg = *sh.config.lock().unwrap();
    let (vw, vh, _) = *sh.view.lock().unwrap();
    // Outside the literal below: its `sh.clock` guard temporary lives until the end of the
    // statement, and latency_tick() locks `sh.clock` too.
    let latency = latency_tick();
    let info = hud::HudInfo {
        host_name: host_name.to_string(),
        status: status.clone(),
        video: (cfg.width, cfg.height),
        udp_video: sh.stats.udp_video.load(Ordering::Relaxed),
        codec: cfg.codec.name().to_string(),
        chroma: cfg.chroma_name().to_string(),
        decoder: sh.decoder_desc.lock().unwrap().clone(),
        rates: prev.map(|p| hud::rates(&p, &now)).unwrap_or_default(),
        rtt_ms: sh.clock.lock().unwrap().as_ref().and_then(|c| c.lock().unwrap().last_rtt_ms),
        mode: Some(current_mode()),
        showing_sharp: sh.stats.showing_sharp.load(Ordering::Relaxed) == 1,
        sharp_frames: sh.stats.sharp.load(Ordering::Relaxed),
        rect_frames: sh.stats.rect_frames.load(Ordering::Relaxed),
        decode_errors: sh.stats.decode_errors.load(Ordering::Relaxed),
        view: (vw, vh),
        keyboard_captured: !kb_released,
        audio: audio_hud(),
        latency,
        latency_test: sh.latency_test.load(Ordering::Relaxed),
        mac_display: {
            // "DELL U2723QE · 1920×1080 Retina (automatic)": which Mac display (§3.5) and its mode (§3.3).
            let name = sh.displays.lock().unwrap().as_ref().map(|d| d.name(d.streamed));
            let mode = sh.display_info.lock().unwrap().map(|d| format!("{} ({})", d.describe(), menu_model::display_pref_name(d.preference)));
            match (name, mode) {
                (Some(n), Some(m)) => Some(format!("{n} · {m}")),
                (n, m) => n.or(m),
            }
            .filter(|_| status.is_none())
        },
    };
    let lines = hud::lines(&info);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.last_hud = lines.clone();
        s.hud_sent = Some(true);
    });
    render_cmd(RenderCmd::Hud(Some(lines)));
}

/// Finalize latency records, send the viewer's breakdown to the host every 2 s (§3.4), and in
/// test mode log it every 10 s. Returns the HUD summary once the host sends FrameTiming.
fn latency_tick() -> Option<crate::latency::Summary> {
    let sh = &ui().shared;
    let clock = sh.clock.lock().unwrap().clone();
    let mut l = sh.latency.lock().unwrap();
    match &clock {
        Some(c) => {
            let c = c.lock().unwrap();
            l.tick(now_us(), c.offset_us.is_some().then_some(&*c));
            // Only the latency test report reads it.
            if sh.latency_test.load(Ordering::Relaxed) {
                *sh.clock_info.lock().unwrap() = format!(
                    "{{\"min_rtt_ms\":{},\"drift_ppm\":{:.2},\"window_samples\":{}}}",
                    crate::util::json_opt(c.min_rtt_us().map(|u| u as f64 / 1000.0)),
                    c.drift_ppm(),
                    c.window_samples()
                );
            }
        }
        None => l.tick(now_us(), None),
    }
    if !l.host_timing_seen {
        return None;
    }
    let summary = l.summary();
    let report = l.report();
    drop(l);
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
fn set_hud_on(hwnd: HWND, on: bool) {
    STATE.with(|s| s.borrow_mut().hud_on = on);
    let sh = &ui().shared;
    sh.hud_on.store(on, Ordering::Relaxed);
    sh.sync_latency_enable();
    update_title(hwnd);
}

fn toast(text: impl Into<String>) {
    render_cmd(RenderCmd::Toast(text.into()));
}

/// Run a hotkey / tray / test action on the UI thread.
fn do_action(hwnd: HWND, a: Action) {
    let sh = &ui().shared;
    match a {
        Action::ToggleHud => {
            let on = !STATE.with(|s| s.borrow().hud_on);
            ui().store.lock().unwrap().update(|c| c.hud = on);
            set_hud_on(hwnd, on);
            toast(if on { "Stats overlay on" } else { "Stats overlay off" });
        }
        Action::CycleMode => {
            let cur = current_mode();
            let next = hotkeys::next_mode(cur, sh.has444);
            if next == cur {
                toast("Only Fast mode — this PC can't decode HEVC 4:4:4");
                return;
            }
            set_mode(hwnd, next);
        }
        Action::OpenMenu => open_menu(hwnd, menu::Anchor::Cursor),
        Action::ToggleFullscreen => {
            STATE.with(|s| s.borrow_mut().placement_hold = false);
            toggle_fullscreen(hwnd);
            schedule_view_check(hwnd);
            remember_placement(hwnd);
            toast(if is_fullscreen() { "Fullscreen — F11 or Ctrl+Alt+Shift+F to exit" } else { "Windowed" });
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
                toast("Keyboard released — shortcuts go to Windows · Ctrl+Alt+Shift+K to recapture");
            } else {
                if STATE.with(|s| s.borrow().focused) {
                    install_hook();
                }
                sync_locks(true); // Caps Lock may have changed while Windows had the keyboard
                toast(format!("Keyboard captured — shortcuts go to {}", HostType::the(host_type())));
            }
            update_title(hwnd);
        }
        Action::RequestKeyframe => {
            if connected() {
                send(ClientMsg::RequestKeyframe);
                toast("Keyframe requested");
            } else {
                toast("Not connected");
            }
        }
        Action::ToggleMute => toggle_mute(hwnd),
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
        Action::NextDisplay => cycle_display(1),
        Action::PrevDisplay => cycle_display(-1),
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
            update_title(hwnd);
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

/// Ctrl+Alt+Shift+→/←: stream the next/previous Mac display (§3.5). The host answers with
/// DisplayChanged, whose toast replaces this one.
fn cycle_display(step: i32) {
    if !connected() {
        toast("Not connected");
        return;
    }
    let st = ui().shared.displays.lock().unwrap().clone();
    match st {
        None => toast(format!("Can't switch displays — update Glide on {}", HostType::the(host_type()))),
        Some(st) => match st.cycle(step) {
            Some(id) => select_display(id, &st),
            None => toast(format!("There is only one display (“{}”)", st.name(st.streamed))),
        },
    }
}

/// Connection bar label while connected: the host, plus the streamed Mac display when it has
/// several, behind a key while this PC's security keys are forwarded (SECURITY_KEYS.md §7.2
/// requirement 6).
fn refresh_bar_label(hwnd: HWND) {
    let host = ui().shared.host_name.lock().unwrap().clone();
    let st = ui().shared.displays.lock().unwrap().clone();
    cbar::set_label(hwnd, &displays::bar_label(&host, st.as_ref()), true);
    // Security keys in use there, and USB devices attached (USB_REDIRECTION.md §2.2).
    cbar::set_marks(hwnd, seckey::forwarding(), usb::attached_count());
}

/// In front of the window title while security keys are forwarded.
const SECKEY_MARK: &str = "\u{1F511} ";
/// In front of them while this PC's USB devices are attached to the Mac.
const USB_MARK: &str = "\u{1F50C} ";

/// Ask the host to stream display `id` (0 = its default).
fn select_display(id: u32, st: &DisplayState) {
    crate::viewer_log!("display: SelectDisplay {id}");
    send(ClientMsg::SelectDisplay { display_id: id });
    toast(if id == 0 { "Switching to the main display…".to_string() } else { format!("Switching to “{}”…", st.name(id)) });
}

/// Switch the stream mode (SetMode), remembered in the config and used for reconnects.
fn set_mode(hwnd: HWND, next: Mode) {
    switch_mode(hwnd, next, true);
}

/// `set_mode`; `persist` false when the config already says what to use (Settings: Automatic).
fn switch_mode(hwnd: HWND, next: Mode, persist: bool) {
    let sh = &ui().shared;
    if next != Mode::Fast && !sh.has444 {
        toast("Only Fast mode — this PC can't decode HEVC 4:4:4");
        return;
    }
    sh.mode.store(next as u8, Ordering::Relaxed);
    sh.stats.showing_sharp.store(0, Ordering::Relaxed);
    if persist {
        ui().store.lock().unwrap().update(|c| c.set_mode(next));
    }
    if connected() {
        crate::viewer_log!("mode -> {} (SetMode)", next.name());
        send(ClientMsg::SetMode { mode: next as u8, bitrate_kbps: 0, max_fps: 0 });
        toast(format!("Mode: {}", hotkeys::mode_label(next)));
    } else {
        toast(format!("Mode: {} — applies when connected", hotkeys::mode_label(next)));
    }
    update_title(hwnd);
}

// ------------------------------------------------------------------ context menu

/// The menu's state. `popup`: for the Glide menu about to open, the one build whose USB device
/// indexes `Cmd::UsbDevice` refers to (other builds don't replace that list).
fn menu_state(popup: bool) -> menu_model::MenuState {
    let sh = &ui().shared;
    STATE.with(|s| {
        let s = s.borrow();
        menu_model::MenuState {
            host_name: sh.host_name.lock().unwrap().clone(),
            host_type: host_type(),
            connected: connected(),
            paused: sh.paused.load(Ordering::Relaxed),
            mode: Some(current_mode()),
            stream_resolution: ui().store.lock().unwrap().config.stream_resolution(),
            has444: sh.has444,
            display: *sh.display_info.lock().unwrap(),
            audio_muted: sh.audio.as_ref().map(|a| a.muted()),
            clipboard_on: clipboard::is_active(),
            hud: s.hud_on,
            fullscreen: s.fullscreen_saved.is_some(),
            keyboard_released: s.kb_released,
            bar_pinned: cbar::pinned(),
            files_on: files::enabled(),
            file_transfer: host_receives_files(),
            file_pull: files::peer_flags().is_some_and(|f| f & protocol::FILE_CAPS_SEND != 0),
            files_busy: files::busy(),
            latency_test: sh.latency_test.load(Ordering::Relaxed),
            displays: sh.displays.lock().unwrap().clone(),
            ctrl_as_cmd: ui().ctrl_as_cmd.load(Ordering::Relaxed),
            natural_scrolling: ui().natural_scrolling.load(Ordering::Relaxed),
            relative_mouse: (connected() && sh.input_caps.load(Ordering::Relaxed) & protocol::INPUT_CAPS_RELATIVE != 0).then_some(s.relative),
            security_keys: seckey::menu_item(),
            usb: usb::menu(popup),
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
    let items = menu_model::build(&menu_state(true));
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
            set_mode(hwnd, m);
        }
        return;
    }
    if let Some(r) = c.stream_resolution() {
        if r != ui().store.lock().unwrap().config.stream_resolution() {
            set_stream_resolution(hwnd, r, true);
        }
        return;
    }
    if let Some(p) = c.display_pref() {
        if connected() {
            send(ClientMsg::SetDisplayPreference { mode: p });
            toast(format!("Mac display: {}", menu_model::display_pref_name(p)));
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
        Cmd::ToggleMute => toggle_mute(hwnd),
        Cmd::ToggleClipboard => toggle_clipboard(hwnd),
        Cmd::ToggleHud => do_action(hwnd, Action::ToggleHud),
        Cmd::LatencyTest => do_action(hwnd, Action::LatencyTest),
        Cmd::ToggleFullscreen => do_action(hwnd, Action::ToggleFullscreen),
        Cmd::ToggleKeyboard => do_action(hwnd, Action::ToggleKeyboardCapture),
        Cmd::RefreshPicture => do_action(hwnd, Action::RequestKeyframe),
        Cmd::Reconnect => do_action(hwnd, Action::Reconnect),
        Cmd::Disconnect => set_paused(hwnd, true),
        Cmd::Connect => set_paused(hwnd, false),
        Cmd::PinBar => {
            let pinned = !cbar::pinned();
            cbar::set_pinned(hwnd, pinned);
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
        Cmd::NextDisplay => cycle_display(1),
        Cmd::PrevDisplay => cycle_display(-1),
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
        Cmd::ToggleRelativeMouse => do_action(hwnd, Action::ToggleRelativeMouse),
        Cmd::UsbDevice(i) => usb::select(i as usize),
        Cmd::UsbInstall => usb::install(hwnd),
        Cmd::UsbRepair => usb::repair(hwnd),
        Cmd::UsbStopSharing => usb::stop_sharing_cmd(hwnd),
        Cmd::ToggleSecurityKeys => {
            // The indicator follows with the driver's `Notice::Changed`.
            if let Some(t) = seckey::toggle() {
                toast(t);
            }
        }
        Cmd::ToggleCtrlAsCmd => {
            let on = !ui().ctrl_as_cmd.load(Ordering::Relaxed);
            // Held keys were sent with the old mapping: release them before switching.
            release_all(hwnd);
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

/// Menu → Clipboard sync: on/off at runtime, persisted. Turning it on mid-session reconnects if
/// this connection didn't negotiate clipboard sync (ClientHello only advertises it while on).
fn toggle_clipboard(hwnd: HWND) {
    let on = !clipboard::is_active();
    clipboard::set_active(hwnd, on);
    ui().store.lock().unwrap().update(|c| c.clipboard = on);
    if on && connected() && !clipboard::negotiated() {
        toast("Clipboard sync on — reconnecting to enable it");
        do_action(hwnd, Action::Reconnect);
    } else {
        toast(if on { "Clipboard sync on" } else { "Clipboard sync off" });
    }
}

/// Tray "Disconnect" / "Connect".
fn set_paused(hwnd: HWND, paused: bool) {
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
    update_title(hwnd);
}

/// Leave the paused state (Connect, Enter / click, the reconnect hotkey or menu item). The first
/// resume after a paused start opens the inbound pairing window that startup deferred.
fn resume(sh: &Shared) {
    sh.paused.store(false, Ordering::Relaxed);
    sh.wake_session();
    if sh.open_pairing_on_connect.swap(false, Ordering::Relaxed) {
        sh.inbound_pairing.lock().unwrap().open(Instant::now());
    }
}

/// The status line while paused: whom Connect reaches, and how.
fn paused_status(target: &Target, shared: &Shared, ever_connected: bool) -> String {
    match target {
        Target::Listen(port) => crate::signin::paused_status(crate::signin::PausedTarget::Listen(*port)),
        Target::Connect(_) | Target::Both { .. } => {
            let name = if ever_connected { shared.host_name.lock().unwrap().clone() } else { shared.connect_label.clone() };
            crate::signin::paused_status(crate::signin::PausedTarget::Mac(&name))
        }
    }
}

/// Save the window's normal rect, maximized and fullscreen state for its current monitor.
fn remember_placement(hwnd: HWND) {
    if STATE.with(|s| s.borrow().placement_hold) {
        return;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return;
        }
        let Some(mon) = placement::monitor_desc(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) else { return };
        let (fs, saved_wp, normal) = STATE.with(|s| {
            let s = s.borrow();
            (s.fullscreen_saved.is_some(), s.fullscreen_saved.map(|f| f.1), s.normal_rect)
        });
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
            config::record_placement(c, &mon, placement::rect(normal), maximized, fs);
        });
    }
}

/// Track the normal (restored, windowed) rect as the window moves/resizes.
fn track_normal_rect(hwnd: HWND) {
    unsafe {
        if is_fullscreen() || IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            return;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            STATE.with(|s| s.borrow_mut().normal_rect = Some(r));
        }
    }
}

/// Session thread → UI thread: show the pairing dialog, answer on `reply`.
struct PairRequest {
    prompt: PairPrompt,
    cancel: Arc<AtomicBool>,
    reply: mpsc::Sender<bool>,
}

/// The session thread's pairing UI, so an org policy change can dismiss an open pairing dialog.
static GUI_PAIRING: Mutex<Option<Arc<GuiPairing>>> = Mutex::new(None);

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
fn show_pairing(hwnd: HWND, req: PairRequest) {
    let p = &req.prompt;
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
        note: "Confirm there as well. If the codes differ, choose Cancel: something is intercepting the connection.".into(),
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
    let about = format!("{target}\n\nThis PC stops trusting its key. To connect again you pair again: allow pairing on that computer (on a Mac: Glide → Pair New Viewer…), then compare the code on both screens.\n\nAlso remove this PC there (on a Mac: Glide → Paired Viewers) if you are retiring it.");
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
            crate::viewer_log!("warning: unpair of {target} not saved: {e}");
            prompt::say(Some(hwnd), Mark::Attention, "This couldn’t be saved", &format!("Glide stopped trusting “{name}” for now, but it will be trusted again the next time Glide starts.\n\n{e}"));
            None
        }
    };
    if ui().shared.listening {
        let mut old = Vec::new();
        ui().store.lock().unwrap().update(|c| old = std::mem::take(&mut c.allowed_peers));
        if !old.is_empty() {
            crate::viewer_log!("also forgot pinned host IPs {old:?}");
        }
    }
    crate::viewer_log!("unpaired {target}: {:?}", had.map(|p| p.key));
    ui().shared.repair.store(false, Ordering::Relaxed);
    // Pairing again from the Mac must work right away (the toast says to).
    ui().shared.inbound_pairing.lock().unwrap().open(Instant::now());
    if let Some(s) = ui().shared.sender.lock().unwrap().clone() {
        ui().shared.reconnect.store(true, Ordering::Relaxed);
        close_connection(s, LocalClose::ForgetHost, None);
    }
    toast(format!("Forgot “{name}” — pair again from the Mac (Pair New Viewer…)"));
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

/// A session started: stamp the active saved connection's "last used" (Connections window, tray
/// order). Only when this viewer's target *is* that connection: a host given on the command line
/// overrides it for this run, and must not make another entry look recently used.
fn record_last_use(pin_target: &str) {
    let mut store = ui().store.lock().unwrap();
    let c = &store.config;
    if crate::connections::active(c).map(|s| s.pin_key(c.listen_port)).as_deref() == Some(pin_target) {
        store.update(|c| crate::connections::touch_active(c, std::time::SystemTime::now()));
    }
}

/// Tray "Allow the Mac to pair" (and Set up…): (re)open this PC's inbound pairing window, so a
/// Mac that connects to this PC may start pairing for the next `INBOUND_PAIRING_WINDOW`.
fn allow_inbound_pairing(announce: bool) {
    ui().shared.inbound_pairing.lock().unwrap().open(Instant::now());
    let mins = peers::INBOUND_PAIRING_WINDOW.as_secs() / 60;
    crate::viewer_log!("inbound pairing allowed for {mins} min");
    if announce {
        toast(format!("The Mac can pair with this PC for {mins} minutes: on the Mac choose Glide → Pair New Viewer…"));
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
fn toggle_mute(hwnd: HWND) {
    let Some(a) = &ui().shared.audio else {
        toast("Audio is off (--no-audio or config \"audio\": false)");
        return;
    };
    let muted = a.set_muted(!a.muted());
    crate::viewer_log!("audio: {}", if muted { "muted" } else { "unmuted" });
    send(ClientMsg::AudioEnable { enabled: !muted });
    ui().store.lock().unwrap().update(|c| c.audio_muted = muted);
    toast(if muted { "Audio muted" } else { "Audio on" });
    update_title(hwnd);
}

fn audio_hud() -> Option<hud::AudioHud> {
    let a = ui().shared.audio.as_ref()?;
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

fn render_cmd(c: RenderCmd) {
    ui().render_tx.send(c);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if UI.get().is_none() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    match msg {
        WM_SIZE => {
            let (w, h) = ((lparam.0 & 0xFFFF) as u32, ((lparam.0 >> 16) & 0xFFFF) as u32);
            if w > 0 && h > 0 {
                render_cmd(RenderCmd::Resize(w, h));
            }
            schedule_view_check(hwnd);
            track_normal_rect(hwnd);
            if wparam.0 as u32 == SIZE_MAXIMIZED {
                STATE.with(|s| s.borrow_mut().placement_hold = false);
            }
            SetTimer(Some(hwnd), PLACEMENT_TIMER, 1000, None);
            if relative() {
                confine_cursor(hwnd);
            }
            LRESULT(0)
        }
        WM_ENTERSIZEMOVE => {
            // A resize drag: no ViewSize until it ends (the host rebuilds its display each time).
            STATE.with(|s| s.borrow_mut().view_debounce.set_dragging(true));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOVE | WM_DISPLAYCHANGE | WM_EXITSIZEMOVE => {
            if msg == WM_EXITSIZEMOVE {
                STATE.with(|s| s.borrow_mut().view_debounce.set_dragging(false));
            }
            if msg != WM_MOVE {
                // The shell can reposition windows during dock/undock or an RDP switch.
                STATE.with(|s| s.borrow_mut().placement_hold = msg == WM_DISPLAYCHANGE);
            }
            if relative() {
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
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == LOCK_TIMER => {
            let _ = KillTimer(Some(hwnd), LOCK_TIMER);
            sync_locks(false);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == DESKTOP_TIMER => {
            check_ui_stall();
            check_input_desktop(hwnd);
            // Windows resets the cursor clip (Ctrl+Alt+Del, UAC, another app's ClipCursor): put
            // it back, or the hidden cursor wanders out of the window.
            if relative() && STATE.with(|s| s.borrow().focused) && !MENU_OPEN.load(Ordering::Relaxed) {
                confine_cursor(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_INPUTCAPS => {
            STATE.with(|s| s.borrow_mut().sent_locks = None);
            sync_locks(true);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PLACEMENT_TIMER => {
            let _ = KillTimer(Some(hwnd), PLACEMENT_TIMER);
            remember_placement(hwnd);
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
                set_paused(hwnd, false);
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
                show_pairing(hwnd, req);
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
                audio: ui().shared.audio.as_ref().map(|a| a.muted()),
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
                Some(tray::MenuCmd::Connect) => set_paused(hwnd, false),
                Some(tray::MenuCmd::Disconnect) => set_paused(hwnd, true),
                Some(tray::MenuCmd::Reconnect) => do_action(hwnd, Action::Reconnect),
                Some(tray::MenuCmd::ToggleHud) => do_action(hwnd, Action::ToggleHud),
                Some(tray::MenuCmd::Settings) => super::settings::show(hwnd),
                Some(tray::MenuCmd::ToggleMute) => toggle_mute(hwnd),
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
            render_cmd(RenderCmd::Redraw);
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
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL if MENU_OPEN.load(Ordering::Relaxed) || cbar::cursor_hit(hwnd) => LRESULT(0),
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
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
            on_raw_input(lparam);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                let (x, y, w, h) = video_rect(hwnd);
                let inside = pt.x >= x && pt.x < x + w && pt.y >= y && pt.y < y + h;
                if relative() {
                    SetCursor(None);
                } else if inside && !cbar::hit(hwnd, pt.x, pt.y) {
                    SetCursor(current_cursor(hwnd));
                } else {
                    SetCursor(LoadCursorW(None, IDC_ARROW).ok());
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE;
            set_focus_state(hwnd, active);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_KILLFOCUS => {
            set_focus_state(hwnd, false);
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
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_EXITMENULOOP => {
            MENU_OPEN.store(false, Ordering::Relaxed);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SYSCOMMAND if Cmd::from_id((wparam.0 & 0xFFF0) as u32).is_some() => {
            run_menu_cmd(hwnd, Cmd::from_id((wparam.0 & 0xFFF0) as u32).unwrap());
            LRESULT(0)
        }
        WM_INITMENU => {
            // The system menu is about to open: refresh the Glide items' check marks.
            menu::refresh_system_menu(hwnd, &menu_model::system_items(&menu_state(false)));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == cbar::BAR_TIMER => {
            cbar::on_timer(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TITLE_TIMER => {
            update_title(hwnd);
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
                        if connected() {
                            refresh_bar_label(hwnd);
                        }
                        update_title(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        usb::WM_APP_USB => {
            for n in super::uimsg::take::<Vec<usb::Notice>>(hwnd, usb::WM_APP_USB).unwrap_or_default() {
                match n {
                    usb::Notice::Toast(t) => toast(t),
                    usb::Notice::Changed => {
                        if connected() {
                            refresh_bar_label(hwnd);
                        }
                        update_title(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        files::WM_APP_FILES => {
            let tray = STATE.with(|s| s.borrow().tray.clone());
            for n in files::take_notices() {
                crate::viewer_log!("files: {}", n.toast);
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
                let st = menu_state(false);
                crate::viewer_log!("context menu:\n{}", menu_model::to_text(&menu_model::build(&st)));
                crate::viewer_log!("system menu additions:\n{}", menu_model::to_text(&menu_model::system_items(&st)));
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(r) = (lparam.0 as *const RECT).as_ref() {
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top), SWP_NOZORDER | SWP_NOACTIVATE);
            }
            cbar::dpi_changed(hwnd);
            schedule_view_check(hwnd);
            LRESULT(0)
        }
        WM_APP_CURSOR => {
            apply_cursor_if_inside(hwnd);
            LRESULT(0)
        }
        WM_APP_CLOSED => {
            update_title(hwnd);
            LRESULT(0)
        }
        WM_APP_DISCONNECTED => {
            // No stuck keys/buttons: drop all local held state (the host side is gone anyway).
            ui().shared.input_caps.store(0, Ordering::Relaxed);
            set_relative(hwnd, false);
            release_all(hwnd);
            let host = ui().shared.host_name.lock().unwrap().clone();
            cbar::set_label(hwnd, &format!("{host} — disconnected"), false);
            {
                let mut c = ui().shared.cursor.lock().unwrap();
                c.visible = true;
            }
            apply_cursor_if_inside(hwnd);
            update_title(hwnd);
            LRESULT(0)
        }
        WM_APP_DISPLAYS => {
            // Not yet (or no longer) connected: WM_APP_CONNECTED sets it, or "— disconnected" stays.
            if connected() {
                refresh_bar_label(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_FOCUS => {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            LRESULT(0)
        }
        WM_APP_PICK => {
            // Still waiting for a choice (not connected from the window in the meantime).
            if paused_idle() {
                manage_connections(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_CONFIG_WARNING => {
            if let Some(message) = super::uimsg::take::<String>(hwnd, WM_APP_CONFIG_WARNING) {
                prompt::say(Some(hwnd), Mark::Attention, "A setting needs your attention", &message);
            }
            LRESULT(0)
        }
        WM_APP_CONNECTED => {
            // A new host process may reuse cursor shape ids: drop cached HCURSORs.
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                for (_, c) in s.cursor_cache.drain() {
                    destroy_cursor(c);
                }
                s.keys.reset();
                s.sent_locks = None;
                s.last_move = None;
                s.stats_last = None;
            });
            // InputCaps may have arrived before the connection was published (WM_APP_INPUTCAPS then
            // found nothing to send on).
            sync_locks(false);
            // The hello carried the view at connect time; re-check in case the window moved since.
            check_view(hwnd);
            apply_cursor_if_inside(hwnd);
            update_title(hwnd);
            refresh_bar_label(hwnd);
            let host = ui().shared.host_name.lock().unwrap().clone();
            let paired = ui().shared.just_paired.lock().unwrap().take();
            match (paired, ui().shared.just_pinned.lock().unwrap().take()) {
                (Some(fp), _) => toast(format!("Paired with {host} (key {fp}) — connected")),
                (None, Some(note)) => toast(format!("Connected to {host} · {note}")),
                (None, None) => toast(format!("Connected to {host}")),
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            set_focus_state(hwnd, false);
            remember_placement(hwnd);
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

fn post(hwnd_raw: isize, m: u32) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), m, WPARAM(0), LPARAM(0));
    }
}

fn set_status(shared: &Shared, tx: &RenderQueue<RenderCmd>, hwnd_raw: isize, text: Option<String>) {
    let changed = {
        let mut st = shared.status.lock().unwrap();
        let c = *st != text;
        *st = text.clone();
        c
    };
    if changed {
        if let Some(t) = &text {
            crate::viewer_log!("status: {t}");
        }
        tx.send(RenderCmd::Status(text));
        post(hwnd_raw, WM_APP_CLOSED); // refresh title
    }
}

/// Sleep up to `d`. Returns true if quit was requested, false once `d` has passed or anything
/// else called `wake_session` (pause/resume, managed-session progress): callers re-check their
/// state either way. Blocks on `session_wake` instead of polling.
fn sleep_or_quit(shared: &Shared, d: Duration) -> bool {
    let end = Instant::now() + d;
    let mut g = shared.session_wake.0.lock().unwrap();
    let gen = *g;
    loop {
        // Checked under the lock: a notifier stores first, then bumps the generation under the
        // lock, so a change made after this check still ends the wait below.
        if shared.quit.load(Ordering::Relaxed) {
            return true;
        }
        if *g != gen {
            return false;
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        g = shared.session_wake.1.wait_timeout(g, left).unwrap().0;
    }
}

/// Connect/listen forever; run one connection at a time; survive disconnects and auth failures.
/// Both mode: TCP connect timeout for each dial (then the listener gets its turn).
const BOTH_DIAL_TIMEOUT: Duration = Duration::from_millis(1500);
/// Both mode: how long to wait for the Mac to dial in after a dial attempt found nobody.
const BOTH_ACCEPT_WAIT: Duration = Duration::from_secs(2);
/// How long a connection refused by admission control stays mentioned in the status line.
const REFUSAL_SHOWN: Duration = Duration::from_secs(60);

/// What one round of the session loop produced.
enum Attempt {
    /// A connection authenticated (`inbound`: the Mac dialed this PC).
    Connected { conn: Connection, inbound: bool },
    /// The Mac (or something) dialed in and the handshake failed: keep listening.
    InboundFailed(ConnectError),
    /// Dialing the Mac got as far as a handshake (or a name lookup) and failed.
    DialFailed(ConnectError),
    /// Both mode: nobody answered at the address and nobody dialed in.
    NoAnswer(ConnectError),
    /// Interrupted (pause): go round again.
    Again,
    Quit,
}

fn session_thread(mut connector: Connector, shared: Arc<Shared>, tx: Arc<RenderQueue<RenderCmd>>, hwnd_raw: isize) {
    let mut incoming = connector.incoming.take();
    let mut listener: Option<std::net::TcpListener> = None;
    // Both mode: why the listener isn't up (shown in the status line); retried every round.
    let mut listen_problem: Option<String> = None;
    // Prefix shown in front of the waiting text (e.g. last error).
    let mut note: Option<String> = None;
    let mut ever_connected = false;
    // Listen mode: per-IP backoff after failed handshakes.
    let mut backoff = peers::Backoff::default();
    let pairing: Arc<GuiPairing> = Arc::new(GuiPairing { hwnd: hwnd_raw, cancel: Mutex::new(None) });
    *GUI_PAIRING.lock().unwrap() = Some(pairing.clone());
    // The last connection admission control dropped, and when: stays in the status line for a
    // while (both mode rewrites the status every round).
    let last_refused: std::cell::RefCell<Option<(String, Instant)>> = std::cell::RefCell::new(None);
    // Cached Tailscale status for Tailscale-first dial resolution (refreshed periodically).
    let mut ts_cache: Option<(Instant, Option<crate::tailscale::Status>)> = None;
    // A substituted Tailscale address that connected but failed before authenticating: dial the
    // saved address only, for the rest of this session thread (net::try_substitutes).
    let mut skip_substitute = false;
    loop {
        if shared.quit.load(Ordering::Relaxed) {
            return;
        }
        // Managed mode (Glide Cloud): a relayed session runs once, never redialed.
        if let Some(ms) = super::managed::take_pending() {
            listener = None;
            shared.paused.store(false, Ordering::Relaxed);
            if run_managed(ms, &connector, &shared, &tx, hwnd_raw, &pairing) {
                return;
            }
            note = None;
            continue;
        }
        if let Some(line) = super::managed::status() {
            // A request in progress ("Waiting for Studio to approve…") or how the last one ended.
            listener = None;
            set_status(&shared, &tx, hwnd_raw, Some(line));
            if sleep_or_quit(&shared, Duration::from_millis(200)) {
                return;
            }
            continue;
        }
        if !super::managed::lan_allowed() {
            // LAN mode off (org setting or DisableLANMode): neither listen nor dial.
            listener = None;
            set_status(&shared, &tx, hwnd_raw, Some(super::managed::idle_line()));
            if sleep_or_quit(&shared, Duration::from_millis(500)) {
                return;
            }
            continue;
        }
        if shared.paused.load(Ordering::Relaxed) {
            // Tray "Disconnect": stop listening too, so the host can't reconnect until "Connect".
            listener = None;
            note = None;
            set_status(&shared, &tx, hwnd_raw, Some(paused_status(&connector.target, &shared, ever_connected)));
            if sleep_or_quit(&shared, Duration::from_millis(200)) {
                return;
            }
            continue;
        }
        shared.abort_accept.store(false, Ordering::Relaxed);
        let host = shared.host_name.lock().unwrap().clone();
        let waiting = match &connector.target {
            Target::Listen(port) => {
                if ever_connected {
                    format!("Waiting for {host} to reconnect…")
                } else {
                    format!("Waiting for host on port {port}…")
                }
            }
            Target::Connect(addr) => {
                if ever_connected {
                    format!("Reconnecting to {host}…")
                } else {
                    format!("Connecting to {addr}…")
                }
            }
            Target::Both { addr, .. } => {
                let label = if ever_connected { host.clone() } else { addr.clone() };
                match &listen_problem {
                    Some(p) => format!("Connecting to {label}… ({p})"),
                    None => format!("Connecting to {label}… (the Mac can also connect to this PC)"),
                }
            }
        };
        let text = match &note {
            Some(n) if n.ends_with('…') => n.clone(), // already a complete status line
            Some(n) => format!("{n} — {waiting}"),
            None => waiting.clone(),
        };
        let text = match last_refused.borrow().as_ref() {
            Some((line, at)) if at.elapsed() < REFUSAL_SHOWN => format!("{line} — {text}"),
            _ => text,
        };
        set_status(&shared, &tx, hwnd_raw, Some(text));

        // Trust state for this attempt: the pinned host key (if paired) and our identity.
        let may_pair = super::managed::local_pairing_allowed();
        let auth = Auth {
            identity: connector.identity.clone(),
            name: hello_name(&connector.hello),
            target: shared.pin_target.clone(),
            pinned: ui().store.lock().unwrap().config.pinned_key_or(&shared.pin_target, shared.pin_fallback.as_deref()),
            request_pairing: shared.repair.load(Ordering::Relaxed) && may_pair,
            pairing: pairing.clone(),
            inbound_pairing: {
                let sh = shared.clone();
                Arc::new(move || super::managed::local_pairing_allowed() && sh.inbound_pairing.lock().unwrap().is_open(Instant::now()))
            },
        };
        if auth.pinned.is_none() && !may_pair {
            // Not paired with this Mac, and the organization turned local pairing off.
            listener = None;
            set_status(&shared, &tx, hwnd_raw, Some(format!("Not paired with {host}, and your organization turned off pairing with new computers.")));
            if sleep_or_quit(&shared, Duration::from_secs(1)) {
                return;
            }
            continue;
        }
        let hello = hello_for(&connector.hello, &shared);
        // Admission control dropped a connection (wrong address, backing off): say so, instead of
        // leaving the user to wonder why the Mac can't connect.
        let refused = |line: String| {
            set_status(&shared, &tx, hwnd_raw, Some(format!("{line} — {waiting}")));
            *last_refused.borrow_mut() = Some((line, Instant::now()));
        };
        let attempt = match (incoming.take(), &connector.target) {
            (Some((conn, ip)), _) => inbound_connected(conn, ip, &shared),
            (None, Target::Listen(port)) => {
                if listener.is_none() {
                    match crate::net::bind_listener(*port) {
                        Ok(l) => {
                            crate::viewer_log!("listening on port {port}");
                            listener = Some(l);
                        }
                        Err(e) => {
                            note = Some(format!("Cannot listen on port {port}: {e}"));
                            if sleep_or_quit(&shared, Duration::from_secs(2)) {
                                return;
                            }
                            continue;
                        }
                    }
                }
                accept_round(listener.as_ref().unwrap(), &auth, &hello, &shared, &mut backoff, None, &refused)
            }
            (None, Target::Connect(addr)) => {
                let ts = cached_tailscale(&mut ts_cache, connector.prefer_tailscale);
                match dial(addr, Duration::from_secs(5), &auth, &hello, ts, connector.prefer_tailscale, &mut skip_substitute) {
                    Ok(conn) => Attempt::Connected { conn, inbound: false },
                    Err(e) => Attempt::DialFailed(e),
                }
            }
            (None, Target::Both { addr, port }) => {
                if listener.is_none() {
                    match crate::net::bind_listener(*port) {
                        Ok(l) => {
                            crate::viewer_log!("listening on port {port} (the Mac may connect too)");
                            listener = Some(l);
                            listen_problem = None;
                        }
                        Err(e) => {
                            if listen_problem.is_none() {
                                crate::viewer_log!("cannot listen on port {port}: {e}; dialing only");
                            }
                            listen_problem = Some(format!("port {port} is in use, so the Mac can't connect to this PC"));
                        }
                    }
                }
                let ts = cached_tailscale(&mut ts_cache, connector.prefer_tailscale);
                both_round(addr, listener.as_ref(), &auth, &hello, &shared, &mut backoff, &refused, ts, connector.prefer_tailscale, &mut skip_substitute)
            }
        };
        let (conn, inbound) = match attempt {
            Attempt::Quit => return,
            Attempt::Again => continue,
            Attempt::Connected { conn, inbound } => (conn, inbound),
            Attempt::InboundFailed(e) | Attempt::DialFailed(e) | Attempt::NoAnswer(e) if e.is_unknown_viewer() => {
                // The host no longer knows our key: ask to pair (same pinned host key) next time.
                crate::viewer_log!("connection attempt failed: {e}");
                shared.repair.store(true, Ordering::Relaxed);
                note = Some(e.user_message(&host));
                if sleep_or_quit(&shared, Duration::from_secs(2)) {
                    return;
                }
                continue;
            }
            Attempt::InboundFailed(e) if matches!(connector.target, Target::Both { .. }) && matches!(e, ConnectError::HostIsV1 | ConnectError::ClosedBeforeHandshake | ConnectError::Io(_)) => {
                // Both mode: usually a connection the Mac made while this PC was busy dialing,
                // already given up by the Mac (closed before its preamble). Not worth a message.
                crate::viewer_log!("inbound connection dropped: {e}");
                continue;
            }
            Attempt::InboundFailed(e) => {
                // Inbound peers are untrusted until their key checks out: keep listening.
                crate::viewer_log!("connection attempt failed: {e}");
                let label = match &connector.target {
                    Target::Listen(port) if !ever_connected => format!("the host on port {port}"),
                    _ => host.clone(),
                };
                let msg = e.user_message(&label);
                note = match &e {
                    ConnectError::HostKeyChanged { .. }
                    | ConnectError::Rejected(_)
                    | ConnectError::PairingCancelled
                    | ConnectError::PairingFailed(_)
                    | ConnectError::HostPairingClosed
                    | ConnectError::InboundPairingClosed { .. } => Some(msg),
                    _ if matches!(connector.target, Target::Both { .. }) => Some(format!("A connection attempt failed ({})", short_error(&msg))),
                    _ => Some(format!("A connection attempt failed ({}) — still waiting for {label}…", short_error(&msg))),
                };
                if sleep_or_quit(&shared, Duration::from_millis(200)) {
                    return;
                }
                continue;
            }
            Attempt::DialFailed(e) => {
                crate::viewer_log!("connection attempt failed: {e}");
                let label = match &connector.target {
                    Target::Connect(addr) | Target::Both { addr, .. } if !ever_connected => addr.clone(),
                    _ => host.clone(),
                };
                let msg = e.user_message(&label);
                let rate_limited = matches!(e, ConnectError::Refused { status: crate::handshake::ST_RATE_LIMITED, .. });
                // While rate-limited, keep showing why we got there (e.g. "not paired yet").
                if !(rate_limited && note.is_some()) {
                    note = Some(msg);
                }
                let retry = if matches!(e, ConnectError::Refused { .. }) { Duration::from_secs(5) } else { Duration::from_secs(2) };
                if sleep_or_quit(&shared, retry) {
                    return;
                }
                continue;
            }
            Attempt::NoAnswer(e) => {
                // Both mode: the round already waited for the Mac to dial in; go again at once.
                crate::viewer_log!("no connection yet: {e}");
                note = Some(format!("No answer from {} ({})", if ever_connected { host.clone() } else { connector.target.addr().unwrap_or_default() }, short_error(&e.to_string())));
                continue;
            }
        };
        if inbound {
            crate::viewer_log!("the Mac connected to this PC");
        }
        {
            // A pin found under the listen-mode fallback key moves to the address key, so the
            // pairing survives switching modes (and "Forget host" finds it).
            let mut st = ui().store.lock().unwrap();
            let fallback = shared.pin_fallback.clone();
            if let Some(fb) = fallback.as_deref() {
                if !conn.paired && !st.config.pinned_hosts.contains_key(&shared.pin_target) {
                    if let Some(p) = st.config.pinned_hosts.get(fb).cloned().filter(|p| p.key_bytes() == Some(conn.host_key)) {
                        let target = shared.pin_target.clone();
                        st.update(|c| {
                            c.pinned_hosts.insert(target, p);
                        });
                    }
                }
            }
        }
        if conn.paired && !super::managed::local_pairing_allowed() {
            // The organization turned pairing off while the codes were being compared.
            crate::viewer_log!("pairing was turned off by your organization while pairing; not pinning");
            drop(conn);
            note = Some("Your organization turned off pairing with new computers.".into());
            if sleep_or_quit(&shared, Duration::from_secs(1)) {
                return;
            }
            continue;
        }
        if conn.paired {
            let saved = ui().store.lock().unwrap().pin_host(&shared.pin_target, &conn.host_key, &conn.host_name);
            if let Err(e) = saved {
                crate::viewer_log!("warning: could not save the pairing: {e}");
                let notice = format!("Glide connected for this session, but could not save the pairing. You may need to pair again next time.\n\n{e}");
                let _ = super::uimsg::post(hwnd_raw, WM_APP_CONFIG_WARNING, notice);
            } else {
                *shared.just_paired.lock().unwrap() = Some(crate::handshake::fingerprint(&conn.host_key));
            }
            shared.repair.store(false, Ordering::Relaxed);
            // Like the Mac's window, one successful pairing closes this PC's inbound window.
            shared.inbound_pairing.lock().unwrap().close(Instant::now());
        }
        record_last_use(&shared.pin_target);
        ever_connected = true;
        *last_refused.borrow_mut() = None;
        let sk = SkSetup { usable: sk_usable(&connector.hello, None), usb: usb_usable(&hello, None), host_label: sk_host_label(&shared) };
        let reason = run_connection(conn, &shared, &tx, hwnd_raw, sk);
        match reason {
            None => return, // quitting
            Some(_) => {
                if shared.reconnect.swap(false, Ordering::Relaxed) || shared.paused.load(Ordering::Relaxed) {
                    note = None; // on purpose: reconnect right away (or pause)
                    continue;
                }
                note = Some("Connection lost".into());
                if let Target::Connect(_) = connector.target {
                    if sleep_or_quit(&shared, Duration::from_secs(2)) {
                        return;
                    }
                }
            }
        }
    }
}

/// Make the session thread drop what it is doing (a LAN connection, dialing, listening) so a
/// managed session can start (`managed::start`).
pub(super) fn begin_managed() {
    let sh = &ui().shared;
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
fn run_managed(
    ms: crate::cloud::viewer::ManagedSession,
    connector: &Connector,
    shared: &Arc<Shared>,
    tx: &Arc<RenderQueue<RenderCmd>>,
    hwnd_raw: isize,
    pairing: &Arc<GuiPairing>,
) -> bool {
    let crate::cloud::viewer::ManagedSession { stream, session_id, host_key, host_name, permissions, bridge } = ms;
    set_status(shared, tx, hwnd_raw, Some(format!("Connecting to {host_name} through Glide Cloud…")));
    let auth = Auth {
        identity: connector.identity.clone(),
        name: hello_name(&connector.hello),
        target: crate::cloud::relay_target(&session_id),
        pinned: Some(host_key),
        request_pairing: false,
        pairing: pairing.clone(),
        inbound_pairing: Arc::new(|| false),
    };
    let hello = match hello_for(&connector.hello, shared) {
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
    let mut conn = match Connection::from_stream(stream, &auth, &hello) {
        Ok(c) => c,
        Err(e) => {
            crate::viewer_log!("managed session {session_id}: {e}");
            bridge.close();
            let reason = bridge.close_reason().filter(|(c, _)| *c >= 4000).map(|(c, _)| crate::cloud::api::close::describe(c).to_string());
            let text = reason.unwrap_or_else(|| e.user_message(&host_name));
            if let Some(a) = super::managed::agent() {
                a.audit.client_error(Some(&session_id), "handshake", &e.to_string());
            }
            super::managed::ended(&session_id, false);
            super::managed::set_note(format!("Couldn't connect to {host_name}: {text}"));
            return false;
        }
    };
    conn.restrict(permissions);
    crate::viewer_log!("managed session {session_id} with {host_name}: {}", permissions_line(permissions));
    super::managed::set_active(Some(super::managed::Active { session_id: session_id.clone(), host_name: host_name.clone(), permissions }));
    // The dialog names the computer as Glide Cloud does, not as the host calls itself.
    let sk = SkSetup { usable: sk_usable(&hello, Some(&permissions)), usb: usb_usable(&hello, Some(&permissions)), host_label: host_name.clone() };
    let reason = run_connection(conn, shared, tx, hwnd_raw, sk);
    // `active` stays set until `managed::ended` below takes it: a quit meanwhile still finds the
    // session and reports its end (managed::shutdown).
    bridge.close();
    bridge.join();
    if let Some((c, _)) = bridge.close_reason().filter(|(c, _)| *c >= 4000) {
        crate::viewer_log!("managed session {session_id}: the relay closed it: {} ({c})", crate::cloud::api::close::describe(c));
    }
    let by_user = shared.paused.load(Ordering::Relaxed) || shared.reconnect.swap(false, Ordering::Relaxed) || super::managed::busy() || reason.is_none();
    super::managed::ended(&session_id, by_user);
    match reason {
        None => true,
        Some(r) => {
            let why = match bridge.close_reason() {
                Some((c, _)) if c >= 4000 => crate::cloud::api::close::describe(c).to_string(),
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

impl Target {
    /// The Mac's address, if the viewer dials.
    fn addr(&self) -> Option<String> {
        match self {
            Target::Connect(a) | Target::Both { addr: a, .. } => Some(a.clone()),
            Target::Listen(_) => None,
        }
    }
}

/// Lazily refresh Tailscale status at most once every 30 s while disconnected (on this session
/// thread, never the UI thread). None while LAN mode is off: a tailnet address is direct too.
fn cached_tailscale(cache: &mut Option<(Instant, Option<crate::tailscale::Status>)>, prefer_tailscale: bool) -> Option<&crate::tailscale::Status> {
    if !prefer_tailscale || !super::managed::lan_allowed() {
        *cache = None;
        return None;
    }
    let stale = cache.as_ref().is_none_or(|(at, _)| at.elapsed() >= Duration::from_secs(30));
    if stale {
        let st = crate::tailscale::probe_timeout(Duration::from_millis(800)).status().cloned();
        *cache = Some((Instant::now(), st));
    }
    cache.as_ref().and_then(|(_, st)| st.as_ref())
}

/// TCP connect (within `timeout`, the peer's Tailscale address first when enabled, then the
/// saved address) + handshake (`net::dial_candidates`).
fn dial(
    addr: &str,
    timeout: Duration,
    auth: &Auth,
    hello: &ClientMsg,
    ts: Option<&crate::tailscale::Status>,
    prefer_tailscale: bool,
    skip_substitute: &mut bool,
) -> Result<Connection, ConnectError> {
    let res = crate::tailscale::resolve_dial(addr, protocol::DEFAULT_PORT, ts, prefer_tailscale);
    crate::net::dial_candidates(&res.candidates, timeout, skip_substitute, |s| Connection::from_stream(s, auth, hello))
}

/// Accept one admitted peer (listen mode: wait forever; both mode: up to `wait`). `refused`
/// shows connections dropped by admission control in the status line.
fn accept_round(
    listener: &std::net::TcpListener,
    auth: &Auth,
    hello: &ClientMsg,
    shared: &Shared,
    backoff: &mut peers::Backoff,
    wait: Option<Duration>,
    refused: &dyn Fn(String),
) -> Attempt {
    let allowed = || ui().store.lock().unwrap().config.allowed_peers.clone();
    match peers::accept_admitted_within(listener, auth, hello, &shared.abort_accept, &allowed, backoff, crate::net::HANDSHAKE_TIMEOUT, wait, refused) {
        Ok(Some((conn, ip))) => inbound_connected(conn, ip, shared),
        Ok(None) if shared.quit.load(Ordering::Relaxed) => Attempt::Quit,
        Ok(None) => Attempt::Again, // paused, or `wait` ran out
        Err(e) => Attempt::InboundFailed(e),
    }
}

/// A Mac that dialed this PC authenticated (here, or in the app's hand-off, `Connector::incoming`).
fn inbound_connected(conn: Connection, ip: std::net::IpAddr, shared: &Shared) -> Attempt {
    // Trust on first use: pin the first host IP that authenticates; if the paired Mac (its pinned
    // key checked out) came from a new address, the pin follows it.
    let mut change = peers::PinChange::Unchanged;
    ui().store.lock().unwrap().update(|c| change = peers::pin_after_session(&mut c.allowed_peers, ip));
    let note = match change {
        peers::PinChange::Unchanged => None,
        peers::PinChange::Pinned => {
            crate::viewer_log!("pinned host {ip} (config allowed_peers); other IPs are now refused");
            Some(format!("pinned host {ip}"))
        }
        peers::PinChange::Moved { from } => {
            crate::viewer_log!("the paired Mac now connects from {ip} (was {from}); allowed_peers updated");
            Some(format!("the Mac's address changed to {ip}"))
        }
    };
    if note.is_some() {
        *shared.just_pinned.lock().unwrap() = note;
    }
    Attempt::Connected { conn, inbound: true }
}

/// One round of both mode, holding at most one connection: take a Mac that dialed in while we
/// were busy (it waits in the kernel backlog), else dial the Mac briefly, else give the Mac a
/// couple of seconds to dial in. Whichever direction the network allows connects.
fn both_round(
    addr: &str,
    listener: Option<&std::net::TcpListener>,
    auth: &Auth,
    hello: &ClientMsg,
    shared: &Shared,
    backoff: &mut peers::Backoff,
    refused: &dyn Fn(String),
    ts: Option<&crate::tailscale::Status>,
    prefer_tailscale: bool,
    skip_substitute: &mut bool,
) -> Attempt {
    if let Some(l) = listener {
        match accept_round(l, auth, hello, shared, backoff, Some(Duration::ZERO), refused) {
            Attempt::Again if !shared.paused.load(Ordering::Relaxed) => {}
            other => return other,
        }
    }
    let res = crate::tailscale::resolve_dial(addr, protocol::DEFAULT_PORT, ts, prefer_tailscale);
    let mut handshake = |s| Connection::from_stream(s, auth, hello);
    match crate::net::try_substitutes(&res.candidates, BOTH_DIAL_TIMEOUT, skip_substitute, &mut handshake) {
        Some(Ok(conn)) => return Attempt::Connected { conn, inbound: false },
        Some(Err(e)) => return Attempt::DialFailed(e),
        None => {}
    }
    let target = res.candidates.last().map(String::as_str).unwrap_or(addr);
    let no_answer = match crate::net::tcp_connect(target, BOTH_DIAL_TIMEOUT) {
        Ok(stream) => {
            return match Connection::from_stream(stream, auth, hello) {
                Ok(conn) => Attempt::Connected { conn, inbound: false },
                Err(e) => Attempt::DialFailed(e),
            }
        }
        Err(e @ ConnectError::Resolve(_)) => return Attempt::DialFailed(e),
        Err(e) => e,
    };
    match listener {
        Some(l) => match accept_round(l, auth, hello, shared, backoff, Some(BOTH_ACCEPT_WAIT), refused) {
            Attempt::Again if !shared.paused.load(Ordering::Relaxed) => Attempt::NoAnswer(no_answer),
            other => other,
        },
        None => {
            if sleep_or_quit(shared, BOTH_ACCEPT_WAIT) {
                return Attempt::Quit;
            }
            Attempt::NoAnswer(no_answer)
        }
    }
}

/// The viewer name sent in msg3 (= ClientHello's client_name).
fn hello_name(hello: &ClientMsg) -> String {
    match hello {
        ClientMsg::ClientHello { client_name, .. } => client_name.clone(),
        _ => "glide-viewer".into(),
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
            let codec_caps = crate::clipboard::viewer_caps(*codec_caps, clipboard);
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

/// ClientHello with the current view size and monitor refresh (the window may have changed).
fn hello_for(template: &ClientMsg, shared: &Shared) -> ClientMsg {
    match template {
        ClientMsg::ClientHello { version, codec_caps, client_name, .. } => {
            let (w, h, fps) = *shared.view.lock().unwrap();
            *shared.sent_view.lock().unwrap() = (w, h);
            // Clipboard sync is advertised only while the user switch is on (menu → Clipboard sync).
            let codec_caps = crate::clipboard::viewer_caps(*codec_caps, clipboard::is_active());
            // USB redirection (bit 18) as Settings has it now, not as it was at launch. A Glide
            // Cloud session drops the bit again (`run_managed`).
            // The DisableUSBRedirection policy turns it off whatever Settings say.
            let usb_on = ui().store.lock().unwrap().config.usb_redirection && !usb::policy().disabled;
            let codec_caps = crate::usb::viewer_caps(codec_caps, usb_on, None);
            ClientMsg::ClientHello {
                version: *version,
                codec_caps: codec_caps | keyboard_caps(HWND(shared.hwnd.load(Ordering::Relaxed) as *mut _)),
                view_w: w,
                view_h: h,
                // The mode may have been changed with Ctrl+Alt+Shift+M since startup.
                mode: shared.mode.load(Ordering::Relaxed),
                max_fps: fps,
                client_name: client_name.clone(),
            }
        }
        other => other.clone(),
    }
}

fn short_error(e: &str) -> String {
    let e = e.split(" (os error").next().unwrap_or(e);
    if e.chars().count() > 80 { e.chars().take(80).collect::<String>() + "…" } else { e.to_string() }
}

/// Security-key forwarding and USB redirection for one connection (`win::seckey`, `win::usb`).
struct SkSetup {
    /// Kinds this connection may use (`sk_usable`).
    usable: u32,
    /// USB redirection may run (`usb_usable`).
    usb: bool,
    /// The host as this viewer knows it (`sk_host_label`, or Glide Cloud's name).
    host_label: String,
}

/// The security-key kinds a connection may use (PROTOCOL.md §7.2, §7.7): none unless its
/// ClientHello carried bit 17; then what config `security_keys` and the session's permissions
/// (`perms`, None for a LAN session) allow, of what is implemented.
fn sk_usable(hello: &ClientMsg, perms: Option<&crate::cloud::Permissions>) -> u32 {
    match hello {
        ClientMsg::ClientHello { codec_caps, .. } if codec_caps & protocol::CAP_SECURITY_KEYS != 0 => {
            crate::seckey::usable_kinds(ui().store.lock().unwrap().config.security_keys, perms)
        }
        _ => 0,
    }
}

/// USB redirection may run in a connection (PROTOCOL.md §8.6): its ClientHello carried bit 18
/// (config `usb_redirection` on) and it isn't a Glide Cloud session (`perms`).
fn usb_usable(hello: &ClientMsg, perms: Option<&crate::cloud::Permissions>) -> bool {
    match hello {
        ClientMsg::ClientHello { codec_caps, .. } => {
            let usb_on = ui().store.lock().unwrap().config.usb_redirection && !usb::policy().disabled;
            codec_caps & protocol::CAP_USB != 0 && crate::usb::usable(usb_on, perms)
        }
        _ => false,
    }
}

/// The host as this viewer recorded it, for the security-key dialog's "Requested by" and the
/// menu: the saved connection's name or the address dialed, else (listen mode) the name saved at
/// pairing. Never what the host calls itself in this session.
fn sk_host_label(shared: &Shared) -> String {
    let label = shared.connect_label.trim();
    if !label.is_empty() && !label.starts_with("listen:") {
        return label.to_string();
    }
    let st = ui().store.lock().unwrap();
    st.config
        .pin_entry(&shared.pin_target, shared.pin_fallback.as_deref())
        .map(|(_, p)| p.name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "the connected Mac".into())
}

/// Run one authenticated connection until it closes. Returns the close reason, or None on quit.
fn run_connection(mut conn: Connection, shared: &Arc<Shared>, tx: &Arc<RenderQueue<RenderCmd>>, hwnd_raw: isize, sk: SkSetup) -> Option<String> {
    shared.stats.udp_video.store(false, Ordering::Relaxed);
    let cfg = conn.config;
    crate::viewer_log!(
        "connected to {} ({}x{} {} {}, scale {})",
        conn.host_name,
        cfg.width,
        cfg.height,
        cfg.codec.name(),
        cfg.chroma_name(),
        cfg.scale
    );
    *shared.host_name.lock().unwrap() = conn.host_name.clone();
    *shared.config.lock().unwrap() = cfg;
    *shared.display_info.lock().unwrap() = None; // until this host sends DisplayInfo
    *shared.displays.lock().unwrap() = None; // until this host sends DisplayList (§3.5)
    shared.display_restore_done.store(false, Ordering::Relaxed);
    *shared.display_restoring.lock().unwrap() = None;
    shared.input_caps.store(0, Ordering::Relaxed); // until this host sends InputCaps
    *shared.host_type.lock().unwrap() = None; // until this host sends HostType (§3.8)
    *shared.clock.lock().unwrap() = Some(conn.clock.clone());
    {
        // Fresh cursor state for the new host session.
        let mut c = shared.cursor.lock().unwrap();
        c.shapes.clear();
        c.current = None;
        c.visible = true;
    }
    // New configuration: resets the base decoder and canvas (sharp layer follows via SharpLayerConfig).
    // Frames carry this connection's generation: a late callback from the last one is ignored.
    let generation = tx.reset_keyframe_requests();
    tx.send(RenderCmd::Config { cfg, restart: false });
    shared.latency.lock().unwrap().reset();
    *shared.local_close.lock().unwrap() = None;
    let mut log = SessionLog::new(&shared.stats.session, now_us(), log_counters(shared));

    enum SessionEvent {
        RequestKeyframe,
        Closed(Closed),
    }
    let (ended_tx, ended_rx) = mpsc::channel::<SessionEvent>();
    // Security keys (§7): off until the host offers them and the user switches them on.
    // USB devices (§8): nothing attached until the user picks one.
    let usb_link = usb::connected(conn.sender.clone(), sk.usb, sk.host_label.clone(), conn.host_key.to_vec(), hwnd_raw);
    let sk_link = seckey::connected(conn.sender.clone(), sk.usable, sk.host_label, hwnd_raw);
    {
        let shared = shared.clone();
        let tx = tx.clone();
        let sender = conn.sender.clone();
        let sk_link = sk_link.clone();
        let usb_link = usb_link.clone();
        let clock = conn.clock.clone();
        conn.spawn_receiver(move |ev| match ev {
            NetEvent::VideoPath(on) => {
                shared.stats.udp_video.store(on, Ordering::Relaxed);
                shared.stats.session.video_path(on, now_us());
            }
            NetEvent::UdpLoss { abandoned, resyncs } => shared.stats.session.udp_lost(abandoned, resyncs),
            NetEvent::Msg(HostMsg::VideoFrame { frame_id, capture_time_us, flags, rects, data }) => {
                let received = now_us();
                if shared.latency_active() {
                    shared.latency.lock().unwrap().on_recv(frame_id, flags, received);
                }
                shared.stats.session.received();
                // A refresh repeats an earlier capture: its age isn't a delay.
                let captured = if flags & FRAME_FLAG_REFRESH == 0 { clock.lock().unwrap().host_to_client_us(capture_time_us) } else { None };
                let arrival = Arrival { captured, received };
                shared.stats.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                let bytes = data.capacity() + rects.as_ref().map_or(0, |r| r.capacity() * std::mem::size_of::<protocol::Rect>());
                let keyframe = flags & FRAME_FLAG_KEYFRAME != 0;
                let sharp = flags & FRAME_FLAG_SHARP != 0;
                let frame = RenderCmd::Frame { frame_id, arrival, data, keyframe, sharp, rects };
                let sent = tx.send_frame_at(generation, frame, bytes, keyframe && !sharp, Instant::now());
                if let Some(n) = sent.overflow {
                    shared.stats.session.overflows.fetch_add(1, Ordering::Relaxed);
                    // Once per episode: later deltas are dropped quietly until a keyframe.
                    let next = if sent.request_keyframe {
                        "requesting a keyframe"
                    } else if keyframe && !sharp {
                        "resuming at this keyframe"
                    } else {
                        "keyframe request deferred (cooldown)"
                    };
                    crate::viewer_log!("video queue overflow #{n}: dropped the decode backlog; {next}");
                }
                if sent.request_keyframe {
                    // Keep TCP writes off the UDP receive thread.
                    let _ = ended_tx.send(SessionEvent::RequestKeyframe);
                }
            }
            NetEvent::Msg(HostMsg::SharpLayerConfig(c)) => {
                tx.send(RenderCmd::SharpConfig(c));
            }
            NetEvent::Msg(HostMsg::FrameTiming(ft)) => {
                if shared.latency_active() {
                    shared.latency.lock().unwrap().on_timing(ft, now_us());
                }
            }
            NetEvent::Msg(HostMsg::VideoConfig(c)) | NetEvent::Msg(HostMsg::ServerHello { config: c, .. }) => {
                *shared.config.lock().unwrap() = c;
                shared.stats.session.restarts.fetch_add(1, Ordering::Relaxed);
                tx.send(RenderCmd::Config { cfg: c, restart: true });
            }
            NetEvent::Msg(HostMsg::CursorShape { shape_id, w, h, hot_x, hot_y, bgra }) => {
                // Untrusted: hosts send at most 256x256 (PROTOCOL.md §3); keep the cache bounded.
                if w > CURSOR_MAX_SIDE || h > CURSOR_MAX_SIDE {
                    return;
                }
                let mut c = shared.cursor.lock().unwrap();
                if !c.shapes.contains_key(&shape_id)
                    && (c.shapes.len() >= CURSOR_CACHE_SHAPES
                        || c.shapes.values().map(|s| s.bgra.len()).sum::<usize>() + bgra.len() > CURSOR_CACHE_BYTES)
                {
                    c.shapes.clear();
                }
                c.shapes.insert(
                    shape_id,
                    CursorImage { w: w as u32, h: h as u32, hot_x: hot_x as u32, hot_y: hot_y as u32, bgra },
                );
                c.current = Some(shape_id);
                drop(c);
                post(hwnd_raw, WM_APP_CURSOR);
            }
            NetEvent::Msg(HostMsg::CursorShapeRef { shape_id }) => {
                let mut c = shared.cursor.lock().unwrap();
                if c.shapes.contains_key(&shape_id) {
                    c.current = Some(shape_id);
                }
                drop(c);
                post(hwnd_raw, WM_APP_CURSOR);
            }
            NetEvent::Msg(HostMsg::AudioConfig(c)) => {
                if let Some(a) = &shared.audio {
                    a.on_config(&c);
                }
            }
            NetEvent::Msg(HostMsg::AudioFrame { seq, capture_time_us, data }) => {
                if let Some(a) = &shared.audio {
                    a.on_frame(seq, capture_time_us, &data);
                }
            }
            NetEvent::Msg(HostMsg::CursorPos { visible, .. }) => {
                let mut c = shared.cursor.lock().unwrap();
                if c.visible != visible {
                    c.visible = visible;
                    drop(c);
                    post(hwnd_raw, WM_APP_CURSOR);
                }
            }
            NetEvent::Msg(HostMsg::HostType(t)) => {
                crate::viewer_log!("host type: {t:?}");
                *shared.host_type.lock().unwrap() = Some(t);
            }
            NetEvent::Msg(HostMsg::InputCaps { flags }) => {
                crate::viewer_log!("host input extensions: {flags:#x}");
                shared.input_caps.store(flags, Ordering::Relaxed);
                post(hwnd_raw, WM_APP_INPUTCAPS);
            }
            NetEvent::Msg(HostMsg::ClipboardCaps { formats, max_bytes }) => clipboard::enable(sender.clone(), formats, max_bytes),
            NetEvent::Msg(HostMsg::DisplayInfo { preference, mode_w, mode_h, hidpi }) => {
                let d = menu_model::DisplayInfo { preference, mode_w, mode_h, hidpi };
                crate::viewer_log!("mac display: {} ({})", d.describe(), menu_model::display_pref_name(preference));
                *shared.display_info.lock().unwrap() = Some(d);
            }
            NetEvent::Msg(HostMsg::DisplayList { streamed, selected, displays }) => {
                let (st, switched) = {
                    let mut g = shared.displays.lock().unwrap();
                    let st = g.get_or_insert_with(DisplayState::default);
                    let switched = st.apply_list(streamed, selected, displays);
                    (st.clone(), switched)
                };
                // After a switch this follows the VideoConfig, before the first new frame (§3.5).
                if switched {
                    tx.send(RenderCmd::DropHeldPicture);
                }
                crate::viewer_log!(
                    "mac displays: {} (streaming {}{})",
                    st.displays.iter().enumerate().map(|(i, d)| format!("{} {}", d.id, displays::label(d, i + 1))).collect::<Vec<_>>().join("; "),
                    st.streamed,
                    if st.selected != 0 { ", selected" } else { "" }
                );
                // First list of this connection: re-select the display chosen last time (by identity;
                // ids change across reconnects). Nothing is sent if it isn't connected to the Mac now.
                if !shared.display_restore_done.swap(true, Ordering::Relaxed) {
                    let remembered = ui().store.lock().unwrap().config.last_display.get(&shared.pin_target).cloned();
                    match displays::restore_choice(remembered.as_ref(), &st) {
                        Some(id) => {
                            crate::viewer_log!("display: re-selecting remembered “{}” (now id {id})", st.name(id));
                            *shared.display_restoring.lock().unwrap() = Some(id);
                            let _ = sender.send(&ClientMsg::SelectDisplay { display_id: id });
                        }
                        None if remembered.is_some() && st.selected == 0 => {
                            crate::viewer_log!("display: remembered “{}” isn't connected to the Mac; showing the default", displays::display_name(&remembered.unwrap().name, None))
                        }
                        None => {}
                    }
                }
                post(hwnd_raw, WM_APP_DISPLAYS);
            }
            NetEvent::Msg(HostMsg::DisplayChanged { display_id, reason, requested }) => {
                // `display_id` is what's streamed now (§3.5); the list before it normally says so already.
                let st = {
                    let mut g = shared.displays.lock().unwrap();
                    if g.as_mut().is_some_and(|st| st.stream(display_id)) {
                        tx.send(RenderCmd::DropHeldPicture);
                    }
                    g.clone().unwrap_or_default()
                };
                let restoring = {
                    let mut r = shared.display_restoring.lock().unwrap();
                    let was = *r == Some(requested) && reason == protocol::DISPLAY_REASON_SELECTED;
                    if *r == Some(requested) {
                        *r = None;
                    }
                    was
                };
                // Only the viewer's own choices are remembered (not hot-plug fallbacks or the Mac menu).
                if let Some(m) = displays::remember_after(&st, display_id, reason, requested) {
                    let key = shared.pin_target.clone();
                    ui().store.lock().unwrap().update(|c| match m {
                        Some(i) => {
                            c.last_display.insert(key, i);
                        }
                        None => {
                            c.last_display.remove(&key);
                        }
                    });
                }
                let t = displays::changed_toast(&st, display_id, reason, requested, restoring);
                crate::viewer_log!("display: {t} (id {display_id}, reason {reason}, requested {requested})");
                tx.send(RenderCmd::Toast(t));
                post(hwnd_raw, WM_APP_DISPLAYS);
            }
            NetEvent::Msg(HostMsg::Clipboard(c)) => clipboard::incoming(c, protocol::ClipboardPrivacy::Ordinary),
            NetEvent::Msg(HostMsg::ClipboardWithPrivacy(c, privacy)) => clipboard::incoming(c, privacy),
            NetEvent::Msg(HostMsg::File(m)) => files::incoming(m),
            // Ignored unless this connection negotiated them (bit 17, §7.7).
            NetEvent::Msg(HostMsg::Sk(m)) => {
                if let Some(l) = &sk_link {
                    l.incoming(m);
                }
            }
            // Ignored unless this connection negotiated them (bit 18, §8.6).
            NetEvent::Msg(HostMsg::Usb(m)) => {
                if let Some(l) = &usb_link {
                    l.incoming(m);
                }
            }
            NetEvent::Msg(_) => {}
            NetEvent::Closed(reason) => {
                let _ = ended_tx.send(SessionEvent::Closed(reason));
            }
        });
    }
    let _pinger = conn.spawn_pinger(crate::net::PING_INTERVAL);
    if let Some(a) = &shared.audio {
        a.on_connected(conn.clock.clone());
        if a.muted() {
            // Mute persists across reconnects; audio is on by default host-side.
            let _ = conn.sender.send(&ClientMsg::AudioEnable { enabled: false });
        }
    }
    {
        // Published together with "this connection has not been sent LatencyEnable yet" (same
        // lock order as `sync_latency_enable`), so a HUD toggle racing the connect can't skip it.
        let mut enabled = shared.latency_enabled.lock().unwrap();
        *shared.sender.lock().unwrap() = Some(conn.sender.clone());
        *enabled = false;
    }
    // Per-frame host timestamps for the latency breakdown (§3.4), only while the HUD or the
    // latency test shows them; older hosts ignore this.
    shared.sync_latency_enable();
    // LAN mode may have been turned off while this connection was dialing or authenticating; the
    // policy callback found no sender to close then. Checked after publishing the sender, so a
    // change from now on finds it instead (managed sessions are exempt: `active` is set first).
    if super::managed::active().is_none() && !super::managed::lan_allowed() {
        crate::viewer_log!("LAN mode was turned off by your organization while connecting; closing");
        close_connection(conn.sender.clone(), LocalClose::Policy, None);
    }
    files::connected(conn.sender.clone());
    set_status(shared, tx, hwnd_raw, None);
    post(hwnd_raw, WM_APP_CONNECTED);

    let request_keyframe = || {
        shared.stats.session.keyframe_requests.fetch_add(1, Ordering::Relaxed);
        let _ = conn.sender.send(&ClientMsg::RequestKeyframe);
    };
    // Some(how the connection ended), or None on quit.
    let end = loop {
        if log.due(now_us()) {
            let state = log_now(shared, &conn);
            crate::viewer_log!("{}", log.period(&shared.stats.session, now_us(), log_counters(shared), &state));
        }
        match ended_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(SessionEvent::Closed(r)) => break Some(r),
            Ok(SessionEvent::RequestKeyframe) => request_keyframe(),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Some(Closed::Error("the receive thread ended".into())),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if shared.quit.load(Ordering::Relaxed) {
                    break None;
                }
                // A held keyframe request: the renderer's after a decoder rebuild, or an overflow
                // request held back by the cooldown on a stream that went static.
                if tx.poll_keyframe_request_at(Instant::now()) {
                    crate::viewer_log!("video queue: sending the held keyframe request");
                    request_keyframe();
                }
                // Closed on this side (Reconnect, Disconnect, Forget host) or a write timed out:
                // don't wait for the receive thread, which on Windows can stay blocked in recv()
                // on a dead link until TCP gives up. It stays silent once `conn.stop()` ran.
                if conn.sender.is_closed() {
                    // A queued keyframe request may come first: wait for the reason itself.
                    let r = crate::util::recv_within(&ended_rx, Duration::from_millis(200), |ev| match ev {
                        SessionEvent::Closed(r) => Some(r),
                        SessionEvent::RequestKeyframe => None,
                    });
                    break Some(r.unwrap_or_else(|| conn.sender.closed()));
                }
            }
        }
    };
    *shared.sender.lock().unwrap() = None;
    *shared.clock.lock().unwrap() = None;
    let quit = end.is_none();
    let local = shared.local_close.lock().unwrap().take().or(quit.then_some(LocalClose::Window));
    let end = session_log::End::new(end.unwrap_or(Closed::Local), local);
    let state = log_now(shared, &conn);
    crate::viewer_log!("session ended after {}: {end}", log.lasted(now_us()));
    crate::viewer_log!("{}", log.total(&shared.stats.session, now_us(), log_counters(shared), &state));
    clipboard::disable();
    files::disconnected();
    seckey::disconnected();
    drop(sk_link);
    // Disconnect, Reconnect, Forget and quit are the user's: the devices don't come back.
    usb::disconnected(shared.quit.load(Ordering::Relaxed) || shared.paused.load(Ordering::Relaxed) || shared.reconnect.load(Ordering::Relaxed));
    drop(usb_link);
    if let Some(a) = &shared.audio {
        a.on_disconnected();
    }
    conn.stop();
    post(hwnd_raw, WM_APP_DISCONNECTED);
    (!quit).then(|| end.to_string())
}

/// The running totals behind the session log's summary lines.
fn log_counters(shared: &Shared) -> session_log::Counters {
    let st = &shared.stats;
    session_log::Counters {
        presented: st.presented.load(Ordering::Relaxed),
        bytes: st.bytes.load(Ordering::Relaxed),
        decode_errors: st.decode_errors.load(Ordering::Relaxed),
        audio: shared.audio.as_ref().map(|a| a.log_state().0).unwrap_or_default(),
    }
}

/// The states in a summary line.
fn log_now(shared: &Shared, conn: &Connection) -> session_log::Now {
    let c = *shared.config.lock().unwrap();
    session_log::Now {
        video: format!("{}x{} {} {}", c.width, c.height, c.codec.name(), c.chroma_name()),
        rtt_ms: conn.clock.lock().unwrap().last_rtt_ms,
        audio: shared.audio.as_ref().map(|a| a.log_state().1).unwrap_or_default(),
    }
}

pub fn run(connector: Connector, opts: Options) -> Result<(), String> {
    let _ = VIEWER_FINGERPRINT.set(connector.identity.fingerprint());
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // The UI thread is an STA: the file dialog and shell calls expect one. (Media Foundation
        // runs on the render and probe threads, in the MTA.) Never OleUninitialize'd, on purpose:
        // COM stays up for the life of the process and the OS tears it down at exit.
        if let Err(e) = windows::Win32::System::Ole::OleInitialize(None) {
            crate::viewer_log!("warning: OleInitialize: {e}");
        }
    }
    let initial_status = match &connector.target {
        Target::Listen(port) if opts.start_paused => crate::signin::paused_status(crate::signin::PausedTarget::Listen(*port)),
        Target::Connect(_) | Target::Both { .. } if opts.start_paused => {
            crate::signin::paused_status(crate::signin::PausedTarget::Mac(&opts.connect_label))
        }
        Target::Listen(port) => format!("Waiting for host on port {port}…"),
        Target::Connect(addr) | Target::Both { addr, .. } => format!("Connecting to {addr}…"),
    };
    let shared = Arc::new(Shared {
        host_name: Mutex::new(opts.host_label.clone()),
        mode: AtomicU8::new(opts.mode as u8),
        has444: opts.has444,
        repair: AtomicBool::new(false),
        reconnect: AtomicBool::new(false),
        local_close: Mutex::new(None),
        paused: AtomicBool::new(opts.start_paused),
        open_pairing_on_connect: AtomicBool::new(opts.start_paused),
        connect_label: opts.connect_label.clone(),
        abort_accept: AtomicBool::new(false),
        listening: matches!(connector.target, Target::Listen(_) | Target::Both { .. }),
        just_pinned: Mutex::new(None),
        // Started paused: nobody can connect yet, so the window opens on the first Connect.
        inbound_pairing: Mutex::new({
            let mut w = peers::PairingWindow::opened_at(Instant::now());
            if opts.start_paused {
                w.close(Instant::now());
            }
            w
        }),
        just_paired: Mutex::new(None),
        pin_target: connector.pin_target.clone(),
        pin_fallback: connector.pin_fallback.clone(),
        config: Mutex::new(VideoConfig { width: 0, height: 0, codec: protocol::Codec::Hevc, chroma: 0, color: 0, scale: 1.0 }),
        sender: Mutex::new(None),
        clock: Mutex::new(None),
        status: Mutex::new(Some(initial_status.clone())),
        quit: AtomicBool::new(false),
        view: Mutex::new(match &connector.hello {
            ClientMsg::ClientHello { view_w, view_h, max_fps, .. } => (*view_w, *view_h, *max_fps),
            _ => (0, 0, 60),
        }),
        sent_view: Mutex::new((0, 0)),
        view_override: std::env::var("GLIDE_VIEW").ok().and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        }),
        decoder_desc: Mutex::new(String::new()),
        cursor: Mutex::new(CursorState { visible: true, ..Default::default() }),
        stats: Stats::default(),
        hwnd: AtomicIsize::new(0),
        audio: opts.audio.then(Audio::start),
        latency: Mutex::new(Tracker::new(true)),
        hud_on: AtomicBool::new(false),
        latency_test: AtomicBool::new(false),
        latency_enabled: Mutex::new(false),
        present_info: Mutex::new("null".into()),
        clock_info: Mutex::new("null".into()),
        display_info: Mutex::new(None),
        displays: Mutex::new(None),
        display_restore_done: AtomicBool::new(false),
        display_restoring: Mutex::new(None),
        input_caps: AtomicU32::new(0),
        host_type: Mutex::new(None),
        session_wake: (Mutex::new(0), Condvar::new()),
    });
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
    let _ = UI.set(UiCtx {
        ctrl_as_cmd: AtomicBool::new(opts.ctrl_as_cmd),
        natural_scrolling: AtomicBool::new(opts.store.config.natural_scrolling),
        render_tx: render_tx.clone(),
        shared: shared.clone(),
        store: Mutex::new(opts.store),
    });
    start_input_thread(shared.clone());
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
        let class = w!("GlideViewer");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(hinst.0),
            hCursor: HCURSOR::default(), // we set it per WM_SETCURSOR
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: class,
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
        let title: Vec<u16> = format!("Glide — {}", initial_status.lines().next().unwrap_or_default()).encode_utf16().chain(std::iter::once(0)).collect();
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
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(HINSTANCE(hinst.0)),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?
    };
    let hwnd_raw = hwnd.0 as isize;
    shared.hwnd.store(hwnd_raw, Ordering::Relaxed);
    track_normal_rect(hwnd);
    let show = match &restore {
        Some(p) if p.fullscreen => {
            toggle_fullscreen(hwnd);
            if p.maximized {
                // Leaving fullscreen later returns to a maximized window.
                STATE.with(|s| {
                    if let Some(f) = s.borrow_mut().fullscreen_saved.as_mut() {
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
        if let Some(a) = &shared.audio {
            a.set_muted(true); // run_connection tells the host (AudioEnable false) on connect
        }
    }
    menu::init_dark_mode();
    menu::refresh_system_menu(hwnd, &menu_model::system_items(&menu_state(false)));
    super::ui_window::dark_title(hwnd);
    // Devices Glide shared with usbipd-win and Glide's rule not in effect: say so now, not only
    // when a session starts.
    usb::check_shared(hwnd, true);
    {
        let tx = render_tx.clone();
        cbar::init(hwnd, opts_bar_pinned, "Glide — not connected", Box::new(move |t| {
            tx.send(RenderCmd::Bar(t));
        }));
        cbar::set_fullscreen(hwnd, is_fullscreen()); // restored that way
    }
    check_view(hwnd); // the monitor's refresh rate and the window's size (again once it is shown)
    clipboard::set_active(hwnd, opts_clipboard);
    clipboard::init(hwnd);
    if let Some(m) = files::init(hwnd, &ui().store.lock().unwrap().config.clone()) {
        toast(m);
    }
    if let Some(a) = super::managed::agent() {
        // Sign-in, settings or the host list changed: refresh the title (and the status line). LAN
        // mode turned off: stop listening / dialing now, and end a LAN session.
        a.set_on_change(Box::new(move || {
            if !super::managed::local_pairing_allowed() {
                // Pairing turned off (or LAN mode): a code comparison in progress ends now.
                if let Some(p) = GUI_PAIRING.lock().unwrap().as_ref() {
                    p.dismiss();
                }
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

    // --- render thread
    let init = client_size(hwnd);
    let rt = {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("glide-render".into())
            .spawn(move || render_thread(hwnd_raw, render_rx, shared, init))
            .map_err(|e| e.to_string())?
    };

    // Shown before the session starts: the first ClientHello asks for the size of the window as
    // it opens (maximized or fullscreen included), not of the hidden one.
    unsafe {
        let _ = ShowWindow(hwnd, show);
    }
    check_view(hwnd);

    // --- session thread (connect/listen, reconnect forever)
    {
        let shared = shared.clone();
        let tx = render_tx.clone();
        std::thread::Builder::new()
            .name("glide-session".into())
            .spawn(move || session_thread(connector, shared, tx, hwnd_raw))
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
    // A session window of the app has no icon of its own: the app's is the one.
    if let Some(id) = &session {
        super::session_link::start(id.clone(), hwnd_raw, WM_APP_FOCUS);
    } else if std::env::var("GLIDE_NO_TRAY").as_deref() != Ok("1") {
        let t = tray::Tray::new(hwnd, WM_APP_TRAY);
        t.add();
        STATE.with(|s| s.borrow_mut().tray = Some(t));
    }
    update_title(hwnd);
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
    shared.quit.store(true, Ordering::Relaxed);
    shared.wake_session();
    shared.abort_accept.store(true, Ordering::Relaxed);
    if let Some(s) = shared.sender.lock().unwrap().take() {
        close_connection(s, LocalClose::Window, Some(Duration::from_millis(500)));
    }
    render_tx.send(RenderCmd::Quit);
    if let Some(a) = &shared.audio {
        a.shutdown();
    }
    let _ = rt.join();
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
            STATE.with(|s| s.borrow().last_title.clone()),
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

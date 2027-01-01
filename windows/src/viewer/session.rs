//! The viewer's session, the same on every platform: it (re)connects or (re)listens, pairs, runs one
//! connection at a time (with its own receive thread from `net`), handles the host's messages and
//! survives disconnects. What it needs from the window and the system goes through `Platform`
//! (Windows: `win::app`).

use crate::audio::wire::{SoundMsg, SOUND_CAPS_OPUS};
use crate::config::Store;
use crate::displays::{self, DisplayState};
use crate::hud;
use crate::input;
use crate::latency::{Summary, Tracker};
use crate::menu_model;
use crate::identity::Identity;
use crate::net::{Auth, ClockSync, Closed, ConnectError, Connection, NetEvent, PairingUi, Sender};
use crate::peers;
use crate::protocol::{self, AudioConfig, ClientMsg, HostMsg, HostType, Mode, VideoConfig, ViewerScreen, AUDIO_CODEC_OFF, FRAME_FLAG_KEYFRAME, FRAME_FLAG_REFRESH, FRAME_FLAG_SHARP, INPUT_CAPS_TEXT};
use crate::render_queue::RenderQueue;
use crate::session_log::{self, Arrival, AudioState, AudioTotals, LocalClose, SessionLog, SessionStats};
use crate::ui::session::Bar;
use crate::util::now_us;
use crate::viewer::host_screen::{HostScreen, InputGate};
use crate::viewer::panes::{Pane, Panes};
use crate::viewer::power::{self, Ended, HostPower, Phase, Waker};
use crate::viewer::recovery::{PongWatch, ReconnectBackoff, UNANSWERED};
use crate::audio::limit::Allowance;
use crate::viewer::microphone::Microphone;
pub use crate::cursor::CursorImage;
use super::cursor::CursorState;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What the session tells the window. It never waits for the window to deal with it.
pub(crate) enum Event {
    /// The status changed: the title shows it.
    Title,
    Connected,
    Disconnected,
    /// Another cursor shape, or it was shown or hidden (`Shared::cursor`).
    Cursor,
    /// The host's InputCaps arrived (§3.6).
    InputCaps,
    /// Not all of a typed text was seen on the host (§3.6): `typing::Typing::missed`.
    TextMissing,
    /// The host said what it is (§3.8, `Shared::host_type`).
    HostType,
    /// The host shows another screen, or its desktop again (§3.7, `Shared::host_screen`). Also right
    /// after `Connected`, if it isn't the desktop.
    HostScreen,
    /// DisplayList or DisplayChanged arrived (§3.5).
    Displays,
    /// Other windows are needed than there are, or one got a picture (`Shared::panes`, §13).
    Panes,
    /// The host's screens show the desktop, and it couldn't be locked (`HostPower::not_locked`).
    NotLocked,
    /// Paired, but the pairing couldn't be saved: the text for the user.
    PairingNotSaved(String),
}

/// Something still works on a connection for as long as this is kept (`Shared::at_work`).
pub(crate) type AtWork = Arc<()>;

/// How long the program waits for that when it ends. Longer than it takes on a working connection.
pub(crate) const FINISH_LIMIT: Duration = Duration::from_secs(1);

/// How long a closed window waits for the thread that draws. It is usually done at once; a graphics driver
/// that stands still must not keep the program alive.
pub(crate) const DRAWING_LIMIT: Duration = Duration::from_secs(3);

/// One managed session (Glide Cloud), ready to run. Returns true on quit.
pub(crate) type ManagedRun = Box<dyn FnOnce(&Session) -> bool + Send>;

/// What the session needs from the window and the system it runs on.
pub(crate) trait Platform: Send + Sync {
    fn post(&self, e: Event);
    fn store(&self) -> &Mutex<Store>;
    /// Compares the pairing code with the user.
    fn pairing(&self) -> Arc<dyn PairingUi>;
    /// The capabilities of the next ClientHello, where what this computer can decode has changed.
    fn codec_caps(&self, caps: u32) -> u32 {
        caps
    }
    /// The keyboard's shape (`CAP_KEYBOARD_*`), or 0 when it isn't known.
    fn keyboard_caps(&self) -> u32;
    /// Clipboard sync is on now.
    fn clipboard_on(&self) -> bool;
    /// None: this viewer runs without sound.
    fn sound(&self) -> Option<Arc<dyn Sound>>;
    /// None: this viewer has no microphone to offer (§14).
    fn microphone(&self) -> Option<Arc<Microphone>> {
        None
    }
    /// A connection started. Nothing is received before this returns.
    fn connected(&self, conn: &Connection, sk: SkSetup) -> Arc<dyn Extras>;

    /// USB redirection works here and no policy turns it off.
    fn usb_allowed(&self) -> bool {
        false
    }

    // An organization's rules and Glide Cloud's sessions; without them, everything is allowed.

    /// Dialing and listening are allowed.
    fn lan_allowed(&self) -> bool {
        true
    }
    /// The networks this computer is in.
    fn networks(&self) -> Vec<crate::power::Network> {
        crate::power::networks()
    }
    /// Paired computers may be called through a meeting point. Not where an organization manages this one.
    fn elsewhere_allowed(&self) -> bool {
        true
    }
    /// A new computer may be paired.
    fn pairing_allowed(&self) -> bool {
        true
    }
    /// The status line while LAN connections are turned off.
    fn idle_line(&self) -> String {
        String::new()
    }
    /// A managed session that waits to start.
    fn take_managed(&self) -> Option<ManagedRun> {
        None
    }
    /// The status line of a managed session being requested, or how the last one ended.
    fn managed_status(&self) -> Option<String> {
        None
    }
    /// The running connection is a managed session.
    fn managed_active(&self) -> bool {
        false
    }
    /// The user disconnected or quits, also while no connection is up: nothing goes on later.
    fn left(&self) {}
}

/// Plays the host's audio (§3.2).
pub(crate) trait Sound: Send + Sync {
    fn on_connected(&self, clock: Arc<Mutex<ClockSync>>);
    fn on_config(&self, c: &AudioConfig);
    fn on_frame(&self, seq: u32, capture_time_us: u64, data: &[u8]);
    /// After each Pong from a host that has Opus: the codec to ask for (`AudioCodec`), if that changes.
    fn codec(&self, rtt_ms: f64) -> Option<u8>;
    fn on_disconnected(&self);
    fn muted(&self) -> bool;
    fn log_state(&self) -> (AudioTotals, AudioState);
}

/// What runs beside picture and sound for one connection: clipboard, files, security keys, USB.
pub(crate) trait Extras: Send + Sync {
    /// A message the session doesn't handle itself (on the receive thread).
    fn incoming(&self, m: HostMsg);
    /// The window can send now (`Shared::sender`).
    fn ready(&self);
    /// `deliberate`: the user ended the connection.
    fn ended(&self, deliberate: bool);
}

/// What the session thread works with.
pub(crate) struct Session {
    pub(crate) connector: Connector,
    pub(crate) shared: Arc<Shared>,
    pub(crate) tx: Arc<RenderQueue<RenderCmd>>,
    pub(crate) platform: Arc<dyn Platform>,
}

/// How the viewer reaches the host. The session thread retries forever.
pub enum Target {
    /// Reverse connect: listen on 0.0.0.0:port and accept the host's connection.
    Listen(u16),
    /// Dial `host[:port]`, retrying with backoff.
    Connect(String),
    /// Dial `addr` and listen on 0.0.0.0:`port`, one connection at a time (`both_round`).
    Both { addr: String, port: u16 },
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

pub(crate) enum RenderCmd {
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

/// The sound's codec is thought about once a second (`audio::choice`).
const CODEC_EVERY_US: u64 = 900_000;

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) udp_video: AtomicBool,
    pub(crate) decoded: AtomicU64,
    pub(crate) presented: AtomicU64,
    pub(crate) bytes: AtomicU64,
    /// Encoded video bytes already received before this connection.
    hud_start_bytes: AtomicU64,
    pub(crate) decode_us_total: AtomicU64,
    pub(crate) decode_errors: AtomicU64,
    pub(crate) sharp: AtomicU64,
    pub(crate) rect_frames: AtomicU64,
    /// 1 if the most recent canvas update came from the sharp (4:4:4) layer.
    pub(crate) showing_sharp: AtomicU64,
    /// For the log's summary lines.
    pub(crate) session: SessionStats,
}

impl Stats {
    fn start_video_total(&self) {
        self.hud_start_bytes.store(self.bytes.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    fn video_received(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed).saturating_sub(self.hud_start_bytes.load(Ordering::Relaxed))
    }
}

/// One stream's picture (§13): how it arrives, and how its window wants it.
pub(crate) struct Feed {
    /// Zero-sized until the first connection.
    pub(crate) config: Mutex<VideoConfig>,
    /// (w, h, max_fps): the view size to ask the host for (`view_size::request`: the window's
    /// client area, physical pixels, within Stream resolution) and the window's monitor refresh
    /// rate. What the next ClientHello carries. UI-thread owned.
    pub(crate) view: Mutex<(u16, u16, u8)>,
    /// Last view size the host was told (ClientHello or ViewSize).
    pub(crate) sent_view: Mutex<(u16, u16)>,
    pub(crate) decoder_desc: Mutex<String>,
    pub(crate) stats: Stats,
}

impl Feed {
    pub(crate) fn new(view: (u16, u16, u8)) -> Feed {
        Feed {
            config: Mutex::new(VideoConfig { width: 0, height: 0, codec: protocol::Codec::Hevc, chroma: 0, color: 0, scale: 1.0 }),
            view: Mutex::new(view),
            sent_view: Mutex::new((0, 0)),
            decoder_desc: Mutex::new(String::new()),
            stats: Stats::default(),
        }
    }

    /// What the stats overlay's rates are made of.
    pub(crate) fn counters(&self) -> hud::Counters {
        let n = |c: &AtomicU64| c.load(Ordering::Relaxed);
        let st = &self.stats;
        hud::Counters { t_us: now_us(), decoded: n(&st.decoded), presented: n(&st.presented), bytes: n(&st.bytes), decode_us: n(&st.decode_us_total) }
    }
}

/// The session, and as itself (`Deref`) the main stream's picture.
pub(crate) struct Shared {
    /// A local window number, stable across retries. Multiple processes share viewer.log.
    pub(crate) log_id: String,
    /// The main stream's.
    pub(crate) main: Feed,
    /// Which windows there are, and what they show (§13).
    panes: Mutex<Panes>,
    pub(crate) host_name: Mutex<String>,
    /// Current stream mode (`Mode as u8`); changed by Ctrl+Alt+Shift+M, used for (re)connects.
    pub(crate) mode: AtomicU8,
    /// Ask the host to pair again even though a key is pinned (it said it doesn't know us).
    pub(crate) repair: AtomicBool,
    /// Ctrl+Alt+Shift+D: the current connection was dropped on purpose; reconnect immediately.
    pub(crate) reconnect: AtomicBool,
    /// Why this PC closed the current connection (`close_connection`), for the log.
    pub(crate) local_close: Mutex<Option<LocalClose>>,
    /// Tray "Disconnect" (or started at sign-in): stay disconnected (and stop listening) until
    /// "Connect".
    pub(crate) paused: AtomicBool,
    /// Started paused: the inbound pairing window opens on the first Connect instead of at startup.
    pub(crate) open_pairing_on_connect: AtomicBool,
    /// The Mac's saved name or address, for the paused status line until a connection names it.
    pub(crate) connect_label: String,
    /// Interrupts a pending accept (quit or pause).
    pub(crate) abort_accept: AtomicBool,
    /// Listen or both mode: inbound peers are untrusted until authenticated.
    pub(crate) listening: bool,
    /// Set by the session thread when trust on first use pinned the host's IP, or the pin moved
    /// to the paired Mac's new address: the text for the "Connected" toast.
    pub(crate) just_pinned: Mutex<Option<String>>,
    /// Listen or both mode, nothing paired: while open, a Mac that connects to this PC may start
    /// pairing (`net::pairing_gate`). Opens at startup, with Set up…, and from the tray.
    pub(crate) inbound_pairing: Mutex<peers::PairingWindow>,
    /// Set by the session thread when this connection paired (toast on connect).
    pub(crate) just_paired: Mutex<Option<String>>,
    /// The address turned out to be a computer that is paired already: what to say about it, once.
    pub(crate) just_known: Mutex<Option<String>>,
    /// Pin-store key of the target (`config::pin_target`).
    pub(crate) pin_target: String,
    /// Pin-store key tried when `pin_target` has none (`config::pin_fallback`).
    pub(crate) pin_fallback: Option<String>,
    /// Current connection's writer; None while disconnected.
    pub(crate) sender: Mutex<Option<Sender>>,
    /// The renderer can reject the initial codec before the input queue has its sender.
    #[cfg(any(windows, test))]
    pending_codec: Mutex<Option<crate::decoding::Next>>,
    pub(crate) clock: Mutex<Option<Arc<Mutex<ClockSync>>>>,
    /// Silence measured by the session thread, including the wait for the very first Pong.
    unanswered_us: AtomicU64,
    /// Status text shown in the window while not connected.
    pub(crate) status: Mutex<Option<String>>,
    /// One connection clock for all windows, including displays opened later.
    hud_started_us: AtomicU64,
    pub(crate) quit: AtomicBool,
    /// The screen the window is on (`view_size::screen`), and what this connection's host was told of it.
    pub(crate) screen: Mutex<ViewerScreen>,
    pub(crate) sent_screen: Mutex<ViewerScreen>,
    /// GLIDE_VIEW override: report a fixed view size and never send ViewSize.
    pub(crate) view_override: Option<(u16, u16)>,
    pub(crate) cursor: Mutex<CursorState>,
    /// Mac display preference/mode from the host (DisplayInfo, §3.3); None until received.
    pub(crate) display_info: Mutex<Option<menu_model::DisplayInfo>>,
    /// The Mac's displays (DisplayList, §3.5); None until received (old hosts never send it).
    pub(crate) displays: Mutex<Option<DisplayState>>,
    /// This connection already tried to re-select the remembered display.
    pub(crate) display_restore_done: AtomicBool,
    /// The display id re-selected from memory, until the host answers (toast "remembered").
    pub(crate) display_restoring: Mutex<Option<u32>>,
    /// Per-frame latency breakdown (docs/LATENCY.md). Written by the receive and render
    /// threads, summarized by the UI thread.
    pub(crate) latency: Mutex<Tracker>,
    /// Mirror of the UI thread's `hud_on`: per-frame latency tracking (and the host's per-frame
    /// FrameTiming) runs only while the HUD or the latency test shows it.
    pub(crate) hud_on: AtomicBool,
    /// Latency test mode: read the host's block-code test pattern back from the canvas.
    pub(crate) latency_test: AtomicBool,
    /// What the current connection was last told with `LatencyEnable` (false for a new one).
    /// Locked before `sender` (see `sync_latency_enable`).
    pub(crate) latency_enabled: Mutex<bool>,
    /// Present path facts for latency reports (set by the render thread).
    pub(crate) present_info: Mutex<String>,
    /// Clock-sync facts for latency reports (kept after a disconnect).
    pub(crate) clock_info: Mutex<String>,
    /// The connected host's InputCaps flags (§3.6); 0 while disconnected or for older hosts.
    pub(crate) input_caps: AtomicU32,
    /// What the connected host says it is (§3.8); None while disconnected or for hosts before 0.9.6.
    pub(crate) host_type: Mutex<Option<protocol::HostType>>,
    /// The Glide that runs there, and an update of it (§3.11).
    pub(crate) host_app: Mutex<super::host_app::HostApp>,
    /// What its screen shows (§3.7); the desktop while disconnected or for hosts that never say.
    pub(crate) host_screen: Mutex<HostScreen>,
    /// What it can be told to do, and what was asked of it (§12).
    pub(crate) power: Mutex<HostPower>,
    /// Why the viewer went to `paused` by itself: a line above its status.
    paused_because: Mutex<Option<String>>,
    /// It takes no input now: counts from the moment it said so, before what is queued already.
    input_closed: Arc<AtomicBool>,
    /// Wakes `sleep_or_quit` (session thread) on quit, pause/resume and managed-session progress.
    /// Wake-up generation for `sleep_or_quit` (bumped by every `wake_session`).
    pub(crate) session_wake: (Mutex<u64>, Condvar),
    /// Held by everything that works on a connection, until it is done with it (`finish_work`).
    at_work: AtWork,
    /// To the "glide-input" thread (`start_input_thread`).
    ///
    /// Messages from the UI thread go through this queue, so neither the UI thread nor, on Windows,
    /// the low-level keyboard hook running on it ever blocks on a full socket (behind a file upload,
    /// or a link that silently dropped). A hook that stalls freezes the keyboard of the whole PC, and
    /// Windows silently removes it after `LowLevelHooksTimeout`. One queue keeps everything in order.
    input_tx: OnceLock<mpsc::Sender<InputCmd>>,
}

/// How a viewer starts (`Shared::new`).
pub(crate) struct Start {
    pub(crate) host_label: String,
    /// The Mac's saved name or address, for the paused status line.
    pub(crate) connect_label: String,
    pub(crate) mode: Mode,
    pub(crate) paused: bool,
    pub(crate) view_override: Option<(u16, u16)>,
}

impl std::ops::Deref for Shared {
    type Target = Feed;
    fn deref(&self) -> &Feed {
        &self.main
    }
}

/// A window's picture, for the thread that draws it.
#[derive(Clone)]
pub(crate) struct Source {
    pub(crate) shared: Arc<Shared>,
    pub(crate) pane: Pane,
}

impl Source {
    pub(crate) fn feed(&self) -> &Feed {
        match &self.pane {
            Pane::Main => &self.shared.main,
            Pane::Side(s) => &s.feed,
        }
    }

    /// What the window says over its picture from the start.
    pub(crate) fn card(&self) -> Option<String> {
        match &self.pane {
            Pane::Main => self.shared.status.lock().unwrap().clone(),
            Pane::Side(s) => s.card(),
        }
    }

    /// Its frames are measured: hosts send their times only for the main stream.
    pub(crate) fn latency_active(&self) -> bool {
        self.pane == Pane::Main && self.shared.latency_active()
    }

    pub(crate) fn counters(&self) -> hud::Counters {
        self.feed().counters()
    }

    /// `m` about this window's stream. None = it has none now.
    pub(crate) fn about(&self, m: ClientMsg) -> Option<ClientMsg> {
        match &self.pane {
            Pane::Main => Some(m),
            Pane::Side(s) => Some(m.on(s.stream()?)),
        }
    }

    /// The pointer is at `x`, `y` over this window's picture; outside it (0..1) during a drag.
    pub(crate) fn pointer(&self, x: f64, y: f64) -> Option<ClientMsg> {
        let (stream, x, y) = self.shared.panes.lock().unwrap().position(&self.pane, x, y)?;
        Some(ClientMsg::MouseMove { x: x as f32, y: y as f32 }.on(stream))
    }

    /// What the stats overlay says in this window.
    pub(crate) fn hud_info(&self, rates: hud::Rates, audio: Option<hud::AudioHud>, latency: Option<Summary>, keyboard_captured: bool) -> hud::HudInfo {
        let mut info = self.shared.hud_of(self.feed(), rates, audio, latency, keyboard_captured);
        if self.pane != Pane::Main {
            info.display = self.shared.name_of(&self.pane).filter(|_| info.status.is_none());
        }
        info
    }
}

impl Shared {
    pub(crate) fn new(connector: &Connector, start: Start) -> Shared {
        static NEXT_VIEWER: AtomicU64 = AtomicU64::new(1);
        let initial_status = match &connector.target {
            Target::Listen(port) if start.paused => crate::signin::paused_status(crate::signin::PausedTarget::Listen(*port)),
            Target::Connect(_) | Target::Both { .. } if start.paused => {
                crate::signin::paused_status(crate::signin::PausedTarget::Mac(&start.connect_label))
            }
            Target::Listen(port) => format!("Waiting for host on port {port}…"),
            Target::Connect(addr) | Target::Both { addr, .. } => format!("Connecting to {addr}…"),
        };
        Shared {
            log_id: format!("viewer {}.{}", std::process::id(), NEXT_VIEWER.fetch_add(1, Ordering::Relaxed)),
            main: Feed::new(match &connector.hello {
                ClientMsg::ClientHello { view_w, view_h, max_fps, .. } => (*view_w, *view_h, *max_fps),
                _ => (0, 0, 60),
            }),
            panes: Mutex::default(),
            host_name: Mutex::new(start.host_label),
            mode: AtomicU8::new(start.mode as u8),
            repair: AtomicBool::new(false),
            reconnect: AtomicBool::new(false),
            local_close: Mutex::new(None),
            paused: AtomicBool::new(start.paused),
            open_pairing_on_connect: AtomicBool::new(start.paused),
            connect_label: start.connect_label,
            abort_accept: AtomicBool::new(false),
            listening: matches!(connector.target, Target::Listen(_) | Target::Both { .. }),
            just_pinned: Mutex::new(None),
            // Started paused: nobody can connect yet, so the window opens on the first Connect.
            inbound_pairing: Mutex::new({
                let mut w = peers::PairingWindow::opened_at(Instant::now());
                if start.paused {
                    w.close(Instant::now());
                }
                w
            }),
            just_paired: Mutex::new(None),
            just_known: Mutex::new(None),
            pin_target: connector.pin_target.clone(),
            pin_fallback: connector.pin_fallback.clone(),
            sender: Mutex::new(None),
            #[cfg(any(windows, test))]
            pending_codec: Mutex::new(None),
            clock: Mutex::new(None),
            unanswered_us: AtomicU64::new(0),
            status: Mutex::new(Some(initial_status)),
            hud_started_us: AtomicU64::new(0),
            quit: AtomicBool::new(false),
            screen: Mutex::default(),
            sent_screen: Mutex::default(),
            view_override: start.view_override,
            cursor: Mutex::new(CursorState::new()),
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
            host_app: Mutex::default(),
            host_screen: Mutex::default(),
            power: Mutex::default(),
            paused_because: Mutex::default(),
            input_closed: Arc::new(AtomicBool::new(false)),
            session_wake: (Mutex::new(0), Condvar::new()),
            at_work: AtWork::default(),
            input_tx: OnceLock::new(),
        }
    }

    /// Per-frame latency tracking is wanted: the HUD is visible or the latency test runs.
    pub(crate) fn latency_active(&self) -> bool {
        self.hud_on.load(Ordering::Relaxed) || self.latency_test.load(Ordering::Relaxed)
    }

    /// The other computer's name, for a sentence.
    fn host_shown(&self) -> String {
        crate::seckey::confirm::display_safe(&self.host_name.lock().unwrap(), 40)
    }

    /// The user wants a newer Glide on the other computer (§3.11).
    pub(crate) fn update_host(&self) {
        if self.host_app.lock().unwrap().ask(Instant::now()) {
            self.send(ClientMsg::UpdateHost);
        }
    }

    fn check_pongs(&self, watch: &mut PongWatch, now: u64, pong: Option<u64>) -> Option<Duration> {
        let quiet = watch.tick(now, pong);
        self.unanswered_us.store(quiet.as_micros() as u64, Ordering::Relaxed);
        (quiet >= crate::net::UNSTEADY_AFTER).then_some(quiet)
    }

    /// The line to keep over the picture while the connection doesn't answer.
    pub(crate) fn unsteady(&self) -> Option<String> {
        let silent = Duration::from_micros(self.unanswered_us.load(Ordering::Relaxed));
        if silent < crate::net::UNSTEADY_AFTER {
            return None;
        }
        Some(format!("Connection unsteady: no answer from {} for {} s", protocol::HostType::the(*self.host_type.lock().unwrap()), silent.as_secs()))
    }

    /// Changes something about the windows, and tells the host what follows from it. The platform then
    /// looks which windows there should be.
    pub(crate) fn panes<R>(&self, change: impl FnOnce(&mut Panes) -> R) -> R {
        let status = self.status.lock().unwrap().clone();
        let session = status.or_else(|| self.screen_card());
        let host = *self.host_type.lock().unwrap();
        let mut panes = self.panes.lock().unwrap();
        let r = change(&mut panes);
        // Before the connection is ready there is nobody to tell; `run_connection` comes back to it.
        if self.sender.lock().unwrap().is_some() {
            let (w, h, _) = *self.view.lock().unwrap();
            for m in panes.next((w, h), Instant::now()) {
                if matches!(m, crate::streams::Msg::Open { stream: 0, .. }) {
                    *self.sent_view.lock().unwrap() = (w, h);
                }
                self.send(ClientMsg::Stream(m));
            }
        }
        panes.cards(session.as_deref(), host);
        drop(panes);
        self.tell_screen();
        r
    }

    /// *Show all displays*, for this session and the next ones with this computer.
    pub(crate) fn show_all_displays(&self, on: bool, store: &Mutex<Store>) {
        store.lock().unwrap().update(|c| {
            if on {
                c.all_displays.insert(self.pin_target.clone(), true);
            } else {
                c.all_displays.remove(&self.pin_target);
            }
        });
        self.panes(|p| p.turn(on));
    }

    /// For the menu: whether every display is shown (None = that isn't possible), and which of them have a
    /// window.
    pub(crate) fn all_displays(&self) -> (Option<bool>, Vec<u32>) {
        let p = self.panes.lock().unwrap();
        (p.possible().then(|| p.on()), p.places().iter().map(|(pane, _)| p.display_of(pane)).collect())
    }

    /// The host's screen has a card of its own now (§3.7).
    fn screen_card(&self) -> Option<String> {
        let screen = *self.host_screen.lock().unwrap();
        screen.card(*self.host_type.lock().unwrap())
    }

    /// What the display in a window is called, once that is known.
    pub(crate) fn name_of(&self, p: &Pane) -> Option<String> {
        let (display, kept) = {
            let panes = self.panes.lock().unwrap();
            (panes.display_of(p), if let Pane::Side(s) = p { panes.name_of(s).map(String::from) } else { None })
        };
        let list = self.displays.lock().unwrap();
        list.as_ref().filter(|_| display != 0).map(|l| l.name(display)).or(kept.map(|n| displays::display_name(&n, None)))
    }

    /// What the stats overlay says about a picture.
    fn hud_of(&self, feed: &Feed, rates: hud::Rates, audio: Option<hud::AudioHud>, latency: Option<Summary>, keyboard_captured: bool) -> hud::HudInfo {
        let cfg = *feed.config.lock().unwrap();
        let (vw, vh, _) = *feed.view.lock().unwrap();
        let (host_name, status) = (self.host_name.lock().unwrap().clone(), self.status.lock().unwrap().clone());
        // "DELL U2723QE · 1920×1080 Retina (automatic)": which display (§3.5) and its mode (§3.3).
        let name = self.displays.lock().unwrap().as_ref().map(|d| d.name(d.streamed));
        let mode = self.display_info.lock().unwrap().map(|d| format!("{} ({})", d.describe(), menu_model::display_pref_name(d.preference)));
        let display = match (name, mode) {
            (Some(n), Some(m)) => Some(format!("{n} · {m}")),
            (n, m) => n.or(m),
        };
        hud::HudInfo {
            host_name,
            video: (cfg.width, cfg.height),
            udp_video: feed.stats.udp_video.load(Ordering::Relaxed),
            codec: cfg.codec.name().to_string(),
            chroma: cfg.chroma_name().to_string(),
            decoder: feed.decoder_desc.lock().unwrap().clone(),
            rates,
            session_secs: now_us().saturating_sub(self.hud_started_us.load(Ordering::Relaxed)) / 1_000_000,
            video_bytes: feed.stats.video_received(),
            rtt_ms: self.clock.lock().unwrap().as_ref().and_then(|c| c.lock().unwrap().last_rtt_ms),
            mode: Some(Mode::from_u8(self.mode.load(Ordering::Relaxed))),
            showing_sharp: feed.stats.showing_sharp.load(Ordering::Relaxed) == 1,
            sharp_frames: feed.stats.sharp.load(Ordering::Relaxed),
            rect_frames: feed.stats.rect_frames.load(Ordering::Relaxed),
            decode_errors: feed.stats.decode_errors.load(Ordering::Relaxed),
            view: (vw, vh),
            keyboard_captured,
            audio,
            latency,
            latency_test: self.latency_test.load(Ordering::Relaxed),
            display: display.filter(|_| status.is_none()),
            status,
        }
    }

    /// Finalize latency records. The overlay's summary and what the host is told, once the host
    /// sends FrameTiming.
    pub(crate) fn latency_tick(&self) -> Option<(Summary, protocol::LatencyReport)> {
        let clock = self.clock.lock().unwrap().clone();
        let mut l = self.latency.lock().unwrap();
        match &clock {
            Some(c) => {
                let c = c.lock().unwrap();
                l.tick(now_us(), c.offset_us.is_some().then_some(&*c));
                // Only the latency test report reads it.
                if self.latency_test.load(Ordering::Relaxed) {
                    *self.clock_info.lock().unwrap() = format!(
                        "{{\"min_rtt_ms\":{},\"drift_ppm\":{:.2},\"window_samples\":{}}}",
                        crate::util::json_opt(c.min_rtt_us().map(|u| u as f64 / 1000.0)),
                        c.drift_ppm(),
                        c.window_samples()
                    );
                }
            }
            None => l.tick(now_us(), None),
        }
        l.host_timing_seen.then(|| (l.summary(), l.report()))
    }

    /// Wake the session thread out of `sleep_or_quit`. Call after changing what it waits on.
    pub(crate) fn wake_session(&self) {
        *self.session_wake.0.lock().unwrap() += 1;
        self.session_wake.1.notify_all();
    }

    /// Tell the connected host to start/stop per-frame FrameTiming (§3.4) to match
    /// `latency_active()`. Without it the host sends a second record per video frame for
    /// nothing. Starting also resets the tracker so stale half-records don't linger; stopping
    /// sends an all-unknown LatencyReport so the host stops showing the last breakdown.
    /// Queued on the input thread (`send`): the UI thread never writes to the socket, and the
    /// messages stay in order with everything else this viewer sends.
    pub(crate) fn sync_latency_enable(&self) {
        let mut enabled = self.latency_enabled.lock().unwrap();
        let want = self.latency_active();
        if *enabled == want || self.sender.lock().unwrap().is_none() {
            return;
        }
        if want {
            self.latency.lock().unwrap().reset();
        }
        self.send(ClientMsg::LatencyEnable { flags: want as u8 });
        if !want {
            let u = protocol::TIMING_UNKNOWN;
            self.send(ClientMsg::LatencyReport(protocol::LatencyReport {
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

    /// The window is closing: stops the session thread and ends the connection.
    pub(crate) fn quit(&self) {
        self.quit.store(true, Ordering::Relaxed);
        self.wake_session();
        self.abort_accept.store(true, Ordering::Relaxed);
        let sender = self.sender.lock().unwrap().clone();
        if let Some(s) = sender {
            self.close_connection(s, LocalClose::Window, Some(Duration::from_millis(500)));
        }
    }

    pub(crate) fn at_work(&self) -> AtWork {
        self.at_work.clone()
    }

    /// After `quit`, before the program ends: gives the threads that end the connection time to do it
    /// and to write how it went into the log. An attempt to connect is simply left behind.
    pub(crate) fn finish_work(&self, limit: Duration) {
        let until = Instant::now() + limit;
        while Arc::strong_count(&self.at_work) > 1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The host said what its screen shows (§3.7), or (None) a new connection starts at the desktop.
    /// Which connection there is now.
    pub(crate) fn connection(&self) -> Option<u64> {
        let live = self.sender.lock().unwrap().is_some();
        live.then(|| self.power.lock().unwrap().connection())
    }

    /// Whether this computer's text could be typed there now (`viewer::typing`), if this session may do it. None: the
    /// other computer takes no typed text.
    pub(crate) fn takes_typed_text(&self) -> Option<bool> {
        let text = self.input_caps.load(Ordering::Relaxed) & INPUT_CAPS_TEXT != 0;
        // Not at a lock screen or a question for an administrator, whoever could answer it from here.
        (text && self.sender.lock().unwrap().is_some()).then(|| *self.host_screen.lock().unwrap() == HostScreen::DESKTOP)
    }

    fn set_host_screen(&self, now: Option<HostScreen>, tx: &RenderQueue<RenderCmd>) {
        let queue = |c| self.input_tx.get().map(|q| q.send(c));
        let mut screen = self.host_screen.lock().unwrap();
        *screen = now.unwrap_or_default();
        self.input_closed.store(!screen.input, Ordering::SeqCst);
        queue(if now.is_some() { InputCmd::Gate { open: screen.input } } else { InputCmd::NewHost });
        if now.is_some() {
            tx.send(RenderCmd::Status(screen.card(*self.host_type.lock().unwrap())));
        }
        drop(screen);
        self.panes(|_| ());
    }

    /// Its screen's card again, if it has one: the connection's own status was just taken away.
    fn show_host_screen(&self, tx: &RenderQueue<RenderCmd>) {
        let screen = self.host_screen.lock().unwrap();
        if let Some(card) = screen.card(*self.host_type.lock().unwrap()) {
            tx.send(RenderCmd::Status(Some(card)));
        }
    }

    /// Tells the host this view size. One that isn't a Mac hears of the screen too, to fit its display
    /// to it, once only one display is shown (§13).
    pub(crate) fn send_view(&self, (view_w, view_h): (u16, u16)) {
        *self.sent_view.lock().unwrap() = (view_w, view_h);
        self.send(match self.screen_to_fit() {
            None => ClientMsg::ViewSize { view_w, view_h },
            Some(screen) => {
                *self.sent_screen.lock().unwrap() = screen;
                ClientMsg::ViewSizeOnScreen { view_w, view_h, screen }
            }
        });
    }

    fn screen_to_fit(&self) -> Option<ViewerScreen> {
        let can = !HostType::is_mac(*self.host_type.lock().unwrap()) && self.panes.lock().unwrap().shows_one();
        Some(*self.screen.lock().unwrap()).filter(|s| can && s.w != 0)
    }

    /// Tells the host of the screen it may fit its display to, if it doesn't know this one. Before anything
    /// can be sent it does nothing: `run_connection` comes back to it.
    pub(crate) fn tell_screen(&self) {
        if self.sender.lock().unwrap().is_none() {
            return;
        }
        if self.screen_to_fit().is_some_and(|s| s != *self.sent_screen.lock().unwrap()) {
            let sent = *self.sent_view.lock().unwrap();
            self.send_view(sent);
        }
    }

    /// Keep the pending lock across the sender check. Either the renderer sees the
    /// published sender, or Extras::ready takes its request after publication.
    #[cfg(any(windows, test))]
    pub(crate) fn codec_sender(&self, next: crate::decoding::Next) -> Option<Sender> {
        use crate::decoding::Next;
        let mut pending = self.pending_codec.lock().unwrap();
        let sender = self.sender.lock().unwrap().clone();
        if sender.is_none() && *pending != Some(Next::H264) {
            // If HEVC itself failed, dropping only 4:4:4 won't help.
            *pending = Some(next);
        }
        sender
    }

    #[cfg(any(windows, test))]
    pub(crate) fn take_pending_codec(&self) -> Option<crate::decoding::Next> {
        self.pending_codec.lock().unwrap().take()
    }

    /// Send `msg` to the current connection, if there is one.
    pub(crate) fn send(&self, msg: ClientMsg) {
        if let Some(tx) = self.input_tx.get() {
            let _ = tx.send(InputCmd::Msg(msg));
            return;
        }
        let s = self.sender.lock().unwrap().clone();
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
    ///
    /// Don't hold the lock on `sender` meanwhile: the queue needs it for the input before the close.
    pub(crate) fn close_connection(&self, s: Sender, why: LocalClose, wait: Option<Duration>) {
        self.local_close.lock().unwrap().get_or_insert(why);
        let tx = self.input_tx.get().filter(|_| !s.write_stalled(STALL_SHUTDOWN));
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
}

enum InputCmd {
    /// Send to the current connection.
    Msg(ClientMsg),
    /// A new connection: nothing is held back or held down.
    NewHost,
    /// Bind writes to this connection in queue order, even if the worker is several batches behind.
    Connected(Sender),
    /// Whether the host's screen takes input (§3.7). Opens for what is queued after it.
    Gate { open: bool },
    /// After the input queued before it: send `ReleaseAll` on `sender`, shut it down, and
    /// signal `ack`. See `close_connection`.
    Close { sender: Sender, ack: Option<mpsc::Sender<()>> },
}

/// Most queued commands handled (and their input merged) in one go.
const INPUT_BATCH_MAX: usize = 4096;
/// A write blocked this long means the link is stalled: closing doesn't queue a ReleaseAll behind it.
const STALL_SHUTDOWN: Duration = Duration::from_millis(250);

/// `at_start` runs first on the new thread (its priority).
pub(crate) fn start_input_thread(shared: Arc<Shared>, at_start: fn()) {
    let (tx, rx) = mpsc::channel::<InputCmd>();
    if shared.input_tx.set(tx).is_err() {
        return;
    }
    // Keeping Shared here would keep our own channel open after the viewer exits.
    let closed = shared.input_closed.clone();
    let _ = std::thread::Builder::new().name("glide-input".into()).spawn(move || {
        at_start();
        let mut queue = InputQueue::default();
        while let Ok(first) = rx.recv() {
            // Merge directly as we dequeue. Never wait for another event to fill a batch.
            let batch = std::iter::once(first).chain(rx.try_iter()).take(INPUT_BATCH_MAX);
            queue.run(&closed, batch);
        }
    });
}

#[derive(Default)]
struct InputQueue {
    gate: InputGate,
    pending: input::Batch,
    sender: Option<Sender>,
}

impl InputQueue {
    fn flush(&mut self) {
        let msgs = self.pending.drain();
        let Some(s) = &self.sender else { return };
        for m in msgs {
            // A policy refusal applies only to this message. A broken link closes the
            // sender, but the next Connected command may already have input behind it.
            if s.send(&m).is_err() && s.is_closed() {
                self.sender = None;
                break;
            }
        }
    }

    fn run(&mut self, closed: &AtomicBool, batch: impl IntoIterator<Item = InputCmd>) {
        for c in batch {
            let msg = match c {
                InputCmd::Msg(_) if self.sender.is_none() => continue,
                InputCmd::Msg(m) => {
                    if closed.load(Ordering::SeqCst) {
                        if let Some(release) = self.gate.set_open(false) {
                            self.pending.push(release);
                        }
                    }
                    self.gate.filter(m)
                }
                InputCmd::NewHost => {
                    *self = Self::default();
                    None
                }
                InputCmd::Connected(sender) => {
                    // A HostState may already have closed the gate during setup.
                    self.sender = Some(sender);
                    None
                }
                InputCmd::Gate { open } => self.gate.set_open(open),
                InputCmd::Close { sender, ack } => {
                    self.flush();
                    if self.gate.is_open() {
                        let _ = sender.send(&ClientMsg::ReleaseAll);
                    }
                    sender.shutdown();
                    // A late close can belong to a previous connection.
                    if self.sender.as_ref().is_some_and(Sender::is_closed) {
                        self.sender = None;
                    }
                    if let Some(a) = ack {
                        let _ = a.send(());
                    }
                    None
                }
            };
            if let Some(m) = msg {
                self.pending.push(m);
            }
        }
        self.flush();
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

/// A session started: stamp its saved connection's "last used" (Connections window, tray order).
fn record_last_use(store: &Mutex<Store>, pin_target: &str) {
    store.lock().unwrap().update(|c| crate::connections::touch(c, pin_target, std::time::SystemTime::now()));
}

pub(crate) fn set_status(s: &Session, text: Option<String>) {
    if put_status(&s.shared, &s.tx, text) {
        s.platform.post(Event::Title);
    }
}

/// True if it is another one.
fn put_status(shared: &Shared, tx: &RenderQueue<RenderCmd>, text: Option<String>) -> bool {
    let changed = {
        let mut st = shared.status.lock().unwrap();
        let c = *st != text;
        *st = text.clone();
        c
    };
    if changed {
        // The status card may include typed addresses and free-form server responses. Log the
        // connection outcome at its source instead.
        tx.send(RenderCmd::Status(text));
        shared.panes(|_| ()); // the other windows say it, too
    }
    changed
}

/// Sleep up to `d`. Returns true if quit was requested, false once `d` has passed or anything
/// else called `wake_session` (pause/resume, managed-session progress): callers re-check their
/// state either way. Blocks on `session_wake` instead of polling.
fn sleep_or_quit(shared: &Shared, d: Duration) -> bool {
    let gen = *shared.session_wake.0.lock().unwrap();
    wait_since(shared, d, gen)
}

/// For a redial, remember the generation from before the attempt: a Disconnect or a new
/// request during DNS, authentication or teardown must also interrupt the ensuing delay.
fn wait_since(shared: &Shared, d: Duration, gen: u64) -> bool {
    let end = Instant::now() + d;
    let mut g = shared.session_wake.0.lock().unwrap();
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

impl Attempt {
    /// It answered, there or through its meeting point: there is nothing to wake.
    fn shows_it_is_awake(&self) -> bool {
        match self {
            Attempt::Connected { .. } | Attempt::InboundFailed(_) => true,
            Attempt::DialFailed(e) | Attempt::NoAnswer(e) => !e.nobody_there(),
            Attempt::Again | Attempt::Quit => false,
        }
    }
}

/// Connect/listen forever; run one connection at a time; survive disconnects and auth failures.
pub(crate) fn session_thread(mut s: Session) {
    let mut incoming = s.connector.incoming.take();
    let s = &s;
    let (connector, shared) = (&s.connector, &s.shared);
    let id = &shared.log_id;
    let mut round = 0u64;
    let mut listener: Option<std::net::TcpListener> = None;
    // Both mode: why the listener isn't up (shown in the status line); retried every round.
    let mut listen_problem: Option<String> = None;
    // Prefix shown in front of the waiting text (e.g. last error).
    let mut note: Option<String> = None;
    let mut ever_connected = false;
    // Listen mode: per-IP backoff after failed handshakes.
    let mut backoff = peers::Backoff::default();
    let mut redial = ReconnectBackoff::default();
    let mut retry = None;
    // The last connection admission control dropped, and when: stays in the status line for a
    // while (both mode rewrites the status every round).
    let last_refused: std::cell::RefCell<Option<(String, Instant)>> = std::cell::RefCell::new(None);
    // Cached Tailscale status for Tailscale-first dial resolution (refreshed periodically).
    let mut ts_cache: Option<(Instant, Option<crate::tailscale::Status>)> = None;
    // A substituted Tailscale address that connected but failed before authenticating: dial the
    // saved address only, for the rest of this session thread (net::try_substitutes).
    let skip_substitute = Arc::new(AtomicBool::new(false));
    let mut elsewhere = super::elsewhere::Elsewhere::default();
    // `Platform::left` was told since the user last asked for a connection.
    let mut left = false;
    let all = s.platform.store().lock().unwrap().config.all_displays.get(&shared.pin_target) == Some(&true);
    shared.panes(|p| p.turn(all));
    // The person wants this connection: a computer that doesn't answer is woken (§12.3). One that
    // was lost is only tried again.
    let mut wanted = true;
    let mut waker: Option<Waker> = None;
    // The host restarts because the person wanted that, and is waited for until then.
    let mut back_by: Option<Instant> = None;
    loop {
        let wake = *shared.session_wake.0.lock().unwrap();
        let delay = retry.take();
        if shared.quit.load(Ordering::Relaxed) {
            return;
        }
        // Managed mode (Glide Cloud): a relayed session runs once, never redialed.
        if let Some(run_managed) = s.platform.take_managed() {
            listener = None;
            shared.paused.store(false, Ordering::Relaxed);
            if run_managed(s) {
                return;
            }
            note = None;
            continue;
        }
        if let Some(line) = s.platform.managed_status() {
            // A request in progress ("Waiting for Studio to approve…") or how the last one ended.
            listener = None;
            set_status(s, Some(line));
            if sleep_or_quit(shared, Duration::from_millis(200)) {
                return;
            }
            continue;
        }
        if !s.platform.lan_allowed() {
            // LAN mode off (org setting or DisableLANMode): neither listen nor dial.
            listener = None;
            set_status(s, Some(s.platform.idle_line()));
            if sleep_or_quit(shared, Duration::from_millis(500)) {
                return;
            }
            continue;
        }
        if shared.paused.load(Ordering::Relaxed) {
            // Tray "Disconnect": stop listening too, so the host can't reconnect until "Connect".
            redial = ReconnectBackoff::default();
            listener = None;
            note = None;
            if !std::mem::replace(&mut left, true) {
                s.platform.left();
            }
            (wanted, waker, back_by) = (true, None, None);
            let because = shared.paused_because.lock().unwrap().clone();
            let status = paused_status(&connector.target, shared, ever_connected);
            set_status(s, Some(because.map_or_else(|| status.clone(), |b| format!("{b}\n{status}"))));
            if sleep_or_quit(shared, Duration::from_millis(200)) {
                return;
            }
            continue;
        }
        left = false;
        shared.abort_accept.store(false, Ordering::Relaxed);
        *shared.paused_because.lock().unwrap() = None;
        let host = shared.host_name.lock().unwrap().clone();
        if back_by.is_some_and(|t| Instant::now() >= t) {
            stay_away(shared, Ended::Restarting, &host);
            continue;
        }
        if std::mem::take(&mut wanted) {
            waker = wake_when_silent(s, ever_connected);
        }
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
                    None => format!("Connecting to {label}… (it can also connect to this PC)"),
                }
            }
        };
        let label = if ever_connected { host.clone() } else { shared.connect_label.clone() };
        let text = match &note {
            _ if back_by.is_some() => format!("{host} is restarting. Waiting for it to come back…"),
            _ if waker.as_ref().is_some_and(|w| w.phase() == Phase::Waking) => waking_line(&label),
            _ if waker.as_ref().is_some_and(|w| w.phase() == Phase::GaveUp) => gave_up_line(s, &label),
            Some(n) if n.ends_with('…') => n.clone(), // already a complete status line
            Some(n) => format!("{n} — {waiting}"),
            None => waiting.clone(),
        };
        let text = match last_refused.borrow().as_ref() {
            Some((line, at)) if at.elapsed() < REFUSAL_SHOWN => format!("{line} — {text}"),
            _ => text,
        };
        set_status(s, Some(text));
        // Show the failure and dim the last frame before waiting, even on a long backoff.
        if let Some((d, before)) = delay {
            if wait_since(shared, d, before) {
                return;
            }
            if *shared.session_wake.0.lock().unwrap() != before {
                redial = ReconnectBackoff::default();
            }
            continue;
        }

        // Trust state for this attempt: the pinned host key (if paired) and our identity.
        let may_pair = s.platform.pairing_allowed();
        let (pinned, known) = {
            let st = s.platform.store().lock().unwrap();
            (st.config.pinned_key_or(&shared.pin_target, shared.pin_fallback.as_deref()), st.config.known_keys(&shared.pin_target))
        };
        let mut auth = Auth {
            kind: crate::net::SessionKind::Ordinary,
            identity: connector.identity.clone(),
            name: hello_name(&connector.hello),
            target: shared.pin_target.clone(),
            pinned,
            known,
            request_pairing: shared.repair.load(Ordering::Relaxed) && may_pair,
            pairing: s.platform.pairing(),
            inbound_pairing: {
                let sh = shared.clone();
                let platform = s.platform.clone();
                Arc::new(move || platform.pairing_allowed() && sh.inbound_pairing.lock().unwrap().is_open(Instant::now()))
            },
        };
        if auth.pinned.is_none() && !may_pair {
            // Not paired with this Mac, and the organization turned local pairing off.
            listener = None;
            set_status(s, Some(crate::net::PAIRING_DISABLED.into()));
            if sleep_or_quit(shared, Duration::from_secs(1)) {
                return;
            }
            continue;
        }
        let hello = hello_for(s);
        // Admission control dropped a connection (wrong address, backing off): say so, instead of
        // leaving the user to wonder why the Mac can't connect.
        let refused = |line: String| {
            set_status(s, Some(format!("{line} — {waiting}")));
            *last_refused.borrow_mut() = Some((line, Instant::now()));
        };
        round += 1;
        let started = Instant::now();
        let attempt = match (incoming.take(), &connector.target) {
            (Some((conn, ip)), _) => inbound_connected(s, conn, ip),
            (None, Target::Listen(port)) => {
                if listener.is_none() {
                    match crate::net::bind_listener(*port) {
                        Ok(l) => {
                            crate::viewer_log!("listening on port {port}");
                            listener = Some(l);
                        }
                        Err(e) => {
                            if note.is_none() {
                                crate::viewer_log!("{id}: cannot listen on port {port}: {}, retry in 2 s", e.kind());
                            }
                            note = Some(format!("Cannot listen on port {port}: {e}"));
                            if sleep_or_quit(shared, Duration::from_secs(2)) {
                                return;
                            }
                            continue;
                        }
                    }
                }
                accept_round(s, listener.as_ref().unwrap(), &auth, &hello, &mut backoff, None, &refused)
            }
            (None, Target::Connect(addr)) => {
                let ts = cached_tailscale(s, &mut ts_cache);
                match dial(s, addr, Duration::from_secs(5), &auth, &hello, ts, &skip_substitute, &mut elsewhere, &Arc::default()) {
                    Ok(conn) => Attempt::Connected { conn, inbound: false },
                    Err(e) => Attempt::DialFailed(e),
                }
            }
            (None, Target::Both { addr, port }) => {
                if listener.is_none() {
                    match crate::net::bind_listener(*port) {
                        Ok(l) => {
                            crate::viewer_log!("listening on port {port} (the other computer may connect too)");
                            listener = Some(l);
                            listen_problem = None;
                        }
                        Err(e) => {
                            if listen_problem.is_none() {
                                crate::viewer_log!("cannot listen on port {port}: {e}; dialing only");
                            }
                            listen_problem = Some(format!("port {port} is in use, so the other computer can't connect to this PC"));
                        }
                    }
                }
                let ts = cached_tailscale(s, &mut ts_cache);
                both_round(s, addr, listener.as_ref(), &mut auth, &hello, &mut backoff, &refused, ts, &skip_substitute, &mut elsewhere)
            }
        };
        if attempt.shows_it_is_awake() {
            waker = None;
        }
        let direction = match &attempt {
            Attempt::InboundFailed(_) | Attempt::Connected { inbound: true, .. } => "inbound",
            Attempt::NoAnswer(_) => "no answer in either direction",
            _ => "outbound",
        };
        let elapsed = started.elapsed().as_millis();
        let failed = |e: &ConnectError, retry: Duration| {
            crate::viewer_log!(
                "{id}: attempt {round} ({direction}) failed after {elapsed} ms: {}, retry in {} ms",
                e.log_reason(), retry.as_millis()
            );
        };
        let (conn, inbound) = match attempt {
            Attempt::Quit => return,
            Attempt::Again => continue,
            Attempt::Connected { conn, inbound } => (conn, inbound),
            Attempt::InboundFailed(e) | Attempt::DialFailed(e) | Attempt::NoAnswer(e) if e.is_unknown_viewer() => {
                // The host no longer knows our key: ask to pair (same pinned host key) next time.
                let d = Duration::from_secs(2);
                failed(&e, d);
                shared.repair.store(true, Ordering::Relaxed);
                note = Some(e.user_message(&host));
                retry = Some((d, wake));
                continue;
            }
            Attempt::InboundFailed(e) if matches!(connector.target, Target::Both { .. }) && matches!(e, ConnectError::HostIsV1 | ConnectError::ClosedBeforeHandshake | ConnectError::Io(_)) => {
                // Both mode: usually a connection the Mac made while this PC was busy dialing,
                // already given up by the Mac (closed before its preamble). Not worth a message.
                failed(&e, Duration::ZERO);
                continue;
            }
            Attempt::InboundFailed(e) => {
                // Inbound peers are untrusted until their key checks out: keep listening.
                let retry = Duration::from_millis(200);
                failed(&e, retry);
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
                if sleep_or_quit(shared, retry) {
                    return;
                }
                continue;
            }
            Attempt::DialFailed(e) => {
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
                // Keep both mode listening regularly, and check promptly for a wake or restart.
                let back_off = matches!(connector.target, Target::Connect(_))
                    && back_by.is_none()
                    && waker.as_ref().is_none_or(|w| w.phase() == Phase::GaveUp);
                let d = match &e {
                    ConnectError::Refused { .. } | ConnectError::Rejected(protocol::AUTH_BUSY) => Duration::from_secs(5),
                    ConnectError::Resolve(_) | ConnectError::Io(_) | ConnectError::Away { .. } | ConnectError::ClosedBeforeHandshake if back_off => redial.next(),
                    _ => Duration::from_secs(2),
                };
                failed(&e, d);
                retry = Some((d, wake));
                continue;
            }
            Attempt::NoAnswer(e) => {
                // Both mode: the round already waited for the Mac to dial in; go again at once.
                failed(&e, Duration::ZERO);
                let label = if ever_connected { host.clone() } else { connector.target.addr().unwrap_or_default() };
                note = Some(e.user_message(&label));
                continue;
            }
        };
        crate::viewer_log!("{id}: attempt {round} ({direction}) authenticated after {elapsed} ms");
        {
            // A pin found under the listen-mode fallback key moves to the address key, so the
            // pairing survives switching modes (and "Forget host" finds it).
            let mut st = s.platform.store().lock().unwrap();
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
        if conn.known {
            let mut name = None;
            s.platform.store().lock().unwrap().update(|c| name = c.recognize(&shared.pin_target, &conn.host_key, conn.peer().map(|p| p.port())));
            crate::viewer_log!("{id}: recognized a computer that is already paired");
            *shared.just_known.lock().unwrap() = name.map(|n| crate::pins::known_line(&n));
        }
        if conn.paired && !s.platform.pairing_allowed() {
            // The organization turned pairing off while the codes were being compared.
            crate::viewer_log!("pairing was turned off by your organization while pairing; not pinning");
            drop(conn);
            note = Some(crate::net::PAIRING_DISABLED.into());
            if sleep_or_quit(shared, Duration::from_secs(1)) {
                return;
            }
            continue;
        }
        if conn.paired {
            let saved = s.platform.store().lock().unwrap().pin_host(&shared.pin_target, &conn.host_key, &conn.host_name);
            if let Err(e) = saved {
                crate::viewer_log!("warning: could not save the pairing: {e}");
                let notice = format!("Glide connected for this session, but could not save the pairing. You may need to pair again next time.\n\n{e}");
                s.platform.post(Event::PairingNotSaved(notice));
            } else {
                *shared.just_paired.lock().unwrap() = Some(crate::handshake::fingerprint(&conn.host_key));
            }
            shared.repair.store(false, Ordering::Relaxed);
            // Like the Mac's window, one successful pairing closes this PC's inbound window.
            shared.inbound_pairing.lock().unwrap().close(Instant::now());
        }
        if shared.paused.load(Ordering::Relaxed) {
            // Disconnect, while this was being connected.
            crate::viewer_log!("disconnected by the user while connecting");
            continue;
        }
        record_last_use(s.platform.store(), &shared.pin_target);
        ever_connected = true;
        back_by = None;
        *last_refused.borrow_mut() = None;
        let sk = SkSetup { usable: sk_usable(s, &connector.hello, None), usb: usb_usable(s, &hello, None), host_label: sk_host_label(s) };
        let place = if inbound { None } else { PlaceLookup::start(s, &conn) };
        if let Some(peer) = Place::of(s).usual_peer(&conn, &shared.pin_target).filter(|_| !inbound && conn.away().is_none()) {
            s.platform.store().lock().unwrap().remember_host(&shared.pin_target, &conn.host_key, Some(peer.port()), None);
        }
        let start = now_us();
        let clock = conn.clock.clone();
        let identity = crate::identity_details::connected(crate::own_key::Role::Viewer, conn.host_key, conn.identity_check, false);
        let reason = run_connection(s, conn, sk);
        drop(identity);
        redial.disconnected(start, clock.lock().unwrap().last_pong_us);
        if let Some(p) = place {
            p.keep(s);
        }
        match reason {
            None => return, // quitting
            Some(_) => {
                if shared.reconnect.swap(false, Ordering::Relaxed) || shared.paused.load(Ordering::Relaxed) {
                    redial = ReconnectBackoff::default();
                    note = None; // on purpose: reconnect right away (or pause)
                    continue;
                }
                let ended = shared.power.lock().unwrap().ended(Instant::now());
                match ended {
                    Some(Ended::Restarting) => back_by = Some(Instant::now() + crate::power::RESTART_LIMIT),
                    Some(e) => {
                        stay_away(shared, e, &conn_name(shared));
                        continue;
                    }
                    None => {}
                }
                note = Some(if shared.host_app.lock().unwrap().restarting() { "Glide is being updated there" } else { "Connection lost" }.into());
                if let Target::Connect(_) = connector.target {
                    let d = if back_by.is_some() { Duration::from_secs(2) } else { redial.next() };
                    retry = Some((d, wake));
                }
            }
        }
    }
}

fn conn_name(shared: &Shared) -> String {
    shared.host_name.lock().unwrap().clone()
}

/// The computer is off or asleep because the person wanted that: no more attempts until they do.
fn stay_away(shared: &Shared, e: Ended, host: &str) {
    let line = e.line(host, shared.power.lock().unwrap().wakes());
    crate::viewer_log!("staying disconnected: {e:?}");
    *shared.paused_because.lock().unwrap() = Some(line);
    shared.paused.store(true, Ordering::Relaxed);
}

fn waking_line(host: &str) -> String {
    format!("Waking {host}…")
}

fn gave_up_line(s: &Session, host: &str) -> String {
    let cards = power::saved_cards(&s.platform.store().lock().unwrap().config, &s.shared.pin_target);
    format!("{host} doesn’t answer, and couldn’t be woken. {}", crate::power::wake_advice(&cards))
}

/// Something that wakes the computer once it hasn't answered for a moment. None: nothing is known to
/// wake it with, or it isn't in a network of this computer.
fn wake_when_silent(s: &Session, ever_connected: bool) -> Option<Waker> {
    s.connector.target.addr()?;
    let cards = power::saved_cards(&s.platform.store().lock().unwrap().config, &s.shared.pin_target);
    if crate::power::wake_plan(&crate::power::networks(), &cards).is_empty() {
        return None;
    }
    let label = if ever_connected { conn_name(&s.shared) } else { s.shared.connect_label.clone() };
    let (shared, tx) = (s.shared.clone(), s.tx.clone());
    let changed = move |p| {
        if p == Phase::Waking && !shared.paused.load(Ordering::Relaxed) && shared.sender.lock().unwrap().is_none() {
            put_status(&shared, &tx, Some(waking_line(&label)));
        }
    };
    // The networks can change meanwhile: a laptop that has just woken up itself.
    Some(Waker::start(Default::default(), move || crate::power::send_wake(&crate::power::wake_plan(&crate::power::networks(), &cards)), changed))
}

/// Lazily refresh Tailscale status at most once every 30 s while disconnected (on this session
/// thread, never the UI thread). None while LAN mode is off: a tailnet address is direct too.
fn cached_tailscale<'a>(s: &Session, cache: &'a mut Option<(Instant, Option<crate::tailscale::Status>)>) -> Option<&'a crate::tailscale::Status> {
    if !s.connector.prefer_tailscale || !s.platform.lan_allowed() {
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

/// A failed first visit has no Connection to carry the known key back. Wait for the
/// handshake to return before writing settings so proof learning can finish first.
fn usual_handshake(
    stream: std::net::TcpStream,
    auth: &mut Auth,
    hello: &ClientMsg,
    turn: &crate::net::Turn,
    store: &Mutex<Store>,
) -> Result<Connection, ConnectError> {
    let known = std::cell::Cell::new(None);
    let progress = |step| {
        if let crate::net::Progress::Known(key, port) = step {
            known.set(Some((key, port)));
        }
    };
    let result = Connection::handshake(stream, auth, hello, crate::net::HANDSHAKE_TIMEOUT, &progress, None, turn);
    if let (Err(_), Some((key, port))) = (&result, known.get()) {
        let mut st = store.lock().unwrap();
        st.update(|c| _ = c.recognize(&auth.target, &key, port));
        // A Tailscale substitute can fall through to the saved address in this same dial.
        auth.pinned = st.config.pinned_key(&auth.target);
        auth.known = st.config.known_keys(&auth.target);
    }
    result
}

/// TCP connect (within `timeout`, the peer's Tailscale address first when enabled, then the
/// saved address) + handshake (`net::dial_candidates`). A paired computer that isn't there is called
/// through its meeting point too, if there is one.
///
/// Where the computer was found the last time comes before the saved address, its names on the
/// network after it (`find_again`): prefer the saved address's failure, but don't
/// call a slow answer on another route silence. A direct way in
/// this network gets a moment before all of them (`direct_way`).
fn dial(
    s: &Session,
    addr: &str,
    timeout: Duration,
    auth: &Auth,
    hello: &ClientMsg,
    ts: Option<&crate::tailscale::Status>,
    skip_substitute: &Arc<AtomicBool>,
    elsewhere: &mut super::elsewhere::Elsewhere,
    answered: &Arc<AtomicBool>, // something took the connection at the saved address
) -> Result<Connection, ConnectError> {
    let shared = &s.shared;
    let place = Place::of(s);
    let port = auth.pinned.map(|_| place.port.unwrap_or(protocol::DEFAULT_PORT));
    let candidates = place.candidates(crate::tailscale::resolve_dial(addr, port, ts, s.connector.prefer_tailscale).candidates, auth);
    let networks = s.platform.networks();
    let ways = if auth.request_pairing {
        Vec::new()
    } else {
        let st = s.platform.store().lock().unwrap();
        crate::direct_way::ways(&st.config, &shared.pin_target, shared.pin_fallback.as_deref(), &candidates, &networks)
    };
    let saved_target = candidates.last().map(String::as_str).unwrap_or(addr);
    let vpn_fallbacks = if ways.is_empty()
        && !auth.request_pairing
        && auth.pinned.is_some()
        && crate::direct_way::should_race_local_fallbacks(saved_target, &networks, false)
    {
        crate::find_again::local_fallbacks(saved_target, &place.names, place.found_at.as_deref(), &place.wake_ips, &place.others)
    } else {
        Vec::new()
    };
    let raced_local = !vpn_fallbacks.is_empty();
    let slow = Arc::new(AtomicBool::new(false));
    let note_slow = {
        let slow = slow.clone();
        move |e: &ConnectError| {
            if e.slow_connection() {
                slow.store(true, Ordering::Relaxed);
            }
        }
    };
    let connect = {
        let (auth, hello, note_slow) = (auth.clone(), hello.clone(), note_slow.clone());
        move |stream, turn: &crate::net::Turn| Connection::from_stream_in_turn(stream, &auth, &hello, turn).inspect_err(&note_slow)
    };
    let direct = {
        let (connect, answered) = (connect.clone(), answered.clone());
        move |w, turn: &crate::net::Turn| {
            let stream = crate::direct_way::connect(w)?;
            let mut conn = connect(stream, turn)?;
            answered.store(true, Ordering::Relaxed);
            crate::viewer_log!("connected directly at {} from {}", w.to, w.from);
            conn.came_directly(w);
            Ok(conn)
        }
    };
    let mut usual = {
        let (mut auth, hello, platform) = (auth.clone(), hello.clone(), s.platform.clone());
        let (pin, skip_substitute, answered) = (auth.pinned, skip_substitute.clone(), answered.clone());
        let addr = addr.to_string();
        move |turn: &crate::net::Turn| {
            use crate::find_again::{try_names, worth_looking, NAME_TIMEOUT};
            let mut handshake = |s| {
                usual_handshake(s, &mut auth, &hello, turn, platform.store()).inspect_err(&note_slow)
            };
            let mut skip = skip_substitute.load(Ordering::Relaxed);
            let before = crate::net::try_substitutes(&candidates, timeout, &mut skip, &mut handshake);
            // Not when the substitute only came too late.
            if !turn.is_over() {
                skip_substitute.store(skip, Ordering::Relaxed);
            }
            if let Some(r) = before {
                return r;
            }
            let target = candidates.last().unwrap_or(&addr);
            let saved = crate::net::tcp_connect(target, timeout).and_then(|s| {
                answered.store(true, Ordering::Relaxed);
                handshake(s)
            });
            match saved {
                Err(e) if worth_looking(&e) && !raced_local && !turn.is_over() => {
                    let fallbacks;
                    let (names, others): (&[String], &[String]) = if crate::find_again::is_local_name(target) {
                        fallbacks = crate::find_again::local_fallbacks(target, &place.names, place.found_at.as_deref(), &place.wake_ips, &place.others);
                        (&[], &fallbacks)
                    } else {
                        (&place.names, &place.others)
                    };
                    try_names(target, names, others, pin, timeout.min(NAME_TIMEOUT), &mut handshake).unwrap_or(Err(e))
                }
                other => other,
            }
        }
    };
    let answered_fb = answered.clone();
    let home = move |turn: &Arc<crate::net::Turn>| {
        let (a, b) = (turn.clone(), turn.clone());
        let result = if !vpn_fallbacks.is_empty() {
            let c = turn.clone();
            let fb_timeout = timeout.min(crate::find_again::NAME_TIMEOUT);
            crate::direct_way::race_fallbacks(
                vpn_fallbacks,
                turn,
                move |name| {
                    let stream = crate::net::tcp_connect(name, fb_timeout)?;
                    let conn = connect(stream, &c)?;
                    answered_fb.store(true, Ordering::Relaxed);
                    Ok(conn)
                },
                move || usual(&b),
            )
        } else {
            crate::direct_way::race(ways, turn, move |w| direct(w, &a), move || usual(&b))
        };
        result.map_err(|e| home_failure(e, slow.load(Ordering::Relaxed)))
    };
    let given_up = || shared.quit.load(Ordering::Relaxed) || shared.paused.load(Ordering::Relaxed);
    elsewhere.dial(s.platform.store(), s.platform.elsewhere_allowed(), shared.pin_fallback.as_deref(), auth, hello, given_up, home)
}

fn home_failure(saved: ConnectError, slow: bool) -> ConnectError {
    if slow && saved.nobody_there() { ConnectError::slow() } else { saved }
}

/// What the pin of the computer dialed says about where it may be (config `network_names`, `found_at`, `wake`).
#[derive(Default)]
struct Place {
    names: Vec<String>,
    found_at: Option<String>,
    port: Option<u16>,
    /// The other addresses it is paired under.
    others: Vec<String>,
    /// Usable LAN card IPv4 addresses reported by the host (`PowerCaps`).
    wake_ips: Vec<std::net::IpAddr>,
}

impl Place {
    fn of(s: &Session) -> Place {
        let st = s.platform.store().lock().unwrap();
        let pin = st.config.pinned_hosts.get(&s.shared.pin_target);
        let others = st.config.other_addresses(&s.shared.pin_target, s.shared.pin_fallback.as_deref());
        let wake_ips = st
            .config
            .wake
            .get(&s.shared.pin_target)
            .or_else(|| s.shared.pin_fallback.as_deref().and_then(|f| st.config.wake.get(f)))
            .into_iter()
            .flatten()
            .filter_map(crate::power::Card::from_json)
            .filter(crate::power::Card::usable)
            .map(|c| std::net::IpAddr::V4(c.ip))
            .collect();
        pin.map(|p| Place { names: p.network_names.clone(), found_at: p.found_at.clone(), port: p.port, others, wake_ips }).unwrap_or_default()
    }

    /// Where `conn` leads, if that says something about the saved address: not over a direct way
    /// (unless the saved target is a `.local` mDNS name, which still wants its peer IP and unicast
    /// DNS learned for VPN fallback), nor at another address that the computer is paired under.
    fn usual_peer(&self, conn: &Connection, target: &str) -> Option<std::net::SocketAddr> {
        let other = |p: &std::net::SocketAddr| self.others.iter().any(|o| crate::find_again::ip_of(o) == Some(crate::peers::canonical(p.ip())));
        conn.peer().filter(|p| (!conn.direct() || crate::find_again::is_local_name(target)) && !other(p))
    }

    /// `candidates` with the last known place just before the saved address (the last one).
    fn candidates(&self, mut candidates: Vec<String>, auth: &Auth) -> Vec<String> {
        if let (Some(at), Some(_), Some(saved)) = (&self.found_at, auth.pinned, candidates.last()) {
            if crate::find_again::applies(saved) && crate::find_again::applies(at) && at != saved {
                candidates.insert(candidates.len() - 1, at.clone());
            }
        }
        candidates
    }
}

/// After connecting to a computer whose address can change: keep where it is now, and look up its name
/// on the network meanwhile (a slow lookup must not hold up the session). The names are kept when the
/// session ends (`PlaceLookup::keep`).
struct PlaceLookup {
    dns: std::sync::mpsc::Receiver<Option<String>>,
    host_name: String,
    key: [u8; 32],
    found_at: Option<String>,
}

impl PlaceLookup {
    fn start(s: &Session, conn: &Connection) -> Option<PlaceLookup> {
        let target = &s.shared.pin_target;
        if !crate::find_again::applies(target) && !crate::find_again::is_local_name(target) {
            return None;
        }
        let before = Place::of(s);
        let peer = before.usual_peer(conn, target);
        let found_at = crate::find_again::found_at(target, peer, before.found_at.as_deref());
        // Its own name at once; what DNS said before stays until the lookup is done.
        let mut names = before.names;
        for n in crate::find_again::names(&conn.host_name, None) {
            names.retain(|o| !o.ends_with(".local"));
            names.push(n);
        }
        s.platform.store().lock().unwrap().remember_place(target, &conn.host_key, names, found_at.clone());
        let (tx, dns) = std::sync::mpsc::channel();
        if let Some(ip) = peer.map(|p| crate::peers::canonical(p.ip())).filter(|ip| crate::find_again::applies(&crate::tailscale::format_host_port(&ip.to_string(), 1))) {
            let _ = std::thread::Builder::new().name("glide-name".into()).spawn(move || tx.send(crate::find_again::reverse_lookup(ip)));
        }
        Some(PlaceLookup { dns, host_name: conn.host_name.clone(), key: conn.host_key, found_at })
    }

    fn keep(self, s: &Session) {
        // Nothing yet (or connected through Tailscale): what is known stays.
        if let Ok(Some(dns)) = self.dns.try_recv() {
            let names = crate::find_again::names(&self.host_name, Some(&dns));
            s.platform.store().lock().unwrap().remember_place(&s.shared.pin_target, &self.key, names, self.found_at);
        }
    }
}

/// Accept one admitted peer (listen mode: wait forever; both mode: up to `wait`). `refused`
/// shows connections dropped by admission control in the status line.
fn accept_round(
    s: &Session,
    listener: &std::net::TcpListener,
    auth: &Auth,
    hello: &ClientMsg,
    backoff: &mut peers::Backoff,
    wait: Option<Duration>,
    refused: &dyn Fn(String),
) -> Attempt {
    let shared = &s.shared;
    let allowed = || s.platform.store().lock().unwrap().config.allowed_peers.clone();
    match peers::accept_admitted_within(listener, auth, hello, &shared.abort_accept, &allowed, backoff, crate::net::HANDSHAKE_TIMEOUT, wait, refused) {
        Ok(Some((conn, ip))) => inbound_connected(s, conn, ip),
        Ok(None) if shared.quit.load(Ordering::Relaxed) => Attempt::Quit,
        Ok(None) => Attempt::Again, // paused, or `wait` ran out
        Err(e) => Attempt::InboundFailed(e),
    }
}

/// A Mac that dialed this PC authenticated (here, or in the app's hand-off, `Connector::incoming`).
fn inbound_connected(s: &Session, conn: Connection, ip: std::net::IpAddr) -> Attempt {
    // Trust on first use: pin the first host IP that authenticates; if the paired Mac (its pinned
    // key checked out) came from a new address, the pin follows it.
    let mut change = peers::PinChange::Unchanged;
    s.platform.store().lock().unwrap().update(|c| change = peers::pin_after_session(&mut c.allowed_peers, ip));
    let note = match change {
        peers::PinChange::Unchanged => None,
        peers::PinChange::Pinned => {
            crate::viewer_log!("pinned host {ip} (config allowed_peers); other IPs are now refused");
            Some(format!("pinned host {ip}"))
        }
        peers::PinChange::Moved { from } => {
            crate::viewer_log!("the paired computer now connects from {ip} (was {from}); allowed_peers updated");
            Some(format!("the other computer's address changed to {ip}"))
        }
    };
    if note.is_some() {
        *s.shared.just_pinned.lock().unwrap() = note;
    }
    Attempt::Connected { conn, inbound: true }
}

/// One round of both mode, holding at most one connection: take a Mac that dialed in while we
/// were busy (it waits in the kernel backlog), else dial the Mac briefly, else give the Mac a
/// couple of seconds to dial in. Whichever direction the network allows connects.
fn both_round(
    s: &Session,
    addr: &str,
    listener: Option<&std::net::TcpListener>,
    auth: &mut Auth,
    hello: &ClientMsg,
    backoff: &mut peers::Backoff,
    refused: &dyn Fn(String),
    ts: Option<&crate::tailscale::Status>,
    skip_substitute: &Arc<AtomicBool>,
    elsewhere: &mut super::elsewhere::Elsewhere,
) -> Attempt {
    let shared = &s.shared;
    if let Some(l) = listener {
        match accept_round(s, l, auth, hello, backoff, Some(Duration::ZERO), refused) {
            Attempt::Again if !shared.paused.load(Ordering::Relaxed) => {}
            other => return other,
        }
    }
    let answered = Arc::new(AtomicBool::new(false));
    let no_answer = match dial(s, addr, BOTH_DIAL_TIMEOUT, auth, hello, ts, skip_substitute, elsewhere, &answered) {
        Ok(conn) => return Attempt::Connected { conn, inbound: false },
        // Nobody there: the Mac may come to this PC.
        Err(e @ ConnectError::Io(_)) if !answered.load(Ordering::Relaxed) => e,
        Err(e @ ConnectError::Away { .. }) => e,
        Err(e) => return Attempt::DialFailed(e),
    };
    // A substitute may have proved a known key before the saved address failed to connect.
    if listener.is_some() && auth.pinned.is_none() {
        auth.pinned = s.platform.store().lock().unwrap().config.pinned_key_or(&auth.target, shared.pin_fallback.as_deref());
    }
    match listener {
        Some(l) => match accept_round(s, l, auth, hello, backoff, Some(BOTH_ACCEPT_WAIT), refused) {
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
pub(crate) fn hello_name(hello: &ClientMsg) -> String {
    match hello {
        ClientMsg::ClientHello { client_name, .. } => client_name.clone(),
        _ => "glide-viewer".into(),
    }
}

/// ClientHello with the current view size and monitor refresh (the window may have changed).
pub(crate) fn hello_for(s: &Session) -> ClientMsg {
    let shared = &s.shared;
    match &s.connector.hello {
        ClientMsg::ClientHello { version, codec_caps, client_name, .. } => {
            let (w, h, fps) = *shared.view.lock().unwrap();
            *shared.sent_view.lock().unwrap() = (w, h);
            // Clipboard sync as the user has it now (menu → Clipboard sync).
            let codec_caps = crate::clipboard::viewer_caps(*codec_caps, s.platform.clipboard_on());
            // USB redirection (bit 18) as Settings has it now, not as it was at launch. A Glide
            // Cloud session drops the bit again (`take_managed`).
            let codec_caps = crate::usb::viewer_caps(codec_caps, usb_on(s), None);
            ClientMsg::ClientHello {
                version: *version,
                codec_caps: s.platform.codec_caps(codec_caps) | s.platform.keyboard_caps(),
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

/// On in Settings, and nothing on this computer forbids it.
fn usb_on(s: &Session) -> bool {
    s.platform.store().lock().unwrap().config.usb_redirection && s.platform.usb_allowed()
}

pub(crate) fn short_error(e: &str) -> String {
    let e = e.split(" (os error").next().unwrap_or(e);
    if e.chars().count() > 80 { e.chars().take(80).collect::<String>() + "…" } else { e.to_string() }
}

/// Security-key forwarding and USB redirection for one connection (`Platform::connected`).
pub(crate) struct SkSetup {
    /// Kinds this connection may use (`sk_usable`).
    pub(crate) usable: u32,
    /// USB redirection may run (`usb_usable`).
    pub(crate) usb: bool,
    /// The host as this viewer knows it (`sk_host_label`, or Glide Cloud's name).
    pub(crate) host_label: String,
}

/// The security-key kinds a connection may use (PROTOCOL.md §7.2, §7.7): none unless its
/// ClientHello carried bit 17; then what config `security_keys` and the session's permissions
/// (`perms`, None for a LAN session) allow, of what is implemented.
pub(crate) fn sk_usable(s: &Session, hello: &ClientMsg, perms: Option<&crate::cloud::Permissions>) -> u32 {
    match hello {
        ClientMsg::ClientHello { codec_caps, .. } if codec_caps & protocol::CAP_SECURITY_KEYS != 0 => {
            crate::seckey::usable_kinds(s.platform.store().lock().unwrap().config.security_keys, perms)
        }
        _ => 0,
    }
}

/// USB redirection may run in a connection (PROTOCOL.md §8.6): its ClientHello carried bit 18
/// (config `usb_redirection` on) and it isn't a Glide Cloud session (`perms`).
pub(crate) fn usb_usable(s: &Session, hello: &ClientMsg, perms: Option<&crate::cloud::Permissions>) -> bool {
    match hello {
        ClientMsg::ClientHello { codec_caps, .. } => {
            codec_caps & protocol::CAP_USB != 0 && crate::usb::usable(usb_on(s), perms)
        }
        _ => false,
    }
}

/// The host as this viewer recorded it, for the security-key dialog's "Requested by" and the
/// menu: the saved connection's name or the address dialed, else (listen mode) the name saved at
/// pairing. Never what the host calls itself in this session.
fn sk_host_label(s: &Session) -> String {
    let shared = &s.shared;
    let label = shared.connect_label.trim();
    if !label.is_empty() && !label.starts_with("listen:") {
        return label.to_string();
    }
    let st = s.platform.store().lock().unwrap();
    st.config
        .pin_entry(&shared.pin_target, shared.pin_fallback.as_deref())
        .map(|(_, p)| p.name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "the connected computer".into())
}

/// Run one authenticated connection until it closes. Returns the close reason, or None on quit.
pub(crate) fn run_connection(s: &Session, mut conn: Connection, sk: SkSetup) -> Option<String> {
    let (shared, tx) = (&s.shared, &s.tx);
    let id = &shared.log_id;
    let _at_work = shared.at_work();
    let (sound, microphone) = (s.platform.sound(), s.platform.microphone());
    // The host can send its sound as Opus (§3.2).
    let opus = Arc::new(AtomicBool::new(false));
    shared.stats.udp_video.store(false, Ordering::Relaxed);
    let (cfg, host_key) = (conn.config, conn.host_key);
    let route = if s.platform.managed_active() {
        "managed"
    } else if let Some(carrier) = conn.away() {
        if carrier.direct().is_some() { "meeting point, direct" } else { "meeting point, relayed" }
    } else if conn.direct() {
        "direct interface"
    } else {
        "TCP"
    };
    crate::viewer_log!(
        "{id}: connected via {route} ({}x{} {} {}, scale {})",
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
    *shared.sent_screen.lock().unwrap() = ViewerScreen::default();
    shared.host_app.lock().unwrap().connected();
    shared.set_host_screen(None, tx);
    shared.power.lock().unwrap().connected();
    *shared.clock.lock().unwrap() = Some(conn.clock.clone());
    shared.cursor.lock().unwrap().reset();
    // New configuration: resets the base decoder and canvas (sharp layer follows via SharpLayerConfig).
    // Frames carry this connection's generation: a late callback from the last one is ignored.
    let generation = tx.reset_keyframe_requests();
    // Discard any late request from the previous connection before starting this decoder.
    #[cfg(any(windows, test))]
    shared.take_pending_codec();
    tx.send(RenderCmd::Config { cfg, restart: false });
    shared.latency.lock().unwrap().reset();
    *shared.local_close.lock().unwrap() = None;
    // Viewer windows can survive reconnects. Take their baselines before the first frame,
    // even with the overlay hidden. Leave the running counters alone.
    shared.hud_started_us.store(now_us(), Ordering::Relaxed);
    shared.stats.start_video_total();
    for side in shared.panes.lock().unwrap().sides() {
        side.feed.stats.start_video_total();
    }
    let mut log = SessionLog::new(&shared.stats.session, now_us(), log_counters(s));

    enum SessionEvent {
        /// Of this stream.
        RequestKeyframe(u8),
        Closed(Closed),
    }
    struct FrameParts {
        frame_id: u32,
        flags: u8,
        rects: Option<Vec<protocol::Rect>>,
        data: Vec<u8>,
    }
    let (ended_tx, ended_rx) = mpsc::channel::<SessionEvent>();
    // Security keys (§7): off until the host offers them and the user switches them on.
    // USB devices (§8): nothing attached until the user picks one.
    let extras = s.platform.connected(&conn, sk);
    if let Some(m) = &microphone {
        m.connected(conn.sender.clone());
    }
    {
        let shared = shared.clone();
        let tx = tx.clone();
        let frames_tx = ended_tx.clone();
        let sender = conn.sender.clone();
        let extras = extras.clone();
        let platform = s.platform.clone();
        let (sound, microphone, opus) = (sound.clone(), microphone.clone(), opus.clone());
        let clock = conn.clock.clone();
        // A picture of any stream, to the thread that draws it.
        let on_frame = move |stream: u8, feed: &Feed, tx: &RenderQueue<RenderCmd>, generation: u64, capture_time_us: u64, f: FrameParts| {
            let received = now_us();
            let FrameParts { frame_id, flags, rects, data } = f;
            feed.stats.session.received();
            // A refresh repeats an earlier capture: its age isn't a delay.
            let captured = if flags & FRAME_FLAG_REFRESH == 0 { clock.lock().unwrap().host_to_client_us(capture_time_us) } else { None };
            let arrival = Arrival { captured, received };
            feed.stats.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
            let bytes = data.capacity() + rects.as_ref().map_or(0, |r| r.capacity() * std::mem::size_of::<protocol::Rect>());
            let keyframe = flags & FRAME_FLAG_KEYFRAME != 0;
            let sharp = flags & FRAME_FLAG_SHARP != 0;
            let frame = RenderCmd::Frame { frame_id, arrival, data, keyframe, sharp, rects };
            let sent = tx.send_frame_at(generation, frame, bytes, keyframe && !sharp, Instant::now());
            if let Some(n) = sent.overflow {
                feed.stats.session.overflows.fetch_add(1, Ordering::Relaxed);
                // Once per episode: later deltas are dropped quietly until a keyframe.
                let next = if sent.request_keyframe {
                    "requesting a keyframe"
                } else if keyframe && !sharp {
                    "resuming at this keyframe"
                } else {
                    "keyframe request deferred (cooldown)"
                };
                let which = if stream == 0 { String::new() } else { format!(" (stream {stream})") };
                crate::viewer_log!("video queue overflow #{n}{which}: dropped the decode backlog; {next}");
            }
            if sent.request_keyframe {
                // Keep TCP writes off the UDP receive thread.
                let _ = frames_tx.send(SessionEvent::RequestKeyframe(stream));
            }
        };
        // Each AudioConfig can start a device.
        let (mut sounds, mut too_many) = (Allowance::default(), false);
        conn.spawn_receiver(move |ev| match ev {
            NetEvent::VideoPath(on) => {
                shared.stats.udp_video.store(on, Ordering::Relaxed);
                shared.stats.session.video_path(on, now_us());
            }
            NetEvent::UdpLoss { abandoned, resyncs } => shared.stats.session.udp_lost(abandoned, resyncs),
            NetEvent::Msg(HostMsg::VideoFrame { frame_id, capture_time_us, flags, rects, data }) => {
                if shared.latency_active() {
                    shared.latency.lock().unwrap().on_recv(frame_id, flags, now_us());
                }
                on_frame(0, &shared.main, &tx, generation, capture_time_us, FrameParts { frame_id, flags, rects, data });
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
                let image = CursorImage { w: w.into(), h: h.into(), hot_x: hot_x.into(), hot_y: hot_y.into(), bgra };
                if shared.cursor.lock().unwrap().define(shape_id, image) {
                    platform.post(Event::Cursor);
                }
            }
            NetEvent::Msg(HostMsg::CursorShapeRef { shape_id }) => {
                if shared.cursor.lock().unwrap().select(shape_id) {
                    platform.post(Event::Cursor);
                }
            }
            NetEvent::Msg(HostMsg::AudioConfig(mut c)) => {
                let more = sounds.take(now_us());
                if !more && std::mem::replace(&mut too_many, true) {
                    return;
                }
                if let Some(a) = &sound {
                    if more {
                        crate::viewer_log!("sound: {}", crate::audio::player::describe(&c));
                    } else {
                        crate::viewer_log!("sound: the host changes it too often; none until it stops doing that");
                        c.codec = AUDIO_CODEC_OFF;
                    }
                    too_many = !more;
                    a.on_config(&c);
                }
            }
            NetEvent::Msg(HostMsg::AudioFrame { seq, capture_time_us, data }) => {
                if let Some(a) = &sound {
                    a.on_frame(seq, capture_time_us, &data);
                }
            }
            NetEvent::Msg(HostMsg::Sound(m)) => {
                if let SoundMsg::Caps { flags } = m {
                    opus.store(flags & SOUND_CAPS_OPUS != 0, Ordering::Relaxed);
                }
                if let Some(mic) = &microphone {
                    mic.on_msg(&m);
                }
            }
            NetEvent::Msg(HostMsg::CursorPos { visible, .. }) => {
                if shared.cursor.lock().unwrap().show(visible) {
                    platform.post(Event::Cursor);
                }
            }
            NetEvent::Msg(HostMsg::HostType(t)) => {
                crate::viewer_log!("host type: {t:?}");
                *shared.host_type.lock().unwrap() = Some(t);
                platform.store().lock().unwrap().remember_host(&shared.pin_target, &host_key, None, t.id());
                shared.tell_screen(); // at once: the host waits a moment for it
                platform.post(Event::HostType);
            }
            NetEvent::Msg(HostMsg::AwayServer(m)) => {
                if !platform.elsewhere_allowed() {
                    return;
                }
                if let Some(own) = super::elsewhere::heard(platform.store(), &shared.pin_target, shared.pin_fallback.as_deref(), &m) {
                    crate::viewer_log!("offering this computer's meeting point to the host");
                    let _ = sender.send(&ClientMsg::AwayServer(own));
                }
            }
            // Not from an organization's session: nothing there can be updated through one.
            NetEvent::Msg(HostMsg::HostApp { updates, version }) if !platform.managed_active() => {
                let version = crate::seckey::confirm::display_safe(&version, 40);
                crate::viewer_log!("the host has Glide {version}, updated by {updates:?}");
                let said = shared.host_app.lock().unwrap().is(&shared.host_shown(), &version, updates, &super::host_app::newest(), Instant::now());
                if let Some(t) = said {
                    tx.send(RenderCmd::Toast(t));
                }
            }
            NetEvent::Msg(HostMsg::UpdateState { step, percent, version }) if !platform.managed_active() => {
                let version = crate::seckey::confirm::display_safe(&version, 40);
                let said = shared.host_app.lock().unwrap().state(&shared.host_shown(), step, percent, &version);
                if let Some(t) = said {
                    crate::viewer_log!("the host's update: {step:?} {percent} % {version}");
                    tx.send(RenderCmd::Toast(t));
                }
            }
            NetEvent::Msg(HostMsg::HostState { screen, access }) => {
                let now = HostScreen::from_wire(screen, access);
                let unsure = if access & protocol::HOST_ACCESS_UNSURE != 0 { ", unsure" } else { "" };
                crate::viewer_log!("the host's screen: {screen}, shown {}, input {}{unsure}", now.shown, now.input);
                shared.set_host_screen(Some(now), &tx);
                platform.post(Event::HostScreen);
            }
            NetEvent::Msg(HostMsg::InputCaps { flags }) => {
                crate::viewer_log!("host input extensions: {flags:#x}");
                shared.input_caps.store(flags, Ordering::Relaxed);
                platform.post(Event::InputCaps);
            }
            NetEvent::Msg(HostMsg::TextMissing) => {
                crate::viewer_log!("the host didn't see all of a typed text arrive");
                platform.post(Event::TextMissing);
            }
            NetEvent::Msg(HostMsg::PowerCaps(c)) => {
                crate::viewer_log!("power: actions {:#x}, privacy {:#x}, {} network card(s)", c.actions, c.privacy, c.cards.len());
                // Glide Cloud's computers aren't in this network, and nothing is kept about them.
                if !platform.managed_active() {
                    platform.store().lock().unwrap().update(|g| power::save_cards(g, &shared.pin_target, &c.cards));
                }
                let near = !crate::power::wake_plan(&crate::power::networks(), &c.cards).is_empty();
                shared.power.lock().unwrap().offered(c, near);
            }
            NetEvent::Msg(HostMsg::PowerResult { action, status }) => {
                crate::viewer_log!("power: command {action}: status {status}");
                let host = *shared.host_type.lock().unwrap();
                if let Some(t) = shared.power.lock().unwrap().answered(action, status, host, Instant::now()) {
                    tx.send(RenderCmd::Toast(t));
                }
            }
            NetEvent::Msg(HostMsg::PrivacyState { on, reason }) => {
                crate::viewer_log!("privacy screen: {} (reason {reason})", if on { "on" } else { "off" });
                let host = *shared.host_type.lock().unwrap();
                if let Some(t) = shared.power.lock().unwrap().privacy(on, reason, host) {
                    tx.send(RenderCmd::Toast(t));
                }
                if !on && reason == crate::power::PRIVACY_NOT_LOCKED {
                    platform.post(Event::NotLocked);
                }
            }
            NetEvent::Msg(HostMsg::DisplayInfo { preference, mode_w, mode_h, hidpi }) => {
                let d = menu_model::DisplayInfo { preference, mode_w, mode_h, hidpi };
                crate::viewer_log!("host display: {} ({})", d.describe(), menu_model::display_pref_name(preference));
                *shared.display_info.lock().unwrap() = Some(d);
            }
            NetEvent::Msg(HostMsg::DisplayList { streamed, selected, displays }) => {
                let (st, switched) = {
                    let mut g = shared.displays.lock().unwrap();
                    let st = g.get_or_insert_with(DisplayState::default);
                    let switched = st.apply_list(streamed, selected, displays);
                    (st.clone(), switched)
                };
                shared.panes(|p| p.on_displays(st.streamed, &st.displays));
                platform.post(Event::Panes);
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
                    let remembered = platform.store().lock().unwrap().config.last_display.get(&shared.pin_target).cloned();
                    match displays::restore_choice(remembered.as_ref(), &st) {
                        Some(id) => {
                            crate::viewer_log!("display: re-selecting remembered “{}” (now id {id})", st.name(id));
                            *shared.display_restoring.lock().unwrap() = Some(id);
                            let _ = sender.send(&ClientMsg::SelectDisplay { display_id: id });
                        }
                        None if remembered.is_some() && st.selected == 0 => {
                            crate::viewer_log!("display: remembered “{}” isn't connected there now; showing the default", displays::display_name(&remembered.unwrap().name, None))
                        }
                        None => {}
                    }
                }
                platform.post(Event::Displays);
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
                    platform.store().lock().unwrap().update(|c| match m {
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
                platform.post(Event::Displays);
            }
            // Clipboard, files, security keys and USB devices.
            // Every display at once (§13).
            NetEvent::StreamCaps(max) => {
                crate::viewer_log!("the host shows up to {} displays at once", u32::from(max) + 1);
                shared.panes(|p| p.on_caps(max));
                platform.post(Event::Panes);
            }
            NetEvent::StreamState { stream, open, display, reason } => {
                if let Some(line) = shared.panes(|p| p.on_state(stream, open, display, reason, Instant::now())) {
                    crate::viewer_log!("{line}");
                }
                platform.post(Event::Panes);
            }
            NetEvent::Stream(stream, ev) => {
                // One that was closed here may still send for a moment.
                let Some(side) = shared.panes.lock().unwrap().by_stream(stream) else { return };
                match *ev {
                    NetEvent::VideoPath(on) => {
                        side.feed.stats.udp_video.store(on, Ordering::Relaxed);
                        crate::viewer_log!("stream {stream}: video over {}", if on { "UDP" } else { "TCP" });
                    }
                    NetEvent::UdpLoss { abandoned, resyncs } => side.feed.stats.session.udp_lost(abandoned, resyncs),
                    NetEvent::Msg(HostMsg::VideoFrame { frame_id, capture_time_us, flags, rects, data }) => {
                        on_frame(stream, &side.feed, &side.tx, side.generation(), capture_time_us, FrameParts { frame_id, flags, rects, data });
                    }
                    NetEvent::Msg(HostMsg::VideoConfig(c)) => {
                        *side.feed.config.lock().unwrap() = c;
                        // The picture before a reconnect isn't this one's.
                        let restart = side.started();
                        side.tx.send(RenderCmd::Config { cfg: c, restart });
                        shared.panes(|p| p.on_picture(stream));
                    }
                    NetEvent::Msg(HostMsg::SharpLayerConfig(c)) => side.tx.send(RenderCmd::SharpConfig(c)),
                    NetEvent::Msg(HostMsg::CursorPos { visible, .. }) if shared.cursor.lock().unwrap().show(visible) => platform.post(Event::Cursor),
                    _ => {}
                }
            }
            NetEvent::Msg(m) => extras.incoming(m),
            NetEvent::Closed(reason) => {
                let _ = ended_tx.send(SessionEvent::Closed(reason));
            }
        });
    }
    let mut watch = PongWatch::start(now_us());
    let _pinger = conn.spawn_pinger(crate::net::PING_INTERVAL);
    if let Some(a) = &sound {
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
        if let Some(q) = shared.input_tx.get() {
            let _ = q.send(InputCmd::Connected(conn.sender.clone()));
        }
        *shared.sender.lock().unwrap() = Some(conn.sender.clone());
        *enabled = false;
    }
    // ClientHello has no bitrate. Apply a saved target on every connection. With Automatic
    // leave the host's startup settings alone, including an explicit command-line bitrate.
    {
        // Queue it before a concurrent Settings change can replace it.
        let store = s.platform.store().lock().unwrap();
        let preset = store.config.bitrate_preset;
        if !preset.is_automatic() {
            shared.send(preset.set_mode(Mode::from_u8(shared.mode.load(Ordering::Relaxed)), 0));
        }
    }
    // Per-frame host timestamps for the latency breakdown (§3.4), only while the HUD or the
    // latency test shows them; older hosts ignore this.
    shared.sync_latency_enable();
    // LAN mode may have been turned off, or Disconnect used, while this connection was dialing or
    // authenticating; neither found a sender to close then. Checked after publishing the sender, so
    // a change from now on finds it instead (managed sessions are exempt: `active` is set first).
    if !s.platform.managed_active() {
        if !s.platform.lan_allowed() {
            crate::viewer_log!("LAN mode was turned off by your organization while connecting; closing");
            shared.close_connection(conn.sender.clone(), LocalClose::Policy, None);
        } else if shared.paused.load(Ordering::Relaxed) {
            shared.close_connection(conn.sender.clone(), LocalClose::Disconnect, None);
        }
    }
    extras.ready();
    set_status(s, None);
    shared.show_host_screen(tx);
    // What came before anything could be sent.
    shared.panes(|_| ());
    shared.tell_screen();
    s.platform.post(Event::Connected);
    if *shared.host_screen.lock().unwrap() != HostScreen::DESKTOP {
        s.platform.post(Event::HostScreen); // its words come after "Connected"
    }

    let request_keyframe = |stream: u8| {
        shared.stats.session.keyframe_requests.fetch_add(1, Ordering::Relaxed);
        let _ = conn.sender.send(&ClientMsg::RequestKeyframe.on(stream));
    };
    // The longest silence so far, while there is one.
    let mut silent = None;
    // The Pong after which the sound's codec was last thought about.
    let mut judged = 0;
    // Some(how the connection ended), or None on quit.
    let end = loop {
        let pong = conn.clock.lock().unwrap().last_pong_us;
        match (shared.check_pongs(&mut watch, now_us(), pong), silent) {
            (Some(d), _) if d > UNANSWERED && !conn.sender.is_closed() => {
                conn.stop();
                break Some(Closed::Lost(format!("no answer from the host for {} s", UNANSWERED.as_secs())));
            }
            (now @ Some(_), before) => {
                if before.is_none() {
                    crate::viewer_log!("{id}: connection unsteady: no answer for {} s", crate::net::UNSTEADY_AFTER.as_secs());
                }
                silent = now;
            }
            (None, Some(d)) => {
                crate::viewer_log!("{id}: the host answers again, after {:.1} s", d.as_secs_f32());
                silent = None;
            }
            (None, None) => {}
        }
        if let Some(a) = sound.as_ref().filter(|_| opus.load(Ordering::Relaxed)) {
            let (pong, rtt_ms) = {
                let c = conn.clock.lock().unwrap();
                (c.last_pong_us.unwrap_or(0), c.last_rtt_ms)
            };
            // A meeting point is never near: its server carries the sound for others, too (§3.2).
            let rtt_ms = if conn.away().is_some() { rtt_ms.map(|_| f64::INFINITY) } else { rtt_ms };
            if let Some(rtt_ms) = rtt_ms.filter(|_| pong >= judged + CODEC_EVERY_US) {
                judged = pong;
                if let Some(codec) = a.codec(rtt_ms) {
                    crate::viewer_log!("sound: asking for {}", if codec == protocol::AUDIO_CODEC_OPUS { "Opus" } else { "PCM" });
                    let _ = conn.sender.send(&ClientMsg::Sound(SoundMsg::Codec { codec }));
                }
            }
        }
        if log.due(now_us()) {
            let state = log_now(s, &conn);
            crate::viewer_log!("{id}: {}", log.period(&shared.stats.session, now_us(), log_counters(s), &state));
        }
        match ended_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(SessionEvent::Closed(r)) => break Some(r),
            Ok(SessionEvent::RequestKeyframe(stream)) => request_keyframe(stream),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Some(Closed::Error("the receive thread ended".into())),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if shared.quit.load(Ordering::Relaxed) {
                    break None;
                }
                // A held keyframe request: the renderer's after a decoder rebuild, or an overflow
                // request held back by the cooldown on a stream that went static.
                if let Some(t) = shared.host_app.lock().unwrap().due(&shared.host_shown(), Instant::now()) {
                    tx.send(RenderCmd::Toast(t));
                }
                if tx.poll_keyframe_request_at(Instant::now()) {
                    crate::viewer_log!("video queue: sending the held keyframe request");
                    request_keyframe(0);
                }
                // The other displays' windows: the same for them, and trying again what didn't work.
                for side in shared.panes(|p| p.sides()) {
                    if let Some(stream) = side.stream().filter(|_| side.tx.poll_keyframe_request_at(Instant::now())) {
                        request_keyframe(stream);
                    }
                }
                // Closed on this side (Reconnect, Disconnect, Forget host) or a write timed out:
                // don't wait for the receive thread, which on Windows can stay blocked in recv()
                // on a dead link until TCP gives up. It stays silent once `conn.stop()` ran.
                if conn.sender.is_closed() {
                    // A queued keyframe request may come first: wait for the reason itself.
                    let r = crate::util::recv_within(&ended_rx, Duration::from_millis(200), |ev| match ev {
                        SessionEvent::Closed(r) => Some(r),
                        SessionEvent::RequestKeyframe(_) => None,
                    });
                    break Some(r.unwrap_or_else(|| conn.sender.closed()));
                }
            }
        }
    };
    *shared.sender.lock().unwrap() = None;
    *shared.clock.lock().unwrap() = None;
    shared.unanswered_us.store(0, Ordering::Relaxed);
    shared.panes(|p| p.lost());
    let quit = end.is_none();
    let local = shared.local_close.lock().unwrap().take().or(quit.then_some(LocalClose::Window));
    let end = session_log::End::new(end.unwrap_or(Closed::Local), local);
    let state = log_now(s, &conn);
    let now = now_us();
    let pong = conn.clock.lock().unwrap().last_pong_us.map_or_else(|| "no pong".into(), |t| format!("last pong {} ms ago", now.saturating_sub(t) / 1000));
    crate::viewer_log!("{id}: session ended after {}: {end} ({pong})", log.lasted(now));
    crate::viewer_log!("{id}: {}", log.total(&shared.stats.session, now, log_counters(s), &state));
    if shared.quit.load(Ordering::Relaxed) || shared.paused.load(Ordering::Relaxed) {
        s.platform.left();
    }
    // Disconnect, Reconnect, Forget and quit are the user's: the USB devices don't come back.
    extras.ended(shared.quit.load(Ordering::Relaxed) || shared.paused.load(Ordering::Relaxed) || shared.reconnect.load(Ordering::Relaxed));
    if let Some(a) = &sound {
        a.on_disconnected();
    }
    if let Some(m) = &microphone {
        m.disconnected();
    }
    conn.stop();
    shared.set_host_screen(None, tx);
    s.platform.post(Event::Disconnected);
    (!quit).then(|| end.to_string())
}

/// The running totals behind the session log's summary lines.
fn log_counters(s: &Session) -> session_log::Counters {
    let st = &s.shared.stats;
    session_log::Counters {
        presented: st.presented.load(Ordering::Relaxed),
        bytes: st.bytes.load(Ordering::Relaxed),
        decode_errors: st.decode_errors.load(Ordering::Relaxed),
        audio: s.platform.sound().map(|a| a.log_state().0).unwrap_or_default(),
    }
}

/// The states in a summary line.
fn log_now(s: &Session, conn: &Connection) -> session_log::Now {
    let c = *s.shared.config.lock().unwrap();
    session_log::Now {
        video: format!("{}x{} {} {}", c.width, c.height, c.codec.name(), c.chroma_name()),
        rtt_ms: conn.clock.lock().unwrap().last_rtt_ms,
        audio: s.platform.sound().map(|a| a.log_state().1).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Opener, Sealer};
    use crate::net::tests::TestUi;
    use crate::testhost::{serve, serve_with, HostCfg, Outcome};
    use std::io::Write;
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::thread::{self, JoinHandle};

    #[test]
    fn hud_counts_this_connections_video_even_when_sampling_stops() {
        let stats = Stats::default();
        stats.bytes.store(5_000_000_000, Ordering::Relaxed);
        stats.start_video_total();
        assert_eq!(stats.video_received(), 0);
        stats.bytes.fetch_add(123, Ordering::Relaxed);
        assert_eq!(stats.video_received(), 123);
        stats.start_video_total();
        assert_eq!(stats.video_received(), 0);
        assert_eq!(stats.bytes.load(Ordering::Relaxed), 5_000_000_123);
    }

    /// A window that writes down what it is told.
    struct Desk {
        seen: Arc<Mutex<Vec<String>>>,
        store: Mutex<Store>,
        ui: Arc<TestUi>,
        clipboard: AtomicBool,
        usb: AtomicBool,
        lan: AtomicBool,
        managed: Mutex<Option<ManagedRun>>,
        networks: Mutex<Vec<crate::power::Network>>,
    }

    struct Beside(Arc<Mutex<Vec<String>>>);

    impl Extras for Beside {
        fn incoming(&self, m: HostMsg) {
            let what = match m {
                HostMsg::ClipboardCaps { .. } => "clipboard caps",
                HostMsg::Clipboard(_) => "clipboard",
                _ => "other",
            };
            self.0.lock().unwrap().push(format!("beside: {what}"));
        }
        fn ready(&self) {
            self.0.lock().unwrap().push("beside: ready".into());
        }
        fn ended(&self, deliberate: bool) {
            self.0.lock().unwrap().push(format!("beside: ended, deliberate {deliberate}"));
        }
    }

    impl Platform for Desk {
        fn post(&self, e: Event) {
            let name = match e {
                Event::Title => return, // the statuses are read from the queue
                Event::Connected => "connected",
                Event::Disconnected => "disconnected",
                Event::Cursor => "cursor",
                Event::InputCaps => "input caps",
                Event::TextMissing => "text missing",
                Event::HostType => "host type",
                Event::HostScreen => "host screen",
                Event::Displays => "displays",
                Event::Panes => return,
                Event::NotLocked => "not locked",
                Event::PairingNotSaved(_) => "pairing not saved",
            };
            self.seen.lock().unwrap().push(name.into());
        }
        fn store(&self) -> &Mutex<Store> {
            &self.store
        }
        fn pairing(&self) -> Arc<dyn PairingUi> {
            self.ui.clone()
        }
        fn keyboard_caps(&self) -> u32 {
            protocol::CAP_KEYBOARD_ISO
        }
        fn clipboard_on(&self) -> bool {
            self.clipboard.load(Ordering::SeqCst)
        }
        fn sound(&self) -> Option<Arc<dyn Sound>> {
            None
        }
        fn connected(&self, _: &Connection, _: SkSetup) -> Arc<dyn Extras> {
            Arc::new(Beside(self.seen.clone()))
        }
        fn usb_allowed(&self) -> bool {
            self.usb.load(Ordering::SeqCst)
        }
        fn lan_allowed(&self) -> bool {
            self.lan.load(Ordering::SeqCst)
        }
        fn networks(&self) -> Vec<crate::power::Network> {
            self.networks.lock().unwrap().clone()
        }
        fn idle_line(&self) -> String {
            "LAN is off".into()
        }
        fn take_managed(&self) -> Option<ManagedRun> {
            self.managed.lock().unwrap().take()
        }
    }

    struct Rig {
        desk: Arc<Desk>,
        shared: Arc<Shared>,
        host: TcpListener,
        host_id: Identity,
        viewer_id: Identity,
        session: Option<Session>,
        thread: Option<JoinHandle<()>>,
        /// What the window is told to draw.
        drawn: crate::render_queue::RenderReceiver<RenderCmd>,
        dir: std::path::PathBuf,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Rig {
        fn new(paired: bool, paused: bool) -> Rig {
            let host = TcpListener::bind("127.0.0.1:0").unwrap();
            let host_id = Identity::generate();
            let dir = crate::cloud::store::temp_dir("viewer-session");
            if paired {
                Store::open(Some(dir.clone())).0.pin_host("mac", &host_id.public(), "fake").unwrap();
            }
            Rig::on(host, "mac", host_id, Identity::generate(), dir, paused)
        }

        /// A session with what listens on `host`, and what is saved in `dir`.
        fn on(host: TcpListener, pin_target: &str, host_id: Identity, viewer_id: Identity, dir: std::path::PathBuf, paused: bool) -> Rig {
            let addr = host.local_addr().unwrap().to_string();
            let store = Store::open(Some(dir.clone())).0;
            let desk = Arc::new(Desk {
                seen: Arc::default(),
                store: Mutex::new(store),
                ui: TestUi::new(true),
                clipboard: AtomicBool::new(true),
                usb: AtomicBool::new(false),
                lan: AtomicBool::new(true),
                managed: Mutex::new(None),
                networks: Mutex::default(),
            });
            let hello = ClientMsg::ClientHello {
                version: 2,
                codec_caps: protocol::CAP_CLIPBOARD | protocol::CAP_USB,
                view_w: 640,
                view_h: 480,
                mode: 0,
                max_fps: 60,
                client_name: "pc".into(),
            };
            let connector = Connector {
                target: Target::Connect(addr),
                identity: viewer_id.clone(),
                pin_target: pin_target.into(),
                pin_fallback: None,
                hello,
                prefer_tailscale: false,
                incoming: None,
            };
            let start = Start { host_label: "Studio".into(), connect_label: "Studio".into(), mode: Mode::from_u8(0), paused, view_override: None };
            let shared = Arc::new(Shared::new(&connector, start));
            start_input_thread(shared.clone(), || {});
            let (tx, drawn) = RenderQueue::channel();
            let session = Session { connector, shared: shared.clone(), tx, platform: desk.clone() };
            Rig { desk, shared, host, host_id, viewer_id, session: Some(session), thread: None, drawn, dir }
        }

        fn start(&mut self) {
            let s = self.session.take().unwrap();
            self.thread = Some(thread::spawn(move || session_thread(s)));
        }

        fn cfg(&self, paired: bool) -> HostCfg {
            let mut cfg = HostCfg::new(self.host_id.clone());
            cfg.pairing_open = true;
            if paired {
                cfg.paired = vec![self.viewer_id.public()];
            }
            cfg
        }

        fn status(&self) -> Option<String> {
            self.shared.status.lock().unwrap().clone()
        }

        /// The card the window ends up with, of all it was told until now.
        fn card(&self) -> Option<String> {
            let mut all = Vec::new();
            self.drawn.recv_batch(&mut all, Some(Duration::from_millis(50)));
            all.into_iter().filter_map(|c| if let RenderCmd::Status(t) = c { Some(t) } else { None }).next_back().expect("a status")
        }

        fn seen(&self) -> Vec<String> {
            self.desk.seen.lock().unwrap().clone()
        }

        fn until(&self, what: &str, mut f: impl FnMut(&Rig) -> bool) {
            // Long: a busy computer stands still for seconds now and then.
            let end = Instant::now() + Duration::from_secs(60);
            while !f(self) {
                assert!(Instant::now() < end, "{what}: status {:?}, seen {:?}", self.status(), self.seen());
                thread::sleep(Duration::from_millis(5));
            }
        }

        /// As closing the window does.
        fn quit(&mut self) {
            self.shared.quit();
            self.thread.take().unwrap().join().unwrap();
        }
    }

    fn send(s: &mut TcpStream, seal: &mut Sealer, msgs: &[HostMsg]) {
        for m in msgs {
            s.write_all(&seal.seal(&m.encode())).unwrap();
        }
    }

    /// Everything the viewer sends until it closes.
    fn rest(s: &mut TcpStream, open: &mut Opener) -> Vec<ClientMsg> {
        let (mut buf, mut got) = (Vec::new(), Vec::new());
        while let Ok(r) = open.read_record(s, &mut buf) {
            got.push(ClientMsg::decode(&r).unwrap());
        }
        got
    }

    /// Said after three seconds without a Pong, and gone with the next one or with the connection.
    #[test]
    fn an_unanswered_connection_is_unsteady() {
        let r = Rig::new(true, false);
        assert_eq!(r.shared.unsteady(), None, "no connection");
        let mut watch = PongWatch::start(1_020_000);
        for i in 1..=3 {
            r.shared.check_pongs(&mut watch, 1_020_000 + i * 1_000_000, None);
            assert_eq!(r.shared.unsteady().is_some(), i == 3);
        }
        assert_eq!(r.shared.unsteady().unwrap(), "Connection unsteady: no answer from the Mac for 3 s");
        *r.shared.host_type.lock().unwrap() = Some(protocol::HostType::Windows);
        for i in 5..=9 {
            r.shared.check_pongs(&mut watch, i * 1_000_000, Some(1_020_000));
        }
        assert_eq!(r.shared.unsteady().unwrap(), "Connection unsteady: no answer from the other PC for 7 s");
        r.shared.check_pongs(&mut watch, 9_000_000, Some(9_000_000));
        assert_eq!(r.shared.unsteady(), None);
    }

    #[test]
    fn a_wake_during_a_failed_dial_also_skips_the_retry_delay() {
        let r = Rig::new(true, false);
        let wake = *r.shared.session_wake.0.lock().unwrap();
        r.shared.paused.store(true, Ordering::Relaxed);
        r.shared.wake_session();
        let at = Instant::now();
        assert!(!wait_since(&r.shared, Duration::from_secs(2), wake));
        assert!(at.elapsed() < Duration::from_secs(1));
    }

    /// The router gave the saved address to another computer: the names lead to the right one, and the
    /// next start goes straight there.
    #[test]
    fn a_computer_that_moved_is_found_by_its_name() {
        let other = TcpListener::bind("127.77.0.1:0").unwrap();
        let saved = other.local_addr().unwrap().to_string();
        let now = TcpListener::bind(("127.77.0.2", other.local_addr().unwrap().port())).unwrap();
        let (host_id, viewer_id) = (Identity::generate(), Identity::generate());
        let dir = crate::cloud::store::temp_dir("viewer-moved");
        {
            let mut store = Store::open(Some(dir.clone())).0;
            store.pin_host(&saved, &host_id.public(), "fake").unwrap();
            // An address in place of a name, so that the test needs no name server.
            store.remember_place(&saved, &host_id.public(), vec!["127.77.0.2".into()], None);
        }
        let mut right = HostCfg::new(host_id.clone());
        right.paired = vec![viewer_id.public()];
        // Would pair with anybody, and must not get the chance.
        let mut wrong = HostCfg::new(Identity::generate());
        wrong.pairing_open = true;

        let mut r = Rig::on(other, &saved, host_id.clone(), viewer_id.clone(), dir.clone(), false);
        r.start();
        let out = serve(r.host.accept().unwrap().0, &wrong);
        assert!(!matches!(out, Outcome::Streaming { .. }), "{out:?}");
        let out = serve_with(now.accept().unwrap().0, &right, |s, _, _| {
            r.until("connected", |r| r.seen().iter().any(|e| e == "connected"));
            let store = r.desk.store.lock().unwrap();
            let pin = &store.config.pinned_hosts[&saved];
            assert_eq!(pin.key_bytes(), Some(host_id.public()));
            assert_eq!(pin.found_at.as_deref(), Some(now.local_addr().unwrap().to_string().as_str()));
            assert_eq!(pin.network_names, ["127.77.0.2", "fake.local"]);
            drop(store);
            r.shared.quit();
            drop(s);
        });
        assert!(matches!(out, Outcome::Streaming { paired_now: false, .. }), "{out:?}");
        r.quit();

        // The next start. The other computer still has the saved address and isn't asked.
        let other = r.host.try_clone().unwrap();
        other.set_nonblocking(true).unwrap();
        let mut r = Rig::on(other, &saved, host_id, viewer_id, dir, false);
        r.start();
        let out = serve_with(now.accept().unwrap().0, &right, |s, _, _| {
            r.until("connected", |r| r.seen().iter().any(|e| e == "connected"));
            assert_eq!(r.host.accept().map(|_| ()).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
            r.shared.quit();
            drop(s);
        });
        assert!(matches!(out, Outcome::Streaming { paired_now: false, .. }), "{out:?}");
        r.quit();
    }

    /// The saved address is the one in the VPN. In the computer's own network, the session goes there directly, and
    /// nothing is asked at that address from anywhere else.
    #[test]
    fn the_direct_way_comes_first() {
        let vpn = TcpListener::bind("127.77.8.1:0").unwrap();
        let saved = vpn.local_addr().unwrap().to_string();
        let lan = TcpListener::bind(("127.77.1.20", vpn.local_addr().unwrap().port())).unwrap();
        lan.set_nonblocking(true).unwrap();
        let (host_id, viewer_id) = (Identity::generate(), Identity::generate());
        let saved_in = |dir: &std::path::Path| {
            let mut store = Store::open(Some(dir.into())).0;
            store.pin_host(&saved, &host_id.public(), "fake").unwrap();
            let card = crate::power::Card { mac: [2, 0, 0, 0, 0, 1], kind: crate::power::CARD_WIRED, wake: crate::power::WAKE_ON, ip: [127, 77, 1, 20].into() };
            store.update(|c| power::save_cards(c, &saved, &[card]));
        };
        let mut cfg = HostCfg::new(host_id.clone());
        cfg.paired = vec![viewer_id.public()];
        let net = |ip: [u8; 4], tunnel| crate::power::Network { ip: ip.into(), prefix: 24, tunnel };
        let tunnel = net([127, 77, 8, 2], true);

        for (networks, direct) in [([tunnel, net([127, 77, 1, 9], false)], true), ([tunnel, net([127, 77, 2, 9], false)], false)] {
            let dir = crate::cloud::store::temp_dir("viewer-direct");
            saved_in(&dir);
            let mut r = Rig::on(vpn.try_clone().unwrap(), &saved, host_id.clone(), viewer_id.clone(), dir, false);
            *r.desk.networks.lock().unwrap() = networks.to_vec();
            r.start();
            let (s, peer) = if direct {
                let mut got = None;
                r.until("the direct way", |_| {
                    got = lan.accept().ok();
                    got.is_some()
                });
                got.unwrap()
            } else {
                r.host.accept().unwrap()
            };
            s.set_nonblocking(false).unwrap();
            assert_eq!(peer.ip().to_string() == "127.77.1.9", direct, "from its own address there: {peer}");
            let out = serve_with(s, &cfg, |s, _, _| {
                r.until("connected", |r| r.seen().iter().any(|e| e == "connected"));
                thread::sleep(Duration::from_millis(400));
                // The other way round, a busy machine may need the usual way's try as well.
                assert!(direct || lan.accept().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock));
                assert_eq!(r.desk.store.lock().unwrap().config.pinned_hosts[&saved].found_at, None, "it would be tried first everywhere");
                r.shared.quit();
                drop(s);
            });
            assert!(matches!(out, Outcome::Streaming { paired_now: false, .. }), "{out:?}");
            r.quit();
        }
    }

    mod known_host;

    fn known_computer(proofs: bool) -> Rig {
        let host = TcpListener::bind("127.77.4.1:0").unwrap();
        let new = host.local_addr().unwrap().to_string();
        let (mut host_id, mut viewer_id) = (Identity::generate(), Identity::generate());
        let dir = crate::cloud::store::temp_dir("viewer-known");
        let mut store = Store::open(Some(dir.clone())).0;
        store.pin_host("10.0.0.5:7420", &host_id.public(), "studio.local").unwrap();
        store.update(|c| c.connections.push(crate::connections::SavedConnection { id: "c1".into(), name: "Studio".into(), address: "10.0.0.5".into(), ..Default::default() }));
        if proofs {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            host_id.load_proofs(&dir, crate::own_key::Role::Host, true);
            viewer_id.load_proofs(&dir, crate::own_key::Role::Viewer, true);
        }
        Rig::on(host, &new, host_id, viewer_id, dir, false)
    }

    /// One pairing per computer: at another address its key is known, and it says so.
    #[test]
    fn a_known_computer_at_a_new_address_needs_no_pairing() {
        let mut r = known_computer(false);
        r.start();
        let out = serve_with(r.host.accept().unwrap().0, &r.cfg(true), |s, _, _| {
            r.until("connected", |r| r.seen().iter().any(|e| e == "connected"));
            assert_eq!(r.desk.store.lock().unwrap().config.pinned_key(&r.shared.pin_target), Some(r.host_id.public()));
            assert_eq!(r.shared.just_known.lock().unwrap().as_deref(), Some("This is Studio, already paired."));
            assert!(r.shared.just_paired.lock().unwrap().is_none());
            r.shared.quit();
            drop(s);
        });
        assert!(matches!(out, Outcome::Streaming { paired_now: false, .. }), "{out:?}");
        r.quit();
    }

    #[test]
    fn a_session_runs_ends_and_comes_back() {
        let mut r = Rig::new(true, false);
        assert!(r.status().unwrap().starts_with("Connecting to 127.0.0.1:"));
        r.start();
        let (s, _) = r.host.accept().unwrap();
        let out = serve_with(s, &r.cfg(true), |mut s, mut seal, _| {
            send(
                &mut s,
                &mut seal,
                &[
                    HostMsg::HostType(protocol::HostType::Linux),
                    HostMsg::InputCaps { flags: 5 },
                    HostMsg::CursorShape { shape_id: 7, w: 1, h: 1, hot_x: 0, hot_y: 0, bgra: vec![1, 2, 3, 4] },
                    HostMsg::CursorShapeRef { shape_id: 7 },
                    HostMsg::CursorShapeRef { shape_id: 99 },
                    // Larger than a host may send: ignored.
                    HostMsg::CursorShape { shape_id: 8, w: 257, h: 1, hot_x: 0, hot_y: 0, bgra: vec![0; 257 * 4] },
                    HostMsg::ClipboardCaps { formats: 1, max_bytes: 1000 },
                ],
            );
            r.until("the messages arrive", |r| r.seen().len() == 6);
            assert_eq!(*r.shared.host_type.lock().unwrap(), Some(protocol::HostType::Linux));
            assert_eq!(r.shared.input_caps.load(Ordering::Relaxed), 5);
            assert_eq!(r.shared.cursor.lock().unwrap().image().unwrap().1.bgra, [1, 2, 3, 4]);
            assert_eq!(r.shared.config.lock().unwrap().width, 64);
            assert_eq!(*r.shared.host_name.lock().unwrap(), "fake");
            assert_eq!(r.status(), None);
            s.shutdown(Shutdown::Write).unwrap();
            drop(std::io::copy(&mut s, &mut std::io::sink()));
        });
        assert!(matches!(out, Outcome::Streaming { paired_now: false, .. }), "{out:?}");
        r.until("it notices", |r| r.status().is_some());
        assert_eq!(r.status().unwrap(), "Connection lost — Reconnecting to fake…");
        assert!(r.shared.sender.lock().unwrap().is_none());
        // The messages and "ready"/"connected" come from two threads, so only their parts have an order.
        let seen = r.seen();
        let of = |names: &[&str]| seen.iter().filter(|s| names.contains(&s.as_str())).cloned().collect::<Vec<_>>();
        assert_eq!(of(&["host type", "input caps", "cursor", "beside: clipboard caps"]), ["host type", "input caps", "cursor", "beside: clipboard caps"]);
        assert_eq!(of(&["beside: ready", "connected"]), ["beside: ready", "connected"]);
        assert_eq!(seen[6..], ["beside: ended, deliberate false", "disconnected"]);
        // It dials again by itself, and what the last host said is forgotten.
        let (s, _) = r.host.accept().unwrap();
        serve_with(s, &r.cfg(true), |mut s, _, _| {
            r.until("it is back", |r| r.seen().last().is_some_and(|s| s == "connected"));
            assert_eq!(*r.shared.host_type.lock().unwrap(), None);
            assert_eq!(r.shared.input_caps.load(Ordering::Relaxed), 0);
            assert!(r.shared.cursor.lock().unwrap().image().is_none());
            s.shutdown(Shutdown::Write).unwrap();
            drop(std::io::copy(&mut s, &mut std::io::sink()));
        });
        r.quit();
    }

    /// One connection that ends after these messages.
    fn cut_after(r: &Rig, msgs: &[HostMsg], arrived: impl Fn(&Rig) -> bool) {
        let (s, _) = r.host.accept().unwrap();
        serve_with(s, &r.cfg(true), |mut s, mut seal, _| {
            send(&mut s, &mut seal, msgs);
            r.until("the messages arrive", arrived);
            s.shutdown(Shutdown::Write).unwrap();
            drop(std::io::copy(&mut s, &mut std::io::sink()));
        });
    }

    #[test]
    fn after_a_power_command_it_waits_or_stays_away() {
        use crate::power::*;
        let card = Card { mac: [2, 0, 0, 0, 0, 1], kind: CARD_WIRED, wake: WAKE_ON, ip: [192, 0, 2, 50].into() };
        let caps = |cards| HostMsg::PowerCaps(PowerCaps { actions: 0b11111, flags: UNLOCKS, privacy: PRIVACY_AVAILABLE, cards });
        let ok = |a: Action| HostMsg::PowerResult { action: a.wire(), status: STATUS_OK };
        let done = |r: &Rig, e| r.shared.power.lock().unwrap().ended(Instant::now()) == Some(e);
        let mut r = Rig::new(true, false);
        r.start();
        cut_after(&r, &[caps(vec![card]), ok(Action::Restart)], |r| done(r, Ended::Restarting));
        r.until("it waits", |r| r.status().is_some());
        assert_eq!(r.status().unwrap(), "fake is restarting. Waiting for it to come back…");
        assert_eq!(power::saved_cards(&r.desk.store.lock().unwrap().config, "mac"), [card]);
        cut_after(&r, &[caps(vec![card]), ok(Action::Sleep)], |r| done(r, Ended::Asleep));
        r.until("it stays away", |r| r.shared.paused.load(Ordering::Relaxed) && r.status().is_some());
        r.until("it says why", |r| r.status().unwrap().starts_with("fake is asleep.\n")); // no network here has that card
        // Connect.
        r.shared.paused.store(false, Ordering::Relaxed);
        r.shared.wake_session();
        cut_after(&r, &[caps(Vec::new()), ok(Action::ShutDown)], |r| done(r, Ended::Off));
        r.until("it is off", |r| r.status().is_some_and(|s| s.starts_with("fake is shut down.\n")));
        assert!(r.desk.store.lock().unwrap().config.wake.is_empty(), "it can't be woken any more");
        r.quit();
    }

    #[test]
    fn an_answer_means_awake() {
        let io = |k: std::io::ErrorKind| Attempt::DialFailed(ConnectError::Io(k.into()));
        assert!(io(std::io::ErrorKind::ConnectionRefused).shows_it_is_awake());
        assert!(!io(std::io::ErrorKind::TimedOut).shows_it_is_awake());
        let timeout = ConnectError::Io(std::io::ErrorKind::TimedOut.into());
        assert!(Attempt::DialFailed(home_failure(timeout, true)).shows_it_is_awake());
        assert!(home_failure(ConnectError::Rejected(protocol::AUTH_UNKNOWN_VIEWER), true).is_unknown_viewer());
        assert!(!io(std::io::ErrorKind::HostUnreachable).shows_it_is_awake());
        assert!(!Attempt::Again.shows_it_is_awake());
    }

    #[test]
    fn an_older_host_is_updated_and_comes_back() {
        let mut r = Rig::new(true, false);
        r.start();
        let toasts = |r: &Rig| {
            let mut all = Vec::new();
            r.drawn.recv_batch(&mut all, Some(Duration::from_millis(50)));
            all.into_iter().filter_map(|c| if let RenderCmd::Toast(t) = c { Some(t) } else { None }).collect::<Vec<_>>()
        };
        let app = |version: &str| HostMsg::HostApp { updates: protocol::Updates::Itself, version: version.into() };
        let (s, _) = r.host.accept().unwrap();
        serve_with(s, &r.cfg(true), |mut s, mut seal, mut open| {
            r.until("connected", |r| r.seen().last().is_some_and(|s| s == "connected"));
            r.shared.update_host();
            send(&mut s, &mut seal, &[app("0.0.1")]);
            r.until("the version arrives", |r| r.shared.host_app.lock().unwrap().menu().is_some());
            r.shared.update_host();
            let state = |step, percent| HostMsg::UpdateState { step, percent, version: "0.9.9".into() };
            send(&mut s, &mut seal, &[state(protocol::UpdateStep::Downloading, 40), state(protocol::UpdateStep::Restarting, 100)]);
            r.until("it restarts", |r| r.shared.host_app.lock().unwrap().restarting());
            let mut said = Vec::new();
            r.until("it says both", |r| {
                said.extend(toasts(r));
                said.len() >= 2
            });
            assert_eq!(said, ["Updating Glide on fake: 40 %", "Glide restarts on fake. You’ll be connected again in a moment."]);
            s.shutdown(Shutdown::Write).unwrap();
            let asked = rest(&mut s, &mut open).into_iter().filter(|m| matches!(m, ClientMsg::UpdateHost)).count();
            assert_eq!(asked, 1, "only after the host said what it has");
        });
        r.until("it notices", |r| r.status().is_some());
        assert_eq!(r.status().unwrap(), "Glide is being updated there — Reconnecting to fake…");
        let (s, _) = r.host.accept().unwrap();
        serve_with(s, &r.cfg(true), |mut s, mut seal, _| {
            send(&mut s, &mut seal, &[app(crate::update::running())]);
            let mut said = Vec::new();
            r.until("it is newer", |r| {
                said.extend(toasts(r));
                !said.is_empty()
            });
            assert_eq!(said, [format!("Glide on fake is now {}", crate::update::running())]);
            s.shutdown(Shutdown::Write).unwrap();
            drop(std::io::copy(&mut s, &mut std::io::sink()));
        });
        r.quit();
    }

    #[test]
    fn closing_the_window_lets_go_of_everything_first() {
        let mut r = Rig::new(true, false);
        r.start();
        let (s, _) = r.host.accept().unwrap();
        let cfg = r.cfg(true);
        let got = Arc::new(Mutex::new(Vec::new()));
        let heard = got.clone();
        let host = thread::spawn(move || {
            serve_with(s, &cfg, move |mut s, _, mut open| {
                let mut buf = Vec::new();
                while let Ok(r) = open.read_record(&mut s, &mut buf) {
                    let m = ClientMsg::decode(&r).unwrap();
                    if matches!(m, ClientMsg::Key { .. } | ClientMsg::ReleaseAll) {
                        heard.lock().unwrap().push(m);
                    }
                }
            })
        });
        r.until("connected", |r| r.seen().iter().any(|s| s == "connected"));
        r.shared.send(ClientMsg::Key { hid_usage: 4, down: true });
        // At once, with the key perhaps still in the queue. The program waits until the session's end
        // is told and logged, and no longer.
        r.shared.quit();
        let start = Instant::now();
        r.shared.finish_work(Duration::from_secs(10));
        assert!(start.elapsed() < Duration::from_secs(5), "it was done long before");
        assert_eq!(r.seen().last().unwrap(), "disconnected");
        r.quit();
        host.join().unwrap();
        let got = got.lock().unwrap();
        assert!(matches!(got[..], [ClientMsg::Key { .. }, ClientMsg::ReleaseAll]), "{got:?}");
        assert_eq!(r.seen()[2..], ["beside: ended, deliberate true", "disconnected"]);
    }

    #[test]
    fn a_saved_bitrate_is_requested_again_on_reconnect() {
        use crate::bitrate::BitratePreset;
        let mut r = Rig::new(true, false);
        r.desk.store.lock().unwrap().update(|c| c.bitrate_preset = BitratePreset::Balanced);
        r.start();
        for round in 1..=2 {
            let (s, _) = r.host.accept().unwrap();
            serve_with(s, &r.cfg(true), |mut s, _, mut open| {
                r.until("connected", |r| r.seen().iter().filter(|s| *s == "connected").count() == round);
                let mut buf = Vec::new();
                loop {
                    let m = ClientMsg::decode(&open.read_record(&mut s, &mut buf).unwrap()).unwrap();
                    if !matches!(m, ClientMsg::Ping { .. } | ClientMsg::RequestKeyframe) {
                        assert_eq!(m, BitratePreset::Balanced.set_mode(Mode::Fast, 0));
                        break;
                    }
                }
            });
        }
        r.quit();
    }

    /// §3.3: a PC or Linux computer hears of the screen at once and when it's another one, a Mac never.
    #[test]
    fn hosts_that_can_fit_their_display_learn_of_this_screen() {
        for (host, told) in [(HostType::Windows, true), (HostType::Mac, false)] {
            let mut r = Rig::new(true, false);
            *r.shared.view.lock().unwrap() = (800, 600, 60);
            let screen = ViewerScreen { w: 1920, h: 1080, scale: 125 };
            *r.shared.screen.lock().unwrap() = screen;
            r.start();
            let (s, _) = r.host.accept().unwrap();
            serve_with(s, &r.cfg(true), |mut s, mut seal, mut open| {
                send(&mut s, &mut seal, &[HostMsg::HostType(host)]);
                r.until("the host type", |r| ["host type", "connected"].iter().all(|x| r.seen().iter().any(|s| s == x)));
                r.shared.tell_screen(); // nothing new
                let other = ViewerScreen { w: 2560, ..screen };
                *r.shared.screen.lock().unwrap() = other;
                r.shared.tell_screen();
                r.shared.send_view((1000, 700));
                r.quit();
                let got: Vec<_> = rest(&mut s, &mut open).into_iter().filter(|m| matches!(m, ClientMsg::ViewSize { .. } | ClientMsg::ViewSizeOnScreen { .. })).collect();
                let on = |view_w, view_h, screen| ClientMsg::ViewSizeOnScreen { view_w, view_h, screen };
                let want = if told { vec![on(800, 600, screen), on(800, 600, other), on(1000, 700, other)] } else { vec![ClientMsg::ViewSize { view_w: 1000, view_h: 700 }] };
                assert_eq!(got, want);
            });
        }
    }

    /// What the host is may arrive before this side can send.
    #[test]
    fn a_host_that_says_early_what_it_is_learns_of_this_screen() {
        let mut r = Rig::new(true, false);
        *r.shared.view.lock().unwrap() = (800, 600, 60);
        let screen = ViewerScreen { w: 1920, h: 1080, scale: 125 };
        *r.shared.screen.lock().unwrap() = screen;
        let shared = r.shared.clone();
        let not_yet = shared.latency_enabled.lock().unwrap(); // the sender is published under this lock
        r.start();
        let (s, _) = r.host.accept().unwrap();
        serve_with(s, &r.cfg(true), |mut s, mut seal, mut open| {
            send(&mut s, &mut seal, &[HostMsg::HostType(HostType::Windows)]);
            r.until("the host type", |r| r.seen().iter().any(|s| s == "host type"));
            assert!(shared.sender.lock().unwrap().is_none());
            drop(not_yet);
            r.until("connected", |r| r.seen().iter().any(|s| s == "connected"));
            r.quit();
            let got: Vec<_> = rest(&mut s, &mut open).into_iter().filter(|m| matches!(m, ClientMsg::ViewSize { .. } | ClientMsg::ViewSizeOnScreen { .. })).collect();
            assert_eq!(got, [ClientMsg::ViewSizeOnScreen { view_w: 800, view_h: 600, screen }]);
        });
    }

    /// §13: with every display shown none of them is fitted, not even for a moment.
    #[test]
    fn a_host_hears_of_this_screen_once_one_display_is_shown() {
        let mut r = Rig::new(true, false);
        r.shared.show_all_displays(true, &r.desk.store);
        *r.shared.view.lock().unwrap() = (800, 600, 60);
        let screen = ViewerScreen { w: 1920, h: 1080, scale: 125 };
        *r.shared.screen.lock().unwrap() = screen;
        r.start();
        let (s, _) = r.host.accept().unwrap();
        serve_with(s, &r.cfg(true), |mut s, mut seal, mut open| {
            let list = |ids: &[u32]| HostMsg::DisplayList {
                streamed: 1,
                selected: 0,
                displays: ids.iter().map(|&id| protocol::MacDisplay { id, name: format!("Display {id}"), ..Default::default() }).collect(),
            };
            send(&mut s, &mut seal, &[HostMsg::HostType(HostType::Windows)]);
            s.write_all(&seal.seal(&crate::streams::Msg::Caps { max: 3 }.encode())).unwrap();
            send(&mut s, &mut seal, &[list(&[1, 2])]);
            r.until("the other display", |r| !r.shared.panes.lock().unwrap().single());
            r.shared.send_view((1000, 700));
            send(&mut s, &mut seal, &[list(&[1])]);
            r.until("one display", |r| r.shared.panes.lock().unwrap().single() && *r.shared.sent_screen.lock().unwrap() == screen);
            r.quit();
            let got: Vec<_> = rest(&mut s, &mut open).into_iter().filter(|m| matches!(m, ClientMsg::ViewSize { .. } | ClientMsg::ViewSizeOnScreen { .. })).collect();
            assert_eq!(got, [ClientMsg::ViewSize { view_w: 1000, view_h: 700 }, ClientMsg::ViewSizeOnScreen { view_w: 1000, view_h: 700, screen }]);
        });
    }

    #[test]
    fn decoder_fallback_survives_the_gap_before_sender_publication() {
        use crate::decoding::Next;
        let r = Rig::new(true, false);
        let shared = &r.shared;
        // Decoder creation can fail while the session is still setting up.
        assert!(shared.codec_sender(Next::Fast).is_none());
        assert_eq!(shared.take_pending_codec(), Some(Next::Fast));
        assert!(shared.codec_sender(Next::H264).is_none());
        assert!(shared.codec_sender(Next::Fast).is_none());
        let sender = Sender::with_writer(Box::new(std::io::sink()), None, Sealer::new(&crate::handshake::random32()));
        *shared.sender.lock().unwrap() = Some(sender);
        // Ready takes the stronger request once. Later failures act immediately.
        assert_eq!(shared.take_pending_codec(), Some(Next::H264));
        assert_eq!(shared.take_pending_codec(), None);
        assert!(shared.codec_sender(Next::H264).is_some());
        assert_eq!(shared.take_pending_codec(), None);
    }

    #[test]
    fn input_batch_preserves_clicks_releases_and_connection_boundaries() {
        use InputCmd::{Close, Connected, Gate, Msg, NewHost};
        let r = Rig::new(true, false);
        let socket = TcpStream::connect(r.host.local_addr().unwrap()).unwrap();
        let (mut host, _) = r.host.accept().unwrap();
        host.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let key = crate::handshake::random32();
        let sender = Sender::with_writer(Box::new(socket.try_clone().unwrap()), Some(socket), Sealer::new(&key));

        let press = |down| ClientMsg::Key { hid_usage: 4, down };
        let click = |down| ClientMsg::MouseButton { button: 0, down };
        let at = |x| ClientMsg::MouseMove { x, y: 0.5 };
        let cmds = [
            Connected(sender.clone()), Msg(press(true)), Msg(at(0.1)), NewHost, Connected(sender.clone()),
            Msg(at(0.2)), Msg(at(0.3)), Msg(click(true)), Msg(at(0.4)), Msg(click(false)),
            Msg(press(true)), Gate { open: false }, Msg(at(0.5)), Gate { open: true },
            Msg(press(false)), Msg(press(true)), Msg(press(false)), Close { sender, ack: None },
        ];
        InputQueue::default().run(&r.shared.input_closed, cmds);
        assert_eq!(rest(&mut host, &mut Opener::new(&key)), [
            at(0.3), click(true), at(0.4), click(false), press(true), ClientMsg::ReleaseAll,
            press(true), press(false), ClientMsg::ReleaseAll,
        ]);
    }

    #[test]
    fn idle_input_thread_does_not_keep_the_viewer_alive() {
        let r = Rig::new(false, true);
        let weak = Arc::downgrade(&r.shared);
        drop(r);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn closing_an_old_sender_keeps_the_new_one_until_its_own_close() {
        use InputCmd::{Close, Connected, NewHost};
        let sender = || Sender::with_writer(Box::new(std::io::sink()), None, Sealer::new(&crate::handshake::random32()));
        let (old, new) = (sender(), sender());
        let closed = AtomicBool::new(false);
        let mut queue = InputQueue::default();
        queue.run(&closed, [Connected(old.clone()), NewHost, Connected(new.clone()), Close { sender: old, ack: None }]);
        assert!(!queue.sender.as_ref().unwrap().is_closed());
        queue.run(&closed, [Close { sender: new, ack: None }]);
        assert!(queue.sender.is_none());
    }

    #[test]
    fn failed_write_keeps_the_first_click_and_controls_after_reconnect() {
        use InputCmd::{Close, Connected, Msg, NewHost};
        let r = Rig::new(true, false);
        let socket = TcpStream::connect(r.host.local_addr().unwrap()).unwrap();
        let (mut host, _) = r.host.accept().unwrap();
        host.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let key = crate::handshake::random32();
        let next = Sender::with_writer(Box::new(socket.try_clone().unwrap()), Some(socket), Sealer::new(&key));
        let old = Sender::with_writer(Box::new(std::io::sink()), None, Sealer::new(&crate::handshake::random32()));
        old.shutdown();
        let mut queue = InputQueue::default();
        let closed = &r.shared.input_closed;
        let click = |down| ClientMsg::MouseButton { button: 0, down };
        let (ack, got) = mpsc::channel();
        queue.run(closed, [Connected(old.clone()), Msg(click(true))]);
        queue.run(closed, [
            Msg(ClientMsg::Key { hid_usage: 4, down: true }), Close { sender: old, ack: Some(ack) },
            NewHost, Connected(next.clone()), Msg(click(true)), Msg(click(false)), Msg(ClientMsg::RequestKeyframe),
            Close { sender: next, ack: None },
        ]);
        got.try_recv().unwrap();
        assert_eq!(rest(&mut host, &mut Opener::new(&key)), [
            click(true), click(false), ClientMsg::RequestKeyframe, ClientMsg::ReleaseAll,
        ]);
    }

    /// §3.7: a message instead of a stopped picture, and nothing typed at it arrives, then or later.
    #[test]
    fn a_screen_that_takes_no_input_gets_none() {
        fn next(s: &mut TcpStream, open: &mut Opener, buf: &mut Vec<u8>) -> ClientMsg {
            loop {
                let m = ClientMsg::decode(&open.read_record(s, buf).unwrap()).unwrap();
                if !matches!(m, ClientMsg::Ping { .. } | ClientMsg::RequestKeyframe) {
                    return m;
                }
            }
        }
        let key = |hid_usage, down| ClientMsg::Key { hid_usage, down };
        let size = |n| ClientMsg::ViewSize { view_w: n, view_h: n };
        let mut r = Rig::new(true, false);
        r.start();
        for round in 1..=2 {
            let (s, _) = r.host.accept().unwrap();
            serve_with(s, &r.cfg(true), |mut s, mut seal, mut open| {
                let mut buf = Vec::new();
                let screens = |r: &Rig| r.seen().iter().filter(|s| *s == "host screen").count();
                r.until("connected", |r| r.seen().iter().filter(|s| *s == "connected").count() == round);
                assert_eq!(r.card(), None);
                // Also the second time: the first connection ended with the prompt still up.
                r.shared.send(key(4, true));
                assert_eq!(next(&mut s, &mut open, &mut buf), key(4, true));

                let before = screens(&r);
                send(&mut s, &mut seal, &[HostMsg::HostType(protocol::HostType::Windows), HostMsg::HostState { screen: protocol::HOST_SCREEN_ADMIN_PROMPT, access: 0 }]);
                r.until("it hears of the prompt", |r| screens(r) > before);
                assert!(r.card().unwrap().starts_with("The other PC is asking for an administrator's approval\n"));
                assert_eq!(r.status(), None, "it is still connected");
                for m in [key(4, true), key(5, true), key(5, false), ClientMsg::ReleaseAll, key(6, true), size(100)] {
                    r.shared.send(m);
                }
                assert_eq!(next(&mut s, &mut open, &mut buf), ClientMsg::ReleaseAll);
                assert_eq!(next(&mut s, &mut open, &mut buf), size(100), "all else goes on");
                if round == 2 {
                    let before = screens(&r);
                    send(&mut s, &mut seal, &[HostMsg::HostState { screen: protocol::HOST_SCREEN_DESKTOP, access: 3 }]);
                    r.until("the desktop is back", |r| screens(r) > before);
                    assert_eq!(r.card(), None);
                    // 6 was pressed at the stopped picture.
                    for m in [key(6, true), key(6, false), key(6, true)] {
                        r.shared.send(m);
                    }
                    r.shared.send(size(200));
                    assert_eq!(next(&mut s, &mut open, &mut buf), key(6, true));
                    assert_eq!(next(&mut s, &mut open, &mut buf), size(200));
                }
            });
        }
        r.quit();
    }

    /// §3.7 (v1.29): a host says it also when it shows its desktop, and when it can't tell any more. A Mac's lock
    /// screen can be seen and used.
    #[test]
    fn a_screen_that_takes_input_changes_nothing() {
        let mut r = Rig::new(true, false);
        r.start();
        let (s, _) = r.host.accept().unwrap();
        serve_with(s, &r.cfg(true), |mut s, mut seal, mut open| {
            let mut buf = Vec::new();
            send(&mut s, &mut seal, &[HostMsg::HostType(protocol::HostType::Mac)]);
            for (n, (screen, access, says)) in [(0, 3, None), (2, 3, Some("The Mac is showing its lock or sign-in screen. Unlock it here as you would there.")), (0, 7, None), (0, 3, None)].into_iter().enumerate() {
                send(&mut s, &mut seal, &[HostMsg::HostState { screen, access }]);
                r.until("it hears of the screen", |r| r.seen().iter().any(|s| s == "connected") && r.seen().iter().filter(|s| *s == "host screen").count() > n);
                assert_eq!((r.card(), r.status()), (None, None));
                let note = r.shared.host_screen.lock().unwrap().note(Some(protocol::HostType::Mac), true);
                assert_eq!(note.as_deref(), says);
                let key = ClientMsg::Key { hid_usage: 4 + n as u16, down: true };
                r.shared.send(key.clone());
                // Nothing else is sent because of it.
                loop {
                    match ClientMsg::decode(&open.read_record(&mut s, &mut buf).unwrap()).unwrap() {
                        // Pictures don't come here, so the viewer asks for one.
                        ClientMsg::Ping { .. } | ClientMsg::RequestKeyframe => {}
                        m => break assert_eq!(m, key),
                    }
                }
            }
        });
        r.quit();
    }

    /// It says so right after ServerHello, before the window knows that it is connected.
    #[test]
    fn a_session_that_starts_at_the_lock_screen_says_so() {
        let mut r = Rig::new(true, false);
        r.start();
        let (s, _) = r.host.accept().unwrap();
        serve_with(s, &r.cfg(true), |mut s, mut seal, _| {
            send(&mut s, &mut seal, &[HostMsg::HostType(protocol::HostType::Linux), HostMsg::HostState { screen: protocol::HOST_SCREEN_LOCK, access: 0 }]);
            r.until("connected, and then its screen", |r| r.seen().ends_with(&["connected".into(), "host screen".into()]) || r.seen().iter().rev().take_while(|s| *s != "connected").any(|s| s == "host screen"));
            assert!(r.card().unwrap().starts_with("The other computer is showing its lock"));
        });
        r.quit();
    }

    #[test]
    fn a_reconnect_on_purpose_is_no_lost_connection() {
        let mut r = Rig::new(true, false);
        r.start();
        for round in 0..2 {
            let (s, _) = r.host.accept().unwrap();
            serve_with(s, &r.cfg(true), |mut s, _, mut open| {
                r.until("connected", |r| r.seen().iter().filter(|s| *s == "connected").count() == round + 1);
                if round == 0 {
                    r.shared.reconnect.store(true, Ordering::Relaxed);
                    let sender = r.shared.sender.lock().unwrap().clone().unwrap();
                    r.shared.close_connection(sender, LocalClose::Reconnect, None);
                    assert!(matches!(rest(&mut s, &mut open).last(), Some(ClientMsg::ReleaseAll)));
                    // At once, and without "Connection lost".
                    r.until("it dials again", |r| r.status().is_some());
                    assert_eq!(r.status().unwrap(), "Reconnecting to fake…");
                }
            });
        }
        r.quit();
    }

    #[test]
    fn pairing_is_kept_and_asked_for_once() {
        let mut r = Rig::new(false, false);
        r.start();
        let (s, _) = r.host.accept().unwrap();
        let out = serve(s, &r.cfg(false));
        assert!(matches!(out, Outcome::Streaming { paired_now: true, .. }), "{out:?}");
        r.until("pinned", |r| r.shared.just_paired.lock().unwrap().is_some());
        assert_eq!(r.desk.store.lock().unwrap().config.pinned_key_or("mac", None), Some(r.host_id.public()));
        // The next connection doesn't ask.
        let (s, _) = r.host.accept().unwrap();
        let out = serve(s, &r.cfg(true));
        assert!(matches!(out, Outcome::Streaming { paired_now: false, .. }), "{out:?}");
        assert_eq!(r.desk.ui.shown.lock().unwrap().len(), 1);
        // The host forgot this viewer: it says so, and the attempt after that asks again.
        let (s, _) = r.host.accept().unwrap();
        let out = serve(s, &r.cfg(false));
        assert!(matches!(out, Outcome::Rejected(protocol::AUTH_UNKNOWN_VIEWER)), "{out:?}");
        r.desk.ui.dismissed.store(false, Ordering::SeqCst); // the test's window stays closed otherwise
        let (s, _) = r.host.accept().unwrap();
        let out = serve(s, &r.cfg(false));
        assert!(matches!(out, Outcome::Streaming { paired_now: true, .. }), "{out:?}");
        assert_eq!(r.desk.ui.shown.lock().unwrap().len(), 2);
        r.quit();
    }

    #[test]
    fn a_pairing_that_cant_be_saved_is_said() {
        let mut r = Rig::new(false, false);
        *r.desk.store.lock().unwrap() = Store::default(); // no folder: nothing can be saved
        r.start();
        let (s, _) = r.host.accept().unwrap();
        let out = serve(s, &r.cfg(false));
        assert!(matches!(out, Outcome::Streaming { paired_now: true, .. }), "{out:?}");
        r.until("told", |r| r.seen().first().is_some_and(|s| s == "pairing not saved"));
        assert!(r.shared.just_paired.lock().unwrap().is_none());
        r.quit();
    }

    #[test]
    fn paused_and_forbidden_viewers_dont_dial() {
        let mut r = Rig::new(true, true);
        r.host.set_nonblocking(true).unwrap();
        r.start();
        thread::sleep(Duration::from_millis(300));
        assert!(r.host.accept().is_err(), "a paused viewer dialed");
        assert_eq!(r.status().unwrap(), crate::signin::paused_status(crate::signin::PausedTarget::Mac("Studio")));
        // Connect, while the organization has LAN connections turned off.
        r.desk.lan.store(false, Ordering::SeqCst);
        r.shared.paused.store(false, Ordering::Relaxed);
        r.shared.wake_session();
        r.until("it says why", |r| r.status().as_deref() == Some("LAN is off"));
        assert!(r.host.accept().is_err(), "dialed with LAN off");
        // A managed session still runs, once.
        *r.desk.managed.lock().unwrap() = Some(Box::new(|s| {
            set_status(s, Some("managed".into()));
            s.shared.quit.load(Ordering::Relaxed)
        }));
        r.shared.wake_session();
        r.until("the managed session ran", |r| r.desk.managed.lock().unwrap().is_none());
        r.until("and LAN stays off", |r| r.status().as_deref() == Some("LAN is off"));
        r.desk.lan.store(true, Ordering::SeqCst);
        r.shared.wake_session();
        r.until("it dials", |r| r.host.accept().is_ok());
        r.quit();
    }

    #[test]
    fn disconnect_counts_while_connecting() {
        let mut r = Rig::new(true, false);
        r.start();
        // It has dialed and waits for the host.
        let (s, _) = r.host.accept().unwrap();
        let start = Instant::now();
        r.shared.finish_work(Duration::from_secs(10));
        assert!(start.elapsed() < Duration::from_secs(5), "no connection yet: nothing to wait for");
        r.shared.paused.store(true, Ordering::Relaxed);
        r.shared.wake_session();
        serve_with(s, &r.cfg(true), |mut s, _, mut open| {
            let sent = rest(&mut s, &mut open);
            assert!(!sent.iter().any(|m| matches!(m, ClientMsg::Key { .. } | ClientMsg::MouseMove { .. })), "{sent:?}");
        });
        r.until("it stays disconnected", |r| r.status() == Some(crate::signin::paused_status(crate::signin::PausedTarget::Mac("Studio"))));
        assert!(r.shared.sender.lock().unwrap().is_none());
        assert!(r.seen().is_empty(), "{:?}", r.seen());
        r.quit();
    }

    #[test]
    fn the_hello_says_what_is_on_now() {
        let r = Rig::new(true, false);
        let s = r.session.as_ref().unwrap();
        let caps = || match hello_for(s) {
            ClientMsg::ClientHello { codec_caps, view_w, view_h, .. } => (codec_caps, view_w, view_h),
            _ => unreachable!(),
        };
        let keyboard = protocol::CAP_KEYBOARD_ISO;
        assert_eq!(caps(), (protocol::CAP_CLIPBOARD | protocol::CAP_CLIPBOARD_PRIVACY | keyboard, 640, 480));
        r.desk.clipboard.store(false, Ordering::SeqCst);
        *r.shared.view.lock().unwrap() = (800, 600, 120);
        assert_eq!(caps(), (keyboard, 800, 600));
        assert_eq!(*r.shared.sent_view.lock().unwrap(), (800, 600));
        // USB redirection: on in Settings and not forbidden here.
        r.desk.store.lock().unwrap().config.usb_redirection = true;
        assert_eq!(caps().0, keyboard);
        r.desk.usb.store(true, Ordering::SeqCst);
        assert_eq!(caps().0, keyboard | protocol::CAP_USB);
        r.desk.store.lock().unwrap().config.usb_redirection = false;
        assert_eq!(caps().0, keyboard);
    }

    /// The first session is at home, and the host gets the viewer's meeting point there. Then the viewer
    /// is somewhere else: the real host session, tunnel and server on this computer.
    #[cfg(unix)]
    #[test]
    fn paired_at_home_and_then_reached_from_away() {
        use crate::away::end_to_end::{has_a_network, Server};
        use crate::away::host::{Agent, Hooks, Reach};
        use crate::away::settings;
        use crate::host::auth::{accept, accept_away, HostCtx, LocalConfirm, PairRequest};
        use crate::host::session::tests::run_busy;
        use crate::host::trust::{HostConfig, TrustStore};
        struct Nobody;
        impl LocalConfirm for Nobody {
            fn confirm(&self, _: &PairRequest, _: Arc<AtomicBool>) -> bool {
                false
            }
        }

        let server = Server::start(|t| t);
        let mut r = Rig::new(true, false);
        if let ClientMsg::ClientHello { codec_caps, .. } = &mut r.session.as_mut().unwrap().connector.hello {
            *codec_caps = protocol::CAP_H264_420 | protocol::CAP_UDP_VIDEO | protocol::CAP_DISPLAYS | crate::streams::CAP_STREAMS;
        }
        settings::set(&r.dir.join(settings::FILE), &server.link).unwrap();
        let theirs = r.dir.join("host").join(settings::FILE);
        let ctx = Arc::new(HostCtx::new(r.host_id.clone(), TrustStore::new(None, HostConfig::default()), Arc::new(Nobody)));
        let trust = ctx.clone();
        let handover = settings::Handover { path: theirs.clone(), closed: false, paired: Arc::new(move |k| trust.trust.is_paired(k)), tell: |_| {} };
        ctx.trust.add("pc", &r.viewer_id.public()).unwrap();
        r.start();

        let (s, peer) = r.host.accept().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let session = {
            let (a, h, stop) = (accept(s, peer.ip(), &ctx).unwrap(), handover.clone(), stop.clone());
            assert_eq!((a.handshake_version, a.hello.version), (crate::handshake::HFS_VERSION, 2));
            thread::spawn(move || run_busy(a, Some(h), stop))
        };
        r.until("the host has it", |_| settings::current(&theirs).link().as_ref() == Some(&server.link));
        let learned = |r: &Rig| r.desk.store.lock().unwrap().config.pinned_hosts["mac"].away.clone();
        assert_eq!(learned(&r), Some(server.link.to_string()));
        assert!(settings::current(&theirs).unseen);

        // Nothing answers at the address any more.
        r.host = TcpListener::bind("127.0.0.1:0").unwrap();
        stop.store(true, Ordering::SeqCst);
        session.join().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let over = Arc::new(AtomicBool::new(false));
        let hooks = Hooks {
            link: Box::new({
                let h = handover.clone();
                move || h.link()
            }),
            viewers: Box::new({
                let ctx = ctx.clone();
                move || ctx.trust.list().iter().filter_map(|v| v.key_bytes()).collect()
            }),
            session: Box::new({
                let (ctx, stop, over) = (ctx.clone(), stop.clone(), over.clone());
                move |s, tunnel, viewer| {
                    let mut a = accept_away(s, &viewer, &ctx).unwrap();
                    assert_eq!((a.handshake_version, a.hello.version), (crate::handshake::HFS_VERSION, 2));
                    a.away = Some(tunnel);
                    run_busy(a, Some(handover.clone()), stop.clone());
                    over.store(true, Ordering::SeqCst);
                }
            }),
            changed: Box::new(|| {}),
        };
        let agent = Agent::start(Arc::new(r.host_id.clone()), hooks).unwrap();
        r.until("the host waits", |_| agent.reach() == Reach::Ready);
        let connected = |r: &Rig| r.seen().iter().filter(|s| *s == "connected").count();
        let before = r.shared.stats.bytes.load(Ordering::Relaxed);
        r.until("a session from away", |r| connected(r) == 2 && r.shared.stats.bytes.load(Ordering::Relaxed) > before);
        if has_a_network() {
            r.until("video over UDP", |r| r.shared.stats.udp_video.load(Ordering::Relaxed));
            let before = r.shared.stats.bytes.load(Ordering::Relaxed);
            r.until("pictures", |r| r.shared.stats.bytes.load(Ordering::Relaxed) > before + 90);
        }
        // Another display comes too, and leaves the one UDP path through the tunnel to the main one.
        r.shared.panes(|p| p.turn(true));
        r.until("a window for the other display", |r| r.shared.panes(|p| p.sides().len()) == 1);
        let side = r.shared.panes(|p| p.sides()).remove(0);
        let _rx = side.receiver().unwrap();
        *side.feed.view.lock().unwrap() = (1280, 720, 60);
        r.shared.panes(|_| ());
        r.until("its picture", |_| side.feed.stats.bytes.load(Ordering::Relaxed) > 0);
        if has_a_network() {
            let before = r.shared.stats.bytes.load(Ordering::Relaxed);
            r.until("more pictures", |r| r.shared.stats.bytes.load(Ordering::Relaxed) > before + 900);
            assert!(r.shared.stats.udp_video.load(Ordering::Relaxed) && !side.feed.stats.udp_video.load(Ordering::Relaxed));
        }
        assert_eq!(learned(&r), Some(server.link.to_string()));
        // Turned off at the viewer's computer: the session ends.
        assert!(!over.load(Ordering::SeqCst));
        settings::turn_off(&r.dir.join(settings::FILE)).unwrap();
        r.until("the session is over", |_| over.load(Ordering::SeqCst));
        r.quit();
        stop.store(true, Ordering::SeqCst);
        agent.stop();
    }
}

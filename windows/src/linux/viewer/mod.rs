//! The viewer on a Wayland desktop (docs/design/LINUX_VIEWER.md): the window ([`window`]), the picture
//! ([`picture`]), the keyboard ([`keys`]), and what the session (`viewer::session`) needs of them.

mod ask;
mod bar;
mod contacts;
mod files;
mod focused_clipboard;
mod keys;
mod menu;
mod pane;
mod picture;
mod sound;
mod window;

use super::decode::{self, Choice, Kind};
use crate::config::Store;
use crate::displays::{self, DisplayState};
use crate::hotkeys::Action;
use crate::files::Notice;
use crate::hud;
use crate::host::clipboard::ClipSync;
use crate::host::linux::clipboard::{self, Board, Clipboard};
use crate::host::linux::{seat, wl::Wake};
use crate::host::session::ClipboardTask;
use crate::input::WheelState;
use crate::menu_model::{self, Cmd, MenuState};
use crate::net::{Connection, PairPrompt, PairingUi, Sender};
use crate::pointer::Phase;
use crate::protocol::{
    ClientMsg, ClipboardPrivacy, HostMsg, HostType, Mode, ViewerScreen, CAP_AUDIO_PCM, CAP_CLIPBOARD, CAP_DISPLAYS, CAP_GAMEPADS, CAP_H264_420, CAP_HEVC_420, CAP_HOST_STATE, CAP_INPUT_EXT, CAP_POINTER_INPUT, CAP_UDP_VIDEO, INPUT_CAPS_SCROLL, SCROLL_PRECISE,
};
use crate::render_queue::RenderQueue;
use crate::session_log::LocalClose;
use crate::util::now_us;
use crate::ui::menu::Choice as Chosen;
use crate::ui::session::Part;
use crate::view_size::{self, Debounce, Poll, StreamResolution};
use crate::viewer::pointer::{Do, Finger, Pointers};
use crate::viewer::{joysticks, pads};
use crate::viewer::session::{self, Extras, Platform, RenderCmd, Session, Shared, SkSetup, Start};
use ask::{Question, Request};
use bar::TopBar;
use files::Files;
use menu::OpenMenu;
use keys::{Key, Keyboard, Outcome};
use crate::pace::{self, Level, Pace, Totals};
use picture::Screen;
pub use picture::{steps, SCALE_ONE};
use sound::Sound;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use window::{Event, Pointer, Window};

pub use session::{Connector, Target};

/// How far a touchpad moves for one notch of the protocol (points on the other computer).
const SWIPE_NOTCH: f64 = 48.0;
/// The window's thread looks after requests that are due at least this often.
const TICK: Duration = Duration::from_millis(100);
/// How often a line that stays up is said again.
const NOTE_EVERY: Duration = Duration::from_millis(500);
/// How often the numbers change, and how often the other computer is told the delays.
const STATS_EVERY: Duration = Duration::from_millis(500);
const REPORT_EVERY: Duration = Duration::from_secs(2);

pub struct Options {
    /// The other computer, until it says its name.
    pub label: String,
    pub ctrl_as_cmd: bool,
    pub store: Store,
    pub udp_video: bool,
    /// Play the other computer's sound.
    pub audio: bool,
    /// Whether to share the clipboard, and what password managers marked as a secret too. Asked again
    /// while connected: turning it off takes effect at once. `true` = the user has used the switch in the
    /// menu, which is in the settings.
    pub clipboard: Box<dyn FnMut(bool) -> ClipboardSharing>,
    /// The organization's rules.
    pub lan_allowed: bool,
    pub pairing_allowed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipboardSharing {
    pub on: bool,
    pub secrets: bool,
}

/// From other threads to the window's.
enum News {
    Session(session::Event),
    Decoder(Choice),
    /// The thread that shows the picture ended.
    PictureEnded(Result<(), String>),
    /// Whether the pairing codes match.
    Pair(Request),
    File(Notice),
}

/// Sends news and wakes the window's thread for them.
#[derive(Clone)]
struct Post(mpsc::Sender<News>, Arc<Wake>);

impl Post {
    fn send(&self, n: News) {
        if self.0.send(n).is_ok() {
            self.1.wake();
        }
    }
}

/// How wide a picture to ask for: without a graphics card at most 1920, which the processor decodes
/// in time.
fn resolution(asked: StreamResolution, kind: Kind) -> StreamResolution {
    if kind.is_card() {
        asked
    } else {
        StreamResolution::Max1920
    }
}

/// The clipboard's bit stands for what Glide can do; the session drops it while sync is off.
/// `files`: `Files::caps`.
fn codec_caps(c: Choice, udp: bool, audio: bool, files: u32, pads: bool) -> u32 {
    CAP_H264_420 | CAP_INPUT_EXT | CAP_POINTER_INPUT | CAP_HOST_STATE | CAP_CLIPBOARD | CAP_DISPLAYS | if c.hevc { CAP_HEVC_420 } else { 0 } | if udp { CAP_UDP_VIDEO } else { 0 } | if audio { CAP_AUDIO_PCM } else { 0 } | files | if pads { CAP_GAMEPADS } else { 0 }
}

/// The clipboards of the sessions so far. On Wayland, content copied on the other computer is on the
/// clipboard only as long as the process that put it there runs.
#[derive(Default)]
struct Clipboards {
    sharing: ClipboardSharing,
    /// The running connection's.
    current: Option<Clipboard>,
    ended: Vec<Clipboard>,
}

impl Clipboards {
    fn end(&mut self) {
        if let Some(c) = self.current.take() {
            c.end();
            self.ended.push(c);
        }
        self.ended.retain(|c| !c.done());
    }
}

/// What the window leaves behind.
#[derive(Default)]
pub struct Held(Vec<Clipboard>);

impl Held {
    /// Waits until something else is copied. `holding` hears that there is something to wait for.
    pub fn wait(self, holding: impl FnOnce()) {
        let mut holding = Some(holding);
        for c in self.0 {
            c.finish(|| holding.take().into_iter().for_each(|h| h()));
        }
    }
}

/// What the session needs from this window and this computer.
struct Desk {
    post: Post,
    store: Mutex<Store>,
    pairing: Arc<Asking>,
    sound: Option<Arc<Sound>>,
    clipboards: Arc<Mutex<Clipboards>>,
    /// The window's connection to the desktop.
    window: wayland_client::Connection,
    files: Option<Arc<Files>>,
    pads: Option<Arc<pads::Running>>,
    /// The way to decode takes HEVC in time.
    hevc: AtomicBool,
    lan_allowed: bool,
    pairing_allowed: bool,
}

impl Platform for Desk {
    fn post(&self, e: session::Event) {
        self.post.send(News::Session(e));
    }
    fn store(&self) -> &Mutex<Store> {
        &self.store
    }
    fn pairing(&self) -> Arc<dyn PairingUi> {
        self.pairing.clone()
    }
    fn codec_caps(&self, caps: u32) -> u32 {
        if self.hevc.load(Ordering::Relaxed) { caps } else { caps & !CAP_HEVC_420 }
    }
    fn keyboard_caps(&self) -> u32 {
        0
    }
    fn clipboard_on(&self) -> bool {
        self.clipboards.lock().unwrap().sharing.on
    }
    fn left(&self) {
        if let Some(f) = &self.files {
            f.left();
        }
    }
    fn sound(&self) -> Option<Arc<dyn session::Sound>> {
        self.sound.clone().map(|s| s as _)
    }
    fn connected(&self, conn: &Connection, _: SkSetup) -> Arc<dyn Extras> {
        if let Some(f) = &self.files {
            f.connected(conn.sender.clone(), conn.host_key);
        }
        if let Some(p) = &self.pads {
            p.connected();
        }
        Arc::new(Beside { pads: self.pads.clone(), sender: conn.sender.clone(), clipboards: self.clipboards.clone(), window: self.window.clone(), files: self.files.clone() })
    }
    fn lan_allowed(&self) -> bool {
        self.lan_allowed
    }
    fn pairing_allowed(&self) -> bool {
        self.pairing_allowed
    }
    fn idle_line(&self) -> String {
        "Direct connections are turned off by your organization.".into()
    }
}

/// Has the window ask whether the pairing codes match.
struct Asking {
    post: Post,
    shared: Arc<Shared>,
    /// Of the open question: set once nobody waits for the answer.
    cancel: Mutex<Arc<AtomicBool>>,
}

impl PairingUi for Asking {
    fn confirm(&self, p: &PairPrompt) -> bool {
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.lock().unwrap() = cancel.clone();
        let (reply, answer) = mpsc::channel();
        self.post.send(News::Pair(Request { prompt: p.clone(), cancel: cancel.clone(), reply }));
        loop {
            match answer.recv_timeout(Duration::from_millis(200)) {
                Ok(yes) => return yes && !cancel.load(Ordering::SeqCst),
                // The window is closing, and nobody reads its news any more.
                Err(mpsc::RecvTimeoutError::Timeout) if !self.shared.quit.load(Ordering::Relaxed) => {}
                Err(_) => return false,
            }
        }
    }
    fn dismiss(&self) {
        self.cancel.lock().unwrap().store(true, Ordering::SeqCst);
    }
}

/// One connection's clipboard and files. Security keys and USB aren't here yet, and the host isn't told
/// otherwise.
struct Beside {
    sender: Sender,
    clipboards: Arc<Mutex<Clipboards>>,
    window: wayland_client::Connection,
    files: Option<Arc<Files>>,
    pads: Option<Arc<pads::Running>>,
}

/// This computer's clipboard. Where only the window with the keyboard may see it, through the window. Not on
/// Hyprland and KDE, which show it to every program: there the window wouldn't notice what was copied while
/// the computer was locked.
fn open_clipboard(window: &wayland_client::Connection) -> Result<Box<dyn Board>, String> {
    clipboard::open().or_else(|e| match crate::host::linux::shows_clipboard() {
        true => Err(e),
        false => Ok(Box::new(focused_clipboard::Focused::new(window)?) as _),
    })
}

impl Extras for Beside {
    fn incoming(&self, m: HostMsg) {
        let mut all = match m {
            HostMsg::File(m) => {
                if let Some(f) = &self.files {
                    f.incoming(m);
                }
                return;
            }
            HostMsg::Pad(m) => return self.pads.iter().for_each(|p| p.host(m)),
            _ => self.clipboards.lock().unwrap(),
        };
        match m {
            // Only hosts that were told that it is on send this; it may have been turned off since.
            HostMsg::ClipboardCaps { formats, max_bytes } if all.current.is_none() => {
                let mut sync = ClipSync::of_viewer(self.sender.clone(), Box::new(crate::host::linux::lock), formats, max_bytes, all.sharing.secrets);
                sync.set_sharing(all.sharing.on, all.sharing.secrets);
                if let Some(f) = &self.files {
                    sync.with_files(f.copied.clone());
                }
                let window = self.window.clone();
                all.current = Clipboard::start_on(sync, Box::new(move || open_clipboard(&window)), false).inspect_err(|e| crate::viewer_log!("no clipboard sync: {e}")).ok();
            }
            HostMsg::Clipboard(d) => all.current.iter().for_each(|c| c.apply(d.clone(), ClipboardPrivacy::Ordinary)),
            HostMsg::ClipboardWithPrivacy(d, p) => all.current.iter().for_each(|c| c.apply(d.clone(), p)),
            _ => {}
        }
    }
    fn ready(&self) {
        self.pads.iter().for_each(|p| p.ready());
    }
    fn ended(&self, _: bool) {
        self.pads.iter().for_each(|p| p.disconnected());
        // The clipboard first: a list of copied files may wait for it.
        self.clipboards.lock().unwrap().end();
        if let Some(f) = &self.files {
            f.lost();
        }
    }
}

/// Shows the other computer in a window until the user closes it. The window opens first and says how
/// connecting goes; `connector.hello` needs only a name.
pub fn run(mut connector: Connector, o: Options, held: &mut Held) -> Result<(), String> {
    decode::read_test_hook();
    let choosing = std::thread::spawn(|| decode::choose_here(&Kind::ALL));
    let mut window = Window::open(&format!("{} — Glide", o.label))?;
    let choice = choosing.join().map_err(|_| "looking for a decoder failed")?;

    let (tx, news) = mpsc::channel();
    let wake = Arc::new(Wake::new().map_err(|e| e.to_string())?);
    let post = Post(tx, wake.clone());
    let sound = o.audio.then(|| Sound::start(o.store.config.audio_muted).inspect_err(|e| crate::viewer_log!("no sound: {e}")).ok()).flatten().map(Arc::new);

    let heard = post.clone();
    let mut switch = ClipboardSwitch { setting: o.clipboard, used: false, off: false };
    let clipboards = Arc::new(Mutex::new(Clipboards { sharing: switch.now(), ..Clipboards::default() }));
    let desks = clipboards.clone();
    let settled = move || {
        let look = desks.lock().unwrap().current.as_ref().map(|c| c.look());
        look.is_some_and(|l| l.done())
    };
    let sync = clipboards.lock().unwrap().sharing.on;
    let files = Files::start(&o.store.config, sync, settled, move |n| heard.send(News::File(n)));

    if !seat::can_tell() {
        crate::viewer_log!("no game controllers: systemd-logind can’t be asked who is at the screen");
    }
    let sticks = joysticks::source(seat::is_ours).inspect_err(|e| crate::viewer_log!("no game controllers: {e}")).ok();
    let play = o.store.config.controllers;
    let top = window.refresh().unwrap_or(60).clamp(30, 240) as u8;
    let pace = pace(top, choice.kind);
    if let ClientMsg::ClientHello { codec_caps: caps, mode, max_fps, view_w, view_h, .. } = &mut connector.hello {
        (*caps, *mode, *max_fps) = (codec_caps(choice, o.udp_video, sound.is_some(), files.as_ref().map_or(0, |f| f.caps()), sticks.is_some()), Mode::Fast as u8, pace.level().fps);
        (*view_w, *view_h) = asked_size(&window, o.store.config.stream_resolution(), choice.kind, &pace).unwrap_or((1920, 1080));
    }
    let start = Start { host_label: o.label.clone(), connect_label: o.label.clone(), mode: Mode::Fast, paused: false, view_override: None };
    let shared = Arc::new(Shared::new(&connector, start));
    let measuring = std::env::var_os("GLIDE_LATENCY").is_some();
    shared.hud_on.store(measuring || o.store.config.hud, Ordering::Relaxed);
    if measuring {
        shared.latency.lock().unwrap().keep_all = true;
    }
    session::start_input_thread(shared.clone(), || {});

    let config = &o.store.config;
    let (resolution, natural_scrolling, pinned, stats) = (config.stream_resolution(), config.natural_scrolling, config.bar_pinned, config.hud);
    let (tx, rx) = RenderQueue::channel();
    let pads = sticks.map(|(wake, source)| {
        let (to, note) = (shared.clone(), tx.clone());
        Arc::new(pads::start(play, wake, source, move |m| to.send(m), move |t| note.send(RenderCmd::Toast(t.into()))))
    });
    let desk = Arc::new(Desk {
        pads: pads.clone(),
        post: post.clone(),
        store: Mutex::new(o.store),
        pairing: Arc::new(Asking { post: post.clone(), shared: shared.clone(), cancel: Mutex::default() }),
        sound: sound.clone(),
        clipboards: clipboards.clone(),
        window: window.stage().lock().unwrap().conn.clone(),
        files: files.clone(),
        hevc: AtomicBool::new(choice.hevc),
        lan_allowed: o.lan_allowed,
        pairing_allowed: o.pairing_allowed,
    });

    let busy = Arc::new(AtomicU64::new(0));
    let screen = Screen { stage: window.stage(), shm: window.shm.clone(), presentation: window.presentation.clone(), shared: shared.clone(), busy: busy.clone() };
    let posted = post.clone();
    let paint = move || {
        let changed = post.clone();
        let r = picture::run(rx, choice.kind, screen, move |c| changed.send(News::Decoder(c)));
        post.send(News::PictureEnded(r));
    };
    let painting = std::thread::Builder::new().name("glide-picture".into()).spawn(paint).map_err(|e| e.to_string())?;
    let s = Session { connector, shared: shared.clone(), tx: tx.clone(), platform: desk.clone() };
    std::thread::Builder::new().name("glide-session".into()).spawn(move || session::session_thread(s)).map_err(|e| e.to_string())?;

    let mut v = View {
        kind: choice.kind,
        shared: shared.clone(),
        tx: tx.clone(),
        desk,
        post: posted,
        kept_note: Instant::now(),
        sound,
        switch,
        asked_sharing: Instant::now(),
        busy,
        resolution,
        natural_scrolling,
        keyboard: Keyboard::new(o.ctrl_as_cmd),
        pads: pads.clone(),
        playing: None,
        touch: Pointers::default(),
        moment: Vec::new(),
        wheel: WheelState::default(),
        pointer: None,
        pointed: None,
        look: true,
        focused: false,
        question: None,
        menu: None,
        bar: TopBar::new(pinned),
        on_bar: false,
        ours: 0,
        held: 0,
        closing: false,
        stats,
        measuring,
        counted: None,
        looked: None,
        reported: None,
        size: Debounce::default(),
        top,
        asked_fps: pace.level().fps,
        pace,
    };
    let r = v.run(&mut window, &news, &wake);

    shared.quit();
    if let Some(p) = pads {
        p.stop();
    }
    tx.send(RenderCmd::Quit);
    // The user is done with it, whatever is left to do.
    window.close();
    if !crate::util::join_within(painting, session::DRAWING_LIMIT) {
        crate::viewer_log!("the graphics driver doesn't answer: closing without it");
    }
    drop(window);
    shared.finish_work(session::FINISH_LIMIT);
    if let Some(f) = files {
        f.finish();
    }
    if shared.latency_active() {
        crate::viewer_log!("latency: {}", shared.latency.lock().unwrap().report_json());
    }
    let mut all = clipboards.lock().unwrap();
    all.end();
    held.0 = std::mem::take(&mut all.ended);
    r
}

/// The picture to ask for, in the window as it is.
fn asked_size(window: &Window, asked: StreamResolution, kind: Kind, pace: &Pace) -> Option<(u16, u16)> {
    let (w, h) = window.pixels();
    view_size::request(w, h, resolution(asked, kind)).map(|s| pace::at_most(s, pace.level().width))
}

/// The screen the window is on.
fn own_screen(window: &Window, asked: StreamResolution) -> ViewerScreen {
    window.screen().map_or_else(ViewerScreen::default, |(w, h, percent)| view_size::screen(w, h, percent, asked))
}

/// Clipboard sync as the setting says, and the switch in the menu.
struct ClipboardSwitch {
    /// `true`: the switch was used, which has the last word over the command line.
    setting: Box<dyn FnMut(bool) -> ClipboardSharing>,
    used: bool,
    /// Turned off here, and the setting doesn't say so (yet).
    off: bool,
}

impl ClipboardSwitch {
    /// Off counts at once, whether it can be saved or not.
    fn turn(&mut self, on: bool) {
        (self.used, self.off) = (true, !on);
    }

    fn now(&mut self) -> ClipboardSharing {
        let s = (self.setting)(self.used);
        ClipboardSharing { on: s.on && !self.off, ..s }
    }

    /// Whether the setting says `on` now. From then on its later changes count here again.
    fn is_saved(&mut self, on: bool) -> bool {
        let saved = (self.setting)(self.used).on == on;
        self.off &= !saved;
        saved
    }
}

/// What the window's thread keeps.
struct View {
    kind: Kind,
    shared: Arc<Shared>,
    tx: Arc<RenderQueue<RenderCmd>>,
    desk: Arc<Desk>,
    post: Post,
    /// When a line was last kept up.
    kept_note: Instant,
    sound: Option<Arc<Sound>>,
    switch: ClipboardSwitch,
    asked_sharing: Instant,
    /// The picture thread's time spent so far, µs.
    busy: Arc<AtomicU64>,
    resolution: StreamResolution,
    natural_scrolling: bool,
    keyboard: Keyboard,
    pads: Option<Arc<pads::Running>>,
    /// What the controllers' thread was last told about the keyboard, and when.
    playing: Option<(bool, Instant)>,
    touch: Pointers,
    /// What the fingers did since the last whole moment.
    moment: Vec<Finger>,
    wheel: WheelState,
    /// Where the pointer is in the window, while it is over it, and the position last sent.
    pointer: Option<(f64, f64)>,
    pointed: Option<(f32, f32)>,
    /// The pointer has to be given its look.
    look: bool,
    focused: bool,
    /// Keys and clicks go to it while it is open.
    question: Option<Question>,
    /// The same for the menu.
    menu: Option<OpenMenu>,
    bar: TopBar,
    /// The pointer is on it.
    on_bar: bool,
    /// Mouse buttons that went down on something of Glide's own, and those held on the other computer
    /// (bits by the protocol's numbers).
    ours: u8,
    held: u8,
    /// The bar's button was pressed.
    closing: bool,
    /// The numbers are shown; the delays are measured for them, or for a report at the end.
    stats: bool,
    measuring: bool,
    counted: Option<hud::Counters>,
    /// When that was, and when the other computer was last told.
    looked: Option<Instant>,
    reported: Option<Instant>,
    size: Debounce,
    /// The most pictures a second this monitor shows, and what is asked for.
    top: u8,
    pace: Pace,
    asked_fps: u8,
}

impl View {
    /// There is a connection.
    fn live(&self) -> bool {
        self.shared.sender.lock().unwrap().is_some()
    }

    fn send(&self, m: impl IntoIterator<Item = ClientMsg>) {
        m.into_iter().for_each(|m| self.shared.send(m));
    }

    fn note(&self, text: &str) {
        self.tx.send(RenderCmd::Toast(text.into()));
    }

    fn run(&mut self, window: &mut Window, news: &mpsc::Receiver<News>, wake: &Wake) -> Result<(), String> {
        if !window.keep_shortcuts(true) {
            crate::viewer_log!("this desktop doesn't hand over its shortcuts; keys it uses itself stay here");
        }
        self.observe_size(window);
        let mut events = Vec::new();
        loop {
            let now = Instant::now();
            let until = [self.keyboard.repeat_in(now), self.check_size(now), self.question.as_ref().and_then(|q| q.due_in(now)), self.menu.as_ref().and_then(|m| m.due_in(now)), self.touch.due_in(now)].into_iter().flatten().min().map_or(TICK, |d| d.min(TICK));
            window.wait(until, wake, &mut events)?;
            for e in events.drain(..) {
                if e == Event::Close {
                    return Ok(());
                }
                self.on_event(window, e)?;
            }
            while let Ok(n) = news.try_recv() {
                self.on_news(window, n)?;
            }
            self.look_at_question(window)?;
            self.look_at_menu(window)?;
            if self.closing {
                return Ok(());
            }
            self.look_at_bar(window);
            self.point(window);
            self.look_at_touch(window)?;
            self.look_at_pads();
            let repeat = self.keyboard.repeat(Instant::now());
            self.key(window, repeat);
            self.look_at_stats();
            self.check_pace(window);
            self.check_sharing(false);
            self.look_at_files(window);
            self.look |= window.take_look_lost();
            if std::mem::take(&mut self.look) {
                self.show_pointer(window)?;
            }
        }
    }

    /// Something of Glide's own has the keyboard and the pointer.
    fn taken(&self) -> bool {
        self.question.is_some() || self.menu.is_some()
    }

    /// Controllers play on the other computer while the window has the keyboard. Their thread wants to hear
    /// that the window is alive, too.
    fn look_at_pads(&mut self) {
        let Some(p) = &self.pads else { return };
        let on = self.focused && self.keyboard.captured && !self.taken();
        if self.playing.is_none_or(|(was, told)| was != on || told.elapsed() >= pads::FOCUS_EVERY) {
            self.playing = Some((on, Instant::now()));
            p.focus(on);
        }
    }

    /// What is due for fingers and the pen.
    fn look_at_touch(&mut self, window: &mut Window) -> Result<(), String> {
        let mut todo = vec![];
        self.touch.tick(Instant::now(), &mut todo);
        self.act_touched(window, todo)
    }

    /// Whether something of Glide's own is there.
    fn is_ours(&mut self, window: &Window, at: (f64, f64)) -> bool {
        // As if the pointer were there: the bar comes when its place is touched.
        let pointer = self.pointer.replace(at);
        self.look_at_bar(window);
        self.pointer = pointer;
        self.on_bar || self.taken() || !self.live() || window.stage().lock().unwrap().video_size.0 == 0
    }

    fn touched(&mut self, window: &mut Window, e: Event) -> Result<(), String> {
        let at = match e {
            Event::Pen(_, at) => Some(at),
            _ => self.moment.iter().find(|f| f.phase == Phase::Down).map(|f| f.at),
        };
        let ours = at.is_some_and(|at| self.is_ours(window, at));
        let (place, video) = {
            let stage = window.stage();
            let s = stage.lock().unwrap();
            (s.place, s.video_size)
        };
        let on_video = |(x, y)| place.position(video, x, y);
        let (now, mut todo) = (Instant::now(), vec![]);
        match e {
            Event::Pen(p, at) => self.touch.pen(p, at, ours, on_video, now, &mut todo),
            _ => self.touch.touch(&std::mem::take(&mut self.moment), ours, on_video, now, &mut todo),
        }
        self.act_touched(window, todo)
    }

    fn act_touched(&mut self, window: &mut Window, todo: Vec<Do>) -> Result<(), String> {
        for d in todo {
            match d {
                Do::Send(m) => self.send([m]),
                Do::Point(at) => self.on_event(window, Event::Pointer(at))?,
                Do::Button(b, down) => self.on_event(window, Event::Button(b, down))?,
                // The page goes with the fingers, whatever the setting for wheels says.
                Do::Drag(x, y) => self.scroll(-x, y),
            }
        }
        Ok(())
    }

    /// Smooth scrolling, in logical units; right and up are positive.
    fn scroll(&self, x: f64, y: f64) {
        let (dx, dy) = ((x / SWIPE_NOTCH) as f32, (y / SWIPE_NOTCH) as f32);
        let precise = self.keyboard.host_caps & INPUT_CAPS_SCROLL != 0;
        self.send([if precise { ClientMsg::Scroll { flags: SCROLL_PRECISE, dx, dy } } else { ClientMsg::MouseWheel { dx, dy } }]);
    }

    /// Where the pointer is matters to the bar, and it goes by itself.
    fn look_at_bar(&mut self, window: &Window) {
        let now = Instant::now();
        let (width, tab) = {
            let stage = window.stage();
            let s = stage.lock().unwrap();
            (s.size.0, s.tab())
        };
        // Not in the middle of dragging something there.
        let on = self.held == 0 && self.bar.point(self.pointer.filter(|_| !self.taken()), width, tab, now);
        self.look |= std::mem::replace(&mut self.on_bar, on) != on;
        self.bar.look.fullscreen = window.full_screen();
        self.bar.look.frameless = !window.minimizes();
        if let Some(b) = self.bar.change(now) {
            self.tx.send(RenderCmd::Bar(b));
        }
    }

    fn open_menu(&mut self, keyboard: bool) {
        if self.taken() {
            return;
        }
        let release = self.keyboard.on_focus(false);
        self.send(release);
        let items = menu::items(&self.menu_state(), self.kind.is_card());
        self.menu = Some(OpenMenu::new(items, keyboard, Instant::now()));
        self.bar.hold(true, Instant::now());
        self.look = true;
    }

    fn close_menu(&mut self, window: &mut Window) -> Result<(), String> {
        if self.menu.take().is_none() {
            return Ok(());
        }
        self.bar.hold(false, Instant::now());
        self.look = true;
        if self.question.is_none() {
            let locks = self.keyboard.on_focus(self.focused);
            self.send(locks);
        }
        window.show_menu(None)
    }

    fn look_at_menu(&mut self, window: &mut Window) -> Result<(), String> {
        if self.menu.is_none() {
            return Ok(());
        }
        let items = menu::items(&self.menu_state(), self.kind.is_card());
        let Some(m) = &mut self.menu else { return Ok(()) };
        m.renew(items, Instant::now());
        let (size, scale) = {
            let stage = window.stage();
            let s = stage.lock().unwrap();
            (s.size, s.scale)
        };
        let (p, choice) = m.look((size.0, size.1 - picture::MENU_TOP - 8), scale, Instant::now());
        let Some(choice) = choice else {
            return if p.is_some() { window.show_menu(p) } else { Ok(()) };
        };
        self.close_menu(window)?;
        if let Chosen::Command(c) = choice {
            self.run_command(window, c);
        }
        Ok(())
    }

    /// Whether the event was the open menu's.
    fn for_menu(&mut self, window: &mut Window, e: Event) -> Result<bool, String> {
        let Some(m) = &mut self.menu else { return Ok(false) };
        let (corner, size) = {
            let stage = window.stage();
            let s = stage.lock().unwrap();
            (s.corner(picture::MENU), s.layers[picture::MENU].size)
        };
        let inside = self.pointer.is_some_and(|(x, y)| (0.0..size.0 as f64).contains(&(x - corner.0 as f64)) && (0.0..size.1 as f64).contains(&(y - corner.1 as f64)));
        match e {
            Event::Focus(_) => {
                self.close_menu(window)?;
                return Ok(false);
            }
            // Beside it: that only closes it, as with any other menu.
            Event::Button(b, true) if !inside => {
                self.ours |= bit(b);
                self.close_menu(window)?;
                return Ok(true);
            }
            Event::Button(b, true) => self.ours |= bit(b),
            Event::Button(b, false) => self.ours &= !bit(b),
            _ => {}
        }
        m.on_event(e, corner, Instant::now());
        Ok(!matches!(e, Event::Dropped | Event::Resized | Event::Locks { .. } | Event::Repeat { .. }))
    }

    fn menu_state(&self) -> MenuState {
        let sh = &self.shared;
        let s = MenuState {
            host_name: sh.host_name.lock().unwrap().clone(),
            host_type: *sh.host_type.lock().unwrap(),
            connected: self.live(),
            paused: sh.paused.load(Ordering::Relaxed),
            mode: Some(Mode::Fast),
            stream_resolution: self.resolution,
            display: *sh.display_info.lock().unwrap(),
            audio_muted: self.sound.as_ref().map(|s| session::Sound::muted(&**s)),
            clipboard_on: self.desk.clipboards.lock().unwrap().sharing.on,
            fullscreen: self.bar.look.fullscreen,
            keyboard_released: !self.keyboard.captured,
            bar_pinned: self.bar.pinned(),
            hud: self.stats,
            displays: sh.displays.lock().unwrap().clone(),
            ctrl_as_cmd: self.keyboard.ctrl_as_cmd(),
            natural_scrolling: self.natural_scrolling,
            ..MenuState::default()
        };
        match &self.desk.files {
            Some(f) => f.menu(s),
            None => s,
        }
    }

    fn host_type(&self) -> Option<HostType> {
        *self.shared.host_type.lock().unwrap()
    }

    /// Says that the connection doesn't answer, or how far the transfers are; and whether files can be dropped now.
    fn look_at_files(&mut self, window: &mut Window) {
        let files = self.desk.files.as_ref();
        if let Some(f) = files {
            window.take_files(!self.taken() && f.host_takes_files());
        }
        if self.kept_note.elapsed() < NOTE_EVERY {
            return;
        }
        self.kept_note = Instant::now();
        if let Some(line) = self.shared.unsteady(now_us()).or_else(|| files?.progress(self.host_type())) {
            self.note(&line);
        }
    }

    /// Has another thread send files: the app they come from may take its time to name them.
    fn send_files(&self, send: impl FnOnce(&Files) -> Result<(), String> + Send + 'static) {
        let Some(f) = self.desk.files.clone() else { return };
        let post = self.post.clone();
        std::thread::spawn(move || {
            if let Err(e) = send(&f) {
                post.send(News::File(Notice::Info(e)));
            }
        });
    }

    fn show_stats(&mut self, on: bool) {
        self.stats = on;
        self.desk.store.lock().unwrap().update(|c| c.hud = on);
        self.shared.hud_on.store(on || self.measuring, Ordering::Relaxed);
        self.shared.sync_latency_enable();
        (self.counted, self.looked) = (None, None);
        if !on {
            self.tx.send(RenderCmd::Hud(None));
        }
        self.note(if on { "Stats overlay on" } else { "Stats overlay off" });
    }

    fn look_at_stats(&mut self) {
        let now = Instant::now();
        let due = |last: Option<Instant>, every: Duration| last.is_none_or(|t| now.duration_since(t) >= every);
        if !self.shared.latency_active() || !due(self.looked, STATS_EVERY) {
            return;
        }
        self.looked = Some(now);
        let latency = self.shared.latency_tick();
        if let Some((_, report)) = latency.as_ref().filter(|(s, _)| s.n > 0 && due(self.reported, REPORT_EVERY)) {
            self.reported = Some(now);
            self.send([ClientMsg::LatencyReport(*report)]);
        }
        if self.stats {
            let counted = self.shared.counters();
            let rates = self.counted.replace(counted).map(|before| hud::rates(&before, &counted)).unwrap_or_default();
            let info = self.shared.hud_info(rates, self.sound.as_ref().map(|s| s.hud()), latency.map(|l| l.0), self.keyboard.captured);
            self.tx.send(RenderCmd::Hud(Some(hud::lines(&info))));
        }
    }

    /// The bar says which computer it is for, and which of its displays is shown.
    fn label_bar(&mut self) {
        let host = self.shared.host_name.lock().unwrap().clone();
        self.bar.look.connected = self.live();
        self.bar.look.label = if self.live() { displays::bar_label(&host, self.shared.displays.lock().unwrap().as_ref()) } else { format!("{host} — disconnected") };
    }

    fn run_command(&mut self, window: &mut Window, c: Cmd) {
        crate::viewer_log!("menu: {}", c.name());
        if let Some(r) = c.stream_resolution() {
            self.resolution = r;
            self.desk.store.lock().unwrap().update(|c| c.set_stream_resolution(r));
            self.observe_size(window);
            return self.note(&format!("Stream resolution: {}{}", r.label(), if self.live() { "" } else { " — applies when connected" }));
        }
        if let Some(mode) = c.display_pref() {
            self.send([ClientMsg::SetDisplayPreference { mode }]);
            let host = *self.shared.host_type.lock().unwrap();
            return self.note(&menu_model::display_pref_note(host, mode));
        }
        if let Some(keys) = menu_model::mac_shortcut(c) {
            self.send([ClientMsg::ReleaseAll]);
            return self.send(keys.into_iter().map(|(hid_usage, down)| ClientMsg::Key { hid_usage, down }));
        }
        match c {
            Cmd::ToggleMute => self.act(window, Action::ToggleMute),
            Cmd::ToggleFullscreen => self.act(window, Action::ToggleFullscreen),
            Cmd::ToggleHud => self.act(window, Action::ToggleHud),
            Cmd::ToggleKeyboard => self.act(window, Action::ToggleKeyboardCapture),
            Cmd::RefreshPicture => self.act(window, Action::RequestKeyframe),
            Cmd::Reconnect => self.act(window, Action::Reconnect),
            Cmd::NextDisplay => self.act(window, Action::NextDisplay),
            Cmd::PrevDisplay => self.act(window, Action::PrevDisplay),
            Cmd::Disconnect => self.pause(true),
            Cmd::Connect => self.pause(false),
            Cmd::ToggleClipboard => self.switch_clipboard(window),
            Cmd::SendFiles => {
                let window = self.desk.window.clone();
                self.send_files(move |f| f.send_copied(&window));
            }
            Cmd::ReceiveFiles => self.act(window, Action::PullFiles),
            Cmd::CancelFiles => self.act(window, Action::CancelFiles),
            Cmd::OpenReceived => {
                if let Some(Err(e)) = self.desk.files.as_ref().map(|f| f.open_folder()) {
                    self.note(&e);
                }
            }
            Cmd::PinBar => {
                let on = !self.bar.pinned();
                self.bar.pin(on, Instant::now());
                self.desk.store.lock().unwrap().update(|c| c.bar_pinned = on);
                self.note(if on { "Connection bar pinned" } else { "Connection bar unpinned" });
            }
            Cmd::ToggleCtrlAsCmd => {
                let on = !self.keyboard.ctrl_as_cmd();
                let release = self.keyboard.set_ctrl_as_cmd(on);
                self.send(release);
                self.desk.store.lock().unwrap().update(|c| c.ctrl_as_cmd = on);
                self.note(if on { "Ctrl → Command, Super → Control" } else { "Ctrl → Control, Super → Command" });
            }
            Cmd::ToggleNaturalScroll => {
                self.natural_scrolling = !self.natural_scrolling;
                let on = self.natural_scrolling;
                self.desk.store.lock().unwrap().update(|c| c.natural_scrolling = on);
                self.note(if on { "Natural scrolling on (reversed)" } else { "Natural scrolling off" });
            }
            Cmd::ShowDefaultDisplay | Cmd::ShowDisplay(_) => {
                let Some(st) = self.shared.displays.lock().unwrap().clone().filter(|_| self.live()) else { return };
                match c {
                    Cmd::ShowDisplay(i) => match st.displays.get(i as usize) {
                        Some(d) => self.show_display(d.id, &st),
                        None => self.note("That display is gone"),
                    },
                    _ => self.show_display(0, &st),
                }
            }
            // The menu doesn't offer them.
            _ => {}
        }
    }

    fn show_display(&self, id: u32, st: &DisplayState) {
        self.send([ClientMsg::SelectDisplay { display_id: id }]);
        self.note(&if id == 0 { "Switching to the main display…".to_string() } else { format!("Switching to “{}”…", st.name(id)) });
    }

    /// The display to the right of the current one, or to the left.
    fn next_display(&self, step: i32) {
        if !self.live() {
            return self.note("Not connected");
        }
        let st = self.shared.displays.lock().unwrap().clone();
        match st.as_ref().map(|st| (st, st.cycle(step))) {
            None => self.note("The other computer doesn’t let you choose a display"),
            Some((st, Some(id))) => self.show_display(id, st),
            Some((st, None)) => self.note(&format!("There is only one display (“{}”)", st.name(st.streamed))),
        }
    }

    /// Stays disconnected until the user wants to connect again, or connects.
    fn pause(&mut self, on: bool) {
        let sh = &self.shared;
        sh.paused.store(on, Ordering::Relaxed);
        sh.wake_session();
        let current = sh.sender.lock().unwrap().clone();
        if let Some(s) = current.filter(|_| on) {
            sh.close_connection(s, LocalClose::Disconnect, None);
        }
        self.note(if on { "Disconnected" } else { "Connecting…" });
    }

    /// Disconnected by the user: a click or Enter connects.
    fn idle(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed) && !self.live()
    }

    /// Clipboard sync, for this session and the next ones.
    fn switch_clipboard(&mut self, window: &mut Window) {
        let on = !self.desk.clipboards.lock().unwrap().sharing.on;
        self.switch.turn(on);
        if !on {
            self.check_sharing(true);
        }
        let saved = {
            let mut store = self.desk.store.lock().unwrap();
            // Another Glide may have changed the file since: this is a change in any case.
            store.config.clipboard = !on;
            store.try_update(|c| c.clipboard = on)
        };
        let kept = self.switch.is_saved(on);
        self.check_sharing(true);
        let (is_on, negotiated) = {
            let all = self.desk.clipboards.lock().unwrap();
            (all.sharing.on, all.current.is_some())
        };
        if !kept {
            crate::viewer_log!("the clipboard setting can't be saved: {saved:?}");
            return self.note(if is_on { "The setting couldn’t be saved" } else { "Clipboard sync off — but the setting couldn’t be saved" });
        }
        if on && self.live() && !negotiated {
            self.act(window, Action::Reconnect);
            return self.note("Clipboard sync on — reconnecting to enable it");
        }
        self.note(if on { "Clipboard sync on" } else { "Clipboard sync off" });
    }

    /// Asks in the window. This computer's keys and shortcuts are its own again meanwhile.
    fn ask_pairing(&mut self, window: &mut Window, r: Request) {
        let release = self.keyboard.on_focus(false);
        self.send(release);
        window.keep_shortcuts(false);
        self.question = Some(Question::new(r, self.focused, Instant::now()));
        if self.close_menu(window).is_err() {
            crate::viewer_log!("the menu couldn't be closed");
        }
        self.look = true;
    }

    fn look_at_question(&mut self, window: &mut Window) -> Result<(), String> {
        let Some(q) = &mut self.question else { return Ok(()) };
        let (size, scale) = {
            let stage = window.stage();
            let s = stage.lock().unwrap();
            (s.size, s.scale)
        };
        // The other computer may have ended it: that isn't the user's no.
        let look = if q.over() { None } else { Some(q.look(size, scale, Instant::now())) };
        if let Some(ask::Look { picture, answer: None }) = look {
            return if picture.is_some() { window.show_question(picture) } else { Ok(()) };
        }
        self.question = None;
        window.show_question(None)?;
        // Asking again every few seconds would be no answer to a no.
        if look.and_then(|l| l.answer) == Some(false) {
            return Err("Not paired.".into());
        }
        window.keep_shortcuts(self.keyboard.captured);
        let locks = self.keyboard.on_focus(self.focused);
        self.send(locks);
        self.look = true;
        Ok(())
    }

    fn show_pointer(&self, window: &mut Window) -> Result<(), String> {
        let cursor = self.shared.cursor.lock().unwrap();
        let look = match cursor.current.and_then(|id| cursor.shapes.get(&id)) {
            // While there is no connection, or nothing to point at, it is this computer's own.
            _ if !self.live() || self.taken() || self.on_bar || !self.shared.host_screen.lock().unwrap().input => Pointer::Arrow,
            _ if !cursor.visible => Pointer::Hidden,
            Some(c) => {
                let stage = window.stage();
                let s = stage.lock().unwrap();
                // As big as in the video.
                let zoom = s.place.w as f64 * s.scale as f64 / picture::SCALE_ONE as f64 / s.place.src.0.max(1.0);
                Pointer::Shape(c, if zoom > 0.0 { zoom.clamp(0.25, 4.0) } else { 1.0 })
            }
            None => Pointer::Arrow,
        };
        window.set_pointer(look)
    }

    /// Puts the other computer's pointer where this one is on the picture. Not only when it moves:
    /// connecting and another window size put another part of the picture under it.
    fn point(&mut self, window: &Window) {
        let Some((x, y)) = self.pointer.filter(|_| self.live() && !self.taken() && !self.on_bar) else { return };
        let stage = window.stage();
        let s = stage.lock().unwrap();
        if s.video_size.0 == 0 {
            return;
        }
        let (x, y) = s.place.position(s.video_size, x, y);
        if self.pointed.replace((x, y)) != Some((x, y)) {
            self.send([ClientMsg::MouseMove { x, y }]);
        }
    }

    /// The size to ask for changes with the window, the decoder and how well it keeps up. The next
    /// connection starts with it.
    fn observe_size(&mut self, window: &Window) {
        let size = asked_size(window, self.resolution, self.kind, &self.pace);
        if let Some((w, h)) = size {
            *self.shared.view.lock().unwrap() = (w, h, self.pace.level().fps);
        }
        self.size.observe(size, Instant::now());
        *self.shared.screen.lock().unwrap() = own_screen(window, resolution(self.resolution, self.kind));
        self.shared.tell_screen();
    }

    /// Asks for less when this computer can't keep up, and for more when it can.
    fn check_pace(&mut self, window: &Window) {
        if !self.live() {
            return;
        }
        let (n, st) = (|c: &AtomicU64| c.load(Ordering::Relaxed), &self.shared.stats);
        let totals = Totals { pictures: n(&st.decoded), busy: Duration::from_micros(n(&self.busy)), skips: n(&st.session.overflows) };
        let (w, _) = window.pixels();
        let width = resolution(self.resolution, self.kind).max_width().map_or(w, |max| w.min(max));
        if let Some(l) = self.pace.look(Instant::now(), totals, width) {
            self.ask(window, l);
        }
    }

    fn ask(&mut self, window: &Window, l: Level) {
        crate::viewer_log!("asking for {} pictures a second{}", l.fps, l.width.map(|w| format!(", at most {w} wide")).unwrap_or_default());
        self.observe_size(window);
        if std::mem::replace(&mut self.asked_fps, l.fps) != l.fps {
            self.send([ClientMsg::SetMode { mode: Mode::Fast as u8, bitrate_kbps: 0, max_fps: l.fps }]);
        }
    }

    fn check_sharing(&mut self, at_once: bool) {
        if !at_once && self.asked_sharing.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.asked_sharing = Instant::now();
        let now = self.switch.now();
        let mut all = self.desk.clipboards.lock().unwrap();
        if std::mem::replace(&mut all.sharing, now) != now {
            crate::viewer_log!("clipboard sync: {}", if now.on { "on" } else { "off" });
            if let Some(c) = &all.current {
                c.set_sharing(now.on, now.secrets);
            }
            if let Some(f) = &self.desk.files {
                f.switch(now.on);
            }
        }
    }

    /// Tells the host the window's size once it has settled; else how long that takes.
    fn check_size(&mut self, now: Instant) -> Option<Duration> {
        if !self.live() {
            return None;
        }
        let sent = *self.shared.sent_view.lock().unwrap();
        match self.size.poll(Some(sent), now) {
            Poll::Idle => None,
            Poll::Wait(d) => Some(d),
            Poll::Send((view_w, view_h)) => {
                crate::viewer_log!("view size: {view_w}x{view_h}");
                self.shared.send_view((view_w, view_h));
                None
            }
        }
    }

    fn on_event(&mut self, window: &mut Window, e: Event) -> Result<(), String> {
        match e {
            Event::Finger(f) => {
                self.moment.push(f);
                return Ok(());
            }
            Event::Touched | Event::Pen(..) => return self.touched(window, e),
            Event::Focus(on) => {
                (self.focused, self.ours, self.held) = (on, 0, 0);
                if !on {
                    self.let_go(window)?;
                }
                if let Some(f) = &self.desk.files {
                    f.copied.set_keyboard(on);
                    // Files copied meanwhile are announced now, if they are still on the clipboard.
                    if let Some(c) = self.desk.clipboards.lock().unwrap().current.as_ref().filter(|_| on) {
                        c.look();
                    }
                }
            }
            Event::Pointer(at) => {
                self.pointer = at;
                self.look_at_bar(window);
            }
            _ => {}
        }
        if let Some(q) = &mut self.question {
            let corner = window.stage().lock().unwrap().corner(picture::QUESTION);
            q.on_event(e, corner, Instant::now());
            if !matches!(e, Event::Pointer(_) | Event::Dropped | Event::Resized | Event::Locks { .. } | Event::Repeat { .. }) {
                return Ok(());
            }
        }
        if self.for_menu(window, e)? {
            return Ok(());
        }
        match e {
            Event::Close | Event::Finger(_) | Event::Touched | Event::Pen(..) => {}
            Event::Dropped => {
                if let Some(d) = window.take_drop() {
                    self.send_files(|f| f.send_dropped(d.read()?));
                }
            }
            Event::Resized => {
                self.observe_size(window);
                self.look = true;
            }
            Event::Focus(on) => {
                let m = self.keyboard.on_focus(on);
                self.send(m);
            }
            Event::Key(Key { sym: 0xFF0D | 0xFF8D, .. }, true) if self.idle() && !self.keyboard.modifier_held() => self.pause(false),
            Event::Key(key, down) => {
                let out = self.keyboard.on_key(key, down, Instant::now());
                self.key(window, out);
                self.send(self.keyboard.after_key(key, down));
            }
            Event::Locks { caps, num, scroll } => {
                let m = self.keyboard.on_locks(caps, num, scroll);
                self.send(m);
            }
            Event::Repeat { rate, delay } => {
                (self.keyboard.rate, self.keyboard.delay) = (rate.max(0) as u32, Duration::from_millis(delay.max(0) as u64));
            }
            Event::Pointer(_) => self.point(window),
            Event::Button(button, true) if self.held == 0 && self.on_bar => {
                self.ours |= bit(button);
                if button == 0 && self.bar.press() == Some(Part::Menu) {
                    self.open_menu(false);
                }
            }
            Event::Button(button, false) if self.ours & bit(button) != 0 => {
                self.ours &= !bit(button);
                match self.bar.lift().filter(|_| button == 0) {
                    Some(Part::Fullscreen) => self.act(window, Action::ToggleFullscreen),
                    Some(Part::Minimize) => window.minimize(),
                    Some(Part::Close) => self.closing = true,
                    _ => {}
                }
            }
            Event::Button(0, true) if self.idle() => {
                self.ours |= bit(0);
                self.pause(false);
            }
            Event::Button(button, down) => {
                self.held = if down { self.held | bit(button) } else { self.held & !bit(button) };
                self.point(window);
                self.send([ClientMsg::MouseButton { button, down }]);
            }
            Event::Wheel(..) | Event::Swipe(..) if self.on_bar => {}
            Event::Wheel(x, y) => {
                let precise = self.keyboard.host_caps & INPUT_CAPS_SCROLL != 0;
                for (v, across) in [(x, true), (y, false)] {
                    if v != 0 {
                        let v = v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                        let m = self.wheel.message(v, across, false, self.natural_scrolling, precise, now_us());
                        self.send([m]);
                    }
                }
            }
            Event::Swipe(x, y) => {
                // The desktop has applied its own natural scrolling already.
                let sign = if self.natural_scrolling { -1.0 } else { 1.0 };
                self.scroll(x * sign, y * sign);
            }
        }
        Ok(())
    }

    /// The host lets go of everything: what still touches means nothing until it was lifted.
    fn let_go(&mut self, window: &mut Window) -> Result<(), String> {
        let mut todo = vec![];
        self.touch.release(&mut todo);
        self.act_touched(window, todo)
    }

    fn key(&mut self, window: &mut Window, o: Outcome) {
        match o {
            Outcome::Nothing => {}
            Outcome::Send(m) => self.send([m]),
            Outcome::Do(a) => self.act(window, a),
            Outcome::Volume(v) => sound::change_volume(v),
        }
    }

    fn act(&mut self, window: &mut Window, a: Action) {
        match a {
            Action::ToggleFullscreen => window.toggle_full_screen(),
            Action::ToggleKeyboardCapture => {
                let m = self.keyboard.toggle_capture();
                self.send(m);
                window.keep_shortcuts(self.keyboard.captured);
                self.note(if self.keyboard.captured { "Shortcuts go to the other computer" } else { "The keyboard stays on this computer" });
            }
            Action::ToggleMute => {
                let Some(s) = &self.sound else { return self.note("Sound is off") };
                let muted = !session::Sound::muted(&**s);
                s.set_muted(muted);
                self.send([ClientMsg::AudioEnable { enabled: !muted }]);
                self.desk.store.lock().unwrap().update(|c| c.audio_muted = muted);
                self.note(if muted { "Sound muted" } else { "Sound on" });
            }
            Action::ToggleHud => self.show_stats(!self.stats),
            Action::RequestKeyframe => self.send([ClientMsg::RequestKeyframe]),
            Action::OpenMenu => self.open_menu(true),
            Action::NextDisplay => self.next_display(1),
            Action::PrevDisplay => self.next_display(-1),
            Action::Reconnect if self.idle() => self.pause(false),
            Action::Reconnect => {
                let current = self.shared.sender.lock().unwrap().clone();
                let Some(s) = current else { return self.note("Not connected — retrying") };
                self.shared.reconnect.store(true, Ordering::Relaxed);
                self.shared.close_connection(s, LocalClose::Reconnect, None);
            }
            Action::PullFiles | Action::CancelFiles => {
                let Some(f) = &self.desk.files else { return self.note("File transfer is turned off in the settings") };
                if a == Action::PullFiles { self.note(&f.pull(self.host_type())) } else { self.note(f.cancel()) }
            }
            // Sharper pictures come later.
            _ => self.note("This isn’t available on Linux yet"),
        }
    }

    fn on_news(&mut self, window: &mut Window, n: News) -> Result<(), String> {
        match n {
            News::Session(e) => {
                if matches!(e, session::Event::Connected | session::Event::Disconnected) {
                    self.let_go(window)?;
                }
                self.on_session(window, e);
            }
            News::Decoder(c) => {
                self.kind = c.kind;
                self.desk.hevc.store(c.hevc, Ordering::Relaxed);
                // The stream goes on in its codec; fewer and smaller pictures are what helps the processor.
                self.pace = pace(self.top, c.kind);
                self.ask(window, self.pace.level());
            }
            News::PictureEnded(r) => return r.and(Err("the picture ended".into())),
            News::Pair(r) => self.ask_pairing(window, r),
            News::File(n) => {
                if let Some((text, log)) = files::told(n, self.host_type()) {
                    crate::viewer_log!("files: {log}");
                    self.note(&text);
                }
            }
        }
        Ok(())
    }

    fn on_session(&mut self, window: &mut Window, e: session::Event) {
        use session::Event as E;
        match e {
            E::Title => {}
            E::Connected => {
                self.label_bar();
                self.pointed = None;
                self.meet_host();
                // What it was told in its ClientHello.
                self.asked_fps = self.shared.view.lock().unwrap().2;
                self.look = true;
                let host = self.shared.host_name.lock().unwrap().clone();
                self.note(&if self.shared.just_paired.lock().unwrap().take().is_some() { format!("Paired with {host}") } else { format!("Connected to {host}") });
            }
            E::Disconnected => {
                self.label_bar();
                self.look = true;
            }
            E::Cursor => self.look = true,
            // Both may come before the connection counts as made.
            E::InputCaps | E::HostType => self.meet_host(),
            E::Displays => self.label_bar(),
            // The session shows the card and holds the input back.
            E::HostScreen => {
                self.look = true;
                // Where it has been meanwhile wasn't sent.
                self.pointed = None;
                let screen = *self.shared.host_screen.lock().unwrap();
                if let Some(note) = screen.note(*self.shared.host_type.lock().unwrap(), true) {
                    self.note(&note);
                }
            }
            E::PairingNotSaved(text) => {
                eprintln!("{text}");
                self.note("The pairing couldn’t be saved");
            }
        }
        let host = self.shared.host_name.lock().unwrap().clone();
        let waiting = self.shared.status.lock().unwrap().as_deref().map(|s| crate::ui::session::status(s).head);
        window.set_title(&format!("{} — Glide", waiting.unwrap_or(host)));
    }

    /// The keyboard follows what the host has said about itself so far. One that doesn't is a Mac.
    fn meet_host(&mut self) {
        let host = *self.shared.host_type.lock().unwrap();
        let release = self.keyboard.on_host(host.unwrap_or(HostType::Mac));
        self.send(release);
        self.keyboard.host_caps = self.shared.input_caps.load(Ordering::Relaxed);
        self.touch.set_host(self.keyboard.host_caps);
        self.pads.iter().for_each(|p| p.host_type(host));
        self.send(self.keyboard.lock_state());
    }
}

fn bit(button: u8) -> u8 {
    1 << (button & 7)
}

fn pace(top: u8, kind: Kind) -> Pace {
    Pace::new(if kind.is_card() { top } else { top.min(60) }, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CAP_FILES, CAP_VIEWER_FILE_CLIP};

    #[test]
    fn clipboard_sync_that_was_turned_off_is_off() {
        let file = Arc::new(AtomicBool::new(true));
        let read = file.clone();
        let setting = Box::new(move |_| ClipboardSharing { on: read.load(Ordering::SeqCst), secrets: false });
        let mut s = ClipboardSwitch { setting, used: false, off: false };
        assert!(s.now().on);
        // It can't be saved: off here all the same, until it is turned on here.
        s.turn(false);
        assert!(!s.now().on && !s.is_saved(false) && !s.now().on);
        s.turn(true);
        assert!(s.now().on && s.is_saved(true));
        // Saved: the setting counts again.
        s.turn(false);
        file.store(false, Ordering::SeqCst);
        assert!(s.is_saved(false) && !s.now().on);
        file.store(true, Ordering::SeqCst);
        assert!(s.now().on);
        // On, but it can't be saved: stays off.
        file.store(false, Ordering::SeqCst);
        s.turn(true);
        assert!(!s.is_saved(true) && !s.now().on);
    }

    #[test]
    fn what_the_processor_asks_for() {
        let card = Choice { kind: Kind::Vulkan, hevc: true };
        let none = Choice { kind: Kind::Processor, hevc: false };
        assert_eq!(codec_caps(card, true, true, CAP_FILES | CAP_VIEWER_FILE_CLIP, true), CAP_GAMEPADS | CAP_POINTER_INPUT | CAP_FILES | CAP_VIEWER_FILE_CLIP | CAP_H264_420 | CAP_HEVC_420 | CAP_INPUT_EXT | CAP_HOST_STATE | CAP_CLIPBOARD | CAP_DISPLAYS | CAP_UDP_VIDEO | CAP_AUDIO_PCM);
        assert_eq!(codec_caps(none, false, false, 0, false), CAP_POINTER_INPUT | CAP_H264_420 | CAP_INPUT_EXT | CAP_HOST_STATE | CAP_CLIPBOARD | CAP_DISPLAYS);
        assert_eq!(resolution(StreamResolution::Window, card.kind), StreamResolution::Window);
        for r in StreamResolution::ALL {
            assert_eq!(resolution(r, none.kind), StreamResolution::Max1920);
        }
    }
}

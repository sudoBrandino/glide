//! The viewer on a Wayland desktop (docs/design/LINUX_VIEWER.md): the window ([`window`]), the picture
//! ([`picture`]), the keyboard ([`keys`]), and what the session (`viewer::session`) needs of them.

mod ask;
mod bar;
mod contacts;
mod files;
mod focus;
mod focused_clipboard;
mod keys;
mod menu;
mod microphone;
mod pane;
mod picture;
mod sound;
mod win;
pub(super) mod window;

use super::decode::{self, Choice, Kind};
use super::h264;
use super::session_link::{self, Link, Wish};
use crate::config::Store;
use crate::displays::{self, DisplayState};
use crate::hotkeys::Action;
use crate::files::Notice;
use crate::hud;
use crate::host::linux::wl::Desktop;
use crate::host::clipboard::ClipSync;
use crate::host::linux::clipboard::{self, Board, Clipboard};
use crate::host::linux::{seat, wl::Wake};
use crate::host::session::ClipboardTask;
use crate::input::WheelState;
use crate::ipc::SessionState;
use crate::menu_model::{self, Cmd, MenuState};
use crate::net::{Connection, PairPrompt, PairingUi, Sender};
use crate::pointer::Phase;
use crate::protocol::{
    ClientMsg, ClipboardPrivacy, HostMsg, HostType, Mode, CAP_AUDIO_OPUS, CAP_AUDIO_PCM, CAP_CLIPBOARD, CAP_DISPLAYS, CAP_GAMEPADS, CAP_H264_420, CAP_HEVC_420, CAP_HOST_STATE, CAP_INPUT_EXT, CAP_MICROPHONE, CAP_POINTER_INPUT, CAP_POWER, CAP_UDP_VIDEO, CLIP_CAPS_FORMATTED, CLIP_CAPS_PNG, CLIP_CAPS_TEXT, INPUT_CAPS_SCROLL, SCROLL_PRECISE,
};
use crate::render_queue::RenderQueue;
use crate::session_log::LocalClose;
use crate::settings::Live;
use crate::util::now_us;
use crate::ui::menu::Choice as Chosen;
use crate::ui::session::Part;
use crate::streams::{self, CAP_STREAMS};
use crate::view_size::{Poll, StreamResolution};
use crate::viewer::microphone::{Here, Microphone};
use crate::viewer::panes::Pane;
use crate::viewer::pointer::Do;
use crate::viewer::typing::{self, Typing};
use crate::viewer::{joysticks, pads, power};
use crate::viewer::session::{self, Extras, Platform, RenderCmd, Session, Shared, SkSetup, Source, Start};
use ask::{Command, Question, Request};
use files::Files;
use focus::{Focus, Shortcuts};
use focused_clipboard::{Focused, Windows};
use menu::OpenMenu;
use keys::{Key, Keyboard, Outcome};
use sound::Sound;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use win::Win;
use window::{Event, Pointer, Window};

pub use picture::{pixels, steps, SCALE_ONE};
pub use session::{Connector, Target};
pub use window::APP_ID;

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
    /// The saved computer it is.
    pub id: Option<String>,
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
    /// In a window (`Win::id`).
    Decoder(u32, Choice),
    /// The thread that shows a window's picture ended.
    PictureEnded(u32, Result<(), String>),
    /// Whether the pairing codes match.
    Pair(Request),
    File(Notice),
    /// To say in the window in use.
    Note(String),
    /// The clipboard's text, or why there is none, to type from this window (`Win::id`) over this connection.
    Type(u32, u64, Result<typing::Text, String>),
    /// This computer's microphone went on or off for the other one, or somebody listens now; and what to say.
    Microphone(Option<String>),
    /// From Glide's own window.
    Wish(Wish),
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
    CAP_H264_420 | CAP_INPUT_EXT | CAP_POINTER_INPUT | CAP_POWER | CAP_HOST_STATE | CAP_CLIPBOARD | CAP_DISPLAYS | CAP_STREAMS | if c.hevc { CAP_HEVC_420 } else { 0 } | if udp { CAP_UDP_VIDEO } else { 0 } | if audio { CAP_AUDIO_PCM | CAP_AUDIO_OPUS } else { 0 } | CAP_MICROPHONE | files | if pads { CAP_GAMEPADS } else { 0 }
}

/// The clipboards of the sessions so far. On Wayland, content copied on the other computer is on the
/// clipboard only as long as the process that put it there runs.
#[derive(Default)]
struct Clipboards {
    sharing: ClipboardSharing,
    /// The running connection's.
    current: Option<Clipboard>,
    ended: Vec<Clipboard>,
    unavailable: bool,
    said_unavailable: bool,
}

impl Clipboards {
    /// Once per viewer window, even if the host sends its capabilities again on reconnect.
    fn warn(&mut self) -> bool {
        self.sharing.on && self.unavailable && !std::mem::replace(&mut self.said_unavailable, true)
    }

    fn end(&mut self) {
        self.unavailable = false;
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
    microphone: Option<Arc<Microphone>>,
    clipboards: Arc<Mutex<Clipboards>>,
    /// The windows' connections to the desktop.
    windows: Windows,
    files: Option<Arc<Files>>,
    pads: Option<Arc<pads::Running>>,
    /// The way to decode takes HEVC in time.
    hevc: AtomicBool,
    lan_allowed: bool,
    pairing_allowed: bool,
    /// Why no picture can be shown on this computer: then it doesn't connect at all.
    blind: Option<String>,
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
    fn microphone(&self) -> Option<Arc<Microphone>> {
        self.microphone.clone()
    }
    fn connected(&self, conn: &Connection, _: SkSetup) -> Arc<dyn Extras> {
        if let Some(f) = &self.files {
            f.connected(conn.sender.clone(), conn.host_key);
        }
        if let Some(p) = &self.pads {
            p.connected();
        }
        Arc::new(Beside { pads: self.pads.clone(), sender: conn.sender.clone(), clipboards: self.clipboards.clone(), windows: self.windows.clone(), files: self.files.clone() })
    }
    fn lan_allowed(&self) -> bool {
        self.lan_allowed
    }
    fn managed_status(&self) -> Option<String> {
        self.blind.clone()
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
    windows: Windows,
    files: Option<Arc<Files>>,
    pads: Option<Arc<pads::Running>>,
}

/// This computer's clipboard. Where only the window with the keyboard may see it, through the windows. Not on
/// Hyprland and KDE, which show it to every program: there a window wouldn't notice what was copied while
/// the computer was locked.
fn open_clipboard(windows: &Windows) -> Result<Box<dyn Board>, String> {
    clipboard::open().or_else(|e| match crate::host::linux::shows_clipboard() {
        true => Err(e),
        false => Ok(Box::new(Focused::new(windows)?) as _),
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
                if formats & CLIP_CAPS_FORMATTED != 0 {
                    let _ = self.sender.send(&ClientMsg::ClipboardTakes { formats: CLIP_CAPS_TEXT | CLIP_CAPS_PNG | CLIP_CAPS_FORMATTED });
                }
                let mut sync = ClipSync::of_viewer(self.sender.clone(), Box::new(crate::host::linux::lock), formats, max_bytes, all.sharing.secrets);
                sync.set_sharing(all.sharing.on, all.sharing.secrets);
                if let Some(f) = &self.files {
                    sync.with_files(f.copied.clone());
                }
                let windows = self.windows.clone();
                all.current = Clipboard::start_on(sync, Box::new(move || open_clipboard(&windows)), false).inspect_err(|e| crate::viewer_log!("no clipboard sync: {e}")).ok();
                all.unavailable = all.current.is_none();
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
    let choosing = std::thread::spawn(|| {
        let choice = decode::choose_here(&Kind::ALL);
        (choice, if choice.kind.is_card() { None } else { h264::cant_show() })
    });
    let window = Window::open(&format!("{} — Glide", o.label))?;
    let (choice, blind) = choosing.join().map_err(|_| "looking for a decoder failed")?;

    let (tx, news) = mpsc::channel();
    let wake = Arc::new(Wake::new().map_err(|e| e.to_string())?);
    let post = Post(tx, wake.clone());
    let sound = o.audio.then(|| Sound::start(o.store.config.audio_muted).inspect_err(|e| crate::viewer_log!("no sound: {e}")).ok()).flatten().map(Arc::new);

    let heard = post.clone();
    let microphone = Microphone::start(microphone::open(), Here::new(Box::new(crate::host::linux::lock_for_microphone)), Box::new(move |t| heard.send(News::Microphone(t)))).inspect_err(|e| crate::viewer_log!("no microphone: {e}")).ok().map(Arc::new);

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
    let (view, fps) = win::first_view(&window, o.store.config.stream_resolution(), choice.kind);
    if let ClientMsg::ClientHello { codec_caps: caps, mode, max_fps, view_w, view_h, .. } = &mut connector.hello {
        (*caps, *mode, *max_fps) = (codec_caps(choice, o.udp_video, sound.is_some(), files.as_ref().map_or(0, |f| f.caps()), sticks.is_some()), Mode::Fast as u8, fps);
        (*view_w, *view_h) = view;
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
        let (to, note) = (shared.clone(), post.clone());
        Arc::new(pads::start(play, wake, source, move |m| to.send(m), move |t| note.send(News::Note(t.into()))))
    });
    let desk = Arc::new(Desk {
        pads: pads.clone(),
        post: post.clone(),
        store: Mutex::new(o.store),
        pairing: Arc::new(Asking { post: post.clone(), shared: shared.clone(), cancel: Mutex::default() }),
        sound: sound.clone(),
        microphone,
        clipboards: clipboards.clone(),
        windows: Windows::new(0, window.clipboard()),
        files: files.clone(),
        hevc: AtomicBool::new(choice.hevc),
        lan_allowed: o.lan_allowed,
        pairing_allowed: o.pairing_allowed,
        blind,
    });

    let wishes = post.clone();
    let link = Link::start(o.id, move |w| wishes.send(News::Wish(w)));

    let source = Source { shared: shared.clone(), pane: Pane::Main };
    let first = Win::new(0, window, source, (tx.clone(), rx), choice.kind, pinned, post.clone())?;
    let s = Session { connector, shared: shared.clone(), tx: tx.clone(), platform: desk.clone() };
    std::thread::Builder::new().name("glide-session".into()).spawn(move || session::session_thread(s)).map_err(|e| e.to_string())?;

    let mut v = View {
        shared: shared.clone(),
        tx,
        desk,
        link,
        post,
        kept_note: Instant::now(),
        sound,
        switch,
        asked_sharing: Instant::now(),
        resolution,
        natural_scrolling,
        keyboard: Keyboard::new(o.ctrl_as_cmd),
        pads: pads.clone(),
        playing: None,

        typing: Typing::default(),
        to_type: None,
        wheel: WheelState::default(),
        met: false,
        quit: false,
        told_shortcuts: false,
        focus: Focus::default(),
        shortcuts: Shortcuts::default(),
        released: Cell::new(false),
        ours: 0,
        held: 0,
        pinned,
        stats,
        measuring,
        looked: None,
        reported: None,
        asked_fps: fps,
        next_id: 1,
        changed: false,
        named: false,
        full: None,
        front: None,
    };
    let mut wins = vec![first];
    let r = v.run(&mut wins, &news, &wake);

    shared.quit();
    if let Some(p) = pads {
        p.stop();
    }
    // The user is done with them, whatever is left to do.
    wins.iter_mut().for_each(Win::leave);
    drop(wins);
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

/// What the thread of the windows keeps for all of them.
struct View {
    shared: Arc<Shared>,
    /// Of the window in use: notes go there.
    tx: Arc<RenderQueue<RenderCmd>>,
    desk: Arc<Desk>,
    link: Link,
    post: Post,
    /// When a line was last kept up.
    kept_note: Instant,
    sound: Option<Arc<Sound>>,
    switch: ClipboardSwitch,
    asked_sharing: Instant,
    resolution: StreamResolution,
    natural_scrolling: bool,
    keyboard: Keyboard,
    pads: Option<Arc<pads::Running>>,
    /// What the controllers' thread was last told about the keyboard, and when.
    playing: Option<(bool, Instant)>,

    typing: Typing,
    /// The clipboard is being read for it: in which window it was chosen, over which connection.
    to_type: Option<(u32, u64)>,
    wheel: WheelState,
    /// It was connected once: there may be a picture.
    met: bool,
    /// Glide's own window ends the session.
    quit: bool,
    /// It was said that the desktop keeps its shortcuts.
    told_shortcuts: bool,
    focus: Focus,
    shortcuts: Shortcuts,
    /// The host was told to let go of everything.
    released: Cell<bool>,
    /// Mouse buttons that went down on something of Glide's own, and those held on the other computer
    /// (bits by the protocol's numbers).
    ours: u8,
    held: u8,
    pinned: bool,
    /// The numbers are shown; the delays are measured for them, or for a report at the end.
    stats: bool,
    measuring: bool,
    /// When they were last, and when the other computer was last told.
    looked: Option<Instant>,
    reported: Option<Instant>,
    /// Pictures a second, as the host was told.
    asked_fps: u8,
    next_id: u32,
    /// There may have to be other windows now, or other names on them.
    changed: bool,
    named: bool,
    /// Full screen, or not any more: asked for in that window.
    full: Option<(bool, u32)>,
    /// To bring to the front.
    front: Option<Pane>,
}

impl View {
    /// There is a connection.
    fn live(&self) -> bool {
        self.shared.sender.lock().unwrap().is_some()
    }

    fn send(&self, m: impl IntoIterator<Item = ClientMsg>) {
        for m in m {
            self.released.set(self.released.get() || matches!(m, ClientMsg::ReleaseAll));
            self.shared.send(m);
        }
    }

    fn note(&self, text: &str) {
        self.tx.send(RenderCmd::Toast(text.into()));
    }

    /// `wins`: the main window comes first, and is always there.
    fn run(&mut self, wins: &mut Vec<Win>, news: &mpsc::Receiver<News>, wake: &Wake) -> Result<(), String> {
        loop {
            let now = Instant::now();
            let mut until = [self.keyboard.repeat_in(now), self.focus.due_in(now), self.typing.due_in(now)].into_iter().flatten().fold(TICK, Duration::min);
            for w in &mut *wins {
                let due = [self.check_size(w, now), w.question.as_ref().and_then(|q| q.due_in(now)), w.menu.as_ref().and_then(|m| m.due_in(now)), w.touch.due_in(now)];
                until = due.into_iter().flatten().fold(until, Duration::min);
            }
            Window::wait(wins.iter_mut().map(|w| &mut w.window), until, wake)?;
            for i in 0..wins.len() {
                if wins[i].window.clipboard_changed() {
                    self.desk.clipboards.lock().unwrap().current.iter().for_each(Clipboard::look_again);
                }
                for e in wins[i].window.take_events() {
                    self.on_event(&mut wins[i], e)?;
                    self.let_all_go(wins)?;
                }
            }
            if self.focus.is_over(Instant::now()) {
                (self.ours, self.held) = (0, 0);
                let release = self.keyboard.on_focus(false);
                self.send(release);
            }
            while let Ok(n) = news.try_recv() {
                self.on_news(wins, n)?;
            }
            for w in &mut *wins {
                self.look_at_question(w)?;
                self.look_at_menu(w)?;
                self.look_at_touch(w)?;
            }
            if self.quit {
                return Ok(());
            }
            self.type_on(wins);
            self.let_all_go(wins)?;
            self.look_at_pads(wins);
            for w in &mut *wins {
                if !std::mem::take(&mut w.closing) {
                    continue;
                }
                // While its stream is still there to say so.
                self.let_go(w)?;
                if !self.shared.panes(|p| p.close(&w.source.pane)) {
                    return Ok(());
                }
                self.changed = true;
            }
            if std::mem::take(&mut self.changed) {
                self.arrange(wins)?;
            }
            if std::mem::take(&mut self.named) {
                self.label(wins);
            }
            if let Some((on, of)) = self.full.take() {
                self.full_screen(wins, on, of);
            }
            self.come_to_front(wins);
            let repeat = self.keyboard.repeat(Instant::now());
            if let Some(w) = wins.iter_mut().find(|w| Some(w.id) == self.focus.window) {
                self.key(w, repeat);
            }
            let on_processor = wins.iter().filter(|w| !w.hidden && !w.kind.is_card()).count();
            for w in wins.iter_mut().filter(|w| !w.hidden) {
                self.look_after(w, on_processor)?;
            }
            self.look_at_stats(wins);
            self.check_rate(wins);
            self.check_sharing(false);
            self.look_at_files(wins);
            self.link.report(if self.live() { SessionState::Connected } else if self.idle() { SessionState::Paused } else { SessionState::Connecting });
        }
    }

    /// What is due of the text that is being typed there.
    fn type_on(&mut self, wins: &[Win]) {
        if !self.typing.is_on() {
            return;
        }
        let window = wins.iter().find(|w| Some(w.id) == self.focus.window && !w.taken()).map(|w| w.id as isize);
        let here = typing::Now { window, takes: self.shared.takes_typed_text() == Some(true), connection: self.shared.connection(), host: *self.shared.host_type.lock().unwrap() };
        match self.typing.step(here, Instant::now()) {
            typing::Next::Wait => {}
            typing::Next::Send(m) => self.send(m),
            typing::Next::Stopped => self.typing_stopped(),
        }
        if self.typing.over_with_gaps() {
            self.note(typing::MISSING);
        }
    }

    fn typing_stopped(&self) {
        self.send([ClientMsg::ReleaseAll]);
        self.note(typing::STOPPED);
    }

    /// Whether a key or a button only stopped the typing.
    fn stops_typing(&mut self, what: u32, down: bool) -> bool {
        if down {
            self.to_type = None;
        }
        let p = self.typing.press(what, down, Instant::now());
        if p == typing::Press::Stops {
            self.typing_stopped();
        }
        p != typing::Press::Passes
    }

    /// Reads the clipboard for it. The app that it was copied in may take its time, so on another thread.
    fn type_clipboard(&mut self, w: &Win) {
        let Some(connection) = self.shared.connection().filter(|_| self.shared.takes_typed_text() == Some(true)) else { return };
        self.to_type = Some((w.id, connection));
        let (id, post, windows) = (w.id, self.post.clone(), self.desk.windows.clone());
        std::thread::spawn(move || {
            let text = open_clipboard(&windows).and_then(|b| clipboard::text_on(b.as_ref()));
            post.send(News::Type(id, connection, text.map_err(|e| format!("Can’t read the clipboard: {e}")).and_then(|t| typing::Text::new(&t))));
        });
    }

    fn start_typing(&mut self, text: typing::Text, window: u32, connection: u64) {
        self.typing.start(text, window as isize, connection, Instant::now());
        self.note(typing::STARTED);
    }

    /// Controllers play on the other computer while a window has the keyboard. Their thread wants to hear
    /// that the windows are alive, too.
    fn look_at_pads(&mut self, wins: &[Win]) {
        let Some(p) = &self.pads else { return };
        let was = self.playing.is_some_and(|(on, _)| on);
        let on = self.keyboard.captured && self.focus.plays(was, |id| wins.iter().any(|w| w.id == id && !w.taken()));
        if self.playing.is_none_or(|(was, told)| was != on || told.elapsed() >= pads::FOCUS_EVERY) {
            self.playing = Some((on, Instant::now()));
            p.focus(on);
        }
    }

    /// What is due for fingers and the pen.
    fn look_at_touch(&mut self, w: &mut Win) -> Result<(), String> {
        let mut todo = vec![];
        w.touch.tick(Instant::now(), &mut todo);
        self.act_touched(w, todo)
    }

    /// Whether something of Glide's own is there.
    fn is_ours(&mut self, w: &mut Win, at: (f64, f64)) -> bool {
        // As if the pointer were there: the bar comes when its place is touched.
        let pointer = w.pointer.replace(at);
        w.look_at_bar(self.held != 0);
        w.pointer = pointer;
        w.on_bar || w.taken() || !self.live() || w.window.stage().lock().unwrap().video_size.0 == 0
    }

    fn touched(&mut self, w: &mut Win, e: Event) -> Result<(), String> {
        let at = match e {
            Event::Pen(_, at) => Some(at),
            _ => w.moment.iter().find(|f| f.phase == Phase::Down).map(|f| f.at),
        };
        if at.is_some() && !matches!(e, Event::Pen(p, _) if !p.touches()) {
            self.to_type = None;
            if self.typing.stop() {
                self.typing_stopped();
            }
        }
        let ours = at.is_some_and(|at| self.is_ours(w, at));
        let (place, video) = {
            let stage = w.window.stage();
            let s = stage.lock().unwrap();
            (s.place, s.video_size)
        };
        let on_video = |(x, y)| {
            let at = place.position(video, x, y);
            (at.0 as f32, at.1 as f32)
        };
        let (now, mut todo) = (Instant::now(), vec![]);
        match e {
            Event::Pen(p, at) => w.touch.pen(p, at, ours, on_video, now, &mut todo),
            _ => w.touch.touch(&std::mem::take(&mut w.moment), ours, on_video, now, &mut todo),
        }
        self.act_touched(w, todo)
    }

    fn act_touched(&mut self, w: &mut Win, todo: Vec<Do>) -> Result<(), String> {
        for d in todo {
            match d {
                Do::Send(m) => self.send(w.source.about(m)),
                Do::Point(at) => self.on_event(w, Event::Pointer(at))?,
                Do::Button(b, down) => self.on_event(w, Event::Button(b, down))?,
                // The page goes with the fingers, whatever the setting for wheels says.
                Do::Drag(x, y) => self.scroll(-x, y),
            }
        }
        Ok(())
    }

    /// The host may just have been told to let go of everything: that counts for all windows.
    fn let_all_go(&mut self, wins: &mut [Win]) -> Result<(), String> {
        if self.released.take() { wins.iter_mut().try_for_each(|w| self.let_go(w)) } else { Ok(()) }
    }

    /// What still touches means nothing until it was lifted.
    fn let_go(&mut self, w: &mut Win) -> Result<(), String> {
        let mut todo = vec![];
        w.touch.release(&mut todo);
        self.act_touched(w, todo)
    }

    /// Smooth scrolling, in logical units; right and up are positive.
    fn scroll(&self, x: f64, y: f64) {
        let (dx, dy) = ((x / SWIPE_NOTCH) as f32, (y / SWIPE_NOTCH) as f32);
        let precise = self.keyboard.host_caps & INPUT_CAPS_SCROLL != 0;
        self.send([if precise { ClientMsg::Scroll { flags: SCROLL_PRECISE, dx, dy } } else { ClientMsg::MouseWheel { dx, dy } }]);
    }

    /// What a window needs again and again.
    fn look_after(&mut self, w: &mut Win, on_processor: usize) -> Result<(), String> {
        if w.bar.pinned() != self.pinned {
            w.bar.pin(self.pinned, Instant::now());
        }
        w.bar.microphone(self.desk.microphone.as_ref().and_then(|m| m.sign()));
        let asks = w.question.is_some();
        w.window.blacken(self.met && !asks);
        // Not before there is a computer they could go to: GNOME asks the user, on top of the question about pairing.
        // It asks about each window: only the one with the keyboard asks, and not while another's question is on its way.
        if w.window.has_shortcuts() {
            self.shortcuts.got(w.id);
        }
        let want_shortcuts = self.met
            && self.keyboard.captured
            && !asks
            && (w.window.keeps_shortcuts() || self.focus.window == Some(w.id) && self.shortcuts.ask(w.id, Instant::now()));
        if !w.window.keep_shortcuts(want_shortcuts) && want_shortcuts && !std::mem::replace(&mut self.told_shortcuts, true) {
            crate::viewer_log!("this desktop doesn't hand over its shortcuts; keys it uses itself stay here");
        }
        w.look_at_bar(self.held != 0);
        self.point(w);
        if self.live() {
            w.check_pace(self.resolution, on_processor);
        }
        self.observe_size(w);
        w.look |= w.window.take_look_lost();
        if std::mem::take(&mut w.look) { self.show_pointer(w) } else { Ok(()) }
    }

    /// Opens and closes windows so that there are those there should be (`Panes`).
    fn arrange(&mut self, wins: &mut Vec<Win>) -> Result<(), String> {
        let (main, sides) = self.shared.panes(|p| (p.main_open(), p.sides()));
        let full = wins.iter().find(|w| !w.hidden && w.window.full_screen()).map(|w| w.id);
        let before = wins.len();
        for s in &sides {
            let pane = Pane::Side(s.clone());
            if wins.iter().any(|w| w.source.pane == pane) {
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            match Win::open(id, s, &self.shared, "Glide", wins[0].kind, self.pinned, self.post.clone()) {
                Ok(mut w) => {
                    w.touch = wins[0].touch.beside();
                    wins.push(w);
                }
                Err(e) => {
                    crate::viewer_log!("no window for another display: {e}");
                    self.note("A display’s window couldn’t be opened");
                    self.shared.panes(|p| p.close(&pane));
                }
            }
        }
        let other = wins.len() != before || wins[0].hidden == main;
        if let Err(e) = wins[0].hide(!main) {
            // As for any other window: the rest goes on, and the menu can open it again.
            crate::viewer_log!("the main window doesn't come back: {e}");
            wins[0].hide(true)?;
            if !self.shared.panes(|p| p.close(&Pane::Main)) {
                return Err(e);
            }
            self.note("A display’s window couldn’t be opened");
        }
        wins.retain(|w| match &w.source.pane {
            Pane::Side(s) => sides.iter().any(|x| Arc::ptr_eq(x, s)),
            Pane::Main => true,
        });
        if self.desk.windows.set(wins.iter().filter_map(|w| w.window.clipboard().map(|d| (w.id, d))).collect()) {
            self.desk.clipboards.lock().unwrap().current.iter().for_each(Clipboard::look_again);
        }
        // The one in use is gone: what was held there is let go of.
        if self.focus.window.is_some_and(|id| !wins.iter().any(|w| w.id == id && !w.hidden)) {
            self.focus.lost();
            (self.ours, self.held) = (0, 0);
            let release = self.keyboard.on_focus(false);
            self.send(release);
        }
        if !wins.iter().any(|w| !w.hidden && Arc::ptr_eq(&w.tx, &self.tx)) {
            self.tx = wins.iter().find(|w| !w.hidden).unwrap_or(&wins[0]).tx.clone();
        }
        self.named = true;
        if let Some(of) = full.filter(|_| other) {
            self.full = Some((true, of));
        }
        Ok(())
    }

    /// Full screen is for all windows together: each display goes to a monitor so that neighbours stay
    /// neighbours. Those for which there is no monitor stay windows.
    fn full_screen(&self, wins: &[Win], on: bool, of: u32) {
        let shown: Vec<&Win> = wins.iter().filter(|w| !w.hidden).collect();
        if !on || shown.len() < 2 {
            return shown.iter().for_each(|w| w.window.set_full_screen(on, None));
        }
        let here = wins.iter().find(|w| w.id == of).and_then(|w| w.window.monitor());
        let mut monitors: Vec<(String, streams::Rect)> = Desktop::open().map(|(.., d)| d.outputs.iter().filter(|o| o.is_on()).map(|o| (o.name.clone(), o.place())).collect()).unwrap_or_default();
        monitors.sort_by_key(|m| (Some(m.0.as_str()) != here, m.1.x, m.1.y));
        let places = self.shared.panes(|p| p.places());
        let (panes, rects): (Vec<Pane>, Vec<streams::Rect>) = places.into_iter().filter_map(|(p, r)| Some((p, r?))).unzip();
        let on: Vec<Option<usize>> = streams::arrange(&rects, &monitors.iter().map(|m| m.1).collect::<Vec<_>>());
        for w in shown {
            let to = panes.iter().position(|p| *p == w.source.pane).and_then(|i| on[i]);
            w.window.set_full_screen(to.is_some(), to.map(|i| monitors[i].0.as_str()));
        }
    }

    fn come_to_front(&mut self, wins: &mut [Win]) {
        let Some(pane) = self.front.take() else { return };
        let token = wins.iter_mut().find(|w| Some(w.id) == self.focus.window && w.source.pane != pane).and_then(|w| w.window.token());
        if let (Some(t), Some(w)) = (token, wins.iter().find(|w| w.source.pane == pane)) {
            w.window.activate(t);
        }
    }

    fn open_menu(&mut self, w: &mut Win, keyboard: bool) {
        if w.taken() {
            return;
        }
        let release = self.keyboard.on_focus(false);
        self.send(release);
        let items = menu::items(&self.menu_state(w), w.kind.is_card());
        w.menu = Some(OpenMenu::new(items, keyboard, Instant::now()));
        w.bar.hold(true, Instant::now());
        w.look = true;
    }

    fn close_menu(&mut self, w: &mut Win) -> Result<(), String> {
        if w.menu.take().is_none() {
            return Ok(());
        }
        w.bar.hold(false, Instant::now());
        w.look = true;
        if w.question.is_none() && self.focus.window == Some(w.id) {
            let locks = self.keyboard.on_focus(true);
            self.send(locks);
        }
        w.window.show_menu(None)
    }

    fn look_at_menu(&mut self, w: &mut Win) -> Result<(), String> {
        if w.menu.is_none() {
            return Ok(());
        }
        let items = menu::items(&self.menu_state(w), w.kind.is_card());
        let (size, scale) = w.room();
        let Some(m) = &mut w.menu else { return Ok(()) };
        m.renew(items, Instant::now());
        let (p, choice) = m.look((size.0, size.1 - picture::MENU_TOP - 8), scale, Instant::now());
        let Some(choice) = choice else {
            return if p.is_some() { w.window.show_menu(p) } else { Ok(()) };
        };
        self.close_menu(w)?;
        if let Chosen::Command(c) = choice {
            self.run_command(w, c);
        }
        Ok(())
    }

    /// Whether the event was the open menu's.
    fn for_menu(&mut self, w: &mut Win, e: Event) -> Result<bool, String> {
        let Some(m) = &mut w.menu else { return Ok(false) };
        let (corner, size) = {
            let stage = w.window.stage();
            let s = stage.lock().unwrap();
            (s.corner(picture::MENU), s.layers[picture::MENU].size)
        };
        let inside = w.pointer.is_some_and(|(x, y)| (0.0..size.0 as f64).contains(&(x - corner.0 as f64)) && (0.0..size.1 as f64).contains(&(y - corner.1 as f64)));
        match e {
            Event::Focus(_) => {
                self.close_menu(w)?;
                return Ok(false);
            }
            // Beside it: that only closes it, as with any other menu.
            Event::Button(b, true) if !inside => {
                self.ours |= bit(b);
                self.close_menu(w)?;
                return Ok(true);
            }
            Event::Button(b, true) => self.ours |= bit(b),
            Event::Button(b, false) => self.ours &= !bit(b),
            _ => {}
        }
        m.on_event(e, corner, Instant::now());
        Ok(!matches!(e, Event::Dropped | Event::Resized | Event::Locks { .. } | Event::Repeat { .. } | Event::Close))
    }

    fn menu_state(&self, w: &Win) -> MenuState {
        let sh = &self.shared;
        let (all_displays, open_displays) = sh.all_displays();
        let bitrate_preset = self.desk.store.lock().unwrap().config.bitrate_preset;
        let s = MenuState {
            host_name: sh.host_name.lock().unwrap().clone(),
            host_type: *sh.host_type.lock().unwrap(),
            connected: self.live(),
            paused: sh.paused.load(Ordering::Relaxed),
            mode: Some(Mode::Fast),
            bitrate_preset,
            stream_resolution: self.resolution,
            display: *sh.display_info.lock().unwrap(),
            microphone: self.desk.microphone.as_ref().and_then(|m| m.switch()),
            audio_muted: self.sound.as_ref().map(|s| session::Sound::muted(&**s)),
            clipboard_on: self.desk.clipboards.lock().unwrap().sharing.on,
            types_clipboard: sh.takes_typed_text(),
            fullscreen: w.bar.look.fullscreen,
            keyboard_released: !self.keyboard.captured,
            bar_pinned: self.pinned,
            hud: self.stats,
            displays: sh.displays.lock().unwrap().clone(),
            all_displays,
            open_displays,
            ctrl_as_cmd: self.keyboard.ctrl_as_cmd(),
            natural_scrolling: self.natural_scrolling,
            power: sh.power.lock().unwrap().menu(),
            host_update: sh.host_app.lock().unwrap().menu(),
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
    fn look_at_files(&mut self, wins: &mut [Win]) {
        let files = self.desk.files.as_ref();
        if let Some(f) = files {
            let on = f.host_takes_files();
            wins.iter_mut().for_each(|w| w.window.take_files(on && !w.taken()));
        }
        if self.kept_note.elapsed() < NOTE_EVERY {
            return;
        }
        self.kept_note = Instant::now();
        if let Some(line) = self.shared.unsteady().or_else(|| files?.progress(self.host_type())) {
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

    fn show_stats(&mut self, w: &Win, on: bool) {
        self.stats = on;
        self.desk.store.lock().unwrap().update(|c| c.hud = on);
        self.shared.hud_on.store(on || self.measuring, Ordering::Relaxed);
        self.shared.sync_latency_enable();
        self.looked = None;
        w.note(if on { "Stats overlay on" } else { "Stats overlay off" });
    }

    fn look_at_stats(&mut self, wins: &mut [Win]) {
        let now = Instant::now();
        let due = |last: Option<Instant>, every: Duration| last.is_none_or(|t| now.duration_since(t) >= every);
        wins.iter_mut().for_each(|w| w.show_stats(self.stats));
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
            let mut latency = latency.map(|l| l.0);
            for w in wins.iter_mut().filter(|w| !w.hidden) {
                let rates = w.rates();
                // It is measured for the main window's stream.
                let latency = latency.take_if(|_| w.is_main());
                let info = w.source.hud_info(rates, self.sound.as_ref().map(|s| s.hud()), latency, self.keyboard.captured);
                w.tx.send(RenderCmd::Hud(Some(hud::lines(&info))));
            }
        }
    }

    /// The bars and titles say which computer it is, and which of its displays.
    fn label(&self, wins: &mut [Win]) {
        let host = self.shared.host_name.lock().unwrap().clone();
        let waiting = self.shared.status.lock().unwrap().as_deref().map(|s| crate::ui::session::status(s).head);
        let list = self.shared.displays.lock().unwrap().clone();
        let single = self.shared.panes(|p| p.single());
        for w in wins {
            let of = |host: &str| if single {
                displays::bar_label(host, list.as_ref())
            } else {
                let shown = self.shared.panes(|p| p.display_of(&w.source.pane));
                displays::bar_label(host, list.clone().map(|l| DisplayState { streamed: shown, ..l }).as_ref())
            };
            w.bar.look.connected = self.live();
            w.bar.look.label = if self.live() { of(&host) } else { format!("{host} — disconnected") };
            let name = self.shared.name_of(&w.source.pane).filter(|_| !single);
            let title = match (&waiting, name) {
                (Some(line), _) => line.clone(),
                (None, Some(name)) => format!("{name} — {host}"),
                (None, None) => host.clone(),
            };
            w.window.set_title(&format!("{title} — Glide"));
        }
    }

    fn run_command(&mut self, w: &mut Win, c: Cmd) {
        crate::viewer_log!("menu: {}", c.name());
        if let Cmd::Bitrate(rate) = c {
            if rate != self.desk.store.lock().unwrap().config.bitrate_preset {
                self.change(w, Live::Bitrate(rate));
                self.note(&format!("Video bitrate: {}", rate.title()));
            }
            return;
        }
        if let Some(r) = c.stream_resolution() {
            self.resolution = r;
            self.desk.store.lock().unwrap().update(|c| c.set_stream_resolution(r));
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
            Cmd::ToggleMute => self.act(w, Action::ToggleMute),
            Cmd::ToggleMicrophone => {
                if let Some(m) = &self.desk.microphone {
                    m.toggle();
                }
            }
            Cmd::ToggleFullscreen => self.act(w, Action::ToggleFullscreen),
            Cmd::ToggleHud => self.act(w, Action::ToggleHud),
            Cmd::ToggleKeyboard => self.act(w, Action::ToggleKeyboardCapture),
            Cmd::RefreshPicture => self.act(w, Action::RequestKeyframe),
            Cmd::Reconnect => self.act(w, Action::Reconnect),
            Cmd::NextDisplay => self.act(w, Action::NextDisplay),
            Cmd::PrevDisplay => self.act(w, Action::PrevDisplay),
            Cmd::UpdateHost => self.shared.update_host(),
            Cmd::Disconnect => self.pause(true),
            Cmd::Connect => self.pause(false),
            Cmd::ToggleClipboard => self.switch_clipboard(w),
            Cmd::TypeClipboard => self.type_clipboard(w),
            Cmd::SendFiles => {
                let selection = Focused::snapshot(&Windows::new(w.id, w.window.clipboard()));
                self.send_files(move |f| f.send_copied(&selection));
            }
            Cmd::ReceiveFiles => self.act(w, Action::PullFiles),
            Cmd::CancelFiles => self.act(w, Action::CancelFiles),
            Cmd::OpenReceived => {
                if let Some(Err(e)) = self.desk.files.as_ref().map(|f| f.open_folder()) {
                    self.note(&e);
                }
            }
            Cmd::Settings | Cmd::Connections => {
                let token = w.window.token();
                if let Err(e) = session_link::open_app(c == Cmd::Settings, token) {
                    self.note(&format!("Glide’s window couldn’t be opened: {e}"));
                }
            }
            Cmd::PinBar => {
                let on = !self.pinned;
                self.pinned = on;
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
            Cmd::ShowAllDisplays => {
                let on = !self.shared.panes(|p| p.on());
                self.shared.show_all_displays(on, &self.desk.store);
                self.changed = true;
                // The window in use stays, if it can.
                self.front = on.then(|| w.source.pane.clone());
                self.note(if on { "Every display has its own window" } else { "One display at a time" });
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
            c if c == Cmd::TogglePrivacy || c.power().is_some() => {
                if !self.live() {
                    return;
                }
                let host = self.shared.host_name.lock().unwrap().clone();
                let on = *self.shared.host_type.lock().unwrap();
                let (question, chosen) = self.shared.power.lock().unwrap().chosen(c, &host, on);
                match question {
                    Some(q) => self.ask_in_window(w, Question::before(Command::Power(chosen), q, self.focus.window == Some(w.id), Instant::now())),
                    None => self.power(chosen),
                }
            }
            // The menu doesn't offer them.
            _ => {}
        }
    }

    /// Tells the other computer, once that is what the person wants.
    fn power(&self, c: power::Chosen) {
        let m = self.shared.power.lock().unwrap().confirmed(c);
        self.send(m);
    }

    /// Changed in Glide's settings, which has saved them: they hold here at once. This session's copy
    /// of the file follows, so that it doesn't bring the old ones back.
    fn change(&mut self, w: &mut Win, l: Live) {
        let store = |f: &dyn Fn(&mut crate::config::Config)| self.desk.store.lock().unwrap().update(f);
        match l {
            Live::Hud(on) if on != self.stats => self.show_stats(w, on),
            Live::BarPinned(on) => {
                store(&|c| c.bar_pinned = on);
                self.pinned = on;
            }
            Live::StreamResolution(r) => {
                store(&|c| c.set_stream_resolution(r));
                self.resolution = r;
            }
            Live::Bitrate(rate) => {
                store(&|c| c.bitrate_preset = rate);
                if self.live() {
                    self.send([rate.set_mode(Mode::Fast, 0)]);
                }
            }
            Live::CtrlAsCmd(on) => {
                store(&|c| c.ctrl_as_cmd = on);
                let release = self.keyboard.set_ctrl_as_cmd(on);
                self.send(release);
            }
            Live::NaturalScrolling(on) => {
                store(&|c| c.natural_scrolling = on);
                self.natural_scrolling = on;
            }
            Live::AudioMuted(on) if self.sound.as_ref().is_some_and(|s| session::Sound::muted(&**s) != on) => self.act(w, Action::ToggleMute),
            Live::AudioMuted(on) => store(&|c| c.audio_muted = on),
            Live::Controllers(on) => {
                store(&|c| c.controllers = on);
                self.pads.iter().for_each(|p| p.turn(on));
            }
            // Read from the file again when it changes.
            Live::Clipboard(_) | Live::ClipboardSecrets(_) => {}
            Live::Hud(_) | Live::Mode(_) | Live::UsbOff => {}
        }
    }

    fn show_display(&mut self, id: u32, st: &DisplayState) {
        if id != 0 && self.shared.all_displays().0 == Some(true) {
            // It has a window, or gets one.
            self.front = self.shared.panes(|p| p.show(id));
            self.changed = true;
            if self.front.is_none() {
                self.note("No more displays can be shown at the same time");
            }
            return;
        }
        self.send([ClientMsg::SelectDisplay { display_id: id }]);
        self.note(&if id == 0 { "Switching to the main display…".to_string() } else { format!("Switching to “{}”…", st.name(id)) });
    }

    /// The display to the right of the window's, or to the left.
    fn next_display(&mut self, w: &Win, step: i32) {
        if !self.live() {
            return self.note("Not connected");
        }
        let mut st = self.shared.displays.lock().unwrap().clone();
        if let Some(st) = st.as_mut().filter(|_| !w.is_main()) {
            st.streamed = self.shared.panes(|p| p.display_of(&w.source.pane));
        }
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
    fn switch_clipboard(&mut self, w: &mut Win) {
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
            self.act(w, Action::Reconnect);
            return self.note("Clipboard sync on — reconnecting to enable it");
        }
        self.note(if on { "Clipboard sync on" } else { "Clipboard sync off" });
    }

    fn ask_pairing(&mut self, w: &mut Win, r: Request) {
        self.ask_in_window(w, Question::new(r, self.focus.window == Some(w.id), Instant::now()));
    }

    /// Asks in the window. This computer's keys and shortcuts are its own again meanwhile.
    fn ask_in_window(&mut self, w: &mut Win, q: Question) {
        let release = self.keyboard.on_focus(false);
        self.send(release);
        w.question = Some(q);
        if self.close_menu(w).is_err() {
            crate::viewer_log!("the menu couldn't be closed");
        }
        w.look = true;
    }

    fn look_at_question(&mut self, w: &mut Win) -> Result<(), String> {
        let (size, scale) = w.room();
        // The connection it is about.
        let stands = |c: &Command| match c {
            Command::Power(c) => self.live() && self.shared.power.lock().unwrap().stands(*c),
            Command::Type(_, connection) => self.shared.connection() == Some(*connection),
        };
        let over = w.question.as_ref().is_some_and(|q| q.over(stands));
        let Some(q) = &mut w.question else { return Ok(()) };
        // The other computer may have ended it: that isn't the user's no.
        let look = if over { None } else { Some(q.look(size, scale, Instant::now())) };
        if let Some(ask::Look { picture, answer: None }) = look {
            return if picture.is_some() { w.window.show_question(picture) } else { Ok(()) };
        }
        let command = w.question.take().and_then(|q| q.command());
        w.window.show_question(None)?;
        let answer = look.and_then(|l| l.answer);
        // Asking again every few seconds would be no answer to a no.
        if answer == Some(false) && command.is_none() {
            return Err("Not paired.".into());
        }
        let locks = self.keyboard.on_focus(self.focus.window.is_some());
        self.send(locks);
        w.look = true;
        match command.filter(|_| answer == Some(true)) {
            Some(Command::Power(c)) => self.power(c),
            Some(Command::Type(text, connection)) => self.start_typing(text, w.id, connection),
            None => {}
        }
        Ok(())
    }

    fn show_pointer(&self, w: &mut Win) -> Result<(), String> {
        let (image, visible) = {
            let cursor = self.shared.cursor.lock().unwrap();
            (cursor.image(), cursor.visible)
        };
        let look = match &image {
            // While there is no connection, or nothing to point at, it is this computer's own.
            _ if !self.live() || w.taken() || w.on_bar || !self.shared.host_screen.lock().unwrap().input => Pointer::Arrow,
            _ if !visible => Pointer::Hidden,
            Some((_, c)) => {
                let stage = w.window.stage();
                let s = stage.lock().unwrap();
                // As big as in the video.
                let zoom = s.place.w as f64 * s.scale as f64 / picture::SCALE_ONE as f64 / s.place.src.0.max(1.0);
                Pointer::Shape(c, if zoom > 0.0 { zoom.clamp(0.25, 4.0) } else { 1.0 })
            }
            None => Pointer::Arrow,
        };
        w.window.set_pointer(look)
    }

    /// Puts the other computer's pointer where this one is on the picture. Not only when it moves:
    /// connecting and another window size put another part of the picture under it.
    fn point(&self, w: &mut Win) {
        let Some(at) = w.at(self.held != 0).filter(|at| self.live() && w.pointed != Some(*at)) else { return };
        // Without a picture yet there is nothing to point at.
        if let Some(m) = w.source.pointer(at.0, at.1) {
            w.pointed = Some(at);
            self.send([m]);
        }
    }

    fn observe_size(&self, w: &mut Win) {
        if w.is_main() {
            *self.shared.screen.lock().unwrap() = w.screen(self.resolution);
            self.shared.tell_screen();
        }
        if w.observe_size(self.resolution) && !w.is_main() {
            // Now its stream can start.
            self.shared.panes(|_| ());
        }
    }

    /// How many pictures a second the host sends holds for all displays: as many as the monitors show,
    /// unless this computer can't keep up with that.
    fn check_rate(&mut self, wins: &[Win]) {
        let all = wins.iter().filter(|w| !w.hidden).map(Win::fps);
        let fps = all.clone().filter(|w| w.1).map(|w| w.0).min().or(all.map(|w| w.0).max()).unwrap_or(self.asked_fps);
        self.shared.view.lock().unwrap().2 = fps;
        if self.live() && std::mem::replace(&mut self.asked_fps, fps) != fps {
            let rate = self.desk.store.lock().unwrap().config.bitrate_preset;
            self.send([rate.set_mode(Mode::Fast, fps)]);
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
        // The clipboard can fail before the window says “Connected”. Show this afterwards.
        if !at_once && self.met && all.warn() {
            self.note("Glide can’t sync the clipboard on this desktop");
        }
    }

    /// Tells the host a window's size once it has settled; else how long that takes.
    fn check_size(&self, w: &Win, now: Instant) -> Option<Duration> {
        if !self.live() {
            return None;
        }
        match w.new_size(now) {
            Poll::Idle => None,
            Poll::Wait(d) => Some(d),
            Poll::Send(size) if w.is_main() => {
                crate::viewer_log!("view size: {}x{}", size.0, size.1);
                self.shared.send_view(size);
                None
            }
            Poll::Send((view_w, view_h)) => {
                // A stream that doesn't run hears it when it starts.
                if let Some(m) = w.source.about(ClientMsg::ViewSize { view_w, view_h }) {
                    crate::viewer_log!("view size: {view_w}x{view_h}");
                    *w.source.feed().sent_view.lock().unwrap() = (view_w, view_h);
                    self.send([m]);
                }
                None
            }
        }
    }

    /// The keyboard came to a window, or left it. From one of Glide's windows to the next a finger stays
    /// down and controllers play on; held keys and buttons are let go of.
    fn on_focus(&mut self, w: &mut Win, on: bool) {
        self.typing.forget_held();
        let held = self.held != 0 || self.keyboard.holds();
        let ends = if on { self.focus.came(w.id, held) } else { self.focus.went(w.id, held, Instant::now()) };
        if ends {
            (self.ours, self.held) = (0, 0);
            let release = self.keyboard.on_focus(false);
            self.send(release);
        }
        if let Some(f) = &self.desk.files {
            f.copied.set_keyboard(on);
            // Files copied meanwhile are announced now, if they are still on the clipboard.
            if let Some(c) = self.desk.clipboards.lock().unwrap().current.as_ref().filter(|_| on) {
                c.look();
            }
        }
        if on {
            self.tx = w.tx.clone();
            self.shared.panes(|p| p.focus(w.source.pane.clone()));
            // While something of Glide's own is open in it, that has the keys.
            let m = self.keyboard.on_focus(!w.taken());
            self.send(m);
        }
    }

    fn on_event(&mut self, w: &mut Win, e: Event) -> Result<(), String> {
        match e {
            Event::Finger(f) => {
                w.moment.push(f);
                return Ok(());
            }
            Event::Touched | Event::Pen(..) => return self.touched(w, e),
            _ => {}
        }
        if let Event::Pointer(at) = e {
            w.pointer = at;
            if at.is_none() {
                // The next window may have moved it since.
                w.pointed = None;
            }
            w.look_at_bar(self.held != 0);
        }
        if let Some(q) = &mut w.question {
            let corner = w.window.stage().lock().unwrap().corner(picture::QUESTION);
            q.on_event(e, corner, Instant::now());
            if !matches!(e, Event::Focus(_) | Event::Pointer(_) | Event::Dropped | Event::Resized | Event::Locks { .. } | Event::Repeat { .. } | Event::Close) {
                return Ok(());
            }
        }
        if self.for_menu(w, e)? {
            return Ok(());
        }
        let pressed = match e {
            Event::Key(key, down) if self.focus.window == Some(w.id) => Some((key.code, down)),
            Event::Button(b, down) => Some((u32::MAX - u32::from(b), down)),
            _ => None,
        };
        if pressed.is_some_and(|(what, down)| self.stops_typing(what, down)) {
            return Ok(());
        }
        match e {
            Event::Finger(_) | Event::Touched | Event::Pen(..) => {}
            Event::Close => w.closing = true,
            Event::Dropped => {
                if let Some(d) = w.window.take_drop() {
                    self.send_files(|f| f.send_dropped(d.read()?));
                }
            }
            Event::Resized => {
                self.observe_size(w);
                w.look = true;
            }
            Event::Focus(on) => self.on_focus(w, on),
            // It went to another window of Glide's meanwhile.
            Event::Key(..) if self.focus.window != Some(w.id) => {}
            Event::Key(Key { sym: 0xFF0D | 0xFF8D, .. }, true) if self.idle() && !self.keyboard.modifier_held() => self.pause(false),
            Event::Key(key, down) => {
                let out = self.keyboard.on_key(key, down, Instant::now());
                self.key(w, out);
                self.send(self.keyboard.after_key(key, down));
            }
            Event::Locks { caps, num, scroll } => {
                let m = self.keyboard.on_locks(caps, num, scroll);
                self.send(m);
            }
            Event::Repeat { rate, delay } => {
                (self.keyboard.rate, self.keyboard.delay) = (rate.max(0) as u32, Duration::from_millis(delay.max(0) as u64));
            }
            Event::Pointer(_) => self.point(w),
            Event::Button(button, true) if self.held == 0 && w.on_bar => {
                self.ours |= bit(button);
                if button == 0 && w.bar.press() == Some(Part::Menu) {
                    self.open_menu(w, false);
                }
            }
            Event::Button(button, false) if self.ours & bit(button) != 0 => {
                self.ours &= !bit(button);
                match w.bar.lift().filter(|_| button == 0) {
                    Some(Part::Fullscreen) => self.act(w, Action::ToggleFullscreen),
                    Some(Part::Minimize) => w.window.minimize(),
                    Some(Part::Close) => w.closing = true,
                    _ => {}
                }
            }
            Event::Button(0, true) if self.idle() => {
                self.ours |= bit(0);
                self.pause(false);
            }
            Event::Button(button, down) => {
                if down {
                    self.held |= bit(button);
                }
                // Let go of where it was dragged to, which may be another display.
                self.point(w);
                if !down {
                    self.held &= !bit(button);
                }
                self.send([ClientMsg::MouseButton { button, down }]);
            }
            Event::Wheel(..) | Event::Swipe(..) if w.on_bar => {}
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

    fn key(&mut self, w: &mut Win, o: Outcome) {
        match o {
            Outcome::Nothing => {}
            Outcome::Send(m) => self.send([m]),
            Outcome::Do(a) => self.act(w, a),
            Outcome::Volume(v) => sound::change_volume(v),
        }
    }

    fn act(&mut self, w: &mut Win, a: Action) {
        match a {
            Action::ToggleFullscreen => self.full = Some((!w.window.full_screen(), w.id)),
            Action::ToggleKeyboardCapture => {
                let m = self.keyboard.toggle_capture();
                self.send(m);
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
            Action::ToggleHud => self.show_stats(w, !self.stats),
            Action::RequestKeyframe => self.send(w.source.about(ClientMsg::RequestKeyframe)),
            Action::OpenMenu => self.open_menu(w, true),
            Action::NextDisplay => self.next_display(w, 1),
            Action::PrevDisplay => self.next_display(w, -1),
            Action::Reconnect if self.idle() => self.pause(false),
            Action::Reconnect => {
                let current = self.shared.sender.lock().unwrap().clone();
                let Some(s) = current else {
                    self.shared.wake_session();
                    return self.note("Not connected — retrying");
                };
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

    fn on_news(&mut self, wins: &mut [Win], n: News) -> Result<(), String> {
        match n {
            News::Session(e) => {
                if matches!(e, session::Event::Connected | session::Event::Disconnected) {
                    wins.iter_mut().try_for_each(|w| self.let_go(w))?;
                }
                self.on_session(wins, e);
            }
            News::Decoder(id, c) => {
                self.desk.hevc.fetch_and(c.hevc, Ordering::Relaxed);
                if let Some(w) = wins.iter_mut().find(|w| w.id == id) {
                    w.decodes_with(c);
                }
            }
            News::PictureEnded(id, r) => match wins.iter_mut().find(|w| w.id == id) {
                Some(w) if w.is_main() => return r.and(Err("the picture ended".into())),
                Some(w) => {
                    crate::viewer_log!("a display's picture ended: {}", r.err().unwrap_or_default());
                    self.note("A display’s window had to be closed");
                    w.closing = true;
                }
                // It was closed.
                None => {}
            },
            News::Pair(r) => {
                let i = wins.iter().position(|w| !w.hidden).unwrap_or(0);
                self.ask_pairing(&mut wins[i], r);
            }
            News::Note(text) => self.note(&text),
            News::Type(id, connection, text) => {
                // Not if something was pressed since, or another text was chosen.
                if self.to_type.take_if(|t| *t == (id, connection)).is_none() || self.shared.connection() != Some(connection) {
                    return Ok(());
                }
                let Some(w) = wins.iter_mut().find(|w| w.id == id && !w.taken()) else { return Ok(()) };
                let host = self.shared.host_name.lock().unwrap().clone();
                match text.map(|t| (t.question(&host), t)) {
                    Err(why) => self.note(&why),
                    Ok((None, t)) => self.start_typing(t, id, connection),
                    Ok((Some(q), t)) => {
                        let focused = self.focus.window == Some(id);
                        self.ask_in_window(w, Question::before(Command::Type(t, connection), q, focused, Instant::now()));
                    }
                }
            }
            News::Microphone(note) => {
                // (`look_after` shows it in every window.)
                if let Some(t) = note {
                    self.note(&t);
                }
            }
            News::Wish(wish) => {
                let i = wins.iter().position(|w| Some(w.id) == self.focus.window).or_else(|| wins.iter().position(|w| !w.hidden)).unwrap_or(0);
                match wish {
                    Wish::Focus(token) => wins[i].window.bring_forward(token),
                    Wish::Settings(all) => all.into_iter().for_each(|l| self.change(&mut wins[i], l)),
                    Wish::Quit => self.quit = true,
                }
            }
            News::File(n) => {
                if let Some((text, log)) = files::told(n, self.host_type()) {
                    crate::viewer_log!("files: {log}");
                    self.note(&text);
                }
            }
        }
        Ok(())
    }

    fn on_session(&mut self, wins: &mut [Win], e: session::Event) {
        use session::Event as E;
        let mut look = || wins.iter_mut().for_each(|w| w.look = true);
        match e {
            E::Title | E::Displays => {}
            E::Panes => self.changed = true,
            E::Connected => {
                self.met = true;
                look();
                wins.iter_mut().for_each(|w| w.pointed = None);
                self.meet_host(wins);
                // What it was told in its ClientHello.
                self.asked_fps = self.shared.view.lock().unwrap().2;
                let host = self.shared.host_name.lock().unwrap().clone();
                let known = self.shared.just_known.lock().unwrap().take();
                self.note(&if self.shared.just_paired.lock().unwrap().take().is_some() { format!("Paired with {host}") } else { known.unwrap_or_else(|| format!("Connected to {host}")) });
            }
            E::Disconnected => {
                look();
                self.changed = true;
            }
            E::Cursor => return look(),
            // Both may come before the connection counts as made.
            E::InputCaps | E::HostType => self.meet_host(wins),
            E::TextMissing => {
                if self.typing.missed() {
                    self.note(typing::MISSING);
                }
            }
            // The session shows the card and holds the input back.
            E::HostScreen => {
                look();
                // Where it has been meanwhile wasn't sent.
                wins.iter_mut().for_each(|w| w.pointed = None);
                let screen = *self.shared.host_screen.lock().unwrap();
                if let Some(note) = screen.note(*self.shared.host_type.lock().unwrap(), true) {
                    self.note(&note);
                }
            }
            E::NotLocked if self.live() => {
                // In the window in use, like the pairing.
                let i = wins.iter().position(|w| Some(w.id) == self.focus.window).or_else(|| wins.iter().position(|w| !w.hidden)).unwrap_or(0);
                let host = self.shared.host_name.lock().unwrap().clone();
                let asked = self.shared.power.lock().unwrap().not_locked(&host);
                if let Some((q, chosen)) = asked.filter(|_| wins[i].question.is_none()) {
                    let focused = self.focus.window == Some(wins[i].id);
                    self.ask_in_window(&mut wins[i], Question::before(Command::Power(chosen), q, focused, Instant::now()));
                }
            }
            E::NotLocked => {} // the note says it
            E::PairingNotSaved(text) => {
                eprintln!("{text}");
                self.note("The pairing couldn’t be saved");
            }
        }
        self.named = true;
    }

    /// The keyboard follows what the host has said about itself so far. One that doesn't is a Mac.
    fn meet_host(&mut self, wins: &mut [Win]) {
        let host = *self.shared.host_type.lock().unwrap();
        let release = self.keyboard.on_host(host.unwrap_or(HostType::Mac));
        self.send(release);
        self.keyboard.host_caps = self.shared.input_caps.load(Ordering::Relaxed);
        wins.iter_mut().for_each(|w| w.touch.set_host(self.keyboard.host_caps));
        self.pads.iter().for_each(|p| p.host_type(host));
        self.send(self.keyboard.lock_state());
    }
}

fn bit(button: u8) -> u8 {
    1 << (button & 7)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CAP_FILES, CAP_VIEWER_FILE_CLIP};

    #[test]
    fn warns_once_only_when_clipboard_sharing_is_on() {
        let mut all = Clipboards { unavailable: true, ..Clipboards::default() };
        assert!(!all.warn());
        all.sharing.on = true;
        assert!(all.warn());
        assert!(!all.warn());
        all.end();
        all.unavailable = true;
        assert!(!all.warn());
    }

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
        assert_eq!(codec_caps(card, true, true, CAP_FILES | CAP_VIEWER_FILE_CLIP, true), CAP_GAMEPADS | CAP_POINTER_INPUT | CAP_POWER | CAP_FILES | CAP_VIEWER_FILE_CLIP | CAP_H264_420 | CAP_HEVC_420 | CAP_INPUT_EXT | CAP_HOST_STATE | CAP_CLIPBOARD | CAP_DISPLAYS | CAP_STREAMS | CAP_UDP_VIDEO | CAP_AUDIO_PCM | CAP_AUDIO_OPUS | CAP_MICROPHONE);
        assert_eq!(codec_caps(none, false, false, 0, false), CAP_POINTER_INPUT | CAP_POWER | CAP_H264_420 | CAP_INPUT_EXT | CAP_HOST_STATE | CAP_CLIPBOARD | CAP_DISPLAYS | CAP_STREAMS | CAP_MICROPHONE);
        assert_eq!(resolution(StreamResolution::Window, card.kind), StreamResolution::Window);
        for r in StreamResolution::ALL {
            assert_eq!(resolution(r, none.kind), StreamResolution::Max1920);
        }
    }
}

//! One streaming session, without anything platform-specific: ServerHello, then the receiver
//! thread (input, Ping → Pong, ViewSize / RequestKeyframe / SetMode → video), the video sender
//! (encrypts and writes VideoConfig / VideoFrame in order), the platform's cursor task, and the
//! video loop on this thread. The platform supplies the picture, the encoder, the input and the
//! cursor through [`Platform`]: `host::win::session` and `host::linux`.
//!
//! - Frames are encoded on changes, keyframe requests, new configurations and bounded idle
//!   refreshes, at most `max_fps` per second, paced from each frame's scheduled time
//!   (`video::next_frame_due`).
//! - Capture and encode overlap with the network. At most `MAX_QUEUED` messages wait for the sender
//!   thread; while it is that far behind nothing new is encoded, so captures collapse into the
//!   latest one (latest frame wins).
//! - Keyframe requests carry a generation; a keyframe only answers the requests made before its
//!   input was submitted, so a request arriving meanwhile isn't lost.
//! - ViewSize changes are debounced (`VIEW_DEBOUNCE`; the first one applies at once), so a window
//!   being resized doesn't rebuild the encoder for every step.
//! - An encoder that fails at runtime is re-created, and capture that is lost starts again.
//! - Where the platform can list its displays, the viewer picks the one to stream (`displays`,
//!   PROTOCOL.md §3.5). The list is read again every `DISPLAYS_EVERY`.
//! - Where the viewer can take it, the frames go over UDP (`udp`, PROTOCOL.md §9): everything else,
//!   the configurations included, stays on TCP. The path has its own pacing and picks the bitrate.
//! - A viewer that can show it gets hybrid mode where the platform has a 4:4:4 encoder (`sharp`,
//!   PROTOCOL.md §3.1): frames say which areas they update, and once the screen settles one sharp
//!   picture follows. Without one the stream goes on as it is.
//! - Where the platform can, the display gets the mode that suits the viewer's screen (`fit`, §3.3),
//!   before its capture starts.
//! - What the screen shows (a prompt or lock screen the viewer can't use) is checked every
//!   `SCREEN_EVERY` and told to the viewer (PROTOCOL.md §3.7).
//! - A viewer that shows every display at once (PROTOCOL.md §13) gets each other one from a video loop
//!   of its own (`streams`).

mod streams;
mod waiting;
#[cfg(test)]
pub use waiting::Waiting;

use super::audio::{AudioOut, AudioSwitch};
use super::auth::Authed;
use super::clipboard::{viewer_takes, ClipOptions, ClipSwitch, ClipSync};
use super::displays::SessionDisplays;
use crate::files::kept::Who;
use super::files::{Ending, FileDesk, FileOptions, SessionFiles, SessionInfo};
use super::fit::keeper::{note_remote_input, Keeper};
use super::fit::task::{FitTask, Step};
use super::fit::ViewerScreen;
use super::gate::{Allows, Gate};
use super::input::PxRect;
use super::lines::{Learned, Line};
use super::log;
use super::microphone::Microphone;
use super::pads::{PadDesk, SessionPads};
use super::person::{Person, Visitor};
use super::power::{PowerDesk, SessionPower, Switches};
use super::screen::{Screen, ScreenState};
use super::share::{Limit, Share};
use super::sharp::{size_limit, Finished, Hybrid, NoSharp};
use super::stream::{dispatch_permitted, sender, Action, InputEvent, RecordReader, SessionSlot, StreamAction};
use super::udp::{FromViewer, SessionUdp, Todo, UdpOptions};
use super::updates::HostUpdates;
use super::video::{choose_codec, default_bitrate_kbps, encode_size, next_frame_due, video_config};
use super::video_log::{why, VideoLog};
use crate::audio::wire::{SoundMsg, SOUND_CAPS_MICROPHONE, SOUND_CAPS_OPUS};
use crate::cloud::audit::AuditQueue;
use crate::net::{Closed, Sender};
use crate::protocol::{ClipboardData, ClipboardPrivacy, Codec, FolderMsg, HostMsg, HostType, MacDisplay, Mode, Rect, VideoConfig, CAP_AUDIO_OPUS, CAP_AUDIO_PCM, CAP_CLIPBOARD, CAP_CLIPBOARD_PRIVACY, CAP_CLIPBOARD_SWITCH, CAP_DISPLAYS, CAP_HEVC_444, CAP_MICROPHONE, CAP_POINTER_INPUT, FRAME_FLAG_KEYFRAME, FRAME_FLAG_REFRESH, FRAME_FLAG_SHARP, PROTOCOL_VERSION};
use crate::streams::CAP_STREAMS;
use crate::udp::TcpLine;
use crate::util::now_us;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use streams::{Link, Streams, Threads};

pub struct SessionOpts {
    pub host_name: String,
    /// Fixed bitrate (kbps) from the command line; None = automatic.
    pub bitrate_kbps: Option<u32>,
    pub clipboard: ClipOptions,
    /// Send what this computer plays.
    pub audio: bool,
    /// Take the viewer's microphone when it offers it.
    pub microphone: bool,
    pub files: FileOptions,
    pub udp: UdpOptions,
    /// Hands the meeting point over between paired computers (§3.9). None = says nothing about it.
    pub handover: Option<crate::away::settings::Handover>,
    /// Present the viewer's game controllers.
    pub pads: bool,
    pub slot: Arc<SessionSlot>,
    /// Fits the display to the viewer; None = this computer can't.
    pub fit: Option<Arc<Keeper>>,
    pub person: Arc<dyn Person>,
    /// The power commands and the privacy screen: what the person here allows, asked each time.
    pub power: Switches,
    /// Who updates Glide here, and how a viewer asks for it.
    pub updates: Option<Arc<HostUpdates>>,
}

/// The display being streamed.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputInfo {
    pub name: String,
    /// In desktop coordinates, physical pixels wide and high.
    pub rect: PxRect,
    /// 1.0 = 96 dpi.
    pub scale: f32,
}

/// What to encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodeParams {
    pub width: u32,
    pub height: u32,
    pub codec: Codec,
    pub kbps: u32,
    pub fps: u32,
    /// `Fast`: 4:2:0. `Sharp`: every frame in 4:4:4 (`codec` is HEVC). `Hybrid`: 4:2:0, and `sharpen`
    /// is called now and then; both must give a color the same values.
    pub mode: Mode,
}

/// One access unit, Annex-B, parameter sets in front of every keyframe.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    /// A repeat of unchanged content, with the original capture time (§3).
    pub refresh: bool,
    /// Capture time of its picture and keyframe request generation, as given to `encode`.
    pub capture_us: u64,
    pub request_gen: u64,
}

/// Why a pipeline can't go on as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Capture is gone: build a new pipeline.
    Lost(String),
    /// The display has another size, place or scale: build a new pipeline.
    Moved,
    /// There is a new picture (with its capture time), of another size: configure again.
    Resized(u64),
    /// Only the encoder (or what feeds it) failed: configure again. Logged as it is.
    Encoder(String),
}

/// Capture → convert → encode for one display. Used from the video thread only.
pub trait Pipeline {
    fn output(&self) -> OutputInfo;
    /// The captured display's id in `Platform::displays`; None where that lists nothing.
    fn display(&self) -> Option<u32> {
        None
    }
    /// (Re)builds what depends on `p`. The next encoded frame is a keyframe. `Fault::Encoder` = no
    /// encoder for this codec works.
    fn configure(&mut self, p: &EncodeParams) -> Result<(), Fault>;
    /// Changes the running encoder's bitrate, without a keyframe. False = it can't: the session
    /// builds a new encoder instead, but seldom.
    fn set_bitrate(&mut self, _kbps: u32) -> bool {
        false
    }
    /// Waits up to `timeout` for a new picture. Some = there is one, with its capture time.
    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, Fault>;
    /// How many changes of the screen the last picture from `acquire` has besides its own, because
    /// they came too fast to be captured one by one. For the log.
    fn merged(&self) -> u32 {
        0
    }
    /// Where the last picture from `acquire` differs from the one before it, in encoded pixels.
    /// Larger areas than that do no harm, missing ones do; alignment and margins are added later.
    /// Empty = nowhere, None = perhaps everywhere. Asked in hybrid mode only.
    fn changed(&self) -> Option<Vec<Rect>> {
        None
    }
    /// Encodes the latest picture; what came out (perhaps of earlier ones) is added to `out`, also
    /// when it fails after that. Returns when it started; None = the encoder is still busy, try again.
    fn encode(&mut self, keyframe: bool, capture_us: u64, request_gen: u64, out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault>;
    /// Nothing to encode now: collects what the encoder finished late, as `encode` does.
    fn idle(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), Fault>;
    /// Fast mode, with the screen and sender idle. Like `encode`, but only if the
    /// platform has a quality refresh due for the last picture.
    fn refresh(&mut self, _out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault> {
        Ok(None)
    }
    /// Hybrid mode: starts to encode the latest picture as one HEVC 4:4:4 keyframe, of about `limit`
    /// bytes at most, with an encoder of its own. It may take its time on another thread: `acquire`
    /// and `encode` go on meanwhile, and `sharpened` returns it. Not called again before that.
    fn sharpen(&mut self, _limit: usize) -> Result<(), NoSharp> {
        Err(NoSharp::Failed("not implemented".into()))
    }
    /// The picture `sharpen` started, once: Annex-B with its parameter sets. None = not finished.
    /// Doesn't wait. `configure` ends one that isn't finished.
    fn sharpened(&mut self) -> Result<Option<Vec<u8>>, NoSharp> {
        Ok(None)
    }
}

/// Whether this computer takes the viewer's input now.
#[derive(Clone, Copy, Default)]
pub struct Hold {
    /// It has to wait, for a few seconds at most. The session doesn't.
    pub on: bool,
    /// Another number: what waited before was meant for a desktop that is locked now, and only releases count.
    pub turn: u32,
    /// Only because text is being typed (`typist`): the pointer moves on, and `ReleaseAll` stops it.
    pub types: bool,
}

/// The viewer's input, applied to this computer. Nothing here may wait: the picture would, too.
pub trait InputSink: Send {
    /// Prepare the thread that receives the viewer's input.
    fn start_input_thread() {}
    fn handle(&mut self, ev: &InputEvent);
    fn hold(&self) -> Hold {
        Hold::default()
    }
    /// `hold` has begun; asked once. Releases the keys that would go on typing or acting (`Held::typing`): their
    /// own release has to wait. After that nothing goes to the desktop until it is over.
    fn hold_begins(&mut self) {}
    /// The input extensions `handle` applies (`protocol::INPUT_CAPS_*`, §3.6).
    fn caps(&self) -> u32 {
        0
    }
    /// Whether it applies touch and pen (`INPUT_CAPS_TOUCH`, `INPUT_CAPS_PEN`, §3.10). Asked once, if the viewer
    /// knows them.
    fn pointer_caps(&self) -> u32 {
        0
    }
    /// Capture runs (again), on this display: input works again if it was refused.
    fn set_output(&mut self, out: &OutputInfo);
    /// The pointer goes to a place (0..=1) on this display, which is sent next to the main one.
    /// `fresh`: it was captured (again) since the last time.
    fn move_on(&mut self, _out: &OutputInfo, _fresh: bool, _x: f32, _y: f32) {}
    /// Touch or pen (§3.10) on this display, which is sent next to the main one as `stream` (§13). There is one
    /// set of finger numbers and one pen for all of them.
    fn point_on(&mut self, _stream: u8, _out: &OutputInfo, _ev: &InputEvent) {}
    /// That display isn't sent any more, or has another place now: cancels what touches there, and nothing else.
    fn leave(&mut self, _stream: u8) {}
    /// The desktop is back after a screen that refuses input.
    fn recover(&mut self) {}
    /// Asked every `SCREEN_EVERY`: repeats releases that didn't get through, if there are any.
    fn retry_due(&mut self) {}
    /// Nothing has come from the viewer for `VIEWER_SILENT`; asked again and again while that lasts.
    /// Releases the keys that would go on typing or acting (`Held::typing`).
    fn viewer_silent(&mut self) {}
    /// Not all of a typed text was seen where it went, and nobody stopped it. Asked every `SCREEN_EVERY`; true once for
    /// each text (§3.6).
    fn text_missing(&mut self) -> bool {
        false
    }
    /// The session is over: releases everything the viewer held.
    fn finish(&mut self);
}

/// The running cursor task: sends CursorPos and CursorShape by itself. Dropping it ends the task
/// and waits for it.
pub trait CursorTask {
    fn set_output(&self, out: &OutputInfo);
    /// Encoded / native pixels, at most 1.
    fn set_scale(&self, scale: f32);
    /// The displays sent next to the main one now: stream number, display, and scale as above. Where
    /// the pointer isn't in their pictures, its position on them goes to their streams (§13). `main`:
    /// the main one is sent too.
    fn set_others(&self, _main: bool, _others: Vec<(u8, OutputInfo, f32)>) {}
}

/// The running clipboard sync: it sends what is copied here by itself (`ClipSync`). Dropping it ends
/// the sync; what the viewer copied stays on the clipboard.
pub trait ClipboardTask: Send + Sync {
    /// Whether it follows `ClipboardSwitch` (`switched`).
    const SWITCHES: bool = false;
    fn apply(&self, d: ClipboardData, privacy: ClipboardPrivacy);
    /// The viewer turned sync off or on: call `ClipSync::switched` soon. What `apply` got before and
    /// didn't put on the clipboard yet is dropped.
    fn switched(&self) {}
}

/// For a platform without one.
impl ClipboardTask for std::convert::Infallible {
    fn apply(&self, _: ClipboardData, _: ClipboardPrivacy) {
        match *self {}
    }
}

/// What this computer can do for a viewer that shows every display at once (§13).
#[derive(Clone, Copy, Debug)]
pub struct More {
    /// Displays next to the main one.
    pub streams: u8,
    /// Encoded, for all of them together. Asked when the viewer opens one.
    pub pixels_per_second: fn() -> u64,
}

impl More {
    /// Four 4K displays at 60 fps.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub const GRAPHICS_CARD: u64 = 2_000_000_000;

    /// One processor thread. Measured with `the_speed_of_one_core` (`linux/encode.rs`, x264 as Glide uses it):
    /// 35 to 51 million on a server processor of 2014 with all its threads busy. Newer ones do more.
    pub const PER_CORE: u64 = 40_000_000;

    pub fn on_the_processor() -> u64 {
        Self::PER_CORE * crate::util::cores() as u64
    }
}

/// Starts the capture of one display, on the thread that calls it and as often as needed.
pub type Capture<T> = Box<dyn Fn() -> Result<T, String> + Send>;

pub trait Platform {
    type Pipeline: Pipeline + 'static;
    type Input: InputSink + 'static;
    type Cursor: CursorTask;
    type Clipboard: ClipboardTask + 'static;
    /// Captures what this computer plays into an `AudioOut`. Dropping it ends that.
    type Sound;
    fn hevc_available(&self) -> bool;
    /// This computer can encode HEVC 4:4:4: offer the hybrid and sharp modes. Quick, as it runs before
    /// ServerHello; what turns out not to work later is `NoSharp` or `Fault::Encoder`.
    fn hevc444_available(&self) -> bool {
        false
    }
    /// The displays the viewer can choose from, in any order, with ids that stay the same while a
    /// display is connected. None = no choice here. Asked every `DISPLAYS_EVERY` on the video
    /// thread, so it has to be quick when nothing changed.
    fn displays(&self) -> Option<Vec<MacDisplay>> {
        None
    }
    /// After a display refresh, does the running capture still map to the same desktop pixels?
    fn capture_current(&self, _pipe: &Self::Pipeline) -> bool {
        true
    }
    /// What `SessionOpts::fit` calls `display` (an id from `displays`); None = there is no display.
    fn device(&self, _display: Option<u32>) -> Option<String> {
        None
    }
    /// The display that would be streamed now without a choice. Quick: it runs before ServerHello.
    fn output(&self) -> Result<OutputInfo, String>;
    const TYPE: HostType;
    /// The stream shows the lock screen, and input reaches it: the viewer can unlock.
    fn lock_usable(&self) -> bool {
        false
    }
    /// Whether somebody at this computer has to allow the session, and has. `pipeline` asks them.
    fn gate(&self) -> Gate {
        Gate::default()
    }
    /// What the screen shows now. Asked every `SCREEN_EVERY`.
    fn screen(&self) -> Screen {
        Screen::Desktop
    }
    /// Whether what `screen` just said is certain, so that the viewer may rely on it (PROTOCOL.md §3.7).
    fn knows_screen(&self, _said: Screen) -> bool {
        false
    }
    /// Whether this computer is locked, for its clipboard.
    fn lock(&self) -> crate::lock::Ask;
    /// Captures `display` (an id from `displays`), or the main one if that is None.
    fn pipeline(&self, display: Option<u32>) -> Result<Self::Pipeline, String>;
    /// None = only one display at a time.
    fn more(&self) -> Option<More> {
        None
    }
    /// Captures `display` next to the one from `pipeline`. Unlike that, it fails rather than show
    /// another one.
    fn another(&self, _display: u32) -> Option<Capture<Self::Pipeline>> {
        None
    }
    fn input(&self, out: &OutputInfo) -> Self::Input;
    fn cursor(&self, tx: Sender, out: &OutputInfo, scale: f32) -> Result<Self::Cursor, String>;
    /// Starts clipboard sync (`ClipSync::start`), or says why this desktop has none. None = this
    /// platform's host has none yet.
    fn clipboard(&self, sync: ClipSync) -> Result<Option<Self::Clipboard>, String>;
    /// File transfer; None = this platform's host has none yet.
    fn files(&self) -> Option<Arc<dyn FileDesk>> {
        None
    }
    /// Game controllers; None = this kind of computer offers no way to present them.
    fn pads(&self) -> Option<Arc<dyn PadDesk>> {
        None
    }
    /// What shows administrator prompts and the lock screen (PROTOCOL.md §10).
    #[cfg(any(test, feature = "secure-screens"))]
    fn broker(&self) -> Option<Arc<dyn crate::secure::agent::Broker>> {
        None
    }

    /// Power commands and the privacy screen; None = this platform's host has none yet.
    fn power(&self) -> Option<Arc<dyn PowerDesk>> {
        None
    }
    /// As `clipboard`, for sound.
    fn sound(&self, out: AudioOut) -> Result<Option<Self::Sound>, String>;
    /// How to add the viewer's microphone to this system. None = that can't be done here.
    fn microphone(&self) -> Option<super::microphone::Open> {
        None
    }
}

/// Video messages waiting for or being written by the sender thread before the loop stops encoding
/// new frames.
const MAX_QUEUED: usize = 2;
/// A ViewSize is applied once no other one followed for this long.
const VIEW_DEBOUNCE: Duration = Duration::from_millis(350);
/// The viewer's connection may be gone when nothing has come for this long: viewers send a Ping at
/// least once a second.
pub const VIEWER_SILENT: Duration = Duration::from_secs(2);
/// After this long the connection is over, as on a Mac: a viewer whose network is gone would
/// otherwise keep its session, and what it holds, for as long as the system takes to notice.
pub const VIEWER_LOST: Duration = crate::net::STREAM_READ_TIMEOUT;
/// How often the loop checks what the screen shows.
const SCREEN_EVERY: Duration = Duration::from_millis(250);
/// How often the loop looks for displays that were plugged in, unplugged or rearranged.
const DISPLAYS_EVERY: Duration = Duration::from_secs(1);
/// A display switch is given up after this many failed starts of its capture.
const SWITCH_TRIES: u32 = 4;
/// Capture that couldn't start is tried again after this long, or as soon as the desktop is back.
const CAPTURE_RETRY: Duration = Duration::from_millis(500);
/// Before the picture's size is known, bits/s: more than any mode asks for.
const MOST_BPS: u64 = 200_000_000;
/// A bitrate for the line that needs a new encoder waits until the last one is this old, and
/// has to differ by a quarter.
const BITRATE_REBUILD: Duration = Duration::from_secs(3);
/// An encoder that fails again this soon is broken.
const ENCODER_FAILS_AGAIN: Duration = Duration::from_secs(10);
/// Encoder setup that failed is tried again after this long.
const SETUP_RETRY: Duration = Duration::from_millis(1000);

/// Requests from the receiver thread to the video loop.
struct Control {
    view_w: Mutex<Option<u32>>,
    /// A ViewSize to apply at this time (debounced).
    view_due: Mutex<Option<Instant>>,
    /// A ViewSize message arrived (the first one applies at once).
    view_seen: AtomicBool,
    /// Keyframe request generation: incremented by every request.
    keyframe_req: AtomicU64,
    reconfig: AtomicBool,
    /// kbps, 0 = automatic.
    bitrate: AtomicU32,
    fps: AtomicU32,
    /// The `Mode` the viewer asked for.
    mode: AtomicU8,
    /// SelectDisplay messages to answer.
    select: Mutex<Vec<u32>>,
    /// The viewer's choice for the display, and the screen it has (§3.3): the last of each, until
    /// the video loop took it.
    display_pref: Mutex<Option<u8>>,
    viewer_screen: Mutex<Option<ViewerScreen>>,
    /// About the UDP path.
    udp: Mutex<Vec<FromViewer>>,
    /// The viewer can't use the screen this computer shows, or isn't allowed to: nothing it presses or types
    /// is passed on.
    /// Most such screens refuse input themselves, but at the clock of the lock screen Windows takes it.
    no_input: AtomicBool,
    /// `InputSink::hold`, as it was last seen.
    holds: AtomicBool,
    /// Capture the display again: it moved.
    restart: AtomicBool,
    /// Why reading from the viewer ended.
    end: Mutex<Option<Closed>>,
}

/// SelectDisplay or UDP path messages waiting for the video loop; a viewer sending more is flooding.
const MAX_WAITING: usize = 16;

impl Control {
    fn new(view_w: Option<u32>, bitrate: u32, fps: u32, mode: u8) -> Control {
        Control {
            view_w: Mutex::new(view_w),
            view_due: Mutex::new(None),
            view_seen: AtomicBool::new(false),
            keyframe_req: AtomicU64::new(1),
            reconfig: AtomicBool::new(false),
            bitrate: AtomicU32::new(bitrate),
            fps: AtomicU32::new(fps),
            mode: AtomicU8::new(mode),
            select: Mutex::default(),
            display_pref: Mutex::default(),
            viewer_screen: Mutex::default(),
            udp: Mutex::default(),
            no_input: AtomicBool::new(false),
            holds: AtomicBool::new(false),
            restart: AtomicBool::new(false),
            end: Mutex::default(),
        }
    }

    fn view_size(&self, w: u32) {
        *self.view_w.lock().unwrap() = Some(w);
        if self.view_seen.swap(true, Ordering::SeqCst) {
            // Resizing: rebuild once the size settles.
            *self.view_due.lock().unwrap() = Some(Instant::now() + VIEW_DEBOUNCE);
        } else {
            self.reconfig.store(true, Ordering::SeqCst);
        }
    }

    fn mode(&self, mode: u8, bitrate_kbps: u32, max_fps: u8) {
        self.mode.store(mode, Ordering::SeqCst);
        self.bitrate.store(if bitrate_kbps == 0 { 0 } else { bitrate_kbps.clamp(1_000, 200_000) }, Ordering::SeqCst);
        if max_fps > 0 {
            self.fps.store(clamp_fps(max_fps), Ordering::SeqCst);
        }
        self.reconfig.store(true, Ordering::SeqCst);
    }

    fn about_udp(&self, m: FromViewer) {
        let mut q = self.udp.lock().unwrap();
        if q.len() < MAX_WAITING {
            q.push(m);
        }
    }

    fn request_keyframe(&self) {
        self.keyframe_req.fetch_add(1, Ordering::SeqCst);
    }
}

/// The sender thread for video messages: writes them in order, off the video loop.
struct VideoOut {
    /// Whose messages these are; not 0 = they go in a `StreamData` (§13).
    stream: u8,
    q: Option<mpsc::Sender<Vec<u8>>>,
    queued: Arc<AtomicUsize>,
    /// Bytes of the messages that wait.
    waiting: Arc<AtomicU64>,
    /// The end of each message on the connection, and its size, until it is confirmed.
    left: Arc<Mutex<VecDeque<(u64, u64)>>>,
    tx: Sender,
    thread: Option<thread::JoinHandle<()>>,
}

impl VideoOut {
    fn start(tx: Sender, stream: u8) -> VideoOut {
        let (q, rx) = mpsc::channel::<Vec<u8>>();
        let queued = Arc::new(AtomicUsize::new(0));
        let waiting = Arc::new(AtomicU64::new(0));
        let left = Arc::new(Mutex::new(VecDeque::new()));
        let (n, bytes, out, ends) = (queued.clone(), waiting.clone(), tx.clone(), left.clone());
        let thread = thread::spawn(move || {
            for pt in rx {
                let size = pt.len() as u64;
                ends.lock().unwrap().push_back((u64::MAX, size));
                bytes.fetch_sub(size, Ordering::SeqCst);
                let r = tx.send_plaintext(&pt);
                let sent = tx.under_way().map(|(sent, _)| sent);
                let mut e = ends.lock().unwrap();
                e.pop_back();
                e.extend(sent.map(|sent| (sent, size)));
                drop(e);
                n.fetch_sub(1, Ordering::SeqCst);
                if r.is_err() && tx.is_closed() {
                    break; // the write failed: the connection is shut down, the loop sees it
                }
            }
        });
        VideoOut { stream, q: Some(q), queued, waiting, left, tx: out, thread: Some(thread) }
    }

    /// Queues an encoded message. False = the sender thread is gone (connection closed).
    fn send(&self, pt: Vec<u8>) -> bool {
        self.send_plain(if self.stream == 0 { pt } else { crate::streams::wrap(self.stream, &pt) })
    }

    /// The same for a message that never goes in a `StreamData`.
    fn send_plain(&self, pt: Vec<u8>) -> bool {
        let Some(q) = &self.q else { return false };
        let n = pt.len() as u64;
        self.queued.fetch_add(1, Ordering::SeqCst);
        self.waiting.fetch_add(n, Ordering::SeqCst);
        if q.send(pt).is_err() {
            self.queued.fetch_sub(1, Ordering::SeqCst);
            self.waiting.fetch_sub(n, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// Bytes given to the connection so far, and those that haven't arrived. None = the system
    /// doesn't say.
    fn under_way(&self) -> Option<(u64, u64)> {
        let (sent, left) = self.tx.under_way()?;
        let waiting = self.waiting.load(Ordering::SeqCst);
        Some((sent + waiting, left + waiting))
    }

    /// Bytes of this stream's messages that haven't arrived, without what else is on its way (a
    /// file). None = the system doesn't say.
    fn unconfirmed(&self) -> Option<u64> {
        let (sent, left) = self.tx.under_way()?;
        let mut ends = self.left.lock().unwrap();
        while ends.front().is_some_and(|e| e.0 <= sent - left) {
            ends.pop_front();
        }
        Some(self.waiting.load(Ordering::SeqCst) + ends.iter().map(|e| e.1).sum::<u64>())
    }

    /// The sender is behind: don't encode new frames now.
    fn busy(&self) -> bool {
        self.queued.load(Ordering::SeqCst) >= MAX_QUEUED
    }
}

impl Drop for VideoOut {
    /// Ends the sender thread (after the connection was shut down, so a blocked write fails).
    fn drop(&mut self) {
        self.q = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Takes the viewer's control away when the session ends, however it ends: closes the connection,
/// waits for the receiver thread and releases what the viewer held. A drop, so that a panic in the
/// video loop can't leave a receiver behind that still applies input.
struct Teardown<I: InputSink> {
    stop: Arc<AtomicBool>,
    tx: Sender,
    receiver: Option<thread::JoinHandle<()>>,
    input: Arc<Mutex<I>>,
}

impl<I: InputSink> Drop for Teardown<I> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.tx.shutdown();
        if let Some(t) = self.receiver.take() {
            let _ = t.join();
        }
        self.input.lock().unwrap_or_else(|e| e.into_inner()).finish();
    }
}

fn clamp_fps(fps: u8) -> u32 {
    (fps as u32).clamp(10, 144)
}

/// Runs the session until the viewer leaves or `stop` is set (also by whoever finds the viewer no
/// longer authorized).
pub fn run<P: Platform>(platform: &P, a: Authed, opts: &SessionOpts, stop: Arc<AtomicBool>) {
    let Authed { stream, sealer, opener, hello, conn_id: id, viewer_name, viewer_key, grant, audit, away, rtt, .. } = a;
    if hello.files_only {
        return log(&format!("session {id}: it is only for files and gets no screen")); // `run_files` is for these
    }
    let who = Who { key: viewer_key, user: grant.as_ref().map(|g| g.user.id.clone()) };
    let perms = grant.as_ref().map(|g| g.permissions);
    // Managed session: records what was transferred.
    let audit = audit.zip(grant.map(|g| g.session_id));
    let tx = match sender(&stream, sealer) {
        Ok(t) => t,
        Err(e) => return log(&format!("session {id}: starting the screen sender failed: {e}")),
    };
    if let Some(p) = perms {
        // Managed session: never send what it doesn't allow.
        tx.set_filter(crate::cloud::perms::filter(p, crate::cloud::perms::Flow::FromHost));
    }
    let gate = platform.gate();
    tx.set_gate(gate.clone());
    let view_w = super::video::clamp_view(hello.view_w, hello.view_h).map(|v| v.0);
    let hevc = hello.codec_caps & crate::protocol::CAP_HEVC_420 != 0 && platform.hevc_available();
    let codec = choose_codec(hello.codec_caps, hevc);
    let fps = if hello.max_fps == 0 { 60 } else { clamp_fps(hello.max_fps) };
    // ServerHello must go out within the viewer's pre-auth deadline, capture or not.
    let out = platform.output().unwrap_or_else(|e| {
        log(&format!("session {id}: no display found ({e}); announcing 1920x1080"));
        OutputInfo { name: String::new(), rect: PxRect { left: 0, top: 0, right: 1920, bottom: 1080 }, scale: 1.0 }
    });
    let (nw, nh) = (out.rect.width() as u32, out.rect.height() as u32);
    let can_sharpen = hello.codec_caps & CAP_HEVC_444 != 0 && platform.hevc444_available();
    let mode = if can_sharpen { Mode::from_u8(hello.mode) } else { Mode::Fast };
    let (base, codec) = (codec, codec_for(mode, codec));
    let (ew, eh) = encode_size(nw, nh, view_w, codec);
    let cfg = video_config(ew, eh, codec, mode, out.scale);
    let hello_msg = HostMsg::ServerHello { version: PROTOCOL_VERSION, host_name: opts.host_name.clone(), config: cfg };
    if let Err(e) = tx.send_plaintext(&hello_msg.encode()) {
        return log(&format!("session {id}: ServerHello failed: {e}"));
    }
    let _identity = perms.is_none().then(|| crate::identity_details::connected(crate::own_key::Role::Host, viewer_key, a.identity_check, hello.files_only));
    let _ = tx.send_plaintext(&HostMsg::HostType(P::TYPE).encode());
    if mode == Mode::Hybrid {
        let _ = tx.send_plaintext(&HostMsg::SharpLayerConfig(sharp_config(cfg)).encode());
    }
    // Not in managed sessions: their viewers aren't paired.
    let handover = opts.handover.clone().filter(|_| perms.is_none());
    let mut tell_server = handover.clone();
    if gate.allows() == Allows::Everything {
        if let Some(h) = tell_server.take() {
            let _ = tx.send_plaintext(&HostMsg::AwayServer(h.says()).encode());
        }
    }
    let handover = handover.map(|h| (h, viewer_name.clone(), viewer_key));
    log(&format!(
        "session {id}: streaming to “{viewer_name}”: {} {ew}x{eh}, {} mode{} (display {nw}x{nh}, scale {}), up to {fps} fps",
        codec.name(),
        mode.name(),
        if can_sharpen || hello.mode == 0 { "" } else { ", as there is no 4:4:4 on both sides" },
        out.scale
    ));
    // Screens that are black for another viewer: that viewer's desktop is locked before this one sees it.
    let able = hello.codec_caps & crate::protocol::CAP_POWER != 0 && perms.is_none_or(|p| p.control) && (opts.power)().privacy;
    super::privacy::claim(viewer_key, able);
    let name = viewer_name.clone();
    let info = SessionInfo { id, viewer: viewer_name, caps: hello.codec_caps, perms, audit: audit.clone(), who, files_only: false };
    let power_audit = audit.clone();
    let files = platform.files().and_then(|desk| SessionFiles::start(desk, &opts.files, opts.clipboard, &tx, info, opts.slot.kept.clone(), opts.person.clone()));
    // Stopped here (Disconnect, the pairing is gone, quitting) ends transfers. A lost connection doesn't, nor the
    // same viewer that is back before that was noticed.
    let ended_here = Arc::new(AtomicBool::new(false));
    let _files = Ending { files: files.clone(), lost: Box::new({ let e = ended_here.clone(); move || !e.load(Ordering::SeqCst) }) };
    // An organization updates its computers itself.
    let updates = opts.updates.clone().filter(|_| perms.is_none());
    if let Some(u) = &updates {
        u.joined(id, &name, &viewer_key, &tx, files.as_ref());
    }
    let mut tell_app = updates.clone().map(|u| (id, u));
    if gate.allows() == Allows::Everything {
        if let Some((id, u)) = tell_app.take() {
            u.says(id);
        }
    }
    let clipboard = opts.clipboard.enabled.then(|| start_clipboard(platform, id, &tx, hello.codec_caps, perms, audit, opts.clipboard, files.as_ref())).flatten();
    let (clipboard, clip_asks) = clipboard.unzip();
    if let Some(f) = &files {
        f.begin(false); // unless clipboard sync did
    }
    let sound_switch = Arc::new(AudioSwitch::default());
    let secure = start_secure_screens(platform, &tx, hello.codec_caps, perms.is_some(), away.is_some());
    // (Never in a Glide Cloud session, §14.) Where somebody here is asked first, it is offered after that.
    let offered = hello.codec_caps & CAP_MICROPHONE != 0 && perms.is_none() && opts.microphone;
    let opus = if hello.codec_caps & CAP_AUDIO_OPUS != 0 { SOUND_CAPS_OPUS } else { 0 };
    let now = gate.allows() == Allows::Everything;
    // Here as well, so that `teardown` lets go of what the viewer holds before it waits for the device.
    let microphone = if offered { platform.microphone() } else { None }.map(|open| Arc::new(Microphone::new(open, tx.clone(), id, name, opus, now)));
    let flags = opus | if microphone.is_some() && now { SOUND_CAPS_MICROPHONE } else { 0 };
    if flags != 0 {
        let _ = tx.send_plaintext(&HostMsg::Sound(SoundMsg::Caps { flags }).encode());
    }
    let _sound = start_sound(platform, id, &tx, hello.codec_caps, perms, opts.audio, &sound_switch);
    let read_half = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => return log(&format!("session {id}: opening the session reader failed: {e}")),
    };
    let control = Arc::new(Control::new(view_w, opts.bitrate_kbps.unwrap_or(0), fps, hello.mode));
    // Before the first message is read, in case the PC is locked now.
    control.no_input.store(gate.allows() != Allows::Everything || !ScreenState::new(platform.lock_usable()).usable(platform.screen()), Ordering::SeqCst);
    let input = platform.input(&out);
    let allowed = perms.map_or(hello.codec_caps, |p| p.filter_caps(hello.codec_caps));
    let input_caps = input.caps() | if allowed & CAP_POINTER_INPUT != 0 { input.pointer_caps() } else { 0 };
    if hello.codec_caps & crate::protocol::CAP_INPUT_EXT != 0 && input_caps != 0 {
        if let Err(e) = tx.send_plaintext(&HostMsg::InputCaps { flags: input_caps }.encode()) {
            return log(&format!("session {id}: InputCaps failed: {e}"));
        }
    }
    let displays = platform.displays();
    let link = |tcp| Link { id, tx: tx.clone(), tcp, stop: stop.clone(), udp_can: hello.codec_caps & crate::protocol::CAP_UDP_VIDEO != 0 && away.is_none(), direct: perms.is_none(), udp: opts.udp, gate: gate.clone() };
    let several = displays.is_some() && hello.codec_caps & CAP_STREAMS != 0 && hello.codec_caps & CAP_DISPLAYS != 0;
    let more = if several { platform.more() } else { None };
    let streams = more.zip(stream.try_clone().ok()).map(|(more, tcp)| Arc::new(Streams::new(link(tcp), more)));
    if let Some(s) = &streams {
        if let Err(e) = tx.send_plaintext(&s.caps()) {
            return log(&format!("session {id}: StreamCaps failed: {e}"));
        }
    }
    let input = Arc::new(Mutex::new(input));
    let pads = {
        let control = control.clone();
        SessionPads::start(id, platform.pads(), opts.pads, allowed, &tx, move || control.no_input.load(Ordering::SeqCst)).map(Arc::new)
    };
    let cursor = match platform.cursor(tx.clone(), &out, cursor_scale(ew, nw)) {
        Ok(c) => c,
        Err(e) => return log(&format!("session {id}: cursor: {e}")),
    };

    // What the last session showed about this line.
    let place = Line::of(viewer_key, &stream);
    let learned = place.and_then(|p| p.recall(rtt));
    if let Some(l) = &learned {
        let carries = l.known.capacity.map_or("not slow".into(), |c| format!("{:.1} Mbps", c / 1e6));
        log(&format!("session {id}: this line is known: {carries}, {} UDP path(s) failed", l.failures));
    }
    let udp = SessionUdp::new(id.to_string(), &stream, hello.codec_caps & crate::protocol::CAP_UDP_VIDEO != 0, perms.is_none(), opts.udp, away, learned.map_or(0, |l| l.failures));
    let mut v = Video::<P>::new(id.to_string(), 0, VideoOut::start(tx.clone(), 0), control.clone(), cfg, base, udp, gate.clone(), streams.clone());
    (v.can_sharpen, v.sent_mode) = (can_sharpen, mode);
    v.place = place;
    v.line = TcpLine::new(MOST_BPS, learned.map(|l| l.known), 0);
    v.line.rate.round_trip(rtt);
    v.files = files.clone();
    v.tell_server = tell_server;
    v.tell_app = tell_app;
    v.screen = ScreenState::new(platform.lock_usable());
    v.tell_screen = hello.codec_caps & crate::protocol::CAP_HOST_STATE != 0;
    v.displays = displays.map(|d| SessionDisplays::new(hello.codec_caps & CAP_DISPLAYS != 0, d));
    v.pads = pads.clone();
    // Whoever may only watch changes nothing here.
    v.fit = opts.fit.as_ref().filter(|_| perms.is_none_or(|p| p.control)).map(|k| FitTask::start(k, id, super::video::clamp_view(hello.view_w, hello.view_h)));
    let power = platform.power().and_then(|d| SessionPower::start(id, d, opts.power.clone(), hello.codec_caps, perms, platform.lock_usable(), viewer_key, power_audit, gate.clone(), tx.clone(), stop.clone()));
    let receiver = {
        let (tx, stop, input, microphone, updates) = (tx.clone(), stop.clone(), input.clone(), microphone.clone(), updates.clone());
        thread::spawn(move || receive(id, read_half, opener, tx, stop, control, gate, streams, input, clipboard, clip_asks, sound_switch, microphone, files, pads, power, perms, handover, secure, updates))
    };
    // Last, so that it is dropped first: before the pipelines, the video sender and the cursor.
    let teardown = Teardown { stop: stop.clone(), tx: tx.clone(), receiver: Some(receiver), input: input.clone() };
    while !stop.load(Ordering::SeqCst) && !tx.is_closed() {
        v.step(platform, &input, &cursor);
    }
    let told = stop.load(Ordering::SeqCst) && !tx.is_closed() && v.control.end.lock().unwrap().is_none();
    ended_here.store(told && !opts.slot.was_replaced(id), Ordering::SeqCst);
    drop(teardown);
    if let Some(u) = updates {
        u.left(id);
    }
    // Read by the receiver, or else what broke the sending; `Local` if neither.
    let end = v.control.end.lock().unwrap().take().unwrap_or_else(|| tx.closed());
    log(&format!("session {id}: {}", v.stats.total(now_us(), &v.sent_video())));
    log(&format!("session {id}: ended: {}", why(&end, perms.is_some())));
}

/// A connection that ends after this long without anything from the viewer (§15.1). Nothing is sent to an idle one, so nothing else
/// says that the viewer is gone.
const FILES_SILENT: Duration = Duration::from_secs(if cfg!(test) { 8 } else { 60 });

/// How long such a connection has to say goodbye once it has to end.
const FILES_GOODBYE: Duration = Duration::from_millis(1500);

/// Shuts the connection `FILES_GOODBYE` after `stop`, whatever waits for it then: a viewer that reads slowly holds up
/// neither "Disconnect", nor the switch, nor unpairing. Until this is dropped.
struct Cut(Option<(std::sync::mpsc::Sender<()>, thread::JoinHandle<()>)>);

impl Cut {
    fn after(stop: Arc<AtomicBool>, tx: Sender) -> std::io::Result<Cut> {
        let (over, ended) = std::sync::mpsc::channel::<()>();
        let watch = move || {
            let gone = |wait| !matches!(ended.recv_timeout(wait), Err(std::sync::mpsc::RecvTimeoutError::Timeout));
            while !stop.load(Ordering::SeqCst) {
                if gone(Duration::from_millis(200)) {
                    return;
                }
            }
            if !gone(FILES_GOODBYE) {
                tx.shutdown();
            }
        };
        Ok(Cut(Some((over, thread::Builder::new().name("glide-files-cut".into()).spawn(watch)?))))
    }
}

impl Drop for Cut {
    fn drop(&mut self) {
        if let Some((over, t)) = self.0.take() {
            drop(over);
            let _ = t.join();
        }
    }
}

/// Runs a connection that is only for files (§15.1): no capture, sound, input or clipboard.
pub fn run_files<P: Platform>(platform: &P, a: Authed, opts: &SessionOpts, stop: Arc<AtomicBool>) {
    let Authed { stream, sealer, mut opener, hello, conn_id: id, viewer_name, viewer_key, grant, audit, .. } = a;
    let who = Who { key: viewer_key, user: grant.as_ref().map(|g| g.user.id.clone()) };
    let perms = grant.as_ref().map(|g| g.permissions);
    let audit = audit.zip(grant.map(|g| g.session_id));
    let tx = match sender(&stream, sealer) {
        Ok(t) => t,
        Err(e) => return log(&format!("session {id}: starting the files sender failed: {e}")),
    };
    if let Some(p) = perms {
        tx.set_filter(crate::cloud::perms::filter(p, crate::cloud::perms::Flow::FromHost));
    }
    let gate = platform.gate();
    tx.set_gate(gate.clone());
    let _cut = match Cut::after(stop.clone(), tx.clone()) {
        Ok(c) => c,
        Err(e) => return log(&format!("session {id}: starting the files shutdown worker failed: {e}")),
    };
    let config = VideoConfig { width: 0, height: 0, codec: Codec::H264, chroma: 0, color: 0, scale: 1.0 };
    let hello_msg = HostMsg::ServerHello { version: PROTOCOL_VERSION, host_name: opts.host_name.clone(), config };
    if let Err(e) = tx.send_plaintext(&hello_msg.encode()).and_then(|()| tx.send_plaintext(&HostMsg::HostType(P::TYPE).encode())) {
        return log(&format!("session {id}: ServerHello failed: {e}"));
    }
    let _identity = perms.is_none().then(|| crate::identity_details::connected(crate::own_key::Role::Host, viewer_key, a.identity_check, hello.files_only));
    let decline = |why: &str| {
        let no = FolderMsg::Result { request: 0, status: crate::files::status::DECLINED, detail: why.into(), id: 0 };
        let _ = tx.send_plaintext(&HostMsg::Folder(no).encode());
        super::auth::close_gracefully(&stream);
    };
    if gate.allows() != Allows::Everything {
        // The question at this computer is about its screen.
        log(&format!("session {id}: “{viewer_name}” wants to look through the files here: only while it has the screen"));
        return decline("somebody there has to allow it first: open the screen of that computer, and look through the files from there");
    }
    let info = SessionInfo { id, viewer: viewer_name.clone(), caps: hello.codec_caps, perms, audit, who, files_only: true };
    let files = platform.files().and_then(|desk| SessionFiles::start(desk, &opts.files, opts.clipboard, &tx, info, opts.slot.files_kept.clone(), opts.person.clone()));
    let lost = Arc::new(AtomicBool::new(true));
    let visitor = Visitor { id, key: viewer_key, name: viewer_name.clone() };
    let _ending = Ending { files: files.clone(), lost: Box::new({ let l = lost.clone(); move || l.load(Ordering::SeqCst) }) };
    let Some(files) = files.filter(|f| f.has_window()) else {
        lost.store(false, Ordering::SeqCst);
        log(&format!("session {id}: “{viewer_name}” wants to look through the files here: turned off or not allowed"));
        return decline(super::file_window::OFF);
    };
    log(&format!("session {id}: “{viewer_name}” has the files of this computer open"));
    let interrupted = Arc::new(AtomicBool::new(false));
    let _open = opts.person.files_open(&visitor, interrupted.clone());
    opts.slot.files_moving(id, Box::new({ let f = files.clone(); move || f.moves() }));
    files.begin(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let (mut r, mut reader) = (&stream, RecordReader::default());
    let mut dropped = 0u32;
    let end = loop {
        if stop.load(Ordering::SeqCst) {
            // Turned off here, not a viewer that is back already.
            let back = opts.slot.was_replaced(id);
            lost.store(back, Ordering::SeqCst);
            interrupted.store(back, Ordering::SeqCst);
            if let Some(why) = opts.slot.was_ended(id) {
                // Else the viewer thinks the connection was lost, and is back in a moment.
                let bye = FolderMsg::Result { request: 0, status: crate::files::status::CANCELLED, detail: why.into(), id: 0 };
                let _ = tx.send_plaintext(&HostMsg::Folder(bye).encode());
            }
            break "stopped here".to_string();
        }
        let pt = match reader.poll(&mut r, &mut opener) {
            Ok(Some(pt)) => pt,
            Ok(None) if reader.silent_for() >= FILES_SILENT => {
                interrupted.store(true, Ordering::SeqCst);
                break "the viewer is silent".into();
            }
            Ok(None) => continue,
            Err(e) => {
                let c = Closed::from_read(&e, &tx);
                interrupted.store(matches!(c, Closed::Lost(_)), Ordering::SeqCst);
                break why(&c, perms.is_some());
            }
        };
        let action = dispatch_permitted(&pt, perms.as_ref());
        if action.as_ref().is_ok_and(|a| !gate.lets_in(&pt, a)) {
            break "it isn't allowed at this computer any more".into();
        }
        match action {
            Ok(Action::File(m)) => files.on_message(m),
            Ok(Action::Folder(m)) => files.on_folder(m),
            Ok(Action::Pong { client_time_us }) => drop(tx.send_plaintext(&HostMsg::Pong { client_time_us, host_time_us: now_us() }.encode())),
            // Nothing else has a meaning here, so the other side isn't what it says it is.
            Ok(_) => {
                lost.store(false, Ordering::SeqCst);
                break "it sent something that isn't about files".into();
            }
            Err(e) => {
                dropped += 1;
                if dropped <= 20 || dropped.is_power_of_two() {
                    log(&format!("session {id}: dropped a message ({e}; {dropped} so far)"));
                }
            }
        }
    };
    tx.shutdown();
    log(&format!("session {id}: files closed: {end}"));
}

/// Where the receive thread puts what the viewer says about the clipboard.
struct ClipAsks {
    /// None = the viewer or this platform doesn't have it.
    switch: Option<Arc<ClipSwitch>>,
    /// `ClipSync::takes`.
    takes: Arc<AtomicU32>,
}

/// None = the viewer or the managed session has no clipboard sync, or the desktop can't.
fn start_clipboard<P: Platform>(platform: &P, id: u64, tx: &Sender, caps: u32, perms: Option<crate::cloud::Permissions>, audit: Option<(Arc<AuditQueue>, String)>, o: ClipOptions, files: Option<&Arc<SessionFiles>>) -> Option<(P::Clipboard, ClipAsks)> {
    use crate::cloud::Direction;
    let dir = perms.map_or(Direction::Both, |p| p.effective().clipboard);
    let switches = P::Clipboard::SWITCHES && caps & CAP_CLIPBOARD_SWITCH != 0;
    if caps & CAP_CLIPBOARD == 0 && !switches || dir == Direction::Off {
        return None;
    }
    let mut sync = ClipSync::new(tx.clone(), platform.lock(), caps & CAP_CLIPBOARD_PRIVACY != 0, o.sync_concealed, dir.to_viewer());
    if let Some((queue, session)) = audit {
        sync.on_transfer(Box::new(move |to_host, image, bytes| queue.clipboard(&session, to_host, image, bytes)));
    }
    if let Some(f) = files {
        sync.with_files(f.clone());
    }
    let switch = switches.then(|| ClipSwitch::new(caps & CAP_CLIPBOARD != 0));
    if let Some(s) = &switch {
        sync.with_switch(s.clone());
        if let Some(f) = files {
            f.switch(caps & CAP_CLIPBOARD != 0);
        }
    }
    let asks = ClipAsks { switch, takes: sync.takes() };
    platform.clipboard(sync).map_err(|e| log(&format!("session {id}: no clipboard sync: {e}"))).ok().flatten().map(|c| (c, asks))
}

/// None = the viewer or the managed session has no sound, or this computer can't.
fn start_sound<P: Platform>(platform: &P, id: u64, tx: &Sender, caps: u32, perms: Option<crate::cloud::Permissions>, on: bool, switch: &Arc<AudioSwitch>) -> Option<P::Sound> {
    if caps & CAP_AUDIO_PCM == 0 || perms.is_some_and(|p| !p.effective().audio) {
        return None;
    }
    let started = if on { platform.sound(AudioOut::new(tx.clone(), switch.clone())) } else { Err("turned off on this computer".into()) };
    started
        .map_err(|e| {
            log(&format!("session {id}: no sound: {e}"));
            super::audio::send_off(tx);
        })
        .ok()
        .flatten()
}

/// Sharp mode is always HEVC; `base` = what the others use.
fn codec_for(mode: Mode, base: Codec) -> Codec {
    if mode == Mode::Sharp { Codec::Hevc } else { base }
}

/// The sharp layer's configuration next to the base layer's (§3.1).
fn sharp_config(base: VideoConfig) -> VideoConfig {
    VideoConfig { codec: Codec::Hevc, chroma: 1, ..base }
}

/// Takes a message if it is of the types that it carries.
type Carries = Box<dyn Fn(&[u8]) -> bool + Send>;

/// Only a direct paired session may reach the broker. Decide from the authenticated
/// route here even if a managed or Away viewer advertises the capability.
#[cfg(any(test, feature = "secure-screens"))]
fn allows_secure_screens(caps: u32, managed: bool, away: bool) -> bool {
    !managed && !away && caps & crate::secure::agent::CAP_SECURE_SCREENS != 0
}

#[cfg(any(test, feature = "secure-screens"))]
fn start_secure_screens<P: Platform>(platform: &P, tx: &Sender, caps: u32, managed: bool, away: bool) -> Option<Carries> {
    use crate::secure::{agent, outer};
    if !allows_secure_screens(caps, managed, away) {
        return None;
    }
    let tx = tx.clone();
    let c = agent::Carrier::start(platform.broker()?, move |m| tx.send_plaintext(&m.encode()).is_ok());
    Some(Box::new(move |m| {
        let its = m.first().is_some_and(|k| outer::is_outer(*k));
        if its {
            c.from_viewer(m);
        }
        its
    }))
}

#[cfg(not(any(test, feature = "secure-screens")))]
fn start_secure_screens<P: Platform>(_: &P, _: &Sender, _: u32, _: bool, _: bool) -> Option<Carries> {
    None
}

fn cursor_scale(encoded_w: u32, native_w: u32) -> f32 {
    (encoded_w as f32 / native_w.max(1) as f32).min(1.0)
}

fn receive<I: InputSink, C: ClipboardTask>(
    id: u64,
    stream: std::net::TcpStream,
    mut opener: crate::crypto::Opener,
    tx: Sender,
    stop: Arc<AtomicBool>,
    control: Arc<Control>,
    gate: Gate,
    streams: Option<Arc<Streams>>,
    input: Arc<Mutex<I>>,
    clipboard: Option<C>,
    clip_asks: Option<ClipAsks>,
    sound: Arc<AudioSwitch>,
    microphone: Option<Arc<Microphone>>,
    files: Option<Arc<SessionFiles>>,
    pads: Option<Arc<SessionPads>>,
    power: Option<SessionPower>,
    perms: Option<crate::cloud::Permissions>,
    mut handover: Option<(crate::away::settings::Handover, String, [u8; 32])>,
    secure: Option<Carries>,
    updates: Option<Arc<HostUpdates>>,
) {
    // However this ends, also by a panic: a session that hears its viewer no more is over.
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let _stop = Stop(stop.clone());
    I::start_input_thread();
    let listen = |ms| {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(ms)));
    };
    listen(500);
    let mut r = &stream;
    let mut reader = RecordReader::default();
    let mut waiting = waiting::Waiting::default();
    let mut soon = false;
    let hold = || waiting::hold(&input, &control);
    let mut ignored: HashSet<&'static str> = HashSet::new();
    let mut dropped = 0u32;
    // Logged only when they change (a resizing viewer sends many).
    let mut last_view = None;
    let mut last_mode = None;
    while !stop.load(Ordering::SeqCst) {
        if let Some(m) = &microphone {
            m.allowed(gate.allows() == Allows::Everything);
        }
        let waited = waiting.next(hold);
        if soon == waiting.is_empty() {
            soon = !soon;
            listen(if soon { 10 } else { 500 });
        }
        let action = if let Some(a) = waited {
            if !gate.still_lets_in(&a) {
                continue;
            }
            Ok(a)
        } else {
            let pt = match reader.poll(&mut r, &mut opener) {
                Ok(Some(pt)) => pt,
                // Read timeout: check the stop flag; framing progress is kept.
                Ok(None) => {
                    let silent = reader.silent_for();
                    if silent >= VIEWER_SILENT {
                        input.lock().unwrap_or_else(|e| e.into_inner()).viewer_silent();
                    }
                    if silent < VIEWER_LOST {
                        continue;
                    }
                    *control.end.lock().unwrap() = Some(Closed::Lost(format!("nothing from the viewer for {} s", VIEWER_LOST.as_secs())));
                    break;
                }
                Err(e) => {
                    if !stop.load(Ordering::SeqCst) {
                        *control.end.lock().unwrap() = Some(Closed::from_read(&e, &tx));
                    }
                    break;
                }
            };
            if gate.lets_in_secure(&pt) && secure.as_ref().is_some_and(|carries| carries(&pt)) {
                continue;
            }
            let action = dispatch_permitted(&pt, perms.as_ref());
            if action.as_ref().is_ok_and(|a| !gate.lets_in(&pt, a)) {
                match (&action, &files) {
                    (Ok(Action::File(m)), Some(f)) => f.refuse(m),
                    (Ok(Action::Folder(m)), Some(f)) => f.refuse_folder(m),
                    _ => {}
                }
                if ignored.insert("gate") {
                    log(&format!("session {id}: what the viewer sends has no effect until somebody at this computer allows it"));
                }
                continue;
            }
            if let (Ok(Action::Input(InputEvent::ReleaseAll)), Some(p)) = (&action, &pads) {
                p.release_all();
            }
            match action {
                Ok(a) => match waiting.takes(a, hold) {
                    Some(a) => Ok(a),
                    None => continue,
                },
                e => e,
            }
        };
        match action {
            Ok(Action::Input(ev)) => {
                let mut input = input.lock().unwrap_or_else(|e| e.into_inner());
                // Read with `input` locked: `check_screen` sets it that way, before it releases what is held.
                if ev.only_releases() || !control.no_input.load(Ordering::SeqCst) {
                    note_remote_input();
                    input.handle(&ev);
                }
            }
            Ok(Action::Pong { client_time_us }) => {
                let _ = tx.send_plaintext(&HostMsg::Pong { client_time_us, host_time_us: now_us() }.encode());
            }
            Ok(Action::ViewSize { w, h, screen }) => {
                if last_view.replace((w, h)) != Some((w, h)) {
                    log(&format!("session {id}: viewer view size {w}x{h}"));
                }
                if screen.is_some() {
                    *control.viewer_screen.lock().unwrap() = screen;
                }
                control.view_size(w);
            }
            Ok(Action::Clipboard(d, privacy)) => match &clipboard {
                Some(c) => c.apply(d, privacy),
                None => {
                    if ignored.insert("clipboard") {
                        log(&format!("session {id}: ignoring Clipboard (not negotiated)"));
                    }
                }
            },
            Ok(Action::ClipboardSwitch(on)) => {
                if clip_asks.as_ref().and_then(|a| a.switch.as_ref()).is_some_and(|s| s.set(on)) {
                    if let Some(f) = &files {
                        f.switch(on);
                    }
                    if let Some(c) = &clipboard {
                        c.switched();
                    }
                    log(&format!("session {id}: the viewer turned clipboard sync {}", if on { "on" } else { "off" }));
                }
            }
            Ok(Action::ClipboardTakes(formats)) => {
                if let Some(a) = &clip_asks {
                    viewer_takes(&a.takes, formats);
                }
            }
            Ok(Action::Power(action)) => match &power {
                Some(p) => p.command(action),
                None => {
                    if ignored.insert("power") {
                        log(&format!("session {id}: ignoring power commands (not negotiated)"));
                    }
                }
            },
            Ok(Action::Privacy(on)) => {
                if let Some(p) = &power {
                    p.privacy(on);
                }
            }
            Ok(Action::File(m)) => match &files {
                Some(f) => f.on_message(m),
                None => {
                    if ignored.insert("files") {
                        log(&format!("session {id}: ignoring file transfer (not negotiated)"));
                    }
                }
            },
            Ok(Action::Pad(m)) => match &pads {
                Some(p) => p.on_message(m),
                None => {
                    if ignored.insert("pads") {
                        log(&format!("session {id}: ignoring a game controller (not negotiated)"));
                    }
                }
            },
            Ok(Action::Folder(m)) => match &files {
                Some(f) => f.on_folder(m),
                None => {
                    if ignored.insert("folders") {
                        log(&format!("session {id}: ignoring the file window (not negotiated)"));
                    }
                }
            },
            Ok(Action::AudioEnable(on)) => {
                log(&format!("session {id}: viewer {} sound", if on { "turned on" } else { "muted" }));
                sound.set(on);
            }
            // The first one counts.
            Ok(Action::AwayServer(m)) => {
                if let Some((h, viewer, key)) = handover.take() {
                    h.heard(&m, &viewer, &key);
                }
            }
            Ok(Action::Sound(m)) => match (m, &microphone) {
                (SoundMsg::Codec { codec }, _) => {
                    sound.set_codec(codec);
                }
                (SoundMsg::MicConfig(c), Some(mic)) => mic.on_config(&c),
                (SoundMsg::MicFrame { seq, capture_time_us, data }, Some(mic)) => mic.on_frame(seq, capture_time_us, &data),
                _ => {
                    if ignored.insert("microphone") {
                        log(&format!("session {id}: ignoring the viewer's microphone (not negotiated)"));
                    }
                }
            },
            Ok(Action::RequestKeyframe) => control.request_keyframe(),
            Ok(Action::SelectDisplay(display)) => {
                let mut q = control.select.lock().unwrap();
                if q.len() < MAX_WAITING {
                    q.push(display);
                }
            }
            Ok(Action::DisplayPreference(p)) => *control.display_pref.lock().unwrap() = Some(p),
            Ok(Action::Udp(m)) => control.about_udp(m),
            Ok(Action::Stream(a)) => match &streams {
                Some(s) => {
                    let Some((stream, a)) = s.receive(a, &control) else { continue };
                    match a {
                        Action::Input(ev) => {
                            let mut input = input.lock().unwrap_or_else(|e| e.into_inner());
                            // As for the main one above. The place is read with `input` locked as well:
                            // `leave` for an earlier one is over then.
                            let Some(out) = s.place(stream) else { continue };
                            if ev.only_releases() || !control.no_input.load(Ordering::SeqCst) {
                                note_remote_input();
                                match ev {
                                    InputEvent::MouseMove { x, y } => input.move_on(&out, s.fresh(stream), x, y),
                                    ev => input.point_on(stream, &out, &ev),
                                }
                            }
                        }
                        a => {
                            let Some(c) = s.control(stream) else { continue }; // closed: this crossed it
                            match a {
                                Action::ViewSize { w, .. } => c.view_size(w),
                                Action::RequestKeyframe => c.request_keyframe(),
                                Action::Udp(m) => c.about_udp(m),
                                _ => {} // not in a StreamData
                            }
                        }
                    }
                }
                None => {
                    if ignored.insert("streams") {
                        log(&format!("session {id}: ignoring other displays (not negotiated)"));
                    }
                }
            },
            Ok(Action::UpdateHost) => {
                if let Some(u) = &updates {
                    u.asked(id);
                }
            }
            Ok(Action::SetMode { mode, bitrate_kbps, max_fps }) => {
                if last_mode.replace((mode, bitrate_kbps, max_fps)) != Some((mode, bitrate_kbps, max_fps)) {
                    log(&format!("session {id}: SetMode mode {mode}, bitrate {bitrate_kbps} kbps, fps {max_fps}"));
                }
                control.mode(mode, bitrate_kbps, max_fps);
                for c in streams.iter().flat_map(|s| s.controls()) {
                    c.mode(mode, bitrate_kbps, max_fps);
                }
            }
            Ok(Action::Ignore(what)) => {
                if ignored.insert(what) {
                    log(&format!("session {id}: ignoring {what}"));
                }
            }
            Err(e) => {
                dropped += 1;
                if dropped <= 20 || dropped.is_power_of_two() {
                    log(&format!("session {id}: dropped a message ({e}; {dropped} so far)"));
                }
            }
        }
    }
}

struct Video<P: Platform> {
    /// The session's number, and which of its displays: for the log.
    who: String,
    /// 0 = the main one (§13).
    stream: u8,
    /// None = the viewer or this computer has only one at a time.
    streams: Option<Arc<Streams>>,
    /// The loops of the others.
    threads: Threads,
    /// The viewer closed this window, and has others.
    paused: bool,
    /// Tell the viewer the next configuration even if it is the old one.
    tell_config: bool,
    /// Since when capture or the encoder doesn't start.
    failing: Option<Instant>,
    /// What the other streams leave of the bitrate: halved this many times.
    step: u32,
    /// What the TCP connection carries, while it carries the video.
    line: TcpLine,
    /// The bitrate now, bits/s. `cut`: the line doesn't carry more.
    rate: u64,
    cut: bool,
    /// Where what the line showed is kept, and when it was last.
    place: Option<Line>,
    kept: Instant,
    /// The UDP path works, and waits for what is still on its way on TCP.
    path_waits: Option<Instant>,
    /// A picture has been waiting for the network or the encoder since then.
    waiting: Option<Instant>,
    out: VideoOut,
    control: Arc<Control>,
    /// The configuration the viewer was last told (ServerHello / VideoConfig).
    sent: VideoConfig,
    /// The mode it was for. In hybrid mode a `SharpLayerConfig` went with it.
    sent_mode: Mode,
    /// For 4:2:0.
    codec: Codec,
    /// Both sides have HEVC 4:4:4.
    can_sharpen: bool,
    /// Sharp mode didn't work here: hybrid instead.
    no_sharp_stream: bool,
    hybrid: Hybrid,
    /// When the sharp picture that is being made was asked for.
    sharp_us: u64,
    frame_id: u32,
    pipe: Option<P::Pipeline>,
    /// What `pipe` was configured for.
    params: Option<EncodeParams>,
    /// `pipe` has a picture, and it wasn't encoded yet.
    has_frame: bool,
    dirty: bool,
    /// Capture time of the latest picture.
    frame_us: u64,
    next_due: Instant,
    last_error: Option<String>,
    /// Highest keyframe request generation a sent keyframe answered.
    keyframe_acked: u64,
    /// What the screen shows (PROTOCOL.md §3.7).
    screen: ScreenState,
    gate: Gate,
    /// What it said last.
    allows: Allows,
    /// The viewer wasn't told of the meeting point yet: only once `allows` is `Everything`.
    tell_server: Option<crate::away::settings::Handover>,
    /// Hasn't been told yet which Glide this is (§3.11), as nobody here has allowed the control.
    tell_app: Option<(u64, Arc<HostUpdates>)>,
    files: Option<Arc<SessionFiles>>,
    screen_checked: Option<Instant>,
    /// The viewer's input had to wait then.
    held: bool,
    /// The viewer understands `HostState`.
    tell_screen: bool,
    /// Capture couldn't start: don't try again before this.
    capture_retry: Option<Instant>,
    /// None = this platform offers no choice.
    displays: Option<SessionDisplays>,
    displays_checked: Option<Instant>,
    /// Capture (re)started on this display and the viewer wasn't told yet.
    announce: Option<u32>,
    /// Failed starts during the current display switch.
    switch_failures: u32,
    pads: Option<Arc<SessionPads>>,
    /// None = the display stays as it is in this session.
    fit: Option<FitTask>,
    /// The last DisplayInfo sent.
    info_sent: Option<HostMsg>,
    udp: SessionUdp,
    /// The video moved between TCP and UDP, or the UDP path lost a frame: nothing before the next
    /// keyframe can be decoded.
    await_keyframe: bool,
    /// The bitrate without the UDP path's limit.
    full_kbps: u32,
    /// The path's bitrate, for an encoder that can't change its own.
    path_kbps: Option<u32>,
    /// When the encoder was built.
    built: Instant,
    /// When the encoder last failed at a picture.
    encoder_failed: Option<Instant>,
    /// How often the viewer picked a display.
    picks: u32,
    stats: VideoLog,
}

impl<P: Platform> Video<P> {
    fn new(who: String, stream: u8, out: VideoOut, control: Arc<Control>, sent: VideoConfig, codec: Codec, udp: SessionUdp, gate: Gate, streams: Option<Arc<Streams>>) -> Video<P> {
        Video {
            who,
            stream,
            streams,
            threads: Threads::default(),
            paused: false,
            tell_config: false,
            failing: None,
            step: 0,
            line: TcpLine::new(MOST_BPS, None, 0),
            rate: MOST_BPS,
            cut: false,
            place: None,
            kept: Instant::now(),
            path_waits: None,
            waiting: None,
            out,
            control,
            hybrid: Hybrid::new((sent.width.into(), sent.height.into())),
            sent,
            sent_mode: Mode::Fast,
            codec,
            can_sharpen: false,
            no_sharp_stream: false,
            sharp_us: 0,
            frame_id: 0,
            pipe: None,
            params: None,
            has_frame: false,
            dirty: false,
            frame_us: 0,
            next_due: Instant::now(),
            last_error: None,
            keyframe_acked: 0,
            // Only the main stream looks at the screen; `run` knows what this computer's allows.
            screen: ScreenState::new(true),
            screen_checked: None,
            held: false,
            allows: gate.allows(),
            gate,
            tell_server: None,
            tell_app: None,
            files: None,
            tell_screen: false,
            capture_retry: None,
            displays: None,
            displays_checked: None,
            announce: None,
            switch_failures: 0,
            pads: None,
            fit: None,
            info_sent: None,
            udp,
            await_keyframe: false,
            full_kbps: 0,
            path_kbps: None,
            built: Instant::now(),
            encoder_failed: None,
            picks: 0,
            stats: VideoLog::new(now_us()),
        }
    }

    /// Logs `e` once until a different error (or success) happens.
    fn error(&mut self, e: String) {
        if self.last_error.as_deref() != Some(&e) {
            log(&format!("session {}: {e}", self.who));
            self.last_error = Some(e);
        }
    }

    /// What the viewer asked for, as far as this session can do it.
    fn mode(&self) -> Mode {
        match Mode::from_u8(self.control.mode.load(Ordering::SeqCst)) {
            _ if !self.can_sharpen => Mode::Fast,
            Mode::Sharp if self.no_sharp_stream => Mode::Hybrid,
            m => m,
        }
    }

    /// Size, codec and mode, as the viewer was last told.
    fn sent_video(&self) -> String {
        format!("{}x{} {} {}", self.sent.width, self.sent.height, self.sent.codec.name(), self.sent_mode.name())
    }

    fn drop_pipe(&mut self) {
        self.pipe = None;
        self.params = None;
        self.has_frame = false;
        self.dirty = false;
    }

    fn configure_again(&mut self) {
        self.params = None;
        self.control.reconfig.store(true, Ordering::SeqCst);
    }

    fn fault(&mut self, f: Fault) {
        match f {
            Fault::Lost(e) => {
                self.error(format!("capture lost ({e}); re-creating it"));
                self.drop_pipe();
                self.screen_checked = None; // perhaps another screen came up: look now
            }
            Fault::Moved => self.drop_pipe(),
            Fault::Resized(us) => {
                self.new_picture(us);
                self.configure_again();
            }
            Fault::Encoder(e) => {
                self.error(e);
                // One failure can be the driver starting again. Another one so soon is the encoder's
                // own, and every PC has one for H.264.
                let again = self.encoder_failed.replace(Instant::now()).is_some_and(|t| t.elapsed() < ENCODER_FAILS_AGAIN);
                if again && self.params.is_some_and(|p| p.mode == Mode::Sharp) {
                    // It opened, but fails at its pictures. The base layer has another encoder.
                    log(&format!("session {}: 4:4:4 for every frame keeps failing; using hybrid mode", self.who));
                    (self.no_sharp_stream, self.encoder_failed) = (true, None);
                } else if again && self.codec == Codec::Hevc {
                    log(&format!("session {}: the HEVC encoder keeps failing; using H.264", self.who));
                    self.codec = Codec::H264;
                }
                self.configure_again();
                self.control.request_keyframe();
            }
        }
    }

    fn new_picture(&mut self, us: u64) {
        self.has_frame = true;
        self.dirty = true;
        self.frame_us = us;
    }

    /// Notices a screen the viewer can't use (an administrator prompt, the lock screen) coming up or
    /// going away: tells the viewer, releases what it held, and lets input and capture recover at
    /// once when the desktop is back.
    fn check_screen(&mut self, platform: &P, input: &Mutex<P::Input>) {
        if self.stream != 0 {
            return; // the main one looks
        }
        let now = Instant::now();
        let (allowed, allows) = (self.allows, self.gate.allows());
        if allows == allowed && self.screen_checked.is_some_and(|t| now.duration_since(t) < SCREEN_EVERY) {
            return;
        }
        self.screen_checked = Some(now);
        self.allows = allows;
        if allows != allowed {
            log(&format!("session {}: allowed at this computer: {}", self.who, allows.describe()));
        }
        if let Some(h) = self.tell_server.take_if(|_| allows == Allows::Everything) {
            self.out.send(HostMsg::AwayServer(h.says()).encode());
        }
        if let Some((id, u)) = self.tell_app.take_if(|_| allows == Allows::Everything) {
            u.says(id);
        }
        if let (true, Some(f)) = (allows != Allows::Everything && allowed == Allows::Everything, &self.files) {
            f.cancel();
        }
        // The viewer's input goes to that screen.
        let takes = |s, a| a == Allows::Everything && self.screen.usable(s);
        let (before, shows) = (self.screen.seen(), platform.screen());
        let (took, takes) = (takes(before, allowed), takes(shows, allows));
        let certain = platform.knows_screen(shows) && allows != Allows::Nothing;
        let msg = self.screen.observe(shows, certain, now);
        if let Some(s) = &self.streams {
            s.set_usable(self.screen.usable(shows) && allows != Allows::Nothing);
        }
        if shows != before {
            log(&format!("session {}: this PC shows {}", self.who, shows.describe()));
        }
        if shows != before || allows != allowed {
            {
                let _input = input.lock().unwrap_or_else(|e| e.into_inner());
                self.control.no_input.store(!takes, Ordering::SeqCst);
            }
            if shows == Screen::Desktop && allows == Allows::Everything {
                self.capture_retry = None;
                // Also when capture never stopped: what was held then is released now.
                input.lock().unwrap_or_else(|e| e.into_inner()).recover();
            } else if took && !takes {
                // Without waiting for the viewer's own ReleaseAll, which may never come. What the
                // screen refuses stays pending until the desktop is back.
                input.lock().unwrap_or_else(|e| e.into_inner()).handle(&InputEvent::ReleaseAll);
                if let Some(p) = &self.pads {
                    p.release_all();
                }
            }
        }
        // What was in the way (an elevated window) may be gone without any input from the viewer. Not while its
        // input waits, and what waited comes first after that.
        let holds = waiting::hold(input, &self.control).on;
        if !(std::mem::replace(&mut self.held, holds) || holds) {
            input.lock().unwrap_or_else(|e| e.into_inner()).retry_due();
        }
        // Only a viewer that sent text can hear it.
        if input.lock().unwrap_or_else(|e| e.into_inner()).text_missing() {
            log(&format!("session {}: not all of a typed text was seen where it went", self.who));
            self.out.send(HostMsg::TextMissing.encode());
        }
        if let (Some(m), true) = (msg, self.tell_screen) {
            self.out.send(m.encode());
        }
    }

    fn send_all(&self, msgs: Vec<HostMsg>) {
        for m in msgs {
            self.out.send(m.encode());
        }
    }

    /// Answers SelectDisplay, notices displays coming and going, and ends the capture when another
    /// display is to be streamed.
    fn check_displays(&mut self, platform: &P) {
        let Some(d) = &mut self.displays else { return };
        let picked = std::mem::take(&mut *self.control.select.lock().unwrap());
        let now = Instant::now();
        // A new capture starts from the current list.
        let fresh = (self.pipe.is_some() || self.paused) && self.displays_checked.is_some_and(|t| now.duration_since(t) < DISPLAYS_EVERY);
        if fresh && picked.is_empty() {
            return;
        }
        let mut msgs = vec![];
        if let Some(list) = platform.displays() {
            msgs = d.refresh(list);
            if let Some(s) = &self.streams {
                s.displays(d.all());
            }
        }
        self.displays_checked = Some(now);
        for id in picked {
            self.picks += 1;
            if self.picks <= 20 || self.picks.is_power_of_two() {
                log(&format!("session {}: the viewer picked display {id}", self.who));
            }
            msgs.extend(d.select(id));
            self.switch_failures = 0;
            self.capture_retry = None;
        }
        let switch = self.pipe.as_ref().is_some_and(|p| d.needs_switch() || !platform.capture_current(p));
        self.send_all(msgs);
        if switch {
            self.drop_pipe();
        }
    }

    /// Capture of the new display didn't start. On a prompt or the lock screen no
    /// capture does, so that doesn't count.
    fn switch_failed(&mut self) {
        let Some(d) = self.displays.as_mut().filter(|d| d.switching()) else { return };
        if self.screen.seen() != Screen::Desktop {
            return;
        }
        self.switch_failures += 1;
        if self.switch_failures >= SWITCH_TRIES {
            log(&format!("session {}: the new display can't be captured; going back", self.who));
            d.give_up();
            self.switch_failures = 0;
        }
    }

    /// Fits the display to the viewer if something new asks for it, with the capture ended. Never
    /// waits for the desktop. False = no capture now.
    fn check_fit(&mut self, platform: &P) -> bool {
        let Some(fit) = &mut self.fit else { return true };
        if let Some(p) = self.control.display_pref.lock().unwrap().take() {
            log(&format!("session {}: the viewer chose display mode {p}", self.who));
            fit.wish(p);
            // Always answered: the viewer's menu then shows what holds.
            self.info_sent = None;
        }
        if let Some(s) = self.control.viewer_screen.lock().unwrap().take() {
            fit.viewer_screen(s);
        }
        let desktop = self.screen.seen() == Screen::Desktop;
        let display = self.displays.as_ref().and_then(|d| d.target());
        let fps = self.control.fps.load(Ordering::SeqCst);
        let step = fit.step(display, fps, desktop, || platform.device(display));
        let wait = desktop && self.pipe.is_none() && fit.should_wait();
        match step {
            Step::EndCapture => {
                self.drop_pipe();
                self.capture_retry = None;
                if let Some(f) = &mut self.fit {
                    f.go();
                }
                return false;
            }
            Step::Wait => return false,
            Step::Changed => self.check_displays(platform),
            Step::Nothing => {}
        }
        self.tell_display();
        !wait
    }

    /// DisplayInfo, when it's another one than the viewer has.
    fn tell_display(&mut self) {
        let (Some(preference), Some(pipe)) = (self.fit.as_ref().and_then(|f| f.pref()), &self.pipe) else { return };
        let r = pipe.output().rect;
        let px = |v: i32| v.clamp(0, u16::MAX as i32) as u16;
        let m = HostMsg::DisplayInfo { preference, mode_w: px(r.width()), mode_h: px(r.height()), hidpi: false };
        if self.info_sent.as_ref() != Some(&m) {
            self.out.send(m.encode());
            self.info_sent = Some(m);
        }
    }

    /// The sender is behind: don't encode new frames now.
    fn busy(&self) -> bool {
        if self.udp.on() {
            return self.udp.backed_up();
        }
        self.out.busy() || self.out.unconfirmed().is_some_and(|left| self.line.backed_up(left))
    }

    fn need_keyframe(&mut self) {
        self.await_keyframe = true;
        self.control.request_keyframe();
    }

    /// The bitrate without the line's limit.
    fn kbps(&self) -> u32 {
        Limit { fps: 0, step: self.step }.kbps(self.full_kbps)
    }

    fn full_bps(&self) -> u64 {
        u64::from(self.kbps()) * 1000
    }

    /// Goes by what the other streams leave for this one.
    fn follow_share(&mut self, fps: u32) -> u32 {
        let Some(s) = &self.streams else { return fps };
        let l = s.share.limit(self.stream, fps);
        if l.step != self.step {
            self.step = l.step;
            self.follow_ceiling();
        }
        l.fps
    }

    /// The bitrate without the line's limit has changed, or what carries the video.
    fn follow_ceiling(&mut self) {
        let full = self.full_bps();
        let bps = self.udp.set_ceiling(full).unwrap_or_else(|| {
            self.line.rate.set_ceiling(full);
            self.line.rate.bitrate()
        });
        self.follow_line(bps);
    }

    fn follow_line(&mut self, bps: u64) {
        self.rate = bps;
        self.cut = if self.udp.on() { self.udp.limited() } else { self.line.rate.limited() };
        self.set_bitrate((bps / 1000) as u32);
    }

    /// Looks at how fast the TCP connection takes the video, and keeps what is known of the line.
    fn check_line(&mut self) {
        if !self.udp.on() {
            if let Some((sent, left)) = self.out.under_way() {
                if self.line.look(now_us(), sent, left) {
                    self.follow_line(self.line.rate.bitrate());
                }
            }
        }
        if let Some(p) = self.place.filter(|_| self.kept.elapsed() >= Duration::from_secs(1)) {
            self.kept = Instant::now();
            let known = self.udp.known().unwrap_or(self.line.rate.known());
            p.remember(Learned { known, failures: self.udp.failures() });
        }
    }

    /// The viewer learns on TCP that the video moves to the path: only after what is still on its way
    /// there. Until then the video may as well stay.
    fn may_move(&mut self) -> bool {
        let since = *self.path_waits.get_or_insert_with(Instant::now);
        let left = self.out.under_way().map_or(0, |(_, left)| left);
        let may = left < 32 << 10 || since.elapsed() >= Duration::from_secs(2);
        if may {
            self.path_waits = None;
        }
        may
    }

    /// Tells the others how this stream gets on: `sent` = a picture was encoded in this time, None =
    /// there is none to encode.
    fn note(&mut self, sent: Option<Duration>, period: Duration) {
        let Some(s) = &self.streams else { return };
        let now = Instant::now();
        let waited = self.waiting.take().map(|t| now.duration_since(t));
        let cut = self.cut && self.rate * 10 < self.full_bps() * 6;
        s.share.note(self.stream, sent.map(|t| cut || t > period || waited.is_some_and(|w| w > period / 2)), now);
    }

    /// A picture is due and can't be sent.
    fn wait_for_room(&mut self) {
        let Some(s) = &self.streams else { return };
        let now = Instant::now();
        if now.duration_since(*self.waiting.get_or_insert(now)) >= Duration::from_millis(100) {
            s.share.note(self.stream, Some(true), now);
            self.waiting = Some(now);
        }
    }

    fn check_udp(&mut self) {
        let from_viewer = std::mem::take(&mut *self.control.udp.lock().unwrap());
        for t in self.udp.step(from_viewer) {
            match t {
                Todo::Tell(m) => {
                    self.out.send(m);
                }
                Todo::Down(m, known) => {
                    self.out.send(m);
                    self.send_config();
                    self.need_keyframe();
                    let sent = self.out.under_way().map_or(0, |(sent, _)| sent);
                    self.line = TcpLine::new(self.full_bps(), Some(known), sent);
                    self.follow_ceiling();
                }
                Todo::Bitrate(bps) => self.follow_line(bps),
                // Unless one was made in the meantime.
                Todo::Keyframe if self.udp.keyframe_unsent() => {}
                Todo::Keyframe => self.need_keyframe(),
            }
        }
        // Not before there is a picture to send: only then is the bitrate known.
        if self.udp.ready() && self.params.is_some() && self.may_move() {
            if let Some(m) = self.udp.begin(self.full_bps(), Some(self.line.rate.known_elsewhere())) {
                self.follow_ceiling();
                self.send_config();
                self.out.send(m);
                self.need_keyframe();
            }
        }
        self.check_line();
        if let Some(p) = self.params {
            let want = self.path_kbps.unwrap_or(self.full_kbps);
            // At the start it rises fast.
            let wait = if want / 2 >= p.kbps { BITRATE_REBUILD / 6 } else { BITRATE_REBUILD };
            if want.abs_diff(p.kbps) > p.kbps / 4 && self.built.elapsed() >= wait {
                self.control.reconfig.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Tells the viewer what the next frames are. False = the connection is closed.
    fn send_config(&self) -> bool {
        let ok = self.out.send(HostMsg::VideoConfig(self.sent).encode());
        ok && (self.sent_mode != Mode::Hybrid || self.out.send(HostMsg::SharpLayerConfig(sharp_config(self.sent)).encode()))
    }

    fn set_bitrate(&mut self, kbps: u32) {
        if self.pipe.as_mut().is_some_and(|p| p.set_bitrate(kbps)) {
            self.path_kbps = None;
            if let Some(p) = &mut self.params {
                p.kbps = self.full_kbps;
            }
        } else {
            self.path_kbps = Some(kbps).filter(|k| *k < self.full_kbps);
        }
    }

    fn step(&mut self, platform: &P, input: &Mutex<P::Input>, cursor: &P::Cursor) {
        let now = now_us();
        if self.stats.due(now) {
            let video = self.sent_video();
            log(&format!("session {}: {}", self.who, self.stats.period(now, &video)));
        }
        self.check_screen(platform, input);
        self.check_displays(platform);
        self.check_streams(platform, input, cursor);
        self.check_udp();
        if self.control.restart.swap(false, Ordering::SeqCst) {
            self.drop_pipe();
        }
        if self.paused || self.held_back() {
            self.drop_pipe();
            self.failing = None;
            thread::sleep(Duration::from_millis(20));
            return;
        }
        if !self.check_fit(platform) {
            thread::sleep(Duration::from_millis(5));
            return;
        }
        if self.pipe.is_none() {
            if self.capture_retry.is_some_and(|t| Instant::now() < t) {
                thread::sleep(Duration::from_millis(50));
                return;
            }
            let target = self.displays.as_ref().and_then(|d| d.target());
            if let (Some(s), Some(t)) = (self.streams.as_ref().filter(|_| self.stream == 0), target) {
                if !s.make_room(t) || self.threads.has(t) {
                    thread::sleep(Duration::from_millis(5));
                    return;
                }
            }
            match platform.pipeline(target) {
                Ok(p) => {
                    self.announce = p.display();
                    let o = p.output();
                    log(&format!(
                        "session {}: capturing {} ({}x{} at {},{}, scale {})",
                        self.who,
                        o.name,
                        o.rect.width(),
                        o.rect.height(),
                        o.rect.left,
                        o.rect.top,
                        o.scale
                    ));
                    input.lock().unwrap_or_else(|e| e.into_inner()).set_output(&o);
                    cursor.set_output(&o);
                    self.last_error = None;
                    self.capture_retry = None;
                    self.next_due = Instant::now();
                    self.pipe = Some(p);
                    self.control.reconfig.store(true, Ordering::SeqCst);
                    self.control.request_keyframe();
                }
                Err(e) => {
                    self.error(format!("capture unavailable: {e}; retrying"));
                    self.switch_failed();
                    self.capture_retry = Some(Instant::now() + CAPTURE_RETRY);
                    self.failing.get_or_insert_with(Instant::now);
                    return;
                }
            }
        }
        {
            let mut due = self.control.view_due.lock().unwrap();
            if due.is_some_and(|t| Instant::now() >= t) {
                *due = None;
                self.control.reconfig.store(true, Ordering::SeqCst);
            }
        }
        if self.control.reconfig.swap(false, Ordering::SeqCst) {
            if let Err(e) = self.configure(cursor) {
                self.error(format!("encoder setup failed: {e}; retrying"));
                self.switch_failed();
                self.drop_pipe();
                self.failing.get_or_insert_with(Instant::now);
                thread::sleep(SETUP_RETRY);
                return;
            }
            self.failing = None;
        }
        if !self.await_keyframe && self.udp.keyframe_unsent() {
            // It answers every request made so far.
            self.keyframe_acked = self.control.keyframe_req.load(Ordering::SeqCst);
        }
        let fps = self.follow_share(self.control.fps.load(Ordering::SeqCst).max(1));
        let period = Duration::from_micros(1_000_000 / fps as u64);
        let want = self.has_frame && (self.dirty || self.control.keyframe_req.load(Ordering::SeqCst) > self.keyframe_acked);
        let timeout = match (want, self.busy()) {
            // Due now: don't wait for another picture, just collect any.
            (true, false) => self.next_due.saturating_duration_since(Instant::now()).min(Duration::from_millis(50)),
            (true, true) => Duration::from_millis(4), // the sender is behind: check again soon
            _ => Duration::from_millis(50),
        };
        let timeout = match self.hybrid.due() {
            _ if self.sent_mode != Mode::Hybrid || want => timeout,
            _ if self.hybrid.pending() => timeout.min(Duration::from_millis(4)),
            // Passed = something else is in the way: look again soon.
            Some(t) => timeout.min(t.saturating_duration_since(Instant::now()).max(Duration::from_millis(4))),
            None => timeout,
        };
        let Some(p) = self.pipe.as_mut() else { return };
        match p.acquire(timeout) {
            Ok(Some(us)) => {
                let merged = p.merged();
                if self.sent_mode == Mode::Hybrid {
                    self.hybrid.captured(p.changed(), Instant::now());
                }
                self.stats.captured(merged, self.dirty, self.busy());
                self.new_picture(us);
                if let Some(f) = &mut self.fit {
                    f.picture();
                }
            }
            Ok(None) => {}
            Err(f) => return self.fault(f),
        }
        let busy = self.busy();
        let Some(p) = self.pipe.as_mut() else { return };
        let mut frames = Vec::new();
        let keyframe_req = self.control.keyframe_req.load(Ordering::SeqCst);
        let keyframe = keyframe_req > self.keyframe_acked;
        let due = self.has_frame && Instant::now() >= self.next_due && !busy;
        if !due || !(self.dirty || keyframe) {
            // Nothing to encode now: still collect a frame the encoder finished late, or the viewer
            // would keep the previous picture until the screen changes again.
            let mut r = p.idle(&mut frames);
            // If due here, neither a new picture nor a keyframe is waiting. Give
            // late output priority too, and don't queue a refresh behind a send.
            if due && self.sent_mode == Mode::Fast && !self.await_keyframe && r.is_ok() && frames.is_empty() && self.out.queued.load(Ordering::SeqCst) == 0 {
                match p.refresh(&mut frames) {
                    Ok(Some(start)) => self.next_due = next_frame_due(self.next_due, start, period),
                    Ok(None) => {}
                    Err(e) => r = Err(e),
                }
            }
            if !(self.has_frame && (self.dirty || keyframe)) {
                self.note(None, period);
            } else if busy && Instant::now() >= self.next_due {
                self.wait_for_room();
            }
            self.send_frames(frames);
            match r {
                Ok(()) => self.sharpen(),
                Err(f) => self.fault(f),
            }
            return;
        }
        let r = p.encode(keyframe, self.frame_us, keyframe_req, &mut frames);
        if let Ok(Some(start)) = r {
            self.dirty = false;
            self.next_due = next_frame_due(self.next_due, start, period);
            self.hybrid.submitted(self.frame_us);
            self.note(Some(start.elapsed()), period);
        } else if r.is_ok() {
            self.wait_for_room();
        }
        // Not started: busy with an earlier picture, this one is encoded on a later step.
        self.send_frames(frames);
        match r {
            Ok(_) => self.sharpen(),
            Err(f) => self.fault(f),
        }
    }

    /// Hybrid mode: sends a sharp picture that is finished, or asks for one when it is time.
    fn sharpen(&mut self) {
        // The gate: as in `send_frames`.
        if self.sent_mode != Mode::Hybrid || self.params.is_none() || self.gate.allows() == Allows::Nothing {
            return;
        }
        let now = Instant::now();
        // Everything captured was sent, and nothing more is on its way.
        let settled = self.has_frame
            && !self.dirty
            && !self.await_keyframe
            && self.control.keyframe_req.load(Ordering::SeqCst) <= self.keyframe_acked
            && !self.busy()
            && self.out.queued.load(Ordering::SeqCst) == 0;
        let limit = size_limit(self.kbps().min((self.rate / 1000) as u32));
        let Some(p) = self.pipe.as_mut() else { return };
        if !self.hybrid.pending() {
            if !settled || !self.hybrid.wanted(now) {
                return;
            }
            self.sharp_us = now_us();
            self.hybrid.asked();
            if let Err(e) = p.sharpen(limit) {
                return self.no_sharp(e);
            }
        }
        let data = match p.sharpened() {
            Ok(Some(d)) => d,
            Ok(None) => return,
            Err(e) => return self.no_sharp(e),
        };
        // After a lost keyframe the canvas is wrong until the next one, which covers it anyway.
        let lost = self.await_keyframe;
        match self.hybrid.finished(Instant::now()) {
            Finished::Send { patch } if !lost => {
                self.dirty |= patch;
                self.frame_id = self.frame_id.wrapping_add(1);
                self.stats.sharpened(data.len(), now_us().saturating_sub(self.sharp_us));
                self.stats.sent(data.len(), self.udp.on());
                let flags = FRAME_FLAG_KEYFRAME | FRAME_FLAG_REFRESH | FRAME_FLAG_SHARP;
                let m = HostMsg::VideoFrame { frame_id: self.frame_id, capture_time_us: self.sharp_us, flags, rects: None, data }.encode();
                if self.udp.on() {
                    self.udp.send(m, false, true);
                } else {
                    self.out.send(m);
                }
            }
            _ => {}
        }
    }

    fn no_sharp(&mut self, e: NoSharp) {
        self.hybrid.failed(&e, Instant::now());
        self.error(match e {
            NoSharp::Busy(e) => format!("no sharp picture now ({e}); trying again later"),
            NoSharp::Failed(e) => format!("no sharp picture ({e}); trying again"),
        });
    }

    /// Queues encoded access units as VideoFrames, each with the capture time of its picture.
    fn send_frames(&mut self, frames: Vec<EncodedFrame>) {
        // Beside `Sender`: these may go over UDP.
        if self.gate.allows() == Allows::Nothing {
            return self.need_keyframe();
        }
        let now = now_us();
        for f in frames {
            self.stats.encoded(f.capture_us, now);
            let rects = if self.sent_mode == Mode::Hybrid { self.hybrid.encoded(f.capture_us, f.keyframe, Instant::now()) } else { None };
            if f.keyframe {
                // Answers the requests made before its input was submitted, not later ones.
                self.keyframe_acked = self.keyframe_acked.max(f.request_gen);
                self.await_keyframe = false;
            } else if self.await_keyframe {
                continue;
            }
            self.frame_id = self.frame_id.wrapping_add(1);
            self.stats.sent(f.data.len(), self.udp.on());
            let m = HostMsg::VideoFrame {
                frame_id: self.frame_id,
                capture_time_us: f.capture_us,
                flags: (if f.keyframe { FRAME_FLAG_KEYFRAME } else { 0 }) | (if f.refresh { FRAME_FLAG_REFRESH } else { 0 }),
                rects,
                data: f.data,
            };
            if self.udp.on() {
                self.udp.send(m.encode(), f.keyframe, false);
            } else if !self.out.send(m.encode()) {
                return;
            }
        }
    }

    /// (Re)builds the encoder for the current display, view size, bitrate and fps; tells the viewer
    /// (VideoConfig) when the encoded configuration changed.
    fn configure(&mut self, cursor: &P::Cursor) -> Result<(), String> {
        let view_w = *self.control.view_w.lock().unwrap();
        let fps = self.control.fps.load(Ordering::SeqCst).max(1);
        let mode = self.mode();
        let Some(p) = self.pipe.as_mut() else { return Ok(()) };
        let o = p.output();
        let nw = o.rect.width() as u32;
        let bitrate = self.control.bitrate.load(Ordering::SeqCst);
        let size = |codec| encode_size(nw, o.rect.height() as u32, view_w, codec);
        let full = |codec, mode| if bitrate == 0 { default_bitrate_kbps(size(codec).0, size(codec).1, fps, codec, mode) } else { bitrate };
        // The first one starts at what the line is known to take: its first picture is a big one.
        let first = (self.full_kbps == 0).then(|| (self.line.rate.bitrate() / 1000) as u32);
        let limit = self.path_kbps.or(first).unwrap_or(u32::MAX);
        let params = |codec, mode| EncodeParams { width: size(codec).0, height: size(codec).1, codec, kbps: full(codec, mode).min(limit), fps, mode };
        let mut want = params(codec_for(mode, self.codec), mode);
        if self.params == Some(want) {
            return Ok(());
        }
        self.params = None;
        let mut r = p.configure(&want);
        if let (Err(Fault::Encoder(e)), Mode::Sharp) = (&r, want.mode) {
            log(&format!("session {}: 4:4:4 for every frame doesn't work ({e}); using hybrid mode", self.who));
            self.no_sharp_stream = true;
            want = params(self.codec, Mode::Hybrid);
            r = p.configure(&want);
        }
        if let (Err(Fault::Encoder(e)), Codec::Hevc) = (&r, want.codec) {
            log(&format!("session {}: no working HEVC encoder ({e}); using H.264", self.who));
            self.codec = Codec::H264;
            want = params(self.codec, want.mode);
            r = p.configure(&want);
        }
        r.map_err(|f| match f {
            Fault::Lost(e) | Fault::Encoder(e) => e,
            f => format!("{f:?}"),
        })?;
        let (used, mode, width, height) = (want.codec, want.mode, want.width, want.height);
        self.params = Some(want);
        self.built = Instant::now();
        self.full_kbps = full(used, mode);
        self.hybrid.reset((width, height));
        self.follow_ceiling();
        if let Some(s) = &self.streams {
            s.share.set(self.stream, width, height, fps);
        }
        cursor.set_scale(cursor_scale(width, nw));
        let cfg = video_config(width, height, used, mode, o.scale);
        // A new encoder starts with a keyframe; make sure the first frame goes out soon.
        self.dirty = self.has_frame;
        self.control.request_keyframe();
        let announce = self.announce.take();
        let other_display = self.displays.as_ref().is_some_and(|d| announce.is_some() && d.streamed().is_some() && d.streamed() != announce);
        let new = std::mem::take(&mut self.tell_config) || cfg != self.sent || mode != self.sent_mode || other_display;
        if new {
            log(&format!("session {}: new video configuration {} {width}x{height}, {} mode", self.who, used.name(), mode.name()));
            // Through the sender thread: it must reach the viewer before the frames that use it.
            (self.sent, self.sent_mode) = (cfg, mode);
            self.send_config();
        }
        // After VideoConfig and before the keyframe (§3.5).
        if let (Some(id), Some(d)) = (announce, &mut self.displays) {
            self.switch_failures = 0;
            let msgs = d.captured(id);
            self.send_all(msgs);
        }
        // Its frames are a new epoch, which starts with a keyframe (§9.6). Last, because they may
        // be there before anything else that goes on TCP.
        if new && self.udp.on() {
            if let Some(m) = self.udp.begin(self.full_bps(), None) {
                self.out.send(m);
            }
            self.await_keyframe = true;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::person::Nobody;
    use crate::crypto::{Opener, Sealer};
    use crate::host::auth::Hello;
    use crate::lock::Lock;
    use crate::protocol::{ClientMsg, CAP_H264_420, CAP_HEVC_420};
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::MutexGuard;

    mod streams;
    mod waiting;

    /// A desktop that exists only here: what the session asked of it, and the pictures it shows.
    #[derive(Default)]
    struct Desk {
        hevc: bool,
        /// Its encoder can be created.
        hevc_starts: bool,
        /// Pictures the pipeline hasn't returned yet (capture times).
        pictures: Vec<u64>,
        /// Returned once by the next `acquire`.
        fault: Option<Fault>,
        /// Where the next main capture starts, and where input and cursor were told it is.
        output: Option<OutputInfo>,
        input_output: Option<OutputInfo>,
        cursor_output: Option<OutputInfo>,
        screen: Option<Screen>,
        /// Nobody can tell what it shows.
        unclear: bool,
        /// What somebody here has allowed; None = nobody is asked.
        allows: Option<Allows>,
        /// The lock screen comes when files were asked about this often.
        locks_after: Option<u32>,
        recovered: u32,
        retries: u32,
        silent: u32,
        text_missing: bool,
        held_back: u32,
        /// The next `acquire` panics.
        broken: bool,
        /// What `displays` lists; empty = no choice.
        displays: Vec<MacDisplay>,
        /// Capture of this display never starts.
        dead: Option<u32>,
        /// Fits the displays, whose monitors are these.
        fit: Option<Arc<Keeper>>,
        monitors: Option<crate::host::fit::switch::tests::Fake>,
        pipelines: u32,
        configured: Vec<EncodeParams>,
        input: Vec<InputEvent>,
        hold: Hold,
        finished: bool,
        input_caps: u32,
        pointer_caps: u32,
        /// None = a platform without game controllers.
        pads: Option<Arc<crate::host::pads::fake::Desk>>,
        /// The encoder can change its bitrate, and what it was told.
        live_bitrate: bool,
        bitrates: Vec<u32>,
        /// Capture time of a Fast mode refresh ready to send.
        refresh: Option<u64>,
        /// HEVC 4:4:4: the sharp pictures and rects the pipeline gives, and how many it was asked for.
        hevc444: bool,
        sharp_stream: bool,
        sharp: Vec<Result<Option<Vec<u8>>, NoSharp>>,
        sharpened: u32,
        changed: Option<Vec<Rect>>,
        copied: Vec<String>,
        updates: Option<Arc<HostUpdates>>,
        /// On this computer, when the session starts.
        copied_here: Option<String>,
        /// The same for files, and what a `FilePull` finds.
        files_here: Vec<std::path::PathBuf>,
        /// They are marked as a secret.
        secret_here: bool,
        power: Option<Arc<crate::host::power::tests::FakeDesk>>,
        /// This desk can promise files, and what it was given.
        promises: bool,
        /// What a viewer may look through (§15).
        places: Option<crate::host::folders::Places>,
        promised: Option<crate::paste::Paste>,
        /// How often the promise changed, and whether it was taken off at the end.
        promise_changes: u32,
        promise_stopped: bool,
        /// The running clipboard sync, the clipboard's marker, and how often a secret was taken off it.
        clip: Option<Arc<Mutex<ClipSync>>>,
        marker: u64,
        secrets_removed: u32,
        /// None = a platform without file transfer.
        downloads: Option<std::path::PathBuf>,
        cursor_scale: f32,
        cursor_stopped: bool,
        /// What shows administrator prompts and the lock screen.
        broker: Option<Arc<crate::secure::agent::tests::Fake>>,
        /// What it can do for several displays at once.
        more: Option<More>,
        /// The displays next to the main one: pictures that weren't returned yet, how many captures
        /// run, and whether the next `acquire` panics.
        others: std::collections::BTreeMap<u32, Other>,
        /// Pointer moves on them.
        moved_on: Vec<(String, bool, f32, f32)>,
        /// Touch and pen on them, and the streams that nothing touches any more.
        pointed_on: Vec<(u8, String, InputEvent)>,
        left: Vec<u8>,
        /// What the pointer thread was told last: the main one is sent, and streams with scales.
        pointer: (bool, Vec<(u8, String, f32)>),
        /// The viewer's microphone, while it is on.
        microphone: Option<Arc<crate::host::microphone::Feed>>,
    }

    #[derive(Default)]
    struct Other {
        pictures: Vec<u64>,
        running: u32,
        started: u32,
        broken: bool,
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Desk>>);

    impl Fake {
        fn desk(&self) -> MutexGuard<'_, Desk> {
            self.0.lock().unwrap()
        }

        /// Waits until `f` holds for what the session did so far.
        fn wait(&self, what: &str, f: impl Fn(&Desk) -> bool) {
            let end = Instant::now() + Duration::from_secs(60);
            while !f(&self.desk()) {
                assert!(Instant::now() < end, "timed out: {what}");
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    impl Fake {
        /// Something is copied on this computer during the session.
        fn copy(&self, f: impl FnOnce(&mut ClipSync, u64)) {
            self.wait("the clipboard", |d| d.clip.is_some());
            let (sync, marker) = {
                let mut d = self.desk();
                d.marker += 1;
                (d.clip.clone().unwrap(), d.marker)
            };
            let mut sync = sync.lock().unwrap();
            f(&mut sync, marker);
        }

        fn copy_text(&self, s: &str) {
            self.copy(|c, m| {
                if c.changed(m, false) {
                    c.local(crate::clipboard::LocalClip::Text(s.into()), false, m);
                }
            });
        }

        fn copy_files(&self, files: Vec<std::path::PathBuf>) {
            self.copy(|c, m| {
                if c.changed_to_files(m, false) {
                    c.files(files, m);
                }
            });
        }
    }

    fn screen() -> OutputInfo {
        OutputInfo { name: "TEST-1".into(), rect: PxRect { left: 0, top: 0, right: 2560, bottom: 1440 }, scale: 1.5 }
    }

    impl Platform for Fake {
        type Pipeline = FakePipe;
        type Input = Fake;
        type Cursor = FakeCursor;
        type Clipboard = FakeClipboard;
        type Sound = ();
        const TYPE: HostType = HostType::Linux;
        fn hevc_available(&self) -> bool {
            self.desk().hevc
        }
        fn hevc444_available(&self) -> bool {
            self.desk().hevc444
        }
        fn output(&self) -> Result<OutputInfo, String> {
            Ok(screen())
        }
        fn gate(&self) -> Gate {
            let f = self.clone();
            if self.desk().allows.is_some() { Gate::new(move || f.desk().allows.unwrap()) } else { Gate::default() }
        }

        fn power(&self) -> Option<Arc<dyn PowerDesk>> {
            self.desk().power.clone().map(|p| p as Arc<dyn PowerDesk>)
        }
        fn screen(&self) -> Screen {
            self.desk().screen.unwrap_or(Screen::Desktop)
        }
        fn knows_screen(&self, _: Screen) -> bool {
            !self.desk().unclear
        }
        fn lock(&self) -> crate::lock::Ask {
            let f = self.clone();
            Box::new(move || if f.screen().locked() { Lock::Locked } else { Lock::Open })
        }
        fn displays(&self) -> Option<Vec<MacDisplay>> {
            Some(self.desk().displays.clone()).filter(|d| !d.is_empty())
        }
        fn pipeline(&self, display: Option<u32>) -> Result<FakePipe, String> {
            let mut d = self.desk();
            if display.is_some() && display == d.dead {
                return Err("no picture".into());
            }
            d.pipelines += 1;
            let us = 1000 * d.pipelines as u64;
            d.pictures.push(us);
            let mut out = d.output.clone().unwrap_or_else(screen);
            if let Some(m) = &d.monitors {
                let mode = m.pc().monitors[0].mode;
                (out.rect.right, out.rect.bottom) = (mode.w as i32, mode.h as i32);
            }
            Ok(FakePipe(self.clone(), display, false, out))
        }
        fn device(&self, display: Option<u32>) -> Option<String> {
            Some(format!("DISPLAY{}", display?))
        }
        fn more(&self) -> Option<More> {
            self.desk().more
        }
        fn another(&self, display: u32) -> Option<Capture<FakePipe>> {
            let desk = self.clone();
            Some(Box::new(move || {
                let mut d = desk.desk();
                let Some(at) = d.displays.iter().find(|x| x.id == display && d.dead != Some(display)).cloned() else { return Err("no picture".into()) };
                let rect = PxRect { left: at.x, top: at.y, right: at.x + i32::from(at.width), bottom: at.y + i32::from(at.height) };
                let o = d.others.entry(display).or_default();
                (o.running, o.started) = (o.running + 1, o.started + 1);
                o.pictures = vec![1000 * u64::from(display) + u64::from(o.started)];
                Ok(FakePipe(desk.clone(), Some(display), true, OutputInfo { name: format!("TEST-{display}"), rect, scale: 1.5 }))
            }))
        }
        fn input(&self, _: &OutputInfo) -> Fake {
            self.clone()
        }
        fn cursor(&self, _: Sender, _: &OutputInfo, scale: f32) -> Result<FakeCursor, String> {
            self.desk().cursor_scale = scale;
            Ok(FakeCursor(self.clone()))
        }
        fn clipboard(&self, mut sync: ClipSync) -> Result<Option<FakeClipboard>, String> {
            sync.start(1);
            let text = self.desk().copied_here.clone(); // not in the `if`: the lock question needs the desk
            if let Some(t) = text {
                if sync.may_look(2) && sync.changed(2, false) {
                    sync.local(crate::clipboard::LocalClip::Text(t), false, 2);
                }
            }
            let files = self.desk().files_here.clone();
            if !files.is_empty() && sync.may_look(3) && sync.changed_to_files(3, false) {
                sync.files(files, 3);
            }
            let sync = Arc::new(Mutex::new(sync));
            let mut d = self.desk();
            (d.clip, d.marker) = (Some(sync.clone()), 3);
            Ok(Some(FakeClipboard(self.clone(), sync)))
        }
        fn pads(&self) -> Option<Arc<dyn PadDesk>> {
            self.desk().pads.clone().map(|p| Arc::new(p) as _)
        }
        fn broker(&self) -> Option<Arc<dyn crate::secure::agent::Broker>> {
            self.desk().broker.clone().map(|b| b as _)
        }
        fn files(&self) -> Option<Arc<dyn FileDesk>> {
            self.desk().downloads.is_some().then(|| Arc::new(self.clone()) as _)
        }
        fn sound(&self, mut out: AudioOut) -> Result<Option<()>, String> {
            out.push(1000, 48000, 2, &[0.5; 960]);
            Ok(Some(()))
        }
        fn microphone(&self) -> Option<crate::host::microphone::Open> {
            struct Device(Fake);
            impl Drop for Device {
                fn drop(&mut self) {
                    self.0.desk().microphone = None;
                }
            }
            let desk = self.clone();
            Some(Box::new(move |feed| {
                desk.desk().microphone = Some(feed);
                Ok(Box::new(Device(desk.clone())))
            }))
        }
    }

    impl FileDesk for Fake {
        fn download_dir(&self, _: Option<&str>) -> std::path::PathBuf {
            self.desk().downloads.clone().unwrap()
        }
        fn places(&self) -> Option<crate::host::folders::Places> {
            self.desk().places.clone()
        }
        fn copied(&self) -> Result<crate::host::files::OnClipboard, String> {
            let d = self.desk();
            Ok(crate::host::files::OnClipboard { paths: d.files_here.clone(), concealed: d.secret_here })
        }
        fn locked(&self) -> bool {
            let mut d = self.desk();
            if let Some(n) = &mut d.locks_after {
                match n.checked_sub(1) {
                    Some(left) => *n = left,
                    None => (d.locks_after, d.screen) = (None, Some(Screen::Lock)),
                }
            }
            drop(d);
            self.screen().locked()
        }
        fn promise(&self, paste: crate::paste::Paste) -> Option<Result<Box<dyn crate::host::files::Promise>, String>> {
            let mut d = self.desk();
            d.promises.then(|| {
                d.promised = Some(paste);
                Ok(Box::new(self.clone()) as _)
            })
        }
    }

    impl crate::host::files::Promise for Fake {
        fn changed(&self) {
            self.desk().promise_changes += 1;
        }
        fn stop(&self) {
            self.desk().promise_stopped = true;
        }
    }

    /// Capture of the desk, the display asked for, and whether that is one next to the main one, and where it is.
    struct FakePipe(Fake, Option<u32>, bool, OutputInfo);

    impl Drop for FakePipe {
        fn drop(&mut self) {
            if let (true, Some(id)) = (self.2, self.1) {
                self.0.desk().others.get_mut(&id).unwrap().running -= 1;
            }
        }
    }

    impl Pipeline for FakePipe {
        fn output(&self) -> OutputInfo {
            self.3.clone()
        }
        fn display(&self) -> Option<u32> {
            self.1
        }
        fn configure(&mut self, p: &EncodeParams) -> Result<(), Fault> {
            let mut d = self.0.desk();
            d.configured.push(*p);
            // HEVC may be announced, but no encoder starts.
            let starts = match p.mode {
                Mode::Sharp => d.sharp_stream,
                _ => p.codec == Codec::H264 || d.hevc_starts,
            };
            if starts { Ok(()) } else { Err(Fault::Encoder("none".into())) }
        }
        fn set_bitrate(&mut self, kbps: u32) -> bool {
            let mut d = self.0.desk();
            if d.live_bitrate {
                d.bitrates.push(kbps);
            }
            d.live_bitrate
        }
        fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, Fault> {
            if let (true, Some(id)) = (self.2, self.1) {
                let mut d = self.0.desk();
                let o = d.others.get_mut(&id).unwrap();
                if std::mem::take(&mut o.broken) {
                    drop(d);
                    panic!("bug in the video code (expected by a test)");
                }
                if !o.pictures.is_empty() {
                    return Ok(Some(o.pictures.remove(0)));
                }
                drop(d);
                thread::sleep(timeout.min(Duration::from_millis(2)));
                return Ok(None);
            }
            if self.0.desk().broken {
                panic!("bug in the video code (expected by a test)");
            }
            {
                let mut d = self.0.desk();
                if let Some(f) = d.fault.take() {
                    return Err(f);
                }
                if !d.pictures.is_empty() {
                    return Ok(Some(d.pictures.remove(0)));
                }
            }
            thread::sleep(timeout.min(Duration::from_millis(2)));
            Ok(None)
        }
        fn encode(&mut self, keyframe: bool, capture_us: u64, request_gen: u64, out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault> {
            out.push(EncodedFrame { data: capture_us.to_be_bytes().to_vec(), keyframe, refresh: false, capture_us, request_gen });
            Ok(Some(Instant::now()))
        }
        fn idle(&mut self, _: &mut Vec<EncodedFrame>) -> Result<(), Fault> {
            Ok(())
        }
        fn refresh(&mut self, out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault> {
            let Some(capture_us) = self.0.desk().refresh.take() else { return Ok(None) };
            out.push(EncodedFrame { data: capture_us.to_be_bytes().to_vec(), keyframe: false, refresh: true, capture_us, request_gen: 0 });
            Ok(Some(Instant::now()))
        }
        fn changed(&self) -> Option<Vec<Rect>> {
            self.0.desk().changed.clone()
        }
        fn sharpen(&mut self, _: usize) -> Result<(), NoSharp> {
            self.0.desk().sharpened += 1;
            Ok(())
        }
        fn sharpened(&mut self) -> Result<Option<Vec<u8>>, NoSharp> {
            let mut d = self.0.desk();
            if d.sharp.is_empty() { Ok(None) } else { d.sharp.remove(0) }
        }
    }

    impl InputSink for Fake {
        fn handle(&mut self, ev: &InputEvent) {
            assert_ne!(*ev, InputEvent::Locks(0x7F), "a test's panic");
            self.desk().input.push(ev.clone());
        }
        fn hold(&self) -> Hold {
            self.desk().hold
        }
        fn hold_begins(&mut self) {
            self.desk().held_back += 1;
        }
        fn caps(&self) -> u32 {
            self.desk().input_caps
        }
        fn pointer_caps(&self) -> u32 {
            self.desk().pointer_caps
        }
        fn set_output(&mut self, out: &OutputInfo) {
            self.desk().input_output = Some(out.clone());
        }
        fn move_on(&mut self, out: &OutputInfo, fresh: bool, x: f32, y: f32) {
            self.desk().moved_on.push((out.name.clone(), fresh, x, y));
        }
        fn point_on(&mut self, stream: u8, out: &OutputInfo, ev: &InputEvent) {
            self.desk().pointed_on.push((stream, out.name.clone(), ev.clone()));
        }
        fn leave(&mut self, stream: u8) {
            self.desk().left.push(stream);
        }
        fn recover(&mut self) {
            self.desk().recovered += 1;
        }
        fn retry_due(&mut self) {
            self.desk().retries += 1;
        }
        fn viewer_silent(&mut self) {
            self.desk().silent += 1;
        }
        fn text_missing(&mut self) -> bool {
            std::mem::take(&mut self.desk().text_missing)
        }
        fn finish(&mut self) {
            self.desk().finished = true;
        }
    }

    struct FakeClipboard(Fake, Arc<Mutex<ClipSync>>);

    impl ClipboardTask for FakeClipboard {
        fn apply(&self, d: ClipboardData, privacy: ClipboardPrivacy) {
            let mut sync = self.1.lock().unwrap();
            let mut desk = self.0.desk();
            if let Some(crate::host::clipboard::Apply::Set { text, .. }) = sync.incoming(d, privacy, desk.marker) {
                desk.marker += 1;
                sync.applied(desk.marker);
                desk.copied.extend(text);
            }
        }
        const SWITCHES: bool = true;
        fn switched(&self) {
            let mut sync = self.1.lock().unwrap();
            let gone = sync.switched(self.0.desk().marker);
            self.remove(&mut sync, gone);
        }
    }

    impl FakeClipboard {
        fn remove(&self, sync: &mut ClipSync, gone: bool) {
            if gone {
                let mut desk = self.0.desk();
                desk.marker += 1;
                desk.secrets_removed += 1;
                sync.cleared(Some(desk.marker));
            }
        }
    }

    impl Drop for FakeClipboard {
        fn drop(&mut self) {
            self.0.desk().clip = None;
            let mut sync = self.1.lock().unwrap();
            let gone = sync.ended(self.0.desk().marker);
            self.remove(&mut sync, gone);
        }
    }

    struct FakeCursor(Fake);

    impl CursorTask for FakeCursor {
        fn set_output(&self, out: &OutputInfo) {
            self.0.desk().cursor_output = Some(out.clone());
        }
        fn set_scale(&self, scale: f32) {
            self.0.desk().cursor_scale = scale;
        }
        fn set_others(&self, main: bool, others: Vec<(u8, OutputInfo, f32)>) {
            self.0.desk().pointer = (main, others.into_iter().map(|(s, o, scale)| (s, o.name, scale)).collect());
        }
    }

    impl Drop for FakeCursor {
        fn drop(&mut self) {
            self.0.desk().cursor_stopped = true;
        }
    }

    struct Viewer {
        s: TcpStream,
        sealer: Sealer,
        opener: Opener,
        host: Option<thread::JoinHandle<()>>,
        stop: Arc<AtomicBool>,
    }

    impl Viewer {
        fn new(desk: &Fake, caps: u32) -> Viewer {
            Viewer::with(desk, caps, None, None)
        }

        fn with(desk: &Fake, caps: u32, grant: Option<crate::cloud::grants::Grant>, audit: Option<Arc<AuditQueue>>) -> Viewer {
            Viewer::start(desk, caps, grant, audit, FileOptions::default(), false, Arc::new(Nobody), None)
        }

        /// One that asks for a `Mode`.
        fn in_mode(desk: &Fake, caps: u32, mode: u8) -> Viewer {
            Viewer::begin(desk, caps, mode, None, None, FileOptions::default(), false, Arc::new(Nobody), None)
        }

        fn handing(desk: &Fake, caps: u32, grant: Option<crate::cloud::grants::Grant>, handover: crate::away::settings::Handover) -> Viewer {
            Viewer::start(desk, caps, grant, None, FileOptions::default(), false, Arc::new(Nobody), Some(handover))
        }

        /// A connection that is only for files.
        fn files(desk: &Fake, files: FileOptions, person: Arc<dyn Person>) -> Viewer {
            Viewer::start(desk, crate::protocol::CAP_FILES, None, None, files, true, person, None)
        }

        fn start(desk: &Fake, caps: u32, grant: Option<crate::cloud::grants::Grant>, audit: Option<Arc<AuditQueue>>, files: FileOptions, files_only: bool, person: Arc<dyn Person>, handover: Option<crate::away::settings::Handover>) -> Viewer {
            Viewer::begin(desk, caps, 0, grant, audit, files, files_only, person, handover)
        }

        fn begin(desk: &Fake, caps: u32, mode: u8, grant: Option<crate::cloud::grants::Grant>, audit: Option<Arc<AuditQueue>>, files: FileOptions, files_only: bool, person: Arc<dyn Person>, handover: Option<crate::away::settings::Handover>) -> Viewer {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
            let (stream, peer) = l.accept().unwrap();
            let random = || crate::identity::Identity::generate().public();
            let (to_viewer, to_host) = (random(), random());
            let hello = Hello { version: PROTOCOL_VERSION, codec_caps: caps, view_w: 1920, view_h: 1080, mode, max_fps: 60, client_name: "test".into(), files_only };
            let authed = Authed {
                stream,
                sealer: Sealer::new(&to_viewer),
                opener: Opener::new(&to_host),
                peer: peer.ip(),
                viewer_key: [3; 32],
                identity_check: crate::identity_details::Outcome::One,
                viewer_name: "test".into(),
                hello,
                handshake_version: crate::handshake::VERSION,
                paired_now: false,
                conn_id: 1,
                rtt: 1000,
                grant,
                audit,
                away: None,
            };
            let stop = Arc::new(AtomicBool::new(false));
            let updates = desk.desk().updates.clone();
            let (desk, stop2, fit) = (desk.clone(), stop.clone(), desk.desk().fit.clone());
            let host = thread::spawn(move || {
                let opts = SessionOpts { host_name: "desk".into(), bitrate_kbps: None, clipboard: ClipOptions::default(), audio: true, microphone: true, files, udp: UdpOptions { loopback: true, ..Default::default() }, pads: true, power: Arc::new(|| crate::host::power::PowerOptions { commands: true, privacy: true }), fit, slot: Default::default(), person, handover, updates };
                if files_only { run_files(&desk, authed, &opts, stop2) } else { run(&desk, authed, &opts, stop2) }
            });
            Viewer { s, sealer: Sealer::new(&to_host), opener: Opener::new(&to_viewer), host: Some(host), stop }
        }

        fn send(&mut self, m: ClientMsg) {
            let r = self.sealer.seal(&m.encode());
            self.s.write_all(&r).unwrap();
        }

        fn recv(&mut self) -> HostMsg {
            HostMsg::decode(self.opener.read_record(&mut self.s, &mut Vec::new()).unwrap()).unwrap()
        }

        /// The next `HostState`, whatever comes before it.
        fn until_state(&mut self) -> (u8, u8) {
            loop {
                if let HostMsg::HostState { screen, access } = self.recv() {
                    return (screen, access);
                }
            }
        }

        fn frame(&mut self) -> (u32, u64, bool) {
            match self.recv() {
                HostMsg::VideoFrame { frame_id, capture_time_us, flags, .. } => (frame_id, capture_time_us, flags & FRAME_FLAG_KEYFRAME != 0),
                m => panic!("expected a frame, got {m:?}"),
            }
        }

        fn config(&mut self) -> (u32, u32, Codec) {
            let c = match self.recv() {
                HostMsg::ServerHello { config, .. } => {
                    assert_eq!(self.recv(), HostMsg::HostType(HostType::Linux), "the first message after ServerHello");
                    config
                }
                HostMsg::VideoConfig(c) => c,
                m => panic!("expected a configuration, got {m:?}"),
            };
            (c.width as u32, c.height as u32, c.codec)
        }

        fn join(&mut self) {
            self.host.take().unwrap().join().unwrap();
        }
    }

    /// A session with two displays; on the main one something moves all the time.
    #[cfg(unix)]
    pub(crate) fn run_busy(a: Authed, handover: Option<crate::away::settings::Handover>, stop: Arc<AtomicBool>) {
        let desk = two_displays();
        desk.desk().more = Some(More { streams: 7, pixels_per_second: || More::GRAPHICS_CARD });
        let (d, s) = (desk.clone(), stop.clone());
        let moving = thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                d.desk().pictures = vec![now_us()];
                thread::sleep(Duration::from_millis(10));
            }
        });
        let opts = SessionOpts { host_name: "desk".into(), bitrate_kbps: None, clipboard: ClipOptions::default(), audio: false, microphone: false, files: FileOptions::default(), udp: UdpOptions::default(), pads: false, power: Arc::new(|| crate::host::power::PowerOptions { commands: false, privacy: false }), fit: None, slot: Default::default(), person: Arc::new(Nobody), handover, updates: None };
        run(&desk, a, &opts, stop.clone());
        stop.store(true, Ordering::SeqCst);
        moving.join().unwrap();
    }

    #[test]
    fn fast_refresh_keeps_the_capture_time_and_does_not_answer_a_keyframe_request() {
        let desk = Fake::default();
        desk.desk().refresh = Some(1000);
        let mut v = Viewer::new(&desk, CAP_H264_420);
        assert_eq!(v.config().2, Codec::H264);
        assert_eq!(v.frame(), (1, 1000, true));
        assert!(matches!(v.recv(), HostMsg::VideoFrame { frame_id: 2, capture_time_us: 1000, flags: FRAME_FLAG_REFRESH, rects: None, .. }));
        v.send(ClientMsg::RequestKeyframe);
        assert_eq!(v.frame(), (3, 1000, true));
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn streams_only_changes_and_answers_requests() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_HEVC_420);
        assert_eq!(v.config(), (1920, 1080, Codec::H264));
        assert_eq!(v.frame(), (1, 1000, true));
        assert_eq!(desk.desk().cursor_scale, 0.75);

        // Nothing changed on the screen: the next message is the Pong, not another frame.
        v.send(ClientMsg::Ping { client_time_us: 42 });
        assert!(matches!(v.recv(), HostMsg::Pong { client_time_us: 42, .. }));
        desk.desk().pictures.push(5000);
        assert_eq!(v.frame(), (2, 5000, false));
        // A keyframe request is answered without a new picture.
        v.send(ClientMsg::RequestKeyframe);
        assert_eq!(v.frame(), (3, 5000, true));

        // A new view size: the configuration first, then a keyframe in it.
        v.send(ClientMsg::ViewSize { view_w: 1280, view_h: 720 });
        assert_eq!(v.config(), (1280, 720, Codec::H264));
        assert_eq!(v.frame(), (4, 5000, true));
        assert_eq!(desk.desk().cursor_scale, 0.5);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn falls_back_to_h264_before_the_first_frame() {
        let desk = Fake::default();
        desk.desk().hevc = true;
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_HEVC_420);
        assert_eq!(v.config().2, Codec::Hevc);
        assert_eq!(v.config().2, Codec::H264);
        assert!(v.frame().2);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn an_hevc_encoder_that_keeps_failing_gives_way_to_h264() {
        let desk = Fake::default();
        (desk.desk().hevc, desk.desk().hevc_starts) = (true, true);
        let mut v = Viewer::new(&desk, CAP_HEVC_420 | CAP_H264_420);
        assert_eq!(v.config().2, Codec::Hevc);
        assert!(v.frame().2);
        desk.desk().fault = Some(Fault::Encoder("driver reset".into()));
        assert!(v.frame().2, "HEVC again, with a keyframe");
        desk.desk().fault = Some(Fault::Encoder("driver reset".into()));
        assert_eq!(v.config().2, Codec::H264);
        assert!(v.frame().2);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn a_lost_capture_or_encoder_comes_back_with_a_keyframe() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        assert_eq!(v.frame(), (1, 1000, true));
        desk.desk().fault = Some(Fault::Lost("display unplugged".into()));
        assert_eq!(v.frame(), (2, 2000, true));
        desk.desk().fault = Some(Fault::Encoder("driver reset".into()));
        assert_eq!(v.frame(), (3, 2000, true));
        let d = desk.desk();
        assert_eq!((d.pipelines, d.configured.len()), (2, 3));
        drop(d);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn a_display_that_changes_size_gets_a_new_configuration() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        assert_eq!(v.frame(), (1, 1000, true));
        desk.desk().fault = Some(Fault::Resized(3000));
        assert_eq!(v.frame(), (2, 3000, true));
        assert_eq!(desk.desk().pipelines, 1);
        desk.desk().fault = Some(Fault::Moved);
        assert_eq!(v.frame(), (3, 2000, true));
        assert_eq!(desk.desk().pipelines, 2);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn a_scale_change_updates_the_viewer_even_at_the_same_resolution() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        let (w, h, codec) = v.config();
        assert_eq!(v.frame(), (1, 1000, true));
        let mut out = OutputInfo { scale: 1.25, ..screen() };
        {
            let mut d = desk.desk();
            d.output = Some(out.clone());
            d.fault = Some(Fault::Moved);
        }
        let HostMsg::VideoConfig(c) = v.recv() else { panic!("missing new scale") };
        assert_eq!((u32::from(c.width), u32::from(c.height), c.codec, c.scale), (w, h, codec, 1.25));
        assert_eq!(v.frame(), (2, 2000, true));
        // Moving the monitor without changing size or scale only needs a keyframe.
        out.rect = PxRect { left: -2560, top: -360, right: 0, bottom: 1080 };
        {
            let mut d = desk.desk();
            d.output = Some(out.clone());
            d.fault = Some(Fault::Moved);
        }
        assert_eq!(v.frame(), (3, 3000, true));
        assert_eq!(desk.desk().input_output.as_ref(), Some(&out));
        assert_eq!(desk.desk().cursor_output.as_ref(), Some(&out));
        assert_eq!(desk.desk().cursor_scale, w as f32 / 2560.0);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    impl Viewer {
        /// The sharp layer's configuration: size, codec, chroma.
        fn sharp_config(&mut self) -> (u16, u16, Codec, u8) {
            match self.recv() {
                HostMsg::SharpLayerConfig(c) => (c.width, c.height, c.codec, c.chroma),
                m => panic!("expected SharpLayerConfig, got {m:?}"),
            }
        }

        /// The next frame's flags and rects, and a sharp one's data.
        fn picture(&mut self) -> (u8, Option<Vec<Rect>>, Vec<u8>) {
            match self.recv() {
                HostMsg::VideoFrame { flags, rects, data, .. } => (flags & !crate::protocol::FRAME_FLAG_RECTS, rects, if flags & FRAME_FLAG_SHARP != 0 { data } else { vec![] }),
                m => panic!("expected a frame, got {m:?}"),
            }
        }
    }

    const SHARP: u8 = FRAME_FLAG_KEYFRAME | FRAME_FLAG_REFRESH | FRAME_FLAG_SHARP;

    #[test]
    fn hybrid_mode_sends_patches_and_sharp_pictures() {
        let desk = Fake::default();
        desk.desk().hevc444 = true;
        desk.desk().refresh = Some(1000);
        desk.desk().sharp = vec![Ok(Some(vec![1]))];
        let mut v = Viewer::in_mode(&desk, CAP_H264_420 | CAP_HEVC_444, 2);
        assert_eq!(v.config(), (1920, 1080, Codec::H264));
        assert_eq!(v.sharp_config(), (1920, 1080, Codec::Hevc, 1));
        assert_eq!(v.picture(), (FRAME_FLAG_KEYFRAME, None, vec![]));
        assert_eq!(v.picture(), (SHARP, None, vec![1]), "once it has settled");
        assert_eq!(desk.desk().refresh.take(), Some(1000), "no Fast mode refresh in hybrid mode");

        // A small change is a patch, and isn't sharpened at once.
        let at = |x| Some(vec![Rect { x, y: 100, w: 10, h: 10 }]);
        let patch = |x| Some(vec![Rect { x, y: 80, w: 48, h: 48 }]);
        desk.desk().changed = at(100);
        desk.desk().pictures.push(5000);
        assert_eq!(v.picture(), (0, patch(80), vec![]));
        // A large one is a full update and then sharp. What changes while that is made comes after it again.
        desk.desk().changed = None;
        desk.desk().pictures.push(6000);
        assert_eq!(v.picture(), (0, None, vec![]));
        desk.wait("asked for a sharp picture", |d| d.sharpened == 2);
        desk.desk().changed = at(500);
        desk.desk().pictures.push(7000);
        assert_eq!(v.picture(), (0, patch(480), vec![]));
        desk.desk().sharp.push(Ok(Some(vec![2])));
        assert_eq!(v.picture(), (SHARP, None, vec![2]));
        assert_eq!(v.picture(), (0, patch(480), vec![]));

        // Without an encoder session the stream goes on.
        desk.desk().sharp.push(Err(NoSharp::Busy("none left".into())));
        v.send(ClientMsg::RequestKeyframe);
        assert_eq!(v.picture(), (FRAME_FLAG_KEYFRAME, None, vec![]));
        desk.wait("asked again", |d| d.sharpened == 3 && d.sharp.is_empty());
        desk.desk().pictures.push(8000);
        assert_eq!(v.picture(), (0, patch(480), vec![]));

        // Fast mode and back: each a configuration of its own.
        v.send(ClientMsg::SetMode { mode: 0, bitrate_kbps: 0, max_fps: 0 });
        v.config();
        assert_eq!(v.picture(), (FRAME_FLAG_KEYFRAME, None, vec![]));
        desk.desk().pictures.push(9000);
        assert_eq!(v.picture(), (0, None, vec![]));
        v.send(ClientMsg::SetMode { mode: 2, bitrate_kbps: 0, max_fps: 0 });
        v.config();
        v.sharp_config();
        assert_eq!(v.picture().0, FRAME_FLAG_KEYFRAME);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn hybrid_and_sharp_mode_need_both_sides() {
        for (host, caps, mode) in [(false, CAP_HEVC_444, 2), (true, 0, 2), (true, CAP_HEVC_444, 0), (false, CAP_HEVC_444, 1), (true, 0, 1)] {
            let desk = Fake::default();
            desk.desk().hevc444 = host;
            let mut v = Viewer::in_mode(&desk, CAP_H264_420 | caps, mode);
            v.config();
            assert_eq!(v.picture(), (FRAME_FLAG_KEYFRAME, None, vec![]), "{host} {caps} {mode}");
            assert_eq!(desk.desk().configured[0].mode, Mode::Fast);
            v.stop.store(true, Ordering::SeqCst);
            v.join();
        }
    }

    /// An encoder that opens and then fails at its pictures: once can be the driver, twice is given up.
    #[test]
    fn a_444_stream_that_keeps_failing_becomes_hybrid() {
        let desk = Fake::default();
        (desk.desk().hevc444, desk.desk().sharp_stream, desk.desk().hevc, desk.desk().hevc_starts) = (true, true, true, true);
        let mut v = Viewer::in_mode(&desk, CAP_H264_420 | CAP_HEVC_420 | CAP_HEVC_444, 1);
        assert_eq!(v.config(), (1920, 1080, Codec::Hevc));
        assert_eq!(v.picture().0, FRAME_FLAG_KEYFRAME);
        desk.desk().fault = Some(Fault::Encoder("broken".into()));
        assert_eq!(v.picture().0, FRAME_FLAG_KEYFRAME, "again, as before");
        desk.desk().fault = Some(Fault::Encoder("broken".into()));
        assert_eq!(v.config(), (1920, 1080, Codec::Hevc));
        v.sharp_config();
        assert_eq!(v.picture().0, FRAME_FLAG_KEYFRAME);
        // Also when the viewer asks again; and the base layer isn't blamed.
        v.send(ClientMsg::SetMode { mode: 1, bitrate_kbps: 5000, max_fps: 0 });
        assert_eq!(v.picture().0, FRAME_FLAG_KEYFRAME);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        let d = desk.desk();
        assert_eq!(d.configured.iter().map(|p| p.mode).collect::<Vec<_>>(), [Mode::Sharp, Mode::Sharp, Mode::Hybrid, Mode::Hybrid]);
        assert!(d.configured.iter().all(|p| p.codec == Codec::Hevc));
    }

    /// Nobody here has allowed the viewer to see anything (any more).
    #[test]
    fn a_sharp_picture_waits_for_somebody_here_too() {
        let desk = Fake::default();
        (desk.desk().hevc444, desk.desk().allows) = (true, Some(Allows::Everything));
        let mut v = Viewer::in_mode(&desk, CAP_H264_420 | CAP_HEVC_444, 2);
        v.config();
        v.sharp_config();
        assert_eq!(v.picture().0, FRAME_FLAG_KEYFRAME);
        desk.wait("asked for a sharp picture", |d| d.sharpened == 1);
        desk.desk().allows = Some(Allows::Nothing);
        thread::sleep(Duration::from_millis(50));
        desk.desk().sharp.push(Ok(Some(vec![1])));
        thread::sleep(Duration::from_millis(300));
        assert!(!all_messages(&mut v).iter().any(|m| matches!(m, HostMsg::VideoFrame { .. })));
        assert_eq!(desk.desk().sharp.len(), 1, "not even taken");
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn sharp_mode_is_all_444_or_else_hybrid() {
        for works in [true, false] {
            let desk = Fake::default();
            (desk.desk().hevc444, desk.desk().sharp_stream) = (true, works);
            let mut v = Viewer::in_mode(&desk, CAP_H264_420 | CAP_HEVC_444, 1);
            assert_eq!(v.config(), (1920, 1080, Codec::Hevc));
            if !works {
                assert_eq!(v.config(), (1920, 1080, Codec::H264));
                v.sharp_config();
            }
            assert_eq!(v.picture(), (FRAME_FLAG_KEYFRAME, None, vec![]));
            v.stop.store(true, Ordering::SeqCst);
            v.join();
            let last = *desk.desk().configured.last().unwrap();
            assert_eq!(last.mode, if works { Mode::Sharp } else { Mode::Hybrid });
        }
    }

    #[test]
    fn power_commands_and_the_privacy_screen() {
        let _turn = crate::host::power::tests::my_turn();
        use crate::power::*;
        use crate::protocol::CAP_POWER;
        let (desk, power) = (Fake::default(), Arc::new(crate::host::power::tests::FakeDesk::default()));
        desk.desk().power = Some(power.clone());
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_POWER);
        let next = |v: &mut Viewer| loop {
            match v.recv() {
                m @ (HostMsg::PowerCaps(_) | HostMsg::PowerResult { .. } | HostMsg::PrivacyState { .. }) => return m,
                _ => continue,
            }
        };
        let HostMsg::PowerCaps(c) = next(&mut v) else { panic!("what is possible comes first") };
        assert_eq!((c.actions, c.cards.len()), (0b1011, 1));
        let result = |a: Action, status| HostMsg::PowerResult { action: a.wire(), status };
        v.send(ClientMsg::PowerCommand { action: Action::ShutDown.wire() });
        assert_eq!(next(&mut v), result(Action::ShutDown, STATUS_NOT_POSSIBLE));
        v.send(ClientMsg::PowerCommand { action: 77 });
        assert_eq!(next(&mut v), HostMsg::PowerResult { action: 77, status: STATUS_NOT_POSSIBLE });
        v.send(ClientMsg::PowerCommand { action: Action::Restart.wire() });
        assert_eq!(next(&mut v), result(Action::Restart, STATUS_OK));
        v.send(ClientMsg::PowerCommand { action: Action::Lock.wire() });
        assert_eq!(next(&mut v), result(Action::Restart, STATUS_NEEDS_PERMISSION), "accepted, but it didn't work");
        assert_eq!(next(&mut v), result(Action::Lock, STATUS_FAILED), "too soon");
        // This test program can't be the second process, and nothing is hidden without one.
        v.send(ClientMsg::PrivacySwitch { on: 1 });
        assert_eq!(next(&mut v), HostMsg::PrivacyState { on: false, reason: PRIVACY_NO_GUARD });
        thread::sleep(Duration::from_secs(2));
        v.send(ClientMsg::PowerCommand { action: Action::Sleep.wire() });
        assert_eq!(next(&mut v), result(Action::Sleep, STATUS_OK));
        v.join(); // the session ends before the network does
        assert_eq!(*power.done.lock().unwrap(), [Action::Restart, Action::Sleep]);
        assert_eq!(*power.hid_nothing_after.lock().unwrap(), [0, 1], "a privacy screen is over before each of them");
    }

    /// Where somebody at the computer is asked first (the portal), nothing is offered until then.
    #[test]
    fn power_waits_for_somebody_here_too() {
        let _turn = crate::host::power::tests::my_turn();
        use crate::power::*;
        use crate::protocol::CAP_POWER;
        let (desk, power) = (Fake::default(), Arc::new(crate::host::power::tests::FakeDesk::default()));
        (desk.desk().power, desk.desk().allows) = (Some(power.clone()), Some(Allows::Nothing));
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_POWER);
        let of_power = |m: &HostMsg| matches!(m, HostMsg::PowerCaps(_) | HostMsg::PowerResult { .. } | HostMsg::PrivacyState { .. });
        for allows in [Allows::Nothing, Allows::ToWatch] {
            desk.desk().allows = Some(allows);
            v.send(ClientMsg::PowerCommand { action: Action::Restart.wire() });
            v.send(ClientMsg::PrivacySwitch { on: 1 });
            thread::sleep(Duration::from_millis(1200));
            let got: Vec<_> = all_messages(&mut v).into_iter().filter(of_power).collect();
            assert_eq!(got, [], "not even an empty offer: the viewer would forget the network cards it has");
        }
        desk.desk().allows = Some(Allows::Everything);
        let next = |v: &mut Viewer| v.next(|m| of_power(&m).then_some(m));
        assert!(matches!(next(&mut v), HostMsg::PowerCaps(c) if c.actions == 0b1011 && c.cards.len() == 1));
        desk.desk().allows = Some(Allows::Nothing);
        assert_eq!(next(&mut v), HostMsg::PowerCaps(PowerCaps::default()));
        v.send(ClientMsg::PowerCommand { action: Action::Restart.wire() });
        v.send(ClientMsg::PrivacySwitch { on: 1 });
        assert!(!all_messages(&mut v).iter().any(of_power));
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        assert_eq!(*power.done.lock().unwrap(), []);
    }

    /// The connection for the file window (§15.1) ends at a message about anything else.
    #[test]
    fn a_connection_only_for_files_has_no_power_commands() {
        use crate::protocol::CAP_POWER;
        for m in [ClientMsg::PowerCommand { action: 3 }, ClientMsg::PrivacySwitch { on: 1 }, ClientMsg::PrivacySwitch { on: 0 }] {
            let (dir, desk) = looks("power");
            let power = Arc::new(crate::host::power::tests::FakeDesk::default());
            desk.desk().power = Some(power.clone());
            let person = Arc::new(Here { shows: AtomicBool::new(true), said: Default::default() });
            let mut v = Viewer::start(&desk, crate::protocol::CAP_FILES | CAP_POWER, None, None, FileOptions::default(), true, person, None);
            assert!(matches!((v.recv(), v.recv(), v.recv()), (HostMsg::ServerHello { .. }, HostMsg::HostType(_), HostMsg::File(_))));
            v.send(m);
            v.join();
            assert!(power.done.lock().unwrap().is_empty() && power.hid_nothing_after.lock().unwrap().is_empty());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// §14, §15.1: nor sound, nor a microphone, whatever the viewer says it can. Each of their messages ends it.
    #[test]
    fn a_connection_only_for_files_has_no_sound_and_no_microphone() {
        use crate::protocol::{AUDIO_CODEC_OFF, AUDIO_CODEC_OPUS, AUDIO_CODEC_PCM_S16};
        let config = |codec| ClientMsg::Sound(SoundMsg::MicConfig(crate::protocol::AudioConfig { codec, sample_rate: 48_000, channels: 1, frame_samples: 960 }));
        for m in [
            ClientMsg::AudioEnable { enabled: true },
            ClientMsg::Sound(SoundMsg::Codec { codec: AUDIO_CODEC_PCM_S16 }),
            ClientMsg::Sound(SoundMsg::Codec { codec: AUDIO_CODEC_OPUS }),
            config(AUDIO_CODEC_OPUS),
            config(AUDIO_CODEC_OFF),
            ClientMsg::Sound(SoundMsg::MicFrame { seq: 1, capture_time_us: 1, data: vec![0xF8, 0xFF, 0xFE] }),
        ] {
            let (dir, desk) = looks("sound");
            let person = Arc::new(Here { shows: AtomicBool::new(true), said: Default::default() });
            let caps = crate::protocol::CAP_FILES | CAP_AUDIO_PCM | CAP_AUDIO_OPUS | CAP_MICROPHONE;
            let mut v = Viewer::start(&desk, caps, None, None, FileOptions::default(), true, person, None);
            assert!(matches!((v.recv(), v.recv(), v.recv()), (HostMsg::ServerHello { .. }, HostMsg::HostType(_), HostMsg::File(_))));
            v.send(ClientMsg::Ping { client_time_us: 4 });
            assert!(matches!(v.recv(), HostMsg::Pong { client_time_us: 4, .. }), "nothing about sound is offered");
            v.send(m.clone());
            let _ = v.s.write_all(&v.sealer.seal(&ClientMsg::Ping { client_time_us: 5 }.encode()));
            v.join();
            // Its last words, if there are any: no answer, and no MicState.
            let rest: Vec<_> = std::iter::from_fn(|| v.opener.read_record(&mut v.s, &mut Vec::new()).ok()).collect();
            assert!(rest.is_empty(), "{m:?}: {rest:?}");
            assert!(desk.desk().microphone.is_none());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// §3.11: a viewer hears of this Glide once it may control the computer, and only then can it ask for an
    /// update. Not on a connection for files, and not in a managed session.
    #[test]
    fn updates_are_for_direct_sessions_with_control() {
        use crate::protocol::Updates;
        let asked = Arc::new(AtomicU32::new(0));
        let with = |desk: &Fake| {
            let asked = asked.clone();
            let ask = move |_: &str, _: &str| asked.fetch_add(1, Ordering::SeqCst) < 100;
            desk.desk().updates = Some(Arc::new(HostUpdates::new(|| Updates::Itself, ask, Default::default)));
        };
        let of_updates = |got: &[HostMsg]| got.iter().filter(|m| matches!(m, HostMsg::HostApp { .. } | HostMsg::UpdateState { .. })).count();
        let told = |v: &mut Viewer| of_updates(&all_messages(v));

        let desk = Fake::default();
        with(&desk);
        desk.desk().allows = Some(Allows::Nothing);
        let mut v = Viewer::new(&desk, CAP_H264_420);
        for now in [Allows::Nothing, Allows::ToWatch] {
            desk.desk().allows = Some(now);
            v.send(ClientMsg::UpdateHost);
            assert_eq!((told(&mut v), asked.load(Ordering::SeqCst)), (0, 0), "{now:?}");
        }
        desk.desk().allows = Some(Allows::Everything);
        desk.wait("the desktop", |d| d.recovered == 1);
        assert_eq!(of_updates(&messages_until(&mut v, |got| of_updates(got) > 0)), 1);
        v.send(ClientMsg::UpdateHost);
        desk.wait("the question", |_| asked.load(Ordering::SeqCst) > 0);
        assert_eq!((told(&mut v), asked.load(Ordering::SeqCst)), (0, 1), "once");
        v.stop.store(true, Ordering::SeqCst);
        v.join();

        let (dir, desk) = looks("updates");
        with(&desk);
        let mut v = Viewer::files(&desk, FileOptions::default(), Arc::new(Here { shows: AtomicBool::new(true), said: Default::default() }));
        assert!(matches!((v.recv(), v.recv(), v.recv()), (HostMsg::ServerHello { .. }, HostMsg::HostType(_), HostMsg::File(_))));
        v.send(ClientMsg::Ping { client_time_us: 4 });
        assert!(matches!(v.recv(), HostMsg::Pong { client_time_us: 4, .. }), "nothing about updates");
        v.send(ClientMsg::UpdateHost);
        v.join();
        let _ = std::fs::remove_dir_all(&dir);

        let desk = Fake::default();
        with(&desk);
        let all = crate::cloud::Permissions { control: true, clipboard: crate::cloud::Direction::Both, files: crate::cloud::Direction::Both, audio: true, security_keys: Default::default() };
        let mut v = Viewer::with(&desk, CAP_H264_420, Some(grant(all)), None);
        v.send(ClientMsg::UpdateHost);
        assert_eq!((told(&mut v), asked.load(Ordering::SeqCst)), (0, 1), "the organization updates it");
        drop(v.s);
        v.host.take().unwrap().join().unwrap();
    }

    fn two_displays() -> Fake {
        use crate::protocol::DISPLAY_FLAG_MAIN;
        let desk = Fake::default();
        let d = |id, x, flags| MacDisplay { id, x, flags, width: 2560, height: 1440, vendor: 7, model: id, name: format!("Screen {id}"), ..Default::default() };
        desk.desk().displays = vec![d(1, 0, DISPLAY_FLAG_MAIN), d(2, 2560, 0)];
        desk
    }

    impl Viewer {
        fn list(&mut self) -> (u32, u32, usize) {
            match self.recv() {
                HostMsg::DisplayList { streamed, selected, displays } => (streamed, selected, displays.len()),
                m => panic!("expected a display list, got {m:?}"),
            }
        }

        fn changed(&mut self) -> (u32, u8, u32) {
            match self.recv() {
                HostMsg::DisplayChanged { display_id, reason, requested } => (display_id, reason, requested),
                m => panic!("expected DisplayChanged, got {m:?}"),
            }
        }
    }

    #[test]
    fn the_viewer_picks_a_display() {
        use crate::protocol::*;
        let desk = two_displays();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_DISPLAYS);
        v.config();
        assert_eq!(v.list(), (1, 0, 2), "before the first frame");
        assert!(v.frame().2);

        // The new configuration, list and answer come before the new display's keyframe.
        v.send(ClientMsg::SelectDisplay { display_id: 2 });
        v.config();
        assert_eq!(v.list(), (2, 2, 2));
        assert_eq!(v.changed(), (2, DISPLAY_REASON_SELECTED, 2));
        assert!(v.frame().2);

        v.send(ClientMsg::SelectDisplay { display_id: 77 });
        assert_eq!(v.changed(), (2, DISPLAY_REASON_UNAVAILABLE, 77));

        // Unplugged: back to the main display, without being asked.
        desk.desk().displays.truncate(1);
        v.config();
        assert_eq!(v.list(), (1, 2, 1));
        assert_eq!(v.changed(), (1, DISPLAY_REASON_FALLBACK, 2));
        assert!(v.frame().2);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn a_picked_display_without_a_picture_is_given_up() {
        use crate::protocol::*;
        let desk = two_displays();
        desk.desk().dead = Some(2);
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_DISPLAYS);
        v.config();
        v.list();
        v.frame();
        v.send(ClientMsg::SelectDisplay { display_id: 2 });
        assert_eq!(v.changed(), (1, DISPLAY_REASON_UNAVAILABLE, 2));
        assert!(v.frame().2, "the picture goes on");
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn viewers_that_cannot_pick_are_told_nothing_about_displays() {
        let desk = two_displays();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        assert!(v.frame().2);
        v.send(ClientMsg::SelectDisplay { display_id: 2 });
        v.send(ClientMsg::Ping { client_time_us: 1 });
        assert!(matches!(v.recv(), HostMsg::Pong { .. }));
        desk.desk().pictures.push(9000);
        assert_eq!(v.frame(), (2, 9000, false), "still the same capture");
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// A 4K monitor at 150 % (display 1) next to a small one, and what fits it.
    fn fitted_desk() -> (Fake, crate::host::fit::switch::tests::Fake) {
        use crate::host::fit::{keeper::Keeper, switch};
        let desk = two_displays();
        let monitors = switch::tests::Fake::new();
        desk.desk().fit = Some(Keeper::start(Box::new(switch::Switch(monitors.clone())), None, 0));
        desk.desk().monitors = Some(monitors.clone());
        (desk, monitors)
    }

    impl Viewer {
        /// Every message until one that `f` takes.
        fn next<T>(&mut self, mut f: impl FnMut(HostMsg) -> Option<T>) -> T {
            loop {
                if let Some(t) = f(self.recv()) {
                    return t;
                }
            }
        }

        /// The next DisplayInfo: preference, width.
        fn info(&mut self) -> (u8, u16) {
            self.next(|m| match m {
                HostMsg::DisplayInfo { preference, mode_w, .. } => Some((preference, mode_w)),
                _ => None,
            })
        }

        fn laptop(&mut self) {
            self.send(ClientMsg::ViewSizeOnScreen { view_w: 1600, view_h: 900, screen: crate::protocol::ViewerScreen { w: 1920, h: 1080, scale: 100 } });
        }

        fn leave(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            self.join();
        }
    }

    #[test]
    fn the_display_fits_the_viewer_before_the_first_picture() {
        let (desk, monitors) = fitted_desk();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.laptop();
        assert_eq!(v.info(), (0, 1920));
        assert_eq!((desk.desk().pipelines, monitors.pc().flashes), (1, 1));
        // A window that gets smaller is no reason to switch.
        v.send(ClientMsg::ViewSize { view_w: 800, view_h: 450 });
        v.next(|m| matches!(m, HostMsg::VideoConfig(c) if c.width == 800).then_some(()));
        assert_eq!(monitors.pc().flashes, 1);
        // The menu is.
        v.send(ClientMsg::SetDisplayPreference { mode: 4 });
        assert_eq!(v.info(), (4, 3840));
        v.send(ClientMsg::SetDisplayPreference { mode: 1 });
        assert_eq!(v.info(), (1, 1920));
        // What can't be done is answered with what stays.
        monitors.pc().game = true;
        v.send(ClientMsg::SetDisplayPreference { mode: 4 });
        assert_eq!(v.info(), (1, 1920));
        v.leave();
    }

    /// A desktop that doesn't answer while the lock is held.
    struct Silent(Arc<Mutex<()>>);

    impl crate::host::fit::keeper::Fitter for Silent {
        fn flashes(&self) -> bool {
            drop(self.0.lock());
            false
        }
        fn look(&mut self, _: Option<&str>) -> Option<crate::host::fit::Look> {
            None
        }
        fn save(&mut self, _: Option<&str>, _: &crate::host::fit::Look) -> Result<serde_json::Value, String> {
            unreachable!()
        }
        fn switch(&mut self, _: &mut serde_json::Value, _: &crate::host::fit::Setting) -> Result<(), String> {
            unreachable!()
        }
        fn ours(&mut self, _: &serde_json::Value) -> bool {
            unreachable!()
        }
        fn undo(&mut self, _: &mut serde_json::Value) -> crate::host::fit::keeper::Undo {
            unreachable!()
        }
        fn full_screen(&mut self) -> bool {
            false
        }
        fn somebody_here(&mut self, _: Option<Duration>) -> bool {
            false
        }
    }

    #[test]
    fn a_desktop_that_doesnt_answer_holds_up_nothing() {
        let desk = two_displays();
        let gate = Arc::new(Mutex::new(()));
        desk.desk().fit = Some(crate::host::fit::keeper::Keeper::start(Box::new(Silent(gate.clone())), None, 0));
        let silent = gate.lock().unwrap();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.laptop();
        v.send(ClientMsg::SetDisplayPreference { mode: 1 });
        for _ in 0..2 {
            v.next(|m| matches!(m, HostMsg::VideoFrame { .. }).then_some(()));
            v.send(ClientMsg::RequestKeyframe);
        }
        v.send(ClientMsg::Key { hid_usage: 4, down: true });
        desk.wait("the key", |d| d.input.last() == Some(&InputEvent::Key { usage: 4, down: true }));
        let at = Instant::now();
        v.leave();
        assert!(at.elapsed() < Duration::from_secs(2), "leaving took {:?}", at.elapsed());
        drop(silent);
    }

    #[test]
    fn a_viewer_that_may_only_watch_switches_nothing() {
        let (desk, monitors) = fitted_desk();
        let watch = crate::cloud::Permissions { control: false, audio: true, ..Default::default() };
        let mut v = Viewer::with(&desk, CAP_H264_420, Some(grant(watch)), None);
        v.laptop();
        v.send(ClientMsg::SetDisplayPreference { mode: 1 });
        // Nor is it told that it could.
        v.next(|m| {
            assert!(!matches!(m, HostMsg::DisplayInfo { .. }));
            matches!(m, HostMsg::VideoFrame { .. }).then_some(())
        });
        v.send(ClientMsg::Ping { client_time_us: 1 });
        v.next(|m| {
            assert!(!matches!(m, HostMsg::DisplayInfo { .. }));
            matches!(m, HostMsg::Pong { .. }).then_some(())
        });
        assert_eq!(monitors.pc().flashes, 0);
        v.leave();
    }

    #[test]
    fn on_the_lock_screen_the_display_waits() {
        let (desk, monitors) = fitted_desk();
        desk.desk().screen = Some(Screen::Lock);
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.laptop();
        assert_eq!(v.info(), (0, 3840));
        assert_eq!(monitors.pc().flashes, 0);
        desk.desk().screen = None;
        assert_eq!(v.info(), (0, 1920));
        v.leave();
    }

    #[test]
    fn the_viewer_learns_about_the_lock_screen() {
        use crate::protocol::{CAP_HOST_STATE, HOST_SCREEN_DESKTOP, HOST_SCREEN_LOCK};
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_HOST_STATE);
        assert_eq!(v.until_state(), (HOST_SCREEN_DESKTOP, 3), "also at the start");
        assert_eq!(desk.desk().recovered, 0, "nothing was in the way");
        desk.desk().screen = Some(Screen::Lock);
        assert_eq!(v.until_state(), (HOST_SCREEN_LOCK, 0));
        assert_eq!(desk.desk().recovered, 0);
        desk.desk().screen = None;
        assert_eq!(v.until_state(), (HOST_SCREEN_DESKTOP, 3));
        assert_eq!(desk.desk().recovered, 1, "input is retried once the desktop is back");
        desk.desk().unclear = true;
        assert_eq!(v.until_state(), (HOST_SCREEN_DESKTOP, 7), "nobody can tell any more");
        assert_eq!(desk.desk().recovered, 1);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn a_text_with_gaps_is_said_once() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        desk.desk().text_missing = true;
        while v.recv() != HostMsg::TextMissing {}
        let n = desk.desk().retries;
        desk.wait("two more looks", |d| d.retries >= n + 2);
        v.send(ClientMsg::Ping { client_time_us: 1 });
        loop {
            match v.recv() {
                HostMsg::TextMissing => panic!("said again"),
                HostMsg::Pong { .. } => break,
                _ => {}
            }
        }
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// Nor does one where nobody has allowed the session yet.
    #[test]
    fn a_host_that_cannot_tell_says_nothing_about_its_screen() {
        use crate::protocol::{CAP_HOST_STATE, HOST_SCREEN_DESKTOP};
        let desk = Fake::default();
        let quiet = |v: &mut Viewer| {
            let n = desk.desk().retries;
            desk.wait("two more looks at the screen", |d| d.retries >= n + 2);
            v.send(ClientMsg::Ping { client_time_us: 1 });
            loop {
                match v.recv() {
                    HostMsg::HostState { screen, access } => panic!("said {screen} {access}"),
                    HostMsg::Pong { .. } => break,
                    _ => {}
                }
            }
        };
        for (unclear, before, then) in [(true, Allows::Everything, Allows::Everything), (false, Allows::Nothing, Allows::ToWatch)] {
            (desk.desk().unclear, desk.desk().allows) = (unclear, Some(before));
            let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_HOST_STATE);
            quiet(&mut v);
            (desk.desk().unclear, desk.desk().allows) = (false, Some(then));
            assert_eq!(v.until_state(), (HOST_SCREEN_DESKTOP, 3), "now it can");
            v.stop.store(true, Ordering::SeqCst);
            v.join();
        }
    }

    /// Windows would take input at the clock, so the host itself has to refuse it: this viewer doesn't
    /// know `HostState`, and one that does may have sent a key before it heard.
    #[test]
    fn nothing_typed_at_the_lock_screen_arrives() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        v.frame();
        let mut want = vec![InputEvent::ReleaseAll];
        // As Windows locks: at first it isn't clear which screen that is. It can be unclear later too.
        for (usage, s) in [(4, Screen::Protected), (5, Screen::LockClock), (6, Screen::Lock), (7, Screen::Protected), (8, Screen::LockClock)] {
            desk.desk().screen = Some(s);
            let n = desk.desk().retries;
            desk.wait("two more looks at the screen", |d| d.retries >= n + 2);
            v.send(ClientMsg::Key { hid_usage: usage, down: true });
            v.send(ClientMsg::MouseButton { button: 0, down: true });
            v.send(ClientMsg::Key { hid_usage: usage, down: false });
            want.push(InputEvent::Key { usage, down: false });
            desk.wait("the release", |d| d.input.last() == want.last());
            assert_eq!(desk.desk().input, want, "{s:?}");
        }
        desk.desk().screen = None;
        desk.wait("the desktop", |d| d.recovered == 1);
        v.send(ClientMsg::Key { hid_usage: 4, down: true });
        desk.wait("the next key", |d| d.input.last() == Some(&InputEvent::Key { usage: 4, down: true }));
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// The viewer doesn't have to say anything, and needn't know `HostState`.
    #[test]
    fn a_screen_that_refuses_input_releases_what_is_held_once() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        let down = InputEvent::Key { usage: 0xE1, down: true };
        v.send(ClientMsg::Key { hid_usage: 0xE1, down: true });
        desk.wait("key press", |d| d.input == [down.clone()]);
        for s in [Screen::Protected, Screen::AdminPrompt, Screen::Lock] {
            desk.desk().screen = Some(s);
            let n = desk.desk().retries;
            desk.wait("two more looks at the screen", |d| d.retries >= n + 2);
            assert_eq!(desk.desk().input, [down.clone(), InputEvent::ReleaseAll], "{s:?}");
        }
        desk.desk().screen = None;
        desk.wait("the desktop", |d| d.recovered == 1);
        desk.desk().screen = Some(Screen::AdminPrompt);
        desk.wait("the next prompt", |d| d.input.len() == 3);
        assert_eq!(desk.desk().input[2], InputEvent::ReleaseAll);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// A window can swallow a release and go away without any change of the screen or any input.
    #[test]
    fn lost_releases_are_retried_while_nothing_else_happens() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        desk.wait("two retries", |d| d.retries >= 2);
        assert_eq!(desk.desk().recovered, 0);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// A managed session: only what its permissions allow, and a record of what was transferred.
    #[test]
    fn managed_clipboards_follow_the_permissions_and_are_recorded() {
        use crate::cloud::{Direction, Permissions};
        let (to_host, to_viewer) = (("to_host", 6), ("to_viewer", 4));
        for (control, clipboard, want) in [
            (true, Direction::Both, vec![to_viewer, to_host]),
            (true, Direction::ToHost, vec![to_host]),
            (true, Direction::ToViewer, vec![to_viewer]),
            (true, Direction::Off, vec![]),
            // View only: nothing toward the host, whatever the clipboard permission says.
            (false, Direction::Both, vec![to_viewer]),
        ] {
            let desk = Fake::default();
            desk.desk().copied_here = Some("here".into());
            let queue = Arc::new(AuditQueue::default());
            let perms = Permissions { control, clipboard, ..Permissions::default() };
            let mut v = Viewer::with(&desk, CAP_H264_420 | CAP_CLIPBOARD, Some(grant(perms)), Some(queue.clone()));
            v.config();
            v.send(ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some("viewer".into()), ..Default::default() }));
            v.send(ClientMsg::Ping { client_time_us: 1 });
            let mut got = vec![];
            loop {
                match v.recv() {
                    HostMsg::Clipboard(d) => got.extend(d.text),
                    HostMsg::Pong { .. } => break,
                    _ => {}
                }
            }
            assert_eq!(got, if clipboard.to_viewer() { vec!["here"] } else { vec![] }, "control {control}, {clipboard:?}");
            let copied = desk.desk().copied.clone();
            assert_eq!(copied, if control && clipboard.to_host() { vec!["viewer"] } else { vec![] }, "control {control}, {clipboard:?}");
            v.stop.store(true, Ordering::SeqCst);
            v.join();
            let events = crate::cloud::audit::tests::take(&queue);
            let events: Vec<_> = events
                .iter()
                .map(|e| serde_json::to_value(e).unwrap())
                .map(|e| {
                    assert_eq!((&e["session_id"], &e["type"], &e["detail"]["kind"]), (&"ses_1".into(), &"session.clipboard".into(), &"text".into()));
                    (e["detail"]["direction"].as_str().unwrap().to_string(), e["detail"]["bytes"].as_u64().unwrap())
                })
                .collect();
            assert_eq!(events.iter().map(|(d, n)| (d.as_str(), *n)).collect::<Vec<_>>(), want, "control {control}, {clipboard:?}");
        }
    }

    /// What the viewer gets for its clipboard until the host answers a ping: the formats of
    /// ClipboardCaps, and copied text.
    fn clip_messages(v: &mut Viewer) -> Vec<String> {
        v.send(ClientMsg::Ping { client_time_us: 7 });
        let mut got = vec![];
        loop {
            match v.recv() {
                HostMsg::ClipboardCaps { formats, .. } => got.push(format!("caps {formats}")),
                HostMsg::Clipboard(d) => got.extend(d.text),
                HostMsg::File(m) => got.push(format!("{m:?}")),
                HostMsg::Pong { .. } => return got,
                _ => {}
            }
        }
    }

    /// §5.1: also from a viewer that can't turn sync off and on, and not from a session without the clipboard.
    #[test]
    fn the_viewer_says_that_it_takes_formatted_text() {
        use crate::cloud::{Direction, Permissions};
        for (perms, want) in [(None, true), (Some(Permissions { clipboard: Direction::Both, ..Default::default() }), true), (Some(Permissions::default()), false)] {
            let desk = Fake::default();
            let mut v = Viewer::with(&desk, CAP_H264_420 | CAP_CLIPBOARD, perms.map(grant), perms.map(|_| Arc::default()));
            v.send(ClientMsg::ClipboardTakes { formats: !0 });
            clip_messages(&mut v);
            if !want {
                assert!(desk.desk().clip.is_none());
                continue;
            }
            desk.copy(|c, m| {
                let f = crate::clipboard::Formatted { text: "hi".into(), html: Some("<b>hi</b>".into()), ..Default::default() };
                assert!(c.changed(m, false));
                c.local(f.into(), false, m);
            });
            loop {
                if let HostMsg::Clipboard(d) = v.recv() {
                    break assert_eq!(d.html.as_deref(), Some("<b>hi</b>"));
                }
            }
        }
    }

    #[test]
    fn the_viewer_turns_the_clipboard_off_and_on() {
        use crate::cloud::{Direction, Permissions};
        let none: [&str; 0] = [];
        let copy = |s: &str, p| ClientMsg::ClipboardWithPrivacy(ClipboardData { seq: 1, text: Some(s.into()), ..Default::default() }, p);
        let switch = |on| ClientMsg::ClipboardSwitch { on };
        // Off when it connects.
        let desk = Fake::default();
        desk.desk().copied_here = Some("before".into());
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_CLIPBOARD_SWITCH | CAP_CLIPBOARD_PRIVACY);
        assert_eq!(clip_messages(&mut v), ["caps 63"]);
        desk.copy_text("while off");
        v.send(copy("ignored", ClipboardPrivacy::Ordinary));
        assert_eq!(clip_messages(&mut v), none);
        assert_eq!(desk.desk().copied, none);
        // On sends nothing by itself, and the same thing copied again is a new copy.
        v.send(switch(1));
        assert_eq!(clip_messages(&mut v), none);
        desk.copy_text("while off");
        v.send(copy("taken", ClipboardPrivacy::Ordinary));
        assert_eq!(clip_messages(&mut v), ["while off"]);
        assert_eq!(desk.desk().copied, ["taken"]);
        for on in [0, 0, 1, 1, 2] {
            v.send(switch(on));
        }
        assert_eq!(clip_messages(&mut v), none);
        desk.copy_text("while off");
        assert_eq!(clip_messages(&mut v), ["while off"]);
        assert_eq!(desk.desk().secrets_removed, 0, "ordinary content stays");
        // A secret goes when sync goes off, and when the connection is lost.
        v.send(copy("secret", ClipboardPrivacy::Concealed));
        v.send(switch(0));
        desk.wait("the secret is removed", |d| d.secrets_removed == 1);
        v.send(switch(1));
        v.send(copy("secret 2", ClipboardPrivacy::Concealed));
        desk.wait("the second secret", |d| d.copied.len() == 3);
        v.s.shutdown(std::net::Shutdown::Both).unwrap();
        desk.wait("the second secret is removed", |d| d.secrets_removed == 2);
        v.join();

        // An older viewer, which wouldn't send the message.
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_CLIPBOARD);
        v.send(switch(0));
        assert_eq!(clip_messages(&mut v), ["caps 51"]);
        desk.copy_text("copied");
        assert_eq!(clip_messages(&mut v), ["copied"]);
        v.stop.store(true, Ordering::SeqCst);
        v.join();

        // Managed sessions: it grants nothing, and a viewer that may only look can use it.
        for (control, clipboard, want) in [(true, Direction::Off, vec![]), (false, Direction::ToHost, vec![]), (false, Direction::Both, vec!["caps 59", "copied"])] {
            let desk = Fake::default();
            let perms = Permissions { control, clipboard, ..Permissions::default() };
            let mut v = Viewer::with(&desk, CAP_H264_420 | CAP_CLIPBOARD | CAP_CLIPBOARD_SWITCH, Some(grant(perms)), Some(Arc::default()));
            v.send(switch(0));
            v.send(switch(1));
            v.send(copy("viewer", ClipboardPrivacy::Ordinary));
            let mut got = clip_messages(&mut v);
            assert_eq!(desk.desk().clip.is_some(), !want.is_empty());
            if !want.is_empty() {
                desk.copy_text("copied");
                got.extend(clip_messages(&mut v));
            }
            assert_eq!(got, want, "{clipboard:?}");
            assert_eq!(desk.desk().copied, if control && clipboard.to_host() { vec!["viewer"] } else { vec![] });
            v.stop.store(true, Ordering::SeqCst);
            v.join();
        }
    }

    #[test]
    fn turning_the_clipboard_off_ends_pastes_but_not_transfers() {
        use crate::copied::Copied;
        use crate::files::{status, Notice};
        use crate::paste::{End, PasteError, ThreadWaiter};
        use crate::protocol::{FileMsg, CAP_FILES, CAP_FILE_CLIP, CAP_VIEWER_FILE_CLIP, FILE_CAPS_CLIP, FILE_CAPS_PASTE};
        let caps = CAP_CLIPBOARD_SWITCH | CAP_FILES | CAP_FILE_CLIP | CAP_VIEWER_FILE_CLIP;
        // Prepare both large pastes before the session starts its viewer idle timer.
        let dir = Files::prepare("switch");
        let (there, here) = (dir.join("there/big.bin"), dir.join("here/big.bin"));
        for p in [&there, &here] {
            std::fs::File::create(p).unwrap().set_len(40 << 20).unwrap();
        }
        let mut f = Files::connect(dir, caps, None, None, true);
        let copied = Copied::start(End::Host, crate::files::Limits::default(), f.send.clone(), || false, |_| {}).unwrap();
        let _ = f.copied.set(copied.clone());
        f.begin();
        // Off when it connected: offered all the same, but nothing is announced or taken.
        assert_eq!(f.flags.unwrap() & (FILE_CAPS_CLIP | FILE_CAPS_PASTE), FILE_CAPS_CLIP | FILE_CAPS_PASTE);
        let switch = |f: &Files, on| f.out.send(&ClientMsg::ClipboardSwitch { on }).unwrap();
        let wait = |what: &str, ok: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while !ok() {
                assert!(Instant::now() < end, "timed out: {what}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let pasting = f.desk.desk().promised.clone().unwrap();
        copied.announce(vec![here.clone()]);
        f.desk.copy_files(vec![there.clone()]);
        f.service.send_paths(vec![f.dir.join("here/folder")]);
        f.notice(|n| matches!(n, Notice::Sent { files: 1, .. }));
        f.service.pull().unwrap();
        f.notice(|n| matches!(n, Notice::Received { files: 1, .. }));
        assert_eq!((f.paste.current(), pasting.current()), (None, None));

        switch(&f, 1);
        // Announced while it was off: only a new copy counts.
        f.service.send_paths(vec![f.dir.join("here/folder")]);
        f.notice(|n| matches!(n, Notice::Sent { files: 1, .. }));
        assert_eq!(pasting.current(), None);
        copied.announce(vec![here.clone()]);
        f.desk.copy_files(vec![there.clone()]);
        wait("both announcements", &|| f.paste.current().is_some() && pasting.current().is_some());

        // Two pastes in the middle of a file, one each way.
        let w = ThreadWaiter::new();
        let mut buf = vec![0; 1 << 20];
        let start = |p: &crate::paste::Paste| {
            let (gen, clip) = p.current().unwrap();
            p.listing(gen, clip, &w).unwrap()
        };
        let (l1, l2) = (start(&f.paste), start(&pasting));
        let (mut r1, mut r2) = (f.paste.reader(&l1, 0).unwrap(), pasting.reader(&l2, 0).unwrap());
        assert_eq!((r1.read(&mut buf, &w), r2.read(&mut buf, &w)), (Ok(1 << 20), Ok(1 << 20)));
        switch(&f, 0);
        let mut last = |r: &mut crate::paste::Reader| loop {
            match r.read(&mut buf, &w) {
                Ok(0) => panic!("read to the end"),
                Ok(_) => {}
                Err(e) => return e,
            }
        };
        assert!(matches!(last(&mut r1), PasteError::Failed(status::CANCELLED, _)));
        assert_eq!(last(&mut r2), PasteError::Cancelled);
        wait("the viewer hears of it", &|| f.asked.lock().unwrap().iter().any(|m| matches!(m, FileMsg::Cancel { reason: status::CANCELLED, .. })));
        assert_eq!(pasting.current(), None, "the promise is taken back");
        // Neither list is good for another file.
        assert!(matches!(last(&mut f.paste.reader(&l1, 0).unwrap()), PasteError::Failed(status::NOTHING, _)));
        assert_eq!(last(&mut pasting.reader(&l2, 0).unwrap()), PasteError::Cancelled);
        f.end();
    }

    fn grant(permissions: crate::cloud::Permissions) -> crate::cloud::grants::Grant {
        crate::cloud::grants::Grant {
            session_id: "ses_1".into(),
            viewer_key: [3; 32],
            viewer_name: "test".into(),
            user: crate::cloud::api::User { id: "usr_1".into(), email: "ada@example.com".into(), name: "Ada".into(), groups: None },
            permissions,
            expires: Instant::now() + Duration::from_secs(60),
        }
    }

    /// For what takes the place of a sealer or opener that moved elsewhere.
    fn unused_key() -> [u8; 32] {
        crate::identity::Identity::generate().public()
    }

    /// The real viewer's file transfer, on a session with a desk that has `there/note.txt` copied.
    struct Files {
        dir: std::path::PathBuf,
        desk: Fake,
        v: Viewer,
        service: crate::files::Service,
        paste: crate::paste::Paste,
        send: crate::files::SendFn,
        out: Sender,
        /// What the host asked for of the files copied on the viewer, whose side a test may set.
        asked: Arc<Mutex<Vec<crate::protocol::FileMsg>>>,
        copied: Arc<std::sync::OnceLock<crate::copied::Copied>>,
        notices: mpsc::Receiver<crate::files::Notice>,
        flags: Option<u32>,
        ended: Arc<AtomicBool>,
        reader: Option<thread::JoinHandle<()>>,
    }

    impl Files {
        fn new(name: &str, caps: u32, perms: Option<crate::cloud::Permissions>, audit: Option<Arc<AuditQueue>>) -> Files {
            Files::with(name, caps, perms, audit, false)
        }

        fn with(name: &str, caps: u32, perms: Option<crate::cloud::Permissions>, audit: Option<Arc<AuditQueue>>, promises: bool) -> Files {
            Self::connect(Self::prepare(name), caps, perms, audit, promises)
        }

        fn prepare(name: &str) -> std::path::PathBuf {
            let dir = std::env::temp_dir().join(format!("glide-session-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["here/folder", "there"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            std::fs::write(dir.join("there/note.txt"), "from the host").unwrap();
            std::fs::write(dir.join("here/folder/a.txt"), "from the viewer").unwrap();
            dir
        }

        fn connect(dir: std::path::PathBuf, caps: u32, perms: Option<crate::cloud::Permissions>, audit: Option<Arc<AuditQueue>>, promises: bool) -> Files {
            use crate::files::*;
            use crate::protocol::FileMsg;
            let desk = Fake::default();
            desk.desk().downloads = Some(dir.join("there/in"));
            desk.desk().promises = promises;
            desk.desk().files_here = vec![dir.join("there/note.txt")];
            let mut v = Viewer::with(&desk, CAP_H264_420 | caps, perms.map(grant), audit);
            let (tx, notices) = mpsc::channel();
            let service = Service::start(
                ServiceConfig { download_dir: dir.join("here/in"), limits: Limits::default(), receive: true, mark: |_, _| Ok(()), host_role: false },
                move |n| drop(tx.send(n)),
            );
            let paste = crate::paste::Paste::new(crate::paste::End::Viewer, Limits::default(), true, |_| {});
            let sealer = std::mem::replace(&mut v.sealer, Sealer::new(&unused_key()));
            let out = Sender::with_writer(Box::new(v.s.try_clone().unwrap()), None, sealer);
            let send: SendFn = Arc::new({
                let out = out.clone();
                move |m: &FileMsg, _| out.send_plaintext(&m.encode())
            });
            service.connected(send.clone(), None);
            paste.connected(send.clone(), None);
            Files { dir, desk, v, service, paste, send, out, asked: Arc::default(), copied: Arc::default(), notices, flags: None, ended: Arc::default(), reader: None }
        }

        /// Reads messages up to the first frame, then goes on in the background.
        fn begin(&mut self) -> &mut Files {
            use crate::protocol::FileMsg;
            let (asked, copied) = (self.asked.clone(), self.copied.clone());
            let handle = move |service: &crate::files::Service, paste: &crate::paste::Paste, m: FileMsg| match m {
                m if paste.wants(&m) => paste.on_message(m),
                m if matches!(m, FileMsg::ClipList { .. } | FileMsg::ClipFetch { .. }) || copied.get().is_some_and(|c| c.wants(&m)) => {
                    asked.lock().unwrap().push(m.clone());
                    if let Some(c) = copied.get() {
                        c.on_message(m);
                    }
                }
                m => service.on_message(m),
            };
            loop {
                match self.v.recv() {
                    HostMsg::File(m) => {
                        if let FileMsg::Caps { flags, .. } = m {
                            assert_eq!(self.flags.replace(flags), None, "once");
                            self.paste.set_caps(flags);
                        }
                        assert!(self.flags.is_some(), "FileCaps comes first");
                        handle(&self.service, &self.paste, m);
                    }
                    HostMsg::VideoFrame { .. } => break,
                    _ => {}
                }
            }
            let opener = std::mem::replace(&mut self.v.opener, Opener::new(&unused_key()));
            let (mut s, mut opener, service, paste, ended) = (self.v.s.try_clone().unwrap(), opener, self.service.clone(), self.paste.clone(), self.ended.clone());
            self.reader = Some(thread::spawn(move || {
                while let Ok(pt) = opener.read_record(&mut s, &mut Vec::new()) {
                    if let HostMsg::File(m) = HostMsg::decode(pt).unwrap() {
                        handle(&service, &paste, m);
                    }
                }
                assert!(ended.load(Ordering::SeqCst), "the session goes on");
            }));
            self
        }

        fn notice(&self, what: impl Fn(&crate::files::Notice) -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while !what(&self.notices.recv_timeout(end - Instant::now()).expect("a notice")) {}
        }

        fn end(&mut self) {
            self.ended.store(true, Ordering::SeqCst);
            self.v.stop.store(true, Ordering::SeqCst);
            self.v.join();
            self.reader.take().unwrap().join().unwrap();
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            self.service.stop();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn looks(name: &str) -> (std::path::PathBuf, Fake) {
        let dir = std::env::temp_dir().join(format!("glide-looks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home/In")).unwrap();
        std::fs::write(dir.join("home/a.txt"), "from the host").unwrap();
        let desk = Fake::default();
        desk.desk().downloads = Some(dir.join("downloads"));
        desk.desk().places = Some(crate::host::folders::Places { starts: vec![("Home".into(), dir.join("home"))], own: vec![] });
        (dir, desk)
    }

    impl Viewer {
        fn folder(&mut self, m: FolderMsg) -> FolderMsg {
            self.send(ClientMsg::Folder(m));
            match self.recv() {
                HostMsg::Folder(m) => m,
                m => panic!("expected an answer about folders, got {m:?}"),
            }
        }
        fn look(&mut self, folder: u32) -> (u8, Vec<(String, u32)>) {
            match self.folder(FolderMsg::Open { request: 9, folder, flags: 0 }) {
                FolderMsg::Listing { request: 9, status, more: false, entries, .. } => (status, entries.into_iter().map(|e| (e.name, e.id)).collect()),
                m => panic!("{m:?}"),
            }
        }
    }

    /// The file window on a connection of its own (§15.1): folders, a file each way, and nothing else.
    #[test]
    fn a_connection_only_for_files() {
        use crate::files::status;
        use crate::protocol::{FileMsg, FILE_CAPS_FOLDERS, FILE_CAPS_RECEIVE, FILE_CAPS_RESUME};
        use sha2::{Digest, Sha256};
        let (dir, desk) = looks("only");
        let person = Arc::new(Here { shows: AtomicBool::new(true), said: Default::default() });
        let mut v = Viewer::files(&desk, FileOptions::default(), person.clone());
        assert!(matches!(v.recv(), HostMsg::ServerHello { config: VideoConfig { width: 0, height: 0, .. }, .. }));
        assert_eq!(v.recv(), HostMsg::HostType(HostType::Linux));
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::Caps { flags, .. }) if flags == FILE_CAPS_FOLDERS | FILE_CAPS_RECEIVE | FILE_CAPS_RESUME));
        v.send(ClientMsg::Ping { client_time_us: 4 });
        assert!(matches!(v.recv(), HostMsg::Pong { client_time_us: 4, .. }));

        let (s, starts) = v.look(0);
        assert_eq!((s, starts[0].0.as_str()), (0, "Home"));
        let (_, mut l) = v.look(starts[0].1);
        l.sort();
        assert_eq!(l.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["In", "a.txt"]);
        let (inside, a) = (l[0].1, l[1].1);

        // Get: the answer with the number of the transfer, then its offer.
        let FolderMsg::Result { request: 1, status: 0, id, .. } = v.folder(FolderMsg::Get { request: 1, ids: vec![a] }) else { panic!() };
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::Offer { id: i, files, .. }) if i == id && files[0].path == "a.txt"));
        v.send(ClientMsg::File(FileMsg::Answer { id, status: 0, detail: String::new() }));
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::Chunk { data, .. }) if data == b"from the host"));
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::End { .. })));
        v.send(ClientMsg::File(FileMsg::Ack { id, bytes: 13 }));
        v.send(ClientMsg::File(FileMsg::Done { id, files: 1 }));

        // Put, into a folder made for it.
        let FolderMsg::Result { request: 2, status: 0, id: new, .. } = v.folder(FolderMsg::New { request: 2, folder: inside, name: "new".into() }) else { panic!() };
        v.send(ClientMsg::Folder(FolderMsg::Put { request: 3, folder: new, transfer: 5 }));
        v.send(ClientMsg::File(FileMsg::Offer { id: 5, total_bytes: 2, files: vec![crate::protocol::FileEntry { path: "b.txt".into(), size: 2, mtime_ms: 1 }] }));
        assert!(matches!(v.recv(), HostMsg::Folder(FolderMsg::Result { request: 3, status: 0, .. })));
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::Answer { id: 5, status: 0, .. })));
        v.send(ClientMsg::File(FileMsg::Chunk { id: 5, index: 0, offset: 0, data: b"hi".to_vec() }));
        v.send(ClientMsg::File(FileMsg::End { id: 5, index: 0, sha256: Sha256::digest(b"hi").into() }));
        while !matches!(v.recv(), HostMsg::File(FileMsg::Done { id: 5, .. })) {}
        assert_eq!(std::fs::read(dir.join("home/In/new/b.txt")).unwrap(), b"hi");
        assert!(!dir.join("downloads").exists());

        // Locked: nothing at all, and all of it again afterwards.
        desk.desk().screen = Some(Screen::Lock);
        assert_eq!(v.look(0), (status::LATER, vec![]));
        for m in [FolderMsg::Get { request: 4, ids: vec![a] }, FolderMsg::New { request: 4, folder: inside, name: "x".into() }] {
            assert!(matches!(v.folder(m), FolderMsg::Result { request: 4, status: status::LATER, .. }));
        }
        v.send(ClientMsg::Folder(FolderMsg::Put { request: 4, folder: inside, transfer: 6 }));
        v.send(ClientMsg::File(FileMsg::Offer { id: 6, total_bytes: 0, files: vec![crate::protocol::FileEntry { path: "c".into(), size: 0, mtime_ms: 1 }] }));
        assert!(matches!(v.recv(), HostMsg::Folder(FolderMsg::Result { request: 4, status: status::LATER, .. })));
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::Answer { id: 6, status: status::LATER, .. })));
        desk.desk().screen = None;
        assert_eq!(v.look(inside).1[0].0, "new");

        // The switch counts at once. Of what is on its way, only the file that has begun gets through, either way.
        std::fs::create_dir(dir.join("home/In/two")).unwrap();
        for (n, size) in [("1", 3 << 20), ("2", 1)] {
            std::fs::write(dir.join("home/In/two").join(n), vec![7u8; size]).unwrap();
        }
        let two = v.look(inside).1.iter().find(|e| e.0 == "two").unwrap().1;
        assert!(matches!(v.folder(FolderMsg::Get { request: 7, ids: vec![two] }), FolderMsg::Result { request: 7, status: 0, .. }));
        let HostMsg::File(FileMsg::Offer { id, .. }) = v.recv() else { panic!() };
        v.send(ClientMsg::File(FileMsg::Answer { id, status: 0, detail: String::new() }));
        let HostMsg::File(FileMsg::Chunk { index: 0, .. }) = v.recv() else { panic!() };
        person.shows.store(false, Ordering::SeqCst);
        v.send(ClientMsg::File(FileMsg::Ack { id, bytes: 4 << 20 }));
        let mut ended = 0;
        loop {
            match v.recv() {
                HostMsg::File(FileMsg::Chunk { index: 0, .. }) => v.send(ClientMsg::File(FileMsg::Ack { id, bytes: 4 << 20 })),
                HostMsg::File(FileMsg::End { index: 0, .. }) => ended += 1,
                HostMsg::File(FileMsg::Cancel { reason: status::DECLINED, .. }) => break,
                m => panic!("{m:?}"),
            }
        }
        assert_eq!(ended, 1);
        person.shows.store(true, Ordering::SeqCst);
        v.send(ClientMsg::Folder(FolderMsg::Put { request: 8, folder: inside, transfer: 8 }));
        let files = ["p", "q"].map(|p| crate::protocol::FileEntry { path: p.into(), size: 1, mtime_ms: 1 }).to_vec();
        v.send(ClientMsg::File(FileMsg::Offer { id: 8, total_bytes: 2, files }));
        assert!(matches!(v.recv(), HostMsg::Folder(FolderMsg::Result { request: 8, status: 0, .. })));
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::Answer { id: 8, status: 0, .. })));
        v.send(ClientMsg::File(FileMsg::Chunk { id: 8, index: 0, offset: 0, data: b"p".to_vec() }));
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::Ack { .. })));
        person.shows.store(false, Ordering::SeqCst);
        v.send(ClientMsg::File(FileMsg::End { id: 8, index: 0, sha256: Sha256::digest(b"p").into() }));
        v.send(ClientMsg::File(FileMsg::Chunk { id: 8, index: 1, offset: 0, data: b"q".to_vec() }));
        while !matches!(v.recv(), HostMsg::File(FileMsg::Cancel { id: 8, reason: status::DECLINED, .. })) {}
        assert!(dir.join("home/In/p").exists() && !dir.join("home/In/q").exists());
        assert_eq!(v.look(inside), (status::DECLINED, vec![]));
        v.send(ClientMsg::Folder(FolderMsg::Put { request: 9, folder: inside, transfer: 7 }));
        v.send(ClientMsg::File(FileMsg::Offer { id: 7, total_bytes: 0, files: vec![crate::protocol::FileEntry { path: "c".into(), size: 0, mtime_ms: 1 }] }));
        assert!(matches!(v.recv(), HostMsg::Folder(FolderMsg::Result { request: 9, status: status::DECLINED, .. })));
        assert!(matches!(v.recv(), HostMsg::File(FileMsg::Answer { id: 7, status: status::DECLINED, .. })));

        // Something that isn't about files ends it. Nothing here was captured, played or typed.
        v.send(ClientMsg::MouseMove { x: 0.5, y: 0.5 });
        v.join();
        let d = desk.desk();
        assert!(d.pipelines == 0 && d.input.is_empty() && d.clip.is_none());
        drop(d);
        // The first of two files stayed there, though the second one was refused.
        assert_eq!(*person.said.lock().unwrap(), ["open 1 test", "test put 1 into new", "test put 1 into In", "closed"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only a viewer that sends nothing at all is gone, not one whose message takes long on a slow line.
    #[test]
    fn a_connection_only_for_files_waits_for_a_slow_line() {
        let (dir, desk) = looks("slow");
        let person = Arc::new(Here { shows: AtomicBool::new(true), said: Default::default() });
        let start = Instant::now();
        let [mut gone, mut slow] = [0, 1].map(|_| Viewer::files(&desk, FileOptions::default(), person.clone()));
        for _ in 0..3 {
            slow.recv();
        }
        let ping = slow.sealer.seal(&ClientMsg::Ping { client_time_us: 7 }.encode());
        // Longer apart than the host waits in one go (500 ms).
        for part in ping.chunks(ping.len() / 13) {
            slow.s.write_all(part).unwrap();
            thread::sleep(Duration::from_millis(750));
        }
        assert!(start.elapsed() > FILES_SILENT);
        assert!(matches!(slow.recv(), HostMsg::Pong { client_time_us: 7, .. }));
        gone.join();
        slow.stop.store(true, Ordering::SeqCst);
        slow.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// It has to end while the viewer reads nothing: soon, though every single write could take much longer.
    #[test]
    fn a_viewer_that_doesnt_read_cant_stay() {
        let (dir, desk) = looks("stuck");
        let person = Arc::new(Here { shows: AtomicBool::new(true), said: Default::default() });
        std::fs::write(dir.join("home/big"), vec![1u8; 48 << 20]).unwrap();
        let mut v = Viewer::files(&desk, FileOptions::default(), person.clone());
        for _ in 0..3 {
            v.recv();
        }
        let start = v.look(0).1[0].1;
        let big = v.look(start).1.iter().find(|e| e.0 == "big").unwrap().1;
        assert!(matches!(v.folder(FolderMsg::Get { request: 1, ids: vec![big] }), FolderMsg::Result { status: 0, .. }));
        let HostMsg::File(crate::protocol::FileMsg::Offer { id, .. }) = v.recv() else { panic!() };
        v.send(ClientMsg::File(crate::protocol::FileMsg::Answer { id, status: 0, detail: String::new() }));
        // Nothing is read from here on, until this computer can't write its answers any more and so reads nothing either.
        // On its own it gives up 5 s after it got stuck. So the whole file comes at once, as if it had arrived already,
        // and what fits between the two is little: otherwise a busy computer needs longer than that to fill it.
        v.send(ClientMsg::File(crate::protocol::FileMsg::Ack { id, bytes: 48 << 20 }));
        socket2::SockRef::from(&v.s).set_send_buffer_size(16 << 10).unwrap();
        v.s.set_write_timeout(Some(Duration::from_millis(300))).unwrap();
        let mut full = None;
        for _ in 0..40_000 {
            let many: Vec<u8> = (0..100).flat_map(|n| v.sealer.seal(&ClientMsg::Ping { client_time_us: n }.encode())).collect();
            full = v.s.write_all(&many).err().map(|e| e.kind());
            if full.is_some() {
                break;
            }
        }
        // And not because it's gone already.
        assert!(matches!(full, Some(std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)), "{full:?}");
        let asked = Instant::now();
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        assert!(asked.elapsed() < Duration::from_secs(3), "{:?}", asked.elapsed());
        assert_eq!(person.said.lock().unwrap().last().unwrap(), "closed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The person at the computer whose files are shown.
    struct Here {
        shows: AtomicBool,
        said: Arc<Mutex<Vec<String>>>,
    }

    impl Person for Here {
        fn allows_files(&self) -> bool {
            self.shows.load(Ordering::SeqCst)
        }
        fn looked(&self, who: &Visitor) {
            self.said.lock().unwrap().push(format!("looked {}", who.name));
        }
        fn files_open(&self, who: &Visitor, lost: Arc<AtomicBool>) -> Box<dyn Send> {
            struct Over(Arc<Mutex<Vec<String>>>, Arc<AtomicBool>);
            impl Drop for Over {
                fn drop(&mut self) {
                    self.0.lock().unwrap().push(if self.1.load(Ordering::SeqCst) { "lost" } else { "closed" }.into());
                }
            }
            self.said.lock().unwrap().push(format!("open {} {}", who.id, who.name));
            Box::new(Over(self.said.clone(), lost))
        }
        fn got_files(&self, who: &Visitor, files: u32, dir: &std::path::Path) {
            self.said.lock().unwrap().push(format!("{} put {files} into {}", who.name, dir.file_name().unwrap().to_string_lossy()));
        }
    }

    #[test]
    fn a_host_that_shows_no_files_says_so() {
        for (name, change) in [("off", (|_, _, p| p.shows = false.into()) as fn(&Fake, &mut FileOptions, &mut Here)), ("no-files", |_, o, _| o.enabled = false), ("old", |f, _, _| f.desk().places = None), ("asks", |f, _, _| f.desk().allows = Some(Allows::Nothing)), ("watches", |f, _, _| f.desk().allows = Some(Allows::ToWatch))] {
            let (dir, desk) = looks(name);
            let mut o = FileOptions::default();
            let mut p = Here { shows: AtomicBool::new(true), said: Default::default() };
            change(&desk, &mut o, &mut p);
            let said = p.said.clone();
            let mut v = Viewer::files(&desk, o, Arc::new(p));
            assert!(matches!((v.recv(), v.recv()), (HostMsg::ServerHello { .. }, HostMsg::HostType(_))));
            assert!(matches!(v.recv(), HostMsg::Folder(FolderMsg::Result { request: 0, status: crate::files::status::DECLINED, .. })), "{name}");
            v.join();
            assert!(said.lock().unwrap().is_empty(), "{name}: nothing was shown");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// In a session with a screen the file window is there with the permission to control and to move files.
    #[test]
    fn the_file_window_follows_the_permissions() {
        use crate::cloud::{Direction, Permissions};
        use crate::protocol::{CAP_FILES, FILE_CAPS_FOLDERS};
        let p = |control, files| Some(Permissions { control, files, ..Default::default() });
        for (i, (perms, there)) in [(None, true), (p(true, Direction::Both), true), (p(false, Direction::Both), false), (p(true, Direction::Off), false)].into_iter().enumerate() {
            let (dir, desk) = looks(&format!("perms-{i}"));
            let mut v = Viewer::with(&desk, CAP_H264_420 | CAP_FILES, perms.map(grant), None);
            let mut flags = 0;
            loop {
                match v.recv() {
                    HostMsg::File(crate::protocol::FileMsg::Caps { flags: f, .. }) => flags = f,
                    HostMsg::VideoFrame { .. } => break,
                    _ => {}
                }
            }
            assert_eq!(flags & FILE_CAPS_FOLDERS != 0, there, "{i}");
            // Asked all the same.
            v.send(ClientMsg::Folder(FolderMsg::Open { request: 1, folder: 0, flags: 0 }));
            v.send(ClientMsg::Ping { client_time_us: 7 });
            let mut listed = false;
            for _ in 0..if there { 2 } else { 1 } {
                loop {
                    match v.recv() {
                        HostMsg::Folder(_) => break listed = true,
                        HostMsg::Pong { .. } => break,
                        _ => {}
                    }
                }
            }
            assert_eq!(listed, there, "{i}");
            v.stop.store(true, Ordering::SeqCst);
            v.join();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn files_go_both_ways_and_are_recorded() {
        use crate::files::Notice;
        use crate::protocol::{CAP_FILES, CAP_FILE_CLIP, FILE_CAPS_CLIP, FILE_CAPS_PASTE_RESUME, FILE_CAPS_RECEIVE, FILE_CAPS_RESUME, FILE_CAPS_SEND};
        let queue = Arc::new(AuditQueue::default());
        let all = crate::cloud::Permissions { control: true, clipboard: crate::cloud::Direction::Both, files: crate::cloud::Direction::Both, ..Default::default() };
        let mut f = Files::new("both", CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP, Some(all), Some(queue.clone()));
        f.begin();
        assert_eq!(f.flags, Some(FILE_CAPS_RECEIVE | FILE_CAPS_SEND | FILE_CAPS_CLIP | FILE_CAPS_RESUME | FILE_CAPS_PASTE_RESUME));

        // Dropped on the viewer's window.
        f.service.send_paths(vec![f.dir.join("here/folder")]);
        f.notice(|n| matches!(n, Notice::Sent { files: 1, bytes: 15 }));
        assert_eq!(std::fs::read(f.dir.join("there/in/folder/a.txt")).unwrap(), b"from the viewer");

        // Asked for.
        f.service.pull().unwrap();
        f.notice(|n| matches!(n, Notice::Received { files: 1, .. }));
        assert_eq!(std::fs::read(f.dir.join("here/in/note.txt")).unwrap(), b"from the host");

        // Pasted.
        let end = Instant::now() + Duration::from_secs(5);
        while f.paste.current().is_none() {
            assert!(Instant::now() < end, "not announced");
            thread::sleep(Duration::from_millis(5));
        }
        let (gen, clip) = f.paste.current().unwrap();
        let w = crate::paste::ThreadWaiter::new();
        let l = f.paste.listing(gen, clip, &w).unwrap();
        let mut buf = [0; 99];
        assert_eq!(f.paste.reader(&l, 0).unwrap().read(&mut buf, &w), Ok(13));
        assert_eq!(&buf[..13], b"from the host");

        f.end();
        let events: Vec<_> = crate::cloud::audit::tests::take(&queue)
            .iter()
            .map(|e| serde_json::to_value(e).unwrap())
            .map(|e| (e["type"].as_str().unwrap().to_string(), e["detail"]["bytes"].as_u64().unwrap(), e["detail"]["names"][0].as_str().unwrap().to_string()))
            .collect();
        let (sent, received) = (("session.file_sent".to_string(), 13, "note.txt".to_string()), ("session.file_received".to_string(), 15, "folder".to_string()));
        assert_eq!(events, [received, sent.clone(), sent]);
    }

    #[test]
    fn files_copied_on_the_viewer_are_pasted_here() {
        use crate::copied::Copied;
        use crate::paste::{End, PasteError, ThreadWaiter};
        use crate::protocol::{FileMsg, CAP_FILES, CAP_VIEWER_FILE_CLIP, FILE_CAPS_PASTE, FILE_CAPS_PASTE_RESUME, FILE_CAPS_RECEIVE, FILE_CAPS_RESUME, FILE_CAPS_SEND, FILE_HOST_FETCH_ID_BIT};
        let queue = Arc::new(AuditQueue::default());
        let all = crate::cloud::Permissions { control: true, clipboard: crate::cloud::Direction::Both, files: crate::cloud::Direction::Both, ..Default::default() };
        let mut f = Files::with("paste-here", CAP_CLIPBOARD | CAP_FILES | CAP_VIEWER_FILE_CLIP, Some(all), Some(queue.clone()), true);
        let copied = Copied::start(End::Host, crate::files::Limits::default(), f.send.clone(), || false, |_| {}).unwrap();
        let _ = f.copied.set(copied.clone());
        f.begin();
        assert_eq!(f.flags, Some(FILE_CAPS_RECEIVE | FILE_CAPS_SEND | FILE_CAPS_PASTE | FILE_CAPS_RESUME | FILE_CAPS_PASTE_RESUME));
        let paste = f.desk.desk().promised.clone().unwrap();

        // Copying moves nothing, and nobody asks for the names.
        copied.announce(vec![f.dir.join("here/folder")]);
        f.desk.wait("the promise", |d| d.promise_changes == 1);
        let (gen, clip) = paste.current().unwrap();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(*f.asked.lock().unwrap(), []);

        // A program here pastes.
        let w = ThreadWaiter::new();
        let l = paste.listing(gen, clip, &w).unwrap();
        assert_eq!(l.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["folder", "folder\\a.txt"]);
        assert_eq!(*f.asked.lock().unwrap(), [FileMsg::ClipList { clip }], "the names only");
        let mut buf = [0; 99];
        assert_eq!(paste.reader(&l, 1).unwrap().read(&mut buf, &w), Ok(15));
        assert_eq!(&buf[..15], b"from the viewer");
        let id = FILE_HOST_FETCH_ID_BIT | 1;
        assert!(f.asked.lock().unwrap().contains(&FileMsg::ClipFetch { id, clip, first: 0, offset: 0 }));

        // Something else is copied there.
        copied.withdraw();
        f.desk.wait("the promise is taken back", |d| d.promise_changes == 2);
        assert_eq!(paste.current(), None);

        // The session ends in the middle of a paste.
        copied.announce(vec![f.dir.join("here/folder")]);
        f.desk.wait("the promise", |d| d.promise_changes == 3);
        let (gen, clip) = paste.current().unwrap();
        let l = paste.listing(gen, clip, &w).unwrap();
        f.end();
        assert!(f.desk.desk().promise_stopped);
        assert_eq!(paste.reader(&l, 1).unwrap().read(&mut buf, &w), Err(PasteError::Lost));
        let events: Vec<_> = crate::cloud::audit::tests::take(&queue).iter().map(|e| serde_json::to_value(e).unwrap()).collect();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!((&events[0]["type"], &events[0]["detail"]["bytes"], &events[0]["detail"]["names"][0]), (&"session.file_received".into(), &15.into(), &"folder".into()));
    }

    /// Part of `files::tests::no_log_names_a_file`: the host's side of a whole session.
    #[test]
    #[ignore = "no_log_names_a_file runs it"]
    fn telltale_session() {
        use crate::copied::Copied;
        use crate::files::{tests::TELLTALE, Limits, Notice};
        use crate::paste::{End, ThreadWaiter};
        use crate::protocol::{FileMsg, CAP_FILES, CAP_FILE_CLIP, CAP_VIEWER_FILE_CLIP};
        let mut f = Files::with(TELLTALE, CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP | CAP_VIEWER_FILE_CLIP, None, None, true);
        let (here, there) = (f.dir.join(format!("here/{TELLTALE}.txt")), f.dir.join(format!("there/{TELLTALE}.txt")));
        std::fs::write(&here, "from the viewer").unwrap();
        std::fs::write(&there, "from the host").unwrap();
        f.desk.desk().files_here = vec![there];
        let copied = Copied::start(End::Host, Limits::default(), f.send.clone(), || false, |_| {}).unwrap();
        let _ = f.copied.set(copied.clone());
        f.begin();
        f.service.send_paths(vec![here.clone()]);
        f.notice(|n| matches!(n, Notice::Sent { .. }));
        f.service.pull().unwrap();
        f.notice(|n| matches!(n, Notice::Received { .. }));
        // One that arrives damaged.
        let entry = crate::protocol::FileEntry { path: format!("{TELLTALE}.doc"), size: 1, mtime_ms: 0 };
        for m in [
            FileMsg::Offer { id: 99, total_bytes: 1, files: vec![entry] },
            FileMsg::Chunk { id: 99, index: 0, offset: 0, data: vec![1] },
            FileMsg::End { id: 99, index: 0, sha256: [0; 32] },
        ] {
            (f.send)(&m, false).unwrap();
        }
        // Pasted here, then changed there.
        let paste = f.desk.desk().promised.clone().unwrap();
        copied.announce(vec![here.clone()]);
        f.desk.wait("the promise", |d| d.promise_changes == 1);
        let (gen, clip) = paste.current().unwrap();
        let w = ThreadWaiter::new();
        let l = paste.listing(gen, clip, &w).unwrap();
        let mut buf = [0; 99];
        assert_eq!(paste.reader(&l, 0).unwrap().read(&mut buf, &w), Ok(15));
        std::fs::write(&here, "something else now").unwrap();
        assert!(paste.reader(&l, 0).unwrap().read(&mut buf, &w).is_err());
        f.end();
    }

    #[test]
    fn the_viewers_copied_files_follow_what_both_sides_and_the_session_allow() {
        use crate::cloud::{Direction, Permissions};
        use crate::protocol::{FileMsg, CAP_FILES, CAP_VIEWER_FILE_CLIP, FILE_CAPS_PASTE};
        let all = CAP_CLIPBOARD | CAP_FILES | CAP_VIEWER_FILE_CLIP;
        let p = |control, clipboard, files| Some(Permissions { control, clipboard, files, ..Default::default() });
        use Direction::*;
        for (name, caps, perms, desk, want) in [
            ("yes", all, None, true, true),
            ("this desk can't", all, None, false, false),
            ("older viewer", CAP_CLIPBOARD | CAP_FILES, None, true, false),
            ("no clipboard", CAP_FILES | CAP_VIEWER_FILE_CLIP, None, true, false),
            ("to host", all, p(true, ToHost, ToHost), true, true),
            ("clipboard to viewer", all, p(true, ToViewer, Both), true, false),
            ("files to viewer", all, p(true, Both, ToViewer), true, false),
            ("view only", all, p(false, Both, Both), true, false),
        ] {
            let mut f = Files::with(&format!("viewer-{}", name.replace([' ', '\''], "-")), caps, perms, None, desk);
            f.begin();
            assert_eq!(f.flags.unwrap() & FILE_CAPS_PASTE != 0, want, "{name}");
            // A viewer that announces anyway, whatever it was told.
            (f.send)(&FileMsg::Clip { clip: 1, items: 1 }, false).unwrap();
            if want {
                f.desk.wait(name, |d| d.promise_changes == 1);
            } else {
                thread::sleep(Duration::from_millis(100));
                let promised = f.desk.desk().promised.clone();
                assert_eq!(promised.and_then(|p| p.current()), None, "{name}");
                assert_eq!(f.desk.desk().promise_changes, 0, "{name}");
            }
            assert_eq!(*f.asked.lock().unwrap(), [], "{name}");
            f.end();
        }
    }

    #[test]
    fn files_follow_what_both_sides_and_the_session_allow() {
        use crate::cloud::{Direction, Permissions};
        use crate::files::Notice;
        use crate::protocol::{CAP_FILES, CAP_FILE_CLIP, FILE_CAPS_CLIP, FILE_CAPS_PASTE_RESUME, FILE_CAPS_RECEIVE, FILE_CAPS_RESUME, FILE_CAPS_SEND};
        let all = CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP;
        let p = |control, clipboard, files| Some(Permissions { control, clipboard, files, ..Default::default() });
        use Direction::*;
        for (name, caps, perms, want) in [
            ("older viewer", CAP_CLIPBOARD | CAP_FILES, None, Some(FILE_CAPS_RECEIVE | FILE_CAPS_SEND)),
            ("no clipboard", CAP_FILES | CAP_FILE_CLIP, None, Some(FILE_CAPS_RECEIVE | FILE_CAPS_SEND)),
            ("no files", CAP_CLIPBOARD | CAP_FILE_CLIP, None, None),
            ("off", all, p(true, Both, Off), None),
            ("to host", all, p(true, Both, ToHost), Some(FILE_CAPS_RECEIVE)),
            ("to viewer", all, p(true, Both, ToViewer), Some(FILE_CAPS_SEND | FILE_CAPS_CLIP)),
            ("clipboard to host", all, p(true, ToHost, ToViewer), Some(FILE_CAPS_SEND)),
            ("view only", all, p(false, Both, Both), Some(FILE_CAPS_SEND | FILE_CAPS_CLIP)),
            ("view only, to host", all, p(false, Both, ToHost), None),
        ] {
            let mut f = Files::new(&name.replace(' ', "-"), caps, perms, None);
            f.begin();
            assert_eq!(f.flags, want.map(|w| w | FILE_CAPS_RESUME | if w & FILE_CAPS_CLIP != 0 { FILE_CAPS_PASTE_RESUME } else { 0 }), "{name}");
            // A viewer that sends anyway, whatever it was told.
            if want.is_some_and(|w| w & FILE_CAPS_RECEIVE == 0) {
                f.service.set_peer_caps(FILE_CAPS_RECEIVE, crate::files::Limits::default());
                f.service.send_paths(vec![f.dir.join("here/folder")]);
                assert!(f.notices.recv_timeout(Duration::from_millis(200)).is_err(), "{name}");
                assert!(!f.dir.join("there/in").exists(), "{name}");
            }
            if want.is_some_and(|w| w & FILE_CAPS_SEND == 0) {
                f.service.set_peer_caps(FILE_CAPS_SEND, crate::files::Limits::default());
                f.service.pull().unwrap();
                assert!(f.notices.recv_timeout(Duration::from_millis(200)).is_err(), "{name}");
            }
            f.end();
        }
        // Copied, but marked as a secret.
        let mut f = Files::new("secret", CAP_FILES, None, None);
        f.desk.desk().secret_here = true;
        f.begin();
        f.service.pull().unwrap();
        f.notice(|n| matches!(n, Notice::Info(m) if m.contains("marked as private")));
        assert!(!f.dir.join("here/in").exists());
        f.end();
        // What was copied is gone.
        let mut f = Files::new("nothing", CAP_FILES, None, None);
        std::fs::remove_file(f.dir.join("there/note.txt")).unwrap();
        f.begin();
        f.service.pull().unwrap();
        f.notice(|n| matches!(n, Notice::Info(m) if m.starts_with("No files")));
        f.end();
    }

    #[test]
    fn a_locked_computer_keeps_the_files_copied_before() {
        use crate::files::Notice;
        use crate::protocol::{CAP_FILES, CAP_FILE_CLIP};
        for (name, screen) in [("lock", Screen::Lock), ("clock", Screen::LockClock), ("other", Screen::OtherSession)] {
            let mut f = Files::new(name, CAP_FILES, None, None);
            f.desk.desk().screen = Some(screen);
            f.begin();
            f.service.pull().unwrap();
            f.notice(|n| matches!(n, Notice::Info(m) if m.contains("The other computer is locked")));
            assert!(!f.dir.join("here/in").exists(), "{name}");
            // It still takes files.
            f.service.send_paths(vec![f.dir.join("here/folder")]);
            f.notice(|n| matches!(n, Notice::Sent { files: 1, .. }));
            // An administrator prompt doesn't lock it.
            f.desk.desk().screen = Some(Screen::AdminPrompt);
            f.service.pull().unwrap();
            f.notice(|n| matches!(n, Notice::Received { files: 1, .. }));
            f.end();
        }
        // Lock after reading the clipboard, collecting files, sending the pull reply,
        // or accepting the offer. Only the last case has given the viewer a name.
        for asked in 1..=4 {
            let mut f = Files::new(&format!("locks-{asked}"), CAP_FILES, None, None);
            f.begin();
            f.desk.desk().locks_after = Some(asked);
            f.service.pull().unwrap();
            let offered = std::cell::Cell::new(false);
            f.notice(|n| match n {
                Notice::Started { incoming: true, .. } => {
                    assert_eq!(asked, 4, "offer before unlock at check {asked}");
                    assert!(!offered.replace(true), "duplicate offer");
                    false
                }
                Notice::Info(m) => {
                    assert!(asked < 4);
                    assert_eq!(m, crate::copied::LOCKED);
                    true
                }
                Notice::Failed(m) => {
                    assert!(offered.get());
                    assert_eq!(m, &format!("The host stopped sending files ({})", crate::copied::LOCKED));
                    true
                }
                Notice::Received { .. } | Notice::Audit { .. } => panic!("{asked}: {n:?}"),
                _ => false,
            });
            assert!(!f.dir.join("here/in/note.txt").exists(), "{asked}");
            f.desk.desk().screen = Some(Screen::Desktop);
            f.service.pull().unwrap();
            f.notice(|n| matches!(n, Notice::Received { files: 1, .. }));
            f.end();
        }
        // Announced in this session, before the lock: stays here too, until it is unlocked.
        let mut f = Files::new("announced", CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP, None, None);
        f.begin();
        let end = Instant::now() + Duration::from_secs(5);
        while f.paste.current().is_none() {
            assert!(Instant::now() < end, "not announced");
            thread::sleep(Duration::from_millis(5));
        }
        f.desk.desk().screen = Some(Screen::Lock);
        let (gen, clip) = f.paste.current().unwrap();
        let w = crate::paste::ThreadWaiter::new();
        let refused = crate::paste::PasteError::Failed(crate::files::status::DECLINED, crate::copied::LOCKED.into());
        assert_eq!(f.paste.listing(gen, clip, &w).err(), Some(refused));
        f.desk.desk().screen = Some(Screen::Desktop);
        // The pasting side keeps an error for a moment.
        let end = Instant::now() + Duration::from_secs(5);
        let l = loop {
            assert!(Instant::now() < end, "still refused");
            match f.paste.listing(gen, clip, &w) {
                Ok(l) => break l,
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        };
        let mut buf = [0; 99];
        assert_eq!(f.paste.reader(&l, 0).unwrap().read(&mut buf, &w), Ok(13));
        f.end();
    }

    #[test]
    fn the_log_says_why_a_session_ended() {
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["three_ends_of_a_session", "--ignored", "--nocapture"]).output().unwrap();
        let log = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        assert!(out.status.success(), "{log}");
        let ends: Vec<_> = log.lines().filter_map(|l| l.split_once("session 1: ended: ").map(|l| l.1)).collect();
        assert_eq!(ends[..2], ["the viewer disconnected", "closed by this computer"], "{log}");
        assert!(ends[2].starts_with("connection lost (connection "), "{log}");
        assert_eq!(log.lines().filter(|l| l.contains("session 1: video total ") && l.contains(" s: TCP, 1920x1080 H.264 fast, ")).count(), 3, "{log}");
    }

    #[test]
    #[ignore = "the_log_says_why_a_session_ended runs it"]
    fn three_ends_of_a_session() {
        let desk = Fake::default();
        let start = || {
            let mut v = Viewer::new(&desk, CAP_H264_420);
            v.config();
            v.frame();
            v
        };
        let mut v = start();
        v.s.shutdown(std::net::Shutdown::Both).unwrap();
        v.join();
        let mut v = start();
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        // Closing with something unread resets the connection, as a network that gave out does.
        let mut v = start();
        v.send(ClientMsg::Ping { client_time_us: 1 });
        v.s.peek(&mut [0]).unwrap();
        let host = v.host.take().unwrap();
        drop(v);
        host.join().unwrap();
    }

    /// Secure screens (PROTOCOL.md §10) are in no release: a viewer that offers them (bit 23) gets
    /// what every other viewer gets, and none of their messages (0xC0 to 0xC3).
    #[test]
    fn secure_screens_are_not_offered() {
        let desk = Fake::default();
        desk.desk().pictures = vec![0];
        let mut types = vec![];
        for caps in [CAP_H264_420, CAP_H264_420 | 1 << 23] {
            let mut v = Viewer::new(&desk, caps);
            v.send(ClientMsg::Ping { client_time_us: 1 });
            let mut got = vec![];
            loop {
                let m = v.opener.read_record(&mut v.s, &mut Vec::new()).unwrap();
                assert!(!(0xC0..=0xC3).contains(&m[0]), "message {:#x}", m[0]);
                got.push(m[0]);
                if matches!(HostMsg::decode(m), Ok(HostMsg::Pong { .. })) {
                    break;
                }
            }
            got.sort();
            got.dedup();
            types.push(got);
            v.stop.store(true, Ordering::SeqCst);
            v.join();
        }
        assert_eq!(types[0][0], types[1][0], "both start with the same ServerHello");
    }

    #[test]
    fn secure_screens_require_a_direct_session() {
        let caps = CAP_H264_420 | crate::secure::agent::CAP_SECURE_SCREENS;
        assert!(allows_secure_screens(caps, false, false));
        assert!(!allows_secure_screens(CAP_H264_420, false, false));
        assert!(!allows_secure_screens(caps, false, true));
        assert!(!allows_secure_screens(caps, true, false));
        assert!(!allows_secure_screens(caps, true, true));
    }

    /// With a broker on this computer (only in a build with `secure-screens`), and next to the ordinary session.
    #[test]
    fn a_viewer_reaches_the_broker() {
        use crate::secure::{agent, broker::Conn, outer::Outer};
        let desk = Fake::default();
        let broker = Arc::new(agent::tests::Fake::default());
        *broker.window.lock().unwrap() = Some(true);
        desk.desk().broker = Some(broker.clone());
        // The next message of theirs, or None if a Pong comes first.
        fn next(v: &mut Viewer) -> Option<Outer> {
            loop {
                let m = v.opener.read_record(&mut v.s, &mut Vec::new()).unwrap();
                if m[0] >> 4 == 0xC {
                    return Some(Outer::decode(&m).unwrap());
                }
                if matches!(HostMsg::decode(m), Ok(HostMsg::Pong { .. })) {
                    return None;
                }
            }
        }
        let say = |v: &mut Viewer, m: Outer| {
            let r = v.sealer.seal(&m.encode());
            v.s.write_all(&r).unwrap();
        };
        let mut v = Viewer::new(&desk, CAP_H264_420 | agent::CAP_SECURE_SCREENS);
        assert_eq!(next(&mut v), Some(Outer::Caps { version: 1, window: true }));
        say(&mut v, Outer::Open(Conn(1)));
        say(&mut v, Outer::Data(Conn(1), vec![1, 2, 3]));
        assert_eq!(next(&mut v), Some(Outer::Data(Conn(1), vec![1, 2, 3])));
        v.send(ClientMsg::Ping { client_time_us: 1 });
        assert_eq!(next(&mut v), None, "the ordinary session goes on");
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        assert!(broker.links.lock().unwrap()[0].closed(), "it ends with the session");

        // Not for a viewer that doesn't know it, and not in a managed session.
        for (caps, grant) in [(CAP_H264_420, None), (CAP_H264_420 | agent::CAP_SECURE_SCREENS, Some(grant(crate::cloud::Permissions::default())))] {
            let mut v = Viewer::with(&desk, caps, grant, None);
            say(&mut v, Outer::Open(Conn(1)));
            say(&mut v, Outer::Data(Conn(1), vec![1]));
            thread::sleep(Duration::from_millis(200));
            v.send(ClientMsg::Ping { client_time_us: 1 });
            assert_eq!(next(&mut v), None);
            v.stop.store(true, Ordering::SeqCst);
            v.join();
        }
        assert_eq!(broker.links.lock().unwrap().len(), 1);
    }

    #[test]
    fn clipboard_only_with_viewers_that_have_it() {
        let copy = |s: &str| ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some(s.into()), ..Default::default() });
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_CLIPBOARD);
        v.config();
        assert!(matches!(v.recv(), HostMsg::ClipboardCaps { formats: 0x33, .. }), "before the first frame");
        v.send(copy("hi"));
        desk.wait("copied text", |d| d.copied == ["hi"]);
        v.stop.store(true, Ordering::SeqCst);
        v.join();

        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        v.frame();
        v.send(copy("unasked"));
        v.send(ClientMsg::Ping { client_time_us: 1 });
        assert!(matches!(v.recv(), HostMsg::Pong { .. }));
        assert_eq!(desk.desk().copied, ["hi"]);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn sound_only_with_viewers_that_play_it() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_AUDIO_PCM);
        v.config();
        // Next to the video, in no particular order with it.
        let mut got = vec![];
        while got.len() < 2 {
            match v.recv() {
                HostMsg::AudioConfig(c) => got.push(c.codec as u32),
                HostMsg::AudioFrame { data, .. } => got.push(data.len() as u32),
                _ => {}
            }
        }
        assert_eq!(got, [crate::protocol::AUDIO_CODEC_PCM_S16 as u32, 1920]);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// §14: for a viewer that offers one, when it asks, and gone with the session.
    #[test]
    fn the_viewers_microphone() {
        let next = |v: &mut Viewer| loop {
            if let HostMsg::Sound(m) = v.recv() {
                return m;
            }
        };
        let on = || ClientMsg::Sound(SoundMsg::MicConfig(crate::protocol::AudioConfig { codec: 2, sample_rate: 48_000, channels: 1, frame_samples: 960 }));
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_MICROPHONE);
        v.config();
        assert_eq!(next(&mut v), SoundMsg::Caps { flags: SOUND_CAPS_MICROPHONE });
        assert!(desk.desk().microphone.is_none(), "off until asked for");
        v.send(on());
        assert_eq!(next(&mut v), SoundMsg::MicState { state: 1, why: 0 });
        let feed = desk.desk().microphone.clone().unwrap();
        assert_eq!(feed.viewer, "test");
        feed.recording(true);
        assert_eq!(next(&mut v), SoundMsg::MicState { state: 2, why: 0 });
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        assert!(desk.desk().microphone.is_none());

        // A viewer that never offered one, and one that knows Opus only.
        for (caps, flags) in [(0, None), (CAP_AUDIO_PCM | CAP_AUDIO_OPUS, Some(SOUND_CAPS_OPUS))] {
            let mut v = Viewer::new(&desk, CAP_H264_420 | caps);
            v.config();
            if let Some(flags) = flags {
                assert_eq!(next(&mut v), SoundMsg::Caps { flags });
            }
            v.send(on());
            v.send(ClientMsg::Ping { client_time_us: 1 });
            loop {
                match v.recv() {
                    HostMsg::Pong { .. } => break,
                    HostMsg::Sound(m) => panic!("{m:?}"),
                    _ => {}
                }
            }
            assert!(desk.desk().microphone.is_none());
            v.stop.store(true, Ordering::SeqCst);
            v.join();
        }
    }

    /// Where somebody at the computer is asked first (the portal): offered and on only while everything is allowed.
    #[test]
    fn a_microphone_waits_for_the_permission() {
        let desk = Fake::default();
        desk.desk().allows = Some(Allows::Nothing);
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_AUDIO_PCM | CAP_AUDIO_OPUS | CAP_MICROPHONE);
        // What comes until the next Pong, or until there are `n`.
        let heard = |v: &mut Viewer, n: usize| {
            let mut got = vec![];
            if n == 0 {
                v.send(ClientMsg::Ping { client_time_us: 1 });
            }
            while n == 0 || got.len() < n {
                match v.recv() {
                    HostMsg::Pong { .. } => break,
                    HostMsg::Sound(m) => got.push(m),
                    _ => {}
                }
            }
            got
        };
        let on = || ClientMsg::Sound(SoundMsg::MicConfig(crate::protocol::AudioConfig { codec: 2, sample_rate: 48_000, channels: 1, frame_samples: 960 }));
        let both = SoundMsg::Caps { flags: SOUND_CAPS_OPUS | SOUND_CAPS_MICROPHONE };
        for allows in [Allows::Nothing, Allows::ToWatch] {
            desk.desk().allows = Some(allows);
            v.send(on());
            let got = heard(&mut v, 0);
            assert!(got.iter().all(|m| *m == SoundMsg::Caps { flags: SOUND_CAPS_OPUS }), "{allows:?} {got:?}");
            assert!(desk.desk().microphone.is_none());
        }
        desk.desk().allows = Some(Allows::Everything);
        assert_eq!(heard(&mut v, 1), std::slice::from_ref(&both));
        assert!(desk.desk().microphone.is_none(), "what was asked before that doesn't count");
        v.send(on());
        assert_eq!(heard(&mut v, 1), [SoundMsg::MicState { state: 1, why: 0 }]);
        desk.desk().allows = Some(Allows::ToWatch);
        desk.wait("the microphone is gone", |d| d.microphone.is_none());
        let got = heard(&mut v, 2);
        assert!(got.contains(&SoundMsg::Caps { flags: SOUND_CAPS_OPUS }) && got.contains(&SoundMsg::MicState { state: 0, why: 1 }), "{got:?}");
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// A session that hears its viewer no more doesn't go on showing the screen.
    #[test]
    fn a_panic_where_messages_arrive_ends_the_session() {
        use crate::protocol::{CAP_INPUT_EXT, INPUT_CAPS_LOCKS};
        let desk = Fake::default();
        desk.desk().input_caps = INPUT_CAPS_LOCKS;
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_INPUT_EXT);
        v.config();
        v.send(ClientMsg::LockState { locks: 0x7F });
        v.join();
        assert!(desk.desk().finished);
    }

    #[test]
    fn input_extensions_are_offered_to_viewers_that_know_them() {
        use crate::protocol::{CAP_INPUT_EXT, INPUT_CAPS_LOCKS, INPUT_CAPS_RELATIVE};
        let desk = Fake::default();
        let caps = INPUT_CAPS_RELATIVE | INPUT_CAPS_LOCKS;
        desk.desk().input_caps = caps;
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_INPUT_EXT);
        v.config();
        assert_eq!(v.recv(), HostMsg::InputCaps { flags: caps });
        v.send(ClientMsg::MouseDelta { dx: 5, dy: -3 });
        v.send(ClientMsg::LockState { locks: 1 });
        desk.wait("motion and locks", |d| d.input == [InputEvent::MouseDelta { dx: 5, dy: -3 }, InputEvent::Locks(1)]);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        // An older viewer, and a platform without any.
        for (viewer, host) in [(CAP_H264_420, caps), (CAP_H264_420 | CAP_INPUT_EXT, 0)] {
            let desk = Fake::default();
            desk.desk().input_caps = host;
            let mut v = Viewer::new(&desk, viewer);
            v.config();
            v.frame();
            v.stop.store(true, Ordering::SeqCst);
            v.join();
        }
    }

    /// Bits 5 and 6 are only for viewers that say they know them (§3.10).
    #[test]
    fn touch_and_pen_are_offered_to_viewers_that_know_them() {
        use crate::pointer::{Contact, PenState, Phase, PEN_IN_RANGE, PEN_TOUCHES};
        use crate::protocol::{CAP_INPUT_EXT, INPUT_CAPS_PEN, INPUT_CAPS_SCROLL, INPUT_CAPS_TOUCH};
        let new_desk = || {
            let desk = Fake::default();
            desk.desk().input_caps = INPUT_CAPS_SCROLL;
            desk.desk().pointer_caps = INPUT_CAPS_TOUCH | INPUT_CAPS_PEN;
            desk
        };
        let caps = INPUT_CAPS_SCROLL | INPUT_CAPS_TOUCH | INPUT_CAPS_PEN;
        for (viewer, offered) in [(CAP_INPUT_EXT, INPUT_CAPS_SCROLL), (CAP_INPUT_EXT | CAP_POINTER_INPUT, caps)] {
            let desk = new_desk();
            let mut v = Viewer::new(&desk, CAP_H264_420 | viewer);
            v.config();
            assert_eq!(v.recv(), HostMsg::InputCaps { flags: offered });
            v.stop.store(true, Ordering::SeqCst);
            v.join();
        }
        let desk = new_desk();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_INPUT_EXT | CAP_POINTER_INPUT);
        v.config();
        let touch = |phase| vec![Contact { id: 4, phase, x: 0.5, y: 0.25, pressure: 9 }];
        let pen = |flags| PenState { flags, x: 0.5, ..PenState::GONE };
        v.send(ClientMsg::Touch(touch(Phase::Down)));
        v.send(ClientMsg::Pen(pen(PEN_IN_RANGE | PEN_TOUCHES)));
        let mut want = vec![InputEvent::Touch(touch(Phase::Down)), InputEvent::Pen(pen(PEN_IN_RANGE | PEN_TOUCHES))];
        desk.wait("a finger and the pen", |d| d.input == want);
        // A screen that takes no input: what is down goes, and nothing new comes.
        desk.desk().screen = Some(Screen::Protected);
        want.push(InputEvent::ReleaseAll);
        desk.wait("letting go", |d| d.input == want);
        v.send(ClientMsg::Touch(touch(Phase::Moved)));
        v.send(ClientMsg::Pen(pen(PEN_IN_RANGE)));
        v.send(ClientMsg::Touch(touch(Phase::Up)));
        want.push(InputEvent::Touch(touch(Phase::Up)));
        desk.wait("only the end of the touch", |d| d.input == want);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// The next message about controllers, if there is one before the host answers a ping.
    fn pad_message(v: &mut Viewer) -> Option<crate::pads::PadMsg> {
        v.send(ClientMsg::Ping { client_time_us: 9 });
        let mut got = None;
        loop {
            match v.recv() {
                HostMsg::Pad(m) => assert_eq!(got.replace(m), None),
                HostMsg::Pong { .. } => return got,
                _ => {}
            }
        }
    }

    #[test]
    fn the_viewers_controllers_play_here() {
        use crate::pads::{button::*, PadKind, PadMsg, PadState, PAD_CONNECTED};
        use crate::protocol::CAP_GAMEPADS;
        let desk = Fake::default();
        let pads = Arc::new(crate::host::pads::fake::Desk::default());
        desk.desk().pads = Some(pads.clone());
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_GAMEPADS);
        assert_eq!(pad_message(&mut v), Some(PadMsg::Caps { status: 0, max_pads: 2, features: 1 }));
        let state = |buttons| ClientMsg::Pad(PadMsg::State { pad: 5, state: PadState { buttons, ..Default::default() } });
        let is = |what: &str, want: &[Option<u32>]| desk.wait(what, |_| pads.states.lock().unwrap().iter().map(|s| s.map(|s| s.buttons)).eq(want.iter().copied()));
        v.send(ClientMsg::Pad(PadMsg::Attach { pad: 5, kind: PadKind::Nintendo, features: 1 }));
        v.send(state(SOUTH));
        is("a press", &[Some(SOUTH)]);
        assert_eq!(pad_message(&mut v), Some(PadMsg::Result { pad: 5, result: PAD_CONNECTED }));
        // The game shakes it.
        (pads.rumbles.lock().unwrap()[0])(500, 6);
        loop {
            if let HostMsg::Pad(m) = v.recv() {
                break assert_eq!(m, PadMsg::Rumble { pad: 5, strong: 500, weak: 6 });
            }
        }
        // The viewer's window lost the keyboard.
        v.send(ClientMsg::ReleaseAll);
        is("at rest", &[Some(0)]);
        v.send(state(EAST));
        is("the next press", &[Some(EAST)]);
        desk.desk().screen = Some(Screen::Protected);
        is("a screen without input", &[Some(0)]);
        v.send(state(EAST | UP));
        pad_message(&mut v);
        is("still at rest", &[Some(0)]);
        desk.desk().screen = None;
        desk.wait("the desktop", |d| d.recovered == 1);
        v.send(state(UP));
        is("the desktop is back", &[Some(UP)]);
        // The connection is lost with a button down.
        v.s.shutdown(std::net::Shutdown::Both).unwrap();
        v.join();
        assert_eq!(*pads.states.lock().unwrap(), [None], "unplugged");
    }

    /// What came until the host has read everything sent so far, and a little longer.
    fn all_messages(v: &mut Viewer) -> Vec<HostMsg> {
        let mut got = vec![];
        for _ in 0..3 {
            thread::sleep(Duration::from_millis(50));
            v.send(ClientMsg::Ping { client_time_us: 9 });
            loop {
                match v.recv() {
                    HostMsg::Pong { .. } => break,
                    m => got.push(m),
                }
            }
        }
        got
    }

    /// The same, and on until what has to come is there. That may take long: a busy computer stands still for seconds.
    fn messages_until(v: &mut Viewer, there: impl Fn(&[HostMsg]) -> bool) -> Vec<HostMsg> {
        let (end, mut got) = (Instant::now() + Duration::from_secs(60), all_messages(v));
        while !there(&got) {
            assert!(Instant::now() < end, "not all of it came: {got:?}");
            got.extend(all_messages(v));
        }
        got
    }

    /// The desk's lock knows nothing of the question here: the gate alone has to hold everything back.
    #[test]
    fn nothing_goes_in_or_out_before_somebody_here_allows_it() {
        use crate::pads::{button::*, PadKind, PadMsg, PadState};
        use crate::pointer::{Contact, PenState, Phase, PEN_IN_RANGE, PEN_TOUCHES};
        use crate::protocol::{FileEntry, FileMsg, CAP_FILES, CAP_FILE_CLIP, CAP_GAMEPADS, CAP_INPUT_EXT};
        let dir = std::env::temp_dir().join(format!("glide-session-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("note.txt"), "from the host").unwrap();
        let desk = Fake::default();
        let pads = Arc::new(crate::host::pads::fake::Desk::default());
        {
            let mut d = desk.desk();
            (d.allows, d.pads, d.downloads) = (Some(Allows::Nothing), Some(pads.clone()), Some(dir.join("in")));
            d.files_here = vec![dir.join("note.txt")];
            (d.input_caps, d.pointer_caps) = (crate::protocol::INPUT_CAPS_RELATIVE, crate::protocol::INPUT_CAPS_TOUCH | crate::protocol::INPUT_CAPS_PEN);
        }
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_AUDIO_PCM | CAP_CLIPBOARD | CAP_CLIPBOARD_PRIVACY | CAP_FILES | CAP_FILE_CLIP | CAP_GAMEPADS | CAP_INPUT_EXT | CAP_POINTER_INPUT);
        let key = |down| ClientMsg::Key { hid_usage: 4, down };
        let text = |s: &str| ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some(s.into()), ..Default::default() });
        let state = |buttons| ClientMsg::Pad(PadMsg::State { pad: 0, state: PadState { buttons, ..Default::default() } });
        let offer = |id| ClientMsg::File(FileMsg::Offer { id, total_bytes: 1, files: vec![FileEntry { path: "a".into(), size: 1, mtime_ms: 0 }] });
        let finger = |phase| ClientMsg::Touch(vec![Contact { id: 0, phase, x: 0.5, y: 0.5, pressure: 0 }]);
        let pushes = |v: &mut Viewer, id| {
            for m in [
                key(true),
                ClientMsg::MouseMove { x: 0.5, y: 0.5 },
                ClientMsg::MouseButton { button: 0, down: true },
                ClientMsg::MouseWheel { dx: 0.0, dy: 1.0 },
                ClientMsg::MouseDelta { dx: 1, dy: 1 },
                finger(Phase::Down),
                ClientMsg::Pen(PenState { flags: PEN_IN_RANGE | PEN_TOUCHES, x: 0.5, ..PenState::GONE }),
                ClientMsg::Pad(PadMsg::Attach { pad: 0, kind: PadKind::Xbox, features: 0 }),
                state(SOUTH),
                text("from the viewer"),
                offer(id),
                ClientMsg::File(FileMsg::Pull),
                ClientMsg::File(FileMsg::ClipList { clip: 1 }),
                ClientMsg::File(FileMsg::ClipFetch { id: crate::protocol::FILE_FETCH_ID_BITS | id, clip: 1, first: 0, offset: 0 }),
                ClientMsg::File(FileMsg::Resume { id, offer: [1; 32], index: 0, offset: 0 }),
            ] {
                v.send(m);
            }
        };
        let answers = |got: &[HostMsg]| {
            let n = |f: fn(&FileMsg) -> bool| got.iter().filter(|m| matches!(m, HostMsg::File(m) if f(m))).count();
            [
                n(|m| matches!(m, FileMsg::Answer { status: 1, .. })),
                n(|m| matches!(m, FileMsg::PullResult { status: 1, .. })),
                n(|m| matches!(m, FileMsg::ClipListing { status: 1, .. })),
                n(|m| matches!(m, FileMsg::Cancel { reason: 1, .. })),
                n(|m| matches!(m, FileMsg::ResumeAt { status: 12, .. })),
            ]
        };
        // It tells this computer nothing, and the viewer only that nobody has allowed it.
        let kept = |v: &mut Viewer| {
            let answered = |got: &[HostMsg]| answers(got).iter().all(|n| *n > 0);
            let mut got = messages_until(v, answered);
            // And nothing after the last answer.
            got.extend(all_messages(v));
            for m in &got {
                let ok = match m {
                    HostMsg::VideoFrame { .. } | HostMsg::AudioFrame { .. } | HostMsg::Clipboard(_) | HostMsg::ClipboardWithPrivacy(..) | HostMsg::CursorShape { .. } | HostMsg::CursorPos { .. } => false,
                    HostMsg::File(FileMsg::Clip { items, .. }) => *items == 0,
                    HostMsg::File(FileMsg::Offer { .. } | FileMsg::Chunk { .. }) => false,
                    HostMsg::File(FileMsg::ClipListing { status, files, .. }) => *status != 0 && files.is_empty(),
                    _ => true,
                };
                assert!(ok, "{m:?}");
            }
            assert_eq!(answers(&got), [1; 5], "an answer to everything that waits for one: {got:?}");
        };
        pushes(&mut v, 1);
        desk.copy_text("copied before the answer");
        desk.copy_files(vec![dir.join("note.txt")]);
        kept(&mut v);
        assert_eq!(desk.desk().input, []);
        assert!(desk.desk().copied.is_empty() && pads.states.lock().unwrap().is_empty() && !dir.join("in").exists());

        // Somebody allows it.
        desk.desk().allows = Some(Allows::Everything);
        desk.wait("the desktop", |d| d.recovered == 1);
        desk.copy_text("copied after it");
        v.send(ClientMsg::Pad(PadMsg::Attach { pad: 0, kind: PadKind::Xbox, features: 0 }));
        v.send(state(SOUTH));
        v.send(key(true));
        v.send(finger(Phase::Down));
        v.send(text("again"));
        let got = messages_until(&mut v, |got| got.iter().any(|m| matches!(m, HostMsg::VideoFrame { .. })) && got.iter().any(|m| matches!(m, HostMsg::Clipboard(_))));
        let first = got.iter().find_map(|m| if let HostMsg::VideoFrame { flags, .. } = m { Some(flags & FRAME_FLAG_KEYFRAME != 0) } else { None });
        assert_eq!(first, Some(true), "the picture starts with a keyframe");
        let texts: Vec<_> = got.iter().filter_map(|m| if let HostMsg::Clipboard(c) = m { c.text.clone() } else { None }).collect();
        assert_eq!(texts, ["copied after it"]);
        desk.wait("the key, the finger and the text", |d| d.input.len() >= 2 && !d.copied.is_empty());
        assert_eq!(desk.desk().copied, ["again"]);
        assert_eq!(desk.desk().input.len(), 2);
        let is = |what: &str, buttons| desk.wait(what, |_| pads.states.lock().unwrap().iter().map(|s| s.map(|s| s.buttons)).eq([Some(buttons)]));
        is("the controller", SOUTH);

        let count = || {
            let d = desk.desk();
            (d.input.len(), d.copied.len())
        };

        // And takes it back: what is held is let go, and nothing more goes in or out.
        desk.desk().allows = Some(Allows::Nothing);
        desk.wait("letting go", |d| d.input.last() == Some(&InputEvent::ReleaseAll));
        is("the controller at rest", 0);
        all_messages(&mut v);
        desk.copy_text("copied when it was over");
        pushes(&mut v, 2);
        kept(&mut v);
        assert_eq!(count(), (3, 1));
        is("still at rest", 0);

        // Only to watch: as in a view-only session.
        desk.desk().allows = Some(Allows::ToWatch);
        for m in [key(true), finger(Phase::Down), state(SOUTH), text("no"), offer(3)] {
            v.send(m);
        }
        desk.desk().pictures.push(7000);
        messages_until(&mut v, |got| got.iter().any(|m| matches!(m, HostMsg::VideoFrame { .. })) && got.iter().any(|m| matches!(m, HostMsg::File(FileMsg::Answer { id: 3, status: 1, .. }))));
        assert_eq!(count(), (3, 1));
        is("a controller is control", 0);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_folders_and_copied_files_wait_for_it_too() {
        use crate::files::status::LATER;
        use crate::protocol::{FileMsg, CAP_FILES, CAP_FILE_CLIP, CAP_VIEWER_FILE_CLIP};
        let (dir, desk) = looks("gate");
        (desk.desk().allows, desk.desk().promises) = (Some(Allows::Nothing), true);
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP | CAP_VIEWER_FILE_CLIP);
        let answers = |v: &mut Viewer, asks: Vec<FolderMsg>| {
            let n = asks.len();
            asks.into_iter().for_each(|m| v.send(ClientMsg::Folder(m)));
            let answer = |m: &HostMsg| match m {
                HostMsg::Folder(FolderMsg::Listing { request, status, entries, .. }) => Some((*request, *status, entries.first().map_or(0, |e| e.id))),
                HostMsg::Folder(FolderMsg::Result { request, status, id, .. }) => Some((*request, *status, *id)),
                HostMsg::File(m @ (FileMsg::Offer { .. } | FileMsg::Chunk { .. })) => panic!("{m:?}"),
                _ => None,
            };
            let mut a: Vec<_> = messages_until(v, |got| got.iter().filter_map(answer).count() >= n).iter().filter_map(answer).collect();
            a.sort();
            a
        };
        let open = |request, folder| FolderMsg::Open { request, folder, flags: 0 };
        let new = |request, folder| FolderMsg::New { request, folder, name: "New".into() };
        let promised = || desk.desk().promised.as_ref().and_then(|p| p.current());
        let kept = |v: &mut Viewer, home| {
            v.send(ClientMsg::File(FileMsg::Clip { clip: 7, items: 1 }));
            let asks = vec![open(1, 0), FolderMsg::Get { request: 2, ids: vec![home] }, FolderMsg::Put { request: 3, folder: home, transfer: 5 }, new(4, home)];
            assert_eq!(answers(v, asks), [1, 2, 3, 4].map(|r| (r, LATER, 0)));
            assert!(promised().is_none() && !dir.join("home/New").exists());
        };
        kept(&mut v, 1);

        desk.desk().allows = Some(Allows::Everything);
        desk.wait("the desktop", |d| d.recovered == 1);
        v.send(ClientMsg::File(FileMsg::Clip { clip: 8, items: 1 }));
        let a = answers(&mut v, vec![open(1, 0)]);
        assert!(matches!(a[..], [(1, 0, id)] if id != 0) && promised().is_some(), "{a:?}");
        let home = a[0].2;

        // What was announced goes with it.
        for now in [Allows::ToWatch, Allows::Nothing] {
            desk.desk().allows = Some(now);
            desk.wait("nothing is announced any more", |d| d.promised.as_ref().and_then(|p| p.current()).is_none());
            all_messages(&mut v);
            kept(&mut v, home);
        }
        desk.desk().allows = Some(Allows::Everything);
        assert!(matches!(answers(&mut v, vec![new(9, home)])[..], [(9, 0, _)]) && dir.join("home/New").exists());
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_sound_and_no_transfer_goes_on_when_it_is_taken_back() {
        use crate::protocol::{FileMsg, CAP_FILES};
        let desk = Fake::default();
        let dir = std::env::temp_dir().join(format!("glide-session-back-{}", std::process::id()));
        (desk.desk().allows, desk.desk().downloads) = (Some(Allows::Everything), Some(dir.join("in")));
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_AUDIO_PCM | CAP_FILES);
        messages_until(&mut v, |got| got.iter().any(|m| matches!(m, HostMsg::AudioFrame { .. })));
        v.send(ClientMsg::File(FileMsg::Offer { id: 1, total_bytes: 9, files: vec![crate::protocol::FileEntry { path: "a".into(), size: 9, mtime_ms: 0 }] }));
        messages_until(&mut v, |got| got.iter().any(|m| matches!(m, HostMsg::File(FileMsg::Answer { id: 1, status: 0, .. }))));
        v.send(ClientMsg::File(FileMsg::Chunk { id: 1, index: 0, offset: 0, data: vec![1; 4] }));
        desk.desk().allows = Some(Allows::Nothing);
        messages_until(&mut v, |got| got.iter().any(|m| matches!(m, HostMsg::File(FileMsg::Cancel { id: 1, .. }))));
        v.send(ClientMsg::File(FileMsg::Chunk { id: 1, index: 0, offset: 4, data: vec![1; 5] }));
        all_messages(&mut v);
        assert!(!dir.join("in/a").exists());
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn controllers_only_where_they_were_negotiated_and_allowed() {
        use crate::cloud::Permissions;
        use crate::pads::{PadKind, PadMsg, PADS_IMPOSSIBLE};
        use crate::protocol::CAP_GAMEPADS;
        let view_only = || Some(grant(Permissions { control: false, ..Permissions::default() }));
        for (caps, there, grant, want) in [
            (0, true, None, None),
            (CAP_GAMEPADS, false, None, Some(PADS_IMPOSSIBLE)),
            (CAP_GAMEPADS, true, view_only(), None),
        ] {
            let desk = Fake::default();
            let pads = Arc::new(crate::host::pads::fake::Desk::default());
            desk.desk().pads = there.then(|| pads.clone());
            let mut v = Viewer::with(&desk, CAP_H264_420 | caps, grant, None);
            v.config();
            v.send(ClientMsg::Pad(PadMsg::Attach { pad: 0, kind: PadKind::Xbox, features: 0 }));
            assert_eq!(pad_message(&mut v), want.map(|status| PadMsg::Caps { status, max_pads: 0, features: 0 }));
            v.stop.store(true, Ordering::SeqCst);
            v.join();
            assert!(pads.states.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn leaving_releases_the_input() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        v.send(ClientMsg::Key { hid_usage: 0xE3, down: true });
        desk.wait("key press", |d| d.input == [InputEvent::Key { usage: 0xE3, down: true }]);
        assert!(!desk.desk().finished);
        v.s.shutdown(std::net::Shutdown::Both).unwrap();
        v.join();
        let d = desk.desk();
        assert!(d.finished && d.cursor_stopped);
    }

    /// A large message on a slow line isn't silence, although nothing of it can be used yet.
    #[test]
    fn only_a_viewer_that_sends_nothing_at_all_counts_as_silent() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        let large = ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some("x".repeat(1000)), ..Default::default() });
        let large = v.sealer.seal(&large.encode());
        let start = Instant::now();
        for part in large.chunks(large.len() / 10 + 1) {
            v.s.write_all(part).unwrap();
            thread::sleep(Duration::from_millis(300));
        }
        assert!(start.elapsed() > VIEWER_SILENT);
        assert_eq!(desk.desk().silent, 0);
        desk.wait("silence", |d| d.silent > 0);
        assert!(start.elapsed() > VIEWER_SILENT * 2, "too soon after the last bytes");
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    /// As a computer that is gone, against one that only pings and one whose large file arrives
    /// slowly and holds its pings off.
    #[test]
    fn only_a_viewer_that_is_gone_loses_its_session() {
        let desks: Vec<Fake> = (0..3).map(|_| Fake::default()).collect();
        let mut v: Vec<Viewer> = desks.iter().map(|d| Viewer::new(d, CAP_H264_420)).collect();
        // Their last bytes come after this.
        let start = Instant::now();
        for v in &mut v {
            v.config();
            v.send(ClientMsg::Ping { client_time_us: 0 });
        }
        let large = ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some("x".repeat(100_000)), ..Default::default() });
        let large = v[2].sealer.seal(&large.encode());
        let mut parts = large.chunks(100);
        while start.elapsed() < VIEWER_LOST + Duration::from_secs(2) {
            v[1].send(ClientMsg::Ping { client_time_us: 1 });
            v[2].s.write_all(parts.next().unwrap()).unwrap();
            thread::sleep(Duration::from_millis(500));
            assert!(start.elapsed() >= VIEWER_LOST || !desks[0].desk().finished, "ended after {:?}", start.elapsed());
        }
        assert!(desks[0].desk().finished, "the session of a viewer that is gone goes on");
        for i in [1, 2] {
            assert!(!desks[i].desk().finished, "viewer {i} was there");
            v[i].stop.store(true, Ordering::SeqCst);
        }
        v.into_iter().for_each(|mut v| v.join());
    }

    #[test]
    fn a_viewer_that_never_said_anything_is_silent_too() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        desk.wait("silence", |d| d.silent > 0);
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }

    #[test]
    fn a_panic_in_the_video_loop_takes_control_away() {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        v.send(ClientMsg::Key { hid_usage: 0xE3, down: true });
        desk.wait("key press", |d| !d.input.is_empty());
        desk.desk().broken = true;
        assert!(v.host.take().unwrap().join().is_err());
        assert!(v.stop.load(Ordering::SeqCst));
        let d = desk.desk();
        assert!(d.finished && d.cursor_stopped);
        // The desk, this test and nobody else: no receiver thread is left that could apply input.
        assert_eq!(Arc::strong_count(&desk.0), 1);
    }

    /// The real viewer: what it shows, and where the video comes from.
    #[derive(Debug, PartialEq)]
    enum Shown {
        Udp(bool),
        Config(u16),
        Frame { keyframe: bool, us: u64 },
    }

    #[test]
    fn the_meeting_point_is_handed_over_only_between_paired_computers() {
        use crate::away::{link::Link, settings};
        use crate::protocol::AwayServer;
        let dir = crate::cloud::store::temp_dir("session-handover");
        let path = dir.join(settings::FILE);
        let at = |h: &str| AwayServer::At(Link::parse(&format!("https://{h}/#{}", "A".repeat(26))).unwrap().to_string());
        let handover = settings::Handover { path: path.clone(), closed: false, paired: Arc::new(|k| *k == [3; 32]), tell: |_| {} };
        let desk = Fake::default();
        let mut v = Viewer::handing(&desk, CAP_H264_420, None, handover.clone());
        v.config();
        assert_eq!(v.recv(), HostMsg::AwayServer(AwayServer::None));
        v.send(ClientMsg::AwayServer(at("a.example")));
        let end = Instant::now() + Duration::from_secs(5);
        while settings::load(&path).unwrap().link().is_none() {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
        let now = settings::load(&path).unwrap();
        assert_eq!((now.link().map(|l| AwayServer::At(l.to_string())), now.from.as_deref(), now.unseen), (Some(at("a.example")), Some("test"), true));
        drop(v.s);
        v.host.take().unwrap().join().unwrap();
        // A managed session: nothing is said, nothing is taken.
        std::fs::remove_file(&path).unwrap();
        let grant = grant(crate::cloud::Permissions { control: true, clipboard: crate::cloud::Direction::Both, files: crate::cloud::Direction::Both, audio: false, security_keys: Default::default() });
        let mut v = Viewer::handing(&desk, CAP_H264_420, Some(grant), handover);
        v.config();
        assert!(matches!(v.recv(), HostMsg::VideoFrame { .. }));
        v.send(ClientMsg::AwayServer(at("a.example")));
        v.send(ClientMsg::Ping { client_time_us: 5 });
        while !matches!(v.recv(), HostMsg::Pong { client_time_us: 5, .. }) {}
        assert!(!path.exists());
        drop(v.s);
        v.host.take().unwrap().join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_meeting_point_waits_until_somebody_here_allows_everything() {
        use crate::away::{link::Link, settings};
        use crate::protocol::AwayServer;
        let dir = crate::cloud::store::temp_dir("session-handover-gate");
        let path = dir.join(settings::FILE);
        let offer = || ClientMsg::AwayServer(AwayServer::At(Link::parse(&format!("https://a.example/#{}", "A".repeat(26))).unwrap().to_string()));
        let handover = settings::Handover { path: path.clone(), closed: false, paired: Arc::new(|k| *k == [3; 32]), tell: |_| {} };
        let desk = Fake::default();
        desk.desk().allows = Some(Allows::Nothing);
        let mut v = Viewer::handing(&desk, CAP_H264_420, None, handover);
        let of_servers = |got: Vec<HostMsg>| got.into_iter().filter(|m| matches!(m, HostMsg::AwayServer(_))).collect::<Vec<_>>();
        let told = |v: &mut Viewer| of_servers(all_messages(v));
        for now in [Allows::Nothing, Allows::ToWatch] {
            desk.desk().allows = Some(now);
            v.send(offer());
            assert_eq!(told(&mut v), [], "{now:?}");
            assert!(!path.exists(), "{now:?}");
        }
        // Said then, and only once.
        desk.desk().allows = Some(Allows::Everything);
        desk.wait("the desktop", |d| d.recovered == 1);
        let got = messages_until(&mut v, |got| got.iter().any(|m| matches!(m, HostMsg::AwayServer(_))));
        assert_eq!(of_servers(got), [HostMsg::AwayServer(AwayServer::None)]);
        // What came too early didn't count as the first offer.
        v.send(offer());
        for now in [Allows::Nothing, Allows::Everything] {
            assert_eq!(told(&mut v), []);
            desk.desk().allows = Some(now);
        }
        assert_eq!(told(&mut v), []);
        assert!(settings::load(&path).unwrap().link().is_some());
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_video_moves_to_udp_and_back() {
        use crate::net::{Connection, NetEvent};
        use crate::udp::wire::Control;
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420 | crate::protocol::CAP_UDP_VIDEO);
        let random = || crate::identity::Identity::generate().public();
        let (sealer, opener) = (std::mem::replace(&mut v.sealer, Sealer::new(&random())), std::mem::replace(&mut v.opener, Opener::new(&random())));
        let mut c = Connection::after_handshake(v.s.try_clone().unwrap(), sealer, opener);
        let (tx, rx) = mpsc::channel();
        let receiver = c.spawn_receiver(move |e| {
            let _ = tx.send(match e {
                NetEvent::VideoPath(on) => Shown::Udp(on),
                NetEvent::Msg(HostMsg::VideoConfig(c)) => Shown::Config(c.width),
                NetEvent::Msg(HostMsg::VideoFrame { flags, capture_time_us: us, .. }) => Shown::Frame { keyframe: flags & FRAME_FLAG_KEYFRAME != 0, us },
                _ => return,
            });
        });
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // It starts on TCP.
        while next() != Shown::Udp(true) {}
        let Shown::Frame { keyframe: true, .. } = next() else { panic!("a path starts with a keyframe") };
        let show = |us: u64| {
            desk.desk().pictures.push(us);
            loop {
                match next() {
                    Shown::Frame { us: u, keyframe } if u == us => return keyframe,
                    Shown::Frame { .. } => {}
                    e => panic!("{e:?}"),
                }
            }
        };
        for us in 5000..5020 {
            assert!(!show(us));
        }
        // Another size: its configuration comes first, then a keyframe.
        c.sender.send(&ClientMsg::ViewSize { view_w: 1280, view_h: 720 }).unwrap();
        while next() != Shown::Config(1280) {}
        assert!(matches!(next(), Shown::Frame { keyframe: true, .. }));
        assert!(!show(6000));
        // The viewer gives the path up.
        c.sender.send_plaintext(&Control::Close { epoch: 2, reason: 2 }.encode()).unwrap();
        while next() != Shown::Udp(false) {}
        while next() != Shown::Config(1280) {}
        assert!(matches!(next(), Shown::Frame { keyframe: true, .. }));
        assert!(!show(7000));
        c.sender.shutdown();
        v.join();
        receiver.join().unwrap();
    }

    /// Reports that half of it is lost until the encoder's bitrate falls. Returns all bitrates.
    fn congested(live: bool) -> Vec<u32> {
        use crate::udp::{crypto, wire::*};
        let desk = Fake::default();
        desk.desk().live_bitrate = live;
        let mut v = Viewer::new(&desk, CAP_H264_420 | crate::protocol::CAP_UDP_VIDEO);
        let raw = |v: &mut Viewer, t: u8| loop {
            let m = v.opener.read_record(&mut v.s, &mut Vec::new()).unwrap().to_vec();
            if m[0] == t {
                return Control::decode(&m).unwrap();
            }
        };
        let Control::Offer(o) = raw(&mut v, OFFER) else { panic!() };
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        udp.connect(("127.0.0.1", o.port)).unwrap();
        let answer = v.sealer.seal(&Control::Answer(udp.local_addr().unwrap().port()).encode());
        v.s.write_all(&answer).unwrap();
        // The rest of what comes on TCP isn't looked at.
        let mut tcp = v.s.try_clone().unwrap();
        thread::spawn(move || std::io::copy(&mut tcp, &mut std::io::sink()));
        let (host, me) = (crypto::Key::new(&o.h2c, o.conn_id), crypto::Key::new(&o.c2h, o.conn_id));
        let (mut replay, mut seq, mut packets, mut us) = (crypto::Replay::default(), 0, 0, 10_000);
        let mut say = |p: Payload| {
            udp.send(&me.seal(seq, &p.encode())).unwrap();
            seq += 1;
        };
        let start = Instant::now();
        let mut buf = [0; 1453];
        loop {
            let all: Vec<u32> = {
                let d = desk.desk();
                if live { d.bitrates.clone() } else { d.configured.iter().map(|p| p.kbps).collect() }
            };
            if all.last().zip(all.iter().max()).is_some_and(|(last, most)| *last < most / 4 * 3) {
                v.stop.store(true, Ordering::SeqCst);
                v.join();
                return all;
            }
            assert!(start.elapsed() < Duration::from_secs(12), "the bitrate never fell");
            us += 1;
            desk.desk().pictures.push(us);
            let Ok(n) = udp.recv(&mut buf) else { continue };
            packets += 1;
            let mut next = None;
            match Payload::decode(host.open(&mut buf[..n], &mut replay).unwrap(), 1151, true).unwrap() {
                Payload::Probe { ack: false, id, sent } => say(Payload::Probe { ack: true, id, sent }),
                Payload::Fragment(f) => next = Some((f.epoch, f.seq + 1)),
                _ => {}
            }
            if let Some((epoch, next)) = next {
                say(Payload::Feedback(Feedback { epoch, next, highest: replay.highest, packets: packets / 2, bytes: packets * 600, delay: 0, resync_after: u32::MAX, nacks: vec![] }));
            }
        }
    }

    #[test]
    fn the_encoder_follows_the_udp_path_s_bitrate() {
        congested(true);
        // One that can't is built again, once the difference is worth it.
        congested(false);
    }

    /// PROTOCOL.md §3.11: who updates this Glide, a viewer's request, and what comes back.
    #[test]
    fn a_viewer_asks_for_an_update() {
        use crate::protocol::{UpdateStep, Updates};
        use crate::update::memory::{Memory, News};
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let (who, there) = (Arc::new(Mutex::new(Updates::Itself)), Arc::new(AtomicBool::new(true)));
        let updates = {
            let (asked, who, there) = (asked.clone(), who.clone(), there.clone());
            let news = News { version: "9.9.9".into(), by: Some("test".into()), by_key: Some(crate::util::hex(&[3; 32])), at: crate::update::now(), why: Some("it didn't start".into()), ..Default::default() };
            Arc::new(HostUpdates::new(
                move || *who.lock().unwrap(),
                move |by, key| {
                    assert_eq!(key, crate::util::hex(&[3; 32]));
                    asked.lock().unwrap().push(by.into());
                    there.load(Ordering::SeqCst)
                },
                move || Memory { news: Some(news.clone()), ..Default::default() },
            ))
        };
        let desk = Fake::default();
        desk.desk().updates = Some(updates.clone());
        let next = |v: &mut Viewer| loop {
            if let m @ (HostMsg::HostApp { .. } | HostMsg::UpdateState { .. }) = v.recv() {
                return m;
            }
        };
        let state = |step, percent, version: &str| HostMsg::UpdateState { step, percent, version: version.into() };

        let mut v = Viewer::new(&desk, CAP_H264_420);
        assert_eq!(next(&mut v), HostMsg::HostApp { updates: Updates::Itself, version: crate::version::VERSION.into() });
        assert_eq!(next(&mut v), state(UpdateStep::WentBack, 0, "9.9.9"), "its last try failed");
        updates.tell(UpdateStep::Looking, 0, ""); // nobody asked: not told
        v.send(ClientMsg::UpdateHost);
        while asked.lock().unwrap().is_empty() {
            thread::sleep(Duration::from_millis(5));
        }
        updates.tell(UpdateStep::Downloading, 40, "1.2.0");
        assert_eq!(next(&mut v), state(UpdateStep::Downloading, 40, "1.2.0"));
        assert_eq!(*asked.lock().unwrap(), ["test"]);
        // Not updated from here, or nobody there who could.
        *who.lock().unwrap() = Updates::NotFromViewers;
        v.send(ClientMsg::UpdateHost);
        assert_eq!(next(&mut v), state(UpdateStep::Refused, 0, ""));
        assert_eq!(asked.lock().unwrap().len(), 1);
        *who.lock().unwrap() = Updates::Itself;
        there.store(false, Ordering::SeqCst);
        v.send(ClientMsg::UpdateHost);
        assert_eq!(next(&mut v), state(UpdateStep::OtherEnd, 0, ""));
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        updates.tell(UpdateStep::Looking, 0, ""); // that session is over
        assert!(!updates.hold());
        // Somebody else has connected since: an update must not end that session. Its name proves
        // nothing: it also isn't told about the other one's update.
        let link = crate::host::clipboard::tests::Peer::link();
        updates.joined(77, "test", &crate::handshake::random32(), &link.0, None);
        assert!(updates.hold());
        updates.left(77);
        updates.joined(78, "renamed", &[3; 32], &link.0, None);
        assert!(!updates.hold());
        updates.left(78);

        // The next session isn't told about the old failure again.
        there.store(true, Ordering::SeqCst);
        let mut v = Viewer::new(&desk, CAP_H264_420);
        assert!(matches!(next(&mut v), HostMsg::HostApp { .. }));
        v.send(ClientMsg::UpdateHost);
        while asked.lock().unwrap().len() < 3 {
            thread::sleep(Duration::from_millis(5));
        }
        updates.tell(UpdateStep::Restarting, 100, "1.2.0");
        assert_eq!(next(&mut v), state(UpdateStep::Restarting, 100, "1.2.0"));
        v.stop.store(true, Ordering::SeqCst);
        v.join();
    }
}

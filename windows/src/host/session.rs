//! One streaming session, without anything platform-specific: ServerHello, then the receiver
//! thread (input, Ping → Pong, ViewSize / RequestKeyframe / SetMode → video), the video sender
//! (encrypts and writes VideoConfig / VideoFrame in order), the platform's cursor task, and the
//! video loop on this thread. The platform supplies the picture, the encoder, the input and the
//! cursor through [`Platform`]: `host::win::session` and `host::linux`.
//!
//! - Frames are only encoded when the screen changed (or a keyframe was requested / a new
//!   configuration started), at most `max_fps` per second, paced from each frame's scheduled time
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
//! - Where the platform can, the display gets the mode that suits the viewer's screen (`fit`, §3.3),
//!   before its capture starts.
//! - What the screen shows (a prompt or lock screen the viewer can't use) is checked every
//!   `SCREEN_EVERY` and told to the viewer (PROTOCOL.md §3.7).

use super::audio::{AudioOut, AudioSwitch};
use super::auth::Authed;
use super::clipboard::{ClipOptions, ClipSwitch, ClipSync};
use super::displays::SessionDisplays;
use super::files::{Ending, FileDesk, FileOptions, SessionFiles, SessionInfo};
use super::fit::keeper::{note_remote_input, Keeper};
use super::fit::task::{FitTask, Step};
use super::fit::ViewerScreen;
use super::gate::{Allows, Gate};
use super::input::PxRect;
use super::log;
use super::pads::{PadDesk, SessionPads};
use super::screen::{Screen, ScreenState};
use super::stream::{dispatch_permitted, sender, Action, InputEvent, RecordReader};
use super::udp::{FromViewer, SessionUdp, Todo, UdpOptions};
use super::video::{choose_codec, default_bitrate_kbps, encode_size, next_frame_due, video_config};
use super::video_log::{why, VideoLog};
use crate::cloud::audit::AuditQueue;
use crate::net::{Closed, Sender};
use crate::protocol::{ClipboardData, ClipboardPrivacy, Codec, HostMsg, HostType, MacDisplay, VideoConfig, CAP_AUDIO_PCM, CAP_CLIPBOARD, CAP_CLIPBOARD_PRIVACY, CAP_CLIPBOARD_SWITCH, CAP_POINTER_INPUT, FRAME_FLAG_KEYFRAME, PROTOCOL_VERSION};
use crate::util::now_us;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub struct SessionOpts {
    pub host_name: String,
    /// Fixed bitrate (kbps) from the command line; None = automatic.
    pub bitrate_kbps: Option<u32>,
    pub clipboard: ClipOptions,
    /// Send what this computer plays.
    pub audio: bool,
    pub files: FileOptions,
    pub udp: UdpOptions,
    /// Present the viewer's game controllers.
    pub pads: bool,
    /// Fits the display to the viewer; None = this computer can't.
    pub fit: Option<Arc<Keeper>>,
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
}

/// One access unit, Annex-B, parameter sets in front of every keyframe.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    /// Capture time of its picture and keyframe request generation, as given to `encode`.
    pub capture_us: u64,
    pub request_gen: u64,
}

/// Why a pipeline can't go on as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Capture is gone: build a new pipeline.
    Lost(String),
    /// The display has another size or place: build a new pipeline.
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
    /// Encodes the latest picture; what came out (perhaps of earlier ones) is added to `out`, also
    /// when it fails after that. Returns when it started; None = the encoder is still busy, try again.
    fn encode(&mut self, keyframe: bool, capture_us: u64, request_gen: u64, out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault>;
    /// Nothing to encode now: collects what the encoder finished late, as `encode` does.
    fn idle(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), Fault>;
}

/// The viewer's input, applied to this computer.
pub trait InputSink: Send {
    fn handle(&mut self, ev: &InputEvent);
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
    /// The desktop is back after a screen that refuses input.
    fn recover(&mut self) {}
    /// Asked every `SCREEN_EVERY`: repeats releases that didn't get through, if there are any.
    fn retry_due(&mut self) {}
    /// Nothing has come from the viewer for `VIEWER_SILENT`; asked again and again while that lasts.
    /// Releases the keys that would go on typing or acting (`Held::typing`).
    fn viewer_silent(&mut self) {}
    /// The session is over: releases everything the viewer held.
    fn finish(&mut self);
}

/// The running cursor task: sends CursorPos and CursorShape by itself. Dropping it ends the task
/// and waits for it.
pub trait CursorTask {
    fn set_output(&self, out: &OutputInfo);
    /// Encoded / native pixels, at most 1.
    fn set_scale(&self, scale: f32);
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

pub trait Platform {
    type Pipeline: Pipeline;
    type Input: InputSink + 'static;
    type Cursor: CursorTask;
    type Clipboard: ClipboardTask + 'static;
    /// Captures what this computer plays into an `AudioOut`. Dropping it ends that.
    type Sound;
    fn hevc_available(&self) -> bool;
    /// The displays the viewer can choose from, in any order, with ids that stay the same while a
    /// display is connected. None = no choice here. Asked every `DISPLAYS_EVERY` on the video
    /// thread, so it has to be quick when nothing changed.
    fn displays(&self) -> Option<Vec<MacDisplay>> {
        None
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
    /// Whether this computer is locked, for its clipboard.
    fn lock(&self) -> crate::lock::Ask;
    /// Captures `display` (an id from `displays`), or the main one if that is None or gone.
    fn pipeline(&self, display: Option<u32>) -> Result<Self::Pipeline, String>;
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
    /// As `clipboard`, for sound.
    fn sound(&self, out: AudioOut) -> Result<Option<Self::Sound>, String>;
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
/// A display the viewer picked is given up after this many failed starts of its capture.
const SWITCH_TRIES: u32 = 4;
/// Capture that couldn't start is tried again after this long, or as soon as the desktop is back.
const CAPTURE_RETRY: Duration = Duration::from_millis(500);
/// A bitrate for the UDP path that needs a new encoder waits until the last one is this old, and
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
    /// Why reading from the viewer ended.
    end: Mutex<Option<Closed>>,
}

/// SelectDisplay or UDP path messages waiting for the video loop; a viewer sending more is flooding.
const MAX_WAITING: usize = 16;

impl Control {
    fn request_keyframe(&self) {
        self.keyframe_req.fetch_add(1, Ordering::SeqCst);
    }
}

/// The sender thread for video messages: writes them in order, off the video loop.
struct VideoOut {
    q: Option<mpsc::Sender<Vec<u8>>>,
    queued: Arc<AtomicUsize>,
    thread: Option<thread::JoinHandle<()>>,
}

impl VideoOut {
    fn start(tx: Sender) -> VideoOut {
        let (q, rx) = mpsc::channel::<Vec<u8>>();
        let queued = Arc::new(AtomicUsize::new(0));
        let n = queued.clone();
        let thread = thread::spawn(move || {
            for pt in rx {
                let r = tx.send_plaintext(&pt);
                n.fetch_sub(1, Ordering::SeqCst);
                if r.is_err() && tx.is_closed() {
                    break; // the write failed: the connection is shut down, the loop sees it
                }
            }
        });
        VideoOut { q: Some(q), queued, thread: Some(thread) }
    }

    /// Queues an encoded message. False = the sender thread is gone (connection closed).
    fn send(&self, pt: Vec<u8>) -> bool {
        let Some(q) = &self.q else { return false };
        self.queued.fetch_add(1, Ordering::SeqCst);
        if q.send(pt).is_err() {
            self.queued.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        true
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
    let Authed { stream, sealer, opener, hello, conn_id: id, viewer_name, grant, audit, .. } = a;
    let perms = grant.as_ref().map(|g| g.permissions);
    // Managed session: records what was transferred.
    let audit = audit.zip(grant.map(|g| g.session_id));
    let tx = match sender(&stream, sealer) {
        Ok(t) => t,
        Err(e) => return log(&format!("session {id}: {e}")),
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
    let (ew, eh) = encode_size(nw, nh, view_w, codec);
    let cfg = video_config(ew, eh, codec, out.scale);
    let hello_msg = HostMsg::ServerHello { version: PROTOCOL_VERSION, host_name: opts.host_name.clone(), config: cfg };
    if let Err(e) = tx.send_plaintext(&hello_msg.encode()) {
        return log(&format!("session {id}: ServerHello failed: {e}"));
    }
    let _ = tx.send_plaintext(&HostMsg::HostType(P::TYPE).encode());
    log(&format!(
        "session {id}: streaming to “{viewer_name}”: {} {ew}x{eh} (display {nw}x{nh}, scale {}), up to {fps} fps",
        codec.name(),
        out.scale
    ));
    let info = SessionInfo { id, viewer: viewer_name, caps: hello.codec_caps, perms, audit: audit.clone() };
    let files = platform.files().and_then(|desk| SessionFiles::start(desk, &opts.files, opts.clipboard, &tx, info));
    let _files = Ending(files.clone());
    let clipboard = opts.clipboard.enabled.then(|| start_clipboard(platform, id, &tx, hello.codec_caps, perms, audit, opts.clipboard, files.as_ref())).flatten();
    let (clipboard, clip_switch) = clipboard.unzip();
    if let Some(f) = &files {
        f.begin(false); // unless clipboard sync did
    }
    let sound_switch = Arc::new(AudioSwitch::default());
    let _sound = start_sound(platform, id, &tx, hello.codec_caps, perms, opts.audio, &sound_switch);
    let read_half = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => return log(&format!("session {id}: {e}")),
    };
    let control = Arc::new(Control {
        view_w: Mutex::new(view_w),
        view_due: Mutex::new(None),
        view_seen: AtomicBool::new(false),
        keyframe_req: AtomicU64::new(1),
        reconfig: AtomicBool::new(false),
        bitrate: AtomicU32::new(opts.bitrate_kbps.unwrap_or(0)),
        fps: AtomicU32::new(fps),
        select: Mutex::default(),
        display_pref: Mutex::default(),
        viewer_screen: Mutex::default(),
        udp: Mutex::default(),
        // Before the first message is read, in case the PC is locked now.
        no_input: AtomicBool::new(gate.allows() != Allows::Everything || !ScreenState::new(platform.lock_usable()).usable(platform.screen())),
        end: Mutex::default(),
    });
    let input = platform.input(&out);
    let allowed = perms.map_or(hello.codec_caps, |p| p.filter_caps(hello.codec_caps));
    let input_caps = input.caps() | if allowed & CAP_POINTER_INPUT != 0 { input.pointer_caps() } else { 0 };
    if hello.codec_caps & crate::protocol::CAP_INPUT_EXT != 0 && input_caps != 0 {
        if let Err(e) = tx.send_plaintext(&HostMsg::InputCaps { flags: input_caps }.encode()) {
            return log(&format!("session {id}: InputCaps failed: {e}"));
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

    let mut v = Video::<P> {
        id,
        out: VideoOut::start(tx.clone()),
        control: control.clone(),
        sent: cfg,
        codec,
        frame_id: 0,
        pipe: None,
        params: None,
        has_frame: false,
        dirty: false,
        frame_us: 0,
        next_due: Instant::now(),
        last_error: None,
        keyframe_acked: 0,
        screen: ScreenState::new(platform.lock_usable()),
        screen_checked: None,
        allows: gate.allows(),
        gate: gate.clone(),
        files: files.clone(),
        tell_screen: hello.codec_caps & crate::protocol::CAP_HOST_STATE != 0,
        capture_retry: None,
        displays: platform.displays().map(|d| SessionDisplays::new(hello.codec_caps & crate::protocol::CAP_DISPLAYS != 0, d)),
        displays_checked: None,
        announce: None,
        switch_failures: 0,
        pads: pads.clone(),
        // Whoever may only watch changes nothing here.
        fit: opts.fit.as_ref().filter(|_| perms.is_none_or(|p| p.control)).map(|k| FitTask::start(k, id, super::video::clamp_view(hello.view_w, hello.view_h))),
        info_sent: None,
        udp: SessionUdp::new(id, &stream, hello.codec_caps & crate::protocol::CAP_UDP_VIDEO != 0, perms.is_none(), opts.udp),
        await_keyframe: false,
        full_kbps: 0,
        path_kbps: None,
        built: Instant::now(),
        encoder_failed: None,
        picks: 0,
        stats: VideoLog::new(now_us()),
    };
    let receiver = {
        let (tx, stop, input) = (tx.clone(), stop.clone(), input.clone());
        thread::spawn(move || receive(id, read_half, opener, tx, stop, control, gate, input, clipboard, clip_switch.flatten(), sound_switch, files, pads, perms))
    };
    // Last, so that it is dropped first: before the pipeline, the video sender and the cursor.
    let teardown = Teardown { stop: stop.clone(), tx: tx.clone(), receiver: Some(receiver), input: input.clone() };
    while !stop.load(Ordering::SeqCst) && !tx.is_closed() {
        v.step(platform, &input, &cursor);
    }
    drop(teardown);
    // Read by the receiver, or else what broke the sending; `Local` if neither.
    let end = v.control.end.lock().unwrap().take().unwrap_or_else(|| tx.closed());
    log(&format!("session {id}: {}", v.stats.total(now_us(), &v.sent_video())));
    log(&format!("session {id}: ended: {}", why(&end, perms.is_some())));
}

/// None = the viewer or the managed session has no clipboard sync, or the desktop can't.
fn start_clipboard<P: Platform>(platform: &P, id: u64, tx: &Sender, caps: u32, perms: Option<crate::cloud::Permissions>, audit: Option<(Arc<AuditQueue>, String)>, o: ClipOptions, files: Option<&Arc<SessionFiles>>) -> Option<(P::Clipboard, Option<Arc<ClipSwitch>>)> {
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
    platform.clipboard(sync).map_err(|e| log(&format!("session {id}: no clipboard sync: {e}"))).ok().flatten().map(|c| (c, switch))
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
    input: Arc<Mutex<I>>,
    clipboard: Option<C>,
    clip_switch: Option<Arc<ClipSwitch>>,
    sound: Arc<AudioSwitch>,
    files: Option<Arc<SessionFiles>>,
    pads: Option<Arc<SessionPads>>,
    perms: Option<crate::cloud::Permissions>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut r = &stream;
    let mut reader = RecordReader::default();
    let mut ignored: HashSet<&'static str> = HashSet::new();
    let mut dropped = 0u32;
    // Logged only when they change (a resizing viewer sends many).
    let mut last_view = None;
    let mut last_mode = None;
    while !stop.load(Ordering::SeqCst) {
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
        let action = dispatch_permitted(&pt, perms.as_ref());
        if action.as_ref().is_ok_and(|a| !gate.lets_in(&pt, a)) {
            if let (Ok(Action::File(m)), Some(f)) = (&action, &files) {
                f.refuse(m);
            }
            if ignored.insert("gate") {
                log(&format!("session {id}: what the viewer sends has no effect until somebody at this computer allows it"));
            }
            continue;
        }
        match action {
            Ok(Action::Input(ev)) => {
                if let (InputEvent::ReleaseAll, Some(p)) = (&ev, &pads) {
                    p.release_all();
                }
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
                *control.view_w.lock().unwrap() = Some(w);
                if control.view_seen.swap(true, Ordering::SeqCst) {
                    // Resizing: rebuild once the size settles.
                    *control.view_due.lock().unwrap() = Some(Instant::now() + VIEW_DEBOUNCE);
                } else {
                    control.reconfig.store(true, Ordering::SeqCst);
                }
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
                if clip_switch.as_ref().is_some_and(|s| s.set(on)) {
                    if let Some(f) = &files {
                        f.switch(on);
                    }
                    if let Some(c) = &clipboard {
                        c.switched();
                    }
                    log(&format!("session {id}: the viewer turned clipboard sync {}", if on { "on" } else { "off" }));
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
            Ok(Action::AudioEnable(on)) => {
                log(&format!("session {id}: viewer {} sound", if on { "turned on" } else { "muted" }));
                sound.set(on);
            }
            Ok(Action::RequestKeyframe) => control.request_keyframe(),
            Ok(Action::SelectDisplay(display)) => {
                let mut q = control.select.lock().unwrap();
                if q.len() < MAX_WAITING {
                    q.push(display);
                }
            }
            Ok(Action::DisplayPreference(p)) => *control.display_pref.lock().unwrap() = Some(p),
            Ok(Action::Udp(m)) => {
                let mut q = control.udp.lock().unwrap();
                if q.len() < MAX_WAITING {
                    q.push(m);
                }
            }
            Ok(Action::SetMode { mode, bitrate_kbps, max_fps }) => {
                if last_mode.replace((mode, bitrate_kbps, max_fps)) != Some((mode, bitrate_kbps, max_fps)) {
                    log(&format!("session {id}: SetMode mode {mode} (fast only), bitrate {bitrate_kbps} kbps, fps {max_fps}"));
                }
                control.bitrate.store(if bitrate_kbps == 0 { 0 } else { bitrate_kbps.clamp(1_000, 200_000) }, Ordering::SeqCst);
                if max_fps > 0 {
                    control.fps.store(clamp_fps(max_fps), Ordering::SeqCst);
                }
                control.reconfig.store(true, Ordering::SeqCst);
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
    stop.store(true, Ordering::SeqCst);
}

struct Video<P: Platform> {
    id: u64,
    out: VideoOut,
    control: Arc<Control>,
    /// The configuration the viewer was last told (ServerHello / VideoConfig).
    sent: VideoConfig,
    codec: Codec,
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
    files: Option<Arc<SessionFiles>>,
    screen_checked: Option<Instant>,
    /// The viewer understands `HostState`.
    tell_screen: bool,
    /// Capture couldn't start: don't try again before this.
    capture_retry: Option<Instant>,
    /// None = this platform offers no choice.
    displays: Option<SessionDisplays>,
    displays_checked: Option<Instant>,
    /// Capture (re)started on this display and the viewer wasn't told yet.
    announce: Option<u32>,
    /// Failed starts since the viewer picked a display.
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
    /// Logs `e` once until a different error (or success) happens.
    fn error(&mut self, e: String) {
        if self.last_error.as_deref() != Some(&e) {
            log(&format!("session {}: {e}", self.id));
            self.last_error = Some(e);
        }
    }

    /// Size and codec, as the viewer was last told.
    fn sent_video(&self) -> String {
        format!("{}x{} {}", self.sent.width, self.sent.height, self.sent.codec.name())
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
                if again && self.codec == Codec::Hevc {
                    log(&format!("session {}: the HEVC encoder keeps failing; using H.264", self.id));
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
        let now = Instant::now();
        let (allowed, allows) = (self.allows, self.gate.allows());
        if allows == allowed && self.screen_checked.is_some_and(|t| now.duration_since(t) < SCREEN_EVERY) {
            return;
        }
        self.screen_checked = Some(now);
        self.allows = allows;
        if allows != allowed {
            log(&format!("session {}: allowed at this computer: {}", self.id, allows.describe()));
        }
        if let (true, Some(f)) = (allows != Allows::Everything && allowed == Allows::Everything, &self.files) {
            f.cancel();
        }
        // The viewer's input goes to that screen.
        let takes = |s, a| a == Allows::Everything && self.screen.usable(s);
        let (before, shows) = (self.screen.seen(), platform.screen());
        let (took, takes) = (takes(before, allowed), takes(shows, allows));
        let msg = self.screen.observe(shows, now);
        if shows != before {
            log(&format!("session {}: this PC shows {}", self.id, shows.describe()));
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
        // What was in the way (an elevated window) may be gone without any input from the viewer.
        input.lock().unwrap_or_else(|e| e.into_inner()).retry_due();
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
        let fresh = self.pipe.is_some() && self.displays_checked.is_some_and(|t| now.duration_since(t) < DISPLAYS_EVERY);
        if fresh && picked.is_empty() {
            return;
        }
        let mut msgs = vec![];
        if let Some(list) = platform.displays() {
            msgs = d.refresh(list);
        }
        self.displays_checked = Some(now);
        for id in picked {
            self.picks += 1;
            if self.picks <= 20 || self.picks.is_power_of_two() {
                log(&format!("session {}: the viewer picked display {id}", self.id));
            }
            msgs.extend(d.select(id));
            self.switch_failures = 0;
            self.capture_retry = None;
        }
        let switch = d.needs_switch() && self.pipe.is_some();
        self.send_all(msgs);
        if switch {
            self.drop_pipe();
        }
    }

    /// Capture of a display the viewer picked didn't start. On a prompt or the lock screen no
    /// capture does, so that doesn't count.
    fn switch_failed(&mut self) {
        let Some(d) = self.displays.as_mut().filter(|d| d.switching()) else { return };
        if self.screen.seen() != Screen::Desktop {
            return;
        }
        self.switch_failures += 1;
        if self.switch_failures >= SWITCH_TRIES {
            log(&format!("session {}: the picked display can't be captured; going back", self.id));
            d.give_up();
        }
    }

    /// Fits the display to the viewer if something new asks for it, with the capture ended. Never
    /// waits for the desktop. False = no capture now.
    fn check_fit(&mut self, platform: &P) -> bool {
        let Some(fit) = &mut self.fit else { return true };
        if let Some(p) = self.control.display_pref.lock().unwrap().take() {
            log(&format!("session {}: the viewer chose display mode {p}", self.id));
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
        if self.udp.on() { self.udp.backed_up() } else { self.out.busy() }
    }

    fn need_keyframe(&mut self) {
        self.await_keyframe = true;
        self.control.request_keyframe();
    }

    fn full_bps(&self) -> u64 {
        u64::from(self.full_kbps) * 1000
    }

    fn check_udp(&mut self) {
        let from_viewer = std::mem::take(&mut *self.control.udp.lock().unwrap());
        for t in self.udp.step(from_viewer) {
            match t {
                Todo::Tell(m) => {
                    self.out.send(m);
                }
                Todo::Down(m) => {
                    self.out.send(m);
                    self.out.send(HostMsg::VideoConfig(self.sent).encode());
                    self.need_keyframe();
                    self.set_bitrate(self.full_kbps);
                }
                Todo::Bitrate(bps) => self.set_bitrate((bps / 1000) as u32),
                // Unless one was made in the meantime.
                Todo::Keyframe if self.udp.keyframe_unsent() => {}
                Todo::Keyframe => self.need_keyframe(),
            }
        }
        // Not before there is a picture to send: only then is the bitrate known.
        if self.udp.ready() && self.params.is_some() {
            if let Some(m) = self.udp.begin(self.full_bps()) {
                self.out.send(HostMsg::VideoConfig(self.sent).encode());
                self.out.send(m);
                self.need_keyframe();
            }
        }
        if let Some(p) = self.params {
            let want = self.path_kbps.unwrap_or(self.full_kbps);
            if want.abs_diff(p.kbps) > p.kbps / 4 && self.built.elapsed() >= BITRATE_REBUILD {
                self.control.reconfig.store(true, Ordering::SeqCst);
            }
        }
    }

    fn set_bitrate(&mut self, kbps: u32) {
        if self.pipe.as_mut().is_some_and(|p| p.set_bitrate(kbps)) {
            self.path_kbps = None;
        } else {
            self.path_kbps = Some(kbps).filter(|k| *k < self.full_kbps);
        }
    }

    fn step(&mut self, platform: &P, input: &Mutex<P::Input>, cursor: &P::Cursor) {
        let now = now_us();
        if self.stats.due(now) {
            let video = self.sent_video();
            log(&format!("session {}: {}", self.id, self.stats.period(now, &video)));
        }
        self.check_screen(platform, input);
        self.check_displays(platform);
        self.check_udp();
        if !self.check_fit(platform) {
            thread::sleep(Duration::from_millis(5));
            return;
        }
        if self.pipe.is_none() {
            if self.capture_retry.is_some_and(|t| Instant::now() < t) {
                thread::sleep(Duration::from_millis(50));
                return;
            }
            match platform.pipeline(self.displays.as_ref().and_then(|d| d.target())) {
                Ok(p) => {
                    self.announce = p.display();
                    let o = p.output();
                    log(&format!(
                        "session {}: capturing {} ({}x{} at {},{}, scale {})",
                        self.id,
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
                thread::sleep(SETUP_RETRY);
                return;
            }
        }
        if !self.await_keyframe && self.udp.keyframe_unsent() {
            // It answers every request made so far.
            self.keyframe_acked = self.control.keyframe_req.load(Ordering::SeqCst);
        }
        let fps = self.control.fps.load(Ordering::SeqCst).max(1);
        let period = Duration::from_micros(1_000_000 / fps as u64);
        let want = self.has_frame && (self.dirty || self.control.keyframe_req.load(Ordering::SeqCst) > self.keyframe_acked);
        let timeout = match (want, self.busy()) {
            // Due now: don't wait for another picture, just collect any.
            (true, false) => self.next_due.saturating_duration_since(Instant::now()).min(Duration::from_millis(50)),
            (true, true) => Duration::from_millis(4), // the sender is behind: check again soon
            _ => Duration::from_millis(50),
        };
        let Some(p) = self.pipe.as_mut() else { return };
        match p.acquire(timeout) {
            Ok(Some(us)) => {
                let merged = p.merged();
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
        if !(self.has_frame && (self.dirty || keyframe) && Instant::now() >= self.next_due && !busy) {
            // Nothing to encode now: still collect a frame the encoder finished late, or the viewer
            // would keep the previous picture until the screen changes again.
            let r = p.idle(&mut frames);
            self.send_frames(frames);
            if let Err(f) = r {
                self.fault(f);
            }
            return;
        }
        let r = p.encode(keyframe, self.frame_us, keyframe_req, &mut frames);
        if let Ok(Some(start)) = r {
            self.dirty = false;
            self.next_due = next_frame_due(self.next_due, start, period);
        }
        // Not started: busy with an earlier picture, this one is encoded on a later step.
        self.send_frames(frames);
        if let Err(f) = r {
            self.fault(f);
        }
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
                flags: if f.keyframe { FRAME_FLAG_KEYFRAME } else { 0 },
                rects: None,
                data: f.data,
            };
            if self.udp.on() {
                self.udp.send(m.encode(), f.keyframe);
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
        let Some(p) = self.pipe.as_mut() else { return Ok(()) };
        let o = p.output();
        let nw = o.rect.width() as u32;
        let bitrate = self.control.bitrate.load(Ordering::SeqCst);
        let size = |codec| encode_size(nw, o.rect.height() as u32, view_w, codec);
        let full = |codec| if bitrate == 0 { default_bitrate_kbps(size(codec).0, size(codec).1, fps, codec) } else { bitrate };
        let limit = self.path_kbps.filter(|_| self.udp.on()).unwrap_or(u32::MAX);
        let params = |codec| EncodeParams { width: size(codec).0, height: size(codec).1, codec, kbps: full(codec).min(limit), fps };
        if self.params == Some(params(self.codec)) {
            return Ok(());
        }
        self.params = None;
        let used = match p.configure(&params(self.codec)) {
            Err(Fault::Encoder(e)) if self.codec == Codec::Hevc => {
                log(&format!("session {}: no working HEVC encoder ({e}); using H.264", self.id));
                self.codec = Codec::H264;
                p.configure(&params(Codec::H264))
            }
            r => r,
        }
        .map(|()| self.codec)
        .map_err(|f| match f {
            Fault::Lost(e) | Fault::Encoder(e) => e,
            f => format!("{f:?}"),
        })?;
        self.params = Some(params(used));
        let (width, height) = size(used);
        self.built = Instant::now();
        self.full_kbps = full(used);
        if let Some(bps) = self.udp.set_ceiling(self.full_bps()) {
            self.set_bitrate((bps / 1000) as u32);
        }
        cursor.set_scale(cursor_scale(width, nw));
        let cfg = video_config(width, height, used, o.scale);
        // A new encoder starts with a keyframe; make sure the first frame goes out soon.
        self.dirty = self.has_frame;
        self.control.request_keyframe();
        let announce = self.announce.take();
        let other_display = self.displays.as_ref().is_some_and(|d| announce.is_some() && d.streamed().is_some() && d.streamed() != announce);
        let new = cfg != self.sent || other_display;
        if new {
            log(&format!("session {}: new video configuration {} {width}x{height}", self.id, used.name()));
            // Through the sender thread: it must reach the viewer before the frames that use it.
            if self.out.send(HostMsg::VideoConfig(cfg).encode()) {
                self.sent = cfg;
            }
        }
        // After VideoConfig and before the keyframe (§3.5).
        if let (Some(id), Some(d)) = (announce, &mut self.displays) {
            let msgs = d.captured(id);
            self.send_all(msgs);
        }
        // Its frames are a new epoch, which starts with a keyframe (§9.6). Last, because they may
        // be there before anything else that goes on TCP.
        if new && self.udp.on() {
            if let Some(m) = self.udp.begin(self.full_bps()) {
                self.out.send(m);
            }
            self.await_keyframe = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Opener, Sealer};
    use crate::host::auth::Hello;
    use crate::lock::Lock;
    use crate::protocol::{ClientMsg, CAP_H264_420, CAP_HEVC_420};
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::MutexGuard;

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
        screen: Option<Screen>,
        /// What somebody here has allowed; None = nobody is asked.
        allows: Option<Allows>,
        /// The lock screen comes when files were asked about this often.
        locks_after: Option<u32>,
        recovered: u32,
        retries: u32,
        silent: u32,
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
        finished: bool,
        input_caps: u32,
        pointer_caps: u32,
        /// None = a platform without game controllers.
        pads: Option<Arc<crate::host::pads::fake::Desk>>,
        /// The encoder can change its bitrate, and what it was told.
        live_bitrate: bool,
        bitrates: Vec<u32>,
        copied: Vec<String>,
        /// On this computer, when the session starts.
        copied_here: Option<String>,
        /// The same for files, and what a `FilePull` finds.
        files_here: Vec<std::path::PathBuf>,
        /// They are marked as a secret.
        secret_here: bool,
        /// This desk can promise files, and what it was given.
        promises: bool,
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
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Desk>>);

    impl Fake {
        fn desk(&self) -> MutexGuard<'_, Desk> {
            self.0.lock().unwrap()
        }

        /// Waits until `f` holds for what the session did so far.
        fn wait(&self, what: &str, f: impl Fn(&Desk) -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            while !f(&self.desk()) {
                assert!(Instant::now() < end, "timed out: {what}");
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    impl Fake {
        /// Something is copied on this computer during the session.
        fn copy(&self, f: impl FnOnce(&mut ClipSync, u64)) {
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
        fn output(&self) -> Result<OutputInfo, String> {
            Ok(screen())
        }
        fn gate(&self) -> Gate {
            let f = self.clone();
            if self.desk().allows.is_some() { Gate::new(move || f.desk().allows.unwrap()) } else { Gate::default() }
        }
        fn screen(&self) -> Screen {
            self.desk().screen.unwrap_or(Screen::Desktop)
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
            let mut out = screen();
            if let Some(m) = &d.monitors {
                let mode = m.pc().monitors[0].mode;
                (out.rect.right, out.rect.bottom) = (mode.w as i32, mode.h as i32);
            }
            Ok(FakePipe(self.clone(), display, out))
        }
        fn device(&self, display: Option<u32>) -> Option<String> {
            Some(format!("DISPLAY{}", display?))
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
        fn files(&self) -> Option<Arc<dyn FileDesk>> {
            self.desk().downloads.is_some().then(|| Arc::new(self.clone()) as _)
        }
        fn sound(&self, mut out: AudioOut) -> Result<Option<()>, String> {
            out.push(1000, 48000, 2, &[0.5; 960]);
            Ok(Some(()))
        }
    }

    impl FileDesk for Fake {
        fn download_dir(&self, _: Option<&str>) -> std::path::PathBuf {
            self.desk().downloads.clone().unwrap()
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

    /// Capture of the desk, and the display asked for.
    struct FakePipe(Fake, Option<u32>, OutputInfo);

    impl Pipeline for FakePipe {
        fn output(&self) -> OutputInfo {
            self.2.clone()
        }
        fn display(&self) -> Option<u32> {
            self.1
        }
        fn configure(&mut self, p: &EncodeParams) -> Result<(), Fault> {
            self.0.desk().configured.push(*p);
            // HEVC may be announced, but no encoder starts.
            if p.codec == Codec::H264 || self.0.desk().hevc_starts { Ok(()) } else { Err(Fault::Encoder("none".into())) }
        }
        fn set_bitrate(&mut self, kbps: u32) -> bool {
            let mut d = self.0.desk();
            if d.live_bitrate {
                d.bitrates.push(kbps);
            }
            d.live_bitrate
        }
        fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, Fault> {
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
            out.push(EncodedFrame { data: vec![7; 9], keyframe, capture_us, request_gen });
            Ok(Some(Instant::now()))
        }
        fn idle(&mut self, _: &mut Vec<EncodedFrame>) -> Result<(), Fault> {
            Ok(())
        }
    }

    impl InputSink for Fake {
        fn handle(&mut self, ev: &InputEvent) {
            self.desk().input.push(ev.clone());
        }
        fn caps(&self) -> u32 {
            self.desk().input_caps
        }
        fn pointer_caps(&self) -> u32 {
            self.desk().pointer_caps
        }
        fn set_output(&mut self, _: &OutputInfo) {}
        fn recover(&mut self) {
            self.desk().recovered += 1;
        }
        fn retry_due(&mut self) {
            self.desk().retries += 1;
        }
        fn viewer_silent(&mut self) {
            self.desk().silent += 1;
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
        fn set_output(&self, _: &OutputInfo) {}
        fn set_scale(&self, scale: f32) {
            self.0.desk().cursor_scale = scale;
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
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (stream, peer) = l.accept().unwrap();
            let random = || crate::identity::Identity::generate().public();
            let (to_viewer, to_host) = (random(), random());
            let hello = Hello { version: PROTOCOL_VERSION, codec_caps: caps, view_w: 1920, view_h: 1080, mode: 0, max_fps: 60, client_name: "test".into() };
            let authed = Authed {
                stream,
                sealer: Sealer::new(&to_viewer),
                opener: Opener::new(&to_host),
                peer: peer.ip(),
                viewer_key: [3; 32],
                viewer_name: "test".into(),
                hello,
                paired_now: false,
                conn_id: 1,
                grant,
                audit,
            };
            let stop = Arc::new(AtomicBool::new(false));
            let (desk, stop2, fit) = (desk.clone(), stop.clone(), desk.desk().fit.clone());
            let host = thread::spawn(move || run(&desk, authed, &SessionOpts { host_name: "desk".into(), bitrate_kbps: None, clipboard: ClipOptions::default(), audio: true, files: FileOptions::default(), udp: UdpOptions { loopback: true, ..Default::default() }, pads: true, fit }, stop2));
            Viewer { s, sealer: Sealer::new(&to_host), opener: Opener::new(&to_viewer), host: Some(host), stop }
        }

        fn send(&mut self, m: ClientMsg) {
            let r = self.sealer.seal(&m.encode());
            self.s.write_all(&r).unwrap();
        }

        fn recv(&mut self) -> HostMsg {
            HostMsg::decode(self.opener.read_record(&mut self.s, &mut Vec::new()).unwrap()).unwrap()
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
        v.config();
        v.frame();
        desk.desk().screen = Some(Screen::Lock);
        assert!(matches!(v.recv(), HostMsg::HostState { screen: HOST_SCREEN_LOCK, .. }));
        assert_eq!(desk.desk().recovered, 0);
        desk.desk().screen = None;
        assert!(matches!(v.recv(), HostMsg::HostState { screen: HOST_SCREEN_DESKTOP, .. }));
        assert_eq!(desk.desk().recovered, 1, "input is retried once the desktop is back");
        v.stop.store(true, Ordering::SeqCst);
        v.join();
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
            v.send(ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some("viewer".into()), png: None }));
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

    #[test]
    fn the_viewer_turns_the_clipboard_off_and_on() {
        use crate::cloud::{Direction, Permissions};
        let none: [&str; 0] = [];
        let copy = |s: &str, p| ClientMsg::ClipboardWithPrivacy(ClipboardData { seq: 1, text: Some(s.into()), png: None }, p);
        let switch = |on| ClientMsg::ClipboardSwitch { on };
        // Off when it connects.
        let desk = Fake::default();
        desk.desk().copied_here = Some("before".into());
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_CLIPBOARD_SWITCH | CAP_CLIPBOARD_PRIVACY);
        assert_eq!(clip_messages(&mut v), ["caps 15"]);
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
        assert_eq!(clip_messages(&mut v), ["caps 3"]);
        desk.copy_text("copied");
        assert_eq!(clip_messages(&mut v), ["copied"]);
        v.stop.store(true, Ordering::SeqCst);
        v.join();

        // Managed sessions: it grants nothing, and a viewer that may only look can use it.
        for (control, clipboard, want) in [(true, Direction::Off, vec![]), (false, Direction::ToHost, vec![]), (false, Direction::Both, vec!["caps 11", "copied"])] {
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
        let mut f = Files::with("switch", caps, None, None, true);
        let copied = Copied::start(End::Host, crate::files::Limits::default(), f.send.clone(), || false, |_| {}).unwrap();
        let _ = f.copied.set(copied.clone());
        let (there, here) = (f.dir.join("there/big.bin"), f.dir.join("here/big.bin"));
        for p in [&there, &here] {
            std::fs::write(p, vec![7; 40 << 20]).unwrap();
        }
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
            use crate::files::*;
            use crate::protocol::FileMsg;
            let dir = std::env::temp_dir().join(format!("glide-session-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["here/folder", "there"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            std::fs::write(dir.join("there/note.txt"), "from the host").unwrap();
            std::fs::write(dir.join("here/folder/a.txt"), "from the viewer").unwrap();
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

    #[test]
    fn files_go_both_ways_and_are_recorded() {
        use crate::files::Notice;
        use crate::protocol::{CAP_FILES, CAP_FILE_CLIP, FILE_CAPS_CLIP, FILE_CAPS_RECEIVE, FILE_CAPS_SEND};
        let queue = Arc::new(AuditQueue::default());
        let all = crate::cloud::Permissions { control: true, clipboard: crate::cloud::Direction::Both, files: crate::cloud::Direction::Both, ..Default::default() };
        let mut f = Files::new("both", CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP, Some(all), Some(queue.clone()));
        f.begin();
        assert_eq!(f.flags, Some(FILE_CAPS_RECEIVE | FILE_CAPS_SEND | FILE_CAPS_CLIP));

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
        use crate::protocol::{FileMsg, CAP_FILES, CAP_VIEWER_FILE_CLIP, FILE_CAPS_PASTE, FILE_CAPS_RECEIVE, FILE_CAPS_SEND, FILE_HOST_FETCH_ID_BIT};
        let queue = Arc::new(AuditQueue::default());
        let all = crate::cloud::Permissions { control: true, clipboard: crate::cloud::Direction::Both, files: crate::cloud::Direction::Both, ..Default::default() };
        let mut f = Files::with("paste-here", CAP_CLIPBOARD | CAP_FILES | CAP_VIEWER_FILE_CLIP, Some(all), Some(queue.clone()), true);
        let copied = Copied::start(End::Host, crate::files::Limits::default(), f.send.clone(), || false, |_| {}).unwrap();
        let _ = f.copied.set(copied.clone());
        f.begin();
        assert_eq!(f.flags, Some(FILE_CAPS_RECEIVE | FILE_CAPS_SEND | FILE_CAPS_PASTE));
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
        assert!(f.asked.lock().unwrap().contains(&FileMsg::ClipFetch { id, clip, first: 0 }));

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
        use crate::protocol::{CAP_FILES, CAP_FILE_CLIP, FILE_CAPS_CLIP, FILE_CAPS_RECEIVE, FILE_CAPS_SEND};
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
            assert_eq!(f.flags, want, "{name}");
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
        // Locked just after the viewer asked: neither the names nor the contents leave.
        for asked in 1..3 {
            let mut f = Files::new(&format!("locks-{asked}"), CAP_FILES, None, None);
            f.begin();
            f.desk.desk().locks_after = Some(asked);
            f.service.pull().unwrap();
            f.notice(|n| match n {
                Notice::Info(m) => asked == 1 && m == "The other computer is locked",
                Notice::Failed(m) => asked == 2 && m.contains("The other computer is locked"),
                Notice::Received { .. } | Notice::Audit { .. } => panic!("{asked}: {n:?}"),
                _ => false,
            });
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
        assert_eq!(log.lines().filter(|l| l.contains("session 1: video total ") && l.contains(" s: TCP, 1920x1080 H.264, ")).count(), 3, "{log}");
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
    fn clipboard_only_with_viewers_that_have_it() {
        let copy = |s: &str| ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some(s.into()), png: None });
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420 | CAP_CLIPBOARD);
        v.config();
        assert!(matches!(v.recv(), HostMsg::ClipboardCaps { formats: 3, .. }), "before the first frame");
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
        let text = |s: &str| ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some(s.into()), png: None });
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
                ClientMsg::File(FileMsg::ClipFetch { id: crate::protocol::FILE_FETCH_ID_BITS | id, clip: 1, first: 0 }),
            ] {
                v.send(m);
            }
        };
        // It tells this computer nothing, and the viewer only that nobody has allowed it.
        let kept = |got: &[HostMsg]| {
            for m in got {
                let ok = match m {
                    HostMsg::VideoFrame { .. } | HostMsg::AudioFrame { .. } | HostMsg::Clipboard(_) | HostMsg::ClipboardWithPrivacy(..) | HostMsg::CursorShape { .. } | HostMsg::CursorPos { .. } => false,
                    HostMsg::File(FileMsg::Clip { items, .. }) => *items == 0,
                    HostMsg::File(FileMsg::Offer { .. } | FileMsg::Chunk { .. }) => false,
                    HostMsg::File(FileMsg::ClipListing { status, files, .. }) => *status != 0 && files.is_empty(),
                    _ => true,
                };
                assert!(ok, "{m:?}");
            }
            let n = |f: fn(&FileMsg) -> bool| got.iter().filter(|m| matches!(m, HostMsg::File(m) if f(m))).count();
            let answers = [
                n(|m| matches!(m, FileMsg::Answer { status: 1, .. })),
                n(|m| matches!(m, FileMsg::PullResult { status: 1, .. })),
                n(|m| matches!(m, FileMsg::ClipListing { status: 1, .. })),
                n(|m| matches!(m, FileMsg::Cancel { reason: 1, .. })),
            ];
            assert_eq!(answers, [1; 4], "an answer to everything that waits for one: {got:?}");
        };
        pushes(&mut v, 1);
        desk.copy_text("copied before the answer");
        desk.copy_files(vec![dir.join("note.txt")]);
        kept(&all_messages(&mut v));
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
        let got = all_messages(&mut v);
        let first = got.iter().find_map(|m| if let HostMsg::VideoFrame { flags, .. } = m { Some(flags & FRAME_FLAG_KEYFRAME != 0) } else { None });
        assert_eq!(first, Some(true), "the picture starts with a keyframe");
        let texts: Vec<_> = got.iter().filter_map(|m| if let HostMsg::Clipboard(c) = m { c.text.clone() } else { None }).collect();
        assert_eq!(texts, ["copied after it"]);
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
        kept(&all_messages(&mut v));
        assert_eq!(count(), (3, 1));
        is("still at rest", 0);

        // Only to watch: as in a view-only session.
        desk.desk().allows = Some(Allows::ToWatch);
        for m in [key(true), finger(Phase::Down), state(SOUTH), text("no"), offer(3)] {
            v.send(m);
        }
        desk.desk().pictures.push(7000);
        let got = all_messages(&mut v);
        assert!(got.iter().any(|m| matches!(m, HostMsg::VideoFrame { .. })) && got.iter().any(|m| matches!(m, HostMsg::File(FileMsg::Answer { id: 3, status: 1, .. }))), "{got:?}");
        assert_eq!(count(), (3, 1));
        is("a controller is control", 0);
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
        assert!(all_messages(&mut v).iter().any(|m| matches!(m, HostMsg::AudioFrame { .. })));
        v.send(ClientMsg::File(FileMsg::Offer { id: 1, total_bytes: 9, files: vec![crate::protocol::FileEntry { path: "a".into(), size: 9, mtime_ms: 0 }] }));
        assert!(all_messages(&mut v).iter().any(|m| matches!(m, HostMsg::File(FileMsg::Answer { id: 1, status: 0, .. }))));
        v.send(ClientMsg::File(FileMsg::Chunk { id: 1, index: 0, offset: 0, data: vec![1; 4] }));
        desk.desk().allows = Some(Allows::Nothing);
        let got = all_messages(&mut v);
        assert!(got.iter().any(|m| matches!(m, HostMsg::File(FileMsg::Cancel { id: 1, .. }))), "{got:?}");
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
        let large = ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some("x".repeat(1000)), png: None });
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
        for v in &mut v {
            v.config();
        }
        let start = Instant::now();
        let large = ClientMsg::Clipboard(ClipboardData { seq: 1, text: Some("x".repeat(100_000)), png: None });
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

    /// Reports a queue on the path until the encoder's bitrate falls.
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
        let first = desk.desk().configured.len();
        let mut buf = [0; 1453];
        loop {
            let done = { let d = desk.desk(); !d.bitrates.is_empty() || d.configured.len() > first.max(1) };
            if done {
                break;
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
                say(Payload::Feedback(Feedback { epoch, next, highest: replay.highest, packets, bytes: 0, delay: 40_000, resync_after: u32::MAX, nacks: vec![] }));
            }
        }
        v.stop.store(true, Ordering::SeqCst);
        v.join();
        let d = desk.desk();
        let full = d.configured[0].kbps;
        assert!(d.configured.iter().all(|p| p.kbps <= full));
        [vec![full], d.bitrates.clone(), d.configured[1..].iter().map(|p| p.kbps).collect()].concat()
    }

    #[test]
    fn the_encoder_follows_the_udp_path_s_bitrate() {
        let r = congested(true);
        assert_eq!(r[1], (f64::from(r[0]) * 0.8) as u32, "{r:?}");
        // One that can't is built again, once the difference is worth it.
        let r = congested(false);
        assert!(r[1] < r[0] * 3 / 4, "{r:?}");
    }
}

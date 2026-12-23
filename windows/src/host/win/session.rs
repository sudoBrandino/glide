//! One streaming session on Windows, after `auth::accept`: ServerHello, then four threads —
//! the receiver (input → SendInput, Ping → Pong, ViewSize / RequestKeyframe / SetMode → video),
//! the cursor thread, the video sender (encrypts and writes VideoConfig / VideoFrame in order), and
//! the video loop (this thread): Desktop Duplication → video processor (scale + NV12) → MF encoder.
//!
//! - Frames are only encoded when the screen changed (or a keyframe was requested / a new
//!   configuration started), at most `max_fps` per second, paced from each frame's scheduled time
//!   (`video::next_frame_due`). A frame that is due is captured with a zero timeout.
//! - Capture and encode overlap with the network: the sender thread writes while the next frame is
//!   captured and encoded. At most `MAX_QUEUED` messages wait for it; while it is that far behind
//!   (a full socket) nothing new is encoded, so captures collapse into the latest one (latest frame
//!   wins) and the loop keeps serving pointer updates.
//! - The pointer comes with the duplication frames and goes to the cursor thread
//!   (`CursorShared::dxgi_update`).
//! - Keyframe requests carry a generation; a keyframe only answers the requests made before its
//!   input was submitted, so a request arriving meanwhile isn't lost.
//! - ViewSize changes are debounced (`VIEW_DEBOUNCE`; the first one applies at once), so a window
//!   being resized doesn't rebuild the encoder for every step.
//! - An encoder that fails at runtime is re-created; the failed one is tried last from then on
//!   (until the capture device is re-created), so a broken GPU encoder isn't picked again and again.
//! - The 1 ms system timer resolution is requested while a session streams (and only then).

use super::capture::{primary_output, Device, Duplicator, Output};
use super::convert::{Converter, MAX_IN_FLIGHT};
use super::cursor::{self, CursorShared};
use super::desktop;
use super::encoder::{self, EncodedFrame, Encoder};
use super::hr;
use super::inject::Injector;
use crate::handshake::fingerprint;
use crate::host::auth::Authed;
use crate::host::input::PxRect;
use crate::host::log;
use crate::host::screen::{Screen, ScreenState};
use crate::host::stream::{dispatch_permitted, sender, Action};
use crate::host::video::{choose_codec, default_bitrate_kbps, encode_size, next_frame_due, video_config, EncoderFailures};
use crate::net::Sender;
use crate::protocol::{Codec, HostMsg, VideoConfig, FRAME_FLAG_KEYFRAME, PROTOCOL_VERSION};
use crate::util::now_us;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED};

pub struct SessionOpts {
    pub host_name: String,
    /// Fixed bitrate (kbps) from the command line; None = automatic.
    pub bitrate_kbps: Option<u32>,
}

/// Video messages (VideoConfig / VideoFrame) waiting for or being written by the sender thread
/// before the loop stops encoding new frames.
const MAX_QUEUED: usize = 2;
/// A ViewSize is applied once no other one followed for this long.
const VIEW_DEBOUNCE: Duration = Duration::from_millis(350);
/// How long the loop waits for the encoder to give back an NV12 texture before trying later.
const RESERVE_WAIT: Duration = Duration::from_millis(50);
/// How often the loop checks what the screen shows (the desktop, or a secure one).
const SCREEN_EVERY: Duration = Duration::from_millis(250);
/// Capture that couldn't start is tried again after this long, or as soon as the desktop is back.
const CAPTURE_RETRY: Duration = Duration::from_millis(500);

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
}

impl Control {
    fn request_keyframe(&self) {
        self.keyframe_req.fetch_add(1, Ordering::SeqCst);
    }
}

/// `timeBeginPeriod(1)` while it lives: sub-15.6 ms waits (frame pacing, AcquireNextFrame
/// timeouts) are accurate. Scoped to a streaming session so an idle host doesn't raise the timer
/// rate for the whole system.
struct TimerResolution(bool);

impl TimerResolution {
    fn begin() -> TimerResolution {
        TimerResolution(unsafe { windows::Win32::Media::timeBeginPeriod(1) } == 0)
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::Media::timeEndPeriod(1) };
        }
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
                if r.is_err() {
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

    /// Ends the sender thread (after the connection was shut down, so a blocked write fails).
    fn finish(&mut self) {
        self.q = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// `authorized` is asked every 2 s: false ends the session (the viewer was unpaired, or the managed
/// session was ended or revoked).
pub fn run(a: Authed, opts: &SessionOpts, authorized: &dyn Fn() -> bool, stop: Arc<AtomicBool>) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let _timer = TimerResolution::begin();
    let Authed { stream, sealer, opener, viewer_key, hello, conn_id: id, viewer_name, grant, .. } = a;
    let perms = grant.map(|g| g.permissions);
    let tx = match sender(&stream, sealer) {
        Ok(t) => t,
        Err(e) => {
            log(&format!("session {id}: {e}"));
            return;
        }
    };
    if let Some(p) = perms {
        // Managed session: never send what it doesn't allow (this host sends no clipboard, files or
        // audio today; the filter keeps that true if it ever does).
        tx.set_filter(crate::cloud::perms::filter(p, crate::cloud::perms::Flow::FromHost));
    }
    let view_w = crate::host::video::clamp_view(hello.view_w, hello.view_h).map(|v| v.0);
    // Cached after the first session (MFTEnumEx is slow and this runs before ServerHello).
    let hevc = hello.codec_caps & crate::protocol::CAP_HEVC_420 != 0 && encoder::available(Codec::Hevc);
    let codec = choose_codec(hello.codec_caps, hevc);
    let fps = if hello.max_fps == 0 { 60 } else { (hello.max_fps as u32).clamp(10, 144) };
    // ServerHello must go out within the viewer's pre-auth deadline, capture or not.
    let (rect, scale) = match primary_output() {
        Ok(o) => (o.rect, o.dpi_scale()),
        Err(e) => {
            log(&format!("session {id}: no output found ({}); announcing 1920x1080", hr(&e)));
            (PxRect { left: 0, top: 0, right: 1920, bottom: 1080 }, 1.0)
        }
    };
    let (ew, eh) = encode_size(rect.width() as u32, rect.height() as u32, view_w);
    let cfg = video_config(ew, eh, codec, scale);
    let hello_msg = HostMsg::ServerHello { version: PROTOCOL_VERSION, host_name: opts.host_name.clone(), config: cfg };
    if let Err(e) = tx.send_plaintext(&hello_msg.encode()) {
        log(&format!("session {id}: ServerHello failed: {e}"));
        return;
    }
    log(&format!(
        "session {id}: streaming to “{viewer_name}”: {} {}x{} (output {}x{}, DPI scale {scale}), up to {fps} fps",
        codec.name(),
        ew,
        eh,
        rect.width(),
        rect.height()
    ));
    let control = Arc::new(Control {
        view_w: Mutex::new(view_w),
        view_due: Mutex::new(None),
        view_seen: AtomicBool::new(false),
        keyframe_req: AtomicU64::new(1),
        reconfig: AtomicBool::new(false),
        bitrate: AtomicU32::new(opts.bitrate_kbps.unwrap_or(0)),
        fps: AtomicU32::new(fps),
    });
    let injector = Arc::new(Mutex::new(Injector::new(rect)));
    let cursor_shared = Arc::new(CursorShared::new(rect));
    cursor_shared.scale_bits.store((ew as f32 / rect.width().max(1) as f32).min(1.0).to_bits(), Ordering::SeqCst);

    let receiver = {
        let (tx, stop, control, injector) = (tx.clone(), stop.clone(), control.clone(), injector.clone());
        let stream = match stream.try_clone() {
            Ok(s) => s,
            Err(e) => {
                log(&format!("session {id}: {e}"));
                return;
            }
        };
        thread::spawn(move || receive(id, stream, opener, tx, stop, control, injector, perms))
    };
    let cursor_thread = {
        let (tx, shared, stop) = (tx.clone(), cursor_shared.clone(), stop.clone());
        thread::spawn(move || cursor::run(tx, shared, stop))
    };

    let mut v = Video {
        id,
        out: VideoOut::start(tx.clone()),
        control: control.clone(),
        sent: cfg,
        codec,
        frame_id: 0,
        pipe: None,
        last_error: None,
        keyframe_acked: 0,
        encoder_failures: EncoderFailures::default(),
        screen: ScreenState::default(),
        screen_checked: None,
        tell_screen: hello.codec_caps & crate::protocol::CAP_HOST_STATE != 0,
        capture_retry: None,
    };
    let mut last_trust_check = Instant::now();
    while !stop.load(Ordering::SeqCst) && !tx.is_closed() {
        if last_trust_check.elapsed() >= Duration::from_secs(2) {
            last_trust_check = Instant::now();
            if !authorized() {
                log(&format!("session {id}: viewer {} is no longer authorized (unpaired, or the managed session ended); ending the session", fingerprint(&viewer_key)));
                break;
            }
        }
        v.step(&injector, &cursor_shared);
    }
    stop.store(true, Ordering::SeqCst);
    tx.shutdown();
    cursor_shared.stop();
    v.out.finish();
    let _ = receiver.join();
    let _ = cursor_thread.join();
    // The receiver is joined, so this is normally the last reference: `finish` (also the
    // Injector's Drop) releases what the viewer held and hands what SendInput refuses to the
    // host-level retry.
    match Arc::try_unwrap(injector) {
        Ok(m) => drop(m),
        Err(shared) => shared.lock().unwrap_or_else(|e| e.into_inner()).finish(),
    }
    log(&format!("session {id}: ended ({} frames sent)", v.frame_id));
}

fn receive(
    id: u64,
    stream: std::net::TcpStream,
    mut opener: crate::crypto::Opener,
    tx: Sender,
    stop: Arc<AtomicBool>,
    control: Arc<Control>,
    injector: Arc<Mutex<Injector>>,
    perms: Option<crate::cloud::Permissions>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut r = &stream;
    let mut reader = crate::host::stream::RecordReader::default();
    let mut ignored: HashSet<&'static str> = HashSet::new();
    let mut dropped = 0u32;
    // Logged only when they change (a resizing viewer sends many).
    let mut last_view = None;
    let mut last_mode = None;
    while !stop.load(Ordering::SeqCst) {
        let pt = match reader.poll(&mut r, &mut opener) {
            Ok(Some(pt)) => pt,
            Ok(None) => continue, // read timeout: check the stop flag; framing progress is kept
            Err(e) => {
                if !stop.load(Ordering::SeqCst) {
                    log(&format!("session {id}: connection closed: {e}"));
                }
                break;
            }
        };
        match dispatch_permitted(&pt, perms.as_ref()) {
            Ok(Action::Input(ev)) => injector.lock().unwrap_or_else(|e| e.into_inner()).handle(&ev),
            Ok(Action::Pong { client_time_us }) => {
                let _ = tx.send_plaintext(&HostMsg::Pong { client_time_us, host_time_us: now_us() }.encode());
            }
            Ok(Action::ViewSize { w, h }) => {
                if last_view.replace((w, h)) != Some((w, h)) {
                    log(&format!("session {id}: viewer view size {w}x{h}"));
                }
                *control.view_w.lock().unwrap() = Some(w);
                if control.view_seen.swap(true, Ordering::SeqCst) {
                    // Resizing: rebuild once the size settles.
                    *control.view_due.lock().unwrap() = Some(Instant::now() + VIEW_DEBOUNCE);
                } else {
                    control.reconfig.store(true, Ordering::SeqCst);
                }
            }
            Ok(Action::RequestKeyframe) => control.request_keyframe(),
            Ok(Action::SetMode { mode, bitrate_kbps, max_fps }) => {
                if last_mode.replace((mode, bitrate_kbps, max_fps)) != Some((mode, bitrate_kbps, max_fps)) {
                    log(&format!("session {id}: SetMode mode {mode} (fast only), bitrate {bitrate_kbps} kbps, fps {max_fps}"));
                }
                control.bitrate.store(if bitrate_kbps == 0 { 0 } else { bitrate_kbps.clamp(1_000, 200_000) }, Ordering::SeqCst);
                if max_fps > 0 {
                    control.fps.store((max_fps as u32).clamp(10, 144), Ordering::SeqCst);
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

/// Capture → convert → encode objects for the current output.
struct Pipe {
    out: Output,
    dev: Device,
    dup: Duplicator,
    conv: Option<Converter>,
    enc: Option<Encoder>,
    /// (w, h, codec, kbps, fps) the encoder was built for.
    enc_params: Option<(u32, u32, Codec, u32, u32)>,
    has_frame: bool,
    dirty: bool,
    /// Capture time of the latest desktop image.
    frame_us: u64,
    next_due: Instant,
}

struct Video {
    id: u64,
    out: VideoOut,
    control: Arc<Control>,
    /// The configuration the viewer was last told (ServerHello / VideoConfig).
    sent: VideoConfig,
    codec: Codec,
    frame_id: u32,
    pipe: Option<Pipe>,
    last_error: Option<String>,
    /// Highest keyframe request generation a sent keyframe answered.
    keyframe_acked: u64,
    /// Runtime failures per encoder on the current capture device (repeat offenders tried last).
    encoder_failures: EncoderFailures,
    /// What the screen shows (PROTOCOL.md §3.7).
    screen: ScreenState,
    screen_checked: Option<Instant>,
    /// The viewer understands `HostState`.
    tell_screen: bool,
    /// Capture couldn't start: don't try again before this.
    capture_retry: Option<Instant>,
}

impl Video {
    /// Logs `e` once until a different error (or success) happens.
    fn error(&mut self, e: String) {
        if self.last_error.as_deref() != Some(&e) {
            log(&format!("session {}: {e}", self.id));
            self.last_error = Some(e);
        }
    }

    fn drop_pipe(&mut self, cursor: &CursorShared) {
        self.pipe = None;
        cursor.set_dxgi(false);
    }

    /// The encoder failed while streaming: re-create it. After repeated failures it is tried
    /// after the others (`EncoderFailures`).
    fn encoder_failed(&mut self, what: &str, e: &windows::core::Error) {
        let Some(p) = self.pipe.as_mut() else { return };
        let failed = p.enc.take().map(|enc| (enc.name.clone(), enc.created.elapsed()));
        p.enc_params = None;
        if let Some((name, ran)) = failed {
            let n = self.encoder_failures.record(&name, ran);
            let next = if n >= EncoderFailures::DEMOTE_AFTER { "trying other encoders first" } else { "re-creating it" };
            self.error(format!("{what} failed on {name} ({}); {next}", hr(e)));
        }
        self.control.reconfig.store(true, Ordering::SeqCst);
        self.control.request_keyframe();
    }

    /// The video processor failed: rebuild it (and the encoder, which reads its textures), without
    /// holding it against the encoder.
    fn converter_failed(&mut self, e: &windows::core::Error) {
        let Some(p) = self.pipe.as_mut() else { return };
        p.conv = None;
        p.enc = None;
        p.enc_params = None;
        self.error(format!("video processor failed ({}); re-creating it", hr(e)));
        self.control.reconfig.store(true, Ordering::SeqCst);
        self.control.request_keyframe();
    }

    /// Notices a secure desktop (an administrator prompt, the lock screen) coming up or going away:
    /// tells the viewer, and lets input and capture recover at once when the desktop is back.
    fn check_screen(&mut self, injector: &Mutex<Injector>) {
        let now = Instant::now();
        if self.screen_checked.is_some_and(|t| now.duration_since(t) < SCREEN_EVERY) {
            return;
        }
        self.screen_checked = Some(now);
        let (before, shows) = (self.screen.seen(), desktop::screen());
        let msg = self.screen.observe(shows, now);
        if shows != before {
            log(&format!("session {}: this PC shows {}", self.id, shows.describe()));
            if shows == Screen::Desktop {
                self.capture_retry = None;
                // Also when capture never stopped: what was held then is released now.
                injector.lock().unwrap_or_else(|e| e.into_inner()).retry_releases();
            }
        }
        // An elevated window that was in the way may be gone without any input from the viewer.
        injector.lock().unwrap_or_else(|e| e.into_inner()).retry_due();
        if let (Some(m), true) = (msg, self.tell_screen) {
            self.out.send(m.encode());
        }
    }

    fn step(&mut self, injector: &Mutex<Injector>, cursor: &CursorShared) {
        self.check_screen(injector);
        if self.pipe.is_none() {
            if self.capture_retry.is_some_and(|t| Instant::now() < t) {
                thread::sleep(Duration::from_millis(50));
                return;
            }
            match build_pipe() {
                Ok(p) => {
                    log(&format!(
                        "session {}: capturing {} on {} ({}x{} at {},{})",
                        self.id,
                        p.out.device_name,
                        p.out.adapter_name,
                        p.out.rect.width(),
                        p.out.rect.height(),
                        p.out.rect.left,
                        p.out.rect.top
                    ));
                    {
                        let mut inj = injector.lock().unwrap_or_else(|e| e.into_inner());
                        inj.output = p.out.rect;
                        // Back from the secure desktop (or a mode change): input works again.
                        inj.retry_releases();
                    }
                    *cursor.output.lock().unwrap() = p.out.rect;
                    // Rotated outputs: the cursor thread polls GetCursorInfo instead.
                    cursor.set_dxgi(matches!(p.out.rotation, DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED));
                    self.last_error = None;
                    self.capture_retry = None;
                    self.encoder_failures.clear(); // a new device: give every encoder a new chance
                    self.pipe = Some(p);
                    self.control.reconfig.store(true, Ordering::SeqCst);
                    self.control.request_keyframe();
                }
                Err(e) => {
                    self.error(format!(
                        "capture unavailable: {e} (the secure desktop — UAC prompt, lock or sign-in screen — can't be captured; retrying)"
                    ));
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
                self.drop_pipe(cursor);
                thread::sleep(Duration::from_millis(1000));
                return;
            }
        }
        let fps = self.control.fps.load(Ordering::SeqCst).max(1);
        let period = Duration::from_micros(1_000_000 / fps as u64);
        let busy = self.out.busy();
        let p = self.pipe.as_mut().unwrap();
        let keyframe_req = self.control.keyframe_req.load(Ordering::SeqCst);
        let want = p.has_frame && (p.dirty || keyframe_req > self.keyframe_acked);
        let now = Instant::now();
        let timeout_ms = if want && !busy {
            // Due now: don't wait for another desktop update (timeout 0), just collect any.
            p.next_due.saturating_duration_since(now).as_micros().div_ceil(1000).min(50) as u32
        } else if want {
            4 // the sender is behind: check again soon
        } else {
            50
        };
        let r = match p.dup.acquire(timeout_ms) {
            Ok(r) => r,
            Err(e) => {
                self.error(format!("capture lost ({}); re-creating it", hr(&e)));
                self.drop_pipe(cursor);
                self.screen_checked = None; // probably a secure desktop: look now
                return;
            }
        };
        if r.pointer_pos.is_some() || r.pointer_shape.is_some() {
            let pos = r.pointer_pos.map(|q| (q.x.saturating_add(p.out.rect.left), q.y.saturating_add(p.out.rect.top), q.visible));
            cursor.dxgi_update(pos, r.pointer_shape);
        }
        if r.updated {
            p.has_frame = true;
            p.dirty = true;
            p.frame_us = now_us();
            if p.conv.as_ref().is_some_and(|c| (c.in_w, c.in_h) != (p.dup.tex_w, p.dup.tex_h)) {
                if p.out.geometry_changed() {
                    self.drop_pipe(cursor); // refresh desktop coordinates for input, cursor and video size
                    return;
                }
                p.conv = None;
                self.control.reconfig.store(true, Ordering::SeqCst);
                return;
            }
        }
        let keyframe_req = self.control.keyframe_req.load(Ordering::SeqCst);
        let keyframe = keyframe_req > self.keyframe_acked;
        if !(p.has_frame && (p.dirty || keyframe) && Instant::now() >= p.next_due && !self.out.busy()) {
            // Nothing to encode now: still collect a frame the encoder finished late, or the
            // viewer would keep the previous picture until the screen changes again. An encoder
            // that keeps its last input until the next one gets the same picture again. This
            // also notices an encoder that stopped producing output.
            self.flush_encoder();
            match self.pipe.as_mut().and_then(|p| p.enc.as_mut()).map(|e| e.poll()) {
                Some(Ok(late)) => self.send_frames(late),
                Some(Err(e)) => self.encoder_failed("encoder", &e),
                None => {}
            }
            return;
        }
        let (Some(conv), Some(enc), Some(src)) = (p.conv.as_mut(), p.enc.as_mut(), p.dup.frame.clone()) else { return };
        // The next NV12 texture of the ring must not still be in the encoder.
        match enc.reserve(MAX_IN_FLIGHT, RESERVE_WAIT) {
            Ok(true) => {}
            Ok(false) => {
                // Still busy: send what came out meanwhile and try again on the next step.
                match enc.poll() {
                    Ok(late) => self.send_frames(late),
                    Err(e) => self.encoder_failed("encoder", &e),
                }
                return;
            }
            Err(e) => {
                self.encoder_failed("encoder", &e);
                return;
            }
        }
        let start = Instant::now();
        let nv12 = match conv.convert(&src) {
            Ok(t) => t,
            Err(e) => {
                self.converter_failed(&e);
                return;
            }
        };
        match enc.encode(&nv12, keyframe, p.frame_us, keyframe_req) {
            Ok(Some(frames)) => {
                p.dirty = false;
                p.next_due = next_frame_due(p.next_due, start, period);
                self.send_frames(frames);
            }
            // Busy with an earlier input: this picture is encoded on a later step.
            Ok(None) => {}
            Err(e) => self.encoder_failed("encode", &e),
        }
    }

    /// Idle: if the encoder still holds an input after `encoder::FLUSH_AFTER`, submits the last
    /// picture again so it comes out (some encoders keep one input until the next arrives).
    fn flush_encoder(&mut self) {
        let Some(p) = self.pipe.as_mut() else { return };
        let (Some(conv), Some(enc), Some(src)) = (p.conv.as_mut(), p.enc.as_mut(), p.dup.frame.clone()) else { return };
        if !enc.flush_due() {
            return;
        }
        match enc.reserve(MAX_IN_FLIGHT, Duration::ZERO) {
            Ok(true) => {}
            Ok(false) => return, // poll notices a real stall
            Err(e) => return self.encoder_failed("encoder", &e),
        }
        let nv12 = match conv.convert(&src) {
            Ok(t) => t,
            Err(e) => return self.converter_failed(&e),
        };
        match enc.encode_filler(&nv12) {
            Ok(Some(frames)) => self.send_frames(frames),
            Ok(None) => {}
            Err(e) => self.encoder_failed("encode", &e),
        }
    }

    /// Queues encoded access units as VideoFrames, each with the capture time of its input.
    fn send_frames(&mut self, frames: Vec<EncodedFrame>) {
        for f in frames {
            if f.keyframe {
                // Answers the requests made before its input was submitted, not later ones.
                self.keyframe_acked = self.keyframe_acked.max(f.request_gen);
            }
            self.frame_id = self.frame_id.wrapping_add(1);
            let m = HostMsg::VideoFrame {
                frame_id: self.frame_id,
                capture_time_us: f.capture_us,
                flags: if f.keyframe { FRAME_FLAG_KEYFRAME } else { 0 },
                rects: None,
                data: f.data,
            };
            if !self.out.send(m.encode()) {
                return;
            }
        }
    }

    /// (Re)builds converter + encoder for the current output, view size, bitrate and fps; tells
    /// the viewer (VideoConfig) when the encoded configuration changed.
    fn configure(&mut self, cursor: &CursorShared) -> Result<(), String> {
        let view_w = *self.control.view_w.lock().unwrap();
        let fps = self.control.fps.load(Ordering::SeqCst).max(1);
        let p = self.pipe.as_mut().unwrap();
        let (nw, nh) = (p.out.rect.width() as u32, p.out.rect.height() as u32);
        let (ew, eh) = encode_size(nw, nh, view_w);
        let mut codec = self.codec;
        let kbps = match self.control.bitrate.load(Ordering::SeqCst) {
            0 => default_bitrate_kbps(ew, eh, fps, codec),
            b => b,
        };
        if p.enc_params == Some((ew, eh, codec, kbps, fps)) && p.conv.is_some() && p.enc.is_some() {
            return Ok(());
        }
        p.enc = None;
        p.conv = Some(
            Converter::new(&p.dev.device, &p.dev.context, p.dup.tex_w, p.dup.tex_h, ew, eh, p.dup.rotation)
                .map_err(|e| format!("video processor: {}", hr(&e)))?,
        );
        let avoid = &self.encoder_failures.avoid();
        let enc = match Encoder::new(&p.dev, codec, ew, eh, fps, kbps, Some(p.out.luid), avoid) {
            Ok(e) => e,
            Err(e) if codec == Codec::Hevc => {
                log(&format!("session {}: no working HEVC encoder ({}); using H.264", self.id, hr(&e)));
                codec = Codec::H264;
                self.codec = codec;
                Encoder::new(&p.dev, codec, ew, eh, fps, kbps, Some(p.out.luid), avoid).map_err(|e| hr(&e))?
            }
            Err(e) => return Err(hr(&e)),
        };
        p.enc = Some(enc);
        p.enc_params = Some((ew, eh, codec, kbps, fps));
        cursor.scale_bits.store((ew as f32 / nw.max(1) as f32).min(1.0).to_bits(), Ordering::SeqCst);
        let cfg = video_config(ew, eh, codec, p.out.dpi_scale());
        // A new encoder starts with a keyframe; make sure the first frame goes out soon.
        p.dirty = p.has_frame;
        self.control.request_keyframe();
        if cfg != self.sent {
            log(&format!("session {}: new video configuration {} {}x{}", self.id, codec.name(), ew, eh));
            // Through the sender thread: it must reach the viewer before the frames that use it.
            if !self.out.send(HostMsg::VideoConfig(cfg).encode()) {
                return Ok(());
            }
            self.sent = cfg;
        }
        Ok(())
    }
}

/// Why capture can't start now, if it can't.
#[cfg(test)]
pub(super) fn capture_error() -> Option<String> {
    build_pipe().err()
}

fn build_pipe() -> Result<Pipe, String> {
    let out = primary_output().map_err(|e| format!("no output: {}", hr(&e)))?;
    let dev = Device::new(&out.adapter).map_err(|e| format!("D3D11 device: {}", hr(&e)))?;
    let dup = Duplicator::new(&dev, &out).map_err(|e| format!("Desktop Duplication: {}", hr(&e)))?;
    Ok(Pipe { out, dev, dup, conv: None, enc: None, enc_params: None, has_frame: false, dirty: false, frame_us: 0, next_due: Instant::now() })
}

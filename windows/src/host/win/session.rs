//! The Windows half of a streaming session (`host::session`): Desktop Duplication → video processor
//! (scale + NV12) → Media Foundation encoder, with SendInput and the pointer next to it.
//!
//! - The pointer comes with the duplication frames and goes to the cursor thread
//!   (`CursorShared::dxgi_update`).
//! - Hybrid mode (`host::sharp`): the base layer stays with Media Foundation, and NVENC makes the
//!   sharp pictures, right when they are asked for. Both read what one shader converted (`yuv`), so
//!   that their colors are the same. In sharp mode NVENC makes the whole stream. Where there is no
//!   NVENC with 4:4:4, the session stays in fast mode.
//! - An encoder that fails at runtime is re-created; the failed one is tried last from then on
//!   (until the capture device is re-created), so a broken GPU encoder isn't picked again and again.
//! - The 1 ms system timer resolution is requested while a session streams (and only then).

use super::capture::{find_output, Device, Duplicator, Output};
use super::convert::{Converter, Target, MAX_IN_FLIGHT};
use super::cursor::{Cursor, CursorShared};
use super::desktop;
use super::displays::Displays;
use super::encoder::{self, Encoder};
use super::hr;
use super::inject::Injector;
use super::nvenc::{self, Nvenc, Rate, Settings};
use super::yuv::YuvConverter;
use crate::host::auth::Authed;
use crate::host::input::PxRect;
use crate::host::screen::Screen;
use crate::host::session::{Capture, EncodeParams, EncodedFrame, Fault, More, OutputInfo, Pipeline, Platform, SessionOpts};
use crate::host::sharp::{scaled, NoSharp, Quantizer};
use crate::host::video::EncoderFailures;
use crate::net::Sender;
use crate::protocol::{Codec, HostType, MacDisplay, Mode, Rect};
use crate::util::now_us;
use std::cell::RefCell;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::Result as WinResult;
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED};

/// How long to wait for the encoder to give back an NV12 texture before trying later.
const RESERVE_WAIT: Duration = Duration::from_millis(2);
/// Also check on a still desktop, without asking DXGI and Windows on every frame.
const GEOMETRY_RECHECK: Duration = Duration::from_millis(500);
/// NVENC's preset for sharp pictures, 1 (fastest) to 7.
const SHARP_PRESET: usize = 4;
/// The same for the stream of sharp mode, where every frame has to be ready in time.
const STREAM_PRESET: usize = 2;
const NVIDIA: u32 = 0x10DE;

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

/// Runs the session until the viewer leaves or `stop` is set.
pub fn run(a: Authed, opts: &SessionOpts, stop: Arc<AtomicBool>) {
    crate::win::use_physical_pixels();
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let _timer = TimerResolution::begin();
    crate::host::session::run(&Windows::new(), a, opts, stop);
}

/// A connection that is only for files.
pub fn run_files(a: Authed, opts: &SessionOpts, stop: Arc<AtomicBool>) {
    // SAFETY: no arguments that could be wrong. An error means that it is done already.
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    crate::host::session::run_files(&Windows::new(), a, opts, stop);
}

/// One session on this PC.
struct Windows {
    pointer: Arc<CursorShared>,
    displays: RefCell<Displays>,
}

impl Windows {
    fn new() -> Windows {
        // The cursor thread starts with the session's display (`Platform::cursor`).
        Windows { pointer: Arc::new(CursorShared::new(PxRect { left: 0, top: 0, right: 1, bottom: 1 })), displays: RefCell::default() }
    }
}

impl Platform for Windows {
    type Pipeline = Pipe;
    type Input = Injector;
    type Cursor = Cursor;
    type Clipboard = super::clipboard::Clipboard;
    type Sound = super::sound::Sound;
    const TYPE: HostType = HostType::Windows;

    fn hevc_available(&self) -> bool {
        // Cached after the first session (MFTEnumEx is slow and this runs before ServerHello).
        encoder::available(Codec::Hevc)
    }

    fn hevc444_available(&self) -> bool {
        find_output(None).is_ok_and(|o| encodes_444(&o))
    }

    fn displays(&self) -> Option<Vec<MacDisplay>> {
        Some(self.displays.borrow_mut().list())
    }

    fn capture_current(&self, p: &Pipe) -> bool {
        p.out.matches_display(&self.displays.borrow(), p.display)
    }

    fn device(&self, display: Option<u32>) -> Option<String> {
        self.displays.borrow().device(display?)
    }

    fn output(&self) -> Result<OutputInfo, String> {
        find_output(None).map(|o| info(&o)).map_err(|e| hr(&e))
    }

    fn screen(&self) -> Screen {
        desktop::screen()
    }

    fn knows_screen(&self, said: Screen) -> bool {
        said != Screen::Desktop || desktop::says_locked()
    }

    fn pipeline(&self, display: Option<u32>) -> Result<Pipe, String> {
        let mut d = self.displays.borrow_mut();
        let r = Pipe::new(self.pointer.clone(), display, &d);
        // Capture often starts again because a display's mode changed: look closely next time.
        d.forget();
        r
    }

    fn more(&self) -> Option<More> {
        Some(More { streams: 7, pixels_per_second: || if encoder::in_graphics_card() { More::GRAPHICS_CARD } else { More::on_the_processor() } })
    }

    fn another(&self, display: u32) -> Option<Capture<Pipe>> {
        // The pointer thread asks Windows itself while there are several displays.
        let pointer = Arc::new(CursorShared::new(PxRect { left: 0, top: 0, right: 1, bottom: 1 }));
        Some(Box::new(move || {
            crate::win::use_physical_pixels();
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            // Windows gives its displays new names when one comes or goes; the id stays.
            let mut d = Displays::default();
            d.list();
            Pipe::new(pointer.clone(), Some(display), &d)
        }))
    }

    fn input(&self, out: &OutputInfo) -> Injector {
        Injector::new(out.rect)
    }

    fn cursor(&self, tx: Sender, out: &OutputInfo, scale: f32) -> Result<Cursor, String> {
        *self.pointer.output.lock().unwrap() = out.rect;
        Ok(Cursor::start(tx, self.pointer.clone(), scale))
    }

    fn clipboard(&self, sync: crate::host::clipboard::ClipSync) -> Result<Option<super::clipboard::Clipboard>, String> {
        super::clipboard::Clipboard::start(sync).map(Some)
    }

    fn lock(&self) -> crate::lock::Ask {
        Box::new(super::desktop::lock)
    }

    fn files(&self) -> Option<Arc<dyn crate::host::files::FileDesk>> {
        Some(Arc::new(super::files::Desk))
    }

    fn pads(&self) -> Option<Arc<dyn crate::host::pads::PadDesk>> {
        Some(Arc::new(super::pads::Bus))
    }

    #[cfg(any(test, feature = "secure-screens"))]
    fn broker(&self) -> Option<Arc<dyn crate::secure::agent::Broker>> {
        Some(Arc::new(crate::secure::win::agent::Here))
    }

    fn power(&self) -> Option<Arc<dyn crate::host::power::PowerDesk>> {
        Some(Arc::new(super::power::Desk))
    }

    fn sound(&self, out: crate::host::audio::AudioOut) -> Result<Option<super::sound::Sound>, String> {
        super::sound::Sound::start(out).map(Some)
    }
}

fn info(o: &Output) -> OutputInfo {
    OutputInfo { name: format!("{} on {}", o.device_name, o.adapter_name), rect: o.geometry.rect, scale: o.geometry.scale() }
}

/// Whether the card that drives `o` encodes HEVC 4:4:4. Asked of the card once per process.
fn encodes_444(o: &Output) -> bool {
    static KNOWN: Mutex<Vec<((i32, u32), bool)>> = Mutex::new(Vec::new());
    if !unsafe { o.adapter.GetDesc1() }.is_ok_and(|d| d.VendorId == NVIDIA) {
        return false;
    }
    let card = (o.luid.HighPart, o.luid.LowPart);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = known.iter().find(|k| k.0 == card) {
        return k.1;
    }
    let answer = Device::new(&o.adapter).map_err(|e| NoSharp::Failed(hr(&e))).and_then(|d| nvenc::available(&d.device));
    let yes = match answer {
        Ok(yes) => yes,
        // All sessions taken: there is an encoder, and one may be free when it is needed.
        Err(NoSharp::Busy(_)) => return true,
        Err(NoSharp::Failed(e)) => {
            crate::host::log(&format!("encoder: no 4:4:4 on {} ({e})", o.adapter_name));
            false
        }
    };
    known.push((card, yes));
    yes
}

/// What turns the captured picture into the encoder's input.
enum Input {
    /// 4:2:0 only.
    Fast(Converter),
    /// Both, with the same colors.
    Both(YuvConverter),
}

impl Input {
    fn nv12(&mut self, src: &ID3D11Texture2D) -> WinResult<ID3D11Texture2D> {
        match self {
            Input::Fast(c) => c.convert(src),
            Input::Both(c) => c.nv12(src),
        }
    }
}

/// One sharp picture of about `limit` bytes at most, with an encoder just for it: that takes a few milliseconds
/// more, and between two of them its session is free for other displays and programs.
pub(super) fn sharp_picture(dev: &Device, ayuv: &ID3D11Texture2D, (width, height): (u32, u32), quantizer: &mut Quantizer, limit: usize) -> Result<Vec<u8>, NoSharp> {
    let settings = Settings { chroma444: true, width, height, fps: 60, rate: Rate::Quantizer(quantizer.get()), preset: SHARP_PRESET };
    let mut enc = Nvenc::new(&dev.device, settings)?;
    let first = enc.encode(ayuv, true)?;
    if !quantizer.result(first.len(), limit) {
        return Ok(first);
    }
    enc.set_rate(Rate::Quantizer(quantizer.get()))?;
    let second = enc.encode(ayuv, true)?;
    quantizer.result(second.len(), limit);
    Ok(second)
}
/// Capture → convert → encode objects for the current output.
struct Pipe {
    out: Output,
    geometry_checked: Instant,
    dev: Device,
    dup: Duplicator,
    conv: Option<Input>,
    /// The size of the captured picture that `conv` was made for, and of what it makes.
    from: (u32, u32),
    to: (u32, u32),
    enc: Option<Encoder>,
    /// Sharp mode: in place of `enc`. The flag: it made its first keyframe.
    stream: Option<(Nvenc, bool)>,
    /// Hybrid mode: what sharp pictures need to stay within their size, and a finished one.
    quantizer: Quantizer,
    made: Option<Vec<u8>>,
    /// Runtime failures per encoder on this capture device (repeat offenders tried last).
    encoder_failures: EncoderFailures,
    pointer: Arc<CursorShared>,
    /// See `Pipeline::merged`.
    merged: u32,
    /// The captured display's id in the list the viewer has.
    display: Option<u32>,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.pointer.set_dxgi(false);
    }
}

impl Pipe {
    fn new(pointer: Arc<CursorShared>, display: Option<u32>, displays: &Displays) -> Result<Pipe, String> {
        let device = display.map(|id| displays.device(id).ok_or("the display is gone")).transpose()?;
        let out = find_output(device.as_deref()).map_err(|e| format!("no output: {}", hr(&e)))?;
        let display = display.or_else(|| displays.id(&out.device_name));
        if !out.matches_display(displays, display) {
            return Err("the display changed during capture setup".into());
        }
        let dev = Device::new(&out.adapter).map_err(|e| format!("D3D11 device: {}", hr(&e)))?;
        let dup = Duplicator::new(&dev, &out).map_err(|e| {
            // What Windows says there (see `capture`).
            let why = if e.code() == E_ACCESSDENIED { " (the secure desktop — UAC prompt, lock or sign-in screen — can't be captured)" } else { "" };
            format!("Desktop Duplication: {}{why}", hr(&e))
        })?;
        // Rotated outputs: the cursor thread polls GetCursorInfo instead.
        pointer.set_dxgi(matches!(out.geometry.rotation, DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED));
        Ok(Pipe {
            display,
            out,
            geometry_checked: Instant::now(),
            dev,
            dup,
            conv: None,
            from: (0, 0),
            to: (0, 0),
            enc: None,
            stream: None,
            quantizer: Quantizer::default(),
            made: None,
            encoder_failures: EncoderFailures::default(),
            pointer,
            merged: 0,
        })
    }

    /// The encoder failed while streaming: re-create it. After repeated failures it is tried
    /// after the others (`EncoderFailures`).
    fn encoder_failed(&mut self, what: &str, e: &windows::core::Error) -> Fault {
        let Some(enc) = self.enc.take() else { return Fault::Encoder(format!("{what} failed ({}); re-creating it", hr(e))) };
        let n = self.encoder_failures.record(&enc.name, enc.created.elapsed());
        let next = if n >= EncoderFailures::DEMOTE_AFTER { "trying other encoders first" } else { "re-creating it" };
        Fault::Encoder(format!("{what} failed on {} ({}); {next}", enc.name, hr(e)))
    }

    /// The video processor failed: rebuild it (and the encoder, which reads its textures), without
    /// holding it against the encoder.
    fn converter_failed(&mut self, e: &windows::core::Error) -> Fault {
        self.conv = None;
        self.enc = None;
        self.stream = None;
        Fault::Encoder(format!("video processor failed ({}); re-creating it", hr(e)))
    }

    /// Idle: if the encoder still holds an input, submits the last
    /// picture again so it comes out (some encoders keep one input until the next arrives).
    fn flush_encoder(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), Fault> {
        let (Some(conv), Some(enc), Some(src)) = (self.conv.as_mut(), self.enc.as_mut(), self.dup.frame.clone()) else { return Ok(()) };
        if !enc.flush_due() {
            return Ok(());
        }
        match enc.reserve(MAX_IN_FLIGHT, Duration::ZERO) {
            Ok(true) => {}
            Ok(false) => return Ok(()), // poll notices a real stall
            Err(e) => return Err(self.encoder_failed("encoder", &e)),
        }
        let nv12 = match conv.nv12(&src) {
            Ok(t) => t,
            Err(e) => return Err(self.converter_failed(&e)),
        };
        match enc.encode_filler(&nv12) {
            Ok(frames) => out.extend(frames.into_iter().flatten()),
            Err(e) => return Err(self.encoder_failed("encode", &e)),
        }
        Ok(())
    }

    /// What the encoder finished meanwhile. Also notices one that stopped producing output.
    fn poll_encoder(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), Fault> {
        match self.enc.as_mut().map(|e| e.poll()) {
            Some(Ok(late)) => out.extend(late),
            Some(Err(e)) => return Err(self.encoder_failed("encoder", &e)),
            None => {}
        }
        Ok(())
    }

    /// Sharp mode: one frame of the 4:4:4 stream.
    fn encode_stream(&mut self, keyframe: bool, capture_us: u64, request_gen: u64) -> Result<Option<EncodedFrame>, Fault> {
        let (Some(Input::Both(conv)), Some((enc, started)), Some(src)) = (self.conv.as_mut(), self.stream.as_mut(), self.dup.frame.clone()) else { return Ok(None) };
        let ayuv = match conv.ayuv(&src) {
            Ok(t) => t,
            Err(e) => return Err(self.converter_failed(&e)),
        };
        let keyframe = keyframe || !*started;
        match enc.encode(&ayuv, keyframe) {
            Ok(data) => {
                *started = true;
                Ok(Some(EncodedFrame { data, keyframe, refresh: false, capture_us, request_gen }))
            }
            Err(NoSharp::Busy(e) | NoSharp::Failed(e)) => {
                self.stream = None;
                Err(Fault::Encoder(format!("NVENC failed ({e}); re-creating it")))
            }
        }
    }
}

impl Pipeline for Pipe {
    fn output(&self) -> OutputInfo {
        info(&self.out)
    }

    fn display(&self) -> Option<u32> {
        self.display
    }

    fn configure(&mut self, p: &EncodeParams) -> Result<(), Fault> {
        (self.enc, self.stream, self.quantizer, self.made) = (None, None, Quantizer::default(), None);
        (self.from, self.to) = ((self.dup.tex_w, self.dup.tex_h), (p.width, p.height));
        let (d, c, (w, h), turned) = (&self.dev.device, &self.dev.context, self.from, self.dup.rotation);
        let conv = match p.mode {
            Mode::Fast if self.dev.manager.is_some() => Converter::new(d, c, w, h, p.width, p.height, turned, Target::Nv12).map(Input::Fast),
            // Never more NV12 textures in the encoder than the ring has besides the next one.
            _ => YuvConverter::new(d, c, w, h, p.width, p.height, turned, MAX_IN_FLIGHT + 1).map(Input::Both),
        };
        self.conv = Some(conv.map_err(|e| Fault::Lost(format!("video processor: {}", hr(&e))))?);
        if p.mode == Mode::Sharp {
            let settings = Settings { chroma444: true, width: p.width, height: p.height, fps: p.fps, rate: Rate::Stream(p.kbps), preset: STREAM_PRESET };
            let enc = Nvenc::new(&self.dev.device, settings).map_err(|(NoSharp::Busy(e) | NoSharp::Failed(e))| Fault::Encoder(e))?;
            crate::host::log(&format!("encoder: NVENC HEVC 4:4:4 {}x{} @{} fps, {} kbps", p.width, p.height, p.fps, p.kbps));
            self.stream = Some((enc, false));
            return Ok(());
        }
        let avoid = &self.encoder_failures.avoid();
        let enc = Encoder::new(&self.dev, p.codec, p.width, p.height, p.fps, p.kbps, Some(self.out.luid), avoid).map_err(|e| Fault::Encoder(hr(&e)))?;
        self.enc = Some(enc);
        Ok(())
    }

    fn set_bitrate(&mut self, kbps: u32) -> bool {
        match &mut self.stream {
            Some((enc, _)) => enc.set_rate(Rate::Stream(kbps)).is_ok(),
            None => self.enc.as_mut().is_some_and(|e| e.set_bitrate(kbps)),
        }
    }

    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, Fault> {
        let timeout = self.enc.as_ref().map_or(timeout, |e| e.capture_wait(timeout));
        // Whole milliseconds, rounded up; 0 only collects an update that is already there.
        let r = self.dup.acquire(timeout.as_micros().div_ceil(1000) as u32).map_err(|e| Fault::Lost(hr(&e)))?;
        // Invalidate the old surface even when geometry makes us return early.
        if r.updated {
            if let Some(enc) = &mut self.enc {
                enc.captured();
            }
        }
        let resized = r.updated && self.conv.is_some() && self.from != (self.dup.tex_w, self.dup.tex_h);
        if resized || self.geometry_checked.elapsed() >= GEOMETRY_RECHECK {
            self.geometry_checked = Instant::now();
            if self.out.geometry_changed() {
                return Err(Fault::Moved); // refresh input, cursor and video together, before using this pointer update
            }
        }
        if r.pointer_pos.is_some() || r.pointer_shape.is_some() {
            let rect = self.out.geometry.rect;
            let pos = r.pointer_pos.map(|q| (q.x.saturating_add(rect.left), q.y.saturating_add(rect.top), q.visible));
            self.pointer.dxgi_update(pos, r.pointer_shape);
        }
        if !r.updated {
            return Ok(None);
        }
        self.merged = r.merged;
        let us = now_us();
        if resized {
            self.conv = None;
            return Err(Fault::Resized(us));
        }
        Ok(Some(us))
    }

    fn merged(&self) -> u32 {
        self.merged
    }

    fn changed(&self) -> Option<Vec<Rect>> {
        self.dup.changed().map(|c| scaled(c, self.from, self.to))
    }

    fn encode(&mut self, keyframe: bool, capture_us: u64, request_gen: u64, out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault> {
        if self.stream.is_some() {
            let start = Instant::now();
            let frame = self.encode_stream(keyframe, capture_us, request_gen)?;
            return Ok(frame.map(|f| {
                out.push(f);
                start
            }));
        }
        let (Some(conv), Some(enc), Some(src)) = (self.conv.as_mut(), self.enc.as_mut(), self.dup.frame.clone()) else { return Ok(None) };
        // The next NV12 texture of the ring must not still be in the encoder.
        match enc.reserve(MAX_IN_FLIGHT, RESERVE_WAIT) {
            Ok(true) => {}
            // Still busy: collect what came out meanwhile.
            Ok(false) => return self.poll_encoder(out).map(|()| None),
            Err(e) => return Err(self.encoder_failed("encoder", &e)),
        }
        let start = Instant::now();
        let nv12 = match conv.nv12(&src) {
            Ok(t) => t,
            Err(e) => return Err(self.converter_failed(&e)),
        };
        match enc.encode(&nv12, keyframe, capture_us, request_gen) {
            Ok(Some(frames)) => {
                out.extend(frames);
                Ok(Some(start))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(self.encoder_failed("encode", &e)),
        }
    }

    fn idle(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), Fault> {
        // An encoder that keeps its last input until the next one gets the same picture again, or
        // the viewer would keep the previous picture until the screen changes.
        self.poll_encoder(out)?;
        self.flush_encoder(out)
    }

    fn refresh(&mut self, out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault> {
        let Some(enc) = &mut self.enc else { return Ok(None) };
        let start = Instant::now();
        match enc.refresh() {
            Ok(Some(frames)) => {
                out.extend(frames);
                Ok(Some(start))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(self.encoder_failed("refresh", &e)),
        }
    }

    /// Here it is made at once: a few milliseconds, in which the screen is still.
    fn sharpen(&mut self, limit: usize) -> Result<(), NoSharp> {
        let (Some(Input::Both(conv)), Some(src)) = (self.conv.as_mut(), self.dup.frame.clone()) else { return Err(NoSharp::Failed("no picture".into())) };
        let ayuv = conv.ayuv(&src).map_err(|e| NoSharp::Failed(hr(&e)))?;
        self.made = Some(sharp_picture(&self.dev, &ayuv, self.to, &mut self.quantizer, limit)?);
        Ok(())
    }

    fn sharpened(&mut self) -> Result<Option<Vec<u8>>, NoSharp> {
        Ok(self.made.take())
    }
}

/// Why capture can't start now, if it can't.
#[cfg(test)]
pub(super) fn capture_error() -> Option<String> {
    Windows::new().pipeline(None).err()
}

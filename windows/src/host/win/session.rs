//! The Windows half of a streaming session (`host::session`): Desktop Duplication → video processor
//! (scale + NV12) → Media Foundation encoder, with SendInput and the pointer next to it.
//!
//! - The pointer comes with the duplication frames and goes to the cursor thread
//!   (`CursorShared::dxgi_update`).
//! - An encoder that fails at runtime is re-created; the failed one is tried last from then on
//!   (until the capture device is re-created), so a broken GPU encoder isn't picked again and again.
//! - The 1 ms system timer resolution is requested while a session streams (and only then).

use super::capture::{find_output, Device, Duplicator, Output};
use super::convert::{Converter, MAX_IN_FLIGHT};
use super::cursor::{Cursor, CursorShared};
use super::desktop;
use super::displays::Displays;
use super::encoder::{self, Encoder};
use super::hr;
use super::inject::Injector;
use crate::host::auth::Authed;
use crate::host::input::PxRect;
use crate::host::screen::Screen;
use crate::host::session::{Capture, EncodeParams, EncodedFrame, Fault, More, OutputInfo, Pipeline, Platform, SessionOpts};
use crate::host::video::EncoderFailures;
use crate::net::Sender;
use crate::protocol::{Codec, HostType, MacDisplay};
use crate::util::now_us;
use std::cell::RefCell;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED};

/// How long to wait for the encoder to give back an NV12 texture before trying later.
const RESERVE_WAIT: Duration = Duration::from_millis(50);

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

    fn displays(&self) -> Option<Vec<MacDisplay>> {
        Some(self.displays.borrow_mut().list())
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

    fn pipeline(&self, display: Option<u32>) -> Result<Pipe, String> {
        let mut d = self.displays.borrow_mut();
        let device = display.and_then(|id| d.device(id));
        let r = Pipe::new(self.pointer.clone(), device.as_deref(), &d);
        // Capture often starts again because a display's mode changed: look closely next time.
        d.forget();
        r.map_err(|e| format!("{e} (the secure desktop — UAC prompt, lock or sign-in screen — can't be captured)"))
    }

    fn more(&self) -> Option<More> {
        Some(More { streams: 7, pixels_per_second: || if encoder::in_graphics_card() { More::GRAPHICS_CARD } else { More::on_the_processor() } })
    }

    fn another(&self, display: u32) -> Option<Capture<Pipe>> {
        // The pointer thread asks Windows itself while there are several displays.
        let pointer = Arc::new(CursorShared::new(PxRect { left: 0, top: 0, right: 1, bottom: 1 }));
        Some(Box::new(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            // Windows gives its displays new names when one comes or goes; the id stays.
            let mut d = Displays::default();
            d.list();
            let device = d.device(display).ok_or("the display is gone")?;
            let p = Pipe::new(pointer.clone(), Some(&device), &d)?;
            if p.display != Some(display) {
                return Err("the display is gone".into());
            }
            Ok(p)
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
    OutputInfo { name: format!("{} on {}", o.device_name, o.adapter_name), rect: o.rect, scale: o.dpi_scale() }
}

/// Capture → convert → encode objects for the current output.
struct Pipe {
    out: Output,
    dev: Device,
    dup: Duplicator,
    conv: Option<Converter>,
    enc: Option<Encoder>,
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
    fn new(pointer: Arc<CursorShared>, device: Option<&str>, displays: &Displays) -> Result<Pipe, String> {
        let out = find_output(device).map_err(|e| format!("no output: {}", hr(&e)))?;
        let dev = Device::new(&out.adapter).map_err(|e| format!("D3D11 device: {}", hr(&e)))?;
        let dup = Duplicator::new(&dev, &out).map_err(|e| format!("Desktop Duplication: {}", hr(&e)))?;
        // Rotated outputs: the cursor thread polls GetCursorInfo instead.
        pointer.set_dxgi(matches!(out.rotation, DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED));
        let display = displays.id(&out.device_name);
        Ok(Pipe { display, out, dev, dup, conv: None, enc: None, encoder_failures: EncoderFailures::default(), pointer, merged: 0 })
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
        Fault::Encoder(format!("video processor failed ({}); re-creating it", hr(e)))
    }

    /// Idle: if the encoder still holds an input after `encoder::FLUSH_AFTER`, submits the last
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
        let nv12 = match conv.convert(&src) {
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
}

impl Pipeline for Pipe {
    fn output(&self) -> OutputInfo {
        info(&self.out)
    }

    fn display(&self) -> Option<u32> {
        self.display
    }

    fn configure(&mut self, p: &EncodeParams) -> Result<(), Fault> {
        self.enc = None;
        self.conv = Some(
            Converter::new(&self.dev.device, &self.dev.context, self.dup.tex_w, self.dup.tex_h, p.width, p.height, self.dup.rotation)
                .map_err(|e| Fault::Lost(format!("video processor: {}", hr(&e))))?,
        );
        let avoid = &self.encoder_failures.avoid();
        let enc = Encoder::new(&self.dev, p.codec, p.width, p.height, p.fps, p.kbps, Some(self.out.luid), avoid).map_err(|e| Fault::Encoder(hr(&e)))?;
        self.enc = Some(enc);
        Ok(())
    }

    fn set_bitrate(&mut self, kbps: u32) -> bool {
        self.enc.as_mut().is_some_and(|e| e.set_bitrate(kbps))
    }

    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, Fault> {
        // Whole milliseconds, rounded up; 0 only collects an update that is already there.
        let r = self.dup.acquire(timeout.as_micros().div_ceil(1000) as u32).map_err(|e| Fault::Lost(hr(&e)))?;
        if r.pointer_pos.is_some() || r.pointer_shape.is_some() {
            let pos = r.pointer_pos.map(|q| (q.x.saturating_add(self.out.rect.left), q.y.saturating_add(self.out.rect.top), q.visible));
            self.pointer.dxgi_update(pos, r.pointer_shape);
        }
        if !r.updated {
            return Ok(None);
        }
        self.merged = r.merged;
        let us = now_us();
        if self.conv.as_ref().is_some_and(|c| (c.in_w, c.in_h) != (self.dup.tex_w, self.dup.tex_h)) {
            if self.out.geometry_changed() {
                return Err(Fault::Moved); // refresh desktop coordinates for input, cursor and video size
            }
            self.conv = None;
            return Err(Fault::Resized(us));
        }
        Ok(Some(us))
    }

    fn merged(&self) -> u32 {
        self.merged
    }

    fn encode(&mut self, keyframe: bool, capture_us: u64, request_gen: u64, out: &mut Vec<EncodedFrame>) -> Result<Option<Instant>, Fault> {
        let (Some(conv), Some(enc), Some(src)) = (self.conv.as_mut(), self.enc.as_mut(), self.dup.frame.clone()) else { return Ok(None) };
        // The next NV12 texture of the ring must not still be in the encoder.
        match enc.reserve(MAX_IN_FLIGHT, RESERVE_WAIT) {
            Ok(true) => {}
            // Still busy: collect what came out meanwhile.
            Ok(false) => return self.poll_encoder(out).map(|()| None),
            Err(e) => return Err(self.encoder_failed("encoder", &e)),
        }
        let start = Instant::now();
        let nv12 = match conv.convert(&src) {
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
        self.flush_encoder(out)?;
        self.poll_encoder(out)
    }
}

/// Why capture can't start now, if it can't.
#[cfg(test)]
pub(super) fn capture_error() -> Option<String> {
    Windows::new().pipeline(None).err()
}

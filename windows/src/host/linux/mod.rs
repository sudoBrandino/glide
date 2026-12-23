//! The Linux host's side of a session (docs/design/LINUX.md): screen and cursor capture through the
//! desktop's Wayland protocols, encoding through FFmpeg, and input through virtual devices.
//! Hyprland first (Omarchy); GNOME and KDE need the portals instead.

mod capture;
mod cursor;
mod encode;
mod hyprland;
mod inject;
mod wl;

use super::session::{EncodeParams, EncodedFrame, Fault, OutputInfo, Pipeline, Platform};
use crate::net::Sender;
use crate::protocol::Codec;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

/// Who shows the cursor: the video (the desktop draws it into the picture) or the viewer, never both.
/// The viewer's has less delay, but needs the cursor's picture: Hyprland up to at least 0.57.2
/// delivers only blank ones (hyprwm/Hyprland#15895), and when it draws the cursor itself, captures
/// always contain it. So a session starts with the cursor in the video, and changes over once a
/// picture arrived.
pub struct CursorMode {
    /// The cursor task has what the viewer needs. Set by it, followed by the capture.
    viewer_can: AtomicBool,
    /// The captured pictures contain the cursor. Set by the capture.
    in_video: AtomicBool,
}

/// One session on this desktop.
pub struct Linux {
    cursor: Arc<CursorMode>,
}

impl Linux {
    pub fn new() -> Linux {
        Linux { cursor: Arc::new(CursorMode { viewer_can: AtomicBool::new(false), in_video: AtomicBool::new(true) }) }
    }
}

impl Default for Linux {
    fn default() -> Linux {
        Linux::new()
    }
}

impl Platform for Linux {
    type Pipeline = SoftwarePipeline;
    type Input = inject::Injector;
    type Cursor = cursor::Cursor;

    fn hevc_available(&self) -> bool {
        false // software encoding is H.264 only: HEVC is too slow
    }

    fn output(&self) -> Result<OutputInfo, String> {
        Ok(wl::Setup::new()?.output.info())
    }

    fn pipeline(&self) -> Result<SoftwarePipeline, String> {
        Ok(SoftwarePipeline { capture: capture::Capture::new(self.cursor.clone())?, encoder: None })
    }

    fn input(&self, _: &OutputInfo) -> inject::Injector {
        inject::Injector::new()
    }

    fn cursor(&self, tx: Sender, out: &OutputInfo, scale: f32) -> Result<cursor::Cursor, String> {
        cursor::Cursor::start(tx, out, scale, self.cursor.clone())
    }
}

/// Shared-memory capture and software encoding.
pub struct SoftwarePipeline {
    capture: capture::Capture,
    encoder: Option<encode::Encoder>,
}

impl Pipeline for SoftwarePipeline {
    fn output(&self) -> OutputInfo {
        self.capture.output.info()
    }

    fn configure(&mut self, p: &EncodeParams) -> Result<Codec, String> {
        self.encoder = None;
        let p = EncodeParams { codec: Codec::H264, ..*p };
        let e = encode::Encoder::new(self.capture.format(), self.capture.size(), &p)?;
        super::log(&format!("encoder: {} {}x{} at {} kbps, {} fps", e.name, p.width, p.height, p.kbps, p.fps));
        self.encoder = Some(e);
        Ok(Codec::H264)
    }

    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, Fault> {
        self.capture.acquire(timeout).map_err(Fault::Lost)
    }

    fn encode(&mut self, keyframe: bool, capture_us: u64, request_gen: u64) -> Result<Option<Vec<EncodedFrame>>, Fault> {
        let (Some(e), Some(b)) = (self.encoder.as_mut(), self.capture.front()) else { return Ok(None) };
        e.encode(b.pixels(), b.stride(), keyframe, capture_us, request_gen).map(Some).map_err(Fault::Encoder)
    }

    fn idle(&mut self) -> Result<Vec<EncodedFrame>, Fault> {
        self.encoder.as_mut().map_or(Ok(Vec::new()), |e| e.collect().map_err(Fault::Encoder))
    }
}

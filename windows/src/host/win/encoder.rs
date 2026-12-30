//! Media Foundation video encoder MFT (H.264 always; HEVC when the viewer decodes it and an
//! encoder exists), fed NV12 D3D11 textures.
//!
//! - Hardware MFTs (`MFT_ENUM_FLAG_HARDWARE`, the GPU's encoder) on the capture adapter
//!   (`MFT_ENUM_ADAPTER_LUID`; encoders known to sit on another adapter are skipped: they can't
//!   read the capture device's textures), then the synchronous software MFT (Microsoft's), fed
//!   system-memory NV12 read back from the texture. Encoders that failed at runtime earlier in the
//!   session (`avoid`) are tried last, so a broken GPU encoder isn't picked again and again.
//! - Hardware MFTs are asynchronous: unlocked with `MF_TRANSFORM_ASYNC_UNLOCK` and driven by
//!   METransformNeedInput / METransformHaveOutput events, read with a blocking `GetEvent(0)` on a
//!   small event thread and handed over a channel, so the video thread wakes the moment the GPU is
//!   done (no sleep polling) yet can still give up after a deadline. Every event's status is
//!   checked; MEError or a failed event is an encoder failure.
//! - Inputs in flight are tracked (`in_flight`): the caller converts into a new NV12 texture only
//!   after `reserve` confirmed the ring has a free slot and the encoder asked for input. Some
//!   encoders keep the last input until the next one arrives: once an input has waited
//!   long enough, `flush_due` asks the caller to submit the same picture again (a filler) to
//!   push it out. Only an input held `STALL` without output (fillers aside) fails the encoder.
//! - Output starts with the first keyframe a viewer can start from: anything a new encoder emits
//!   before it is dropped (the viewer still has the previous encoder's parameter sets).
//! - An MFT whose event thread doesn't stop at shutdown (no working `IMFShutdown`) is leaked once
//!   and never created again in this process.
//! - `CODECAPI_AVLowLatencyMode`, no B-frames, CBR at the given bitrate, a long GOP (keyframes on
//!   demand with `CODECAPI_AVEncVideoForceKeyFrame`). Sample times count frames (1/fps apart), not
//!   wall-clock time, so CBR rate control isn't thrown off by idle gaps; each output carries the
//!   capture time of the input it came from.
//! - Output is Annex-B with 4-byte start codes; keyframes get the parameter sets cached from an
//!   earlier in-band keyframe or `MF_MT_MPEG_SEQUENCE_HEADER` if the encoder didn't put them
//!   in-band (`video::prepare_access_unit_cow`). A keyframe still without a complete set isn't
//!   marked as one (a viewer couldn't start from it), and repeated ones fail the encoder.

use super::capture::Device;
use super::hr;
use crate::host::log;
use crate::host::session::EncodedFrame;
use crate::host::video::{extract_parameter_sets, has_parameter_sets, is_keyframe, normalize_annexb, prepare_access_unit_cow};
use crate::protocol::Codec;
#[path = "encoder_state.rs"]
mod state;
use state::{contains_picture, nv12_layout, output_wait, InFlight, InFlightQueue, InputKind, NotedOnce, Refinements};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{Interface, Result, GUID, HRESULT, PWSTR};
use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, LUID};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

/// An input held this long without any output (fillers aside): the encoder is stuck.
const STALL: Duration = Duration::from_millis(1500);
/// How long `encode` waits for the encoder to ask for input.
const NEED_INPUT_WAIT: Duration = Duration::from_millis(500);
/// Keyframes in a row without usable parameter sets before the encoder counts as broken.
const MAX_BAD_KEYFRAMES: u32 = 3;

/// What the event thread reports.
enum Ev {
    NeedInput,
    HaveOutput,
    Other,
    /// MEError, a failed event status, or GetEvent failing (MF_E_SHUTDOWN included).
    Failed(HRESULT, &'static str),
}

struct SendGen(IMFMediaEventGenerator);
// The MFT's event generator is free-threaded (MTA); only the event thread calls GetEvent.
unsafe impl Send for SendGen {}

/// The async MFT's event thread: blocks in `GetEvent(0)` and forwards each event.
struct Events {
    rx: mpsc::Receiver<Ev>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Events {
    fn start(generator: IMFMediaEventGenerator) -> Result<Events> {
        let (tx, rx) = mpsc::channel();
        let g = SendGen(generator);
        let thread = std::thread::Builder::new()
            .name("glide-mft-events".into())
            .spawn(move || {
                let g = g;
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                }
                loop {
                    let ev = match unsafe { g.0.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) } {
                        Ok(e) => classify(&e),
                        Err(e) => Ev::Failed(e.code(), "GetEvent failed"),
                    };
                    let last = matches!(ev, Ev::Failed(..));
                    if tx.send(ev).is_err() || last {
                        break;
                    }
                }
            })
            .map_err(|e| windows::core::Error::new(E_FAIL, format!("encoder event thread: {e}")))?;
        Ok(Events { rx, thread: Some(thread) })
    }

    /// After the MFT was shut down (GetEvent then fails): wait briefly for the thread to end.
    /// If it doesn't, the MFT (`name`) is leaked with it and never created again.
    fn finish(&mut self, name: &str) {
        let until = Instant::now() + Duration::from_millis(500);
        loop {
            match self.rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if let Some(t) = self.thread.take() {
                        let _ = t.join();
                    }
                    return;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // An MFT without a working IMFShutdown: the thread stays blocked in GetEvent
                    // and keeps the MFT alive. Leak it once, not on every re-create.
                    log(&format!("encoder: {name}: event thread didn't stop at shutdown; leaving it and not using {name} again"));
                    leaked().lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string());
                    return;
                }
            }
        }
    }
}

/// Encoders whose MFT and event thread were leaked (see `Events::finish`).
fn leaked() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static LEAKED: OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    LEAKED.get_or_init(Default::default)
}

fn classify(e: &IMFMediaEvent) -> Ev {
    unsafe {
        let Ok(t) = e.GetType() else { return Ev::Failed(E_FAIL, "event without a type") };
        let status = e.GetStatus().unwrap_or(windows::Win32::Foundation::S_OK);
        if t == MEError.0 as u32 {
            return Ev::Failed(if status.is_err() { status } else { E_FAIL }, "encoder reported MEError");
        }
        if status.is_err() {
            return Ev::Failed(status, "encoder event failed");
        }
        if t == METransformNeedInput.0 as u32 {
            Ev::NeedInput
        } else if t == METransformHaveOutput.0 as u32 {
            Ev::HaveOutput
        } else {
            Ev::Other
        }
    }
}

fn subtype(c: Codec) -> GUID {
    if c == Codec::Hevc {
        MFVideoFormat_HEVC
    } else {
        MFVideoFormat_H264
    }
}

unsafe fn get_string(a: &IMFAttributes, key: &GUID) -> Option<String> {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    if a.GetAllocatedString(key, &mut p, &mut len).is_ok() && !p.is_null() {
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    } else {
        None
    }
}

struct Candidate {
    name: String,
    hardware: bool,
    /// Some(true) = on the capture adapter, Some(false) = another adapter, None = unknown.
    same_adapter: Option<bool>,
    act: IMFActivate,
}

fn enumerate(codec: Codec, flags: MFT_ENUM_FLAG, hardware: bool, luid: Option<LUID>) -> Vec<Candidate> {
    let mut out = Vec::new();
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
        let mut pp: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut pp, &mut n).is_err() || pp.is_null() {
            return out;
        }
        for slot in std::slice::from_raw_parts_mut(pp, n as usize) {
            if let Some(act) = slot.take() {
                let Ok(attrs) = act.cast::<IMFAttributes>() else { continue };
                let name = get_string(&attrs, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_else(|| "?".into());
                let same_adapter = match (luid, attrs.GetUINT64(&MFT_ENUM_ADAPTER_LUID)) {
                    (Some(l), Ok(v)) => Some(v == (((l.HighPart as u32 as u64) << 32) | l.LowPart as u64)),
                    _ => None,
                };
                out.push(Candidate { name, hardware, same_adapter, act });
            }
        }
        CoTaskMemFree(Some(pp as *const c_void));
    }
    // Encoders on the capture adapter first, unknown next, other adapters last (stable).
    out.sort_by_key(|c| match c.same_adapter {
        Some(true) => 0,
        None => 1,
        Some(false) => 2,
    });
    out
}

/// Whether any encoder (hardware or software) for `codec` is registered. A yes is cached per
/// process (`MFTEnumEx` is slow, and sessions ask before their ServerHello); a no is asked again
/// next time (Media Foundation may not have been ready, or a codec pack was installed since).
pub fn available(codec: Codec) -> bool {
    static HEVC: AtomicBool = AtomicBool::new(false);
    static H264: AtomicBool = AtomicBool::new(false);
    let cell = if codec == Codec::Hevc { &HEVC } else { &H264 };
    if cell.load(Ordering::Relaxed) {
        return true;
    }
    let yes = crate::win::d3d::mf_startup().is_ok()
        && (!enumerate(codec, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, true, None).is_empty()
            || !enumerate(codec, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, false, None).is_empty());
    if yes {
        cell.store(true, Ordering::Relaxed);
    }
    yes
}

/// Whether a graphics card here has an encoder. Looks only until it found one, since looking takes time.
pub fn in_graphics_card() -> bool {
    static FOUND: AtomicBool = AtomicBool::new(false);
    if FOUND.load(Ordering::Relaxed) {
        return true;
    }
    let yes = crate::win::d3d::mf_startup().is_ok() && !enumerate(Codec::H264, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, true, None).is_empty();
    FOUND.store(yes, Ordering::Relaxed);
    yes
}

/// Encoder candidates in the order to try: hardware on the capture adapter (or unknown), then
/// software; names in `avoid` (failed at runtime earlier) last. Hardware encoders known to be on
/// another adapter, and ones leaked at an earlier shutdown, are dropped.
fn candidates(codec: Codec, luid: Option<LUID>, avoid: &[String]) -> Vec<Candidate> {
    let leaked = leaked().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut v: Vec<Candidate> = enumerate(codec, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, true, luid)
        .into_iter()
        .filter(|c| {
            let other = c.same_adapter == Some(false);
            if other {
                log(&format!("encoder: skipping {} (on another GPU than the captured display)", c.name));
            }
            !other && !leaked.contains(&c.name)
        })
        .collect();
    v.extend(enumerate(codec, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, false, None));
    v.sort_by_key(|c| avoid.contains(&c.name)); // stable: keeps the order within each group
    v
}

pub struct Encoder {
    mft: IMFTransform,
    /// Async (hardware) MFTs: their event thread.
    events: Option<Events>,
    codec_api: Option<ICodecAPI>,
    pub codec: Codec,
    pub name: String,
    pub hardware: bool,
    /// When it was created (a failure after a long run counts afresh).
    pub created: Instant,
    /// Takes D3D11 textures (else system-memory NV12).
    d3d: bool,
    w: u32,
    h: u32,
    fps: u32,
    /// Async MFTs: METransformNeedInput events not yet answered.
    need_input: u32,
    /// Next sample time (100 ns units): frame count × 1/fps.
    sample_time: i64,
    /// MF_MT_MPEG_SEQUENCE_HEADER (Annex-B, 4-byte start codes).
    seq_header: Option<Vec<u8>>,
    /// Parameter sets from the latest keyframe that carried them in-band.
    inband_params: Option<Vec<u8>>,
    bad_keyframes: u32,
    /// A keyframe a viewer can start from came out; output before it is dropped.
    started: bool,
    in_flight: InFlightQueue,
    output_sample: Option<(u32, u32, IMFSample)>,
    /// Async MFTs: when `reserve` started waiting for METransformNeedInput with nothing in flight.
    input_wait: Option<Instant>,
    /// Capture time of the latest new picture. Repeats keep this timestamp.
    last_input_us: u64,
    /// The most recently written ring slot. Refreshes read it again without advancing
    /// the ring, so even a delayed refresh is protected by the normal reservation.
    last_nv12: Option<ID3D11Texture2D>,
    refinements: Refinements,
    /// Capture time of the last output (for output that matches no input).
    last_capture_us: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<ID3D11Texture2D>,
    pending: Vec<EncodedFrame>,
}

// The MFT and D3D objects are used from the session's video thread only (the event thread has
// its own reference to the event generator).
unsafe impl Send for Encoder {}

impl Encoder {
    /// `avoid`: encoder names that failed at runtime in this session (tried last).
    pub fn new(dev: &Device, codec: Codec, w: u32, h: u32, fps: u32, bitrate_kbps: u32, luid: Option<LUID>, avoid: &[String]) -> Result<Encoder> {
        crate::win::d3d::mf_startup()?;
        let mut last = windows::core::Error::new(E_FAIL, format!("no {} encoder found", codec.name()));
        for c in candidates(codec, luid, avoid) {
            match Encoder::try_create(dev, &c, codec, w, h, fps, bitrate_kbps) {
                Ok(e) => {
                    log(&format!(
                        "encoder: {} ({}, {}) {} {}x{} @{} fps, {} kbps",
                        e.name,
                        if e.hardware { "hardware" } else { "software" },
                        if e.d3d { "D3D11" } else { "system memory" },
                        codec.name(),
                        w,
                        h,
                        fps,
                        bitrate_kbps
                    ));
                    return Ok(e);
                }
                Err(e) => {
                    log(&format!("encoder: {} failed: {}", c.name, hr(&e)));
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn try_create(dev: &Device, c: &Candidate, codec: Codec, w: u32, h: u32, fps: u32, bitrate_kbps: u32) -> Result<Encoder> {
        unsafe {
            let mft: IMFTransform = c.act.ActivateObject()?;
            // Until the Encoder below owns it (its Drop shuts the MFT down), any `?` failure must
            // shut the activated MFT down too: a hardware encoder left running holds a session
            // of the GPU's limited encoder sessions until the process exits.
            let mut guard = MftShutdownGuard(Some(mft.clone()));
            let attrs = mft.GetAttributes().ok();
            let is_async = attrs.as_ref().is_some_and(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0);
            if let Some(a) = &attrs {
                if is_async {
                    a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                }
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            // Only hardware encoders read the D3D11 textures directly. Software ones get a
            // system-memory copy made in `encode`, so a sample they hold on to never references
            // an NV12 texture the converter is about to overwrite.
            let d3d = c.hardware && is_async;
            if d3d {
                let manager = dev.manager.as_ref().ok_or_else(|| windows::core::Error::new(E_NOTIMPL, "the display's graphics have no video support"))?;
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            }
            let codec_api = mft.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                let set = |g: &GUID, v: VARIANT, what: &str| {
                    if let Err(e) = api.SetValue(g, &v) {
                        log(&format!("encoder: {}: {what} not supported ({})", c.name, hr(&e)));
                    }
                };
                set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true), "low-latency mode");
                set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32), "CBR");
                set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bitrate_kbps.saturating_mul(1000)), "bitrate");
                // NVIDIA's HEVC MFT refuses this on every session: note it once per process.
                static NO_BFRAME_COUNT: NotedOnce = NotedOnce::new();
                if let Err(e) = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32)) {
                    if NO_BFRAME_COUNT.first(&c.name) {
                        log(&format!("encoder: {}: B-frame count 0 not supported ({}); not repeated for later sessions", c.name, hr(&e)));
                    }
                }
                set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(fps.max(1) * 120), "GOP size");
            }
            // Output type first (encoders), then NV12 input.
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            out.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            let profile = if codec == Codec::Hevc { eAVEncH265VProfile_Main_420_8.0 } else { eAVEncH264VProfile_High.0 };
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            mft.SetOutputType(0, &out, 0)?;
            let mut input = None;
            for i in 0..64 {
                match mft.GetInputAvailableType(0, i) {
                    Ok(t) if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) => {
                        input = Some(t);
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            let input = match input {
                Some(t) => t,
                None => {
                    let t = MFCreateMediaType()?;
                    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                    t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
                    t
                }
            };
            input.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
            input.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
            input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let _ = input.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            let _ = input.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            mft.SetInputType(0, &input, 0)?;
            let generator = if is_async { Some(mft.cast::<IMFMediaEventGenerator>()?) } else { None };
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            guard.disarm(); // from here on the Encoder's Drop shuts the MFT down
            let mut e = Encoder {
                mft,
                events: None,
                codec_api,
                codec,
                name: c.name.clone(),
                hardware: c.hardware,
                created: Instant::now(),
                d3d,
                w,
                h,
                fps: fps.max(1),
                need_input: 0,
                sample_time: 0,
                seq_header: None,
                inband_params: None,
                bad_keyframes: 0,
                started: false,
                in_flight: InFlightQueue::default(),
                output_sample: None,
                input_wait: None,
                last_input_us: 0,
                last_nv12: None,
                refinements: Refinements::default(),
                last_capture_us: 0,
                device: dev.device.clone(),
                context: dev.context.clone(),
                staging: None,
                pending: Vec::new(),
            };
            // Last, so an error above never leaves an event thread behind (from here on, Drop
            // shuts the MFT down, which ends the thread). Early events wait in the MFT's queue.
            if let Some(g) = generator {
                e.events = Some(Events::start(g)?);
            }
            e.refresh_sequence_header();
            Ok(e)
        }
    }

    fn refresh_sequence_header(&mut self) {
        unsafe {
            if let Ok(t) = self.mft.GetOutputCurrentType(0) {
                if let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                    let mut b = vec![0u8; n as usize];
                    if n > 0 && t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, None).is_ok() {
                        self.seq_header = Some(normalize_annexb(&b));
                    }
                }
            }
        }
    }

    /// Wraps `tex` in a sample stamped with the next frame time; returns it and its time.
    unsafe fn make_sample(&mut self, tex: &ID3D11Texture2D) -> Result<(IMFSample, i64)> {
        let buf = if self.d3d {
            let b = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
            if let Ok(b2) = b.cast::<IMF2DBuffer>() {
                if let Ok(n) = b2.GetContiguousLength() {
                    let _ = b.SetCurrentLength(n);
                }
            }
            b
        } else {
            self.read_back(tex)?
        };
        let s = MFCreateSample()?;
        s.AddBuffer(&buf)?;
        // Frame-counter time (100 ns units): rate control sees a steady 1/fps cadence however
        // long the screen sat still.
        let duration = 10_000_000 / self.fps as i64;
        let pts = self.sample_time;
        s.SetSampleTime(pts)?;
        s.SetSampleDuration(duration)?;
        self.sample_time = pts.saturating_add(duration);
        Ok((s, pts))
    }

    /// Software encoder without D3D11: NV12 texture → tightly packed system-memory NV12.
    unsafe fn read_back(&mut self, tex: &ID3D11Texture2D) -> Result<IMFMediaBuffer> {
        let (w, h) = (self.w as usize, self.h as usize);
        if self.staging.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: self.w,
                Height: self.h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut t = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
            self.staging = t;
        }
        let staging = self.staging.as_ref().unwrap();
        self.context.CopyResource(staging, tex);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let result = (|| {
            let pitch = m.RowPitch as usize;
            let (rows, size) = nv12_layout(w, h, pitch)
                .filter(|_| !m.pData.is_null())
                .ok_or_else(|| windows::core::Error::new(E_FAIL, "invalid mapped NV12 surface"))?;
            let buf = MFCreateMemoryBuffer(size)?;
            let mut dst: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut dst, None, None)?;
            if dst.is_null() {
                let _ = buf.Unlock();
                return Err(windows::core::Error::new(E_FAIL, "null NV12 destination buffer"));
            }
            for y in 0..rows {
                std::ptr::copy_nonoverlapping(m.pData.cast::<u8>().add(y * pitch), dst.add(y * w), w);
            }
            buf.Unlock()?;
            buf.SetCurrentLength(size)?;
            Ok(buf)
        })();
        self.context.Unmap(staging, 0);
        result
    }

    /// Changes the bitrate of the running encoder. False = it can't.
    pub fn set_bitrate(&mut self, kbps: u32) -> bool {
        // Hardware encoders take this between frames (it is one of the settings Windows requires them
        // to change while they run); some software ones refuse.
        self.codec_api.as_ref().is_some_and(|api| unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(kbps.saturating_mul(1000))) }.is_ok())
    }

    /// Inputs handed to the encoder whose output hasn't come out yet.
    pub fn in_flight(&self) -> usize {
        self.in_flight.pending().count()
    }

    /// Waits up to `timeout` until fewer than `max` inputs are in flight (so the caller may
    /// overwrite the next NV12 texture of its ring) and the encoder asked for input. Ok(false) =
    /// busy (nothing to do now; output comes with `poll`); Err = the encoder failed, stalled, or
    /// hasn't asked for input for `NEED_INPUT_WAIT` with nothing in flight.
    pub fn reserve(&mut self, max: usize, timeout: Duration) -> Result<bool> {
        unsafe {
            self.drain()?;
            if self.events.is_none() {
                return Ok(true); // synchronous: every input is done with when `encode` returns
            }
            let until = Instant::now() + timeout;
            while self.in_flight.span() >= max || self.need_input == 0 {
                // Even a filler is a stall if it prevents a new submission. In particular,
                // a newer output can complete out of order behind that filler.
                if self.in_flight.pending().next().is_some_and(|f| f.kind == InputKind::Filler && f.submitted.elapsed() >= STALL) {
                    return Err(windows::core::Error::new(E_FAIL, "encoder stalled on filler input"));
                }
                self.check_stall()?;
                if !self.wait(until)? {
                    if self.in_flight.span() < max && self.need_input > 0 {
                        break;
                    }
                    if self.need_input == 0 && self.in_flight.span() == 0 {
                        // Nothing in flight that could explain the silence.
                        let since = *self.input_wait.get_or_insert_with(Instant::now);
                        if since.elapsed() >= NEED_INPUT_WAIT {
                            return Err(windows::core::Error::new(E_FAIL, "encoder stopped asking for input"));
                        }
                    } else {
                        self.input_wait = None;
                    }
                    return Ok(false);
                }
            }
            self.input_wait = None;
            Ok(true)
        }
    }

    pub fn capture_wait(&self, timeout: Duration) -> Duration {
        if self.events.is_some() { self.in_flight.capture_wait(timeout) } else { timeout }
    }

    /// The duplication texture now holds a different picture. Don't submit it as
    /// a filler with the previous timestamp while pacing or waiting for the sender.
    pub fn captured(&mut self) {
        self.last_nv12 = None;
    }

    /// The caller should submit a filler if it has nothing new.
    pub fn flush_due(&self) -> bool {
        self.last_nv12.is_some() && self.in_flight.flush_due(Instant::now())
    }

    /// Encodes one frame (keyframe = force an IDR). `capture_us` and `request_gen` come back
    /// with the access unit made from it. Returns the access units that came out: this frame's,
    /// normally; if the encoder is slow it comes from a later `encode` or `poll`. Ok(None) = the
    /// encoder is busy with an earlier input and didn't take this one (try again later).
    pub fn encode(&mut self, tex: &ID3D11Texture2D, keyframe: bool, capture_us: u64, request_gen: u64) -> Result<Option<Vec<EncodedFrame>>> {
        let kind = if keyframe { InputKind::Keyframe } else { InputKind::Picture };
        self.submit(tex, capture_us, request_gen, kind)
    }

    /// Submits the previous picture again (`tex` holds it) to push out inputs the encoder keeps
    /// back; see `flush_due`. Its output is sent like any other (later frames refer to it).
    pub fn encode_filler(&mut self, tex: &ID3D11Texture2D) -> Result<Option<Vec<EncodedFrame>>> {
        self.submit(tex, self.last_input_us, 0, InputKind::Filler)
    }

    /// Fast mode only. No conversion or readback, and no waiting for a free slot.
    /// A new capture invalidates this surface before the converter can overwrite it.
    pub fn refresh(&mut self) -> Result<Option<Vec<EncodedFrame>>> {
        let Some(tex) = &self.last_nv12 else { return Ok(None) };
        if self.in_flight.span() != 0 || self.need_input == 0 || !self.refinements.take(Instant::now()) {
            return Ok(None);
        }
        let tex = tex.clone();
        self.submit(&tex, self.last_input_us, 0, InputKind::Refresh)
    }

    fn submit(&mut self, tex: &ID3D11Texture2D, capture_us: u64, request_gen: u64, mut kind: InputKind) -> Result<Option<Vec<EncodedFrame>>> {
        unsafe {
            if self.events.is_some() {
                self.drain()?;
                let until = Instant::now() + NEED_INPUT_WAIT;
                while self.need_input == 0 {
                    if !self.wait(until)? {
                        // Still working on an earlier input: busy, not broken (`check_stall`
                        // decides that).
                        if self.in_flight.pending().next().is_some_and(|f| f.submitted.elapsed() < STALL) {
                            return Ok(None);
                        }
                        return Err(windows::core::Error::new(E_FAIL, "encoder stopped asking for input"));
                    }
                }
            }
            // A slow IDR may still be on its way when the next picture is due.
            if kind == InputKind::Keyframe {
                if self.events.is_some() && (self.in_flight.forcing(request_gen) || self.pending.iter().any(|f| f.keyframe && f.request_gen == request_gen)) {
                    kind = InputKind::Picture;
                } else if let Some(api) = &self.codec_api {
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
            let (sample, pts) = self.make_sample(tex)?;
            let entry = InFlight { pts, capture_us, request_gen, submitted: Instant::now(), kind };
            if self.events.is_some() {
                self.mft.ProcessInput(0, &sample, 0)?;
                self.need_input -= 1;
                if !kind.repeated() {
                    self.last_input_us = capture_us;
                    self.refinements.picture(entry.submitted);
                }
                // A filler advances the ring but doesn't restart refinement.
                if kind != InputKind::Refresh {
                    self.last_nv12 = Some(tex.clone());
                }
                let until = entry.submitted + output_wait(self.fps);
                self.in_flight.push(entry);
                // Send an earlier picture immediately, even if this input is still pending.
                while self.pending.is_empty() && self.in_flight.awaiting_picture() {
                    if !self.wait(until)? {
                        break;
                    }
                }
                self.drain()?;
            } else {
                match self.mft.ProcessInput(0, &sample, 0) {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {
                        while self.output_once()? {}
                        self.mft.ProcessInput(0, &sample, 0)?;
                    }
                    Err(e) => return Err(e),
                }
                self.in_flight.push(entry);
                while self.output_once()? {}
                // A buffering software encoder: keep only recent entries for the timestamps.
                self.in_flight.keep_recent(16);
            }
            Ok(Some(std::mem::take(&mut self.pending)))
        }
    }

    /// Collects output an async encoder finished after `encode` stopped waiting for it (a slow
    /// encoder's frame would otherwise stay unread while the screen is static). Never blocks.
    /// Err = the encoder failed, or has held an input for `STALL` without output.
    pub fn poll(&mut self) -> Result<Vec<EncodedFrame>> {
        unsafe {
            self.drain()?;
            self.check_stall()?;
        }
        Ok(std::mem::take(&mut self.pending))
    }

    fn check_stall(&self) -> Result<()> {
        // Fillers don't count: a filler the encoder keeps back is harmless (the next input
        // pushes it out), and the real input before it is what must come out.
        match self.in_flight.pending().find(|f| f.kind != InputKind::Filler) {
            Some(f) if self.events.is_some() && f.submitted.elapsed() >= STALL => {
                Err(windows::core::Error::new(E_FAIL, format!("encoder stalled (no output for {} ms)", STALL.as_millis())))
            }
            _ => Ok(()),
        }
    }

    /// Async MFTs: handles every event already received, without waiting.
    unsafe fn drain(&mut self) -> Result<()> {
        loop {
            let Some(ev) = self.events.as_ref() else { return Ok(()) };
            match ev.rx.try_recv() {
                Ok(e) => self.handle(e)?,
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => return Err(windows::core::Error::new(E_FAIL, "encoder event thread ended")),
            }
        }
    }

    /// Async MFTs: waits for one event until `until`. Ok(false) = timed out.
    unsafe fn wait(&mut self, until: Instant) -> Result<bool> {
        let Some(ev) = self.events.as_ref() else { return Ok(false) };
        match ev.rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(e) => {
                self.handle(e)?;
                Ok(true)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(false),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(windows::core::Error::new(E_FAIL, "encoder event thread ended")),
        }
    }

    unsafe fn handle(&mut self, e: Ev) -> Result<()> {
        match e {
            Ev::NeedInput => self.need_input += 1,
            Ev::HaveOutput => {
                self.output_once()?;
            }
            Ev::Other => {}
            Ev::Failed(code, what) => return Err(windows::core::Error::new(code, what)),
        }
        Ok(())
    }

    unsafe fn caller_sample(&mut self, info: &MFT_OUTPUT_STREAM_INFO) -> Result<IMFSample> {
        let frame_bytes = self.w.checked_mul(self.h).and_then(|n| n.checked_mul(2))
            .ok_or_else(|| windows::core::Error::new(E_FAIL, "encoder output buffer too large"))?;
        let size = info.cbSize.max(frame_bytes).max(1 << 20);
        if let Some((cached_size, alignment, sample)) = &self.output_sample {
            if *cached_size == size && *alignment == info.cbAlignment {
                sample.DeleteAllItems()?;
                sample.SetSampleFlags(0)?;
                // Submitted times are nonnegative. A transform that omits the timestamp
                // must never inherit a matching time (or a clean-point flag) from last use.
                sample.SetSampleTime(-1)?;
                sample.SetSampleDuration(0)?;
                sample.GetBufferByIndex(0)?.SetCurrentLength(0)?;
                return Ok(sample.clone());
            }
        }
        let sample = MFCreateSample()?;
        // Stream alignment is in bytes; the allocator takes an alignment mask.
        sample.AddBuffer(&MFCreateAlignedMemoryBuffer(size, info.cbAlignment.saturating_sub(1))?)?;
        self.output_sample = Some((size, info.cbAlignment, sample.clone()));
        Ok(sample)
    }

    unsafe fn set_changed_output_type(&self) -> Result<()> {
        let wanted = subtype(self.codec);
        for index in 0..=u32::MAX {
            match self.mft.GetOutputAvailableType(0, index) {
                Ok(t) if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(wanted) => return self.mft.SetOutputType(0, &t, 0),
                Ok(_) => {}
                Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
                Err(e) => return Err(e),
            }
        }
        Err(windows::core::Error::new(MF_E_INVALIDMEDIATYPE, format!("stream change offers no {} output", self.codec.name())))
    }

    /// One ProcessOutput call. Ok(true) = got (or handled) output, try again; Ok(false) = needs input.
    unsafe fn output_once(&mut self) -> Result<bool> {
        let info = self.mft.GetOutputStreamInfo(0)?;
        let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
        let own = if provides { None } else { Some(self.caller_sample(&info)?) };
        let mut odb = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
        let mut status = 0u32;
        let r = self.mft.ProcessOutput(0, &mut odb, &mut status);
        let sample = ManuallyDrop::take(&mut odb[0].pSample);
        let _events = ManuallyDrop::take(&mut odb[0].pEvents);
        match r {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                log(&format!("encoder: {}: output format changed", self.name));
                self.set_changed_output_type()?;
                self.output_sample = None;
                // New parameters: neither cached set applies any more.
                self.seq_header = None;
                self.inband_params = None;
                self.refresh_sequence_header();
                return Ok(true);
            }
            Err(e) => return Err(e),
        }
        let no_sample = MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32;
        if odb[0].dwStatus & no_sample == no_sample {
            return Ok(true);
        }
        let Some(sample) = sample else { return Ok(true) };
        let pts = sample.GetSampleTime().ok();
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut p: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len))?;
        // An empty output (or a buffer that locked without memory): nothing to send, and never a
        // slice from a null pointer.
        if len == 0 || p.is_null() {
            buf.Unlock()?;
            return Ok(true);
        }
        let slice = std::slice::from_raw_parts(p, len as usize);
        // A timestamped parameter-set sample can precede the picture with the same PTS.
        let picture = contains_picture(slice, self.codec);
        let entry = if picture { self.in_flight.take(pts) } else { None };
        let key = picture && (sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0 || is_keyframe(slice, self.codec));
        if key || !picture {
            if let Some(ps) = extract_parameter_sets(slice, self.codec) {
                self.inband_params = Some(ps);
            } else if key && self.seq_header.is_none() {
                self.refresh_sequence_header();
            }
        }
        // Copies straight out of the locked MF buffer once (no intermediate Vec).
        let params = self.inband_params.as_deref().or(self.seq_header.as_deref());
        let data = prepare_access_unit_cow(slice, self.codec, key, params).into_owned();
        buf.Unlock()?;
        // A keyframe a viewer can't start from (no complete parameter sets, even after adding the
        // cached ones) isn't sent as one: the keyframe request stays open and the next frame
        // forces another IDR. Several in a row: this encoder is unusable.
        let usable = key && has_parameter_sets(&data, self.codec);
        if key && !usable {
            self.bad_keyframes += 1;
            log(&format!("encoder: {}: keyframe without parameter sets ({} in a row)", self.name, self.bad_keyframes));
            if self.bad_keyframes >= MAX_BAD_KEYFRAMES {
                return Err(windows::core::Error::new(E_FAIL, "encoder produces keyframes without parameter sets"));
            }
        } else if usable {
            self.bad_keyframes = 0;
        }
        if usable {
            self.started = true;
        } else if !self.started {
            // Before this encoder's first usable keyframe the viewer can't decode its output
            // (it still has the previous encoder's parameter sets): send nothing.
            return Ok(true);
        }
        let (capture_us, request_gen) = match &entry {
            Some(f) => (f.capture_us, f.request_gen),
            None => (self.last_capture_us, 0),
        };
        self.last_capture_us = capture_us;
        let refresh = entry.is_some_and(|f| f.kind.repeated());
        self.pending.push(EncodedFrame { data, keyframe: usable, refresh, capture_us, request_gen });
        Ok(true)
    }
}

/// Shuts an activated MFT down when dropped while still armed (`Encoder::try_create` failed
/// before an `Encoder` took ownership).
struct MftShutdownGuard(Option<IMFTransform>);

impl MftShutdownGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for MftShutdownGuard {
    fn drop(&mut self) {
        if let Some(mft) = self.0.take() {
            unsafe {
                let _ = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                if let Ok(s) = mft.cast::<IMFShutdown>() {
                    let _ = s.Shutdown();
                }
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
        // Shutdown makes the blocked GetEvent fail, which ends the event thread.
        if let Some(ev) = &mut self.events {
            ev.finish(&self.name);
        }
    }
}

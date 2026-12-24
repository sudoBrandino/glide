//! H.264 in the broker, with the software encoder that is part of Windows. It runs in the account without
//! privileges: the pixels come from the helper, and nothing else does.

use super::io::Handle;
use super::lib::library;
use super::Result;
use crate::secure::broker::Session;
use crate::secure::front::Picture;
use crate::secure::picture::{nv12, MEMORY};
use std::ffi::c_void;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Memory::{MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS};
use windows::Win32::System::Variant::VARIANT;

/// Whole pictures again of a window that doesn't change, at most so often: each of them costs time.
const AGAIN: Duration = Duration::from_millis(500);
/// For Windows' encoder, 100 = no loss. Small text has to stay readable.
const QUALITY: u32 = 80;
const FPS: u64 = 10;

library!(Mf, "mfplat.dll", {
    MFStartup: fn(u32, u32) -> HRESULT,
    MFCreateMediaType: fn(*mut *mut c_void) -> HRESULT,
    MFCreateSample: fn(*mut *mut c_void) -> HRESULT,
    MFCreateMemoryBuffer: fn(u32, *mut *mut c_void) -> HRESULT,
});
library!(Ole, "ole32.dll", {
    CoInitializeEx: fn(*const c_void, u32) -> HRESULT,
    CoCreateInstance: fn(*const GUID, *mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT,
});

pub enum Work {
    Memory { session: Session, handle: u64 },
    /// true: as a whole one.
    Encode(Picture, bool),
    Keyframe { session: Session, watch: u32, prompt: u64 },
}

pub enum Done {
    /// The memory isn't read any more.
    Copied(Picture),
    /// true: it is a whole one.
    Encoded(Picture, bool, Vec<u8>),
    /// Nothing comes of the last picture, or the last wish for a whole one, of this session.
    Nothing(Session),
}

/// The helper's memory, for reading only.
struct Shared(MEMORY_MAPPED_VIEW_ADDRESS);

impl Shared {
    fn new(handle: u64) -> Result<Shared> {
        let h = Handle(HANDLE(handle as *mut _));
        // SAFETY: a plain call. If the number isn't a mapping of this size, it fails.
        let v = unsafe { MapViewOfFile(h.0, FILE_MAP_READ, 0, 0, MEMORY) };
        if v.Value.is_null() { Err(format!("memory: {}", windows::core::Error::from_thread())) } else { Ok(Shared(v)) }
    }
    fn bytes(&self) -> &[u8] {
        // SAFETY: mapped with this size. The helper doesn't write between its message and the answer.
        unsafe { std::slice::from_raw_parts(self.0.Value.cast(), MEMORY) }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: mapped in `new`.
        let _ = unsafe { UnmapViewOfFile(self.0) };
    }
}

/// Starts the thread that encodes. For every `Encode` and every `Keyframe` it says `Encoded` or `Nothing` once: the
/// session's next picture waits for that. It never keeps whoever gives it work waiting: there is one picture on its way
/// at most, and wishes for whole ones are taken together. `done` returns false when nobody listens any more.
pub fn start(done: impl Fn(Done) -> bool + Send + 'static, log: impl Fn(&str) + Send + 'static) -> Result<Sender<Work>> {
    let (give, work) = channel();
    let run = move || {
        let (mut state, mut said) = (State::default(), String::new());
        while let Ok(w) = state.next(&work) {
            let mut asked = match &w {
                Some(Work::Encode(p, _)) => Some(p.session),
                Some(Work::Keyframe { session, .. }) => Some(*session),
                Some(Work::Memory { .. }) => None,
                None => state.wanted,
            };
            if let Some(Work::Encode(p, _)) = w {
                state.copy(p);
                if !done(Done::Copied(p)) {
                    return;
                }
                // Another session's wish, for a stream that ends here.
                if state.wanted.take().is_some_and(|s| !done(Done::Nothing(s))) {
                    return;
                }
            }
            match state.work(w) {
                // Unless it comes a little later.
                Ok(None) => asked = asked.filter(|s| state.wanted != Some(*s)),
                Ok(Some((p, whole, data))) => {
                    asked = None;
                    if !done(Done::Encoded(p, whole, data)) {
                        return;
                    }
                }
                Err(e) => {
                    // The next picture starts from the beginning.
                    state.stream = None;
                    // Once for each reason.
                    if e != said {
                        log(&format!("A picture couldn't be encoded: {e}"));
                        said = e;
                    }
                }
            }
            if asked.is_some_and(|s| !done(Done::Nothing(s))) {
                return;
            }
        }
    };
    std::thread::Builder::new().name("encode".into()).spawn(run).map_err(|e| format!("thread: {e}"))?;
    Ok(give)
}

#[derive(Default)]
struct State {
    memory: Option<(Session, Shared)>,
    /// The latest picture. None: it couldn't be read.
    pixels: Option<Vec<u8>>,
    stream: Option<(Picture, Encoder)>,
    /// Who waits for a whole picture, and when the last one was made.
    wanted: Option<Session>,
    last: Option<Instant>,
}

impl State {
    /// Waits for work. None: the time for a whole picture has come.
    fn next(&self, work: &Receiver<Work>) -> std::result::Result<Option<Work>, ()> {
        let wait = if self.wanted.is_some() { self.last.map_or(Duration::ZERO, |t| AGAIN.saturating_sub(t.elapsed())) } else { Duration::from_secs(3600) };
        match work.recv_timeout(wait) {
            Ok(w) => Ok(Some(w)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(()),
        }
    }

    fn copy(&mut self, p: Picture) {
        let (w, h) = (usize::from(p.size.0), usize::from(p.size.1));
        let mut out = self.pixels.take().unwrap_or_default();
        let there = self.memory.as_ref().filter(|(s, _)| *s == p.session).and_then(|(_, m)| m.bytes().get(..w * h * 4));
        self.pixels = there.map(|b| {
            nv12(b, w, h, &mut out);
            out
        });
    }

    fn work(&mut self, w: Option<Work>) -> Result<Option<(Picture, bool, Vec<u8>)>> {
        let (p, whole) = match w {
            Some(Work::Memory { session, handle }) => {
                self.memory = None;
                self.memory = Some((session, Shared::new(handle)?));
                return Ok(None);
            }
            Some(Work::Keyframe { session, watch, prompt }) => {
                // The first picture of a window, or for a connection, is a whole one anyway.
                if self.stream.as_ref().is_some_and(|(p, _)| (p.session, p.watch, p.prompt) == (session, watch, prompt)) {
                    self.wanted = Some(session);
                }
                return Ok(None);
            }
            Some(Work::Encode(p, whole)) => (p, whole || self.stream.as_ref().is_none_or(|(old, _)| *old != p)),
            None => {
                self.wanted = None;
                let Some((p, _)) = self.stream else { return Ok(None) };
                (p, true)
            }
        };
        let pixels = self.pixels.as_ref().ok_or("the picture can't be read")?;
        if whole {
            self.last = Some(Instant::now());
            self.stream = Some((p, Encoder::new(p.size)?));
        }
        let (_, e) = self.stream.as_mut().expect("made above, or the same as before");
        Ok(Some((p, whole, e.encode(pixels)?)))
    }
}

/// Makes one stream. Its first picture is always a whole one, so there is a new one whenever that is needed.
struct Encoder {
    mf: Mf,
    mft: IMFTransform,
    /// Of a picture that comes out.
    room: u32,
    /// What a decoder has to know first, if Windows doesn't put it in front of the first picture.
    head: Vec<u8>,
    time: i64,
}

/// Something that Windows makes, and returns through a pointer.
///
/// # Safety
/// `f` must give an object of the type `T`, or an error.
unsafe fn made<T: Interface>(f: impl FnOnce(*mut *mut c_void) -> HRESULT) -> windows::core::Result<T> {
    let mut p = std::ptr::null_mut();
    f(&mut p).ok()?;
    if p.is_null() { Err(windows::Win32::Foundation::E_POINTER.into()) } else { Ok(unsafe { T::from_raw(p) }) }
}

/// Only on this thread, and once: both libraries stay ready while it runs.
fn libraries() -> Result<(Mf, Ole)> {
    thread_local!(static READY: std::cell::OnceCell<(Mf, Ole)> = const { std::cell::OnceCell::new() });
    READY.with(|r| {
        if let Some(l) = r.get() {
            return Ok(*l);
        }
        let (mf, ole) = (Mf::load()?, Ole::load()?);
        // SAFETY: plain calls, before anything else uses the libraries. 0: many threads may use objects.
        unsafe {
            (ole.CoInitializeEx)(std::ptr::null(), 0).ok().map_err(|e| format!("COM: {e}"))?;
            (mf.MFStartup)(MF_VERSION, MFSTARTUP_LITE).ok().map_err(|e| format!("Media Foundation: {e}"))?;
        }
        Ok(*r.get_or_init(|| (mf, ole)))
    })
}

impl Encoder {
    fn new(size: (u16, u16)) -> Result<Encoder> {
        let (mf, ole) = libraries()?;
        // SAFETY: all objects are Windows' own, and every pointer is valid during its call.
        unsafe { Encoder::open(mf, ole, size) }.map_err(|e| format!("H.264 encoder: {e}"))
    }

    unsafe fn open(mf: Mf, ole: Ole, (w, h): (u16, u16)) -> windows::core::Result<Encoder> {
        const IN_THIS_PROCESS: u32 = 1;
        let mft: IMFTransform = unsafe { made(|p| (ole.CoCreateInstance)(&CMSH264EncoderMFT, std::ptr::null_mut(), IN_THIS_PROCESS, &IMFTransform::IID, p))? };
        unsafe {
            let api: ICodecAPI = mft.cast()?;
            // One picture in, one out.
            api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true))?;
            api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(eAVEncCommonRateControlMode_Quality.0 as u32))?;
            api.SetValue(&CODECAPI_AVEncCommonQuality, &VARIANT::from(QUALITY))?;
            let media = |kind: &GUID| -> windows::core::Result<IMFMediaType> {
                let t: IMFMediaType = made(|p| (mf.MFCreateMediaType)(p))?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetGUID(&MF_MT_SUBTYPE, kind)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(w) << 32 | u64::from(h))?;
                t.SetUINT64(&MF_MT_FRAME_RATE, FPS << 32 | 1)?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                Ok(t)
            };
            // Encoders want the type of what comes out first.
            let out = media(&MFVideoFormat_H264)?;
            // Windows asks for one, and doesn't use it with a fixed quality.
            out.SetUINT32(&MF_MT_AVG_BITRATE, 10_000_000)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            mft.SetOutputType(0, &out, 0)?;
            mft.SetInputType(0, &media(&MFVideoFormat_NV12)?, 0)?;
            let mut head = vec![];
            if let Ok(n) = mft.GetOutputCurrentType(0).and_then(|t| t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)) {
                head = vec![0; n as usize];
                mft.GetOutputCurrentType(0)?.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut head, None)?;
            }
            let room = mft.GetOutputStreamInfo(0)?.cbSize.max(u32::from(w) * u32::from(h) * 3 / 2);
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Encoder { mf, mft, room, head, time: 0 })
        }
    }

    fn encode(&mut self, nv12: &[u8]) -> Result<Vec<u8>> {
        let first = self.time == 0;
        // SAFETY: as in `new`.
        let mut data = unsafe { self.one(nv12) }.map_err(|e| format!("H.264 encoder: {e}"))?;
        if data.is_empty() {
            return Err("H.264 encoder: nothing came out".into());
        }
        // Type 7 is what the head has too.
        if first && !crate::annexb::nals(&data).iter().any(|n| n.first().is_some_and(|b| b & 31 == 7)) {
            data.splice(0..0, self.head.iter().copied());
        }
        Ok(data)
    }

    unsafe fn one(&mut self, nv12: &[u8]) -> windows::core::Result<Vec<u8>> {
        const PICTURE: i64 = 10_000_000 / FPS as i64;
        unsafe {
            let sample: IMFSample = made(|p| (self.mf.MFCreateSample)(p))?;
            let buffer: IMFMediaBuffer = made(|p| (self.mf.MFCreateMemoryBuffer)(nv12.len() as u32, p))?;
            let mut to = std::ptr::null_mut();
            buffer.Lock(&mut to, None, None)?;
            // The buffer has exactly this size.
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), to, nv12.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(nv12.len() as u32)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(PICTURE)?;
            self.time += PICTURE;
            self.mft.ProcessInput(0, &sample, 0)?;
            let mut data = vec![];
            loop {
                let sample: IMFSample = made(|p| (self.mf.MFCreateSample)(p))?;
                sample.AddBuffer(&made::<IMFMediaBuffer>(|p| (self.mf.MFCreateMemoryBuffer)(self.room, p))?)?;
                let mut out = [MFT_OUTPUT_DATA_BUFFER { pSample: std::mem::ManuallyDrop::new(Some(sample)), ..Default::default() }];
                let result = self.mft.ProcessOutput(0, &mut out, &mut 0);
                let [mut o] = out;
                let sample = std::mem::ManuallyDrop::take(&mut o.pSample);
                drop(std::mem::ManuallyDrop::take(&mut o.pEvents));
                match result {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(data),
                    r => r?,
                }
                let Some(sample) = sample else { continue };
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut from, mut len) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut from, None, Some(&mut len))?;
                // Windows says how much is there.
                data.extend_from_slice(std::slice::from_raw_parts(from, len as usize));
                buffer.Unlock()?;
            }
        }
    }
}

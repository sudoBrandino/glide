//! Video decoding through FFmpeg: on the graphics card where that works, else on the processor.
//!
//! What works is found out by decoding a short clip and comparing the picture with the processor's:
//! a driver that opens but can't decode, or decodes wrongly, is passed over. If the graphics card
//! fails later, the next way takes over ([`Fallback`]).

use crate::annexb::split_access_units;
use crate::bench::BenchDecoder;
use crate::protocol::{Codec, VideoConfig};
use ffmpeg_sys_next as ff;
use std::ffi::{c_int, c_void};
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Process-wide reference to the verified hardware device context from [`choose_here`], so opening
/// a stream doesn't pay Vulkan/CUDA/VA-API device initialization (~300–500 ms) a second time.
struct SharedDevice(*mut ff::AVBufferRef);

// SAFETY: FFmpeg's AVBufferRef refcount is atomic and AVHWDeviceContext handles internal locking.
unsafe impl Send for SharedDevice {}

impl Drop for SharedDevice {
    fn drop(&mut self) {
        // SAFETY: owned reference freed once.
        unsafe { ff::av_buffer_unref(&mut self.0) }
    }
}

static CACHED_DEVICE: Mutex<Option<(Kind, SharedDevice)>> = Mutex::new(None);

fn cached_device(kind: Kind) -> Option<*mut ff::AVBufferRef> {
    let guard = CACHED_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let (k, dev) = guard.as_ref()?;
    if *k != kind || dev.0.is_null() {
        return None;
    }
    // SAFETY: `dev.0` is a valid AVBufferRef held under the mutex.
    let copy = unsafe { ff::av_buffer_ref(dev.0) };
    (!copy.is_null()).then_some(copy)
}

fn cache_device(kind: Kind, device: *mut ff::AVBufferRef) {
    if device.is_null() {
        return;
    }
    // SAFETY: `device` is a valid AVBufferRef; `av_buffer_ref` returns a new owned reference.
    let copy = unsafe { ff::av_buffer_ref(device) };
    if !copy.is_null() {
        *CACHED_DEVICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((kind, SharedDevice(copy)));
    }
}

fn drop_cached_device(kind: Kind) {
    let mut guard = CACHED_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|(k, _)| *k == kind) {
        *guard = None;
    }
}

/// A way to decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vulkan,
    Nvdec,
    Vaapi,
    Processor,
}

impl Kind {
    /// Best first.
    pub const ALL: [Kind; 4] = [Kind::Vulkan, Kind::Nvdec, Kind::Vaapi, Kind::Processor];

    /// The graphics card's interface and the format its pictures come in.
    fn card(self) -> Option<(ff::AVHWDeviceType, ff::AVPixelFormat)> {
        use ff::{AVHWDeviceType::*, AVPixelFormat::*};
        Some(match self {
            Kind::Vulkan => (AV_HWDEVICE_TYPE_VULKAN, AV_PIX_FMT_VULKAN),
            Kind::Nvdec => (AV_HWDEVICE_TYPE_CUDA, AV_PIX_FMT_CUDA),
            Kind::Vaapi => (AV_HWDEVICE_TYPE_VAAPI, AV_PIX_FMT_VAAPI),
            Kind::Processor => return None,
        })
    }

    pub fn is_card(self) -> bool {
        self.card().is_some()
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Vulkan => "graphics card (Vulkan)",
            Kind::Nvdec => "graphics card (NVDEC)",
            Kind::Vaapi => "graphics card (VA-API)",
            Kind::Processor => "processor",
        }
    }
}

/// The largest picture: no side longer than a graphics card's texture (the Windows viewer's limit, too), and no
/// more pixels than two 8K displays side by side have. Hosts send 8K at most.
const SIDE_MAX: u32 = 16_384;
const PIXELS_MAX: u32 = 64 << 20;

fn fits((w, h): (u32, u32)) -> bool {
    w <= SIDE_MAX && h <= SIDE_MAX && w as u64 * h as u64 <= PIXELS_MAX as u64
}

/// How to decode, and which codec to ask the host for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub kind: Kind,
    /// Ask for HEVC too. The processor decodes it, but takes twice as long as for H.264.
    pub hevc: bool,
}

/// The first of `kinds` that decodes something, by what `best` finds; the processor needs no test.
pub fn choose(kinds: &[Kind], mut best: impl FnMut(Kind) -> Option<Codec>) -> Choice {
    let card = kinds.iter().filter(|k| k.is_card()).find_map(|&kind| best(kind).map(|c| Choice { kind, hevc: c == Codec::Hevc }));
    card.unwrap_or(Choice { kind: Kind::Processor, hevc: false })
}

/// [`choose`] on this computer, from `kinds`.
pub fn choose_here(kinds: &[Kind]) -> Choice {
    let t = Instant::now();
    // A computer without one of them is normal: only our own line about it.
    // SAFETY: sets a number.
    unsafe { ff::av_log_set_level(ff::AV_LOG_QUIET) };
    let choice = choose(kinds, |kind| {
        let refused = |what: &str, e: String| crate::viewer_log!("decoder: {} {what}: {e}", kind.name());
        let mut card = Decoder::new(kind).map_err(|e| refused("not used", e)).ok()?;
        let found = [Codec::Hevc, Codec::H264].into_iter().find(|&codec| test(&mut card, codec).map_err(|e| refused(codec.name(), e)).is_ok());
        if found.is_some() {
            cache_device(kind, card.device);
        }
        found
    });
    // SAFETY: as above.
    unsafe { ff::av_log_set_level(ff::AV_LOG_ERROR) };
    crate::viewer_log!("decoder: the {} (found in {} ms)", choice.kind.name(), t.elapsed().as_millis());
    choice
}

/// Whether the processor decodes what every host can send.
pub fn works() -> Result<(), String> {
    test(&mut Decoder::new(Kind::Processor)?, Codec::H264)
}

/// Whether FFmpeg's decoder `c` can use a graphics card this way. One that can't would quietly go on
/// without it.
fn uses(c: *const ff::AVCodec, device: ff::AVHWDeviceType, format: ff::AVPixelFormat) -> bool {
    // SAFETY: a decoder of FFmpeg's; its list ends with null.
    (0..).map_while(|i| unsafe { ff::avcodec_get_hw_config(c, i).as_ref() }).any(|h| h.device_type == device && h.pix_fmt == format)
}

/// Decodes the start of a clip and compares it with the processor's picture. Decoding is exact by
/// the standard, so any difference is a fault.
fn test(card: &mut Decoder, codec: Codec) -> Result<(), String> {
    let clip: &[u8] = match codec {
        Codec::H264 => include_bytes!("../../assets/h264_high_420_8.h264"),
        _ => include_bytes!("../../assets/hevc_main_420_8.h265"),
    };
    let mut right = Decoder::new(Kind::Processor)?;
    card.open(codec)?;
    right.open(codec)?;
    for unit in split_access_units(codec, clip).iter().take(3) {
        if card.decode_unit(&unit.data)? != 1 || right.decode_unit(&unit.data)? != 1 {
            return Err("the picture comes late".into());
        }
        if card.brightness() != right.brightness() {
            return Err("the picture is wrong".into());
        }
    }
    Ok(())
}

/// When to stop using a decoder that fails. One error can come from the stream; a second one soon
/// after a new start is the decoder's own.
#[derive(Debug, Default)]
pub struct Fallback {
    failed: Option<Instant>,
}

impl Fallback {
    const SOON: Duration = Duration::from_secs(10);

    /// The decoder failed (`opened`: while decoding, not while it was created). True = use the next.
    pub fn failed(&mut self, kind: Kind, opened: bool, now: Instant) -> bool {
        let again = self.failed.replace(now).is_some_and(|t| now.saturating_duration_since(t) < Self::SOON);
        let next = kind.is_card() && (again || !opened);
        if next {
            self.failed = None;
            drop_cached_device(kind);
        }
        next
    }
}

/// Test hook GLIDE_TEST_CARD=N: "Vulkan" is the processor in disguise, and stops working for good
/// after N pictures. What is left of N; u32::MAX = not set.
static PRETEND: AtomicU32 = AtomicU32::new(u32::MAX);

/// Reads GLIDE_TEST_CARD (`test-hooks` builds only).
pub fn read_test_hook() {
    if let Some(n) = crate::util::test_hook("GLIDE_TEST_CARD").and_then(|v| v.parse().ok()) {
        PRETEND.store(n, Ordering::Relaxed);
    }
}

fn pretending(kind: Kind) -> bool {
    kind == Kind::Vulkan && PRETEND.load(Ordering::Relaxed) != u32::MAX
}

/// Picks the graphics card's format from what FFmpeg offers. Without it decoding fails, instead of
/// going on quietly on the processor.
unsafe extern "C" fn pick_format(ctx: *mut ff::AVCodecContext, offered: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    // SAFETY: FFmpeg passes its context and a list that ends with NONE; `opaque` was set in `open`.
    unsafe {
        let want = (*ctx).opaque as usize as c_int;
        let mut f = offered;
        while *f.cast::<c_int>() != ff::AVPixelFormat::AV_PIX_FMT_NONE as c_int {
            if *f.cast::<c_int>() == want {
                return *f;
            }
            f = f.add(1);
        }
        ff::AVPixelFormat::AV_PIX_FMT_NONE
    }
}

/// A decoder and its last picture, in the computer's memory.
pub struct Decoder {
    pub kind: Kind,
    ctx: *mut ff::AVCodecContext,
    /// The graphics card (null for the processor).
    device: *mut ff::AVBufferRef,
    packet: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    has_picture: bool,
    pts: i64,
    /// Test hook GLIDE_DUMP_FRAME: where the last picture goes (PNG) at the end.
    dump: Option<PathBuf>,
}

// SAFETY: FFmpeg's objects belong to this value alone and aren't tied to the thread that made them.
unsafe impl Send for Decoder {}

impl Decoder {
    /// Err = this computer doesn't have it.
    pub fn new(kind: Kind) -> Result<Decoder, String> {
        // SAFETY: allocations owned by this value, freed on drop.
        let mut d = unsafe {
            Decoder {
                kind,
                ctx: null_mut(),
                device: null_mut(),
                packet: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
                has_picture: false,
                pts: 0,
                dump: None,
            }
        };
        if d.packet.is_null() || d.frame.is_null() {
            return Err("out of memory".into());
        }
        if let Some((device, _)) = kind.card().filter(|_| !pretending(kind)) {
            if let Some(shared) = cached_device(kind) {
                d.device = shared;
            } else {
                // SAFETY: a new reference in a field of ours; null = the default card, no options.
                let r = unsafe { ff::av_hwdevice_ctx_create(&mut d.device, device, std::ptr::null(), null_mut(), 0) };
                if r < 0 {
                    return Err(format!("not available (error {r})"));
                }
            }
        }
        Ok(d)
    }

    /// Starts a stream: the next unit is a keyframe.
    pub fn open(&mut self, codec: Codec) -> Result<(), String> {
        let id = match codec {
            Codec::H264 => ff::AVCodecID::AV_CODEC_ID_H264,
            Codec::Hevc => ff::AVCodecID::AV_CODEC_ID_HEVC,
            Codec::Unknown(_) => return Err(format!("no decoder for {}", codec.name())),
        };
        // SAFETY: the old context (or null) is freed once; the new one is set up before it opens.
        unsafe {
            ff::avcodec_free_context(&mut self.ctx);
            let c = ff::avcodec_find_decoder(id);
            if c.is_null() {
                return Err(format!("this FFmpeg can't decode {}", codec.name()));
            }
            if self.kind.card().is_some_and(|(device, format)| !pretending(self.kind) && !uses(c, device, format)) {
                return Err(format!("this FFmpeg can't decode {} on a graphics card", codec.name()));
            }
            self.ctx = ff::avcodec_alloc_context3(c);
            let ctx = self.ctx.as_mut().ok_or("out of memory")?;
            ctx.flags |= ff::AV_CODEC_FLAG_LOW_DELAY as c_int;
            // Refused before there is memory for it.
            ctx.max_pixels = PIXELS_MAX.into();
            if self.device.is_null() {
                // No frame of delay: threads share one picture instead of each taking its own.
                ctx.thread_type = ff::FF_THREAD_SLICE as c_int;
                ctx.thread_count = 0;
            } else if let Some((_, format)) = self.kind.card() {
                ctx.thread_count = 1;
                ctx.hw_device_ctx = ff::av_buffer_ref(self.device);
                ctx.opaque = format as usize as *mut c_void;
                ctx.get_format = Some(pick_format);
            }
            match ff::avcodec_open2(self.ctx, c, null_mut()) {
                0 => Ok(()),
                e => Err(format!("{} decoder: error {e}", codec.name())),
            }
        }
    }

    /// Decodes one access unit; returns how many pictures came out.
    pub fn decode_unit(&mut self, data: &[u8]) -> Result<u32, String> {
        if self.ctx.is_null() {
            return Err("no decoder".into());
        }
        if pretending(self.kind) {
            let left = PRETEND.load(Ordering::Relaxed);
            PRETEND.store(left.checked_sub(1).ok_or("the test says that the graphics card failed")?, Ordering::Relaxed);
        }
        // SAFETY: `av_new_packet` allocates the packet with the padding decoders read past the end,
        // and `data` is copied into exactly its length; packet and frame are valid until drop.
        unsafe {
            if ff::av_new_packet(self.packet, c_int::try_from(data.len()).map_err(|_| "frame too large")?) < 0 {
                return Err("out of memory".into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), (*self.packet).data, data.len());
            (*self.packet).pts = self.pts;
            self.pts += 1;
            let r = ff::avcodec_send_packet(self.ctx, self.packet);
            ff::av_packet_unref(self.packet);
            if r < 0 {
                return Err(format!("decode: error {r}"));
            }
            let mut n = 0;
            loop {
                // Into a new frame: receiving empties the one it gets, also when nothing comes out.
                let mut next = ff::av_frame_alloc();
                if next.is_null() {
                    return Err("out of memory".into());
                }
                let r = ff::avcodec_receive_frame(self.ctx, next);
                if r < 0 {
                    ff::av_frame_free(&mut next);
                    return if r == ff::AVERROR(ff::EAGAIN) { Ok(n) } else { Err(format!("decode: error {r}")) };
                }
                let size = ((*next).width as u32, (*next).height as u32);
                if !fits(size) {
                    ff::av_frame_free(&mut next);
                    return Err(format!("a picture of {}x{} is too large", size.0, size.1));
                }
                ff::av_frame_free(&mut self.frame);
                self.frame = next;
                self.has_picture = true;
                n += 1;
                self.fetch()?;
            }
        }
    }

    /// Copies the last picture from the graphics card's memory, if it is there.
    fn fetch(&mut self) -> Result<(), String> {
        // SAFETY: `frame` holds the picture that was just received; the copy replaces it, and each
        // frame is freed once.
        unsafe {
            if (*self.frame).hw_frames_ctx.is_null() {
                return Ok(());
            }
            let mut copy = ff::av_frame_alloc();
            if copy.is_null() {
                return Err("out of memory".into());
            }
            let r = match ff::av_hwframe_transfer_data(copy, self.frame, 0) {
                0 => ff::av_frame_copy_props(copy, self.frame),
                e => e,
            };
            if r < 0 {
                ff::av_frame_free(&mut copy);
                self.has_picture = false;
                return Err(format!("copying the picture: error {r}"));
            }
            ff::av_frame_free(&mut self.frame);
            self.frame = copy;
            Ok(())
        }
    }

    /// Size of the last picture.
    pub fn size(&self) -> Option<(u32, u32)> {
        // SAFETY: `frame` is valid until drop.
        self.has_picture.then(|| unsafe { ((*self.frame).width as u32, (*self.frame).height as u32) })
    }

    /// The last picture's brightness plane, without padding (empty before the first picture).
    fn brightness(&self) -> Vec<u8> {
        let Some((w, h)) = self.size() else { return Vec::new() };
        // SAFETY: every format the test clips decode to starts with a plane of one byte per pixel,
        // `linesize` bytes per row.
        unsafe {
            let f = &*self.frame;
            (0..h as usize).flat_map(|y| std::slice::from_raw_parts(f.data[0].offset(y as isize * f.linesize[0] as isize), w as usize).iter().copied()).collect()
        }
    }

    /// The last picture as RGBA.
    pub fn picture(&self) -> Option<crate::clipboard::Rgba> {
        let (w, h) = self.size()?;
        let mut px = vec![0u8; w as usize * h as usize * 4];
        Converter::new().ok()?.convert(self, ff::AVPixelFormat::AV_PIX_FMT_RGBA, &mut px).ok()?;
        Some(crate::clipboard::Rgba { w, h, px })
    }
}

impl BenchDecoder for Decoder {
    fn configure(&mut self, cfg: &VideoConfig) -> Result<(), String> {
        self.dump = crate::util::test_hook("GLIDE_DUMP_FRAME").map(PathBuf::from);
        self.open(cfg.codec)
    }
    fn decode(&mut self, data: &[u8], _keyframe: bool) -> Result<u32, String> {
        self.decode_unit(data)
    }
    fn describe_json(&self) -> String {
        format!("{{\"name\":\"FFmpeg, {}\",\"hw\":{}}}", self.kind.name(), self.kind.is_card())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        if let (Some(path), Some(p)) = (&self.dump, self.picture()) {
            let r = crate::clipboard::rgba_to_png(&p).and_then(|png| std::fs::write(path, png).map_err(|e| e.to_string()));
            if let Err(e) = r {
                eprintln!("GLIDE_DUMP_FRAME: {e}");
            }
        }
        // SAFETY: each was allocated by FFmpeg for this value and is freed once; null is accepted.
        unsafe {
            ff::avcodec_free_context(&mut self.ctx);
            ff::av_packet_free(&mut self.packet);
            ff::av_frame_free(&mut self.frame);
            ff::av_buffer_unref(&mut self.device);
        }
    }
}

/// FFmpeg's flags for scaling. Its headers have them as an enum since version 8, and as macros before.
pub const SWS_POINT: c_int = 0x10;
pub const SWS_AREA: c_int = 0x20;

/// Turns decoded pictures into the screen's colors. With the functions that FFmpeg 6 to 9 all have:
/// before 8, the fields of `SwsContext` aren't public.
pub struct Converter {
    ctx: *mut ff::SwsContext,
    /// What `ctx` was made for.
    task: Option<Task>,
    out: *mut ff::AVFrame,
}

#[derive(Clone, Copy, PartialEq)]
struct Task {
    size: (c_int, c_int),
    formats: (c_int, c_int),
    colors: (ff::AVColorSpace, bool),
}

// SAFETY: as for `Decoder`.
unsafe impl Send for Converter {}

/// The memory of a [`Converter`]'s result belongs to the caller.
unsafe extern "C" fn keep(_: *mut c_void, _: *mut u8) {}

impl Converter {
    pub fn new() -> Result<Converter, String> {
        // SAFETY: an allocation owned by this value, freed on drop.
        let c = Converter { ctx: null_mut(), task: None, out: unsafe { ff::av_frame_alloc() } };
        if c.out.is_null() { Err("out of memory".into()) } else { Ok(c) }
    }

    fn prepare(&mut self, task: Task) -> Result<(), String> {
        if self.task == Some(task) {
            return Ok(());
        }
        self.task = None;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
        let ((w, h), (src, dst), (space, full)) = (task.size, task.formats, task.colors);
        // SAFETY: the old context is freed once. The new one belongs to this value; it gets plain numbers by
        // name, and FFmpeg checks them. The coefficient tables are FFmpeg's own constants.
        unsafe {
            ff::sws_freeContext(self.ctx);
            self.ctx = ff::sws_alloc_context();
            if self.ctx.is_null() {
                return Err("out of memory".into());
            }
            let all = [(c"srcw", w), (c"srch", h), (c"dstw", w), (c"dsth", h), (c"src_format", src), (c"dst_format", dst), (c"sws_flags", SWS_POINT), (c"threads", threads as c_int)];
            let mut r = 0;
            for (name, v) in all {
                r = r.min(ff::av_opt_set_int(self.ctx.cast(), name.as_ptr(), v.into(), 0));
            }
            if r >= 0 {
                r = ff::sws_init_context(self.ctx, null_mut(), null_mut());
            }
            if r < 0 {
                return Err(format!("conversion: error {r}"));
            }
            let (yuv, rgb) = (ff::sws_getCoefficients(space as c_int), ff::sws_getCoefficients(ff::SWS_CS_DEFAULT as c_int));
            ff::sws_setColorspaceDetails(self.ctx, yuv, full as c_int, rgb, 1, 0, 1 << 16, 1 << 16);
        }
        self.task = Some(task);
        Ok(())
    }

    /// Writes `d`'s last picture to `to`, 4 bytes per pixel and rows without padding.
    pub fn to_bgrx(&mut self, d: &Decoder, to: &mut [u8]) -> Result<(), String> {
        self.convert(d, ff::AVPixelFormat::AV_PIX_FMT_BGR0, to)
    }

    fn convert(&mut self, d: &Decoder, format: ff::AVPixelFormat, to: &mut [u8]) -> Result<(), String> {
        let (w, h) = d.size().ok_or("no picture yet")?;
        assert_eq!(to.len(), w as usize * h as usize * 4);
        // SAFETY: the decoder's own frame.
        let src = unsafe { &*d.frame };
        // Hosts send BT.709, limited range, and some don't say so.
        let space = if src.colorspace == ff::AVColorSpace::AVCOL_SPC_UNSPECIFIED { ff::AVColorSpace::AVCOL_SPC_BT709 } else { src.colorspace };
        self.prepare(Task { size: (w as c_int, h as c_int), formats: (src.format, format as c_int), colors: (space, src.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG) })?;
        // SAFETY: `out` describes exactly `to` (size checked above) and is emptied again before
        // `to`'s borrow ends; both frames are valid, and nothing else uses them meanwhile.
        unsafe {
            let (src, out) = (&mut *d.frame, &mut *self.out);
            (out.width, out.height, out.format) = (w as c_int, h as c_int, format as c_int);
            (out.data[0], out.linesize[0]) = (to.as_mut_ptr(), w as c_int * 4);
            (out.colorspace, out.color_range) = (ff::AVColorSpace::AVCOL_SPC_RGB, ff::AVColorRange::AVCOL_RANGE_JPEG);
            // Only the numbers' meaning changes, not the colors themselves.
            (out.color_primaries, out.color_trc) = (src.color_primaries, src.color_trc);
            out.buf[0] = ff::av_buffer_create(to.as_mut_ptr(), to.len(), Some(keep), null_mut(), 0);
            let r = if out.buf[0].is_null() { ff::AVERROR(ff::ENOMEM) } else { ff::sws_scale_frame(self.ctx, out, src) };
            ff::av_frame_unref(out);
            if r < 0 {
                return Err(format!("conversion: error {r}"));
            }
        }
        Ok(())
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: allocated for this value, freed once.
        unsafe {
            ff::sws_freeContext(self.ctx);
            ff::av_frame_free(&mut self.out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_that_works_is_used() {
        let all = &Kind::ALL;
        let hevc = |k| move |x| (x == k).then_some(Codec::Hevc);
        assert_eq!(choose(all, |_| Some(Codec::Hevc)), Choice { kind: Kind::Vulkan, hevc: true });
        assert_eq!(choose(all, hevc(Kind::Vaapi)), Choice { kind: Kind::Vaapi, hevc: true });
        // An old card, only for H.264.
        assert_eq!(choose(all, |k| (k == Kind::Vaapi).then_some(Codec::H264)), Choice { kind: Kind::Vaapi, hevc: false });
        assert_eq!(choose(all, |_| None), Choice { kind: Kind::Processor, hevc: false });
        // After Vulkan failed in a session: what comes behind it.
        assert_eq!(choose(&all[1..], |_| Some(Codec::Hevc)).kind, Kind::Nvdec);
        assert_eq!(choose(&[], |_| Some(Codec::Hevc)).kind, Kind::Processor);
    }

    #[test]
    fn a_second_error_soon_means_the_card() {
        let (mut f, t) = (Fallback::default(), Instant::now());
        let s = Duration::from_secs;
        assert!(!f.failed(Kind::Vulkan, true, t));
        assert!(!f.failed(Kind::Vulkan, true, t + s(60)), "a minute later it is another matter");
        assert!(f.failed(Kind::Vulkan, true, t + s(61)));
        // The next one starts with a clean slate.
        assert!(!f.failed(Kind::Nvdec, true, t + s(62)));
        // It can't even be created: no second try.
        assert!(Fallback::default().failed(Kind::Vaapi, false, t));
        // Behind the processor there is nothing.
        let mut f = Fallback::default();
        assert!(!f.failed(Kind::Processor, true, t) && !f.failed(Kind::Processor, true, t) && !f.failed(Kind::Processor, false, t));
    }

    /// The test clips decode without delay and the colors are right way round.
    #[test]
    fn processor_decodes_and_converts() {
        let mut d = Decoder::new(Kind::Processor).unwrap();
        // Fedora's own FFmpeg has no HEVC.
        if d.open(Codec::Hevc).is_ok() {
            test(&mut d, Codec::Hevc).unwrap();
        }
        works().unwrap();
        let mut d = Decoder::new(Kind::Processor).unwrap();
        d.open(Codec::H264).unwrap();
        assert!(d.picture().is_none());
        d.decode_unit(&split_access_units(Codec::H264, include_bytes!("../../assets/h264_high_420_8.h264"))[0].data).unwrap();
        let (w, h) = d.size().unwrap();
        let rgba = d.picture().unwrap();
        let mut bgrx = vec![0; (w * h * 4) as usize];
        Converter::new().unwrap().to_bgrx(&d, &mut bgrx).unwrap();
        assert_eq!((rgba.w, rgba.h), (w, h));
        assert!(rgba.px.chunks_exact(4).zip(bgrx.chunks_exact(4)).all(|(a, b)| a[..3] == [b[2], b[1], b[0]]));
        assert!(rgba.px.chunks_exact(4).any(|p| p[0] != p[2]), "the clip has colors");
    }

    #[test]
    fn large_displays_fit_and_nothing_beyond() {
        for size in [(7680, 4320), (4320, 7680), (3 * 3840, 2160), (4 * 3840, 2160), (2 * 7680, 4320), (SIDE_MAX, 4096)] {
            assert!(fits(size), "{size:?}");
        }
        for size in [(16384, 16384), (32768, 16384), (SIDE_MAX + 2, 2), (2, SIDE_MAX + 2), (u32::MAX, u32::MAX)] {
            assert!(!fits(size), "{size:?}");
        }
        // What the window's memory can be at most.
        assert!(i32::try_from(PIXELS_MAX as u64 * 4).is_ok());
    }

    /// FFmpeg refuses a picture that is too large, and the next stream works again.
    #[test]
    fn a_picture_that_is_too_large_is_only_an_error() {
        let clip = split_access_units(Codec::H264, include_bytes!("../../assets/h264_high_420_8.h264"));
        let mut d = Decoder::new(Kind::Processor).unwrap();
        d.open(Codec::H264).unwrap();
        // SAFETY: null or the context that `open` made; nothing else uses it meanwhile.
        let ctx = unsafe { d.ctx.as_mut() }.unwrap();
        assert_eq!(ctx.max_pixels, i64::from(PIXELS_MAX));
        ctx.max_pixels = 100;
        assert!(d.decode_unit(&clip[0].data).is_err());
        assert_eq!(d.size(), None);
        d.open(Codec::H264).unwrap();
        assert_eq!(d.decode_unit(&clip[0].data), Ok(1));
    }

    /// This computer may have a graphics card or not: either way something is chosen, and it decodes.
    #[test]
    fn something_always_decodes() {
        let c = choose_here(&Kind::ALL);
        test(&mut Decoder::new(c.kind).unwrap(), if c.hevc { Codec::Hevc } else { Codec::H264 }).unwrap();
    }
}

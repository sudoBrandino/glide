//! Scaling, RGB → YUV 4:2:0 and encoding through FFmpeg. Software only so far (swscale and a software
//! H.264 encoder): what a computer without a usable GPU gets, and the virtual machine.

use crate::host::session::{EncodeParams, EncodedFrame};
use crate::host::video::{is_keyframe, prepare_access_unit};
use crate::linux::decode::{SWS_AREA, SWS_POINT};
use crate::protocol::Codec;
use ffmpeg_sys_next as ff;
use std::collections::VecDeque;
use std::ffi::{c_int, CStr};
use std::ptr::{null, null_mut};
use wayland_client::protocol::wl_shm;

/// Software H.264 encoders, best first.
const SOFTWARE_H264: [&CStr; 2] = [c"libx264", c"libopenh264"];

/// FFmpeg's name for a picture layout.
type Layout = ff::AVPixelFormat;

/// How `name` takes its pictures: both are 4:2:0, and OpenH264 wants the two color planes apart.
fn layout(name: &CStr) -> Layout {
    if name == SOFTWARE_H264[1] { Layout::AV_PIX_FMT_YUV420P } else { Layout::AV_PIX_FMT_NV12 }
}

/// The message for an FFmpeg error code.
fn err(what: &str, code: c_int) -> String {
    let mut buf = [0u8; 128];
    // SAFETY: writes a terminated string of at most `buf.len()` bytes.
    unsafe { ff::av_strerror(code, buf.as_mut_ptr().cast(), buf.len()) };
    let text = CStr::from_bytes_until_nul(&buf).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{what}: {text} ({code})")
}

/// FFmpeg's name for a captured format (memory order: xrgb8888 is B G R X).
fn pixel_format(f: wl_shm::Format) -> Option<ff::AVPixelFormat> {
    use ff::AVPixelFormat::*;
    Some(match f {
        wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 => AV_PIX_FMT_BGR0,
        wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888 => AV_PIX_FMT_RGB0,
        wl_shm::Format::Xrgb2101010 | wl_shm::Format::Argb2101010 => AV_PIX_FMT_X2RGB10LE,
        wl_shm::Format::Xbgr2101010 | wl_shm::Format::Abgr2101010 => AV_PIX_FMT_X2BGR10LE,
        _ => return None,
    })
}

struct Frame(*mut ff::AVFrame);

impl Frame {
    fn new(layout: Layout, w: u32, h: u32) -> Result<Frame, String> {
        // SAFETY: a new frame, freed on drop, whose fields say what `av_frame_get_buffer` allocates.
        unsafe {
            let f = Frame(ff::av_frame_alloc());
            if f.0.is_null() {
                return Err("out of memory".into());
            }
            (*f.0).format = layout as c_int;
            (*f.0).width = w as c_int;
            (*f.0).height = h as c_int;
            match ff::av_frame_get_buffer(f.0, 0) {
                0 => Ok(f),
                e => Err(err("picture memory", e)),
            }
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: allocated in `new`, freed once.
        unsafe { ff::av_frame_free(&mut self.0) }
    }
}

/// Scales and converts captured RGB pictures to YUV 4:2:0, BT.709 limited range.
struct Scaler {
    ctx: *mut ff::SwsContext,
    in_h: u32,
    /// A row's bytes.
    row: usize,
}

impl Scaler {
    fn new(format: wl_shm::Format, (iw, ih): (u32, u32), layout: Layout, (ow, oh): (u32, u32)) -> Result<Scaler, String> {
        let src = pixel_format(format).ok_or_else(|| format!("no converter for {format:?}"))?;
        // Area averaging keeps text readable when the picture is made smaller.
        let how = if (iw, ih) == (ow, oh) { SWS_POINT } else { SWS_AREA };
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 8);
        // SAFETY: plain values passed by name to FFmpeg; the context is checked and freed on drop.
        // The coefficient tables are FFmpeg's own constants.
        unsafe {
            let mut ctx = ff::sws_alloc_context();
            if ctx.is_null() {
                return Err("out of memory".into());
            }
            let opts = [
                (c"srcw", iw as c_int),
                (c"srch", ih as c_int),
                (c"dstw", ow as c_int),
                (c"dsth", oh as c_int),
                (c"src_format", src as c_int),
                (c"dst_format", layout as c_int),
                (c"sws_flags", how),
                (c"threads", threads as c_int),
            ];
            let mut r = 0;
            for (name, v) in opts {
                r = r.min(ff::av_opt_set_int(ctx.cast(), name.as_ptr(), v.into(), 0));
            }
            if r >= 0 {
                r = ff::sws_init_context(ctx, null_mut(), null_mut());
            }
            if r < 0 {
                ff::sws_freeContext(ctx);
                ctx = null_mut();
                let _ = ctx;
                return Err(format!("no converter from {format:?} {iw}x{ih} to {ow}x{oh} ({r})"));
            }
            let bt709 = ff::sws_getCoefficients(ff::SWS_CS_ITU709 as c_int);
            // Source: full range; result: limited.
            ff::sws_setColorspaceDetails(ctx, bt709, 1, bt709, 0, 0, 1 << 16, 1 << 16);
            Ok(Scaler { ctx, in_h: ih, row: iw as usize * 4 })
        }
    }

    fn convert(&mut self, pixels: &[u8], stride: usize, out: &Frame) -> Result<(), String> {
        assert!(stride >= self.row && pixels.len() >= stride * self.in_h as usize);
        let (src, strides) = ([pixels.as_ptr(), null(), null(), null()], [stride as c_int, 0, 0, 0]);
        // SAFETY: the source covers `in_h` rows (above) and `out` was allocated for the size the
        // context was made for; made writable first, as the encoder may still hold the last one.
        let n = unsafe {
            let e = ff::av_frame_make_writable(out.0);
            if e < 0 {
                return Err(err("picture memory", e));
            }
            ff::sws_scale(self.ctx, src.as_ptr(), strides.as_ptr(), 0, self.in_h as c_int, (*out.0).data.as_ptr(), (*out.0).linesize.as_ptr())
        };
        if n < 0 {
            return Err(err("conversion", n));
        }
        Ok(())
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        // SAFETY: made in `new`, freed once.
        unsafe { ff::sws_freeContext(self.ctx) }
    }
}

fn set_rate(c: &mut ff::AVCodecContext, kbps: u32) {
    c.bit_rate = kbps as i64 * 1000;
    c.rc_max_rate = c.bit_rate;
    // A tenth of a second: a keyframe can't take the connection for long.
    c.rc_buffer_size = (c.bit_rate / 10).min(c_int::MAX as i64) as c_int;
}

/// Whether this computer can encode at all: some encoders are there and can't be opened.
pub fn works() -> Result<(), String> {
    let p = EncodeParams { width: 320, height: 180, codec: Codec::H264, kbps: 1000, fps: 60, mode: crate::protocol::Mode::Fast };
    let out = Encoder::new(wl_shm::Format::Xrgb8888, (320, 180), &p)?.encode(&[0; 320 * 180 * 4], 320 * 4, true, 0, 0)?;
    if out.is_empty() { Err("nothing comes out".into()) } else { Ok(()) }
}

pub struct Encoder {
    pub name: String,
    codec: Codec,
    ctx: *mut ff::AVCodecContext,
    packet: *mut ff::AVPacket,
    frame: Frame,
    scaler: Scaler,
    pts: i64,
    /// (pts, capture time, keyframe request generation) of what is still in the encoder.
    inside: VecDeque<(i64, u64, u64)>,
}

impl Encoder {
    pub fn new(format: wl_shm::Format, input: (u32, u32), p: &EncodeParams) -> Result<Encoder, String> {
        // x264 describes every session at the information level.
        // SAFETY: sets one global number.
        unsafe { ff::av_log_set_level(ff::AV_LOG_ERROR as c_int) };
        let mut last = "this FFmpeg has no software H.264 encoder".to_string();
        for name in SOFTWARE_H264 {
            // SAFETY: a terminated name; null when this FFmpeg wasn't built with it.
            let codec = unsafe { ff::avcodec_find_encoder_by_name(name.as_ptr()) };
            if !codec.is_null() {
                match Self::open(codec, name, format, input, p) {
                    Ok(e) => return Ok(e),
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }

    fn open(codec: *const ff::AVCodec, name: &CStr, format: wl_shm::Format, input: (u32, u32), p: &EncodeParams) -> Result<Encoder, String> {
        let label = name.to_string_lossy().into_owned();
        let (size, layout) = ((p.width, p.height), layout(name));
        let (frame, scaler) = (Frame::new(layout, size.0, size.1)?, Scaler::new(format, input, layout, size)?);
        // SAFETY: both allocated here and owned by the value from now on, which frees them.
        let e = unsafe {
            Encoder { name: label, codec: Codec::H264, ctx: ff::avcodec_alloc_context3(codec), packet: ff::av_packet_alloc(), frame, scaler, pts: 0, inside: VecDeque::new() }
        };
        if e.ctx.is_null() || e.packet.is_null() {
            return Err("out of memory".into());
        }
        // SAFETY: a new context, set up before it is opened. Unknown options are ignored: each
        // encoder has its own.
        unsafe {
            let c = &mut *e.ctx;
            c.width = size.0 as c_int;
            c.height = size.1 as c_int;
            c.pix_fmt = layout;
            c.time_base = ff::AVRational { num: 1, den: p.fps as c_int };
            c.framerate = ff::AVRational { num: p.fps as c_int, den: 1 };
            set_rate(c, p.kbps);
            // Keyframes only when asked for (`sc_threshold`: x264 would add some when the picture changes a lot).
            c.gop_size = c_int::MAX;
            c.max_b_frames = 0;
            c.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            c.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            let mut options = vec![(c"preset", c"superfast"), (c"tune", c"zerolatency"), (c"forced-idr", c"1"), (c"sc_threshold", c"0")];
            if name == SOFTWARE_H264[1] {
                // By default it doesn't care for the bitrate. Threads share a picture by its slices.
                options = vec![(c"rc_mode", c"bitrate"), (c"profile", c"high"), (c"allow_skip_frames", c"0")];
                let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4) as c_int;
                (c.thread_count, c.slices) = (threads, threads);
            }
            for (k, v) in options {
                ff::av_opt_set(c.priv_data, k.as_ptr(), v.as_ptr(), 0);
            }
            let r = ff::avcodec_open2(e.ctx, codec, null_mut());
            if r < 0 {
                return Err(err(&e.name, r));
            }
        }
        Ok(e)
    }

    /// Changes the bitrate from the next picture on, without a keyframe. False = this encoder can't.
    pub fn set_bitrate(&mut self, kbps: u32) -> bool {
        // FFmpeg passes a change on to x264 with the next picture, but not to OpenH264.
        let can = self.name == "libx264";
        if can {
            // SAFETY: a valid context, not in use by a call now.
            set_rate(unsafe { &mut *self.ctx }, kbps);
        }
        can
    }

    /// Encodes one captured picture; returns what came out.
    pub fn encode(&mut self, pixels: &[u8], stride: usize, keyframe: bool, capture_us: u64, request_gen: u64) -> Result<Vec<EncodedFrame>, String> {
        self.scaler.convert(pixels, stride, &self.frame)?;
        // SAFETY: the frame and the context are valid until drop; the encoder takes its own
        // reference to the frame's memory.
        let r = unsafe {
            let f = &mut *self.frame.0;
            f.pts = self.pts;
            f.pict_type = if keyframe { ff::AVPictureType::AV_PICTURE_TYPE_I } else { ff::AVPictureType::AV_PICTURE_TYPE_NONE };
            ff::avcodec_send_frame(self.ctx, f)
        };
        if r < 0 {
            return Err(err(&self.name, r));
        }
        self.inside.push_back((self.pts, capture_us, request_gen));
        self.pts += 1;
        self.collect()
    }

    /// What the encoder has finished.
    pub fn collect(&mut self) -> Result<Vec<EncodedFrame>, String> {
        let mut out = Vec::new();
        loop {
            // SAFETY: valid context and packet; the packet's data is valid until it is unref'd.
            let r = unsafe { ff::avcodec_receive_packet(self.ctx, self.packet) };
            if r == ff::AVERROR(ff::EAGAIN) {
                return Ok(out);
            }
            if r < 0 {
                return Err(err(&self.name, r));
            }
            let (pts, data) = unsafe {
                let p = &*self.packet;
                let d = std::slice::from_raw_parts(p.data, p.size as usize).to_vec();
                (p.pts, d)
            };
            unsafe { ff::av_packet_unref(self.packet) };
            while self.inside.front().is_some_and(|f| f.0 < pts) {
                self.inside.pop_front();
            }
            let Some((_, capture_us, request_gen)) = self.inside.pop_front() else { continue };
            let keyframe = is_keyframe(&data, self.codec);
            out.push(EncodedFrame { data: prepare_access_unit(&data, self.codec, keyframe, None), keyframe, refresh: false, capture_us, request_gen });
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: made in `open`, freed once; both accept null.
        unsafe {
            ff::avcodec_free_context(&mut self.ctx);
            ff::av_packet_free(&mut self.packet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::video::has_parameter_sets;
    use crate::protocol::Mode;

    /// A keyframe when asked for, with parameter sets, one frame out for each one in, and the
    /// capture time and request it was made for.
    #[test]
    fn encodes_without_delay() {
        let p = EncodeParams { width: 320, height: 180, codec: Codec::H264, kbps: 6000, fps: 60, mode: Mode::Fast };
        let mut e = Encoder::new(wl_shm::Format::Xrgb8888, (640, 360), &p).unwrap();
        for i in 0..6u64 {
            let px: Vec<u8> = (0..640 * 360).flat_map(|n| [(n as u64 + i * 9) as u8, (n / 640) as u8, 40, 0]).collect();
            let key = i == 0 || i == 4;
            let out = e.encode(&px, 640 * 4, key, 100 + i, i).unwrap();
            assert_eq!(out.len(), 1, "frame {i} is delayed");
            assert_eq!((out[0].keyframe, out[0].capture_us, out[0].request_gen), (key, 100 + i, i));
            assert_eq!(has_parameter_sets(&out[0].data, Codec::H264), key);
        }
    }

    /// The stream follows a new bitrate without a keyframe, down and up again.
    #[test]
    fn the_bitrate_changes_while_encoding() {
        let p = EncodeParams { width: 320, height: 180, codec: Codec::H264, kbps: 8000, fps: 60, mode: Mode::Fast };
        let mut e = Encoder::new(wl_shm::Format::Xrgb8888, (320, 180), &p).unwrap();
        let mut seed = 1u32;
        let mut second = |e: &mut Encoder, first: bool| {
            let mut bytes = 0;
            for i in 0..60 {
                // Noise: it takes every bit it can get.
                let px: Vec<u8> = (0..320 * 180 * 4)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (seed >> 24) as u8
                    })
                    .collect();
                for f in e.encode(&px, 320 * 4, first && i == 0, 0, 0).unwrap() {
                    // OpenH264 also makes one when the whole picture changes, which noise does.
                    assert!(f.keyframe == (first && i == 0) || e.name != "libx264", "picture {i}");
                    bytes += f.data.len();
                }
            }
            bytes * 8 / 1000
        };
        let before = second(&mut e, true);
        if !e.set_bitrate(2000) {
            assert_ne!(e.name, "libx264");
            return;
        }
        let low = second(&mut e, false);
        assert!(e.set_bitrate(8000));
        let after = second(&mut e, false);
        assert!((6000..10_000).contains(&before) && (1400..3000).contains(&low) && (6000..10_000).contains(&after), "{before}, {low}, {after} kbps");
    }

    /// Prints how many pixels one core encodes in a second: where `More::on_the_processor` comes from.
    /// Processor time, so that other programs don't count.
    #[test]
    #[ignore = "a measurement"]
    fn the_speed_of_one_core() {
        let used = || {
            let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: writes the one value it gets.
            unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t) };
            t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
        };
        for (w, h, kbps) in [(1280, 720, 12_000), (1920, 1080, 20_000), (2560, 1440, 30_000), (3840, 2160, 50_000)] {
            // Lines of "letters" on a light page.
            let page: Vec<u8> = (0..w * (h + 400)).flat_map(|n| {
                let (x, y) = (n % w, n / w);
                let ink = y % 20 < 12 && (x / 9 * 7919 + y / 20 * 104_729) % 7 != 0 && ((x * 31 + y % 20 * 17) ^ (x / 9 * 13)) % 5 < 2;
                if ink { [40, 40, 50, 0] } else { [250, 250, 252, 0] }
            }).collect();
            let speed = |what: &str, step: usize| {
                let p = EncodeParams { width: w as u32, height: h as u32, codec: Codec::H264, kbps, fps: 60, mode: Mode::Fast };
                let mut e = Encoder::new(wl_shm::Format::Xrgb8888, (w as u32, h as u32), &p).unwrap();
                let mut from = 0.0;
                for i in 0..70 {
                    if i == 10 {
                        from = used();
                    }
                    let y = i * step % 400;
                    e.encode(&page[y * w * 4..(y + h) * w * 4], w * 4, i == 0, 0, 0).unwrap();
                }
                println!("{w}x{h} {what}: {:.0} million pixels per core and second ({})", (w * h * 60) as f64 / (used() - from) / 1e6, e.name);
            };
            speed("a page that scrolls", 7);
            speed("a page that stands still", 0);
        }
    }

    /// No keyframe that nobody asked for, also when the whole picture changes (another window). OpenH264
    /// makes one then, and FFmpeg can't tell it not to.
    #[test]
    fn a_changed_picture_makes_no_keyframe() {
        let p = EncodeParams { width: 320, height: 180, codec: Codec::H264, kbps: 6000, fps: 60, mode: Mode::Fast };
        let mut e = Encoder::new(wl_shm::Format::Xrgb8888, (320, 180), &p).unwrap();
        let mut seed = 1u32;
        let mut keys = vec![];
        for i in 0..200 {
            if i % 25 == 0 {
                seed += 1;
            }
            let px: Vec<u8> = (0..320 * 180 * 4u32).map(|n| ((n / 32).wrapping_mul(2_654_435_761).wrapping_mul(seed) >> 24) as u8).collect();
            keys.extend(e.encode(&px, 320 * 4, i == 0, 0, 0).unwrap().iter().filter(|f| f.keyframe).map(|_| i));
        }
        if e.name == "libx264" {
            assert_eq!(keys, [0]);
        }
        assert!(keys.iter().all(|i| i % 25 == 0), "{keys:?}");
    }

    /// White, black and red as BT.709 limited range.
    #[test]
    fn colours_are_bt709_limited() {
        let near = |a: u8, b: i32| (a as i32 - b).abs() <= 2;
        for (bgrx, (y, u, v)) in [([255, 255, 255, 0], (235, 128, 128)), ([0, 0, 0, 0], (16, 128, 128)), ([0, 0, 255, 0], (63, 102, 240))] {
            let px: Vec<u8> = std::iter::repeat_n(bgrx, 64 * 64).flatten().collect();
            for name in SOFTWARE_H264 {
                let out = Frame::new(layout(name), 64, 64).unwrap();
                Scaler::new(wl_shm::Format::Xrgb8888, (64, 64), layout(name), (64, 64)).unwrap().convert(&px, 256, &out).unwrap();
                let got = unsafe {
                    let d = (*out.0).data;
                    (*d[0], *d[1], if layout(name) == Layout::AV_PIX_FMT_NV12 { *d[1].add(1) } else { *d[2] })
                };
                assert!(near(got.0, y) && near(got.1, u) && near(got.2, v), "{bgrx:?} became {got:?}");
            }
        }
    }
}

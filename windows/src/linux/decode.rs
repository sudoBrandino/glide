//! Video decoding through FFmpeg, in software so far.

use crate::bench::BenchDecoder;
use crate::protocol::{Codec, VideoConfig};
use ffmpeg_sys_next as ff;
use std::ffi::c_int;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

/// A decoder and its last picture.
pub struct Decoder {
    ctx: *mut ff::AVCodecContext,
    packet: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    has_picture: bool,
    pts: i64,
    /// Test hook GLIDE_DUMP_FRAME: where the last picture goes (PNG) at the end.
    dump: Option<PathBuf>,
}

impl Decoder {
    pub fn new() -> Result<Decoder, String> {
        // SAFETY: allocations owned by this value, freed on drop.
        let d = unsafe {
            Decoder {
                ctx: null_mut(),
                packet: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
                has_picture: false,
                pts: 0,
                dump: crate::util::test_hook("GLIDE_DUMP_FRAME").map(PathBuf::from),
            }
        };
        if d.packet.is_null() || d.frame.is_null() {
            return Err("out of memory".into());
        }
        Ok(d)
    }

    fn open(&mut self, codec: Codec) -> Result<(), String> {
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
            self.ctx = ff::avcodec_alloc_context3(c);
            if self.ctx.is_null() {
                return Err("out of memory".into());
            }
            // No frame of delay: threads share one picture instead of each taking its own.
            (*self.ctx).flags |= ff::AV_CODEC_FLAG_LOW_DELAY as c_int;
            (*self.ctx).thread_type = ff::FF_THREAD_SLICE as c_int;
            (*self.ctx).thread_count = 0;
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
                let next = ff::av_frame_alloc();
                if next.is_null() {
                    return Err("out of memory".into());
                }
                let r = ff::avcodec_receive_frame(self.ctx, next);
                if r < 0 {
                    let mut next = next;
                    ff::av_frame_free(&mut next);
                    return if r == ff::AVERROR(ff::EAGAIN) { Ok(n) } else { Err(format!("decode: error {r}")) };
                }
                ff::av_frame_free(&mut self.frame);
                self.frame = next;
                self.has_picture = true;
                n += 1;
            }
        }
    }

    /// The last picture as RGBA.
    pub fn picture(&self) -> Option<crate::clipboard::Rgba> {
        if !self.has_picture {
            return None;
        }
        // SAFETY: the frame holds a decoded picture whose size and format the context is made for;
        // the output has `w * 4` bytes for each of its `h` rows.
        unsafe {
            let f = &*self.frame;
            let (w, h) = (f.width, f.height);
            let fmt = std::mem::transmute::<c_int, ff::AVPixelFormat>(f.format);
            let how = ff::SwsFlags::SWS_POINT as c_int;
            let ctx = ff::sws_getContext(w, h, fmt, w, h, ff::AVPixelFormat::AV_PIX_FMT_RGBA, how, null_mut(), null_mut(), null());
            if ctx.is_null() {
                return None;
            }
            let bt709 = ff::sws_getCoefficients(ff::SWS_CS_ITU709 as c_int);
            ff::sws_setColorspaceDetails(ctx, bt709, 0, bt709, 1, 0, 1 << 16, 1 << 16);
            let mut data = vec![0u8; w as usize * h as usize * 4];
            let (dst, strides) = ([data.as_mut_ptr(), null_mut(), null_mut(), null_mut()], [w * 4, 0, 0, 0]);
            ff::sws_scale(ctx, f.data.as_ptr().cast(), f.linesize.as_ptr(), 0, h, dst.as_ptr(), strides.as_ptr());
            ff::sws_freeContext(ctx);
            Some(crate::clipboard::Rgba { w: w as u32, h: h as u32, px: data })
        }
    }
}

impl BenchDecoder for Decoder {
    fn configure(&mut self, cfg: &VideoConfig) -> Result<(), String> {
        self.open(cfg.codec)
    }
    fn decode(&mut self, data: &[u8], _keyframe: bool) -> Result<u32, String> {
        self.decode_unit(data)
    }
    fn describe_json(&self) -> String {
        "{\"name\":\"FFmpeg software\",\"hw\":false}".into()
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
        }
    }
}

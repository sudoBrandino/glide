//! Video and cursor logic without Win32: encoded size for a viewer's `ViewSize`, codec choice,
//! bitrate, Annex-B checks/normalization for encoder output, and cursor bitmap conversion
//! (GDI color/monochrome cursors → BGRA straight alpha, top-down, ≤ 256 px).

use crate::protocol::{Codec, Mode, VideoConfig, CAP_HEVC_420};
use std::borrow::Cow;

/// Widest encoded frame the host produces (hardware encoders handle 4K at 60 fps).
pub const MAX_ENCODE_WIDTH: u32 = 3840;
/// Tallest encoded frame (portrait 4K panels; H.264 level 5.1 / HEVC limits).
pub const MAX_ENCODE_HEIGHT: u32 = 4096;
/// Sanity limits for a viewer's reported view size (mac/Sources/GlideCore/ViewSize.swift).
pub const VIEW_MIN_W: u32 = 320;
pub const VIEW_MIN_H: u32 = 200;
pub const VIEW_MAX: u32 = 16384;
/// Largest cursor shape sent (§3).
pub const MAX_CURSOR: u32 = 256;

/// The view size to use for a reported `w` x `h`: None when unknown (either is 0), else clamped.
pub fn clamp_view(w: u16, h: u16) -> Option<(u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    Some(((w as u32).clamp(VIEW_MIN_W, VIEW_MAX), (h as u32).clamp(VIEW_MIN_H, VIEW_MAX)))
}

/// Encoded size for a `native_w` x `native_h` output: width ≤ min(native, viewer width, 3840),
/// height ≤ 4096, aspect kept, both even and ≥ 2; H.264 within what every decoder takes
/// (`fit_h264`). Never upscales.
pub fn encode_size(native_w: u32, native_h: u32, view_w: Option<u32>, codec: Codec) -> (u32, u32) {
    let (nw, nh) = (native_w.max(2), native_h.max(2));
    let mut limit = MAX_ENCODE_WIDTH.min(nw);
    if let Some(v) = view_w {
        limit = limit.min(v.max(VIEW_MIN_W));
    }
    let (mut w, mut h) = (nw, nh);
    if w > limit {
        h = (h as u64 * limit as u64 / w as u64) as u32;
        w = limit;
    }
    if h > MAX_ENCODE_HEIGHT {
        w = (w as u64 * MAX_ENCODE_HEIGHT as u64 / h as u64) as u32;
        h = MAX_ENCODE_HEIGHT;
    }
    if codec == Codec::H264 {
        (w, h) = fit_h264(w, h);
    }
    ((w & !1).max(2), (h & !1).max(2))
}

/// The largest H.264 picture: 36864 blocks of 16x16 pixels (level 5.2; 4096x2304). Many graphics
/// cards decode no larger ones, while HEVC goes further (PROTOCOL.md §3).
const H264_MAX_BLOCKS: u32 = 36_864;

/// `w` x `h` made smaller in its shape until H.264 decoders take it: 16 pixels less wide at a time.
fn fit_h264(w: u32, h: u32) -> (u32, u32) {
    let fits = |&(w, h): &(u32, u32)| w.div_ceil(16) * h.div_ceil(16) <= H264_MAX_BLOCKS;
    (0..w / 16).map(|i| w - 16 * i).map(|nw| (nw, (h as u64 * nw as u64 / w as u64) as u32)).find(fits).unwrap_or((w, h))
}

/// Codec for a viewer's `codec_caps`: HEVC when it decodes HEVC and an HEVC encoder exists,
/// else H.264 (also for a viewer that names no codec, or only ones this host can't encode —
/// every Glide viewer decodes H.264).
pub fn choose_codec(codec_caps: u32, hevc_available: bool) -> Codec {
    if codec_caps & CAP_HEVC_420 != 0 && hevc_available {
        Codec::Hevc
    } else {
        Codec::H264
    }
}

/// Default bitrate: about 0.13 bits per pixel per frame at 60 fps (≈ 29 Mbps at 2560x1440),
/// HEVC 25 % less, clamped to 6–80 Mbps. `fps` scales it sublinearly.
pub fn default_bitrate_kbps(w: u32, h: u32, fps: u32, codec: Codec, mode: Mode) -> u32 {
    let fps = fps.clamp(10, 240) as f64;
    let pixels = (w as f64) * (h as f64);
    let mut kbps = pixels * 60.0 * 0.13 / 1000.0 * (fps / 60.0).sqrt();
    if codec == Codec::Hevc {
        kbps *= 0.75;
    }
    if mode == Mode::Sharp {
        kbps *= 1.5; // four times the color samples, which compress better than brightness
    }
    (kbps as u32).clamp(6_000, 80_000)
}

/// Runtime failures per encoder on one capture device. An encoder is tried last ("avoided") only
/// after `DEMOTE_AFTER` failures: one failure is often transient (a mode change, a driver hiccup)
/// and the GPU encoder is worth another try. A failure after the encoder ran `FRESH_AFTER` counts
/// as the first one again.
#[derive(Debug, Default)]
pub struct EncoderFailures {
    counts: Vec<(String, u32)>,
}

impl EncoderFailures {
    pub const DEMOTE_AFTER: u32 = 2;
    pub const FRESH_AFTER: std::time::Duration = std::time::Duration::from_secs(300);

    /// Records a failure of `name`, which had run for `ran`; returns its failure count.
    pub fn record(&mut self, name: &str, ran: std::time::Duration) -> u32 {
        let i = match self.counts.iter().position(|(n, _)| n == name) {
            Some(i) => i,
            None => {
                self.counts.push((name.to_string(), 0));
                self.counts.len() - 1
            }
        };
        let c = &mut self.counts[i].1;
        *c = if ran >= Self::FRESH_AFTER { 1 } else { c.saturating_add(1) };
        *c
    }

    /// Encoders to try last.
    pub fn avoid(&self) -> Vec<String> {
        self.counts.iter().filter(|(_, c)| *c >= Self::DEMOTE_AFTER).map(|(n, _)| n.clone()).collect()
    }

    pub fn clear(&mut self) {
        self.counts.clear();
    }
}

/// When the frame after one started at `start` (scheduled for `due`) may start, at `period` per
/// frame: on the schedule (`due + period`, so encode and send time don't add to the interval),
/// except after a frame that started a whole period late (idle screen, slow encode): then
/// `start + period`, so no burst follows to "catch up".
pub fn next_frame_due(due: std::time::Instant, start: std::time::Instant, period: std::time::Duration) -> std::time::Instant {
    let base = if start.saturating_duration_since(due) >= period { start } else { due };
    base + period
}

/// The VideoConfig for an encoded stream. `scale` = the monitor's DPI scale (1.0 = 96 dpi).
pub fn video_config(w: u32, h: u32, codec: Codec, mode: Mode, scale: f32) -> VideoConfig {
    VideoConfig { width: w as u16, height: h as u16, codec, chroma: (mode == Mode::Sharp).into(), color: 0, scale: if scale.is_finite() && scale > 0.0 { scale } else { 1.0 } }
}

/// Calls `f` for each non-empty NAL unit (start code removed) until `f` returns `false`.
fn for_each_nal<'a>(data: &'a [u8], mut f: impl FnMut(&'a [u8]) -> bool) {
    let mut i = 0;
    let mut cur_payload: Option<usize> = None;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let sc = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            if let Some(p) = cur_payload {
                if sc > p && !f(&data[p..sc]) {
                    return;
                }
            }
            cur_payload = Some(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    if let Some(p) = cur_payload {
        if data.len() > p {
            let _ = f(&data[p..]);
        }
    }
}

/// NAL units of an Annex-B stream (start code removed), with 3- or 4-byte start codes.
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    for_each_nal(data, |n| {
        out.push(n);
        true
    });
    out
}

fn nal_type(codec: Codec, nal: &[u8]) -> u8 {
    match codec {
        Codec::Hevc => (nal[0] >> 1) & 0x3F,
        _ => nal[0] & 0x1F,
    }
}

/// The stream carries its parameter sets (H.264 SPS+PPS; HEVC VPS+SPS+PPS).
pub fn has_parameter_sets(data: &[u8], codec: Codec) -> bool {
    let (mut a, mut b, mut c) = (false, false, false);
    for_each_nal(data, |n| {
        let t = nal_type(codec, n);
        match codec {
            Codec::Hevc => {
                if t == 32 {
                    a = true;
                } else if t == 33 {
                    b = true;
                } else if t == 34 {
                    c = true;
                }
                !(a && b && c)
            }
            _ => {
                if t == 7 {
                    a = true;
                } else if t == 8 {
                    b = true;
                }
                !(a && b)
            }
        }
    });
    match codec {
        Codec::Hevc => a && b && c,
        _ => a && b,
    }
}

/// The parameter-set NAL units of `data` (H.264 SPS + PPS; HEVC VPS + SPS + PPS) as Annex-B with
/// 4-byte start codes, when it has all of them. The encoder caches these from in-band keyframes:
/// some encoders put them only in the first IDR, and `MF_MT_MPEG_SEQUENCE_HEADER` can be missing.
pub fn extract_parameter_sets(data: &[u8], codec: Codec) -> Option<Vec<u8>> {
    if !has_parameter_sets(data, codec) {
        return None;
    }
    let mut out = Vec::new();
    for_each_nal(data, |n| {
        let t = nal_type(codec, n);
        let ps = match codec {
            Codec::Hevc => (32..=34).contains(&t),
            _ => t == 7 || t == 8,
        };
        if ps {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(n);
        }
        true
    });
    Some(out)
}

/// The access unit contains an IDR/IRAP picture.
pub fn is_keyframe(data: &[u8], codec: Codec) -> bool {
    let mut found = false;
    for_each_nal(data, |n| {
        let t = nal_type(codec, n);
        found = match codec {
            Codec::Hevc => (16..=21).contains(&t),
            _ => t == 5,
        };
        !found
    });
    found
}

/// True when `data` is already normalized to 4-byte Annex-B start codes (`00 00 00 01`) with no
/// 3-byte start codes, no leading bytes before the first start code, and no empty NAL units
/// (or contains no start codes at all, in which case `normalize_annexb` returns it unchanged).
pub fn is_normalized_annexb(data: &[u8]) -> bool {
    let mut i = 0;
    let mut prev_payload: Option<usize> = None;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if i == 0 || data[i - 1] != 0 {
                return false;
            }
            let sc = i - 1;
            match prev_payload {
                None => {
                    if sc != 0 {
                        return false;
                    }
                }
                Some(p) => {
                    if sc <= p {
                        return false;
                    }
                }
            }
            prev_payload = Some(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    match prev_payload {
        None => true,
        Some(p) => p < data.len(),
    }
}

/// Re-frames an Annex-B stream with 4-byte start codes (§3), borrowing `data` without copying
/// when it already uses 4-byte start codes (or contains no start codes).
pub fn normalize_annexb_cow(data: &[u8]) -> Cow<'_, [u8]> {
    if is_normalized_annexb(data) {
        return Cow::Borrowed(data);
    }
    let nals = nal_units(data);
    if nals.is_empty() {
        return Cow::Borrowed(data);
    }
    let mut out = Vec::with_capacity(data.len() + nals.len());
    for n in nals {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(n);
    }
    Cow::Owned(out)
}

/// Re-frames an Annex-B stream with 4-byte start codes (§3). Data that doesn't start with a
/// start code is returned unchanged.
pub fn normalize_annexb(data: &[u8]) -> Vec<u8> {
    normalize_annexb_cow(data).into_owned()
}

/// A keyframe as sent: parameter sets in-band. If the encoder didn't include them, prepend
/// `sequence_header` (MF_MT_MPEG_SEQUENCE_HEADER, Annex-B). Always 4-byte start codes; borrows
/// `data` without copying when already normalized and no prepend is needed.
pub fn prepare_access_unit_cow<'a>(data: &'a [u8], codec: Codec, keyframe: bool, sequence_header: Option<&[u8]>) -> Cow<'a, [u8]> {
    if keyframe && !has_parameter_sets(data, codec) {
        if let Some(sh) = sequence_header.filter(|s| !s.is_empty()) {
            let sh_norm = normalize_annexb_cow(sh);
            let data_norm = normalize_annexb_cow(data);
            let mut v = Vec::with_capacity(sh_norm.len() + data_norm.len());
            v.extend_from_slice(&sh_norm);
            v.extend_from_slice(&data_norm);
            return Cow::Owned(v);
        }
    }
    normalize_annexb_cow(data)
}

/// A keyframe as sent: parameter sets in-band. If the encoder didn't include them, prepend
/// `sequence_header` (MF_MT_MPEG_SEQUENCE_HEADER, Annex-B). Always 4-byte start codes.
pub fn prepare_access_unit(data: &[u8], codec: Codec, keyframe: bool, sequence_header: Option<&[u8]>) -> Vec<u8> {
    prepare_access_unit_cow(data, codec, keyframe, sequence_header).into_owned()
}

// ---------------------------------------------------------------- partial desktop copies

/// A region in texture pixels: (left, top, right, bottom), right/bottom exclusive.
pub type PxBox = (u32, u32, u32, u32);

/// More changed regions than this: one full copy is cheaper than many small ones.
pub const MAX_PARTIAL_REGIONS: usize = 64;

/// Which regions of the desktop copy to update for a frame whose changed regions (DXGI dirty rects
/// and move destinations, `(left, top, right, bottom)`) are `changed`, on a `w` x `h` texture.
/// None = copy the whole texture: no regions (DXGI reported an update without saying where), too
/// many, or together at least 2/3 of the area. Clip to the texture, falling back to a full copy
/// if even one entry doesn't describe a valid region.
pub fn plan_partial_copy(changed: &[(i32, i32, i32, i32)], w: u32, h: u32) -> Option<Vec<PxBox>> {
    let mut out = Vec::new();
    plan_partial_copy_into(changed.iter().copied(), w, h, &mut out);
    (!out.is_empty()).then_some(out)
}

/// The capture loop feeds both DXGI lists straight into the same buffer each frame.
/// An empty output always means a full copy, including after a failed partial plan.
pub(super) fn plan_partial_copy_into(changed: impl Iterator<Item = (i32, i32, i32, i32)>, w: u32, h: u32, out: &mut Vec<PxBox>) {
    out.clear();
    let (wi, hi) = (w.min(i32::MAX as u32) as i32, h.min(i32::MAX as u32) as i32);
    let pixels = u64::from(w) * u64::from(h);
    let limit = pixels - pixels / 3;
    let mut area = 0u64;
    for (i, (l, t, r, b)) in changed.enumerate() {
        let (l, t, r, b) = (l.clamp(0, wi), t.clamp(0, hi), r.clamp(0, wi), b.clamp(0, hi));
        if i >= MAX_PARTIAL_REGIONS || l >= r || t >= b {
            out.clear();
            return;
        }
        let mut next = (l as u32, t as u32, r as u32, b as u32);
        // DXGI often splits a band into adjacent rectangles. Join consecutive spans in
        // one pass, saving both a copy and an HDR draw without touching any extra pixels.
        if let Some(&prev) = out.last() {
            if let Some(joined) = join_spans(prev, next) {
                area -= box_area(prev);
                out.pop();
                next = joined;
            }
        }
        area += box_area(next);
        if area >= limit {
            out.clear();
            return;
        }
        out.push(next);
    }
}

fn box_area((l, t, r, b): PxBox) -> u64 {
    u64::from(r - l) * u64::from(b - t)
}

fn join_spans((l, t, r, b): PxBox, (x, y, u, v): PxBox) -> Option<PxBox> {
    if t == y && b == v && l <= u && x <= r {
        Some((l.min(x), t, r.max(u), b))
    } else if l == x && r == u && t <= v && y <= b {
        Some((l, t.min(y), r, b.max(v)))
    } else {
        None
    }
}

// ---------------------------------------------------------------- cursor bitmaps

/// A cursor shape ready to send: BGRA, straight alpha, top-down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorImage {
    pub w: u32,
    pub h: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub bgra: Vec<u8>,
}

fn px(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]])
}

/// Pixels that invert the screen can't be shown as such: draw them black with a white outline
/// (so an I-beam stays visible on dark and light backgrounds).
fn outline_inverted(out: &mut [u8], invert: &[bool], w: usize, h: usize) {
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if invert[i] || out[i * 4 + 3] != 0 {
                continue;
            }
            let near = (y.saturating_sub(1)..(y + 2).min(h)).any(|yy| (x.saturating_sub(1)..(x + 2).min(w)).any(|xx| invert[yy * w + xx]));
            if near {
                out[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
}

/// Monochrome cursor (GDI `hbmMask` only, height 2h: AND mask on top, XOR mask below), as
/// 32-bpp top-down pixels (GetDIBits output: 0 = black, 0xFFFFFF = white).
/// AND 0 / XOR 0 = black, AND 0 / XOR 1 = white, AND 1 / XOR 0 = transparent, AND 1 / XOR 1 = invert.
pub fn mono_cursor(mask32: &[u8], w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; w * h * 4];
    let mut invert = vec![false; w * h];
    for i in 0..w * h {
        let and = px(mask32, i) & 0xFF_FFFF != 0;
        let xor = px(mask32, w * h + i) & 0xFF_FFFF != 0;
        let v: [u8; 4] = match (and, xor) {
            (false, false) => [0, 0, 0, 255],
            (false, true) => [255, 255, 255, 255],
            (true, false) => [0, 0, 0, 0],
            (true, true) => {
                invert[i] = true;
                [0, 0, 0, 255]
            }
        };
        out[i * 4..i * 4 + 4].copy_from_slice(&v);
    }
    outline_inverted(&mut out, &invert, w, h);
    out
}

/// Color cursor (`hbmColor`, 32-bpp top-down BGRA) with its AND mask (32-bpp, same size).
/// With an alpha channel (any nonzero alpha) the alpha is used as is; without, the mask gives
/// transparency and masked pixels with nonzero color invert the screen.
pub fn color_cursor(color: &[u8], mask32: Option<&[u8]>, w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let n = w * h;
    let mut out = color[..n * 4].to_vec();
    if (0..n).any(|i| color[i * 4 + 3] != 0) {
        return out;
    }
    let mut invert = vec![false; n];
    for i in 0..n {
        let masked = mask32.is_some_and(|m| px(m, i) & 0xFF_FFFF != 0);
        let rgb = px(color, i) & 0xFF_FFFF;
        if !masked {
            out[i * 4 + 3] = 255;
        } else if rgb != 0 {
            invert[i] = true;
            out[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
        } else {
            out[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 0]);
        }
    }
    outline_inverted(&mut out, &invert, w, h);
    out
}

/// DXGI `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME`: 1-bpp AND mask (top `h` rows) followed by
/// 1-bpp XOR mask (bottom `h` rows), each row `pitch` bytes, MSB first.
pub fn dxgi_mono_cursor(data: &[u8], w: u32, h: u32, pitch: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }
    let (w, h, pitch) = (w as usize, h as usize, pitch as usize);
    let row_bytes = w.div_ceil(8);
    if pitch < row_bytes {
        return None;
    }
    let last_xor_row = h.checked_mul(2)?.checked_sub(1)?.checked_mul(pitch)?;
    if data.len() < last_xor_row.checked_add(row_bytes)? {
        return None;
    }
    let n = w.checked_mul(h)?;
    let mut out = vec![0u8; n.checked_mul(4)?];
    let mut invert = vec![false; n];
    for y in 0..h {
        let and_row = y * pitch;
        let xor_row = (y + h) * pitch;
        for x in 0..w {
            let bit = 0x80u8 >> (x & 7);
            let byte = x >> 3;
            let and = data[and_row + byte] & bit != 0;
            let xor = data[xor_row + byte] & bit != 0;
            let i = y * w + x;
            let v: [u8; 4] = match (and, xor) {
                (false, false) => [0, 0, 0, 255],
                (false, true) => [255, 255, 255, 255],
                (true, false) => [0, 0, 0, 0],
                (true, true) => {
                    invert[i] = true;
                    [0, 0, 0, 255]
                }
            };
            out[i * 4..i * 4 + 4].copy_from_slice(&v);
        }
    }
    outline_inverted(&mut out, &invert, w, h);
    Some(out)
}

/// DXGI `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR`: 32-bpp top-down BGRA straight alpha, `pitch` bytes/row.
pub fn dxgi_color_cursor(data: &[u8], w: u32, h: u32, pitch: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }
    let (w, h, pitch) = (w as usize, h as usize, pitch as usize);
    let row_bytes = w.checked_mul(4)?;
    if pitch < row_bytes {
        return None;
    }
    let last_row = h.checked_sub(1)?.checked_mul(pitch)?;
    if data.len() < last_row.checked_add(row_bytes)? {
        return None;
    }
    let mut out = vec![0u8; row_bytes.checked_mul(h)?];
    for y in 0..h {
        let src = y * pitch;
        let dst = y * row_bytes;
        out[dst..dst + row_bytes].copy_from_slice(&data[src..src + row_bytes]);
    }
    Some(out)
}

/// DXGI `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR`: 32-bpp top-down `[B, G, R, mask]`, where
/// `mask == 0` is an opaque RGB pixel and `mask != 0` XORs RGB with the screen (0 = transparent,
/// nonzero = invert → black with white outline).
pub fn dxgi_masked_color_cursor(data: &[u8], w: u32, h: u32, pitch: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }
    let (w, h, pitch) = (w as usize, h as usize, pitch as usize);
    let row_bytes = w.checked_mul(4)?;
    if pitch < row_bytes {
        return None;
    }
    let last_row = h.checked_sub(1)?.checked_mul(pitch)?;
    if data.len() < last_row.checked_add(row_bytes)? {
        return None;
    }
    let n = w.checked_mul(h)?;
    let mut out = vec![0u8; n.checked_mul(4)?];
    let mut invert = vec![false; n];
    for y in 0..h {
        let row = y * pitch;
        for x in 0..w {
            let s = row + x * 4;
            let (b, g, r, mask) = (data[s], data[s + 1], data[s + 2], data[s + 3]);
            let i = y * w + x;
            if mask == 0 {
                out[i * 4..i * 4 + 4].copy_from_slice(&[b, g, r, 255]);
            } else if (b | g | r) != 0 {
                invert[i] = true;
                out[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
            } else {
                out[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    outline_inverted(&mut out, &invert, w, h);
    Some(out)
}

/// Fits a shape for sending: scales by `scale` (encoded / native pixels, ≤ 1 shrinks with an
/// area filter in premultiplied space) and crops to at most 256 x 256 around the hotspot.
pub fn fit_cursor(img: CursorImage, scale: f32) -> CursorImage {
    let img = if scale.is_finite() && scale > 0.0 && scale < 0.99 { downscale(&img, scale) } else { img };
    if img.w <= MAX_CURSOR && img.h <= MAX_CURSOR {
        return img;
    }
    let cw = img.w.min(MAX_CURSOR);
    let ch = img.h.min(MAX_CURSOR);
    let x0 = img.hot_x.saturating_sub(cw / 2).min(img.w - cw);
    let y0 = img.hot_y.saturating_sub(ch / 2).min(img.h - ch);
    let mut bgra = Vec::with_capacity((cw * ch * 4) as usize);
    for y in y0..y0 + ch {
        let s = ((y * img.w + x0) * 4) as usize;
        bgra.extend_from_slice(&img.bgra[s..s + (cw * 4) as usize]);
    }
    CursorImage { w: cw, h: ch, hot_x: (img.hot_x - x0).min(cw - 1), hot_y: (img.hot_y - y0).min(ch - 1), bgra }
}

fn downscale(img: &CursorImage, scale: f32) -> CursorImage {
    let nw = ((img.w as f32 * scale).round() as u32).max(1);
    let nh = ((img.h as f32 * scale).round() as u32).max(1);
    let mut bgra = vec![0u8; (nw * nh * 4) as usize];
    let (fx, fy) = (img.w as f32 / nw as f32, img.h as f32 / nh as f32);
    for y in 0..nh {
        let (sy0, sy1) = ((y as f32 * fy) as u32, (((y + 1) as f32 * fy).ceil() as u32).min(img.h));
        for x in 0..nw {
            let (sx0, sx1) = ((x as f32 * fx) as u32, (((x + 1) as f32 * fx).ceil() as u32).min(img.w));
            let mut acc = [0f32; 4];
            let mut n = 0f32;
            for sy in sy0..sy1.max(sy0 + 1) {
                for sx in sx0..sx1.max(sx0 + 1) {
                    let i = ((sy * img.w + sx) * 4) as usize;
                    let a = img.bgra[i + 3] as f32 / 255.0;
                    for (c, v) in acc.iter_mut().take(3).enumerate() {
                        *v += img.bgra[i + c] as f32 * a;
                    }
                    acc[3] += a;
                    n += 1.0;
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            let a = acc[3] / n;
            if a > 0.0 {
                for (c, v) in acc.iter().take(3).enumerate() {
                    bgra[o + c] = (v / acc[3]).round().clamp(0.0, 255.0) as u8;
                }
            }
            bgra[o + 3] = (a * 255.0).round() as u8;
        }
    }
    let hx = ((img.hot_x as f32 * scale) as u32).min(nw - 1);
    let hy = ((img.hot_y as f32 * scale) as u32).min(nh - 1);
    CursorImage { w: nw, h: nh, hot_x: hx, hot_y: hy, bgra }
}

#[cfg(test)]
mod tests {
    #[test]
    fn encoder_failures_demote_after_two() {
        use std::time::Duration;
        let mut f = EncoderFailures::default();
        assert_eq!(f.record("NVENC", Duration::from_secs(10)), 1);
        assert!(f.avoid().is_empty(), "one failure: try it again first");
        assert_eq!(f.record("NVENC", Duration::from_secs(1)), 2);
        assert_eq!(f.avoid(), vec!["NVENC".to_string()]);
        assert_eq!(f.record("MS", Duration::from_secs(1)), 1);
        assert_eq!(f.avoid(), vec!["NVENC".to_string()]);
        // After a long good run, a failure counts as the first again.
        assert_eq!(f.record("NVENC", EncoderFailures::FRESH_AFTER), 1);
        assert!(f.avoid().is_empty());
        f.record("NVENC", Duration::ZERO);
        f.clear();
        assert!(f.avoid().is_empty());
    }

    use super::*;
    use crate::protocol::{HostMsg, CAP_H264_420, CAP_HEVC_444};

    #[test]
    fn view_clamp() {
        assert_eq!(clamp_view(0, 1080), None);
        assert_eq!(clamp_view(1, 1), Some((320, 200)));
        assert_eq!(clamp_view(2560, 1440), Some((2560, 1440)));
        assert_eq!(clamp_view(u16::MAX, u16::MAX), Some((16384, 16384)));
    }

    #[test]
    fn encode_sizes() {
        let encode_size = |w, h, view| encode_size(w, h, view, Codec::Hevc);
        assert_eq!(encode_size(2560, 1440, None), (2560, 1440));
        assert_eq!(encode_size(2560, 1440, Some(1920)), (1920, 1080));
        assert_eq!(encode_size(3840, 2160, Some(5120)), (3840, 2160), "never upscales");
        assert_eq!(encode_size(5120, 2880, None), (3840, 2160), "3840 cap");
        assert_eq!(encode_size(1366, 768, Some(1440)), (1366, 768));
        assert_eq!(encode_size(1366, 768, Some(1000)), (1000, 562));
        assert_eq!(encode_size(1365, 767, None), (1364, 766), "even");
        assert_eq!(encode_size(2160, 3840, None), (2160, 3840), "portrait");
        assert_eq!(encode_size(2160, 7680, None), (1152, 4096), "height cap");
        assert_eq!(encode_size(0, 0, Some(1)), (2, 2));
        assert_eq!(encode_size(3440, 1440, Some(320)), (320, 132));
        // The same numbers as on the Mac (SessionLifecycleTests.swift).
        for (size, want) in [((3840, 2160), (3840, 2160)), ((3840, 2400), (3840, 2400)), ((2160, 3840), (2160, 3840)), ((3840, 2560), (3744, 2496)), ((3000, 4000), (2648, 3530))] {
            assert_eq!(super::encode_size(size.0, size.1, None, Codec::H264), want);
            assert_eq!(encode_size(size.0, size.1, None), size);
        }
    }

    #[test]
    fn codec_choice_and_bitrate() {
        assert_eq!(choose_codec(CAP_HEVC_420 | CAP_H264_420, true), Codec::Hevc);
        assert_eq!(choose_codec(CAP_HEVC_420 | CAP_H264_420, false), Codec::H264);
        assert_eq!(choose_codec(CAP_H264_420 | CAP_HEVC_444, true), Codec::H264);
        assert_eq!(choose_codec(0, true), Codec::H264);
        let b = default_bitrate_kbps(2560, 1440, 60, Codec::H264, Mode::Fast);
        assert!((20_000..=40_000).contains(&b), "{b}");
        let hevc = default_bitrate_kbps(2560, 1440, 60, Codec::Hevc, Mode::Hybrid);
        assert!(hevc < b && hevc < default_bitrate_kbps(2560, 1440, 60, Codec::Hevc, Mode::Sharp));
        assert_eq!(default_bitrate_kbps(320, 200, 30, Codec::H264, Mode::Fast), 6_000);
        assert_eq!(default_bitrate_kbps(3840, 2160, 240, Codec::H264, Mode::Fast), 80_000);
        assert_eq!(video_config(1920, 1080, Codec::Hevc, Mode::Sharp, 1.0).chroma, 1);
        let c = video_config(1920, 1080, Codec::Hevc, Mode::Hybrid, f32::NAN);
        assert_eq!(c.scale, 1.0);
        // VideoConfig {1920x1080 HEVC 4:2:0 BT.709 scale 1.5}
        let e = HostMsg::VideoConfig(video_config(1920, 1080, Codec::Hevc, Mode::Fast, 1.5)).encode();
        assert_eq!(crate::util::hex(&e), "03800738040100000000c03f");
    }

    #[test]
    fn annexb_helpers() {
        let sps = [0x67, 1, 2];
        let pps = [0x68, 3];
        let idr = [0x65, 9, 9, 0, 0, 3, 1];
        let mut au = vec![0, 0, 1];
        au.extend_from_slice(&idr);
        assert!(is_keyframe(&au, Codec::H264));
        assert!(!has_parameter_sets(&au, Codec::H264));
        let mut sh = vec![0, 0, 0, 1];
        sh.extend_from_slice(&sps);
        sh.extend_from_slice(&[0, 0, 1]);
        sh.extend_from_slice(&pps);
        let out = prepare_access_unit(&au, Codec::H264, true, Some(&sh));
        let mut want = vec![0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1];
        want.extend_from_slice(&idr);
        assert_eq!(out, want);
        assert!(has_parameter_sets(&out, Codec::H264));
        // Already in-band: unchanged apart from start codes.
        assert_eq!(prepare_access_unit(&out, Codec::H264, true, Some(&sh)), out);
        // P frame: no parameter sets added.
        let p = [0, 0, 0, 1, 0x41, 7];
        assert_eq!(prepare_access_unit(&p, Codec::H264, false, Some(&sh)), p.to_vec());
        assert!(!is_keyframe(&p, Codec::H264));
        // HEVC: VPS 32, SPS 33, PPS 34, IDR_W_RADL 19.
        let hevc = [0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, 0x44, 1, 0, 0, 1, 0x26, 1, 5];
        assert!(has_parameter_sets(&hevc, Codec::Hevc));
        assert!(is_keyframe(&hevc, Codec::Hevc));
        assert_eq!(nal_units(&hevc).len(), 4);
        assert_eq!(normalize_annexb(b"\x01\x02"), vec![1, 2], "no start code: unchanged");
    }

    #[test]
    fn annexb_fast_path_and_edge_cases() {
        // Pure 4-byte single NAL and multi-NAL (including emulation-prevention 00 00 03 01): borrowed.
        let four_single = [0, 0, 0, 1, 0x41, 0x9A, 0, 0, 3, 1, 0x55];
        assert!(is_normalized_annexb(&four_single));
        assert!(matches!(normalize_annexb_cow(&four_single), Cow::Borrowed(b) if b == four_single));

        let four_multi = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9];
        assert!(is_normalized_annexb(&four_multi));
        assert!(matches!(normalize_annexb_cow(&four_multi), Cow::Borrowed(b) if b == four_multi));
        assert!(matches!(prepare_access_unit_cow(&four_multi, Codec::H264, true, Some(&[0, 0, 1, 0x67])), Cow::Borrowed(b) if b == four_multi));

        // Pure 3-byte start codes: owned & expanded to 4-byte.
        let three = [0, 0, 1, 0x65, 0xAA, 0, 0, 1, 0x41, 0xBB];
        assert!(!is_normalized_annexb(&three));
        assert!(matches!(normalize_annexb_cow(&three), Cow::Owned(ref v) if v == &[0, 0, 0, 1, 0x65, 0xAA, 0, 0, 0, 1, 0x41, 0xBB]));

        // Mixed 4-byte then 3-byte (and vice versa): owned & normalized.
        let mixed_4_3 = [0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2];
        assert!(!is_normalized_annexb(&mixed_4_3));
        assert_eq!(normalize_annexb(&mixed_4_3), vec![0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2]);
        let mixed_3_4 = [0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2];
        assert!(!is_normalized_annexb(&mixed_3_4));
        assert_eq!(normalize_annexb(&mixed_3_4), vec![0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2]);

        // Edge cases: empty, no start codes, extra leading zero, leading garbage, empty NAL, trailing start code.
        assert!(matches!(normalize_annexb_cow(b""), Cow::Borrowed(b"")));
        assert!(matches!(normalize_annexb_cow(b"\x01\x02\x03"), Cow::Borrowed(b"\x01\x02\x03")));

        let extra_zero = [0, 0, 0, 0, 1, 0x65, 7];
        assert!(!is_normalized_annexb(&extra_zero));
        assert_eq!(normalize_annexb(&extra_zero), vec![0, 0, 0, 1, 0x65, 7]);

        let leading_garbage = [0xFF, 0, 0, 0, 1, 0x65, 7];
        assert!(!is_normalized_annexb(&leading_garbage));
        assert_eq!(normalize_annexb(&leading_garbage), vec![0, 0, 0, 1, 0x65, 7]);

        let empty_nal = [0, 0, 0, 1, 0, 0, 0, 1, 0x65, 7];
        assert!(!is_normalized_annexb(&empty_nal));
        assert_eq!(normalize_annexb(&empty_nal), vec![0, 0, 0, 1, 0x65, 7]);

        let trailing_sc = [0, 0, 0, 1, 0x65, 7, 0, 0, 0, 1];
        assert!(!is_normalized_annexb(&trailing_sc));
        assert_eq!(normalize_annexb(&trailing_sc), vec![0, 0, 0, 1, 0x65, 7]);

        let only_sc = [0, 0, 0, 1];
        assert!(!is_normalized_annexb(&only_sc));
        assert_eq!(normalize_annexb(&only_sc), vec![0, 0, 0, 1]);

        // Keyframe without parameter sets prepends normalized sequence header even when body is 4-byte.
        let idr4 = [0, 0, 0, 1, 0x65, 9];
        let sh3 = [0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2];
        let out = prepare_access_unit_cow(&idr4, Codec::H264, true, Some(&sh3));
        assert!(matches!(out, Cow::Owned(_)));
        assert_eq!(out.as_ref(), &[0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 9]);
    }

    #[test]
    fn frame_pacing() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let p = Duration::from_millis(16);
        // On time or slightly late: the cadence holds (encode time doesn't stretch it).
        assert_eq!(next_frame_due(t0, t0, p), t0 + p);
        assert_eq!(next_frame_due(t0, t0 + Duration::from_millis(5), p), t0 + p);
        // A period or more late (idle screen): restart from now, no catch-up burst.
        assert_eq!(next_frame_due(t0, t0 + Duration::from_millis(16), p), t0 + Duration::from_millis(32));
        assert_eq!(next_frame_due(t0, t0 + Duration::from_secs(3), p), t0 + Duration::from_secs(3) + p);
    }

    #[test]
    fn parameter_set_extraction() {
        let au = [0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9];
        assert_eq!(extract_parameter_sets(&au, Codec::H264).unwrap(), vec![0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3]);
        // PPS missing: not usable.
        assert_eq!(extract_parameter_sets(&[0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 9], Codec::H264), None);
        let hevc = [0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, 0x44, 1, 0, 0, 1, 0x26, 1, 5];
        assert_eq!(extract_parameter_sets(&hevc, Codec::Hevc).unwrap(), vec![0, 0, 0, 1, 0x40, 1, 0, 0, 0, 1, 0x42, 1, 0, 0, 0, 1, 0x44, 1]);
        // A cached set makes a later bare IDR usable.
        let ps = extract_parameter_sets(&au, Codec::H264).unwrap();
        let out = prepare_access_unit(&[0, 0, 0, 1, 0x65, 7], Codec::H264, true, Some(&ps));
        assert!(has_parameter_sets(&out, Codec::H264));
    }

    #[test]
    fn partial_copy_plan() {
        // Small changes: copied region by region, clipped to the texture.
        assert_eq!(plan_partial_copy(&[(10, 10, 20, 30), (-5, -5, 5, 5)], 100, 100), Some(vec![(10, 10, 20, 30), (0, 0, 5, 5)]));
        // No regions, all empty after clipping, too many, or most of the screen: full copy.
        assert_eq!(plan_partial_copy(&[], 100, 100), None);
        assert_eq!(plan_partial_copy(&[(200, 200, 300, 300), (5, 5, 5, 9)], 100, 100), None);
        assert_eq!(plan_partial_copy(&vec![(0, 0, 1, 1); MAX_PARTIAL_REGIONS + 1], 100, 100), None);
        assert_eq!(plan_partial_copy(&[(0, 0, 100, 67)], 100, 100), None);
        assert!(plan_partial_copy(&[(0, 0, 100, 66)], 100, 100).is_some());
        assert_eq!(plan_partial_copy(&[(0, 0, 1, 1)], 0, 100), None);
    }

    #[test]
    fn partial_copy_joins_bands_without_covering_gaps() {
        // The overlap alone would have pushed the unmerged area past the full-copy limit.
        let bands = [(30, 0, 60, 100), (0, 0, 40, 100), (60, 0, 65, 100)];
        assert_eq!(plan_partial_copy(&bands, 100, 100), Some(vec![(0, 0, 65, 100)]));
        let rows = [(0, 5, 10, 10), (0, 0, 10, 5), (0, 11, 10, 15), (10, 12, 20, 15)];
        assert_eq!(plan_partial_copy(&rows, 100, 100), Some(vec![(0, 0, 10, 10), (0, 11, 10, 15), (10, 12, 20, 15)]));
        assert_eq!(plan_partial_copy(&[(0, 0, 1, 1), (1, 0, 2, 1)], 3, 1), None);
    }

    #[test]
    fn partial_copy_reuses_storage_and_discards_incomplete_plans() {
        let mut out = Vec::with_capacity(MAX_PARTIAL_REGIONS);
        let storage = out.as_ptr();
        let small = (0, 0, 2, 2);
        for bad in [(3, 3, 3, 9), (0, 20, 1, 10), (100, 0, 110, 10), (0, 0, 100, 100)] {
            plan_partial_copy_into([small].into_iter(), 100, 100, &mut out);
            assert_eq!(out, [(0, 0, 2, 2)]);
            plan_partial_copy_into([small, bad].into_iter(), 100, 100, &mut out);
            assert!(out.is_empty());
        }
        assert_eq!(out.as_ptr(), storage);
    }

    #[test]
    fn dxgi_cursor_conversions() {
        // Monochrome 3x1 (pitch = 2 bytes to verify pitch handling):
        // AND bits: 0, 1, 1 => 0b0110_0000 = 0x60
        // XOR bits: 1, 0, 1 => 0b1010_0000 = 0xA0
        // Result: px0 = white, px1 = transparent -> white outline (next to inverted px2), px2 = black (invert).
        let mono = [0x60u8, 0x00, 0xA0, 0x00];
        let out = dxgi_mono_cursor(&mono, 3, 1, 2).unwrap();
        assert_eq!(&out[0..4], &[255, 255, 255, 255]);
        assert_eq!(&out[4..8], &[255, 255, 255, 255]);
        assert_eq!(&out[8..12], &[0, 0, 0, 255]);
        assert!(dxgi_mono_cursor(&mono[..2], 3, 1, 2).is_none(), "truncated");

        // Color 2x2 with pitch = 12 (4 bytes padding per row).
        let color = [
            1, 2, 3, 4, 5, 6, 7, 8, 99, 99, 99, 99, // row 0 + padding
            9, 10, 11, 12, 13, 14, 15, 16, 88, 88, 88, 88, // row 1 + padding
        ];
        assert_eq!(
            dxgi_color_cursor(&color, 2, 2, 12).unwrap(),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
        );
        assert!(dxgi_color_cursor(&color, 2, 2, 4).is_none(), "pitch too small");

        // Masked color 4x1: opaque, transparent (mask=FF, rgb=0), invert (mask=FF, rgb!=0), transparent (outlined).
        let masked = [
            0x33, 0x22, 0x11, 0x00, // opaque
            0x00, 0x00, 0x00, 0xFF, // transparent -> white outline next to invert
            0xFF, 0xFF, 0xFF, 0xFF, // invert -> black
            0x00, 0x00, 0x00, 0xFF, // transparent -> white outline next to invert
        ];
        let out = dxgi_masked_color_cursor(&masked, 4, 1, 16).unwrap();
        assert_eq!(&out[0..4], &[0x33, 0x22, 0x11, 255]);
        assert_eq!(&out[4..8], &[255, 255, 255, 255]);
        assert_eq!(&out[8..12], &[0, 0, 0, 255]);
        assert_eq!(&out[12..16], &[255, 255, 255, 255]);
    }

    fn rgba32(px: &[u32]) -> Vec<u8> {
        px.iter().flat_map(|p| p.to_le_bytes()).collect()
    }

    #[test]
    fn monochrome_cursor_conversion() {
        // 3x1: AND = [0, 1, 1], XOR = [1, 0, 1] -> white, transparent, invert
        let mask = rgba32(&[0, 0xFFFFFF, 0xFFFFFF, 0xFFFFFF, 0, 0xFFFFFF]);
        let out = mono_cursor(&mask, 3, 1);
        assert_eq!(&out[0..4], &[255, 255, 255, 255]);
        assert_eq!(&out[8..12], &[0, 0, 0, 255], "invert -> black");
        assert_eq!(&out[4..8], &[255, 255, 255, 255], "next to an inverted pixel -> white outline");
        // AND 0 XOR 0 -> opaque black; isolated transparent stays transparent
        let mask = rgba32(&[0, 0xFFFFFF, 0, 0]);
        assert_eq!(mono_cursor(&mask, 2, 1), vec![0, 0, 0, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn color_cursor_conversion() {
        // With alpha: kept as is.
        let c = rgba32(&[0x80112233, 0x00000000]);
        assert_eq!(color_cursor(&c, None, 2, 1), c);
        // Without alpha: mask decides; masked nonzero color inverts (black, outlined).
        let c = rgba32(&[0x00112233, 0x00000000, 0x00FFFFFF, 0]);
        let m = rgba32(&[0, 0xFFFFFF, 0xFFFFFF, 0xFFFFFF]);
        let out = color_cursor(&c, Some(&m), 4, 1);
        assert_eq!(&out[0..4], &[0x33, 0x22, 0x11, 255]);
        assert_eq!(&out[4..8], &[255, 255, 255, 255]);
        assert_eq!(&out[8..12], &[0, 0, 0, 255]);
        assert_eq!(&out[12..16], &[255, 255, 255, 255]);
    }

    #[test]
    fn cursor_fit() {
        let img = CursorImage { w: 300, h: 10, hot_x: 290, hot_y: 3, bgra: vec![255; 300 * 10 * 4] };
        let f = fit_cursor(img, 1.0);
        assert_eq!((f.w, f.h), (256, 10));
        assert_eq!(f.bgra.len(), 256 * 10 * 4);
        assert_eq!((f.hot_x, f.hot_y), (290 - 44, 3));
        // Downscale by half: 4x4 opaque white with a transparent half -> 2x2.
        let mut bgra = vec![255u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 2..4 {
                bgra[(y * 4 + x) * 4 + 3] = 0;
            }
        }
        let f = fit_cursor(CursorImage { w: 4, h: 4, hot_x: 3, hot_y: 1, bgra }, 0.5);
        assert_eq!((f.w, f.h, f.hot_x, f.hot_y), (2, 2, 1, 0));
        assert_eq!(&f.bgra[0..4], &[255, 255, 255, 255]);
        assert_eq!(f.bgra[7], 0);
        assert!(f.w <= MAX_CURSOR);
    }
}

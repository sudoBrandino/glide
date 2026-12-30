//! The card's encoders on pictures made in memory: nothing is captured and no window opens.
//! Tests that need a graphics card say so and pass without one.

use super::capture::Device;
use super::convert::{Converter, Target};
use super::encoder::Encoder;
use super::nvenc::{Nvenc, Rate, Settings};
use super::yuv::YuvConverter;
use crate::host::session::EncodedFrame;
use crate::host::sharp::{scaled, Finished, Hybrid, Quantizer};
use crate::protocol::{Codec, HostMsg, Mode, Rect, FRAME_FLAG_KEYFRAME, FRAME_FLAG_REFRESH, FRAME_FLAG_SHARP};
use crate::win::d3d::{Gpu, MICROSOFT};
use crate::win::decoder::{Decoder, OutFormat};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;

const NVIDIA: u32 = 0x10DE;
const UP: DXGI_MODE_ROTATION = DXGI_MODE_ROTATION_IDENTITY;

/// The first card of `vendor`.
fn device(vendor: u32) -> Option<Device> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        (0..).map_while(|i| factory.EnumAdapters1(i).ok()).find(|a| a.GetDesc1().is_ok_and(|d| d.VendorId == vendor)).and_then(|a| Device::new(&a).ok())
    }
}

/// The viewer's side of the same device.
fn viewer(dev: &Device) -> Gpu {
    Gpu {
        device: dev.device.clone(),
        context: dev.context.clone(),
        manager: dev.manager.clone(),
        adapter_name: String::new(),
        vendor_id: 0,
        device_id: 0,
        feature_level: 0,
    }
}

/// A desktop as BGRA: windows full of ClearType text in colours, drawn into memory. `seed` varies
/// the text.
fn desktop(w: u32, h: u32, seed: u32) -> Vec<u8> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let before = SelectObject(dc, bmp.into());
        let font = CreateFontW(-15, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Consolas"));
        SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        let fill = |l: i32, t: i32, r: i32, b: i32, c: u32| {
            let brush = CreateSolidBrush(COLORREF(c));
            FillRect(dc, &RECT { left: l, top: t, right: r, bottom: b }, brush);
            let _ = DeleteObject(brush.into());
        };
        let (iw, ih) = (w as i32, h as i32);
        fill(0, 0, iw, ih, 0x00604020);
        // Two windows, one light and one dark, over a plain desktop.
        for (l, r, paper, inks) in [
            (iw / 40, iw / 2, 0x00FFFFFF, [0x000000C0u32, 0x00B04000, 0x00208020, 0x00202020]),
            (iw / 2 + iw / 40, iw - iw / 40, 0x001E1E1E, [0x00569CD6, 0x0078DCAA, 0x006A9955, 0x00D4D4D4]),
        ] {
            fill(l, ih / 20, r, ih - ih / 10, paper);
            for line in 0..(ih * 17 / 20 / 19) {
                let n = line as u32 + seed;
                let text = format!("{n:>4}  let picture{n} = encode(&frame[{}..], Colour::from({:#x}))?; // settled", n * 37 % 911, n.wrapping_mul(2_654_435_761));
                let indent = (n % 5) as i32 * 24;
                SetTextColor(dc, COLORREF(inks[(n % 4) as usize]));
                let wide: Vec<u16> = text.encode_utf16().collect();
                let mut area = RECT { left: l + 8 + indent, top: ih / 20 + 4 + line * 19, right: r, bottom: ih };
                DrawTextW(dc, &mut wide.clone(), &mut area, DT_SINGLELINE | DT_NOPREFIX);
            }
        }
        let _ = GdiFlush();
        let mut px = std::slice::from_raw_parts(bits.cast::<u8>(), (w * h * 4) as usize).to_vec();
        px.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        SelectObject(dc, before);
        let _ = DeleteObject(font.into());
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        px
    }
}

fn bgra(dev: &Device, w: u32, h: u32, px: &[u8]) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr().cast(), SysMemPitch: w * 4, SysMemSlicePitch: 0 };
    let mut t = None;
    unsafe { dev.device.CreateTexture2D(&desc, Some(&init), Some(&mut t)) }.unwrap();
    t.unwrap()
}

/// The planes of `tex` (NV12, brightness alone or 32 bits per pixel), tightly packed.
fn read(dev: &Device, tex: &ID3D11Texture2D) -> Vec<u8> {
    unsafe {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut d);
        (d.Usage, d.BindFlags, d.CPUAccessFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, 0);
        let mut s = None;
        dev.device.CreateTexture2D(&d, None, Some(&mut s)).unwrap();
        let s: ID3D11Texture2D = s.unwrap();
        dev.context.CopyResource(&s, tex);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        dev.context.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
        let (row, rows) = match d.Format {
            DXGI_FORMAT_NV12 => (d.Width, d.Height * 3 / 2),
            DXGI_FORMAT_R8_UNORM => (d.Width, d.Height),
            _ => (d.Width * 4, d.Height),
        };
        let mut out = Vec::with_capacity((row * rows) as usize);
        for y in 0..rows {
            out.extend_from_slice(std::slice::from_raw_parts(m.pData.cast::<u8>().add((y * m.RowPitch) as usize), row as usize));
        }
        dev.context.Unmap(&s, 0);
        out
    }
}

fn psnr(a: impl Iterator<Item = (u8, u8)>) -> f64 {
    let (mut n, mut e) = (0u64, 0u64);
    for (p, q) in a {
        n += 1;
        e += u64::from(p.abs_diff(q)).pow(2);
    }
    10.0 * (255.0 * 255.0 * n as f64 / e.max(1) as f64).log10()
}

/// The V, U, Y (`c` = 0, 1, 2) of AYUV pixels.
fn channel(px: &[u8], c: usize) -> impl Iterator<Item = u8> + '_ {
    px.iter().skip(c).step_by(4).copied()
}

/// What a viewer gets out of the sharp picture is the desktop, in full colour.
#[test]
fn a_viewer_decodes_the_sharp_picture() {
    let Some(dev) = device(NVIDIA) else { return eprintln!("no NVIDIA card: skipped") };
    let (w, h) = (1920, 1080);
    let mut conv = YuvConverter::new(&dev.device, &dev.context, w, h, w, h, UP, 1).unwrap();
    let ayuv = conv.ayuv(&bgra(&dev, w, h, &desktop(w, h, 0))).unwrap();
    let sent = read(&dev, &ayuv);
    let mut dec = Decoder::new_with(&viewer(&dev), Codec::Hevc, w, h, true, None, true).unwrap();
    for q in [6, 10, 14, 18, 22, 26, 30] {
        let mut enc = Nvenc::new(&dev.device, Settings { chroma444: true, width: w, height: h, fps: 60, rate: Rate::Quantizer(q), preset: 4 }).unwrap();
        let t = Instant::now();
        let au = enc.encode(&ayuv, true).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        assert_eq!(dec.decode(&au, true).unwrap(), 1);
        let frame = dec.frame.as_ref().unwrap();
        assert_eq!((frame.fmt, frame.w, frame.h), (OutFormat::Ayuv, w, h));
        let got = read(&dev, &frame.tex);
        let p = |c| psnr(channel(&sent, c).zip(channel(&got, c)));
        eprintln!("qp {q}: {} KB, {ms:.2} ms, PSNR Y {:.1} U {:.1} V {:.1} dB", au.len() / 1000, p(2), p(1), p(0));
    }
}

/// Both layers must give a flat area the same colour, or patches would show as faint squares.
#[test]
fn both_layers_have_the_same_colours() {
    // The display as large as the stream, twice as large, and 1.25 times.
    for square in [8, 16, 10] {
        same_colours(square);
    }
}

/// Of a display with squares of this size in a stream where they are 8x8: 17 steps of each channel.
fn same_colours(square: u32) {
    let Some(dev) = device(NVIDIA) else { return eprintln!("no NVIDIA card: skipped") };
    let (w, h) = (17 * 17 * 8, 17 * 8);
    let step = |v: u32| (v * 255 / 16) as u8;
    let picture = |size: u32| -> Vec<u8> {
        let row = |y: u32| (0..17 * 17 * size).flat_map(move |x| [step(x / size % 17), step(x / size / 17), step(y / size), 255]);
        (0..17 * size).flat_map(row).collect()
    };
    let px = picture(8);
    let src = bgra(&dev, w / 8 * square, h / 8 * square, &picture(square));
    let mut conv = YuvConverter::new(&dev.device, &dev.context, w / 8 * square, h / 8 * square, w, h, UP, 1).unwrap();
    let nv12 = read(&dev, &conv.nv12(&src).unwrap());
    let ayuv = read(&dev, &conv.ayuv(&src).unwrap());
    for y in (4..h as usize).step_by(8) {
        for x in (4..w as usize).step_by(8) {
            let p = (y * w as usize + x) * 4;
            let [r, g, b] = [px[p + 2], px[p + 1], px[p]].map(f64::from);
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let exact = [16.0 + 219.0 * luma / 255.0, 128.0 + 224.0 * (b - luma) / 1.8556 / 255.0, 128.0 + 224.0 * (r - luma) / 1.5748 / 255.0];
            let sharp = [ayuv[p + 2], ayuv[p + 1], ayuv[p]];
            let c = (h as usize + y / 2) * w as usize + x;
            assert_eq!([nv12[p / 4], nv12[c], nv12[c + 1]], sharp, "at {x},{y}, squares of {square}");
            for (s, e) in sharp.into_iter().zip(exact) {
                assert!((f64::from(s) - e).abs() < 0.51, "{sharp:?} is not {exact:?}");
            }
        }
    }
}

/// Four squares, one colour each, scaled to `w` x `h` with a display that is turned: which square is where, by the
/// NV12 colours. Windows' name for the turn is how far it goes clockwise until the picture is upright.
fn turned(dev: &Device, by: DXGI_MODE_ROTATION, (w, h): (u32, u32), convert: impl FnOnce(&ID3D11Texture2D) -> ID3D11Texture2D) -> Vec<Option<usize>> {
    let colours: [[u8; 4]; 4] = [[0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255], [255, 255, 255, 255]];
    let (sw, sh) = if matches!(by, DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270) { (2 * h, 2 * w) } else { (2 * w, 2 * h) };
    let px: Vec<u8> = (0..sh).flat_map(|y| (0..sw).flat_map(move |x| colours[(2 * x / sw + 2 * (2 * y / sh)) as usize])).collect();
    let nv12 = read(dev, &convert(&bgra(dev, sw, sh, &px)));
    let at = |x: u32, y: u32| {
        let c = ((h + y / 2) * w + (x & !1)) as usize;
        [nv12[(y * w + x) as usize], nv12[c], nv12[c + 1]].map(f64::from)
    };
    let same = |got: [f64; 3], bgra: [u8; 4]| {
        let [b, g, r, _] = bgra.map(|v| f64::from(v) / 255.0);
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        got.into_iter().zip([16.0 + 219.0 * luma, 128.0 + 224.0 * (b - luma) / 1.8556, 128.0 + 224.0 * (r - luma) / 1.5748]).all(|(a, e)| (a - e).abs() < 2.0)
    };
    [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| colours.iter().position(|c| same(at(x * w / 4, y * h / 4), *c))).to_vec()
}

/// How a turned display's picture gets upright (as in Microsoft's Desktop Duplication sample).
const TURNS: [(DXGI_MODE_ROTATION, [usize; 4]); 4] = [
    (DXGI_MODE_ROTATION_IDENTITY, [0, 1, 2, 3]),
    (DXGI_MODE_ROTATION_ROTATE90, [2, 0, 3, 1]),
    (DXGI_MODE_ROTATION_ROTATE180, [3, 2, 1, 0]),
    (DXGI_MODE_ROTATION_ROTATE270, [1, 3, 0, 2]),
];

#[test]
fn a_graphics_card_turns_the_picture_upright() {
    let Some(dev) = device(NVIDIA) else { return eprintln!("no NVIDIA card: skipped") };
    for (by, want) in TURNS {
        let got = turned(&dev, by, (320, 160), |src| {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { src.GetDesc(&mut d) };
            Converter::new(&dev.device, &dev.context, d.Width, d.Height, 320, 160, by, Target::Nv12).unwrap().convert(src).unwrap()
        });
        assert_eq!(got, want.map(Some), "{by:?}");
    }
}

/// Every Windows has the adapter that draws in software: the whole way of a picture on a PC without a graphics card.
#[test]
fn a_pc_without_a_graphics_card_has_a_picture() {
    let Some(dev) = device(MICROSOFT) else { return eprintln!("no software adapter: skipped") };
    for (by, want) in TURNS {
        let got = turned(&dev, by, (320, 160), |src| {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { src.GetDesc(&mut d) };
            YuvConverter::new(&dev.device, &dev.context, d.Width, d.Height, 320, 160, by, 1).unwrap().nv12(src).unwrap()
        });
        assert_eq!(got, want.map(Some), "{by:?}");
    }
    let (w, h) = (1280, 720);
    let src = bgra(&dev, w, h, &desktop(w, h, 0));
    let mut conv = YuvConverter::new(&dev.device, &dev.context, w, h, w, h, UP, 3).unwrap();
    let mut enc = Encoder::new(&dev, Codec::H264, w, h, 30, 8_000, None, &[]).unwrap();
    let mut dec = Decoder::new_with(&viewer(&dev), Codec::H264, w, h, false, None, false).unwrap();
    let (mut sent, start) = (Vec::new(), Instant::now());
    for i in 0..30 {
        let nv12 = conv.nv12(&src).unwrap();
        for f in enc.encode(&nv12, i == 0, i, 0).unwrap().unwrap() {
            dec.decode(&f.data, f.keyframe).unwrap();
        }
        sent = read(&dev, &nv12);
    }
    let got = read(&dev, &dec.frame.as_ref().expect("a picture").tex);
    let y = (w * h) as usize;
    let p = psnr(sent[..y].iter().copied().zip(got[..y].iter().copied()));
    eprintln!("without a graphics card: {:?} for 30 pictures, PSNR {p:.1} dB", start.elapsed());
    assert!(p > 30.0, "{p}");
}

/// The same after encoding and decoding: how far flat areas are apart.
#[test]
fn flat_areas_after_coding() {
    let Some(dev) = device(NVIDIA) else { return eprintln!("no NVIDIA card: skipped") };
    let (w, h) = (1920, 1080);
    let src = bgra(&dev, w, h, &desktop(w, h, 0));
    let mut conv = YuvConverter::new(&dev.device, &dev.context, w, h, w, h, UP, 1).unwrap();
    let mut base = Encoder::new(&dev, Codec::Hevc, w, h, 60, 15_000, None, &[]).unwrap();
    let mut dec = Decoder::new_with(&viewer(&dev), Codec::Hevc, w, h, false, None, true).unwrap();
    for i in 0..30 {
        let nv12 = conv.nv12(&src).unwrap();
        while !base.reserve(1, std::time::Duration::from_millis(50)).unwrap() {}
        for f in base.encode(&nv12, i == 0, i, 0).unwrap().unwrap() {
            dec.decode(&f.data, f.keyframe).unwrap();
            if i % 7 == 0 {
                eprintln!("base #{i}: {} KB", f.data.len() / 1000);
            }
        }
    }
    let base = read(&dev, &dec.frame.as_ref().unwrap().tex);
    let sent = conv.ayuv(&src).unwrap();
    let mut sdec = Decoder::new_with(&viewer(&dev), Codec::Hevc, w, h, true, None, true).unwrap();
    let mut enc = Nvenc::new(&dev.device, Settings { chroma444: true, width: w, height: h, fps: 60, rate: Rate::Quantizer(16), preset: 4 }).unwrap();
    sdec.decode(&enc.encode(&sent, true).unwrap(), true).unwrap();
    let sharp = read(&dev, &sdec.frame.as_ref().unwrap().tex);
    let sent = read(&dev, &sent);
    // The plain desktop, the light and the dark window's empty edges.
    for (what, x, y) in [("desktop", 10, 10), ("light", 60, 962), ("dark", 1100, 962), ("light margin", 52, 300)] {
        let p = y * w as usize + x;
        let c = (h as usize + y / 2) * w as usize + (x & !1);
        let layers = [[sharp[p * 4 + 2], sharp[p * 4 + 1], sharp[p * 4]], [base[p], base[c], base[c + 1]]];
        let made = [sent[p * 4 + 2], sent[p * 4 + 1], sent[p * 4]];
        for l in layers {
            assert!(l.iter().zip(made).all(|(a, b)| a.abs_diff(b) <= 1), "{what}: made {made:?}, sharp and base {layers:?}");
        }
    }
}

/// What a viewer does with the messages (§3.1): both decoders and the canvas, as Y, U, V per pixel.
struct Canvas<'a> {
    dev: &'a Device,
    w: usize,
    base: Decoder,
    sharp: Decoder,
    px: Vec<[u8; 3]>,
    /// `px` has pixels of a sharp picture. Until then a viewer may show the base picture as it is.
    holds_sharp: bool,
    /// The last base picture that was shown whole or in part (NV12).
    nv12: Vec<u8>,
}

impl Canvas<'_> {
    fn new(dev: &Device, w: u32, h: u32) -> Canvas<'_> {
        let dec = |sharp| Decoder::new_with(&viewer(dev), Codec::Hevc, w, h, sharp, None, true).unwrap();
        Canvas { dev, w: w as usize, base: dec(false), sharp: dec(true), px: vec![[0; 3]; (w * h) as usize], holds_sharp: false, nv12: vec![] }
    }

    fn show(&mut self, m: &HostMsg) {
        let HostMsg::VideoFrame { flags, rects, data, .. } = m else { return };
        let (w, h) = (self.w, self.px.len() / self.w);
        let sharp = flags & FRAME_FLAG_SHARP != 0;
        let dec = if sharp { &mut self.sharp } else { &mut self.base };
        assert_eq!(dec.decode(data, flags & FRAME_FLAG_KEYFRAME != 0).unwrap(), 1);
        let got = read(self.dev, &dec.frame.as_ref().unwrap().tex);
        // 4:2:0 back to a color for each pixel, as the viewers do it: where the chroma belongs is in §3.1.
        let chroma = |x: usize, y: usize, c: usize| {
            let at = |x: usize, y: usize| u32::from(got[(h + y) * w + x * 2 + c]);
            let far = if y % 2 == 1 { (y / 2 + 1).min(h / 2 - 1) } else { (y / 2).saturating_sub(1) };
            let row = |y: usize| at(x / 2, y) + at(x.div_ceil(2).min(w / 2 - 1), y);
            ((3 * row(y / 2) + row(far) + 4) >> 3) as u8
        };
        let whole = [Rect { x: 0, y: 0, w: w as u16, h: h as u16 }];
        for r in rects.as_deref().unwrap_or(&whole) {
            for y in usize::from(r.y)..usize::from(r.y + r.h).min(h) {
                for x in usize::from(r.x)..usize::from(r.x + r.w).min(w) {
                    let p = y * w + x;
                    self.px[p] = if sharp { [got[p * 4 + 2], got[p * 4 + 1], got[p * 4]] } else { [got[p], chroma(x, y, 0), chroma(x, y, 1)] };
                }
            }
        }
        self.holds_sharp = sharp || rects.is_some() && self.holds_sharp;
        if !sharp && rects.as_ref().is_none_or(|r| !r.is_empty()) {
            self.nv12 = got;
        }
    }

    /// What is on screen, as in `mac/Tests/GlideHostTests/Streams/hybrid.json`.
    fn hashes(&self) -> serde_json::Value {
        let sha = |b: &[u8]| -> String { <sha2::Sha256 as sha2::Digest>::digest(b).iter().map(|b| format!("{b:02x}")).collect() };
        let (chroma, y, c) = if self.holds_sharp {
            ("4:4:4", self.px.iter().map(|p| p[0]).collect(), self.px.iter().flat_map(|p| [p[1], p[2]]).collect())
        } else {
            let (y, c) = self.nv12.split_at(self.px.len());
            ("4:2:0", y.to_vec(), c.to_vec())
        };
        serde_json::json!({ "chroma": chroma, "y": sha(&y), "c": sha(&c) })
    }
}

/// The Mac viewer's test stream looks here exactly as it does there.
#[test]
fn the_macs_test_stream() {
    let Some(dev) = device(NVIDIA) else { return eprintln!("no NVIDIA card: skipped") };
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mac/Tests/GlideHostTests/Streams");
    let want: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("hybrid.json")).unwrap()).unwrap();
    let stream = std::fs::read(dir.join("hybrid.glidestream")).unwrap();
    let (mut rest, mut canvas) = (&stream[..], Canvas::new(&dev, 640, 384));
    for (i, want) in want["screens"].as_array().unwrap().iter().enumerate() {
        let (n, after) = rest.split_at(4);
        let (m, after) = after.split_at(u32::from_le_bytes(n.try_into().unwrap()) as usize);
        rest = after;
        canvas.show(&HostMsg::decode(m.to_vec()).unwrap());
        if !want.is_null() {
            assert_eq!(canvas.hashes(), *want, "message {i}");
        }
    }
    assert!(rest.is_empty());
}

type Box4 = (u32, u32, u32, u32);

/// A host in hybrid mode without a session: pictures in, messages out, on a clock of its own.
struct Host<'a> {
    dev: &'a Device,
    size: (u32, u32),
    conv: YuvConverter,
    base: Encoder,
    sharp: Nvenc,
    hybrid: Hybrid,
    now: Instant,
    us: u64,
    /// The latest picture.
    src: Option<ID3D11Texture2D>,
    msgs: Vec<HostMsg>,
}

impl Host<'_> {
    fn new(dev: &Device, w: u32, h: u32) -> Host<'_> {
        let cfg = crate::host::video::video_config(w, h, Codec::Hevc, Mode::Hybrid, 1.0);
        let sharp = Settings { chroma444: true, width: w, height: h, fps: 60, rate: Rate::Quantizer(18), preset: 4 };
        Host {
            dev,
            size: (w, h),
            conv: YuvConverter::new(&dev.device, &dev.context, w, h, w, h, UP, 3).unwrap(),
            base: Encoder::new(dev, Codec::Hevc, w, h, 60, 15_000, None, &[]).unwrap(),
            sharp: Nvenc::new(&dev.device, sharp).unwrap(),
            hybrid: Hybrid::new((w, h)),
            now: Instant::now(),
            us: 0,
            src: None,
            msgs: vec![HostMsg::VideoConfig(cfg), HostMsg::SharpLayerConfig(crate::protocol::VideoConfig { chroma: 1, ..cfg })],
        }
    }

    fn frame(&mut self, capture_time_us: u64, flags: u8, rects: Option<Vec<Rect>>, data: Vec<u8>) {
        let frame_id = self.msgs.len() as u32 - 1;
        self.msgs.push(HostMsg::VideoFrame { frame_id, capture_time_us, flags, rects, data });
    }

    fn pass(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
        self.us += ms * 1000;
    }

    /// The next picture, 40 ms after the last one; `changed` = where it differs.
    fn show(&mut self, px: &[u8], changed: Box4) {
        self.pass(40);
        let src = bgra(self.dev, self.size.0, self.size.1, px);
        self.hybrid.captured(Some(scaled(&[changed], self.size, self.size)), self.now);
        while !self.base.reserve(1, Duration::from_millis(50)).unwrap() {}
        let nv12 = self.conv.nv12(&src).unwrap();
        let mut out = self.base.encode(&nv12, self.src.is_none(), self.us, 0).unwrap().unwrap();
        self.hybrid.submitted(self.us);
        let end = Instant::now() + Duration::from_secs(2);
        while self.base.in_flight() > 0 && Instant::now() < end {
            out.extend(self.base.poll().unwrap());
        }
        for f in out {
            let rects = self.hybrid.encoded(f.capture_us, f.keyframe, self.now);
            self.frame(f.capture_us, if f.keyframe { FRAME_FLAG_KEYFRAME } else { 0 }, rects, f.data);
        }
        self.src = Some(src);
    }

    /// The screen is still until the next sharp picture is due, and gets it.
    fn settle(&mut self) {
        let due = self.hybrid.due().expect("nothing to sharpen");
        self.pass(due.saturating_duration_since(self.now).as_millis() as u64 + 1);
        assert!(self.hybrid.wanted(self.now));
        self.hybrid.asked();
        let ayuv = self.conv.ayuv(self.src.as_ref().unwrap()).unwrap();
        let data = self.sharp.encode(&ayuv, true).unwrap();
        assert_eq!(self.hybrid.finished(self.now), Finished::Send { patch: false });
        self.frame(self.us, FRAME_FLAG_KEYFRAME | FRAME_FLAG_REFRESH | FRAME_FLAG_SHARP, None, data);
    }
}

/// Copies an area of `from` into `to`, both `w` pixels wide.
fn paste(to: &mut [u8], from: &[u8], w: u32, (l, t, r, b): Box4) {
    for y in t..b {
        let row = ((y * w + l) * 4) as usize..((y * w + r) * 4) as usize;
        to[row.clone()].copy_from_slice(&from[row]);
    }
}

/// A test stream for other viewers, of made-up pictures: `GLIDE_RECORD=NAME.glidestream cargo test …
/// record_a_stream -- --ignored`. The messages in order, each after its length (u32, little-endian).
/// Next to it `NAME.json`: what is on screen after each. Both as the Mac viewer's tests have them
/// (`tools/make_hybrid_stream.py`).
#[test]
#[ignore = "writes a file"]
fn record_a_stream() {
    let (Some(file), Some(dev)) = (std::env::var_os("GLIDE_RECORD"), device(NVIDIA)) else { return eprintln!("no GLIDE_RECORD or NVIDIA card: skipped") };
    let (w, h) = (640, 384);
    let whole = (0, 0, w, h);
    let mut host = Host::new(&dev, w, h);
    let mut px = desktop(w, h, 0);
    host.show(&px, whole);
    host.settle();
    // Typing: a letter at a time over two lines of the light window.
    let typed = desktop(w, h, 7);
    for line in 0..2 {
        for letter in 0..16 {
            let at = (64 + letter * 8, 126 + line * 19, 72 + letter * 8, 145 + line * 19);
            paste(&mut px, &typed, w, at);
            host.show(&px, at);
        }
    }
    host.settle();
    // Scrolling, line by line.
    for line in 1..=8 {
        px = desktop(w, h, line);
        host.show(&px, whole);
    }
    host.settle();
    // One change on top of the sharp picture, over the edge of a window, and typing next to it.
    let other = desktop(w, h, 40);
    let at = (400, 200, 600, 260);
    paste(&mut px, &other, w, at);
    host.show(&px, at);
    for letter in 0..12 {
        let at = (520 + letter * 8, 330, 528 + letter * 8, 349);
        paste(&mut px, &other, w, at);
        host.show(&px, at);
    }
    let (mut stream, mut screens) = (vec![], vec![]);
    let mut canvas = Canvas::new(&dev, w, h);
    let mut patches = 0;
    for m in &host.msgs {
        let bytes = m.encode();
        stream.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        stream.extend_from_slice(&bytes);
        screens.push(match m {
            HostMsg::VideoFrame { rects, .. } => {
                canvas.show(m);
                patches += u32::from(rects.is_some());
                canvas.hashes()
            }
            _ => serde_json::Value::Null,
        });
    }
    let want = read(&dev, &host.conv.ayuv(host.src.as_ref().unwrap()).unwrap());
    let luma = psnr(canvas.px.iter().map(|p| p[0]).zip(channel(&want, 2)));
    eprintln!("{} messages, {} KB, {patches} patches; the canvas at the end: {luma:.1} dB", host.msgs.len(), stream.len() / 1000);
    assert!(patches >= 40 && luma > 35.0);
    let file = std::path::PathBuf::from(file);
    std::fs::write(&file, stream).unwrap();
    let screens = serde_json::json!({ "width": w, "height": h, "screens": screens });
    std::fs::write(file.with_extension("json"), format!("{screens:#}\n")).unwrap();
}

/// The whole way for a settled picture and a small change: a full base frame, the sharp picture, and a
/// patch that fits into it without a seam.
#[test]
fn a_patch_fits_into_the_sharp_picture() {
    let Some(dev) = device(NVIDIA) else { return eprintln!("no NVIDIA card: skipped") };
    let (w, h) = (1280u32, 720u32);
    let first = desktop(w, h, 0);
    // Some lines of text change, over the edge of a window.
    let changed = (560u32, 200u32, 760u32, 260u32);
    let mut second = first.clone();
    paste(&mut second, &desktop(w, h, 9), w, changed);
    let mut host = Host::new(&dev, w, h);
    host.show(&first, (0, 0, w, h));
    host.settle();
    host.show(&second, changed);
    let mut canvas = Canvas::new(&dev, w, h);
    let (last, before) = host.msgs.split_last().unwrap();
    before.iter().for_each(|m| canvas.show(m));
    let settled = canvas.px.clone();
    canvas.show(last);
    let want = read(&dev, &host.conv.ayuv(host.src.as_ref().unwrap()).unwrap());
    let HostMsg::VideoFrame { rects: Some(rects), .. } = last else { panic!("no patch") };
    let inside = |x: u32, y: u32| rects.iter().any(|r| (u32::from(r.x)..u32::from(r.x + r.w)).contains(&x) && (u32::from(r.y)..u32::from(r.y + r.h)).contains(&y));
    let (mut patch, mut rest) = (vec![], vec![]);
    for y in 0..h {
        for x in 0..w {
            let p = (y * w + x) as usize;
            let luma = (canvas.px[p][0], want[p * 4 + 2]);
            if inside(x, y) {
                patch.push(luma);
            } else {
                assert_eq!(canvas.px[p], settled[p], "outside the patch at {x},{y}");
                assert!(first[p * 4..p * 4 + 4] == second[p * 4..p * 4 + 4], "a change without a patch at {x},{y}");
                rest.push(luma);
            }
        }
    }
    let (patch, rest) = (psnr(patch.into_iter()), psnr(rest.into_iter()));
    eprintln!("luma: patch {patch:.1} dB, the sharp rest {rest:.1} dB, rects {rects:?}");
    assert!(patch > 30.0 && rest > 40.0);
    // Along the patch's edge flat areas go on in the same color. One pixel says little: next to text both
    // layers are a few steps off, up or down. A seam is a difference that stays along the edge.
    let flat = |p: usize, q: usize| want[p * 4..p * 4 + 4] == want[q * 4..q * 4 + 4];
    let (mut rows, mut apart) = (0, [0i32; 3]);
    for r in rects {
        for y in r.y..r.y + r.h {
            let q = usize::from(y) * w as usize + usize::from(r.x);
            if (q - 24..q + 24).all(|p| flat(p, q)) {
                rows += 1;
                for (c, sum) in apart.iter_mut().enumerate() {
                    let side = |px: std::ops::Range<usize>| px.map(|p| i32::from(canvas.px[p][c])).sum::<i32>();
                    *sum += side(q..q + 8) - side(q - 8..q);
                }
            }
        }
    }
    let apart = apart.map(|sum| f64::from(sum) / f64::from(rows * 8));
    eprintln!("{rows} flat rows cross the edge; the patch differs by {apart:.2?} (Y, U, V)");
    assert!(rows >= 16 && apart.iter().all(|d| d.abs() < 1.0));
}

/// A picture that NVENC refuses is an error, not a crash, and a new encoder works after it. What the session
/// does then is in `host::session`'s tests.
#[test]
fn a_picture_that_fails() {
    let (Some(dev), Some(other)) = (device(NVIDIA), device(NVIDIA)) else { return eprintln!("no NVIDIA card: skipped") };
    let (w, h) = (640, 384);
    let settings = Settings { chroma444: true, width: w, height: h, fps: 60, rate: Rate::Quantizer(20), preset: 4 };
    let ayuv = |dev: &Device| {
        let src = bgra(dev, w, h, &desktop(w, h, 0));
        YuvConverter::new(&dev.device, &dev.context, w, h, w, h, UP, 1).unwrap().ayuv(&src).unwrap()
    };
    let (good, foreign) = (ayuv(&dev), ayuv(&other));
    let mut enc = Nvenc::new(&dev.device, settings).unwrap();
    let first = enc.encode(&good, true).unwrap();
    let Err(e) = enc.encode(&foreign, true) else { panic!("a texture of another device") };
    eprintln!("{e:?}");
    drop(enc);
    assert_eq!(Nvenc::new(&dev.device, settings).unwrap().encode(&good, true).unwrap(), first);
}

/// Windows' encoder and NVENC work side by side in one process, whichever came first.
#[test]
fn both_encoders_side_by_side() {
    let Some(dev) = device(NVIDIA) else { return eprintln!("no NVIDIA card: skipped") };
    let (w, h) = (1280, 720);
    let sharp = Settings { chroma444: true, width: w, height: h, fps: 60, rate: Rate::Quantizer(20), preset: 4 };
    let mft = || Encoder::new(&dev, Codec::Hevc, w, h, 60, 8_000, None, &[]).unwrap();
    let mut conv = YuvConverter::new(&dev.device, &dev.context, w, h, w, h, UP, 1).unwrap();
    let mut a = Nvenc::new(&dev.device, sharp).unwrap();
    let mut b = mft();
    let mut c = Nvenc::new(&dev.device, sharp).unwrap();
    for i in 0..4 {
        let src = bgra(&dev, w, h, &desktop(w, h, i));
        let nv12 = conv.nv12(&src).unwrap();
        while !b.reserve(1, std::time::Duration::from_millis(50)).unwrap() {}
        assert!(b.encode(&nv12, i == 0, 0, 0).unwrap().is_some());
        let ayuv = conv.ayuv(&src).unwrap();
        assert_eq!(a.encode(&ayuv, true).unwrap(), c.encode(&ayuv, true).unwrap());
        if i == 1 {
            b = mft();
        }
    }
}

/// Fast mode after scrolling. Compare decoded luma to the last NV12 input
/// before and after each refinement at the same target bitrate.
#[test]
#[ignore = "a measurement"]
fn measure_fast_refresh() {
    let Some(dev) = device(NVIDIA) else { return eprintln!("no NVIDIA card: skipped") };
    let (w, h) = (1920, 1080);
    let mut conv = Converter::new(&dev.device, &dev.context, w, h, w, h, UP, Target::Nv12).unwrap();
    for codec in [Codec::H264, Codec::Hevc] {
        let mut enc = Encoder::new(&dev, codec, w, h, 60, 8_000, None, &[]).unwrap();
        assert!(enc.hardware);
        let mut dec = Decoder::new_with(&viewer(&dev), codec, w, h, false, None, true).unwrap();
        let mut sent = vec![];
        for i in 0..=52 {
            assert!(enc.reserve(1, Duration::from_secs(1)).unwrap());
            let frames = if i <= 42 {
                enc.captured();
                let src = bgra(&dev, w, h, &desktop(w, h, i * 3));
                let nv12 = conv.convert(&src).unwrap();
                if i == 42 {
                    sent = read(&dev, &nv12);
                }
                enc.encode(&nv12, i == 0, u64::from(i), 7).unwrap().unwrap()
            } else {
                std::thread::sleep(Duration::from_millis(if i == 43 { 150 } else { 50 }));
                enc.refresh().unwrap().expect("a refinement")
            };
            for f in completed(&mut enc, frames) {
                assert_eq!(dec.decode(&f.data, f.keyframe).unwrap(), 1);
                if i >= 42 {
                    assert_eq!((f.capture_us, f.refresh, f.request_gen), (42, i > 42, if i == 42 { 7 } else { 0 }));
                    let got = read(&dev, &dec.frame.as_ref().unwrap().tex);
                    let y = (w * h) as usize;
                    let db = psnr(sent[..y].iter().copied().zip(got[..y].iter().copied()));
                    eprintln!("{} #{}: {} bytes, PSNR Y {db:.2} dB", codec.name(), i - 42, f.data.len());
                }
            }
        }
        assert!(enc.reserve(1, Duration::from_secs(1)).unwrap());
        assert!(enc.refresh().unwrap().is_none());
    }
}

/// Time to actual output, including completions after the inline wait. The
/// measurements submit one picture at a time and use the session's late poll interval.
fn completed(enc: &mut Encoder, mut frames: Vec<EncodedFrame>) -> Vec<EncodedFrame> {
    let until = Instant::now() + Duration::from_secs(2);
    while enc.in_flight() > 0 {
        assert!(Instant::now() < until, "no output from {}", enc.name);
        std::thread::sleep(enc.capture_wait(Duration::from_millis(50)));
        frames.extend(enc.poll().unwrap());
    }
    assert!(!frames.is_empty());
    frames
}

/// `cargo test --release … measure -- --ignored --nocapture`: milliseconds, median and 95th percentile.
#[test]
#[ignore = "a measurement"]
fn measure_base_encoders() {
    let Some(dev) = device(NVIDIA) else { return };
    for (w, h) in [(2560, 1440), (3840, 2160)] {
        let pictures: Vec<_> = (0..6).map(|i| bgra(&dev, w, h, &desktop(w, h, i * 3))).collect();
        let mut conv = YuvConverter::new(&dev.device, &dev.context, w, h, w, h, UP, 3).unwrap();
        let kbps = crate::host::video::default_bitrate_kbps(w, h, 120, Codec::Hevc, Mode::Hybrid);
        let mut run = |name: &str, enc: &mut dyn FnMut(&ID3D11Texture2D, bool) -> usize| {
            let (mut ms, mut bytes) = (Vec::new(), 0);
            for i in 0..240usize {
                let due = Instant::now() + std::time::Duration::from_micros(8333);
                let nv12 = conv.nv12(&pictures[i % 6]).unwrap();
                let t = Instant::now();
                bytes += enc(&nv12, i == 0);
                ms.push(t.elapsed().as_secs_f64() * 1e3);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
            }
            ms.sort_by(f64::total_cmp);
            eprintln!("{w}x{h} {name}: {:.2} / {:.2} ms, {} Mbps at 120 fps", ms[120], ms[228], bytes * 8 / 2_000_000);
        };
        let mut m = Encoder::new(&dev, Codec::Hevc, w, h, 120, kbps, None, &[]).unwrap();
        run("Media Foundation", &mut |t, k| {
            while !m.reserve(1, std::time::Duration::from_millis(50)).unwrap() {}
            let frames = m.encode(t, k, 0, 0).unwrap().unwrap();
            completed(&mut m, frames).iter().map(|f| f.data.len()).sum()
        });
        for preset in [1, 3, 4, 5] {
            let mut n = Nvenc::new(&dev.device, Settings { chroma444: false, width: w, height: h, fps: 120, rate: Rate::Stream(kbps), preset }).unwrap();
            run(&format!("NVENC P{preset}"), &mut |t, k| n.encode(t, k).unwrap().len());
        }
    }
}

/// A game's stand-in: a thread that keeps the card busy with a heavy shader on a device of its own,
/// drawing into memory. Counts its frames.
struct Game {
    frames: std::sync::Arc<AtomicU64>,
    stop: std::sync::Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

const GAME: &str = r#"
float4 vs_main(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
float4 ps_main(float4 pos : SV_Position) : SV_Target {
    float2 z = pos.xy / 1000.0;
    for (int i = 0; i < 600; i++) z = float2(sin(z.x * 1.7 + z.y), cos(z.y * 1.3 - z.x));
    return float4(z, 0.0, 1.0);
}
"#;

impl Game {
    fn start() -> Game {
        let (frames, stop) = (std::sync::Arc::new(AtomicU64::new(0)), std::sync::Arc::new(AtomicBool::new(false)));
        let (n, end) = (frames.clone(), stop.clone());
        let thread = std::thread::spawn(move || unsafe {
            let dev = device(NVIDIA).unwrap();
            let (d, c) = (&dev.device, &dev.context);
            let target = bgra(&dev, 2560, 1440, &vec![0; 2560 * 1440 * 4]);
            let code = |entry, kind| crate::win::d3d::compile_hlsl(GAME, "game.hlsl", entry, kind).unwrap();
            let (mut vs, mut ps, mut rtv, mut done) = (None, None, None, None);
            d.CreateVertexShader(&code("vs_main", "vs_4_0"), None, Some(&mut vs)).unwrap();
            d.CreatePixelShader(&code("ps_main", "ps_4_0"), None, Some(&mut ps)).unwrap();
            d.CreateRenderTargetView(&target, None, Some(&mut rtv)).unwrap();
            d.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut done)).unwrap();
            let done: ID3D11Query = done.unwrap();
            while !end.load(Ordering::Relaxed) {
                c.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                c.VSSetShader(vs.as_ref(), None);
                c.PSSetShader(ps.as_ref(), None);
                c.OMSetRenderTargets(Some(&[rtv.clone()]), None);
                c.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 2560.0, Height: 1440.0, MinDepth: 0.0, MaxDepth: 1.0 }]));
                c.Draw(3, 0);
                c.End(&done);
                c.Flush();
                let mut finished = windows::core::BOOL(0);
                while !finished.as_bool() {
                    let _ = c.GetData(&done, Some((&raw mut finished).cast()), 4, 0);
                    std::thread::yield_now();
                }
                n.fetch_add(1, Ordering::Relaxed);
            }
        });
        Game { frames, stop, thread: Some(thread) }
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.thread.take().unwrap().join();
    }
}

/// The layers as a session makes them, one frame after the other.
struct Load<'a> {
    dev: &'a Device,
    size: (u32, u32),
    fps: u32,
    pictures: Vec<ID3D11Texture2D>,
    quantizer: Quantizer,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mix {
    Fast,
    /// With a sharp picture after so many frames, 0 = never.
    Hybrid(u32),
    Sharp,
}

impl Load<'_> {
    fn new(dev: &Device, (w, h): (u32, u32), fps: u32) -> Load<'_> {
        Load { dev, size: (w, h), fps, pictures: (0..6).map(|i| bgra(dev, w, h, &desktop(w, h, i * 3))).collect(), quantizer: Quantizer::default() }
    }

    /// Milliseconds for each frame and each sharp picture, the largest sharp picture, and frames that were late.
    fn run(&mut self, mix: Mix, frames: u32) -> (Vec<f64>, Vec<f64>, usize, u32) {
        let ((w, h), fps, dev) = (self.size, self.fps, self.dev);
        let mode = match mix {
            Mix::Sharp => Mode::Sharp,
            _ => Mode::Hybrid,
        };
        let kbps = crate::host::video::default_bitrate_kbps(w, h, fps, Codec::Hevc, mode);
        let mut both = YuvConverter::new(&dev.device, &dev.context, w, h, w, h, UP, 3).unwrap();
        let mut fast = Converter::new(&dev.device, &dev.context, w, h, w, h, UP, Target::Nv12).unwrap();
        let mut base = (mix != Mix::Sharp).then(|| Encoder::new(dev, Codec::Hevc, w, h, fps, kbps, None, &[]).unwrap());
        let mut stream = (mix == Mix::Sharp).then(|| Nvenc::new(&dev.device, Settings { chroma444: true, width: w, height: h, fps, rate: Rate::Stream(kbps), preset: 2 }).unwrap());
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let (mut each, mut sharp, mut largest, mut late) = (vec![], vec![], 0, 0);
        let begin = Instant::now();
        for i in 0..frames {
            let due = begin + Duration::from_secs(1) * i / fps;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let (t, src) = (Instant::now(), &self.pictures[i as usize % 6]);
            if let Some(n) = &mut stream {
                n.encode(&both.ayuv(src).unwrap(), i == 0).unwrap();
            }
            if let Some(b) = &mut base {
                while !b.reserve(2, Duration::from_millis(50)).unwrap() {}
                let nv12 = if mix == Mix::Fast { fast.convert(src).unwrap() } else { both.nv12(src).unwrap() };
                let frames = b.encode(&nv12, i == 0, u64::from(i), 0).unwrap().unwrap();
                completed(b, frames);
            }
            each.push(ms(t));
            if matches!(mix, Mix::Hybrid(n) if n != 0 && i % n == n - 1) {
                let t = Instant::now();
                let ayuv = both.ayuv(src).unwrap();
                largest = largest.max(super::session::sharp_picture(dev, &ayuv, (w, h), &mut self.quantizer, usize::MAX).unwrap().len());
                sharp.push(ms(t));
            }
            late += u32::from(due.elapsed() > Duration::from_secs(1) / fps);
        }
        (each, sharp, largest, late)
    }
}

const SIZES: [((u32, u32), u32); 4] = [((2560, 1440), 60), ((2560, 1440), 120), ((3840, 2160), 60), ((3840, 2160), 120)];

/// `cargo test --release … measure_hybrid -- --ignored --nocapture`: how long each mode takes, the encoders'
/// time included. Half a minute.
#[test]
#[ignore = "a measurement"]
fn measure_hybrid() {
    let Some(dev) = device(NVIDIA) else { return };
    let line = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        if v.is_empty() { "–".into() } else { format!("{:.1}/{:.1}/{:.1}", v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1]) }
    };
    let t = Instant::now();
    super::nvenc::available(&dev.device).unwrap();
    eprintln!("asking the card for 4:4:4: {:.0} ms; times are median/95th percentile/longest in ms", t.elapsed().as_secs_f64() * 1e3);
    for (size, fps) in SIZES {
        let mut load = Load::new(&dev, size, fps);
        // A sharp picture four times a second: more often than ever happens.
        for mix in [Mix::Fast, Mix::Hybrid(0), Mix::Hybrid(fps / 4), Mix::Sharp] {
            let (each, sharp, largest, late) = load.run(mix, fps * 2);
            eprintln!("{size:?} {fps} Hz {mix:?}: frame {}, sharp picture {} ({} KB), {late} of {} frames late", line(each), line(sharp), largest / 1000, fps * 2);
        }
    }
}

/// The same way: what a game next to it loses. The card changes its speed by itself, by more than the encoders
/// take, so each run is compared with the game alone right before and after it. Two minutes.
#[test]
#[ignore = "a measurement"]
fn measure_game() {
    let Some(dev) = device(NVIDIA) else { return };
    let game = Game::start();
    let rate = |f: &mut dyn FnMut()| {
        let (t, n) = (Instant::now(), game.frames.load(Ordering::Relaxed));
        f();
        (game.frames.load(Ordering::Relaxed) - n) as f64 / t.elapsed().as_secs_f64()
    };
    let alone = || rate(&mut || std::thread::sleep(Duration::from_millis(400)));
    std::thread::sleep(Duration::from_secs(4)); // until the card runs at its full clock
    for (size, fps) in SIZES {
        let mut load = Load::new(&dev, size, fps);
        let mixes = [Mix::Fast, Mix::Hybrid(0), Mix::Hybrid(fps / 4), Mix::Sharp];
        let mut kept = [const { vec![] }; 4];
        let mut before = alone();
        for _ in 0..7 {
            for (mix, kept) in mixes.iter().zip(&mut kept) {
                let with = rate(&mut || drop(load.run(*mix, fps / 2)));
                let after = alone();
                kept.push((with / ((before + after) / 2.0) - 1.0) * 100.0);
                before = after;
            }
        }
        for (mix, mut kept) in mixes.iter().zip(kept) {
            kept.sort_by(f64::total_cmp);
            eprintln!("{size:?} {fps} Hz {mix:?}: the game {:+.1} % ({:+.1} to {:+.1}), about {before:.0} fps alone", kept[3], kept[1], kept[5]);
        }
    }
}

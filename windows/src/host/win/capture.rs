//! DXGI Desktop Duplication of one output (the primary one unless the viewer picked another).
//!
//! - The D3D11 device is created on the adapter that drives the output (duplication requires it;
//!   on hybrid-GPU laptops that is usually the integrated GPU).
//! - `IDXGIOutput5::DuplicateOutput1` is tried first, then `IDXGIOutput1::DuplicateOutput`.
//!   SDR desktops are duplicated as BGRA8. With Windows HDR on (`IDXGIOutput6::GetDesc1` reports
//!   the HDR10 color space; checked again each time the duplicator is re-created, as turning HDR
//!   on or off ends the old one with ACCESS_LOST), the desktop is duplicated as FP16 scRGB and
//!   tone-mapped on the GPU (`tonemap`, math in `host::hdr`) to BGRA8 sRGB, with SDR content
//!   scaled by the display's "SDR content brightness" so SDR white stays full white. Asking for
//!   BGRA8 there instead gets Windows' own conversion, which looks washed out.
//! - Each updated frame is copied into our own BGRA texture right away and the duplication frame is
//!   released, so the GPU-side copy can be re-encoded later (keyframe on request) without a new frame.
//!   Only the regions DXGI reports as changed (dirty rects, move destinations) are copied, unless
//!   that is most of the screen, the metadata can't be read, the output is rotated, or our copy
//!   missed an update (`need_full`): then the whole texture. On an HDR desktop the copy is an FP16
//!   texture, and the same regions are then tone-mapped into the BGRA one.
//! - The pointer (not part of the image) comes with the frames too: position and shape updates
//!   (also pointer-only frames, `AccumulatedFrames == 0`), handed to the cursor thread. Rotated
//!   outputs don't report it (the cursor thread polls GetCursorInfo instead).
//! - DXGI_ERROR_ACCESS_LOST (mode change, desktop switch, full-screen app) → the caller re-creates
//!   the duplicator. On the secure desktop creation fails with E_ACCESSDENIED until it goes away.

use super::hr;
use super::tonemap::ToneMapper;
use crate::host::hdr::{self, CaptureFormat};
use crate::host::input::PxRect;
use crate::host::video::{dxgi_color_cursor, dxgi_masked_color_cursor, dxgi_mono_cursor, plan_partial_copy, CursorImage, PxBox, MAX_PARTIAL_REGIONS};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::core::{Interface, Result};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, E_ACCESSDENIED, E_NOTIMPL, LUID, POINT, RECT};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, HMONITOR, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

/// The output being streamed.
pub struct Output {
    pub adapter: IDXGIAdapter1,
    pub output: IDXGIOutput1,
    /// Desktop rectangle in virtual-desktop pixels (rotated orientation).
    pub rect: PxRect,
    pub rotation: DXGI_MODE_ROTATION,
    pub monitor: HMONITOR,
    pub luid: LUID,
    pub adapter_name: String,
    pub device_name: String,
}

impl Output {
    /// A texture resize can accompany a desktop mode change without ACCESS_LOST.
    pub fn geometry_changed(&self) -> bool {
        let Ok(d) = (unsafe { self.output.GetDesc() }) else { return true };
        let r = d.DesktopCoordinates;
        let rect = PxRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        rect != self.rect || d.Rotation != self.rotation
    }

    /// True if Windows HDR is on for this output now (`IDXGIOutput6`, Windows 10 1703+; older
    /// systems have no HDR desktop).
    pub fn hdr(&self) -> bool {
        unsafe {
            self.output
                .cast::<IDXGIOutput6>()
                .and_then(|o6| o6.GetDesc1())
                .is_ok_and(|d| hdr::is_hdr_color_space(d.ColorSpace.0))
        }
    }

    /// The SDR white level ("SDR content brightness") of this output's display, in nits, or None
    /// if Windows doesn't say.
    pub fn sdr_white_nits(&self) -> Option<f32> {
        sdr_white_level(&self.device_name)
    }

    /// The monitor's DPI scale (1.0 = 96 dpi): VideoConfig.scale.
    pub fn dpi_scale(&self) -> f32 {
        unsafe {
            let (mut x, mut y) = (0u32, 0u32);
            if GetDpiForMonitor(self.monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok() && x > 0 {
                x as f32 / 96.0
            } else {
                1.0
            }
        }
    }
}

pub(super) fn wstr(w: &[u16]) -> String {
    let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..n])
}

/// The active display paths (`QueryDisplayConfig`): which source (GDI device) shows on which target
/// (monitor).
pub(super) fn active_paths() -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
    // The configuration can change between the size query and the query itself: retry.
    for _ in 0..4 {
        unsafe {
            let (mut np, mut nm) = (0u32, 0u32);
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            let r = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
            if r == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if r != ERROR_SUCCESS {
                return None;
            }
            paths.truncate(np as usize);
            return Some(paths);
        }
    }
    None
}

/// The GDI device name (`\\.\DISPLAYn`, as in `DXGI_OUTPUT_DESC`) of a path's source.
pub(super) fn source_name(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: p.sourceInfo.adapterId,
            id: p.sourceInfo.id,
        },
        viewGdiDeviceName: [0; 32],
    };
    (unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } == 0).then(|| wstr(&src.viewGdiDeviceName))
}

/// The SDR white level of the display showing GDI device `device_name`, in nits:
/// `DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL` on the matching active path's target.
fn sdr_white_level(device_name: &str) -> Option<f32> {
    let p = active_paths()?.into_iter().find(|p| source_name(p).is_some_and(|n| n.eq_ignore_ascii_case(device_name)))?;
    let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
            adapterId: p.targetInfo.adapterId,
            id: p.targetInfo.id,
        },
        SDRWhiteLevel: 0,
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } != 0 {
        return None;
    }
    hdr::sdr_white_nits(white.SDRWhiteLevel)
}

fn dxgi_format(f: CaptureFormat) -> DXGI_FORMAT {
    match f {
        CaptureFormat::Bgra8 => DXGI_FORMAT_B8G8R8A8_UNORM,
        CaptureFormat::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
    }
}

fn format_name(f: DXGI_FORMAT) -> String {
    match f {
        DXGI_FORMAT_B8G8R8A8_UNORM => CaptureFormat::Bgra8.name().into(),
        DXGI_FORMAT_R16G16B16A16_FLOAT => CaptureFormat::Rgba16Float.name().into(),
        f => format!("DXGI format {}", f.0),
    }
}

/// Tone-mapping failures in this process (the shader didn't compile, or a pass failed). From
/// `TONEMAP_MAX_FAILURES` on, HDR desktops are duplicated as BGRA8 (Windows' conversion: washed
/// out, but a picture) rather than failing over and over.
static TONEMAP_FAILURES: AtomicU32 = AtomicU32::new(0);
const TONEMAP_MAX_FAILURES: u32 = 3;

fn tonemap_usable() -> bool {
    TONEMAP_FAILURES.load(Ordering::Relaxed) < TONEMAP_MAX_FAILURES
}

/// How often the output's HDR state and SDR white level are read again: the "Use HDR" switch
/// usually ends the duplication (ACCESS_LOST), but the brightness slider can move any time.
const COLOR_RECHECK: Duration = Duration::from_secs(5);

/// Finds the output of GDI device `device` and its adapter; the primary one (the monitor at the
/// desktop origin) if that is None or not there.
pub fn find_output(device: Option<&str>) -> Result<Output> {
    unsafe {
        let primary = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let (mut first, mut main): (Option<Output>, Option<Output>) = (None, None);
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let ad = adapter.GetDesc1()?;
            let mut o = 0;
            while let Ok(out) = adapter.EnumOutputs(o) {
                o += 1;
                let d = out.GetDesc()?;
                if !d.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = d.DesktopCoordinates;
                let info = Output {
                    adapter: adapter.clone(),
                    output: out.cast()?,
                    rect: PxRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
                    rotation: d.Rotation,
                    monitor: d.Monitor,
                    luid: ad.AdapterLuid,
                    adapter_name: wstr(&ad.Description),
                    device_name: wstr(&d.DeviceName),
                };
                if device.is_some_and(|n| n.eq_ignore_ascii_case(&info.device_name)) || device.is_none() && d.Monitor == primary {
                    return Ok(info);
                }
                if d.Monitor == primary {
                    main = Some(info);
                } else if first.is_none() {
                    first = Some(info);
                }
            }
        }
        main.or(first).ok_or_else(|| windows::core::Error::new(DXGI_ERROR_NOT_FOUND, "no output attached to the desktop"))
    }
}

/// D3D11 device on the output's adapter, with video support, multithread protection and an MF
/// DXGI device manager (shared with the encoder MFT). A PC without a graphics card (many virtual
/// machines) has no video support: everything happens on the processor there.
pub struct Device {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    /// None: no video support.
    pub manager: Option<IMFDXGIDeviceManager>,
}

impl Device {
    pub fn new(adapter: &IDXGIAdapter1) -> Result<Device> {
        crate::win::d3d::mf_startup()?;
        unsafe {
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];
            let adapter = adapter.cast()?;
            let (made, video) = match crate::win::d3d::create_device(Some(&adapter), &levels) {
                Err(e) if e.code() == DXGI_ERROR_UNSUPPORTED => (crate::win::d3d::create_plain_device(&adapter, &levels)?, false),
                r => (r?, true),
            };
            let (device, context, _) = made;
            // The encoder MFT uses the device from its own threads.
            let mt: ID3D11Multithread = context.cast()?;
            let _ = mt.SetMultithreadProtected(true);
            if !video {
                return Ok(Device { device, context, manager: None });
            }
            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.unwrap();
            manager.ResetDevice(&device, token)?;
            Ok(Device { device, context, manager: Some(manager) })
        }
    }
}

/// Pointer position/visibility reported by Desktop Duplication: the hotspot, in pixels relative to
/// the output's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerPos {
    pub x: i32,
    pub y: i32,
    pub visible: bool,
}

/// Result of one `Duplicator::acquire` call.
pub struct AcquireResult {
    /// True when `Duplicator::frame` was updated with new desktop pixels.
    pub updated: bool,
    /// Then: how many earlier updates Windows had put into the same image.
    pub merged: u32,
    /// New cursor shape reported by DXGI on this frame, if any.
    pub pointer_shape: Option<CursorImage>,
    /// New cursor position/visibility reported by DXGI on this frame, if any.
    pub pointer_pos: Option<PointerPos>,
}

/// Cap pointer shape buffer allocation (a 1024x1024 32-bpp cursor is 4 MiB).
const MAX_POINTER_SHAPE_BYTES: usize = 4 * 1024 * 1024;

/// Size the writable slice for this call, releasing outlier allocations after demand drops.
fn resize_scratch<T: Default + Clone>(buf: &mut Vec<T>, count: usize) {
    buf.resize(count, T::default());
    if buf.capacity() > count.saturating_mul(4) {
        buf.shrink_to_fit();
    }
}

/// One Desktop Duplication session.
pub struct Duplicator {
    dup: IDXGIOutputDuplication,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    /// Our copy of the latest desktop image (BGRA, texture dimensions = unrotated mode).
    pub frame: Option<ID3D11Texture2D>,
    /// Where the last update changed `frame`; None = perhaps everywhere (always on a rotated output).
    pub changed: Option<Vec<PxBox>>,
    /// HDR desktop: our FP16 scRGB copy, tone-mapped into `frame`. None on SDR desktops.
    raw: Option<ID3D11Texture2D>,
    /// Built when the output had HDR on at creation (and tone mapping works).
    tonemap: Option<ToneMapper>,
    /// The output (for `GetDesc1`), its GDI device name, and whether it had HDR on at creation.
    output: IDXGIOutput1,
    device_name: String,
    hdr_output: bool,
    color_checked: Instant,
    /// The SDR white level changed: map the whole frame on the next update.
    remap_all: bool,
    /// Desktop texture size (panel orientation).
    pub tex_w: u32,
    pub tex_h: u32,
    pub rotation: DXGI_MODE_ROTATION,
    /// Reusable metadata buffers for dirty/move rect updates.
    move_rects: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    dirty_rects: Vec<RECT>,
    /// `frame` doesn't hold the latest desktop image (new texture, or an update that couldn't be
    /// applied): the next update must be a full copy, as partial ones only patch what changed.
    need_full: bool,
    /// Reusable buffer for `GetFramePointerShape`.
    pointer_buf: Vec<u8>,
    /// Last DXGI cursor hotspot (added to `PointerPosition.Position`, which is top-left).
    pointer_hotspot: (i32, i32),
}

impl Duplicator {
    pub fn new(dev: &Device, out: &Output) -> Result<Duplicator> {
        let hdr_output = out.hdr();
        let white = if hdr_output { out.sdr_white_nits() } else { None };
        let tonemap = if hdr_output && tonemap_usable() {
            let scale = hdr::scrgb_scale(white.unwrap_or(hdr::SDR_WHITE_FALLBACK_NITS));
            match ToneMapper::new(&dev.device, &dev.context, scale) {
                Ok(t) => Some(t),
                Err(e) => {
                    // A shader that doesn't compile won't next time either.
                    TONEMAP_FAILURES.store(TONEMAP_MAX_FAILURES, Ordering::Relaxed);
                    crate::host::log(&format!("capture: HDR tone mapping unavailable ({}); using Windows' conversion", hr(&e)));
                    None
                }
            }
        } else {
            None
        };
        let formats: Vec<DXGI_FORMAT> = hdr::duplicate_formats(hdr_output, tonemap.is_some()).iter().map(|&f| dxgi_format(f)).collect();
        unsafe {
            let legacy = |e: &windows::core::Error| {
                crate::host::log(&format!("capture: DuplicateOutput1 failed ({}); trying DuplicateOutput", hr(e)));
                out.output.DuplicateOutput(&dev.device)
            };
            let dup = match out.output.cast::<IDXGIOutput5>() {
                Ok(o5) => match o5.DuplicateOutput1(&dev.device, 0, &formats) {
                    Ok(d) => d,
                    // Not on the secure desktop (access denied whatever the format).
                    Err(e) if formats.len() > 1 && e.code() != E_ACCESSDENIED => {
                        crate::host::log(&format!("capture: FP16 duplication failed ({}); trying BGRA8", hr(&e)));
                        match o5.DuplicateOutput1(&dev.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                            Ok(d) => d,
                            Err(e) => legacy(&e)?,
                        }
                    }
                    Err(e) => legacy(&e)?,
                },
                Err(_) => out.output.DuplicateOutput(&dev.device)?,
            };
            let d = dup.GetDesc();
            let white_text = match (hdr_output, white) {
                (false, _) => String::new(),
                (true, Some(w)) => format!(", SDR white {w:.0} nits"),
                (true, None) => format!(", SDR white unknown (assuming {:.0} nits)", hdr::SDR_WHITE_FALLBACK_NITS),
            };
            crate::host::log(&format!(
                "capture: HDR {}, capture format {}{}{}",
                if hdr_output { "on" } else { "off" },
                format_name(d.ModeDesc.Format),
                if hdr_output && d.ModeDesc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT { ", tone-mapped to BGRA8" } else { "" },
                white_text,
            ));
            Ok(Duplicator {
                dup,
                context: dev.context.clone(),
                device: dev.device.clone(),
                frame: None,
                changed: None,
                raw: None,
                tonemap,
                output: out.output.clone(),
                device_name: out.device_name.clone(),
                hdr_output,
                color_checked: Instant::now(),
                remap_all: false,
                tex_w: d.ModeDesc.Width,
                tex_h: d.ModeDesc.Height,
                rotation: d.Rotation,
                move_rects: Vec::new(),
                dirty_rects: Vec::new(),
                need_full: true,
                pointer_buf: Vec::new(),
                pointer_hotspot: (0, 0),
            })
        }
    }

    /// Waits up to `timeout_ms` for a new desktop image or pointer update.
    /// `Err(DXGI_ERROR_ACCESS_LOST etc.)` means this duplicator is dead: drop and re-create it.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<AcquireResult> {
        self.recheck_color()?;
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return Ok(AcquireResult { updated: false, merged: 0, pointer_shape: None, pointer_pos: None });
                }
                Err(e) => return Err(e),
            }
            let r = self.take(&info, res);
            let _ = self.dup.ReleaseFrame();
            r
        }
    }

    unsafe fn take(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, res: Option<IDXGIResource>) -> Result<AcquireResult> {
        // Pointer first: pointer-only frames (AccumulatedFrames == 0) carry nothing else.
        let unrotated = matches!(self.rotation, DXGI_MODE_ROTATION_UNSPECIFIED | DXGI_MODE_ROTATION_IDENTITY);
        let (mut pointer_shape, mut pointer_pos) = (None, None);
        if unrotated {
            if info.PointerShapeBufferSize > 0 {
                pointer_shape = self.read_pointer_shape(info.PointerShapeBufferSize);
                // A failed read leaves the viewer using the preceding shape and its hotspot.
                if let Some(img) = &pointer_shape {
                    self.pointer_hotspot = (img.hot_x as i32, img.hot_y as i32);
                }
            }
            if info.LastMouseUpdateTime != 0 {
                // Position is the shape's top-left corner; report the hotspot.
                pointer_pos = Some(PointerPos {
                    x: info.PointerPosition.Position.x.saturating_add(self.pointer_hotspot.0),
                    y: info.PointerPosition.Position.y.saturating_add(self.pointer_hotspot.1),
                    visible: info.PointerPosition.Visible.as_bool(),
                });
            }
        }
        // AccumulatedFrames == 0 / LastPresentTime == 0: only the pointer changed.
        let res = match res {
            Some(r) if info.AccumulatedFrames > 0 && info.LastPresentTime != 0 => r,
            _ => {
                if info.AccumulatedFrames > 0 {
                    self.need_full = true; // an image update we didn't apply: never patch on top of it
                }
                return Ok(AcquireResult { updated: false, merged: 0, pointer_shape, pointer_pos });
            }
        };
        let src: ID3D11Texture2D = res.cast()?;
        let mut sd = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut sd);
        // FP16 only arrives when it was asked for, i.e. with the tone mapper built.
        let hdr_src = sd.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        if hdr_src && self.tonemap.is_none() {
            return Err(windows::core::Error::new(E_NOTIMPL, "FP16 desktop image without tone mapping"));
        }
        let frame_format = if hdr_src { DXGI_FORMAT_B8G8R8A8_UNORM } else { sd.Format };
        let matches = |t: &Option<ID3D11Texture2D>, format: DXGI_FORMAT| {
            t.as_ref().is_some_and(|t| {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                t.GetDesc(&mut d);
                d.Width == sd.Width && d.Height == sd.Height && d.Format == format
            })
        };
        let reuse = matches(&self.frame, frame_format) && if hdr_src { matches(&self.raw, sd.Format) } else { self.raw.is_none() };
        if !reuse {
            let make = |format: DXGI_FORMAT, bind: u32| -> Result<ID3D11Texture2D> {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: sd.Width,
                    Height: sd.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
                Ok(t.unwrap())
            };
            self.frame = None;
            self.raw = if hdr_src { Some(make(sd.Format, D3D11_BIND_SHADER_RESOURCE.0 as u32)?) } else { None };
            self.frame = Some(make(frame_format, (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32)?);
            self.need_full = true;
            self.tex_w = sd.Width;
            self.tex_h = sd.Height;
            crate::host::log(&format!(
                "capture: desktop texture {}x{} format {}{}",
                sd.Width,
                sd.Height,
                format_name(sd.Format),
                if hdr_src { ", tone-mapped to BGRA8" } else { "" }
            ));
        }
        if let Some(f) = self.frame.clone() {
            // The acquired surface is the whole current desktop, so the changed regions (dirty
            // rects and move destinations) are copied from it as they are.
            let plan = if !self.need_full && unrotated && info.TotalMetadataBufferSize > 0 {
                self.changed_regions(info.TotalMetadataBufferSize).and_then(|r| plan_partial_copy(&r, sd.Width, sd.Height))
            } else {
                None
            };
            self.changed = if self.remap_all { None } else { plan.clone() };
            // HDR: copy into the FP16 texture, then tone-map the same regions into `frame`.
            let dst = if hdr_src { self.raw.clone().unwrap_or_else(|| f.clone()) } else { f.clone() };
            match plan.as_deref() {
                Some(boxes) => {
                    for &(l, t, r, b) in boxes {
                        let bx = D3D11_BOX { left: l, top: t, front: 0, right: r, bottom: b, back: 1 };
                        self.context.CopySubresourceRegion(&dst, 0, l, t, 0, &src, 0, Some(&bx));
                    }
                }
                None => self.context.CopyResource(&dst, &src),
            }
            if let (true, Some(tm)) = (hdr_src, self.tonemap.as_mut()) {
                // A new SDR white level changes every pixel: map the whole frame then.
                let boxes = if self.remap_all { None } else { plan.as_deref() };
                if let Err(e) = tm.run(&dst, &f, sd.Width, sd.Height, boxes) {
                    TONEMAP_FAILURES.fetch_add(1, Ordering::Relaxed);
                    self.need_full = true;
                    return Err(windows::core::Error::new(e.code(), format!("HDR tone mapping failed: {}", e.message())));
                }
                self.remap_all = false;
            }
            self.need_full = false;
        }
        Ok(AcquireResult { updated: true, merged: info.AccumulatedFrames - 1, pointer_shape, pointer_pos })
    }

    /// Every `COLOR_RECHECK`: HDR turned on or off without ending the duplication → an error, so
    /// the caller re-creates the duplicator for the new state; a new SDR white level → the tone
    /// mapper gets the new scale and the next update maps the whole frame.
    fn recheck_color(&mut self) -> Result<()> {
        if self.color_checked.elapsed() < COLOR_RECHECK {
            return Ok(());
        }
        self.color_checked = Instant::now();
        let hdr_now = unsafe { self.output.cast::<IDXGIOutput6>().and_then(|o6| o6.GetDesc1()) }
            .map(|d| hdr::is_hdr_color_space(d.ColorSpace.0))
            .unwrap_or(self.hdr_output);
        if hdr_now != self.hdr_output {
            return Err(windows::core::Error::new(DXGI_ERROR_ACCESS_LOST, format!("HDR turned {}", if hdr_now { "on" } else { "off" })));
        }
        let Some(tm) = self.tonemap.as_mut() else { return Ok(()) };
        let Some(white) = sdr_white_level(&self.device_name) else { return Ok(()) };
        let scale = hdr::scrgb_scale(white);
        if scale != tm.scale() {
            crate::host::log(&format!("capture: SDR white now {white:.0} nits"));
            tm.set_scale(scale);
            self.remap_all = true;
        }
        Ok(())
    }

    /// This frame's dirty rects and move destinations, or None if DXGI can't say (any error):
    /// the caller then copies the whole frame.
    unsafe fn changed_regions(&mut self, meta_bytes: u32) -> Option<Vec<(i32, i32, i32, i32)>> {
        let move_sz = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
        let rect_sz = std::mem::size_of::<RECT>();
        // DXGI returns MORE_DATA if either list exceeds the partial-copy budget. In that
        // case a full copy is cheaper and no larger scratch allocation is needed.
        let cap_moves = (meta_bytes as usize).div_ceil(move_sz).min(MAX_PARTIAL_REGIONS);
        resize_scratch(&mut self.move_rects, cap_moves);
        let mut move_bytes = 0u32;
        let move_capacity = cap_moves.checked_mul(move_sz)?.try_into().ok()?;
        self.dup.GetFrameMoveRects(move_capacity, self.move_rects.as_mut_ptr(), &mut move_bytes).ok()?;
        let cap_dirty = (meta_bytes as usize).div_ceil(rect_sz).min(MAX_PARTIAL_REGIONS);
        resize_scratch(&mut self.dirty_rects, cap_dirty);
        let mut dirty_bytes = 0u32;
        let dirty_capacity = cap_dirty.checked_mul(rect_sz)?.try_into().ok()?;
        self.dup.GetFrameDirtyRects(dirty_capacity, self.dirty_rects.as_mut_ptr(), &mut dirty_bytes).ok()?;
        let moves = (move_bytes as usize / move_sz).min(self.move_rects.len());
        let dirty = (dirty_bytes as usize / rect_sz).min(self.dirty_rects.len());
        if moves + dirty > MAX_PARTIAL_REGIONS {
            return None;
        }
        let rect = |r: &RECT| (r.left, r.top, r.right, r.bottom);
        Some(self.move_rects[..moves].iter().map(|m| rect(&m.DestinationRect)).chain(self.dirty_rects[..dirty].iter().map(rect)).collect())
    }

    /// Reads the DXGI pointer shape bitmap and converts monochrome/color/masked-color to BGRA.
    unsafe fn read_pointer_shape(&mut self, buf_size: u32) -> Option<CursorImage> {
        let want = buf_size as usize;
        if want == 0 || want > MAX_POINTER_SHAPE_BYTES {
            return None;
        }
        resize_scratch(&mut self.pointer_buf, want);
        let mut req_size = 0u32;
        let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        if let Err(e) = self.dup.GetFramePointerShape(
            buf_size,
            self.pointer_buf.as_mut_ptr() as *mut c_void,
            &mut req_size,
            &mut shape_info,
        ) {
            if e.code() == DXGI_ERROR_MORE_DATA && req_size > 0 && (req_size as usize) <= MAX_POINTER_SHAPE_BYTES {
                resize_scratch(&mut self.pointer_buf, req_size as usize);
                self.dup
                    .GetFramePointerShape(
                        req_size,
                        self.pointer_buf.as_mut_ptr() as *mut c_void,
                        &mut req_size,
                        &mut shape_info,
                    )
                    .ok()?;
            } else {
                return None;
            }
        }
        let len = (req_size as usize).min(self.pointer_buf.len());
        let data = &self.pointer_buf[..len];
        let w = shape_info.Width;
        let (h, bgra) = if shape_info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
            let h = shape_info.Height / 2;
            (h, dxgi_mono_cursor(data, w, h, shape_info.Pitch)?)
        } else if shape_info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
            let h = shape_info.Height;
            (h, dxgi_color_cursor(data, w, h, shape_info.Pitch)?)
        } else if shape_info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
            let h = shape_info.Height;
            (h, dxgi_masked_color_cursor(data, w, h, shape_info.Pitch)?)
        } else {
            return None;
        };
        let hot_x = (shape_info.HotSpot.x.max(0) as u32).min(w.saturating_sub(1));
        let hot_y = (shape_info.HotSpot.y.max(0) as u32).min(h.saturating_sub(1));
        Some(CursorImage { w, h, hot_x, hot_y, bgra })
    }
}

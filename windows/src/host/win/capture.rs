//! DXGI Desktop Duplication of the primary output.
//!
//! - The D3D11 device is created on the adapter that drives the output (duplication requires it;
//!   on hybrid-GPU laptops that is usually the integrated GPU).
//! - `IDXGIOutput5::DuplicateOutput1` (BGRA only) is tried first, then `IDXGIOutput1::DuplicateOutput`.
//! - Each updated frame is copied into our own BGRA texture right away and the duplication frame is
//!   released, so the GPU-side copy can be re-encoded later (keyframe on request) without a new frame.
//!   Only the regions DXGI reports as changed (dirty rects, move destinations) are copied, unless
//!   that is most of the screen, the metadata can't be read, the output is rotated, or our copy
//!   missed an update (`need_full`): then the whole texture.
//! - The pointer (not part of the image) comes with the frames too: position and shape updates
//!   (also pointer-only frames, `AccumulatedFrames == 0`), handed to the cursor thread. Rotated
//!   outputs don't report it (the cursor thread polls GetCursorInfo instead).
//! - DXGI_ERROR_ACCESS_LOST (mode change, desktop switch, full-screen app) → the caller re-creates
//!   the duplicator. On the secure desktop creation fails with E_ACCESSDENIED until it goes away.

use super::hr;
use crate::host::input::PxRect;
use crate::host::video::{dxgi_color_cursor, dxgi_masked_color_cursor, dxgi_mono_cursor, plan_partial_copy, CursorImage, MAX_PARTIAL_REGIONS};
use std::ffi::c_void;
use windows::core::{Interface, Result};
use windows::Win32::Foundation::{HMODULE, LUID, POINT, RECT};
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

fn wstr(w: &[u16]) -> String {
    let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..n])
}

/// Finds the primary output (the monitor at the desktop origin) and its adapter.
pub fn primary_output() -> Result<Output> {
    unsafe {
        let primary = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut first: Option<Output> = None;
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
                if d.Monitor == primary {
                    return Ok(info);
                }
                if first.is_none() {
                    first = Some(info);
                }
            }
        }
        first.ok_or_else(|| windows::core::Error::new(DXGI_ERROR_NOT_FOUND, "no output attached to the desktop"))
    }
}

/// D3D11 device on the output's adapter, with video support, multithread protection and an MF
/// DXGI device manager (shared with the encoder MFT).
pub struct Device {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
}

impl Device {
    pub fn new(adapter: &IDXGIAdapter1) -> Result<Device> {
        crate::win::d3d::mf_startup()?;
        unsafe {
            let mut device = None;
            let mut context = None;
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];
            let adapter: IDXGIAdapter = adapter.cast()?;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device: ID3D11Device = device.unwrap();
            let context: ID3D11DeviceContext = context.unwrap();
            // The encoder MFT uses the device from its own threads.
            let mt: ID3D11Multithread = context.cast()?;
            let _ = mt.SetMultithreadProtected(true);
            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.unwrap();
            manager.ResetDevice(&device, token)?;
            Ok(Device { device, context, manager })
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
        unsafe {
            let dup = match out.output.cast::<IDXGIOutput5>() {
                Ok(o5) => match o5.DuplicateOutput1(&dev.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                    Ok(d) => d,
                    Err(e) => {
                        crate::host::log(&format!("capture: DuplicateOutput1 failed ({}); trying DuplicateOutput", hr(&e)));
                        out.output.DuplicateOutput(&dev.device)?
                    }
                },
                Err(_) => out.output.DuplicateOutput(&dev.device)?,
            };
            let d = dup.GetDesc();
            Ok(Duplicator {
                dup,
                context: dev.context.clone(),
                device: dev.device.clone(),
                frame: None,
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
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return Ok(AcquireResult { updated: false, pointer_shape: None, pointer_pos: None });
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
                self.pointer_hotspot = pointer_shape.as_ref().map_or((0, 0), |img| (img.hot_x as i32, img.hot_y as i32));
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
                return Ok(AcquireResult { updated: false, pointer_shape, pointer_pos });
            }
        };
        let src: ID3D11Texture2D = res.cast()?;
        let mut sd = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut sd);
        let reuse = self.frame.as_ref().is_some_and(|f| {
            let mut fd = D3D11_TEXTURE2D_DESC::default();
            f.GetDesc(&mut fd);
            fd.Width == sd.Width && fd.Height == sd.Height && fd.Format == sd.Format
        });
        if !reuse {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: sd.Width,
                Height: sd.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: sd.Format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
            self.frame = t;
            self.need_full = true;
            self.tex_w = sd.Width;
            self.tex_h = sd.Height;
            crate::host::log(&format!("capture: desktop texture {}x{} format {}", sd.Width, sd.Height, sd.Format.0));
        }
        if let Some(f) = self.frame.clone() {
            // The acquired surface is the whole current desktop, so the changed regions (dirty
            // rects and move destinations) are copied from it as they are.
            let plan = if !self.need_full && unrotated && info.TotalMetadataBufferSize > 0 {
                self.changed_regions(info.TotalMetadataBufferSize).and_then(|r| plan_partial_copy(&r, sd.Width, sd.Height))
            } else {
                None
            };
            match plan {
                Some(boxes) => {
                    for (l, t, r, b) in boxes {
                        let bx = D3D11_BOX { left: l, top: t, front: 0, right: r, bottom: b, back: 1 };
                        self.context.CopySubresourceRegion(&f, 0, l, t, 0, &src, 0, Some(&bx));
                    }
                }
                None => self.context.CopyResource(&f, &src),
            }
            self.need_full = false;
        }
        Ok(AcquireResult { updated: true, pointer_shape, pointer_pos })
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

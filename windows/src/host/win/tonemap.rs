//! GPU tone mapping of an HDR desktop: our FP16 scRGB copy → the BGRA8 sRGB frame the video
//! processor converts (`convert`). A full-screen triangle with a pixel shader that reads the source
//! 1:1 (`Load`, no sampling), scissored to the regions that changed, so a partial update only
//! re-maps what it copied. The per-pixel math is `host::hdr::tone_map` (unit-tested there): keep
//! the HLSL in step with it.
//!
//! The shader is compiled at run time with D3DCompile, as the viewer's renderer does, and only on
//! an HDR desktop. Shader model 4.0, so it runs on every feature level the host device accepts.

use crate::host::hdr;
use crate::host::video::PxBox;
use windows::core::{Interface, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SHADER: &str = r#"
struct VO { float4 pos : SV_Position; };

VO vs_main(uint id : SV_VertexID) {
    VO o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}

Texture2D<float4> src : register(t0);
// scale = 80 / SDR white nits; shoulder = hdr::HIGHLIGHT_SHOULDER.
cbuffer Params : register(b0) { float scale; float shoulder; float2 pad; };

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

float srgb(float x) {
    x = saturate(x);
    return x <= 0.0031308 ? 12.92 * x : 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}

float4 ps_main(VO i) : SV_Target {
    float3 c = src.Load(int3(i.pos.xy, 0)).rgb;
    // Non-finite input (never expected from the compositor) becomes black.
    if (any(isnan(c)) || any(isinf(c))) c = float3(0.0, 0.0, 0.0);
    c = clamp(c * scale, -65504.0, 65504.0);
    float y = dot(c, LUMA);
    if (!(y > 0.0)) return float4(0.0, 0.0, 0.0, 1.0);
    // Out of gamut (negative channels): toward gray at the same luminance until the lowest is 0.
    float mn = min(c.r, min(c.g, c.b));
    if (mn < 0.0) c = y + (c - y) * (y / (y - mn));
    // Highlights: fit the largest channel to 1 (same hue), then pale toward white.
    float mx = max(c.r, max(c.g, c.b));
    if (mx > 1.0) {
        float x = mx - 1.0;
        float t = x / (x + shoulder);
        c = c / mx;
        c = c + (1.0 - c) * t;
    }
    c = saturate(c);
    return float4(srgb(c.r), srgb(c.g), srgb(c.b), 1.0);
}
"#;

/// The compiled shaders, compiled once per process: a duplicator is re-created often (every
/// 0.5 s while the secure desktop is up, on every mode change).
fn bytecode() -> Result<(&'static [u8], &'static [u8])> {
    static CODE: std::sync::OnceLock<std::result::Result<(Vec<u8>, Vec<u8>), (windows::core::HRESULT, String)>> = std::sync::OnceLock::new();
    let code = CODE.get_or_init(|| {
        let compile = |entry, target| crate::win::d3d::compile_hlsl(SHADER, "glide-tonemap.hlsl", entry, target);
        compile("vs_main", "vs_4_0").and_then(|vs| Ok((vs, compile("ps_main", "ps_4_0")?))).map_err(|e| (e.code(), e.message()))
    });
    match code {
        Ok((vs, ps)) => Ok((vs.as_slice(), ps.as_slice())),
        Err((code, msg)) => Err(windows::core::Error::new(*code, msg.as_str())),
    }
}

#[repr(C)]
struct Params {
    scale: f32,
    shoulder: f32,
    pad: [f32; 2],
}

pub struct ToneMapper {
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    /// The encoder MFT shares the device from its own threads: hold the device lock across the
    /// state changes and draws, so nothing interleaves with them.
    mt: ID3D11Multithread,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    /// Solid fill, no culling, scissor on (the default state has scissoring off).
    rs: ID3D11RasterizerState,
    scale: f32,
    /// Views of the current (source, target) textures, keyed by their pointers.
    views: Option<((usize, usize), ID3D11ShaderResourceView, ID3D11RenderTargetView)>,
}

impl ToneMapper {
    /// `scale`: `hdr::scrgb_scale` of the display's SDR white level.
    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, scale: f32) -> Result<ToneMapper> {
        let (vs_code, ps_code) = bytecode()?;
        unsafe {
            let mut vs = None;
            device.CreateVertexShader(vs_code, None, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(ps_code, None, Some(&mut ps))?;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Params>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut cb = None;
            device.CreateBuffer(&desc, None, Some(&mut cb))?;
            let rs_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ScissorEnable: true.into(),
                ..Default::default()
            };
            let mut rs = None;
            device.CreateRasterizerState(&rs_desc, Some(&mut rs))?;
            let mut t = ToneMapper {
                context: context.clone(),
                device: device.clone(),
                mt: context.cast()?,
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                cb: cb.unwrap(),
                rs: rs.unwrap(),
                scale: f32::NAN,
                views: None,
            };
            t.set_scale(scale);
            Ok(t)
        }
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Changes the scRGB scale (the SDR white level changed). The caller re-maps the whole frame.
    pub fn set_scale(&mut self, scale: f32) {
        if scale == self.scale {
            return;
        }
        self.scale = scale;
        let p = Params { scale, shoulder: hdr::HIGHLIGHT_SHOULDER, pad: [0.0; 2] };
        unsafe {
            self.context.UpdateSubresource(&self.cb, 0, None, &p as *const Params as *const _, 0, 0);
        }
    }

    /// Tone-maps `src` (FP16, `w` x `h`) into `dst` (BGRA8, same size): the regions in `boxes`, or
    /// everything when None.
    pub fn run(&mut self, src: &ID3D11Texture2D, dst: &ID3D11Texture2D, w: u32, h: u32, boxes: Option<&[PxBox]>) -> Result<()> {
        unsafe {
            let key = (src.as_raw() as usize, dst.as_raw() as usize);
            if self.views.as_ref().map(|v| v.0) != Some(key) {
                self.views = None;
                let mut srv = None;
                self.device.CreateShaderResourceView(src, None, Some(&mut srv))?;
                let rd = D3D11_RENDER_TARGET_VIEW_DESC {
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 } },
                };
                let mut rtv = None;
                self.device.CreateRenderTargetView(dst, Some(&rd), Some(&mut rtv))?;
                self.views = Some((key, srv.unwrap(), rtv.unwrap()));
            }
            let Some((_, srv, rtv)) = self.views.as_ref() else { return Ok(()) };
            let full = [(0, 0, w, h)];
            let boxes = boxes.unwrap_or(&full);
            let ctx = &self.context;
            self.mt.Enter();
            // Start from the default pipeline state, whatever else used the context.
            ctx.ClearState();
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w as f32, Height: h as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            ctx.RSSetViewports(Some(&[vp]));
            ctx.RSSetState(&self.rs);
            for &(l, t, r, b) in boxes {
                let sc = RECT { left: l as i32, top: t as i32, right: r as i32, bottom: b as i32 };
                ctx.RSSetScissorRects(Some(&[sc]));
                ctx.Draw(3, 0);
            }
            // Leave nothing bound: the video processor reads `dst` next.
            ctx.ClearState();
            self.mt.Leave();
            Ok(())
        }
    }
}

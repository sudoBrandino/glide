//! The colour conversion of hybrid mode (PROTOCOL.md §3.1): BGRA → NV12 for the base layer and
//! AYUV (4:4:4) for the sharp one, BT.709 in limited range, both with the same shader math. The
//! video processor `convert` uses doesn't output AYUV, and rounds some colours the other way: a
//! patch of one layer would show as a faint square on the other.
//!
//! Where the picture is scaled or rotated, a video processor does that first, once for both.

use super::convert::{Converter, Target};
use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

// Rounded here: Direct3D lets a target round a little off. Chroma sits at the left of its two columns and
// between its two rows, as the 4:2:0 formats' default says.
const SHADER: &str = r#"
float4 vs_main(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}

Texture2D<float4> src : register(t0);

float4 steps(float4 v) {
    return floor(v + 0.5) / 255.0;
}

float luma(float3 c) {
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

float2 chroma(float3 c) {
    float y = luma(c);
    return 128.0 + 224.0 * float2((c.b - y) / 1.8556, (c.r - y) / 1.5748);
}

float4 ps_ayuv(float4 pos : SV_Position) : SV_Target {
    float3 c = src.Load(int3(pos.xy, 0)).rgb;
    // V, U, Y, A in memory.
    return steps(float4(chroma(c).yx, 16.0 + 219.0 * luma(c), 255.0));
}

float4 ps_y(float4 pos : SV_Position) : SV_Target {
    return steps(16.0 + 219.0 * luma(src.Load(int3(pos.xy, 0)).rgb));
}

float4 ps_uv(float4 pos : SV_Position) : SV_Target {
    int2 p = int2(pos.xy) * 2;
    int left = max(p.x - 1, 0);
    float3 c = 0.0;
    for (int row = 0; row < 2; row++) {
        c += src.Load(int3(left, p.y + row, 0)).rgb;
        c += 2.0 * src.Load(int3(p.x, p.y + row, 0)).rgb;
        c += src.Load(int3(p.x + 1, p.y + row, 0)).rgb;
    }
    return steps(float4(chroma(c / 8.0), 0.0, 255.0));
}
"#;

const ENTRIES: [(&str, &str); 4] = [("vs_main", "vs_4_0"), ("ps_ayuv", "ps_4_0"), ("ps_y", "ps_4_0"), ("ps_uv", "ps_4_0")];

/// The compiled `ENTRIES`, once per process.
fn bytecode() -> Result<&'static [Vec<u8>]> {
    static CODE: std::sync::OnceLock<std::result::Result<Vec<Vec<u8>>, (windows::core::HRESULT, String)>> = std::sync::OnceLock::new();
    CODE.get_or_init(|| {
        let compile = |(entry, target)| crate::win::d3d::compile_hlsl(SHADER, "glide-yuv.hlsl", entry, target);
        ENTRIES.into_iter().map(compile).collect::<Result<_>>().map_err(|e| (e.code(), e.message()))
    })
    .as_deref()
    .map_err(|(code, msg)| windows::core::Error::new(*code, msg.as_str()))
}

/// One pass: a shader, the view it writes, and that view's size.
type Pass = (ID3D11PixelShader, ID3D11RenderTargetView, (u32, u32));

pub struct YuvConverter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// The base encoder shares the device from its own threads (see `tonemap`).
    mt: ID3D11Multithread,
    vs: ID3D11VertexShader,
    fit: Option<Converter>,
    nv12: Vec<(ID3D11Texture2D, [Pass; 2])>,
    next: usize,
    ayuv: (ID3D11Texture2D, [Pass; 1]),
    /// The view of the picture last read.
    source: Option<(usize, ID3D11ShaderResourceView)>,
}

impl YuvConverter {
    /// As `Converter::new`. `ring`: how many NV12 textures take turns.
    #[allow(clippy::too_many_arguments)]
    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, in_w: u32, in_h: u32, w: u32, h: u32, rotation: DXGI_MODE_ROTATION, ring: usize) -> Result<YuvConverter> {
        let upright = matches!(rotation, DXGI_MODE_ROTATION_UNSPECIFIED | DXGI_MODE_ROTATION_IDENTITY);
        let fit = if upright && (in_w, in_h) == (w, h) { None } else { Some(Converter::new(device, context, in_w, in_h, w, h, rotation, Target::Bgra)?) };
        let code = bytecode()?;
        unsafe {
            let mut vs = None;
            device.CreateVertexShader(&code[0], None, Some(&mut vs))?;
            let shader = |i: usize| -> Result<ID3D11PixelShader> {
                let mut ps = None;
                device.CreatePixelShader(&code[i], None, Some(&mut ps))?;
                Ok(ps.unwrap())
            };
            let texture = |format| -> Result<ID3D11Texture2D> {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    ..Default::default()
                };
                let mut t = None;
                device.CreateTexture2D(&desc, None, Some(&mut t))?;
                Ok(t.unwrap())
            };
            // The format of the view picks the plane.
            let view = |t: &ID3D11Texture2D, format| -> Result<ID3D11RenderTargetView> {
                let desc = D3D11_RENDER_TARGET_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 } },
                };
                let mut v = None;
                device.CreateRenderTargetView(t, Some(&desc), Some(&mut v))?;
                Ok(v.unwrap())
            };
            let (ps_ayuv, ps_y, ps_uv) = (shader(1)?, shader(2)?, shader(3)?);
            let mut nv12 = Vec::with_capacity(ring);
            for _ in 0..ring {
                let t = texture(DXGI_FORMAT_NV12)?;
                let y = (ps_y.clone(), view(&t, DXGI_FORMAT_R8_UNORM)?, (w, h));
                let uv = (ps_uv.clone(), view(&t, DXGI_FORMAT_R8G8_UNORM)?, (w / 2, h / 2));
                nv12.push((t, [y, uv]));
            }
            let t = texture(DXGI_FORMAT_AYUV)?;
            let v = view(&t, DXGI_FORMAT_R8G8B8A8_UNORM)?;
            Ok(YuvConverter {
                device: device.clone(),
                context: context.clone(),
                mt: context.cast()?,
                vs: vs.unwrap(),
                fit,
                nv12,
                next: 0,
                ayuv: (t, [(ps_ayuv, v, (w, h))]),
                source: None,
            })
        }
    }

    /// `src` (BGRA8) in the next NV12 texture of the ring.
    pub fn nv12(&mut self, src: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        self.load(src)?;
        let (t, passes) = &self.nv12[self.next];
        self.run(passes);
        self.next = (self.next + 1) % self.nv12.len();
        Ok(t.clone())
    }

    /// `src` in the AYUV texture. There is one: the encoder must be done with it.
    pub fn ayuv(&mut self, src: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        self.load(src)?;
        self.run(&self.ayuv.1);
        Ok(self.ayuv.0.clone())
    }

    fn load(&mut self, src: &ID3D11Texture2D) -> Result<()> {
        let src = match &mut self.fit {
            Some(f) => f.convert(src)?,
            None => src.clone(),
        };
        let key = src.as_raw() as usize;
        if self.source.as_ref().map(|s| s.0) != Some(key) {
            let mut v = None;
            unsafe { self.device.CreateShaderResourceView(&src, None, Some(&mut v))? };
            self.source = Some((key, v.unwrap()));
        }
        Ok(())
    }

    fn run(&self, passes: &[Pass]) {
        let ctx = &self.context;
        unsafe {
            self.mt.Enter();
            ctx.ClearState();
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShaderResources(0, Some(&[self.source.as_ref().map(|s| s.1.clone())]));
            for (ps, target, (w, h)) in passes {
                ctx.PSSetShader(ps, None);
                ctx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
                ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: *w as f32, Height: *h as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
                ctx.Draw(3, 0);
            }
            ctx.ClearState();
            self.mt.Leave();
        }
    }
}

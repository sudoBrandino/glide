//! D3D11 device creation (video support + multithread protection) and the MF DXGI device manager.

use windows::core::{Interface, Result, PCSTR};
use windows::Win32::Foundation::{HMODULE, S_FALSE, S_OK};
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;

/// Compiles one entry point of HLSL source `src` (D3DCompile, d3dcompiler_47.dll: part of
/// Windows, so the build needs no shader compiler). `name` labels compile errors.
pub fn compile_hlsl(src: &str, name: &str, entry: &str, target: &str) -> Result<Vec<u8>> {
    unsafe {
        let name_c = format!("{name}\0");
        let entry_c = format!("{entry}\0");
        let target_c = format!("{target}\0");
        let mut code = None;
        let mut errors = None;
        let r = D3DCompile(
            src.as_ptr() as *const _,
            src.len(),
            PCSTR(name_c.as_ptr()),
            None,
            None,
            PCSTR(entry_c.as_ptr()),
            PCSTR(target_c.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        );
        if let Err(e) = r {
            let msg = errors
                .map(|b: ID3DBlob| {
                    String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()))
                        .into_owned()
                })
                .unwrap_or_default();
            return Err(windows::core::Error::new(e.code(), format!("shader {entry}: {msg}")));
        }
        let b: ID3DBlob = code.unwrap();
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
    pub adapter_name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub feature_level: u32,
}

/// Media Foundation for the calling thread: COM (MTA) on this thread unless it already chose an
/// apartment — an STA thread such as the viewer's UI thread (see `app::run`) stays STA — then
/// `MFStartup` once per process. Every thread that uses MF calls this (via `Gpu::new` or the
/// decoder/encoder constructors), so none relies on another thread having joined the MTA.
pub fn mf_startup() -> Result<()> {
    thread_local! {
        static COM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    COM.with(|c| {
        if !c.replace(true) {
            // S_FALSE (already MTA) and RPC_E_CHANGED_MODE (an STA thread) are both fine. No
            // CoUninitialize, on purpose: MF objects may outlive any scope here, and the
            // apartment ends with the thread. Likewise MFShutdown is never called.
            let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        }
    });
    static STARTED: std::sync::OnceLock<std::result::Result<(), windows::core::HRESULT>> = std::sync::OnceLock::new();
    STARTED
        .get_or_init(|| unsafe { MFStartup(0x0002_0070 /* MF_VERSION */, 0 /* MFSTARTUP_FULL */) }.map_err(|e| e.code()))
        .map_err(windows::core::Error::from)
}

impl Gpu {
    pub fn new() -> Result<Gpu> {
        mf_startup()?;
        unsafe {
            let mut device = None;
            let mut context = None;
            let mut fl = D3D_FEATURE_LEVEL::default();
            let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut fl),
                Some(&mut context),
            )?;
            let device: ID3D11Device = device.unwrap();
            let context: ID3D11DeviceContext = context.unwrap();
            // Decoder (MF) and our renderer share the immediate context.
            let mt: ID3D11Multithread = context.cast()?;
            let _ = mt.SetMultithreadProtected(true);

            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.unwrap();
            manager.ResetDevice(&device, token)?;

            let dxgi: IDXGIDevice = device.cast()?;
            let adapter = dxgi.GetAdapter()?;
            let desc = adapter.GetDesc()?;
            let n = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            Ok(Gpu {
                device,
                context,
                manager,
                adapter_name: String::from_utf16_lossy(&desc.Description[..n]),
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                feature_level: fl.0 as u32,
            })
        }
    }

    pub fn factory(&self) -> Result<IDXGIFactory2> {
        unsafe {
            let dxgi: IDXGIDevice = self.device.cast()?;
            let adapter = dxgi.GetAdapter()?;
            adapter.GetParent()
        }
    }

    /// Block until all GPU work submitted so far has completed. Return false on error or timeout.
    pub fn wait_idle(&self, query: &ID3D11Query) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        unsafe {
            self.context.End(query);
            // The generated GetData wrapper collapses S_OK and S_FALSE into Ok(()).
            let get_data = Interface::vtable(&self.context).GetData;
            let mut spins = 64;
            loop {
                match get_data(self.context.as_raw(), query.as_raw(), std::ptr::null_mut(), 0, 0) {
                    S_OK => return true,
                    S_FALSE => {}
                    _ => return false,
                }
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                if spins > 0 {
                    spins -= 1;
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
            }
        }
    }

    pub fn event_query(&self) -> Result<ID3D11Query> {
        unsafe {
            let mut q = None;
            self.device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut q))?;
            Ok(q.unwrap())
        }
    }
}

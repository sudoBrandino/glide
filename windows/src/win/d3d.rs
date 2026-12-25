//! D3D11 device creation (video support + multithread protection) and the MF DXGI device manager.

use std::ffi::c_void;
use windows::core::{s, w, Error, Interface, Result, HRESULT, PCSTR};
use windows::Win32::Foundation::{HMODULE, S_FALSE, S_OK};
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

/// D3D11 device and immediate context, with video and BGRA support, and the feature level it got.
/// `adapter` None is the default hardware one.
///
/// It loads d3d11.dll here instead of calling the `windows` crate's `D3D11CreateDevice`, which
/// would link every Glide.exe process to it, the elevated USB setup step included. As that starts,
/// d3d11.dll's own request for dxgi.dll, which looks in the exe's folder first, can come before
/// the exe's, which doesn't: about 1 start in 200 took a dxgi.dll planted there (#129,
/// tests/planted-dlls.ps1). Loaded this way, it takes what it needs from System32 too.
pub fn create_device(adapter: Option<&IDXGIAdapter>, levels: &[D3D_FEATURE_LEVEL]) -> Result<Device> {
    create(adapter, D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, levels)
}

/// The same without video support, for a PC without a graphics card: there Windows draws in software.
pub fn create_plain_device(adapter: &IDXGIAdapter, levels: &[D3D_FEATURE_LEVEL]) -> Result<Device> {
    create(Some(adapter), D3D_DRIVER_TYPE_UNKNOWN, D3D11_CREATE_DEVICE_FLAG(0), levels)
}

type Device = (ID3D11Device, ID3D11DeviceContext, D3D_FEATURE_LEVEL);

/// `create_device` of another `kind`, or without video support.
fn create(adapter: Option<&IDXGIAdapter>, kind: D3D_DRIVER_TYPE, video: D3D11_CREATE_DEVICE_FLAG, levels: &[D3D_FEATURE_LEVEL]) -> Result<Device> {
    type CreateDevice = unsafe extern "system" fn(
        *mut c_void,
        D3D_DRIVER_TYPE,
        HMODULE,
        D3D11_CREATE_DEVICE_FLAG,
        *const D3D_FEATURE_LEVEL,
        u32,
        u32,
        *mut Option<ID3D11Device>,
        *mut D3D_FEATURE_LEVEL,
        *mut Option<ID3D11DeviceContext>,
    ) -> HRESULT;
    let (mut device, mut context, mut level) = (None, None, D3D_FEATURE_LEVEL::default());
    // SAFETY: the type is D3D11CreateDevice's from d3d11.h, the pointers are valid for the call,
    // and the library is never unloaded.
    unsafe {
        let d3d11 = LoadLibraryExW(w!("d3d11.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let create = GetProcAddress(d3d11, s!("D3D11CreateDevice")).ok_or_else(Error::from_thread)?;
        let create: CreateDevice = std::mem::transmute(create);
        create(
            adapter.map_or(std::ptr::null_mut(), Interface::as_raw),
            if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { kind },
            HMODULE::default(),
            video | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            levels.as_ptr(),
            levels.len() as u32,
            D3D11_SDK_VERSION,
            &mut device,
            &mut level,
            &mut context,
        )
        .ok()?;
    }
    Ok((device.unwrap(), context.unwrap(), level))
}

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

/// The vendor of the adapters that Windows itself draws with, in software.
pub const MICROSOFT: u32 = 0x1414;

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    /// None: this driver has no video support, so the processor decodes.
    pub manager: Option<IMFDXGIDeviceManager>,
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
            // A driver without video support still draws, and where there is none (a server, a
            // basic virtual machine) Windows draws in software.
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let made = create_device(None, &levels).map(|d| (d, true));
            let plain = |kind| create(None, kind, D3D11_CREATE_DEVICE_FLAG(0), &levels).map(|d| (d, false));
            let ((device, context, fl), has_video) = made.or_else(|e| plain(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| plain(D3D_DRIVER_TYPE_WARP)).map_err(|_| e))?;
            // Decoder (MF) and our renderer share the immediate context.
            let mt: ID3D11Multithread = context.cast()?;
            let _ = mt.SetMultithreadProtected(true);

            let mut manager = None;
            if has_video {
                let mut token = 0u32;
                MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                if let Some(m) = &manager {
                    m.ResetDevice(&device, token)?;
                }
            }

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

    /// Windows draws in software: there is no graphics card, or its driver is just being replaced.
    pub fn is_software(&self) -> bool {
        self.vendor_id == MICROSOFT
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

#[cfg(test)]
mod tests {
    use super::*;

    // Without a GPU (CI) the adapter is Windows' software one, which has no video support.
    #[test]
    fn creates_a_device_on_the_first_adapter() {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.unwrap();
        let adapter: IDXGIAdapter = unsafe { factory.EnumAdapters1(0) }.unwrap().cast().unwrap();
        match create_device(Some(&adapter), &[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]) {
            Ok((device, _, level)) => assert_eq!(unsafe { device.GetFeatureLevel() }, level),
            Err(e) => assert_eq!(e.code(), DXGI_ERROR_UNSUPPORTED),
        }
    }
}

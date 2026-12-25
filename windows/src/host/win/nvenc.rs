//! NVIDIA's encoder (NVENC) for HEVC 4:4:4, which Media Foundation doesn't offer on NVIDIA cards.
//!
//! - `nvEncodeAPI64.dll` is part of NVIDIA's driver. It is loaded at run time from System32, so
//!   Glide neither ships nor links anything of NVIDIA's; without that driver `Nvenc::new` fails and
//!   the caller goes on without 4:4:4.
//! - The declarations below are the part of the interface used here (version 12.1: driver 531 of
//!   2023 or newer), written after `nvEncodeAPI.h`. Sizes and offsets are checked at compile time
//!   against that header's. Its license is at the end of this comment.
//! - Input: DXGI_FORMAT_AYUV textures of the capture device (`yuv`), so the color conversion is
//!   Glide's and not the encoder's.
//! - Synchronous: `encode` returns the finished access unit.
//! - The card's encoder sessions are limited, for all programs together. When none is left, that is
//!   `NoSharp::Busy`.
//!
//! nvEncodeAPI.h: The MIT License (MIT). Copyright (c) 2010-2023 NVIDIA CORPORATION & AFFILIATES. All
//! rights reserved.
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
//! associated documentation files (the "Software"), to deal in the Software without restriction,
//! including without limitation the rights to use, copy, modify, merge, publish, distribute,
//! sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all copies or
//! substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
//! NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES
//! OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
//! CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

use crate::host::sharp::NoSharp;
use std::ffi::{c_char, c_void, CStr};
use std::mem::{offset_of, size_of, zeroed};
use windows::core::{s, w, Interface, GUID};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

const API_VERSION: u32 = 12 | (1 << 24);

const fn ver(n: u32) -> u32 {
    API_VERSION | (n << 16) | (7 << 28)
}

const fn ver_ext(n: u32) -> u32 {
    ver(n) | (1 << 31)
}

const CODEC_HEVC: GUID = GUID::from_u128(0x790cdc88_4522_4d7b_9425_bda9975f7603);
const PROFILE_HEVC_MAIN: GUID = GUID::from_u128(0xb514c39a_b55b_40fa_878f_f1253b4dfdec);
const PROFILE_HEVC_FREXT: GUID = GUID::from_u128(0x51ec32b5_1b4c_453c_9cbd_b616bd621341);
/// P1 (fastest) to P7 (best).
const PRESETS: [GUID; 7] = [
    GUID::from_u128(0xfc0a8d3e_45f8_4cf8_80c7_298871590ebf),
    GUID::from_u128(0xf581cfb8_88d6_4381_93f0_df13f9c27dab),
    GUID::from_u128(0x36850110_3a07_441f_94d5_3670631f91f6),
    GUID::from_u128(0x90a7b826_df06_4862_b9d2_cd6d73a08681),
    GUID::from_u128(0x21c6e6b4_297a_4cba_998f_b6cbde72ade3),
    GUID::from_u128(0x8e75c279_6299_4ab6_8302_0b215a335cf5),
    GUID::from_u128(0x84848c12_6f71_4c13_931b_53e283f57974),
];

const CAPS_WIDTH_MAX: u32 = 16;
const CAPS_HEIGHT_MAX: u32 = 17;
const CAPS_YUV444: u32 = 33;

const TUNING_LOW_LATENCY: u32 = 2;
const TUNING_ULTRA_LOW_LATENCY: u32 = 3;
const RC_CONSTQP: u32 = 0;
const RC_CBR: u32 = 2;
const FORMAT_NV12: u32 = 1;
const FORMAT_AYUV: u32 = 0x0400_0000;
const PIC_STRUCT_FRAME: u32 = 1;
const PIC_FORCE_IDR: u32 = 2;
const PIC_OUTPUT_SPSPPS: u32 = 4;
const PIC_EOS: u32 = 8;
const INFINITE_GOP: u32 = u32::MAX;

type Handle = *mut c_void;
type Status = i32;

#[repr(C)]
struct CapsParam {
    version: u32,
    query: u32,
    reserved: [u32; 62],
}

#[repr(C)]
struct OpenParams {
    version: u32,
    device_type: u32,
    device: *mut c_void,
    reserved: *mut c_void,
    api_version: u32,
    reserved1: [u32; 253],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Qp {
    inter_p: u32,
    inter_b: u32,
    intra: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RcParams {
    version: u32,
    mode: u32,
    const_qp: Qp,
    average_bps: u32,
    max_bps: u32,
    vbv_size: u32,
    vbv_initial: u32,
    /// Bit 0 min QP, 1 max QP, 2 initial QP, 3 spatial AQ.
    flags: u32,
    min_qp: Qp,
    max_qp: Qp,
    initial_qp: Qp,
    rest: [u32; 13],
}

/// `NV_ENC_CONFIG_HEVC` up to its VUI, in the space of the codec union.
#[repr(C)]
#[derive(Clone, Copy)]
struct HevcConfig {
    level: u32,
    tier: u32,
    min_cu: u32,
    max_cu: u32,
    flags: u32,
    idr_period: u32,
    intra_refresh_period: u32,
    intra_refresh_count: u32,
    max_refs: u32,
    ltr_frames: u32,
    vps_id: u32,
    sps_id: u32,
    pps_id: u32,
    slice_mode: u32,
    slice_mode_data: u32,
    max_temporal_layers_minus1: u32,
    vui: Vui,
    rest: [u32; 404],
}

/// `flags` of `HevcConfig`.
const HEVC_REPEAT_SPSPPS: u32 = 1 << 7;
const HEVC_CHROMA_SHIFT: u32 = 9;

#[repr(C)]
#[derive(Clone, Copy)]
struct Vui {
    overscan_info_present: u32,
    overscan_info: u32,
    video_signal_type_present: u32,
    video_format: u32,
    full_range: u32,
    colour_description_present: u32,
    primaries: u32,
    transfer: u32,
    matrix: u32,
    rest: [u32; 19],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Config {
    version: u32,
    profile: GUID,
    gop_length: u32,
    frame_interval_p: i32,
    monochrome: u32,
    frame_field_mode: u32,
    mv_precision: u32,
    rc: RcParams,
    hevc: HevcConfig,
    reserved: [u32; 278],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
struct PresetConfig {
    version: u32,
    config: Config,
    reserved1: [u32; 255],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
struct InitParams {
    version: u32,
    codec: GUID,
    preset: GUID,
    width: u32,
    height: u32,
    dar_width: u32,
    dar_height: u32,
    fps_num: u32,
    fps_den: u32,
    asynchronous: u32,
    picture_type_decision: u32,
    flags: u32,
    private_size: u32,
    private: *mut c_void,
    config: *mut Config,
    max_width: u32,
    max_height: u32,
    me_hints: [u32; 8],
    tuning: u32,
    buffer_format: u32,
    state_buffers: u32,
    stats_level: u32,
    reserved: [u32; 285],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
struct ReconfigureParams {
    version: u32,
    init: InitParams,
    /// Bit 0 reset the encoder, 1 force an IDR.
    flags: u32,
}

#[repr(C)]
struct BitstreamBuffer {
    version: u32,
    size: u32,
    heap: u32,
    reserved: u32,
    buffer: *mut c_void,
    data: *mut c_void,
    reserved1: [u32; 58],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
struct RegisterResource {
    version: u32,
    kind: u32,
    width: u32,
    height: u32,
    pitch: u32,
    subresource: u32,
    resource: *mut c_void,
    registered: *mut c_void,
    format: u32,
    usage: u32,
    fence: *mut c_void,
    chroma_offset: [u32; 2],
    reserved1: [u32; 245],
    reserved2: [*mut c_void; 61],
}

#[repr(C)]
struct MapResource {
    version: u32,
    subresource: u32,
    resource: *mut c_void,
    registered: *mut c_void,
    mapped: *mut c_void,
    format: u32,
    reserved1: [u32; 251],
    reserved2: [*mut c_void; 63],
}

#[repr(C)]
struct PicParams {
    version: u32,
    width: u32,
    height: u32,
    pitch: u32,
    flags: u32,
    frame_idx: u32,
    timestamp: u64,
    duration: u64,
    input: *mut c_void,
    output: *mut c_void,
    event: *mut c_void,
    format: u32,
    structure: u32,
    kind: u32,
    codec: [u64; 194],
    rest: [u64; 216],
}

#[repr(C)]
struct LockBitstream {
    version: u32,
    flags: u32,
    output: *mut c_void,
    slice_offsets: *mut u32,
    frame_idx: u32,
    status: u32,
    slices: u32,
    size: u32,
    timestamp: u64,
    duration: u64,
    data: *mut c_void,
    kind: u32,
    structure: u32,
    average_qp: u32,
    rest: [u32; 369],
}

/// `NV_ENCODE_API_FUNCTION_LIST`: the functions by position.
#[repr(C)]
#[derive(Clone, Copy)]
struct FunctionList {
    version: u32,
    reserved: u32,
    f: [*const c_void; 318],
}

mod at {
    //! Positions in `FunctionList::f`.
    pub const GET_CAPS: usize = 7;
    pub const INITIALIZE: usize = 11;
    pub const CREATE_BITSTREAM: usize = 14;
    pub const DESTROY_BITSTREAM: usize = 15;
    pub const ENCODE: usize = 16;
    pub const LOCK_BITSTREAM: usize = 17;
    pub const UNLOCK_BITSTREAM: usize = 18;
    pub const MAP: usize = 25;
    pub const UNMAP: usize = 26;
    pub const DESTROY: usize = 27;
    pub const OPEN: usize = 29;
    pub const REGISTER: usize = 30;
    pub const UNREGISTER: usize = 31;
    pub const RECONFIGURE: usize = 32;
    pub const LAST_ERROR: usize = 37;
    pub const PRESET_CONFIG: usize = 39;
}

// The layout, as a C compiler gives it for nvEncodeAPI.h 12.1 on x64.
const _: () = {
    assert!(size_of::<CapsParam>() == 256);
    assert!(size_of::<OpenParams>() == 1552 && offset_of!(OpenParams, api_version) == 24);
    assert!(size_of::<RcParams>() == 128 && offset_of!(RcParams, average_bps) == 20 && offset_of!(RcParams, min_qp) == 40);
    assert!(offset_of!(HevcConfig, idr_period) == 20 && offset_of!(HevcConfig, slice_mode) == 52 && offset_of!(HevcConfig, vui) == 64);
    assert!(size_of::<Vui>() == 112);
    assert!(size_of::<Config>() == 3584 && offset_of!(Config, rc) == 40 && offset_of!(Config, hevc) == 168 && size_of::<HevcConfig>() == 1792);
    assert!(size_of::<PresetConfig>() == 5128 && offset_of!(PresetConfig, config) == 8);
    assert!(size_of::<InitParams>() == 1808 && offset_of!(InitParams, width) == 36 && offset_of!(InitParams, picture_type_decision) == 64);
    assert!(offset_of!(InitParams, config) == 88 && offset_of!(InitParams, max_width) == 96 && offset_of!(InitParams, tuning) == 136);
    assert!(size_of::<ReconfigureParams>() == 1824);
    assert!(size_of::<BitstreamBuffer>() == 776 && offset_of!(BitstreamBuffer, buffer) == 16);
    assert!(size_of::<RegisterResource>() == 1536 && offset_of!(RegisterResource, resource) == 24 && offset_of!(RegisterResource, format) == 40);
    assert!(size_of::<MapResource>() == 1544 && offset_of!(MapResource, mapped) == 24 && offset_of!(MapResource, format) == 32);
    assert!(size_of::<PicParams>() == 3360 && offset_of!(PicParams, input) == 40 && offset_of!(PicParams, format) == 64);
    assert!(offset_of!(PicParams, codec) == 80);
    assert!(size_of::<LockBitstream>() == 1552 && offset_of!(LockBitstream, size) == 36 && offset_of!(LockBitstream, data) == 56);
    assert!(offset_of!(LockBitstream, average_qp) == 72);
    assert!(size_of::<FunctionList>() == 2552);
};

/// Calls function `$at` of the list with the given argument types.
macro_rules! call {
    ($api:expr, $at:expr, ($($t:ty),*), $($a:expr),*) => {{
        let f: unsafe extern "system" fn($($t),*) -> Status = std::mem::transmute($api.0.f[$at]);
        f($($a),*)
    }};
}

#[derive(Clone, Copy)]
struct Api(FunctionList);
// Function pointers of a library that is never unloaded.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

/// A fresh function list. The library remembers the version of the last one made in the process, and
/// refuses to open a session of any other: Windows' own NVIDIA encoder (`encoder`) makes one too, of
/// an older version. So this is called right before each open.
fn api() -> Result<Api, NoSharp> {
    static DLL: std::sync::OnceLock<Result<usize, String>> = std::sync::OnceLock::new();
    let dll = DLL.get_or_init(|| unsafe {
        let dll = LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|_| "no NVIDIA driver with an encoder".to_string())?;
        let find = GetProcAddress(dll, s!("NvEncodeAPIGetMaxSupportedVersion")).ok_or("NVIDIA's encoder library lacks a function")?;
        let version: unsafe extern "system" fn(*mut u32) -> Status = std::mem::transmute(find);
        let mut newest = 0u32;
        // Major version in the upper bits, minor in the lowest four.
        if version(&mut newest) != 0 || newest < (12 << 4 | 1) {
            return Err(format!("NVIDIA's driver is too old for this (encoder interface {}.{}, 12.1 needed)", newest >> 4, newest & 15));
        }
        Ok(dll.0 as usize)
    });
    let dll = windows::Win32::Foundation::HMODULE(dll.clone().map_err(NoSharp::Failed)? as *mut c_void);
    let lacks = || NoSharp::Failed("NVIDIA's encoder library lacks a function".into());
    unsafe {
        let find = GetProcAddress(dll, s!("NvEncodeAPICreateInstance")).ok_or_else(lacks)?;
        let create: unsafe extern "system" fn(*mut FunctionList) -> Status = std::mem::transmute(find);
        let mut list: FunctionList = zeroed();
        list.version = ver(2);
        let r = create(&mut list);
        if r != 0 {
            return Err(error(r, "NVIDIA's encoder library doesn't start"));
        }
        let used = [
            at::GET_CAPS, at::INITIALIZE, at::CREATE_BITSTREAM, at::DESTROY_BITSTREAM, at::ENCODE, at::LOCK_BITSTREAM, at::UNLOCK_BITSTREAM, at::MAP,
            at::UNMAP, at::DESTROY, at::OPEN, at::REGISTER, at::UNREGISTER, at::RECONFIGURE, at::LAST_ERROR, at::PRESET_CONFIG,
        ];
        if used.iter().any(|&i| list.f[i].is_null()) {
            return Err(lacks());
        }
        Ok(Api(list))
    }
}

/// Opens a session on `device`. Another thread can make a function list of another version in
/// between: then again.
fn open(device: &ID3D11Device) -> Result<Session, NoSharp> {
    const INVALID_VERSION: Status = 15;
    let mut tries = 0;
    loop {
        let api = api()?;
        let mut p: OpenParams = unsafe { zeroed() };
        p.version = ver(1);
        p.device = device.as_raw();
        p.api_version = API_VERSION;
        let mut h: Handle = std::ptr::null_mut();
        let r = unsafe { call!(api, at::OPEN, (*mut OpenParams, *mut Handle), &mut p, &mut h) };
        // The interface asks for the handle of a failed open to be destroyed as well.
        let session = (!h.is_null()).then_some(Session { api, h });
        match session {
            Some(s) if r == 0 => return Ok(s),
            _ => {}
        }
        tries += 1;
        if r != INVALID_VERSION || tries == 5 {
            return Err(error(r, "no session"));
        }
    }
}

const OUT_OF_MEMORY: Status = 10;

/// What the interface answers when the card has no session left, too.
fn error(r: Status, what: &str) -> NoSharp {
    let text = format!("{what}: {}", status(r));
    if r == OUT_OF_MEMORY { NoSharp::Busy(text) } else { NoSharp::Failed(text) }
}

/// Whether the card of `device` encodes HEVC 4:4:4. Opens a session for a moment.
pub fn available(device: &ID3D11Device) -> Result<bool, NoSharp> {
    Ok(open(device)?.cap(CAPS_YUV444) != 0)
}

fn status(r: Status) -> String {
    let name = match r {
        1 => "no encode device",
        2 => "unsupported device",
        3 => "invalid encoder device",
        4 => "invalid device",
        5 => "device lost",
        8 => "invalid parameter",
        9 => "invalid call",
        OUT_OF_MEMORY => "out of memory, or too many encoder sessions",
        11 => "not initialized",
        12 => "unsupported parameter",
        15 => "version not supported by the driver",
        18 => "encoder busy",
        20 => "generic error",
        22 => "not implemented",
        23 => "resource registration failed",
        _ => return format!("NVENC error {r}"),
    };
    format!("NVENC: {name}")
}

/// What to encode with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// AYUV textures in and 4:4:4 out; else NV12 and 4:2:0.
    pub chroma444: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub rate: Rate,
    /// 1 (fastest) to 7 (best).
    pub preset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rate {
    /// Single pictures, each on its own, at this quantizer (0 to 51, lower is better).
    Quantizer(u32),
    /// A stream: one keyframe, then only what changes, at this many kbps.
    Stream(u32),
}

/// One encoder session of the card. Consumer cards have a limited number, all programs together.
struct Session {
    api: Api,
    h: Handle,
}

impl Session {
    fn check(&self, r: Status, what: &str) -> Result<(), NoSharp> {
        if r == 0 {
            return Ok(());
        }
        let detail = unsafe {
            let f: unsafe extern "system" fn(Handle) -> *const c_char = std::mem::transmute(self.api.0.f[at::LAST_ERROR]);
            let p = f(self.h);
            if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().trim().to_string() }
        };
        Err(error(r, &if detail.is_empty() { what.to_string() } else { format!("{what} ({detail})") }))
    }

    fn cap(&self, query: u32) -> i32 {
        let mut p = CapsParam { version: ver(1), query, reserved: [0; 62] };
        let mut v = 0i32;
        let r = unsafe { call!(self.api, at::GET_CAPS, (Handle, GUID, *mut CapsParam, *mut i32), self.h, CODEC_HEVC, &mut p, &mut v) };
        if r == 0 { v } else { 0 }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe { call!(self.api, at::DESTROY, (Handle), self.h) };
    }
}

/// An HEVC 4:4:4 8-bit encoder for AYUV textures of one D3D11 device.
pub struct Nvenc {
    s: Session,
    config: Box<Config>,
    settings: Settings,
    bitstream: *mut c_void,
    /// Textures registered so far. Few: the converter's ring.
    registered: Vec<(ID3D11Texture2D, *mut c_void)>,
    frame: u32,
    /// The quantizer the last picture got.
    pub last_qp: u32,
    _device: ID3D11Device,
}

// Used from the session's video thread only.
unsafe impl Send for Nvenc {}

impl Nvenc {
    pub fn new(device: &ID3D11Device, settings: Settings) -> Result<Nvenc, NoSharp> {
        let s = open(device)?;
        let h = s.h;
        unsafe {
            if settings.chroma444 && s.cap(CAPS_YUV444) == 0 {
                return Err(NoSharp::Failed("this NVIDIA card can't encode HEVC 4:4:4".into()));
            }
            let (mw, mh) = (s.cap(CAPS_WIDTH_MAX) as u32, s.cap(CAPS_HEIGHT_MAX) as u32);
            if settings.width > mw || settings.height > mh {
                return Err(NoSharp::Failed(format!("{}x{} is more than the card encodes ({mw}x{mh})", settings.width, settings.height)));
            }
            let preset = PRESETS[settings.preset.clamp(1, 7) - 1];
            let mut pc: Box<PresetConfig> = Box::new(zeroed());
            pc.version = ver_ext(4);
            pc.config.version = ver_ext(8);
            let r = call!(s.api, at::PRESET_CONFIG, (Handle, GUID, GUID, u32, *mut PresetConfig), h, CODEC_HEVC, preset, tuning(settings.rate), &mut *pc);
            s.check(r, "preset")?;
            let mut config = Box::new(pc.config);
            config.version = ver_ext(8);
            config.profile = if settings.chroma444 { PROFILE_HEVC_FREXT } else { PROFILE_HEVC_MAIN };
            config.frame_interval_p = 1;
            // Keyframes on demand only.
            config.gop_length = INFINITE_GOP;
            config.hevc.idr_period = INFINITE_GOP;
            config.hevc.flags = config.hevc.flags & !(3 << HEVC_CHROMA_SHIFT) | (if settings.chroma444 { 3 } else { 1 } << HEVC_CHROMA_SHIFT) | HEVC_REPEAT_SPSPPS;
            // BT.709, limited range: VideoConfig color 0.
            let vui = &mut config.hevc.vui;
            vui.video_signal_type_present = 1;
            vui.video_format = 5; // unspecified
            vui.full_range = 0;
            vui.colour_description_present = 1;
            (vui.primaries, vui.transfer, vui.matrix) = (1, 1, 1);
            set_rate(&mut config.rc, &settings);
            let mut e = Nvenc { s, config, settings, bitstream: std::ptr::null_mut(), registered: Vec::new(), frame: 0, last_qp: 0, _device: device.clone() };
            let mut init = e.init_params();
            let r = call!(e.s.api, at::INITIALIZE, (Handle, *mut InitParams), h, &mut *init);
            e.s.check(r, "initialize")?;
            let mut b: BitstreamBuffer = zeroed();
            b.version = ver(1);
            let r = call!(e.s.api, at::CREATE_BITSTREAM, (Handle, *mut BitstreamBuffer), h, &mut b);
            e.s.check(r, "output buffer")?;
            e.bitstream = b.buffer;
            Ok(e)
        }
    }

    fn init_params(&mut self) -> Box<InitParams> {
        let s = self.settings;
        let mut p: Box<InitParams> = Box::new(unsafe { zeroed() });
        p.version = ver_ext(6);
        p.codec = CODEC_HEVC;
        p.preset = PRESETS[s.preset.clamp(1, 7) - 1];
        (p.width, p.height) = (s.width, s.height);
        (p.dar_width, p.dar_height) = (s.width, s.height);
        (p.fps_num, p.fps_den) = (s.fps.max(1), 1);
        p.picture_type_decision = 1;
        p.config = &mut *self.config;
        p.tuning = tuning(s.rate);
        p
    }

    /// Changes quantizer or bitrate (of the same kind) between pictures, without a keyframe.
    pub fn set_rate(&mut self, rate: Rate) -> Result<(), NoSharp> {
        if rate == self.settings.rate {
            return Ok(());
        }
        let before = (self.settings, self.config.rc);
        self.settings.rate = rate;
        set_rate(&mut self.config.rc, &self.settings);
        let r = unsafe {
            let p = ReconfigureParams { version: ver_ext(1), init: *self.init_params(), flags: 0 };
            let mut p = Box::new(p);
            call!(self.s.api, at::RECONFIGURE, (Handle, *mut ReconfigureParams), self.s.h, &mut *p)
        };
        self.s.check(r, "new rate").inspect_err(|_| (self.settings, self.config.rc) = before)
    }

    fn registration(&mut self, tex: &ID3D11Texture2D) -> Result<*mut c_void, NoSharp> {
        if let Some((_, r)) = self.registered.iter().find(|(t, _)| t == tex) {
            return Ok(*r);
        }
        unsafe {
            let mut p: RegisterResource = zeroed();
            p.version = ver(4);
            (p.width, p.height) = (self.settings.width, self.settings.height);
            p.resource = tex.as_raw();
            p.format = if self.settings.chroma444 { FORMAT_AYUV } else { FORMAT_NV12 };
            let r = call!(self.s.api, at::REGISTER, (Handle, *mut RegisterResource), self.s.h, &mut p);
            self.s.check(r, "input texture")?;
            self.registered.push((tex.clone(), p.registered));
            Ok(p.registered)
        }
    }

    /// Encodes `tex` (AYUV, of the configured size) and waits for it. `idr`: a picture that stands
    /// on its own, with the parameter sets in front.
    pub fn encode(&mut self, tex: &ID3D11Texture2D, idr: bool) -> Result<Vec<u8>, NoSharp> {
        let registered = self.registration(tex)?;
        let (api, h) = (self.s.api, self.s.h);
        unsafe {
            let mut m: MapResource = zeroed();
            m.version = ver(4);
            m.registered = registered;
            let r = call!(api, at::MAP, (Handle, *mut MapResource), h, &mut m);
            self.s.check(r, "map input")?;
            let mapped = m.mapped;
            let out = self.encode_mapped(mapped, m.format, idr);
            let r = call!(api, at::UNMAP, (Handle, *mut c_void), h, mapped);
            let out = out?;
            self.s.check(r, "unmap input")?;
            Ok(out)
        }
    }

    unsafe fn encode_mapped(&mut self, input: *mut c_void, format: u32, idr: bool) -> Result<Vec<u8>, NoSharp> {
        let (api, h) = (self.s.api, self.s.h);
        let mut p: Box<PicParams> = Box::new(zeroed());
        p.version = ver_ext(6);
        (p.width, p.height) = (self.settings.width, self.settings.height);
        p.flags = if idr { PIC_FORCE_IDR | PIC_OUTPUT_SPSPPS } else { 0 };
        p.frame_idx = self.frame;
        p.timestamp = u64::from(self.frame);
        p.input = input;
        p.output = self.bitstream;
        p.format = format;
        p.structure = PIC_STRUCT_FRAME;
        self.frame = self.frame.wrapping_add(1);
        let r = call!(api, at::ENCODE, (Handle, *mut PicParams), h, &mut *p);
        self.s.check(r, "encode")?;
        let mut l: Box<LockBitstream> = Box::new(zeroed());
        l.version = ver_ext(1);
        l.output = self.bitstream;
        let r = call!(api, at::LOCK_BITSTREAM, (Handle, *mut LockBitstream), h, &mut *l);
        self.s.check(r, "read output")?;
        self.last_qp = l.average_qp;
        let data = if l.data.is_null() || l.size == 0 { Vec::new() } else { std::slice::from_raw_parts(l.data.cast::<u8>(), l.size as usize).to_vec() };
        let r = call!(api, at::UNLOCK_BITSTREAM, (Handle, *mut c_void), h, self.bitstream);
        self.s.check(r, "release output")?;
        if data.is_empty() {
            return Err(NoSharp::Failed("the encoder gave no picture".into()));
        }
        Ok(data)
    }
}

impl Drop for Nvenc {
    fn drop(&mut self) {
        let (api, h) = (self.s.api, self.s.h);
        unsafe {
            if !self.bitstream.is_null() {
                // Ends the stream, as the interface asks for before the session is destroyed.
                let mut p: Box<PicParams> = Box::new(zeroed());
                p.version = ver_ext(6);
                p.flags = PIC_EOS;
                call!(api, at::ENCODE, (Handle, *mut PicParams), h, &mut *p);
                call!(api, at::DESTROY_BITSTREAM, (Handle, *mut c_void), h, self.bitstream);
            }
            for (_, r) in self.registered.drain(..) {
                call!(api, at::UNREGISTER, (Handle, *mut c_void), h, r);
            }
        }
        // `s` is dropped after this: the session goes last.
    }
}

fn tuning(rate: Rate) -> u32 {
    match rate {
        Rate::Quantizer(_) => TUNING_LOW_LATENCY,
        Rate::Stream(_) => TUNING_ULTRA_LOW_LATENCY,
    }
}

fn set_rate(rc: &mut RcParams, s: &Settings) {
    match s.rate {
        Rate::Quantizer(q) => {
            rc.mode = RC_CONSTQP;
            rc.const_qp = Qp { inter_p: q, inter_b: q, intra: q };
            (rc.average_bps, rc.max_bps, rc.vbv_size, rc.vbv_initial) = (0, 0, 0, 0);
        }
        Rate::Stream(kbps) => {
            rc.mode = RC_CBR;
            let bps = kbps.saturating_mul(1000);
            (rc.average_bps, rc.max_bps) = (bps, bps);
            // Two frames' worth: a keyframe may be larger than the rest, not by much.
            rc.vbv_size = bps / s.fps.max(1) * 2;
            rc.vbv_initial = rc.vbv_size;
        }
    }
}

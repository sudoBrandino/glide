//! `Glide.exe`: the Glide app, its viewer sessions and its host agent (see `glide::dispatch`).
//!
//! A GUI-subsystem program: no console window, ever. Run from a terminal it attaches to the
//! terminal's console, so the printing flags still print (`glide::win::console`).
#![cfg_attr(windows, windows_subsystem = "windows")]

/// Tells Windows to load the libraries this exe is linked to from System32 only, never from its own
/// folder, which in a per-user install any program of the user's can write to: one planted there
/// would otherwise run with administrator rights in the USB setup step (#129). It is the
/// load configuration link.exe writes for `/DEPENDENTLOADFLAG:0x800` (build.rs, MSVC); MinGW's
/// linker has no such option but uses this symbol. CI plants libraries and checks both.
#[cfg(all(windows, target_env = "gnu"))]
#[used]
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static _load_config_used: windows::Win32::System::Diagnostics::Debug::IMAGE_LOAD_CONFIG_DIRECTORY64 = {
    use windows::Win32::System::{Diagnostics::Debug::IMAGE_LOAD_CONFIG_DIRECTORY64, LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32};
    // SAFETY: plain integers; zero means "not set" for each of them.
    let mut c: IMAGE_LOAD_CONFIG_DIRECTORY64 = unsafe { std::mem::zeroed() };
    c.Size = std::mem::size_of::<IMAGE_LOAD_CONFIG_DIRECTORY64>() as u32;
    c.DependentLoadFlags = LOAD_LIBRARY_SEARCH_SYSTEM32.0 as u16;
    c
};

fn main() -> std::process::ExitCode {
    glide::dispatch::main(std::env::args().skip(1).collect())
}

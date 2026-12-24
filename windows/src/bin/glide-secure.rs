//! `glide-secure.exe`: the services for administrator prompts and the lock screen
//! (docs/design/SECURE_DESKTOP.md). In no release yet: it is only built with `secure-screens`.
#![cfg_attr(windows, windows_subsystem = "windows")]

glide::system32_imports!();

/// The person's password for this PC passes through here.
#[cfg(windows)]
#[global_allocator]
static MEMORY: glide::secure::wipe::Wiping<std::alloc::System> = glide::secure::wipe::Wiping(std::alloc::System);

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    glide::secure::win::main()
}

#[cfg(not(windows))]
fn main() {}

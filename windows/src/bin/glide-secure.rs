//! `glide-secure.exe`: the services for administrator prompts and the lock screen
//! (docs/design/SECURE_DESKTOP.md). In no release yet: it is only built with `secure-screens`.
#![cfg_attr(windows, windows_subsystem = "windows")]

glide::system32_imports!();

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    glide::secure::win::main()
}

#[cfg(not(windows))]
fn main() {}

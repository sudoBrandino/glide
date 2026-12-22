//! `glide-client.exe`: forwards to `Glide.exe` (see `glide::forwarder`), so 0.7 shortcuts,
//! sign-in entries and scripts keep working.
#![cfg_attr(windows, windows_subsystem = "windows")]

glide::system32_imports!();

fn main() -> std::process::ExitCode {
    glide::forwarder::main(glide::app_args::Legacy::Client)
}

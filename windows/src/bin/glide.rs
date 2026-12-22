//! `Glide.exe`: the Glide app, its viewer sessions and its host agent (see `glide::dispatch`).
//!
//! A GUI-subsystem program: no console window, ever. Run from a terminal it attaches to the
//! terminal's console, so the printing flags still print (`glide::win::console`).
#![cfg_attr(windows, windows_subsystem = "windows")]

glide::system32_imports!();

fn main() -> std::process::ExitCode {
    glide::dispatch::main(std::env::args().skip(1).collect())
}

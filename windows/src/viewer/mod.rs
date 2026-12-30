//! The viewer's parts that are the same on every platform.

pub mod copied;
mod cursor;
mod elsewhere;
pub mod host_app;
pub mod host_screen;
#[cfg(target_os = "linux")]
pub mod joysticks;
pub mod microphone;
pub mod pads;
pub mod panes;
pub mod pointer;
pub mod power;
mod recovery;
pub mod session;
pub mod typing;

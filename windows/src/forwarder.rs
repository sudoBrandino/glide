//! `glide-client.exe` and `glide-host.exe` after the merge into `Glide.exe`: tiny forwarders, so
//! old Start menu entries, Startup shortcuts, Run values and scripts keep working
//! (docs/design/ONE_APP.md §4). They run `Glide.exe` from their own folder with the equivalent
//! command line (`app_args::forward`): a plain launch opens the app and returns at once; a
//! command-line use (`--paired`, `--identity`, a host address, `--bench` …) waits for Glide.exe
//! and passes its output and exit code through.

use crate::app_args::{self, Legacy};
use std::process::{Command, ExitCode, Stdio};

pub fn main(exe: Legacy) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let f = app_args::forward(exe, &args);
    // A command-line use prints: attach to the terminal first, so Glide.exe (our child) finds
    // the same console.
    #[cfg(windows)]
    if f.wait {
        crate::win::console::attach_parent();
    }
    let glide = match std::env::current_exe() {
        Ok(p) => p.with_file_name(if cfg!(windows) { "Glide.exe" } else { "Glide" }),
        Err(e) => {
            eprintln!("can't find Glide.exe: {e}");
            return ExitCode::from(1);
        }
    };
    let mut cmd = Command::new(&glide);
    cmd.args(&f.args);
    if let Some(dir) = glide.parent() {
        cmd.current_dir(dir);
    }
    if !f.wait {
        // The app outlives us: not our console, not our handles.
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        crate::win::console::no_parent_console(&mut cmd);
        return match cmd.spawn() {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("can't start {}: {e}", glide.display());
                ExitCode::from(1)
            }
        };
    }
    match cmd.status() {
        Ok(s) => ExitCode::from(s.code().unwrap_or(1).clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("can't start {}: {e}", glide.display());
            ExitCode::from(1)
        }
    }
}

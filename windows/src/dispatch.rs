//! `Glide.exe`'s `main`: picks the role (`app_args::role`) and runs it.

use crate::app_args::{self, Role};
use std::process::ExitCode;

/// What Windows would ask about in a window of its own and wait for ("There is no disk in the drive", a
/// started program with a missing library) is an error that the caller gets instead: nobody may be
/// there to click it away, and while files are looked through it would come for every empty card reader.
/// Programs started from this one take it over. A crash is reported as before.
#[cfg(windows)]
fn no_questions_from_windows() {
    use windows::Win32::System::Diagnostics::Debug::{GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, THREAD_ERROR_MODE};
    // SAFETY: no pointers, and no other thread runs yet.
    unsafe {
        SetErrorMode(THREAD_ERROR_MODE(GetErrorMode()) | SEM_FAILCRITICALERRORS);
    }
}

pub fn main(argv: Vec<String>) -> ExitCode {
    #[cfg(windows)]
    no_questions_from_windows();
    let role = app_args::role(&argv);
    #[cfg(windows)]
    {
        // The elevated USB sharing step (one UAC prompt), before anything else.
        if let Ok(Role::UsbSetup(a)) = &role {
            return ExitCode::from(crate::win::usb_setup::setup_main(a) as u8);
        }
        // Started from a terminal: print there (no console window of our own, ever).
        crate::win::console::attach_parent();
    }
    match role {
        Err(e) => {
            eprintln!("Glide: {e}\n\n{}", app_args::USAGE);
            ExitCode::from(2)
        }
        Ok(Role::Help) => {
            println!("{}", app_args::USAGE);
            ExitCode::SUCCESS
        }
        Ok(Role::Version) => {
            println!("{}", crate::version::banner());
            ExitCode::SUCCESS
        }
        Ok(Role::CheckUpdateList(path)) => crate::update::list::check_file(path.as_deref()),
        Ok(Role::Licenses) => {
            crate::licenses::print();
            ExitCode::SUCCESS
        }
        Ok(Role::Session(a) | Role::Viewer(a)) => crate::viewer_main::main(a),
        Ok(Role::HostAgent(a)) => crate::host_main::main(a),
        Ok(Role::PrivacyGuard) => {
            crate::host::privacy::guard_main(crate::host::lock_now, crate::host::locked_now, crate::host::lock_screen_now, crate::host::uncover_now);
            ExitCode::SUCCESS
        }
        #[cfg(target_os = "linux")]
        Ok(Role::HostCommand(a)) => crate::linux::host_command::main(&a),
        #[cfg(target_os = "linux")]
        Ok(Role::ConnectNearby(mut a)) => match crate::linux::nearby::choose() {
            Ok(address) => {
                a.push(address);
                crate::viewer_main::main(a)
            }
            Err(code) => code,
        },
        #[cfg(target_os = "linux")]
        Ok(Role::Update) => {
            println!("{}", crate::update::words::LINUX);
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        Ok(Role::Sessions) => crate::win::glide_app::query_sessions(),
        #[cfg(windows)]
        Ok(Role::FinishUpdate) => crate::win::update::finish(),
        #[cfg(windows)]
        Ok(Role::App(l)) => crate::win::glide_app::main(l),
        #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
        Ok(Role::App(l)) => crate::linux::app::main(l),
        #[cfg(not(windows))]
        #[allow(unreachable_patterns)] // the app, where it has a window
        Ok(Role::App(_) | Role::Sessions | Role::UsbSetup(_)) => {
            eprintln!("Glide has no window with your computers on this system yet.\n\n{}", app_args::USAGE);
            ExitCode::from(1)
        }
        #[cfg(windows)]
        Ok(Role::UsbSetup(_)) => unreachable!("handled above"),
    }
}

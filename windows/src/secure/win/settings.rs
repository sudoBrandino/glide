//! What Glide's settings show and do about administrator prompts and the lock screen. It needs no special rights: the
//! broker answers for the account that asks, and *Remove* is all that this account can change.

use super::window::{ALLOWED, BROKER_RUNS, BUSY, NOT_ALLOWED, SERVICE_RUNS};
use super::{agent, files, scm, wts, Result, BROKER, SERVICE};
use crate::secure::broker::Key;
use crate::secure::pipe_a::{Answer, Ask, VERSION};
use crate::secure::settings::{End, State};
use std::path::PathBuf;

/// Takes a moment: not for a thread that draws.
pub fn state() -> Result<State> {
    if crate::win::packaged::is_packaged() {
        return Ok(State::Store);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if !crate::win::glide_app::msi_installed(&exe) {
        if crate::win::glide_app::switch::can_guide(&exe) {
            if !wts::policy().allows() {
                return Ok(State::Policy);
            }
            // An unreadable firewall must not suppress the warning before installation.
            let narrowed_firewall = crate::win::firewall::narrowed(&exe).unwrap_or(true);
            let waiting = crate::win::glide_app::switch::is_watching();
            return Ok(State::PerUser { narrowed_firewall, waiting });
        }
        return Ok(State::NotInstalled);
    }
    if !program()?.exists() {
        return Ok(State::NotInstalled);
    }
    if !wts::policy().allows() {
        return Ok(State::Policy);
    }
    // First this: during the first set-up they run, but aren't on yet.
    match ask(&Ask::Status) {
        Ok(Answer::List { window, viewers }) => Ok(State::On { set_up: window, viewers }),
        Ok(Answer::OtherVersion(v)) => Ok(State::OtherVersion { older: v < VERSION }),
        // It can't read the list.
        Ok(a) => Err(format!("the broker answers {a:?}")),
        Err(e) => if scm::are_off()? { Ok(State::Off) } else { Err(e) },
    }
}

/// True when the machine services are installed, allowed by policy, and set-up is not already open.
#[cfg(feature = "secure-screens")]
pub fn can_auto_setup() -> bool {
    matches!(state(), Ok(State::Off | State::On { set_up: false, .. }))
}

/// Ends what this computer may do for this account.
pub fn remove(viewer: Key) -> Result<()> {
    match ask(&Ask::Remove(viewer))? {
        // Also when it wasn't there any more.
        Answer::Removed(_) => Ok(()),
        a => Err(format!("the broker answers {a:?}")),
    }
}

/// The one that shows the set-up window, with `--setup`. Only administrators can write in its folder.
pub fn program() -> Result<PathBuf> {
    Ok(files::home()?.join("glide-secure.exe"))
}

fn ask(a: &Ask) -> Result<Answer> {
    agent::ask(a).map(|(_, a)| a)
}

/// What the program with `--setup` ended with.
pub fn ended(code: u32) -> End {
    match u8::try_from(code) {
        Ok(ALLOWED) => End::Allowed,
        Ok(NOT_ALLOWED) => End::NotAllowed,
        Ok(BUSY) => End::Busy,
        Ok(SERVICE_RUNS) => End::Runs(SERVICE),
        Ok(BROKER_RUNS) => End::Runs(BROKER),
        _ => End::Failed,
    }
}

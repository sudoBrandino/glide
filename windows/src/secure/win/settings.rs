//! What Glide's settings show and do about administrator prompts and the lock screen. It needs no special rights: the
//! broker answers for the account that asks, and *Remove* is all that this account can change.

use super::window::{ALLOWED, BROKER_RUNS, BUSY, NOT_ALLOWED, SERVICE_RUNS};
use super::{files, io, scm, wts, Result, BROKER, SERVICE};
use crate::secure::broker::Key;
use crate::secure::pipe_a::{Answer, Ask, Reader};
use crate::secure::settings::{End, State};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The broker answers at once. For *Remove* it waits for the service, which writes a file.
const ANSWER: Duration = Duration::from_secs(5);

/// Takes a moment: not for a thread that draws.
pub fn state() -> Result<State> {
    if !program()?.exists() {
        return Ok(State::NotInstalled);
    }
    if !wts::policy().allows() {
        return Ok(State::Policy);
    }
    // First this: during the first set-up they run, but aren't on yet.
    match ask(&Ask::Status) {
        Ok(Answer::List { window, viewers }) => Ok(State::On { set_up: window, viewers }),
        // It can't read the list.
        Ok(a) => Err(format!("the broker answers {a:?}")),
        Err(e) => if scm::are_off()? { Ok(State::Off) } else { Err(e) },
    }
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
    let c = io::find()?;
    let (start, mut r, mut buf) = (Instant::now(), Reader::default(), vec![0; 65536]);
    c.write(&a.encode(), ANSWER).map_err(|e| format!("the broker: {e:?}"))?;
    loop {
        // Whose list it is, the broker knows better.
        if let Some(a) = r.answer("").map_err(|e| format!("the broker: {e:?}"))? {
            return Ok(a);
        }
        let n = c.read(&mut buf, Some(ANSWER.saturating_sub(start.elapsed()))).map_err(|e| format!("the broker: {e:?}"))?;
        r.push(&buf[..n]);
    }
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

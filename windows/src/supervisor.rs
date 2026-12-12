//! How the app keeps the host agent (`Glide.exe --host-agent`) running while "Allow this computer
//! to be controlled" is on: start it, and when it exits, start it again after a back-off that
//! doubles from 1 s to 60 s and starts over once an agent has run for a minute. Platform
//! independent and unit-tested; `win::glide_app` owns the process.

use std::time::Duration;

pub const FIRST_DELAY: Duration = Duration::from_secs(1);
pub const MAX_DELAY: Duration = Duration::from_secs(60);
/// An agent that ran this long was healthy: the next restart waits `FIRST_DELAY` again.
pub const STABLE_RUN: Duration = Duration::from_secs(60);

/// The restart back-off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff { next: FIRST_DELAY }
    }
}

impl Backoff {
    /// The agent exited after running for `ran`: how long to wait before starting it again.
    pub fn after_exit(&mut self, ran: Duration) -> Duration {
        if ran >= STABLE_RUN {
            self.next = FIRST_DELAY;
        }
        let wait = self.next;
        self.next = (self.next * 2).min(MAX_DELAY);
        wait
    }

    /// The switch was turned off and on again, or the user asked: start over.
    pub fn reset(&mut self) {
        self.next = FIRST_DELAY;
    }
}

/// How an agent process ended, as far as the supervisor cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The app asked it to stop (switch off, Quit): don't restart.
    Asked,
    /// Another agent already runs for this user (`ipc::AGENT_ALREADY_RUNNING`): an agent from
    /// before the app restarted. It reconnects to the app on its own; check again later.
    AlreadyRunning,
    /// Crashed or failed: restart after the back-off.
    Failed,
}

/// Classifies an agent's exit code. `asked`: the app had sent it `quit`.
pub fn classify(code: Option<i32>, asked: bool) -> Exit {
    if asked {
        Exit::Asked
    } else if code == Some(i32::from(crate::ipc::AGENT_ALREADY_RUNNING)) {
        Exit::AlreadyRunning
    } else {
        Exit::Failed
    }
}

/// What the supervisor should do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Start an agent (none runs, none is connected).
    Start,
    /// Stop the running agent (send `quit`).
    Stop,
    /// Leave things as they are.
    Nothing,
}

/// `on`: the switch (after policy). `running`: an agent process the app started is alive.
/// `connected`: an agent (ours or one from before the app restarted) is connected to the pipe.
/// `waiting`: a back-off delay is still running.
pub fn want(on: bool, running: bool, connected: bool, waiting: bool) -> Want {
    match (on, running || connected) {
        (true, false) if !waiting => Want::Start,
        (false, true) => Want::Stop,
        _ => Want::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn doubles_up_to_a_minute() {
        let mut b = Backoff::default();
        let waits: Vec<u64> = (0..9).map(|_| b.after_exit(S(2)).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn a_healthy_run_starts_over() {
        let mut b = Backoff::default();
        for _ in 0..5 {
            b.after_exit(S(1));
        }
        assert_eq!(b.after_exit(S(1)), S(32));
        // It ran for a minute: that crash is a new one.
        assert_eq!(b.after_exit(STABLE_RUN), S(1));
        assert_eq!(b.after_exit(S(3)), S(2));
        b.reset();
        assert_eq!(b.after_exit(S(0)), S(1));
    }

    #[test]
    fn exits() {
        assert_eq!(classify(Some(0), true), Exit::Asked);
        assert_eq!(classify(None, true), Exit::Asked);
        assert_eq!(classify(Some(3), false), Exit::AlreadyRunning);
        assert_eq!(classify(Some(1), false), Exit::Failed);
        assert_eq!(classify(Some(0), false), Exit::Failed, "an agent never exits by itself while wanted");
        assert_eq!(classify(None, false), Exit::Failed);
    }

    #[test]
    fn decisions() {
        assert_eq!(want(true, false, false, false), Want::Start);
        assert_eq!(want(true, false, false, true), Want::Nothing, "still backing off");
        assert_eq!(want(true, true, false, false), Want::Nothing);
        assert_eq!(want(true, false, true, false), Want::Nothing, "an agent from before the app restarted is serving");
        assert_eq!(want(false, true, true, false), Want::Stop);
        assert_eq!(want(false, false, true, false), Want::Stop);
        assert_eq!(want(false, false, false, false), Want::Nothing);
    }
}

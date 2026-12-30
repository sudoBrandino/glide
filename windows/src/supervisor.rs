//! How the app keeps the host agent (`Glide.exe --host-agent`) running while "Allow this computer
//! to be controlled" is on: start it, and when it exits, start it again after a back-off that
//! doubles from 1 s to 60 s and starts over once an agent has been ready for a minute. Platform
//! independent and unit-tested; `win::glide_app` owns the process.

use std::time::{Duration, Instant};

pub const FIRST_DELAY: Duration = Duration::from_secs(1);
pub const MAX_DELAY: Duration = Duration::from_secs(60);
/// An initialized agent that ran this long was healthy: the next restart waits `FIRST_DELAY` again.
pub const STABLE_RUN: Duration = Duration::from_secs(60);

/// A cold sign-in can be slow. Only the first full status has a deadline. The agent
/// sends no more status messages while nothing changes, and can reconnect on its own.
const START_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct Startup {
    deadline: Instant,
    ready: Option<Instant>,
}

impl Startup {
    pub fn new(started: Instant) -> Self {
        Self { deadline: started + START_TIMEOUT, ready: None }
    }

    pub fn ready(&mut self, now: Instant) {
        self.ready.get_or_insert(now);
    }

    /// If Windows can't end the process, don't retry and log every supervisor tick.
    pub fn take_timeout(&mut self, now: Instant) -> bool {
        if self.ready.is_some() || now < self.deadline {
            return false;
        }
        self.deadline = now + START_TIMEOUT;
        true
    }

    pub fn healthy_run(&self, now: Instant) -> Duration {
        self.ready.map_or(Duration::ZERO, |t| now.duration_since(t))
    }
}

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
    /// It can't run as things are (policy, elevated, unreadable settings): don't restart until
    /// the user turns the switch off and on again (or quits and starts Glide again).
    Permanent(Permanent),
    /// Crashed or failed: restart after the back-off.
    Failed,
}

/// Why an agent can't run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permanent {
    /// `ipc::AGENT_POLICY_OFF`.
    Policy,
    /// `ipc::AGENT_ELEVATED`.
    Elevated,
    /// `ipc::AGENT_CONFIG_ERROR`.
    Config,
}

impl Permanent {
    /// For This computer's status and the tray notification.
    pub fn message(self) -> &'static str {
        match self {
            Permanent::Policy => "Your organization turned off control of this PC.",
            Permanent::Elevated => {
                "Glide runs as administrator, so it doesn't let other computers control this PC (they could control administrator windows). Quit Glide and open it again as a normal user."
            }
            Permanent::Config => {
                "Glide couldn't read its host settings (host.json) or this PC's key: details in host.log. Fix or delete the file, then turn this switch off and on."
            }
        }
    }
}

/// Classifies an agent's exit code. `asked`: the app had sent it `quit`.
pub fn classify(code: Option<i32>, asked: bool) -> Exit {
    use crate::ipc::{AGENT_ALREADY_RUNNING, AGENT_CONFIG_ERROR, AGENT_ELEVATED, AGENT_POLICY_OFF};
    if asked {
        return Exit::Asked;
    }
    match code.and_then(|c| u8::try_from(c).ok()) {
        Some(AGENT_ALREADY_RUNNING) => Exit::AlreadyRunning,
        Some(AGENT_POLICY_OFF) => Exit::Permanent(Permanent::Policy),
        Some(AGENT_ELEVATED) => Exit::Permanent(Permanent::Elevated),
        Some(AGENT_CONFIG_ERROR) => Exit::Permanent(Permanent::Config),
        _ => Exit::Failed,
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
/// `waiting`: a back-off delay is still running, or the last agent exited with a
/// [`Permanent`] reason.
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
    fn startup_deadline_ends_with_the_first_full_status() {
        let start = Instant::now();
        let mut child = Startup::new(start);
        assert!(!child.take_timeout(start + S(4)));
        child.ready(start + S(5));
        child.ready(start + S(45));
        assert!(!child.take_timeout(start + S(600)));
        assert_eq!(child.healthy_run(start + S(65)), STABLE_RUN);
    }

    #[test]
    fn repeated_startup_timeouts_back_off_even_after_a_minute_alive() {
        let start = Instant::now();
        let mut child = Startup::new(start);
        let end = start + START_TIMEOUT;
        assert!(!child.take_timeout(end - S(1)));
        assert!(child.take_timeout(end));
        assert!(!child.take_timeout(end + S(1)));
        assert!(child.take_timeout(end + START_TIMEOUT));
        let mut b = Backoff::default();
        assert_eq!(b.after_exit(child.healthy_run(end)), S(1));
        assert_eq!(b.after_exit(child.healthy_run(end + START_TIMEOUT)), S(2));
    }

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
        assert_eq!(classify(Some(-1), false), Exit::Failed);
        assert_eq!(classify(Some(0x0300), false), Exit::Failed, "not truncated to 0 or 3");
    }

    #[test]
    fn permanent_exits_are_not_retried() {
        use crate::ipc::{AGENT_CONFIG_ERROR, AGENT_ELEVATED, AGENT_POLICY_OFF};
        assert_eq!(classify(Some(i32::from(AGENT_POLICY_OFF)), false), Exit::Permanent(Permanent::Policy));
        assert_eq!(classify(Some(i32::from(AGENT_ELEVATED)), false), Exit::Permanent(Permanent::Elevated));
        assert_eq!(classify(Some(i32::from(AGENT_CONFIG_ERROR)), false), Exit::Permanent(Permanent::Config));
        // Asked to stop wins: the exit code of an agent told to quit doesn't matter.
        assert_eq!(classify(Some(i32::from(AGENT_ELEVATED)), true), Exit::Asked);
        for p in [Permanent::Policy, Permanent::Elevated, Permanent::Config] {
            assert!(!p.message().is_empty());
        }
        assert!(Permanent::Config.message().contains("host.log"));
        // Distinct codes, none of them the generic failure (1) or a usage error (2).
        let codes = [crate::ipc::AGENT_ALREADY_RUNNING, AGENT_POLICY_OFF, AGENT_ELEVATED, AGENT_CONFIG_ERROR];
        for (i, a) in codes.iter().enumerate() {
            assert!(*a > 2);
            assert!(!codes[i + 1..].contains(a));
        }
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

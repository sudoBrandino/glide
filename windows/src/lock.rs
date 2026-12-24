//! Whether this computer is locked, as far as its own clipboard is concerned: a locked computer sends
//! nothing of what is copied on it (docs/PROTOCOL.md §5), whichever end of the session it is. Each
//! platform answers in one place: `host::win::desktop::lock` and `host::linux::lock`.

use crate::host::log;
use crate::net::Sender;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    Open,
    /// Locked, or someone else is at its screen.
    Locked,
    /// It doesn't say, for this reason.
    Unknown(&'static str),
}

impl Lock {
    /// Nothing may be taken from this computer: without an answer it counts as locked.
    pub fn is_locked(self, what: &str) -> bool {
        if let Lock::Unknown(why) = self {
            log(&format!("{what}: {why}, so it counts as locked"));
        }
        self != Lock::Open
    }
}

/// A question that failed is asked again after this time, …
pub const AGAIN: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 250 });
/// … so many times. Then the computer counts as locked, until the next copy.
pub const TRIES: u32 = 8;
/// While something waits for its turn to be sent, an answer is good for this long.
const FRESH: Duration = Duration::from_millis(100);

pub type Ask = Box<dyn Fn() -> Lock + Send + Sync>;

/// What became of `Question::send`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Yes,
    /// The computer is locked: nothing was sent.
    Locked,
    /// `still` said no: nothing was sent.
    Stopped,
}

/// The question, for the clipboard of one session.
pub struct Question {
    ask: Ask,
    /// The log says why there was no answer.
    said: AtomicBool,
}

impl Question {
    pub fn new(ask: Ask) -> Question {
        Question { ask, said: AtomicBool::new(false) }
    }

    /// The answer now.
    pub fn now(&self) -> Lock {
        let a = (self.ask)();
        if let Lock::Unknown(why) = a {
            if !self.said.swap(true, Ordering::Relaxed) {
                log(&format!("clipboard: {why}. While that is so, nothing that is copied here is sent"));
            }
        }
        a
    }

    /// From now on, notices when the computer is locked.
    pub fn watch(self: &Arc<Self>) -> Watch {
        let (stop, stopped) = mpsc::channel();
        let q = self.clone();
        let thread = std::thread::spawn(move || {
            while stopped.recv_timeout(AGAIN) == Err(mpsc::RecvTimeoutError::Timeout) {
                if q.now() == Lock::Locked {
                    return true;
                }
            }
            false
        });
        Watch { stop, thread }
    }

    /// Whether it is locked. Waits a moment for an answer if there is none.
    pub fn locked(&self) -> bool {
        for _ in 0..TRIES {
            match self.now() {
                Lock::Open => return false,
                Lock::Locked => return true,
                Lock::Unknown(_) => std::thread::sleep(AGAIN),
            }
        }
        self.now() != Lock::Open
    }

    /// `Sender::send_bulk_plaintext_if`, unless the computer is locked, also if it locks before the
    /// message's turn has come. One that has begun is finished.
    pub fn send(&self, tx: &Sender, message: &[u8], still: impl Fn() -> bool) -> std::io::Result<Sent> {
        loop {
            if self.locked() {
                return Ok(Sent::Locked);
            }
            let (asked, open) = (Cell::new(Instant::now()), Cell::new(true));
            let go = || {
                if asked.get().elapsed() >= FRESH {
                    open.set(self.now() == Lock::Open);
                    asked.set(Instant::now());
                }
                open.get() && still()
            };
            if tx.send_bulk_plaintext_if(message, go)? {
                return Ok(Sent::Yes);
            }
            if open.get() {
                return Ok(Sent::Stopped);
            }
            // Locked, or no answer: `locked` tells.
        }
    }
}

/// Asks while the clipboard's thread is held up by one copy, as a large one that is sent: it hears of the
/// next copy only afterwards, and the computer may have been locked and unlocked by then.
pub struct Watch {
    stop: mpsc::Sender<()>,
    thread: std::thread::JoinHandle<bool>,
}

impl Watch {
    /// The thread is free again. True = the computer was locked meanwhile.
    pub fn was_locked(self) -> bool {
        drop(self.stop);
        self.thread.join().unwrap_or(true)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::clipboard::tests::Peer;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// A computer that says what a test tells it to.
    #[derive(Clone, Default)]
    pub(crate) struct Says(Arc<Mutex<(VecDeque<Lock>, Option<Lock>, u32)>>);

    impl Says {
        /// From now on.
        pub(crate) fn set(&self, l: Lock) {
            let mut s = self.0.lock().unwrap();
            s.0.clear();
            s.1 = Some(l);
        }
        /// The next answers, and then the last of them for good.
        pub(crate) fn next(&self, l: &[Lock]) {
            let mut s = self.0.lock().unwrap();
            s.0 = l.iter().copied().collect();
            s.1 = l.last().copied();
        }
        pub(crate) fn asked(&self) -> u32 {
            self.0.lock().unwrap().2
        }
        /// Waits until all the next answers were heard.
        pub(crate) fn heard(&self) {
            let end = Instant::now() + Duration::from_secs(5);
            while !self.0.lock().unwrap().0.is_empty() {
                assert!(Instant::now() < end, "nobody asks");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        pub(crate) fn ask(&self) -> Ask {
            let s = self.clone();
            Box::new(move || {
                let mut s = s.0.lock().unwrap();
                s.2 += 1;
                s.0.pop_front().or(s.1).unwrap_or(Lock::Open)
            })
        }
    }

    const NO_ANSWER: Lock = Lock::Unknown("a test doesn't say");

    #[test]
    fn a_question_that_fails_is_asked_again() {
        let says = Says::default();
        let q = Question::new(says.ask());
        for (answers, locked) in [
            (&[Lock::Open][..], false),
            (&[Lock::Locked], true),
            (&[NO_ANSWER, NO_ANSWER, Lock::Open], false),
            (&[NO_ANSWER, Lock::Locked, Lock::Open], true),
        ] {
            says.next(answers);
            assert_eq!(q.locked(), locked, "{answers:?}");
        }
        says.set(NO_ANSWER);
        let before = says.asked();
        assert!(q.locked(), "never an answer");
        assert_eq!(says.asked() - before, TRIES + 1);
        says.set(Lock::Open);
        assert!(!q.locked(), "and it is asked anew each time");
    }

    #[test]
    fn a_lock_that_is_over_already_was_noticed() {
        let says = Says::default();
        let q = Arc::new(Question::new(says.ask()));
        let while_busy = |answers: &[Lock]| {
            says.next(answers);
            let w = q.watch();
            says.heard();
            w.was_locked()
        };
        assert!(while_busy(&[Lock::Open, Lock::Locked]));
        assert!(!while_busy(&[Lock::Open, NO_ANSWER, Lock::Open]));
        says.set(Lock::Locked);
        assert!(!q.watch().was_locked(), "over at once: whoever asks next hears it");
    }

    #[test]
    fn what_waits_for_its_turn_stays_here_if_the_computer_locks() {
        let says = Says::default();
        let q = Question::new(says.ask());
        let (tx, mut p) = Peer::link();
        // Asked by the sender when the message's turn has come: a while after the first answer.
        let slow = |go: bool| move || {
            std::thread::sleep(FRESH + Duration::from_millis(20));
            go
        };
        let wait = |answers: &[Lock], tx: &Sender| {
            says.next(answers);
            let hold = tx.hold();
            std::thread::scope(|s| {
                let t = s.spawn(|| q.send(tx, b"copied", || true).unwrap());
                std::thread::sleep(FRESH * 2);
                drop(hold);
                t.join().unwrap()
            })
        };
        assert_eq!(wait(&[Lock::Open, Lock::Locked], &tx), Sent::Locked);
        assert!(p.records().is_empty());
        assert_eq!(wait(&[Lock::Open, NO_ANSWER, Lock::Open], &tx), Sent::Yes);
        assert_eq!(p.records(), [b"copied"]);
        says.set(Lock::Open);
        assert_eq!(q.send(&tx, b"copied", slow(false)).unwrap(), Sent::Stopped);
        assert!(p.records().is_empty());
        says.set(Lock::Locked);
        assert_eq!(q.send(&tx, b"copied", || true).unwrap(), Sent::Locked);
        assert!(p.records().is_empty());
        tx.shutdown();
        says.set(Lock::Open);
        assert!(q.send(&tx, b"copied", || true).is_err());
    }
}

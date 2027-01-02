//! Transfers that a lost connection cut short, until the other computer is back (docs/PROTOCOL.md §6.9).
//! In memory only: at most one in each direction for each other side, for at most `KEEP_FOR`. And the lists of
//! copied files that a program there may still be pasting, for at most `PASTES_FOR`, and what pastes theirs here.

use super::{Incoming, Notice, Outgoing, Shared};
use crate::copied::Rest;
use std::any::Any;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long a transfer waits for the connection to come back.
pub const KEEP_FOR: Duration = Duration::from_secs(30 * 60);

/// How long a list of copied files waits. A program that pastes waits for less.
pub const PASTES_FOR: Duration = Duration::from_secs(2 * 60);

/// Most other sides whose lists are kept.
const PASTES_MAX: usize = 4;

/// How often it is asked whether the other side may still come back.
const STILL_ALLOWED: Duration = Duration::from_secs(1);

/// What a transfer that waits for the connection says.
pub const PAUSED: &str = "File transfer paused: connection lost. It goes on when the connection is back";

/// What a transfer that didn't go on says.
pub(super) const LOST: &str = "File transfer interrupted: connection lost";

/// Whose transfer it is: the other side's pinned key, and in a managed session also the user.
#[derive(Clone, PartialEq, Eq)]
pub struct Who {
    pub key: [u8; 32],
    pub user: Option<String>,
}

pub(super) struct KeptOut {
    pub who: Who,
    pub og: Outgoing,
    /// These files were copied here, so a locked computer keeps them (`Service::send_copied`).
    pub copied: bool,
    pub until: Instant,
    /// Whose user hears that it is over.
    pub sh: Arc<Shared>,
}

pub(super) struct KeptIn {
    pub who: Who,
    pub inc: Incoming,
    pub until: Instant,
    pub sh: Arc<Shared>,
}

/// A transfer that arrived completely; the sender may not know yet.
struct Finished {
    who: Who,
    id: u32,
    offer: [u8; 32],
    files: u32,
    until: Instant,
}

pub(super) struct KeptPastes {
    who: Who,
    rest: Rest,
    until: Instant,
}

/// Ends what a session left. Called without a lock.
type EndFn = Box<dyn Fn() + Send + Sync>;

/// What lets programs of this computer paste files of `who`'s. One session after the other has it.
pub(super) struct KeptPasting {
    who: Who,
    /// The number that the session got which has it. None: it waits for the next one, until then.
    by: Option<u64>,
    until: Instant,
    /// Forgotten while a session had it: nothing of it may go on after that session.
    last: bool,
    what: Arc<dyn Any + Send + Sync>,
    end: EndFn,
}

impl KeptPasting {
    fn waits(&self) -> bool {
        self.by.is_none()
    }
}

/// Most finished transfers remembered.
const FINISHED_MAX: usize = 16;

/// May this other side still connect here?
type AllowedFn = Arc<dyn Fn(&Who) -> bool + Send + Sync>;

#[derive(Default)]
pub(super) struct Store {
    /// One extra reference per transfer worker until its last possible put.
    workers: Arc<()>,
    out: Vec<KeptOut>,
    inc: Vec<KeptIn>,
    finished: Vec<Finished>,
    pub(super) pastes: Vec<KeptPastes>,
    /// The one that waits longest first.
    pub(super) pastings: Vec<KeptPasting>,
    /// The last number given to a session that has one of them.
    last_by: u64,
    /// How often something was forgotten on purpose.
    forgotten: u64,
    /// The last number given to a transfer that the host sends.
    last_id: u32,
    /// A thread waits for the time to run out.
    waiting: bool,
    allowed: Option<AllowedFn>,
}

/// Shared by all sessions of a host, one after the other; a viewer has its own.
#[derive(Clone)]
pub struct Kept {
    pub(super) inner: Arc<(Mutex<Store>, Condvar)>,
    keep_for: Duration,
}

impl Default for Kept {
    fn default() -> Kept {
        Kept::for_at_most(KEEP_FOR)
    }
}

impl Kept {
    pub(super) fn for_at_most(keep_for: Duration) -> Kept {
        Kept { inner: Arc::default(), keep_for }
    }

    pub(super) fn deadline(&self) -> Instant {
        Instant::now() + self.keep_for
    }

    /// What is kept for somebody that `allowed` says no to ends within about a second. Set before anything is kept.
    pub fn only_for(&self, allowed: impl Fn(&Who) -> bool + Send + Sync + 'static) {
        self.inner.0.lock().unwrap().allowed = Some(Arc::new(allowed));
    }

    /// A number for the host's next transfer, without bit 31. Unique across sessions, so that a kept transfer
    /// never has the number of a new one.
    pub(super) fn next_id(&self) -> u32 {
        let mut s = self.inner.0.lock().unwrap();
        // Bit 30 is for fetches (§6.7).
        s.last_id = if s.last_id >= 0x3FFF_FFFF { 1 } else { s.last_id + 1 };
        s.last_id
    }

    /// Keeps it. Returns an earlier one of the same side, which is over then.
    #[must_use]
    pub(super) fn put_out(&self, k: KeptOut) -> Option<KeptOut> {
        let mut s = self.inner.0.lock().unwrap();
        let old = s.out.iter().position(|o| o.who == k.who).map(|i| s.out.swap_remove(i));
        s.out.push(k);
        self.watch(s);
        old
    }

    #[must_use]
    pub(super) fn put_in(&self, k: KeptIn) -> Option<KeptIn> {
        let mut s = self.inner.0.lock().unwrap();
        let old = s.inc.iter().position(|o| o.who == k.who).map(|i| s.inc.swap_remove(i));
        s.inc.push(k);
        self.watch(s);
        old
    }

    pub(super) fn finished(&self, who: Who, id: u32, offer: [u8; 32], files: u32) {
        let mut s = self.inner.0.lock().unwrap();
        let now = Instant::now();
        s.finished.retain(|f| f.until > now);
        if s.finished.len() >= FINISHED_MAX {
            s.finished.remove(0);
        }
        s.finished.push(Finished { who, id, offer, files, until: now + self.keep_for });
    }

    /// `who` offers a new transfer `id`: a viewer that was restarted counts from 1 again, so what had that
    /// number before is another one.
    pub(super) fn offered(&self, who: &Who, id: u32) {
        self.inner.0.lock().unwrap().finished.retain(|f| f.id != id || f.who != *who);
    }

    /// How many files that finished transfer had.
    pub(super) fn was_finished(&self, who: &Who, id: u32, offer: &[u8; 32]) -> Option<u32> {
        let s = self.inner.0.lock().unwrap();
        s.finished.iter().find(|f| f.until > Instant::now() && f.who == *who && f.id == id && f.offer == *offer).map(|f| f.files)
    }

    /// Takes the transfer to `who`, if `pick` agrees.
    pub(super) fn take_out(&self, who: &Who, pick: impl Fn(&Outgoing) -> bool) -> Option<KeptOut> {
        let mut s = self.inner.0.lock().unwrap();
        let i = s.out.iter().position(|o| o.until > Instant::now() && o.who == *who && pick(&o.og))?;
        Some(s.out.swap_remove(i))
    }

    pub(super) fn take_in(&self, who: &Who, pick: impl Fn(&Incoming) -> bool) -> Option<KeptIn> {
        let mut s = self.inner.0.lock().unwrap();
        let i = s.inc.iter().position(|o| o.until > Instant::now() && o.who == *who && pick(&o.inc))?;
        Some(s.inc.swap_remove(i))
    }

    /// Before the lists are collected that `put_pastes` gets.
    pub(crate) fn forgotten(&self) -> u64 {
        self.inner.0.lock().unwrap().forgotten
    }

    /// Keeps the lists that `who` has read, instead of what was kept for it before. Not if something was forgotten
    /// `since`: collecting them takes a moment, and somebody may have cancelled in it.
    pub(crate) fn put_pastes(&self, who: Who, rest: Rest, since: u64) {
        let mut s = self.inner.0.lock().unwrap();
        s.pastes.retain(|p| p.who != who);
        if s.forgotten != since {
            return;
        }
        let Some(until) = rest.until() else { return };
        if s.pastes.len() >= PASTES_MAX {
            s.pastes.remove(0);
        }
        s.pastes.push(KeptPastes { who, rest, until });
        self.watch(s);
    }

    pub(crate) fn take_pastes(&self, who: &Who) -> Rest {
        let mut s = self.inner.0.lock().unwrap();
        let i = s.pastes.iter().position(|p| p.who == *who);
        i.map(|i| s.pastes.remove(i).rest).unwrap_or_default()
    }

    /// A new session with `who` has `what`, which `end` ends. Returns its number, for `leave_pasting`.
    pub(crate) fn have_pasting(&self, who: Who, what: Arc<dyn Any + Send + Sync>, end: EndFn) -> u64 {
        let mut s = self.inner.0.lock().unwrap();
        s.last_by += 1;
        let by = s.last_by;
        s.pastings.push(KeptPasting { who, by: Some(by), until: Instant::now(), last: false, what, end });
        by
    }

    /// The next session with `who` has it, also if the one before hasn't left it yet.
    pub(crate) fn take_pasting<T: Any + Send + Sync>(&self, who: &Who) -> Option<(Arc<T>, u64)> {
        let mut s = self.inner.0.lock().unwrap();
        s.last_by += 1;
        let by = s.last_by;
        let p = s.pastings.iter_mut().find(|p| p.who == *who && !p.last)?;
        let what = p.what.clone().downcast::<T>().ok()?;
        p.by = Some(by);
        Some((what, by))
    }

    /// Session `by` is over. `keep`: it waits for the next one, unless something was forgotten `since` (as in
    /// `put_pastes`) or while this session ran. Else it ends now. False: another session has it, or it ended already.
    pub(crate) fn leave_pasting(&self, by: u64, keep: bool, since: u64) -> bool {
        let mut s = self.inner.0.lock().unwrap();
        let Some(i) = s.pastings.iter().position(|p| p.by == Some(by)) else { return false };
        let mut p = s.pastings.remove(i);
        let over = if keep && !p.last && s.forgotten == since {
            (p.by, p.until) = (None, Instant::now() + self.pastes_for());
            s.pastings.push(p);
            let many = s.pastings.iter().filter(|p| p.waits()).count() > PASTES_MAX;
            let oldest = s.pastings.iter().position(KeptPasting::waits).filter(|_| many);
            let over = oldest.map(|i| s.pastings.remove(i));
            self.watch(s);
            over
        } else {
            drop(s);
            Some(p)
        };
        if let Some(p) = over {
            (p.end)();
        }
        true
    }

    /// The next session with `who` can't have it: it ends. `beside`: that session replaces none, so what another one
    /// has stays.
    pub(crate) fn forget_pasting(&self, who: &Who, beside: bool) {
        let mut s = self.inner.0.lock().unwrap();
        let over: Vec<_> = s.pastings.extract_if(.., |p| p.who == *who && (p.waits() || !beside)).collect();
        drop(s);
        over.iter().for_each(|p| (p.end)());
    }

    /// How long a list lost now is kept.
    pub(crate) fn pastes_for(&self) -> Duration {
        PASTES_FOR.min(self.keep_for)
    }

    pub(super) fn has_out(&self, who: &Who) -> bool {
        self.inner.0.lock().unwrap().out.iter().any(|o| o.who == *who)
    }

    /// Asks `f` about the transfer from `who`.
    pub(super) fn with_in<T>(&self, who: &Who, f: impl FnOnce(&Incoming) -> T) -> Option<T> {
        self.inner.0.lock().unwrap().inc.iter().find(|o| o.who == *who).map(|o| f(&o.inc))
    }

    /// Session teardown waits only briefly for disk I/O. Keep the host
    /// alive across the gap between leaving the slot and saving a transfer.
    pub(crate) fn worker(&self) -> Arc<()> {
        self.inner.0.lock().unwrap().workers.clone()
    }

    #[cfg(any(windows, test))]
    pub(crate) fn holds_handover(&self) -> bool {
        let s = self.inner.0.lock().unwrap();
        Arc::strong_count(&s.workers) > 1 || !s.out.is_empty() || !s.inc.is_empty()
            || !s.pastes.is_empty() || s.pastings.iter().any(KeptPasting::waits)
    }

    /// Is anything kept?
    pub fn any(&self) -> bool {
        let s = self.inner.0.lock().unwrap();
        !s.out.is_empty() || !s.inc.is_empty()
    }

    /// Ends what is kept for `who` (None = for everybody): half files are deleted. Returns the ids of the transfers.
    /// Nobody is told.
    pub fn forget(&self, who: Option<&Who>) -> Vec<u32> {
        forget(&self.inner, who)
    }

    /// Sees to it that what is in `s` ends in time.
    fn watch(&self, mut s: std::sync::MutexGuard<'_, Store>) {
        self.inner.1.notify_all();
        if s.waiting {
            return;
        }
        let inner = self.inner.clone();
        // Without the thread it ends when the program does, or with the next one kept.
        s.waiting = std::thread::Builder::new().name("glide-files-kept".into()).spawn(move || run_out(&inner)).is_ok();
    }
}

fn forget(inner: &(Mutex<Store>, Condvar), who: Option<&Who>) -> Vec<u32> {
    let of = |w: &Who| who.is_none_or(|x| x == w);
    let mut s = inner.0.lock().unwrap();
    let out: Vec<_> = s.out.extract_if(.., |o| of(&o.who)).collect();
    let inc: Vec<_> = s.inc.extract_if(.., |o| of(&o.who)).collect();
    s.pastes.retain(|p| !of(&p.who));
    s.pastings.iter_mut().filter(|p| of(&p.who)).for_each(|p| p.last = true);
    let pastings: Vec<_> = s.pastings.extract_if(.., |p| p.waits() && of(&p.who)).collect();
    s.forgotten += 1;
    inner.1.notify_all();
    drop(s); // deleting can take a moment
    pastings.iter().for_each(|p| (p.end)());
    out.iter().map(|o| o.og.id).chain(inc.iter().map(|i| i.inc.id)).collect()
}

/// Ends what waited too long, or for somebody who may not come back, until nothing is left.
fn run_out(inner: &(Mutex<Store>, Condvar)) {
    let mut s = inner.0.lock().unwrap();
    loop {
        let now = Instant::now();
        let out: Vec<_> = s.out.extract_if(.., |o| o.until <= now).collect();
        let inc: Vec<_> = s.inc.extract_if(.., |o| o.until <= now).collect();
        s.pastes.retain(|p| p.until > now);
        let pastings: Vec<_> = s.pastings.extract_if(.., |p| p.waits() && p.until <= now).collect();
        if !out.is_empty() || !inc.is_empty() || !pastings.is_empty() {
            drop(s);
            pastings.iter().for_each(|p| (p.end)());
            out.into_iter().for_each(over_out);
            inc.into_iter().for_each(over_in);
            s = inner.0.lock().unwrap();
            continue;
        }
        let pastings = s.pastings.iter().filter(|p| p.waits()).map(|p| p.until);
        let Some(next) = s.out.iter().map(|o| o.until).chain(s.inc.iter().map(|i| i.until)).chain(s.pastes.iter().map(|p| p.until)).chain(pastings).min() else {
            s.waiting = false;
            return;
        };
        let Some(allowed) = s.allowed.clone() else {
            s = inner.1.wait_timeout(s, next - now).unwrap().0;
            continue;
        };
        let pastings = s.pastings.iter().filter(|p| p.waits()).map(|p| p.who.clone());
        let whose: Vec<Who> = s.out.iter().map(|o| o.who.clone()).chain(s.inc.iter().map(|i| i.who.clone())).chain(s.pastes.iter().map(|p| p.who.clone())).chain(pastings).collect();
        drop(s); // the answer can take a moment
        for w in whose.iter().filter(|w| !allowed(w)) {
            for id in forget(inner, Some(w)) {
                eprintln!("files: transfer {id:#x} doesn't go on: that computer isn't paired any more");
            }
        }
        s = inner.0.lock().unwrap();
        s = inner.1.wait_timeout(s, STILL_ALLOWED.min(next - now)).unwrap().0;
    }
}

/// Tells the user of this computer that it won't go on.
pub(super) fn over_out(k: KeptOut) {
    // A host never hears whether an older viewer got it all, and nobody here asked for it.
    if k.sh.host_role() {
        eprintln!("files: transfer {:#x} didn't go on", k.og.id);
    } else {
        (k.sh.notify)(Notice::Failed(LOST.into()));
    }
}

pub(super) fn over_in(k: KeptIn) {
    let KeptIn { inc, sh, .. } = k;
    drop(inc); // deletes the half file
    (sh.notify)(Notice::Failed(LOST.into()));
}

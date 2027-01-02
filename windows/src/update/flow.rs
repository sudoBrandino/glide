//! One update from the question to the restart, without anything of the system: `System` does that.

use super::get::{self, Failure, Net};
use super::list::{Keys, List, Member};
use super::memory::{Failed, Memory, News, Store, PATIENCE};
use crate::protocol::UpdateStep;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What it is doing, or how the last try ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Doing {
    /// None: nothing, and nothing to tell.
    pub step: Option<UpdateStep>,
    pub percent: u8,
    pub version: String,
    /// During the initial check, an update was requested, so show it over the computers too.
    pub checking_to_install: bool,
    /// It is ready and waits until nobody uses Glide.
    pub waiting: bool,
    /// More about a failure.
    pub why: String,
}

impl Doing {
    pub fn busy(&self) -> bool {
        self.step.is_some_and(|s| !s.failed() && s != UpdateStep::Current)
    }
}

/// Who wants the update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// Somebody here. It waits until nobody uses Glide.
    Here,
    /// The same, but open windows to other computers are closed ("Now").
    HereNow,
    /// The computer that controls this one: its name and its key.
    Viewer(String, String),
}

fn used() -> Doing {
    Doing { step: Some(UpdateStep::InUse), why: "Glide is being used here".into(), ..Default::default() }
}

/// The settings file is there, but can't be opened.
const UNREAD: &str = "the settings can't be read right now";

pub trait System: Sync {
    fn net(&self) -> &dyn Net;
    /// None or one of the two: this Glide doesn't update itself, and nothing below happens.
    fn keys(&self) -> Keys;
    /// Somebody uses Glide here, so it can't restart now.
    fn in_use(&self, asked: &Asked) -> bool;
    /// Puts the checked files next to the installed ones. `text`: the signed list.
    fn prepare(&self, text: &str, list: &List, files: &[(Member, Vec<u8>)], asked: &Asked) -> std::io::Result<()>;
    /// Starts the helper and ends Glide. False: somebody uses Glide after all, and it goes on running.
    fn restart(&self, asked: &Asked) -> std::io::Result<bool>;
    /// What was prepared isn't installed after all.
    fn forget(&self);
    /// `Updater::doing` changed.
    fn changed(&self);
}

/// How long nobody must have used Glide before an update that had to wait begins: a short loss of
/// the network isn't the end of a session.
pub const QUIET: Duration = Duration::from_secs(10);
/// A viewer's next request gets the same answer for this long, whatever it was: asking often costs
/// this computer nothing.
const AGAIN: Duration = Duration::from_secs(60);
/// Somebody here has cancelled an update: other computers can't start one again before this, in seconds.
const CANCELLED: u64 = 3600;

#[derive(Default)]
struct Inner {
    memory: Memory,
    /// The settings are there, but couldn't be opened yet. Nothing is saved until they are read.
    unread: bool,
    /// How an update ended, which couldn't be saved for that reason.
    late: Option<News>,
    newer: Option<List>,
    doing: Doing,
    /// How the last look or update ended.
    ended: Option<(Instant, Doing)>,
    /// When somebody here cancelled, in seconds since 1970.
    refused: Option<u64>,
    logged: Option<(Instant, String)>,
    cancel: Arc<AtomicBool>,
    /// "Close them now" was chosen while it waited.
    now: bool,
}

impl Inner {
    fn note(&mut self, n: News) {
        self.memory.failed = n.why.is_some().then(|| Failed { version: n.version.clone(), at: n.at });
        self.memory.news = Some(n);
    }
}

pub struct Updater {
    store: Option<Store>,
    running: String,
    keys: Keys,
    /// Where downloads come from in a test.
    base: Option<String>,
    quiet: Duration,
    inner: Mutex<Inner>,
}

impl Updater {
    pub fn new(store: Option<Store>, running: &str, keys: &Keys, now: u64) -> Updater {
        let read = store.as_ref().map(|s| s.read(PATIENCE).inspect(|m| s.mend(m)).inspect_err(|e| crate::viewer_log!("update: the settings can't be read: {e}"))).transpose();
        let unread = read.is_err();
        let mut memory = read.map_or_else(|_| Memory::careful(), Option::unwrap_or_default);
        let newer = memory.restore(keys, running, now);
        Updater {
            store,
            running: running.into(),
            keys: keys.clone(),
            base: super::test_server(),
            quiet: QUIET,
            inner: Mutex::new(Inner { memory, unread, newer, ..Default::default() }),
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn doing(&self) -> Doing {
        self.inner().doing.clone()
    }

    /// With the settings as they were read, if they can be: when they couldn't be opened before, this
    /// tries again.
    fn known(&self) -> MutexGuard<'_, Inner> {
        let mut i = self.inner();
        if let Some(s) = self.store.as_ref().filter(|_| i.unread) {
            if let Ok(m) = s.read(Duration::ZERO) {
                s.mend(&m);
                (i.memory, i.unread) = (m, false);
                if let Some(n) = i.late.take() {
                    i.note(n);
                    if let Err(e) = s.save(&i.memory) {
                        crate::viewer_log!("update: {e}");
                    }
                }
                i.newer = i.memory.restore(&self.keys, &self.running, super::now());
            }
        }
        i
    }

    pub fn memory(&self) -> Memory {
        self.known().memory.clone()
    }

    /// The newer version, if one is known. `offer`: not one that already failed here.
    pub fn newer(&self, offer: bool) -> Option<List> {
        let i = self.known();
        i.newer.clone().filter(|l| !offer || i.memory.offers(&l.version, super::now()))
    }

    pub fn remember(&self, f: impl FnOnce(&mut Memory)) -> Result<(), String> {
        let mut i = self.known();
        if i.unread {
            return Err(UNREAD.into());
        }
        f(&mut i.memory);
        self.save(&i)
    }

    fn save(&self, i: &Inner) -> Result<(), String> {
        self.store.as_ref().map_or(Ok(()), |s| s.save(&i.memory).map_err(|e| e.to_string()))
    }

    /// The last update is over: what is said about it until somebody closes it.
    pub fn ended(&self, news: News) -> Result<(), String> {
        let mut i = self.known();
        if i.unread {
            i.late = Some(news.clone());
        }
        i.note(news);
        if i.unread { Err(UNREAD.into()) } else { self.save(&i) }
    }

    /// The same line again and again says nothing new, unless somebody here has asked again.
    fn log(&self, why: &str) {
        let mut i = self.inner();
        if i.logged.as_ref().is_none_or(|(at, l)| at.elapsed() >= AGAIN || l != why) {
            i.logged = Some((Instant::now(), why.into()));
            crate::viewer_log!("update: {why}");
        }
    }

    fn set(&self, sys: &dyn System, doing: Doing) {
        {
            let mut i = self.inner();
            if i.doing == doing {
                return;
            }
            if doing.step.is_some_and(|s| s.failed() || s == UpdateStep::Current) {
                i.ended = Some((Instant::now(), doing.clone()));
            }
            i.doing = doing;
        }
        sys.changed();
    }

    fn step(&self, sys: &dyn System, step: UpdateStep, percent: u8, version: &str) {
        self.set(sys, Doing { step: Some(step), percent, version: version.into(), ..Default::default() });
    }

    /// One at a time. False: something is going on already.
    fn begin(&self, sys: &dyn System, checking_to_install: bool) -> Option<Arc<AtomicBool>> {
        let cancel = {
            let mut i = self.inner();
            if i.doing.busy() {
                return None;
            }
            i.doing = Doing { step: Some(UpdateStep::Looking), checking_to_install, ..Default::default() };
            i.cancel = Arc::default();
            i.now = false;
            i.cancel.clone()
        };
        sys.changed();
        Some(cancel)
    }

    pub fn cancel(&self) {
        self.inner().cancel.store(true, Ordering::SeqCst);
    }

    /// Doesn't wait any longer for windows to other computers.
    pub fn now(&self) {
        self.inner().now = true;
    }

    /// Closes the message about how it ended.
    pub fn dismiss(&self) {
        let mut i = self.inner();
        if !i.doing.busy() {
            i.doing = Doing::default();
        }
    }

    fn ask(&self, sys: &dyn System, cancel: &AtomicBool) -> Result<Option<List>, Failure> {
        let mut m = {
            let i = self.known();
            if i.unread {
                // Nobody knows which of the keys still count.
                return Err(Failure { step: UpdateStep::NoRoom, why: UNREAD.into() });
            }
            i.memory.clone()
        };
        let before = m.clone();
        let keys = sys.keys();
        let found = get::look(sys.net(), &get::latest(&keys, self.base.as_deref()), &keys, &mut m, &self.running, super::now(), cancel);
        if m != before || found.is_ok() {
            // Somebody may have answered the question meanwhile: only what the look learned.
            let (seen, withdrawn, looked, list) = (m.seen, m.withdrawn, m.looked, m.list);
            let mut i = self.inner();
            let m = &mut i.memory;
            (m.seen, m.withdrawn, m.looked, m.list) = (seen, withdrawn, looked, list);
            // Even if saving fails, never offer a version whose key was just withdrawn.
            i.newer = i.memory.restore(&keys, &self.running, super::now());
            self.save(&i).map_err(|why| Failure { step: UpdateStep::NoRoom, why })?;
        }
        found
    }

    /// True only when this check found a newer Windows release. A skipped or failed daily
    /// check mustn't send a notification based on a previous answer.
    pub fn look(&self, sys: &dyn System, quiet: bool) -> bool {
        if !sys.keys().complete() {
            return false;
        }
        let Some(cancel) = self.begin(sys, false) else { return false };
        self.inner().logged = None;
        let result = self.ask(sys, &cancel);
        let cancelled = cancel.load(Ordering::SeqCst);
        let found = matches!(result, Ok(Some(_))) && !cancelled;
        let end = match result {
            _ if cancelled => Doing::default(),
            Ok(Some(_)) => Doing::default(),
            Ok(None) if quiet => Doing::default(),
            Ok(None) => Doing { step: Some(UpdateStep::Current), version: self.running.clone(), ..Default::default() },
            Err(f) => {
                self.log(&f.why);
                if quiet { Doing::default() } else { Doing { step: Some(f.step), why: f.why, ..Default::default() } }
            }
        };
        self.set(sys, end);
        found
    }

    /// The answer to a viewer that needs no work. False: `install` has to find it.
    pub fn answer(&self, sys: &dyn System, asked: &Asked) -> bool {
        let doing = {
            let i = self.inner();
            if i.doing.busy() {
                return true;
            }
            if i.refused.is_some_and(|at| super::now().abs_diff(at) < CANCELLED) {
                Some(used())
            } else {
                i.ended.clone().filter(|(at, _)| at.elapsed() < AGAIN).map(|(_, d)| d)
            }
        };
        let doing = match doing {
            Some(d) => d,
            None if !sys.keys().complete() => Doing { step: Some(UpdateStep::Refused), ..Default::default() },
            None if sys.in_use(asked) => used(),
            None => return false,
        };
        {
            let mut i = self.inner();
            if i.doing.busy() {
                return true;
            }
            i.doing = doing;
        }
        // Told again, also when it is the same.
        sys.changed();
        true
    }

    /// All of it, up to the restart. Returns when it has ended, or when Glide is about to.
    pub fn install(&self, sys: &dyn System, asked: Asked) {
        if matches!(asked, Asked::Viewer(..)) && self.answer(sys, &asked) {
            return;
        }
        if !sys.keys().complete() {
            return;
        }
        let Some(cancel) = self.begin(sys, true) else { return };
        let here = !matches!(asked, Asked::Viewer(..));
        if here {
            let mut i = self.inner();
            (i.logged, i.refused) = (None, None);
        }
        match self.run(sys, &asked, &cancel) {
            Ok(()) => {}
            Err(_) if cancel.load(Ordering::SeqCst) => {
                // The viewer hears why it doesn't go on; here nobody has to be told.
                if !here {
                    self.set(sys, used());
                }
                {
                    let mut i = self.inner();
                    (i.refused, i.ended) = (Some(super::now()), None);
                }
                self.set(sys, Doing::default());
            }
            Err(f) => {
                self.log(&f.why);
                let version = self.doing().version;
                self.set(sys, Doing { step: Some(f.step), why: f.why, version, ..Default::default() });
            }
        }
    }

    fn run(&self, sys: &dyn System, asked: &Asked, cancel: &AtomicBool) -> Result<(), Failure> {
        let fail = |step, why: String| Failure { step, why };
        let check_cancel = || if cancel.load(Ordering::SeqCst) { Err(fail(UpdateStep::InUse, used().why)) } else { Ok(()) };
        let found = self.ask(sys, cancel)?;
        check_cancel()?;
        let Some(list) = found else {
            self.step(sys, UpdateStep::Current, 100, &self.running);
            return Ok(());
        };
        let version = list.version.clone();
        if matches!(asked, Asked::Viewer(..)) && !self.memory().viewer_may(&version, super::now()) {
            // It would only go back again. Somebody here can still try.
            self.set(sys, Doing { step: Some(UpdateStep::WentBack), version, why: "it didn’t run well here before".into(), ..Default::default() });
            return Ok(());
        }
        let file = list.windows().ok_or_else(|| fail(UpdateStep::Unchecked, format!("{version} has no download for Windows")))?;
        let by = if let Asked::Viewer(name, _) = asked { name } else { "somebody here" };
        crate::viewer_log!("update: Glide {version}, asked for by {by}");
        self.step(sys, UpdateStep::Downloading, 0, &version);
        let mut last = Instant::now();
        let zip = get::download(sys.net(), self.base.as_deref(), &version, file, &mut |p| {
            if last.elapsed() >= Duration::from_millis(500) {
                last = Instant::now();
                self.step(sys, UpdateStep::Downloading, p.min(99), &version);
            }
            !cancel.load(Ordering::SeqCst)
        })?;
        check_cancel()?;
        self.step(sys, UpdateStep::Downloading, 100, &version);
        let files = get::unpack(&zip, file)?;
        drop(zip);
        check_cancel()?;
        let text = self.memory().list;
        sys.prepare(&text, &list, &files, asked).map_err(|e| fail(UpdateStep::NoRoom, format!("can't put the new version next to this one: {e}")))?;
        drop(files);
        self.finish(sys, asked, cancel, &version).inspect_err(|_| sys.forget())
    }

    /// Everything is prepared: the restart, as soon as nobody uses Glide.
    fn finish(&self, sys: &dyn System, mut asked: &Asked, cancel: &AtomicBool, version: &str) -> Result<(), Failure> {
        let fail = |step, why: String| Failure { step, why };
        let in_use = || fail(UpdateStep::InUse, used().why);
        let mut wait = sys.in_use(asked);
        loop {
            if wait {
                if matches!(asked, Asked::Viewer(..)) {
                    return Err(in_use());
                }
                self.set(sys, Doing { step: Some(UpdateStep::Downloading), percent: 100, version: version.into(), waiting: true, ..Default::default() });
                let mut quiet = Instant::now();
                while quiet.elapsed() < self.quiet {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(in_use());
                    }
                    if std::mem::take(&mut self.inner().now) && !sys.in_use(&Asked::HereNow) {
                        asked = &Asked::HereNow;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200).min(self.quiet / 4));
                    if sys.in_use(asked) {
                        quiet = Instant::now();
                    }
                }
            }
            if cancel.load(Ordering::SeqCst) {
                return Err(in_use());
            }
            self.step(sys, UpdateStep::Restarting, 100, version);
            if sys.restart(asked).map_err(|e| fail(UpdateStep::NoRoom, format!("the update can't start: {e}")))? {
                return Ok(());
            }
            // "Close them now" applies once. Don't close windows opened after that attempt.
            if *asked == Asked::HereNow {
                asked = &Asked::Here;
            }
            wait = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::memory::tests::Kept;
    use super::super::tests::{Signer, Web};
    use super::super::zip;
    use super::*;
    use std::sync::atomic::AtomicU32;

    struct Fake<'a> {
        updater: &'a Updater,
        signer: Signer,
        web: Web,
        steps: Mutex<Vec<(UpdateStep, bool)>>,
        /// In use for so many questions.
        used: AtomicU32,
        full: bool,
        restart_error: Option<&'static str>,
        prepared: Mutex<Option<String>>,
        /// In use once it is prepared.
        late: Mutex<bool>,
        restarted: AtomicBool,
        windows_closed: AtomicBool,
        /// Somebody comes at the last moment, so many times.
        surprises: AtomicU32,
        /// Somebody here cancels while it is prepared.
        cancels: Mutex<bool>,
        /// Cancel on receiving this progress report.
        cancel_at: Option<(UpdateStep, u8)>,
    }

    impl System for Fake<'_> {
        fn net(&self) -> &dyn Net {
            &self.web
        }
        fn keys(&self) -> Keys {
            self.signer.keys.clone()
        }
        fn in_use(&self, asked: &Asked) -> bool {
            if *self.late.lock().unwrap() && self.prepared.lock().unwrap().is_some() {
                return true;
            }
            *asked != Asked::HereNow && self.used.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
        }
        fn prepare(&self, text: &str, list: &List, files: &[(Member, Vec<u8>)], _: &Asked) -> std::io::Result<()> {
            assert_eq!(super::super::list::open(text.as_bytes(), &self.signer.keys).as_ref(), Ok(list), "the helper gets the signed text");
            if self.full {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            *self.prepared.lock().unwrap() = Some(format!("{} {}", list.version, files.len()));
            if *self.cancels.lock().unwrap() {
                self.updater.cancel();
            }
            Ok(())
        }
        fn restart(&self, asked: &Asked) -> std::io::Result<bool> {
            if let Some(why) = self.restart_error {
                return Err(std::io::Error::other(why));
            }
            if self.surprises.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                return Ok(false);
            }
            self.windows_closed.store(*asked == Asked::HereNow, Ordering::SeqCst);
            self.restarted.store(true, Ordering::SeqCst);
            Ok(true)
        }
        fn forget(&self) {
            assert!(self.prepared.lock().unwrap().take().is_some());
        }
        fn changed(&self) {
            let d = self.updater.doing();
            if let Some(s) = d.step {
                self.steps.lock().unwrap().push((s, d.waiting));
                if self.cancel_at == Some((s, d.percent)) {
                    self.updater.cancel();
                }
            }
        }
    }

    fn updater(running: &str) -> Updater {
        Updater { quiet: Duration::from_millis(40), ..Updater::new(None, running, &Keys::default(), 0) }
    }

    fn fake(u: &Updater) -> Fake<'_> {
        let signer = Signer::new();
        let zip = zip::tests::make(&[("Glide.exe", b"new", true)]);
        let web = Web::default()
            .with(&get::latest(&signer.keys, None), signer.list("1.2.0", super::super::now(), &zip, &[("Glide.exe", b"new")]))
            .with("https://github.com/sudoBrandino/glide/releases/download/v1.2.0/Glide-1.2.0-windows-x64.zip", zip);
        Fake { updater: u, signer, web, steps: Default::default(), used: AtomicU32::new(0), full: false, restart_error: None, prepared: Default::default(), late: Default::default(), restarted: AtomicBool::new(false), windows_closed: AtomicBool::new(false), surprises: AtomicU32::new(0), cancels: Default::default(), cancel_at: None }
    }

    fn laptop() -> Asked {
        Asked::Viewer("Laptop".into(), "key".into())
    }

    fn last(f: &Fake) -> UpdateStep {
        f.steps.lock().unwrap().last().unwrap().0
    }

    use UpdateStep::*;

    #[test]
    fn looks_downloads_and_restarts() {
        let u = updater("1.1.0");
        let f = fake(&u);
        assert!(u.look(&f, true));
        assert_eq!((u.newer(true).unwrap().version.as_str(), u.doing()), ("1.2.0", Doing::default()));
        u.install(&f, Asked::Here);
        assert_eq!(*f.steps.lock().unwrap(), [(Looking, false), (Looking, false), (Downloading, false), (Downloading, false), (Restarting, false)]);
        assert_eq!(f.prepared.lock().unwrap().as_deref(), Some("1.2.0 1"));
        assert!(f.restarted.load(Ordering::SeqCst));
        u.install(&f, Asked::Here);
        assert_eq!(f.steps.lock().unwrap().len(), 5, "one at a time");
    }

    #[test]
    fn a_failed_daily_check_does_not_announce_a_cached_release() {
        let u = updater("1.1.0");
        let mut f = fake(&u);
        assert!(u.look(&f, true));
        f.web = Web::default();
        assert!(!u.look(&f, true));
        assert_eq!(u.newer(true).unwrap().version, "1.2.0");
        assert_eq!(u.doing(), Doing::default());
    }

    #[test]
    fn cancelled_before_staging() {
        for at in [(Looking, 0), (Downloading, 0), (Downloading, 100)] {
            let u = updater("1.1.0");
            let f = Fake { cancel_at: Some(at), ..fake(&u) };
            u.install(&f, Asked::Here);
            assert_eq!(u.doing(), Doing::default());
            assert!(u.inner().refused.is_some());
            assert!(!f.restarted.load(Ordering::SeqCst));
            assert!(f.prepared.lock().unwrap().is_none());
            assert_eq!(last(&f), at.0);
        }
    }

    #[test]
    fn nothing_newer() {
        let u = updater("1.2.0");
        let f = fake(&u);
        u.look(&f, false);
        assert_eq!(last(&f), Current);
        u.install(&f, laptop());
        assert_eq!(last(&f), Current);
        assert!(!f.restarted.load(Ordering::SeqCst) && u.newer(true).is_none());
        u.dismiss();
        assert_eq!(u.doing(), Doing::default());
    }

    #[test]
    fn never_while_somebody_uses_it() {
        // A viewer is refused at once.
        let u = updater("1.1.0");
        let f = fake(&u);
        f.used.store(1, Ordering::SeqCst);
        u.install(&f, laptop());
        assert_eq!((last(&f), f.prepared.lock().unwrap().is_none()), (InUse, true));
        // And may try again soon: that isn't a failure of the update.
        u.install(&f, laptop());
        assert_eq!(last(&f), Restarting);

        // Somebody here waits, and a session that comes back in between counts as one.
        let u = updater("1.1.0");
        let f = fake(&u);
        f.used.store(9, Ordering::SeqCst);
        u.install(&f, Asked::Here);
        let steps = f.steps.lock().unwrap().clone();
        assert!(steps.contains(&(Downloading, true)), "{steps:?}");
        assert_eq!((f.used.load(Ordering::SeqCst), steps.last().unwrap().0), (0, Restarting));

        // Waiting can be cancelled.
        let u = updater("1.1.0");
        let f = fake(&u);
        f.used.store(u32::MAX, Ordering::SeqCst);
        std::thread::scope(|s| {
            s.spawn(|| u.install(&f, Asked::Here));
            while !u.doing().waiting {
                std::thread::sleep(Duration::from_millis(5));
            }
            u.cancel();
        });
        assert!(!f.restarted.load(Ordering::SeqCst));
        assert_eq!(u.doing(), Doing::default());
        assert!(f.prepared.lock().unwrap().is_none(), "nothing of it stays");

        // Somebody came while it was downloaded: the viewer hears that, and nothing stays.
        let u = updater("1.1.0");
        let f = fake(&u);
        *f.late.lock().unwrap() = true;
        u.install(&f, laptop());
        assert_eq!((last(&f), f.prepared.lock().unwrap().is_none(), f.restarted.load(Ordering::SeqCst)), (InUse, true, false));
        // Another download would be for nothing: the same answer for a while, unless somebody here asks.
        *f.late.lock().unwrap() = false;
        for _ in 0..3 {
            u.install(&f, laptop());
        }
        assert_eq!(f.steps.lock().unwrap().iter().filter(|s| s.0 == Looking).count(), 1);
        assert_eq!((last(&f), f.restarted.load(Ordering::SeqCst)), (InUse, false));
        u.install(&f, Asked::Here);
        assert!(f.restarted.load(Ordering::SeqCst));
    }

    /// Somebody here says no: other computers don't get it done by asking on and on.
    #[test]
    fn cancelled_for_an_hour() {
        for asked in [laptop(), Asked::Here] {
            let u = updater("1.1.0");
            let f = fake(&u);
            *f.cancels.lock().unwrap() = true;
            u.install(&f, asked.clone());
            assert_eq!((u.doing(), f.prepared.lock().unwrap().is_none()), (Doing::default(), true));
            assert_eq!(last(&f) == InUse, asked == laptop(), "the computer that asked hears it");
            *f.cancels.lock().unwrap() = false;
            let steps = f.steps.lock().unwrap().len();
            for _ in 0..3 {
                u.install(&f, laptop());
            }
            assert!(f.steps.lock().unwrap()[steps..].iter().all(|s| s.0 == InUse));
            let at = u.inner().refused.unwrap();
            u.inner().refused = Some(at - CANCELLED + 60);
            u.install(&f, laptop());
            assert_eq!((last(&f), f.restarted.load(Ordering::SeqCst)), (InUse, false));
            u.inner().refused = Some(at - CANCELLED);
            u.install(&f, laptop());
            assert!(f.restarted.load(Ordering::SeqCst));
        }
        // Somebody here changes their mind, and that counts for the others too.
        let u = updater("1.1.0");
        let mut f = fake(&u);
        *f.cancels.lock().unwrap() = true;
        u.install(&f, laptop());
        *f.cancels.lock().unwrap() = false;
        f.full = true;
        u.install(&f, Asked::Here);
        assert_eq!((last(&f), u.inner().refused), (NoRoom, None));
    }

    /// The settings can't be opened when Glide starts, but could be replaced. What they say is never lost,
    /// and nothing is done as if they said nothing.
    #[cfg(unix)]
    #[test]
    fn settings_that_cant_be_read_for_a_moment() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("glide-unread-{}", std::process::id()));
        let p = d.join("updates.json");
        let rights = |mode| std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        let read = || Memory::read(&p, Duration::ZERO).unwrap();
        let signer = Signer::new();
        let now = super::super::now();
        let mut before = Memory { look: Some(false), withdrawn: vec!["a key".into()], ..Default::default() };
        before.take(&signer.list("1.2.0", now, b"zip", &[("Glide.exe", b"new")]), &signer.keys, "1.1.0", now).unwrap();
        for ended in [false, true] {
            before.save(&p).unwrap();
            rights(0);
            if std::fs::read(&p).is_ok() {
                return; // The administrator may read everything.
            }
            let u = Updater { quiet: Duration::from_millis(40), ..Updater::new(Some(Store::new(p.clone(), Kept::default())), "1.1.0", &signer.keys, now) };
            let mut f = fake(&u);
            assert!(!u.memory().from_viewers(), "other computers can't update it meanwhile");
            assert!(u.remember(|m| m.look = Some(true)).is_err());
            // Nobody is asked: which keys count isn't known.
            let web = std::mem::take(&mut f.web);
            u.install(&f, Asked::Here);
            assert_eq!((last(&f), u.doing().why.as_str(), u.newer(true)), (NoRoom, UNREAD, None));
            f.web = web;
            let news = News { version: "1.1.0".into(), by: Some("Laptop".into()), at: 7, ..Default::default() };
            if ended {
                assert!(u.ended(news.clone()).is_err());
                assert_eq!(u.memory().news.as_ref(), Some(&news), "it is said all the same");
            }

            rights(0o600);
            assert_eq!(read(), before, "nothing was saved over it");
            assert_eq!(u.newer(true).unwrap().version, "1.2.0", "now they are read");
            let mut now = before.clone();
            now.news = ended.then_some(news);
            assert_eq!((u.memory(), read()), (now.clone(), now.clone()));
            u.remember(|m| m.look = Some(true)).unwrap();
            assert_eq!(read(), Memory { look: Some(true), ..now });
            u.install(&f, Asked::Here);
            assert!(f.restarted.load(Ordering::SeqCst));
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn somebody_comes_at_the_last_moment() {
        let u = updater("1.1.0");
        let f = fake(&u);
        f.surprises.store(2, Ordering::SeqCst);
        u.install(&f, Asked::Here);
        let steps: Vec<_> = f.steps.lock().unwrap().iter().map(|s| s.0).collect();
        assert_eq!(steps[1..], [Downloading, Downloading, Restarting, Downloading, Restarting, Downloading, Restarting], "it waits again");
        assert!(f.restarted.load(Ordering::SeqCst));

        let u = updater("1.1.0");
        let f = fake(&u);
        f.surprises.store(1, Ordering::SeqCst);
        u.install(&f, laptop());
        assert_eq!((last(&f), f.prepared.lock().unwrap().is_none(), f.restarted.load(Ordering::SeqCst)), (InUse, true, false));
    }

    /// The daily look, "Look now", Install, and a viewer that asks: with none of the project's keys, or
    /// with one alone, nobody is asked for anything and nothing changes.
    #[test]
    fn without_both_keys_nothing_happens() {
        struct Off<'a>(&'a Updater, Keys, Mutex<Vec<UpdateStep>>);
        impl System for Off<'_> {
            fn net(&self) -> &dyn Net {
                &super::super::tests::NoWeb
            }
            fn keys(&self) -> Keys {
                self.1.clone()
            }
            fn in_use(&self, _: &Asked) -> bool {
                false
            }
            fn prepare(&self, _: &str, _: &List, _: &[(Member, Vec<u8>)], _: &Asked) -> std::io::Result<()> {
                panic!("prepared");
            }
            fn restart(&self, _: &Asked) -> std::io::Result<bool> {
                panic!("restarted");
            }
            fn forget(&self) {
                panic!("nothing was prepared");
            }
            fn changed(&self) {
                self.2.lock().unwrap().extend(self.0.doing().step);
            }
        }
        for keys in [Keys::default(), Keys::parse_pairs(Signer::new().text.lines().next().unwrap())] {
            let u = updater("1.1.0");
            let f = Off(&u, keys, Mutex::default());
            u.look(&f, true);
            u.look(&f, false);
            u.install(&f, Asked::Here);
            u.install(&f, Asked::HereNow);
            assert_eq!((u.doing(), f.2.lock().unwrap().len()), (Doing::default(), 0));
            u.install(&f, laptop());
            assert_eq!(*f.2.lock().unwrap(), [Refused]);
            assert_eq!(u.memory(), Memory::default());
        }
    }

    /// Asking again and again costs this computer one look, not one for each time.
    #[test]
    fn a_viewer_that_keeps_asking() {
        let u = updater("1.2.0");
        let mut f = fake(&u);
        u.install(&f, laptop());
        f.web = Web::default();
        for n in 2..5 {
            assert!(u.answer(&f, &laptop()));
            assert_eq!(f.steps.lock().unwrap().iter().filter(|s| s.0 == Current).count(), n, "it is told every time");
        }
        u.inner().ended = None;
        u.install(&f, laptop());
        assert_eq!(last(&f), Unchecked, "and later Glide looks again");
    }

    #[test]
    fn a_viewer_cant_start_what_just_failed() {
        let u = updater("1.1.0");
        let f = fake(&u);
        let news = |at| News { version: "1.2.0".into(), why: Some("it didn't start".into()), at, ..Default::default() };
        u.ended(news(super::super::now())).unwrap();
        u.install(&f, laptop());
        assert_eq!((last(&f), f.prepared.lock().unwrap().is_none(), u.doing().version.as_str()), (WentBack, true, "1.2.0"));
        // Somebody here can, and the day after the other computer too.
        u.install(&f, Asked::Here);
        assert!(f.restarted.load(Ordering::SeqCst));
        let u = updater("1.1.0");
        let f = fake(&u);
        u.ended(news(super::super::now() - 90_000)).unwrap();
        u.install(&f, laptop());
        assert!(f.restarted.load(Ordering::SeqCst));
    }

    /// The spare key's list puts a mistake right, also when that list itself is refused as old.
    #[test]
    fn a_withdrawn_version_is_not_offered() {
        let u = updater("1.1.0");
        let mut f = fake(&u);
        u.look(&f, true);
        assert!(u.newer(true).is_some());
        f.web = Web::default().with(&get::latest(&f.signer.keys, None), Signer::spare().list("1.0.0", 100, b"zip", &[("Glide.exe", b"new")]));
        u.look(&f, false);
        assert_eq!((last(&f), u.newer(false), u.memory().withdrawn.len()), (Unchecked, None, 1));
    }

    /// And it stays that way: without the settings file, with an older one, and while the second place
    /// can't be read nothing is looked for.
    #[test]
    fn a_withdrawn_key_stays_withdrawn() {
        let d = std::env::temp_dir().join(format!("glide-withdrawn-{}", std::process::id()));
        let p = d.join("updates.json");
        let (kept, signer) = (Kept::default(), Signer::new());
        let new = || Updater { quiet: Duration::from_millis(40), ..Updater::new(Some(Store::new(p.clone(), kept.clone())), "1.1.0", &signer.keys, super::super::now()) };
        let u = new();
        let mut f = fake(&u);
        u.look(&f, true);
        assert!(u.newer(true).is_some());
        let before = std::fs::read(&p).unwrap();
        f.web = Web::default().with(&get::latest(&f.signer.keys, None), Signer::spare().list("1.0.0", 100, b"zip", &[("Glide.exe", b"new")]));
        u.look(&f, false);
        assert_eq!(kept.0.lock().unwrap().as_ref().unwrap().len(), 1);
        for text in [None, Some(before)] {
            match text {
                Some(t) => std::fs::write(&p, t).unwrap(),
                None => std::fs::remove_file(&p).unwrap(),
            }
            let u = new();
            let mut f = fake(&u);
            assert!(u.newer(false).is_none());
            u.install(&f, Asked::Here);
            assert_eq!((last(&f), f.restarted.load(Ordering::SeqCst), u.memory().withdrawn.len()), (Unchecked, false, 1));
            f.web = Web::default();
            let had = kept.0.lock().unwrap().take();
            let u = new();
            u.install(&Fake { updater: &u, ..f }, Asked::Here);
            assert_eq!((u.doing().step, u.doing().why.as_str(), u.memory().from_viewers()), (Some(NoRoom), UNREAD, false));
            *kept.0.lock().unwrap() = had;
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn close_them_now() {
        let u = updater("1.1.0");
        let f = fake(&u);
        f.used.store(u32::MAX, Ordering::SeqCst);
        std::thread::scope(|s| {
            s.spawn(|| u.install(&f, Asked::Here));
            while !u.doing().waiting {
                std::thread::sleep(Duration::from_millis(5));
            }
            u.now();
        });
        assert!(f.restarted.load(Ordering::SeqCst) && f.windows_closed.load(Ordering::SeqCst));
    }

    #[test]
    fn a_failed_restart_reports_why_and_discards_the_staged_update() {
        let u = updater("1.1.0");
        let f = Fake { restart_error: Some("Windows couldn’t save the update for the next sign-in"), ..fake(&u) };
        u.install(&f, Asked::Here);
        assert_eq!(last(&f), NoRoom);
        assert_eq!(u.doing().why, "the update can't start: Windows couldn’t save the update for the next sign-in");
        assert!(!f.restarted.load(Ordering::SeqCst));
        assert!(f.prepared.lock().unwrap().is_none());
    }

    #[test]
    fn a_failure_changes_nothing() {
        let u = updater("1.1.0");
        let mut f = fake(&u);
        f.full = true;
        u.install(&f, laptop());
        assert_eq!((last(&f), f.restarted.load(Ordering::SeqCst)), (NoRoom, false));
        // The same answer for a while, without another download.
        f.full = false;
        u.install(&f, laptop());
        assert_eq!((last(&f), f.restarted.load(Ordering::SeqCst)), (NoRoom, false));
        // Somebody here can try at once.
        u.install(&f, Asked::Here);
        assert!(f.restarted.load(Ordering::SeqCst));

        let u = updater("1.1.0");
        let mut f = fake(&u);
        f.web = Web::default().with(&get::latest(&f.signer.keys, None), f.signer.list("1.2.0", 100, b"zip", &[("Glide.exe", b"new")]));
        u.install(&f, Asked::Here);
        assert_eq!((last(&f), f.restarted.load(Ordering::SeqCst)), (BadDownload, false));
        f.web = Web::default();
        u.install(&f, Asked::Here);
        assert_eq!(last(&f), Unchecked);
    }

    #[test]
    fn a_version_that_failed_is_not_offered_again() {
        let u = updater("1.1.0");
        let f = fake(&u);
        u.look(&f, true);
        let failed = |at| News { version: "1.2.0".into(), why: Some("it didn't start".into()), at, ..Default::default() };
        u.ended(failed(super::super::now())).unwrap();
        assert!(u.newer(true).is_none() && u.newer(false).is_some());
        u.ended(failed(super::super::now() - 4 * 86400)).unwrap();
        assert!(u.newer(true).is_some(), "but after some days");
        u.ended(News { version: "1.2.0".into(), ..Default::default() }).unwrap();
        assert!(u.newer(true).is_some());
    }
}

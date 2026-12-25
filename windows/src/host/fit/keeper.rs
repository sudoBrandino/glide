//! Fits the display for the length of a session and puts everything back afterwards. One keeper per
//! host process owns that, not the session: a session that dies takes nothing with it.
//!
//! - What there was is written to a file before the first change, so the next start of Glide can put
//!   it back after a crash.
//! - After a session the display keeps what it has for `KEEP`: a viewer that comes back at once finds
//!   everything as it was, without another switch.
//! - Putting back that fails or has to wait (a full-screen game) is tried again. For a monitor that
//!   isn't connected it waits until that one is there again.

use super::{choose, is_pref, Look, Setting, ViewerScreen};
use crate::host::log;
use crate::protocol::{DISPLAY_PREF_AUTOMATIC, DISPLAY_PREF_MANUAL};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// After the viewer left (or a crash) everything stays for this long, in case it comes back.
const KEEP: Duration = Duration::from_secs(10);
/// Putting back that didn't work is tried again after this long.
const RETRY: Duration = Duration::from_secs(3);
/// Windows are where they end up this long after a switch.
const SETTLE: Duration = Duration::from_millis(1500);
/// How often the keeper looks after a display that is fitted.
const LOOK_AFTER: Duration = Duration::from_millis(500);
/// A session waits this long for the viewer to say what its screen is like before it shows anything,
/// so that the picture doesn't change its size right after it appeared.
const FIRST_WAIT: Duration = Duration::from_millis(250);
/// A viewer that hasn't said it after this long doesn't know how.
const SAYS_NOTHING: Duration = Duration::from_secs(3);
/// The viewer's screen has to be the same for this long (a tablet being turned).
const CALM: Duration = Duration::from_secs(3);
/// Without a picture for this long after a switch, everything goes back.
const NO_PICTURE: Duration = Duration::from_secs(6);
/// Somebody who used the computer this short a time ago is still there.
const JUST_USED: Duration = Duration::from_secs(60);

/// What the platform does for the keeper. All calls come one after the other.
pub trait Fitter: Send {
    /// Every switch turns a real monitor dark for a moment.
    fn flashes(&self) -> bool;
    /// The display `device` (None = this computer has none) and what it can do.
    fn look(&mut self, device: Option<&str>) -> Option<Look>;
    /// Everything `undo` needs, before the first change.
    fn save(&mut self, device: Option<&str>, look: &Look) -> Result<Value, String>;
    /// Sets the display to `to`, from its own state or from what an earlier call set. After an error
    /// comes `undo`.
    fn switch(&mut self, kept: &mut Value, to: &Setting) -> Result<(), String>;
    /// `SETTLE` after a switch.
    fn settled(&mut self, _kept: &mut Value) {}
    /// Now and then while the display is fitted.
    fn hold(&mut self, _kept: &mut Value) {}
    /// The display still is as `switch` left it. False = somebody changed it by hand.
    fn ours(&mut self, kept: &Value) -> bool;
    fn undo(&mut self, kept: &mut Value) -> Undo;
    /// `kept` is from an earlier run of Glide that ended without `undo`.
    fn adopt(&mut self, _kept: &Value) {}
    /// The desktop is up and answers. False = ask again soon.
    fn ready(&mut self) -> bool {
        true
    }
    /// Not now, but in a few seconds. Nothing waits for that: it is asked again soon.
    fn later(&mut self) -> bool {
        false
    }
    /// A full-screen game or a presentation runs, which a switch would disturb.
    fn full_screen(&mut self) -> bool;
    /// Somebody uses this computer, or did a moment ago. `remote`: how long ago the viewer last did
    /// something, which looks the same to the system.
    fn somebody_here(&mut self, remote: Option<Duration>) -> bool;
    /// Somebody sat down at this computer and needs what the session took from its monitor.
    fn wanted_back(&mut self, _remote: Option<Duration>) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Undo {
    Done,
    /// Not possible now.
    Later(String),
    /// The monitor isn't connected.
    Missing,
}

/// The viewer's input counts at the desktop up to this much later.
const LATE: Duration = Duration::from_secs(3);

/// Last input `idle` ago, the viewer's last `remote` ago: was it somebody at this computer?
pub fn used_here(idle: Duration, remote: Option<Duration>) -> bool {
    idle < JUST_USED && remote.is_none_or(|r| r > idle + LATE)
}

/// When the viewer last did something, in ms after `clock`; 0 = never.
static REMOTE_INPUT: AtomicU64 = AtomicU64::new(0);

fn clock() -> Instant {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Glide is about to pass on input, or makes some itself.
pub fn note_remote_input() {
    REMOTE_INPUT.store(clock().elapsed().as_millis() as u64 + 1, Ordering::SeqCst);
}

pub fn since_remote_input() -> Option<Duration> {
    let at = REMOTE_INPUT.load(Ordering::SeqCst).checked_sub(1)?;
    Some(clock().elapsed().saturating_sub(Duration::from_millis(at)))
}

/// A display that Glide changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Fitted {
    /// Before Glide changed it.
    look: Look,
    to: Setting,
    kept: Value,
}

/// The file.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    fitted: Option<Fitted>,
    /// To be put back when it's possible.
    waiting: Vec<Fitted>,
    /// Displays that showed no picture after a switch: Automatic leaves them alone.
    refused: Vec<String>,
}

struct Inner {
    fitter: Box<dyn Fitter>,
    file: Option<PathBuf>,
    record: Record,
    session: Option<u64>,
    /// Somebody at this computer took the display back: Automatic leaves it alone in this session.
    hands_off: bool,
    settle_at: Option<Instant>,
    undo_at: Option<Instant>,
    retry_at: Option<Instant>,
    /// The last reason why putting back had to wait, for the log.
    why_later: Option<String>,
}

pub struct Keeper {
    inner: Mutex<Inner>,
    wake: Condvar,
    pref: u8,
}

/// The one that `Keeper::start` made.
static RUNNING: std::sync::OnceLock<Arc<Keeper>> = std::sync::OnceLock::new();

/// Glide ends: puts everything back now.
pub fn finish() {
    if let Some(k) = RUNNING.get() {
        k.finish();
    }
}

impl Keeper {
    /// `file`: where the state is kept; also finishes what an earlier run left there. `pref`: what a
    /// session starts with.
    pub fn start(fitter: Box<dyn Fitter>, file: Option<PathBuf>, pref: u8) -> Arc<Keeper> {
        let k = Keeper::new(fitter, file, pref);
        let _ = RUNNING.set(k.clone());
        let weak = Arc::downgrade(&k);
        let _ = std::thread::Builder::new().name("display keeper".into()).spawn(move || {
            while let Some(k) = weak.upgrade() {
                let mut inner = k.lock();
                let busy = inner.tick();
                // Without anything to look after it only checks now and then whether the keeper is gone.
                let wait = if busy { LOOK_AFTER } else { Duration::from_secs(30) };
                drop(k.wake.wait_timeout(inner, wait));
            }
        });
        k
    }

    fn new(fitter: Box<dyn Fitter>, file: Option<PathBuf>, pref: u8) -> Arc<Keeper> {
        let record = file.as_deref().map(read).unwrap_or_default();
        let mut inner = Inner { fitter, file, record, session: None, hands_off: false, settle_at: None, undo_at: None, retry_at: None, why_later: None };
        if let Some(f) = &inner.record.fitted {
            log("the display still has the mode of a session that never ended properly; putting it back");
            inner.fitter.adopt(&f.kept);
            inner.undo_at = Some(Instant::now() + KEEP);
        }
        if !inner.record.waiting.is_empty() {
            inner.retry_at = Some(Instant::now());
        }
        Arc::new(Keeper { inner: Mutex::new(inner), wake: Condvar::new(), pref })
    }

    /// What a session starts with.
    pub fn pref(&self) -> u8 {
        self.pref
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A session begins, of a viewer that may change things here. `view`: the size it asked for.
    pub fn session(self: &Arc<Self>, id: u64, view: Option<(u32, u32)>) -> SessionFit {
        let mut i = self.lock();
        i.session = Some(id);
        i.hands_off = false;
        i.undo_at = None;
        let flashes = i.fitter.flashes();
        drop(i);
        let now = Instant::now();
        SessionFit { keeper: self.clone(), id, pref: self.pref, view, screen: None, calm_at: None, started: now, decided: None, again: false, flashes, hold: false, unseen_since: None, later: false }
    }

    fn finish(&self) {
        for _ in 0..4 {
            let mut i = self.lock();
            i.undo_all();
            if i.record.fitted.is_none() {
                return;
            }
            drop(i);
            std::thread::sleep(Duration::from_millis(400));
        }
        log("the display couldn't be put back now; Glide does it at its next start");
    }
}

fn read(file: &std::path::Path) -> Record {
    match std::fs::read(file) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
            log(&format!("{} can't be read ({e}); ignoring it", file.display()));
            Record::default()
        }),
        Err(_) => Record::default(),
    }
}

impl Inner {
    fn store(&self) -> Result<(), String> {
        let Some(file) = &self.file else { return Ok(()) };
        if self.record == Record::default() {
            return match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let bytes = serde_json::to_vec_pretty(&self.record).map_err(|e| e.to_string())?;
        crate::host::trust::replace_private(file, &bytes).map_err(|e| format!("{}: {e}", file.display()))
    }

    fn store_or_log(&self) {
        if let Err(e) = self.store() {
            log(&format!("the display's state couldn't be written down: {e}"));
        }
    }

    /// What is due. True = there is still something to look after.
    fn tick(&mut self) -> bool {
        let now = Instant::now();
        let due = |t: Option<Instant>| t.is_some_and(|t| now >= t);
        if due(self.settle_at) {
            self.settle_at = None;
            if let Some(f) = &mut self.record.fitted {
                self.fitter.settled(&mut f.kept);
                self.store_or_log();
            }
        }
        if self.record.fitted.is_some() && self.session.is_some() && self.fitter.wanted_back(since_remote_input()) {
            log("somebody uses this computer; its monitor gets its content back");
            self.hands_off = true;
            self.undo_all();
            // Not all of it worked: again, also when they stop using it.
            self.undo_at = self.record.fitted.is_some().then(|| now + RETRY);
        }
        let later = self.record != Record::default() && self.fitter.later();
        if let Some(f) = self.record.fitted.as_mut().filter(|_| self.session.is_some() && self.undo_at.is_none() && !later) {
            self.fitter.hold(&mut f.kept);
        }
        if due(self.undo_at) && !later {
            if self.fitter.flashes() && self.fitter.full_screen() {
                self.later("a full-screen program runs".into());
                self.undo_at = Some(now + RETRY);
            } else {
                self.undo_all();
                self.undo_at = self.record.fitted.is_some().then(|| now + RETRY);
            }
        }
        if due(self.retry_at) && !later {
            let mut left = std::mem::take(&mut self.record.waiting);
            let before = left.len();
            left.retain_mut(|f| self.fitter.undo(&mut f.kept) != Undo::Done);
            self.record.waiting = left;
            if self.record.waiting.len() != before {
                self.store_or_log();
            }
            self.retry_at = (!self.record.waiting.is_empty()).then(|| now + RETRY);
        }
        self.settle_at.is_some() || self.undo_at.is_some() || self.retry_at.is_some() || self.record.fitted.is_some()
    }

    fn later(&mut self, why: String) {
        if self.why_later.as_deref() != Some(&why) {
            log(&format!("the display's own mode has to wait: {why}"));
            self.why_later = Some(why);
        }
    }

    /// Puts the fitted display back, if that is possible now.
    fn undo_all(&mut self) {
        let Some(mut f) = self.record.fitted.take() else { return };
        // Else this was done `SETTLE` after the switch.
        if self.settle_at.take().is_some() {
            self.fitter.settled(&mut f.kept);
        }
        match self.fitter.undo(&mut f.kept) {
            Undo::Done => {
                log("the display has its own mode again");
                self.why_later = None;
            }
            Undo::Later(e) => {
                self.later(e);
                self.record.fitted = Some(f);
            }
            Undo::Missing => {
                log("the fitted display isn't connected any more; it gets its own mode back when it is");
                self.record.waiting.retain(|w| w.look.id != f.look.id);
                self.record.waiting.push(f);
                self.retry_at = Some(Instant::now() + RETRY);
            }
        }
        self.store_or_log();
    }

    /// Changes the display: `to` None = back to its own mode.
    fn apply(&mut self, device: Option<&str>, look: Look, to: Option<Setting>) -> Result<(), String> {
        if self.record.fitted.as_ref().is_some_and(|f| f.look.id != look.id || to.is_none()) {
            self.undo_all();
            if let Some(f) = self.record.fitted.take_if(|f| f.look.id != look.id) {
                self.record.waiting.push(f);
                self.retry_at = Some(Instant::now() + RETRY);
            }
        }
        let Some(to) = to else { return Ok(()) };
        // It went away fitted, came back and is needed again: what it was like before still counts.
        if let Some(n) = self.record.waiting.iter().position(|f| f.look.id == look.id) {
            self.record.fitted = Some(self.record.waiting.remove(n));
        }
        if self.record.fitted.is_none() {
            let kept = self.fitter.save(device, &look)?;
            self.record.fitted = Some(Fitted { look, to, kept });
        }
        // On disk before anything changes.
        if let Err(e) = self.store() {
            self.record.fitted = None;
            return Err(format!("what it was like can't be written down ({e})"));
        }
        let f = self.record.fitted.as_mut().expect("set above");
        f.to = to;
        let r = self.fitter.switch(&mut f.kept, &to);
        self.settle_at = Some(Instant::now() + SETTLE);
        // What couldn't be put back before is meant to be like this again.
        self.undo_at = None;
        self.store_or_log();
        if r.is_err() {
            self.undo_all();
            self.undo_at = self.record.fitted.is_some().then(|| Instant::now() + RETRY);
        }
        r
    }
}

/// What a decision was made for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Asked {
    display: Option<u32>,
    /// The viewer's choice, whether it counted then or not (`hold`).
    pref: u8,
    screen: Option<ViewerScreen>,
}

/// A change to be made, from `SessionFit::plan`.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    device: Option<String>,
    look: Look,
    to: Option<Setting>,
}

/// One session's side. Dropping it ends the session: the display goes back after `KEEP`.
pub struct SessionFit {
    keeper: Arc<Keeper>,
    id: u64,
    pref: u8,
    view: Option<(u32, u32)>,
    screen: Option<ViewerScreen>,
    /// The viewer's screen changed and may change again before this.
    calm_at: Option<Instant>,
    started: Instant,
    decided: Option<Asked>,
    /// The viewer chose something since.
    again: bool,
    flashes: bool,
    /// Several displays are shown, all as they are: the preference doesn't count.
    hold: bool,
    /// Switched, without a picture since.
    unseen_since: Option<Instant>,
    /// Something new has to wait for the platform (`Fitter::later`).
    later: bool,
}

impl SessionFit {
    /// The preference that holds.
    pub fn pref(&self) -> u8 {
        if self.hold { DISPLAY_PREF_MANUAL } else { self.pref }
    }

    /// Several displays are shown from now on, or one again. A fitted display among them would be shown in a
    /// shape it doesn't have on the desk, next to others that push it around. The preference stays for later.
    pub fn hold(&mut self, on: bool) {
        if self.hold != on {
            (self.hold, self.again, self.calm_at) = (on, true, None);
        }
    }

    pub fn held(&self) -> bool {
        self.hold && !self.later
    }

    /// Nothing can be changed at the moment.
    pub fn later(&self) -> bool {
        self.keeper.lock().fitter.later()
    }

    /// SetDisplayPreference. False = not a choice there is, or not now.
    pub fn wish(&mut self, pref: u8) -> bool {
        if !is_pref(pref) || self.hold {
            return false;
        }
        self.pref = pref;
        self.again = true; // also when it's the same choice: it may have been in vain before
        true
    }

    /// The viewer's screen, from its ViewSize.
    pub fn viewer_screen(&mut self, s: ViewerScreen) {
        if self.screen != Some(s) {
            if self.screen.is_some() {
                self.calm_at = Some(Instant::now() + CALM);
            }
            self.screen = Some(s);
        }
    }

    /// Better wait for the viewer's screen before showing anything.
    pub fn should_wait(&self) -> bool {
        self.decided.is_none() && self.screen.is_none() && self.pref() == DISPLAY_PREF_AUTOMATIC && self.started.elapsed() < FIRST_WAIT
    }

    /// Whether `display` has to be changed now, and to what. `device` gives the platform's name of it.
    /// Asked all the time; it only thinks when something is new.
    pub fn plan(&mut self, display: Option<u32>, fps: u32, device: impl FnOnce() -> Option<String>) -> Option<Plan> {
        let now = Instant::now();
        if self.calm_at.is_some_and(|t| now < t) {
            return None;
        }
        self.calm_at = None;
        let asked = Asked { display, pref: self.pref, screen: self.screen };
        let same = self.decided.is_some_and(|d| {
            // A real monitor isn't switched again because the viewer's screen is another one now.
            let screen = d.screen == asked.screen || (self.flashes && d.screen.is_some());
            d.display == asked.display && !self.again && screen
        });
        if same || (self.screen.is_none() && self.pref() == DISPLAY_PREF_AUTOMATIC && self.started.elapsed() < SAYS_NOTHING) {
            return None;
        }
        self.later = self.later();
        if self.later || !self.keeper.lock().fitter.ready() {
            self.calm_at = Some(now + LOOK_AFTER);
            return None;
        }
        let before = self.decided.replace(asked);
        self.again = false;
        let pref = self.pref();
        let automatic = pref == DISPLAY_PREF_AUTOMATIC;
        let device = device();
        let mut i = self.keeper.lock();
        let i = &mut *i;
        let seen = i.fitter.look(device.as_deref())?;
        let fitted = i.record.fitted.as_ref().filter(|f| f.look.id == seen.id);
        let look = fitted.map_or(seen, |f| f.look.clone());
        let by_hand = fitted.is_some_and(|f| !i.fitter.ours(&f.kept));
        if automatic {
            if by_hand {
                log(&format!("session {}: the display's mode was changed by hand; leaving it", self.id));
                i.hands_off = true;
            }
            if i.hands_off {
                return None;
            }
        }
        // Without the viewer's own word, a choice is made for the size it asked for.
        let screen = self.screen.or_else(|| self.view.filter(|_| !automatic || look.now.is_none()).map(|(w, h)| ViewerScreen { w, h, scale: None }));
        // Without a monitor there has to be some picture.
        let screen = screen.or_else(|| look.now.is_none().then_some(ViewerScreen { w: 1920, h: 1080, scale: None }));
        let mut to = screen.and_then(|s| choose(&look, &s, pref, fps));
        // Neither this display nor another one has to change.
        if !by_hand && fitted.map(|f| f.to) == to && i.record.fitted.is_some() == fitted.is_some() {
            return None;
        }
        // Without a monitor there is nothing to leave alone.
        if automatic && fitted.is_none() && to.is_some() && look.now.is_some() {
            let why = if i.record.refused.contains(&look.id) {
                Some("it showed no picture after an earlier switch")
            } else if i.fitter.somebody_here(since_remote_input()) {
                Some("somebody uses this computer")
            } else {
                None
            };
            if let Some(why) = why {
                log(&format!("session {}: the display keeps its mode: {why}", self.id));
                to = None;
                i.record.fitted.as_ref()?; // another display to put back?
            }
        }
        if i.fitter.full_screen() {
            log(&format!("session {}: the display keeps its mode: a full-screen program runs", self.id));
            if let Some(b) = before {
                self.pref = b.pref;
                self.decided = Some(Asked { display, ..b });
            }
            return None;
        }
        Some(Plan { device, look, to })
    }

    /// Carries it out. Capture has to have ended.
    pub fn apply(&mut self, p: Plan) {
        let what = p.to.map_or("its own mode".into(), |s| format!("{}x{} at {} Hz, {} %", s.mode.w, s.mode.h, s.mode.mhz / 1000, s.scale * 5 / 6));
        log(&format!("session {}: the display gets {what}", self.id));
        let mut i = self.keeper.lock();
        match i.apply(p.device.as_deref(), p.look, p.to) {
            Ok(()) => self.unseen_since = p.to.map(|_| Instant::now()),
            Err(e) => log(&format!("session {}: the display couldn't be fitted: {e}", self.id)),
        }
        drop(i);
        self.keeper.wake.notify_all();
    }

    /// There is a picture.
    pub fn picture(&mut self) {
        if self.unseen_since.take().is_none() {
            return;
        }
        let mut i = self.keeper.lock();
        let Some(id) = i.record.fitted.as_ref().map(|f| f.look.id.clone()) else { return };
        let n = i.record.refused.len();
        i.record.refused.retain(|r| *r != id);
        if i.record.refused.len() != n {
            i.store_or_log();
        }
    }

    /// No picture can be expected now (the lock screen, a prompt).
    pub fn no_picture_expected(&mut self) {
        self.unseen_since = self.unseen_since.map(|_| Instant::now());
    }

    /// No picture came after the switch.
    pub fn failed(&self) -> bool {
        self.unseen_since.is_some_and(|t| t.elapsed() >= NO_PICTURE)
    }

    /// Switched, and no picture yet.
    pub fn unseen(&self) -> bool {
        self.unseen_since.is_some()
    }

    /// The last plan wasn't carried out.
    pub fn think_again(&mut self) {
        self.again = true;
    }

    /// Goes back to the display's own mode, and Automatic never switches it again.
    pub fn give_up(&mut self) {
        self.unseen_since = None;
        log(&format!("session {}: no picture since the display was fitted; it gets its own mode back and keeps it", self.id));
        let mut i = self.keeper.lock();
        if let Some(id) = i.record.fitted.as_ref().map(|f| f.look.id.clone()) {
            if !i.record.refused.contains(&id) {
                i.record.refused.push(id);
            }
            i.undo_all();
        }
    }
}

impl Drop for SessionFit {
    fn drop(&mut self) {
        let mut i = self.keeper.lock();
        if i.session == Some(self.id) {
            i.session = None;
            i.undo_at = i.record.fitted.is_some().then(|| Instant::now() + KEEP);
            drop(i);
            self.keeper.wake.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::switch::{tests::Fake, Switch};
    use super::*;
    use crate::host::fit::tests::mode;
    use crate::protocol::{DISPLAY_PREF_CRISP, DISPLAY_PREF_RETINA};

    const LAPTOP: ViewerScreen = ViewerScreen { w: 1920, h: 1080, scale: Some(120) };

    struct Test {
        pc: Fake,
        dir: PathBuf,
        keeper: Arc<Keeper>,
        next: u64,
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Test {
        fn new(name: &str) -> Test {
            let dir = std::env::temp_dir().join(format!("glide-fit-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let pc = Fake::new();
            Test { keeper: Test::keeper(&pc, &dir), pc, dir, next: 1 }
        }

        /// Without its thread: `pass` does what that does.
        fn keeper(pc: &Fake, dir: &std::path::Path) -> Arc<Keeper> {
            Keeper::new(Box::new(Switch(pc.clone())), Some(dir.join("display-restore.json")), DISPLAY_PREF_AUTOMATIC)
        }

        fn session(&mut self) -> SessionFit {
            self.next += 1;
            self.keeper.session(self.next, Some((800, 600)))
        }

        /// A viewer on a laptop connects and sees a picture.
        fn laptop(&mut self) -> SessionFit {
            let mut s = self.session();
            s.viewer_screen(LAPTOP);
            assert!(go(&mut s, 1));
            s.picture();
            s
        }

        /// Everything that waits is due now.
        fn pass(&self) {
            let mut i = self.keeper.lock();
            let now = Instant::now();
            i.settle_at = i.settle_at.map(|_| now);
            i.undo_at = i.undo_at.map(|_| now);
            i.retry_at = i.retry_at.map(|_| now);
            i.tick();
        }

        fn main(&self) -> (u32, u32) {
            let m = &self.pc.pc().monitors[0];
            (m.mode.w, m.scale * 5 / 6)
        }

        fn file(&self) -> bool {
            self.dir.join("display-restore.json").exists()
        }
    }

    /// What the video loop does. True = something changed.
    fn go(s: &mut SessionFit, display: u32) -> bool {
        match s.plan(Some(display), 60, || Some(format!("DISPLAY{display}"))) {
            Some(p) => {
                s.apply(p);
                true
            }
            None => false,
        }
    }

    #[test]
    fn a_session_leaves_no_trace() {
        let mut t = Test::new("trace");
        let before = t.pc.seen();
        let mut s = t.laptop();
        assert_eq!((t.main(), t.file()), ((1920, 100), true));
        assert!(!go(&mut s, 1), "once is enough");
        t.pass();
        drop(s);
        assert_eq!(t.main(), (1920, 100), "it may come back");
        t.pass();
        assert_eq!((t.pc.seen(), t.file()), (before, false));
        assert_eq!(t.pc.pc().flashes, 2);
    }

    #[test]
    fn coming_back_at_once_switches_nothing() {
        let mut t = Test::new("back");
        for _ in 0..3 {
            let mut s = t.session();
            s.viewer_screen(LAPTOP);
            go(&mut s, 1);
            // The viewer's window moves to another screen, which is no reason either.
            s.viewer_screen(ViewerScreen { w: 3840, h: 2160, scale: None });
            s.calm_at = None;
            assert!(!go(&mut s, 1));
            // This is what a key press through Glide looks like to the PC.
            t.pc.pc().idle = Duration::ZERO;
        }
        assert_eq!(t.pc.pc().flashes, 1);
        t.pass();
        assert_eq!(t.main(), (3840, 150));
    }

    #[test]
    fn a_crash_is_put_right_at_the_next_start() {
        let mut t = Test::new("crash");
        let before = t.pc.seen();
        let s = t.laptop();
        t.pass();
        std::mem::forget(s);
        t.keeper = Test::keeper(&t.pc, &t.dir);
        assert_eq!(t.main(), (1920, 100), "the viewer may be back in a moment");
        t.pass();
        assert_eq!((t.pc.seen(), t.file()), (before, false));

        // After a restart Windows is back at its own mode, but not its scale.
        let s = t.laptop();
        std::mem::forget(s);
        t.pc.pc().monitors[0].mode = mode(3840, 2160, 120);
        t.keeper = Test::keeper(&t.pc, &t.dir);
        t.pass();
        assert_eq!((t.main(), t.file()), ((3840, 150), false));

        // A file from somewhere else does no harm.
        std::fs::write(t.dir.join("display-restore.json"), "{\"fitted\": 3}").unwrap();
        t.keeper = Test::keeper(&t.pc, &t.dir);
        t.laptop();
        assert_eq!(t.main(), (1920, 100));
    }

    #[test]
    fn quitting_puts_it_back_even_during_a_game() {
        let mut t = Test::new("quit");
        let s = t.laptop();
        t.pc.pc().game = true;
        t.keeper.finish();
        assert_eq!((t.main(), t.file()), ((3840, 150), false));
        drop(s);
    }

    #[test]
    fn a_game_isnt_disturbed() {
        let mut t = Test::new("game");
        t.pc.pc().game = true;
        let mut s = t.session();
        s.viewer_screen(LAPTOP);
        assert!(!go(&mut s, 1));
        // The menu's choice doesn't count either, and the menu shows that.
        s.wish(DISPLAY_PREF_RETINA);
        assert!(!go(&mut s, 1));
        assert_eq!(s.pref(), DISPLAY_PREF_AUTOMATIC);
        t.pc.pc().game = false;
        assert!(!go(&mut s, 1), "not in the middle of the session");
        s.wish(DISPLAY_PREF_CRISP);
        assert!(go(&mut s, 1));
        t.pc.pc().game = true;
        drop(s);
        t.pass();
        assert_eq!(t.main(), (1920, 100), "the game runs in this mode");
        t.pc.pc().game = false;
        t.pass();
        assert_eq!(t.main(), (3840, 150));
    }

    #[test]
    fn whoever_uses_the_pc_keeps_the_screen() {
        assert!(used_here(Duration::from_secs(5), None));
        assert!(used_here(Duration::from_secs(5), Some(Duration::from_secs(30))));
        assert!(!used_here(Duration::from_secs(5), Some(Duration::from_secs(5))), "that was the viewer");
        assert!(!used_here(Duration::from_secs(61), None));
        // Glide's tests may have passed on input a moment ago: then nobody counts as being here.
        let mut t = Test::new("used");
        t.keeper.lock().fitter = Box::new(Busy(Switch(t.pc.clone())));
        let mut s = t.session();
        s.viewer_screen(LAPTOP);
        assert!(!go(&mut s, 1));
        s.wish(DISPLAY_PREF_CRISP);
        assert!(go(&mut s, 1), "but the viewer may choose");
    }

    /// The platform listens to who uses the computer, and nothing may disturb that.
    struct NotNow(Switch<Fake>, Arc<std::sync::atomic::AtomicBool>);

    impl Fitter for NotNow {
        fn flashes(&self) -> bool {
            false
        }
        fn look(&mut self, device: Option<&str>) -> Option<Look> {
            self.0.look(device)
        }
        fn save(&mut self, device: Option<&str>, look: &Look) -> Result<Value, String> {
            self.0.save(device, look)
        }
        fn switch(&mut self, kept: &mut Value, to: &Setting) -> Result<(), String> {
            assert!(!self.later());
            self.0.switch(kept, to)
        }
        fn hold(&mut self, _: &mut Value) {
            assert!(!self.later());
        }
        fn ours(&mut self, kept: &Value) -> bool {
            self.0.ours(kept)
        }
        fn undo(&mut self, kept: &mut Value) -> Undo {
            assert!(!self.later());
            self.0.undo(kept)
        }
        fn later(&mut self) -> bool {
            self.1.load(Ordering::SeqCst)
        }
        fn full_screen(&mut self) -> bool {
            false
        }
        fn somebody_here(&mut self, _: Option<Duration>) -> bool {
            false
        }
    }

    #[test]
    fn what_can_wait_waits_and_is_done_later() {
        let mut t = Test::new("later");
        let later = Arc::new(std::sync::atomic::AtomicBool::new(true));
        t.keeper.lock().fitter = Box::new(NotNow(Switch(t.pc.clone()), later.clone()));
        let mut s = t.session();
        s.viewer_screen(LAPTOP);
        assert!(!go(&mut s, 1), "not now");
        later.store(false, Ordering::SeqCst);
        s.calm_at = None;
        assert!(go(&mut s, 1), "it wasn't forgotten");
        assert_eq!(t.main(), (1920, 100));
        // Every display at once: the others don't start before this one has its own mode again.
        later.store(true, Ordering::SeqCst);
        t.keeper.lock().tick();
        s.hold(true);
        assert!(!go(&mut s, 1) && !s.held());
        later.store(false, Ordering::SeqCst);
        s.calm_at = None;
        assert!(go(&mut s, 1) && s.held());
        assert_eq!(t.main(), (3840, 150));
        s.hold(false);
        assert!(go(&mut s, 1));
        // And after the session.
        later.store(true, Ordering::SeqCst);
        drop(s);
        t.pass();
        assert_eq!(t.main(), (1920, 100));
        later.store(false, Ordering::SeqCst);
        t.pass();
        assert_eq!((t.main(), t.file()), ((3840, 150), false));
    }

    #[test]
    fn what_somebody_wants_back_comes_back_even_if_it_fails_at_first() {
        let mut t = Test::new("wanted");
        let s = t.laptop();
        t.keeper.lock().fitter = Box::new(Busy(Switch(t.pc.clone())));
        t.pc.pc().denied = true;
        t.keeper.lock().tick();
        assert_eq!(t.main(), (1920, 100));
        // They stop using it, and it works again.
        t.keeper.lock().fitter = Box::new(Switch(t.pc.clone()));
        t.pc.pc().denied = false;
        t.pass();
        assert_eq!((t.main(), t.file()), ((3840, 150), false));
        drop(s);
    }

    /// Somebody always sits there.
    struct Busy(Switch<Fake>);

    impl Fitter for Busy {
        fn flashes(&self) -> bool {
            false
        }
        fn look(&mut self, device: Option<&str>) -> Option<Look> {
            self.0.look(device)
        }
        fn save(&mut self, device: Option<&str>, look: &Look) -> Result<Value, String> {
            self.0.save(device, look)
        }
        fn switch(&mut self, kept: &mut Value, to: &Setting) -> Result<(), String> {
            self.0.switch(kept, to)
        }
        fn ours(&mut self, kept: &Value) -> bool {
            self.0.ours(kept)
        }
        fn undo(&mut self, kept: &mut Value) -> Undo {
            self.0.undo(kept)
        }
        fn full_screen(&mut self) -> bool {
            false
        }
        fn somebody_here(&mut self, _: Option<Duration>) -> bool {
            true
        }
        fn wanted_back(&mut self, _: Option<Duration>) -> bool {
            true
        }
    }

    #[test]
    fn whoever_sits_down_gets_it_back() {
        let mut t = Test::new("sits");
        let mut s = t.laptop();
        t.keeper.lock().fitter = Box::new(Busy(Switch(t.pc.clone())));
        t.pass();
        assert_eq!(t.main(), (3840, 150));
        s.viewer_screen(ViewerScreen { w: 1280, h: 720, scale: None });
        s.calm_at = None;
        assert!(!go(&mut s, 1), "and keeps it");
    }

    #[test]
    fn a_hand_made_change_ends_it_for_the_session() {
        let mut t = Test::new("hand");
        let mut s = t.laptop();
        t.pc.pc().monitors[0].mode = mode(2560, 1440, 120);
        s.wish(DISPLAY_PREF_AUTOMATIC);
        assert!(!go(&mut s, 1));
        assert_eq!(t.main().0, 2560);
        // Unless the viewer asks for something.
        s.wish(DISPLAY_PREF_CRISP);
        assert!(go(&mut s, 1));
        assert_eq!(t.main(), (1920, 100));
        drop(s);
        t.pass();
        assert_eq!(t.main(), (3840, 150));
        // The next session starts afresh.
        let s = t.laptop();
        t.pc.pc().monitors[0].mode = mode(2560, 1440, 120);
        drop(s);
        t.pass();
        assert_eq!(t.main(), (2560, 150));
    }

    #[test]
    fn choices_change_it_and_take_it_back() {
        let mut t = Test::new("choices");
        let mut s = t.laptop();
        assert!(!s.wish(9));
        s.wish(DISPLAY_PREF_RETINA);
        assert!(go(&mut s, 1));
        assert_eq!(t.main(), (1920, 175));
        s.wish(DISPLAY_PREF_MANUAL);
        assert!(go(&mut s, 1));
        assert_eq!((t.main(), t.file()), ((3840, 150), false));
        s.wish(DISPLAY_PREF_AUTOMATIC);
        assert!(go(&mut s, 1));
        drop(s);
        t.pass();
        assert_eq!(t.main(), (3840, 150));
    }

    #[test]
    fn with_every_display_shown_none_is_fitted() {
        let mut t = Test::new("hold");
        let before = t.pc.seen();
        let mut s = t.laptop();
        s.viewer_screen(ViewerScreen { w: 1280, h: 720, scale: None }); // and at rest only in 3 s
        s.hold(true);
        assert!(go(&mut s, 1));
        assert_eq!((t.pc.seen(), t.file(), s.pref()), (before.clone(), false, DISPLAY_PREF_MANUAL));
        assert!(!s.wish(DISPLAY_PREF_CRISP) && !go(&mut s, 1));
        // Another display in the main window meanwhile, also after somebody changed one by hand.
        assert!(!go(&mut s, 2) && !go(&mut s, 1));
        s.hold(false);
        s.viewer_screen(LAPTOP);
        s.calm_at = None;
        assert!(go(&mut s, 1));
        assert_eq!((t.main(), s.pref()), ((1920, 100), DISPLAY_PREF_AUTOMATIC));
        // A viewer that shows all of them from the start.
        drop(s);
        t.pass();
        let mut s = t.session();
        s.hold(true);
        assert!(!s.should_wait() && !go(&mut s, 1));
        assert_eq!(t.pc.seen(), before);
    }

    #[test]
    fn a_game_keeps_its_mode_with_every_display_shown() {
        let mut t = Test::new("hold-game");
        let mut s = t.laptop();
        s.wish(DISPLAY_PREF_RETINA);
        assert!(go(&mut s, 1));
        t.pc.pc().game = true;
        s.hold(true);
        assert!(!go(&mut s, 1));
        assert_eq!(t.main(), (1920, 175));
        s.hold(false);
        assert!(!go(&mut s, 1));
        assert_eq!(s.pref(), DISPLAY_PREF_RETINA, "the viewer's choice outlives it");
        t.pc.pc().game = false;
        s.hold(true);
        assert!(go(&mut s, 1));
        assert_eq!(t.main(), (3840, 150));
        t.pc.pc().game = true;
        s.hold(false);
        assert!(!go(&mut s, 1));
        assert_eq!(s.pref(), DISPLAY_PREF_RETINA);
    }

    #[test]
    fn another_display_takes_the_first_ones_place() {
        let mut t = Test::new("other");
        let before = t.pc.seen().0;
        let mut s = t.laptop();
        // It fits already, so only the first one changes.
        assert!(go(&mut s, 2));
        assert_eq!(t.pc.seen().0, before);
        assert!(go(&mut s, 1));
        assert_eq!(t.main().0, 1920);
        // Unplugged while it's fitted: it waits for its mode.
        let dell = t.pc.pc().monitors.remove(0);
        assert!(go(&mut s, 2));
        drop(s);
        t.pass();
        assert!(t.file());
        t.pc.pc().monitors.insert(0, dell);
        t.pass();
        assert_eq!((t.main(), t.file()), ((3840, 150), false));
    }

    #[test]
    fn no_picture_no_switch() {
        let mut t = Test::new("dark");
        let mut s = t.session();
        s.viewer_screen(LAPTOP);
        assert!(go(&mut s, 1) && !s.failed());
        s.unseen_since = Some(Instant::now() - NO_PICTURE);
        assert!(s.failed());
        s.no_picture_expected(); // on the lock screen
        assert!(!s.failed());
        s.give_up();
        assert_eq!(t.main(), (3840, 150));
        drop(s);
        // Not again on this computer, also after a restart.
        t.keeper = Test::keeper(&t.pc, &t.dir);
        let mut s = t.session();
        s.viewer_screen(LAPTOP);
        assert!(!go(&mut s, 1));
        // A choice may try, and if there is a picture then, all is well.
        s.wish(DISPLAY_PREF_CRISP);
        assert!(go(&mut s, 1));
        s.picture();
        drop(s);
        t.pass();
        assert!(!t.file());
    }

    #[test]
    fn a_viewer_that_doesnt_tell_its_screen_changes_nothing() {
        let mut t = Test::new("old");
        let mut s = t.session();
        assert!(s.should_wait() && !go(&mut s, 1));
        s.started = Instant::now() - SAYS_NOTHING;
        assert!(!s.should_wait() && !go(&mut s, 1));
        assert_eq!(t.pc.pc().flashes, 0);
        drop(s);
        // Nor does it keep what the last one had.
        drop(t.laptop());
        let mut s = t.session();
        s.started = Instant::now() - SAYS_NOTHING;
        assert!(go(&mut s, 1));
        assert_eq!(t.main(), (3840, 150));
    }

    #[test]
    fn nothing_changes_that_cant_be_written_down() {
        let mut t = Test::new("disk");
        std::fs::create_dir_all(t.dir.join("display-restore.json/x")).unwrap();
        let mut s = t.session();
        s.viewer_screen(LAPTOP);
        go(&mut s, 1);
        assert_eq!((t.main(), t.pc.pc().flashes), ((3840, 150), 0));
    }
}

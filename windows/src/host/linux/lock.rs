//! Whether GNOME or KDE is locked, and keeping GNOME from locking by itself while a viewer is
//! connected: a locked GNOME shows and takes nothing. (Hyprland answers over its own socket.)

use super::bus::Bus;
use dbus::Path;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const LOGIND: &str = "org.freedesktop.login1";
/// KDE says that it locks, and then draws its lock screen. It takes no longer than this.
const LOCKING: Duration = Duration::from_secs(30);

/// The desktop's screen saver: name and interface, path.
#[derive(Clone, Copy, PartialEq)]
pub struct Saver(&'static str, &'static str);

pub const GNOME: Saver = Saver("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver");
pub const KDE: Saver = Saver("org.freedesktop.ScreenSaver", "/ScreenSaver");
const KDE_MORE: &str = "org.kde.screensaver";

/// What a screen saver has said.
#[derive(Default)]
struct Said {
    on: bool,
    /// It was, since `Saw::locked` was asked last.
    was_on: bool,
    /// It is about to be.
    soon: Option<Instant>,
}

struct Watch {
    bus: Bus,
    said: Arc<Mutex<Said>>,
}

fn held(s: &Mutex<Said>) -> MutexGuard<'_, Said> {
    s.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watch {
    fn new(Saver(name, path): Saver) -> Result<Watch, String> {
        let w = Watch { bus: Bus::session()?, said: Arc::default() };
        let s = w.said.clone();
        w.bus.on(name, Some(path), name, "ActiveChanged", move |(on,): (bool,), _| {
            let mut s = held(&s);
            (s.on, s.soon) = (on, None);
            s.was_on |= on;
        })?;
        if KDE == Saver(name, path) {
            let s = w.said.clone();
            w.bus.on(KDE_MORE, None, KDE_MORE, "AboutToLock", move |(): (), _| held(&s).soon = Some(Instant::now()))?;
        }
        w.ask(Saver(name, path))?;
        Ok(w)
    }

    /// Asks, instead of waiting to be told.
    fn ask(&self, Saver(name, path): Saver) -> Result<(), String> {
        let (on,): (bool,) = self.bus.call(name, path, name, "GetActive", ())?;
        let mut s = held(&self.said);
        s.on = on;
        s.was_on |= on;
        Ok(())
    }

    /// Hears what came in. False = the desktop can't be heard any more.
    fn hear(&self) -> bool {
        self.bus.read().is_ok() && self.bus.0.channel().is_connected()
    }

    fn on(&self) -> bool {
        let s = held(&self.said);
        s.on || s.soon.is_some_and(|t| t.elapsed() < LOCKING)
    }
}

/// One session's look at the lock. Without a `Saver` it doesn't know.
#[derive(Default)]
pub struct Lock {
    saver: Option<Saver>,
    /// Another desktop, or one through the portal: what systemd was told counts too, see `either`.
    any: bool,
    watch: RefCell<Option<Watch>>,
    system: RefCell<Option<Bus>>,
    /// GNOME doesn't become idle, and lock by itself, for as long as this connection lives. It ends with
    /// the session, and with this process however that ends. A lock somebody asks for always works.
    _awake: Option<Bus>,
}

impl Lock {
    pub fn new(saver: Saver) -> Lock {
        let mut lock = Lock::watching(saver);
        lock._awake = (saver == GNOME).then(stay_awake).and_then(|r| r.inspect_err(|e| crate::host::log(&format!("GNOME may lock by itself: {e}"))).ok());
        lock
    }

    /// Watches the lock without keeping GNOME from becoming idle (used for connections that are only
    /// for files and do not stream the screen).
    pub fn watching(saver: Saver) -> Lock {
        HERE.store(true, Ordering::Relaxed);
        Lock { saver: Some(saver), ..Lock::default() }
    }

    /// For the portal, with whatever desktop is behind it.
    pub fn of_any() -> Lock {
        Lock { saver: Bus::session().ok().and_then(|b| here(&b)), any: true, ..Lock::default() }
    }

    /// This desktop doesn't show its lock screen.
    pub fn hides(&self) -> bool {
        self.saver == Some(GNOME)
    }

    /// Another look at the same lock, for another thread.
    pub fn again(&self) -> Lock {
        Lock { saver: self.saver, any: self.any, ..Lock::default() }
    }

    /// The screen saver is on. That isn't the lock yet: GNOME also shows it, without a password, when
    /// its lock is turned off. None = it can't be told.
    fn saver_on(&self) -> Option<bool> {
        let saver = self.saver?;
        let mut w = self.watch.borrow_mut();
        if w.as_ref().is_some_and(|w| !w.hear()) {
            *w = None;
        }
        if w.is_none() {
            *w = Watch::new(saver).ok();
        }
        w.as_ref().map(Watch::on)
    }

    /// This desktop says whether it is locked. While it is silent, that is no answer.
    pub fn can_tell(&self) -> bool {
        self.saver.is_some()
    }

    /// None = it can't be told.
    pub fn locked(&self) -> Option<bool> {
        let on = self.saver_on();
        if self.any {
            return either(self.saver.map(|_| on), self.hint());
        }
        // KDE's is only on when it is locked.
        if self.saver == Some(GNOME) { gnome_locked(on, self.hint()) } else { on }
    }

    /// `locked`, but asks the screen saver instead of waiting to be told.
    pub fn ask(&self) -> Option<bool> {
        let answers = || self.saver_on().is_some() && self.watch.borrow().as_ref().zip(self.saver).is_some_and(|(w, s)| w.ask(s).is_ok());
        if self.saver.is_none() || answers() { self.locked() } else { None }
    }

    /// What GNOME told systemd about its lock, which it does at once. The screen saver follows a moment
    /// later. None = it can't be told, or not for which of this user's desktops.
    fn hint(&self) -> Option<bool> {
        let mut s = self.system.borrow_mut();
        if s.is_none() {
            *s = Bus::system().ok();
        }
        only_desktop(s.as_ref()?)?
    }

    /// Ends GNOME's screen saver when there is no lock behind it, as moving the mouse would. GNOME would
    /// take that for an unlocking too. So only with its lock turned off, and if it isn't locked by hand.
    pub fn wake(&self) {
        if self.saver == Some(GNOME) && self.saver_on() == Some(true) && setting("org.gnome.desktop.screensaver", "lock-enabled").as_deref() == Some("false") && self.hint() == Some(false) {
            if let (Some(w), Some(Saver(name, path))) = (&*self.watch.borrow(), self.saver) {
                crate::host::log("waking the display");
                let _ = w.bus.call::<()>(name, path, name, "SetActive", (false,));
            }
        }
    }
}

/// `on`: the screen saver; `hint`: what systemd was told. In doubt the screen saver is the lock.
fn gnome_locked(on: Option<bool>, hint: Option<bool>) -> Option<bool> {
    match (on, hint) {
        (_, Some(true)) => Some(true),
        (Some(on), hint) => Some(on && hint.is_none()),
        (None, _) => None,
    }
}

/// `saver`: what the screen saver says, if there is one; `hint`: what systemd was told. None = nobody knows.
fn either(saver: Option<Option<bool>>, hint: Option<bool>) -> Option<bool> {
    if hint == Some(true) { hint } else { saver.unwrap_or(hint) }
}

/// The lock of this user's only graphical session: Some(None) = it doesn't say. None = there isn't exactly
/// one, and GNOME's may be any of them.
fn only_desktop(system: &Bus) -> Option<Option<bool>> {
    const SESSION: &str = "org.freedesktop.login1.Session";
    let all: Vec<(String, Path)> = system.get(LOGIND, "/org/freedesktop/login1/user/self", "org.freedesktop.login1.User", "Sessions").ok()?;
    // One that can't be asked counts: it may be a desktop.
    let is = |s: &Path, what: &str, one_of: &[&str]| system.get::<String>(LOGIND, s, SESSION, what).map_or(true, |v| one_of.contains(&v.as_str()));
    let mut desktops = all.iter().map(|(_, s)| s).filter(|s| is(s, "Type", &["wayland", "x11", "mir"]) && is(s, "Class", &["user", "user-early"]) && is(s, "State", &["active", "online"]));
    let one = desktops.next()?;
    desktops.next().is_none().then(|| system.get(LOGIND, one, SESSION, "LockedHint").ok())
}

pub const SILENT: &str = "the desktop doesn't say whether the screen is locked";

/// GNOME or KDE was here once: then a session bus that is out of reach is no answer.
static HERE: AtomicBool = AtomicBool::new(false);

/// The same without a session. None = neither GNOME nor KDE runs here. Err = it runs, but doesn't say.
pub fn answer() -> Option<Result<bool, &'static str>> {
    // Kept from one question to the next: KDE says only once that it is about to lock.
    static ASKED: Mutex<Option<Lock>> = Mutex::new(None);
    let mut kept = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    let saver = Bus::session().ok().and_then(|b| here(&b));
    if saver.is_some() {
        HERE.store(true, Ordering::Relaxed);
    }
    if !HERE.load(Ordering::Relaxed) {
        return None;
    }
    if kept.as_ref().is_none_or(|l| l.saver != saver) {
        *kept = Some(Lock { saver, ..Lock::default() });
    }
    let l = kept.as_ref()?;
    let l = if l.saver.is_some() { l.ask() } else { None };
    Some(l.ok_or(SILENT))
}

/// The screen saver that locks this desktop. GNOME starts the program behind the name only when somebody
/// asks it, and KDE's name belongs to other programs on other desktops.
fn here(bus: &Bus) -> Option<Saver> {
    [("org.gnome.Shell", GNOME), (KDE_MORE, KDE)].into_iter().find(|(name, _)| bus.has(name)).map(|(_, s)| s)
}

/// Whether GNOME or KDE locks itself when asked to. None = another desktop.
pub fn own() -> Option<bool> {
    let saver = here(&Bus::session().ok()?)?;
    Some(saver == KDE || setting("org.gnome.desktop.lockdown", "disable-lock-screen").as_deref() != Some("true"))
}

/// This is KDE.
pub fn is_kde() -> bool {
    Bus::session().ok().and_then(|b| here(&b)) == Some(KDE)
}

/// Notices that GNOME's screen saver was on, also when it is over: for a clipboard that only looks now and
/// then. It counts as locked, with a password or without: afterwards nobody can tell.
pub struct Saw(Watch);

impl Saw {
    /// None = another desktop.
    pub fn new() -> Option<Saw> {
        let saver = here(&Bus::session().ok()?).filter(|s| *s == GNOME)?;
        Watch::new(saver).map(Saw).inspect_err(|e| crate::host::log(&format!("clipboard: {e}"))).ok()
    }

    /// Since this was asked last. Also when GNOME can't be heard any more.
    pub fn locked(&self) -> bool {
        let heard = self.0.hear();
        let mut s = held(&self.0.said);
        let on = s.on;
        !heard || std::mem::replace(&mut s.was_on, on)
    }

    /// Still.
    pub fn on(&self) -> bool {
        self.0.hear() && held(&self.0.said).on
    }

    /// For a sharing that has just begun, so it isn't locked: GNOME still says so while its lock screen
    /// slides away.
    pub fn begin(&self) {
        held(&self.0.said).was_on = false;
    }
}

fn stay_awake() -> Result<Bus, String> {
    const MANAGER: &str = "org.gnome.SessionManager";
    const IDLE: u32 = 8;
    let bus = Bus::session()?;
    let _: (u32,) = bus.call(MANAGER, "/org/gnome/SessionManager", MANAGER, "Inhibit", ("dev.brandino.glide", 0u32, "Another computer controls this one", IDLE))?;
    Ok(bus)
}

/// GNOME locks by itself when nobody uses it. For the advice to turn that off.
pub fn gnome_locks_by_itself() -> bool {
    locks(setting("org.gnome.desktop.screensaver", "lock-enabled"), setting("org.gnome.desktop.session", "idle-delay"))
}

fn setting(schema: &str, key: &str) -> Option<String> {
    let o = std::process::Command::new("gsettings").args(["get", schema, key]).stdin(std::process::Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// No answer = there is no such setting, so nothing to turn off.
fn locks(enabled: Option<String>, idle: Option<String>) -> bool {
    enabled.is_some_and(|e| e == "true") && idle.is_some_and(|i| i.trim_start_matches("uint32 ") != "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_gnome_locks_by_itself() {
        let l = |a: &str, b: &str| locks(Some(a.into()), Some(b.into()));
        assert!(l("true", "uint32 300"));
        assert!(!l("true", "uint32 0"), "the screen never goes blank");
        assert!(!l("false", "uint32 300"));
        assert!(!locks(None, None));
    }

    #[test]
    fn any_desktops_answers() {
        for (saver, hint, want) in [
            (None, None, None),
            (Some(None), None, None),
            (Some(None), Some(false), None),
            (Some(None), Some(true), Some(true)),
            (Some(Some(false)), None, Some(false)),
            (Some(Some(false)), Some(true), Some(true)),
            (Some(Some(true)), Some(false), Some(true)),
            (None, Some(false), Some(false)),
        ] {
            assert_eq!(either(saver, hint), want, "{saver:?} {hint:?}");
        }
    }

    #[test]
    fn gnomes_two_answers() {
        assert_eq!(gnome_locked(Some(false), Some(true)), Some(true), "it was locked this moment");
        assert_eq!(gnome_locked(Some(true), Some(false)), Some(false), "a dark screen without a lock");
        assert_eq!(gnome_locked(Some(true), None), Some(true), "in doubt");
        assert_eq!(gnome_locked(Some(false), None), Some(false));
        assert_eq!(gnome_locked(None, Some(true)), Some(true));
        assert_eq!(gnome_locked(None, Some(false)), None);
    }

    #[test]
    fn without_a_desktop_nothing_is_claimed() {
        assert_eq!(Lock::default().locked(), None);
        assert!(!Lock::default().can_tell());
        Lock::default().wake();
    }

    #[test]
    fn watching_tracks_lock_without_inhibiting_gnome_idle() {
        let g = Lock::watching(GNOME);
        assert!(g.can_tell());
        assert!(g.hides());
        assert!(g._awake.is_none());
        let k = Lock::watching(KDE);
        assert!(k.can_tell());
        assert!(!k.hides());
        assert!(k._awake.is_none());
    }
}

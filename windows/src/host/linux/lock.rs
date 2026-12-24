//! Whether GNOME or KDE is locked, and keeping GNOME from locking by itself while a viewer is
//! connected: a locked GNOME shows and takes nothing. (Hyprland answers over its own socket.)

use super::bus::Bus;
use dbus::message::MatchRule;
use dbus::Path;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const LOGIND: &str = "org.freedesktop.login1";

/// The desktop's screen saver: name and interface, path.
#[derive(Clone, Copy, PartialEq)]
pub struct Saver(&'static str, &'static str);

pub const GNOME: Saver = Saver("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver");
pub const KDE: Saver = Saver("org.freedesktop.ScreenSaver", "/ScreenSaver");

/// One session's look at the lock. Without a `Saver` it doesn't know.
#[derive(Default)]
pub struct Lock {
    saver: Option<Saver>,
    /// The connection, and what the screen saver said last: it is on.
    watch: RefCell<Option<(Bus, Arc<AtomicBool>)>>,
    system: RefCell<Option<Bus>>,
    /// GNOME doesn't become idle for as long as this connection lives. It ends with the session, and
    /// with this process however that ends.
    awake: RefCell<Option<Bus>>,
    keeps_awake: Cell<bool>,
}

impl Lock {
    pub fn new(saver: Saver) -> Lock {
        let l = Lock { saver: Some(saver), ..Lock::default() };
        l.keep_awake(true);
        l
    }

    /// Whether GNOME is kept from locking by itself: only while there is a viewer. A lock somebody asks
    /// for always works.
    pub fn keep_awake(&self, on: bool) {
        if self.saver == Some(GNOME) && self.keeps_awake.replace(on) != on {
            if !on {
                crate::host::log("nothing from the viewer: GNOME may lock by itself again");
            }
            let awake = on.then(stay_awake).and_then(|r| r.inspect_err(|e| crate::host::log(&format!("GNOME may lock by itself: {e}"))).ok());
            *self.awake.borrow_mut() = awake;
        }
    }

    /// The screen saver is on. That isn't the lock yet: GNOME also shows it, without a password, when
    /// its lock is turned off. None = it can't be told.
    fn saver_on(&self) -> Option<bool> {
        let saver = self.saver?;
        let mut w = self.watch.borrow_mut();
        if w.as_ref().is_some_and(|(bus, _)| bus.read().is_err() || !bus.0.channel().is_connected()) {
            *w = None;
        }
        if w.is_none() {
            *w = watch(saver, false).ok();
        }
        w.as_ref().map(|(_, on)| on.load(Ordering::SeqCst))
    }

    /// None = it can't be told.
    pub fn locked(&self) -> Option<bool> {
        let on = self.saver_on()?;
        // KDE's is only on when it is locked. In doubt GNOME's is too.
        Some(on && (self.saver != Some(GNOME) || self.hint().unwrap_or(true)))
    }

    /// What the desktop told systemd about its lock.
    fn hint(&self) -> Option<bool> {
        let mut s = self.system.borrow_mut();
        if s.is_none() {
            *s = Bus::system().ok();
        }
        let bus = s.as_ref()?;
        let (_, session): (String, Path) = bus.get(LOGIND, "/org/freedesktop/login1/user/self", "org.freedesktop.login1.User", "Display").ok()?;
        bus.get(LOGIND, &session, "org.freedesktop.login1.Session", "LockedHint").ok()
    }

    /// Ends GNOME's screen saver when there is no lock behind it, as moving the mouse would. Never
    /// unlocks.
    pub fn wake(&self) {
        if self.saver == Some(GNOME) && self.saver_on() == Some(true) && self.hint() == Some(false) {
            if let (Some((bus, _)), Some(Saver(name, path))) = (&*self.watch.borrow(), self.saver) {
                crate::host::log("waking the display");
                let _ = bus.call::<()>(name, path, name, "SetActive", (false,));
            }
        }
    }
}

/// The same without a session. None = neither GNOME nor KDE runs here. Err = it runs, but doesn't say.
pub fn answer() -> Option<Result<bool, &'static str>> {
    // Either was here once: then a session bus that is out of reach is no answer.
    static HERE: AtomicBool = AtomicBool::new(false);
    let saver = Bus::session().ok().and_then(|b| here(&b));
    if saver.is_some() {
        HERE.store(true, Ordering::Relaxed);
    }
    if !HERE.load(Ordering::Relaxed) {
        return None;
    }
    let locked = saver.and_then(|s| Lock { saver: Some(s), ..Lock::default() }.locked());
    Some(locked.ok_or("the desktop doesn't say whether the screen is locked"))
}

/// The screen saver that locks this desktop. GNOME starts the program behind the name only when somebody
/// asks it, and KDE's name belongs to other programs on other desktops.
fn here(bus: &Bus) -> Option<Saver> {
    [("org.gnome.Shell", GNOME), ("org.kde.screensaver", KDE)].into_iter().find(|(name, _)| bus.has(name)).map(|(_, s)| s)
}

/// Notices that GNOME's screen saver was on, also when it is over: for a clipboard that only looks now and
/// then. It counts as locked, with a password or without: afterwards nobody can tell.
pub struct Saw(Bus, Arc<AtomicBool>);

impl Saw {
    /// None = another desktop.
    pub fn new() -> Option<Saw> {
        let saver = here(&Bus::session().ok()?).filter(|s| *s == GNOME)?;
        let (bus, on) = watch(saver, true).inspect_err(|e| crate::host::log(&format!("clipboard: {e}"))).ok()?;
        Some(Saw(bus, on))
    }

    /// Since this was asked last. Also when GNOME can't be heard any more.
    pub fn locked(&self) -> bool {
        self.0.read().is_err() || !self.0.0.channel().is_connected() || self.1.swap(false, Ordering::SeqCst)
    }
}

/// The connection, and whether the screen saver is on. `ever`: once it was, that stays.
fn watch(Saver(name, path): Saver, ever: bool) -> Result<(Bus, Arc<AtomicBool>), String> {
    let bus = Bus::session()?;
    let on = Arc::new(AtomicBool::new(false));
    let o = on.clone();
    let rule = MatchRule::new_signal(name, "ActiveChanged").with_path(Path::new(path)?);
    bus.0
        .add_match(rule, move |(now,): (bool,), _, _| {
            o.store(now || ever && o.load(Ordering::SeqCst), Ordering::SeqCst);
            true
        })
        .map_err(|e| e.to_string())?;
    let (now,): (bool,) = bus.call(name, path, name, "GetActive", ())?;
    on.fetch_or(now, Ordering::SeqCst);
    Ok((bus, on))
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
    let get = |schema: &str, key: &str| {
        let o = std::process::Command::new("gsettings").args(["get", schema, key]).stdin(std::process::Stdio::null()).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    locks(get("org.gnome.desktop.screensaver", "lock-enabled"), get("org.gnome.desktop.session", "idle-delay"))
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
    fn without_a_desktop_nothing_is_claimed() {
        assert_eq!(Lock::default().locked(), None);
        Lock::default().wake();
    }
}

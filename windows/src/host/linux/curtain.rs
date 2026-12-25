//! The privacy screen on Linux (docs/PROTOCOL.md §12.4): every display's colour table is set to black
//! (`zwlr_gamma_control_v1`). That changes only what the displays show, not what a capture gets, and
//! the desktop puts the colours back when this connection ends, however it ends.
//!
//! No program can ignore this computer's keyboard and mouse there, or write on the black displays. So
//! any use of them ends it: the desktop tells when nobody has used one for a moment
//! (`ext_idle_notifier_v1`), and what the viewer does is known here.

use super::power;
use super::wl::{wait, Desktop, Output};
use crate::host::privacy::{in_background, Curtain, Event};
use crate::util::now_us;
use std::io::{Seek, Write};
use std::os::fd::{AsFd, FromRawFd};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};

/// After so long without input, the desktop says so.
const IDLE_MS: u32 = 400;
/// Input this long after the viewer's last isn't the viewer's: the time above, and what the desktop
/// and the connection need.
const NOT_THE_VIEWERS: Duration = Duration::from_millis(1200);
/// A viewer that never pauses would hide what is done here. After so long without a pause, its input is
/// held back for a moment.
const NO_PAUSE: Duration = Duration::from_secs(30);
/// How long: the time above, and what the desktop and the connection need. Whatever comes then is
/// somebody's here.
const HOLD: Duration = Duration::from_millis(900);
const ANSWER: Duration = Duration::from_secs(2);

/// When a viewer's input last went to the desktop (`now_us`).
static INJECTED: AtomicU64 = AtomicU64::new(0);
/// The displays are black now.
static COVERS: AtomicBool = AtomicBool::new(false);

/// The viewer's input has to wait.
static HELD: AtomicBool = AtomicBool::new(false);

/// Before the viewer's input goes to the desktop: waits while it is held back.
pub fn note_injected() {
    let end = Instant::now() + HOLD * 2;
    while HELD.load(Ordering::SeqCst) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    INJECTED.store(now_us(), Ordering::SeqCst);
}

/// While it lives, what the desktop takes for input is Glide's own work on its displays, for the viewer.
/// It must not last: whoever uses the computer meanwhile isn't noticed until it is over.
pub struct Busy(());

static BUSY: AtomicU32 = AtomicU32::new(0);

pub fn busy() -> Busy {
    BUSY.fetch_add(1, Ordering::SeqCst);
    Busy(())
}

impl Drop for Busy {
    fn drop(&mut self) {
        // Not `note_injected`: nothing waits here. What the desktop has yet to say counts as that work, too.
        INJECTED.store(now_us(), Ordering::SeqCst);
        BUSY.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How long the viewer has done nothing.
pub(super) fn since_viewer() -> Duration {
    if BUSY.load(Ordering::SeqCst) > 0 {
        return Duration::ZERO;
    }
    Duration::from_micros(now_us().saturating_sub(INJECTED.load(Ordering::SeqCst)))
}

/// Asked by trying: whether a display has a colour table that a program may set depends on the
/// graphics driver, and only one program at a time may.
pub fn possible() -> bool {
    COVERS.load(Ordering::SeqCst) || Cover::open().is_ok()
}

#[derive(Default)]
pub struct Gamma(Option<Cover>);

impl Curtain for Gamma {
    fn cover(&mut self) -> Result<(), String> {
        // The viewer asked with its keyboard or mouse; what is on its way from there comes first.
        let mut c = Cover::open()?;
        c.black()?;
        COVERS.store(true, Ordering::SeqCst);
        self.0 = Some(c);
        Ok(())
    }

    fn uncover(&mut self) {
        self.0 = None;
        COVERS.store(false, Ordering::SeqCst);
    }

    /// The desktop puts the colours back when the connection closes, and that is done.
    fn gone(&mut self) -> bool {
        self.0.is_none()
    }

    fn event(&mut self) -> Option<Event> {
        let c = self.0.as_mut()?;
        match c.look() {
            Err(e) => Some(Event::Broken(e)),
            Ok(true) => Some(Event::TakenBack),
            Ok(false) => None,
        }
    }

    fn lock(&mut self, again: u32) {
        in_background(move || power::try_lock(again));
    }

    fn locked(&mut self) -> bool {
        power::locked_here()
    }
}

/// One display's colour table.
struct Table {
    control: ZwlrGammaControlV1,
    /// Entries per colour, once the desktop said it.
    size: Option<u32>,
    failed: bool,
}

#[derive(Default)]
struct State {
    tables: Vec<Table>,
    idle: bool,
}

/// The connection that holds the colour tables.
struct Cover {
    conn: Connection,
    q: EventQueue<State>,
    state: State,
    displays: EventQueue<Desktop>,
    desktop: Desktop,
    /// What the displays were like when they went black.
    modes: Modes,
    since: Instant,
    watch: Watch,
}

impl Drop for Cover {
    fn drop(&mut self) {
        HELD.store(false, Ordering::SeqCst);
    }
}

/// Finds out whether somebody uses this computer, while the viewer uses it, too.
struct Watch {
    /// The last time nobody used it, neither here nor from the viewer.
    pause: Instant,
    /// Since when the viewer's input is held back.
    held: Option<Instant>,
}

impl Watch {
    /// `quiet`: since when neither the viewer did something nor the screens went black.
    fn see(&mut self, idle: bool, quiet: Duration, now: Instant) -> bool {
        if idle {
            (self.pause, self.held) = (now, None);
            return false;
        }
        match self.held {
            Some(t) => now.saturating_duration_since(t) >= HOLD,
            None if quiet >= NOT_THE_VIEWERS => true,
            None => {
                self.held = (now.saturating_duration_since(self.pause) >= NO_PAUSE).then_some(now);
                false
            }
        }
    }
}

impl Cover {
    /// Asks for every display's table and changes nothing yet.
    fn open() -> Result<Cover, String> {
        let mut c = Cover::connect(true)?;
        c.q.roundtrip(&mut c.state).map_err(|e| format!("the Wayland connection ended: {e}"))?;
        c.state.whole()?;
        Ok(c)
    }

    /// `tables`: false only in a test on a desktop without them.
    fn connect(tables: bool) -> Result<Cover, String> {
        let (conn, globals, displays, desktop) = Desktop::open()?;
        let q = conn.new_event_queue::<State>();
        let qh = q.handle();
        let manager: ZwlrGammaControlManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(|_| "this desktop has no colour tables for programs")?;
        // Version 2: programs that keep the screen on (a film) don't count as somebody using it.
        let notifier: ExtIdleNotifierV1 = globals.bind(&qh, 2..=2, ()).map_err(|_| "this desktop doesn't tell when its keyboard and mouse are used")?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).map_err(|e| format!("no seat: {e}"))?;
        let mut state = State::default();
        for (i, o) in screens(&desktop).filter(|_| tables).enumerate() {
            state.tables.push(Table { control: manager.get_gamma_control(&o.proxy, &qh, i), size: None, failed: false });
        }
        if tables && state.tables.is_empty() {
            return Err("the desktop has no display".into());
        }
        notifier.get_input_idle_notification(IDLE_MS, &seat, &qh, ());
        let modes = modes(&desktop);
        Ok(Cover { conn, q, state, displays, desktop, modes, since: Instant::now(), watch: Watch { pause: Instant::now(), held: None } })
    }

    fn black(&mut self) -> Result<(), String> {
        for t in &self.state.tables {
            t.control.set_gamma(zeros(t.size.unwrap_or(0))?.as_fd());
        }
        // Only a second answer shows that the first request worked.
        for _ in 0..2 {
            let end = Instant::now() + ANSWER;
            self.q.roundtrip(&mut self.state).map_err(|e| format!("the Wayland connection ended: {e}"))?;
            if Instant::now() > end {
                return Err("the desktop didn't answer".into());
            }
        }
        self.since = Instant::now();
        self.watch.pause = self.since;
        self.state.whole()
    }

    /// Ok(true) = somebody uses this computer.
    fn look(&mut self) -> Result<bool, String> {
        wait(&mut self.q, &mut self.state, Duration::ZERO, None)?;
        // First: that somebody is here counts, whatever else is wrong.
        let used = self.watch.see(self.state.idle, since_viewer().min(self.since.elapsed()), Instant::now());
        HELD.store(self.watch.held.is_some(), Ordering::SeqCst);
        if used {
            return Ok(true);
        }
        self.displays.dispatch_pending(&mut self.desktop).map_err(|e| e.to_string())?;
        if self.desktop.changed {
            // Maybe only Glide's own: the desktop's list as it is now tells.
            let now = Desktop::open()?.3;
            if now.outputs.is_empty() || modes(&now) != self.modes {
                return Err("a display was added, removed or changed".into());
            }
            self.desktop.changed = false;
        }
        self.state.whole()?;
        let _ = self.conn.flush();
        Ok(false)
    }
}

type Modes = Vec<(String, (i32, i32), i32)>;

fn screens(d: &Desktop) -> impl Iterator<Item = &Output> {
    d.outputs.iter().filter(|o| o.is_on() && o.name != super::fit::OUTPUT)
}

/// Another mode may come with a new colour table.
fn modes(d: &Desktop) -> Modes {
    let mut all: Modes = screens(d).map(|o| (o.name.clone(), o.mode, o.refresh)).collect();
    all.sort();
    all
}

impl State {
    fn whole(&self) -> Result<(), String> {
        if self.tables.iter().any(|t| t.failed) {
            Err("a display's colours can't be changed, or another program does (a night light)".into())
        } else if self.tables.iter().any(|t| t.size.is_none_or(|n| n == 0)) {
            Err("a display has no colour table".into())
        } else {
            Ok(())
        }
    }
}

/// A file in memory with one table for each of red, green and blue, all zero.
fn zeros(entries: u32) -> Result<std::fs::File, String> {
    // SAFETY: a C string; the descriptor is new and owned by the file from here on.
    let mut f = unsafe {
        let fd = libc::memfd_create(c"glide-black".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        std::fs::File::from_raw_fd(fd)
    };
    f.write_all(&vec![0; entries as usize * 3 * 2]).and_then(|()| f.rewind()).map_err(|e| e.to_string())?;
    Ok(f)
}

impl Dispatch<ZwlrGammaControlV1, usize> for State {
    fn event(s: &mut Self, _: &ZwlrGammaControlV1, ev: zwlr_gamma_control_v1::Event, i: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some(t) = s.tables.get_mut(*i) else { return };
        match ev {
            zwlr_gamma_control_v1::Event::GammaSize { size } => t.size = Some(size),
            zwlr_gamma_control_v1::Event::Failed => t.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for State {
    fn event(s: &mut Self, _: &ExtIdleNotificationV1, ev: ext_idle_notification_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            ext_idle_notification_v1::Event::Idled => s.idle = true,
            ext_idle_notification_v1::Event::Resumed => s.idle = false,
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(State: ZwlrGammaControlManagerV1);
delegate_noop!(State: ExtIdleNotifierV1);
delegate_noop!(State: ignore wl_seat::WlSeat);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_input_that_is_not_the_viewers_counts() {
        let (s, now) = (Duration::from_secs, Instant::now());
        let mut w = Watch { pause: now, held: None };
        assert!(!w.see(true, s(100), now));
        assert!(!w.see(false, s(1), now), "the viewer has just moved the mouse");
        assert!(w.see(false, s(2), now));
    }

    #[test]
    fn a_viewer_that_never_pauses_does_not_close_the_way_out() {
        let (ms, now) = (Duration::from_millis, Instant::now());
        // The viewer moves the mouse all the time. Is somebody here, too?
        for here in [false, true] {
            let mut w = Watch { pause: now, held: None };
            let mut at = now;
            while w.held.is_none() {
                assert!(!w.see(false, ms(50), at));
                at += ms(100);
                assert!(at - now < ms(40_000), "it never finds out");
            }
            assert!(at - now >= ms(30_000));
            // From here on the viewer's input waits.
            let held = at;
            let mut found = false;
            while !found && w.held.is_some() {
                at += ms(100);
                found = w.see(!here && at - held >= ms(500), at - held, at);
            }
            assert_eq!(found, here);
            assert!(at - held <= HOLD + ms(100));
            assert!(here || !w.see(false, ms(50), at + NO_PAUSE / 2), "and it isn't held again right away");
        }
    }

    /// A display that Glide itself adds or changes looks like use of this computer to Hyprland.
    #[test]
    fn glides_own_work_on_the_displays_does_not_count() {
        let now = Instant::now();
        let mut w = Watch { pause: now, held: None };
        {
            let _busy = busy();
            assert_eq!(since_viewer(), Duration::ZERO);
            assert!(!w.see(false, since_viewer(), now));
            // It doesn't close the way out either, however long it takes.
            assert!(!w.see(false, since_viewer(), now + NO_PAUSE) && w.held.is_some());
        }
        w.held = None;
        assert!(since_viewer() < NOT_THE_VIEWERS && !w.see(false, since_viewer(), now), "what it has yet to say counts as that, too");
        assert!(w.see(false, NOT_THE_VIEWERS, now), "somebody who goes on is somebody here");
    }

    #[test]
    fn a_black_table_is_as_long_as_the_desktop_wants() {
        assert_eq!(zeros(256).unwrap().metadata().unwrap().len(), 1536);
    }

    /// In a desktop session: `cargo test --features linux-desktop -- --ignored --nocapture black_on_this_desktop`.
    /// The displays are black for a second. Don't touch anything meanwhile.
    #[test]
    #[ignore = "needs a Wayland desktop"]
    fn black_on_this_desktop() {
        note_injected();
        let mut c = match Cover::open() {
            Ok(c) => c,
            Err(e) => {
                println!("not possible here: {e}; only looking for input");
                Cover::connect(false).unwrap()
            }
        };
        println!("tables: {:?}", c.state.tables.iter().map(|t| t.size).collect::<Vec<_>>());
        c.black().unwrap();
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            println!("used: {:?}, idle: {}", c.look(), c.state.idle);
        }
    }
}

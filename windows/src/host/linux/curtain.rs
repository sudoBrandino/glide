//! The privacy screen on Linux (docs/PROTOCOL.md §12.4): every display's colour table is set to black
//! (`zwlr_gamma_control_v1`). That changes only what the displays show, not what a capture gets, and
//! the desktop puts the colours back when this connection ends, however it ends.
//!
//! No program can ignore this computer's keyboard and mouse there, or write on the black displays. So
//! any use of them ends it: the desktop tells when nobody has used one for a moment
//! (`ext_idle_notifier_v1`), and what the viewer does is known here.

use super::power;
use super::wl::{take_arrived, wait, wait_until, Desktop, Output};
use crate::host::privacy::{in_background, Curtain, Event, LockScreen};
use crate::host::session::Hold;
use crate::util::now_us;
use std::io::{Seek, Write};
use std::os::fd::{AsFd, FromRawFd};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{wl_callback, wl_registry, wl_seat};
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
/// The desktop is done with the viewer's last input, and still says that somebody uses it this much later: the
/// time above and a little more.
const STILL: Duration = Duration::from_millis(500);
/// The viewer's input is noted a moment before it is sent. So long, even on a busy computer.
const NOTED: Duration = Duration::from_millis(40);
/// Not before the viewer's last input is this old, whatever the desktop says.
const SENT: Duration = Duration::from_millis(300);
/// A viewer that did nothing for so long has paused.
const PAUSE: Duration = Duration::from_millis(1200);
/// What the desktop does by itself after Glide changed a display.
const SETTLES: Duration = Duration::from_secs(2);
/// A viewer that never pauses would hide what is done here. After so long without a pause, its input is
/// held back for a moment.
const NO_PAUSE: Duration = Duration::from_secs(25);
/// How long. Somebody who presses a key every two seconds is found.
const HOLD: Duration = Duration::from_millis(2600);
/// If Glide itself was busy with the displays then, or the desktop didn't answer: no longer than this, and soon again.
const HOLD_MAX: Duration = Duration::from_secs(4);
const HOLD_AGAIN: Duration = Duration::from_secs(5);
/// So long before that, Glide begins nothing on the displays any more: otherwise a viewer that changes its window's
/// size all the time would hide what is done here after all.
const BEFORE_HOLD: Duration = Duration::from_secs(3);
const ANSWER: Duration = Duration::from_secs(2);

/// When a viewer's input last went to the desktop (`now_us`).
static INJECTED: AtomicU64 = AtomicU64::new(0);
/// When Glide last changed a display (`now_us`).
static WORKED: AtomicU64 = AtomicU64::new(0);
/// The displays are black now.
static COVERS: AtomicBool = AtomicBool::new(false);

/// Until then (`now_us`) the viewer's input has to wait. `look` keeps it up: a desktop that hangs holds nothing back.
static HELD: AtomicU64 = AtomicU64::new(0);
/// The same for Glide's own changes to the displays.
static NO_WORK: AtomicU64 = AtomicU64::new(0);
const KEPT_UP: Duration = Duration::from_secs(2);
/// How often the black ended.
static ENDED: AtomicU32 = AtomicU32::new(0);

/// For the session, which keeps the input meanwhile.
pub fn hold() -> Hold {
    // In this order: `Cover::drop` does it the other way round.
    let on = now_us() < HELD.load(Ordering::SeqCst);
    Hold { on, turn: ENDED.load(Ordering::SeqCst), types: false }
}

/// Glide shouldn't change a display now: it would spoil the moment in which only somebody here can be the one who
/// uses the computer.
pub fn listens_soon() -> bool {
    now_us() < NO_WORK.load(Ordering::SeqCst)
}

fn keep_up(flag: &AtomicU64, on: bool) {
    flag.store(if on { now_us() + KEPT_UP.as_micros() as u64 } else { 0 }, Ordering::SeqCst);
}

/// Before the viewer's input goes to the desktop.
pub fn note_injected() {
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
        // What the desktop has yet to say counts as that work, too.
        INJECTED.store(now_us(), Ordering::SeqCst);
        WORKED.store(now_us(), Ordering::SeqCst);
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

/// For the second process, once the host that made the displays black is dead: see [`Cover::plain`]. It asks once, and
/// not earlier: when Hyprland refuses a display's table because another program has it, it never gives it to anybody
/// again. `Cover::open` talks to the desktop before it asks, so that has noticed by then that the host is gone.
pub fn plain_again() {
    if let Ok(mut c) = Cover::open() {
        c.plain();
        c.is_plain(Duration::from_secs(10));
    }
}

#[derive(Default)]
pub struct Gamma {
    cover: Option<Cover>,
    /// Since when the colours should be back.
    plain: Option<Instant>,
}

impl Curtain for Gamma {
    fn cover(&mut self) -> Result<(), String> {
        // The viewer asked with its keyboard or mouse; what is on its way from there comes first.
        let mut c = Cover::open()?;
        c.black()?;
        COVERS.store(true, Ordering::SeqCst);
        *self = Gamma { cover: Some(c), plain: None };
        Ok(())
    }

    fn uncover(&mut self) {
        if let Some(c) = &mut self.cover {
            c.plain();
            self.plain = Some(Instant::now());
        }
    }

    fn gone(&mut self) -> bool {
        if let (Some(c), Some(t)) = (&mut self.cover, self.plain) {
            // A desktop that hangs isn't waited for: closing the connection is all that is left then.
            if !c.is_plain(Duration::from_millis(20)) && t.elapsed() < ANSWER {
                return false;
            }
            self.cover = None;
            COVERS.store(false, Ordering::SeqCst);
        }
        self.cover.is_none()
    }

    fn event(&mut self) -> Option<Event> {
        let c = self.cover.as_mut()?;
        match c.look() {
            Err(e) => Some(Event::Broken(e)),
            Ok(true) => Some(Event::TakenBack),
            Ok(false) => None,
        }
    }

    fn lock(&mut self, again: u32) {
        in_background(move || power::try_lock(again));
    }

    fn locked(&mut self) -> Option<bool> {
        power::says_locked()
    }

    fn lock_screen(&mut self) -> LockScreen {
        power::lock_screen()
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
    /// To the questions of `Cover::ask`, all of them.
    answers: u32,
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
    heard: Heard,
    watch: Watch,
}

impl Drop for Cover {
    fn drop(&mut self) {
        ENDED.fetch_add(1, Ordering::SeqCst);
        keep_up(&HELD, false);
        keep_up(&NO_WORK, false);
    }
}

/// What the desktop is done with. It answers a question after everything it got before, except for what it takes
/// up in the same moment from several programs, in any order. So it counts when it has answered twice.
#[derive(Default)]
struct Heard {
    /// Questions until now.
    sent: u32,
    /// When it was asked, and the viewer's last input before that. None: it may not even have been sent yet.
    asked: Option<(Instant, Option<u64>)>,
    /// The latest input of the viewer that it is done with, and since when that is known.
    viewer: Option<(u64, Instant)>,
    /// What it has said since then reaches this far.
    after: Duration,
}

enum Step {
    /// Another question has to go out.
    Ask,
    Wait,
    /// It has answered twice.
    Known,
}

impl Heard {
    /// `answers`: all until now; `input`: the viewer's last one, `quiet` old.
    fn step(&mut self, answers: u32, input: u64, quiet: Duration, now: Instant) -> Step {
        if answers != self.sent {
            return Step::Wait;
        }
        let known = self.asked.is_some() && self.sent.is_multiple_of(2);
        if known {
            self.answered(now);
            return Step::Known;
        }
        if self.asked.is_none() {
            self.asked = Some((now, (quiet >= NOTED).then_some(input)));
        }
        self.sent += 1;
        Step::Ask
    }

    fn answered(&mut self, now: Instant) {
        let Some((at, Some(input))) = self.asked.take() else { return };
        match self.viewer {
            Some((i, since)) if i == input => self.after = at.saturating_duration_since(since),
            _ => (self.viewer, self.after) = (Some((input, now)), Duration::ZERO),
        }
    }

    /// For how long, as far as the desktop has said, it has been done with the viewer's last input, `input`.
    /// None: not yet.
    fn done(&self, input: u64) -> Option<Duration> {
        self.viewer.filter(|(i, _)| *i == input).map(|_| self.after)
    }
}

/// Finds out whether somebody uses this computer, while the viewer uses it, too.
struct Watch {
    /// The last time the viewer paused, and nobody here did anything meanwhile.
    pause: Instant,
    /// Since when the viewer's input is held back.
    held: Option<Instant>,
    idle: bool,
}

impl Watch {
    fn new(now: Instant) -> Watch {
        Watch { pause: now, held: None, idle: false }
    }

    /// The viewer's input is held back, or soon will be.
    fn no_work(&self, now: Instant) -> bool {
        self.held.is_some() || now.saturating_duration_since(self.pause) >= NO_PAUSE - BEFORE_HOLD
    }

    /// `quiet`: since when neither the viewer did something nor the screens went black; `done`: `Heard::done`.
    fn see(&mut self, idle: bool, quiet: Duration, done: Option<Duration>, now: Instant) -> bool {
        let began = std::mem::replace(&mut self.idle, idle) && !idle;
        if let (false, Some(d)) = (idle, done) {
            // Nobody used it, and the desktop was done with the viewer's last input before that changed. Or it goes on
            // without the viewer.
            if began && !d.is_zero() && quiet >= SENT || d >= STILL && quiet >= STILL + SENT {
                return true;
            }
        }
        let known = done.is_some_and(|d| d >= STILL);
        match self.held {
            None if idle && quiet >= PAUSE => self.pause = now,
            None if now.saturating_duration_since(self.pause) >= NO_PAUSE => self.held = Some(now),
            Some(_) if known && quiet >= HOLD => (self.pause, self.held) = (now, None),
            // Nothing is known yet: soon again.
            Some(t) if now.saturating_duration_since(t) >= HOLD_MAX => (self.pause, self.held) = (now - (NO_PAUSE - HOLD_AGAIN), None),
            _ => {}
        }
        false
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
        Ok(Cover { conn, q, state, displays, desktop, modes, since: Instant::now(), heard: Heard::default(), watch: Watch::new(Instant::now()) })
    }

    fn black(&mut self) -> Result<(), String> {
        for t in &self.state.tables {
            t.control.set_gamma(ramps(t.size.unwrap_or(0), 0)?.as_fd());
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

    /// Before the connection closes. Hyprland puts its own colours back then, but shows them only with the next
    /// picture it draws, and on a lock screen where nothing moves there is none. It draws one for a new table.
    fn plain(&mut self) {
        for t in &self.state.tables {
            if let Some(Ok(f)) = t.size.filter(|_| !t.failed).map(|n| ramps(n, u16::MAX)) {
                t.control.set_gamma(f.as_fd());
            }
        }
        self.conn.display().sync(&self.q.handle(), ());
        let _ = self.conn.flush();
    }

    /// The desktop has done that. It may forget what it hasn't read yet when the connection closes.
    fn is_plain(&mut self, within: Duration) -> bool {
        let sent = self.heard.sent;
        wait_until(&mut self.q, &mut self.state, within, "plain colours", |s| s.answers > sent).is_ok()
    }

    /// Asks the desktop what it is done with. Waits only for a moment: an answer that takes longer is read next time.
    fn ask(&mut self) -> Result<(), String> {
        let end = Instant::now() + Duration::from_millis(10);
        take_arrived(&mut self.q, &mut self.state)?;
        loop {
            // In this order: the viewer's input first, then the question.
            let input = INJECTED.load(Ordering::SeqCst);
            match self.heard.step(self.state.answers, input, Duration::from_micros(now_us().saturating_sub(input)), Instant::now()) {
                Step::Ask => drop(self.conn.display().sync(&self.q.handle(), ())),
                Step::Wait => {}
                Step::Known => return Ok(()),
            }
            let left = end.saturating_duration_since(Instant::now());
            wait(&mut self.q, &mut self.state, left, None)?;
            if left.is_zero() {
                return Ok(());
            }
        }
    }

    /// Ok(true) = somebody uses this computer.
    fn look(&mut self) -> Result<bool, String> {
        self.ask()?;
        // First: that somebody is here counts, whatever else is wrong. What the desktop said is older than what is
        // read here about the viewer.
        let (idle, now) = (self.state.idle, now_us());
        let since = |t: &AtomicU64| Duration::from_micros(now.saturating_sub(t.load(Ordering::SeqCst)));
        let own_work = BUSY.load(Ordering::SeqCst) > 0 || since(&WORKED) < SETTLES;
        let done = if own_work { None } else { self.heard.done(INJECTED.load(Ordering::SeqCst)) };
        let used = self.watch.see(idle, since_viewer().min(self.since.elapsed()), done, Instant::now());
        keep_up(&HELD, self.watch.held.is_some());
        keep_up(&NO_WORK, self.watch.no_work(Instant::now()));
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

/// A file in memory with one table for each of red, green and blue, from zero to `top`.
fn ramps(entries: u32, top: u16) -> Result<std::fs::File, String> {
    // SAFETY: a C string; the descriptor is new and owned by the file from here on.
    let mut f = unsafe {
        let fd = libc::memfd_create(c"glide-black".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        std::fs::File::from_raw_fd(fd)
    };
    let one = (0..entries).flat_map(|i| ((u64::from(i) * u64::from(top) / u64::from(entries - 1).max(1)) as u16).to_ne_bytes());
    f.write_all(&one.collect::<Vec<u8>>().repeat(3)).and_then(|()| f.rewind()).map_err(|e| e.to_string())?;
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

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(s: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        s.answers += 1;
    }
}

delegate_noop!(State: ZwlrGammaControlManagerV1);
delegate_noop!(State: ExtIdleNotifierV1);
delegate_noop!(State: ignore wl_seat::WlSeat);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::session::Waiting;
    use crate::host::stream::{Action, InputEvent};

    const MS: Duration = Duration::from_millis(1);

    /// A desktop, a viewer and perhaps somebody at the computer, in steps of 5 ms.
    struct Room {
        dice: u64,
        /// ms between two inputs of the viewer: at least, at most.
        viewer: (u64, u64),
        /// The same for somebody here.
        here: Option<(u64, u64)>,
        /// The desktop does nothing for so long, about every 2 seconds.
        stalls: (u64, u64),
        /// The viewer changes the size of its window all the time, and Glide a display with it, whenever it may.
        works: bool,
    }

    impl Room {
        fn roll(&mut self, (min, max): (u64, u64)) -> u64 {
            self.dice = self.dice.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            min + (self.dice >> 33) % (max - min + 1)
        }

        /// After how many ms somebody is noticed, and how long the viewer had to wait in all.
        fn noticed(mut self, ms: u64) -> (Option<u64>, u64) {
            let from = Instant::now();
            let at = |t: u64| from + MS * t as u32;
            let (mut w, mut heard) = (Watch::new(from), Heard::default());
            // The desktop: what is on its way, whether it said "idle", the last input, and until when it does nothing.
            let (mut queue, mut idle, mut last, mut stalled, mut next_stall) = (Vec::new(), false, 0, 0, 1000);
            let (mut viewer, mut here) = (0, self.here.map(|h| self.roll((0, h.1))));
            let (mut questions, mut answers) = (0, 0);
            let (mut noted, mut work, mut held, mut look) = (0, None, 0, 0);
            // What the session keeps meanwhile, and when it lets go of the keys that are down.
            let (mut waiting, mut keys, mut lets_go) = (Waiting::default(), 0, None);
            for t in (5..ms).step_by(5) {
                if t >= next_stall {
                    stalled = t + self.roll(self.stalls);
                    next_stall = stalled + self.roll((500, 3500));
                }
                let hold = w.held.is_some();
                held += if hold { 5 } else { 0 };
                let ask = || Hold { on: hold, turn: 0, types: false };
                let mut arrives = std::iter::from_fn(|| waiting.next(ask)).count() > 0;
                if t >= viewer {
                    // It presses key after key, and lets go of them when that has to wait.
                    keys += 1;
                    arrives |= waiting.takes(Action::Input(InputEvent::Key { usage: 4 + keys % 20, down: !hold }), ask).is_some();
                    viewer = t + self.roll(self.viewer);
                }
                lets_go = if hold { lets_go.or_else(|| Some(t + self.roll((0, 50)) * 5)) } else { None };
                if arrives || lets_go == Some(t) {
                    noted = t;
                    queue.push(t + self.roll((0, 10)));
                }
                if here.is_some_and(|h| t >= h) {
                    queue.push(t);
                    here = self.here.map(|h| t + self.roll(h));
                }
                if self.works && work.is_none_or(|w| t > w + 50) && !w.no_work(at(t)) {
                    work = Some(t + self.roll((20, 180)) * 5);
                    queue.extend([t + 50, work.unwrap_or(0) + 100, work.unwrap_or(0) + 500]);
                }
                if work == Some(t) {
                    noted = t;
                }
                // One turn of the desktop's loop. The worst order: first the time that ran out.
                let mut turn = |t: u64| {
                    if t < stalled {
                        return false;
                    }
                    idle |= t >= last + u64::from(IDLE_MS);
                    if queue.iter().any(|q| *q <= t) {
                        (idle, last) = (false, t);
                        queue.retain(|q| *q > t);
                    }
                    true
                };
                turn(t);
                if t >= look {
                    look = t + 100;
                    // The questions are answered before the input that came in the same moment.
                    // Now and then an answer is late, although the desktop works.
                    loop {
                        match heard.step(answers, noted, MS * (t - noted) as u32, at(t)) {
                            Step::Ask => questions += 1,
                            Step::Wait if turn(t) && answers < questions && (look / 100) % 7 != 0 => answers += 1,
                            Step::Wait | Step::Known => break,
                        }
                    }
                    let busy = work.is_some_and(|w| t < w);
                    let own_work = work.is_some_and(|w| MS * (t as u32) < MS * (w as u32) + SETTLES);
                    let quiet = if busy { 0 } else { t - noted };
                    if w.see(idle, MS * quiet as u32, heard.done(noted).filter(|_| !own_work), at(t)) {
                        return (Some(t), held);
                    }
                }
            }
            (None, held)
        }
    }

    /// Every pace of the viewer, on an idle and on a busy computer.
    fn rooms() -> impl Iterator<Item = Room> {
        let paces = [(50, 50), (50, 150), (250, 250), (300, 300), (420, 480), (600, 600), (700, 900), (1000, 1000), (1150, 1150), (50, 1150)];
        paces.into_iter().flat_map(|viewer| [(0, 0), (100, 300), (300, 900)].map(|stalls| (viewer, stalls))).flat_map(|(viewer, stalls)| {
            (0..8).map(move |n| Room { dice: n * 7919 + viewer.0 + stalls.1, viewer, here: None, stalls, works: false })
        })
    }

    /// Single keys, pressed while the viewer is busy all the time.
    #[test]
    fn a_key_now_and_then_is_noticed_while_the_viewer_types() {
        let mut late = Vec::new();
        for here in [(600, 600), (1000, 1000), (2000, 2000), (200, 2000)] {
            for r in rooms() {
                let what = format!("viewer {:?}, here {here:?}, stalls {:?}, dice {}", r.viewer, r.stalls, r.dice);
                // A desktop that hangs for up to a second all the time may need one more try.
                let limit = if r.stalls.1 > 300 { 90_000 } else { 30_000 };
                for works in [false, true] {
                    let r = Room { here: Some(here), works, ..r };
                    match r.noticed(600_000).0 {
                        Some(t) if t <= limit => {}
                        t => late.push(format!("{what}, works {works}: {t:?}")),
                    }
                }
            }
        }
        assert!(late.is_empty(), "{} times too late: {late:#?}", late.len());
    }

    #[test]
    fn nobody_is_taken_for_somebody() {
        for works in [false, true] {
            for r in rooms() {
                let what = format!("viewer {:?}, stalls {:?}, dice {}, works {works}", r.viewer, r.stalls, r.dice);
                let (seen, held) = (Room { works, ..r }).noticed(600_000);
                assert_eq!(seen, None, "{what}");
                assert!(held <= if works { 90_000 } else { 60_000 }, "{what}: the viewer waited {held} ms");
            }
        }
    }

    #[test]
    fn what_the_desktop_says_about_the_viewers_input() {
        let (now, mut h, mut answers) = (Instant::now(), Heard::default(), 0);
        // Two questions, the second one after the first answer; `took`: until the last answer.
        let mut both = |h: &mut Heard, input, quiet, from: Duration, took: Duration| {
            for _ in 0..2 {
                assert!(matches!(h.step(answers, input, quiet, now + from), Step::Ask));
                assert!(matches!(h.step(answers, input, quiet, now + from), Step::Wait));
                answers += 1;
            }
            assert!(matches!(h.step(answers, input, quiet, now + from + took), Step::Known));
        };
        both(&mut h, 1, MS, MS, MS);
        assert_eq!(h.done(1), None, "too new: perhaps on its way");
        both(&mut h, 1, NOTED, MS, MS);
        assert_eq!((h.done(1), h.done(2)), (Some(Duration::ZERO), None));
        // It hung for a second. The questions began before that.
        both(&mut h, 1, PAUSE, MS * 102, MS * 1000);
        assert_eq!(h.done(1), Some(MS * 100));
        both(&mut h, 2, PAUSE, MS * 1200, MS);
        assert_eq!((h.done(1), h.done(2)), (None, Some(Duration::ZERO)));
    }

    /// A display that Glide itself adds or changes looks like use of this computer to Hyprland.
    #[test]
    fn glides_own_work_on_the_displays_does_not_count() {
        {
            let _busy = busy();
            assert_eq!(since_viewer(), Duration::ZERO);
        }
        assert!(since_viewer() < PAUSE && now_us().saturating_sub(WORKED.load(Ordering::SeqCst)) < 1_000_000);
    }

    #[test]
    fn tables_are_as_long_as_the_desktop_wants() {
        let table = |entries, top| {
            let mut all = Vec::new();
            std::io::Read::read_to_end(&mut ramps(entries, top).unwrap(), &mut all).unwrap();
            all.as_chunks().0.iter().map(|n| u16::from_ne_bytes(*n)).collect::<Vec<_>>()
        };
        assert_eq!(table(256, 0), [0; 768], "black");
        let plain = table(256, u16::MAX);
        assert_eq!((plain.len(), &plain[..3], &plain[254..258], plain[767]), (768, &[0, 257, 514][..], &[65278, 65535, 0, 257][..], 65535));
        assert_eq!((table(4096, u16::MAX)[4095], table(1, u16::MAX), table(0, 0)), (65535, vec![0; 3], vec![]));
    }

    /// In a desktop session, for `SECS` seconds: moves the pointer as a viewer does, every `MIN` to `MAX` ms, and says
    /// when somebody else uses the computer.
    #[test]
    #[ignore = "needs a Wayland desktop"]
    fn a_busy_viewer_on_this_desktop() {
        use super::super::inject::{Devices, Virtual};
        let env = |k: &str, or: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
        let (secs, pace) = (env("SECS", 20), (env("MIN", 50), env("MAX", 1150)));
        let mut c = Cover::open().or_else(|_| Cover::connect(false)).unwrap();
        let name = screens(&c.desktop).next().unwrap().name.clone();
        c.since = Instant::now();
        let end = c.since + Duration::from_secs(secs);
        let viewer = std::thread::spawn(move || {
            let mut dice = Room { dice: now_us(), viewer: pace, here: None, stalls: (0, 0), works: false };
            let mut d = Virtual::new(&name).unwrap();
            let mut n = 0;
            while Instant::now() < end {
                n += 1;
                while hold().on {
                    std::thread::sleep(MS * 5);
                }
                note_injected();
                d.motion(0.4 + 0.001 * (n % 100) as f32, 0.5);
                d.flush().unwrap();
                std::thread::sleep(MS * dice.roll(pace) as u32);
            }
            n
        });
        let (mut seen, mut looks, mut slowest) = (None, 0, Duration::ZERO);
        while Instant::now() < end && seen.is_none() {
            let from = Instant::now();
            seen = c.look().unwrap().then(|| c.since.elapsed());
            slowest = slowest.max(from.elapsed());
            looks += 1;
            std::thread::sleep(MS * 100);
        }
        println!("somebody: {seen:?}; {looks} looks, the longest took {slowest:?}, done: {:?}", c.heard.viewer.is_some());
        drop(c);
        println!("the viewer's inputs: {}", viewer.join().unwrap());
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

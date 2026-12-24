//! The viewer's game controllers (PROTOCOL.md §11): which ones the host has, what it is told about them, and when
//! their motors run. Everything here is decided from what it is handed; a thread of its own (`start`) reads
//! the controllers of the system (`Source`) meanwhile, so that neither the window nor a slow driver delays
//! the other.
//!
//! States go to the host only while the window has the keyboard. The window has to keep saying so: once it
//! hangs, that counts as the end of it.

use crate::pads::{PadKind, PadMsg, PadState, CONFIRM_AFTER, EXPIRE_AFTER, PADS_IMPOSSIBLE, PADS_MISSING, PADS_OFF, PADS_OK, PAD_CONNECTED, PAD_FEATURE_RUMBLE, PAD_TOO_MANY, STATE_SPACING};
use crate::protocol::{ClientMsg, HostType};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// A controller of this computer, for as long as it is connected.
pub type Id = u64;

/// What happens to this computer's controllers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum News {
    Plugged { id: Id, kind: PadKind, rumble: bool },
    State { id: Id, state: PadState },
    Gone { id: Id },
}

/// What matters now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Turned off: no controller is even opened.
    Nothing,
    /// What comes and goes.
    Presence,
    /// Also what is pressed.
    States,
}

/// How a system hands out its controllers.
pub trait Source {
    /// Waits for news up to `limit`, or until the waker is used. When states are wanted for the first time (again),
    /// it gives those of all controllers without waiting.
    fn wait(&mut self, limit: Duration, want: Want, news: &mut Vec<News>);
    /// This user's own windows have what is pressed on this computer: no lock screen, no admin prompt. For systems
    /// where the window isn't told. Asked before anything is sent.
    fn ours(&self) -> bool {
        true
    }
    /// The strong and the weak motor, until this is called again.
    fn motors(&mut self, id: Id, strong: u16, weak: u16);
}

/// Ends the `wait` of a `Source`, from any thread.
pub type Waker = Box<dyn Fn() + Send + Sync>;

#[derive(Debug, PartialEq)]
enum Out {
    Send(ClientMsg),
    Motors(Id, u16, u16),
    /// For the user.
    Note(String),
}

struct Device {
    kind: PadKind,
    rumble: bool,
    state: PadState,
    /// Buttons that were down before the window got the keyboard, until they are released.
    masked: u32,
    pad: Pad,
    /// What the host has, and since when.
    sent: PadState,
    sent_at: Instant,
    motors: (u16, u16),
    motors_at: Instant,
}

/// Its place on the host.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Pad {
    None,
    Asked(u8),
    Has(u8),
    /// The host didn't take it.
    Refused,
}

impl Pad {
    fn number(self) -> Option<u8> {
        match self {
            Pad::Asked(n) | Pad::Has(n) => Some(n),
            _ => None,
        }
    }
}

pub(crate) struct Pads {
    /// The setting.
    on: bool,
    active: bool,
    /// The host's `PadCaps`: status, how many, features. None = it can't, or hasn't said yet.
    caps: Option<(u8, u8, u32)>,
    /// Messages reach this connection's host now.
    ready: bool,
    host: Option<HostType>,
    devices: BTreeMap<Id, Device>,
    /// Why nothing happens was said on this connection.
    explained: bool,
}

impl Pads {
    pub(crate) fn new(on: bool) -> Pads {
        Pads { on, active: false, caps: None, ready: false, host: None, devices: BTreeMap::new(), explained: false }
    }

    /// A connection starts or ends.
    fn restart(&mut self, out: &mut Vec<Out>) {
        (self.caps, self.ready) = (None, false);
        self.explained = false;
        self.forget_all(out);
    }

    /// The host has none of them any more.
    fn forget_all(&mut self, out: &mut Vec<Out>) {
        for (id, d) in &mut self.devices {
            d.pad = Pad::None;
            d.sent = PadState::default();
            still(*id, d, out);
        }
    }

    fn turn(&mut self, on: bool, out: &mut Vec<Out>) {
        if std::mem::replace(&mut self.on, on) == on {
            return;
        }
        if !on {
            for n in self.devices.values().filter_map(|d| d.pad.number()) {
                out.push(Out::Send(ClientMsg::Pad(PadMsg::Detach { pad: n })));
            }
            self.forget_all(out);
        }
        self.lend(out);
    }

    /// The window has the keyboard now, or not.
    fn focus(&mut self, active: bool, now: Instant, out: &mut Vec<Out>) {
        if std::mem::replace(&mut self.active, active) == active {
            return;
        }
        if active {
            for d in self.devices.values_mut() {
                d.masked = d.state.buttons;
                tell(d, true, now, out);
            }
            return;
        }
        // The window releases its keys too, but maybe it can't any more.
        if self.devices.values().any(|d| !d.sent.at_rest()) {
            out.push(Out::Send(ClientMsg::ReleaseAll));
        }
        for (id, d) in &mut self.devices {
            d.sent = PadState::default();
            still(*id, d, out);
        }
    }

    fn host_says(&mut self, m: PadMsg, now: Instant, out: &mut Vec<Out>) {
        match m {
            PadMsg::Caps { status, max_pads, features } => {
                self.caps = Some((status, max_pads, features));
                if status != PADS_OK {
                    self.forget_all(out);
                }
                self.explained = false;
                self.lend(out);
            }
            PadMsg::Result { pad, result } => {
                let Some((id, d)) = self.devices.iter_mut().find(|(_, d)| d.pad.number() == Some(pad)) else { return };
                if result == PAD_CONNECTED {
                    if d.pad == Pad::Asked(pad) {
                        d.pad = Pad::Has(pad);
                        out.push(Out::Note(format!("Controller connected to {}", HostType::the(self.host))));
                    }
                    if self.active {
                        d.masked = d.state.buttons;
                        tell(d, true, now, out);
                    }
                    return;
                }
                d.pad = Pad::Refused;
                d.sent = PadState::default();
                still(*id, d, out);
                let the = HostType::the(self.host);
                out.push(Out::Note(if result == PAD_TOO_MANY { format!("No room for another controller on {the}") } else { format!("The controller couldn’t be connected to {the}") }));
            }
            PadMsg::Rumble { pad, strong, weak } => {
                let active = self.active;
                let Some((id, d)) = self.devices.iter_mut().find(|(_, d)| d.pad == Pad::Has(pad)) else { return };
                if active {
                    d.motors_at = now;
                    run(*id, d, (strong, weak), out);
                }
            }
            // Only a viewer says these.
            PadMsg::Attach { .. } | PadMsg::State { .. } | PadMsg::Detach { .. } => {}
        }
    }

    fn news(&mut self, n: News, now: Instant, out: &mut Vec<Out>) {
        match n {
            News::Plugged { id, kind, rumble } => {
                self.news(News::Gone { id }, now, out);
                let rest = PadState::default();
                self.devices.insert(id, Device { kind, rumble, state: rest, masked: 0, pad: Pad::None, sent: rest, sent_at: now, motors: (0, 0), motors_at: now });
                self.lend(out);
            }
            News::State { id, state } => {
                let Some(d) = self.devices.get_mut(&id) else { return };
                let pressed = state.buttons & !d.state.buttons != 0;
                d.state = state;
                d.masked &= state.buttons;
                if self.active {
                    tell(d, false, now, out);
                    if pressed {
                        self.explain(out);
                    }
                }
            }
            News::Gone { id } => {
                let Some(d) = self.devices.remove(&id) else { return };
                if let Some(pad) = d.pad.number() {
                    out.push(Out::Send(ClientMsg::Pad(PadMsg::Detach { pad })));
                }
                self.lend(out);
            }
        }
    }

    /// Offers the host every controller it has room for.
    fn lend(&mut self, out: &mut Vec<Out>) {
        let Some((PADS_OK, max, features)) = self.caps.filter(|_| self.on && self.ready) else { return };
        let mut taken: Vec<u8> = self.devices.values().filter_map(|d| d.pad.number()).collect();
        for d in self.devices.values_mut().filter(|d| d.pad == Pad::None) {
            let Some(pad) = (0..max.min(crate::pads::PADS_MAX)).find(|n| !taken.contains(n)) else { return };
            taken.push(pad);
            d.pad = Pad::Asked(pad);
            let features = if d.rumble { features & PAD_FEATURE_RUMBLE } else { 0 };
            out.push(Out::Send(ClientMsg::Pad(PadMsg::Attach { pad, kind: d.kind, features })));
        }
    }

    /// Somebody tries to play where that can't work: says why, once.
    fn explain(&mut self, out: &mut Vec<Out>) {
        let Some((status, ..)) = self.caps.filter(|c| c.0 != PADS_OK && self.on && !self.explained) else { return };
        self.explained = true;
        out.push(Out::Note(cannot(status, self.host)));
    }

    /// Repeats and ends what is due.
    fn tick(&mut self, now: Instant, out: &mut Vec<Out>) {
        for (id, d) in &mut self.devices {
            if d.motors != (0, 0) && now.saturating_duration_since(d.motors_at) >= EXPIRE_AFTER {
                still(*id, d, out);
            }
            if self.active {
                tell(d, false, now, out);
            }
        }
    }

    /// When `tick` has something to do next.
    fn due_in(&self, now: Instant) -> Option<Duration> {
        let left = |since: Instant, d: Duration| d.saturating_sub(now.saturating_duration_since(since));
        let due = |d: &Device| {
            let motors = (d.motors != (0, 0)).then(|| left(d.motors_at, EXPIRE_AFTER));
            let state = match d.pad {
                Pad::Has(_) if self.active && d.to_send() != d.sent => Some(left(d.sent_at, STATE_SPACING)),
                Pad::Has(_) if self.active && !d.sent.at_rest() => Some(left(d.sent_at, CONFIRM_AFTER)),
                _ => None,
            };
            [motors, state].into_iter().flatten().min()
        };
        self.devices.values().filter_map(due).min()
    }

    fn want(&self) -> Want {
        match self.on {
            false => Want::Nothing,
            true if self.active && self.caps.is_some() => Want::States,
            true => Want::Presence,
        }
    }
}

impl Device {
    fn to_send(&self) -> PadState {
        PadState { buttons: self.state.buttons & !self.masked, ..self.state }
    }
}

/// Sends the state if there is something new in it, or if it has to be confirmed.
fn tell(d: &mut Device, at_once: bool, now: Instant, out: &mut Vec<Out>) {
    let Pad::Has(pad) = d.pad else { return };
    let (state, since) = (d.to_send(), now.saturating_duration_since(d.sent_at));
    let due = at_once || if state == d.sent { !state.at_rest() && since >= CONFIRM_AFTER } else { state.buttons != d.sent.buttons || since >= STATE_SPACING };
    if due {
        (d.sent, d.sent_at) = (state, now);
        out.push(Out::Send(ClientMsg::Pad(PadMsg::State { pad, state })));
    }
}

fn run(id: Id, d: &mut Device, motors: (u16, u16), out: &mut Vec<Out>) {
    if d.rumble && std::mem::replace(&mut d.motors, motors) != motors {
        out.push(Out::Motors(id, motors.0, motors.1));
    }
}

fn still(id: Id, d: &mut Device, out: &mut Vec<Out>) {
    run(id, d, (0, 0), out);
}

/// Why controllers do nothing on this host.
fn cannot(status: u8, host: Option<HostType>) -> String {
    let the = HostType::the(host);
    match (status, host) {
        (PADS_MISSING, Some(HostType::Windows)) => "Game controllers need the ViGEmBus driver on the other PC, and it isn’t installed there".into(),
        (PADS_MISSING, Some(HostType::Linux)) => "Game controllers aren’t set up on the Linux computer yet: its Glide log says how".into(),
        (PADS_MISSING, _) => format!("Something is missing on {the} for game controllers"),
        (PADS_OFF, _) => format!("Game controllers are turned off on {the}"),
        (PADS_IMPOSSIBLE, Some(HostType::Mac)) => "Game controllers can’t be used on a Mac yet".into(),
        _ => format!("Game controllers can’t be used on {the}"),
    }
}

enum Cmd {
    Restart,
    Ready,
    Host(PadMsg),
    HostType(Option<HostType>),
    /// The window is alive, and has the keyboard or not.
    Focus(bool),
    On(bool),
}

/// The running thread. Dropping it stops the motors and ends it soon.
pub struct Running {
    cmds: Arc<Mutex<(Vec<Cmd>, bool)>>,
    wake: Waker,
}

/// The window says that it has the keyboard at least this often (`Running::focus`).
pub const FOCUS_EVERY: Duration = Duration::from_millis(500);

/// Reads the controllers of `source` from now on. `send` and `note` are called on its thread: messages for the host,
/// and lines for the user.
pub fn start<S: Source>(on: bool, wake: Waker, source: impl FnOnce() -> S + Send + 'static, send: impl Fn(ClientMsg) + Send + 'static, note: impl Fn(&str) + Send + 'static) -> Running {
    let cmds: Arc<Mutex<(Vec<Cmd>, bool)>> = Arc::default();
    let inbox = cmds.clone();
    let spawned = thread::Builder::new().name("glide-pads".into()).spawn(move || {
        let (mut source, mut pads, mut news) = (source(), Pads::new(on), vec![]);
        let mut said = Instant::now();
        loop {
            let (todo, over) = {
                let mut i = inbox.lock().unwrap_or_else(|e| e.into_inner());
                (std::mem::take(&mut i.0), i.1)
            };
            let (now, mut out) = (Instant::now(), vec![]);
            // What was pressed while nobody looked was pressed before the window had the keyboard.
            if pads.on && !pads.active && todo.iter().any(|c| matches!(c, Cmd::Focus(true))) {
                source.wait(Duration::ZERO, Want::States, &mut news);
                news.drain(..).for_each(|n| pads.news(n, now, &mut out));
            }
            for c in todo {
                match c {
                    Cmd::Restart => pads.restart(&mut out),
                    Cmd::Ready => {
                        pads.ready = true;
                        pads.lend(&mut out);
                    }
                    Cmd::Host(m) => pads.host_says(m, now, &mut out),
                    Cmd::HostType(t) => pads.host = t,
                    Cmd::Focus(on) => {
                        said = now;
                        pads.focus(on && source.ours(), now, &mut out);
                    }
                    Cmd::On(on) => pads.turn(on, &mut out),
                }
            }
            if pads.active && (now.saturating_duration_since(said) >= EXPIRE_AFTER || !source.ours()) {
                pads.focus(false, now, &mut out);
            }
            news.drain(..).for_each(|n| pads.news(n, now, &mut out));
            pads.tick(now, &mut out);
            if over {
                pads.turn(false, &mut out);
            }
            for o in out {
                match o {
                    Out::Send(m) => send(m),
                    Out::Motors(id, strong, weak) => source.motors(id, strong, weak),
                    Out::Note(text) => note(&text),
                }
            }
            if over {
                return;
            }
            let limit = pads.due_in(now).unwrap_or(FOCUS_EVERY).min(FOCUS_EVERY);
            source.wait(limit, pads.want(), &mut news);
        }
    });
    if let Err(e) = spawned {
        crate::viewer_log!("no game controllers: {e}");
    }
    Running { cmds, wake }
}

impl Running {
    fn tell(&self, c: Cmd) {
        self.cmds.lock().unwrap_or_else(|e| e.into_inner()).0.push(c);
        (self.wake)();
    }
    /// A connection starts. Before the first message of its host.
    pub fn connected(&self) {
        self.tell(Cmd::Restart);
    }
    /// Messages can be sent to it.
    pub fn ready(&self) {
        self.tell(Cmd::Ready);
    }
    pub fn disconnected(&self) {
        self.tell(Cmd::Restart);
    }
    pub fn host(&self, m: PadMsg) {
        self.tell(Cmd::Host(m));
    }
    pub fn host_type(&self, t: Option<HostType>) {
        self.tell(Cmd::HostType(t));
    }
    /// The window has the keyboard, and nothing of Glide's own has taken it. Again every `FOCUS_EVERY`.
    pub fn focus(&self, on: bool) {
        self.tell(Cmd::Focus(on));
    }
    pub fn turn(&self, on: bool) {
        self.tell(Cmd::On(on));
    }
}

impl Running {
    /// Lets go of the controllers.
    pub fn stop(&self) {
        self.cmds.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        (self.wake)();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use crate::pads::{button::*, PAD_FAILED};

    struct Rig {
        pads: Pads,
        t: Instant,
    }

    const CAPS: PadMsg = PadMsg::Caps { status: PADS_OK, max_pads: 2, features: PAD_FEATURE_RUMBLE };

    impl Rig {
        /// Connected to a host with room for two, and the window has the keyboard.
        fn new() -> Rig {
            let mut r = Rig { pads: Pads::new(true), t: Instant::now() };
            (r.pads.host, r.pads.ready) = (Some(HostType::Windows), true);
            r.host(CAPS);
            r.focus(true);
            r
        }
        fn go(&mut self, f: impl FnOnce(&mut Pads, Instant, &mut Vec<Out>)) -> Vec<Out> {
            let mut out = vec![];
            f(&mut self.pads, self.t, &mut out);
            out
        }
        fn host(&mut self, m: PadMsg) -> Vec<Out> {
            self.go(|p, t, o| p.host_says(m, t, o))
        }
        fn focus(&mut self, on: bool) -> Vec<Out> {
            self.go(|p, t, o| p.focus(on, t, o))
        }
        fn plug(&mut self, id: Id) -> Vec<Out> {
            self.go(|p, t, o| p.news(News::Plugged { id, kind: PadKind::Xbox, rumble: true }, t, o))
        }
        fn state(&mut self, id: Id, buttons: u32, left_x: i16) -> Vec<Out> {
            self.go(|p, t, o| p.news(News::State { id, state: PadState { buttons, left_x, ..Default::default() } }, t, o))
        }
        fn after(&mut self, ms: u64) -> Vec<Out> {
            self.t += Duration::from_millis(ms);
            self.go(|p, t, o| p.tick(t, o))
        }
        /// Plugged in here and connected there.
        fn with(ids: &[Id]) -> Rig {
            let mut r = Rig::new();
            for (n, id) in ids.iter().enumerate() {
                assert_eq!(r.plug(*id), [attach(n as u8)]);
                r.host(PadMsg::Result { pad: n as u8, result: PAD_CONNECTED });
            }
            r
        }
    }

    fn msg(m: PadMsg) -> Out {
        Out::Send(ClientMsg::Pad(m))
    }
    fn attach(pad: u8) -> Out {
        msg(PadMsg::Attach { pad, kind: PadKind::Xbox, features: PAD_FEATURE_RUMBLE })
    }
    fn detach(pad: u8) -> Out {
        msg(PadMsg::Detach { pad })
    }
    fn at(pad: u8, buttons: u32, left_x: i16) -> Out {
        msg(PadMsg::State { pad, state: PadState { buttons, left_x, ..Default::default() } })
    }

    #[test]
    fn controllers_get_the_first_free_place() {
        let mut r = Rig { pads: Pads::new(true), t: Instant::now() };
        assert_eq!(r.plug(7), [], "the host hasn't said that it can");
        r.plug(8);
        r.plug(9);
        assert_eq!(r.host(CAPS), [], "nothing could be sent yet");
        r.pads.ready = true;
        assert_eq!(r.go(|p, _, o| p.lend(o)), [attach(0), attach(1)]);
        assert_eq!(r.host(PadMsg::Result { pad: 1, result: PAD_CONNECTED }).len(), 1);
        // The third one waits for a place.
        assert_eq!(r.go(|p, t, o| p.news(News::Gone { id: 7 }, t, o)), [detach(0), attach(0)]);
        // The host can't any more, and then it can.
        assert_eq!(r.host(PadMsg::Caps { status: PADS_OFF, max_pads: 0, features: 0 }), []);
        assert_eq!(r.host(CAPS), [attach(0), attach(1)]);
        assert_eq!(r.go(|p, _, o| p.restart(o)), []);
        r.pads.ready = true;
        assert_eq!(r.host(CAPS), [attach(0), attach(1)], "another connection");
        // Off, and on again.
        assert_eq!(r.go(|p, _, o| p.turn(false, o)), [detach(0), detach(1)]);
        assert_eq!(r.host(CAPS), []);
        assert_eq!(r.go(|p, _, o| p.turn(true, o)), [attach(0), attach(1)]);
        // A place number outside the protocol's isn't used, whatever the host says.
        let mut r = Rig { pads: Pads::new(true), t: Instant::now() };
        (0..20).for_each(|id| drop(r.plug(id)));
        r.pads.ready = true;
        assert_eq!(r.host(PadMsg::Caps { status: PADS_OK, max_pads: 255, features: 0 }).len(), 16);
    }

    #[test]
    fn states_go_out_when_something_changed() {
        let mut r = Rig::new();
        r.plug(1);
        assert_eq!(r.state(1, SOUTH, 5), [], "the host hasn't connected it yet");
        // At once, but without the button that was down before.
        let out = r.host(PadMsg::Result { pad: 0, result: PAD_CONNECTED });
        assert_eq!(out, [Out::Note("Controller connected to the other PC".into()), at(0, 0, 5)]);
        r.after(10);
        assert_eq!(r.state(1, 0, 5), []);
        assert_eq!(r.state(1, SOUTH, 5), [at(0, SOUTH, 5)]);
        // Sticks at most 250 times a second; a button never waits.
        assert_eq!(r.state(1, SOUTH, 6), []);
        assert!(r.pads.due_in(r.t).unwrap() <= STATE_SPACING);
        assert_eq!(r.after(4), [at(0, SOUTH, 6)]);
        assert_eq!(r.state(1, SOUTH, 7), []);
        assert_eq!(r.state(1, 0, 7), [at(0, 0, 7)]);
        // Confirmed while it isn't at rest.
        assert_eq!(r.after(499), []);
        assert_eq!(r.after(1), [at(0, 0, 7)]);
        assert_eq!(r.after(500), [at(0, 0, 7)]);
        r.after(10);
        assert_eq!(r.state(1, 0, 0), [at(0, 0, 0)]);
        assert_eq!((r.after(5000), r.pads.due_in(r.t)), (vec![], None));
    }

    #[test]
    fn only_while_the_window_has_the_keyboard() {
        let mut r = Rig::with(&[1]);
        r.after(10);
        r.state(1, SOUTH, 9);
        r.host(PadMsg::Rumble { pad: 0, strong: 5, weak: 6 });
        assert_eq!(r.focus(false), [Out::Send(ClientMsg::ReleaseAll), Out::Motors(1, 0, 0)]);
        assert_eq!(r.focus(false), []);
        // A game here is played with it meanwhile.
        assert_eq!((r.state(1, EAST, 100), r.after(600)), (vec![], vec![]));
        assert_eq!(r.host(PadMsg::Rumble { pad: 0, strong: 5, weak: 6 }), []);
        // Sticks count at once, the button only when it is pressed again.
        assert_eq!(r.focus(true), [at(0, 0, 100)]);
        r.after(10);
        assert_eq!(r.state(1, EAST | NORTH, 100), [at(0, NORTH, 100)]);
        assert_eq!(r.state(1, 0, 100), [at(0, 0, 100)]);
        assert_eq!(r.state(1, EAST, 100), [at(0, EAST, 100)]);
        r.state(1, 0, 0);
        assert_eq!(r.focus(false), [], "at rest: nothing to release");
    }

    #[test]
    fn motors_stop_by_themselves() {
        let mut r = Rig::with(&[1, 2]);
        let shake = |strong| PadMsg::Rumble { pad: 1, strong, weak: 0 };
        assert_eq!(r.host(shake(9)), [Out::Motors(2, 9, 0)]);
        r.after(1000);
        assert_eq!(r.host(shake(9)), [], "it goes on");
        assert_eq!(r.after(1999), []);
        assert_eq!(r.after(1), [Out::Motors(2, 0, 0)]);
        r.host(shake(9));
        assert_eq!(r.host(shake(0)), [Out::Motors(2, 0, 0)]);
        r.host(shake(9));
        assert_eq!(r.go(|p, _, o| p.restart(o)), [Out::Motors(2, 0, 0)], "the connection is over");
    }

    #[test]
    fn it_says_why_nothing_happens() {
        let mut r = Rig::new();
        r.host(PadMsg::Caps { status: PADS_MISSING, max_pads: 0, features: 0 });
        assert_eq!(r.plug(1), [], "having one connected isn't using it");
        assert_eq!(r.state(1, 0, 900), []);
        let note = "Game controllers need the ViGEmBus driver on the other PC, and it isn’t installed there";
        assert_eq!(r.state(1, SOUTH, 0), [Out::Note(note.into())]);
        r.state(1, 0, 0);
        assert_eq!(r.state(1, SOUTH, 0), [], "once");
        assert_eq!(cannot(PADS_IMPOSSIBLE, Some(HostType::Mac)), "Game controllers can’t be used on a Mac yet");
        assert_eq!(cannot(77, None), format!("Game controllers can’t be used on {}", HostType::the(None)));
        // Refused, also later on.
        let mut r = Rig::with(&[1]);
        r.after(10);
        r.state(1, SOUTH, 0);
        assert_eq!(r.host(PadMsg::Result { pad: 0, result: PAD_FAILED }), [Out::Note("The controller couldn’t be connected to the other PC".into())]);
        assert_eq!((r.state(1, EAST, 0), r.after(600)), (vec![], vec![]));
        r.plug(2);
        assert_eq!(r.host(PadMsg::Result { pad: 0, result: PAD_TOO_MANY }), [Out::Note("No room for another controller on the other PC".into())]);
    }

    /// The thread, with a source that a test feeds.
    #[test]
    fn a_window_that_hangs_lets_go() {
        use std::sync::mpsc;
        struct Fake(mpsc::Receiver<News>, Arc<AtomicBool>);
        impl Source for Fake {
            fn wait(&mut self, limit: Duration, _: Want, news: &mut Vec<News>) {
                news.extend(self.0.recv_timeout(limit.min(Duration::from_millis(5))).ok());
            }
            fn motors(&mut self, _: Id, _: u16, _: u16) {}
            fn ours(&self) -> bool {
                !self.1.load(Ordering::Relaxed)
            }
        }
        let locked = Arc::new(AtomicBool::new(false));
        let screen = locked.clone();
        let (feed, rx) = mpsc::channel();
        let (tx, sent) = mpsc::channel();
        let r = start(true, Box::new(|| {}), move || Fake(rx, screen), move |m| drop(tx.send(m)), |_| {});
        let next = || sent.recv_timeout(Duration::from_secs(5)).unwrap();
        r.connected();
        r.host(CAPS);
        r.ready();
        r.focus(true);
        feed.send(News::Plugged { id: 3, kind: PadKind::Xbox, rumble: false }).unwrap();
        assert_eq!(next(), ClientMsg::Pad(PadMsg::Attach { pad: 0, kind: PadKind::Xbox, features: 0 }));
        r.host(PadMsg::Result { pad: 0, result: PAD_CONNECTED });
        assert_eq!(Out::Send(next()), at(0, 0, 0));
        feed.send(News::State { id: 3, state: PadState { buttons: SOUTH, ..Default::default() } }).unwrap();
        assert_eq!(Out::Send(next()), at(0, SOUTH, 0));
        // The window says nothing more: confirmed for a while, and then let go.
        let end = Instant::now() + Duration::from_secs(5);
        while next() != ClientMsg::ReleaseAll {
            assert!(Instant::now() < end);
        }
        // The computer is locked, and the window doesn't know: what is held is let go of, and nothing else goes out.
        let press = |buttons| feed.send(News::State { id: 3, state: PadState { buttons, ..Default::default() } }).unwrap();
        press(0);
        r.focus(true);
        assert_eq!(Out::Send(next()), at(0, 0, 0));
        press(EAST);
        assert_eq!(Out::Send(next()), at(0, EAST, 0));
        locked.store(true, Ordering::Relaxed);
        while next() != ClientMsg::ReleaseAll {}
        press(SOUTH);
        r.focus(true);
        assert!(sent.recv_timeout(Duration::from_millis(200)).is_err(), "nothing from a locked computer");
        drop(r);
        assert_eq!(Out::Send(next()), detach(0));
        assert!(sent.recv_timeout(Duration::from_secs(5)).is_err(), "nothing more, and the thread ends");
    }
}

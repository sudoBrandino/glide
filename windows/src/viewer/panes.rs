//! The windows of a session (docs/PROTOCOL.md §13): the main stream's, and with *Show all displays* one
//! for every other display of the host. This decides which there should be and which streams the host is
//! asked for; the platform opens and closes them (`Panes::sides`, `Panes::main_open`).

use crate::displays::DisplayIdentity;
use crate::protocol::{HostType, MacDisplay};
use crate::render_queue::{RenderQueue, RenderReceiver};
use crate::streams::{self, Msg, MAX_STREAM};
use crate::viewer::session::{Feed, RenderCmd};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long to wait before a display that couldn't be shown is asked for again, at first and at most.
const AGAIN: Duration = Duration::from_secs(10);
const AGAIN_MAX: Duration = Duration::from_secs(60);
/// The next list of displays says what happened to one that is gone, or moved to another stream.
/// Should none come:
const NO_LIST: Duration = Duration::from_secs(2);

/// A window beside the main one. It keeps its place across reconnects, when the display is there again.
pub(crate) struct Side {
    pub(crate) feed: Feed,
    pub(crate) tx: Arc<RenderQueue<RenderCmd>>,
    /// For the thread that draws the window.
    rx: Mutex<Option<RenderReceiver<RenderCmd>>>,
    /// Its open stream; 0 = none now.
    stream: AtomicU8,
    /// Of `tx`, for that stream's frames.
    generation: AtomicU64,
    /// This stream has had a picture.
    started: AtomicBool,
    /// What it says over the picture.
    card: Mutex<Option<String>>,
}

impl Side {
    fn new() -> Arc<Side> {
        let (tx, rx) = RenderQueue::channel();
        Arc::new(Side { feed: Feed::new((0, 0, 60)), tx, rx: Mutex::new(Some(rx)), stream: AtomicU8::new(0), generation: AtomicU64::new(0), started: AtomicBool::new(false), card: Mutex::default() })
    }

    /// Once.
    pub(crate) fn receiver(&self) -> Option<RenderReceiver<RenderCmd>> {
        self.rx.lock().unwrap().take()
    }

    pub(crate) fn stream(&self) -> Option<u8> {
        Some(self.stream.load(Ordering::SeqCst)).filter(|&n| n != 0)
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Whether its stream has had a VideoConfig before this one.
    pub(crate) fn started(&self) -> bool {
        self.started.swap(true, Ordering::SeqCst)
    }

    pub(crate) fn card(&self) -> Option<String> {
        self.card.lock().unwrap().clone()
    }

    fn say(&self, text: Option<&str>) {
        let mut card = self.card.lock().unwrap();
        if card.as_deref() != text {
            *card = text.map(String::from);
            self.tx.send(RenderCmd::Status(card.clone()));
        }
    }
}

/// One of the session's windows.
#[derive(Clone)]
pub(crate) enum Pane {
    Main,
    Side(Arc<Side>),
}

impl PartialEq for Pane {
    fn eq(&self, other: &Pane) -> bool {
        match (self, other) {
            (Pane::Main, Pane::Main) => true,
            (Pane::Side(a), Pane::Side(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// The main stream, as the host has it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Main {
    #[default]
    On,
    Pausing,
    Paused,
    Resuming,
}

/// Why a display isn't shown.
struct Trouble {
    reason: u8,
    again: Instant,
    wait: Duration,
}

struct Extra {
    side: Arc<Side>,
    who: DisplayIdentity,
    /// Its id in this connection; 0 = no list yet.
    display: u32,
    /// Asked for, or open.
    stream: Option<u8>,
    trouble: Option<Trouble>,
}

pub(crate) struct Panes {
    /// The user wants every display.
    on: bool,
    /// How many extra streams the connected host sends; 0 = it can't, or there is no connection.
    max: u8,
    /// This connection's displays, once they came.
    list: Option<Vec<MacDisplay>>,
    main: Main,
    /// Its window is there.
    main_open: bool,
    /// The display it shows, or showed last.
    main_display: u32,
    extras: Vec<Extra>,
    /// Displays whose windows the user closed, until the session ends or they are asked for.
    closed: Vec<DisplayIdentity>,
    /// Streams to close whose window is gone, and those the host has yet to end.
    leaving: Vec<u8>,
    ending: Vec<u8>,
    /// The window in use, and which stream the host was told last.
    front: Pane,
    told: u8,
}

impl Default for Panes {
    fn default() -> Panes {
        Panes {
            on: false,
            max: 0,
            list: None,
            main: Main::On,
            main_open: true,
            main_display: 0,
            extras: Vec::new(),
            closed: Vec::new(),
            leaving: Vec::new(),
            ending: Vec::new(),
            front: Pane::Main,
            told: 0,
        }
    }
}

impl Panes {
    // What the platform needs to know.

    /// The host can show several displays at once, and has them.
    pub(crate) fn possible(&self) -> bool {
        self.max > 0 && self.list.as_ref().is_some_and(|l| l.len() >= 2)
    }

    /// Every display is shown, or will be once there are several.
    pub(crate) fn on(&self) -> bool {
        self.on
    }

    /// One display is shown and no others are about to be: the host may fit that one to this screen (§3.3).
    pub(crate) fn shows_one(&self) -> bool {
        !self.on || self.list.is_some() && self.main_open && self.single()
    }

    pub(crate) fn main_open(&self) -> bool {
        self.main_open
    }

    /// The other windows there should be.
    pub(crate) fn sides(&self) -> Vec<Arc<Side>> {
        self.extras.iter().map(|e| e.side.clone()).collect()
    }

    /// There is only one window now.
    pub(crate) fn single(&self) -> bool {
        self.extras.is_empty()
    }

    /// The display a window shows; 0 = none that is known.
    pub(crate) fn display_of(&self, p: &Pane) -> u32 {
        match p {
            Pane::Main => self.main_display,
            Pane::Side(s) => self.extras.iter().find(|e| Arc::ptr_eq(&e.side, s)).map_or(0, |e| e.display),
        }
    }

    /// A window's name when its display isn't in a list now.
    pub(crate) fn name_of(&self, s: &Arc<Side>) -> Option<&str> {
        self.extras.iter().find(|e| Arc::ptr_eq(&e.side, s)).map(|e| e.who.name.as_str())
    }

    /// The window that shows a display.
    pub(crate) fn pane_of(&self, display: u32) -> Option<Pane> {
        if display == 0 {
            return None;
        }
        if self.main_open && display == self.main_display {
            return Some(Pane::Main);
        }
        self.extras.iter().find(|e| e.display == display).map(|e| Pane::Side(e.side.clone()))
    }

    pub(crate) fn by_stream(&self, stream: u8) -> Option<Arc<Side>> {
        self.extras.iter().find(|e| e.stream == Some(stream)).map(|e| e.side.clone())
    }

    /// The displays with a picture and the streams they come from.
    fn shown(&self) -> Vec<(u32, u8)> {
        let main = (self.main_open && self.main == Main::On).then_some((self.main_display, 0));
        main.into_iter().chain(self.extras.iter().filter_map(|e| Some((e.display, e.side.stream()?)))).filter(|s| s.0 != 0).collect()
    }

    /// Where a pointer position goes that was measured over `from`'s picture: stream and position there.
    /// During a drag it may be outside, and lands on the display beside it. None = that window has no
    /// picture.
    pub(crate) fn position(&self, from: &Pane, x: f64, y: f64) -> Option<(u8, f64, f64)> {
        let stream = match from {
            Pane::Main => (self.main == Main::On).then_some(0),
            Pane::Side(s) => s.stream(),
        }?;
        // Only a drag outside the picture needs the list of neighbouring displays.
        if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
            return Some((stream, x, y));
        }
        let display = self.display_of(from);
        let shown = self.shown();
        let (to, x, y) = streams::cross(self.list.as_deref().unwrap_or_default(), |d| shown.iter().any(|s| s.0 == d), display, x, y);
        let stream = if to == display { stream } else { shown.iter().find(|s| s.0 == to)?.1 };
        Some((stream, x, y))
    }

    /// The displays in the order of the windows (the main one first), for full screen.
    pub(crate) fn places(&self) -> Vec<(Pane, Option<streams::Rect>)> {
        let place = |id| self.list.as_ref().and_then(|l| l.iter().find(|d| d.id == id)).map(streams::Rect::of);
        let main = self.main_open.then(|| (Pane::Main, place(self.main_display)));
        main.into_iter().chain(self.extras.iter().map(|e| (Pane::Side(e.side.clone()), place(e.display)))).collect()
    }

    // What the user does.

    /// *Show all displays*.
    pub(crate) fn turn(&mut self, on: bool) {
        self.on = on;
        self.closed.clear();
        self.arrange();
    }

    /// The user closes a window. False = it is the last one: that ends the session.
    pub(crate) fn close(&mut self, p: &Pane) -> bool {
        if self.extras.len() + usize::from(self.main_open) <= 1 {
            return false;
        }
        match p {
            Pane::Main => {
                self.main_open = false;
                let shown = self.list.as_ref().and_then(|l| l.iter().find(|d| d.id == self.main_display));
                self.closed.extend(shown.map(DisplayIdentity::of));
            }
            Pane::Side(s) => {
                let Some(i) = self.extras.iter().position(|e| Arc::ptr_eq(&e.side, s)) else { return true };
                self.closed.push(self.extras[i].who.clone());
                self.drop_extra(i);
            }
        }
        if self.front == *p {
            self.front = if self.main_open { Pane::Main } else { Pane::Side(self.extras[0].side.clone()) };
        }
        true
    }

    /// The user wants to see a display while all are shown: the window it is in, which may be a new one.
    pub(crate) fn show(&mut self, display: u32) -> Option<Pane> {
        if let Some(p) = self.pane_of(display) {
            return Some(p);
        }
        let list = self.list.as_deref()?;
        let who = list.iter().find(|d| d.id == display)?;
        self.closed.retain(|c| c.find(list) != Some(display) && *c != DisplayIdentity::of(who));
        if display == self.main_display {
            self.main_open = true;
        }
        self.arrange();
        self.pane_of(display)
    }

    /// The window in use.
    pub(crate) fn focus(&mut self, p: Pane) {
        self.front = p;
    }

    // What the host says.

    /// StreamCaps.
    pub(crate) fn on_caps(&mut self, max: u8) {
        self.max = max;
        self.arrange();
    }

    /// Its displays, and which of them the main stream shows (0 = none).
    pub(crate) fn on_displays(&mut self, streamed: u32, list: &[MacDisplay]) {
        self.list = Some(list.to_vec());
        if streamed != 0 {
            self.main_display = streamed;
        }
        self.arrange();
    }

    /// StreamState. What to write in the log.
    pub(crate) fn on_state(&mut self, stream: u8, open: bool, display: u32, reason: u8, now: Instant) -> Option<String> {
        if stream == 0 {
            self.main = if open { Main::On } else { Main::Paused };
            return Some(format!("the main stream {}", if open { "goes on" } else { "is paused" }));
        }
        if !open {
            self.leaving.retain(|&n| n != stream);
            self.ending.retain(|&n| n != stream);
        }
        let e = self.extras.iter_mut().find(|e| e.stream == Some(stream))?;
        if open {
            e.side.generation.store(e.side.tx.reset_keyframe_requests(), Ordering::SeqCst);
            e.side.started.store(false, Ordering::SeqCst);
            e.side.stream.store(stream, Ordering::SeqCst);
            return Some(format!("stream {stream} shows display {display}"));
        }
        e.side.stream.store(0, Ordering::SeqCst);
        e.stream = None;
        let before = e.trouble.as_ref().map(|t| t.wait);
        let wait = match reason {
            streams::REASON_ASKED => return None,
            streams::REASON_NO_DISPLAY | streams::REASON_TAKEN => NO_LIST,
            _ => before.map_or(AGAIN, |w| (w * 2).clamp(AGAIN, AGAIN_MAX)),
        };
        e.trouble = Some(Trouble { reason, again: now + wait, wait });
        Some(format!("stream {stream} ended: display {display}, reason {reason}"))
    }

    /// The first picture came: whatever was wrong is over.
    pub(crate) fn on_picture(&mut self, stream: u8) {
        if let Some(e) = self.extras.iter_mut().find(|e| e.stream == Some(stream)) {
            e.trouble = None;
        }
    }

    /// The connection ended. The windows stay for the next one, where only the main stream runs at first.
    pub(crate) fn lost(&mut self) {
        (self.max, self.list, self.main, self.told) = (0, None, Main::On, 0);
        self.leaving.clear();
        self.ending.clear();
        for e in &mut self.extras {
            e.side.stream.store(0, Ordering::SeqCst);
            (e.display, e.stream, e.trouble) = (0, None, None);
        }
    }

    fn drop_extra(&mut self, i: usize) {
        let e = self.extras.remove(i);
        e.side.stream.store(0, Ordering::SeqCst);
        self.leaving.extend(e.stream);
        if self.front == Pane::Side(e.side) {
            self.front = Pane::Main;
        }
    }

    /// Which windows there should be, from what is known now.
    fn arrange(&mut self) {
        let Some(list) = self.list.take() else { return };
        let several = self.on && self.max > 0;
        if !several {
            self.main_open = true;
        }
        // Each display once, also among equal ones that can't be told apart.
        let mut free: Vec<&MacDisplay> = list.iter().filter(|d| several && !(self.main_open && d.id == self.main_display)).collect();
        let mut i = 0;
        while i < self.extras.len() {
            let e = &mut self.extras[i];
            let left: Vec<MacDisplay> = free.iter().map(|d| (*d).clone()).collect();
            // In the same connection an id is always the same display.
            let id = if e.display != 0 { left.iter().find(|d| d.id == e.display).map(|d| d.id) } else { e.who.find(&left) };
            let Some(at) = id.and_then(|id| free.iter().position(|d| d.id == id)) else {
                self.drop_extra(i);
                continue;
            };
            let d = free.remove(at);
            (e.display, e.who) = (d.id, DisplayIdentity::of(d));
            i += 1;
        }
        for c in &self.closed {
            let left: Vec<MacDisplay> = free.iter().map(|d| (*d).clone()).collect();
            if let Some(id) = c.find(&left) {
                free.retain(|d| d.id != id);
            }
        }
        for d in free {
            if self.extras.len() < self.max.into() {
                self.extras.push(Extra { side: Side::new(), who: DisplayIdentity::of(d), display: d.id, stream: None, trouble: None });
            }
        }
        // The other windows went away with their displays.
        self.main_open |= self.extras.is_empty();
        self.list = Some(list);
    }

    /// What the host has to hear now. `view` = the size of the main window's picture.
    pub(crate) fn next(&mut self, view: (u16, u16), now: Instant) -> Vec<Msg<'static>> {
        let mut out = Vec::new();
        if self.max == 0 || self.list.is_none() {
            return out;
        }
        for stream in self.leaving.drain(..) {
            out.push(Msg::Close { stream });
            self.ending.push(stream);
        }
        match (self.main, self.main_open) {
            (Main::On, false) => {
                out.push(Msg::Close { stream: 0 });
                self.main = Main::Pausing;
            }
            (Main::Paused, true) => {
                out.push(Msg::Open { stream: 0, display: 0, view_w: view.0, view_h: view.1 });
                self.main = Main::Resuming;
            }
            _ => {}
        }
        let mut used: Vec<u8> = self.extras.iter().filter_map(|e| e.stream).chain(self.ending.iter().copied()).collect();
        for e in &mut self.extras {
            let waits = e.trouble.as_ref().is_some_and(|t| now < t.again);
            // Its window has to be there first, and say how large it is.
            let (view_w, view_h, _) = *e.side.feed.view.lock().unwrap();
            if e.stream.is_some() || e.display == 0 || waits || view_w == 0 || used.len() >= self.max.into() {
                continue;
            }
            let Some(stream) = (1..=MAX_STREAM).find(|n| !used.contains(n)) else { break };
            used.push(stream);
            e.stream = Some(stream);
            *e.side.feed.sent_view.lock().unwrap() = (view_w, view_h);
            out.push(Msg::Open { stream, display: e.display, view_w, view_h });
        }
        let front = match &self.front {
            Pane::Main => (self.main_open && self.main == Main::On).then_some(0),
            Pane::Side(s) => s.stream(),
        };
        if let Some(stream) = front.filter(|&n| n != self.told) {
            self.told = stream;
            out.push(Msg::Focus { stream });
        }
        out
    }

    /// Tells every other window what to say: what holds for the whole session, or what is wrong with its
    /// display.
    pub(crate) fn cards(&self, session: Option<&str>, host: Option<HostType>) {
        for e in &self.extras {
            let own = e.trouble.as_ref().and_then(|t| trouble(t.reason, host));
            e.side.say(session.or(own.as_deref()));
        }
    }
}

/// What to tell the user about a display that isn't shown. None = it will be known in a moment.
fn trouble(reason: u8, host: Option<HostType>) -> Option<String> {
    let the = HostType::the(host);
    let the = the[..1].to_uppercase() + &the[1..];
    match reason {
        streams::REASON_NO_DISPLAY | streams::REASON_TAKEN => None,
        streams::REASON_FULL => Some(format!("This display can’t be shown as well\n{the} can’t send more pictures at the same time. Close another display’s window to make room.")),
        _ => Some(format!("This display can’t be shown right now\n{the} couldn’t capture it. Glide tries again by itself.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(id: u32) -> MacDisplay {
        MacDisplay { id, x: (id as i32 - 1) * 1000, width: 1000, height: 500, vendor: 7, model: id, serial: id, name: format!("D{id}"), ..MacDisplay::default() }
    }

    fn desk(ids: &[u32]) -> Vec<MacDisplay> {
        ids.iter().map(|&i| display(i)).collect()
    }

    /// A session with a host that does what it is asked, and windows that open at once.
    struct Rig {
        p: Panes,
        now: Instant,
        /// What the host sends: stream and display.
        sent: Vec<(u8, u32)>,
        streamed: u32,
        focus: u8,
    }

    impl Rig {
        fn new(ids: &[u32], on: bool) -> Rig {
            let mut p = Panes::default();
            p.turn(on);
            let mut r = Rig { p, now: Instant::now(), sent: vec![], streamed: ids[0], focus: 0 };
            r.connect(ids);
            r
        }

        fn connect(&mut self, ids: &[u32]) {
            self.sent = vec![(0, self.streamed)];
            self.p.on_caps(7);
            self.list(ids);
        }

        fn list(&mut self, ids: &[u32]) {
            let streamed = self.sent.iter().find(|s| s.0 == 0).map_or(0, |s| s.1);
            self.p.on_displays(streamed, &desk(ids));
            self.run();
        }

        fn run(&mut self) {
            loop {
                for s in self.p.sides() {
                    *s.feed.view.lock().unwrap() = (800, 600, 60);
                }
                let out = self.p.next((640, 480), self.now);
                if out.is_empty() {
                    return;
                }
                for m in out {
                    match m {
                        Msg::Open { stream: 0, .. } => {
                            self.sent.push((0, self.streamed));
                            self.p.on_state(0, true, self.streamed, 0, self.now);
                        }
                        Msg::Open { stream, display, view_w, .. } => {
                            assert_eq!(view_w, 800);
                            assert!(!self.sent.iter().any(|s| s.0 == stream || s.1 == display), "{stream} {display} {:?}", self.sent);
                            self.sent.push((stream, display));
                            self.p.on_state(stream, true, display, 0, self.now);
                        }
                        Msg::Close { stream } => {
                            self.sent.retain(|s| s.0 != stream);
                            self.p.on_state(stream, false, 0, 0, self.now);
                        }
                        Msg::Focus { stream } => self.focus = stream,
                        m => panic!("{m:?}"),
                    }
                }
            }
        }

        fn displays(&self) -> Vec<u32> {
            let mut v: Vec<u32> = self.sent.iter().map(|s| s.1).collect();
            v.sort();
            v
        }

        fn pane(&self, display: u32) -> Pane {
            self.p.pane_of(display).unwrap()
        }
    }

    #[test]
    fn one_window_unless_the_user_wants_all() {
        let mut r = Rig::new(&[1, 2, 3], false);
        assert!(r.p.possible() && r.p.single());
        assert_eq!(r.displays(), [1]);
        r.p.turn(true);
        r.run();
        assert_eq!((r.displays(), r.p.sides().len()), (vec![1, 2, 3], 2));
        r.p.turn(false);
        r.run();
        assert_eq!((r.displays(), r.p.single()), (vec![1], true));
        // One display, or a host that can't: nothing is different.
        let one = Rig::new(&[1], true).p;
        assert!(!one.possible() && one.shows_one());
        let mut p = Panes::default();
        p.turn(true);
        p.on_displays(1, &desk(&[1, 2]));
        assert!(p.single() && !p.possible() && p.next((1, 1), Instant::now()).is_empty());
    }

    #[test]
    fn whether_only_one_display_is_shown() {
        let mut p = Panes::default();
        assert!(p.shows_one());
        // Until the displays are known there may be more.
        p.turn(true);
        assert!(!p.shows_one());
        let mut r = Rig::new(&[1, 2], true);
        assert!(!r.p.shows_one());
        // Only the other one is left.
        r.p.close(&Pane::Main);
        assert!(!r.p.shows_one());
        r.p.show(1);
        r.p.close(&r.pane(2));
        assert!(r.p.shows_one());
        r.p.lost();
        assert!(!r.p.shows_one());
    }

    #[test]
    fn a_closed_window_stays_closed_until_it_is_asked_for() {
        let mut r = Rig::new(&[1, 2, 3], true);
        assert!(r.p.close(&r.pane(2)));
        r.run();
        assert_eq!(r.displays(), [1, 3]);
        // Also after a reconnect, and when the displays change.
        r.p.lost();
        assert_eq!(r.p.sides().len(), 1);
        r.connect(&[1, 2, 3]);
        r.list(&[1, 2, 3, 4]);
        assert_eq!(r.displays(), [1, 3, 4]);
        assert!(matches!(r.p.show(2), Some(Pane::Side(_))));
        r.run();
        assert_eq!(r.displays(), [1, 2, 3, 4]);
        assert!(r.p.show(9).is_none());
        // Turning it on again shows all of them.
        r.p.close(&r.pane(3));
        r.p.turn(true);
        r.run();
        assert_eq!(r.displays(), [1, 2, 3, 4]);
    }

    #[test]
    fn the_main_window_can_be_closed_too() {
        let mut r = Rig::new(&[1, 2, 3], true);
        r.p.focus(Pane::Main);
        assert!(r.p.close(&Pane::Main));
        r.run();
        assert!(!r.p.main_open());
        assert_eq!(r.displays(), [2, 3]);
        assert_eq!(r.focus, r.p.by_stream(r.focus).unwrap().stream().unwrap(), "another window is in use");
        // The next connection begins with it; it is closed there as well.
        r.p.lost();
        r.connect(&[1, 2, 3]);
        assert_eq!(r.displays(), [2, 3]);
        assert!(r.p.show(1) == Some(Pane::Main));
        r.run();
        assert_eq!(r.displays(), [1, 2, 3]);
        // The last window is the session's.
        r.p.close(&Pane::Main);
        r.p.close(&r.pane(2));
        assert!(!r.p.close(&r.pane(3)));
        r.run();
        // Its display is unplugged: another window has to be there.
        r.list(&[1, 2]);
        assert!(r.p.main_open());
        assert_eq!(r.displays(), [1]);
    }

    #[test]
    fn displays_come_and_go() {
        let mut r = Rig::new(&[1, 2], true);
        r.list(&[1, 2, 3]);
        assert_eq!(r.displays(), [1, 2, 3]);
        let three = r.pane(3);
        // The host ends the stream of a display that is gone, then sends the list.
        let n = r.sent.iter().find(|s| s.1 == 2).unwrap().0;
        r.sent.retain(|s| s.1 != 2);
        r.p.on_state(n, false, 2, streams::REASON_NO_DISPLAY, r.now);
        r.run();
        r.list(&[1, 3]);
        assert_eq!(r.displays(), [1, 3]);
        assert!(r.pane(3) == three, "the others stay where they are");
        // The main stream moves to a display that another stream shows.
        let n = r.sent.iter().find(|s| s.1 == 3).unwrap().0;
        r.p.on_state(n, false, 3, streams::REASON_TAKEN, r.now);
        (r.streamed, r.sent) = (3, vec![(0, 3)]);
        r.list(&[3]);
        assert!(r.p.single() && r.pane(3) == Pane::Main);
        r.list(&[1, 3]);
        assert_eq!(r.displays(), [1, 3]);
    }

    #[test]
    fn equal_displays_each_get_a_window() {
        let same = |id| MacDisplay { serial: 0, model: 1, name: "Same".into(), ..display(id) };
        let mut r = Rig::new(&[1], true);
        for round in 0..2 {
            r.p.on_displays(1, &[same(1), same(2), same(3)]);
            r.run();
            assert_eq!(r.displays(), [1, 2, 3], "{round}");
            r.p.lost();
            r.sent = vec![(0, 1)];
            r.p.on_caps(7);
        }
    }

    #[test]
    fn a_display_that_cannot_be_shown_is_tried_again_later() {
        let mut r = Rig::new(&[1], true);
        r.p.on_displays(1, &desk(&[1, 2]));
        let side = r.p.sides()[0].clone();
        assert!(r.p.next((1, 1), r.now).is_empty(), "its window isn't there yet");
        *side.feed.view.lock().unwrap() = (800, 600, 60);
        let mut waits = Vec::new();
        for _ in 0..5 {
            let out = r.p.next((1, 1), r.now);
            assert_eq!(out, [Msg::Open { stream: 1, display: 2, view_w: 800, view_h: 600 }]);
            r.p.on_state(1, false, 2, streams::REASON_FAILED, r.now);
            r.p.cards(None, Some(HostType::Mac));
            assert!(side.card().unwrap().contains("The Mac"), "{:?}", side.card());
            let asked = r.now;
            while r.p.next((1, 1), r.now + Duration::from_secs(1)).is_empty() {
                r.now += Duration::from_secs(1);
            }
            r.now += Duration::from_secs(1);
            waits.push((r.now - asked).as_secs());
            r.p.extras[0].stream = None;
        }
        assert_eq!(waits, [10, 20, 40, 60, 60]);
        // What holds for the whole session goes first, and a picture ends all of it.
        r.p.cards(Some("Reconnecting…"), None);
        assert_eq!(side.card().as_deref(), Some("Reconnecting…"));
        r.run();
        r.p.on_picture(1);
        r.p.cards(None, None);
        assert_eq!(side.card(), None);
    }

    #[test]
    fn a_number_is_free_when_the_host_says_so() {
        let mut r = Rig::new(&[1, 2], true);
        r.p.close(&r.pane(2));
        r.p.show(2);
        *r.p.sides()[0].feed.view.lock().unwrap() = (800, 600, 60);
        let out = r.p.next((1, 1), r.now);
        assert_eq!(out, [Msg::Close { stream: 1 }, Msg::Open { stream: 2, display: 2, view_w: 800, view_h: 600 }]);
        r.p.on_state(1, false, 2, 0, r.now);
        assert!(r.p.by_stream(1).is_none() && r.p.by_stream(2).is_some());
        assert_eq!(r.p.sides()[0].stream(), None, "not before the host says so");
        // No more than the host takes.
        let mut r = Rig::new(&[1], true);
        r.p.on_caps(2);
        r.list(&[1, 2, 3, 4, 5]);
        assert_eq!(r.displays().len(), 3);
    }

    #[test]
    fn the_pointer_and_the_window_in_use() {
        let mut r = Rig::new(&[1, 2], true);
        let two = r.pane(2);
        let n = r.p.by_stream(1).unwrap().stream().unwrap();
        assert_eq!(r.p.position(&Pane::Main, 1.0, 0.0), Some((0, 1.0, 0.0)), "the edge is still on this display");
        assert_eq!(r.p.position(&two, 0.5, 0.5), Some((n, 0.5, 0.5)));
        assert_eq!(r.p.position(&Pane::Main, 1.25, 0.5), Some((n, 0.25, 0.5)), "a drag goes on beside it");
        assert_eq!(r.p.position(&two, -0.25, 0.5), Some((0, 0.75, 0.5)));
        assert_eq!(r.p.position(&two, 1.25, 0.5), Some((n, 1.0, 0.5)), "nothing is there");
        r.p.focus(two.clone());
        r.run();
        assert_eq!(r.focus, n);
        r.p.close(&two);
        r.run();
        assert_eq!(r.focus, 0);
        assert_eq!(r.p.position(&two, 0.5, 0.5), None);
        assert_eq!(r.p.position(&Pane::Main, 1.25, 0.5), Some((0, 1.0, 0.5)));
    }
}

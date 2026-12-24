//! One of the session's windows with all that belongs to it: the thread that shows its stream's
//! picture, the bar, the menu, and how well this computer keeps up with it.

use super::ask::Question;
use super::bar::TopBar;
use super::menu::OpenMenu;
use crate::pace::{self, Pace, Totals};
use super::picture::{self, Screen};
use super::window::Window;
use super::{News, Post};
use crate::hud;
use crate::render_queue::{RenderQueue, RenderReceiver};
use crate::view_size::{self, Debounce, Poll, StreamResolution};
use crate::linux::decode::{Choice, Kind};
use crate::protocol::ViewerScreen;
use crate::viewer::panes::{Pane, Side};
use crate::viewer::pointer::{Finger, Pointers};
use crate::viewer::session::{RenderCmd, Shared, Source, DRAWING_LIMIT};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Win {
    pub id: u32,
    pub window: Window,
    pub source: Source,
    /// What to show in it.
    pub tx: Arc<RenderQueue<RenderCmd>>,
    painting: Option<std::thread::JoinHandle<()>>,
    /// `leave` was called.
    left: Option<Instant>,
    /// The main window, off the desktop while its display isn't wanted.
    pub hidden: bool,
    pub kind: Kind,
    /// The picture thread's time spent so far, µs.
    busy: Arc<AtomicU64>,
    /// The most pictures a second this monitor shows.
    top: u8,
    pub pace: Pace,
    size: Debounce,
    /// Where the pointer is in the window, while it is over it, and the position last sent.
    pub pointer: Option<(f64, f64)>,
    pub pointed: Option<(f64, f64)>,
    pub touch: Pointers,
    /// What the fingers did since the last whole moment.
    pub moment: Vec<Finger>,
    /// The pointer has to be given its look.
    pub look: bool,
    /// Keys and clicks go to it while it is open.
    pub question: Option<Question>,
    /// The same for the menu.
    pub menu: Option<OpenMenu>,
    pub bar: TopBar,
    /// The pointer is on it.
    pub on_bar: bool,
    /// The user wants it closed.
    pub closing: bool,
    /// The numbers are shown, and what they were counted from last.
    stats: bool,
    counted: Option<hud::Counters>,
}

/// How often the monitor a window is on shows a new picture.
pub fn top(window: &Window) -> u8 {
    window.refresh().unwrap_or(60).clamp(30, 240) as u8
}

fn pace(top: u8, kind: Kind) -> Pace {
    Pace::new(if kind.is_card() { top } else { top.min(60) }, Instant::now())
}

impl Win {
    /// Starts showing in `window` what comes through `rx`.
    pub fn new(id: u32, window: Window, source: Source, (tx, rx): (Arc<RenderQueue<RenderCmd>>, RenderReceiver<RenderCmd>), kind: Kind, pinned: bool, post: Post) -> Result<Win, String> {
        let (busy, top) = (Arc::new(AtomicU64::new(0)), top(&window));
        let screen = Screen { stage: window.stage(), shm: window.shm.clone(), presentation: window.presentation.clone(), source: source.clone(), busy: busy.clone() };
        let paint = move || {
            let changed = post.clone();
            let r = picture::run(rx, kind, screen, move |c| changed.send(News::Decoder(id, c)));
            post.send(News::PictureEnded(id, r));
        };
        let painting = std::thread::Builder::new().name("glide-picture".into()).spawn(paint).map_err(|e| e.to_string())?;
        Ok(Win {
            id,
            window,
            source,
            tx,
            painting: Some(painting),
            left: None,
            hidden: false,
            kind,
            busy,
            top,
            pace: pace(top, kind),
            size: Debounce::default(),
            pointer: None,
            pointed: None,
            touch: Pointers::default(),
            moment: Vec::new(),
            look: true,
            question: None,
            menu: None,
            bar: TopBar::new(pinned),
            on_bar: false,
            closing: false,
            stats: false,
            counted: None,
        })
    }

    /// A window for another display. `kind`: how the first one decodes.
    pub fn open(id: u32, side: &Arc<Side>, shared: &Arc<Shared>, title: &str, kind: Kind, pinned: bool, post: Post) -> Result<Win, String> {
        let window = Window::open(title)?;
        let rx = side.receiver().ok_or("its pictures go to another window")?;
        let source = Source { shared: shared.clone(), pane: Pane::Side(side.clone()) };
        Win::new(id, window, source, (side.tx.clone(), rx), kind, pinned, post)
    }

    /// Takes it off the screen and ends its drawing, without waiting for that: the graphics driver may hang.
    pub fn leave(&mut self) {
        if self.left.is_none() {
            self.left = Some(Instant::now());
            self.tx.send(RenderCmd::Quit);
            self.window.close();
        }
    }

    pub fn is_main(&self) -> bool {
        self.source.pane == Pane::Main
    }

    /// Something of Glide's own has the keyboard and the pointer.
    pub fn taken(&self) -> bool {
        self.question.is_some() || self.menu.is_some()
    }

    pub fn note(&self, text: &str) {
        self.tx.send(RenderCmd::Toast(text.into()));
    }

    /// The window's size and scale.
    pub fn room(&self) -> ((i32, i32), u32) {
        let stage = self.window.stage();
        let s = stage.lock().unwrap();
        (s.size, s.scale)
    }

    /// The numbers from now on, or none.
    pub fn show_stats(&mut self, on: bool) {
        if std::mem::replace(&mut self.stats, on) == on {
            return;
        }
        self.counted = None;
        if !on {
            self.tx.send(RenderCmd::Hud(None));
        }
    }

    pub fn rates(&mut self) -> hud::Rates {
        let counted = self.source.counters();
        self.counted.replace(counted).map(|before| hud::rates(&before, &counted)).unwrap_or_default()
    }

    /// The decoder had to be changed.
    pub fn decodes_with(&mut self, c: Choice) {
        self.kind = c.kind;
        // The stream goes on in its codec; fewer and smaller pictures are what helps the processor.
        self.pace = pace(self.top, c.kind);
    }

    /// Pictures a second, and whether that is less than its monitor could show.
    pub fn fps(&self) -> (u8, bool) {
        let fps = self.pace.level().fps;
        (fps, fps < self.top)
    }

    /// Whether to ask for less, because this computer can't keep up, or for more, because it can.
    /// `on_processor`: how many windows it decodes for.
    pub fn check_pace(&mut self, asked: StreamResolution, on_processor: usize) -> bool {
        let (n, st) = (|c: &AtomicU64| c.load(Ordering::Relaxed), &self.source.feed().stats);
        let totals = Totals { pictures: n(&st.decoded), busy: Duration::from_micros(n(&self.busy)), skips: n(&st.session.overflows) };
        let (w, _) = self.window.pixels();
        let width = super::resolution(asked, self.kind).max_width().map_or(w, |max| w.min(max));
        let shared = if self.kind.is_card() { None } else { self.pace.share(on_processor, crate::util::cores(), Instant::now()) };
        let Some(l) = shared.or_else(|| self.pace.look(Instant::now(), totals, width)) else { return false };
        crate::viewer_log!("asking for {} pictures a second{}", l.fps, l.width.map(|w| format!(", at most {w} wide")).unwrap_or_default());
        true
    }

    /// The size to ask for changes with the window, the decoder and how well it keeps up. The next
    /// connection starts with it. True = it is known for the first time.
    pub fn observe_size(&mut self, asked: StreamResolution) -> bool {
        let size = asked_size(&self.window, asked, self.kind, &self.pace);
        let mut view = self.source.feed().view.lock().unwrap();
        let first = view.0 == 0 && size.is_some();
        if let Some((w, h)) = size {
            (view.0, view.1) = (w, h);
        }
        self.size.observe(size, Instant::now());
        first
    }

    /// The size to tell the host once it has settled; else how long that takes.
    pub fn new_size(&self, now: Instant) -> Poll {
        let sent = *self.source.feed().sent_view.lock().unwrap();
        if self.hidden { Poll::Idle } else { self.size.poll(Some(sent), now) }
    }

    /// The screen it is on.
    pub fn screen(&self, asked: StreamResolution) -> ViewerScreen {
        self.window.screen().map_or_else(ViewerScreen::default, |(w, h, percent)| view_size::screen(w, h, percent, super::resolution(asked, self.kind)))
    }

    /// Where the pointer is on the picture. While a button is held it may be outside: the drag goes on
    /// over there. None = it is nowhere the picture has to know about.
    pub fn at(&self, dragging: bool) -> Option<(f64, f64)> {
        let (x, y) = self.pointer.filter(|_| !self.taken() && !self.on_bar)?;
        let stage = self.window.stage();
        let s = stage.lock().unwrap();
        if s.video_size.0 == 0 {
            return None;
        }
        if dragging {
            return Some(s.place.beyond(s.video_size, x, y));
        }
        // The desktop says in a moment where the pointer went that was dragged out of the window.
        let inside = (0.0..=s.size.0 as f64).contains(&x) && (0.0..=s.size.1 as f64).contains(&y);
        inside.then(|| s.place.position(s.video_size, x, y))
    }

    /// Where the pointer is matters to the bar, and it goes by itself.
    pub fn look_at_bar(&mut self, dragging: bool) {
        let now = Instant::now();
        let (width, tab) = {
            let stage = self.window.stage();
            let s = stage.lock().unwrap();
            (s.size.0, s.tab())
        };
        // Not in the middle of dragging something there.
        let on = !dragging && self.bar.point(self.pointer.filter(|_| !self.taken()), width, tab, now);
        self.look |= std::mem::replace(&mut self.on_bar, on) != on;
        self.bar.look.fullscreen = self.window.full_screen();
        self.bar.look.frameless = !self.window.minimizes();
        if let Some(b) = self.bar.change(now) {
            self.tx.send(RenderCmd::Bar(b));
        }
    }

    /// Takes the window off the desktop, or puts it there again.
    pub fn hide(&mut self, on: bool) -> Result<(), String> {
        if std::mem::replace(&mut self.hidden, on) != on {
            (self.pointer, self.pointed, self.on_bar) = (None, None, false);
            self.window.show(!on)?;
        }
        Ok(())
    }
}

impl Drop for Win {
    fn drop(&mut self) {
        self.leave();
        let left = self.left.map_or(DRAWING_LIMIT, |t| DRAWING_LIMIT.saturating_sub(t.elapsed()));
        if self.painting.take().is_some_and(|t| !crate::util::join_within(t, left)) {
            crate::viewer_log!("the graphics driver doesn't answer: closing without it");
        }
    }
}

/// The picture to ask for, in the window as it is.
fn asked_size(window: &Window, asked: StreamResolution, kind: Kind, pace: &Pace) -> Option<(u16, u16)> {
    let (w, h) = window.pixels();
    view_size::request(w, h, super::resolution(asked, kind)).map(|s| pace::at_most(s, pace.level().width))
}

/// What to say in the ClientHello: the first window's size, and pictures a second.
pub fn first_view(window: &Window, asked: StreamResolution, kind: Kind) -> ((u16, u16), u8) {
    let p = pace(top(window), kind);
    (asked_size(window, asked, kind, &p).unwrap_or((1920, 1080)), p.level().fps)
}

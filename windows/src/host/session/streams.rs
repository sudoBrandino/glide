//! Every display at once (docs/PROTOCOL.md §13), host side: the displays sent next to the main one.
//! Each is a second video stream with the same video loop (`Video`) on a thread of its own, its own
//! capture, encoder, UDP path and message queue. The session keeps what there is one of: input, the
//! pointer, sound, clipboard, files.
//!
//! - The receiver takes the viewer's messages (`Streams::receive`): a stream exists from then on, so
//!   what the viewer sends right after `StreamOpen` finds it.
//! - The main video loop decides (`Video::check_streams`): it alone knows the displays, and which one
//!   the main stream shows. A display is in at most one stream, and the main one goes first.
//! - The stream's own thread says that it is open and, as its last message, that it is closed.

use super::*;
use crate::streams::{self, REASON_ASKED, REASON_FAILED, REASON_FULL, REASON_NO_DISPLAY, REASON_TAKEN};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::TcpStream;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// A display that shows no picture for this long is given up, unless the whole computer shows a
/// screen that can't be captured.
const GIVE_UP: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

/// What every stream of a session needs.
pub(super) struct Link {
    pub id: u64,
    pub tx: Sender,
    pub tcp: TcpStream,
    pub stop: Arc<AtomicBool>,
    /// The viewer takes UDP video. Not through a meeting point: its tunnel carries the UDP of one stream,
    /// which is the main one's; the others stay in the tunnel's TCP.
    pub udp_can: bool,
    /// The session isn't relayed.
    pub direct: bool,
    pub udp: UdpOptions,
    pub gate: Gate,
}

impl Link {
    pub fn udp(&self, who: &str) -> SessionUdp {
        SessionUdp::new(who, &self.tcp, self.udp_can, self.direct, self.udp, None)
    }
}

/// The streams of one session that has them.
pub(super) struct Streams {
    link: Link,
    max: u8,
    pub share: Share,
    /// The viewer can use what the screen shows now (§3.7). If not, no stream sends pictures.
    usable: AtomicBool,
    /// Where the pointer can be has changed.
    moved: AtomicBool,
    open: Mutex<BTreeMap<u8, Extra>>,
    /// About stream 0: pause, or go on with this view width.
    main: Mutex<Vec<Main>>,
}

enum Main {
    Pause,
    GoOn(Option<u32>),
}

struct Extra {
    display: u32,
    control: Arc<Control>,
    started: bool,
    /// Why it is to end.
    end: Option<u8>,
    /// Its place and size in the display list.
    listed: Option<[i32; 6]>,
    /// The captured display and encoded / native pixels, once it is captured.
    place: Option<(OutputInfo, f32)>,
    /// It was captured (again) since the pointer was last moved on it.
    fresh: bool,
}

fn listed(d: &MacDisplay) -> [i32; 6] {
    [d.x, d.y, d.width.into(), d.height.into(), d.pixel_width.into(), d.pixel_height.into()]
}

impl Streams {
    pub fn new(link: Link, more: More) -> Streams {
        Streams {
            link,
            max: more.streams.clamp(1, streams::MAX_STREAM),
            share: Share::new(more.pixels_per_second),
            usable: AtomicBool::new(true),
            moved: AtomicBool::new(false),
            open: Mutex::default(),
            main: Mutex::default(),
        }
    }

    pub fn caps(&self) -> Vec<u8> {
        streams::Msg::Caps { max: self.max }.encode()
    }

    fn open(&self) -> std::sync::MutexGuard<'_, BTreeMap<u8, Extra>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes a message of the viewer's; None = done, else it is for this stream (`Data`). `main` =
    /// the main stream's settings, which hold for new ones.
    pub fn receive(&self, a: StreamAction, main: &Control) -> Option<(u8, Action)> {
        match a {
            StreamAction::Data(stream, a) => return Some((stream, *a)),
            StreamAction::Focus(stream) => self.share.focus(stream),
            StreamAction::Open { stream: 0, view_w, .. } => self.ask_main(Main::GoOn(view_w)),
            StreamAction::Close(0) => self.ask_main(Main::Pause),
            StreamAction::Open { stream, display, view_w } => {
                // One with this number that isn't closed yet stays; the new one is dropped.
                self.open().entry(stream).or_insert_with(|| {
                    let control = Control::new(view_w, main.bitrate.load(Ordering::SeqCst), main.fps.load(Ordering::SeqCst));
                    Extra { display, control: Arc::new(control), started: false, end: None, listed: None, place: None, fresh: false }
                });
            }
            StreamAction::Close(stream) => self.end(stream, REASON_ASKED),
        }
        None
    }

    fn ask_main(&self, m: Main) {
        let mut q = self.main.lock().unwrap();
        if q.len() < MAX_WAITING {
            q.push(m);
        }
    }

    pub fn control(&self, stream: u8) -> Option<Arc<Control>> {
        self.open().get(&stream).map(|e| e.control.clone())
    }

    pub fn controls(&self) -> Vec<Arc<Control>> {
        self.open().values().map(|e| e.control.clone()).collect()
    }

    /// Where a pointer move on this stream goes, and whether the display was captured (again) since
    /// the last time.
    pub fn place(&self, stream: u8) -> Option<(OutputInfo, bool)> {
        let mut open = self.open();
        let e = open.get_mut(&stream)?;
        let place = e.place.as_ref()?.0.clone();
        Some((place, std::mem::take(&mut e.fresh)))
    }

    /// The stream has to end. The first reason counts.
    fn end(&self, stream: u8, reason: u8) {
        if let Some(e) = self.open().get_mut(&stream) {
            e.end.get_or_insert(reason);
        }
    }

    fn ending(&self, stream: u8) -> Option<u8> {
        self.open().get(&stream).map_or(Some(REASON_ASKED), |e| e.end)
    }

    /// The stream is over, and its display isn't captured any more: the number is free, and the
    /// viewer hears so next.
    fn over(&self, stream: u8) -> Vec<u8> {
        self.share.remove(stream);
        self.moved.store(true, Ordering::SeqCst);
        let reason = self.open().remove(&stream).and_then(|e| e.end).unwrap_or(REASON_FAILED);
        streams::Msg::State { stream, open: false, display: 0, reason }.encode()
    }

    fn captured(&self, stream: u8, out: &OutputInfo) {
        if let Some(e) = self.open().get_mut(&stream) {
            let scale = e.place.take().map_or(1.0, |p| p.1);
            e.place = Some((out.clone(), scale));
            e.fresh = true;
        }
        self.moved.store(true, Ordering::SeqCst);
    }

    fn scaled(&self, stream: u8, scale: f32) {
        if let Some(p) = self.open().get_mut(&stream).and_then(|e| e.place.as_mut()) {
            p.1 = scale;
        }
        self.moved.store(true, Ordering::SeqCst);
    }

    pub fn set_usable(&self, usable: bool) {
        self.usable.store(usable, Ordering::SeqCst);
    }

    /// The display list was read again: streams of displays that are gone end, and those of displays
    /// that moved or got another size start their capture again.
    pub fn displays(&self, now: &[MacDisplay]) {
        for e in self.open().values_mut().filter(|e| e.started) {
            match now.iter().find(|d| d.id == e.display) {
                None => {
                    e.end.get_or_insert(REASON_NO_DISPLAY);
                }
                Some(d) if e.listed != Some(listed(d)) => {
                    e.listed = Some(listed(d));
                    e.control.restart.store(true, Ordering::SeqCst);
                }
                Some(_) => {}
            }
        }
    }

    /// Ends the stream that shows this display, because the main one is to. False = it isn't over yet.
    pub fn make_room(&self, display: u32) -> bool {
        let mut free = true;
        for e in self.open().values_mut().filter(|e| e.started && e.display == display) {
            e.end.get_or_insert(REASON_TAKEN);
            free = false;
        }
        free
    }
}

/// Ends with the session: waits until the last display isn't captured any more. Dropped after the
/// connection was closed, which ends them.
#[derive(Default)]
pub(super) struct Threads(Vec<thread::JoinHandle<()>>);

impl Drop for Threads {
    fn drop(&mut self) {
        for t in self.0.drain(..) {
            let _ = t.join();
        }
    }
}

impl<P: Platform> Video<P> {
    /// No stream may send pictures now. A session that doesn't use the extra streams goes on as ever.
    pub(super) fn held_back(&self) -> bool {
        let Some(s) = &self.streams else { return false };
        !s.usable.load(Ordering::SeqCst) && (self.stream != 0 || self.paused || !s.open().is_empty())
    }

    /// The main loop's part: starts what the viewer opened, or refuses it.
    pub(super) fn check_streams(&mut self, platform: &P, cursor: &P::Cursor) {
        let Some(s) = self.streams.clone().filter(|_| self.stream == 0) else { return };
        self.threads.0.retain(|t| !t.is_finished());
        let asked = std::mem::take(&mut *s.main.lock().unwrap());
        for m in asked {
            match m {
                Main::Pause if !self.paused => self.pause(&s),
                Main::GoOn(view_w) if self.paused => self.go_on(&s, view_w),
                _ => {} // it crossed
            }
        }
        let new: Vec<u8> = s.open().iter().filter(|(_, e)| !e.started).map(|(k, _)| *k).collect();
        for stream in new {
            if let Err(reason) = self.start(platform, &s, stream) {
                s.end(stream, reason);
                self.out.send_plain(s.over(stream));
            }
        }
        if s.moved.swap(false, Ordering::SeqCst) {
            let others = s.open().iter().filter_map(|(k, e)| e.place.clone().map(|(out, scale)| (*k, out, scale))).collect();
            cursor.set_others(!self.paused, others);
        }
    }

    fn pause(&mut self, s: &Streams) {
        log(&format!("session {}: the viewer closed the main window; the other displays go on", self.who));
        self.paused = true;
        self.drop_pipe();
        s.share.remove(0);
        s.moved.store(true, Ordering::SeqCst);
        self.out.send(streams::Msg::State { stream: 0, open: false, display: 0, reason: REASON_ASKED }.encode());
        if let Some(d) = &mut self.displays {
            let list = d.pause();
            self.send_all(list);
        }
    }

    fn go_on(&mut self, s: &Streams, view_w: Option<u32>) {
        self.paused = false;
        *self.control.view_w.lock().unwrap() = view_w;
        self.capture_retry = None;
        // Even if nothing changed since: the viewer starts with a new window.
        self.tell_config = true;
        s.moved.store(true, Ordering::SeqCst);
        let display = self.displays.as_mut().and_then(|d| {
            d.go_on();
            d.target()
        });
        self.out.send(streams::Msg::State { stream: 0, open: true, display: display.unwrap_or(0), reason: 0 }.encode());
    }

    /// Err = why not.
    fn start(&mut self, platform: &P, s: &Arc<Streams>, stream: u8) -> Result<(), u8> {
        let displays = self.displays.as_ref().ok_or(REASON_NO_DISPLAY)?;
        let (display, control, size) = {
            let mut open = s.open();
            let running = open.values().filter(|e| e.started).count();
            let e = open.get(&stream).ok_or(REASON_ASKED)?;
            if let Some(reason) = e.end {
                return Err(reason);
            }
            let d = displays.all().iter().find(|d| d.id == e.display).ok_or(REASON_NO_DISPLAY)?;
            if !self.paused && displays.target() == Some(d.id) || open.values().any(|o| o.started && o.display == d.id) {
                return Err(REASON_TAKEN);
            }
            let size = encode_size(d.pixel_width.max(d.width).into(), d.pixel_height.max(d.height).into(), *e.control.view_w.lock().unwrap(), self.codec);
            if running >= usize::from(s.max) || !s.share.fits(size.0, size.1) {
                return Err(REASON_FULL);
            }
            let e = open.get_mut(&stream).ok_or(REASON_ASKED)?;
            e.listed = Some(listed(d));
            (d.id, e.control.clone(), size)
        };
        let capture = platform.another(display).ok_or(REASON_FAILED)?;
        s.share.set(stream, size.0, size.1, control.fps.load(Ordering::SeqCst));
        if let Some(e) = s.open().get_mut(&stream) {
            e.started = true;
        }
        let (s, codec, sent) = (s.clone(), self.codec, self.sent);
        self.threads.0.push(thread::spawn(move || run(s, stream, display, control, codec, sent, capture)));
        Ok(())
    }
}

/// One extra stream, from "open" to "closed".
fn run<T: Pipeline + 'static>(s: Arc<Streams>, stream: u8, display: u32, control: Arc<Control>, codec: Codec, sent: VideoConfig, capture: Capture<T>) {
    let platform = OneDisplay { capture };
    let place = Place { streams: s.clone(), stream };
    let input = Mutex::new(Place { streams: s.clone(), stream });
    let link = &s.link;
    let who = format!("{} display {stream}", link.id);
    let mut v = Video::<OneDisplay<T>>::new(who.clone(), stream, VideoOut::start(link.tx.clone(), stream), control, sent, codec, link.udp(&who), link.gate.clone(), Some(s.clone()));
    v.tell_config = true;
    log(&format!("session {who}: the viewer opened another display"));
    v.out.send_plain(streams::Msg::State { stream, open: true, display, reason: 0 }.encode());
    let ran = catch_unwind(AssertUnwindSafe(|| {
        while !link.stop.load(Ordering::SeqCst) && !link.tx.is_closed() && s.ending(stream).is_none() {
            v.step(&platform, &input, &place);
            if v.failing.is_some_and(|t| t.elapsed() >= GIVE_UP) {
                s.end(stream, REASON_FAILED);
            }
        }
    }));
    if ran.is_err() {
        s.end(stream, REASON_FAILED);
    }
    let why = match s.ending(stream) {
        Some(REASON_ASKED) => "the viewer closed it",
        Some(REASON_NO_DISPLAY) => "the display is gone",
        Some(REASON_TAKEN) => "the main window shows it now",
        Some(_) => "it can't be captured or encoded",
        None => "the session ended",
    };
    v.drop_pipe();
    log(&format!("session {who}: {}", v.stats.total(now_us(), &v.sent_video())));
    log(&format!("session {who}: closed: {why}"));
    // The path first: nothing about this stream comes after "closed".
    let Video { out, udp, .. } = v;
    drop(udp);
    out.send_plain(s.over(stream));
}

/// The platform as an extra stream sees it: one display to capture.
struct OneDisplay<T> {
    capture: Capture<T>,
}

impl<T: Pipeline + 'static> Platform for OneDisplay<T> {
    type Pipeline = T;
    type Input = Place;
    type Cursor = Place;
    type Clipboard = Infallible;
    type Sound = ();
    const TYPE: HostType = HostType::Mac; // the main stream has said what this is
    fn hevc_available(&self) -> bool {
        true
    }
    fn output(&self) -> Result<OutputInfo, String> {
        Err("not asked here".into())
    }
    fn pipeline(&self, _: Option<u32>) -> Result<T, String> {
        (self.capture)()
    }
    fn input(&self, _: &OutputInfo) -> Place {
        unreachable!("the session has the input")
    }
    fn cursor(&self, _: Sender, _: &OutputInfo, _: f32) -> Result<Place, String> {
        Err("the session has the pointer".into())
    }
    fn clipboard(&self, _: ClipSync) -> Result<Option<Infallible>, String> {
        Ok(None)
    }
    fn lock(&self) -> crate::lock::Ask {
        Box::new(|| crate::lock::Lock::Locked) // the session has the clipboard; nothing is taken from here
    }
    fn sound(&self, _: AudioOut) -> Result<Option<()>, String> {
        Ok(None)
    }
}

/// Tells the session where the pointer can be.
struct Place {
    streams: Arc<Streams>,
    stream: u8,
}

impl InputSink for Place {
    fn handle(&mut self, _: &InputEvent) {}
    fn set_output(&mut self, _: &OutputInfo) {}
    fn finish(&mut self) {}
}

impl CursorTask for Place {
    fn set_output(&self, out: &OutputInfo) {
        self.streams.captured(self.stream, out);
    }
    fn set_scale(&self, scale: f32) {
        self.streams.scaled(self.stream, scale);
    }
}

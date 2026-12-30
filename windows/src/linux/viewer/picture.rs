//! The picture: a thread that decodes what the host sends and puts it in the window, and where in the
//! window it goes. Without a detour over the window's thread, so typing or resizing never delays it.
//! The same thread shows Glide's own messages above the video.

use crate::connbar::Rect;
use crate::host::linux::wl::{self, ShmBuffer};
use crate::held_picture::NOT_LIVE;
use crate::linux::decode::{choose_here, Choice, Converter, Decoder, Fallback, Kind};
use crate::protocol::Codec;
use crate::render_queue::RenderReceiver;
use crate::session_log::Decoded;
use crate::ui::session::{turn, Bar, Panels, Picture, SPINS, SPIN_STEP};
use crate::util::{letterbox, now_us, whole_video_size};
use crate::viewer::panes::Pane;
use crate::viewer::session::{RenderCmd, Source};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool, wl_subsurface, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
use wayland_protocols::wp::viewporter::client::wp_viewport;

/// A fractional scale as the desktop gives it: 120 = 100%, 180 = 150%.
pub const SCALE_ONE: u32 = 120;

/// A window size in logical units, in screen pixels.
pub fn pixels((w, h): (i32, i32), scale: u32) -> (u32, u32) {
    let px = |v: i32| (v.max(0) as u64 * scale as u64 + SCALE_ONE as u64 / 2) / SCALE_ONE as u64;
    (px(w) as u32, px(h) as u32)
}

/// The smallest steps in which logical units and screen pixels meet: (logical units, pixels). What
/// starts and ends on them stays sharp.
pub fn steps(scale: u32) -> (u32, u32) {
    let (mut a, mut b) = (scale.max(1), SCALE_ONE);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    (SCALE_ONE / a, scale.max(1) / a)
}

/// Where the video goes in the window (logical units), and how much of it is shown (its own pixels,
/// from the top left).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub src: (f64, f64),
}

impl Place {
    /// `video` in the middle of the window, as big as fits. A video of the window's own size is shown
    /// pixel by pixel: stretching it over a remainder of a pixel would blur all of it.
    pub fn fit(window: (i32, i32), scale: u32, video: (u32, u32)) -> Place {
        let (ww, wh) = (window.0.max(1), window.1.max(1));
        let (vw, vh) = (video.0.max(1), video.1.max(1));
        let (pw, ph) = pixels((ww, wh), scale);
        let factor = scale as f64 / SCALE_ONE as f64;
        // Video sizes are even, so a window's own size can be one pixel short of it.
        if pw.abs_diff(vw) <= 1 && ph.abs_diff(vh) <= 1 {
            let whole = |window: i32, video: u32| {
                let n = window.min((video as u64 * SCALE_ONE as u64 / scale.max(1) as u64) as i32).max(1);
                (n, (n as f64 * factor).min(video as f64))
            };
            let ((w, sw), (h, sh)) = (whole(ww, vw), whole(wh, vh));
            return Place { x: 0, y: 0, w, h, src: (sw, sh) };
        }
        let src = (vw as f64, vh as f64);
        if let Some((w, h)) = whole_video_size(pw, ph, vw, vh) {
            // Wayland sizes are integral logical units. Only snap when we can express
            // the full picture at that size without losing a strip along either edge.
            let (logical, physical) = steps(scale);
            let axis = |room: i32, pixels: u32| {
                if !pixels.is_multiple_of(physical) {
                    return None;
                }
                let size = (pixels / physical * logical) as i32;
                let spare = room - size;
                if spare < 0 {
                    return None;
                }
                let step = logical as i32;
                // Prefer a whole-pixel origin within one logical unit of center. Keep
                // the same zoom as the window grows through the gaps between steps.
                let aligned = (spare + step - 1) / (2 * step) * step;
                let start = if (2 * aligned - spare).abs() <= 2 { aligned } else { spare / 2 };
                Some((start, size))
            };
            if let (Some((x, w)), Some((y, h))) = (axis(ww, w), axis(wh, h)) {
                return Place { x, y, w, h, src };
            }
        }
        let (x, y, w, h) = letterbox(ww as u32, wh as u32, vw, vh);
        Place { x, y, w, h, src }
    }

    /// A pointer position in the window as the protocol's 0..1 over the video. Outside it: its edge.
    pub fn position(&self, video: (u32, u32), x: f64, y: f64) -> (f64, f64) {
        let (x, y) = self.beyond(video, x, y);
        (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
    }

    /// The same without its edges: how far outside it is.
    pub fn beyond(&self, video: (u32, u32), x: f64, y: f64) -> (f64, f64) {
        let part = |v: f64, start: i32, len: i32, src: f64, all: u32| {
            let in_place = (v - start as f64) / len.max(1) as f64;
            // Inside, a sliver of the video may not be shown; outside, whole displays count.
            if (0.0..=1.0).contains(&in_place) { in_place * src / all.max(1) as f64 } else { in_place }
        };
        (part(x, self.x, self.w, self.src.0, video.0), part(y, self.y, self.h, self.src.1, video.1))
    }
}

/// Where a layer goes in the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot {
    /// All of it.
    Fill,
    Middle,
    /// In the middle of the lower edge.
    Below,
    /// In the middle of the upper edge.
    Top,
    /// Below what is there.
    UnderTop,
    /// Near the left upper corner.
    Corner,
    /// Its middle is this far from the card's left upper corner (logical units).
    OnCard(i32, i32),
}

/// A small picture of its own above the video. The desktop blends it.
pub struct Layer {
    pub surface: wl_surface::WlSurface,
    pub place: wl_subsurface::WlSubsurface,
    pub view: wp_viewport::WpViewport,
    pub spot: Spot,
    /// Logical units; 0 = nothing to show.
    pub size: (i32, i32),
}

/// The layers, from below: what dims a picture that isn't live, the numbers, the card that says what
/// Glide is waiting for and the circle on it, notes, the bar, its menu and a question (the window's
/// thread draws these two).
pub const LAYERS: [Spot; 8] = [Spot::Fill, Spot::Corner, Spot::Middle, Spot::OnCard(0, 0), Spot::Below, Spot::Top, Spot::UnderTop, Spot::Middle];
const VEIL: usize = 0;
const STATS: usize = 1;
const CARD: usize = 2;
const CIRCLE: usize = 3;
const NOTE: usize = 4;
const BAR: usize = 5;
pub const MENU: usize = 6;
pub const QUESTION: usize = 7;

/// Where the menu starts, below the bar (logical units).
pub const MENU_TOP: i32 = 44;

/// How far the numbers are from the window's edges (logical units).
const MARGIN: i32 = 12;

/// Left and top of a layer of `size` in the window (for `OnCard`: in the card), on a whole pixel.
fn layer_at(spot: Spot, window: (i32, i32), size: (i32, i32), scale: u32) -> (i32, i32) {
    let step = steps(scale).0 as i32;
    let whole = |v: i32| v.max(0) / step * step;
    let (x, y) = (window.0 - size.0, window.1 - size.1);
    match spot {
        Spot::Fill => (0, 0),
        Spot::Middle => (whole(x / 2), whole(y / 2)),
        Spot::Below => (whole(x / 2), whole(y - window.1 / 12)),
        Spot::Top => (whole(x / 2), 0),
        Spot::UnderTop => (whole(x / 2), whole(MENU_TOP)),
        Spot::Corner => (whole(MARGIN), whole(MARGIN)),
        Spot::OnCard(x, y) => (whole(x - size.0 / 2), whole(y - size.1 / 2)),
    }
}

/// The window's surfaces as far as the video needs them. Both threads change them, one at a time.
pub struct Stage {
    pub conn: Connection,
    /// The window itself, below the video (`Window::blacken`).
    pub window: wl_surface::WlSurface,
    pub window_view: wp_viewport::WpViewport,
    pub video: wl_surface::WlSurface,
    pub video_place: wl_subsurface::WlSubsurface,
    pub video_view: wp_viewport::WpViewport,
    pub size: (i32, i32),
    pub scale: u32,
    /// Size of the picture shown (0 = none yet).
    pub video_size: (u32, u32),
    pub place: Place,
    pub layers: Vec<Layer>,
    /// The bar within its picture, which has room for a shadow; as it was last drawn (logical units).
    pub bar: Rect,
}

impl Stage {
    /// The window's size or scale changed.
    pub fn resize(&mut self, size: (i32, i32), scale: u32) {
        (self.size, self.scale) = (size, scale);
        self.window_view.set_destination(size.0.max(1), size.1.max(1));
        if self.video_size.0 > 0 {
            self.put();
            self.video.commit();
        }
        for i in 0..self.layers.len() {
            if self.layers[i].size.0 > 0 {
                self.arrange(i);
                self.layers[i].surface.commit();
            }
        }
        self.window.commit();
    }

    fn arrange(&self, i: usize) {
        let l = &self.layers[i];
        let (w, h) = if l.spot == Spot::Fill { self.size } else { l.size };
        let (x, y) = self.corner(i);
        l.place.set_position(x, y);
        if l.spot == Spot::Fill {
            // Only the pixel in the middle: some desktops fade a stretched picture out at its edges.
            l.view.set_source(1.0, 1.0, 1.0, 1.0);
        }
        l.view.set_destination(w.max(1), h.max(1));
    }

    /// Where the bar is, or was when it was last seen.
    pub fn tab(&self) -> Rect {
        let b = self.bar;
        Rect { x: (self.size.0 - b.w) / 2, ..b }
    }

    /// Left and top of a layer that shows something.
    pub fn corner(&self, i: usize) -> (i32, i32) {
        let at = |i: usize| layer_at(self.layers[i].spot, self.size, self.layers[i].size, self.scale);
        let (x, y) = at(i);
        match self.layers[i].spot {
            Spot::OnCard(..) => (x + at(CARD).0, y + at(CARD).1),
            // In a narrow window the bar would cover the numbers.
            Spot::Corner if self.layers[BAR].size.0 > 0 && self.tab().x < x + self.layers[i].size.0 => (x, at(MENU).1),
            _ => (x, y),
        }
    }

    /// Shows a picture (with its size in logical units) in a layer, or nothing.
    fn lay(&mut self, i: usize, picture: Option<(&wl_buffer::WlBuffer, (i32, i32))>) {
        let (buffer, size) = picture.unzip();
        let before = std::mem::replace(&mut self.layers[i].size, size.unwrap_or((0, 0)));
        if buffer.is_some() {
            self.arrange(i);
        }
        if i == BAR && before.0 != self.layers[i].size.0 && self.layers[STATS].size.0 > 0 {
            // They make room for it.
            let (x, y) = self.corner(STATS);
            self.layers[STATS].place.set_position(x, y);
        }
        let s = &self.layers[i].surface;
        s.attach(buffer, 0, 0);
        s.damage_buffer(0, 0, i32::MAX, i32::MAX);
        s.commit();
        // Its position belongs to the window's state.
        self.window.commit();
        let _ = self.conn.flush();
    }

    /// No picture until the next one: the last was another connection's.
    fn clear(&mut self) {
        self.video_size = (0, 0);
        self.video.attach(None, 0, 0);
        self.video.commit();
        let _ = self.conn.flush();
    }

    /// Says where the video goes. Takes effect with the next commits.
    fn put(&mut self) {
        self.place = Place::fit(self.size, self.scale, self.video_size);
        let p = self.place;
        self.video_place.set_position(p.x, p.y);
        self.video_view.set_source(0.0, 0.0, p.src.0, p.src.1);
        self.video_view.set_destination(p.w, p.h);
    }

    fn show(&mut self, buffer: &wl_buffer::WlBuffer, size: (u32, u32)) {
        let moved = self.video_size != size;
        if moved {
            self.video_size = size;
            self.put();
        }
        self.video.attach(Some(buffer), 0, 0);
        self.video.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        self.video.commit();
        if moved {
            // Its position belongs to the window's state.
            self.window.commit();
        }
        // A full socket is retried by the window's thread.
        let _ = self.conn.flush();
    }
}

/// What the thread needs besides its queue.
pub struct Screen {
    pub stage: Arc<Mutex<Stage>>,
    pub shm: wl_shm::WlShm,
    pub presentation: Option<wp_presentation::WpPresentation>,
    pub source: Source,
    /// Time spent on pictures so far, µs.
    pub busy: Arc<AtomicU64>,
}

/// The thread looks after its notes at least this often.
const TICK: Duration = Duration::from_millis(100);
/// While a decoded picture waits for the desktop to release a buffer, check again at display cadence.
const PAINT_RETRY: Duration = Duration::from_millis(16);

/// How long a note stays.
const NOTE_SHOWN: Duration = Duration::from_millis(1600);

/// More are only made while the desktop still reads the others; then a picture is left out.
const MAX_BUFFERS: usize = 4;

/// The thread's own Wayland objects.
#[derive(Default)]
struct Buffers {
    /// With whether the desktop still reads it.
    all: Vec<(ShmBuffer, bool)>,
    /// When pictures appeared: number, µs on the desktop's clock.
    appeared: Vec<(u64, u64)>,
}

/// Glide's messages above the video, as they are drawn.
#[derive(Default)]
struct Messages {
    panels: Panels,
    status: Option<String>,
    /// The circle on the card: since when it turns, and when it was last drawn.
    circle: Option<(Instant, Instant)>,
    stats: Option<Vec<String>>,
    note: Option<(String, Instant)>,
    bar: Option<Bar>,
    buffers: [Kept; LAYERS.len()],
    /// The scale and the window's width they were drawn for.
    drawn_for: (u32, u32),
}

struct Painter {
    screen: Screen,
    q: EventQueue<Buffers>,
    buffers: Buffers,
    converter: Converter,
    /// Pictures shown so far.
    number: u64,
    messages: Messages,
}

impl Painter {
    fn new(screen: Screen) -> Result<Painter, String> {
        let q = screen.stage.lock().unwrap().conn.new_event_queue();
        Ok(Painter { screen, q, buffers: Buffers::default(), converter: Converter::new()?, number: 0, messages: Messages::default() })
    }

    /// Handles what the desktop said about buffers and shown pictures.
    fn listen(&mut self) -> Result<(), String> {
        self.q.dispatch_pending(&mut self.buffers).map_err(|e| format!("the Wayland connection ended: {e}"))?;
        if self.screen.source.pane != Pane::Main {
            self.buffers.appeared.clear();
        }
        if !self.buffers.appeared.is_empty() {
            let ahead = wl::monotonic_us() as i64 - now_us() as i64;
            let mut latency = self.screen.source.shared.latency.lock().unwrap();
            for (n, t) in self.buffers.appeared.drain(..) {
                latency.on_scanout(n, (t as i64 - ahead).max(0) as u64);
            }
        }
        Ok(())
    }

    /// A buffer of this size that the desktop doesn't read. None = it has all of them.
    fn free(&mut self, (w, h): (u32, u32)) -> Result<Option<usize>, String> {
        self.listen()?;
        // Of another size: gone as soon as the desktop is done with it.
        self.buffers.all.retain(|(b, busy)| *busy || (b.width, b.height) == (w, h));
        if let Some(i) = self.buffers.all.iter().position(|(b, busy)| !busy && (b.width, b.height) == (w, h)) {
            return Ok(Some(i));
        }
        if self.buffers.all.len() >= MAX_BUFFERS {
            return Ok(None);
        }
        let b = ShmBuffer::new(&self.screen.shm, &self.q.handle(), w, h, wl_shm::Format::Xrgb8888)?;
        self.buffers.all.push((b, false));
        Ok(Some(self.buffers.all.len() - 1))
    }

    /// Shows the decoder's last picture, which stands for the frames `ids`.
    /// Returns `Ok(false)` when every buffer is still in use by the desktop so the caller can retry once one frees.
    fn paint(&mut self, d: &Decoder, ids: &[u32], frames: &[Decoded]) -> Result<bool, String> {
        let Some(size) = d.size() else { return Ok(true) };
        let Some(i) = self.free(size)? else { return Ok(false) };
        let (buffer, busy) = &mut self.buffers.all[i];
        self.converter.to_bgrx(d, buffer.pixels_mut())?;
        *busy = true;
        self.number += 1;
        let mut stage = self.screen.stage.lock().unwrap();
        if let Some(p) = &self.screen.presentation {
            p.feedback(&stage.video, &self.q.handle(), self.number);
        }
        stage.show(&buffer.buffer, size);
        drop(stage);
        let (source, now) = (&self.screen.source, now_us());
        if source.latency_active() {
            source.shared.latency.lock().unwrap().on_present(ids, now, self.screen.presentation.is_some().then_some(self.number));
        }
        let stats = &source.feed().stats;
        stats.presented.fetch_add(1, Ordering::Relaxed);
        stats.session.presented(frames, now);
        Ok(true)
    }

    /// What the window is waiting for (None = nothing): a card, over a picture that isn't live.
    fn status(&mut self, text: Option<String>) -> Result<(), String> {
        self.messages.status = text;
        let (scale, _) = self.fits();
        let Some(text) = self.messages.status.clone() else {
            self.messages.circle = None;
            self.lay(CIRCLE, None)?;
            self.lay(CARD, None)?;
            return self.lay(VEIL, None);
        };
        // Before the first picture there is nothing to dim but Glide's own background.
        let picture = self.screen.stage.lock().unwrap().video_size.0 != 0;
        let veil = picture.then(|| Picture { pixels: vec![(((1.0 - NOT_LIVE) * 255.0) as u32) << 24; 9], w: 3, h: 3, inner: [0, 0, 3, 3] });
        self.lay(VEIL, veil)?;
        let most = self.messages.drawn_for.1;
        let (card, busy) = self.messages.panels.status(&text, scale, most);
        self.lay(CARD, Some(card))?;
        let Some(at) = busy else {
            self.messages.circle = None;
            return self.lay(CIRCLE, None);
        };
        let logical = |px: u32| (px as f32 / scale).round() as i32;
        self.screen.stage.lock().unwrap().layers[CIRCLE].spot = Spot::OnCard(logical(at.0), logical(at.1));
        self.circle(Instant::now())
    }

    /// The circle on the card, which turns since `since`.
    fn circle(&mut self, since: Instant) -> Result<(), String> {
        let (scale, _) = self.fits();
        self.messages.circle = Some((since, Instant::now()));
        let p = self.messages.panels.spinner(turn(since.elapsed()), scale);
        self.lay(CIRCLE, Some(p))
    }

    /// How long until the circle's next picture. None = it doesn't move.
    fn moves_in(&self) -> Option<Duration> {
        let (_, drawn) = self.messages.circle.filter(|(since, drawn)| drawn.saturating_duration_since(*since) < SPINS)?;
        Some(SPIN_STEP.saturating_sub(drawn.elapsed()))
    }

    /// The numbers, or none.
    fn stats(&mut self, lines: Option<Vec<String>>) -> Result<(), String> {
        if lines == self.messages.stats {
            return Ok(());
        }
        let (scale, most) = self.fits();
        let p = lines.as_ref().map(|l| self.messages.panels.stats(l, scale, most));
        self.messages.stats = lines;
        self.lay(STATS, p)
    }

    /// What a shortcut did, for a moment.
    fn note(&mut self, text: String) -> Result<(), String> {
        let (scale, most) = self.fits();
        let p = self.messages.panels.note(&text, scale, most);
        self.messages.note = Some((text, Instant::now()));
        self.lay(NOTE, Some(p))
    }

    /// The bar as it is now, or none.
    fn bar(&mut self, bar: Option<Bar>) -> Result<(), String> {
        let (scale, most) = self.fits();
        let p = bar.as_ref().map(|b| self.messages.panels.bar(b, scale, most));
        self.messages.bar = bar;
        if let Some(p) = &p {
            let logical = |px: u32| (px as f32 / scale).round() as i32;
            self.screen.stage.lock().unwrap().bar = Rect { x: 0, y: 0, w: logical(p.inner[2]), h: logical(p.inner[3]) };
        }
        self.lay(BAR, p)
    }

    /// Takes a note away when its time is over, turns the circle, and draws the messages again for
    /// another window.
    fn keep_messages(&mut self) -> Result<(), String> {
        if self.messages.note.take_if(|(_, since)| since.elapsed() >= NOTE_SHOWN).is_some() {
            self.lay(NOTE, None)?;
        }
        let m = &self.messages;
        if m.status.is_none() && m.note.is_none() && m.bar.is_none() && m.stats.is_none() {
            return Ok(());
        }
        let before = self.messages.drawn_for;
        self.fits();
        if self.messages.drawn_for == before {
            return match self.messages.circle {
                Some((since, _)) if self.moves_in() == Some(Duration::ZERO) => self.circle(since),
                _ => Ok(()),
            };
        }
        let since = self.messages.circle.map(|c| c.0);
        if let Some(t) = self.messages.status.clone() {
            self.status(Some(t))?;
        }
        if let Some((c, since)) = self.messages.circle.as_mut().zip(since) {
            c.0 = since;
        }
        if let Some(l) = self.messages.stats.take() {
            self.stats(Some(l))?;
        }
        if let Some(b) = self.messages.bar.take() {
            self.bar(Some(b))?;
        }
        if let Some((t, since)) = self.messages.note.take() {
            self.note(t)?;
            self.messages.note.as_mut().unwrap().1 = since;
        }
        Ok(())
    }

    /// The window's scale, and how wide a message may be (pixels).
    fn fits(&mut self) -> (f32, u32) {
        let s = self.screen.stage.lock().unwrap();
        self.messages.drawn_for = (s.scale, pixels(s.size, s.scale).0);
        (s.scale as f32 / SCALE_ONE as f32, self.messages.drawn_for.1)
    }

    fn lay(&mut self, layer: usize, p: Option<Picture>) -> Result<(), String> {
        lay(&self.screen.stage, &self.screen.shm, &self.q.handle(), layer, p, &mut self.messages.buffers[layer])
    }
}

/// What a layer shows, and showed before: the desktop may still read that.
pub type Kept = [Option<ShmBuffer>; 2];

/// Shows `p` in a layer, or nothing.
pub fn lay<S>(stage: &Mutex<Stage>, shm: &wl_shm::WlShm, qh: &QueueHandle<S>, layer: usize, p: Option<Picture>, kept: &mut Kept) -> Result<(), String>
where
    S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
{
    let mut stage = stage.lock().unwrap();
    let Some(p) = p else {
        stage.lay(layer, None);
        return Ok(());
    };
    let (logical, px) = steps(stage.scale);
    let (w, h) = (p.w.next_multiple_of(px), p.h.next_multiple_of(px));
    let mut b = ShmBuffer::new(shm, qh, w, h, wl_shm::Format::Argb8888)?;
    draw(&p, w, b.pixels_mut());
    stage.lay(layer, Some((&b.buffer, ((w / px * logical) as i32, (h / px * logical) as i32))));
    drop(stage);
    kept.rotate_right(1);
    kept[0] = Some(b);
    Ok(())
}

/// Copies `p` into a picture `width` wide, which is see-through around it.
fn draw(p: &Picture, width: u32, to: &mut [u8]) {
    to.fill(0);
    for (row, line) in p.pixels.chunks_exact(p.w.max(1) as usize).zip(to.chunks_exact_mut(width as usize * 4)) {
        for (px, b) in row.iter().zip(line.chunks_exact_mut(4)) {
            b.copy_from_slice(&px.to_le_bytes());
        }
    }
}

/// The stream's decoder, and the next one when it fails.
struct Stream {
    kind: Kind,
    decoder: Option<Decoder>,
    codec: Option<Codec>,
    need_keyframe: bool,
    fallback: Fallback,
    /// Told when another way to decode takes over.
    on_change: Box<dyn Fn(Choice) + Send>,
    source: Source,
}

impl Stream {
    /// A decoder for the stream from its next keyframe on, going down the list until one starts.
    fn start(&mut self) {
        self.need_keyframe = true;
        let Some(codec) = self.codec else { return };
        self.decoder = None;
        loop {
            // The same graphics card connection would do for a new stream, but after an error it is
            // the first suspect.
            match Decoder::new(self.kind).and_then(|mut d| d.open(codec).map(|()| d)) {
                Ok(d) => {
                    *self.source.feed().decoder_desc.lock().unwrap() = self.kind.name().into();
                    return self.decoder = Some(d);
                }
                Err(e) => {
                    crate::viewer_log!("decoder: the {} doesn't start: {e}", self.kind.name());
                    if !self.fallback.failed(self.kind, false, Instant::now()) {
                        return;
                    }
                    self.step_down();
                }
            }
        }
    }

    fn step_down(&mut self) {
        let at = Kind::ALL.iter().position(|k| *k == self.kind).unwrap_or(0);
        let choice = choose_here(&Kind::ALL[at + 1..]);
        self.kind = choice.kind;
        (self.on_change)(choice);
    }

    /// Decodes one frame. Some(true) = there is a new picture; None = the stream needs a keyframe
    /// that wasn't asked for yet.
    fn decode(&mut self, keyframe: bool, data: &[u8]) -> Option<bool> {
        if self.need_keyframe && !keyframe {
            return Some(false);
        }
        let Some(d) = &mut self.decoder else { return Some(false) };
        match d.decode_unit(data) {
            Ok(n) => {
                self.need_keyframe = false;
                self.source.feed().stats.decoded.fetch_add(n as u64, Ordering::Relaxed);
                Some(n > 0)
            }
            Err(e) => {
                crate::viewer_log!("decoder: {e} ({})", self.kind.name());
                self.source.feed().stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                if self.fallback.failed(self.kind, true, Instant::now()) {
                    self.step_down();
                }
                self.start();
                None
            }
        }
    }
}

fn loop_wait(moves_in: Option<Duration>, pending_picture: bool) -> Duration {
    let wait = moves_in.unwrap_or(TICK).min(TICK);
    if pending_picture { wait.min(PAINT_RETRY) } else { wait }
}

/// Runs until `Quit`. `on_change` is told when the decoder had to be changed.
pub fn run(rx: RenderReceiver<RenderCmd>, kind: Kind, screen: Screen, on_change: impl Fn(Choice) + Send + 'static) -> Result<(), String> {
    let (source, busy) = (screen.source.clone(), screen.busy.clone());
    let mut painter = Painter::new(screen)?;
    painter.status(source.card())?;
    let mut stream = Stream { kind, decoder: None, codec: None, need_keyframe: true, fallback: Fallback::default(), on_change: Box::new(on_change), source: source.clone() };
    let (mut batch, mut ids, mut frames) = (Vec::new(), Vec::new(), Vec::new());
    let mut pending_picture = false;
    loop {
        // The queue lost frames: only a keyframe helps, which it asked for itself.
        stream.need_keyframe |= rx.recv_batch(&mut batch, Some(loop_wait(painter.moves_in(), pending_picture)));
        let start = now_us();
        for cmd in batch.drain(..) {
            match cmd {
                RenderCmd::Quit => return Ok(()),
                RenderCmd::Config { cfg, restart } => {
                    if !restart {
                        painter.screen.stage.lock().unwrap().clear();
                    }
                    pending_picture = false;
                    ids.clear();
                    frames.clear();
                    stream.codec = Some(cfg.codec);
                    stream.start();
                }
                // The sharp layer isn't asked for.
                RenderCmd::Frame { sharp: true, .. } => {}
                RenderCmd::Frame { frame_id, arrival, data, keyframe, .. } => {
                    let start = now_us();
                    let decoded = stream.decode(keyframe, &data);
                    let done = now_us();
                    match decoded {
                        Some(true) => {
                            if source.latency_active() {
                                source.shared.latency.lock().unwrap().on_decode(frame_id, start, done);
                            }
                            source.feed().stats.decode_us_total.fetch_add(done - start, Ordering::Relaxed);
                            if ids.len() >= 64 {
                                ids.remove(0);
                                frames.remove(0);
                            }
                            ids.push(frame_id);
                            frames.push(Decoded { arrival, start, done });
                            pending_picture = true;
                        }
                        Some(false) => {}
                        None => {
                            pending_picture = false;
                            ids.clear();
                            frames.clear();
                            rx.request_keyframe();
                        }
                    }
                }
                RenderCmd::Status(text) => painter.status(text)?,
                RenderCmd::Toast(text) => painter.note(text)?,
                RenderCmd::Bar(b) => painter.bar(b)?,
                RenderCmd::Hud(lines) => painter.stats(lines)?,
                // Hybrid mode isn't here yet. Nor is a picture kept from before.
                RenderCmd::SharpConfig(_) | RenderCmd::DropHeldPicture => {}
                // `Stage::resize` has done it.
                RenderCmd::Resize(..) | RenderCmd::Redraw => {}
            }
        }
        // Only the newest: the others are too late already. If every buffer is busy, keep `pending_picture`
        // so the picture paints as soon as the desktop releases one.
        if let Some(d) = stream.decoder.as_ref().filter(|_| pending_picture) {
            if painter.paint(d, &ids, &frames)? {
                pending_picture = false;
                ids.clear();
                frames.clear();
                busy.fetch_add(now_us().saturating_sub(start), Ordering::Relaxed);
            }
        }
        painter.keep_messages()?;
        painter.listen()?;
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for Buffers {
    fn event(s: &mut Self, b: &wl_buffer::WlBuffer, ev: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = ev {
            if let Some((_, busy)) = s.all.iter_mut().find(|(x, _)| x.buffer == *b) {
                *busy = false;
            }
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, u64> for Buffers {
    fn event(s: &mut Self, _: &wp_presentation_feedback::WpPresentationFeedback, ev: wp_presentation_feedback::Event, n: &u64, _: &Connection, _: &QueueHandle<Self>) {
        if let wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, .. } = ev {
            let secs = (tv_sec_hi as u64) << 32 | tv_sec_lo as u64;
            s.appeared.push((*n, secs.saturating_mul(1_000_000).saturating_add(tv_nsec as u64 / 1000)));
        }
    }
}

delegate_noop!(Buffers: wl_shm_pool::WlShmPool);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_of_the_windows_size_is_shown_pixel_by_pixel() {
        // 1280x720 at 150% are 1920x1080 pixels.
        let p = Place::fit((1280, 720), 180, (1920, 1080));
        assert_eq!(p, Place { x: 0, y: 0, w: 1280, h: 720, src: (1920.0, 1080.0) });
        // 1067x601 at 150%: 1601x902 pixels, of which hosts send 1600x902. Nothing is stretched: every
        // logical unit shows exactly one and a half pixels of the video.
        assert_eq!(pixels((1067, 601), 180), (1601, 902));
        let p = Place::fit((1067, 601), 180, (1600, 902));
        assert_eq!((p.x, p.y, p.w, p.h), (0, 0, 1066, 601));
        assert_eq!(p.src, (1599.0, 901.5));
        for scale in [120, 150, 160, 180, 192, 200, 240] {
            for w in 700..760 {
                let (pw, ph) = pixels((w, w - 100), scale);
                let video = (pw & !1, ph & !1);
                let p = Place::fit((w, w - 100), scale, video);
                let f = scale as f64 / 120.0;
                assert!(p.src.0 <= video.0 as f64 && p.src.1 <= video.1 as f64, "more than the video has: {p:?}");
                assert!((p.src.0 / p.w as f64 - f).abs() < 1e-9 && (p.src.1 / p.h as f64 - f).abs() < 1e-9, "{p:?} at {scale}");
                assert!(p.w >= w - 2 && p.h >= w - 102, "{p:?}");
            }
        }
    }

    #[test]
    fn letterboxed_video_stays_on_physical_pixels() {
        let video = (1920, 1080);
        let p = Place::fit((1800, 750), 180, video);
        assert_eq!(p, Place { x: 260, y: 14, w: 1280, h: 720, src: (1920.0, 1080.0) });
        assert_eq!(p.position(video, 900.0, 374.0), (0.5, 0.5));
        assert_eq!(p.position(video, 1600.0, 0.0), (1.0, 0.0));
        assert_eq!(Place::fit((2600, 1600), 120, (1280, 720)), Place { x: 20, y: 80, w: 2560, h: 1440, src: (1280.0, 720.0) });
        // At 150%, 1918 pixels cannot be expressed in whole logical units. Keep the full frame.
        let p = Place::fit((1800, 750), 180, (1918, 1080));
        assert_eq!(p, Place { x: 234, y: 0, w: 1332, h: 750, src: (1918.0, 1080.0) });
        // At 125%, whole-pixel origins are four logical units apart.
        for width in 1540..1560 {
            let p = Place::fit((width, 1000), 150, video);
            assert_eq!((p.w, p.h), (1536, 864));
            assert!((width - p.w - 2 * p.x).abs() <= 2);
        }
    }

    #[test]
    fn other_videos_fill_the_window_and_keep_their_shape() {
        // Smaller, same shape: no edges.
        assert_eq!(Place::fit((1600, 900), 120, (1280, 720)), Place { x: 0, y: 0, w: 1600, h: 900, src: (1280.0, 720.0) });
        // Taller window: bars above and below.
        assert_eq!(Place::fit((1600, 1000), 120, (1280, 720)), Place { x: 0, y: 50, w: 1600, h: 900, src: (1280.0, 720.0) });
        // Wider window: left and right. The scale doesn't matter, only the shape.
        assert_eq!(Place::fit((2000, 900), 180, (1280, 720)), Place { x: 200, y: 0, w: 1600, h: 900, src: (1280.0, 720.0) });
        // Nothing impossible comes out of impossible sizes.
        let p = Place::fit((0, 0), 0, (0, 0));
        assert!(p.w >= 1 && p.h >= 1);
        let p = Place::fit((1, 4000), 120, (16384, 2));
        assert!(p.w >= 1 && p.h >= 1);
    }

    /// Messages start and end on whole pixels, or the desktop would blur their text.
    #[test]
    fn layers_stay_sharp() {
        for scale in [120, 150, 160, 180, 192, 200, 240] {
            let (logical, px) = steps(scale);
            assert_eq!(logical * scale, px * SCALE_ONE, "{scale}");
            for w in 700..760 {
                for spot in LAYERS {
                    let (x, y) = layer_at(spot, (w, w - 100), ((logical * 50) as i32, (logical * 30) as i32), scale);
                    assert!(x >= 0 && y >= 0);
                    assert!((x as u32 * scale).is_multiple_of(SCALE_ONE) && (y as u32 * scale).is_multiple_of(SCALE_ONE), "{spot:?} at {scale}: {x} {y}");
                }
            }
        }
        assert_eq!(steps(180), (2, 3));
        assert_eq!(layer_at(Spot::Middle, (100, 50), (300, 300), 120), (0, 0), "larger than the window");
    }

    #[test]
    fn the_circle_is_in_its_place_on_the_card() {
        let card = layer_at(Spot::Middle, (1280, 720), (400, 160), 180);
        assert_eq!(card, (440, 280));
        assert_eq!(layer_at(Spot::OnCard(60, 80), (1280, 720), (28, 28), 180), (46, 66));
        assert_eq!(layer_at(Spot::OnCard(61, 81), (1280, 720), (28, 28), 180), (46, 66), "on a whole pixel");
        assert_eq!(layer_at(Spot::Corner, (1280, 720), (300, 150), 180), (12, 12));
        assert_eq!((turn(Duration::ZERO), turn(Duration::from_millis(500)), turn(SPINS)), (Some(0.0), Some(0.55), None));
    }

    #[test]
    fn messages_get_an_edge_that_is_see_through() {
        let p = Picture { pixels: vec![0xff00_0000, 0xff00_0000, 0xff40_2010, 0x8040_2010, 0, 0xffff_ffff], w: 3, h: 2, inner: [0; 4] };
        let mut to = vec![9; 4 * 4 * 3];
        draw(&p, 4, &mut to);
        assert_eq!(to[8..12], [0x10, 0x20, 0x40, 0xff]);
        assert!(to[12..16].iter().chain(&to[32..]).all(|b| *b == 0));
    }

    #[test]
    fn pointer_positions() {
        let (win, video) = ((1600, 1000), (1280, 720));
        let p = Place::fit(win, 120, video);
        assert_eq!(p.position(video, 800.0, 500.0), (0.5, 0.5));
        assert_eq!(p.position(video, 0.0, 50.0), (0.0, 0.0));
        // On the bars and outside the window (while dragging): the edge.
        assert_eq!(p.position(video, 1700.0, 20.0), (1.0, 0.0));
        assert_eq!(p.position(video, -5.0, 999.0), (0.0, 1.0));
        // Of a video that is cut by a pixel, the right edge isn't quite 1.
        let video = (1600, 902);
        let p = Place::fit((1067, 601), 180, video);
        let (x, _) = p.position(video, 1066.0, 0.0);
        assert!((x - 1599.0 / 1600.0).abs() < 1e-6);
    }

    #[test]
    fn pending_picture_retries_at_display_cadence() {
        assert_eq!(loop_wait(None, false), TICK);
        assert_eq!(loop_wait(None, true), PAINT_RETRY);
        assert_eq!(loop_wait(Some(Duration::from_millis(5)), true), Duration::from_millis(5));
        assert_eq!(loop_wait(Some(Duration::from_millis(50)), true), PAINT_RETRY);
    }
}

//! Pictures and the cursor from a PipeWire stream, as GNOME, KDE and the portals give them. A thread
//! of its own runs PipeWire's loop: the cursor moves on while a picture is being encoded.
//!
//! Shared memory only. The picture is copied once, because the desktop has few buffers and wants them
//! back.

use super::cursor::{clamp_hotspot, straight_bgra};
use super::wl::monotonic_us;
use crate::host::cursor::{image_key, CursorOut, Gone};
use crate::host::input::PxRect;
use crate::host::session::{CursorTask, OutputInfo};
use crate::host::video::CursorImage;
use crate::net::Sender;
use crate::util::now_us;
use pipewire as pw;
use pw::spa;
use spa::param::video::VideoFormat;
use spa::pod::Pod;
use std::os::fd::OwnedFd;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_shm;

/// How long the desktop may take until the stream runs.
const START: Duration = Duration::from_secs(5);
/// The largest cursor picture (an accessibility setting makes them large).
const CURSOR_MAX: u32 = 1024;
const CURSOR_USUAL: u32 = 384;
/// The largest display side.
const SIDE_MAX: u32 = 16_384;

/// One picture. Rows without padding, 4 bytes a pixel.
pub struct Picture {
    pub pixels: Vec<u8>,
    pub size: (u32, u32),
    format: wl_shm::Format,
    /// When it was made (`now_us` clock).
    us: u64,
}

impl Default for Picture {
    fn default() -> Picture {
        Picture { pixels: Vec::new(), size: (0, 0), format: wl_shm::Format::Xrgb8888, us: 0 }
    }
}

impl Picture {
    pub fn stride(&self) -> usize {
        self.size.0 as usize * 4
    }
}

#[derive(Default)]
struct State {
    /// What the desktop and PipeWire agreed on.
    format: Option<(wl_shm::Format, (u32, u32))>,
    /// Finished and not taken yet.
    newest: Option<Picture>,
    /// Its memory is used for the next one.
    spare: Option<Picture>,
    ended: Option<String>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn end(&self, why: String) {
        lock(&self.state).ended.get_or_insert(why);
        self.changed.notify_all();
    }
}

/// A running stream.
pub struct Cast {
    shared: Arc<Shared>,
    pub format: wl_shm::Format,
    pub size: (u32, u32),
    front: Option<Picture>,
    stop: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Cast {
    /// Connects to stream `node`; `remote` = the connection a portal opened for it. The cursor goes
    /// to `cursor`.
    pub fn start(node: u32, remote: Option<OwnedFd>, cursor: Arc<CursorFeed>) -> Result<Cast, String> {
        let shared = Arc::new(Shared::default());
        let (stop, stopped) = pw::channel::channel::<()>();
        let s = shared.clone();
        let run = move || {
            let why = run(node, remote, &s, &cursor, stopped).err().unwrap_or_else(|| "stopped".into());
            cursor.hide();
            s.end(why);
        };
        let thread = std::thread::Builder::new().name("glide-cast".into()).spawn(run).map_err(|e| format!("thread: {e}"))?;
        let mut c = Cast { shared, format: wl_shm::Format::Xrgb8888, size: (0, 0), front: None, stop, thread: Some(thread) };
        let end = Instant::now() + START;
        let mut st = lock(&c.shared.state);
        let (format, size) = loop {
            if let Some(e) = &st.ended {
                return Err(e.clone());
            }
            if let Some(f) = st.format {
                break f;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("the desktop started no video stream (is PipeWire running?)".into());
            }
            st = c.shared.changed.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
        };
        drop(st);
        (c.format, c.size) = (format, size);
        Ok(c)
    }

    /// Takes the picture of another stream of the same display as its own. False = that has none of this kind.
    pub fn adopt(&mut self, other: &mut Cast) -> bool {
        let fits = (self.format, self.size) == (other.format, other.size) && other.front.is_some();
        if fits {
            self.front = other.front.take();
        }
        fits
    }

    /// The last picture from `acquire`.
    pub fn front(&self) -> Option<&Picture> {
        self.front.as_ref()
    }

    /// Waits up to `timeout` for a new picture and returns when it was made (`now_us` clock). Err =
    /// the stream is over, or its size has changed.
    pub fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, String> {
        let end = Instant::now() + timeout;
        let mut st = lock(&self.shared.state);
        loop {
            if let Some(e) = &st.ended {
                return Err(e.clone());
            }
            if let Some((_, (w, h))) = st.format.filter(|f| *f != (self.format, self.size)) {
                return Err(format!("the display changed to {w}x{h}"));
            }
            // One of another size that came in between, before it was this one again, is no use.
            if let Some(p) = st.newest.take().filter(|p| (p.format, p.size) == (self.format, self.size)) {
                let us = p.us;
                st.spare = self.front.replace(p);
                return Ok(Some(us));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            st = self.shared.changed.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

impl Drop for Cast {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// PipeWire names bytes in memory order; Wayland names a little-endian number.
const FORMATS: [(VideoFormat, wl_shm::Format); 4] = [
    (VideoFormat::BGRx, wl_shm::Format::Xrgb8888),
    (VideoFormat::BGRA, wl_shm::Format::Argb8888),
    (VideoFormat::RGBx, wl_shm::Format::Xbgr8888),
    (VideoFormat::RGBA, wl_shm::Format::Abgr8888),
];

fn wayland_format(f: VideoFormat) -> Option<wl_shm::Format> {
    FORMATS.into_iter().find(|(v, _)| *v == f).map(|(_, w)| w)
}

fn pod(o: spa::pod::Object) -> Result<Vec<u8>, String> {
    let v = spa::pod::Value::Object(o);
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &v).map(|r| r.0.into_inner()).map_err(|e| format!("PipeWire parameters: {e:?}"))
}

fn prop(key: u32, value: spa::pod::Value) -> spa::pod::Property {
    spa::pod::Property::new(key, value)
}

fn int_range(usual: u32, min: u32, max: u32) -> spa::pod::Value {
    use spa::utils::{Choice, ChoiceEnum, ChoiceFlags};
    let range = ChoiceEnum::Range { default: usual as i32, min: min as i32, max: max as i32 };
    spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(Choice(ChoiceFlags::empty(), range)))
}

/// The pictures Glide takes. Without a modifier, so the desktop gives shared memory.
fn wanted() -> Result<Vec<u8>, String> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    use spa::utils::{Fraction, Rectangle};
    pod(spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(FormatProperties::VideoFormat, Choice, Enum, Id, FORMATS[0].0, FORMATS[0].0, FORMATS[1].0, FORMATS[2].0, FORMATS[3].0),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle { width: 1920, height: 1080 },
            Rectangle { width: 1, height: 1 },
            Rectangle { width: SIDE_MAX, height: SIDE_MAX }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 60, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 1000, denom: 1 }
        ),
    ))
}

/// What comes with the pictures: memory this process can read, the time, the cursor.
fn buffers() -> Result<[Vec<u8>; 3], String> {
    use spa::pod::Value;
    use spa::sys;
    let object = |type_: spa::utils::SpaTypes, id: spa::param::ParamType, properties| pod(spa::pod::Object { type_: type_.as_raw(), id: id.as_raw(), properties });
    let meta = |kind, size| object(spa::utils::SpaTypes::ObjectParamMeta, spa::param::ParamType::Meta, vec![prop(sys::SPA_PARAM_META_type, Value::Id(spa::utils::Id(kind))), prop(sys::SPA_PARAM_META_size, size)]);
    let cursor = |side: u32| (std::mem::size_of::<sys::spa_meta_cursor>() + std::mem::size_of::<sys::spa_meta_bitmap>()) as u32 + side * side * 4;
    let memory = 1 << sys::SPA_DATA_MemPtr | 1 << sys::SPA_DATA_MemFd;
    Ok([
        object(spa::utils::SpaTypes::ObjectParamBuffers, spa::param::ParamType::Buffers, vec![prop(sys::SPA_PARAM_BUFFERS_dataType, flags(memory))])?,
        meta(sys::SPA_META_Header, Value::Int(std::mem::size_of::<sys::spa_meta_header>() as i32))?,
        meta(sys::SPA_META_Cursor, int_range(cursor(CURSOR_USUAL), cursor(1), cursor(CURSOR_MAX)))?,
    ])
}

fn flags(f: i32) -> spa::pod::Value {
    use spa::utils::{Choice, ChoiceEnum, ChoiceFlags};
    spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Flags { default: f, flags: vec![f] })))
}

/// Runs the stream until told to stop (Ok) or it ends.
fn run(node: u32, remote: Option<OwnedFd>, shared: &Arc<Shared>, cursor: &Arc<CursorFeed>, stopped: pw::channel::Receiver<()>) -> Result<(), String> {
    pw::init();
    let err = |e: pw::Error| format!("PipeWire: {e}");
    let main = pw::main_loop::MainLoopRc::new(None).map_err(err)?;
    let _stopped = stopped.attach(main.loop_(), {
        let main = main.clone();
        move |()| main.quit()
    });
    let context = pw::context::ContextRc::new(&main, None).map_err(err)?;
    let core = match remote {
        Some(fd) => context.connect_fd_rc(fd, None),
        None => context.connect_rc(None),
    }
    .map_err(err)?;
    let fail = {
        let (shared, main) = (shared.clone(), main.clone());
        move |e: String| {
            shared.end(e);
            main.quit();
        }
    };
    let _core = core
        .add_listener_local()
        .error({
            let fail = fail.clone();
            move |id, _, _, message| {
                if id == pw::core::PW_ID_CORE {
                    fail(format!("PipeWire: {message}"));
                }
            }
        })
        .register();
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
        *pw::keys::NODE_NAME => "glide-screen",
        *pw::keys::APP_NAME => "Glide",
    };
    let stream = pw::stream::StreamRc::new(core, "Glide screen", props).map_err(err)?;
    let _stream = stream
        .add_local_listener::<()>()
        .state_changed({
            let fail = fail.clone();
            move |_, (), old, state| match state {
                pw::stream::StreamState::Error(e) => fail(format!("PipeWire: {e}")),
                pw::stream::StreamState::Unconnected if old != pw::stream::StreamState::Unconnected => fail("the desktop ended the video stream".into()),
                _ => {}
            }
        })
        .param_changed({
            let shared = shared.clone();
            move |stream, (), id, param| {
                let Some(param) = param.filter(|_| id == spa::param::ParamType::Format.as_raw()) else { return };
                let mut info = spa::param::video::VideoInfoRaw::new();
                if info.parse(param).is_err() {
                    return fail("the desktop's video format can't be read".into());
                }
                let size = (info.size().width, info.size().height);
                let Some(format) = wayland_format(info.format()).filter(|_| size.0 > 0 && size.1 > 0 && size.0 <= SIDE_MAX && size.1 <= SIDE_MAX) else {
                    return fail(format!("no usable picture format ({:?} {}x{})", info.format(), size.0, size.1));
                };
                let done = buffers().and_then(|b| {
                    let mut params: Vec<&Pod> = b.iter().filter_map(|b| Pod::from_bytes(b)).collect();
                    stream.update_params(&mut params).map_err(|e| format!("PipeWire: {e}"))
                });
                if let Err(e) = done {
                    return fail(e);
                }
                lock(&shared.state).format = Some((format, size));
                shared.changed.notify_all();
            }
        })
        .process({
            let (shared, cursor) = (shared.clone(), cursor.clone());
            move |stream, ()| {
                // Only the last picture counts, but every cursor does: its picture comes once.
                let mut last = None;
                while let Some(mut b) = Buffer::next(stream) {
                    if let Some(c) = b.meta(spa::sys::SPA_META_Cursor) {
                        cursor.update(c);
                    }
                    if b.has_picture() {
                        last = Some(b);
                    }
                }
                if let Some(mut b) = last {
                    keep(&mut b, &shared);
                }
            }
        })
        .register()
        .map_err(err)?;
    let format = wanted()?;
    let mut params = [Pod::from_bytes(&format).ok_or("video format")?];
    use pw::stream::StreamFlags;
    stream.connect(spa::utils::Direction::Input, Some(node), StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT, &mut params).map_err(err)?;
    main.run();
    Ok(())
}

/// A buffer of the stream, which gets it back. The crate's own doesn't tell how long the metadata is.
struct Buffer<'s>(NonNull<pw::sys::pw_buffer>, &'s pw::stream::Stream);

impl<'s> Buffer<'s> {
    fn next(stream: &'s pw::stream::Stream) -> Option<Buffer<'s>> {
        // SAFETY: a running stream. The buffer goes back in `drop`.
        NonNull::new(unsafe { stream.dequeue_raw_buffer() }).map(|b| Buffer(b, stream))
    }

    fn meta(&self, kind: u32) -> Option<&[u8]> {
        // SAFETY: PipeWire's buffer, which is there until it is given back: `metas` has `n_metas` parts,
        // and each part's `data` has `size` bytes.
        unsafe {
            let b = self.0.as_ref().buffer.as_ref().filter(|b| b.n_metas > 0 && !b.metas.is_null())?;
            let m = std::slice::from_raw_parts(b.metas, b.n_metas as usize).iter().find(|m| m.type_ == kind && !m.data.is_null())?;
            Some(std::slice::from_raw_parts(m.data.cast(), m.size as usize))
        }
    }

    fn data(&mut self) -> Option<&mut spa::buffer::Data> {
        // SAFETY: as in `meta`; `Data` is a `spa_data`. Without a chunk the crate would panic.
        unsafe { self.0.as_ref().buffer.as_ref().filter(|b| b.n_datas > 0)?.datas.as_ref().filter(|d| !d.chunk.is_null())?; }
        unsafe { (*self.0.as_ref().buffer).datas.cast::<spa::buffer::Data>().as_mut() }
    }

    /// A buffer can also come only for the cursor.
    fn has_picture(&mut self) -> bool {
        self.data().is_some_and(|d| d.chunk().size() > 0 && !d.chunk().flags().contains(spa::buffer::ChunkFlags::CORRUPTED))
    }
}

impl Drop for Buffer<'_> {
    fn drop(&mut self) {
        // SAFETY: it came from this stream.
        unsafe { self.1.queue_raw_buffer(self.0.as_ptr()) }
    }
}

/// The 4 bytes at `at` in memory that the desktop filled.
fn word(m: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(m.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn keep(b: &mut Buffer, shared: &Shared) {
    // `spa_meta_header`: the time comes after flags and an offset.
    let made = b.meta(spa::sys::SPA_META_Header).and_then(|m| Some(i64::from_ne_bytes(m.get(8..16)?.try_into().ok()?))).filter(|t| *t > 0);
    let Some(d) = b.data() else { return };
    let (at, stride) = (d.chunk().offset() as usize, d.chunk().stride());
    let mut p = {
        let mut st = lock(&shared.state);
        let Some((format, size)) = st.format else { return };
        // The oldest memory there is: a picture nobody took, or the one before the encoder's.
        Picture { format, size, ..st.spare.take().or_else(|| st.newest.take()).unwrap_or_default() }
    };
    let Some(from) = d.data().and_then(|m| m.get(at..)) else { return };
    if !copy_rows(from, stride, p.size, &mut p.pixels) {
        return shared.end("the desktop sent a picture that is too small".into());
    }
    let age = made.map_or(0, |t| monotonic_us().saturating_sub(t as u64 / 1000));
    // A time stamp that is seconds old isn't one (another clock).
    p.us = now_us().saturating_sub(if age < 1_000_000 { age } else { 0 });
    let mut st = lock(&shared.state);
    st.spare = st.newest.replace(p);
    shared.changed.notify_all();
}

/// Copies a picture without its rows' padding. False = `from` doesn't hold all of it.
fn copy_rows(from: &[u8], stride: i32, (w, h): (u32, u32), to: &mut Vec<u8>) -> bool {
    let (row, h) = (w as usize * 4, h as usize);
    let stride = if stride == 0 { row } else { stride.unsigned_abs() as usize };
    if stride < row || h == 0 || from.len() < stride * (h - 1) + row {
        return false;
    }
    to.clear();
    if stride == row {
        to.extend_from_slice(&from[..row * h]);
    } else {
        from.chunks(stride).take(h).for_each(|r| to.extend_from_slice(&r[..row]));
    }
    true
}

/// The cursor as the stream tells it.
#[derive(Default)]
struct Seen {
    pos: (i32, i32),
    /// On this display and not hidden.
    shown: bool,
    picture: Option<(u64, Arc<CursorImage>)>,
    /// Counts changes.
    changes: u64,
}

/// From the stream to the cursor's thread. Outlives a stream.
#[derive(Default)]
pub struct CursorFeed {
    seen: Mutex<Seen>,
    changed: Condvar,
}

impl CursorFeed {
    /// `c`: a `spa_meta_cursor` (the numbers are id, flags, position, hotspot, where its picture is), and
    /// what comes with it.
    fn update(&self, c: &[u8]) {
        let n = |i: usize| word(c, 4 * i);
        let (Some(id), Some(x), Some(y), Some(hot_x), Some(hot_y), Some(at)) = (n(0), n(2), n(3), n(4), n(5), n(6)) else { return };
        let mut s = lock(&self.seen);
        // Without an id there is no cursor on this display.
        let on = id != 0;
        if on {
            s.pos = (x as i32, y as i32);
            // Otherwise its picture is the last one.
            if at as usize >= std::mem::size_of::<spa::sys::spa_meta_cursor>() {
                s.picture = picture(c.get(at as usize..).unwrap_or(&[]), (hot_x as i32, hot_y as i32)).map(|p| (image_key(&p), Arc::new(p)));
            }
        }
        s.shown = on && s.picture.is_some();
        s.changes += 1;
        self.changed.notify_all();
    }

    pub fn hide(&self) {
        let mut s = lock(&self.seen);
        (s.shown, s.changes) = (false, s.changes + 1);
        self.changed.notify_all();
    }

    fn wake(&self) {
        lock(&self.seen).changes += 1;
        self.changed.notify_all();
    }
}

/// `b`: a `spa_meta_bitmap` (format, size, bytes per row, where the pixels are), and what comes with it.
/// None = nothing to see: the cursor is hidden.
fn picture(b: &[u8], hotspot: (i32, i32)) -> Option<CursorImage> {
    let n = |i: usize| word(b, 4 * i);
    let (format, w, h, stride, at) = (n(0)?, n(1)?, n(2)?, n(3)? as i32, n(4)? as usize);
    if w == 0 || h == 0 || w > CURSOR_MAX || h > CURSOR_MAX || stride.unsigned_abs() > CURSOR_MAX * 4 || at < std::mem::size_of::<spa::sys::spa_meta_bitmap>() {
        return None;
    }
    let mut px = Vec::new();
    if !copy_rows(b.get(at..)?, stride, (w, h), &mut px) {
        return None;
    }
    let bgra = straight_bgra(&px, wayland_format(VideoFormat(format))?)?;
    let (hot_x, hot_y) = clamp_hotspot(hotspot, w, h);
    Some(CursorImage { w, h, hot_x, hot_y, bgra })
}

struct Task {
    rect: PxRect,
    scale: f32,
    stop: bool,
}

/// Sends the viewer what the stream tells about the cursor.
pub struct Cursor {
    feed: Arc<CursorFeed>,
    task: Arc<Mutex<Task>>,
    thread: Option<JoinHandle<()>>,
}

impl Cursor {
    pub fn start(tx: Sender, out: &OutputInfo, scale: f32, feed: Arc<CursorFeed>) -> Result<Cursor, String> {
        let task = Arc::new(Mutex::new(Task { rect: out.rect, scale, stop: false }));
        let (f, t) = (feed.clone(), task.clone());
        let run = move || {
            let _ = follow(CursorOut::new(tx), &f, &t);
        };
        let thread = std::thread::Builder::new().name("glide-cursor".into()).spawn(run).map_err(|e| format!("thread: {e}"))?;
        Ok(Cursor { feed, task, thread: Some(thread) })
    }

    fn set(&self, f: impl FnOnce(&mut Task)) {
        f(&mut lock(&self.task));
        self.feed.wake();
    }
}

fn follow(mut out: CursorOut, feed: &CursorFeed, task: &Mutex<Task>) -> Result<(), Gone> {
    let mut known = 0;
    let mut late = false;
    loop {
        let (pos, shown, picture) = {
            let mut s = lock(&feed.seen);
            while s.changes == known {
                // A position that was held back.
                let wait = if late { out.pos_wait() } else { Duration::from_secs(5) };
                if late && wait.is_zero() {
                    break;
                }
                s = feed.changed.wait_timeout(s, wait).unwrap_or_else(|e| e.into_inner()).0;
            }
            known = s.changes;
            (s.pos, s.shown, s.picture.clone())
        };
        let (rect, scale) = {
            let t = lock(task);
            if t.stop {
                return Ok(());
            }
            (t.rect, t.scale)
        };
        if let Some((key, img)) = &picture {
            out.shape(*key, img, scale)?;
        }
        late = !out.pos_wait().is_zero();
        if !late {
            out.pos(rect.left + pos.0, rect.top + pos.1, shown, rect)?;
        }
    }
}

impl CursorTask for Cursor {
    fn set_output(&self, out: &OutputInfo) {
        self.set(|t| t.rect = out.rect);
    }
    fn set_scale(&self, scale: f32) {
        self.set(|t| t.scale = scale);
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        self.set(|t| t.stop = true);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_lose_their_padding() {
        let from: Vec<u8> = (0..24).collect();
        let mut to = vec![9; 3];
        assert!(copy_rows(&from, 12, (2, 2), &mut to));
        assert_eq!(to, [0, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15, 16, 17, 18, 19]);
        assert!(copy_rows(&from[..20], 12, (2, 2), &mut to), "the last row may end without padding");
        assert!(!copy_rows(&from[..19], 12, (2, 2), &mut to));
        assert!(!copy_rows(&from, 4, (2, 2), &mut to), "rows that overlap");
        assert!(copy_rows(&from, 0, (3, 2), &mut to) && to == from, "no stride given");
    }

    #[test]
    fn a_cursor_that_claims_too_much_is_none() {
        let told = |id: u32, at: u32, b: [u32; 5], pixels: usize| {
            let words = [id, 0, 7, 8, 1, 1, at].into_iter().chain(b).flat_map(u32::to_ne_bytes);
            words.chain(std::iter::repeat_n(255, pixels)).collect::<Vec<u8>>()
        };
        let bgra = VideoFormat::BGRA.0;
        let seen = |m: &[u8]| {
            let f = CursorFeed::default();
            f.update(m);
            let s = lock(&f.seen);
            (s.pos, s.shown, s.changes)
        };
        assert_eq!(seen(&told(1, 28, [bgra, 2, 2, 8, 20], 16)), ((7, 8), true, 1));
        assert_eq!(seen(&told(0, 28, [bgra, 2, 2, 8, 20], 16)), ((0, 0), false, 1), "on another display");
        let hidden = ((7, 8), false, 1);
        assert_eq!(seen(&told(1, 28, [bgra, 2, 2, 8, 20], 15)), hidden, "more rows than there are");
        assert_eq!(seen(&told(1, 28, [bgra, 2, 2, 8, u32::MAX], 16)), hidden);
        assert_eq!(seen(&told(1, 28, [bgra, 2, 2, 8, 0], 16)), hidden, "no pixels");
        assert_eq!(seen(&told(1, 28, [0, 2, 2, 8, 20], 16)), hidden, "no format");
        assert_eq!(seen(&told(1, u32::MAX, [bgra, 2, 2, 8, 20], 16)), hidden);
        assert_eq!(seen(&told(1, 28, [bgra, 2, 2, 8, 20], 16)[..20]), ((0, 0), false, 0), "cut off");
    }

    #[test]
    fn parameters_can_be_written() {
        for b in buffers().unwrap().iter().chain([&wanted().unwrap()]) {
            assert!(Pod::from_bytes(b).is_some());
        }
        assert_eq!(wayland_format(VideoFormat::BGRx), Some(wl_shm::Format::Xrgb8888));
        assert_eq!(wayland_format(VideoFormat::YUY2), None);
    }

    #[test]
    fn a_newer_picture_replaces_one_nobody_took() {
        let shared = Shared::default();
        *lock(&shared.state) = State { format: Some((wl_shm::Format::Xrgb8888, (1, 1))), newest: Some(Picture { us: 1, size: (1, 1), ..Default::default() }), ..Default::default() };
        let (stop, _stopped) = pw::channel::channel();
        let mut c = Cast { shared: Arc::new(shared), format: wl_shm::Format::Xrgb8888, size: (1, 1), front: None, stop, thread: None };
        assert_eq!(c.acquire(Duration::ZERO), Ok(Some(1)));
        assert_eq!(c.acquire(Duration::ZERO), Ok(None));
        lock(&c.shared.state).newest = Some(Picture { us: 2, size: (2, 1), ..Default::default() });
        assert_eq!(c.acquire(Duration::ZERO), Ok(None), "it was larger for a moment");
        lock(&c.shared.state).format = Some((wl_shm::Format::Xrgb8888, (2, 1)));
        assert_eq!(c.acquire(Duration::ZERO), Err("the display changed to 2x1".into()));
        c.shared.end("over".into());
        assert_eq!(c.acquire(Duration::ZERO), Err("over".into()));
    }
}

//! A Wayland connection with the desktop's globals, and waiting on it with a timeout. Capture, the
//! cursor and input each have their own connection, so none waits for another.

use crate::host::input::PxRect;
use crate::host::session::OutputInfo;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalList, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry, wl_seat, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols_plasma::output_order::v1::client::kde_output_order_v1::{self, KdeOutputOrderV1};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1};

/// Now on the clock Wayland's time stamps use (CLOCK_MONOTONIC), in µs.
pub fn monotonic_us() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `t` is a valid timespec to write to.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000
}

/// Wakes a thread that waits in [`wait`].
pub struct Wake(OwnedFd);

impl Wake {
    pub fn new() -> std::io::Result<Wake> {
        // SAFETY: a new descriptor that nothing else owns, checked before it is used.
        unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Wake(OwnedFd::from_raw_fd(fd)))
        }
    }

    pub fn wake(&self) {
        let one = 1u64;
        // SAFETY: writes the 8 bytes an eventfd takes. Fails only when it is already signalled.
        unsafe { libc::write(self.0.as_raw_fd(), (&raw const one).cast(), 8) };
    }

    fn clear(&self) {
        let mut n = 0u64;
        // SAFETY: reads the 8 bytes an eventfd gives.
        unsafe { libc::read(self.0.as_raw_fd(), (&raw mut n).cast(), 8) };
    }

    /// Waits up to `timeout` until `wake` is called.
    pub fn wait(&self, timeout: Duration) -> Result<(), String> {
        let mut fds = [pollfd(self.0.as_fd())];
        poll(&mut fds, timeout)?;
        if fds[0].revents != 0 {
            self.clear();
        }
        Ok(())
    }
}

fn poll(fds: &mut [libc::pollfd], timeout: Duration) -> Result<(), String> {
    let ts = libc::timespec { tv_sec: timeout.as_secs() as libc::time_t, tv_nsec: timeout.subsec_nanos() as libc::c_long };
    // SAFETY: `fds` is a valid array of its length, and the signal mask isn't changed.
    let r = unsafe { libc::ppoll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, &ts, std::ptr::null()) };
    if r < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e.to_string());
        }
        fds.iter_mut().for_each(|f| f.revents = 0);
    }
    Ok(())
}

/// Waits up to `timeout` until `fd` is ready for `events` (or closed on the other side).
pub fn ready(fd: BorrowedFd, events: libc::c_short, timeout: Duration) -> Result<bool, String> {
    let mut fds = [libc::pollfd { fd: fd.as_raw_fd(), events, revents: 0 }];
    poll(&mut fds, timeout)?;
    Ok(fds[0].revents != 0)
}

pub fn set_nonblocking(fd: BorrowedFd) -> bool {
    // SAFETY: changes only the flags of a valid descriptor.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    }
}

fn pollfd(fd: BorrowedFd) -> libc::pollfd {
    libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }
}

/// Waits up to `timeout` until `fd` has something to read or `wake` was signalled.
pub fn wait_fd(fd: BorrowedFd, timeout: Duration, wake: &Wake) -> Result<(), String> {
    let mut fds = [pollfd(fd), pollfd(wake.0.as_fd())];
    poll(&mut fds, timeout)?;
    if fds[1].revents != 0 {
        wake.clear();
    }
    Ok(())
}

/// Sends what is queued, waits up to `timeout` for events and dispatches them. Returns after the
/// first batch, when `wake` was signalled, or at the timeout. Err = the desktop is gone.
pub fn wait<S>(q: &mut EventQueue<S>, state: &mut S, timeout: Duration, wake: Option<&Wake>) -> Result<(), String> {
    wait_all(&mut [(q, state)], timeout, wake)
}

/// The same for several connections: returns when one of them has something.
pub fn wait_all<S>(all: &mut [(&mut EventQueue<S>, &mut S)], timeout: Duration, wake: Option<&Wake>) -> Result<(), String> {
    let mut some = false;
    for (q, state) in all.iter_mut() {
        some |= settled(q, state)?;
    }
    if some {
        return Ok(());
    }
    read_all(&mut all.iter().map(|(q, _)| &**q), timeout, wake)?;
    all.iter_mut().try_for_each(|(q, state)| q.dispatch_pending(state).map(|_| ()).map_err(gone))
}

/// `wait_all` where all of them change the same state.
pub fn wait_shared<S>(all: &mut [&mut EventQueue<S>], state: &mut S, timeout: Duration, wake: Option<&Wake>) -> Result<(), String> {
    let mut some = false;
    for q in all.iter_mut() {
        some |= settled(q, state)?;
    }
    if some {
        return Ok(());
    }
    read_all(&mut all.iter().map(|q| &**q), timeout, wake)?;
    all.iter_mut().try_for_each(|q| q.dispatch_pending(state).map(|_| ()).map_err(gone))
}

fn gone(e: impl std::fmt::Display) -> String {
    format!("the Wayland connection ended: {e}")
}

/// Dispatches what has come already and sends what is queued. True = there was something.
fn settled<S>(q: &mut EventQueue<S>, state: &mut S) -> Result<bool, String> {
    let some = q.dispatch_pending(state).map_err(gone)? > 0;
    q.flush().map_err(gone)?;
    Ok(some)
}

/// Waits until one of them can be read, and reads what there is.
fn read_all<'a, S: 'a>(all: &mut dyn Iterator<Item = &'a EventQueue<S>>, timeout: Duration, wake: Option<&Wake>) -> Result<(), String> {
    let guards: Option<Vec<_>> = all.map(|q| q.prepare_read()).collect();
    let Some(guards) = guards else { return Ok(()) };
    let mut fds: Vec<_> = guards.iter().map(|g| pollfd(g.connection_fd())).collect();
    fds.extend(wake.map(|w| pollfd(w.0.as_fd())));
    poll(&mut fds, timeout)?;
    for (guard, fd) in guards.into_iter().zip(&fds) {
        if fd.revents == 0 {
            continue;
        }
        match guard.read() {
            Ok(_) => {}
            // Another reader took the events.
            Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(gone(e)),
        }
    }
    if let Some(w) = wake.filter(|_| fds.last().is_some_and(|f| f.revents != 0)) {
        w.clear();
    }
    Ok(())
}

/// Dispatches what the desktop has sent so far, without waiting for more.
pub fn take_arrived<S>(q: &mut EventQueue<S>, state: &mut S) -> Result<(), String> {
    while ready(q.as_fd(), libc::POLLIN, Duration::ZERO)? {
        wait(q, state, Duration::ZERO, None)?;
    }
    q.dispatch_pending(state).map(|_| ()).map_err(|e| format!("the Wayland connection ended: {e}"))
}

/// `wait` until `done` says so, or an error after `limit`.
pub fn wait_until<S>(q: &mut EventQueue<S>, state: &mut S, limit: Duration, what: &str, done: impl Fn(&S) -> bool) -> Result<(), String> {
    let end = Instant::now() + limit;
    while !done(state) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("the desktop didn't answer ({what})"));
        }
        wait(q, state, left, None)?;
    }
    Ok(())
}

pub fn connect() -> Result<Connection, String> {
    Connection::connect_to_env().map_err(|e| format!("no Wayland desktop: {e}"))
}

/// A display as the desktop describes it.
#[derive(Clone, Debug)]
pub struct Output {
    pub proxy: wl_output::WlOutput,
    pub name: String,
    pub mode: (i32, i32),
    transform: Option<wl_output::Transform>,
    int_scale: i32,
    pub logical_pos: (i32, i32),
    logical_size: (i32, i32),
    /// mHz, 0 = unknown.
    pub refresh: i32,
    /// The monitor's name as far as the desktop knows it.
    pub model: String,
}

impl Output {
    pub fn new(proxy: wl_output::WlOutput) -> Output {
        Output { proxy, name: String::new(), mode: (0, 0), transform: None, int_scale: 1, logical_pos: (0, 0), logical_size: (0, 0), refresh: 0, model: String::new() }
    }

    /// It has a picture.
    pub fn is_on(&self) -> bool {
        self.mode.0 > 0 && self.mode.1 > 0
    }

    /// Physical pixels, turned the way the picture is shown.
    fn pixels(&self) -> (i32, i32) {
        // The odd transforms are the quarter turns (90, 270 and their mirrored forms).
        if self.transform.is_some_and(|t| t as u32 % 2 == 1) {
            (self.mode.1, self.mode.0)
        } else {
            self.mode
        }
    }

    /// Its size as the desktop's arrangement of displays counts.
    pub fn logical_size(&self) -> (i32, i32) {
        match self.logical_size {
            (w, h) if w > 0 && h > 0 => (w, h),
            _ => self.pixels(),
        }
    }

    pub fn scale(&self) -> f32 {
        match (self.pixels().0, self.logical_size.0) {
            (px, l) if px > 0 && l > 0 => px as f32 / l as f32,
            _ => self.int_scale.max(1) as f32,
        }
    }

    /// Where it is on the desktop, in logical units.
    pub fn place(&self) -> crate::streams::Rect {
        let scale = self.scale();
        let (w, h) = self.pixels();
        crate::streams::Rect { x: self.logical_pos.0, y: self.logical_pos.1, w: (w as f32 / scale).round() as i32, h: (h as f32 / scale).round() as i32 }
    }

    pub fn info(&self) -> OutputInfo {
        let (w, h) = self.pixels();
        // Only the size matters to the session: positions are normalized over the display, and the
        // pointer is bound to it.
        OutputInfo { name: self.name.clone(), rect: PxRect { left: 0, top: 0, right: w, bottom: h }, scale: self.scale() }
    }
}

/// The display to stream without a choice: the one the desktop calls its main one (GNOME, KDE), or the
/// one at its top left. Wayland itself has no main display.
pub fn main_output<'a>(outputs: &'a [Output], main: Option<&str>) -> Option<&'a Output> {
    if let Some(o) = outputs.iter().find(|o| o.is_on() && main == Some(&o.name)) {
        return Some(o);
    }
    outputs.iter().filter(|o| o.is_on()).min_by_key(|o| ((o.logical_pos.0 as i64).pow(2) + (o.logical_pos.1 as i64).pow(2), &o.name))
}

/// The desktop's displays, as one connection sees them.
#[derive(Default)]
pub struct Desktop {
    pub outputs: Vec<Output>,
    /// Something about the displays changed since `open`.
    pub changed: bool,
    /// The names of KDE's displays, the main one first.
    order: Vec<String>,
    /// The name of the main display, if the desktop has one.
    main: Option<String>,
}

impl Desktop {
    pub fn open() -> Result<(Connection, GlobalList, EventQueue<Desktop>, Desktop), String> {
        let conn = connect()?;
        let (globals, mut q) = registry_queue_init::<Desktop>(&conn).map_err(|e| format!("no Wayland desktop: {e}"))?;
        let d = Desktop::read(&globals, &mut q)?;
        Ok((conn, globals, q, d))
    }

    /// The displays there are now, with new objects for them.
    pub fn read(globals: &GlobalList, q: &mut EventQueue<Desktop>) -> Result<Desktop, String> {
        let qh = q.handle();
        let xdg: Option<ZxdgOutputManagerV1> = globals.bind(&qh, 1..=3, ()).ok();
        let mut d = Desktop::default();
        for g in globals.contents().clone_list().iter().filter(|g| g.interface == wl_output::WlOutput::interface().name) {
            let o: wl_output::WlOutput = globals.registry().bind(g.name, g.version.min(4), &qh, ());
            if let Some(x) = &xdg {
                x.get_xdg_output(&o, &qh, o.clone());
            }
            d.outputs.push(Output::new(o));
        }
        let _order: Option<KdeOutputOrderV1> = globals.bind(&qh, 1..=1, ()).ok();
        q.roundtrip(&mut d).map_err(|e| format!("the Wayland connection ended: {e}"))?;
        d.main = match d.order.first() {
            None if d.outputs.len() > 1 => super::gnome::main_display(),
            first => first.cloned(),
        };
        d.changed = false;
        Ok(d)
    }

    /// The display to stream without a choice.
    pub fn main(&self) -> Option<&Output> {
        main_output(&self.outputs, self.main.as_deref())
    }
}

impl Dispatch<KdeOutputOrderV1, ()> for Desktop {
    fn event(s: &mut Self, _: &KdeOutputOrderV1, ev: kde_output_order_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        s.changed = true;
        if let kde_output_order_v1::Event::Output { output_name } = ev {
            s.order.push(output_name);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Desktop {
    fn event(s: &mut Self, _: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {
        s.changed |= match ev {
            wl_registry::Event::Global { interface, .. } => interface == wl_output::WlOutput::interface().name,
            // It doesn't say of what, and it is rare.
            _ => true,
        };
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Desktop {
    fn event(s: &mut Self, proxy: &wl_output::WlOutput, ev: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        s.changed = true;
        let Some(o) = s.outputs.iter_mut().find(|o| o.proxy == *proxy) else { return };
        match ev {
            wl_output::Event::Mode { flags: WEnum::Value(f), width, height, refresh } if f.contains(wl_output::Mode::Current) => {
                (o.mode, o.refresh) = ((width, height), refresh);
            }
            wl_output::Event::Geometry { transform, model, .. } => (o.transform, o.model) = (transform.into_result().ok(), model),
            wl_output::Event::Scale { factor } => o.int_scale = factor,
            wl_output::Event::Name { name } => o.name = name,
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, wl_output::WlOutput> for Desktop {
    fn event(s: &mut Self, _: &zxdg_output_v1::ZxdgOutputV1, ev: zxdg_output_v1::Event, of: &wl_output::WlOutput, _: &Connection, _: &QueueHandle<Self>) {
        s.changed = true;
        let Some(o) = s.outputs.iter_mut().find(|o| o.proxy == *of) else { return };
        match ev {
            zxdg_output_v1::Event::LogicalPosition { x, y } => o.logical_pos = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => o.logical_size = (width, height),
            _ => {}
        }
    }
}

delegate_noop!(Desktop: ignore wl_seat::WlSeat);
delegate_noop!(Desktop: ZxdgOutputManagerV1);

/// One connection's globals and the display to stream.
pub struct Setup {
    pub conn: Connection,
    pub globals: GlobalList,
    pub output: Output,
    /// Hears of the displays that come and go (`Desktop::read`).
    pub q: EventQueue<Desktop>,
}

impl Setup {
    /// For the display of that name, or the main one if that is None or gone.
    pub fn new(display: Option<&str>) -> Result<Setup, String> {
        let (conn, globals, q, d) = Desktop::open()?;
        let named = d.outputs.iter().find(|o| o.is_on() && display == Some(&o.name));
        let output = named.or_else(|| d.main()).ok_or("the desktop has no display")?.clone();
        Ok(Setup { conn, globals, output, q })
    }

    /// What the desktop has: a computer without a keyboard or mouse has no such object to ask for, and
    /// asking all the same ends the connection.
    pub fn seat_has(&self) -> Result<wl_seat::Capability, String> {
        let mut q = self.conn.new_event_queue();
        let seat: wl_seat::WlSeat = self.globals.bind(&q.handle(), 1..=7, ()).map_err(|e| format!("no seat: {e}"))?;
        let mut has = SeatHas(wl_seat::Capability::empty());
        q.roundtrip(&mut has).map_err(|e| format!("the Wayland connection ended: {e}"))?;
        if seat.version() >= 5 {
            seat.release();
        }
        Ok(has.0)
    }

    /// Hyprland reports cursor positions in logical coordinates; the protocol asks for pixels.
    pub fn is_hyprland(&self) -> bool {
        self.globals.contents().with_list(|l| l.iter().any(|g| g.interface.starts_with("hyprland_")))
    }
}

struct SeatHas(wl_seat::Capability);

impl Dispatch<wl_seat::WlSeat, ()> for SeatHas {
    fn event(s: &mut Self, _: &wl_seat::WlSeat, ev: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = ev {
            s.0 = c;
        }
    }
}

/// Memory shared with the desktop, as one buffer.
pub struct ShmBuffer {
    pub buffer: wayland_client::protocol::wl_buffer::WlBuffer,
    pub format: wl_shm::Format,
    pub width: u32,
    pub height: u32,
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the mapping belongs to this value alone, and its address doesn't depend on the thread.
unsafe impl Send for ShmBuffer {}

impl ShmBuffer {
    /// 4 bytes per pixel, rows without padding.
    pub fn new<S>(shm: &wl_shm::WlShm, qh: &QueueHandle<S>, width: u32, height: u32, format: wl_shm::Format) -> Result<ShmBuffer, String>
    where
        S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wayland_client::protocol::wl_buffer::WlBuffer, ()> + 'static,
    {
        let size = i32::try_from(width as u64 * height as u64 * 4).ok().filter(|&n| n > 0).ok_or_else(|| format!("impossible picture size {width}x{height}"))?;
        let err = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        // SAFETY: a new descriptor owned here, sized before it is mapped; the mapping's length is
        // the file's.
        unsafe {
            let fd = libc::memfd_create(c"glide-frame".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(err("memfd_create"));
            }
            let fd = OwnedFd::from_raw_fd(fd);
            if libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) != 0 {
                return Err(err("ftruncate"));
            }
            let p = libc::mmap(std::ptr::null_mut(), size as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0);
            if p == libc::MAP_FAILED {
                return Err(err("mmap"));
            }
            let pool = shm.create_pool(fd.as_fd(), size, qh, ());
            let buffer = pool.create_buffer(0, width as i32, height as i32, width as i32 * 4, format, qh, ());
            pool.destroy();
            Ok(ShmBuffer { buffer, format, width, height, ptr: p.cast(), len: size as usize })
        }
    }

    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }

    /// The pixels. Only while the desktop isn't writing to the buffer (no capture into it is
    /// pending), or a frame could show parts of two pictures.
    pub fn pixels(&self) -> &[u8] {
        // SAFETY: mapped for `len` bytes until drop. The desktop's writes are other processes' and
        // end before `ready`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// To draw. Only while the desktop isn't reading from it (after its `release`), for the same reason.
    pub fn pixels_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `pixels`, and borrowed for as long as the result is used.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        // SAFETY: exactly the mapping made in `new`.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

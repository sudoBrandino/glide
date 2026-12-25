//! One socket per accepted offer. The worker owns the epoch and completes each path change
//! before the TCP reader can pass a following config or frame to the render queue.
use super::receiver::{Event, Receiver};
#[cfg(unix)]
use super::unix_wait::{Wait, Wake};
use super::wire::{on_stream, Control, Offer, VideoPath};
use crate::cloud::perms::PlainFilter;
use crate::net::{NetEvent, Sender};
use crate::util::now_us;
#[cfg(windows)]
use crate::win::udp_wait::{Wait, Wake};
use socket2::{Domain, Socket, Type};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::thread::{self, JoinHandle};

// Datagrams read per pass before the worker ticks, so feedback and NACKs keep their timing
// while a backlog is read.
pub(super) const BATCH: usize = 64;
// Consecutive receive errors, with no datagram between them, that end the path once they have
// also lasted `ERROR_US` (an adapter blip can repeat an error 64 times in well under 1 ms).
const ERRORS: u32 = 64;
const ERROR_US: u64 = 100_000;

pub(super) struct Active {
    on: Arc<AtomicBool>,
    orphaned: Arc<AtomicBool>,
}

impl Active {
    pub fn new(on: Arc<AtomicBool>, orphaned: Arc<AtomicBool>) -> Self {
        Self { on, orphaned }
    }
}

impl Drop for Active {
    // A worker that ends with UDP shown (a panic) never sent `VideoPath(false)`: the next
    // change on the TCP reader does.
    fn drop(&mut self) {
        if self.on.swap(false, Ordering::AcqRel) {
            self.orphaned.store(true, Ordering::Release);
        }
    }
}

/// The host's own datagrams: IP and port only. An IPv6 source never carries the flow label or
/// scope id of the TCP peer address it is compared with.
pub(super) fn from_peer(source: SocketAddr, peer: SocketAddr) -> bool {
    source.ip() == peer.ip() && source.port() == peer.port()
}

// An ICMP error for an earlier send (Windows reports port unreachable on recv) or a datagram
// larger than the buffer: the datagram is lost, but the socket is fine.
fn dropped(e: &io::Error) -> bool {
    #[cfg(windows)]
    const RESETS: [i32; 2] = [10040, 10052]; // WSAEMSGSIZE, WSAENETRESET
    #[cfg(unix)]
    const RESETS: [i32; 2] = [libc::EMSGSIZE, libc::ENETRESET];
    matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused)
        || e.raw_os_error().is_some_and(|code| RESETS.contains(&code))
}

#[derive(Debug, PartialEq)]
pub(super) enum Pass {
    /// The socket is empty: the worker may wait.
    Drained,
    /// `BATCH` datagrams read: the socket may hold more.
    More,
    /// The socket keeps failing.
    Failed,
}

pub(super) struct Reader {
    peer: SocketAddr,
    errors: u32,
    first_error: u64,
    unexpected: bool,
    // One extra byte detects truncation even on platforms where recv returns the buffer length.
    buf: [u8; 1453],
}

impl Reader {
    pub fn new(peer: SocketAddr) -> Self {
        Self { peer, errors: 0, first_error: 0, unexpected: false, buf: [0; 1453] }
    }

    /// Read what the socket holds, up to `BATCH` datagrams, before the worker runs any timer.
    /// After a stall (the handler lock, preemption) the queue holds fragments that arrived
    /// before `now`, and expiring first would abandon a frame they complete.
    pub fn pass(
        &mut self,
        receiver: &mut Receiver,
        mut recv: impl FnMut(&mut [u8]) -> io::Result<(usize, SocketAddr)>,
        now: impl Fn() -> u64,
    ) -> Pass {
        let mut read = 0;
        while read < BATCH {
            match recv(&mut self.buf) {
                Ok((n, source)) => {
                    read += 1;
                    self.errors = 0;
                    if from_peer(source, self.peer) {
                        receiver.receive(&mut self.buf[..n], now());
                    } else if !self.unexpected {
                        crate::viewer_log!("UDP video: ignoring packets outside the offered endpoint");
                        self.unexpected = true;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Pass::Drained,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if dropped(&e) => {
                    read += 1;
                    receiver.drops += 1;
                }
                Err(e) => {
                    read += 1;
                    let t = now();
                    if self.errors == 0 {
                        self.first_error = t;
                    }
                    self.errors = self.errors.saturating_add(1);
                    if self.errors >= ERRORS && t.saturating_sub(self.first_error) >= ERROR_US {
                        crate::viewer_log!("UDP video: receive keeps failing: {e}");
                        return Pass::Failed;
                    }
                }
            }
        }
        Pass::More
    }
}

pub(crate) enum Change {
    Config,
    Path(VideoPath),
    ProtocolError,
}

pub(crate) struct Path {
    changes: mpsc::Sender<(Change, mpsc::Sender<(u16, bool)>)>,
    active: Arc<AtomicBool>,
    orphaned: Arc<AtomicBool>,
    handle: Arc<dyn Fn(NetEvent) + Send + Sync>,
    stop: Arc<AtomicBool>,
    wake: Arc<Wake>,
    worker: Option<JoinHandle<()>>,
    control: Option<JoinHandle<()>>,
}

impl Path {
    /// Receives from `peer`, the host's socket, at `own` if the connection took a direct way from there. `bound` gets the port of this side's before the host does.
    pub fn start(
        peer: SocketAddr,
        own: Option<std::net::Ipv4Addr>,
        bound: impl FnOnce(u16),
        offer: Offer,
        last_epoch: u16,
        stream: u8,
        sender: Sender,
        filter: Option<PlainFilter>,
        handle: impl Fn(NetEvent) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let handle: Arc<dyn Fn(NetEvent) + Send + Sync> = Arc::new(handle);
        let socket = Socket::new(Domain::for_address(peer), Type::DGRAM, None)?;
        if let Err(e) = socket.set_recv_buffer_size(8 << 20) {
            crate::viewer_log!("UDP receive buffer: {e}, keeping the system default");
        }
        if matches!(peer, SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_some()) {
            socket.set_only_v6(false)?;
        }
        let local: SocketAddr = if peer.is_ipv4() { ([0; 4], 0).into() } else { ([0; 8], 0).into() };
        match own.filter(|_| peer.is_ipv4()) {
            Some(own) => crate::direct_way::leave_from(&socket, own)?,
            None => socket.bind(&local.into())?,
        }
        socket.set_nonblocking(true)?;
        let socket = UdpSocket::from(socket);
        #[cfg(windows)]
        if let Err(e) = crate::win::udp_wait::ignore_icmp_resets(&socket) {
            crate::viewer_log!("UDP video: can't turn off ICMP resets: {e}");
        }
        let (wait, wake) = Wait::new(&socket)?;
        let port = socket.local_addr()?.port();
        bound(port);
        let (changes, rx) = mpsc::channel::<(Change, mpsc::Sender<(u16, bool)>)>();
        let active = Arc::new(AtomicBool::new(false));
        let orphaned = Arc::new(AtomicBool::new(false));
        let worker_active = Active::new(active.clone(), orphaned.clone());
        let worker_handle = handle.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        // One possible Close per offer. A blocked TCP writer must never hold up
        // datagram reception, probes or a path change.
        let (close_tx, close_rx) = mpsc::channel::<Control>();
        let writer = sender.clone();
        let control = thread::Builder::new().name("glide-udp-control".into()).spawn(move || {
            if let Ok(close) = close_rx.recv() {
                let _ = writer.send_plaintext(&on_stream(stream, close.encode()));
            }
        })?;
        let (start, answer) = mpsc::channel();
        let worker_sender = sender.clone();
        let worker = thread::Builder::new().name("glide-udp".into()).spawn(move || {
            let udp = worker_active;
            let handle = worker_handle;
            let sender = worker_sender;
            if answer.recv().is_err() {
                return;
            }
            let mut receiver = Receiver::new(&offer, filter, last_epoch, now_us());
            drop(offer);
            let mut reader = Reader::new(peer);
            // Hands the receiver's events on. False when the path is being torn down.
            let dispatch = |receiver: &mut Receiver| {
                receiver.report_loss();
                for event in receiver.events.drain(..) {
                    if done.load(Ordering::Acquire) || sender.is_closed() {
                        return false;
                    }
                    match event {
                        Event::Send(data) => {
                            let _ = socket.send_to(&data, peer);
                        }
                        Event::Video(msg) => handle(NetEvent::Msg(msg)),
                        Event::Loss { abandoned, resyncs } => handle(NetEvent::UdpLoss { abandoned, resyncs }),
                        Event::Path(on) => {
                            udp.on.store(on, Ordering::Release);
                            crate::viewer_log!("video path: {}", if on { "UDP" } else { "TCP" });
                            handle(NetEvent::VideoPath(on));
                        }
                        Event::Close { epoch, reason } => {
                            crate::viewer_log!("closing UDP video epoch {epoch}, reason {reason}");
                            let _ = close_tx.send(Control::Close { epoch, reason });
                        }
                    }
                }
                true
            };
            while !done.load(Ordering::Acquire) && !sender.is_closed() {
                // Read first: a change's frames and the timers both see the whole backlog.
                let pass = reader.pass(&mut receiver, |buf| socket.recv_from(buf), now_us);
                let now = now_us();
                match pass {
                    Pass::Drained => receiver.tick(now),
                    Pass::More => receiver.tick_backlog(now),
                    Pass::Failed => receiver.fail(3),
                }
                let change = rx.try_recv().ok();
                let ended = match &change {
                    Some((Change::Path(path), _)) => receiver.path(*path, now_us()),
                    Some((Change::Config, _)) => {
                        receiver.config();
                        false
                    }
                    Some((Change::ProtocolError, _)) => {
                        receiver.fail(3);
                        false
                    }
                    None => false,
                };
                if !dispatch(&mut receiver) {
                    return;
                }
                if let Some((_, ack)) = change {
                    let _ = ack.send((receiver.last_epoch, ended));
                    if ended {
                        break;
                    }
                }
                if pass == Pass::Failed {
                    // The host falls back to TCP and its VideoPath(0) finds this worker gone.
                    break;
                }
                if pass == Pass::Drained {
                    let ms = receiver.wait_ms(now_us());
                    if ms != 0 {
                        if let Err(e) = wait.wait(&socket, ms) {
                            crate::viewer_log!("UDP video wait failed: {e}");
                            receiver.fail(3);
                            dispatch(&mut receiver);
                            break;
                        }
                    }
                }
            }
            crate::viewer_log!("UDP video stopped, {} datagrams dropped", receiver.drops);
        })?;
        let path = Self { changes, active, orphaned, handle, stop, wake, worker: Some(worker), control: Some(control) };
        if sender.send_plaintext(&on_stream(stream, Control::Answer(port).encode())).is_ok() {
            let _ = start.send(());
        }
        Ok(path)
    }

    /// Wait for all old-frame callbacks before dispatching the next TCP record.
    pub fn change(&self, change: Change, last_epoch: &mut u16) -> bool {
        let (tx, rx) = mpsc::channel();
        if self.changes.send((change, tx)).is_ok() {
            self.wake.signal();
            if let Ok((epoch, ended)) = rx.recv() {
                *last_epoch = epoch;
                return ended;
            }
        }
        // The worker is gone. Unwinding drops the ack sender before the `Active` guard sets
        // `orphaned`, so wait (bounded) for the thread to finish before reading it.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while self.worker.as_ref().is_some_and(|w| !w.is_finished()) && std::time::Instant::now() < deadline {
            thread::yield_now();
        }
        // If it went while showing UDP, the overlay must hear it.
        if self.orphaned.swap(false, Ordering::AcqRel) {
            crate::viewer_log!("video path: TCP (UDP worker ended)");
            (self.handle)(NetEvent::VideoPath(false));
        }
        true
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// The overlay still shows UDP: the path is active, or its worker ended without saying so.
    pub fn shown(&self) -> bool {
        self.active() || self.orphaned.load(Ordering::Acquire)
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.signal();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(control) = self.control.take() {
            let _ = control.join();
        }
    }
}

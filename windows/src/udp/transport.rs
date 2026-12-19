//! One socket per accepted offer. The worker owns the epoch and completes each path change
//! before the TCP reader can pass a following config or frame to the render queue.
use super::receiver::{Event, Receiver};
#[cfg(unix)]
use super::unix_wait::{Wait, Wake};
use super::wire::{Control, Offer, VideoPath};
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

struct Active(Arc<AtomicBool>);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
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
    stop: Arc<AtomicBool>,
    wake: Arc<Wake>,
    worker: Option<JoinHandle<()>>,
    control: Option<JoinHandle<()>>,
}

impl Path {
    pub fn start(
        mut peer: SocketAddr,
        offer: Offer,
        last_epoch: u16,
        sender: Sender,
        filter: Option<PlainFilter>,
        handle: impl Fn(NetEvent) + Send + 'static,
    ) -> io::Result<Self> {
        peer.set_port(offer.port);
        let socket = Socket::new(Domain::for_address(peer), Type::DGRAM, None)?;
        if let Err(e) = socket.set_recv_buffer_size(8 << 20) {
            crate::viewer_log!("UDP receive buffer: {e}, keeping the system default");
        }
        if matches!(peer, SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_some()) {
            socket.set_only_v6(false)?;
        }
        let local: SocketAddr = if peer.is_ipv4() { ([0; 4], 0).into() } else { ([0; 8], 0).into() };
        socket.bind(&local.into())?;
        socket.set_nonblocking(true)?;
        let socket = UdpSocket::from(socket);
        let (wait, wake) = Wait::new(&socket)?;
        let port = socket.local_addr()?.port();
        let (changes, rx) = mpsc::channel::<(Change, mpsc::Sender<(u16, bool)>)>();
        let active = Arc::new(AtomicBool::new(false));
        let worker_active = active.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        // One possible Close per offer. A blocked TCP writer must never hold up
        // datagram reception, probes or a path change.
        let (close_tx, close_rx) = mpsc::channel::<Control>();
        let writer = sender.clone();
        let control = thread::Builder::new().name("glide-udp-control".into()).spawn(move || {
            if let Ok(close) = close_rx.recv() {
                let _ = writer.send_plaintext(&close.encode());
            }
        })?;
        let (start, answer) = mpsc::channel();
        let worker_sender = sender.clone();
        let worker = thread::Builder::new().name("glide-udp".into()).spawn(move || {
            let udp = Active(worker_active);
            let sender = worker_sender;
            if answer.recv().is_err() {
                return;
            }
            let mut receiver = Receiver::new(&offer, filter, last_epoch, now_us());
            drop(offer);
            let mut unexpected = false;
            // One extra byte detects truncation even on platforms where recv returns the buffer length.
            let mut buf = [0u8; 1453];
            while !done.load(Ordering::Acquire) && !sender.is_closed() {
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
                receiver.tick(now_us());
                for event in receiver.events.drain(..) {
                    if done.load(Ordering::Acquire) || sender.is_closed() {
                        return;
                    }
                    match event {
                        Event::Send(data) => {
                            let _ = socket.send_to(&data, peer);
                        }
                        Event::Video(msg) => handle(NetEvent::Msg(msg)),
                        Event::Path(on) => {
                            udp.0.store(on, Ordering::Release);
                            crate::viewer_log!("video path: {}", if on { "UDP" } else { "TCP" });
                            handle(NetEvent::VideoPath(on));
                        }
                        Event::Close { epoch, reason } => {
                            crate::viewer_log!("closing UDP video epoch {epoch}, reason {reason}");
                            let _ = close_tx.send(Control::Close { epoch, reason });
                        }
                    }
                }
                if let Some((_, ack)) = change {
                    let _ = ack.send((receiver.last_epoch, ended));
                    if ended {
                        break;
                    }
                }
                match socket.recv_from(&mut buf) {
                    Ok((n, source)) if source == peer => receiver.receive(&mut buf[..n], now_us()),
                    Ok(_) => {
                        if !unexpected {
                            crate::viewer_log!("UDP video: ignoring packets outside the offered endpoint");
                            unexpected = true;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        let ms = receiver.wait_ms(now_us());
                        if ms != 0 {
                            if let Err(e) = wait.wait(&socket, ms) {
                                crate::viewer_log!("UDP video wait failed: {e}");
                                let _ = close_tx.send(Control::Close { epoch: receiver.epoch(), reason: 3 });
                                break;
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    // Winsock reports asynchronous ICMP errors on recv.
                    Err(_) => thread::sleep(std::time::Duration::from_millis(1)),
                }
            }
            crate::viewer_log!("UDP video stopped, {} datagrams dropped", receiver.drops);
        })?;
        let path = Self { changes, active, stop, wake, worker: Some(worker), control: Some(control) };
        if sender.send_plaintext(&Control::Answer(port).encode()).is_ok() {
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
        true
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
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

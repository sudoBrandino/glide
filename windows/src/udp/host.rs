//! The host's socket for one path, around `Sender`: one thread reads it, runs the timers and sends
//! what the pacer lets out. The host has one session at a time, so a path has its own socket.
use super::crypto::random_key;
use super::sender::{Event, Sender};
#[cfg(unix)]
use super::unix_wait::{Wait, Wake};
use super::wire::Offer;
use crate::util::now_us;
#[cfg(windows)]
use crate::win::udp_wait::{Wait, Wake};
use socket2::{Domain, Socket, Type};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

/// Datagrams read before the timers run again.
const BATCH: usize = 64;
/// Version 1 of the path, and the datagram size every tunnel carries.
const VERSION: u8 = 1;
const MAX_DATAGRAM: u16 = 1200;

struct Shared {
    /// None until the viewer has answered.
    sender: Mutex<Option<Sender>>,
    events: Mutex<Vec<Event>>,
    stop: AtomicBool,
    wake: Arc<Wake>,
}

impl Shared {
    fn sender(&self) -> MutexGuard<'_, Option<Sender>> {
        self.sender.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) struct HostPath {
    offer: Offer,
    shared: Arc<Shared>,
    /// Until the worker takes them.
    socket: Option<(UdpSocket, Wait)>,
    worker: Option<JoinHandle<()>>,
}

fn bind(at: SocketAddr) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::for_address(at), Type::DGRAM, None)?;
    // The system may give less; a keyframe leaves in bursts of 64 KiB.
    let _ = s.set_send_buffer_size(4 << 20);
    let _ = s.set_recv_buffer_size(1 << 20);
    s.bind(&at.into())?;
    s.set_nonblocking(true)?;
    let s = UdpSocket::from(s);
    #[cfg(windows)]
    let _ = crate::win::udp_wait::ignore_icmp_resets(&s);
    Ok(s)
}

impl HostPath {
    /// A socket on `local`, the TCP connection's own address, or on another port of it if that one
    /// is taken. Nothing is sent before `answered`.
    pub fn open(mut local: SocketAddr) -> io::Result<Self> {
        let socket = bind(local).or_else(|_| {
            local.set_port(0);
            bind(local)
        })?;
        let port = socket.local_addr()?.port();
        let (wait, wake) = Wait::new(&socket)?;
        let conn_id = u32::from_le_bytes(random_key()[..4].try_into().unwrap()).max(1);
        let offer = Offer { version: VERSION, port, conn_id, max_datagram: MAX_DATAGRAM, h2c: random_key(), c2h: random_key() };
        let shared = Arc::new(Shared { sender: Mutex::new(None), events: Mutex::default(), stop: AtomicBool::new(false), wake });
        Ok(Self { offer, shared, socket: Some((socket, wait)), worker: None })
    }

    pub fn offer(&self) -> &Offer {
        &self.offer
    }

    /// The viewer listens at `to`: starts probing it.
    pub fn answered(&mut self, to: SocketAddr, ceiling: u64) -> io::Result<()> {
        let Some((socket, wait)) = self.socket.take() else { return Ok(()) };
        *self.shared.sender() = Some(Sender::new(&self.offer, to, ceiling, now_us()));
        let shared = self.shared.clone();
        self.worker = Some(thread::Builder::new().name("glide-udp-out".into()).spawn(move || run(&shared, &socket, &wait))?);
        Ok(())
    }

    /// What happened since the last call.
    pub fn events(&self) -> Vec<Event> {
        std::mem::take(&mut *self.shared.events.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Something of the sender's; None before the answer.
    pub fn with<T>(&self, f: impl FnOnce(&mut Sender) -> T) -> Option<T> {
        self.shared.sender().as_mut().map(f)
    }

    /// Queues a frame, as `Sender::enqueue`.
    pub fn send(&self, frame: Vec<u8>, keyframe: bool, independent: bool) -> bool {
        let queued = self.with(|s| s.enqueue(frame, keyframe, independent)) == Some(true);
        self.shared.wake.signal();
        queued
    }

    /// For the log.
    pub fn summary(&self) -> Option<String> {
        self.with(|s| {
            let st = &s.stats;
            format!(
                "to {}, round trip {}, loss {}, queueing {:.1} ms, {}/{} Mbps, {} datagrams ({} MiB, {} sent again, {} tail probes), {} reports with {} gaps, {} keyframes asked for, {} address changes, {} dropped, stood still {} times (at most {} ms)",
                s.destination(),
                s.srtt_ms().map_or("unknown".into(), |ms| format!("{ms:.1} ms")),
                s.rate.loss.map_or("unknown".into(), |l| format!("{:.1}%", l * 100.0)),
                f64::from(s.rate.delay) / 1000.0,
                s.rate.bitrate() / 1_000_000,
                s.rate.ceiling() / 1_000_000,
                st.datagrams,
                st.bytes >> 20,
                st.resent,
                st.tail_probes,
                st.feedbacks,
                st.nacks,
                st.resyncs,
                st.moves,
                st.dropped,
                st.stills,
                st.longest_still / 1000,
            )
        })
    }
}

impl Drop for HostPath {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake.signal();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn run(shared: &Shared, socket: &UdpSocket, wait: &Wait) {
    // Its pace is the picture's, also while a game takes every core.
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    // One byte more than the largest datagram shows one that was cut off.
    let mut buf = [0; 1453];
    let mut failed_sends = 0u64;
    while !shared.stop.load(Ordering::Acquire) {
        let mut drained = false;
        let (out, next) = {
            let mut guard = shared.sender();
            let Some(sender) = guard.as_mut() else { return };
            for _ in 0..BATCH {
                match socket.recv_from(&mut buf) {
                    Ok((n, from)) => {
                        sender.receive(&mut buf[..n], from, now_us());
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        drained = true;
                        break;
                    }
                    Err(_) => {} // an ICMP error for something sent before, or a datagram that is too long
                }
            }
            let now = now_us();
            let out = sender.poll(now);
            (out, sender.next_wake(now))
        };
        // Only this thread sends, so the order stays.
        for (d, to) in &out.datagrams {
            // Lost like any other datagram, and repaired like one.
            if let Err(e) = socket.send_to(d, to) {
                failed_sends += 1;
                if failed_sends.is_power_of_two() {
                    crate::host::log(&format!("udp: sending failed ({failed_sends} so far): {e}"));
                }
            }
        }
        if !out.events.is_empty() {
            shared.events.lock().unwrap_or_else(|e| e.into_inner()).extend(out.events);
        }
        if drained {
            let ms = next.saturating_sub(now_us()).div_ceil(1000).min(250) as u32;
            if ms > 0 && wait.wait(socket, ms).is_err() {
                thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

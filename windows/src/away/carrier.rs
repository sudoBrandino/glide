//! One call's sockets and threads around its `Tunnel`. The app's end is a normal local TCP connection
//! (as for Glide Cloud, `cloud::bridge`), so the session code doesn't know the difference.
//!
//! UDP video goes beside the tunnel: the session sends its datagrams to a local UDP socket here (the
//! *shuttle*), and they travel as they are on the direct path.
use super::keys::TunnelKeys;
use super::line::{Line, OnCall};
use super::stun;
use super::tunnel::{Over, Setup, Tunnel, Way};
use super::wire::{self, may_send, End, MARKER};
use crate::util::{now_us, StopFlag};
use socket2::{Domain, Socket, Type};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const VIDEO: u8 = 0xc1;
/// How often a waiting thread looks whether the call is over. (Windows doesn't wake a read when the
/// socket is shut down.)
const LOOK: Duration = Duration::from_millis(500);
/// The session's end of the local connection holds this much at most, so that it notices a slow path.
const LOCAL_BUFFER: usize = 128 * 1024;
/// How long the end of a session may take to reach the other side.
const LINGER_US: u64 = 30_000_000;
const LINGER_GONE_US: u64 = 5_000_000;

struct State {
    tunnel: Tunnel,
    /// When the timer thread wakes by itself.
    timer_at: u64,
    room_wanted: bool,
    /// The app is gone: what still arrives for it is dropped.
    app_gone: bool,
    close_at: u64,
}

struct Udp {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
}

impl Udp {
    fn for_address(&self, a: &SocketAddr) -> Option<&UdpSocket> {
        if a.is_ipv4() { &self.v4 } else { &self.v6 }.as_ref()
    }
}

/// One usable mapping per socket. A reply only completes the family it was sent from.
struct Asked {
    pending: Vec<(SocketAddr, stun::Id)>,
    to: mpsc::Sender<SocketAddr>,
}

impl Asked {
    fn answered(&mut self, from: SocketAddr, packet: &[u8]) {
        let Some((_, id)) = self.pending.iter().find(|(server, _)| *server == from) else { return };
        let Some(a) = stun::address(packet, id).filter(may_send) else { return };
        if a.is_ipv6() == from.is_ipv6() {
            self.pending.retain(|(server, _)| server.is_ipv6() != from.is_ipv6());
            let _ = self.to.send(a);
        }
    }
}

pub struct Carrier {
    state: Mutex<State>,
    timer: Condvar,
    room: Condvar,
    readable: Condvar,
    line: Arc<Line>,
    call: u32,
    /// The connection to the server is for this call only.
    viewer: bool,
    app: TcpStream,
    udp: OnceLock<Udp>,
    asked: Mutex<Option<Asked>>,
    /// Asks for this computer's addresses again.
    look_again: Arc<StopFlag>,
    shuttle: OnceLock<UdpSocket>,
    app_port: AtomicU16,
    done: Arc<StopFlag>,
}

fn udp_socket(any: IpAddr) -> io::Result<UdpSocket> {
    let at = SocketAddr::new(any, 0);
    let s = Socket::new(Domain::for_address(at), Type::DGRAM, None)?;
    if at.is_ipv6() {
        s.set_only_v6(true)?;
    }
    // The system may give less.
    let _ = s.set_send_buffer_size(4 << 20);
    let _ = s.set_recv_buffer_size(4 << 20);
    s.bind(&at.into())?;
    s.set_read_timeout(Some(LOOK))?;
    let s = UdpSocket::from(s);
    #[cfg(windows)]
    let _ = crate::win::udp_wait::ignore_icmp_resets(&s);
    Ok(s)
}

/// An address that only computers nearby can use.
pub fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let o = ip.octets();
            ip.is_private() || ip.is_loopback() || ip.is_link_local() || (o[0] == 100 && o[1] & 0xc0 == 64)
        }
        IpAddr::V6(ip) => ip.is_loopback() || ip.segments()[0] & 0xfe00 == 0xfc00 || ip.segments()[0] & 0xffc0 == 0xfe80,
    }
}

/// Whether to ask a STUN server that the meeting point named. The rules of the tunnel, and only a meeting point
/// that is itself nearby may name one there. `server`: the address of the connection to it, if that is known.
fn may_ask(stun: &SocketAddr, server: Option<IpAddr>) -> bool {
    let here = |ip: IpAddr| ip.to_canonical().is_loopback();
    if here(stun.ip()) {
        return stun.port() >= 1024 && server.is_some_and(here);
    }
    may_send(stun) && (!is_private(stun.ip()) || server.is_some_and(is_private))
}

/// This computer's own address for connections to the internet. Nothing is sent.
fn own_address(to: (IpAddr, IpAddr)) -> Option<IpAddr> {
    let s = UdpSocket::bind((to.0, 0)).ok()?;
    s.connect((to.1, 9)).ok()?;
    Some(s.local_addr().ok()?.ip()).filter(|ip| !ip.is_unspecified())
}

fn resolve(host_port: &str) -> Vec<SocketAddr> {
    host_port.to_socket_addrs().map(Iterator::collect).unwrap_or_default()
}

/// Both ends of the local connection: the app's and the carrier's.
fn local_pair() -> io::Result<(TcpStream, TcpStream)> {
    let (app, ours) = crate::cloud::bridge::loopback_pair()?;
    let _ = socket2::SockRef::from(&app).set_send_buffer_size(LOCAL_BUFFER);
    let _ = socket2::SockRef::from(&ours).set_recv_buffer_size(LOCAL_BUFFER);
    ours.set_read_timeout(Some(LOOK))?;
    Ok((app, ours))
}

/// Nothing has arrived for a while.
fn only_time(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted)
}

/// A socket that keeps failing must not keep a processor busy.
fn pause(e: &io::Error) {
    if !only_time(e) {
        thread::sleep(Duration::from_millis(5));
    }
}

struct Quiet(Arc<StopFlag>);
/// A thread of a call ends the call if it fails.
impl Drop for Quiet {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.stop();
        }
    }
}

impl Carrier {
    /// Starts a call that both sides agreed to. Returns the connection for the app's session, too.
    /// The caller tells the line where the call's messages go (`Line::take`).
    pub fn start(line: Arc<Line>, call: u32, viewer: bool, keys: &TunnelKeys) -> io::Result<(TcpStream, Arc<Carrier>)> {
        let (app, ours) = local_pair()?;
        let w = &line.welcome;
        let setup = Setup { viewer, relays: w.relays, relay_kbps: w.relay_kbps };
        let c = Arc::new(Carrier {
            state: Mutex::new(State { tunnel: Tunnel::new(now_us(), &setup, keys), timer_at: 0, room_wanted: false, app_gone: false, close_at: u64::MAX }),
            timer: Condvar::new(),
            room: Condvar::new(),
            readable: Condvar::new(),
            line,
            call,
            viewer,
            app: ours,
            udp: OnceLock::new(),
            asked: Mutex::new(None),
            look_again: StopFlag::new(),
            shuttle: OnceLock::new(),
            app_port: AtomicU16::new(0),
            done: StopFlag::new(),
        });
        let started = c.spawn("timer", Self::keep_time).and_then(|()| c.spawn("in", Self::read_app)).and_then(|()| c.spawn("out", Self::to_app));
        if let Err(e) = started {
            c.close();
            return Err(e);
        }
        Ok((app, c))
    }

    fn spawn(self: &Arc<Self>, name: &str, f: impl FnOnce(&Arc<Carrier>) + Send + 'static) -> io::Result<()> {
        let c = self.clone();
        thread::Builder::new().name(format!("glide-away-{name}")).spawn(move || {
            let _quiet = Quiet(c.done.clone());
            f(&c)
        })?;
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // -------------------------------------------------------------- for the session

    /// The other computer's address while the session runs directly between the two.
    pub fn direct(&self) -> Option<SocketAddr> {
        self.state().tunnel.direct()
    }

    /// The other side has proven that it is there.
    pub fn awake(&self) -> bool {
        self.state().tunnel.awake()
    }

    pub fn is_over(&self) -> bool {
        self.done.is_stopped()
    }

    /// Waits this long. False = the call is over.
    pub fn wait_for_the_end(&self, d: Duration) -> bool {
        self.done.sleep(d)
    }

    /// Where the session sends its UDP video to, as if the other side were there.
    pub fn video_address(self: &Arc<Self>) -> io::Result<SocketAddr> {
        if let Some(s) = self.shuttle.get() {
            return s.local_addr();
        }
        let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        let _ = socket2::SockRef::from(&s).set_send_buffer_size(4 << 20);
        let _ = socket2::SockRef::from(&s).set_recv_buffer_size(4 << 20);
        s.set_read_timeout(Some(LOOK))?;
        #[cfg(windows)]
        let _ = crate::win::udp_wait::ignore_icmp_resets(&s);
        if self.shuttle.set(s).is_ok() {
            self.spawn("video", Self::carry_video)?;
        }
        self.shuttle.get().expect("just set").local_addr()
    }

    /// The local port of the session's UDP socket. Nobody else may use the shuttle.
    pub fn set_video_port(&self, port: u16) {
        self.app_port.store(port, Ordering::SeqCst);
    }

    /// Ends the call at once.
    pub fn close(&self) {
        let mut st = self.state();
        st.tunnel.close(Over::Done);
        self.flush(&mut st);
        self.done.stop();
        self.timer.notify_all();
    }

    // -------------------------------------------------------------- the threads

    /// Sends what is due and wakes whoever has something to do. After everything that changes the tunnel.
    fn flush(&self, st: &mut State) {
        while let Some((way, packet)) = st.tunnel.poll(now_us()) {
            match way {
                Way::Relay => self.line.packet(self.call, &packet),
                Way::Direct(a) => self.send(&a, &packet),
            }
        }
        if st.tunnel.wants_addresses() {
            self.look_again.nudge();
        }
        let at = st.tunnel.wake(now_us());
        if at < st.timer_at || st.tunnel.over().is_some() {
            st.timer_at = at;
            self.timer.notify_one();
        }
        if st.tunnel.readable() > 0 || st.tunnel.ended() || st.tunnel.over().is_some() {
            self.readable.notify_one();
        }
        if st.room_wanted {
            self.room.notify_one();
        }
    }

    /// A datagram that doesn't fit into the socket's buffer is lost, as on the way.
    fn send(&self, to: &SocketAddr, b: &[u8]) {
        if let Some(s) = self.udp.get().and_then(|u| u.for_address(to)) {
            let _ = s.send_to(b, to);
        }
    }

    fn keep_time(self: &Arc<Self>) {
        #[cfg(windows)]
        let _exact = crate::win::udp_wait::ShortWaits::new();
        if self.spawn("find", Self::find_addresses).is_err() {
            self.done.stop();
        }
        let mut st = self.state();
        let over = loop {
            st.timer_at = u64::MAX;
            if self.done.is_stopped() || now_us() >= st.close_at {
                st.tunnel.close(Over::Done);
            }
            self.flush(&mut st);
            if let Some(over) = st.tunnel.over() {
                break over;
            }
            let wait = st.timer_at.min(st.close_at).saturating_sub(now_us()).clamp(50, 1_000_000);
            st = self.timer.wait_timeout(st, Duration::from_micros(wait)).unwrap_or_else(|e| e.into_inner()).0;
        };
        drop(st);
        self.done.stop();
        self.look_again.stop();
        self.readable.notify_all();
        self.room.notify_all();
        self.line.hang_up(self.call);
        if self.viewer {
            self.line.close_after_the_rest();
        }
        if over != Over::Done {
            let _ = self.app.shutdown(Shutdown::Both);
        }
    }

    fn read_app(self: &Arc<Self>) {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match (&self.app).read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if only_time(&e) => {
                    if self.done.is_stopped() {
                        return;
                    }
                    continue;
                }
                Err(_) => break,
            };
            let mut rest = &buf[..n];
            let mut st = self.state();
            while !rest.is_empty() {
                let took = st.tunnel.write(rest);
                rest = &rest[took..];
                self.flush(&mut st);
                if self.done.is_stopped() {
                    return;
                }
                if !rest.is_empty() {
                    st.room_wanted = true;
                    st = self.room.wait_timeout(st, LOOK).unwrap_or_else(|e| e.into_inner()).0;
                    st.room_wanted = false;
                }
            }
        }
        let mut st = self.state();
        st.tunnel.finish();
        st.close_at = st.close_at.min(now_us() + LINGER_US);
        self.flush(&mut st);
        self.timer.notify_one();
    }

    fn to_app(self: &Arc<Self>) {
        let mut buf = Vec::with_capacity(64 * 1024);
        loop {
            buf.clear();
            {
                let mut st = self.state();
                while st.tunnel.readable() == 0 {
                    if st.tunnel.ended() || st.tunnel.over().is_some() {
                        let _ = self.app.shutdown(if st.tunnel.over().is_some() { Shutdown::Both } else { Shutdown::Write });
                        return;
                    }
                    st = self.readable.wait_timeout(st, Duration::from_secs(5)).unwrap_or_else(|e| e.into_inner()).0;
                }
                st.tunnel.read(&mut buf, 64 * 1024);
                self.flush(&mut st);
                if st.app_gone {
                    continue;
                }
            }
            if (&self.app).write_all(&buf).is_err() {
                let mut st = self.state();
                st.app_gone = true;
                st.close_at = st.close_at.min(now_us() + LINGER_GONE_US);
                self.timer.notify_one();
            }
        }
    }

    /// Reads one of the two UDP sockets.
    fn read_network(&self, v6: bool) {
        let Some(u) = self.udp.get() else { return };
        let Some(s) = (if v6 { &u.v6 } else { &u.v4 }) else { return };
        let mut buf = vec![0u8; 2048];
        while !self.done.is_stopped() {
            let (n, from) = match s.recv_from(&mut buf) {
                Ok(x) => x,
                Err(e) => {
                    pause(&e);
                    continue;
                }
            };
            // Without an IPv6 address's flow label and scope.
            let from = SocketAddr::new(from.ip(), from.port());
            let packet = &mut buf[..n];
            match packet.first() {
                Some(&MARKER) => {
                    let mut st = self.state();
                    st.tunnel.received(now_us(), Way::Direct(from), packet);
                    self.flush(&mut st);
                }
                Some(&VIDEO) => {
                    let port = self.app_port.load(Ordering::SeqCst);
                    let Some(shuttle) = self.shuttle.get().filter(|_| port != 0) else { continue };
                    if self.state().tunnel.knows(from) {
                        let _ = shuttle.send_to(packet, (Ipv4Addr::LOCALHOST, port));
                    }
                }
                _ if stun::is_message(packet) => {
                    if let Some(asked) = self.asked.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                        asked.answered(from, packet);
                    }
                }
                _ => {}
            }
        }
    }

    /// The session's video datagrams, on their way out.
    fn carry_video(self: &Arc<Self>) {
        let Some(s) = self.shuttle.get() else { return };
        let mut buf = vec![0u8; 2048];
        while !self.done.is_stopped() {
            let (n, from) = match s.recv_from(&mut buf) {
                Ok(x) => x,
                Err(e) => {
                    pause(&e);
                    continue;
                }
            };
            if from.port() != self.app_port.load(Ordering::SeqCst) || !from.ip().is_loopback() || buf[0] != VIDEO {
                continue;
            }
            let to = {
                let mut st = self.state();
                let to = st.tunnel.direct();
                if to.is_some() {
                    st.tunnel.video_sent(now_us());
                }
                to
            };
            if let Some(to) = to {
                self.send(&to, &buf[..n]);
            }
        }
    }

    // -------------------------------------------------------------- this computer's addresses

    /// Whenever the tunnel asks for it: opens the sockets, and finds out where this computer can be reached.
    fn find_addresses(self: &Arc<Self>) {
        loop {
            let (since, long) = (Instant::now(), Duration::from_secs(3600));
            if !self.look_again.nap(long) {
                return;
            }
            if since.elapsed() >= long {
                continue; // nobody asked
            }
            if self.udp.get().is_none() {
                let udp = Udp { v4: udp_socket(Ipv4Addr::UNSPECIFIED.into()).ok(), v6: udp_socket(Ipv6Addr::UNSPECIFIED.into()).ok() };
                let _ = self.udp.set(udp);
                for v6 in [false, true] {
                    if self.spawn("udp", move |c| c.read_network(v6)).is_err() {
                        return self.done.stop();
                    }
                }
            }
            self.find_once();
        }
    }

    fn find_once(&self) {
        let udp = self.udp.get().expect("opened before");
        let port = |s: &Option<UdpSocket>| s.as_ref().and_then(|s| s.local_addr().ok()).map(|a| a.port());
        let own4 = own_address((Ipv4Addr::UNSPECIFIED.into(), Ipv4Addr::new(192, 0, 2, 1).into()));
        let own6 = own_address((Ipv6Addr::UNSPECIFIED.into(), Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into()));
        let mut mine: Vec<SocketAddr> = Vec::new();
        mine.extend(own4.zip(port(&udp.v4)).map(SocketAddr::from));
        mine.extend(own6.zip(port(&udp.v6)).map(SocketAddr::from));
        mine.retain(may_send);
        self.tell(&mine);

        let mut servers: Vec<(SocketAddr, stun::Id)> = Vec::new();
        for name in &self.line.welcome.stun {
            let all = resolve(name);
            for v6 in [false, true] {
                let fits = |a: &&SocketAddr| a.is_ipv6() == v6 && udp.for_address(a).is_some() && may_ask(a, self.line.server);
                if let Some(a) = all.iter().find(fits).filter(|a| !servers.iter().any(|(server, _)| server == *a)) {
                    let id = super::keys::random16();
                    servers.push((*a, id[..12].try_into().expect("12 of 16")));
                }
            }
        }
        let (to, answers) = mpsc::channel();
        *self.asked.lock().unwrap_or_else(|e| e.into_inner()) = Some(Asked { pending: servers.clone(), to });
        'tries: for wait in [500, 1000, 1500] {
            for (a, id) in &servers {
                self.send(a, &stun::question(id));
            }
            let until = Instant::now() + Duration::from_millis(wait);
            while !servers.is_empty() {
                if self.done.is_stopped() {
                    break 'tries;
                }
                let Ok(a) = answers.recv_timeout(until.saturating_duration_since(Instant::now())) else { continue 'tries };
                servers.retain(|(server, _)| server.is_ipv6() != a.is_ipv6());
                if !mine.contains(&a) {
                    mine.push(a);
                    self.tell(&mine);
                }
            }
            break;
        }
        *self.asked.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn tell(&self, mine: &[SocketAddr]) {
        let mut st = self.state();
        st.tunnel.set_addresses(mine.to_vec());
        self.flush(&mut st);
    }
}

impl OnCall for Carrier {
    fn answer(&self, _: &[u8]) {}
    fn data(&self, packets: &[u8]) {
        let mut st = self.state();
        for p in wire::packets(packets) {
            st.tunnel.received(now_us(), Way::Relay, &mut p.to_vec());
        }
        self.flush(&mut st);
    }
    fn end(&self, _: Option<End>) {
        let mut st = self.state();
        st.tunnel.relay_gone();
        self.flush(&mut st);
        self.timer.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses() {
        let p = |s: &str| is_private(s.parse().unwrap());
        assert!(["10.1.2.3", "192.168.0.1", "172.31.0.1", "100.64.0.1", "127.0.0.1", "::1", "fd00::1", "fe80::1", "::ffff:10.0.0.1"].iter().all(|a| p(a)));
        assert!(!["9.9.9.9", "172.32.0.1", "100.128.0.1", "2606:4700::1"].iter().any(|a| p(a)));
    }

    #[test]
    fn only_a_usable_reply_from_the_asked_server_finishes_a_socket() {
        let server = "9.9.9.9:3478".parse().unwrap();
        let other = "9.9.9.9:3479".parse().unwrap();
        let v6 = "[2606:4700::1]:3478".parse().unwrap();
        let (to, answers) = mpsc::channel();
        let mut asked = Asked { pending: vec![(server, [1; 12]), (other, [2; 12]), (v6, [3; 12])], to };
        let reply = |id, first| {
            let mut b = stun::question(&[id; 12]);
            b.truncate(20);
            b[0] = 1;
            b[3] = 12;
            b.extend([0, 1, 0, 8, 0, 1, 0xc3, 0x50, first, 0, 0, 8]);
            b
        };
        asked.answered(other, &reply(1, 10)); // right ID, wrong source port
        asked.answered(server, &reply(2, 10));
        asked.answered(server, &reply(1, 127)); // unusable mapping
        asked.answered(v6, &reply(3, 10)); // wrong family
        assert!(answers.try_recv().is_err() && asked.pending.len() == 3);
        asked.answered(other, &reply(2, 10));
        asked.answered(server, &reply(1, 11)); // late
        assert_eq!(answers.try_recv().unwrap(), "10.0.0.8:50000".parse().unwrap());
        assert!(answers.try_recv().is_err());
        assert_eq!(asked.pending, [(v6, [3; 12])]);
    }

    #[test]
    fn stun_servers() {
        let ask = |stun: &str, server: &str| may_ask(&stun.parse().unwrap(), server.parse().ok());
        for server in ["9.9.9.9", "192.168.0.9", "127.0.0.1", "2606:4700::1", "unknown"] {
            assert!(ask("9.9.9.9:3478", server) && ask("[2606:4700::1]:3478", server), "{server}");
            assert!(!["9.9.9.9:53", "224.0.0.1:3478", "169.254.1.1:3478", "[fe80::1]:3478", "[::ffff:127.0.0.1]:80"].iter().any(|a| ask(a, server)), "{server}");
            assert_eq!(ask("192.168.0.1:3478", server), ["192.168.0.9", "127.0.0.1"].contains(&server), "{server}");
            assert_eq!(ask("127.0.0.1:3478", server) && ask("[::1]:3478", server), server == "127.0.0.1", "{server}");
        }
    }
}

//! Two computers and the real server (`meet/`) on this one, over real sockets.
use super::host::{Agent, Hooks, Reach};
use super::keys::{random16, Pair};
use super::line::{Line, OnCall};
use super::link::Link;
use super::viewer::{call, NoCall};
use super::wire::End;
use super::{Carrier, NoLine};
use crate::identity::Identity;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(20);

fn server_program() -> &'static str {
    static BUILT: OnceLock<String> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../meet");
        let out = Command::new(env!("CARGO")).current_dir(dir).env("CARGO_TARGET_DIR", format!("{dir}/target")).args(["build", "--locked", "-j6", "--bin", "glide-meet"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        format!("{dir}/target/debug/glide-meet")
    })
}

pub(crate) struct Server {
    program: Child,
    pub link: Link,
    config: std::path::PathBuf,
}

impl Server {
    pub fn start(change: impl Fn(String) -> String) -> Server {
        let run = |args: &[&str]| String::from_utf8(Command::new(server_program()).args(args).output().unwrap().stdout).unwrap();
        let text = run(&["init", "https://meet.example.org", "--behind-proxy"]).replace("127.0.0.1:8080", "127.0.0.1:0").replace("[::]:3478", "127.0.0.1:0");
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let config = std::env::temp_dir().join(format!("glide-away-test-{}-{n}.toml", std::process::id()));
        std::fs::write(&config, change(text)).unwrap();
        let link = run(&["link", "--config", config.to_str().unwrap()]);
        let mut program = Command::new(server_program()).args(["run", "--config", config.to_str().unwrap()]).stdout(Stdio::piped()).spawn().unwrap();
        let mut log = String::new();
        BufReader::new(program.stdout.take().unwrap()).read_line(&mut log).unwrap();
        let port = log.trim().rsplit(':').next().unwrap().to_string();
        let link = Link::parse(&link.trim().replace("https://meet.example.org", &format!("https://127.0.0.1:{port}"))).unwrap();
        super::ws::PLAIN.lock().unwrap().push(link.origin());
        Server { program, link, config }
    }
    fn stop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_file(&self.config);
    }
}

type Session = (TcpStream, Arc<Carrier>, [u8; 32]);

struct Host {
    id: Identity,
    agent: Arc<Agent>,
    paired: Arc<Mutex<Vec<[u8; 32]>>>,
    sessions: mpsc::Receiver<Session>,
    link: Arc<Mutex<Option<Link>>>,
}

fn host(link: &Link, viewers: &[&Identity]) -> Host {
    let id = Identity::generate();
    let paired = Arc::new(Mutex::new(viewers.iter().map(|v| v.public()).collect::<Vec<_>>()));
    let (tx, sessions) = mpsc::channel();
    let at = Arc::new(Mutex::new(Some(link.clone())));
    let (p, l, tx) = (paired.clone(), at.clone(), Mutex::new(tx));
    let hooks = Hooks {
        link: Box::new(move || l.lock().unwrap().clone()),
        viewers: Box::new(move || p.lock().unwrap().clone()),
        session: Box::new(move |s, c, k| drop(tx.lock().unwrap().send((s, c, k)))),
        changed: Box::new(|| {}),
    };
    let agent = Agent::start(Arc::new(id.clone()), hooks).unwrap();
    until("the host waits", || agent.reach() == Reach::Ready);
    known_at(link, viewers[0], &id.public());
    Host { id, agent, paired, sessions, link: at }
}

/// Returns when the server has heard that this host waits: a moment after the host has said so. Until then a
/// call finds nobody. Rings without a call in it, which the host turns down.
fn known_at(link: &Link, viewer: &Identity, host: &[u8; 32]) {
    struct Ends(Mutex<mpsc::Sender<Option<End>>>);
    impl OnCall for Ends {
        fn answer(&self, _: &[u8]) {}
        fn data(&self, _: &[u8]) {}
        fn end(&self, why: Option<End>) {
            let _ = self.0.lock().unwrap().send(why);
        }
    }
    let line = Line::open(link, None).unwrap();
    let at = Pair::viewer(viewer, host).unwrap().box_at(&link.origin());
    // Few enough for the server's limit on rings.
    for n in 0..9 {
        let (tx, ends) = mpsc::channel();
        line.ring(&at, &[0; 60], Arc::new(Ends(Mutex::new(tx))));
        match ends.recv_timeout(SOON).unwrap() {
            Some(End::Nobody) => thread::sleep(Duration::from_millis(20 << n)),
            Some(End::Left) => return line.close(),
            why => panic!("{why:?}"),
        }
    }
    panic!("the server doesn't know the host");
}

impl Drop for Host {
    fn drop(&mut self) {
        self.agent.stop();
    }
}

fn until(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < SOON, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn go() -> AtomicBool {
    AtomicBool::new(false)
}

/// Sends `n` bytes one way and checks them on the other side.
fn carry(from: &TcpStream, to: &TcpStream, n: usize) {
    let bytes = |at: usize| (at as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3];
    thread::scope(|s| {
        s.spawn(move || {
            let mut from = from;
            let mut at = 0;
            while at < n {
                let part: Vec<u8> = (at..n.min(at + 100_000)).map(bytes).collect();
                from.write_all(&part).unwrap();
                at += part.len();
            }
        });
        let mut to = to;
        to.set_read_timeout(Some(SOON)).unwrap();
        let mut got = vec![0; n];
        to.read_exact(&mut got).unwrap();
        assert!(got.iter().enumerate().all(|(i, b)| *b == bytes(i)));
    });
}

/// Whether this computer has an address that two programs on it can reach each other by.
pub(crate) fn has_a_network() -> bool {
    let s = UdpSocket::bind("0.0.0.0:0").unwrap();
    s.connect("192.0.2.1:9").is_ok()
}

/// The tunnel hands UDP datagrams to one socket at each end: the main display's (PROTOCOL.md §13).
#[test]
fn only_the_main_display_gets_a_udp_path() {
    use crate::crypto::{Opener, Sealer};
    use crate::handshake::random32;
    use crate::streams::{wrap, Msg};
    use crate::udp::wire::{Control, Offer};
    let server = Server::start(|t| t);
    let viewer = Identity::generate();
    let h = host(&server.link, &[&viewer]);
    let (app, tunnel) = call(&server.link, &viewer, &h.id.public(), &go()).unwrap();
    let (mut host_app, _host_tunnel, _) = h.sessions.recv_timeout(SOON).unwrap();
    host_app.set_read_timeout(Some(SOON)).unwrap();
    let [to_host, to_viewer, h2c, c2h] = std::array::from_fn(|_| random32());
    let mut c = crate::net::Connection::after_handshake(app, Sealer::new(&to_host), Opener::new(&to_viewer));
    c.came_through(tunnel);
    let receiver = c.spawn_receiver(|_| {});
    let offer = Offer { version: 1, port: 7420, conn_id: 42, max_datagram: 1200, h2c, c2h }.encode();
    let (mut seal, mut open) = (Sealer::new(&to_viewer), Opener::new(&to_host));
    for m in [offer.clone(), Msg::State { stream: 1, open: true, display: 2, reason: 0 }.encode(), wrap(1, &offer)] {
        host_app.write_all(&seal.seal(&m)).unwrap();
    }
    let mut answers = vec![];
    while answers.len() < 2 {
        let m = open.read_record(&mut host_app, &mut Vec::new()).unwrap();
        let (stream, m) = crate::streams::inner(&m).unwrap_or((0, &m));
        if let Some(Control::Answer(port)) = Control::decode(m) {
            answers.push((stream, port != 0));
        }
    }
    assert_eq!(answers, [(0, true), (1, false)]);
    c.stop();
    receiver.join().unwrap();
}

#[test]
fn a_session_from_away() {
    let mut server = Server::start(|t| t);
    let viewer = Identity::generate();
    let h = host(&server.link, &[&viewer]);
    let (app, tunnel) = call(&server.link, &viewer, &h.id.public(), &go()).unwrap();
    let (host_app, host_tunnel, key) = h.sessions.recv_timeout(SOON).unwrap();
    assert_eq!(key, viewer.public());
    carry(&app, &host_app, 1_000_000);
    if has_a_network() {
        until("a direct path", || tunnel.direct().is_some() && host_tunnel.direct().is_some());
        assert_ne!(tunnel.direct(), host_tunnel.direct());
        // Video beside the tunnel. Somebody else's datagrams aren't passed on.
        let sockets = [(); 3].map(|()| UdpSocket::bind("127.0.0.1:0").unwrap());
        sockets.iter().for_each(|s| s.set_read_timeout(Some(Duration::from_millis(300))).unwrap());
        let port = |s: &UdpSocket| s.local_addr().unwrap().port();
        let [ours, theirs, stranger] = &sockets;
        let (out, into) = (host_tunnel.video_address().unwrap(), tunnel.video_address().unwrap());
        host_tunnel.set_video_port(port(ours));
        tunnel.set_video_port(port(theirs));
        let mut buf = [0; 2000];
        let mut arrives = |from: &UdpSocket, via: SocketAddr, at: &UdpSocket, b: &[u8]| {
            from.send_to(b, via).unwrap();
            at.recv_from(&mut buf).ok().map(|(n, from)| (buf[..n].to_vec(), from))
        };
        let video = [&[0xc1][..], &[7; 1199]].concat();
        assert_eq!(arrives(ours, out, theirs, &video), Some((video.clone(), into)));
        assert_eq!(arrives(theirs, into, ours, &video[..40]), Some((video[..40].to_vec(), out)));
        assert_eq!(arrives(stranger, out, theirs, &video), None);
        assert_eq!(arrives(ours, out, theirs, &[0xc5; 40]), None);
        // The server isn't needed any more.
        server.stop();
        carry(&host_app, &app, 5_000_000);
        carry(&app, &host_app, 100_000);
    }
    drop(app);
    let mut rest = Vec::new();
    (&host_app).read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty());
    drop(host_app);
    until("both ends are over", || tunnel.is_over() && host_tunnel.is_over());
}

#[test]
fn only_for_paired_viewers() {
    let server = Server::start(|t| t + "connects_per_address = 6000\nrings_per_address = 6000\n");
    let (viewer, stranger) = (Identity::generate(), Identity::generate());
    let h = host(&server.link, &[&viewer]);
    assert_eq!(call(&server.link, &stranger, &h.id.public(), &go()).err(), Some(NoCall::NotThere));
    let wrong = Link::parse(&format!("https://127.0.0.1:{}/#{}", server.link.port(), "A".repeat(26))).unwrap();
    assert_eq!(call(&wrong, &viewer, &h.id.public(), &go()).err(), Some(NoCall::Line(NoLine::Key)));
    // Paired while the host waits, and removed again.
    h.paired.lock().unwrap().push(stranger.public());
    h.agent.look();
    until("the new one gets through", || call(&server.link, &stranger, &h.id.public(), &go()).is_ok());
    h.paired.lock().unwrap().retain(|k| *k == viewer.public());
    h.agent.look();
    until("and no more", || call(&server.link, &stranger, &h.id.public(), &go()).err() == Some(NoCall::NotThere));
    *h.link.lock().unwrap() = None;
    h.agent.look();
    until("it is off", || h.agent.reach() == Reach::Off);
    assert_eq!(call(&server.link, &viewer, &h.id.public(), &go()).err(), Some(NoCall::NotThere));
}

/// Whether the call runs through the server or directly between the two.
#[test]
fn turning_it_off_or_changing_the_server_ends_every_call() {
    let (server, other) = (Server::start(|t| t), Server::start(|t| t));
    let viewer = Identity::generate();
    for (direct, then) in [(false, None), (true, None), (true, Some(other.link.clone()))] {
        if direct && !has_a_network() {
            continue;
        }
        let h = host(&server.link, &[&viewer]);
        let (app, tunnel) = call(&server.link, &viewer, &h.id.public(), &go()).unwrap();
        let (host_app, host_tunnel, _) = h.sessions.recv_timeout(SOON).unwrap();
        carry(&app, &host_app, 1000);
        until("the path", || !direct || host_tunnel.direct().is_some());
        *h.link.lock().unwrap() = then;
        h.agent.look();
        let since = Instant::now();
        until("both ends are over", || tunnel.is_over() && host_tunnel.is_over());
        assert!(since.elapsed() < Duration::from_secs(5), "{direct} {:?}", since.elapsed());
        assert_eq!((&host_app).read(&mut [0; 9]).unwrap_or(0), 0);
    }
}

/// A paired computer gone bad, which rings and rings, and keeps its connection to the server.
#[test]
fn one_viewer_leaves_places_for_the_others() {
    struct Deaf;
    impl OnCall for Deaf {
        fn answer(&self, _: &[u8]) {}
        fn data(&self, _: &[u8]) {}
        fn end(&self, _: Option<End>) {}
    }
    let server = Server::start(|t| t);
    let (bad, good) = (Identity::generate(), Identity::generate());
    let h = host(&server.link, &[&bad, &good]);
    let line = Line::open(&server.link, None).unwrap();
    assert_eq!(line.server, Some([127, 0, 0, 1].into()));
    let pair = Pair::viewer(&bad, &h.id.public()).unwrap();
    let at = pair.box_at(&server.link.origin());
    for _ in 0..11 {
        line.ring(&at, &pair.seal_ring(&at, &random16()), Arc::new(Deaf));
        thread::sleep(Duration::from_millis(50));
    }
    let (app, _tunnel) = call(&server.link, &good, &h.id.public(), &go()).unwrap();
    let theirs = h.sessions.iter().find(|s| s.2 == good.public()).unwrap();
    carry(&app, &theirs.0, 1000);
    line.close();
}

#[test]
fn a_server_that_only_introduces() {
    if !has_a_network() {
        return;
    }
    let server = Server::start(|t| t.replace("relay = true", "relay = false"));
    let viewer = Identity::generate();
    let h = host(&server.link, &[&viewer]);
    let (app, tunnel) = call(&server.link, &viewer, &h.id.public(), &go()).unwrap();
    let (host_app, ..) = h.sessions.recv_timeout(SOON).unwrap();
    carry(&app, &host_app, 3_000_000);
    assert!(tunnel.direct().is_some());
}

#[test]
fn the_server_comes_and_goes() {
    let mut server = Server::start(|t| t);
    let viewer = Identity::generate();
    let h = host(&server.link, &[&viewer]);
    server.stop();
    until("the host notices", || matches!(h.agent.reach(), Reach::Failed(NoLine::Network(_))));
    assert!(matches!(call(&server.link, &viewer, &h.id.public(), &go()), Err(NoCall::Line(NoLine::Network(_)))));
    let again = Server::start(|t| t);
    *h.link.lock().unwrap() = Some(again.link.clone());
    h.agent.look();
    until("the host waits at another", || h.agent.reach() == Reach::Ready);
    known_at(&again.link, &viewer, &h.id.public());
    assert!(call(&again.link, &viewer, &h.id.public(), &go()).is_ok());
}

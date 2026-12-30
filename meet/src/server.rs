//! The sockets around the hub: HTTPS or plain HTTP from a trusted proxy, one task per connection, and STUN.
use crate::config::Config;
use crate::hub::{outbox, Hub, Inbox, Out, MAX_MESSAGE};
use crate::limits::{network, owner, Answers, Buckets, NETWORK};
use crate::stun;
use futures_util::{SinkExt, StreamExt};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::WebSocketStream;

/// A line for the log. `println!` would end the program when nobody reads the log any more.
#[macro_export]
macro_rules! log {
    ($($a:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), $($a)*);
    }};
}

const HEAD: usize = 8 * 1024;
const HANDSHAKE: Duration = Duration::from_secs(10);
/// The apps say something every 25 s.
const SILENCE: Duration = Duration::from_secs(60);
const SLOW_WRITE: Duration = Duration::from_secs(30);
const REPORT: Duration = Duration::from_secs(600);
/// Connections of one address that haven't shown a key yet.
const STRANGERS_PER_ADDRESS: usize = 8;

struct Shared {
    config: Config,
    hub: Mutex<Hub>,
    doors: Mutex<Doors>,
    tls: Option<RwLock<Arc<ServerConfig>>>,
}

/// Everybody who is connected, from the first byte on.
struct Doors {
    /// Who hasn't shown a key yet, the oldest first. Dropping the sender ends the connection.
    strangers: BTreeMap<u64, (Option<IpAddr>, oneshot::Sender<()>)>,
    next: u64,
    /// Who has: all, by address, and by network.
    all: usize,
    open: HashMap<IpAddr, usize>,
    networks: HashMap<IpAddr, usize>,
    /// New ones.
    news: Buckets<IpAddr>,
    networks_news: Buckets<IpAddr>,
}

impl Doors {
    fn new(now: Instant, each: u32) -> Doors {
        Doors {
            strangers: BTreeMap::new(),
            next: 0,
            all: 0,
            open: HashMap::new(),
            networks: HashMap::new(),
            news: Buckets::new(now, each),
            networks_news: Buckets::new(now, each.saturating_mul(NETWORK as u32)),
        }
    }

    /// Lets the oldest of these strangers go if there are `most`. So a crowd that says nothing can't keep out
    /// somebody who shows a key within a moment.
    fn make_place(&mut self, most: usize, of: impl Fn(Option<IpAddr>) -> bool) {
        let mut these = self.strangers.iter().filter(|(_, s)| of(s.0)).map(|(n, _)| *n);
        let first = these.next();
        if let Some(first) = first.filter(|_| 1 + these.count() >= most) {
            self.strangers.remove(&first);
        }
    }

    /// Whether this address may open one more connection now.
    fn may_come(&mut self, ip: IpAddr) -> bool {
        self.take(Instant::now(), ip)
    }
    fn take(&mut self, now: Instant, ip: IpAddr) -> bool {
        // The network pays only for what the address itself may still do, so one address can't use up its
        // neighbours' share. A network without any left adds no more addresses to the list.
        self.networks_news.has(now, &network(ip)) && self.news.take(now, owner(ip)) && self.networks_news.take(now, network(ip))
    }
}

/// A connection's place among those that haven't shown a key; given back when it is dropped.
struct Stranger {
    shared: Arc<Shared>,
    number: u64,
}

impl Stranger {
    /// `ip` is None for a proxy's connection, until it says whose it is. The receiver ends when somebody
    /// else needs the place.
    fn enter(shared: &Arc<Shared>, ip: Option<IpAddr>) -> Option<(Stranger, oneshot::Receiver<()>)> {
        let mut d = shared.doors.lock().unwrap();
        if let Some(ip) = ip {
            if !d.may_come(ip) {
                return None;
            }
            d.make_place(STRANGERS_PER_ADDRESS, |s| s.is_some_and(|s| owner(s) == owner(ip)));
            d.make_place(STRANGERS_PER_ADDRESS * NETWORK, |s| s.is_some_and(|s| network(s) == network(ip)));
        }
        d.make_place(shared.config.limits.strangers, |_| true);
        let (tx, gone) = oneshot::channel();
        d.next += 1;
        let number = d.next;
        d.strangers.insert(number, (ip, tx));
        Some((Stranger { shared: shared.clone(), number }, gone))
    }
}

impl Drop for Stranger {
    fn drop(&mut self) {
        self.shared.doors.lock().unwrap().strangers.remove(&self.number);
    }
}

/// The place of a connection that has shown a key.
struct Place {
    shared: Arc<Shared>,
    of: IpAddr,
}

impl Place {
    fn enter(shared: &Arc<Shared>, ip: IpAddr) -> Option<Place> {
        let limits = &shared.config.limits;
        let mut d = shared.doors.lock().unwrap();
        let most = limits.connections_per_address;
        let full = |of: &HashMap<IpAddr, usize>, ip, most| of.get(&ip).is_some_and(|n| *n >= most);
        if d.all >= limits.connections || full(&d.open, owner(ip), most) || full(&d.networks, network(ip), most * NETWORK) {
            return None;
        }
        d.all += 1;
        *d.open.entry(owner(ip)).or_default() += 1;
        *d.networks.entry(network(ip)).or_default() += 1;
        Some(Place { shared: shared.clone(), of: ip })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut d = self.shared.doors.lock().unwrap();
        d.all -= 1;
        let less = |of: &mut HashMap<IpAddr, usize>, ip| {
            if let Some(n) = of.get_mut(&ip) {
                *n -= 1;
                if *n == 0 {
                    of.remove(&ip);
                }
            }
        };
        less(&mut d.open, owner(self.of));
        less(&mut d.networks, network(self.of));
    }
}

/// A server that listens. It runs while this lives.
pub struct Server {
    pub addresses: Vec<SocketAddr>,
    pub stun: Vec<SocketAddr>,
    tasks: JoinSet<()>,
}

/// Opens the sockets and starts serving. Needs a tokio runtime.
pub async fn start(mut config: Config) -> Result<Server, String> {
    let tls = match (&config.certificate, &config.private_key) {
        (Some(c), Some(k)) => Some(RwLock::new(load_tls(c, k)?)),
        _ => None,
    };
    // Bind everything before accepting anyone. A later bind can fail, and Welcome needs
    // the actual UDP port when the system picks one.
    let mut s = Server { addresses: Vec::new(), stun: Vec::new(), tasks: JoinSet::new() };
    let mut listeners = Vec::new();
    let mut sockets = Vec::new();
    let cannot = |a: &SocketAddr, e: io::Error| format!("can't listen on {a}: {e}");
    for a in &config.listen {
        let l = TcpListener::bind(a).await.map_err(|e| cannot(a, e))?;
        s.addresses.push(l.local_addr().map_err(|e| cannot(a, e))?);
        listeners.push(l);
    }
    for a in config.stun_listen.iter_mut().flatten() {
        let u = UdpSocket::bind(*a).await.map_err(|e| cannot(a, e))?;
        *a = u.local_addr().map_err(|e| cannot(a, e))?;
        s.stun.push(*a);
        sockets.push(u);
    }
    let now = Instant::now();
    let hub = Hub::new(now, config.limits.clone(), config.relay, config.stun_servers(), config.keys.len());
    let doors = Doors::new(now, config.limits.connects_per_address);
    let shared = Arc::new(Shared { hub: Mutex::new(hub), doors: Mutex::new(doors), tls, config });
    for listener in listeners {
        s.tasks.spawn(accept(listener, shared.clone()));
    }
    for socket in sockets {
        s.tasks.spawn(answer_stun(socket));
    }
    s.tasks.spawn(look_after(shared));
    Ok(s)
}

async fn accept(listener: TcpListener, shared: Arc<Shared>) {
    // Dropping the listener task also stops its handshakes and established connections.
    let mut clients = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            _ = clients.join_next(), if !clients.is_empty() => continue,
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, peer)) = accepted else {
            // Out of file handles, most likely.
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        let peer = peer.ip().to_canonical();
        let proxy = shared.config.is_proxy(peer);
        // Without TLS the key and everything else would be readable on the way.
        if shared.tls.is_none() && !proxy && !peer.is_loopback() {
            continue;
        }
        let Some((stranger, gone)) = Stranger::enter(&shared, (!proxy).then_some(peer)) else { continue };
        let shared = shared.clone();
        clients.spawn(async move {
            let _ = stream.set_nodelay(true);
            let _ = connection(stream, peer, proxy, (stranger, gone), &shared).await;
        });
    }
}

async fn connection(stream: TcpStream, peer: IpAddr, proxy: bool, stranger: (Stranger, oneshot::Receiver<()>), shared: &Arc<Shared>) -> io::Result<()> {
    let tls = shared.tls.as_ref().filter(|_| !proxy).map(|t| t.read().unwrap().clone());
    let Some(c) = tls else { return http(async { Ok(stream) }, peer, proxy, stranger, shared).await };
    http(async { timeout(HANDSHAKE, TlsAcceptor::from(c).accept(stream)).await? }, peer, proxy, stranger, shared).await
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

/// Somebody with a key, who has got the answer to the upgrade.
struct Guest<S> {
    stream: S,
    /// What came right behind the request.
    rest: Vec<u8>,
    ip: IpAddr,
    key: usize,
    place: Place,
}

/// One connection, from its first byte to its end.
async fn http<S: Stream>(
    stream: impl Future<Output = io::Result<S>>,
    peer: IpAddr,
    proxy: bool,
    (stranger, gone): (Stranger, oneshot::Receiver<()>),
    shared: &Arc<Shared>,
) -> io::Result<()> {
    let guest = tokio::select! {
        g = async { greet(stream.await?, peer, proxy, shared).await } => g?,
        _ = gone => return Ok(()),
    };
    drop(stranger);
    let Some(Guest { stream, rest, ip, key, place }) = guest else { return Ok(()) };
    let limits = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE)).read_buffer_size(16 * 1024);
    let ws = WebSocketStream::from_partially_read(stream, rest, Role::Server, Some(limits)).await;
    let (out, inbox) = outbox();
    let id = shared.hub.lock().unwrap().join(Instant::now(), ip, key, out);
    meet(ws, id, inbox, shared).await;
    shared.hub.lock().unwrap().leave(id);
    drop(place);
    Ok(())
}

/// One request. Anything but the upgrade with a key is answered and closed: None.
async fn greet<S: Stream>(mut s: S, peer: IpAddr, proxy: bool, shared: &Arc<Shared>) -> io::Result<Option<Guest<S>>> {
    let mut buf = Vec::with_capacity(1024);
    let (request, body) = timeout(HANDSHAKE, async {
        loop {
            if s.read_buf(&mut buf).await? == 0 || buf.len() > HEAD {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            if let Some(r) = parse(&buf)? {
                return Ok(r);
            }
        }
    })
    .await??;
    let ip = if proxy { request.forwarded.unwrap_or(peer) } else { peer };
    if proxy && !shared.doors.lock().unwrap().may_come(ip) {
        return refuse(s, "429 Too Many Requests", "").await;
    }
    if request.method != "GET" || request.path != "/v1/meet" {
        return if request.method == "GET" && request.path == "/" {
            refuse(s, "200 OK", "This is a meeting point for Glide, a remote desktop for your own computers.\nThere is nothing to see here: paste its link into Glide's settings.\n").await
        } else {
            refuse(s, "404 Not Found", "").await
        };
    }
    let Some(key) = which_key(&shared.config.keys, request.key.as_deref()) else {
        return refuse(s, "401 Unauthorized", "").await;
    };
    let Some(accept) = request.websocket.map(|k| derive_accept_key(k.as_bytes())) else {
        return refuse(s, "426 Upgrade Required", "").await;
    };
    let Some(place) = Place::enter(shared, ip) else {
        return refuse(s, "429 Too Many Requests", "").await;
    };
    let head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
    timeout(HANDSHAKE, async {
        s.write_all(head.as_bytes()).await?;
        s.flush().await
    })
    .await??;
    Ok(Some(Guest { stream: s, rest: buf.split_off(body), ip, key, place }))
}

async fn refuse<S: Stream, T>(mut s: S, status: &str, text: &str) -> io::Result<Option<T>> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    timeout(HANDSHAKE, async {
        s.write_all(head.as_bytes()).await?;
        s.shutdown().await
    })
    .await??;
    Ok(None)
}

#[derive(Debug, Default, PartialEq)]
struct Request {
    method: String,
    path: String,
    key: Option<String>,
    /// `Sec-WebSocket-Key`, if all of an upgrade is there.
    websocket: Option<String>,
    forwarded: Option<IpAddr>,
}

/// The request and where it ends, once all of its head is there.
fn parse(buf: &[u8]) -> io::Result<Option<(Request, usize)>> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut r = httparse::Request::new(&mut headers);
    let httparse::Status::Complete(end) = r.parse(buf).map_err(|_| bad())? else { return Ok(None) };
    let all = |name: &str| r.headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name)).filter_map(|h| std::str::from_utf8(h.value).ok()).collect::<Vec<_>>();
    let has = |name: &str, word: &str| all(name).iter().flat_map(|v| v.split(',')).any(|v| v.trim().eq_ignore_ascii_case(word));
    let upgrade = has("connection", "upgrade") && has("upgrade", "websocket") && has("sec-websocket-version", "13");
    let request = Request {
        method: r.method.ok_or_else(bad)?.to_string(),
        path: r.path.ok_or_else(bad)?.to_string(),
        key: match all("authorization")[..] {
            [one] => one.split_once(' ').filter(|(s, _)| s.eq_ignore_ascii_case("bearer")).map(|(_, k)| k.trim().to_string()),
            _ => None,
        },
        websocket: all("sec-websocket-key").first().filter(|_| upgrade).map(|k| k.trim().to_string()),
        // The last one is what the trusted proxy saw; those before it can be made up.
        forwarded: all("x-forwarded-for").last().and_then(|v| v.rsplit(',').next()?.trim().parse::<IpAddr>().ok()).map(|ip| ip.to_canonical()),
    };
    Ok(Some((request, end)))
}

/// Which of the keys it is. Takes as long for a nearly right one as for a wrong one.
fn which_key(keys: &[String], shown: Option<&str>) -> Option<usize> {
    let shown = shown?.as_bytes();
    let same: Vec<bool> = keys.iter().map(|k| k.as_bytes().ct_eq(shown).into()).collect();
    same.iter().position(|s| *s)
}

async fn meet<S: Stream>(ws: WebSocketStream<S>, id: u64, mut inbox: Inbox, shared: &Arc<Shared>) {
    let (mut out, mut from) = ws.split();
    let (pong, mut pongs) = tokio::sync::mpsc::channel::<()>(4);
    let write = async {
        loop {
            // Waiting for something to send may take as long as it likes, sending may not.
            let first = tokio::select! {
                Some(m) = inbox.next() => Message::binary(m),
                Some(()) = pongs.recv() => Message::text("pong"),
                else => return,
            };
            let send = async {
                out.feed(first).await?;
                while let Some(m) = inbox.more() {
                    out.feed(Message::binary(m)).await?;
                }
                out.flush().await
            };
            if !matches!(timeout(SLOW_WRITE, send).await, Ok(Ok(()))) {
                return;
            }
        }
    };
    let read = async {
        loop {
            let m = match timeout(SILENCE, from.next()).await {
                Ok(Some(Ok(m))) => m,
                Ok(Some(Err(WsError::Capacity(_) | WsError::Protocol(_) | WsError::Utf8(_)))) => return Some(Out::Malformed),
                _ => return None,
            };
            let done = match m {
                Message::Binary(b) => shared.hub.lock().unwrap().message(Instant::now(), id, &b),
                Message::Text(t) if t.as_str() == "ping" => {
                    let _ = pong.try_send(());
                    Ok(())
                }
                Message::Ping(_) | Message::Pong(_) => Ok(()),
                Message::Close(_) => return None,
                _ => Err(Out::Malformed),
            };
            if let Err(why) = done {
                return Some(why);
            }
        }
    };
    let why = tokio::select! {
        () = write => None,
        why = read => why,
    };
    if let Some(why) = why {
        let (code, reason) = match why {
            Out::Malformed => (CloseCode::Protocol, "malformed"),
            Out::TooMany => (CloseCode::Policy, "too many rings"),
        };
        let why = CloseFrame { code, reason: reason.into() };
        let _ = timeout(Duration::from_secs(5), out.send(Message::Close(Some(why)))).await;
    }
}

async fn answer_stun(socket: UdpSocket) {
    let mut buf = [0u8; 600];
    let mut rate = Answers::new(Instant::now());
    loop {
        // An error here is an answer that couldn't be delivered; the next question is fine.
        let Ok((n, from)) = socket.recv_from(&mut buf).await else {
            tokio::time::sleep(Duration::from_millis(1)).await;
            continue;
        };
        if let Some(a) = stun::answer(&buf[..n], from).filter(|_| rate.take(Instant::now(), from.ip())) {
            let _ = socket.send_to(&a, from).await;
        }
    }
}

/// Ends old calls, reports counts, and notices a renewed certificate.
async fn look_after(shared: Arc<Shared>) {
    let mut every = tokio::time::interval(Duration::from_secs(5));
    let (mut reported, mut written) = (Instant::now(), changed(&shared.config));
    loop {
        every.tick().await;
        let now = Instant::now();
        shared.hub.lock().unwrap().tick(now);
        if now >= reported + REPORT {
            let c = shared.hub.lock().unwrap().counts();
            log!("{} connections, {} calls; in the last 10 minutes {} rings, {} MB carried", c.connections, c.calls, c.rings, c.bytes / 1_000_000);
            reported = now;
        }
        if let (Some(tls), Some(cert), Some(key)) = (&shared.tls, &shared.config.certificate, &shared.config.private_key) {
            let seen = changed(&shared.config);
            if seen != written {
                match load_tls(cert, key) {
                    Ok(c) => {
                        *tls.write().unwrap() = c;
                        written = seen;
                        log!("using the renewed certificate");
                    }
                    // Half written, perhaps: the old one stays, and this looks again.
                    Err(e) => log!("can't use the renewed certificate yet: {e}"),
                }
            }
        }
    }
}

fn changed(c: &Config) -> [Option<SystemTime>; 2] {
    [&c.certificate, &c.private_key].map(|p| std::fs::metadata(p.as_ref()?).ok()?.modified().ok())
}

fn load_tls(cert: &Path, key: &Path) -> Result<Arc<ServerConfig>, String> {
    use rustls_pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    let at = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    let chain: Vec<_> = CertificateDer::pem_file_iter(cert).map_err(|e| at(cert, &e))?.collect::<Result<_, _>>().map_err(|e| at(cert, &e))?;
    let key_der = PrivateKeyDer::from_pem_file(key).map_err(|e| at(key, &e))?;
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(chain, key_der)
        .map_err(|e| at(cert, &e))?;
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        let full = "GET /v1/meet HTTP/1.1\r\nHost: x\r\nConnection: keep-alive, Upgrade\r\nUpgrade: WebSocket\r\nSec-WebSocket-Version: 13\r\n\
                    Sec-WebSocket-Key: abc\r\nAuthorization: Bearer KEY\r\nX-Forwarded-For: 9.9.9.9, 1.2.3.4\r\n\r\nrest";
        let (r, end) = parse(full.as_bytes()).unwrap().unwrap();
        assert_eq!(&full[end..], "rest");
        assert_eq!((r.key.as_deref(), r.websocket.as_deref(), r.forwarded), (Some("KEY"), Some("abc"), Some([1, 2, 3, 4].into())));
        assert!((0..full.len() - 4).all(|n| parse(&full.as_bytes()[..n]).unwrap().is_none()));
        for (from, to) in [("Upgrade: WebSocket", "Upgrade: h2c"), ("Version: 13", "Version: 8"), ("keep-alive, Upgrade", "keep-alive")] {
            assert_eq!(parse(full.replace(from, to).as_bytes()).unwrap().unwrap().0.websocket, None, "{to}");
        }
        let twice = full.replace("Host: x", "Authorization: Bearer OTHER");
        assert_eq!(parse(twice.as_bytes()).unwrap().unwrap().0.key, None);
        assert!(parse(b"\x16\x03\x01\x02\x00").is_err());
    }

    /// Everybody can send this, before any key.
    #[test]
    fn fuzz_requests() {
        let full = b"GET /v1/meet HTTP/1.1\r\nHost: x\r\nConnection: keep-alive, Upgrade\r\nUpgrade: WebSocket\r\nSec-WebSocket-Version: 13\r\n\
                     Sec-WebSocket-Key: abc\r\nAuthorization: Bearer KEY\r\nX-Forwarded-For: 9.9.9.9, ::ffff:1.2.3.4\r\n\r\nrest";
        let mut rng = crate::fuzz::Rng::new(1);
        for _ in 0..crate::fuzz::rounds() {
            let b = rng.mutate(full);
            crate::fuzz::guard(&b, || {
                if let Ok(Some((r, end))) = parse(&b) {
                    assert!(end <= b.len());
                    let _ = which_key(&["KEY".to_string()], r.key.as_deref());
                    let _ = r.websocket.map(|k| derive_accept_key(k.as_bytes()));
                }
            });
        }
    }

    #[test]
    fn keys() {
        let keys = ["AB".to_string(), "CD".to_string()];
        assert_eq!(["CD", "AB", "cd", "", "ABC"].map(|k| which_key(&keys, Some(k))), [Some(1), Some(0), None, None, None]);
        assert_eq!(which_key(&keys, None), None);
    }

    #[test]
    fn neighbours_share_a_network() {
        let t = Instant::now();
        let ip = |net: u16, sub: u16| IpAddr::from([0x2001, 0xdb8, net, sub, 0, 0, 0, 1]);
        let mut d = Doors::new(t, 60);
        assert_eq!((0..10_000).filter(|_| d.take(t, ip(1, 0))).count(), 60);
        assert_eq!((0..10_000).filter(|_| d.take(t, ip(1, 1))).count(), 60, "a neighbour has its whole share");
        // A whole network gets four shares, and takes only so much memory.
        assert_eq!((2..=u16::MAX).filter(|n| d.take(t, ip(1, *n))).count(), 120);
        assert_eq!(d.news.len(), 122);
        assert!(!d.take(t, ip(1, 1)) && d.take(t, ip(2, 1)));
        assert!(d.take(t + Duration::from_secs(1), ip(1, 1)));
    }
}

//! The sockets around the hub: HTTPS or plain HTTP from a trusted proxy, one task per connection, and STUN.
use crate::config::Config;
use crate::hub::{outbox, Hub, Inbox, MAX_MESSAGE};
use crate::limits::{owner, Bucket, Buckets};
use crate::stun;
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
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
/// Address questions answered per second, all together.
const STUN_RATE: f64 = 2000.0;

struct Shared {
    config: Config,
    hub: Mutex<Hub>,
    doors: Mutex<Doors>,
    tls: Option<RwLock<Arc<ServerConfig>>>,
}

/// Connections by address, from the first byte on.
struct Doors {
    open: HashMap<IpAddr, usize>,
    all: usize,
    news: Buckets<IpAddr>,
}

/// A connection's place; given back when it is dropped.
struct Place {
    shared: Arc<Shared>,
    of: Option<IpAddr>,
}

impl Place {
    /// A place among all connections.
    fn enter(shared: &Arc<Shared>) -> Option<Place> {
        let mut d = shared.doors.lock().unwrap();
        if d.all >= shared.config.limits.connections {
            return None;
        }
        d.all += 1;
        Some(Place { shared: shared.clone(), of: None })
    }
    /// And one for its address.
    fn from(&mut self, ip: IpAddr) -> bool {
        let (ip, limits) = (owner(ip), &self.shared.config.limits);
        let mut d = self.shared.doors.lock().unwrap();
        if d.open.get(&ip).is_some_and(|n| *n >= limits.connections_per_address) || !d.news.take(Instant::now(), ip) {
            return false;
        }
        *d.open.entry(ip).or_default() += 1;
        self.of = Some(ip);
        true
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut d = self.shared.doors.lock().unwrap();
        d.all -= 1;
        if let Some(ip) = self.of {
            if let Some(n) = d.open.get_mut(&ip) {
                *n -= 1;
                if *n == 0 {
                    d.open.remove(&ip);
                }
            }
        }
    }
}

/// A server that listens. It runs while this lives.
pub struct Server {
    pub addresses: Vec<SocketAddr>,
    pub stun: Vec<SocketAddr>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}

/// Opens the sockets and starts serving. Needs a tokio runtime.
pub async fn start(config: Config) -> Result<Server, String> {
    let now = Instant::now();
    let tls = match (&config.certificate, &config.private_key) {
        (Some(c), Some(k)) => Some(RwLock::new(load_tls(c, k)?)),
        _ => None,
    };
    let hub = Hub::new(now, config.limits.clone(), config.relay, config.stun_servers(), config.keys.len());
    let doors = Doors { open: HashMap::new(), all: 0, news: Buckets::new(now, config.limits.connects_per_address) };
    let shared = Arc::new(Shared { hub: Mutex::new(hub), doors: Mutex::new(doors), tls, config });
    let mut s = Server { addresses: Vec::new(), stun: Vec::new(), tasks: Vec::new() };
    let cannot = |a: &SocketAddr, e: io::Error| format!("can't listen on {a}: {e}");
    for a in &shared.config.listen {
        let l = TcpListener::bind(a).await.map_err(|e| cannot(a, e))?;
        s.addresses.push(l.local_addr().map_err(|e| cannot(a, e))?);
        s.tasks.push(tokio::spawn(accept(l, shared.clone())));
    }
    for a in shared.config.stun_listen.iter().flatten() {
        let u = UdpSocket::bind(a).await.map_err(|e| cannot(a, e))?;
        s.stun.push(u.local_addr().map_err(|e| cannot(a, e))?);
        s.tasks.push(tokio::spawn(answer_stun(u)));
    }
    s.tasks.push(tokio::spawn(look_after(shared)));
    Ok(s)
}

async fn accept(listener: TcpListener, shared: Arc<Shared>) {
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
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
        let Some(mut place) = Place::enter(&shared) else { continue };
        if !proxy && !place.from(peer) {
            continue;
        }
        let shared = shared.clone();
        tokio::spawn(async move {
            let _ = stream.set_nodelay(true);
            let _ = connection(stream, peer, proxy, place, &shared).await;
        });
    }
}

async fn connection(stream: TcpStream, peer: IpAddr, proxy: bool, place: Place, shared: &Arc<Shared>) -> io::Result<()> {
    let tls = shared.tls.as_ref().filter(|_| !proxy).map(|t| t.read().unwrap().clone());
    match tls {
        Some(c) => {
            let s = timeout(HANDSHAKE, TlsAcceptor::from(c).accept(stream)).await??;
            http(s, peer, proxy, place, shared).await
        }
        None => http(stream, peer, proxy, place, shared).await,
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

/// One request. Anything but the upgrade is answered and closed.
async fn http<S: Stream>(mut s: S, peer: IpAddr, proxy: bool, mut place: Place, shared: &Arc<Shared>) -> io::Result<()> {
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
    if proxy && !place.from(ip) {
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
    let head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
    s.write_all(head.as_bytes()).await?;
    s.flush().await?;
    let limits = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE)).read_buffer_size(16 * 1024);
    let ws = WebSocketStream::from_partially_read(s, buf.split_off(body), Role::Server, Some(limits)).await;
    let (out, inbox) = outbox();
    let id = shared.hub.lock().unwrap().join(Instant::now(), ip, key, out);
    meet(ws, id, inbox, shared).await;
    shared.hub.lock().unwrap().leave(id);
    drop(place);
    Ok(())
}

async fn refuse<S: Stream>(mut s: S, status: &str, text: &str) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    timeout(HANDSHAKE, async {
        s.write_all(head.as_bytes()).await?;
        s.shutdown().await
    })
    .await?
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
                Ok(Some(Err(WsError::Capacity(_) | WsError::Protocol(_) | WsError::Utf8(_)))) => return true,
                _ => return false,
            };
            let ok = match m {
                Message::Binary(b) => shared.hub.lock().unwrap().message(Instant::now(), id, &b).is_ok(),
                Message::Text(t) if t.as_str() == "ping" => {
                    let _ = pong.try_send(());
                    true
                }
                Message::Ping(_) | Message::Pong(_) => true,
                Message::Close(_) => return false,
                _ => false,
            };
            if !ok {
                return true;
            }
        }
    };
    let malformed = tokio::select! {
        () = write => false,
        m = read => m,
    };
    if malformed {
        let why = CloseFrame { code: CloseCode::Protocol, reason: "malformed".into() };
        let _ = timeout(Duration::from_secs(5), out.send(Message::Close(Some(why)))).await;
    }
}

async fn answer_stun(socket: UdpSocket) {
    let mut buf = [0u8; 600];
    let mut rate = Bucket::new(Instant::now(), STUN_RATE, STUN_RATE);
    loop {
        // An error here is an answer that couldn't be delivered; the next question is fine.
        let Ok((n, from)) = socket.recv_from(&mut buf).await else {
            tokio::time::sleep(Duration::from_millis(1)).await;
            continue;
        };
        if let Some(a) = stun::answer(&buf[..n], from).filter(|_| rate.take(Instant::now(), 1.0)) {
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

    #[test]
    fn keys() {
        let keys = ["AB".to_string(), "CD".to_string()];
        assert_eq!(["CD", "AB", "cd", "", "ABC"].map(|k| which_key(&keys, Some(k))), [Some(1), Some(0), None, None, None]);
        assert_eq!(which_key(&keys, None), None);
    }
}

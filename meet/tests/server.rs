//! The real server on this computer's loopback, with a WebSocket client that isn't Glide's.
use futures_util::{SinkExt, StreamExt};
use glide_meet::config::{template, Config, Https};
use glide_meet::server::{start, Server};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;
use tokio_rustls::rustls;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{client_async, WebSocketStream};

type Ws = WebSocketStream<TcpStream>;

fn config(change: impl Fn(&str) -> String) -> Config {
    let t = template("https://meet.example.org", Https::Proxy).replace("127.0.0.1:8080", "127.0.0.1:0").replace("[::]:3478", "127.0.0.1:0");
    Config::parse(&change(&t)).unwrap()
}

async fn server(change: impl Fn(&str) -> String) -> (Server, SocketAddr, String) {
    let c = config(change);
    let key = c.keys[0].clone();
    let s = start(c).await.unwrap();
    let a = s.addresses[0];
    (s, a, key)
}

async fn connect(to: SocketAddr, key: &str, from: &str) -> Result<Ws, u16> {
    let mut r = format!("ws://{to}/v1/meet").into_client_request().unwrap();
    r.headers_mut().insert("Authorization", format!("Bearer {key}").parse().unwrap());
    r.headers_mut().insert("X-Forwarded-For", from.parse().unwrap());
    match client_async(r, TcpStream::connect(to).await.unwrap()).await {
        Ok((ws, _)) => Ok(ws),
        Err(Error::Http(r)) => Err(r.status().as_u16()),
        Err(e) => panic!("{e}"),
    }
}

async fn next(ws: &mut Ws) -> Option<Message> {
    timeout(Duration::from_secs(5), ws.next()).await.expect("an answer").and_then(Result::ok)
}
async fn bytes(ws: &mut Ws) -> Vec<u8> {
    next(ws).await.unwrap().into_data().to_vec()
}
async fn say(ws: &mut Ws, parts: &[&[u8]]) {
    ws.send(Message::binary(parts.concat())).await.unwrap();
}

/// A plain request; the whole answer.
async fn ask(to: SocketAddr, request: &str) -> String {
    let mut s = TcpStream::connect(to).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut out = String::new();
    timeout(Duration::from_secs(5), s.read_to_string(&mut out)).await.unwrap().unwrap();
    out
}

#[tokio::test]
async fn strangers_learn_nothing() {
    let (_s, to, key) = server(str::to_string).await;
    assert!(ask(to, "GET / HTTP/1.1\r\n\r\n").await.starts_with("HTTP/1.1 200 "));
    for path in ["/v1", "/v1/meet/", "/v1/meet?x", "/list", "/config.toml"] {
        assert!(ask(to, &format!("GET {path} HTTP/1.1\r\nAuthorization: Bearer {key}\r\n\r\n")).await.starts_with("HTTP/1.1 404 "), "{path}");
    }
    let bare = ask(to, "GET /v1/meet HTTP/1.1\r\n\r\n").await;
    assert!(bare.starts_with("HTTP/1.1 401 "));
    let wrong = "A".repeat(26);
    for r in [format!("Authorization: Bearer {wrong}"), format!("Authorization: Basic {key}"), format!("Authorization: Bearer {}", key.to_lowercase())] {
        assert_eq!(ask(to, &format!("GET /v1/meet HTTP/1.1\r\n{r}\r\n\r\n")).await, bare, "{r}");
    }
    assert_eq!(connect(to, &wrong, "9.9.9.9").await.err(), Some(401));
    assert!(ask(to, &format!("GET /v1/meet HTTP/1.1\r\nAuthorization: Bearer {key}\r\n\r\n")).await.starts_with("HTTP/1.1 426 "));
    assert_eq!(ask(to, "nonsense\r\n\r\n").await, "");
}

#[tokio::test]
async fn a_call_between_two_computers() {
    let (s, to, key) = server(str::to_string).await;
    let (mut h, mut v) = (connect(to, &key, "1.1.1.1").await.unwrap(), connect(to, &key, "2.2.2.2").await.unwrap());
    let hello = bytes(&mut h).await;
    assert_eq!((&hello[..7], hello[7]), (&[0x10, 1, 1, 0x20, 0x4e, 0, 0][..], 1), "relays, 20,000 kbit/s, one STUN server");
    let stun = format!("meet.example.org:{}", s.stun[0].port());
    assert_eq!(&hello[8..10], &(stun.len() as u16).to_le_bytes());
    assert_eq!(&hello[10..], stun.as_bytes());
    assert_eq!(bytes(&mut v).await, hello);
    h.send(Message::text("ping")).await.unwrap();
    assert_eq!(next(&mut h).await, Some(Message::text("pong")));
    say(&mut h, &[&[1, 1], &[7; 32]]).await;
    h.send(Message::text("ping")).await.unwrap();
    next(&mut h).await;
    say(&mut v, &[&[2, 1, 0, 0, 0], &[7; 32], b"ring"]).await;
    let ring = bytes(&mut h).await;
    assert_eq!(&ring[5..], [&[7; 32][..], b"ring"].concat());
    say(&mut h, &[&[3], &ring[1..5], b"yes"]).await;
    assert_eq!(bytes(&mut v).await, [&[3, 1, 0, 0, 0][..], b"yes"].concat());
    for i in 0..50 {
        say(&mut v, &[&[4, 1, 0, 0, 0, 1, 0, i]]).await;
        assert_eq!(bytes(&mut h).await, [&[4][..], &ring[1..5], &[1, 0, i]].concat());
    }
    v.close(None).await.unwrap();
    assert_eq!(bytes(&mut h).await, [&[5][..], &ring[1..5], &[3]].concat());
}

#[tokio::test]
async fn a_failed_stun_bind_releases_the_tcp_listener_immediately() {
    let mut c = config(str::to_string);
    let busy = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp = busy.local_addr().unwrap();
    c.stun_listen = Some(vec![udp]);
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    c.listen = vec![tcp];
    let err = start(c).await.err().expect("UDP port already taken");
    assert!(err.contains(&udp.to_string()), "{err}");
    // No yield to let a detached task finish before retrying.
    TcpListener::bind(tcp).await.unwrap();
}

#[tokio::test]
async fn dropping_the_server_closes_pending_and_active_connections() {
    let (server, to, key) = server(str::to_string).await;
    let mut pending = TcpStream::connect(to).await.unwrap();
    let mut active = connect(to, &key, "192.0.2.1").await.unwrap();
    assert_eq!(bytes(&mut active).await[0], 0x10);
    drop(server);
    let read = timeout(Duration::from_secs(5), pending.read(&mut [0])).await.expect("handshake stopped");
    assert!(matches!(read, Ok(0) | Err(_)));
    assert!(next(&mut active).await.is_none());
}

#[tokio::test]
async fn nonsense_ends_the_connection() {
    let (_s, to, key) = server(str::to_string).await;
    for m in [Message::binary(vec![9, 9, 9, 9, 9]), Message::text("hello"), Message::binary(vec![4; 16 * 1024 + 1])] {
        let mut ws = connect(to, &key, "1.1.1.1").await.unwrap();
        bytes(&mut ws).await;
        ws.send(m).await.unwrap();
        match next(&mut ws).await {
            Some(Message::Close(Some(c))) => assert_eq!(u16::from(c.code), 1002),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn one_address_gets_only_so_many() {
    let (_s, to, key) = server(|t| t.to_string() + "connections_per_address = 2\nconnects_per_address = 5\nconnections = 4\n").await;
    let a = connect(to, &key, "1.1.1.1").await.unwrap();
    let _b = connect(to, &key, "6.6.6.6, 1.1.1.1").await.unwrap();
    assert_eq!(connect(to, &key, "1.1.1.1").await.err(), Some(429));
    let _c = connect(to, &key, "3.3.3.3").await.unwrap();
    drop(a);
    tokio::time::sleep(Duration::from_millis(300)).await;
    for _ in 0..2 {
        drop(connect(to, &key, "1.1.1.1").await.unwrap());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(connect(to, &key, "1.1.1.1").await.err(), Some(429), "too many in a minute");
}

/// Connects from another address of this computer, and says nothing.
async fn silent(to: SocketAddr, from: [u8; 4]) -> TcpStream {
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.bind((from, 0).into()).unwrap();
    s.connect(to).await.unwrap()
}
/// Whether the server has closed it.
async fn is_closed(s: &mut TcpStream) -> bool {
    !matches!(timeout(Duration::from_millis(300), s.read(&mut [0; 9])).await, Err(_) | Ok(Ok(1..)))
}

/// Only systems where all of 127.0.0.0/8 is this computer can play several strangers.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_silent_crowd_keeps_nobody_out() {
    let (_s, to, key) = server(|t| t.to_string() + "strangers = 20\nconnections = 3\n").await;
    let mut crowd = Vec::new();
    for i in 0..60u8 {
        crowd.push(silent(to, [127, 0, 1, i / 6]).await);
    }
    let guest = connect(to, &key, "1.1.1.1").await.unwrap();
    assert!(is_closed(&mut crowd[0]).await && is_closed(&mut crowd[39]).await, "the oldest go first");
    assert!(!is_closed(&mut crowd[59]).await, "nobody needs its place");
    // One address can't push the others out.
    let mut first = silent(to, [127, 0, 2, 1]).await;
    let mut many = Vec::new();
    for _ in 0..30 {
        many.push(silent(to, [127, 0, 2, 2]).await);
    }
    assert!(is_closed(&mut many[0]).await && !is_closed(&mut many[29]).await && !is_closed(&mut first).await);
    // Those with a key have places of their own, and keep them.
    let _more = (connect(to, &key, "2.2.2.2").await.unwrap(), connect(to, &key, "3.3.3.3").await.unwrap());
    assert_eq!(connect(to, &key, "4.4.4.4").await.err(), Some(429));
    drop(guest);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(connect(to, &key, "4.4.4.4").await.is_ok());
}

#[tokio::test]
async fn one_ipv6_network_gets_only_so_many() {
    let (_s, to, key) = server(|t| t.to_string() + "connections_per_address = 2\n").await;
    let mut open = Vec::new();
    for i in 0..8 {
        open.push(connect(to, &key, &format!("2001:db8:1:{i}::1")).await.unwrap());
    }
    assert_eq!(connect(to, &key, "2001:db8:1:99::1").await.err(), Some(429));
    assert!(connect(to, &key, "2001:db8:2::1").await.is_ok());
}

#[tokio::test]
async fn one_that_keeps_trying_leaves_its_neighbours_their_share() {
    let (_s, to, key) = server(|t| t.to_string() + "connects_per_address = 3\n").await;
    for i in 0..40 {
        let refused = if i < 3 { 401 } else { 429 };
        assert_eq!(connect(to, "wrong", "2001:db8:1:1::1").await.err(), Some(refused), "{i}");
    }
    assert!(connect(to, &key, "2001:db8:1:2::1").await.is_ok());
}

#[tokio::test]
async fn ringing_on_and_on_ends_the_connection() {
    let (_s, to, key) = server(str::to_string).await;
    let mut ws = connect(to, &key, "1.1.1.1").await.unwrap();
    bytes(&mut ws).await;
    for i in 0..100u8 {
        let _ = ws.send(Message::binary([&[2, i, 0, 0, 0][..], &[7; 32], b"ring"].concat())).await;
    }
    let close = loop {
        match next(&mut ws).await.unwrap() {
            Message::Close(Some(c)) => break c,
            m => assert_eq!(m.into_data()[0], 5),
        }
    };
    assert_eq!(u16::from(close.code), 1008);
}

#[tokio::test]
async fn stun() {
    let (s, _, _) = server(str::to_string).await;
    let u = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut q = vec![0, 1, 0, 28, 0x21, 0x12, 0xa4, 0x42];
    q.extend([5; 12]);
    q.extend([0x80, 0x22, 0, 24]);
    q.extend([0; 24]);
    u.send_to(&q, s.stun[0]).await.unwrap();
    let mut buf = [0; 100];
    let n = timeout(Duration::from_secs(5), u.recv(&mut buf)).await.unwrap().unwrap();
    let port = u16::from_be_bytes([buf[26], buf[27]]) ^ 0x2112;
    assert_eq!((n, port), (32, u.local_addr().unwrap().port()));
}

/// Its own certificate, and a renewed one that is used without a restart.
#[tokio::test]
async fn tls() {
    let dir = std::env::temp_dir().join(format!("glide-meet-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (cert, key) = (dir.join("c.pem"), dir.join("k.pem"));
    let renew = || {
        let made = rcgen::generate_simple_self_signed(vec!["meet.example.org".into()]).unwrap();
        std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
        std::fs::write(&cert, made.cert.pem()).unwrap();
        made.cert.der().clone()
    };
    let first = renew();
    let (_s, to, access) = server(|t| {
        t.replace("trusted_proxies = [\"127.0.0.1\"]", &format!("certificate = {cert:?}\nprivate_key = {key:?}"))
    })
    .await;
    let trusts = |c: &rustls::pki_types::CertificateDer<'static>| {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(c.clone()).unwrap();
        let p = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let c = rustls::ClientConfig::builder_with_provider(p).with_safe_default_protocol_versions().unwrap();
        tokio_rustls::TlsConnector::from(Arc::new(c.with_root_certificates(roots).with_no_client_auth()))
    };
    let name = || rustls::pki_types::ServerName::try_from("meet.example.org").unwrap();
    let tls = trusts(&first).connect(name(), TcpStream::connect(to).await.unwrap()).await.unwrap();
    let mut r = "wss://meet.example.org/v1/meet".into_client_request().unwrap();
    r.headers_mut().insert("Authorization", format!("Bearer {access}").parse().unwrap());
    let (mut ws, _) = client_async(r, tls).await.unwrap();
    assert_eq!(ws.next().await.unwrap().unwrap().into_data()[0], 0x10);
    // Without TLS there is an alert, and no page.
    let mut plain = TcpStream::connect(to).await.unwrap();
    plain.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
    let mut got = Vec::new();
    let _ = plain.read_to_end(&mut got).await;
    assert!(got.len() < 20, "{got:?}");
    let second = renew();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while trusts(&second).connect(name(), TcpStream::connect(to).await.unwrap()).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "still the old certificate");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

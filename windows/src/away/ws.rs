//! The WebSocket to a meeting point. Windows has its own (WinHTTP, `cloud`); elsewhere this one, with
//! the system's certificates.
use super::link::Link;
use crate::cloud::transport::{WebSocket, WsConnectError};
use std::net::IpAddr;
use std::sync::Arc;

pub fn connect(link: &Link) -> Result<Arc<dyn WebSocket>, WsConnectError> {
    let url = format!("{}://{}:{}/v1/meet", if uses_tls(link) { "wss" } else { "ws" }, link.host(), link.port());
    let headers = [("Authorization".to_string(), format!("Bearer {}", link.key()))];
    #[cfg(windows)]
    {
        // One of its own, which doesn't say which version of Glide or Windows this is.
        static HTTP: std::sync::OnceLock<crate::cloud::winhttp::WinHttp> = std::sync::OnceLock::new();
        crate::cloud::transport::Http::websocket(HTTP.get_or_init(|| crate::cloud::winhttp::WinHttp::named("Glide")), &url, &headers)
    }
    #[cfg(not(windows))]
    {
        client::connect(link, &url, &headers)
    }
}

/// Whether the connection's other end is the server and not a web proxy. Only Windows uses those.
pub fn is_the_server(link: &Link, ip: IpAddr) -> bool {
    use std::net::ToSocketAddrs;
    !cfg!(windows) || (link.host().trim_matches(['[', ']']), link.port()).to_socket_addrs().is_ok_and(|mut all| all.any(|a| a.ip().to_canonical() == ip))
}

/// Links of the tests' servers, which have no certificate: `HOST:PORT`.
#[cfg(test)]
pub static PLAIN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn uses_tls(link: &Link) -> bool {
    #[cfg(test)]
    if PLAIN.lock().unwrap().contains(&link.origin()) {
        return false;
    }
    link.tls()
}

#[cfg(not(windows))]
mod client {
    use super::*;
    use crate::cloud::transport::{close_reason, WsMsg, MAX_MESSAGE};
    use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
    use std::io::{self, Read, Write};
    use std::net::{Shutdown, TcpStream};
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, MutexGuard};
    use std::time::Duration;
    use tungstenite::client::IntoClientRequest;
    use tungstenite::protocol::{CloseFrame, WebSocketConfig};
    use tungstenite::{Error, HandshakeError, Message};

    const CONNECT: Duration = Duration::from_secs(10);

    enum Stream {
        Plain(TcpStream),
        Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
    }

    impl Read for Stream {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            match self {
                Stream::Plain(s) => s.read(b),
                Stream::Tls(s) => s.read(b),
            }
        }
    }
    impl Write for Stream {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            match self {
                Stream::Plain(s) => s.write(b),
                Stream::Tls(s) => s.write(b),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            match self {
                Stream::Plain(s) => s.flush(),
                Stream::Tls(s) => s.flush(),
            }
        }
    }

    /// The socket doesn't block. Whoever finds it not ready lets go of the lock and waits in `poll`,
    /// so sending goes on while another thread waits for the next message.
    struct Client {
        ws: Mutex<tungstenite::WebSocket<Stream>>,
        socket: TcpStream,
        closed: AtomicBool,
    }

    fn tls_config() -> Result<Arc<ClientConfig>, String> {
        let mut roots = RootCertStore::empty();
        let found = rustls_native_certs::load_native_certs();
        let (some, _) = roots.add_parsable_certificates(found.certs);
        if some == 0 {
            return Err("this computer has no list of trusted certificates (install ca-certificates)".into());
        }
        config_for(roots)
    }

    fn config_for(roots: RootCertStore) -> Result<Arc<ClientConfig>, String> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let c = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|e| e.to_string())?;
        Ok(Arc::new(c.with_root_certificates(roots).with_no_client_auth()))
    }

    pub fn connect(link: &Link, url: &str, headers: &[(String, String)]) -> Result<Arc<dyn WebSocket>, WsConnectError> {
        let tls = if uses_tls(link) { Some(tls_config().map_err(WsConnectError::Transport)?) } else { None };
        connect_with(link, url, headers, tls)
    }

    fn connect_with(link: &Link, url: &str, headers: &[(String, String)], tls: Option<Arc<ClientConfig>>) -> Result<Arc<dyn WebSocket>, WsConnectError> {
        fn no(e: impl std::fmt::Display) -> WsConnectError {
            WsConnectError::Transport(e.to_string())
        }
        let socket = crate::net::tcp_connect(&format!("{}:{}", link.host(), link.port()), CONNECT).map_err(no)?;
        socket.set_nodelay(true).map_err(no)?;
        socket.set_read_timeout(Some(CONNECT)).map_err(no)?;
        socket.set_write_timeout(Some(CONNECT)).map_err(no)?;
        let other = socket.try_clone().map_err(no)?;
        let stream = match tls {
            None => Stream::Plain(socket),
            Some(config) => {
                let name = rustls::pki_types::ServerName::try_from(link.host().trim_matches(['[', ']']).to_string()).map_err(no)?;
                Stream::Tls(Box::new(StreamOwned::new(ClientConnection::new(config, name).map_err(no)?, socket)))
            }
        };
        let mut request = url.into_client_request().map_err(no)?;
        for (name, value) in headers {
            let name: tungstenite::http::HeaderName = name.parse().map_err(no)?;
            request.headers_mut().insert(name, value.parse().map_err(no)?);
        }
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(MAX_MESSAGE);
        config.max_frame_size = Some(MAX_MESSAGE);
        let (ws, _) = tungstenite::client::client_with_config(request, stream, Some(config)).map_err(|e| match e {
            HandshakeError::Failure(Error::Http(r)) => WsConnectError::Status(r.status().as_u16()),
            HandshakeError::Failure(e) => no(e),
            HandshakeError::Interrupted(_) => no("the server took too long"),
        })?;
        other.set_nonblocking(true).map_err(no)?;
        Ok(Arc::new(Client { ws: Mutex::new(ws), socket: other, closed: AtomicBool::new(false) }))
    }

    impl Client {
        fn ws(&self) -> MutexGuard<'_, tungstenite::WebSocket<Stream>> {
            self.ws.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn wait(&self, events: libc::c_short) -> io::Result<()> {
            let mut fd = libc::pollfd { fd: self.socket.as_raw_fd(), events, revents: 0 };
            // The descriptor lives as long as `self`.
            if unsafe { libc::poll(&mut fd, 1, 1000) } < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
            if self.closed.load(Ordering::SeqCst) {
                return Err(io::ErrorKind::NotConnected.into());
            }
            Ok(())
        }
    }

    fn would_block(e: &Error) -> bool {
        matches!(e, Error::Io(e) if e.kind() == io::ErrorKind::WouldBlock)
    }

    fn failed(e: Error) -> io::Error {
        match e {
            Error::Io(e) => e,
            e => io::Error::other(e.to_string()),
        }
    }

    impl WebSocket for Client {
        fn send(&self, m: WsMsg) -> io::Result<()> {
            let m = match m {
                WsMsg::Text(t) => Message::text(t),
                WsMsg::Binary(b) => Message::binary(b),
                WsMsg::Close(code, reason) => {
                    self.close(code, &reason);
                    return Ok(());
                }
            };
            // `write` keeps the whole message even when the socket is full; `flush` moves it on.
            match self.ws().write(m) {
                Err(e) if !would_block(&e) => return Err(failed(e)),
                _ => {}
            }
            loop {
                match self.ws().flush() {
                    Ok(()) => return Ok(()),
                    Err(e) if would_block(&e) => {}
                    Err(e) => return Err(failed(e)),
                }
                self.wait(libc::POLLOUT)?;
            }
        }

        fn recv(&self) -> io::Result<WsMsg> {
            loop {
                let got = self.ws().read();
                match got {
                    Ok(Message::Text(t)) => return Ok(WsMsg::Text(t.to_string())),
                    Ok(Message::Binary(b)) => return Ok(WsMsg::Binary(b.into())),
                    Ok(Message::Close(f)) => {
                        let (code, reason) = f.map_or((1005, String::new()), |f| (f.code.into(), close_reason(&f.reason)));
                        self.close(1000, "");
                        return Ok(WsMsg::Close(code, reason));
                    }
                    Ok(_) => {}
                    Err(e) if would_block(&e) => self.wait(libc::POLLIN)?,
                    Err(_) if self.closed.load(Ordering::SeqCst) => return Ok(WsMsg::Close(1000, String::new())),
                    Err(e) => return Err(failed(e)),
                }
            }
        }

        fn close(&self, code: u16, reason: &str) {
            if self.closed.swap(true, Ordering::SeqCst) {
                return;
            }
            // Only if nobody is in the middle of something; the server copes without.
            if let Ok(mut ws) = self.ws.try_lock() {
                let _ = ws.close(Some(CloseFrame { code: code.into(), reason: reason.to_string().into() }));
                let _ = ws.flush();
            }
            let _ = self.socket.shutdown(Shutdown::Both);
        }

        fn peer(&self) -> Option<std::net::IpAddr> {
            self.socket.peer_addr().ok().map(|a| a.ip().to_canonical())
        }
    }

    impl Drop for Client {
        fn drop(&mut self) {
            self.close(1000, "");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::net::TcpListener;
        use std::thread;

        /// The other side reads slowly while both sides send a lot: nobody waits for the lock.
        #[test]
        fn both_ways_at_once() {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            const N: usize = 300;
            let server = thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let mut ws = tungstenite::accept(s).unwrap();
                for i in 0..N {
                    ws.send(Message::binary(vec![i as u8; 16 << 10])).unwrap();
                    let got = ws.read().unwrap().into_data();
                    assert_eq!((got.len(), got[0]), (16 << 10, i as u8));
                }
                ws.send(Message::text("pong")).unwrap();
                let _ = ws.read();
            });
            let link = Link::parse(&format!("http://127.0.0.1:{port}/#{}", "A".repeat(26))).unwrap();
            let ws = super::super::connect(&link).unwrap();
            assert_eq!(ws.peer(), Some([127, 0, 0, 1].into()));
            let sender = {
                let ws = ws.clone();
                thread::spawn(move || (0..N).for_each(|i| ws.send_binary(&vec![i as u8; 16 << 10]).unwrap()))
            };
            for i in 0..N {
                assert_eq!(ws.recv().unwrap(), WsMsg::Binary(vec![i as u8; 16 << 10]));
            }
            assert_eq!(ws.recv().unwrap(), WsMsg::Text("pong".into()));
            sender.join().unwrap();
            // Closing wakes a thread that waits.
            let waits = {
                let ws = ws.clone();
                thread::spawn(move || ws.recv())
            };
            thread::sleep(Duration::from_millis(50));
            ws.close(1000, "");
            assert!(!matches!(waits.join().unwrap(), Ok(WsMsg::Binary(_) | WsMsg::Text(_))));
            assert!(ws.send_binary(&[1]).is_err());
            server.join().unwrap();
        }

        #[test]
        fn certificates_are_checked() {
            let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
            let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let config = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
            let config = Arc::new(config.with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key).unwrap());
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            thread::spawn(move || {
                for s in l.incoming().take(2) {
                    let tls = StreamOwned::new(rustls::ServerConnection::new(config.clone()).unwrap(), s.unwrap());
                    if let Ok(mut ws) = tungstenite::accept(tls) {
                        let _ = ws.send(Message::text("hello"));
                        let _ = ws.read();
                    }
                }
            });
            let link = Link::parse(&format!("https://127.0.0.1:{port}/#{}", "A".repeat(26))).unwrap();
            // Nobody this computer trusts signed it.
            assert!(matches!(super::super::connect(&link), Err(WsConnectError::Transport(_))));
            let mut roots = RootCertStore::empty();
            roots.add(made.cert.der().clone()).unwrap();
            let ws = connect_with(&link, &format!("wss://127.0.0.1:{port}/v1/meet"), &[], Some(config_for(roots).unwrap())).unwrap();
            assert_eq!(ws.recv().unwrap(), WsMsg::Text("hello".into()));
        }
    }
}

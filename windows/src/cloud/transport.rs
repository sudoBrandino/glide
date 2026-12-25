//! HTTP and WebSocket client abstraction. The Windows implementation is WinHTTP (`winhttp`:
//! system proxy settings, the OS certificate store, so an org's TLS-inspection root works, §3.3);
//! tests use in-memory fakes. Everything above this (API client, hub, relay bridge) is generic.

use super::api::{redact_url, redacted};
use std::io;
use std::sync::Arc;
use std::time::Duration;

/// `Debug` shows the method, the URL without query values, header names (values only for
/// `DEBUG_HEADER_VALUES`), the body length and the timeout: never credentials or body bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Total time allowed (`POST /v1/sessions` waits up to 60 s for the host's answer).
    pub timeout: Duration,
}

/// `Debug` shows the status and the body length, never the body (it can carry tokens).
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Headers whose values `Request`'s `Debug` shows (compared ignoring case); every other value
/// (`Authorization`, `X-Glide-User`, cookies, anything unknown) prints as `<redacted>`.
const DEBUG_HEADER_VALUES: &[&str] = &["accept", "content-type", "content-length", "user-agent"];

/// Header names with their values redacted unless allow-listed.
struct DebugHeaders<'a>(&'a [(String, String)]);

impl std::fmt::Debug for DebugHeaders<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map()
            .entries(self.0.iter().map(|(name, value)| {
                let shown = if DEBUG_HEADER_VALUES.iter().any(|h| name.eq_ignore_ascii_case(h)) { value.as_str() } else { redacted(value) };
                (name.as_str(), shown)
            }))
            .finish()
    }
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("url", &redact_url(&self.url))
            .field("headers", &DebugHeaders(&self.headers))
            .field("body_len", &self.body.as_ref().map(Vec::len))
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response").field("status", &self.status).field("body_len", &self.body.len()).finish()
    }
}

/// A WebSocket message. `Debug` shows only the length of a data frame: hub text frames carry
/// relay tickets (`session_offer`).
#[derive(Clone, PartialEq, Eq)]
pub enum WsMsg {
    Text(String),
    Binary(Vec<u8>),
    /// The peer closed (code, reason). Only returned by `recv`.
    Close(u16, String),
}

impl std::fmt::Debug for WsMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsMsg::Text(t) => f.debug_struct("Text").field("len", &t.len()).finish(),
            WsMsg::Binary(b) => f.debug_struct("Binary").field("len", &b.len()).finish(),
            WsMsg::Close(code, reason) => f.debug_tuple("Close").field(code).field(&close_reason(reason)).finish(),
        }
    }
}

/// Longest close reason kept, in characters (RFC 6455 allows 123 bytes on the wire).
pub const MAX_CLOSE_REASON: usize = 80;

/// A peer's close reason made safe to log or show: control, format and invisible characters
/// removed, whitespace collapsed, at most `MAX_CLOSE_REASON` characters. The peer chooses this
/// text, so nothing prints it unsanitized.
pub fn close_reason(raw: &str) -> String {
    super::api::truncate_display(&super::api::clean_display(raw), MAX_CLOSE_REASON)
}

/// Largest message a client accepts (relay frames are ≤ 1 MiB, hub frames far smaller).
pub const MAX_MESSAGE: usize = 1 << 20;

/// A connected WebSocket. One thread may `recv` while others `send` (sends are serialized by the
/// implementation); `close` may be called from any thread and makes a blocked `recv` return.
pub trait WebSocket: Send + Sync {
    fn send(&self, m: WsMsg) -> io::Result<()>;
    /// Send a binary frame from a borrowed slice (avoids copying into a `Vec`).
    fn send_binary(&self, data: &[u8]) -> io::Result<()> {
        self.send(WsMsg::Binary(data.to_vec()))
    }
    /// Blocks for the next message. A message larger than `MAX_MESSAGE` is an error.
    fn recv(&self) -> io::Result<WsMsg>;
    fn close(&self, code: u16, reason: &str);
    /// The server's address. None = not known for certain: with WinHTTP it could be a proxy's.
    fn peer(&self) -> Option<std::net::IpAddr> {
        None
    }
}

/// Why a WebSocket upgrade failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsConnectError {
    /// The server answered with this HTTP status instead of 101.
    Status(u16),
    /// Network / TLS / proxy problem.
    Transport(String),
}

impl std::fmt::Display for WsConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsConnectError::Status(s) => write!(f, "WebSocket upgrade refused (HTTP {s})"),
            WsConnectError::Transport(e) => write!(f, "{e}"),
        }
    }
}

pub trait Http: Send + Sync {
    /// One request; Err = no HTTP response (network, TLS, proxy, timeout).
    fn request(&self, req: &Request) -> Result<Response, String>;
    /// Opens a WebSocket (`url` is `wss://…` or, to a loopback host, `ws://…`).
    fn websocket(&self, url: &str, headers: &[(String, String)]) -> Result<Arc<dyn WebSocket>, WsConnectError>;
}

/// Percent-encodes a query value (RFC 3986 unreserved characters pass).
pub fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// In-memory WebSocket pair for tests: what one end sends, the other receives.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::mpsc;
    use std::sync::Mutex;

    pub struct FakeWs {
        tx: Mutex<Option<mpsc::Sender<WsMsg>>>,
        /// Feeds this end's own `recv` (the server echoing a close).
        echo: mpsc::Sender<WsMsg>,
        rx: Mutex<mpsc::Receiver<WsMsg>>,
        /// Everything sent through this end (for assertions).
        pub sent: Mutex<Vec<WsMsg>>,
        pub closed: Mutex<Option<u16>>,
    }

    /// Two connected ends.
    pub fn pair() -> (Arc<FakeWs>, Arc<FakeWs>) {
        let (atx, brx) = mpsc::channel();
        let (btx, arx) = mpsc::channel();
        let mk = |tx, echo, rx| Arc::new(FakeWs { tx: Mutex::new(Some(tx)), echo, rx: Mutex::new(rx), sent: Mutex::new(vec![]), closed: Mutex::new(None) });
        let (a_echo, b_echo) = (btx.clone(), atx.clone());
        (mk(atx, a_echo, arx), mk(btx, b_echo, brx))
    }

    impl FakeWs {
        /// A message already queued for this end, without blocking.
        pub fn try_recv(&self) -> Option<WsMsg> {
            self.rx.lock().unwrap().try_recv().ok()
        }
    }

    impl WebSocket for FakeWs {
        fn send(&self, m: WsMsg) -> io::Result<()> {
            self.sent.lock().unwrap().push(m.clone());
            match self.tx.lock().unwrap().as_ref() {
                Some(tx) => tx.send(m).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "peer gone")),
                None => Err(io::Error::new(io::ErrorKind::NotConnected, "closed")),
            }
        }
        fn recv(&self) -> io::Result<WsMsg> {
            match self.rx.lock().unwrap().recv() {
                Ok(WsMsg::Binary(b)) if b.len() > MAX_MESSAGE => Err(io::Error::new(io::ErrorKind::InvalidData, "message too large")),
                Ok(m) => Ok(m),
                Err(_) => Ok(WsMsg::Close(1006, "gone".into())),
            }
        }
        fn close(&self, code: u16, reason: &str) {
            let mut c = self.closed.lock().unwrap();
            if c.is_none() {
                *c = Some(code);
            }
            if let Some(tx) = self.tx.lock().unwrap().take() {
                let _ = tx.send(WsMsg::Close(code, reason.into()));
                let _ = self.echo.send(WsMsg::Close(code, reason.into()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_credentials_and_bodies() {
        const BEARER: &str = "gd_bearer-secret-5e1f";
        const USER: &str = "gu_user-secret-0a9c";
        const COOKIE: &str = "sid=cookie-secret-b7d2";
        const TICKET: &str = "ticket-secret-3c8e";
        const BODY: &str = "body-secret-91aa";
        let req = Request {
            method: "POST",
            url: format!("https://glide.example.com/v1/relay/ses_1?ticket={TICKET}&x={TICKET}#{TICKET}"),
            headers: vec![
                ("Authorization".into(), format!("Bearer {BEARER}")),
                ("X-Glide-User".into(), USER.into()),
                ("Cookie".into(), COOKIE.into()),
                ("Accept".into(), "application/json".into()),
            ],
            body: Some(format!(r#"{{"device_code":"{BODY}"}}"#).into_bytes()),
            timeout: Duration::from_secs(20),
        };
        let resp = Response { status: 201, body: format!(r#"{{"device_token":"{BODY}"}}"#).into_bytes() };
        let text = WsMsg::Text(format!(r#"{{"type":"session_offer","ticket":"{TICKET}"}}"#));
        let binary = WsMsg::Binary(BODY.as_bytes().to_vec());
        // (type, compact, pretty, secrets, non-secret values that must stay visible).
        // Assertion messages name only the type and mode: never a secret or the output.
        let cases: [(&str, String, String, &[&str], &[&str]); 4] = [
            (
                "Request",
                format!("{req:?}"),
                format!("{req:#?}"),
                &[BEARER, USER, COOKIE, TICKET, BODY],
                &["POST", "/v1/relay/ses_1", "ticket=<redacted>", "Authorization", "X-Glide-User", "Cookie", "application/json", "<redacted>", "20s"],
            ),
            ("Response", format!("{resp:?}"), format!("{resp:#?}"), &[BODY], &["201", "body_len"]),
            ("WsMsg::Text", format!("{text:?}"), format!("{text:#?}"), &[TICKET, "session_offer"], &["Text", "len"]),
            ("WsMsg::Binary", format!("{binary:?}"), format!("{binary:#?}"), &[BODY], &["Binary", "16"]),
        ];
        for (ty, compact, pretty, secrets, visible) in &cases {
            for (mode, r) in [("{:?}", compact), ("{:#?}", pretty)] {
                for (i, secret) in secrets.iter().enumerate() {
                    assert!(!r.contains(secret), "{ty} leaks secret #{i} in {mode} output");
                }
                for (i, v) in visible.iter().enumerate() {
                    assert!(r.contains(v), "{ty} lost diagnostic value #{i} in {mode} output");
                }
            }
        }
        assert!(format!("{:?}", WsMsg::Close(4001, "bad ticket".into())).contains("4001"), "WsMsg::Close keeps its code");
    }

    #[test]
    fn close_reasons_are_sanitized_and_bounded() {
        assert_eq!(close_reason("bad ticket"), "bad ticket");
        assert_eq!(close_reason("a\u{1b}[2J\r\nb\u{202e}\u{200b}c"), "a[2Jbc");
        let long = close_reason(&"x".repeat(123));
        assert_eq!(long.chars().count(), MAX_CLOSE_REASON);
        assert!(long.ends_with('…'));
        let shown = format!("{:?}", WsMsg::Close(4001, "fake\nlog line\u{7}".into()));
        assert!(shown.contains("4001") && shown.contains("fakelog line"), "Debug keeps the code and the cleaned reason");
        assert!(!shown.contains("\\n") && !shown.contains("\\u{7}"), "Debug drops control characters");
    }

    #[test]
    fn escape() {
        assert_eq!(super::query_escape("eyJzaWQ.abc-_~"), "eyJzaWQ.abc-_~");
        assert_eq!(super::query_escape("a b+/="), "a%20b%2B%2F%3D");
    }
}

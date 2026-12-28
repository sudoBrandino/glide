//! The link between Glide's processes on Linux (`crate::ipc` has the messages): a Unix socket only
//! this user can reach. As on Windows (`win::pipe`), the app is the server and the host agent a
//! client that keeps reconnecting. While no window is open, `glide host pair` and `glide host status`
//! are the server for as long as they run.
//!
//! The socket is in the user's runtime folder (0700), and each side checks that the other runs as
//! the same user.

use crate::app_args::AppLaunch;
use crate::ipc::{self, LineReader, Msg, Role};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// A write the peer doesn't take within this long drops the peer.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the app may take to say that it got a second launch.
const ANSWER_LIMIT: Duration = Duration::from_secs(2);

/// `$XDG_RUNTIME_DIR/glide`; with GLIDE_CONFIG_DIR that folder, so that a second configuration
/// stays apart.
pub fn folder() -> Result<PathBuf, String> {
    let var = |n| std::env::var_os(n).filter(|d| !d.is_empty()).map(PathBuf::from);
    var("GLIDE_CONFIG_DIR").or_else(|| var("XDG_RUNTIME_DIR").map(|d| d.join("glide"))).ok_or_else(|| "XDG_RUNTIME_DIR is not set".into())
}

/// The user and process at the other end.
pub fn peer(s: &UnixStream) -> Result<libc::ucred, String> {
    let mut c = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: an open socket, and a place of `len` bytes for the answer.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut c).cast(), &mut len) };
    if r == 0 {
        Ok(c)
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

/// One connected end.
pub struct Conn {
    s: UnixStream,
    write: Mutex<()>,
    closed: AtomicBool,
}

impl Conn {
    fn new(s: UnixStream) -> Result<Arc<Conn>, String> {
        let p = peer(&s)?;
        // SAFETY: no arguments, can't fail.
        if p.uid != unsafe { libc::geteuid() } {
            return Err(format!("process {} runs as another user", p.pid));
        }
        s.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(|e| e.to_string())?;
        Ok(Arc::new(Conn { s, write: Mutex::new(()), closed: AtomicBool::new(false) }))
    }

    /// Sends one message. An error means the peer is gone (or stuck): drop it.
    pub fn send(&self, m: &Msg) -> Result<(), String> {
        if self.is_closed() {
            return Err("closed".into());
        }
        let _g = self.write.lock().unwrap();
        (&self.s).write_all(m.encode().as_bytes()).map_err(|e| {
            self.close();
            e.to_string()
        })
    }

    /// Reads messages until the peer goes away (Ok) or sends something invalid (Err; the
    /// connection is closed then). `on` gets each one.
    pub fn read_loop(&self, mut on: impl FnMut(Msg)) -> Result<(), String> {
        let mut lines = LineReader::default();
        let mut buf = [0u8; 8192];
        loop {
            let n = match (&self.s).read(&mut buf) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(0) | Err(_) => {
                    self.close();
                    return Ok(());
                }
                Ok(n) => n,
            };
            match lines.push(&buf[..n]).and_then(|ls| ls.iter().map(|l| ipc::parse(l)).collect::<Result<Vec<_>, _>>()) {
                Ok(msgs) => msgs.into_iter().for_each(&mut on),
                Err(e) => {
                    self.close();
                    return Err(e);
                }
            }
        }
    }

    /// Ends the connection: a blocked `read_loop` returns.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.s.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

/// Connects to the app. Fails at once when none runs.
pub fn connect(_wait_ms: u32) -> Result<Arc<Conn>, String> {
    connect_in(&folder()?)
}

fn connect_in(dir: &Path) -> Result<Arc<Conn>, String> {
    let path = dir.join("app.sock");
    let s = UnixStream::connect(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Conn::new(s).map_err(|e| format!("{}: {e}", path.display()))
}

/// Has the app that runs already do what this launch asks for. `token`: from the desktop, so that its
/// window comes to the front. False: there is none, or it isn't the app that listens.
pub fn hand_over(l: AppLaunch, token: Option<String>) -> bool {
    folder().is_ok_and(|d| hand_over_in(&d, l, token))
}

fn hand_over_in(dir: &Path, l: AppLaunch, token: Option<String>) -> bool {
    let Ok(c) = connect_in(dir) else { return false };
    let hello = Msg::Hello { v: ipc::VERSION, role: Role::Launch, pid: std::process::id(), id: None, version: env!("CARGO_PKG_VERSION").into() };
    let activate = Msg::Activate { background: l.background, this_computer: l.this_computer, pair: l.pair, settings: l.settings, token };
    if activate.validate().is_err() || [hello, activate, Msg::QuerySessions {}].iter().any(|m| c.send(m).is_err()) {
        return false;
    }
    // It reads in order: an answer to the last one means that it got them all.
    let (tx, rx) = mpsc::channel();
    let reading = c.clone();
    std::thread::spawn(move || {
        let _ = reading.read_loop(|m| {
            if let Msg::Sessions { .. } = m {
                let _ = tx.send(());
            }
        });
    });
    let answered = rx.recv_timeout(ANSWER_LIMIT).is_ok();
    c.close();
    answered
}

/// What the running app answered to `QueryAgentStatus`.
#[derive(Debug, PartialEq, Eq)]
pub enum StatusQuery {
    /// The app is running and gave the host agent's latest status.
    Status(Box<ipc::AgentStatus>),
    /// The app is running, but the host agent hasn't reported status yet.
    Waiting,
    /// No app answered on the socket (none runs, or an older version without this query).
    NoApp,
}

/// Asks the running app for the host agent's latest status.
pub fn query_agent_status() -> StatusQuery {
    let Ok(d) = folder() else { return StatusQuery::NoApp };
    query_agent_status_in(&d)
}

fn query_agent_status_in(dir: &Path) -> StatusQuery {
    let Ok(c) = connect_in(dir) else { return StatusQuery::NoApp };
    let hello = Msg::Hello { v: ipc::VERSION, role: Role::Launch, pid: std::process::id(), id: None, version: env!("CARGO_PKG_VERSION").into() };
    if c.send(&hello).is_err() || c.send(&Msg::QueryAgentStatus {}).is_err() {
        c.close();
        return StatusQuery::NoApp;
    }
    let (tx, rx) = mpsc::channel();
    let reading = c.clone();
    std::thread::spawn(move || {
        let _ = reading.read_loop(|m| {
            if let Msg::AgentStatusReply { status } = m {
                let _ = tx.send(status);
            }
        });
    });
    let reply = rx.recv_timeout(ANSWER_LIMIT);
    c.close();
    match reply {
        Ok(Some(s)) => StatusQuery::Status(Box::new(s)),
        Ok(None) => StatusQuery::Waiting,
        Err(_) => StatusQuery::NoApp,
    }
}

/// The app's end. Dropping it removes the socket; connections that are open stay so.
pub struct Server {
    path: PathBuf,
    lock: std::fs::File,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        // Closing alone isn't enough: the lock stays while a program that is being started has a copy.
        let _ = self.lock.unlock();
    }
}

/// `on_client` runs on a thread of its own for each client. Fails when an app runs already.
pub fn serve(on_client: impl Fn(Arc<Conn>) + Send + Sync + 'static) -> Result<Server, String> {
    serve_in(&folder()?, on_client)
}

fn serve_in(dir: &Path, on_client: impl Fn(Arc<Conn>) + Send + Sync + 'static) -> Result<Server, String> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Whoever holds the lock is the app, so a socket that is there now was left by one that ended.
    let lock = only_one(&dir.join("app.lock"))?.ok_or("Glide is already open")?;
    let path = dir.join("app.sock");
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let on_client = Arc::new(on_client);
    let clients = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("glide-socket".into())
        .spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else {
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                };
                if clients.load(Ordering::SeqCst) >= ipc::MAX_CLIENTS {
                    continue;
                }
                let Ok(conn) = Conn::new(s) else { continue };
                let (on_client, count) = (on_client.clone(), clients.clone());
                clients.fetch_add(1, Ordering::SeqCst);
                let spawned = std::thread::Builder::new().name("glide-socket-client".into()).spawn(move || {
                    on_client(conn);
                    count.fetch_sub(1, Ordering::SeqCst);
                });
                if spawned.is_err() {
                    clients.fetch_sub(1, Ordering::SeqCst);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Server { path, lock })
}

/// Holds `path` for this process until the file is dropped. None = another process has it.
pub fn only_one(path: &Path) -> Result<Option<std::fs::File>, String> {
    let f = std::fs::File::options().read(true).write(true).create(true).truncate(false).mode(0o600).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("glide-socket-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn messages_both_ways_and_a_clean_end() {
        let d = dir("both");
        let (tx, rx) = mpsc::channel();
        let server = serve_in(&d, move |c| {
            c.send(&Msg::OpenPairing {}).unwrap();
            c.read_loop(|m| tx.send(Some(m)).unwrap()).unwrap();
            tx.send(None).unwrap();
        })
        .unwrap();
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        let c = connect_in(&d).unwrap();
        c.send(&Msg::PromptDone { seq: 7 }).unwrap();
        let wait = Duration::from_secs(20);
        assert_eq!(rx.recv_timeout(wait).unwrap(), Some(Msg::PromptDone { seq: 7 }));
        let mut got = None;
        c.read_loop(|m| {
            got = Some(m);
            c.close();
        })
        .unwrap();
        assert_eq!(got, Some(Msg::OpenPairing {}));
        assert_eq!(rx.recv_timeout(wait).unwrap(), None);
        assert!(c.send(&Msg::ClosePairing {}).is_err());
        drop(server);
        assert!(connect_in(&d).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn one_app_and_a_leftover_socket_is_replaced() {
        let d = dir("one");
        std::fs::create_dir_all(&d).unwrap();
        drop(UnixListener::bind(d.join("app.sock")).unwrap()); // the file stays
        // A program that is being started has a copy of every open file for a moment, so this one can still listen.
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while connect_in(&d).is_ok() {
            assert!(std::time::Instant::now() < until, "the leftover socket listens");
            std::thread::sleep(Duration::from_millis(5));
        }
        let first = serve_in(&d, |_| {}).unwrap();
        assert!(serve_in(&d, |_| {}).is_err());
        connect_in(&d).unwrap();
        // The same with the lock, for sure.
        let copy = first.lock.try_clone().unwrap();
        drop(first);
        drop(serve_in(&d, |_| {}).unwrap());
        drop(copy);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_second_launch_is_handed_over() {
        let d = dir("second");
        let l = AppLaunch { settings: true, ..Default::default() };
        assert!(!hand_over_in(&d, l, None), "nothing runs");
        let (tx, rx) = mpsc::channel();
        let server = serve_in(&d, move |c| {
            let _ = c.read_loop(|m| {
                if let Msg::QuerySessions {} = m {
                    let _ = c.send(&Msg::Sessions { host: ipc::HostSession::None, cloud_session: None, viewers: 0 });
                }
                let _ = tx.send(m);
            });
        })
        .unwrap();
        assert!(hand_over_in(&d, l, Some("t1".into())));
        let got: Vec<Msg> = rx.iter().take(3).collect();
        assert_eq!(got[1], Msg::Activate { background: false, this_computer: false, pair: false, settings: true, token: Some("t1".into()) });
        drop(server);
        // A command that waits for the host takes nothing else.
        let _command = serve_in(&d, |c| {
            let _ = c.read_loop(|_| c.close());
        })
        .unwrap();
        assert!(!hand_over_in(&d, l, None));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn host_status_can_be_asked_through_the_running_app() {
        let d = dir("status");
        assert_eq!(query_agent_status_in(&d), StatusQuery::NoApp, "nothing runs");
        let want = ipc::AgentStatus { port: 7422, name: "Box".into(), key: "ab12 cd34".into(), host_session: ipc::HostSession::Direct, ..Default::default() };
        let reply = want.clone();
        let server = serve_in(&d, move |c| {
            let reply = reply.clone();
            let _ = c.read_loop(|m| {
                if let Msg::QueryAgentStatus {} = m {
                    let _ = c.send(&Msg::AgentStatusReply { status: Some(reply.clone()) });
                }
            });
        })
        .unwrap();
        assert_eq!(query_agent_status_in(&d), StatusQuery::Status(Box::new(want)));
        drop(server);
        let _empty = serve_in(&d, |c| {
            let _ = c.read_loop(|m| {
                if let Msg::QueryAgentStatus {} = m {
                    let _ = c.send(&Msg::AgentStatusReply { status: None });
                }
            });
        })
        .unwrap();
        assert_eq!(query_agent_status_in(&d), StatusQuery::Waiting);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn something_invalid_closes_the_connection() {
        let d = dir("invalid");
        let (tx, rx) = mpsc::channel();
        let _server = serve_in(&d, move |c| tx.send(c.read_loop(|_| panic!("not a message"))).unwrap()).unwrap();
        let mut s = UnixStream::connect(d.join("app.sock")).unwrap();
        s.write_all(b"{\"type\":\"nonsense\"}\n").unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(20)).unwrap().is_err());
        assert!(matches!(s.read(&mut [0; 8]), Ok(0) | Err(_)));
        std::fs::remove_dir_all(&d).unwrap();
    }
}

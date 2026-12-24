//! This computer's connection to a meeting point (docs/AWAY_PROTOCOL.md §3), shared by its calls.
use super::keys::Box32;
use super::link::Link;
use super::wire::{self, End, FromServer, Welcome};
use super::ws;
use crate::cloud::transport::{WebSocket, WsConnectError, WsMsg};
use crate::util::StopFlag;
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const PING: Duration = Duration::from_secs(25);
const SILENCE: Duration = Duration::from_secs(60);
const WELCOME: Duration = Duration::from_secs(10);
/// Packets that wait for the server; more are dropped, and the tunnel sends them again.
const QUEUE: usize = 512 * 1024;

/// Why there is no connection to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoLine {
    /// The server doesn't accept the link's key.
    Key,
    /// It doesn't want more connections now.
    TooMany,
    /// Something answered, but it isn't a meeting point.
    NotOne,
    Network(String),
}

impl std::fmt::Display for NoLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoLine::Key => write!(f, "the server doesn't accept this link any more"),
            NoLine::TooMany => write!(f, "the server has too many connections right now"),
            NoLine::NotOne => write!(f, "this isn't a Glide meeting point"),
            NoLine::Network(e) => write!(f, "can't reach the server: {e}"),
        }
    }
}

/// What a call hears from the server. Called on the connection's reading thread: must not block.
pub trait OnCall: Send + Sync {
    fn answer(&self, sealed: &[u8]);
    /// One or more packets, for `wire::packets`.
    fn data(&self, packets: &[u8]);
    /// The call is over at the server. None = the connection to it is.
    fn end(&self, why: Option<End>);
}

/// A ring that arrived: the call's number, the box and the sealed ring. Called as `OnCall` is.
pub type OnRing = Box<dyn Fn(&Arc<Line>, u32, &Box32, &[u8]) + Send + Sync>;

#[derive(Default)]
struct Out {
    queue: VecDeque<Vec<u8>>,
    bytes: usize,
    /// Close when everything has been sent.
    last: bool,
}

pub struct Line {
    ws: Arc<dyn WebSocket>,
    pub welcome: Welcome,
    /// The address of the connection. None = not known.
    pub server: Option<IpAddr>,
    out: Mutex<Out>,
    more: Condvar,
    calls: Mutex<HashMap<u32, Arc<dyn OnCall>>>,
    next_call: Mutex<u32>,
    heard: Mutex<Instant>,
    gone: Arc<StopFlag>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stops `recv` when the server says nothing for `limit`.
fn first_message(ws: &Arc<dyn WebSocket>, limit: Duration) -> Result<Welcome, NoLine> {
    let done = StopFlag::new();
    let (watched, stop) = (ws.clone(), done.clone());
    let watch = thread::Builder::new().name("glide-away-wait".into()).spawn(move || {
        if stop.sleep(limit) {
            watched.close(1000, "");
        }
    });
    if let Err(e) = watch {
        return Err(NoLine::Network(e.to_string()));
    }
    let got = ws.recv();
    done.stop();
    match got {
        Ok(WsMsg::Binary(b)) => match wire::from_server(&b) {
            Some(FromServer::Welcome(w)) => Ok(w),
            _ => Err(NoLine::NotOne),
        },
        Ok(WsMsg::Text(_)) => Err(NoLine::NotOne),
        Ok(WsMsg::Close(..)) => Err(NoLine::Network("it hung up".into())),
        Err(e) => Err(NoLine::Network(e.to_string())),
    }
}

impl Line {
    /// Connects. `on_ring` only for a computer that waits for calls.
    pub fn open(link: &Link, on_ring: Option<OnRing>) -> Result<Arc<Line>, NoLine> {
        let ws = ws::connect(link).map_err(|e| match e {
            WsConnectError::Status(401) => NoLine::Key,
            WsConnectError::Status(429 | 503) => NoLine::TooMany,
            // A proxy whose server is down says 502 or 504.
            WsConnectError::Status(s @ 500..) => NoLine::Network(format!("HTTP {s}")),
            WsConnectError::Status(_) => NoLine::NotOne,
            WsConnectError::Transport(e) => NoLine::Network(e),
        })?;
        let server = ws.peer().filter(|ip| ws::is_the_server(link, *ip));
        Self::over(ws, server, on_ring)
    }

    fn over(ws: Arc<dyn WebSocket>, server: Option<IpAddr>, on_ring: Option<OnRing>) -> Result<Arc<Line>, NoLine> {
        let welcome = first_message(&ws, WELCOME)?;
        let line = Arc::new(Line {
            ws,
            welcome,
            server,
            out: Mutex::default(),
            more: Condvar::new(),
            calls: Mutex::default(),
            next_call: Mutex::new(0),
            heard: Mutex::new(Instant::now()),
            gone: StopFlag::new(),
        });
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
            thread::Builder::new().name(name.into()).spawn(f).map_err(|e| {
                line.close();
                NoLine::Network(e.to_string())
            })
        };
        let l = line.clone();
        spawn("glide-away-send", Box::new(move || l.write()))?;
        let l = line.clone();
        spawn("glide-away-ping", Box::new(move || l.watch()))?;
        let l = line.clone();
        spawn("glide-away-read", Box::new(move || l.read(on_ring)))?;
        Ok(line)
    }

    /// Stopped when the connection has ended.
    pub fn gone(&self) -> &Arc<StopFlag> {
        &self.gone
    }

    pub fn close(&self) {
        self.gone.stop();
        self.ws.close(1000, "");
        // Under the lock, so that the writer can't miss it between looking and waiting.
        let _out = lock(&self.out);
        self.more.notify_all();
    }

    /// As `close`, but sends what is in the queue first.
    pub fn close_after_the_rest(&self) {
        lock(&self.out).last = true;
        self.more.notify_all();
    }

    /// Where this computer waits, replacing what it said before.
    pub fn wait_in(&self, boxes: &[Box32]) {
        self.say(wire::wait(&boxes[..boxes.len().min(wire::MAX_BOXES)]));
    }

    /// Rings. What comes back goes to `on`; the call ends with `hang_up`.
    pub fn ring(&self, at: &Box32, sealed: &[u8], on: Arc<dyn OnCall>) -> u32 {
        let call = {
            let mut n = lock(&self.next_call);
            *n = (*n + 1) & !(1 << 31); // the upper half is the server's
            *n
        };
        self.take(call, on);
        self.say(wire::ring(call, at, sealed));
        call
    }

    /// From now on, `on` hears of this call.
    pub fn take(&self, call: u32, on: Arc<dyn OnCall>) {
        lock(&self.calls).insert(call, on.clone());
        if self.gone.is_stopped() && lock(&self.calls).remove(&call).is_some() {
            on.end(None);
        }
    }

    pub fn answer(&self, call: u32, sealed: &[u8]) {
        self.say(wire::answer(call, sealed));
    }

    pub fn hang_up(&self, call: u32) {
        if lock(&self.calls).remove(&call).is_some() {
            self.say(wire::end(call, 3));
        }
    }

    /// Ends a call that wasn't taken, so that it doesn't keep a place at the server.
    pub fn refuse(&self, call: u32) {
        self.say(wire::end(call, 3));
    }

    /// Queues a tunnel packet, or drops it.
    pub fn packet(&self, call: u32, packet: &[u8]) {
        let mut out = lock(&self.out);
        if out.bytes + packet.len() > QUEUE {
            return;
        }
        let same = |m: &&mut Vec<u8>| m.first() == Some(&4) && m[1..5] == call.to_le_bytes();
        let added = match out.queue.back_mut().filter(same) {
            Some(last) => {
                let before = last.len();
                wire::add_data(last, call, packet).then(|| last.len() - before)
            }
            None => None,
        };
        let added = added.unwrap_or_else(|| {
            let mut m = Vec::with_capacity(1300);
            wire::add_data(&mut m, call, packet);
            let n = m.len();
            out.queue.push_back(m);
            n
        });
        out.bytes += added;
        self.more.notify_one();
    }

    fn say(&self, msg: Vec<u8>) {
        let mut out = lock(&self.out);
        // Calls are few and limited: this many small messages never wait for a server that works.
        if out.bytes + msg.len() <= 2 * QUEUE {
            out.bytes += msg.len();
            out.queue.push_back(msg);
            self.more.notify_one();
        }
    }

    fn write(&self) {
        loop {
            let msg = {
                let mut out = lock(&self.out);
                loop {
                    if self.gone.is_stopped() {
                        return;
                    }
                    if let Some(m) = out.queue.pop_front() {
                        out.bytes -= m.len();
                        break m;
                    }
                    if out.last {
                        drop(out);
                        return self.close();
                    }
                    out = self.more.wait(out).unwrap_or_else(|e| e.into_inner());
                }
            };
            // An empty one is the ping.
            let sent = if msg.is_empty() { self.ws.send(WsMsg::Text("ping".into())) } else { self.ws.send_binary(&msg) };
            if sent.is_err() {
                return self.close();
            }
        }
    }

    fn watch(&self) {
        let step = Duration::from_secs(5);
        let mut since = Duration::ZERO;
        while self.gone.sleep(step) {
            if lock(&self.heard).elapsed() > SILENCE {
                return self.close();
            }
            since += step;
            if since >= PING {
                since = Duration::ZERO;
                self.say(Vec::new());
            }
        }
    }

    fn read(self: Arc<Self>, on_ring: Option<OnRing>) {
        while let Ok(m) = self.ws.recv() {
            *lock(&self.heard) = Instant::now();
            let b = match m {
                WsMsg::Binary(b) => b,
                WsMsg::Text(_) => continue,
                WsMsg::Close(..) => break,
            };
            let call_of = |n: u32| lock(&self.calls).get(&n).cloned();
            match wire::from_server(&b) {
                Some(FromServer::Ring { call, at, sealed }) => {
                    if let Some(f) = &on_ring {
                        f(&self, call, &at, sealed);
                    }
                }
                Some(FromServer::Answer { call, sealed }) => {
                    if let Some(c) = call_of(call) {
                        c.answer(sealed);
                    }
                }
                Some(FromServer::Data { call, packets }) => {
                    if let Some(c) = call_of(call) {
                        c.data(packets);
                    }
                }
                Some(FromServer::End { call, why }) => {
                    let c = lock(&self.calls).remove(&call);
                    if let Some(c) = c {
                        c.end(Some(why));
                    }
                }
                Some(FromServer::Welcome(_) | FromServer::Other) => {}
                None => break,
            }
        }
        self.close();
        let calls = std::mem::take(&mut *lock(&self.calls));
        calls.into_values().for_each(|c| c.end(None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::transport::fake;
    use std::sync::mpsc;

    struct Heard(Mutex<mpsc::Sender<String>>);
    impl OnCall for Heard {
        fn answer(&self, sealed: &[u8]) {
            let _ = lock(&self.0).send(format!("answer {sealed:?}"));
        }
        fn data(&self, packets: &[u8]) {
            let _ = lock(&self.0).send(format!("data {}", wire::packets(packets).count()));
        }
        fn end(&self, why: Option<End>) {
            let _ = lock(&self.0).send(format!("end {why:?}"));
        }
    }

    const HELLO: [u8; 8] = [0x10, 1, 1, 0, 0, 0, 0, 0];

    #[test]
    fn a_connection() {
        let (app, server) = fake::pair();
        server.send_binary(&HELLO).unwrap();
        let line = Line::over(app, None, None).unwrap();
        assert!(line.welcome.relays);
        let (tx, rx) = mpsc::channel();
        let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let call = line.ring(&[7; 32], b"ring", Arc::new(Heard(Mutex::new(tx))));
        assert_eq!(server.recv().unwrap(), WsMsg::Binary(wire::ring(call, &[7; 32], b"ring")));
        server.send_binary(&wire::answer(call, b"yes")).unwrap();
        assert_eq!(next(), "answer [121, 101, 115]");
        let mut data = Vec::new();
        wire::add_data(&mut data, call, &[1; 9]);
        wire::add_data(&mut data, call, &[2; 9]);
        server.send_binary(&data).unwrap();
        assert_eq!(next(), "data 2");
        // Packets that wait travel together, whatever their number, and in order.
        for i in 0..100u8 {
            line.packet(call, &[i; 1000]);
        }
        let mut seen = 0u8;
        while seen < 100 {
            let WsMsg::Binary(b) = server.recv().unwrap() else { panic!() };
            assert!(b.len() <= wire::MAX_DATA);
            let Some(FromServer::Data { packets, .. }) = wire::from_server(&b) else { panic!() };
            for p in wire::packets(packets) {
                assert_eq!(p, [seen; 1000]);
                seen += 1;
            }
        }
        line.hang_up(call);
        assert_eq!(server.recv().unwrap(), WsMsg::Binary(wire::end(call, 3)));
        server.send_binary(&data).unwrap(); // too late, nobody listens
        let (tx, rx2) = mpsc::channel();
        line.ring(&[7; 32], b"ring", Arc::new(Heard(Mutex::new(tx))));
        server.close(1001, "");
        assert_eq!(rx2.recv_timeout(Duration::from_secs(10)).unwrap(), "end None");
        assert!(line.gone().is_stopped());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn something_else_answers() {
        for m in [WsMsg::Text("hello".into()), WsMsg::Binary(vec![1, 2]), WsMsg::Binary([&[0x10, 2][..], &HELLO[2..]].concat())] {
            let (app, server) = fake::pair();
            server.send(m).unwrap();
            assert_eq!(Line::over(app, None, None).err(), Some(NoLine::NotOne));
        }
    }
}

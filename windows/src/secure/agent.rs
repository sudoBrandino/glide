//! The ordinary Glide's part (the agent): it carries the inner connection between the viewer's session and the
//! broker (docs/PROTOCOL.md §10.1). It can't read what it carries, and nobody trusts it.

use super::broker::{Conn, End};
use super::outer::{Do, Outer, Relay, MAX_WAITING, VERSION};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

/// `ClientHello.codec_caps`: the viewer has the other side of this.
pub const CAP_SECURE_SCREENS: u32 = 1 << 23;
/// How often it looks whether there is a broker and whether its set-up window is open. Someone can set it up while
/// a session runs.
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 3000 });
/// Connections that are being made, used or ended at the same time. A viewer has one; more are left when it
/// connects again and the one before still waits for the broker.
const AT_ONCE: usize = 3;

/// The broker, as the user's programs reach it.
pub trait Broker: Send + Sync + 'static {
    /// Whether the set-up window is open; None: there is no broker. It can take a few seconds.
    fn window(&self) -> Option<bool>;
    /// A connection of its own, which the broker has accepted. It can take a few seconds.
    fn carry(&self) -> Result<Arc<dyn Link>, End>;
}

/// One thread reads while another writes.
pub trait Link: Send + Sync {
    /// Waits for the next bytes.
    fn read(&self) -> Result<Vec<u8>, End>;
    /// All of it. False: it is broken.
    fn write(&self, bytes: &[u8]) -> bool;
    /// Whoever reads or writes stops, now and later.
    fn close(&self);
}

/// For one session. It ends with this.
pub struct Carrier(Arc<Shared>);

struct Shared {
    broker: Arc<dyn Broker>,
    /// To the viewer. False: the session is over.
    send: Box<dyn Fn(&Outer) -> bool + Send + Sync>,
    state: Mutex<State>,
    over: Condvar,
    threads: AtomicUsize,
}

#[derive(Default)]
struct State {
    relay: Relay,
    /// The pipe of the relay's connection, once it is there.
    pipe: Option<Pipe>,
    over: bool,
}

struct Pipe {
    link: Arc<dyn Link>,
    write: Sender<Vec<u8>>,
    /// Bytes that the broker hasn't taken yet.
    waiting: Arc<AtomicUsize>,
}

impl Carrier {
    pub fn start(broker: Arc<dyn Broker>, send: impl Fn(&Outer) -> bool + Send + Sync + 'static) -> Carrier {
        let s = Arc::new(Shared { broker, send: Box::new(send), state: Mutex::default(), over: Condvar::new(), threads: AtomicUsize::new(0) });
        let looks = s.clone();
        thread::spawn(move || looks.look());
        Carrier(s)
    }

    /// A message of the types that belong here. It never waits for the broker.
    pub fn from_viewer(&self, m: &[u8]) {
        if let Ok(m) = Outer::decode(m) {
            let mut state = self.0.lock();
            let acts = state.relay.from_viewer(m);
            self.0.carry_out(state, acts);
        }
    }
}

impl Drop for Carrier {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.over = true;
        self.0.over.notify_all();
        let acts = state.relay.stop();
        self.0.carry_out(state, acts);
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells the viewer that there is a broker, and again when something about that changes.
    fn look(&self) {
        let mut said = None;
        loop {
            let window = self.broker.window();
            if self.lock().over {
                return;
            }
            if window.is_some() && window != said {
                if !(self.send)(&Outer::Caps { version: VERSION, window: window == Some(true) }) {
                    return;
                }
                said = window;
            }
            let state = self.lock();
            if self.over.wait_timeout_while(state, LOOK, |s| !s.over).unwrap_or_else(PoisonError::into_inner).0.over {
                return;
            }
        }
    }

    /// What is for the viewer goes out last, without the lock: a slow connection must hold nobody up here.
    fn carry_out(self: &Arc<Self>, mut state: MutexGuard<'_, State>, acts: Vec<Do>) -> bool {
        let (mut acts, mut out) = (std::collections::VecDeque::from(acts), vec![]);
        while let Some(a) = acts.pop_front() {
            match a {
                Do::Viewer(m) => out.push(m),
                Do::Connect(c) => {
                    if self.threads.fetch_add(1, Ordering::SeqCst) < AT_ONCE {
                        let s = self.clone();
                        thread::spawn(move || {
                            s.connection(c);
                            s.threads.fetch_sub(1, Ordering::SeqCst);
                        });
                    } else {
                        self.threads.fetch_sub(1, Ordering::SeqCst);
                        acts.extend(state.relay.disconnected(c, End::Busy));
                    }
                }
                Do::Write(bytes) => {
                    let Some(p) = &state.pipe else { continue };
                    // Something is wrong with a broker that takes nothing, or with a viewer that sends so much.
                    if p.waiting.fetch_add(bytes.len(), Ordering::SeqCst) + bytes.len() > MAX_WAITING {
                        acts.extend(state.relay.end(End::Protocol));
                    } else {
                        // It fails when the pipe is broken. Whoever reads there says so.
                        let _ = p.write.send(bytes);
                    }
                }
                Do::Disconnect => {
                    if let Some(p) = state.pipe.take() {
                        p.link.close();
                    }
                }
            }
        }
        drop(state);
        out.iter().all(|m| (self.send)(m))
    }

    /// The whole life of one connection.
    fn connection(self: &Arc<Self>, c: Conn) {
        let link = match self.broker.carry() {
            Ok(l) => l,
            Err(why) => return self.ended(c, why),
        };
        let (write, queue) = channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let mut state = self.lock();
        // The viewer didn't wait for it.
        if !state.relay.is(c) {
            return link.close();
        }
        state.pipe = Some(Pipe { link: link.clone(), write, waiting: waiting.clone() });
        let acts = state.relay.connected(c);
        self.carry_out(state, acts);
        let l = link.clone();
        let writer = thread::spawn(move || writes(&*l, &queue, &waiting));
        let why = loop {
            match link.read() {
                Ok(bytes) => {
                    let mut state = self.lock();
                    let acts = state.relay.from_broker(c, &bytes);
                    if acts.is_empty() || !self.carry_out(state, acts) {
                        break End::Done;
                    }
                }
                Err(why) => break why,
            }
        };
        link.close();
        self.ended(c, why);
        let _ = writer.join();
    }

    fn ended(self: &Arc<Self>, c: Conn, why: End) {
        let mut state = self.lock();
        // Of a newer connection, the pipe is somebody else's.
        if state.relay.is(c) {
            state.pipe = None;
        }
        let acts = state.relay.disconnected(c, why);
        self.carry_out(state, acts);
    }
}

fn writes(link: &dyn Link, queue: &Receiver<Vec<u8>>, waiting: &AtomicUsize) {
    while let Ok(b) = queue.recv() {
        if !link.write(&b) {
            // Then the one that reads stops too.
            return link.close();
        }
        waiting.fetch_sub(b.len(), Ordering::SeqCst);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    /// A broker that sends back what it gets, or doesn't answer.
    #[derive(Default)]
    pub struct Fake {
        pub window: Mutex<Option<bool>>,
        /// `carry` waits while this is locked.
        pub slow: Mutex<()>,
        pub refuses: Mutex<Option<End>>,
        /// It takes nothing.
        pub hangs: std::sync::atomic::AtomicBool,
        pub links: Mutex<Vec<Arc<Echo>>>,
    }

    pub struct Echo {
        back: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
        came: Mutex<mpsc::Receiver<Vec<u8>>>,
        hangs: bool,
    }

    impl Broker for Fake {
        fn window(&self) -> Option<bool> {
            *self.window.lock().unwrap()
        }
        fn carry(&self) -> Result<Arc<dyn Link>, End> {
            drop(self.slow.lock());
            if let Some(e) = *self.refuses.lock().unwrap() {
                return Err(e);
            }
            let (back, came) = mpsc::channel();
            let l = Arc::new(Echo { back: Mutex::new(Some(back)), came: Mutex::new(came), hangs: self.hangs.load(Ordering::SeqCst) });
            self.links.lock().unwrap().push(l.clone());
            Ok(l)
        }
    }

    impl Echo {
        pub fn closed(&self) -> bool {
            self.back.lock().unwrap().is_none()
        }
    }

    impl Link for Echo {
        fn read(&self) -> Result<Vec<u8>, End> {
            self.came.lock().unwrap().recv().map_err(|_| End::Unavailable)
        }
        fn write(&self, bytes: &[u8]) -> bool {
            while self.hangs && !self.closed() {
                thread::sleep(Duration::from_millis(5));
            }
            self.back.lock().unwrap().as_ref().is_some_and(|b| b.send(bytes.to_vec()).is_ok())
        }
        fn close(&self) {
            *self.back.lock().unwrap() = None;
        }
    }

    pub fn wait(what: &str, f: impl Fn() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(20), "no {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    struct Mac {
        c: Option<Carrier>,
        heard: mpsc::Receiver<Outer>,
    }

    impl Mac {
        fn new(b: &Arc<Fake>) -> Mac {
            let (tell, heard) = mpsc::channel();
            let tell = Mutex::new(tell);
            Mac { c: Some(Carrier::start(b.clone(), move |m| tell.lock().unwrap().send(m.clone()).is_ok())), heard }
        }
        fn say(&self, m: Outer) {
            self.c.as_ref().unwrap().from_viewer(&m.encode());
        }
        fn hears(&self) -> Outer {
            self.heard.recv_timeout(Duration::from_secs(20)).expect("an answer")
        }
        fn quiet(&self) {
            assert_eq!(self.heard.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout));
        }
    }

    const A: Conn = Conn(1);
    const B: Conn = Conn(2);

    #[test]
    fn bytes_go_both_ways_and_early_ones_wait() {
        let b = Arc::new(Fake::default());
        let mac = Mac::new(&b);
        let slow = b.slow.lock().unwrap();
        mac.say(Outer::Open(A));
        mac.say(Outer::Data(A, vec![1, 2]));
        mac.say(Outer::Data(A, vec![3]));
        mac.quiet();
        drop(slow);
        assert_eq!(mac.hears(), Outer::Data(A, vec![1, 2, 3]));
        mac.say(Outer::Data(A, vec![4]));
        assert_eq!(mac.hears(), Outer::Data(A, vec![4]));
        b.links.lock().unwrap()[0].close();
        assert_eq!(mac.hears(), Outer::Close(A, End::Unavailable as u8));
        // The next one has nothing of the one before.
        mac.say(Outer::Open(B));
        mac.say(Outer::Data(A, vec![5]));
        mac.say(Outer::Data(B, vec![6]));
        assert_eq!(mac.hears(), Outer::Data(B, vec![6]));
        mac.say(Outer::Close(B, 0));
        wait("end", || b.links.lock().unwrap()[1].closed());
        mac.quiet();
    }

    #[test]
    fn the_viewer_hears_why_there_is_none() {
        let b = Arc::new(Fake::default());
        let mac = Mac::new(&b);
        for (n, why) in [End::Unavailable, End::Versions, End::Busy].into_iter().enumerate() {
            *b.refuses.lock().unwrap() = Some(why);
            mac.say(Outer::Open(Conn(n as u64 + 1)));
            assert_eq!(mac.hears(), Outer::Close(Conn(n as u64 + 1), why as u8));
        }
    }

    /// One that the viewer gave up must not become the current one when the broker answers at last.
    #[test]
    fn a_late_connection_is_closed() {
        let b = Arc::new(Fake::default());
        let mac = Mac::new(&b);
        let slow = b.slow.lock().unwrap();
        mac.say(Outer::Open(A));
        mac.say(Outer::Open(B));
        mac.say(Outer::Data(B, vec![2]));
        drop(slow);
        assert_eq!(mac.hears(), Outer::Data(B, vec![2]));
        wait("two connections", || b.links.lock().unwrap().len() == 2);
        wait("end of the first", || b.links.lock().unwrap().iter().filter(|l| l.closed()).count() == 1);
        mac.say(Outer::Data(B, vec![3]));
        assert_eq!(mac.hears(), Outer::Data(B, vec![3]));
    }

    #[test]
    fn a_viewer_that_never_stops_connecting_gets_no_more_threads() {
        let b = Arc::new(Fake::default());
        let mac = Mac::new(&b);
        let slow = b.slow.lock().unwrap();
        for n in 1..=AT_ONCE as u64 {
            mac.say(Outer::Open(Conn(n)));
        }
        mac.quiet();
        for n in AT_ONCE as u64 + 1..100 {
            mac.say(Outer::Open(Conn(n)));
            assert_eq!(mac.hears(), Outer::Close(Conn(n), End::Busy as u8));
        }
        drop(slow);
        wait("end of all", || mac.c.as_ref().unwrap().0.threads.load(Ordering::SeqCst) == 0);
        mac.say(Outer::Open(Conn(100)));
        mac.say(Outer::Data(Conn(100), vec![1]));
        assert_eq!(mac.hears(), Outer::Data(Conn(100), vec![1]));
    }

    /// Its keys and clicks for the desktop come through the same thread.
    #[test]
    fn a_broker_that_takes_nothing_holds_nobody_up() {
        let b = Arc::new(Fake::default());
        b.hangs.store(true, Ordering::SeqCst);
        let mac = Mac::new(&b);
        mac.say(Outer::Open(A));
        wait("connection", || mac.c.as_ref().unwrap().0.lock().pipe.is_some());
        let start = Instant::now();
        for _ in 0..5 {
            mac.say(Outer::Data(A, vec![0; 65536]));
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(mac.hears(), Outer::Close(A, End::Protocol as u8));
        assert!(b.links.lock().unwrap()[0].closed());
    }

    #[test]
    fn the_viewer_hears_of_the_broker_and_its_window_when_that_changes() {
        let b = Arc::new(Fake::default());
        let mac = Mac::new(&b);
        mac.quiet();
        *b.window.lock().unwrap() = Some(false);
        assert_eq!(mac.hears(), Outer::Caps { version: VERSION, window: false });
        *b.window.lock().unwrap() = Some(true);
        assert_eq!(mac.hears(), Outer::Caps { version: VERSION, window: true });
        // Gone for a moment, as when its service starts again: nothing new.
        *b.window.lock().unwrap() = None;
        mac.quiet();
    }

    #[test]
    fn everything_ends_with_the_session() {
        let b = Arc::new(Fake::default());
        let mut mac = Mac::new(&b);
        mac.say(Outer::Open(A));
        mac.say(Outer::Data(A, vec![1]));
        assert_eq!(mac.hears(), Outer::Data(A, vec![1]));
        mac.c = None;
        assert!(b.links.lock().unwrap()[0].closed());
        // All its threads are gone, and with them the way to the viewer.
        assert_eq!(mac.heard.recv_timeout(Duration::from_secs(20)), Err(mpsc::RecvTimeoutError::Disconnected));
    }
}

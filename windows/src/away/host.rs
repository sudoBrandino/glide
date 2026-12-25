//! The host's side: waits at the meeting point for its paired viewers' calls (docs/AWAY_PROTOCOL.md §5).
use super::carrier::Carrier;
use super::keys::{random16, Box32, Pair, Random, Status};
use super::line::{Line, NoLine, OnRing};
use super::link::Link;
use crate::identity::Identity;
use crate::util::StopFlag;
use std::collections::{HashMap, VecDeque};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

type Key = [u8; 32];

/// What the host does for the agent.
pub struct Hooks {
    /// The server in use, asked every few seconds.
    pub link: Box<dyn Fn() -> Option<Link> + Send + Sync>,
    /// The paired viewers' keys, while connections are accepted; empty otherwise.
    pub viewers: Box<dyn Fn() -> Vec<Key> + Send + Sync>,
    /// A viewer has called: run its session. On its own thread.
    pub session: Box<dyn Fn(TcpStream, Arc<Carrier>, Key) + Send + Sync>,
    /// `state` has changed.
    pub changed: Box<dyn Fn() + Send + Sync>,
}

/// For the settings page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Reach {
    /// No server.
    #[default]
    Off,
    /// A server is set, but nobody is paired or connections are off.
    NotNeeded,
    Connecting,
    /// Paired computers can call.
    Ready,
    /// Tries again by itself.
    Failed(NoLine),
}

impl Reach {
    /// None = no server.
    pub fn in_words(&self) -> Option<crate::ipc::AwayStatus> {
        let text = match self {
            Reach::Off => return None,
            Reach::NotNeeded => "It is used once a computer is paired.".into(),
            Reach::Connecting => "Connecting to the server…".into(),
            Reach::Ready => "Paired computers can reach this one from anywhere.".into(),
            Reach::Failed(e) => format!("Not reachable from anywhere right now: {e}."),
        };
        Some(crate::ipc::AwayStatus { ready: *self == Reach::Ready, text })
    }
}

const LOOK: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// The link's key is wrong: that only changes when somebody changes the server.
const KEY_WAIT: Duration = Duration::from_secs(300);
const REMEMBERED: usize = 256;
const RINGS_A_MINUTE: f64 = 60.0;
const ANSWERS: f64 = 6.0;
const ANSWER_EVERY: f64 = 5.0;
const TUNNELS: usize = 4;
const TUNNELS_NOT_AWAKE: usize = 2;
/// Of one viewer, so that others always find a place.
const TUNNELS_EACH: usize = 3;
/// How often a call looks whether its server is still in use.
const STILL: Duration = Duration::from_secs(1);

/// So many at once, and then so many per second.
struct Allowance {
    left: f64,
    at: Instant,
}

impl Allowance {
    fn new(now: Instant, most: f64) -> Allowance {
        Allowance { left: most, at: now }
    }
    fn take(&mut self, now: Instant, most: f64, per_second: f64) -> bool {
        self.left = most.min(self.left + now.saturating_duration_since(self.at).as_secs_f64() * per_second);
        self.at = now;
        let ok = self.left >= 1.0;
        self.left -= f64::from(u8::from(ok));
        ok
    }
}

/// Which rings are opened and answered: the server isn't trusted, and may repeat or invent them.
struct Doorman {
    opened: Allowance,
    answers: HashMap<Key, Allowance>,
    seen: VecDeque<Random>,
}

impl Doorman {
    fn new(now: Instant) -> Doorman {
        Doorman { opened: Allowance::new(now, RINGS_A_MINUTE), answers: HashMap::new(), seen: VecDeque::new() }
    }

    /// The ring's random number, if this ring gets an answer. The viewer's own share comes first, so that one
    /// viewer can't use up what all have together.
    fn ring(&mut self, now: Instant, viewer: &Key, pair: &Pair, at: &Box32, sealed: &[u8]) -> Option<Random> {
        if !self.answers.entry(*viewer).or_insert_with(|| Allowance::new(now, ANSWERS)).take(now, ANSWERS, 1.0 / ANSWER_EVERY)
            || !self.opened.take(now, RINGS_A_MINUTE, RINGS_A_MINUTE / 60.0)
        {
            return None;
        }
        let n_v = pair.open_ring(at, sealed)?;
        if self.seen.contains(&n_v) {
            return None;
        }
        if self.seen.len() == REMEMBERED {
            self.seen.pop_front();
        }
        self.seen.push_back(n_v);
        Some(n_v)
    }
}

pub struct Agent {
    identity: Arc<Identity>,
    hooks: Hooks,
    reach: Mutex<Reach>,
    doorman: Mutex<Doorman>,
    tunnels: Mutex<Vec<(Key, Link, Weak<Carrier>)>>,
    asked: AtomicBool,
    /// Nudged when there is something to look at.
    stop: Arc<StopFlag>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The boxes where this host waits: one for each paired viewer.
type Boxes = HashMap<Box32, (Key, Arc<Pair>)>;

impl Agent {
    pub fn start(identity: Arc<Identity>, hooks: Hooks) -> std::io::Result<Arc<Agent>> {
        let a = Arc::new(Agent {
            identity,
            hooks,
            reach: Mutex::default(),
            doorman: Mutex::new(Doorman::new(Instant::now())),
            tunnels: Mutex::default(),
            asked: AtomicBool::new(false),
            stop: StopFlag::new(),
        });
        let me = a.clone();
        thread::Builder::new().name("glide-away-host".into()).spawn(move || me.run())?;
        Ok(a)
    }

    pub fn reach(&self) -> Reach {
        lock(&self.reach).clone()
    }

    /// Something that the hooks say may have changed: asks now. Calls through a server that isn't used any more end.
    pub fn look(&self) {
        self.asked.store(true, Ordering::SeqCst);
        self.stop.nudge();
    }

    pub fn stop(&self) {
        self.stop.stop();
    }

    fn now_is(&self, r: Reach) {
        let was = std::mem::replace(&mut *lock(&self.reach), r.clone());
        if was != r {
            (self.hooks.changed)();
        }
    }

    /// The pair secrets are kept: each costs a key agreement.
    fn boxes(&self, link: &Link, viewers: &[Key], known: &mut HashMap<Key, Option<Arc<Pair>>>) -> Boxes {
        known.retain(|k, _| viewers.contains(k));
        let one = |k: &Key| {
            let pair = known.entry(*k).or_insert_with(|| Pair::host(&self.identity, k).map(Arc::new)).clone()?;
            Some((pair.box_at(&link.origin()), (*k, pair)))
        };
        viewers.iter().take(super::wire::MAX_BOXES).filter_map(one).collect()
    }

    fn run(self: Arc<Self>) {
        let mut known = HashMap::new();
        let mut wait = Duration::from_secs(1);
        while !self.stop.is_stopped() {
            let link = (self.hooks.link)();
            let viewers = if link.is_some() { (self.hooks.viewers)() } else { Vec::new() };
            let idle = if link.is_some() { Reach::NotNeeded } else { Reach::Off };
            let Some(link) = link.filter(|_| !viewers.is_empty()) else {
                self.now_is(idle);
                wait = Duration::from_secs(1);
                self.stop.nap(LOOK);
                continue;
            };
            if !matches!(self.reach(), Reach::Failed(_)) {
                self.now_is(Reach::Connecting);
            }
            let boxes: Arc<Mutex<Boxes>> = Arc::new(Mutex::new(self.boxes(&link, &viewers, &mut known)));
            let on_ring: OnRing = {
                let (me, boxes, link) = (Arc::downgrade(&self), boxes.clone(), link.clone());
                Box::new(move |line, call, at, sealed| {
                    let found = lock(&boxes).get(at).cloned();
                    if let (Some(me), Some((key, pair))) = (me.upgrade(), found) {
                        me.ring(&link, line, call, at, sealed, key, &pair);
                    } else {
                        line.refuse(call);
                    }
                })
            };
            let since = Instant::now();
            let failed = match Line::open(&link, Some(on_ring)) {
                Ok(line) => {
                    line.wait_in(&lock(&boxes).keys().copied().collect::<Vec<_>>());
                    crate::host::log(&format!("away: waiting for paired computers at {}", link.name()));
                    self.now_is(Reach::Ready);
                    self.watch(&line, &link, viewers, &boxes, &mut known);
                    line.close_after_the_rest();
                    NoLine::Network("the connection ended".into())
                }
                Err(e) => e,
            };
            if self.stop.is_stopped() || (self.hooks.link)().as_ref() != Some(&link) {
                wait = Duration::from_secs(1);
                continue;
            }
            if since.elapsed() > 2 * LONGEST_WAIT {
                wait = Duration::from_secs(1);
            }
            let pause = if failed == NoLine::Key { KEY_WAIT } else { wait };
            if self.reach() != Reach::Failed(failed.clone()) {
                crate::host::log(&format!("away: {}: {failed}; trying again", link.name()));
            }
            self.now_is(Reach::Failed(failed));
            wait = (wait * 2).min(LONGEST_WAIT);
            // Not all computers at the same moment after the server was restarted.
            let spread = 0.8 + 0.4 * f64::from(random16()[0]) / 255.0;
            let until = Instant::now() + pause.mul_f64(spread);
            while Instant::now() < until && self.stop.nap(LOOK.min(until - Instant::now())) && (self.hooks.link)().as_ref() == Some(&link) {}
        }
        self.now_is(Reach::Off);
    }

    /// Returns when the connection has ended or isn't wanted any more.
    fn watch(&self, line: &Arc<Line>, link: &Link, mut viewers: Vec<Key>, boxes: &Mutex<Boxes>, known: &mut HashMap<Key, Option<Arc<Pair>>>) {
        let mut looked = Instant::now();
        while !line.gone().is_stopped() && !self.stop.is_stopped() {
            // The short step is for a connection that ended.
            self.stop.nap(Duration::from_millis(500));
            if !self.asked.swap(false, Ordering::SeqCst) && looked.elapsed() < LOOK / 2 {
                continue;
            }
            looked = Instant::now();
            if (self.hooks.link)().as_ref() != Some(link) {
                // While the way through the server is there to say goodbye. `end_with` finds the others.
                lock(&self.tunnels).iter().filter(|t| t.1 == *link).filter_map(|t| t.2.upgrade()).for_each(|t| t.close());
                return;
            }
            let now = (self.hooks.viewers)();
            if now.is_empty() {
                return;
            }
            if now != viewers {
                viewers = now;
                let new = self.boxes(link, &viewers, known);
                line.wait_in(&new.keys().copied().collect::<Vec<_>>());
                *lock(boxes) = new;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ring(self: &Arc<Self>, link: &Link, line: &Arc<Line>, call: u32, at: &Box32, sealed: &[u8], viewer: Key, pair: &Pair) {
        let Some(n_v) = lock(&self.doorman).ring(Instant::now(), &viewer, pair, at, sealed) else { return line.refuse(call) };
        let answer = |s: Status, n_h: &Random| line.answer(call, &pair.seal_answer(at, &n_v, s, n_h));
        let no = |s: Status| {
            answer(s, &[0; 16]);
            line.refuse(call);
        };
        let mut tunnels = lock(&self.tunnels);
        tunnels.retain(|(_, _, t)| t.upgrade().is_some_and(|t| !t.is_over()));
        // Who calls again has given up the call that still waits.
        tunnels.retain(|(k, _, t)| {
            let old = t.upgrade().filter(|t| *k == viewer && !t.awake());
            old.as_ref().inspect(|t| t.close());
            old.is_none()
        });
        let asleep = tunnels.iter().filter(|(_, _, t)| t.upgrade().is_some_and(|t| !t.awake())).count();
        let own = tunnels.iter().filter(|(k, _, _)| *k == viewer).count();
        if tunnels.len() >= TUNNELS || asleep >= TUNNELS_NOT_AWAKE || own >= TUNNELS_EACH {
            return no(Status::Busy);
        }
        if !(self.hooks.viewers)().contains(&viewer) || (self.hooks.link)().as_ref() != Some(link) {
            return no(Status::NotNow);
        }
        let n_h = random16();
        let started = Carrier::start(line.clone(), call, false, &pair.tunnel(&n_v, &n_h)).and_then(|(app, carrier)| {
            self.end_with(link, &carrier).inspect_err(|_| carrier.close())?;
            let (me, c) = (self.clone(), carrier.clone());
            thread::Builder::new().name("glide-away-session".into()).spawn(move || (me.hooks.session)(app, c, viewer)).inspect_err(|_| carrier.close())?;
            Ok(carrier)
        });
        match started {
            Ok(carrier) => {
                tunnels.push((viewer, link.clone(), Arc::downgrade(&carrier)));
                line.take(call, carrier);
                answer(Status::Yes, &n_h);
            }
            Err(e) => {
                crate::host::log(&format!("away: a paired computer called, but its connection couldn't start: {e}"));
                no(Status::Busy);
            }
        }
    }

    /// Ends the call when `link` is turned off or replaced, also while it runs directly between the two.
    fn end_with(self: &Arc<Self>, link: &Link, carrier: &Arc<Carrier>) -> std::io::Result<()> {
        let (me, link, carrier) = (self.clone(), link.clone(), carrier.clone());
        let watch = move || {
            while carrier.wait_for_the_end(STILL) {
                if (me.hooks.link)().as_ref() != Some(&link) {
                    crate::host::log(&format!("away: {} isn't used any more; the connection from there ends", link.name()));
                    return carrier.close();
                }
            }
        };
        thread::Builder::new().name("glide-away-still".into()).spawn(watch).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rings_are_rationed() {
        let (host, viewer, other) = (Identity::generate(), Identity::generate(), Identity::generate());
        let (hv, ho) = (Pair::host(&host, &viewer.public()).unwrap(), Pair::host(&host, &other.public()).unwrap());
        let v = Pair::viewer(&viewer, &host.public()).unwrap();
        let o = Pair::viewer(&other, &host.public()).unwrap();
        let at = v.box_at("a:443");
        let t = Instant::now();
        let mut d = Doorman::new(t);
        let first = v.seal_ring(&at, &[1; 16]);
        assert_eq!(d.ring(t, &viewer.public(), &hv, &at, &first), Some([1; 16]));
        assert_eq!(d.ring(t, &viewer.public(), &hv, &at, &first), None, "a repeated ring");
        assert_eq!(d.ring(t, &viewer.public(), &hv, &at, &v.seal_ring(&at, &[1; 16])), None, "sealed again");
        let mut ring = |t, n: u8| d.ring(t, &viewer.public(), &hv, &at, &v.seal_ring(&at, &[n; 16])).is_some();
        assert_eq!((2..200).filter(|n| ring(t, *n)).count(), 3, "six at once, and these three count too");
        assert!(ring(t + Duration::from_secs(6), 200) && !ring(t + Duration::from_secs(6), 201));
        assert_eq!(d.seen.len(), 5);
        // However much one viewer rings, another one has its whole share.
        let theirs = o.box_at("a:443");
        let mut ring = |n: u8| d.ring(t, &other.public(), &ho, &theirs, &o.seal_ring(&theirs, &[n; 16])).is_some();
        assert_eq!((210..250).filter(|n| ring(*n)).count(), 6);
        // All together can't make the host open more than so many.
        let mut d = Doorman::new(t);
        let mut ring = |n: u8| d.ring(t, &[n; 32], &hv, &at, &v.seal_ring(&at, &[n; 16])).is_some();
        assert_eq!((0..200).filter(|n| ring(*n)).count(), 60);
    }
}

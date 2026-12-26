//! Who is connected, who waits where, and the calls between them (docs/AWAY_PROTOCOL.md §3.2). All of it is in
//! memory and gone with the connection. No sockets here: messages go to each connection's `Outbox`.
use crate::config::Limits;
use crate::limits::{owner, Bucket, Buckets};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const MAX_MESSAGE: usize = 16 * 1024;
const MAX_SEALED: usize = 512;
const MAX_PACKET: usize = 1200;
const MAX_BOXES: usize = 64;
/// What a waiting message takes besides its bytes, about.
const EXTRA: usize = 64;
/// So many refused rings a minute, then the connection is closed. Nobody honest comes near that.
const REFUSALS: f64 = 30.0;
/// `Data` that waits for a slow receiver; more is dropped, as a router would.
const QUEUE: usize = 512 * 1024;
/// What a call may carry each way on a server that doesn't relay: enough to swap addresses.
const INTRODUCTION: u64 = 64 * 1024;
const ANSWER_WITHIN: Duration = Duration::from_secs(15);

type Box32 = [u8; 32];

/// The reasons in `End`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum End {
    Nobody = 1,
    TooMany = 2,
    Left = 3,
    Limit = 4,
}

/// Why the connection is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Out {
    /// A message that breaks the protocol.
    Malformed,
    /// It keeps ringing although it was told that these are too many.
    TooMany,
}
use Out::Malformed;

/// Messages on their way to one connection.
#[derive(Clone)]
pub struct Outbox {
    to: mpsc::UnboundedSender<Vec<u8>>,
    waiting: Arc<AtomicUsize>,
}

/// The other end of an `Outbox`.
pub struct Inbox {
    from: mpsc::UnboundedReceiver<Vec<u8>>,
    waiting: Arc<AtomicUsize>,
}

pub fn outbox() -> (Outbox, Inbox) {
    let (to, from) = mpsc::unbounded_channel();
    let waiting = Arc::new(AtomicUsize::new(0));
    (Outbox { to, waiting: waiting.clone() }, Inbox { from, waiting })
}

impl Outbox {
    fn send(&self, msg: Vec<u8>, most: usize) -> bool {
        let size = msg.len() + EXTRA;
        if self.waiting.load(Ordering::Relaxed) + size > most {
            return false;
        }
        self.waiting.fetch_add(size, Ordering::Relaxed);
        self.to.send(msg).is_ok()
    }
    /// For everything but `Data`. Calls and rings are limited, so these never pile up on an honest receiver.
    fn tell(&self, msg: Vec<u8>) {
        self.send(msg, 2 * QUEUE);
    }
}

impl Inbox {
    pub async fn next(&mut self) -> Option<Vec<u8>> {
        let m = self.from.recv().await;
        self.taken(m)
    }
    /// One that is there already.
    pub fn more(&mut self) -> Option<Vec<u8>> {
        let m = self.from.try_recv().ok();
        self.taken(m)
    }
    fn taken(&self, m: Option<Vec<u8>>) -> Option<Vec<u8>> {
        self.waiting.fetch_sub(m.as_ref().map_or(0, |m| m.len() + EXTRA), Ordering::Relaxed);
        m
    }
}

struct Conn {
    ip: IpAddr,
    key: usize,
    out: Outbox,
    boxes: Vec<Box32>,
    /// By this connection's number for the call.
    calls: HashMap<u32, u64>,
    rings: Bucket,
    refused: Bucket,
    next_call: u32,
}

struct Call {
    /// The viewer's connection and the host's, each with its number for the call.
    ends: [(u64, u32); 2],
    /// Where it rang.
    at: Box32,
    answered: bool,
    since: Instant,
    speed: [Bucket; 2],
    carried: [u64; 2],
    /// Whose daily allowance it uses: the viewer's key.
    key: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub connections: usize,
    pub calls: usize,
    /// Since the last look.
    pub rings: u64,
    pub bytes: u64,
}

pub struct Hub {
    limits: Limits,
    relay: bool,
    stun: Vec<String>,
    conns: HashMap<u64, Conn>,
    boxes: HashMap<Box32, u64>,
    calls: HashMap<u64, Call>,
    next: u64,
    rings: Buckets<IpAddr>,
    total: Bucket,
    days: Vec<Bucket>,
    seen: Counts,
}

impl Hub {
    pub fn new(now: Instant, limits: Limits, relay: bool, stun: Vec<String>, keys: usize) -> Hub {
        let day = limits.gigabytes_per_key_and_day as f64 * 1e9;
        Hub {
            relay,
            stun,
            conns: HashMap::new(),
            boxes: HashMap::new(),
            calls: HashMap::new(),
            next: 0,
            rings: Buckets::new(now, limits.rings_per_address),
            total: Bucket::mbit(now, limits.total_mbit),
            days: vec![Bucket::new(now, day / 86400.0, day); keys],
            seen: Counts::default(),
            limits,
        }
    }

    pub fn join(&mut self, now: Instant, ip: IpAddr, key: usize, out: Outbox) -> u64 {
        let kbps = self.limits.call_mbit * 1000;
        let mut hello = vec![0x10, 1, u8::from(self.relay)];
        hello.extend(kbps.to_le_bytes());
        hello.push(self.stun.len() as u8);
        for s in &self.stun {
            hello.extend((s.len() as u16).to_le_bytes());
            hello.extend(s.as_bytes());
        }
        out.tell(hello);
        let n = f64::from(self.limits.rings_per_connection);
        let conn = Conn { ip: owner(ip), key, out, boxes: Vec::new(), calls: HashMap::new(), rings: Bucket::new(now, n / 60.0, n), refused: Bucket::new(now, REFUSALS / 60.0, REFUSALS), next_call: 0 };
        self.next += 1;
        self.conns.insert(self.next, conn);
        self.next
    }

    pub fn leave(&mut self, id: u64) {
        let Some(c) = self.conns.remove(&id) else { return };
        for b in &c.boxes {
            if self.boxes.get(b) == Some(&id) {
                self.boxes.remove(b);
            }
        }
        for call in c.calls.into_values() {
            self.hang_up(call, End::Left, Some(id));
        }
    }

    /// Ends a call and tells both sides, except the one that already knows.
    fn hang_up(&mut self, call: u64, why: End, not: Option<u64>) {
        let Some(c) = self.calls.remove(&call) else { return };
        for (conn, number) in c.ends {
            if let Some(conn) = self.conns.get_mut(&conn).filter(|_| Some(conn) != not) {
                conn.calls.remove(&number);
                conn.out.tell(end(number, why));
            }
        }
    }

    pub fn message(&mut self, now: Instant, id: u64, msg: &[u8]) -> Result<(), Out> {
        let (&kind, rest) = msg.split_first().ok_or(Malformed)?;
        if kind == 0x01 {
            return self.wait(id, rest);
        }
        let (call, rest) = rest.split_first_chunk::<4>().ok_or(Malformed)?;
        let number = u32::from_le_bytes(*call);
        match kind {
            0x02 => {
                let (at, sealed) = rest.split_first_chunk::<32>().ok_or(Malformed)?;
                if !(1..=MAX_SEALED).contains(&sealed.len()) || self.conns.get(&id).ok_or(Malformed)?.calls.contains_key(&number) {
                    return Err(Malformed);
                }
                if let Err(why) = self.ring(now, id, number, at, sealed) {
                    let conn = self.conns.get_mut(&id).ok_or(Malformed)?;
                    if why == End::TooMany && !conn.refused.take(now, 1.0) {
                        return Err(Out::TooMany);
                    }
                    conn.out.tell(end(number, why));
                }
                Ok(())
            }
            0x03 if (1..=MAX_SEALED).contains(&rest.len()) => {
                self.pass(now, id, number, 0x03, rest);
                Ok(())
            }
            0x04 if whole_packets(rest) => {
                self.pass(now, id, number, 0x04, rest);
                Ok(())
            }
            0x05 if rest.len() == 1 => {
                if let Some(call) = self.conns.get_mut(&id).and_then(|c| c.calls.remove(&number)) {
                    self.hang_up(call, End::Left, Some(id));
                }
                Ok(())
            }
            _ => Err(Malformed),
        }
    }

    fn wait(&mut self, id: u64, list: &[u8]) -> Result<(), Out> {
        let (&n, list) = list.split_first().ok_or(Malformed)?;
        let (boxes, rest) = list.as_chunks::<32>();
        if usize::from(n) > MAX_BOXES || boxes.len() != usize::from(n) || !rest.is_empty() {
            return Err(Malformed);
        }
        let conn = self.conns.get_mut(&id).ok_or(Malformed)?;
        for old in std::mem::replace(&mut conn.boxes, boxes.to_vec()) {
            if self.boxes.get(&old) == Some(&id) && !boxes.contains(&old) {
                self.boxes.remove(&old);
            }
        }
        // Whoever called there isn't expected any more.
        let mine = conn.calls.values().filter(|n| self.calls.get(n).is_some_and(|c| c.ends[1].0 == id && !boxes.contains(&c.at)));
        let over: Vec<u64> = mine.copied().collect();
        self.boxes.extend(boxes.iter().map(|b| (*b, id)));
        over.into_iter().for_each(|c| self.hang_up(c, End::Left, None));
        Ok(())
    }

    fn ring(&mut self, now: Instant, id: u64, number: u32, at: &Box32, sealed: &[u8]) -> Result<(), End> {
        self.seen.rings += 1;
        let most = self.limits.calls_per_connection;
        let conn = self.conns.get_mut(&id).ok_or(End::Left)?;
        if !conn.rings.take(now, 1.0) || !self.rings.take(now, conn.ip) || conn.calls.len() >= most {
            return Err(End::TooMany);
        }
        let key = conn.key;
        // Its own box counts as nobody's.
        let host_id = *self.boxes.get(at).filter(|h| **h != id).ok_or(End::Nobody)?;
        let host = self.conns.get_mut(&host_id).ok_or(End::Nobody)?;
        if host.calls.len() >= most {
            return Err(End::TooMany);
        }
        // Away from the small numbers that the apps pick for their own calls.
        let theirs = loop {
            host.next_call = host.next_call.wrapping_add(1);
            let n = host.next_call | 1 << 31;
            if !host.calls.contains_key(&n) {
                break n;
            }
        };
        self.next += 1;
        host.calls.insert(theirs, self.next);
        host.out.tell([&[0x02][..], &theirs.to_le_bytes(), at, sealed].concat());
        self.conns.get_mut(&id).ok_or(End::Left)?.calls.insert(number, self.next);
        let speed = Bucket::mbit(now, self.limits.call_mbit);
        let call = Call { ends: [(id, number), (host_id, theirs)], at: *at, answered: false, since: now, speed: [speed.clone(), speed], carried: [0; 2], key };
        self.calls.insert(self.next, call);
        Ok(())
    }

    /// `Answer` and `Data`: on to the other side. A call that has just ended is no error.
    fn pass(&mut self, now: Instant, id: u64, number: u32, kind: u8, body: &[u8]) {
        let Some(&call_id) = self.conns.get(&id).and_then(|c| c.calls.get(&number)) else { return };
        let call = self.calls.get_mut(&call_id).expect("listed by its connection");
        let side = usize::from(call.ends[0] != (id, number));
        let (to, their_number) = call.ends[1 - side];
        if kind == 0x03 {
            // Only the host answers, and once.
            if side == 0 || call.answered {
                return;
            }
            call.answered = true;
        } else {
            if !call.answered {
                return;
            }
            let n = body.len() as f64;
            if !self.relay && call.carried[side] + body.len() as u64 > INTRODUCTION {
                return;
            }
            // What is dropped here doesn't count towards the day.
            if !call.speed[side].has(now, n) || !self.total.has(now, n) {
                return;
            }
            if !self.days[call.key].take(now, n) {
                return self.hang_up(call_id, End::Limit, None);
            }
            self.total.take(now, n);
            call.speed[side].take(now, n);
            call.carried[side] += body.len() as u64;
            self.seen.bytes += body.len() as u64;
        }
        let msg = [&[kind][..], &their_number.to_le_bytes(), body].concat();
        if let Some(c) = self.conns.get(&to) {
            c.out.send(msg, if kind == 0x04 { QUEUE } else { 2 * QUEUE });
        }
    }

    /// Every few seconds: ends calls that nobody answered or that went on for too long.
    pub fn tick(&mut self, now: Instant) {
        let longest = Duration::from_secs(self.limits.call_hours * 3600);
        let over = |c: &Call| {
            let age = now.saturating_duration_since(c.since);
            if !c.answered && age > ANSWER_WITHIN {
                Some(End::Left)
            } else {
                (age > longest).then_some(End::Limit)
            }
        };
        let list: Vec<_> = self.calls.iter().filter_map(|(id, c)| Some((*id, over(c)?))).collect();
        list.into_iter().for_each(|(id, why)| self.hang_up(id, why, None));
    }

    pub fn counts(&mut self) -> Counts {
        let c = Counts { connections: self.conns.len(), calls: self.calls.len(), ..self.seen };
        self.seen = Counts::default();
        c
    }
}

fn end(call: u32, why: End) -> Vec<u8> {
    [&[0x05][..], &call.to_le_bytes(), &[why as u8]].concat()
}

/// One or more (`u16 length`, packet), and nothing else.
fn whole_packets(mut b: &[u8]) -> bool {
    if b.is_empty() {
        return false;
    }
    while let Some((n, rest)) = b.split_first_chunk::<2>() {
        let n = usize::from(u16::from_le_bytes(*n));
        if n == 0 || n > MAX_PACKET || rest.len() < n {
            return false;
        }
        b = &rest[n..];
    }
    b.is_empty()
}

#[cfg(test)]
mod fuzz;

#[cfg(test)]
mod tests {
    use super::*;

    struct World {
        hub: Hub,
        now: Instant,
    }

    fn world(change: impl FnOnce(&mut Limits), relay: bool) -> World {
        let mut l = Limits::default();
        change(&mut l);
        let now = Instant::now();
        World { hub: Hub::new(now, l, relay, vec!["a:1".into()], 2), now }
    }
    impl World {
        fn join(&mut self, ip: [u8; 4]) -> (u64, Inbox) {
            let (out, mut inbox) = outbox();
            let id = self.hub.join(self.now, ip.into(), 0, out);
            assert_eq!(inbox.more().unwrap()[0], 0x10);
            (id, inbox)
        }
        fn say(&mut self, id: u64, msg: &[&[u8]]) -> Result<(), Out> {
            self.hub.message(self.now, id, &msg.concat())
        }
        /// A host that waits in box 7, a viewer, and an answered call: the viewer's number is 1.
        fn call(&mut self) -> ((u64, Inbox), (u64, Inbox), u32) {
            let (mut h, mut v) = (self.join([1, 1, 1, 1]), self.join([2, 2, 2, 2]));
            self.say(h.0, &[&[1, 1], &[7; 32]]).unwrap();
            self.say(v.0, &[&[2, 1, 0, 0, 0], &[7; 32], b"ring"]).unwrap();
            let ring = h.1.more().unwrap();
            assert_eq!((ring[0], &ring[5..37], &ring[37..]), (2, &[7u8; 32][..], &b"ring"[..]));
            let n = u32::from_le_bytes(ring[1..5].try_into().unwrap());
            self.say(h.0, &[&[3], &n.to_le_bytes(), b"yes"]).unwrap();
            assert_eq!(v.1.more().unwrap(), [&[3, 1, 0, 0, 0][..], b"yes"].concat());
            (h, v, n)
        }
    }

    #[test]
    fn a_call() {
        let mut w = world(|_| {}, true);
        let (mut h, mut v, n) = w.call();
        w.say(v.0, &[&[4, 1, 0, 0, 0, 2, 0], b"hi"]).unwrap();
        assert_eq!(h.1.more().unwrap(), [&[4][..], &n.to_le_bytes(), &[2, 0], b"hi"].concat());
        w.say(h.0, &[&[4], &n.to_le_bytes(), &[1, 0, 9]]).unwrap();
        assert_eq!(v.1.more().unwrap(), [4, 1, 0, 0, 0, 1, 0, 9]);
        // A second answer goes nowhere, nor does one from the viewer.
        w.say(h.0, &[&[3], &n.to_le_bytes(), b"no"]).unwrap();
        w.say(v.0, &[&[3, 1, 0, 0, 0], b"no"]).unwrap();
        assert!(v.1.more().is_none() && h.1.more().is_none());
        w.say(v.0, &[&[5, 1, 0, 0, 0, 3]]).unwrap();
        assert_eq!(h.1.more().unwrap(), [&[5][..], &n.to_le_bytes(), &[3]].concat());
        w.say(h.0, &[&[4], &n.to_le_bytes(), &[1, 0, 9]]).unwrap();
        assert!(v.1.more().is_none(), "over");
        assert_eq!(w.hub.counts(), Counts { connections: 2, calls: 0, rings: 1, bytes: 7 });
        assert!(w.hub.conns.values().all(|c| c.calls.is_empty()));
    }

    #[test]
    fn nobody_there_and_not_allowed_look_the_same() {
        let mut w = world(|_| {}, true);
        let (h, mut v) = (w.join([1, 1, 1, 1]), w.join([2, 2, 2, 2]));
        w.say(h.0, &[&[1, 1], &[7; 32]]).unwrap();
        w.say(v.0, &[&[2, 1, 0, 0, 0], &[8; 32], b"ring"]).unwrap();
        assert_eq!(v.1.more().unwrap(), [5, 1, 0, 0, 0, 1]);
        w.say(h.0, &[&[1, 0]]).unwrap();
        w.say(v.0, &[&[2, 1, 0, 0, 0], &[7; 32], b"ring"]).unwrap();
        assert_eq!(v.1.more().unwrap(), [5, 1, 0, 0, 0, 1], "it stopped waiting");
        // Data before an answer isn't passed on.
        w.say(h.0, &[&[1, 1], &[7; 32]]).unwrap();
        w.say(v.0, &[&[2, 1, 0, 0, 0], &[7; 32], b"ring"]).unwrap();
        w.say(v.0, &[&[4, 1, 0, 0, 0, 1, 0, 9]]).unwrap();
        let mut h = h;
        assert_eq!((h.1.more().unwrap()[0], h.1.more()), (2, None));
    }

    #[test]
    fn leaving_and_coming_back() {
        let mut w = world(|_| {}, true);
        let (h, mut v, _) = w.call();
        let again = w.join([1, 1, 1, 1]);
        w.say(again.0, &[&[1, 1], &[7; 32]]).unwrap();
        w.hub.leave(h.0);
        assert_eq!(v.1.more().unwrap(), [5, 1, 0, 0, 0, 3]);
        let mut again = again;
        w.say(v.0, &[&[2, 2, 0, 0, 0], &[7; 32], b"ring"]).unwrap();
        assert_eq!(again.1.more().unwrap()[0], 2, "the newer connection kept the box");
        w.hub.leave(again.0);
        w.hub.leave(v.0);
        assert!(w.hub.boxes.is_empty() && w.hub.calls.is_empty() && w.hub.conns.is_empty());
    }

    #[test]
    fn limits_hold() {
        let mut w = world(|l| (l.calls_per_connection, l.rings_per_connection, l.rings_per_address) = (2, 5, 7), true);
        let (h, mut v, _) = w.call();
        let ring = |w: &mut World, v: &mut (u64, Inbox), n: u8| {
            w.say(v.0, &[&[2, n, 0, 0, 0], &[7; 32], b"ring"]).unwrap();
            v.1.more().map(|m| m[5])
        };
        assert_eq!(ring(&mut w, &mut v, 2), None);
        assert_eq!(ring(&mut w, &mut v, 3), Some(2), "two calls at once");
        w.say(v.0, &[&[5, 2, 0, 0, 0, 3]]).unwrap();
        assert_eq!((ring(&mut w, &mut v, 4), ring(&mut w, &mut v, 5)), (None, Some(2)));
        w.say(v.0, &[&[5, 4, 0, 0, 0, 3]]).unwrap();
        assert_eq!(ring(&mut w, &mut v, 6), Some(2), "five rings a minute");
        // Another connection from the same address has two left.
        let mut v2 = w.join([2, 2, 2, 2]);
        assert_eq!((ring(&mut w, &mut v2, 1), ring(&mut w, &mut v2, 2)), (None, Some(2)), "the host has two calls");
        assert_eq!(ring(&mut w, &mut v2, 3), Some(2));
        w.now += Duration::from_secs(16);
        w.hub.tick(w.now);
        assert_eq!(v2.1.more().unwrap(), [5, 1, 0, 0, 0, 3], "nobody answered");
        w.now += Duration::from_secs(25 * 3600);
        w.hub.tick(w.now);
        assert_eq!(v.1.more().unwrap(), [5, 1, 0, 0, 0, 4]);
        drop(h);
    }

    #[test]
    fn a_host_that_says_no_or_stops_waiting_ends_the_call() {
        let mut w = world(|l| l.rings_per_connection = 100, true);
        let (mut h, mut v, n) = w.call();
        // It waits for somebody else as well now: nothing happens to the call.
        w.say(h.0, &[&[1, 2], &[7; 32], &[8; 32]]).unwrap();
        w.say(v.0, &[&[4, 1, 0, 0, 0, 1, 0, 9]]).unwrap();
        assert_eq!((h.1.more().unwrap()[0], v.1.more()), (4, None));
        // The viewer isn't expected any more, answered or not.
        w.say(v.0, &[&[2, 2, 0, 0, 0], &[7; 32], b"ring"]).unwrap();
        let second = h.1.more().unwrap();
        w.say(h.0, &[&[1, 1], &[8; 32]]).unwrap();
        let mut over = [h.1.more().unwrap(), h.1.more().unwrap()];
        let mut both = [[&[5][..], &n.to_le_bytes(), &[3]].concat(), [&[5][..], &second[1..5], &[3]].concat()];
        over.sort();
        both.sort();
        assert_eq!(over, both);
        assert_eq!((v.1.more().unwrap()[0], v.1.more().unwrap()[0], v.1.more()), (5, 5, None));
        assert!(w.hub.calls.is_empty() && w.hub.conns.values().all(|c| c.calls.is_empty()));
        // "No", and then the end: the place is free at once, though the viewer stays.
        for i in 10..30 {
            w.say(v.0, &[&[2, i, 0, 0, 0], &[8; 32], b"ring"]).unwrap();
            let ring = h.1.more().unwrap();
            w.say(h.0, &[&[3], &ring[1..5], b"no"]).unwrap();
            w.say(h.0, &[&[5], &ring[1..5], &[3]]).unwrap();
            assert_eq!((v.1.more().unwrap()[0], v.1.more().unwrap()), (3, vec![5, i, 0, 0, 0, 3]));
        }
        assert!(w.hub.calls.is_empty());
    }

    #[test]
    fn small_messages_count_with_what_they_take() {
        let mut w = world(|_| {}, true);
        let (_h, mut v, _) = w.call();
        let mut ring = |n: u32| w.hub.message(w.now, v.0, &[&[2][..], &n.to_le_bytes(), &[7; 32], b"ring"].concat());
        let first = (10..1000).find(|n| ring(*n).is_err()).unwrap();
        assert!(first < 60 && ring(5000) == Err(Out::TooMany), "{first}");
        assert!(std::iter::from_fn(|| v.1.more()).count() < 60);
        let (out, mut inbox) = outbox();
        (0..100_000).for_each(|_| out.tell(vec![5; 6]));
        assert_eq!(std::iter::from_fn(|| inbox.more()).count(), 2 * QUEUE / 70);
        assert_eq!(inbox.waiting.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn speed_and_volume() {
        let data = [&[4, 1, 0, 0, 0][..], &[&[0xb0, 4][..], &[5; 1200]].concat().repeat(10)].concat();
        let count = |w: &mut World, v: u64, h: &mut Inbox, n: usize| {
            for _ in 0..n {
                w.hub.message(w.now, v, &data).unwrap();
            }
            std::iter::from_fn(|| h.more()).filter(|m| m[0] == 4).count()
        };
        let mut w = world(|l| l.call_mbit = 8, true); // 1 MB a second, 100 KB at once
        let (mut h, v, _) = w.call();
        assert_eq!(count(&mut w, v.0, &mut h.1, 30), 8);
        w.now += Duration::from_secs(1);
        assert_eq!(count(&mut w, v.0, &mut h.1, 30), 8);
        // Somebody who doesn't read gets no more than fits in the queue.
        let mut w = world(|l| (l.call_mbit, l.total_mbit) = (1000, 10_000), true);
        let (mut h, v, _) = w.call();
        assert_eq!(count(&mut w, v.0, &mut h.1, 100), QUEUE / (data.len() + EXTRA));
        // Introductions only.
        let mut w = world(|_| {}, false);
        let (mut h, v, _) = w.call();
        assert_eq!(count(&mut w, v.0, &mut h.1, 30), 5);
        // Dropped bytes don't use up the day.
        let mut w = world(|l| (l.call_mbit, l.gigabytes_per_key_and_day) = (8, 1), true);
        let (mut h, v, _) = w.call();
        assert_eq!(count(&mut w, v.0, &mut h.1, 200), 8);
        assert!(w.hub.days[0].has(w.now, 1e9 - 8.0 * data.len() as f64));
        // The day's allowance is used up.
        let mut w = world(|l| l.gigabytes_per_key_and_day = 0, true);
        let (mut h, mut v, _) = w.call();
        assert_eq!(count(&mut w, v.0, &mut h.1, 1), 0);
        assert_eq!(v.1.more().unwrap(), [5, 1, 0, 0, 0, 4]);
    }

    #[test]
    fn malformed_messages() {
        let mut w = world(|_| {}, true);
        let (_h, v, _) = w.call();
        let bad: [&[u8]; 16] = [
            &[],
            &[1],
            &[1, 1],
            &[1, 0, 0],
            &[1, 65],
            &[2, 9, 0, 0, 0],
            &[&[2, 9, 0, 0, 0][..], &[7; 32]].concat(),
            &[&[2, 9, 0, 0, 0][..], &[7; 32], &[1; 513]].concat(),
            &[&[2, 1, 0, 0, 0][..], &[7; 32], &[1]].concat(), // its number is taken
            &[3, 1, 0, 0, 0],
            &[4, 1, 0, 0, 0],
            &[4, 1, 0, 0, 0, 0, 0],
            &[4, 1, 0, 0, 0, 5, 0, 1],
            &[5, 1, 0, 0, 0],
            &[0x10, 1, 0, 0, 0],
            &[6, 1, 0, 0, 0],
        ];
        for m in bad {
            assert_eq!(w.hub.message(w.now, v.0, m), Err(Malformed), "{m:?}");
        }
    }

    /// docs/away-vectors.json: what the apps must take, and what nobody may send.
    #[test]
    fn vectors() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../docs/away-vectors.json")).unwrap();
        let hex = |s: &serde_json::Value| {
            let s = s.as_str().unwrap();
            (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>()
        };
        for m in v["meet"].as_array().unwrap() {
            let mut w = world(|_| {}, true);
            let c = w.join([1, 1, 1, 1]);
            let ok = w.hub.message(w.now, c.0, &hex(&m["bytes"]));
            assert_eq!(ok.is_ok(), m["message"]["type"] != "welcome", "{m}");
        }
        for m in v["meet_bad"].as_array().unwrap() {
            let mut w = world(|_| {}, true);
            let c = w.join([1, 1, 1, 1]);
            assert_eq!(w.hub.message(w.now, c.0, &hex(m)), Err(Malformed), "{m}");
        }
        let stun = v["meet"][0]["message"]["stun"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect();
        let mut hub = Hub::new(Instant::now(), Limits::default(), true, stun, 1);
        let (out, mut inbox) = outbox();
        hub.join(Instant::now(), [1, 1, 1, 1].into(), 0, out);
        assert_eq!(inbox.more().unwrap(), hex(&v["meet"][0]["bytes"]));
    }
}

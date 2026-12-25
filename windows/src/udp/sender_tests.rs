//! The host's sender against hand-made viewers, and against the real receiver over a simulated link.
use super::crypto::{random_key, Key, Replay};
use super::receiver::{self, Receiver};
use super::sender::{Event, Output, Phase, Sender};
use super::wire::*;
use crate::protocol::{HostMsg, FRAME_FLAG_KEYFRAME};
use std::net::SocketAddr;
use std::sync::OnceLock;

const MS: u64 = 1000;
const NONE: u32 = u32::MAX;
const SECOND: u64 = 1000 * MS;

/// The same in the whole test, with keys of its own in each run.
fn offer() -> Offer {
    static KEYS: OnceLock<[[u8; 32]; 2]> = OnceLock::new();
    let [h2c, c2h] = *KEYS.get_or_init(|| [random_key(), random_key()]);
    Offer { version: 1, port: 7421, conn_id: 42, max_datagram: 1200, h2c, c2h }
}
fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}
fn home() -> SocketAddr {
    addr("192.0.2.10:50000")
}

/// The parts of a datagram that a test looks at.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Seen {
    Fragment { seq: u32, index: u16, again: bool },
    Probe(u64, u64),
    Ack(u64),
}

/// Opens what the host sends, and seals what a viewer might say.
struct Viewer {
    seq: u64,
    epoch: u16,
    highest: u64,
}

impl Viewer {
    fn seal(&mut self, p: &Payload) -> Vec<u8> {
        self.seq += 1;
        Key::new(&offer().c2h, 42).seal(self.seq - 1, &p.encode())
    }
    fn see(&mut self, d: &[u8]) -> Seen {
        self.highest = self.highest.max(u64::from_le_bytes(d[5..13].try_into().unwrap()));
        let mut d = d.to_vec();
        match Payload::decode(Key::new(&offer().h2c, 42).open(&mut d, &mut Replay::default()).unwrap(), 1151, true).unwrap() {
            Payload::Fragment(f) => Seen::Fragment { seq: f.seq, index: f.index, again: f.flags & RETRANSMIT != 0 },
            Payload::Probe { ack: false, id, sent } => Seen::Probe(id, sent),
            Payload::Probe { id, .. } => Seen::Ack(id),
            Payload::Feedback(_) => unreachable!(),
        }
    }
    fn fragments(&mut self, o: &Output) -> Vec<(u32, u16, bool)> {
        o.datagrams
            .iter()
            .filter_map(|(d, _)| match self.see(d) {
                Seen::Fragment { seq, index, again } => Some((seq, index, again)),
                _ => None,
            })
            .collect()
    }
    /// The probes in `o` that went to `to`.
    fn probes(&mut self, o: &Output, to: SocketAddr) -> Vec<(u64, u64)> {
        o.datagrams
            .iter()
            .filter(|d| d.1 == to)
            .filter_map(|(d, _)| if let Seen::Probe(id, sent) = self.see(d) { Some((id, sent)) } else { None })
            .collect()
    }
    fn ack(&mut self, (id, sent): (u64, u64)) -> Vec<u8> {
        self.seal(&Payload::Probe { ack: true, id, sent })
    }
    fn probe(&mut self) -> Vec<u8> {
        self.seal(&Payload::Probe { ack: false, id: 1, sent: 0 })
    }
    fn feedback(&mut self, next: u32, resync_after: u32, nacks: &[Range]) -> Vec<u8> {
        let highest = self.highest;
        self.seal(&Payload::Feedback(Feedback {
            epoch: self.epoch,
            next,
            highest,
            packets: highest as u32 + 1,
            bytes: 0,
            delay: 0,
            resync_after,
            nacks: nacks.to_vec(),
        }))
    }
}

/// Streaming epoch 1 at `t`, with a round trip of 2 ms.
fn streaming(ceiling: u64, t: u64) -> (Sender, Viewer) {
    let mut s = Sender::new(&offer(), home(), ceiling, t - 2 * MS);
    let mut v = Viewer { seq: 0, epoch: 1, highest: 0 };
    let o = s.poll(t - 2 * MS);
    let ack = v.probes(&o, home()).pop().map(|p| v.ack(p)).unwrap();
    hear(&mut s, ack, home(), t);
    assert_eq!(s.poll(t).events, [Event::Up]);
    assert!(s.begin(1));
    (s, v)
}

fn hear(s: &mut Sender, mut d: Vec<u8>, from: SocketAddr, t: u64) -> bool {
    s.receive(&mut d, from, t)
}

#[test]
fn a_path_comes_up_when_a_probe_is_answered_from_where_it_went() {
    let mut s = Sender::new(&offer(), home(), 20_000_000, 0);
    let mut v = Viewer { seq: 0, epoch: 1, highest: 0 };
    let first = s.poll(0);
    assert_eq!(first.datagrams.len(), 1);
    assert_eq!(&first.datagrams[0].0[5..13], [0; 8], "numbered from 0");
    assert!(s.poll(10 * MS).datagrams.is_empty());
    assert_eq!(s.poll(20 * MS).datagrams.len(), 1, "every 20 ms");
    assert!(!s.begin(1), "no epoch before the path works");
    let probe = v.probes(&first, home())[0];
    let forged = Key::new(&random_key(), 42).seal(0, &Payload::Probe { ack: true, id: probe.0, sent: probe.1 }.encode());
    assert!(!hear(&mut s, forged, home(), 21 * MS));
    assert!(!hear(&mut s, vec![1; 9], home(), 21 * MS));
    // An answer from elsewhere (an address translator, or a replay) makes that address a candidate.
    let nat = addr("198.51.100.7:61000");
    let ack = v.ack(probe);
    assert!(hear(&mut s, ack.clone(), nat, 25 * MS));
    let o = s.poll(25 * MS);
    assert_eq!((o.events.len(), s.phase(), s.destination()), (0, Phase::Probing, home()));
    let again = v.probes(&o, nat)[0];
    let answer = v.ack(again);
    hear(&mut s, answer, nat, 50 * MS);
    assert_eq!(s.poll(50 * MS).events, [Event::Up]);
    assert_eq!((s.destination(), s.srtt_ms()), (nat, Some(25.0)));
    assert!(!hear(&mut s, ack, home(), 51 * MS), "a replay");
    assert!(!s.enqueue(vec![0x40, 1], true, false), "nothing is queued before an epoch");
    // The viewer's own probe is answered at once.
    let p = v.seal(&Payload::Probe { ack: false, id: 9, sent: 5 });
    hear(&mut s, p, nat, 52 * MS);
    let o = s.poll(52 * MS);
    assert_eq!((v.see(&o.datagrams[0].0), o.datagrams[0].1), (Seen::Ack(9), nat));
}

#[test]
fn gives_up_without_an_answer_and_when_the_viewer_goes_silent() {
    let mut s = Sender::new(&offer(), home(), 20_000_000, 0);
    let (mut t, mut probes, mut events) = (0, 0, Vec::new());
    while s.phase() != Phase::Dead {
        let o = s.poll(t);
        probes += o.datagrams.len();
        events.extend(o.events);
        t = s.next_wake(t);
    }
    assert_eq!(probes, 150);
    assert!((3_000_000..3_001_000).contains(&t) || t < 3_300_000, "{t}");
    assert!(matches!(&events[..], [Event::Failed { setup: true, .. }]), "{events:?}");

    let (mut s, _) = streaming(20_000_000, 10_000 * MS);
    assert!(s.poll(12_999 * MS).events.is_empty());
    assert!(matches!(s.poll(13_000 * MS).events[..], [Event::Failed { setup: false, .. }]));
    assert!(s.poll(14_000 * MS).datagrams.is_empty());
    assert!(!s.enqueue(vec![1], true, false));
}

#[test]
fn moves_only_to_an_address_that_answers() {
    let t = 10_000 * MS;
    let (mut s, mut v) = streaming(50_000_000, t);
    let (b, c) = (addr("198.51.100.20:40000"), addr("203.0.113.66:666"));
    let p = v.probe();
    hear(&mut s, p, b, t);
    s.enqueue(vec![4; 3000], true, false);
    let o = s.poll(t);
    let to = |o: &Output, a| o.datagrams.iter().filter(|d| d.1 == a).count();
    assert_eq!((to(&o, home()), to(&o, b)), (3, 1), "video stays; the new address gets one probe");
    let probe = v.probes(&o, b)[0];
    // Its Feedback doesn't count, and neither does an answer relayed by a third address or a wrong echo.
    let f = v.feedback(1, NONE, &[]);
    hear(&mut s, f, b, t + 100);
    assert_eq!(s.stats.feedbacks, 0);
    let wrong = v.ack((probe.0, probe.1 + 1));
    hear(&mut s, wrong, b, t + 200);
    assert_eq!(s.destination(), home());
    let relayed = v.ack(probe);
    hear(&mut s, relayed.clone(), c, t + 300);
    assert!(!hear(&mut s, relayed, b, t + 400));
    assert_eq!((s.destination(), s.stats.moves), (home(), 0));
    // The real move.
    let p = v.probe();
    hear(&mut s, p, b, t + 30 * MS);
    let o = s.poll(t + 30 * MS);
    let ack = v.probes(&o, b).pop().map(|p| v.ack(p)).unwrap();
    hear(&mut s, ack, b, t + 31 * MS);
    assert_eq!((s.destination(), s.stats.moves), (b, 1));
    s.enqueue(vec![5; 100], false, false);
    assert_eq!(to(&s.poll(t + 32 * MS), b), 1);
}

#[test]
fn a_new_address_is_probed_fast_then_slowly_and_forgotten() {
    // Two addresses taking turns share one budget: a stranger can't make the host send more.
    let t = 10_000 * MS;
    let (mut s, mut v) = streaming(50_000_000, t);
    let two = [addr("198.51.100.20:40000"), addr("203.0.113.66:666")];
    let mut sent = Vec::new();
    for ms in 0..=1480 {
        let p = v.probe();
        hear(&mut s, p, two[ms as usize % 2], t + ms * MS);
        let o = s.poll(t + ms * MS);
        sent.extend(o.datagrams.iter().filter(|d| two.contains(&d.1)).map(|_| ms));
    }
    assert_eq!(sent, (0..50).map(|i| i * 20).chain([1230, 1480]).collect::<Vec<u64>>());
    let mut late = 0;
    for ms in (1481..9000).step_by(5) {
        let o = s.poll(t + ms * MS);
        for p in v.probes(&o, home()) {
            let a = v.ack(p);
            hear(&mut s, a, home(), t + ms * MS);
        }
        late += o.datagrams.iter().filter(|d| two.contains(&d.1) && ms > 4485).count();
    }
    assert_eq!((late, s.phase()), (0, Phase::Streaming(1)));
}

#[test]
fn repairs_what_is_reported_lost() {
    let t = 10_000 * MS;
    let (mut s, mut v) = streaming(50_000_000, t);
    s.enqueue(vec![7; 1151 * 9 + 100], true, false);
    s.enqueue(vec![8; 500], false, true);
    let o = s.poll(t);
    assert_eq!(v.fragments(&o).len(), 11);
    let nack = |s: &mut Sender, v: &mut Viewer, next, n: &[Range], at| {
        let f = v.feedback(next, NONE, n);
        hear(s, f, home(), at);
        let o = s.poll(at);
        v.fragments(&o)
    };
    assert_eq!(nack(&mut s, &mut v, 0, &[(0, 3, 1)], t + 5000), [(0, 3, true)]);
    assert_eq!(nack(&mut s, &mut v, 0, &[(0, 3, 1)], t + 5500), [], "again within a round trip");
    assert_eq!(nack(&mut s, &mut v, 0, &[(1, 0, 500)], t + 9000), [(1, 0, true)], "no more than it has");
    assert_eq!(nack(&mut s, &mut v, 0, &[(0, 0, 65535)], t + 12_000).len(), 10, "all of it");
    // One that was overtaken by a newer one says nothing.
    let old = v.feedback(0, NONE, &[(0, 0, 2)]);
    assert_eq!(nack(&mut s, &mut v, 1, &[], t + 15_000), []);
    hear(&mut s, old, home(), t + 18_000);
    let o = s.poll(t + 18_000);
    assert_eq!(v.fragments(&o), []);
    // Not about what was never sent, nor another epoch, nor what is acknowledged.
    let n = s.stats.feedbacks;
    nack(&mut s, &mut v, 3, &[], t + 20_000);
    v.epoch = 2;
    nack(&mut s, &mut v, 2, &[], t + 21_000);
    v.epoch = 1;
    v.highest += 1000;
    nack(&mut s, &mut v, 2, &[], t + 22_000);
    v.highest -= 1000;
    assert_eq!(s.stats.feedbacks, n);
    assert_eq!(nack(&mut s, &mut v, 2, &[(0, 0, 9)], t + 60_000), []);
    // A new epoch counts from 0 again.
    assert!(s.begin(2) && s.enqueue(vec![1], true, false));
    let o = s.poll(t + 70_000);
    assert_eq!(v.fragments(&o), [(0, 0, false)]);
}

#[test]
fn asks_for_one_keyframe_at_a_time() {
    let t = 10_000 * MS;
    let (mut s, mut v) = streaming(50_000_000, t);
    for i in 0..3 {
        s.enqueue(vec![i; 200], i == 0, false);
    }
    s.poll(t);
    let ask = |s: &mut Sender, v: &mut Viewer, after, at| {
        let f = v.feedback(0, after, &[]);
        hear(s, f, home(), at);
        s.poll(at).events
    };
    assert_eq!(ask(&mut s, &mut v, 1, t + 1000), [Event::Resync]);
    assert_eq!(ask(&mut s, &mut v, 1, t + 12_000), []);
    s.enqueue(vec![9], true, false);
    assert!(s.keyframe_unsent());
    assert_eq!(ask(&mut s, &mut v, 1, t + 24_000), [], "answered by the one after it");
    assert!(!s.keyframe_unsent());
    assert_eq!(ask(&mut s, &mut v, 3, t + 35_000), [Event::Resync], "that one was lost too");
}

#[test]
fn a_frame_dropped_unheard_needs_a_keyframe() {
    for (independent, then_keyframe, asks) in [(false, false, 1), (true, false, 0), (false, true, 0)] {
        let t = 10_000 * MS;
        let (mut s, _) = streaming(50_000_000, t);
        s.enqueue(vec![1; 500], false, independent);
        let mut events = s.poll(t).events;
        if then_keyframe {
            s.enqueue(vec![2; 500], true, false);
        }
        for ms in 1..=1000 {
            events.extend(s.poll(t + ms * MS).events);
        }
        assert_eq!(events.iter().filter(|e| **e == Event::Resync).count(), asks);
    }
}

#[test]
fn the_last_fragment_goes_again_until_something_is_heard() {
    let t = 10_000 * MS;
    let (mut s, mut v) = streaming(50_000_000, t);
    s.enqueue(vec![9; 1151 * 2 + 10], true, false);
    s.poll(t);
    let mut at = Vec::new();
    for ms in 1..=900 {
        let o = s.poll(t + ms * MS);
        for f in v.fragments(&o) {
            assert_eq!(f, (0, 2, true));
            at.push(ms);
        }
    }
    assert_eq!(at, [20, 60, 140, 300, 550, 800]);

    // Not right after a NACK had it sent again; and the sender sleeps until then.
    let (mut s, mut v) = streaming(50_000_000, t);
    s.enqueue(vec![3; 200], true, false);
    s.poll(t);
    s.poll(t + 1000);
    let f = v.feedback(0, NONE, &[(0, 0, 1)]);
    hear(&mut s, f, home(), t + 19_500);
    assert_eq!(s.poll(t + 19_500).datagrams.len(), 1);
    assert_eq!(s.poll(t + 20_500).datagrams.len(), 0);
    assert_eq!(s.next_wake(t + 20_500), t + 21_500);
    assert_eq!(s.poll(t + 21_600).datagrams.len(), 1);
}

#[test]
fn paces_and_says_when_it_is_backed_up() {
    let t = 10_000 * MS;
    let (mut s, mut v) = streaming(10_000_000, t); // 40 Mbps
    s.enqueue(vec![3; 3_000_000], true, false);
    assert!(s.backed_up() && s.keyframe_unsent());
    let mut bytes = 0;
    for ms in 0..200 {
        // Without word of what arrives, only a little is under way.
        if ms == 10 {
            assert!((32_000..34_000).contains(&bytes), "{bytes}");
        }
        if ms >= 10 {
            let f = v.feedback(0, NONE, &[]);
            hear(&mut s, f, home(), t + ms * MS);
        }
        let o = s.poll(t + ms * MS);
        v.fragments(&o);
        bytes += o.datagrams.iter().map(|d| d.0.len()).sum::<usize>();
        for p in v.probes(&o, home()) {
            let a = v.ack(p);
            hear(&mut s, a, home(), t + ms * MS);
        }
    }
    let want = 65536 + 945_000;
    assert!(bytes.abs_diff(want) < want / 20, "{bytes}");
    let mut now = t + 200 * MS;
    let mut polls = 0;
    while s.keyframe_unsent() {
        let o = s.poll(now);
        v.fragments(&o);
        let f = v.feedback(0, NONE, &[]);
        hear(&mut s, f, home(), now);
        now = s.next_wake(now);
        polls += 1;
        assert!(polls < 5000);
    }
    assert!(!s.backed_up());

    // Repairs go before new frames.
    let (mut s, mut v) = streaming(2_000_000, t);
    s.enqueue(vec![1; 1151 * 60], false, false);
    let o = s.poll(t);
    assert_eq!(v.fragments(&o).len(), 28);
    let f = v.feedback(0, NONE, &[(0, 0, 1), (0, 59, 1)]); // the second was never sent
    hear(&mut s, f, home(), t + 3000);
    let o = s.poll(t + 6000);
    let seen = v.fragments(&o);
    assert_eq!(seen[0], (0, 0, true));
    assert!(seen[1..].iter().all(|f| !f.2));
}

#[test]
fn a_path_that_only_loses_is_dropped() {
    let t = 10_000 * MS;
    let (mut s, mut v) = streaming(20_000_000, t);
    let heard = v.highest;
    let mut end = None;
    for ms in 0..2000 {
        s.enqueue(vec![1; 5000], false, false);
        if ms % 10 == 0 {
            v.highest = heard;
            let f = v.feedback(0, NONE, &[]);
            hear(&mut s, f, home(), t + ms * MS);
        }
        if let Some(e) = s.poll(t + ms * MS).events.into_iter().find(|e| matches!(e, Event::Failed { .. })) {
            end = Some((ms, e));
            break;
        }
    }
    let (ms, e) = end.unwrap();
    assert!((300..400).contains(&ms) && matches!(e, Event::Failed { setup: false, .. }), "{ms} {e:?}");
}

#[test]
fn no_number_is_used_twice() {
    let (mut s, _) = streaming(20_000_000, 10_000 * MS);
    s.jump(5, u32::MAX - 1);
    assert!(s.enqueue(vec![1], false, false));
    assert!(!s.enqueue(vec![1], false, false));
    assert!(s.begin(2) && s.enqueue(vec![1], true, false));
    s.jump(u64::MAX, 0);
    s.enqueue(vec![1], true, false);
    assert!(matches!(s.poll(10_001 * MS).events[..], [Event::Failed { .. }]));
}

/// xorshift, so that a failure repeats.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

struct Run {
    shown: Vec<u32>,
    keyframes: u32,
    made: u32,
    skipped: u32,
    sender: Sender,
    failed: bool,
}

/// `secs` of 60 frames a second to the real receiver, losing `loss` in 1000 datagrams each way,
/// each burst `delay` ms late plus up to `jitter` µs (so some overtake each other).
fn session(secs: u64, ceiling: u64, loss: u64, delay: u64, jitter: u64) -> Run {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut s = Sender::new(&offer(), home(), ceiling, 0);
    let mut r = Receiver::new(&offer(), None, 0, 0);
    let (mut wire, mut run) = (Vec::<(u64, bool, Vec<u8>)>::new(), (Vec::new(), 0));
    let (mut id, mut started, mut key, mut failed) = (0u32, None, true, false);
    let (mut now, mut skipped) = (0, 0);
    while now < secs * 1_000_000 {
        wire.sort_by_key(|w| w.0);
        let later = wire.split_off(wire.partition_point(|w| w.0 <= now));
        for (_, to_viewer, mut d) in std::mem::replace(&mut wire, later) {
            if to_viewer {
                r.receive(&mut d, now);
            } else {
                s.receive(&mut d, home(), now);
            }
        }
        r.tick(now);
        if started.is_some_and(|t| now >= t + u64::from(id) * 16_667) && !s.backed_up() {
            let size = if key { 150_000 } else { 500 + rng.below(s.rate.bitrate() / 8 / 60) as usize };
            let flags = if key { FRAME_FLAG_KEYFRAME } else { 0 };
            run.1 += u32::from(key);
            let data = id.to_le_bytes().repeat(size / 4);
            assert!(s.enqueue(HostMsg::VideoFrame { frame_id: id, capture_time_us: 0, flags, rects: None, data }.encode(), key, false));
            key = false;
            id += 1;
        } else if started.is_some_and(|t| now >= t + u64::from(id) * 16_667) {
            started = started.map(|t| t + 16_667); // the encoder skips a frame
            skipped += 1;
        }
        let o = s.poll(now);
        for e in o.events {
            match e {
                Event::Up => {
                    assert!(s.begin(1));
                    r.path(VideoPath { udp: true, epoch: 1, first_seq: 0 }, now);
                    started = Some(now);
                }
                Event::Resync => key = true,
                Event::Bitrate(_) => {}
                Event::Failed { .. } => failed = true,
            }
        }
        let back = r.events.drain(..).filter_map(|e| match e {
            receiver::Event::Send(d) => Some((false, d)),
            receiver::Event::Video(HostMsg::VideoFrame { frame_id, data, .. }) => {
                assert!(data.chunks(4).all(|c| c == frame_id.to_le_bytes()));
                run.0.push(frame_id);
                None
            }
            receiver::Event::Close { .. } => {
                failed = true;
                None
            }
            _ => None,
        });
        let sent: Vec<_> = o.datagrams.into_iter().map(|d| (true, d.0)).chain(back).collect();
        // One burst stays together, and may be overtaken by the next.
        let at = now + delay * MS + rng.below(jitter + 1);
        for (to_viewer, d) in sent {
            if rng.below(1000) >= loss {
                wire.push((at, to_viewer, d));
            }
        }
        now += 500;
    }
    Run { shown: run.0, keyframes: run.1, made: id, skipped, sender: s, failed }
}

#[test]
fn the_real_receiver_shows_every_frame() {
    let r = session(3, 20_000_000, 0, 1, 0);
    assert!(!r.failed && r.shown.len() > 175, "{}", r.shown.len());
    assert!(r.shown.iter().enumerate().all(|(i, &f)| f == i as u32));
    assert_eq!((r.keyframes, r.sender.rate.bitrate()), (1, 20_000_000));
}

#[test]
fn the_real_receiver_gets_lost_frames_repaired() {
    for (loss, delay, jitter) in [(20, 2, 1500), (40, 1, 0), (10, 25, 4000)] {
        let r = session(4, 20_000_000, loss, delay, jitter);
        let (n, sent) = (r.shown.len(), r.sender.stats.resent);
        assert!(!r.failed && n + 5 > r.made as usize && r.skipped == 0, "{loss}: {n} of {} frames, {} skipped", r.made, r.skipped);
        assert!(r.shown.windows(2).all(|w| w[0] < w[1]), "in order");
        assert!(sent > 0 && r.keyframes <= 2, "{loss}: {sent} resent, {} keyframes", r.keyframes);
    }
}

/// Datagrams that leave at 3 a ms, with a report every 10 ms. From `t` on none arrives any more. Returns
/// how long until the sender gives up, and when a keyframe was asked for.
fn into_nothing(s: &mut Sender, v: &mut Viewer, t: u64) -> (u64, Vec<u64>) {
    let mut asked = Vec::new();
    for ms in 1..3000 {
        let now = t + ms * MS;
        for _ in 0..3 {
            if !s.backed_up() {
                s.enqueue(vec![5; 1151], false, false);
            }
        }
        if ms % 10 == 0 {
            let d = v.feedback(0, NONE, &[]);
            hear(s, d, home(), now);
        }
        for e in s.poll(now).events {
            match e {
                Event::Failed { why, .. } => {
                    assert!(why.contains("none of the last 20"), "{why}");
                    return (ms, asked);
                }
                Event::Resync => asked.push(ms),
                _ => {}
            }
        }
    }
    panic!("goes on");
}

#[test]
fn a_path_that_worked_gets_more_time() {
    let (mut s, mut v) = streaming(50_000_000, SECOND);
    let (new, _) = into_nothing(&mut s, &mut v, SECOND);
    assert!((300..=400).contains(&new), "nothing ever arrived: {new} ms");

    let (mut s, mut v) = streaming(50_000_000, SECOND);
    s.enqueue(vec![5; 1151], true, false);
    assert_eq!(v.fragments(&s.poll(SECOND + MS)).len(), 1);
    let d = v.feedback(1, NONE, &[]);
    hear(&mut s, d, home(), SECOND + 3 * MS);
    let (worked, asked) = into_nothing(&mut s, &mut v, SECOND + 3 * MS);
    assert!((1000..=1100).contains(&worked), "a picture had arrived: {worked} ms");
    assert!(asked.len() == 1 && (300..=320).contains(&asked[0]), "{asked:?}");
}

#[test]
fn nothing_new_is_made_while_the_line_stands_still() {
    let (mut s, mut v) = streaming(50_000_000, SECOND);
    let mut now = SECOND;
    // One that gets lost is no reason to wait.
    s.enqueue(vec![5; 100], true, false);
    s.poll(now);
    for _ in 0..500 {
        now += MS;
        s.poll(now);
        assert!(!s.backed_up());
    }
    // A good number of them is.
    for _ in 0..30 {
        s.enqueue(vec![5; 1100], false, false);
    }
    v.fragments(&s.poll(now));
    v.highest -= 25;
    let d = v.feedback(1, NONE, &[]);
    hear(&mut s, d, home(), now);
    now += 290 * MS;
    s.poll(now);
    assert!(!s.backed_up());
    now += 30 * MS;
    s.poll(now);
    assert!(s.backed_up());
    // Word of one that was given up is word all the same.
    v.highest += 1;
    let d = v.feedback(1, NONE, &[]);
    hear(&mut s, d, home(), now);
    assert!(!s.backed_up());
    assert_eq!((s.stats.stills, s.stats.longest_still), (1, 320 * MS));
}

#[test]
fn what_a_pause_lost_neither_lowers_the_bitrate_nor_is_repaired() {
    struct Run {
        s: Sender,
        v: Viewer,
        now: u64,
        /// What the viewer had.
        packets: u32,
        keyframes: usize,
        /// When the newest frame's last part left again in the pause.
        again: Vec<u64>,
        least: u64,
    }
    impl Run {
        fn report(&mut self, highest: u64, nacks: &[Range]) {
            let f = Feedback { epoch: 1, next: 0, highest, packets: self.packets, bytes: self.packets * 1200, delay: 0, resync_after: NONE, nacks: nacks.to_vec() };
            let d = self.v.seal(&Payload::Feedback(f));
            hear(&mut self.s, d, home(), self.now);
        }
        /// For `ms`: 5 datagrams a ms, which arrive or don't, and a report every 10 ms.
        fn go(&mut self, ms: u64, arrive: bool) {
            let had = self.v.highest;
            for i in 1..=ms {
                self.now += MS;
                for k in 0..5 {
                    if !self.s.backed_up() {
                        self.s.enqueue(vec![5; 1151], arrive && i == 1 && k == 0, false);
                    }
                }
                let o = self.s.poll(self.now);
                self.keyframes += o.events.iter().filter(|e| **e == Event::Resync).count();
                let parts = self.v.fragments(&o);
                if self.s.backed_up() && parts.iter().any(|p| p.2) {
                    self.again.push(self.now);
                }
                if arrive {
                    self.packets += o.datagrams.len() as u32;
                }
                if i % 10 == 0 {
                    self.report(if arrive { self.v.highest } else { had }, &[]);
                }
                self.least = self.least.min(self.s.rate.bitrate());
            }
        }
    }
    let (s, v) = streaming(50_000_000, SECOND);
    let mut r = Run { s, packets: v.highest as u32 + 1, v, now: SECOND, keyframes: 0, again: vec![], least: u64::MAX };
    r.go(500, true);
    r.go(700, false);
    let gaps: Vec<_> = r.again.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps.len() >= 2 && gaps.iter().all(|&g| g <= 101 * MS), "{gaps:?}");
    // The last one arrives, and nothing before it.
    let (bitrate, resent) = (r.s.rate.bitrate(), r.s.stats.resent);
    r.packets += 1;
    r.report(r.v.highest, &(2500..2520).map(|seq| (seq, 0, 1)).collect::<Vec<_>>());
    r.keyframes += r.s.poll(r.now + 500).events.iter().filter(|e| **e == Event::Resync).count();
    assert!(!r.s.backed_up() && r.s.stats.resent == resent && r.keyframes == 1, "{} keyframes", r.keyframes);
    r.least = u64::MAX;
    r.go(400, true);
    assert!(r.least >= bitrate, "{} after {bitrate}", r.least);
}

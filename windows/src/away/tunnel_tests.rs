//! The tunnel's rules one by one, and hostile packets.
use super::flow::{Us, MS};
use super::sim::{pair_of_tunnels, Rnd};
use super::tunnel::{Over, Tunnel, Way, BUFFER};
use super::wire::{Frame, PacketKey, MAX_PACKET, ROOM};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

const S: Us = 1000 * MS;

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}
/// The key that the viewer's tunnel of `pair_of_tunnels` seals with, for packets it would never send.
fn viewer_key() -> PacketKey {
    PacketKey::new(&keys().v2h)
}
fn host_key() -> PacketKey {
    PacketKey::new(&keys().h2v)
}
fn keys() -> super::keys::TunnelKeys {
    use super::keys::Pair;
    use crate::identity::Identity;
    let (h, v) = (Identity::from_bytes([1; 32]), Identity::from_bytes([2; 32]));
    Pair::host(&h, &v.public()).unwrap().tunnel(&[3; 16], &[4; 16])
}
fn plain(frames: &[Frame]) -> Vec<u8> {
    let mut p = Vec::new();
    frames.iter().for_each(|f| f.put(&mut p));
    p
}

/// Everything `t` has to send now, by way.
fn drain(t: &mut Tunnel, now: Us) -> Vec<(Way, Vec<u8>)> {
    std::iter::from_fn(|| t.poll(now)).collect()
}

/// Passes packets between the two over a server that is 1 ms away, until `until`.
fn run(ends: &mut [Tunnel; 2], now: &mut Us, until: Us) {
    while *now < until {
        let sent = [0, 1].map(|i| drain(&mut ends[i], *now));
        *now += MS;
        for (i, packets) in sent.into_iter().enumerate() {
            for (_, mut p) in packets.into_iter().filter(|p| p.0 == Way::Relay) {
                ends[1 - i].received(*now, Way::Relay, &mut p);
            }
        }
    }
}

#[test]
fn both_directions_and_the_end() {
    let (mut ends, mut now) = (pair_of_tunnels(true, 0), 0);
    assert_eq!(ends[0].write(b"question"), 8);
    ends[0].finish();
    run(&mut ends, &mut now, S);
    let mut got = Vec::new();
    ends[1].read(&mut got, 3);
    assert_eq!((&got[..], ends[1].ended()), (&b"que"[..], false));
    ends[1].read(&mut got, 100);
    assert_eq!((&got[..], ends[1].ended()), (&b"question"[..], true));
    assert!(ends[0].delivered() && !ends[0].ended() && ends[0].over().is_none(), "half closed");
    assert_eq!(ends[1].write(b"answer"), 6);
    ends[1].finish();
    assert_eq!(ends[1].write(b"too late"), 8, "taken and dropped");
    run(&mut ends, &mut now, 2 * S);
    got.clear();
    ends[0].read(&mut got, 100);
    assert_eq!((&got[..], ends[0].ended()), (&b"answer"[..], true));
    run(&mut ends, &mut now, 3 * S);
    assert_eq!(ends.each_ref().map(|e| e.over()), [Some(Over::Done); 2]);
    assert_eq!((ends[0].wake(now), drain(&mut ends[0], now).len()), (Us::MAX, 0));
}

#[test]
fn the_host_is_silent_until_it_hears_the_viewer() {
    let [mut v, mut h] = pair_of_tunnels(true, 0);
    h.write(b"hello");
    h.set_addresses(vec![a("192.168.1.2:50000")]);
    let mut now = 0;
    while now < 9 * S {
        assert!(h.poll(now).is_none());
        now += 100 * MS;
    }
    assert!(!h.wants_addresses());
    // A key that differs in one bit, and noise.
    let mut other = keys().v2h;
    other[31] ^= 1;
    let mut wrong = PacketKey::new(&other).seal(0, &plain(&[Frame::Ping(1)]));
    h.received(now, Way::Relay, &mut wrong);
    h.received(now, Way::Relay, &mut [0xc5; 40]);
    assert!(h.poll(now).is_none() && !h.wants_addresses());
    // The real one.
    let (way, mut first) = v.poll(0).unwrap();
    assert_eq!(way, Way::Relay);
    h.received(now, Way::Relay, &mut first.clone());
    assert!(h.wants_addresses() && !h.wants_addresses(), "once");
    assert!(h.poll(now).is_some());
    drain(&mut h, now);
    // The same packet again does nothing.
    h.received(now + 1, Way::Direct(a("192.168.1.9:50000")), &mut first);
    assert!(drain(&mut h, now + 1).is_empty());
}

#[test]
fn silence_ends_it() {
    let (mut ends, mut now) = (pair_of_tunnels(true, 0), 0);
    run(&mut ends, &mut now, 30 * S);
    assert_eq!(ends[0].over(), None, "an idle tunnel lives");
    let gone = now;
    while ends[0].over().is_none() {
        assert!(now < gone + 11 * S);
        now = ends[0].wake(now).max(now + 1);
        drain(&mut ends[0], now);
    }
    assert_eq!(ends[0].over(), Some(Over::Silent));
    assert!(now > gone + 6 * S, "{}", now - gone);
}

#[test]
fn a_reader_that_stops_holds_the_sender_back() {
    let (mut ends, mut now) = (pair_of_tunnels(true, 0), 0);
    let mut written = 0u64;
    let mut fill = |ends: &mut [Tunnel; 2], now: &mut Us| {
        for _ in 0..3000 {
            loop {
                let n = ends[0].write(&[9; 8192]);
                written += n as u64;
                if n < 8192 {
                    break;
                }
            }
            let next = *now + 1;
            run(ends, now, next);
        }
        written
    };
    let before = fill(&mut ends, &mut now);
    assert_eq!(ends[1].readable() as u64, BUFFER);
    assert!(before <= 2 * BUFFER);
    let mut got = Vec::new();
    ends[1].read(&mut got, 2 << 20);
    assert!(fill(&mut ends, &mut now) >= before + (2 << 20), "goes on");
    assert_eq!((got.len(), ends[1].readable() as u64), (2 << 20, BUFFER));
}

#[test]
fn lost_full_probes_do_not_pin_a_call_to_the_relay() {
    let [_, mut h] = pair_of_tunnels(true, 0);
    let (peer, key) = (a("10.0.0.8:50000"), viewer_key());
    h.received(0, Way::Relay, &mut key.seal(0, &plain(&[Frame::Addresses(vec![peer])])));
    let (mut seq, mut full) = (1, 0);
    for now in (0..8 * S).step_by((10 * MS) as usize) {
        for (way, mut packet) in drain(&mut h, now) {
            if way != Way::Direct(peer) {
                continue;
            }
            if packet.len() == MAX_PACKET {
                full += 1;
                if full <= 4 {
                    continue;
                }
                assert!(now >= 2500 * MS, "allow time for the first burst to arrive");
            }
            let open = host_key().open(&mut packet).unwrap();
            let Some(Frame::Ping(id)) = super::wire::frames(open).next() else { panic!("expected a probe") };
            assert_eq!(h.direct(), None);
            h.received(now + MS, way, &mut key.seal(seq, &plain(&[Frame::Pong(id)])));
            seq += 1;
        }
        if h.direct().is_some() {
            assert_eq!((h.direct(), full), (Some(peer), 5));
            return;
        }
    }
    panic!("small pongs kept arriving but no fresh full probe");
}

#[test]
fn restarting_probes_leaves_room_for_a_new_mapping() {
    let [_, mut h] = pair_of_tunnels(true, 0);
    let key = viewer_key();
    let old: Vec<_> = (1..=8).map(|i| SocketAddr::from(([10, 0, 0, i], 50000))).collect();
    let peer = Way::Direct(old[0]);
    h.received(0, Way::Relay, &mut key.seal(0, &plain(&[Frame::Addresses(old)])));
    // Only one address works. Keep it alive long enough for the other seven to go stale.
    let mut seq = 1;
    for now in (0..11 * S).step_by((50 * MS) as usize) {
        for (way, mut packet) in drain(&mut h, now) {
            if way == peer {
                if let Some(Frame::Ping(id)) = super::wire::frames(host_key().open(&mut packet).unwrap()).next() {
                    h.received(now + MS, way, &mut key.seal(seq, &plain(&[Frame::Pong(id)])));
                    seq += 1;
                }
            }
        }
    }
    assert!(h.direct().is_some());
    drain(&mut h, 14 * S);
    assert!(h.direct().is_none());
    let new = a("10.0.0.9:50001");
    h.received(14 * S + MS, Way::Relay, &mut key.seal(seq, &plain(&[Frame::Addresses(vec![new])])));
    assert!(drain(&mut h, 14 * S + MS).iter().any(|(way, _)| *way == Way::Direct(new)));
}

#[test]
fn an_ack_waiting_for_a_path_does_not_spin_the_timer() {
    let [_, mut h] = pair_of_tunnels(true, 0);
    let peer = a("10.0.0.8:50000");
    h.received(0, Way::Relay, &mut viewer_key().seal(0, &plain(&[Frame::Addresses(vec![peer])])));
    drain(&mut h, 0);
    h.relay_gone();
    assert!(h.poll(5 * MS).is_none());
    assert_eq!(h.wake(5 * MS), 100 * MS, "wait for the next probe");
}

#[test]
fn a_lost_relay_hands_outstanding_bytes_to_the_direct_path() {
    let [mut v, mut h] = pair_of_tunnels(true, 0);
    let (viewer, host) = (a("10.0.0.8:50000"), a("10.0.0.9:50001"));
    v.set_addresses(vec![viewer]);
    for (_, mut p) in drain(&mut v, 0) {
        h.received(MS, Way::Relay, &mut p);
    }
    h.write(b"last bytes");
    h.finish();
    // Drop everything the host sent through the relay, including the end of the stream.
    for now in [MS, 3 * MS] {
        for (way, mut p) in drain(&mut h, now) {
            if way == Way::Direct(viewer) {
                v.received(now + MS, Way::Direct(host), &mut p);
            }
        }
        for (way, mut p) in drain(&mut v, now + MS) {
            if way == Way::Direct(host) {
                h.received(now + 2 * MS, Way::Direct(viewer), &mut p);
            }
        }
    }
    assert_eq!(h.direct(), Some(viewer));
    h.relay_gone();
    for (way, mut p) in drain(&mut h, 5 * MS) {
        assert_eq!(way, Way::Direct(viewer));
        v.received(6 * MS, Way::Direct(host), &mut p);
    }
    let mut got = Vec::new();
    v.read(&mut got, 100);
    assert_eq!(got, b"last bytes");
    assert!(v.ended());
}

#[test]
fn a_server_that_only_introduces_carries_no_bytes() {
    let (mut ends, mut now) = (pair_of_tunnels(false, 0), 0);
    ends[0].write(&[1; 1000]);
    ends[0].set_addresses(vec![a("10.0.0.1:50000")]);
    run(&mut ends, &mut now, 2 * S);
    assert_eq!(ends[1].readable(), 0);
    assert!(drain(&mut ends[1], now + 100 * MS).iter().any(|p| p.0 == Way::Direct(a("10.0.0.1:50000"))), "the address arrived");
    run(&mut ends, &mut now, 11 * S);
    assert_eq!(ends[0].over(), Some(Over::Silent), "no way to send for 10 s");
}

#[test]
fn a_paired_computer_gone_bad_cannot_aim_much_at_others() {
    let [_, mut h] = pair_of_tunnels(true, 0);
    let (key, mut seq) = (viewer_key(), 0);
    let mut say = |h: &mut Tunnel, now, frames: &[Frame]| {
        h.received(now, Way::Relay, &mut key.seal(seq, &plain(frames)));
        seq += 1;
    };
    let mut sent: BTreeMap<SocketAddr, (u32, usize)> = BTreeMap::new();
    let mut now = 0;
    let mut n = 0u32;
    while now < 120 * S {
        // Eight new addresses in every packet, and some that nobody may send to.
        let mut list: Vec<_> = (0..6).map(|i| SocketAddr::new(IpAddr::from([8, 8, (n >> 8) as u8, n as u8]), 2000 + i)).collect();
        list.push(a("127.0.0.1:5000"));
        list.push(a("8.8.4.4:53"));
        say(&mut h, now, &[Frame::Addresses(list), Frame::Ping(n.into())]);
        n += 1;
        for (way, p) in drain(&mut h, now) {
            if let Way::Direct(to) = way {
                assert!(to.port() >= 1024 && !to.ip().is_loopback(), "{to}");
                let e = sent.entry(to).or_default();
                *e = (e.0 + 1, e.1 + p.len() + 28);
            }
        }
        now += 50 * MS;
    }
    assert!(sent.len() <= 64, "{} addresses", sent.len());
    // 36 packets of 62 bytes in 10 s, and one every 5 s while nothing takes its place.
    assert!(sent.values().all(|(n, bytes)| *n <= 36 + 24 && *bytes <= 62 * 60), "{sent:?}");
}

#[test]
fn a_forged_source_proves_nothing() {
    let [_, mut h] = pair_of_tunnels(true, 0);
    let (key, victim) = (viewer_key(), a("8.8.8.8:4000"));
    let (mut now, mut seq) = (0, 0);
    let mut say = |h: &mut Tunnel, now, from, frames: &[Frame]| {
        h.received(now, from, &mut key.seal(seq, &plain(frames)));
        seq += 1;
    };
    say(&mut h, now, Way::Relay, &[Frame::Addresses(vec![victim])]);
    let mut seen = Vec::new();
    while now < 20 * S {
        h.write(&[1; 1000]);
        for (way, mut p) in drain(&mut h, now) {
            let open = host_key().open(&mut p).unwrap();
            for f in super::wire::frames(open) {
                match f {
                    Frame::Ping(id) => seen.push(id),
                    Frame::Stream { .. } => assert_eq!(way, Way::Relay),
                    _ => {}
                }
            }
        }
        // Valid packets that claim to come from the victim, with guessed answers.
        let last = seen.last().copied().unwrap_or(0);
        let guesses = [0, 1, now, last.wrapping_add(1), last.wrapping_sub(1)].map(Frame::Pong);
        say(&mut h, now, Way::Direct(victim), &guesses);
        now += 50 * MS;
    }
    assert!(h.direct().is_none() && seen.len() > 30);
    seen.sort_unstable();
    assert!(seen.windows(2).all(|w| w[1] - w[0] > 1 << 20), "ids aren't random");
}

#[test]
fn breaking_the_rules_ends_it() {
    let far = Frame::Stream { offset: BUFFER, data: b"x" };
    let cases: [&[Frame]; 4] = [
        &[far],
        &[Frame::Finish(2), Frame::Stream { offset: 2, data: b"x" }],
        &[Frame::Stream { offset: 0, data: b"xyz" }, Frame::Finish(2)],
        &[Frame::Finish(2), Frame::Finish(3)],
    ];
    for frames in cases {
        let [_, mut h] = pair_of_tunnels(true, 0);
        h.received(0, Way::Relay, &mut viewer_key().seal(0, &plain(frames)));
        assert_eq!(h.over(), Some(Over::Error), "{frames:?}");
        assert_eq!(drain(&mut h, 1).len(), 3, "says so three times");
    }
    // A stream in thousands of single bytes with gaps between them.
    let ([_, mut h], key) = (pair_of_tunnels(true, 0), viewer_key());
    for seq in 0..200 {
        let bytes: Vec<_> = (0..90).map(|i| Frame::Stream { offset: (seq * 90 + i) * 2, data: b"x" }).collect();
        h.received(0, Way::Relay, &mut key.seal(seq, &plain(&bytes)));
    }
    assert_eq!(h.over(), Some(Over::Error));
}

#[test]
fn random_frames_never_panic() {
    let key = viewer_key();
    for seed in 1..60 {
        let mut rnd = Rnd::new(seed);
        let [_, mut h] = pair_of_tunnels(seed % 2 == 0, 0);
        let (mut now, mut seq) = (0, 0);
        for _ in 0..400 {
            let mut pick = |n: u64| (rnd.next() * n as f64) as u64;
            let mut p = Vec::new();
            for _ in 0..1 + pick(4) {
                let near = [0, 1, 1175, BUFFER - 1, BUFFER, u64::MAX, (1 << 63) - 2][pick(7) as usize];
                let data = vec![7; 1 + pick(200) as usize];
                let f = match pick(9) {
                    0 => Frame::Ping(pick(9)),
                    1 => Frame::Pong(pick(40)),
                    2 | 3 => Frame::Stream { offset: pick(20_000), data: &data },
                    4 => Frame::Stream { offset: near, data: &data },
                    5 => Frame::Ack { largest: pick(seq + 3), delay_us: pick(1 << 32) as u32, credit: near, ranges: vec![(0, 1 + pick(4) as u32), (1 + pick(3) as u32, 1)] },
                    6 => Frame::Ack { largest: near, delay_us: 0, credit: pick(9000), ranges: vec![(0, u32::MAX)] },
                    7 => Frame::Addresses(vec![a("8.8.8.8:3000"), SocketAddr::new([1, 1, 1, pick(20) as u8].into(), pick(1 << 16) as u16)]),
                    _ if pick(40) == 0 => Frame::Finish(near),
                    _ => Frame::Pad(pick(9) as usize),
                };
                let before = p.len();
                f.put(&mut p);
                if p.len() > ROOM {
                    p.truncate(before);
                }
            }
            // Sometimes cut or changed after the seal's inside was made.
            if pick(4) == 0 && !p.is_empty() {
                let i = pick(p.len() as u64) as usize;
                p[i] ^= 1 << pick(8);
            }
            if p.is_empty() {
                continue;
            }
            seq += if pick(20) == 0 { 5000 } else { 1 + pick(2) };
            let from = [Way::Relay, Way::Direct(a("9.9.9.9:4000")), Way::Direct(a("8.8.8.8:3000"))][pick(3) as usize];
            h.received(now, from, &mut key.seal(seq, &p));
            h.write(&data_for(seq));
            if pick(3) == 0 {
                h.read(&mut Vec::new(), pick(5000) as usize);
            }
            for (_, p) in drain(&mut h, now) {
                assert!(p.len() <= MAX_PACKET);
            }
            now = h.wake(now).clamp(now, now + pick(50) * MS);
        }
    }
}
fn data_for(n: u64) -> Vec<u8> {
    vec![n as u8; (n % 3000) as usize]
}

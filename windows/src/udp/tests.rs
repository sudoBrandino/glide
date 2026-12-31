use super::crypto::{Key, Replay};
use super::receiver::{Event, Receiver};
use super::stream::{deadline, Stream};
use super::transport::{from_peer, Change, Pass, Path, Reader};
use super::wire::*;
use crate::net::NetEvent;
use crate::protocol::{ClientMsg, HostMsg, CAP_UDP_VIDEO, FRAME_FLAG_KEYFRAME, FRAME_FLAG_SHARP};
use crate::util::unhex;
use serde_json::Value;
use std::net::{TcpListener, UdpSocket};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../docs/udp-vectors.json")).unwrap()
}
fn bytes(v: &Value) -> Vec<u8> {
    unhex(v.as_str().unwrap())
}
fn number(v: &Value) -> u64 {
    v.as_u64().unwrap()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().unwrap()
}

#[test]
fn wire_vectors() {
    let v = vectors();
    assert_eq!(CAP_UDP_VIDEO, 1 << number(&v["constants"]["cap_bit"]));
    for m in list(&v["messages"]) {
        let raw = bytes(&m["bytes"]);
        let msg = Control::decode(&raw).unwrap();
        assert_eq!(msg.encode(), raw);
        if let Control::Offer(o) = msg {
            assert_eq!(o.acceptable(), m["acceptable"]);
        }
    }
    for m in list(&v["bad_messages"]) {
        assert!(Control::decode(&bytes(&m["bytes"])).is_none(), "{m}");
    }
    let fr = &v["fragmentation"];
    let size = number(&fr["frag_size"]) as usize;
    let mut message = Vec::new();
    for (i, p) in list(&fr["payloads"]).iter().enumerate() {
        let raw = bytes(p);
        let payload = Payload::decode(&raw, size, true).unwrap();
        assert_eq!(payload.encode(), raw);
        let Payload::Fragment(f) = payload else { panic!() };
        assert_eq!(usize::from(f.index), i);
        assert_eq!(f.flags, fr["flags"]);
        assert_eq!(f.sent, fr["sent_us"]);
        assert_eq!(f.seq, fr["msg_seq"]);
        assert_eq!(f.epoch, fr["epoch"]);
        message.extend_from_slice(f.data);
    }
    assert_eq!(message, bytes(&fr["message"]));
    for (name, p) in v["payloads"].as_object().unwrap() {
        let raw = bytes(p);
        assert_eq!(Payload::decode(&raw, size, !name.starts_with("feedback")).unwrap().encode(), raw);
    }
    for p in list(&v["bad_payloads"]) {
        assert!(
            Payload::decode(&bytes(&p["bytes"]), number(&p["frag_size"]) as usize, p["from_host"].as_bool().unwrap()).is_none(),
            "{p}"
        );
    }
}

#[test]
fn datagram_vectors() {
    let v = vectors();
    let key = |d: &Value, conn| Key::new(&bytes(&d["key"]).try_into().unwrap(), conn);
    for d in list(&v["datagrams"]) {
        let k = key(d, number(&d["conn_id"]) as u32);
        let mut dg = bytes(&d["bytes"]);
        let pt = bytes(&d["payload"]);
        assert_eq!(k.seal(number(&d["seq"]), &pt), dg);
        let mut replay = Replay::default();
        assert_eq!(k.open(&mut dg, &mut replay).unwrap(), pt);
        assert_eq!(replay.highest, number(&d["seq"]));
        assert!(Payload::decode(&pt, 16, d["dir"] == "h2c").is_some());
        assert!(k.open(&mut bytes(&d["bytes"]), &mut replay).is_err());
    }
    for d in list(&v["bad_datagrams"]) {
        let mut replay = Replay::default();
        assert!(key(d, 0x11223344).open(&mut bytes(&d["bytes"]), &mut replay).is_err());
        assert_eq!(replay.highest, 0);
    }
    let mut replay = Replay::default();
    for (seq, ok) in list(&v["replay"]["seqs"]).iter().zip(list(&v["replay"]["accepted"])) {
        let n = number(seq);
        assert_eq!(replay.check(n), *ok);
        if replay.check(n) {
            replay.update(n);
        }
    }
}

fn part(seq: u32, index: u16, count: u16) -> Fragment<'static> {
    Fragment { seq, index, count, epoch: 1, flags: 0, len: count.into(), sent: 0, data: &[0] }
}

#[test]
fn loss_vectors() {
    let v = vectors();
    for case in list(&v["deadline"]) {
        assert_eq!(deadline(case["srtt_ms"].as_u64().map(|r| r * 1000)), number(&case["deadline_ms"]) * 1000);
    }
    for case in list(&v["abandon"]) {
        let mut s = Stream::default();
        let srtt = case["srtt_ms"].as_u64().map(|t| t * 1000);
        for a in list(&case["arrivals"]) {
            // An optional fifth element marks a retransmission (bit2).
            let flags = if a.get(4).and_then(|r| r.as_u64()) == Some(1) { RETRANSMIT } else { 0 };
            let f = Fragment { flags, ..part(number(&a[1]) as u32, number(&a[2]) as u16, number(&a[3]) as u16) };
            s.add(f, 1, number(&a[0]) * 1000, srtt);
        }
        s.expire(number(&case["now_ms"]) * 1000, srtt);
        assert_eq!(serde_json::json!(s.abandoned), case["abandoned"], "{}", case["name"]);
    }
    for case in list(&v["abandon"]) {
        let mut s = Stream::default();
        // Production order: insert as read, expire on the worker's next tick.
        let srtt = case["srtt_ms"].as_u64().map(|t| t * 1000);
        for a in list(&case["arrivals"]) {
            // An optional fifth element marks a retransmission (bit2).
            let flags = if a.get(4).and_then(|r| r.as_u64()) == Some(1) { RETRANSMIT } else { 0 };
            let f = Fragment { flags, ..part(number(&a[1]) as u32, number(&a[2]) as u16, number(&a[3]) as u16) };
            s.insert(f, 1, number(&a[0]) * 1000, srtt);
            s.expire(number(&a[0]) * 1000, srtt);
        }
        s.expire(number(&case["now_ms"]) * 1000, srtt);
        assert_eq!(serde_json::json!(s.abandoned), case["abandoned"], "{}", case["name"]);
    }
    for case in list(&v["nack"]) {
        let mut s = Stream::default();
        let srtt = Some(number(&case["srtt_ms"]) * 1000);
        for a in list(&case["arrivals"]) {
            let f = part(number(&a[1]) as u32, number(&a[2]) as u16, number(&a[3]) as u16);
            s.add(f, 1, number(&a[0]) * 1000, srtt);
        }
        let ranges = s.nacks(number(&case["now_ms"]) * 1000, srtt);
        assert_eq!(serde_json::json!(ranges), case["ranges"], "{case}");
    }
}

#[test]
fn a_nacked_tail_splits_into_gaps_without_losing_retry_times() {
    let mut s = Stream::default();
    let rtt = Some(1000);
    assert!(s.add(part(0, 0, 8), 1, 0, rtt));
    assert_eq!(s.nacks(5000, rtt), [(0, 1, 7)]);

    // Progress clears the tail's NACK. Both halves of the gap keep the old retry time.
    assert!(s.add(part(0, 4, 8), 1, 5100, rtt));
    assert!(s.add(part(0, 2, 8), 1, 5200, rtt));
    assert!(!s.add(part(0, 2, 8), 1, 5250, rtt));
    assert_eq!(s.nack_time(rtt), 10000);
    assert!(s.nacks(9999, rtt).is_empty());
    assert_eq!(s.nacks(10000, rtt), [(0, 1, 1), (0, 3, 1)]);
    assert_eq!(s.nacks(10200, rtt), [(0, 5, 3)]);

    // A repair splits the tail again, without resetting its NACK on either side.
    assert!(s.add(Fragment { flags: RETRANSMIT, ..part(0, 6, 8) }, 1, 10300, rtt));
    assert_eq!(s.nacks(15000, rtt), [(0, 1, 1), (0, 3, 1)]);
    assert_eq!(s.nacks(15200, rtt), [(0, 5, 1), (0, 7, 1)]);
}

#[test]
fn receiving_the_last_fragment_still_waits_for_earlier_gaps() {
    let mut s = Stream::default();
    let msg = HostMsg::VideoFrame {
        frame_id: 47,
        capture_time_us: 0,
        flags: FRAME_FLAG_KEYFRAME,
        rects: None,
        data: (0..4000).map(|i| i as u8).collect(),
    }
    .encode();
    let parts = fragments(0, RESYNC, &msg);
    let fragment = |index: usize| {
        let Payload::Fragment(f) = Payload::decode(&parts[index], 1151, true).unwrap() else { unreachable!() };
        f
    };
    for i in [0, 2, 3] {
        assert!(s.add(fragment(i), 1151, 0, None));
    }
    assert!(!s.add(fragment(3), 1151, 1, None));
    assert!(s.ready.is_empty());
    assert_eq!(s.nacks(2000, None), [(0, 1, 1)]);
    assert!(s.add(fragment(1), 1151, 2100, None));
    assert_eq!(s.ready.len(), 1);
    assert_eq!(s.ready[0].encode(), msg);
    assert_eq!(s.nack_time(None), u64::MAX);
}

#[test]
fn nack_limit_retry_and_header_consistency() {
    let mut s = Stream::default();
    for i in (1..140).step_by(2) {
        assert!(s.add(part(0, i, 140), 1, 0, None));
    }
    let rtt = Some(8000);
    assert_eq!(s.nacks(2000, rtt).len(), 64);
    assert_eq!(s.nacks(2001, rtt).len(), 6);
    assert!(!s.add(Fragment { flags: INDEPENDENT, ..part(0, 0, 140) }, 1, 3000, rtt));
    assert!(!s.add(part(0, 0, 141), 1, 3000, rtt));
    assert!(s.add(Fragment { flags: 4, ..part(0, 0, 140) }, 1, 3000, rtt));
    assert!(s.nacks(11999, rtt).is_empty());
    let ranges = s.nacks(12000, rtt);
    assert_eq!(ranges.len(), 63);
    assert_eq!(ranges[0], (0, 2, 1));
    assert_eq!(s.nacks(12001, rtt).len(), 6);

    let mut s = Stream::default();
    assert!(s.add(part(1, 0, 1), 1, 0, None));
    assert_eq!(s.nacks(2000, None), [(0, 0, 65535)]);
    assert!(s.add(part(0, 1, 3), 1, 3000, None));
    assert!(s.nacks(51999, None).is_empty());
    assert_eq!(s.nacks(52000, None), [(0, 0, 1), (0, 2, 1)]);
}

fn offer() -> Offer {
    Offer { version: 1, port: 7420, conn_id: 42, max_datagram: 1200, h2c: [1; 32], c2h: [2; 32] }
}
fn path(udp: bool, epoch: u16) -> VideoPath {
    VideoPath { udp, epoch, first_seq: 0 }
}
fn frame(id: u32, flags: u8, len: usize) -> Vec<u8> {
    HostMsg::VideoFrame { frame_id: id, capture_time_us: 0, flags, rects: None, data: vec![7; len] }.encode()
}

fn fragments(seq: u32, flags: u8, msg: &[u8]) -> Vec<Vec<u8>> {
    msg.chunks(1151)
        .enumerate()
        .map(|(i, data)| {
            Payload::Fragment(Fragment {
                flags,
                epoch: 1,
                seq,
                len: msg.len(),
                count: msg.len().div_ceil(1151) as u16,
                index: i as u16,
                sent: 0,
                data,
            })
            .encode()
        })
        .collect()
}

fn send(r: &mut Receiver, n: u64, pt: &[u8], now: u64) {
    let mut dg = Key::new(&offer().h2c, 42).seal(n, pt);
    r.receive(&mut dg, now);
    r.tick(now);
}

fn ids(r: &Receiver) -> Vec<u32> {
    r.events
        .iter()
        .filter_map(|ev| match ev {
            Event::Video(HostMsg::VideoFrame { frame_id, .. }) => Some(*frame_id),
            _ => None,
        })
        .collect()
}

fn reports(r: &Receiver) -> Vec<Feedback> {
    let key = Key::new(&offer().c2h, 42);
    let mut replay = Replay::default();
    r.events
        .iter()
        .filter_map(|ev| {
            let Event::Send(data) = ev else {
                return None;
            };
            let mut dg = data.clone();
            let pt = key.open(&mut dg, &mut replay).unwrap();
            match Payload::decode(pt, 1151, false).unwrap() {
                Payload::Feedback(f) => Some(f),
                _ => None,
            }
        })
        .collect()
}

#[test]
fn scripted_loss_reordering_and_lost_resync() {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    let a = fragments(0, RESYNC, &frame(0, FRAME_FLAG_KEYFRAME, 2500));
    send(&mut r, 0, &a[2], 0);
    send(&mut r, 0, &a[2], 1); // replay
    send(&mut r, 2, &a[0], 2);
    assert!(ids(&r).is_empty());
    r.path(path(true, 1), 10);
    send(&mut r, 1, &fragments(2, 0, &frame(2, 0, 1))[0], 500);
    r.tick(2499);
    assert_eq!(reports(&r)[0].nacks, [(0, 1, 1)]);
    r.tick(4499);
    let fb = reports(&r).pop().unwrap();
    assert_eq!(fb.nacks, [(1, 0, 65535)]);
    assert_eq!((fb.highest, fb.packets, fb.next, fb.delay), (2, 3, 0, 0));
    let mut retry = a[1].clone();
    retry[1] |= 4;
    send(&mut r, 3, &retry, 11000);
    send(&mut r, 4, &fragments(1, 4, &frame(1, 0, 1))[0], 12000);
    assert_eq!(ids(&r), [0, 1, 2]);

    send(&mut r, 5, &fragments(3, 0, &frame(3, 0, 1500))[0], 13000);
    send(&mut r, 6, &fragments(4, 0, &frame(4, 0, 1))[0], 14000);
    r.tick(193999);
    assert_eq!(reports(&r).last().unwrap().resync_after, u32::MAX);
    r.tick(194000);
    // The immediate report is gated by the previous NACK's 2 ms minimum gap.
    r.tick(195999);
    assert_eq!(reports(&r).last().unwrap().resync_after, 3);
    // Lose part of the first replacement keyframe. A sharp keyframe cannot resync the base.
    send(&mut r, 7, &fragments(5, RESYNC, &frame(5, FRAME_FLAG_KEYFRAME, 1500))[1], 196000);
    send(&mut r, 8, &fragments(6, INDEPENDENT, &frame(6, FRAME_FLAG_KEYFRAME | FRAME_FLAG_SHARP, 1))[0], 197000);
    send(&mut r, 9, &fragments(7, 0, &frame(7, 0, 1))[0], 198000);
    r.tick(376000);
    assert_eq!(reports(&r).last().unwrap().resync_after, 5);
    assert_eq!(ids(&r), [0, 1, 2]);
    send(&mut r, 10, &fragments(8, RESYNC, &frame(8, FRAME_FLAG_KEYFRAME, 1))[0], 444000);
    send(&mut r, 11, &fragments(9, 0, &frame(9, 0, 1))[0], 445000);
    assert_eq!(ids(&r), [0, 1, 2, 8, 9]);
    r.tick(455000);
    let fb = reports(&r).pop().unwrap();
    assert_eq!((fb.next, fb.packets, fb.resync_after), (10, 12, u32::MAX));
}

#[test]
fn shuffled_delivery_is_ordered() {
    for seed in 1..=32 {
        let mut state = seed;
        let mut next = || {
            state = (state * 48271u64) % 2147483647;
            state
        };
        let mut s = Stream::default();
        let mut order: Vec<u32> = (0..100).collect();
        for i in 0..100 {
            order.swap(i, next() as usize % 100);
        }
        for (time, &seq) in order.iter().enumerate() {
            let (msg_flags, frag_flags) = if seq == 0 { (FRAME_FLAG_KEYFRAME, RESYNC) } else { (0, 0) };
            let msg = frame(seq, msg_flags, 1);
            let f = Fragment { seq, len: msg.len(), data: &msg, flags: frag_flags, ..part(seq, 0, 1) };
            if next() % 5 == 0 {
                continue;
            }
            s.add(f, 1151, time as u64, None);
            s.add(f, 1151, time as u64, None);
        }
        for seq in 0..100 {
            let (msg_flags, frag_flags) = if seq == 0 { (FRAME_FLAG_KEYFRAME, RESYNC) } else { (0, 0) };
            let msg = frame(seq, msg_flags, 1);
            s.add(Fragment { seq, len: msg.len(), data: &msg, flags: frag_flags, ..part(seq, 0, 1) }, 1151, 100, None);
        }
        assert_eq!(s.ready.len(), 100);
        for (i, msg) in s.ready.iter().enumerate() {
            assert!(matches!(msg,HostMsg::VideoFrame{frame_id,..} if *frame_id==i as u32));
        }
    }
}

/// After a pause or burst loss, a complete base resync keyframe is delivered at once instead of
/// waiting for dead earlier messages to hit their deadlines (§9.3).
#[test]
fn skips_incomplete_frames_to_complete_resync_keyframe() {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.path(path(true, 1), 10);
    send(&mut r, 0, &fragments(0, RESYNC, &frame(0, FRAME_FLAG_KEYFRAME, 1))[0], 100);
    assert_eq!(ids(&r), [0]);

    // Missing msg 1 (unseen) and msg 2 (incomplete). Neither a sharp keyframe (msg 3),
    // nor a non-resync P-frame (msg 4), nor an incomplete resync keyframe (msg 5) skips ahead.
    send(&mut r, 1, &fragments(2, 0, &frame(2, 0, 1500))[0], 1000);
    send(&mut r, 2, &fragments(3, INDEPENDENT, &frame(3, FRAME_FLAG_KEYFRAME | FRAME_FLAG_SHARP, 1))[0], 1500);
    send(&mut r, 3, &fragments(4, 0, &frame(4, 0, 1))[0], 2000);
    let key5 = fragments(5, RESYNC, &frame(5, FRAME_FLAG_KEYFRAME, 1500));
    send(&mut r, 4, &key5[0], 2500);
    assert_eq!(ids(&r), [0]);

    // Completing msg 5 jumps straight over 1..=4 without waiting for their 180+ ms deadlines,
    // delivers 5 immediately, and drops all NACKs for the skipped frames.
    send(&mut r, 5, &key5[1], 3000);
    assert_eq!(ids(&r), [0, 5]);
    r.tick(15_000);
    let fb = reports(&r).pop().unwrap();
    assert_eq!((fb.next, fb.resync_after), (6, u32::MAX));
    assert!(fb.nacks.is_empty());

    // An incomplete resync keyframe in between is also skipped when a later complete one arrives.
    let mut s = Stream::default();
    let k0 = frame(0, FRAME_FLAG_KEYFRAME, 1);
    s.add(Fragment { seq: 0, len: k0.len(), data: &k0, flags: RESYNC, ..part(0, 0, 1) }, 1151, 0, None);
    let bad = frame(1, 0, 1500);
    let bad_p = fragments(1, 0, &bad);
    let Payload::Fragment(f1) = Payload::decode(&bad_p[0], 1151, true).unwrap() else { unreachable!() };
    s.add(f1, 1151, 1000, None);
    let k2_big = fragments(2, RESYNC, &frame(2, FRAME_FLAG_KEYFRAME, 1500));
    let Payload::Fragment(f2) = Payload::decode(&k2_big[0], 1151, true).unwrap() else { unreachable!() };
    s.add(f2, 1151, 2000, None);
    let k3 = frame(3, FRAME_FLAG_KEYFRAME, 1);
    s.add(Fragment { seq: 3, len: k3.len(), data: &k3, flags: RESYNC, ..part(3, 0, 1) }, 1151, 3000, None);
    let delivered: Vec<u32> = s.ready.iter().map(|m| match m { HostMsg::VideoFrame { frame_id, .. } => *frame_id, _ => unreachable!() }).collect();
    assert_eq!(delivered, [0, 3]);
    assert_eq!(s.abandoned, [1, 2]);
}

/// The host sends only the first part of a keyframe before it hears from the viewer, which says nothing
/// before `VideoPath`: late on TCP, that costs no keyframe.
#[test]
fn a_late_video_path_keeps_the_keyframe() {
    let parts = fragments(0, RESYNC, &frame(0, 1, 100_000));
    let mut r = Receiver::new(&offer(), None, 0, 0);
    for (i, p) in parts.iter().enumerate() {
        if i == 28 {
            r.path(path(true, 1), 300_000);
            assert!(ids(&r).is_empty());
        }
        send(&mut r, i as u64, p, if i < 28 { 1000 } else { 303_000 });
    }
    r.tick(303_000);
    assert_eq!(ids(&r), [0]);
}

#[test]
fn early_buffer_expiry_retries_and_dead_paths() {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    let f = fragments(0, RESYNC, &frame(0, 1, 3)).remove(0);
    send(&mut r, 0, &f, 0);
    r.path(path(true, 1), 1_000_000);
    assert!(ids(&r).is_empty());
    send(&mut r, 1, &f, 1_000_001);
    r.config();
    send(&mut r, 2, &f, 1_000_003);
    let mut new = f.clone();
    new[2] = 2;
    send(&mut r, 3, &new, 1_000_004);
    r.path(path(true, 2), 1_000_005);
    assert_eq!(ids(&r), [0, 0]);
    r.events.clear();
    r.tick(4_000_005);
    assert!(matches!(r.events.as_slice(), [Event::Close { epoch: 2, reason: 1 }, Event::Path(false)]));
    r.events.clear();
    send(&mut r, 4, &Payload::Probe { ack: false, id: 20, sent: 1 }.encode(), 4_000_006);
    assert!(r.events.is_empty());
    assert!(r.path(path(false, 2), 4_000_007));

    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.path(path(true, 1), 0);
    send(&mut r, 0, &fragments(1, 0, &frame(1, 0, 1))[0], 100);
    r.tick(180100);
    assert_eq!(reports(&r).last().unwrap().resync_after, 0);
    r.tick(2_180_099);
    assert!(!r.events.iter().any(|e| matches!(e, Event::Close { .. })));
    r.events.clear();
    r.tick(2_180_100);
    assert!(matches!(r.events.as_slice(), [Event::Close { epoch: 1, reason: 2 }, Event::Path(false)]));
}

#[test]
fn video_path_off_may_carry_epoch_zero() {
    // §9.7: VideoPath(0, 0, 0) ends a path that never carried an epoch; VideoPath(1, 0) is invalid.
    let off = [PATH, 0, 0, 0, 0, 0, 0, 0];
    assert!(matches!(Control::decode(&off), Some(Control::Path(VideoPath { udp: false, epoch: 0, first_seq: 0 }))));
    assert!(Control::decode(&[PATH, 1, 0, 0, 0, 0, 0, 0]).is_none());
}

#[test]
fn any_video_path_off_ends_a_closed_path() {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.path(path(true, 1), 0);
    r.fail(2);
    r.events.clear();
    // The host's fallback for a newer epoch crossed the viewer's UdpClose (§9.7).
    assert!(r.path(path(false, 2), 1));
    assert!(r.events.is_empty());
    // A path that never carried an epoch ends with VideoPath(0, 0, 0).
    let mut r = Receiver::new(&offer(), None, 0, 0);
    assert!(r.path(path(false, 0), 0));
}

#[test]
fn invalid_transitions_and_retries() {
    for invalid in [path(true, 1), VideoPath { first_seq: 1, ..path(true, 3) }, path(false, 1)] {
        let mut r = Receiver::new(&offer(), None, 1, 0);
        r.path(path(true, 2), 0);
        r.config();
        r.events.clear();
        assert!(!r.path(invalid, 1));
        assert!(matches!(r.events.as_slice(), [Event::Close { epoch: 2, reason: 3 }, Event::Path(false)]));
        assert!(r.path(path(false, 2), 2));
    }
    let mut r = Receiver::new(&offer(), None, 2, 0);
    r.path(path(true, 2), 0);
    assert!(matches!(r.events.as_slice(), [Event::Close { epoch: 0, reason: 3 }]));
}

#[test]
fn lost_independent_frame_does_not_interrupt_base() {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.path(path(true, 1), 0);
    send(&mut r, 0, &fragments(0, RESYNC, &frame(1, 1, 1))[0], 1);
    send(&mut r, 1, &fragments(1, INDEPENDENT, &frame(2, FRAME_FLAG_SHARP, 1600))[0], 2);
    send(&mut r, 2, &fragments(2, 0, &frame(20, 0, 1))[0], 3);
    r.tick(180003);
    assert_eq!(ids(&r), [1, 20]);
    assert_eq!(reports(&r).last().unwrap().resync_after, u32::MAX);
}

#[test]
fn probes_feedback_and_delay_window() {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    for t in (0..=3_200_000).step_by(10_000) {
        r.tick(t);
    }
    assert_eq!(r.events.len(), 151);
    assert!(matches!(r.events.last(), Some(Event::Close { epoch: 0, reason: 1 })));
    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.tick(0);
    send(&mut r, 0, &Payload::Probe { ack: true, id: 0, sent: 0 }.encode(), 6000);
    r.tick(20000);
    send(&mut r, 1, &Payload::Probe { ack: true, id: 1, sent: 20000 }.encode(), 42000);
    // srtt = (7 * 6 + 22) / 8 = 8 ms, deadline 52 ms.
    send(&mut r, 2, &Payload::Probe { ack: true, id: 100, sent: 0 }.encode(), 45000);
    r.path(path(true, 1), 50000);
    send(&mut r, 3, &fragments(0, INDEPENDENT, &frame(0, FRAME_FLAG_SHARP, 1500))[0], 51000);
    send(&mut r, 4, &fragments(1, 0, &frame(1, 0, 1))[0], 61000);
    r.tick(110999);
    assert!(ids(&r).is_empty());
    r.tick(111000);
    assert_eq!(ids(&r), [1]);
    let last = &reports(&r)[1];
    assert_eq!((last.delay, last.packets, last.bytes), (10000, 5, 3 * 46 + 1200 + 49 + 15));
    r.tick(2_052_000);
    assert_eq!(reports(&r).last().unwrap().delay, 0);
}

// Real TCP record layer, UDP socket and worker. The host intentionally offers on loopback.
#[test]
fn socket_loopback() {
    // Only an explicit loss can mean the viewer rightly gave up on a late repair.
    for attempt in 1..=5 {
        match loopback_session(attempt) {
            Ok(()) => return,
            Err(LoopbackError::Loss(why)) => eprintln!("{why}"),
            Err(LoopbackError::Failed(why)) => panic!("{why}"),
        }
    }
    panic!("the viewer gave up a frame in every attempt");
}

#[derive(Debug)]
enum LoopbackError {
    Loss(String),
    Failed(String),
}

#[derive(Debug, PartialEq)]
enum Step {
    VideoConfig,
    SharpLayerConfig,
    VideoPath(bool),
    VideoFrame(u32),
    Closed,
}

fn expect_step(
    attempt: u8,
    epoch: u8,
    expected: Step,
    event: Result<NetEvent, mpsc::RecvTimeoutError>,
) -> Result<(), LoopbackError> {
    use LoopbackError::{Failed, Loss};
    let why = |got: String| format!("attempt {attempt}, epoch {epoch}: expected {expected:?}, got {got}");
    let actual = match event.map_err(|e| Failed(why(format!("{e:?}"))))? {
        NetEvent::Msg(HostMsg::VideoConfig(_)) => Step::VideoConfig,
        NetEvent::Msg(HostMsg::SharpLayerConfig(_)) => Step::SharpLayerConfig,
        NetEvent::Msg(HostMsg::VideoFrame { frame_id, .. }) => Step::VideoFrame(frame_id),
        NetEvent::VideoPath(up) => Step::VideoPath(up),
        NetEvent::Closed(_) if expected == Step::Closed => return Ok(()),
        NetEvent::Closed(reason) => return Err(Failed(why(format!("Closed({reason})")))),
        NetEvent::UdpLoss { abandoned, resyncs } => {
            return Err(Loss(why(format!("UdpLoss({abandoned} abandoned, {resyncs} resyncs)"))))
        }
        NetEvent::Msg(m) => return Err(Failed(why(format!("{m:?}")))),
        NetEvent::StreamCaps(n) => return Err(Failed(why(format!("StreamCaps({n})")))),
        NetEvent::StreamState { stream, .. } => return Err(Failed(why(format!("StreamState({stream})")))),
        NetEvent::Stream(stream, _) => return Err(Failed(why(format!("Stream({stream})")))),
    };
    if actual == expected {
        Ok(())
    } else {
        Err(Failed(why(format!("{actual:?}"))))
    }
}

#[test]
fn a_wrong_frame_is_not_retryable_loss() {
    let wrong = NetEvent::Msg(HostMsg::decode_slice(&frame(999, 0, 1)).unwrap());
    let Err(LoopbackError::Failed(why)) = expect_step(2, 1, Step::VideoFrame(1), Ok(wrong)) else { panic!() };
    assert_eq!(why, "attempt 2, epoch 1: expected VideoFrame(1), got VideoFrame(999)");
}

// Let the real sender schedule and validate probes. Lose its first one deliberately.
// Keep its packet numbering when the script takes over to drop a fragment.
fn probe_viewer(udp: &UdpSocket, peer: std::net::SocketAddr, probe: &mut [u8], attempt: u8) -> u64 {
    use super::sender::{Event, Sender};
    use std::io::ErrorKind;
    let start = Instant::now();
    let mut sender = Sender::new(&offer(), peer, 20_000_000, 0);
    assert_eq!(sender.poll(0).datagrams.len(), 1);
    assert!(sender.receive(probe, peer, 0), "attempt {attempt}: invalid viewer probe");
    let mut buf = [0; 1200];
    loop {
        let now = start.elapsed().as_micros() as u64;
        let output = sender.poll(now);
        for (packet, to) in output.datagrams {
            udp.send_to(&packet, to).unwrap();
        }
        match output.events.as_slice() {
            [Event::Up] => return sender.stats.datagrams,
            [] => {}
            events => panic!("attempt {attempt}: expected probe acknowledgement, got {events:?}"),
        }
        let wait = sender.next_wake(now).saturating_sub(now).max(1);
        udp.set_read_timeout(Some(Duration::from_micros(wait))).unwrap();
        match udp.recv_from(&mut buf) {
            Ok((n, from)) => assert!(
                sender.receive(&mut buf[..n], from, start.elapsed().as_micros() as u64),
                "attempt {attempt}: invalid datagram while waiting for probe acknowledgement"
            ),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => panic!("attempt {attempt}: receiving probe acknowledgement: {e}"),
        }
    }
}

// Dropping finish cancels the host at the next checkpoint, including during NACK wait.
fn loopback_viewer(
    attempt: u8,
    rx: &mpsc::Receiver<NetEvent>,
    finish: mpsc::Sender<()>,
    timeout: Duration,
) -> Result<(), LoopbackError> {
    use Step::*;
    let next = |epoch, step| expect_step(attempt, epoch, step, rx.recv_timeout(timeout));
    let finish_epoch = |epoch| {
        finish.send(()).map_err(|_| LoopbackError::Failed(format!("attempt {attempt}: host left before epoch {epoch} finished")))
    };
    next(1, VideoConfig)?;
    next(1, VideoPath(true))?;
    next(1, VideoFrame(1))?;
    next(1, VideoFrame(2))?;
    finish_epoch(1)?;
    next(2, VideoConfig)?;
    next(2, SharpLayerConfig)?;
    next(2, VideoFrame(3))?;
    finish_epoch(2)?;
    next(2, VideoPath(false))?;
    next(2, VideoFrame(4))?;
    next(3, VideoConfig)?;
    next(3, VideoPath(true))?;
    next(3, VideoFrame(5))?;
    finish_epoch(3)?;
    next(3, VideoPath(false))?;
    next(3, Closed)
}

fn loopback_session(attempt: u8) -> Result<(), LoopbackError> {
    use crate::identity::Identity;
    use crate::net::{
        tests::{auth, hello, TestUi},
        Connection,
    };
    use crate::testhost::{serve_with, HostCfg};
    use std::io::Write;
    let host = Identity::generate();
    let viewer = Identity::generate();
    let mut cfg = HostCfg::new(host.clone());
    cfg.paired.push(viewer.public());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let (finish, done) = mpsc::channel();
    let timeout = Duration::from_secs(5);
    let server = std::thread::spawn(move || {
        let finished = |stage: &str| match done.recv_timeout(timeout) {
            Ok(()) => true,
            Err(mpsc::RecvTimeoutError::Disconnected) => false, // the viewer already reported why
            Err(e) => panic!("attempt {attempt}: waiting for {stage}: {e}"),
        };
        serve_with(listener.accept().unwrap().0, &cfg, |mut tcp, mut seal, mut open| {
            let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
            udp.set_read_timeout(Some(timeout)).unwrap();
            let mut o = offer();
            o.port = udp.local_addr().unwrap().port();
            let mut input = tcp.try_clone().unwrap();
            let mut record = |b: &[u8]| tcp.write_all(&seal.seal(b)).unwrap();
            let mut invalid = offer();
            invalid.max_datagram = 575;
            record(&Control::Offer(invalid).encode());
            let mut read = |stage: &str| {
                open.read_record(&mut input, &mut Vec::new())
                    .unwrap_or_else(|e| panic!("attempt {attempt}: waiting for {stage}: {e}"))
            };
            assert_eq!(read("invalid offer rejection"), Control::Answer(0).encode(), "attempt {attempt}: invalid offer");
            record(&Control::Offer(o).encode());
            let answer = read("initial offer answer");
            let Some(Control::Answer(port)) = Control::decode(&answer) else { panic!("attempt {attempt}: expected offer answer") };
            let mut buf = [0; 1200];
            let (n, peer) =
                udp.recv_from(&mut buf).unwrap_or_else(|e| panic!("attempt {attempt}: waiting for initial viewer probe: {e}"));
            assert_eq!(port, peer.port(), "attempt {attempt}: initial viewer probe port");
            let k = Key::new(&offer().c2h, 42);
            let mut replay = Replay::default();
            let mut first_probe = buf[..n].to_vec();
            let probe = k
                .open(&mut first_probe, &mut replay)
                .unwrap_or_else(|e| panic!("attempt {attempt}: opening initial viewer probe: {e:?}"));
            assert!(
                matches!(Payload::decode(probe, 1151, false), Some(Payload::Probe { ack: false, .. })),
                "attempt {attempt}: expected initial viewer probe"
            );
            let first = probe_viewer(&udp, peer, &mut buf[..n], attempt);
            let send = |offset: u64, pt: &[u8]| udp.send_to(&Key::new(&offer().h2c, 42).seal(first + offset, pt), peer).unwrap();
            let config = crate::protocol::VideoConfig {
                width: 64,
                height: 64,
                codec: crate::protocol::Codec::Hevc,
                chroma: 0,
                color: 0,
                scale: 1.0,
            };
            record(&HostMsg::VideoConfig(config).encode());
            record(&Control::Path(path(true, 1)).encode());
            record(&frame(999, 0, 1)); // wrong path
            let a = fragments(0, RESYNC, &frame(1, 1, 1600));
            send(0, &a[1]);
            send(0, &a[1]);
            send(1, &fragments(1, 0, &frame(2, 0, 2))[0]);
            // A viewer which abandons this frame may never send its NACK.
            // Notice cancellation even on a silent socket, and cap the whole wait.
            let until = Instant::now() + timeout;
            loop {
                match done.try_recv() {
                    Err(mpsc::TryRecvError::Disconnected) => return,
                    Ok(()) => panic!("attempt {attempt}: frames delivered before the repair"),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                let left = until.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "attempt {attempt}: timed out waiting for frame 1 NACK (0, 0, 1)");
                udp.set_read_timeout(Some(left.min(Duration::from_millis(50)))).unwrap();
                let n = match udp.recv_from(&mut buf) {
                    Ok((n, _)) => n,
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => continue,
                    Err(e) => panic!("attempt {attempt}: waiting for frame 1 NACK: {e}"),
                };
                let p = k.open(&mut buf[..n], &mut replay)
                    .unwrap_or_else(|e| panic!("attempt {attempt}: opening feedback for frame 1 NACK: {e:?}"));
                if let Some(Payload::Feedback(f)) = Payload::decode(p, 1151, false) {
                    if f.nacks.contains(&(0, 0, 1)) {
                        break;
                    }
                }
            }
            send(2, &a[0]);
            if !finished("frames 1 and 2") {
                return;
            }
            // Epoch 2 races ahead of the TCP config. Keep the same keys and replay state.
            let mut early = fragments(0, RESYNC, &frame(3, 1, 1)).remove(0);
            early[2] = 2;
            send(3, &early);
            record(&HostMsg::VideoConfig(config).encode());
            record(&HostMsg::SharpLayerConfig(config).encode());
            record(&Control::Path(path(true, 2)).encode());
            if !finished("frame 3") {
                return;
            }
            record(&Control::Path(path(true, 2)).encode());
            assert_eq!(read("epoch 2 close"), Control::Close { epoch: 2, reason: 3 }.encode(), "attempt {attempt}: duplicate path");
            record(&Control::Path(path(false, 2)).encode());
            record(&frame(4, 1, 1));

            // Fresh offer, new port and keys. The first packet number is zero again.
            let retry = UdpSocket::bind("127.0.0.1:0").unwrap();
            retry.set_read_timeout(Some(timeout)).unwrap();
            let mut o = offer();
            o.port = retry.local_addr().unwrap().port();
            o.conn_id = 43;
            o.h2c = [3; 32];
            o.c2h = [4; 32];
            let key = Key::new(&o.h2c, o.conn_id);
            record(&Control::Offer(o).encode());
            assert!(matches!(Control::decode(&read("fresh offer answer")), Some(Control::Answer(1..))), "attempt {attempt}: fresh offer");
            let (_, peer) = retry
                .recv_from(&mut buf)
                .unwrap_or_else(|e| panic!("attempt {attempt}: waiting for fresh viewer probe before frame 5: {e}"));
            record(&HostMsg::VideoConfig(config).encode());
            record(&Control::Path(path(true, 3)).encode());
            let mut frame = fragments(0, RESYNC, &frame(5, 1, 1)).remove(0);
            frame[2] = 3;
            retry.send_to(&key.seal(0, &frame), peer).unwrap();
            if !finished("frame 5") {
                return;
            }
            record(&Control::Path(path(false, 3)).encode());
        });
    });
    let mut h = hello();
    if let ClientMsg::ClientHello { codec_caps, .. } = &mut h {
        *codec_caps |= CAP_UDP_VIDEO;
    }
    let mut conn = Connection::connect(&addr.to_string(), &auth(&viewer, Some(host.public()), TestUi::new(true)), &h).unwrap();
    conn.restrict(Default::default());
    let reader = conn.spawn_receiver(move |ev| {
        let _ = tx.send(ev);
    });
    let result = loopback_viewer(attempt, &rx, finish, timeout);
    // Keep rx alive until both workers are gone, even if this attempt lost a frame.
    let host = server.join();
    let viewer = reader.join();
    assert!(host.is_ok(), "attempt {attempt}: host panicked, viewer result: {result:?}");
    assert!(viewer.is_ok(), "attempt {attempt}: reader panicked, viewer result: {result:?}");
    result
}

#[test]
fn pressure_abandons_oldest_and_bounds_large_jumps() {
    let mut s = Stream::default();
    let fragment =
        |seq| Fragment { seq, len: 32 << 20, count: (32usize << 20).div_ceil(1151) as u16, data: &[1; 1151], ..part(seq, 0, 2) };
    for i in 0..3 {
        assert!(s.add(fragment(i), 1151, 0, None));
    }
    assert_eq!(s.next, 1);
    assert_eq!(s.resync_after, Some(0));
    assert!(s.add(part(514, 0, 2), 1, 1, None));
    assert_eq!(s.next, 2);
    assert!(s.add(part(u32::MAX - 1, 0, 2), 1, 2, None));
    assert_eq!(s.next, u32::MAX - 513);
}

#[test]
fn only_video_passes_the_session_filter() {
    let mut r = Receiver::new(&offer(), Some(std::sync::Arc::new(|_| false)), 0, 0);
    r.path(path(true, 1), 0);
    send(&mut r, 0, &fragments(0, RESYNC, &frame(0, 1, 1))[0], 1);
    assert!(ids(&r).is_empty());
    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.path(path(true, 1), 0);
    let pong = HostMsg::Pong { client_time_us: 1, host_time_us: 2 }.encode();
    send(&mut r, 0, &fragments(0, RESYNC, &pong)[0], 1);
    assert!(!r.events.iter().any(|ev| matches!(ev, Event::Video(_))));
}

#[test]
fn paced_large_keyframe_survives_a_short_lan_deadline() {
    let mut s = Stream::default();
    let message = frame(47, FRAME_FLAG_KEYFRAME, 1_500_000);
    let count = message.len().div_ceil(1151) as u16;
    // About 92 Mbit/s over 130 ms. The deadline at a 1 ms RTT is only 40 ms.
    for (i, data) in message.chunks(1151).enumerate() {
        let f = Fragment { flags: RESYNC, len: message.len(), data, ..part(0, i as u16, count) };
        assert!(s.add(f, 1151, i as u64 * 100, Some(1000)));
    }
    assert!(s.abandoned.is_empty());
    assert_eq!(s.ready.len(), 1);
    assert_eq!(s.ready[0].encode(), message);
}

#[test]
fn one_gap_in_a_paced_keyframe_neither_abandons_nor_renacks_it() {
    // §9.3/§9.4: a 6 ms gap at a 1 ms RTT is a silence, so the unsent tail is NACKed once. When
    // the first pass resumes, the silence clock is withdrawn and the tail isn't NACKed again.
    let mut s = Stream::default();
    let message = frame(47, FRAME_FLAG_KEYFRAME, 1_500_000);
    let count = message.len().div_ceil(1151) as u16;
    let mut tail_nacks = 0;
    for (i, data) in message.chunks(1151).enumerate() {
        let at = i as u64 * 100 + if i >= 200 { 6000 } else { 0 };
        if i == 200 {
            let gap = s.nacks(at - 100, Some(1000));
            assert_eq!(gap, vec![(0, 200, count - 200)], "silence NACKs the unsent tail once");
        }
        let f = Fragment { flags: RESYNC, len: message.len(), data, ..part(0, i as u16, count) };
        assert!(s.add(f, 1151, at, Some(1000)));
        tail_nacks += s.nacks(at, Some(1000)).len();
    }
    assert_eq!(tail_nacks, 0, "no NACKs once the first pass resumed");
    assert!(s.abandoned.is_empty());
    assert_eq!(s.ready.len(), 1);
    assert_eq!(s.ready[0].encode(), message);
}

#[test]
fn shuffled_fragments_repeated_repairs_and_deadlines() {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.path(path(true, 1), 0);
    let a = fragments(0, RESYNC, &frame(90, 1, 4000));
    let b = fragments(1, INDEPENDENT, &frame(100, FRAME_FLAG_SHARP, 2000));
    let c = fragments(2, 0, &frame(110, 0, 2000));
    for (i, p) in [&a[3], &b[1], &a[0], &c[1], &a[2], &c[0]].into_iter().enumerate() {
        send(&mut r, i as u64, p, i as u64 * 100);
    }
    assert_eq!(r.wait_ms(500), 2);
    r.tick(2100);
    assert_eq!(reports(&r)[0].nacks, [(0, 1, 1), (1, 0, 1)]);
    r.tick(12100);
    assert_eq!(r.wait_ms(12100), 40);
    r.tick(52100);
    assert_eq!(reports(&r).last().unwrap().nacks, [(0, 1, 1), (1, 0, 1)]);
    let mut repair = a[1].clone();
    repair[1] |= 4;
    send(&mut r, 6, &repair, 53000);
    send(&mut r, 6, &repair, 53001);
    send(&mut r, 7, &repair, 53002);
    assert_eq!(r.drops, 0);
    assert_eq!(ids(&r), [90]);
    r.tick(102100);
    assert_eq!(reports(&r).last().unwrap().nacks, [(1, 0, 1)]);
    send(&mut r, 8, &b[1], 160000);
    r.tick(180100);
    assert_eq!(ids(&r), [90, 110]);
    send(&mut r, 9, &b[0], 180200);
    assert_eq!(ids(&r), [90, 110]);
    assert_eq!(r.drops, 0);
}

#[test]
fn queue_delay_uses_interval_minimum_across_wrap() {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.path(path(true, 1), 0);
    for (seq, t, d) in [(0, 10000u64, -5000i32), (1, 15000, 1000), (2, 20000, 3000)] {
        let mut f = fragments(seq, RESYNC, &frame(seq, 1, 1)).remove(0);
        f[16..20].copy_from_slice(&(t as u32).wrapping_sub_signed(d).to_le_bytes());
        send(&mut r, seq.into(), &f, t);
    }
    r.tick(270000);
    assert_eq!(reports(&r).iter().map(|f| f.delay).collect::<Vec<_>>(), [0, 6000, 0]);
}

// A receiver on epoch 1 with a 1 ms smoothed RTT: the shortest LAN deadline, 40 ms.
fn lan_receiver() -> Receiver {
    let mut r = Receiver::new(&offer(), None, 0, 0);
    r.tick(0);
    send(&mut r, 0, &Payload::Probe { ack: true, id: 0, sent: 0 }.encode(), 1000);
    r.path(path(true, 1), 1000);
    r.events.clear();
    r
}

fn tail_nacks(r: &Receiver) -> Vec<Vec<Range>> {
    reports(r).into_iter().map(|f| f.nacks).filter(|n| !n.is_empty()).collect()
}

#[test]
fn receiver_one_gap_in_a_paced_keyframe_neither_abandons_nor_renacks_it() {
    // #145 at the Receiver: timer ticks between fragments, and one 6 ms gap at a 1 ms RTT.
    let mut r = lan_receiver();
    let message = frame(47, FRAME_FLAG_KEYFRAME, 1_500_000);
    let parts = fragments(0, RESYNC, &message);
    let count = parts.len() as u16;
    let mut at = 2000;
    for (i, p) in parts.iter().enumerate() {
        let next = at + if i == 200 { 6000 } else { 100 };
        send(&mut r, i as u64 + 1, p, at);
        // The worker's timer wakes in between: every 50 µs, and through the gap.
        let mut t = at + 50;
        while t < next {
            r.tick(t);
            t += 50;
        }
        at = next;
    }
    assert!(r.abandoned().is_empty());
    assert_eq!(ids(&r), [47]);
    assert_eq!(tail_nacks(&r), [vec![(0, 201, count - 201)]], "the silence NACKs the unsent tail once");
}

// Datagrams queued in a simulated socket: (arrival time, sealed bytes).
struct Queue(std::collections::VecDeque<(u64, Vec<u8>)>);

impl Queue {
    fn pass(&mut self, reader: &mut Reader, r: &mut Receiver, now: u64) -> Pass {
        let peer = "127.0.0.1:7420".parse().unwrap();
        let pass = reader.pass(
            r,
            |buf| match self.0.front() {
                Some((t, dg)) if *t <= now => {
                    let (_, dg) = self.0.pop_front().unwrap();
                    buf[..dg.len()].copy_from_slice(&dg);
                    Ok((dg.len(), peer))
                }
                _ => Err(std::io::ErrorKind::WouldBlock.into()),
            },
            || now,
        );
        match pass {
            Pass::More => r.tick_backlog(now),
            _ => r.tick(now),
        }
        pass
    }
}

#[test]
fn a_stalled_worker_reads_its_backlog_before_expiring() {
    // About 600 KB paced at 92 Mbit/s. The worker keeps up for 10 ms, then stalls for 50 ms
    // (the handler lock) while the rest of the keyframe queues in the socket.
    let message = frame(48, FRAME_FLAG_KEYFRAME, 600_000);
    let key = Key::new(&offer().h2c, 42);
    let queued = || {
        Queue(
            fragments(0, RESYNC, &message)
                .iter()
                .enumerate()
                .map(|(i, p)| (2000 + i as u64 * 100, key.seal(i as u64 + 1, p)))
                .collect(),
        )
    };
    let peer = "127.0.0.1:7420".parse().unwrap();

    // The old order: timers first, at the read time, abandon a keyframe whose rest is queued.
    let mut old = lan_receiver();
    let mut q = queued();
    for now in (2000..12_000).step_by(100).chain([62_000]) {
        old.tick(now);
        q.pass(&mut Reader::new(peer), &mut old, now);
    }
    assert_eq!(old.abandoned(), [0]);

    let mut r = lan_receiver();
    let mut q = queued();
    let mut reader = Reader::new(peer);
    for now in (2000..12_000).step_by(100) {
        assert_eq!(q.pass(&mut reader, &mut r, now), Pass::Drained);
    }
    let mut now = 62_000;
    let mut passes = 0;
    while q.pass(&mut reader, &mut r, now) == Pass::More {
        passes += 1;
        now += 100;
    }
    assert!(passes >= 6, "the backlog took {passes} passes");
    for now in (now..now + 200_000).step_by(1000) {
        q.pass(&mut reader, &mut r, now);
    }
    assert!(r.abandoned().is_empty());
    assert_eq!(r.drops, 0);
    assert_eq!(ids(&r), [48]);
    // Feedback kept going while the backlog was read.
    assert!(reports(&r).iter().any(|f| f.packets > 100 && f.packets < 500));
}

#[test]
fn backlog_defers_expiry_only_briefly() {
    let mut r = lan_receiver();
    // Frame 0 is missing a fragment and frame 1 has arrived: its clock starts at 2 ms, so it
    // is abandoned at 42 ms.
    let a = fragments(0, RESYNC, &frame(1, FRAME_FLAG_KEYFRAME, 2500));
    send(&mut r, 1, &a[0], 2000);
    send(&mut r, 2, &fragments(1, 0, &frame(2, 0, 1))[0], 2000);
    r.tick_backlog(50_000);
    r.tick_backlog(69_999);
    assert!(r.abandoned().is_empty(), "a backlog may still hold the repair");
    r.tick_backlog(70_000);
    assert_eq!(r.abandoned(), [0]);
}

#[test]
fn losses_are_reported_once() {
    let losses = |r: &mut Receiver| {
        r.report_loss();
        let l: Vec<_> = r.events.iter().filter_map(|e| if let Event::Loss { abandoned, resyncs } = e { Some((*abandoned, *resyncs)) } else { None }).collect();
        r.events.clear();
        l
    };
    let mut r = lan_receiver();
    send(&mut r, 1, &fragments(0, RESYNC, &frame(1, FRAME_FLAG_KEYFRAME, 1))[0], 1000);
    assert_eq!(losses(&mut r), []);
    // Frame 1 never completes and frame 2 depends on it: one frame given up, one keyframe asked for.
    send(&mut r, 2, &fragments(1, 0, &frame(2, 0, 2500))[0], 2000);
    send(&mut r, 3, &fragments(2, 0, &frame(3, 0, 1))[0], 2000);
    r.tick(60_000);
    assert_eq!(r.abandoned(), [1]);
    assert_eq!(losses(&mut r), [(1, 1)]);
    assert_eq!(losses(&mut r), []);

    // A loss just before the stream restarts still counts.
    let mut r = lan_receiver();
    send(&mut r, 1, &fragments(0, RESYNC, &frame(1, FRAME_FLAG_KEYFRAME, 2500))[0], 2000);
    send(&mut r, 2, &fragments(1, 0, &frame(2, 0, 1))[0], 2000);
    r.tick(60_000);
    r.config();
    assert_eq!(losses(&mut r), [(1, 1)]);
}

#[test]
fn receive_errors_are_drops_until_they_persist() {
    use std::io::{Error, ErrorKind};
    let peer: std::net::SocketAddr = "127.0.0.1:7420".parse().unwrap();
    let mut r = lan_receiver();
    let mut reader = Reader::new(peer);
    #[cfg(unix)]
    let msgsize = Error::from_raw_os_error(libc::EMSGSIZE);
    #[cfg(windows)]
    let msgsize = Error::from_raw_os_error(10040);
    let probe = Key::new(&offer().h2c, 42).seal(1, &Payload::Probe { ack: false, id: 5, sent: 1 }.encode());
    let mut script = vec![
        Err(Error::from(ErrorKind::ConnectionReset)),
        Err(msgsize),
        Err(Error::from(ErrorKind::ConnectionRefused)),
        Err(Error::from(ErrorKind::Interrupted)),
        Ok(probe),
        Err(Error::from(ErrorKind::WouldBlock)),
    ]
    .into_iter();
    let pass = reader.pass(
        &mut r,
        |buf| {
            script.next().unwrap().map(|dg| {
                buf[..dg.len()].copy_from_slice(&dg);
                (dg.len(), peer)
            })
        },
        || 2000,
    );
    assert_eq!(pass, Pass::Drained);
    assert_eq!(r.drops, 3);
    r.tick(2000);
    assert_eq!(r.events.len(), 1, "the probe was answered");

    // A failure that isn't about one datagram: a pass gives up after 64 in a row that also last
    // 100 ms, and a datagram in between starts the count again.
    let mut calls = 0;
    let pass = reader.pass(
        &mut r,
        |_| {
            calls += 1;
            if calls == 40 {
                Ok((0, "127.0.0.2:7420".parse().unwrap()))
            } else {
                Err(Error::other("socket gone"))
            }
        },
        || 3000,
    );
    assert_eq!(pass, Pass::More);
    let pass = reader.pass(&mut r, |_| Err(Error::other("socket gone")), || 3000);
    assert_eq!(pass, Pass::More, "64 errors within a millisecond are a blip, not a dead socket");
    let pass = reader.pass(&mut r, |_| Err(Error::other("socket gone")), || 102_999);
    assert_eq!(pass, Pass::More);
    let pass = reader.pass(&mut r, |_| Err(Error::other("socket gone")), || 103_000);
    assert_eq!(pass, Pass::Failed);
}

#[test]
fn the_host_is_matched_by_ip_and_port() {
    use std::net::{SocketAddr, SocketAddrV6};
    let ip = "fd7a:115c:a1e0::1".parse().unwrap();
    let peer = SocketAddr::V6(SocketAddrV6::new(ip, 7420, 0, 0));
    assert!(from_peer(SocketAddr::V6(SocketAddrV6::new(ip, 7420, 0x12345, 3)), peer));
    assert!(!from_peer(SocketAddr::V6(SocketAddrV6::new(ip, 7421, 0, 0)), peer));
    assert!(!from_peer("[fd7a:115c:a1e0::2]:7420".parse().unwrap(), peer));
    assert!(from_peer("10.0.10.5:9".parse().unwrap(), "10.0.10.5:9".parse().unwrap()));
}

// The handler panics here to stand in for a panic in the worker's own code. A panic in the real
// handler would poison its mutex, and the TCP reader would end the session on its next lock.
#[test]
fn a_worker_that_dies_showing_udp_turns_the_overlay_back_to_tcp() {
    use crate::crypto::Sealer;
    use crate::net::{NetEvent, Sender};
    let host = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut o = offer();
    o.port = host.local_addr().unwrap().port();
    let sender = Sender::with_writer(Box::new(std::io::sink()), None, Sealer::new(&[7; 32]));
    let (tx, rx) = mpsc::channel();
    let start = Path::start(host.local_addr().unwrap(), None, |_| {}, o, 0, 0, sender, None, move |ev| {
        // A handler that panics on UDP takes the worker down with it.
        assert!(!matches!(ev, NetEvent::VideoPath(true)), "handler failure");
        tx.send(ev).unwrap();
    });
    let udp = start.unwrap();
    let mut last_epoch = 0;
    assert!(udp.change(Change::Path(path(true, 1)), &mut last_epoch), "the worker is gone");
    assert!(matches!(rx.recv_timeout(Duration::from_secs(5)), Ok(NetEvent::VideoPath(false))));
    assert!(!udp.shown());
    // Only once.
    assert!(udp.change(Change::Path(path(false, 1)), &mut last_epoch));
    assert!(rx.try_recv().is_err());
}

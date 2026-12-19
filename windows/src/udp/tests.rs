use super::crypto::{Key, Replay};
use super::receiver::{Event, Receiver};
use super::stream::{deadline, Stream};
use super::wire::*;
use crate::protocol::{ClientMsg, HostMsg, CAP_UDP_VIDEO, FRAME_FLAG_KEYFRAME, FRAME_FLAG_SHARP};
use crate::util::unhex;
use serde_json::Value;
use std::net::{TcpListener, UdpSocket};
use std::sync::mpsc;
use std::time::Duration;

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
            let msg = frame(seq, FRAME_FLAG_KEYFRAME, 1);
            let f = Fragment { seq, len: msg.len(), data: &msg, flags: RESYNC, ..part(seq, 0, 1) };
            if next() % 5 == 0 {
                continue;
            }
            s.add(f, 1151, time as u64, None);
            s.add(f, 1151, time as u64, None);
        }
        for seq in 0..100 {
            let msg = frame(seq, FRAME_FLAG_KEYFRAME, 1);
            s.add(Fragment { seq, len: msg.len(), data: &msg, flags: RESYNC, ..part(seq, 0, 1) }, 1151, 100, None);
        }
        assert_eq!(s.ready.len(), 100);
        for (i, msg) in s.ready.iter().enumerate() {
            assert!(matches!(msg,HostMsg::VideoFrame{frame_id,..} if *frame_id==i as u32));
        }
    }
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
    send(&mut r, 3, &fragments(0, 0, &frame(0, 0, 1500))[0], 51000);
    send(&mut r, 4, &fragments(1, RESYNC, &frame(1, 1, 1))[0], 61000);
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
    use crate::identity::Identity;
    use crate::net::{
        tests::{auth, hello, TestUi},
        Connection, NetEvent,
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
            let mut read = || open.read_record(&mut input, &mut Vec::new()).unwrap();
            assert_eq!(read(), Control::Answer(0).encode());
            record(&Control::Offer(o).encode());
            let answer = read();
            let Some(Control::Answer(port)) = Control::decode(&answer) else { panic!() };
            let mut buf = [0; 1200];
            let (n, peer) = udp.recv_from(&mut buf).unwrap();
            assert_eq!(port, peer.port());
            let k = Key::new(&offer().c2h, 42);
            let mut replay = Replay::default();
            let probe = k.open(&mut buf[..n], &mut replay).unwrap();
            assert!(matches!(Payload::decode(probe, 1151, false), Some(Payload::Probe { ack: false, .. })));
            let send = |seq, pt: &[u8]| udp.send_to(&Key::new(&offer().h2c, 42).seal(seq, pt), peer).unwrap();
            send(0, &Payload::Probe { ack: false, id: 9, sent: 12 }.encode());
            loop {
                let (n, _) = udp.recv_from(&mut buf).unwrap();
                let p = k.open(&mut buf[..n], &mut replay).unwrap();
                if matches!(Payload::decode(p, 1151, false), Some(Payload::Probe { ack: true, id: 9, sent: 12 })) {
                    break;
                }
            }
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
            send(1, &a[1]);
            send(1, &a[1]);
            send(2, &fragments(1, 0, &frame(2, 0, 2))[0]);
            loop {
                let (n, _) = udp.recv_from(&mut buf).unwrap();
                let p = k.open(&mut buf[..n], &mut replay).unwrap();
                if let Some(Payload::Feedback(f)) = Payload::decode(p, 1151, false) {
                    if f.nacks.contains(&(0, 0, 1)) {
                        break;
                    }
                }
            }
            send(3, &a[0]);
            done.recv_timeout(timeout).unwrap();
            // Epoch 2 races ahead of the TCP config. Keep the same keys and replay state.
            let mut early = fragments(0, RESYNC, &frame(3, 1, 1)).remove(0);
            early[2] = 2;
            send(4, &early);
            record(&HostMsg::VideoConfig(config).encode());
            record(&HostMsg::SharpLayerConfig(config).encode());
            record(&Control::Path(path(true, 2)).encode());
            done.recv_timeout(timeout).unwrap();
            record(&Control::Path(path(true, 2)).encode());
            assert_eq!(read(), Control::Close { epoch: 2, reason: 3 }.encode());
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
            assert!(matches!(Control::decode(&read()), Some(Control::Answer(1..))));
            let (_, peer) = retry.recv_from(&mut buf).unwrap();
            record(&HostMsg::VideoConfig(config).encode());
            record(&Control::Path(path(true, 3)).encode());
            let mut frame = fragments(0, RESYNC, &frame(5, 1, 1)).remove(0);
            frame[2] = 3;
            retry.send_to(&key.seal(0, &frame), peer).unwrap();
            done.recv_timeout(timeout).unwrap();
            record(&Control::Path(path(false, 3)).encode());
        });
    });
    let mut h = hello();
    if let ClientMsg::ClientHello { codec_caps, .. } = &mut h {
        *codec_caps |= CAP_UDP_VIDEO;
    }
    let mut conn = Connection::connect(&addr.to_string(), &auth(&viewer, Some(host.public()), TestUi::new(true)), &h).unwrap();
    conn.restrict(Default::default());
    let reader = conn.spawn_receiver(move |ev| tx.send(ev).unwrap());
    let next = || rx.recv_timeout(timeout).unwrap();
    assert!(matches!(next(), NetEvent::Msg(HostMsg::VideoConfig(_))));
    assert!(matches!(next(), NetEvent::VideoPath(true)));
    for id in [1, 2] {
        assert!(matches!(next(), NetEvent::Msg(HostMsg::VideoFrame { frame_id, .. }) if frame_id == id));
    }
    finish.send(()).unwrap();
    assert!(matches!(next(), NetEvent::Msg(HostMsg::VideoConfig(_))));
    assert!(matches!(next(), NetEvent::Msg(HostMsg::SharpLayerConfig(_))));
    assert!(matches!(next(), NetEvent::Msg(HostMsg::VideoFrame { frame_id: 3, .. })));
    finish.send(()).unwrap();
    assert!(matches!(next(), NetEvent::VideoPath(false)));
    assert!(matches!(next(), NetEvent::Msg(HostMsg::VideoFrame { frame_id: 4, .. })));
    assert!(matches!(next(), NetEvent::Msg(HostMsg::VideoConfig(_))));
    assert!(matches!(next(), NetEvent::VideoPath(true)));
    assert!(matches!(next(), NetEvent::Msg(HostMsg::VideoFrame { frame_id: 5, .. })));
    finish.send(()).unwrap();
    assert!(matches!(next(), NetEvent::VideoPath(false)));
    assert!(matches!(next(), NetEvent::Closed(_)));
    server.join().unwrap();
    reader.join().unwrap();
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
    let b = fragments(1, 0, &frame(100, 0, 2000));
    let c = fragments(2, RESYNC, &frame(110, 1, 2000));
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

//! Fuzz targets for the UDP video path (PROTOCOL.md §9): the viewer's receiver with its reassembly on
//! whatever a paired host may send, and the host's sender on whatever a paired viewer may send. Both
//! sides have the keys, so every datagram here is authentic.
use super::receiver::{Event, Receiver};
use super::sender::Sender;
use super::wire::*;
use super::crypto::Key;
use crate::fuzz_feed::{keys, Feed};
use crate::protocol::MSG_VIDEO_FRAME;

fn offer() -> Offer {
    let [h2c, c2h] = *keys();
    Offer { version: 1, port: 7421, conn_id: 7, max_datagram: 576, h2c, c2h }
}
const SIZE: usize = 576 - super::crypto::OVERHEAD - FRAGMENT_HEADER;

/// `size` bytes at `index` of a message of `len`, as an honest host would cut it.
fn fragment(f: &mut Feed, epoch: u16) -> Vec<u8> {
    let len = match f.u8() {
        n @ 0..=99 => 1 + usize::from(n) * 16,
        n @ 100..=249 => usize::from(n - 99) * SIZE,
        _ => 1 + f.u32() as usize % (32 << 20),
    };
    let count = len.div_ceil(SIZE);
    let index = f.number() as usize % count;
    let mut data = vec![0x40; SIZE.min(len - index * SIZE)];
    if index == 0 {
        // A video frame with these flags and rects, or none at all.
        let head = [&[MSG_VIDEO_FRAME, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..], f.take(3)].concat();
        let n = head.len().min(data.len());
        data[..n].copy_from_slice(&head[..n]);
    }
    let fragment = Fragment { flags: f.u8() & 0b1110, epoch, seq: f.number() as u32, len, index: index as u16, count: count as u16, sent: f.u16().into(), data: &data };
    Payload::Fragment(fragment).encode()
}

pub(crate) fn receiver(data: &[u8]) {
    let (mut f, host) = (Feed(data), Key::new(&keys()[0], 7));
    let (mut now, mut seq) = (u64::from(f.u32()), 0u64);
    let mut r = Receiver::new(&offer(), None, 0, now);
    let mut epoch = 1;
    r.path(VideoPath { udp: true, epoch, first_seq: 0 }, now);
    while f.more() {
        match f.u8() % 12 {
            0..=5 => {
                let e = if f.u8() < 230 { epoch } else { f.u16() };
                let plain = fragment(&mut f, e);
                r.receive(&mut host.seal(seq, &plain), now);
                seq += 1;
            }
            6 => {
                let plain = f.piece();
                r.receive(&mut host.seal(seq, plain), now);
                seq += f.span();
            }
            7 => now += f.span(),
            8 => r.tick(now),
            9 => r.tick_backlog(now),
            10 => {
                r.config();
                epoch = epoch.saturating_add(1);
                r.path(VideoPath { udp: true, epoch, first_seq: 0 }, now);
            }
            _ => drop(r.path(VideoPath { udp: f.u8() & 1 == 1, epoch: f.u16(), first_seq: f.u8().into() }, now)),
        }
        let _ = r.wait_ms(now);
        r.report_loss();
        for e in r.events.drain(..) {
            if let Event::Send(d) = e {
                assert!(d.len() <= 576, "feedback of {} bytes", d.len());
            }
        }
    }
}

pub(crate) fn sender(data: &[u8]) {
    let home = "192.168.1.2:5000".parse().unwrap();
    let (mut f, viewer) = (Feed(data), Key::new(&keys()[1], 7));
    let (mut now, mut seq, mut epoch) = (u64::from(f.u32()), 0u64, 0);
    let mut s = Sender::new(&offer(), home, 20_000_000, now);
    // The probes it sent, to answer them.
    let (host, mut replay) = (Key::new(&keys()[0], 7), super::crypto::Replay::default());
    let (mut probes, mut sent) = (Vec::new(), 0u64);
    while f.more() {
        let mut hear = |s: &mut Sender, plain: &[u8], from, now| {
            s.receive(&mut viewer.seal(seq, plain), from, now);
            seq += 1;
        };
        match f.u8() % 10 {
            0 | 1 => {
                if let Some((id, sent)) = probes.pop() {
                    hear(&mut s, &Payload::Probe { ack: true, id, sent }.encode(), home, now);
                }
            }
            2 | 3 => {
                let nacks = (0..f.u8() % 65).map(|_| (f.number() as u32, f.number() as u16, 1 | f.number() as u16)).collect();
                let resync_after = if f.u8() < 200 { u32::MAX } else { f.number() as u32 };
                // Below what was sent, or it is ignored.
                let highest = if f.u8() < 230 { f.number() % sent.max(1) } else { f.u64() };
                let fb = Feedback { epoch, next: f.number() as u32, highest, packets: f.number() as u32, bytes: f.number() as u32, delay: f.number() as u32, resync_after, nacks };
                hear(&mut s, &Payload::Feedback(fb).encode(), home, now);
            }
            4 => hear(&mut s, f.piece(), home, now),
            5 => hear(&mut s, f.piece(), "192.168.1.9:5001".parse().unwrap(), now),
            6 => drop(s.enqueue(vec![0x40; 1 + f.u16() as usize * 4], f.u8() & 1 == 1, f.u8() & 1 == 1)),
            7 => {
                epoch += 1;
                s.begin(epoch);
            }
            8 => now += f.span(),
            _ => now = s.next_wake(now).clamp(now, now + 5_000_000),
        }
        for (mut d, _) in s.poll(now).datagrams {
            sent += 1;
            let plain = host.open(&mut d, &mut replay).expect("its own datagram");
            match Payload::decode(plain, SIZE, true).expect("well formed") {
                Payload::Probe { ack: false, id, sent } => probes.push((id, sent)),
                Payload::Probe { .. } | Payload::Fragment(_) => {}
                Payload::Feedback(_) => panic!("feedback from the host"),
            }
        }
    }
}

/// The decoders alone: one encoding for everything that is accepted.
pub(crate) fn wire(data: &[u8]) {
    if let Some(c) = Control::decode(data) {
        assert_eq!(c.encode(), data);
    }
    for from_host in [true, false] {
        if let Some(p) = Payload::decode(data, SIZE, from_host) {
            assert_eq!(p.encode(), data);
        }
    }
}

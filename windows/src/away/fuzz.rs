//! Fuzz targets for the away protocol (docs/AWAY_PROTOCOL.md): the tunnel on whatever a paired computer
//! may send in it, and what is read before anything is proven: the server's messages, STUN answers, rings.
use super::keys::{Pair, TunnelKeys};
use super::link::Link;
use super::tunnel::{Setup, Tunnel, Way};
use super::wire::{self, Frame, FromServer, PacketKey, MAX_PACKET, ROOM};
use super::stun;
use crate::fuzz_feed::Feed;
use crate::identity::Identity;
use std::net::SocketAddr;

fn keys() -> TunnelKeys {
    let (h, v) = (Identity::from_bytes([1; 32]), Identity::from_bytes([2; 32]));
    Pair::host(&h, &v.public()).unwrap().tunnel(&[3; 16], &[4; 16])
}

fn address(n: u8) -> SocketAddr {
    SocketAddr::new([8, 8, 8, n % 24].into(), 3000 + u16::from(n % 2))
}

/// One frame with fields that mostly make sense to a tunnel that has sent `seq` packets.
fn frame(f: &mut Feed, pings: &mut Vec<u64>, seq: u64, out: &mut Vec<u8>) {
    let data = [7; 255];
    match f.u8() % 12 {
        0 => Frame::Ping(f.number()).put(out),
        1 | 2 => Frame::Pong(pings.pop().unwrap_or_default()).put(out),
        3..=5 => Frame::Stream { offset: f.number(), data: &data[..1 + usize::from(f.u8() % 255)] }.put(out),
        6 | 7 => {
            let ranges = (0..1 + f.u8() % 32).map(|i| (if i == 0 { 0 } else { 1 + f.number() as u32 % 9 }, (f.number() as u32).max(1))).collect();
            let largest = if f.u8() < 230 { seq.saturating_sub(1).saturating_sub(f.number()) } else { f.number() };
            Frame::Ack { largest, delay_us: f.number() as u32, credit: f.number(), ranges }.put(out);
        }
        8 => Frame::Addresses((0..1 + f.u8() % 8).map(|_| address(f.u8())).collect()).put(out),
        9 => Frame::Finish(f.number()).put(out),
        10 => Frame::Pad(f.u8().into()).put(out),
        _ => out.extend(f.piece()),
    }
}

pub(crate) fn tunnel(data: &[u8]) {
    let (mut f, keys) = (Feed(data), keys());
    let start = f.u8();
    let viewer = start & 1 == 1;
    let (other, mine) = if viewer { (&keys.h2v, &keys.v2h) } else { (&keys.v2h, &keys.h2v) };
    let (other, mine) = (PacketKey::new(other), PacketKey::new(mine));
    let mut t = Tunnel::new(0, &Setup { viewer, relays: start & 2 == 0, relay_kbps: if start & 4 == 0 { 0 } else { 2000 } }, &keys);
    let (mut now, mut seq, mut sent, mut pings, mut got) = (0, 0u64, 0u64, Vec::new(), Vec::new());
    while f.more() {
        match f.u8() % 10 {
            0..=4 => {
                let from = match f.u8() {
                    0..=127 => Way::Relay,
                    n => Way::Direct(address(n)),
                };
                let mut plain = Vec::new();
                for _ in 0..1 + f.u8() % 4 {
                    let before = plain.len();
                    frame(&mut f, &mut pings, sent, &mut plain);
                    if plain.len() > ROOM {
                        plain.truncate(before);
                    }
                }
                if !plain.is_empty() {
                    t.received(now, from, &mut other.seal(seq, &plain));
                    seq += 1 + if f.u8() < 200 { 0 } else { f.span() };
                }
            }
            5 => drop(t.write(&vec![9; f.u16().into()])),
            6 => drop(t.read(&mut got, f.u16().into())),
            7 => now += f.span(),
            8 => now = t.wake(now).clamp(now, now + 11_000_000),
            _ => match f.u8() % 8 {
                0 => t.finish(),
                1 => t.relay_gone(),
                2 => t.video_sent(now),
                _ => t.set_addresses(vec![address(f.u8())]),
            },
        }
        got.clear();
        let _ = t.wants_addresses();
        let mut n = 0;
        while let Some((_, mut p)) = t.poll(now) {
            n += 1;
            assert!(n < 20_000 && p.len() <= MAX_PACKET, "{n} packets at once");
            sent += 1;
            pings.extend(wire::frames(mine.open(&mut p).expect("its own packet")).filter_map(|f| if let Frame::Ping(id) = f { Some(id) } else { None }));
        }
        pings.drain(..pings.len().saturating_sub(64));
        assert!(t.readable() as u64 <= super::tunnel::BUFFER);
    }
}

/// What the server, a STUN server or anybody who can reach the UDP socket sends.
pub(crate) fn outside(data: &[u8]) {
    if let Some(FromServer::Data { packets, .. }) = wire::from_server(data) {
        let all: usize = wire::packets(packets).inspect(|p| assert!((1..=MAX_PACKET).contains(&p.len()))).map(|p| p.len() + 2).sum();
        assert_eq!(all, packets.len());
    }
    for f in wire::frames(data) {
        // One encoding, but for padding, whose bytes nobody reads.
        let mut b = Vec::new();
        f.put(&mut b);
        assert!(matches!(f, Frame::Pad(_)) || data.windows(b.len()).any(|w| w == b), "{f:?}");
    }
    if stun::is_message(data) {
        let _ = stun::address(data, data[8..20].try_into().unwrap());
    }
    let _ = PacketKey::new(&crate::fuzz_feed::keys()[0]).open(&mut data.to_vec());
    let pair = Pair::host(&Identity::from_bytes([1; 32]), &Identity::from_bytes([2; 32]).public()).unwrap();
    assert!(pair.open_ring(&[1; 32], data).is_none() && pair.open_answer(&[1; 32], &[1; 16], data).is_none());
    if let Some(l) = std::str::from_utf8(data).ok().and_then(Link::parse) {
        assert_eq!(Link::parse(&l.to_string()), Some(l));
    }
}

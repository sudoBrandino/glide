//! What goes over the wire: the meeting point's messages (docs/AWAY_PROTOCOL.md §3), the tunnel's
//! packets and frames (§4), and the addresses that are never sent to (§4.3). Nothing here trusts a length.
use super::keys::Box32;
use crate::crypto::TAG_LEN;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub const VERSION: u8 = 1;
pub const MARKER: u8 = 0xc5;
/// A tunnel packet, all in all.
pub const MAX_PACKET: usize = 1200;
pub const HEADER: usize = 9;
/// Room for frames in one packet.
pub const ROOM: usize = MAX_PACKET - HEADER - TAG_LEN;
pub const MAX_BOXES: usize = 64;
/// A whole `Data` message.
pub const MAX_DATA: usize = 16 * 1024;
const MAX_SEALED: usize = 512;
const MAX_STUN: usize = 4;
pub const MAX_RANGES: usize = 32;
pub const MAX_ADDRESSES: usize = 8;
/// `Stream`'s type, offset and length.
pub const STREAM_HEADER: usize = 11;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }
}

// ------------------------------------------------------------------ meeting messages

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Welcome {
    pub relays: bool,
    /// 0 = none named.
    pub relay_kbps: u32,
    pub stun: Vec<String>,
}

/// Why the server ended a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Nobody,
    TooMany,
    Left,
    Limit,
}

/// What the server says. `Data` stays as it is; `packets` takes it apart.
#[derive(Debug, PartialEq, Eq)]
pub enum FromServer<'a> {
    Welcome(Welcome),
    Ring { call: u32, at: Box32, sealed: &'a [u8] },
    Answer { call: u32, sealed: &'a [u8] },
    Data { call: u32, packets: &'a [u8] },
    End { call: u32, why: End },
    /// A type that this version doesn't know.
    Other,
}

/// None = malformed.
pub fn from_server(msg: &[u8]) -> Option<FromServer<'_>> {
    let mut r = Reader(msg);
    Some(match r.u8()? {
        0x10 => {
            if r.u8()? != VERSION {
                return None;
            }
            let (flags, relay_kbps, n) = (r.u8()?, r.u32()?, r.u8()?);
            if usize::from(n) > MAX_STUN {
                return None;
            }
            let stun = (0..n).map(|_| {
                let len = r.u16()?;
                String::from_utf8(r.take(len.into())?.to_vec()).ok()
            });
            FromServer::Welcome(Welcome { relays: flags & 1 != 0, relay_kbps, stun: stun.collect::<Option<_>>()? })
        }
        0x02 => FromServer::Ring { call: r.u32()?, at: r.array()?, sealed: sealed(r)? },
        0x03 => FromServer::Answer { call: r.u32()?, sealed: sealed(r)? },
        0x04 => {
            let call = r.u32()?;
            (msg.len() <= MAX_DATA && check_packets(r.0)).then_some(FromServer::Data { call, packets: r.0 })?
        }
        0x05 => {
            let call = r.u32()?;
            let why = match r.u8()? {
                1 => End::Nobody,
                2 => End::TooMany,
                4 => End::Limit,
                _ => End::Left,
            };
            r.0.is_empty().then_some(FromServer::End { call, why })?
        }
        _ => FromServer::Other,
    })
}

fn sealed(r: Reader<'_>) -> Option<&[u8]> {
    (1..=MAX_SEALED).contains(&r.0.len()).then_some(r.0)
}

fn check_packets(b: &[u8]) -> bool {
    let mut r = Reader(b);
    while let Some(n) = r.u16() {
        if !(1..=MAX_PACKET).contains(&n.into()) || r.take(n.into()).is_none() {
            return false;
        }
        if r.0.is_empty() {
            return true;
        }
    }
    false
}

/// The packets of a `Data` message that `from_server` accepted.
pub fn packets(b: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut r = Reader(b);
    std::iter::from_fn(move || {
        let n = r.u16()?;
        r.take(n.into())
    })
}

pub fn wait(boxes: &[Box32]) -> Vec<u8> {
    debug_assert!(boxes.len() <= MAX_BOXES);
    let mut m = vec![0x01, boxes.len() as u8];
    m.extend(boxes.iter().flatten());
    m
}

pub fn ring(call: u32, at: &Box32, sealed: &[u8]) -> Vec<u8> {
    [&[0x02][..], &call.to_le_bytes(), at, sealed].concat()
}

pub fn answer(call: u32, sealed: &[u8]) -> Vec<u8> {
    [&[0x03][..], &call.to_le_bytes(), sealed].concat()
}

pub fn end(call: u32, reason: u8) -> Vec<u8> {
    [&[0x05][..], &call.to_le_bytes(), &[reason]].concat()
}

/// Appends `packet` to the `Data` message in `msg`, or starts one. False when it has no room.
pub fn add_data(msg: &mut Vec<u8>, call: u32, packet: &[u8]) -> bool {
    if msg.is_empty() {
        msg.push(0x04);
        msg.extend(call.to_le_bytes());
    } else if msg.len() + 2 + packet.len() > MAX_DATA {
        return false;
    }
    msg.extend((packet.len() as u16).to_le_bytes());
    msg.extend(packet);
    true
}

// ------------------------------------------------------------------ frames

/// The packets that arrived, newest first: `(skip, count)` going down from the largest.
pub type Ranges = Vec<(u32, u32)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame<'a> {
    /// This many zero bytes after the type.
    Pad(usize),
    Ping(u64),
    Pong(u64),
    Stream { offset: u64, data: &'a [u8] },
    Finish(u64),
    Ack { largest: u64, delay_us: u32, credit: u64, ranges: Ranges },
    Addresses(Vec<SocketAddr>),
    Close(u8),
}

impl Frame<'_> {
    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            Frame::Pad(n) => out.resize(out.len() + 1 + n, 0),
            Frame::Ping(id) => put(out, 0x01, &[&id.to_le_bytes()]),
            Frame::Pong(id) => put(out, 0x02, &[&id.to_le_bytes()]),
            Frame::Stream { offset, data } => put(out, 0x03, &[&offset.to_le_bytes(), &(data.len() as u16).to_le_bytes(), data]),
            Frame::Finish(len) => put(out, 0x04, &[&len.to_le_bytes()]),
            Frame::Ack { largest, delay_us, credit, ranges } => {
                put(out, 0x05, &[&largest.to_le_bytes(), &delay_us.to_le_bytes(), &credit.to_le_bytes(), &[ranges.len() as u8]]);
                for (skip, count) in ranges {
                    out.extend(skip.to_le_bytes());
                    out.extend(count.to_le_bytes());
                }
            }
            Frame::Addresses(list) => {
                put(out, 0x06, &[&[list.len() as u8]]);
                for a in list {
                    match a.ip() {
                        IpAddr::V4(ip) => put(out, 4, &[&ip.octets()]),
                        IpAddr::V6(ip) => put(out, 6, &[&ip.octets()]),
                    }
                    out.extend(a.port().to_le_bytes());
                }
            }
            Frame::Close(reason) => put(out, 0x07, &[&[*reason]]),
        }
    }
}

fn put(out: &mut Vec<u8>, kind: u8, parts: &[&[u8]]) {
    out.push(kind);
    parts.iter().for_each(|p| out.extend_from_slice(p));
}

/// The frames of a packet, up to its padding or the first one that is unknown or malformed.
pub struct Frames<'a>(Reader<'a>);

pub fn frames(plain: &[u8]) -> Frames<'_> {
    Frames(Reader(plain))
}

impl<'a> Iterator for Frames<'a> {
    type Item = Frame<'a>;
    fn next(&mut self) -> Option<Frame<'a>> {
        let f = self.parse();
        if f.is_none() {
            self.0 .0 = &[];
        }
        f
    }
}

impl<'a> Frames<'a> {
    fn parse(&mut self) -> Option<Frame<'a>> {
        const END: u64 = 1 << 63;
        let r = &mut self.0;
        Some(match r.u8()? {
            0x00 => Frame::Pad(std::mem::take(&mut r.0).len()),
            0x01 => Frame::Ping(r.u64()?),
            0x02 => Frame::Pong(r.u64()?),
            0x03 => {
                let (offset, n) = (r.u64()?, r.u16()?);
                let data = r.take(n.into())?;
                (n > 0 && offset < END - u64::from(n)).then_some(Frame::Stream { offset, data })?
            }
            0x04 => Frame::Finish(r.u64().filter(|n| *n < END)?),
            0x05 => {
                let (largest, delay_us, credit, n) = (r.u64()?, r.u32()?, r.u64()?, r.u8()?);
                if !(1..=MAX_RANGES).contains(&n.into()) {
                    return None;
                }
                let (mut ranges, mut left) = (Vec::with_capacity(n.into()), u128::from(largest) + 1);
                for i in 0..n {
                    let (skip, count) = (r.u32()?, r.u32()?);
                    left = left.checked_sub(u128::from(skip) + u128::from(count))?;
                    if count == 0 || (i == 0) != (skip == 0) {
                        return None;
                    }
                    ranges.push((skip, count));
                }
                Frame::Ack { largest, delay_us, credit, ranges }
            }
            0x06 => {
                let n = r.u8()?;
                if !(1..=MAX_ADDRESSES).contains(&n.into()) {
                    return None;
                }
                let list = (0..n).map(|_| {
                    let ip = match r.u8()? {
                        4 => IpAddr::V4(Ipv4Addr::from(r.array::<4>()?)),
                        6 => IpAddr::V6(Ipv6Addr::from(r.array::<16>()?)),
                        _ => return None,
                    };
                    Some(SocketAddr::new(ip, r.u16()?))
                });
                Frame::Addresses(list.collect::<Option<_>>()?)
            }
            0x07 => Frame::Close(r.u8()?),
            _ => return None,
        })
    }
}

// ------------------------------------------------------------------ packets

/// One direction's key.
pub struct PacketKey(ChaCha20Poly1305);

fn nonce(seq: u64) -> Nonce {
    let mut n = Nonce::default();
    n[4..].copy_from_slice(&seq.to_le_bytes());
    n
}

impl PacketKey {
    pub fn new(key: &[u8; 32]) -> Self {
        Self(ChaCha20Poly1305::new(key.into()))
    }

    pub fn seal(&self, seq: u64, plain: &[u8]) -> Vec<u8> {
        debug_assert!((1..=ROOM).contains(&plain.len()));
        let mut out = Vec::with_capacity(HEADER + plain.len() + TAG_LEN);
        out.push(MARKER);
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(plain);
        let (header, data) = out.split_at_mut(HEADER);
        let tag = self.0.encrypt_inout_detached(&nonce(seq), header, data.into()).expect("bounded packet");
        out.extend_from_slice(&tag);
        out
    }

    /// The number a packet claims, before anything about it is checked.
    pub fn claimed(packet: &[u8]) -> Option<u64> {
        let ok = (HEADER + TAG_LEN + 1..=MAX_PACKET).contains(&packet.len()) && packet[0] == MARKER;
        ok.then(|| u64::from_le_bytes(packet[1..HEADER].try_into().expect("8 bytes")))
    }

    /// The frames of a packet with a good tag, decrypted in place.
    pub fn open<'a>(&self, packet: &'a mut [u8]) -> Option<&'a [u8]> {
        let seq = Self::claimed(packet)?;
        let (header, body) = packet.split_at_mut(HEADER);
        let (data, tag) = body.split_at_mut(body.len() - TAG_LEN);
        let tag: [u8; TAG_LEN] = (*tag).try_into().ok()?;
        self.0.decrypt_inout_detached(&nonce(seq), header, data.into(), &Tag::from(tag)).ok()?;
        Some(data)
    }
}

// ------------------------------------------------------------------ addresses

/// Whether a tunnel may send to an address that the other computer, or a packet, named (§4.3).
pub fn may_send(a: &SocketAddr) -> bool {
    a.port() >= 1024
        && match a.ip() {
            IpAddr::V4(ip) => {
                let o = ip.octets();
                !(o[0] == 0 || o[0] >= 224 || ip.is_loopback() || ip.is_link_local() || ip.is_documentation())
            }
            IpAddr::V6(ip) => {
                let s = ip.segments();
                let documentation = s[0] == 0x2001 && s[1] == 0xdb8;
                // ::/96 has the unspecified address and loopback, too.
                let v4_inside = s[..5] == [0; 5] && matches!(s[5], 0 | 0xffff)
                    || s[..6] == [0x64, 0xff9b, 0, 0, 0, 0]
                    || s[..3] == [0x64, 0xff9b, 1]
                    || s[0] == 0x2002
                    || s[..2] == [0x2001, 0];
                let here = matches!(s[0] & 0xffc0, 0xfe80 | 0xfec0);
                !(ip.is_multicast() || here || documentation || v4_inside)
            }
        }
}

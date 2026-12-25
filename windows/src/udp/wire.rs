use crate::protocol::{Reader, Writer};
use zeroize::Zeroize;

pub const OFFER: u8 = 0xb0;
pub const PATH: u8 = 0xb2;
pub const ANSWER: u8 = 0xb1;
pub const MAX_RANGES: usize = 64;
pub const CLOSE: u8 = 0xb3;
pub const INDEPENDENT: u8 = 8;
pub const RESYNC: u8 = 2;
pub const RETRANSMIT: u8 = 4;
pub const FRAGMENT_HEADER: usize = 20;

pub struct Offer {
    pub version: u8,
    pub port: u16,
    pub conn_id: u32,
    pub max_datagram: u16,
    pub h2c: [u8; 32],
    pub c2h: [u8; 32],
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.h2c.zeroize();
        self.c2h.zeroize();
    }
}

impl Offer {
    pub fn encode(&self) -> Vec<u8> {
        Writer::new(OFFER).u8(self.version).u16(self.port).u32(self.conn_id).u16(self.max_datagram).bytes(&self.h2c).bytes(&self.c2h).finish()
    }

    pub fn acceptable(&self) -> bool {
        self.version == 1
            && self.port != 0
            && self.conn_id != 0
            && (576..=1452).contains(&self.max_datagram)
            && self.h2c != [0; 32]
            && self.c2h != [0; 32]
    }
}

#[derive(Clone, Copy)]
pub struct VideoPath {
    pub udp: bool,
    pub epoch: u16,
    pub first_seq: u32,
}

pub enum Control {
    Offer(Offer),
    Answer(u16), // 0 declines
    Path(VideoPath),
    Close { epoch: u16, reason: u8 },
}

impl Control {
    pub fn decode(buf: &[u8]) -> Option<Self> {
        let (&t, body) = buf.split_first()?;
        let mut r = Reader::new(t, body);
        let msg = match t {
            OFFER => Self::Offer(Offer {
                version: r.u8().ok()?,
                port: r.u16().ok()?,
                conn_id: r.u32().ok()?,
                max_datagram: r.u16().ok()?,
                h2c: r.take(32).ok()?.try_into().ok()?,
                c2h: r.take(32).ok()?.try_into().ok()?,
            }),
            ANSWER => {
                let status = r.u8().ok()?;
                let port = r.u16().ok()?;
                if status != u8::from(port == 0) {
                    return None;
                }
                Self::Answer(port)
            }
            CLOSE => {
                let epoch = r.u16().ok()?;
                let reason = r.u8().ok()?;
                if !(1..=3).contains(&reason) {
                    return None;
                }
                Self::Close { epoch, reason }
            }
            PATH => {
                let path = r.u8().ok()?;
                let epoch = r.u16().ok()?;
                // Epoch 0 only ends a path that never carried an epoch: VideoPath(0, 0, 0) (§9.7).
                if path > 1 || (path == 1 && epoch == 0) {
                    return None;
                }
                Self::Path(VideoPath { udp: path == 1, epoch, first_seq: r.u32().ok()? })
            }
            _ => return None,
        };
        (r.remaining() == 0).then_some(msg)
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Offer(o) => o.encode(),
            Self::Answer(port) => Writer::new(ANSWER).u8(u8::from(*port == 0)).u16(*port).finish(),
            Self::Close { epoch, reason } => Writer::new(CLOSE).u16(*epoch).u8(*reason).finish(),
            Self::Path(p) => Writer::new(PATH).u8(p.udp.into()).u16(p.epoch).u32(p.first_seq).finish(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Fragment<'a> {
    pub flags: u8,
    pub epoch: u16,
    pub seq: u32,
    pub len: usize,
    pub index: u16,
    pub count: u16,
    pub sent: u32,
    pub data: &'a [u8],
}

pub type Range = (u32, u16, u16);

#[derive(Debug)]
pub struct Feedback {
    pub epoch: u16,
    pub next: u32,
    pub highest: u64,
    pub packets: u32,
    pub bytes: u32,
    pub delay: u32,
    pub resync_after: u32,
    pub nacks: Vec<Range>,
}

#[derive(Debug)]
pub enum Payload<'a> {
    Fragment(Fragment<'a>),
    Probe { ack: bool, id: u64, sent: u64 },
    Feedback(Feedback),
}

impl<'a> Payload<'a> {
    pub fn decode(buf: &'a [u8], size: usize, from_host: bool) -> Option<Self> {
        let (&t, body) = buf.split_first()?;
        let mut r = Reader::new(t, body);
        let payload = match t {
            1 if from_host => {
                let f = Fragment {
                    flags: r.u8().ok()?,
                    epoch: r.u16().ok()?,
                    seq: r.u32().ok()?,
                    len: r.u32().ok()? as usize,
                    index: r.u16().ok()?,
                    count: r.u16().ok()?,
                    sent: r.u32().ok()?,
                    data: r.rest(),
                };
                if f.flags & !0b1110 != 0
                    || !(1..=32 * 1024 * 1024).contains(&f.len)
                    || size == 0
                    || f.len.div_ceil(size) != usize::from(f.count)
                    || f.index >= f.count
                    || f.data.len() != size.min(f.len - usize::from(f.index) * size)
                {
                    return None;
                }
                Self::Fragment(f)
            }
            2 | 3 => Self::Probe { ack: t == 3, id: r.u64().ok()?, sent: r.u64().ok()? },
            4 if !from_host => {
                let mut fb = Feedback {
                    epoch: r.u16().ok()?,
                    next: r.u32().ok()?,
                    highest: r.u64().ok()?,
                    packets: r.u32().ok()?,
                    bytes: r.u32().ok()?,
                    delay: r.u32().ok()?,
                    resync_after: r.u32().ok()?,
                    nacks: Vec::new(),
                };
                let n = r.u8().ok()? as usize;
                if n > MAX_RANGES {
                    return None;
                }
                for _ in 0..n {
                    let range = (r.u32().ok()?, r.u16().ok()?, r.u16().ok()?);
                    if range.2 == 0 {
                        return None;
                    }
                    fb.nacks.push(range);
                }
                Self::Feedback(fb)
            }
            _ => return None,
        };
        (r.remaining() == 0).then_some(payload)
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Fragment(f) => Writer::new(1)
                .u8(f.flags)
                .u16(f.epoch)
                .u32(f.seq)
                .u32(f.len as u32)
                .u16(f.index)
                .u16(f.count)
                .u32(f.sent)
                .bytes(f.data)
                .finish(),
            Self::Probe { ack, id, sent } => Writer::new(if *ack { 3 } else { 2 }).u64(*id).u64(*sent).finish(),
            Self::Feedback(f) => {
                let mut w = Writer::new(4);
                w.u16(f.epoch)
                    .u32(f.next)
                    .u64(f.highest)
                    .u32(f.packets)
                    .u32(f.bytes)
                    .u32(f.delay)
                    .u32(f.resync_after)
                    .u8(f.nacks.len() as u8);
                for &(seq, first, count) in &f.nacks {
                    w.u32(seq).u16(first).u16(count);
                }
                w.finish()
            }
        }
    }
}

/// A `Control` message for the path of this stream (§13); 0 = the main one's.
pub fn on_stream(stream: u8, m: Vec<u8>) -> Vec<u8> {
    if stream == 0 { m } else { crate::streams::wrap(stream, &m) }
}

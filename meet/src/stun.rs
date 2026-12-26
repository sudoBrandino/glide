//! The address question (RFC 8489, Binding): tells a computer what its packets' source looks like from here.
use std::net::{IpAddr, SocketAddr};

const COOKIE: u32 = 0x2112_a442;

/// The answer to a question, or None. An answer is never longer than its question, so that this
/// server is no use for flooding somebody whose address is forged.
pub fn answer(question: &[u8], from: SocketAddr) -> Option<Vec<u8>> {
    let word = |i: usize| Some(u16::from_be_bytes(question.get(i..i + 2)?.try_into().ok()?));
    let ok = word(0)? == 0x0001 && usize::from(word(2)?) + 20 == question.len() && question.len() <= 548;
    if !ok || question.get(4..8)? != COOKIE.to_be_bytes() {
        return None;
    }
    let id = &question[4..20];
    let port = (from.port() ^ (COOKIE >> 16) as u16).to_be_bytes();
    let (family, ip): (u8, Vec<u8>) = match from.ip().to_canonical() {
        IpAddr::V4(ip) => (1, ip.octets().to_vec()),
        IpAddr::V6(ip) => (2, ip.octets().to_vec()),
    };
    let mut out = vec![0x01, 0x01, 0, 8 + ip.len() as u8];
    out.extend(id);
    out.extend([0x00, 0x20, 0, 4 + ip.len() as u8, 0, family]);
    out.extend(port);
    out.extend(ip.iter().zip(id).map(|(a, b)| a ^ b));
    (out.len() <= question.len()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(extra: usize) -> Vec<u8> {
        let mut q = vec![0, 1, 0, extra as u8];
        q.extend(COOKIE.to_be_bytes());
        q.extend(1..=12);
        q.resize(20 + extra, 0);
        q
    }

    #[test]
    fn answers() {
        let v4: SocketAddr = "192.0.2.1:32853".parse().unwrap();
        let a = answer(&question(28), v4).unwrap();
        // The address bytes of RFC 5769's example (same address and port).
        assert_eq!(a[20..], [0, 0x20, 0, 8, 0, 1, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43]);
        assert_eq!(a[..20], [&[1, 1, 0, 12][..], &question(28)[4..20]].concat());
        assert_eq!(answer(&question(28), "[::ffff:192.0.2.1]:32853".parse().unwrap()), Some(a));
        assert_eq!(answer(&question(28), "[2001:db8::1]:9".parse().unwrap()).unwrap().len(), 44);
        assert!(answer(&question(0), v4).is_none(), "the answer would be longer");
        for i in [0, 1, 3, 4, 7] {
            let mut q = question(28);
            q[i] ^= 0x40;
            assert!(answer(&q, v4).is_none(), "{i}");
        }
        assert!((0..48).all(|n| answer(&question(28)[..n], v4).is_none()));
    }
    /// Everybody can send this, from any address they like.
    #[test]
    fn fuzz_questions() {
        let mut rng = crate::fuzz::Rng::new(2);
        for _ in 0..crate::fuzz::rounds() {
            let extra = 4 * rng.below(8);
            let b = rng.mutate(&question(extra));
            let from: SocketAddr = [([192, 0, 2, 1], 1).into(), ([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 65535).into(), ([0, 0, 0, 0, 0, 0xffff, 1, 2], 0).into()][rng.below(3)];
            crate::fuzz::guard(&b, || {
                if let Some(a) = answer(&b, from) {
                    assert!(a.len() <= b.len() && a[4..20] == b[4..20]);
                }
            });
        }
    }
}

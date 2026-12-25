//! Asking a STUN server for this computer's address on the internet (RFC 8489, Binding), on the
//! tunnel's own sockets.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
pub type Id = [u8; 12];

/// A STUN message, as opposed to the other datagrams on the same socket.
pub fn is_message(b: &[u8]) -> bool {
    b.len() >= 20 && b[0] < 0x40 && b[4..8] == COOKIE
}

/// 48 bytes: `glide-meet` never answers with more than it was asked with.
pub fn question(id: &Id) -> Vec<u8> {
    let mut q = vec![0x00, 0x01, 0, 28];
    q.extend(COOKIE);
    q.extend(id);
    q.extend([0x80, 0x22, 0, 24]); // SOFTWARE
    q.extend(b"Glide                   ");
    q
}

/// The address in the answer to the question with this `id`.
pub fn address(answer: &[u8], id: &Id) -> Option<SocketAddr> {
    if !is_message(answer) || answer[..2] != [0x01, 0x01] || answer[8..20] != *id {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([answer[2], answer[3]]));
    let mut rest = answer.get(20..20 + len)?;
    let mut plain = None;
    while let Some((head, more)) = rest.split_first_chunk::<4>() {
        let (kind, len) = (u16::from_be_bytes([head[0], head[1]]), usize::from(u16::from_be_bytes([head[2], head[3]])));
        let body = more.get(..len)?;
        match kind {
            0x0020 => return mapped(body, &answer[4..20]),
            0x0001 => plain = mapped(body, &[0; 16]),
            _ => {}
        }
        rest = more.get(len.next_multiple_of(4)..).unwrap_or_default();
    }
    plain
}

fn mapped(b: &[u8], mask: &[u8]) -> Option<SocketAddr> {
    let port = u16::from_be_bytes([b.get(2)? ^ mask[0], b.get(3)? ^ mask[1]]);
    let ip: Vec<u8> = b[4..].iter().zip(mask).map(|(a, m)| a ^ m).collect();
    let ip: IpAddr = match b[1] {
        1 => <[u8; 4]>::try_from(ip).ok().filter(|_| b.len() == 8).map(|o| Ipv4Addr::from(o).into())?,
        2 => <[u8; 16]>::try_from(ip).ok().filter(|_| b.len() == 20).map(|o| Ipv6Addr::from(o).into())?,
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        let id = *b"\xb7\xe7\xa7\x01\xbc\x34\xd6\x86\xfa\x87\xdf\xae";
        // RFC 5769 §2.2: SOFTWARE, then XOR-MAPPED-ADDRESS, then more.
        let software = b"\x80\x22\x00\x0btest vector ";
        let xor = b"\x00\x20\x00\x08\x00\x01\xa1\x47\xe1\x12\xa6\x43";
        let make = |parts: &[&[u8]]| {
            let body = parts.concat();
            [&[1, 1, 0, body.len() as u8][..], &COOKIE, &id, &body].concat()
        };
        let want = "192.0.2.1:32853".parse().unwrap();
        assert_eq!(address(&make(&[software, xor, b"\x80\x28\x00\x04abcd"]), &id), Some(want));
        // §2.3, IPv6.
        let v6 = b"\x00\x20\x00\x14\x00\x02\xa1\x47\x01\x13\xa9\xfa\xa5\xd3\xf1\x79\xbc\x25\xf4\xb5\xbe\xd2\xb9\xd9";
        assert_eq!(address(&make(&[v6]), &id), "[2001:db8:1234:5678:11:2233:4455:6677]:32853".parse().ok());
        // The old attribute, only when the other is missing.
        let old = b"\x00\x01\x00\x08\x00\x01\x80\x55\xc0\x00\x02\x01";
        assert_eq!(address(&make(&[old]), &id), Some(want));
        let good = make(&[old, xor]);
        assert_eq!(address(&good, &id), Some(want));
        assert_eq!(address(&good, &[0; 12]), None);
        for n in 0..good.len() {
            assert_eq!(address(&good[..n], &id), None, "{n}");
        }
        let mut b = good;
        for i in 0..b.len() {
            for x in [0, 1, 0x7f, 0xff] {
                let old = std::mem::replace(&mut b[i], x);
                let _ = address(&b, &id);
                b[i] = old;
            }
        }
        let q = question(&id);
        assert!(is_message(&q) && q.len() == 48);
        assert!(!is_message(&[0xc5; 40]) && !is_message(&[0xc1; 40]));
    }
}

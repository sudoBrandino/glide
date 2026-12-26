//! What anybody in the local network can announce, as `avahi-browse` prints it: nothing breaks, the
//! list stays short and what it shows is clean.
use super::*;
#[cfg(test)]
use crate::fuzz_tests::{mutate, Rng};

#[cfg(test)]
const LINES: [&str; 6] = [
    r"=;eth0;IPv4;Studio\032PC;_glide._tcp;local;studio.local;192.168.1.20;7421;",
    r"=;eth0;IPv6;Studio\032PC;_glide._tcp;local;studio.local;fe80::1;7421;",
    r"+;wlan0;IPv4;B\195\188ro\.\\\059;_glide._tcp;local",
    r"-;eth0;IPv4;Studio\032PC;_glide._tcp;local",
    r"=;lo;IPv4;\255\000\027[2J\226\128\174;_glide._tcp;local;x_y-z.local.;10.0.0.1;65535;\;;;",
    "-;eth0;IPv6;Studio\\032PC;_glide._tcp;local\\",
];

pub(crate) fn announcements(input: &[u8]) {
    let (mut list, mut avahi) = (List::default(), Avahi::default());
    for line in String::from_utf8_lossy(input).lines() {
        match avahi.line(line) {
            Some(Event::Seen { id, host, ip, port }) => list.add(&id, &host, ip, port),
            Some(Event::Gone(id)) => {
                list.remove(&id);
                assert!(!list.0.iter().any(|f| f.id == id));
            }
            _ => {}
        }
        assert!(avahi.ways.len() <= 8 * MOST && list.0.len() <= MOST);
    }
    for f in &list.0 {
        assert!(!f.name.is_empty() && f.name.chars().count() <= MOST_NAME.max(f.host.len()) && !f.name.chars().any(char::is_control), "{f:?}");
        assert!(f.port != 0 && !f.host.is_empty() && f.host.len() <= 253 && !f.host.contains([':', '/', ' ']), "{f:?}");
        let _ = (f.address(), f.system());
    }
}

#[test]
fn fuzz_announcements() {
    let (mut rng, _seed) = crate::fuzz_tests::fuzz_rng(39);
    let lines: Vec<Vec<u8>> = LINES.iter().map(|l| l.as_bytes().to_vec()).collect();
    for _ in 0..crate::fuzz_tests::iters() {
        let one = |rng: &mut Rng| if rng.below(3) == 0 { lines[rng.below(lines.len())].clone() } else { mutate(&lines[rng.below(lines.len())], rng, &lines) };
        let input = (0..1 + rng.below(6)).map(|_| one(&mut rng)).collect::<Vec<_>>().join(&b'\n');
        crate::fuzz_tests::guard("nearby", &input, || announcements(&input));
    }
}

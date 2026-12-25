//! What the sessions learned about the lines to their viewers, so that a viewer that connects again
//! doesn't start by filling a slow one. Kept in memory only, for a while.
use crate::udp::Known;
use std::net::{IpAddr, TcpStream};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const KEPT: Duration = Duration::from_secs(600);
const MOST: usize = 64;

/// The viewer, and the two addresses: over another network or a VPN it is another line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Line {
    viewer: [u8; 32],
    ends: (IpAddr, IpAddr),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Learned {
    pub known: Known,
    /// UDP paths that failed.
    pub failures: usize,
}

type Lines = Vec<(Line, Learned, Instant)>;

static LINES: Mutex<Lines> = Mutex::new(Vec::new());

impl Line {
    /// None = there is nothing to learn: the viewer is on this computer.
    pub fn of(viewer: [u8; 32], s: &TcpStream) -> Option<Line> {
        let ip = |a: std::io::Result<std::net::SocketAddr>| a.ok().map(|a| crate::peers::canonical(a.ip()));
        let ends = (ip(s.local_addr())?, ip(s.peer_addr())?);
        (!ends.1.is_loopback()).then_some(Line { viewer, ends })
    }

    /// `rtt`: the new connection's round trip, µs.
    pub fn recall(&self, rtt: u64) -> Option<Learned> {
        recall(&LINES.lock().unwrap_or_else(|e| e.into_inner()), self, rtt, Instant::now())
    }

    pub fn remember(&self, l: Learned) {
        remember(&mut LINES.lock().unwrap_or_else(|e| e.into_inner()), *self, l, Instant::now());
    }
}

fn recall(all: &Lines, line: &Line, rtt: u64, now: Instant) -> Option<Learned> {
    let (_, l, _) = all.iter().find(|(k, _, at)| k == line && now.duration_since(*at) < KEPT)?;
    // Much nearer or farther than it was: the same addresses, but another way between them.
    let was = l.known.rtt.unwrap_or(rtt);
    (rtt <= 2 * was + 20_000 && was <= 2 * rtt + 20_000).then_some(*l)
}

fn remember(all: &mut Lines, line: Line, l: Learned, now: Instant) {
    all.retain(|(k, _, at)| *k != line && now.duration_since(*at) < KEPT);
    if all.len() >= MOST {
        all.remove(0);
    }
    all.push((line, l, now));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_known_for_a_while() {
        let line = |viewer, ip: &str| Line { viewer: [viewer; 32], ends: ("192.0.2.1".parse().unwrap(), ip.parse().unwrap()) };
        let slow = Learned { known: Known { bitrate: 4_000_000, capacity: Some(5e6), rtt: Some(150_000) }, failures: 1 };
        let (mut all, now) = (Lines::new(), Instant::now());
        remember(&mut all, line(1, "198.51.100.1"), slow, now);
        assert_eq!(recall(&all, &line(1, "198.51.100.1"), 170_000, now), Some(slow));
        assert_eq!(recall(&all, &line(1, "198.51.100.1"), 3_000, now), None, "by another way");
        assert_eq!(recall(&all, &line(1, "192.0.2.7"), 170_000, now), None, "on the local network now");
        assert_eq!(recall(&all, &line(2, "198.51.100.1"), 170_000, now), None);
        assert_eq!(recall(&all, &line(1, "198.51.100.1"), 170_000, now + KEPT), None);
        for i in 0..100 {
            remember(&mut all, line(i, "198.51.100.2"), slow, now);
        }
        assert_eq!(all.len(), MOST);
    }
}

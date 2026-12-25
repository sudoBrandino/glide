//! How much of what was written to a TCP connection the other end hasn't confirmed yet.
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};

/// Of a connection that its owner counts the bytes of.
pub struct Unacked {
    #[cfg(windows)]
    left: Left,
}

#[cfg(windows)]
impl Unacked {
    /// Before the owner's first write.
    pub fn new(s: &TcpStream) -> Unacked {
        Unacked { left: Left::new(imp::sent(s).map_or(0, |(out, _)| out)) }
    }

    /// How many bytes the other end has. `written`: those the system took. `given`: those and the ones
    /// it is given now. None = this system doesn't say.
    pub fn confirmed(&self, s: &TcpStream, _written: &AtomicU64, given: &AtomicU64) -> Option<u64> {
        let (out, in_flight) = imp::sent(s)?;
        // Read after it: no byte left that isn't in there.
        Some(self.left.first(out, given.load(Ordering::SeqCst)).saturating_sub(in_flight))
    }
}

#[cfg(not(windows))]
impl Unacked {
    pub fn new(_: &TcpStream) -> Unacked {
        Unacked {}
    }

    pub fn confirmed(&self, s: &TcpStream, written: &AtomicU64, _given: &AtomicU64) -> Option<u64> {
        // Read before it: what is written in between only makes this less.
        let written = written.load(Ordering::SeqCst);
        Some(written.saturating_sub(imp::waiting(s)?))
    }
}

/// How many bytes left for the first time. Windows doesn't document whether what it counts includes the
/// ones it repeats (it was seen to count the ones that ask a full other end for room), so this takes no
/// word for it: whatever is more than there was to send is a repeat.
/// Too much by no more than what the system still kept back at its emptiest since the last repeat, and
/// never too little.
#[cfg(any(windows, test))]
struct Left {
    /// What the system counted besides those, at least.
    besides: AtomicU64,
}

#[cfg(any(windows, test))]
impl Left {
    fn new(besides: u64) -> Left {
        Left { besides: AtomicU64::new(besides) }
    }

    fn first(&self, out: u64, given: u64) -> u64 {
        let least = out.saturating_sub(given);
        out - self.besides.fetch_max(least, Ordering::Relaxed).max(least).min(out)
    }
}

#[cfg(windows)]
mod imp {
    use std::net::TcpStream;
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{WSAIoctl, SIO_TCP_INFO, SOCKET, TCP_INFO_v0};

    /// Bytes that left, and of those the ones without an answer.
    pub fn sent(s: &TcpStream) -> Option<(u64, u64)> {
        let version = 0u32;
        let mut info = TCP_INFO_v0::default();
        let mut n = 0u32;
        // SAFETY: a socket that is open as long as `s`; both buffers have the sizes given and
        // outlive the call, which isn't overlapped.
        let r = unsafe {
            WSAIoctl(
                SOCKET(s.as_raw_socket() as usize),
                SIO_TCP_INFO,
                Some((&raw const version).cast()),
                size_of::<u32>() as u32,
                Some((&raw mut info).cast()),
                size_of::<TCP_INFO_v0>() as u32,
                &mut n,
                None,
                None,
            )
        };
        (r == 0 && n as usize >= size_of::<TCP_INFO_v0>()).then_some((info.BytesOut, info.BytesInFlight.into()))
    }
}

#[cfg(not(windows))]
mod imp {
    use std::net::TcpStream;

    #[cfg(target_os = "linux")]
    pub fn waiting(s: &TcpStream) -> Option<u64> {
        use std::os::fd::AsRawFd;
        let mut n: libc::c_int = 0;
        // SAFETY: a socket that is open as long as `s`; SIOCOUTQ (the same number as TIOCOUTQ)
        // writes one int.
        let r = unsafe { libc::ioctl(s.as_raw_fd(), libc::TIOCOUTQ, &mut n) };
        (r == 0).then(|| n.max(0) as u64)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn waiting(_: &TcpStream) -> Option<u64> {
        None
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    #[test]
    fn counts_what_the_other_end_does_not_take() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        // Small on this side, or its system takes and confirms all that the other one accepts.
        socket2::SockRef::from(&l).set_recv_buffer_size(16 << 10).unwrap();
        let mut a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let mut b = l.accept().unwrap().0;
        a.write_all(&[1; 1000]).unwrap();
        b.read_exact(&mut [0; 1000]).unwrap();
        let u = Unacked::new(&a);
        socket2::SockRef::from(&a).set_send_buffer_size(256 << 10).unwrap();
        a.set_nonblocking(true).unwrap();
        let written = AtomicU64::new(0);
        // Until nothing more has fit here and there for a while.
        let mut last = Instant::now();
        while last.elapsed() < Duration::from_millis(200) {
            match a.write(&[2; 65536]) {
                Ok(n) => {
                    written.fetch_add(n as u64, Ordering::SeqCst);
                    last = Instant::now();
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        let all = written.load(Ordering::SeqCst);
        let n = u.confirmed(&a, &written, &written).unwrap();
        assert!(n < all, "{n} of {all}");
        b.read_exact(&mut vec![0; all as usize]).unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        while u.confirmed(&a, &written, &written) != Some(all) {
            assert!(Instant::now() < until, "{:?} of {all}", u.confirmed(&a, &written, &written));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn repeats_are_not_taken_for_new_bytes() {
        let l = Left::new(500);
        assert_eq!(l.first(500, 0), 0);
        // A write is under way: 3000 of its 4000 bytes left.
        assert_eq!(l.first(3500, 4000), 3000);
        // All of it left, and 700 bytes twice, while the connection never comes to rest.
        assert_eq!(l.first(5200, 4000), 4000);
        assert_eq!(l.first(6200, 9000), 5000);
        // 300 more twice: seen once nothing is kept back.
        assert_eq!(l.first(9900, 9000), 8700);
        assert_eq!(l.first(10_500, 9000), 9000);
        assert_eq!(l.first(11_500, 20_000), 10_000);
    }

    #[test]
    fn a_count_without_repeats_stays() {
        let l = Left::new(0);
        assert_eq!([(1000, 1000), (1500, 3000), (3000, 3000)].map(|(out, given)| l.first(out, given)), [1000, 1500, 3000]);
    }
}

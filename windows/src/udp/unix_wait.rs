//! Headless viewer and socket tests on Linux and macOS.
use std::io;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixDatagram;
use std::sync::Arc;

pub(super) struct Wake(UnixDatagram);
impl Wake {
    pub fn signal(&self) {
        let _ = self.0.send(&[1]);
    }
}

pub(super) struct Wait(UnixDatagram);
impl Wait {
    pub fn new(_: &UdpSocket) -> io::Result<(Self, Arc<Wake>)> {
        let (rx, tx) = UnixDatagram::pair()?;
        rx.set_nonblocking(true)?;
        tx.set_nonblocking(true)?;
        Ok((Self(rx), Arc::new(Wake(tx))))
    }

    pub fn wait(&self, socket: &UdpSocket, timeout_ms: u32) -> io::Result<()> {
        let mut fds = [self.0.as_raw_fd(), socket.as_raw_fd()].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        // Both descriptors stay alive for the call, and poll writes only the two revents fields.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout_ms as i32) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        if fds[0].revents != 0 {
            let _ = self.0.recv(&mut [0]);
        }
        Ok(())
    }
}

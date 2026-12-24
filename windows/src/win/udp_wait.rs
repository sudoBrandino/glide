//! A readable UDP socket and TCP path changes share one wait. SO_RCVTIMEO can
//! round a short NACK deadline up to a Windows scheduler tick.
use std::io;
use std::net::UdpSocket;
use std::os::windows::io::AsRawSocket;
use std::sync::Arc;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::Networking::WinSock::*;
use windows::Win32::System::Threading::WaitForMultipleObjects;

pub(crate) struct Wake(WSAEVENT);

impl Wake {
    fn new() -> io::Result<Self> {
        unsafe { WSACreateEvent().map(Self).map_err(io::Error::other) }
    }

    pub fn signal(&self) {
        unsafe {
            let _ = WSASetEvent(self.0);
        }
    }

    fn handle(&self) -> HANDLE {
        let WSAEVENT(event) = self.0;
        HANDLE(event as *mut _)
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        unsafe {
            let _ = WSACloseEvent(self.0);
        }
    }
}

/// Winsock otherwise fails the next recv with WSAECONNRESET (or WSAENETRESET) when an ICMP
/// port-unreachable (or TTL-expired) answers one of our sends: an error for every stray probe.
pub(crate) fn ignore_icmp_resets(socket: &UdpSocket) -> io::Result<()> {
    let off: u32 = 0;
    for code in [SIO_UDP_CONNRESET, SIO_UDP_NETRESET] {
        let mut returned = 0u32;
        // `off` outlives the synchronous call; no output buffer, no overlapped I/O.
        let result = unsafe {
            WSAIoctl(
                SOCKET(socket.as_raw_socket() as usize),
                code,
                Some(&off as *const u32 as *const _),
                std::mem::size_of::<u32>() as u32,
                None,
                0,
                &mut returned,
                None,
                None,
            )
        };
        if result != 0 {
            let e = io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0);
            let name = if code == SIO_UDP_CONNRESET { "SIO_UDP_CONNRESET" } else { "SIO_UDP_NETRESET" };
            return Err(io::Error::new(e.kind(), format!("{name}: {e}")));
        }
    }
    Ok(())
}

/// Waits as short as 1 ms while it lives.
pub(crate) struct ShortWaits(bool);
impl ShortWaits {
    pub fn new() -> Self {
        Self(unsafe { timeBeginPeriod(1) } == 0)
    }
}
impl Drop for ShortWaits {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                timeEndPeriod(1);
            }
        }
    }
}

pub(crate) struct Wait {
    wake: Arc<Wake>,
    readable: Wake,
    _short: ShortWaits,
}

impl Wait {
    pub fn new(socket: &UdpSocket) -> io::Result<(Self, Arc<Wake>)> {
        let wake = Arc::new(Wake::new()?);
        let readable = Wake::new()?;
        unsafe {
            if WSAEventSelect(SOCKET(socket.as_raw_socket() as usize), Some(readable.0), FD_READ as i32) != 0 {
                return Err(io::Error::from_raw_os_error(WSAGetLastError().0));
            }
            Ok((Self { wake: wake.clone(), readable, _short: ShortWaits::new() }, wake))
        }
    }

    pub fn wait(&self, socket: &UdpSocket, timeout_ms: u32) -> io::Result<()> {
        unsafe {
            let result = WaitForMultipleObjects(&[self.wake.handle(), self.readable.handle()], false, timeout_ms);
            if result == WAIT_OBJECT_0 {
                WSAResetEvent(self.wake.0).map_err(io::Error::other)?;
            } else if result.0 == WAIT_OBJECT_0.0 + 1 {
                let mut events = WSANETWORKEVENTS::default();
                if WSAEnumNetworkEvents(SOCKET(socket.as_raw_socket() as usize), self.readable.0, &mut events) != 0 {
                    return Err(io::Error::from_raw_os_error(WSAGetLastError().0));
                }
            } else if result != WAIT_TIMEOUT {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

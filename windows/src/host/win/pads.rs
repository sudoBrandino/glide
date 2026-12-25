//! Game controllers for programs on this PC (docs/design/CONTROLLERS.md). Windows takes virtual controllers
//! only from a driver. The one that many game streaming programs install is ViGEmBus. Its makers have retired
//! it, so Glide neither ships nor installs it, and uses it where it is there already. Each controller is a wired
//! Xbox 360 one, which every game knows.
//!
//! The requests and their layouts are those of ViGEmClient (MIT, Nefarius Software Solutions e.U.),
//! include/ViGEm/km/BusShared.h.

use crate::host::pads::{PadDesk, Rumble, Support, VirtualPad};
use crate::pads::{button, PadKind, PadState};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW, CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_SUCCESS};
use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};

/// What Windows gives programs that use XInput.
const PADS: u8 = 4;
/// The bus's own limit is higher; other programs' controllers count too.
const SERIALS: std::ops::RangeInclusive<u32> = 1..=16;
/// Windows installs a new controller in less.
const READY: Duration = Duration::from_secs(5);
const REQUEST: Duration = Duration::from_secs(1);

const INTERFACE: GUID = GUID::from_u128(0x96E42B22_F5E9_42F8_B043_ED0F932F014F);

const WRITE: u32 = 2;
const READ_WRITE: u32 = 3;
const PLUG_IN: u32 = request(0x000, WRITE);
const CHECK_VERSION: u32 = request(0x002, WRITE);
const WAIT_READY: u32 = request(0x003, WRITE);
const NEXT_RUMBLE: u32 = request(0x200, READ_WRITE);
const SUBMIT: u32 = request(0x201, WRITE);

/// `CTL_CODE(FILE_DEVICE_BUS_EXTENDER, 0x801 + n, METHOD_BUFFERED, access)`
const fn request(n: u32, access: u32) -> u32 {
    0x2A << 16 | access << 14 | (0x801 + n) << 2
}

/// The driver, if somebody installed it.
pub struct Bus;

impl PadDesk for Bus {
    fn support(&self) -> Support {
        match Link::open() {
            Ok(_) => Support::Yes(PADS),
            Err(e) => Support::Missing(e),
        }
    }

    fn plug(&self, _: PadKind, rumble: Rumble) -> Result<Box<dyn VirtualPad>, String> {
        // One link for each: closing it unplugs what came in through it.
        let link = Arc::new(Link::open()?);
        let serial = SERIALS.into_iter().find(|n| link.ask(PLUG_IN, &mut plug_in(*n), REQUEST).is_ok()).ok_or("ViGEmBus takes no more controllers")?;
        // Drivers before 1.17 don't know this one, and the reports below fail for a moment there.
        let _ = link.ask(WAIT_READY, &mut words(&[8, serial]), READY);
        let until = Instant::now() + READY;
        while let Err(e) = link.ask(SUBMIT, &mut report(serial, &PadState::default()), REQUEST) {
            if Instant::now() >= until {
                return Err(format!("the new controller doesn't answer: {e}"));
            }
            thread::sleep(Duration::from_millis(50));
        }
        let l = link.clone();
        let motors = thread::Builder::new().name("glide-rumble".into()).spawn(move || l.rumbles(serial, rumble)).map_err(|e| e.to_string())?;
        Ok(Box::new(Plugged { link, serial, motors: Some(motors) }))
    }
}

struct Plugged {
    link: Arc<Link>,
    serial: u32,
    motors: Option<thread::JoinHandle<()>>,
}

impl VirtualPad for Plugged {
    fn set(&mut self, state: &PadState) -> Result<(), String> {
        self.link.ask(SUBMIT, &mut report(self.serial, state), REQUEST)
    }
}

impl Drop for Plugged {
    fn drop(&mut self) {
        // SAFETY: a valid event.
        let _ = unsafe { SetEvent(self.link.end.0) };
        if let Some(t) = self.motors.take() {
            let _ = t.join();
        }
    }
}

pub(crate) struct Owned(pub HANDLE);

// SAFETY: a handle is a number that any thread may use.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: this is the only owner.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// An open connection to the driver.
struct Link {
    bus: Owned,
    /// Set when the controller goes: ends `rumbles`.
    end: Owned,
}

impl Link {
    fn open() -> Result<Link, String> {
        let path = interfaces(&INTERFACE).into_iter().next().ok_or("Windows needs the ViGEmBus driver for them, and it isn't installed")?;
        // SAFETY: the path ends with 0.
        let bus = unsafe { CreateFileW(PCWSTR(path.as_ptr()), GENERIC_READ.0 | GENERIC_WRITE.0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None) };
        let link = Link { bus: Owned(bus.map_err(|e| format!("ViGEmBus: {}", e.message()))?), end: event()? };
        link.ask(CHECK_VERSION, &mut words(&[8, 1]), REQUEST).map_err(|e| format!("ViGEmBus speaks another version: {e}"))?;
        Ok(link)
    }

    /// One request, answered into `data`.
    fn ask(&self, code: u32, data: &mut [u8], wait: Duration) -> Result<(), String> {
        self.run(code, data, wait.as_millis() as u32)
    }

    fn run(&self, code: u32, data: &mut [u8], ms: u32) -> Result<(), String> {
        let done = event()?;
        let mut ov = OVERLAPPED { hEvent: done.0, ..Default::default() };
        let (p, len, mut n) = (data.as_mut_ptr(), data.len() as u32, 0);
        let out = (code >> 14 & 1 != 0).then_some(p.cast());
        // SAFETY: `data`, `ov` and the event stay in place until the request is over: it has ended, or it
        // is cancelled and waited for.
        unsafe {
            match DeviceIoControl(self.bus.0, code, Some(p.cast_const().cast()), len, out, if out.is_some() { len } else { 0 }, None, Some(&mut ov)) {
                Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => return Err(e.message()),
                _ => {}
            }
            let first = WaitForMultipleObjects(&[done.0, self.end.0], false, ms);
            if first != WAIT_OBJECT_0 {
                let _ = CancelIoEx(self.bus.0, Some(&ov));
            }
            GetOverlappedResult(self.bus.0, &ov, &mut n, true).map_err(|e| e.message())
        }
    }

    /// Hands on what games set the motors to, until the controller goes.
    fn rumbles(&self, serial: u32, rumble: Rumble) {
        loop {
            let mut b = [0; 12];
            b[..8].copy_from_slice(&words(&[12, serial]));
            if self.run(NEXT_RUMBLE, &mut b, INFINITE).is_err() {
                return;
            }
            rumble(u16::from(b[8]) * 257, u16::from(b[9]) * 257);
        }
    }
}

pub(crate) fn event() -> Result<Owned, String> {
    // SAFETY: no pointers but null ones.
    unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map(Owned).map_err(|e| e.message())
}

/// The devices of a kind that are there: paths that end with 0.
pub(crate) fn interfaces(kind: &GUID) -> Vec<Vec<u16>> {
    let mut len = 0;
    // SAFETY: Windows writes the length, and then no more than the list's.
    let list = unsafe {
        if CM_Get_Device_Interface_List_SizeW(&mut len, kind, None, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return vec![];
        }
        let mut list = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(kind, None, &mut list, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return vec![];
        }
        list
    };
    list.split(|c| *c == 0).filter(|p| !p.is_empty()).map(|p| p.iter().copied().chain([0]).collect()).collect()
}

/// Every request starts with its own length.
fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// `VIGEM_PLUGIN_TARGET`: an Xbox 360 controller (0), with the driver's own vendor and product.
fn plug_in(serial: u32) -> Vec<u8> {
    words(&[16, serial, 0, 0])
}

/// `XUSB_SUBMIT_REPORT`, whose sticks are positive upwards.
fn report(serial: u32, s: &PadState) -> Vec<u8> {
    const BUTTONS: [(u32, u16); 15] = [
        (button::UP, 0x0001),
        (button::DOWN, 0x0002),
        (button::LEFT, 0x0004),
        (button::RIGHT, 0x0008),
        (button::START, 0x0010),
        (button::BACK, 0x0020),
        (button::LEFT_STICK, 0x0040),
        (button::RIGHT_STICK, 0x0080),
        (button::LEFT_SHOULDER, 0x0100),
        (button::RIGHT_SHOULDER, 0x0200),
        (button::GUIDE, 0x0400),
        (button::SOUTH, 0x1000),
        (button::EAST, 0x2000),
        (button::WEST, 0x4000),
        (button::NORTH, 0x8000),
    ];
    let up = |v: i16| v.checked_neg().unwrap_or(i16::MAX);
    let mut b = words(&[20, serial]);
    b.extend(BUTTONS.iter().filter(|(ours, _)| s.buttons & ours != 0).fold(0, |all, (_, x)| all | x).to_le_bytes());
    b.extend([(s.left_trigger >> 8) as u8, (s.right_trigger >> 8) as u8]);
    for v in [s.left_x, up(s.left_y), s.right_x, up(s.right_y)] {
        b.extend(v.to_le_bytes());
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_those_of_the_driver() {
        assert_eq!([PLUG_IN, CHECK_VERSION, WAIT_READY], [0x2AA004, 0x2AA00C, 0x2AA010]);
        assert_eq!([NEXT_RUMBLE, SUBMIT], [0x2AE804, 0x2AA808]);
    }

    #[test]
    fn a_report_is_an_xbox_360_controllers() {
        let s = PadState { buttons: button::SOUTH | button::UP | button::PADDLE_1, left_trigger: 0xffff, right_trigger: 0x80ff, left_x: -2, left_y: i16::MIN, right_x: i16::MAX, right_y: 1 };
        let mut want = vec![20, 0, 0, 0, 3, 0, 0, 0];
        want.extend([0x01, 0x10, 0xff, 0x80]);
        want.extend([0xfe, 0xff, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0xff]);
        assert_eq!(report(3, &s), want);
        assert_eq!(plug_in(1).len(), 16);
    }
}

//! This PC's game controllers for `viewer::pads`: Xbox ones and those that act like them through XInput, which has
//! to be asked again and again, and PlayStation ones through their raw reports.

use crate::host::win::pads::{event, interfaces, Owned};
use crate::pads::sony::{self, Model};
use crate::pads::{button, PadKind, PadState, STATE_SPACING};
use crate::viewer::pads::{Id, News, Source, Waker, Want};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{s, w, BOOL, GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Register_Notification, CM_Unregister_Notification, CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_0, CM_NOTIFY_FILTER_0_0, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CR_SUCCESS, HCMNOTIFICATION,
};
use windows::Win32::Devices::HumanInterfaceDevice::{HidD_FlushQueue, HidD_FreePreparsedData, HidD_GetPreparsedData, HidP_GetCaps, HIDP_CAPS, HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA};
use windows::Win32::Foundation::{ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Threading::{CreateWaitableTimerExW, ResetEvent, SetEvent, SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// GUID_DEVINTERFACE_HID. Xbox controllers have one, too, so its coming and going is news about all of them.
const HID: GUID = GUID::from_u128(0x4D1E55B2_F16F_11CF_88CB_001111000030);
/// An Xbox controller is there for XInput a moment after Windows says that it came. Asking for ones that aren't there
/// takes long, so that happens only for this long.
const SETTLES: Duration = Duration::from_secs(3);
const LOOK_AGAIN: Duration = Duration::from_millis(500);
/// How long a controller that reports all the time may take for the first one.
const FIRST_REPORT: u32 = 30;
const WRITE_LIMIT: u32 = 100;

// XInput.h
const SLOTS: u32 = 4;
type GetState = unsafe extern "system" fn(slot: u32, state: *mut XState) -> u32;
type SetState = unsafe extern "system" fn(slot: u32, motors: *const [u16; 2]) -> u32;

/// XINPUT_STATE
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XState {
    packet: u32,
    buttons: u16,
    triggers: [u8; 2],
    /// Left x and y, right x and y; positive to the right and up.
    sticks: [i16; 4],
}

impl XState {
    fn state(&self) -> PadState {
        const BUTTONS: [(u16, u32); 14] = [
            (0x0001, button::UP),
            (0x0002, button::DOWN),
            (0x0004, button::LEFT),
            (0x0008, button::RIGHT),
            (0x0010, button::START),
            (0x0020, button::BACK),
            (0x0040, button::LEFT_STICK),
            (0x0080, button::RIGHT_STICK),
            (0x0100, button::LEFT_SHOULDER),
            (0x0200, button::RIGHT_SHOULDER),
            (0x1000, button::SOUTH),
            (0x2000, button::EAST),
            (0x4000, button::WEST),
            (0x8000, button::NORTH),
        ];
        let down = |v: i16| v.checked_neg().unwrap_or(i16::MAX);
        let [left_x, left_y, right_x, right_y] = self.sticks;
        PadState {
            buttons: BUTTONS.iter().filter(|(x, _)| self.buttons & x != 0).fold(0, |all, (_, b)| all | b),
            left_trigger: u16::from(self.triggers[0]) * 257,
            right_trigger: u16::from(self.triggers[1]) * 257,
            left_x,
            left_y: down(left_y),
            right_x,
            right_y: down(right_y),
        }
    }
}

struct XInput {
    get: GetState,
    set: SetState,
}

impl XInput {
    fn load() -> Option<XInput> {
        // SAFETY: a library of Windows' own, from its folder; the functions have the types of XInput.h.
        unsafe {
            let lib = LoadLibraryExW(w!("xinput1_4.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let get = GetProcAddress(lib, s!("XInputGetState"))?;
            let set = GetProcAddress(lib, s!("XInputSetState"))?;
            Some(XInput {
                get: std::mem::transmute::<unsafe extern "system" fn() -> isize, GetState>(get),
                set: std::mem::transmute::<unsafe extern "system" fn() -> isize, SetState>(set),
            })
        }
    }

    fn state(&self, slot: u32) -> Option<XState> {
        let mut s = XState::default();
        // SAFETY: the struct that the function fills in.
        (unsafe { (self.get)(slot, &mut s) } == 0).then_some(s)
    }
}

/// A PlayStation controller.
struct Sony {
    path: Vec<u16>,
    model: Model,
    bluetooth: bool,
    /// What Windows wants a written report to be long.
    out: usize,
    file: Owned,
    done: Owned,
    /// Both belong to Windows while `reading`.
    buf: Vec<u8>,
    ov: Box<OVERLAPPED>,
    reading: bool,
}

impl Sony {
    fn open(path: &[u16]) -> Option<Sony> {
        let (model, bluetooth) = sony::model(&String::from_utf16_lossy(path))?;
        // SAFETY: the path ends with 0. Fails if a program keeps the controller to itself.
        let file = Owned(unsafe { CreateFileW(PCWSTR(path.as_ptr()), GENERIC_READ.0 | GENERIC_WRITE.0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None) }.ok()?);
        let mut caps = HIDP_CAPS::default();
        // SAFETY: Windows makes the data, which is freed here, and fills in `caps`.
        unsafe {
            let mut data = PHIDP_PREPARSED_DATA::default();
            if HidD_GetPreparsedData(file.0, &mut data) == 0 {
                return None;
            }
            let known = HidP_GetCaps(data, &mut caps) == HIDP_STATUS_SUCCESS;
            HidD_FreePreparsedData(data);
            // A game pad of the "generic desktop".
            if !known || (caps.UsagePage, caps.Usage) != (1, 5) || caps.InputReportByteLength == 0 {
                return None;
            }
        }
        let done = event().ok()?;
        let buf = vec![0; caps.InputReportByteLength.into()];
        Some(Sony { path: path.into(), model, bluetooth, out: caps.OutputReportByteLength.into(), file, done, buf, ov: Box::default(), reading: false })
    }

    /// Asks for the next report. Err: it is gone.
    fn ask(&mut self) -> Result<(), ()> {
        if self.reading {
            return Ok(());
        }
        *self.ov = OVERLAPPED { hEvent: self.done.0, ..Default::default() };
        // SAFETY: the buffer and `ov` stay where they are until the read is over (`take`, `stop`).
        match unsafe { ReadFile(self.file.0, Some(&mut self.buf), None, Some(&mut *self.ov)) } {
            Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => return Err(()),
            _ => self.reading = true,
        }
        Ok(())
    }

    /// The report that came, if one did.
    fn take(&mut self) -> Result<Option<PadState>, ()> {
        // SAFETY: a valid event.
        if !self.reading || unsafe { WaitForSingleObject(self.done.0, 0) } != WAIT_OBJECT_0 {
            return Ok(None);
        }
        self.reading = false;
        let mut n = 0;
        // SAFETY: the read that `ov` stands for has ended.
        unsafe { GetOverlappedResult(self.file.0, &*self.ov, &mut n, false) }.map_err(|_| ())?;
        Ok(sony::state(self.model, self.bluetooth, &self.buf[..self.buf.len().min(n as usize)]))
    }

    fn stop(&mut self) {
        if std::mem::take(&mut self.reading) {
            let mut n = 0;
            // SAFETY: the read is still going on with this `ov`; it is waited for.
            unsafe {
                let _ = CancelIoEx(self.file.0, Some(&*self.ov));
                let _ = GetOverlappedResult(self.file.0, &*self.ov, &mut n, true);
            }
        }
    }

    /// The state as it is now: what Windows has kept is old.
    fn look(&mut self) -> Result<Option<PadState>, ()> {
        self.stop();
        // SAFETY: a valid device.
        unsafe { HidD_FlushQueue(self.file.0) };
        self.ask()?;
        // SAFETY: a valid event.
        unsafe { WaitForSingleObject(self.done.0, FIRST_REPORT) };
        self.take()
    }

    fn write(&self, mut report: Vec<u8>) -> Result<(), String> {
        report.resize(self.out.max(report.len()), 0);
        let done = event()?;
        let mut ov = OVERLAPPED { hEvent: done.0, ..Default::default() };
        let mut n = 0;
        // SAFETY: the report and `ov` stay in place until the write is over: it has ended, or it is
        // cancelled and waited for.
        unsafe {
            match WriteFile(self.file.0, Some(&report), None, Some(&mut ov)) {
                Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => return Err(e.message()),
                _ => {}
            }
            if WaitForSingleObject(done.0, WRITE_LIMIT) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(self.file.0, Some(&ov));
            }
            GetOverlappedResult(self.file.0, &ov, &mut n, true).map_err(|e| e.message())
        }
    }
}

impl Drop for Sony {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Pad {
    X { slot: u32, packet: Option<u32> },
    Sony(Sony),
}

/// Tells of devices that come and go.
struct Notices(HCMNOTIFICATION);

// SAFETY: a number for Windows, used on one thread at a time.
unsafe impl Send for Notices {}

impl Notices {
    /// `changed` has to outlive it.
    fn start(changed: &Owned) -> Option<Notices> {
        let filter = CM_NOTIFY_FILTER {
            cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            u: CM_NOTIFY_FILTER_0 { DeviceInterface: CM_NOTIFY_FILTER_0_0 { ClassGuid: HID } },
            ..Default::default()
        };
        let mut n = HCMNOTIFICATION::default();
        // SAFETY: a complete filter; the context is the event's handle, which stays valid until this is dropped.
        let r = unsafe { CM_Register_Notification(&filter, Some(changed.0 .0), Some(on_change), &mut n) };
        (r == CR_SUCCESS).then_some(Notices(n))
    }
}

impl Drop for Notices {
    fn drop(&mut self) {
        // SAFETY: registered once. Waits for a call that is running.
        unsafe { CM_Unregister_Notification(self.0) };
    }
}

unsafe extern "system" fn on_change(_: HCMNOTIFICATION, event: *const c_void, _: CM_NOTIFY_ACTION, _: *const CM_NOTIFY_EVENT_DATA, _: u32) -> u32 {
    let _ = SetEvent(HANDLE(event.cast_mut()));
    0
}

/// The controllers of this PC.
pub struct Controllers {
    wake: Arc<Owned>,
    // Before the event that it uses.
    notices: Option<Notices>,
    changed: Owned,
    timer: Option<Owned>,
    xinput: Option<XInput>,
    pads: BTreeMap<Id, Pad>,
    next: Id,
    was: Want,
    /// Look for new ones until then, and next at that time.
    until: Instant,
    again: Instant,
}

/// What `pads::start` needs.
pub fn source() -> Result<(Waker, impl FnOnce() -> Controllers + Send + 'static), String> {
    let wake = Arc::new(event()?);
    let (waker, changed) = (wake.clone(), event()?);
    // SAFETY: a valid event.
    let waker = Box::new(move || drop(unsafe { SetEvent(waker.0) }));
    Ok((waker, move || Controllers::new(wake, changed)))
}

impl Controllers {
    fn new(wake: Arc<Owned>, changed: Owned) -> Controllers {
        // The usual timers are too coarse for states every few milliseconds. Before Windows 10 1803 there is no other.
        // SAFETY: no pointers but null ones.
        let timer = unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.ok().map(Owned);
        let now = Instant::now();
        Controllers { wake, notices: None, changed, timer, xinput: None, pads: BTreeMap::new(), next: 0, was: Want::Nothing, until: now, again: now }
    }

    fn add(&mut self, p: Pad, kind: PadKind, rumble: bool, news: &mut Vec<News>) {
        self.next += 1;
        crate::viewer_log!("game controller: {kind:?}{}", if rumble { ", with rumble" } else { "" });
        self.pads.insert(self.next, p);
        news.push(News::Plugged { id: self.next, kind, rumble });
    }

    /// Finds new ones, and those that are gone.
    fn look_around(&mut self, news: &mut Vec<News>) {
        let paths = interfaces(&HID);
        self.pads.retain(|&id, p| {
            let here = !matches!(p, Pad::Sony(s) if !paths.contains(&s.path));
            if !here {
                news.push(News::Gone { id });
            }
            here
        });
        for path in &paths {
            if self.pads.values().any(|p| matches!(p, Pad::Sony(s) if s.path == *path)) {
                continue;
            }
            if let Some(s) = Sony::open(path) {
                let rumble = !s.bluetooth;
                self.add(Pad::Sony(s), PadKind::PlayStation, rumble, news);
            }
        }
        for slot in 0..SLOTS {
            let known = self.pads.values().any(|p| matches!(p, Pad::X { slot: s, .. } if *s == slot));
            if !known && self.xinput.as_ref().is_some_and(|x| x.state(slot).is_some()) {
                self.add(Pad::X { slot, packet: None }, PadKind::Xbox, true, news);
            }
        }
    }

    /// Waits for the first of the events. True: something of the controllers' own happened.
    fn sleep(&self, limit: Duration, watched: bool) {
        let mut all = vec![self.wake.0, self.changed.0];
        if watched {
            all.extend(self.pads.values().filter_map(|p| match p {
                Pad::Sony(s) if s.reading => Some(s.done.0),
                _ => None,
            }));
        }
        let mut ms = limit.as_millis().max(1) as u32;
        if let Some(t) = self.timer.as_ref().filter(|_| limit < Duration::from_millis(20)) {
            // In units of 100 ns; negative means from now on.
            let due = -(limit.as_nanos() as i64 / 100).max(1);
            // SAFETY: a valid timer and a number that is read at once.
            if unsafe { SetWaitableTimer(t.0, &due, 0, None, None, false) }.is_ok() {
                all.push(t.0);
                ms = INFINITE;
            }
        }
        // At most what Windows can wait for; more PlayStation controllers than that are read as others are.
        all.truncate(63);
        // SAFETY: valid handles.
        unsafe { WaitForMultipleObjects(&all, false, if all.len() == 63 { limit.as_millis().max(1) as u32 } else { ms }) };
    }
}

impl Source for Controllers {
    fn ours(&self) -> bool {
        super::app::input_desktop_is_ours()
    }

    fn wait(&mut self, limit: Duration, want: Want, news: &mut Vec<News>) {
        let was = std::mem::replace(&mut self.was, want);
        let now = Instant::now();
        if want == Want::Nothing {
            self.notices = None;
            news.extend(std::mem::take(&mut self.pads).into_keys().map(|id| News::Gone { id }));
            self.sleep(limit, false);
            // SAFETY: a valid event.
            let _ = unsafe { ResetEvent(self.wake.0) };
            return;
        }
        if was == Want::Nothing {
            self.xinput = self.xinput.take().or_else(XInput::load);
            self.notices = Notices::start(&self.changed);
            (self.until, self.again) = (now, now);
            self.look_around(news);
        }
        let watched = want == Want::States;
        if watched && was != Want::States {
            self.pads.retain(|&id, p| {
                let r = match p {
                    Pad::Sony(s) => s.look(),
                    Pad::X { packet, .. } => {
                        *packet = None;
                        Ok(None)
                    }
                };
                match r {
                    Ok(state) => news.extend(state.map(|state| News::State { id, state })),
                    Err(()) => news.push(News::Gone { id }),
                }
                r.is_ok()
            });
        } else if news.is_empty() {
            let mut limit = limit;
            if watched && self.pads.values().any(|p| matches!(p, Pad::X { .. })) {
                limit = limit.min(STATE_SPACING);
            }
            if now < self.until {
                limit = limit.min(self.again.saturating_duration_since(now));
            }
            self.sleep(limit, watched);
        }
        // SAFETY: valid events. What sets them after this ends the next wait.
        let changed = unsafe {
            let _ = ResetEvent(self.wake.0);
            let changed = WaitForSingleObject(self.changed.0, 0) == WAIT_OBJECT_0;
            let _ = ResetEvent(self.changed.0);
            changed
        };
        let now = Instant::now();
        if changed {
            self.until = now + SETTLES;
        }
        if changed || now < self.until && now >= self.again {
            self.again = now + LOOK_AGAIN;
            self.look_around(news);
        }
        let xinput = self.xinput.as_ref();
        self.pads.retain(|&id, p| {
            let r = match p {
                // It also says when one is gone.
                Pad::X { slot, packet } => match xinput.and_then(|x| x.state(*slot)) {
                    None => Err(()),
                    Some(s) if watched && packet.replace(s.packet) != Some(s.packet) => Ok(Some(s.state())),
                    Some(_) => Ok(None),
                },
                Pad::Sony(s) if watched => s.take().and_then(|state| s.ask().map(|()| state)),
                Pad::Sony(s) => {
                    s.stop();
                    Ok(None)
                }
            };
            match r {
                Ok(state) => news.extend(state.map(|state| News::State { id, state })),
                Err(()) => news.push(News::Gone { id }),
            }
            r.is_ok()
        });
    }

    fn motors(&mut self, id: Id, strong: u16, weak: u16) {
        match self.pads.get(&id) {
            Some(Pad::X { slot, .. }) => {
                if let Some(x) = &self.xinput {
                    // SAFETY: XINPUT_VIBRATION: two numbers, the low motor first.
                    unsafe { (x.set)(*slot, &[strong, weak]) };
                }
            }
            Some(Pad::Sony(s)) => {
                if let Err(e) = s.write(sony::motors(s.model, strong, weak)) {
                    crate::viewer_log!("a controller doesn't rumble: {e}");
                }
            }
            None => {}
        }
    }
}

const _: () = assert!(std::mem::size_of::<XState>() == 16 && std::mem::size_of::<BOOL>() == 4);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xinput_has_up_the_other_way_around() {
        let s = XState { packet: 1, buttons: 0x1001, triggers: [255, 0], sticks: [-32768, -32768, 32767, 1] };
        let want = PadState { buttons: button::SOUTH | button::UP, left_trigger: 65535, right_trigger: 0, left_x: -32768, left_y: 32767, right_x: 32767, right_y: -1 };
        assert_eq!(s.state(), want);
    }

    /// Runs with whatever is plugged in here, which is nothing on a build machine.
    #[test]
    fn it_wakes_up_and_keeps_time() {
        let (wake, make) = source().unwrap();
        let mut c = make();
        let mut news = vec![];
        for want in [Want::Nothing, Want::Presence, Want::States, Want::States, Want::Nothing] {
            wake();
            let t = Instant::now();
            c.wait(Duration::from_secs(20), want, &mut news);
            assert!(t.elapsed() < Duration::from_secs(10), "{want:?}");
            news.clear();
        }
        let t = Instant::now();
        (0..20).for_each(|_| c.sleep(Duration::from_millis(4), true));
        // The coarse timer would take 15 ms each.
        assert!(t.elapsed() >= Duration::from_millis(60) && (c.timer.is_none() || t.elapsed() < Duration::from_millis(250)), "{:?}", t.elapsed());
    }
}

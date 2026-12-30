//! Touch and pen (PROTOCOL.md §3.10) as Windows' synthetic pointers (`InjectSyntheticPointerInput`, Windows 10
//! 1809 and later). Programs get them as from a real touchscreen and pen.
//!
//! Windows forgets a contact it hears nothing about for a moment, though the viewer only says what
//! changed: while anything is down, a thread repeats it. Destroying the device ends its contacts. As with
//! SendInput, the windows of elevated programs and the secure desktop get nothing.

use super::inject::virtual_desktop;
use crate::host::input::{to_pixel, PxRect};
use crate::host::log;
use crate::host::pointer::{Contacts, PointerDevice};
use crate::pointer::{Contact, PenState, Phase, PEN_BARREL, PEN_NO_ROTATION, TOUCH_MAX};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{s, w, Error, BOOL};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::{HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_MODE, POINTER_FEEDBACK_NONE, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0};
use windows::Win32::UI::Input::Pointer::{
    POINTER_FLAGS, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_INFO,
    POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_MASK_PRESSURE, PEN_MASK_ROTATION, PEN_MASK_TILT_X, PEN_MASK_TILT_Y, POINTER_INPUT_TYPE, PT_PEN, PT_TOUCH,
    TOUCH_MASK_CONTACTAREA, TOUCH_MASK_PRESSURE,
};

/// Windows ends contacts after about 100 ms of silence.
const REPEAT: Duration = Duration::from_millis(40);

type Exported = unsafe extern "system" fn() -> isize;
type Create = unsafe extern "system" fn(POINTER_INPUT_TYPE, u32, POINTER_FEEDBACK_MODE) -> HSYNTHETICPOINTERDEVICE;
type Inject = unsafe extern "system" fn(HSYNTHETICPOINTERDEVICE, *const POINTER_TYPE_INFO, u32) -> BOOL;
type Destroy = unsafe extern "system" fn(HSYNTHETICPOINTERDEVICE);

/// Not in every Windows 10, so not among what the program is linked to.
struct Api {
    create: Create,
    inject: Inject,
    destroy: Destroy,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: user32 stays loaded, and these are the functions' documented signatures.
        unsafe {
            let lib = GetModuleHandleW(w!("user32.dll")).ok()?;
            Some(Api {
                create: std::mem::transmute::<Exported, Create>(GetProcAddress(lib, s!("CreateSyntheticPointerDevice"))?),
                inject: std::mem::transmute::<Exported, Inject>(GetProcAddress(lib, s!("InjectSyntheticPointerInput"))?),
                destroy: std::mem::transmute::<Exported, Destroy>(GetProcAddress(lib, s!("DestroySyntheticPointerDevice"))?),
            })
        }
    })
    .as_ref()
}

pub fn available() -> bool {
    api().is_some()
}

struct Device(HSYNTHETICPOINTERDEVICE);

// SAFETY: a handle that any thread may use; only one does at a time (`&mut`).
unsafe impl Send for Device {}

impl Device {
    fn new(kind: POINTER_INPUT_TYPE, count: u32) -> Result<Device, String> {
        let a = api().ok_or("this Windows has no synthetic pointers")?;
        // SAFETY: plain values.
        let d = unsafe { (a.create)(kind, count, POINTER_FEEDBACK_NONE) };
        if d.is_invalid() { Err(format!("no touch or pen: {}", Error::from_thread().message())) } else { Ok(Device(d)) }
    }

    fn inject(&mut self, frame: &[POINTER_TYPE_INFO]) -> Result<(), String> {
        let a = api().ok_or("this Windows has no synthetic pointers")?;
        // SAFETY: an initialized slice and its length.
        let ok = unsafe { (a.inject)(self.0, frame.as_ptr(), frame.len() as u32) };
        if ok.as_bool() { Ok(()) } else { Err(format!("touch or pen didn't get through ({})", Error::from_thread().message())) }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if let Some(a) = api() {
            // SAFETY: created by `new`, destroyed once.
            unsafe { (a.destroy)(self.0) };
        }
    }
}

struct Synthetic {
    /// The displays that are sent, in virtual-desktop pixels, by their streams' numbers (§13; 0 = the main one).
    outputs: BTreeMap<u8, PxRect>,
    touch: Option<Device>,
    pen: Option<Device>,
    /// Which finger has which of the touchscreen's numbers.
    slots: [Option<u8>; TOUCH_MAX],
    /// The pen as Windows was told.
    last_pen: PenState,
}

/// Where normalized (`x`, `y`) of `output` is for synthetic pointers: from the virtual desktop's corner.
fn place(x: f32, y: f32, output: PxRect, desktop: PxRect) -> POINT {
    let (px, py) = to_pixel(x, y, output);
    POINT { x: px - desktop.left, y: py - desktop.top }
}

fn touch_flags(phase: Phase) -> POINTER_FLAGS {
    match phase {
        Phase::Down => POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        Phase::Moved => POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        Phase::Up => POINTER_FLAG_UP,
        Phase::Cancelled => POINTER_FLAG_UP | POINTER_FLAG_CANCELED,
    }
}

/// 0..=65535 → Windows' 0..=1024. Something that touches has some.
fn pressure(p: u16) -> u32 {
    (u32::from(p) * 1024).div_ceil(65535).max(1)
}

fn touch_info(c: &Contact, slot: usize, at: POINT) -> POINTER_TYPE_INFO {
    let info = POINTER_INFO { pointerType: PT_TOUCH, pointerId: slot as u32, pointerFlags: touch_flags(c.phase), ptPixelLocation: at, ..Default::default() };
    let area = RECT { left: at.x - 2, top: at.y - 2, right: at.x + 2, bottom: at.y + 2 };
    let known = if c.pressure == 0 { 0 } else { TOUCH_MASK_PRESSURE };
    let touch = POINTER_TOUCH_INFO { pointerInfo: info, touchMask: TOUCH_MASK_CONTACTAREA | known, rcContact: area, pressure: if known == 0 { 0 } else { pressure(c.pressure) }, ..Default::default() };
    POINTER_TYPE_INFO { r#type: PT_TOUCH, Anonymous: POINTER_TYPE_INFO_0 { touchInfo: touch } }
}

/// The steps from one state of the pen to the next.
fn pen_flags(was: &PenState, now: &PenState) -> Vec<POINTER_FLAGS> {
    let contact = POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
    match (was.touches(), now.touches(), now.in_range()) {
        (false, true, _) => vec![POINTER_FLAG_DOWN | contact],
        (true, true, _) => vec![POINTER_FLAG_UPDATE | contact],
        (true, false, true) => vec![POINTER_FLAG_UP | POINTER_FLAG_INRANGE],
        (true, false, false) => vec![POINTER_FLAG_UP | POINTER_FLAG_INRANGE, POINTER_FLAG_UPDATE],
        (false, false, true) => vec![POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE],
        (false, false, false) => vec![POINTER_FLAG_UPDATE],
    }
}

fn pen_info(p: &PenState, flags: POINTER_FLAGS, at: POINT) -> POINTER_TYPE_INFO {
    let touches = flags & POINTER_FLAG_INCONTACT == POINTER_FLAG_INCONTACT;
    let end = match (p.eraser(), touches) {
        (false, _) => 0,
        (true, false) => PEN_FLAG_INVERTED,
        (true, true) => PEN_FLAG_ERASER,
    };
    // Windows knows of one button.
    let barrel = if p.flags & PEN_BARREL != 0 { PEN_FLAG_BARREL } else { 0 };
    let rotation = if p.rotation == PEN_NO_ROTATION { 0 } else { PEN_MASK_ROTATION };
    let pen = POINTER_PEN_INFO {
        pointerInfo: POINTER_INFO { pointerType: PT_PEN, pointerFlags: flags, ptPixelLocation: at, ..Default::default() },
        penFlags: end | barrel,
        penMask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y | rotation,
        pressure: if touches { pressure(p.pressure) } else { 0 },
        rotation: if rotation == 0 { 0 } else { u32::from(p.rotation) },
        tiltX: i32::from(p.tilt_x),
        tiltY: i32::from(p.tilt_y),
    };
    POINTER_TYPE_INFO { r#type: PT_PEN, Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen } }
}

impl Synthetic {
    fn new() -> Synthetic {
        Synthetic { outputs: BTreeMap::new(), touch: None, pen: None, slots: [None; TOUCH_MAX], last_pen: PenState::GONE }
    }

    /// One frame for one touchscreen, also with fingers on several displays: Windows wants all of a device's
    /// contacts in every frame.
    fn touch_frame(&mut self, frame: &[(u8, Contact)], desktop: PxRect) -> Vec<POINTER_TYPE_INFO> {
        let mut infos = Vec::with_capacity(frame.len());
        for (on, c) in frame {
            let slot = self.slots.iter().position(|s| *s == Some(c.id)).or_else(|| self.slots.iter().position(Option::is_none));
            let (Some(slot), Some(output)) = (slot, self.outputs.get(on)) else { continue };
            self.slots[slot] = Some(c.id);
            infos.push(touch_info(c, slot, place(c.x, c.y, *output, desktop)));
        }
        for (_, c) in frame.iter().filter(|(_, c)| c.phase.ends()) {
            self.slots.iter_mut().filter(|s| **s == Some(c.id)).for_each(|s| *s = None);
        }
        infos
    }
}

impl PointerDevice for Synthetic {
    fn touch(&mut self, frame: &[(u8, Contact)]) -> Result<(), String> {
        let infos = self.touch_frame(frame, virtual_desktop());
        let device = match &mut self.touch {
            Some(d) => d,
            none => none.insert(Device::new(PT_TOUCH, TOUCH_MAX as u32)?),
        };
        device.inject(&infos).inspect_err(|_| {
            self.touch = None;
            self.slots = [None; TOUCH_MAX];
        })
    }

    fn pen(&mut self, on: u8, p: &PenState) -> Result<(), String> {
        let Some(output) = self.outputs.get(&on) else { return Ok(()) };
        let at = place(p.x, p.y, *output, virtual_desktop());
        let was = std::mem::replace(&mut self.last_pen, *p);
        let device = match &mut self.pen {
            Some(d) => d,
            none => none.insert(Device::new(PT_PEN, 1)?),
        };
        for flags in pen_flags(&was, p) {
            if let Err(e) = device.inject(&[pen_info(p, flags, at)]) {
                self.pen = None;
                self.last_pen = PenState::GONE;
                return Err(e);
            }
        }
        Ok(())
    }
}

struct Inner {
    contacts: Contacts<Synthetic>,
    /// The thread that repeats what is down is running.
    repeating: bool,
}

/// The touchscreen and pen of a session.
pub struct Pointers(Arc<Mutex<Inner>>);

impl Pointers {
    pub fn new(output: PxRect) -> Pointers {
        let p = Pointers(Arc::new(Mutex::new(Inner { contacts: Contacts::new(Synthetic::new()), repeating: false })));
        p.set_output(0, output);
        p
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `on`: the display's stream, whose place `set_output` told.
    pub fn touch(&self, on: u8, contacts: &[Contact]) -> Result<(), String> {
        let mut i = self.lock();
        i.contacts.touch(on, contacts, Instant::now())?;
        self.repeat(&mut i);
        Ok(())
    }

    pub fn pen(&self, on: u8, p: &PenState) -> Result<(), String> {
        let mut i = self.lock();
        i.contacts.pen(on, p, Instant::now())?;
        self.repeat(&mut i);
        Ok(())
    }

    pub fn release_all(&self) -> Result<(), String> {
        self.lock().contacts.release_all()
    }

    /// Where the display of this stream is now. In another place: what is down stays behind in the old one.
    pub fn set_output(&self, on: u8, output: PxRect) {
        let mut i = self.lock();
        if i.contacts.device.outputs.get(&on) != Some(&output) {
            let _ = i.contacts.leave(on);
            i.contacts.device.outputs.insert(on, output);
        }
    }

    /// The display of this stream isn't sent any more.
    pub fn leave(&self, on: u8) -> Result<(), String> {
        let mut i = self.lock();
        let r = i.contacts.leave(on);
        i.contacts.device.outputs.remove(&on);
        r
    }

    fn repeat(&self, i: &mut Inner) {
        if i.repeating || !i.contacts.any() {
            return;
        }
        let inner = self.0.clone();
        let thread = std::thread::Builder::new().name("glide-touch".into()).spawn(move || {
            crate::win::use_physical_pixels();
            loop {
                std::thread::sleep(REPEAT);
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                match i.contacts.expire(Instant::now()).and_then(|ended| i.contacts.refresh().map(|()| ended)) {
                    Ok(false) => {}
                    Ok(true) => log("input: nothing from the viewer for a while; ending its touch or pen"),
                    Err(e) => log(&format!("input: {e}; it has to touch again")),
                }
                if !i.contacts.any() {
                    i.repeating = false;
                    return;
                }
            }
        });
        i.repeating = thread.is_ok();
    }
}

/// Only what goes to Windows is looked at: nothing here creates a device or touches anything.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::{PEN_ERASER, PEN_IN_RANGE, PEN_TOUCHES};

    #[test]
    fn positions_count_from_the_virtual_desktops_corner() {
        let second = PxRect { left: -1920, top: 100, right: 0, bottom: 1180 };
        let desktop = PxRect { left: -1920, top: 0, right: 2560, bottom: 1440 };
        let p = |x, y| (place(x, y, second, desktop).x, place(x, y, second, desktop).y);
        assert_eq!((p(0.0, 0.0), p(0.5, 0.5), p(1.0, 1.0)), ((0, 100), (960, 640), (1919, 1179)));
    }

    /// The main display, one left of it and one above: the virtual desktop begins at (-1920, -1080).
    #[test]
    fn fingers_on_several_displays_in_one_frame() {
        let mut s = Synthetic::new();
        let desktop = PxRect { left: -1920, top: -1080, right: 2560, bottom: 1440 };
        s.outputs.insert(0, PxRect { left: 0, top: 0, right: 2560, bottom: 1440 });
        s.outputs.insert(1, PxRect { left: -1920, top: 100, right: 0, bottom: 1180 });
        s.outputs.insert(2, PxRect { left: 300, top: -1080, right: 2220, bottom: 0 });
        let c = |on, id, phase, x, y| (on, Contact { id, phase, x, y, pressure: 0 });
        let mut frame = |f: &[(u8, Contact)]| -> Vec<(u32, i32, i32)> {
            // SAFETY: `touch_info` fills in the touch part.
            s.touch_frame(f, desktop).iter().map(|i| unsafe { i.Anonymous.touchInfo.pointerInfo }).map(|i| (i.pointerId, i.ptPixelLocation.x, i.ptPixelLocation.y)).collect()
        };
        use Phase::*;
        let seen = frame(&[c(0, 5, Down, 0.0, 0.0), c(1, 6, Down, 0.0, 0.0), c(2, 7, Down, 0.0, 1.0)]);
        assert_eq!(seen, [(0, 1920, 1080), (1, 0, 1180), (2, 2220, 1079)]);
        // A display that isn't sent has no place for one.
        assert!(frame(&[c(3, 8, Down, 0.5, 0.5)]).is_empty());
        let seen = frame(&[c(2, 7, Moved, 0.5, 0.0), c(1, 6, Up, 1.0, 1.0)]);
        assert_eq!(seen, [(2, 3180, 0), (1, 1919, 2259)]);
        assert_eq!(s.slots[..4], [Some(5), None, Some(7), None]);
    }

    #[test]
    fn a_finger_as_windows_wants_it() {
        let c = |phase, pressure| Contact { id: 200, phase, x: 0.0, y: 0.0, pressure };
        // SAFETY: `touch_info` fills in the touch part.
        let info = |c: &Contact| unsafe { touch_info(c, 3, POINT { x: 10, y: 20 }).Anonymous.touchInfo };
        let t = info(&c(Phase::Down, 0));
        assert_eq!((t.pointerInfo.pointerId, t.touchMask, t.pressure), (3, TOUCH_MASK_CONTACTAREA, 0));
        assert_eq!(t.rcContact, RECT { left: 8, top: 18, right: 12, bottom: 22 });
        assert_eq!(t.pointerInfo.pointerFlags.0, 0x10006);
        let t = info(&c(Phase::Moved, 65535));
        assert_eq!((t.pointerInfo.pointerFlags.0, t.touchMask, t.pressure), (0x20006, TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE, 1024));
        assert_eq!((touch_flags(Phase::Up).0, touch_flags(Phase::Cancelled).0), (0x40000, 0x48000));
        assert_eq!((pressure(1), pressure(32768)), (1, 513));
    }

    #[test]
    fn a_pens_way_to_the_screen_and_back() {
        let p = |flags| PenState { flags, ..PenState::GONE };
        let (gone, hovers, draws) = (p(0), p(PEN_IN_RANGE), p(PEN_IN_RANGE | PEN_TOUCHES));
        let f = |a, b| pen_flags(a, b).iter().map(|f| f.0).collect::<Vec<_>>();
        assert_eq!(f(&gone, &hovers), [0x20002]);
        assert_eq!(f(&hovers, &draws), [0x10006]);
        assert_eq!(f(&draws, &draws), [0x20006]);
        assert_eq!(f(&draws, &hovers), [0x40002]);
        assert_eq!(f(&hovers, &gone), [0x20000]);
        assert_eq!(f(&draws, &gone), [0x40002, 0x20000]);
        assert_eq!(f(&gone, &draws), [0x10006]);
    }

    #[test]
    fn a_pen_as_windows_wants_it() {
        // SAFETY: `pen_info` fills in the pen part.
        let info = |p: &PenState, flags| unsafe { pen_info(p, flags, POINT::default()).Anonymous.penInfo };
        let (contact, hover) = (POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT, POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE);
        let mut p = PenState { flags: PEN_TOUCHES | PEN_BARREL, pressure: 65535, tilt_x: 30, tilt_y: -10, ..PenState::GONE };
        let i = info(&p, contact);
        assert_eq!((i.penFlags, i.pressure, i.tiltX, i.tiltY, i.penMask & PEN_MASK_ROTATION), (PEN_FLAG_BARREL, 1024, 30, -10, 0));
        assert_eq!(info(&p, hover).pressure, 0);
        (p.flags, p.rotation) = (PEN_ERASER | PEN_TOUCHES, 90);
        let i = info(&p, contact);
        assert_eq!((i.penFlags, i.rotation, i.penMask & PEN_MASK_ROTATION), (PEN_FLAG_ERASER, 90, PEN_MASK_ROTATION));
        assert_eq!(info(&p, hover).penFlags, PEN_FLAG_INVERTED);
    }
}

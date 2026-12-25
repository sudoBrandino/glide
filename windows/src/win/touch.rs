//! Fingers and pens over the session's window (`WM_POINTER…`), for `viewer::pointer`. Positions are in its logical units.

use crate::pointer::{PenState, Phase, PEN_BARREL, PEN_ERASER, PEN_IN_RANGE, PEN_NO_ROTATION, PEN_TOUCHES, TOUCH_MAX};
use crate::viewer::pointer::{At, Finger};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Controls::{
    SetWindowFeedbackSetting, FEEDBACK_PEN_BARRELVISUALIZATION, FEEDBACK_PEN_DOUBLETAP, FEEDBACK_PEN_PRESSANDHOLD, FEEDBACK_PEN_RIGHTTAP, FEEDBACK_PEN_TAP, FEEDBACK_TOUCH_CONTACTVISUALIZATION, FEEDBACK_TOUCH_DOUBLETAP, FEEDBACK_TOUCH_PRESSANDHOLD,
    FEEDBACK_TOUCH_RIGHTTAP, FEEDBACK_TOUCH_TAP,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Pointer::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// What came with one message.
pub enum Input {
    Fingers(Vec<Finger>),
    /// The pen's states since the last message, oldest first. Their own positions aren't set.
    Pen(Vec<(PenState, At)>),
}

/// Windows draws circles where a finger or pen touches. The other computer does that, too.
pub fn no_circles(hwnd: HWND) {
    let off = BOOL(0);
    for f in [
        FEEDBACK_TOUCH_CONTACTVISUALIZATION,
        FEEDBACK_TOUCH_TAP,
        FEEDBACK_TOUCH_DOUBLETAP,
        FEEDBACK_TOUCH_PRESSANDHOLD,
        FEEDBACK_TOUCH_RIGHTTAP,
        FEEDBACK_PEN_BARRELVISUALIZATION,
        FEEDBACK_PEN_TAP,
        FEEDBACK_PEN_DOUBLETAP,
        FEEDBACK_PEN_PRESSANDHOLD,
        FEEDBACK_PEN_RIGHTTAP,
    ] {
        // SAFETY: a BOOL of its size, read at once.
        let _ = unsafe { SetWindowFeedbackSetting(hwnd, f, 0, size_of::<BOOL>() as u32, Some((&raw const off).cast())) };
    }
}

/// Logical units: how many of the window's pixels one is.
pub fn scale(hwnd: HWND) -> f64 {
    // SAFETY: any window.
    f64::from(unsafe { GetDpiForWindow(hwnd) }.max(96)) / 96.0
}

/// What a `WM_POINTER…` message says. None: it is a mouse or a touchpad, which Windows makes the usual messages of.
pub fn read(hwnd: HWND, msg: u32, wparam: WPARAM) -> Option<Input> {
    let id = (wparam.0 & 0xFFFF) as u32;
    let mut kind = POINTER_INPUT_TYPE::default();
    // SAFETY: Windows fills in what it is given.
    unsafe { GetPointerType(id, &mut kind) }.ok()?;
    let lost = msg == WM_POINTERCAPTURECHANGED;
    match kind {
        PT_TOUCH if lost => Some(Input::Fingers(vec![Finger { key: id.into(), phase: Phase::Cancelled, at: (0.0, 0.0), pressure: 0 }])),
        PT_TOUCH => Some(Input::Fingers(fingers(hwnd, id))),
        PT_PEN if lost || msg == WM_POINTERLEAVE => Some(Input::Pen(vec![(PenState::GONE, (0.0, 0.0))])),
        PT_PEN => Some(Input::Pen(pen(hwnd, id))),
        _ => None,
    }
}

/// All fingers of one moment. Windows sends a message for each of them, and is told not to.
fn fingers(hwnd: HWND, id: u32) -> Vec<Finger> {
    let mut all = [POINTER_TOUCH_INFO::default(); TOUCH_MAX * 2];
    let mut n = all.len() as u32;
    // SAFETY: room for `n` of them.
    let r = unsafe { GetPointerFrameTouchInfo(id, &mut n, Some(all.as_mut_ptr())) };
    if r.is_err() {
        return vec![];
    }
    // SAFETY: only a number.
    let _ = unsafe { SkipPointerFrameMessages(id) };
    all.iter().take(n as usize).filter_map(|t| finger(t, client(hwnd, &t.pointerInfo))).collect()
}

fn finger(t: &POINTER_TOUCH_INFO, at: At) -> Option<Finger> {
    let p = &t.pointerInfo;
    let is = |f: POINTER_FLAGS| p.pointerFlags.0 & f.0 != 0;
    let phase = match () {
        _ if is(POINTER_FLAG_CANCELED) => Phase::Cancelled,
        _ if is(POINTER_FLAG_UP) => Phase::Up,
        _ if is(POINTER_FLAG_DOWN) => Phase::Down,
        _ if is(POINTER_FLAG_INCONTACT) => Phase::Moved,
        // Screens that notice a finger before it touches.
        _ => return None,
    };
    let pressure = if t.touchMask & TOUCH_MASK_PRESSURE != 0 { wide(t.pressure) } else { 0 };
    Some(Finger { key: p.pointerId.into(), phase, at, pressure })
}

/// 0..=1024 as Windows has it.
fn wide(pressure: u32) -> u16 {
    (pressure.min(1024) * 65535 / 1024) as u16
}

fn pen(hwnd: HWND, id: u32) -> Vec<(PenState, At)> {
    // More than one if this thread was busy; a line drawn meanwhile needs them all.
    let mut all = vec![POINTER_PEN_INFO::default(); 256];
    let mut n = all.len() as u32;
    // SAFETY: room for `n` of them.
    if unsafe { GetPointerPenInfoHistory(id, &mut n, Some(all.as_mut_ptr())) }.is_err() {
        return vec![];
    }
    // The newest comes first.
    all.iter().take(n as usize).rev().map(|p| (state(p), client(hwnd, &p.pointerInfo))).collect()
}

fn state(p: &POINTER_PEN_INFO) -> PenState {
    let is = |f: POINTER_FLAGS| p.pointerInfo.pointerFlags.0 & f.0 != 0;
    if is(POINTER_FLAG_CANCELED) || !(is(POINTER_FLAG_INRANGE) || is(POINTER_FLAG_INCONTACT)) {
        return PenState::GONE;
    }
    let touches = is(POINTER_FLAG_INCONTACT);
    let has = |mask: u32| p.penMask & mask != 0;
    let on = |yes: bool, bit: u8| if yes { bit } else { 0 };
    let degrees = |mask: u32, v: i32| if has(mask) { v.clamp(-90, 90) as i8 } else { 0 };
    PenState {
        flags: PEN_IN_RANGE | on(touches, PEN_TOUCHES) | on(p.penFlags & PEN_FLAG_BARREL != 0, PEN_BARREL) | on(p.penFlags & (PEN_FLAG_INVERTED | PEN_FLAG_ERASER) != 0, PEN_ERASER),
        pressure: match touches {
            false => 0,
            true if has(PEN_MASK_PRESSURE) => wide(p.pressure),
            true => u16::MAX,
        },
        tilt_x: degrees(PEN_MASK_TILT_X, p.tiltX),
        tilt_y: degrees(PEN_MASK_TILT_Y, p.tiltY),
        rotation: if has(PEN_MASK_ROTATION) { (p.rotation % 360) as u16 } else { PEN_NO_ROTATION },
        ..PenState::GONE
    }
}

/// Where it is in the window. Pens are finer than pixels.
fn client(hwnd: HWND, p: &POINTER_INFO) -> At {
    let (mut device, mut display) = (RECT::default(), RECT::default());
    // SAFETY: Windows fills in what it is given.
    let known = unsafe { GetPointerDeviceRects(p.sourceDevice, &mut device, &mut display) }.is_ok();
    let on_screen = known.then(|| exact(p.ptHimetricLocationRaw, device, display)).flatten();
    let pixel = p.ptPixelLocationRaw;
    // Another meaning of the two (a turned screen, a tablet without a picture): then the pixel is right.
    let on_screen = on_screen.filter(|(x, y)| (x - f64::from(pixel.x)).abs() < 2.0 && (y - f64::from(pixel.y)).abs() < 2.0).unwrap_or((f64::from(pixel.x) + 0.5, f64::from(pixel.y) + 0.5));
    let mut origin = POINT::default();
    // SAFETY: a window of this thread and a valid point.
    let _ = unsafe { ScreenToClient(hwnd, &mut origin) };
    let s = scale(hwnd);
    ((on_screen.0 + f64::from(origin.x)) / s, (on_screen.1 + f64::from(origin.y)) / s)
}

/// A position on the device's surface as one on its display, in pixels.
fn exact(at: POINT, device: RECT, display: RECT) -> Option<At> {
    let part = |v: i32, from: i32, to: i32| (to > from).then(|| f64::from(v - from) / f64::from(to - from));
    let (x, y) = (part(at.x, device.left, device.right)?, part(at.y, device.top, device.bottom)?);
    Some((f64::from(display.left) + x * f64::from(display.right - display.left), f64::from(display.top) + y * f64::from(display.bottom - display.top)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(flags: &[POINTER_FLAGS]) -> POINTER_INFO {
        POINTER_INFO { pointerId: 7, pointerFlags: POINTER_FLAGS(flags.iter().fold(0, |a, f| a | f.0)), ..Default::default() }
    }

    #[test]
    fn what_a_finger_does() {
        let phase = |flags: &[POINTER_FLAGS]| finger(&POINTER_TOUCH_INFO { pointerInfo: info(flags), ..Default::default() }, (1.0, 2.0)).map(|f| f.phase);
        assert_eq!(phase(&[POINTER_FLAG_DOWN, POINTER_FLAG_INRANGE, POINTER_FLAG_INCONTACT]), Some(Phase::Down));
        assert_eq!(phase(&[POINTER_FLAG_UPDATE, POINTER_FLAG_INRANGE, POINTER_FLAG_INCONTACT]), Some(Phase::Moved));
        assert_eq!(phase(&[POINTER_FLAG_UP]), Some(Phase::Up));
        assert_eq!(phase(&[POINTER_FLAG_UP, POINTER_FLAG_CANCELED]), Some(Phase::Cancelled));
        assert_eq!(phase(&[POINTER_FLAG_UPDATE, POINTER_FLAG_INRANGE]), None);
        let hard = POINTER_TOUCH_INFO { pointerInfo: info(&[POINTER_FLAG_DOWN]), touchMask: TOUCH_MASK_PRESSURE, pressure: 1024, ..Default::default() };
        assert_eq!(finger(&hard, (1.0, 2.0)), Some(Finger { key: 7, phase: Phase::Down, at: (1.0, 2.0), pressure: 65535 }));
    }

    #[test]
    fn what_a_pen_does() {
        let of = |flags: &[POINTER_FLAGS], pen: u32, mask: u32| state(&POINTER_PEN_INFO { pointerInfo: info(flags), penFlags: pen, penMask: mask, pressure: 512, tiltX: 30, tiltY: -200, rotation: 365 });
        let all = PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y | PEN_MASK_ROTATION;
        let p = of(&[POINTER_FLAG_INRANGE, POINTER_FLAG_INCONTACT], PEN_FLAG_BARREL, all);
        assert_eq!((p.flags, p.pressure, p.tilt_x, p.tilt_y, p.rotation), (PEN_IN_RANGE | PEN_TOUCHES | PEN_BARREL, 32767, 30, -90, 5));
        let p = of(&[POINTER_FLAG_INRANGE, POINTER_FLAG_INCONTACT], PEN_FLAG_ERASER, 0);
        assert_eq!((p.flags, p.pressure, p.tilt_x, p.rotation), (PEN_IN_RANGE | PEN_TOUCHES | PEN_ERASER, u16::MAX, 0, PEN_NO_ROTATION));
        assert_eq!((of(&[POINTER_FLAG_INRANGE], PEN_FLAG_INVERTED, all).flags, of(&[POINTER_FLAG_INRANGE], 0, all).pressure), (PEN_IN_RANGE | PEN_ERASER, 0));
        assert_eq!(of(&[POINTER_FLAG_UP], 0, all), PenState::GONE);
    }

    #[test]
    fn finer_than_pixels() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        assert_eq!(exact(POINT { x: 150, y: 50 }, r(100, 0, 200, 100), r(-1920, 0, 0, 1080)), Some((-960.0, 540.0)));
        assert_eq!(exact(POINT { x: 1, y: 1 }, r(0, 0, 0, 0), r(0, 0, 10, 10)), None);
    }

    use std::cell::RefCell;
    use std::time::{Duration, Instant};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{LPARAM, LRESULT};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    thread_local! {
        static SEEN: RefCell<Vec<Input>> = const { RefCell::new(vec![]) };
        static MOUSE: RefCell<u32> = const { RefCell::new(0) };
    }

    extern "system" fn sees(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERLEAVE | WM_POINTERCAPTURECHANGED => {
                if let Some(i) = read(hwnd, msg, wparam) {
                    SEEN.with(|s| s.borrow_mut().push(i));
                    return LRESULT(0);
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => MOUSE.with(|m| *m.borrow_mut() += 1),
            _ => {}
        }
        // SAFETY: the message as it came.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// What came until `enough`, or for two seconds.
    fn until(enough: impl Fn(&[Input]) -> bool) -> Vec<Input> {
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end && !SEEN.with(|s| enough(&s.borrow())) {
            let mut m = MSG::default();
            // SAFETY: a valid MSG, on the thread of the window.
            unsafe {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        SEEN.with(|s| std::mem::take(&mut *s.borrow_mut()))
    }

    fn near(a: At, b: At) -> bool {
        (a.0 - b.0).abs() < 2.0 && (a.1 - b.1).abs() < 2.0
    }

    fn some_finger(i: &[Input], phase: Phase, at: At) -> bool {
        i.iter().any(|i| matches!(i, Input::Fingers(f) if f.iter().any(|f| f.phase == phase && near(f.at, at))))
    }

    fn some_pen(i: &[Input], is: impl Fn(&PenState, At) -> bool) -> bool {
        i.iter().any(|i| matches!(i, Input::Pen(p) if p.iter().any(|(p, at)| is(p, *at))))
    }

    /// Touches the real desktop: what a host injects comes out of a window of this program as it went in.
    #[test]
    #[ignore = "needs a desktop of its own"]
    fn real_touch_and_pen() {
        use crate::host::input::PxRect;
        use crate::host::win::pointer::Pointers;
        use crate::pointer::Contact;
        use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        // SAFETY: a window class and window of this thread, with a procedure of the right kind.
        let hwnd = unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let hinst = GetModuleHandleW(PCWSTR::null()).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(sees), hInstance: hinst, lpszClassName: w!("GlideTouchTest"), ..Default::default() });
            CreateWindowExW(WS_EX_TOPMOST, w!("GlideTouchTest"), w!("touch"), WS_POPUP | WS_VISIBLE, 100, 100, 400, 200, None, None, Some(hinst), None).unwrap()
        };
        no_circles(hwnd);
        until(|_| false);
        let host = Pointers::new(PxRect { left: 100, top: 100, right: 500, bottom: 300 });
        let c = |id, phase, x: f32, y: f32| Contact { id, phase, x, y, pressure: 32768 };
        let s = scale(hwnd);
        let at = |x: f64, y: f64| (x * 400.0 / s, y * 200.0 / s);

        host.touch(0, &[c(1, Phase::Down, 0.25, 0.5)]).unwrap();
        assert!(some_finger(&until(|i| some_finger(i, Phase::Down, at(0.25, 0.5))), Phase::Down, at(0.25, 0.5)), "no finger");
        host.touch(0, &[c(1, Phase::Moved, 0.5, 0.5), c(2, Phase::Down, 0.75, 0.25)]).unwrap();
        let both = |i: &[Input]| some_finger(i, Phase::Moved, at(0.5, 0.5)) && some_finger(i, Phase::Down, at(0.75, 0.25));
        let got = until(both);
        assert!(both(&got), "not both fingers");
        let pressed = |f: &Finger| (32000..33600).contains(&f.pressure);
        assert!(got.iter().all(|i| matches!(i, Input::Fingers(f) if f.iter().all(pressed))), "another pressure");
        host.touch(0, &[c(1, Phase::Up, 0.5, 0.5), c(2, Phase::Up, 0.75, 0.25)]).unwrap();
        let up = |i: &[Input]| some_finger(i, Phase::Up, at(0.5, 0.5)) && some_finger(i, Phase::Up, at(0.75, 0.25));
        assert!(up(&until(up)), "still down");

        let mut p = PenState { flags: PEN_IN_RANGE, x: 0.5, y: 0.5, tilt_x: 20, tilt_y: -30, ..PenState::GONE };
        host.pen(0, &p).unwrap();
        let hovers = |p: &PenState, a| p.flags == PEN_IN_RANGE && p.pressure == 0 && near(a, at(0.5, 0.5));
        assert!(some_pen(&until(|i| some_pen(i, hovers)), hovers), "no pen above the screen");
        (p.flags, p.pressure, p.x) = (PEN_IN_RANGE | PEN_TOUCHES | PEN_BARREL, 49152, 0.6);
        host.pen(0, &p).unwrap();
        let draws = |p: &PenState, a| p.flags == PEN_IN_RANGE | PEN_TOUCHES | PEN_BARREL && (49000..49400).contains(&p.pressure) && (p.tilt_x, p.tilt_y) == (20, -30) && near(a, at(0.6, 0.5));
        assert!(some_pen(&until(|i| some_pen(i, draws)), draws), "the pen doesn't draw");
        p.flags = PEN_IN_RANGE;
        host.pen(0, &p).unwrap();
        until(|i| some_pen(i, |p, _| !p.touches()));
        p.flags = PEN_IN_RANGE | PEN_ERASER;
        host.pen(0, &p).unwrap();
        let turned = |p: &PenState, _| p.flags == PEN_IN_RANGE | PEN_ERASER;
        assert!(some_pen(&until(|i| some_pen(i, turned)), turned), "no eraser");
        host.pen(0, &PenState::GONE).unwrap();
        let gone = |p: &PenState, _| *p == PenState::GONE;
        assert!(some_pen(&until(|i| some_pen(i, gone)), gone), "the pen is still there");
        until(|_| false);
        assert_eq!(MOUSE.with(|m| *m.borrow()), 0, "Windows clicked, too");
        // SAFETY: this thread's window.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

//! The helper's keys and clicks on the desktop with the prompt or the lock screen. What goes out is decided in
//! `secure::hands`; here Windows is asked and gets it.

use super::lib::library;
use super::{tick, Result};
use crate::hid::EXT;
use crate::host::input::{hid_to_key, to_absolute, to_pixel, KeyCode, PxRect};
use crate::secure::hands::{is_new, last_input, undo, AtThePc, Event};
use crate::secure::helper::{Display, Process};
use crate::secure::pipe_b::Tick;
use crate::secure::wire::{Button, Input};
use std::time::{Duration, Instant};
use windows::core::BOOL;
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

library!(User32, "user32.dll", {
    SendInput: fn(u32, *const INPUT, i32) -> u32,
    GetAsyncKeyState: fn(i32) -> i16,
    GetKeyState: fn(i32) -> i16,
    MapVirtualKeyW: fn(u32, MAP_VIRTUAL_KEY_TYPE) -> u32,
    GetSystemMetrics: fn(SYSTEM_METRICS_INDEX) -> i32,
    WindowFromPoint: fn(POINT) -> HWND,
    GetWindowThreadProcessId: fn(HWND, *mut u32) -> u32,
    PostMessageW: fn(HWND, u32, WPARAM, LPARAM) -> BOOL,
    GetLastInputInfo: fn(*mut LASTINPUTINFO) -> BOOL,
    GetCursorPos: fn(*mut POINT) -> BOOL,
});

/// So long after a call, Windows can still show the time of older input.
const SHOWN: Duration = Duration::from_millis(100);

pub struct Hands {
    user: User32,
    /// Keys that were still down after they had been pressed and released here.
    held: Vec<u16>,
    pc: AtThePc,
    /// The last look saw this desktop.
    here: bool,
    watched: Tick,
}

impl Hands {
    pub fn new() -> Result<Hands> {
        Ok(Hands { user: User32::load()?, held: vec![], pc: AtThePc::new(0, (0, 0)), here: false, watched: 0 })
    }

    /// Whether somebody at the PC has pressed something on this desktop since the last question. `here`: it gets the
    /// input now, or can get it. What was pressed before it came doesn't count.
    pub fn at_the_pc(&mut self, here: bool) -> bool {
        let (mut last, mut p) = (LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 }, POINT::default());
        self.watched = tick();
        // SAFETY: valid out pointers, and the size of the first.
        let known = unsafe { (self.user.GetCursorPos)(&mut p).as_bool() & (self.user.GetLastInputInfo)(&mut last).as_bool() };
        let pressed = self.pc.pressed(last.dwTime, (p.x, p.y));
        // If Windows doesn't say, it can be somebody.
        std::mem::replace(&mut self.here, here) && here && (pressed || !known)
    }

    /// Until when all input is known: whose it was, or that it was somebody's at the PC.
    pub fn watched(&self) -> Tick {
        self.watched
    }

    /// When there was input last in this session, from anybody. If Windows doesn't say: now.
    pub fn last_input(&self) -> Tick {
        let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: a valid out pointer with its size.
        let known = unsafe { (self.user.GetLastInputInfo)(&mut last) }.as_bool();
        if known { last_input(tick(), last.dwTime) } else { tick() }
    }

    /// Whether the window under this point belongs to the program. True for input that has no point.
    pub fn hits(&self, input: &Input, d: &Display, pid: u32) -> bool {
        let (Input::Pointer { x, y } | Input::Click { x, y, .. } | Input::Wheel { x, y, .. }) = *input else { return true };
        let ((x, y), mut found) = (pixel(x, y, d), 0);
        // SAFETY: a valid out pointer; any window handle may be passed.
        unsafe { (self.user.GetWindowThreadProcessId)((self.user.WindowFromPoint)(POINT { x, y }), &mut found) };
        found == pid
    }

    pub fn caps(&self) -> bool {
        // SAFETY: no pointers.
        unsafe { (self.user.GetKeyState)(VK_CAPITAL.0.into()) & 1 != 0 }
    }

    /// Whether this key is down now, by its USB usage.
    pub fn down(&self, usage: u16) -> bool {
        let vk = match hid_to_key(usage) {
            Some(KeyCode::Vk { vk, .. }) => vk.into(),
            // SAFETY: no pointers.
            Some(KeyCode::Scan(sc)) => unsafe { (self.user.MapVirtualKeyW)(sc.into(), MAPVK_VSC_TO_VK_EX) },
            None => 0,
        };
        // SAFETY: no pointers.
        vk != 0 && unsafe { (self.user.GetAsyncKeyState)(vk as i32) } < 0
    }

    /// In one call, so nothing gets between them. False: Windows didn't take all of it. Then nothing stays down.
    pub fn send(&mut self, events: &[Event], d: &Display) -> bool {
        let taken = self.put(events, d);
        if taken < events.len() {
            self.put(&undo(&events[..taken]), d);
        }
        taken >= events.len()
    }

    fn put(&mut self, events: &[Event], d: &Display) -> usize {
        if events.is_empty() {
            return 0;
        }
        // SAFETY: no pointers.
        let metric = |m| unsafe { (self.user.GetSystemMetrics)(m) };
        let (left, top) = (metric(SM_XVIRTUALSCREEN), metric(SM_YVIRTUALSCREEN));
        let all = PxRect { left, top, right: left + metric(SM_CXVIRTUALSCREEN), bottom: top + metric(SM_CYVIRTUALSCREEN) };
        let events: Vec<INPUT> = events.iter().map(|e| event(e, d, all)).collect();
        let began = tick() as u32;
        // SAFETY: a list of complete events, its length, and the size of one.
        let taken = unsafe { (self.user.SendInput)(events.len() as u32, events.as_ptr(), size_of::<INPUT>() as i32) as usize };
        if taken > 0 {
            let (at, asked) = (tick() as u32, Instant::now());
            // Whatever comes after its time is somebody's at the PC. So it is worth waiting for.
            let shown = loop {
                let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
                // SAFETY: a valid out pointer with its size.
                let known = unsafe { (self.user.GetLastInputInfo)(&mut last) }.as_bool();
                if !known {
                    break at;
                }
                if is_new(began, last.dwTime) || asked.elapsed() >= SHOWN {
                    break last.dwTime;
                }
                std::thread::sleep(Duration::from_millis(1));
            };
            self.pc.sent(began, at, shown);
            // Its own input is nobody else's.
            self.watched = self.watched.max(last_input(tick(), at));
        }
        taken
    }

    /// After a key press was sent. Windows takes press and release at once, so normally nothing is down any more.
    pub fn sent(&mut self, input: &Input) {
        if let Input::KeyPress { usage, .. } = *input {
            self.held = self.held.iter().copied().filter(|k| *k != usage && self.down(*k)).collect();
            if self.down(usage) {
                self.held.push(usage);
            }
        }
    }

    /// While the desktop is there: releases them again.
    pub fn release(&mut self) {
        let mut held = std::mem::take(&mut self.held);
        held.retain(|k| self.down(*k));
        let up: Vec<Event> = held.iter().filter_map(|k| hid_to_key(*k)).map(|k| Event::Key(k, false)).collect();
        self.send(&up, &Display::default());
        self.held = held;
    }

    /// The desktop has gone: the last key, if it was still down there. Not the ones before it, which would say more
    /// about a password than the ordinary session needs.
    pub fn take_held(&mut self) -> Option<u16> {
        std::mem::take(&mut self.held).pop()
    }

    /// Asks a window to close, as a click on its X does.
    pub fn close(&self, window: u64) {
        // SAFETY: any window handle may be passed, and the message has no pointers.
        let _ = unsafe { (self.user.PostMessageW)(HWND(window as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// When a process began, on the helper's clock. 0: nobody knows.
pub fn began(process: Option<Process>) -> Tick {
    // Windows writes that in steps of 0.1 microseconds.
    process.map_or(0, |(_, at)| tick().saturating_sub(clock().saturating_sub(at) / 10_000))
}

/// Now, as Windows writes the time that a process began.
pub fn clock() -> u64 {
    // SAFETY: no pointers.
    let FILETIME { dwLowDateTime, dwHighDateTime } = unsafe { GetSystemTimeAsFileTime() };
    u64::from(dwHighDateTime) << 32 | u64::from(dwLowDateTime)
}

fn pixel(x: u16, y: u16, d: &Display) -> (i32, i32) {
    let part = |v: u16| f32::from(v) / 65535.0;
    to_pixel(part(x), part(y), PxRect { left: d.x, top: d.y, right: d.x + d.width as i32, bottom: d.y + d.height as i32 })
}

fn event(e: &Event, d: &Display, all: PxRect) -> INPUT {
    let mouse = |dx, dy, data, flags| INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, ..Default::default() } } };
    match *e {
        Event::Key(k, down) => {
            let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
            let ext = |on| if on { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            let ki = match k {
                KeyCode::Scan(sc) => KEYBDINPUT { wScan: sc & 0xFF, dwFlags: KEYEVENTF_SCANCODE | ext(sc & EXT != 0) | up, ..Default::default() },
                KeyCode::Vk { vk, extended } => KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: ext(extended) | up, ..Default::default() },
            };
            INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
        }
        Event::Move(x, y) => {
            let (px, py) = pixel(x, y, d);
            let (x, y) = to_absolute(px, py, all);
            mouse(x, y, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)
        }
        Event::Button(b, down) => mouse(0, 0, 0, match (b, down) {
            (Button::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (Button::Left, false) => MOUSEEVENTF_LEFTUP,
            (Button::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (Button::Right, false) => MOUSEEVENTF_RIGHTUP,
        }),
        Event::Wheel(dy) => mouse(0, 0, i32::from(dy) as u32, MOUSEEVENTF_WHEEL),
    }
}

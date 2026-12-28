//! The helper: `glide-secure.exe --helper`, started by the service as SYSTEM on the desktop with the prompt or
//! the lock screen, and ended by it. It looks which window is there, copies the picture of the display that has it,
//! and types and clicks there. It takes no messages but the service's.

use super::hands::{began, clock, Hands};
use super::io::{Conn, Handle};
use super::lib::library;
use super::line::{Line, Says};
use super::program::{identify, Found};
use super::{tick, Result};
use crate::secure::hands::{Do, Hands as Rules, Now};
use crate::secure::helper::{picture_size, Display, Helper, Look, Program, View, Window};
use crate::secure::pipe_b::{Tick, SIZE};
use crate::secure::pipe_h::{Before, FromHelper, Text, ToHelper};
use crate::secure::picture::MEMORY;
use crate::secure::redraw::{Need, Redraw, Waits};
use crate::secure::wire::Input;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};
use windows::core::BOOL;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Memory::{MapViewOfFile, FILE_MAP_WRITE};
use windows::Win32::System::StationsAndDesktops::{DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, HDESK, UOI_NAME, USER_OBJECT_INFORMATION_INDEX};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{SEND_MESSAGE_TIMEOUT_FLAGS, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL};

/// How often it looks. The service hears of a change at once, and otherwise every `SAY`.
const LOOK: Duration = Duration::from_millis(50);
const SAY: Duration = Duration::from_millis(200);
/// Time between two pictures. A prompt or a lock screen barely moves.
const PICTURE: Duration = Duration::from_millis(100);
/// The service has this long to take a message.
const PATIENCE: Duration = Duration::from_secs(2);
/// So long after Escape, what it closes is gone.
const ESCAPED: Duration = Duration::from_millis(100);
/// At the end the field is tried for so long. With the last pause and look less than the service waits for this program.
const CLEARING: Duration = Duration::from_millis(250);

/// The program with the field has so long to answer, in ms. Less than the service waits for news.
const ANSWER: u32 = 150;

type EachWindow = unsafe extern "system" fn(HWND, LPARAM) -> BOOL;

library!(User32, "user32.dll", {
    OpenInputDesktop: fn(DESKTOP_CONTROL_FLAGS, BOOL, DESKTOP_ACCESS_FLAGS) -> HDESK,
    CloseDesktop: fn(HDESK) -> BOOL,
    GetUserObjectInformationW: fn(HANDLE, USER_OBJECT_INFORMATION_INDEX, *mut c_void, u32, *mut u32) -> BOOL,
    EnumDesktopWindows: fn(HDESK, EachWindow, LPARAM) -> BOOL,
    IsWindowVisible: fn(HWND) -> BOOL,
    GetWindowRect: fn(HWND, *mut RECT) -> BOOL,
    GetWindowThreadProcessId: fn(HWND, *mut u32) -> u32,
    SendMessageTimeoutW: fn(HWND, u32, WPARAM, LPARAM, SEND_MESSAGE_TIMEOUT_FLAGS, u32, *mut usize) -> LRESULT,
    GetForegroundWindow: fn() -> HWND,
    MonitorFromWindow: fn(HWND, MONITOR_FROM_FLAGS) -> HMONITOR,
    GetMonitorInfoW: fn(HMONITOR, *mut MONITORINFO) -> BOOL,
    SetProcessDpiAwarenessContext: fn(DPI_AWARENESS_CONTEXT) -> BOOL,
    GetDC: fn(HWND) -> HDC,
    ReleaseDC: fn(HWND, HDC) -> i32,
});

library!(Gdi32, "gdi32.dll", {
    CreateCompatibleDC: fn(HDC) -> HDC,
    DeleteDC: fn(HDC) -> BOOL,
    CreateDIBSection: fn(HDC, *const BITMAPINFO, DIB_USAGE, *mut *mut c_void, HANDLE, u32) -> HBITMAP,
    SelectObject: fn(HDC, HGDIOBJ) -> HGDIOBJ,
    DeleteObject: fn(HGDIOBJ) -> BOOL,
    BitBlt: fn(HDC, i32, i32, i32, i32, HDC, i32, i32, ROP_CODE) -> BOOL,
    SetStretchBltMode: fn(HDC, STRETCH_BLT_MODE) -> i32,
    StretchBlt: fn(HDC, i32, i32, i32, i32, HDC, i32, i32, i32, i32, ROP_CODE) -> BOOL,
    GdiFlush: fn() -> BOOL,
});

struct Eyes {
    user: User32,
    session: u32,
    /// The programs that had a window at the last look.
    programs: HashMap<u32, Found>,
}

unsafe extern "system" fn collect(w: HWND, to: LPARAM) -> BOOL {
    // SAFETY: `Eyes::windows` passes its own list, which lives until the last call.
    unsafe { (*(to.0 as *mut Vec<HWND>)).push(w) };
    true.into()
}

impl Eyes {
    fn look(&mut self) -> Look {
        let at = self.desktop_with_input().map_or_else(Look::default, |d| Look::at(&d));
        if at.winlogon != Some(true) {
            return at;
        }
        // SAFETY: no arguments, and any window handle may be passed, also one that is gone.
        let front = unsafe { (self.user.GetForegroundWindow)() };
        let (mut windows, mut named) = (vec![], HashMap::new());
        for w in self.windows() {
            let mut pid = 0;
            // SAFETY: a valid out pointer.
            if unsafe { (self.user.GetWindowThreadProcessId)(w, &mut pid) } == 0 || pid == std::process::id() {
                continue; // it has just gone, or it is our own line at the top
            }
            if let Some(f) = self.programs.remove(&pid).or_else(|| identify(pid, self.session)) {
                named.entry(pid).or_insert(f);
            }
            let (began, program) = named.get(&pid).map_or((0, None), |f| (f.began, f.program));
            windows.push((Window { id: w.0 as u64, pid, began }, program));
        }
        self.programs = named;
        let front = windows.iter().find(|(w, _)| w.id == front.0 as u64).and_then(|(w, _)| Some((*w, self.display(front)?)));
        Look { windows, front, ..at }
    }

    fn desktop_with_input(&self) -> Option<String> {
        let (mut name, mut n) = ([0u16; 64], 0);
        // SAFETY: the buffer has the size that is passed, and the desktop is closed after its use.
        unsafe {
            let d = (self.user.OpenInputDesktop)(DESKTOP_CONTROL_FLAGS(0), false.into(), DESKTOP_READOBJECTS);
            if d.is_invalid() {
                return None;
            }
            let known = (self.user.GetUserObjectInformationW)(HANDLE(d.0), UOI_NAME, name.as_mut_ptr().cast(), size_of_val(&name) as u32, &mut n);
            let _ = (self.user.CloseDesktop)(d);
            known.ok().ok()?;
        }
        let len = name.iter().position(|c| *c == 0)?;
        Some(String::from_utf16_lossy(&name[..len]))
    }

    /// Whether the program behind this window takes messages now. The message has no contents and does nothing.
    fn answers(&self, w: Window) -> bool {
        let window = HWND(w.id as *mut c_void);
        let still = || {
            let mut pid = 0;
            // SAFETY: a valid out pointer, and any window handle may be passed.
            unsafe { (self.user.GetWindowThreadProcessId)(window, &mut pid) != 0 && pid == w.pid }
        };
        let mut said = 0;
        // The message's own result is 0 also when it was taken. What counts is what the call returns.
        // SAFETY: as above, and it waits no longer than `ANSWER`.
        still() && unsafe { (self.user.SendMessageTimeoutW)(window, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, ANSWER, &mut said) }.0 != 0 && still()
    }

    /// All that can be seen on this desktop.
    fn windows(&self) -> Vec<HWND> {
        let mut all: Vec<HWND> = vec![];
        // SAFETY: `collect` runs only during this call, and gets the list that lives longer.
        if !unsafe { (self.user.EnumDesktopWindows)(HDESK::default(), collect, LPARAM(&raw mut all as isize)) }.as_bool() {
            // Perhaps not all: a window that is missing could be another program's. With none, nobody knows the screen.
            return vec![];
        }
        all.retain(|w| {
            let mut r = RECT::default();
            // SAFETY: a valid out pointer. If the size can't be found out, the window counts.
            unsafe { (self.user.IsWindowVisible)(*w).as_bool() && (!(self.user.GetWindowRect)(*w, &mut r).as_bool() || (r.right > r.left && r.bottom > r.top)) }
        });
        all
    }

    fn display(&self, w: HWND) -> Option<Display> {
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: a valid structure with its size.
        unsafe {
            let m = (self.user.MonitorFromWindow)(w, MONITOR_DEFAULTTONULL);
            (!m.is_invalid() && (self.user.GetMonitorInfoW)(m, &mut i).as_bool()).then_some(())?;
        }
        let r = i.rcMonitor;
        Some(Display { x: r.left, y: r.top, width: r.right.abs_diff(r.left), height: r.bottom.abs_diff(r.top) })
    }
}

/// A picture in this process: 4 bytes for each pixel, the top row first.
struct Canvas {
    gdi: Gdi32,
    dc: HDC,
    bitmap: HBITMAP,
    bits: *const u8,
    size: (u16, u16),
}

impl Canvas {
    fn new(gdi: Gdi32, size: (u16, u16)) -> Result<Canvas> {
        let head = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.0.into(),
            biHeight: -i32::from(size.1),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let info = BITMAPINFO { bmiHeader: head, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        // SAFETY: a complete header and a valid out pointer. `drop` frees both objects.
        unsafe {
            let dc = (gdi.CreateCompatibleDC)(HDC::default());
            let bitmap = (gdi.CreateDIBSection)(HDC::default(), &info, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0);
            let c = Canvas { gdi, dc, bitmap, bits: bits.cast(), size };
            if dc.is_invalid() || bitmap.is_invalid() || bits.is_null() || (gdi.SelectObject)(dc, bitmap.into()).is_invalid() {
                return Err("no room for a picture".into());
            }
            Ok(c)
        }
    }

    /// The same canvas again, unless the size has changed.
    fn of(canvas: &mut Option<Canvas>, gdi: Gdi32, size: (u16, u16)) -> Result<&mut Canvas> {
        if canvas.as_ref().is_none_or(|c| c.size != size) {
            *canvas = Some(Canvas::new(gdi, size)?);
        }
        Ok(canvas.as_mut().expect("made above"))
    }

    fn copy(&mut self, user: &User32, d: &Display) -> bool {
        let (w, h) = (i32::from(self.size.0), i32::from(self.size.1));
        // Layered windows too, as in any screenshot.
        let how = ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0);
        // SAFETY: both contexts are valid until the end; the screen's is given back.
        unsafe {
            let screen = (user.GetDC)(HWND::default());
            if screen.is_invalid() {
                return false;
            }
            let ok = if (self.size.0.into(), self.size.1.into()) == (d.width, d.height) {
                (self.gdi.BitBlt)(self.dc, 0, 0, w, h, screen, d.x, d.y, how)
            } else {
                (self.gdi.SetStretchBltMode)(self.dc, HALFTONE);
                (self.gdi.StretchBlt)(self.dc, 0, 0, w, h, screen, d.x, d.y, d.width as i32, d.height as i32, how)
            };
            (user.ReleaseDC)(HWND::default(), screen);
            ok.as_bool() && (self.gdi.GdiFlush)().as_bool()
        }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the bitmap has exactly this many bytes, and nothing draws while they are read.
        unsafe { std::slice::from_raw_parts(self.bits, usize::from(self.size.0) * usize::from(self.size.1) * 4) }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: made in `new`. The context goes first, so the bitmap isn't in use.
        unsafe {
            let _ = (self.gdi.DeleteDC)(self.dc);
            let _ = (self.gdi.DeleteObject)(self.bitmap.into());
        }
    }
}

/// `pipe` and `memory` were inherited from the service. It writes to the event log why this ended, each reason once.
pub fn run(pipe: HANDLE, memory: HANDLE) -> Result<()> {
    let conn = Arc::new(Conn::new(Handle(pipe))?);
    watch(conn.clone(), Handle(memory)).inspect_err(|e| {
        let _ = conn.write(&FromHelper::Stopped(Text::new(e)).encode(), PATIENCE);
    })
}

fn watch(conn: Arc<Conn>, memory: Handle) -> Result<()> {
    let user = User32::load()?;
    let gdi = Gdi32::load()?;
    // Without it, Windows would give sizes and places of a smaller, invented screen.
    // SAFETY: no pointers.
    let _ = unsafe { (user.SetProcessDpiAwarenessContext)(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: the memory has this size, and stays until the process ends.
    let shared = unsafe { MapViewOfFile(memory.0, FILE_MAP_WRITE, 0, 0, MEMORY) }.Value.cast::<u8>();
    if shared.is_null() {
        return Err(format!("memory: {}", windows::core::Error::from_thread()));
    }
    // In the order they came: what one viewer may see and do must not mix with the next one's. Little waits here. If this
    // program can't keep up, the service notices that at the pipe.
    // Boxed: a message that was taken out leaves its bytes in the channel, and there are passwords among them. The memory
    // of a box is wiped when it is freed.
    let (tell, orders) = sync_channel::<Box<ToHelper>>(64);
    {
        let conn = conn.clone();
        std::thread::Builder::new()
            .name("orders".into())
            .spawn(move || {
                let mut buf = Zeroizing::new([0u8; SIZE]);
                while conn.read_exact(&mut *buf, None).is_ok() {
                    let m = ToHelper::decode(&buf);
                    buf.zeroize();
                    if m.is_err() || m.is_ok_and(|m| tell.send(Box::new(m)).is_err()) {
                        break;
                    }
                }
                // Without the service there is nothing to do here, and nobody who would stop it.
                std::process::exit(0);
            })
            .map_err(|e| format!("thread: {e}"))?;
    }
    let say = |m: FromHelper| conn.write(&m.encode(), PATIENCE).map_err(|e| e.to_string());

    let mut session = 0;
    // SAFETY: a valid out pointer.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.map_err(|e| format!("session: {e}"))?;
    let mut eyes = Eyes { user, session, programs: HashMap::new() };
    let mut helper = Helper::new(random);
    let (mut hands, mut rules, mut line) = (Hands::new()?, Rules::default(), Line::new()?);
    let (mut said, mut canvas, mut last_picture) = (None::<(View, Instant)>, None::<Canvas>, None::<Instant>);
    // What the service said last: the window whose pictures it wants, whether it wants a whole one now, what the viewer is
    // called, and whether the broker still reads the picture in the memory.
    let (mut show, mut fresh, mut name, mut reading) = (0, false, String::new(), false);
    // Set-up: who asks, and the code to compare.
    let mut code = None::<(Text, u32)>;
    // What the viewer before has typed may still be there: the next one sees nothing and types nothing until it has gone,
    // from the screen too. And the number of the service's question about that, and when the field may be tried again.
    let (mut clearing, mut asked, mut redraw, mut waits, mut again) = (false, 0, Redraw::default(), Waits::default(), 0);
    loop {
        let at = tick();
        let look = eyes.look();
        let view = helper.look(&look, at);
        match view {
            // Before the service hears that the desktop is back: then it ends this program.
            View::Elsewhere { .. } => {
                if let Some(usage) = hands.take_held() {
                    say(FromHelper::KeyHeld(usage))?;
                }
            }
            _ => hands.release(),
        }
        if look.winlogon == Some(false) {
            rules.elsewhere(at);
        }
        rules.menu(&look, at).into_iter().for_each(|w| hands.close(w));
        if hands.at_the_pc(look.may_be_here()) {
            rules.pressed_here(at, helper.process());
        }
        if clearing && !rules.more_to_clear() && helper.prompt().is_some() {
            if let Some(s) = waits.goes_on(at) {
                say(FromHelper::Slow(s))?;
            }
        } else {
            waits.stop();
        }
        if clearing && rules.more_to_clear() {
            redraw.start();
            // Something can be open above the field. Then this goes on until it has gone.
            if look.winlogon == Some(true) && at >= again {
                clear_once(&helper, view, &mut hands, &mut rules);
                again = tick() + ESCAPED.as_millis() as Tick;
                if let Some(why) = rules.left(at, false) {
                    say(FromHelper::Left(why))?;
                }
            }
        } else if clearing {
            match (helper.prompt(), look.front) {
                (Some((prompt, display)), Some((front, _))) => match redraw.needs(prompt, tick()) {
                    Need::Nothing => {}
                    Need::Answer => {
                        let yes = eyes.answers(front);
                        let look = eyes.look();
                        let view = helper.look(&look, tick());
                        if hands.at_the_pc(look.may_be_here()) {
                            rules.pressed_here(tick(), helper.process());
                        }
                        if redraw.answered(yes, helper.prompt().map(|p| p.0), tick()) && !rules.more_to_clear() {
                            clearing = false;
                            rules.empty();
                            // Before the first picture.
                            say(FromHelper::Clean { n: asked, clean: true, seen: hands.watched(), prompt_pid: view.prompt_pid() })?;
                            if let Some(s) = waits.over(tick()) {
                                say(FromHelper::Slow(s))?;
                            }
                        }
                    }
                    Need::Picture => {
                        let c = Canvas::of(&mut canvas, gdi, picture_size(display.width, display.height))?;
                        let copied = c.copy(&user, &display);
                        helper.look(&eyes.look(), tick());
                        if copied && helper.prompt() == Some((prompt, display)) {
                            redraw.picture(c.bytes(), tick());
                        } else {
                            redraw.start();
                        }
                    }
                },
                _ => redraw.start(),
            }
        }
        if look.winlogon == Some(true) {
            let now = Now { at, prompt: helper.prompt().map(|p| p.0), program: helper.process(), began: began(helper.process()), lock: is_lock(view), hits: true, line: true, caps: hands.caps() };
            hands.send(&rules.rest(&now), &Display::default());
        }
        // How long it has been elsewhere changes all the time, and isn't news.
        let news = |v: &View| std::mem::discriminant(v) != std::mem::discriminant(&view) || (*v != view && !matches!(view, View::Elsewhere { .. }));
        if said.as_ref().is_none_or(|(v, t)| news(v) || t.elapsed() >= SAY) {
            say(FromHelper::Saw { at, view })?;
            said = Some((view, Instant::now()));
        }
        // Whoever sits at the PC sees who else does, before that one gets a picture or can type.
        line.answer();
        match (helper.prompt(), look.front) {
            (Some((n, display)), Some((front, _))) if n == show => line.show(Says::Controls(name.clone()), display, front.id)?,
            // Nobody sees or controls this screen from afar now.
            (Some((_, display)), Some((front, _))) if matches!(view, View::Open { program: Program::Lock, .. }) && code.is_some() => {
                let (name, code) = code.expect("just seen");
                line.show(Says::Code(name.to_string(), code), display, front.id)?;
            }
            _ => line.hide(),
        }
        let due = fresh || last_picture.is_none_or(|t| t.elapsed() >= PICTURE);
        if let Some((prompt, display)) = helper.prompt().filter(|(n, _)| *n == show && due && !reading && !clearing && line.names(&name)) {
            last_picture = Some(Instant::now());
            let size = picture_size(display.width, display.height);
            let c = Canvas::of(&mut canvas, gdi, size)?;
            let copied = c.copy(&user, &display);
            // Only a picture of this window and no other: it was the same before and after.
            helper.look(&eyes.look(), tick());
            if copied && helper.prompt() == Some((prompt, display)) {
                let new = c.bytes();
                // SAFETY: `picture_size` keeps every picture within the memory. Nobody else writes there, and
                // the broker doesn't read now.
                let old = unsafe { std::slice::from_raw_parts_mut(shared, new.len()) };
                if fresh || *old != *new {
                    old.copy_from_slice(new);
                    (reading, fresh) = (true, false);
                    say(FromHelper::Picture { prompt, width: size.0, height: size.1 })?;
                }
            }
        }
        // Input doesn't wait for the next look: it gets one of its own.
        let mut next = match orders.recv_timeout(LOOK) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Err("the service has gone".into()),
        };
        while let Some(m) = next {
            match *m {
                ToHelper::Show(n) => {
                    (show, fresh) = (n, true);
                    rules.open(n);
                }
                ToHelper::Viewer(n) => name = n.to_string(),
                ToHelper::Code(c) => code = c,
                ToHelper::Taken => reading = false,
                ToHelper::DropSeen => rules.seen(),
                ToHelper::Clear { n, before } => {
                    match before {
                        Before::Known => {}
                        Before::LeftOver => rules.left_over(hands.last_input()),
                        Before::Unwatched(since) => match hands.last_input() {
                            last if last > since => rules.nobody_watched(last),
                            _ => rules.empty(),
                        },
                    }
                    // Also with nothing to clear: an Enter takes the letters from the field, but not at once from the screen.
                    (clearing, asked, again) = (true, n, 0);
                    redraw.start();
                    waits.stop();
                }
                // Without waiting until the field was drawn again: the next helper does that before its first picture.
                ToHelper::End(n) => {
                    let (stays, seen, prompt_pid) = clear(&mut eyes, &mut helper, &mut hands, &mut rules);
                    hands.release();
                    if let Some(why) = rules.left(tick(), true).filter(|_| stays) {
                        say(FromHelper::Left(why))?;
                    }
                    return say(FromHelper::Clean { n, clean: !stays, seen, prompt_pid });
                }
                ToHelper::Input { prompt, at, input } => {
                    // The viewer can have changed since the line was drawn, and another window can have come above it.
                    let named = line.names(&name) && line.raise();
                    if clearing || !give(&mut eyes, &mut helper, &mut hands, &mut rules, named, prompt, at, input) {
                        say(FromHelper::Dropped)?;
                    }
                }
            }
            next = orders.try_recv().ok();
        }
    }
}

/// Looks again, and gives the input to the window in front, if it is the one that it was meant for. False: the
/// viewer has to hear that it was dropped.
fn give<R: FnMut() -> u64>(eyes: &mut Eyes, helper: &mut Helper<R>, hands: &mut Hands, rules: &mut Rules, line: bool, prompt: u64, at: Tick, input: Input) -> bool {
    let look = eyes.look();
    let view = helper.look(&look, tick());
    if hands.at_the_pc(look.may_be_here()) {
        rules.pressed_here(tick(), helper.process());
    }
    let (pid, front) = match view {
        View::Open { pid, prompt, .. } => (pid, Some(prompt)),
        _ => (0, None),
    };
    let display = helper.prompt().map(|p| p.1).unwrap_or_default();
    let now = Now { at: tick(), prompt: front, program: helper.process(), began: began(helper.process()), lock: is_lock(view), hits: front.is_some() && hands.hits(&input, &display, pid), line, caps: hands.caps() };
    match rules.input(prompt, at, input, &now, clock(), |k| hands.down(k)) {
        Do::Nothing => true,
        Do::Drop => false,
        Do::Send(events) => {
            let taken = hands.send(&events, &display);
            hands.sent(&input);
            if !taken {
                rules.failed();
            }
            taken
        }
    }
}

/// Takes back what a viewer typed and didn't send, if its window is still in front on this desktop. Something can be open
/// above it for a moment, so this tries for a while. Gives `Hands::last_word`, and the prompt whose field is clean now.
fn clear<R: FnMut() -> u64>(eyes: &mut Eyes, helper: &mut Helper<R>, hands: &mut Hands, rules: &mut Rules) -> (bool, Tick, Option<u32>) {
    let began = Instant::now();
    loop {
        let at = tick();
        let look = eyes.look();
        let view = helper.look(&look, tick());
        let here = look.winlogon == Some(true);
        if look.winlogon == Some(false) {
            rules.elsewhere(at);
        }
        if hands.at_the_pc(look.may_be_here()) {
            rules.pressed_here(tick(), helper.process());
        }
        // Otherwise input would go nowhere: Windows gives none to a desktop from a program on another.
        if here {
            clear_once(helper, view, hands, rules);
        }
        if !rules.more_to_clear() || look.winlogon == Some(false) || began.elapsed() > CLEARING {
            let (stays, seen) = rules.last_word(hands.watched());
            return (stays, seen, view.prompt_pid().filter(|_| here && !stays));
        }
        std::thread::sleep(ESCAPED);
    }
}

fn is_lock(view: View) -> bool {
    matches!(view, View::Open { program: Program::Lock, .. })
}

/// Right after a look, and the question whether somebody at the PC pressed something.
fn clear_once<R: FnMut() -> u64>(helper: &Helper<R>, view: View, hands: &mut Hands, rules: &mut Rules) {
    let now = Now { at: tick(), prompt: helper.prompt().map(|p| p.0), program: helper.process(), began: began(helper.process()), lock: is_lock(view), hits: true, line: true, caps: hands.caps() };
    let events = rules.clear(&now, |k| hands.down(k));
    let taken = hands.send(&events, &Display::default());
    rules.cleared(taken, is_lock(view));
}

fn random() -> u64 {
    let mut b = [0u8; 8];
    // Without random numbers somebody could guess the next one: better none at all.
    getrandom::fill(&mut b).expect("random numbers");
    u64::from_le_bytes(b)
}

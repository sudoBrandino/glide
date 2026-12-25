//! Ends a screen saver. Windows runs one, with or without a password, on a desktop of its own:
//! `Screen-saver`. The user's programs may open it, but input from a program on the normal desktop is
//! refused, so the viewer couldn't end it. Glide presses F24 there, which hardly any program uses, and
//! passes on nothing from the viewer (`input::SaverGate`). With a password, Windows then locks.

use super::desktop::locked;
use crate::host::input::Front;
use crate::host::log;
use crate::win::setup::{registry_dword, registry_string};
use std::time::{Duration, Instant};
use windows::core::{w, Error, BOOL};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
    DESKTOP_JOURNALPLAYBACK, DESKTOP_READOBJECTS, HDESK, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_F24};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SystemParametersInfoW, SPI_GETSCREENSAVESECURE};

const SAVER: &str = "Screen-saver";
const NORMAL: &str = "Default";
/// A screen saver that ends does so within a few hundredths of a second. One that has only just
/// started has no window yet, and Windows loses the key: it gets another after this time.
const TAKES: Duration = Duration::from_secs(1);
/// So long after a window is in front, Windows has forgotten the keys from before.
const FORGETS: Duration = Duration::from_millis(30);
/// Maybe there is no window that could come to the front.
const NO_WINDOW: Duration = Duration::from_millis(300);

/// Who has the input now.
pub fn front() -> Front {
    let name = Desktop::with_input(DESKTOP_READOBJECTS).and_then(|d| d.name());
    match name.as_deref() {
        // Its clock is on the normal desktop, and a screen saver can run in front of it.
        Ok(SAVER | NORMAL) if locked() => Front::Other,
        Ok(SAVER) => Front::ScreenSaver,
        Ok(NORMAL) => Front::Desktop,
        _ => Front::Other,
    }
}

/// `front`, for whoever is about to press keys after a screen saver. When one ends, no window is in
/// front for a moment. Windows takes a key then, but forgets it as soon as a window is there *(CI: 8
/// to 47 ms, up to 5 of them after the window)*. So this waits until that is over.
pub fn settled() -> Front {
    if front() == Front::Desktop {
        let start = Instant::now();
        // SAFETY: no arguments.
        while unsafe { GetForegroundWindow() }.is_invalid() && start.elapsed() < NO_WINDOW {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(FORGETS);
    }
    front()
}

/// A screen saver is running that asks for a password. The PC is as good as locked then, but Windows
/// calls it locked only once the saver has ended.
pub fn asks_for_password() -> bool {
    // One that can't be opened isn't a saver's: `desktop::screen` says what it is.
    let Ok(d) = Desktop::with_input(DESKTOP_READOBJECTS) else { return false };
    d.name().map_or(true, |n| n == SAVER && is_secure())
}

/// Whether Windows asks for the password after a screen saver. If it doesn't say, or if the setting,
/// the user's registry and the organization's rules don't agree, it does.
fn is_secure() -> bool {
    let mut asks = BOOL(0);
    // SAFETY: this setting is written to a BOOL.
    let known = unsafe { SystemParametersInfoW(SPI_GETSCREENSAVESECURE, 0, Some((&mut asks as *mut BOOL).cast()), Default::default()) }.is_ok();
    let on = |key| registry_string(HKEY_CURRENT_USER, key, w!("ScreenSaverIsSecure")).is_some_and(|v| v.trim() == "1");
    !known
        || asks.as_bool()
        || on(w!("Control Panel\\Desktop"))
        || on(w!("Software\\Policies\\Microsoft\\Windows\\Control Panel\\Desktop"))
        // The organization locks PCs that nobody uses.
        || registry_dword(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System"), w!("InactivityTimeoutSecs")).is_some_and(|s| s > 0)
}

/// Ends the screen saver that is running, for a viewer that used the mouse or keyboard. Returns at
/// once. `time`: 1 for the first time that this saver is told.
pub fn end(time: u32) {
    match time {
        1 => log("input: a screen saver is running, ending it for the viewer"),
        2 => log("input: the screen saver is still running, trying again now and then while the viewer uses the mouse or keyboard"),
        _ => {}
    }
    // A thread of its own: it goes to the other desktop, which Windows only allows without windows.
    let _ = std::thread::Builder::new().name("glide-saver".into()).spawn(move || {
        let press = || Saver::enter().and_then(|s| s.map_or(Ok(()), |s| s.press()));
        let pressed = press().and_then(|()| {
            std::thread::sleep(TAKES);
            press()
        });
        // Refused because the saver has just ended by itself: nothing to report.
        if let (1, Err(e), Front::ScreenSaver) = (time, pressed, front()) {
            log(&format!("input: the screen saver couldn't be ended: {}", super::hr(&e)));
        }
    });
}

/// This thread is on the screen saver's desktop, until this is dropped. What it sends goes there or
/// nowhere, also if the saver ends and another desktop comes up meanwhile.
struct Saver {
    _desktop: Desktop,
    before: HDESK,
}

impl Saver {
    /// None: another desktop has the input, or one that this process may not open (Windows' secure
    /// desktop).
    fn enter() -> Result<Option<Saver>, Error> {
        let Ok(desktop) = Desktop::with_input(DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0 | DESKTOP_JOURNALPLAYBACK.0)) else { return Ok(None) };
        if desktop.name()? != SAVER {
            return Ok(None);
        }
        // SAFETY: the handle is open. The one from before belongs to Windows and is never closed.
        unsafe {
            let before = GetThreadDesktop(GetCurrentThreadId())?;
            SetThreadDesktop(desktop.0)?;
            Ok(Some(Saver { _desktop: desktop, before }))
        }
    }

    fn press(&self) -> Result<(), Error> {
        crate::host::fit::keeper::note_remote_input();
        let key = |flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_F24, dwFlags: flags, ..Default::default() } } };
        // SAFETY: initialized INPUTs and their size.
        match unsafe { SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32) } {
            2 => Ok(()),
            _ => Err(Error::from_thread()),
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        // SAFETY: this thread was there before. Windows doesn't close the desktop that a thread is
        // on, so this comes before its handle is closed.
        let _ = unsafe { SetThreadDesktop(self.before) };
    }
}

/// An open desktop.
struct Desktop(HDESK);

impl Desktop {
    /// The one that has the input.
    fn with_input(access: DESKTOP_ACCESS_FLAGS) -> Result<Desktop, Error> {
        // SAFETY: a plain open; the handle is closed on drop.
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, access) }.map(Desktop)
    }

    fn name(&self) -> Result<String, Error> {
        let mut name = [0u16; 64];
        // SAFETY: a buffer and its size in bytes. A longer name fails, and is another one.
        unsafe { GetUserObjectInformationW(HANDLE(self.0 .0), UOI_NAME, Some(name.as_mut_ptr().cast()), std::mem::size_of_val(&name) as u32, None) }?;
        Ok(String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())]))
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: open until here.
        let _ = unsafe { CloseDesktop(self.0) };
    }
}

/// These take over the screen, change this account's screen saver settings and start real screen
/// savers, so they are ignored: CI runs them by name on a throwaway machine, one after the other.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::input::{PxRect, SaverGate};
    use crate::host::stream::InputEvent;
    use crate::host::win::inject::Injector;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VIRTUAL_KEY, VK_F13};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetDesktopWindow, GetMessageW, PostMessageW, PostThreadMessageW, SetWindowsHookExW, SystemParametersInfoW, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG,
        SPIF_SENDCHANGE, SPI_SETSCREENSAVEACTIVE, SPI_SETSCREENSAVESECURE, SPI_SETSCREENSAVETIMEOUT, WH_KEYBOARD_LL, WM_QUIT, WM_SYSCOMMAND,
    };

    const SC_SCREENSAVE: usize = 0xF140;
    const F13: u16 = 0x68; // USB HID usages
    const F14: u16 = 0x69;
    const BLANK: &str = r"C:\Windows\System32\scrnsave.scr";

    /// Makes `saver` this account's screen saver and starts it.
    fn start(saver: &str, locks: bool) {
        for (name, value) in [("SCRNSAVE.EXE", saver), ("ScreenSaverIsSecure", if locks { "1" } else { "0" })] {
            let set = Command::new("reg").args(["add", r"HKCU\Control Panel\Desktop", "/v", name, "/d", value, "/f"]).status().unwrap();
            assert!(set.success());
        }
        // SAFETY: these settings take a number and no pointer.
        unsafe {
            SystemParametersInfoW(SPI_SETSCREENSAVESECURE, u32::from(locks), None, SPIF_SENDCHANGE).unwrap();
            SystemParametersInfoW(SPI_SETSCREENSAVETIMEOUT, 3600, None, SPIF_SENDCHANGE).unwrap();
            SystemParametersInfoW(SPI_SETSCREENSAVEACTIVE, 1, None, SPIF_SENDCHANGE).unwrap();
        }
        assert_eq!(front(), Front::Desktop);
        // Windows starts none right after another has ended.
        let runs = (0..5).any(|_| {
            std::thread::sleep(Duration::from_secs(1));
            // SAFETY: a message without pointers.
            unsafe { PostMessageW(Some(GetDesktopWindow()), WM_SYSCOMMAND, WPARAM(SC_SCREENSAVE), LPARAM(0)) }.unwrap();
            within(Duration::from_secs(2), || front() == Front::ScreenSaver)
        });
        assert!(runs, "the screen saver runs: {:?}", front());
    }

    fn becomes(want: Front) -> bool {
        within(Duration::from_secs(10), || front() == want)
    }

    fn within(time: Duration, done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + time;
        while !done() {
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    fn down(vk: VIRTUAL_KEY) -> bool {
        // SAFETY: no pointers.
        (unsafe { GetAsyncKeyState(i32::from(vk.0)) }) as u16 & 0x8000 != 0
    }

    /// Nobody may fetch the files copied on this PC now.
    fn files_stay() -> bool {
        crate::host::files::FileDesk::locked(&crate::host::win::files::Desk)
    }

    fn injector() -> Injector {
        Injector::new(PxRect { left: 0, top: 0, right: 800, bottom: 600 })
    }

    fn key(usage: u16, down: bool) -> InputEvent {
        InputEvent::Key { usage, down }
    }

    static F24_SEEN: AtomicU32 = AtomicU32::new(0);
    static F14_SEEN: AtomicU32 = AtomicU32::new(0);

    /// Counts the F14 and F24 events that arrive on the normal desktop, whatever window is in front.
    struct Watch(u32, Option<std::thread::JoinHandle<()>>);

    impl Watch {
        fn start() -> Watch {
            unsafe extern "system" fn seen(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
                if code >= 0 {
                    // SAFETY: Windows passes this structure for these codes.
                    match unsafe { (*(l.0 as *const KBDLLHOOKSTRUCT)).vkCode } {
                        0x7D => F14_SEEN.fetch_add(1, Ordering::SeqCst),
                        0x87 => F24_SEEN.fetch_add(1, Ordering::SeqCst),
                        _ => 0,
                    };
                }
                // SAFETY: passes on what Windows gave.
                unsafe { CallNextHookEx(None, code, w, l) }
            }
            F14_SEEN.store(0, Ordering::SeqCst);
            F24_SEEN.store(0, Ordering::SeqCst);
            let (tx, rx) = std::sync::mpsc::channel();
            let t = std::thread::spawn(move || {
                // SAFETY: the hook runs on this thread while it waits for messages, and is removed
                // at the end.
                unsafe {
                    let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(seen), None, 0).unwrap();
                    tx.send(GetCurrentThreadId()).unwrap();
                    let mut m = MSG::default();
                    while GetMessageW(&mut m, None, 0, 0).as_bool() {}
                    let _ = UnhookWindowsHookEx(hook);
                }
            });
            Watch(rx.recv().unwrap(), Some(t))
        }

        fn counts() -> (u32, u32) {
            std::thread::sleep(Duration::from_millis(300));
            (F14_SEEN.load(Ordering::SeqCst), F24_SEEN.load(Ordering::SeqCst))
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            // SAFETY: a message without pointers.
            let _ = unsafe { PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = self.1.take().map(|t| t.join());
        }
    }

    /// A screen saver that no input ends. It writes down the keys, clicks and wheel steps it gets,
    /// and ends when the file `end` appears.
    struct Stubborn(PathBuf);

    impl Stubborn {
        fn new() -> Stubborn {
            let dir = std::env::temp_dir().join(format!("glide-saver-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let source = r#"
                using System; using System.IO; using System.Windows.Forms;
                class S : Form {
                    static string dir = AppDomain.CurrentDomain.BaseDirectory;
                    static void Note(string s) { File.AppendAllText(Path.Combine(dir, "got.txt"), s + "\n"); }
                    S() {
                        FormBorderStyle = FormBorderStyle.None; WindowState = FormWindowState.Maximized; TopMost = true;
                        MouseDown += delegate { Note("click"); };
                        MouseWheel += delegate { Note("wheel"); };
                        Shown += delegate { Activate(); File.WriteAllText(Path.Combine(dir, "shown"), ""); };
                        var t = new Timer { Interval = 20 };
                        t.Tick += delegate { if (File.Exists(Path.Combine(dir, "end"))) Close(); };
                        t.Start();
                    }
                    protected override void WndProc(ref Message m) {
                        if (m.Msg == 0x100 || m.Msg == 0x104) Note(((Keys)(int)m.WParam).ToString());
                        base.WndProc(ref m);
                    }
                    static void Main(string[] a) { if (a.Length > 0 && a[0].ToLower().StartsWith("/s")) Application.Run(new S()); }
                }"#;
            std::fs::write(dir.join("s.cs"), source).unwrap();
            let csc = Command::new(r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe")
                .current_dir(&dir)
                .args(["/nologo", "/target:winexe", "/out:s.scr", "/r:System.Windows.Forms.dll", "/r:System.Drawing.dll", "s.cs"])
                .output()
                .unwrap();
            assert!(csc.status.success(), "{}", String::from_utf8_lossy(&csc.stdout));
            Stubborn(dir)
        }

        fn start(&self) {
            start(self.0.join("s.scr").to_str().unwrap(), false);
            assert!(within(Duration::from_secs(10), || self.0.join("shown").exists()));
            std::thread::sleep(Duration::from_millis(500));
        }

        fn end(&self) {
            std::fs::write(self.0.join("end"), "").unwrap();
        }

        fn got(&self) -> Vec<String> {
            std::fs::read_to_string(self.0.join("got.txt")).unwrap_or_default().lines().map(String::from).collect()
        }
    }

    impl Drop for Stubborn {
        fn drop(&mut self) {
            self.end();
            becomes(Front::Desktop);
            std::thread::sleep(Duration::from_millis(500));
            let _ = std::fs::remove_dir_all(Path::new(&self.0));
        }
    }

    #[test]
    #[ignore = "starts screen savers on this PC"]
    fn a_screen_saver_ends_when_the_viewer_uses_the_mouse_or_keyboard() {
        let watch = Watch::start();
        let mut inj = injector();
        assert!(Saver::enter().unwrap().is_none(), "nothing happens on the normal desktop");
        let uses = [
            InputEvent::MouseMove { x: 0.5, y: 0.5 },
            InputEvent::MouseDelta { dx: 5, dy: 5 },
            InputEvent::Wheel { dx: 0.0, dy: 3.0, precise: false },
            InputEvent::MouseButton { button: crate::protocol::MOUSE_LEFT, down: true },
            key(F14, true),
        ];
        for ev in uses {
            // Held since before. Right after a saver this waits until Windows no longer forgets it.
            inj.handle(&key(F13, true));
            std::thread::sleep(Duration::from_millis(200));
            assert!(down(VK_F13), "it stays down");
            start(BLANK, false);
            // A viewer that connects, or lets go, leaves it running.
            inj.handle(&InputEvent::Locks(0));
            inj.handle(&InputEvent::ReleaseAll);
            inj.retry_due();
            std::thread::sleep(Duration::from_secs(1));
            assert_eq!(front(), Front::ScreenSaver, "it goes on");
            assert!(!files_stay(), "this one asks for no password");
            let t = Instant::now();
            inj.handle(&ev);
            assert!(becomes(Front::Desktop), "{ev:?} ended it: {:?}", front());
            println!("{ev:?}: the desktop is back after {} ms", t.elapsed().as_millis());
            // What the viewer pressed at the saver was never down, so letting go of it does nothing.
            inj.handle(&key(F14, false));
            inj.handle(&InputEvent::MouseButton { button: crate::protocol::MOUSE_LEFT, down: false });
            assert!(within(Duration::from_secs(3), || !down(VK_F13)), "what was held before is released");
        }
        assert_eq!(Watch::counts(), (0, 0), "nothing of it reached the normal desktop");
        inj.handle(&key(F14, true));
        inj.handle(&key(F14, false));
        assert_eq!(Watch::counts(), (2, 0), "and then everything arrives as before");
        drop(watch);
    }

    /// Glide is about to press its key when the saver goes away.
    #[test]
    #[ignore = "starts screen savers on this PC"]
    fn a_screen_saver_that_ends_by_itself_leaves_no_key_behind() {
        let watch = Watch::start();
        let saver = Stubborn::new();
        saver.start();
        let there = Saver::enter().unwrap().expect("the saver's desktop");
        there.press().unwrap();
        assert!(within(Duration::from_secs(3), || saver.got() == ["F24"]), "it gets there: {:?}", saver.got());
        saver.end();
        assert!(becomes(Front::Desktop));
        let late = there.press();
        println!("after the saver ended: {late:?}");
        assert!(late.is_err(), "refused");
        drop(there);
        assert_eq!(Watch::counts().1, 0, "nothing arrived on the normal desktop");
        // The count would have shown it.
        let key = |flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_F24, dwFlags: flags, ..Default::default() } } };
        // SAFETY: initialized INPUTs and their size.
        unsafe { SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32) };
        assert_eq!(Watch::counts().1, 2);
        drop(watch);
    }

    #[test]
    #[ignore = "starts screen savers on this PC"]
    fn a_screen_saver_that_ignores_the_key_gets_nothing_from_the_viewer() {
        let watch = Watch::start();
        let saver = Stubborn::new();
        let mut inj = injector();
        inj.handle(&key(F13, true));
        saver.start();
        let t = Instant::now();
        while t.elapsed() < SaverGate::AGAIN + Duration::from_secs(2) {
            inj.handle(&InputEvent::MouseMove { x: 0.4, y: 0.4 });
            inj.handle(&InputEvent::MouseButton { button: crate::protocol::MOUSE_LEFT, down: true });
            inj.handle(&InputEvent::MouseButton { button: crate::protocol::MOUSE_LEFT, down: false });
            inj.handle(&InputEvent::Wheel { dx: 0.0, dy: 3.0, precise: false });
            inj.handle(&key(F14, true));
            inj.handle(&key(F14, false));
            inj.handle(&key(F13, false));
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(front(), Front::ScreenSaver);
        assert_eq!(saver.got(), ["F24"; 4], "Glide's own key, twice at once and twice after a while");
        saver.end();
        assert!(becomes(Front::Desktop));
        inj.retry_due();
        assert!(!down(VK_F13));
        assert_eq!(Watch::counts(), (0, 0));
        inj.handle(&key(F14, true));
        inj.handle(&key(F14, false));
        assert_eq!(Watch::counts(), (2, 0));
        drop(watch);
    }

    /// Leaves the PC locked, so CI runs it last.
    #[test]
    #[ignore = "locks this PC"]
    fn a_screen_saver_with_a_password_locks() {
        use crate::host::{screen::Screen, win::desktop::screen};
        let watch = Watch::start();
        let mut inj = injector();
        // Windows asks for no password in the first five seconds.
        start(BLANK, true);
        inj.handle(&InputEvent::MouseMove { x: 0.5, y: 0.5 });
        assert!(becomes(Front::Desktop), "{:?}", front());
        assert!(!locked());

        inj.handle(&key(F13, true));
        assert!(!files_stay());
        start(BLANK, true);
        assert!(!locked() && files_stay(), "Windows doesn't call it locked yet");
        std::thread::sleep(Duration::from_secs(8));
        assert!(!locked() && files_stay());
        inj.handle(&key(F14, true));
        assert!(within(Duration::from_secs(10), || screen().locked()), "{:?}", screen());
        // The viewer types on: nothing reaches the lock screen's clock.
        for _ in 0..40 {
            inj.handle(&key(F14, true));
            inj.handle(&key(F14, false));
            assert_ne!(front(), Front::Desktop, "never open in between");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(files_stay());
        println!("then the PC shows {}", screen().describe());
        assert!(matches!(screen(), Screen::LockClock | Screen::Lock));
        assert_eq!(Watch::counts(), (0, 0));
        drop(watch);
    }
}

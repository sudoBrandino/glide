//! This PC's clipboard (docs/PROTOCOL.md §5), on a thread of its own: `ClipSync` decides, and the
//! Win32 code is the viewer's (`win::clipboard`). What the viewer copied stays on the clipboard after
//! the session: Windows holds it, not Glide.

use crate::clipboard::prepare_with_privacy;
use crate::host::clipboard::{Apply, ClipSync};
use crate::host::log;
use crate::host::session::ClipboardTask;
use crate::protocol::{ClipboardData, ClipboardPrivacy, CLIPBOARD_MAX_BYTES, CLIP_CAPS_FORMATTED};
use crate::win::audio::Event;
use crate::win::clipboard::{Formats, SETTLE_MS};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::WindowsAndMessaging::*;

/// How long another program may keep the clipboard to itself before Glide gives up on this change.
const OPEN_LIMIT: Duration = Duration::from_secs(2);
const OPEN_RETRY_MS: u32 = 30;

struct Shared {
    /// The latest from the viewer, not applied yet.
    incoming: Mutex<Option<(ClipboardData, ClipboardPrivacy)>>,
    /// The viewer turned sync off or on.
    switched: AtomicBool,
    ended: AtomicBool,
    /// Signals any of them.
    wake: Event,
}

// SAFETY: an event handle may be used from any thread.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn wake(&self) {
        // SAFETY: the handle lives as long as `self`.
        let _ = unsafe { SetEvent(self.wake.0) };
    }
    fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

pub struct Clipboard(Arc<Shared>);

impl Clipboard {
    pub fn start(mut sync: ClipSync) -> Result<Clipboard, String> {
        // SAFETY: plain Win32 calls; the event is closed by `Event`.
        let wake = Event(unsafe { CreateEventW(None, false, false, None) }.map_err(|e| format!("event: {e}"))?);
        let shared = Arc::new(Shared { incoming: Mutex::default(), switched: AtomicBool::new(false), ended: AtomicBool::new(false), wake });
        sync.start(marker());
        let s = shared.clone();
        // Never joined: a program that hands out its content late can hold the thread up.
        std::thread::Builder::new()
            .name("glide-clipboard".into())
            .spawn(move || {
                if let Err(e) = run(&s, &mut sync) {
                    log(&format!("clipboard: {e}"));
                }
            })
            .map_err(|e| format!("thread: {e}"))?;
        Ok(Clipboard(shared))
    }
}

impl ClipboardTask for Clipboard {
    const SWITCHES: bool = true;
    fn switched(&self) {
        *self.0.incoming.lock().unwrap() = None;
        self.0.switched.store(true, Ordering::SeqCst);
        self.0.wake();
    }
    fn apply(&self, d: ClipboardData, privacy: ClipboardPrivacy) {
        *self.0.incoming.lock().unwrap() = Some((d, privacy));
        self.0.wake();
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::SeqCst);
        self.0.wake();
    }
}

/// Changes with the clipboard's content.
fn marker() -> u64 {
    // SAFETY: no preconditions.
    u64::from(unsafe { GetClipboardSequenceNumber() })
}

/// An invisible window: Windows tells it about changes, and it owns what Glide puts there.
struct Window(HWND);

impl Window {
    fn new() -> windows::core::Result<Window> {
        // SAFETY: a window of a system class, used and destroyed on this thread only.
        unsafe {
            let w = Window(CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("Glide clipboard"), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)?);
            AddClipboardFormatListener(w.0)?;
            Ok(w)
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: see `new`.
        unsafe {
            let _ = RemoveClipboardFormatListener(self.0);
            let _ = DestroyWindow(self.0);
        }
    }
}

fn run(s: &Shared, sync: &mut ClipSync) -> Result<(), String> {
    let c = Desk { window: Window::new().map_err(|e| format!("no clipboard window: {e}"))?, formats: Formats::register(), s };
    // When to look at what was copied here. Something may have been copied before the window listened.
    let after_copy = || (Instant::now() + Duration::from_millis(SETTLE_MS.into()), marker());
    let mut look_at = Some(after_copy());
    loop {
        if s.ended() {
            if sync.ended(marker()) {
                c.remove_secret(sync);
            }
            return Ok(());
        }
        if s.switched.swap(false, Ordering::SeqCst) && sync.switched(marker()) {
            c.remove_secret(sync);
        }
        // Before looking at what was copied here: of two copies at the same time, both computers end
        // up with the viewer's.
        let incoming = s.incoming.lock().unwrap().take();
        if let Some((d, privacy)) = incoming {
            c.held_up(sync, |sync| c.apply(sync, d, privacy));
        }
        let wait = if let Some((when, at)) = look_at {
            let left = when.saturating_duration_since(Instant::now());
            if left.is_zero() {
                look_at = None;
                if marker() == at {
                    c.held_up(sync, |sync| c.look(sync, at));
                }
                continue;
            }
            // Rounded up, so that it doesn't wake just before the time.
            left.as_millis() as u32 + 1
        } else {
            INFINITE
        };
        // SAFETY: waits for the event or a message, and takes this thread's messages.
        unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[s.wake.0]), wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                if m.message == WM_CLIPBOARDUPDATE {
                    sync.noticed();
                    look_at = Some(after_copy());
                }
                DispatchMessageW(&m);
            }
        }
    }
}

/// Lets other programs' messages to this thread's window through for up to `ms`. A program that empties
/// the clipboard tells its owner and waits for that, so an owner's thread may never just sleep or work.
fn pause(ms: u32) {
    // SAFETY: `PeekMessageW` delivers what was sent; posted messages stay in the queue.
    unsafe {
        MsgWaitForMultipleObjectsEx(None, ms, QS_SENDMESSAGE, MWMO_NONE);
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
    }
}

struct Desk<'a> {
    window: Window,
    formats: Formats,
    s: &'a Shared,
}

impl Desk<'_> {
    /// Runs `f`, which can take a while, on another thread.
    fn aside<T: Send>(&self, f: impl FnOnce() -> T + Send) -> T {
        std::thread::scope(|t| {
            let h = t.spawn(f);
            while !h.is_finished() {
                pause(2);
            }
            h.join().unwrap_or_else(|p| std::panic::resume_unwind(p))
        })
    }

    /// Runs `f`, during which no change is noticed.
    fn held_up(&self, sync: &mut ClipSync, f: impl FnOnce(&mut ClipSync)) {
        let watch = sync.watch();
        f(sync);
        if watch.is_some_and(|w| self.aside(|| w.was_locked())) {
            sync.locked_meanwhile(marker());
        }
    }

    /// Empties the clipboard, as `ClipSync::switched` or `ended` asked.
    fn remove_secret(&self, sync: &mut ClipSync) {
        let at = marker();
        let opened = self.open_until(|| false);
        // SAFETY: open if `opened`, and closed here.
        let gone = opened.then(|| unsafe {
            let done = marker() == at && EmptyClipboard().is_ok();
            let _ = CloseClipboard();
            done.then(marker)
        });
        sync.cleared(gone.flatten());
    }

    /// False = the session is over, or another program keeps the clipboard.
    fn open(&self) -> bool {
        self.open_until(|| self.s.ended())
    }

    fn open_until(&self, stop: impl Fn() -> bool) -> bool {
        let until = Instant::now() + OPEN_LIMIT;
        while !stop() {
            // SAFETY: closed by the callers, on this thread.
            if unsafe { OpenClipboard(Some(self.window.0)) }.is_ok() {
                return true;
            }
            if Instant::now() >= until {
                log("clipboard: another program keeps it locked; giving up on this change");
                return false;
            }
            pause(OPEN_RETRY_MS);
        }
        false
    }

    /// The clipboard may have changed.
    fn look(&self, sync: &mut ClipSync, at: u64) {
        // SAFETY: no preconditions.
        let ours = unsafe { GetClipboardOwner() }.is_ok_and(crate::win::paste::owns);
        // Before it is open: the answer may take a moment.
        if !ours && !self.aside(|| sync.may_look(at)) {
            return;
        }
        if !self.open() {
            if sync.changed(at, false) {
                sync.unsent();
            }
            return;
        }
        // A later copy has its own queued notification, settling time and lock check.
        if marker() != at {
            let _ = unsafe { CloseClipboard() };
            return;
        }
        // SAFETY: the clipboard is open, and closed here on every way out.
        if unsafe { GetClipboardOwner() }.is_ok_and(crate::win::paste::owns) {
            let _ = unsafe { CloseClipboard() };
            return sync.promised(at);
        }
        // SAFETY: the clipboard is still open. Close it before handing off any content.
        let (clip, private, at) = unsafe {
            if CountClipboardFormats() == 0 {
                let _ = CloseClipboard();
                return sync.emptied(at);
            }
            let private = self.formats.private().is_some();
            let read = if self.formats.has_files() && sync.changed_to_files(at, private) {
                match self.formats.files() {
                    Some(paths) if paths.is_empty() => sync.not_files(private),
                    files => {
                        let at = marker();
                        let _ = CloseClipboard();
                        return sync.files(files.unwrap_or_default(), at);
                    }
                }
            } else {
                sync.changed(at, private)
            };
            if !read {
                let _ = CloseClipboard();
                return;
            }
            // A secret is never sent formatted (§5.1).
            let kinds = sync.takes().load(Ordering::SeqCst) & if private { !CLIP_CAPS_FORMATTED } else { !0 };
            let clip = self.formats.content(kinds, CLIPBOARD_MAX_BYTES);
            // Programs that hand out their content only when it's read change the marker by that.
            let at = marker();
            let _ = CloseClipboard();
            (clip, private, at)
        };
        match clip {
            Some(clip) => self.aside(|| sync.local(clip, private, at)),
            None => sync.unsent(),
        }
    }

    fn apply(&self, sync: &mut ClipSync, d: ClipboardData, privacy: ClipboardPrivacy) {
        let (seq, at) = (d.seq, marker());
        let (d, privacy) = match sync.incoming(d, privacy, at) {
            None => return,
            Some(Apply::Clear) => (ClipboardData { seq, ..Default::default() }, ClipboardPrivacy::Clear),
            Some(Apply::Set { text, png, html, rtf, concealed }) => {
                (ClipboardData { seq, text, png, html, rtf }, if concealed { ClipboardPrivacy::Concealed } else { ClipboardPrivacy::Ordinary })
            }
        };
        let p = match self.aside(|| prepare_with_privacy(&d, privacy)) {
            Ok(p) => p,
            Err(e) => return log(&format!("clipboard: {e}")),
        };
        if !self.open() {
            return;
        }
        // SAFETY: the clipboard is open, and closed on both ways.
        let written = unsafe {
            if privacy == ClipboardPrivacy::Clear && marker() != at {
                let _ = CloseClipboard();
                return; // somebody copied something else in between
            }
            self.formats.write_and_close(self.window.0, &p)
        };
        match written {
            Ok((all, at)) => {
                if !all {
                    log("clipboard: Windows didn't take every format of what the viewer copied");
                }
                sync.applied(at);
            }
            Err(e) => log(&format!("clipboard: what the viewer copied was not applied: {e}")),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::clipboard::{dib_to_rgba, rgba_to_dib, rgba_to_png, Rgba};
    use crate::host::clipboard::tests::Peer;
    use crate::protocol::{HostMsg, CLIP_CAPS_PNG, CLIP_CAPS_TEXT};
    use crate::win::clipboard::CF_UNICODETEXT;

    /// Like a program that is idle: Glide can take the clipboard from it meanwhile.
    fn rest(ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            pause(5);
        }
    }

    /// Another program: its own window, and its own thread's clipboard access.
    pub(crate) struct App(Window, Formats);

    impl App {
        pub(crate) fn new() -> App {
            App(Window::new().unwrap(), Formats::register())
        }

        pub(crate) fn open(&self) {
            let until = Instant::now() + OPEN_LIMIT;
            while unsafe { OpenClipboard(Some(self.0 .0)) }.is_err() {
                assert!(Instant::now() < until, "the clipboard stays locked");
                pause(5);
            }
        }

        pub(crate) fn copy(&self, d: &ClipboardData, privacy: ClipboardPrivacy) {
            let p = prepare_with_privacy(d, privacy).unwrap();
            self.open();
            assert!(unsafe { self.1.write_and_close(self.0 .0, &p) }.unwrap().0);
        }

        /// As Explorer copies them (DROPFILES).
        pub(crate) fn copy_files(&self, paths: &[std::path::PathBuf]) {
            self.copy_files_with_text(paths, None);
        }

        fn copy_files_with_text(&self, paths: &[std::path::PathBuf], text: Option<&str>) {
            use std::os::windows::ffi::OsStrExt;
            let mut drop = [20u32, 0, 0, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
            for f in paths {
                drop.extend(f.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
            }
            if paths.is_empty() {
                drop.extend([0, 0]);
            }
            drop.extend([0, 0]);
            self.open();
            unsafe {
                EmptyClipboard().unwrap();
                assert!(crate::win::clipboard::set_global(crate::win::clipboard::CF_HDROP, &drop));
                if let Some(text) = text {
                    let bytes: Vec<_> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
                    assert!(crate::win::clipboard::set_global(CF_UNICODETEXT, &bytes));
                }
                CloseClipboard().unwrap();
            }
        }

        fn clear(&self) {
            self.open();
            unsafe {
                EmptyClipboard().unwrap();
                CloseClipboard().unwrap();
            }
        }

        /// The content, and whether it is marked as a secret.
        pub(crate) fn paste(&self) -> (Option<ClipboardData>, bool) {
            self.open();
            let (c, private) = unsafe { (self.1.content(CLIP_CAPS_TEXT | CLIP_CAPS_PNG, CLIPBOARD_MAX_BYTES), self.1.private().is_some()) };
            unsafe { CloseClipboard() }.unwrap();
            (c.map(|c| c.into_data(0, CLIPBOARD_MAX_BYTES, 0).unwrap()), private)
        }

        /// The content with its formatting (§5.1).
        pub(crate) fn look(&self) -> ClipboardData {
            self.open();
            let c = unsafe { self.1.content(!0, CLIPBOARD_MAX_BYTES) };
            unsafe { CloseClipboard() }.unwrap();
            c.unwrap().into_data(0, CLIPBOARD_MAX_BYTES, !0).unwrap()
        }

        fn wait(&self, what: &str, want: &(Option<ClipboardData>, bool)) {
            let until = Instant::now() + Duration::from_secs(5);
            while self.paste() != *want {
                assert!(Instant::now() < until, "{what}: {:?}", self.paste());
                pause(10);
            }
        }
    }

    pub(crate) fn text(s: &str) -> ClipboardData {
        ClipboardData { seq: 0, text: Some(s.into()), ..Default::default() }
    }

    /// The next content the viewer gets; its number doesn't matter.
    fn next(p: &mut Peer) -> (ClipboardData, ClipboardPrivacy) {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match p.got().into_iter().next() {
                Some(HostMsg::Clipboard(d)) => return (ClipboardData { seq: 0, ..d }, ClipboardPrivacy::Ordinary),
                Some(HostMsg::ClipboardWithPrivacy(d, privacy)) => return (ClipboardData { seq: 0, ..d }, privacy),
                Some(m) => panic!("{m:?}"),
                None => assert!(Instant::now() < until, "nothing was sent"),
            }
            pause(5);
        }
    }

    fn nothing(p: &mut Peer) {
        rest(300);
        assert_eq!(p.got(), []);
    }

    /// See `syncs_with_the_real_clipboard`.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn announces_copied_files() {
        use crate::host::files::{FileDesk, OnClipboard};
        use crate::protocol::FileMsg;
        let app = App::new();
        let (mut sync, mut p) = Peer::new(true, false, true);
        let _files = crate::host::clipboard::tests::with_files(&mut sync);
        let _c = Clipboard::start(sync).unwrap();
        assert!(matches!(p.got()[..], [HostMsg::ClipboardCaps { .. }, HostMsg::File(FileMsg::Caps { .. })]));
        nothing(&mut p);

        let paths: Vec<std::path::PathBuf> = [r"C:\Windows\notepad.exe", r"C:\Übung ✓\a b.txt"].map(Into::into).into();
        app.copy_files_with_text(&paths, Some("names must not be sent"));
        let next = |p: &mut Peer| {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                let got = p.got();
                if !got.is_empty() {
                    return got;
                }
                assert!(Instant::now() < until, "nothing was sent");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert_eq!(next(&mut p), [HostMsg::File(FileMsg::Clip { clip: 1, items: 2 })]);
        assert_eq!(crate::host::win::files::Desk.copied(), Ok(OnClipboard { paths, concealed: false }));
        // Some apps publish an empty DROPFILES list alongside ordinary text.
        app.copy_files_with_text(&[], Some("something else ✓"));
        let mut got = next(&mut p);
        if got.len() == 1 {
            got.extend(next(&mut p));
        }
        assert_eq!(got, [
            HostMsg::File(FileMsg::Clip { clip: 2, items: 0 }),
            HostMsg::Clipboard(ClipboardData { seq: 1, ..text("something else ✓") }),
        ]);
        assert_eq!(crate::host::win::files::Desk.copied(), Ok(OnClipboard::default()));
    }

    /// Files copied on the viewer (§6.8). See `syncs_with_the_real_clipboard`.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn promised_files_are_not_sent_back() {
        use crate::paste::{End, Paste};
        use crate::protocol::{FileMsg, FILE_CAPS_PASTE};
        use std::sync::OnceLock;
        let app = App::new();
        app.copy(&text("before the session"), ClipboardPrivacy::Ordinary);
        let (sync, mut p) = Peer::new(true, false, true);
        let _c = Clipboard::start(sync).unwrap();
        p.got();
        let placer = Arc::new(OnceLock::<crate::win::paste::Placer>::new());
        let changed = placer.clone();
        let paste = Paste::new(End::Host, Default::default(), true, move |_| {
            if let Some(p) = changed.get() {
                p.changed();
            }
        });
        let _ = placer.set(crate::win::paste::Placer::start(paste.clone()).unwrap());
        let asked = Arc::new(Mutex::new(vec![]));
        let a = asked.clone();
        paste.connected(
            Arc::new(move |m: &FileMsg, _| {
                a.lock().unwrap().push(m.clone());
                Ok(())
            }),
            None,
        );
        paste.set_caps(FILE_CAPS_PASTE);
        let ours = || {
            // SAFETY: no preconditions.
            unsafe { GetClipboardOwner() }.is_ok_and(crate::win::paste::owns)
        };
        let wait = |what: &str, f: &dyn Fn() -> bool| {
            let until = Instant::now() + Duration::from_secs(5);
            while !f() {
                assert!(Instant::now() < until, "{what}");
                pause(5); // Windows tells the clipboard's last owner, `app`, and waits 5 s for it
            }
        };
        paste.on_message(FileMsg::Clip { clip: 1, items: 2 });
        wait("the promise is on the clipboard", &ours);
        nothing(&mut p);
        // Taken off again: the viewer's own clipboard isn't cleared by that.
        paste.on_message(FileMsg::Clip { clip: 2, items: 0 });
        wait("the promise is gone", &|| app.paste().0.is_none() && unsafe { CountClipboardFormats() } == 0);
        nothing(&mut p);
        // A copy made here replaces it, and stays when the session takes its promise back.
        paste.on_message(FileMsg::Clip { clip: 3, items: 1 });
        wait("the promise is back", &|| ours() && unsafe { CountClipboardFormats() } > 0);
        app.copy(&text("mine"), ClipboardPrivacy::Ordinary);
        assert_eq!(next(&mut p), (text("mine"), ClipboardPrivacy::Ordinary));
        paste.disconnected();
        placer.get().unwrap().stop();
        assert_eq!(app.paste().0, Some(text("mine")));
        assert_eq!(*asked.lock().unwrap(), [], "nothing was pasted, so nothing was asked for");
    }

    /// See `syncs_with_the_real_clipboard`.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn a_secret_goes_when_sync_ends() {
        use crate::host::clipboard::ClipSwitch;
        use ClipboardPrivacy::*;
        let app = App::new();
        let (mut sync, mut p) = Peer::new(true, true, true);
        let switch = ClipSwitch::new(true);
        sync.with_switch(switch.clone());
        let c = Clipboard::start(sync).unwrap();
        let turn = |on| {
            assert!(switch.set(on));
            c.switched();
        };
        assert!(matches!(p.got()[..], [HostMsg::ClipboardCaps { formats: 0x3F, .. }]));
        c.apply(text("secret"), Concealed);
        app.wait("secret", &(Some(text("secret")), true));
        turn(false);
        app.wait("off", &(None, false));
        // Nothing goes out or comes in, and what was copied meanwhile isn't sent afterwards.
        app.copy(&text("mine"), Ordinary);
        c.apply(text("too late"), Ordinary);
        nothing(&mut p);
        turn(true);
        nothing(&mut p);
        assert_eq!(app.paste(), (Some(text("mine")), false));
        app.copy(&text("mine"), Ordinary);
        assert_eq!(next(&mut p), (text("mine"), Ordinary));
        // Ordinary content stays.
        c.apply(text("from the Mac"), Ordinary);
        app.wait("text", &(Some(text("from the Mac")), false));
        turn(false);
        nothing(&mut p);
        assert_eq!(app.paste().0, Some(text("from the Mac")));
        turn(true);
        // A secret of another program is not Glide's to remove.
        app.copy(&text("a local secret"), Concealed);
        assert_eq!(next(&mut p), (text("a local secret"), Concealed));
        turn(false);
        nothing(&mut p);
        assert_eq!(app.paste(), (Some(text("a local secret")), true));
        turn(true);
        c.apply(text("secret"), Concealed);
        app.wait("secret again", &(Some(text("secret")), true));
        drop(c);
        app.wait("the session is over", &(None, false));
        crate::host::clipboard::secrets_gone(Duration::from_secs(5));
    }

    /// See `syncs_with_the_real_clipboard`. The PC isn't really locked.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn a_locked_pc_sends_nothing() {
        use crate::lock::{tests::Says, Lock::*};
        use ClipboardPrivacy::*;
        let (app, pc) = (App::new(), Says::default());
        let (sync, mut p) = Peer::on(&pc, true, true, true);
        let c = Clipboard::start(sync).unwrap();
        p.got();
        nothing(&mut p);
        app.copy(&text("hunter2"), Concealed);
        assert_eq!(next(&mut p), (text("hunter2"), Concealed));
        pc.set(Locked);
        app.copy(&text("while locked"), Ordinary);
        assert_eq!(next(&mut p), (ClipboardData::default(), Clear));
        app.copy(&text("the last"), Ordinary);
        nothing(&mut p);
        c.apply(text("from the Mac"), Ordinary);
        app.wait("a locked PC still takes it", &(Some(text("from the Mac")), false));
        app.copy(&text("the last"), Ordinary);
        // Unlocked before Glide reads it.
        rest(u64::from(SETTLE_MS) / 3);
        pc.set(Open);
        nothing(&mut p);
        app.copy(&text("after unlocking"), Ordinary);
        assert_eq!(next(&mut p), (text("after unlocking"), Ordinary));
    }

    /// See `syncs_with_the_real_clipboard`. Something else is copied while a copy is still being sent.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn copies_made_while_one_is_sent() {
        use crate::lock::{tests::Says, Lock::*};
        use ClipboardPrivacy::Ordinary;
        let (app, pc) = (App::new(), Says::default());
        let (tx, mut p) = Peer::link();
        let _c = Clipboard::start(ClipSync::new(tx, pc.ask(), true, true, true)).unwrap();
        p.got();
        nothing(&mut p);
        // Two large pictures in a row.
        for seed in [7u32, 11] {
            let mut n = seed;
            let mut noise = || {
                n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (n >> 24) as u8
            };
            let px = (0..700 * 500 * 4).map(|i| if i % 4 == 3 { 255 } else { noise() }).collect();
            let png = rgba_to_png(&Rgba { w: 700, h: 500, px }).unwrap();
            assert!(png.len() > 1_000_000);
            let picture = ClipboardData { seq: 0, text: None, png: Some(png), ..Default::default() };
            app.copy(&picture, Ordinary);
            assert!(next(&mut p) == (picture, Ordinary), "picture {seed}");
        }
        nothing(&mut p);
        // Slow connection: the first copy is on its way, and another is made meanwhile.
        let meanwhile = |p: &Peer, first: &str, second: &str, locked: bool| {
            let stalled = p.stall();
            app.copy(&text(first), Ordinary);
            rest(u64::from(SETTLE_MS) + 300);
            if locked {
                pc.set(Locked);
                rest(100);
            }
            app.copy(&text(second), Ordinary);
            pc.set(Open);
            drop(stalled);
        };
        meanwhile(&p, "one", "two", false);
        assert_eq!(next(&mut p), (text("one"), Ordinary));
        assert_eq!(next(&mut p), (text("two"), Ordinary));
        meanwhile(&p, "three", "while locked", true);
        assert_eq!(next(&mut p), (text("three"), Ordinary));
        nothing(&mut p);
        app.copy(&text("after unlocking"), Ordinary);
        assert_eq!(next(&mut p), (text("after unlocking"), Ordinary));
    }

    /// The real question, on a PC that somebody uses.
    #[test]
    fn windows_says_whether_this_pc_is_locked() {
        let a = crate::host::win::desktop::lock();
        assert!(!matches!(a, crate::lock::Lock::Unknown(_)), "{a:?}");
    }

    /// Replaces what is on this PC's clipboard, so it is ignored elsewhere than in CI.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn syncs_with_the_real_clipboard() {
        use ClipboardPrivacy::*;
        let app = App::new();
        app.copy(&text("before the session"), Ordinary);
        let (sync, mut p) = Peer::new(true, true, true);
        let takes = sync.takes();
        let c = Clipboard::start(sync).unwrap();
        assert!(matches!(p.got()[..], [HostMsg::ClipboardCaps { formats: 0x37, .. }]));
        nothing(&mut p);

        // Copied here.
        app.copy(&text("line 1\nline 2 ✓"), Ordinary);
        assert_eq!(next(&mut p), (text("line 1\nline 2 ✓"), Ordinary));
        // Formatted (§5.1), once the viewer takes that.
        let look = |s: &str, html: &str| ClipboardData { html: Some(html.into()), rtf: Some(b"{\\rtf1 \\b x}".to_vec()), ..text(s) };
        app.copy(&look("bold", "<b>bold ✓</b>"), Ordinary);
        assert_eq!(next(&mut p), (text("bold"), Ordinary));
        crate::host::clipboard::viewer_takes(&takes, !0);
        app.copy(&look("bold", "<b>bold ✓</b>"), Ordinary);
        assert_eq!(next(&mut p), (look("bold", "<b>bold ✓</b>"), Ordinary));
        c.apply(look("theirs", "<i>theirs</i>"), Ordinary);
        app.wait("formatted text", &(Some(text("theirs")), false));
        assert_eq!(app.look(), look("theirs", "<i>theirs</i>"));
        nothing(&mut p);
        app.copy(&text("hunter2"), Concealed);
        assert_eq!(next(&mut p), (text("hunter2"), Concealed));
        app.clear();
        assert_eq!(next(&mut p), (ClipboardData::default(), Clear));
        let img = Rgba { w: 4, h: 3, px: (0..48).map(|i| if i % 4 == 3 { 255 } else { i as u8 * 5 }).collect() };
        let png = rgba_to_png(&img).unwrap();
        let image = ClipboardData { seq: 0, text: None, png: Some(png.clone()), ..Default::default() };
        app.copy(&image, Ordinary);
        assert_eq!(next(&mut p), (image.clone(), Ordinary));
        assert_eq!(dib_to_rgba(&rgba_to_dib(&img)).unwrap().px, img.px);

        // A program that promises text first, and a moment later opens the clipboard again to put it
        // there. It doesn't answer meanwhile, so Glide must not have asked for the text yet.
        app.open();
        unsafe {
            EmptyClipboard().unwrap();
            let _ = SetClipboardData(CF_UNICODETEXT, None); // a promise returns no handle
            CloseClipboard().unwrap();
            std::thread::sleep(Duration::from_millis(30));
            OpenClipboard(Some(app.0 .0)).expect("Glide holds the clipboard while the program copies");
            CloseClipboard().unwrap();
        }
        app.copy(&text("kept its promise"), Ordinary);
        assert_eq!(next(&mut p), (text("kept its promise"), Ordinary));

        // Copied on the viewer: it doesn't come back.
        c.apply(text("from the Mac"), Ordinary);
        app.wait("text", &(Some(text("from the Mac")), false));
        c.apply(image.clone(), Ordinary);
        app.wait("image", &(Some(image), false));
        c.apply(text("secret"), Concealed);
        app.wait("secret", &(Some(text("secret")), true));
        c.apply(ClipboardData::default(), Clear);
        app.wait("cleared", &(None, false));
        nothing(&mut p);

        // A clear only takes what the viewer put there.
        app.copy(&text("mine"), Ordinary);
        assert_eq!(next(&mut p), (text("mine"), Ordinary));
        c.apply(ClipboardData::default(), Clear);
        nothing(&mut p);
        assert_eq!(app.paste(), (Some(text("mine")), false));

        // Another program has the clipboard open, and then empties what Glide put there: it must
        // not have to wait for Glide.
        c.apply(text("from the Mac"), Ordinary);
        app.wait("text", &(Some(text("from the Mac")), false));
        app.open();
        c.apply(text("waits for the other program"), Ordinary);
        rest(100);
        let t = Instant::now();
        unsafe { EmptyClipboard() }.unwrap();
        assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
        unsafe { CloseClipboard() }.unwrap();
        app.wait("after the lock", &(Some(text("waits for the other program")), false));

        // The session is over: the content stays, and nothing is sent any more.
        p.got();
        drop(c);
        rest(100);
        assert_eq!(app.paste().0, Some(text("waits for the other program")));
        app.copy(&text("after the session"), Ordinary);
        nothing(&mut p);
    }
}

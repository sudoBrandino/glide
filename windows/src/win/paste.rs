//! Files copied on the Mac on the Windows clipboard, in the viewer (docs/PROTOCOL.md §6.7) and in the
//! host (§6.8; the logic is in `crate::paste`): Ctrl+V in Explorer, or in any program that takes virtual files, asks a COM data
//! object for a file group descriptor (names and sizes) and then for one stream per file.
//!
//! The data object lives on its own thread (`glide-paste`, a single-threaded apartment with a
//! message loop): Explorer's calls arrive there, so a slow network never holds up the viewer window.
//! A call that waits for the Mac waits in `CoWaitForMultipleHandles`, which keeps other calls
//! (a second paste, a cancel) flowing. No lock is held across such a wait.
//!
//! Looking at the clipboard costs nothing: which formats there are is answered here, the names are
//! asked for once somebody wants the descriptor, and contents move only when a stream is read.
//! `GetClipboardData` for the contents without a file index, which is how a program that saves every
//! format would end up here, is refused. Clipboard history and managers are told to skip the item.

use super::{clipboard, paste_target};
use crate::clipboard::PRIVACY_FORMATS;
use crate::paste::{file_group_descriptor, Caller, Entry, Listing, Paste, PasteError, Pastes, Reader, Waiter, Waker, MARK};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{implement, Error, Ref, Result, BOOL, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Ole::{OleInitialize, OleSetClipboard, OleUninitialize, ReleaseStgMedium, DROPEFFECT_COPY};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentThreadId, GetProcessIdOfThread, OpenThread, SetEvent, THREAD_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Another program has the clipboard open: try again this often, this many times.
const RETRY: Duration = Duration::from_millis(30);
const MAX_TRIES: u32 = 100;
const URLZONE_INTERNET: u32 = 3;
const TYMED_CONTENTS: u32 = TYMED_ISTREAM.0 as u32;
const TYMED_MEMORY: u32 = TYMED_HGLOBAL.0 as u32;

/// The clipboard threads that run. A host has one for each viewer that may come back (PROTOCOL.md §6.9).
static THREADS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Is `owner` (of the clipboard) this module?
pub fn owns(owner: HWND) -> bool {
    let thread = unsafe { GetWindowThreadProcessId(owner, None) };
    THREADS.lock().unwrap().contains(&thread)
}

// ------------------------------------------------------------------ waiting

/// An auto-reset event.
struct Event(HANDLE);

// A kernel handle, only used with thread-safe calls.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Arc<Event>> {
        Ok(Arc::new(Event(unsafe { CreateEventW(None, false, false, None) }?)))
    }
    fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Waits on the clipboard thread while other COM calls keep coming in.
struct ComWaiter(Arc<Event>);

impl Waiter for ComWaiter {
    fn waker(&self) -> Waker {
        let e = self.0.clone();
        Arc::new(move || e.set())
    }
    fn wait(&self, timeout: Duration) {
        if let Err(e) = unsafe { CoWaitForMultipleHandles(0, timeout.as_millis() as u32, &[self.0 .0]) } {
            if e.code() != RPC_S_CALLPENDING {
                std::thread::sleep(timeout.min(RETRY)); // can't wait here: at least don't spin
            }
        }
    }
}

// ------------------------------------------------------------------ data object

struct Formats {
    descriptor: u16,
    contents: u16,
    /// Copy, never move: the Mac keeps its files.
    effect: u16,
    /// Mark of the Web: Explorer marks what it writes with the zone given here.
    zone: u16,
    privacy: Vec<u16>,
}

fn formats() -> &'static Formats {
    static FORMATS: OnceLock<Formats> = OnceLock::new();
    FORMATS.get_or_init(|| {
        let register = |name: PCWSTR| unsafe { RegisterClipboardFormatW(name) as u16 };
        Formats {
            descriptor: register(CFSTR_FILEDESCRIPTORW),
            contents: register(CFSTR_FILECONTENTS),
            effect: register(CFSTR_PREFERREDDROPEFFECT),
            zone: register(CFSTR_ZONEIDENTIFIER),
            privacy: PRIVACY_FORMATS
                .iter()
                .map(|n| register(PCWSTR(n.encode_utf16().chain([0]).collect::<Vec<u16>>().as_ptr())))
                .collect(),
        }
    })
}

impl Formats {
    /// Every format with how it is handed over. The privacy formats come first, so they are there
    /// before anything a clipboard manager could want.
    fn all(&self) -> Vec<FORMATETC> {
        let of = |cf: u16, tymed: u32| FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed };
        let mut all: Vec<FORMATETC> = self.privacy.iter().map(|&cf| of(cf, TYMED_MEMORY)).collect();
        all.extend([self.descriptor, self.effect, self.zone].map(|cf| of(cf, TYMED_MEMORY)));
        all.push(of(self.contents, TYMED_CONTENTS));
        all
    }

    /// Whether `f` can be had at all.
    fn check(&self, f: &FORMATETC) -> Result<()> {
        let Some(have) = self.all().into_iter().find(|h| h.cfFormat == f.cfFormat) else { return Err(DV_E_FORMATETC.into()) };
        if f.dwAspect != have.dwAspect {
            return Err(DV_E_DVASPECT.into());
        }
        if f.tymed & have.tymed == 0 {
            return Err(DV_E_TYMED.into());
        }
        Ok(())
    }
}

fn com_error(e: &PasteError) -> HRESULT {
    HRESULT::from(WIN32_ERROR(e.win32()))
}

fn memory(bytes: &[u8]) -> Result<STGMEDIUM> {
    let hg = unsafe { clipboard::global_from(bytes) }.ok_or(E_OUTOFMEMORY)?;
    Ok(STGMEDIUM { tymed: TYMED_MEMORY, u: STGMEDIUM_0 { hGlobal: hg }, pUnkForRelease: ManuallyDrop::new(None) })
}

/// The thread the current COM call comes from, unknown if Windows doesn't say.
fn caller() -> Caller {
    let process_of = |thread: u32| unsafe {
        let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, thread).ok()?;
        let process = GetProcessIdOfThread(h);
        let _ = CloseHandle(h);
        (process != 0).then_some(process)
    };
    let thread = unsafe { CoGetCallerTID() }.unwrap_or(0);
    process_of(thread).map(|process| Caller { process, thread }).unwrap_or_default()
}

/// The window in front if it belongs to that program, else 0.
fn front_window(of: Caller) -> isize {
    let (front, mut process) = (unsafe { GetForegroundWindow() }, 0);
    unsafe { GetWindowThreadProcessId(front, Some(&mut process)) };
    if process != 0 && process == of.process { front.0 as isize } else { 0 }
}

/// The files of one announcement.
#[implement(IDataObject, IDataObjectAsyncCapability, Agile = false)]
struct Files {
    paste: Paste,
    gen: u64,
    clip: u32,
    /// Once it was asked for. The indexes in the descriptor refer to it.
    listing: OnceLock<Arc<Listing>>,
    pastes: Arc<Mutex<Pastes>>,
}

/// Files of `paste` as another program gets them.
#[cfg(test)]
pub(super) fn object(paste: &Paste) -> IDataObject {
    let (gen, clip) = paste.current().unwrap();
    Files::new(paste, gen, clip).into()
}

impl Files {
    fn new(paste: &Paste, gen: u64, clip: u32) -> Files {
        Files { paste: paste.clone(), gen, clip, listing: OnceLock::new(), pastes: Arc::default() }
    }

    fn list(&self) -> Result<&Arc<Listing>> {
        let waiter = ComWaiter(Event::new()?);
        let l = self.paste.listing(self.gen, self.clip, &waiter).map_err(|e| Error::from(com_error(&e)))?;
        Ok(self.listing.get_or_init(|| l))
    }

    fn descriptor(&self, by: Caller) -> Result<STGMEDIUM> {
        // Before anything is waited for: the window in front is still the one that pastes.
        let front = front_window(by);
        if self.pastes.lock().unwrap().asked(by, front) {
            let asked = ComWaiter(Event::new()?);
            let woken = asked.waker();
            if paste_target::lacks_streams(HWND(front as *mut c_void), move || woken(), |t| asked.wait(t)) {
                self.pastes.lock().unwrap().unmarkable(by);
            }
        }
        memory(&file_group_descriptor(self.list()?))
    }

    fn contents(&self, by: Caller, lindex: i32) -> Result<STGMEDIUM> {
        // No index: not a paste of one of the files (see the module comment).
        let entry = usize::try_from(lindex).map_err(|_| Error::from(DV_E_LINDEX))?;
        let listing = match self.listing.get() {
            Some(l) => l,
            None => self.list()?,
        };
        let stream: IStream = match listing.entries().nth(entry).ok_or(DV_E_LINDEX)? {
            // Explorer takes this as "leave it", without an error.
            Entry::Mark(item) if !self.pastes.lock().unwrap().wants_mark(by, item) => return Err(HRESULT::from(ERROR_CANCELLED).into()),
            Entry::Mark(_) => unsafe { SHCreateMemStream(Some(MARK)) }.ok_or(E_OUTOFMEMORY)?,
            Entry::Item(item) => {
                let reader = self.paste.reader(listing, item).ok_or(DV_E_LINDEX)?;
                self.pastes.lock().unwrap().reading(by, item);
                Contents {
                    name: listing.items[item].name.rsplit('\\').next().unwrap_or_default().to_string(),
                    size: reader.size(),
                    waiter: ComWaiter(Event::new()?),
                    reader: Mutex::new(reader),
                    pastes: self.pastes.clone(),
                    by,
                    item,
                }
                .into()
            }
        };
        Ok(STGMEDIUM { tymed: TYMED_CONTENTS, u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(stream)) }, pUnkForRelease: ManuallyDrop::new(None) })
    }
}

impl IDataObject_Impl for Files_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        let f = unsafe { format.as_ref() }.ok_or(E_INVALIDARG)?;
        let have = formats();
        have.check(f)?;
        match f.cfFormat {
            cf if cf == have.contents => self.contents(caller(), f.lindex),
            cf if cf == have.descriptor => self.descriptor(caller()),
            cf if cf == have.effect => memory(&DROPEFFECT_COPY.0.to_le_bytes()),
            cf if cf == have.zone => memory(&URLZONE_INTERNET.to_le_bytes()),
            _ => memory(&0u32.to_le_bytes()), // privacy: "no" to history and cloud
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        match unsafe { format.as_ref() } {
            Some(f) => formats().check(f).map_or_else(|e| e.code(), |()| S_OK),
            None => E_INVALIDARG,
        }
    }

    fn GetCanonicalFormatEtc(&self, format: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if format.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        unsafe {
            *out = *format;
            (*out).ptd = std::ptr::null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    /// Explorer reports how the paste went ("Performed DropEffect", …): nothing to do with it.
    fn SetData(&self, _: *const FORMATETC, medium: *const STGMEDIUM, release: BOOL) -> Result<()> {
        if release.as_bool() && !medium.is_null() {
            unsafe { ReleaseStgMedium(medium as *mut STGMEDIUM) }; // ours now
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&formats().all()) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// Lets Explorer read on a thread of its own, so its window stays usable during a long paste.
impl IDataObjectAsyncCapability_Impl for Files_Impl {
    fn SetAsyncMode(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(true.into())
    }
    fn StartOperation(&self, _: Ref<IBindCtx>) -> Result<()> {
        let by = caller();
        self.pastes.lock().unwrap().start(by, front_window(by));
        Ok(())
    }
    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.pastes.lock().unwrap().any().into())
    }
    fn EndOperation(&self, _: HRESULT, _: Ref<IBindCtx>, _: u32) -> Result<()> {
        self.pastes.lock().unwrap().end(caller());
        Ok(())
    }
}

/// The contents of one file. Released before the end = cancelled.
#[implement(IStream, Agile = false)]
struct Contents {
    name: String,
    size: u64,
    waiter: ComWaiter,
    /// Only ever tried: a call that finds it taken came in while another one waits.
    reader: Mutex<Reader>,
    pastes: Arc<Mutex<Pastes>>,
    by: Caller,
    item: usize,
}

impl Contents {
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        let mut r = self.reader.try_lock().map_err(|_| Error::from(RPC_E_CANTCALLOUT_INEXTERNALCALL))?;
        r.read(buf, &self.waiter).map_err(|e| {
            self.pastes.lock().unwrap().failed(self.by, self.item);
            com_error(&e).into()
        })
    }
}

impl ISequentialStream_Impl for Contents_Impl {
    fn Read(&self, to: *mut c_void, len: u32, read: *mut u32) -> HRESULT {
        if !read.is_null() {
            unsafe { *read = 0 };
        }
        if len == 0 {
            return S_OK;
        }
        if to.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        // Zeroed first: a `&mut [u8]` must not point to uninitialized memory.
        let buf = unsafe {
            std::ptr::write_bytes(to as *mut u8, 0, len as usize);
            std::slice::from_raw_parts_mut(to as *mut u8, len as usize)
        };
        match self.read(buf) {
            Ok(n) => {
                if !read.is_null() {
                    unsafe { *read = n as u32 };
                }
                S_OK
            }
            Err(e) => e.code(),
        }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Contents_Impl {
    /// Where am I, how long is it, and back to the start: all a sequential source can do.
    fn Seek(&self, by: i64, origin: STREAM_SEEK, position: *mut u64) -> Result<()> {
        let mut r = self.reader.try_lock().map_err(|_| Error::from(RPC_E_CANTCALLOUT_INEXTERNALCALL))?;
        let at = r.position();
        let to = match origin {
            STREAM_SEEK_SET => Some(by as u64),
            STREAM_SEEK_CUR => at.checked_add_signed(by),
            STREAM_SEEK_END => self.size.checked_add_signed(by),
            _ => None,
        };
        let to = to.ok_or(STG_E_INVALIDFUNCTION)?;
        if to == 0 && (origin == STREAM_SEEK_SET || at != 0) {
            r.rewind();
            self.pastes.lock().unwrap().reading(self.by, self.item);
        } else if to != at {
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        if !position.is_null() {
            unsafe { *position = to };
        }
        Ok(())
    }

    fn CopyTo(&self, to: Ref<IStream>, len: u64, read: *mut u64, written: *mut u64) -> Result<()> {
        let to = to.ok()?;
        let (mut buf, mut total) = (vec![0u8; 256 << 10], 0u64);
        let mut result = Ok(());
        while total < len {
            let want = (len - total).min(buf.len() as u64) as usize;
            let n = match self.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            };
            let mut done = 0u32;
            result = unsafe { to.Write(buf.as_ptr() as *const c_void, n as u32, Some(&mut done)) }.ok();
            total += done as u64;
            if result.is_err() || done as usize != n {
                break;
            }
        }
        for p in [read, written] {
            if !p.is_null() {
                unsafe { *p = total };
            }
        }
        result
    }

    fn Stat(&self, out: *mut STATSTG, flags: &STATFLAG) -> Result<()> {
        if out.is_null() {
            return Err(STG_E_INVALIDPOINTER.into());
        }
        let mut name = PWSTR::null();
        if *flags != STATFLAG_NONAME {
            let wide: Vec<u16> = self.name.encode_utf16().chain([0]).collect();
            unsafe {
                let p = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
                if p.is_null() {
                    return Err(E_OUTOFMEMORY.into());
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                name = PWSTR(p);
            }
        }
        unsafe { out.write(STATSTG { pwcsName: name, r#type: STGTY_STREAM.0 as u32, cbSize: self.size, ..Default::default() }) };
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

// ------------------------------------------------------------------ clipboard thread

/// Keeps the clipboard in step with `Paste::current`.
pub struct Placer {
    event: Arc<Event>,
    quit: Arc<AtomicBool>,
    done: Mutex<mpsc::Receiver<()>>,
}

impl Placer {
    pub fn start(paste: Paste) -> std::result::Result<Placer, String> {
        let event = Event::new().map_err(|e| e.to_string())?;
        event.set(); // look at `current` right away
        let quit = Arc::new(AtomicBool::new(false));
        let (tx, done) = mpsc::channel();
        let (e, q) = (event.clone(), quit.clone());
        std::thread::Builder::new()
            .name("glide-paste".into())
            .spawn(move || {
                run(&paste, &e, &q);
                let _ = tx.send(());
            })
            .map_err(|e| e.to_string())?;
        Ok(Placer { event, quit, done: Mutex::new(done) })
    }

    /// `Paste::current` changed.
    pub fn changed(&self) {
        self.event.set();
    }

    /// Takes our files off the clipboard and ends the thread; waits briefly for it. Call
    /// `Paste::disconnected` first, so no call is left waiting for the Mac.
    pub fn stop(&self) {
        self.quit.store(true, Ordering::Relaxed);
        self.event.set();
        let _ = self.done.lock().unwrap().recv_timeout(Duration::from_secs(2));
    }
}

fn run(paste: &Paste, event: &Event, quit: &AtomicBool) {
    if let Err(e) = unsafe { OleInitialize(None) } {
        paste.end().log(format_args!("OleInitialize failed: {e}; files copied on the other computer can't be pasted in Explorer"));
        return;
    }
    // Opens the clipboard to take our files off it: then the owner is a window of this thread.
    let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("Static"), None, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) }.ok();
    let thread = unsafe { GetCurrentThreadId() };
    THREADS.lock().unwrap().push(thread);
    let mut placed: Option<(u64, u32)> = None;
    let (mut tries, mut retry) = (0, false);
    loop {
        let timeout = if retry { RETRY.as_millis() as u32 } else { u32::MAX };
        let woken = unsafe { MsgWaitForMultipleObjectsEx(Some(&[event.0]), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let quitting = quit.load(Ordering::Relaxed);
        if woken == WAIT_OBJECT_0 {
            tries = 0;
        } else if !retry && !quitting {
            continue;
        }
        let want = if quitting { None } else { paste.current() };
        let ok = match want {
            w if w == placed => true,
            Some((gen, clip)) => place(paste, gen, clip),
            None => take_off(hwnd),
        };
        if ok {
            placed = want;
        }
        tries += 1;
        retry = !ok && tries < MAX_TRIES;
        if !ok && !retry {
            paste.end().log(format_args!("the clipboard stayed locked by another program, giving up"));
            placed = want;
        }
        if quitting && !retry {
            break;
        }
    }
    THREADS.lock().unwrap().retain(|t| *t != thread);
    unsafe {
        if let Some(h) = hwnd {
            let _ = DestroyWindow(h);
        }
        OleUninitialize();
    }
}

fn place(paste: &Paste, gen: u64, clip: u32) -> bool {
    let files: IDataObject = Files::new(paste, gen, clip).into();
    let started = Instant::now();
    match unsafe { OleSetClipboard(&files) } {
        Ok(()) => {
            paste.end().log(format_args!("files copied on the other computer are ready to paste (clip {clip}, {} ms)", started.elapsed().as_millis()));
            true
        }
        Err(_) => false,
    }
}

/// Empties the clipboard if this thread's files are still on it (and nothing copied since).
fn take_off(hwnd: Option<HWND>) -> bool {
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        if GetClipboardOwner().is_ok_and(|o| GetWindowThreadProcessId(o, None) == GetCurrentThreadId()) {
            let _ = EmptyClipboard();
        }
        let _ = CloseClipboard();
    }
    true
}

#[cfg(test)]
mod tests {
    //! The real clipboard and the real shell: run explicitly (`--ignored`, see ci.yml), because it
    //! replaces the clipboard of whoever runs it.

    use super::*;
    use crate::paste::tests::{contents, rig, Fault, Rig};
    use std::path::{Path, PathBuf};
    use windows::core::{Interface, PCSTR};
    use windows::Win32::System::Ole::OleGetClipboard;

    /// Runs this thread's messages (the shell calls in) for up to `limit`, or until `until`.
    fn pump(limit: Duration, mut until: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + limit;
        loop {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if until() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn format(cf: u16, lindex: i32, tymed: u32) -> FORMATETC {
        FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex, tymed }
    }

    /// The clipboard as another program sees it, once it offers files.
    fn clipboard_files() -> IDataObject {
        let mut found = None;
        pump(Duration::from_secs(10), || {
            found = unsafe { OleGetClipboard() }.ok().filter(|d| unsafe { d.QueryGetData(&format(formats().descriptor, -1, TYMED_MEMORY)) } == S_OK);
            found.is_some()
        });
        found.expect("no files on the clipboard")
    }

    /// Closes the shell's dialogs about failed files as they appear (Cancel); returns their titles.
    fn dismiss_dialogs(seen: &mut Vec<String>) {
        unsafe extern "system" fn each(hwnd: HWND, seen: LPARAM) -> BOOL {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(hwnd).as_bool() {
                let (mut class, mut title) = ([0u16; 64], [0u16; 256]);
                let (c, t) = (GetClassNameW(hwnd, &mut class) as usize, GetWindowTextW(hwnd, &mut title) as usize);
                let text = format!("{}: {}", String::from_utf16_lossy(&class[..c]), String::from_utf16_lossy(&title[..t]));
                let seen = &mut *(seen.0 as *mut Vec<String>);
                if !seen.contains(&text) {
                    seen.push(text);
                }
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            true.into()
        }
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(seen as *mut _ as isize));
        }
    }

    /// The folder's own "Paste", which is what Ctrl+V in Explorer runs.
    fn paste_into(dir: &Path) {
        let wide: Vec<u16> = dir.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).unwrap();
            let menu: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject).unwrap();
            let popup = CreatePopupMenu().unwrap();
            menu.QueryContextMenu(popup, 0, 1, 0x7fff, CMF_NORMAL).ok().unwrap();
            let info = CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                lpVerb: PCSTR(c"paste".as_ptr() as *const u8),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            menu.InvokeCommand(&info).unwrap();
            let _ = DestroyMenu(popup);
        }
    }

    fn files_in(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                out.extend(files_in(&e.path()));
            } else {
                out.push(e.path());
            }
        }
        out.sort();
        out
    }

    struct Fixture {
        rig: Rig,
        placer: Placer,
        dir: PathBuf,
    }

    fn fixture(name: &str, files: &[(&str, usize)], fault: Fault) -> Fixture {
        let dir = std::env::temp_dir().join(format!("glide-paste-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // What a failed test left there must not be taken for this one's files.
        assert!(pump(Duration::from_secs(5), || unsafe { OpenClipboard(None) }.is_ok()));
        unsafe {
            EmptyClipboard().unwrap();
            let _ = CloseClipboard();
        }
        let rig = rig(files, fault);
        let placer = Placer::start(rig.paste.clone()).unwrap();
        Fixture { rig, placer, dir }
    }

    impl Fixture {
        fn finish(self) {
            self.rig.paste.disconnected();
            self.placer.stop();
            assert!(THREADS.lock().unwrap().is_empty(), "the clipboard thread ended");
            let left = unsafe { OleGetClipboard() }.is_ok_and(|d| unsafe { d.QueryGetData(&format(formats().descriptor, -1, TYMED_MEMORY)) } == S_OK);
            assert!(!left, "the files left the clipboard with the connection");
            std::fs::remove_dir_all(&self.dir).unwrap();
        }
    }

    const BIG: usize = 9 << 20;

    #[test]
    #[ignore = "uses the real clipboard and shell"]
    fn explorer_pastes_copied_files() {
        unsafe { OleInitialize(None).unwrap() };

        // Looking at the clipboard: every format it lists, as a program that saves them all does.
        let f = fixture("look", &[("a.txt", 5000)], Fault::None);
        drop(clipboard_files());
        unsafe {
            assert!(pump(Duration::from_secs(5), || OpenClipboard(None).is_ok()));
            let (mut cf, mut seen) = (0, 0);
            loop {
                cf = EnumClipboardFormats(cf);
                if cf == 0 {
                    break;
                }
                seen += 1;
                let got = GetClipboardData(cf).is_ok();
                assert!(!(got && cf == formats().contents as u32), "contents handed to a clipboard reader");
            }
            let _ = CloseClipboard();
            assert!(seen >= 8, "{seen} formats");
        }
        assert_eq!(f.rig.fetches(), 0, "looking fetched contents");
        f.finish();

        // A paste: contents, folders, times, Mark of the Web.
        let files = [("a.txt", 5000), ("empty", 0), ("Dir/b.bin", BIG), ("Dir/Sub/c.exe", 70_000)];
        let f = fixture("ok", &files, Fault::None);
        drop(clipboard_files());
        assert_eq!(f.rig.fetches(), 0, "nothing moves before the paste");
        paste_into(&f.dir);
        let mut dialogs = Vec::new();
        let done = |f: &Fixture| f.rig.events.lock().unwrap().iter().any(|e| matches!(e, crate::paste::Event::Pasted { .. })) && !f.rig.paste.busy();
        let ok = pump(Duration::from_secs(60), || files_in(&f.dir).len() == files.len() && done(&f));
        pump(Duration::from_secs(1), || false); // the shell sets times and closes files last
        dismiss_dialogs(&mut dialogs);
        println!("pasted {:?}; windows {dialogs:?}; fetches {}", files_in(&f.dir), f.rig.fetches());
        assert!(ok, "paste didn't finish: {:?}", f.rig.events.lock().unwrap());
        for (i, (name, size)) in files.iter().enumerate() {
            let p = f.dir.join(name);
            assert!(std::fs::read(&p).unwrap() == contents(i, *size), "{name}: wrong contents");
            let t = std::fs::metadata(&p).unwrap().modified().unwrap();
            println!("{name}: modified {:?}", t.duration_since(std::time::UNIX_EPOCH).unwrap());
            let zone = std::fs::read_to_string(format!("{}:Zone.Identifier", p.display()));
            println!("{name}: zone {zone:?}");
            assert!(zone.is_ok_and(|z| z.contains("ZoneId=3")), "{name}: no Mark of the Web");
        }
        f.finish();

        // A file that arrives damaged, one that changed, and a lost connection: an error, and no
        // file that looks complete.
        for (name, fault) in [("corrupt", Fault::Corrupt(0)), ("changed", Fault::ChangedAfter(0)), ("lost", Fault::Stall(0))] {
            let f = fixture(name, &[("big.bin", BIG)], fault);
            drop(clipboard_files());
            paste_into(&f.dir);
            let mut dialogs = Vec::new();
            let started = Instant::now();
            let failed = pump(Duration::from_secs(40), || {
                if fault == Fault::Stall(0) && started.elapsed() > Duration::from_secs(1) {
                    f.rig.paste.disconnected();
                }
                f.rig.events.lock().unwrap().iter().any(|e| matches!(e, crate::paste::Event::Failed(_)))
            });
            assert!(failed, "{name}: no failure reported");
            pump(Duration::from_secs(4), || {
                dismiss_dialogs(&mut dialogs);
                false
            });
            let left: Vec<_> = files_in(&f.dir).iter().map(|p| (p.clone(), std::fs::metadata(p).unwrap().len())).collect();
            println!("{name}: windows {dialogs:?}; left {left:?}; {:?}", f.rig.events.lock().unwrap());
            assert!(left.iter().all(|l| l.1 < BIG as u64), "{name}: a file that looks complete is left");
            f.finish();
        }

        // One of several files fails: the ones that arrived are whole and marked, and nothing has
        // the name of the one that didn't.
        let f = fixture("second", &[("a.txt", 5000), ("b.bin", BIG), ("c.txt", 5000)], Fault::ChangedAfter(1));
        drop(clipboard_files());
        paste_into(&f.dir);
        let mut dialogs = Vec::new();
        assert!(pump(Duration::from_secs(40), || f.rig.events.lock().unwrap().iter().any(|e| matches!(e, crate::paste::Event::Failed(_)))));
        pump(Duration::from_secs(4), || {
            dismiss_dialogs(&mut dialogs);
            false
        });
        println!("second: windows {dialogs:?}; left {:?}", files_in(&f.dir));
        assert!(!f.dir.join("b.bin").exists(), "a file that failed is left");
        for p in files_in(&f.dir) {
            let seed = if p.ends_with("a.txt") { 0 } else { 2 };
            assert!(std::fs::read(&p).unwrap() == contents(seed, 5000), "{p:?}: wrong contents");
            assert!(std::fs::read_to_string(format!("{}:Zone.Identifier", p.display())).is_ok(), "{p:?}: no Mark of the Web");
        }
        assert!(f.dir.join("a.txt").exists());
        f.finish();
        unsafe { OleUninitialize() };
    }

    /// Without the clipboard, which replaces our errors for a caller in this process.
    #[test]
    #[ignore = "uses COM"]
    fn marks_go_with_what_was_copied() {
        unsafe { OleInitialize(None).unwrap() };
        let r = rig(&[("a.txt", 5000), ("b.txt", 5000)], Fault::ChangedBefore(1));
        let (gen, clip) = r.paste.current().unwrap();
        let files = Files::new(&r.paste, gen, clip);
        let by = Caller { process: 7, thread: 1 };
        let left_out = Some(HRESULT::from(ERROR_CANCELLED));
        let get = |lindex| files.contents(by, lindex).map(|m| ManuallyDrop::into_inner(unsafe { m.u.pstm }).unwrap()).map_err(|e| e.code());
        let read = |s: &IStream| unsafe {
            let (mut buf, mut n) = ([0u8; 5000], 0);
            s.Read(buf.as_mut_ptr() as *mut c_void, 5000, Some(&mut n)).ok().map(|()| n)
        };
        assert!(get(1).is_ok(), "unknown: every mark");
        files.pastes.lock().unwrap().start(by, 0);
        unsafe { ReleaseStgMedium(&mut files.descriptor(by).unwrap()) };
        assert_eq!(get(1).err(), left_out, "skipped");
        assert_eq!(read(&get(0).unwrap()).unwrap(), 5000);
        assert!(get(1).is_ok(), "copied");
        let b = get(2).unwrap();
        assert!(read(&b).is_err());
        assert_eq!(get(3).err(), left_out, "failed: a mark would make an empty file");
        unsafe { b.Seek(0, STREAM_SEEK_SET, None).unwrap() };
        assert!(get(3).is_ok(), "read again");
        drop(b);
        files.pastes.lock().unwrap().unmarkable(by);
        assert_eq!(get(1).err(), left_out, "a drive without named streams");
        r.paste.disconnected();
        unsafe { OleUninitialize() };
    }

    #[test]
    #[ignore = "uses the real clipboard and shell"]
    fn streams_read_like_files() {
        unsafe { OleInitialize(None).unwrap() };
        let f = fixture("stream", &[("a.txt", 300_000)], Fault::None);
        let d = clipboard_files();
        unsafe {
            assert!(d.GetData(&format(formats().contents, -1, TYMED_CONTENTS)).is_err(), "no index, no contents");
            assert!(d.GetData(&format(formats().contents, 5, TYMED_CONTENTS)).is_err());
            // A program that doesn't announce a paste gets every mark.
            let mark = format(formats().contents, 1, TYMED_CONTENTS);
            ReleaseStgMedium(&mut d.GetData(&mark).unwrap());
            let mut m = d.GetData(&format(formats().contents, 0, TYMED_CONTENTS)).unwrap();
            let s: IStream = (*m.u.pstm).clone().unwrap();
            ReleaseStgMedium(&mut m);
            let mut st = STATSTG::default();
            s.Stat(&mut st, STATFLAG_DEFAULT).unwrap();
            assert_eq!((st.cbSize, st.pwcsName.to_string().unwrap().as_str()), (300_000, "a.txt"));
            CoTaskMemFree(Some(st.pwcsName.0 as *const _));
            let want = contents(0, 300_000);
            for _ in 0..2 {
                let (mut got, mut buf) = (Vec::new(), vec![0u8; 70_000]);
                loop {
                    let mut n = 0;
                    s.Read(buf.as_mut_ptr() as *mut c_void, buf.len() as u32, Some(&mut n)).ok().unwrap();
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n as usize]);
                    let mut at = 0;
                    s.Seek(0, STREAM_SEEK_CUR, Some(&mut at)).unwrap();
                    assert_eq!(at, got.len() as u64);
                }
                assert!(got == want);
                s.Seek(0, STREAM_SEEK_SET, None).unwrap();
            }
            assert!(d.cast::<IDataObject>().is_ok());
            println!("asynchronous through the clipboard: {}", d.cast::<IDataObjectAsyncCapability>().is_ok());
        }
        drop(d);
        f.finish();
        unsafe { OleUninitialize() };
    }
}

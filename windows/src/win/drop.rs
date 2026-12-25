//! Drag & drop onto the viewer window as an OLE drop target. Explorer hands over paths (`CF_HDROP`). Outlook, a
//! zip opened in Explorer and other programs whose files aren't on the disk hand over a file group descriptor
//! and the contents: those are fetched into a temporary folder first (`crate::drops`).
//!
//! A program that can hand over its files in the background (Explorer does) isn't waited for here. The others
//! only do it during the drop, so the window stands still meanwhile, as in every other program.

use super::files;
use crate::drops::{entries, Folder, Store};
use crate::files::Limits;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use windows::core::{implement, Interface, Ref, Result, HRESULT, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::Marshal::CoMarshalInterThreadInterfaceInStream;
use windows::Win32::System::Com::StructuredStorage::{CoGetInterfaceAndReleaseStream, StgCreateDocfile};
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{IDataObjectAsyncCapability, CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, HDROP};

/// What came out of a fetch: what to send and the folder that holds it, or why not.
pub type Fetched = std::result::Result<(Vec<PathBuf>, Folder), String>;

#[derive(Debug, Clone, Copy, PartialEq)]
enum What {
    Paths,
    /// Files that aren't on the disk.
    Virtual,
}

/// The descriptor's and the contents' format.
fn formats() -> (u16, u16) {
    static F: OnceLock<(u16, u16)> = OnceLock::new();
    // SAFETY: constant strings.
    *F.get_or_init(|| unsafe { (RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) as u16, RegisterClipboardFormatW(CFSTR_FILECONTENTS) as u16) })
}

fn format(cf: u16, lindex: i32, tymed: TYMED) -> FORMATETC {
    FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex, tymed: tymed.0 as u32 }
}

fn what(d: &IDataObject) -> Option<What> {
    // SAFETY: a valid format each time.
    let has = |cf| unsafe { d.QueryGetData(&format(cf, -1, TYMED_HGLOBAL)) } == S_OK;
    if has(CF_HDROP.0) {
        Some(What::Paths)
    } else {
        has(formats().0).then_some(What::Virtual)
    }
}

/// Handed over, and released again.
struct Medium(STGMEDIUM);

impl Medium {
    fn get(d: &IDataObject, f: FORMATETC) -> Result<Medium> {
        // SAFETY: a valid format; the medium is released once, below.
        unsafe { d.GetData(&f) }.map(Medium)
    }

    /// Of a TYMED_HGLOBAL.
    fn bytes(&self) -> Vec<u8> {
        if self.0.tymed != TYMED_HGLOBAL.0 as u32 {
            return Vec::new();
        }
        // SAFETY: the block is as long as GlobalSize says, and stays locked while it is copied.
        unsafe {
            let h = self.0.u.hGlobal;
            let p = GlobalLock(h) as *const u8;
            if p.is_null() {
                return Vec::new();
            }
            let all = std::slice::from_raw_parts(p, GlobalSize(h)).to_vec();
            let _ = GlobalUnlock(h);
            all
        }
    }
}

impl Drop for Medium {
    fn drop(&mut self) {
        // SAFETY: it came from GetData and isn't used after this.
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

fn said(e: windows::core::Error) -> String {
    format!("the program they come from didn't hand them over ({})", crate::host::win::hr(&e))
}

/// Fetches every file. On the drop's thread, or on one that the object was marshalled to.
fn fetch(d: &IDataObject, limits: Limits) -> Fetched {
    let (descriptor, contents) = formats();
    let all = entries(&Medium::get(d, format(descriptor, -1, TYMED_HGLOBAL)).map_err(said)?.bytes(), &limits)?;
    let mut store = Store::new(limits).map_err(|e| format!("no temporary folder: {e}"))?;
    for v in &all {
        if v.is_dir {
            store.folder(v)?;
            continue;
        }
        let any = TYMED(TYMED_ISTREAM.0 | TYMED_HGLOBAL.0 | TYMED_ISTORAGE.0);
        let m = Medium::get(d, format(contents, v.index, any)).map_err(said)?;
        // SAFETY: `tymed` says which member is there, and `m` keeps it until the end of this round.
        let (stream, storage) = unsafe {
            match TYMED(m.0.tymed as i32) {
                TYMED_ISTREAM => ((*m.0.u.pstm).clone(), None),
                TYMED_ISTORAGE => (None, (*m.0.u.pstg).clone()),
                _ => (None, None),
            }
        };
        if let Some(s) = stream {
            // Some programs hand it over at its end.
            // SAFETY: an open stream, and a buffer of the length that is given with it.
            let _ = unsafe { s.Seek(0, STREAM_SEEK_SET, None) };
            store.file(v, |buf| {
                let mut n = 0;
                unsafe { s.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut n)) }.ok().map_err(said)?;
                Ok(n as usize)
            })?;
        } else if let Some(s) = storage {
            // A whole mail: a compound file, which becomes one again.
            store.written(v, |path| {
                let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
                let copy = || -> Result<()> {
                    // SAFETY: `name` ends with a NUL, and both storages are open.
                    unsafe {
                        let new = StgCreateDocfile(PCWSTR(name.as_ptr()), STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, None)?;
                        s.CopyTo(None, None, &new)?;
                        new.Commit(0)
                    }
                };
                copy().map_err(said)
            })?;
        } else if m.0.tymed == TYMED_HGLOBAL.0 as u32 {
            let b = m.bytes();
            // The block may be longer than the file.
            let mut left = &b[..v.size.map_or(b.len(), |s| b.len().min(usize::try_from(s).unwrap_or(usize::MAX)))];
            store.file(v, |buf| {
                let n = left.len().min(buf.len());
                buf[..n].copy_from_slice(&left[..n]);
                left = &left[n..];
                Ok(n)
            })?;
        } else {
            return Err("the program they come from hands them over in a way that Glide doesn't know".into());
        }
    }
    Ok(store.finish())
}

/// The object in a form that another thread may take over.
struct Marshalled(IStream);

// SAFETY: such a stream is made for exactly this, and used by one thread only.
unsafe impl Send for Marshalled {}

/// Fetches the files, in the background if the program can do that, and calls `done`.
fn take(d: &IDataObject, limits: Limits, done: impl Fn(Fetched) + Copy + Send + 'static) {
    // SAFETY: COM runs on this thread, and the objects are used as their interfaces ask.
    let background = unsafe {
        d.cast::<IDataObjectAsyncCapability>().ok().filter(|a| a.GetAsyncMode().is_ok_and(|on| on.as_bool())).and_then(|a| {
            let m = Marshalled(CoMarshalInterThreadInterfaceInStream(&IDataObject::IID, d).ok()?);
            a.StartOperation(None).ok()?;
            Some((a, m))
        })
    };
    let Some((a, m)) = background else { return done(fetch(d, limits)) };
    let work = move || {
        let m = std::mem::ManuallyDrop::new(m); // the call below releases it
        // SAFETY: as above; every interface is released before COM ends here.
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let got = CoGetInterfaceAndReleaseStream::<_, IDataObject>(&m.0).map_err(said).and_then(|d| {
                let r = fetch(&d, limits);
                if let Ok(a) = d.cast::<IDataObjectAsyncCapability>() {
                    let (hr, effect) = if r.is_ok() { (S_OK, DROPEFFECT_COPY) } else { (E_ABORT, DROPEFFECT_NONE) };
                    let _ = a.EndOperation(hr, None, effect.0);
                }
                r
            });
            done(got);
            if com {
                CoUninitialize();
            }
        }
    };
    if std::thread::Builder::new().name("glide-drop".into()).spawn(work).is_err() {
        // SAFETY: the operation that was started above.
        let _ = unsafe { a.EndOperation(HRESULT(E_ABORT.0), None, 0) };
        done(Err("no thread for it".into()));
    }
}

#[implement(IDropTarget)]
struct Target {
    /// What is being dragged over the window.
    over: Mutex<Option<What>>,
}

/// Always a copy: the files stay where they are.
///
/// # Safety
/// `effect` is valid, as OLE gives it.
unsafe fn answer(effect: *mut DROPEFFECT, what: Option<What>) {
    *effect = if what.is_some() && (*effect).0 & DROPEFFECT_COPY.0 != 0 { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, d: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let over = d.as_ref().and_then(what);
        *self.over.lock().unwrap() = over;
        // SAFETY: OLE's own pointer.
        unsafe { answer(effect, over) };
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: OLE's own pointer.
        unsafe { answer(effect, *self.over.lock().unwrap()) };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        *self.over.lock().unwrap() = None;
        Ok(())
    }

    fn Drop(&self, d: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        *self.over.lock().unwrap() = None;
        let d = d.ok()?;
        // SAFETY: OLE's own pointer.
        unsafe { answer(effect, what(d)) };
        match what(d) {
            Some(What::Paths) => {
                let m = Medium::get(d, format(CF_HDROP.0, -1, TYMED_HGLOBAL))?;
                if m.0.tymed != TYMED_HGLOBAL.0 as u32 {
                    return Err(DV_E_TYMED.into());
                }
                // SAFETY: CF_HDROP comes as such a block, which `m` keeps.
                files::on_paths(unsafe { files::dropped(HDROP(m.0.u.hGlobal.0)) });
            }
            Some(What::Virtual) => {
                if let Some((id, limits)) = files::may_fetch() {
                    take(d, limits, move |got| files::on_fetched(id, got));
                }
            }
            None => {}
        }
        Ok(())
    }
}

/// UI thread (an STA with a message loop). False: only `WM_DROPFILES` works, which Explorer uses then.
pub fn register(hwnd: HWND) -> bool {
    let target: IDropTarget = Target { over: Mutex::new(None) }.into();
    // SAFETY: the window is this thread's. OLE keeps the target until the window is gone.
    unsafe { RegisterDragDrop(hwnd, &target) }.inspect_err(|e| crate::viewer_log!("files: no drop target: {e}")).is_ok()
}

/// Before a window goes while Glide goes on.
pub fn unregister(hwnd: HWND) {
    // SAFETY: the window is this thread's. It is an error if it was never registered.
    let _ = unsafe { RevokeDragDrop(hwnd) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paste::tests::{contents, rig, Fault};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use windows::Win32::System::Ole::OleInitialize;
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE};

    /// Glide's own data object, which has files that aren't on the disk, stands for the other program.
    #[test]
    fn files_that_are_not_on_the_disk_are_fetched() {
        unsafe { OleInitialize(None).unwrap() };
        let r = rig(&[("mail.msg", 70_000), (r"zip/ü.bin", 3), ("zip/empty", 0)], Fault::None);
        let d = super::super::paste::object(&r.paste);
        assert_eq!(what(&d), Some(What::Virtual));

        static GOT: Mutex<Option<mpsc::Sender<Fetched>>> = Mutex::new(None);
        let (tx, rx) = mpsc::channel();
        *GOT.lock().unwrap() = Some(tx);
        take(&d, Limits::default(), |f| drop(GOT.lock().unwrap().as_ref().unwrap().send(f)));
        let until = Instant::now() + Duration::from_secs(20);
        let (top, folder) = loop {
            if let Ok(f) = rx.try_recv() {
                break f.unwrap();
            }
            assert!(Instant::now() < until);
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let mail = top.iter().find(|p| p.ends_with("mail.msg")).unwrap();
        let zip = top.iter().find(|p| p.ends_with("zip")).unwrap();
        assert!(std::fs::read(mail).unwrap() == contents(0, 70_000));
        assert_eq!(std::fs::read(zip.join("ü.bin")).unwrap(), contents(1, 3));
        assert!(std::fs::read(zip.join("empty")).unwrap().is_empty());
        drop(folder);
        assert!(!mail.exists());

        let few = Limits { max_total_bytes: 10, max_files: 100 };
        assert!(fetch(&d, few).is_err());
    }
}

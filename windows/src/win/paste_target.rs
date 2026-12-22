//! Where a paste goes, as far as it can be told: the folder shown by the Explorer window it started
//! in. The clipboard doesn't say. It only decides whether the files' Mark of the Web is handed out as
//! a stream (`paste::Entry::Mark`): on a drive without named streams (exFAT, FAT32, some network
//! shares) Explorer would stop at the first. Whenever in doubt they are: a needless error is better
//! than files that don't say where they came from.

use std::time::Duration;
use windows::core::{w, Interface, Result, HSTRING, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Volume flag (winnt.h).
const FILE_NAMED_STREAMS: u32 = 0x4_0000;
/// How long to wait for Explorer to say which folder it shows.
const TIMEOUT: Duration = Duration::from_secs(1);

/// Does a paste started in the window `front` surely go to a drive that can't store marks? Asks
/// Explorer on a thread of its own, so a window that doesn't answer can't hold up the paste; `wait`
/// waits for `wake`.
pub fn lacks_streams(
    front: HWND,
    wake: impl Fn() + Send + 'static,
    wait: impl FnOnce(Duration),
) -> bool {
    if class_of(front) != "CabinetWClass" || !goes_to_shown_folder(front) {
        return false; // the desktop, a file dialog, another program, a folder in the navigation pane
    }
    let front = front.0 as isize;
    let (tx, rx) = std::sync::mpsc::channel();
    let asked = std::thread::Builder::new()
        .name("glide-paste-to".into())
        .spawn(move || unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() {
                let _ = tx.send(
                    folder_of(HWND(front as *mut _))
                        .ok()
                        .flatten()
                        .is_some_and(|f| !has_streams(&f)),
                );
                CoUninitialize();
            }
            wake();
        });
    if asked.is_err() {
        return false;
    }
    wait(TIMEOUT);
    rx.try_recv().unwrap_or(false)
}

fn class_of(hwnd: HWND) -> String {
    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut name) };
    String::from_utf16_lossy(&name[..n as usize])
}

/// Does a paste in the Explorer window `front` go to the folder it shows (or to one selected in it,
/// on the same drive)? Yes from the file list and its menu, where the keyboard is back by the time
/// the files are asked for, and from the toolbar. The navigation pane pastes into any folder.
fn goes_to_shown_folder(front: HWND) -> bool {
    unsafe {
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(GetWindowThreadProcessId(front, None), &mut gui).is_err() {
            return false;
        }
        let mut at = gui.hwndFocus;
        while !at.is_invalid() && at != front {
            let (class, parent) = (class_of(at), GetParent(at).unwrap_or_default());
            if class == "SHELLDLL_DefView"
                || (class == "Microsoft.UI.Content.DesktopChildSiteBridge" && parent == front)
            {
                return true;
            }
            at = parent;
        }
        false
    }
}

/// The folder in the Explorer window `front`, in its active tab. None: not a folder with a path.
unsafe fn folder_of(front: HWND) -> Result<Option<String>> {
    // Windows 11 lists every tab as a window of its own; the active one's comes first.
    let tab = FindWindowExW(Some(front), None, w!("ShellTabWindowClass"), None).ok();
    let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
    for i in 0..windows.Count()? {
        let Ok(browser) = windows
            .Item(&i.into())
            .and_then(|d| d.cast::<IWebBrowserApp>())
        else {
            continue;
        };
        if browser.HWND()?.0 != front.0 as isize {
            continue;
        }
        if tab.is_some() {
            let shell: IShellBrowser = browser
                .cast::<IServiceProvider>()?
                .QueryService(&SID_STopLevelBrowser)?;
            if Some(shell.GetWindow()?) != tab {
                continue;
            }
        }
        let url = HSTRING::from_wide(&browser.LocationURL()?);
        let mut path = [0u16; 2084];
        let mut len = path.len() as u32;
        return Ok(
            PathCreateFromUrlW(&url, PWSTR(path.as_mut_ptr()), &mut len, 0)
                .is_ok()
                .then(|| String::from_utf16_lossy(&path[..len as usize])),
        );
    }
    Ok(None)
}

/// Whether files in `folder` can have named streams (true if Windows doesn't say).
fn has_streams(folder: &str) -> bool {
    let (mut volume, mut flags) = ([0u16; 1024], 0u32);
    unsafe {
        GetVolumePathNameW(&HSTRING::from(folder), &mut volume).is_err()
            || GetVolumeInformationW(
                windows::core::PCWSTR(volume.as_ptr()),
                None,
                None,
                None,
                Some(&mut flags),
                None,
            )
            .is_err()
            || flags & FILE_NAMED_STREAMS != 0
    }
}

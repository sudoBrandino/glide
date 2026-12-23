//! Glide's menus on Windows: the ones it draws itself (`ui::menu`: the session's and those of the
//! icons beside the clock), and its items in the window's system menu, which is Windows' own.
//! Contents come from `menu_model`.

use super::ui_window::{self, Anchor as Place, Page, Spec};
use crate::menu_model::Item;
use crate::ui::menu::{Choice, Menu};
use std::cell::{Cell, RefCell};
use windows::core::PCSTR;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Opt the process into dark context menus when Windows is in dark app mode. Uses uxtheme's
/// unnamed exports `SetPreferredAppMode` (#135, 1 = AllowDark: follow the system setting) and
/// `FlushMenuThemes` (#136), what Explorer/Notepad use; silently does nothing if unavailable.
pub fn init_dark_mode() {
    unsafe {
        let Ok(ux) = LoadLibraryExW(windows::core::w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        if let Some(set_mode) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            set_mode(1);
            if let Some(flush) = GetProcAddress(ux, PCSTR(136 as *const u8)) {
                let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
                flush();
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Append `items` to `menu` (submenus are owned by, and destroyed with, their parent).
unsafe fn append(menu: HMENU, items: &[Item]) {
    for it in items {
        let mut mii = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, ..Default::default() };
        let mut text: Vec<u16>;
        match it {
            Item::Separator => {
                mii.fMask = MIIM_FTYPE;
                mii.fType = MFT_SEPARATOR;
            }
            Item::Info(t) => {
                // Plain text (host and display names): a '&' is not a mnemonic.
                text = wide(&t.replace('&', "&&"));
                mii.fMask = MIIM_STRING | MIIM_STATE;
                mii.fState = MFS_DISABLED;
                mii.dwTypeData = windows::core::PWSTR(text.as_mut_ptr());
            }
            Item::Cmd { cmd, label, checked, radio, enabled } => {
                text = wide(label);
                mii.fMask = MIIM_STRING | MIIM_STATE | MIIM_ID | MIIM_FTYPE;
                mii.fType = if *radio { MFT_RADIOCHECK } else { MFT_STRING };
                mii.wID = cmd.id();
                let mut st = MENU_ITEM_STATE(0);
                if *checked {
                    st |= MFS_CHECKED;
                }
                if !*enabled {
                    st |= MFS_DISABLED;
                }
                mii.fState = st;
                mii.dwTypeData = windows::core::PWSTR(text.as_mut_ptr());
            }
            Item::Sub { label, enabled, items } => {
                let Ok(sub) = CreatePopupMenu() else { continue };
                append(sub, items);
                text = wide(label);
                mii.fMask = MIIM_STRING | MIIM_STATE | MIIM_SUBMENU;
                mii.hSubMenu = sub;
                mii.fState = if *enabled { MENU_ITEM_STATE(0) } else { MFS_DISABLED };
                mii.dwTypeData = windows::core::PWSTR(text.as_mut_ptr());
            }
        }
        let n = GetMenuItemCount(Some(menu)).max(0) as u32;
        let _ = InsertMenuItemW(menu, n, true, &mii);
    }
}

/// Where to anchor the popup.
pub enum Anchor {
    /// Top-center at this screen point (below the connection bar tab).
    Below(POINT),
    /// At the mouse pointer.
    Cursor,
}

struct Open<C> {
    menu: RefCell<Menu<C>>,
    choice: Cell<Option<Choice<C>>>,
}

impl<C: Copy> Page for Open<C> {
    fn draw(&self, ui: &mut egui::Ui) -> bool {
        let done = self.menu.borrow_mut().ui(ui);
        if done.is_some() && self.choice.get().is_none() {
            self.choice.set(done);
        }
        done.is_some()
    }
    fn opened(&self, h: HWND) {
        self.menu.borrow_mut().framed = ui_window::round_edge(h);
    }
    fn act(&self, h: HWND) {
        ui_window::close(h);
    }
    fn size(&self) -> (f32, f32) {
        self.menu.borrow().size().into()
    }
}

/// Show a menu until something is chosen or it is closed, and return the chosen command.
pub fn track<C: Copy>(hwnd: HWND, items: Vec<Item<C>>, anchor: Anchor) -> Option<C> {
    let place = match anchor {
        Anchor::Below(p) => Place::Below(p),
        Anchor::Cursor => {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
            }
            Place::At(p)
        }
    };
    let page = Open { menu: RefCell::new(Menu::new(items, false)), choice: Cell::new(None) };
    let spec = Spec { title: "Glide menu", size: (0.0, 0.0), min: (0.0, 0.0), owner: Some(hwnd), main: false, prompt: None, menu: Some(place) };
    if let Err(e) = ui_window::run(&spec, &page) {
        crate::viewer_log!("menu: {e}");
    }
    match page.choice.get() {
        Some(Choice::Command(c)) => Some(c),
        _ => None,
    }
}

/// Number of default items in the system menu (before ours).
static SYS_BASE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// (Re)fill the Glide part of the window's system menu with `items`, in place (safe to call from
/// WM_INITMENU, so the check marks are current when it opens).
pub fn refresh_system_menu(hwnd: HWND, items: &[Item]) {
    use std::sync::atomic::Ordering;
    unsafe {
        let sys = GetSystemMenu(hwnd, false);
        if sys.is_invalid() {
            return;
        }
        let count = GetMenuItemCount(Some(sys));
        let base = match SYS_BASE.load(Ordering::Relaxed) {
            -1 => {
                SYS_BASE.store(count, Ordering::Relaxed);
                count
            }
            b => b,
        };
        // DeleteMenu by position also destroys submenus.
        for pos in (base..GetMenuItemCount(Some(sys))).rev() {
            let _ = DeleteMenu(sys, pos as u32, MF_BYPOSITION);
        }
        append(sys, items);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows::core::w;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    fn items() -> Vec<Item<u32>> {
        let one = |cmd, label: &str| Item::Cmd { cmd, label: label.into(), checked: false, radio: false, enabled: true };
        let more = (10..30).map(|i| one(i, &format!("Item {i}"))).collect();
        vec![Item::Info("Connected".into()), Item::Separator, one(1, "&One"), Item::Sub { label: "&More".into(), enabled: true, items: more }, one(2, "&Two")]
    }

    fn rect(h: HWND) -> RECT {
        let mut r = RECT::default();
        // SAFETY: plain calls on a window that may be gone.
        unsafe {
            let _ = GetWindowRect(h, &mut r);
        }
        r
    }

    /// Opens the menu over a window of its own and does `then` with (menu, that window).
    fn open(then: impl FnOnce(HWND, HWND) + Send + 'static) -> Option<u32> {
        let _screen = ui_window::screen();
        // SAFETY: a plain window of this thread, destroyed below.
        let owner = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("owner"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, 500, 400, None, None, None, None) }.unwrap();
        let o = owner.0 as isize;
        let t = std::thread::spawn(move || {
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(50));
                if let Ok(h) = unsafe { FindWindowW(w!("GlideWindow"), w!("Glide menu")) } {
                    std::thread::sleep(Duration::from_millis(200));
                    return then(h, HWND(o as *mut _));
                }
            }
            panic!("no menu");
        });
        let chosen = track(owner, items(), Anchor::Below(POINT { x: 350, y: 200 }));
        t.join().unwrap();
        // SAFETY: as above.
        unsafe { DestroyWindow(owner) }.unwrap();
        chosen
    }

    fn key(h: HWND, k: VIRTUAL_KEY) {
        // SAFETY: a posted message without pointers.
        unsafe { PostMessageW(Some(h), WM_KEYDOWN, WPARAM(k.0 as usize), LPARAM(0)) }.unwrap();
        std::thread::sleep(Duration::from_millis(150));
    }

    /// The window is under its anchor and as large as the submenu that is open.
    #[test]
    fn it_follows_its_submenus() {
        let chosen = open(|h, owner| {
            let small = rect(h);
            assert!(small.top == 200 && (small.left + small.right - 700).abs() <= 1, "{small:?}");
            assert!(unsafe { IsWindowEnabled(owner) }.as_bool(), "the session stays usable");
            [VK_DOWN, VK_DOWN, VK_RIGHT].into_iter().for_each(|k| key(h, k));
            let large = rect(h);
            assert!(large.bottom - large.top > small.bottom - small.top + 100, "{small:?} {large:?}");
            assert_eq!((large.left, large.right), (small.left, small.right));
            key(h, VK_DOWN);
            key(h, VK_RETURN);
        });
        assert_eq!(chosen, Some(11));
    }

    #[test]
    fn it_closes_without_a_choice() {
        assert_eq!(open(|h, _| key(h, VK_ESCAPE)), None);
        // Something else is clicked.
        let chosen = open(|_, owner| unsafe {
            let _ = SetForegroundWindow(owner);
        });
        assert_eq!(chosen, None);
    }
}

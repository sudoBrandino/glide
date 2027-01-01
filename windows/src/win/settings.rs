//! Settings (Glide menu / tray → Settings…), with This computer in the Glide app. What it looks
//! like is `crate::ui::settings`; the model and its rules are `crate::settings`; this computer's part
//! is `win::this_computer`; this does what the user chose.
//!
//! - A change is checked (`logic::validate`), saved (`logic::apply`) and in use at once
//!   (`app::apply_live_settings`), or refused with the reason, and then nothing of it holds.
//! - In a session's window, what only a restart picks up is collected; after the window closes
//!   Glide offers to restart (the `--after-setup` restart of `connections`), never inside its
//!   message loop.
//!
//! One window at a time, on the UI thread. In the app it follows the app's state twice a second.
//!
//! Test hook (`test-hooks` builds only, see `util::test_hook`): `GLIDE_SETTINGS_DUMP=x.bmp` prints
//! the draft as text, saves a capture of every place (`x-1.bmp` …) and closes the window.

use super::prompt::{self, Kind, Mark};
use super::this_computer::ThisComputer;
use super::ui_window::{self, Page, Spec, WM_PAGE};
use crate::settings::{self as logic, Draft, Running, Settings};
use crate::ui::settings::{Action, Facts, Managed, Place, Settings as View};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// `GLIDE_SETTINGS_DUMP`: the next place.
const WM_DUMP: u32 = WM_PAGE;

thread_local! {
    static OPEN: RefCell<Option<Rc<Window>>> = const { RefCell::new(None) };
}

struct Window {
    view: RefCell<View>,
    actions: RefCell<Vec<Action>>,
    /// What the config holds.
    saved: RefCell<Settings>,
    /// This computer's part: only in the app.
    host: Option<ThisComputer>,
    owner: HWND,
    window: Cell<HWND>,
    running: Running,
    config_path: Option<PathBuf>,
    default_dir: String,
    /// Saved changes that only a restart picks up.
    restart: RefCell<Vec<&'static str>>,
    dumped: Cell<usize>,
}

/// Show Settings (modal to `owner`). Returns after it closes, and after the restart it offered, if
/// any.
pub fn show(owner: HWND) {
    show_at(Some(owner), Place::General);
}

/// Bring the open window forward, at `place`. False when none is open.
pub fn bring_forward(place: Place) -> bool {
    let Some(o) = OPEN.with(|o| o.borrow().clone()).filter(|o| !o.window.get().is_invalid()) else { return false };
    let h = o.window.get();
    if let Ok(mut v) = o.view.try_borrow_mut() {
        v.go(place);
    }
    ui_window::changed(h);
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
    true
}

/// The app's state changed: show it now.
pub fn refresh() {
    if let Some(o) = OPEN.with(|o| o.borrow().clone()) {
        o.follow();
    }
}

unsafe extern "system" fn tick(_: HWND, _: u32, _: usize, _: u32) {
    refresh();
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn show_at(owner: Option<HWND>, place: Place) {
    if bring_forward(place) {
        return;
    }
    let host = if super::app::is_viewer() { None } else { ThisComputer::new() };
    let store = super::app::store_snapshot();
    let signin = signin(host.is_some());
    let initial = Settings::from_config(&store.config, signin.on);
    let (running, found) = super::app::settings_running();
    let default_dir = super::files::default_download_dir().display().to_string();
    let config_path = store.path();
    let facts = Facts {
        updates: host.is_some().then(super::update::card),
        host: host.as_ref().map(|h| h.facts()),
        viewer_problem: crate::identity_details::own_problem(crate::own_key::Role::Viewer),
        signin,
        has444: found.sharp(),
        addon_missing: found.addon_missing,
        has_host: store.config.host.as_deref().is_some_and(|h| !h.trim().is_empty()),
        usb_disabled: super::usb::policy().disabled,
        default_dir: default_dir.clone(),
        config_path: config_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
        fingerprint: super::app::viewer_fingerprint(),
        paired_macs: logic::paired_rows(&store.config, &initial.paired),
        in_use: running.pins.clone(),
        audio_note: if super::app::is_viewer() && initial.audio && !running.audio { "Glide was started without sound (--no-audio). It plays when Glide starts normally.".into() } else { String::new() },
        ..Default::default()
    };
    let o = Rc::new(Window {
        view: RefCell::new(View::new(facts, Draft::from_settings(&initial), place)),
        actions: RefCell::default(),
        saved: RefCell::new(initial),
        host,
        owner: owner.unwrap_or_default(),
        window: Cell::default(),
        running,
        config_path,
        default_dir,
        restart: RefCell::default(),
        dumped: Cell::new(0),
    });
    OPEN.with(|x| *x.borrow_mut() = Some(o.clone()));
    let shown = ui_window::run(&Spec { title: "Glide — Settings", size: (880.0, 680.0), min: (520.0, 420.0), owner, main: false, prompt: None, menu: None }, &*o);
    OPEN.with(|x| *x.borrow_mut() = None);
    if let Err(e) = shown {
        crate::viewer_log!("settings window unavailable: {e}");
        return;
    }
    let restart = o.restart.take();
    if !restart.is_empty() && super::app::is_viewer() {
        let text = "The connection closes and opens again. If you restart later, the changes apply then.";
        if prompt::confirm(Some(o.owner), Mark::Info, &format!("Restart Glide now to use the new {}?", logic::join_words(&restart)), text, ("Restart now", Kind::Primary), "Later") {
            // Keep this run's launch arguments (a Mac address or --listen on the command line wins
            // over the saved connection), so the restart reopens the same target.
            let args: Vec<String> = std::env::args().skip(1).collect();
            match super::setup::spawn_args(&super::setup::current_exe(), &logic::restart_args(&args)) {
                Ok(()) => super::app::end_session(),
                Err(e) => {
                    crate::viewer_log!("settings: restart: {e}");
                    prompt::say(Some(o.owner), Mark::Attention, "Glide couldn’t restart", &e);
                }
            }
        } else {
            crate::viewer_log!("settings: restart later for {}", logic::join_words(&restart));
        }
    }
}

/// "Open Glide when I sign in": how it is, and whether it is the user's to change.
fn signin(app: bool) -> Managed {
    if app {
        let v = super::glide_app::view();
        let ui = crate::packaged::signin_ui(v.open_at_signin, v.allow, v.machine_run, v.startup_state);
        return Managed { on: ui.checked, enabled: ui.enabled, note: ui.note.to_string() };
    }
    let startup = super::setup::autostart_state();
    let note = startup.and_then(crate::packaged::startup_note).unwrap_or("While this PC can be controlled, Glide always starts at sign-in. This opens its window too.");
    Managed { on: super::setup::autostart_on(startup), enabled: super::setup::autostart_user_managed(startup), note: note.into() }
}

impl Page for Window {
    fn draw(&self, ui: &mut egui::Ui) -> bool {
        let chosen = self.view.borrow_mut().ui(ui);
        let mut a = self.actions.borrow_mut();
        a.extend(chosen);
        !a.is_empty()
    }

    fn act(&self, h: HWND) {
        for a in self.actions.take() {
            self.do_action(h, a);
        }
    }

    fn opened(&self, h: HWND) {
        self.window.set(h);
        // Devices Glide shared with usbipd-win while its rule isn't in effect: offer Repair and
        // Stop sharing (checked on a thread of its own; a dialog only if needed).
        super::usb::check_shared(h, false);
        if let Some(host) = &self.host {
            if let Some(guided) = super::glide_app::take_after_switch() {
                self.view.borrow_mut().say(
                    "Switched to Glide for all users. If Glide was pinned to the taskbar, unpin the old icon and pin Glide again.".into(),
                    false,
                );
                host.move_firewall(h, Some(guided));
            } else {
                host.check_firewall(h, false);
            }
            unsafe { SetTimer(Some(h), 0x6c, 500, Some(tick)) };
        }
        if crate::util::test_hook("GLIDE_SETTINGS_DUMP").is_some() {
            let places = self.view.borrow().places().len();
            eprint!("{}", logic::to_text(&self.view.borrow().draft, self.view.borrow().facts.has444));
            let hh = h.0 as isize;
            std::thread::spawn(move || {
                for _ in 0..=places {
                    std::thread::sleep(Duration::from_millis(500));
                    let _ = unsafe { PostMessageW(Some(HWND(hh as *mut _)), WM_DUMP, WPARAM(0), LPARAM(0)) };
                }
            });
        }
    }

    fn closed(&self, h: HWND) {
        // What was being typed counts, if it can.
        if self.view.borrow().typing() {
            let d = self.view.borrow().draft.clone();
            if logic::validate(&d).is_ok() {
                self.save();
            }
        }
        unsafe {
            let _ = KillTimer(Some(h), 0x6c);
        }
        self.window.set(HWND::default());
    }

    fn message(&self, h: HWND, msg: u32) {
        if let (WM_DUMP, Some(path)) = (msg, crate::util::test_hook("GLIDE_SETTINGS_DUMP")) {
            let n = self.dumped.replace(self.dumped.get() + 1);
            let places = self.view.borrow().places();
            if n > 0 {
                let file = format!("{}-{n}.bmp", path.strip_suffix(".bmp").unwrap_or(&path));
                match super::prompt::dump_window(h, &file) {
                    Ok((w, hh)) => crate::viewer_log!("settings: dumped {w}x{hh} {:?} to {file}", places[n - 1]),
                    Err(e) => crate::viewer_log!("settings: dump failed: {e}"),
                }
            }
            match places.get(n) {
                Some(p) => self.view.borrow_mut().go(*p),
                None => ui_window::close(h),
            }
        }
    }
}

impl Window {
    /// Show what the app knows now.
    fn follow(&self) {
        let (Some(host), false) = (&self.host, self.window.get().is_invalid()) else { return };
        if let Some((text, problem)) = host.poll() {
            if let Ok(mut v) = self.view.try_borrow_mut() {
                v.say(text, problem);
            }
        }
        #[cfg(feature = "secure-screens")]
        if let Some((text, problem)) = host.secure.poll() {
            if let Ok(mut v) = self.view.try_borrow_mut() {
                v.say(text, problem);
            }
        }
        let (facts, signin, updates) = (host.facts(), signin(true), Some(super::update::card()));
        // Drawing it? The next tick is soon.
        let Ok(mut v) = self.view.try_borrow_mut() else { return };
        let same = v.facts.host.as_ref() == Some(&facts) && v.facts.signin == signin && v.facts.updates == updates;
        if !same {
            v.facts.host = Some(facts);
            v.facts.updates = updates;
            self.saved.borrow_mut().autostart = signin.on;
            v.set_signin(signin);
            drop(v);
            ui_window::changed(self.window.get());
        }
    }

    fn do_action(&self, h: HWND, a: Action) {
        match a {
            Action::Save => self.save(),
            Action::Browse => {
                let now = self.view.borrow().draft.download_dir.trim().to_string();
                if let Some(dir) = unsafe { pick_folder(h, if now.is_empty() { &self.default_dir } else { &now }) } {
                    self.view.borrow_mut().draft.download_dir = dir;
                    self.save();
                }
            }
            Action::OpenConfig => {
                if let Some(p) = &self.config_path {
                    super::tray::open_in_editor(p);
                }
            }
            Action::Licenses => match crate::licenses::file(std::env::current_exe().ok().as_deref(), &std::env::temp_dir()) {
                Ok(f) => super::tray::open_in_editor(&f),
                Err(e) => self.view.borrow_mut().say(format!("The licenses can’t be shown: {e}"), true),
            },
            Action::Unpair(key) => {
                // It is forgotten at all of its addresses.
                let same = super::app::store_snapshot().config.places(&key);
                self.view.borrow_mut().draft.values.paired.retain(|k| *k != key && !same.contains(k));
                self.save();
            }
            Action::Reset => {
                let d = Draft::from_settings(&self.view.borrow().draft.values.reset());
                self.view.borrow_mut().draft = d;
                self.save();
            }
            Action::GetAddon => {
                let link = wide(crate::decoding::ADDON_LINK);
                // SAFETY: the link ends with a zero and lives for the call.
                unsafe { ShellExecuteW(Some(h), w!("open"), PCWSTR(link.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
            }
            Action::CopyViewerKey => {
                let text = self.view.borrow().facts.fingerprint.clone();
                self.copy(h, Action::CopyViewerKey, Some(text));
            }
            // Not inside the call: what is borrowed there stays so until `copy` is done.
            Action::CopyAddress => {
                let text = self.view.borrow().facts.host.as_ref().and_then(|x| x.address.clone());
                self.copy(h, Action::CopyAddress, text);
            }
            Action::CopyKey => {
                let text = self.view.borrow().facts.host.as_ref().and_then(|x| x.key.clone());
                self.copy(h, Action::CopyKey, text);
            }
            Action::Close => ui_window::close(h),
            Action::Update(what) => super::update::choose(what),
            Action::Allow(on) => self.host(|x| {
                x.allow(on)?;
                if on {
                    // The rules matter now: check them again.
                    x.check_firewall(h, false);
                }
                Ok(())
            }),
            Action::ShowFiles(on) => self.host(|x| x.show_files(on)),
            Action::EndFiles(id) => super::glide_app::end_files(id),
            Action::AllowPower(on) => self.host(|x| x.switch("power", on)),
            Action::AllowPrivacy(on) => self.host(|x| x.switch("privacyScreen", on)),
            Action::Pairing(open) => super::glide_app::pairing(open),
            Action::Remove(key) => self.host(|x| x.remove(&key)),
            Action::Anywhere(text) => match crate::away::link::Link::parse(&text) {
                Some(l) => {
                    self.view.borrow_mut().link_taken();
                    self.host(|x| x.anywhere(|p| crate::away::settings::set(p, &l)));
                }
                None if text.is_empty() => self.view.borrow_mut().link_taken(),
                None => self.view.borrow_mut().refused_link(crate::ui::settings::NO_LINK.into()),
            },
            Action::AnywhereOff => self.host(|x| x.anywhere(crate::away::settings::turn_off)),
            Action::AnywhereSeen => self.host(|x| x.anywhere(crate::away::settings::seen)),
            Action::CheckFirewall => self.host(|x| {
                x.check_firewall(h, false);
                Ok(())
            }),
            // Windows Firewall has Repair instead.
            Action::CopyFirewall => {}
            Action::RepairFirewall => {
                if let Some(text) = self.host.as_ref().and_then(|x| x.repair_question()) {
                    self.view.borrow_mut().ask("Repair Windows Firewall?".into(), text, "Continue", Action::RepairNow);
                }
            }
            #[cfg(feature = "secure-screens")]
            Action::AllowSecure => self.host(|x| {
                x.secure.set_up(h);
                Ok(())
            }),
            #[cfg(feature = "secure-screens")]
            Action::RemoveSecure(key) => self.host(|x| {
                x.secure.remove(&key);
                Ok(())
            }),
            // No release shows what asks for it.
            #[cfg(not(feature = "secure-screens"))]
            Action::AllowSecure | Action::RemoveSecure(_) => {}
            Action::RepairNow => self.host(|x| {
                x.check_firewall(h, true);
                Ok(())
            }),
            Action::MoveFirewall => self.host(|x| {
                x.move_firewall(h, None);
                Ok(())
            }),
        }
        self.follow();
    }

    /// Do something with this computer; an error is shown.
    fn host(&self, f: impl FnOnce(&ThisComputer) -> Result<(), String>) {
        if let Some(Err(e)) = self.host.as_ref().map(f) {
            self.view.borrow_mut().say(e, true);
        }
    }

    fn copy(&self, h: HWND, what: Action, text: Option<String>) {
        let Some(text) = text else { return };
        // First: Windows may bring this window other messages meanwhile.
        let copied = unsafe { copy_text(h, &text) };
        let mut v = self.view.borrow_mut();
        if copied {
            v.copied(what);
        } else {
            v.say("Another program is using the clipboard. Try again.".into(), true);
        }
    }

    /// Check, save and use the draft. When that fails nothing of it holds, and the window says why.
    fn save(&self) {
        let draft = self.view.borrow().draft.clone();
        let before = self.saved.borrow().clone();
        let mut after = match logic::validate(&draft) {
            Ok(s) => s,
            Err((field, why)) => return self.view.borrow_mut().refused(field, why),
        };
        let ch = logic::diff(&before, &after, &self.running);
        if !ch.any {
            return self.view.borrow_mut().saved(Draft::from_settings(&after), None);
        }
        let set_signin = |on| match self.host {
            Some(_) => super::glide_app::set_open_at_signin(on),
            None => super::setup::set_autostart(on, &super::setup::current_exe()),
        };
        let fail = |why: String| {
            crate::viewer_log!("settings: not saved: {why}");
            self.view.borrow_mut().failed(Draft::from_settings(&before), format!("This couldn’t be saved, so nothing changed. {why}"));
        };
        if let Some(on) = ch.autostart {
            if let Err(e) = set_signin(on) {
                return fail(e);
            }
        }
        if let Err(e) = super::app::update_store_or_undo(|c| logic::apply(c, &before, &after)) {
            if ch.autostart.is_some() {
                let _ = set_signin(before.autostart);
            }
            return fail(e.to_string());
        }
        // `apply` may have moved pins (a listen-port change re-keys listen-mode pairings).
        let config = super::app::store_snapshot().config;
        after.paired = config.pinned_hosts.keys().cloned().collect();
        super::app::apply_live_settings(self.owner, &ch.live);
        crate::viewer_log!("settings: saved (live {:?}, restart {:?})", ch.live, ch.restart);
        let mut pending = self.restart.borrow_mut();
        let new = ch.restart.iter().any(|w| !pending.contains(w));
        for w in &ch.restart {
            if !pending.contains(w) {
                pending.push(w);
            }
        }
        let note = if self.host.is_some() {
            // A window that is open has read its settings already.
            let open = !super::glide_app::open_session_ids().is_empty();
            (open && !(ch.live.is_empty() && ch.restart.is_empty())).then(|| "Windows that are open now keep the setting they started with. Connect again to use the new one.".to_string())
        } else {
            new.then(|| format!("The new {} takes effect when Glide restarts. It offers to when you close this window.", logic::join_words(&pending)))
        };
        let mut v = self.view.borrow_mut();
        v.facts.paired_macs = logic::paired_rows(&config, &after.paired);
        v.saved(Draft::from_settings(&after), note);
        *self.saved.borrow_mut() = after;
    }
}

/// IFileOpenDialog in folder mode. None = cancelled or failed (the failure is logged).
unsafe fn pick_folder(h: HWND, start: &str) -> Option<String> {
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::*;
    // The UI thread is already an STA (OleInitialize in app::run): S_FALSE, balanced below.
    // RPC_E_CHANGED_MODE would mean an MTA thread, where the shell dialog doesn't belong.
    let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    if com.is_err() {
        crate::viewer_log!("settings: folder picker needs a single-threaded apartment ({com:?})");
        return None;
    }
    let run = || -> windows::core::Result<Option<String>> {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dlg.SetOptions(dlg.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
        dlg.SetTitle(w!("Save received files in"))?;
        if !start.is_empty() {
            let p = wide(start);
            if let Ok(si) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(p.as_ptr()), None) {
                let _ = dlg.SetFolder(&si);
            }
        }
        if let Err(e) = dlg.Show(Some(h)) {
            return if e.code() == HRESULT::from(ERROR_CANCELLED) {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let p = dlg.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(Some(s).filter(|s| !s.is_empty()))
    };
    let picked = run();
    CoUninitialize();
    picked.unwrap_or_else(|e| {
        crate::viewer_log!("settings: folder picker failed: {e}");
        None
    })
}

/// Put `text` on the Windows clipboard (it then syncs to the Mac like anything copied).
pub(super) unsafe fn copy_text(h: HWND, text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let t: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    if OpenClipboard(Some(h)).is_err() {
        return false;
    }
    let mut ok = EmptyClipboard().is_ok();
    if ok {
        ok = false;
        if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, t.len() * 2) {
            let p = GlobalLock(g) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(t.as_ptr(), p, t.len());
                let _ = GlobalUnlock(g);
                ok = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(g.0))).is_ok();
            }
            if !ok {
                let _ = GlobalFree(Some(g));
            }
        }
    }
    let _ = CloseClipboard();
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window behind `view`, with nothing to save and without this computer's part.
    fn window(view: View) -> Window {
        let saved = logic::validate(&view.draft).expect("the draft holds");
        Window {
            view: RefCell::new(view),
            actions: RefCell::default(),
            saved: RefCell::new(saved),
            host: None,
            owner: HWND::default(),
            window: Cell::default(),
            running: Running::default(),
            config_path: None,
            default_dir: String::new(),
            restart: RefCell::default(),
            dumped: Cell::new(0),
        }
    }

    /// Whether it reaches beyond this window: another program, the settings of whoever runs this, or the
    /// app around it. A new action has to be put on one side.
    fn beyond(a: &Action) -> bool {
        match a {
            Action::Browse | Action::OpenConfig | Action::Licenses | Action::GetAddon => true,
            Action::Unpair(_) | Action::Reset => true,
            Action::Pairing(_) | Action::EndFiles(_) | Action::Update(_) => true,
            Action::Save | Action::CopyViewerKey | Action::CopyAddress | Action::CopyKey | Action::CopyFirewall | Action::Close => false,
            Action::Allow(_) | Action::ShowFiles(_) | Action::AllowPower(_) | Action::AllowPrivacy(_) | Action::Remove(_) => false,
            Action::Anywhere(_) | Action::AnywhereOff | Action::AnywhereSeen => false,
            Action::CheckFirewall | Action::RepairFirewall | Action::RepairNow | Action::MoveFirewall | Action::AllowSecure | Action::RemoveSecure(_) => false,
        }
    }

    /// What is still borrowed while an action borrows it again ends Glide, and only when somebody presses
    /// that button. So all of them are pressed here.
    #[test]
    fn every_button_does_its_work() {
        // A window that is gone can't open the clipboard: whoever runs this keeps theirs.
        let gone = unsafe {
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).unwrap();
            DestroyWindow(h).unwrap();
            h
        };
        let mut done = Vec::new();
        for (view, asked) in crate::ui::settings::tests::every_press() {
            let w = window(view);
            for a in asked.into_iter().filter(|a| !beyond(a)) {
                w.do_action(gone, a.clone());
                assert!(w.view.try_borrow_mut().is_ok(), "{a:?} gave it back");
                done.push(a);
            }
        }
        for a in [Action::CopyAddress, Action::CopyKey, Action::CopyViewerKey, Action::Save] {
            assert!(done.contains(&a), "{a:?} isn't among {done:?}");
        }
    }
}

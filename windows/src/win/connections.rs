//! The computers window: the saved Macs, with Connect, Add, Edit, Duplicate, Remove and Unpair.
//! What it looks like and how it is used is `crate::ui::computers`; the model and its rules live in
//! `crate::connections`; this does what the user chose.
//!
//! Two homes:
//! - The Glide app's main window ([`app_window`], `win::glide_app`): computers saved and found on
//!   Tailscale. Connect opens (or brings forward) a viewer session process for the computer
//!   (`Glide.exe --session <id>`); the window stays open. Config changes are read from and merged
//!   into config.json directly (sessions write it too).
//! - A viewer session's own window (`--session org`, Glide Cloud): Connect switches that viewer to
//!   another computer, restarting it when the target changes (the session thread resolves its
//!   target once, at startup).
//!
//! Anything that needs a restart (Connect, removing / unpairing / retargeting the active
//! connection) happens after `ui_window::run` returns, never inside its message loop.
//!
//! Test hook (`test-hooks` builds only, see `util::test_hook`): `GLIDE_CONNS_DUMP=x.bmp` saves a
//! capture of the window after ~0.5 s and closes it.

use super::ui_window::{self, Page, Spec, WM_PAGE};
use crate::connections::{self as logic, Draft, Row};
use crate::ui::computers::{Action, Computers, Facts, Near, Tone};
use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The organization's host list arrived (background refresh), or a session opened or closed.
const WM_ORG: u32 = WM_PAGE;
/// Discovered Tailscale peers arrived (background refresh).
const WM_TS: u32 = WM_PAGE + 1;
/// Background → form: (turn, result, address) of a Test.
const WM_TESTED: u32 = WM_PAGE + 2;
/// Whether this computer can be controlled changed.
const WM_SHARING: u32 = WM_PAGE + 3;
const WM_DUMP: u32 = WM_PAGE + 4;
/// Computers nearby came or went.
const WM_NEARBY: u32 = WM_PAGE + 5;

const RESTART_NOTE: &str = "Glide will reconnect when you close this window.";

/// What the Glide app gives its main window ([`app_window`]).
pub struct AppSide {
    /// Open a session window for saved connection `id`, or bring its open one forward.
    pub connect: Box<dyn Fn(&str) + Send + Sync>,
    /// Ids of the saved connections with an open session window.
    pub open: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Ids of the ones that are still being connected to (their window may not be there yet).
    pub opening: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Stop connecting to one of those and close its window.
    pub cancel: Box<dyn Fn(&str) + Send + Sync>,
    /// Glide Cloud: the organization's computers (a `--session org` window), None when unmanaged.
    pub org: Option<Box<dyn Fn() + Send + Sync>>,
    /// This computer… (Settings → This computer), modal to the given window.
    pub this_computer: Box<dyn Fn(HWND) + Send + Sync>,
}

static APP_SIDE: std::sync::OnceLock<AppSide> = std::sync::OnceLock::new();
/// The app's main window while it is open (0 = closed).
static APP_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn app_side() -> Option<&'static AppSide> {
    APP_SIDE.get()
}

/// The app's main window, if it is open.
pub fn app_window_handle() -> Option<HWND> {
    let h = APP_WINDOW.load(std::sync::atomic::Ordering::SeqCst);
    (h != 0).then_some(HWND(h as *mut _))
}

/// The Glide app's main window (returns once it closes). `side` is installed on the first call. A
/// second call while it is open brings it forward instead.
pub fn app_window(side: impl FnOnce() -> AppSide) {
    if let Some(h) = app_window_handle() {
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    if APP_SIDE.get().is_none() {
        let _ = APP_SIDE.set(side());
    }
    manage(HWND::default());
}

/// Refresh the app's main window (a session window opened or closed).
pub fn app_window_changed() {
    if let Some(h) = app_window_handle() {
        post(h.0 as isize, WM_ORG);
    }
}

fn post(h: isize, msg: u32) {
    unsafe {
        let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(0), LPARAM(0));
    }
}

/// What the main window says about controlling this computer.
static SHARING: Mutex<(&str, Tone)> = Mutex::new(("", Tone::Idle));

/// The agent's state changed: only that line does.
pub(super) fn update_sharing(v: &super::glide_app::View) {
    let news = super::this_computer::anywhere(v).filter(|a| a.unseen);
    let now = match (&v.status, v.allow) {
        // Until somebody has read it there.
        _ if news.as_ref().is_some_and(|a| a.server.is_none()) => ("No longer reachable from anywhere: read more", Tone::Attention),
        _ if news.is_some() => ("Reachable from anywhere: read more", Tone::Attention),
        _ if v.firewall.is_some() => ("Windows Firewall needs attention", Tone::Attention),
        (_, false) => ("This PC can’t be controlled", Tone::Idle),
        (None, true) if v.agent_note.as_deref() == Some("Starting…") => ("Getting this PC ready…", Tone::Idle),
        (None, true) => ("Controlling this PC doesn’t work", Tone::Attention),
        (Some(s), true) if s.cloud_session.is_some() => ("This PC is being controlled", Tone::Good),
        (Some(s), true) if !s.files_open.is_empty() => ("This PC’s files are open on another computer", Tone::Good),
        (Some(s), true) if s.pairing_left.is_some() => ("A new computer can pair now", Tone::Good),
        (Some(s), true) if !s.lan_allowed => ("Managed by your organization", Tone::Idle),
        (Some(s), true) if s.listening.is_empty() => ("This PC can’t be reached yet", Tone::Attention),
        _ => ("This PC can be controlled", Tone::Good),
    };
    let before = std::mem::replace(&mut *SHARING.lock().unwrap_or_else(|e| e.into_inner()), now);
    if let Some(h) = app_window_handle().filter(|_| before != now) {
        post(h.0 as isize, WM_SHARING);
    }
}

/// Config access: the viewer's live store in a session, config.json itself in the app.
fn update_store(f: impl FnOnce(&mut crate::config::Config)) {
    if app_side().is_some() {
        crate::config::Store::open(crate::config::config_dir()).0.update(f);
    } else {
        super::app::update_store(f);
    }
}

fn try_update_store(f: impl FnOnce(&mut crate::config::Config)) -> std::io::Result<()> {
    if app_side().is_some() {
        crate::config::Store::open(crate::config::config_dir()).0.try_update(f)
    } else {
        super::app::try_update_store(f)
    }
}

/// Make `id` the active connection; restart the viewer onto it if the target changed.
/// Errors are shown to the user.
pub fn switch_to(hwnd: HWND, id: &str) {
    let mut res = Ok(false);
    update_store(|c| res = logic::activate(c, id).map(|changed| changed || !is_running(c, id)));
    match res {
        Ok(true) => restart(hwnd),
        // Already running this target: connect if it is waiting (opened without connecting).
        Ok(false) => super::app::connect_now(),
        Err(e) => error_box(Some(hwnd), &e),
    }
}

/// Whether this viewer is running with the computer of `key` (a pin's name), at any address.
fn runs_with(c: &crate::config::Config, key: &str) -> bool {
    app_side().is_none() && {
        let running = super::app::running_pin_target();
        running == key || c.places(key).contains(&running)
    }
}

/// Whether this viewer is running with connection `id`'s target. It may not be even when `id` is
/// the active connection: a host or `--listen` on the command line overrides it for this run.
fn is_running(c: &crate::config::Config, id: &str) -> bool {
    logic::get(c, id).is_some_and(|s| s.pin_key(c.listen_port) == super::app::running_pin_target())
}

/// Start a fresh viewer on the active connection (a session window of its own) and close this
/// one. Without an active connection, open the Glide app instead.
pub(super) fn restart(hwnd: HWND) {
    let args: Vec<String> = match snapshot().active_connection {
        Some(id) => vec![crate::app_args::SESSION_FLAG.into(), id],
        None => Vec::new(),
    };
    match super::setup::spawn_args(&super::setup::current_exe(), &args) {
        Ok(()) => super::app::end_session(),
        Err(e) => error_box(Some(hwnd), &e),
    }
}

fn error_box(owner: Option<HWND>, text: &str) {
    super::prompt::say(owner, super::prompt::Mark::Attention, "That didn’t work", text);
}

/// Show the computers window (modal to `hwnd`). Returns after it closes; any switch it made has
/// already restarted the viewer.
pub fn manage(hwnd: HWND) {
    let page = Connections {
        view: RefCell::new(Computers::new(Facts { app: app_side().is_some(), ..Default::default() })),
        actions: RefCell::new(Vec::new()),
        restart: Cell::new(false),
        connect: RefCell::new(None),
        connect_org: RefCell::new(None),
        ts_status: RefCell::new(None),
        look: RefCell::new(None),
    };
    let app = app_side().is_some();
    let spec = Spec { title: if app { "Glide" } else { "Glide — Computers" }, size: (980.0, 680.0), min: (560.0, 440.0), owner: Some(hwnd), main: app, prompt: None, menu: None };
    if let Err(e) = ui_window::run(&spec, &page) {
        crate::viewer_log!("computers window unavailable: {e}");
        return;
    }
    if let Some((host, view_only)) = page.connect_org.take() {
        // A managed session (Glide Cloud): runs in this viewer, no restart. A pending restart
        // (edited saved connections) waits until the session thread is back to LAN mode.
        super::managed::start(host, view_only);
        return;
    }
    match (page.connect.take(), page.restart.get()) {
        (Some(id), false) => switch_to(hwnd, &id),
        (Some(id), true) => {
            // Something else already needs a restart: activate, then restart either way.
            let mut res = Ok(false);
            update_store(|c| res = logic::activate(c, &id));
            if let Err(e) = res {
                error_box(Some(hwnd), &e);
            }
            restart(hwnd);
        }
        (None, true) => restart(hwnd),
        (None, false) => {}
    }
}

struct Connections {
    view: RefCell<Computers>,
    /// What was chosen in the last frame.
    actions: RefCell<Vec<Action>>,
    /// The active connection's target changed: restart the viewer after the window closes.
    restart: Cell<bool>,
    /// Connect was chosen: switch to this id after the window closes.
    connect: RefCell<Option<String>>,
    /// Connect to an organization host (managed mode) after the window closes; true = view only.
    connect_org: RefCell<Option<(crate::cloud::api::HostEntry, bool)>>,
    /// Latest Tailscale status (discovered in the background).
    ts_status: RefCell<Option<crate::tailscale::Status>>,
    /// Looks for computers nearby while one is being added. None inside: this PC can't.
    look: RefCell<Option<Option<crate::nearby::Look>>>,
}

/// An organization host's row (managed mode).
fn is_org(r: &Row) -> bool {
    r.id.starts_with(crate::cloud::viewer::ROW_PREFIX)
}

/// A discovered Tailscale peer's row.
fn is_ts(r: &Row) -> bool {
    r.id.starts_with(crate::tailscale::TS_ROW_PREFIX)
}

/// Fetch the organization's hosts in the background, then refresh the list.
fn refresh_org_hosts(h: HWND) {
    let Some(a) = super::managed::agent().cloned() else { return };
    if a.signed_in().is_none() {
        return;
    }
    let hh = h.0 as isize;
    std::thread::spawn(move || {
        if let Err(e) = a.refresh_hosts() {
            crate::viewer_log!("organization hosts: {e}");
        }
        post(hh, WM_ORG);
    });
}

fn snapshot() -> crate::config::Config {
    if app_side().is_some() {
        // Sessions change it too (pairings, last used): read it each time.
        crate::config::Store::open(crate::config::config_dir()).0.config
    } else {
        super::app::store_snapshot().config
    }
}

/// The app: open (or bring forward) the session window for saved connection `id`.
fn open_session(id: &str) {
    if let Some(side) = app_side() {
        (side.connect)(id);
    }
}

impl Page for Connections {
    fn draw(&self, ui: &mut egui::Ui) -> bool {
        let mut view = self.view.borrow_mut();
        if let Some(side) = app_side().filter(|_| !view.facts.opening.is_empty()) {
            view.facts.opening = (side.opening)();
        }
        let chosen = view.ui(ui);
        let look = view.adding() != self.look.borrow().is_some();
        drop(view);
        let mut actions = self.actions.borrow_mut();
        actions.extend(chosen);
        look || !actions.is_empty()
    }

    fn act(&self, h: HWND) {
        for a in self.actions.take() {
            self.do_action(h, a);
        }
        self.look_nearby(h);
    }

    fn opened(&self, h: HWND) {
        if app_side().is_some() {
            APP_WINDOW.store(h.0 as isize, std::sync::atomic::Ordering::SeqCst);
            update_sharing(&super::glide_app::view());
            self.message(h, WM_SHARING);
        }
        self.refresh(None);
        refresh_org_hosts(h);
        self.refresh_tailscale(h);
        if crate::util::test_hook("GLIDE_CONNS_DUMP").is_some() {
            let hh = h.0 as isize;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                post(hh, WM_DUMP);
            });
        }
    }

    fn closed(&self, h: HWND) {
        self.look.take();
        let _ = APP_WINDOW.compare_exchange(h.0 as isize, 0, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst);
    }

    fn message(&self, h: HWND, msg: u32) {
        match msg {
            WM_ORG => self.refresh(None),
            WM_TS => {
                let Some(st) = super::uimsg::take::<Option<crate::tailscale::Status>>(h, WM_TS) else { return };
                self.ts_status.replace(st);
                self.view.borrow_mut().facts.refreshing = false;
                self.refresh(None);
            }
            WM_TESTED => {
                let Some((turn, r)) = super::uimsg::take::<(u64, Result<String, String>)>(h, WM_TESTED) else { return };
                self.view.borrow_mut().tested(turn, r);
            }
            WM_SHARING => {
                let (text, tone) = *SHARING.lock().unwrap_or_else(|e| e.into_inner());
                self.view.borrow_mut().facts.sharing = (text.into(), tone);
            }
            WM_NEARBY => {
                let Some(list) = super::uimsg::take::<crate::nearby::List>(h, WM_NEARBY) else { return };
                let c = snapshot();
                let mut v = self.view.borrow_mut();
                if v.facts.nearby.is_some() {
                    v.facts.nearby = Some(list.0.into_iter().map(|found| Near { saved: found.saved(&c).map(Into::into), found }).collect());
                }
            }
            WM_DUMP => {
                if let Some(p) = crate::util::test_hook("GLIDE_CONNS_DUMP") {
                    match super::prompt::dump_window(h, &p) {
                        Ok((w, hh)) => crate::viewer_log!("connections: dumped {w}x{hh} window to {p}"),
                        Err(e) => crate::viewer_log!("connections: dump failed: {e}"),
                    }
                    ui_window::close(h);
                }
            }
            _ => {}
        }
    }
}

impl Connections {
    fn do_action(&self, h: HWND, a: Action) {
        match a {
            Action::Filter => self.refresh(None),
            Action::Refresh => {
                self.refresh(None);
                refresh_org_hosts(h);
                self.refresh_tailscale(h);
            }
            Action::Connect { id, view_only } => self.connect(h, &id, view_only),
            Action::Favorite { id, on } => {
                if let Err(e) = try_update_store(|c| logic::set_favorite(c, &id, on)) {
                    self.tell("Favorite not saved", format!("Glide couldn’t save this change. It applies only until you quit.\n\n{e}"));
                }
                self.refresh(Some(id));
            }
            Action::Edit(id) => match logic::get(&snapshot(), &id) {
                Some(s) => self.view.borrow_mut().edit(Some(id), Draft::from_saved(s)),
                None => self.refresh(None),
            },
            Action::Duplicate(id) => {
                let mut new = None;
                update_store(|c| new = logic::duplicate(c, &id));
                self.show(new.unwrap_or(id));
            }
            Action::AskCombine(id) => {
                let Some((r, twin)) = self.row(&id).and_then(|r| r.twin.clone().map(|t| (r, t))) else { return };
                let text = format!("They are the same computer. “{twin}” stays in the list, and Glide still finds the computer at {} too.", r.address);
                self.view.borrow_mut().ask(format!("Combine “{}” with “{twin}”?", r.name), text, "Combine", Action::Combine(id));
            }
            Action::Combine(id) => {
                let (was_active, mut stays) = (self.row(&id).is_some_and(|r| r.active), None);
                update_store(|c| stays = c.combine(&id));
                if was_active && stays.is_some() {
                    self.note_restart();
                }
                self.refresh(stays.or(Some(id)));
            }
            Action::AskRemove(id) => self.ask_remove(id),
            Action::Remove(id) => self.remove(&id),
            Action::AskUnpair(id) => self.ask_unpair(id),
            Action::Unpair(id) => self.unpair(id),
            Action::Test { address, turn } => self.test(h, &address, turn),
            Action::Save { editing, draft } => {
                self.save(editing, &draft);
            }
            Action::AddAndConnect(draft) => {
                if let Some(id) = self.save(None, &draft) {
                    self.connect(h, &id, false);
                }
            }
            Action::Wake(id) => self.wake(&id),
            Action::Cancel(id) => {
                if let Some(side) = app_side() {
                    (side.cancel)(&id);
                }
                self.refresh(Some(id));
            }
            Action::Settings => super::settings::show(h),
            Action::ThisComputer => {
                if let Some(side) = app_side() {
                    (side.this_computer)(h);
                }
            }
            Action::Organization => self.organization(h),
            Action::Update(crate::update::shown::Do::Whatsnew) => super::settings::show(h),
            Action::Update(what) => super::update::choose(what),
            Action::Close => ui_window::close(h),
        }
    }

    /// Asks the network for computers that wait to be paired, only while the form for a new one is open.
    fn look_nearby(&self, h: HWND) {
        let adding = self.view.borrow().adding();
        if adding == self.look.borrow().is_some() {
            return;
        }
        let look = (adding && super::managed::lan_allowed()).then(|| {
            let hh = h.0 as isize;
            crate::nearby::look(move |list| {
                super::uimsg::post(hh, WM_NEARBY, list);
            })
                .inspect_err(|e| crate::viewer_log!("computers nearby: can't look ({e})"))
                .ok()
        });
        let look = look.flatten();
        self.view.borrow_mut().facts.nearby = look.is_some().then(Vec::new);
        self.look.replace(adding.then_some(look));
    }

    fn wake(&self, id: &str) {
        let c = snapshot();
        let Some(s) = logic::get(&c, id) else { return };
        let (title, text) = crate::viewer::power::wake_now(&s.name, crate::viewer::power::saved_cards(&c, &s.pin_key(c.listen_port)));
        self.tell(&title, text);
    }

    fn tell(&self, title: &str, text: String) {
        self.view.borrow_mut().tell(title, text);
    }

    /// The restart a session needs after a change to its target (never in the app: sessions there
    /// resolve their computer when they start).
    fn note_restart(&self) {
        if app_side().is_none() {
            self.restart.set(true);
        }
    }

    /// Rebuild the list from the live config and the search text. Selects `prefer` if it is shown.
    fn refresh(&self, prefer: Option<String>) {
        let c = snapshot();
        let mut v = self.view.borrow_mut();
        let now = SystemTime::now();
        let ts = self.ts_status.borrow();
        let lan = super::managed::lan_allowed();
        let mut rows = crate::tailscale::picker_rows(&c, ts.as_ref().filter(|_| lan), &v.search, v.favorites, now);
        let agent = super::managed::agent();
        let signed_in = agent.is_some_and(|a| a.signed_in().is_some());
        v.facts.in_use = None;
        match app_side() {
            Some(side) => {
                let open = (side.open)();
                v.facts.opening = (side.opening)();
                for r in rows.iter_mut().filter(|r| !is_ts(r)) {
                    r.active = open.contains(&r.id);
                }
                v.facts.organization = side.org.is_some().then(|| "Organization".into());
            }
            None => {
                // Connecting to the one this viewer already uses does nothing, unless it is paused.
                v.facts.in_use = rows.iter().find(|r| r.active && is_running(&c, &r.id)).filter(|_| !super::app::is_paused()).map(|r| r.id.clone());
                v.facts.organization = agent.map(|_| if signed_in { "Sign out" } else { "Sign in" }.into());
            }
        }
        if let Some(a) = agent.filter(|_| signed_in && !v.favorites) {
            rows.extend(crate::cloud::viewer::host_rows(&a.hosts(), &a.org_name(), &v.search, now));
        }
        v.facts.signed_in = signed_in;
        v.facts.organization_note = super::managed::status_line();
        v.facts.pairing_allowed = super::managed::local_pairing_allowed();
        v.facts.note = self.restart.get().then(|| RESTART_NOTE.into());
        if crate::identity_proof::ENABLED {
            v.facts.identity_path = crate::config::config_dir().map(|d| d.join(crate::config::CONFIG_FILE));
        }
        v.facts.groups = logic::groups(&c);
        v.facts.update = app_side().and_then(|_| super::update::banner());
        v.set_rows(rows, prefer);
    }

    /// Show the computer `id` even if the search would hide it.
    fn show(&self, id: String) {
        self.refresh(Some(id.clone()));
        if self.view.borrow().row(&id).is_none() {
            self.view.borrow_mut().clear_filters();
            self.refresh(Some(id));
        }
    }

    /// Look for computers on Tailscale in the background.
    fn refresh_tailscale(&self, h: HWND) {
        if !super::managed::lan_allowed() || std::mem::replace(&mut self.view.borrow_mut().facts.refreshing, true) {
            return;
        }
        let hh = h.0 as isize;
        std::thread::spawn(move || {
            super::uimsg::post(hh, WM_TS, crate::tailscale::probe().status().cloned());
        });
    }

    fn row(&self, id: &str) -> Option<Row> {
        self.view.borrow().row(id).cloned()
    }

    fn connect(&self, h: HWND, id: &str, view_only: bool) {
        let Some(r) = self.row(id) else { return };
        if is_org(&r) {
            let id = &r.id[crate::cloud::viewer::ROW_PREFIX.len()..];
            let host = super::managed::agent().and_then(|a| a.hosts().into_iter().find(|x| x.id == id));
            if let Some(host) = host.filter(|x| x.online) {
                self.connect_org.replace(Some((host, view_only)));
                ui_window::close(h);
            }
            return;
        }
        if view_only || !r.supported {
            return;
        }
        let mut id = r.id.clone();
        if is_ts(&r) {
            if !super::managed::lan_allowed() {
                return;
            }
            let Some((name, address)) = self.peer(&r) else { return };
            let mut saved: Result<String, String> = Err(String::new());
            update_store(|c| saved = crate::tailscale::find_or_save_peer(c, &name, &address));
            match saved {
                Ok(s) => id = s,
                Err(e) => return self.tell("Can’t connect", e),
            }
        } else if self.view.borrow().facts.in_use.as_ref() == Some(&r.id) {
            return;
        }
        if app_side().is_some() {
            open_session(&id);
            self.refresh(Some(id));
            return;
        }
        self.connect.replace(Some(id));
        ui_window::close(h);
    }

    /// A Tailscale row's name and address.
    fn peer(&self, r: &Row) -> Option<(String, String)> {
        let id = r.id.strip_prefix(crate::tailscale::TS_ROW_PREFIX)?;
        let status = self.ts_status.borrow();
        let st = status.as_ref()?;
        let peer = st.peers.iter().find(|p| p.id == id)?;
        Some((peer.display_name().to_string(), peer.preferred_address(st.magic_dns_enabled)?.to_string()))
    }

    fn ask_remove(&self, id: String) {
        let c = snapshot();
        let (Some(r), Some(s)) = (self.row(&id), logic::get(&c, &id)) else { return self.refresh(None) };
        let shared = c.is_used(&s.pin_key(c.listen_port), Some(&s.id));
        let mut text = vec![match (r.paired, shared) {
            (false, _) => "It is only taken out of this list. The other computer isn’t changed.".to_string(),
            (true, true) => "Its pairing is kept: another entry in the list is the same computer.".into(),
            (true, false) => "Its pairing is forgotten too: if you add this computer again, you pair the two again with a code.".into(),
        }];
        if r.active && app_side().is_none() {
            let next = c.connections.iter().find(|o| o.id != s.id && o.is_supported());
            text.push(match next {
                Some(n) => format!("It is the current connection: when you close this window, Glide switches to “{}”.", n.name),
                None => "It is the current connection: when you close this window, Glide waits for the other computer to connect to this PC.".into(),
            });
        }
        self.view.borrow_mut().ask(format!("Remove “{}”?", s.name), text.join("\n\n"), "Remove", Action::Remove(id));
    }

    fn remove(&self, id: &str) {
        // Keep the selection in place: the next row, else the previous one.
        let neighbour = {
            let v = self.view.borrow();
            v.rows.iter().position(|x| x.id == id).and_then(|i| v.rows.get(i + 1).or(i.checked_sub(1).and_then(|p| v.rows.get(p)))).map(|x| x.id.clone())
        };
        let mut removed = None;
        update_store(|c| removed = logic::remove(c, id));
        if removed.is_some_and(|x| x.was_active) {
            self.note_restart();
        }
        self.refresh(neighbour);
    }

    fn ask_unpair(&self, id: String) {
        let Some(r) = self.row(&id).filter(|r| r.paired && !is_org(r)) else { return };
        let mut text = "This PC forgets its key, for every address it was reached at. The next time Glide connects to it, you pair the two again with a code.".to_string();
        if r.active && app_side().is_none() {
            text.push_str("\n\nIt is the current connection: Glide reconnects when you close this window.");
        }
        self.view.borrow_mut().ask(format!("Unpair “{}”?", r.name), text, "Unpair", Action::Unpair(id));
    }

    fn unpair(&self, id: String) {
        let Some(r) = self.row(&id) else { return };
        let saved = if is_ts(&r) {
            let Some((_, address)) = self.peer(&r) else { return };
            let key = crate::net::parse_addr(&address).to_ascii_lowercase();
            let mut runs = false;
            let saved = try_update_store(|c| {
                runs = runs_with(c, &key);
                runs &= c.forget(&key).is_some();
            });
            if runs {
                self.note_restart();
            }
            saved
        } else {
            let (mut any, mut runs) = (false, false);
            let saved = try_update_store(|c| {
                runs = logic::get(c, &id).is_some_and(|s| runs_with(c, &s.pin_key(c.listen_port)));
                any = logic::unpair(c, &id);
            });
            if any && (r.active || runs) {
                // The running session holds the old pin; a fresh viewer pairs cleanly.
                self.note_restart();
            }
            saved
        };
        if let Err(e) = saved {
            self.tell("Pairing not removed for good", format!("The pairing was forgotten for now, but Glide couldn’t save that, so it comes back the next time Glide starts.\n\n{e}"));
        }
        self.refresh(Some(id));
    }

    /// Try the address in the form.
    fn test(&self, h: HWND, text: &str, turn: u64) {
        let addr = match crate::setup::normalize_address(text) {
            Ok(a) => a,
            Err(e) => return self.view.borrow_mut().tested(turn, Err(e)),
        };
        let hh = h.0 as isize;
        std::thread::spawn(move || {
            let r = match crate::setup::test_reachable(&addr, Duration::from_secs(3)) {
                Ok(sa) => Ok(format!("The computer answers on port {}.", sa.port())),
                Err(e) => Err(format!("{e}. It can still connect to this PC if you let it.")),
            };
            super::uimsg::post(hh, WM_TESTED, (turn, r));
        });
    }

    fn save(&self, editing: Option<String>, draft: &Draft) -> Option<String> {
        let mut res = logic::validate(&snapshot(), draft, editing.as_deref()).map(|_| (String::new(), false));
        if res.is_ok() {
            let saved = super::app::update_store_or_undo(|c| {
                res = match &editing {
                    Some(id) => logic::update(c, id, draft).map(|changed| (id.clone(), changed)),
                    None => {
                        // The first connection becomes the active one, which may change the target.
                        let before = (c.host.clone(), c.accept_incoming);
                        logic::add(c, draft).map(|id| (id, before != (c.host.clone(), c.accept_incoming)))
                    }
                }
            });
            if let Err(e) = saved {
                self.view.borrow_mut().refused(logic::Field::Address, format!("Glide couldn’t save this: {e}"));
                return None;
            }
        }
        match res {
            Ok((id, changed)) => {
                if changed {
                    self.note_restart();
                }
                self.view.borrow_mut().saved();
                self.show(id.clone());
                Some(id)
            }
            Err((field, why)) => {
                self.view.borrow_mut().refused(field, why);
                None
            }
        }
    }

    /// The app: its organization window. A session's own: sign in or out.
    fn organization(&self, h: HWND) {
        if let Some(side) = app_side() {
            if let Some(org) = &side.org {
                org();
            }
            return;
        }
        match super::managed::agent().map(|a| a.signed_in().is_some()) {
            Some(true) => super::managed::sign_out(h),
            Some(false) => super::managed::sign_in(h),
            None => {}
        }
        // Sign-out runs in the background: refresh now and once it is through.
        self.refresh(None);
        refresh_org_hosts(h);
        let hh = h.0 as isize;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            post(hh, WM_ORG);
        });
    }
}

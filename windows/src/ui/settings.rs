//! Settings, with This computer: what Glide does, one place at the left for each part of it. A
//! change counts at once; there is nothing to confirm. It draws what it is given and says what the
//! user chose ([`Action`]); the window around it (`win::settings_window` on Windows) does it.

use super::computers::Tone;
use super::icons::{self, Icon};
use super::theme::{Palette, Type, H_CONTROL, R_CARD};
use super::widgets::{self as w, Ask, Button, Field as TextField, Kind};
use super::System;
use crate::bitrate::BitratePreset;
use crate::hotkeys::{self, Action as Hotkey};
use crate::settings::{mode_help, ADDON_HELP, mode_label, stream_resolution_help, Draft, Field, PairedRow, MODES};
use crate::update::shown::{Card as UpdateCard, Do, DAILY, FROM_VIEWERS};
use crate::view_size::StreamResolution;
use egui::accesskit::Role;
use egui::{pos2, vec2, Align2, Color32, Context, Id, Key, Modifiers, Rect, ScrollArea, Sense, Stroke, StrokeKind, Ui, WidgetInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    ThisComputer,
    General,
    Picture,
    Input,
    Sharing,
    Advanced,
}

impl Place {
    fn nav_id(self) -> Id {
        id("place").with(self.title())
    }

    fn title(self) -> &'static str {
        match self {
            Place::ThisComputer => "This computer",
            Place::General => "General",
            Place::Picture => "Picture and sound",
            Place::Input => "Keyboard and mouse",
            Place::Sharing => "Clipboard and files",
            Place::Advanced => "Advanced",
        }
    }
    fn icon(self) -> Icon {
        match self {
            Place::ThisComputer => icons::THIS_COMPUTER,
            Place::General => icons::SETTINGS,
            Place::Picture => icons::DESKTOP,
            Place::Input => icons::KEYBOARD,
            Place::Sharing => icons::COPY,
            Place::Advanced => icons::ADVANCED,
        }
    }
    /// Where the field with a mistake is.
    pub fn of(f: Field) -> Place {
        match f {
            Field::DownloadDir => Place::Sharing,
            Field::MaxSize | Field::MaxFiles | Field::ListenPort | Field::AllowedPeers => Place::Advanced,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// `Settings::draft` changed: save it, then [`Settings::saved`] or [`Settings::refused`].
    Save,
    /// Choose the folder for received files.
    Browse,
    OpenConfig,
    /// Glide's license and those of what it contains.
    Licenses,
    CopyViewerKey,
    /// Forget a Mac's key (after asking).
    Unpair(String),
    Reset,
    /// Show Microsoft's add-on for HEVC in the Store.
    GetAddon,
    /// Whether this computer can be controlled.
    Allow(bool),
    /// Whether paired computers may look through this one's files.
    ShowFiles(bool),
    /// Disconnect one that does, by its connection's number.
    EndFiles(u64),
    /// Whether other computers may use the power commands here, and hide the screen.
    AllowPower(bool),
    AllowPrivacy(bool),
    /// Let a new computer pair for two minutes, or stop.
    Pairing(bool),
    /// End a paired computer's access (after asking): its key.
    Remove(String),
    CopyAddress,
    CopyKey,
    /// Use this link to a meeting point; answer a mistake with [`Settings::refused_link`].
    Anywhere(String),
    AnywhereOff,
    /// The notice about it was read.
    AnywhereSeen,
    CheckFirewall,
    /// Say what it will do ([`Settings::ask`]), then `RepairNow`.
    RepairFirewall,
    CopyFirewall,
    RepairNow,
    /// Review and move Windows Firewall rules from a previous per-user install (Windows only).
    MoveFirewall,
    /// Open the set-up window for administrator prompts and the lock screen. Windows asks for an administrator.
    AllowSecure,
    /// End that for a computer (after asking): its key.
    RemoveSecure(String),
    /// About updates.
    Update(Do),
    Close,
}

/// A switch that Windows or an organization may own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Managed {
    pub on: bool,
    pub enabled: bool,
    pub note: String,
}

/// A computer that may control this one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paired {
    pub identity: Option<String>,
    pub key: String,
    pub name: String,
    /// The day it was paired.
    pub day: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Firewall {
    pub text: String,
    /// `Idle`: not known (yet).
    pub tone: Tone,
    pub busy: bool,
    pub can_repair: bool,
    /// Glide can look again by itself.
    pub can_check: bool,
    /// What to run in a terminal instead, where Glide can’t change it.
    pub command: Option<String>,
}

pub const NO_LINK: &str = "This isn’t the link of a Glide server. It looks like https://meet.example.org/#KEY.";

/// How paired computers reach each other from anywhere (`crate::away::settings`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Anywhere {
    /// The meeting point's name. None: there is none.
    pub server: Option<String>,
    /// The computer that it came from, when nobody typed it here.
    pub from: Option<String>,
    /// The computer whose server was given up because it was removed.
    pub gone: Option<String>,
    /// Nobody here has seen that yet, whichever it is.
    pub unseen: bool,
    pub status: (String, Tone),
}

impl Anywhere {
    /// `allow`: this computer can be controlled; `agent`: what its host says.
    pub fn of(a: &crate::away::settings::Away, allow: bool, agent: Option<&crate::ipc::AwayStatus>) -> Anywhere {
        let server = a.link().map(|l| l.name());
        let status = match agent {
            _ if server.is_none() => Default::default(),
            _ if !allow => ("Used to reach your other computers. This one can’t be controlled.".into(), Tone::Idle),
            None => ("Connecting to the server…".into(), Tone::Idle),
            Some(s) => (s.text.clone(), if s.ready { Tone::Good } else { Tone::Attention }),
        };
        let gone = a.gone.clone().filter(|_| server.is_none());
        Anywhere { from: a.from.clone().filter(|_| server.is_some()), unseen: a.unseen && server.is_some() || gone.is_some(), gone, server, status }
    }

    /// What nobody here has seen yet: a title, and more.
    pub fn news(&self) -> Option<(&'static str, String)> {
        match (&self.server, &self.from, &self.gone) {
            _ if !self.unseen => None,
            (Some(server), Some(from), _) => Some((
                "This computer can now be reached from anywhere",
                format!("“{from}” gave this computer its server, {server}. Your paired computers can now reach this one over the internet, and nobody else can."),
            )),
            (None, _, Some(from)) => Some((
                "This computer can no longer be reached from anywhere",
                format!("It used the server of “{from}”, which you removed. To be reachable again, paste the link of a server of your own below, under From anywhere."),
            )),
            _ => None,
        }
    }
}

/// A computer that may use the secure screens.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Allowed {
    pub key: String,
    pub name: String,
    /// What it may do.
    pub may: String,
}

/// Administrator prompts and the lock screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Secure {
    pub allowed: Vec<Allowed>,
    /// How it stands, above the note.
    pub head: String,
    /// What it is, or what is wrong.
    pub note: String,
    /// The button's label (empty = "Set up…").
    pub button: String,
    pub can_set_up: bool,
}

/// This computer, as one that can be controlled.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Host {
    pub own_identity: Option<&'static str>,
    pub viewer_identity: Option<&'static str>,
    pub allow: bool,
    /// An organization decides about `allow`.
    pub forced: bool,
    /// In a few words, and more below it.
    pub status: (String, Tone),
    pub detail: String,
    pub address: Option<String>,
    pub key: Option<String>,
    pub paired: Vec<Paired>,
    /// What a computer that controls this one may do besides.
    pub power: bool,
    /// None: not shown (this desktop can't hide its screen).
    pub privacy: Option<bool>,
    /// Why `paired` can't be read: then it is empty, and that means nothing.
    pub unreadable: Option<String>,
    /// Seconds a new computer can still pair.
    pub pairing_left: Option<u64>,
    pub can_pair: bool,
    /// Why not, or what to do.
    pub pairing_note: String,
    /// None: not shown (an organization manages this computer).
    pub anywhere: Option<Anywhere>,
    /// None: not shown (no release has it yet, or it isn't installed).
    pub secure: Option<Secure>,
    /// Paired computers may look through the files here.
    pub files: bool,
    /// Those that have them open now, without the screen: the connection's number and the name.
    pub files_open: Vec<(u64, String)>,
    /// None: not shown (nothing listens).
    pub firewall: Option<Firewall>,
    /// Pending Windows Firewall rule move from a previous per-user install (Windows only).
    pub firewall_move: Option<String>,
    /// Paired computers may update Glide here. None: Glide doesn't update itself.
    pub updates: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub viewer_problem: Option<&'static str>,
    pub system: System,
    /// In the window of the computers instead of one of its own: a way back to them.
    pub back: bool,
    /// This computer decodes only pictures of one size in time, so there is none to choose.
    pub one_size: bool,
    /// In the Glide app: this computer's part is here too.
    pub host: Option<Host>,
    pub signin: Managed,
    /// This PC decodes HEVC 4:4:4.
    pub has444: bool,
    /// Its graphics card decodes HEVC, but Windows lacks the add-on for it.
    pub addon_missing: bool,
    /// The connection in use has an address (else this PC only waits).
    pub has_host: bool,
    /// USB sharing is turned off by an organization.
    pub usb_disabled: bool,
    pub default_dir: String,
    pub config_path: String,
    /// This viewer's key, as Macs show it.
    pub fingerprint: String,
    pub paired_macs: Vec<PairedRow>,
    /// The keys of `paired_macs` this viewer is using now.
    pub in_use: Vec<String>,
    /// Good to know under the sound switch.
    pub audio_note: String,
    /// The app: updates.
    pub updates: Option<UpdateCard>,
}

pub struct Settings {
    pub facts: Facts,
    pub draft: Draft,
    place: Place,
    shortcuts_open: bool,
    shortcut_filter: String,
    error: Option<(Field, String)>,
    /// What just happened, at the bottom, until `ui`'s time.
    toast: Option<(String, bool, f64)>,
    fresh_toast: bool,
    ask: Option<Ask<Action>>,
    /// What "Copied" stands on for a moment.
    copied: Option<(Action, f64)>,
    /// The text fields as they were saved, to see what was typed.
    typed: Draft,
    /// What `Action::Save` was said for, until the answer.
    sent: Option<Draft>,
    /// The meeting point's link while it is typed, what is wrong with it, and what was last sent on.
    link: (String, Option<String>, String),
}

const SIDE: f32 = 224.0;

fn id(s: &'static str) -> Id {
    Id::NULL.with(("settings", s))
}

/// Whether the last of these keys is this letter.
fn ends_with_key(keys: &str, letter: &str) -> bool {
    keys.rsplit('+').next().is_some_and(|key| key.eq_ignore_ascii_case(letter))
}

/// `a_key`: the query is the key of one of the shortcuts.
fn matches_shortcut(query: &str, a_key: bool, keys: &str, spoken: &str, action: Hotkey, about: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    // Some menu commands have different names in the reference.
    let names = match action {
        Hotkey::ToggleFullscreen => "fullscreen",
        Hotkey::ToggleKeyboardCapture => "release capture",
        Hotkey::ToggleMute => "audio",
        Hotkey::ToggleHud => "stats overlay hud",
        Hotkey::CycleMode => "stream mode",
        Hotkey::RequestKeyframe => "keyframe",
        Hotkey::ToggleRelativeMouse => "relative mouse",
        _ => "",
    };
    let text = format!("{keys} {spoken} {about} {names}").to_ascii_lowercase();
    let chord = query.contains('+') || ["ctrl ", "alt ", "shift "].iter().any(|k| query.starts_with(k));
    query.split(['+', ' ']).all(|word| {
        // A single letter means the key, even if it also occurs in "Ctrl" or "Shift". If there is no such key,
        // it's the start of a word.
        if (a_key || chord) && matches!(word.as_bytes(), [b'a'..=b'z']) {
            ends_with_key(keys, word)
        } else {
            text.contains(word)
        }
    })
}

impl Settings {
    pub fn new(facts: Facts, draft: Draft, place: Place) -> Settings {
        Settings { facts, typed: draft.clone(), draft, place, shortcuts_open: false, shortcut_filter: String::new(), error: None, toast: None, fresh_toast: false, ask: None, copied: None, sent: None, link: Default::default() }
    }

    pub fn places(&self) -> Vec<Place> {
        let all = [Place::ThisComputer, Place::General, Place::Picture, Place::Input, Place::Sharing, Place::Advanced];
        all.into_iter().filter(|p| *p != Place::ThisComputer || self.facts.host.is_some()).collect()
    }

    pub fn go(&mut self, place: Place) {
        self.place = place;
    }

    /// Something else saved these: the menu of a session, or another program.
    pub fn renew(&mut self, draft: Draft) {
        (self.typed, self.draft, self.sent) = (draft.clone(), draft, None);
    }

    /// `draft` is saved. `note`: when that isn't all there is to say.
    pub fn saved(&mut self, draft: Draft, note: Option<String>) {
        self.sent = None;
        self.typed = draft.clone();
        self.draft = draft;
        self.error = None;
        if let Some(n) = note {
            self.say(n, false);
        }
    }

    /// Nothing was saved, because of this field.
    pub fn refused(&mut self, field: Field, why: String) {
        self.sent = None;
        self.error = Some((field, why));
        self.place = Place::of(field);
    }

    /// The typed link is in use, or there is none any more.
    pub fn link_taken(&mut self) {
        self.link = Default::default();
    }

    /// It isn't a link to a meeting point.
    pub fn refused_link(&mut self, why: String) {
        self.link.1 = Some(why);
    }

    /// Nothing was saved: show what holds.
    pub fn failed(&mut self, draft: Draft, why: String) {
        self.sent = None;
        self.typed = draft.clone();
        self.draft = draft;
        self.say(why, true);
    }

    pub fn say(&mut self, text: String, problem: bool) {
        self.toast = Some((text, problem, 0.0));
        self.fresh_toast = true;
    }

    pub fn ask(&mut self, title: String, text: String, button: &str, then: Action) {
        self.ask = Some(Ask { title, text, button: button.into(), danger: false, then: Some(then) });
    }

    pub fn set_signin(&mut self, m: Managed) {
        (self.draft.values.autostart, self.typed.values.autostart) = (m.on, m.on);
        self.facts.signin = m;
    }

    pub fn copied(&mut self, what: Action) {
        self.copied = Some((what, 0.0));
    }

    pub fn ui(&mut self, ui: &mut Ui) -> Vec<Action> {
        let mut out = Vec::new();
        let ctx = ui.ctx().clone();
        let c = Palette::of(&ctx);
        let win = ctx.content_rect();
        ui.painter().rect_filled(win, 0.0, c.bg);
        let before = self.place;
        let mut enter_page = false;
        if let Some(mut a) = self.ask.take() {
            let (done, chosen) = a.show(&ctx, id("ask"));
            out.extend(chosen);
            if !done {
                self.ask = Some(a);
            }
        } else if !w::field_menu_open(&ctx) {
            enter_page = self.keys(&ctx, &mut out);
        }
        let side = if win.width() >= 660.0 { SIDE } else { 64.0 };
        self.sidebar(ui, Rect::from_min_size(win.min, vec2(side, win.height())), &mut out);
        if before != self.place && self.typing() {
            out.push(Action::Save);
        }
        if enter_page {
            // Start Tab traversal after the sidebar so disabled and absent controls are skipped.
            ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::Next));
        }
        let area = Rect::from_min_max(pos2(win.left() + side, win.top()), win.max);
        self.page(ui, area, &mut out);
        self.show_toast(ui, area);
        if out.contains(&Action::Save) {
            out.retain(|a| *a != Action::Save);
            if self.sent.as_ref() != Some(&self.draft) {
                self.sent = Some(self.draft.clone());
                out.push(Action::Save);
            }
        }
        out
    }

    /// Returns true when focus should go to the first control on the page.
    fn keys(&mut self, ctx: &Context, out: &mut Vec<Action>) -> bool {
        let hit = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        // consume_key alone would also match the session's Ctrl+Alt+Shift+F.
        let exact = |m, k| ctx.input(|i| i.events.iter().any(|e| {
            matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. } if *key == k && modifiers.matches_exact(m))
        })) && hit(m, k);
        let places = self.places();
        if exact(Modifiers::NONE, Key::F6) || exact(Modifiers::SHIFT, Key::F6) {
            let in_sidebar = |&f: &Id| (self.facts.back && f == id("back")) || places.iter().any(|p| f == p.nav_id());
            return ctx.memory_mut(|m| {
                if let Some(f) = m.focused().filter(in_sidebar) {
                    m.surrender_focus(f);
                    return true;
                }
                m.request_focus(self.place.nav_id());
                false
            });
        }
        let search = id("shortcuts").with("search");
        if self.place == Place::Input && exact(Modifiers::CTRL, Key::F) {
            self.shortcuts_open = true;
            ctx.memory_mut(|m| m.request_focus(search));
            w::select_all(ctx, search, &self.shortcut_filter);
            // Paged down from the field, it still has the focus: bring it back into view all the same.
            ctx.data_mut(|d| d.remove::<Option<Id>>(id("at")));
        }
        if hit(Modifiers::NONE, Key::Escape) {
            if self.place == Place::Input && self.shortcuts_open
                && (!self.shortcut_filter.is_empty() || ctx.memory(|m| m.has_focus(search) || m.had_focus_last_frame(search)))
            {
                self.shortcut_filter.clear();
                ctx.memory_mut(|m| m.request_focus(id("shortcuts")));
                return false;
            }
            // Out of a field first, which puts back what it held.
            if self.typing() || self.error.is_some() {
                self.draft = self.typed.clone();
                (self.error, self.sent) = (None, None);
                ctx.memory_mut(|m| {
                    if let Some(f) = m.focused() {
                        m.surrender_focus(f);
                    }
                });
            } else {
                out.push(Action::Close);
            }
        }
        let at = places.iter().position(|p| *p == self.place).unwrap_or(0);
        // With Shift first: without it, Shift is allowed too.
        if hit(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab) || hit(Modifiers::CTRL, Key::PageUp) {
            self.place = places[(at + places.len() - 1) % places.len()];
        } else if hit(Modifiers::CTRL, Key::Tab) || hit(Modifiers::CTRL, Key::PageDown) {
            self.place = places[(at + 1) % places.len()];
        } else {
            return false;
        }
        ctx.memory_mut(|m| m.request_focus(self.place.nav_id()));
        false
    }

    /// Something typed isn't saved yet.
    pub fn typing(&self) -> bool {
        let t = |d: &Draft| (d.download_dir.clone(), d.max_size_gb.clone(), d.max_files.clone(), d.listen_port.clone(), d.allowed_peers.clone());
        t(&self.draft) != t(&self.typed)
    }

    fn sidebar(&mut self, ui: &mut Ui, r: Rect, out: &mut Vec<Action>) {
        w::sidebar(ui, r);
        let wide = r.width() > 100.0;
        let mut y = r.top() + 60.0;
        if wide {
            w::text(ui.painter(), pos2(r.left() + 22.0, r.top() + w::TITLE), Align2::LEFT_CENTER, "Settings", Type::Wordmark, Palette::of(ui.ctx()).text);
            y = r.top() + 94.0;
        }
        if self.facts.back {
            let at = Rect::from_min_size(pos2(r.left() + 12.0, y), vec2(r.width() - 24.0, w::NAV));
            let resp = w::nav(ui, id("back"), at, "Computers", icons::CHEVRON_LEFT, false);
            if !wide {
                w::tooltip(ui, &resp, "Computers");
            }
            if resp.clicked() {
                out.push(Action::Close);
            }
            y += 50.0;
        }
        for p in self.places() {
            let at = Rect::from_min_size(pos2(r.left() + 12.0, y), vec2(r.width() - 24.0, w::NAV));
            let resp = w::nav(ui, p.nav_id(), at, p.title(), p.icon(), p == self.place);
            if !wide {
                w::tooltip(ui, &resp, p.title());
            }
            if resp.clicked() {
                self.place = p;
            }
            y += 42.0;
        }
    }

    fn page(&mut self, ui: &mut Ui, area: Rect, out: &mut Vec<Action>) {
        let pad = if area.width() < 520.0 { 20.0 } else { 32.0 };
        let width = (area.width() - 2.0 * pad).min(720.0);
        let left = area.left() + ((area.width() - width) / 2.0).max(pad).round();
        let place = self.place;
        w::heading(ui, id("title").with(place.title()), pos2(left, area.top() + w::TITLE), Align2::LEFT_CENTER, place.title(), Type::Title);
        let view = Rect::from_min_max(pos2(area.left(), area.top() + 84.0), area.max);
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt(place.title()).max_rect(view));
        child.shrink_clip_rect(view);
        ScrollArea::vertical().id_salt("page").auto_shrink(false).show(&mut child, |ui| {
            let top = ui.cursor().min.y;
            let mut p = Page { ui, x: left, y: top + 2.0, width };
            match place {
                Place::ThisComputer => self.this_computer(&mut p, out),
                Place::General => self.general(&mut p, out),
                Place::Picture => self.picture(&mut p, out),
                Place::Input => self.input(&mut p, out),
                Place::Sharing => self.sharing(&mut p, out),
                Place::Advanced => self.advanced(&mut p, out),
            }
            let used = Rect::from_min_max(pos2(left, top), pos2(left + width, p.y + 24.0));
            ui.allocate_rect(used, Sense::hover());
            // What the keyboard moves to comes into view.
            let ctx = ui.ctx().clone();
            let now = ctx.memory(|m| m.focused());
            if now != ctx.data(|d| d.get_temp::<Option<Id>>(id("at"))).flatten() {
                if let Some(r) = now.filter(|_| super::surface::keyboard_used(&ctx)).and_then(|f| ctx.read_response(f)).filter(|r| r.rect.left() >= left) {
                    ui.scroll_to_rect(r.rect.expand(24.0), None);
                }
                ctx.data_mut(|d| d.insert_temp(id("at"), now));
            }
        });
    }

    // -----------------------------------------------------------------------------------------
    // Places

    fn this_computer(&mut self, p: &mut Page, out: &mut Vec<Action>) {
        let Some(h) = self.facts.host.clone() else { return };
        let c = p.colors();
        let pc = self.facts.system.computer();
        // One blue button: what to do first here.
        let news = h.anywhere.as_ref().and_then(Anywhere::news).is_some();
        let repair = !news && self.facts.system != System::Linux && h.firewall.as_ref().is_some_and(|f| f.can_repair);
        // Another computer turned something on here: said until somebody has read it.
        if let Some((title, text)) = h.anywhere.as_ref().and_then(Anywhere::news) {
            let can_turn_off = h.anywhere.as_ref().is_some_and(|a| a.server.is_some());
            let mut card = Card::new(p);
            card.row(80.0, |ui, r| {
                icons::INFO.draw(ui.painter(), pos2(r.left() + 10.0, r.top() + 11.0), 19.0, tone(&c, Tone::Attention));
                let (x, width) = (r.left() + 32.0, r.width() - 32.0);
                w::text_in(ui.painter(), pos2(x, r.top() + 11.0), Align2::LEFT_CENTER, title, Type::Strong, c.text, width);
                let y = r.top() + 24.0 + w::paragraph(ui, id("anywhere-new"), pos2(x, r.top() + 24.0), &text, Type::Body, c.muted, width) + 12.0;
                let ok = Button::new("OK", Kind::Primary);
                let ok_at = Rect::from_min_size(pos2(x, y), vec2(ok.width(ui.painter()).max(88.0), 34.0));
                if ok.show(ui, id("anywhere-seen"), ok_at).clicked() {
                    out.push(Action::AnywhereSeen);
                }
                let off = Button::new("Turn off", Kind::Secondary);
                let off_at = Rect::from_min_size(pos2(ok_at.right() + 10.0, y), vec2(off.width(ui.painter()).max(88.0), 34.0));
                if can_turn_off && off.show(ui, id("anywhere-no"), off_at).clicked() {
                    out.push(Action::AnywhereOff);
                }
                y + 34.0 - r.top()
            });
            card.end();
        }
        // Whether it can be controlled, and what others type to reach it.
        let mut card = Card::new(p);
        let mut on = h.allow;
        if card.switch("allow", "Allow this computer to be controlled", if h.forced { "Your organization decides this." } else { "Only computers you pair can connect, and only you can pair them." }, &mut on, !h.forced) {
            out.push(Action::Allow(on));
        }
        card.line();
        card.row(46.0, |ui, r| {
            let ink = tone(&c, h.status.1);
            if h.status.1 != Tone::Idle && !c.contrast {
                icons::dot(ui.painter(), pos2(r.left() + 5.0, r.top() + 14.0), 7.0, ink.gamma_multiply(0.20));
            }
            icons::dot(ui.painter(), pos2(r.left() + 5.0, r.top() + 14.0), 4.0, ink);
            let spoken = w::text_in(ui.painter(), pos2(r.left() + 20.0, r.top() + 14.0), Align2::LEFT_CENTER, &h.status.0, Type::Strong, c.text, r.width() - 20.0);
            ui.interact(spoken, id("status"), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, &h.status.0));
            20.0 + 4.0 + w::paragraph(ui, id("detail"), pos2(r.left() + 20.0, r.top() + 25.0), &h.detail, Type::Caption, c.muted, r.width() - 20.0)
        });
        if h.address.is_some() || h.key.is_some() {
            card.line();
        }
        if let Some(a) = &h.address {
            if card.copy("address", "Address", "", a, self.copied.as_ref().is_some_and(|x| x.0 == Action::CopyAddress)) {
                out.push(Action::CopyAddress);
            }
        }
        if let Some(k) = &h.key {
            let about = format!("Other computers see this key when they connect to this {pc}.");
            if card.copy("key", "Key", &about, k, self.copied.as_ref().is_some_and(|x| x.0 == Action::CopyKey)) {
                out.push(Action::CopyKey);
            }
        }
        if let Some(text) = h.own_identity {
            card.row(20.0, |ui, r| 6.0 + w::paragraph(ui, id("own-identity"), r.min + vec2(0.0, 6.0), text, Type::Caption, c.muted, r.width()));
        }
        card.end();

        // Put the first pairing ahead of file sharing. Keep the list of existing devices below it.
        if h.paired.is_empty() {
            self.paired_computers(p, &h, !news && !repair, out);
        }

        if h.allow {
            p.title("Files");
            let mut card = Card::new(p);
            let mut on = h.files;
            if card.switch("show-files", "Show files to paired computers", "They can look through the folders on this computer and copy files both ways, even when they aren’t showing its screen.", &mut on, true) {
                out.push(Action::ShowFiles(on));
            }
            for (n, name) in &h.files_open {
                card.line();
                card.row(H_CONTROL, |ui, r| {
                    let b = Button::new("Disconnect", Kind::Secondary);
                    let bw = b.width(ui.painter());
                    let press = b.show(ui, id("end-files").with(n), Rect::from_min_size(pos2(r.right() - bw, r.top()), vec2(bw, H_CONTROL)));
                    w::spoken(ui, press.id, format!("Disconnect {name}"));
                    if press.clicked() {
                        out.push(Action::EndFiles(*n));
                    }
                    let text = format!("{name} is looking at files on this computer");
                    let spoken = w::text_in(ui.painter(), pos2(r.left(), r.center().y), Align2::LEFT_CENTER, &text, Type::Strong, c.text, r.width() - bw - 20.0);
                    ui.interact(spoken, id("files-open").with(n), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, &text));
                    H_CONTROL
                });
            }
            card.end();
        }

        if !h.paired.is_empty() {
            self.paired_computers(p, &h, false, out);
        }

        if let Some(a) = &h.anywhere {
            self.anywhere(p, a, out);
        }

        #[cfg(any(test, feature = "secure-screens"))]
        if let Some(s) = &h.secure {
            p.title("Administrator prompts and lock screen");
            let mut card = Card::new(p);
            for d in &s.allowed {
                card.row(40.0, |ui, r| {
                    let mid = r.top() + 20.0;
                    icons::SHIELD.draw(ui.painter(), pos2(r.left() + 11.0, mid), 21.0, if c.contrast { c.text } else { c.muted });
                    let b = Button::new("Remove", Kind::Secondary);
                    let bw = b.width(ui.painter());
                    let room = r.width() - bw - 48.0;
                    ui.interact(Rect::from_min_size(r.min, vec2(room, 40.0)), id("allowed").with(&d.key), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::ListItem, true, format!("{}: {}", d.name, d.may)));
                    w::text_in(ui.painter(), pos2(r.left() + 36.0, mid - 9.0), Align2::LEFT_CENTER, &d.name, Type::Strong, c.text, room);
                    w::text_in(ui.painter(), pos2(r.left() + 36.0, mid + 10.0), Align2::LEFT_CENTER, &d.may, Type::Caption, c.muted, room);
                    let press = b.show(ui, id("remove-allowed").with(&d.key), Rect::from_min_size(pos2(r.right() - bw, mid - 16.0), vec2(bw, 32.0)));
                    w::spoken(ui, press.id, format!("Remove {}", d.name));
                    if press.clicked() {
                        self.ask = Some(Ask {
                            title: format!("Remove {} here?", d.name),
                            text: "It can’t use this PC’s lock screen or answer its administrator prompts any more. If it is still paired, it can control the rest of this PC as before.".into(),
                            button: "Remove".into(),
                            danger: true,
                            then: Some(Action::RemoveSecure(d.key.clone())),
                        });
                    }
                    40.0
                });
                card.line();
            }
            let label = if s.button.is_empty() { "Set up…" } else { &s.button };
            let spoken = if s.button.is_empty() { "Set up administrator prompts and lock screen" } else { &s.button };
            if card.button("set-up-secure", &s.head, &s.note, label, spoken, s.can_set_up) {
                out.push(Action::AllowSecure);
            }
            card.end();
        }

        p.title("What they may do");
        let mut card = Card::new(p);
        let mut power = h.power;
        if card.switch("power", "Lock, sleep, restart and shut down", "From the menu of the computer that controls this one. It can also wake this one, if this computer’s settings allow it.", &mut power, true) {
            out.push(Action::AllowPower(power));
        }
        if let Some(mut privacy) = h.privacy {
            card.line();
            if card.switch("privacy", "Hide the screen", "This computer’s own screens go black while it is controlled. Esc takes it back at any time, and locks it.", &mut privacy, true) {
                out.push(Action::AllowPrivacy(privacy));
            }
        }
        card.end();

        if let Some(mut on) = h.updates {
            p.title("Updates");
            let mut card = Card::new(p);
            if card.switch("from-viewers", "Let paired computers update Glide here", FROM_VIEWERS, &mut on, true) {
                out.push(Action::Update(Do::FromViewers(on)));
            }
            card.end();
        }

        if h.firewall.is_some() || h.firewall_move.is_some() {
            let linux = self.facts.system == System::Linux;
            p.title(if linux { "Firewall" } else { "Windows Firewall" });
            let mut card = Card::new(p);
            if let Some(note) = &h.firewall_move {
                let busy = h.firewall.as_ref().is_some_and(|f| f.busy);
                if card.button("move-firewall", "Firewall rules from your previous Glide", note, "Move rules…", "Move firewall rules from your previous Glide", !busy) {
                    out.push(Action::MoveFirewall);
                }
                if h.firewall.is_some() {
                    card.line();
                }
            }
            if let Some(f) = &h.firewall {
                card.row(H_CONTROL, |ui, r| {
                    let ink = if f.busy { c.faint } else { tone(&c, f.tone) };
                    let mid = pos2(r.left() + 10.0, r.top() + 18.0);
                    match (f.busy, f.tone) {
                        (true, _) => w::spinner(ui, mid, 7.0, c.muted),
                        (_, Tone::Good) => icons::CHECK.draw(ui.painter(), mid, 19.0, ink),
                        _ => icons::INFO.draw(ui.painter(), mid, 19.0, ink),
                    }
                    let mut x = r.right();
                    if f.can_repair {
                        let b = Button::new(if linux { "Allow Glide…" } else { "Repair" }, if repair { Kind::Primary } else { Kind::Secondary }).icon(icons::SHIELD).enabled(!f.busy);
                        let bw = b.width(ui.painter());
                        if b.show(ui, id("repair"), Rect::from_min_size(pos2(x - bw, r.top()), vec2(bw, H_CONTROL))).clicked() {
                            out.push(Action::RepairFirewall);
                        }
                        w::spoken(ui, id("repair"), if linux { "Allow Glide through the firewall" } else { "Repair Windows Firewall" });
                        x -= bw + 4.0;
                    }
                    if f.can_check {
                        if w::icon_button(ui, id("check-firewall"), Rect::from_min_size(pos2(x - H_CONTROL, r.top()), vec2(H_CONTROL, H_CONTROL)), Some(icons::REFRESH), "Check again", !f.busy, false).clicked() {
                            out.push(Action::CheckFirewall);
                        }
                        w::spoken(ui, id("check-firewall"), "Check the firewall again");
                        x -= H_CONTROL;
                    }
                    if f.command.is_some() {
                        let copied = self.copied.as_ref().is_some_and(|x| x.0 == Action::CopyFirewall);
                        let b = Button::new(if copied { "Copied" } else { "Copy command" }, Kind::Secondary).icon(if copied { icons::CHECK } else { icons::COPY });
                        let bw = b.width(ui.painter());
                        if b.show(ui, id("copy-firewall"), Rect::from_min_size(pos2(x - bw, r.top()), vec2(bw, H_CONTROL))).clicked() {
                            out.push(Action::CopyFirewall);
                        }
                        w::spoken(ui, id("copy-firewall"), if copied { "Copied" } else { "Copy command for the firewall" });
                        x -= bw + 4.0;
                    }
                    let mut used = 8.0 + w::paragraph(ui, id("firewall"), pos2(r.left() + 32.0, r.top() + 8.0), &f.text, Type::Body, c.text, x - 12.0 - r.left() - 32.0);
                    if let Some(command) = &f.command {
                        used = used.max(H_CONTROL) + 8.0;
                        used += w::paragraph(ui, id("firewall-command"), pos2(r.left() + 32.0, r.top() + used), command, Type::Mono, c.muted, r.width() - 32.0);
                    }
                    used + 6.0
                });
            }
            card.end();
        }
    }

    fn paired_computers(&mut self, p: &mut Page, h: &Host, primary: bool, out: &mut Vec<Action>) {
        let c = p.colors();
        let pc = self.facts.system.computer();
        p.title("Paired computers");
        let mut card = Card::new(p);
        for d in &h.paired {
            card.row(40.0, |ui, r| {
                let mid = r.top() + 20.0;
                icons::LAPTOP.draw(ui.painter(), pos2(r.left() + 11.0, mid), 21.0, if c.contrast { c.text } else { c.muted });
                let b = Button::new("Unpair", Kind::Secondary);
                let bw = b.width(ui.painter());
                let room = r.width() - bw - 48.0;
                let day = crate::dates::day(&d.day);
                let spoken = format!("{}, paired {day}, key {}", d.name, d.fingerprint);
                ui.interact(Rect::from_min_size(r.min, vec2(room, 40.0)), id("paired").with(&d.key), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::ListItem, true, &spoken));
                w::text_in(ui.painter(), pos2(r.left() + 36.0, mid - 9.0), Align2::LEFT_CENTER, &d.name, Type::Strong, c.text, room);
                w::text_in(ui.painter(), pos2(r.left() + 36.0, mid + 10.0), Align2::LEFT_CENTER, &format!("Paired {day} · Key {}", d.fingerprint), Type::Caption, c.muted, room);
                let me = id("remove").with(&d.key);
                let press = b.show(ui, me, Rect::from_min_size(pos2(r.right() - bw, mid - 16.0), vec2(bw, 32.0)));
                // Read on its own when the keyboard moves there. Two can have the same name.
                let twice = h.paired.iter().filter(|o| o.name == d.name).count() > 1;
                w::spoken(ui, me, if twice { format!("Unpair {spoken}") } else { format!("Unpair {}", d.name) });
                if press.clicked() {
                    self.ask = Some(Ask {
                        title: format!("Unpair {}?", d.name),
                        text: format!("Paired {day}, key {}.\n\nIt can’t control this {pc} any more until it pairs again. If it is connected now, that ends.", d.fingerprint),
                        button: "Unpair".into(),
                        danger: true,
                        then: Some(Action::Remove(d.key.clone())),
                    });
                }
                if let Some(text) = &d.identity {
                    return 44.0 + w::paragraph(ui, id("identity").with(&d.key), pos2(r.left() + 36.0, r.top() + 44.0), text, Type::Caption, c.muted, r.width() - 36.0);
                }
                40.0
            });
            card.line();
        }
        let open = h.pairing_left.is_some();
        card.row(44.0, |ui, r| {
            let b = Button::new(if open { "Stop pairing" } else { "Pair a computer" }, if open || !primary { Kind::Secondary } else { Kind::Primary }).enabled(open || h.can_pair);
            let bw = b.width(ui.painter());
            if b.show(ui, id("pair"), Rect::from_min_size(pos2(r.right() - bw, r.top() + 2.0), vec2(bw, H_CONTROL))).clicked() {
                out.push(Action::Pairing(!open));
            }
            let room = r.width() - bw - 20.0;
            let head = match h.pairing_left {
                Some(s) => format!("Ready to pair for {}:{:02}", s / 60, s % 60),
                None if h.unreadable.is_some() => "The paired computers can’t be shown".into(),
                None if h.paired.is_empty() => "No computer is paired yet".into(),
                None => "Pair another computer".into(),
            };
            w::words(ui, id("pairing-head"), pos2(r.left(), r.top() + 9.0), Align2::LEFT_CENTER, &head, if open { Type::Strong } else { Type::Body }, if open { tone(&c, Tone::Good) } else { c.text }, room);
            22.0 + w::paragraph(ui, id("pairing-note"), pos2(r.left(), r.top() + 21.0), h.unreadable.as_ref().unwrap_or(&h.pairing_note), Type::Caption, c.muted, room)
        });
        card.end();
    }

    fn anywhere(&mut self, p: &mut Page, a: &Anywhere, out: &mut Vec<Action>) {
        p.title("From anywhere");
        let mut card = Card::new(p);
        if let Some(server) = &a.server {
            let from = a.from.as_ref().map(|f| format!(" “{f}” gave it to this computer.")).unwrap_or_default();
            if card.button("anywhere-off", &format!("Through {server}"), &format!("{}{from}", a.status.0), "Turn off", "Turn off access from anywhere", true) {
                out.push(Action::AnywhereOff);
            }
        } else {
            let about = "Paste the link of your Glide server. Your paired computers then reach each other away from home too.";
            let (text, error, sent) = &mut self.link;
            if card.field("anywhere", "Server link", about, text, sent, 600, 300.0, error.as_deref()) {
                *error = None;
                sent.clone_from(text);
                out.push(Action::Anywhere(text.trim().to_string()));
            }
        }
        card.end();
    }

    fn general(&mut self, p: &mut Page, out: &mut Vec<Action>) {
        let before = self.draft.values.clone();
        let mut card = Card::new(p);
        let s = &self.facts.signin;
        // Shown as it is; what isn't the user's to change stays out of the draft.
        let mut on = if s.enabled { self.draft.values.autostart } else { s.on };
        if card.switch("signin", "Open Glide when I sign in", if s.note.is_empty() { "Its window opens." } else { &s.note }, &mut on, s.enabled) {
            self.draft.values.autostart = on;
        }
        card.end();
        p.title("While you control a computer");
        let mut card = Card::new(p);
        card.switch("pin", "Keep the connection bar in sight", "Otherwise it slides in when you move the pointer to the top.", &mut self.draft.values.bar_pinned, true);
        card.line();
        card.switch("stats", "Show connection details", &format!("Speed and delay, in a corner. {} does the same.", Hotkey::ToggleHud.accelerator()), &mut self.draft.values.hud, true);
        card.end();
        p.title("About Glide");
        let mut card = Card::new(p);
        if card.button("licenses", &format!("Glide {}", crate::version::about()), "Free and open source, built with other open-source projects.", "Licenses…", "Licenses of Glide and its parts", true) {
            out.push(Action::Licenses);
        }
        card.end();
        if before != self.draft.values {
            out.push(Action::Save);
        }
        if let Some(u) = self.facts.updates.clone() {
            p.title("Updates");
            let mut card = Card::new(p);
            card.row(20.0, |ui, r| {
                let (h, chosen) = super::updates::show(ui, id("update"), r.min, r.width(), &u.state, false);
                out.extend(chosen.map(Action::Update));
                h
            });
            if let Some((title, notes)) = &u.notes {
                card.line();
                card.row(20.0, |ui, r| super::updates::notes(ui, id("update-notes"), r.min, r.width(), title, notes));
            }
            if let Some(mut on) = u.daily {
                card.line();
                if card.switch("daily", "Look for new versions once a day", DAILY, &mut on, true) {
                    out.push(Action::Update(Do::Daily(on)));
                }
            }
            card.end();
        }
    }

    fn picture(&mut self, p: &mut Page, out: &mut Vec<Action>) {
        let before = self.draft.values.clone();
        let v = &mut self.draft.values;
        // Linux: sharp text comes later.
        let modes = self.facts.system == System::Windows;
        let mut card = Card::new(p);
        let rates = BitratePreset::ALL;
        let at = rates.iter().position(|r| *r == v.bitrate_preset).unwrap_or(0);
        if let Some(i) = card.choose("bitrate", "Video bitrate", &rates.map(BitratePreset::label), at, &v.bitrate_preset.help()) {
            v.bitrate_preset = rates[i];
        }
        if !modes && self.facts.one_size {
            card.end();
            p.lead("Without a graphics card that decodes video, Glide keeps the picture as large as this computer can show in time.");
        } else {
            card.line();
            if modes {
                let at = MODES.iter().position(|m| *m == v.mode).unwrap_or(0);
                if let Some(i) = card.choose("mode", "Picture quality", &MODES.map(mode_label), at, &mode_help(v.mode, self.facts.has444)) {
                    v.mode = MODES[i];
                }
                card.line();
            }
            let all = StreamResolution::ALL;
            let at = all.iter().position(|r| *r == v.stream_resolution).unwrap_or(0);
            if let Some(i) = card.choose("size", "Picture size", &all.map(|r| r.label()), at, stream_resolution_help(v.stream_resolution)) {
                v.stream_resolution = all[i];
            }
            if self.facts.addon_missing {
                card.line();
                if card.button("addon", "This PC can show a sharper picture", ADDON_HELP, "Get it", "Get it: HEVC Video Extensions", true) {
                    out.push(Action::GetAddon);
                }
            }
            card.end();
        }
        p.title("Sound");
        let mut card = Card::new(p);
        card.switch("audio", "Play the other computer’s sound here", &self.facts.audio_note, &mut v.audio, true);
        card.line();
        card.switch("muted", "Start muted", &format!("{} turns the sound on and off while you are connected.", Hotkey::ToggleMute.accelerator()), &mut v.audio_muted, v.audio);
        card.end();
        if before != self.draft.values {
            out.push(Action::Save);
        }
    }

    fn input(&mut self, p: &mut Page, out: &mut Vec<Action>) {
        let v = &mut self.draft.values;
        let before = v.clone();
        let mut card = Card::new(p);
        let about = match self.facts.system {
            System::Windows => "Ctrl+C, Ctrl+V and the other shortcuts you know from Windows then work there too. The Windows key is Control, and Alt is Option.",
            System::Linux => "Ctrl+C, Ctrl+V and the other shortcuts you know from here then work there too. The Super key is Control, and Alt is Option.",
        };
        card.switch("ctrl", "Ctrl works as Command on a Mac", about, &mut v.ctrl_as_cmd, true);
        card.line();
        card.switch("natural", "Natural scrolling", "What is on the screen moves with your fingers.", &mut v.natural_scrolling, true);
        card.line();
        card.switch("controllers", "Use game controllers on the other computer", "While the window is in front, a controller connected here works in games there.", &mut v.controllers, true);
        card.end();
        self.shortcuts(p);
        if before != self.draft.values {
            out.push(Action::Save);
        }
    }

    fn shortcuts(&mut self, p: &mut Page) {
        let c = p.colors();
        let mut card = Card::new(p);
        let me = id("shortcuts");
        let search = me.with("search");
        card.row(H_CONTROL, |ui, r| {
            let icon = if self.shortcuts_open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
            let button = Button::new("Session shortcuts", Kind::Quiet).icon(icon).show(ui, me, r);
            if button.clicked() {
                self.shortcuts_open = !self.shortcuts_open;
                if self.shortcuts_open {
                    ui.scroll_to_rect(r.expand(12.0), Some(egui::Align::TOP));
                } else {
                    self.shortcut_filter.clear();
                }
            }
            ui.ctx().accesskit_node_builder(me, |n| n.set_expanded(self.shortcuts_open));
            // Page through the read-only rows from either the button or the search field.
            if self.shortcuts_open && (button.has_focus() || ui.memory(|m| m.has_focus(search))) {
                let page = (ui.clip_rect().height() - 48.0).max(1.0);
                for (key, delta) in [(Key::PageDown, -page), (Key::PageUp, page)] {
                    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
                        ui.scroll_with_delta(vec2(0.0, delta));
                    }
                }
            }
            r.height()
        });
        if self.shortcuts_open {
            card.row(0.0, |ui, r| {
                let about = "Glide handles these shortcuts here, even when Ctrl works as Command on a Mac.";
                8.0 + w::paragraph(ui, me.with("about"), r.min + vec2(0.0, 8.0), about, Type::Caption, c.muted, r.width())
            });
            card.row(H_CONTROL, |ui, r| {
                let r = r.translate(vec2(0.0, 12.0));
                let clear = !self.shortcut_filter.is_empty();
                let edit = TextField { value: &mut self.shortcut_filter, hint: "Action or keys", name: "Search session shortcuts", limit: 100, icon: Some(icons::SEARCH), error: false, trailing: if clear { 22.0 } else { 0.0 } }.show(ui, search, r);
                if clear {
                    let at = Rect::from_center_size(pos2(r.right() - 18.0, r.center().y), vec2(26.0, 26.0));
                    if w::icon_button(ui, me.with("clear"), at, Some(icons::CLOSE), "Clear the search", true, false).clicked() {
                        self.shortcut_filter.clear();
                        edit.request_focus();
                    }
                }
                if edit.changed() {
                    // Bring the first results back into view after paging down.
                    ui.scroll_to_rect(r.expand(12.0), Some(egui::Align::TOP));
                }
                H_CONTROL + 12.0
            });
            let query = self.shortcut_filter.trim().to_ascii_lowercase();
            let mut found = false;
            let (linux, has444) = (self.facts.system == System::Linux, self.facts.has444);
            let here = |action: Hotkey| {
                // The Linux viewer recognizes these chords but has no action for them yet.
                let missing = linux && matches!(action, Hotkey::CycleMode | Hotkey::LatencyTest | Hotkey::ToggleRelativeMouse);
                !missing && (action != Hotkey::CycleMode || has444)
            };
            let shown = || hotkeys::TABLE.iter().filter(|(_, action, _)| here(*action));
            let a_key = query.len() == 1 && shown().any(|(usage, ..)| ends_with_key(&hotkeys::accelerator(*usage), &query));
            for &(usage, action, about) in shown() {
                let keys = hotkeys::accelerator(usage);
                let spoken = keys.replace('←', "Left arrow").replace('→', "Right arrow");
                if !matches_shortcut(&query, a_key, &keys, &spoken, action, about) {
                    continue;
                }
                found = true;
                card.row(0.0, |ui, r| {
                    let key = w::wrapped_rows(ui.painter(), &keys, Type::Mono, c.accent_ink, r.width(), usize::MAX);
                    let top = r.min + vec2(0.0, 12.0);
                    let offset = if r.width() >= 400.0 && key.size().x <= 160.0 {
                        vec2(172.0, 0.0)
                    } else {
                        vec2(0.0, key.size().y + 2.0)
                    };
                    let text = w::wrapped_rows(ui.painter(), about, Type::Body, c.text, r.width() - offset.x, usize::MAX);
                    let height = key.size().y.max(offset.y + text.size().y);
                    ui.painter().galley(top, key, c.accent_ink);
                    ui.painter().galley(top + offset, text, c.text);
                    // Read the keys and their purpose together, including the arrow names.
                    let row = Rect::from_min_size(top, vec2(r.width(), height));
                    ui.interact(row, me.with(usage), Sense::hover()).widget_info(|| {
                        WidgetInfo::labeled(Role::Label, true, format!("{spoken} — {about}"))
                    });
                    height + 12.0
                });
            }
            if !found {
                card.row(0.0, |ui, r| {
                    let height = w::paragraph(ui, me.with("none"), r.min + vec2(0.0, 12.0), "No matching shortcuts", Type::Body, c.muted, r.width());
                    ui.ctx().accesskit_node_builder(me.with("none"), |n| n.set_live(egui::accesskit::Live::Polite));
                    height + 12.0
                });
            }
        }
        card.end();
    }

    fn sharing(&mut self, p: &mut Page, out: &mut Vec<Action>) {
        let c = p.colors();
        let before = self.draft.values.clone();
        let mut card = Card::new(p);
        let v = &mut self.draft.values;
        card.switch("clipboard", "Share the clipboard", "Copy text or a picture on one computer and paste it on the other.", &mut v.clipboard, true);
        card.line();
        card.switch("secrets", "Also share what is marked as private", "Password managers mark what they copy, so that other programs leave it alone. This sends it to the other computer all the same.", &mut v.clipboard_sync_secrets, v.clipboard);
        card.end();

        p.title("Files");
        let mut card = Card::new(p);
        card.switch("files", "Share files", "Drag them into the window, or copy and paste them.", &mut v.file_transfer, true);
        card.line();
        card.switch("receive", "Accept files from the other computer", "", &mut v.file_receive, v.file_transfer);
        card.line();
        let on = v.file_transfer && v.file_receive;
        let wrong = self.error.clone().filter(|e| e.0 == Field::DownloadDir).map(|e| e.1);
        let hint = self.facts.default_dir.clone();
        let browse = self.facts.system == System::Windows;
        let mut save = false;
        card.row(88.0, |ui, r| {
            ui.add_enabled_ui(on, |ui| {
                w::text(ui.painter(), pos2(r.left(), r.top() + 9.0), Align2::LEFT_CENTER, "Save received files in", Type::Body, if on { c.text } else { c.faint });
                let y = r.top() + 26.0;
                let mut right = r.right();
                if browse {
                    let b = Button::new("Browse…", Kind::Secondary).enabled(on);
                    let bw = b.width(ui.painter());
                    if b.show(ui, id("browse"), Rect::from_min_size(pos2(right - bw, y), vec2(bw, H_CONTROL))).clicked() {
                        out.push(Action::Browse);
                    }
                    w::spoken(ui, id("browse"), "Browse for the folder for received files");
                    right -= bw + 8.0;
                }
                let clear = !self.draft.download_dir.is_empty();
                let field = Rect::from_min_max(pos2(r.left(), y), pos2(right, y + H_CONTROL));
                let e = TextField { value: &mut self.draft.download_dir, hint: &hint, name: "Folder for received files", limit: 1024, icon: None, error: wrong.is_some(), trailing: if clear { 22.0 } else { 0.0 } }.show(ui, id("folder"), field);
                save = finished(ui, &e, self.draft.download_dir != self.typed.download_dir);
                if clear && w::icon_button(ui, id("default-folder"), Rect::from_center_size(pos2(field.right() - 18.0, field.center().y), vec2(26.0, 26.0)), Some(icons::CLOSE), "Use the default folder", true, false).clicked() {
                    self.draft.download_dir.clear();
                    save = true;
                }
            });
            w::described(ui, id("folder"), wrong.as_deref().unwrap_or_default());
            match &wrong {
                Some(e) => 68.0 + w::paragraph(ui, id("folder-error"), pos2(r.left(), r.top() + 68.0), e, Type::Caption, c.danger, r.width()),
                None => 62.0,
            }
        });
        card.end();

        if self.facts.system == System::Windows {
            self.usb(p);
        }
        if save || before != self.draft.values {
            out.push(Action::Save);
        }
    }

    fn usb(&mut self, p: &mut Page) {
        p.title("USB devices");
        let mut card = Card::new(p);
        let about = if self.facts.usb_disabled { "Your organization has turned this off." } else { "You choose each device from the Glide menu, once for every session. Needs usbipd-win, which Glide helps you set up." };
        let mut usb = self.draft.values.usb_redirection && !self.facts.usb_disabled;
        if card.switch("usb", "Let a Mac use devices plugged into this PC", about, &mut usb, !self.facts.usb_disabled) {
            self.draft.values.usb_redirection = usb;
        }
        card.end();
    }

    /// Reverse connect. Whether something typed has to be saved.
    fn incoming(&mut self, p: &mut Page) -> bool {
        let c = p.colors();
        let mut save = false;
        let error = self.error.clone();
        let wrong = |f: Field| error.as_ref().filter(|e| e.0 == f).map(|e| e.1.as_str());
        p.title("Connections to this PC");
        let mut card = Card::new(p);
        let waits = !self.facts.has_host;
        let mut accept = self.draft.values.accept_incoming || waits;
        let about = if waits { "On until you enter a computer’s address." } else { self.facts.system.reverse_help() };
        // Every computer has its own, in its form.
        let name = if waits { "Let the other computer connect to this PC" } else { "Let the computer you used last connect to this PC" };
        if card.switch("accept", name, about, &mut accept, !waits) {
            self.draft.values.accept_incoming = accept;
        }
        card.line();
        save |= card.field("port", "Port", "The other computer has to use the same one. Normally 7420.", &mut self.draft.listen_port, &self.typed.listen_port, 5, 84.0, wrong(Field::ListenPort));
        card.line();
        let typed = self.typed.allowed_peers.clone();
        card.row(150.0, |ui, r| {
            w::text(ui.painter(), pos2(r.left(), r.top() + 9.0), Align2::LEFT_CENTER, "Allowed addresses", Type::Body, c.text);
            let about = "One address or range on each line, such as 192.168.1.0/24. When this is empty, the first computer that connects is remembered.";
            let h = w::paragraph(ui, id("peers-note"), pos2(r.left(), r.top() + 21.0), about, Type::Caption, c.muted, r.width());
            let y = r.top() + 21.0 + h + 8.0;
            let e = w::text_box(ui, id("peers"), Rect::from_min_size(pos2(r.left(), y), vec2(r.width(), 76.0)), "Allowed addresses", &mut self.draft.allowed_peers, wrong(Field::AllowedPeers).is_some());
            w::described(ui, id("peers"), wrong(Field::AllowedPeers).unwrap_or(about));
            save |= e.lost_focus() && self.draft.allowed_peers != typed;
            let mut end = y + 76.0;
            if let Some(e) = wrong(Field::AllowedPeers) {
                end += 6.0 + w::paragraph(ui, id("peers-error"), pos2(r.left(), end + 6.0), e, Type::Caption, c.danger, r.width());
            }
            end - r.top()
        });
        card.end();
        save
    }

    fn advanced(&mut self, p: &mut Page, out: &mut Vec<Action>) {
        let c = p.colors();
        let before = self.draft.values.clone();
        let pc = self.facts.system.computer();
        let mut save = false;
        let error = self.error.clone();
        let wrong = |f: Field| error.as_ref().filter(|e| e.0 == f).map(|e| e.1.as_str());
        p.lead("Glide works without changing anything here.");

        if self.facts.system == System::Windows {
            save |= self.incoming(p);
        }

        p.title("File transfer limits");
        let mut card = Card::new(p);
        save |= card.field("size-limit", "Largest transfer, in GB", "Counts in both directions.", &mut self.draft.max_size_gb, &self.typed.max_size_gb, 10, 84.0, wrong(Field::MaxSize));
        card.line();
        save |= card.field("files-limit", "Most files in one transfer", "", &mut self.draft.max_files, &self.typed.max_files, 7, 84.0, wrong(Field::MaxFiles));
        card.end();

        p.title("Computers you control");
        let mut card = Card::new(p);
        for r in self.facts.paired_macs.clone() {
            card.row(48.0, |ui, at| {
                let b = Button::new("Unpair", Kind::Secondary);
                let bw = b.width(ui.painter());
                let room = at.width() - bw - 16.0;
                let day = if r.paired.is_empty() { String::new() } else { format!(" · Paired {}", crate::dates::day(&r.paired)) };
                let about = format!("{}{day}", r.target);
                ui.interact(Rect::from_min_size(at.min, vec2(room, 40.0)), id("mac").with(&r.key), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::ListItem, true, format!("{}, {about}", r.name)));
                w::text_in(ui.painter(), pos2(at.left(), at.top() + 11.0), Align2::LEFT_CENTER, &r.name, Type::Body, c.text, room);
                w::text_in(ui.painter(), pos2(at.left(), at.top() + 30.0), Align2::LEFT_CENTER, &about, Type::Caption, c.muted, room);
                let press = b.show(ui, id("unpair").with(&r.key), Rect::from_min_size(pos2(at.right() - bw, at.top() + 4.0), vec2(bw, 32.0)));
                let twice = self.facts.paired_macs.iter().filter(|o| o.name == r.name).count() > 1;
                w::spoken(ui, press.id, if twice { format!("Unpair {}, {about}", r.name) } else { format!("Unpair {}", r.name) });
                if press.clicked() {
                    self.ask = Some(Ask {
                        title: format!("Unpair {}?", r.name),
                        text: format!(
                            "This {pc} forgets its key ({about}). To connect again, you pair the two again with a code.{}",
                            if self.facts.in_use.contains(&r.key) { "\n\nGlide is connected to it now, and offers to restart when you close Settings." } else { "" }
                        ),
                        button: "Unpair".into(),
                        danger: true,
                        then: Some(Action::Unpair(r.key.clone())),
                    });
                }
                40.0
            });
            card.line();
        }
        if card.copy("viewer-key", "Key for connecting", &format!("The computers you control see this key when this {pc} connects to them. It isn’t the key under This computer."), if self.facts.fingerprint.is_empty() { "Unknown" } else { &self.facts.fingerprint }, self.copied.as_ref().is_some_and(|x| x.0 == Action::CopyViewerKey)) {
            out.push(Action::CopyViewerKey);
        }
        if let Some(text) = self.facts.host.as_ref().map_or(self.facts.viewer_problem, |h| h.viewer_identity) {
            card.row(20.0, |ui, r| 6.0 + w::paragraph(ui, id("own-identity"), r.min + vec2(0.0, 6.0), text, Type::Caption, c.muted, r.width()));
        }
        card.end();

        p.title("Start over");
        let mut card = Card::new(p);
        let n = self.draft.values.remembered_displays;
        let about = match n {
            0 => "Glide remembers which of a computer’s displays you chose. There are none yet.".to_string(),
            1 => "Glide remembers which display you chose on one computer.".into(),
            n => format!("Glide remembers which display you chose on {n} computers."),
        };
        if card.button("forget", "Remembered displays", &about, "Forget", "Forget remembered displays", n > 0) {
            self.draft.values.remembered_displays = 0;
        }
        card.line();
        if card.button("reset", "All settings", "Computers, pairings, allowed addresses and opening at sign-in stay as they are.", "Reset…", "Reset all settings", true) {
            self.ask = Some(Ask {
                title: "Reset all settings?".into(),
                text: "Every setting goes back to what Glide comes with. Computers, pairings, allowed addresses and opening at sign-in stay as they are.".into(),
                button: "Reset".into(),
                danger: true,
                then: Some(Action::Reset),
            });
        }
        card.line();
        if card.button("config", "Settings file", &self.facts.config_path, "Open…", "Open the settings file", !self.facts.config_path.is_empty()) {
            out.push(Action::OpenConfig);
        }
        card.end();
        if save || before != self.draft.values {
            out.push(Action::Save);
        }
    }

    // -----------------------------------------------------------------------------------------

    /// A word at the bottom that goes away by itself.
    fn show_toast(&mut self, ui: &mut Ui, area: Rect) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        if let Some((_, until)) = &mut self.copied {
            if *until == 0.0 {
                *until = now + 2.0;
            }
            if now >= *until {
                self.copied = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(*until - now));
            }
        }
        let Some((text, problem, until)) = &mut self.toast else { return };
        if std::mem::take(&mut self.fresh_toast) {
            // Longer ones take longer to read; a problem stays until something else happens.
            *until = if *problem { f64::INFINITY } else { now + 3.0 + text.len() as f64 * 0.05 };
        }
        if now >= *until {
            self.toast = None;
            ctx.request_repaint();
            return;
        }
        if until.is_finite() {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(*until - now));
        }
        let c = Palette::of(&ctx);
        let width = (area.width() - 48.0).min(520.0);
        let lines = w::wrapped_height(ui, text, Type::Body, width - 88.0);
        let r = Rect::from_min_size(pos2((area.center().x - width / 2.0).round(), area.bottom() - lines - 44.0), vec2(width, lines + 24.0));
        w::float(ui.painter(), r, R_CARD, &c, 0.5);
        icons::INFO.draw(ui.painter(), pos2(r.left() + 24.0, r.top() + 22.0), 18.0, if *problem { c.danger } else { c.muted });
        w::paragraph(ui, id("toast"), pos2(r.left() + 44.0, r.top() + 12.0), text, Type::Body, c.text, width - 88.0);
        ctx.accesskit_node_builder(id("toast"), |n| n.set_live(egui::accesskit::Live::Polite));
        if w::icon_button(ui, id("toast-close"), Rect::from_center_size(pos2(r.right() - 22.0, r.top() + 22.0), vec2(28.0, 28.0)), Some(icons::CLOSE), "Close", true, false).clicked() {
            self.toast = None;
        }
    }
}

fn tone(c: &Palette, t: Tone) -> Color32 {
    match t {
        _ if c.contrast => c.text,
        Tone::Idle => c.faint,
        Tone::Good => c.success,
        Tone::Attention => c.warning,
    }
}

/// Typing in a field ended with something new in it.
fn finished(ui: &Ui, e: &egui::Response, changed: bool) -> bool {
    changed && (e.lost_focus() || e.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)))
}

/// The part of a place that is being laid out, from top to bottom.
struct Page<'a> {
    ui: &'a mut Ui,
    x: f32,
    y: f32,
    width: f32,
}

impl Page<'_> {
    fn colors(&self) -> Palette {
        Palette::of(self.ui.ctx())
    }
    fn title(&mut self, s: &str) {
        self.y += 6.0;
        w::heading(self.ui, id("part").with(s), pos2(self.x + 2.0, self.y + 13.0), Align2::LEFT_CENTER, s, Type::Group);
        self.y += 30.0;
    }
    fn lead(&mut self, s: &str) {
        let c = self.colors();
        self.y += w::paragraph(self.ui, id("lead"), pos2(self.x + 2.0, self.y - 4.0), s, Type::Body, c.muted, self.width) + 6.0;
    }
}

/// A box with one setting below the other.
struct Card<'a, 'b> {
    p: &'a mut Page<'b>,
    top: f32,
    under: egui::layers::ShapeIdx,
}

const IN: f32 = 18.0;

impl<'a, 'b> Card<'a, 'b> {
    fn new(p: &'a mut Page<'b>) -> Card<'a, 'b> {
        let under = p.ui.painter().add(egui::Shape::Noop);
        let top = p.y;
        p.y += 14.0;
        Card { p, top, under }
    }

    /// One part of it, which returns how high it was (`min` at first sight).
    fn row(&mut self, min: f32, add: impl FnOnce(&mut Ui, Rect) -> f32) {
        let r = Rect::from_min_size(pos2(self.p.x + IN, self.p.y), vec2(self.p.width - 2.0 * IN, min));
        self.p.y += add(self.p.ui, r);
    }

    fn line(&mut self) {
        let c = self.p.colors();
        self.p.y += 14.0;
        self.p.ui.painter().hline(self.p.x + IN..=self.p.x + self.p.width - IN, self.p.y, Stroke::new(1.0, c.border.gamma_multiply(if c.contrast { 1.0 } else { 0.7 })));
        self.p.y += 14.0;
    }

    fn end(self) {
        let c = self.p.colors();
        self.p.y += 14.0;
        let r = Rect::from_min_max(pos2(self.p.x, self.top), pos2(self.p.x + self.p.width, self.p.y));
        self.p.ui.painter().set(self.under, egui::epaint::RectShape::new(r, R_CARD, c.surface, Stroke::new(1.0, c.border), StrokeKind::Outside));
        self.p.y += 14.0;
    }

    fn switch(&mut self, key: &'static str, name: &str, about: &str, on: &mut bool, enabled: bool) -> bool {
        let mut changed = false;
        self.row(20.0, |ui, r| {
            let (ch, h) = w::switch(ui, id(key), r.min, r.width(), name, about, on, enabled);
            changed = ch;
            h
        });
        changed
    }

    /// One of a few, side by side. Returns the one chosen now.
    fn choose(&mut self, key: &'static str, name: &str, all: &[&str], at: usize, about: &str) -> Option<usize> {
        let c = self.p.colors();
        let mut chosen = None;
        self.row(80.0, |ui, r| {
            w::text(ui.painter(), pos2(r.left(), r.top() + 9.0), Align2::LEFT_CENTER, name, Type::Body, c.text);
            chosen = w::segments(ui, id(key), Rect::from_min_size(pos2(r.left(), r.top() + 26.0), vec2(r.width(), H_CONTROL)), name, all, at);
            w::described(ui, id(key), about);
            70.0 + w::paragraph(ui, id(key).with("about"), pos2(r.left(), r.top() + 70.0), about, Type::Caption, c.muted, r.width())
        });
        chosen
    }

    /// A name with a short field at the right. Returns whether something new was typed.
    #[allow(clippy::too_many_arguments)]
    fn field(&mut self, key: &'static str, name: &str, about: &str, value: &mut String, saved: &str, limit: usize, width: f32, error: Option<&str>) -> bool {
        let c = self.p.colors();
        let mut done = false;
        self.row(H_CONTROL, |ui, r| {
            let at = Rect::from_min_size(pos2(r.right() - width, r.top()), vec2(width, H_CONTROL));
            let e = TextField { value, hint: "", name, limit, icon: None, error: error.is_some(), trailing: 0.0 }.show(ui, id(key), at);
            done = finished(ui, &e, value.as_str() != saved);
            let room = r.width() - width - 20.0;
            let below = error.unwrap_or(about);
            w::described(ui, id(key), below);
            w::text_in(ui.painter(), pos2(r.left(), r.top() + if below.is_empty() { 18.0 } else { 9.0 }), Align2::LEFT_CENTER, name, Type::Body, c.text, room);
            let h = if below.is_empty() { 0.0 } else { w::paragraph(ui, id(key).with("about"), pos2(r.left(), r.top() + 20.0), below, Type::Caption, if error.is_some() { c.danger } else { c.muted }, room) };
            (20.0 + h).max(H_CONTROL)
        });
        done
    }

    /// A name, what it is about, and a button. `spoken`: the button's name for a screen reader, which
    /// reads it alone.
    fn button(&mut self, key: &'static str, name: &str, about: &str, label: &str, spoken: &str, enabled: bool) -> bool {
        let c = self.p.colors();
        let mut clicked = false;
        self.row(H_CONTROL, |ui, r| {
            let b = Button::new(label, Kind::Secondary).enabled(enabled);
            let bw = b.width(ui.painter()).max(88.0);
            clicked = b.show(ui, id(key), Rect::from_min_size(pos2(r.right() - bw, r.top() + 2.0), vec2(bw, 34.0))).clicked();
            w::spoken(ui, id(key), spoken);
            w::described(ui, id(key), about);
            let room = r.width() - bw - 20.0;
            w::text_in(ui.painter(), pos2(r.left(), r.top() + 9.0), Align2::LEFT_CENTER, name, Type::Body, c.text, room);
            (20.0 + w::paragraph(ui, id(key).with("about"), pos2(r.left(), r.top() + 20.0), about, Type::Caption, c.muted, room)).max(38.0)
        });
        clicked
    }

    /// Something to copy, and below it what it is for.
    fn copy(&mut self, key: &'static str, name: &str, about: &str, value: &str, copied: bool) -> bool {
        let c = self.p.colors();
        let mut clicked = false;
        self.row(30.0, |ui, r| {
            let mid = r.top() + 15.0;
            let named = w::text(ui.painter(), pos2(r.left(), mid), Align2::LEFT_CENTER, name, Type::Body, c.muted);
            // Values stand below each other, unless a name is longer.
            let x = (named.right() - r.left() + 16.0).max(104.0);
            let label = if copied { "Copied".to_string() } else { format!("Copy {}", name[..1].to_lowercase() + &name[1..]) };
            let at = Rect::from_min_size(pos2(r.right() - 32.0, r.top() - 1.0), vec2(32.0, 32.0));
            clicked = w::icon_button(ui, id(key), at, Some(if copied { icons::CHECK } else { icons::COPY }), &label, true, false).clicked();
            let t = w::text_in(ui.painter(), pos2(r.left() + x, mid), Align2::LEFT_CENTER, value, Type::Mono, c.text, r.width() - x - 44.0);
            ui.interact(t, id(key).with("value"), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{name}: {value}")));
            if about.is_empty() {
                30.0
            } else {
                30.0 + w::paragraph(ui, id(key).with("about"), pos2(r.left(), r.top() + 28.0), about, Type::Caption, c.muted, r.width() - 44.0)
            }
        });
        clicked
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::settings::Settings as Values;
    use crate::ui::caption::{Caption, Part};
    use crate::ui::surface::shot::Window;
    use crate::ui::theme::{DARK, LIGHT};
    use egui::{Event, PointerButton, Pos2};

    fn facts() -> Facts {
        Facts {
            host: Some(Host {
                allow: true,
                status: ("Ready to be controlled".into(), Tone::Good),
                detail: "Reachable here and through Tailscale.".into(),
                address: Some("workstation.example.ts.net:7421".into()),
                key: Some("3f8a 91c2 7be0 44d1".into()),
                paired: vec![
                    Paired { identity: None, key: "a".into(), name: "MacBook Pro".into(), day: "2026-12-14".into(), fingerprint: "9c1e 02ab 77f3 5d08".into() },
                    Paired { identity: None, key: "b".into(), name: "Studio Mac".into(), day: "2026-11-02".into(), fingerprint: "41d7 e6b9 0a3c 88f2".into() },
                ],
                files: true,
                can_pair: true,
                anywhere: Some(Anywhere { server: Some("meet.example.org".into()), from: None, gone: None, unseen: false, status: ("Paired computers can reach this one from anywhere.".into(), Tone::Good) }),
                power: true,
                privacy: Some(true),
                pairing_note: "Pairing stays open for two minutes. The other computer shows a code to type here.".into(),
                firewall: Some(Firewall { text: "Windows Firewall lets Glide in on private networks.".into(), tone: Tone::Good, can_check: true, ..Default::default() }),
                ..Default::default()
            }),
            signin: Managed { on: true, enabled: true, note: String::new() },
            has444: true,
            has_host: true,
            default_dir: r"C:\Users\me\Downloads\Glide".into(),
            config_path: r"C:\Users\me\AppData\Roaming\Glide\config.json".into(),
            fingerprint: "77aa 10fe c3d9 5b62".into(),
            paired_macs: vec![PairedRow { key: "studio.example.ts.net:7420".into(), name: "Studio Mac".into(), target: "studio.example.ts.net:7420".into(), paired: "2026-11-06".into() }],
            ..Default::default()
        }
    }

    fn view(place: Place) -> Settings {
        let mut v = Values::from_config(&crate::config::Config::default(), true);
        v.remembered_displays = 2;
        Settings::new(facts(), Draft::from_settings(&v), place)
    }

    fn click(w: &mut Window, v: &mut Settings, at: Pos2) -> Vec<Action> {
        let b = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let mut out = Vec::new();
        for e in [vec![Event::PointerMoved(at)], vec![b(true)], vec![b(false)]] {
            w.frame(0.05, e, |ui| out.extend(v.ui(ui)));
        }
        w.settle(|ui| out.extend(v.ui(ui)));
        out
    }

    /// A screen reader reads a button alone: it says which computer it is for, also when two have the
    /// same name.
    #[test]
    fn every_unpair_button_has_its_own_name() {
        let mut f = facts();
        let h = f.host.as_mut().unwrap();
        h.paired.push(Paired { key: "c".into(), fingerprint: "77aa 0000 1111 2222".into(), ..h.paired[1].clone() });
        h.files_open = vec![(1, "Studio Mac".into())];
        f.paired_macs.push(PairedRow { key: "other".into(), target: "other".into(), ..f.paired_macs[0].clone() });
        for (place, wanted) in [(Place::ThisComputer, 3), (Place::Advanced, 2)] {
            let mut w = Window::new(DARK, (880.0, 2400.0), 1.0);
            let mut v = Settings::new(f.clone(), Draft::from_settings(&Values::from_config(&crate::config::Config::default(), true)), place);
            w.surface.enable_accessibility();
            w.settle(|ui| _ = v.ui(ui));
            let tree = w.frame(0.1, Vec::new(), |ui| _ = v.ui(ui)).tree.expect("it is described");
            let names: Vec<&str> = tree.nodes.iter().filter(|(_, n)| n.role() == Role::Button).filter_map(|(_, n)| n.label()).filter(|n| n.starts_with("Unpair") || n.starts_with("Disconnect")).collect();
            let once: std::collections::HashSet<_> = names.iter().collect();
            assert_eq!(names.iter().filter(|n| n.starts_with("Unpair ")).count(), wanted, "{names:?}");
            assert_eq!(once.len(), names.len(), "{names:?}");
        }
    }

    /// A button says what it belongs to, without what stands beside it, and that is what describes it.
    #[test]
    fn buttons_and_switches_say_what_they_are_for() {
        let mut f = facts();
        let h = f.host.as_mut().unwrap();
        h.pairing_left = Some(95);
        h.firewall.as_mut().unwrap().can_repair = true;
        h.firewall_move = Some("Your previous Glide left Windows Firewall rules behind.".into());
        h.secure = Some(Secure { allowed: vec![Allowed { key: "a".into(), name: "MacBook Pro".into(), may: "Lock screen".into() }], head: "Allow another computer".into(), note: "It can then use this PC’s lock screen.".into(), can_set_up: true, ..Default::default() });
        f.addon_missing = true;
        let mut names = Vec::new();
        for place in [Place::ThisComputer, Place::General, Place::Picture, Place::Input, Place::Sharing, Place::Advanced] {
            let mut w = Window::new(DARK, (880.0, 2400.0), 1.0);
            let mut v = Settings::new(f.clone(), view(place).draft, place);
            let all = w.described(|ui| _ = v.ui(ui));
            names.extend(all.iter().filter(|n| n.role() == Role::Button).map(|n| (n.label().expect("a name").to_string(), n.description().unwrap_or_default().to_string())));
            for n in all.iter().filter(|n| n.role() == Role::Switch) {
                let bare = ["Accept files from the other computer", "Play the other computer’s sound here"].contains(&n.label().unwrap());
                assert_eq!(n.description().is_none(), bare, "{:?}", n.label());
            }
            if place == Place::ThisComputer {
                let text = |t: &str| all.iter().filter(|n| n.value().is_some_and(|v| v.contains(t))).count();
                assert_eq!((text("Ready to pair for 1:35"), text("1:35")), (1, 1), "the time, once");
            }
            if place == Place::Picture {
                let rate = all.iter().find(|n| n.role() == Role::RadioGroup && n.label() == Some("Video bitrate")).unwrap();
                assert_eq!(rate.description(), Some(v.draft.values.bitrate_preset.help().as_str()));
                let size = all.iter().find(|n| n.role() == Role::RadioGroup && n.label() == Some("Picture size")).unwrap();
                assert_eq!(size.description(), Some(stream_resolution_help(v.draft.values.stream_resolution)));
            }
            if place == Place::Advanced {
                let port = all.iter().find(|n| n.label() == Some("Port")).unwrap();
                assert_eq!(port.description(), Some("The other computer has to use the same one. Normally 7420."));
            }
        }
        for seen in ["Forget", "Reset…", "Open…", "Browse…", "Licenses…", "Set up…", "Turn off", "Get it", "Remove", "Repair", "Move rules…", "Unpair", "Check again"] {
            assert!(names.iter().all(|n| n.0 != seen), "{seen} of what?");
        }
        for (name, about) in [
            ("Forget remembered displays", "Glide remembers which display you chose on 2 computers."),
            ("Reset all settings", "Computers, pairings, allowed addresses and opening at sign-in stay as they are."),
            ("Open the settings file", r"C:\Users\me\AppData\Roaming\Glide\config.json"),
            ("Browse for the folder for received files", ""),
            ("Move firewall rules from your previous Glide", "Your previous Glide left Windows Firewall rules behind."),
            ("Remove MacBook Pro", ""),
        ] {
            assert!(names.iter().any(|n| n.0 == name && n.1 == about), "{name}: {names:?}");
        }
    }

    /// What a screen reader's press does, with only the frames that are asked for.
    fn invoke(w: &mut Window, v: &mut Settings, what: Id) -> Vec<Action> {
        press_node(w, v, what.accesskit_id())
    }

    fn press_node(w: &mut Window, v: &mut Settings, target_node: egui::accesskit::NodeId) -> Vec<Action> {
        let ask = egui::accesskit::ActionRequest { action: egui::accesskit::Action::Click, target_tree: egui::accesskit::TreeId::ROOT, target_node, data: None };
        let mut out = Vec::new();
        let mut events = vec![Event::AccessKitActionRequest(ask)];
        for _ in 0..200 {
            let again = w.frame(0.02, std::mem::take(&mut events), |ui| out.extend(v.ui(ui))).repaint;
            if again.is_none() {
                break;
            }
        }
        out
    }

    /// Presses every button and switch of every page, each on a page of its own, and says yes when it asks
    /// first. With what each press asked for, there is the page as it was then.
    pub(crate) fn every_press() -> Vec<(Settings, Vec<Action>)> {
        let mut full = facts();
        let h = full.host.as_mut().unwrap();
        (h.pairing_left, h.updates, h.files_open) = (Some(95), Some(true), vec![(7, "MacBook Pro".into())]);
        h.firewall.as_mut().unwrap().can_repair = true;
        h.firewall_move = Some("Your previous Glide left Windows Firewall rules behind.".into());
        h.secure = Some(Secure { allowed: vec![Allowed { key: "a".into(), name: "MacBook Pro".into(), may: "Lock screen".into() }], can_set_up: true, ..Default::default() });
        full.addon_missing = true;
        full.updates = crate::update::shown::tests::moments().into_iter().find(|(n, ..)| *n == "new").map(|(_, card, _)| card);
        let mut out = Vec::new();
        for place in view(Place::General).places() {
            // Small: nobody looks at it.
            let mut w = Window::new(DARK, (880.0, 2400.0), 0.5);
            let fresh = || Settings::new(full.clone(), view(place).draft, place);
            let mut v = fresh();
            w.surface.enable_accessibility();
            w.settle(|ui| _ = v.ui(ui));
            let tree = w.frame(0.1, Vec::new(), |ui| _ = v.ui(ui)).tree.expect("it is described");
            let presses = |n: &egui::accesskit::Node| n.supports_action(egui::accesskit::Action::Click) && !n.is_disabled();
            for node in tree.nodes.iter().filter(|(_, n)| presses(n)).map(|(i, _)| *i) {
                let mut v = fresh();
                w.frame(0.4, Vec::new(), |ui| _ = v.ui(ui));
                let mut asked = press_node(&mut w, &mut v, node);
                if v.ask.is_some() {
                    asked.extend(invoke(&mut w, &mut v, id("ask").with("yes")));
                }
                if !asked.is_empty() {
                    out.push((v, asked));
                }
            }
        }
        out
    }

    #[test]
    fn every_button_asks_for_something() {
        let all: Vec<Action> = every_press().into_iter().flat_map(|(_, a)| a).collect();
        for a in [
            Action::CopyAddress,
            Action::CopyKey,
            Action::CopyViewerKey,
            Action::Allow(false),
            Action::ShowFiles(false),
            Action::EndFiles(7),
            Action::AllowPower(false),
            Action::AllowPrivacy(false),
            Action::Pairing(false),
            Action::Remove("a".into()),
            Action::AnywhereOff,
            Action::CheckFirewall,
            Action::RepairFirewall,
            Action::MoveFirewall,
            Action::AllowSecure,
            Action::RemoveSecure("a".into()),
            Action::Unpair("studio.example.ts.net:7420".into()),
            Action::Save,
            Action::Browse,
            Action::Reset,
            Action::OpenConfig,
            Action::Licenses,
            Action::GetAddon,
            Action::Update(Do::Install),
        ] {
            assert!(all.contains(&a), "{a:?} isn't among {all:?}");
        }
    }

    #[test]
    fn a_screen_reader_can_unpair() {
        for height in [2400.0, 420.0] {
            let (mut w, mut v) = (Window::new(DARK, (880.0, height), 1.0), view(Place::ThisComputer));
            w.surface.enable_accessibility();
            w.settle(|ui| _ = v.ui(ui));
            invoke(&mut w, &mut v, id("remove").with("b"));
            let asked = &v.ask.as_ref().expect("it asks").text;
            assert!(asked.contains("key 41d7 e6b9 0a3c 88f2") && asked.contains(&crate::dates::day("2026-11-02")), "{asked}");
            let tree = w.frame(0.1, Vec::new(), |ui| _ = v.ui(ui)).tree.unwrap();
            assert!(tree.nodes.iter().any(|(_, n)| n.role() == Role::Dialog), "the question is there");
            assert_eq!(invoke(&mut w, &mut v, id("ask").with("yes")), vec![Action::Remove("b".into())]);
        }
    }

    fn press(w: &mut Window, v: &mut Settings, key: Key, modifiers: Modifiers) -> Vec<Action> {
        let mut out = Vec::new();
        w.frame(0.05, vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }], |ui| out.extend(v.ui(ui)));
        w.settle(|ui| out.extend(v.ui(ui)));
        out
    }

    #[test]
    fn section_shortcuts_move_focus_with_the_page() {
        let mut w = Window::new(LIGHT, (520.0, 420.0), 1.0);
        let mut v = view(Place::General);
        v.facts.host = None;
        let draft = v.draft.clone();
        w.settle(|ui| assert!(v.ui(ui).is_empty()));
        assert!(press(&mut w, &mut v, Key::Tab, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(Place::General.nav_id())));
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        for (key, modifiers, place) in [
            (Key::Tab, ctrl, Place::Picture),
            (Key::Tab, ctrl | Modifiers::SHIFT, Place::General),
            (Key::PageUp, ctrl, Place::Advanced),
            (Key::PageDown, ctrl, Place::General),
        ] {
            assert!(press(&mut w, &mut v, key, modifiers).is_empty());
            assert_eq!(v.place, place);
            assert_eq!(w.surface.ctx.memory(|m| m.focused()), Some(place.nav_id()));
            assert!(press(&mut w, &mut v, Key::Enter, Modifiers::NONE).is_empty());
            assert_eq!(v.place, place);
        }
        assert_eq!(v.draft, draft);
    }

    #[test]
    fn f6_moves_between_the_section_and_its_first_available_control() {
        let mut w = Window::new(DARK, (520.0, 420.0), 1.5);
        let mut v = view(Place::General);
        v.facts.system = System::Linux;
        v.facts.back = true;
        v.facts.signin.enabled = false;
        let draft = v.draft.clone();
        w.settle(|ui| assert!(v.ui(ui).is_empty()));
        assert!(press(&mut w, &mut v, Key::Tab, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(id("back"))));
        assert!(press(&mut w, &mut v, Key::F6, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(id("pin"))));
        assert!(press(&mut w, &mut v, Key::F6, Modifiers::SHIFT).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(Place::General.nav_id())));
        assert_eq!(v.draft, draft);
    }

    #[test]
    fn f6_brings_the_first_control_back_into_view() {
        let mut w = Window::new(LIGHT, (520.0, 420.0), 1.0);
        let mut v = view(Place::Input);
        let draft = v.draft.clone();
        w.settle(|ui| assert!(v.ui(ui).is_empty()));
        assert!(press(&mut w, &mut v, Key::F, Modifiers::CTRL).is_empty());
        assert!(press(&mut w, &mut v, Key::PageDown, Modifiers::NONE).is_empty());
        assert!(w.place(id("ctrl")).bottom() < 84.0);
        assert!(press(&mut w, &mut v, Key::F6, Modifiers::ALT).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(id("shortcuts").with("search"))));
        assert!(press(&mut w, &mut v, Key::F6, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(Place::Input.nav_id())));
        assert!(press(&mut w, &mut v, Key::F6, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(id("ctrl"))));
        let at = w.place(id("ctrl"));
        assert!(at.top() >= 84.0 && at.bottom() <= w.size.1, "{at:?}");
        assert_eq!(v.draft, draft);
    }

    #[test]
    fn f6_leaves_a_field_like_tab_and_stays_out_of_dialogs() {
        let mut w = Window::new(LIGHT, (520.0, 420.0), 1.0);
        let mut v = view(Place::Advanced);
        v.facts.system = System::Linux;
        w.settle(|ui| assert!(v.ui(ui).is_empty()));
        assert!(press(&mut w, &mut v, Key::F6, Modifiers::NONE).is_empty());
        assert!(press(&mut w, &mut v, Key::F6, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(id("size-limit"))));
        w.frame(0.05, vec![Event::Text("1".into())], |ui| assert!(v.ui(ui).is_empty()));
        assert!(v.typing());
        assert_eq!(press(&mut w, &mut v, Key::F6, Modifiers::NONE), [Action::Save]);
        assert!(w.surface.ctx.memory(|m| m.has_focus(Place::Advanced.nav_id())));
        v.saved(v.draft.clone(), None);
        v.ask("Reset?".into(), "Start over?".into(), "Reset", Action::Reset);
        w.settle(|ui| assert!(v.ui(ui).is_empty()));
        assert!(press(&mut w, &mut v, Key::F6, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(id("ask").with("no"))));
    }

    #[test]
    fn session_shortcuts_are_read_only_and_specific_to_this_viewer() {
        for (system, has444, count) in [(System::Windows, true, 14), (System::Windows, false, 13), (System::Linux, true, 11)] {
            let mut w = Window::new(LIGHT, (880.0, 680.0), 1.0);
            let mut v = view(Place::Input);
            v.facts.system = system;
            v.facts.has444 = has444;
            v.facts.usb_disabled = true;
            v.draft.values.usb_redirection = true;
            let draft = v.draft.clone();
            let me = id("shortcuts");
            for step in 0..3 {
                let expanded = step == 1;
                if expanded {
                    assert!(invoke(&mut w, &mut v, me).is_empty());
                } else if step == 2 {
                    let at = w.place(me).center();
                    assert!(click(&mut w, &mut v, at).is_empty());
                }
                let nodes = w.described(|ui| assert!(v.ui(ui).is_empty()));
                let button = nodes.iter().find(|n| n.label() == Some("Session shortcuts")).unwrap();
                assert_eq!(button.role(), Role::Button);
                assert_eq!(button.is_expanded(), Some(expanded));
                let rows: Vec<_> = nodes.iter().filter_map(|n| n.value()).filter(|s| s.starts_with("Ctrl+Alt+Shift+")).collect();
                assert_eq!(rows.len(), if expanded { count } else { 0 }, "{rows:?}");
                if expanded {
                    let has = |s: &str| rows.iter().any(|r| r.contains(s));
                    assert!(has("+Space — Open the Glide menu") && has("+F — Enter or leave full screen (also F11 or Alt+Enter)"));
                    assert!(has("+Left arrow — Show the previous display") && has("+Right arrow — Show the next display"));
                    assert_eq!(has("+M —"), system == System::Windows && has444);
                    assert_eq!(has("+L —"), system == System::Windows);
                    assert_eq!(has("+G —"), system == System::Windows);
                    w.save(&format!("session-shortcuts-{system:?}-{has444}"));
                }
                assert_eq!(v.draft, draft);
            }
        }
    }

    #[test]
    fn session_shortcuts_filter_by_action_and_keys_without_editing_settings() {
        let mut w = Window::new(LIGHT, (360.0, 420.0), 1.0);
        let mut v = view(Place::Input);
        let draft = v.draft.clone();
        let me = id("shortcuts");
        let search = me.with("search");
        w.settle(|ui| assert!(v.ui(ui).is_empty()));
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        assert!(press(&mut w, &mut v, Key::F, ctrl | Modifiers::ALT | Modifiers::SHIFT).is_empty());
        assert!(!v.shortcuts_open);
        assert!(press(&mut w, &mut v, Key::F, ctrl).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(search)));
        for (query, key) in [
            ("stats overlay", "+H"), ("MuTe", "+A"), ("F11", "+F"), ("Alt+Enter", "+F"),
            ("Ctrl + Alt + Shift + K", "+K"), ("r", "+R"), ("←", "+Left arrow"), ("right arrow", "+Right arrow"),
            ("refresh a blurry picture", "+R"), ("Ctrl+Alt+Shift+H", "+H"),
            ("shift h", "+H"),
        ] {
            w.frame(0.05, vec![Event::Text(query.into())], |ui| assert!(v.ui(ui).is_empty()));
            let nodes = w.described(|ui| assert!(v.ui(ui).is_empty()));
            let rows: Vec<_> = nodes.iter().filter(|n| n.role() == Role::Label).filter_map(|n| n.value()).filter(|s| s.starts_with("Ctrl+Alt+Shift+")).collect();
            assert_eq!(rows.len(), 1, "{query}: {rows:?}");
            assert!(rows[0].starts_with(&format!("Ctrl+Alt+Shift{key} —")), "{query}: {rows:?}");
            let clear = w.place(me.with("clear")).center();
            assert!(click(&mut w, &mut v, clear).is_empty());
            assert!(v.shortcut_filter.is_empty() && w.surface.ctx.memory(|m| m.has_focus(search)));
        }
        // The first letter of a word isn't a key that doesn't exist: nobody hears "No matching shortcuts".
        for (system, first) in [(System::Windows, "s"), (System::Linux, "s"), (System::Linux, "m")] {
            v.facts.system = system;
            w.frame(0.05, vec![Event::Text(first.into())], |ui| assert!(v.ui(ui).is_empty()));
            let nodes = w.described(|ui| assert!(v.ui(ui).is_empty()));
            assert_eq!(v.shortcut_filter, first);
            assert!(nodes.iter().filter_map(|n| n.value()).filter(|s| s.starts_with("Ctrl+Alt+Shift+")).count() > 1, "{first}");
            assert!(!nodes.iter().any(|n| n.value() == Some("No matching shortcuts")), "{first}");
            assert!(press(&mut w, &mut v, Key::F, ctrl).is_empty());
        }
        v.facts.system = System::Windows;
        // Ctrl+F again starts a new search.
        w.frame(0.05, vec![Event::Text("mute".into())], |ui| assert!(v.ui(ui).is_empty()));
        assert!(press(&mut w, &mut v, Key::F, ctrl).is_empty());
        v.facts.system = System::Linux;
        w.frame(0.05, vec![Event::Text("relative mouse".into())], |ui| assert!(v.ui(ui).is_empty()));
        let nodes = w.described(|ui| assert!(v.ui(ui).is_empty()));
        assert_eq!(v.shortcut_filter, "relative mouse");
        assert!(nodes.iter().any(|n| n.value() == Some("No matching shortcuts")));
        assert!(!nodes.iter().any(|n| n.value().is_some_and(|s| s.starts_with("Ctrl+Alt+Shift+"))));
        assert!(press(&mut w, &mut v, Key::Escape, Modifiers::NONE).is_empty());
        assert!(v.shortcut_filter.is_empty() && w.surface.ctx.memory(|m| m.has_focus(me)));
        assert_eq!(v.draft, draft);
        assert!(!v.typing());
        assert_eq!(press(&mut w, &mut v, Key::Escape, Modifiers::NONE), [Action::Close]);
    }

    #[test]
    fn session_shortcuts_page_from_the_keyboard_in_a_narrow_window() {
        let mut w = Window::new(DARK, (360.0, 360.0), 1.5);
        let mut v = view(Place::Input);
        let me = id("shortcuts");
        w.settle(|ui| _ = v.ui(ui));
        w.surface.ctx.memory_mut(|m| m.request_focus(id("controllers")));
        assert!(press(&mut w, &mut v, Key::Tab, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(me)));
        assert!(press(&mut w, &mut v, Key::Space, Modifiers::NONE).is_empty());
        assert!(v.shortcuts_open);
        let search = me.with("search");
        assert!(w.place(search).top() >= w.place(me.with("about")).bottom());
        let mut bottom = w.place(search).bottom();
        for &(usage, ..) in hotkeys::TABLE {
            let row = w.place(me.with(usage));
            assert!(row.top() >= bottom && row.right() <= w.size.0, "{row:?}");
            bottom = row.bottom();
        }
        assert!(bottom > w.size.1);
        w.save("session-shortcuts-narrow");
        for _ in 0..6 {
            assert!(press(&mut w, &mut v, Key::PageDown, Modifiers::NONE).is_empty());
        }
        let last = w.place(me.with(hotkeys::TABLE.last().unwrap().0));
        assert!(last.top() >= 84.0 && last.bottom() <= w.size.1, "{last:?}");
        assert!(w.surface.ctx.memory(|m| m.has_focus(me)));
        assert!(press(&mut w, &mut v, Key::PageUp, Modifiers::NONE).is_empty());
        assert!(w.place(me.with(hotkeys::TABLE.last().unwrap().0)).bottom() > w.size.1);
        assert!(press(&mut w, &mut v, Key::Tab, Modifiers::NONE).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(search)));
        assert!(press(&mut w, &mut v, Key::PageDown, Modifiers::NONE).is_empty());
        assert!(w.place(search).top() < 84.0);
        assert!(press(&mut w, &mut v, Key::F, Modifiers::CTRL | Modifiers::COMMAND).is_empty());
        assert!(w.place(search).top() >= 84.0 && w.place(search).bottom() <= w.size.1);
        assert!(press(&mut w, &mut v, Key::Tab, Modifiers::SHIFT).is_empty());
        assert!(w.surface.ctx.memory(|m| m.has_focus(me)));
        assert!(press(&mut w, &mut v, Key::Enter, Modifiers::NONE).is_empty());
        assert!(!v.shortcuts_open);
        assert!(w.surface.ctx.memory(|m| m.has_focus(me)));
        assert!(w.place(me).top() >= 84.0 && w.place(me).bottom() <= w.size.1);
        assert!(press(&mut w, &mut v, Key::PageDown, Modifiers::CTRL).is_empty());
        assert_eq!(v.place, Place::Sharing);
    }

    #[test]
    fn updates_have_their_switches() {
        let mut w = Window::new(DARK, (880.0, 1400.0), 1.0);
        let mut v = view(Place::General);
        v.facts.updates = crate::update::shown::tests::moments().into_iter().find(|(n, ..)| *n == "new").map(|(_, card, _)| card);
        let on_the_way = |w: &mut Window, v: &mut Settings| {
            let mut out = Vec::new();
            for _ in 0..40 {
                press(w, v, Key::Tab, Modifiers::NONE);
                let mut now = None;
                w.frame(0.05, Vec::new(), |ui| {
                    v.ui(ui);
                    now = ui.memory(|m| m.focused());
                });
                // Not the other places, and nothing that asks a question first.
                if now.is_none_or(|n| w.place(n).left() < SIDE || (v.place == Place::ThisComputer && n != id("from-viewers"))) {
                    continue;
                }
                out.extend(press(w, v, Key::Space, Modifiers::NONE).into_iter().filter(|a| matches!(a, Action::Update(_))));
            }
            out
        };
        let all = on_the_way(&mut w, &mut v);
        assert!(all.contains(&Action::Update(Do::Install)) && all.contains(&Action::Update(Do::Daily(false))), "{all:?}");
        let mut v = view(Place::ThisComputer);
        assert_eq!(on_the_way(&mut w, &mut v), [], "not where Glide doesn't update itself");
        let mut v = view(Place::ThisComputer);
        v.facts.host.as_mut().unwrap().updates = Some(true);
        assert!(on_the_way(&mut w, &mut v).contains(&Action::Update(Do::FromViewers(false))));
    }

    #[test]
    fn identity_pictures() {
        for (name, system) in [("windows", System::Windows), ("linux", System::Linux)] {
            for (place, role) in [(Place::ThisComputer, "host"), (Place::Advanced, "viewer")] {
                let mut v = view(place);
                v.facts.system = system;
                let h = v.facts.host.as_mut().unwrap();
                let text = crate::identity_details::OWN_PROBLEM;
                h.own_identity = Some(text);
                h.viewer_identity = Some(text);
                let mut w = Window::new(LIGHT, (880.0, 1240.0), 1.0);
                let all = w.described(|ui| drop(v.ui(ui)));
                assert!(all.iter().any(|n| n.role() == Role::Label && n.value() == Some(text)));
                w.save(&format!("{name}-own-{role}"));
            }
            for (case, text) in crate::identity_details::tests::pictures("MacBook Pro") {
                let mut v = view(Place::ThisComputer);
                v.facts.system = system;
                let h = v.facts.host.as_mut().unwrap();
                h.firewall = None;
                h.anywhere = None;
                h.paired.truncate(1);
                h.paired[0].identity = Some(text.clone());
                let mut w = Window::new(LIGHT, (840.0, 1100.0), 1.0);
                let all = w.described(|ui| drop(v.ui(ui)));
                assert!(all.iter().any(|n| n.role() == Role::Label && n.value() == Some(&text)));
                w.save(&format!("{name}-host-{case}"));
            }
        }
    }

    /// Pictures of every place, to look at (`GLIDE_UI_SHOTS`).
    #[test]
    fn pictures() {
        let shots = std::env::var_os("GLIDE_UI_SHOTS").is_some();
        let all = [("dark", DARK), ("light", LIGHT)];
        std::thread::scope(|threads| for (name, p) in all {
            for scale in if shots { vec![1.0, 1.5] } else { vec![1.0] } {
                threads.spawn(move || {
                    let show = |what: &str, size: (f32, f32), mut v: Settings| {
                        let mut w = Window::new(p, size, scale);
                        let caption = Caption { parts: vec![Part::Close], active: true, ..Default::default() };
                        w.settle(|ui: &mut Ui| {
                            drop(v.ui(ui));
                            caption.show(ui.ctx());
                        });
                        w.save(&format!("settings-{what}-{name}-{scale}"));
                    };
                    let size = (880.0, 680.0);
                    for (what, place) in [("this", Place::ThisComputer), ("general", Place::General), ("picture", Place::Picture), ("input", Place::Input), ("sharing", Place::Sharing)] {
                        show(what, size, view(place));
                    }
                    let mut v = view(Place::Picture);
                    (v.facts.has444, v.facts.addon_missing) = (false, true);
                    show("addon", size, v);
                    show("advanced", (880.0, 1240.0), view(Place::Advanced));
                    for (what, card, _) in crate::update::shown::tests::moments() {
                        let mut v = view(Place::General);
                        v.facts.updates = Some(card);
                        show(&format!("update-{what}"), (880.0, 1000.0), v);
                    }
                    let mut v = view(Place::Advanced);
                    v.draft.listen_port = "99999".into();
                    v.refused(Field::ListenPort, "The port must be a number from 1 to 65535 (Glide uses 7420).".into());
                    show("wrong", (640.0, 560.0), v);
                    let mut v = view(Place::ThisComputer);
                    let h = v.facts.host.as_mut().unwrap();
                    *h = Host { status: ("This PC can’t be controlled".into(), Tone::Idle), detail: "The switch above is off, so no other computer can see or control this PC. Turn it on to use this PC from another computer.".into(), pairing_note: "Turn on the switch above to pair a computer.".into(), ..Default::default() };
                    show("off", size, v);
                    let mut v = view(Place::ThisComputer);
                    let h = v.facts.host.as_mut().unwrap();
                    h.paired.truncate(1);
                    let a = h.anywhere.as_mut().unwrap();
                    (a.from, a.unseen) = (Some("MacBook Pro".into()), true);
                    show("anywhere-new", (880.0, 900.0), v);
                    let mut v = view(Place::ThisComputer);
                    v.facts.host.as_mut().unwrap().anywhere = Some(Anywhere { gone: Some("MacBook Pro".into()), unseen: true, ..Default::default() });
                    show("anywhere-gone", (880.0, 900.0), v);
                    let mut v = view(Place::ThisComputer);
                    v.facts.host.as_mut().unwrap().anywhere = Some(Anywhere::default());
                    v.link.0 = "meet.example.org".into();
                    v.refused_link(NO_LINK.into());
                    show("anywhere-none", (880.0, 900.0), v);
                    let mut v = view(Place::ThisComputer);
                    let h = v.facts.host.as_mut().unwrap();
                    h.paired.clear();
                    h.pairing_left = Some(95);
                    h.pairing_note = "Open Glide on the other computer, choose this PC, then type the code it shows here.".into();
                    h.firewall = Some(Firewall { text: "Windows Firewall keeps other computers out. Repair allows Glide on private networks.".into(), tone: Tone::Attention, can_repair: true, can_check: true, ..Default::default() });
                    h.updates = Some(true);
                    v.say("Saved. Computers you connect to from now on use it.".into(), false);
                    show("pairing", size, v);
                    for (what, secure) in [
                        ("secure", Secure { allowed: vec![Allowed { key: "a".into(), name: "MacBook Pro".into(), may: "Lock screen and administrator prompts".into() }], head: "Allow another computer".into(), note: "It can then use this PC’s lock screen or answer its administrator prompts. You allow it here at the PC, and Windows asks for an administrator.".into(), can_set_up: true, ..Default::default() }),
                        ("secure-open", Secure { head: "No computer is allowed yet".into(), note: "The set-up window is open.".into(), ..Default::default() }),
                    ] {
                        let mut v = view(Place::ThisComputer);
                        v.facts.host.as_mut().unwrap().secure = Some(secure);
                        show(what, (880.0, 1000.0), v);
                    }
                    let mut v = view(Place::ThisComputer);
                    v.facts.system = System::Linux;
                    let h = v.facts.host.as_mut().unwrap();
                    h.status = ("Other computers may not get through yet".into(), Tone::Attention);
                    h.firewall = Some(Firewall { text: "Let other computers reach Glide from private networks and Tailscale. This is needed once. Copy this command and run it in a terminal:".into(), tone: Tone::Attention, command: Some("for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 fe80::/10 fc00::/7; do\n    sudo ufw allow proto tcp from $net to any port 7422 comment Glide; done".into()), ..Default::default() });
                    show("command", (640.0, 860.0), v);
                });
            }
        });
    }

    #[test]
    fn bitrate_can_change_even_with_one_picture_size() {
        for system in [System::Windows, System::Linux] {
            let mut w = Window::new(DARK, (880.0, 680.0), 1.0);
            let mut v = view(Place::Picture);
            v.facts.system = system;
            v.facts.one_size = true;
            w.settle(|ui| drop(v.ui(ui)));
            let at = w.place(id("bitrate").with(1usize)).center();
            assert_eq!(click(&mut w, &mut v, at), vec![Action::Save]);
            assert_eq!(v.draft.values.bitrate_preset, BitratePreset::LowLatency);
        }
    }

    /// Only where the add-on would help, and it is a way to it, not a change.
    #[test]
    fn the_way_to_a_sharper_picture() {
        for missing in [false, true] {
            let mut w = Window::new(DARK, (880.0, 680.0), 1.0);
            let mut v = view(Place::Picture);
            v.facts.addon_missing = missing;
            let nodes = w.described(|ui| drop(v.ui(ui)));
            assert_eq!(nodes.iter().any(|n| n.label() == Some("Get it: HEVC Video Extensions")), missing);
            if missing {
                let at = w.place(id("addon")).center();
                assert_eq!(click(&mut w, &mut v, at), vec![Action::GetAddon]);
            }
        }
    }

    #[test]
    fn a_change_counts_at_once() {
        let mut w = Window::new(DARK, (880.0, 680.0), 1.0);
        let mut v = view(Place::Input);
        w.settle(|ui| drop(v.ui(ui)));
        let was = v.draft.values.ctrl_as_cmd;
        assert_eq!(click(&mut w, &mut v, pos2(500.0, 118.0)), vec![Action::Save]);
        assert_eq!(v.draft.values.ctrl_as_cmd, !was);
        // The keyboard goes from place to place, and closes.
        v.saved(v.draft.clone(), None);
        press(&mut w, &mut v, Key::Tab, Modifiers::CTRL);
        assert_eq!(v.place, Place::Sharing);
        press(&mut w, &mut v, Key::Tab, Modifiers::CTRL | Modifiers::SHIFT);
        assert_eq!(v.place, Place::Input);
        assert_eq!(press(&mut w, &mut v, Key::Escape, Modifiers::NONE), vec![Action::Close]);
    }

    #[test]
    fn what_is_typed_is_saved_when_done() {
        let mut w = Window::new(DARK, (880.0, 1240.0), 1.0);
        let mut v = view(Place::Advanced);
        w.settle(|ui| drop(v.ui(ui)));
        let at = w.place(id("port"));
        click(&mut w, &mut v, at.center());
        let mut out = Vec::new();
        w.frame(0.05, vec![Event::Text("1".into())], |ui| out.extend(v.ui(ui)));
        assert_eq!((out.len(), v.typing()), (0, true), "not at every letter");
        assert_eq!(press(&mut w, &mut v, Key::Enter, Modifiers::NONE), vec![Action::Save]);
        // Escape puts back what was there, and only then closes.
        assert_eq!(press(&mut w, &mut v, Key::Escape, Modifiers::NONE), vec![]);
        assert!(!v.typing());
        assert_eq!(press(&mut w, &mut v, Key::Escape, Modifiers::NONE), vec![Action::Close]);
        // Going elsewhere saves it too.
        click(&mut w, &mut v, at.center());
        w.frame(0.05, vec![Event::Text("1".into())], |ui| drop(v.ui(ui)));
        assert_eq!(click(&mut w, &mut v, pos2(80.0, 145.0)), vec![Action::Save]);
        assert_ne!(v.place, Place::Advanced);
        // A mistake shows where it is.
        v.refused(Field::ListenPort, "No.".into());
        assert_eq!(v.place, Place::Advanced);
    }

    #[test]
    fn a_server_is_typed_turned_off_and_announced() {
        let mut w = Window::new(DARK, (880.0, 900.0), 1.0);
        let mut v = view(Place::ThisComputer);
        w.settle(|ui| drop(v.ui(ui)));
        let at = w.place(id("anywhere-off"));
        assert_eq!(click(&mut w, &mut v, at.center()), vec![Action::AnywhereOff]);
        let a = v.facts.host.as_mut().unwrap().anywhere.as_mut().unwrap();
        (a.from, a.unseen) = (Some("MacBook Pro".into()), true);
        w.settle(|ui| drop(v.ui(ui)));
        let (seen, no) = (w.place(id("anywhere-seen")), w.place(id("anywhere-no")));
        assert_eq!(click(&mut w, &mut v, seen.center()), vec![Action::AnywhereSeen]);
        assert_eq!(click(&mut w, &mut v, no.center()), vec![Action::AnywhereOff]);
        v.facts.host.as_mut().unwrap().anywhere = Some(Anywhere::default());
        w.settle(|ui| drop(v.ui(ui)));
        let at = w.place(id("anywhere"));
        click(&mut w, &mut v, at.center());
        w.frame(0.05, vec![Event::Text(" https://a.example/#K ".into())], |ui| assert_eq!(v.ui(ui), vec![]));
        assert_eq!(press(&mut w, &mut v, Key::Enter, Modifiers::NONE), vec![Action::Anywhere("https://a.example/#K".into())]);
        // What it shows comes from the file and from what the host says.
        let link = crate::away::link::Link::parse(&format!("https://a.example/#{}", "A".repeat(26))).unwrap();
        let mut a = crate::away::settings::Away { server: Some(link.to_string()), from: Some("Mac".into()), unseen: true, ..Default::default() };
        let ready = crate::ipc::AwayStatus { ready: true, text: "Yes.".into() };
        let shown = Anywhere::of(&a, true, Some(&ready));
        assert_eq!((shown.server.as_deref(), shown.from.as_deref(), shown.unseen), (Some("a.example"), Some("Mac"), true));
        assert_eq!(shown.status, ("Yes.".into(), Tone::Good));
        assert_eq!(Anywhere::of(&a, false, None).status.1, Tone::Idle);
        assert!(shown.news().unwrap().1.contains("a.example"));
        a.off = true;
        assert_eq!(Anywhere::of(&a, true, Some(&ready)), Anywhere::default());
        // Its giver was removed.
        a = crate::away::settings::Away { gone: Some("Mac".into()), ..Default::default() };
        let shown = Anywhere::of(&a, true, None);
        assert!(shown.server.is_none() && shown.news().unwrap().1.contains("“Mac”"));
    }

    #[test]
    fn first_pairing_comes_before_files_and_waits_for_the_host() {
        let mut w = Window::new(DARK, (880.0, 800.0), 1.0);
        let mut v = view(Place::ThisComputer);
        let host = v.facts.host.as_mut().unwrap();
        host.paired.clear();
        host.can_pair = false;
        w.settle(|ui| _ = v.ui(ui));
        let pair = w.place(id("pair"));
        assert!(pair.bottom() < w.place(id("show-files")).top());
        assert!(click(&mut w, &mut v, pair.center()).is_empty());
        v.facts.host.as_mut().unwrap().can_pair = true;
        assert_eq!(click(&mut w, &mut v, pair.center()), [Action::Pairing(true)]);
    }

    #[test]
    fn what_an_organization_sets_stays() {
        let mut w = Window::new(DARK, (880.0, 680.0), 1.0);
        let mut v = view(Place::ThisComputer);
        assert_eq!(click(&mut w, &mut v, pos2(500.0, 118.0)), vec![Action::Allow(false)]);
        v.facts.host.as_mut().unwrap().forced = true;
        assert_eq!(click(&mut w, &mut v, pos2(500.0, 118.0)), vec![]);
        // Files, and who looks at them.
        v.facts.host.as_mut().unwrap().files_open = vec![(7, "MacBook Pro".into())];
        w.settle(|ui| drop(v.ui(ui)));
        let (switch, end) = (w.place(id("show-files")), w.place(id("end-files").with(7u64)));
        assert_eq!(click(&mut w, &mut v, switch.center()), vec![Action::ShowFiles(false)]);
        assert_eq!(click(&mut w, &mut v, end.center()), vec![Action::EndFiles(7)]);
        // Removing one asks first, and Enter says no.
        let at = w.place(id("remove").with("a"));
        assert_eq!(click(&mut w, &mut v, at.center()), vec![]);
        assert!(v.ask.is_some());
        assert_eq!(press(&mut w, &mut v, Key::Enter, Modifiers::NONE), vec![]);
        assert!(v.ask.is_none());
        let mut v = view(Place::Sharing);
        v.facts.usb_disabled = true;
        v.draft.values.usb_redirection = true;
        w.settle(|ui| drop(v.ui(ui)));
        let at = w.place(id("usb"));
        assert_eq!(click(&mut w, &mut v, at.center()), vec![]);
        assert!(v.draft.values.usb_redirection, "kept for when it is allowed again");
    }

    #[test]
    fn firewall_move_shows_even_when_sharing_is_off_and_switch_button_uses_its_label() {
        let mut f = facts();
        let h = f.host.as_mut().unwrap();
        h.allow = false;
        h.firewall = None;
        h.firewall_move = Some("Your previous Glide left Windows Firewall rules behind.".into());
        h.secure = Some(Secure {
            head: "Needs Glide for all users".into(),
            note: "This needs the installer for all users.".into(),
            button: "Switch to Glide for all users…".into(),
            can_set_up: true,
            ..Default::default()
        });
        let mut w = Window::new(DARK, (880.0, 2000.0), 1.0);
        let mut v = Settings::new(f, view(Place::ThisComputer).draft, Place::ThisComputer);
        let all = w.described(|ui| _ = v.ui(ui));
        assert!(all.iter().any(|n| n.role() == Role::Button && n.label() == Some("Switch to Glide for all users…")));
        assert!(all.iter().any(|n| n.role() == Role::Button && n.label() == Some("Move firewall rules from your previous Glide")));
        assert_eq!(invoke(&mut w, &mut v, id("move-firewall")), vec![Action::MoveFirewall]);
        assert_eq!(invoke(&mut w, &mut v, id("set-up-secure")), vec![Action::AllowSecure]);
    }
}

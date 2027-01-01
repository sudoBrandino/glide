//! The main window: the computers this one can control, and what can be done with each. It draws
//! what it is given and says what the user chose ([`Action`]); the window around it
//! (`win::connections` on Windows) does it.

use super::icons::{self, Icon};
use super::surface::keyboard_used;
use super::theme::{Palette, Type, H_CONTROL, R_CARD, R_CONTROL};
use super::widgets::{self as w, Ask, Button, Field as TextField, Kind, MenuItem, MenuResult};
use super::System;
use crate::connections::{Draft, Field, Row, MAX_NAME};
use crate::nearby::Found;
use crate::update::shown::{Do, Shown};
use egui::accesskit::{Live, Role};
use egui::{pos2, vec2, Align2, Color32, Context, Event, EventFilter, Id, Key, Modifiers, Pos2, Rect, Response, ScrollArea, Sense, Stroke, StrokeKind, Ui, WidgetInfo};

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// A list filter changed: set `rows` again.
    Filter,
    Refresh,
    Connect { id: String, view_only: bool },
    Favorite { id: String, on: bool },
    /// Open the form for a saved computer ([`Computers::edit`]).
    Edit(String),
    Duplicate(String),
    /// Keep only the other entry for the same computer (`Row::twin`): ask first, then do it.
    AskCombine(String),
    Combine(String),
    /// Ask first ([`Computers::ask`]), then `Remove` / `Unpair`.
    AskRemove(String),
    Remove(String),
    AskUnpair(String),
    Unpair(String),
    /// Answer with [`Computers::tested`].
    Test { address: String, turn: u64 },
    /// Save the form; answer with [`Computers::saved`] or [`Computers::refused`].
    Save { editing: Option<String>, draft: Draft },
    /// As for Save, then connect to the new entry only if it was saved.
    AddAndConnect(Draft),
    /// Ask a computer that sleeps to wake up.
    Wake(String),
    /// Stop connecting to a computer that is still in `Facts::opening`.
    Cancel(String),
    ThisComputer,
    Settings,
    Organization,
    /// About updates.
    Update(Do),
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Idle,
    Good,
    Attention,
}

/// What the window around the view knows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub identity_path: Option<std::path::PathBuf>,
    pub system: System,
    /// The Glide app's main window, with its places at the left. Otherwise a session's own window.
    pub app: bool,
    /// Whether this computer can be controlled, in the app.
    pub sharing: (String, Tone),
    /// Glide Cloud: what its button says.
    pub organization: Option<String>,
    /// Glide Cloud: who is signed in where.
    pub organization_note: Option<String>,
    pub signed_in: bool,
    /// The organization allows pairing with Macs directly.
    pub pairing_allowed: bool,
    /// Looking for computers now.
    pub refreshing: bool,
    /// Something to know before the window closes.
    pub note: Option<String>,
    /// A session's own window: the computer it is connected to.
    pub in_use: Option<String>,
    /// The app: the computers it is still connecting to.
    pub opening: Vec<String>,
    /// All saved groups, even when the list is filtered.
    pub groups: Vec<String>,
    /// The computers in this network that wait to be paired, while one is being added. None: not looking.
    pub nearby: Option<Vec<Near>>,
    /// The app: something about updates.
    pub update: Option<Shown>,
}

/// A computer that announces itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Near {
    pub found: Found,
    /// The name of the saved computer that it is.
    pub saved: Option<String>,
}

enum Sheet {
    Form(Box<Form>),
    Groups { fresh: bool },
    /// A question with one thing to do, or something to read (no action).
    Ask(Ask<Action>),
}

struct Form {
    identity: Option<String>,
    refresh_identity: f64,
    editing: Option<String>,
    draft: Draft,
    more: bool,
    error: Option<(Field, String)>,
    test: Option<Test>,
    fresh: bool,
    /// A computer nearby was chosen in the last frame: the button is next.
    taken: bool,
    /// It has no address: this computer waits until the other one connects.
    waits: bool,
}

enum Test {
    Running,
    Done(Result<String, String>),
}

#[derive(Default)]
pub struct Computers {
    pub rows: Vec<Row>,
    pub facts: Facts,
    pub search: String,
    pub favorites: bool,
    group: Option<String>,
    /// The selected computer's id.
    pub selected: Option<String>,
    sheet: Option<Sheet>,
    /// The selected computer's menu, and what it opens at.
    menu: Option<Rect>,
    turn: u64,
    /// Bring the selected row into view.
    reveal: bool,
    /// Give the list the keyboard.
    focus_list: bool,
    /// Return focus to the filter once the modal layer has closed.
    focus_group: bool,
    search_keys: SearchKeys,
    /// What was typed on the list just now, to find a name by it.
    typed: (String, f64),
}

#[derive(Default)]
struct SearchKeys {
    /// Both windows handle Filter after the whole batch of input, possibly several egui passes.
    filtering: bool,
    /// Return came with the edit, before set_rows.
    submit: bool,
    /// An arrow key chose this computer. An automatic selection isn't a choice.
    chosen: Option<String>,
}

const SIDE: f32 = 224.0;
const PAD: f32 = 32.0;
const ROW: f32 = 60.0;
/// Where a row's words begin, after its dot.
const WORDS: f32 = 42.0;

fn is_org(r: &Row) -> bool {
    r.id.starts_with(crate::cloud::viewer::ROW_PREFIX)
}
fn is_tailscale(r: &Row) -> bool {
    r.id.starts_with(crate::tailscale::TS_ROW_PREFIX)
}
fn is_saved(r: &Row) -> bool {
    !is_org(r) && !is_tailscale(r)
}

fn id(s: &'static str) -> Id {
    Id::NULL.with(("computers", s))
}

fn row_id(row: &str) -> Id {
    Id::NULL.with(("computer", row))
}

/// "Used 2 hours ago", "Used on 11/2/2026", "Never used".
fn last_used(s: &str) -> String {
    match s {
        "Never" => "Never used".into(),
        s if s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' => format!("Used on {}", crate::dates::day(s)),
        s => {
            let mut c = s.chars();
            format!("Used {}", c.next().map(|f| f.to_lowercase().chain(c).collect::<String>()).unwrap_or_default())
        }
    }
}

impl Computers {
    fn local_setup(&self) -> bool {
        self.facts.app && self.facts.pairing_allowed && self.facts.organization.is_none() && self.facts.organization_note.is_none()
    }

    pub fn new(facts: Facts) -> Computers {
        Computers { facts, focus_list: true, reveal: true, ..Default::default() }
    }

    /// Show these rows. Selects `prefer` if it is among them, else what was selected, else the one
    /// in use, else the first.
    pub fn set_rows(&mut self, mut rows: Vec<Row>, prefer: Option<String>) {
        // Both platforms have applied search and Favorites. Discovery and organization
        // headings can share a saved group's name, but aren't members of that group.
        if let Some(group) = &self.group {
            rows.retain(|r| is_saved(r) && r.group.eq_ignore_ascii_case(group));
        }
        let has = |id: &String| rows.iter().any(|r| r.id == *id);
        let before = self.selected.take();
        let moved = prefer.is_some();
        self.selected = prefer.filter(has).or_else(|| before.clone().filter(has)).or_else(|| rows.iter().find(|r| r.active).or(rows.first()).map(|r| r.id.clone()));
        self.reveal |= moved || self.selected != before;
        // A later refresh mustn't turn an unanswered or ambiguous search into a connection,
        // or substitute another computer before the next frame.
        if self.search_keys.submit && (rows.len() != 1 || (!self.search_keys.filtering && rows != self.rows)) {
            self.search_keys.submit = false;
        }
        self.search_keys.filtering = false;
        self.rows = rows;
    }

    pub fn row(&self, id: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.id == id)
    }

    fn current(&self) -> Option<&Row> {
        self.selected.as_deref().and_then(|id| self.row(id))
    }

    /// The form for a saved computer (`editing`), or a new one.
    pub fn edit(&mut self, editing: Option<String>, draft: Draft) {
        let more = editing.is_some() && (!draft.group.is_empty() || draft.accept_incoming || draft.open_when_called || draft.favorite);
        let waits = editing.is_some() && draft.address.trim().is_empty() && self.facts.system == System::Windows;
        self.sheet = Some(Sheet::Form(Box::new(Form { identity: None, refresh_identity: 0.0, editing, draft, more, error: None, test: None, fresh: true, taken: false, waits })));
    }

    /// A computer is being added now, so computers nearby are of use.
    pub fn adding(&self) -> bool {
        matches!(&self.sheet, Some(Sheet::Form(f)) if f.editing.is_none())
    }

    /// Ask before `then`. Escape and the button that has the keyboard both say no.
    pub fn ask(&mut self, title: String, text: String, button: &str, then: Action) {
        self.sheet = Some(Sheet::Ask(Ask { title, text, button: button.into(), danger: true, then: Some(then) }));
    }

    /// Something went wrong, or is good to know.
    pub fn tell(&mut self, title: &str, text: String) {
        self.sheet = Some(Sheet::Ask(Ask { title: title.into(), text, button: "OK".into(), danger: false, then: None }));
    }

    pub fn tested(&mut self, turn: u64, result: Result<String, String>) {
        if let Some(Sheet::Form(f)) = &mut self.sheet {
            // An answer about an address that has been changed since says nothing.
            if turn == self.turn && matches!(f.test, Some(Test::Running)) {
                f.test = Some(Test::Done(result));
            }
        }
    }

    pub fn refused(&mut self, field: Field, why: String) {
        if let Some(Sheet::Form(f)) = &mut self.sheet {
            f.more |= field == Field::Group;
            f.error = Some((field, why));
            f.fresh = true;
        }
    }

    pub fn saved(&mut self) {
        self.sheet = None;
        self.focus_list = true;
    }

    /// Show everything again.
    pub fn clear_filters(&mut self) {
        self.search.clear();
        self.favorites = false;
        self.group = None;
        self.search_keys = SearchKeys::default();
    }

    /// Draws the window and returns what the user chose.
    pub fn ui(&mut self, ui: &mut Ui) -> Vec<Action> {
        let mut out = Vec::new();
        let ctx = ui.ctx().clone();
        let c = Palette::of(&ctx);
        let win = ctx.content_rect();
        ui.painter().rect_filled(win, 0.0, c.bg);
        self.menus(&ctx, &mut out);
        let search_key = if self.menu.is_none() && self.sheet.is_none() { self.keys(&ctx, &mut out) } else { None };
        let side = if self.facts.app && win.width() >= 700.0 { SIDE } else { 0.0 };
        if side > 0.0 {
            self.sidebar(ui, Rect::from_min_size(win.min, vec2(side, win.height())), &mut out);
        }
        self.content(ui, Rect::from_min_max(pos2(win.left() + side, win.top()), win.max), side == 0.0, &mut out);
        self.sheets(&ctx, &mut out);
        self.finish_search(&ctx, search_key, &mut out);
        out
    }

    // -----------------------------------------------------------------------------------------
    // Keyboard

    fn finish_search(&mut self, ctx: &Context, key: Option<Key>, out: &mut Vec<Action>) {
        if key == Some(Key::Escape) {
            if self.search.is_empty() {
                out.push(Action::Close);
            } else {
                self.search.clear();
                if !out.contains(&Action::Filter) {
                    out.push(Action::Filter);
                }
            }
        }
        if out.contains(&Action::Filter) {
            self.search_keys = SearchKeys { filtering: true, ..Default::default() };
        }
        if self.search_keys.filtering {
            // A click or a shortcut in the same batch still refers to the previous list.
            out.retain(|a| !matches!(a, Action::Connect { .. }));
        }
        if self.sheet.is_some() || self.menu.is_some() || !ctx.memory(|m| m.has_focus(id("search"))) || !ctx.input(|i| i.focused) || w::field_menu_open(ctx) {
            self.search_keys.submit = false;
            self.search_keys.chosen = None;
            return;
        }
        let submit = std::mem::take(&mut self.search_keys.submit) || key == Some(Key::Enter);
        if !submit || out.iter().any(|a| *a != Action::Filter) {
            return;
        }
        if self.search_keys.filtering {
            self.search_keys.submit = true;
            return;
        }
        let Some(r) = self.current() else { return };
        let intended = match &self.search_keys.chosen {
            Some(chosen) => r.id == *chosen,
            None => !self.search.trim().is_empty() && self.rows.len() == 1,
        };
        if intended {
            self.connect(r, false, out);
        }
    }

    /// Take Return and Escape before the field can lose focus, but apply them after it has
    /// processed any text that arrived with the key.
    fn keys(&mut self, ctx: &Context, out: &mut Vec<Action>) -> Option<Key> {
        if w::field_menu_open(ctx) {
            return None;
        }
        let typing = ctx.memory(|m| m.focused()) == Some(id("search"));
        let on_list = self.current().is_some_and(|r| ctx.memory(|m| m.focused()) == Some(row_id(&r.id)));
        let hit = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let alt = |k: Key| hit(Modifiers::ALT, k);
        if hit(Modifiers::COMMAND, Key::F) || alt(Key::S) {
            self.focus_list = false;
            self.search_keys.chosen = None;
            self.search_keys.submit = false;
            ctx.memory_mut(|m| m.request_focus(id("search")));
            w::select_all(ctx, id("search"), &self.search);
            return None;
        }
        if hit(Modifiers::COMMAND, Key::N) || alt(Key::A) {
            self.edit(None, Draft::new_default());
            return None;
        }
        if hit(Modifiers::NONE, Key::F5) || alt(Key::R) {
            out.push(Action::Refresh);
        }
        if alt(Key::F) {
            self.favorites = !self.favorites;
            out.push(Action::Filter);
        }
        if alt(Key::L) {
            self.clear_filters();
            out.push(Action::Filter);
        }
        if self.facts.app && alt(Key::H) {
            out.push(Action::ThisComputer);
        }
        if self.facts.organization.is_some() && (alt(Key::I) || alt(Key::O)) {
            out.push(Action::Organization);
        }
        if hit(Modifiers::NONE, Key::Escape) {
            // egui can drop focus on Escape before the field's first focus lock takes effect.
            if typing || ctx.memory(|m| m.had_focus_last_frame(id("search"))) {
                ctx.memory_mut(|m| m.request_focus(id("search")));
                return Some(Key::Escape);
            }
            out.push(Action::Close);
        }
        if typing && hit(Modifiers::NONE, Key::Enter) {
            return Some(Key::Enter);
        }
        let connect = alt(Key::C) || alt(Key::W) || (on_list && hit(Modifiers::NONE, Key::Enter));
        let view_only = alt(Key::V);
        if let Some(r) = self.current().cloned() {
            if connect {
                self.connect(&r, false, out);
            }
            if view_only {
                self.connect(&r, true, out);
            }
            if alt(Key::T) && is_saved(&r) {
                out.push(Action::Favorite { id: r.id.clone(), on: !r.favorite });
            }
            if alt(Key::M) && !self.menu_items(&r).is_empty() {
                let at = ctx.data(|d| d.get_temp::<Rect>(id("more"))).unwrap_or(ctx.content_rect());
                self.menu = Some(at);
            }
            if on_list && (hit(Modifiers::NONE, Key::Menu) || hit(Modifiers::SHIFT, Key::F10)) && !self.menu_items(&r).is_empty() {
                self.menu = ctx.data(|d| d.get_temp::<Rect>(id("more")));
            }
            if on_list && is_saved(&r) {
                if hit(Modifiers::NONE, Key::Delete) {
                    out.push(Action::AskRemove(r.id.clone()));
                }
                if hit(Modifiers::NONE, Key::F2) {
                    out.push(Action::Edit(r.id.clone()));
                }
            }
        }
        if !(on_list || typing) || self.rows.is_empty() || self.search_keys.filtering {
            return None;
        }
        let now = self.rows.iter().position(|r| Some(&r.id) == self.selected.as_ref()).unwrap_or(0);
        let last = self.rows.len() - 1;
        let mut to = now;
        if hit(Modifiers::NONE, Key::ArrowDown) {
            to = (now + 1).min(last);
        }
        if hit(Modifiers::NONE, Key::ArrowUp) {
            to = now.saturating_sub(1);
        }
        if on_list {
            for (k, target) in [(Key::Home, 0), (Key::End, last), (Key::PageDown, (now + 6).min(last)), (Key::PageUp, now.saturating_sub(6))] {
                if hit(Modifiers::NONE, k) {
                    to = target;
                }
            }
            // Typing a name goes to it.
            let (text, time) = ctx.input(|i| (i.events.iter().filter_map(|e| if let Event::Text(t) = e { Some(t.as_str()) } else { None }).collect::<String>(), i.time));
            if !text.trim().is_empty() {
                if time - self.typed.1 > 1.0 {
                    self.typed.0.clear();
                }
                self.typed = (std::mem::take(&mut self.typed.0) + &text.to_lowercase(), time);
                let starts = |r: &Row| r.name.to_lowercase().starts_with(&self.typed.0);
                if let Some(i) = self.rows.iter().position(starts) {
                    to = i;
                }
            }
        }
        if to != now {
            self.selected = Some(self.rows[to].id.clone());
            self.reveal = true;
            if on_list {
                ctx.memory_mut(|m| m.request_focus(row_id(&self.rows[to].id)));
            } else {
                self.search_keys.chosen = self.selected.clone();
            }
        }
        None
    }

    fn connect(&self, r: &Row, view_only: bool, out: &mut Vec<Action>) {
        let starting = !r.active && self.facts.opening.contains(&r.id);
        if r.supported && !starting && (!view_only || is_org(r)) {
            out.push(Action::Connect { id: r.id.clone(), view_only });
        }
    }

    // -----------------------------------------------------------------------------------------
    // Sidebar

    fn sidebar(&mut self, ui: &mut Ui, r: Rect, out: &mut Vec<Action>) {
        let c = Palette::of(ui.ctx());
        w::sidebar(ui, r);
        let p = ui.painter();
        icons::mark(p, Rect::from_center_size(pos2(r.left() + 35.0, r.top() + w::TITLE), vec2(30.0, 30.0)), &c);
        w::text(p, pos2(r.left() + 58.0, r.top() + w::TITLE), Align2::LEFT_CENTER, "Glide", Type::Wordmark, c.text);

        let mut y = r.top() + 94.0;
        let mut place = |ui: &Ui, name: &str, key: &'static str, icon: Icon, here: bool| {
            let at = Rect::from_min_size(pos2(r.left() + 12.0, y), vec2(r.width() - 24.0, w::NAV));
            y += 42.0;
            w::nav(ui, id(key), at, name, icon, here).clicked()
        };
        place(ui, "Computers", "nav-computers", icons::COMPUTERS, true);
        if let Some(name) = &self.facts.organization {
            if place(ui, name, "nav-org", icons::ORGANIZATION, false) {
                out.push(Action::Organization);
            }
        }

        // Both are settings, so they stand together, away from the page that is shown here.
        let at = Rect::from_min_size(pos2(r.left() + 12.0, r.bottom() - 12.0 - w::NAV), vec2(r.width() - 24.0, w::NAV));
        // Whether this computer can be controlled: always in sight, one click from its settings.
        let (text, tone) = &self.facts.sharing;
        let about = (!text.is_empty()).then(|| w::wrapped_rows(ui.painter(), text, Type::Caption, c.muted, at.width() - 48.0, 2));
        let high = w::NAV + about.as_ref().map_or(0.0, |g| g.size().y + 4.0);
        let this = Rect::from_min_size(pos2(at.left(), at.top() - 4.0 - high), vec2(at.width(), high));
        if w::nav(ui, id("nav-this"), this, "This computer", icons::THIS_COMPUTER, false).clicked() {
            out.push(Action::ThisComputer);
        }
        if let Some(about) = about {
            w::described(ui, id("nav-this"), text);
            ui.painter().galley(pos2(this.left() + 40.0, this.top() + w::NAV - 6.0), about, c.muted);
            let mid = pos2(this.right() - 16.0, this.top() + w::NAV / 2.0);
            match tone {
                Tone::Idle => icons::ring(ui.painter(), mid, 4.0, c.faint),
                Tone::Good => icons::dot(ui.painter(), mid, 4.0, c.success),
                Tone::Attention => icons::dot(ui.painter(), mid, 4.0, c.warning),
            }
        }
        if w::nav(ui, id("nav-settings"), at, "Settings", icons::SETTINGS, false).clicked() {
            out.push(Action::Settings);
        }
    }

    // -----------------------------------------------------------------------------------------
    // The list

    fn content(&mut self, ui: &mut Ui, area: Rect, narrow: bool, out: &mut Vec<Action>) {
        let c = Palette::of(ui.ctx());
        let pad = if area.width() < 560.0 { 20.0 } else { PAD };
        let width = (area.width() - 2.0 * pad).min(920.0);
        let left = area.left() + ((area.width() - width) / 2.0).max(pad).round();
        let right = left + width;
        let filtered = self.favorites || self.group.is_some() || !self.search.trim().is_empty();
        let nothing = self.rows.is_empty() && !filtered;

        // Title and actions.
        let y = area.top() + w::TITLE;
        let title = w::heading(ui, id("title"), pos2(left, y), Align2::LEFT_CENTER, "Computers", Type::Title);
        let mut x = right;
        // Placed from the right, and shown from the left, which is how Tab goes through them.
        let mut place = |width: f32, gap: f32| {
            let at = Rect::from_min_size(pos2(x - width, y - H_CONTROL / 2.0), vec2(width, H_CONTROL));
            x -= width + gap;
            at
        };
        let add = Button::new("Add computer", Kind::Secondary).icon(icons::PLUS);
        let add_at = (!nothing).then(|| place(add.width(ui.painter()), 8.0));
        let refresh_at = place(H_CONTROL, 4.0);
        // Without the sidebar, its places are here.
        let mut small = Vec::new();
        if narrow && self.facts.app {
            small.push((place(H_CONTROL, 4.0), "small-this", icons::THIS_COMPUTER, "This computer", Action::ThisComputer));
        }
        if let Some(name) = self.facts.organization.as_ref().filter(|_| narrow) {
            small.push((place(H_CONTROL, 4.0), "small-org", icons::ORGANIZATION, name, Action::Organization));
        }
        for (at, key, icon, name, action) in small.into_iter().rev().filter(|s| s.0.left() > title.right()) {
            if w::icon_button(ui, id(key), at, Some(icon), name, true, false).clicked() {
                out.push(action);
            }
        }
        let busy = self.facts.refreshing;
        if w::icon_button(ui, id("refresh"), refresh_at, Some(icons::REFRESH), if busy { "Looking for computers…" } else { "Look for computers again (F5)" }, !busy, false).clicked() {
            out.push(Action::Refresh);
        }
        if add_at.is_some_and(|at| add.show(ui, id("add"), at).clicked()) {
            self.edit(None, Draft::new_default());
        }
        // Something about updates, above everything else.
        let mut below = area.top() + 80.0;
        if let Some(s) = &self.facts.update {
            let (h, chosen) = super::updates::banner(ui, id("update"), pos2(left, below + 4.0), width, s);
            out.extend(chosen.map(Action::Update));
            below += h + 12.0;
        }
        if nothing {
            self.first(ui, Rect::from_min_max(pos2(left, below), pos2(right, area.bottom())), out);
            return;
        }

        // Search, saved group and favorites.
        let y = below + 8.0;
        let chip = "Favorites";
        let chip_w = 40.0 + w::line(ui.painter(), chip, Type::Label, c.text, 200.0).size().x + 14.0;
        let groups = self.group.is_some() || !self.facts.groups.is_empty();
        let group_width = (width * 0.26).clamp(116.0, 184.0);
        let group_right = right - chip_w - 8.0;
        let field_right = if groups { group_right - group_width - 8.0 } else { group_right };
        let field = Rect::from_min_max(pos2(left, y), pos2(field_right, y + H_CONTROL));
        let clear = !self.search.is_empty();
        let hint = if field.width() < 290.0 { "Search computers" } else { "Search by name, address or group" };
        let e = TextField { value: &mut self.search, hint, name: "Search computers", limit: 511, icon: Some(icons::SEARCH), error: false, trailing: if clear { 22.0 } else { 0.0 } }.show(ui, id("search"), field);
        if e.changed() {
            out.push(Action::Filter);
        }
        if clear {
            let at = Rect::from_center_size(pos2(field.right() - 18.0, field.center().y), vec2(26.0, 26.0));
            if w::icon_button(ui, id("clear"), at, Some(icons::CLOSE), "Clear the search", true, false).clicked() {
                self.search.clear();
                e.request_focus();
                out.push(Action::Filter);
            }
        }
        let focus_group = std::mem::take(&mut self.focus_group);
        if groups {
            let at = Rect::from_min_size(pos2(group_right - group_width, y), vec2(group_width, H_CONTROL));
            let label = self.group.as_ref().map(|g| format!("Group: {g}"));
            let button = match &label {
                Some(label) => Button::new(label, Kind::Secondary),
                None => Button::new("All groups", Kind::Secondary).icon(icons::CHEVRON_DOWN),
            }.show(ui, id("group-filter"), at);
            w::described(ui, button.id, "Filter by saved group");
            w::tooltip(ui, &button, label.as_deref().unwrap_or("Filter by saved group"));
            if focus_group {
                button.request_focus();
            }
            if button.clicked() {
                self.sheet = Some(Sheet::Groups { fresh: true });
            }
        }
        if toggle(ui, id("favorites"), Rect::from_min_max(pos2(right - chip_w, y), pos2(right, y + H_CONTROL)), chip, self.favorites).clicked() {
            self.favorites = !self.favorites;
            out.push(Action::Filter);
        }

        // What the selected computer needs, at the bottom.
        let hint = self.hint();
        let foot = match &hint {
            Some((text, _)) => {
                let h = hint_height(ui, text, width);
                let at = Rect::from_min_size(pos2(left, area.bottom() - h - 20.0), vec2(width, h));
                hint_bar(ui, at, text, hint.as_ref().is_some_and(|h| h.1));
                h + 32.0
            }
            None => 0.0,
        };

        let list = Rect::from_min_max(pos2(left, y + H_CONTROL + 14.0), pos2(right, area.bottom() - foot));
        if self.rows.is_empty() {
            let (title, text) = if self.group.is_some() {
                ("No computer matches", "Try another group or clear the filters.")
            } else if self.search.trim().is_empty() {
                ("No favorites yet", "Choose the star on a computer to keep it here and at the top of the list.")
            } else {
                ("No computer matches", "Try another name, address or group.")
            };
            let mid = pos2(list.center().x, list.top() + (list.height() * 0.36).min(180.0));
            icons::SEARCH.draw(ui.painter(), mid - vec2(0.0, 40.0), 30.0, c.faint);
            w::heading(ui, id("none"), mid, Align2::CENTER_CENTER, title, Type::Heading);
            w::words(ui, id("none-text"), mid + vec2(0.0, 27.0), Align2::CENTER_CENTER, text, Type::Body, c.muted, list.width());
            // Said while somebody types in the search.
            ui.ctx().accesskit_node_builder(id("none"), |n| n.set_live(Live::Polite));
            let b = Button::new("Show all computers", Kind::Secondary);
            let bw = b.width(ui.painter());
            if b.show(ui, id("show-all"), Rect::from_center_size(mid + vec2(0.0, 70.0), vec2(bw, H_CONTROL))).clicked() {
                self.clear_filters();
                out.push(Action::Filter);
            }
            return;
        }
        // All of the page scrolls, with the bar at the window's edge.
        self.list(ui, Rect::from_x_y_ranges(area.x_range(), list.y_range()), left..=right, out);
    }

    fn list(&mut self, ui: &mut Ui, area: Rect, column: std::ops::RangeInclusive<f32>, out: &mut Vec<Action>) {
        let c = Palette::of(ui.ctx());
        let list_id = id("list");
        // The rows are one stop for Tab; the arrow keys move in it.
        let rows = std::mem::take(&mut self.rows);
        let mut groups: Vec<(&str, Vec<&Row>)> = Vec::new();
        for r in &rows {
            match groups.last_mut() {
                Some((g, v)) if g.eq_ignore_ascii_case(&r.group) => v.push(r),
                _ => groups.push((&r.group, vec![r])),
            }
        }
        let titled = groups.len() > 1 || groups.first().is_some_and(|g| !g.0.is_empty());
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("list").max_rect(area));
        child.shrink_clip_rect(area);
        ScrollArea::vertical().id_salt("rows").auto_shrink(false).show(&mut child, |ui| {
            let top = ui.cursor().min;
            let (left, right) = (*column.start(), *column.end());
            let mut y = top.y + 1.0;
            for (name, rows) in &groups {
                if titled {
                    let name = if name.is_empty() { "Saved computers" } else { name };
                    w::heading(ui, list_id.with(name), pos2(left + 2.0, y + 13.0), Align2::LEFT_CENTER, name, Type::Group);
                    y += 30.0;
                }
                let card = Rect::from_min_max(pos2(left, y), pos2(right, y + ROW * rows.len() as f32));
                ui.painter().rect(card, R_CARD, c.surface, Stroke::new(1.0, c.border), StrokeKind::Outside);
                for (i, r) in rows.iter().enumerate() {
                    let at = Rect::from_min_size(pos2(left, y), vec2(right - left, ROW));
                    y += ROW;
                    let round = egui::CornerRadius { nw: if i == 0 { 12 } else { 0 }, ne: if i == 0 { 12 } else { 0 }, sw: if i + 1 == rows.len() { 12 } else { 0 }, se: if i + 1 == rows.len() { 12 } else { 0 } };
                    self.row_ui(ui, at, round, r, out);
                    // None beside the selected one, which has its own edge.
                    let chosen = |r: &Row| self.selected.as_ref() == Some(&r.id);
                    if i > 0 && (c.contrast || !(chosen(r) || chosen(rows[i - 1]))) {
                        ui.painter().hline(left + WORDS..=right - 16.0, at.top(), Stroke::new(1.0, c.border.gamma_multiply(if c.contrast { 1.0 } else { 0.7 })));
                    }
                }
                y += 18.0;
            }
            ui.allocate_rect(Rect::from_min_max(top, pos2(area.right(), y)), Sense::hover());
        });
        ui.ctx().accesskit_node_builder(list_id, |n| {
            n.set_role(Role::List);
            n.set_label("Computers");
        });
        self.rows = rows;
        self.focus_list = false;
    }

    fn row_ui(&mut self, ui: &mut Ui, at: Rect, round: egui::CornerRadius, r: &Row, out: &mut Vec<Action>) {
        let c = Palette::of(ui.ctx());
        let me = row_id(&r.id);
        let selected = self.selected.as_ref() == Some(&r.id);
        if selected && std::mem::take(&mut self.reveal) {
            ui.scroll_to_rect(at.expand2(vec2(0.0, 40.0)), None);
        }
        // A session that is still connecting (or again) has its window already.
        let opening = self.facts.opening.contains(&r.id);
        let open = self.facts.app && is_saved(r) && r.active && !opening;
        let sense = if selected { Sense::click() } else { Sense::CLICK };
        let resp = ui.interact(at, me, sense);
        let (aside, tone) = if opening { ("Connecting…".to_string(), Tone::Attention) } else { aside(r, open, self.facts.app) };
        let spoken = [r.name.as_str(), &r.address, if r.favorite { "Favorite" } else { "" }, &r.status, if r.status.trim_end_matches(" yet").ends_with(aside.trim_end_matches(" yet")) { "" } else { &aside }].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
        resp.widget_info(|| WidgetInfo::selected(Role::ListItem, r.supported, selected, &spoken));
        if selected {
            ui.memory_mut(|m| m.set_focus_lock_filter(me, EventFilter { vertical_arrows: true, ..Default::default() }));
            if self.focus_list && self.sheet.is_none() {
                resp.request_focus();
            }
        }
        if resp.is_pointer_button_down_on() && !selected || resp.clicked() || resp.secondary_clicked() {
            self.selected = Some(r.id.clone());
            ui.memory_mut(|m| m.request_focus(me));
        }
        if resp.double_clicked() {
            self.connect(r, false, out);
        }

        // The pointer is on it, or on one of its buttons.
        let over = ui.rect_contains_pointer(at) && self.menu.is_none();
        let hover = w::ease(ui.ctx(), me.with("hover"), over);
        let picked = w::ease(ui.ctx(), me.with("selected"), selected);
        let p = ui.painter();
        // What is selected is raised, with an edge of its own: not only another color.
        if !c.contrast {
            p.rect_filled(at, round, c.subtle.gamma_multiply(0.7 * hover * (1.0 - picked)));
            p.rect(at.shrink(4.0), R_CONTROL, if c.dark { c.elevated } else { c.subtle }.gamma_multiply(picked), Stroke::new(1.0, c.border_strong.gamma_multiply(0.6 * picked)), StrokeKind::Inside);
        }
        let ring = resp.has_focus() && keyboard_used(ui.ctx());
        if c.contrast && (selected || over) {
            p.rect_stroke(at.shrink(2.0), 8.0, Stroke::new(if selected { 2.0 } else { 1.0 }, c.accent), StrokeKind::Inside);
        }

        // Filled: green while it can be reached, gray while it is offline, small when nobody knows.
        // A ring: not paired yet. The words at the right say the same.
        let mid = pos2(at.left() + 23.0, at.center().y);
        let ink = if r.active || r.online == Some(true) { c.success } else if c.contrast && r.online.is_none() { c.text } else { c.faint };
        if !r.paired && !is_org(r) && r.online != Some(false) {
            icons::ring(p, mid, 4.5, ink);
        } else {
            icons::dot(p, mid, if r.active || r.online.is_some() { 4.0 } else { 2.5 }, ink);
        }

        // What to do with it: in sight on every row that can be used, blue on the selected one, only
        // words on the others until the pointer comes.
        let shown = w::ease(ui.ctx(), me.with("buttons"), over || selected);
        let items = !self.menu_items(r).is_empty();
        let center = at.center().y;
        let label = if opening {
            "Cancel"
        } else if open {
            "Show window"
        } else if !r.paired && !is_org(r) {
            "Pair"
        } else {
            "Connect"
        };
        // One that is offline can still be tried.
        let act = r.supported;
        let kind = if selected && !opening { Kind::Primary } else if selected || over { Kind::Secondary } else { Kind::Quiet };
        let button = Button::new(label, kind).enabled(self.facts.in_use.as_ref() != Some(&r.id));
        let compact = at.width() < 430.0;
        let edge = at.right() - 12.0;
        let more_at = Rect::from_min_size(pos2(edge - 32.0, center - 16.0), vec2(32.0, 32.0));
        let button_right = edge - 36.0;
        let bw = button.width(p).max(92.0);
        let button_at = Rect::from_min_size(pos2(button_right - bw, center - 16.0), vec2(bw, 32.0));
        if act {
            let mut buttons = ui.new_child(egui::UiBuilder::new().id_salt(me.with("act")).max_rect(at));
            if r.online == Some(false) && !opening && !open {
                buttons.multiply_opacity(0.65 + 0.35 * shown);
            }
            if button.show(&buttons, me.with("connect"), button_at).clicked() {
                self.selected = Some(r.id.clone());
                if opening {
                    out.push(Action::Cancel(r.id.clone()));
                } else {
                    self.connect(r, false, out);
                }
            }
            // Read on its own when the keyboard moves there.
            let of = match label {
                "Cancel" => format!("Cancel connecting to {}", r.name),
                "Show window" => format!("Show window of {}", r.name),
                "Pair" => format!("Pair with {}", r.name),
                _ => format!("Connect to {}", r.name),
            };
            w::spoken(ui, me.with("connect"), of);
        }
        if items {
            if selected {
                ui.data_mut(|d| d.insert_temp(id("more"), more_at));
            }
            let mut quiet = ui.new_child(egui::UiBuilder::new().id_salt(me.with("fade")).max_rect(at));
            quiet.multiply_opacity(0.75 + 0.25 * shown);
            if w::icon_button(&quiet, me.with("more"), more_at, None, "More", true, selected && self.menu == Some(more_at)).clicked() {
                self.selected = Some(r.id.clone());
                self.menu = Some(more_at);
            }
            w::spoken(ui, me.with("more"), format!("More for {}", r.name));
        }
        if resp.secondary_clicked() && items {
            let at = resp.interact_pointer_pos().unwrap_or(at.center());
            self.menu = Some(Rect::from_min_size(at, vec2(0.0, 0.0)));
        }
        let x = if act { button_at.left() - 16.0 } else { button_right - 12.0 };

        // Words.
        let p = ui.painter();
        let left = at.left() + WORDS;
        let mut name_right = x;
        if !compact {
            let ink = match tone {
                Tone::Idle => c.faint,
                Tone::Good => c.success,
                Tone::Attention => c.muted,
            };
            let a = w::text_in(p, pos2(x, center), Align2::RIGHT_CENTER, &aside, Type::Caption, if c.contrast { c.text } else { ink }, (x - left) * 0.5);
            name_right = a.left() - 16.0;
            if opening {
                w::spinner(ui, pos2(a.left() - 15.0, center), 6.5, if c.contrast { c.text } else { c.muted });
                name_right -= 22.0;
            }
        }
        let name = w::text_in(p, pos2(left, center - 10.0), Align2::LEFT_CENTER, &r.name, Type::Strong, if r.supported && (r.online != Some(false) || selected) { c.text } else { c.muted }, name_right - left - 20.0);
        if r.favorite {
            icons::star(p, pos2(name.right() + 12.0, center - 10.5), 14.0, star(&c));
        }
        let line = r.system.map(|s| format!("{} · {s}", r.address)).unwrap_or_else(|| r.address.clone());
        w::text_in(p, pos2(left, center + 11.0), Align2::LEFT_CENTER, &line, Type::Body, c.muted, name_right - left);
        if ring {
            ui.painter().rect_stroke(at.shrink(3.0), 9.0, Stroke::new(2.0, if c.contrast { c.text } else { c.accent_ink }), StrokeKind::Inside);
        }
    }

    /// What the selected computer needs before it can be used, and whether that is a problem.
    fn hint(&self) -> Option<(String, bool)> {
        if let Some(n) = &self.facts.note {
            return Some((n.clone(), false));
        }
        let r = self.current()?;
        if is_org(r) {
            return self.facts.organization_note.clone().map(|n| (n, false));
        }
        if !r.supported {
            return Some((format!("{}: {}.", r.name, r.status), false));
        }
        if !r.paired {
            return Some(if self.facts.pairing_allowed {
                ("On the other computer, open This computer and choose Pair a computer (Pair New Viewer on a Mac). Then choose Pair here.".into(), false)
            } else {
                (crate::net::PAIRING_DISABLED.into(), true)
            });
        }
        None
    }

    /// No computers at all: how to start.
    fn first(&mut self, ui: &mut Ui, area: Rect, out: &mut Vec<Action>) {
        let c = Palette::of(ui.ctx());
        let cloud = self.facts.organization_note.is_some();
        let setup = self.local_setup();
        let (title, text) = if setup {
            ("Connect two computers", "Open Glide on both computers. Set up the one you want to control, then add it on the other computer.")
        } else if cloud && self.facts.signed_in {
            ("No computers available", "Your organization’s computers show up here.")
        } else if cloud && !self.facts.app {
            ("No computers yet", "Sign in to see your organization’s computers.")
        } else {
            ("Add your first computer", "Enter a computer’s address to control it from here. Computers on your Tailscale network show up by themselves.")
        };
        let tw = area.width().min(400.0);
        let lines = wrap(ui, text, tw);
        // In a short window (especially with an update above), keep the actions in sight.
        let below = 38.0 + 20.0 * lines.len() as f32 + 22.0 + H_CONTROL;
        let room = area.height() - below;
        let mid = pos2(area.center().x, area.top() + (area.height() * 0.40).min(room - 12.0).clamp(8.0, 260.0));
        if mid.y - area.top() >= 120.0 {
            picture(ui, mid - vec2(0.0, 72.0), &c);
        }
        w::heading(ui, id("first"), mid + vec2(0.0, 12.0), Align2::CENTER_CENTER, title, Type::Title);
        let mut y = mid.y + 38.0;
        let top = y;
        for l in lines {
            w::text(ui.painter(), pos2(mid.x, y + 9.0), Align2::CENTER_CENTER, &l, Type::Body, c.muted);
            y += 20.0;
        }
        let at = Rect::from_x_y_ranges(mid.x - tw / 2.0..=mid.x + tw / 2.0, top..=y);
        ui.interact(at, id("first-text"), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
        y += 22.0;
        let (label, icon) = if cloud && self.facts.signed_in { ("Look again", icons::REFRESH) } else if cloud && !self.facts.app { ("Sign in", icons::ORGANIZATION) } else { ("Add computer", icons::PLUS) };
        let b = Button::new(label, Kind::Primary).icon(icon);
        let bw = b.width(ui.painter());
        let host = Button::new("Set up this computer", Kind::Secondary).icon(icons::THIS_COMPUTER);
        let extra = if setup { host.width(ui.painter()) + 10.0 } else { 0.0 };
        let x = (mid.x - (bw + extra) / 2.0).round();
        let r = b.show(ui, id("add"), Rect::from_min_size(pos2(x, y), vec2(bw, H_CONTROL)));
        if setup && host.show(ui, id("first-host"), Rect::from_min_size(pos2(x + bw + 10.0, y), vec2(extra - 10.0, H_CONTROL))).clicked() {
            out.push(Action::ThisComputer);
        }
        if self.focus_list && self.sheet.is_none() {
            r.request_focus();
            self.focus_list = false;
        }
        if r.clicked() {
            match label {
                "Look again" => out.push(Action::Refresh),
                "Sign in" => out.push(Action::Organization),
                _ => self.edit(None, Draft::new_default()),
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Menus and sheets

    fn menu_items(&self, r: &Row) -> Vec<MenuItem<Action>> {
        let id = || r.id.clone();
        let item = |icon, label, keys, action| MenuItem { icon, label, keys, danger: false, apart: false, about: "", action };
        // Where both are, each says what it does.
        let both = r.paired && !is_org(r) && is_saved(r);
        let mut v = Vec::new();
        if is_org(r) && r.supported {
            v.push(item(icons::EYE, "View only", "", Action::Connect { id: id(), view_only: true }));
        }
        if r.wakes && r.online != Some(true) && !r.active {
            v.push(item(icons::POWER, "Wake", "", Action::Wake(id())));
        }
        if is_saved(r) {
            v.push(item(icons::STAR, if r.favorite { "Take out of favorites" } else { "Favorite" }, "Alt+T", Action::Favorite { id: id(), on: !r.favorite }));
            v.push(item(icons::EDIT, "Edit…", "F2", Action::Edit(id())));
            v.push(item(icons::COPY, "Duplicate", "", Action::Duplicate(id())));
            if r.twin.is_some() {
                v.push(MenuItem { about: "In the list twice: keeps one entry", ..item(icons::COMBINE, "Combine…", "", Action::AskCombine(id())) });
            }
        }
        if r.paired && !is_org(r) {
            v.push(MenuItem { apart: is_saved(r), about: if both { "Stays in the list, without its pairing" } else { "" }, ..item(icons::UNPAIR, "Unpair…", "", Action::AskUnpair(id())) });
        }
        if is_saved(r) {
            v.push(MenuItem { danger: true, apart: !r.paired, about: if both { "Takes it out of the list" } else { "" }, ..item(icons::REMOVE, "Remove…", "Delete", Action::AskRemove(id())) });
        }
        v
    }

    fn menus(&mut self, ctx: &Context, out: &mut Vec<Action>) {
        let Some(at) = self.menu else { return };
        // The list can change under an open menu; it always means the computer it shows.
        let Some((items, name)) = self.current().map(|r| (self.menu_items(r), format!("More for {}", r.name))).filter(|v| !v.0.is_empty()) else {
            self.menu = None;
            return;
        };
        let result = w::menu(ctx, id("row-menu"), &name, at, &items);
        if !matches!(result, MenuResult::Open) {
            self.menu = None;
            self.focus_list = true;
        }
        if let MenuResult::Chosen(a) = result {
            out.push(a);
        }
    }

    fn sheets(&mut self, ctx: &Context, out: &mut Vec<Action>) {
        let Some(mut sheet) = self.sheet.take() else { return };
        let close = match &mut sheet {
            Sheet::Groups { fresh } => self.group_picker(ctx, std::mem::take(fresh), out),
            Sheet::Ask(a) => {
                let (close, chosen) = a.show(ctx, id("ask"));
                out.extend(chosen);
                close
            }
            Sheet::Form(f) => {
                let close = self.form(ctx, f, out);
                if close {
                    w::sheet_closed(ctx, id("form"));
                }
                close
            }
        };
        if close {
            self.focus_group = matches!(sheet, Sheet::Groups { .. });
            self.focus_list = !self.focus_group;
            ctx.request_repaint();
        } else {
            self.sheet = Some(sheet);
        }
    }

    fn group_picker(&mut self, ctx: &Context, fresh: bool, out: &mut Vec<Action>) -> bool {
        let me = id("groups");
        let title = "Filter by saved group";
        let choices = |ui: &mut Ui, r: Rect| {
            let c = Palette::of(ctx);
            w::heading(ui, me.with("title"), pos2(r.left(), r.top() + 11.0), Align2::LEFT_CENTER, title, Type::Heading);
            let mut y = r.top() + 42.0;
            let mut chosen = None;
            for (i, group) in self.facts.groups.iter().enumerate() {
                let selected = self.group.as_ref().is_some_and(|g| g.eq_ignore_ascii_case(group));
                // Names may differ only at the end. Keep the full choice visible.
                let text = w::wrapped_rows(ui.painter(), group, Type::Label, if selected { c.on_accent } else { c.text }, r.width() - 24.0, usize::MAX);
                let at = Rect::from_min_size(pos2(r.left(), y), vec2(r.width(), H_CONTROL.max(text.size().y + 12.0)));
                let b = Button::new("", if selected { Kind::Primary } else { Kind::Secondary }).show(ui, me.with(("group", group)), at);
                ui.painter().galley(at.center() - text.size() * 0.5, text, c.text);
                w::spoken(ui, b.id, format!("Show group {group}"));
                if selected {
                    w::described(ui, b.id, "Selected");
                }
                if fresh && (i == 0 || selected) {
                    b.request_focus();
                }
                if b.clicked() {
                    chosen = Some(group.clone());
                }
                y = at.bottom() + 6.0;
            }
            (y - r.top(), chosen)
        };
        let (chosen, buttons) = w::sheet(ctx, me, 420.0, title, choices, |_| vec![
            (me.with("cancel"), Button::new("Cancel", Kind::Secondary)),
            (me.with("clear"), Button::new("Clear group filter", Kind::Secondary)),
        ]);
        if fresh && self.facts.groups.is_empty() {
            buttons[1].request_focus();
        }
        let cancel = buttons[0].clicked() || ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        if !cancel && chosen.is_none() && !buttons[1].clicked() {
            return false;
        }
        if !cancel && self.group != chosen {
            self.group = chosen;
            out.push(Action::Filter);
        }
        w::sheet_closed(ctx, me);
        true
    }

    /// Returns whether to close it.
    fn form(&mut self, ctx: &Context, f: &mut Form, out: &mut Vec<Action>) -> bool {
        let me = id("form");
        let (fresh, editing) = (std::mem::take(&mut f.fresh), f.editing.is_some());
        let taken = std::mem::take(&mut f.taken);
        let title = if f.editing.is_some() { "Edit computer" } else { "Add a computer" };
        let (groups, system) = (self.facts.groups.clone(), self.facts.system);
        let nearby = self.facts.nearby.clone().filter(|_| f.editing.is_none());
        let offer_connect = !editing && self.local_setup();
        let fields = |ui: &mut Ui, r: Rect| {
            let c = Palette::of(ctx);
            w::heading(ui, me.with("title"), pos2(r.left(), r.top() + 11.0), Align2::LEFT_CENTER, title, Type::Heading);
            let mut y = r.top() + 42.0;
            // Reverse connect is for Windows only so far.
            let listens = system == System::Windows;
            let wrong = |f: &Form, x: Field| f.error.as_ref().filter(|e| e.0 == x).map(|e| e.1.clone());
            let label = |ui: &Ui, y: f32, s: &str| {
                w::text(ui.painter(), pos2(r.left(), y + 8.0), Align2::LEFT_CENTER, s, Type::Label, c.text);
            };
            let note = |ui: &Ui, key: &'static str, y: f32, s: &str, ink: Color32| w::paragraph(ui, me.with(key), pos2(r.left(), y), s, Type::Caption, ink, r.width());

            if offer_connect && !f.waits {
                y += note(ui, "pair-help", y, "On the other computer, open This computer in Glide and allow control. Choose Pair a computer (Pair New Viewer on a Mac).", c.muted) + 14.0;
            }
            if let Some(nearby) = nearby {
                label(ui, y, "Computers nearby");
                y += 24.0;
                for n in &nearby {
                    let at = Rect::from_min_size(pos2(r.left(), y), vec2(r.width(), NEAR));
                    if near(ui, me.with(("near", &n.found.id)), at, n).clicked() {
                        self.turn += 1;
                        (f.draft.name, f.draft.address) = (n.found.name.clone(), n.found.address());
                        (f.test, f.error, f.taken, f.waits) = (None, None, true, false);
                        ctx.request_repaint();
                    }
                    y += NEAR + 6.0;
                }
                if nearby.is_empty() {
                    // As high as one computer, so that nothing moves when the first one comes.
                    let text = "Looking on this network… Choose the other computer when it appears, or type its address below.";
                    note(ui, "nearby-note", y + 2.0, text, c.faint);
                    y += NEAR + 6.0;
                }
                y += 10.0;
            }

            // The address, with a way to try it. Or none, when the other computer is the one that connects.
            label(ui, y, "Address");
            let other = if f.waits { "Enter an address" } else { "It connects to this PC instead" };
            if listens && link(ui, me.with("waits"), pos2(r.right(), y + 8.0), other).clicked() {
                self.turn += 1;
                (f.waits, f.test, f.error, f.fresh) = (!f.waits, None, None, f.waits);
                ctx.request_repaint();
            }
            y += 24.0;
            let mut address = None;
            if f.waits {
                let text = format!("Glide waits until the other computer connects to this PC. {}", system.reverse_help());
                y += note(ui, "waits-note", y, &text, c.muted) + 16.0;
            } else {
                let at = Rect::from_min_size(pos2(r.left(), y), vec2(r.width(), H_CONTROL));
                let bad = wrong(f, Field::Address);
                let trying = matches!(f.test, Some(Test::Running));
                let test = Button::new(if trying { "Testing…" } else { "Test" }, Kind::Quiet).enabled(!trying && !f.draft.address.trim().is_empty());
                let tw = test.width(ui.painter());
                let field = TextField { value: &mut f.draft.address, hint: "studio.local, 192.168.1.20 or a Tailscale name", name: "Address of the computer", limit: 255, icon: None, error: bad.is_some(), trailing: tw }.show(ui, me.with("address"), at);
                if field.changed() {
                    self.turn += 1;
                    f.test = None;
                    f.error = None;
                }
                if test.show(ui, me.with("test"), Rect::from_min_max(pos2(at.right() - tw - 4.0, at.top() + 4.0), at.max - vec2(4.0, 4.0))).clicked() {
                    self.turn += 1;
                    f.test = Some(Test::Running);
                    out.push(Action::Test { address: f.draft.address.clone(), turn: self.turn });
                }
                w::spoken(ui, me.with("test"), if trying { "Testing the address" } else { "Test the address" });
                y += H_CONTROL + 6.0;
                y += match (&bad, &f.test) {
                    (Some(e), _) => note(ui, "address-error", y, e, c.danger),
                    (_, Some(Test::Done(Ok(s)))) => note(ui, "test-result", y, s, c.success),
                    (_, Some(Test::Done(Err(s)))) => note(ui, "test-result", y, s, c.warning),
                    _ if f.draft.address.trim().is_empty() => note(ui, "address-note", y, "Glide on the other computer shows it under This computer.", c.faint),
                    _ => note(ui, "address-note", y, "Test checks that Glide answers there.", c.faint),
                } + 14.0;
                address = Some(field);
            }

            label(ui, y, "Name (optional)");
            y += 24.0;
            let bad = wrong(f, Field::Name);
            let hint = if f.draft.address.trim().is_empty() { "Studio computer" } else { f.draft.address.trim() }.to_string();
            let at = Rect::from_min_size(pos2(r.left(), y), vec2(r.width(), H_CONTROL));
            let name = TextField { value: &mut f.draft.name, hint: &hint, name: "Name", limit: MAX_NAME, icon: None, error: bad.is_some(), trailing: 0.0 }.show(ui, me.with("name"), at);
            y += H_CONTROL;
            if let Some(e) = &bad {
                y += 6.0 + note(ui, "name-error", y + 6.0, e, c.danger);
            }
            y += 16.0;

            // The rest works as it is for almost everyone.
            let at = Rect::from_min_size(pos2(r.left() - 8.0, y), vec2(126.0, 30.0));
            if disclosure(ui, me.with("more"), at, "More options", f.more).clicked() {
                f.more = !f.more;
            }
            y += 30.0;
            let mut group = None;
            if f.more {
                y += 10.0;
                label(ui, y, "Group");
                y += 24.0;
                let bad = wrong(f, Field::Group);
                let at = Rect::from_min_size(pos2(r.left(), y), vec2(r.width(), H_CONTROL));
                let g = TextField { value: &mut f.draft.group, hint: "None", name: "Group", limit: MAX_NAME, icon: None, error: bad.is_some(), trailing: 0.0 }.show(ui, me.with("group"), at);
                group = Some(g);
                y += H_CONTROL;
                if let Some(e) = &bad {
                    y += 6.0 + note(ui, "group-error", y + 6.0, e, c.danger);
                }
                // The groups there are, one click away.
                let others: Vec<&String> = groups.iter().filter(|g| !g.eq_ignore_ascii_case(f.draft.group.trim())).collect();
                if !others.is_empty() {
                    y += 8.0;
                    let mut x = r.left();
                    let mut pick = None;
                    for g in others.into_iter().take(12) {
                        let cw = w::line(ui.painter(), g, Type::Caption, c.text, 160.0).size().x + 22.0;
                        if x + cw > r.right() {
                            x = r.left();
                            y += 32.0;
                        }
                        if chip(ui, me.with(("group", g)), Rect::from_min_size(pos2(x, y), vec2(cw, 26.0)), g).clicked() {
                            pick = Some(g.clone());
                        }
                        x += cw + 6.0;
                    }
                    if let Some(g) = pick {
                        f.draft.group = g;
                    }
                    y += 26.0;
                }
                y += 18.0;
                y += w::switch(ui, me.with("favorite"), pos2(r.left(), y), r.width(), "Favorite", if listens { "Listed first, here and in the tray menu." } else { "Listed first." }, &mut f.draft.favorite, true).1 + 14.0;
                if listens {
                    // Without an address it is the only way.
                    if !f.waits {
                        y += w::switch(ui, me.with("accept"), pos2(r.left(), y), r.width(), "Let the other computer connect to this PC", system.reverse_help(), &mut f.draft.accept_incoming, true).1 + 14.0;
                    }
                    let accept = f.draft.accept_incoming || f.waits;
                    let mut auto = f.draft.open_when_called && accept;
                    let (changed, h) = w::switch(ui, me.with("auto"), pos2(r.left(), y), r.width(), "Open without asking when it connects", "Otherwise a notification asks first.", &mut auto, accept);
                    if changed {
                        f.draft.open_when_called = auto;
                    }
                    y += h;
                }
                if let (Some(id), Some(path)) = (&f.editing, &self.facts.identity_path) {
                    let now = ctx.input(|i| i.time);
                    if now >= f.refresh_identity {
                        f.identity = crate::identity_details::viewer(id, &f.draft.name, path);
                        f.refresh_identity = now + 1.0;
                    }
                    ctx.request_repaint_after(std::time::Duration::from_secs_f64(f.refresh_identity - now));
                }
                if let Some(identity) = &f.identity {
                    if listens { y += 14.0; }
                    y += note(ui, "identity", y, identity, c.muted);
                }
            }
            let ready = f.waits || !f.draft.address.trim().is_empty();

            // The first field, or the one that is wrong.
            let to: &Response = match (&f.error, &group) {
                (Some((Field::Name, _)), _) => &name,
                (Some((Field::Group, _)), Some(g)) => g,
                _ => address.as_ref().unwrap_or(&name),
            };
            if fresh {
                to.request_focus();
                w::select_all(ctx, to.id, if to.id == name.id { &f.draft.name } else { &f.draft.address });
            }
            let in_field = [address.as_ref(), Some(&name), group.as_ref()].into_iter().flatten().any(|e| e.has_focus() || e.lost_focus());
            (y - r.top(), (ready, in_field, offer_connect && !f.waits))
        };
        let ((_, in_field, connect), b) = w::sheet(ctx, me, 460.0, title, fields, |(ready, _, connect)| {
            let mut buttons = vec![(me.with("cancel"), Button::new("Cancel", Kind::Secondary))];
            if *connect {
                buttons.push((me.with("only"), Button::new("Add only", Kind::Secondary).enabled(*ready)));
            }
            let label = if *connect { "Add and connect" } else if editing { "Save" } else { "Add computer" };
            buttons.push((me.with("save"), Button::new(label, Kind::Primary).enabled(*ready)));
            buttons
        });
        let primary = b.last().unwrap();
        if taken {
            primary.request_focus();
        }
        let mut close = b[0].clicked();
        let only = connect && b[1].clicked();
        let save = only || primary.clicked() || in_field && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        close |= ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        if save && !close {
            let mut draft = f.draft.clone();
            if f.waits {
                draft.address.clear();
            }
            draft.open_when_called &= f.waits || draft.accept_incoming;
            // Enter gets here without one.
            if draft.address.trim().is_empty() && !f.waits {
                (f.error, f.fresh) = (Some((Field::Address, "Enter the computer’s address.".into())), true);
                ctx.request_repaint();
            } else if connect && !only {
                out.push(Action::AddAndConnect(draft));
            } else {
                out.push(Action::Save { editing: f.editing.clone(), draft });
            }
        }
        close
    }
}

fn star(c: &Palette) -> Color32 {
    if c.contrast {
        c.text
    } else if c.dark {
        c.warning
    } else {
        Color32::from_rgb(0xE0, 0x8A, 0x00)
    }
}

/// The text at the right of a row.
fn aside(r: &Row, open: bool, app: bool) -> (String, Tone) {
    if open {
        ("Window open".into(), Tone::Good)
    } else if r.active && !app {
        ("In use now".into(), Tone::Good)
    } else if is_org(r) || !r.supported {
        (r.status.clone(), Tone::Idle)
    } else if r.online == Some(false) {
        ("Offline".into(), Tone::Idle)
    } else if !r.paired {
        ("Not paired yet".into(), Tone::Attention)
    } else if is_tailscale(r) {
        ("Found on Tailscale".into(), Tone::Idle)
    } else {
        (last_used(&r.last_used), Tone::Idle)
    }
}

/// The favorites filter.
fn toggle(ui: &Ui, me: Id, at: Rect, name: &str, on: bool) -> Response {
    let c = Palette::of(ui.ctx());
    let r = ui.interact(at, me, Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Switch, true, on, "Show favorites only"));
    let hover = w::ease(ui.ctx(), me.with("hover"), r.hovered());
    let t = w::ease(ui.ctx(), me.with("on"), on);
    let p = ui.painter();
    p.rect(at, R_CONTROL, c.surface.lerp_to_gamma(c.subtle, hover).lerp_to_gamma(c.elevated, t), Stroke::new(1.0, c.border.lerp_to_gamma(c.border_strong, hover).lerp_to_gamma(if c.contrast { c.accent } else { c.border_strong }, t)), StrokeKind::Inside);
    let mid = pos2(at.left() + 20.0, at.center().y);
    let ink = c.muted.lerp_to_gamma(c.text, hover.max(t));
    if on {
        icons::star(p, mid, 15.0, star(&c));
    } else {
        icons::STAR.draw(p, mid, 16.0, ink);
    }
    w::text(p, pos2(at.left() + 36.0, at.center().y), Align2::LEFT_CENTER, name, Type::Label, ink);
    w::focus_ring(ui, &r, at, R_CONTROL);
    r
}

fn chip(ui: &Ui, me: Id, at: Rect, name: &str) -> Response {
    let c = Palette::of(ui.ctx());
    let r = ui.interact(at, me, Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    let hover = w::ease(ui.ctx(), me.with("hover"), r.hovered());
    ui.painter().rect(at, 13.0, c.subtle.lerp_to_gamma(c.elevated, hover), Stroke::new(1.0, c.border), StrokeKind::Inside);
    w::text_in(ui.painter(), at.center(), Align2::CENTER_CENTER, name, Type::Caption, c.muted.lerp_to_gamma(c.text, hover), at.width() - 12.0);
    w::focus_ring(ui, &r, at, 13.0);
    r
}

const NEAR: f32 = 48.0;

/// A computer that waits to be paired: a click fills in the form.
fn near(ui: &Ui, me: Id, at: Rect, n: &Near) -> Response {
    let c = Palette::of(ui.ctx());
    let new = n.saved.is_none();
    let r = ui.interact(at, me, if new { Sense::click() } else { Sense::hover() });
    let what = match &n.saved {
        Some(s) => format!("Already in your list as “{s}”"),
        None => [n.found.system().unwrap_or_default(), &n.found.host].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "),
    };
    r.widget_info(|| WidgetInfo::labeled(Role::Button, new, format!("{}, {what}", n.found.name)));
    let hover = w::ease(ui.ctx(), me.with("hover"), new && r.hovered());
    let p = ui.painter();
    p.rect(at, R_CONTROL, c.surface.lerp_to_gamma(c.subtle, hover), Stroke::new(1.0, c.border.lerp_to_gamma(if c.contrast { c.accent } else { c.border_strong }, hover)), StrokeKind::Inside);
    let ink = if !new { c.faint } else { c.muted };
    icons::DESKTOP.draw(p, pos2(at.left() + 24.0, at.center().y), 20.0, ink);
    let width = at.width() - 48.0 - 36.0;
    w::text_in(p, pos2(at.left() + 46.0, at.top() + 16.0), Align2::LEFT_CENTER, &n.found.name, Type::Label, if new { c.text } else { c.muted }, width);
    w::text_in(p, pos2(at.left() + 46.0, at.top() + 33.0), Align2::LEFT_CENTER, &what, Type::Caption, c.muted, width);
    if new {
        icons::PLUS.draw(p, pos2(at.right() - 20.0, at.center().y), 16.0, c.muted.lerp_to_gamma(c.text, hover));
    }
    w::focus_ring(ui, &r, at, R_CONTROL);
    r
}

/// Another way to do it, as words that end at `right`.
fn link(ui: &Ui, me: Id, right: Pos2, name: &str) -> Response {
    let c = Palette::of(ui.ctx());
    let size = w::line(ui.painter(), name, Type::Caption, c.text, f32::INFINITY).size();
    let at = Align2::RIGHT_CENTER.anchor_size(right, vec2(size.x, 22.0));
    let r = ui.interact(at.expand2(vec2(4.0, 1.0)), me, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    let ink = if c.contrast { c.text } else { c.accent_ink };
    w::text(ui.painter(), right, Align2::RIGHT_CENTER, name, Type::Caption, ink);
    if r.hovered() || c.contrast {
        ui.painter().hline(at.x_range(), right.y + size.y / 2.0, Stroke::new(1.0, ink));
    }
    w::focus_ring(ui, &r, at.expand2(vec2(4.0, 1.0)), 4.0);
    r
}

fn disclosure(ui: &Ui, me: Id, at: Rect, name: &str, open: bool) -> Response {
    let c = Palette::of(ui.ctx());
    let r = ui.interact(at, me, Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, open, name));
    ui.ctx().accesskit_node_builder(me, |n| n.set_expanded(open));
    let hover = w::ease(ui.ctx(), me.with("hover"), r.hovered());
    ui.painter().rect_filled(at, R_CONTROL, c.elevated.gamma_multiply(0.7 * hover));
    let ink = c.muted.lerp_to_gamma(c.text, hover);
    if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }.draw(ui.painter(), pos2(at.left() + 16.0, at.center().y), 16.0, ink);
    w::text(ui.painter(), pos2(at.left() + 28.0, at.center().y), Align2::LEFT_CENTER, name, Type::Label, ink);
    w::focus_ring(ui, &r, at, R_CONTROL);
    r
}

fn hint_height(ui: &Ui, text: &str, width: f32) -> f32 {
    22.0 + 19.0 * wrap(ui, text, width - 58.0).len() as f32
}

fn hint_bar(ui: &Ui, at: Rect, text: &str, problem: bool) {
    let c = Palette::of(ui.ctx());
    let ink = if problem { c.warning } else { c.muted };
    ui.painter().rect(at, R_CONTROL, c.surface, Stroke::new(1.0, c.border), StrokeKind::Inside);
    icons::INFO.draw(ui.painter(), pos2(at.left() + 22.0, at.top() + 20.5), 18.0, if c.contrast { c.text } else { ink });
    for (i, l) in wrap(ui, text, at.width() - 58.0).iter().enumerate() {
        w::text(ui.painter(), pos2(at.left() + 42.0, at.top() + 20.5 + 19.0 * i as f32), Align2::LEFT_CENTER, l, Type::Body, c.text);
    }
    ui.interact(at, id("hint"), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Status, true, text));
}

/// `text` in lines no wider than `width`.
fn wrap(ui: &Ui, text: &str, width: f32) -> Vec<String> {
    let wide = |s: &str| w::line(ui.painter(), s, Type::Body, Color32::WHITE, f32::INFINITY).size().x;
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let longer = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if !line.is_empty() && wide(&longer) > width {
            out.push(std::mem::replace(&mut line, word.to_string()));
        } else {
            line = longer;
        }
    }
    out.push(line);
    out
}

/// Two screens, one showing the other: what Glide does.
fn picture(ui: &Ui, mid: Pos2, c: &Palette) {
    let p = ui.painter();
    let screen = |r: Rect, edge: Color32, fill: Color32| {
        p.rect(r, 9.0, fill, Stroke::new(2.0, edge), StrokeKind::Inside);
    };
    let back = Rect::from_center_size(mid + vec2(22.0, -10.0), vec2(116.0, 76.0));
    let front = Rect::from_center_size(mid + vec2(-26.0, 12.0), vec2(116.0, 76.0));
    screen(back, c.accent_ink.gamma_multiply(if c.contrast { 1.0 } else { 0.75 }), if c.contrast { c.bg } else { c.accent_muted });
    screen(front, c.border_strong, c.surface);
    for (i, w) in [44.0, 64.0, 30.0].into_iter().enumerate() {
        let at = front.min + vec2(16.0, 19.0 + 15.0 * i as f32);
        p.rect_filled(Rect::from_min_size(at, vec2(w, 5.0)), 2.5, if i == 1 { c.accent_ink } else { c.border_strong });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::caption::{Caption, Part};
    use crate::ui::surface::shot::Window;
    use crate::ui::theme::{Contrast, DARK, LIGHT};

    fn row(id: &str, name: &str, address: &str) -> Row {
        Row { id: id.into(), name: name.into(), address: address.into(), group: String::new(), status: "Paired".into(), paired: true, last_used: "2 hours ago".into(), active: false, favorite: false, supported: true, online: None, wakes: false, system: None, twin: None }
    }

    fn rows() -> Vec<Row> {
        let ts = crate::tailscale::TS_ROW_PREFIX;
        vec![
            Row { favorite: true, active: true, online: Some(true), last_used: "Just now".into(), ..row("a", "Studio Mac", "studio.example.ts.net") },
            Row { online: Some(true), ..row("b", "MacBook Pro", "192.168.1.20") },
            Row { online: Some(false), last_used: "2026-11-02".into(), ..row("c", "Render Mac mini with a name that goes on for longer than there is room for", "render-01.example.ts.net:7421") },
            Row { group: "Office".into(), paired: false, status: "Not paired".into(), last_used: "Never".into(), ..row("d", "Front desk", "10.0.4.18") },
            Row { group: "Office".into(), last_used: "Yesterday".into(), ..row("e", "\u{5de5}\u{4f5c}\u{5ba4} Mac \u{b9e5} \u{30de}\u{30c3}\u{30af}", "mac-tokyo.local") },
            Row { group: "Office".into(), last_used: "3 days ago".into(), ..row("f", "\u{645}\u{643}\u{62a}\u{628} Mac (\u{5de}\u{5e9}\u{5e8}\u{5d3} 12)", "mac-dubai.local") },
            Row { group: "Tailscale".into(), online: Some(true), paired: false, status: "Online on Tailscale".into(), ..row(&format!("{ts}g"), "Edit bay", "edit-bay.example.ts.net") },
            Row { group: "Tailscale".into(), online: Some(false), supported: false, paired: false, status: "Offline on Tailscale".into(), ..row(&format!("{ts}h"), "Old iMac", "imac.example.ts.net") },
        ]
    }

    /// What an ordinary list looks like.
    fn everyday() -> Vec<Row> {
        let ts = crate::tailscale::TS_ROW_PREFIX;
        vec![
            Row { favorite: true, active: true, online: Some(true), last_used: "Just now".into(), system: Some("Mac"), ..row("a", "Studio", "studio.example.ts.net") },
            Row { online: Some(true), last_used: "Yesterday".into(), system: Some("Windows"), ..row("b", "Workstation", "192.168.1.31") },
            Row { online: Some(false), last_used: "3 days ago".into(), system: Some("Mac"), ..row("c", "MacBook Pro", "192.168.1.45") },
            Row { group: "Office".into(), online: Some(true), last_used: "2 hours ago".into(), system: Some("Linux"), ..row("d", "Front desk", "10.0.4.18") },
            Row { group: "Office".into(), paired: false, status: "Not paired".into(), last_used: "Never".into(), ..row("e", "Meeting room", "10.0.4.21") },
            Row { group: "Tailscale".into(), online: Some(true), paired: false, status: "Online on Tailscale".into(), system: Some("Windows"), ..row(&format!("{ts}g"), "Edit bay", "edit-bay.example.ts.net") },
        ]
    }

    fn updates() -> Vec<(&'static str, Shown)> {
        crate::update::shown::tests::moments().into_iter().filter_map(|(name, _, banner)| Some((name, banner?))).collect()
    }

    fn facts() -> Facts {
        Facts { app: true, sharing: ("This PC can be controlled".into(), Tone::Good), pairing_allowed: true, groups: vec!["Office".into(), "Home".into()], ..Default::default() }
    }

    fn view() -> Computers {
        let mut v = Computers::new(facts());
        v.set_rows(rows(), None);
        v
    }

    fn nearby() -> Vec<Near> {
        let mut l = crate::nearby::List::default();
        l.add("Workshop PC", "workshop.local", None, 7421);
        l.add("Studio Mac", "studio.local", None, 7420);
        l.0.into_iter().zip([None, Some("Studio Mac".into())]).map(|(found, saved)| Near { found, saved }).collect()
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    fn press(w: &mut Window, v: &mut Computers, events: Vec<Event>) -> Vec<Action> {
        let mut out = Vec::new();
        w.frame(0.05, events, |ui| out.extend(v.ui(ui)));
        w.settle(|ui| out.extend(v.ui(ui)));
        out
    }

    fn click(at: Pos2, button: egui::PointerButton) -> Vec<Vec<Event>> {
        let b = |pressed| Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE };
        vec![vec![Event::PointerMoved(at)], vec![b(true)], vec![b(false)]]
    }

    #[test]
    fn identity_pictures() {
        for (name, system) in [("windows", System::Windows), ("linux", System::Linux)] {
            for (case, text) in crate::identity_details::tests::pictures("Studio") {
                let mut v = view();
                v.facts.system = system;
                v.edit(Some("a".into()), Draft { name: "Studio".into(), address: "studio.local".into(), ..Default::default() });
                let Some(Sheet::Form(f)) = &mut v.sheet else { panic!() };
                f.identity = Some(text.clone());
                let mut w = Window::new(DARK, (900.0, 1000.0), 1.0);
                let collapsed = w.described(|ui| drop(v.ui(ui)));
                assert!(!collapsed.iter().any(|n| n.value() == Some(&text)));
                let Some(Sheet::Form(f)) = &mut v.sheet else { panic!() };
                f.more = true;
                let all = w.described(|ui| drop(v.ui(ui)));
                assert!(all.iter().any(|n| n.role() == Role::Label && n.value() == Some(&text)));
                w.save(&format!("{name}-edit-{case}"));
            }
        }
    }

    /// Pictures of every state, to look at (`GLIDE_UI_SHOTS`).
    #[test]
    fn pictures() {
        let shots = std::env::var_os("GLIDE_UI_SHOTS").is_some();
        let high = Palette::contrast(Contrast {
            window: Color32::BLACK,
            text: Color32::WHITE,
            disabled: Color32::from_rgb(0x3f, 0xf2, 0x3f),
            highlight: Color32::from_rgb(0x1a, 0xeb, 0xff),
            highlight_text: Color32::BLACK,
            link: Color32::from_rgb(0xff, 0xff, 0x00),
        });
        let all = if shots { vec![("dark", DARK), ("light", LIGHT), ("contrast", high)] } else { vec![("dark", DARK)] };
        for (name, p) in all {
            let scales: &[f32] = if shots && name != "contrast" { &[1.0, 1.25, 1.5, 2.0] } else { &[1.0] };
            std::thread::scope(|threads| for &scale in scales {
                threads.spawn(move || {
                let show = |what: &str, size: (f32, f32), mut v: Computers, steps: Vec<Vec<Event>>| {
                    if scale != 1.0 && scale != 1.5 && what != "list" && what != "names" {
                        return;
                    }
                    // Only some, while working on one.
                    if std::env::var("GLIDE_UI_ONLY").is_ok_and(|o| !format!("{what}-{name}-{scale}").contains(&o)) {
                        return;
                    }
                    let mut w = Window::new(p, size, scale);
                    let caption = Caption { parts: vec![Part::Minimize, Part::Maximize, Part::Close], active: true, ..Default::default() };
                    let mut ui = |ui: &mut Ui| {
                        drop(v.ui(ui));
                        caption.show(ui.ctx());
                    };
                    w.settle(&mut ui);
                    for s in steps {
                        w.frame(0.05, s, &mut ui);
                    }
                    w.settle(&mut ui);
                    w.save(&format!("computers-{what}-{name}-{scale}"));
                };
                let size = (960.0, 640.0);
                show("names", size, view(), vec![vec![Event::PointerMoved(pos2(600.0, 270.0))]]);
                let mut v = view();
                v.facts.opening = vec!["b".into()];
                v.set_rows(everyday(), None);
                show("list", size, v, vec![vec![Event::PointerMoved(pos2(600.0, 340.0))]]);
                show("keyboard", size, view(), vec![vec![key(Key::ArrowDown, Modifiers::NONE)], vec![key(Key::End, Modifiers::NONE)]]);
                show("menu", size, view(), click(pos2(480.0, 180.0), egui::PointerButton::Secondary));
                // Every entry the menu can have.
                for (what, size) in [("menu-all", size), ("menu-all-small", (640.0, 480.0))] {
                    let mut v = view();
                    let mut rows = v.rows.clone();
                    let r = rows.iter_mut().find(|r| r.id == "b").unwrap();
                    (r.twin, r.wakes, r.online) = (Some("Studio Mac".into()), true, Some(false));
                    v.set_rows(rows, None);
                    show(what, size, v, click(pos2(300.0, 265.0), egui::PointerButton::Secondary));
                }
                show("narrow", (640.0, 480.0), view(), vec![]);
                let mut v = view();
                v.group = Some("Office".into());
                v.set_rows(rows(), None);
                show("group", (640.0, 480.0), v, vec![]);
                let mut v = view();
                (v.group, v.sheet) = (Some("Office".into()), Some(Sheet::Groups { fresh: true }));
                show("groups", size, v, vec![]);
                let mut v = view();
                v.edit(Some("d".into()), Draft { name: "\u{5de}\u{5e9}\u{5e8}\u{5d3} Mac 12".into(), group: "Office".into(), ..Default::default() });
                show("small-edit", (640.0, 480.0), v, vec![vec![key(Key::Tab, Modifiers::NONE)], vec![key(Key::A, Modifiers::COMMAND)]]);
                let mut v = view();
                v.edit(None, Draft { address: "studio.local".into(), ..Default::default() });
                show("field-menu", size, v, click(pos2(420.0, 228.0), egui::PointerButton::Secondary));
                show("wide", (1600.0, 900.0), view(), vec![]);
                let mut v = Computers::new(facts());
                v.set_rows(vec![], None);
                show("first", size, v, vec![]);
                for (what, update) in updates() {
                    let mut v = view();
                    v.facts.update = Some(update.clone());
                    show(&format!("update-{what}"), size, v, vec![]);
                    if what == "new" {
                        let mut v = Computers::new(facts());
                        v.facts.update = Some(update);
                        show("update-first", (640.0, 480.0), v, vec![]);
                    }
                }
                let mut v = view();
                v.search = "nothing like it".into();
                v.set_rows(vec![], None);
                show("none", size, v, vec![]);
                let mut v = view();
                v.edit(None, Draft::new_default());
                show("add", size, v, vec![]);
                let mut v = view();
                v.edit(Some("d".into()), Draft { name: "Laptop".into(), open_when_called: true, ..Default::default() });
                show("edit-waits", size, v, vec![]);
                let mut v = view();
                v.edit(Some("d".into()), Draft { name: "Front desk".into(), address: "10.0.4.18".into(), group: "Office".into(), favorite: true, accept_incoming: true, ..Default::default() });
                show("edit-more", (980.0, 680.0), v, vec![]);
                let mut v = view();
                v.facts.system = System::Linux;
                v.edit(None, Draft::new_default());
                show("add-linux", size, v, vec![]);
                let mut v = view();
                v.edit(None, Draft::new_default());
                v.facts.nearby = Some(vec![]);
                show("add-looking", size, v, vec![]);
                let mut v = view();
                v.edit(None, Draft::new_default());
                v.facts.nearby = Some(nearby());
                show("add-nearby", size, v, click(pos2(480.0, 180.0), egui::PointerButton::Primary));
                let mut v = view();
                v.edit(Some("d".into()), Draft { name: "Front desk".into(), address: "10.0.4.18".into(), group: "Reception".into(), favorite: true, ..Default::default() });
                v.refused(Field::Name, "Another computer already has this name.".into());
                show("edit", (960.0, 760.0), v, vec![]);
                let mut v = view();
                v.ask("Remove Studio Mac?".into(), "This removes the saved computer from this PC. The other computer is not changed.".into(), "Remove", Action::Remove("a".into()));
                show("ask", size, v, vec![]);
                let mut v = view();
                v.facts.app = false;
                v.facts.organization = Some("Sign out".into());
                v.facts.organization_note = Some("Signed in to Example Studios as sam@example.com.".into());
                show("session", size, v, vec![]);
                });
            });
        }
    }

    /// How long frames take while things move: `cargo test --release ui::computers::tests::motion --
    /// --ignored --nocapture` (docs/design/UI_TOOLKIT.md has the numbers).
    #[test]
    #[ignore]
    fn motion() {
        for (name, size) in [("980 x 680", (980.0, 680.0)), ("3840 x 2160", (2560.0, 1440.0))] {
            let mut w = Window::new(DARK, size, 1.5);
            let mut v = view();
            let more: Vec<Row> = (0..40).map(|i| row(&format!("m{i}"), &format!("Mac {i}"), "mac.example.ts.net")).collect();
            v.rows.extend(more);
            w.settle(|ui| drop(v.ui(ui)));
            let run = |what: &str, w: &mut Window, v: &mut Computers, steps: &mut dyn FnMut(usize, &mut Window) -> Vec<Event>| {
                let mut ms: Vec<f64> = (0..240)
                    .map(|i| {
                        let events = steps(i, w);
                        let t = std::time::Instant::now();
                        w.frame(1.0 / 120.0, events, |ui| drop(v.ui(ui)));
                        t.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect();
                ms.sort_by(f64::total_cmp);
                let [view, diff, mesh, paint, area] = crate::ui::surface::STAGES.take().map(|s| s / 240.0);
                println!("{name:12} {what:8} p50 {:5.2} ms  p95 {:5.2} ms  max {:5.2} ms   mean: view {view:.2}, compare {diff:.2}, mesh {mesh:.2}, paint {paint:.2} ms for {area:.2} Mpx", ms[120], ms[228], ms[239]);
            };
            let x = size.0 * 0.6;
            run("idle", &mut w, &mut v, &mut |_, _| vec![]);
            run("hover", &mut w, &mut v, &mut |i, _| vec![Event::PointerMoved(pos2(x, 180.0 + (i as f32 * 3.0) % 420.0))]);
            let wheel = |d: f32| Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, d), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Modifiers::NONE };
            run("scroll", &mut w, &mut v, &mut |i, _| if i % 12 == 0 { vec![wheel(if i < 120 { -100.0 } else { 100.0 })] } else { vec![] });
            // Open and close the form, over and over.
            run("sheet", &mut w, &mut v, &mut |i, _| match i % 40 {
                0 => vec![key(Key::N, Modifiers::COMMAND)],
                20 => vec![key(Key::Escape, Modifiers::NONE)],
                _ => vec![],
            });
            run("resize", &mut w, &mut v, &mut |i, w| {
                w.size = (size.0 - (i % 60) as f32, size.1 - (i % 60) as f32);
                vec![]
            });
        }
    }

    #[test]
    fn the_keyboard_does_everything() {
        let mut w = Window::new(DARK, (960.0, 640.0), 1.0);
        let mut v = view();
        assert_eq!(press(&mut w, &mut v, vec![]), vec![]);
        assert_eq!(v.selected.as_deref(), Some("a"), "the one in use");
        press(&mut w, &mut v, vec![key(Key::ArrowDown, Modifiers::NONE)]);
        assert_eq!(v.selected.as_deref(), Some("b"));
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), vec![Action::Connect { id: "b".into(), view_only: false }]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::F2, Modifiers::NONE)]), vec![Action::Edit("b".into())]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Delete, Modifiers::NONE)]), vec![Action::AskRemove("b".into())]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::T, Modifiers::ALT)]), vec![Action::Favorite { id: "b".into(), on: true }]);
        press(&mut w, &mut v, vec![Event::Text("fr".into())]);
        assert_eq!(v.selected.as_deref(), Some("d"), "typing a name goes to it");
        press(&mut w, &mut v, vec![key(Key::End, Modifiers::NONE)]);
        // One that can't be used doesn't connect, however it is asked.
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), vec![]);
        // Searching, then Enter for the only match. Escape clears the search first.
        press(&mut w, &mut v, vec![key(Key::F, Modifiers::COMMAND)]);
        assert_eq!(press(&mut w, &mut v, vec![Event::Text("st".into())]), vec![Action::Filter]);
        assert_eq!(v.search, "st");
        v.set_rows(vec![rows().remove(0)], None);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), vec![Action::Connect { id: "a".into(), view_only: false }]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Escape, Modifiers::NONE)]), vec![Action::Filter]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Escape, Modifiers::NONE)]), vec![Action::Close]);
    }

    #[test]
    fn phrases() {
        for (from, to) in [("Never", "Never used"), ("Just now", "Used just now"), ("2 hours ago", "Used 2 hours ago"), ("5 days ago", "Used 5 days ago"), ("Yesterday", "Used yesterday"), ("2026-13-02", "Used on 2026-13-02")] {
            assert_eq!(last_used(from), to);
        }
        assert_eq!(last_used("2026-01-02"), format!("Used on {}", crate::dates::day("2026-01-02")));
        let r = Row { active: true, ..row("a", "Studio Mac", "studio.local") };
        assert_eq!(aside(&r, true, true).0, "Window open");
        assert_eq!(aside(&r, false, false).0, "In use now");
        assert_eq!(aside(&Row { active: false, online: Some(false), ..r }, false, true).0, "Offline");
    }

    #[test]
    fn updates_have_their_buttons() {
        let mut w = Window::new(DARK, (960.0, 640.0), 1.0);
        let mut v = view();
        v.facts.update = updates().into_iter().find(|(n, _)| *n == "new").map(|(_, b)| b);
        let mut chosen = Vec::new();
        for _ in 0..30 {
            press(&mut w, &mut v, vec![key(Key::Tab, Modifiers::NONE)]);
            let mut now = None;
            w.frame(0.05, Vec::new(), |ui| {
                v.ui(ui);
                now = ui.memory(|m| m.focused());
            });
            let at = w.place(now.expect("something has the focus")).center();
            if at.x > SIDE && (90.0..170.0).contains(&at.y) {
                chosen.extend(press(&mut w, &mut v, vec![key(Key::Space, Modifiers::NONE)]));
            }
        }
        for d in [Do::Install, Do::Whatsnew, Do::Later] {
            assert!(chosen.contains(&Action::Update(d)), "{d:?} with the keyboard");
        }
    }

    #[test]
    fn a_starting_window_is_not_started_twice() {
        let mut w = Window::new(DARK, (960.0, 640.0), 1.0);
        let mut v = view();
        v.facts.opening = vec!["b".into()];
        press(&mut w, &mut v, vec![]);
        press(&mut w, &mut v, vec![key(Key::ArrowDown, Modifiers::NONE)]);
        assert_eq!(v.selected.as_deref(), Some("b"));
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), vec![]);
        // Its button stops it.
        let at = w.place(row_id("b").with("connect")).center();
        let mut got = Vec::new();
        for e in click(at, egui::PointerButton::Primary) {
            w.frame(0.05, e, |ui| got.extend(v.ui(ui)));
        }
        assert_eq!(got, vec![Action::Cancel("b".into())]);
        // Also when its window is there already, and still connecting: then Enter shows it.
        v.rows[1].active = true;
        press(&mut w, &mut v, vec![key(Key::ArrowUp, Modifiers::NONE)]);
        press(&mut w, &mut v, vec![key(Key::ArrowDown, Modifiers::NONE)]);
        v.focus_list = true;
        press(&mut w, &mut v, vec![]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), vec![Action::Connect { id: "b".into(), view_only: false }]);
        got.clear();
        for e in click(at, egui::PointerButton::Primary) {
            w.frame(0.05, e, |ui| got.extend(v.ui(ui)));
        }
        assert_eq!(got, vec![Action::Cancel("b".into())]);
    }

    /// Not only once the pointer is on the row: there may be none, or nobody who sees it.
    #[test]
    fn what_a_row_does_is_always_there() {
        let mut w = Window::new(DARK, (960.0, 1000.0), 1.0);
        let mut v = view();
        press(&mut w, &mut v, vec![]);
        for r in &v.rows {
            let there = |what: &str| w.surface.ctx.read_response(row_id(&r.id).with(what)).is_some();
            assert_eq!(there("connect"), r.supported, "{}", r.name);
            assert_eq!(there("more"), !v.menu_items(r).is_empty(), "{}", r.name);
        }
    }

    #[test]
    fn group_picker_filters_saved_computers_without_connecting() {
        let (mut w, mut v) = (Window::new(DARK, (700.0, 440.0), 1.0), view());
        let enter = key(Key::Enter, Modifiers::NONE);
        press(&mut w, &mut v, vec![]);
        w.surface.ctx.memory_mut(|m| m.request_focus(id("group-filter")));
        assert!(press(&mut w, &mut v, vec![enter.clone()]).is_empty());
        let all = w.described(|ui| _ = v.ui(ui));
        assert!(all.iter().any(|n| n.role() == Role::Button && n.label() == Some("Show group Office")));
        assert_eq!(press(&mut w, &mut v, vec![enter.clone()]), [Action::Filter]);
        assert!(w.surface.ctx.memory(|m| m.has_focus(id("group-filter"))));

        let mut candidates = rows();
        candidates[0].name = "Office".into();
        candidates[1].group = "Home Office".into();
        candidates[3].group = "OFFICE".into();
        candidates[6].group = "Office".into();
        candidates.push(Row { id: format!("{}desk", crate::cloud::viewer::ROW_PREFIX), ..candidates[3].clone() });
        v.set_rows(candidates, Some("a".into()));
        assert_eq!(v.rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["d", "e", "f"]);
        assert_eq!(v.selected.as_deref(), Some("d"));
        assert!(press(&mut w, &mut v, vec![enter]).is_empty());
        assert!(press(&mut w, &mut v, vec![key(Key::Escape, Modifiers::NONE)]).is_empty());
        assert_eq!(v.group.as_deref(), Some("Office"));
        assert_eq!(press(&mut w, &mut v, vec![key(Key::L, Modifiers::ALT)]), [Action::Filter]);
        assert!(v.group.is_none());
    }

    #[test]
    fn group_picker_combines_with_search_and_favorites() {
        let mut cfg = crate::config::Config::default();
        for (i, group) in ["Home Office", "Home Office", "Office"].into_iter().enumerate() {
            crate::connections::add(&mut cfg, &Draft { name: format!("Desk {i}"), address: format!("10.0.0.{}", i + 1), group: group.into(), favorite: i != 1, ..Draft::new_default() }).unwrap();
        }
        let (mut w, mut v) = (Window::new(DARK, (560.0, 440.0), 1.0), Computers::new(facts()));
        v.facts.groups = crate::connections::groups(&cfg);
        let refresh = |v: &mut Computers| v.set_rows(crate::tailscale::picker_rows(&cfg, None, &v.search, v.favorites, std::time::UNIX_EPOCH), None);
        refresh(&mut v);
        press(&mut w, &mut v, vec![]);
        let at = w.place(id("group-filter")).center();
        assert!(press_at(&mut w, &mut v, at).is_empty());
        let at = w.place(id("groups").with(("group", "Home Office"))).center();
        assert_eq!(press_at(&mut w, &mut v, at), [Action::Filter]);
        refresh(&mut v);
        let find = vec![key(Key::F, Modifiers::COMMAND), Event::Text("desk".into()), key(Key::Enter, Modifiers::NONE)];
        assert_eq!(press(&mut w, &mut v, find), [Action::Filter]);
        refresh(&mut v);
        assert_eq!(v.rows.len(), 2);
        assert!(press(&mut w, &mut v, vec![]).is_empty(), "ambiguous within the group");
        assert_eq!(press(&mut w, &mut v, vec![key(Key::F, Modifiers::ALT)]), [Action::Filter]);
        refresh(&mut v);
        assert_eq!(v.rows.len(), 1);
        assert_eq!(v.rows[0].name, "Desk 0");
        assert!(press(&mut w, &mut v, vec![]).is_empty());
        // The only match in the group, although another group has one too.
        let id_shown = v.rows[0].id.clone();
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), [Action::Connect { id: id_shown, view_only: false }]);
        let at = w.place(id("group-filter")).center();
        assert!(press_at(&mut w, &mut v, at).is_empty());
        let at = w.place(id("groups").with("clear")).center();
        assert_eq!(press_at(&mut w, &mut v, at), [Action::Filter]);
        refresh(&mut v);
        assert!(v.group.is_none() && v.favorites && v.search == "desk");
        assert_eq!(v.rows.len(), 2);
    }

    #[test]
    fn a_removed_group_stays_empty_until_the_filter_is_cleared() {
        let (mut w, mut v) = (Window::new(DARK, (560.0, 440.0), 1.0), view());
        v.group = Some("Office".into());
        v.facts.groups.clear();
        v.set_rows(vec![rows().remove(0)], None);
        assert!(v.rows.is_empty() && v.selected.is_none());
        let all = w.described(|ui| _ = v.ui(ui));
        assert!(all.iter().any(|n| n.label() == Some("Group: Office")));
        let at = w.place(id("show-all")).center();
        assert_eq!(press_at(&mut w, &mut v, at), [Action::Filter]);
        assert!(v.group.is_none());
    }

    #[test]
    fn quick_keys_are_taken_one_by_one() {
        let mut w = Window::new(DARK, (960.0, 640.0), 1.0);
        let mut v = view();
        press(&mut w, &mut v, vec![]);
        let got = press(&mut w, &mut v, vec![key(Key::ArrowDown, Modifiers::NONE), key(Key::Enter, Modifiers::NONE)]);
        assert_eq!(got, vec![Action::Connect { id: "b".into(), view_only: false }], "not the one that was selected before");
    }

    #[test]
    fn quick_connect_waits_for_the_last_edit() {
        let (mut w, mut v) = (Window::new(DARK, (960.0, 640.0), 1.0), view());
        let enter = key(Key::Enter, Modifiers::NONE);
        // The window handles Filter after the whole batch, even when egui sees several passes.
        let find = vec![key(Key::F, Modifiers::COMMAND), Event::Text("MacBook".into()), enter.clone()];
        assert_eq!(press(&mut w, &mut v, find), [Action::Filter]);
        assert_eq!(v.search, "MacBook");
        assert!(w.surface.ctx.memory(|m| m.has_focus(id("search"))));
        assert_eq!(v.selected.as_deref(), Some("a"), "the list didn't take the text as a shortcut");
        v.set_rows(vec![rows().remove(1)], None);
        assert_eq!(press(&mut w, &mut v, vec![]), [Action::Connect { id: "b".into(), view_only: false }]);

        // Replace an old single match. The text and Return can also arrive in the very same pass.
        press(&mut w, &mut v, vec![key(Key::S, Modifiers::ALT)]);
        assert_eq!(press(&mut w, &mut v, vec![Event::Text("Office 10.0".into()), enter]), [Action::Filter]);
        assert_eq!(v.search, "Office 10.0");
        v.set_rows(vec![rows().remove(3)], None);
        assert_eq!(press(&mut w, &mut v, vec![]), [Action::Connect { id: "d".into(), view_only: false }]);
    }

    #[test]
    fn search_return_counts_saved_names_with_tailscale_addresses() {
        use crate::tailscale::{parse_status_json, picker_rows};
        let status = parse_status_json(r#"{
            "BackendState":"Running", "Self":{"ID":"me"}, "CurrentTailnet":{"MagicDNSEnabled":true},
            "Peer":{"desk":{"DNSName":"desk.example.ts.net.", "TailscaleIPs":["100.64.0.10"], "OS":"macOS", "Online":true}}
        }"#).unwrap();
        let mut cfg = crate::config::Config::default();
        let desk = crate::connections::add(&mut cfg, &Draft { name: "Work desk".into(), address: "desk.example.ts.net".into(), favorite: true, ..Draft::new_default() }).unwrap();
        crate::connections::add(&mut cfg, &Draft { name: "Work laptop".into(), address: "100.64.0.11".into(), ..Draft::new_default() }).unwrap();
        let (mut w, mut v) = (Window::new(DARK, (960.0, 640.0), 1.0), Computers::new(facts()));
        let refresh = |v: &mut Computers| v.set_rows(picker_rows(&cfg, Some(&status), &v.search, v.favorites, std::time::UNIX_EPOCH), None);
        refresh(&mut v);
        let enter = key(Key::Enter, Modifiers::NONE);
        let find = vec![key(Key::F, Modifiers::COMMAND), Event::Text("work 100.64.0.1".into()), enter.clone()];
        assert_eq!(press(&mut w, &mut v, find), [Action::Filter]);
        refresh(&mut v);
        assert!(press(&mut w, &mut v, vec![]).is_empty(), "both computers match");
        assert_eq!(v.rows.len(), 2);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::F, Modifiers::ALT)]), [Action::Filter]);
        refresh(&mut v);
        assert_eq!(press(&mut w, &mut v, vec![enter]), [Action::Connect { id: desk, view_only: false }]);
    }

    #[test]
    fn search_return_needs_one_match_or_an_explicit_choice() {
        let (mut w, mut v) = (Window::new(DARK, (960.0, 640.0), 1.0), view());
        let enter = key(Key::Enter, Modifiers::NONE);
        let local = row("a", "Studio", "studio.local");
        let org = row("org:b", "Studio", "PC · Glide Cloud");
        v.set_rows(vec![local.clone()], None);
        press(&mut w, &mut v, vec![]);
        assert!(press(&mut w, &mut v, vec![key(Key::S, Modifiers::ALT), enter.clone()]).is_empty());
        assert_eq!(press(&mut w, &mut v, vec![Event::Text("  ".into())]), [Action::Filter]);
        v.set_rows(vec![local.clone()], None);
        assert!(press(&mut w, &mut v, vec![enter.clone()]).is_empty());
        assert_eq!(press(&mut w, &mut v, vec![Event::Text("Studio".into())]), [Action::Filter]);
        v.set_rows(vec![local.clone(), org.clone()], None);
        assert!(press(&mut w, &mut v, vec![enter.clone()]).is_empty());
        let choose = vec![key(Key::ArrowDown, Modifiers::NONE), enter.clone()];
        assert_eq!(press(&mut w, &mut v, choose), [Action::Connect { id: org.id.clone(), view_only: false }]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::V, Modifiers::ALT)]), [Action::Connect { id: org.id.clone(), view_only: true }]);
        assert!(press(&mut w, &mut v, vec![key(Key::T, Modifiers::ALT)]).is_empty());
        v.set_rows(vec![local], None);
        assert!(press(&mut w, &mut v, vec![enter]).is_empty(), "the fallback isn't the computer chosen with Down");
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Escape, Modifiers::NONE)]), [Action::Filter]);
        assert!(v.search.is_empty());
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Escape, Modifiers::NONE)]), [Action::Close]);
    }

    #[test]
    fn a_pending_return_cannot_survive_a_new_filter_or_an_ambiguous_answer() {
        let (mut w, mut v) = (Window::new(DARK, (960.0, 640.0), 1.0), view());
        press(&mut w, &mut v, vec![]);
        let find = || vec![key(Key::F, Modifiers::COMMAND), Event::Text("Mac".into()), key(Key::Enter, Modifiers::NONE)];
        assert_eq!(press(&mut w, &mut v, find()), [Action::Filter]);
        v.set_rows(vec![rows().remove(0), rows().pop().unwrap()], None);
        v.set_rows(vec![rows().remove(0)], None);
        assert!(press(&mut w, &mut v, vec![]).is_empty(), "a refresh can't revive Return");
        assert_eq!(press(&mut w, &mut v, find()), [Action::Filter]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::F, Modifiers::ALT)]), [Action::Filter]);
        v.set_rows(vec![rows().remove(0)], None);
        assert!(press(&mut w, &mut v, vec![]).is_empty());
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Escape, Modifiers::NONE)]), [Action::Filter]);
        assert!(v.search.is_empty() && v.favorites);
    }

    #[test]
    fn search_return_uses_filtered_rows_and_connection_rules() {
        let (mut w, mut v) = (Window::new(DARK, (960.0, 640.0), 1.0), view());
        let enter = key(Key::Enter, Modifiers::NONE);
        let peer = rows().remove(6);
        let offline = rows().pop().unwrap();
        // The window also matches tags and tailnet names which aren't in the displayed Row.
        assert_eq!(press(&mut w, &mut v, vec![key(Key::F, Modifiers::COMMAND), Event::Text("tag:studio".into())]), [Action::Filter]);
        v.set_rows(vec![], None);
        assert!(press(&mut w, &mut v, vec![enter.clone()]).is_empty());
        v.set_rows(vec![peer.clone(), offline.clone()], None);
        assert!(press(&mut w, &mut v, vec![enter.clone()]).is_empty(), "both matches count");
        v.set_rows(vec![offline], None);
        assert!(press(&mut w, &mut v, vec![enter.clone()]).is_empty());
        v.set_rows(vec![peer.clone()], None);
        v.facts.opening.push(peer.id.clone());
        assert!(press(&mut w, &mut v, vec![enter.clone()]).is_empty());
        v.facts.opening.clear();
        assert_eq!(press(&mut w, &mut v, vec![enter]), [Action::Connect { id: peer.id.clone(), view_only: false }]);
        assert!(press(&mut w, &mut v, vec![key(Key::V, Modifiers::ALT)]).is_empty());
    }

    #[test]
    fn quick_connect_cannot_follow_a_replaced_result_or_open_behind_a_sheet() {
        let (mut w, mut v) = (Window::new(DARK, (960.0, 640.0), 1.0), view());
        let find = || vec![key(Key::F, Modifiers::COMMAND), Event::Text("Studio".into()), key(Key::Enter, Modifiers::NONE)];
        assert_eq!(press(&mut w, &mut v, find()), [Action::Filter]);
        let studio = row("a", "Studio", "studio.local");
        v.set_rows(vec![studio.clone()], None);
        v.set_rows(vec![row("a", "Studio", "studio2.local")], None);
        assert!(press(&mut w, &mut v, vec![]).is_empty());
        assert_eq!(press(&mut w, &mut v, find()), [Action::Filter]);
        v.set_rows(vec![studio], None);
        v.edit(None, Draft::new_default());
        assert!(press(&mut w, &mut v, vec![]).is_empty());
        assert!(press(&mut w, &mut v, vec![key(Key::Escape, Modifiers::NONE)]).is_empty());
    }

    #[test]
    fn escape_cancels_quick_connect_even_in_the_first_batch() {
        let (mut w, mut v) = (Window::new(DARK, (960.0, 640.0), 1.0), view());
        let keys = vec![key(Key::F, Modifiers::COMMAND), Event::Text("Studio".into()), key(Key::Enter, Modifiers::NONE), key(Key::Escape, Modifiers::NONE)];
        assert_eq!(press(&mut w, &mut v, keys), [Action::Filter, Action::Filter]);
        assert!(v.search.is_empty() && w.surface.ctx.memory(|m| m.has_focus(id("search"))));
        v.set_rows(vec![rows().remove(0)], None);
        assert!(press(&mut w, &mut v, vec![]).is_empty());
        assert_eq!(press(&mut w, &mut v, vec![Event::Text("Mac".into()), key(Key::Escape, Modifiers::NONE)]), [Action::Filter]);
        assert!(v.search.is_empty());
    }

    /// A button held for long still works when it is released, as everywhere on Windows, and how
    /// far apart the clicks of a double-click may be is what Windows says.
    #[test]
    fn slow_clicks_count() {
        for (speed, gap, want) in [(500, 0.7, 0), (900, 0.7, 1)] {
            let (mut w, mut v) = (Window::new(DARK, (980.0, 680.0), 1.0), view());
            w.surface.set_double_click(std::time::Duration::from_millis(speed));
            w.settle(|ui| _ = v.ui(ui));
            let at = w.place(row_id("b")).left_center() + vec2(80.0, 0.0);
            let mut out = Vec::new();
            for _ in 0..2 {
                for (i, e) in click(at, egui::PointerButton::Primary).into_iter().enumerate() {
                    w.frame(if i == 0 { gap - 0.1 } else { 0.05 }, e, |ui| out.extend(v.ui(ui)));
                }
            }
            assert_eq!(out.len(), want, "{speed} ms");
        }
        let (mut w, mut v) = (Window::new(DARK, (980.0, 680.0), 1.0), view());
        w.settle(|ui| _ = v.ui(ui));
        let at = w.place(row_id("b").with("connect")).center();
        let mut out = Vec::new();
        for e in click(at, egui::PointerButton::Primary) {
            w.frame(3.0, e, |ui| out.extend(v.ui(ui)));
        }
        assert_eq!(out, [Action::Connect { id: "b".into(), view_only: false }]);
    }

    #[test]
    fn wake_is_for_computers_that_may_sleep() {
        let v = view();
        let wake = |r: Row| v.menu_items(&r).iter().any(|i| i.label == "Wake");
        let r = Row { wakes: true, ..row("z", "Studio Mac", "192.168.1.20") };
        assert!(wake(r.clone()) && wake(Row { online: Some(false), ..r.clone() }));
        assert!(!wake(Row { online: Some(true), ..r.clone() }) && !wake(Row { active: true, ..r.clone() }));
        assert!(!wake(Row { wakes: false, ..r }), "nothing is known to wake it with");
    }

    /// A screen reader reads a row's button alone: it says which computer it is for.
    #[test]
    fn every_button_has_its_own_name() {
        let (mut w, mut v) = (Window::new(DARK, (980.0, 900.0), 1.0), view());
        w.surface.enable_accessibility();
        w.settle(|ui| _ = v.ui(ui));
        let tree = w.frame(0.1, Vec::new(), |ui| _ = v.ui(ui)).tree.expect("it is described");
        let names: Vec<&str> = tree.nodes.iter().filter(|(_, n)| n.role() == Role::Button).map(|(_, n)| n.label().expect("a name")).collect();
        let once: std::collections::HashSet<_> = names.iter().collect();
        assert_eq!(once.len(), names.len(), "{names:?}");
        assert!(names.contains(&"Connect to MacBook Pro") && names.contains(&"Pair with Front desk"), "{names:?}");
    }

    /// The smaller lines are said too: as what describes a control, or on their own. A menu says whose it is.
    #[test]
    fn the_smaller_lines_are_said_too() {
        let (mut w, mut v) = (Window::new(DARK, (980.0, 900.0), 1.0), view());
        w.settle(|ui| _ = v.ui(ui));
        let mut rows = v.rows.clone();
        rows[1].twin = Some("Studio Mac".into());
        v.set_rows(rows, Some("b".into()));
        press(&mut w, &mut v, vec![key(Key::M, Modifiers::ALT)]);
        let all = w.described(|ui| _ = v.ui(ui));
        assert!(all.iter().any(|n| n.role() == Role::Menu && n.label() == Some("More for MacBook Pro")));
        let about = |label: &str| all.iter().find(|n| n.role() == Role::MenuItem && n.label() == Some(label)).expect(label).description();
        assert_eq!(about("Combine…"), Some("In the list twice: keeps one entry"));
        assert_eq!(about("Unpair…"), Some("Stays in the list, without its pairing"));
        assert_eq!(about("Remove…"), Some("Takes it out of the list"));
        assert_eq!(about("Duplicate"), None);

        let (mut w, mut v) = (Window::new(DARK, (980.0, 900.0), 1.0), view());
        v.edit(None, Draft { address: "studio.local".into(), ..Draft::new_default() });
        let Some(Sheet::Form(f)) = &mut v.sheet else { panic!() };
        f.more = true;
        let all = w.described(|ui| _ = v.ui(ui));
        let switches: Vec<_> = all.iter().filter(|n| n.role() == Role::Switch && n.label() != Some("Show favorites only")).collect();
        assert!(switches.len() == 3 && switches.iter().all(|n| n.description().is_some_and(|d| d.ends_with('.') && !n.label().unwrap().contains(d))));

        // An empty list says what to do.
        for (search, text) in [("nothing like it", "Try another name, address or group."), ("", "Choose the star on a computer to keep it here and at the top of the list.")] {
            let (mut w, mut v) = (Window::new(DARK, (980.0, 680.0), 1.0), view());
            (v.search, v.favorites) = (search.into(), search.is_empty());
            v.set_rows(vec![], None);
            let all = w.described(|ui| _ = v.ui(ui));
            assert!(all.iter().any(|n| n.role() == Role::Label && n.value() == Some(text)), "{text}");
        }
        let (mut w, mut v) = (Window::new(DARK, (980.0, 680.0), 1.0), Computers::new(facts()));
        assert!(w.described(|ui| _ = v.ui(ui)).iter().any(|n| n.value().is_some_and(|t| t.starts_with("Open Glide on both computers"))));
    }

    /// Tab goes from left to right and then down, as the window is read.
    #[test]
    fn tab_goes_the_way_one_reads() {
        for width in [980.0, 600.0] {
            let (mut w, mut v) = (Window::new(DARK, (width, 900.0), 1.0), view());
            v.facts.organization = Some("Example Studios".into());
            v.search = "a".into();
            w.settle(|ui| _ = v.ui(ui));
            w.surface.ctx.memory_mut(|m| m.request_focus(id("title")));
            let mut stops = Vec::new();
            loop {
                press(&mut w, &mut v, vec![key(Key::Tab, Modifiers::NONE)]);
                let now = w.surface.ctx.memory(|m| m.focused()).expect("something has the focus");
                if stops.contains(&now) {
                    break;
                }
                stops.push(now);
            }
            let left = if width > 700.0 { SIDE } else { 0.0 };
            // From the first one of the page on: the round starts wherever the focus was.
            let first = stops.iter().position(|s| *s == id(if left > 0.0 { "refresh" } else { "small-org" })).unwrap();
            stops.rotate_left(first);
            stops.retain(|s| w.place(*s).left() >= left);
            let at = |i: Id| stops.iter().position(|s| *s == i).expect("a stop");
            assert_eq!(at(row_id("b").with("more")), at(row_id("b").with("connect")) + 1);
            for s in stops.windows(2) {
                let (a, b) = (w.place(s[0]), w.place(s[1]));
                let same_line = (a.center().y - b.center().y).abs() < 4.0;
                assert!(if same_line { b.left() > a.left() } else { b.top() > a.top() }, "{width}: {a:?} then {b:?}");
            }
        }
    }

    /// Tab goes round the form's own fields and buttons, and nothing one can't see.
    #[test]
    fn tab_stays_on_what_a_sheet_shows() {
        let (mut w, mut v) = (Window::new(DARK, (980.0, 680.0), 1.0), view());
        w.settle(|ui| _ = v.ui(ui));
        press(&mut w, &mut v, vec![key(Key::N, Modifiers::COMMAND)]);
        let mut seen = Vec::new();
        for _ in 0..12 {
            press(&mut w, &mut v, vec![key(Key::Tab, Modifiers::NONE)]);
            let mut now = None;
            w.frame(0.05, Vec::new(), |ui| {
                v.ui(ui);
                now = ui.memory(|m| m.focused());
            });
            let now = now.expect("something has the focus");
            assert!(w.place(now).width() < 900.0, "the whole window has the focus");
            seen.push(now);
        }
        // No address yet, so neither Add button is a tab stop.
        assert_eq!(seen[0], seen[5]);
    }

    #[test]
    fn a_question_is_answered_no_by_default() {
        for (keys, want) in [
            (vec![Key::Enter], vec![]),
            (vec![Key::Escape], vec![]),
            (vec![Key::Tab, Key::Enter], vec![Action::Remove("a".into())]),
        ] {
            let mut w = Window::new(DARK, (960.0, 640.0), 1.0);
            let mut v = view();
            v.ask("Remove?".into(), "Text".into(), "Remove", Action::Remove("a".into()));
            press(&mut w, &mut v, vec![]);
            let mut got = Vec::new();
            for k in keys {
                got.extend(press(&mut w, &mut v, vec![key(k, Modifiers::NONE)]));
            }
            assert_eq!(got, want);
            assert!(v.sheet.is_none());
        }
    }

    #[test]
    fn a_computer_nearby_fills_in_the_form() {
        let mut w = Window::new(LIGHT, (960.0, 640.0), 1.0);
        let mut v = view();
        assert!(!v.adding());
        press(&mut w, &mut v, vec![key(Key::N, Modifiers::COMMAND)]);
        assert!(v.adding());
        v.facts.nearby = Some(nearby());
        press(&mut w, &mut v, vec![]);
        let at = |v: &str, w: &Window| w.surface.ctx.read_response(id("form").with(("near", v))).unwrap().rect.center();
        for s in click(at("Studio Mac", &w), egui::PointerButton::Primary) {
            press(&mut w, &mut v, s);
        }
        let Some(Sheet::Form(f)) = &v.sheet else { panic!() };
        assert_eq!(f.draft, Draft::new_default(), "that one is saved already");
        for s in click(at("Workshop PC", &w), egui::PointerButton::Primary) {
            press(&mut w, &mut v, s);
        }
        let got = press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]);
        let draft = Draft { name: "Workshop PC".into(), address: "workshop.local:7421".into(), ..Draft::new_default() };
        assert_eq!(got, vec![Action::AddAndConnect(draft)], "one click and Enter");
        v.edit(Some("a".into()), Draft::default());
        assert!(!v.adding());
    }

    fn place_of(w: &Window, key: &str) -> Pos2 {
        w.place(id("form").with(key)).center()
    }

    fn press_at(w: &mut Window, v: &mut Computers, at: Pos2) -> Vec<Action> {
        click(at, egui::PointerButton::Primary).into_iter().flat_map(|s| press(w, v, s)).collect()
    }

    #[test]
    fn first_run_offers_host_settings_or_a_new_connection() {
        for (system, size) in [(System::Windows, (700.0, 440.0)), (System::Linux, (560.0, 440.0))] {
            let mut w = Window::new(LIGHT, size, 1.0);
            let mut v = Computers::new(Facts { system, ..facts() });
            assert!(press(&mut w, &mut v, vec![]).is_empty());
            let (add, host) = (w.place(id("add")), w.place(id("first-host")));
            assert!(add.right() < host.left() && host.right() <= size.0 && host.bottom() <= size.1);
            assert_eq!(press_at(&mut w, &mut v, host.center()), [Action::ThisComputer]);
            assert!(!v.adding());
            assert!(press_at(&mut w, &mut v, add.center()).is_empty());
            assert!(v.adding());
            assert!(press(&mut w, &mut v, vec![Event::Text("desk.local".into())]).is_empty());
            let only = place_of(&w, "only");
            let draft = Draft { address: "desk.local".into(), ..Draft::new_default() };
            assert_eq!(press_at(&mut w, &mut v, only), [Action::Save { editing: None, draft }]);
        }
    }

    #[test]
    fn session_and_managed_forms_only_save() {
        for facts in [Facts { app: false, ..facts() }, Facts { pairing_allowed: false, ..facts() }, Facts { organization: Some("Organization".into()), ..facts() }] {
            let mut w = Window::new(DARK, (960.0, 640.0), 1.0);
            let mut v = Computers::new(facts);
            press(&mut w, &mut v, vec![]);
            assert!(w.surface.ctx.read_response(id("first-host")).is_none());
            let draft = Draft { address: "desk.local".into(), ..Draft::new_default() };
            v.edit(None, draft.clone());
            press(&mut w, &mut v, vec![]);
            assert!(w.surface.ctx.read_response(id("form").with("only")).is_none());
            assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), [Action::Save { editing: None, draft }]);
        }
    }

    #[test]
    fn adding_needs_an_address_or_the_choice_to_wait() {
        let mut w = Window::new(LIGHT, (960.0, 640.0), 1.0);
        let mut v = view();
        press(&mut w, &mut v, vec![key(Key::N, Modifiers::COMMAND)]);
        let save = place_of(&w, "save");
        assert_eq!(press_at(&mut w, &mut v, save), vec![], "nothing to add yet");
        let address = place_of(&w, "address");
        press_at(&mut w, &mut v, address);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), vec![]);
        let Some(Sheet::Form(f)) = &v.sheet else { panic!() };
        assert_eq!(f.error.as_ref().unwrap().0, Field::Address, "Enter says what is missing");
        // What was typed before doesn't count then.
        press(&mut w, &mut v, vec![Event::Text("studio.local".into())]);
        let waits = place_of(&w, "waits");
        press_at(&mut w, &mut v, waits);
        let save = place_of(&w, "save");
        assert_eq!(press_at(&mut w, &mut v, save), vec![Action::Save { editing: None, draft: Draft::new_default() }]);
        // And back.
        let waits = place_of(&w, "waits");
        press_at(&mut w, &mut v, waits);
        let got = press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]);
        assert_eq!(got, vec![Action::AddAndConnect(Draft { address: "studio.local".into(), ..Draft::new_default() })]);
        // One that is saved without an address stays as it is.
        let saved = Draft { name: "Laptop".into(), open_when_called: true, ..Draft::new_default() };
        v.edit(Some("a".into()), saved.clone());
        press(&mut w, &mut v, vec![]);
        assert_eq!(press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]), vec![Action::Save { editing: Some("a".into()), draft: saved }]);
        // Linux doesn't wait for others.
        v.facts.system = System::Linux;
        v.edit(None, Draft::new_default());
        press(&mut w, &mut v, vec![]);
        press(&mut w, &mut v, vec![]);
        assert!(w.surface.ctx.read_response(id("form").with("waits")).is_none());
    }

    /// The content stays where it is, whatever the form was before, unless the window is too small for it.
    #[test]
    fn a_form_that_fits_does_not_scroll() {
        for scale in [1.0, 1.25, 1.5] {
            for (height, fits) in [(680.0, true), (420.0, false)] {
                let mut w = Window::new(LIGHT, (980.0, height), scale);
                let mut v = view();
                let draft = Draft { name: "Front desk".into(), address: "10.0.4.18".into(), group: "Reception".into(), favorite: true, ..Default::default() };
                v.edit(Some("d".into()), draft);
                v.refused(Field::Group, "Use a shorter group name.".into());
                // Short frames, as a window draws them.
                for _ in 0..60 {
                    w.frame(1.0 / 60.0, vec![], |ui| drop(v.ui(ui)));
                }
                let top = |w: &Window| w.place(id("form").with("address")).top();
                let before = top(&w);
                // Below the title, in a box as high as what is in it.
                let sheet = before - 90.0;
                let high = w.surface.ctx.data(|d| d.get_temp::<f32>(id("form"))).unwrap();
                assert_eq!(high <= height - 16.0, fits, "{scale} {height}: {high}");
                if fits {
                    assert!((sheet - ((height - high) * 0.42).max(8.0).round()).abs() < 2.0, "{scale} {height}: {sheet}");
                    assert!((w.place(id("form").with("save")).bottom() + 24.0 - sheet - high).abs() < 2.0, "{scale} {height}: {high}");
                }
                let wheel = Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -300.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Modifiers::NONE };
                press(&mut w, &mut v, vec![Event::PointerMoved(pos2(490.0, height / 2.0))]);
                press(&mut w, &mut v, vec![wheel]);
                assert_eq!(top(&w) == before, fits, "{scale} {height}: {before} {}", top(&w));
            }
        }
    }

    /// Whatever a form or a question holds, and however small the window is, its buttons are inside its box, all of
    /// them. What the keyboard moves to is in sight too.
    #[test]
    fn the_buttons_of_a_sheet_are_always_in_sight() {
        let failed = || Some(Test::Done(Err("Nothing answers at studio.local:7420. Check that Glide is open on the other computer and may be controlled, and that both are on the same network or on Tailscale.".into())));
        // The window that was reported, its smallest size, and a low screen with large text.
        for size in [(1474.0 / 1.5, 1022.0 / 1.5), (980.0, 680.0), (560.0, 440.0), (640.0, 480.0), (1600.0, 900.0), (520.0, 300.0)] {
            for scale in [1.0, 1.5, 2.0] {
                for what in ["add", "edit", "wrong", "ask"] {
                    let (mut w, mut v) = (Window::new(DARK, size, scale), view());
                    let sheet = id(if what == "ask" { "ask" } else { "form" });
                    if what == "ask" {
                        v.ask("Remove Studio Mac?".into(), "This removes the saved computer from this PC. The other computer is not changed.\n\n".repeat(6), "Remove", Action::Remove("a".into()));
                    } else {
                        let draft = Draft { address: "studio.local".into(), group: "Reception".into(), ..Draft::new_default() };
                        v.edit((what != "add").then(|| "d".into()), draft);
                        v.facts.nearby = Some(nearby());
                        let Some(Sheet::Form(f)) = &mut v.sheet else { panic!() };
                        (f.more, f.test) = (true, failed());
                        if what == "wrong" {
                            v.refused(Field::Group, "Use a shorter group name.".into());
                        }
                    }
                    w.settle(|ui| _ = v.ui(ui));
                    let high = w.surface.ctx.data(|d| d.get_temp::<f32>(sheet)).unwrap().min(size.1 - 16.0);
                    let top = ((size.1 - high) * 0.42).max(8.0).round();
                    let seen = |w: &Window, key: &str| {
                        let r = w.surface.ctx.read_response(sheet.with(key)).expect(key);
                        let (at, box_) = (r.rect, Rect::from_x_y_ranges(16.0..=size.0 - 16.0, top..=top + high));
                        assert!(box_.shrink(8.0).contains_rect(at) && r.interact_rect == at, "{key} of {what} in {size:?} at {scale}: {at:?}, {:?} of it in sight in {box_:?}", r.interact_rect);
                    };
                    let buttons: &[&str] = match what {
                        "ask" => &["no", "yes"],
                        "add" => &["cancel", "only", "save"],
                        _ => &["cancel", "save"],
                    };
                    buttons.iter().for_each(|b| seen(&w, b));
                    // The places are the same at every scale.
                    if what == "ask" || scale > 1.0 || size.1 > 700.0 {
                        continue;
                    }
                    for _ in 0..16 {
                        press(&mut w, &mut v, vec![key(Key::Tab, Modifiers::NONE)]);
                        let now = w.surface.ctx.memory(|m| m.focused());
                        for key in ["address", "name", "group", "favorite", "accept", "cancel", "save"] {
                            if now == Some(sheet.with(key)) {
                                seen(&w, key);
                            }
                        }
                        buttons.iter().for_each(|b| seen(&w, b));
                    }
                }
            }
        }
    }

    #[test]
    fn the_form_adds_and_points_at_what_is_wrong() {
        let mut w = Window::new(LIGHT, (960.0, 640.0), 1.0);
        let mut v = view();
        press(&mut w, &mut v, vec![key(Key::N, Modifiers::COMMAND)]);
        press(&mut w, &mut v, vec![Event::Text("studio.local".into())]);
        let got = press(&mut w, &mut v, vec![key(Key::Enter, Modifiers::NONE)]);
        let draft = Draft { address: "studio.local".into(), ..Draft::new_default() };
        assert_eq!(got, vec![Action::AddAndConnect(draft)]);
        v.refused(Field::Name, "Taken.".into());
        press(&mut w, &mut v, vec![]);
        assert_eq!(w.surface.ctx.memory(|m| m.focused()), Some(id("form").with("name")));
        v.saved();
        press(&mut w, &mut v, vec![]);
        assert!(v.sheet.is_none());
    }
}

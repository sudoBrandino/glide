//! The page with the user's computers. What it looks like is `ui::computers`, the rules are
//! `connections`; this does what the user chose. The settings file is read and changed each time,
//! because the sessions change it too.

use super::hub::Hub;
use super::{News, Post};
use crate::config::{config_dir, Config, Store};
use crate::connections::{self as logic, Draft, Field, Row};
use crate::nearby::{self, List, Look};
use crate::tailscale::{self, Status, TS_ROW_PREFIX};
use crate::ui::computers::{Action, Computers, Facts, Near, Tone};
use crate::ui::System;
use crate::update::shown::Shown;
use crate::viewer::power;
use std::time::{Duration, SystemTime};

/// How long a computer may take to answer a test.
const TEST_LIMIT: Duration = Duration::from_secs(3);

/// What the page can't do itself.
pub enum Go {
    Settings,
    ThisComputer,
    /// Show the window of a saved computer, or open one.
    Session(String),
}

pub struct Page {
    pub view: Computers,
    tailscale: Option<Status>,
    lan_allowed: bool,
    /// Looks for computers nearby while one is being added. None inside: this computer can't.
    look: Option<Option<Look>>,
    post: Post,
}

pub fn store() -> Store {
    Store::open(config_dir()).0
}

fn is_ts(r: &Row) -> bool {
    r.id.starts_with(TS_ROW_PREFIX)
}

impl Page {
    pub fn new(lan_allowed: bool, pairing_allowed: bool, post: Post) -> Page {
        let facts = Facts { system: System::Linux, app: true, pairing_allowed, ..Default::default() };
        Page { view: Computers::new(facts), tailscale: None, lan_allowed, look: None, post }
    }

    /// The list from the settings, the search and the open windows. Selects `prefer` if it is shown.
    pub fn refresh(&mut self, hub: &Hub, prefer: Option<String>) {
        let c = store().config;
        let v = &mut self.view;
        let found = self.tailscale.as_ref().filter(|_| self.lan_allowed);
        let mut rows = tailscale::picker_rows(&c, found, &v.search, v.favorites, SystemTime::now());
        let open = hub.open();
        rows.iter_mut().filter(|r| !is_ts(r)).for_each(|r| r.active = open.contains(&r.id));
        v.facts.opening = hub.opening();
        if crate::identity_proof::ENABLED {
            v.facts.identity_path = crate::config::config_dir().map(|d| d.join(crate::config::CONFIG_FILE));
        }
        v.facts.groups = logic::groups(&c);
        v.set_rows(rows, prefer);
    }

    /// Shows the computer `id` even if the search would hide it.
    fn show(&mut self, hub: &Hub, id: String) {
        self.refresh(hub, Some(id.clone()));
        if self.view.row(&id).is_none() {
            self.view.clear_filters();
            self.refresh(hub, Some(id));
        }
    }

    pub fn sharing(&mut self, now: (String, Tone)) -> bool {
        std::mem::replace(&mut self.view.facts.sharing, now.clone()) != now
    }

    /// An update has replaced the program that this window runs from. It works on, with the old version.
    pub fn replaced(&mut self, yes: bool) -> bool {
        let say = yes.then(|| Shown {
            title: "Glide was updated".into(),
            text: "This window still runs the old version. Close it and open Glide again to use the new one.".into(),
            ..Default::default()
        });
        std::mem::replace(&mut self.view.facts.update, say.clone()) != say
    }

    /// Looks for computers on Tailscale, on another thread.
    pub fn look_around(&mut self) {
        if self.lan_allowed && !std::mem::replace(&mut self.view.facts.refreshing, true) {
            let post = self.post.clone();
            std::thread::spawn(move || post.send(News::Tailscale(tailscale::probe().status().cloned().map(Box::new))));
        }
    }

    pub fn found(&mut self, hub: &Hub, s: Option<Status>) {
        self.tailscale = s;
        self.view.facts.refreshing = false;
        self.refresh(hub, None);
    }

    /// Computers nearby are of use only while one is being added. Whether that changed what is shown.
    pub fn look_nearby(&mut self) -> bool {
        let adding = self.view.adding();
        if adding == self.look.is_some() {
            return false;
        }
        let look = (adding && self.lan_allowed).then(|| {
            let post = self.post.clone();
            nearby::look(move |l| post.send(News::Nearby(l))).inspect_err(|e| crate::viewer_log!("computers nearby: can't look ({e})")).ok()
        });
        let look = look.flatten();
        self.view.facts.nearby = look.is_some().then(Vec::new);
        self.look = adding.then_some(look);
        true
    }

    pub fn nearby_found(&mut self, l: List) {
        if matches!(self.look, Some(Some(_))) {
            let c = store().config;
            self.view.facts.nearby = Some(l.0.into_iter().map(|f| Near { saved: f.saved(&c).map(Into::into), found: f }).collect());
        }
    }

    pub fn act(&mut self, a: Action, hub: &Hub) -> Option<Go> {
        match a {
            Action::Filter => self.refresh(hub, None),
            Action::Refresh => {
                self.refresh(hub, None);
                self.look_around();
            }
            Action::Connect { id, .. } => return self.connect(&id, hub),
            Action::Favorite { id, on } => {
                if let Err(e) = store().try_update(|c| logic::set_favorite(c, &id, on)) {
                    self.view.tell("Favorite not saved", format!("Glide couldn’t save this change.\n\n{e}"));
                }
                self.refresh(hub, Some(id));
            }
            Action::Edit(id) => match logic::get(&store().config, &id) {
                Some(s) => self.view.edit(Some(id), Draft::from_saved(s)),
                None => self.refresh(hub, None),
            },
            Action::Duplicate(id) => {
                let mut new = None;
                self.change(|c| new = logic::duplicate(c, &id));
                self.show(hub, new.unwrap_or(id));
            }
            Action::AskCombine(id) => {
                if let Some((r, twin)) = self.view.row(&id).cloned().and_then(|r| r.twin.clone().map(|t| (r, t))) {
                    let text = format!("They are the same computer. “{twin}” stays in the list, and Glide still finds the computer at {} too.", r.address);
                    self.view.ask(format!("Combine “{}” with “{twin}”?", r.name), text, "Combine", Action::Combine(id));
                }
            }
            Action::Combine(id) => {
                let mut stays = None;
                self.change(|c| stays = c.combine(&id));
                self.refresh(hub, stays.or(Some(id)));
            }
            Action::AskRemove(id) => self.ask_remove(hub, id),
            Action::Remove(id) => {
                // The selection stays in its place: the next row, else the one before.
                let rows = &self.view.rows;
                let next = rows.iter().position(|r| r.id == id).and_then(|i| rows.get(i + 1).or(i.checked_sub(1).and_then(|i| rows.get(i)))).map(|r| r.id.clone());
                self.change(|c| {
                    logic::remove(c, &id);
                });
                self.refresh(hub, next);
            }
            Action::AskUnpair(id) => {
                if let Some(r) = self.view.row(&id).filter(|r| r.paired).cloned() {
                    self.view.ask(format!("Unpair “{}”?", r.name), "Glide forgets its key, for every address it was reached at. The next time it connects to it, you pair the two again with a code.".into(), "Unpair", Action::Unpair(id));
                }
            }
            Action::Unpair(id) => {
                if let Some(r) = self.view.row(&id).cloned() {
                    let peer = if is_ts(&r) { self.peer(&r) } else { None };
                    if let Err(e) = store().try_update(|c| match &peer {
                        Some((_, address)) => {
                            c.forget(&crate::net::parse_addr(address).to_ascii_lowercase());
                        }
                        None => {
                            logic::unpair(c, &id);
                        }
                    }) {
                        self.view.tell("Pairing not removed", format!("Glide couldn’t save this change, so the pairing still holds.\n\n{e}"));
                    }
                }
                self.refresh(hub, Some(id));
            }
            Action::Test { address, turn } => self.test(&address, turn),
            Action::Save { editing, draft } => {
                self.save(hub, editing, &draft);
            }
            Action::AddAndConnect(draft) => {
                let id = self.save(hub, None, &draft)?;
                return self.connect(&id, hub);
            }
            Action::Cancel(id) => {
                hub.cancel(&id);
                self.refresh(hub, Some(id));
            }
            Action::Wake(id) => {
                let c = store().config;
                if let Some(s) = logic::get(&c, &id) {
                    let (title, text) = power::wake_now(&s.name, power::saved_cards(&c, &s.pin_key(c.listen_port)));
                    self.view.tell(&title, text);
                }
            }
            Action::Settings => return Some(Go::Settings),
            Action::ThisComputer => return Some(Go::ThisComputer),
            // No organization's computers here yet, and the package manager updates Glide. The window is closed as
            // every other on this desktop.
            Action::Organization | Action::Update(_) | Action::Close => {}
        }
        None
    }

    fn change(&mut self, f: impl FnOnce(&mut Config)) {
        if let Err(e) = store().try_update(f) {
            self.view.tell("Not saved", format!("Glide couldn’t save this change.\n\n{e}"));
        }
    }

    fn connect(&mut self, id: &str, hub: &Hub) -> Option<Go> {
        let r = self.view.row(id).filter(|r| r.supported).cloned()?;
        if !is_ts(&r) {
            return Some(Go::Session(r.id));
        }
        let (name, address) = self.peer(&r).filter(|_| self.lan_allowed)?;
        let mut saved = Err(String::new());
        self.change(|c| saved = tailscale::find_or_save_peer(c, &name, &address));
        match saved {
            Ok(id) => {
                self.refresh(hub, Some(id.clone()));
                Some(Go::Session(id))
            }
            Err(e) => {
                self.view.tell("Can’t connect", e);
                None
            }
        }
    }

    /// A Tailscale row's name and address.
    fn peer(&self, r: &Row) -> Option<(String, String)> {
        let id = r.id.strip_prefix(TS_ROW_PREFIX)?;
        let st = self.tailscale.as_ref()?;
        let peer = st.peers.iter().find(|p| p.id == id)?;
        Some((peer.display_name().to_string(), peer.preferred_address(st.magic_dns_enabled)?.to_string()))
    }

    fn ask_remove(&mut self, hub: &Hub, id: String) {
        let c = store().config;
        let (Some(r), Some(s)) = (self.view.row(&id), logic::get(&c, &id)) else { return self.refresh(hub, None) };
        let shared = c.is_used(&s.pin_key(c.listen_port), Some(&s.id));
        let text = match (r.paired, shared) {
            (false, _) => "It is only taken out of this list. The other computer isn’t changed.",
            (true, true) => "Its pairing is kept: another entry in the list is the same computer.",
            (true, false) => "Its pairing is forgotten too: if you add this computer again, you pair the two again with a code.",
        };
        self.view.ask(format!("Remove “{}”?", s.name), text.into(), "Remove", Action::Remove(id));
    }

    fn test(&mut self, address: &str, turn: u64) {
        let addr = match crate::setup::normalize_address(address) {
            Ok(a) => a,
            Err(e) => return self.view.tested(turn, Err(e)),
        };
        let post = self.post.clone();
        std::thread::spawn(move || {
            let r = match crate::setup::test_reachable(&addr, TEST_LIMIT) {
                Ok(sa) => Ok(format!("The computer answers on port {}.", sa.port())),
                Err(e) => Err(format!("{e}.")),
            };
            post.send(News::Tested(turn, r));
        });
    }

    fn save(&mut self, hub: &Hub, editing: Option<String>, draft: &Draft) -> Option<String> {
        // Nobody can connect to this window, so it has to know where the other computer is.
        if draft.address.trim().is_empty() {
            self.view.refused(Field::Address, "Enter the computer’s address.".into());
            return None;
        }
        let mut store = store();
        let mut res = logic::validate(&store.config, draft, editing.as_deref()).map(|_| String::new());
        if res.is_ok() {
            let saved = store.try_update(|c| {
                res = match &editing {
                    Some(id) => logic::update(c, id, draft).map(|_| id.clone()),
                    None => logic::add(c, draft),
                }
            });
            if let Err(e) = saved {
                self.view.refused(Field::Address, format!("Glide couldn’t save this: {e}"));
                return None;
            }
        }
        match res {
            Ok(id) => {
                self.view.saved();
                self.show(hub, id.clone());
                Some(id)
            }
            Err((field, why)) => {
                self.view.refused(field, why);
                None
            }
        }
    }
}

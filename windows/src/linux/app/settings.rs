//! The settings page, with this computer's part. What it looks like is `ui::settings`, the rules are
//! `settings`; this does what the user chose. A change is saved at once, and the open sessions follow it.

use super::computers::store;
use super::host::{self, ThisComputer};
use super::hub::Hub;
use crate::away::link::Link;
use crate::away::settings as away;
use crate::host::files::FileDesk;
use crate::host::linux::files::Desk;
use crate::ipc::AgentStatus;
use crate::licenses;
use crate::linux::socket;
use crate::settings::{self as logic, Draft, Running, Settings};
use crate::ui::settings::{Action, Facts, Place, Settings as View, NO_LINK};
use crate::ui::System;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Where the packages put them.
const LICENSES: &str = "/usr/share/licenses/glide-remote-desktop";

/// What the page can't do itself.
pub enum Go {
    Back,
    Copy(Action, String),
}

/// Found out while the window opens.
#[derive(Clone, Default)]
pub struct Known {
    /// Only the processor decodes here, and pictures of one size.
    pub one_size: bool,
    pub fingerprint: String,
}

pub struct Page {
    pub view: View,
    /// What the file holds.
    saved: Settings,
    /// Which file that was. None: not looked yet, so it is read once more.
    file: Stamp,
}

/// Tells a file from the one that replaced it.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &str) -> Stamp {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.ino()))
}

/// The packages' file, or a new one in Glide's own folder `own`: in the shared one for temporary files, another
/// user could have put a link in its place.
fn licenses_file(packaged: &Path, own: &Path) -> Result<PathBuf, String> {
    let file = packaged.join(licenses::FILE);
    if file.is_file() { Ok(file) } else { licenses::file(None, own).map_err(|e| e.to_string()) }
}

/// In the user's program for texts.
fn show_licenses() -> Result<(), String> {
    let file = socket::folder().and_then(|own| licenses_file(Path::new(LICENSES), &own));
    file.and_then(crate::linux::open).map_err(|e| format!("The licenses can’t be shown: {e}"))
}

impl Page {
    pub fn new(place: Place, known: &Known, this: &ThisComputer, status: Option<&AgentStatus>) -> Page {
        let store = store();
        let signin = host::signin();
        let saved = Settings::from_config(&store.config, signin.on);
        let facts = Facts {
            system: System::Linux,
            back: true,
            one_size: known.one_size,
            host: Some(this.facts(status)),
            signin,
            has_host: true,
            usb_disabled: true,
            default_dir: Desk.download_dir(None).display().to_string(),
            config_path: store.path().map(|p| p.display().to_string()).unwrap_or_default(),
            fingerprint: known.fingerprint.clone(),
            paired_macs: logic::paired_rows(&store.config, &saved.paired),
            ..Default::default()
        };
        Page { view: View::new(facts, Draft::from_settings(&saved), place), saved, file: None }
    }

    /// Shows what is so now. Whether anything changed.
    pub fn follow(&mut self, known: &Known, this: &ThisComputer, status: Option<&AgentStatus>) -> bool {
        let f = &mut self.view.facts;
        let host = Some(this.facts(status));
        let same = f.host == host && f.one_size == known.one_size && f.fingerprint == known.fingerprint;
        if !same {
            f.host = host;
            f.one_size = known.one_size;
            f.fingerprint.clone_from(&known.fingerprint);
        }
        self.read_again() || !same
    }

    /// A session's menu changes settings too, next to this window. What is being typed here stays.
    fn read_again(&mut self) -> bool {
        let file = stamp(&self.view.facts.config_path);
        if file == self.file || self.view.typing() {
            return false;
        }
        self.file = file;
        let store = store();
        let now = Settings::from_config(&store.config, self.saved.autostart);
        if now == self.saved {
            return false;
        }
        self.view.facts.paired_macs = logic::paired_rows(&store.config, &now.paired);
        self.view.renew(Draft::from_settings(&now));
        self.saved = now;
        true
    }

    /// The page goes away: what was being typed counts, if it can.
    pub fn close(&mut self, hub: &Hub) {
        if self.view.typing() && logic::validate(&self.view.draft).is_ok() {
            self.save(hub);
        }
    }

    pub fn act(&mut self, a: Action, hub: &std::sync::Arc<Hub>, this: &mut ThisComputer, port: u16) -> Option<Go> {
        let facts = &self.view.facts;
        match a {
            Action::Save => self.save(hub),
            Action::OpenConfig => {
                if let Err(e) = crate::linux::open(&facts.config_path) {
                    self.view.say(format!("The file couldn’t be opened: {e}"), true);
                }
            }
            Action::Unpair(key) => {
                self.view.draft.values.paired.retain(|k| *k != key);
                self.save(hub);
            }
            Action::Reset => {
                self.view.draft = Draft::from_settings(&self.view.draft.values.reset());
                self.save(hub);
            }
            Action::CopyViewerKey => return Some(Go::Copy(a, facts.fingerprint.clone())),
            Action::CopyAddress => return facts.host.as_ref()?.address.clone().map(|t| Go::Copy(a, t)),
            Action::CopyKey => return facts.host.as_ref()?.key.clone().map(|t| Go::Copy(a, t)),
            Action::CopyFirewall => return facts.host.as_ref()?.firewall.as_ref()?.command.clone().map(|t| Go::Copy(a, t)),
            Action::Close => return Some(Go::Back),
            Action::Allow(on) => {
                let hub = hub.clone();
                this.allow(on, move || hub.end_host());
            }
            Action::ShowFiles(on) => {
                self.tried(host::show_files(on));
            }
            Action::EndFiles(id) => hub.end_files(id),
            Action::AllowPower(on) => self.tried(host::switch("power", on)),
            Action::AllowPrivacy(on) => self.tried(host::switch("privacyScreen", on)),
            Action::Anywhere(text) => match Link::parse(&text) {
                Some(l) => {
                    self.view.link_taken();
                    self.tried(host::anywhere(|p| away::set(p, &l)));
                }
                None if text.is_empty() => self.view.link_taken(),
                None => self.view.refused_link(NO_LINK.into()),
            },
            Action::AnywhereOff => self.tried(host::anywhere(away::turn_off)),
            Action::AnywhereSeen => self.tried(host::anywhere(away::seen)),
            Action::Licenses => self.tried(show_licenses()),
            Action::Pairing(on) => hub.pairing(on),
            Action::Remove(key) => {
                self.tried(this.remove(&key));
            }
            Action::RepairFirewall => self.view.ask("Let Glide through the firewall?".into(), this.firewall_question(port), "Continue", Action::RepairNow),
            Action::RepairNow => this.allow_in_firewall(port),
            // None of them is offered here.
            Action::Browse | Action::CheckFirewall | Action::MoveFirewall | Action::GetAddon | Action::AllowSecure | Action::RemoveSecure(_) | Action::Update(_) => {}
        }
        None
    }

    fn tried(&mut self, r: Result<(), String>) {
        if let Err(e) = r {
            self.view.say(e, true);
        }
    }

    /// Checks, saves and uses the draft. If that fails nothing of it holds, and the page says why.
    fn save(&mut self, hub: &Hub) {
        let v = &mut self.view;
        let mut after = match logic::validate(&v.draft) {
            Ok(s) => s,
            Err((field, why)) => return v.refused(field, why),
        };
        let before = &self.saved;
        let ch = logic::diff(before, &after, &Running { audio: true, ..Default::default() });
        if !ch.any {
            return v.saved(Draft::from_settings(&after), None);
        }
        let mut fail = |why: String| v.failed(Draft::from_settings(before), format!("This couldn’t be saved, so nothing changed. {why}"));
        if let Some(Err(e)) = ch.autostart.map(host::set_signin) {
            return fail(e);
        }
        let mut store = store();
        if let Err(e) = store.update_or_undo(|c| logic::apply(c, before, &after)) {
            if ch.autostart.is_some() {
                let _ = host::set_signin(before.autostart);
            }
            return fail(e.to_string());
        }
        after.paired = store.config.pinned_hosts.keys().cloned().collect();
        hub.settings(&ch.live);
        let later = (hub.has_sessions() && !ch.restart.is_empty()).then(|| format!("The new setting for {} holds from the next connection on.", logic::join_words(&ch.restart)));
        v.facts.paired_macs = logic::paired_rows(&store.config, &after.paired);
        v.saved(Draft::from_settings(&after), later);
        self.saved = after;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_licenses_never_go_to_a_shared_folder() {
        let dir = std::env::temp_dir().join(format!("glide-show-licenses-{}", std::process::id()));
        let (packaged, own) = (dir.join("packaged"), dir.join("own"));
        std::fs::create_dir_all(&packaged).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        let made = licenses_file(&packaged, &own).unwrap();
        assert!(made.starts_with(&own) && made.is_file());
        std::fs::write(packaged.join(licenses::FILE), "x").unwrap();
        assert_eq!(licenses_file(&packaged, &own), Ok(packaged.join(licenses::FILE)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

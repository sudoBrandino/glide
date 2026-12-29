//! What Settings → This computer says about administrator prompts and the lock screen. `win::settings` asks, `ui::settings`
//! draws, and `win::secure_screens` of the app is between them.

use super::broker::{Key, Permissions};
use super::store::{hex, unhex, Entry};
use crate::ui::settings::{Allowed, Secure};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Glide wasn't installed for all users, so there are no services.
    NotInstalled,
    /// Installed for this account only: offer the guided switch to the machine installer.
    PerUser { narrowed_firewall: bool, waiting: bool },
    /// Installed from the Microsoft Store: cannot include Windows services.
    Store,
    /// Whoever manages the PC doesn't allow it.
    Policy,
    /// The services are off. Nobody can use anything then, but the list can have old entries, which only administrators can
    /// read.
    Off,
    /// The services come from another version, and this Glide doesn't understand them. `older`: they are the older ones.
    OtherVersion { older: bool },
    /// Who is allowed for this account, and whether a set-up window is open now.
    On { set_up: bool, viewers: Vec<Entry> },
}

/// Where the user downloads the all-users MSI installer themselves (Glide never downloads or
/// starts an unsigned installer for a SYSTEM service).
pub const RELEASES_URL: &str = "https://github.com/sudoBrandino/glide/releases/latest";

const SWITCH_BUTTON: &str = "Switch to Glide for all users\u{2026}";

/// What Step 1 of the guided switch tells the user before opening the Releases page.
pub fn switch_guide_text(narrowed_firewall: bool) -> String {
    let mut text = String::from(
        "Your settings, paired computers, saved computers, keys and USB sharing stay as they are.\n\n\
         Glide opens the GitHub Releases page instead of downloading the installer for you. Download the .msi installer for all users, verify its SHA-256 checksum against the release\u{2019}s checksums file, and run it (Windows asks for an administrator).\n\n\
         Once it finishes and no session is running, Glide switches over by itself and opens set-up. If Glide is pinned to the taskbar, you\u{2019}ll need to pin the new Glide again.",
    );
    if narrowed_firewall {
        text.push_str(
            "\n\nWindows Firewall: your current rules for Glide are narrower than the defaults. The installer\u{2019}s standard Private and Domain rules apply until set-up moves your custom rules.",
        );
    }
    text
}

/// How the set-up window ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Allowed,
    NotAllowed,
    /// There is another one, of this account or of another.
    Busy,
    /// Windows didn't start it, because the person said no.
    Refused,
    /// Nobody was allowed, and this service doesn't stop.
    Runs(&'static str),
    Failed,
}

/// None: there is nothing to show. `open`: Windows' question or the set-up window that these settings opened.
pub fn shown(state: &Result<State, String>, open: bool) -> Option<Secure> {
    let (viewers, set_up, head, note, button, can) = match state {
        Ok(State::NotInstalled) => return None,
        Ok(State::PerUser { narrowed_firewall, waiting }) => {
            let (head, note) = if *waiting {
                ("Waiting for Glide for all users\u{2026}", PER_USER_WAITING)
            } else if *narrowed_firewall {
                ("Needs Glide for all users", PER_USER_NARROWED)
            } else {
                ("Needs Glide for all users", PER_USER)
            };
            (&[][..], false, head, note, SWITCH_BUTTON, !*waiting)
        }
        Ok(State::Store) => (&[][..], false, "Not available in the Microsoft Store version", STORE, "", false),
        Ok(State::Policy) => (&[][..], false, "Turned off", "Your organization has turned this off.", "", false),
        Ok(State::Off) => (&[][..], false, "Turned off", ABOUT, "", true),
        Ok(State::On { set_up, viewers }) => (&viewers[..], *set_up, if viewers.is_empty() { "No computer is allowed yet" } else { "Allow another computer" }, ABOUT, "", true),
        // Set-up would open, but nothing could be used after it.
        Ok(State::OtherVersion { older }) => (&[][..], false, "Turned off until Glide is updated", if *older { OLD_SERVICES } else { OLD_GLIDE }, "", false),
        // Set-up starts services that have stopped, and then it can be right again.
        Err(_) => (&[][..], false, "Not available right now", "Glide can\u{2019}t see at the moment who is allowed. Restart this PC if that doesn\u{2019}t change.", "", true),
    };
    let open = open || set_up;
    Some(Secure {
        allowed: viewers.iter().map(|e| Allowed { key: hex(&e.viewer), name: e.name.clone(), may: may(e.may).into() }).collect(),
        head: head.into(),
        note: if open && button.is_empty() { "The set-up window is open." } else { note }.into(),
        button: button.into(),
        can_set_up: can && !open,
    })
}

const ABOUT: &str = "It can then use this PC\u{2019}s lock screen or answer its administrator prompts. You allow it here at the PC, and Windows asks for an administrator.";
const PER_USER: &str = "This needs Glide\u{2019}s Windows services, which only the installer for all users includes. Your settings, pairings and saved computers stay as they are.";
const PER_USER_NARROWED: &str = "This needs Glide\u{2019}s Windows services, which only the installer for all users includes. Your Windows Firewall rules for Glide are narrower than the defaults, so the installer\u{2019}s standard rules apply until set-up moves them.";
const PER_USER_WAITING: &str = "Finish installing Glide for all users. Once it is installed and no session is running, Glide switches over by itself.";
const STORE: &str = "The Microsoft Store version doesn\u{2019}t include Windows services. Install Glide for all users (.msi) from GitHub Releases to use administrator prompts and the lock screen.";

const OLD_SERVICES: &str = "This Glide is newer than its Windows services, which only the installer can replace. Install the newest .msi from getglide.dev. Computers that are allowed stay allowed.";
const OLD_GLIDE: &str = "Glide\u{2019}s Windows services are newer than this Glide. Close Glide and open it again. If that doesn\u{2019}t change anything, update it.";

fn may(p: Permissions) -> &'static str {
    match (p.lock, p.prompts) {
        (true, true) => "Lock screen and administrator prompts",
        (true, false) => "Lock screen",
        (false, true) => "Administrator prompts",
        (false, false) => "Nothing",
    }
}

/// What to say when it is over, and whether that is a problem. None: the person knows.
pub fn said(end: End) -> Option<(String, bool)> {
    let text = match end {
        End::Allowed | End::NotAllowed | End::Refused => return None,
        End::Busy => "Set-up is open already, maybe for another account on this PC.".into(),
        End::Runs(service) => format!("No computer was allowed, but the Windows service {service} is still running. Restart this PC to stop it."),
        End::Failed => "Set-up couldn\u{2019}t be opened. Try again, or restart this PC.".into(),
    };
    Some((text, true))
}

/// The key of a row, as `shown` gave it.
pub fn key(row: &str) -> Option<Key> {
    unhex(row)
}

#[cfg(test)]
mod tests {
    use super::super::store::tests::{entry, KIM};
    use super::*;

    #[test]
    fn what_the_page_shows() {
        assert_eq!(shown(&Ok(State::NotInstalled), false), None);
        let p = shown(&Ok(State::Policy), false).unwrap();
        assert!(!p.can_set_up && p.note.contains("organization"));
        // Nobody may think that the list is empty when nobody can read it.
        let p = shown(&Ok(State::Off), false).unwrap();
        assert_eq!((p.can_set_up, p.head.as_str()), (true, "Turned off"));
        assert_eq!(shown(&Ok(State::On { set_up: false, viewers: vec![] }), false).unwrap().head, "No computer is allowed yet");
        let p = shown(&Err("no".into()), false).unwrap();
        assert!(p.head == "Not available right now" && p.can_set_up && p.allowed.is_empty());
        // Restarting the PC doesn't help here, and it says which side is the old one.
        let [old, new] = [true, false].map(|older| shown(&Ok(State::OtherVersion { older }), false).unwrap());
        assert!(!old.can_set_up && !new.can_set_up && old.head == new.head && old.allowed.is_empty());
        assert!(old.note.contains(".msi") && new.note.contains("open it again"));
        let on = |set_up| Ok(State::On { set_up, viewers: vec![Entry { name: "Studio Mac".into(), ..entry(3, KIM) }] });
        let p = shown(&on(false), false).unwrap();
        assert_eq!((p.allowed[0].name.as_str(), key(&p.allowed[0].key)), ("Studio Mac", Some(entry(3, KIM).viewer)));
        assert!(p.can_set_up);
        // One at a time, whoever opened it.
        for p in [shown(&on(true), false), shown(&on(false), true), shown(&Ok(State::Off), true)] {
            assert!(!p.unwrap().can_set_up);
        }
        assert_eq!(key("somebody"), None);
    }

    #[test]
    fn a_service_that_still_runs_is_named() {
        let (text, problem) = said(End::Runs("GlideSecure")).unwrap();
        assert!(problem && text.contains("GlideSecure ") && text.contains("Restart this PC"));
        assert_eq!([End::Allowed, End::NotAllowed, End::Refused].map(said), [None, None, None]);
    }

    #[test]
    fn every_permission_has_its_words() {
        let all = [(true, true), (true, false), (false, true), (false, false)].map(|(lock, prompts)| may(Permissions { prompts, lock }));
        assert!(all.iter().enumerate().all(|(n, a)| !all[..n].contains(a)));
    }

    #[test]
    fn per_user_and_store_installs_explain_how_to_switch() {
        let plain = shown(&Ok(State::PerUser { narrowed_firewall: false, waiting: false }), false).unwrap();
        assert!(plain.can_set_up && plain.allowed.is_empty());
        assert_eq!(plain.button, SWITCH_BUTTON);
        assert_eq!(plain.head, "Needs Glide for all users");
        assert!(!plain.note.contains("narrower"), "{}", plain.note);

        let narrowed = shown(&Ok(State::PerUser { narrowed_firewall: true, waiting: false }), false).unwrap();
        assert!(narrowed.can_set_up && narrowed.button == SWITCH_BUTTON);
        assert!(narrowed.note.contains("narrower") && narrowed.note.contains("standard rules"), "{}", narrowed.note);

        // Confirmation dialog open: button disabled, note stays on switching instead of saying set-up is open.
        let asking = shown(&Ok(State::PerUser { narrowed_firewall: false, waiting: false }), true).unwrap();
        assert!(!asking.can_set_up && !asking.note.contains("set-up window is open"));

        for nf in [false, true] {
            let waiting = shown(&Ok(State::PerUser { narrowed_firewall: nf, waiting: true }), false).unwrap();
            assert!(!waiting.can_set_up && waiting.head.contains("Waiting") && waiting.button == SWITCH_BUTTON);
        }

        let store = shown(&Ok(State::Store), false).unwrap();
        assert!(!store.can_set_up && store.button.is_empty() && store.allowed.is_empty());
        assert!(store.note.contains("Microsoft Store") && store.note.contains("Windows services"), "{}", store.note);

        assert_eq!(RELEASES_URL, "https://github.com/sudoBrandino/glide/releases/latest");
        let guide = switch_guide_text(false);
        assert!(guide.contains("SHA-256") && guide.contains("taskbar") && guide.contains("USB sharing") && !guide.contains("narrower"), "{guide}");
        let guide_narrowed = switch_guide_text(true);
        assert!(guide_narrowed.contains("narrower") && guide_narrowed.contains("Private and Domain"), "{guide_narrowed}");
    }
}

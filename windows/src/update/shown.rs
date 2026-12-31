//! What the windows show about updates: a card in Settings, and a banner over the computers when
//! there is something to say or to answer.

use super::flow::Doing;
use super::list::List;
use super::memory::Memory;
use super::swap::OldOne;
use super::words;
use crate::protocol::{UpdateStep, Updates};

/// What the user can choose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    /// The answer to "Let Glide look for new versions?", also as a switch in Settings.
    Daily(bool),
    FromViewers(bool),
    Look,
    Install,
    /// Close the windows to other computers and go on.
    Now,
    Cancel,
    /// Close the message.
    Dismiss,
    /// Not now: hidden until Glide starts again.
    Later,
    /// Settings has the whole list.
    Whatsnew,
    /// Open Glide’s page.
    Site,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub title: String,
    pub text: String,
    /// Something went wrong.
    pub problem: bool,
    /// Working on it: how far (0–1), or None while that isn't known.
    pub busy: Option<Option<f32>>,
    /// The first is the one to choose.
    pub buttons: Vec<(Do, String)>,
    /// What closes it with ×.
    pub close: Option<Do>,
}

/// The part of Settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub state: Shown,
    /// "New in 1.0.1", then one line for each change.
    pub notes: Option<(String, Vec<String>)>,
    /// The daily look. None: Glide isn't the one who updates.
    pub daily: Option<bool>,
}

/// Everything there is to know.
pub struct Known<'a> {
    pub who: Updates,
    pub running: &'a str,
    pub doing: &'a Doing,
    pub memory: &'a Memory,
    pub newer: Option<&'a List>,
    /// That version didn't run here, and it is too soon to say again that it is there.
    pub failed: bool,
    /// Waiting only for windows to other computers.
    pub windows: bool,
    pub later: bool,
    /// "14:05", or "11/6/2026, 14:05".
    pub clock: &'a dyn Fn(u64) -> String,
}

pub const DAILY: &str = "Glide asks GitHub, which sees your IP address, as with any download. It sends nothing about you or this computer.";
pub const FROM_VIEWERS: &str = "They only start it: this computer gets the new version itself and checks that it comes from the Glide project.";

/// The way to Glide’s page.
pub const SITE: &str = "https://getglide.dev";

fn site() -> (Do, String) {
    (Do::Site, "Open website".into())
}

fn ours(who: Updates) -> bool {
    matches!(who, Updates::Itself | Updates::NotFromViewers)
}

fn working(k: &Known) -> Option<Shown> {
    let d = k.doing;
    let step = d.step.filter(|_| d.busy())?;
    let cancel = vec![(Do::Cancel, "Cancel".to_string())];
    let v = &d.version;
    Some(match step {
        _ if d.waiting && k.windows => Shown {
            title: format!("Glide {v} is ready"),
            text: "It is installed when you have closed your windows to other computers.".into(),
            buttons: vec![(Do::Now, "Close them now".into()), cancel[0].clone()],
            ..Default::default()
        },
        _ if d.waiting => Shown { title: format!("Glide {v} is ready"), text: "It is installed as soon as nobody is using Glide on this computer.".into(), buttons: cancel, ..Default::default() },
        UpdateStep::Downloading if d.percent == 100 => Shown {
            title: format!("Preparing Glide {v}"),
            text: "Checking the files and saving a copy of this version.".into(),
            busy: Some(None), buttons: cancel, ..Default::default()
        },
        UpdateStep::Downloading => {
            let mut text = format!("{} %", d.percent);
            if let Some(file) = k.newer.filter(|l| l.version == *v).and_then(List::windows) {
                text.push_str(&format!(" of {}", crate::files::human_bytes(file.size)));
            }
            Shown { title: format!("Downloading Glide {v}"), text, busy: Some(Some(f32::from(d.percent) / 100.0)), buttons: cancel, ..Default::default() }
        }
        UpdateStep::Restarting => Shown { title: format!("Installing Glide {v}"), text: "Glide closes and opens again.".into(), busy: Some(None), ..Default::default() },
        _ => Shown { title: "Looking for a new version…".into(), busy: Some(None), buttons: cancel, ..Default::default() },
    })
}

fn failure(k: &Known) -> Option<Shown> {
    let step = k.doing.step.filter(|s| s.failed())?;
    // A failed check never gives permission to install, even if a previous check found an update.
    let retry = if k.newer.is_some_and(|l| l.version == k.doing.version) { Do::Install } else { Do::Look };
    Some(Shown { title: words::here(step).into(), text: k.doing.why.clone(), problem: true, buttons: vec![(retry, "Try again".into())], close: Some(Do::Dismiss), ..Default::default() })
}

/// ByHand also covers portable copies that can't update themselves. Only name the MSI
/// when its registered path matches this program. Settings refreshes on every tick.
fn this_is_msi() -> bool {
    #[cfg(windows)]
    {
        static MSI: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *MSI.get_or_init(|| std::env::current_exe().is_ok_and(|exe| crate::win::glide_app::msi_installed(&exe)))
    }
    #[cfg(not(windows))]
    false
}

fn external_card(k: &Known, msi: bool) -> Option<Card> {
    let (source, text) = words::owner(k.who, msi)?;
    let buttons = if k.who == Updates::ByHand { vec![site()] } else { vec![] };
    let state = Shown { title: format!("Glide {} ({source})", k.running), text: text.into(), buttons, ..Default::default() };
    Some(Card { state, ..Default::default() })
}

pub fn card(k: &Known) -> Card {
    if let Some(c) = external_card(k, k.who == Updates::ByHand && this_is_msi()) {
        return c;
    }
    let look = vec![(Do::Look, "Look now".to_string())];
    let state = working(k).or_else(|| failure(k).map(|f| Shown { close: None, ..f })).unwrap_or_else(|| match k.newer {
        Some(l) if k.memory.failed.as_ref().is_some_and(|f| f.version == l.version) => {
            Shown { title: format!("Glide {} is here", l.version), text: words::FAILED_BEFORE.into(), buttons: vec![(Do::Install, "Try again".into())], ..Default::default() }
        }
        Some(l) => {
            let mut text = format!("You have {}.", k.running);
            if let Some(file) = l.windows() {
                text.push_str(&format!(" The download is {}.", crate::files::human_bytes(file.size)));
            }
            Shown { title: format!("Glide {} is here", l.version), text, buttons: vec![(Do::Install, "Update".into()), look[0].clone()], ..Default::default() }
        }
        None => {
            let (title, text) = match k.memory.looked {
                0 => ("Glide hasn’t looked for a new version yet".into(), String::new()),
                at => ("Glide is up to date".into(), format!("Last looked: {}.", (k.clock)(at))),
            };
            Shown { title, text, buttons: look, ..Default::default() }
        }
    });
    let notes = k.newer.filter(|l| !l.notes.is_empty()).map(|l| (format!("New in {}", l.version), l.notes.iter().map(|n| n.text.clone()).collect()));
    Card { state, notes, daily: Some(k.memory.look == Some(true)) }
}

pub fn banner(k: &Known) -> Option<Shown> {
    let news = k.memory.news.as_ref().map(|n| {
        let (title, text) = words::news(n, &(k.clock)(n.at));
        let buttons = if n.why.is_some() && n.old == OldOne::Gone { vec![site()] } else { vec![] };
        Shown { title, text, problem: n.why.is_some(), buttons, close: Some(Do::Dismiss), ..Default::default() }
    });
    // A background check has nothing to announce. Don't leave an old Update button live during it.
    if k.doing.step == Some(UpdateStep::Looking) && !k.doing.checking_to_install {
        return news;
    }
    if let Some(s) = working(k).or(news) {
        return Some(s);
    }
    if !ours(k.who) {
        return None;
    }
    if let Some(s) = failure(k) {
        return Some(s);
    }
    if let Some(l) = k.newer.filter(|_| !k.later && !k.failed) {
        return Some(Shown {
            title: format!("Glide {} is here", l.version),
            text: l.notes.first().map(|n| n.text.clone()).unwrap_or_else(|| format!("You have {}.", k.running)),
            buttons: vec![(Do::Install, "Update".into()), (Do::Whatsnew, "What’s new".into())],
            close: Some(Do::Later),
            ..Default::default()
        });
    }
    k.memory.look.is_none().then(|| Shown {
        title: "Let Glide look for new versions?".into(),
        text: format!("Once a day. {DAILY} You can change this in Settings."),
        buttons: vec![(Do::Daily(true), "Yes".into()), (Do::Daily(false), "No thanks".into())],
        ..Default::default()
    })
}

#[cfg(test)]
pub mod tests {
    use super::super::list::{Download, Kind, Note};
    use super::super::memory::News;
    use super::*;

    fn list() -> List {
        List { key: String::new(), version: "1.0.1".into(), date: String::new(), number: 1, files: vec![], notes: vec![Note { kind: Kind::New, text: "Several screens.".into() }] }
    }

    fn with(who: Updates, doing: Doing, memory: Memory, newer: Option<List>, mut f: impl FnMut(&Known)) {
        f(&Known { who, running: "1.0.0", doing: &doing, memory: &memory, newer: newer.as_ref(), failed: false, windows: false, later: false, clock: &|_| "14:05".into() });
    }

    /// What the windows show at some moments, for their pictures.
    pub fn moments() -> Vec<(&'static str, Card, Option<Shown>)> {
        let mut all = Vec::new();
        let mut add = |name, who, doing, memory, newer| with(who, doing, memory, newer, |k| all.push((name, card(k), banner(k))));
        let yes = Memory { look: Some(true), looked: 5, ..Default::default() };
        let mut new = list();
        new.notes.push(Note { kind: Kind::New, text: "Glide updates itself. It tells you when there is a new version, and installs it when you say so.".into() });
        let loading = Doing { step: Some(UpdateStep::Downloading), percent: 40, version: "1.0.1".into(), ..Default::default() };
        let failed = Doing { step: Some(UpdateStep::BadDownload), version: "1.0.1".into(), why: "Glide-1.0.1-windows-x64.zip isn’t the file the Glide project published".into(), ..Default::default() };
        let news = News { version: "1.0.0".into(), by: Some("Studio Mac".into()), at: 5, ..Default::default() };
        add("ask", Updates::Itself, Doing::default(), Memory::default(), None);
        add("current", Updates::Itself, Doing::default(), yes.clone(), None);
        add("new", Updates::Itself, Doing::default(), yes.clone(), Some(new.clone()));
        add("loading", Updates::Itself, loading, yes.clone(), Some(new.clone()));
        add("failed", Updates::Itself, failed, yes.clone(), Some(new));
        add("updated", Updates::Itself, Doing::default(), Memory { news: Some(news), ..yes }, None);
        add("store", Updates::Store, Doing::default(), Memory::default(), None);
        add("by-hand", Updates::ByHand, Doing::default(), Memory::default(), None);
        all
    }

    #[test]
    fn asks_once_and_only_where_glide_updates_itself() {
        with(Updates::Itself, Doing::default(), Memory::default(), None, |k| {
            let b = banner(k).unwrap();
            assert!(b.text.contains("GitHub") && b.text.contains("IP address"), "says who is asked and what they see");
            assert_eq!(b.buttons[0].0, Do::Daily(true));
            assert_eq!(card(k).daily, Some(false));
        });
        for look in [Some(true), Some(false)] {
            with(Updates::Itself, Doing::default(), Memory { look, ..Default::default() }, None, |k| assert_eq!(banner(k), None));
        }
        for who in [Updates::Store, Updates::Organization, Updates::Homebrew, Updates::Packages, Updates::ByHand] {
            with(who, Doing::default(), Memory::default(), Some(list()), |k| {
                assert_eq!(banner(k), None);
                let c = card(k);
                assert!(c.daily.is_none() && !c.state.title.is_empty(), "{who:?}");
                assert_eq!(c.state.buttons.iter().map(|b| b.0).collect::<Vec<_>>(), if who == Updates::ByHand { vec![Do::Site] } else { vec![] });
            });
        }
    }

    #[test]
    fn manual_updates_only_name_the_msi_for_a_matching_install() {
        with(Updates::ByHand, Doing::default(), Memory::default(), Some(list()), |k| {
            let msi = external_card(k, true).unwrap();
            let manual = external_card(k, false).unwrap();
            assert!(msi.state.title.contains("all-users MSI"));
            assert!(msi.state.text.contains("full MSI") && msi.state.text.contains("Uninstalling first"));
            assert!(!msi.state.text.contains("ZIP"));
            assert!(!manual.state.title.contains("MSI") && !manual.state.title.contains("portable"));
            assert!(manual.state.text.contains("For a portable copy") && manual.state.text.contains("ZIP"));
            for c in [msi, manual] {
                assert!(c.state.title.contains(k.running));
                assert_eq!(c.state.buttons, [site()]);
                assert!(c.daily.is_none() && c.notes.is_none());
            }
        });
    }

    #[test]
    fn the_update_owner_takes_precedence_over_the_installer() {
        for (who, action) in [
            (Updates::Store, "Microsoft Store"),
            (Updates::Organization, "administrator"),
            (Updates::Packages, "glide-remote-desktop"),
        ] {
            with(who, Doing::default(), Memory::default(), Some(list()), |k| {
                let c = card(k);
                assert_eq!(external_card(k, true), Some(c.clone()));
                assert!(c.state.title.contains(k.running) && c.state.text.contains(action));
                assert!(c.state.buttons.is_empty() && c.daily.is_none() && c.notes.is_none());
            });
        }
    }

    /// A self-updating copy already shows its version under About Glide.
    #[test]
    fn up_to_date() {
        for (looked, says) in [(0, "hasn’t looked"), (5, "up to date")] {
            with(Updates::Itself, Doing::default(), Memory { looked, ..Default::default() }, None, |k| {
                let s = card(k).state;
                assert!(s.title.contains(says) && !s.title.contains(k.running), "{}", s.title);
                assert_eq!(s.text.contains("14:05"), looked > 0);
            });
        }
    }

    #[test]
    fn the_old_version_is_gone() {
        for (old, buttons) in [(OldOne::Gone, vec![site()]), (OldOne::Back, vec![])] {
            let news = News { version: "1.0.1".into(), why: Some("it stopped".into()), old, at: 5, ..Default::default() };
            with(Updates::Itself, Doing::default(), Memory { news: Some(news), ..Default::default() }, None, |k| assert_eq!(banner(k).unwrap().buttons, buttons));
        }
    }

    #[test]
    fn a_new_version() {
        let m = Memory { look: Some(true), ..Default::default() };
        with(Updates::NotFromViewers, Doing::default(), m.clone(), Some(list()), |k| {
            let b = banner(k).unwrap();
            assert_eq!((b.title.as_str(), b.text.as_str(), b.buttons[0].0), ("Glide 1.0.1 is here", "Several screens.", Do::Install));
            assert_eq!(banner(&Known { later: true, ..*k }), None);
            assert_eq!(card(k).notes.unwrap().1, ["Several screens."]);
        });
        let d = Doing { step: Some(UpdateStep::Downloading), percent: 40, version: "1.0.1".into(), ..Default::default() };
        with(Updates::Itself, d.clone(), m.clone(), Some(list()), |k| assert_eq!(banner(k).unwrap().busy, Some(Some(0.4))));
        with(Updates::Itself, Doing { waiting: true, ..d }, m.clone(), Some(list()), |k| {
            assert_eq!(banner(k).unwrap().buttons.len(), 1);
            assert_eq!(banner(&Known { windows: true, ..*k }).unwrap().buttons[0].0, Do::Now);
        });
        with(Updates::Itself, Doing { step: Some(UpdateStep::NoRoom), why: "disk".into(), ..Default::default() }, m, Some(list()), |k| {
            assert!(banner(k).unwrap().problem && card(k).state.problem);
        });
    }

    #[test]
    fn retry_only_installs_after_an_install_attempt() {
        for (step, version, retry) in [
            (UpdateStep::Unchecked, "", Do::Look),
            (UpdateStep::NoRoom, "", Do::Look),
            (UpdateStep::BadDownload, "1.0.1", Do::Install),
            (UpdateStep::NoRoom, "1.0.1", Do::Install),
            (UpdateStep::BadDownload, "1.0.2", Do::Look),
        ] {
            let doing = Doing { step: Some(step), version: version.into(), ..Default::default() };
            with(Updates::Itself, doing, Memory::default(), Some(list()), |k| {
                assert_eq!(card(k).state.buttons[0].0, retry);
                assert_eq!(banner(k).unwrap().buttons[0].0, retry);
                assert_eq!(banner(&Known { newer: None, ..*k }).unwrap().buttons[0].0, Do::Look);
            });
        }
    }

    #[test]
    fn from_checking_to_preparing() {
        let mut release = list();
        release.files.push(Download { system: "windows-x64", name: String::new(), size: 5_500_000, sha256: [0; 32], contents: vec![] });
        with(Updates::Itself, Doing::default(), Memory::default(), Some(release), |k| {
            assert!(card(k).state.text.contains("5.5 MB"));
            let checking = Doing { step: Some(UpdateStep::Looking), ..Default::default() };
            assert!(banner(&Known { doing: &checking, ..*k }).is_none());
            let install = Doing { checking_to_install: true, ..checking };
            assert_eq!(banner(&Known { doing: &install, ..*k }).unwrap().buttons[0].0, Do::Cancel);
            let loading = Doing { step: Some(UpdateStep::Downloading), percent: 50, version: "1.0.1".into(), ..Default::default() };
            assert_eq!(card(&Known { doing: &loading, ..*k }).state.text, "50 % of 5.5 MB");
            let preparing = Doing { percent: 100, ..loading };
            let b = banner(&Known { doing: &preparing, ..*k }).unwrap();
            assert!(b.title.contains("Preparing"));
            assert_eq!((b.busy, b.buttons[0].0), (Some(None), Do::Cancel));
        });
    }

    /// Settings has it at once, so "Look now" never finds something and says nothing.
    #[test]
    fn a_version_that_failed() {
        let failed = super::super::memory::Failed { version: "1.0.1".into(), at: 5 };
        let m = Memory { look: Some(true), failed: Some(failed), ..Default::default() };
        with(Updates::Itself, Doing::default(), m, Some(list()), |k| {
            for failed in [true, false] {
                let k = Known { failed, ..*k };
                assert_eq!(banner(&k).is_none(), failed);
                let s = card(&k).state;
                assert_eq!((s.text.as_str(), s.buttons), (words::FAILED_BEFORE, vec![(Do::Install, "Try again".to_string())]));
            }
        });
    }

    #[test]
    fn says_that_it_was_updated() {
        let news = News { version: "1.0.0".into(), by: Some("Laptop".into()), at: 5, ..Default::default() };
        let m = Memory { look: Some(true), news: Some(news), ..Default::default() };
        // Also where a policy came meanwhile.
        for who in [Updates::Itself, Updates::Organization] {
            with(who, Doing::default(), m.clone(), None, |k| {
                let b = banner(k).unwrap();
                assert!(b.title.contains("“Laptop”") && b.text.contains("14:05") && b.close == Some(Do::Dismiss));
            });
        }
    }
}

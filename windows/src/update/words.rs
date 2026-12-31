//! What Glide says about updates.

use super::memory::News;
use super::swap::OldOne;
use crate::protocol::{UpdateStep, Updates};

/// In the viewer, about the other computer.
pub fn there(name: &str, step: UpdateStep, percent: u8, version: &str) -> String {
    use UpdateStep::*;
    match step {
        Looking | OtherStep => format!("Updating Glide on {name}…"),
        Downloading => format!("Updating Glide on {name}: {percent} %"),
        Restarting => format!("Glide restarts on {name}. You’ll be connected again in a moment."),
        Current => format!("{name} has the newest Glide ({version})."),
        Unchecked => format!("{name} couldn’t find out about new versions. Nothing was changed there."),
        BadDownload => format!("The download didn’t arrive whole on {name}. Nothing was changed there."),
        InUse => format!("Somebody is using Glide on {name}, so it wasn’t updated."),
        Refused => format!("{name} doesn’t let other computers update Glide."),
        NoRoom => format!("Glide couldn’t be replaced on {name}. Is its disk full?"),
        WentBack => format!("The new Glide didn’t run well on {name}, so the old one is back."),
        OtherEnd => format!("Glide wasn’t updated on {name}."),
    }
}

/// In the viewer, after an update that didn't change anything.
pub fn still(name: &str, version: &str) -> String {
    format!("Glide on {name} is still {version}")
}

/// In the viewer: who updates the Glide on the other computer. None: this viewer can start it.
pub fn owner_there(u: Updates) -> Option<&'static str> {
    match u {
        Updates::Itself => None,
        Updates::NotFromViewers => Some("Its settings allow updates only from there."),
        Updates::Homebrew => Some("Homebrew updates it there."),
        Updates::Store => Some("The Microsoft Store updates it there."),
        Updates::Organization => Some("Its organization updates it."),
        Updates::Packages => Some("Its package manager updates it."),
        Updates::ByHand => Some("It has to be updated by hand."),
    }
}

/// `glide update` on Linux: Glide never replaces what a package manager put there.
pub const LINUX: &str = concat!(
    "Glide ", env!("CARGO_PKG_VERSION"), "\n",
    "This command doesn’t check for or install updates.\n",
    "To update, rerun install.sh or use your package manager to install the\n",
    "glide-remote-desktop package from the latest release.\n",
    "https://github.com/sudoBrandino/glide/blob/main/docs/LINUX_HOST.md#update"
);

/// On this computer, why there is no update.
pub fn here(step: UpdateStep) -> &'static str {
    use UpdateStep::*;
    match step {
        Current => "Glide is up to date.",
        Unchecked => "Couldn’t check for a new version.",
        BadDownload => "The download didn’t arrive whole. Nothing was changed.",
        InUse => "Glide is being used, so it wasn’t updated.",
        NoRoom => "Glide couldn’t be replaced.",
        WentBack => "The new version didn’t run well, so the old one is back.",
        _ => "Glide wasn’t updated.",
    }
}

/// Who updates Glide, when it isn't Glide, and what to do for it. `msi`: this copy is the MSI's.
pub fn owner(u: Updates, msi: bool) -> Option<(&'static str, &'static str)> {
    match u {
        Updates::Itself | Updates::NotFromViewers => None,
        Updates::Homebrew => Some(("Homebrew updates Glide", "In Terminal, run brew upgrade --cask glide-host")),
        Updates::Store => Some(("The Microsoft Store updates Glide", "Open the Microsoft Store to check for updates.")),
        Updates::Organization => Some(("Your organization updates Glide", "Ask your administrator for updates.")),
        Updates::Packages => Some(("Your package manager updates Glide", "Run install.sh again or install the newer glide-remote-desktop package.")),
        Updates::ByHand if msi => Some((
            "Update Glide with the newer MSI",
            "On the website, the version link below the download buttons leads to it. Verify it and run it over this installation. Uninstalling first removes Secure Screens access.",
        )),
        Updates::ByHand => Some((
            "This copy doesn’t update itself",
            "Use the same installer as before. For a portable copy, quit Glide from the tray, verify the new ZIP and extract it into the same folder.",
        )),
    }
}

/// The message after an update, on the computer that was updated. `clock`: "14:05".
pub fn news(n: &News, clock: &str) -> (String, String) {
    let by = n.by.as_ref().map(|b| format!(" by “{}”", crate::host::trust::display_name(b))).unwrap_or_default();
    match &n.why {
        None => (format!("Glide was updated to {}{by}", n.version), clock.to_string()),
        Some(why) => {
            let old = match n.old {
                OldOne::Back => format!("The old version is back ({why})."),
                OldOne::Later => format!("The old version isn’t back yet ({why}). Glide tries again the next time it starts."),
                OldOne::Gone => format!("The old version can’t be put back ({why}). Please get Glide again at getglide.dev."),
            };
            (format!("Glide {} didn’t run well here", n.version), format!("{old} {clock}"))
        }
    }
}

/// In Settings: a version that is there, but went back the last time.
pub const FAILED_BEFORE: &str = "It didn’t run well here before, so the old version came back.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_update_reports_the_version_and_explains_the_next_step() {
        assert_eq!(LINUX.lines().next(), Some(concat!("Glide ", env!("CARGO_PKG_VERSION"))));
        assert!(LINUX.contains("doesn’t check for or install updates"));
        assert!(LINUX.contains("install.sh") && LINUX.contains("glide-remote-desktop"));
        assert!(LINUX.ends_with("docs/LINUX_HOST.md#update"));
    }

    #[test]
    fn says_who_and_what() {
        let n = News { version: "1.0.1".into(), by: Some("Lap\u{202e}top".into()), ..Default::default() };
        let (title, _) = news(&n, "14:05");
        assert!(title.starts_with("Glide was updated to 1.0.1 by “Lap") && !title.contains('\u{202e}'), "{title}");
        let failed = News { why: Some("it doesn't listen".into()), ..n };
        let (title, text) = news(&failed, "14:05");
        assert!(title.contains("didn’t run") && text.contains("it doesn't listen"), "{title} {text}");
        for (old, says) in [(OldOne::Later, "isn’t back yet"), (OldOne::Gone, "can’t be put back")] {
            assert!(news(&News { old, ..failed.clone() }, "14:05").1.contains(says));
        }
        assert_eq!(there("Mac", UpdateStep::Downloading, 40, ""), "Updating Glide on Mac: 40 %");
    }
}

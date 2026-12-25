//! The Glide on the other computer (PROTOCOL.md §3.11): which version it is, who updates it, and an
//! update this viewer has asked for. That ends the connection, and the next one tells how it went.

use crate::menu_model::HostUpdate;
use crate::protocol::{UpdateStep, Updates};
use crate::update::{version::older, words};
use std::time::{Duration, Instant};

/// The offer waits until "Connected to …" has been read.
const OFFER_AFTER: Duration = Duration::from_secs(4);
/// The update that was asked for is over by then, one way or the other.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

#[derive(Debug)]
struct Asked {
    /// What ran there before.
    from: String,
    at: Instant,
    /// The last word about it.
    step: Option<(UpdateStep, u8)>,
}

#[derive(Debug, Default)]
pub struct HostApp {
    /// What this connection's host said.
    app: Option<(String, Updates)>,
    /// The newest Glide this computer knows of: its own, or one it has seen on GitHub.
    newest: String,
    asked: Option<Asked>,
    /// This connection's host said that the last update didn't run well.
    went_back: bool,
    /// Offered once per window.
    offered: bool,
    offer_at: Option<Instant>,
}

impl HostApp {
    /// A new connection: this host hasn't said anything yet.
    pub fn connected(&mut self) {
        (self.app, self.offer_at, self.went_back) = (None, None, false);
        self.asked.take_if(|a| a.at.elapsed() > PATIENCE);
    }

    /// HostApp arrived. What to tell the user about an update this viewer had asked for.
    pub fn is(&mut self, host: &str, version: &str, updates: Updates, newest: &str, now: Instant) -> Option<String> {
        self.newest = newest.into();
        self.app = Some((version.into(), updates));
        if let Some(a) = self.asked.take() {
            return Some(if a.from != version { format!("Glide on {host} is now {version}") } else { words::still(host, version) });
        }
        if self.offer() && !std::mem::replace(&mut self.offered, true) {
            self.offer_at = Some(now + OFFER_AFTER);
        }
        None
    }

    fn offer(&self) -> bool {
        matches!(&self.app, Some((v, Updates::Itself)) if older(v, &self.newest))
    }

    /// Something to say now.
    pub fn due(&mut self, host: &str, now: Instant) -> Option<String> {
        self.offer_at.take_if(|t| now >= *t)?;
        let (version, _) = self.app.as_ref().filter(|_| self.asked.is_none())?;
        Some(format!("Glide on {host} is older ({version}). You can update it from the menu."))
    }

    /// The user wants it. False: nothing to ask for.
    pub fn ask(&mut self, now: Instant) -> bool {
        if !self.offer() || self.busy() {
            return false;
        }
        let from = self.app.as_ref().map(|(v, _)| v.clone()).unwrap_or_default();
        self.asked = Some(Asked { from, at: now, step: None });
        true
    }

    fn busy(&self) -> bool {
        self.asked.is_some()
    }

    /// UpdateState arrived. None: this viewer hasn't asked, and a host can't fill its window with
    /// messages. Only that the last update went back is said without being asked, once.
    pub fn state(&mut self, host: &str, step: UpdateStep, percent: u8, version: &str) -> Option<String> {
        let over = step.failed() || step == UpdateStep::Current;
        match &mut self.asked {
            Some(_) if over => self.asked = None,
            Some(a) => a.step = Some((step, percent)),
            None if step == UpdateStep::WentBack && !std::mem::replace(&mut self.went_back, true) => {}
            None => return None,
        }
        Some(words::there(host, step, percent, version))
    }

    /// The connection ended because Glide restarts there.
    pub fn restarting(&self) -> bool {
        self.asked.as_ref().is_some_and(|a| matches!(a.step, Some((UpdateStep::Restarting, _))) && a.at.elapsed() < PATIENCE)
    }

    pub fn menu(&self) -> Option<HostUpdate> {
        let (version, updates) = self.app.as_ref()?;
        if let Some(a) = &self.asked {
            return Some(HostUpdate::Busy(match a.step {
                Some((UpdateStep::Downloading, p)) => format!("Updating Glide there: {p} %"),
                _ => "Updating Glide there…".into(),
            }));
        }
        if !older(version, &self.newest) {
            return None;
        }
        Some(match words::owner_there(*updates) {
            None => HostUpdate::Offer(version.clone()),
            Some(who) => HostUpdate::Info(format!("It has an older Glide ({version}). {who}")),
        })
    }
}

/// The newest version this computer knows of.
pub fn newest() -> String {
    let memory = crate::update::memory::path().map(|p| crate::update::memory::Memory::load(&p)).unwrap_or_default();
    let (own, seen) = (crate::update::running(), memory.newest());
    if older(own, seen) { seen.into() } else { own.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(version: &str, updates: Updates) -> HostApp {
        let mut h = HostApp::default();
        h.connected();
        assert_eq!(h.is("Studio", version, updates, "1.2.0", Instant::now()), None);
        h
    }

    #[test]
    fn offers_an_older_one_once() {
        let mut h = with("1.1.0", Updates::Itself);
        let now = Instant::now();
        assert_eq!(h.due("Studio", now), None, "not at once");
        let later = now + Duration::from_secs(10);
        assert_eq!(h.due("Studio", later).unwrap(), "Glide on Studio is older (1.1.0). You can update it from the menu.");
        assert_eq!(h.due("Studio", later), None);
        assert_eq!(h.menu(), Some(HostUpdate::Offer("1.1.0".into())));
        h.connected();
        assert_eq!((h.menu(), h.ask(now)), (None, false), "it hasn't said anything yet");
        h.is("Studio", "1.1.0", Updates::Itself, "1.2.0", now);
        assert_eq!(h.due("Studio", later), None, "once is enough");
    }

    #[test]
    fn leaves_the_others_alone() {
        for (version, updates) in [("1.2.0", Updates::Itself), ("1.3.0", Updates::Itself), ("nonsense", Updates::Itself)] {
            let mut h = with(version, updates);
            assert_eq!((h.menu(), h.ask(Instant::now())), (None, false), "{version}");
        }
        for updates in [Updates::NotFromViewers, Updates::Store, Updates::Homebrew, Updates::Packages, Updates::Organization, Updates::ByHand] {
            let mut h = with("1.1.0", updates);
            assert!(matches!(h.menu(), Some(HostUpdate::Info(t)) if t.contains("1.1.0")), "{updates:?}");
            assert!(!h.ask(Instant::now()) && h.due("Studio", Instant::now() + Duration::from_secs(10)).is_none());
        }
    }

    #[test]
    fn tells_how_it_went() {
        let start = || {
            let mut h = with("1.1.0", Updates::Itself);
            assert!(h.ask(Instant::now()) && !h.ask(Instant::now()), "one at a time");
            h.state("Studio", UpdateStep::Downloading, 40, "1.2.0");
            assert_eq!(h.menu(), Some(HostUpdate::Busy("Updating Glide there: 40 %".into())));
            assert!(!h.restarting());
            h
        };
        let mut h = start();
        h.state("Studio", UpdateStep::Restarting, 100, "1.2.0");
        assert!(h.restarting());
        h.connected();
        assert_eq!(h.is("Studio", "1.2.0", Updates::Itself, "1.2.0", Instant::now()).unwrap(), "Glide on Studio is now 1.2.0");
        assert_eq!((h.menu(), h.restarting()), (None, false));

        // The old one came back, or never left.
        let mut h = start();
        h.connected();
        assert!(h.is("Studio", "1.1.0", Updates::Itself, "1.2.0", Instant::now()).unwrap().contains("still 1.1.0"));
        assert_eq!(h.menu(), Some(HostUpdate::Offer("1.1.0".into())), "it can be tried again");

        let mut h = start();
        assert!(h.state("Studio", UpdateStep::InUse, 0, "1.2.0").unwrap().contains("Somebody is using"));
        assert_eq!(h.menu(), Some(HostUpdate::Offer("1.1.0".into())));
    }

    #[test]
    fn a_host_cant_talk_without_being_asked() {
        use UpdateStep::*;
        let mut h = with("1.1.0", Updates::Itself);
        for step in [Looking, Downloading, Restarting, Current, Unchecked, BadDownload, InUse, Refused, NoRoom, OtherStep, OtherEnd] {
            assert_eq!(h.state("Studio", step, 0, "1.2.0"), None, "{step:?}");
        }
        assert!(h.state("Studio", WentBack, 0, "1.2.0").unwrap().contains("didn’t run well"));
        assert_eq!(h.state("Studio", WentBack, 0, "1.2.0"), None, "once");
        h.connected();
        assert!(h.state("Studio", WentBack, 0, "1.2.0").is_some());
        // The answer to a request comes once, too.
        h.is("Studio", "1.1.0", Updates::Itself, "1.2.0", Instant::now());
        assert!(h.ask(Instant::now()));
        assert!(h.state("Studio", InUse, 0, "").is_some() && h.state("Studio", InUse, 0, "").is_none());
    }
}

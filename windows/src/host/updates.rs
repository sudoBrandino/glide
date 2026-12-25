//! Updating this computer's Glide when a viewer asks (PROTOCOL.md §3.11). The session tells the viewer
//! who updates this Glide and passes its request on to the app, which does the work
//! (`update::flow`); what the app says about it goes back to that viewer.

use super::files::SessionFiles;
use super::log;
use crate::net::Sender;
use crate::protocol::{HostMsg, UpdateStep, Updates};
use crate::update::memory::Memory;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// How long after an update that went back the viewer that asked for it is told.
const TELL_FOR: u64 = 600;

struct Now {
    id: u64,
    viewer: String,
    /// Its key in hex: who it is. Two computers may have the same name.
    key: String,
    tx: Sender,
    files: Weak<SessionFiles>,
    /// It asked, so it hears how it goes.
    asked: bool,
}

pub struct HostUpdates {
    pub who: Box<dyn Fn() -> Updates + Send + Sync>,
    /// Passes the request on, with the viewer's name and key; false: nobody is there to do it.
    pub ask: Ask,
    pub memory: Box<dyn Fn() -> Memory + Send + Sync>,
    now: Mutex<Option<Now>>,
    /// The key of the viewer that asked last.
    asker: Mutex<Option<String>>,
    /// The update (its time) a viewer was told about.
    told: Mutex<u64>,
    /// When a viewer's request was last logged.
    logged: Mutex<Option<Instant>>,
}

pub type Ask = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// How often requests are logged.
const LOG_EVERY: Duration = Duration::from_secs(60);

impl HostUpdates {
    pub fn new(who: impl Fn() -> Updates + Send + Sync + 'static, ask: impl Fn(&str, &str) -> bool + Send + Sync + 'static, memory: impl Fn() -> Memory + Send + Sync + 'static) -> HostUpdates {
        HostUpdates { who: Box::new(who), ask: Box::new(ask), memory: Box::new(memory), now: Mutex::default(), asker: Mutex::default(), told: Mutex::default(), logged: Mutex::default() }
    }

    /// A host whose Glide is updated by something else.
    pub fn elsewhere(who: Updates) -> HostUpdates {
        HostUpdates::new(move || who, |_, _| false, Memory::default)
    }

    fn now(&self) -> MutexGuard<'_, Option<Now>> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A direct session began.
    pub fn joined(&self, id: u64, viewer: &str, key: &[u8; 32], tx: &Sender, files: Option<&Arc<SessionFiles>>) {
        let (viewer, key) = (super::trust::display_name(viewer), crate::util::hex(key));
        *self.now() = Some(Now { id, viewer, key, tx: tx.clone(), files: files.map_or_else(Weak::new, Arc::downgrade), asked: false });
    }

    /// Tells the viewer of session `id` which Glide this is: once, when it may control this computer.
    pub fn says(&self, id: u64) {
        let Some((key, tx)) = self.now().as_ref().filter(|n| n.id == id).map(|n| (n.key.clone(), n.tx.clone())) else { return };
        let tx = &tx;
        let _ = tx.send_plaintext(&HostMsg::HostApp { updates: (self.who)(), version: crate::update::running().into() }.encode());
        let Some(news) = (self.memory)().news else { return };
        let fresh = crate::update::now().abs_diff(news.at) < TELL_FOR;
        if news.why.is_some() && news.by_key.as_ref() == Some(&key) && fresh && std::mem::replace(&mut *self.told.lock().unwrap_or_else(|e| e.into_inner()), news.at) != news.at {
            state(tx, UpdateStep::WentBack, 0, &news.version);
        }
    }

    pub fn left(&self, id: u64) {
        let mut now = self.now();
        if now.as_ref().is_some_and(|n| n.id == id) {
            *now = None;
        }
    }

    /// The viewer of session `id` asks for an update.
    pub fn asked(&self, id: u64) {
        let (viewer, key, tx) = {
            let mut now = self.now();
            let Some(n) = now.as_mut().filter(|n| n.id == id) else { return };
            n.asked = true;
            (n.viewer.clone(), n.key.clone(), n.tx.clone())
        };
        *self.asker.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.clone());
        // However often it asks.
        let mut logged = self.logged.lock().unwrap_or_else(|e| e.into_inner());
        let say = logged.is_none_or(|t| t.elapsed() >= LOG_EVERY);
        if say {
            *logged = Some(Instant::now());
        }
        drop(logged);
        let line = |what: &str| {
            if say {
                log(&format!("session {id}: {what}"));
            }
        };
        line(&format!("“{viewer}” asks to update Glide on this computer"));
        if (self.who)() != Updates::Itself {
            line("refused: Glide isn't updated that way here");
            return state(&tx, UpdateStep::Refused, 0, "");
        }
        if self.hold() {
            return state(&tx, UpdateStep::InUse, 0, "");
        }
        if !(self.ask)(&viewer, &key) {
            line("Glide's app isn't running, so nobody can update it");
            state(&tx, UpdateStep::OtherEnd, 0, "");
        }
    }

    /// How it goes, from the app.
    pub fn tell(&self, step: UpdateStep, percent: u8, version: &str) {
        let tx = self.now().as_ref().filter(|n| n.asked).map(|n| n.tx.clone());
        if let Some(tx) = tx {
            state(&tx, step, percent, version);
        }
    }

    /// The session that runs must not end for an update a viewer asked for: a file is on its way, or
    /// another viewer has connected since.
    pub fn hold(&self) -> bool {
        let asker = self.asker.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let now = self.now();
        let Some(n) = now.as_ref() else { return false };
        asker.is_some_and(|a| a != n.key) || n.files.upgrade().is_some_and(|f| f.busy())
    }
}

fn state(tx: &Sender, step: UpdateStep, percent: u8, version: &str) {
    let _ = tx.send_plaintext(&HostMsg::UpdateState { step, percent, version: version.into() }.encode());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handshake::random32;
    use crate::host::clipboard::tests::Peer;
    use crate::update::memory::News;

    /// A name says nothing: two computers may have the same one, and each chooses its own.
    #[test]
    fn another_viewer_of_the_same_name() {
        let h = HostUpdates::new(|| Updates::Itself, |_, _| true, Memory::default);
        let ((a, mut first), (b, mut second)) = (Peer::link(), Peer::link());
        let keys = [random32(), random32()];
        h.joined(1, "Laptop", &keys[0], &a, None);
        h.says(1);
        h.asked(1);
        assert!(!h.hold(), "it waits for this one");
        h.tell(UpdateStep::Downloading, 40, "1.2.0");
        assert_eq!(first.got().len(), 2, "what this Glide is, and how it goes");
        h.left(1);
        h.joined(2, "Laptop", &keys[1], &b, None);
        h.says(1); // that session is over
        h.says(2);
        assert!(h.hold(), "its session isn't ended for the other one's update");
        h.tell(UpdateStep::Restarting, 0, "1.2.0");
        assert_eq!(second.got().len(), 1, "it hears nothing of it");
        // The first one again, under another name.
        h.joined(3, "Desk", &keys[0], &a, None);
        assert!(!h.hold());
    }

    /// Only the viewer that asked hears that the old version is back, and once.
    #[test]
    fn who_hears_that_it_went_back() {
        let (first, second) = (random32(), random32());
        let news = News { version: "1.2.0".into(), by: Some("Laptop".into()), by_key: Some(crate::util::hex(&first)), at: crate::update::now(), why: Some("it ended".into()), ..Default::default() };
        let h = HostUpdates::new(|| Updates::Itself, |_, _| true, move || Memory { news: Some(news.clone()), ..Default::default() });
        for (n, (key, hears)) in [(second, 1), (first, 2), (first, 1)].into_iter().enumerate() {
            let (tx, mut there) = Peer::link();
            h.joined(n as u64, "Laptop", &key, &tx, None);
            h.says(n as u64);
            assert_eq!(there.got().len(), hears, "{n}");
        }
    }
}

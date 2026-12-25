//! What Glide remembers about updates, in `updates.json` next to its settings: the user's two
//! answers, the newest list it has seen, and how the last update went. Written by the app alone; the
//! host agent and the session windows read it.

use super::list::{self, Keys, List, Refused, Seen};
use super::swap::OldOne;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How the last update went, until somebody closes the message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct News {
    pub version: String,
    /// The computer that asked for it. None: somebody here.
    pub by: Option<String>,
    /// That computer's key: a name isn't proof of who it is.
    pub by_key: Option<String>,
    /// Seconds since 1970.
    pub at: u64,
    /// Why the old version is back. None: it worked.
    pub why: Option<String>,
    /// Then: where the old one is.
    pub old: OldOne,
}

/// A version that didn't run here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Failed {
    pub version: String,
    /// Seconds since 1970.
    pub at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// "Look for new versions once a day". None: not asked yet, so nothing is sent.
    pub look: Option<bool>,
    /// "Let paired computers update Glide here". None: yes.
    pub from_viewers: Option<bool>,
    /// The highest number and version that were correctly signed, by key.
    pub seen: BTreeMap<String, Seen>,
    /// Keys that a list from a later key took out of use.
    pub withdrawn: Vec<String>,
    /// When GitHub last gave a usable answer, in seconds since 1970.
    pub looked: u64,
    /// The newest list, as it was signed: checked again whenever it is used.
    pub list: String,
    /// Not offered again by itself for some days.
    pub failed: Option<Failed>,
    pub news: Option<News>,
    /// The newest version a notification was shown for.
    pub told: Option<String>,
}

pub const FILE: &str = "updates.json";
/// How long a program that has the file open is waited for.
pub const PATIENCE: Duration = Duration::from_millis(250);
const DAY: u64 = 86400;
/// A version that didn't run is offered again after this: the reason may be gone.
const OFFER_AGAIN: u64 = 3 * DAY;
/// Another computer can't start it again before this.
const ASK_AGAIN: u64 = DAY;

pub fn path() -> Option<PathBuf> {
    crate::config::config_dir().map(|d| d.join(FILE))
}

impl Memory {
    /// A missing file: nothing remembered. A broken one, too, but then somebody may have said that
    /// other computers can't update Glide here, so they can't until it is said again. An error: there
    /// is one, but it can't be opened right now, so nothing may be saved in its place.
    pub fn read(path: &Path, patience: Duration) -> io::Result<Memory> {
        let start = Instant::now();
        let text = loop {
            match std::fs::read(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Memory::default()),
                // A virus scanner may have it open.
                Err(_) if start.elapsed() < patience => std::thread::sleep(Duration::from_millis(50)),
                r => break r?,
            }
        };
        Ok(serde_json::from_slice(&text).unwrap_or_else(|e| {
            crate::viewer_log!("update: {} is broken: {e}", path.display());
            Memory::careful()
        }))
    }

    /// For those who only look at it.
    pub fn load(path: &Path) -> Memory {
        Memory::read(path, PATIENCE).unwrap_or_else(|_| Memory::careful())
    }

    /// Nothing is known, so other computers can't update Glide.
    pub fn careful() -> Memory {
        Memory { from_viewers: Some(false), ..Default::default() }
    }

    /// On the disk when this returns, whole or as it was before.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let mut f = std::fs::File::create(&tmp)?;
        io::Write::write_all(&mut f, &serde_json::to_vec_pretty(self)?)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    }

    pub fn from_viewers(&self) -> bool {
        self.from_viewers != Some(false)
    }

    /// The newest version that was correctly signed. Empty: none is known.
    pub fn newest(&self) -> &str {
        self.seen.values().map(|s| s.version.as_str()).fold("", |a, b| if a.is_empty() || super::version::older(a, b) { b } else { a })
    }

    /// Reads a list that just arrived and remembers it. True: it has something newer than `running`.
    /// Also when it is refused, it may have taken a key out of use (tools/glide_update.py, `Memory`).
    pub fn take(&mut self, data: &[u8], keys: &Keys, running: &str, now: u64) -> Result<(List, bool), Refused> {
        let l = list::open(data, &keys.without(&self.withdrawn))?;
        list::in_time(&l, now)?;
        for k in keys.before(&l.key) {
            self.seen.remove(&k);
            if !self.withdrawn.contains(&k) {
                self.withdrawn.push(k);
            }
        }
        let seen = self.seen.get(&l.key).cloned().unwrap_or_default();
        let newer = list::newer(&l, running, &seen, now)?;
        self.seen.entry(l.key.clone()).or_default().note(&l);
        self.looked = now;
        // Signed text is UTF-8: it was parsed as JSON.
        self.list = String::from_utf8_lossy(data).into_owned();
        Ok((l, newer))
    }

    /// The remembered list, if it has something newer than `running`.
    pub fn newer(&self, keys: &Keys, running: &str, now: u64) -> Option<List> {
        let l = list::open(self.list.as_bytes(), &keys.without(&self.withdrawn)).ok()?;
        let seen = self.seen.get(&l.key).cloned().unwrap_or_default();
        (list::newer(&l, running, &seen, now) == Ok(true)).then_some(l)
    }

    fn failed_within(&self, version: &str, now: u64, time: u64) -> bool {
        // A clock that was set back doesn't make it wait for years.
        self.failed.as_ref().is_some_and(|f| f.version == version && now.abs_diff(f.at) < time)
    }

    /// Glide says by itself that this version is there.
    pub fn offers(&self, version: &str, now: u64) -> bool {
        !self.failed_within(version, now, OFFER_AGAIN)
    }

    /// Another computer may start the update to this version.
    pub fn viewer_may(&self, version: &str, now: u64) -> bool {
        !self.failed_within(version, now, ASK_AGAIN)
    }

    /// Time for the daily look. A clock that was set back counts too.
    pub fn due(&self, now: u64) -> bool {
        self.look == Some(true) && (now < self.looked || now - self.looked >= DAY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_sent_before_a_yes() {
        let mut m = Memory::default();
        assert!(!m.due(10 * DAY), "not asked yet");
        m.look = Some(false);
        assert!(!m.due(10 * DAY));
        m.look = Some(true);
        assert!(m.due(10 * DAY));
        m.looked = 10 * DAY;
        assert!(!m.due(11 * DAY - 1) && m.due(11 * DAY));
        assert!(m.due(9 * DAY), "the clock was set back");
        assert!(m.from_viewers());
    }

    #[test]
    fn saved_and_read_back() {
        let d = std::env::temp_dir().join(format!("glide-memory-{}", std::process::id()));
        let p = d.join(FILE);
        assert_eq!(Memory::load(&p), Memory::default());
        let seen = BTreeMap::from([("key".to_string(), Seen { number: 7, version: "1.0.0".into() })]);
        let news = News { version: "1.0.0".into(), by: Some("Laptop".into()), at: 5, ..Default::default() };
        let m = Memory { look: Some(true), seen, withdrawn: vec!["other".into()], failed: Some(Failed { version: "1.0.0".into(), at: 4 }), news: Some(news), ..Default::default() };
        m.save(&p).unwrap();
        assert_eq!(Memory::load(&p), m);
        // Another version may add or lack a field.
        std::fs::write(&p, r#"{"look":false,"later":{"a":1}}"#).unwrap();
        assert_eq!(Memory::load(&p), Memory { look: Some(false), ..Default::default() });
        // Nobody knows any more what was chosen: the careful answer.
        for broken in ["", "{", "\0\0\0\0", r#"{"from_viewers":"#] {
            std::fs::write(&p, broken).unwrap();
            assert!(!Memory::load(&p).from_viewers(), "{broken:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_version_that_failed_waits() {
        let m = Memory { failed: Some(Failed { version: "1.2.0".into(), at: 100 * DAY }), ..Default::default() };
        let at = |day: u64| (m.offers("1.2.0", day * DAY), m.viewer_may("1.2.0", day * DAY));
        assert_eq!([at(100), at(101), at(102), at(103)], [(false, false), (false, true), (false, true), (true, true)]);
        assert_eq!(at(1), (true, true), "the clock was wrong");
        assert!(m.offers("1.2.1", 100 * DAY) && m.viewer_may("1.2.1", 100 * DAY), "another version");
    }

    #[test]
    fn remembers_as_the_reference() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../../docs/update-vectors.json")).unwrap();
        let text = v["keys"].as_str().unwrap();
        let keys = Keys::parse(text);
        let id = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)).unwrap().trim().to_string();
        let mut steps = 0;
        for h in v["histories"].as_array().unwrap() {
            let mut m = Memory::default();
            for (i, s) in h["steps"].as_array().unwrap().iter().enumerate() {
                let data = super::super::tests::unbase64(s["data"].as_str().unwrap());
                let got = match m.take(&data, &keys, s["running"].as_str().unwrap(), s["now"].as_u64().unwrap()) {
                    Ok((_, true)) => "newer",
                    Ok((_, false)) => "current",
                    Err(Refused::Signature) => "signature",
                    Err(Refused::Format) => "format",
                    Err(Refused::Old) => "old",
                    Err(Refused::Future) => "future",
                };
                let at = format!("{}, step {i}", h["name"]);
                assert_eq!(got, s["result"].as_str().unwrap(), "{at}");
                let withdrawn: Vec<String> = s["withdrawn"].as_array().unwrap().iter().map(|k| id(k.as_str().unwrap())).collect();
                assert_eq!(m.withdrawn, withdrawn, "{at}");
                let seen: BTreeMap<String, Seen> = s["seen"].as_object().unwrap().iter().map(|(k, s)| (id(k), serde_json::from_value(s.clone()).unwrap())).collect();
                assert_eq!(m.seen, seen, "{at}");
                steps += 1;
            }
        }
        assert!(steps >= 12);
    }

    #[test]
    fn a_remembered_list_is_checked_again() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../../docs/update-vectors.json")).unwrap();
        let keys = Keys::parse(v["keys"].as_str().unwrap());
        let text = String::from_utf8(super::super::tests::unbase64(v["cases"][0]["data"].as_str().unwrap())).unwrap();
        let l = list::open(text.as_bytes(), &keys).unwrap();
        let mut m = Memory::default();
        assert_eq!(m.take(text.as_bytes(), &keys, "1.1.0", l.number), Ok((l.clone(), true)));
        assert_eq!((m.seen[&l.key].number, m.newest(), m.looked), (l.number, "1.2.0", l.number));
        assert_eq!(m.newer(&keys, "1.1.0", l.number).unwrap(), l);
        assert_eq!(m.newer(&keys, "1.2.0", l.number), None, "installed meanwhile");
        assert_eq!(m.newer(&Keys::parse(v["keys"].as_str().unwrap().lines().next().unwrap()), "1.1.0", l.number), None, "one key alone");
        assert_eq!(Memory { withdrawn: vec![l.key.clone()], ..m.clone() }.newer(&keys, "1.1.0", l.number), None, "its key was withdrawn");
        m.list = m.list.replace("1.2.0", "1.3.0");
        assert_eq!(m.newer(&keys, "1.1.0", l.number), None, "changed on the disk");
    }
}

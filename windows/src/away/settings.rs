//! `away.json`: which meeting point this computer uses, if any, and who chose it. The settings page, the
//! host agent, the viewer sessions and `glide host` all read and change this one file.
use super::link::Link;
use crate::protocol::AwayServer;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const FILE: &str = "away.json";

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Away {
    /// The link, `https://HOST/#KEY`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The computer that the link came from. None = typed here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// That computer's key, 64 hex digits: its server is used only while it is paired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_key: Option<String>,
    /// Turned off by a person: no other computer can turn it on again.
    pub off: bool,
    /// Taken from another computer, and nobody here has seen that yet.
    pub unseen: bool,
    /// The computer whose server was given up because it was removed, until somebody here has seen that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gone: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Without the link, which holds the access key.
impl std::fmt::Debug for Away {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Away({:?}, from {:?}, off {}, unseen {})", self.link(), self.from, self.off, self.unseen)
    }
}

impl Away {
    /// The server in use.
    pub fn link(&self) -> Option<Link> {
        self.server.as_deref().filter(|_| !self.off).and_then(Link::parse)
    }
    /// What this computer offers, as the viewer, to a host that has none: only a server that a person
    /// chose here, not one that another computer gave to it.
    pub fn offers(&self) -> Option<Link> {
        self.link().filter(|_| self.from.is_none())
    }
    /// Whether a viewer's connection from away that began while the file said `was` has to end: turned off here,
    /// or the server was changed.
    pub fn ends(&self, was: &Away) -> bool {
        self.off || was.server.is_some() && self.server != was.server
    }
    /// Another computer gave the server, and isn't paired any more.
    fn giver_is_gone(&self, paired: impl Fn(&[u8; 32]) -> bool) -> bool {
        self.from.is_some() && !self.from_key.as_deref().and_then(crate::host::trust::key_from_hex).is_some_and(|k| paired(&k))
    }
}

pub fn path() -> Option<PathBuf> {
    crate::config::config_dir().map(|d| d.join(FILE))
}

/// A missing file means nothing is set. One that can't be read is an error, and never overwritten.
pub fn load(path: &Path) -> Result<Away, String> {
    match std::fs::read_to_string(path) {
        // Not the text of the error: it can quote the file, and so the key.
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: line {}: not readable", path.display(), e.line())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Away::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// `load`, with nothing set when that fails.
pub fn current(path: &Path) -> Away {
    load(path).unwrap_or_else(|e| {
        crate::host::log(&format!("away: {e}; no server is used"));
        Away { off: true, ..Away::default() }
    })
}

/// Changes the file, one process at a time. `f` returns whether there is something to save.
fn change(path: &Path, f: impl FnOnce(&mut Away) -> bool) -> Result<bool, String> {
    let said = |e: std::io::Error| format!("{}: {e}", path.display());
    let _lock = crate::config::lock_config(path).map_err(said)?;
    let mut a = load(path)?;
    if !f(&mut a) {
        return Ok(false);
    }
    let text = serde_json::to_string_pretty(&a).map_err(|e| e.to_string())? + "\n";
    crate::host::trust::replace_private(path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(true)
}

/// A person gave a link here.
pub fn set(path: &Path, link: &Link) -> Result<(), String> {
    change(path, |a| {
        *a = Away { server: Some(link.to_string()), extra: std::mem::take(&mut a.extra), ..Default::default() };
        true
    })
    .map(drop)
}

/// A person turned it off here. That stays until a person gives a link again.
pub fn turn_off(path: &Path) -> Result<(), String> {
    change(path, |a| {
        *a = Away { off: true, extra: std::mem::take(&mut a.extra), ..Default::default() };
        true
    })
    .map(drop)
}

/// The notice was seen.
pub fn seen(path: &Path) -> Result<(), String> {
    change(path, |a| std::mem::take(&mut a.unseen) | a.gone.take().is_some()).map(drop)
}

/// A paired viewer offers its server: taken only if there is none and nobody turned this off.
pub fn take(path: &Path, link: &Link, from: &str, key: &[u8; 32]) -> Result<bool, String> {
    change(path, |a| {
        let free = !a.off && a.server.is_none();
        if free {
            (a.server, a.from, a.from_key) = (Some(link.to_string()), Some(crate::util::shown_name(from)), Some(crate::util::hex(key)));
            (a.unseen, a.gone) = (true, None);
        }
        free
    })
}

/// Gives up a server whose giver isn't paired any more. Returns the server's name and whose it was, if so.
/// Asked when a computer is removed, and again and again by the host: another process may have removed it.
pub fn check_giver(path: &Path, paired: impl Fn(&[u8; 32]) -> bool) -> Result<Option<(String, String)>, String> {
    if !load(path)?.giver_is_gone(&paired) {
        return Ok(None);
    }
    let mut was = None;
    change(path, |a| {
        if !a.giver_is_gone(&paired) {
            return false;
        }
        let from = a.from.take().unwrap_or_default();
        was = Some((a.link().map(|l| l.name()).unwrap_or_default(), from.clone()));
        *a = Away { off: a.off, gone: Some(from), extra: std::mem::take(&mut a.extra), ..Default::default() };
        true
    })?;
    Ok(was)
}

/// What a person at this computer should hear about.
pub enum News<'a> {
    /// Another computer gave this one its server.
    Given { server: &'a str, from: &'a str },
    /// That server isn't used any more, because the computer was removed.
    Gone { server: &'a str, from: &'a str },
}

/// How a host's sessions hand the server over. None in a session = it doesn't (managed).
#[derive(Clone)]
pub struct Handover {
    pub path: PathBuf,
    /// Connections are limited to some networks on purpose: only a person here may set a server.
    pub closed: bool,
    pub paired: Arc<dyn Fn(&[u8; 32]) -> bool + Send + Sync>,
    /// Tells the person at this computer. The Windows app does it by itself, from the file.
    pub tell: fn(&News),
}

impl Handover {
    fn now(&self) -> Away {
        let a = current(&self.path);
        if a.giver_is_gone(&*self.paired) { Away { off: a.off, ..Default::default() } } else { a }
    }
    /// See `check_giver`.
    pub fn check(&self) {
        match check_giver(&self.path, &*self.paired) {
            Ok(Some((server, from))) => {
                crate::host::log(&format!("away: “{from}” isn't paired any more, so its server {server} isn't used any more"));
                (self.tell)(&News::Gone { server: &server, from: &from });
            }
            Ok(None) => {}
            // `current` has said it, or `now` leaves the server out all the same.
            Err(_) => {}
        }
    }
    /// The server that this host waits at. While `closed`, one that another computer gave doesn't count,
    /// also when that was before.
    pub fn link(&self) -> Option<Link> {
        let a = self.now();
        if self.closed { a.offers() } else { a.link() }
    }
    pub fn says(&self) -> AwayServer {
        match (self.link(), self.now().off || self.closed) {
            (Some(l), _) => AwayServer::At(l.to_string()),
            (None, true) => AwayServer::Off,
            (None, false) => AwayServer::None,
        }
    }
    /// The viewer said `AwayServer`.
    pub fn heard(&self, m: &AwayServer, viewer: &str, key: &[u8; 32]) {
        let AwayServer::At(text) = m else { return };
        let Some(link) = Link::from_other(text).filter(|_| !self.closed && (self.paired)(key)) else { return };
        self.check();
        match take(&self.path, &link, viewer, key) {
            Ok(true) => {
                let viewer = crate::util::shown_name(viewer);
                crate::host::log(&format!("away: paired computers can now reach this one from anywhere through {}, given by “{viewer}”", link.name()));
                (self.tell)(&News::Given { server: &link.name(), from: &viewer });
            }
            Ok(false) => {}
            Err(e) => crate::host::log(&format!("away: can't save the server from “{}”: {e}", crate::util::shown_name(viewer))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_decides() {
        let dir = std::env::temp_dir().join(format!("glide-away-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(FILE);
        let link = |h: &str| Link::parse(&format!("https://{h}/#{}", "A".repeat(26))).unwrap();
        let (a, b) = (link("a.example"), link("b.example"));
        let (mac, other) = ([1; 32], [2; 32]);
        let paired = Arc::new(std::sync::Mutex::new(vec![mac, other]));
        let list = paired.clone();
        let h = Handover { path: p.clone(), closed: false, paired: Arc::new(move |k| list.lock().unwrap().contains(k)), tell: |_| {} };
        let at = |l: &Link| AwayServer::At(l.to_string());
        assert_eq!(h.says(), AwayServer::None);
        Handover { closed: true, ..h.clone() }.heard(&at(&a), "Mac", &mac);
        assert_eq!(Handover { closed: true, ..h.clone() }.says(), AwayServer::Off);
        assert!(!p.exists());
        h.heard(&AwayServer::At("https://nonsense".into()), "Mac", &mac);
        h.heard(&AwayServer::At(format!("http://127.0.0.1:8080/#{}", "A".repeat(26))), "Mac", &mac);
        h.heard(&AwayServer::Off, "Mac", &mac);
        h.heard(&at(&a), "Stranger", &[3; 32]);
        assert_eq!(h.says(), AwayServer::None);
        h.heard(&at(&a), "Mac\u{202e}Book", &mac);
        let now = load(&p).unwrap();
        assert_eq!((now.link(), now.from.as_deref(), now.unseen), (Some(a.clone()), Some("MacBook"), true));
        assert_eq!((h.says(), now.offers()), (at(&a), None), "said to its viewers, offered to no other host");
        h.heard(&at(&b), "Other", &other);
        assert_eq!(h.says(), at(&a), "the first one stays");
        let closed = Handover { closed: true, ..h.clone() };
        assert_eq!((closed.link(), closed.says()), (None, AwayServer::Off), "limited to some networks since then");
        seen(&p).unwrap();
        assert!(!load(&p).unwrap().unseen);
        turn_off(&p).unwrap();
        h.heard(&at(&b), "Other", &other);
        assert_eq!((h.says(), load(&p).unwrap().link()), (AwayServer::Off, None), "off stays off");
        set(&p, &b).unwrap();
        assert_eq!((h.says(), load(&p).unwrap().offers()), (at(&b), Some(b.clone())));
        assert_eq!((closed.link(), closed.says()), (Some(b.clone()), at(&b)), "a person here chose it");
        h.heard(&at(&a), "Mac", &mac);
        assert_eq!(h.says(), at(&b), "a typed one is never replaced");
        paired.lock().unwrap().clear();
        h.check();
        assert_eq!((h.says(), load(&p).unwrap().gone), (at(&b), None), "and it doesn't depend on who is paired");
        assert!(!format!("{:?}", load(&p).unwrap()).contains("AAAA"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // A file that can't be read is neither used nor lost.
        std::fs::write(&p, "{ oops").unwrap();
        assert_eq!(h.says(), AwayServer::Off);
        h.heard(&at(&a), "Mac", &mac);
        h.check();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{ oops");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_ends_a_connection_from_away() {
        let with = |server: Option<&str>, off| Away { server: server.map(String::from), off, ..Default::default() };
        assert!(!with(Some("a"), false).ends(&with(None, false)) && !with(Some("a"), false).ends(&with(Some("a"), false)));
        assert!(with(Some("a"), false).ends(&with(Some("b"), false)) && with(None, false).ends(&with(Some("b"), false)));
        assert!(with(Some("a"), true).ends(&with(Some("a"), false)) && with(None, true).ends(&with(None, false)));
    }

    #[test]
    fn a_removed_computers_server_goes_with_it() {
        let dir = crate::cloud::store::temp_dir("away-gone");
        let p = dir.join(FILE);
        let link = |h: &str| Link::parse(&format!("https://{h}/#{}", "A".repeat(26))).unwrap();
        let at = |h: &str| AwayServer::At(link(h).to_string());
        let trust = Arc::new(crate::host::trust::TrustStore::new(Some(dir.join("host.json")), Default::default()));
        let (mac, other) = ([1; 32], [2; 32]);
        trust.add("Mac", &mac).unwrap();
        trust.add("Other", &other).unwrap();
        static GONE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let tell = |n: &News| {
            if let News::Gone { server, from } = n {
                GONE.lock().unwrap().push(format!("{from} {server}"));
            }
        };
        let t = trust.clone();
        let h = Handover { path: p.clone(), closed: false, paired: Arc::new(move |k| t.is_paired(k)), tell };
        h.heard(&at("a.example"), "Mac", &mac);
        h.check();
        assert_eq!((h.link(), h.says()), (Some(link("a.example")), at("a.example")));
        // Another process removes it: not used from that moment on, told to nobody, and said here once.
        crate::host::trust::TrustStore::new(Some(dir.join("host.json")), Default::default()).remove("Mac").unwrap();
        assert_eq!((h.link(), h.says()), (None, AwayServer::None));
        h.check();
        h.check();
        assert_eq!(*GONE.lock().unwrap(), ["Mac a.example"]);
        let a = load(&p).unwrap();
        assert_eq!((a.server, a.from, a.from_key, a.unseen, a.off, a.gone.as_deref()), (None, None, None, false, false, Some("Mac")));
        // Somebody else's can take its place, and then the old news is over.
        h.heard(&at("b.example"), "Other", &other);
        assert_eq!((h.link(), load(&p).unwrap().gone), (Some(link("b.example")), None));
        trust.remove("Other").unwrap();
        h.check();
        seen(&p).unwrap();
        assert_eq!(load(&p).unwrap().gone, None);
        // A file that names a giver without its key.
        std::fs::write(&p, serde_json::json!({ "server": link("a.example").to_string(), "from": "Mac" }).to_string()).unwrap();
        trust.add("Mac", &mac).unwrap();
        assert_eq!(h.link(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

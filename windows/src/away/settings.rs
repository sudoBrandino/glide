//! `away.json`: which meeting point this computer uses, if any, and who chose it. The settings page, the
//! host agent, the viewer sessions and `glide host` all read and change this one file.
use super::link::Link;
use crate::protocol::AwayServer;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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
    /// Turned off by a person: no other computer can turn it on again.
    pub off: bool,
    /// Taken from another computer, and nobody here has seen that yet.
    pub unseen: bool,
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
    crate::host::trust::replace_private(path, text.as_bytes())?;
    Ok(true)
}

/// A person gave a link here.
pub fn set(path: &Path, link: &Link) -> Result<(), String> {
    change(path, |a| {
        (a.server, a.from, a.off, a.unseen) = (Some(link.to_string()), None, false, false);
        true
    })
    .map(drop)
}

/// A person turned it off here. That stays until a person gives a link again.
pub fn turn_off(path: &Path) -> Result<(), String> {
    change(path, |a| {
        (a.server, a.from, a.off, a.unseen) = (None, None, true, false);
        true
    })
    .map(drop)
}

/// The notice was seen.
pub fn seen(path: &Path) -> Result<(), String> {
    change(path, |a| std::mem::take(&mut a.unseen)).map(drop)
}

/// A paired viewer offers its server: taken only if there is none and nobody turned this off.
pub fn take(path: &Path, link: &Link, from: &str) -> Result<bool, String> {
    change(path, |a| {
        let free = !a.off && a.server.is_none();
        if free {
            (a.server, a.from, a.unseen) = (Some(link.to_string()), Some(crate::util::shown_name(from)), true);
        }
        free
    })
}

/// How a host's sessions hand the server over. None in a session = it doesn't (managed).
#[derive(Clone)]
pub struct Handover {
    pub path: PathBuf,
    /// Connections are limited to some networks on purpose: only a person here may set a server.
    pub closed: bool,
    /// Tells the person at this computer about a server that another one gave: its name, and whose it is.
    /// The Windows app does it by itself, from the file.
    pub tell: fn(&str, &str),
}

impl Handover {
    /// The server that this host waits at. While `closed`, one that another computer gave doesn't count,
    /// also when that was before.
    pub fn link(&self) -> Option<Link> {
        let a = current(&self.path);
        if self.closed { a.offers() } else { a.link() }
    }
    pub fn says(&self) -> AwayServer {
        match (self.link(), current(&self.path).off || self.closed) {
            (Some(l), _) => AwayServer::At(l.to_string()),
            (None, true) => AwayServer::Off,
            (None, false) => AwayServer::None,
        }
    }
    /// The viewer said `AwayServer`.
    pub fn heard(&self, m: &AwayServer, viewer: &str) {
        let AwayServer::At(text) = m else { return };
        let Some(link) = Link::parse(text).filter(|_| !self.closed) else { return };
        match take(&self.path, &link, viewer) {
            Ok(true) => {
                let viewer = crate::util::shown_name(viewer);
                crate::host::log(&format!("away: paired computers can now reach this one from anywhere through {}, given by “{viewer}”", link.name()));
                (self.tell)(&link.name(), &viewer);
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
        let h = Handover { path: p.clone(), closed: false, tell: |_, _| {} };
        let at = |l: &Link| AwayServer::At(l.to_string());
        assert_eq!(h.says(), AwayServer::None);
        Handover { closed: true, ..h.clone() }.heard(&at(&a), "Mac");
        assert_eq!(Handover { closed: true, ..h.clone() }.says(), AwayServer::Off);
        assert!(!p.exists());
        h.heard(&AwayServer::At("https://nonsense".into()), "Mac");
        h.heard(&AwayServer::Off, "Mac");
        assert_eq!(h.says(), AwayServer::None);
        h.heard(&at(&a), "Mac\u{202e}Book");
        let now = load(&p).unwrap();
        assert_eq!((now.link(), now.from.as_deref(), now.unseen), (Some(a.clone()), Some("MacBook"), true));
        assert_eq!((h.says(), now.offers()), (at(&a), None), "said to its viewers, offered to no other host");
        h.heard(&at(&b), "Other");
        assert_eq!(h.says(), at(&a), "the first one stays");
        let closed = Handover { closed: true, ..h.clone() };
        assert_eq!((closed.link(), closed.says()), (None, AwayServer::Off), "limited to some networks since then");
        seen(&p).unwrap();
        assert!(!load(&p).unwrap().unseen);
        turn_off(&p).unwrap();
        h.heard(&at(&b), "Other");
        assert_eq!((h.says(), load(&p).unwrap().link()), (AwayServer::Off, None), "off stays off");
        set(&p, &b).unwrap();
        assert_eq!((h.says(), load(&p).unwrap().offers()), (at(&b), Some(b.clone())));
        assert_eq!((closed.link(), closed.says()), (Some(b.clone()), at(&b)), "a person here chose it");
        h.heard(&at(&a), "Mac");
        assert_eq!(h.says(), at(&b), "a typed one is never replaced");
        assert!(!format!("{:?}", load(&p).unwrap()).contains("AAAA"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // A file that can't be read is neither used nor lost.
        std::fs::write(&p, "{ oops").unwrap();
        assert_eq!(h.says(), AwayServer::Off);
        h.heard(&at(&a), "Mac");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{ oops");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

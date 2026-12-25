//! The two files of the service: the broker's key and the list of allowed viewers
//! (docs/design/SECURE_DESKTOP.md, "Installing and updating"). Only what they contain; the service
//! writes them (`win::files`), the broker reads them.
//!
//! A list that can't be read, or of another version, allows nobody.

use super::broker::{display_name, Allowed, Key, Permissions};
use serde::{Deserialize, Serialize};

/// The list's own version. A higher one is from a newer Glide, whose rules we don't know.
const VERSION: u32 = 1;
/// More than anybody needs, so that the file and `Status` stay small.
pub const MAX_VIEWERS: usize = 64;
pub const MAX_LIST: usize = 64 * 1024;

const KEY_HEAD: &[u8] = b"glide-secure-key-1\n";
pub const KEY_FILE_LEN: usize = KEY_HEAD.len() + 32;

pub fn encode_key(k: &Key) -> Vec<u8> {
    [KEY_HEAD, k].concat()
}

pub fn decode_key(file: &[u8]) -> Option<Key> {
    let k: Key = file.strip_prefix(KEY_HEAD)?.try_into().ok()?;
    k.iter().any(|b| *b != 0).then_some(k)
}

/// One viewer, allowed for one Windows account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub viewer: Key,
    /// The account's SID.
    pub account: String,
    /// What the viewer calls itself.
    pub name: String,
    pub may: Permissions,
    /// Seconds since 1970; 0 = never.
    pub last_used: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct List(Vec<Entry>);

/// The list has no place left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Full;

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    viewers: Vec<Line>,
}

/// Permissions that this version doesn't know are left out when reading, so they count as not given.
#[derive(Serialize, Deserialize)]
struct Line {
    key: String,
    account: String,
    name: String,
    #[serde(default)]
    prompts: bool,
    #[serde(default)]
    lock: bool,
    #[serde(default)]
    last_used: u64,
}

impl List {
    pub fn decode(file: &[u8]) -> Result<List, &'static str> {
        if file.len() > MAX_LIST {
            return Err("too long");
        }
        // The version first: another one may have other fields.
        #[derive(Deserialize)]
        struct Head {
            version: u32,
        }
        let head: Head = serde_json::from_slice(file).map_err(|_| "not a list")?;
        if head.version != VERSION {
            return Err("from another version of Glide");
        }
        let f: File = serde_json::from_slice(file).map_err(|_| "not a list")?;
        if f.viewers.len() > MAX_VIEWERS {
            return Err("too many viewers");
        }
        let mut list = List::default();
        for l in f.viewers {
            let viewer = unhex(&l.key).ok_or("a key isn't one")?;
            if !is_sid(&l.account) {
                return Err("an account isn't one");
            }
            if list.position(&viewer, &l.account).is_some() {
                return Err("a viewer is there twice");
            }
            let may = Permissions { prompts: l.prompts, lock: l.lock };
            list.0.push(Entry { viewer, account: l.account, name: display_name(&l.name), may, last_used: l.last_used });
        }
        Ok(list)
    }

    pub fn encode(&self) -> Vec<u8> {
        let line = |e: &Entry| Line {
            key: hex(&e.viewer),
            account: e.account.clone(),
            name: e.name.clone(),
            prompts: e.may.prompts,
            lock: e.may.lock,
            last_used: e.last_used,
        };
        serde_json::to_vec_pretty(&File { version: VERSION, viewers: self.0.iter().map(line).collect() }).expect("plain data")
    }

    pub fn of<'a>(&'a self, account: &'a str) -> impl Iterator<Item = &'a Entry> {
        self.0.iter().filter(move |e| e.account == account)
    }

    /// For all accounts together.
    pub fn count(&self) -> usize {
        self.0.len()
    }

    /// Takes a viewer, or every one, off the list of this account. It returns those that were on it.
    pub fn remove(&mut self, account: &str, viewer: Option<&Key>) -> Vec<Key> {
        let mut gone = vec![];
        self.0.retain(|e| {
            let stays = e.account != account || viewer.is_some_and(|v| *v != e.viewer);
            if !stays {
                gone.push(e.viewer);
            }
            stays
        });
        gone
    }

    /// Allows a viewer for its account, instead of what it was allowed before, which this returns.
    pub fn allow(&mut self, e: Entry) -> Result<Option<Entry>, Full> {
        match self.position(&e.viewer, &e.account) {
            Some(i) => Ok(Some(std::mem::replace(&mut self.0[i], e))),
            None if self.0.len() < MAX_VIEWERS => {
                self.0.push(e);
                Ok(None)
            }
            None => Err(Full),
        }
    }

    pub fn entry(&self, viewer: &Key, account: &str) -> Option<&Entry> {
        self.position(viewer, account).map(|i| &self.0[i])
    }

    pub fn used(&mut self, account: &str, viewer: &Key, now: u64) -> bool {
        match self.position(viewer, account) {
            Some(i) => {
                self.0[i].last_used = now;
                true
            }
            None => false,
        }
    }

    /// What a viewer calls itself.
    pub fn name(&self, viewer: &Key, account: &str) -> Option<&str> {
        self.position(viewer, account).map(|i| self.0[i].name.as_str())
    }

    fn position(&self, viewer: &Key, account: &str) -> Option<usize> {
        self.0.iter().position(|e| e.viewer == *viewer && e.account == account)
    }

    #[cfg(test)]
    pub(crate) fn with(entries: Vec<Entry>) -> List {
        List(entries)
    }
}

impl Allowed for List {
    fn find(&self, viewer: &Key, account: &str) -> Option<Permissions> {
        self.position(viewer, account).map(|i| self.0[i].may)
    }
}

/// `S-1-…` as Windows writes it, at most as long as the longest one (15 numbers).
pub fn is_sid(s: &str) -> bool {
    let number = |p: &str| !p.is_empty() && p.len() <= 14 && p.bytes().all(|b| b.is_ascii_digit());
    s.len() <= MAX_SID && s.strip_prefix("S-1-").is_some_and(|r| r.split('-').all(number))
}

pub const MAX_SID: usize = 184;

pub fn hex(k: &Key) -> String {
    k.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Key> {
    let b = s.as_bytes();
    if b.len() != 64 || !b.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut k = [0u8; 32];
    for (i, out) in k.iter_mut().enumerate() {
        *out = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(k)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const KIM: &str = "S-1-5-21-1494619520-53836070-3185029261-1001";
    pub(crate) const LEE: &str = "S-1-5-21-1494619520-53836070-3185029261-1002";

    pub(crate) fn entry(n: u8, account: &str) -> Entry {
        Entry { viewer: [n; 32], account: account.into(), name: format!("Mac {n}"), may: Permissions { prompts: false, lock: true }, last_used: 7 }
    }

    #[test]
    fn a_list_survives_the_file() {
        let l = List::with(vec![entry(1, KIM), entry(1, LEE), entry(2, KIM)]);
        assert_eq!(List::decode(&l.encode()).unwrap(), l);
        assert_eq!(l.find(&[1; 32], KIM), Some(Permissions { prompts: false, lock: true }));
        assert_eq!(l.find(&[2; 32], LEE), None, "allowed for another account only");
    }

    #[test]
    fn what_it_does_not_understand_allows_nobody() {
        let good = String::from_utf8(List::with(vec![entry(1, KIM)]).encode()).unwrap();
        assert!(List::decode(good.as_bytes()).is_ok());
        for (what, bad) in [
            ("a newer version", good.replace("\"version\": 1", "\"version\": 2")),
            ("half a file", good[..good.len() / 2].into()),
            ("a short key", good.replace(&"01".repeat(32), &"01".repeat(31))),
            ("no account", good.replace(KIM, "kim")),
            ("a permission that is no answer", good.replace("\"lock\": true", "\"lock\": 1")),
            ("empty", String::new()),
            ("too long", good.clone() + &" ".repeat(MAX_LIST)),
        ] {
            assert_ne!(bad, good, "{what}");
            assert!(List::decode(bad.as_bytes()).is_err(), "{what}");
        }
        let unknown = good.replace("\"lock\": true", "\"sign_in\": true");
        assert_eq!(List::decode(unknown.as_bytes()).unwrap().find(&[1; 32], KIM), Some(Permissions::default()));
        let twice = List::with(vec![entry(1, KIM), entry(1, KIM)]).encode();
        assert!(List::decode(&twice).is_err());
        let many = List::with((0..=MAX_VIEWERS as u8).map(|n| entry(n, KIM)).collect()).encode();
        assert!(List::decode(&many).is_err());
    }

    #[test]
    fn allowing_replaces_and_has_an_end() {
        let mut l = List::with(vec![entry(1, KIM), entry(1, LEE)]);
        let new = Entry { may: Permissions { prompts: true, lock: false }, ..entry(1, KIM) };
        assert_eq!(l.allow(new.clone()), Ok(Some(entry(1, KIM))));
        assert_eq!((l.entry(&[1; 32], KIM), l.entry(&[1; 32], LEE)), (Some(&new), Some(&entry(1, LEE))));
        for n in 2..MAX_VIEWERS as u8 {
            assert_eq!(l.allow(entry(n, KIM)), Ok(None));
        }
        assert_eq!(l.allow(entry(200, KIM)), Err(Full));
        assert_eq!(l.allow(entry(5, KIM)), Ok(Some(entry(5, KIM))), "one that is there already has its place");
        // The longest names there are: the file still can be read.
        let mut long = List::default();
        for n in 0..MAX_VIEWERS as u8 {
            long.allow(Entry { name: "\u{1F5A5}".repeat(32), account: format!("S-1-5-21{}", "-4294967295".repeat(14)), ..entry(n, KIM) }).unwrap();
        }
        assert_eq!(List::decode(&long.encode()), Ok(long));
    }

    #[test]
    fn removing_touches_one_account_only() {
        let mut l = List::with(vec![entry(1, KIM), entry(1, LEE), entry(2, KIM)]);
        assert_eq!(l.remove(LEE, Some(&[2; 32])), [[0; 32]; 0]);
        assert_eq!(l.remove(KIM, Some(&[1; 32])), [[1; 32]]);
        assert_eq!(l, List::with(vec![entry(1, LEE), entry(2, KIM)]));
        assert!(!l.remove(KIM, None).is_empty());
        assert!(l.remove(KIM, None).is_empty());
        assert_eq!(l, List::with(vec![entry(1, LEE)]));
    }

    #[test]
    fn a_key_file_has_one_form() {
        let k = [9u8; 32];
        let f = encode_key(&k);
        assert_eq!((f.len(), decode_key(&f)), (KEY_FILE_LEN, Some(k)));
        assert_eq!(decode_key(&f[..f.len() - 1]), None);
        assert_eq!(decode_key(&[f.clone(), vec![0]].concat()), None);
        assert_eq!(decode_key(&encode_key(&[0; 32])), None, "an empty key");
        assert_eq!(decode_key(&[1; KEY_FILE_LEN]), None);
    }

    #[test]
    fn sids() {
        for s in [KIM, "S-1-5-18", "S-1-5-80-872444092-3639465317-3787356170-2222033847-2130801391"] {
            assert!(is_sid(s), "{s}");
        }
        for s in ["", "S-1-", "S-1-5-", "s-1-5-18", "S-1-5-18 ", "S-1-5--18", "S-1-5-x", "S-2-5-18"] {
            assert!(!is_sid(s), "{s}");
        }
        assert!(!is_sid(&("S-1-5".to_string() + &"-1234567890".repeat(17))));
    }
}

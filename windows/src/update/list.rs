//! The signed list of a release's downloads (docs/design/UPDATES.md): the signature is checked
//! before anything in it is read, then whether it says something new. The reference is
//! tools/glide_update.py, and docs/update-vectors.json has the cases.

use super::version::Version;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};

/// Keep the two public keys together. The canonical Ed25519 text remains the ID
/// in both stores, even when a spare moves up or an older Glide reads the file.
#[derive(Clone, Debug)]
struct Key {
    name: String,
    id: String,
    ed: VerifyingKey,
    ml: Option<String>,
}

impl Key {
    fn verifies(&self, data: &[u8], context: &[u8], signature: &[u8]) -> bool {
        self.ml.as_ref().and_then(|m| base64(m.as_bytes())).is_some_and(|key| super::mldsa::verify(&key, data, context, signature))
    }
}

/// The parser, never the contents of a key file or a download, determines the format.
#[derive(Clone, Debug, Default)]
pub struct Keys {
    all: Vec<Key>,
    withdrawn: Vec<String>,
    paired: bool,
}

impl Keys {
    pub fn parse(text: &str) -> Keys {
        Keys { all: Self::read(text, false).unwrap_or_default(), ..Self::default() }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) fn parse_pairs(text: &str) -> Keys {
        let all = Self::read(text, true).filter(|a| a.len() == 2).unwrap_or_default();
        Keys { all, paired: true, withdrawn: Vec::new() }
    }

    /// Printable ASCII, LF or CRLF, spaces between fields and # for comments.
    /// Anything wrong in any line invalidates the entire file.
    fn read(text: &str, paired: bool) -> Option<Vec<Key>> {
        let mut all: Vec<Key> = Vec::new();
        for line in text.lines() {
            if !line.bytes().all(|b| matches!(b, b' '..=b'~')) {
                return None;
            }
            let mut fields = line.split('#').next()?.split_ascii_whitespace();
            let Some(name) = fields.next() else { continue };
            let id = fields.next()?;
            let ed = VerifyingKey::from_bytes(&base64(id.as_bytes())?.try_into().ok()?).ok()?;
            let ml = if paired {
                let m = fields.next()?;
                if base64(m.as_bytes())?.len() != 1952 || all.iter().any(|k| k.ml.as_deref() == Some(m)) {
                    return None;
                }
                Some(m.to_owned())
            } else {
                None
            };
            if fields.next().is_some() || ed.is_weak() || all.iter().any(|k| k.name == name || k.id == id) {
                return None;
            }
            all.push(Key { name: name.into(), id: id.into(), ed, ml });
        }
        Some(all)
    }

    pub fn paired(&self) -> bool {
        self.paired
    }

    pub fn file_name(&self) -> &'static str {
        if self.paired { "glide-update-2.txt" } else { "glide-update.txt" }
    }

    pub fn max_bytes(&self) -> usize {
        if self.paired { ML_LINE + MAX_LIST } else { MAX_LIST }
    }

    /// The same, but nothing that these keys signed counts any more.
    pub fn without(&self, withdrawn: &[String]) -> Keys {
        Keys { withdrawn: withdrawn.to_vec(), ..self.clone() }
    }

    /// The keys that a list from `key` withdraws: all before it. So a mistake with the key in use, or
    /// its theft, can be put right with the spare, whatever it has signed until then.
    pub fn before(&self, key: &str) -> Vec<String> {
        self.all.iter().take_while(|k| k.id != key).map(|k| k.id.clone()).collect()
    }

    /// Both keys are there: the one in use and the spare. With one alone the project could never
    /// move to another, so nothing is installed then.
    pub fn complete(&self) -> bool {
        self.all.len() >= 2
    }
}

/// Why a list isn't used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not signed with one of the project's keys.
    Signature,
    Format,
    /// Behind the last one seen, or too old to say that nothing newer exists.
    Old,
    /// Signed later than now.
    Future,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refused::Signature => "it isn't signed by the Glide project",
            Refused::Format => "it can't be read",
            Refused::Old => "it is out of date",
            Refused::Future => "its date is in the future; is this computer's clock right?",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// One download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    /// `macos-universal`, `macos-arm64`, `windows-x64`.
    pub system: &'static str,
    pub name: String,
    pub size: u64,
    pub sha256: [u8; 32],
    /// The files inside (Windows).
    pub contents: Vec<Member>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    New,
    Changed,
    Fixed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub kind: Kind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    pub version: String,
    pub date: String,
    /// When it was signed, in seconds since 1970: it only rises.
    pub number: u64,
    pub files: Vec<Download>,
    pub notes: Vec<Note>,
    /// The key that signed it, in base64.
    pub key: String,
}

impl List {
    pub fn windows(&self) -> Option<&Download> {
        self.files.iter().find(|f| f.system == "windows-x64")
    }
}

pub const MAX_LIST: usize = 64 * 1024;
const ML_CONTEXT: &[u8] = b"glide-update-mldsa65-v1";
const ML_LINE: usize = 4437;
const MAGIC: &str = "glide-update-v1";
const MAX_FILES: usize = 8;
const MAX_CONTENTS: usize = 16;
const MAX_NOTES: usize = 40;
const MAX_NOTE: usize = 300;
const MAX_DOWNLOAD: u64 = 200 << 20;
/// A list signed longer ago can't say that nothing newer exists.
const MAX_AGE: u64 = 366 * 86400;
/// A list signed later than this from now isn't used: once remembered, its number would keep every
/// honest one out.
const MAX_AHEAD: u64 = 2 * 86400;

/// The name of a version's download.
fn download_name(system: &str, version: &str) -> Option<(&'static str, String)> {
    let system = ["macos-universal", "macos-arm64", "windows-x64"].into_iter().find(|s| *s == system)?;
    Some((system, format!("Glide-{version}-{system}.zip")))
}

/// Strict base64: padded, and nothing but what encoding gives.
pub(super) fn base64(s: &[u8]) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    if s.is_empty() || !s.len().is_multiple_of(4) {
        return None;
    }
    let pad = s.iter().rev().take_while(|c| **c == b'=').count();
    if pad > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut bits, mut n) = (0u32, 0);
    for c in &s[..s.len() - pad] {
        bits = bits << 6 | u32::from(value(*c)?);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    (bits == 0).then_some(out)
}

pub(super) fn hash(s: &str) -> Option<[u8; 32]> {
    let hex = s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    hex.then(|| crate::util::unhex(s).try_into().ok()).flatten()
}

/// A plain file name, for a file of Glide's own in its folder.
pub(super) fn member_name(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=64).contains(&b.len()) && b[0].is_ascii_alphanumeric() && b[b.len() - 1] != b'.' && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn clean(text: &str) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars().filter(|c| !hidden(*c)).take(MAX_NOTE).collect()
}

#[derive(Deserialize)]
struct RawMember {
    name: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct RawFile {
    name: String,
    size: u64,
    sha256: String,
    contents: Option<Vec<RawMember>>,
}

#[derive(Deserialize)]
struct RawNote {
    kind: String,
    text: String,
}

#[derive(Deserialize)]
struct RawList {
    r#type: String,
    version: String,
    date: String,
    number: u64,
    files: Vec<serde_json::Value>,
    #[serde(default)]
    notes: Vec<RawNote>,
}

fn sized(size: u64) -> bool {
    (1..=MAX_DOWNLOAD).contains(&size)
}

fn parse(payload: &[u8]) -> Option<List> {
    let raw: RawList = serde_json::from_slice(payload).ok()?;
    let digits = |r: std::ops::Range<usize>| raw.date.get(r).is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()));
    let date = raw.date.len() == 10 && digits(0..4) && digits(5..7) && digits(8..10) && raw.date.as_bytes()[4] == b'-' && raw.date.as_bytes()[7] == b'-';
    let release = Version::parse(&raw.version).is_some_and(|v| v.is_release()) && !raw.version.contains('-');
    let counts = (1..=MAX_FILES).contains(&raw.files.len()) && raw.notes.len() <= MAX_NOTES;
    if raw.r#type != "glide-update" || !date || !release || !counts || !(1..=1 << 53).contains(&raw.number) {
        return None;
    }
    let mut files: Vec<Download> = Vec::new();
    for value in raw.files {
        let system = value.get("for")?.as_str()?.to_string();
        // A system this version doesn't know.
        let Some((system, name)) = download_name(&system, &raw.version) else { continue };
        let f: RawFile = serde_json::from_value(value).ok()?;
        if f.name != name || !sized(f.size) || files.iter().any(|o| o.system == system) {
            return None;
        }
        let mut contents: Vec<Member> = Vec::new();
        if system == "windows-x64" {
            for m in f.contents? {
                let twice = contents.iter().any(|o| o.name.eq_ignore_ascii_case(&m.name));
                if !member_name(&m.name) || !sized(m.size) || twice || contents.len() == MAX_CONTENTS {
                    return None;
                }
                contents.push(Member { sha256: hash(&m.sha256)?, name: m.name, size: m.size });
            }
            contents.iter().find(|m| m.name == "Glide.exe")?;
        }
        files.push(Download { system, name, size: f.size, sha256: hash(&f.sha256)?, contents });
    }
    let kind = |k: &str| match k {
        "new" => Kind::New,
        "fixed" => Kind::Fixed,
        _ => Kind::Changed,
    };
    let notes = raw.notes.iter().map(|n| Note { kind: kind(&n.kind), text: clean(&n.text) }).collect();
    Some(List { version: raw.version, date: raw.date, number: raw.number, files, notes, key: String::new() })
}

fn ml_signature(text: &[u8]) -> Option<Vec<u8>> {
    base64(text).filter(|s| s.len() == 3309)
}

/// Verify both headers against the same immutable bytes before parsing any JSON.
/// Only the Ed25519 signer's own partner can vouch for the complete inner file.
pub fn open(data: &[u8], keys: &Keys) -> Result<List, Refused> {
    if !keys.complete() {
        return Err(if keys.paired { Refused::Format } else { Refused::Signature });
    }
    if data.len() > keys.max_bytes() {
        return Err(Refused::Format);
    }
    let (outer, inner) = if keys.paired {
        let (line, inner) = data.split_at_checked(ML_LINE).ok_or(Refused::Format)?;
        let digits = line.strip_prefix(ML_CONTEXT).and_then(|s| s.strip_prefix(b" ")).and_then(|s| s.strip_suffix(b"\n"));
        (Some(digits.and_then(ml_signature).ok_or(Refused::Format)?), inner)
    } else {
        (None, data)
    };
    let mut lines = inner.splitn(2, |b| *b == b'\n');
    let line = lines.next().ok_or(Refused::Format)?;
    let payload = lines.next().ok_or(Refused::Format)?;
    let signature = line.strip_prefix(MAGIC.as_bytes()).and_then(|l| l.strip_prefix(b" ")).and_then(base64);
    let signature: [u8; 64] = signature.and_then(|s| s.try_into().ok()).ok_or(Refused::Format)?;
    let message = [MAGIC.as_bytes(), b"\n", payload].concat();
    let ed = Signature::from_bytes(&signature);
    let key = keys.all.iter().find(|k| !keys.withdrawn.contains(&k.id) && k.ed.verify_strict(&message, &ed).is_ok()).ok_or(Refused::Signature)?;
    if outer.is_some_and(|sig| !key.verifies(inner, ML_CONTEXT, &sig)) {
        return Err(Refused::Signature);
    }
    Ok(List { key: key.id.clone(), ..parse(payload).ok_or(Refused::Format)? })
}

/// Read at most one byte past the limit, enough for open to refuse an oversized file.
pub(super) fn read_file(path: &std::path::Path, keys: &Keys) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    std::fs::File::open(path)?.take(keys.max_bytes() as u64 + 1).read_to_end(&mut data)?;
    Ok(data)
}

fn verdict(result: Result<bool, Refused>) -> &'static str {
    match result {
        Ok(true) => "newer",
        Ok(false) => "current",
        Err(Refused::Signature) => "signature",
        Err(Refused::Format) => "format",
        Err(Refused::Old) => "old",
        Err(Refused::Future) => "future",
    }
}

/// --check-update-list [FILE] reports this build's keys and checks a local file
/// as on a fresh install. It never starts the updater or touches either store.
pub(crate) fn check_file(path: Option<&str>) -> std::process::ExitCode {
    use serde_json::json;
    use std::process::ExitCode;
    let keys = super::keys();
    let public: Vec<_> = keys.all.iter().map(|k| json!({"name": k.name, "ed25519": k.id, "mldsa65": k.ml})).collect();
    let mut report = json!({"file": keys.file_name(), "keys": public});
    let mut ok = keys.complete();
    if let Some(path) = path {
        let mut memory = super::memory::Memory::default();
        match read_file(path.as_ref(), &keys) {
            Ok(data) => {
                let result = memory.take(&data, &keys, super::running(), super::now()).map(|(l, newer)| {
                    report["version"] = l.version.into();
                    report["signer"] = l.key.into();
                    newer
                });
                ok = result.is_ok();
                report["result"] = verdict(result).into();
            }
            Err(e) => {
                eprintln!("Glide: {path}: {e}");
                report["result"] = "unreadable".into();
                ok = false;
            }
        }
    }
    println!("{report}");
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// What this computer has seen so far that one key signed correctly.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Seen {
    pub number: u64,
    /// Empty: nothing yet.
    pub version: String,
}

impl Seen {
    pub fn note(&mut self, l: &List) {
        self.number = self.number.max(l.number);
        if self.version.is_empty() || super::version::older(&self.version, &l.version) {
            self.version.clone_from(&l.version);
        }
    }
}

/// Not signed later than now, give or take a clock that is wrong.
pub fn in_time(list: &List, now: u64) -> Result<(), Refused> {
    if list.number > now.saturating_add(MAX_AHEAD) { Err(Refused::Future) } else { Ok(()) }
}

/// Does `list` have something newer than `running`? `seen`: of the key that signed it. `now`: seconds
/// since 1970.
pub fn newer(list: &List, running: &str, seen: &Seen, now: u64) -> Result<bool, Refused> {
    in_time(list, now)?;
    if list.number < seen.number || super::version::older(&list.version, &seen.version) {
        return Err(Refused::Old);
    }
    if super::version::older(running, &list.version) {
        return Ok(true);
    }
    if now.saturating_sub(list.number) > MAX_AGE {
        return Err(Refused::Old);
    }
    Ok(false)
}

#[cfg(test)]
mod paired;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../../../docs/update-vectors.json")).unwrap()
    }

    #[test]
    fn decides_as_the_reference() {
        let v = vectors();
        let keys = Keys::parse(v["keys"].as_str().unwrap());
        assert!(keys.complete());
        let mut n = 0;
        for c in v["cases"].as_array().unwrap() {
            let s = |k: &str| c[k].as_str().unwrap_or_else(|| panic!("{k} in {c}"));
            let data = if s("data").is_empty() { Vec::new() } else { base64(s("data").as_bytes()).unwrap() };
            let seen = Seen { number: c["seen_number"].as_u64().unwrap(), version: s("seen_version").into() };
            let found = open(&data, &keys);
            let result = found.as_ref().map_err(|e| *e).and_then(|l| newer(l, s("running"), &seen, c["now"].as_u64().unwrap()));
            let got = verdict(result);
            assert_eq!(got, s("result"), "{}", s("name"));
            if got == "newer" {
                let l = found.unwrap();
                assert_eq!((l.version.as_str(), l.date.as_str(), l.number), (s("version"), s("date"), c["number"].as_u64().unwrap()));
                let notes: Vec<Value> = l.notes.iter().map(|n| serde_json::json!({"kind": match n.kind { Kind::New => "new", Kind::Changed => "changed", Kind::Fixed => "fixed" }, "text": n.text})).collect();
                assert_eq!(Value::Array(notes), c["notes"], "{}", s("name"));
                let names: serde_json::Map<String, Value> = l.files.iter().map(|f| (f.system.to_string(), f.name.clone().into())).collect();
                assert_eq!(Value::Object(names), c["names"], "{}", s("name"));
            }
            n += 1;
        }
        assert!(n >= 60);
    }

    #[test]
    fn versions_in_order() {
        let v = vectors();
        let list: Vec<&str> = v["versions_in_order"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
        for (i, a) in list.iter().enumerate() {
            for (k, b) in list.iter().enumerate() {
                assert_eq!(Version::parse(a).unwrap().cmp(&Version::parse(b).unwrap()), i.cmp(&k), "{a} and {b}");
            }
        }
        for bad in v["not_versions"].as_array().unwrap() {
            assert_eq!(Version::parse(bad.as_str().unwrap()), None, "{bad}");
        }
        assert!(Version::parse(env!("CARGO_PKG_VERSION")).is_some());
    }

    #[test]
    fn key_files_as_the_reference() {
        let v = vectors();
        let files = v["key_files"].as_array().unwrap();
        for f in files {
            // The apps have the file as text; one that isn't can't be built in.
            let data = f["data"].as_str().filter(|d| !d.is_empty()).map_or_else(Vec::new, |d| base64(d.as_bytes()).unwrap());
            let keys = std::str::from_utf8(&data).map_or_else(|_| Keys::default(), Keys::parse);
            let got: Vec<&str> = keys.all.iter().map(|k| k.id.as_str()).collect();
            let want: Vec<&str> = f["keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap()).collect();
            assert_eq!(got, want, "{}", f["name"]);
        }
        assert!(files.len() >= 40);
    }

    #[test]
    fn key_file() {
        let v = vectors();
        let two = v["keys"].as_str().unwrap();
        let one = two.lines().next().unwrap();
        assert!(!Keys::parse(one).complete() && !Keys::parse("# nothing\n\n").complete());
        assert!(!Keys::parse(&format!("{one}\n{one}\n")).complete(), "the same key twice isn't a spare");
        assert!(!Keys::parse(&format!("{two}third AAAA\n")).complete(), "a broken line spoils the file");
        assert!(Keys::parse(&format!("# note\n{two}\n")).complete());
        // The project's own file is readable; until its keys exist it has none.
        let own = super::super::KEYS_FILE;
        let lines = own.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).count();
        assert_eq!(Keys::parse(own).all.len(), lines, "packaging/update-keys.txt has a broken line");
        assert!(lines == 0 || lines >= 2, "the key in use and the spare come together");
    }

    #[test]
    fn seen_only_rises() {
        let list = |version: &str, number| List { version: version.into(), date: String::new(), number, files: vec![], notes: vec![], key: String::new() };
        let mut s = Seen::default();
        s.note(&list("1.2.0", 10));
        s.note(&list("1.1.0", 12));
        assert_eq!(s, Seen { number: 12, version: "1.2.0".into() });
        assert_eq!(newer(&list("1.2.0", 12), "1.0.0", &s, 13), Ok(true));
        assert_eq!(newer(&list("1.2.0", 11), "1.0.0", &s, 13), Err(Refused::Old));
    }

    #[test]
    fn one_key_alone_opens_nothing() {
        let v = vectors();
        let good = base64(v["cases"][0]["data"].as_str().unwrap().as_bytes()).unwrap();
        let two = v["keys"].as_str().unwrap();
        assert!(open(&good, &Keys::parse(two)).is_ok());
        assert_eq!(open(&good, &Keys::parse(two.lines().next().unwrap())), Err(Refused::Signature));
    }

    /// Whatever a server sends: an answer, never a panic.
    #[test]
    fn rubbish_is_refused() {
        let v = vectors();
        let keys = Keys::parse(v["keys"].as_str().unwrap());
        let good = base64(v["cases"][0]["data"].as_str().unwrap().as_bytes()).unwrap();
        // All of the first line, and samples of the rest: a signature check is slow without optimizing.
        for i in (0..120).chain((120..good.len()).step_by(41)) {
            assert!(open(&good[..i], &keys).is_err(), "cut at {i}");
            let mut b = good.clone();
            b[i] ^= 0x20;
            assert!(open(&b, &keys).is_err(), "changed at {i}");
        }
    }
}

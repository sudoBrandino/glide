//! Fetching the signed list and the download it names, and checking them.

use super::list::{Download, Keys, List, Member, Refused, MAX_LIST};
use super::memory::Memory;
use super::zip;
use crate::protocol::UpdateStep;

/// Plain downloads: `GET`, https, a few redirects, nothing about the user or this computer.
pub trait Net {
    /// The whole answer, at most `max` bytes. `progress` gets the bytes so far; false stops.
    fn get(&self, url: &str, max: u64, progress: &mut dyn FnMut(u64) -> bool) -> Result<Vec<u8>, String>;
}

/// GitHub answers with the newest release that is published and isn't a candidate.
pub const LATEST: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest/download/glide-update.txt");
const RELEASES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/download");

/// Redirects that are followed: GitHub sends every download to another server of its own.
pub const REDIRECTS: usize = 5;

/// Where a redirect from `at` leads. Only to https: the content is signed, but who asks for what is
/// nobody else's business. (A test's own server is reached without.)
pub fn redirect(at: &str, location: &str) -> Result<String, String> {
    use crate::cloud::managed::Url;
    let from = Url::parse(at)?;
    let to = if location.starts_with('/') && !location.starts_with("//") { format!("{}{location}", from.origin()) } else { location.to_string() };
    let url = Url::parse(&to)?;
    if url.scheme == "https" || (from.scheme == "http" && url.scheme == "http" && url.is_loopback_ip()) {
        return Ok(to);
    }
    Err("the server sent us to an address that isn't encrypted".into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// What the other computer is told (`unchecked`, `bad_download`).
    pub step: UpdateStep,
    /// For the log and, in Settings, for the user.
    pub why: String,
}

fn fail<T>(step: UpdateStep, why: impl Into<String>) -> Result<T, Failure> {
    Err(Failure { step, why: why.into() })
}

/// Gets the newest list. Some: it has a newer version than `running`. `m` remembers it, and what
/// changed in it must be saved after an error too. Without the project's keys nobody is asked.
pub fn look(net: &dyn Net, url: &str, keys: &Keys, m: &mut Memory, running: &str, now: u64) -> Result<Option<List>, Failure> {
    let unchecked = UpdateStep::Unchecked;
    if !keys.complete() {
        return fail(unchecked, "this copy of Glide doesn't update itself");
    }
    let data = net.get(url, MAX_LIST as u64, &mut |_| true).map_err(|why| Failure { step: unchecked, why })?;
    match m.take(&data, keys, running, now) {
        Ok((l, newer)) => Ok(newer.then_some(l)),
        Err(e @ (Refused::Old | Refused::Future)) => fail(unchecked, format!("GitHub's answer can't be used: {e}")),
        Err(e) => fail(unchecked, format!("the list of versions can't be used: {e}")),
    }
}

/// Downloads `d` of `version` and checks it. `percent` gets 0–100; false stops.
pub fn download(net: &dyn Net, base: Option<&str>, version: &str, d: &Download, percent: &mut dyn FnMut(u8) -> bool) -> Result<Vec<u8>, Failure> {
    let bad = UpdateStep::BadDownload;
    let url = match base {
        Some(b) => format!("{b}/{}", d.name),
        None => format!("{RELEASES}/v{version}/{}", d.name),
    };
    let data = net.get(&url, d.size, &mut |n| percent((n.min(d.size) * 100 / d.size) as u8)).map_err(|why| Failure { step: bad, why })?;
    zip::check(&data, d).map_err(|why| Failure { step: bad, why })?;
    Ok(data)
}

/// Every file the list names, checked one by one.
pub fn unpack(zip: &[u8], d: &Download) -> Result<Vec<(Member, Vec<u8>)>, Failure> {
    d.contents.iter().map(|m| zip::take(zip, m).map(|data| (m.clone(), data))).collect::<Result<_, _>>().map_err(|why| Failure { step: UpdateStep::BadDownload, why })
}

#[cfg(test)]
mod tests {
    use super::super::list;
    use super::super::tests::{Signer, Web};
    use super::*;

    const URL: &str = "https://example.com/list";

    #[test]
    fn looks_and_remembers() {
        let s = Signer::new();
        let zip = zip::tests::make(&[("Glide.exe", b"new", true)]);
        let web = Web::default().with(URL, s.list("1.2.0", 100, &zip, &[("Glide.exe", b"new")]));
        let mut m = Memory::default();
        assert_eq!(look(&web, URL, &s.keys, &mut m, "1.1.0", 200).unwrap().unwrap().version, "1.2.0");
        assert_eq!((m.seen.values().next().unwrap().number, m.newest(), m.looked), (100, "1.2.0", 200));
        assert_eq!(look(&web, URL, &s.keys, &mut m, "1.2.0", 300).unwrap(), None);
        assert_eq!(m.looked, 300);

        // Somebody in between shows the list from before: not "nothing new".
        let old = Web::default().with(URL, s.list("1.1.0", 50, &zip, &[("Glide.exe", b"new")]));
        let e = look(&old, URL, &s.keys, &mut m, "1.1.0", 400).unwrap_err();
        assert_eq!(e.step, UpdateStep::Unchecked);
        assert!(e.why.contains("out of date"), "{}", e.why);
        assert_eq!((m.seen.values().next().unwrap().number, m.looked), (100, 300), "nothing is remembered from it");

        let e = look(&Web::default().with(URL, b"<html>sign in to this network</html>".to_vec()), URL, &s.keys, &mut m, "1.1.0", 400).unwrap_err();
        assert_eq!(e.step, UpdateStep::Unchecked);
        assert!(look(&Web::default(), URL, &s.keys, &mut m, "1.1.0", 400).is_err(), "offline");
    }

    #[test]
    fn without_both_keys_nobody_is_asked() {
        let s = Signer::new();
        for keys in [Keys::default(), Keys::parse(s.text.lines().next().unwrap())] {
            let mut m = Memory { look: Some(true), ..Default::default() };
            let before = m.clone();
            assert!(look(&super::super::tests::NoWeb, URL, &keys, &mut m, "1.1.0", 400).is_err());
            assert_eq!(m, before);
        }
    }

    #[test]
    fn downloads_only_the_file_in_the_list() {
        let s = Signer::new();
        let zip = zip::tests::make(&[("Glide.exe", b"new", true), ("README.txt", b"hi", false)]);
        let l = list::open(&s.list("1.2.0", 100, &zip, &[("Glide.exe", b"new"), ("README.txt", b"hi")]), &s.keys).unwrap();
        let d = l.files.iter().find(|f| f.system == "windows-x64").unwrap();
        let url = "https://github.com/sudoBrandino/glide/releases/download/v1.2.0/Glide-1.2.0-windows-x64.zip";
        let mut seen = Vec::new();
        let got = download(&Web::default().with(url, zip.clone()), None, "1.2.0", d, &mut |p| {
            seen.push(p);
            true
        });
        assert_eq!(got.unwrap(), zip);
        assert_eq!(seen.last(), Some(&100));
        assert_eq!(unpack(&zip, d).unwrap().len(), 2);
        for bad in [zip[..zip.len() - 1].to_vec(), [&zip[..], b"x"].concat(), vec![0; zip.len()], vec![]] {
            assert_eq!(download(&Web::default().with(url, bad), None, "1.2.0", d, &mut |_| true).unwrap_err().step, UpdateStep::BadDownload);
        }
        assert!(download(&Web::default().with(url, zip), None, "1.2.0", d, &mut |_| false).is_err(), "cancelled");
    }

    #[test]
    fn redirects_stay_encrypted() {
        let from = "https://github.com/x/releases/latest/download/glide-update.txt";
        assert_eq!(redirect(from, "https://objects.example.com/a?b=c").unwrap(), "https://objects.example.com/a?b=c");
        assert_eq!(redirect(from, "/x/releases/download/v1/glide-update.txt").unwrap(), "https://github.com/x/releases/download/v1/glide-update.txt");
        for bad in ["http://objects.example.com/a", "http://127.0.0.1/a", "ftp://x/a", "//example.com/a", "file:///c:/x", "https://user@example.com/", ""] {
            assert!(redirect(from, bad).is_err(), "{bad}");
        }
    }
}

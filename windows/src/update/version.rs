//! Release versions in order: `1.2.3`, and `1.2.3-rc.1` before it.

use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Number(u64),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    core: [u32; 3],
    /// Empty: a release.
    pre: Vec<Part>,
}

fn number(s: &str) -> Option<u32> {
    let digits = !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit());
    (digits && (s == "0" || !s.starts_with('0'))).then(|| s.parse().ok()).flatten()
}

impl Version {
    /// None: not a version.
    pub fn parse(s: &str) -> Option<Version> {
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let mut parts = core.split('.').map(number);
        let core = [parts.next()??, parts.next()??, parts.next()??];
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(p) if p.is_empty() || p.len() > 64 || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.') => return None,
            Some(p) => p.split('.').map(|x| if !x.is_empty() && x.len() < 19 && x.bytes().all(|b| b.is_ascii_digit()) { Part::Number(x.parse().unwrap_or(0)) } else { Part::Text(x.into()) }).collect(),
        };
        Some(Version { core, pre })
    }

    pub fn is_release(&self) -> bool {
        self.pre.is_empty()
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Version) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Version) -> Ordering {
        let part = |a: &Part, b: &Part| match (a, b) {
            (Part::Number(a), Part::Number(b)) => a.cmp(b),
            (Part::Text(a), Part::Text(b)) => a.cmp(b),
            (Part::Number(_), Part::Text(_)) => Ordering::Less,
            (Part::Text(_), Part::Number(_)) => Ordering::Greater,
        };
        self.core.cmp(&o.core).then_with(|| self.is_release().cmp(&o.is_release())).then_with(|| {
            let first = self.pre.iter().zip(&o.pre).map(|(a, b)| part(a, b)).find(|c| c.is_ne());
            first.unwrap_or_else(|| self.pre.len().cmp(&o.pre.len()))
        })
    }
}

/// Is `a` older than `b`? No, if one of them isn't a version.
pub fn older(a: &str, b: &str) -> bool {
    matches!((Version::parse(a), Version::parse(b)), (Some(a), Some(b)) if a < b)
}

//! The link to a meeting point, `https://HOST[:PORT]/#KEY` (docs/AWAY_PROTOCOL.md §1).
use std::net::{Ipv4Addr, Ipv6Addr};

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const KEY_LEN: usize = 26;

/// A checked link. Its key lets anyone use the server, so `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq)]
pub struct Link {
    tls: bool,
    /// Lower case, IPv6 in brackets.
    host: String,
    port: u16,
    key: String,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Link({})", self.origin())
    }
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}://{}", if self.tls { "https" } else { "http" }, self.host)?;
        if self.port != default_port(self.tls) {
            write!(f, ":{}", self.port)?;
        }
        write!(f, "/#{}", self.key)
    }
}

fn default_port(tls: bool) -> u16 {
    if tls {
        443
    } else {
        80
    }
}

impl Link {
    pub fn parse(text: &str) -> Option<Link> {
        let text = text.trim();
        if !text.bytes().all(|b| (32..127).contains(&b)) {
            return None;
        }
        let (place, key) = text.split_once('#')?;
        let (tls, place) = match place.split_once("://") {
            Some((s, rest)) if s.eq_ignore_ascii_case("https") => (true, rest),
            Some((s, rest)) if s.eq_ignore_ascii_case("http") => (false, rest),
            Some(_) => return None,
            None => (true, place),
        };
        let place = place.strip_suffix('/').unwrap_or(place);
        // The colon before the port is the last one, unless that is inside an IPv6 address.
        let (host, port) = match place.rsplit_once(':') {
            Some((h, p)) if !p.contains(']') => (h, Some(p)),
            _ => (place, None),
        };
        let port = match port {
            None => default_port(tls),
            Some(p) if (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()) => p.parse().ok().filter(|p| *p != 0)?,
            Some(_) => return None,
        };
        let host = host.to_ascii_lowercase();
        let loopback = check_host(&host)?;
        if !tls && !loopback {
            return None;
        }
        Some(Link { tls, host, port, key: parse_key(key)? })
    }

    /// A link that another computer sent (PROTOCOL.md §3.9): never one to this computer without TLS, which would
    /// have this one ask its own programs.
    pub fn from_other(text: &str) -> Option<Link> {
        Link::parse(text).filter(|l| l.tls)
    }

    /// `HOST:PORT`, what the box numbers are made for.
    pub fn origin(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
    /// The server's name for people: without the usual port and without the key.
    pub fn name(&self) -> String {
        if self.port == default_port(self.tls) {
            self.host.clone()
        } else {
            self.origin()
        }
    }
    pub fn tls(&self) -> bool {
        self.tls
    }
    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn key(&self) -> &str {
        &self.key
    }
}

/// None = not a host; else whether it is a loopback address.
fn check_host(host: &str) -> Option<bool> {
    if let Some(v6) = host.strip_prefix('[') {
        return Some(v6.strip_suffix(']')?.parse::<Ipv6Addr>().ok()?.is_loopback());
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.last()?.bytes().all(|b| b.is_ascii_digit()) {
        return Some(host.parse::<Ipv4Addr>().ok()?.is_loopback());
    }
    let label = |l: &&str| {
        (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    (host.len() <= 253 && labels.iter().all(label)).then_some(false)
}

fn parse_key(text: &str) -> Option<String> {
    let key: String = text.chars().filter(|c| !matches!(c, ' ' | '-')).map(|c| c.to_ascii_uppercase()).collect();
    let last = ALPHABET.iter().position(|a| Some(a) == key.as_bytes().last())?;
    // 26 characters are 130 bits, 2 more than the key has.
    (key.len() == KEY_LEN && key.bytes().all(|b| ALPHABET.contains(&b)) && last.is_multiple_of(4)).then_some(key)
}

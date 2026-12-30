//! The config file, and the links it makes (docs/AWAY_PROTOCOL.md §1).
use serde::Deserialize;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;

pub const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the apps reach this server, `https://meet.example.org`. Goes into the links.
    pub url: String,
    pub listen: Vec<SocketAddr>,
    pub keys: Vec<String>,
    pub certificate: Option<PathBuf>,
    pub private_key: Option<PathBuf>,
    /// Web proxies in front of this server: they may connect without TLS, and their
    /// `X-Forwarded-For` is believed.
    #[serde(default)]
    pub trusted_proxies: Vec<Net>,
    pub stun_listen: Option<Vec<SocketAddr>>,
    /// STUN servers that the apps are told, `host:port`. Not given: this server's own.
    pub stun: Option<Vec<String>>,
    #[serde(default = "yes")]
    pub relay: bool,
    #[serde(default)]
    pub limits: Limits,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    pub connections: usize,
    pub connections_per_address: usize,
    /// At once, that haven't shown a key yet. The oldest makes place for a new one.
    pub strangers: usize,
    /// New ones each minute.
    pub connects_per_address: u32,
    pub rings_per_connection: u32,
    pub rings_per_address: u32,
    pub calls_per_connection: usize,
    /// Mbit/s, each way.
    pub call_mbit: u32,
    /// Mbit/s, everything together.
    pub total_mbit: u32,
    pub gigabytes_per_key_and_day: u64,
    pub call_hours: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            connections: 2000,
            connections_per_address: 32,
            strangers: 256,
            connects_per_address: 60,
            rings_per_connection: 12,
            rings_per_address: 30,
            calls_per_connection: 4,
            call_mbit: 20,
            total_mbit: 200,
            gigabytes_per_key_and_day: 100,
            call_hours: 24,
        }
    }
}

/// An address or a range, `10.0.0.0/8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Net(IpAddr, u8);

impl TryFrom<String> for Net {
    type Error = String;
    fn try_from(s: String) -> Result<Net, String> {
        let bad = || "not an address or a range like 10.0.0.0/8".to_string();
        let (ip, bits) = s.split_once('/').map_or((s.as_str(), None), |(ip, b)| (ip, Some(b)));
        let ip: IpAddr = ip.parse().map_err(|_| bad())?;
        let most = if ip.is_ipv4() { 32 } else { 128 };
        let bits = bits.map_or(Ok(most), |b| b.parse().map_err(|_| bad()))?;
        (bits <= most).then_some(Net(ip, bits)).ok_or_else(bad)
    }
}

impl Net {
    pub fn contains(&self, ip: IpAddr) -> bool {
        let same = |a: u128, b: u128, width: u32| (a ^ b).checked_shr(width - u32::from(self.1)).unwrap_or(0) == 0;
        match (self.0, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => same(a.to_bits().into(), b.to_bits().into(), 32),
            (IpAddr::V6(a), IpAddr::V6(b)) => same(a.to_bits(), b.to_bits(), 128),
            _ => false,
        }
    }
}

/// The host as written, including IPv6 brackets. Keep the link rules in sync with
/// the apps (docs/AWAY_PROTOCOL.md §1), including their treatment of numeric names.
struct Endpoint<'a> {
    host: &'a str,
    port: Option<u16>,
    loopback: bool,
}

fn endpoint(place: &str) -> Option<Endpoint<'_>> {
    let (host, port) = match place.rsplit_once(':') {
        Some((host, port)) if !place.ends_with(']') => {
            if port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (host, Some(port.parse::<u16>().ok().filter(|p| *p != 0)?))
        }
        _ => (place, None),
    };
    let loopback = if let Some(v6) = host.strip_prefix('[') {
        v6.strip_suffix(']')?.parse::<Ipv6Addr>().ok()?.is_loopback()
    } else if host.rsplit('.').next()?.bytes().all(|b| b.is_ascii_digit()) {
        host.parse::<Ipv4Addr>().ok()?.is_loopback()
    } else {
        let label = |s: &str| {
            (1..=63).contains(&s.len()) && !s.starts_with('-') && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        };
        if host.len() > 253 || !host.split('.').all(label) {
            return None;
        }
        false
    };
    Some(Endpoint { host, port, loopback })
}

/// Check the argument to `init` before inserting it into TOML, and the URL read back from a config.
pub fn server_url(url: &str) -> Result<&str, &'static str> {
    const BAD: &str = "url must look like https://meet.example.org, with an optional port and no path";
    let url = url.strip_suffix('/').unwrap_or(url);
    let (scheme, place) = url.split_once("://").ok_or(BAD)?;
    let server = endpoint(place).ok_or(BAD)?;
    if scheme.eq_ignore_ascii_case("https") || (scheme.eq_ignore_ascii_case("http") && server.loopback) {
        Ok(url)
    } else {
        Err(BAD)
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut c: Config = toml::from_str(text).map_err(|e| {
            // Never what the file says there, which `Display` would show: these errors go to logs, and the file has keys.
            let line = e.span().map_or(1, |s| 1 + text[..s.start].matches('\n').count());
            let what = e.message();
            format!("line {line}: {}", what.split('"').next().unwrap_or(what).trim_end())
        })?;
        c.url = server_url(&c.url)?.to_string();
        if c.listen.is_empty() {
            return Err("listen is empty".into());
        }
        if c.keys.is_empty() {
            return Err("there are no keys; `glide-meet init` makes one".into());
        }
        for k in &c.keys {
            if !good_key(k) {
                // Without the key itself: this goes to a log.
                return Err("a key isn't one that `glide-meet init` makes: 26 characters, A to Z and 2 to 7".into());
            }
        }
        if c.certificate.is_some() != c.private_key.is_some() {
            return Err("certificate and private_key go together".into());
        }
        let valid_stun = |s: &String| s.len() <= 255 && endpoint(s).is_some_and(|e| e.port.is_some());
        if c.stun.as_ref().is_some_and(|s| s.len() > 4 || !s.iter().all(valid_stun)) {
            return Err("stun takes at most 4 servers, each as host:port".into());
        }
        let l = &c.limits;
        if l.connections == 0 || l.connections_per_address == 0 || l.strangers == 0 || l.call_mbit == 0 || l.total_mbit == 0 || l.call_mbit > 10_000 || l.total_mbit > 100_000 {
            return Err("a limit is 0 or far too large (to switch relaying off, set relay = false)".into());
        }
        Ok(c)
    }

    pub fn stun_servers(&self) -> Vec<String> {
        if let Some(s) = &self.stun {
            return s.clone();
        }
        let Some(port) = self.stun_listen.iter().flatten().next().map(|a| a.port()) else { return Vec::new() };
        let Some(server) = self.url.split_once("://").and_then(|(_, place)| endpoint(place)) else { return Vec::new() };
        vec![format!("{}:{port}", server.host)]
    }

    pub fn links(&self) -> impl Iterator<Item = String> + '_ {
        self.keys.iter().map(|k| format!("{}/#{k}", self.url))
    }

    pub fn is_proxy(&self, ip: IpAddr) -> bool {
        self.trusted_proxies.iter().any(|n| n.contains(ip))
    }
}

fn good_key(k: &str) -> bool {
    let place = |b| ALPHABET.iter().position(|a| *a == b);
    k.len() == 26 && k.bytes().all(|b| place(b).is_some()) && k.bytes().last().and_then(place).is_some_and(|p| p % 4 == 0)
}

/// 128 random bits as 26 characters.
pub fn new_key() -> String {
    let mut b = [0u8; 17];
    getrandom::fill(&mut b[..16]).expect("the system's random numbers");
    (0..26)
        .map(|i| {
            let (at, shift) = (i * 5 / 8, 11 - i * 5 % 8);
            let two = u16::from_be_bytes([b[at], b[at + 1]]);
            char::from(ALPHABET[usize::from(two >> shift) & 31])
        })
        .collect()
}

/// Who does HTTPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Https {
    Own,
    /// A web proxy on the same computer.
    Proxy,
    /// The one in docker/compose.yml.
    Docker,
}

/// A config file for `glide-meet init`.
pub fn template(url: &str, https: Https) -> String {
    let key = new_key();
    let place = match https {
        Https::Own => {
            "listen = [\"[::]:443\"]\n\
             certificate = \"/etc/glide-meet/fullchain.pem\"\n\
             private_key = \"/etc/glide-meet/privkey.pem\"\n"
        }
        Https::Proxy => {
            "# A web proxy on this computer does HTTPS and passes everything on.\n\
             listen = [\"127.0.0.1:8080\"]\n\
             trusted_proxies = [\"127.0.0.1\"]\n"
        }
        Https::Docker => {
            "# The web proxy from docker/compose.yml does HTTPS. It alone has these addresses.\n\
             listen = [\"[::]:8080\"]\n\
             trusted_proxies = [\"172.30.83.2\", \"fd47:6c69:6465:83::2\"]\n"
        }
    };
    format!(
        "# Glide's meeting point. What each line does: README.md.\n\
         url = \"{url}\"\n\
         {place}\n\
         # Whoever has a key may use this server. Remove one and restart to lock its users out.\n\
         keys = [\"{key}\"]\n\n\
         # Tells computers their address on the internet (UDP).\n\
         stun_listen = [\"[::]:3478\"]\n\n\
         # false: only introduce computers, never carry their bytes. Then some can't connect.\n\
         relay = true\n\n\
         [limits]\n\
         call_mbit = 20\n\
         total_mbit = 200\n\
         gigabytes_per_key_and_day = 100\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_works() {
        for https in [Https::Own, Https::Proxy, Https::Docker] {
            let c = Config::parse(&template("https://meet.example.org", https)).unwrap();
            assert_eq!(c.stun_servers(), ["meet.example.org:3478"]);
            let link = c.links().next().unwrap();
            assert!(link.starts_with("https://meet.example.org/#") && link.len() == 26 + 26, "{link}");
            assert_eq!(c.certificate.is_some(), https == Https::Own);
            assert!(!c.is_proxy([172, 17, 0, 1].into()) && !c.is_proxy([172, 30, 83, 1].into()));
        }
        // The addresses in the compose file.
        let c = Config::parse(&template("https://meet.example.org", Https::Docker)).unwrap();
        let compose = include_str!("../docker/compose.yml");
        assert!(compose.contains("ipv4_address: 172.30.83.2") && c.is_proxy([172, 30, 83, 2].into()));
        assert!(compose.contains("ipv6_address: fd47:6c69:6465:83::2") && c.is_proxy("fd47:6c69:6465:83::2".parse().unwrap()));
        assert!(!c.is_proxy("fd47:6c69:6465:83::1".parse().unwrap()));
        assert_ne!(new_key(), new_key());
        assert!((0..100).all(|_| good_key(&new_key())));
    }

    #[test]
    fn servers_in_the_apps_link_vectors() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!("../../docs/away-vectors.json")).unwrap();
        for link in vectors["links"].as_array().unwrap() {
            // The config requires a scheme and stores its keys separately. Only compare
            // examples where the key is valid and the URL decides the result.
            let text = link["text"].as_str().unwrap().trim();
            let Some((url, key)) = text.split_once('#') else { continue };
            if !url.contains("://") || !good_key(key) {
                continue;
            }
            let c = Config::parse(&template(url, Https::Proxy));
            assert_eq!(c.is_ok(), !link["is"].is_null(), "{url}");
        }
    }

    #[test]
    fn urls_and_stun_addresses() {
        for url in ["http://127.0.0.1.example.org", "https://example.org:000001", "https://example.org\t", "https://example.org\"\n"] {
            assert!(server_url(url).is_err(), "{url:?}");
        }
        // Match the link parsers in both viewers. Only a final numeric label
        // requires a complete IPv4 literal.
        assert!(server_url("https://123.meet.example").is_ok());
        assert!(server_url("https://meet.example.123").is_err());
        assert!(server_url("https://meet.example.").is_err());
        assert!(server_url("http://127.0.0.2:8080").is_ok());
        assert!(server_url("http://[::1]:8080").is_ok());
        assert!(server_url("http://[::2]:8080").is_err());
        let text = template("https://[2001:db8::1]:8443/", Https::Proxy);
        let c = Config::parse(&text).unwrap();
        assert_eq!(c.links().next().unwrap(), format!("https://[2001:db8::1]:8443/#{}", c.keys[0]));
        assert_eq!(c.stun_servers(), ["[2001:db8::1]:3478"]);
        let with = |stun: &[&str]| Config::parse(&format!("stun = {stun:?}\n{text}"));
        assert!(with(&[]).unwrap().stun_servers().is_empty());
        let servers = ["stun.example.org:3478", "192.0.2.1:1", "[::1]:65535"];
        assert_eq!(with(&servers).unwrap().stun_servers(), servers);
        for address in [":3478", "host", "host:", "host:0", "host:+1", "host:65536", "host:abc", "::1:3478", "[::1]", "host/path:1"] {
            assert!(with(&[address]).is_err(), "{address}");
        }
        assert!(with(&["a:1", "b:2", "c:3", "d:4", "e:5"]).is_err());
    }

    #[test]
    fn mistakes_are_found() {
        let good = template("https://meet.example.org", Https::Own);
        for (from, to) in [
            ("https://meet.example.org", "meet.example.org"),
            ("https://meet.example.org", "http://meet.example.org"),
            ("https://meet.example.org", "https://meet.example.org/x"),
            ("[\"[::]:443\"]", "[]"),
            ("[\"[::]:443\"]", "[\"meet.example.org:443\"]"),
            ("keys = [\"", "keys = [\"A"),
            ("private_key", "# private_key"),
            ("relay = true", "realy = true"),
            ("call_mbit = 20", "call_mbit = 0"),
        ] {
            assert!(good.contains(from), "{from}");
            assert!(Config::parse(&good.replace(from, to)).is_err(), "{to}");
        }
    }

    /// Errors go to logs.
    #[test]
    fn errors_never_show_a_key() {
        let good = template("https://meet.example.org", Https::Own);
        let key = good.split("keys = [\"").nth(1).unwrap()[..26].to_string();
        for (from, to) in [
            (format!("[\"{key}\"]"), format!("\"{key}\"")),
            (format!("[\"{key}\"]"), format!("[\"{key}\"")),
            (format!("[\"{key}\"]"), format!("[{key}]")),
            (format!("[\"{key}\"]"), format!("[\"{key}x\"]")),
            ("relay = true".into(), format!("relay = \"{key}\"")),
            ("meet.example.org".into(), format!("meet.example.org/#{key}")),
        ] {
            let e = Config::parse(&good.replace(&from, &to)).unwrap_err();
            assert!(!e.contains(&key), "{e}");
        }
        let e = Config::parse(&good.replace("relay = true", "relay = 5")).unwrap_err();
        let line = 1 + good.lines().position(|l| l.starts_with("relay")).unwrap();
        assert!(e.starts_with(&format!("line {line}: invalid type")), "{e}");
    }

    #[test]
    fn ranges() {
        let n = |s: &str| Net::try_from(s.to_string());
        let ip = |s: &str| s.parse().unwrap();
        assert!(n("10.0.0.0/8").unwrap().contains(ip("10.200.1.1")) && !n("10.0.0.0/8").unwrap().contains(ip("11.0.0.1")));
        assert!(n("127.0.0.1").unwrap().contains(ip("127.0.0.1")) && !n("127.0.0.1").unwrap().contains(ip("127.0.0.2")));
        assert!(n("0.0.0.0/0").unwrap().contains(ip("9.9.9.9")) && !n("0.0.0.0/0").unwrap().contains(ip("::1")));
        assert!(n("::/0").unwrap().contains(ip("::1")) && n("fd00::/8").unwrap().contains(ip("fd12::1")));
        assert!(n("10.0.0.0/33").is_err() && n("ten").is_err());
    }
}

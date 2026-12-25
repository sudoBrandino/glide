//! What a new version has to prove after it started (docs/design/UPDATES.md): it is the right one,
//! nothing about this computer changed, and if it could be controlled, somebody can get in.

use crate::handshake::{self as hs, HsError, ViewerHandshake};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::Duration;

/// How a computer stands: before an update, and what the new version answers when it is asked. Read
/// by another version than the one that wrote it, so fields may be missing or new.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Standing {
    pub version: String,
    /// "Allow this computer to be controlled".
    pub allow: bool,
    /// What it listens on for viewers. Empty while it is off or starting.
    pub listening: Vec<String>,
    /// The host key's fingerprint (`handshake::fingerprint`). Empty: not known (yet).
    pub key: String,
    /// Paired computers.
    pub paired: u32,
    /// Starts at sign-in.
    pub signin: bool,
}

/// What is wrong with the new version, or None when all is as before. Asked again and again until
/// the time is up: something may still be starting.
pub fn wrong(before: &Standing, now: &Standing, version: &str) -> Option<String> {
    if now.version != version {
        return Some(format!("Glide {} is running", now.version));
    }
    if now.allow != before.allow {
        return Some("“Allow this computer to be controlled” changed".into());
    }
    if now.signin != before.signin {
        return Some("the sign-in entry changed".into());
    }
    if now.paired < before.paired {
        return Some("paired computers are missing".into());
    }
    if !before.listening.is_empty() {
        if now.listening.is_empty() {
            return Some("it doesn't listen for other computers".into());
        }
        if !before.key.is_empty() && now.key != before.key {
            return Some("this computer's key changed".into());
        }
    }
    None
}

/// An address on this computer for one a host listens on.
fn local(listening: &str) -> Option<SocketAddr> {
    let a: SocketAddr = listening.parse().ok()?;
    Some(match a.ip() {
        IpAddr::V4(i) if i.is_unspecified() => (Ipv4Addr::LOCALHOST, a.port()).into(),
        IpAddr::V6(i) if i.is_unspecified() => (Ipv6Addr::LOCALHOST, a.port()).into(),
        _ => a,
    })
}

/// Connects like a viewer, up to where the host has shown its key (PROTOCOL.md §1.2, message 2), and
/// hangs up. Returns the key's fingerprint; None: it answered, but refuses this address for a
/// moment (§2.5), which only a working host does.
fn knock(addr: SocketAddr, wait: Duration) -> Result<Option<String>, String> {
    let err = |e: std::io::Error| format!("{addr}: {e}");
    let mut s = TcpStream::connect_timeout(&addr, wait).map_err(err)?;
    s.set_read_timeout(Some(wait)).and_then(|_| s.set_write_timeout(Some(wait))).map_err(err)?;
    let mut h = ViewerHandshake::new(crate::identity::Identity::generate().secret(), "", None, None);
    s.write_all(&h.first_flight()).map_err(err)?;
    let mut pre = [0u8; hs::HOST_PREAMBLE_LEN];
    s.read_exact(&mut pre).map_err(err)?;
    let version = match hs::parse_host_preamble(&pre) {
        Ok(v) => v,
        Err(HsError::Status { status: hs::ST_RATE_LIMITED, .. }) => return Ok(None),
        Err(e) => return Err(format!("{addr}: {e}")),
    };
    let mut len = [0u8; 2];
    s.read_exact(&mut len).map_err(err)?;
    let len = usize::from(u16::from_le_bytes(len));
    if len > hs::MAX_HANDSHAKE_MSG {
        return Err(format!("{addr}: not a Glide host"));
    }
    let mut msg = vec![0u8; len];
    s.read_exact(&mut msg).map_err(err)?;
    let (key, _) = h.read_msg2(&msg, version).map_err(|e| format!("{addr}: {e}"))?;
    Ok(Some(hs::fingerprint(&key)))
}

/// Can somebody get in? Tries each address, and wants the host that has `key`.
pub fn reachable(now: &Standing, wait: Duration) -> Result<(), String> {
    let mut last = "no address to try".to_string();
    for a in now.listening.iter().filter_map(|a| local(a)) {
        match knock(a, wait) {
            Ok(k) if k.as_ref().is_none_or(|k| now.key.is_empty() || *k == now.key) => return Ok(()),
            Ok(_) => last = format!("{a}: another host answers there"),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn before() -> Standing {
        Standing { version: "1.0.0".into(), allow: true, listening: vec!["0.0.0.0:7421".into()], key: "aa".into(), paired: 2, signin: true }
    }

    #[test]
    fn everything_as_before() {
        let b = before();
        let now = Standing { version: "1.1.0".into(), ..b.clone() };
        assert_eq!(wrong(&b, &now, "1.1.0"), None);
        assert!(wrong(&b, &b, "1.1.0").unwrap().contains("1.0.0 is running"), "still the old one");
        let cases: [(&str, fn(&mut Standing)); 6] = [
            ("controlled", |s| s.allow = false),
            ("sign-in", |s| s.signin = false),
            ("paired", |s| s.paired = 1),
            ("listen", |s| s.listening.clear()),
            ("key", |s| s.key = "bb".into()),
            ("1.2.0", |s| s.version = "1.2.0".into()),
        ];
        for (word, change) in cases {
            let mut n = now.clone();
            change(&mut n);
            assert!(wrong(&b, &n, "1.1.0").unwrap().contains(word), "{word}");
        }
    }

    #[test]
    fn a_computer_that_only_controls_others() {
        let b = Standing { allow: false, listening: vec![], key: String::new(), paired: 0, ..before() };
        assert_eq!(wrong(&b, &Standing { version: "1.1.0".into(), ..b.clone() }, "1.1.0"), None);
        // It couldn't be reached before: that is no reason to go back.
        let b = Standing { listening: vec![], ..before() };
        assert_eq!(wrong(&b, &Standing { version: "1.1.0".into(), ..b.clone() }, "1.1.0"), None);
    }

    #[test]
    fn another_version_can_be_read() {
        let s: Standing = serde_json::from_str(r#"{"type":"health","version":"2.0.0","allow":true,"later":[1]}"#).unwrap();
        assert_eq!((s.version.as_str(), s.allow, s.paired), ("2.0.0", true, 0));
    }

    #[test]
    fn knocks_at_a_host() {
        use crate::handshake::HostHandshake;
        let id = crate::identity::Identity::generate();
        let print = id.fingerprint();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let host = std::thread::spawn(move || {
            for status in [hs::ST_OK, hs::ST_RATE_LIMITED, hs::ST_PAUSED] {
                let (mut s, _) = l.accept().unwrap();
                let mut pre = [0u8; hs::CLIENT_PREAMBLE_LEN];
                let mut len = [0u8; 2];
                s.read_exact(&mut pre).unwrap();
                s.read_exact(&mut len).unwrap();
                let mut m1 = vec![0u8; u16::from_le_bytes(len).into()];
                s.read_exact(&mut m1).unwrap();
                if status == hs::ST_OK {
                    let mut h = HostHandshake::read_first(id.secret(), &pre, &m1, None, None).unwrap();
                    s.write_all(&h.write_msg2(0).unwrap()).unwrap();
                } else {
                    s.write_all(&hs::host_preamble(hs::VERSION, status)).unwrap();
                }
            }
        });
        let now = |key: &str| Standing { listening: vec![format!("0.0.0.0:{}", addr.port())], key: key.into(), ..before() };
        let wait = Duration::from_secs(5);
        reachable(&now(&print), wait).unwrap();
        reachable(&now(&print), wait).unwrap(); // refuses us for a moment: it works
        assert!(reachable(&now(&print), wait).is_err(), "paused");
        host.join().unwrap();
        assert!(reachable(&now(&print), Duration::from_millis(300)).is_err(), "nobody there");
        assert!(reachable(&Standing::default(), wait).is_err());
    }
}

//! Reverse connect in the Glide app (docs/design/ONE_APP.md "Reverse connect"): a Mac host that
//! dials this PC (`host.json` `connect`) reaches it on the viewer's port (7420) while the app runs,
//! with its window open or only its tray icon, not only while a session window is open.
//!
//! The app listens while some paired saved computer uses reverse connect and no session window for
//! such a computer is open or starting (that window listens itself, in both mode). It admits the
//! peer as a listening session window would (`peers::admit`: `allowed_peers`, back-off), picks the
//! computer (`pick`), and hands the accepted socket to a new `Glide.exe --session ID --incoming`
//! process (`win::reverse`). That process runs the handshake against the computer's pinned key
//! before it opens a window: a port scan or a Mac with another key opens nothing, and only a paired
//! Mac can start a session this way (pairing still starts from Connect, or the Mac's side while a
//! session window waits for it).
//!
//! Platform independent so the rules are unit-tested off Windows.

use crate::config::Config;
use crate::connections::SavedConnection;
use std::net::IpAddr;

/// Hidden session flag: the accepted socket comes on stdin (`encode_socket`), from the app.
pub const INCOMING_FLAG: &str = "--incoming";

/// What an `--incoming` session writes on stdout once it holds its own descriptor of the socket
/// (the app keeps its own open until then).
pub const SOCKET_TAKEN: &str = "glide-socket-taken";

/// `--incoming` session exit codes the app acts on (the peer's back-off, `peers::Outcome`).
/// The Mac dialing in failed the handshake in a way that counts against its address.
pub const EXIT_REFUSED: u8 = 3;
/// It failed for a reason that says nothing bad about the peer (`peers::Outcome::Neutral`), or
/// the session couldn't take the socket.
pub const EXIT_NEUTRAL: u8 = 4;

/// The saved computer uses reverse connect: the Mac may dial this PC (reverse connect on, or no
/// address, i.e. it only waits for the Mac). Same rule as `connections::uses_reverse_connect`.
pub fn uses_reverse(s: &SavedConnection) -> bool {
    s.is_supported() && (s.accept_incoming || s.address.trim().is_empty())
}

/// A saved computer whose Mac the app accepts when it dials in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub id: String,
    pub name: String,
    /// The Mac's address (empty: the computer only waits for the Mac).
    pub address: String,
}

/// The computers the app answers for: reverse connect, and paired (a pinned key, which the
/// session checks). An unpaired one pairs from its session window, as before.
pub fn callers(c: &Config) -> Vec<Caller> {
    c.connections
        .iter()
        .filter(|s| uses_reverse(s) && s.pairing(c).is_some())
        .map(|s| Caller { id: s.id.clone(), name: s.name.clone(), address: s.address.trim().to_string() })
        .collect()
}

/// The port the app listens on now, if any. `lan_allowed`: the organization allows LAN
/// connections. `open`: ids of the session windows open or starting. While one of them is a
/// reverse-connect computer, that window listens itself (both mode), so the app stays off the port.
pub fn listen_port(c: &Config, lan_allowed: bool, open: &[String]) -> Option<u16> {
    if !lan_allowed || callers(c).is_empty() {
        return None;
    }
    let listening_window = c.connections.iter().any(|s| uses_reverse(s) && open.contains(&s.id));
    (!listening_window).then_some(c.listen_port)
}

/// Which computer a Mac dialing in from `peer` is: the only caller; else the one whose address
/// resolves to `peer` (`resolve`: the address's host part to IPs); else the active computer, else
/// the first. The handshake checks that computer's key either way.
pub fn pick<'a>(callers: &'a [Caller], active: Option<&str>, peer: IpAddr, resolve: impl Fn(&str) -> Vec<IpAddr>) -> Option<&'a Caller> {
    if callers.len() <= 1 {
        return callers.first();
    }
    let peer = crate::peers::canonical(peer);
    callers
        .iter()
        .filter(|c| !c.address.is_empty())
        .find(|c| resolve(&host_part(&c.address)).into_iter().any(|ip| crate::peers::canonical(ip) == peer))
        .or_else(|| callers.iter().find(|c| active == Some(c.id.as_str())))
        .or_else(|| callers.first())
}

/// "mac.local:7420" → "mac.local", "[fe80::1]:7420" → "fe80::1", "192.168.1.20" unchanged.
pub fn host_part(address: &str) -> String {
    let a = crate::net::parse_addr(address.trim());
    match a.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => h.trim_start_matches('[').trim_end_matches(']').to_string(),
        _ => a,
    }
}

/// The duplicated socket's description (`WSAPROTOCOL_INFOW`, from `WSADuplicateSocketW`) as one
/// line for the session's stdin.
pub fn encode_socket(info: &[u8]) -> String {
    format!("glide-socket {}\n", crate::util::hex(info))
}

/// The bytes `encode_socket` wrote, if `line` is one of its lines of exactly `len` bytes.
pub fn decode_socket(line: &str, len: usize) -> Option<Vec<u8>> {
    let h = line.trim().strip_prefix("glide-socket ")?;
    if h.len() != len * 2 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(crate::util::unhex(h))
}

/// The exit code an `--incoming` session ends with when its handshake fails
/// (`peers::classify`).
pub fn exit_code(outcome: crate::peers::Outcome) -> u8 {
    match outcome {
        crate::peers::Outcome::Failure => EXIT_REFUSED,
        crate::peers::Outcome::Neutral => EXIT_NEUTRAL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PinnedHost;
    use crate::connections::{add, Draft};

    const KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

    fn pin(c: &mut Config, id: &str) {
        let k = c.connections.iter().find(|s| s.id == id).unwrap().pin_key(c.listen_port);
        c.pinned_hosts.insert(k, PinnedHost { key: KEY.into(), name: "Mac".into(), paired: String::new() });
    }

    fn computer(c: &mut Config, name: &str, addr: &str, reverse: bool) -> String {
        add(c, &Draft { name: name.into(), address: addr.into(), accept_incoming: reverse, ..Draft::new_default() }).unwrap()
    }

    #[test]
    fn answers_only_for_paired_reverse_connect_computers() {
        let mut c = Config::default();
        assert!(callers(&c).is_empty());
        let studio = computer(&mut c, "Studio", "192.168.1.20", true);
        assert!(callers(&c).is_empty(), "not paired: it pairs from its window");
        pin(&mut c, &studio);
        let laptop = computer(&mut c, "Laptop", "192.168.1.30", false);
        pin(&mut c, &laptop);
        let waits = computer(&mut c, "", "", false);
        pin(&mut c, &waits);
        let ids: Vec<String> = callers(&c).into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![studio.clone(), waits.clone()], "dial-only computers aren't callers; one with no address is");
        c.connections.iter_mut().find(|s| s.id == studio).unwrap().platform = "linux".into();
        assert_eq!(callers(&c).len(), 1, "unsupported platforms are ignored");
    }

    #[test]
    fn listens_unless_a_reverse_connect_window_is_open() {
        let mut c = Config::default();
        assert_eq!(listen_port(&c, true, &[]), None, "nothing to answer for");
        let studio = computer(&mut c, "Studio", "192.168.1.20", true);
        pin(&mut c, &studio);
        let laptop = computer(&mut c, "Laptop", "192.168.1.30", false);
        let unpaired = computer(&mut c, "Spare", "192.168.1.40", true);
        assert_eq!(listen_port(&c, true, &[]), Some(7420));
        assert_eq!(listen_port(&c, false, &[]), None, "LAN connections off");
        assert_eq!(listen_port(&c, true, &[laptop.clone(), "org".into()]), Some(7420), "a dial-only window doesn't listen");
        assert_eq!(listen_port(&c, true, &[studio]), None, "its window listens itself");
        assert_eq!(listen_port(&c, true, &[unpaired]), None, "so does an unpaired reverse-connect window");
        c.listen_port = 7500;
        assert_eq!(listen_port(&c, true, &[laptop]), Some(7500));
    }

    #[test]
    fn picks_the_computer_by_address() {
        let caller = |id: &str, a: &str| Caller { id: id.into(), name: id.into(), address: a.into() };
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let resolve = |h: &str| match h {
            "studio.local" => vec![ip("192.168.1.20")],
            h => h.parse().into_iter().collect(),
        };
        assert_eq!(pick(&[], None, ip("192.168.1.20"), resolve), None);
        let one = [caller("c1", "10.0.0.9")];
        assert_eq!(pick(&one, None, ip("192.168.1.20"), resolve).unwrap().id, "c1", "the only one, whatever its address");
        let several = [caller("c1", "10.0.0.9:7420"), caller("c2", ""), caller("c3", "studio.local:7420")];
        assert_eq!(pick(&several, None, ip("192.168.1.20"), resolve).unwrap().id, "c3");
        assert_eq!(pick(&several, None, ip("::ffff:192.168.1.20"), resolve).unwrap().id, "c3", "IPv4-mapped");
        assert_eq!(pick(&several, None, ip("10.0.0.9"), resolve).unwrap().id, "c1");
        assert_eq!(pick(&several, Some("c2"), ip("192.168.1.99"), resolve).unwrap().id, "c2", "no match: the active one");
        assert_eq!(pick(&several, Some("c9"), ip("192.168.1.99"), resolve).unwrap().id, "c1", "else the first");
    }

    #[test]
    fn host_parts() {
        assert_eq!(host_part("studio.local:7420"), "studio.local");
        assert_eq!(host_part("192.168.1.20"), "192.168.1.20");
        assert_eq!(host_part("[fe80::1]:7420"), "fe80::1");
    }

    #[test]
    fn socket_lines_round_trip() {
        let info: Vec<u8> = (0..=255u8).cycle().take(628).collect();
        let line = encode_socket(&info);
        assert!(line.ends_with('\n') && !line.trim_end().contains('\n'));
        assert_eq!(decode_socket(&line, info.len()).as_deref(), Some(&info[..]));
        assert_eq!(decode_socket(&line, info.len() - 1), None, "wrong size");
        assert_eq!(decode_socket("glide-socket zz", 1), None);
        assert_eq!(decode_socket("", 0), None);
        assert_eq!(decode_socket(&format!("other {}", crate::util::hex(&info)), info.len()), None);
    }

    #[test]
    fn exit_codes() {
        assert_eq!(exit_code(crate::peers::Outcome::Failure), EXIT_REFUSED);
        assert_eq!(exit_code(crate::peers::Outcome::Neutral), EXIT_NEUTRAL);
        assert_ne!(EXIT_REFUSED, 1, "1 is any other error");
    }
}

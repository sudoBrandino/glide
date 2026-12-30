//! A saved computer is found again when the router gave it a new address (docs/WINDOWS_HOST.md,
//! "When a computer's address changes"). Mirrors GlideCore `FindAgain`.
//!
//! After a session, the names that computer has on the local network are kept with its pin: its own
//! name as `NAME.local`, and what the network's DNS calls its address. When the saved address doesn't
//! answer, or another computer has it now, those names are tried. Only the pinned key says that it is
//! the same computer: without a pin nothing is tried, so a new key is never paired with this way.
//! Nothing is announced and no addresses are scanned.

use crate::handshake::fingerprint;
use crate::net::{tcp_connect, ConnectError};
use crate::tailscale::format_host_port;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

/// Time each name gets to be looked up and to answer.
pub const NAME_TIMEOUT: Duration = Duration::from_secs(3);

/// Can the address of `target` (`HOST:PORT`) be handed to another computer? A private address, as a
/// home or office router gives out. Not Tailscale's (they stay), and not a name: that is looked up
/// again each time anyway.
pub fn applies(target: &str) -> bool {
    ip_of(target).is_some_and(can_change)
}

/// An mDNS name (`studio.local`) that only resolves on the local subnet, not across VLANs or an L3 VPN.
pub fn is_local_name(target: &str) -> bool {
    let parsed = crate::net::parse_addr(target);
    let host = parsed.rsplit_once(':').map_or(parsed.as_str(), |(h, _)| h);
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    host.len() > ".local".len() && !host.bytes().any(|b| b.is_ascii_whitespace()) && host.ends_with(".local")
}

/// Strips `.local` from a single-label mDNS name (`studio.local` → `studio`) so the system resolver
/// can try VPN or LAN DNS search domains when mDNS doesn't reach the host.
pub fn bare_local_name(target: &str) -> Option<String> {
    let parsed = crate::net::parse_addr(target);
    let host = parsed.rsplit_once(':').map_or(parsed.as_str(), |(h, _)| h);
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let label = host.strip_suffix(".local")?;
    let valid = !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && label.bytes().any(|b| b.is_ascii_alphabetic());
    valid.then(|| label.to_string())
}

/// Ordered fallback `HOST:PORT` candidates for a paired `.local` target when mDNS doesn't reach it
/// (such as across VLANs or over an L3 VPN): unicast DNS names, last private peer IP (`found_at`),
/// up to four usable private LAN card IPs (`wake_ips`), other `.local` names, then `others`.
pub fn local_fallbacks(target: &str, names: &[String], found_at: Option<&str>, wake_ips: &[IpAddr], others: &[String]) -> Vec<String> {
    if !is_local_name(target) {
        return Vec::new();
    }
    let parsed = crate::net::parse_addr(target);
    let Some((raw_host, port_str)) = parsed.rsplit_once(':') else { return Vec::new() };
    let Ok(port) = port_str.parse::<u16>() else { return Vec::new() };
    let saved_host = raw_host.trim().trim_end_matches('.').to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut push = |addr: String| {
        let p = crate::net::parse_addr(&addr);
        let Some((host, service)) = p.rsplit_once(':') else { return false };
        let host = host.trim().trim_end_matches('.');
        if (host.eq_ignore_ascii_case(&saved_host) && service == port_str) || out.iter().any(|o| o.eq_ignore_ascii_case(&p)) {
            return false;
        }
        out.push(p);
        true
    };
    for n in names.iter().filter(|n| !is_local_name(n)) {
        push(format_host_port(n, port));
    }
    if let Some(at) = found_at.filter(|at| applies(at)) {
        if let Some(ip) = ip_of(at) {
            push(format_host_port(&ip.to_string(), port));
        }
    }
    // A card often repeats the last peer IP. Count only additional routes against the limit.
    let mut cards = 0;
    for ip in wake_ips.iter().copied().map(crate::peers::canonical) {
        if can_change(ip) && push(format_host_port(&ip.to_string(), port)) {
            cards += 1;
            if cards == 4 {
                break;
            }
        }
    }
    if let Some(bare) = bare_local_name(target) {
        push(format_host_port(&bare, port));
    }
    for n in names.iter().filter(|n| is_local_name(n)) {
        push(format_host_port(n, port));
    }
    for o in others {
        push(o.clone());
    }
    out
}

pub fn ip_of(target: &str) -> Option<IpAddr> {
    crate::net::parse_addr(target).parse::<SocketAddr>().ok().map(|a| crate::peers::canonical(a.ip()))
}

fn can_change(ip: IpAddr) -> bool {
    if crate::tailscale::is_tailscale_peer_ip(ip) {
        return false;
    }
    match ip {
        // For the tests with real connections: two addresses that every Linux and Windows PC has.
        IpAddr::V4(v4) if cfg!(test) && v4.octets()[..2] == [127, 77] => true,
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.octets()[0] & 0xFE == 0xFC,
    }
}

/// "Dino's MacBook Pro" → "dinos-macbook-pro.local": how macOS makes the network name out of the
/// computer's name; a Windows or Linux computer's name is one already. None when it can't be told
/// (other alphabets).
pub fn local_name(host_name: &str) -> Option<String> {
    let mut out = String::new();
    for c in host_name.trim().chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' => out.push(c.to_ascii_lowercase()),
            '\'' | '\u{2019}' | '\u{2018}' | '"' | '(' | ')' | ',' => {}
            ' ' | '-' | '_' | '.' | '\u{a0}' => {
                if !out.is_empty() && !out.ends_with('-') {
                    out.push('-');
                }
            }
            _ => return None,
        }
    }
    let label = out.trim_end_matches('-');
    (!label.is_empty() && label.len() <= 63 && label.chars().any(|c| c.is_ascii_alphabetic())).then(|| format!("{label}.local"))
}

/// A name the network's DNS gave for an address, if it is a full host name.
pub fn dns_name(raw: &str) -> Option<String> {
    let n = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    let label = |l: &str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let good = n.len() <= 253 && n.contains('.') && n.split('.').all(label);
    // Not an address, nor the name for looking one up.
    let last = n.rsplit('.').next().unwrap_or_default();
    (good && last != "arpa" && last.bytes().any(|b| b.is_ascii_alphabetic())).then_some(n)
}

/// The names to keep, best first: DNS works across subnets, `.local` only in one.
pub fn names(host_name: &str, dns: Option<&str>) -> Vec<String> {
    let mut v: Vec<String> = dns.and_then(dns_name).into_iter().collect();
    if let Some(l) = local_name(host_name).filter(|l| !v.contains(l)) {
        v.push(l);
    }
    v
}

/// Is this failure of the saved address a reason to look elsewhere? Nothing answered there, or another
/// computer did.
pub fn worth_looking(e: &ConnectError) -> bool {
    matches!(e, ConnectError::Resolve(_) | ConnectError::Io(_) | ConnectError::HostKeyChanged { .. })
}

/// Tries `names` with the port of `target`, then the `others` that the computer is paired under. Some: the computer with the pinned key answered (or its
/// verdict, `ConnectError::is_final`). None: not found; the caller reports what the saved address said.
pub fn try_names<T>(target: &str, names: &[String], others: &[String], pinned: Option<[u8; 32]>, timeout: Duration, attempt: &mut impl FnMut(TcpStream) -> Result<T, ConnectError>) -> Option<Result<T, ConnectError>> {
    let pinned = pinned?;
    let port = crate::net::parse_addr(target).parse::<SocketAddr>().ok().filter(|_| applies(target)).map(|a| a.port());
    let names = port.into_iter().flat_map(|port| names.iter().map(move |n| format_host_port(n, port)));
    for name in names.chain(others.iter().cloned()) {
        let Ok(stream) = tcp_connect(&name, timeout) else { continue };
        match attempt(stream) {
            Ok(v) => {
                crate::viewer_log!("{target} didn't answer; found the computer with the pinned key {} as {name}", fingerprint(&pinned));
                return Some(Ok(v));
            }
            Err(e) if e.is_final() => return Some(Err(e)),
            Err(e) => crate::viewer_log!("{name} isn't the computer saved as {target}, or didn't let us in ({e})"),
        }
    }
    None
}

/// The address to try first next time (for private IPs), or as a VPN fallback (for `.local` names):
/// where the computer was found, or None when it still has the saved IP. `peer`: where this session
/// is connected to; `before`: what was kept until now.
pub fn found_at(target: &str, peer: Option<SocketAddr>, before: Option<&str>) -> Option<String> {
    let peer = peer.map(|p| SocketAddr::new(crate::peers::canonical(p.ip()), p.port()));
    match peer {
        // Through Tailscale: says nothing about the local network.
        Some(p) if can_change(p.ip()) && (applies(target) || is_local_name(target)) => (ip_of(target) != Some(p.ip())).then(|| p.to_string()),
        _ => before.map(str::to_string),
    }
}

/// What the network's DNS calls `ip`. Blocks for as long as the system's lookup takes.
pub fn reverse_lookup(ip: IpAddr) -> Option<String> {
    let addr = socket2::SockAddr::from(SocketAddr::new(ip, 0));
    let mut host = [0u8; 1025];
    if !sys::name_info(&addr, &mut host) {
        return None;
    }
    let end = host.iter().position(|b| *b == 0)?;
    dns_name(std::str::from_utf8(&host[..end]).ok()?)
}

#[cfg(unix)]
mod sys {
    pub fn name_info(addr: &socket2::SockAddr, host: &mut [u8]) -> bool {
        // SAFETY: `addr` is a valid socket address of `addr.len()` bytes, and the buffer's length is passed.
        unsafe { libc::getnameinfo(addr.as_ptr().cast(), addr.len() as _, host.as_mut_ptr().cast(), host.len() as _, std::ptr::null_mut(), 0, libc::NI_NAMEREQD) == 0 }
    }
}

#[cfg(windows)]
mod sys {
    use windows::Win32::Networking::WinSock::{getnameinfo, socklen_t, NI_NAMEREQD, SOCKADDR};
    pub fn name_info(addr: &socket2::SockAddr, host: &mut [u8]) -> bool {
        // SAFETY: `addr` is a valid socket address of `addr.len()` bytes, and the buffer's length is passed.
        unsafe { getnameinfo(addr.as_ptr().cast::<SOCKADDR>(), socklen_t(addr.len()), Some(host), None, NI_NAMEREQD as i32) == 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn only_addresses_a_router_gives_out() {
        for a in ["192.168.1.20", "10.0.0.4:7421", "172.16.3.1:7420", "169.254.7.7", "[fd12:3456::1]:7420"] {
            assert!(applies(a), "{a}");
        }
        for a in ["100.100.1.2:7420", "[fd7a:115c:a1e0::1]:7420", "8.8.8.8", "127.0.0.1", "studio.local", "mac.example.com:7420", "listen:7420", ""] {
            assert!(!applies(a), "{a}");
        }
    }

    #[test]
    fn a_computers_name_becomes_its_network_name() {
        assert_eq!(local_name("Dino's MacBook Pro").as_deref(), Some("dinos-macbook-pro.local"));
        assert_eq!(local_name("Dino\u{2019}s Mac (2)").as_deref(), Some("dinos-mac-2.local"));
        assert_eq!(local_name("DESKTOP-7AB12").as_deref(), Some("desktop-7ab12.local"));
        for bad in ["", "  ", "---", "12345", "Jürgens Mac", "スタジオ", "a/b", &"x".repeat(64)] {
            assert_eq!(local_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_full_host_names_are_kept_from_dns() {
        assert_eq!(dns_name("Studio.Lan.").as_deref(), Some("studio.lan"));
        for bad in ["studio", "", ".", "192.168.1.20", "4.3.2.1.in-addr.arpa", "a b.lan", "-x.lan", "x\u{1b}.lan", "x..lan"] {
            assert_eq!(dns_name(bad), None, "{bad}");
        }
        assert_eq!(names("Studio", Some("studio.lan.")), ["studio.lan", "studio.local"]);
        assert_eq!(names("Studio", Some("studio.local")), ["studio.local"]);
        assert_eq!(names("スタジオ", None), Vec::<String>::new());
    }

    #[test]
    fn the_new_address_is_kept_until_the_saved_one_works_again() {
        let peer = |s: &str| Some(s.parse().unwrap());
        assert_eq!(found_at("192.168.1.20:7420", peer("192.168.1.35:7420"), None).as_deref(), Some("192.168.1.35:7420"));
        assert_eq!(found_at("192.168.1.20:7420", peer("[::ffff:192.168.1.20]:7420"), Some("192.168.1.35:7420")), None);
        // Tailscale, or unknown: as it was.
        assert_eq!(found_at("192.168.1.20:7420", peer("100.100.1.2:7420"), Some("192.168.1.35:7420")).as_deref(), Some("192.168.1.35:7420"));
        assert_eq!(found_at("192.168.1.20:7420", None, None), None);
        assert_eq!(found_at("studio.lan:7420", peer("192.168.1.35:7420"), None), None);
        // A `.local` mDNS name keeps its last private peer IP as a VPN fallback, never Tailscale/public.
        assert_eq!(found_at("studio.local:7420", peer("10.0.1.4:7420"), None).as_deref(), Some("10.0.1.4:7420"));
        assert_eq!(found_at("studio.local:7420", peer("100.100.1.2:7420"), Some("10.0.1.4:7420")).as_deref(), Some("10.0.1.4:7420"));
    }

    #[test]
    fn local_fallbacks_count_distinct_routes_and_keep_other_paired_ports() {
        let wake = [4, 4, 5, 5, 6, 7, 8, 9].map(|n| IpAddr::from([10, 0, 1, n]));
        let others = ["STUDIO.local.:7422".into(), "studio.local:7421".into()];
        assert_eq!(
            local_fallbacks("studio.local:7422", &[], Some("10.0.1.4:7420"), &wake, &others),
            ["10.0.1.4:7422", "10.0.1.5:7422", "10.0.1.6:7422", "10.0.1.7:7422", "10.0.1.8:7422", "studio:7422", "studio.local:7421"]
        );
    }

    #[test]
    fn local_mdns_names_fall_back_to_dns_last_ip_and_wake_cards() {
        for ok in ["studio.local", "Studio-Mac.LOCAL.:7420", "a.local:7421"] {
            assert!(is_local_name(ok), "{ok}");
        }
        for no in [".local", "local", "studio.lan:7420", "10.0.1.4:7420", "[fd12::1]:7420", "a b.local:7420", ""] {
            assert!(!is_local_name(no), "{no}");
        }
        let wake = vec![
            "10.0.1.4".parse().unwrap(),
            "10.0.1.5".parse().unwrap(),
            "100.100.1.2".parse().unwrap(), // Tailscale: ignored
            "8.8.8.8".parse().unwrap(),     // public: ignored
        ];
        let names = vec!["studio.example.lan".into(), "studio.local".into(), "renamed.local".into()];
        let others = vec!["10.8.0.2:7420".into()];
        assert_eq!(
            local_fallbacks("studio.local:7420", &names, Some("10.0.1.4:7420"), &wake, &others),
            ["studio.example.lan:7420", "10.0.1.4:7420", "10.0.1.5:7420", "studio:7420", "renamed.local:7420", "10.8.0.2:7420"]
        );
        // Existing `.local` pairing with only wake cards (no found_at or DNS yet) gets the LAN IP and bare hostname.
        assert_eq!(local_fallbacks("studio.local:7420", &[], None, &["10.0.1.4".parse().unwrap()], &[]), ["10.0.1.4:7420", "studio:7420"]);
        // Bare hostname extraction rejects multi-label, invalid, or numeric-only labels.
        assert_eq!(bare_local_name("Studio-Mac.LOCAL.:7420").as_deref(), Some("studio-mac"));
        for bad in ["sub.studio.local:7420", "12345.local:7420", "-bad.local:7420", ".local:7420", "studio.lan:7420"] {
            assert_eq!(bare_local_name(bad), None, "{bad}");
        }
        // Unicast DNS names aren't treated as `.local`.
        assert!(local_fallbacks("studio.example.lan:7420", &names, Some("10.0.1.4:7420"), &wake, &others).is_empty());
    }

    /// The pinned key decides; without a pin, or for an address that can't change, nothing is dialed.
    #[test]
    fn names_are_tried_only_for_a_pinned_computer() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = format!("192.168.1.20:{}", l.local_addr().unwrap().port());
        let here = vec!["localhost".to_string()];
        let mut dialed = 0;
        let mut ok = |_s: TcpStream| -> Result<u8, ConnectError> {
            dialed += 1;
            Ok(7)
        };
        assert!(try_names(&target, &here, &[], None, NAME_TIMEOUT, &mut ok).is_none());
        assert!(try_names(&target.replace("192.168.1.20", "8.8.8.8"), &here, &[], Some([1; 32]), NAME_TIMEOUT, &mut ok).is_none());
        assert!(matches!(try_names(&target, &here, &[], Some([1; 32]), NAME_TIMEOUT, &mut ok), Some(Ok(7))));
        assert_eq!(dialed, 1);
        // An address that it is paired under as well, also where names don't help.
        let also = vec![l.local_addr().unwrap().to_string()];
        let mut ok = |_s: TcpStream| -> Result<u8, ConnectError> { Ok(8) };
        assert!(matches!(try_names("studio.example.com:7420", &[], &also, Some([1; 32]), NAME_TIMEOUT, &mut ok), Some(Ok(8))));
        // Another computer under that name: not found, and no "key changed" for the user.
        let mut other = |_s: TcpStream| -> Result<u8, ConnectError> { Err(ConnectError::HostKeyChanged { pinned: [1; 32], presented: [2; 32] }) };
        assert!(try_names(&target, &here, &[], Some([1; 32]), NAME_TIMEOUT, &mut other).is_none());
        // The computer itself said no: that is the answer.
        let mut no = |_s: TcpStream| -> Result<u8, ConnectError> { Err(ConnectError::Rejected(1)) };
        assert!(matches!(try_names(&target, &here, &[], Some([1; 32]), NAME_TIMEOUT, &mut no), Some(Err(ConnectError::Rejected(1)))));
    }

    #[test]
    fn looks_elsewhere_only_when_it_may_help() {
        assert!(worth_looking(&ConnectError::Resolve("x".into())));
        assert!(worth_looking(&ConnectError::Io(std::io::ErrorKind::TimedOut.into())));
        assert!(worth_looking(&ConnectError::HostKeyChanged { pinned: [1; 32], presented: [2; 32] }));
        assert!(!worth_looking(&ConnectError::Rejected(1)));
        assert!(!worth_looking(&ConnectError::PairingCancelled));
        assert!(!worth_looking(&ConnectError::Refused { status: 2, version: 2 }));
    }
}

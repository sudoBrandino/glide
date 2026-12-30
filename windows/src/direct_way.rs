//! The direct way to a paired computer in the same local network, whatever address was saved and also with a VPN on
//! (docs/WINDOWS_HOST.md, "The direct way comes first"). Mirrors GlideCore `DirectWay`.
//!
//! The computer said itself which addresses its network cards have (PROTOCOL.md §12.1). One of them is tried only if
//! it lies in a network that this computer is in right now. The same address can belong to somebody else's computer
//! in another network: that one sees a connection that ends before this computer says who it is.

use crate::config::Config;
use crate::net::{ConnectError, Turn};
use crate::power::{Card, Network};
use socket2::{Domain, Socket, Type};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// What the direct way gets before the usual one is tried as well. In a local network it takes a few milliseconds.
const HEAD_START: Duration = Duration::from_millis(300);
/// The first ones a moment earlier: a cable before Wi-Fi.
const STAGGER: Duration = Duration::from_millis(20);
/// How long one may take to connect.
const LIMIT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Way {
    pub to: SocketAddr,
    /// This computer's own address in that network. Using it leads around a VPN.
    pub from: Ipv4Addr,
}

/// The direct ways to the computer pinned for `target`. `usual`: what is dialed otherwise, the saved address last, with
/// the port it answers on. Empty: the first of them is the direct way already, or none is known.
pub fn ways(c: &Config, target: &str, fallback: Option<&str>, usual: &[String], networks: &[Network]) -> Vec<Way> {
    let Some((place, pin)) = c.pin_entry(target, fallback) else { return Vec::new() };
    let address = |a: &str| crate::net::parse_addr(a).parse::<SocketAddr>().ok();
    let near = |a: SocketAddr| {
        let IpAddr::V4(ip) = crate::peers::canonical(a.ip()) else { return None };
        let n = networks.iter().find(|n| !n.tunnel && n.shared() && n.contains(ip))?;
        (!networks.iter().any(|n| n.ip == ip)).then_some(Way { to: SocketAddr::new(ip.into(), a.port()), from: n.ip })
    };
    // Without a VPN, the system takes the direct way to an address in the local network by itself.
    if usual.first().and_then(|a| address(a)).and_then(near).is_some() && !networks.iter().any(|n| n.tunnel) {
        return Vec::new();
    }
    let Some(saved) = usual.last() else { return Vec::new() };
    let Some(port) = crate::net::parse_addr(saved).rsplit(':').next().and_then(|p| p.parse::<u16>().ok()) else { return Vec::new() };
    let cards = c.wake.get(target).or_else(|| c.wake.get(place)).into_iter().flatten().filter_map(Card::from_json).filter(Card::usable);
    let others = c.other_addresses(target, fallback);
    let known = [Some(saved.as_str()), pin.found_at.as_deref()].into_iter().flatten().chain(others.iter().map(String::as_str)).filter_map(address);
    let mut out: Vec<Way> = Vec::new();
    for w in cards.map(|card| SocketAddr::new(card.ip.into(), port)).chain(known).filter_map(near) {
        if !out.iter().any(|o| o.to == w.to) {
            out.push(w);
        }
    }
    out.truncate(4);
    out
}

/// Makes what `socket` sends leave through the interface that has this address.
pub fn leave_from(socket: &Socket, from: Ipv4Addr) -> io::Result<()> {
    // On Windows, the address decides about the interface. On Linux, a route of the VPN could still win.
    #[cfg(target_os = "linux")]
    if let Some(i) = crate::power::interfaces().into_iter().find(|i| i.ip == from) {
        use std::os::fd::AsRawFd;
        // SAFETY: the name's bytes live for the call, and their count is passed. An error changes nothing.
        unsafe { libc::setsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_BINDTODEVICE, i.name.as_ptr().cast(), i.name.len() as _) };
    }
    socket.bind(&SocketAddr::from((from, 0)).into())
}

pub fn connect(w: Way) -> Result<TcpStream, ConnectError> {
    let go = || {
        let s = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        leave_from(&s, w.from)?;
        s.connect_timeout(&w.to.into(), LIMIT)?;
        Ok(s.into())
    };
    go().map_err(ConnectError::Io)
}

/// Runs `direct` for every way, and `usual` too when that takes a moment or has failed. The first to connect wins:
/// `turn` lets only one of them say who this computer is. Each runs on its own thread, which ends by itself.
pub fn race<T: Send + 'static>(
    ways: Vec<Way>,
    turn: &Arc<Turn>,
    direct: impl Fn(Way) -> Result<T, ConnectError> + Send + Sync + 'static,
    usual: impl FnOnce() -> Result<T, ConnectError> + Send + 'static,
) -> Result<T, ConnectError> {
    if ways.is_empty() {
        return usual();
    }
    let (tx, rx) = mpsc::channel::<(bool, Result<T, ConnectError>)>();
    let direct = Arc::new(direct);
    let mut open = 0;
    for (i, w) in ways.into_iter().enumerate() {
        let (tx, turn, direct) = (tx.clone(), turn.clone(), direct.clone());
        let run = move || {
            std::thread::sleep(STAGGER * i as u32);
            let r = if turn.is_over() { Err(Turn::too_late()) } else { direct(w) };
            if let (Err(e), false) = (&r, turn.is_over()) {
                crate::viewer_log!("direct connection {} failed ({})", i + 1, e.log_reason());
            }
            let _ = tx.send((true, r));
        };
        open += usize::from(std::thread::Builder::new().name("glide-dial-direct".into()).spawn(run).is_ok());
    }
    let began = Instant::now();
    let (mut usual, mut failed) = (Some(usual), None);
    loop {
        let left = HEAD_START.saturating_sub(began.elapsed());
        if open == 0 {
            match (usual.take(), failed.take()) {
                (Some(f), _) => return f(),
                (None, Some(e)) => return Err(e),
                _ => {}
            }
        } else if left.is_zero() {
            if let Some(f) = usual.take() {
                let tx = tx.clone();
                std::thread::Builder::new().name("glide-dial-usual".into()).spawn(move || drop(tx.send((false, f())))).map_err(ConnectError::Io)?;
            }
        }
        let wait = if usual.is_some() { left } else { Duration::from_secs(1) };
        match rx.recv_timeout(wait) {
            Ok((_, Ok(v))) => return Ok(v),
            Ok((_, Err(e))) if e.is_final() => {
                turn.give_up();
                return Err(e);
            }
            Ok((true, Err(_))) => open -= 1,
            Ok((false, Err(e))) => failed = Some(e),
            Err(_) => {}
        }
    }
}

/// True when dialing a `.local` mDNS name while a VPN tunnel is active and no same-subnet direct way
/// exists: mDNS will not cross the L3 VPN, so pinned-key fallbacks should race immediately alongside it.
pub fn should_race_local_fallbacks(target: &str, networks: &[Network], has_direct: bool) -> bool {
    !has_direct && crate::find_again::is_local_name(target) && networks.iter().any(|n| n.tunnel)
}

/// Races `usual` immediately alongside each pinned-key fallback address in `addrs` (staggered by
/// `STAGGER`). Returns the first `Ok`, or `is_final()` immediately. If all fail, returns `usual`'s
/// own error (never a fallback's `HostKeyChanged`).
pub fn race_fallbacks<T: Send + 'static>(
    addrs: Vec<String>,
    turn: &Arc<Turn>,
    fallback: impl Fn(&str) -> Result<T, ConnectError> + Send + Sync + 'static,
    usual: impl FnOnce() -> Result<T, ConnectError> + Send + 'static,
) -> Result<T, ConnectError> {
    if addrs.is_empty() {
        return usual();
    }
    let (tx, rx) = mpsc::channel::<(bool, Result<T, ConnectError>)>();
    let fallback = Arc::new(fallback);
    let mut open = 0usize;
    for (i, addr) in addrs.into_iter().enumerate() {
        let (tx, turn, fallback) = (tx.clone(), turn.clone(), fallback.clone());
        let run = move || {
            std::thread::sleep(STAGGER * i as u32);
            let r = if turn.is_over() { Err(Turn::too_late()) } else { fallback(&addr) };
            if let (Err(e), false) = (&r, turn.is_over()) {
                crate::viewer_log!("fallback address {} failed ({})", i + 1, e.log_reason());
            }
            let _ = tx.send((true, r));
        };
        open += usize::from(std::thread::Builder::new().name("glide-dial-fallback".into()).spawn(run).is_ok());
    }
    let tx_usual = tx.clone();
    std::thread::Builder::new().name("glide-dial-usual".into()).spawn(move || drop(tx_usual.send((false, usual())))).map_err(ConnectError::Io)?;
    let (mut usual_done, mut failed) = (false, None);
    loop {
        if open == 0 && usual_done {
            return Err(failed.unwrap_or(ConnectError::ClosedBeforeHandshake));
        }
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok((_, Ok(v))) => return Ok(v),
            Ok((_, Err(e))) if e.is_final() => {
                turn.give_up();
                return Err(e);
            }
            Ok((true, Err(_))) => open -= 1,
            Ok((false, Err(e))) => {
                usual_done = true;
                failed = Some(e);
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PinnedHost;

    const MS: Duration = Duration::from_millis(1);

    fn net(ip: &str, prefix: u8, tunnel: bool) -> Network {
        Network { ip: ip.parse().unwrap(), prefix, tunnel }
    }

    fn config(target: &str) -> Config {
        let mut c = Config::default();
        let pin = PinnedHost { key: "ab".repeat(32), name: "Studio".into(), ..Default::default() };
        c.pinned_hosts.insert(target.into(), pin);
        let card = |ip: [u8; 4], n: u8| Card { mac: [2, 0, 0, 0, 0, n], kind: crate::power::CARD_WIRED, wake: crate::power::WAKE_ON, ip: ip.into() }.to_json();
        c.wake.insert(target.into(), vec![card([192, 168, 1, 20], 1), card([192, 168, 7, 20], 2)]);
        c
    }

    #[test]
    fn only_in_a_network_that_this_computer_is_in() {
        let vpn = "10.8.0.5:7421";
        let c = config(vpn);
        let (home, tunnel) = (net("192.168.1.9", 24, false), net("10.8.0.2", 24, true));
        let ways = |c: &Config, target: &str, fallback: Option<&str>, first: &str, n: &[Network]| super::ways(c, target, fallback, &[first.to_string()], n);
        let to = |w: Vec<Way>| w.iter().map(|w| format!("{} from {}", w.to, w.from)).collect::<Vec<_>>();
        assert_eq!(to(ways(&c, vpn, None, vpn, &[tunnel, home])), ["192.168.1.20:7421 from 192.168.1.9"]);
        assert!(ways(&c, vpn, None, vpn, &[tunnel, net("172.16.0.9", 24, false)]).is_empty(), "somewhere else");
        assert!(ways(&c, vpn, None, vpn, &[net("192.168.1.9", 32, false)]).is_empty());
        assert!(ways(&c, vpn, None, vpn, &[net("192.168.1.9", 24, true)]).is_empty(), "a tunnel isn't the direct way");
        assert!(ways(&c, vpn, None, vpn, &[net("192.168.1.20", 24, false)]).is_empty(), "this computer itself");
        assert!(ways(&c, "10.8.0.6:7421", None, "10.8.0.6:7421", &[home]).is_empty(), "not paired");

        // Its address in this network is saved: the system goes there directly, unless a VPN may want it.
        let lan = "192.168.1.20:7421";
        let c = config(lan);
        assert!(ways(&c, lan, None, lan, &[home]).is_empty());
        assert_eq!(to(ways(&c, lan, None, lan, &[tunnel, home])), ["192.168.1.20:7421 from 192.168.1.9"]);

        // Saved without a port: the one it answers on, not the one in the pin's name.
        let open = "studio.example:7420";
        let c = config(open);
        assert_eq!(to(super::ways(&c, open, None, &["100.64.0.5:7422".into(), "studio.example:7422".into()], &[home])), ["192.168.1.20:7422 from 192.168.1.9"]);
    }

    #[test]
    fn local_name_uses_the_new_dhcp_address_back_home_with_the_vpn_still_on() {
        use crate::find_again::{found_at, local_fallbacks, names};

        let target = "studio.local:17443";
        let mut c = Config::default();
        c.pinned_hosts.insert(target.into(), PinnedHost { key: "ab".repeat(32), name: "Studio".into(), ..Default::default() });
        let home = net("192.168.1.9", 24, false);
        let away = net("172.16.0.9", 24, false);
        // The tunnel covers both the old and the new address, even when Wi-Fi doesn't.
        let tunnel = net("192.168.0.2", 16, true);

        let check = |c: &Config, networks: &[Network], direct: &[Way], race: bool| {
            let routes = ways(c, target, None, &[target.into()], networks);
            assert_eq!(routes, direct);
            assert_eq!(should_race_local_fallbacks(target, networks, !routes.is_empty()), race);
        };
        let fallbacks = |c: &Config| {
            let pin = &c.pinned_hosts[target];
            local_fallbacks(target, &pin.network_names, pin.found_at.as_deref(), &[], &[])
        };

        // No wake cards or unicast DNS record. Only the short name can help until a peer is known.
        assert_eq!(fallbacks(&c), ["studio:17443"]);
        check(&c, &[tunnel, home], &[], true);

        let pin = c.pinned_hosts.get_mut(target).unwrap();
        pin.network_names = names("Studio", None);
        pin.found_at = found_at(target, Some("192.168.1.20:17443".parse().unwrap()), None);
        check(&c, &[home], &[Way { to: "192.168.1.20:17443".parse().unwrap(), from: home.ip }], false);
        check(&c, &[tunnel, away], &[], true);
        assert_eq!(fallbacks(&c), ["192.168.1.20:17443", "studio:17443"]);

        // A fallback reached the new DHCP address. Only Wi-Fi is direct even with the tunnel listed first.
        let pin = c.pinned_hosts.get_mut(target).unwrap();
        pin.found_at = found_at(target, Some("[::ffff:192.168.1.35]:17443".parse().unwrap()), pin.found_at.as_deref());
        assert_eq!(fallbacks(&c), ["192.168.1.35:17443", "studio:17443"]);
        check(&c, &[tunnel, home], &[Way { to: "192.168.1.35:17443".parse().unwrap(), from: home.ip }], false);
    }

    fn lanes(n: u8) -> Vec<Way> {
        (1..=n).map(|i| Way { to: ([192, 0, 2, i], 7420).into(), from: [192, 0, 2, 9].into() }).collect()
    }

    #[test]
    fn the_usual_way_waits_a_moment() {
        let turn: Arc<Turn> = Arc::default();
        let t = turn.clone();
        assert!(matches!(race(lanes(2), &turn, move |_| t.run(|| Ok(1)), || panic!("not needed")), Ok(1)));
        // The direct ones take long: whoever proves the key first.
        let turn: Arc<Turn> = Arc::default();
        let (a, b, t) = (turn.clone(), turn.clone(), Instant::now());
        let slow = move |_| {
            std::thread::sleep(700 * MS);
            a.run(|| Ok(1))
        };
        assert!(matches!(race(lanes(1), &turn, slow, move || b.run(|| Ok(2))), Ok(2)));
        assert!(t.elapsed() >= HEAD_START && t.elapsed() < 650 * MS, "{:?}", t.elapsed());
        // They failed: at once.
        let t = Instant::now();
        assert!(matches!(race(lanes(2), &Arc::default(), |_| Err(ConnectError::HostIsV1), || Ok(2)), Ok(2)));
        assert!(t.elapsed() < 250 * MS, "{:?}", t.elapsed());
    }

    #[test]
    fn a_slow_direct_way_still_counts_when_the_usual_one_fails() {
        let slow = |_| {
            std::thread::sleep(600 * MS);
            Ok(1)
        };
        assert!(matches!(race(lanes(1), &Arc::default(), slow, || Err(ConnectError::HostIsV1)), Ok(1)));
        let slow = |_| {
            std::thread::sleep(600 * MS);
            Err(ConnectError::ClosedBeforeHandshake)
        };
        assert!(matches!(race::<u8>(lanes(1), &Arc::default(), slow, || Err(ConnectError::HostIsV1)), Err(ConnectError::HostIsV1)), "the usual way's failure is the one to show");
    }

    #[test]
    fn a_way_starts_where_it_should() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = connect(Way { to: l.local_addr().unwrap(), from: [127, 0, 0, 1].into() }).unwrap();
        assert_eq!(s.local_addr().unwrap(), l.accept().unwrap().1);
        assert!(s.read_timeout().unwrap().is_none());
    }

    #[test]
    fn local_vpn_fallbacks_race_immediately_only_over_a_tunnel_without_direct_way() {
        let (home, tunnel) = (net("192.168.1.9", 24, false), net("10.8.0.2", 24, true));
        assert!(should_race_local_fallbacks("studio.local:7420", &[tunnel], false));
        assert!(!should_race_local_fallbacks("studio.local:7420", &[tunnel, home], true), "direct LAN way already goes first");
        assert!(!should_race_local_fallbacks("studio.local:7420", &[home], false), "LAN stays .local-first without VPN");
        assert!(!should_race_local_fallbacks("studio.example.lan:7420", &[tunnel], false), "non-.local is unicast already");

        // Winning fallback finishes well before a slow `.local` dial.
        let turn: Arc<Turn> = Arc::default();
        let (a, b, start) = (turn.clone(), turn.clone(), Instant::now());
        let res = race_fallbacks(
            vec!["10.0.1.4:7420".into()],
            &turn,
            move |_| a.run(|| Ok(1)),
            move || {
                std::thread::sleep(800 * MS);
                b.run(|| Ok(2))
            },
        );
        assert!(matches!(res, Ok(1)));
        assert!(start.elapsed() < 300 * MS, "{:?}", start.elapsed());

        // A stranger's HostKeyChanged on a fallback is ignored; usual's own error is reported.
        let err = race_fallbacks::<u8>(
            vec!["10.0.1.4:7420".into()],
            &Arc::default(),
            |_| Err(ConnectError::HostKeyChanged { pinned: [1; 32], presented: [2; 32] }),
            || Err(ConnectError::HostIsV1),
        );
        assert!(matches!(err, Err(ConnectError::HostIsV1)));
    }
}

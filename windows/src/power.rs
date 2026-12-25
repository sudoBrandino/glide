//! Power commands, waking a computer and the privacy screen (docs/PROTOCOL.md §12): the messages, and
//! everything the host and the viewers decide without asking the system.

use crate::protocol::{DecodeError, Reader, Writer, MSG_POWER_CAPS};
use std::net::Ipv4Addr;
use std::time::Duration;

/// `PowerCaps.flags`: the viewer can use the lock screen.
pub const UNLOCKS: u8 = 1;
/// `PowerCaps.privacy`.
pub const PRIVACY_AVAILABLE: u8 = 1;
pub const PRIVACY_IGNORES_LOCAL: u8 = 2;
pub const PRIVACY_PARTS_SHOW: u8 = 4;
pub const PRIVACY_ENDS_ON_USE: u8 = 8;
/// It locks itself when somebody there takes it back.
pub const PRIVACY_LOCKS: u8 = 16;
pub const PRIVACY_PASSWORD_UNKNOWN: u8 = 32;

/// `PowerResult.status`.
pub const STATUS_OK: u8 = 0;
pub const STATUS_NOT_ALLOWED: u8 = 1;
pub const STATUS_NOT_POSSIBLE: u8 = 2;
pub const STATUS_FAILED: u8 = 3;
pub const STATUS_NEEDS_PERMISSION: u8 = 4;

/// `PrivacyState.reason`.
pub const PRIVACY_ASKED: u8 = 0;
pub const PRIVACY_ENDED_LOCALLY: u8 = 1;
pub const PRIVACY_FAILED: u8 = 2;
pub const PRIVACY_NOT_ALLOWED: u8 = 3;
pub const PRIVACY_NOT_LOCKED: u8 = 4;
pub const PRIVACY_LOCKED: u8 = 5;
/// Nothing would lock the computer if Glide crashed there.
pub const PRIVACY_NO_GUARD: u8 = 6;
/// Locking the computer wouldn't make it ask for a password.
pub const PRIVACY_NO_PASSWORD: u8 = 7;
/// Somebody at the computer took it back a short while ago.
pub const PRIVACY_TAKEN_BACK: u8 = 8;

/// Why the privacy screen ended, for an organization's audit log (docs/ENTERPRISE.md §9).
pub fn privacy_audit_name(reason: u8) -> &'static str {
    match reason {
        PRIVACY_ASKED => "viewer",
        PRIVACY_ENDED_LOCALLY => "taken_back",
        PRIVACY_NOT_ALLOWED => "not_allowed",
        PRIVACY_NOT_LOCKED => "not_locked",
        PRIVACY_LOCKED => "locked",
        _ => "failed",
    }
}

pub const CARD_UNKNOWN: u8 = 0;
pub const CARD_WIRED: u8 = 1;
pub const CARD_WIFI: u8 = 2;
pub const WAKE_UNKNOWN: u8 = 0;
pub const WAKE_ON: u8 = 1;
pub const WAKE_OFF: u8 = 2;

const MAX_CARDS: usize = 4;

/// How long the viewer waits for a computer that restarts.
pub const RESTART_LIMIT: Duration = Duration::from_secs(600);
/// How long the viewer waits for an answer before it wakes the computer.
pub const WAKE_AFTER: Duration = Duration::from_secs(2);
pub const WAKE_EVERY: Duration = Duration::from_secs(5);
pub const WAKE_LIMIT: Duration = Duration::from_secs(90);
pub const WAKE_PORT: u16 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Lock,
    Sleep,
    SignOut,
    Restart,
    ShutDown,
}

impl Action {
    pub const ALL: [Action; 5] = [Action::Lock, Action::Sleep, Action::SignOut, Action::Restart, Action::ShutDown];

    pub fn wire(self) -> u8 {
        self as u8
    }

    pub fn from_wire(v: u8) -> Option<Action> {
        Action::ALL.get(v as usize).copied()
    }

    pub fn bit(self) -> u8 {
        1 << self.wire()
    }

    /// As in a menu.
    pub fn name(self) -> &'static str {
        match self {
            Action::Lock => "Lock",
            Action::Sleep => "Sleep",
            Action::SignOut => "Sign out",
            Action::Restart => "Restart",
            Action::ShutDown => "Shut down",
        }
    }

    /// In an organization's audit log (docs/ENTERPRISE.md §9).
    pub fn audit_name(self) -> &'static str {
        ["lock", "sleep", "sign_out", "restart", "shut_down"][self as usize]
    }

    /// The connection ends with it.
    pub fn ends_session(self) -> bool {
        self != Action::Lock
    }
}

/// A network card the computer may be woken through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Card {
    pub mac: [u8; 6],
    pub kind: u8,
    pub wake: u8,
    pub ip: Ipv4Addr,
}

impl Card {
    /// Not a real card's address: nothing, or a group.
    pub fn usable(&self) -> bool {
        self.mac != [0; 6] && self.mac[0] & 1 == 0
    }

    pub fn packet(&self) -> [u8; 102] {
        let mut p = [0xFF; 102];
        for copy in p[6..].chunks_exact_mut(6) {
            copy.copy_from_slice(&self.mac);
        }
        p
    }

    pub fn to_json(self) -> serde_json::Value {
        serde_json::json!({ "mac": mac_text(self.mac), "kind": self.kind, "wake": self.wake, "ip": self.ip.to_string() })
    }

    /// None for an entry that a person or a newer version wrote in another way.
    pub fn from_json(v: &serde_json::Value) -> Option<Card> {
        let small = |k: &str| v.get(k).and_then(|n| n.as_u64()).and_then(|n| u8::try_from(n).ok()).unwrap_or(0);
        Some(Card { mac: parse_mac(v.get("mac")?.as_str()?)?, kind: small("kind"), wake: small("wake"), ip: v.get("ip")?.as_str()?.parse().ok()? })
    }
}

pub fn mac_text(mac: [u8; 6]) -> String {
    mac.map(|b| format!("{b:02x}")).join(":")
}

/// `02:00:5e:10:20:30`, also with hyphens.
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut out = [0; 6];
    let mut parts = s.split([':', '-']);
    for b in &mut out {
        let p = parts.next().filter(|p| p.len() == 2 && p.bytes().all(|c| c.is_ascii_hexdigit()))?;
        *b = u8::from_str_radix(p, 16).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// The list as a host sends it: real cards only, wired ones first, at most four.
pub fn best_cards(mut cards: Vec<Card>) -> Vec<Card> {
    cards.retain(|c| c.usable() && !c.ip.is_loopback() && !c.ip.is_link_local() && !c.ip.is_unspecified());
    cards.sort_by_key(|c| (c.kind != CARD_WIRED, c.kind != CARD_WIFI));
    cards.truncate(MAX_CARDS);
    cards
}

/// What a host offers (0xD0).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PowerCaps {
    pub actions: u8,
    pub flags: u8,
    pub privacy: u8,
    pub cards: Vec<Card>,
}

impl PowerCaps {
    pub fn has(&self, a: Action) -> bool {
        self.actions & a.bit() != 0
    }

    pub fn hides_screen(&self) -> bool {
        self.privacy & PRIVACY_AVAILABLE != 0
    }

    /// The viewer asks the person first (§12.2).
    pub fn asks_first(&self, a: Action) -> bool {
        match a {
            Action::Lock => self.flags & UNLOCKS == 0,
            Action::Sleep => false,
            Action::SignOut | Action::Restart | Action::ShutDown => true,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let cards = &self.cards[..self.cards.len().min(MAX_CARDS)];
        let mut w = Writer::new(MSG_POWER_CAPS);
        w.u8(self.actions).u8(self.flags).u8(self.privacy).u8(cards.len() as u8);
        for c in cards {
            w.bytes(&c.mac).u8(c.kind).u8(c.wake).bytes(&c.ip.octets());
        }
        w.finish()
    }

    pub fn read(r: &mut Reader) -> Result<PowerCaps, DecodeError> {
        let (actions, flags, privacy, n) = (r.u8()?, r.u8()?, r.u8()?, r.u8()? as usize);
        if n > MAX_CARDS {
            return Err(DecodeError::BadLength(MSG_POWER_CAPS));
        }
        let card = |r: &mut Reader| {
            let mac = r.take(6)?.try_into().unwrap();
            let (kind, wake) = (r.u8()?, r.u8()?);
            let ip: [u8; 4] = r.take(4)?.try_into().unwrap();
            Ok(Card { mac, kind, wake, ip: ip.into() })
        };
        Ok(PowerCaps { actions, flags, privacy, cards: (0..n).map(|_| card(r)).collect::<Result<_, _>>()? })
    }
}

/// One of this computer's networks: its own address and the length of the prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    pub ip: Ipv4Addr,
    pub prefix: u8,
    /// Of a VPN: whatever is behind it, it isn't the local network.
    pub tunnel: bool,
}

impl Network {
    pub fn from_mask(ip: Ipv4Addr, mask: Ipv4Addr) -> Network {
        Network { ip, prefix: u32::from(mask).leading_ones() as u8, tunnel: false }
    }

    fn mask(self) -> u32 {
        u32::MAX.checked_shl(32 - u32::from(self.prefix.min(32))).unwrap_or(0)
    }

    /// Something else can be in it: not a tunnel's own address or a link between two.
    pub fn shared(self) -> bool {
        self.prefix <= 30
    }

    pub fn contains(self, ip: Ipv4Addr) -> bool {
        u32::from(self.ip) & self.mask() == u32::from(ip) & self.mask()
    }

    fn broadcast(self) -> Ipv4Addr {
        (u32::from(self.ip) | !self.mask()).into()
    }
}

/// One wake packet to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wake {
    pub card: Card,
    pub from: Ipv4Addr,
    pub to: Ipv4Addr,
}

/// What to send from these networks (§12.3). Empty: the computer can't be woken from here.
pub fn wake_plan(networks: &[Network], cards: &[Card]) -> Vec<Wake> {
    let mut out: Vec<Wake> = Vec::new();
    for card in cards.iter().filter(|c| c.usable()) {
        for n in networks.iter().filter(|n| n.shared() && n.contains(card.ip)) {
            for to in [n.broadcast(), Ipv4Addr::BROADCAST] {
                if !out.iter().any(|w| (w.card.mac, w.from, w.to) == (card.mac, n.ip, to)) {
                    out.push(Wake { card: *card, from: n.ip, to });
                }
            }
        }
    }
    out
}

/// Sends every packet of a plan once. Err only if none of them went out.
pub fn send_wake(plan: &[Wake]) -> Result<(), String> {
    let mut sent = Err("nothing to send".to_string());
    for w in plan {
        let one = std::net::UdpSocket::bind((w.from, 0)).and_then(|s| {
            s.set_broadcast(true)?;
            s.send_to(&w.card.packet(), (w.to, WAKE_PORT))
        });
        match one {
            Ok(_) => sent = Ok(()),
            Err(e) if sent.is_err() => sent = Err(e.to_string()),
            Err(_) => {}
        }
    }
    sent
}

/// Why waking may not work, for a computer that has been asked to wake and didn't answer.
pub fn wake_advice(cards: &[Card]) -> &'static str {
    if cards.iter().any(|c| c.wake == WAKE_OFF) && !cards.iter().any(|c| c.wake == WAKE_ON) {
        "Waking over the network is turned off on that computer."
    } else if !cards.is_empty() && cards.iter().all(|c| c.kind == CARD_WIFI) {
        "That computer is on Wi-Fi, and most computers can only be woken through a network cable."
    } else {
        "It may be switched off, or waking over the network may be turned off in its firmware."
    }
}

/// One IPv4 address of a network interface that is up.
#[cfg(unix)]
pub struct Interface {
    pub name: String,
    pub ip: Ipv4Addr,
    pub mask: Option<Ipv4Addr>,
    pub loopback: bool,
    /// Leads to one other end, as a VPN's does.
    pub tunnel: bool,
}

#[cfg(unix)]
pub fn interfaces() -> Vec<Interface> {
    // SAFETY: `a` is null or an address of the list below; an AF_INET one is a sockaddr_in.
    let ip = |a: *const libc::sockaddr| unsafe {
        let family = a.as_ref()?.sa_family;
        (i32::from(family) == libc::AF_INET).then(|| Ipv4Addr::from(u32::from_be((*a.cast::<libc::sockaddr_in>()).sin_addr.s_addr)))
    };
    let mut out = Vec::new();
    let mut list = std::mem::MaybeUninit::<*mut libc::ifaddrs>::uninit();
    // SAFETY: when getifaddrs succeeds, it has set `list`, which stays valid until freeifaddrs. The last
    // entry has no next one, and every name is a C string.
    unsafe {
        if libc::getifaddrs(list.as_mut_ptr()) != 0 {
            return out;
        }
        let first = list.assume_init();
        let mut at = first;
        while let Some(a) = at.as_ref() {
            let is = |flag: libc::c_int| a.ifa_flags & flag as u32 != 0;
            if let (true, Some(own)) = (is(libc::IFF_UP), ip(a.ifa_addr)) {
                out.push(Interface {
                    name: std::ffi::CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned(),
                    ip: own,
                    mask: ip(a.ifa_netmask),
                    loopback: is(libc::IFF_LOOPBACK),
                    tunnel: is(libc::IFF_POINTOPOINT),
                });
            }
            at = a.ifa_next;
        }
        libc::freeifaddrs(first);
    }
    out
}

/// The networks this computer is in.
#[cfg(unix)]
pub fn networks() -> Vec<Network> {
    interfaces().iter().filter(|i| !i.loopback).filter_map(|i| Some(Network { tunnel: i.tunnel, ..Network::from_mask(i.ip, i.mask?) })).collect()
}

#[cfg(windows)]
pub fn networks() -> Vec<Network> {
    crate::win::adapters::list().iter().filter(|a| a.up).flat_map(|a| a.networks.iter().copied()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ClientMsg, HostMsg, CAP_POWER};
    use serde_json::Value;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../../docs/power-vectors.json")).unwrap()
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn cards(v: &Value) -> Vec<Card> {
        v.as_array().unwrap().iter().map(|c| Card::from_json(c).unwrap()).collect()
    }

    #[test]
    fn messages_match_the_vectors() {
        assert_eq!(CAP_POWER, 0x200_0000);
        for m in vectors()["messages"].as_array().unwrap() {
            let (bytes, f) = (unhex(m["hex"].as_str().unwrap()), &m["fields"]);
            let n = |k: &str| f[k].as_u64().unwrap() as u8;
            let name = m["name"].as_str().unwrap();
            let longer = [&bytes[..], &[1, 2]].concat();
            let host = match name {
                "PowerCaps" => HostMsg::PowerCaps(PowerCaps { actions: n("actions"), flags: n("flags"), privacy: n("privacy"), cards: cards(&f["cards"]) }),
                "PowerResult" => HostMsg::PowerResult { action: n("action"), status: n("status") },
                "PrivacyState" => HostMsg::PrivacyState { on: n("on") != 0, reason: n("reason") },
                _ => {
                    let msg = if name == "PowerCommand" { ClientMsg::PowerCommand { action: n("action") } } else { ClientMsg::PrivacySwitch { on: n("on") } };
                    assert_eq!(msg.encode(), bytes);
                    assert_eq!(ClientMsg::decode(&bytes).unwrap(), msg);
                    assert_eq!(ClientMsg::decode(&longer).unwrap(), msg);
                    continue;
                }
            };
            assert_eq!(host.encode(), bytes, "{name}");
            assert_eq!(HostMsg::decode(bytes).unwrap(), host);
            assert_eq!(HostMsg::decode(longer).unwrap(), host);
        }
    }

    #[test]
    fn broken_messages_are_refused() {
        for m in vectors()["refused"].as_array().unwrap() {
            let b = unhex(m["hex"].as_str().unwrap());
            let from_viewer = matches!(b[0], crate::protocol::MSG_POWER_COMMAND | crate::protocol::MSG_PRIVACY_SWITCH);
            let refused = if from_viewer { ClientMsg::decode(&b).is_err() } else { HostMsg::decode(b).is_err() };
            assert!(refused, "{}", m["what"]);
        }
    }

    #[test]
    fn wakes_what_the_vectors_say() {
        let v = vectors();
        for p in v["packets"].as_array().unwrap() {
            let c = Card { mac: parse_mac(p["mac"].as_str().unwrap()).unwrap(), kind: 0, wake: 0, ip: Ipv4Addr::LOCALHOST };
            assert_eq!(c.packet().to_vec(), unhex(p["hex"].as_str().unwrap()));
        }
        for w in v["wake"].as_array().unwrap() {
            let nets: Vec<Network> = w["networks"].as_array().unwrap().iter().map(|n| {
                let (ip, prefix) = n.as_str().unwrap().split_once('/').unwrap();
                Network { ip: ip.parse().unwrap(), prefix: prefix.parse().unwrap(), tunnel: false }
            }).collect();
            let got: Vec<Value> = wake_plan(&nets, &cards(&w["cards"])).iter()
                .map(|s| serde_json::json!({ "mac": mac_text(s.card.mac), "from": s.from.to_string(), "to": s.to.to_string() })).collect();
            assert_eq!(Value::Array(got), w["send"], "{}", w["what"]);
        }
    }

    #[test]
    fn cards_are_saved_and_read_back() {
        let c = Card { mac: [2, 0, 0x5E, 0x10, 0x20, 0x30], kind: CARD_WIFI, wake: WAKE_OFF, ip: Ipv4Addr::new(192, 168, 1, 50) };
        assert_eq!(Card::from_json(&c.to_json()), Some(c));
        assert_eq!(parse_mac("02-00-5E-10-20-30"), Some(c.mac));
        for bad in ["", "02:00:5e:10:20", "02:00:5e:10:20:30:40", "2:0:5e:10:20:30", "0g:00:5e:10:20:30", "+2:00:5e:10:20:30"] {
            assert_eq!(parse_mac(bad), None, "{bad}");
        }
        assert_eq!(Card::from_json(&serde_json::json!({ "mac": "02:00:5e:10:20:30" })), None, "without an address");
    }

    #[test]
    fn a_host_names_its_best_cards() {
        let card = |n: u8, kind: u8, ip: [u8; 4]| Card { mac: [2, 0, 0, 0, 0, n], kind, wake: 0, ip: ip.into() };
        let all = vec![
            card(1, CARD_UNKNOWN, [10, 0, 0, 1]),
            card(2, CARD_WIFI, [10, 0, 0, 2]),
            card(3, CARD_WIRED, [169, 254, 0, 3]),
            card(4, CARD_WIRED, [10, 0, 0, 4]),
            card(5, CARD_WIRED, [10, 0, 0, 5]),
            card(6, CARD_WIFI, [10, 0, 0, 6]),
            Card { mac: [0; 6], ..card(0, CARD_WIRED, [10, 0, 0, 7]) },
        ];
        assert_eq!(best_cards(all).iter().map(|c| c.mac[5]).collect::<Vec<_>>(), [4, 5, 2, 6]);
    }

    #[test]
    fn network_edges() {
        let all = Network { ip: Ipv4Addr::new(10, 0, 0, 1), prefix: 0, tunnel: false };
        assert!(all.contains(Ipv4Addr::new(200, 1, 2, 3)));
        assert_eq!(Network::from_mask([10, 1, 2, 3].into(), [255, 255, 0, 0].into()), Network { ip: [10, 1, 2, 3].into(), prefix: 16, tunnel: false });
        assert!(!networks().iter().any(|n| n.ip.is_loopback()));
    }

    #[test]
    fn a_wake_packet_arrives() {
        // On the loopback network, where nothing else hears it.
        let host = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        host.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let c = Card { mac: [2, 0, 0, 0, 0, 1], kind: 0, wake: 0, ip: Ipv4Addr::LOCALHOST };
        let out = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        out.send_to(&c.packet(), host.local_addr().unwrap()).unwrap();
        let mut buf = [0; 200];
        assert_eq!(host.recv(&mut buf).unwrap(), 102);
        assert_eq!(buf[..102], c.packet());
        assert!(send_wake(&[]).is_err());
    }

    #[test]
    fn says_why_waking_may_not_work() {
        let card = |kind, wake| Card { mac: [2, 0, 0, 0, 0, 1], kind, wake, ip: Ipv4Addr::LOCALHOST };
        assert!(wake_advice(&[card(CARD_WIRED, WAKE_OFF)]).contains("turned off on that computer"));
        assert!(wake_advice(&[card(CARD_WIFI, WAKE_UNKNOWN)]).contains("Wi-Fi"));
        assert!(wake_advice(&[card(CARD_WIRED, WAKE_ON), card(CARD_WIFI, WAKE_OFF)]).contains("switched off"));
    }

    #[cfg(unix)]
    #[test]
    fn the_systems_own_list_is_read() {
        let all = interfaces();
        assert!(all.iter().all(|i| !i.name.is_empty() && (i.loopback || !i.ip.is_loopback())));
        assert!(networks().len() <= all.len());
    }
}

//! Reverse connect in the Glide app (docs/design/ONE_APP.md "Reverse connect"): a Mac host that
//! dials this PC (`host.json` `connect`) reaches it on the viewer's port (7420) while the app runs,
//! with its window open or only its tray icon, not only while a session window is open.
//!
//! The app listens while some paired saved computer uses reverse connect and no session window for
//! such a computer is open or starting (that window listens itself, in both mode). It admits the
//! peer as a listening session window would (`peers::admit`: `allowed_peers`, back-off) and picks
//! the computer (`pick`). Then it asks (`Calls`): a call opens nothing by itself. The app checks
//! the Mac's key against the computer's pinned one and hangs up before the viewer's part of the
//! handshake (`net::check_host_key`), then shows a notification, "<computer> wants to connect".
//! Clicking it within `OFFER_FOR` opens the computer's window, which connects as Connect does (it
//! dials the Mac, or waits for its next call). At most one notification per computer every
//! `ASK_EVERY`, unless its window was opened since. A port scan or a Mac with another key shows
//! nothing, and only a paired Mac is announced (pairing still starts from Connect, or the Mac's
//! side while a session window waits for it).
//!
//! With "Open automatically when this computer calls" (`SavedConnection::open_when_called`, the
//! 0.8.0 behaviour) the app hands the accepted socket to a new `Glide.exe --session ID --incoming`
//! process instead (`win::reverse`), which runs the handshake against the pinned key before it
//! opens a window.
//!
//! `review` turns reverse connect off once for computers that had it on only because 0.7 did so by
//! default (config `reverse_connect_reviewed`).
//!
//! Platform independent so the rules are unit-tested off Windows.

use crate::config::Config;
use crate::connections::SavedConnection;
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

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
    /// Open its window without asking (`SavedConnection::open_when_called`).
    pub open_when_called: bool,
}

/// The computers the app answers for: reverse connect, and paired (a pinned key, which the
/// session checks). An unpaired one pairs from its session window, as before.
pub fn callers(c: &Config) -> Vec<Caller> {
    c.connections
        .iter()
        .filter(|s| uses_reverse(s) && s.pairing(c).is_some())
        .map(|s| Caller { id: s.id.clone(), name: s.name.clone(), address: s.address.trim().to_string(), open_when_called: s.open_when_called })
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

/// How long a "wants to connect" notification's offer lasts: a click after it opens the Glide
/// window (the list) instead of the computer.
pub const OFFER_FOR: Duration = Duration::from_secs(30);
/// At most one "wants to connect" notification per computer this often: a Mac keeps redialing
/// (2 s, backing off to 60 s) while nobody answers.
pub const ASK_EVERY: Duration = Duration::from_secs(5 * 60);

/// What the app does with a call from a paired computer's Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// "Open automatically when this computer calls": hand the call to its session window.
    Open,
    /// Check the Mac's key, hang up, and ask with a notification.
    Ask,
    /// Asked about this computer within `ASK_EVERY`: hang up without a word.
    Ignore,
}

/// The calls the app asked about, and the notification's offer (one notification shows at a
/// time, so the newest offer is the one a click answers).
#[derive(Debug, Default)]
pub struct Calls {
    asked: HashMap<String, Instant>,
    offer: Option<(String, Instant)>,
}

impl Calls {
    pub fn answer(&self, caller: &Caller, now: Instant) -> Answer {
        if caller.open_when_called {
            Answer::Open
        } else if self.asked.get(&caller.id).is_some_and(|t| now.saturating_duration_since(*t) < ASK_EVERY) {
            Answer::Ignore
        } else {
            Answer::Ask
        }
    }

    /// The key matched: a notification asks about `id` now. False when another call from it got
    /// there first (it is already being asked about).
    pub fn ask(&mut self, id: &str, now: Instant) -> bool {
        if self.asked.get(id).is_some_and(|t| now.saturating_duration_since(*t) < ASK_EVERY) {
            return false;
        }
        self.asked.insert(id.to_string(), now);
        self.offer = Some((id.to_string(), now));
        true
    }

    /// The user opened `id`'s window (the notification, the list, the tray): its next call asks
    /// again.
    pub fn opened(&mut self, id: &str) {
        self.asked.remove(id);
        if self.offer.as_ref().is_some_and(|(o, _)| o == id) {
            self.offer = None;
        }
    }

    /// The notification was clicked: the computer to open, while its offer lasts. Taken once.
    pub fn clicked(&mut self, now: Instant) -> Option<String> {
        self.offer.take().filter(|(_, at)| now.saturating_duration_since(*at) < OFFER_FOR).map(|(id, _)| id)
    }
}

/// The text of the notification for `name`'s call.
pub fn ask_text(name: &str) -> (String, String) {
    (format!("{name} wants to connect"), format!("Click to open {name}. Glide doesn't open it by itself."))
}

/// Once per config (`reverse_connect_reviewed`): turn reverse connect off for saved computers
/// with an address. Glide 0.7 had it on for every computer by default, and its config can't tell
/// that default from a choice; 0.8.0 kept it and started opening a window whenever the Mac
/// called. A computer without an address only waits for its Mac, so it keeps it. Returns the
/// names of the computers changed. Pins are unaffected (keyed by address either way).
pub fn review(c: &mut Config) -> Vec<String> {
    let mut off = Vec::new();
    for s in c.connections.iter_mut().filter(|s| s.is_supported() && s.accept_incoming && !s.address.trim().is_empty()) {
        s.accept_incoming = false;
        s.open_when_called = false;
        off.push(s.name.clone());
    }
    // The active computer is mirrored into `accept_incoming` (`connections::activate`); with
    // `host` set, `sync_from_host` would otherwise turn it back on.
    if c.host.is_some() {
        c.accept_incoming = false;
    }
    off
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
        c.pinned_hosts.insert(k, PinnedHost { key: KEY.into(), name: "Mac".into(), paired: String::new(), ..Default::default() });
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
        c.connections.iter_mut().find(|s| s.id == studio).unwrap().platform = "other".into();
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
        let caller = |id: &str, a: &str| Caller { id: id.into(), name: id.into(), address: a.into(), open_when_called: false };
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

    fn caller(id: &str, open_when_called: bool) -> Caller {
        Caller { id: id.into(), name: id.into(), address: String::new(), open_when_called }
    }

    #[test]
    fn calls_ask_once_per_computer_until_opened() {
        let t0 = Instant::now();
        let mut calls = Calls::default();
        let studio = caller("c1", false);
        assert_eq!(calls.answer(&studio, t0), Answer::Ask, "nothing opens by itself");
        assert!(calls.ask("c1", t0));
        // The Mac redials every few seconds: no second notification, and no key check either.
        for s in [2, 30, 60, 299] {
            assert_eq!(calls.answer(&studio, t0 + Duration::from_secs(s)), Answer::Ignore, "{s} s");
        }
        assert!(!calls.ask("c1", t0 + Duration::from_secs(3)), "a call checked meanwhile doesn't ask again");
        assert_eq!(calls.answer(&studio, t0 + ASK_EVERY), Answer::Ask, "a few minutes later it may ask again");
        // Another computer has its own allowance.
        assert_eq!(calls.answer(&caller("c2", false), t0 + Duration::from_secs(5)), Answer::Ask);
        // Opening its window (from the notification or the list) resets it.
        calls.opened("c1");
        assert_eq!(calls.answer(&studio, t0 + Duration::from_secs(10)), Answer::Ask);
    }

    #[test]
    fn open_automatically_skips_the_question() {
        let mut calls = Calls::default();
        let t0 = Instant::now();
        assert!(calls.ask("c1", t0));
        assert_eq!(calls.answer(&caller("c1", true), t0), Answer::Open, "the 0.8.0 behaviour, when chosen");
    }

    #[test]
    fn a_click_opens_the_computer_while_the_offer_lasts() {
        let t0 = Instant::now();
        let mut calls = Calls::default();
        assert_eq!(calls.clicked(t0), None, "a click with no call: the list");
        calls.ask("c1", t0);
        assert_eq!(calls.clicked(t0 + Duration::from_secs(5)).as_deref(), Some("c1"));
        assert_eq!(calls.clicked(t0 + Duration::from_secs(6)), None, "taken once");
        calls.ask("c2", t0);
        assert_eq!(calls.clicked(t0 + OFFER_FOR), None, "too late: the list instead");
        // The newest call is the one the notification shows.
        calls.ask("c3", t0);
        calls.ask("c4", t0 + Duration::from_secs(1));
        assert_eq!(calls.clicked(t0 + Duration::from_secs(2)).as_deref(), Some("c4"));
        // Opened another way meanwhile: the offer is gone.
        calls.ask("c5", t0 + Duration::from_secs(3));
        calls.opened("c5");
        assert_eq!(calls.clicked(t0 + Duration::from_secs(4)), None);
        assert_eq!(ask_text("Studio").0, "Studio wants to connect");
    }

    #[test]
    fn review_turns_off_the_old_default_once() {
        let mut c = Config::default();
        let studio = computer(&mut c, "Studio", "192.168.1.20", true);
        pin(&mut c, &studio);
        let laptop = computer(&mut c, "Laptop", "192.168.1.30", false);
        let waits = computer(&mut c, "Waits", "", false);
        pin(&mut c, &waits);
        c.connections.iter_mut().find(|s| s.id == studio).unwrap().open_when_called = true;
        crate::connections::activate(&mut c, &studio).unwrap();
        assert!(c.accept_incoming);
        let pins = c.pinned_hosts.clone();
        assert_eq!(review(&mut c), vec!["Studio".to_string()]);
        let s = crate::connections::get(&c, &studio).unwrap();
        assert!(!s.accept_incoming && !s.open_when_called);
        assert!(s.pairing(&c).is_some(), "still paired");
        assert_eq!(c.pinned_hosts, pins);
        assert!(!crate::connections::get(&c, &laptop).unwrap().accept_incoming);
        assert!(!c.accept_incoming, "the active one's mirror follows");
        assert!(!crate::connections::sync_from_host(&mut c), "and stays in sync");
        let ids: Vec<String> = callers(&c).into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![waits], "a computer that only waits for its Mac still answers it");
        assert!(review(&mut c).is_empty(), "nothing left to do");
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

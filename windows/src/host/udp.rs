//! Video over UDP in one session (docs/PROTOCOL.md §9): the offer, the viewer's answer, when the
//! frames move to the path and back to TCP, and when a new path is offered. Used from the video
//! thread only; `udp::HostPath` does the sending.

use super::log;
use crate::away::Carrier;
use crate::udp::wire::{self, Control, VideoPath};
use crate::udp::{Event, HostPath, Known, Retry};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A path that carried the video for so long was good: failures before it don't count any more.
const GOOD: Duration = Duration::from_secs(120);
/// How long an offer waits for its answer before the session stays on TCP.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// host.json `"udp": {"enabled": true}`, as on the Mac.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UdpOptions {
    pub enabled: bool,
    /// Also for a viewer on this computer (tests).
    pub loopback: bool,
}

impl Default for UdpOptions {
    fn default() -> UdpOptions {
        UdpOptions { enabled: true, loopback: false }
    }
}

impl UdpOptions {
    pub fn from_config(c: &super::trust::HostConfig) -> UdpOptions {
        let on = c.extra.get("udp").and_then(|v| v.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(true);
        UdpOptions { enabled: on && std::env::var("GLIDE_UDP").as_deref() != Ok("0"), loopback: false }
    }
}

/// The viewer's messages about the path.
#[derive(Debug, Clone, PartialEq)]
pub enum FromViewer {
    /// Its port; 0 declines.
    Answer(u16),
    Close { epoch: u16, reason: u8 },
}

impl FromViewer {
    /// None = another message.
    pub fn decode(pt: &[u8]) -> Option<Result<FromViewer, String>> {
        if !matches!(pt.first(), Some(&(wire::ANSWER | wire::CLOSE))) {
            return None;
        }
        Some(match Control::decode(pt) {
            Some(Control::Answer(port)) => Ok(FromViewer::Answer(port)),
            Some(Control::Close { epoch, reason }) => Ok(FromViewer::Close { epoch, reason }),
            _ => Err("a UDP path message that doesn't parse".into()),
        })
    }
}

/// What the video loop has to do.
#[derive(Debug, PartialEq)]
pub enum Todo {
    /// Send this on TCP.
    Tell(Vec<u8>),
    /// The path is gone while it carried the video: send this, the configuration and a keyframe,
    /// and go on over TCP.
    Down(Vec<u8>, Known),
    /// The encoder's new bitrate, bits/s.
    Bitrate(u64),
    /// The next frame must be a keyframe.
    Keyframe,
}

pub struct SessionUdp {
    /// Whose, for the log.
    who: String,
    /// This computer's and the viewer's address of the TCP connection. None = no UDP here.
    route: Option<(SocketAddr, SocketAddr)>,
    /// The session came through a meeting point. The path then goes through its tunnel's local socket,
    /// and is offered while the two computers reach each other directly.
    away: Option<Arc<Carrier>>,
    path: Option<HostPath>,
    offered: Instant,
    /// The viewer accepted the offer.
    accepted: bool,
    /// The answer to an offer that timed out may still come: another offer's couldn't be told apart.
    late: bool,
    retry: Retry,
    /// When to offer a path (again).
    offer_at: Option<Instant>,
    /// The session's last epoch; they count across paths.
    epoch: u16,
    /// The path works.
    up: bool,
    /// It carries the video, since then.
    on: Option<Instant>,
    /// The path can't go on, found while using it.
    broken: Option<&'static str>,
}

fn plain(a: SocketAddr) -> SocketAddr {
    // A listener for both families reports IPv4 as IPv6. Other IPv6 addresses keep their scope.
    match crate::peers::canonical(a.ip()) {
        ip @ IpAddr::V4(_) => SocketAddr::new(ip, a.port()),
        IpAddr::V6(_) => a,
    }
}

fn tcp(epoch: u16) -> Vec<u8> {
    Control::Path(VideoPath { udp: false, epoch, first_seq: 0 }).encode()
}

impl SessionUdp {
    /// `viewer_can`: capability bit 19. `direct`: not a session through Glide Cloud's relay.
    /// `failures`: of paths to this viewer in its last sessions. The first offer then waits.
    pub fn new(who: impl Into<String>, stream: &std::net::TcpStream, viewer_can: bool, direct: bool, o: UdpOptions, away: Option<Arc<Carrier>>, failures: usize) -> SessionUdp {
        let who = who.into();
        let route = stream.local_addr().and_then(|l| Ok((plain(l), plain(stream.peer_addr()?))));
        let no = match &route {
            _ if !viewer_can => None,
            _ if !o.enabled => Some("turned off on this computer".to_string()),
            _ if !direct => Some("the session is relayed".into()),
            Err(e) => Some(format!("the connection's address is unknown: {e}")),
            Ok((_, peer)) if peer.ip().is_loopback() && !o.loopback && away.is_none() => Some("the viewer is on this computer".into()),
            Ok(_) => None,
        };
        if let Some(why) = &no {
            log(&format!("session {who}: video stays on TCP: {why}"));
        }
        let now = Instant::now();
        let route = route.ok().filter(|_| viewer_can && no.is_none());
        let wait = if failures == 0 { Duration::ZERO } else { Retry::after(failures - 1).next_in().unwrap_or(Duration::from_secs(90)) };
        SessionUdp { who, offer_at: route.map(|_| now + wait), route, away, path: None, offered: now, accepted: false, late: false, retry: Retry::after(failures), epoch: 0, up: false, on: None, broken: None }
    }

    /// The path carries the video.
    pub fn on(&self) -> bool {
        self.on.is_some()
    }

    /// Paths that failed, with the ones before this session.
    pub fn failures(&self) -> usize {
        self.retry.failures()
    }

    /// What the path showed about the line so far.
    pub fn known(&self) -> Option<Known> {
        self.ask(|s| s.rate.known())
    }

    /// The line is what limits the bitrate.
    pub fn limited(&self) -> bool {
        self.ask(|s| s.rate.limited()).unwrap_or(false)
    }

    /// The path works and doesn't carry the video yet: `begin` moves it.
    pub fn ready(&self) -> bool {
        self.up && self.on.is_none()
    }

    /// Takes the viewer's messages and does what is due.
    pub fn step(&mut self, from_viewer: Vec<FromViewer>) -> Vec<Todo> {
        let mut todo = Vec::new();
        if self.route.is_none() {
            return todo;
        }
        for m in from_viewer {
            match m {
                FromViewer::Answer(port) => self.answer(port, &mut todo),
                FromViewer::Close { epoch, reason } if self.path.is_some() => {
                    let why = match reason {
                        1 => "it heard nothing for 3 s",
                        2 => "no keyframe reached it for 2 s",
                        3 => "protocol error",
                        _ => "reason unknown",
                    };
                    self.end(&format!("the viewer closed the path in epoch {epoch}: {why}"), &mut todo);
                }
                FromViewer::Close { .. } => {} // it crossed the end of the path
            }
        }
        for e in self.path.as_ref().map(HostPath::events).unwrap_or_default() {
            match e {
                Event::Up => self.up = true,
                Event::Failed { why, .. } => self.end(&why, &mut todo),
                Event::Bitrate(b) if self.on() => todo.push(Todo::Bitrate(b)),
                Event::Resync if self.on() => todo.push(Todo::Keyframe),
                Event::Bitrate(_) | Event::Resync => {}
            }
        }
        if let Some(why) = self.broken.take() {
            if self.path.is_some() {
                self.end(why, &mut todo);
            }
        }
        if self.path.is_some() && !self.accepted && self.offered.elapsed() >= ANSWER_TIMEOUT {
            log(&format!("session {}: udp: no answer to the offer; video stays on TCP", self.who));
            self.path = None;
            self.late = true;
        }
        if self.offer_at.is_some_and(|t| Instant::now() >= t) {
            if self.away.as_ref().is_some_and(|a| a.direct().is_none()) {
                self.offer_at = Some(Instant::now() + Duration::from_millis(500));
            } else {
                self.offer_at = None;
                self.offer(&mut todo);
            }
        }
        todo
    }

    fn offer(&mut self, todo: &mut Vec<Todo>) {
        let Some((mut local, _)) = self.route else { return };
        if self.away.is_some() {
            local.set_port(0);
        }
        match HostPath::open(local) {
            Ok(p) => {
                if let Some(a) = &self.away {
                    a.set_video_port(p.offer().port);
                }
                log(&format!("session {}: udp: offered a path on {} port {}", self.who, local.ip(), p.offer().port));
                todo.push(Todo::Tell(p.offer().encode()));
                self.path = Some(p);
                self.offered = Instant::now();
                self.accepted = false;
            }
            Err(e) => log(&format!("session {}: udp: no socket on {}: {e}; video stays on TCP", self.who, local.ip())),
        }
    }

    fn answer(&mut self, port: u16, todo: &mut Vec<Todo>) {
        if std::mem::take(&mut self.late) {
            log(&format!("session {}: udp: a late answer; video stays on TCP", self.who));
            if port != 0 {
                todo.push(Todo::Tell(tcp(0))); // the viewer made a path: it can forget it
            }
            return;
        }
        let (Some(path), Some((_, mut to)), false) = (&mut self.path, self.route, self.accepted) else { return };
        if port == 0 {
            log(&format!("session {}: udp: the viewer declined; video stays on TCP", self.who));
            self.path = None;
            return;
        }
        match self.away.as_ref().map(|a| a.video_address()) {
            None => to.set_port(port),
            Some(Ok(a)) => to = a,
            Some(Err(e)) => return self.end(&e.to_string(), todo),
        }
        self.accepted = true;
        log(&format!("session {}: udp: trying the path to {to}", self.who));
        if let Err(e) = path.answered(to, 20_000_000) {
            self.end(&e.to_string(), todo);
        }
    }

    /// The path is over; perhaps another one later.
    fn end(&mut self, why: &str, todo: &mut Vec<Todo>) {
        let Some(path) = self.path.take() else { return };
        if let Some(s) = path.summary() {
            log(&format!("session {}: udp: last of the path: {s}", self.who));
        }
        let known = path.with(|s| s.rate.known_elsewhere());
        drop(path);
        self.up = false;
        let on = self.on.take();
        if on.is_some_and(|t| t.elapsed() >= GOOD) {
            self.retry = Retry::default();
        }
        if let (Some(_), Some(known)) = (on, known) {
            todo.push(Todo::Down(tcp(self.epoch), known));
        } else if self.accepted {
            todo.push(Todo::Tell(tcp(0)));
        }
        self.broken = None;
        let next = if self.epoch == u16::MAX { None } else { self.retry.next_in() };
        self.offer_at = next.map(|d| Instant::now() + d);
        let next = next.map_or("video stays on TCP".into(), |d| format!("another try in {} s", d.as_secs()));
        log(&format!("session {}: udp: the path ended: {why}; {next}", self.who));
    }

    /// Starts an epoch on the path: the frames after this go to `send`, a keyframe first. Returns
    /// the message to send after the configuration. None = the video stays where it is. `ceiling`:
    /// the bitrate without the path's limit, bits/s. `known`: what TCP showed about the line.
    pub fn begin(&mut self, ceiling: u64, known: Option<Known>) -> Option<Vec<u8>> {
        let path = self.path.as_ref()?;
        if self.on.is_none() {
            path.with(|s| s.start_rate(ceiling, known));
        }
        let epoch = self.epoch.checked_add(1);
        let begun = epoch.filter(|&e| path.with(|s| s.begin(e)) == Some(true));
        let Some(epoch) = begun else {
            self.broken = Some("no new epoch could start");
            return None;
        };
        self.epoch = epoch;
        if self.on.is_none() {
            self.on = Some(Instant::now());
            log(&format!("session {}: udp: video moved to UDP", self.who));
        }
        Some(Control::Path(VideoPath { udp: true, epoch, first_seq: 0 }).encode())
    }

    /// `keyframe`: of the base layer. `independent`: a sharp picture, which no later frame needs.
    pub fn send(&mut self, frame: Vec<u8>, keyframe: bool, independent: bool) {
        // Not taken by a path that has just failed, too: its own event says why, and comes first.
        if !self.path.as_ref().is_some_and(|p| p.send(frame, keyframe, independent)) {
            self.broken = Some("it took no more frames");
        }
    }

    fn ask<T>(&self, f: impl FnOnce(&mut crate::udp::Sender) -> T) -> Option<T> {
        self.path.as_ref().filter(|_| self.on())?.with(f)
    }

    /// Encoding another frame now only adds delay.
    pub fn backed_up(&self) -> bool {
        self.ask(|s| s.backed_up()).unwrap_or(false)
    }

    /// A keyframe is still on its way out: it answers a request for one.
    pub fn keyframe_unsent(&self) -> bool {
        self.ask(|s| s.keyframe_unsent()).unwrap_or(false)
    }

    /// The encoder was set up for this bitrate. Returns the one to use on the path.
    pub fn set_ceiling(&self, bps: u64) -> Option<u64> {
        self.ask(|s| s.set_ceiling(bps))
    }
}

impl Drop for SessionUdp {
    fn drop(&mut self) {
        if let Some(s) = self.path.as_ref().filter(|_| self.on()).and_then(HostPath::summary) {
            log(&format!("session {}: udp: {s}", self.who));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let get = |v| UdpOptions::from_config(&crate::host::trust::HostConfig { extra: serde_json::from_value(v).unwrap(), ..Default::default() }).enabled;
        assert!(get(serde_json::json!({})));
        assert!(!get(serde_json::json!({"udp": {"enabled": false}})));
    }

    /// Both ends of a TCP connection on this computer.
    fn pair() -> (std::net::TcpStream, std::net::TcpStream) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (l.accept().unwrap().0, c)
    }

    fn session(viewer_can: bool, direct: bool, o: UdpOptions) -> SessionUdp {
        SessionUdp::new("1", &pair().0, viewer_can, direct, o, None, 0)
    }

    const TEST: UdpOptions = UdpOptions { enabled: true, loopback: true };

    fn told(t: &[Todo]) -> Vec<Control> {
        t.iter().map(|t| if let Todo::Tell(m) = t { Control::decode(m).unwrap() } else { panic!("{t:?}") }).collect()
    }

    #[test]
    fn offers_only_where_it_may() {
        for (can, direct, o) in [(false, true, TEST), (true, false, TEST), (true, true, UdpOptions { enabled: false, ..TEST }), (true, true, UdpOptions::default())] {
            let mut s = session(can, direct, o);
            assert_eq!(s.step(vec![FromViewer::Answer(5000), FromViewer::Close { epoch: 0, reason: 1 }]), []);
        }
        let mut s = session(true, true, TEST);
        offered(&mut s);
        assert_eq!(s.step(vec![]), [], "once");
    }

    /// The port in the offer.
    fn offered(s: &mut SessionUdp) -> u16 {
        let t = s.step(vec![]);
        let [Control::Offer(o)] = &told(&t)[..] else { panic!("{t:?}") };
        assert!(o.acceptable());
        o.port
    }

    #[test]
    fn it_takes_the_tcp_port_or_another_one() {
        // TCP on a number that UDP just had. Not one the system picks for TCP: those follow each other, so UDP can
        // be refused on all of them in a row. Another program can still take it in between, so try a few.
        let same = (0..20).any(|_| {
            let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let Ok(l) = std::net::TcpListener::bind(("127.0.0.1", port)) else { return false };
            let _viewer = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let mut s = SessionUdp::new("1", &l.accept().unwrap().0, true, true, TEST, None, 0);
            assert_eq!(s.route.unwrap().0.port(), port);
            offered(&mut s) == port
        });
        assert!(same, "the TCP port");

        let mut s = session(true, true, TEST);
        let local = s.route.unwrap().0;
        let _taken = std::net::UdpSocket::bind(local); // if this fails, someone else has it
        assert_ne!(offered(&mut s), local.port(), "taken");
    }

    #[test]
    fn a_declined_or_unanswered_offer_leaves_the_session_on_tcp() {
        let mut s = session(true, true, TEST);
        s.step(vec![]);
        assert_eq!(s.step(vec![FromViewer::Answer(0)]), []);
        assert!(s.path.is_none() && s.offer_at.is_none());

        let mut s = session(true, true, TEST);
        s.step(vec![]);
        s.offered = Instant::now().checked_sub(ANSWER_TIMEOUT).unwrap();
        assert_eq!(s.step(vec![]), []);
        assert!(s.path.is_none() && s.offer_at.is_none());
        // The answer comes after all.
        let t = s.step(vec![FromViewer::Answer(5000)]);
        assert!(matches!(told(&t)[..], [Control::Path(VideoPath { udp: false, epoch: 0, .. })]));
        assert_eq!(s.step(vec![FromViewer::Answer(5000)]), []);
    }

    #[test]
    fn a_path_that_ends_is_offered_again_a_few_times() {
        let mut s = session(true, true, TEST);
        let mut ids = std::collections::HashSet::new();
        for wait in [Some(10), Some(30), Some(90), None] {
            let t = s.step(vec![]);
            let Some(Control::Offer(o)) = told(&t).pop() else { panic!() };
            assert!(ids.insert(o.h2c) && ids.insert(o.c2h), "new keys");
            assert!(s.begin(1, None).is_none(), "not before it works");
            let t = s.step(vec![FromViewer::Answer(9)]);
            assert!(matches!(told(&t)[..], [Control::Path(VideoPath { udp: false, epoch: 0, .. })]), "nothing to begin on");
            let left = s.offer_at.map(|t| t.duration_since(Instant::now()).as_secs_f32().round() as u64);
            assert_eq!(left, wait);
            s.offer_at = s.offer_at.map(|_| Instant::now());
        }
        assert_eq!(s.step(vec![]), []);
    }
}

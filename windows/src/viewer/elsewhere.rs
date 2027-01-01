//! Dialing a paired computer that may be at home or anywhere else: its address first, and when that
//! takes a moment, a call through the meeting point as well (docs/design/AWAY.md). The first to connect
//! is used.
use crate::away::link::Link;
use crate::away::viewer::NoCall;
use crate::away::{settings, Carrier, NoLine};
use crate::config::Store;
use crate::net::{Auth, ConnectError, Connection, Turn};
use crate::protocol::{AwayServer, ClientMsg};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// At home, the address answers well within this, and no server hears of the connection.
const HEAD_START: Duration = Duration::from_millis(700);
const FIRST_REST: Duration = Duration::from_secs(3);
const LONGEST_REST: Duration = Duration::from_secs(30);

/// `worse` finds out about the address.
fn no_call(why: NoCall) -> ConnectError {
    ConnectError::Away { why, silent: true }
}

/// The error to show when neither way worked.
fn worse(home: ConnectError, away: ConnectError, learned: bool) -> ConnectError {
    let answered = home.slow_connection() || matches!(home, ConnectError::HostKeyChanged { .. } | ConnectError::Refused { .. } | ConnectError::HostIsV1 | ConnectError::Rejected(_));
    // A server that this computer uses, but maybe not the other one.
    let guess = !learned && matches!(away, ConnectError::Away { why: NoCall::NotThere, .. });
    if !away.is_final() && (answered || guess) {
        return home;
    }
    match away {
        ConnectError::Away { why, .. } => ConnectError::Away { why, silent: home.nobody_there() },
        other => other,
    }
}

/// Runs `home`, and `away` after `head_start` or once `home` has failed. Each on its own thread, which
/// ends by itself. `given_up` is asked all the time.
fn race<T: Send + 'static>(
    turn: Arc<Turn>,
    home: impl FnOnce() -> Result<T, ConnectError> + Send + 'static,
    away: impl FnOnce() -> Result<T, ConnectError> + Send + 'static,
    head_start: Duration,
    learned: bool,
    given_up: impl Fn() -> bool,
) -> Result<T, ConnectError> {
    let (tx, rx) = mpsc::channel();
    let run = |name: &str, tx: mpsc::Sender<_>, is_home: bool, f: Box<dyn FnOnce() -> Result<T, ConnectError> + Send>| {
        std::thread::Builder::new().name(name.into()).spawn(move || drop(tx.send((is_home, f())))).map(drop).map_err(ConnectError::Io)
    };
    run("glide-dial-home", tx.clone(), true, Box::new(home))?;
    let began = Instant::now();
    let mut away: Option<Box<dyn FnOnce() -> Result<T, ConnectError> + Send>> = Some(Box::new(away));
    let (mut home_err, mut away_err) = (None, None);
    loop {
        if given_up() {
            turn.give_up();
            return Err(Turn::too_late());
        }
        let left = head_start.saturating_sub(began.elapsed());
        if left.is_zero() || home_err.is_some() {
            if let Some(f) = away.take() {
                if let Err(e) = run("glide-dial-away", tx.clone(), false, f) {
                    away_err = Some(e);
                }
            }
        }
        if let (Some(_), Some(_)) = (&home_err, &away_err) {
            return Err(worse(home_err.take().expect("set"), away_err.take().expect("set"), learned));
        }
        let step = Duration::from_millis(50);
        match rx.recv_timeout(if left.is_zero() { step } else { left.min(step) }) {
            Ok((_, Ok(v))) => return Ok(v),
            Ok((is_home, Err(e))) => {
                if e.is_final() {
                    turn.give_up();
                    return Err(e);
                }
                *if is_home { &mut home_err } else { &mut away_err } = Some(e);
            }
            Err(_) => {}
        }
    }
}

/// The meeting point for calling the computer of `target`, and whether that computer said so itself.
/// None = there is none, or this computer's user turned it off.
fn server(store: &Mutex<Store>, target: &str, fallback: Option<&str>) -> Option<(Link, bool)> {
    let st = store.lock().unwrap();
    let own = settings::current(&st.dir.as_ref()?.join(settings::FILE));
    if own.off {
        return None;
    }
    let learned = st.config.pin_entry(target, fallback).and_then(|(_, p)| p.away.as_deref()).and_then(Link::from_other);
    learned.map(|l| (l, true)).or_else(|| own.offers().map(|l| (l, false)))
}

/// What is remembered between the attempts of one session window: a computer that is off isn't called
/// every other second.
#[derive(Default)]
pub(super) struct Elsewhere {
    link: Option<Link>,
    rest: Duration,
    next: Option<Instant>,
    last: Option<NoCall>,
}

impl Elsewhere {
    /// `home`, or `away` if that connects first or alone.
    pub fn dial(
        &mut self,
        store: &Mutex<Store>,
        allowed: bool,
        fallback: Option<&str>,
        auth: &Auth,
        hello: &ClientMsg,
        given_up: impl Fn() -> bool,
        home: impl FnOnce(&Arc<Turn>) -> Result<Connection, ConnectError> + Send + 'static,
    ) -> Result<Connection, ConnectError> {
        let turn = Arc::new(Turn::default());
        let host = auth.pinned.filter(|_| allowed && !auth.request_pairing);
        let Some((host, (link, learned))) = host.zip(server(store, &auth.target, fallback)) else { return home(&turn) };
        if self.link.as_ref() != Some(&link) {
            *self = Elsewhere { link: Some(link.clone()), ..Default::default() };
        }
        if self.next.is_some_and(|t| Instant::now() < t) {
            return home(&turn).map_err(|e| match &self.last {
                Some(why) if !e.is_final() => worse(e, no_call(why.clone()), learned),
                _ => e,
            });
        }
        let why = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        let away = {
            let (turn, auth, hello, link) = (turn.clone(), auth.clone(), hello.clone(), link.clone());
            let (why, cancel) = (why.clone(), cancel.clone());
            move || {
                let (stream, carrier) = crate::away::viewer::call(&link, &auth.identity, &host, &cancel).map_err(|e| {
                    *why.lock().unwrap() = Some(e.clone());
                    no_call(e)
                })?;
                let done = Connection::from_stream_in_turn(stream, &auth, &hello, &turn);
                match done {
                    Ok(mut conn) => {
                        conn.came_through(carrier);
                        Ok(conn)
                    }
                    Err(e) => {
                        carrier.close();
                        Err(e)
                    }
                }
            }
        };
        let g = turn.clone();
        let done = race(turn, move || home(&g), away, HEAD_START, learned, given_up);
        cancel.store(true, Ordering::SeqCst);
        match &done {
            Ok(c) => {
                if let Some(a) = c.away() {
                    log_way(&link, a);
                    end_when_off(store, a);
                }
                *self = Elsewhere::default();
            }
            Err(_) => {
                self.last = why.lock().unwrap().take();
                self.rest = match &self.last {
                    // That changes only when somebody changes the server.
                    Some(NoCall::Line(NoLine::Key | NoLine::NotOne)) => LONGEST_REST,
                    _ => (self.rest * 2).clamp(FIRST_REST, LONGEST_REST),
                };
                self.next = Some(Instant::now() + self.rest);
            }
        }
        done
    }
}

/// Turning it off or changing the server at this computer also ends a connection from away.
fn end_when_off(store: &Mutex<Store>, tunnel: &Arc<Carrier>) {
    let Some(file) = store.lock().unwrap().dir.as_ref().map(|d| d.join(settings::FILE)) else { return };
    let (tunnel, was) = (tunnel.clone(), settings::current(&file));
    let watch = move || {
        while tunnel.wait_for_the_end(Duration::from_secs(1)) {
            if settings::current(&file).ends(&was) {
                crate::viewer_log!("away: turned off or changed here; the connection from away ends");
                return tunnel.close();
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("glide-away-off".into()).spawn(watch) {
        crate::viewer_log!("away: {e}");
    }
}

fn log_way(link: &Link, a: &Carrier) {
    crate::viewer_log!("connected from away through {}{}", link.name(), if a.direct().is_some() { ", directly" } else { "" });
}

/// The host said where it can be reached from anywhere (PROTOCOL.md §3.9). Returns what to tell it: this
/// computer's own server, if a person set one here and the host has none.
pub(super) fn heard(store: &Mutex<Store>, target: &str, fallback: Option<&str>, m: &AwayServer) -> Option<AwayServer> {
    let mut st = store.lock().unwrap();
    let own = settings::current(&st.dir.as_ref()?.join(settings::FILE));
    let (learned, tell) = match m {
        AwayServer::At(l) => (Link::from_other(l), None),
        AwayServer::Off => (None, None),
        // It takes this one, so it is known from now on.
        AwayServer::None => (own.offers(), own.offers()),
    };
    let key = st.config.pin_entry(target, fallback).map(|(k, _)| k.to_string())?;
    st.update(|c| {
        if let Some(p) = c.pinned_hosts.get_mut(&key) {
            p.away = learned.map(|l| l.to_string());
        }
    });
    tell.map(|l| AwayServer::At(l.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;

    const MS: Duration = Duration::from_millis(1);

    fn refused() -> ConnectError {
        ConnectError::Io(std::io::ErrorKind::ConnectionRefused.into())
    }
    fn nobody() -> ConnectError {
        no_call(NoCall::NotThere)
    }
    /// A handshake with this end.
    fn through(turn: &Turn, end: Result<u8, ConnectError>) -> Result<u8, ConnectError> {
        turn.run(|| end)
    }
    fn go(turn: &Arc<Turn>, home: impl FnOnce() -> Result<u8, ConnectError> + Send + 'static, away: impl FnOnce() -> Result<u8, ConnectError> + Send + 'static) -> Result<u8, ConnectError> {
        race(turn.clone(), home, away, 200 * MS, true, || false)
    }

    #[test]
    fn at_home_no_server_is_asked() {
        let asked = Arc::new(AtomicBool::new(false));
        let a = asked.clone();
        let r = go(&Arc::default(), || Ok(1), move || {
            a.store(true, Ordering::SeqCst);
            Ok(2)
        });
        assert!(matches!(r, Ok(1)));
        sleep(300 * MS);
        assert!(!asked.load(Ordering::SeqCst));
    }

    #[test]
    fn away_starts_at_once_after_a_refusal_and_else_after_a_moment() {
        let t = Instant::now();
        assert!(matches!(go(&Arc::default(), || Err(refused()), || Ok(2)), Ok(2)));
        assert!(t.elapsed() < 150 * MS, "{:?}", t.elapsed());
        let t = Instant::now();
        let slow = || {
            sleep(1500 * MS);
            Err(refused())
        };
        assert!(matches!(go(&Arc::default(), slow, || Ok(2)), Ok(2)));
        assert!(t.elapsed() >= 200 * MS && t.elapsed() < 1200 * MS, "{:?}", t.elapsed());
    }

    #[test]
    fn only_one_handshake_succeeds() {
        let turn: Arc<Turn> = Arc::default();
        let (g1, g2, late) = (turn.clone(), turn.clone(), Arc::new(Mutex::new(None)));
        let l = late.clone();
        let home = move || {
            sleep(400 * MS);
            let r = through(&g1, Ok(1));
            *l.lock().unwrap() = Some(r.is_err());
            r
        };
        assert!(matches!(go(&turn, home, move || through(&g2, Ok(2))), Ok(2)));
        sleep(400 * MS);
        assert_eq!(*late.lock().unwrap(), Some(true));
        // One that fails leaves the turn to the other.
        let turn = Turn::default();
        assert!(through(&turn, Err(refused())).is_err());
        assert!(through(&turn, Ok(1)).is_ok());
    }

    #[test]
    fn what_is_said_when_both_fail() {
        let both = |h: fn() -> ConnectError, a: fn() -> ConnectError, learned| race::<u8>(Arc::default(), move || Err(h()), move || Err(a()), 200 * MS, learned, || false).unwrap_err();
        assert!(matches!(both(refused, nobody, true), ConnectError::Away { why: NoCall::NotThere, .. }));
        assert!(matches!(both(refused, nobody, false), ConnectError::Io(_)));
        let changed = || ConnectError::HostKeyChanged { pinned: [1; 32], presented: [2; 32] };
        assert!(matches!(both(changed, nobody, true), ConnectError::HostKeyChanged { .. }));
        let unknown = || ConnectError::Rejected(crate::protocol::AUTH_UNKNOWN_VIEWER);
        assert!(both(changed, unknown, true).is_unknown_viewer());
        assert!(both(unknown, nobody, true).is_unknown_viewer());
        // Whether anything answered stays known: a computer that is asleep can be woken.
        let silence = || ConnectError::Io(std::io::ErrorKind::TimedOut.into());
        for learned in [true, false] {
            assert!(both(ConnectError::slow, nobody, learned).slow_connection());
            assert!(both(silence, nobody, learned).nobody_there());
            assert!(!both(refused, nobody, learned).nobody_there());
        }
    }

    #[test]
    fn giving_up_ends_the_wait_and_what_comes_later() {
        let turn: Arc<Turn> = Arc::default();
        let g = turn.clone();
        let slow = || {
            sleep(500 * MS);
            Err(refused())
        };
        let t = Instant::now();
        assert!(race::<u8>(turn, slow, || Err(nobody()), 200 * MS, true, move || t.elapsed() > 100 * MS).is_err());
        assert!(t.elapsed() < 400 * MS);
        assert!(through(&g, Ok(1)).is_err());
    }
}

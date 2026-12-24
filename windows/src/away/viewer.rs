//! The viewer's side: calls one host through a meeting point.
use super::carrier::Carrier;
use super::keys::{random16, Pair, Status};
use super::line::{Line, NoLine, OnCall};
use super::link::Link;
use super::wire::End;
use crate::identity::Identity;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// The server gives a host 15 s.
const ANSWER: Duration = Duration::from_secs(16);

/// Why a call didn't come about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoCall {
    Line(NoLine),
    /// The computer isn't at the meeting point: off, asleep, offline, or not paired any more.
    NotThere,
    /// The server or the computer has too many calls.
    Busy,
    /// The computer takes no connections at the moment.
    NotNow,
    NoAnswer,
    Cancelled,
    Failed(String),
}

impl NoCall {
    /// The computer itself answered.
    pub fn shows_it_is_on(&self) -> bool {
        matches!(self, NoCall::NotNow)
    }
}

impl std::fmt::Display for NoCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoCall::Line(e) => e.fmt(f),
            NoCall::NotThere => write!(f, "the computer is off, asleep or offline"),
            NoCall::Busy => write!(f, "the computer or the server is busy"),
            NoCall::NotNow => write!(f, "the computer isn't taking connections right now"),
            NoCall::NoAnswer => write!(f, "the computer didn't answer"),
            NoCall::Cancelled => write!(f, "cancelled"),
            NoCall::Failed(e) => e.fmt(f),
        }
    }
}

enum Heard {
    Answer(Vec<u8>),
    End(Option<End>),
}

struct Waiting(Mutex<mpsc::Sender<Heard>>);

impl Waiting {
    fn tell(&self, h: Heard) {
        let _ = self.0.lock().unwrap_or_else(|e| e.into_inner()).send(h);
    }
}

impl OnCall for Waiting {
    fn answer(&self, sealed: &[u8]) {
        self.tell(Heard::Answer(sealed.to_vec()));
    }
    fn data(&self, _: &[u8]) {}
    fn end(&self, why: Option<End>) {
        self.tell(Heard::End(why));
    }
}

/// Closes the connection to the server unless the call came about.
struct Unless(Arc<Line>, bool);
impl Drop for Unless {
    fn drop(&mut self) {
        if !self.1 {
            self.0.close_after_the_rest();
        }
    }
}

/// Calls the computer with this key. Returns the connection for the session, which then runs as on any
/// other one, `ClientPreamble` first. Takes up to half a minute; `cancel` ends the wait.
pub fn call(link: &Link, own: &Identity, host: &[u8; 32], cancel: &AtomicBool) -> Result<(TcpStream, Arc<Carrier>), NoCall> {
    let pair = Pair::viewer(own, host).ok_or_else(|| NoCall::Failed("this computer's key can't be used".into()))?;
    let line = Line::open(link, None).map_err(NoCall::Line)?;
    let mut unless = Unless(line.clone(), false);
    let (at, n_v) = (pair.box_at(&link.origin()), random16());
    let (tx, heard) = mpsc::channel();
    let call = line.ring(&at, &pair.seal_ring(&at, &n_v), Arc::new(Waiting(Mutex::new(tx))));
    let until = Instant::now() + ANSWER;
    let n_h = loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(NoCall::Cancelled);
        }
        let left = until.saturating_duration_since(Instant::now());
        match heard.recv_timeout(left.min(Duration::from_millis(100))) {
            Ok(Heard::Answer(sealed)) => match pair.open_answer(&at, &n_v, &sealed) {
                Some((Status::Yes, n_h)) => break n_h,
                Some((Status::Busy, _)) => return Err(NoCall::Busy),
                Some((Status::NotNow, _)) => return Err(NoCall::NotNow),
                None => return Err(NoCall::Failed("the server passed on an answer that isn't the computer's".into())),
            },
            Ok(Heard::End(Some(End::Nobody))) => return Err(NoCall::NotThere),
            Ok(Heard::End(Some(End::TooMany | End::Limit))) => return Err(NoCall::Busy),
            Ok(Heard::End(Some(End::Left))) => return Err(NoCall::NoAnswer),
            Ok(Heard::End(None)) => return Err(NoCall::Line(NoLine::Network("the connection ended".into()))),
            Err(_) if left.is_zero() => return Err(NoCall::NoAnswer),
            Err(_) => {}
        }
    };
    let (app, carrier) = Carrier::start(line.clone(), call, true, &pair.tunnel(&n_v, &n_h), super::is_near(link)).map_err(|e| NoCall::Failed(e.to_string()))?;
    line.take(call, carrier.clone());
    unless.1 = true;
    Ok((app, carrier))
}

//! How a program of the user reaches the broker: the ordinary Glide for the viewer's connection, and its settings.

use super::io::{connect, owner, Conn, Stop};
use super::{is, Result, BROKER_SID, PIPE_A};
use crate::secure::agent::{Broker, Link};
use crate::secure::broker::End;
use crate::secure::outer::MAX_DATA;
use crate::secure::pipe_a::{Answer, Ask, Reader, PLACES};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::ERROR_PIPE_BUSY;
use windows::Win32::Security::Authorization::SE_KERNEL_OBJECT;

/// The broker answers at once. For *Remove* it waits for the service, which writes a file.
const ANSWER: Duration = Duration::from_secs(5);
/// How long it looks for a pipe while the broker makes room, or cuts it off everywhere.
const LOOK: Duration = Duration::from_secs(2);
const AGAIN: Duration = Duration::from_millis(20);
/// The broker has this long to take what is written.
const PATIENCE: Duration = Duration::from_secs(2);

/// A pipe of the broker, after its first answer.
pub struct Talk {
    conn: Conn,
    /// What came behind it.
    reader: Mutex<Reader>,
}

/// Asks the broker. Each session has a pipe of its own, and only the account signed in there can open it. An account
/// that is signed in twice can open both, but the broker ends the connection of a program from the other session. So
/// the right one is where it answers. Names can be anybody's while the broker isn't there: only a pipe that its account
/// owns counts, and nobody else hears the question.
pub fn ask(question: &Ask) -> Result<(Talk, Answer)> {
    let start = Instant::now();
    loop {
        let (mut busy, mut cut) = (false, false);
        for place in 1..=PLACES {
            match connect(&format!("{PIPE_A}{place}")) {
                Ok(h) if owner(&h, SE_KERNEL_OBJECT).is_ok_and(|o| o == BROKER_SID) => {
                    let (conn, mut reader) = (Conn::new(h)?, Reader::default());
                    match conn.write(&question.encode(), PATIENCE).and_then(|()| next(&conn, &mut reader, Some(ANSWER))) {
                        Ok(a) => return Ok((Talk { conn, reader: Mutex::new(reader) }, a)),
                        Err(Stop::Gone(_)) => cut = true,
                        Err(e) => return Err(format!("the broker: {e}")),
                    }
                }
                Ok(_) => {}
                // Another program of this account has just connected, and the next instance isn't there yet.
                Err(e) => busy |= is(&e, ERROR_PIPE_BUSY),
            }
        }
        // It also cuts off a program when this session has too many, or while somebody else gets the place.
        if !(busy || cut) || start.elapsed() >= LOOK {
            return Err("the broker has no pipe for this account".into());
        }
        std::thread::sleep(AGAIN);
    }
}

/// The next answer. Whose list it is, the broker knows better.
fn next(c: &Conn, r: &mut Reader, wait: Option<Duration>) -> std::result::Result<Answer, Stop> {
    let (start, mut buf) = (Instant::now(), vec![0; 65536]);
    loop {
        match r.answer("") {
            Ok(Some(a)) => return Ok(a),
            Ok(None) => {}
            // It is the broker's, so this is another version.
            Err(_) => return Ok(Answer::Closed(End::Versions)),
        }
        let n = c.read(&mut buf, wait.map(|w| w.saturating_sub(start.elapsed())))?;
        r.push(&buf[..n]);
    }
}

impl Link for Talk {
    fn read(&self) -> std::result::Result<Vec<u8>, End> {
        let mut r = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        match next(&self.conn, &mut r, None) {
            Ok(Answer::Data(d)) => Ok(d),
            Ok(Answer::Closed(why)) => Err(why),
            Ok(_) => Err(End::Protocol),
            Err(_) => Err(End::Unavailable),
        }
    }
    fn write(&self, bytes: &[u8]) -> bool {
        bytes.chunks(MAX_DATA).all(|b| self.conn.write(&Ask::Data(b.to_vec()).encode(), PATIENCE).is_ok())
    }
    fn close(&self) {
        self.conn.close();
    }
}

/// The one on this PC.
pub struct Here;

impl Broker for Here {
    fn window(&self) -> Option<bool> {
        match ask(&Ask::Status).ok()?.1 {
            Answer::List { window, .. } => Some(window),
            // There is one, but another version, or it can't read its list. The viewer hears that when it connects.
            _ => Some(false),
        }
    }
    fn carry(&self) -> std::result::Result<Arc<dyn Link>, End> {
        match ask(&Ask::Carry) {
            Ok((t, Answer::Carrying)) => Ok(Arc::new(t)),
            Ok((_, Answer::Closed(why))) => Err(why),
            Ok((_, Answer::OtherVersion(_))) => Err(End::Versions),
            Ok((_, Answer::Refused)) => Err(End::Unavailable),
            Ok(_) => Err(End::Protocol),
            Err(_) => Err(End::Unavailable),
        }
    }
}

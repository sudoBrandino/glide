//! `GlideSecureBroker`: the process between the user's programs and the service. It has its own account
//! without privileges, and a write-restricted token.

use super::io::{Access, Conn, Stop};
use super::{files, log, scm, Result, BROKER, BROKER_SID, INSTANCES, PIPE_A, PIPE_B, PIPE_CLIENT, SYSTEM_SID};
use crate::secure::broker::Session;
use crate::secure::front::{Act, Front, Pipe};
use crate::secure::pipe_a::{IN_ALL, PER_SESSION};
use crate::secure::pipe_b::{FromService, ToService, SIZE, VERSION};
use crate::secure::store::{decode_key, List, KEY_FILE_LEN, MAX_LIST};
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use x25519_dalek::StaticSecret;
use zeroize::Zeroize;

const TICK: Duration = Duration::from_millis(100);
/// The other side of a pipe has this long to take what is written.
const PATIENCE: Duration = Duration::from_secs(2);
/// Messages that wait for a program. One that takes none for so long is disconnected.
const WAITING: usize = 256;
/// A program has this long to read its last answer.
const GRACE: Duration = Duration::from_secs(1);
/// How soon it tries again to read a list that couldn't be read.
const READ_AGAIN: Duration = Duration::from_secs(1);

enum Event {
    /// The service is there and has the same version.
    Service(Arc<Conn>),
    ServiceGone,
    FromService(FromService),
    Connected { conn: Conn, session: Session, account: String },
    Bytes(Pipe, Vec<u8>),
    Gone(Pipe),
    Failed(String),
    Stop,
}

/// In the list until its thread says `Gone`, also after its last answer: only then is its place free.
struct Program {
    session: Session,
    conn: Arc<Conn>,
    /// None in it: that was the last answer.
    write: SyncSender<Option<Vec<u8>>>,
}

fn thread(name: &str, f: impl FnOnce() + Send + 'static) -> Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(f).map(drop).map_err(|e| format!("thread: {e}"))
}

fn read_key(folder: &Path) -> Result<StaticSecret> {
    let mut file = files::read(folder, files::KEY, KEY_FILE_LEN)?.ok_or("there is no key")?;
    let key = decode_key(&file);
    file.zeroize();
    let mut key = key.ok_or("the key is damaged")?;
    let secret = StaticSecret::from(key);
    key.zeroize();
    Ok(secret)
}

/// The list of allowed viewers, as the service wrote it.
struct Lists<'a> {
    folder: &'a Path,
    /// It couldn't be read. Then it is read again at this time.
    again: Option<Instant>,
    said: String,
}

impl Lists<'_> {
    /// A list that can't be read allows nobody.
    fn read(&mut self) -> List {
        let list = files::read(self.folder, files::LIST, MAX_LIST).and_then(|f| f.map_or(Ok(List::default()), |f| List::decode(&f).map_err(String::from)));
        self.again = list.is_err().then(|| Instant::now() + READ_AGAIN);
        match list {
            Ok(list) => {
                self.said.clear();
                list
            }
            Err(e) => {
                // Once for each reason.
                if e != self.said {
                    log(BROKER, &format!("The list of allowed computers can't be read, so none is allowed: {e}"));
                    self.said = e;
                }
                List::default()
            }
        }
    }
}

pub fn run() -> Result<()> {
    let folder = files::folder()?;
    // Whoever sends waits while it is full. This thread never sends to it.
    let (tell, events) = sync_channel(64);
    {
        let tell = tell.clone();
        thread("stop", move || {
            // Session changes are for the service; the broker only waits for the end.
            while !scm::wait(None, || false).stop {}
            let _ = tell.send(Event::Stop);
        })?;
    }
    {
        let tell = tell.clone();
        thread("service", move || service_link(&tell))?;
    }

    // Key and list are the service's, so nothing starts before it is there.
    let mut service = loop {
        match events.recv() {
            Ok(Event::Service(c)) => break Some(c),
            Ok(Event::Stop) | Err(_) => return Ok(()),
            Ok(_) => {}
        }
    };
    let identity = read_key(&folder)?;
    let public = crate::handshake::identity_public(&identity);
    let mut lists = Lists { folder: &folder, again: None, said: String::new() };
    let mut front = Front::new(identity, lists.read());
    front.service(true);
    // Signed-in users of this PC, and not over the network. Only the broker creates instances.
    let access = Access::new(&format!("O:{BROKER_SID}G:{BROKER_SID}D:P(D;;GA;;;NU)(A;;GA;;;{BROKER_SID})(A;;{PIPE_CLIENT:#x};;;IU)S:(ML;;NW;;;ME)"))?;
    let (first, left) = Conn::first(PIPE_A, &access, INSTANCES, BROKER_SID)?;
    if left {
        log(BROKER, "A program still has a connection to the broker that ran before.");
    }
    {
        let tell = tell.clone();
        thread("accept", move || {
            let e = accept(first, &access, &tell);
            let _ = tell.send(Event::Failed(e));
        })?;
    }

    let mut programs: HashMap<Pipe, Program> = HashMap::new();
    let (mut last, mut next_tick) = (0, Instant::now() + TICK);
    loop {
        let e = match events.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
            Ok(e) => Some(e),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Err("no more events".into()),
        };
        let now = Instant::now();
        let mut acts = match e {
            None => vec![],
            Some(Event::Stop) => {
                // Nobody keeps the name of the pipe alive.
                programs.values().for_each(|p| p.conn.next_client());
                return Ok(());
            }
            Some(Event::Failed(e)) => return Err(e),
            Some(Event::Service(c)) => {
                // Someone deleted the key, and the service made a new one: start again with it.
                if crate::handshake::identity_public(&read_key(&folder)?) != public {
                    return Err("the key has changed".into());
                }
                service = Some(c);
                front.service(true);
                front.list(lists.read(), now)
            }
            Some(Event::ServiceGone) => {
                service = None;
                front.service(false)
            }
            Some(Event::FromService(m)) => front.from_service(m, now),
            Some(Event::Connected { conn, session, account }) => {
                last += 1;
                let room = programs.len() < IN_ALL && programs.values().filter(|p| p.session == session).count() < PER_SESSION;
                if room && front.connected(last, session, &account, now) {
                    match start(conn, session, last, &tell) {
                        Ok(p) => drop(programs.insert(last, p)),
                        Err(e) => {
                            log(BROKER, &e);
                            front.gone(last);
                        }
                    }
                } else {
                    conn.next_client();
                }
                vec![]
            }
            Some(Event::Bytes(pipe, b)) => front.bytes(pipe, &b, now),
            Some(Event::Gone(pipe)) => {
                programs.remove(&pipe);
                front.gone(pipe)
            }
        };
        if now >= next_tick {
            acts.extend(front.tick(now));
            if lists.again.is_some_and(|t| now >= t) {
                acts.extend(front.list(lists.read(), now));
            }
            next_tick = now + TICK;
        }
        while !acts.is_empty() {
            acts = carry_out(acts, &mut front, &mut programs, &mut service, &mut lists);
        }
    }
}

/// It returns what follows from it.
fn carry_out(acts: Vec<Act>, front: &mut Front, programs: &mut HashMap<Pipe, Program>, service: &mut Option<Arc<Conn>>, lists: &mut Lists) -> Vec<Act> {
    let mut more = vec![];
    for a in acts {
        match a {
            Act::Write(pipe, bytes) => {
                if programs.get(&pipe).is_some_and(|p| matches!(p.write.try_send(Some(bytes)), Err(TrySendError::Full(_)))) {
                    programs[&pipe].conn.close();
                    more.extend(front.gone(pipe));
                }
            }
            Act::Close(pipe) => {
                if programs.get(&pipe).is_some_and(|p| p.write.try_send(None).is_err()) {
                    programs[&pipe].conn.close();
                }
            }
            Act::Service(m) => {
                if service.as_ref().is_some_and(|c| c.write(&m.encode(), PATIENCE).is_err()) {
                    if let Some(c) = service.take() {
                        c.close();
                    }
                    more.extend(front.service(false));
                }
            }
            Act::ReadList => more.extend(front.list(lists.read(), Instant::now())),
        }
    }
    more
}

/// Two threads for a program that connected: one reads, one writes. Both end when the pipe does.
fn start(conn: Conn, session: Session, pipe: Pipe, tell: &SyncSender<Event>) -> Result<Program> {
    let conn = Arc::new(conn);
    let (write, queue) = sync_channel(WAITING);
    let (c, tell) = (conn.clone(), tell.clone());
    thread("read", move || {
        let mut buf = vec![0u8; 16384];
        loop {
            match c.read(&mut buf, None) {
                Ok(n) => {
                    if tell.send(Event::Bytes(pipe, buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) => break c.hang_up(if e == Stop::Closed { GRACE } else { Duration::ZERO }),
            }
        }
        let _ = tell.send(Event::Gone(pipe));
    })?;
    let c = conn.clone();
    if let Err(e) = thread("write", move || writer(&c, &queue)) {
        conn.close();
        return Err(e);
    }
    Ok(Program { session, conn, write })
}

fn writer(c: &Conn, queue: &Receiver<Option<Vec<u8>>>) {
    while let Ok(Some(b)) = queue.recv() {
        if c.write(&b, PATIENCE).is_err() {
            break;
        }
    }
    // The reading thread ends the connection.
    c.close();
}

/// Never returns while everything is well.
fn accept(first: Conn, access: &Access, tell: &SyncSender<Event>) -> String {
    let mut conn = first;
    loop {
        if conn.accept().is_err() {
            conn.next_client();
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        // Without a token that can be read, nobody can say whose program it is.
        let Ok((account, session)) = conn.client() else {
            conn.next_client();
            continue;
        };
        // One instance always stays here. As long as there is one, nobody else can take the name.
        match Conn::serve(PIPE_A, access, INSTANCES, false) {
            Ok(next) => {
                let conn = std::mem::replace(&mut conn, next);
                if tell.send(Event::Connected { conn, session, account }).is_err() {
                    return "no more events".into();
                }
            }
            Err(_) => conn.next_client(),
        }
    }
}

/// Keeps the connection to the service, and tries again when it is gone.
fn service_link(tell: &SyncSender<Event>) {
    let mut said = String::new();
    loop {
        match connect_service() {
            Ok(conn) => {
                said.clear();
                let conn = Arc::new(conn);
                if tell.send(Event::Service(conn.clone())).is_err() {
                    return;
                }
                let mut buf = [0u8; SIZE];
                while conn.read_exact(&mut buf, None).is_ok() {
                    let Ok(m) = FromService::decode(&buf) else { break };
                    if tell.send(Event::FromService(m)).is_err() {
                        return;
                    }
                }
                if tell.send(Event::ServiceGone).is_err() {
                    return;
                }
            }
            // Once for each reason.
            Err(e) if e != said => {
                log(BROKER, &format!("No connection to the service: {e}"));
                said = e;
            }
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn connect_service() -> Result<Conn> {
    let conn = Conn::open(PIPE_B, SYSTEM_SID)?;
    conn.write(&ToService::Hello { version: VERSION }.encode(), PATIENCE).map_err(|e| e.to_string())?;
    let mut buf = [0u8; SIZE];
    conn.read_exact(&mut buf, Some(PATIENCE)).map_err(|e| e.to_string())?;
    match FromService::decode(&buf) {
        Ok(FromService::Hello { version: VERSION }) => Ok(conn),
        Ok(FromService::Hello { version }) => Err(format!("it has version {version}, not {VERSION}")),
        _ => Err("unexpected first message".into()),
    }
}

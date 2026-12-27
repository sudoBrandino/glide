//! `GlideSecureBroker`: the process between the user's programs and the service. It has its own account
//! without privileges, and a write-restricted token.

use super::encode::{self, Done, Work};
use super::io::{Access, Conn, Name, Stop, INSTANCES};
use super::{files, log, scm, tick, Result, BROKER, BROKER_SID, PIPE_A, PIPE_B, PIPE_CLIENT, SYSTEM_SID};
use crate::secure::broker::Session;
use crate::secure::front::{Act, Front, Pipe};
use crate::secure::pipe_a::{PER_SESSION, PLACES};
use crate::secure::pipe_b::{FromService, Tick, ToService, SIZE, VERSION};
use crate::secure::store::{decode_key, List, KEY_FILE_LEN, MAX_LIST};
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use x25519_dalek::StaticSecret;
use zeroize::{Zeroize, Zeroizing};

const TICK: Duration = Duration::from_millis(100);
/// The other side of a pipe has this long to take what is written.
const PATIENCE: Duration = Duration::from_secs(2);
/// Messages that wait for a program. One that takes none for so long is disconnected.
const WAITING: usize = 256;
/// A program has this long to read its last answer.
const GRACE: Duration = Duration::from_secs(1);
/// After its last answer was given out, everything that still waits for a program has this long.
const LAST: Duration = Duration::from_secs(3);
/// How soon it tries again to read a list that couldn't be read.
const READ_AGAIN: Duration = Duration::from_secs(1);

enum Event {
    /// The service is there and has the same version.
    Service(Arc<Conn>),
    ServiceGone,
    FromService(FromService),
    Connected { place: usize, conn: Arc<Conn>, session: Session, account: String },
    /// Nobody waits for programs at this place any more.
    Shut(usize),
    Bytes(Pipe, Vec<u8>),
    Gone(Pipe),
    Encoder(Done),
    Failed(String),
    Stop,
}

/// In the list until its thread says `Gone`, also after its last answer: only then is its place free.
struct Program {
    place: usize,
    session: Session,
    conn: Arc<Conn>,
    /// None in it: that was the last answer.
    write: SyncSender<Option<Vec<u8>>>,
    /// Then the connection ends, whatever it hasn't read yet: its place can be another account's next.
    until: Option<Instant>,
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
    /// None: it can't be read, and allows nobody.
    fn read(&mut self) -> Option<List> {
        let list = files::read(self.folder, files::LIST, MAX_LIST).and_then(|f| f.map_or(Ok(List::default()), |f| List::decode(&f).map_err(String::from)));
        self.again = list.is_err().then(|| Instant::now() + READ_AGAIN);
        match list {
            Ok(list) => {
                self.said.clear();
                Some(list)
            }
            Err(e) => {
                // Once for each reason.
                if e != self.said {
                    log(BROKER, &format!("The list of allowed computers can't be read, so none is allowed: {e}"));
                    self.said = e;
                }
                None
            }
        }
    }
}

/// One of the pipes for the user's programs (`front` says for whom). The name is the broker's while it runs.
struct Place {
    pipe: String,
    name: Name,
    door: Option<Arc<Door>>,
}

/// What waits for the next program, or None when nobody should come any more.
struct Door(Mutex<Option<Arc<Conn>>>);

/// Who may use a place: programs of this account, on this PC, and not from a sandbox. Only the broker creates
/// instances. None: nobody.
fn access(account: Option<&str>) -> Result<Access> {
    let who = account.map_or(String::new(), |a| format!("(A;;{PIPE_CLIENT:#x};;;{a})"));
    Access::new(&format!("O:{BROKER_SID}G:{BROKER_SID}D:P(D;;GA;;;NU)(A;;GA;;;{BROKER_SID}){who}S:(ML;;NW;;;ME)"))
}

impl Place {
    /// All of them. Another program can have taken a name before the broker started: then the feature works
    /// at the other places.
    fn all() -> Result<Vec<Place>> {
        let (nobody, mut places) = (access(None)?, vec![]);
        for n in 1..=PLACES {
            let pipe = format!("{PIPE_A}{n}");
            match Name::take(&pipe, &nobody) {
                Ok(name) => places.push(Place { pipe, name, door: None }),
                Err(e) => log(BROKER, &e),
            }
        }
        if places.is_empty() { Err("other programs have the names of all its pipes".into()) } else { Ok(places) }
    }

    fn open(&mut self, place: usize, account: &str, tell: &SyncSender<Event>) -> Result<()> {
        let access = access(Some(account))?;
        let door = Arc::new(Door(Mutex::new(Some(Arc::new(Conn::serve(&self.pipe, &access, INSTANCES, false)?)))));
        self.name.allow(&access)?;
        self.door = Some(door.clone());
        let (pipe, tell) = (self.pipe.clone(), tell.clone());
        thread("accept", move || {
            let end = door.accept(&pipe, &access, |conn, session, account| tell.send(Event::Connected { place, conn, session, account }).is_ok());
            let _ = tell.send(end.map_or_else(Event::Failed, |_| Event::Shut(place)));
        })
    }

    /// Nobody gets in from here on.
    fn shut(&mut self) -> Result<()> {
        self.name.allow(&access(None)?)?;
        if let Some(waiting) = self.door.take().and_then(|d| d.lock().take()) {
            waiting.close();
        }
        Ok(())
    }
}

impl Door {
    fn lock(&self) -> MutexGuard<'_, Option<Arc<Conn>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ok when it is shut.
    fn accept(&self, pipe: &str, access: &Access, mut came: impl FnMut(Arc<Conn>, Session, String) -> bool) -> Result<()> {
        loop {
            let Some(conn) = self.lock().clone() else { return Ok(()) };
            let there = conn.accept();
            // The next one, unless it was shut meanwhile. Then this program came too late.
            match &mut *self.lock() {
                Some(next) => *next = Arc::new(Conn::serve(pipe, access, INSTANCES, false)?),
                None => {
                    conn.next_client();
                    return Ok(());
                }
            }
            // Without a token that can be read, nobody can say whose program it is.
            match there.map_err(|e| e.to_string()).and_then(|_| conn.client()) {
                Ok((account, session)) => {
                    if !came(conn, session, account) {
                        return Ok(());
                    }
                }
                Err(_) => conn.next_client(),
            }
        }
    }
}

/// So long the service has to limit this one's rights again, before Windows starts it again.
const LIMITED: Duration = Duration::from_secs(2);

/// Whether this process can write only where the broker may. The installer sets that, and the service again if it was lost.
fn is_restricted() -> Result<bool> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::{GetTokenInformation, TokenRestrictedSids, TOKEN_GROUPS, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let (mut token, mut len) = (HANDLE::default(), 0);
    // u64 for the alignment.
    let mut buf = vec![0u64; 1024];
    // SAFETY: this process, valid out pointers, and the buffer has the size that is passed. Afterwards it begins with the structure.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|e| format!("own token: {e}"))?;
        let token = super::io::Handle(token);
        GetTokenInformation(token.0, TokenRestrictedSids, Some(buf.as_mut_ptr().cast()), 8192, &mut len).map_err(|e| format!("own token: {e}"))?;
        Ok((*buf.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount > 0)
    }
}

pub fn run() -> Result<()> {
    if !is_restricted()? {
        // Nothing is open yet, and nothing is while it waits.
        return if scm::wait(Some(Instant::now() + LIMITED), || false).stop { Ok(()) } else { Err("it has more rights than it should. It starts again without them".into()) };
    }
    let folder = files::folder()?;
    // First of all, before other programs can take the names. Nobody gets in yet.
    let mut places = Place::all()?;
    super::io::close_to_others()?;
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
    let mut front = Front::new(identity, lists.read(), places.len());

    let pictures = {
        let tell = tell.clone();
        encode::start(move |d| tell.send(Event::Encoder(d)).is_ok(), |e| log(BROKER, e))?
    };

    let mut programs: HashMap<Pipe, Program> = HashMap::new();
    // Places that wait for the last program to go.
    let mut closing = vec![];
    let (mut last, mut next_tick) = (0, Instant::now() + TICK);
    loop {
        let e = match events.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
            Ok(e) => Some(e),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Err("no more events".into()),
        };
        // The same moment on both clocks: input is checked at `now`, and from then on its age counts.
        let (now, at) = (Instant::now(), tick());
        let mut acts = match e {
            None => vec![],
            Some(Event::Stop) => return Ok(()),
            Some(Event::Failed(e)) => return Err(e),
            Some(Event::Service(c)) => {
                // Someone deleted the key, and the service made a new one: start again with it.
                if crate::handshake::identity_public(&read_key(&folder)?) != public {
                    return Err("the key has changed".into());
                }
                service = Some(c);
                front.list(lists.read(), now)
            }
            Some(Event::ServiceGone) => {
                service = None;
                front.service_gone()
            }
            Some(Event::FromService(m)) => front.from_service(m, now, at),
            Some(Event::Connected { place, conn, session, account }) => {
                last += 1;
                let room = programs.values().filter(|p| p.session == session).count() < PER_SESSION;
                if room && front.connected(last, place, session, &account, now) {
                    match start(conn, place, session, last, &tell) {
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
            Some(Event::Encoder(Done::Copied(p))) => front.copied(p),
            Some(Event::Encoder(Done::Encoded(p, whole, data))) => front.encoded(p, whole, data, now),
            Some(Event::Encoder(Done::Nothing(session))) => front.not_encoded(session),
            Some(Event::Bytes(pipe, b)) => front.bytes(pipe, &b, now),
            Some(Event::Gone(pipe)) => {
                programs.remove(&pipe);
                front.gone(pipe)
            }
            Some(Event::Shut(place)) => {
                closing.push(place);
                vec![]
            }
        };
        closing.retain(|place| {
            let last = programs.values().any(|p| p.place == *place);
            if !last {
                acts.extend(front.shut(*place));
            }
            last
        });
        if now >= next_tick {
            acts.extend(front.tick(now));
            programs.values().filter(|p| p.until.is_some_and(|t| now >= t)).for_each(|p| p.conn.close());
            if lists.again.is_some_and(|t| now >= t) {
                acts.extend(front.list(lists.read(), now));
            }
            next_tick = now + TICK;
        }
        while !acts.is_empty() {
            // First the places: whatever fails there ends the broker, and Windows starts it again.
            for a in &acts {
                match a {
                    Act::Open { place, account } => places[*place].open(*place, account, &tell)?,
                    Act::Shut(place) => places[*place].shut()?,
                    Act::Memory { session, handle } => drop(pictures.send(Work::Memory { session: *session, handle: *handle })),
                    Act::Encode(p, whole) => drop(pictures.send(Work::Encode(*p, *whole))),
                    Act::Keyframe { session, watch, prompt } => drop(pictures.send(Work::Keyframe { session: *session, watch: *watch, prompt: *prompt })),
                    _ => {}
                }
            }
            acts = carry_out(acts, at, &mut front, &mut programs, &mut service, &mut lists);
        }
    }
}

/// It returns what follows from it.
fn carry_out(acts: Vec<Act>, at: Tick, front: &mut Front, programs: &mut HashMap<Pipe, Program>, service: &mut Option<Arc<Conn>>, lists: &mut Lists) -> Vec<Act> {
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
                if let Some(p) = programs.get_mut(&pipe) {
                    p.until = Some(Instant::now() + LAST);
                    if p.write.try_send(None).is_err() {
                        p.conn.close();
                    }
                }
            }
            Act::Service(m) => {
                if service.as_ref().is_some_and(|c| c.write(&*Zeroizing::new(m.clone().sent(at).encode()), PATIENCE).is_err()) {
                    if let Some(c) = service.take() {
                        c.close();
                    }
                    more.extend(front.service_gone());
                }
            }
            Act::ReadList => more.extend(front.list(lists.read(), Instant::now())),
            // Done above.
            Act::Open { .. } | Act::Shut(_) | Act::Memory { .. } | Act::Encode(..) | Act::Keyframe { .. } => {}
        }
    }
    more
}

/// Two threads for a program that connected: one reads, one writes. Both end when the pipe does.
fn start(conn: Arc<Conn>, place: usize, session: Session, pipe: Pipe, tell: &SyncSender<Event>) -> Result<Program> {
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
    Ok(Program { place, session, conn, write, until: None })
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

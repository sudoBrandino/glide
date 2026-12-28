//! `GlideSecure`, the service that runs as SYSTEM. It serves one client, the broker, and reads nothing
//! but messages of one fixed size from it.

use super::io::{Access, Conn, Name, Stop, INSTANCES};
use super::start::{lock, past_the_clock, Helper};
use super::{files, log, record, scm, tick, wts, Result, BROKER_SID, PIPE_B, PIPE_C, SERVICE, SERVICE_SID};
use crate::secure::again::Do;
use crate::secure::helper::View;
use crate::secure::pipe_b::{FromService, ToService, SIZE, VERSION};
use crate::secure::hands::Left;
use crate::secure::redraw::Slow;
use crate::secure::rights;
use crate::secure::pipe_c::{self, FromWindow, ToWindow};
use crate::secure::pipe_h::{FromHelper, ToHelper};
use crate::secure::service::{patiently, Kept, Restart, Service, LOOK_EVERY};
use crate::secure::wire::Input;
use crate::secure::store::{decode_key, encode_key, List, KEY_FILE_LEN, MAX_LIST};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use zeroize::{Zeroize, Zeroizing};

/// The broker has this long for its first message, and to take all that the service has to say at once.
const PATIENCE: Duration = Duration::from_secs(2);
/// Messages that wait for the service. The broker waits when there are more.
const WAITING: usize = 16;
/// So often it tries to get the name of the set-up window's pipe, and how long it waits before each try. A service that has just
/// stopped says so to Windows before its process is gone, and until then that has the name. The set-up window waits longer.
const NAME_TRIES: (u32, Duration) = (100, Duration::from_millis(100));
/// How soon it tries again to write the list: each time after twice as long, up to the second.
const SAVE_AGAIN: (Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(10));
/// At least so long between two looks, whatever the broker says.
const LOOK_AGAIN: Duration = Duration::from_millis(50);
/// How often it asks who is signed in. Windows' notices come on top.
const ASK_WHO: Duration = Duration::from_secs(5);
/// And how soon again when Windows gave no answer.
const ASK_AGAIN: Duration = Duration::from_secs(1);
/// When the service stops, the helper has so long to clear up and end.
const LAST_WORDS: Duration = Duration::from_millis(1500);
/// So long it tries to lock what a computer has unlocked, when it stops. `scm::report` tells Windows that it can take this
/// long, and `scm::STOPS` has room for it.
const LAST_LOCK: Duration = Duration::from_secs(4);
/// The first try alone usually takes 0.2 s.
const LOCK_AGAIN: Duration = Duration::from_secs(1);
/// A helper that hasn't ended after so long is stuck in Windows. Then the event log says why no other one starts.
const STUCK: Duration = Duration::from_secs(10);
/// So many different reasons why the helper stopped go to the event log, each of them once.
const REASONS: usize = 16;
/// So often it looks for the broker before it turns a set-up window away, and how long it waits before each look. The window has
/// often just started both, and a broker that came too early tries again after a second.
const BROKER_TRIES: (u32, Duration) = (100, Duration::from_millis(50));
/// The set-up window has this long to read the last message.
const GRACE: Duration = Duration::from_secs(1);

/// A helper that was told to end, by its number.
struct Ending {
    n: u32,
    /// When the event log gets a line about it. None: it has one.
    late: Option<Instant>,
}

impl Ending {
    fn new(n: u32) -> Ending {
        Ending { n, late: Some(Instant::now() + STUCK) }
    }
}

/// The folder that the list is kept in. One write at a time, and none after `save_last`: an older list that
/// was still waiting for its turn would bring a viewer back.
struct Disk(Mutex<Option<PathBuf>>);

impl Disk {
    fn save(&self, list: &List) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).as_deref().is_some_and(|folder| save(folder, list))
    }

    fn save_last(&self, list: &List) {
        if let Some(folder) = self.0.lock().unwrap_or_else(PoisonError::into_inner).take() {
            save(&folder, list);
        }
    }
}

fn save(folder: &Path, list: &List) -> bool {
    match files::write(folder, files::LIST, &list.encode()) {
        Ok(()) => true,
        Err(e) => {
            log(SERVICE, &format!("The list of allowed computers couldn't be saved: {e}"));
            false
        }
    }
}

enum Event {
    Connected,
    Message(ToService),
    Gone,
    /// The list was written, or couldn't be.
    Written(bool),
    /// This session couldn't be locked, and was disconnected.
    Disconnected(u32),
    /// From the helper with this number. None: it is gone.
    Helper(u32, Option<FromHelper>),
    /// An administrator's set-up window connected: its session, and whose it is.
    WindowOpened(Arc<Conn>, u32, String),
    Window(FromWindow),
    WindowGone,
}

/// Between the threads that read the pipe and write the list, and the service.
#[derive(Default)]
struct Inbox {
    events: Mutex<VecDeque<Event>>,
    taken: Condvar,
    /// The broker is connected, and `Connected` is on its way or was taken.
    broker: AtomicBool,
}

impl Inbox {
    /// Waits while there are too many.
    fn push(&self, e: Event) {
        let mut q = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        while q.len() >= WAITING {
            q = self.taken.wait(q).unwrap_or_else(PoisonError::into_inner);
        }
        q.push_back(e);
        drop(q);
        scm::wake();
    }
    fn take(&self) -> VecDeque<Event> {
        let q = std::mem::take(&mut *self.events.lock().unwrap_or_else(PoisonError::into_inner));
        self.taken.notify_all();
        q
    }
    fn is_empty(&self) -> bool {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }
}

/// The broker's key is made once, at the first start.
fn prepare(folder: &Path) -> Result<List> {
    files::prepare(folder)?;
    match files::read(folder, files::KEY, KEY_FILE_LEN)? {
        Some(mut file) => {
            let good = decode_key(&file).map(|mut k| k.zeroize()).is_some();
            file.zeroize();
            // Never replaced silently: the Macs know the PC by it.
            if !good {
                return Err(format!("{} is damaged", files::KEY));
            }
        }
        None => {
            let mut key = [0u8; 32];
            getrandom::fill(&mut key).map_err(|e| format!("random numbers: {e}"))?;
            let mut file = encode_key(&key);
            let written = files::write(folder, files::KEY, &file);
            key.zeroize();
            file.zeroize();
            written?;
        }
    }
    let Some(file) = files::read(folder, files::LIST, MAX_LIST)? else { return Ok(List::default()) };
    // Not taken for an empty list: the next save would lose what someone may still want to see.
    List::decode(&file).map_err(|e| format!("{} is damaged: {e}", files::LIST))
}

pub fn run() -> Result<()> {
    // Before anything that can take its time: a broker without its limits waits for this.
    let again = scm::start_again();
    let limited = scm::limit().map_err(|e| format!("Whether the rights of Glide's services are limited couldn't be checked: {e}"));
    // For the next process that is set now. This one has what Windows gave it when it started.
    let limited = limited.and_then(|()| {
        let own = super::io::own_token().and_then(|t| rights::service().limits(SERVICE_SID, &t));
        own.map_err(|e| format!("Windows had lost what limits its rights, for example after an update that failed: {e}. It starts again with them"))
    });
    // Also if there is nothing to say yet: older lines are in it.
    super::log_is_closed();
    if let Err(e) = again {
        log(SERVICE, &format!("Windows won't start Glide's services again if they crash: {e}"));
    }
    // Nothing is open yet, and nothing is while this one, or the next broker, has more rights than it should.
    limited?;
    let folder = files::folder()?;
    let list = prepare(&folder)?;
    let kept = wts::kept_notes().unwrap_or_else(|e| {
        log(SERVICE, &format!("What has to be locked again couldn't be read: {e}"));
        BTreeMap::new()
    });
    let mut service = Service::new(list, &kept, tick());
    let mut kept = Kept::new(kept);
    let keep = |kept: &mut Kept, service: &Service| {
        if let Some(e) = kept.keep(service.notes(), tick(), |n| wts::keep_notes(n).map_err(|e| e.to_string())) {
            log(SERVICE, &format!("What has to be locked again couldn't be kept: {e}"));
        }
    };
    let disk = Arc::new(Disk(Mutex::new(Some(folder))));
    // SYSTEM is the owner explicitly: otherwise it would be the administrators. The broker checks it.
    let access = Access::new(&format!("O:SYG:SYD:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;{:#x};;;{BROKER_SID})", super::PIPE_CLIENT))?;
    // The one instance is never closed, so the name can't be taken while the service runs.
    let pipe = Arc::new(Conn::serve(PIPE_B, &access, 1, true)?);
    let inbox = Arc::new(Inbox::default());
    {
        let (pipe, inbox) = (pipe.clone(), inbox.clone());
        std::thread::Builder::new().name("pipe".into()).spawn(move || serve(&pipe, &inbox)).map_err(|e| format!("thread: {e}"))?;
    }
    {
        let inbox = inbox.clone();
        // Elevated administrators only: in the token of an administrator's ordinary programs, that group only forbids.
        let access = Access::new(&format!("O:SYG:SYD:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;{:#x};;;BA)S:(ML;;NRNWNX;;;HI)", super::PIPE_CLIENT))?;
        // The name can't be taken while the service runs. If another program has it already, everything but set-up works.
        let mut first = Some(Name::take(PIPE_C, &access));
        let run = move || {
            // Each try is as strict as the first one: the pipe is this service's own from its first instance on, or there is none.
            let once = || first.take().unwrap_or_else(|| Name::take(PIPE_C, &access));
            match patiently(NAME_TRIES.0, || std::thread::sleep(NAME_TRIES.1), once) {
                Ok(name) => serve_windows(&name, &access, &inbox),
                Err(e) => log(SERVICE, &format!("No computer can be allowed until this service starts again: {e}")),
            }
        };
        std::thread::Builder::new().name("setup".into()).spawn(run).map_err(|e| format!("thread: {e}"))?;
    }
    // Aside: a disk that hangs mustn't keep the service from looking at the screen.
    let (to_disk, lists) = sync_channel::<List>(1);
    {
        let (disk, inbox) = (disk.clone(), inbox.clone());
        let write = move || lists.iter().for_each(|l| inbox.push(Event::Written(disk.save(&l))));
        std::thread::Builder::new().name("disk".into()).spawn(write).map_err(|e| format!("thread: {e}"))?;
    }

    let (mut next_look, mut last_look) = (Instant::now(), None::<Instant>);
    let (mut next_save, mut save_again) = (Instant::now(), SAVE_AGAIN.0);
    let (mut broker, mut next_who) = (false, Instant::now());
    let (mut helper, mut helpers, mut restart, mut said) = (None::<Helper>, 0u32, Restart::default(), BTreeSet::new());
    // The number of the helper that is ending. The next one starts after it: only then is it known what is in the field.
    let mut ending = None::<Ending>;
    let mut window = None::<Arc<Conn>>;
    let mut stopped = |why: String| {
        if said.len() < REASONS && !said.contains(&why) {
            log(SERVICE, &format!("The helper {why}"));
            said.insert(why);
        }
    };
    loop {
        let look = service.looks().then_some(next_look);
        let save = service.unsaved().then_some(next_save);
        // Without a broker nobody waits for the answer, but a session that has gone needs no lock.
        let ask = broker || look.is_some();
        let who = ask.then_some(next_who);
        let note = kept.due(&service.notes()).map(|t| Instant::now() + Duration::from_millis(t.saturating_sub(tick())));
        let late = ending.as_ref().and_then(|e| e.late);
        let told = scm::wait(look.into_iter().chain(save).chain(who).chain(note).chain(late).min(), || !inbox.is_empty());
        if told.stop {
            // The last chance for a removal that isn't in the file yet.
            if let Some(list) = service.last_write() {
                disk.save_last(list);
            }
            // Nothing that was typed stays in a field.
            if helper.is_some() {
                let (last, _) = service.helper_ends();
                let_go(helper.take(), Some(last));
                ending = Some(Ending::new(helpers));
            }
            // What a computer has unlocked doesn't stay open: after a removal nobody would lock it any more. A password that was
            // sent off just now can still unlock it.
            let began = Instant::now();
            let (mut tries, mut disconnected) = (BTreeMap::<u32, (u32, Instant)>::new(), BTreeSet::new());
            let open = loop {
                for e in inbox.take() {
                    match e {
                        Event::Helper(_, Some(FromHelper::Left(why))) => still_there(why),
                        Event::Helper(m, Some(FromHelper::Clean { n, clean, seen, prompt_pid })) if ending.as_ref().is_some_and(|e| e.n == m) => service.last_word(n, clean, seen, prompt_pid),
                        Event::Helper(n, None) if ending.as_ref().is_some_and(|e| e.n == n) => ending = None,
                        Event::Disconnected(session) => {
                            if disconnected.insert(session) {
                                log(SERVICE, "A session that a computer had unlocked through Glide couldn't be locked, so it was disconnected before this service stopped. Whoever wants it back has to sign in.");
                            }
                        }
                        _ => {}
                    }
                }
                let screen = wts::at_the_screen();
                for session in service.to_lock(screen) {
                    if let Some(seen) = wts::lock_state(session) {
                        service.lock_state(session, seen, tick());
                    }
                }
                let open = service.stopping(&disconnected, screen);
                for session in &open {
                    let (n, last) = tries.entry(*session).or_insert((0, Instant::now()));
                    if *n == 0 || last.elapsed() >= LOCK_AGAIN {
                        (*n, *last) = (*n + 1, Instant::now());
                        let (session, inbox, what) = (*session, inbox.clone(), if *n == 1 { Do::Lock } else { Do::LockOrDisconnect });
                        let _ = std::thread::Builder::new().name("lock".into()).spawn(move || lock_again(session, what, &inbox));
                    }
                }
                let locks = !open.is_empty() || service.on_its_way(tick());
                if (ending.is_none() || began.elapsed() >= LAST_WORDS) && (!locks || began.elapsed() >= LAST_LOCK) {
                    break open;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            for session in open {
                log(SERVICE, &format!("Session {session} couldn't be locked before this service stopped. When it starts again, it locks it."));
            }
            keep(&mut kept, &service);
            service.last_log().iter().for_each(|l| record(SERVICE, l));
            pipe.close();
            return Ok(());
        }
        let (mut say, mut soon) = (vec![], false);
        // First what Windows says: the screen isn't the desktop from here on.
        for (session, notice) in told.notices {
            say.extend(service.notice(session, notice, tick()));
            (soon, next_who) = (true, Instant::now());
        }
        for e in inbox.take() {
            match e {
                Event::Connected => {
                    broker = true;
                    service.broker_gone();
                    // Its pictures go to one process of the broker.
                    if helper.is_some() {
                        let_go(helper.take(), Some(service.helper_ends().0));
                        ending = Some(Ending::new(helpers));
                    }
                    say.clear();
                    say.push(FromService::Hello { version: VERSION });
                    next_who = Instant::now();
                }
                Event::Gone => {
                    broker = false;
                    service.broker_gone();
                    say.clear();
                }
                Event::Message(m) => {
                    soon |= matches!(m, ToService::Viewer { .. });
                    soon |= matches!(m, ToService::ShowSignIn { .. } | ToService::Input { input: Input::SecureAttention, .. });
                    say.extend(service.from_broker(m, tick()));
                }
                // Also from one that is ending.
                Event::Helper(_, Some(FromHelper::Left(why))) => still_there(why),
                Event::Helper(_, Some(FromHelper::Slow(s))) => slow(s),
                Event::Helper(n, m) if ending.as_ref().is_some_and(|e| e.n == n) => match m {
                    Some(FromHelper::Clean { n, clean, seen, prompt_pid }) => service.last_word(n, clean, seen, prompt_pid),
                    Some(_) => {}
                    None => ending = None,
                },
                // One that was replaced can still have said something.
                Event::Helper(n, _) if n != helpers || helper.is_none() => {}
                Event::Helper(_, Some(FromHelper::Stopped(why))) => stopped(format!("stopped: {why}")),
                Event::Helper(_, None) => {
                    helper = None;
                    say.extend(service.helper_gone());
                    restart.failed(tick());
                    soon = true;
                }
                Event::Helper(_, Some(m)) => {
                    let before = helper.as_ref().and_then(|h| service.view(h.session));
                    say.extend(service.from_helper(m, tick()));
                    let now = helper.as_ref().and_then(|h| service.view(h.session));
                    // For how long it has been elsewhere is no news.
                    let same = before == now || matches!((before, now), (Some(View::Elsewhere { .. }), Some(View::Elsewhere { .. })));
                    soon |= !same;
                }
                Event::Disconnected(_) => service.disconnected(tick()),
                Event::WindowOpened(conn, session, by) => {
                    let name = wts::name(session).unwrap_or_default();
                    say.extend(service.window_opens(session, &by, &name, &wts::facts(session, None), wts::policy(), broker, tick()));
                    window = Some(conn);
                }
                Event::Window(m) => say.extend(service.from_window(m, tick())),
                Event::WindowGone => {
                    window = None;
                    say.extend(service.window_gone());
                    service.take_to_window();
                }
                Event::Written(ok) => {
                    let news = service.written(ok, tick());
                    // A broker that asks for more removals doesn't make it faster.
                    (next_save, save_again) = if ok { (Instant::now(), SAVE_AGAIN.0) } else { (Instant::now() + save_again, (save_again * 2).min(SAVE_AGAIN.1)) };
                    // A new broker reads the file anyway, and hears "hello" first.
                    if broker {
                        say.extend(news);
                    }
                }
            }
        }
        // Before the next question to Windows, which can take its time: a locked screen mustn't wait for it.
        send(&pipe, &mut say);
        if ask && Instant::now() >= next_who {
            let news = service.signed_in(wts::signed_in(), wts::at_the_screen(), tick());
            say.extend(news.into_iter().filter(|_| broker));
            for session in service.left_over() {
                service.looked_aside(session, &wts::facts(session, None));
            }
            next_who = Instant::now() + if service.unanswered() { ASK_AGAIN } else { ASK_WHO };
        }
        send(&pipe, &mut say);
        if soon {
            next_look = last_look.map_or(Instant::now(), |t| next_look.min(t + LOOK_AGAIN));
        }
        if Instant::now() >= next_look {
            let seconds = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            for session in service.sessions() {
                let began = tick();
                let named = service.view(session).and_then(|v| if let View::Open { program, pid, .. } = v { Some((program, pid)) } else { None });
                let (facts, policy) = (wts::facts(session, named), wts::policy());
                let mut says = service.look(session, &facts, policy, (began, tick()), seconds);
                if let Some(how) = service.past_the_clock(session, &facts, &mut says, tick()) {
                    // Aside: it waits for the program that it starts.
                    let press = move || {
                        if let Err(e) = past_the_clock(session, how) {
                            log(SERVICE, &format!("The sign-in field couldn't be brought up: {e}"));
                        }
                    };
                    std::thread::Builder::new().name("clock".into()).spawn(press).map_err(|e| format!("thread: {e}"))?;
                }
                say.extend(says);
            }
            send(&pipe, &mut say);
            if let Some(session) = service.window() {
                say.extend(service.look_at_window(&wts::facts(session, None), wts::policy(), tick()));
            }
            send(&pipe, &mut say);
            for session in service.to_lock(wts::at_the_screen()) {
                if let Some(seen) = wts::lock_state(session) {
                    service.lock_state(session, seen, tick());
                }
            }
            for (session, what) in service.lock_now(tick()) {
                let inbox = inbox.clone();
                // Aside: it waits for the program that it starts.
                std::thread::Builder::new().name("lock".into()).spawn(move || lock_again(session, what, &inbox)).map_err(|e| format!("thread: {e}"))?;
            }
            last_look = Some(Instant::now());
            next_look = Instant::now() + LOOK_EVERY;
        }
        tell_window(&mut window, service.take_to_window());
        // Before the helper gets the input that this is about.
        keep(&mut kept, &service);
        service.take_log().iter().for_each(|l| record(SERVICE, l));
        if let Some(e) = ending.as_mut().filter(|e| e.late.is_some_and(|t| Instant::now() >= t)) {
            e.late = None;
            log(SERVICE, "A helper that was told to end is still running. Until it ends, or the PC restarts, no computer can see or use the lock screen and administrator prompts here through Glide.");
        }
        let need = service.needs_helper();
        if service.helper_hangs(tick()) {
            stopped("didn't answer".into());
            let_go(helper.take(), None);
            ending = Some(Ending::new(helpers));
            say.extend(service.helper_gone());
            restart.failed(tick());
        } else if let Some(h) = helper.as_ref().filter(|h| need != Some(h.session)) {
            if service.view(h.session).is_some() {
                restart.done();
            }
            let (last, news) = service.helper_ends();
            let_go(helper.take(), Some(last));
            ending = Some(Ending::new(helpers));
            say.extend(news);
        }
        if let (Some(session), None, None, true) = (need, &helper, &ending, restart.may(tick())) {
            restart.began(tick());
            helpers = helpers.wrapping_add(1);
            let (n, inbox) = (helpers, inbox.clone());
            match Helper::start(session, move |m| inbox.push(Event::Helper(n, m))).and_then(|h| Ok((h.share()?, h))) {
                Ok((handle, h)) => {
                    service.helper_started(session, tick());
                    say.push(FromService::Memory { session, handle });
                    send(&pipe, &mut say);
                    helper = Some(h);
                }
                // Until one starts, the screen is unknown.
                Err(e) => {
                    stopped(format!("couldn't be started: {e}"));
                    restart.failed(tick());
                }
            }
        }
        let orders = service.take_to_helper();
        if helper.as_ref().is_some_and(|h| !orders.into_iter().all(|m| h.tell(m))) {
            let_go(helper.take(), None);
            ending = Some(Ending::new(helpers));
            say.extend(service.helper_gone());
            restart.failed(tick());
        }
        send(&pipe, &mut say);
        if Instant::now() >= next_save {
            // There is room: this is the only write.
            if let Some(list) = service.write() {
                to_disk.send(list).map_err(|_| "the thread for the disk has ended")?;
            }
        }
    }
}

/// Something that was typed through Glide couldn't be taken back.
fn still_there(why: Left) {
    let why = match why {
        Left::SomebodyIsThere => "somebody was using the PC's own keyboard or mouse, and it could have been theirs",
        Left::DidntWork => "Windows didn't let Glide clear it",
    };
    log(SERVICE, &format!("What a computer had typed through Glide without sending it may still be in the field: {why}."));
}

/// The next computer waits until Windows has drawn the empty password field.
fn slow(s: Slow) {
    log(SERVICE, &match s {
        Slow::Waiting(s) => format!("A computer has been waiting for {s} s for Windows to draw the password field again. It sees the screen after that."),
        Slow::Took(s) => format!("Windows took {s} s to draw the password field again. The waiting computer sees the screen now."),
    });
}

/// Ends the helper. `last`: it is told, and has a moment to clear up. Aside, because the service has to go on looking.
/// After its last words comes the event that it has ended.
fn let_go(helper: Option<Helper>, last: Option<ToHelper>) {
    if let Some(h) = helper {
        // Without a thread it is ended at once.
        let _ = std::thread::Builder::new().name("end".into()).spawn(move || h.end(last));
    }
}

fn lock_again(session: u32, what: Do, inbox: &Inbox) {
    if what == Do::LockOrDisconnect && !wts::automatic_sign_in() {
        match wts::disconnect(session) {
            Ok(()) => return inbox.push(Event::Disconnected(session)),
            Err(e) => log(SERVICE, &format!("Session {session} couldn't be disconnected: {e}")),
        }
    }
    if let Err(e) = lock(session) {
        log(SERVICE, &format!("Session {session} couldn't be locked: {e}"));
    }
}

/// A broker that doesn't take a message is as good as gone: it would go on with an old screen.
fn send(pipe: &Conn, say: &mut Vec<FromService>) {
    if say.is_empty() {
        return;
    }
    let all: Vec<u8> = say.drain(..).flat_map(|m| m.encode()).collect();
    if pipe.write(&all, PATIENCE).is_err() {
        pipe.next_client();
    }
}

/// After the last message it hangs up.
fn tell_window(window: &mut Option<Arc<Conn>>, say: Vec<ToWindow>) {
    let Some(conn) = window.clone() else { return };
    for m in say {
        let last = matches!(m, ToWindow::Done { .. } | ToWindow::Closed(_));
        if conn.write(&m.encode(), PATIENCE).is_err() || last {
            // Its thread reads the end, and says that the window has gone.
            conn.close();
            *window = None;
            return;
        }
    }
}

/// One set-up window after the other.
fn serve_windows(_name: &Name, access: &Access, inbox: &Inbox) {
    loop {
        let conn = match Conn::serve(PIPE_C, access, INSTANCES, false) {
            Ok(c) => Arc::new(c),
            Err(e) => return log(SERVICE, &format!("No set-up window can connect any more: {e}")),
        };
        if conn.accept().is_err() {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut buf = [0u8; SIZE];
        let mut read = |wait| conn.read_exact(&mut buf, wait).ok().and_then(|_| FromWindow::decode(&buf).ok());
        match (conn.client(), read(Some(PATIENCE))) {
            (Ok((by, session)), Some(FromWindow::Hello { version: pipe_c::VERSION })) => {
                let hello = ToWindow::Hello { version: pipe_c::VERSION };
                if conn.write(&hello.encode(), PATIENCE).is_ok() {
                    // Without one it hears that all the same. Not for a window that has gone: the next one waits for this thread.
                    let over = || inbox.broker.load(Ordering::SeqCst) || conn.is_gone();
                    let _ = patiently(BROKER_TRIES.0, || std::thread::sleep(BROKER_TRIES.1), || over().then_some(()).ok_or(()));
                    if !conn.is_gone() {
                        inbox.push(Event::WindowOpened(conn.clone(), session, by));
                        while let Some(m) = read(None) {
                            inbox.push(Event::Window(m));
                        }
                        inbox.push(Event::WindowGone);
                    }
                }
            }
            // It learns ours.
            (Ok(_), Some(_)) => drop(conn.write(&ToWindow::Hello { version: pipe_c::VERSION }.encode(), PATIENCE)),
            (Err(e), _) => log(SERVICE, &format!("Refused a set-up window: {e}")),
            _ => {}
        }
        conn.hang_up(GRACE);
    }
}

/// One broker after the other.
fn serve(pipe: &Conn, inbox: &Inbox) {
    loop {
        match pipe.accept() {
            Ok(()) => {}
            Err(Stop::Closed) => return,
            Err(_) => {
                pipe.next_client();
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        }
        // The access list lets nobody else in but SYSTEM. This is the second check.
        match pipe.client() {
            Ok((sid, _)) if sid == BROKER_SID => {
                if let Err(e) = messages(pipe, inbox) {
                    log(SERVICE, &format!("The connection to the broker ended: {e}"));
                }
                inbox.broker.store(false, Ordering::SeqCst);
                inbox.push(Event::Gone);
                // What was meant for this broker must not reach the next one.
                while !inbox.is_empty() {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Ok((sid, _)) => log(SERVICE, &format!("Refused a connection from {sid}")),
            Err(e) => log(SERVICE, &format!("Refused a connection: {e}")),
        }
        pipe.next_client();
    }
}

/// Ok: the broker went away.
fn messages(pipe: &Conn, inbox: &Inbox) -> Result<()> {
    let mut buf = Zeroizing::new([0u8; SIZE]);
    let mut read = |wait| {
        let m = pipe.read_exact(&mut *buf, wait).map(|_| ToService::decode(&buf));
        buf.zeroize();
        m
    };
    match read(Some(PATIENCE)) {
        Ok(Ok(ToService::Hello { version: VERSION })) => {}
        Ok(Ok(ToService::Hello { version })) => {
            // It learns ours and stays away.
            let _ = pipe.write(&FromService::Hello { version: VERSION }.encode(), PATIENCE);
            std::thread::sleep(PATIENCE);
            return Err(format!("it has version {version}, not {VERSION}"));
        }
        Ok(_) => return Err("unexpected first message".into()),
        Err(e) => return Err(e.to_string()),
    }
    inbox.push(Event::Connected);
    inbox.broker.store(true, Ordering::SeqCst);
    loop {
        match read(None) {
            Ok(Ok(ToService::Hello { .. })) => return Err("a second hello".into()),
            Ok(Ok(m)) => inbox.push(Event::Message(m)),
            Ok(Err(e)) => return Err(e.0.into()),
            Err(_) => return Ok(()),
        }
    }
}

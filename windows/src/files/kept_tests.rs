//! Going on after a lost connection (docs/PROTOCOL.md §6.9): a viewer and the sessions of a host, whose
//! connection breaks at a chosen place.

use super::kept::{Kept, Who, KEEP_FOR, LOST};
use super::*;
use crate::protocol::{ClientMsg, HostMsg};

const HOST: Who = Who { key: [7; 32], user: None };
const VIEWER: Who = Who { key: [9; 32], user: None };
const CAPS: u32 = FILE_CAPS_RECEIVE | FILE_CAPS_SEND | FILE_CAPS_RESUME;
const BIG: usize = 3 << 20;

/// What breaks the connection: this many bytes of file data went over, or everything but the word that
/// all arrived.
#[derive(Clone, Copy, PartialEq)]
enum Break {
    Never,
    After(u64),
    BeforeDone,
}

#[derive(Default)]
struct Line {
    down: AtomicBool,
    data: AtomicU64,
}

struct Rig {
    dir: PathBuf,
    viewer: Service,
    said: mpsc::Receiver<Notice>,
    host_said: (mpsc::Sender<Notice>, mpsc::Receiver<Notice>),
    kept: Kept,
    locked: Arc<AtomicBool>,
}

struct Session {
    host: Service,
    line: Arc<Line>,
}

impl Rig {
    fn new(name: &str) -> Rig {
        Rig::keeping(name, KEEP_FOR)
    }

    fn keeping(name: &str, keep_for: Duration) -> Rig {
        let dir = std::env::temp_dir().join(format!("glide-kept-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for d in ["viewer", "host", "from/folder"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        let (tx, said) = mpsc::channel();
        let viewer = Service::start_with(config(&dir.join("viewer"), false), Kept::for_at_most(keep_for), move |n| drop(tx.send(n)));
        Rig { viewer, said, host_said: mpsc::channel(), kept: Kept::for_at_most(keep_for), locked: Arc::default(), dir }
    }

    /// Three files, one of them empty and one big, and what they are called.
    fn files(&self) -> Vec<PathBuf> {
        let from = self.dir.join("from");
        fs::write(from.join("first.bin"), data(300_000, 1)).unwrap();
        fs::write(from.join("folder/big.bin"), data(BIG, 2)).unwrap();
        fs::write(from.join("folder/empty"), "").unwrap();
        vec![from.join("first.bin"), from.join("folder")]
    }

    fn arrived(&self, at: &str) -> bool {
        let d = self.dir.join(at);
        let same = |n: &str| fs::read(d.join(n)).ok() == fs::read(self.dir.join("from").join(n)).ok();
        let names = |d: &Path| fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect::<std::collections::BTreeSet<_>>();
        names(&d) == ["first.bin", "folder"].map(String::from).into() && same("first.bin") && same("folder/big.bin") && same("folder/empty")
    }

    fn half_files(&self, at: &str) -> usize {
        fs::read_dir(self.dir.join(at).join(STAGING_DIR)).map_or(0, |d| d.count())
    }

    fn connect(&self, cut: Break) -> Session {
        self.connect_as(cut, CAPS, HOST)
    }

    fn connect_as(&self, cut: Break, caps: u32, host_is: Who) -> Session {
        self.connect_with(cut, caps, host_is, true)
    }

    /// `on`: the host sends and receives files.
    fn connect_with(&self, cut: Break, caps: u32, host_is: Who, on: bool) -> Session {
        let tx = self.host_said.0.clone();
        let cfg = ServiceConfig { receive: on, ..config(&self.dir.join("host"), true) };
        let host = Service::start_with(cfg, self.kept.clone(), move |n| drop(tx.send(n)));
        let locked = self.locked.clone();
        host.set_locked(Arc::new(move || locked.load(Ordering::SeqCst)));
        let line = Arc::new(Line::default());
        host.connected_to(wire(&line, cut, self.viewer.clone(), true), None, Some(VIEWER));
        host.set_peer_caps(if on { FILE_CAPS_RECEIVE } else { 0 }, Limits::default());
        self.viewer.connected_to(wire(&line, cut, host.clone(), false), None, Some(host_is));
        self.viewer.on_message(FileMsg::Caps { flags: caps, max_total_bytes: 8 << 30, max_files: 10_000 });
        Session { host, line }
    }

    /// Waits until the line broke, and tells both ends.
    fn lose(&self, s: Session) {
        eventually("the line breaks", || s.line.down.load(Ordering::SeqCst));
        self.hang_up(s, true);
    }

    fn hang_up(&self, s: Session, lost: bool) {
        s.line.down.store(true, Ordering::SeqCst);
        if lost {
            self.viewer.lost();
            s.host.lost();
        } else {
            self.viewer.disconnected();
            s.host.disconnected();
        }
        s.host.settle(Duration::from_secs(10));
        s.host.stop();
    }

    fn send(&self, s: &Session, to_host: bool) {
        if to_host {
            self.viewer.send_paths(self.files());
        } else {
            let locked = self.locked.clone();
            s.host.send_copied(self.files(), Arc::new(move || locked.load(Ordering::SeqCst)));
        }
    }

    fn says(&self, what: &str, f: impl Fn(&Notice) -> bool) -> Notice {
        next(&self.said, what, f)
    }

    fn done(&self, to_host: bool) {
        self.says("done", |n| matches!(n, Notice::Sent { files: 3, .. } if to_host) || matches!(n, Notice::Received { files: 3, .. } if !to_host));
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.viewer.disconnected();
        self.viewer.settle(Duration::from_secs(5));
        self.viewer.stop();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn next(rx: &mpsc::Receiver<Notice>, what: &str, f: impl Fn(&Notice) -> bool) -> Notice {
    let end = Instant::now() + Duration::from_secs(20);
    let mut seen = Vec::new();
    loop {
        match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(n) if f(&n) => return n,
            Ok(n) => seen.push(n),
            Err(_) => panic!("{what} never came, only {seen:?}"),
        }
    }
}

fn eventually(what: &str, cond: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn config(dir: &Path, host_role: bool) -> ServiceConfig {
    ServiceConfig { download_dir: dir.into(), limits: Limits::default(), receive: true, mark: |_, _| Ok(()), host_role }
}

fn data(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i / 7) as u8 ^ (i >> 11) as u8 ^ seed).collect()
}

/// One direction of the connection, through the real encoding.
fn wire(line: &Arc<Line>, cut: Break, to: Service, from_host: bool) -> SendFn {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let l = line.clone();
    std::thread::spawn(move || {
        for bytes in rx {
            if l.down.load(Ordering::SeqCst) {
                return;
            }
            let m = if from_host {
                let HostMsg::File(m) = HostMsg::decode(bytes).unwrap() else { unreachable!() };
                m
            } else {
                let ClientMsg::File(m) = ClientMsg::decode(&bytes).unwrap() else { unreachable!() };
                m
            };
            to.on_message(m);
        }
    });
    let (tx, line) = (Mutex::new(tx), line.clone());
    Arc::new(move |m: &FileMsg, _| {
        let gone = || io::Error::from(io::ErrorKind::BrokenPipe);
        let at = match m {
            FileMsg::Chunk { data, .. } => line.data.fetch_add(data.len() as u64, Ordering::SeqCst) + data.len() as u64,
            _ => 0,
        };
        let breaks = match cut {
            Break::Never => false,
            Break::After(n) => at > n,
            Break::BeforeDone => matches!(m, FileMsg::Done { .. }),
        };
        if breaks {
            line.down.store(true, Ordering::SeqCst);
        }
        if line.down.load(Ordering::SeqCst) {
            return Err(gone());
        }
        tx.lock().unwrap().send(m.encode()).map_err(|_| gone())
    })
}

#[test]
fn a_transfer_goes_on_where_it_was() {
    let total = (300_000 + BIG) as u64;
    for to_host in [true, false] {
        // In the first file, right before the second, in the middle of the second.
        for (i, cut) in [100_000, 300_000, 2_000_000].into_iter().enumerate() {
            let r = Rig::new(&format!("on-{to_host}-{i}"));
            let at = if to_host { "host" } else { "viewer" };
            let s = r.connect(Break::After(cut));
            r.send(&s, to_host);
            r.lose(s);
            r.says("paused", |n| *n == Notice::Paused);
            assert!(!r.arrived(at));
            let s = r.connect(Break::Never);
            r.says("goes on", |n| matches!(n, Notice::GoesOn { incoming, files: 3, .. } if *incoming != to_host));
            r.done(to_host);
            eventually("everything is there", || r.arrived(at));
            // What had arrived isn't sent again, but for what was on its way.
            let again = s.line.data.load(Ordering::SeqCst);
            assert!(again <= total - cut + 2 * FILE_SEND_WINDOW, "{to_host} {cut}: {again} of {total}");
            assert!(!r.viewer.busy() && !r.kept.any());
            r.hang_up(s, false);
        }
    }
}

#[test]
fn resumed_progress_uses_what_the_receiver_has() {
    let r = Rig::new("resume-progress");
    let s = r.connect(Break::After(0)); // the first chunk was sent but never reached the receiver
    r.send(&s, true);
    r.lose(s);
    assert!(r.viewer.progress().is_empty());

    let (tx, rx) = mpsc::channel();
    r.viewer.connected_to(Arc::new(move |m, _| tx.send(m.clone()).map_err(|_| io::ErrorKind::BrokenPipe.into())), None, Some(HOST));
    r.viewer.on_message(FileMsg::Caps { flags: CAPS, max_total_bytes: 8 << 30, max_files: 10_000 });
    let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let FileMsg::Resume { id, .. } = next() else { panic!("expected resume") };
    assert!(r.viewer.progress().is_empty(), "still waiting for the confirmed position");
    r.viewer.on_message(FileMsg::ResumeAt { id, status: status::OK, detail: String::new(), index: 0, offset: 0 });
    assert!(matches!(next(), FileMsg::Chunk { offset: 0, .. }));
    assert_eq!(r.viewer.progress()[0].done, 0);
    r.viewer.on_message(FileMsg::Ack { id, bytes: 100 });
    assert_eq!(r.viewer.progress()[0].done, 100);
    assert!(!progress_line(&r.viewer.progress(), "the Mac").unwrap().contains("/s"));
}

#[test]
fn it_can_be_lost_again_and_again() {
    for to_host in [true, false] {
        let r = Rig::new(&format!("again-{to_host}"));
        let s = r.connect(Break::After(400_000));
        r.send(&s, to_host);
        r.lose(s);
        for _ in 0..3 {
            let s = r.connect(Break::After(700_000));
            r.lose(s);
        }
        let s = r.connect(Break::Never);
        r.done(to_host);
        eventually("everything is there", || r.arrived(if to_host { "host" } else { "viewer" }));
        r.hang_up(s, false);
    }
}

#[test]
fn only_the_word_that_it_arrived_was_lost() {
    let r = Rig::new("done");
    let s = r.connect(Break::BeforeDone);
    r.send(&s, true);
    r.lose(s);
    assert!(r.arrived("host"));
    let s = r.connect(Break::Never);
    r.done(true);
    assert_eq!(s.line.data.load(Ordering::SeqCst), 0);
    assert!(r.arrived("host"));
    r.hang_up(s, false);
}

/// Its numbers start again, so the same file can have the number that it had before.
#[test]
fn a_viewer_that_was_started_again() {
    let mut r = Rig::new("restarted");
    let s = r.connect(Break::Never);
    r.send(&s, true);
    r.done(true);
    r.hang_up(s, true);
    let (tx, said) = mpsc::channel();
    r.viewer.stop();
    r.viewer = Service::start(config(&r.dir.join("viewer"), false), move |n| drop(tx.send(n)));
    r.said = said;
    let s = r.connect(Break::After(2_000_000));
    r.viewer.send_paths(r.files());
    r.lose(s);
    let s = r.connect(Break::Never);
    r.done(true);
    assert!(s.line.data.load(Ordering::SeqCst) > 0, "the second copy goes on");
    eventually("it is there", || r.dir.join("host/folder (2)/big.bin").exists());
    r.hang_up(s, false);
}

#[test]
fn a_locked_host_keeps_its_files_until_it_is_unlocked() {
    let r = Rig::new("locked");
    let s = r.connect(Break::After(2_000_000));
    r.send(&s, false);
    r.lose(s);
    r.locked.store(true, Ordering::SeqCst);
    let s = r.connect(Break::Never);
    r.says("why it waits", |n| *n == Notice::Info(LOCKED.into()));
    std::thread::sleep(ASK_AGAIN * 5);
    assert_eq!(s.line.data.load(Ordering::SeqCst), 0, "a locked host sends nothing");
    assert_eq!(r.half_files("viewer"), 1);
    assert!(r.viewer.busy());
    // The connection may go meanwhile, too.
    r.hang_up(s, true);
    let s = r.connect(Break::Never);
    r.locked.store(false, Ordering::SeqCst);
    r.done(false);
    eventually("everything is there", || r.arrived("viewer"));
    r.hang_up(s, false);
}

/// Going on is a new request, so what is allowed now counts.
#[test]
fn what_was_turned_off_meanwhile_does_not_go_on() {
    for to_host in [true, false] {
        let r = Rig::new(&format!("off-{to_host}"));
        let s = r.connect(Break::After(2_000_000));
        r.send(&s, to_host);
        r.lose(s);
        let s = r.connect_with(Break::Never, CAPS, HOST, false);
        r.says("it is over", |n| *n == Notice::Failed(LOST.into()));
        eventually("nothing is kept", || r.half_files("viewer") + r.half_files("host") == 0 && !r.kept.any() && !r.viewer.busy());
        assert_eq!(s.line.data.load(Ordering::SeqCst), 0);
        // Nor when it is on again.
        r.hang_up(s, true);
        let s = r.connect(Break::Never);
        std::thread::sleep(ASK_AGAIN * 3);
        assert_eq!(s.line.data.load(Ordering::SeqCst), 0);
        r.hang_up(s, false);
    }
}

#[test]
fn an_unpaired_computer_leaves_no_half_file() {
    for to_host in [true, false] {
        let r = Rig::new(&format!("unpaired-{to_host}"));
        let paired = Arc::new(AtomicBool::new(true));
        let p = paired.clone();
        r.kept.only_for(move |w| *w != VIEWER || p.load(Ordering::SeqCst));
        let s = r.connect(Break::After(2_000_000));
        r.send(&s, to_host);
        r.lose(s);
        std::thread::sleep(Duration::from_millis(1200));
        assert!(r.kept.any(), "a paired one may come back");
        assert_eq!(r.half_files("host"), to_host as usize);
        paired.store(false, Ordering::SeqCst);
        eventually("nothing is kept for it", || !r.kept.any() && r.half_files("host") == 0);
    }
}

#[test]
fn a_host_that_forgot_ends_it() {
    for to_host in [true, false] {
        let mut r = Rig::new(&format!("forgot-{to_host}"));
        let s = r.connect(Break::After(2_000_000));
        r.send(&s, to_host);
        r.lose(s);
        r.kept.forget(None);
        r.kept = Kept::default(); // it was started again
        let s = r.connect(Break::Never);
        r.says("it is over", |n| *n == Notice::Failed(LOST.into()));
        eventually("the half file is gone", || r.half_files("viewer") + r.half_files("host") == 0);
        assert!(!r.viewer.busy());
        // New ones work as ever.
        r.send(&s, to_host);
        r.says("done", |n| matches!(n, Notice::Sent { .. } | Notice::Received { .. }));
        r.hang_up(s, false);
    }
}

#[test]
fn an_older_host_is_never_asked() {
    for to_host in [true, false] {
        let r = Rig::new(&format!("older-{to_host}"));
        let s = r.connect_as(Break::After(2_000_000), CAPS & !FILE_CAPS_RESUME, HOST);
        r.send(&s, to_host);
        r.lose(s);
        r.says("it is over", |n| *n == Notice::Failed(LOST.into()));
        if !to_host {
            eventually("the half file is gone", || r.half_files("viewer") == 0);
        }
        // It got older in between: the viewer gives up what it kept.
        let r = Rig::new(&format!("downgraded-{to_host}"));
        let s = r.connect(Break::After(2_000_000));
        r.send(&s, to_host);
        r.lose(s);
        let s = r.connect_as(Break::Never, CAPS & !FILE_CAPS_RESUME, HOST);
        r.says("it is over", |n| *n == Notice::Failed(LOST.into()));
        r.hang_up(s, false);
    }
}

#[test]
fn another_computer_gets_nothing_of_it() {
    let r = Rig::new("other");
    let s = r.connect(Break::After(2_000_000));
    r.viewer.send_paths(r.files());
    r.viewer.send_paths(vec![r.dir.join("from/first.bin")]); // waits its turn
    r.lose(s);
    let other = Who { key: [8; 32], user: None };
    let s = r.connect_as(Break::Never, CAPS, other);
    r.says("what waited is dropped", |n| *n == Notice::Failed(LOST.into()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(s.line.data.load(Ordering::SeqCst), 0);
    r.hang_up(s, true);
    // It isn't lost for the computer it was for.
    let s = r.connect(Break::Never);
    r.done(true);
    r.hang_up(s, false);
    // The same viewer in a managed session, or with another user, is another one.
    let as_user = |u: &str| Who { user: Some(u.into()), ..VIEWER };
    assert!(as_user("a") != VIEWER && as_user("a") != as_user("b"));
}

#[test]
fn a_file_that_changed_meanwhile_does_not_go_on() {
    for to_host in [true, false] {
        let r = Rig::new(&format!("changed-{to_host}"));
        let s = r.connect(Break::After(2_000_000));
        r.send(&s, to_host);
        r.lose(s);
        // As long as before.
        fs::write(r.dir.join("from/folder/big.bin"), data(BIG, 3)).unwrap();
        let later = SystemTime::now() + Duration::from_secs(5);
        File::options().write(true).open(r.dir.join("from/folder/big.bin")).unwrap().set_modified(later).unwrap();
        let s = r.connect(Break::Never);
        r.says("it failed", |n| matches!(n, Notice::Failed(_)));
        eventually("the half file is gone", || r.half_files("viewer") + r.half_files("host") == 0);
        assert!(!r.dir.join("host/folder").exists() && !r.dir.join("viewer/folder").exists());
        r.hang_up(s, false);
    }
}

#[test]
fn what_the_user_ends_does_not_come_back() {
    for to_host in [true, false] {
        for cancel in [true, false] {
            let r = Rig::new(&format!("ended-{to_host}-{cancel}"));
            let s = r.connect(Break::After(2_000_000));
            r.send(&s, to_host);
            r.lose(s);
            assert!(r.viewer.busy());
            if cancel {
                assert!(r.viewer.cancel_all());
            } else {
                r.viewer.disconnected();
                r.says("it is over", |n| *n == Notice::Failed(LOST.into()));
            }
            eventually("nothing waits", || !r.viewer.busy() && r.half_files("viewer") == 0);
            let s = r.connect(Break::Never);
            // The next one to the host ends what it kept.
            r.viewer.send_paths(vec![r.dir.join("from/first.bin")]);
            r.says("sent", |n| matches!(n, Notice::Sent { files: 1, .. }));
            assert_eq!(r.half_files("host"), 0);
            assert_eq!(s.line.data.load(Ordering::SeqCst), 300_000);
            r.hang_up(s, false);
        }
    }
}

#[test]
fn a_host_that_ends_the_session_keeps_nothing() {
    let r = Rig::new("host-ends");
    let s = r.connect(Break::After(2_000_000));
    r.send(&s, true);
    eventually("the line breaks", || s.line.down.load(Ordering::SeqCst));
    r.viewer.lost();
    s.host.disconnected();
    s.host.settle(Duration::from_secs(10));
    s.host.stop();
    eventually("nothing is kept", || !r.kept.any() && r.half_files("host") == 0);
}

#[test]
fn it_waits_only_so_long() {
    for to_host in [true, false] {
        let r = Rig::keeping(&format!("late-{to_host}"), Duration::from_millis(300));
        let s = r.connect(Break::After(2_000_000));
        r.send(&s, to_host);
        r.lose(s);
        r.says("it is over", |n| *n == Notice::Failed(LOST.into()));
        eventually("nothing is kept", || !r.viewer.busy() && !r.kept.any() && r.half_files("viewer") + r.half_files("host") == 0);
    }
}

#[test]
fn what_waited_in_the_queue_goes_on_too() {
    let r = Rig::new("queue");
    let s = r.connect(Break::After(2_000_000));
    r.viewer.send_paths(r.files());
    fs::write(r.dir.join("from/second.txt"), "second").unwrap();
    r.viewer.send_paths(vec![r.dir.join("from/second.txt")]);
    r.lose(s);
    let s = r.connect(Break::Never);
    r.done(true);
    r.says("the second", |n| matches!(n, Notice::Sent { files: 1, bytes: 6 }));
    assert_eq!(fs::read(r.dir.join("host/second.txt")).unwrap(), b"second");
    r.hang_up(s, false);
}

#[test]
fn each_connection_records_what_went_over_in_it() {
    for to_host in [true, false] {
        let r = Rig::new(&format!("audit-{to_host}"));
        let s = r.connect(Break::After(2_000_000));
        r.send(&s, to_host);
        r.lose(s);
        let s = r.connect(Break::Never);
        r.done(to_host);
        r.hang_up(s, false);
        let of = |rx: &mpsc::Receiver<Notice>| -> Vec<(u32, u64, bool)> {
            rx.try_iter().filter_map(|n| if let Notice::Audit { what, .. } = n { Some((what.files, what.bytes, what.partial)) } else { None }).collect()
        };
        let host = of(&r.host_said.1);
        let whole: Vec<_> = host.iter().filter(|w| !w.2).copied().collect();
        assert_eq!(whole, [(1, 300_000, false), (2, BIG as u64, false)], "{host:?}");
        // The half one counts too, on the side that gave it away.
        assert_eq!(host.iter().filter(|w| w.2).count(), usize::from(!to_host), "{host:?}");
    }
}

#[test]
fn leftovers_are_swept_later_than_anything_waits() {
    assert!(STALE_PART_AGE > KEEP_FOR);
}

#[test]
fn a_position_that_cannot_be() {
    let dir = std::env::temp_dir().join(format!("glide-kept-position-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for (n, len) in [("a", 10), ("b", 20)] {
        fs::write(dir.join(n), data(len, 0)).unwrap();
    }
    let mut og = Outgoing::new(1, collect(&[dir.join("a"), dir.join("b")], &Limits::default()).unwrap());
    assert!(!og.go_on(0, 1), "nothing was sent yet");
    while !matches!(og.next_msg().unwrap(), Some(FileMsg::Chunk { index: 1, .. })) {}
    for (index, offset) in [(0, 11), (1, 21), (2, 0), (2, 1), (3, 0), (u32::MAX, 0), (0, u64::MAX)] {
        assert!(!og.go_on(index, offset), "{index} {offset}");
    }
    assert!(og.go_on(1, 5) && og.sent == 15);
    let Some(FileMsg::Chunk { index: 1, offset: 5, data: rest, .. }) = og.next_msg().unwrap() else { panic!() };
    assert_eq!(rest, data(20, 0)[5..]);
    assert!(matches!(og.next_msg().unwrap(), Some(FileMsg::End { index: 1, sha256, .. }) if sha256 == <[u8; 32]>::from(Sha256::digest(data(20, 0)))));
    fs::remove_dir_all(&dir).unwrap();
}

/// Files from another program are only sent to the computer they were dropped for, and their folder goes.
#[test]
fn what_was_fetched_goes_to_the_right_computer() {
    let r = Rig::new("fetched");
    let fetch = |id: u64| {
        let mut s = crate::drops::Store::new(Limits::default()).unwrap();
        let mail = crate::drops::Virtual { index: 0, path: vec!["mail".into()], is_dir: false, size: None, mtime_ms: None };
        s.written(&mail, |p| fs::write(p, "Hello").map_err(|e| e.to_string())).unwrap();
        let (paths, folder) = s.finish();
        let at = paths[0].clone();
        r.viewer.fetched(id, Ok((paths, folder)));
        at
    };
    let there = |n: u32| r.dir.join("host").join(if n == 1 { "mail".into() } else { format!("mail ({n})") }).exists();
    let refused = |what: &str| r.says(what, |n| matches!(n, Notice::Failed(m) if m.starts_with("Not connected")));

    let s = r.connect(Break::Never);
    let at = fetch(r.viewer.fetching());
    r.says("sent", |n| matches!(n, Notice::Sent { .. }));
    eventually("it is there, and gone here", || there(1) && !at.exists());

    // Cancelled while the program still writes.
    let id = r.viewer.fetching();
    assert!(r.viewer.busy() && r.viewer.cancel_all() && !r.viewer.busy());
    assert!(!fetch(id).exists());

    // The same computer is back meanwhile.
    let id = r.viewer.fetching();
    r.hang_up(s, true);
    let s = r.connect(Break::Never);
    fetch(id);
    r.says("sent", |n| matches!(n, Notice::Sent { .. }));

    // Another one is connected now.
    let id = r.viewer.fetching();
    r.hang_up(s, true);
    let s = r.connect_as(Break::Never, CAPS, Who { key: [8; 32], user: None });
    assert!(!fetch(id).exists());
    refused("another computer");

    // The user ended that session and started another.
    let id = r.viewer.fetching();
    r.hang_up(s, false);
    let s = r.connect(Break::Never);
    assert!(!fetch(id).exists());
    refused("a new session");
    std::thread::sleep(Duration::from_millis(100));
    assert!(there(2) && !there(3));
    r.hang_up(s, false);
}

#[test]
fn lists_of_copied_files_are_kept_for_a_few_and_not_for_long() {
    let dir = std::env::temp_dir().join(format!("glide-kept-lists-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a"), "a").unwrap();
    // A list that somebody has read, as the connection is lost.
    let rest = |keep: Duration| {
        let (tx, rx) = mpsc::channel();
        let c = crate::copied::Copied::start(crate::paste::End::Viewer, Limits::default(), Arc::new(move |m: &FileMsg, _| { let _ = tx.send(m.clone()); Ok(()) }), || false, |_| {}).unwrap();
        c.announce(vec![dir.join("a")]);
        c.on_message(FileMsg::ClipList { clip: 1 });
        while !matches!(rx.recv().unwrap(), FileMsg::ClipListing { status: 0, .. }) {}
        c.lost(Duration::from_secs(10), keep).unwrap()
    };
    let who = |n| Who { key: [n; 32], user: None };
    let long = Duration::from_secs(60);
    let there = |k: &Kept, n| k.take_pastes(&who(n)).until().is_some();

    let k = Kept::for_at_most(long);
    assert_eq!((k.pastes_for(), Kept::default().pastes_for()), (long, kept::PASTES_FOR));
    (0..5).for_each(|n| k.put_pastes(who(n), rest(long), k.forgotten()));
    assert!(!k.any(), "nothing that a person waits for");
    assert_eq!([0, 1, 4].map(|n| there(&k, n)), [false, true, true]);
    assert!(!there(&k, 1), "once");
    k.put_pastes(who(2), Default::default(), k.forgotten());
    assert!(!there(&k, 2), "nothing was left the second time");
    assert_eq!(k.forget(Some(&who(3))), Vec::<u32>::new());
    assert!(!there(&k, 3));
    // Cancelled while they were collected.
    let since = k.forgotten();
    k.forget(None);
    k.put_pastes(who(3), rest(long), since);
    assert!(!there(&k, 3));

    let left = |k: &Kept| k.inner.0.lock().unwrap().pastes.len();
    let k = Kept::for_at_most(long);
    k.put_pastes(who(1), rest(Duration::from_millis(50)), k.forgotten());
    eventually("its time runs out", || left(&k) == 0);
    // The pairing is gone while nobody is connected.
    let k = Kept::for_at_most(long);
    let paired = Arc::new(AtomicBool::new(true));
    let p = paired.clone();
    k.only_for(move |_| p.load(Ordering::SeqCst));
    k.put_pastes(who(1), rest(long), k.forgotten());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(left(&k), 1);
    paired.store(false, Ordering::SeqCst);
    eventually("nothing is kept for it", || left(&k) == 0);
    let _ = fs::remove_dir_all(&dir);
}

/// What pastes the files of another computer here, from one session with it to the next.
#[test]
fn the_next_session_has_what_pastes() {
    let who = |n| Who { key: [n; 32], user: None };
    let ended = Arc::new(AtomicU64::new(0));
    let over = || ended.load(Ordering::SeqCst);
    let have = |k: &Kept, n: u8| {
        let e = ended.clone();
        let end = move || {
            e.fetch_add(1, Ordering::SeqCst);
        };
        k.have_pasting(who(n), Arc::new(n), Box::new(end))
    };
    let take = |k: &Kept, n: u8| k.take_pasting::<u8>(&who(n));
    let long = Duration::from_secs(60);

    let k = Kept::for_at_most(long);
    let a = have(&k, 1);
    assert!(take(&k, 2).is_none() && k.take_pasting::<u8>(&Who { user: Some("u".into()), ..who(1) }).is_none());
    // Back before the one before has ended, which has nothing to end any more.
    let (what, b) = take(&k, 1).unwrap();
    assert_eq!(*what, 1);
    assert!(!k.leave_pasting(a, false, k.forgotten()) && over() == 0);
    assert!(k.leave_pasting(b, true, k.forgotten()) && over() == 0);
    let (_, c) = take(&k, 1).unwrap();
    assert!(k.leave_pasting(c, false, k.forgotten()) && over() == 1);
    assert!(take(&k, 1).is_none());
    // Somebody forgets while a session runs: the next session doesn't take it, and it ends when the session does.
    let d = have(&k, 1);
    k.forget(None);
    assert_eq!(over(), 1, "a session has it");
    assert!(take(&k, 1).is_none());
    assert!(k.leave_pasting(d, true, k.forgotten()) && over() == 2);
    // And while nobody is connected.
    let e = have(&k, 1);
    k.leave_pasting(e, true, k.forgotten());
    k.forget(Some(&who(2)));
    assert_eq!(over(), 2);
    k.forget(Some(&who(1)));
    assert_eq!(over(), 3);
    // The next session may not have it.
    let f = have(&k, 1);
    k.forget_pasting(&who(1), true);
    assert_eq!(over(), 3, "a session has it");
    k.forget_pasting(&who(1), false);
    assert!(over() == 4 && !k.leave_pasting(f, true, k.forgotten()));
    // For a few.
    for n in 0..5 {
        k.leave_pasting(have(&k, n), true, k.forgotten());
    }
    assert!(over() == 5 && take(&k, 0).is_none() && take(&k, 1).is_some(), "the oldest goes");

    // Not for long.
    let k = Kept::for_at_most(Duration::from_millis(50));
    k.leave_pasting(have(&k, 1), true, k.forgotten());
    let g = have(&k, 2);
    eventually("its time runs out", || over() == 6);
    std::thread::sleep(Duration::from_millis(100));
    assert!(k.leave_pasting(g, false, k.forgotten()) && over() == 7, "not while a session has it");
    // The pairing is gone while nobody is connected.
    let k = Kept::for_at_most(long);
    let paired = Arc::new(AtomicBool::new(true));
    let p = paired.clone();
    k.only_for(move |_| p.load(Ordering::SeqCst));
    k.leave_pasting(have(&k, 1), true, k.forgotten());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(over(), 7);
    paired.store(false, Ordering::SeqCst);
    eventually("nothing is kept for it", || over() == 8);
}

//! Files copied on this computer, for programs on the computer that is controlled from here to paste
//! (docs/PROTOCOL.md §6.8). That one gives commands to nobody here, so it learns less than a viewer does:
//! it is told about copied files only while the session's window has the keyboard. `CopiedFilesGate.swift`
//! and a part of `ViewerFiles.swift` on the Mac.

use crate::copied::{Copied, Event, Rest};
use crate::host::clipboard::CopiedFiles;
use crate::files::kept::{Kept, Who};
use crate::files::{Limits, Notice, Progress, SendFn};
use crate::paste::End;
use crate::protocol::{FileMsg, FILE_CAPS_PASTE, FILE_CAPS_PASTE_RESUME, FILE_CAPS_RECEIVE};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long the end of a connection waits until what was sent is reported.
const SETTLE: Duration = Duration::from_secs(1);

/// What `CopiedHere` needs from the program.
pub struct Hooks {
    /// The user's limits.
    pub limits: Limits,
    /// This computer is locked now.
    pub locked: Box<dyn Fn() -> bool + Send + Sync>,
    /// See `Copied::start_with`. Not called on the clipboard's thread.
    pub settled: Box<dyn Fn() -> bool + Send + Sync>,
    /// Called on a thread of its own.
    pub notify: Box<dyn Fn(Notice) + Send + Sync>,
}

struct Link {
    send: SendFn,
    /// Of a managed session.
    session: Option<String>,
    /// The session allows it.
    may: bool,
    who: Who,
}

/// What was copied last.
#[derive(Default)]
struct Gate {
    /// These files, while another window had the keyboard: the other computer doesn't know of them.
    waiting: Option<Vec<PathBuf>>,
    /// The other computer was told about files that are still on the clipboard.
    announced: bool,
}

pub struct CopiedHere {
    hooks: Arc<Hooks>,
    link: Mutex<Option<Link>>,
    /// None while the other computer can't paste them.
    copied: Mutex<Option<Copied>>,
    /// The lists that programs there may go on with once the connection is back (§6.9).
    kept: Kept,
    gate: Mutex<Gate>,
    /// The session's window has the keyboard.
    keyboard: AtomicBool,
    /// Clipboard sync is on.
    on: AtomicBool,
}

impl CopiedHere {
    pub fn new(hooks: Hooks, on: bool) -> CopiedHere {
        CopiedHere { hooks: Arc::new(hooks), link: Mutex::default(), copied: Mutex::default(), kept: Kept::default(), gate: Mutex::default(), keyboard: AtomicBool::new(false), on: AtomicBool::new(on) }
    }

    fn here(&self) -> Option<Copied> {
        self.copied.lock().unwrap().clone()
    }

    /// A connection to `who` is up. `session`, `may`: of a managed session, and whether that allows it.
    pub fn connected(&self, send: SendFn, session: Option<String>, may: bool, who: Who) {
        self.lost();
        *self.link.lock().unwrap() = Some(Link { send, session, may, who });
    }

    /// The connection is gone. Pastes there may go on when it is back.
    pub fn lost(&self) {
        let since = self.kept.forgotten();
        let link = self.link.lock().unwrap().take();
        let gone = self.copied.lock().unwrap().take();
        *self.gate.lock().unwrap() = Gate::default();
        let rest = gone.and_then(|c| c.lost(SETTLE, self.kept.pastes_for()));
        if let Some((l, rest)) = link.zip(rest) {
            self.kept.put_pastes(l.who, rest, since);
        }
    }

    /// The user disconnected or quits: nothing goes on.
    pub fn disconnected(&self) {
        self.lost();
        self.kept.forget(None);
    }

    /// The host's FileCaps.
    pub fn caps(&self, flags: u32, theirs: Limits) {
        let link = self.link.lock().unwrap();
        let mut copied = self.copied.lock().unwrap();
        const NEEDS: u32 = FILE_CAPS_PASTE | FILE_CAPS_RECEIVE;
        let link = link.as_ref().filter(|l| l.may && flags & NEEDS == NEEDS);
        let Some(link) = link else {
            self.kept.forget(None);
            if let Some(c) = copied.take() {
                c.switch(false);
            }
            return;
        };
        if copied.is_some() {
            return;
        }
        let own = self.hooks.limits;
        let limits = Limits { max_total_bytes: own.max_total_bytes.min(theirs.max_total_bytes), max_files: own.max_files.min(theirs.max_files) };
        let (locked, settled, hooks, session) = (self.hooks.clone(), self.hooks.clone(), self.hooks.clone(), link.session.clone());
        let notify = move |e| match e {
            Event::Started { files, bytes } => (hooks.notify)(Notice::Started { incoming: false, files, bytes }),
            Event::Sent(what) => (hooks.notify)(Notice::Audit { session: session.clone(), sent: true, what, dir: None }),
            Event::Pasted { files, bytes } => (hooks.notify)(Notice::Sent { files, bytes }),
            Event::Failed(why) => (hooks.notify)(Notice::Failed(why)),
            // Nobody here did anything.
            Event::Info(m) => crate::viewer_log!("files: {m}"),
        };
        let on = self.on.load(Ordering::SeqCst);
        // A host that can't go on doesn't get the question.
        let rest = self.kept.take_pastes(&link.who);
        let rest = if on && flags & FILE_CAPS_PASTE_RESUME != 0 { rest } else { Rest::default() };
        match Copied::start_with(End::Host, limits, link.send.clone(), move || (locked.locked)(), move || (settled.settled)(), notify, rest) {
            Ok(c) => {
                c.switch(on);
                *copied = Some(c);
            }
            Err(e) => crate::viewer_log!("files: no thread for copied files: {e}"),
        }
    }

    /// True = `m` was for this (receive thread; returns quickly).
    pub fn incoming(&self, m: &FileMsg) -> bool {
        // Without the feature nobody here waits for such a message either.
        match self.here() {
            Some(c) if c.wants(m) => c.on_message(m.clone()),
            None if matches!(m, FileMsg::ClipList { .. } | FileMsg::ClipFetch { .. }) => {}
            _ => return false,
        }
        true
    }

    /// Any thread. `look` has to follow.
    pub fn set_keyboard(&self, on: bool) {
        self.keyboard.store(on, Ordering::SeqCst);
    }

    /// The user turned clipboard sync on or off. Off: nothing copied until now can be pasted any more.
    pub fn switch(&self, on: bool) {
        let copied = self.copied.lock().unwrap();
        self.on.store(on, Ordering::SeqCst);
        if !on {
            self.kept.forget(None);
        }
        let Some(c) = &*copied else { return };
        if !on {
            let before = std::mem::take(&mut *self.gate.lock().unwrap());
            // The other computer may not hear of the switch.
            if before.announced {
                c.withdraw();
            }
        }
        c.switch(on);
    }

    /// False = nothing was on its way.
    pub fn cancel_all(&self) -> bool {
        self.kept.forget(None);
        self.here().is_some_and(|c| c.cancel_all())
    }

    pub fn progress(&self) -> Vec<Progress> {
        self.here().map(|c| c.progress()).unwrap_or_default()
    }
}

/// All on one thread, the one that reads the clipboard.
impl CopiedFiles for CopiedHere {
    fn announces(&self) -> bool {
        self.on.load(Ordering::SeqCst) && self.copied.lock().unwrap().is_some()
    }

    fn announce(&self, paths: Vec<PathBuf>) {
        let Some(c) = self.here() else { return };
        let mut g = self.gate.lock().unwrap();
        if self.keyboard.load(Ordering::SeqCst) {
            *g = Gate { waiting: None, announced: true };
            return c.announce(paths);
        }
        g.waiting = Some(paths);
        if std::mem::take(&mut g.announced) {
            c.withdraw();
        }
    }

    fn withdraw(&self) {
        let before = std::mem::take(&mut *self.gate.lock().unwrap());
        if let Some(c) = self.here().filter(|_| before.announced) {
            c.withdraw();
        }
    }

    /// The window may have the keyboard again.
    fn look(&self) {
        if !self.keyboard.load(Ordering::SeqCst) {
            return;
        }
        let waiting = self.gate.lock().unwrap().waiting.take();
        if let Some(paths) = waiting {
            self.announce(paths);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::status;
    use std::sync::mpsc;

    const THEIRS: Limits = Limits { max_total_bytes: 100, max_files: 5 };
    const WHO: Who = Who { key: [7; 32], user: None };
    const CAN: u32 = FILE_CAPS_PASTE | FILE_CAPS_RECEIVE;

    struct T {
        here: CopiedHere,
        sent: mpsc::Receiver<FileMsg>,
        told: mpsc::Receiver<Notice>,
    }

    impl T {
        fn new(may: bool, flags: u32) -> T {
            let ((tx, sent), (ntx, told)) = (mpsc::channel(), mpsc::channel());
            let ntx = Mutex::new(ntx);
            let hooks = Hooks { limits: Limits::default(), locked: Box::new(|| false), settled: Box::new(|| true), notify: Box::new(move |n| drop(ntx.lock().unwrap().send(n))) };
            let here = CopiedHere::new(hooks, true);
            let tx = Mutex::new(tx);
            here.connected(Arc::new(move |m: &FileMsg, _| { let _ = tx.lock().unwrap().send(m.clone()); Ok(()) }), Some("s".into()), may, WHO);
            here.caps(flags, THEIRS);
            here.set_keyboard(true);
            T { here, sent, told }
        }
        fn next(&self) -> FileMsg {
            self.sent.recv_timeout(Duration::from_secs(10)).unwrap()
        }
        /// The clips announced until now, as (number, items).
        fn clips(&self) -> Vec<(u32, u32)> {
            self.sent.try_iter().map(|m| if let FileMsg::Clip { clip, items } = m { (clip, items) } else { panic!("{m:?}") }).collect()
        }
    }

    fn some() -> Vec<PathBuf> {
        vec!["a".into(), "b".into()]
    }

    #[test]
    fn the_keyboard_decides_when_the_other_computer_hears_of_it() {
        let t = T::new(true, CAN);
        t.here.announce(some());
        assert_eq!(t.clips(), [(1, 2)]);

        // Copied in another window: what was announced is gone, and the new files wait.
        t.here.set_keyboard(false);
        t.here.look();
        t.here.announce(vec!["c".into()]);
        t.here.look();
        assert_eq!(t.clips(), [(2, 0)]);
        t.here.set_keyboard(true);
        assert_eq!(t.clips(), [], "not before the clipboard was looked at");
        t.here.look();
        t.here.look();
        assert_eq!(t.clips(), [(3, 1)], "once");

        // Something else is on the clipboard by the time the window has the keyboard again.
        t.here.set_keyboard(false);
        t.here.announce(some());
        t.here.withdraw();
        t.here.set_keyboard(true);
        t.here.look();
        t.here.withdraw();
        assert_eq!(t.clips(), [(4, 0)]);
    }

    #[test]
    fn only_a_computer_that_can_and_may_paste_hears_of_it() {
        for (may, flags) in [(false, CAN), (true, FILE_CAPS_PASTE), (true, FILE_CAPS_RECEIVE), (true, 0)] {
            let t = T::new(may, flags);
            assert!(!t.here.announces());
            t.here.announce(some());
            t.here.withdraw();
            assert!(t.here.incoming(&FileMsg::ClipList { clip: 1 }), "and nobody else here gets the question");
            assert_eq!(t.sent.try_iter().count(), 0, "{may} {flags:x}");
        }
        // It could, and can't any more.
        let t = T::new(true, CAN);
        assert!(t.here.announces());
        t.here.caps(FILE_CAPS_RECEIVE, THEIRS);
        assert!(!t.here.announces());
    }

    #[test]
    fn the_switch_takes_everything_back() {
        let t = T::new(true, CAN);
        t.here.announce(some());
        t.here.switch(false);
        assert_eq!(t.clips(), [(1, 2), (2, 0)], "a computer that doesn't hear of the switch hears this");
        assert!(!t.here.announces());
        t.here.announce(some());
        t.here.withdraw();
        assert_eq!(t.clips(), []);
        t.here.switch(true);
        t.here.look();
        assert_eq!(t.clips(), [], "what was copied meanwhile stays here");
        t.here.announce(some());
        assert_eq!(t.clips(), [(3, 2)]);
        // Also from the start.
        t.here.switch(false);
        t.here.disconnected();
        t.here.caps(CAN, THEIRS);
        assert!(!t.here.announces());
    }

    #[test]
    fn a_paste_is_shown_and_recorded() {
        let dir = std::env::temp_dir().join(format!("glide-viewer-copied-here-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (small, large) = (dir.join("a.txt"), dir.join("large.bin"));
        std::fs::write(&small, b"hello").unwrap();
        std::fs::write(&large, [0; 101]).unwrap();
        let t = T::new(true, CAN);
        t.here.announce(vec![large]);
        t.next();
        assert!(t.here.incoming(&FileMsg::ClipList { clip: 1 }));
        assert!(matches!(t.next(), FileMsg::ClipListing { clip: 1, status: status::TOO_LARGE, .. }), "the other computer's limit counts");
        assert!(matches!(t.told.recv_timeout(Duration::from_secs(10)), Ok(Notice::Failed(_))));

        t.here.announce(vec![small]);
        t.next();
        assert!(t.here.incoming(&FileMsg::ClipList { clip: 2 }));
        assert!(matches!(t.next(), FileMsg::ClipListing { status: status::OK, .. }));
        let id = crate::protocol::FILE_HOST_FETCH_ID_BIT | 7;
        assert!(t.here.incoming(&FileMsg::ClipFetch { id, clip: 2, first: 0, offset: 0 }));
        assert!(matches!(t.next(), FileMsg::Chunk { .. }));
        assert!(matches!(t.next(), FileMsg::End { .. }));
        assert!(t.here.incoming(&FileMsg::Done { id, files: 1 }));
        assert!(!t.here.incoming(&FileMsg::Done { id: 7, files: 1 }), "one of the viewer's own transfers");
        t.here.disconnected();
        let told: Vec<Notice> = t.told.try_iter().collect();
        assert_eq!(told.len(), 3, "{told:?}");
        assert_eq!(told[0], Notice::Started { incoming: false, files: 1, bytes: 5 });
        assert!(matches!(&told[1], Notice::Audit { session: Some(s), sent: true, what, .. } if s == "s" && what.names == ["a.txt"] && what.bytes == 5));
        assert_eq!(told[2], Notice::Sent { files: 1, bytes: 5 });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_paste_there_may_go_on_after_a_loss() {
        let dir = std::env::temp_dir().join(format!("glide-viewer-copied-lost-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        const GOES_ON: u32 = CAN | FILE_CAPS_PASTE_RESUME;
        let again = |t: &T, who: Who, may: bool, flags: u32| {
            let (tx, sent) = mpsc::channel();
            let tx = Mutex::new(tx);
            t.here.connected(Arc::new(move |m: &FileMsg, _| { let _ = tx.lock().unwrap().send(m.clone()); Ok(()) }), None, may, who);
            t.here.caps(flags, THEIRS);
            sent.recv_timeout(Duration::from_millis(200)).ok()
        };
        type Change = fn(&T);
        let nothing: Change = |_| {};
        let other = Who { key: [8; 32], user: None };
        let managed = Who { user: Some("u".into()), ..WHO };
        let off_and_on: Change = |t| {
            t.here.switch(false);
            t.here.switch(true);
        };
        let cases: [(&str, Change, Who, bool, u32, bool); 9] = [
            ("the same computer", nothing, WHO, true, GOES_ON, true),
            ("an older host", nothing, WHO, true, CAN, false),
            ("not allowed any more", nothing, WHO, false, GOES_ON, false),
            ("files are off there", nothing, WHO, true, FILE_CAPS_PASTE_RESUME, false),
            ("another computer", nothing, other, true, GOES_ON, false),
            ("another user", nothing, managed, true, GOES_ON, false),
            ("cancelled meanwhile", |t| _ = t.here.cancel_all(), WHO, true, GOES_ON, false),
            ("sync was off meanwhile", off_and_on, WHO, true, GOES_ON, false),
            ("disconnected meanwhile", |t| t.here.disconnected(), WHO, true, GOES_ON, false),
        ];
        for (name, change, who, may, flags, goes_on) in cases {
            let t = T::new(true, GOES_ON);
            t.here.announce(vec![dir.join("a.txt")]);
            t.next();
            t.here.incoming(&FileMsg::ClipList { clip: 1 });
            let list = t.next().fingerprint();
            t.here.lost();
            change(&t);
            let want = FileMsg::Resume { id: crate::protocol::FILE_HOST_FETCH_ID_BIT | 1, offer: list, index: 0, offset: 0 };
            assert_eq!(again(&t, who, may, flags), goes_on.then_some(want), "{name}");
            if !goes_on && may {
                t.here.lost();
                assert_eq!(again(&t, WHO, true, GOES_ON).is_some(), name == "another computer" || name == "another user", "{name}: later");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Fuzz target for pasting the other computer's files (PROTOCOL.md §6.8): its announcements, its list
//! and its data in any order, while a program here reads. The connection may be lost, and what waits goes on or not (§6.9).
use super::*;
use crate::fuzz_feed::Feed;
use std::cell::RefCell;

const PARTS: [&str; 24] = [
    "a", "A", "b.txt", "B.TXT", "b (2).txt", "b (3).TXT", "", ".", "..", "\\", "C:", "con", "com\u{b9}.x", "\u{130}", "i\u{307}", "\u{df}", "SS", "\u{202e}x", " ", "x.", "\u{1f600}", "a.lnk",
    "x.{20D04FE0-3AEA-1069-A2D8-08002B30309D}", "yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy",
];

/// The other computer: it answers what was asked, or something else.
struct Peer<'a> {
    f: Feed<'a>,
    p: Paste,
    asked: mpsc::Receiver<FileMsg>,
    files: Vec<FileEntry>,
    /// The fetch it serves, its file and the place in it.
    at: Option<(u32, u32, u64)>,
    /// The list that the viewer asked about last.
    resume: u32,
}

/// A connection. What is sent on it arrives there.
fn connect(p: &Paste, caps: u32) -> mpsc::Receiver<FileMsg> {
    let (tx, asked) = mpsc::channel();
    p.sh.st.lock().unwrap().outbox = Some(tx);
    p.identify(Who { key: [1; 32], user: None });
    p.set_caps(caps);
    asked
}

impl Peer<'_> {
    fn list(&mut self) -> Vec<FileEntry> {
        (0..self.f.u8() % 12)
            .map(|_| {
                let path = (0..1 + self.f.u8() % 4).map(|_| PARTS[usize::from(self.f.u8()) % PARTS.len()]).collect::<Vec<_>>().join("/");
                FileEntry { path, size: if self.f.u8() < 250 { u64::from(self.f.u8() % 80) } else { self.f.number() }, mtime_ms: self.f.number() as i64 }
            })
            .collect()
    }

    fn say(&mut self) {
        while let Ok(m) = self.asked.try_recv() {
            match m {
                FileMsg::ClipFetch { id, first, offset, .. } => self.at = Some((id, first, offset)),
                FileMsg::Resume { id, .. } => self.resume = id,
                _ => {}
            }
        }
        if !self.f.more() {
            return self.p.disconnected();
        }
        let (id, index, offset) = self.at.unwrap_or((0xC000_0001, 0, 0));
        let m = match self.f.u8() % 16 {
            0..=1 => {
                self.files = self.list();
                let sum = self.files.iter().fold(0u64, |a, f| a.wrapping_add(f.size));
                FileMsg::ClipListing { clip: 1, status: u8::from(self.f.u8() > 240), detail: String::new(), total_bytes: sum, files: self.files.clone() }
            }
            2 => FileMsg::Clip { clip: 1 + u32::from(self.f.u8() % 2), items: u32::from(self.f.u8() % 3) },
            3 => FileMsg::Cancel { id, reason: self.f.u8(), detail: "x".into() },
            4 => FileMsg::Chunk { id, index: self.f.number() as u32, offset: self.f.number(), data: self.f.piece().to_vec() },
            5 => FileMsg::End { id, index: self.f.number() as u32, sha256: [0; 32] },
            6 => {
                self.p.lost();
                self.asked = connect(&self.p, if self.f.u8() < 200 { u32::MAX } else { FILE_CAPS_CLIP });
                return;
            }
            7 => FileMsg::ResumeAt { id: self.resume, status: [status::OK, status::OK, status::LATER, status::NOTHING][usize::from(self.f.u8() % 4)], detail: String::new(), index: 0, offset: 0 },
            8 => FileMsg::Resume { id: self.f.number() as u32, offer: [0; 32], index: 0, offset: 0 },
            _ => {
                // What an honest one sends next.
                let size = self.files.get(index as usize).map_or(0, |f| f.size).min(1 << 16);
                let n = (size - offset.min(size)).min(1 + u64::from(self.f.u8()));
                if n > 0 {
                    self.at = Some((id, index, offset + n));
                    FileMsg::Chunk { id, index, offset, data: vec![7; n as usize] }
                } else {
                    self.at = Some((id, index + 1, 0));
                    FileMsg::End { id, index, sha256: Sha256::digest(vec![7; size as usize]).into() }
                }
            }
        };
        self.p.on_message(m);
    }
}

struct Turn<'a>(RefCell<Peer<'a>>, bool);

impl Waiter for Turn<'_> {
    fn waker(&self) -> Waker {
        Arc::new(|| {})
    }
    fn wait(&self, _: Duration) {
        self.0.borrow_mut().say();
    }
    fn given_up(&self) -> bool {
        self.1
    }
}

pub(crate) fn paste(data: &[u8]) {
    let mut f = Feed(data);
    let limits = Limits { max_files: if f.u8() < 200 { 100 } else { 3 }, ..Limits::default() };
    let p = Paste::new(End::Viewer, limits, true, |_| {});
    let asked = connect(&p, u32::MAX);
    p.on_message(FileMsg::Clip { clip: 1, items: 1 });
    let peer = Turn(RefCell::new(Peer { f, p: p.clone(), asked, files: Vec::new(), at: None, resume: 0 }), false);
    let mut readers: Vec<Reader> = Vec::new();
    while peer.0.borrow().f.more() {
        let Some((gen, clip)) = p.current() else {
            p.on_message(FileMsg::Clip { clip: 1, items: 1 });
            peer.0.borrow_mut().say();
            if p.sh.st.lock().unwrap().outbox.is_none() {
                return;
            }
            continue;
        };
        let Ok(l) = p.listing(gen, clip, &peer) else {
            // A failure is kept for a moment: announced anew, it is asked for again.
            p.on_message(FileMsg::Clip { clip, items: 1 });
            peer.0.borrow_mut().say();
            continue;
        };
        let names: HashSet<String> = l.items.iter().map(|i| i.name.to_lowercase()).collect();
        assert_eq!(names.len(), l.items.len(), "two items with one name: {:?}", l.items);
        for i in &l.items {
            let safe = |c: &str| !["", ".", ".."].contains(&c) && !c.contains(['/', ':', '\0']);
            assert!(i.name.split('\\').all(safe) && i.name.encode_utf16().count() <= PATH_UNITS_MAX, "{:?}", i.name);
        }
        assert_eq!(file_group_descriptor(&l).len(), 4 + FILEDESCRIPTOR_SIZE * (l.items.len() + l.files.len()));
        for _ in 0..4 {
            let (what, n) = {
                let mut peer = peer.0.borrow_mut();
                (peer.f.u8(), usize::from(peer.f.u8()))
            };
            match what % 8 {
                0 => readers.extend(p.reader(&l, n % l.items.len().max(1))),
                1 if !readers.is_empty() => drop(readers.swap_remove(n % readers.len())),
                2 if !readers.is_empty() => readers[0].rewind(),
                3 => drop(p.cancel_all()),
                4 => drop((p.progress(), p.busy())),
                _ => {
                    let i = n % readers.len().max(1);
                    if let Some(r) = readers.get_mut(i) {
                        let mut buf = vec![0; 1 + n];
                        let _ = r.read(&mut buf, &peer);
                        assert!(r.position() <= r.size());
                    }
                }
            }
            readers.truncate(8);
        }
    }
}

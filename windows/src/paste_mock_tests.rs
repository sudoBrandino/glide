//! Pasting copied files (docs/PROTOCOL.md §6.7) against `tools/mock_host.py --file-copy`, over a
//! real encrypted connection: the Python reference is the Mac, `paste` with ordinary threads takes
//! Explorer's place. Ignored by default because it needs python3 with `cryptography`
//! (tools/requirements.txt); `tools/check.sh` and CI run it with `--ignored`.

use crate::files::{Limits, SendFn};
use crate::identity::Identity;
use crate::net::{Auth, Connection, NetEvent, PairPrompt, PairingUi};
use crate::paste::{Listing, Paste, PasteError, ThreadWaiter};
use crate::protocol::{ClientMsg, FileMsg, HostMsg, CAP_CLIPBOARD, CAP_FILES, CAP_FILE_CLIP, CAP_H264_420, PROTOCOL_VERSION};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct NoPairing;

impl PairingUi for NoPairing {
    fn confirm(&self, _: &PairPrompt) -> bool {
        false
    }
}

struct Mock {
    dir: PathBuf,
    child: Child,
    conn: Connection,
    paste: Paste,
    /// File messages received, by name.
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn contents(seed: usize, size: usize) -> Vec<u8> {
    (0..size).map(|i| ((i * 13) ^ (i >> 9) ^ (seed * 57)) as u8).collect()
}

/// Starts the mock with `files` copied in "Finder" and connects a viewer with `caps`.
fn mock(name: &str, files: &[(&str, usize)], args: &[&str], caps: u32) -> Mock {
    let dir = std::env::temp_dir().join(format!("glide-mock-paste-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let copied = dir.join("copied");
    std::fs::create_dir_all(&copied).unwrap();
    for (i, (path, size)) in files.iter().enumerate() {
        let p = copied.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, contents(i, *size)).unwrap();
    }
    let mut tops: Vec<PathBuf> = std::fs::read_dir(&copied).unwrap().map(|e| e.unwrap().path()).collect();
    tops.sort();
    let (host, viewer) = (Identity::from_bytes([7; 32]), Identity::from_bytes([9; 32]));
    let file = |name: &str, data: &[u8]| {
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        p
    };
    let key = file("key", hex(&[7; 32]).as_bytes());
    let paired = file("paired.json", format!(r#"[{{"name":"test","key":"{}"}}]"#, hex(&viewer.public())).as_bytes());
    // Parameter sets and one IDR slice: the mock only splits them, and nothing here decodes.
    let video = file("video.h264", &[0, 0, 0, 1, 0x67, 1, 2, 3, 0, 0, 0, 1, 0x68, 1, 2, 0, 0, 0, 1, 0x65, 0x88, 1, 2, 3]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = Command::new("python3");
    cmd.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../tools/mock_host.py"))
        .args(["--connect", &listener.local_addr().unwrap().to_string(), "--once", "--no-audio", "--hevc", "", "--hevc444", ""])
        .arg("--h264")
        .arg(video)
        .arg("--key-file")
        .arg(key)
        .arg("--paired-file")
        .arg(paired)
        .args(["--file-copy-after", "0.2"])
        .args(args)
        .arg("--file-copy")
        .args(&tops)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(dir.join("mock.log")).unwrap())
        .stderr(std::fs::File::create(dir.join("mock.err")).unwrap());
    let child = cmd.spawn().expect("python3");
    listener.set_nonblocking(true).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let stream = loop {
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => panic!("the mock host didn't connect: {e}\n{}", std::fs::read_to_string(dir.join("mock.err")).unwrap()),
        }
    };
    stream.set_nonblocking(false).unwrap();
    let auth = Auth {
        kind: crate::net::SessionKind::Ordinary,
        identity: viewer,
        name: "test".into(),
        target: "mock".into(),
        pinned: Some(host.public()),
        known: Default::default(),
        request_pairing: false,
        pairing: Arc::new(NoPairing),
        inbound_pairing: Arc::new(|| false),
    };
    let hello = ClientMsg::ClientHello { version: PROTOCOL_VERSION, codec_caps: caps, view_w: 640, view_h: 480, mode: 0, max_fps: 60, client_name: "test".into() };
    let mut conn = Connection::from_stream(stream, &auth, &hello).expect("connect");
    let paste = Paste::new(crate::paste::End::Viewer, Limits::default(), true, |_| {});
    let sender = conn.sender.clone();
    let send: SendFn = Arc::new(move |m: &FileMsg, _| sender.send_plaintext(&m.encode()));
    paste.connected(send, None);
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let (p, l) = (paste.clone(), log.clone());
    // As `win::files::incoming` and the end of a session.
    conn.spawn_receiver(move |e| match e {
        NetEvent::Msg(HostMsg::File(m)) => {
            l.lock().unwrap().push(match &m {
                FileMsg::Caps { .. } => "caps",
                FileMsg::Clip { .. } => "clip",
                FileMsg::ClipListing { .. } => "listing",
                FileMsg::Chunk { .. } => "chunk",
                FileMsg::End { .. } => "end",
                FileMsg::Cancel { .. } => "cancel",
                _ => "other",
            });
            match m {
                FileMsg::Caps { flags, .. } => p.set_caps(flags),
                m if p.wants(&m) => p.on_message(m),
                _ => {}
            }
        }
        NetEvent::Closed(_) => p.disconnected(),
        _ => {}
    });
    Mock { dir, child, conn, paste, log }
}

const ALL: u32 = CAP_H264_420 | CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP;

impl Mock {
    fn seen(&self, what: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|m| **m == what).count()
    }

    fn list(&self) -> Arc<Listing> {
        let end = Instant::now() + Duration::from_secs(10);
        let (gen, clip) = loop {
            if let Some(c) = self.paste.current() {
                break c;
            }
            assert!(Instant::now() < end, "nothing announced");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!((self.seen("listing"), self.seen("chunk")), (0, 0), "a copy alone sends the announcement only");
        self.paste.listing(gen, clip, &ThreadWaiter::new()).unwrap()
    }

    /// Reads a file as Explorer does: what arrived, and how it ended.
    fn read(&self, l: &Arc<Listing>, name: &str) -> (Vec<u8>, Result<(), PasteError>) {
        let item = l.items.iter().position(|i| i.name == name).unwrap_or_else(|| panic!("{name} not in {:?}", l.items));
        let mut r = self.paste.reader(l, item).unwrap();
        let (mut out, mut buf) = (Vec::new(), vec![0; 100_000]);
        loop {
            match r.read(&mut buf, &ThreadWaiter::new()) {
                Ok(0) => return (out, Ok(())),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) => return (out, Err(e)),
            }
        }
    }
}

#[test]
#[ignore = "needs python3 with cryptography"]
fn mock_paste_everything() {
    let files = [("a.txt", 10), ("empty", 0), ("Photos/2026/big.jpg", 6_000_000), ("Photos/con.txt", 70_000)];
    let m = mock("all", &files, &[], ALL);
    let l = m.list();
    assert_eq!(m.seen("chunk"), 0, "names only");
    let names = ["a.txt", "empty", "Photos\\2026\\big.jpg", "Photos\\_con.txt"];
    let by_name: Vec<&str> = l.items.iter().map(|i| i.name.as_str()).collect();
    for n in names.iter().chain(&["Photos", "Photos\\2026"]) {
        assert!(by_name.contains(n), "{n} not in {by_name:?}");
    }
    for _ in 0..2 {
        for (i, n) in names.iter().enumerate() {
            let (data, end) = m.read(&l, n);
            assert_eq!(end, Ok(()), "{n}");
            assert!(data == contents(i, files[i].1), "{n}: wrong contents");
        }
    }
}

#[test]
#[ignore = "needs python3 with cryptography"]
fn mock_paste_failures() {
    const SIZE: usize = 5_000_000;
    std::thread::scope(|s| {
        s.spawn(|| {
            let m = mock("drop", &[("a", SIZE)], &["--file-copy-drop-after", "2000000"], ALL);
            let (data, end) = m.read(&m.list(), "a");
            assert_eq!(end, Err(PasteError::Lost));
            assert!(data.len() < SIZE);
            assert_eq!(m.paste.current(), None, "nothing left to paste");
        });
        s.spawn(|| {
            let m = mock("corrupt", &[("a", SIZE)], &["--file-copy-corrupt"], ALL);
            let (data, end) = m.read(&m.list(), "a");
            assert_eq!(end, Err(PasteError::Verify));
            assert!(data.len() < SIZE, "the end of a damaged file is held back");
        });
        s.spawn(|| {
            let m = mock("changed", &[("a", SIZE)], &[], ALL);
            let l = m.list();
            std::fs::write(m.dir.join("copied/a"), contents(1, SIZE + 1)).unwrap();
            let (data, end) = m.read(&l, "a");
            assert!(matches!(end, Err(PasteError::Failed(crate::files::status::SOURCE_CHANGED, _))), "{end:?}");
            assert!(data.is_empty());
        });
        s.spawn(|| {
            let m = mock("cancel", &[("a", SIZE), ("b", 10)], &["--file-copy-delay-ms", "50"], ALL);
            let l = m.list();
            let p = m.paste.clone();
            let t = std::thread::spawn(move || {
                let end = Instant::now() + Duration::from_secs(10);
                while !p.cancel_all() {
                    assert!(Instant::now() < end);
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            assert_eq!(m.read(&l, "a").1, Err(PasteError::Cancelled));
            t.join().unwrap();
            assert_eq!(m.read(&l, "b").1, Err(PasteError::Cancelled), "the rest of the paste too");
        });
    });
}

/// Older peers: nothing is announced unless both sides know §6.7.
#[test]
#[ignore = "needs python3 with cryptography"]
fn mock_paste_not_negotiated() {
    std::thread::scope(|s| {
        for (name, args, caps) in [("oldhost", &["--no-file-clip"][..], ALL), ("oldviewer", &[], ALL & !CAP_FILE_CLIP), ("noclip", &[], ALL & !CAP_CLIPBOARD)] {
            s.spawn(move || {
                let m = mock(name, &[("a", 10)], args, caps);
                std::thread::sleep(Duration::from_millis(1500));
                assert_eq!((m.seen("caps"), m.seen("clip")), (1, 0), "{name}");
                assert_eq!(m.paste.current(), None);
                m.conn.sender.send(&ClientMsg::Ping { client_time_us: 1 }).unwrap(); // still connected
            });
        }
    });
}

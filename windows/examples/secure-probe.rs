//! For tests/secure-services.ps1 only: what a program on the PC can try against the services of secure
//! screens (`glide-secure.exe`). The script runs it as an administrator and as a standard user.
//!
//!   secure-probe OUT COMMAND ...     writes its lines to the file OUT; the last one is "done"

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--key"] {
        return probe::key();
    }
    let (out, rest) = args.split_first().expect("OUT COMMAND");
    probe::OUT.set(std::fs::File::create(out).unwrap()).unwrap();
    std::panic::set_hook(Box::new(|p| {
        probe::say(format!("panicked: {p}"));
        std::process::exit(1);
    }));
    probe::run(&rest.iter().map(String::as_str).collect::<Vec<_>>());
    probe::say("done");
}

#[cfg(windows)]
mod probe {
    use glide::crypto::{Opener, Sealer};
    use glide::handshake::{identity_public, ViewerHandshake, HOST_PREAMBLE_LEN};
    use glide::secure::pipe_a::{Answer, Ask, Reader, PLACES};
    use glide::secure::picture::MEMORY;
    use glide::secure::pipe_b::ToService;
    use glide::secure::store::List;
    use glide::secure::win::io::{find, who, Access, Conn, Handle, Stop};
    use glide::secure::watch::PastClock;
    use glide::secure::win::line::measured;
    use glide::secure::win::start::past_the_clock;
    use glide::secure::win::{no_reports, BROKER_SID, PIPE_A, PIPE_CLIENT, SYSTEM_SID};
    use glide::secure::wire::{Access as May, Input, ToBroker, ToViewer, MOD_SHIFT};
    use glide::secure::SECURE;
    use std::io::Write;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{SetHandleInformation, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE, HANDLE_FLAG_INHERIT};
    use windows::Win32::Security::*;
    use windows::Win32::Storage::FileSystem::*;
    use windows::Win32::System::Memory::{VirtualProtectEx, VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_MAPPED, PAGE_PROTECTION_FLAGS, PAGE_READWRITE};
    use windows::Win32::System::Threading::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use x25519_dalek::StaticSecret;

    pub static OUT: OnceLock<std::fs::File> = OnceLock::new();
    const SHORT: Duration = Duration::from_secs(5);

    pub fn say(s: impl std::fmt::Display) {
        let _ = writeln!(OUT.get().unwrap(), "{s}");
    }

    fn secret(n: &str) -> StaticSecret {
        StaticSecret::from([n.parse().unwrap(); 32])
    }
    fn public(n: &str) -> [u8; 32] {
        identity_public(&secret(n))
    }
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// For the list only: a viewer named by its number, an account that doesn't matter here.
    fn me() -> String {
        let mut t = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t) }.unwrap();
        who(&Handle(t)).unwrap().0
    }

    pub fn run(args: &[&str]) {
        match args {
            ["names"] => say(format!("{BROKER_SID} {SYSTEM_SID} {}", me())),
            ["public", n] => say(hex(&public(n))),
            // Reads a list as the services do.
            ["list", file] => say(format!("{:?}", List::decode(&std::fs::read(file).unwrap()))),
            ["viewer", n, seconds] => viewer(n, seconds.parse().unwrap(), None),
            // Writes the pictures to FOLDER, asks for the sign-in field when a file `ask` is there, and types what is
            // in a file `type`, where ^ is Ctrl+Alt+Del. `type-wrong`: for a window that isn't there. While there is a file
            // `wait`, it doesn't connect. After typing, it removes the one in FOLDER\next: another viewer comes right then.
            ["viewer", n, seconds, folder] => viewer(n, seconds.parse().unwrap(), Some(folder)),
            // How two pictures differ, each by its folder and its number there, or `last` for the last one.
            ["pictures", folder, n, other, m] => pictures((folder, n.parse().ok()), (other, m.parse().ok())),
            ["status"] => ask(Ask::Status),
            ["remove", n] => ask(Ask::Remove(public(n))),
            ["remove-all"] => ask(Ask::RemoveAll),
            ["anonymous"] => anonymous(),
            ["open", pipe] => open(pipe),
            // The broker's pipe for this account, by the name that another PC would use for this one.
            ["open-own", pc] => open(&own().replacen(r"\\.\", &format!(r"\\{pc}\"), 1)),
            ["places"] => places(),
            // All names of the broker's pipes, before it has them.
            ["take-all", seconds] => {
                let all: Vec<_> = (1..=PLACES).map(|n| Conn::serve(&format!("{PIPE_A}{n}"), &Access::new("D:(A;;GA;;;WD)").unwrap(), 255, true).unwrap()).collect();
                say(format!("created {}", all.len()));
                std::thread::sleep(Duration::from_secs(seconds.parse().unwrap()));
            }
            ["flood", seconds] => flood(Duration::from_secs(seconds.parse().unwrap())),
            ["again", seconds] => again(Duration::from_secs(seconds.parse().unwrap())),
            // Another instance of a pipe, or the pipe before the service has it. Holds it.
            ["serve", pipe, seconds] => serve(pipe, seconds.parse().unwrap(), "D:(A;;GA;;;WD)"),
            ["serve", pipe, seconds, access] => serve(pipe, seconds.parse().unwrap(), access),
            ["crowd", n] => crowd(n.parse().unwrap()),
            ["junk"] => junk(),
            ["hold", seconds] => hold(seconds.parse().unwrap()),
            ["token", pid] => token(pid.parse().unwrap()),
            ["process", pid] => process(pid.parse().unwrap()),
            ["memory", pid] => memory(pid.parse().unwrap()),
            ["file", path] => file(path),
            ["line"] => line(),
            // Crashes, as the services would or as any other program.
            ["crash", how, whose] => crash(how, *whose == "ours"),
            // A line in the event log, under each service's name.
            ["log"] => log(),
            // As SYSTEM, from the services' folder: starts this program as the one that presses the key at the clock.
            // As SYSTEM: with the token of each of these processes.
            ["as", broker, pids @ ..] => pids.iter().for_each(|p| copy_handles_as(p.parse().unwrap(), broker.parse().unwrap())),
            ["press", session] => press(session.parse().unwrap()),
            // As SYSTEM: somebody at the PC types this at the lock screen. The second one is what the first one starts there.
            ["at-the-pc", session, text] => at_the_pc(session.parse().unwrap(), text),
            ["type-here", text] => type_here(text),
            _ => panic!("{args:?}?"),
        }
    }

    fn answers(c: &Conn, wait: Duration, mut on: impl FnMut(Answer) -> bool) {
        let (mut r, mut buf, account) = (Reader::default(), vec![0; 65536], me());
        loop {
            match c.read(&mut buf, Some(wait)) {
                Ok(n) => r.push(&buf[..n]),
                Err(e) => return say(format!("end: {}", if e == Stop::TimedOut { "nothing more" } else { "disconnected" })),
            }
            while let Some(a) = r.answer(&account).expect("a valid answer") {
                if !on(a) {
                    return;
                }
            }
        }
    }

    /// The name of the one pipe that lets this account in.
    fn own() -> String {
        let name = (1..=PLACES).map(|n| format!("{PIPE_A}{n}")).find(|n| Conn::open(n, BROKER_SID).is_ok()).expect("a pipe of the broker's");
        // The next one may come.
        std::thread::sleep(Duration::from_millis(200));
        name
    }

    fn places() {
        for n in 1..=PLACES {
            result(&n.to_string(), create(&format!("{PIPE_A}{n}"), PIPE_CLIENT, 0));
        }
    }

    /// Connects everywhere without a pause, and never says anything.
    fn flood(time: Duration) {
        let connect = move || {
            let (start, mut n) = (Instant::now(), 0);
            while start.elapsed() < time {
                for place in 1..=PLACES {
                    let name = wide(&format!("{PIPE_A}{place}"));
                    let h = unsafe { CreateFileW(PCWSTR(name.as_ptr()), PIPE_CLIENT, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) };
                    n += h.map(Handle).is_ok() as u32;
                }
            }
            n
        };
        say("flooding");
        let all: Vec<_> = (0..4).map(|_| std::thread::spawn(connect)).collect();
        say(format!("got in: {}", all.into_iter().map(|t| t.join().unwrap()).sum::<u32>()));
    }

    /// A program that needs the broker now, one time after the other.
    fn again(time: Duration) {
        let (start, mut n, mut failed, mut longest) = (Instant::now(), 0, 0, Duration::ZERO);
        while start.elapsed() < time {
            let began = Instant::now();
            let answered = find().is_ok_and(|c| c.write(&Ask::Status.encode(), SHORT).is_ok() && c.read(&mut [0; 4096], Some(SHORT)).is_ok());
            (n, failed, longest) = (n + 1, failed + !answered as u32, longest.max(began.elapsed()));
            // Its four places are free again when the broker has seen it go.
            std::thread::sleep(Duration::from_millis(50));
        }
        say(format!("asked {n}, failed {failed}, longest {} ms", longest.as_millis()));
    }

    fn ask(a: Ask) {
        let c = find().unwrap();
        // It can be cut off before that.
        let _ = c.write(&a.encode(), SHORT);
        answers(&c, SHORT, |a| {
            say(match a {
                Answer::List { viewers, .. } => format!("list: {}", viewers.iter().map(|v| format!("{} {}", v.name, hex(&v.viewer))).collect::<Vec<_>>().join(", ")),
                a => format!("{a:?}"),
            });
            true
        });
    }

    /// A Mac: the whole inner connection. It says what the broker tells it, with the time in ms.
    fn viewer(n: &str, seconds: u64, folder: Option<&str>) {
        while folder.is_some_and(|f| std::path::Path::new(&format!("{f}\\wait")).exists()) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (c, start) = (find().unwrap(), Instant::now());
        let send = |b: &[u8]| c.write(&Ask::Data(b.to_vec()).encode(), SHORT).is_ok();
        c.write(&Ask::Carry.encode(), SHORT).unwrap();
        let mut hs = Some(ViewerHandshake::with_suite(&SECURE, secret(n), &format!("Mac {n}"), None, None));
        send(&hs.as_mut().unwrap().first_flight());
        let mut keys: Option<(Opener, Sealer)> = None;
        let (mut data, mut stream) = (vec![], None::<std::fs::File>);
        // The latest challenge, and the window whose picture came, with the time.
        let (mut challenge, mut open, mut shown) = ([0; 16], 0, None::<(u64, Instant)>);
        answers(&c, Duration::from_secs(8), |a| {
            let Answer::Data(d) = a else {
                say(format!("{} {a:?}", start.elapsed().as_millis()));
                return true;
            };
            data.extend(d);
            if hs.is_some() && data.len() > HOST_PREAMBLE_LEN + 2 {
                let len = u16::from_le_bytes([data[HOST_PREAMBLE_LEN], data[HOST_PREAMBLE_LEN + 1]]) as usize;
                let rest = data.split_off(HOST_PREAMBLE_LEN + 2 + len);
                let version = SECURE.parse_host_preamble(data[..HOST_PREAMBLE_LEN].try_into().unwrap()).unwrap();
                let mut h = hs.take().unwrap();
                h.read_msg2(&data[HOST_PREAMBLE_LEN + 2..], version).unwrap();
                data = rest;
                let m3 = h.write_msg3(0);
                let e = h.finish();
                keys = Some((Opener::new(e.recv_key()), Sealer::new(e.send_key())));
                send(&m3);
            }
            let Some((opener, sealer)) = &mut keys else { return true };
            while data.len() >= 4 && data.len() >= 4 + u32::from_le_bytes(data[..4].try_into().unwrap()) as usize {
                let len = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
                let mut m: Vec<u8> = data.drain(..4 + len).skip(4).collect();
                opener.open_in_place(&mut m).unwrap();
                match ToViewer::decode(&m).unwrap() {
                    ToViewer::Challenge(ch) => {
                        challenge = ch;
                        send(&sealer.seal(&ToBroker::Alive(ch).encode()));
                    }
                    ToViewer::InputDropped { drop, why } => {
                        say(format!("{} dropped {why:?}", start.elapsed().as_millis()));
                        send(&sealer.seal(&ToBroker::DropSeen(drop).encode()));
                    }
                    ToViewer::Screen(s) => {
                        open = if s.access == May::Control { s.prompt } else { 0 };
                        say(format!("{} screen {:?} {:?} {:?}", start.elapsed().as_millis(), s.kind, s.access, s.why));
                    }
                    ToViewer::Frame { prompt, frame_id, keyframe, data } => {
                        say(format!("{} frame {frame_id} of {prompt:x}: {} bytes{}", start.elapsed().as_millis(), data.len(), if keyframe { ", whole" } else { "" }));
                        if shown.is_none_or(|(p, _)| p != prompt) {
                            shown = Some((prompt, Instant::now()));
                            send(&sealer.seal(&ToBroker::Shown { prompt, frame_id }.encode()));
                        }
                        if let (true, Some(f)) = (keyframe, folder) {
                            stream = Some(std::fs::File::create(format!("{f}\\{frame_id}.h264")).unwrap());
                        }
                        if let Some(f) = &mut stream {
                            f.write_all(&data).unwrap();
                        }
                    }
                    m => say(format!("{} {m:?}", start.elapsed().as_millis())),
                }
            }
            for (name, other) in [("type", 0), ("type-wrong", 1)] {
                // The broker wants half a second after the picture.
                let Some(f) = folder.map(|f| std::path::Path::new(f).join(name)).filter(|_| open != 0 && shown.is_some_and(|(p, t)| p == open && t.elapsed().as_millis() > 700)) else { continue };
                let Ok(text) = std::fs::read_to_string(&f) else { continue };
                if std::fs::remove_file(&f).is_err() {
                    continue; // still being written
                }
                for c in text.chars() {
                    let (usage, modifiers) = usage(c);
                    let input = if c == '^' { Input::SecureAttention } else { Input::KeyPress { usage, modifiers } };
                    send(&sealer.seal(&ToBroker::Input { challenge, prompt: open ^ other, input }.encode()));
                    std::thread::sleep(Duration::from_millis(30));
                }
                let _ = std::fs::remove_file(f.with_file_name("next").join("wait"));
                say(format!("{} typed {} keys", start.elapsed().as_millis(), text.len()));
            }
            if folder.is_some_and(|f| std::fs::remove_file(format!("{f}\\ask")).is_ok()) {
                say(format!("{} asks for the sign-in field", start.elapsed().as_millis()));
                send(&sealer.seal(&ToBroker::ShowSignIn.encode()));
            }
            start.elapsed().as_secs() < seconds
        });
    }

    /// Compares two pictures, each by its folder and its number there. No number: the last one.
    fn pictures(a: (&str, Option<u32>), b: (&str, Option<u32>)) {
        let ((w, h, a), (w2, h2, b)) = (picture(a.0, a.1), picture(b.0, b.1));
        assert_eq!((w, h), (w2, h2));
        let (mut n, mut l, mut t, mut r, mut u) = (0, w, h, 0, 0);
        for i in (0..w * h).filter(|i| a[*i].abs_diff(b[*i]) > 40) {
            (n, l, t, r, u) = (n + 1, l.min(i % w), t.min(i / w), r.max(i % w), u.max(i / w));
        }
        say(format!("{n} pixels differ, from {l},{t} to {r},{u} of {w}x{h}"));
    }

    fn picture(folder: &str, number: Option<u32>) -> (usize, usize, Vec<u8>) {
        let mut files: Vec<u32> = std::fs::read_dir(folder).unwrap().filter_map(|f| f.unwrap().file_name().to_str()?.strip_suffix(".h264")?.parse().ok()).collect();
        files.sort();
        let start = *files.iter().rfind(|n| number.is_none_or(|m| **n <= m)).unwrap();
        let mut data = vec![];
        // The viewer can still be writing.
        let open = std::os::windows::fs::OpenOptionsExt::share_mode(std::fs::OpenOptions::new().read(true), 7).open(format!("{folder}\\{start}.h264"));
        std::io::Read::read_to_end(&mut open.unwrap(), &mut data).unwrap();
        let (w, h, mut all) = decode(&data).unwrap();
        assert_eq!(all.len(), pictures_in(&data).len(), "pictures from {start} on");
        let i = number.map_or(all.len() - 1, |m| (m - start) as usize);
        assert!(all.len() > i, "picture {number:?}: only {} from {start} on", all.len());
        (w, h, all.swap_remove(i))
    }

    /// The pictures of a stream one by one, each with what belongs before it. The decoder wants them like that.
    fn pictures_in(data: &[u8]) -> Vec<&[u8]> {
        let starts: Vec<usize> = data.windows(4).enumerate().filter(|(_, w)| w[..3] == [0, 0, 1]).map(|(i, _)| i).collect();
        let (mut all, mut begin, mut has) = (vec![], 0, false);
        for i in starts {
            // A part of a picture, and whether it is the first one of it. Anything else belongs to the next picture.
            let part = matches!(data[i + 3] & 31, 1 | 5);
            if has && (!part || data.get(i + 4).is_some_and(|b| b & 0x80 != 0)) {
                // A longer mark has one more zero.
                let end = if data[i - 1] == 0 { i - 1 } else { i };
                all.push(&data[begin..end]);
                (begin, has) = (end, false);
            }
            has |= part;
        }
        all.push(&data[begin..]);
        all
    }

    /// The brightness of every picture of a stream.
    fn decode(data: &[u8]) -> windows::core::Result<(usize, usize, Vec<Vec<u8>>)> {
        use windows::Win32::Media::MediaFoundation::*;
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
        // SAFETY: all objects are Windows' own, and every pointer is valid during its call.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
            let mft: IMFTransform = CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            // Otherwise it keeps some pictures back, and doesn't give all of them at the end.
            mft.GetAttributes()?.SetUINT32(&CODECAPI_AVLowLatencyMode, 1)?;
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            mft.SetInputType(0, &kind, 0)?;
            // The width and height in memory.
            let set = || -> windows::core::Result<(usize, usize)> {
                let mut i = 0;
                loop {
                    let t = mft.GetOutputAvailableType(0, i)?;
                    if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                        mft.SetOutputType(0, &t, 0)?;
                        let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
                        return Ok(((size >> 32) as usize, size as u32 as usize));
                    }
                    i += 1;
                }
            };
            let mut size = set()?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let (mut all, mut time) = (vec![], 0);
            let mut left = pictures_in(data).into_iter();
            let mut next = left.next();
            loop {
                if let Some(data) = next {
                    let (sample, buffer) = (MFCreateSample()?, MFCreateMemoryBuffer(data.len() as u32)?);
                    let mut to = std::ptr::null_mut();
                    buffer.Lock(&mut to, None, None)?;
                    std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
                    buffer.Unlock()?;
                    buffer.SetCurrentLength(data.len() as u32)?;
                    sample.AddBuffer(&buffer)?;
                    sample.SetSampleTime(time)?;
                    sample.SetSampleDuration(1_000_000)?;
                    match mft.ProcessInput(0, &sample, 0) {
                        // First it wants to give something back.
                        Err(e) if e.code() == MF_E_NOTACCEPTING => {}
                        r => {
                            r?;
                            time += 1_000_000;
                            next = left.next();
                            if next.is_none() {
                                mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
                                mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
                            }
                        }
                    }
                }
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(mft.GetOutputStreamInfo(0)?.cbSize)?)?;
                let mut out = [MFT_OUTPUT_DATA_BUFFER { pSample: std::mem::ManuallyDrop::new(Some(sample)), ..Default::default() }];
                let result = mft.ProcessOutput(0, &mut out, &mut 0);
                let [mut o] = out;
                let sample = std::mem::ManuallyDrop::take(&mut o.pSample).unwrap();
                drop(std::mem::ManuallyDrop::take(&mut o.pEvents));
                match result {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT && next.is_some() => continue,
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok((size.0, size.1, all)),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        size = set()?;
                        continue;
                    }
                    r => r?,
                }
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut from, mut len) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut from, None, Some(&mut len))?;
                all.push(std::slice::from_raw_parts(from, (len as usize).min(size.0 * size.1)).to_vec());
                buffer.Unlock()?;
            }
        }
    }

    /// The line at the top of the screen, with Windows' own letters: also where Segoe UI has none.
    fn line() {
        let names = ["Mac 1".to_string(), "W".repeat(32), "\u{9F8D}".repeat(32), "\u{1F600}".repeat(32), "\u{FDFD}".repeat(32), "\u{AC00}\u{0645}".repeat(16)];
        for name in &names {
            for (width, dpi) in [(640, 96), (800, 144), (1024, 96), (1024, 192), (1280, 288), (1920, 96), (1920, 192), (3840, 288)] {
                let (text, is, room) = measured(name, width, dpi).unwrap();
                let whole = text.ends_with("\u{201D} is controlling this screen through Glide") && text.chars().nth(1) == name.chars().next();
                say(format!("{} {width} at {dpi}: {is} of {room}, {} letters", if whole && is > 0 && is <= room { "fits" } else { "DOESN'T FIT" }, text.chars().count()));
            }
        }
    }

    fn crash(how: &str, ours: bool) {
        if ours {
            no_reports();
        }
        say("crashes");
        match how {
            // SAFETY: none, on purpose.
            "read" => say(unsafe { std::ptr::read_volatile(8 as *const u8) }),
            "abort" => std::process::abort(),
            _ => panic!("{how}?"),
        }
    }

    /// On an American keyboard; digits on the keypad.
    fn usage(c: char) -> (u16, u8) {
        let n = c as u16;
        match c {
            'a'..='z' => (n - 'a' as u16 + 4, 0),
            'A'..='Z' => (n - 'A' as u16 + 4, MOD_SHIFT),
            '1'..='9' => (n - '1' as u16 + 0x59, 0),
            '0' => (0x62, 0),
            '\n' => (0x28, 0),
            '\t' => (0x2B, 0),
            '^' => (0, 0), // not a key: see above
            _ => panic!("no key for {c:?}"),
        }
    }

    fn create(name: &str, rights: u32, flags: u32) -> windows::core::Result<Handle> {
        let (name, start) = (wide(name), Instant::now());
        loop {
            match unsafe { CreateFileW(PCWSTR(name.as_ptr()), rights, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(flags), None) } {
                // A busy pipe says nothing about what we may do.
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() && start.elapsed() < SHORT => std::thread::sleep(Duration::from_millis(10)),
                r => return r.map(Handle),
            }
        }
    }

    /// Lets the broker see nothing of who it is.
    fn anonymous() {
        let h = create(&own(), PIPE_CLIENT, SECURITY_SQOS_PRESENT.0 | SECURITY_ANONYMOUS.0).unwrap();
        let mut n = 0;
        let sent = unsafe { WriteFile(h.0, Some(&Ask::Status.encode()), Some(&mut n), None) };
        let mut buf = [0u8; 256];
        let got = sent.and_then(|_| unsafe { ReadFile(h.0, Some(&mut buf), Some(&mut n), None) });
        say(if got.is_ok() && n > 0 { "answered" } else { "disconnected" });
    }

    fn log() {
        use windows::Win32::System::EventLog::{DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_INFORMATION_TYPE};
        for (what, name) in [("the service", "GlideSecure"), ("the broker", "GlideSecureBroker")] {
            let (name, text) = (wide(name), wide("a false line"));
            result(what, unsafe {
                RegisterEventSourceW(PCWSTR::null(), PCWSTR(name.as_ptr())).and_then(|h| {
                    let r = ReportEventW(h, EVENTLOG_INFORMATION_TYPE, 0, 1, None, 0, Some(&[PCWSTR(text.as_ptr())]), None);
                    let _ = DeregisterEventSource(h);
                    r
                })
            });
        }
    }

    fn result<T>(what: &str, r: windows::core::Result<T>) {
        say(match r {
            Ok(_) => format!("{what}: allowed"),
            Err(e) => format!("{what}: refused {:#x}", e.code().0),
        });
    }

    /// What a handle may really do.
    fn granted(h: &Handle) -> u32 {
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtQueryObject(h: HANDLE, class: u32, info: *mut u32, len: u32, got: *mut u32) -> i32;
        }
        let mut basic = [0u32; 14];
        assert_eq!(unsafe { NtQueryObject(h.0, 0, basic.as_mut_ptr(), 56, std::ptr::null_mut()) }, 0);
        basic[1]
    }

    fn open(pipe: &str) {
        for (what, rights) in [("client", PIPE_CLIENT), ("read", GENERIC_READ.0), ("write", FILE_WRITE_DATA.0), ("generic", (GENERIC_READ | GENERIC_WRITE).0), ("change access", WRITE_DAC.0), ("take", WRITE_OWNER.0)] {
            let h = create(pipe, rights, 0);
            let got = h.as_ref().map_or(0, granted);
            result(what, h);
            if got != 0 {
                say(format!("{what} has {got:#x}"));
            }
        }
    }

    /// Everything but the access list is as the broker has it, so that only the list can be the reason if
    /// it is refused.
    fn serve(pipe: &str, seconds: u64, access: &str) {
        let access = Access::new(access).unwrap();
        match Conn::serve(pipe, &access, 255, false) {
            Err(e) => say(format!("refused: {e}")),
            Ok(c) => {
                say("created");
                // Whoever comes: is it anyone to be taken in, and what does it say?
                let c = std::sync::Arc::new(c);
                let c2 = c.clone();
                std::thread::spawn(move || loop {
                    if c2.accept().is_err() {
                        return;
                    }
                    let mut buf = [0u8; 256];
                    match c2.read_exact(&mut buf, Some(Duration::from_secs(1))) {
                        Ok(()) => say(format!("got {:?}", ToService::decode(&buf))),
                        Err(_) => say("a client came and said nothing"),
                    }
                    c2.next_client();
                });
                std::thread::sleep(Duration::from_secs(seconds));
                c.close();
            }
        }
    }

    /// How many connections stay open that say nothing, and after how long they are gone. It keeps its own
    /// ends of all of them.
    fn crowd(n: usize) {
        let connect = |_| {
            (0..100).find_map(|_| find().ok().or_else(|| {
                std::thread::sleep(Duration::from_millis(5));
                None
            }))
        };
        let all: Vec<_> = (0..n).filter_map(connect).collect();
        say(format!("connected: {}", all.len()));
        let open = |wait| all.iter().filter(|c| c.read(&mut [0; 64], Some(wait)) == Err(Stop::TimedOut)).count();
        say(format!("open: {}", open(Duration::from_millis(100))));
        std::thread::sleep(Duration::from_secs(6));
        // They got an answer first.
        open(Duration::from_millis(10));
        say(format!("open later: {}", open(Duration::from_millis(100))));
        std::thread::sleep(Duration::from_secs(8));
    }

    /// Keeps its ends of two connections, whatever the broker does with the others. In one of them a read
    /// waits all the time.
    fn hold(seconds: u64) {
        let (quiet, reads) = (find().unwrap(), std::sync::Arc::new(find().unwrap()));
        reads.write(&Ask::Carry.encode(), SHORT).unwrap();
        let c = reads.clone();
        std::thread::spawn(move || {
            let end = c.read(&mut [0; 64], None);
            say(format!("the read ended: {}", end.is_err()));
        });
        std::thread::sleep(Duration::from_millis(200));
        say("holding");
        std::thread::sleep(Duration::from_secs(seconds));
        drop((quiet, reads));
    }

    /// As much as it can.
    fn junk() {
        let c = find().unwrap();
        c.write(&Ask::Carry.encode(), SHORT).unwrap();
        let (block, mut sent) = (Ask::Data(vec![7; 60_000]).encode(), 0);
        while sent < 100 << 20 && c.write(&block, SHORT).is_ok() {
            sent += block.len();
        }
        say(format!("sent {}", if sent < 1 << 20 { "less than 1 MB".into() } else { format!("{} kB", sent >> 10) }));
    }

    /// What a process may do.
    fn token(pid: u32) {
        unsafe {
            let p = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).unwrap());
            let mut t = HANDLE::default();
            OpenProcessToken(p.0, TOKEN_QUERY, &mut t).unwrap();
            let t = Handle(t);
            let (mut buf, mut n) = (vec![0u64; 1024], 0);
            GetTokenInformation(t.0, TokenPrivileges, Some(buf.as_mut_ptr().cast()), 8192, &mut n).unwrap();
            let p = &*buf.as_ptr().cast::<TOKEN_PRIVILEGES>();
            let names = std::slice::from_raw_parts(p.Privileges.as_ptr(), p.PrivilegeCount as usize).iter().map(|l| {
                let (mut name, mut len) = ([0u16; 64], 64);
                LookupPrivilegeNameW(PCWSTR::null(), &l.Luid, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut len).unwrap();
                String::from_utf16_lossy(&name[..len as usize])
            });
            say(format!("account {}", who(&t).unwrap().0));
            say(format!("privileges {}", names.collect::<Vec<_>>().join(" ")));
            GetTokenInformation(t.0, TokenRestrictedSids, Some(buf.as_mut_ptr().cast()), 8192, &mut n).unwrap();
            say(format!("restricting SIDs {}", (*buf.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount));
        }
    }

    fn process(pid: u32) {
        for (what, rights) in [
            ("read memory", PROCESS_VM_READ), ("write memory", PROCESS_VM_WRITE | PROCESS_VM_OPERATION), ("start thread", PROCESS_CREATE_THREAD), ("copy handles", PROCESS_DUP_HANDLE),
            ("end", PROCESS_TERMINATE), ("change access", PROCESS_WRITE_DAC),
        ] {
            result(what, unsafe { OpenProcess(rights, false, pid) }.map(Handle));
        }
    }

    /// Whether the token of a process opens the broker's process for copying handles.
    fn copy_handles_as(pid: u32, broker: u32) {
        unsafe {
            debug();
            let p = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).unwrap());
            let (mut t, mut own) = (HANDLE::default(), HANDLE::default());
            OpenProcessToken(p.0, TOKEN_QUERY | TOKEN_DUPLICATE, &mut t).unwrap();
            let t = Handle(t);
            DuplicateTokenEx(t.0, TOKEN_QUERY | TOKEN_IMPERSONATE, None, SecurityImpersonation, TokenImpersonation, &mut own).unwrap();
            let own = Handle(own);
            SetThreadToken(None, Some(own.0)).unwrap();
            let opened = OpenProcess(PROCESS_DUP_HANDLE, false, broker).map(Handle);
            RevertToSelf().unwrap();
            result("copy handles", opened);
        }
    }

    /// SeDebugPrivilege, which administrators and SYSTEM have but don't use on their own.
    unsafe fn debug() {
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn RtlAdjustPrivilege(privilege: u32, on: u8, thread: u8, was: *mut u8) -> i32;
        }
        let mut was = 0;
        assert_eq!(unsafe { RtlAdjustPrivilege(20, 1, 0, &mut was) }, 0);
    }

    /// What the broker's process can do with the memory that the pictures are in: it has a view of it and no handle.
    /// A view can get more rights only if the handle that it was made with had them. For an administrator who may
    /// look into other programs.
    fn memory(pid: u32) {
        let mut at = 0usize;
        unsafe {
            debug();
            let p = Handle(OpenProcess(PROCESS_VM_OPERATION | PROCESS_QUERY_INFORMATION, false, pid).unwrap());
            let mut m = MEMORY_BASIC_INFORMATION::default();
            while VirtualQueryEx(p.0, Some(at as *const _), &mut m, size_of_val(&m)) != 0 {
                if m.Type == MEM_MAPPED && m.RegionSize == MEMORY {
                    say(format!("the memory: {:#x}, made with {:#x}", m.Protect.0, m.AllocationProtect.0));
                    let mut old = PAGE_PROTECTION_FLAGS::default();
                    result("write", VirtualProtectEx(p.0, m.BaseAddress, 4096, PAGE_READWRITE, &mut old));
                }
                at = m.BaseAddress as usize + m.RegionSize;
            }
        }
    }

    fn at_the_pc(session: u32, text: &str) {
        let (mut own, mut there) = (HANDLE::default(), HANDLE::default());
        let exe = std::env::current_exe().unwrap();
        let mut line = wide(&format!("\"{}\" C:\\secure-probe\\typed-here.txt type-here {text}", exe.display()));
        let mut desktop = wide(r"winsta0\Winlogon");
        unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own).unwrap();
            DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut there).unwrap();
            SetTokenInformation(there, TokenSessionId, (&raw const session).cast(), 4).unwrap();
            let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
            let mut pi = PROCESS_INFORMATION::default();
            CreateProcessAsUserW(Some(there), None, Some(PWSTR(line.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, None, &si, &mut pi).unwrap();
            WaitForSingleObject(pi.hProcess, 10_000);
            let mut code = 9;
            GetExitCodeProcess(pi.hProcess, &mut code).unwrap();
            say(format!("typed: {code}"));
        }
    }

    /// Letters as they are, whatever the keyboard layout. "$" is Enter.
    fn type_here(text: &str) {
        for c in text.encode_utf16() {
            let enter = c == u16::from(b'$');
            let key = |up| {
                let flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
                let ki = if enter { KEYBDINPUT { wVk: VK_RETURN, dwFlags: flags, ..Default::default() } } else { KEYBDINPUT { wScan: c, dwFlags: flags | KEYEVENTF_UNICODE, ..Default::default() } };
                INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
            };
            assert_eq!(unsafe { SendInput(&[key(false), key(true)], size_of::<INPUT>() as i32) }, 2);
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    const KEY: &str = r"C:\secure-probe\key.txt";
    const MARK: &str = r"C:\secure-probe\mark.txt";

    fn press(session: u32) {
        let mark = std::fs::File::create(MARK).unwrap();
        let handle = HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&mark));
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }.unwrap();
        // To know that the search finds one.
        say(format!("a handle to hand down: {}", marked()));
        let start = Instant::now();
        result("press", past_the_clock(session, PastClock::AnyKey).map_err(|e| windows::core::Error::new(windows::core::HRESULT(-1), e)));
        say(format!("ms {}", start.elapsed().as_millis()));
    }

    /// Has this process a handle to the file MARK?
    fn marked() -> bool {
        (4..0x4000).step_by(4).map(|n| HANDLE(n as *mut _)).any(|h| {
            let mut name = [0u16; 260];
            let n = unsafe { if GetFileType(h) == FILE_TYPE_DISK { GetFinalPathNameByHandleW(h, &mut name, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) } else { 0 } };
            String::from_utf16_lossy(&name[..(n as usize).min(260)]).ends_with(MARK)
        })
    }

    /// In the place of the program that presses the key: what was it given? It stays until it is ended.
    pub fn key() {
        // Before it opens anything itself.
        let marked = marked();
        OUT.set(std::fs::File::create(KEY).unwrap()).unwrap();
        say(format!("path {}", std::env::current_exe().unwrap().display()));
        say(format!("handed down: {marked}"));
        token(std::process::id());
        unsafe {
            let mut t = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t).unwrap();
            let (t, mut elevated, mut buf, mut n) = (Handle(t), TOKEN_ELEVATION::default(), [0u64; 16], 0);
            GetTokenInformation(t.0, TokenElevation, Some((&raw mut elevated).cast()), 4, &mut n).unwrap();
            GetTokenInformation(t.0, TokenIntegrityLevel, Some(buf.as_mut_ptr().cast()), 128, &mut n).unwrap();
            let label = (*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            let level = *GetSidSubAuthority(label, *GetSidSubAuthorityCount(label) as u32 - 1);
            let (mut sid, mut len, mut admin) = ([0u64; 9], 72, windows::core::BOOL(1));
            let sid = PSID(sid.as_mut_ptr().cast());
            CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(sid), &mut len).unwrap();
            CheckTokenMembership(None, sid, &mut admin).unwrap();
            say(format!("elevated {}, administrator {}, level {level:#x}", elevated.TokenIsElevated, admin.0));
        }
        say(format!("starts another program: {}", std::process::Command::new(r"C:\Windows\System32\whoami.exe").status().is_ok()));
        say("done");
        std::thread::sleep(Duration::from_secs(60));
        say("still there");
    }

    fn file(path: &str) {
        for (what, rights) in [("read", FILE_GENERIC_READ.0), ("write", FILE_WRITE_DATA.0), ("delete", DELETE.0), ("change access", WRITE_DAC.0), ("take", WRITE_OWNER.0)] {
            result(what, create(path, rights, FILE_FLAG_BACKUP_SEMANTICS.0));
        }
    }
}

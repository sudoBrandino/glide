//! Security-key forwarding in the viewer (SECURITY_KEYS.md §9 phase 5; PROTOCOL.md §7, kind 1
//! ssh-agent): the I/O around `seckey::driver::Driver` for the connected session.
//!
//! - **Receive thread:** the host's §7 messages go straight into the driver (`Link::incoming`),
//!   under its lock. The driver's state is bounded whatever the host sends (`ViewerChannels`), so
//!   no queue grows here; the session thread is only poked.
//! - **Session thread** (`glide-seckey`, one per connection): writes what the driver hands back,
//!   `SkEnable` / `SkClose` / `SkAck` with the control messages (`Sender::send_plaintext`) and
//!   `SkData` only when no input or control message waits (`Sender::send_bulk_plaintext`, like a
//!   file chunk; §7.5 "Priority"); runs the driver's `Work`; and posts what the user should see to
//!   the window (`WM_APP_SECKEY`: toasts, the menu and the key indicator).
//! - **Agent connections:** one per channel, to the Windows OpenSSH agent's pipe
//!   (`\\.\pipe\openssh-ssh-agent`, also served by agents that stand in for it), each on a thread
//!   of its own (`glide-sk-agent`): write one request, read one answer, report it. The agent
//!   protocol is strictly request and answer, and the filter keeps one request in flight per
//!   channel, so a synchronous pipe handle is enough. No pipe: the channel is refused (reason 3).
//!   A closed channel cancels the blocked read (`CancelSynchronousIo`): a signature can wait a
//!   long time for a touch. The pipe is opened at identification level only, so whatever serves it
//!   can't act as this user.
//! - **The dialog** (`win::seckey_prompt`) runs on a thread of its own (`glide-sk-confirm`); the
//!   driver allows one at a time.
//! - **Everything ends with the session** (`disconnected`): agent connections close, the dialog is
//!   cancelled, and the next connection starts with forwarding off.
//!
//! Test hook (`test-hooks` builds only): `GLIDE_SECKEY_CONFIRM` answers the dialog
//! (`win::seckey_prompt`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
use windows::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::net::Sender;
use crate::seckey::agent::AGENT_ANSWER_MAX;
use crate::seckey::confirm::{Answer, Confirmer};
use crate::seckey::driver::{Driver, Work};
use crate::seckey::SkMsg;
use crate::viewer::session::AtWork;

/// Posted to the viewer window with a `Vec<Notice>` (`uimsg`).
pub const WM_APP_SECKEY: u32 = WM_APP + 0x90;

/// The Windows OpenSSH agent's pipe (what `ssh.exe` uses when `SSH_AUTH_SOCK` isn't set).
const AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";
/// How long to wait while every instance of the agent's pipe is busy.
const PIPE_BUSY_WAIT: Duration = Duration::from_secs(2);
/// The PC's `known_hosts` is read up to this size (names for host keys in the dialog).
const KNOWN_HOSTS_MAX: u64 = 4 << 20;

enum Wake {
    /// The driver has something to write or do.
    Poke,
    /// The session ended.
    Stop,
    Connected { channel: u32, worker: u64, ok: bool },
    Answer { channel: u32, worker: u64, bytes: Vec<u8> },
    Closed { channel: u32, worker: u64 },
    Dialog { id: u64, answer: Answer },
}

/// One connection's forwarding: what the receive thread and the window talk to.
pub struct Link {
    driver: Mutex<Driver>,
    wake: Mutex<mpsc::Sender<Wake>>,
    /// A `Poke` is queued and not yet taken: further ones would add nothing.
    poked: AtomicBool,
}

impl Link {
    /// A §7 message from the host (the receive thread).
    pub fn incoming(&self, msg: SkMsg) {
        self.driver.lock().unwrap().host(msg, Instant::now());
        self.poke();
    }

    fn poke(&self) {
        if !self.poked.swap(true, Ordering::SeqCst) {
            let _ = self.wake.lock().unwrap().send(Wake::Poke);
        }
    }

    fn send(&self, w: Wake) {
        let _ = self.wake.lock().unwrap().send(w);
    }
}

/// The connected session's link, for the window (menu, indicator).
static CURRENT: Mutex<Option<Arc<Link>>> = Mutex::new(None);

/// A connection started. `usable`: the kinds this session may use (`seckey::usable_kinds`; 0 when
/// the ClientHello didn't carry bit 17): None, and nothing runs, when ssh-agent isn't among them.
/// `host_label`: the viewer's own record of the host (saved name or address), for the dialog and
/// the menu. `hwnd`: the viewer window (dialog owner, notices).
pub fn connected(sender: Sender, usable: u32, host_label: String, hwnd: isize, at_work: AtWork) -> Option<Arc<Link>> {
    if crate::seckey::implemented(usable) == 0 {
        return None;
    }
    crate::viewer_log!("security keys: ssh-agent forwarding available in this session if the host offers it (off until switched on)");
    let (tx, rx) = mpsc::channel();
    // known_hosts is read once, on this session's own thread: the driver names host keys from
    // the copy, so a dialog never reads a file under the driver lock (on the receive thread).
    let known: Arc<OnceLock<Option<String>>> = Arc::new(OnceLock::new());
    let names = known.clone();
    let driver = Driver::new(usable, host_label, move || names.get().cloned().flatten());
    let link = Arc::new(Link { driver: Mutex::new(driver), wake: Mutex::new(tx), poked: AtomicBool::new(false) });
    let l = link.clone();
    let spawned = std::thread::Builder::new().name("glide-seckey".into()).spawn(move || {
        let _ = known.set(read_known_hosts());
        run(l, rx, sender, hwnd);
        drop(at_work); // everything has stopped
    });
    if let Err(e) = spawned {
        crate::viewer_log!("security keys: can't start the session thread: {e}");
        return None;
    }
    *CURRENT.lock().unwrap() = Some(link.clone());
    Some(link)
}

/// Sends a dialog's answer when dropped, whatever happened on the dialog thread.
struct Reply {
    link: Arc<Link>,
    id: u64,
    answer: Answer,
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.link.send(Wake::Dialog { id: self.id, answer: self.answer });
    }
}

/// The connection ended: everything stops (agent connections, the dialog), nothing carries over.
pub fn disconnected() {
    if let Some(l) = CURRENT.lock().unwrap().take() {
        l.send(Wake::Stop);
    }
}

fn current() -> Option<Arc<Link>> {
    CURRENT.lock().unwrap().clone()
}

/// The session menu's switch: None when the host doesn't offer ssh-agent (no item), else the
/// host's name as the viewer knows it and whether forwarding is on.
pub fn menu_item() -> Option<(String, bool)> {
    let l = current()?;
    let d = l.driver.lock().unwrap();
    d.offered().then(|| (d.host_label().to_string(), d.forwarding()))
}

/// Forwarding is on in this session (the key indicator).
pub fn forwarding() -> bool {
    current().is_some_and(|l| l.driver.lock().unwrap().forwarding())
}

/// The menu's switch was used. Returns the toast, or None if there is no session to change.
pub fn toggle() -> Option<String> {
    let l = current()?;
    let (on, host) = {
        let mut d = l.driver.lock().unwrap();
        if !d.offered() {
            return None;
        }
        let on = !d.forwarding();
        d.set_forwarding(on, Instant::now());
        (d.forwarding(), d.host_label().to_string())
    };
    l.poke();
    let host = crate::seckey::confirm::display_safe(&host, 40);
    Some(if on {
        format!("\u{1F511} This PC's security keys can be used on {host} for this session; each signature asks first")
    } else {
        format!("Security keys: {host} can no longer use this PC's keys")
    })
}

/// The PC's own `~/.ssh/known_hosts` (for host key names in the dialog). The host can't touch it.
fn read_known_hosts() -> Option<String> {
    use std::io::Read;
    let path = std::path::PathBuf::from(std::env::var_os("USERPROFILE")?).join(".ssh").join("known_hosts");
    let mut s = String::new();
    std::fs::File::open(path).ok()?.take(KNOWN_HOSTS_MAX).read_to_string(&mut s).ok()?;
    Some(s)
}

/// The session thread (see the module comment).
fn run(link: Arc<Link>, rx: mpsc::Receiver<Wake>, sender: Sender, hwnd: isize) {
    let mut workers: HashMap<u32, Worker> = HashMap::new();
    let mut dialogs: HashMap<u64, Arc<AtomicBool>> = HashMap::new();
    let mut next_worker = 0u64;
    let mut refused_logged = false;
    while let Ok(w) = rx.recv() {
        link.poked.store(false, Ordering::SeqCst);
        let now = Instant::now();
        let current = |workers: &HashMap<u32, Worker>, channel: u32, worker: u64| workers.get(&channel).is_some_and(|w| w.id == worker);
        {
            let mut d = link.driver.lock().unwrap();
            match w {
                Wake::Poke => {}
                Wake::Stop => break,
                Wake::Connected { channel, worker, ok } => {
                    if current(&workers, channel, worker) {
                        if !ok {
                            workers.remove(&channel);
                        }
                        d.connected(channel, ok, now);
                    }
                }
                Wake::Answer { channel, worker, bytes } => {
                    if current(&workers, channel, worker) {
                        d.agent_answer(channel, &bytes, now);
                    }
                }
                Wake::Closed { channel, worker } => {
                    if current(&workers, channel, worker) {
                        workers.remove(&channel);
                        d.agent_closed(channel, now);
                    }
                }
                Wake::Dialog { id, answer } => {
                    dialogs.remove(&id);
                    d.answered(id, answer, now);
                }
            }
        }
        let (work, notices) = {
            let mut d = link.driver.lock().unwrap();
            (d.take_work(), d.take_notices())
        };
        for w in work {
            match w {
                Work::Connect { channel } => {
                    next_worker += 1;
                    if let Some(old) = workers.insert(channel, Worker::spawn(channel, next_worker, &link)) {
                        old.stop();
                    }
                }
                Work::Request { channel, bytes } => match workers.get(&channel) {
                    Some(w) => w.request(bytes),
                    None => {
                        // Not expected (the driver connects first): treat it as a closed agent.
                        link.driver.lock().unwrap().agent_closed(channel, Instant::now());
                        link.poke();
                    }
                },
                Work::Disconnect { channel } => {
                    if let Some(w) = workers.remove(&channel) {
                        w.stop();
                    }
                }
                Work::Ask { id, text } => {
                    let cancel = Arc::new(AtomicBool::new(false));
                    dialogs.insert(id, cancel.clone());
                    let l = link.clone();
                    let spawned = std::thread::Builder::new().name("glide-sk-confirm".into()).spawn(move || {
                        // The answer goes back even if the dialog panics (as Cancelled), so the
                        // policy never stays stuck with a dialog that is gone.
                        let mut reply = Reply { link: l, id, answer: Answer::Cancelled };
                        reply.answer = super::seckey_prompt::WindowConfirmer { owner: hwnd }.ask(&text, &cancel);
                    });
                    if spawned.is_err() {
                        // No dialog was shown: not a denial (it mustn't count towards the limit).
                        link.send(Wake::Dialog { id, answer: Answer::Cancelled });
                    }
                }
                Work::CancelAsk { id } => {
                    if let Some(c) = dialogs.get(&id) {
                        c.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        if !notices.is_empty() {
            let _ = super::uimsg::post(hwnd, WM_APP_SECKEY, notices);
        }
        // The driver's messages for the host: control first, SkData behind input and control.
        loop {
            let ctl = link.driver.lock().unwrap().poll_control();
            let (msg, bulk) = match ctl {
                Some(m) => (m, false),
                None => match link.driver.lock().unwrap().poll_data() {
                    Some(m) => (m, true),
                    None => break,
                },
            };
            let pt = msg.encode();
            let r = if bulk { sender.send_bulk_plaintext(&pt) } else { sender.send_plaintext(&pt) };
            match r {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    // A managed session's grant refuses it (the transport filter): nothing written.
                    if !refused_logged {
                        crate::viewer_log!("security keys: not allowed in this session ({msg:?})");
                        refused_logged = true;
                    }
                }
                Err(_) => break, // the connection is gone; `disconnected` follows
            }
        }
    }
    for (_, w) in workers.drain() {
        w.stop();
    }
    for (_, c) in dialogs.drain() {
        c.store(true, Ordering::SeqCst);
    }
    crate::viewer_log!("security keys: session ended");
}

/// One channel's agent connection, on its own thread.
struct Worker {
    id: u64,
    requests: mpsc::Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    fn spawn(channel: u32, id: u64, link: &Arc<Link>) -> Worker {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let stop = Arc::new(AtomicBool::new(false));
        let (l, st) = (link.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("glide-sk-agent".into())
            .spawn(move || {
                let pipe = match AgentPipe::open() {
                    Ok(p) => p,
                    Err(e) => {
                        crate::viewer_log!("security keys: channel {channel}: {e}");
                        l.send(Wake::Connected { channel, worker: id, ok: false });
                        return;
                    }
                };
                l.send(Wake::Connected { channel, worker: id, ok: true });
                while let Ok(req) = rx.recv() {
                    if st.load(Ordering::SeqCst) {
                        return;
                    }
                    match pipe.transact(&req) {
                        Ok(bytes) => l.send(Wake::Answer { channel, worker: id, bytes }),
                        Err(e) => {
                            if !st.load(Ordering::SeqCst) {
                                crate::viewer_log!("security keys: channel {channel}: agent connection ended ({e})");
                                l.send(Wake::Closed { channel, worker: id });
                            }
                            return;
                        }
                    }
                }
            });
        let thread = match thread {
            Ok(t) => Some(t),
            Err(e) => {
                crate::viewer_log!("security keys: can't start an agent connection: {e}");
                link.send(Wake::Connected { channel, worker: id, ok: false });
                None
            }
        };
        Worker { id, requests: tx, stop, thread }
    }

    fn request(&self, bytes: Vec<u8>) {
        let _ = self.requests.send(bytes);
    }

    /// Close the connection: the thread ends after its current request, which is cancelled if it
    /// is blocked on the pipe (a signature waiting for a touch).
    fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        drop(self.requests);
        if let Some(t) = &self.thread {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: the JoinHandle keeps the thread handle open for this call. It fails harmlessly
            // (ERROR_NOT_FOUND) when the thread isn't in a synchronous I/O call.
            let _ = unsafe { CancelSynchronousIo(HANDLE(t.as_raw_handle())) };
        }
    }
}

/// A synchronous client handle to the agent's pipe.
struct AgentPipe(HANDLE);

// The handle is used by the one worker thread that owns it.
unsafe impl Send for AgentPipe {}

impl Drop for AgentPipe {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl AgentPipe {
    /// Connect to the agent (waiting up to `PIPE_BUSY_WAIT` while all instances are busy).
    fn open() -> Result<AgentPipe, String> {
        let name: Vec<u16> = AGENT_PIPE.encode_utf16().chain(std::iter::once(0)).collect();
        let deadline = Instant::now() + PIPE_BUSY_WAIT;
        loop {
            // Identification level: the server may check who we are, never act as us.
            let flags = FILE_FLAGS_AND_ATTRIBUTES(SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0);
            // SAFETY: `name` is a NUL-terminated wide string that outlives the call.
            let r = unsafe { CreateFileW(PCWSTR(name.as_ptr()), (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, flags, None) };
            match r {
                Ok(h) => {
                    let mut pid = 0u32;
                    // SAFETY: h is the pipe just opened.
                    if unsafe { GetNamedPipeServerProcessId(h, &mut pid) }.is_ok() {
                        crate::viewer_log!("security keys: connected to the SSH agent (process {pid})");
                    }
                    return Ok(AgentPipe(h));
                }
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() && Instant::now() < deadline => unsafe {
                    // SAFETY: as above.
                    let _ = WaitNamedPipeW(PCWSTR(name.as_ptr()), 250);
                },
                Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Err("no SSH agent is running on this PC (the OpenSSH Authentication Agent service)".into()),
                Err(e) => return Err(format!("can't connect to the SSH agent: {}", e.message())),
            }
        }
    }

    fn write_all(&self, mut b: &[u8]) -> Result<(), String> {
        while !b.is_empty() {
            let mut n = 0u32;
            // SAFETY: the handle is open; `b` outlives the synchronous call.
            unsafe { WriteFile(self.0, Some(b), Some(&mut n), None) }.map_err(|e| e.message())?;
            if n == 0 {
                return Err("wrote nothing".into());
            }
            b = &b[n as usize..];
        }
        Ok(())
    }

    fn read_exact(&self, buf: &mut [u8]) -> Result<(), String> {
        let mut got = 0;
        while got < buf.len() {
            let mut n = 0u32;
            // SAFETY: as above.
            unsafe { ReadFile(self.0, Some(&mut buf[got..]), Some(&mut n), None) }.map_err(|e| e.message())?;
            if n == 0 {
                return Err("the agent closed the connection".into());
            }
            got += n as usize;
        }
        Ok(())
    }

    /// Write one request, read one answer: its length, then that many bytes (only the length
    /// when it is 0 or over `AGENT_ANSWER_MAX`: the filter refuses it and closes the channel).
    fn transact(&self, req: &[u8]) -> Result<Vec<u8>, String> {
        self.write_all(req)?;
        let mut answer = vec![0u8; 4];
        self.read_exact(&mut answer)?;
        let len = u32::from_be_bytes([answer[0], answer[1], answer[2], answer[3]]) as usize;
        if len == 0 || len > AGENT_ANSWER_MAX {
            return Ok(answer);
        }
        answer.resize(4 + len, 0);
        self.read_exact(&mut answer[4..])?;
        Ok(answer)
    }
}

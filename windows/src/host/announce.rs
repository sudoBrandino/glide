//! Tells the local network that this computer waits to be paired: `_glide._tcp` over multicast DNS
//! (docs/PRIVACY.md). Only while the pairing window is open and never otherwise, with the computer's name
//! and port and nothing else (no TXT record). A viewer uses it to find the address; the six digits
//! still decide who is paired.
//!
//! Windows' own DNS client does it there, Avahi's `avahi-publish-service` on Linux. Without them, or if they
//! refuse, pairing works as before by typing the address.

use super::trust::PairingWindow;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How soon the announcement ends after the window closed.
const CHECK: Duration = Duration::from_millis(250);

/// Starts an announcement; dropping what it returns ends it. None = this computer can't.
pub type Start = Box<dyn Fn() -> Option<Box<dyn std::any::Any>> + Send + Sync>;

/// Announces this computer while a pairing window is open.
pub struct Announcer {
    start: Start,
    /// A thread follows the window.
    running: Mutex<bool>,
}

impl Announcer {
    pub fn new(start: Start) -> Arc<Announcer> {
        Arc::new(Announcer { start, running: Mutex::new(false) })
    }

    /// Call after opening `window`: announces until it is closed, by whatever closed it.
    pub fn follow(self: &Arc<Self>, window: &Arc<PairingWindow>) {
        let mut running = self.running.lock().unwrap();
        if *running {
            return; // it sees that the window is open (again)
        }
        let (me, window) = (self.clone(), window.clone());
        *running = std::thread::Builder::new().name("announce".into()).spawn(move || me.run(&window)).is_ok();
    }

    fn run(&self, window: &PairingWindow) {
        loop {
            if window.is_open(Instant::now()) {
                let _announced = (self.start)();
                while window.is_open(Instant::now()) {
                    std::thread::sleep(CHECK);
                }
            }
            // Under the lock: `follow` either starts a new thread or this one goes on.
            let mut running = self.running.lock().unwrap();
            if !window.is_open(Instant::now()) {
                *running = false;
                return;
            }
        }
    }
}

/// May this host be announced? Only where another computer in the local network can reach it: not with
/// `--tailscale-only`, nor listening on this computer or on its Tailscale address alone.
pub fn reachable_nearby(tailscale_only: bool, bind: Option<&str>) -> bool {
    use std::net::IpAddr;
    let bound = bind.and_then(|b| b.trim_matches(['[', ']']).parse::<IpAddr>().ok());
    !tailscale_only
        && !bound.is_some_and(|ip| match ip {
            IpAddr::V4(v4) => v4.is_loopback() || (v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64),
            IpAddr::V6(v6) => v6.is_loopback() || v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        })
}

/// The name as one DNS label: at most 63 bytes, without the characters that mean something in one.
pub fn label(name: &str) -> String {
    let clean: String = name.chars().map(|c| if c == '.' || c == '\\' || c.is_control() { ' ' } else { c }).collect();
    let mut out = String::new();
    for c in clean.trim().chars() {
        if out.len() + c.len_utf8() > 63 {
            break;
        }
        out.push(c);
    }
    let out = out.trim_end();
    if out.is_empty() { "Glide".into() } else { out.into() }
}

/// Announces `name` on `port` with what the system has for it.
#[cfg(any(windows, target_os = "linux"))]
pub fn system(name: &str, port: u16) -> Start {
    let name = label(name);
    Box::new(move || match sys::Announced::start(&name, port) {
        Ok(a) => {
            super::log("announcing this computer in the local network while pairing is open");
            Some(Box::new(a) as Box<dyn std::any::Any>)
        }
        Err(e) => {
            super::log(&format!("not announcing this computer in the local network ({e}); type its address on the other device"));
            None
        }
    })
}

/// This computer's name in the network, without ".local".
#[cfg(any(windows, target_os = "linux"))]
pub use sys::host_name;

#[cfg(target_os = "linux")]
mod sys {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    pub fn host_name() -> Result<String, String> {
        std::fs::read_to_string("/proc/sys/kernel/hostname").map(|n| n.trim().to_string()).map_err(|e| e.to_string())
    }

    /// `avahi-publish-service` announces for as long as it runs.
    pub struct Announced(Child);

    impl Announced {
        pub fn start(name: &str, port: u16) -> Result<Announced, String> {
            Self::with("avahi-publish-service", name, port)
        }

        pub fn with(program: &str, name: &str, port: u16) -> Result<Announced, String> {
            let mut c = Command::new(program);
            c.args(["--", name, "_glide._tcp", &port.to_string()]);
            c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            // It ends with this host, however that ends (the thread that starts it lives as long as it does).
            // SAFETY: prctl is async-signal-safe and only sets a flag of the child.
            unsafe {
                c.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
            c.spawn().map(Announced).map_err(|e| format!("{program}: {e}"))
        }
    }

    impl Drop for Announced {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant};
    use windows::Win32::NetworkManagement::Dns::*;
    use windows::Win32::System::SystemInformation::{ComputerNamePhysicalDnsHostname, GetComputerNameExW};
    use windows::core::{HSTRING, PCWSTR, PWSTR};

    /// `DNS_REQUEST_PENDING`: the answer comes through the callback.
    const PENDING: u32 = 9506;

    /// A service registered with Windows' DNS client. The request, its instance and `tx` are freed only when the
    /// callback came for every call that was accepted; otherwise they are left to Windows.
    pub struct Announced {
        request: Box<DNS_SERVICE_REGISTER_REQUEST>,
        done: Receiver<u32>,
        /// What the callback sends through.
        tx: *mut Sender<u32>,
        /// Calls whose callback hasn't come yet: Windows may still use the memory.
        outstanding: u32,
    }

    unsafe extern "system" fn completed(status: u32, context: *const core::ffi::c_void, instance: *const DNS_SERVICE_INSTANCE) {
        // SAFETY: `context` is `Announced::tx`, freed only after this sent its answer; `instance` is ours to free.
        unsafe {
            if !instance.is_null() {
                DnsServiceFreeInstance(instance);
            }
            // Its own sender: once the answer is out, `tx` may be freed while `send` still runs.
            let tx = (*(context as *const Sender<u32>)).clone();
            let _ = tx.send(status);
        }
    }

    pub fn host_name() -> Result<String, String> {
        let mut buf = [0u16; 256];
        let mut n = buf.len() as u32;
        // SAFETY: `buf` has room for `n` characters.
        unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, Some(PWSTR(buf.as_mut_ptr())), &mut n) }.map_err(|e| crate::host::win::hr(&e))?;
        Ok(String::from_utf16_lossy(&buf[..n as usize]))
    }

    impl Announced {
        pub fn start(name: &str, port: u16) -> Result<Announced, String> {
            let service = HSTRING::from(format!("{name}._glide._tcp.local"));
            let host = HSTRING::from(format!("{}.local", host_name()?));
            // SAFETY: the strings outlive the call, which copies them. No address: Windows answers with this
            // computer's own. No properties: nothing but the name and the port.
            let instance = unsafe { DnsServiceConstructInstance(&service, &host, None, None, port, 0, 0, 0, std::ptr::null::<PCWSTR>(), std::ptr::null::<PCWSTR>()) };
            if instance.is_null() {
                return Err("Windows didn't take the name".into());
            }
            let (tx, done) = channel();
            let tx = Box::into_raw(Box::new(tx));
            let request = Box::new(DNS_SERVICE_REGISTER_REQUEST {
                Version: DNS_QUERY_REQUEST_VERSION1.0,
                InterfaceIndex: 0,
                pServiceInstance: instance,
                pRegisterCompletionCallback: Some(completed),
                pQueryContext: tx.cast(),
                ..Default::default()
            });
            let mut a = Announced { request, done, tx, outstanding: 0 };
            // SAFETY: the request, its instance and its context live until the callback came (`free`).
            let status = unsafe { DnsServiceRegister(&*a.request, None) };
            if status != PENDING {
                a.free();
                return Err(format!("Windows error {status}"));
            }
            a.outstanding = 1;
            match a.done.recv_timeout(Duration::from_secs(10)) {
                Ok(0) => a.outstanding = 0,
                Ok(e) => {
                    a.free();
                    return Err(format!("Windows error {e}"));
                }
                // Still at work: `drop` ends it, and waits for both answers.
                Err(_) => {}
            }
            Ok(a)
        }

        /// It isn't registered, and no callback will come any more.
        fn free(self) {
            let a = std::mem::ManuallyDrop::new(self);
            // SAFETY: all were made in `start`, and Windows is done with them. `a` isn't dropped.
            unsafe {
                DnsServiceFreeInstance(a.request.pServiceInstance);
                drop(Box::from_raw(a.tx));
                drop(std::ptr::read(&a.request));
                drop(std::ptr::read(&a.done));
            }
        }
    }

    impl Drop for Announced {
        fn drop(&mut self) {
            // SAFETY: the same request that was registered.
            let status = unsafe { DnsServiceDeRegister(&*self.request, None) };
            let accepted = status == PENDING;
            self.outstanding += u32::from(accepted);
            let until = Instant::now() + Duration::from_secs(5);
            while self.outstanding > 0 && self.done.recv_timeout(until.saturating_duration_since(Instant::now())).is_ok() {
                self.outstanding -= 1;
            }
            if accepted && self.outstanding == 0 {
                // SAFETY: made in `start`; every callback came.
                unsafe {
                    DnsServiceFreeInstance(self.request.pServiceInstance);
                    drop(Box::from_raw(self.tx));
                }
            } else {
                // Still registered, or a callback may still come: leave the few bytes to Windows.
                std::mem::forget(std::mem::take(&mut self.request));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, Ordering};

    struct Guard(Arc<AtomicI32>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn wait(what: &str, f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// An announcer that counts: how many announcements there are now, and how many were started.
    fn counting() -> (Arc<Announcer>, Arc<AtomicI32>, Arc<AtomicI32>) {
        let (now, all) = (Arc::new(AtomicI32::new(0)), Arc::new(AtomicI32::new(0)));
        let (n, a) = (now.clone(), all.clone());
        let ann = Announcer::new(Box::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
            a.fetch_add(1, Ordering::SeqCst);
            Some(Box::new(Guard(n.clone())) as Box<dyn std::any::Any>)
        }));
        (ann, now, all)
    }

    #[test]
    fn announces_only_while_the_window_is_open() {
        let (ann, now, all) = counting();
        let w = Arc::new(PairingWindow::default());
        ann.follow(&w); // closed: nothing
        wait("a closed window ends the thread", || !*ann.running.lock().unwrap());
        assert_eq!(all.load(Ordering::SeqCst), 0);

        w.open(Instant::now(), Duration::from_secs(60));
        ann.follow(&w);
        ann.follow(&w);
        wait("announced", || now.load(Ordering::SeqCst) == 1);
        w.close();
        wait("ended", || now.load(Ordering::SeqCst) == 0);
        assert_eq!(all.load(Ordering::SeqCst), 1, "opening twice announces once");

        // Pairing a device closes the window, and so ends it too.
        w.open(Instant::now(), Duration::from_secs(60));
        ann.follow(&w);
        wait("announced again", || now.load(Ordering::SeqCst) == 1);
        w.claim(7, Instant::now());
        assert!(w.commit(7));
        wait("ended by the pairing", || now.load(Ordering::SeqCst) == 0);

        // So does the time running out.
        w.open(Instant::now(), Duration::from_millis(300));
        ann.follow(&w);
        wait("announced a third time", || all.load(Ordering::SeqCst) == 3);
        wait("ended by the clock", || now.load(Ordering::SeqCst) == 0);
    }

    #[test]
    fn only_a_host_the_local_network_reaches() {
        assert!(reachable_nearby(false, None));
        assert!(reachable_nearby(false, Some("0.0.0.0")));
        assert!(reachable_nearby(false, Some("192.168.1.20")));
        assert!(reachable_nearby(false, Some("[::]")));
        assert!(!reachable_nearby(true, None));
        for local in ["127.0.0.1", "::1", "[::1]", "100.64.0.1", "100.100.1.2", "fd7a:115c:a1e0::5"] {
            assert!(!reachable_nearby(false, Some(local)), "{local}");
        }
        assert!(reachable_nearby(false, Some("100.1.2.3")));
    }

    #[test]
    fn the_name_is_one_label() {
        assert_eq!(label("Studio PC"), "Studio PC");
        assert_eq!(label("pc.example\\x\n"), "pc example x");
        assert_eq!(label(" . "), "Glide");
        let long = label(&"ü".repeat(40));
        assert_eq!((long.len(), long.chars().count()), (62, 31));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_program_ends_with_the_announcement() {
        assert!(sys::Announced::with("glide-no-such-program", "x", 1).is_err());
        // Stands in for avahi-publish-service: notes what it was given and stays.
        let dir = std::env::temp_dir().join(format!("glide-announce-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (script, out) = (dir.join("publish"), dir.join("args"));
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s|' \"$$\" \"$@\" > '{}'\nexec sleep 60\n", out.display())).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let a = sys::Announced::with(script.to_str().unwrap(), "-Studio PC", 7421).unwrap();
        wait("started", || std::fs::read_to_string(&out).is_ok_and(|s| s.ends_with("7421|")));
        let args = std::fs::read_to_string(&out).unwrap();
        let (pid, rest) = args.split_once('|').unwrap();
        assert_eq!(rest, "--|-Studio PC|_glide._tcp|7421|");
        drop(a);
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows' DNS client takes the announcement and ends it, twice in a row. Where multicast DNS is switched off
    /// (a policy, a machine without a network) it says so, which is fine too; standing still isn't.
    #[cfg(windows)]
    #[test]
    fn windows_announces_and_stops() {
        for _ in 0..2 {
            let t = Instant::now();
            match sys::Announced::start("Glide test", 7421) {
                Ok(a) => drop(a),
                Err(e) => println!("not announced: {e}"),
            }
            // The longest waits: 10 s for the start, 5 s for the end.
            assert!(t.elapsed() < Duration::from_secs(20), "it stands still");
        }
    }

    /// With Avahi itself (needs `avahi-daemon` running): `cargo test avahi -- --ignored`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn avahi_shows_it_only_while_pairing() {
        let found = || {
            let out = std::process::Command::new("avahi-browse").args(["-rpt", "_glide._tcp"]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.starts_with('=')).map(str::to_string).collect::<Vec<_>>()
        };
        assert_eq!(found(), Vec::<String>::new());
        let ann = Announcer::new(system("Studio PC", 7421));
        let w = Arc::new(PairingWindow::default());
        w.open(Instant::now(), Duration::from_secs(60));
        ann.follow(&w);
        wait("announced", || !found().is_empty());
        for l in found() {
            println!("{l}");
            // =;interface;protocol;name;type;domain;host;address;port;"text"
            let f: Vec<&str> = l.split(';').collect();
            assert_eq!((f[3], f[4], f[8], f[9]), ("Studio\\032PC", "_glide._tcp", "7421", ""), "{l}");
        }
        w.close();
        wait("gone", || found().is_empty());
    }
}

//! Looks for computers in the local network that wait to be paired (`_glide._tcp`, what `host::announce` says),
//! only while the user adds a computer. Windows' own DNS client asks the network, Avahi's `avahi-browse` on
//! Linux: Glide opens no port for it, so no firewall has a question.
//!
//! Anybody in the network can announce anything. This only offers an address; the six digits decide who it is,
//! and a computer that is already saved is never changed by it. `GlideCore/Nearby.swift` has the same rules.

use crate::config::Config;
use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Duration;

const SERVICE: &str = "_glide._tcp";
/// More aren't listed.
pub const MOST: usize = 32;
const MOST_NAME: usize = 64;
/// How long the computer's name may take to lead to an address.
const LOOKUP: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The announced name, unchanged.
    pub id: String,
    /// The same without control characters; never empty.
    pub name: String,
    /// "studio.local", or an IP address where that name leads nowhere.
    pub host: String,
    pub ip: Option<Ipv4Addr>,
    pub port: u16,
}

impl Found {
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// Each system has its own port. None: another port was chosen.
    pub fn system(&self) -> Option<&'static str> {
        match self.port {
            7420 => Some("Mac"),
            7421 => Some("Windows"),
            7422 => Some("Linux"),
            _ => None,
        }
    }

    /// The saved computer with this address.
    pub fn saved<'a>(&self, c: &'a Config) -> Option<&'a str> {
        c.connections.iter().find(|s| {
            let (host, port) = crate::tailscale::split_host_port(&s.address);
            let pin = s.pairing(c);
            let port = port.or_else(|| pin?.port);
            // Or by the name that it had in the network the last time.
            let named = |n: &str| n.eq_ignore_ascii_case(&self.host);
            let here = named(&host) || self.ip.is_some_and(|ip| host == ip.to_string()) || pin.is_some_and(|p| p.network_names.iter().any(|n| named(n)));
            here && port.is_none_or(|p| p == self.port)
        }).map(|s| s.name.as_str())
    }
}

/// The computers found so far, in the order they were found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct List(pub Vec<Found>);

impl List {
    pub fn add(&mut self, id: &str, host: &str, ip: Option<Ipv4Addr>, port: u16) {
        let host = host.strip_suffix('.').unwrap_or(host);
        let plain = !host.is_empty() && host.len() <= 253 && host.chars().all(|c| c.is_alphanumeric() || ".-_".contains(c));
        if !plain || port == 0 {
            return;
        }
        let clean = crate::tailscale::clean_display(id).trim().chars().take(MOST_NAME).collect::<String>().trim().to_string();
        let new = Found { id: id.into(), name: if clean.is_empty() { host.into() } else { clean }, host: host.into(), ip, port };
        match self.0.iter().position(|f| f.id == id) {
            Some(i) => self.0[i] = new,
            None if self.0.len() < MOST => self.0.push(new),
            None => {}
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.0.retain(|f| f.id != id);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    /// Somebody has this name; `sys::resolve` says where.
    #[cfg(windows)]
    Named(String),
    #[cfg(any(target_os = "linux", test))]
    Seen { id: String, host: String, ip: Option<Ipv4Addr>, port: u16 },
    Gone(String),
    Stop,
}

/// Looks until it is dropped.
pub struct Look {
    stop: Sender<Event>,
    stopped: Arc<AtomicBool>,
}

impl Drop for Look {
    fn drop(&mut self) {
        // Before what is still waiting to be looked up.
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.stop.send(Event::Stop);
    }
}

/// Calls `news` with the whole list, from a thread of its own, whenever it changed. This computer itself isn't
/// listed. Err = this computer can't look.
pub fn look(news: impl Fn(List) + Send + 'static) -> Result<Look, String> {
    look_as(crate::host::announce::host_name()?, news)
}

/// `me`: this computer's own name in the network.
fn look_as(me: String, news: impl Fn(List) + Send + 'static) -> Result<Look, String> {
    let (stop, events) = channel();
    let (found, (started, answer)) = (stop.clone(), channel());
    let stopped = Arc::new(AtomicBool::new(false));
    let ending = stopped.clone();
    let own = format!("{}.local", me.trim_end_matches(".local"));
    std::thread::Builder::new()
        .name("nearby".into())
        .spawn(move || {
            // The question to the network lives here: ending it can take a moment, and nobody has to wait.
            let _browse = match sys::Browse::start(found) {
                Ok(b) => b,
                Err(e) => return drop(started.send(Err(e))),
            };
            let _ = started.send(Ok(()));
            let mut list = List::default();
            let mut waiting = VecDeque::new();
            while let Some(e) = waiting.pop_front().or_else(|| events.recv().ok()) {
                waiting.extend(events.try_iter());
                if ending.load(Ordering::Relaxed) {
                    return;
                }
                let before = list.clone();
                match e {
                    Event::Stop => return,
                    Event::Gone(id) => list.remove(&id),
                    #[cfg(windows)]
                    Event::Named(id) if is_settled(&id, &list, &waiting) => {}
                    #[cfg(windows)]
                    Event::Named(id) => {
                        if let Some((host, ip, port)) = sys::resolve(&id) {
                            add(&mut list, &own, &id, host, ip, port);
                        }
                    }
                    #[cfg(any(target_os = "linux", test))]
                    Event::Seen { id, host, ip, port } => add(&mut list, &own, &id, host, ip, port),
                }
                if list != before {
                    news(list.clone());
                }
            }
        })
        .map_err(|e| e.to_string())?;
    answer.recv().map_err(|e| e.to_string())??;
    Ok(Look { stop, stopped })
}

/// Windows says a name up to a dozen times, and asking where it is takes a second or more. No need to, if it is
/// listed or if there is newer news of it, above all its end.
#[cfg(any(windows, test))]
fn is_settled(id: &str, list: &List, waiting: &VecDeque<Event>) -> bool {
    list.0.iter().any(|f| f.id == id)
        || waiting.iter().any(|e| match e {
            #[cfg(windows)]
            Event::Named(i) => i == id,
            #[cfg(test)]
            Event::Seen { id: i, .. } => i == id,
            Event::Gone(i) => i == id,
            Event::Stop => true,
        })
}

fn add(list: &mut List, own: &str, id: &str, mut host: String, ip: Option<Ipv4Addr>, port: u16) {
    if host.trim_end_matches('.').eq_ignore_ascii_case(own) {
        return;
    }
    // Avahi tells of each way to it, and only IPv4 has an address here.
    let ip = ip.or_else(|| list.0.iter().find(|f| f.id == id)?.ip);
    // Not every system knows names that end in ".local".
    if let Some(ip) = ip.filter(|_| crate::net::resolve_within(&format!("{}:{port}", host.trim_end_matches('.')), LOOKUP).is_err()) {
        host = ip.to_string();
    }
    list.add(id, &host, ip, port);
}

/// Reads `avahi-browse --resolve --parsable`.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct Avahi {
    /// Where a name is seen: one computer shows up once for each network card and protocol.
    ways: std::collections::HashSet<(String, String, String)>,
}

#[cfg(any(target_os = "linux", test))]
impl Avahi {
    fn line(&mut self, line: &str) -> Option<Event> {
        // =;eth0;IPv4;Studio\032PC;_glide._tcp;local;studio.local;192.168.1.20;7421;
        let f: Vec<&str> = line.splitn(10, ';').collect();
        let (what, way, id) = (f.first()?, (f.get(1)?.to_string(), f.get(2)?.to_string()), unescape(f.get(3)?));
        let way = (way.0, way.1, id.clone());
        match *what {
            "=" => {
                if self.ways.len() < 8 * MOST {
                    self.ways.insert(way);
                }
                Some(Event::Seen { id, host: f.get(6)?.to_string(), ip: f.get(7)?.parse().ok(), port: f.get(8)?.parse().ok()? })
            }
            "-" => {
                self.ways.remove(&way);
                (!self.ways.iter().any(|w| w.2 == id)).then_some(Event::Gone(id))
            }
            _ => None,
        }
    }
}

/// `\032` is the byte 32, `\.` a dot.
#[cfg(any(target_os = "linux", test))]
fn unescape(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        match s.get(i + 1..i + 4).and_then(|d| d.parse::<u8>().ok()) {
            Some(n) => {
                out.push(n);
                i += 4;
            }
            None => {
                out.extend(b.get(i + 1));
                i += 2;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(target_os = "linux")]
mod sys {
    use super::{Avahi, Event, SERVICE};
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::Sender;

    /// `avahi-browse` looks for as long as it runs.
    pub struct Browse(Child);

    impl Browse {
        pub fn start(tx: Sender<Event>) -> Result<Browse, String> {
            Self::with("avahi-browse", tx)
        }

        pub fn with(program: &str, tx: Sender<Event>) -> Result<Browse, String> {
            let mut c = Command::new(program);
            c.args(["--resolve", "--parsable", "--no-db-lookup", SERVICE]);
            c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
            // It ends with this program, however that ends.
            // SAFETY: prctl is async-signal-safe and only sets a flag of the child.
            unsafe {
                c.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
            let mut c = c.spawn().map_err(|e| format!("{program}: {e}"))?;
            let out = c.stdout.take().ok_or("no output")?;
            std::thread::spawn(move || {
                let mut avahi = Avahi::default();
                for line in BufReader::new(out).lines() {
                    let Ok(line) = line else { continue };
                    if avahi.line(&line).is_some_and(|e| tx.send(e).is_err()) {
                        return;
                    }
                }
            });
            Ok(Browse(c))
        }
    }

    impl Drop for Browse {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(windows)]
mod sys {
    use super::{Event, SERVICE};
    use std::net::Ipv4Addr;
    use std::sync::mpsc::{channel, Sender};
    use std::time::Duration;
    use windows::core::{HSTRING, PCWSTR, PWSTR};
    use windows::Win32::NetworkManagement::Dns::*;

    /// `DNS_REQUEST_PENDING`: the answers come through the callback.
    const PENDING: i32 = 9506;
    /// `ERROR_CANCELLED`: the last call of the callback.
    const CANCELLED: u32 = 1223;

    struct Context {
        found: Sender<Event>,
        ended: Sender<()>,
    }

    /// A question that Windows' DNS client asks the network until it is cancelled.
    pub struct Browse {
        cancel: Box<DNS_SERVICE_CANCEL>,
        /// Freed after the callback's last call, else left to Windows.
        context: *mut Context,
        ended: std::sync::mpsc::Receiver<()>,
    }

    unsafe extern "system" fn browsed(status: u32, context: *const core::ffi::c_void, records: *const DNS_RECORDW) {
        // SAFETY: `context` is `Browse::context`, freed only after `ended` was said; the records are ours to free.
        unsafe {
            let context = &*(context as *const Context);
            let mut r = records;
            while !r.is_null() {
                if (*r).wType == DNS_TYPE_PTR.0 && !(*r).Data.PTR.pNameHost.is_null() {
                    let full = (*r).Data.PTR.pNameHost.to_string().unwrap_or_default();
                    if let Some(name) = full.trim_end_matches('.').strip_suffix(&format!(".{SERVICE}.local")) {
                        let _ = context.found.send(if (*r).dwTtl == 0 { Event::Gone(name.into()) } else { Event::Named(name.into()) });
                    }
                }
                r = (*r).pNext;
            }
            if !records.is_null() {
                DnsFree(Some(records.cast()), DnsFreeRecordList);
            }
            if status == CANCELLED {
                // Its own sender: once this is said, `context` may be freed while `send` still runs.
                let ended = context.ended.clone();
                let _ = ended.send(());
            }
        }
    }

    impl Browse {
        pub fn start(found: Sender<Event>) -> Result<Browse, String> {
            let query = HSTRING::from(format!("{SERVICE}.local"));
            let (tx, ended) = channel();
            let mut b = Browse { cancel: Box::default(), context: Box::into_raw(Box::new(Context { found, ended: tx })), ended };
            let request = DNS_SERVICE_BROWSE_REQUEST {
                Version: DNS_QUERY_REQUEST_VERSION1.0,
                InterfaceIndex: 0,
                QueryName: PCWSTR(query.as_ptr()),
                Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 { pBrowseCallback: Some(browsed) },
                pQueryContext: b.context.cast(),
            };
            // SAFETY: the call copies the request; the context and the cancel handle live until `drop` has ended it.
            let status = unsafe { DnsServiceBrowse(&request, &mut *b.cancel) };
            if status == PENDING {
                return Ok(b);
            }
            let b = std::mem::ManuallyDrop::new(b);
            // SAFETY: made above; it wasn't accepted, so no callback comes. `b` isn't dropped.
            unsafe {
                drop(Box::from_raw(b.context));
                drop(std::ptr::read(&b.cancel));
                drop(std::ptr::read(&b.ended));
            }
            Err(format!("Windows error {status}"))
        }
    }

    impl Drop for Browse {
        fn drop(&mut self) {
            // SAFETY: the handle that `DnsServiceBrowse` filled in.
            let status = unsafe { DnsServiceBrowseCancel(&*self.cancel) };
            if status == 0 && self.ended.recv_timeout(Duration::from_secs(2)).is_ok() {
                // SAFETY: made in `start`; that was the callback's last call.
                drop(unsafe { Box::from_raw(self.context) });
            } else {
                // The callback may still come: leave the few bytes to Windows.
                std::mem::forget(std::mem::take(&mut self.cancel));
            }
        }
    }

    type Place = (String, Option<Ipv4Addr>, u16);

    unsafe extern "system" fn resolved(_status: u32, context: *const core::ffi::c_void, instance: *const DNS_SERVICE_INSTANCE) {
        // SAFETY: `context` is the sender that `resolve` left for this one call; the instance is ours to free.
        unsafe {
            let tx = Box::from_raw(context as *mut Sender<Option<Place>>);
            let place = instance.as_ref().map(|i| {
                let host = if i.pszHostName.is_null() { String::new() } else { i.pszHostName.to_string().unwrap_or_default() };
                // In the network's byte order.
                (host, i.ip4Address.as_ref().map(|a| Ipv4Addr::from(a.to_ne_bytes())), i.wPort)
            });
            if !instance.is_null() {
                DnsServiceFreeInstance(instance);
            }
            let _ = tx.send(place);
        }
    }

    /// Where the computer with this announced name is.
    pub fn resolve(name: &str) -> Option<Place> {
        let mut query: Vec<u16> = format!("{name}.{SERVICE}.local").encode_utf16().chain([0]).collect();
        let (tx, done) = channel::<Option<Place>>();
        let tx = Box::into_raw(Box::new(tx));
        let request = DNS_SERVICE_RESOLVE_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            QueryName: PWSTR(query.as_mut_ptr()),
            pResolveCompletionCallback: Some(resolved),
            pQueryContext: tx.cast(),
        };
        let mut cancel = Box::<DNS_SERVICE_CANCEL>::default();
        // SAFETY: the call copies the request. The callback comes once and frees `tx`; `cancel` lives until then.
        let status = unsafe { DnsServiceResolve(&request, &mut *cancel) };
        if status != PENDING {
            // SAFETY: made above; no callback comes.
            drop(unsafe { Box::from_raw(tx) });
            return None;
        }
        if let Ok(place) = done.recv_timeout(Duration::from_secs(3)) {
            return place;
        }
        // SAFETY: the handle of the question that is still open.
        let _ = unsafe { DnsServiceResolveCancel(&*cancel) };
        if done.recv_timeout(Duration::from_secs(2)).is_err() {
            std::mem::forget(cancel);
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod fuzz;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_network_says_is_only_a_hint() {
        let mut l = List::default();
        l.add("Studio Mac", "studio.local.", None, 7420);
        l.add("Box", "box.local.", None, 7422);
        l.add("Odd", "odd.local.", None, 9000);
        assert_eq!(l.0.iter().map(Found::system).collect::<Vec<_>>(), [Some("Mac"), Some("Linux"), None]);
        assert_eq!(l.0[0].address(), "studio.local:7420");
        l.add("Box", "box-2.local.", None, 7422);
        assert_eq!((l.0.len(), l.0[1].host.as_str()), (3, "box-2.local"), "announced again, not twice");
        l.remove("Box");
        assert_eq!(l.0.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["Studio Mac", "Odd"]);

        let mut l = List::default();
        for (host, port) in [("", 7420), (".", 7420), ("a b", 7420), ("http://x", 7420), ("a:1", 7420), ("x\n", 7420), ("x", 0)] {
            l.add("x", host, None, port);
        }
        assert_eq!(l, List::default());
        l.add("\u{1b}[2J\n\u{202e}", "x.local", None, 7420);
        assert!(!l.0[0].name.is_empty() && !l.0[0].name.chars().any(|c| c.is_control() || c == '\u{202e}'), "{:?}", l.0[0].name);
        l.add("\u{202e} ", "y.local", None, 7420);
        assert_eq!(l.0[1].name, "y.local");
        for i in 0..100 {
            l.add(&format!("{}{i}", "n".repeat(200)), "x.local", None, 7420);
        }
        assert_eq!(l.0.len(), MOST);
        assert!(l.0.iter().all(|f| f.name.chars().count() <= MOST_NAME));
    }

    #[test]
    fn a_saved_computer_is_recognized() {
        let mut c = Config::default();
        let save = |c: &mut Config, name: &str, address: &str| crate::connections::add(c, &crate::connections::Draft { name: name.into(), address: address.into(), ..Default::default() }).unwrap();
        save(&mut c, "Studio", "Studio.local");
        save(&mut c, "PC", "192.168.1.20:7421");
        let mut l = List::default();
        l.add("a", "studio.local", None, 7420);
        l.add("b", "pc.local", Some(Ipv4Addr::new(192, 168, 1, 20)), 7421);
        l.add("c", "pc.local", Some(Ipv4Addr::new(192, 168, 1, 20)), 7422);
        l.add("d", "other.local", None, 7420);
        assert_eq!(l.0.iter().map(|f| f.saved(&c)).collect::<Vec<_>>(), [Some("Studio"), Some("PC"), None, None]);
        // Saved by an address that it no longer has.
        let pin = crate::config::PinnedHost { key: "ab".repeat(32), network_names: vec!["other.local".into()], ..Default::default() };
        save(&mut c, "Old", "192.168.1.9:7420");
        c.pinned_hosts.insert("192.168.1.9:7420".into(), pin);
        assert_eq!(l.0[3].saved(&c), Some("Old"));
    }

    #[test]
    fn nobody_is_looked_up_twice_or_after_the_end() {
        let mut l = List::default();
        l.add("Box", "box.local", None, 7422);
        let mut waiting = VecDeque::new();
        assert!(is_settled("Box", &l, &waiting), "listed");
        assert!(!is_settled("PC", &l, &waiting));
        waiting.push_back(Event::Gone("Box".into()));
        assert!(!is_settled("PC", &l, &waiting), "somebody else's end");
        waiting.push_back(Event::Gone("PC".into()));
        assert!(is_settled("PC", &l, &waiting), "over already");
    }

    #[test]
    fn avahis_lines() {
        let mut a = Avahi::default();
        assert_eq!(a.line(r"+;eth0;IPv4;Studio\032PC;_glide._tcp;local"), None);
        let seen = |ip: Option<Ipv4Addr>| Some(Event::Seen { id: "Studio PC".into(), host: "studio.local".into(), ip, port: 7421 });
        assert_eq!(a.line(r"=;eth0;IPv6;Studio\032PC;_glide._tcp;local;studio.local;fe80::1;7421;"), seen(None));
        assert_eq!(a.line(r#"=;eth0;IPv4;Studio\032PC;_glide._tcp;local;studio.local;192.168.1.20;7421;"x;y""#), seen(Some(Ipv4Addr::new(192, 168, 1, 20))));
        assert_eq!(a.line(r"-;eth0;IPv4;Studio\032PC;_glide._tcp;local"), None, "still there over IPv6");
        assert_eq!(a.line(r"-;eth0;IPv6;Studio\032PC;_glide._tcp;local"), Some(Event::Gone("Studio PC".into())));
        for bad in ["", "=", "=;;;", "=;eth0;IPv4;x;_glide._tcp;local;x.local;1.2.3.4;99999;", "garbage"] {
            assert_eq!(a.line(bad), None, "{bad}");
        }
        assert_eq!(unescape(r"M\195\188ller\.\\\0"), r"Müller.\0");
        assert_eq!(unescape("x\\"), "x");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_program_ends_with_the_look() {
        let (tx, rx) = channel();
        assert!(sys::Browse::with("glide-no-such-program", tx.clone()).is_err());
        // Stands in for avahi-browse: notes itself, says one line and stays.
        let dir = std::env::temp_dir().join(format!("glide-nearby-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("browse");
        std::fs::write(&script, "#!/bin/sh\necho \"=;eth0;IPv4;$$;$4;local;x.local;192.168.1.20;7421;\"\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let b = sys::Browse::with(script.to_str().unwrap(), tx).unwrap();
        let Event::Seen { id: pid, host, .. } = rx.recv_timeout(Duration::from_secs(10)).unwrap() else { panic!() };
        assert_eq!(host, "x.local");
        drop(b);
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Finds an announcement of this same computer and hears its end. Needs a network and, on Linux, a running
    /// `avahi-daemon`: `cargo test finds_what_is_announced -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn finds_what_is_announced() {
        let (tx, rx) = channel();
        let look = look_as("another".into(), move |l| drop(tx.send(l))).unwrap();
        let announced = crate::host::announce::system("Glide. test", 7421)().expect("announced");
        let wait = |there: bool| {
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(20) {
                if let Ok(l) = rx.recv_timeout(Duration::from_secs(1)) {
                    println!("after {:?}: {l:?}", start.elapsed());
                    if l.0.iter().any(|f| f.name == "Glide  test" && f.port == 7421) == there {
                        return true;
                    }
                }
            }
            false
        };
        assert!(wait(true), "found");
        drop(announced);
        assert!(wait(false), "gone");
        let start = std::time::Instant::now();
        drop(look);
        assert!(start.elapsed() < Duration::from_secs(1), "ends at once");
    }
}

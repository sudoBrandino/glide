//! D-Bus, as far as Glide needs it: calls on the session's and the system's bus.

use dbus::arg::{AppendAll, PropMap, ReadAll, RefArg, Variant};
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
use dbus::blocking::SyncConnection;
use dbus::channel::{BusType, Channel, Sender};
use dbus::message::MatchRule;
use dbus::{Message, Path};
use std::os::fd::BorrowedFd;
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

/// The desktop answers at once, or it hangs.
const LIMIT: Duration = Duration::from_secs(3);

/// Several threads may share one. The lock belongs to whoever takes messages from the connection: without it,
/// `read` in one thread can take the answer that a call in another one waits for, which then fails after
/// `LIMIT`. Sending (`tell`) needs none.
pub struct Bus(pub SyncConnection, Mutex<()>);

fn text(e: dbus::Error) -> String {
    let m = e.message().unwrap_or("no answer").trim().to_string();
    if m.is_empty() { e.name().unwrap_or("no answer").to_string() } else { m }
}

impl Bus {
    pub fn session() -> Result<Bus, String> {
        let mut c = Channel::get_private(BusType::Session).map_err(|e| format!("no session bus: {}", text(e)))?;
        // For `socket`.
        c.set_watch_enabled(true);
        Ok(Bus(c.into(), Mutex::default()))
    }

    pub fn system() -> Result<Bus, String> {
        SyncConnection::new_system().map(|c| Bus(c, Mutex::default())).map_err(|e| format!("no system bus: {}", text(e)))
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.1.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn call<R: ReadAll>(&self, to: &str, path: &str, interface: &str, method: &str, args: impl AppendAll) -> Result<R, String> {
        let _turn = self.turn();
        self.0.with_proxy(to, path, LIMIT).method_call(interface, method, args).map_err(|e| format!("{method}: {}", text(e)))
    }

    /// Sends a call without waiting for what comes of it.
    pub fn tell(&self, to: &str, path: &Path<'static>, interface: &str, method: &str, args: impl AppendAll) -> Result<(), String> {
        let mut m = Message::new_method_call(to, path, interface, method)?;
        m.append_all(args);
        m.set_no_reply(true);
        self.0.send(m).map_err(|()| "the session bus is gone".to_string())?;
        self.0.channel().flush();
        Ok(())
    }

    pub fn get<T: for<'b> dbus::arg::Get<'b> + 'static>(&self, to: &str, path: &str, interface: &str, name: &str) -> Result<T, String> {
        let _turn = self.turn();
        self.0.with_proxy(to, path, LIMIT).get(interface, name).map_err(|e| format!("{name}: {}", text(e)))
    }

    pub fn set(&self, to: &str, path: &str, interface: &str, name: &str, value: impl dbus::arg::Arg + dbus::arg::Append) -> Result<(), String> {
        let _turn = self.turn();
        self.0.with_proxy(to, path, LIMIT).set(interface, name, value).map_err(|e| format!("{name}: {}", text(e)))
    }

    /// A program has this name, or one is started for it.
    pub fn has(&self, name: &str) -> bool {
        self.call::<(bool,)>("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", (name,)).is_ok_and(|r| r.0)
    }

    /// The description of an object: which interfaces and methods it has.
    pub fn describe(&self, to: &str, path: &str) -> Result<String, String> {
        self.call::<(String,)>(to, path, "org.freedesktop.DBus.Introspectable", "Introspect", ()).map(|r| r.0)
    }

    /// Calls `f` with every `signal` that the program behind the name `from` sends. Any program can send a
    /// signal that looks the same, even one in a sandbox. The bus passes on only those of `from`, except
    /// for those addressed to this connection: their sender is looked at here. `f` can't use the bus.
    pub fn on<A: ReadAll + 'static>(&self, from: &str, path: Option<&str>, interface: &str, signal: &str, mut f: impl FnMut(A, &Message) + Send + Sync + 'static) -> Result<(), String> {
        let owner = self.call::<(String,)>("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner", (from,)).ok().map(|o| o.0);
        let mut rule = MatchRule::new_signal(interface, signal).with_sender(from);
        if let Some(p) = path {
            rule = rule.with_path(Path::new(p)?);
        }
        let told = move |args: A, _: &SyncConnection, m: &Message| {
            if m.destination().is_none() || m.sender().is_some_and(|s| owner.as_deref() == Some(&*s)) {
                f(args, m);
            }
            true
        };
        let _turn = self.turn();
        self.0.add_match(rule.static_clone(), told).map(|_| ()).map_err(text)
    }

    /// Reads signals that have come in and hands them to their matches, without waiting for more.
    pub fn read(&self) -> Result<(), String> {
        let turn = self.turn();
        self.read_now(turn)
    }

    /// `read` that doesn't wait for another thread's call either: then the next one does it.
    pub fn read_if_free(&self) -> Result<(), String> {
        match self.1.try_lock() {
            Ok(turn) => self.read_now(turn),
            Err(TryLockError::Poisoned(e)) => self.read_now(e.into_inner()),
            Err(TryLockError::WouldBlock) => Ok(()),
        }
    }

    fn read_now(&self, _turn: MutexGuard<'_, ()>) -> Result<(), String> {
        while self.0.process(Duration::ZERO).map_err(text)? {}
        Ok(())
    }

    /// The connection to the session's bus, to wait for something to `read`.
    pub fn socket(&self) -> BorrowedFd<'_> {
        // SAFETY: it stays open as long as `self`.
        unsafe { BorrowedFd::borrow_raw(self.0.channel().watch().fd) }
    }

    /// `read` until `done` has something, for at most `limit`.
    pub fn wait_for<T>(&self, limit: Duration, what: &str, mut done: impl FnMut() -> Option<T>) -> Result<T, String> {
        let end = std::time::Instant::now() + limit;
        loop {
            if let Some(t) = done() {
                return Ok(t);
            }
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(format!("the desktop didn't answer ({what})"));
            }
            // In small steps: another thread may read what this one waits for, or want to call.
            {
                let _turn = self.turn();
                self.0.process(left.min(Duration::from_millis(10))).map_err(text)?;
            }
            std::thread::yield_now();
        }
    }
}

/// `a{sv}`.
pub fn options<const N: usize>(all: [(&str, Box<dyn RefArg>); N]) -> PropMap {
    all.into_iter().map(|(k, v)| (k.to_string(), Variant(v))).collect()
}

/// `interface` in a description (`Bus::describe`) has all of `methods`. Returns the first missing one.
pub fn missing<'a>(description: &str, interface: &str, methods: &[&'a str]) -> Option<&'a str> {
    let own = description.split("<interface ").find(|i| i.split('>').next().is_some_and(|tag| tag.contains(&format!("\"{interface}\""))));
    methods.iter().find(|m| !own.is_some_and(|i| i.contains(&format!("<method name=\"{m}\"")))).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader in one thread used to take the answers of another one's calls now and then.
    #[test]
    fn a_reader_takes_no_answers() {
        let Ok(bus) = Bus::session() else { return eprintln!("skipped: no session bus") };
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|t| {
            t.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    bus.read().unwrap();
                }
            });
            let lost = (0..20_000).find(|_| !bus.has("org.freedesktop.DBus"));
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(lost, None, "a call had no answer");
        });
    }

    #[test]
    fn finds_a_missing_method() {
        let xml = r#"<node><interface name="a.B"><method name="Start"/><method name="Stop"></method></interface><interface name="a.C"><method name="Go"/></interface></node>"#;
        assert_eq!(missing(xml, "a.B", &["Start", "Stop"]), None);
        assert_eq!(missing(xml, "a.B", &["Start", "Go"]), Some("Go"), "another interface has it");
        assert_eq!(missing(xml, "a.D", &["Start"]), Some("Start"));
        assert_eq!(missing("", "a.B", &["Start"]), Some("Start"));
    }
}

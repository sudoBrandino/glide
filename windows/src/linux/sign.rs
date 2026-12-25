//! The notification that says for as long as it is so that somebody can listen: on a computer that takes a microphone,
//! and on the one that lends it. Its button **Turn off** ends that. Where it can't be shown with that
//! button there is no microphone.

use dbus::arg::{PropMap, Variant};
use dbus::blocking::{Connection, Proxy};
use dbus::channel::Token;
use dbus::message::MatchRule;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const ANSWER: Duration = Duration::from_secs(3);
/// How soon the notification follows what happens.
const STEP: Duration = Duration::from_millis(100);

/// Title and text. The text may be read as markup: nothing that the other computer chose goes in there.
pub type Words = (String, &'static str);

pub struct Events {
    /// What it says, and whether a program records.
    pub words: Box<dyn Fn(bool) -> Words + Send>,
    pub turned_off: Box<dyn Fn() + Send>,
    /// It isn't there for a moment (true), because another program shows the notifications from now on, or it is
    /// there again.
    pub hidden: Box<dyn Fn(bool) + Send>,
    /// It can't be shown any more, and why.
    pub gone: Box<dyn Fn(&str) + Send>,
}

/// It stays until this is dropped; a user who closes it sees it again when a program starts to record.
pub struct Sign {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Sign {
    /// Returns once the desktop shows it.
    pub fn show(events: Events, recording: Arc<AtomicBool>) -> Result<Sign, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, is_ready) = mpsc::channel();
        let s = stop.clone();
        let run = move || {
            if let Err(e) = follow(&events, &recording, &s, &ready) {
                // (Nobody waits any more once it was shown.)
                if ready.send(Err(e.clone())).is_err() && !s.load(Ordering::SeqCst) {
                    (events.gone)(&format!("the notification is gone ({e})"));
                }
            }
        };
        let thread = std::thread::Builder::new().name("glide-mic-sign".into()).spawn(run).map_err(|e| e.to_string())?;
        let sign = Sign { stop, thread: Some(thread) };
        is_ready.recv().map_err(|e| e.to_string())?.map_err(|e| format!("this desktop can’t show that a microphone is on ({e})"))?;
        Ok(sign)
    }
}

impl Drop for Sign {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What happened: to a notification, by the program that shows it (each begins its numbers again) and its number.
enum News {
    Closed(String, u32),
    Pressed(String, u32),
    /// This program shows the notifications now; none if empty.
    Owner(String),
}

#[derive(Debug, PartialEq)]
enum Means {
    Nothing,
    Closed,
    Pressed,
    /// It has to be shown again.
    Gone,
}

impl News {
    /// For the notification `shown` of the program `owner`.
    fn means(&self, owner: &str, shown: Option<u32>) -> Means {
        match self {
            News::Closed(from, id) if from == owner && shown == Some(*id) => Means::Closed,
            News::Pressed(from, id) if from == owner && shown == Some(*id) => Means::Pressed,
            News::Owner(now) if now != owner => Means::Gone,
            _ => Means::Nothing,
        }
    }
}

type Heard = Arc<Mutex<Vec<News>>>;

/// The program that shows the notifications: its own name on the bus, which nobody else can use.
struct Desktop {
    owner: String,
    matches: [Token; 2],
}

impl Desktop {
    /// Finds it (and starts it, where it is started when needed), and listens to it and nobody else.
    fn find(bus: &Connection, desk: &Proxy<&Connection>, heard: &Heard) -> Result<Desktop, String> {
        let err = |e: dbus::Error| e.to_string();
        let (can,): (Vec<String>,) = desk.method_call(NAME, "GetCapabilities", ()).map_err(err)?;
        if !can.iter().any(|c| c == "actions") {
            return Err("its notifications have no buttons".into());
        }
        let daemon = bus.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", ANSWER);
        let (owner,): (String,) = daemon.method_call("org.freedesktop.DBus", "GetNameOwner", (NAME,)).map_err(err)?;
        let from = |signal: &'static str| MatchRule::new_signal(NAME, signal).with_strict_sender(owner.clone());
        let (news, sender) = (heard.clone(), owner.clone());
        let closed = bus.add_match(from("NotificationClosed"), move |(id, _): (u32, u32), _, _| {
            news.lock().unwrap().push(News::Closed(sender.clone(), id));
            true
        });
        let (news, sender) = (heard.clone(), owner.clone());
        let pressed = bus.add_match(from("ActionInvoked"), move |(id, action): (u32, String), _, _| {
            if action == "off" {
                news.lock().unwrap().push(News::Pressed(sender.clone(), id));
            }
            true
        });
        Ok(Desktop { matches: [closed.map_err(err)?, pressed.map_err(err)?], owner })
    }
}

fn follow(events: &Events, recording: &AtomicBool, stop: &AtomicBool, ready: &mpsc::Sender<Result<(), String>>) -> Result<(), String> {
    let err = |e: dbus::Error| e.to_string();
    let bus = Connection::new_session().map_err(err)?;
    let desk = bus.with_proxy(NAME, PATH, ANSWER);
    let heard = Heard::default();
    let news = heard.clone();
    let changed = MatchRule::new_signal("org.freedesktop.DBus", "NameOwnerChanged").with_strict_sender("org.freedesktop.DBus");
    bus.add_match(changed, move |(name, _, now): (String, String, String), _, _| {
        if name == NAME {
            news.lock().unwrap().push(News::Owner(now));
        }
        true
    })
    .map_err(err)?;
    let mut desktop = Desktop::find(&bus, &desk, &heard)?;
    let mut said = recording.load(Ordering::SeqCst);
    let mut shown = Some(notify(&desk, 0, (events.words)(said))?);
    let _ = ready.send(Ok(()));
    while !stop.load(Ordering::SeqCst) {
        bus.process(STEP).map_err(err)?;
        let news = std::mem::take(&mut *heard.lock().unwrap());
        let mut again = false;
        for n in news {
            match n.means(&desktop.owner, shown) {
                Means::Closed => shown = None,
                Means::Pressed => (events.turned_off)(),
                Means::Gone => again = true,
                Means::Nothing => {}
            }
        }
        let restarted = again;
        if restarted {
            // First: being seen comes before being heard.
            (events.hidden)(true);
            let before = std::mem::replace(&mut desktop, Desktop::find(&bus, &desk, &heard)?);
            for t in before.matches {
                let _ = bus.remove_match(t);
            }
            if before.owner == desktop.owner {
                // Heard late: it is the same one as before.
                again = false;
            } else {
                // What the one before showed went with it.
                shown = None;
            }
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let now = recording.load(Ordering::SeqCst);
        if again || now != said && (now || shown.is_some()) {
            shown = Some(notify(&desk, shown.unwrap_or(0), (events.words)(now))?);
        }
        said = now;
        if restarted {
            (events.hidden)(false);
        }
    }
    if let Some(id) = shown {
        let _: Result<(), _> = desk.method_call(NAME, "CloseNotification", (id,));
    }
    Ok(())
}

/// Shows it, instead of `before` if that is still there.
fn notify(desk: &Proxy<&Connection>, before: u32, (title, body): Words) -> Result<u32, String> {
    let mut hints = PropMap::new();
    // Critical: it stays, also where others go away by themselves.
    hints.insert("urgency".into(), Variant(Box::new(2u8)));
    let icon = "audio-input-microphone";
    // The name of an action, and what its button says.
    let actions = vec!["off", "Turn off"];
    let (id,): (u32,) = desk.method_call(NAME, "Notify", ("Glide", before, icon, title, body, actions, hints, 0i32)).map_err(|e| e.to_string())?;
    if id == 0 {
        return Err("it wasn’t shown".into());
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_program_that_shows_it_counts() {
        let (closed, pressed) = (|from: &str, id| News::Closed(from.into(), id), |from: &str, id| News::Pressed(from.into(), id));
        assert_eq!(closed(":1.7", 1).means(":1.7", Some(1)), Means::Closed);
        assert_eq!(pressed(":1.7", 1).means(":1.7", Some(1)), Means::Pressed);
        // Heard late from the one before, which had a number 1 too.
        assert_eq!(closed(":1.5", 1).means(":1.7", Some(1)), Means::Nothing);
        assert_eq!(pressed(":1.5", 1).means(":1.7", Some(1)), Means::Nothing);
        assert_eq!(closed(":1.7", 2).means(":1.7", Some(1)), Means::Nothing);
        assert_eq!(closed(":1.7", 1).means(":1.7", None), Means::Nothing);
        assert_eq!(News::Owner(":1.7".into()).means(":1.7", Some(1)), Means::Nothing, "known already");
        assert_eq!(News::Owner(":1.8".into()).means(":1.7", Some(1)), Means::Gone);
        assert_eq!(News::Owner(String::new()).means(":1.7", None), Means::Gone);
    }
}

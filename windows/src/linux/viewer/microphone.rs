//! This computer's microphone for the other one (docs/PROTOCOL.md §14), from PipeWire: the one the desktop
//! has chosen, also when it chooses another one meanwhile, but never one that Glide made (`linux::sources`). A
//! notification says so for as long, because Glide's window may be out of sight.

use crate::linux::pipe::{Setup, Stream, RATE};
use crate::linux::sign::{Events, Sign};
use crate::util::now_us;
use crate::viewer::microphone::{Open, Voice};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub(crate) fn open() -> Open {
    Box::new(|voice: Arc<Voice>| {
        // First: nobody is heard who can't see it.
        let (pressed, hidden, gone) = (voice.clone(), voice.clone(), voice.clone());
        let events = Events {
            words: Box::new(|_| ("The other computer hears your microphone".into(), "A program there is recording from it, through Glide.")),
            turned_off: Box::new(move || pressed.turned_off()),
            // Opened again once this can be shown again.
            hidden: Box::new(move |yes| if yes { hidden.reopen() }),
            gone: Box::new(move |e| {
                crate::viewer_log!("microphone: {e}");
                gone.failed("Your microphone is off, because this desktop can’t show that it is on".into());
            }),
        };
        let sign = Sign::show(events, Arc::new(AtomicBool::new(true))).map_err(|e| {
            crate::viewer_log!("microphone: {e}");
            "Your microphone stays off, because this desktop can’t show that it is on".to_string()
        })?;
        let properties = vec![
            ("media.type", "Audio".to_string()),
            ("media.category", "Capture".into()),
            ("media.role", "Communication".into()),
            // Never what a loudspeaker plays, if there is no microphone.
            ("stream.capture.sink", "false".into()),
            ("node.latency", format!("480/{RATE}")),
            ("node.name", "glide-microphone-capture".into()),
            ("application.name", "Glide".into()),
        ];
        let hear = {
            let voice = voice.clone();
            move |samples: &mut [f32]| {
                let us = samples.len() as u64 * 1_000_000 / RATE as u64;
                voice.heard(now_us().saturating_sub(us), samples);
            }
        };
        let state = move |s: Result<bool, String>| {
            if let Err(e) = s {
                crate::viewer_log!("microphone: {e}");
                voice.failed("Your microphone stopped working".into());
            }
        };
        let setup = Setup { thread: "glide-mic-in", title: "Glide".into(), properties, source: false, #[cfg(test)] any: false };
        match Stream::start(setup, Box::new(hear), Box::new(state)) {
            // The microphone goes first.
            Ok(s) => Ok(Box::new((s, sign))),
            Err(e) => {
                crate::viewer_log!("microphone: {}", e.as_deref().unwrap_or("PipeWire has none to record from"));
                Err("This computer has no microphone that works".into())
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::codec::OpusOut;
    use crate::host::microphone::tests::{Test, OFF, ON};
    use dbus::blocking::Connection;
    use dbus::channel::{MatchingReceiver, Sender as _};
    use dbus::message::MatchRule;
    use dbus::Message;
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// A desktop that shows notifications: their numbers and titles.
    #[derive(Default)]
    struct Screen {
        shown: Mutex<Vec<(u32, String)>>,
        last: Mutex<u32>,
        no_buttons: AtomicBool,
        /// Signals to be sent.
        send: Mutex<Vec<Message>>,
        /// How long it takes to say what it can do.
        slow: Mutex<Duration>,
        quit: AtomicBool,
    }

    struct Desktop {
        screen: Arc<Screen>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    fn signal(name: &str) -> Message {
        Message::new_signal("/org/freedesktop/Notifications", "org.freedesktop.Notifications", name).unwrap()
    }

    fn pressed(id: u32) -> Message {
        signal("ActionInvoked").append2(id, "off")
    }

    impl Desktop {
        /// Instead of the one there is. Its first number comes after `last`.
        fn new(last: u32) -> Desktop {
            Desktop::slow(last, Duration::ZERO)
        }

        fn slow(last: u32, slow: Duration) -> Desktop {
            let screen = Arc::new(Screen { last: Mutex::new(last), slow: Mutex::new(slow), ..Screen::default() });
            let bus = Connection::new_session().expect("a session bus (dbus-run-session)");
            bus.request_name("org.freedesktop.Notifications", true, true, true).unwrap();
            let s = screen.clone();
            let thread = std::thread::spawn(move || {
                let d = s.clone();
                bus.start_receive(
                    MatchRule::new_method_call(),
                    Box::new(move |m: Message, bus: &Connection| {
                        if m.member().as_deref() == Some("GetCapabilities") {
                            std::thread::sleep(*d.slow.lock().unwrap());
                        }
                        let mut shown = d.shown.lock().unwrap();
                        let answer = match m.member().as_deref() {
                            Some("GetCapabilities") => m.method_return().append1(if d.no_buttons.load(Ordering::SeqCst) { vec!["body"] } else { vec!["body", "actions"] }),
                            Some("Notify") => {
                                let (_, before, _, title): (String, u32, String, String) = m.read4().unwrap();
                                assert!(before == 0 || shown.iter().any(|(id, _)| *id == before), "{before}");
                                shown.retain(|(id, _)| *id != before);
                                let mut last = d.last.lock().unwrap();
                                *last += u32::from(before == 0);
                                let id = if before == 0 { *last } else { before };
                                shown.push((id, title));
                                m.method_return().append1(id)
                            }
                            Some("CloseNotification") => {
                                let id: u32 = m.read1().unwrap();
                                shown.retain(|(i, _)| *i != id);
                                m.method_return()
                            }
                            _ => return true,
                        };
                        bus.send(answer).is_ok()
                    }),
                );
                while !s.quit.load(Ordering::SeqCst) {
                    bus.process(Duration::from_millis(20)).unwrap();
                    for m in s.send.lock().unwrap().drain(..) {
                        bus.send(m).unwrap();
                    }
                }
            });
            Desktop { screen, thread: Some(thread) }
        }

        /// The number of the notification with this in its title.
        fn shows(&self, title: &str) -> Option<u32> {
            self.screen.shown.lock().unwrap().iter().find(|(_, t)| t.contains(title)).map(|(id, _)| *id)
        }

        fn is_empty(&self) -> bool {
            self.screen.shown.lock().unwrap().is_empty()
        }

        fn press(&self, id: u32) {
            self.screen.send.lock().unwrap().push(pressed(id));
        }
    }

    impl Drop for Desktop {
        fn drop(&mut self) {
            self.screen.quit.store(true, Ordering::SeqCst);
            let _ = self.thread.take().unwrap().join();
        }
    }

    fn exists() -> bool {
        let out = std::process::Command::new("pw-dump").output().expect("pw-dump").stdout;
        String::from_utf8_lossy(&out).contains("\"glide-microphone\"")
    }

    fn wait(what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A program that records from what the desktop has chosen, and what it hears.
    fn program() -> (Stream, Arc<Mutex<Vec<f32>>>) {
        let heard = Arc::new(Mutex::new(vec![]));
        let h = heard.clone();
        let properties = vec![("media.type", "Audio".to_string()), ("media.category", "Capture".into()), ("node.name", "a-program".into())];
        let setup = Setup { thread: "a-program", title: "A program".into(), properties, source: false, any: true };
        (Stream::start(setup, Box::new(move |s| h.lock().unwrap().extend_from_slice(s)), Box::new(|_| {})).unwrap(), heard)
    }

    /// A microphone of this computer. All it hears is 0.25.
    fn headset() -> Stream {
        let properties = vec![("media.class", "Audio/Source".to_string()), ("node.name", "headset".into()), ("priority.session", "2000".into())];
        Stream::start(Setup { thread: "headset", title: "Headset".into(), properties, source: true, any: false }, Box::new(|s| s.fill(0.25)), Box::new(|_| {})).unwrap()
    }

    /// The host with the system's real parts: what it gets from its viewer is a microphone like any other.
    #[test]
    #[ignore = "needs PipeWire, WirePlumber and a session bus of its own (docs/BUILDING.md)"]
    fn a_program_hears_the_voice() {
        let desktop = Desktop::new(6);
        let mut t = Test::of(crate::host::linux::microphone::open());
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (1, 0));
        assert!(desktop.shows("The microphone of Laptop is on").is_some());
        wait("a microphone", exists);

        let (recording, heard) = program();
        assert_eq!(t.state(), (2, 0), "a program records");
        wait("the notification", || desktop.shows("listening to Laptop") == Some(7));
        // Two seconds of a tone as a viewer sends it, and what the program gets.
        let (mut out, mut packets, start) = (OpusOut::new(1, 48_000, true).unwrap(), vec![], Instant::now());
        let from = now_us();
        let mut seq = 0;
        for i in 0..100u64 {
            let tone: Vec<f32> = (0..960).map(|k| ((i * 960 + k) as f32 * 0.0576).sin() * 0.5).collect();
            out.push(from + i * 20_000, &tone, &mut packets);
            for (us, p) in packets.drain(..) {
                t.mic.on_frame(seq, us, &p);
                seq += 1;
            }
            std::thread::sleep((start + Duration::from_millis(20 * (i + 1))).saturating_duration_since(Instant::now()));
        }
        // Past the beginning: all of it, without a gap.
        let got = std::mem::take(&mut *heard.lock().unwrap());
        let steady = &got[got.len() / 2..];
        assert!(steady.len() > 40_000, "{}", steady.len());
        for piece in steady.chunks_exact(480) {
            let rms = (piece.iter().map(|s| s * s).sum::<f32>() / 480.0).sqrt();
            assert!((0.3..0.41).contains(&rms), "{rms}");
        }
        drop(recording);
        assert_eq!(t.state(), (1, 0), "nobody records");
        t.mic.on_config(&OFF);
        assert_eq!(t.state(), (0, 0));
        assert!(desktop.is_empty() && !exists(), "gone at once");

        // Turned off here: only the desktop can say so, and only about this one.
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (1, 0));
        let id = desktop.shows("Laptop is on").unwrap();
        let other = Connection::new_session().unwrap();
        other.send(pressed(id)).unwrap();
        other.process(Duration::from_millis(300)).unwrap();
        desktop.press(id + 1);
        std::thread::sleep(Duration::from_millis(300));
        assert!(exists(), "still on");
        desktop.press(id);
        assert_eq!(t.state(), (0, 2));
        assert!(!exists());

        // Without a button there is no microphone.
        desktop.screen.no_buttons.store(true, Ordering::SeqCst);
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (0, 1));
        assert!(!exists() && desktop.is_empty());
        desktop.screen.no_buttons.store(false, Ordering::SeqCst);

        // Another program shows the notifications from now on, and takes its time: meanwhile nobody is heard. It has the
        // same number for this one as the program before, which has something to say about its own.
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (1, 0));
        let (recording, _) = program();
        assert_eq!(t.state(), (2, 0));
        wait("the notification", || desktop.shows("listening to Laptop").is_some());
        let id = desktop.shows("listening to Laptop").unwrap();
        let new = Desktop::slow(id - 1, Duration::from_millis(700));
        assert_eq!(t.state(), (1, 0), "as if nobody recorded");
        assert!(new.is_empty() && exists());
        desktop.screen.send.lock().unwrap().extend([signal("NotificationClosed").append2(id, 1u32), pressed(id)]);
        assert_eq!(t.state(), (2, 0), "there again");
        assert_eq!(new.shows("listening to Laptop"), Some(id));
        std::thread::sleep(Duration::from_millis(300));
        assert!(exists(), "the other program’s button doesn’t count");
        new.press(id);
        assert_eq!(t.state(), (0, 2), "the new one’s does");
        wait("no notification", || new.is_empty());
        drop(recording);

        // Then none shows them.
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (1, 0));
        drop((new, desktop));
        assert_eq!(t.state(), (0, 1), "nobody would see it");
        wait("no microphone", || !exists());
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (0, 1));
        assert!(!exists());
    }

    /// The viewer with the system's real parts, on a computer that has another one's microphone too.
    #[test]
    #[ignore = "needs PipeWire, WirePlumber and a session bus of its own (docs/BUILDING.md)"]
    fn a_viewer_lends_only_its_own() {
        let desktop = Desktop::new(6);
        let refused = |why: &str| assert!(open()(Voice::listening()).err().unwrap().contains(why));
        refused("no microphone that works");
        let mut t = Test::of(crate::host::linux::microphone::open());
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (1, 0));
        wait("a microphone", exists);
        refused("no microphone that works");
        assert!(desktop.shows("hears your microphone").is_none(), "gone again");

        let plugged_in = headset();
        let voice = Voice::listening();
        let recording = open()(voice.clone()).unwrap();
        assert!(desktop.shows("The other computer hears your microphone").is_some());
        let mut got = vec![];
        wait("sound", || {
            got.extend(voice.take().1);
            got.len() > 48_000
        });
        assert!(got[24_000..].iter().all(|s| (s - 0.25).abs() < 0.01), "the headset");
        // Its notification isn't there for a moment: to be closed.
        let new = Desktop::slow(6, Duration::from_millis(300));
        wait("closing", || voice.wants_to_reopen());
        voice.take();
        std::thread::sleep(Duration::from_millis(100));
        assert!(voice.take().1.is_empty(), "nothing is heard meanwhile");
        drop(recording);
        let (desktop, voice) = (new, Voice::listening());
        let recording = open()(voice.clone()).unwrap();
        let id = desktop.shows("The other computer hears your microphone").unwrap();
        // Without it: nothing instead.
        drop(plugged_in);
        std::thread::sleep(Duration::from_millis(500));
        voice.take();
        std::thread::sleep(Duration::from_millis(1000));
        assert!(voice.take().1.is_empty());
        assert!(voice.is_on());
        desktop.press(id);
        wait("off", || !voice.is_on());
        drop(recording);
        wait("no notification", || desktop.shows("hears your microphone").is_none());

        let _plugged_in = headset();
        desktop.screen.no_buttons.store(true, Ordering::SeqCst);
        refused("can’t show that it is on");
        t.mic.on_config(&OFF);
        assert_eq!(t.state(), (0, 0), "nobody recorded from the other computer’s");
        drop(desktop);
        refused("can’t show that it is on");
    }
}

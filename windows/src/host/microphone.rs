//! The viewer's microphone on this computer (docs/PROTOCOL.md §14) without anything platform-specific. It is
//! off until the viewer asks for it. Then the platform adds a microphone to the system, for as long as it is
//! on, and shows that it is there; the viewer sends sound only while a program records from it.

use super::log;
use crate::audio::limit::Allowance;
use crate::audio::player::{Format, Player};
use crate::audio::wire::{SoundMsg, MIC_OFF, MIC_ON, MIC_RECORDING, MIC_WHY_CANT, MIC_WHY_HOST, MIC_WHY_VIEWER, SOUND_CAPS_MICROPHONE};
use crate::audio::JitterParams;
use crate::net::Sender;
use crate::protocol::{AudioConfig, HostMsg, AUDIO_CODEC_OFF, AUDIO_CODEC_OPUS};
use crate::util::now_us;
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// What a viewer's microphone sends, and all a host takes.
pub const FORMAT: Format = (48_000, 1);

/// Adds a microphone to the system that programs can record from and shows that it is there. It asks the
/// feed for sound and tells it when somebody records. Dropping the result removes both.
pub type Open = Box<dyn Fn(Arc<Feed>) -> Result<Box<dyn Any>, String> + Send>;

/// host.json `"microphone": {"enabled": true}`: viewers may ask for one.
pub fn enabled_in(c: &super::trust::HostConfig) -> bool {
    c.extra.get("microphone").and_then(|v| v.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(true)
}

/// What is still to be done, the latest only: nothing here can be too much, so "off" is never lost.
#[derive(Default)]
struct Orders {
    /// Off, and `MicState.why`. Comes before `on`, which was asked for later then.
    off: Option<u8>,
    on: bool,
    quit: bool,
}

/// What the platform's microphone gets.
pub struct Feed {
    /// Whose microphone it is, for showing.
    pub viewer: String,
    player: Player,
    listening: AtomicBool,
    state: Mutex<State>,
    orders: Mutex<Orders>,
    /// `orders` or `state` has something new.
    ordered: Condvar,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    on: bool,
    recording: bool,
    /// What shows it here is gone for a moment: as if nobody recorded.
    hidden: bool,
    why: u8,
    /// What the viewer was told last; None: it waits for an answer.
    told: Option<(u8, u8)>,
    /// Nobody asked for it yet.
    fresh: bool,
    /// Whoever is asked at this computer has allowed everything, …
    allowed: bool,
    /// … and the viewer knows that there is a microphone.
    offered: bool,
    over: bool,
}

impl State {
    fn off(&mut self, why: u8) {
        *self = State { why, allowed: self.allowed, offered: self.offered, ..State::default() };
    }

    /// `MicState`.
    fn now(&self) -> (u8, u8) {
        match (self.on, self.recording && !self.hidden) {
            (false, _) => (MIC_OFF, self.why),
            (true, false) => (MIC_ON, 0),
            (true, true) => (MIC_RECORDING, 0),
        }
    }
}

impl Feed {
    /// Fills `out` with what plays now, in `FORMAT`; silence where there is nothing.
    pub fn pull(&self, out: &mut [f32]) {
        if self.listening.load(Ordering::SeqCst) {
            self.player.buffer().pull(out, now_us());
        } else {
            out.fill(0.0);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A program started or stopped recording.
    pub fn recording(&self, on: bool) {
        self.change(|s| s.recording = on);
    }

    /// Nobody can see now that it is on, or everybody can again. Meanwhile it hears nothing, and the viewer closes its own.
    #[cfg(any(test, all(target_os = "linux", feature = "linux-desktop")))]
    pub fn hidden(&self, yes: bool) {
        self.change(|s| s.hidden = yes);
    }

    /// Somebody at this computer turned it off.
    pub fn turned_off(&self) {
        self.order(|o| (o.off, o.on) = (Some(MIC_WHY_HOST), false));
    }

    /// The system took it away.
    pub fn failed(&self, e: &str) {
        log(&format!("microphone: {e}"));
        self.order(|o| (o.off, o.on) = (Some(MIC_WHY_CANT), false));
    }

    fn order(&self, f: impl FnOnce(&mut Orders)) {
        f(&mut self.orders.lock().unwrap_or_else(|e| e.into_inner()));
        self.ordered.notify_all();
    }

    /// Changes the state. Another thread tells the viewer: whoever is here may have to take the microphone away.
    fn change(&self, f: impl FnOnce(&mut State)) {
        let mut s = self.state();
        f(&mut s);
        let listen = s.now().0 == MIC_RECORDING;
        if listen != self.listening.load(Ordering::SeqCst) {
            // Nothing of the last recording is left in the next one.
            self.player.set_muted(false);
            if listen {
                self.player.on_config(&AudioConfig { codec: AUDIO_CODEC_OPUS, sample_rate: FORMAT.0, channels: FORMAT.1 as u8, frame_samples: 960 });
            }
            self.listening.store(listen, Ordering::SeqCst);
        }
        self.changed.notify_all();
    }

    /// Tells the viewer what is so now, until the session is over.
    fn tell(&self, tx: &Sender, opus: u32) {
        let mut s = self.state();
        while !s.over {
            if s.offered != s.allowed {
                let offered = s.allowed;
                s.offered = offered;
                drop(s);
                let flags = opus | if offered { SOUND_CAPS_MICROPHONE } else { 0 };
                let sent = tx.send_plaintext(&HostMsg::Sound(SoundMsg::Caps { flags }).encode());
                s = self.state();
                if offered && sent.is_err() {
                    // Not allowed any more. `Microphone::allowed` says when it is again.
                    (s.allowed, s.offered) = (false, false);
                }
                continue;
            }
            let now = s.now();
            if s.fresh || s.told == Some(now) {
                s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            s.told = Some(now);
            drop(s);
            // This can wait for the connection.
            let _ = tx.send_plaintext(&HostMsg::Sound(SoundMsg::MicState { state: now.0, why: now.1 }).encode());
            s = self.state();
        }
    }
}

/// A session's microphone, on or off. Dropping it turns it off.
pub struct Microphone {
    feed: Arc<Feed>,
    thread: Option<JoinHandle<()>>,
}

impl Microphone {
    /// `opus`: what else is in the viewer's SoundCaps. `offered`: whether the microphone was in the first one.
    pub fn new(open: Open, tx: Sender, session: u64, viewer: String, opus: u32, offered: bool) -> Microphone {
        let state = Mutex::new(State { fresh: true, allowed: offered, offered, ..State::default() });
        let feed = Arc::new(Feed { viewer, player: Player::new(JitterParams::default(), false), listening: AtomicBool::new(false), state, orders: Mutex::default(), ordered: Condvar::new(), changed: Condvar::new() });
        // Everything that can take a while happens there, not where the viewer's input arrives; and what waits for
        // the connection doesn't keep the microphone.
        let f = feed.clone();
        let thread = std::thread::Builder::new().name("glide-mic".into()).spawn(move || run(&open, &f, session)).ok();
        let f = feed.clone();
        let _ = std::thread::Builder::new().name("glide-mic-tell".into()).spawn(move || f.tell(&tx, opus));
        Microphone { feed, thread }
    }

    /// Whether everything is allowed at this computer now (`gate`). If not, it is off and not offered.
    pub fn allowed(&self, yes: bool) {
        if self.feed.state().allowed != yes {
            if !yes {
                self.feed.order(|o| (o.off, o.on) = (Some(MIC_WHY_CANT), false));
            }
            self.feed.change(|s| s.allowed = yes);
        }
    }

    /// The viewer turns it on or off.
    pub fn on_config(&self, c: &AudioConfig) {
        self.feed.order(|o| match c.codec {
            AUDIO_CODEC_OPUS if (c.sample_rate, c.channels as u16) == FORMAT => o.on = true,
            AUDIO_CODEC_OFF => (o.off, o.on) = (Some(MIC_WHY_VIEWER), false),
            _ => (o.off, o.on) = (Some(MIC_WHY_CANT), false),
        });
    }

    pub fn on_frame(&self, seq: u32, capture_time_us: u64, data: &[u8]) {
        if self.feed.listening.load(Ordering::SeqCst) {
            self.feed.player.on_frame(seq, capture_time_us, data, now_us());
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.feed.order(|o| o.quit = true);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.feed.state().over = true;
        self.feed.changed.notify_all();
    }
}

fn run(open: &Open, feed: &Arc<Feed>, session: u64) {
    let mut device = None;
    // Each time shows a notification here.
    let mut times = Allowance::default();
    loop {
        let (off, on) = {
            let mut o = feed.orders.lock().unwrap_or_else(|e| e.into_inner());
            while !o.quit && !o.on && o.off.is_none() {
                o = feed.ordered.wait(o).unwrap_or_else(|e| e.into_inner());
            }
            if o.quit {
                return;
            }
            // One after the other: "off" may come again while it is being turned on.
            let off = o.off.take();
            (off, off.is_none() && std::mem::take(&mut o.on))
        };
        if let Some(why) = off {
            // Gone before the viewer hears of it.
            if device.take().is_some() {
                log(&format!("session {session}: the viewer's microphone is off"));
            }
            feed.change(|s| s.off(why));
        }
        if !on {
            continue;
        }
        if device.is_some() {
            // Asked again: answered again.
            feed.change(|s| s.told = None);
            continue;
        }
        let opened = if times.take(now_us()) { open(feed.clone()) } else { Err("the viewer turns it on and off too often".into()) };
        match opened {
            Ok(d) => {
                log(&format!("session {session}: the viewer's microphone is on"));
                device = Some(d);
                // (A program may record already.)
                feed.change(|s| (s.on, s.told, s.fresh) = (true, None, false));
            }
            Err(e) => {
                log(&format!("session {session}: no microphone: {e}"));
                feed.change(|s| s.off(MIC_WHY_CANT));
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::audio::wire::SOUND_CAPS_OPUS;
    use crate::crypto::{Opener, Sealer};
    use crate::host::trust::HostConfig;
    use std::io::Write;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct Wire(mpsc::Sender<Vec<u8>>);

    impl Write for Wire {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.send(b.to_vec());
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A system that adds microphones, or can't. Tells what happens to them.
    fn system(works: bool) -> (Open, mpsc::Receiver<Option<Arc<Feed>>>) {
        struct Device(mpsc::Sender<Option<Arc<Feed>>>);
        impl Drop for Device {
            fn drop(&mut self) {
                let _ = self.0.send(None);
            }
        }
        let (tx, rx) = mpsc::channel();
        let open = move |f: Arc<Feed>| {
            if !works {
                return Err("no sound here".to_string());
            }
            // As real ones do while they are being added.
            f.recording(false);
            let _ = tx.send(Some(f));
            Ok(Box::new(Device(tx.clone())) as Box<dyn Any>)
        };
        (Box::new(open), rx)
    }

    pub(crate) struct Test {
        pub mic: Microphone,
        wire: mpsc::Receiver<Vec<u8>>,
        opener: Opener,
        system: mpsc::Receiver<Option<Arc<Feed>>>,
    }

    const SOON: Duration = Duration::from_secs(5);
    pub(crate) const ON: AudioConfig = AudioConfig { codec: AUDIO_CODEC_OPUS, sample_rate: 48_000, channels: 1, frame_samples: 960 };
    pub(crate) const OFF: AudioConfig = AudioConfig { codec: 0, sample_rate: 0, channels: 0, frame_samples: 0 };

    impl Test {
        fn new(works: bool) -> Test {
            let (open, system) = system(works);
            Test { system, ..Test::of(open) }
        }

        pub(crate) fn of(open: Open) -> Test {
            let key = crate::identity::Identity::generate().public();
            let (to, wire) = mpsc::channel();
            let tx = Sender::with_writer(Box::new(Wire(to)), None, Sealer::new(&key));
            let system = mpsc::channel().1;
            Test { mic: Microphone::new(open, tx, 1, "Laptop".into(), SOUND_CAPS_OPUS, true), wire, opener: Opener::new(&key), system }
        }

        /// The next MicState.
        pub(crate) fn state(&mut self) -> (u8, u8) {
            match self.next() {
                SoundMsg::MicState { state, why } => (state, why),
                m => panic!("{m:?}"),
            }
        }

        fn next(&mut self) -> SoundMsg {
            let mut record = self.wire.recv_timeout(SOON).expect("a message");
            while record.len() < 4 || record.len() < 4 + u32::from_le_bytes(record[..4].try_into().unwrap()) as usize {
                record.extend(self.wire.recv_timeout(SOON).expect("the rest of it"));
            }
            match HostMsg::decode(self.opener.read_record(&mut &record[..], &mut Vec::new()).unwrap()).unwrap() {
                HostMsg::Sound(m) => m,
                m => panic!("{m:?}"),
            }
        }
    }

    #[test]
    fn it_exists_only_while_it_is_on() {
        let mut t = Test::new(true);
        assert!(t.system.recv_timeout(Duration::from_millis(50)).is_err(), "off in a new session");
        t.mic.on_config(&ON);
        let feed = t.system.recv_timeout(SOON).unwrap().unwrap();
        assert_eq!((t.state(), feed.viewer.as_str()), ((MIC_ON, 0), "Laptop"));
        feed.recording(true);
        feed.recording(true);
        assert_eq!(t.state(), (MIC_RECORDING, 0), "told once");
        feed.recording(false);
        assert_eq!(t.state(), (MIC_ON, 0));
        t.mic.on_config(&OFF);
        assert!(t.system.recv_timeout(SOON).unwrap().is_none());
        assert_eq!(t.state(), (MIC_OFF, MIC_WHY_VIEWER));
        t.mic.on_config(&ON);
        let feed = t.system.recv_timeout(SOON).unwrap().unwrap();
        assert_eq!(t.state(), (MIC_ON, 0));
        feed.turned_off();
        assert!(t.system.recv_timeout(SOON).unwrap().is_none());
        assert_eq!(t.state(), (MIC_OFF, MIC_WHY_HOST));
        t.mic.on_config(&ON);
        assert!(t.system.recv_timeout(SOON).unwrap().is_some());
        let system = t.system;
        drop(t.mic);
        assert!(system.try_recv().unwrap().is_none(), "gone with the session");
    }

    /// "Off" at the host while the microphone is still being added, and a viewer that asks without end.
    #[test]
    fn off_is_never_lost() {
        let (go, wait) = mpsc::channel::<()>();
        let (gone, is_gone) = mpsc::channel();
        struct Device(mpsc::Sender<()>);
        impl Drop for Device {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (here, feeds) = mpsc::channel();
        let mut t = Test::of(Box::new(move |f| {
            let _ = here.send(f);
            let _ = wait.recv();
            Ok(Box::new(Device(gone.clone())))
        }));
        for (off, answer) in [(true, (MIC_OFF, MIC_WHY_HOST)), (false, (MIC_OFF, MIC_WHY_VIEWER))] {
            t.mic.on_config(&ON);
            let feed = feeds.recv_timeout(SOON).unwrap();
            for _ in 0..1000 {
                t.mic.on_config(&ON);
            }
            if off { feed.turned_off() } else { t.mic.on_config(&OFF) }
            go.send(()).unwrap();
            is_gone.recv_timeout(SOON).expect("taken away");
            // (It may hear first that it was on.)
            assert!((0..2).any(|_| t.state() == answer));
        }
        assert!(feeds.recv_timeout(Duration::from_millis(50)).is_err(), "not added again");
    }

    /// Whoever is asked at this computer takes the permission back while a program records.
    #[test]
    fn only_while_everything_is_allowed() {
        let mut t = Test::new(true);
        t.mic.on_config(&ON);
        let feed = t.system.recv_timeout(SOON).unwrap().unwrap();
        assert_eq!(t.state(), (MIC_ON, 0));
        feed.recording(true);
        assert_eq!(t.state(), (MIC_RECORDING, 0));
        t.mic.allowed(true);
        t.mic.allowed(false);
        t.mic.allowed(false);
        assert!(t.system.recv_timeout(SOON).unwrap().is_none(), "gone here");
        let said = [t.next(), t.next()];
        assert!(said.contains(&SoundMsg::Caps { flags: SOUND_CAPS_OPUS }) && said.contains(&SoundMsg::MicState { state: MIC_OFF, why: MIC_WHY_CANT }), "{said:?}");
        t.mic.allowed(true);
        assert_eq!(t.next(), SoundMsg::Caps { flags: SOUND_CAPS_OPUS | SOUND_CAPS_MICROPHONE });
        assert!(t.system.recv_timeout(Duration::from_millis(50)).is_err(), "still off");
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (MIC_ON, 0));
    }

    #[test]
    fn hears_nothing_while_nobody_can_see_it() {
        let mut t = Test::new(true);
        t.mic.on_config(&ON);
        let feed = t.system.recv_timeout(SOON).unwrap().unwrap();
        assert_eq!(t.state(), (MIC_ON, 0));
        feed.recording(true);
        assert_eq!(t.state(), (MIC_RECORDING, 0));
        feed.hidden(true);
        assert_eq!((t.state(), feed.listening.load(Ordering::SeqCst)), ((MIC_ON, 0), false));
        feed.hidden(false);
        assert_eq!((t.state(), feed.listening.load(Ordering::SeqCst)), ((MIC_RECORDING, 0), true));
    }

    #[test]
    fn not_on_and_off_all_the_time() {
        let mut t = Test::new(true);
        for _ in 0..20 {
            t.mic.on_config(&ON);
            assert_eq!(t.state(), (MIC_ON, 0));
            t.mic.on_config(&OFF);
            assert_eq!(t.state(), (MIC_OFF, MIC_WHY_VIEWER));
        }
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (MIC_OFF, MIC_WHY_CANT));
    }

    #[test]
    fn asked_again_answers_again() {
        let mut t = Test::new(true);
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (MIC_ON, 0));
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (MIC_ON, 0));
        t.mic.on_config(&OFF);
        assert_eq!(t.state(), (MIC_OFF, MIC_WHY_VIEWER));
        t.mic.on_config(&OFF);
        assert_eq!(t.state(), (MIC_OFF, MIC_WHY_VIEWER));
    }

    /// A viewer that takes nothing any more doesn't keep the microphone here.
    #[test]
    fn a_blocked_connection_keeps_nothing() {
        struct Stuck(mpsc::Receiver<()>);
        impl Write for Stuck {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                let _ = self.0.recv();
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (open, system) = system(true);
        let (_go, stuck) = mpsc::channel();
        let tx = Sender::with_writer(Box::new(Stuck(stuck)), None, Sealer::new(&crate::identity::Identity::generate().public()));
        let mic = Microphone::new(open, tx, 1, "Laptop".into(), SOUND_CAPS_OPUS, true);
        mic.on_config(&ON);
        let feed = system.recv_timeout(SOON).unwrap().unwrap();
        feed.recording(true);
        feed.recording(false);
        feed.turned_off();
        assert!(system.recv_timeout(SOON).unwrap().is_none(), "gone");
        drop(mic);
    }

    #[test]
    fn says_so_when_it_cannot() {
        let mut t = Test::new(false);
        t.mic.on_config(&ON);
        assert_eq!(t.state(), (MIC_OFF, MIC_WHY_CANT));
        let mut t = Test::new(true);
        for c in [AudioConfig { codec: 1, ..ON }, AudioConfig { channels: 2, ..ON }, AudioConfig { sample_rate: 44_100, ..ON }] {
            t.mic.on_config(&c);
            assert_eq!(t.state(), (MIC_OFF, MIC_WHY_CANT), "another format");
        }
        assert!(t.system.try_recv().is_err());
    }

    /// Programs get the voice while they record, and nothing of it otherwise.
    #[test]
    fn plays_while_a_program_records() {
        let mut t = Test::new(true);
        t.mic.on_config(&ON);
        let feed = t.system.recv_timeout(SOON).unwrap().unwrap();
        t.state();
        let (mut voice, mut packets) = (crate::audio::codec::OpusOut::new(1, 48_000, true).unwrap(), vec![]);
        voice.push(1_000_000, &(0..48_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect::<Vec<_>>(), &mut packets);
        let loudest = |feed: &Feed, ms: u64| {
            let (mut most, until) = (0f32, Instant::now() + Duration::from_millis(ms));
            while Instant::now() < until {
                let mut out = [9.0; 480];
                feed.pull(&mut out);
                most = out.iter().fold(most, |m, s| m.max(s.abs()));
                std::thread::sleep(Duration::from_millis(10));
            }
            most
        };
        let send = |t: &Test| packets[..10].iter().enumerate().for_each(|(i, (us, p))| t.mic.on_frame(i as u32, *us, p));
        send(&t);
        assert_eq!(loudest(&feed, 50), 0.0, "nobody records");
        feed.recording(true);
        t.state();
        send(&t);
        assert!((0.3..0.7).contains(&loudest(&feed, 200)));
        feed.recording(false);
        t.state();
        assert_eq!(loudest(&feed, 50), 0.0);
        feed.recording(true);
        assert_eq!(loudest(&feed, 50), 0.0, "nothing old");
    }

    #[test]
    fn option_from_host_json() {
        let on = |s: &str| enabled_in(&HostConfig::parse(s).unwrap());
        assert!(on("{}") && on(r#"{"microphone": {"enabled": true}}"#) && !on(r#"{"microphone": {"enabled": false}}"#));
    }
}

//! This computer's microphone, for programs on the other one (docs/PROTOCOL.md §14). It is off in every new
//! connection until somebody here turns it on, and the device is open only while a program over there records.
//! It goes off by itself when nobody may be here any more: on lock, on a user switch and after sleep.
//!
//! Three threads, so that nothing keeps the device open: one opens and closes it, one sends (that can wait for
//! the connection), one looks after this computer and the time.

use crate::audio::codec::{OpusOut, OPUS_FRAME, OPUS_RATE};
use crate::audio::limit::Allowance;
use crate::audio::wire::{SoundMsg, MIC_OFF, MIC_ON, MIC_RECORDING, MIC_WHY_HOST, MIC_WHY_VIEWER, SOUND_CAPS_MICROPHONE};
use crate::lock::{Ask, Lock};
use crate::net::Sender;
use crate::protocol::{AudioConfig, ClientMsg, AUDIO_CODEC_OFF, AUDIO_CODEC_OPUS};
use std::any::Any;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Bits per second: a voice has all it needs.
const BITS: i32 = 48_000;
/// What waits at most (160 ms) while the connection takes nothing: what is older isn't worth sending.
const MOST: usize = OPUS_RATE as usize * 160 / 1000;
/// This computer slept if its clocks say more than this.
const SLEPT: Duration = Duration::from_millis(500);

const CANT: &str = "The other computer can’t take a microphone now";
const IS_OFF: &str = "Your microphone is off";

/// Opens the microphone and gives the `Voice` what it hears until the result is dropped. The error is for
/// the user.
pub(crate) type Open = Box<dyn Fn(Arc<Voice>) -> Result<Box<dyn Any>, String> + Send>;
/// Something is different now (`Microphone::sign`, `Microphone::switch`), and what to say about it.
pub(crate) type Tell = Box<dyn Fn(Option<String>) + Send + Sync>;

/// Whether the person who turned it on can still be here.
pub(crate) struct Here {
    pub lock: Ask,
    /// How long this computer has slept since it started.
    pub slept: Box<dyn Fn() -> Duration + Send + Sync>,
    /// How often to look.
    pub every: Duration,
    /// How long the host may take to answer, …
    pub answer: Duration,
    /// … and this computer to say whether it is locked. The device is closed meanwhile.
    pub patience: Duration,
    /// How long "it isn't locked" counts. Nothing is sent on an older answer, however late the next one is.
    pub fresh: Duration,
}

impl Here {
    pub(crate) fn new(lock: Ask) -> Here {
        Here { lock, slept: Box::new(crate::util::slept), every: Duration::from_millis(500), answer: Duration::from_secs(10), patience: Duration::from_secs(2), fresh: Duration::from_millis(1500) }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Off,
    /// The host hasn't answered yet.
    Asked,
    On,
    Recording,
}

#[derive(Default)]
struct State {
    /// This connection's, and whether its host takes a microphone.
    sender: Option<Sender>,
    offered: bool,
    phase: Phase,
    /// Counts what is recorded: nothing of one recording is sent after its end.
    recording: u32,
    /// Somebody here turned it on, for the so-manieth time, …
    clicks: u32,
    /// … then, …
    clicked: Option<Instant>,
    /// … and this computer had slept so long.
    slept: Duration,
    /// When this computer was asked last whether it is locked, if it isn't. Without this the device stays closed.
    unlocked: Option<Instant>,
    /// To be closed and opened again: what shows that it is open is gone for a moment.
    reopen: bool,
    /// It was turned off here, and the host hasn't said so yet.
    off_unanswered: bool,
    /// What the host was told last: on.
    asked_on: bool,
    /// On or off, still to be sent to the host, in this order.
    orders: Vec<bool>,
    /// What the host may change.
    changes: Allowance,
    /// Mono at 48 kHz: what the device heard, the first sample at `from_us`.
    heard: Vec<f32>,
    from_us: u64,
    /// Samples there was no room for since then.
    dropped: usize,
    failed: Option<String>,
    quit: bool,
}

impl State {
    fn listens(&self) -> bool {
        self.phase == Phase::Recording && self.unlocked.is_some()
    }

    fn order(&mut self, on: bool) {
        self.asked_on = on;
        if self.sender.is_some() && self.orders.last() != Some(&on) {
            self.orders.push(on);
        }
    }
}

/// What the device hears goes in here.
pub(crate) struct Voice {
    state: Mutex<State>,
    wake: Condvar,
    here: Here,
    tell: Tell,
}

impl Voice {
    fn new(here: Here, tell: Tell) -> Voice {
        Voice { state: Mutex::new(State { heard: Vec::with_capacity(MOST), ..State::default() }), wake: Condvar::new(), here, tell }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// It slept since the microphone was turned on: whoever did that may be gone.
    fn slept(&self, s: &State) -> bool {
        (self.here.slept)() > s.slept + SLEPT
    }

    /// What is heard may be sent now.
    fn may_send(&self, s: &State) -> bool {
        s.listens() && !s.reopen && s.unlocked.is_some_and(|t| t.elapsed() < self.here.fresh) && !self.slept(s)
    }

    /// Mono at 48 kHz, the first sample recorded at `us` (`now_us`). Never waits for the connection.
    pub(crate) fn heard(&self, us: u64, samples: &[f32]) {
        let mut s = self.state();
        if !self.may_send(&s) {
            return;
        }
        if s.heard.is_empty() {
            s.from_us = us;
        }
        if s.dropped > 0 || s.heard.len() + samples.len() > MOST {
            s.dropped += samples.len();
        } else {
            s.heard.extend_from_slice(samples);
        }
        drop(s);
        self.wake.notify_all();
    }

    /// Without a connection: what the device hears.
    #[cfg(all(test, target_os = "linux", feature = "linux-desktop"))]
    pub(crate) fn listening() -> Arc<Voice> {
        let v = Voice::new(Here { fresh: Duration::MAX, ..Here::new(Box::new(|| Lock::Open)) }, Box::new(|_| {}));
        *v.state() = State { phase: Phase::Recording, unlocked: Some(Instant::now()), slept: crate::util::slept(), ..State::default() };
        Arc::new(v)
    }

    /// What it heard since the last time, and when the first sample was recorded.
    #[cfg(all(test, target_os = "linux", feature = "linux-desktop"))]
    pub(crate) fn take(&self) -> (u64, Vec<f32>) {
        let mut s = self.state();
        s.dropped = 0;
        (s.from_us, std::mem::take(&mut s.heard))
    }

    #[cfg(all(test, target_os = "linux", feature = "linux-desktop"))]
    pub(crate) fn is_on(&self) -> bool {
        self.state().phase != Phase::Off
    }

    /// The device is gone.
    pub(crate) fn failed(&self, e: String) {
        self.state().failed = Some(e);
        self.wake.notify_all();
    }

    /// What shows that the device is open is gone: closed until that is back.
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    pub(crate) fn reopen(&self) {
        let mut s = self.state();
        s.reopen = true;
        s.recording = s.recording.wrapping_add(1);
        s.heard.clear();
        drop(s);
        self.wake.notify_all();
    }

    #[cfg(all(test, target_os = "linux", feature = "linux-desktop"))]
    pub(crate) fn wants_to_reopen(&self) -> bool {
        self.state().reopen
    }

    /// Somebody here turned it off, not in Glide's window.
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    pub(crate) fn turned_off(&self) {
        self.end(self.state(), IS_OFF.into());
    }

    /// Off, and the host is told.
    fn end(&self, mut s: MutexGuard<'_, State>, news: String) {
        if s.phase != Phase::Off {
            s.off_unanswered = true;
            s.order(false);
            self.enter(s, Phase::Off, Some(news));
        }
    }

    fn enter(&self, mut s: MutexGuard<'_, State>, phase: Phase, news: Option<String>) {
        if s.phase != phase {
            crate::viewer_log!("microphone: {}", format!("{phase:?}").to_lowercase());
        }
        s.phase = phase;
        s.recording = s.recording.wrapping_add(1);
        s.heard.clear();
        s.dropped = 0;
        drop(s);
        self.wake.notify_all();
        (self.tell)(news);
    }
}

pub(crate) struct Microphone {
    voice: Arc<Voice>,
    /// Opening and closing, looking, sending.
    threads: Vec<JoinHandle<()>>,
}

impl Microphone {
    pub(crate) fn start(open: Open, here: Here, tell: Tell) -> std::io::Result<Microphone> {
        // (Dropped on an error: that ends the threads there are.)
        let mut m = Microphone { voice: Arc::new(Voice::new(here, tell)), threads: Vec::new() };
        let start = |name: &str, f: Box<dyn FnOnce(&Arc<Voice>) + Send>| {
            let v = m.voice.clone();
            std::thread::Builder::new().name(name.into()).spawn(move || f(&v))
        };
        let threads = [start("glide-mic", Box::new(move |v| open_and_close(&open, v))), start("glide-mic-look", Box::new(|v| look(v))), start("glide-mic-send", Box::new(|v| send(v)))];
        for t in threads {
            m.threads.push(t?);
        }
        Ok(m)
    }

    pub(crate) fn connected(&self, sender: Sender) {
        let mut s = self.voice.state();
        (s.sender, s.offered, s.phase) = (Some(sender), false, Phase::Off);
        (s.off_unanswered, s.asked_on, s.changes) = (false, false, Allowance::default());
        s.orders.clear();
    }

    pub(crate) fn disconnected(&self) {
        let mut s = self.voice.state();
        (s.sender, s.offered) = (None, false);
        s.orders.clear();
        self.voice.enter(s, Phase::Off, None);
    }

    /// From the host.
    pub(crate) fn on_msg(&self, m: &SoundMsg) {
        let mut s = self.voice.state();
        let now = match *m {
            SoundMsg::Caps { flags } => {
                let offers = flags & SOUND_CAPS_MICROPHONE != 0;
                if offers == s.offered || !s.changes.take(crate::util::now_us()) {
                    return;
                }
                s.offered = offers;
                // Never on without its switch.
                let ends = !offers && s.phase != Phase::Off;
                let phase = if ends { Phase::Off } else { s.phase };
                return self.voice.enter(s, phase, ends.then(|| CANT.into()));
            }
            // The host can't turn it on, and may not know yet that it is off.
            SoundMsg::MicState { state, why } if s.phase == Phase::Off => {
                if state == MIC_OFF {
                    s.off_unanswered &= why != MIC_WHY_VIEWER;
                } else if (s.asked_on || !s.off_unanswered) && s.changes.take(crate::util::now_us()) {
                    // An "on" from here arrived after it was turned off there. Nobody here wants it now.
                    s.off_unanswered = true;
                    s.order(false);
                    self.voice.wake.notify_all();
                }
                return;
            }
            SoundMsg::MicState { state: MIC_ON, .. } => Phase::On,
            SoundMsg::MicState { state: MIC_RECORDING, .. } => Phase::Recording,
            // The answer to "off", and it is on again since: the next answer is about that.
            SoundMsg::MicState { state: MIC_OFF, why: MIC_WHY_VIEWER } if s.off_unanswered => {
                s.off_unanswered = false;
                Phase::Asked
            }
            SoundMsg::MicState { state: MIC_OFF, why } => {
                let text = match why {
                    MIC_WHY_HOST => "Your microphone was turned off on the other computer",
                    MIC_WHY_VIEWER => IS_OFF,
                    _ => CANT,
                };
                return self.voice.enter(s, Phase::Off, Some(text.into()));
            }
            _ => return,
        };
        if now == s.phase {
            return;
        }
        if !s.changes.take(crate::util::now_us()) {
            return self.voice.end(s, "The other computer keeps starting and stopping your microphone. It is off now".into());
        }
        let news = (s.phase == Phase::Asked && now == Phase::On).then(|| "Your microphone is on. Programs on the other computer can use it now".into());
        self.voice.enter(s, now, news);
    }

    /// None: this host takes none. Some(on): what the menu shows.
    pub(crate) fn switch(&self) -> Option<bool> {
        let s = self.voice.state();
        let on = s.phase != Phase::Off;
        (s.offered || on).then_some(on)
    }

    /// While it is on, for the sign in the bar: whether somebody listens. From the click on: the host decides
    /// when it hears something, and nobody else would see that it can.
    pub(crate) fn sign(&self) -> Option<bool> {
        match self.voice.state().phase {
            Phase::Off => None,
            p => Some(p == Phase::Recording),
        }
    }

    /// Somebody here turned it on or off.
    pub(crate) fn toggle(&self) {
        let slept = (self.voice.here.slept)();
        let mut s = self.voice.state();
        if s.phase != Phase::Off {
            return self.voice.end(s, IS_OFF.into());
        }
        if !s.offered {
            return;
        }
        (s.clicks, s.clicked, s.slept, s.unlocked) = (s.clicks.wrapping_add(1), Some(Instant::now()), slept, None);
        s.order(true);
        self.voice.enter(s, Phase::Asked, None);
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.voice.state().quit = true;
        self.voice.wake.notify_all();
        // Not the last one, which may still wait for a connection.
        for t in self.threads.drain(..).take(2) {
            let _ = t.join();
        }
    }
}

fn config(on: bool) -> ClientMsg {
    ClientMsg::Sound(SoundMsg::MicConfig(if on {
        AudioConfig { codec: AUDIO_CODEC_OPUS, sample_rate: OPUS_RATE, channels: 1, frame_samples: OPUS_FRAME as u16 }
    } else {
        AudioConfig { codec: AUDIO_CODEC_OFF, sample_rate: 0, channels: 0, frame_samples: 0 }
    }))
}

/// Has the device open while it is wanted. Never waits for the connection.
fn open_and_close(open: &Open, voice: &Arc<Voice>) {
    let mut device: Option<Box<dyn Any>> = None;
    loop {
        let mut s = voice.state();
        while !s.quit && s.listens() == device.is_some() && s.failed.is_none() && !s.reopen {
            s = voice.wake.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if s.quit {
            return;
        }
        let (failed, wanted) = (s.failed.take(), s.listens() && !s.reopen);
        drop(s);
        if !wanted {
            device = None;
            // Only now: nothing of the one that was open counts any more.
            voice.state().reopen = false;
            continue;
        }
        let opened = match failed {
            Some(e) => Err(e),
            None => open(voice.clone()),
        };
        match opened {
            Ok(d) => device = Some(d),
            Err(e) => {
                device = None;
                crate::viewer_log!("microphone: {e}");
                voice.end(voice.state(), e);
            }
        }
    }
}

/// Turns it off when this computer is locked, slept, or doesn't say, and when the host doesn't answer.
fn look(voice: &Voice) {
    let here = &voice.here;
    // Since when this computer hasn't said whether it is locked.
    let mut silent: Option<Instant> = None;
    loop {
        let mut s = voice.state();
        while !s.quit && s.phase == Phase::Off {
            silent = None;
            s = voice.wake.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if s.quit {
            return;
        }
        let clicks = s.clicks;
        drop(s);
        let asked = Instant::now();
        let lock = (here.lock)();
        let mut s = voice.state();
        if s.phase == Phase::Off || s.clicks != clicks {
            continue;
        }
        let because = |why: &str| Some(format!("{IS_OFF}, because {why}"));
        let ends = match lock {
            _ if voice.slept(&s) => because("this computer was asleep"),
            Lock::Locked => because("this computer was locked"),
            Lock::Unknown(why) if silent.get_or_insert_with(Instant::now).elapsed() >= here.patience => {
                crate::viewer_log!("microphone: {why}");
                because("Glide can’t tell whether this computer is locked")
            }
            _ if s.phase == Phase::Asked && s.clicked.is_none_or(|t| t.elapsed() >= here.answer) => because("the other computer doesn’t answer"),
            _ => None,
        };
        if let Some(why) = ends {
            voice.end(s, why);
            continue;
        }
        if lock == Lock::Open {
            silent = None;
        }
        // Without an answer it counts as locked.
        let before = std::mem::replace(&mut s.unlocked, (lock == Lock::Open).then_some(asked));
        if before.is_some() != s.unlocked.is_some() {
            voice.wake.notify_all();
        }
        drop(voice.wake.wait_timeout_while(s, here.every, |s| !s.quit && s.phase != Phase::Off && s.clicks == clicks));
    }
}

/// Sends what the device hears, and on and off.
fn send(voice: &Voice) {
    let mut out: Option<(u32, OpusOut)> = None;
    let (mut seq, mut packets, mut taken) = (0u32, vec![], Vec::with_capacity(MOST));
    loop {
        let mut s = voice.state();
        while !s.quit && s.heard.is_empty() && s.orders.is_empty() {
            s = voice.wake.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        let (quit, orders, sender) = (s.quit, std::mem::take(&mut s.orders), s.sender.clone());
        std::mem::swap(&mut taken, &mut s.heard);
        let (us, dropped, recording) = (s.from_us, std::mem::take(&mut s.dropped), s.recording);
        drop(s);
        for on in orders {
            sender.iter().for_each(|s| drop(s.send(&config(on))));
        }
        if quit {
            return;
        }
        if taken.is_empty() {
            continue;
        }
        if out.as_ref().is_none_or(|(r, _)| *r != recording) {
            out = OpusOut::new(1, BITS, true).map(|o| (recording, o));
        }
        let Some((_, o)) = &mut out else {
            taken.clear();
            voice.end(voice.state(), "This computer can’t send sound".into());
            continue;
        };
        o.push(us, &taken, &mut packets);
        taken.clear();
        for (capture_time_us, data) in packets.drain(..) {
            // Asked when its turn has come: it may have waited for others.
            let still = || {
                let s = voice.state();
                s.recording == recording && voice.may_send(&s)
            };
            if let Some(s) = &sender {
                let _ = s.send_if(&ClientMsg::Sound(SoundMsg::MicFrame { seq, capture_time_us, data }), still);
            }
            seq = seq.wrapping_add(1);
        }
        seq = seq.wrapping_add((dropped / OPUS_FRAME) as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::wire::{MIC_WHY_CANT, SOUND_CAPS_OPUS};
    use crate::crypto::{Opener, Sealer};
    use std::sync::mpsc;
    use std::time::Duration;

    const SOON: Duration = Duration::from_secs(5);
    const SHORT: Duration = Duration::from_millis(50);

    struct Wire(mpsc::Sender<Vec<u8>>);
    impl std::io::Write for Wire {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.send(b.to_vec());
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// This computer, as a test wants it.
    struct Desk {
        lock: Mutex<Lock>,
        slept: Mutex<Duration>,
    }

    struct Test {
        mic: Microphone,
        desk: Arc<Desk>,
        /// The device: opened with this voice, or closed.
        device: mpsc::Receiver<Option<Arc<Voice>>>,
        told: mpsc::Receiver<Option<String>>,
        wire: mpsc::Receiver<Vec<u8>>,
        opener: Opener,
    }

    impl Test {
        fn new(works: bool) -> Test {
            Test::with(works, Duration::from_secs(60), Lock::Open)
        }

        fn with(works: bool, answer: Duration, lock: Lock) -> Test {
            Test::here(works, answer, Duration::from_secs(60), lock)
        }

        fn here(works: bool, answer: Duration, fresh: Duration, lock: Lock) -> Test {
            struct Device(mpsc::Sender<Option<Arc<Voice>>>);
            impl Drop for Device {
                fn drop(&mut self) {
                    let _ = self.0.send(None);
                }
            }
            let ((tx, device), (tell, told), (to, wire)) = (mpsc::channel(), mpsc::channel(), mpsc::channel());
            let open: Open = Box::new(move |v| {
                if !works {
                    return Err("This computer has no microphone".into());
                }
                let _ = tx.send(Some(v));
                Ok(Box::new(Device(tx.clone())))
            });
            let tell = Mutex::new(tell);
            let desk = Arc::new(Desk { lock: Mutex::new(lock), slept: Mutex::default() });
            let (d, e) = (desk.clone(), desk.clone());
            let here = Here { lock: Box::new(move || *d.lock.lock().unwrap()), slept: Box::new(move || *e.slept.lock().unwrap()), every: Duration::from_millis(5), answer, patience: Duration::from_millis(50), fresh };
            let mic = Microphone::start(open, here, Box::new(move |t| drop(tell.lock().unwrap().send(t)))).unwrap();
            let key = crate::identity::Identity::generate().public();
            mic.connected(Sender::with_writer(Box::new(Wire(to)), None, Sealer::new(&key)));
            Test { mic, desk, device, told, wire, opener: Opener::new(&key) }
        }

        fn host(&self, state: u8, why: u8) {
            self.mic.on_msg(&SoundMsg::MicState { state, why });
        }

        fn said(&self) -> String {
            loop {
                if let Some(t) = self.told.recv_timeout(SOON).expect("something is said") {
                    return t;
                }
            }
        }

        /// Turned on, and a program records.
        #[track_caller]
        fn on(&mut self) -> Arc<Voice> {
            self.answer();
            self.opened("microphone activation")
        }

        #[track_caller]
        fn answer(&mut self) {
            self.mic.on_msg(&SoundMsg::Caps { flags: SOUND_CAPS_MICROPHONE });
            self.mic.toggle();
            assert_eq!(self.sent(), config(true));
            self.host(MIC_RECORDING, 0);
        }

        #[track_caller]
        fn opened(&self, stage: &str) -> Arc<Voice> {
            match self.device.recv_timeout(SOON) {
                Ok(Some(voice)) => voice,
                Ok(None) => panic!("{stage}: expected device open after MIC_RECORDING, got close"),
                Err(e) => panic!(
                    "{stage}: expected device open after MIC_RECORDING, got {e:?} (phase {:?})",
                    self.mic.voice.state().phase
                ),
            }
        }

        /// It went off by itself, and everybody knows.
        fn is_off(&mut self) -> String {
            assert_eq!(self.sent(), config(false));
            let why = self.said();
            assert_eq!((self.mic.switch(), self.mic.sign()), (Some(false), None));
            why
        }

        #[track_caller]
        fn sent(&mut self) -> ClientMsg {
            let mut record = self.wire.recv_timeout(SOON).expect("a message");
            while record.len() < 4 || record.len() < 4 + u32::from_le_bytes(record[..4].try_into().unwrap()) as usize {
                record.extend(self.wire.recv_timeout(SOON).expect("the rest of it"));
            }
            ClientMsg::decode(&self.opener.read_record(&mut &record[..], &mut Vec::new()).unwrap()).unwrap()
        }
    }

    #[test]
    fn listens_only_while_a_program_records() {
        let mut t = Test::new(true);
        t.mic.toggle();
        assert_eq!((t.mic.switch(), t.mic.sign()), (None, None), "the host said nothing about it");
        t.mic.on_msg(&SoundMsg::Caps { flags: SOUND_CAPS_OPUS });
        assert_eq!(t.mic.switch(), None);
        t.mic.on_msg(&SoundMsg::Caps { flags: SOUND_CAPS_MICROPHONE });
        assert_eq!((t.mic.switch(), t.mic.sign()), (Some(false), None));
        // A host can't turn it on.
        t.host(MIC_RECORDING, 0);
        assert!(t.device.recv_timeout(SHORT).is_err() && t.mic.switch() == Some(false));
        assert_eq!(t.sent(), config(false), "and hears that");
        t.host(MIC_OFF, MIC_WHY_VIEWER);

        t.mic.toggle();
        assert_eq!(t.sent(), config(true));
        assert_eq!((t.mic.switch(), t.mic.sign()), (Some(true), Some(false)), "in view from the click on");
        t.host(MIC_ON, 0);
        assert!(t.said().contains("is on") && t.mic.sign() == Some(false));
        assert!(t.device.recv_timeout(SHORT).is_err(), "nobody listens yet");
        t.host(MIC_RECORDING, 0);
        let voice = t.device.recv_timeout(SOON).unwrap().unwrap();
        assert_eq!(t.mic.sign(), Some(true));
        voice.heard(5_000_000, &[0.1; 2400]);
        for i in 0..2 {
            let ClientMsg::Sound(SoundMsg::MicFrame { seq, capture_time_us, data }) = t.sent() else { panic!() };
            assert_eq!((seq, data.len()), (i, 120));
            assert!(capture_time_us.abs_diff(5_000_000 + i as u64 * 20_000) < 10_000, "{capture_time_us}");
        }
        t.host(MIC_ON, 0);
        assert!(t.device.recv_timeout(SOON).unwrap().is_none(), "closed");
        voice.heard(6_000_000, &[0.1; 2400]);
        t.host(MIC_RECORDING, 0);
        t.device.recv_timeout(SOON).unwrap().unwrap();
        assert!(t.wire.recv_timeout(SHORT).is_err());
        t.mic.toggle();
        assert_eq!(t.sent(), config(false));
        assert!(t.said().contains("is off") && t.device.recv_timeout(SOON).unwrap().is_none());
        t.host(MIC_RECORDING, 0);
        assert_eq!((t.mic.switch(), t.mic.sign()), (Some(false), None), "the host didn't know yet");
    }

    #[test]
    fn off_after_every_end() {
        let mut t = Test::new(true);
        t.on();
        t.host(MIC_OFF, MIC_WHY_HOST);
        assert!(t.said().contains("turned off on the other computer"));
        assert!(t.device.recv_timeout(SOON).unwrap().is_none() && t.mic.switch() == Some(false));
        t.mic.toggle();
        assert_eq!(t.sent(), config(true));
        t.host(MIC_OFF, MIC_WHY_CANT);
        assert!(t.said().contains("can’t") && t.mic.switch() == Some(false));
        // The host takes none any more.
        t.on();
        t.mic.on_msg(&SoundMsg::Caps { flags: 0 });
        assert!(t.device.recv_timeout(SOON).unwrap().is_none() && t.mic.switch().is_none() && t.mic.sign().is_none());
        t.host(MIC_RECORDING, 0);
        assert!(t.device.recv_timeout(SHORT).is_err());
        assert_eq!(t.sent(), config(false));
        // Its device went away.
        t.said();
        t.on().failed("The microphone is gone".into());
        assert_eq!(t.is_off(), "The microphone is gone");
        assert!(t.device.recv_timeout(SOON).unwrap().is_none());
        t.on();
        t.mic.disconnected();
        assert!(t.device.recv_timeout(SOON).unwrap().is_none() && t.mic.switch().is_none() && t.mic.sign().is_none());
        t.mic.toggle();
        assert_eq!(t.mic.switch(), None);
    }

    /// Only the answer to "off" says "off, by you" to somebody who has turned it on again.
    #[test]
    fn a_host_cannot_keep_it_waiting() {
        let mut t = Test::new(true);
        t.answer();
        t.opened("first activation before off/on");
        t.mic.toggle();
        t.mic.toggle();
        assert_eq!((t.sent(), t.sent()), (config(false), config(true)));
        t.host(MIC_OFF, MIC_WHY_VIEWER);
        assert_eq!((t.mic.switch(), t.mic.sign()), (Some(true), Some(false)));
        t.host(MIC_ON, 0);
        t.host(MIC_OFF, MIC_WHY_VIEWER);
        assert_eq!((t.mic.switch(), t.mic.sign()), (Some(false), None));
        t.host(MIC_RECORDING, 0);
        assert!(t.device.recv_timeout(SOON).unwrap().is_none() && t.device.recv_timeout(SHORT).is_err());
        assert_eq!(t.sent(), config(false));

        let mut t = Test::with(true, SHORT, Lock::Open);
        // look() asks for this lock outside the voice mutex, before checking the
        // deadline. Observe Asked first. The click still starts the real 50 ms timer.
        let desk = t.desk.clone();
        let gate = desk.lock.lock().unwrap();
        t.mic.on_msg(&SoundMsg::Caps { flags: SOUND_CAPS_MICROPHONE });
        t.mic.toggle();
        let pending = (t.sent(), t.mic.sign());
        drop(gate);
        assert_eq!(pending, (config(true), Some(false)), "unanswered request before watchdog check");
        assert!(t.is_off().contains("doesn’t answer"));
        t.host(MIC_RECORDING, 0);
        assert!(t.device.recv_timeout(SHORT).is_err(), "too late");
        // This time deliver the answer before the watchdog checks. Release it
        // before waiting for the device, which needs a successful lock check.
        let gate = desk.lock.lock().unwrap();
        t.answer();
        drop(gate);
        t.opened("second activation after late answer");
        assert!(t.wire.recv_timeout(SHORT * 3).is_err() && t.mic.sign() == Some(true));
    }

    #[test]
    fn off_when_nobody_may_be_here() {
        let mut t = Test::new(true);
        for lock in [Lock::Locked, Lock::Unknown("a test")] {
            let voice = t.on();
            *t.desk.lock.lock().unwrap() = lock;
            assert!(t.device.recv_timeout(SOON).unwrap().is_none(), "closed");
            voice.heard(0, &[0.1; 2400]);
            let why = t.is_off();
            assert!(why.contains(if lock == Lock::Locked { "was locked" } else { "can’t tell" }), "{why}");
            *t.desk.lock.lock().unwrap() = Lock::Open;
            assert!(t.device.recv_timeout(SHORT).is_err() && t.mic.switch() == Some(false), "and it stays off");
        }
        let voice = t.on();
        *t.desk.slept.lock().unwrap() += Duration::from_secs(30);
        voice.heard(0, &[0.1; 2400]);
        assert!(t.is_off().contains("asleep"), "and nothing was sent before that");
        t.device.recv_timeout(SOON).unwrap();
        // Slept before: that doesn't count.
        t.on();
        assert!(t.wire.recv_timeout(SHORT).is_err() && t.mic.sign() == Some(true));

        // Never opened before it is clear.
        let mut t = Test::with(true, SOON, Lock::Unknown("a test"));
        t.mic.on_msg(&SoundMsg::Caps { flags: SOUND_CAPS_MICROPHONE });
        t.mic.toggle();
        assert_eq!(t.sent(), config(true));
        t.host(MIC_RECORDING, 0);
        assert!(t.is_off().contains("can’t tell") && t.device.try_recv().is_err());
    }

    /// Turned off at the host while "off" and "on" from here were on their way to it.
    #[test]
    fn two_that_cross_agree_in_the_end() {
        let mut t = Test::new(true);
        t.on();
        t.mic.toggle();
        t.mic.toggle();
        assert_eq!((t.sent(), t.sent()), (config(false), config(true)));
        t.host(MIC_OFF, MIC_WHY_HOST);
        assert!(t.mic.switch() == Some(false) && t.device.recv_timeout(SOON).unwrap().is_none());
        // It may leave out its answer to "off".
        for _ in 0..3 {
            t.host(MIC_ON, 0);
        }
        assert_eq!(t.sent(), config(false));
        assert!(t.wire.recv_timeout(SHORT).is_err(), "once");
        t.host(MIC_OFF, MIC_WHY_VIEWER);
        // An ordinary "off" that the host hasn't heard yet says enough.
        t.on();
        t.mic.toggle();
        assert_eq!(t.sent(), config(false));
        t.host(MIC_ON, 0);
        t.host(MIC_RECORDING, 0);
        assert!(t.wire.recv_timeout(SHORT).is_err() && t.mic.switch() == Some(false));
        // Not without end either.
        for _ in 0..1000 {
            t.host(MIC_OFF, MIC_WHY_VIEWER);
            t.host(MIC_ON, 0);
        }
        std::thread::sleep(SHORT);
        assert!(t.wire.try_iter().count() < 30);
    }

    /// The question whether this computer is locked gets no answer: the last one doesn't count for long.
    #[test]
    fn an_old_answer_about_the_lock_expires() {
        let mut t = Test::here(true, SOON, Duration::from_millis(500), Lock::Open);
        let voice = t.on();
        let desk = t.desk.clone();
        let hangs = desk.lock.lock().unwrap();
        std::thread::sleep(Duration::from_millis(600));
        voice.heard(0, &[0.1; 2400]);
        assert!(t.wire.recv_timeout(SHORT).is_err(), "nobody knows");
        drop(hangs);
        let end = Instant::now() + SOON;
        while t.wire.try_recv().is_err() {
            assert!(Instant::now() < end, "it is still on");
            voice.heard(100_000, &[0.1; 960]);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
    fn closed_until_it_can_be_seen_again() {
        let mut t = Test::new(true);
        let voice = t.on();
        voice.reopen();
        assert!(t.device.recv_timeout(SOON).unwrap().is_none(), "closed first");
        let voice = t.device.recv_timeout(SOON).unwrap().expect("and opened again");
        voice.heard(0, &[0.1; 2400]);
        assert!(matches!(t.sent(), ClientMsg::Sound(SoundMsg::MicFrame { .. })) && t.mic.sign() == Some(true));
    }

    /// Turned off while a packet waits for others on the same connection.
    #[test]
    fn off_while_a_packet_waits_for_its_turn() {
        struct Gate(Arc<Mutex<()>>, mpsc::Sender<usize>);
        impl std::io::Write for Gate {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                let _ = self.1.send(0);
                drop(self.0.lock());
                let _ = self.1.send(b.len());
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let t = Test::new(true);
        let (gate, (wrote, written)) = (Arc::new(Mutex::new(())), mpsc::channel());
        let sender = Sender::with_writer(Box::new(Gate(gate.clone(), wrote)), None, Sealer::new(&crate::handshake::random32()));
        t.mic.connected(sender.clone());
        t.mic.on_msg(&SoundMsg::Caps { flags: SOUND_CAPS_MICROPHONE });
        t.mic.toggle();
        while written.recv_timeout(SOON).unwrap() == 0 {}
        t.host(MIC_RECORDING, 0);
        let voice = t.device.recv_timeout(SOON).unwrap().unwrap();
        let closed = gate.lock().unwrap();
        let other = std::thread::spawn(move || sender.send_plaintext(&[0; 5000]).unwrap());
        assert_eq!(written.recv_timeout(SOON), Ok(0), "it is being sent");
        voice.heard(0, &[0.1; 2400]);
        std::thread::sleep(SHORT);
        t.mic.toggle();
        assert!(t.device.recv_timeout(SOON).unwrap().is_none());
        drop(closed);
        other.join().unwrap();
        let mut all = vec![];
        while let Ok(n) = written.recv_timeout(SHORT * 4) {
            all.extend((n > 0).then_some(n));
        }
        assert!(all[0] > 5000 && all.len() == 2 && all[1] < 100, "only the other one and off: {all:?}");
    }

    #[test]
    fn a_host_cannot_open_and_close_it_all_the_time() {
        let mut t = Test::new(true);
        t.on();
        for _ in 0..1000 {
            t.host(MIC_ON, 0);
            t.host(MIC_RECORDING, 0);
            t.host(MIC_RECORDING, 0);
        }
        let told = t.told.try_iter().collect::<Vec<_>>();
        assert!(told.len() < 30 && told.last().unwrap().as_ref().unwrap().contains("keeps starting"), "{told:?}");
        assert_eq!((t.sent(), t.mic.switch()), (config(false), Some(false)));
        for i in 0..1000 {
            t.mic.on_msg(&SoundMsg::Caps { flags: i % 2 });
        }
        assert!(t.told.try_iter().count() < 30);
    }

    /// A connection that takes nothing doesn't keep the device open, and nothing goes out late.
    #[test]
    fn off_while_the_connection_is_stuck() {
        struct Stuck(mpsc::Receiver<()>, mpsc::Sender<usize>);
        impl std::io::Write for Stuck {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                let _ = self.0.recv();
                let _ = self.1.send(b.len());
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let t = Test::new(true);
        let ((go, stuck), (wrote, written)) = (mpsc::channel(), mpsc::channel());
        t.mic.connected(Sender::with_writer(Box::new(Stuck(stuck, wrote)), None, Sealer::new(&crate::handshake::random32())));
        t.mic.on_msg(&SoundMsg::Caps { flags: SOUND_CAPS_MICROPHONE });
        t.mic.toggle();
        t.host(MIC_RECORDING, 0);
        let voice = t.device.recv_timeout(SOON).unwrap().unwrap();
        // The order to turn it on is still on its way; these wait behind it.
        voice.heard(0, &[0.1; 4800]);
        t.mic.toggle();
        assert!(t.device.recv_timeout(SOON).unwrap().is_none(), "closed at once");
        drop(go);
        let mut all = vec![];
        while let Ok(n) = written.recv_timeout(SHORT * 4) {
            all.push(n);
        }
        assert!(all.iter().all(|&n| n < 100), "no voice: {all:?}");
    }

    #[test]
    fn says_why_it_hears_nothing_and_never_sends_late() {
        let mut t = Test::new(false);
        t.mic.on_msg(&SoundMsg::Caps { flags: SOUND_CAPS_MICROPHONE });
        t.mic.toggle();
        assert_eq!(t.sent(), config(true));
        t.host(MIC_RECORDING, 0);
        assert_eq!((t.said().as_str(), t.sent()), ("This computer has no microphone", config(false)));
        assert_eq!(t.mic.switch(), Some(false));

        // More than fits: the newest is left out, never kept for later.
        let v = Voice::new(Here { slept: Box::new(|| Duration::ZERO), ..Here::new(Box::new(|| Lock::Open)) }, Box::new(|_| {}));
        (v.state().phase, v.state().unlocked) = (Phase::Recording, Some(Instant::now()));
        for i in 0..30 {
            v.heard(1_000 + i * 10_000, &[0.0; 480]);
        }
        let s = v.state();
        assert_eq!((s.heard.len(), s.dropped, s.from_us), (MOST, 14 * 480, 1_000));
    }
}

//! The host's side of sound (docs/PROTOCOL.md §3.2) without anything platform-specific: cuts what the
//! platform captured into frames of at most 10 ms, numbers them, and drops them when the connection
//! can't keep up. Sound never waits for video.

use super::log;
use crate::net::Sender;
use crate::protocol::{AudioConfig, HostMsg, AUDIO_CODEC_OFF, AUDIO_CODEC_PCM_S16};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};

/// Messages waiting for the connection before frames are dropped: a quarter of a second.
const BACKLOG: usize = 25;

/// host.json `"audio": {"enabled": true}`, as on the Mac.
pub fn enabled_in(c: &super::trust::HostConfig) -> bool {
    c.extra.get("audio").and_then(|v| v.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(true)
}

/// Tells the viewer that this session has no sound.
pub fn send_off(tx: &Sender) {
    let off = AudioConfig { codec: AUDIO_CODEC_OFF, sample_rate: 0, channels: 0, frame_samples: 0 };
    let _ = tx.send_plaintext(&HostMsg::AudioConfig(off).encode());
}

/// The viewer's AudioEnable.
#[derive(Debug)]
pub struct AudioSwitch {
    on: AtomicBool,
    /// Counts how often it was turned on again.
    restarts: AtomicU32,
}

impl Default for AudioSwitch {
    fn default() -> AudioSwitch {
        AudioSwitch { on: AtomicBool::new(true), restarts: AtomicU32::new(0) }
    }
}

impl AudioSwitch {
    pub fn set(&self, on: bool) {
        if on {
            // Before `on`: the first frame after it follows a new AudioConfig.
            self.restarts.fetch_add(1, Ordering::SeqCst);
        }
        self.on.store(on, Ordering::SeqCst);
    }
}

/// Sound toward the viewer, in the order it is pushed.
pub struct AudioOut {
    q: mpsc::SyncSender<Vec<u8>>,
    switch: Arc<AudioSwitch>,
    restarts: u32,
    /// What the viewer was told: rate, channels.
    told: Option<(u32, u8)>,
    seq: u32,
    dropping: bool,
}

impl AudioOut {
    pub fn new(tx: Sender, switch: Arc<AudioSwitch>) -> AudioOut {
        let (q, rx) = mpsc::sync_channel::<Vec<u8>>(BACKLOG);
        // Ends when `AudioOut` is gone or the connection is closed.
        std::thread::spawn(move || {
            for m in rx {
                if tx.send_plaintext(&m).is_err() && tx.is_closed() {
                    break;
                }
            }
        });
        AudioOut { q, switch, restarts: 0, told: None, seq: 0, dropping: false }
    }

    /// Sound as it was captured: interleaved samples (±1.0), the first one captured at `capture_us`.
    /// The format may change from call to call, and silence may simply be missing. Never blocks.
    pub fn push(&mut self, capture_us: u64, sample_rate: u32, channels: u8, samples: &[f32]) {
        if !self.switch.on.load(Ordering::SeqCst) || sample_rate < 100 || channels == 0 {
            return;
        }
        let restarts = self.switch.restarts.load(Ordering::SeqCst);
        if restarts != self.restarts {
            self.restarts = restarts;
            self.told = None;
        }
        let ch = channels as usize;
        let n = samples.len() / ch;
        let max = (sample_rate / 100) as usize;
        let parts = n.div_ceil(max);
        let mut at = 0;
        for i in 0..parts {
            let len = n / parts + usize::from(i < n % parts);
            let us = capture_us + at as u64 * 1_000_000 / sample_rate as u64;
            let data = samples[at * ch..(at + len) * ch].iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()).collect();
            at += len;
            let seq = self.seq;
            self.seq = seq.wrapping_add(1);
            let frame = HostMsg::AudioFrame { seq, capture_time_us: us, data }.encode();
            match self.tell(sample_rate, channels, max).and_then(|()| self.q.try_send(frame)) {
                Ok(()) => self.dropping = false,
                Err(mpsc::TrySendError::Full(_)) => {
                    if !std::mem::replace(&mut self.dropping, true) {
                        log("audio: the connection is behind; dropping sound");
                    }
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return, // the session is ending
            }
        }
    }

    /// Tells the viewer the format before anything plays, so that it can offer to mute this computer.
    pub fn announce(&mut self, sample_rate: u32, channels: u8) {
        let _ = self.tell(sample_rate, channels, (sample_rate / 100) as usize);
    }

    /// AudioConfig, if the viewer doesn't know the format yet.
    fn tell(&mut self, sample_rate: u32, channels: u8, max: usize) -> Result<(), mpsc::TrySendError<Vec<u8>>> {
        if self.told != Some((sample_rate, channels)) {
            let c = AudioConfig { codec: AUDIO_CODEC_PCM_S16, sample_rate, channels, frame_samples: max as u16 };
            self.q.try_send(HostMsg::AudioConfig(c).encode())?;
            log(&format!("audio: {sample_rate} Hz, {channels} channels"));
            self.told = Some((sample_rate, channels));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Opener, Sealer};
    use crate::host::trust::HostConfig;
    use std::io::Write;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// The connection's other end; writes wait while the lock is held.
    #[derive(Clone, Default)]
    struct Wire(Arc<Mutex<Vec<u8>>>);

    impl Write for Wire {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct Peer {
        wire: Wire,
        opener: Opener,
        got: Vec<HostMsg>,
    }

    impl Peer {
        fn new() -> (AudioOut, Arc<AudioSwitch>, Peer) {
            let key = crate::identity::Identity::generate().public();
            let wire = Wire::default();
            let tx = Sender::with_writer(Box::new(wire.clone()), None, Sealer::new(&key));
            let switch = Arc::new(AudioSwitch::default());
            (AudioOut::new(tx, switch.clone()), switch, Peer { wire, opener: Opener::new(&key), got: vec![] })
        }

        /// The next `n` messages.
        fn take(&mut self, n: usize) -> Vec<HostMsg> {
            let end = Instant::now() + Duration::from_secs(5);
            while self.got.len() < n {
                assert!(Instant::now() < end, "only {} of {n} messages", self.got.len());
                std::thread::sleep(Duration::from_millis(1));
                let mut w = self.wire.0.lock().unwrap();
                let mut r = &w[..];
                // Whole records only.
                while r.len() >= 4 && r.len() >= 4 + u32::from_le_bytes(r[..4].try_into().unwrap()) as usize {
                    self.got.push(HostMsg::decode(self.opener.read_record(&mut r, &mut Vec::new()).unwrap()).unwrap());
                }
                let done = w.len() - r.len();
                w.drain(..done);
            }
            self.got.drain(..n).collect()
        }
    }

    fn config(m: &HostMsg) -> (u32, u8, u16) {
        match m {
            HostMsg::AudioConfig(c) if c.codec == AUDIO_CODEC_PCM_S16 => (c.sample_rate, c.channels, c.frame_samples),
            m => panic!("not an AudioConfig: {m:?}"),
        }
    }
    /// (seq, capture time, samples per channel)
    fn frame(m: &HostMsg, channels: usize) -> (u32, u64, usize) {
        match m {
            HostMsg::AudioFrame { seq, capture_time_us, data } => (*seq, *capture_time_us, data.len() / 2 / channels),
            m => panic!("not an AudioFrame: {m:?}"),
        }
    }

    #[test]
    fn cuts_into_frames_of_at_most_10_ms() {
        let (mut a, _s, mut p) = Peer::new();
        a.push(1_000_000, 48000, 2, &vec![0.0; 1024 * 2]);
        let m = p.take(4);
        assert_eq!(config(&m[0]), (48000, 2, 480));
        assert_eq!((frame(&m[1], 2), frame(&m[2], 2), frame(&m[3], 2)), ((0, 1_000_000, 342), (1, 1_007_125, 341), (2, 1_014_229, 341)));
        a.push(5, 48000, 2, &[]);
        a.push(2_000_000, 48000, 2, &[1.0, -1.0, 2.0, f32::NAN]);
        match &p.take(1)[0] {
            HostMsg::AudioFrame { seq: 3, data, .. } => assert_eq!(*data, [0xff, 0x7f, 0x01, 0x80, 0xff, 0x7f, 0, 0]),
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn a_new_format_or_unmuting_starts_a_new_stream() {
        let (mut a, s, mut p) = Peer::new();
        a.push(0, 48000, 2, &[0.0; 4]);
        a.push(0, 44100, 1, &[0.0; 4]);
        let m = p.take(4);
        assert_eq!((config(&m[0]), config(&m[2])), ((48000, 2, 480), (44100, 1, 441)));
        s.set(false);
        a.push(0, 44100, 1, &[0.0; 4]);
        s.set(true);
        a.push(9, 44100, 1, &[0.0; 4]);
        let m = p.take(2);
        assert_eq!(config(&m[0]), (44100, 1, 441));
        assert_eq!(frame(&m[1], 1), (2, 9, 4), "what was muted has no number");
    }

    #[test]
    fn the_format_can_come_before_any_sound() {
        let (mut a, s, mut p) = Peer::new();
        s.set(false);
        a.announce(48000, 2);
        assert_eq!(config(&p.take(1)[0]), (48000, 2, 480), "also while muted");
        a.push(0, 48000, 2, &[0.0; 4]);
        s.set(true);
        a.push(5, 48000, 2, &[0.0; 4]);
        let m = p.take(2);
        assert_eq!((config(&m[0]), frame(&m[1], 2)), ((48000, 2, 480), (0, 5, 2)));
    }

    #[test]
    fn a_stuck_connection_loses_sound_and_never_blocks() {
        let (mut a, _s, mut p) = Peer::new();
        let wire = p.wire.clone();
        let stuck = wire.0.lock().unwrap();
        for i in 0..100 {
            a.push(i, 48000, 1, &[0.0; 480]);
        }
        drop(stuck);
        // The config and what fit in the queue. One message may have been taken out of it, at any
        // time on a busy machine: then one later frame got in.
        let m = p.take(BACKLOG);
        assert_eq!((config(&m[0]).0, frame(&m[1], 1).0), (48000, 0));
        std::thread::sleep(Duration::from_millis(50));
        a.push(100, 48000, 1, &[0.0; 480]);
        let mut last = p.take(1);
        while frame(&last[0], 1).0 != 100 {
            assert!(frame(&last[0], 1).0 < 100);
            last = p.take(1);
        }
    }

    #[test]
    fn option_from_host_json() {
        let on = |s: &str| enabled_in(&HostConfig::parse(s).unwrap());
        assert!(on("{}") && on(r#"{"audio": {}}"#) && on(r#"{"audio": {"enabled": true}}"#));
        assert!(!on(r#"{"audio": {"enabled": false}}"#));
    }
}

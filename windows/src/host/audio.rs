//! The host's side of sound (docs/PROTOCOL.md §3.2) without anything platform-specific: cuts what the
//! platform captured into pieces of at most 10 ms and drops them when the connection can't keep up. A thread
//! of its own numbers and encodes the rest and sends it. Sound never waits for video.

use super::log;
use crate::audio::codec::{encode_s16le, OpusOut, Packet, OPUS_FRAME, OPUS_RATE};
use crate::net::Sender;
use crate::protocol::{AudioConfig, HostMsg, AUDIO_CODEC_OFF, AUDIO_CODEC_OPUS, AUDIO_CODEC_PCM_S16};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Pieces waiting for the connection before more are dropped: a quarter of a second.
const BACKLOG: usize = 25;
/// Opus for stereo, and the least after sound had to be dropped.
const BITS_PER_SECOND: (i32, i32) = (128_000, 32_000);
/// No more sound was dropped for this long: try twice as many bits again.
const MORE_BITS_AFTER: Duration = Duration::from_secs(60);
/// Drops closer together count as one.
const FEWER_BITS_EVERY: Duration = Duration::from_secs(5);
/// Nothing new to encode for so long: what the encoder holds goes out.
const FLUSH_AFTER: Duration = Duration::from_millis(40);

/// host.json `"audio": {"enabled": true}`, as on the Mac.
pub fn enabled_in(c: &super::trust::HostConfig) -> bool {
    c.extra.get("audio").and_then(|v| v.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(true)
}

/// Tells the viewer that this session has no sound.
pub fn send_off(tx: &Sender) {
    let off = AudioConfig { codec: AUDIO_CODEC_OFF, sample_rate: 0, channels: 0, frame_samples: 0 };
    let _ = tx.send_plaintext(&HostMsg::AudioConfig(off).encode());
}

/// The viewer's AudioEnable and AudioCodec.
#[derive(Debug)]
pub struct AudioSwitch {
    on: AtomicBool,
    /// Counts how often it was turned on again.
    restarts: AtomicU32,
    codec: AtomicU8,
}

impl Default for AudioSwitch {
    fn default() -> AudioSwitch {
        AudioSwitch { on: AtomicBool::new(true), restarts: AtomicU32::new(0), codec: AtomicU8::new(AUDIO_CODEC_PCM_S16) }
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

    /// False = a codec this host doesn't know: nothing changes.
    pub fn set_codec(&self, codec: u8) -> bool {
        let known = matches!(codec, AUDIO_CODEC_PCM_S16 | AUDIO_CODEC_OPUS);
        if known {
            self.codec.store(codec, Ordering::SeqCst);
        }
        known
    }
}

/// Sound toward the viewer, in the order it is pushed.
pub struct AudioOut {
    q: mpsc::SyncSender<Job>,
    switch: Arc<AudioSwitch>,
    /// Pieces so far, with the dropped ones.
    pieces: u32,
    dropping: bool,
}

enum Job {
    /// Tell the viewer the format (sample rate, channels).
    Announce(u32, u8),
    Piece(Piece),
}

/// At most 10 ms of sound.
struct Piece {
    number: u32,
    /// `AudioSwitch::restarts` when it was captured.
    restarts: u32,
    capture_us: u64,
    sample_rate: u32,
    channels: u8,
    samples: Vec<f32>,
}

impl AudioOut {
    pub fn new(tx: Sender, switch: Arc<AudioSwitch>) -> AudioOut {
        let (q, rx) = mpsc::sync_channel(BACKLOG);
        let stream = Stream::new(tx, switch.clone());
        // Ends when `AudioOut` is gone or the connection is closed.
        std::thread::spawn(move || stream.run(&rx));
        AudioOut { q, switch, pieces: 0, dropping: false }
    }

    /// Sound as it was captured: interleaved samples (±1.0), the first one captured at `capture_us`.
    /// The format may change from call to call, and silence may simply be missing. Never blocks.
    pub fn push(&mut self, capture_us: u64, sample_rate: u32, channels: u8, samples: &[f32]) {
        if !self.switch.on.load(Ordering::SeqCst) || sample_rate < 100 || channels == 0 {
            return;
        }
        let restarts = self.switch.restarts.load(Ordering::SeqCst);
        for (us, samples) in pieces(capture_us, sample_rate, channels, samples) {
            let number = self.pieces;
            self.pieces = number.wrapping_add(1);
            match self.q.try_send(Job::Piece(Piece { number, restarts, capture_us: us, sample_rate, channels, samples: samples.to_vec() })) {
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
        let _ = self.q.try_send(Job::Announce(sample_rate, channels));
    }
}

/// Near-equal pieces of at most 10 ms, with their capture times.
fn pieces(capture_us: u64, sample_rate: u32, channels: u8, samples: &[f32]) -> impl Iterator<Item = (u64, &[f32])> {
    let ch = channels as usize;
    let n = samples.len() / ch;
    let parts = n.div_ceil((sample_rate / 100) as usize);
    let mut at = 0;
    (0..parts).map(move |i| {
        let len = n / parts + usize::from(i < n % parts);
        let piece = (capture_us + at as u64 * 1_000_000 / sample_rate as u64, &samples[at * ch..(at + len) * ch]);
        at += len;
        piece
    })
}

/// The connection is closed.
struct Closed;

/// What goes to the viewer: one AudioConfig after the other, and frames numbered throughout.
struct Stream {
    tx: Sender,
    switch: Arc<AudioSwitch>,
    /// What the viewer was told: codec, sample rate, channels.
    told: Option<(u8, u32, u8)>,
    restarts: u32,
    /// The number of the next piece, and of the next AudioFrame.
    next: u32,
    seq: u32,
    opus: Option<OpusOut>,
    packets: Vec<Packet>,
    /// The end of what was sent as PCM (20 ms), and the capture time just past it.
    sent: Vec<f32>,
    sent_end_us: u64,
    bits_per_second: i32,
    /// When that changed, and when sound was dropped, last.
    bits_at: Option<Instant>,
    dropped_at: Option<Instant>,
}

impl Stream {
    fn new(tx: Sender, switch: Arc<AudioSwitch>) -> Stream {
        Stream {
            tx,
            switch,
            told: None,
            restarts: 0,
            next: 0,
            seq: 0,
            opus: None,
            packets: Vec::new(),
            sent: Vec::new(),
            sent_end_us: 0,
            bits_per_second: BITS_PER_SECOND.0,
            bits_at: None,
            dropped_at: None,
        }
    }

    fn run(mut self, jobs: &mpsc::Receiver<Job>) {
        loop {
            let job = if self.opus.as_ref().is_some_and(|o| !o.is_flushed()) { jobs.recv_timeout(FLUSH_AFTER) } else { jobs.recv().map_err(|_| RecvTimeoutError::Disconnected) };
            let sent = match job {
                Ok(Job::Announce(rate, channels)) => self.announce(rate, channels),
                Ok(Job::Piece(p)) => self.piece(p),
                Err(RecvTimeoutError::Timeout) => self.flush(),
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if sent.is_err() {
                break;
            }
        }
    }

    fn send(&self, m: &HostMsg) -> Result<(), Closed> {
        if self.tx.send_plaintext(&m.encode()).is_err() && self.tx.is_closed() { Err(Closed) } else { Ok(()) }
    }

    fn frame(&mut self, capture_time_us: u64, data: Vec<u8>) -> Result<(), Closed> {
        let seq = self.seq;
        self.seq = seq.wrapping_add(1);
        self.send(&HostMsg::AudioFrame { seq, capture_time_us, data })
    }

    fn send_packets(&mut self) -> Result<(), Closed> {
        for (us, data) in std::mem::take(&mut self.packets) {
            self.frame(us, data)?;
        }
        Ok(())
    }

    /// Nothing more comes for now.
    fn flush(&mut self) -> Result<(), Closed> {
        if let Some(o) = &mut self.opus {
            o.flush(&mut self.packets);
        }
        if !self.switch.on.load(Ordering::SeqCst) {
            self.packets.clear();
        }
        self.send_packets()
    }

    /// The codec to send this format in now.
    fn codec(&self, sample_rate: u32, channels: u8) -> u8 {
        let opus = self.switch.codec.load(Ordering::SeqCst) == AUDIO_CODEC_OPUS && sample_rate == OPUS_RATE && channels <= 2;
        if opus { AUDIO_CODEC_OPUS } else { AUDIO_CODEC_PCM_S16 }
    }

    fn piece(&mut self, p: Piece) -> Result<(), Closed> {
        if p.restarts != self.restarts {
            self.restarts = p.restarts;
            (self.told, self.opus) = (None, None);
            self.sent.clear();
        }
        let dropped = p.number.wrapping_sub(self.next);
        self.next = p.number.wrapping_add(1);
        if dropped > 0 {
            self.flush()?;
            self.sent.clear();
            self.seq = self.seq.wrapping_add(dropped);
        }
        self.adapt(dropped > 0);
        let codec = self.codec(p.sample_rate, p.channels);
        if self.told != Some((codec, p.sample_rate, p.channels)) {
            self.change(codec, &p)?;
        }
        match &mut self.opus {
            Some(o) => {
                o.push(p.capture_us, &p.samples, &mut self.packets);
                self.send_packets()
            }
            None => {
                self.sent.extend(&p.samples);
                let more = self.sent.len().saturating_sub(p.sample_rate as usize / 50 * p.channels as usize);
                self.sent.drain(..more);
                self.sent_end_us = p.capture_us + (p.samples.len() / p.channels as usize) as u64 * 1_000_000 / p.sample_rate as u64;
                self.frame(p.capture_us, encode_s16le(&p.samples))
            }
        }
    }

    /// Goes on in another codec or format, without a hole if only the codec changes.
    fn change(&mut self, codec: u8, p: &Piece) -> Result<(), Closed> {
        let (rate, channels) = (p.sample_rate, p.channels);
        let same_sound = self.told.is_some_and(|t| (t.1, t.2) == (rate, channels));
        let rest = self.opus.take().filter(|_| same_sound).and_then(OpusOut::rest);
        if codec == AUDIO_CODEC_OPUS {
            self.opus = OpusOut::new(channels as usize, self.bits_per_second * channels as i32 / 2, false);
        }
        // (Opus can't refuse this format; if it did, PCM would do.)
        self.tell(if self.opus.is_some() { AUDIO_CODEC_OPUS } else { AUDIO_CODEC_PCM_S16 }, rate, channels)?;
        if let Some((us, rest)) = rest {
            for (us, s) in pieces(us, rate, channels, &rest) {
                self.frame(us, encode_s16le(s))?;
            }
        }
        if let Some(o) = self.opus.as_mut().filter(|_| same_sound && p.capture_us.abs_diff(self.sent_end_us) < 5_000) {
            // What the viewer has already, so that the encoder doesn't begin with a jump.
            let us = (self.sent.len() / channels as usize) as u64 * 1_000_000 / rate as u64;
            o.push(p.capture_us.saturating_sub(us), &self.sent, &mut self.packets);
        }
        self.sent.clear();
        Ok(())
    }

    /// Fewer bits when sound had to be dropped, more again when that was a while ago.
    fn adapt(&mut self, dropped: bool) {
        let (most, least) = BITS_PER_SECOND;
        let now = Instant::now();
        let ago = |t: Option<Instant>| t.map_or(Duration::MAX, |t| now - t);
        if dropped {
            self.dropped_at = Some(now);
        }
        let bits = if dropped && self.opus.is_some() && ago(self.bits_at) >= FEWER_BITS_EVERY {
            (self.bits_per_second / 2).max(least)
        } else if self.bits_per_second < most && ago(self.dropped_at).min(ago(self.bits_at)) >= MORE_BITS_AFTER {
            self.bits_per_second * 2
        } else {
            return;
        };
        self.bits_at = Some(now);
        if bits != self.bits_per_second {
            self.bits_per_second = bits;
            if let (Some(o), Some((_, _, channels))) = (&mut self.opus, self.told) {
                o.set_bits_per_second(bits * channels as i32 / 2);
            }
            log(&format!("audio: Opus at {} kbit/s", bits / 1000));
        }
    }

    /// The format before there is any sound.
    fn announce(&mut self, sample_rate: u32, channels: u8) -> Result<(), Closed> {
        if self.told.is_some_and(|t| (t.1, t.2) == (sample_rate, channels)) {
            return Ok(());
        }
        self.opus = None;
        self.tell(AUDIO_CODEC_PCM_S16, sample_rate, channels)
    }

    /// AudioConfig, if the viewer doesn't know this yet.
    fn tell(&mut self, codec: u8, sample_rate: u32, channels: u8) -> Result<(), Closed> {
        if self.told != Some((codec, sample_rate, channels)) {
            let frame_samples = if codec == AUDIO_CODEC_OPUS { OPUS_FRAME as u32 } else { sample_rate / 100 } as u16;
            self.send(&HostMsg::AudioConfig(AudioConfig { codec, sample_rate, channels, frame_samples }))?;
            log(&format!("audio: {sample_rate} Hz, {channels} channels, {}", if codec == AUDIO_CODEC_OPUS { "Opus" } else { "PCM" }));
            self.told = Some((codec, sample_rate, channels));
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
            let (tx, p) = Peer::of();
            let switch = Arc::new(AudioSwitch::default());
            (AudioOut::new(tx, switch.clone()), switch, p)
        }

        fn of() -> (Sender, Peer) {
            let key = crate::identity::Identity::generate().public();
            let wire = Wire::default();
            let tx = Sender::with_writer(Box::new(wire.clone()), None, Sealer::new(&key));
            (tx, Peer { wire, opener: Opener::new(&key), got: vec![] })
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

    /// The viewer asks for Opus and later for PCM again: every sample arrives, at its time.
    #[test]
    fn follows_the_viewers_choice_of_codec() {
        use crate::audio::codec::Decoder;
        // Without the thread: on a busy computer it would drop some.
        let (tx, mut p) = Peer::of();
        let s = Arc::new(AudioSwitch::default());
        let mut a = Stream::new(tx, s.clone());
        let tone = |i: usize| (i as f32 * 0.03).sin() * 0.5;
        assert!(!s.set_codec(0) && !s.set_codec(7));
        for i in 0..60 {
            if i == 20 || i == 40 {
                assert!(s.set_codec(if i == 20 { AUDIO_CODEC_OPUS } else { AUDIO_CODEC_PCM_S16 }));
            }
            let samples = (i * 480..(i + 1) * 480).flat_map(|n| [tone(n); 2]).collect();
            assert!(a.piece(Piece { number: i as u32, restarts: 0, capture_us: 1_000_000 + i as u64 * 10_000, sample_rate: 48_000, channels: 2, samples }).is_ok());
        }
        let (mut d, mut codecs, mut played, mut next) = (None, vec![], vec![f32::NAN; 60 * 480], 0);
        while played[60 * 480 - 1].is_nan() {
            match p.take(1).remove(0) {
                HostMsg::AudioConfig(c) => {
                    codecs.push((c.codec, c.frame_samples));
                    d = Decoder::new(&c);
                }
                HostMsg::AudioFrame { seq, capture_time_us, data } => {
                    assert_eq!(seq, next);
                    next += 1;
                    let at = ((capture_time_us - 1_000_000) as f64 * 0.048).round() as usize;
                    for (i, s) in d.as_mut().unwrap().decode(&data).unwrap().iter().step_by(2).enumerate() {
                        if played[at + i].is_nan() {
                            played[at + i] = *s;
                        }
                    }
                }
                m => panic!("{m:?}"),
            }
        }
        assert_eq!(codecs, [(1, 480), (2, 960), (1, 480)]);
        let worst = played.iter().enumerate().map(|(i, s)| (s - tone(i)).abs()).fold(0.0, f32::max);
        assert!(worst < 0.02, "{worst}");
    }

    #[test]
    fn opus_ends_when_the_sound_does_and_skips_what_is_muted() {
        let (mut a, s, mut p) = Peer::new();
        s.set_codec(AUDIO_CODEC_OPUS);
        a.announce(48_000, 2);
        a.push(0, 48_000, 2, &[0.1; 960]);
        let m = p.take(3);
        assert_eq!(config(&m[0]), (48_000, 2, 480), "it starts with PCM");
        assert!(matches!(&m[1], HostMsg::AudioConfig(c) if c.codec == AUDIO_CODEC_OPUS));
        assert!(matches!(&m[2], HostMsg::AudioFrame { seq: 0, data, .. } if data.len() == 320), "10 ms are half a packet: it goes out all the same");
        a.push(100_000, 48_000, 2, &[0.1; 960]);
        s.set(false);
        std::thread::sleep(Duration::from_millis(100));
        s.set(true);
        a.push(900_000, 48_000, 2, &[0.1; 960]);
        assert!(matches!(&p.take(1)[0], HostMsg::AudioConfig(c) if c.codec == AUDIO_CODEC_OPUS));
        assert!(matches!(&p.take(1)[0], HostMsg::AudioFrame { capture_time_us: 800_000.., .. }));
        // A mono voice at another rate than Opus knows stays PCM.
        a.push(1_000_000, 44_100, 1, &[0.1; 441]);
        assert_eq!(config(&p.take(1)[0]), (44_100, 1, 441));
    }

    #[test]
    fn fewer_bits_after_drops() {
        let (a, s, mut p) = Peer::new();
        drop(a);
        let key = crate::identity::Identity::generate().public();
        p.opener = Opener::new(&key);
        let mut st = Stream::new(Sender::with_writer(Box::new(p.wire.clone()), None, Sealer::new(&key)), s.clone());
        s.set_codec(AUDIO_CODEC_OPUS);
        let mut piece = |number| {
            let p = Piece { number, restarts: 0, capture_us: number as u64 * 10_000, sample_rate: 48_000, channels: 2, samples: vec![0.1; 960] };
            assert!(st.piece(p).is_ok());
            if number == 20 {
                st.bits_at = Instant::now().checked_sub(FEWER_BITS_EVERY);
            } else if number == 30 {
                (st.bits_at, st.dropped_at) = (Instant::now().checked_sub(MORE_BITS_AFTER), Instant::now().checked_sub(MORE_BITS_AFTER));
            }
            st.bits_per_second
        };
        let bits: Vec<i32> = [0, 1, 10, 15, 20, 25, 26, 30, 31, 32].into_iter().map(&mut piece).collect();
        assert_eq!(bits, [128_000, 128_000, 64_000, 64_000, 64_000, 32_000, 32_000, 32_000, 64_000, 64_000]);
        let frames: Vec<u32> = p.take(6).iter().filter_map(|m| if let HostMsg::AudioFrame { seq, .. } = m { Some(*seq) } else { None }).collect();
        assert!(frames.windows(2).any(|w| w[1] - w[0] > 1), "the viewer sees that some are missing: {frames:?}");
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

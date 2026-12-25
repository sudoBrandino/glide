//! A viewer's sound between the network and the output device: decodes what arrives and keeps it until it
//! plays. `win/audio.rs` and `linux/viewer/sound.rs` add the device.

use super::choice::CodecChoice;
use super::codec::Decoder;
use super::{JitterBuffer, JitterParams};
use crate::protocol::{AudioConfig, AUDIO_CODEC_OFF, AUDIO_CODEC_OPUS, AUDIO_CODEC_PCM_S16};
use std::sync::{Mutex, MutexGuard};

/// Samples per second and channels.
pub type Format = (u32, u16);

/// Locks are taken in this order: `input`, `jb`. A device only ever waits for `jb`, which nobody holds for long.
pub struct Player {
    input: Mutex<Input>,
    jb: Mutex<JitterBuffer>,
}

/// An AudioConfig for the log.
pub fn describe(c: &AudioConfig) -> String {
    match super::codec::name(c) {
        Some(codec) => format!("{} Hz, {} channels, {codec}", c.sample_rate, c.channels),
        None if c.codec == AUDIO_CODEC_OFF => "none".into(),
        None => format!("can't play {c:?}"),
    }
}

struct Input {
    /// From an AudioConfig until the next mute or the end of the connection. After unmuting, frames that were
    /// still on their way belong to no stream: dropped until the host's new AudioConfig.
    decoder: Option<Decoder>,
    muted: bool,
    choice: CodecChoice,
}

impl Player {
    pub fn new(p: JitterParams, muted: bool) -> Player {
        Player { input: Mutex::new(Input { decoder: None, muted, choice: CodecChoice::default() }), jb: Mutex::new(JitterBuffer::new(48_000, 2, p)) }
    }

    /// What the device plays from.
    pub fn buffer(&self) -> MutexGuard<'_, JitterBuffer> {
        self.jb.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn input(&self) -> MutexGuard<'_, Input> {
        self.input.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new connection.
    pub fn connected(&self) {
        // GLIDE_AUDIO_CODEC (pcm, opus): for tests; otherwise the connection decides.
        let only = match std::env::var("GLIDE_AUDIO_CODEC").as_deref() {
            Ok("pcm") => Some(AUDIO_CODEC_PCM_S16),
            Ok("opus") => Some(AUDIO_CODEC_OPUS),
            _ => None,
        };
        let lost = self.buffer().stats.lost_packets;
        self.input().choice = CodecChoice::new(only, lost);
    }

    /// The host's AudioConfig. Returns what the device has to play now; None = nothing.
    pub fn on_config(&self, c: &AudioConfig) -> Option<Format> {
        let mut input = self.input();
        let playing = input.decoder.is_some();
        input.decoder = Decoder::new(c).filter(|_| !input.muted);
        let d = input.decoder.as_ref()?;
        let mut jb = self.buffer();
        if playing {
            // Another codec: what is here still plays.
            jb.new_stream(d.rate(), d.channels());
        } else {
            jb.reset(d.rate(), d.channels());
        }
        Some((d.rate(), d.channels() as u16))
    }

    pub fn on_frame(&self, seq: u32, capture_time_us: u64, data: &[u8], now_us: u64) {
        let mut input = self.input();
        let Some(d) = &mut input.decoder else { return };
        match d.decode(data) {
            Some(samples) => {
                self.buffer().push_samples(seq, capture_time_us, samples, now_us);
            }
            None => self.buffer().stats.malformed += 1,
        }
    }

    /// Frames are welcome: there is a stream and it isn't muted.
    pub fn streaming(&self) -> bool {
        self.input().decoder.is_some()
    }

    pub fn muted(&self) -> bool {
        self.input().muted
    }

    /// The caller tells the host too, which then stops or starts sending.
    pub fn set_muted(&self, muted: bool) {
        let mut input = self.input();
        (input.muted, input.decoder) = (muted, None);
        self.empty();
    }

    /// The connection ended.
    pub fn disconnected(&self) {
        self.input().decoder = None;
    }

    fn empty(&self) {
        let mut jb = self.buffer();
        let (rate, channels) = (jb.rate(), jb.channels());
        jb.reset(rate, channels);
    }

    /// After each Pong, to a host that has Opus: the codec to ask for, if that changes.
    pub fn codec(&self, now_us: u64, rtt_ms: f64) -> Option<u8> {
        let mut input = self.input();
        let (lost, queue_ms) = {
            let jb = self.buffer();
            (jb.stats.lost_packets, jb.queue_ms(now_us))
        };
        input.choice.measured(now_us, rtt_ms, lost, queue_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::codec::{encode_s16le, OpusOut};

    const PCM: AudioConfig = AudioConfig { codec: AUDIO_CODEC_PCM_S16, sample_rate: 48_000, channels: 2, frame_samples: 480 };
    const OPUS: AudioConfig = AudioConfig { codec: AUDIO_CODEC_OPUS, frame_samples: 960, ..PCM };

    fn level(p: &Player) -> f64 {
        p.buffer().level_ms()
    }

    #[test]
    fn plays_only_what_belongs_to_a_stream() {
        let p = Player::new(JitterParams::default(), false);
        let sound = encode_s16le(&[0.5; 960]);
        p.on_frame(0, 0, &sound, 0);
        assert_eq!((level(&p), p.streaming()), (0.0, false), "no AudioConfig yet");
        assert_eq!(p.on_config(&PCM), Some((48_000, 2)));
        for i in 0..5 {
            p.on_frame(i, i as u64 * 10_000, &sound, i as u64 * 10_000);
        }
        assert_eq!(level(&p), 50.0);
        p.on_frame(5, 50_000, &sound[1..], 50_000);
        assert_eq!((level(&p), p.buffer().stats.malformed), (50.0, 1));
        p.set_muted(true);
        assert_eq!((level(&p), p.on_config(&PCM), p.streaming()), (0.0, None, false));
        p.set_muted(false);
        p.on_frame(6, 60_000, &sound, 60_000);
        assert_eq!(level(&p), 0.0, "it was on its way when the sound was muted");
        assert_eq!(p.on_config(&AudioConfig { codec: AUDIO_CODEC_OFF, ..PCM }), None);
        assert_eq!(p.on_config(&AudioConfig { codec: 9, ..PCM }), None);
        p.on_config(&PCM);
        p.disconnected();
        assert!(!p.streaming());
    }

    #[test]
    fn another_codec_joins_what_is_there() {
        let p = Player::new(JitterParams::default(), false);
        p.on_config(&PCM);
        for i in 0..5 {
            p.on_frame(i, 100_000 + i as u64 * 10_000, &encode_s16le(&[0.5; 960]), 0);
        }
        assert_eq!(p.on_config(&OPUS), Some((48_000, 2)));
        let (mut o, mut packets) = (OpusOut::new(2, 128_000, false).unwrap(), vec![]);
        o.push(130_000, &[0.5; 960 * 4], &mut packets);
        for (i, (us, data)) in packets.iter().enumerate() {
            p.on_frame(5 + i as u32, *us, data, 0);
        }
        // From 100 ms to 170 ms, less what the encoder still holds.
        assert!((level(&p) - 63.5).abs() < 0.1, "{}", level(&p));
        assert_eq!(p.buffer().stats.lost_packets, 0);
    }

    #[test]
    fn a_slow_reply_from_far_away_asks_for_opus() {
        let p = Player::new(JitterParams::default(), false);
        p.connected();
        assert_eq!(p.codec(0, 5.0), None);
        for i in 1..=8 {
            assert_eq!(p.codec(i * 1_000_000, 90.0), (i == 8).then_some(AUDIO_CODEC_OPUS));
        }
        p.connected();
        assert_eq!(p.codec(9_000_000, 5.0), None, "every connection begins with PCM");
    }
}

//! What AudioFrames carry (docs/PROTOCOL.md §3.2): PCM, or Opus on a slow or distant connection. Opus is
//! `opus-pure`, a port of libopus to Rust, so that nothing has to be compiled with a C compiler; only this
//! file knows it. macOS has an Opus codec of its own.

use super::{decode_s16le, MAX_FRAME_MS};
use crate::protocol::{AudioConfig, AUDIO_CODEC_OPUS, AUDIO_CODEC_PCM_S16};
use opus_pure::{Application, OpusDecoder, OpusEncoder, RateControl};

pub const OPUS_RATE: u32 = 48_000;
/// Samples per channel in a packet: 20 ms. Half as much would cost half as much again on the wire.
pub const OPUS_FRAME: usize = 960;
/// An Opus packet is never longer (RFC 6716 §3.4 for one frame, and a margin).
const OPUS_MAX_BYTES: usize = 1500;

/// What this format is called, or None if it can't be played.
pub fn name(c: &AudioConfig) -> Option<&'static str> {
    match c.codec {
        AUDIO_CODEC_PCM_S16 if (1..=8).contains(&c.channels) && (8_000..=192_000).contains(&c.sample_rate) => Some("PCM"),
        AUDIO_CODEC_OPUS if (1..=2).contains(&c.channels) && c.sample_rate == OPUS_RATE => Some("Opus"),
        _ => None,
    }
}

/// Turns the AudioFrames of one AudioConfig into samples.
pub struct Decoder {
    rate: u32,
    channels: usize,
    opus: Option<OpusDecoder>,
    samples: Vec<f32>,
    /// What went wrong inside the decoder so far.
    panics: u32,
    #[cfg(test)]
    panic_next: bool,
}

/// So often it may go wrong before nothing more of this stream is decoded: each time is a report in the log.
const PANICS: u32 = 3;

/// Whether a packet holds `OPUS_FRAME` samples, as all of ours do: RFC 6716 §3.1 and §3.2.
fn is_20_ms(packet: &[u8]) -> bool {
    let Some(&first) = packet.first() else { return false };
    // In units of 2.5 ms.
    let frame = match first >> 3 {
        c @ 0..=11 => [4, 8, 16, 24][c as usize % 4],
        c @ 12..=15 => [4, 8][c as usize % 2],
        c => [1, 2, 4, 8][c as usize % 4],
    };
    let frames = match first & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).map_or(0, |b| b & 0x3F),
    };
    frame * frames as u32 == 8
}

impl Decoder {
    /// None if this can't be played.
    pub fn new(c: &AudioConfig) -> Option<Decoder> {
        name(c)?;
        let channels = c.channels as usize;
        let opus = if c.codec == AUDIO_CODEC_OPUS { Some(OpusDecoder::new(OPUS_RATE as i32, channels).ok()?) } else { None };
        Some(Decoder {
            rate: c.sample_rate,
            channels,
            opus,
            samples: Vec::new(),
            panics: 0,
            #[cfg(test)]
            panic_next: false,
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }
    pub fn channels(&self) -> usize {
        self.channels
    }
    #[cfg(test)]
    pub fn panics(&self) -> u32 {
        self.panics
    }

    /// Interleaved samples, or None if the payload is broken or longer than `MAX_FRAME_MS`.
    pub fn decode(&mut self, data: &[u8]) -> Option<&[f32]> {
        let Some(opus) = &mut self.opus else {
            let frame = self.channels * size_of::<i16>();
            let most = (MAX_FRAME_MS * self.rate as f64 / 1000.0).ceil() as usize;
            if !data.len().is_multiple_of(frame) || data.len() / frame > most {
                return None;
            }
            decode_s16le(data, &mut self.samples);
            return Some(&self.samples);
        };
        if data.len() > OPUS_MAX_BYTES || !is_20_ms(data) || self.panics >= PANICS {
            return None;
        }
        self.samples.resize(OPUS_FRAME * self.channels, 0.0);
        // The packet comes from the network. If the decoder has a mistake that ends in a panic, that costs this
        // packet, not the session that receives it.
        let samples = &mut self.samples;
        #[cfg(test)]
        let panic_now = std::mem::take(&mut self.panic_next);
        let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            assert!(!panic_now, "a test's panic");
            opus.decode(data, OPUS_FRAME, samples)
        }));
        let Ok(decoded) = decoded else {
            // It may be in any state now.
            self.panics += 1;
            *opus = OpusDecoder::new(OPUS_RATE as i32, self.channels).ok()?;
            return None;
        };
        let n = decoded.ok()?.min(OPUS_FRAME);
        self.samples.truncate(n * self.channels);
        // A broken packet can decode to anything.
        self.samples.iter_mut().for_each(|s| *s = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 });
        Some(&self.samples)
    }
}

/// Interleaved ±1.0 samples to s16le.
pub fn encode_s16le(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()).collect()
}

/// One packet: when its first sample was recorded, and the bytes.
pub type Packet = (u64, Vec<u8>);

/// `OpusOut::rest` begins so much (5 ms) before the end of what has come out, for the viewer to go over (§3.2).
const REPEATS: usize = 240;

/// Collects sound into Opus packets.
pub struct OpusOut {
    enc: OpusEncoder,
    channels: usize,
    /// Interleaved: what has been encoded but still comes out with the next packet (the encoder looks ahead),
    /// then what waits for a packet to be full.
    kept: Vec<f32>,
    /// The end of what has come out, `REPEATS` frames.
    before: Vec<f32>,
    /// How many frames of `kept` have been encoded.
    done: usize,
    /// Recording time just past `kept`.
    end_us: u64,
    /// Everything has come out: `kept` is silence.
    flushed: bool,
}

impl OpusOut {
    /// For sound of any kind, or for a `voice`.
    pub fn new(channels: usize, bits_per_second: i32, voice: bool) -> Option<OpusOut> {
        let kind = if voice { Application::Voip } else { Application::Audio };
        let mut enc = OpusEncoder::new(OPUS_RATE as i32, channels, kind).ok()?;
        enc.bitrate_bps = bits_per_second;
        // So that the sizes on the wire tell nothing about what is said (§3.2).
        enc.rate_control = RateControl::Cbr;
        enc.complexity = 5;
        // As if silence had come before: it is what the first packet begins with.
        let done = enc.lookahead();
        Some(OpusOut { enc, channels, kept: vec![0.0; done * channels], before: Vec::new(), done, end_us: 0, flushed: true })
    }

    pub fn set_bits_per_second(&mut self, bps: i32) {
        self.enc.bitrate_bps = bps;
    }

    fn us(frames: usize) -> u64 {
        frames as u64 * 1_000_000 / OPUS_RATE as u64
    }

    fn waiting(&self) -> usize {
        self.kept.len() / self.channels - self.done
    }

    /// Adds interleaved samples, the first one recorded at `us`, and hands over the packets that are full.
    pub fn push(&mut self, us: u64, samples: &[f32], out: &mut Vec<Packet>) {
        if us.abs_diff(self.end_us) > 20_000 {
            // Nothing played in between. What came before it mustn't wait for more.
            self.flush(out);
        }
        self.flushed = false;
        self.kept.extend(samples.iter().map(|s| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 }));
        self.end_us = us.saturating_add(Self::us(samples.len() / self.channels));
        self.encode(out);
    }

    /// Nothing more comes for now: the rest, filled up with silence.
    pub fn flush(&mut self, out: &mut Vec<Packet>) {
        if std::mem::replace(&mut self.flushed, true) {
            return;
        }
        let waiting = self.waiting();
        // Until the last sample has come out of the encoder too.
        let filled = (waiting + self.enc.lookahead()).next_multiple_of(OPUS_FRAME);
        self.kept.resize((self.done + filled) * self.channels, 0.0);
        self.end_us = self.end_us.saturating_add(Self::us(filled - waiting));
        self.encode(out);
    }

    fn encode(&mut self, out: &mut Vec<Packet>) {
        let ch = self.channels;
        while self.waiting() >= OPUS_FRAME {
            let starts = self.end_us.saturating_sub(Self::us(self.waiting() + self.enc.lookahead()));
            let mut packet = vec![0; OPUS_MAX_BYTES];
            let input = &self.kept[self.done * ch..(self.done + OPUS_FRAME) * ch];
            match self.enc.encode(input, OPUS_FRAME, &mut packet) {
                Ok(n) => {
                    packet.truncate(n);
                    out.push((starts, packet));
                }
                Err(e) => debug_assert!(false, "Opus: {e:?}"),
            }
            let drop = self.done + OPUS_FRAME - self.enc.lookahead();
            self.before.extend(self.kept.drain(..drop * ch));
            self.before.drain(..self.before.len().saturating_sub(REPEATS * ch));
            self.done = self.enc.lookahead();
        }
    }

    /// Everything pushed has come out in a packet.
    pub fn is_flushed(&self) -> bool {
        self.flushed
    }

    /// What no packet has brought out yet, with a bit of what came before it, and when it was recorded: another
    /// codec goes on from there.
    pub fn rest(self) -> Option<(u64, Vec<f32>)> {
        let all = [self.before, self.kept].concat();
        let us = Self::us(all.len() / self.channels);
        (!self.flushed).then(|| (self.end_us.saturating_sub(us), all))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(codec: u8, sample_rate: u32, channels: u8) -> AudioConfig {
        AudioConfig { codec, sample_rate, channels, frame_samples: 0 }
    }

    fn tone(from: usize, frames: usize) -> Vec<f32> {
        (from..from + frames).flat_map(|i| [(i as f32 * 0.0576).sin() * 0.5, (i as f32 * 0.0301).sin() * 0.3]).collect()
    }

    #[test]
    fn only_what_can_be_played() {
        for (c, ok) in [
            (config(1, 48_000, 2), true),
            (config(1, 44_100, 8), true),
            (config(1, 48_000, 9), false),
            (config(1, 1_000, 2), false),
            (config(2, 48_000, 1), true),
            (config(2, 48_000, 3), false),
            (config(2, 44_100, 2), false),
            (config(0, 48_000, 2), false),
            (config(9, 48_000, 2), false),
        ] {
            assert_eq!(Decoder::new(&c).is_some(), ok, "{c:?}");
        }
        let mut d = Decoder::new(&config(1, 48_000, 2)).unwrap();
        assert_eq!(d.decode(&[0, 0x40, 0, 0xC0]), Some(&[0.5, -0.5][..]));
        assert!(d.decode(&[0; 3]).is_none() && d.decode(&vec![0; 4801 * 4]).is_none());
        let mut d = Decoder::new(&config(2, 48_000, 2)).unwrap();
        assert!(d.decode(&[]).is_none() && d.decode(&[0xFF; 3]).is_none() && d.decode(&vec![0xFC; 2000]).is_none());
    }

    #[test]
    fn only_packets_of_20_ms() {
        // 20 ms in one piece (SILK, hybrid, CELT), two of 10, four of 5.
        for p in [&[0x08u8, 0][..], &[0x68, 0], &[0xF8, 0], &[0xF1, 0], &[0xEB, 4, 0]] {
            assert!(is_20_ms(p), "{p:02x?}");
        }
        for p in [&[][..], &[0x00, 0], &[0x10, 0], &[0x18, 0], &[0x60, 0], &[0xF0, 0], &[0xF9, 0], &[0xFB], &[0xFB, 0], &[0xFB, 2], &[0xE3, 48]] {
            assert!(!is_20_ms(p), "{p:02x?}");
        }
    }

    #[test]
    fn a_panic_costs_one_packet() {
        let (mut o, mut packets) = (OpusOut::new(2, 128_000, false).unwrap(), vec![]);
        o.push(1_000_000, &tone(0, 48_000), &mut packets);
        let mut d = Decoder::new(&config(2, 48_000, 2)).unwrap();
        for i in 1..PANICS {
            d.panic_next = true;
            assert!(d.decode(&packets[0].1).is_none());
            assert_eq!((d.panics, d.decode(&packets[1].1).unwrap().len()), (i, OPUS_FRAME * 2), "a new decoder goes on");
        }
        d.panic_next = true;
        assert!(d.decode(&packets[0].1).is_none() && d.decode(&packets[1].1).is_none(), "not for ever");
    }

    /// Every sample comes out at the time it says, also across a pause, whatever pieces it came in.
    #[test]
    fn opus_keeps_the_time() {
        let mut o = OpusOut::new(2, 128_000, false).unwrap();
        let mut d = Decoder::new(&config(2, 48_000, 2)).unwrap();
        let mut packets = vec![];
        let sound = tone(0, 48_000);
        for (i, s) in sound.chunks(441 * 2).enumerate() {
            o.push(1_000_000 + i as u64 * 441 * 1_000_000 / 48_000, s, &mut packets);
        }
        // Half a second of nothing.
        o.push(2_500_000, &sound, &mut packets);
        o.flush(&mut packets);
        let n = packets.len();
        o.flush(&mut packets);
        assert_eq!(packets.len(), n, "nothing waits any more");
        let mut played = vec![0f32; 2 * 48_000 * 4];
        for (us, p) in &packets {
            assert_eq!(p.len(), 320, "always as many bytes: 128 kbit/s");
            let at = ((*us as f64 - 900_000.0) * 0.048).round() as usize * 2;
            let s = d.decode(p).unwrap();
            assert_eq!(s.len(), OPUS_FRAME * 2);
            played[at..at + s.len()].copy_from_slice(s);
        }
        for from in [100_000, 1_600_000] {
            let at = from * 48 / 1000 * 2;
            let error = |by: isize| -> f32 { (200..sound.len() - 200).map(|i| (played[(at as isize + i as isize + by * 2) as usize] - sound[i]).powi(2)).sum::<f32>() / sound.len() as f32 };
            assert!(error(0) < 1e-3, "{}", error(0));
            assert!(error(0) < error(-1) && error(0) < error(1), "not a sample off");
        }
    }

    /// docs/opus-vectors.json: packets that libopus made.
    #[test]
    fn plays_what_libopus_made() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../../docs/opus-vectors.json")).unwrap();
        let n = |v: &serde_json::Value| v.as_f64().unwrap();
        for s in v["streams"].as_array().unwrap() {
            let ch = n(&s["channels"]) as usize;
            let mut d = Decoder::new(&config(2, 48_000, ch as u8)).unwrap();
            let sound: Vec<f32> = s["packets"].as_array().unwrap().iter().flat_map(|p| d.decode(&crate::util::unhex(p.as_str().unwrap())).unwrap().to_vec()).collect();
            assert_eq!(sound.len(), 25 * OPUS_FRAME * ch);
            for c in 0..ch {
                let step = n(&s["tones_hz"][c]) / 48_000.0 * std::f64::consts::TAU;
                // The part that is that tone, where it should be and a quarter of it later, and all the rest.
                let at = OPUS_FRAME * 4..OPUS_FRAME * 24;
                let (mut on, mut quarter, mut all) = (0.0, 0.0, 0.0);
                for i in at.clone() {
                    let (x, angle) = (sound[i * ch + c] as f64, step * (i as f64 - n(&s["lookahead"])));
                    (on, quarter, all) = (on + x * angle.sin(), quarter + x * angle.cos(), all + x * x);
                }
                let (on, quarter, all) = (2.0 * on / at.len() as f64, 2.0 * quarter / at.len() as f64, 2.0 * all / at.len() as f64);
                let size = on.hypot(quarter);
                let ms = quarter.atan2(on) / step / 48.0;
                let rest = (all - size * size).max(0.0).sqrt();
                assert!((size - n(&s["amplitude"])).abs() < 0.03 && ms.abs() < 0.3 && rest < 0.03, "{} channel {c}: {size} {ms} ms, rest {rest}", s["name"]);
            }
        }
    }

    /// PCM, Opus and PCM again: what the viewer puts together has no hole and no click.
    #[test]
    fn changing_the_codec_loses_nothing() {
        use crate::audio::{JitterBuffer, JitterParams};
        let mut jb = JitterBuffer::new(48_000, 2, JitterParams::default());
        let (mut opus, mut dec, mut packets) = (None::<OpusOut>, None, vec![]);
        let (mut seq, mut now, mut heard) = (0u32, 0u64, vec![]);
        let mut out = [0f32; 960];
        for i in 0..600usize {
            let (us, s) = (i as u64 * 10_000, tone(i * 480, 480));
            now = us + 10_000;
            let want = (200..400).contains(&i);
            if want && opus.is_none() {
                let mut o = OpusOut::new(2, 128_000, false).unwrap();
                // What has been sent already, so that the encoder doesn't begin with a jump.
                o.push(us - 20_000, &tone((i - 2) * 480, 960), &mut packets);
                opus = Some(o);
                dec = Decoder::new(&config(2, 48_000, 2));
                jb.new_stream(48_000, 2);
            } else if let (false, Some(o)) = (want, opus.take_if(|_| !want)) {
                let (at, rest) = o.rest().unwrap();
                jb.new_stream(48_000, 2);
                jb.push_samples(seq, at, &rest, now);
                seq += 1;
            }
            match &mut opus {
                Some(o) => {
                    o.push(us, &s, &mut packets);
                    for (at, p) in packets.drain(..) {
                        jb.push_samples(seq, at, dec.as_mut().unwrap().decode(&p).unwrap(), now);
                        seq += 1;
                    }
                }
                None => {
                    jb.push_samples(seq, us, &s, now);
                    seq += 1;
                }
            }
            jb.pull(&mut out, now + 1000);
            heard.extend(out.iter().step_by(2).copied());
        }
        assert_eq!((jb.gaps().underruns, jb.stats.trims, jb.stats.lost_packets), (0, 0, 0), "{:?} at {now}", jb.stats);
        let steps = heard.windows(2).skip(9600).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(steps < 0.5 * 0.0576 * 1.3, "a click of {steps}");
    }
}

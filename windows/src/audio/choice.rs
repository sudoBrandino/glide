//! Which codec the viewer asks for (docs/PROTOCOL.md §3.2): PCM on a fast connection, where it costs nothing
//! and is exact and quicker; Opus where 1.5 Mbit/s matter. Nobody has to choose.

use crate::protocol::{AUDIO_CODEC_OPUS, AUDIO_CODEC_PCM_S16};

/// Round trips (ms) from which the connection counts as distant, and below which as near again.
const FAR_MS: f64 = 30.0;
const NEAR_MS: f64 = 15.0;
/// A queue on the way this long (ms), three times in a row, means it is full.
const QUEUE_MS: f64 = 40.0;
/// After trouble, PCM is tried again when there was none for this long, twice as long each time.
const RETRY_US: (u64, u64) = (60_000_000, 16 * 60_000_000);

#[derive(Debug)]
pub struct CodecChoice {
    codec: u8,
    /// Never ask for another one.
    only: Option<u8>,
    rtts: [f64; 8],
    count: usize,
    lost: u64,
    queued: u32,
    /// When there was trouble last, and how long to wait after it.
    trouble_us: Option<u64>,
    retry_us: u64,
}

impl Default for CodecChoice {
    fn default() -> Self {
        CodecChoice { codec: AUDIO_CODEC_PCM_S16, only: None, rtts: [f64::INFINITY; 8], count: 0, lost: 0, queued: 0, trouble_us: None, retry_us: RETRY_US.0 }
    }
}

impl CodecChoice {
    /// For a new connection, which begins with PCM; `lost`: AudioFrames lost before it.
    pub fn new(only: Option<u8>, lost: u64) -> CodecChoice {
        CodecChoice { only, lost, ..Default::default() }
    }

    /// After each Pong, about once a second: the round trip, how many AudioFrames were lost so far and how
    /// long the queue on the way is (`JitterBuffer::queue_ms`). Returns the codec if it changes.
    pub fn measured(&mut self, now_us: u64, rtt_ms: f64, lost: u64, queue_ms: f64) -> Option<u8> {
        self.rtts[self.count % self.rtts.len()] = rtt_ms;
        self.count += 1;
        // The shortest: a queue isn't distance.
        let rtt = self.rtts.iter().copied().fold(f64::INFINITY, f64::min);
        self.queued = if queue_ms >= QUEUE_MS { self.queued + 1 } else { 0 };
        let trouble = lost > self.lost || self.queued >= 3;
        self.lost = lost;
        if trouble {
            if self.codec == AUDIO_CODEC_PCM_S16 && self.trouble_us.is_some() {
                self.retry_us = (self.retry_us * 2).min(RETRY_US.1);
            }
            self.trouble_us = Some(now_us);
        }
        let calm = self.trouble_us.is_none_or(|t| now_us.saturating_sub(t) >= self.retry_us);
        let codec = match self.codec {
            _ if self.only.is_some() => self.only.unwrap_or_default(),
            AUDIO_CODEC_PCM_S16 if trouble || rtt >= FAR_MS => AUDIO_CODEC_OPUS,
            AUDIO_CODEC_OPUS if calm && rtt < NEAR_MS => AUDIO_CODEC_PCM_S16,
            c => c,
        };
        (std::mem::replace(&mut self.codec, codec) != codec).then_some(codec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPUS: Option<u8> = Some(AUDIO_CODEC_OPUS);
    const PCM: Option<u8> = Some(AUDIO_CODEC_PCM_S16);

    /// Measures once a second; returns the seconds at which the codec changed.
    fn run(c: &mut CodecChoice, from: u64, seconds: u64, rtt: f64, lost: u64, queue: f64) -> Vec<(u64, Option<u8>)> {
        (from..from + seconds).filter_map(|s| c.measured(s * 1_000_000, rtt, lost, queue).map(|k| (s, Some(k)))).collect()
    }

    #[test]
    fn distance_decides_at_once_and_a_single_slow_reply_does_not() {
        let mut c = CodecChoice::default();
        assert_eq!(run(&mut c, 0, 1, 45.0, 0, 0.0), [(0, OPUS)]);
        assert_eq!(run(&mut c, 1, 100, 20.0, 0, 0.0), [], "between near and far nothing changes");
        assert_eq!(run(&mut c, 101, 1, 2.0, 0, 0.0), [(101, PCM)], "for example home again");
        assert_eq!(run(&mut c, 102, 5, 300.0, 0, 0.0), []);
        assert_eq!(run(&mut c, 107, 10, 300.0, 0, 0.0), [(109, OPUS)]);
    }

    #[test]
    fn trouble_brings_opus_and_pcm_is_tried_again_ever_later() {
        let mut c = CodecChoice::default();
        assert_eq!(run(&mut c, 0, 10, 2.0, 0, 0.0), []);
        assert_eq!(run(&mut c, 10, 1, 2.0, 3, 0.0), [(10, OPUS)], "frames were lost");
        assert_eq!(run(&mut c, 11, 100, 2.0, 3, 0.0), [(70, PCM)]);
        assert_eq!(run(&mut c, 111, 2, 2.0, 3, 80.0), [], "a short queue");
        assert_eq!(run(&mut c, 113, 1, 2.0, 3, 80.0), [(113, OPUS)]);
        assert_eq!(run(&mut c, 114, 300, 2.0, 3, 0.0), [(233, PCM)], "twice as long");
        for i in 4..12 {
            run(&mut c, 1000 * i, 1, 2.0, i, 0.0);
            run(&mut c, 1000 * i + 1, 999, 2.0, i, 0.0);
        }
        assert_eq!(c.retry_us, RETRY_US.1);
    }

    /// Its distance is unknown, however quick the answers are (`viewer::session`).
    #[test]
    fn through_a_meeting_point_it_is_always_opus() {
        assert_eq!(run(&mut CodecChoice::default(), 0, 5000, f64::INFINITY, 0, 0.0), [(0, OPUS)]);
    }
}

//! The other computer's sound, between the network and the output device (docs/PROTOCOL.md §3.2). Platform
//! independent and tested without a device; `win/audio.rs` and `linux/viewer/sound.rs` play what comes out.
//!
//! The network `push`es AudioFrames as they arrive, the device `pull`s what it wants. In between:
//! - **When to play.** Every frame says when it was recorded. Arrival minus recording, compared with the
//!   fastest frames of the last 30 s, is how late it is (`Lateness`; the two clocks needn't agree). Sound is
//!   played as long after its recording as covers the lateness of the last minutes, what the device takes at
//!   once and a few ms to spare: about 18 ms on a wired network, more by itself on a bad one, before it
//!   costs anything. At most 160 ms, so that sound and picture stay together.
//! - **Two clocks.** While the delay is near the plan the output is bit-exact. Further away the sound plays
//!   up to 0.5 % faster or slower, which nobody hears, until it is back. Is it so late that it no longer fits
//!   the picture, a few ms at a time are left out where the waveform repeats.
//! - **Gaps.** If nothing is left, the last few ms repeat, more and more quietly, for up to 70 ms: most gaps
//!   can't be heard. What arrives then follows without a break.
//! - A source that stops (hosts send nothing while nothing plays) isn't a gap: the next recording time jumps
//!   and no number is missing.
//!
//! The Mac viewer does the same (`mac/Sources/GlideCore/ViewerSound.swift`); `audio/sim.rs` plays both the
//! same made-up networks. Untrusted input: frames longer than 100 ms are refused, times saturate, and never
//! more than 500 ms are kept.

pub mod choice;
pub mod codec;
pub mod limit;
pub mod player;
pub mod wire;
#[cfg(test)]
mod sim;

use std::collections::VecDeque;

/// Longest AudioFrame accepted.
pub const MAX_FRAME_MS: f64 = 100.0;
/// More than this is never kept.
const HOLD_MS: f64 = 500.0;
/// Kept on top of what the lateness and the device need. Includes `SPLICE_MS`, which stays in the buffer to
/// bridge a gap from, and `BAND_LOW_MS`.
const MARGIN_MS: f64 = 8.0;
/// The lateness assumed for the first `LEARN_S` seconds.
const FIRST_LATE_MS: f64 = 20.0;
const LEARN_S: i64 = 2;
/// Bit-exact while the delay is no further than this below and above the plan.
const BAND_LOW_MS: f64 = 2.5;
const BAND_HIGH_MS: f64 = 6.0;
/// How much faster or slower just outside of that, and `FAST_AT_MS` away from the plan.
const SLOW_DEV: f64 = 0.002;
const FAST_DEV: f64 = 0.005;
const FAST_AT_MS: f64 = 40.0;
/// Up to here sound doesn't seem late to anybody: nothing is left out for it.
const IN_STEP_MS: f64 = 100.0;
/// This far over the plan, sound is dropped at once.
const DROP_MS: f64 = 200.0;
const FADE_MS: f64 = 3.0;
/// The crossfade where a few ms are repeated or left out, and how many ms that can be.
const SPLICE_MS: f64 = 4.0;
const LAG_MS: (f64, f64) = (2.5, 15.0);
const SPLICE_EVERY_US: u64 = 100_000;
/// A gap is bridged at full volume for the first part of this, fading to silence at the end of it.
const BRIDGE_FULL_MS: f64 = 15.0;
const BRIDGE_MS: f64 = 70.0;
/// Recording times that jump by more than this after a gap, with no frame missing: the source had stopped.
const PAUSE_GAP_US: u64 = 20_000;

#[derive(Debug, Clone, Copy)]
pub struct JitterParams {
    /// Never plan for less, whatever the network does (GLIDE_AUDIO_TARGET_MS).
    pub min_delay_ms: f64,
    /// Never plan for more: sound this far behind the picture begins to be noticed.
    pub max_delay_ms: f64,
}

impl Default for JitterParams {
    fn default() -> Self {
        JitterParams { min_delay_ms: 0.0, max_delay_ms: 160.0 }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct JitterStats {
    /// Frames (samples per channel) received / played (silence excluded).
    pub frames_in: u64,
    pub frames_out: u64,
    /// Times there was nothing left to play because sound was late.
    pub underruns: u64,
    /// What of that was silent, and what was bridged (ms).
    pub underrun_ms: f64,
    pub bridged_ms: f64,
    /// Times there was nothing left because the host sent nothing (nothing played there), and for how long.
    pub pauses: u64,
    pub pause_ms: f64,
    /// Times old sound was dropped, and how many frames.
    pub trims: u64,
    pub trimmed_frames: u64,
    /// Times a few ms were left out or repeated to correct the delay.
    pub shortened: u64,
    pub stretched: u64,
    /// AudioFrames missing according to `seq` (dropped by the host).
    pub lost_packets: u64,
    pub malformed: u64,
    /// Output frames that weren't bit-exact because the delay was being corrected.
    pub corrected_frames: u64,
}

/// Interruptions of a stream so far (`JitterBuffer::gaps`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Gaps {
    pub underruns: u64,
    pub underrun_ms: f64,
    pub bridged_ms: f64,
    pub pauses: u64,
    pub pause_ms: f64,
    /// Nothing has arrived since the buffer ran dry, this long ago (ms). Not in the counts yet:
    /// the next frame tells whether the source stopped or audio is late.
    pub quiet_ms: Option<f64>,
}

/// Interleaved s16le -> f32 in [-1, 1). Replaces `out`'s contents (keeps its allocation).
pub fn decode_s16le(pcm: &[u8], out: &mut Vec<f32>) {
    out.clear();
    out.extend(pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0));
}

/// Device fill cap in frames: how much audio the render thread keeps queued in the device.
/// `fill_ms` (GLIDE_AUDIO_FILL_MS), but at least one engine period + 1 ms (the engine takes a
/// period per pass), at most the device buffer, and less than the jitter buffer can plan for: a
/// bigger request would find too little every time.
pub fn fill_cap_frames(fill_ms: f64, period_ms: f64, p: &JitterParams, rate: u32, buffer_frames: u32) -> u32 {
    let frames = |ms: f64| (ms.max(0.0) * rate as f64 / 1000.0) as u32;
    let floor = period_ms.max(1.0) + 1.0;
    frames(fill_ms.min(p.max_delay_ms - 50.0)).max(frames(floor)).min(buffer_frames)
}

/// WAVEFORMATEXTENSIBLE channel mask for `ch` channels: the standard Windows layouts
/// (KSAUDIO_SPEAKER_*), which are also what CoreAudio's default layouts map to in WAVE order.
pub fn speaker_mask(ch: u16) -> u32 {
    const FL: u32 = 0x1;
    const FR: u32 = 0x2;
    const FC: u32 = 0x4;
    const LFE: u32 = 0x8;
    const BL: u32 = 0x10;
    const BR: u32 = 0x20;
    const SL: u32 = 0x200;
    const SR: u32 = 0x400;
    match ch {
        1 => FC,                                     // MONO
        2 => FL | FR,                                // STEREO
        3 => FL | FR | FC,                           // 3POINT0
        4 => FL | FR | BL | BR,                      // QUAD
        5 => FL | FR | FC | SL | SR,                 // 5POINT0
        6 => FL | FR | FC | LFE | BL | BR,           // 5POINT1
        7 => FL | FR | FC | BL | BR | SL | SR,       // 7POINT0
        8 => FL | FR | FC | LFE | BL | BR | SL | SR, // 7POINT1_SURROUND
        _ => 0,                                      // no layout: Windows maps channels in order
    }
}

/// Catmull-Rom cubic between p1 (t=0) and p2 (t=1). Exact for linear signals.
#[inline]
pub fn cubic(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
    let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
    let c = -0.5 * p0 + 0.5 * p2;
    ((a * t + b) * t + c) * t + p1
}

/// Seconds that decide what "on time" is.
const BASE_S: usize = 30;
/// Seconds that lateness is remembered for.
const MEMORY_S: usize = 300;
/// All lateness of the last seconds is covered, but of the whole memory not the worst two seconds: something
/// that rare is better bridged than paid for all the time.
const RECENT_S: i64 = 10;
const SELDOM: usize = 2;
/// Not lateness any more: this computer slept, or the times are nonsense.
const ABSURD_MS: f64 = 2000.0;

/// How late frames arrive, compared with the fastest ones.
struct Lateness {
    /// Per second: the least that arrival minus recording was (ms; the clocks' difference is in it), and how
    /// late the latest frame was. Rings.
    least: [f64; BASE_S],
    late: [f32; MEMORY_S],
    /// The second these are at, and the first one.
    second: i64,
    first: i64,
    /// Arrival minus recording of a frame that is on time.
    on_time: f64,
    /// How much lateness to plan for (ms).
    plan: f64,
}

impl Lateness {
    const NEW: Lateness = Lateness { least: [f64::INFINITY; BASE_S], late: [0.0; MEMORY_S], second: i64::MIN, first: 0, on_time: f64::INFINITY, plan: 0.0 };

    fn arrived(&mut self, capture_us: u64, now_us: u64) {
        let took = (i128::from(now_us) - i128::from(capture_us)) as f64 / 1000.0;
        let second = (now_us / 1_000_000) as i64;
        if second < self.second || (self.on_time.is_finite() && (took - self.on_time).abs() > ABSURD_MS) {
            *self = Self::NEW;
        }
        let next = second != self.second;
        if next {
            if self.second == i64::MIN {
                (self.first, self.second) = (second, second - 1);
            }
            for s in (self.second + 1).max(second - MEMORY_S as i64 + 1)..=second {
                self.least[s as usize % BASE_S] = f64::INFINITY;
                self.late[s as usize % MEMORY_S] = 0.0;
            }
            self.second = second;
        }
        let least = &mut self.least[second as usize % BASE_S];
        let faster = took < *least;
        *least = least.min(took);
        if faster || next {
            let on_time = self.least.iter().copied().fold(f64::INFINITY, f64::min);
            // The way here has become longer for good: what counted as late for that is on time now.
            let longer = on_time - self.on_time;
            if self.on_time.is_finite() && longer > 5.0 {
                self.late.iter_mut().for_each(|l| *l = (*l - longer as f32).max(0.0));
            }
            self.on_time = on_time;
        }
        let late = &mut self.late[second as usize % MEMORY_S];
        let worse = (took - self.on_time) as f32 > *late;
        *late = late.max((took - self.on_time) as f32);
        if worse || next {
            self.plan = self.to_plan_for();
        }
    }

    fn to_plan_for(&self) -> f64 {
        let mut worst = [0f32; SELDOM + 1];
        for &l in self.late.iter().filter(|&&l| l > 0.0) {
            if l > worst[SELDOM] {
                worst[SELDOM] = l;
                worst.sort_unstable_by(|a, b| b.total_cmp(a));
            }
        }
        let recent = (self.second - RECENT_S + 1..=self.second).map(|s| self.late[s.rem_euclid(MEMORY_S as i64) as usize]).fold(0.0, f32::max);
        let known = worst[SELDOM].max(recent) as f64;
        if self.second - self.first < LEARN_S { known.max(FIRST_LATE_MS) } else { known }
    }

    /// How late even the fastest frames of the last two seconds were: a queue on the way, which the
    /// picture stands in too.
    fn queue(&self) -> f64 {
        let at = |s: i64| self.least[s.rem_euclid(BASE_S as i64) as usize];
        let least = if self.second == i64::MIN { f64::INFINITY } else { at(self.second).min(at(self.second - 1)) };
        if least.is_finite() { (least - self.on_time).max(0.0) } else { 0.0 }
    }
}

/// Why there is nothing to play.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Dry {
    /// There is, or the stream hasn't begun.
    No,
    /// Nothing has arrived since; ms so far, silent and bridged.
    Unexplained(f64, f64),
    Late,
    Pause,
}

pub struct JitterBuffer {
    p: JitterParams,
    rate: u32,
    channels: usize,
    /// Interleaved samples, oldest first.
    q: VecDeque<f32>,
    /// Where to read next, in frames from the front of `q`. A bit of what has been played stays in front of
    /// it, to repeat.
    pos: f64,
    playing: bool,
    lateness: Lateness,
    /// The most the device asked for at once (frames), in this second and the one before.
    asked: [usize; 2],
    asked_since_us: u64,
    /// From the arrival of a frame that is on time to its playing (ms), smoothed.
    delay: f64,
    /// +1 = playing faster, -1 = slower, by `dev`.
    correcting: i8,
    dev: f64,
    /// Back at the plan: resample until the read position is a whole frame, so that becoming bit-exact again
    /// is no jump.
    settling: bool,
    fade_left: usize,
    expected_seq: Option<u32>,
    /// A new AudioConfig in the same format: its first frames may repeat what is here already.
    joining: bool,
    /// (absolute number, recording time µs) of the first sample of each AudioFrame.
    markers: VecDeque<(u64, u64)>,
    /// The absolute numbers of the front and the end of `q`.
    front_abs: u64,
    tail_abs: u64,
    /// Recording time just past the last sample.
    end_ts_us: Option<u64>,
    last_push_us: u64,
    dry: Dry,
    /// Frames played since a gap began that is being bridged, 0 = none, and where new sound begins then.
    bridge: usize,
    bridge_end: u64,
    gain: f32,
    next_splice_us: u64,
    /// What would have played instead (interleaved), and how many of its frames are still to blend out.
    xfade: Vec<f32>,
    xfade_left: usize,
    mono: Vec<f32>,
    pub stats: JitterStats,
}

impl JitterBuffer {
    pub fn new(rate: u32, channels: usize, p: JitterParams) -> JitterBuffer {
        let mut jb = JitterBuffer {
            p,
            rate: 0,
            channels: 0,
            q: VecDeque::new(),
            pos: 0.0,
            playing: false,
            lateness: Lateness::NEW,
            asked: [0; 2],
            asked_since_us: 0,
            delay: 0.0,
            correcting: 0,
            dev: SLOW_DEV,
            settling: false,
            fade_left: 0,
            expected_seq: None,
            joining: false,
            markers: VecDeque::new(),
            front_abs: 0,
            tail_abs: 0,
            end_ts_us: None,
            last_push_us: 0,
            dry: Dry::No,
            bridge: 0,
            bridge_end: 0,
            gain: 1.0,
            next_splice_us: 0,
            xfade: Vec::new(),
            xfade_left: 0,
            mono: Vec::new(),
            stats: JitterStats::default(),
        };
        jb.reset(rate, channels);
        jb
    }

    /// Starts afresh. What is known about the network stays.
    pub fn reset(&mut self, rate: u32, channels: usize) {
        self.rate = rate;
        self.channels = channels;
        self.q.clear();
        // Once, for the most this can ever hold: neither push nor pull allocates while streaming.
        let hold = self.frames(HOLD_MS + MAX_FRAME_MS + 2.0 * LAG_MS.1).ceil() as usize;
        self.q.reserve(hold * channels);
        self.markers.reserve(hold / 32 + 16);
        let splice = self.frames(SPLICE_MS) as usize;
        self.xfade.clear();
        self.xfade.reserve(splice * channels);
        self.mono.reserve(self.frames(LAG_MS.1) as usize + splice);
        self.xfade_left = 0;
        self.pos = 0.0;
        self.playing = false;
        self.correcting = 0;
        self.settling = false;
        self.fade_left = 0;
        self.expected_seq = None;
        self.joining = false;
        self.markers.clear();
        (self.front_abs, self.tail_abs, self.end_ts_us) = (0, 0, None);
        if matches!(self.dry, Dry::Unexplained(..)) {
            // The old stream ran dry because it ended.
            self.stats.underruns -= 1;
        }
        self.dry = Dry::No;
        self.bridge = 0;
        self.gain = 1.0;
    }

    /// A new AudioConfig: what is here still plays if the format is the same.
    pub fn new_stream(&mut self, rate: u32, channels: usize) {
        if (rate, channels) != (self.rate, self.channels) {
            return self.reset(rate, channels);
        }
        self.expected_seq = None;
        self.joining = true;
    }

    fn frames(&self, ms: f64) -> f64 {
        ms * self.rate as f64 / 1000.0
    }
    fn ms(&self, frames: f64) -> f64 {
        frames * 1000.0 / self.rate.max(1) as f64
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }
    pub fn channels(&self) -> usize {
        self.channels
    }
    fn len(&self) -> usize {
        self.q.len().checked_div(self.channels).unwrap_or(0)
    }
    fn level(&self) -> f64 {
        self.len() as f64 - self.pos
    }
    /// Sound that is here and hasn't been played, ms.
    pub fn level_ms(&self) -> f64 {
        self.ms(self.level())
    }
    /// The plan: how long after a frame that is on time could arrive its sound plays.
    pub fn target_ms(&self) -> f64 {
        let device = self.ms(self.asked[0].max(self.asked[1]) as f64);
        (self.lateness.plan + device + MARGIN_MS).min(self.most_ms()).max(self.p.min_delay_ms)
    }
    fn most_ms(&self) -> f64 {
        self.p.max_delay_ms + self.lateness.queue()
    }
    /// The delay now, smoothed (see `target_ms`).
    pub fn delay_ms(&self) -> f64 {
        self.delay
    }
    /// How long the queue on the way is that everything waits in (ms); 0 if nothing has arrived for a while.
    pub fn queue_ms(&self, now_us: u64) -> f64 {
        if now_us.saturating_sub(self.last_push_us) < 1_000_000 { self.lateness.queue() } else { 0.0 }
    }
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// The next pull is on a newly opened device. Start at the current delay, fading in
    /// what is still timely instead of resuming where the previous device stopped.
    pub fn device_stopped(&mut self) {
        self.playing = false;
        self.bridge = 0;
        self.asked = [0; 2];
    }
    /// Current playback rate factor (1.0 = bit-exact).
    pub fn ratio(&self) -> f64 {
        1.0 + self.correcting as f64 * self.dev
    }

    /// Interruptions so far, leaving out one that can't be told from a pause yet.
    pub fn gaps(&self) -> Gaps {
        let quiet_ms = if let Dry::Unexplained(silent, bridged) = self.dry { Some(silent + bridged) } else { None };
        Gaps {
            underruns: self.stats.underruns - u64::from(quiet_ms.is_some()),
            underrun_ms: self.stats.underrun_ms,
            bridged_ms: self.stats.bridged_ms,
            pauses: self.stats.pauses,
            pause_ms: self.stats.pause_ms,
            quiet_ms,
        }
    }

    /// Recording time (µs, the host's clock) of the next frame to be played, if known.
    pub fn next_play_ts_us(&self) -> Option<u64> {
        let at = self.front_abs as f64 + self.pos;
        let &(abs, ts) = self.markers.iter().take_while(|m| m.0 as f64 <= at).last().or(self.markers.front())?;
        Some(ts.saturating_add(((at - abs as f64).max(0.0) * 1e6 / self.rate.max(1) as f64) as u64))
    }

    /// The delay if the next frame played now.
    fn delay_at(&self, now_us: u64) -> Option<f64> {
        let ts = self.next_play_ts_us()?;
        Some((i128::from(now_us) - i128::from(ts)) as f64 / 1000.0 - self.lateness.on_time)
    }

    /// `push_samples` for interleaved s16le.
    #[cfg(test)]
    pub fn push(&mut self, seq: u32, capture_time_us: u64, pcm: &[u8], now_us: u64) -> bool {
        let mut s = Vec::new();
        decode_s16le(pcm, &mut s);
        self.push_samples(seq, capture_time_us, &s, now_us)
    }

    /// Adds one AudioFrame's samples (interleaved), arrived now. Returns false if malformed: not a whole
    /// number of frames, or longer than `MAX_FRAME_MS`.
    pub fn push_samples(&mut self, seq: u32, capture_time_us: u64, mut samples: &[f32], now_us: u64) -> bool {
        let ch = self.channels;
        if ch == 0 || !samples.len().is_multiple_of(ch) || samples.len() / ch > self.frames(MAX_FRAME_MS).ceil() as usize {
            self.stats.malformed += 1;
            return false;
        }
        let mut lost = 0;
        if let Some(e) = self.expected_seq {
            // An older number isn't a gap.
            lost = Some(seq.wrapping_sub(e)).filter(|&d| d < 1 << 31).unwrap_or(0);
            self.stats.lost_packets += lost as u64;
        }
        self.expected_seq = Some(seq.wrapping_add(1));
        let rate = self.rate.max(1) as u64;
        let us = |n: usize| n as u64 * 1_000_000 / rate;
        let mut starts = capture_time_us;
        let mut both: &[f32] = &[];
        if let (true, Some(end)) = (self.joining, self.end_ts_us) {
            // The other encoding begins a little before the old one ends (§3.2).
            let again = (end.saturating_sub(starts) as f64 * self.rate as f64 / 1e6).round() as usize;
            if again > 0 && again <= self.frames(MAX_FRAME_MS) as usize {
                let again = again.min(samples.len() / ch);
                (both, samples) = samples.split_at(again * ch);
                starts = starts.saturating_add(us(again));
            }
        }
        let n = samples.len() / ch;
        if n == 0 {
            return true;
        }
        self.joining = false;
        self.blend_end(both);
        self.lateness.arrived(capture_time_us, now_us);
        if let Dry::Unexplained(silent, bridged) = self.dry {
            // The times jump too when a congested host drops frames; then numbers are missing.
            if lost == 0 && self.end_ts_us.is_some_and(|end| starts > end.saturating_add(PAUSE_GAP_US)) {
                self.dry = Dry::Pause;
                self.stats.underruns -= 1;
                self.stats.pauses += 1;
                self.stats.pause_ms += silent + bridged;
            } else {
                self.dry = Dry::Late;
                self.stats.underrun_ms += silent;
                self.stats.bridged_ms += bridged;
            }
        }
        self.end_ts_us = Some(starts.saturating_add(us(n)));
        self.forget_played();
        self.q.extend(samples);
        self.markers.push_back((self.tail_abs, starts));
        self.tail_abs += n as u64;
        self.stats.frames_in += n as u64;
        self.last_push_us = now_us;
        if self.level_ms() > HOLD_MS {
            // The device isn't pulling.
            self.leave_out(self.level() - self.frames(self.target_ms()));
        }
        true
    }

    /// Another codec goes on: what hasn't played yet of the sound that came in both, the end of what is here and
    /// `new`, goes over from one to the other. Encoders shift low tones a little (Apple's does), so a hard change
    /// would click.
    fn blend_end(&mut self, new: &[f32]) {
        let ch = self.channels;
        let fade = (new.len() / ch).min(self.frames(SPLICE_MS) as usize).min((self.level() as usize).saturating_sub(2));
        let (to, from) = (self.q.len() - fade * ch, new.len() - fade * ch);
        for i in 0..fade * ch {
            let g = (i / ch + 1) as f32 / (fade + 1) as f32;
            self.q[to + i] = self.q[to + i] * (1.0 - g) + new[from + i] * g;
        }
    }

    /// Drops what has been played, but for the bit that a gap is bridged with.
    fn forget_played(&mut self) {
        let n = (self.pos as usize).saturating_sub(self.frames(LAG_MS.1) as usize + 2);
        if n > 0 {
            self.q.drain(..n * self.channels);
            self.pos -= n as f64;
            self.front_abs += n as u64;
            while self.markers.len() >= 2 && self.markers[1].0 <= self.front_abs {
                self.markers.pop_front();
            }
        }
    }

    /// Leaves out the oldest `frames`, with a crossfade if playing.
    fn leave_out(&mut self, frames: f64) {
        let n = frames.min(self.level() - 1.0).floor();
        if n < 1.0 {
            return;
        }
        self.blend_out();
        self.pos = (self.pos + n).floor();
        self.delay -= self.ms(n);
        self.correcting = 0;
        self.settling = false;
        self.stats.trims += 1;
        self.stats.trimmed_frames += n as u64;
    }

    /// Remembers what would play next: it blends into what plays instead.
    fn blend_out(&mut self) {
        self.xfade.clear();
        self.xfade_left = 0;
        if self.playing {
            let at = self.pos as usize;
            self.xfade_left = (self.frames(SPLICE_MS) as usize).min(self.len() - at);
            self.xfade.extend(self.q.range(at * self.channels..(at + self.xfade_left) * self.channels));
        }
    }

    /// How many frames to go back or forward, at most `most`, so that the sound fits together best, and how
    /// well it does (1 = perfectly).
    fn best_lag(&mut self, back: bool, most: f64) -> Option<(usize, f32)> {
        let ch = self.channels;
        let splice = self.frames(SPLICE_MS) as usize;
        let (lo, hi) = (self.frames(LAG_MS.0) as usize, most.min(self.frames(LAG_MS.1)) as usize);
        let at = self.pos as usize;
        let from = if back { at.checked_sub(hi)? } else { at };
        if lo == 0 || hi < lo || from + hi + splice > self.len() {
            return None;
        }
        self.mono.clear();
        for f in 0..hi + splice {
            let i = (from + f) * ch;
            self.mono.push(self.q.range(i..i + ch).sum());
        }
        let m = &self.mono;
        let score = |lag: usize, step: usize| {
            let (here, there) = if back { (hi, hi - lag) } else { (0, lag) };
            let (mut same, mut a, mut b) = (1e-9f32, 1e-9f32, 1e-9f32);
            for i in (0..splice).step_by(step) {
                let (x, y) = (m[here + i], m[there + i]);
                (same, a, b) = (same + x * y, a + x * x, b + y * y);
            }
            same / (a * b).sqrt()
        };
        let best = |lags: &mut dyn Iterator<Item = usize>, step: usize| {
            // The longest of equally good ones: fewer splices.
            lags.fold((hi, f32::MIN), |b, lag| {
                let s = score(lag, step);
                if s > b.1 + 1e-4 { (lag, s) } else { b }
            })
        };
        let step = (self.rate as usize / 12_000).max(1);
        let near = best(&mut (lo..=hi).rev().step_by(step), step).0;
        Some(best(&mut (near.saturating_sub(step).max(lo)..=(near + step).min(hi)).rev(), 1))
    }

    /// Repeats a few ms (`back`) or leaves them out, if they fit at least this well.
    fn splice(&mut self, back: bool, most_ms: f64, fit: f32) -> bool {
        let Some((lag, _)) = self.best_lag(back, self.frames(most_ms)).filter(|l| l.1 >= fit) else { return false };
        self.blend_out();
        let by = if back { -(lag as f64) } else { lag as f64 };
        self.pos += by;
        self.delay -= self.ms(by);
        true
    }

    /// Fills `out` (interleaved), which is about to go to the device.
    pub fn pull(&mut self, out: &mut [f32], now_us: u64) {
        let ch = self.channels;
        if ch == 0 {
            return out.fill(0.0);
        }
        let frames = out.len() / ch;
        if now_us.saturating_sub(self.asked_since_us) >= 1_000_000 {
            (self.asked, self.asked_since_us) = ([0, self.asked[0]], now_us);
        }
        self.asked[0] = self.asked[0].max(frames);
        let target = self.target_ms();
        if !self.playing && !self.start(target, now_us) {
            self.count_gap(frames, false);
            return out.fill(0.0);
        }
        self.steer(target, frames, now_us);
        let mut done = 0;
        while done < frames {
            done += self.play(&mut out[done * ch..]);
            if done < frames && !self.bridge_gap() {
                self.playing = false;
                self.count_gap(frames - done, false);
                out[done * ch..].fill(0.0);
                return;
            }
        }
    }

    /// Whether it's time for what is here.
    fn start(&mut self, target: f64, now_us: u64) -> bool {
        let Some(delay) = self.delay_at(now_us).filter(|_| self.level() >= 1.0) else { return false };
        let need = self.ms(self.asked[0] as f64) + MARGIN_MS;
        // Less than the device wants may be all there is of a short sound.
        let all = now_us.saturating_sub(self.last_push_us) >= 50_000;
        let due = delay + 0.05 >= target && (all || self.level_ms() >= need);
        if !due && self.level_ms() < HOLD_MS / 2.0 {
            return false;
        }
        if all && delay > target + 500.0 {
            // Too old to make sense now.
            self.stats.trims += 1;
            self.stats.trimmed_frames += self.level() as u64;
            self.pos = self.len() as f64;
            return false;
        }
        self.delay = delay;
        self.pos = self.pos.floor();
        if delay > target + 20.0 {
            self.leave_out(self.frames(delay - target).min(self.level() - self.frames(need)));
        }
        self.playing = true;
        self.fade_left = self.frames(FADE_MS) as usize;
        self.xfade_left = 0;
        self.correcting = 0;
        self.settling = false;
        self.bridge = 0;
        self.gain = 1.0;
        // (A leftover played after running dry doesn't tell why it ran dry.)
        if !matches!(self.dry, Dry::Unexplained(..)) {
            self.dry = Dry::No;
        }
        true
    }

    /// Keeps the delay at the plan.
    fn steer(&mut self, target: f64, frames: usize, now_us: u64) {
        let Some(delay) = self.delay_at(now_us) else { return };
        if self.bridge > 0 {
            self.delay = delay;
        }
        // Smoothed over a second.
        self.delay += (self.ms(frames as f64) / 1000.0).min(1.0) * (delay - self.delay);
        if self.delay.min(delay) > target + DROP_MS {
            return self.leave_out(self.frames(delay - target));
        }
        if now_us >= self.next_splice_us && self.xfade_left == 0 && self.bridge == 0 {
            let missing = target - self.delay.max(delay);
            let behind = self.delay.min(delay) - target.max(IN_STEP_MS);
            // Where it doesn't fit (a drum, a hiss), a little later.
            if missing > 12.0 && self.splice(true, missing, 0.5) {
                self.stats.stretched += 1;
                self.next_splice_us = now_us + SPLICE_EVERY_US;
            } else if behind > 5.0 && self.level_ms() > 40.0 && self.splice(false, behind, 0.5) {
                self.stats.shortened += 1;
                self.next_splice_us = now_us + SPLICE_EVERY_US;
            }
        }
        let err = self.delay - target;
        if self.correcting == 0 {
            self.correcting = i8::from(err > BAND_HIGH_MS) - i8::from(err < -BAND_LOW_MS);
        } else if err * self.correcting as f64 <= 0.0 {
            self.settling = true;
        }
        let far = ((err.abs() - BAND_HIGH_MS) / (FAST_AT_MS - BAND_HIGH_MS)).clamp(0.0, 1.0);
        self.dev = SLOW_DEV + if self.settling { 0.0 } else { far * (FAST_DEV - SLOW_DEV) };
    }

    /// Plays into `out` until it is full or only the bit is left that a gap is bridged with. Returns how many
    /// frames that were.
    fn play(&mut self, out: &mut [f32]) -> usize {
        let ch = self.channels;
        let len = self.len();
        let end = len.saturating_sub(self.frames(SPLICE_MS) as usize);
        // In step and at full volume, the device gets the queued samples unchanged. The queue can
        // wrap even in the middle of a frame, so split the copy in samples, not frames.
        let at = self.pos as usize;
        let full_volume = self.fade_left == 0 && self.xfade_left == 0 && self.bridge == 0 && self.gain == 1.0;
        if self.correcting == 0 && self.pos == at as f64 && full_volume {
            let n = (out.len() / ch).min(end.saturating_sub(at));
            if n == 0 {
                return 0;
            }
            let start = at * ch;
            let (front, back) = self.q.as_slices();
            let first = &front[start.min(front.len())..];
            let second = &back[start.saturating_sub(front.len())..];
            let (a, b) = out[..n * ch].split_at_mut(first.len().min(n * ch));
            a.copy_from_slice(&first[..a.len()]);
            b.copy_from_slice(&second[..b.len()]);
            self.pos += n as f64;
            self.stats.frames_out += n as u64;
            return n;
        }
        let snap = self.dev * 1.5;
        let fade = self.frames(FADE_MS).max(1.0);
        let (full, whole) = (self.frames(BRIDGE_FULL_MS), self.frames(BRIDGE_MS));
        let blend = self.xfade.len() / ch;
        let (mut n, mut counted) = (0, 0);
        for o in out.chunks_exact_mut(ch) {
            let i = self.pos as usize;
            if i >= end {
                break;
            }
            if self.bridge > 0 && self.front_abs + i as u64 >= self.bridge_end {
                // Across: this has just arrived.
                self.count_gap(n - counted, true);
                counted = n;
                self.bridge = 0;
                self.dry = Dry::No;
            }
            let t = (self.pos - i as f64) as f32;
            for (c, v) in o.iter_mut().enumerate() {
                let at = |i: usize| self.q[i.min(len - 1) * ch + c];
                *v = if t == 0.0 { at(i) } else { cubic(at(i.saturating_sub(1)), at(i), at(i + 1), at(i + 2), t) };
            }
            if self.xfade_left > 0 {
                let k = blend - self.xfade_left;
                let g = (k as f32 + 1.0) / (blend as f32 + 1.0);
                for (v, old) in o.iter_mut().zip(&self.xfade[k * ch..]) {
                    *v = old * (1.0 - g) + *v * g;
                }
                self.xfade_left -= 1;
            }
            if self.fade_left > 0 {
                let g = 1.0 - (self.fade_left as f32 - 1.0) / fade as f32;
                o.iter_mut().for_each(|v| *v *= g);
                self.fade_left -= 1;
            }
            if self.bridge > 0 {
                self.gain = 1.0 - ((self.bridge as f64 - full) / (whole - full)).clamp(0.0, 1.0) as f32;
                self.bridge += 1;
            } else if self.gain < 1.0 {
                self.gain = (self.gain + 1.0 / fade as f32).min(1.0);
            }
            if self.gain < 1.0 {
                o.iter_mut().for_each(|v| *v *= self.gain);
            }
            self.pos += self.ratio();
            n += 1;
            if self.correcting != 0 {
                self.stats.corrected_frames += 1;
                let off = self.pos - self.pos.round();
                if self.settling && off.abs() < snap {
                    self.pos = self.pos.round();
                    self.correcting = 0;
                    self.settling = false;
                }
            }
        }
        self.stats.frames_out += n as u64;
        if self.bridge > 0 {
            self.count_gap(n - counted, true);
        }
        n
    }

    /// Nothing is left but the last bit: goes back to repeat what has just been played. False if that has gone
    /// on for long enough.
    fn bridge_gap(&mut self) -> bool {
        if self.bridge == 0 {
            self.bridge = 1;
            self.dry = Dry::Unexplained(0.0, 0.0);
            self.stats.underruns += 1;
        }
        self.bridge_end = self.tail_abs.saturating_sub(self.frames(SPLICE_MS) as u64);
        if (self.bridge as f64) < self.frames(BRIDGE_MS) && self.splice(true, LAG_MS.1, f32::MIN) {
            return true;
        }
        self.pos = self.len() as f64;
        false
    }

    /// `frames` of a gap have been played.
    fn count_gap(&mut self, frames: usize, bridged: bool) {
        let ms = self.ms(frames as f64);
        match (&mut self.dry, bridged) {
            (Dry::No, _) => {}
            (Dry::Unexplained(silent, _), false) => *silent += ms,
            (Dry::Unexplained(_, b), true) => *b += ms,
            (Dry::Late, false) => self.stats.underrun_ms += ms,
            (Dry::Late, true) => self.stats.bridged_ms += ms,
            (Dry::Pause, _) => self.stats.pause_ms += ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn wave(n: usize) -> f32 {
        ((n as f64 * std::f64::consts::TAU * 440.0 / RATE as f64).sin() * 0.5) as f32
    }

    /// A host and a device, 10 ms at a time, with the times they'd have on a perfect network. A sound of
    /// 440 Hz on the left, upside down on the right.
    struct Rig {
        jb: JitterBuffer,
        seq: u32,
        /// Frames recorded, and the time (ms).
        n: usize,
        now: u64,
        heard: Vec<f32>,
    }

    impl Rig {
        fn new() -> Rig {
            Rig { jb: JitterBuffer::new(RATE, 2, JitterParams::default()), seq: 0, n: 0, now: 10, heard: vec![] }
        }
        fn next(&mut self, frames: usize) -> Vec<f32> {
            self.n += frames;
            (self.n - frames..self.n).flat_map(|n| [wave(n), -wave(n)]).collect()
        }
        /// What was recorded from `at` ms on arrives now.
        fn arrives(&mut self, at: u64, frames: usize) {
            let s = self.next(frames);
            assert!(self.jb.push_samples(self.seq, at * 1000, &s, self.now * 1000));
            self.seq += 1;
        }
        fn pulls(&mut self) -> Vec<f32> {
            let mut out = vec![9.0; 960];
            self.jb.pull(&mut out, self.now * 1000 + 500);
            self.heard.extend(out.iter().step_by(2));
            self.now += 10;
            out
        }
        /// Both in step, `n` times.
        fn runs(&mut self, n: usize) {
            for _ in 0..n {
                self.arrives(self.now - 10, 480);
                self.pulls();
            }
        }
        /// Nothing arrives, `n` times.
        fn waits(&mut self, n: usize) {
            (0..n).for_each(|_| drop(self.pulls()));
        }
        /// The largest step since the `from`th sample: 0.0288 is the steepest of the sound itself.
        fn click(&self, from: usize) -> f32 {
            self.heard[from..].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
        }
    }

    #[test]
    fn reopening_a_device_catches_up_and_does_not_replay_old_sound() {
        let mut r = Rig::new();
        r.runs(300);
        assert!(r.jb.is_playing());
        r.jb.device_stopped();
        // The connection kept sending while the output device was missing.
        for _ in 0..15 {
            r.arrives(r.now - 10, 480);
            r.now += 10;
        }
        let first = r.pulls();
        assert!(r.jb.is_playing());
        assert!(first.iter().any(|&s| s != 0.0));
        assert!(r.jb.level_ms() < 30.0);
        assert_eq!(r.jb.stats.trims, 1);
        // If sound ended during the outage, even a short tail is now stale.
        r.jb.device_stopped();
        r.now += 1000;
        assert!(r.pulls().iter().all(|&s| s == 0.0));
        assert!(!r.jb.is_playing());
    }

    #[test]
    fn plays_exactly_what_came_soon() {
        let mut r = Rig::new();
        r.runs(2000);
        // It begins carefully, then plays 18.5 ms after the earliest moment, in steps of 10 ms.
        assert!((r.jb.target_ms() - 18.0).abs() < 0.1, "{}", r.jb.target_ms());
        assert!((14.0..25.0).contains(&r.jb.delay_ms()), "{}", r.jb.delay_ms());
        assert_eq!((r.jb.gaps(), r.jb.ratio()), (Gaps::default(), 1.0));
        let from = r.jb.stats.corrected_frames;
        let (at, n) = (r.heard.len(), (r.jb.next_play_ts_us().unwrap() * 48).div_ceil(1000) as usize);
        r.runs(500);
        assert_eq!(r.jb.stats.corrected_frames, from);
        assert!((0..4800).all(|i| r.heard[at + i] == wave(n + i)), "bit-exact");
    }

    #[test]
    fn exact_playback_across_a_wrap_keeps_the_gap_reserve() {
        let mut jb = JitterBuffer::new(RATE, 3, JitterParams::default());
        let reserve = jb.frames(SPLICE_MS) as usize;
        let samples: Vec<_> = (0..(reserve + 6) * 3).map(|i| i as f32 / 1024.0).collect();
        // The queue wraps between the second and third channels of frame 1.
        jb.q.extend(&samples[5..]);
        for &s in samples[..5].iter().rev() {
            jb.q.push_front(s);
        }
        assert_eq!(jb.q.as_slices().0.len(), 5);
        jb.pos = 1.0;
        let mut out = [9.0; 10];
        assert_eq!(jb.play(&mut out), 3);
        assert_eq!(&out[..9], &samples[3..12]);
        assert_eq!(out[9], 9.0);
        // Now entirely in the second slice, with fewer frames available than requested.
        out.fill(9.0);
        assert_eq!(jb.play(&mut out), 2);
        assert_eq!(&out[..6], &samples[12..18]);
        assert_eq!(&out[6..], &[9.0; 4]);
        assert_eq!(jb.play(&mut out), 0);
        assert_eq!((jb.level(), jb.stats.frames_out, jb.stats.corrected_frames), (reserve as f64, 5, 0));
    }

    #[test]
    fn volume_recovers_even_after_the_bridge_ends() {
        let mut jb = JitterBuffer::new(RATE, 1, JitterParams::default());
        assert!(jb.push_samples(0, 0, &[1.0; 480], 10_000));
        jb.gain = 0.5;
        let mut out = [0.0; 144];
        assert_eq!(jb.play(&mut out), out.len());
        assert_eq!(out[0], 0.5 + 1.0 / 144.0);
        assert_eq!(out[143], 1.0);
    }

    /// Late sound is covered before it costs anything the next time.
    #[test]
    fn learns_how_late_sound_can_be() {
        let mut r = Rig::new();
        r.runs(1500);
        for round in 0..5 {
            // 60 ms with nothing, then all at once.
            let from = r.now - 10;
            r.waits(6);
            (0..6).for_each(|i| r.arrives(from + i * 10, 480));
            r.runs(1000);
            assert!(r.jb.gaps().underruns <= 1 + round / 4, "round {round}: {:?}", r.jb.gaps());
        }
        assert!((r.jb.target_ms() - 78.0).abs() < 1.0, "{}", r.jb.target_ms());
        assert_eq!(r.jb.gaps().underrun_ms, 0.0, "the first one was bridged");
        assert!(r.jb.gaps().bridged_ms > 0.0 && r.click(4800) < 0.032, "{:?} {}", r.jb.gaps(), r.click(4800));
    }

    #[test]
    fn what_counts_as_late() {
        let mut l = Lateness::NEW;
        // The clocks are an hour apart; every 10 ms from `from` to `to` (s), taking `took` ms.
        let hour = 3_600_000_000;
        let run = |l: &mut Lateness, from: u64, to: u64, took: u64| (from * 100..to * 100).for_each(|i| l.arrived(hour + i * 10_000, i * 10_000 + took * 1000));
        run(&mut l, 0, 1, 5);
        assert_eq!((l.plan, l.queue()), (FIRST_LATE_MS, 0.0), "not known yet");
        run(&mut l, 1, 10, 5);
        assert_eq!(l.plan, 0.0);
        // Late once: covered for ten seconds. Three times: for five minutes.
        let late = |l: &mut Lateness, s: u64| l.arrived(hour + s * 1_000_000, s * 1_000_000 + 85_000);
        late(&mut l, 10);
        assert_eq!(l.plan, 80.0);
        run(&mut l, 11, 21, 5);
        assert_eq!(l.plan, 0.0);
        for s in [21, 41, 61] {
            late(&mut l, s);
            run(&mut l, s + 1, s + 20, 5);
        }
        run(&mut l, 81, 309, 5);
        assert_eq!(l.plan, 80.0);
        run(&mut l, 309, 400, 5);
        assert_eq!(l.plan, 0.0);
        // A longer way is a queue at first, then simply the way.
        run(&mut l, 400, 410, 45);
        assert_eq!((l.plan, l.queue()), (40.0, 40.0));
        run(&mut l, 410, 431, 45);
        assert_eq!((l.plan, l.queue()), (0.0, 0.0));
        // This computer slept for an hour.
        l.arrived(hour + 431_000_000, 431_000_000 + hour);
        assert_eq!((l.plan, l.queue()), (FIRST_LATE_MS, 0.0));
    }

    /// Hosts send nothing while nothing plays.
    #[test]
    fn a_pause_is_not_a_gap() {
        let mut r = Rig::new();
        r.runs(1000);
        r.waits(200);
        assert!(r.jb.gaps().quiet_ms.is_some_and(|ms| ms > 1900.0) && r.jb.gaps().underruns == 0);
        r.runs(100);
        let g = r.jb.gaps();
        assert_eq!((g.underruns, g.pauses, g.quiet_ms), (0, 1, None));
        assert!((2000.0 - g.pause_ms).abs() < 30.0, "{}", g.pause_ms);
        assert!(r.jb.target_ms() < 19.0 && r.jb.is_playing());

        // Numbers are missing: the host had to drop sound, it didn't stop.
        r.waits(5);
        r.seq += 5;
        r.runs(20);
        assert_eq!((r.jb.gaps().underruns, r.jb.gaps().pauses, r.jb.stats.lost_packets), (1, 1, 5));

        // Dry when a stream begins again: neither.
        r.waits(10);
        r.jb.reset(RATE, 2);
        assert_eq!((r.jb.gaps().underruns, r.jb.stats.underruns, r.jb.gaps().quiet_ms), (1, 1, None));
    }

    /// A long gap fades to silence, and what was missed is left out: sound stays with the picture.
    #[test]
    fn a_long_gap_ends_in_silence_and_costs_no_delay() {
        let mut r = Rig::new();
        r.runs(1000);
        let (from, at) = (r.now - 10, r.heard.len());
        r.waits(50);
        assert!(r.heard[at + 4320..].iter().all(|&s| s == 0.0) && r.click(at) < 0.032);
        assert_eq!(r.jb.gaps().underruns, 0, "not known yet");
        (0..50).for_each(|i| r.arrives(from + i * 10, 480));
        r.runs(5);
        let g = r.jb.gaps();
        assert!(g.underruns == 1 && (400.0..450.0).contains(&g.underrun_ms) && (60.0..75.0).contains(&g.bridged_ms), "{g:?}");
        assert!(r.jb.delay_ms() < 165.0 && r.jb.stats.trims == 1, "{}", r.jb.delay_ms());
        r.runs(3000);
        assert!(r.jb.delay_ms() < 60.0 && r.jb.gaps().underruns == 1, "{}", r.jb.delay_ms());
    }

    #[test]
    fn never_keeps_more_than_half_a_second() {
        let mut r = Rig::new();
        for i in 0..500 {
            r.arrives(i * 10, 480);
            r.now += 10;
            assert!(r.jb.level_ms() <= HOLD_MS);
        }
        assert_eq!(r.jb.stats.frames_in - r.jb.stats.trimmed_frames, (r.jb.level_ms() * 48.0).round() as u64);
        // The device opens: what piled up isn't played.
        r.pulls();
        assert!(r.jb.level_ms() < 45.0, "{}", r.jb.level_ms());
    }

    #[test]
    fn a_short_sound_is_played_without_waiting_for_more() {
        let mut r = Rig::new();
        r.arrives(0, 240);
        r.waits(9);
        assert_eq!(r.jb.stats.frames_out > 0, r.heard.iter().any(|&s| s != 0.0));
        assert!(r.jb.stats.frames_out > 0);
        // But not half a second later.
        let mut k = Rig::new();
        k.arrives(0, 240);
        k.now += 700;
        assert!(k.pulls().iter().all(|&s| s == 0.0) && k.jb.level_ms() == 0.0);
    }

    #[test]
    fn a_new_stream_in_the_same_format_goes_on() {
        let mut r = Rig::new();
        r.runs(1000);
        let at = r.heard.len();
        r.jb.new_stream(RATE, 2);
        // Its first frame repeats the last 6 ms.
        let (n, from) = (r.n, r.now - 16);
        r.n -= 288;
        r.seq = 5000;
        r.arrives(from, 480 + 288);
        assert_eq!(r.n, n + 480);
        r.pulls();
        r.runs(20);
        assert!(r.jb.gaps() == Gaps::default() && r.jb.stats.lost_packets == 0 && r.click(at) < 0.0289, "{}", r.click(at));
        r.jb.new_stream(44_100, 1);
        assert_eq!((r.jb.rate(), r.jb.channels(), r.jb.level_ms(), r.jb.next_play_ts_us()), (44_100, 1, 0.0, None));
    }

    /// Encoders shift low tones: Apple's Opus by 11 degrees at 440 Hz, which is 3 samples.
    #[test]
    fn a_new_stream_that_sounds_a_little_different_does_not_click() {
        let mut r = Rig::new();
        r.runs(1000);
        let at = r.heard.len();
        r.jb.new_stream(RATE, 2);
        let from = r.now - 16;
        r.n = r.n - 288 + 3;
        r.arrives(from, 480 + 288);
        r.pulls();
        r.runs(20);
        assert!(r.jb.gaps() == Gaps::default() && r.click(at) < 0.031, "{}", r.click(at));
        // The end is the new stream's alone (between two samples: the delay is being corrected).
        let at = r.n as f64 - r.jb.level() - r.jb.ratio();
        let (n, part) = (at as usize, at.fract() as f32);
        let want = wave(n) * (1.0 - part) + wave(n + 1) * part;
        assert!((r.heard.last().unwrap() - want).abs() < 0.001, "{:?} {want}", r.heard.last());
    }

    #[test]
    fn broken_frames_and_nonsense_times() {
        let mut jb = JitterBuffer::new(RATE, 2, JitterParams::default());
        assert!(!jb.push_samples(0, 0, &[0.0; 3], 0) && !jb.push_samples(0, 0, &vec![0.0; 9602], 0));
        assert_eq!(jb.stats.malformed, 2);
        for (i, (seq, ts, now)) in [(10, 0, 0), (11, u64::MAX, 5), (15, 7, u64::MAX), (u32::MAX, u64::MAX, u64::MAX), (0, 0, 0), (1, u64::MAX - 5, 9)].into_iter().enumerate() {
            assert!(jb.push_samples(seq, ts, &[0.1; 960], now), "{i}");
            let mut out = [9.0; 960];
            jb.pull(&mut out, now);
            assert!(out.iter().all(|s| s.abs() <= 0.11) && jb.target_ms() <= 160.0, "{i}");
        }
        assert_eq!(jb.stats.lost_packets, 3, "an older number isn't a gap");
        assert!(jb.push_samples(2, 0, &[], 0));
    }

    #[test]
    fn fill_cap_and_speaker_masks() {
        let p = JitterParams::default();
        // default: 16 ms
        assert_eq!(fill_cap_frames(16.0, 10.0, &p, RATE, 1056), 768);
        // at least a period + 1 ms (low-latency 3 ms period: 4 ms floor)
        assert_eq!(fill_cap_frames(2.0, 10.0, &p, RATE, 1056), 528);
        assert_eq!(fill_cap_frames(2.0, 3.0, &p, RATE, 1056), 192);
        // never more than the device buffer
        assert_eq!(fill_cap_frames(40.0, 10.0, &p, RATE, 1056), 1056);
        // misconfigured: kept below what can be planned for
        assert_eq!(fill_cap_frames(500.0, 10.0, &p, RATE, 48_000), 110 * 48);
        assert_eq!(speaker_mask(2), 0x3);
        assert_eq!(speaker_mask(3), 0x7);
        assert_eq!(speaker_mask(5), 0x607);
        assert_eq!(speaker_mask(6), 0x3F);
        assert_eq!(speaker_mask(7), 0x637);
        assert_eq!(speaker_mask(8), 0x63F);
        for ch in 1..=8u16 {
            assert_eq!(speaker_mask(ch).count_ones(), ch as u32);
        }
    }

    #[test]
    fn cubic_interpolation() {
        assert_eq!(cubic(1.0, 2.0, 3.0, 4.0, 0.0), 2.0);
        assert!((cubic(1.0, 2.0, 3.0, 4.0, 1.0) - 3.0).abs() < 1e-6);
        assert!((cubic(1.0, 2.0, 3.0, 4.0, 0.25) - 2.25).abs() < 1e-6); // linear in, linear out
        assert!((cubic(0.0, 1.0, 1.0, 0.0, 0.5) - 1.125).abs() < 1e-6);
    }
}

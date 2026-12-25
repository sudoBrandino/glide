//! Plays made-up networks through the jitter buffer: the same ones, with the same limits, as the Mac viewer's
//! tests (`mac/Tests/GlideHostTests/SoundNetworkTests.swift`). `cargo test --lib networks -- --nocapture`
//! prints how each one went.

use super::{JitterBuffer, JitterParams, JitterStats};

const SECONDS: usize = 200;

/// All times in ms.
#[derive(Clone, Copy)]
struct Net {
    name: &'static str,
    /// Frames the host records at once, and how many AudioFrames it makes of them.
    chunk: (usize, usize),
    /// The shortest way; up to this much more, evenly; and this much more on average, rarely a lot.
    way: f64,
    even: f64,
    tail: f64,
    /// Every so many seconds on average, nothing gets through for so long, then all at once.
    stall_every_s: f64,
    stall: (f64, f64),
    /// A queue that grows to this and empties again, every 20 s.
    queue: f64,
    /// How much slower this computer's sound clock runs (millionths).
    ppm: f64,
    /// The host records nothing for 150 ms every so many seconds.
    pause_every_s: f64,
}

const WIRED: Net = Net { name: "wired", chunk: (480, 1), way: 0.3, even: 0.5, tail: 0.0, stall_every_s: 0.0, stall: (0.0, 0.0), queue: 0.0, ppm: 0.0, pause_every_s: 0.0 };
/// A Mac hands over 1024 frames at a time.
const MAC: Net = Net { name: "wired, Mac", chunk: (1024, 3), even: 3.0, ..WIRED };
const WIFI: Net = Net { name: "Wi-Fi", way: 1.5, tail: 2.0, stall_every_s: 5.0, stall: (25.0, 60.0), ..WIRED };
/// What a session of nine hours looked like: 458 gaps, one a minute, 20 s silent in all.
const SESSION: Net = Net { name: "long session", stall_every_s: 60.0, stall: (60.0, 110.0), ..MAC };
const DISTANT: Net = Net { name: "distant", way: 20.0, even: 4.0, tail: 1.5, stall_every_s: 4.0, stall: (60.0, 95.0), ..WIRED };
const MOBILE: Net = Net { name: "mobile", way: 35.0, even: 15.0, tail: 6.0, stall_every_s: 3.0, stall: (80.0, 220.0), ..WIRED };
const CONGESTED: Net = Net { name: "congested", way: 20.0, even: 4.0, queue: 250.0, ..WIRED };
const RESIZED: Net = Net { name: "recording pauses", pause_every_s: 20.0, ..MAC };

struct Rng(u64);

impl Rng {
    /// 0..1
    fn even(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn tail(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.even()).ln()
    }
}

struct Frame {
    recorded: f64,
    arrives: f64,
    samples: usize,
}

impl Net {
    fn frames(&self) -> Vec<Frame> {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        let mut frames = vec![];
        let (mut t, mut last, mut until) = (0.0f64, 0.0f64, 0.0f64);
        let every = |s: f64, r: &mut Rng| if s > 0.0 { r.tail(s * 1000.0) } else { f64::INFINITY };
        let mut stall = every(self.stall_every_s, &mut r);
        let mut pause = if self.pause_every_s > 0.0 { self.pause_every_s * 1000.0 } else { f64::INFINITY };
        while t < SECONDS as f64 * 1000.0 {
            if t > pause {
                t += 150.0;
                pause += self.pause_every_s * 1000.0;
            }
            let sent = t + self.chunk.0 as f64 / 48.0;
            if sent > stall {
                until = stall + self.stall.0 + r.even() * (self.stall.1 - self.stall.0);
                stall += 300.0 + every(self.stall_every_s, &mut r);
            }
            let triangle = 1.0 - (t / 10_000.0 % 2.0 - 1.0).abs();
            let way = self.way + r.even() * self.even + r.tail(self.tail) + self.queue * (2.0 * triangle - 1.0).max(0.0);
            // One connection: nothing overtakes.
            last = (sent + way).max(until).max(last);
            let (n, parts) = self.chunk;
            for i in 0..parts {
                let samples = n / parts + usize::from(i < n % parts);
                frames.push(Frame { recorded: t, arrives: last, samples });
                t += samples as f64 / 48.0;
            }
        }
        frames
    }

    fn play(self) -> Played {
        let frames = self.frames();
        let fastest = frames.iter().map(|f| f.arrives - f.recorded).fold(f64::INFINITY, f64::min);
        let mut jb = JitterBuffer::new(48_000, 2, JitterParams::default());
        let mut r = Rng(77);
        let mut out = [0f32; 960];
        let (mut next, mut last, mut click) = (0, 0f32, 0f32);
        let mut delays = vec![];
        let mut samples = vec![];
        for tick in 0..SECONDS * 100 - 50 {
            let now = 3.0 + tick as f64 * 10.0 * (1.0 + self.ppm * 1e-6) + r.even() * 0.6;
            while let Some(f) = frames.get(next).filter(|f| f.arrives <= now) {
                samples.clear();
                samples.extend((0..f.samples).flat_map(|i| {
                    let t = f.recorded + i as f64 / 48.0;
                    let s = (0.3 * (t * 1.382).sin() + 0.2 * (t * 2.08).sin()) as f32;
                    [s, -s]
                }));
                jb.push_samples(next as u32, (f.recorded * 1000.0) as u64, &samples, (f.arrives * 1000.0) as u64);
                next += 1;
            }
            let ts = jb.next_play_ts_us();
            jb.pull(&mut out, (now * 1000.0) as u64);
            // (It begins with some to spare.)
            if let (true, Some(ts), true) = (jb.is_playing(), ts, now > 20_000.0) {
                delays.push(now - ts as f64 / 1000.0 - fastest);
            }
            for s in out.iter().step_by(2) {
                click = click.max((s - last).abs());
                last = *s;
            }
        }
        delays.sort_by(f64::total_cmp);
        let p = Played { stats: jb.stats, median: delays[delays.len() / 2], most: delays[delays.len() * 99 / 100], click };
        let s = &p.stats;
        println!(
            "{:17} gaps {:3}, {:5.0} ms silent, {:5.0} ms bridged; delay {:3.0} ms, 99 % below {:3.0}; dropped {}, shortened {}, stretched {}, pauses {}; step {:.3}",
            self.name, s.underruns, s.underrun_ms, s.bridged_ms, p.median, p.most, s.trims, s.shortened, s.stretched, s.pauses, p.click
        );
        p
    }
}

/// All at once.
fn play<const N: usize>(nets: [Net; N]) -> [(Net, Played); N] {
    nets.map(|n| (n, std::thread::spawn(move || n.play()))).map(|(n, t)| (n, t.join().unwrap()))
}

struct Played {
    stats: JitterStats,
    /// From the earliest moment that sound could have arrived to its playing (ms).
    median: f64,
    most: f64,
    /// The largest step between two samples; the sound's own is 0.018.
    click: f32,
}

#[test]
fn networks_wired() {
    for (net, p) in play([WIRED, Net { name: "slow sound clock", ppm: 300.0, ..WIRED }, Net { name: "fast sound clock", ppm: -300.0, ..WIRED }, MAC]) {
        assert_eq!((p.stats.underruns, p.stats.trims, p.stats.shortened, p.stats.stretched), (0, 0, 0, 0), "{}", net.name);
        assert!(p.most < if net.chunk.0 == 480 { 26.0 } else { 45.0 } && p.click < 0.02, "{}", net.name);
    }
}

#[test]
fn networks_with_stalls() {
    for ((net, p), most) in play([WIFI, SESSION, DISTANT]).into_iter().zip([90.0, 135.0, 125.0]) {
        assert_eq!((p.stats.underrun_ms, p.stats.trims), (0.0, 0), "{}: not a moment of silence", net.name);
        assert!(p.stats.underruns <= 5 && p.stats.bridged_ms < 250.0, "{}", net.name);
        assert!(p.most < most && p.click < 0.02, "{}: with the picture", net.name);
    }
}

#[test]
fn networks_that_are_really_bad() {
    let [(_, p), (_, congested)] = play([MOBILE, CONGESTED]);
    assert!(p.stats.underrun_ms < 100.0 && p.stats.bridged_ms < 1500.0 && p.most < 230.0 && p.click < 0.03);
    // The picture stands in the same queue of up to 250 ms.
    let p = congested;
    assert!(p.stats.underrun_ms < 50.0 && p.stats.bridged_ms < 1000.0 && p.most < 330.0 && p.click < 0.03);
}

#[test]
fn networks_dont_get_the_blame_for_pauses() {
    let p = RESIZED.play();
    assert_eq!((p.stats.underruns, p.stats.pauses), (0, 9));
    assert!(p.most < 45.0);
}

import Foundation

// The Mac viewer's jitter buffer (docs/PROTOCOL.md §3.2, "Playback"): the same rules and numbers as the
// Windows and Linux viewers' (windows/src/audio.rs, which explains them), always in stereo.
// Tests/GlideHostTests/SoundNetworkTests.swift plays both the same made-up networks.

/// How late frames arrive, compared with the fastest ones.
struct Lateness {
    /// Seconds that decide what "on time" is, and that lateness is remembered for.
    static let baseS = 30, memoryS = 300
    /// All lateness of the last seconds is covered, but of the whole memory not the worst two seconds:
    /// something that rare is better bridged than paid for all the time.
    static let recentS = 10
    /// The lateness assumed for the first seconds.
    static let firstLateMs = 20.0, learnS = 2
    /// Not lateness any more: this Mac slept, or the times are nonsense.
    static let absurdMs = 2000.0

    /// Per second: the least that arrival minus recording was (ms; the clocks' difference is in it), and how
    /// late the latest frame was. Rings.
    private var least = [Double](repeating: .infinity, count: baseS)
    private var late = [Double](repeating: 0, count: memoryS)
    /// The second these are at, and the first one.
    private var second: Int?
    private var first = 0
    /// Arrival minus recording of a frame that is on time.
    private(set) var onTime = Double.infinity
    /// How much lateness to plan for (ms).
    private(set) var plan = 0.0

    mutating func arrived(captureUs: UInt64, nowUs: UInt64) {
        let took = Self.ms(from: captureUs, to: nowUs)
        let now = Int(nowUs / 1_000_000)
        if let s = second, now < s || (onTime.isFinite && abs(took - onTime) > Self.absurdMs) { self = Lateness() }
        let next = now != second
        if next {
            if second == nil { (first, second) = (now, now - 1) }
            for s in max(second! + 1, now - Self.memoryS + 1)...now {
                least[Self.at(s, Self.baseS)] = .infinity
                late[Self.at(s, Self.memoryS)] = 0
            }
            second = now
        }
        let b = Self.at(now, Self.baseS), m = Self.at(now, Self.memoryS)
        let faster = took < least[b]
        least[b] = min(least[b], took)
        if faster || next {
            let new = least.reduce(.infinity, min)
            // The way here has become longer for good: what counted as late for that is on time now.
            let longer = new - onTime
            if onTime.isFinite, longer > 5 {
                for i in late.indices { late[i] = max(late[i] - longer, 0) }
            }
            onTime = new
        }
        let worse = took - onTime > late[m]
        late[m] = max(late[m], took - onTime)
        if worse || next { plan = toPlanFor(now) }
    }

    private func toPlanFor(_ now: Int) -> Double {
        // The three worst seconds.
        var a = 0.0, b = 0.0, c = 0.0
        for l in late where l > c {
            if l > a { (a, b, c) = (l, a, b) } else if l > b { (b, c) = (l, b) } else { c = l }
        }
        var known = c
        for s in (now - Self.recentS + 1)...now { known = max(known, late[Self.at(s, Self.memoryS)]) }
        return now - first < Self.learnS ? max(known, Self.firstLateMs) : known
    }

    /// How late even the fastest frames of the last two seconds were: a queue on the way, which the picture
    /// stands in too.
    var queue: Double {
        guard let s = second else { return 0 }
        let l = min(least[Self.at(s, Self.baseS)], least[Self.at(s - 1, Self.baseS)])
        return l.isFinite ? max(l - onTime, 0) : 0
    }

    private static func at(_ s: Int, _ n: Int) -> Int { (s % n + n) % n }

    static func ms(from: UInt64, to: UInt64) -> Double { (to >= from ? Double(to - from) : -Double(from - to)) / 1000 }
}

/// Evens out when sound arrives and when the output device wants it:
/// - A sample plays as long after its recording as covers the lateness of the last minutes, what the device
///   takes at once and a few ms to spare; at most 160 ms, so that sound and picture stay together.
/// - While the delay is near that plan, the output is exactly what came. Further away it plays up to 0.5 %
///   faster or slower; much further, a few ms are repeated or left out where the waveform fits.
/// - If nothing is left, the last few ms repeat, more and more quietly, for up to 70 ms.
/// - Hosts send nothing while nothing plays. That is a pause, not a gap: the recording times jump and no
///   number is missing.
///
/// Untrusted input: frames longer than 100 ms are refused, times saturate, and never more than 500 ms are
/// kept. `pull` runs on the audio thread: it allocates nothing.
public final class JitterBuffer {
    public static let maxRate: UInt32 = 192_000
    /// The longest frame accepted.
    public static let maxFrameMs = 100.0
    /// More than this is never kept.
    static let holdMs = 500.0
    /// Never planned for more.
    static let maxDelayMs = 160.0
    /// Kept on top of what the lateness and the device need. Includes `spliceMs`, which stays in the buffer
    /// to bridge a gap from, and `bandLowMs`.
    static let marginMs = 8.0
    /// Bit-exact while the delay is no further than this below and above the plan.
    static let bandLowMs = 2.5, bandHighMs = 6.0
    /// How much faster or slower just outside of that, and `fastAtMs` away from the plan.
    static let slow = 0.002, fast = 0.005, fastAtMs = 40.0
    /// Up to here sound doesn't seem late to anybody: nothing is left out for it.
    static let inStepMs = 100.0
    /// This far over the plan, sound is dropped at once.
    static let dropMs = 200.0
    static let fadeMs = 3.0
    /// The crossfade where a few ms are repeated or left out, and how many ms that can be.
    static let spliceMs = 4.0, lagMs = (least: 2.5, most: 15.0)
    static let spliceEveryUs: UInt64 = 100_000
    /// A gap is bridged at full volume for the first part of this, fading to silence at the end of it.
    static let bridgeFullMs = 15.0, bridgeMs = 70.0
    /// Recording times that jump by more than this after a gap, with no frame missing: the source had stopped.
    static let pauseUs: UInt64 = 20_000

    public struct Stats: Equatable, Sendable {
        /// Samples per channel.
        public var framesIn = 0, framesOut = 0, trimmedFrames = 0, correctedFrames = 0
        /// Times there was nothing left because sound was late, and what of that was silent or bridged (ms).
        public var underruns = 0, underrunMs = 0.0, bridgedMs = 0.0
        /// Times there was nothing left because the host sent nothing, and for how long.
        public var pauses = 0, pauseMs = 0.0
        /// Times old sound was dropped, and times a few ms were left out or repeated to correct the delay.
        public var trims = 0, shortened = 0, stretched = 0
        /// AudioFrames missing by their numbers (dropped by the host).
        public var lostPackets = 0
        public var malformed = 0
    }

    /// Why there is nothing to play.
    private enum Dry: Equatable {
        /// There is, or the stream hasn't begun.
        case no
        /// Nothing has arrived since; ms so far.
        case unexplained(silent: Double, bridged: Double)
        case late, pause
    }

    public private(set) var rate: UInt32 = 0
    public private(set) var stats = Stats()
    public private(set) var isPlaying = false
    /// From the arrival of a frame that is on time to its playing (ms), smoothed (see `targetMs`).
    public private(set) var delayMs = 0.0

    /// A ring of stereo frames; its size is a power of two. `head` is the oldest one.
    private var ring = UnsafeMutablePointer<Float>.allocate(capacity: 0)
    private var mask = 0
    private var head = 0
    private var count = 0
    /// Where to read next, in frames from `head`. A bit of what has been played stays in front of it, to repeat.
    private var pos = 0.0
    private var lateness = Lateness()
    /// The most the device asked for at once (frames), in this second and the one before.
    private var asked = (now: 0, before: 0)
    private var askedSinceUs: UInt64 = 0
    /// +1 = playing faster, -1 = slower, by `deviation`.
    private var correcting = 0.0
    private var deviation = slow
    /// Back at the plan: resample until the read position is a whole frame, so that becoming exact again is
    /// no jump.
    private var settling = false
    private var fadeLeft = 0
    /// A finished sound too short to bridge. Play through its last sample, even
    /// if the device takes several callbacks to do so.
    private var shortFade = 0
    private var nextSeq: UInt32?
    /// A new AudioConfig in the same format: its first frames may repeat what is here already.
    private var joining = false
    /// Number and recording time of the first sample of each AudioFrame: a ring too. If ever so many tiny
    /// frames fill it, the times go on from the last one in it.
    private static let markerCount = 1024
    private let markers = UnsafeMutablePointer<(at: Int, us: UInt64)>.allocate(capacity: markerCount)
    private var markerHead = 0
    private var markerCount = 0
    /// The numbers of the first sample in `ring` and of the one after the last.
    private var front = 0
    private var end = 0
    /// Recording time just past the last sample.
    private var endUs: UInt64?
    private var lastPushUs: UInt64 = 0
    private var dry = Dry.no
    /// Frames played since a gap began that is being bridged, 0 = none, and where new sound begins then.
    private var bridge = 0
    private var bridgeEnd = 0
    private var gain: Float = 1
    private var nextSpliceUs: UInt64 = 0
    /// What would have played instead, and how many of its frames are still to blend out.
    private var old = UnsafeMutablePointer<Float>.allocate(capacity: 0)
    private var oldCount = 0
    private var oldLeft = 0
    private var mono = UnsafeMutablePointer<Float>.allocate(capacity: 0)

    public init() {
        markers.initialize(repeating: (0, 0), count: Self.markerCount)
        reset(rate: 48_000)
    }

    deinit {
        ring.deallocate()
        old.deallocate()
        mono.deallocate()
        markers.deallocate()
    }

    /// Starts afresh. What is known about the network stays.
    public func reset(rate new: UInt32) {
        let new = min(max(new, 1), Self.maxRate)
        if new != rate {
            rate = new
            var size = 1024
            while Double(size) < frames(Self.holdMs + 2 * Self.maxFrameMs + 2 * Self.lagMs.most) { size *= 2 }
            mask = size - 1
            let splice = Int(frames(Self.spliceMs)) + 1
            Self.makeRoom(&ring, size * 2)
            Self.makeRoom(&old, splice * 2)
            Self.makeRoom(&mono, Int(frames(Self.lagMs.most)) + splice)
        }
        (head, count, pos, front, end, endUs, markerHead, markerCount) = (0, 0, 0, 0, 0, nil, 0, 0)
        (isPlaying, correcting, settling, fadeLeft, oldLeft, bridge, gain) = (false, 0, false, 0, 0, 0, 1)
        shortFade = 0
        (nextSeq, joining) = (nil, false)
        if case .unexplained = dry { stats.underruns -= 1 }  // it ran dry because the old stream ended
        dry = .no
    }

    private static func makeRoom(_ p: inout UnsafeMutablePointer<Float>, _ n: Int) {
        p.deallocate()
        p = .allocate(capacity: n)
        p.initialize(repeating: 0, count: n)
    }

    /// A new AudioConfig: what is here still plays if the format is the same.
    public func newStream(rate new: UInt32) {
        guard new == rate else { return reset(rate: new) }
        nextSeq = nil
        joining = true
    }

    private func frames(_ ms: Double) -> Double { ms * Double(rate) / 1000 }
    private func ms(_ frames: Double) -> Double { frames * 1000 / Double(max(rate, 1)) }
    private func us(_ frames: Int) -> UInt64 { UInt64(frames) * 1_000_000 / UInt64(max(rate, 1)) }

    private var level: Double { Double(count) - pos }
    /// Sound that is here and hasn't been played.
    public var levelMs: Double { ms(level) }
    /// The plan: how long after a frame that is on time could arrive its sound plays.
    public var targetMs: Double {
        min(lateness.plan + ms(Double(max(asked.now, asked.before))) + Self.marginMs, Self.maxDelayMs + lateness.queue)
    }
    /// How long the queue on the way is that everything waits in; 0 if nothing has arrived for a while.
    public func queueMs(nowUs: UInt64) -> Double {
        nowUs < lastPushUs || nowUs - lastPushUs < 1_000_000 ? lateness.queue : 0
    }
    /// Current playback rate (1 = exactly what came).
    var ratio: Double { 1 + correcting * deviation }
    /// Times sound was late, leaving out one that can't be told from a pause yet.
    public var underruns: Int { quietMs == nil ? stats.underruns : stats.underruns - 1 }
    /// Nothing has arrived since the buffer ran dry, this long ago. The next frame tells whether the source
    /// stopped or sound is late.
    var quietMs: Double? { if case let .unexplained(silent, bridged) = dry { return silent + bridged } else { return nil } }

    /// Recording time (µs, the host's clock) of the next frame to be played, if known.
    var nextPlayUs: UInt64? {
        guard markerCount > 0 else { return nil }
        let at = Double(front) + pos
        var m = markers[markerHead]
        for i in 1..<max(markerCount, 1) {
            let next = markers[(markerHead + i) % Self.markerCount]
            if Double(next.at) > at { break }
            m = next
        }
        return Self.add(m.us, UInt64(max(at - Double(m.at), 0) * 1e6 / Double(rate)))
    }

    private static func add(_ a: UInt64, _ b: UInt64) -> UInt64 {
        let (sum, over) = a.addingReportingOverflow(b)
        return over ? .max : sum
    }

    /// The delay if the next frame played now.
    private func delay(at nowUs: UInt64) -> Double? {
        nextPlayUs.map { Lateness.ms(from: $0, to: nowUs) - lateness.onTime }
    }

    // MARK: From the network

    /// Counts a frame that couldn't be decoded.
    public func malformed() { stats.malformed += 1 }

    /// Adds one AudioFrame's samples (interleaved), arrived now. One channel plays on both sides; of more than
    /// two, the first two play. False = malformed.
    @discardableResult
    public func push(seq: UInt32, captureUs: UInt64, samples: UnsafeBufferPointer<Float>, channels: Int, nowUs: UInt64) -> Bool {
        guard channels > 0, samples.count % channels == 0, samples.count / channels <= Int(frames(Self.maxFrameMs).rounded(.up)) else {
            stats.malformed += 1
            return false
        }
        var lost = 0
        if let e = nextSeq, case let d = seq &- e, d < 1 << 31 { lost = Int(d) }  // an older number isn't a gap
        stats.lostPackets += lost
        nextSeq = seq &+ 1
        var starts = captureUs, skip = 0
        if joining, let e = endUs, e > starts {
            // The other encoding begins a little before the old one ends (§3.2).
            let again = (Double(e - starts) * Double(rate) / 1e6).rounded()
            if again > 0, again <= frames(Self.maxFrameMs) {
                skip = min(Int(again), samples.count / channels)
                starts = Self.add(starts, us(Int(again)))
            }
        }
        let n = samples.count / channels - skip
        guard n > 0 else { return true }
        joining = false
        blendEnd(samples, channels, skip)
        lateness.arrived(captureUs: captureUs, nowUs: nowUs)
        if case let .unexplained(silent, bridged) = dry {
            // The times jump too when a congested host drops frames; then numbers are missing.
            if lost == 0, let e = endUs, starts > Self.add(e, Self.pauseUs) {
                dry = .pause
                stats.underruns -= 1
                stats.pauses += 1
                stats.pauseMs += silent + bridged
            } else {
                dry = .late
                stats.underrunMs += silent
                stats.bridgedMs += bridged
            }
        }
        endUs = Self.add(starts, us(n))
        forgetPlayed()
        // (Both always fit: `holdMs` is kept below, and `reset` made room for a frame more.)
        guard count + n <= mask + 1 else { return true }
        for i in 0..<n {
            let to = ((head + count + i) & mask) * 2, from = (skip + i) * channels
            ring[to] = samples[from]
            ring[to + 1] = samples[from + (channels > 1 ? 1 : 0)]
        }
        if markerCount < Self.markerCount {
            markers[(markerHead + markerCount) % Self.markerCount] = (end, starts)
            markerCount += 1
        }
        count += n
        end += n
        shortFade = 0
        stats.framesIn += n
        lastPushUs = nowUs
        if levelMs > Self.holdMs { leaveOut(level - frames(targetMs)) }  // the device isn't pulling
        return true
    }

    /// Another codec goes on: what hasn't played yet of the sound that came in both, the last `n` frames here and
    /// the first `n` new ones, goes over from one to the other. Encoders shift low tones a little, so a hard
    /// change would click.
    private func blendEnd(_ new: UnsafeBufferPointer<Float>, _ channels: Int, _ n: Int) {
        let fade = min(n, Int(frames(Self.spliceMs)), Int(level) - 2)
        guard fade > 0 else { return }
        for i in 0..<fade {
            let g = Float(i + 1) / Float(fade + 1), to = ((head + count - fade + i) & mask) * 2, from = (n - fade + i) * channels
            ring[to] = ring[to] * (1 - g) + new[from] * g
            ring[to + 1] = ring[to + 1] * (1 - g) + new[from + (channels > 1 ? 1 : 0)] * g
        }
    }

    /// Drops what has been played, but for the bit that a gap is bridged with.
    private func forgetPlayed() {
        let n = Int(pos) - Int(frames(Self.lagMs.most)) - 2
        guard n > 0 else { return }
        head = (head + n) & mask
        count -= n
        pos -= Double(n)
        front += n
        while markerCount >= 2, markers[(markerHead + 1) % Self.markerCount].at <= front {
            markerHead = (markerHead + 1) % Self.markerCount
            markerCount -= 1
        }
    }

    /// Leaves out the oldest `frames`, with a crossfade if playing.
    private func leaveOut(_ frames: Double) {
        let n = min(frames, level - 1).rounded(.down)
        guard n >= 1 else { return }
        blendOut()
        pos = (pos + n).rounded(.down)
        delayMs -= ms(n)
        (correcting, settling) = (0, false)
        stats.trims += 1
        stats.trimmedFrames += Int(n)
    }

    /// Remembers what would play next: it blends into what plays instead.
    private func blendOut() {
        (oldCount, oldLeft) = (0, 0)
        guard isPlaying else { return }
        let at = Int(pos)
        oldCount = min(Int(frames(Self.spliceMs)), count - at)
        oldLeft = oldCount
        for i in 0..<oldCount {
            let f = ((head + at + i) & mask) * 2
            old[i * 2] = ring[f]
            old[i * 2 + 1] = ring[f + 1]
        }
    }

    // MARK: To the device (the audio thread)

    /// How many frames to go back or forward, at most `most`, so that the sound fits together best, and how
    /// well it does (1 = perfectly).
    private func bestLag(back: Bool, most: Double) -> (lag: Int, fit: Float)? {
        let splice = Int(frames(Self.spliceMs)), lo = Int(frames(Self.lagMs.least)), hi = Int(min(most, frames(Self.lagMs.most)))
        let from = back ? Int(pos) - hi : Int(pos)
        guard from >= 0, lo > 0, hi >= lo, from + hi + splice <= count else { return nil }
        for i in 0..<(hi + splice) {
            let f = ((head + from + i) & mask) * 2
            mono[i] = ring[f] + ring[f + 1]
        }
        // The longest of equally good ones: fewer splices.
        func best(_ from: Int, _ to: Int, step: Int) -> (lag: Int, fit: Float) {
            var found = (lag: hi, fit: -Float.greatestFiniteMagnitude), lag = from
            while lag >= to {
                let here = back ? hi : 0, there = back ? hi - lag : lag
                var same: Float = 1e-9, a: Float = 1e-9, b: Float = 1e-9, i = 0
                while i < splice {
                    let x = mono[here + i], y = mono[there + i]
                    (same, a, b) = (same + x * y, a + x * x, b + y * y)
                    i += step
                }
                let fit = same / (a * b).squareRoot()
                if fit > found.fit + 1e-4 { found = (lag, fit) }
                lag -= step
            }
            return found
        }
        let step = max(Int(rate) / 12_000, 1), near = best(hi, lo, step: step).lag
        return best(min(near + step, hi), max(near - step, lo), step: 1)
    }

    /// Repeats a few ms (`back`) or leaves them out, if they fit at least this well.
    private func splice(back: Bool, mostMs: Double, fit: Float) -> Bool {
        guard let b = bestLag(back: back, most: frames(mostMs)), b.fit >= fit else { return false }
        blendOut()
        let by = Double(back ? -b.lag : b.lag)
        pos += by
        delayMs -= ms(by)
        return true
    }

    /// Fills `out` with `n` stereo frames, which are about to go to the device.
    public func pull(_ out: UnsafeMutablePointer<Float>, frames n: Int, nowUs: UInt64) {
        guard n > 0 else { return }
        if nowUs >= askedSinceUs, nowUs - askedSinceUs >= 1_000_000 { (asked, askedSinceUs) = ((0, asked.now), nowUs) }
        asked.now = max(asked.now, n)
        let target = targetMs
        guard isPlaying || start(target, nowUs) else {
            countGap(n, bridged: false)
            out.update(repeating: 0, count: n * 2)
            return
        }
        if shortFade == 0 { steer(target, n, nowUs) }
        var done = 0
        while done < n {
            done += play(out + done * 2, n - done)
            if done < n, !bridgeGap() {
                isPlaying = false
                countGap(n - done, bridged: false)
                (out + done * 2).update(repeating: 0, count: (n - done) * 2)
                return
            }
        }
    }

    /// Whether it's time for what is here.
    private func start(_ target: Double, _ nowUs: UInt64) -> Bool {
        guard level >= 1, let delay = delay(at: nowUs) else { return false }
        let need = ms(Double(asked.now)) + Self.marginMs
        // Less than the device wants may be all there is of a short sound.
        let all = nowUs >= lastPushUs && nowUs - lastPushUs >= 50_000
        guard (delay + 0.05 >= target && (all || levelMs >= need)) || levelMs >= Self.holdMs / 2 else { return false }
        if all, delay > target + 500 {
            // Too old to make sense now.
            stats.trims += 1
            stats.trimmedFrames += Int(level)
            pos = Double(count)
            return false
        }
        delayMs = delay
        pos = pos.rounded(.down)
        fadeLeft = Int(frames(Self.fadeMs))
        if all, level < frames(Self.lagMs.most + Self.spliceMs) {
            // Reserving the usual splice would cut off the end, or the entire sound.
            shortFade = max(1, min(fadeLeft, Int(level) / 2))
            fadeLeft = shortFade
        } else if delay > target + 20 {
            leaveOut(min(frames(delay - target), level - frames(need)))
        }
        isPlaying = true
        (oldLeft, correcting, settling, bridge, gain) = (0, 0, false, 0, 1)
        // (A leftover played after running dry doesn't tell why it ran dry.)
        if quietMs == nil { dry = .no }
        return true
    }

    /// Keeps the delay at the plan.
    private func steer(_ target: Double, _ n: Int, _ nowUs: UInt64) {
        guard let delay = delay(at: nowUs) else { return }
        if bridge > 0 { delayMs = delay }
        // Smoothed over a second.
        delayMs += min(ms(Double(n)) / 1000, 1) * (delay - delayMs)
        if min(delayMs, delay) > target + Self.dropMs { return leaveOut(frames(delay - target)) }
        if nowUs >= nextSpliceUs, oldLeft == 0, bridge == 0 {
            let missing = target - max(delayMs, delay), behind = min(delayMs, delay) - max(target, Self.inStepMs)
            // Where it doesn't fit (a drum, a hiss), a little later.
            if missing > 12, splice(back: true, mostMs: missing, fit: 0.5) {
                stats.stretched += 1
                nextSpliceUs = Self.add(nowUs, Self.spliceEveryUs)
            } else if behind > 5, levelMs > 40, splice(back: false, mostMs: behind, fit: 0.5) {
                stats.shortened += 1
                nextSpliceUs = Self.add(nowUs, Self.spliceEveryUs)
            }
        }
        let off = delayMs - target
        if correcting == 0 {
            correcting = off > Self.bandHighMs ? 1 : off < -Self.bandLowMs ? -1 : 0
        } else if off * correcting <= 0 {
            settling = true
        }
        let far = min(max((abs(off) - Self.bandHighMs) / (Self.fastAtMs - Self.bandHighMs), 0), 1)
        deviation = Self.slow + (settling ? 0 : far * (Self.fast - Self.slow))
    }

    /// Plays into `out` until it has `wanted` frames or only the bit is left that a gap is bridged with.
    /// Returns how many frames that were.
    private func play(_ out: UnsafeMutablePointer<Float>, _ wanted: Int) -> Int {
        let last = count - 1, stop = shortFade > 0 ? count : count - Int(frames(Self.spliceMs))
        let fade = shortFade > 0 ? Double(shortFade) : max(frames(Self.fadeMs), 1)
        let full = frames(Self.bridgeFullMs), whole = frames(Self.bridgeMs)
        var n = 0, counted = 0
        while n < wanted {
            let i = Int(pos)
            if i >= stop { break }
            if bridge > 0, front + i >= bridgeEnd {
                // Across: this has just arrived.
                countGap(n - counted, bridged: true)
                counted = n
                bridge = 0
                dry = .no
            }
            let t = Float(pos - Double(i)), p1 = ((head + i) & mask) * 2
            var l = ring[p1], r = ring[p1 + 1]
            if t != 0 {
                let p0 = ((head + max(i - 1, 0)) & mask) * 2, p2 = ((head + min(i + 1, last)) & mask) * 2, p3 = ((head + min(i + 2, last)) & mask) * 2
                l = Self.cubic(ring[p0], l, ring[p2], ring[p3], t)
                r = Self.cubic(ring[p0 + 1], r, ring[p2 + 1], ring[p3 + 1], t)
            }
            if oldLeft > 0 {
                let k = oldCount - oldLeft, g = Float(k + 1) / Float(oldCount + 1)
                l = old[k * 2] * (1 - g) + l * g
                r = old[k * 2 + 1] * (1 - g) + r * g
                oldLeft -= 1
            }
            var volume: Float = 1
            if fadeLeft > 0 {
                volume = 1 - Float(fadeLeft - 1) / Float(fade)
                fadeLeft -= 1
            }
            if count - i < shortFade { volume = Float(count - i) / Float(shortFade) }
            if bridge > 0 {
                gain = 1 - Float(min(max((Double(bridge) - full) / (whole - full), 0), 1))
                bridge += 1
            } else if gain < 1 {
                gain = min(gain + 1 / Float(fade), 1)
            }
            if gain < 1 { volume *= gain }
            out[n * 2] = volume == 1 ? l : l * volume
            out[n * 2 + 1] = volume == 1 ? r : r * volume
            pos += ratio
            n += 1
            if correcting != 0 {
                stats.correctedFrames += 1
                if settling, abs(pos - pos.rounded()) < deviation * 1.5 {
                    pos = pos.rounded()
                    (correcting, settling) = (0, false)
                }
            }
        }
        stats.framesOut += n
        if bridge > 0 { countGap(n - counted, bridged: true) }
        return n
    }

    /// Nothing is left but the last bit: goes back to repeat what has just been played. False if that has gone
    /// on for long enough.
    private func bridgeGap() -> Bool {
        if bridge == 0 {
            bridge = 1
            dry = .unexplained(silent: 0, bridged: 0)
            stats.underruns += 1
        }
        bridgeEnd = end - Int(frames(Self.spliceMs))
        if Double(bridge) < frames(Self.bridgeMs), splice(back: true, mostMs: Self.lagMs.most, fit: -.greatestFiniteMagnitude) { return true }
        pos = Double(count)
        return false
    }

    /// `n` frames of a gap have been played.
    private func countGap(_ n: Int, bridged: Bool) {
        let t = ms(Double(n))
        switch dry {
        case .no: break
        case let .unexplained(s, b): dry = bridged ? .unexplained(silent: s, bridged: b + t) : .unexplained(silent: s + t, bridged: b)
        case .late: if bridged { stats.bridgedMs += t } else { stats.underrunMs += t }
        case .pause: stats.pauseMs += t
        }
    }

    /// Catmull-Rom between `p1` (t = 0) and `p2` (t = 1).
    static func cubic(_ p0: Float, _ p1: Float, _ p2: Float, _ p3: Float, _ t: Float) -> Float {
        let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3
        let b = p0 - 2.5 * p1 + 2 * p2 - 0.5 * p3
        let c = -0.5 * p0 + 0.5 * p2
        return ((a * t + b) * t + c) * t + p1
    }
}

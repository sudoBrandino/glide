import Foundation

// The Mac viewer's side of sound (docs/PROTOCOL.md §3.2) without the output device, which
// Sources/glide-host/Viewer/SoundPlayer.swift runs. Neither class locks: the player does.

/// Evens out when sound arrives and when the output device wants it. The same rules and numbers as
/// the Windows viewer's (windows/src/audio.rs), always in stereo:
/// - It collects 30 ms before it plays, and holds that level against clock drift by resampling very
///   slightly, only while it is more than 8 ms off.
/// - When it runs dry it fades out, and collects 10 ms more from then on (at most 120 ms); every 20 s
///   without that give 5 ms back. If the other computer had merely stopped playing, nothing changes.
/// - It never holds more than 60 ms above its target: the oldest sound goes, with a crossfade.
///
/// `pull` runs on the audio thread, so nothing here allocates after `init`.
public final class JitterBuffer {
    public static let maxRate: UInt32 = 192_000
    static let targetMs = 30.0, maxTargetMs = 120.0, underrunStepMs = 10.0
    static let decayAfterS = 20.0, decayStepMs = 5.0
    /// Resampling starts this far off, at `minDeviation`, and reaches `maxDeviation` at `fastAtMs`.
    static let deadbandMs = 8.0, minDeviation = 0.002, maxDeviation = 0.015, fastAtMs = 40.0
    static let excessMs = 60.0, fadeMs = 3.0, smoothingS = 1.0
    /// Less than the target, but nothing more came for this long: play it anyway. Much later: drop it.
    static let idleMs = 50.0, staleMs = 500.0
    /// The longest frame accepted (hosts send 10 ms).
    static let maxFrameMs = 100.0
    /// A jump in capture times of more than this means that the other computer had stopped playing.
    static let pauseUs: UInt64 = 20_000

    public struct Stats: Equatable, Sendable {
        /// Samples per channel.
        public var framesIn = 0, framesOut = 0, trimmedFrames = 0, staleFrames = 0, correctedFrames = 0
        public var underruns = 0, pauses = 0, trims = 0, lostPackets = 0, malformed = 0
    }

    public private(set) var rate: UInt32 = 0
    public private(set) var stats = Stats()
    public private(set) var isPlaying = false

    /// A ring of stereo frames.
    private let ring: UnsafeMutablePointer<Float>
    private let capacity: Int
    private var head = 0
    private var count = 0
    /// The last frame played: the left neighbour for the interpolation.
    private var before: (Float, Float) = (0, 0)
    /// Read position between `head` and the frame after it.
    private var pos = 0.0
    /// In frames, as are `level` and `smoothed`.
    private var target = 0.0
    private var smoothed = 0.0
    /// +1 plays faster, -1 slower, 0 as it came.
    private var correcting = 0.0
    private var deviation = JitterBuffer.minDeviation
    /// Back at the target: go on until `pos` is on a whole frame, so that stopping never clicks.
    private var settling = false
    private var fadeIn = 0
    /// What would have played without a trim, faded out over what plays instead.
    private let old: UnsafeMutablePointer<Float>
    private var oldCount = 0
    private var oldLeft = 0
    private var nextSeq: UInt32?
    private var endUs: UInt64?
    private var sinceChange = 0
    /// What the last underrun added to the target, until the next frame says whether it was one.
    private var pendingStep: Double?
    /// Frames pulled since the last push.
    private var idle = 0

    public init() {
        capacity = Int((Self.maxTargetMs + Self.excessMs + Self.maxFrameMs) * Double(Self.maxRate) / 1000) + 2
        ring = .allocate(capacity: capacity * 2)
        ring.initialize(repeating: 0, count: capacity * 2)
        let fade = Int(Self.fadeMs * Double(Self.maxRate) / 1000) + 1
        old = .allocate(capacity: fade * 2)
        old.initialize(repeating: 0, count: fade * 2)
        reset(rate: 48_000)
    }

    deinit {
        ring.deallocate()
        old.deallocate()
    }

    private func frames(_ ms: Double) -> Double { ms * Double(rate) / 1000 }
    private var level: Double { Double(count) - pos }
    public var levelMs: Double { rate == 0 ? 0 : level * 1000 / Double(rate) }
    public var targetMs: Double { rate == 0 ? 0 : target * 1000 / Double(rate) }

    /// Starts a new stream. What was learned about the connection stays, unless the rate changes.
    public func reset(rate new: UInt32) {
        if new != rate {
            rate = min(max(new, 1), Self.maxRate)
            target = frames(Self.targetMs)
        }
        if pendingStep != nil { stats.underruns -= 1 }  // it ran dry because the old stream ended
        pendingStep = nil
        (head, count, pos, before) = (0, 0, 0, (0, 0))
        (isPlaying, smoothed, correcting, settling, fadeIn, oldLeft) = (false, 0, 0, false, 0, 0)
        (nextSeq, endUs, sinceChange, idle) = (nil, nil, 0, 0)
    }

    /// Adds one AudioFrame: interleaved s16le. One channel plays on both sides; of more than two,
    /// the first two play. False = malformed.
    @discardableResult
    public func push(seq: UInt32, captureUs: UInt64, pcm: Data, channels: Int) -> Bool {
        guard channels > 0, pcm.count % (channels * 2) == 0, pcm.count / (channels * 2) <= Int(frames(Self.maxFrameMs).rounded(.up)) else {
            stats.malformed += 1
            return false
        }
        var lost = 0
        if let e = nextSeq, case let d = seq &- e, d < 1 << 31 { lost = Int(d) }
        stats.lostPackets += lost
        nextSeq = seq &+ 1
        let n = pcm.count / (channels * 2)
        guard n > 0, count + n <= capacity else { return true }
        if let step = pendingStep {
            pendingStep = nil
            // Under congestion the host drops frames, which makes the times jump too.
            if lost == 0, let e = endUs, captureUs > e, captureUs - e > Self.pauseUs {
                target -= step
                stats.underruns -= 1
                stats.pauses += 1
            }
        }
        let (end, over) = captureUs.addingReportingOverflow(UInt64(n) * 1_000_000 / UInt64(rate))
        endUs = over ? .max : end
        pcm.withUnsafeBytes { raw in
            func sample(_ i: Int) -> Float { Float(Int16(littleEndian: raw.loadUnaligned(fromByteOffset: i * 2, as: Int16.self))) / 32768 }
            for i in 0..<n {
                let at = (head + count + i) % capacity * 2
                ring[at] = sample(i * channels)
                ring[at + 1] = sample(i * channels + (channels > 1 ? 1 : 0))
            }
        }
        count += n
        stats.framesIn += n
        idle = 0
        if level > target + frames(Self.excessMs) { dropToTarget() }
        return true
    }

    /// Drops what piled up above the target, for example while the output device was starting.
    public func trimToTarget() {
        if level >= target + 1 { dropToTarget() }
    }

    private func dropToTarget() {
        let n = Int((level - target).rounded(.down))
        guard n > 0 else { return }
        if isPlaying {
            oldCount = min(Int(frames(Self.fadeMs).rounded(.up)), count)
            for i in 0..<oldCount {
                let at = (head + i) % capacity * 2
                old[i * 2] = ring[at]
                old[i * 2 + 1] = ring[at + 1]
            }
            oldLeft = oldCount
        }
        consume(n)
        pos = 0
        smoothed = Double(count)
        correcting = 0
        settling = false
        stats.trims += 1
        stats.trimmedFrames += n
    }

    private func consume(_ wanted: Int) {
        let n = min(wanted, count)
        guard n > 0 else { return }
        let last = (head + n - 1) % capacity * 2
        before = (ring[last], ring[last + 1])
        head = (head + n) % capacity
        count -= n
    }

    /// The deviation for a level `off` frames away from the target, in the direction being corrected.
    private func deviation(off: Double) -> Double {
        let lo = frames(Self.deadbandMs), hi = frames(Self.fastAtMs)
        return Self.minDeviation + min(max((off - lo) / (hi - lo), 0), 1) * (Self.maxDeviation - Self.minDeviation)
    }

    /// Fills `out` with `n` stereo frames: sound, or silence while collecting.
    public func pull(_ out: UnsafeMutablePointer<Float>, frames n: Int) {
        guard n > 0 else { return }
        let level = self.level, waited = Double(idle)
        idle += n
        if !isPlaying {
            let ready = level >= 1 && level + 0.5 >= target
            // The other computer went quiet before there was enough: don't keep it for the next sound.
            let tail = !ready && level >= 1 && waited >= frames(Self.idleMs)
            if tail && waited >= frames(Self.staleMs) {
                stats.staleFrames += count
                consume(count)
                pos = 0
            } else if ready || tail {
                isPlaying = true
                smoothed = ready ? level : target
                (correcting, settling, oldLeft, pos) = (0, false, 0, 0)
                fadeIn = Int(frames(Self.fadeMs))
            }
            guard isPlaying else {
                out.update(repeating: 0, count: n * 2)
                return
            }
        }

        smoothed += min(Double(n) / (Double(rate) * Self.smoothingS), 1) * (level - smoothed)
        let off = smoothed - target
        if correcting == 0, abs(off) > frames(Self.deadbandMs) {
            correcting = off > 0 ? 1 : -1
        } else if correcting != 0, off * correcting <= 0 {
            settling = true
        }
        // The smaller of the smoothed and the present error: a burst doesn't make it jump, and it
        // eases off near the target.
        deviation = correcting != 0 && !settling ? deviation(off: min(off * correcting, (level - target) * correcting)) : Self.minDeviation
        var step = 1 + correcting * deviation

        var made = 0
        while made < n {
            let i = Int(pos), t = Float(pos - Double(i))
            if t == 0 ? i >= count : i + 1 >= count { break }
            let p1 = (head + i) % capacity * 2
            if t == 0 {
                out[made * 2] = ring[p1]
                out[made * 2 + 1] = ring[p1 + 1]
            } else {
                let p2 = (head + i + 1) % capacity * 2, p3 = i + 2 < count ? (head + i + 2) % capacity * 2 : p2
                let p0 = i == 0 ? before : (ring[(head + i - 1) % capacity * 2], ring[(head + i - 1) % capacity * 2 + 1])
                out[made * 2] = Self.cubic(p0.0, ring[p1], ring[p2], ring[p3], t)
                out[made * 2 + 1] = Self.cubic(p0.1, ring[p1 + 1], ring[p2 + 1], ring[p3 + 1], t)
            }
            pos += step
            made += 1
            if step != 1 {
                stats.correctedFrames += 1
                let rest = pos - pos.rounded(.down)
                if settling, rest < deviation * 1.5 || rest > 1 - deviation * 1.5 {
                    pos = pos.rounded()
                    (correcting, settling, step) = (0, false, 1)
                }
            }
        }
        let whole = pos.rounded(.down)
        consume(Int(whole))
        pos -= whole

        if fadeIn > 0 {
            let total = Int(frames(Self.fadeMs)), k = min(made, fadeIn)
            for i in 0..<k { scale(out, i, Float(total - fadeIn + i + 1) / Float(total)) }
            fadeIn -= k
        }
        if oldLeft > 0 {
            let k = min(made, oldLeft)
            for i in 0..<k {
                let j = oldCount - oldLeft + i, g = Float(j + 1) / Float(oldCount + 1)
                out[i * 2] = old[j * 2] * (1 - g) + out[i * 2] * g
                out[i * 2 + 1] = old[j * 2 + 1] * (1 - g) + out[i * 2 + 1] * g
            }
            oldLeft -= k
        }
        stats.framesOut += made

        if made < n {
            let k = min(made, Int(frames(Self.fadeMs)))
            for i in 0..<k { scale(out, made - k + i, Float(k - i) / Float(k + 1)) }
            (out + made * 2).update(repeating: 0, count: (n - made) * 2)
            (isPlaying, correcting, settling, oldLeft, pos, sinceChange) = (false, 0, false, 0, 0, 0)
            // Dry again after playing a tail: the same interruption.
            if pendingStep == nil { stats.underruns += 1 }
            let raised = min(target + frames(Self.underrunStepMs), frames(Self.maxTargetMs))
            pendingStep = (pendingStep ?? 0) + raised - target
            target = raised
            return
        }
        sinceChange += n
        if target > frames(Self.targetMs), Double(sinceChange) >= Self.decayAfterS * Double(rate) {
            target = max(target - frames(Self.decayStepMs), frames(Self.targetMs))
            sinceChange = 0
        }
    }

    private func scale(_ out: UnsafeMutablePointer<Float>, _ i: Int, _ g: Float) {
        out[i * 2] *= g
        out[i * 2 + 1] *= g
    }

    /// Catmull-Rom between `p1` (t = 0) and `p2` (t = 1).
    static func cubic(_ p0: Float, _ p1: Float, _ p2: Float, _ p3: Float, _ t: Float) -> Float {
        let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3
        let b = p0 - 2.5 * p1 + 2 * p2 - 0.5 * p3
        let c = -0.5 * p0 + 0.5 * p2
        return ((a * t + b) * t + c) * t + p1
    }
}

/// One connection's sound: which frames count, and whether the output device is needed.
public final class ViewerSound {
    /// The device is let go after this long without anything but silence: while it runs, macOS
    /// doesn't let the Mac go to sleep.
    public static let quietUs: UInt64 = 30_000_000

    public let buffer = JitterBuffer()
    public private(set) var muted: Bool
    /// The other computer sends sound (nothing older than Glide 0.9.6 on a PC does).
    public private(set) var offered = false
    /// From an AudioConfig until muting. What is still on its way after unmuting belongs to the old
    /// stream: only the host's next AudioConfig starts the new one.
    private var accepting = false
    private var channels = 0
    private var heardUs: UInt64?

    public init(muted: Bool) { self.muted = muted }

    public func config(_ c: AudioConfig) {
        offered = c.codec == .pcmS16 && (1...8).contains(c.channels) && (8000...JitterBuffer.maxRate).contains(c.sampleRate)
        accepting = offered && !muted
        heardUs = nil
        channels = Int(c.channels)
        if offered { buffer.reset(rate: c.sampleRate) }
    }

    public func setMuted(_ on: Bool) {
        guard on != muted else { return }
        muted = on
        accepting = false
        heardUs = nil
        buffer.reset(rate: buffer.rate)
    }

    public func frame(seq: UInt32, captureUs: UInt64, pcm: Data, now: UInt64) {
        guard accepting else { return }
        let playing = outputRate(now: now) != nil
        if pcm.contains(where: { $0 != 0 }) {
            if !playing { buffer.reset(rate: buffer.rate) }
            heardUs = now
        } else if !playing {
            return
        }
        buffer.push(seq: seq, captureUs: captureUs, pcm: pcm, channels: channels)
    }

    /// The sample rate the output device has to run at now, or nil if it isn't needed.
    public func outputRate(now: UInt64) -> UInt32? {
        guard accepting, let h = heardUs, now < h + Self.quietUs else { return nil }
        return buffer.rate
    }
}

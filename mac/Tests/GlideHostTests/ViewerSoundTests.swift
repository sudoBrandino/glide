import Foundation
import GlideCore
import Testing

/// The PC's sound on the Mac (PROTOCOL.md §3.2). The same cases as the Windows viewer's
/// (windows/src/audio.rs).
@Suite struct ViewerSoundTests {
    static let rate = 48_000

    static func pcm(_ s: [Int16]) -> Data { s.withUnsafeBytes { Data($0) } }  // every Mac is little-endian

    /// 440 Hz at half amplitude on the left, upside down on the right.
    struct Sine {
        /// 11 periods, which are 1200 samples, twice: any start with 1200 more after it.
        static let table: [Int16] = (0..<2400).flatMap { n -> [Int16] in
            let s = Int16((sin(Double(n) * 2 * .pi * 440 / Double(rate)) * 0.5 * 32767).rounded())
            return [s, -s]
        }
        var n = 0
        mutating func next(_ frames: Int) -> [Int16] {
            var v: [Int16] = []
            v.reserveCapacity(frames * 2)
            var left = frames
            while left > 0 {
                let k = min(left, 1200), at = n % 1200 * 2
                v += Self.table[at ..< at + k * 2]
                n += k
                left -= k
            }
            return v
        }
    }

    /// A buffer with a sine going in and a device that takes 10 ms at a time.
    final class Rig {
        let b = JitterBuffer()
        var sine = Sine()
        var seq: UInt32 = 0
        func push(_ count: Int = 1, frames: Int = 480, at us: UInt64 = 0) {
            for i in 0..<count {
                b.push(seq: seq, captureUs: us + UInt64(i) * 10_000, pcm: pcm(sine.next(frames)), channels: 2)
                seq += 1
            }
        }
        @discardableResult func pull(_ count: Int = 1, frames: Int = 480) -> [Float] {
            var out = [Float](repeating: 9, count: frames * 2)
            for _ in 0..<count { out.withUnsafeMutableBufferPointer { b.pull($0.baseAddress!, frames: frames) } }
            return out
        }
    }

    static func near(_ a: Double, _ b: Double, _ by: Double = 1e-9) -> Bool { abs(a - b) <= by }

    @Test func collectsThenPlaysWhatCame() {
        let r = Rig()
        r.push(2)
        #expect(r.pull().allSatisfy { $0 == 0 } && !r.b.isPlaying)
        r.push()
        var got: [Float] = [], sent = Sine(), n = 0
        for _ in 0..<300 {
            got += r.pull()
            r.push()
            n += 480
        }
        #expect(r.b.stats.underruns == 0 && r.b.stats.correctedFrames == 0)
        let want = sent.next(n)
        let fade = 144 * 2
        #expect(zip(got, want).dropFirst(fade).allSatisfy { $0 == Float($1) / 32768 }, "exactly what was sent")
        #expect(zip(got, want).prefix(fade).allSatisfy { abs($0) <= abs(Float($1) / 32768) + 1e-6 }, "faded in")
        #expect(Self.near(r.b.levelMs, 30))
    }

    @Test func runningDryCollectsMoreAndGivesItBack() {
        let r = Rig()
        r.push(3)
        r.pull(3)
        #expect(r.b.stats.underruns == 0)
        #expect(r.pull().allSatisfy { $0 == 0 } && r.b.stats.underruns == 1 && !r.b.isPlaying && Self.near(r.b.targetMs, 40))
        r.push(3)
        #expect(r.pull().allSatisfy { $0 == 0 } && !r.b.isPlaying)
        r.push()
        r.pull()
        #expect(r.b.isPlaying)
        for _ in 0..<2100 { r.push(); r.pull() }
        #expect(r.b.stats.underruns == 1 && Self.near(r.b.targetMs, 35))
        for _ in 0..<6000 { r.push(); r.pull() }
        #expect(Self.near(r.b.targetMs, 30))
        for _ in 0..<30 {
            r.pull()
            r.push(20)
            while r.b.levelMs > 0 { r.pull() }
        }
        #expect(Self.near(r.b.targetMs, 120))
    }

    @Test func aPauseIsNotADropout() {
        let r = Rig()
        r.push(3)
        r.pull(4)
        #expect(r.b.stats.underruns == 1)
        r.push(3, at: 2_030_000)
        #expect(r.b.stats.underruns == 0 && r.b.stats.pauses == 1 && Self.near(r.b.targetMs, 30))
        r.pull()
        #expect(r.b.isPlaying)
        // Late, but the capture times go on.
        r.pull(3)
        r.push(4, at: 2_060_000)
        #expect(r.b.stats.underruns == 1 && r.b.stats.pauses == 1 && Self.near(r.b.targetMs, 40))
        // Frames the PC had to drop make the times jump too.
        r.pull(5)
        r.seq += 5
        r.push(1, at: 2_150_000)
        #expect(r.b.stats.underruns == 2 && r.b.stats.pauses == 1 && r.b.stats.lostPackets == 5)
    }

    @Test func neverHoldsMuchMoreThanItsTarget() {
        let r = Rig()
        for i in 0..<500 {
            r.push(at: UInt64(i) * 10_000)
            #expect(r.b.levelMs <= 90 + 1e-9)
        }
        #expect(r.b.stats.trims >= 1 && r.b.stats.framesIn - r.b.stats.trimmedFrames == Int((r.b.levelMs * 48).rounded()))
        r.b.trimToTarget()
        #expect(Self.near(r.b.levelMs, 30))

        // While playing, without a click.
        let q = Rig()
        q.push(3)
        var last = q.pull()[958]
        _ = q.sine.next(336)
        q.push(9)
        #expect(q.b.stats.trims == 1)
        var step: Float = 0
        for v in stride(from: 0, to: 960, by: 2).map({ [out = q.pull()] in out[$0] }) { step = max(step, abs(v - last)); last = v }
        #expect(step < 0.05)
    }

    @Test(arguments: [-1000.0, -300, 300, 1000]) func differentClocksDontClick(ppm: Double) {
        let r = Rig()
        var owed = 0.0, last: Float?, step: Float = 0, lo = Double.infinity, hi = 0.0
        for tick in 0..<20_000 {
            owed += 480 * (1 + ppm * 1e-6)
            let n = Int(owed)
            owed -= Double(n)
            r.push(frames: n)
            if tick > 500 { lo = min(lo, r.b.levelMs); hi = max(hi, r.b.levelMs) }
            let out = r.pull()
            guard tick > 500 else { continue }
            for i in stride(from: 0, to: 960, by: 2) {
                if let l = last { step = max(step, abs(out[i] - l)) }
                last = out[i]
            }
        }
        let s = r.b.stats
        #expect(s.underruns == 0 && s.trims == 0 && s.correctedFrames > 0)
        #expect(lo > 16 && hi < 44)
        #expect(step < 0.0288 * 1.01, "the steepest step of the sine itself")
        #expect(Double(s.correctedFrames) / Double(s.framesOut) < abs(ppm) * 1e-6 / 0.002 * 1.6 + 0.02, "untouched most of the time")
    }

    @Test func aShortSoundIsPlayedWithoutWaitingForMore() {
        let r = Rig()
        r.push(frames: 720)
        r.pull(5)
        #expect(!r.b.isPlaying)
        #expect(r.pull().contains { $0 != 0 })
        r.pull()
        #expect(r.b.stats.framesOut == 720 && r.b.stats.underruns == 1)
        r.push(3, at: 2_000_000)
        #expect(r.b.stats.underruns == 0 && r.b.stats.pauses == 1)

        let q = Rig()
        q.push()
        q.pull(frames: 48 * 40)
        q.pull(frames: 48 * 600)
        #expect(!q.b.isPlaying)
        q.pull()
        #expect(!q.b.isPlaying && q.b.stats.staleFrames == 480 && q.b.levelMs == 0, "too old to play")
    }

    @Test func badFramesAreRefused() {
        let b = JitterBuffer()
        #expect(!b.push(seq: 0, captureUs: 0, pcm: Data(count: 3), channels: 2))
        #expect(!b.push(seq: 0, captureUs: 0, pcm: Data(count: 4801 * 4), channels: 2))
        #expect(!b.push(seq: 0, captureUs: 0, pcm: Data(count: 4), channels: 0))
        #expect(b.stats.malformed == 3)
        #expect(b.push(seq: .max, captureUs: .max - 5, pcm: Data(count: 4800 * 4), channels: 2))
        #expect(b.push(seq: 0, captureUs: .max, pcm: Data(), channels: 2) && b.stats.lostPackets == 0)
        #expect(b.push(seq: 0, captureUs: 0, pcm: Self.pcm([1, 2]), channels: 2) && b.stats.lostPackets == 0, "an old number isn't a gap")
    }

    @Test func otherChannelCounts() {
        func first(_ samples: [Int16], _ channels: Int) -> [Float] {
            let b = JitterBuffer()
            b.push(seq: 0, captureUs: 0, pcm: Self.pcm(Array(repeating: samples, count: 1440).flatMap { $0 }), channels: channels)
            var out = [Float](repeating: 0, count: 960)
            out.withUnsafeMutableBufferPointer { b.pull($0.baseAddress!, frames: 480) }
            return Array(out.suffix(2))
        }
        #expect(first([16384], 1) == [0.5, 0.5])
        #expect(first([16384, -8192, 1, 2, 3, 4], 6) == [0.5, -0.25])
    }

    // MARK: When to play

    static let stereo = AudioConfig(codec: .pcmS16, sampleRate: 48_000, channels: 2, frameSamples: 480)
    static let loud = pcm([Int16](repeating: 1000, count: 960)), silent = Data(count: 1920)

    @Test func theOutputRunsOnlyWhileThereIsSomethingToHear() {
        let s = ViewerSound(muted: false)
        s.frame(seq: 0, captureUs: 0, pcm: Self.loud, now: 0)
        #expect(s.outputRate(now: 0) == nil && !s.offered, "nothing before the format")
        s.config(Self.stereo)
        #expect(s.offered && s.outputRate(now: 0) == nil)
        s.frame(seq: 0, captureUs: 0, pcm: Self.silent, now: 1000)
        #expect(s.outputRate(now: 1000) == nil && s.buffer.levelMs == 0)
        s.frame(seq: 1, captureUs: 10_000, pcm: Self.loud, now: 2000)
        #expect(s.outputRate(now: 2000) == 48_000 && Self.near(s.buffer.levelMs, 10))
        s.frame(seq: 2, captureUs: 20_000, pcm: Self.silent, now: 3000)
        #expect(Self.near(s.buffer.levelMs, 20), "a short silence is part of the sound")
        #expect(s.outputRate(now: 2000 + ViewerSound.quietUs) == nil, "lets the Mac sleep")
        s.frame(seq: 9000, captureUs: 0, pcm: Self.loud, now: 60_000_000)
        #expect(s.outputRate(now: 60_000_000) == 48_000 && Self.near(s.buffer.levelMs, 10) && s.buffer.stats.lostPackets == 0)
        s.config(.off)
        #expect(!s.offered && s.outputRate(now: 60_000_000) == nil)
        s.config(AudioConfig(codec: .pcmS16, sampleRate: 4_000_000, channels: 2, frameSamples: 480))
        #expect(!s.offered)
    }

    @Test func unmutingWaitsForTheNewStream() {
        let s = ViewerSound(muted: true)
        s.config(Self.stereo)
        s.frame(seq: 0, captureUs: 0, pcm: Self.loud, now: 0)
        #expect(s.offered && s.outputRate(now: 0) == nil && s.buffer.levelMs == 0)
        s.setMuted(false)
        s.frame(seq: 1, captureUs: 0, pcm: Self.loud, now: 0)
        #expect(s.outputRate(now: 0) == nil, "sent before the PC heard of it")
        s.config(Self.stereo)
        s.frame(seq: 2, captureUs: 0, pcm: Self.loud, now: 0)
        #expect(s.outputRate(now: 0) == 48_000)
        s.setMuted(true)
        #expect(s.outputRate(now: 0) == nil && s.buffer.levelMs == 0)
    }

    @Test func menuShortcutAndStats() {
        var m = SessionMenuState(computer: "PC", streaming: true)
        func mute() -> SessionMenuItem? {
            SessionMenu.build(m).first { if case .command(.toggleMute, _, _, _) = $0 { return true } else { return false } }
        }
        #expect(mute() == nil, "an older Glide sends no sound")
        m.muted = false
        m.control = false
        #expect(mute() == .command(.toggleMute, "Mute Sound"), "also in a view-only session")
        m.muted = true
        #expect(mute() == .command(.toggleMute, "Mute Sound", checked: true))
        #expect(SessionCommand.toggleMute.shortcut == .mute && ShortcutBindings.label(.mute) == "⌃⌥⇧A")

        var s = SessionStats(computer: "PC")
        s.video = VideoConfig(width: 1920, height: 1080, codec: .hevc, chroma: .yuv420, scale: 1)
        #expect(!s.lines.contains { $0.contains("sound") })
        s.sound = .playing(bufferMs: 31.6, dropouts: 2)
        #expect(s.lines.last == "sound 32 ms buffer   dropouts 2")
        s.sound = .muted
        #expect(s.lines.last == "sound muted (⌃⌥⇧A)")
    }

    @Test func mutingIsRemembered() throws {
        #expect(try !JSONDecoder().decode(ViewerConfig.self, from: Data("{}".utf8)).muteSound)
        let c = try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(ViewerConfig(muteSound: true)))
        #expect(c.muteSound)
    }
}

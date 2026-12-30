import Foundation
import Testing

@testable import GlideCore

/// What the other computer plays, on the Mac (PROTOCOL.md §3.2): the jitter buffer, with the same cases as the
/// Windows and Linux viewers' (windows/src/audio.rs), and when to play.
@Suite struct ViewerSoundTests {
    static func wave(_ n: Int) -> Float { Float(sin(Double(n) * 2 * .pi * 440 / 48_000) * 0.5) }

    /// A host and a device, 10 ms at a time, with the times they'd have on a perfect network. A sound of
    /// 440 Hz on the left, upside down on the right.
    final class Rig {
        let b = JitterBuffer()
        var seq: UInt32 = 0
        /// Frames recorded, and the time (ms).
        var n = 0, now = 10
        /// The left side.
        var heard: [Float] = []

        /// What was recorded from `at` ms on arrives now.
        func arrives(_ at: Int, _ frames: Int = 480) {
            let s = (n..<(n + frames)).flatMap { [wave($0), -wave($0)] }
            n += frames
            #expect(s.withUnsafeBufferPointer { b.push(seq: seq, captureUs: UInt64(at * 1000), samples: $0, channels: 2, nowUs: UInt64(now * 1000)) })
            seq += 1
        }
        @discardableResult func pulls() -> [Float] {
            var out = [Float](repeating: 9, count: 960)
            out.withUnsafeMutableBufferPointer { b.pull($0.baseAddress!, frames: 480, nowUs: UInt64(now * 1000 + 500)) }
            heard += stride(from: 0, to: 960, by: 2).map { out[$0] }
            now += 10
            return out
        }
        /// Both in step.
        func runs(_ times: Int) {
            for _ in 0..<times {
                arrives(now - 10)
                pulls()
            }
        }
        /// Nothing arrives.
        func waits(_ times: Int) { for _ in 0..<times { pulls() } }
        /// The largest step since the `from`th sample: 0.0288 is the steepest of the sound itself.
        func click(_ from: Int) -> Float { zip(heard[from...], heard[from...].dropFirst()).map { abs($1 - $0) }.max() ?? 0 }
    }

    // MARK: The jitter buffer

    @Test func playsExactlyWhatCameSoon() {
        let r = Rig()
        r.runs(2000)
        #expect(abs(r.b.targetMs - 18) < 0.1 && (14..<25).contains(r.b.delayMs))
        #expect(r.b.stats.underruns == 0 && r.b.ratio == 1)
        let corrected = r.b.stats.correctedFrames, at = r.heard.count, n = Int((Double(r.b.nextPlayUs!) * 0.048).rounded(.up))
        r.runs(500)
        #expect(r.b.stats.correctedFrames == corrected)
        #expect((0..<4800).allSatisfy { r.heard[at + $0] == Self.wave(n + $0) }, "exactly what was sent")
    }

    /// Late sound is covered before it costs anything the next time.
    @Test func learnsHowLateSoundCanBe() {
        let r = Rig()
        r.runs(1500)
        for round in 0..<5 {
            let from = r.now - 10
            r.waits(6)
            for i in 0..<6 { r.arrives(from + i * 10) }
            r.runs(1000)
            #expect(r.b.underruns <= 1 + round / 4)
        }
        #expect(abs(r.b.targetMs - 78) < 1)
        #expect(r.b.stats.underrunMs == 0 && r.b.stats.bridgedMs > 0 && r.click(4800) < 0.032, "the first one was bridged")
    }

    @Test func whatCountsAsLate() {
        var l = Lateness()
        // The clocks are an hour apart; every 10 ms from `from` to `to` (s), taking `took` ms.
        let hour: UInt64 = 3_600_000_000
        func run(_ from: UInt64, _ to: UInt64, _ took: UInt64) { for i in (from * 100)..<(to * 100) { l.arrived(captureUs: hour + i * 10_000, nowUs: i * 10_000 + took * 1000) } }
        func late(_ s: UInt64) { l.arrived(captureUs: hour + s * 1_000_000, nowUs: s * 1_000_000 + 85_000) }
        run(0, 1, 5)
        #expect(l.plan == Lateness.firstLateMs && l.queue == 0, "not known yet")
        run(1, 10, 5)
        #expect(l.plan == 0)
        // Late once: covered for ten seconds. Three times: for five minutes.
        late(10)
        #expect(l.plan == 80)
        run(11, 21, 5)
        #expect(l.plan == 0)
        for s: UInt64 in [21, 41, 61] {
            late(s)
            run(s + 1, s + 20, 5)
        }
        run(81, 309, 5)
        #expect(l.plan == 80)
        run(309, 400, 5)
        #expect(l.plan == 0)
        // A longer way is a queue at first, then simply the way.
        run(400, 410, 45)
        #expect(l.plan == 40 && l.queue == 40)
        run(410, 431, 45)
        #expect(l.plan == 0 && l.queue == 0)
        // This Mac slept for an hour.
        l.arrived(captureUs: hour + 431_000_000, nowUs: 431_000_000 + hour)
        #expect(l.plan == Lateness.firstLateMs && l.queue == 0)
    }

    /// Hosts send nothing while nothing plays.
    @Test func aPauseIsNotAGap() {
        let r = Rig()
        r.runs(1000)
        r.waits(200)
        #expect((r.b.quietMs ?? 0) > 1900 && r.b.underruns == 0)
        r.runs(100)
        #expect(r.b.underruns == 0 && r.b.stats.pauses == 1 && r.b.quietMs == nil && abs(r.b.stats.pauseMs - 2000) < 30)
        #expect(r.b.targetMs < 19 && r.b.isPlaying)
        // Numbers are missing: the host had to drop sound, it didn't stop.
        r.waits(5)
        r.seq += 5
        r.runs(20)
        #expect(r.b.underruns == 1 && r.b.stats.pauses == 1 && r.b.stats.lostPackets == 5)
        // Dry when a stream begins again: neither.
        r.waits(10)
        r.b.reset(rate: 48_000)
        #expect(r.b.underruns == 1 && r.b.stats.underruns == 1)
    }

    /// A long gap fades to silence, and what was missed is left out: sound stays with the picture.
    @Test func aLongGapEndsInSilenceAndCostsNoDelay() {
        let r = Rig()
        r.runs(1000)
        let from = r.now - 10, at = r.heard.count
        r.waits(50)
        #expect(r.heard[(at + 4320)...].allSatisfy { $0 == 0 } && r.click(at) < 0.032)
        for i in 0..<50 { r.arrives(from + i * 10) }
        r.runs(5)
        let s = r.b.stats
        #expect(s.underruns == 1 && (400..<450).contains(s.underrunMs) && (60..<75).contains(s.bridgedMs) && s.trims == 1)
        #expect(r.b.delayMs < 165)
        r.runs(3000)
        #expect(r.b.delayMs < 60 && r.b.underruns == 1)
    }

    @Test func neverKeepsMoreThanHalfASecond() {
        let r = Rig()
        for i in 0..<500 {
            r.arrives(i * 10)
            r.now += 10
            #expect(r.b.levelMs <= JitterBuffer.holdMs)
        }
        #expect(r.b.stats.framesIn - r.b.stats.trimmedFrames == Int((r.b.levelMs * 48).rounded()))
        // The output starts: what piled up isn't played.
        r.pulls()
        #expect(r.b.levelMs < 45)
    }

    @Test func aShortSoundIsPlayedWithoutWaitingForMore() {
        let r = Rig()
        r.arrives(0, 240)
        r.waits(9)
        #expect(r.b.stats.framesOut > 0 && r.heard.contains { $0 != 0 })
        // But not half a second later.
        let k = Rig()
        k.arrives(0, 240)
        k.now += 700
        #expect(k.pulls().allSatisfy { $0 == 0 } && k.b.levelMs == 0)
    }

    @Test func evenSoundsShorterThanTheCrossfadePlayToTheEnd() {
        for n in [1, 96, 192, 240, 480] {
            let b = JitterBuffer()
            let samples = [Float](repeating: 0.5, count: n)
            samples.withUnsafeBufferPointer { _ = b.push(seq: 0, captureUs: 0, samples: $0, channels: 1, nowUs: 10_000) }
            var out = [Float](repeating: 9, count: 640 * 2)
            out.withUnsafeMutableBufferPointer { p in
                for i in 0..<10 { b.pull(p.baseAddress! + i * 128, frames: 64, nowUs: 70_000 + UInt64(i) * 1333) }
            }
            #expect(b.stats.framesOut == n && b.levelMs == 0)
            #expect(out.prefix(n * 2).allSatisfy { $0 > 0 } && out.max() == 0.5)
            #expect(out.dropFirst(n * 2).allSatisfy { $0 == 0 })
        }
    }

    @Test func aNewStreamInTheSameFormatGoesOn() {
        let r = Rig()
        r.runs(1000)
        let at = r.heard.count, n = r.n
        r.b.newStream(rate: 48_000)
        // Its first frame repeats the last 6 ms.
        r.n -= 288
        r.seq = 5000
        r.arrives(r.now - 16, 480 + 288)
        #expect(r.n == n + 480)
        r.pulls()
        r.runs(20)
        #expect(r.b.stats.underruns == 0 && r.b.stats.lostPackets == 0 && r.click(at) < 0.0289)
        r.b.newStream(rate: 44_100)
        #expect(r.b.rate == 44_100 && r.b.levelMs == 0 && r.b.nextPlayUs == nil)
    }

    /// Encoders shift low tones: Apple's Opus by 11 degrees at 440 Hz, which is 3 samples.
    @Test func aNewStreamThatSoundsALittleDifferentDoesNotClick() {
        let r = Rig()
        r.runs(1000)
        let at = r.heard.count
        r.b.newStream(rate: 48_000)
        r.n = r.n - 288 + 3
        r.arrives(r.now - 16, 480 + 288)
        r.pulls()
        r.runs(20)
        #expect(r.b.stats.underruns == 0 && r.click(at) < 0.031, "\(r.click(at))")
    }

    @Test func brokenFramesAndNonsenseTimes() {
        let b = JitterBuffer()
        func push(_ seq: UInt32, _ us: UInt64, _ count: Int, _ channels: Int, _ now: UInt64) -> Bool {
            [Float](repeating: 0.1, count: count).withUnsafeBufferPointer { b.push(seq: seq, captureUs: us, samples: $0, channels: channels, nowUs: now) }
        }
        #expect(!push(0, 0, 3, 2, 0) && !push(0, 0, 9602, 2, 0) && !push(0, 0, 4, 0, 0) && b.stats.malformed == 3)
        var out = [Float](repeating: 9, count: 960)
        let cases: [(UInt32, UInt64, UInt64)] = [(10, 0, 0), (11, .max, 5), (15, 7, .max), (.max, .max, .max), (0, 0, 0), (1, .max - 5, 9)]
        for (seq, us, now) in cases {
            #expect(push(seq, us, 960, 2, now))
            out.withUnsafeMutableBufferPointer { b.pull($0.baseAddress!, frames: 480, nowUs: now) }
            #expect(out.allSatisfy { abs($0) <= 0.11 } && b.targetMs <= 160)
        }
        #expect(b.stats.lostPackets == 3, "an older number isn't a gap")
        #expect(push(2, 0, 0, 2, 0))
        // Frames of one sample: there are only so many markers.
        for i in 0..<30_000 { #expect(push(UInt32(3 + i), UInt64(i) * 21, 2, 2, UInt64(i) * 21)) }
        #expect(b.levelMs <= JitterBuffer.holdMs)
    }

    @Test func otherChannelCounts() {
        func first(_ samples: [Float], _ channels: Int) -> [Float] {
            let b = JitterBuffer()
            for i in 0..<4 {
                Array(repeating: samples, count: 480).flatMap { $0 }.withUnsafeBufferPointer { _ = b.push(seq: UInt32(i), captureUs: UInt64(i) * 10_000, samples: $0, channels: channels, nowUs: 0) }
            }
            var out = [Float](repeating: 0, count: 960)
            out.withUnsafeMutableBufferPointer { b.pull($0.baseAddress!, frames: 480, nowUs: 60_000) }
            return Array(out.suffix(2))
        }
        #expect(first([0.5], 1) == [0.5, 0.5])
        #expect(first([0.5, -0.25, 0.1, 0.2, 0.3, 0.4], 6) == [0.5, -0.25])
    }

    // MARK: When to play

    static let stereo = AudioConfig(codec: .pcmS16, sampleRate: 48_000, channels: 2, frameSamples: 480)
    static let loud = PCM16.data([Float](repeating: 0.1, count: 960)[...]), silent = Data(count: 1920)

    @Test func theOutputRunsOnlyWhileThereIsSomethingToHear() {
        let s = ViewerSound(muted: false)
        s.frame(seq: 0, captureUs: 0, data: Self.loud, now: 0)
        #expect(s.outputRate(now: 0) == nil && !s.offered, "nothing before the format")
        s.config(Self.stereo)
        #expect(s.offered && s.outputRate(now: 0) == nil)
        s.frame(seq: 0, captureUs: 0, data: Self.silent, now: 1000)
        #expect(s.outputRate(now: 1000) == nil && s.buffer.levelMs == 0)
        s.frame(seq: 1, captureUs: 10_000, data: Self.loud, now: 2000)
        #expect(s.outputRate(now: 2000) == 48_000 && s.buffer.levelMs == 10)
        s.frame(seq: 2, captureUs: 20_000, data: Self.silent, now: 3000)
        #expect(s.buffer.levelMs == 20, "a short silence is part of the sound")
        #expect(s.outputRate(now: 2000 + ViewerSound.quietUs) == nil, "lets the Mac sleep")
        s.frame(seq: 9000, captureUs: 0, data: Self.loud, now: 60_000_000)
        #expect(s.outputRate(now: 60_000_000) == 48_000 && s.buffer.levelMs == 10 && s.buffer.stats.lostPackets == 0)
        s.frame(seq: 9001, captureUs: 0, data: Data(count: 3), now: 60_000_000)
        #expect(s.buffer.stats.malformed == 1)
        s.config(.off)
        #expect(!s.offered && s.outputRate(now: 60_000_000) == nil)
        s.config(AudioConfig(codec: .pcmS16, sampleRate: 4_000_000, channels: 2, frameSamples: 480))
        #expect(!s.offered)
    }

    @Test func changingOutputPlaysOnlyLiveSoundWithoutAnotherConfig() {
        let s = ViewerSound(muted: false, outputEnabled: false)
        s.config(Self.stereo)
        func frame(_ seq: UInt32) {
            s.frame(seq: seq, captureUs: UInt64(seq) * 10_000, data: Self.loud, now: UInt64(seq) * 10_000)
        }
        frame(0)
        #expect(s.offered && s.outputRate(now: 0) == nil && s.buffer.levelMs == 0)
        s.setOutputEnabled(true)
        frame(1)
        #expect(s.outputRate(now: 10_000) == 48_000 && s.buffer.levelMs == 10)
        s.setOutputEnabled(false)
        frame(2)
        #expect(!s.muted && s.outputRate(now: 20_000) == nil && s.buffer.levelMs == 0)
        s.setOutputEnabled(true)
        frame(3)
        #expect(s.buffer.levelMs == 10 && s.buffer.stats.lostPackets == 0)
        s.setOutputEnabled(true) // Same rate, different route.
        #expect(s.outputRate(now: 30_000) == nil && s.buffer.levelMs == 0)
        frame(4)
        #expect(s.outputRate(now: 40_000) == 48_000 && s.buffer.levelMs == 10)
    }

    @Test func unmutingWaitsForTheNewStream() {
        let s = ViewerSound(muted: true)
        s.config(Self.stereo)
        s.frame(seq: 0, captureUs: 0, data: Self.loud, now: 0)
        #expect(s.offered && s.outputRate(now: 0) == nil && s.buffer.levelMs == 0)
        s.setMuted(false)
        s.frame(seq: 1, captureUs: 0, data: Self.loud, now: 0)
        #expect(s.outputRate(now: 0) == nil, "sent before the PC heard of it")
        s.config(Self.stereo)
        s.frame(seq: 2, captureUs: 0, data: Self.loud, now: 0)
        #expect(s.outputRate(now: 0) == 48_000)
        s.setMuted(true)
        #expect(s.outputRate(now: 0) == nil && s.buffer.levelMs == 0)
    }

    @Test func channelChangesAndOffDiscardOldSound() {
        let s = ViewerSound(muted: false)
        s.config(Self.stereo)
        s.frame(seq: 0, captureUs: 0, data: Self.loud, now: 0)
        s.config(Self.stereo)
        #expect(s.buffer.levelMs == 10 && s.outputRate(now: 1) == 48_000)
        s.config(AudioConfig(codec: .pcmS16, sampleRate: 48_000, channels: 1, frameSamples: 480))
        #expect(s.buffer.levelMs == 0 && s.outputRate(now: 2) == nil)
        s.frame(seq: 1, captureUs: 0, data: Self.loud, now: 3)
        #expect(s.buffer.levelMs == 20 && s.outputRate(now: 3) == 48_000)
        s.config(.off)
        #expect(s.buffer.levelMs == 0 && s.outputRate(now: 4) == nil)
    }

    @Test func asksForOpusFarAway() {
        let s = ViewerSound(muted: false)
        #expect(s.codec(rttMs: 90, now: 0) == nil, "an older host has only PCM")
        s.caps([.opus, .microphone])
        #expect(s.codec(rttMs: 90, now: 1000) == .opus)
        #expect(s.codec(rttMs: 2, now: 2000) == nil, "not more than about once a second")
        #expect(s.codec(rttMs: 2, now: 1_002_000) == .pcmS16)
    }

    @Test func aFewChangesAtOnceAndThenSlowly() {
        var a = Allowance()
        func count(_ now: UInt64) -> Int { (0..<100).filter { _ in a.take(now) }.count }
        #expect([0, 499_999, 1_000_000, 60_000_000].map(count) == [20, 0, 2, 20])
        // A host that sends nothing but new streams isn't heard until it stops.
        let v = ViewerSound(muted: false)
        for _ in 0..<1000 { v.config(Self.stereo, now: 0) }
        #expect(!v.offered)
        v.config(Self.stereo, now: 60_000_000)
        #expect(v.offered)
    }

    // MARK: What it looks like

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

        func microphone() -> SessionMenuItem? {
            SessionMenu.build(m).first { if case .command(.toggleMicrophone, _, _, _) = $0 { return true } else { return false } }
        }
        #expect(microphone() == nil, "that computer takes none")
        m.microphone = false
        m.hostType = .linux
        #expect(microphone() == .command(.toggleMicrophone, "Use Your Microphone on the Other Computer"))
        m.microphone = true
        m.hostType = .mac
        #expect(microphone() == .command(.toggleMicrophone, "Use Your Microphone on the Mac", checked: true))

        var s = SessionStats(computer: "PC")
        s.video = VideoConfig(width: 1920, height: 1080, codec: .hevc, chroma: .yuv420, scale: 1)
        #expect(!s.lines.contains { $0.contains("sound") })
        s.sound = .playing(bufferMs: 31.6, dropouts: 2, silentMs: 0, bridgedMs: 90)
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

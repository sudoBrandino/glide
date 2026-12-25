import Foundation
import Testing

@testable import GlideCore

/// Plays made-up networks through the jitter buffer: the same ones, with the same limits, as the Windows and
/// Linux viewers' tests (`windows/src/audio/sim.rs`). Each one prints how it went.
@Suite struct SoundNetworkTests {
    static let seconds = 200

    /// All times in ms.
    struct Net {
        var name: String
        /// Frames the host records at once, and how many AudioFrames it makes of them.
        var chunk = 480, parts = 1
        /// The shortest way; up to this much more, evenly; and this much more on average, rarely a lot.
        var way = 0.3, even = 0.5, tail = 0.0
        /// Every so many seconds on average, nothing gets through for so long, then all at once.
        var stallEveryS = 0.0, stall = 0.0...0.0
        /// A queue that grows to this and empties again, every 20 s.
        var queue = 0.0
        /// How much slower this computer's sound clock runs (millionths).
        var ppm = 0.0
        /// The host records nothing for 150 ms every so many seconds.
        var pauseEveryS = 0.0
    }

    struct Random {
        var s: UInt64
        /// 0..<1
        mutating func even() -> Double {
            s ^= s << 13
            s ^= s >> 7
            s ^= s << 17
            return Double(s >> 11) / Double(UInt64(1) << 53)
        }
        mutating func tail(_ mean: Double) -> Double { -mean * log(1 - even()) }
    }

    struct Played {
        var stats: JitterBuffer.Stats
        /// From the earliest moment that sound could have arrived to its playing (ms).
        var median: Double, most: Double
        /// The largest step between two samples; the sound's own is 0.018.
        var click: Float
    }

    static func frames(_ net: Net) -> [(recorded: Double, arrives: Double, samples: Int)] {
        var r = Random(s: 0x9E37_79B9_7F4A_7C15)
        var frames: [(recorded: Double, arrives: Double, samples: Int)] = []
        var t = 0.0, last = 0.0, until = 0.0
        var stall = net.stallEveryS > 0 ? r.tail(net.stallEveryS * 1000) : .infinity
        var pause = net.pauseEveryS > 0 ? net.pauseEveryS * 1000 : .infinity
        while t < Double(seconds) * 1000 {
            if t > pause {
                t += 150
                pause += net.pauseEveryS * 1000
            }
            let sent = t + Double(net.chunk) / 48
            if sent > stall {
                until = stall + net.stall.lowerBound + r.even() * (net.stall.upperBound - net.stall.lowerBound)
                stall += 300 + r.tail(net.stallEveryS * 1000)
            }
            let triangle = 1 - abs((t / 10_000).truncatingRemainder(dividingBy: 2) - 1)
            let way = net.way + r.even() * net.even + r.tail(net.tail) + net.queue * max(2 * triangle - 1, 0)
            // One connection: nothing overtakes.
            last = max(sent + way, until, last)
            for i in 0..<net.parts {
                let samples = net.chunk / net.parts + (i < net.chunk % net.parts ? 1 : 0)
                frames.append((t, last, samples))
                t += Double(samples) / 48
            }
        }
        return frames
    }

    static func play(_ net: Net) -> Played {
        let frames = frames(net), fastest = frames.map { $0.arrives - $0.recorded }.min()!
        let b = JitterBuffer()
        var r = Random(s: 77)
        var out = [Float](repeating: 0, count: 960), samples: [Float] = [], delays: [Double] = []
        var next = 0, last: Float = 0, click: Float = 0
        for tick in 0..<(seconds * 100 - 50) {
            let now = 3 + Double(tick) * 10 * (1 + net.ppm * 1e-6) + r.even() * 0.6
            while next < frames.count, frames[next].arrives <= now {
                let f = frames[next]
                samples.removeAll(keepingCapacity: true)
                for i in 0..<f.samples {
                    let t = f.recorded + Double(i) / 48
                    let s = Float(0.3 * sin(t * 1.382) + 0.2 * sin(t * 2.08))
                    samples.append(s)
                    samples.append(-s)
                }
                samples.withUnsafeBufferPointer { _ = b.push(seq: UInt32(next), captureUs: UInt64(f.recorded * 1000), samples: $0, channels: 2, nowUs: UInt64(f.arrives * 1000)) }
                next += 1
            }
            let us = b.nextPlayUs
            out.withUnsafeMutableBufferPointer { b.pull($0.baseAddress!, frames: 480, nowUs: UInt64(now * 1000)) }
            // (It begins with some to spare.)
            if b.isPlaying, let us, now > 20_000 { delays.append(now - Double(us) / 1000 - fastest) }
            for i in stride(from: 0, to: 960, by: 2) {
                click = max(click, abs(out[i] - last))
                last = out[i]
            }
        }
        delays.sort()
        let p = Played(stats: b.stats, median: delays[delays.count / 2], most: delays[delays.count * 99 / 100], click: click), s = b.stats
        print("\(net.name): gaps \(s.underruns), \(Int(s.underrunMs)) ms silent, \(Int(s.bridgedMs)) ms bridged; delay \(Int(p.median)) ms, 99 % below \(Int(p.most)); dropped \(s.trims), shortened \(s.shortened), stretched \(s.stretched), pauses \(s.pauses); step \(click)")
        return p
    }

    @Test(arguments: [
        Net(name: "wired"), Net(name: "slow sound clock", ppm: 300), Net(name: "fast sound clock", ppm: -300),
        Net(name: "wired, Mac", chunk: 1024, parts: 3, even: 3),
    ]) func wired(_ net: Net) {
        let p = Self.play(net), s = p.stats
        #expect(s.underruns == 0 && s.trims == 0 && s.shortened == 0 && s.stretched == 0)
        #expect(p.most < (net.chunk == 480 ? 26 : 45) && p.click < 0.02)
    }

    @Test(arguments: [
        (Net(name: "Wi-Fi", way: 1.5, tail: 2, stallEveryS: 5, stall: 25...60), 90.0),
        // What a session of nine hours looked like: 458 gaps, one a minute, 20 s silent in all.
        (Net(name: "long session", chunk: 1024, parts: 3, even: 3, stallEveryS: 60, stall: 60...110), 135),
        (Net(name: "distant", way: 20, even: 4, tail: 1.5, stallEveryS: 4, stall: 60...95), 125),
    ]) func withStalls(_ net: Net, most: Double) {
        let p = Self.play(net), s = p.stats
        #expect(s.underrunMs == 0 && s.trims == 0, "not a moment of silence")
        #expect(s.underruns <= 5 && s.bridgedMs < 250)
        #expect(p.most < most && p.click < 0.02, "with the picture")
    }

    @Test func reallyBad() {
        var p = Self.play(Net(name: "mobile", way: 35, even: 15, tail: 6, stallEveryS: 3, stall: 80...220))
        #expect(p.stats.underrunMs < 100 && p.stats.bridgedMs < 1500 && p.most < 230 && p.click < 0.03)
        // The picture stands in the same queue of up to 250 ms.
        p = Self.play(Net(name: "congested", way: 20, even: 4, queue: 250))
        #expect(p.stats.underrunMs < 50 && p.stats.bridgedMs < 1000 && p.most < 330 && p.click < 0.03)
    }

    @Test func pausesArentTheNetwork() {
        let p = Self.play(Net(name: "recording pauses", chunk: 1024, parts: 3, even: 3, pauseEveryS: 20))
        #expect(p.stats.underruns == 0 && p.stats.pauses == 9 && p.most < 45)
    }
}

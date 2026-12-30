import Foundation
import Testing

@testable import GlideCore

/// Opus, the choice of codec, and this Mac's sound toward a viewer (PROTOCOL.md §3.2). The same cases as
/// windows/src/audio/{codec,choice}.rs and windows/src/host/audio.rs.
@Suite struct SoundCodecTests {
    static func docs(_ name: String) throws -> [String: Any] {
        let url = URL(fileURLWithPath: #filePath).resolvingSymlinksInPath().deletingLastPathComponent().appendingPathComponent("../../../docs/\(name)")
        return try #require(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    static func unhex(_ s: String) -> Data {
        let c = Array(s)
        return Data(stride(from: 0, to: c.count, by: 2).map { UInt8(String(c[$0...($0 + 1)]), radix: 16)! })
    }

    static let opus = AudioConfig(codec: .opus, sampleRate: 48_000, channels: 2, frameSamples: 960)

    static func tone(_ from: Int, _ frames: Int, times: Double = 1) -> [Float] {
        (from..<(from + frames)).flatMap { (n: Int) -> [Float] in
            let t = Double(n) * times
            let left = sin(t * 0.0576) * 0.5, right = sin(t * 0.0301) * 0.3
            return [Float(left), Float(right)]
        }
    }

    @Test func onlyWhatCanBePlayed() {
        func usable(_ c: AudioCodec, _ rate: UInt32, _ channels: UInt8) -> Bool { SoundDecoder(AudioConfig(codec: c, sampleRate: rate, channels: channels, frameSamples: 0)) != nil }
        #expect(usable(.pcmS16, 48_000, 2) && usable(.pcmS16, 44_100, 8) && usable(.opus, 48_000, 1) && usable(.opus, 48_000, 2))
        #expect(!usable(.pcmS16, 48_000, 9) && !usable(.pcmS16, 1_000, 2) && !usable(.pcmS16, 48_000, 0) && !usable(.opus, 48_000, 3) && !usable(.opus, 44_100, 2) && !usable(.off, 48_000, 2))
        let d = SoundDecoder(ViewerSoundTests.stereo)!
        #expect(d.decode(Data([0, 0x40, 0, 0xC0])) && d.samples == [0.5, -0.5] && !d.isSilent)
        #expect(!d.decode(Data(count: 3)) && !d.decode(Data(count: 4801 * 4)))
        let o = SoundDecoder(Self.opus)!
        #expect(!o.decode(Data()) && !o.decode(Data([0xFF, 0xFF, 0xFF])) && !o.decode(Data(repeating: 0xFC, count: 2000)))
    }

    /// RFC 6716 §3.1 and §3.2. Others could need more room than there is.
    @Test func onlyPacketsOf20ms() {
        for p in [[0xFC], [0xFF, 1], [0xF1], [0xE3, 8], [0x08], [0x01], [0x78], [0x71]] as [[UInt8]] { #expect(Opus.is20ms(Data(p)), "\(p)") }
        for p in [[], [0xFF], [0xFF, 2], [0xFD], [0xE3, 7], [0x00], [0x18], [0x09], [0xFF, 48]] as [[UInt8]] { #expect(!Opus.is20ms(Data(p)), "\(p)") }
        #expect(Opus.is20ms(Data([9, 0xFF, 1]).dropFirst()), "a part of something longer")
        let d = SoundDecoder(Self.opus)!
        #expect(!d.decode(Data([0xFD] + [UInt8](repeating: 0, count: 100))) && d.samples.isEmpty)
    }

    /// Damaged and invented packets: no more comes out than there is room for.
    @Test func brokenPackets() throws {
        var random: UInt64 = 21
        func below(_ n: Int) -> Int {
            random = random &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
            return Int(random >> 33) % n
        }
        for s in try #require(Self.docs("opus-vectors.json")["streams"] as? [[String: Any]]) {
            let ch = s["channels"] as! Int, packets = (s["packets"] as! [String]).map(Self.unhex)
            let d = try #require(SoundDecoder(AudioConfig(codec: .opus, sampleRate: 48_000, channels: UInt8(ch), frameSamples: 960)))
            for _ in 0..<500 {
                var p = packets[below(packets.count)]
                for _ in 0...below(4) { p[below(p.count)] = UInt8(below(256)) }
                if below(3) == 0 { p = p.prefix(1 + below(p.count)) }
                if d.decode(p) { #expect(d.samples.count <= 960 * ch && d.samples.allSatisfy { abs($0) <= 1 }) }
            }
        }
    }

    /// docs/opus-vectors.json: packets that libopus made.
    @Test func playsWhatLibopusMade() throws {
        for s in try #require(Self.docs("opus-vectors.json")["streams"] as? [[String: Any]]) {
            let name = s["name"] as! String, ch = s["channels"] as! Int, packets = s["packets"] as! [String]
            let tones = (s["tones_hz"] as! [NSNumber]).map(\.doubleValue), amplitude = (s["amplitude"] as! NSNumber).doubleValue, lookahead = (s["lookahead"] as! NSNumber).doubleValue
            let d = try #require(SoundDecoder(AudioConfig(codec: .opus, sampleRate: 48_000, channels: UInt8(ch), frameSamples: 960)))
            var sound: [Float] = []
            for p in packets {
                #expect(d.decode(Self.unhex(p)))
                sound += d.samples
            }
            #expect(sound.count == packets.count * 960 * ch, "\(name): \(sound.count / ch) samples")
            guard sound.count == packets.count * 960 * ch else { continue }
            for c in 0..<ch {
                let step = tones[c] / 48_000 * 2 * .pi, part = (960 * 4)..<(960 * 24)
                // The part that is that tone, where it should be and a quarter of it later, and all the rest.
                var on = 0.0, quarter = 0.0, all = 0.0
                for i in part {
                    let x = Double(sound[i * ch + c]), angle = step * (Double(i) - lookahead)
                    (on, quarter, all) = (on + x * sin(angle), quarter + x * cos(angle), all + x * x)
                }
                let k = 2 / Double(part.count), size = hypot(on, quarter) * k, ms = atan2(quarter, on) / step / 48, rest = max(all * k - size * size, 0).squareRoot()
                #expect(abs(size - amplitude) < 0.03 && abs(ms) < 0.3 && rest < 0.03, "\(name) channel \(c): \(size), \(ms) ms, rest \(rest)")
            }
        }
    }

    /// Every sample comes out at the time it says, also across a pause, whatever pieces it came in.
    @Test func opusKeepsTheTime() throws {
        let o = try #require(OpusOut(channels: 2, bitsPerSecond: 128_000, voice: false)), d = try #require(SoundDecoder(Self.opus))
        var packets: [OpusOut.Packet] = []
        let sound = Self.tone(0, 48_000, times: 8)  // Apple's encoder shifts low tones
        for (i, at) in stride(from: 0, to: 48_000, by: 441).enumerated() {
            o.push(1_000_000 + UInt64(i) * 441 * 1_000_000 / 48_000, Array(sound[(at * 2)..<min((at + 441) * 2, sound.count)]), to: &packets)
        }
        o.push(2_500_000, sound, to: &packets)  // half a second of nothing
        o.flush(to: &packets)
        let n = packets.count
        o.flush(to: &packets)
        #expect(packets.count == n && o.isFlushed && o.rest == nil, "nothing waits any more")
        // 128 kbit/s; twice as many bytes if an encoder that can't be told to stay constant needs more.
        #expect(packets.allSatisfy { $0.data.count % 320 == 0 }, "\(Set(packets.map(\.data.count)).sorted())")
        var played = [Float](repeating: 0, count: 2 * 48_000 * 4)
        for p in packets {
            let at = Int(((Double(p.captureUs) - 900_000) * 0.048).rounded()) * 2
            #expect(d.decode(p.data) && d.samples.count == 1920)
            for (i, s) in d.samples.enumerated() { played[at + i] = s }
        }
        for from in [100, 1600] {
            let at = from * 48 * 2
            func error(_ by: Int) -> Float { (200..<(sound.count - 200)).reduce(Float(0)) { let e = played[at + $1 + by * 2] - sound[$1]; return $0 + e * e } / Float(sound.count) }
            let best = (-1000...1000).min { coarse($0, at, played, sound) < coarse($1, at, played, sound) }!
            #expect(error(0) < 1e-3 && error(0) < error(-1) && error(0) < error(1), "off by \(best) samples; error \(error(0))")
        }
    }

    /// A quick look, to say by how much it is off.
    private func coarse(_ by: Int, _ at: Int, _ played: [Float], _ sound: [Float]) -> Float {
        var e: Float = 0
        for i in stride(from: 9600, to: 14_400, by: 6) { let d = played[at + i + by * 2] - sound[i]; e += d * d }
        return e
    }

    @Test func paddingMakesPacketsOfOneSize() throws {
        let packet = Data([0xFC] + (1..<200).map { UInt8($0) })
        #expect(OpusPadding.pad(packet, toMultipleOf: 200) == packet)
        #expect(OpusPadding.pad(packet, toMultipleOf: 201) == Data([0xFF, 1]) + packet.dropFirst())
        #expect(OpusPadding.pad(packet, toMultipleOf: 202) == Data([0xFF, 0x41, 0]) + packet.dropFirst())
        for size in [203, 320, 455, 456, 457, 458, 712, 1000, 1500] {
            let p = OpusPadding.pad(packet, toMultipleOf: size)
            #expect(p.count == size && p[0] == 0xFF && p[1] == 0x41)
            // As RFC 6716 §3.2.5 reads it.
            var at = 2, padding = 0
            while p[at] == 255 { padding += 254; at += 1 }
            padding += Int(p[at])
            #expect(p[(at + 1)..<(p.count - padding)] == packet.dropFirst() && p.suffix(padding).allSatisfy { $0 == 0 })
        }
        // It still decodes to the same.
        let hex = try #require((Self.docs("opus-vectors.json")["streams"] as? [[String: Any]])?.first?["packets"] as? [String])
        let config = AudioConfig(codec: .opus, sampleRate: 48_000, channels: 1, frameSamples: 960)
        let a = try #require(SoundDecoder(config)), b = try #require(SoundDecoder(config))
        for h in hex {
            #expect(a.decode(Self.unhex(h)) && b.decode(OpusPadding.pad(Self.unhex(h), toMultipleOf: 500)) && a.samples == b.samples)
        }
    }

    @Test func whichCodec() {
        var c = CodecChoice()
        /// Measures once a second; the seconds at which the codec changed.
        func run(_ from: Int, _ seconds: Int, rtt: Double, lost: Int = 0, queue: Double = 0) -> [Int: AudioCodec] {
            var out: [Int: AudioCodec] = [:]
            for s in from..<(from + seconds) { out[s] = c.measured(nowUs: UInt64(s) * 1_000_000, rttMs: rtt, lost: lost, queueMs: queue) }
            return out
        }
        #expect(run(0, 1, rtt: 45) == [0: .opus])
        #expect(run(1, 100, rtt: 20) == [:], "between near and far nothing changes")
        #expect(run(101, 1, rtt: 2) == [101: .pcmS16], "for example home again")
        #expect(run(102, 5, rtt: 300) == [:], "a slow reply isn't distance")
        #expect(run(107, 10, rtt: 300) == [109: .opus])

        c = CodecChoice()
        #expect(run(0, 10, rtt: 2) == [:])
        #expect(run(10, 1, rtt: 2, lost: 3) == [10: .opus], "frames were lost")
        #expect(run(11, 100, rtt: 2, lost: 3) == [70: .pcmS16])
        #expect(run(111, 2, rtt: 2, lost: 3, queue: 80) == [:], "a short queue")
        #expect(run(113, 1, rtt: 2, lost: 3, queue: 80) == [113: .opus])
        #expect(run(114, 300, rtt: 2, lost: 3) == [233: .pcmS16], "twice as long")
        c = CodecChoice()
        #expect(run(0, 5000, rtt: .infinity) == [0: .opus], "through a meeting point")
        c = CodecChoice(only: .opus)
        #expect(run(0, 5, rtt: 1) == [0: .opus])
    }

    // MARK: This Mac's sound

    final class Host {
        var out: [HostMessage] = []
        private(set) var sound: HostSound!
        init() { sound = HostSound(send: { [unowned self] in self.out.append($0) }) }
        /// 10 ms of the tone from `n` * 10 ms on.
        func piece(_ n: Int, rate: UInt32 = 48_000, channels: UInt8 = 2, canSend: Bool = true) {
            let s = channels == 2 ? SoundCodecTests.tone(n * 480, 480) : [Float](repeating: 0.1, count: 480 * Int(channels))
            sound.piece(AudioPacket(captureUs: UInt64(n) * 10_000, pcm: PCM16.data(s[...]), frames: 480), rate: rate, channels: channels, now: UInt64(n) * 10_000, canSend: canSend)
        }
        func silence(_ n: Int, canSend: Bool = true) {
            let us = UInt64(n) * 10_000
            sound.piece(AudioPacket(captureUs: us, pcm: Data(count: 1920), frames: 480), rate: 48_000, channels: 2, now: us, canSend: canSend)
        }
        var configs: [AudioConfig] { out.compactMap { if case let .audioConfig(c) = $0 { return c } else { return nil } } }
        var frames: [(seq: UInt32, us: UInt64, data: Data)] { out.compactMap { if case let .audioFrame(s, t, d) = $0 { return (s, t, d) } else { return nil } } }
    }

    @Test func quietCaptureKeepsTheFormatAndResumesWithoutLoss() {
        let h = Host()
        for i in 0..<500 { h.silence(i) }
        #expect(h.configs == [ViewerSoundTests.stereo] && h.frames.isEmpty)
        h.piece(500)
        for i in 501...700 { h.silence(i, canSend: i < 650) }
        #expect(h.frames.count == 101 && h.frames.last?.us == 6_000_000)
        // A single step in just the right channel is sound.
        var quiet = Data(count: 1920)
        quiet[1918] = 1
        h.sound.piece(AudioPacket(captureUs: 7_010_000, pcm: quiet, frames: 480), rate: 48_000, channels: 2, now: 7_010_000)
        #expect(h.frames.last?.seq == 101 && h.frames.last?.us == 7_010_000 && h.frames.last?.data == quiet)
        h.sound.restart()
        h.silence(702)
        #expect(h.configs.count == 2 && h.frames.count == 102)
    }

    @Test func suppressedSilenceAndDroppedSoundReachTheViewerDifferently() {
        let h = Host(), v = ViewerSound(muted: false)
        var out = [Float](repeating: 0, count: 960)
        for i in 0...260 {
            let now = UInt64(i + 1) * 10_000
            if i == 0 || i >= 250 {
                h.piece(i, canSend: i != 255)
            } else {
                h.silence(i, canSend: i < 150)
            }
            for message in h.out {
                switch message {
                case let .audioConfig(c): v.config(c, now: now)
                case let .audioFrame(seq, us, data): v.frame(seq: seq, captureUs: us, data: data, now: now)
                default: break
                }
            }
            h.out.removeAll()
            out.withUnsafeMutableBufferPointer { v.buffer.pull($0.baseAddress!, frames: 480, nowUs: now + 1000) }
            if i == 250 {
                #expect(v.buffer.stats.pauses == 1)
                #expect(v.buffer.stats.lostPackets == 0)
            }
        }
        #expect(v.buffer.stats.lostPackets == 1)
        #expect(v.buffer.stats.pauses == 1)
    }

    @Test func quietCaptureDrainsOpusOnce() {
        let h = Host()
        h.sound.want(codec: AudioCodec.opus.rawValue)
        h.piece(0)
        for i in 1...100 { h.silence(i) }
        let count = h.frames.count
        #expect(h.configs == [Self.opus] && count > 0 && !h.sound.isWaiting)
        for i in 101...500 { h.silence(i) }
        #expect(h.frames.count == count)
        h.piece(501)
        h.sound.flush()
        #expect(h.frames.count > count && h.frames[count].seq == UInt32(count) && (4_970_000...5_010_000).contains(h.frames[count].us))
    }

    /// PCM, Opus and PCM again: what the viewer puts together has no hole and no click.
    @Test func changingTheCodecLosesNothing() {
        let h = Host(), v = ViewerSound(muted: false)
        var heard: [Float] = [], out = [Float](repeating: 0, count: 960), done = 0
        for i in 0..<600 {
            if i == 200 { h.sound.want(codec: 2) }
            if i == 300 { h.sound.want(codec: 7) }
            if i == 400 { h.sound.want(codec: 1) }
            h.piece(i)
            let now = UInt64(i) * 10_000 + 10_000
            for m in h.out[done...] {
                if case let .audioConfig(c) = m { v.config(c) }
                if case let .audioFrame(seq, us, data) = m { v.frame(seq: seq, captureUs: us, data: data, now: now) }
            }
            done = h.out.count
            out.withUnsafeMutableBufferPointer { v.buffer.pull($0.baseAddress!, frames: 480, nowUs: now + 1000) }
            heard += stride(from: 0, to: 960, by: 2).map { out[$0] }
        }
        #expect(h.configs.map(\.codec) == [.pcmS16, .opus, .pcmS16] && h.configs[1] == Self.opus)
        #expect(h.frames.enumerated().allSatisfy { $0.element.seq == UInt32($0.offset) })
        let s = v.buffer.stats
        #expect(s.underruns == 0 && s.trims == 0 && s.lostPackets == 0 && s.malformed == 0)
        let step = zip(heard[9600...], heard[9601...]).map { abs($1 - $0) }.max()!
        #expect(step < 0.5 * 0.0576 * 1.3, "a click of \(step)")
    }

    @Test func opusOnlyWhereItFits() {
        let h = Host()
        h.sound.want(codec: 2)
        h.piece(0, rate: 44_100)
        h.piece(1, channels: 6)
        h.piece(2, channels: 1)
        #expect(h.configs.map(\.codec) == [.pcmS16, .pcmS16, .opus])
        #expect(h.configs.map(\.frameSamples) == [441, 480, 960])
        // Nothing more comes: what is in the encoder goes out, once.
        #expect(h.sound.isWaiting && h.frames.count == 2)
        h.sound.flush()
        h.sound.flush()
        #expect(!h.sound.isWaiting && h.frames.count == 3 && h.frames[2].data.count % 160 == 0, "64 kbit/s")
        // Muted and on again.
        h.sound.restart()
        h.piece(9)
        #expect(h.configs.count == 4)
    }

    @Test func fewerBitsAfterDrops() {
        let h = Host()
        h.sound.want(codec: 2)
        var bits: [Int] = []
        // Ten seconds, and a moment after each minute without another drop.
        for i in Array(0..<1000) + Array(6990..<7010) + Array(12_990..<13_010) {
            h.piece(i, canSend: i != 100 && i != 200 && i != 900)
            if bits.last != h.sound.bitsPerSecond { bits.append(h.sound.bitsPerSecond) }
        }
        #expect(bits == [128_000, 64_000, 32_000, 64_000, 128_000], "drops a second apart count as one")
        #expect(h.frames.map(\.data.count).min() == 80 && h.frames.allSatisfy { $0.data.count % 80 == 0 })
        let gaps = zip(h.frames, h.frames.dropFirst()).filter { $1.seq != $0.seq + 1 }.count
        #expect(gaps == 3 && h.configs.count == 1, "the viewer sees by the numbers that something is missing")
    }

    // MARK: On the wire

    /// docs/sound-vectors.json.
    @Test func referenceEncodings() throws {
        for m in try #require(Self.docs("sound-vectors.json")["messages"] as? [[String: Any]]) {
            let name = m["name"] as! String, hex = m["hex"] as! String, f = m["msg"] as! [String: Any], bytes = Self.unhex(hex)
            func n(_ k: String) -> Int { (f[k] as! NSNumber).intValue }
            func config() -> AudioConfig { AudioConfig(codec: AudioCodec(rawValue: UInt8(n("codec")))!, sampleRate: UInt32(n("sample_rate")), channels: UInt8(n("channels")), frameSamples: UInt16(n("frame_samples"))) }
            let sound: SoundMessage?
            switch name.split(separator: " ")[0] {
            case "SoundCaps": sound = .caps(SoundCaps(rawValue: UInt32(n("flags"))))
            case "AudioCodec": sound = .codec(UInt8(n("codec")))
            case "MicConfig": sound = .micConfig(config())
            case "MicFrame": sound = .micFrame(seq: UInt32(n("seq")), captureTimeUs: UInt64(n("capture_time_us")), data: Self.unhex(f["data"] as! String))
            case "MicState": sound = .micState(n("state") == 2 ? .recording : n("state") == 1 ? .on : .off(why: UInt8(n("why"))))
            default: sound = nil
            }
            var r = ByteReader(bytes)
            let t = try r.u8()
            if let sound {
                #expect(sound.encoded == bytes, "\(name)")
                #expect(try SoundMessage.read(type: t, &r) == sound, "\(name)")
            } else if name.hasPrefix("AudioConfig") {
                #expect(HostMessage.audioConfig(config()).encoded == bytes, "\(name)")
                #expect(try AudioConfig.read(&r) == config())
            } else if name == "AudioFrame" {
                #expect(HostMessage.audioFrame(seq: UInt32(n("seq")), captureTimeUs: UInt64(n("capture_time_us")), data: Self.unhex(f["data"] as! String)).encoded == bytes)
            } else {
                #expect(name == "AudioEnable" && ClientMessage.audioEnable(f["enabled"] as! Bool).encoded == bytes)
            }
        }
        // Each side takes only what is for it.
        #expect(throws: (any Error).self) { try HostMessage.decode(Data([0xE1, 2])) }
        #expect(throws: (any Error).self) { try ClientMessage.decode(Data([0xE0, 3, 0, 0, 0])) }
        #expect(throws: (any Error).self) { try ClientMessage.decode(Data([0xE4, 2, 0])) }
    }
}

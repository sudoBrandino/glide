import Foundation

// What AudioFrames carry (docs/PROTOCOL.md §3.2): PCM, or Opus on a slow or distant connection. The same as
// windows/src/audio/codec.rs and choice.rs. OpusCodec.swift has macOS's own encoder and decoder.

/// ±1 to s16le and back.
public enum PCM16 {
    public static func append(_ data: Data, to samples: inout [Float]) {
        data.withUnsafeBytes { raw in
            for i in 0..<(data.count / 2) { samples.append(Float(Int16(littleEndian: raw.loadUnaligned(fromByteOffset: i * 2, as: Int16.self))) / 32768) }
        }
    }

    static func data(_ samples: ArraySlice<Float>) -> Data {
        var d = Data(capacity: samples.count * 2)
        for s in samples {
            let v = UInt16(bitPattern: Int16((min(max(s, -1), 1) * 32767).rounded()))
            d.append(UInt8(v & 0xFF))
            d.append(UInt8(v >> 8))
        }
        return d
    }
}

/// Turns the AudioFrames of one AudioConfig into samples.
final class SoundDecoder {
    let config: AudioConfig
    /// Interleaved, of the frame decoded last.
    private(set) var samples: [Float] = []
    private let opus: OpusDecoder?

    /// nil if this can't be played.
    init?(_ c: AudioConfig) {
        guard c.isUsable else { return nil }
        config = c
        if c.codec == .opus {
            guard let o = OpusDecoder(channels: Int(c.channels)) else { return nil }
            opus = o
        } else {
            opus = nil
        }
    }

    /// False if the payload is broken or longer than `JitterBuffer.maxFrameMs`.
    func decode(_ data: Data) -> Bool {
        let channels = Int(config.channels)
        samples.removeAll(keepingCapacity: true)
        guard let opus else {
            let most = Int((JitterBuffer.maxFrameMs * Double(config.sampleRate) / 1000).rounded(.up))
            guard data.count % (channels * 2) == 0, data.count / (channels * 2) <= most else { return false }
            PCM16.append(data, to: &samples)
            return true
        }
        guard data.count <= Opus.maxBytes, Opus.is20ms(data) else { return false }
        samples.append(contentsOf: repeatElement(0, count: Opus.frame * channels))
        guard let n = samples.withUnsafeMutableBufferPointer({ opus.decode(data, into: $0.baseAddress!) }) else {
            samples.removeAll(keepingCapacity: true)
            return false
        }
        samples.removeLast((Opus.frame - n) * channels)
        // A broken packet can decode to anything.
        for i in samples.indices { samples[i] = samples[i].isFinite ? min(max(samples[i], -1), 1) : 0 }
        return true
    }

    /// Nothing anybody could hear: less than the smallest step of PCM.
    var isSilent: Bool { samples.allSatisfy { abs($0) < 1 / 65536 } }
}

/// Collects sound into Opus packets.
final class OpusOut {
    typealias Packet = (captureUs: UInt64, data: Data)

    private let encoder: OpusEncoder
    private let channels: Int
    /// Bytes of every packet.
    private var size: Int
    /// Interleaved: what no packet has brought out yet (the encoder looks ahead). The first frame of it has
    /// the number `keptFrom`; so many have been encoded, and so many packets have come out. Packet n brings
    /// out what begins `lookahead` before frame n * 960.
    private var kept: [Float]
    private var keptFrom: Int
    /// The end of what has come out (`repeats` frames).
    private var before: [Float] = []
    private var encoded = 0
    private var packets = 0
    /// Recording time just past `kept`.
    private var endUs: UInt64 = 0
    /// Everything has come out: `kept` is silence.
    private(set) var isFlushed = true

    /// `rest` begins so much (5 ms) before the end of what has come out, for the viewer to go over (§3.2).
    static let repeats = 240

    /// For sound of any kind, or for a `voice`.
    init?(channels: Int, bitsPerSecond: Int, voice: Bool) {
        guard let e = OpusEncoder(channels: channels, bitsPerSecond: bitsPerSecond, voice: voice) else { return nil }
        encoder = e
        self.channels = channels
        size = Self.size(bitsPerSecond)
        // As if silence had come before: it is what the first packet begins with.
        keptFrom = -e.lookahead
        kept = [Float](repeating: 0, count: e.lookahead * channels)
    }

    /// Bytes of 20 ms.
    static func size(_ bitsPerSecond: Int) -> Int { bitsPerSecond / 400 }

    func setBitsPerSecond(_ bps: Int) {
        encoder.setBitsPerSecond(bps)
        size = Self.size(bps)
    }

    private static func us(_ frames: Int) -> UInt64 { UInt64(max(frames, 0)) * 1_000_000 / UInt64(Opus.rate) }
    private var end: Int { keptFrom + kept.count / channels }

    /// Adds interleaved samples, the first one recorded at `us`, and hands over the packets that are full.
    func push(_ us: UInt64, _ samples: [Float], to out: inout [Packet]) {
        if max(us, endUs) - min(us, endUs) > 20_000 { flush(to: &out) }  // nothing played in between
        isFlushed = false
        for s in samples { kept.append(s.isFinite ? min(max(s, -1), 1) : 0) }
        endUs = us.addingReportingOverflow(Self.us(samples.count / channels)).partialValue
        encode(to: &out)
    }

    /// Nothing more comes for now: the rest, filled up with silence until the last sample has come out too.
    func flush(to out: inout [Packet]) {
        guard !isFlushed else { return }
        isFlushed = true
        let all = end
        for _ in 0..<4 where keptFrom < all {
            let fill = Opus.frame - (end - encoded)
            kept.append(contentsOf: repeatElement(0, count: fill * channels))
            endUs = endUs.addingReportingOverflow(Self.us(fill)).partialValue
            encode(to: &out)
        }
    }

    private func encode(to out: inout [Packet]) {
        while end - encoded >= Opus.frame {
            let packet = kept.withUnsafeBufferPointer { encoder.encode($0.baseAddress! + (encoded - keptFrom) * channels) }
            encoded += Opus.frame
            guard let packet else { continue }  // it wants more first
            let behind = Self.us(end - keptFrom)
            out.append((endUs > behind ? endUs - behind : 0, OpusPadding.pad(packet, toMultipleOf: size)))
            packets += 1
            let from = packets * Opus.frame - encoder.lookahead
            let gone = min(max(from - keptFrom, 0) * channels, kept.count)
            before = Array((before + kept[..<gone]).suffix(Self.repeats * channels))
            kept.removeFirst(gone)
            keptFrom = from
        }
    }

    /// What no packet has brought out yet, with a bit of what came before it, and when it was recorded: another
    /// codec goes on from there.
    var rest: (captureUs: UInt64, samples: [Float])? {
        guard !isFlushed else { return nil }
        let all = before + kept, behind = Self.us(all.count / channels)
        return (endUs > behind ? endUs - behind : 0, all)
    }
}

/// Every packet has the same size, whatever the encoder makes of it: from sizes that follow the sound, somebody
/// who only sees encrypted packets could guess what is said.
enum OpusPadding {
    /// RFC 6716 §3.2.5: a packet of one frame may carry padding.
    static func pad(_ packet: Data, toMultipleOf size: Int) -> Data {
        guard size > 0, let toc = packet.first, toc & 3 == 0, packet.count % size != 0 else { return packet }
        let extra = size - packet.count % size
        var out = Data(capacity: packet.count + extra)
        out.append(toc | 3)
        if extra == 1 {
            out.append(1)  // one frame
            out.append(packet.dropFirst())
            return out
        }
        out.append(0x41)  // one frame, padding
        // The length of the padding: 255 stands for 254 and another byte.
        var k = 1
        while extra - 1 - k > 254 * k { k += 1 }
        let padding = extra - 1 - k
        out.append(contentsOf: repeatElement(255, count: k - 1))
        out.append(UInt8(padding - 254 * (k - 1)))
        out.append(packet.dropFirst())
        out.append(contentsOf: repeatElement(0, count: padding))
        return out
    }
}

/// Which codec the viewer asks for: PCM on a fast connection, where it costs nothing and is exact and
/// quicker; Opus where 1.5 Mbit/s matter. Nobody has to choose.
struct CodecChoice {
    /// Round trips (ms) from which the connection counts as distant, and below which as near again.
    static let farMs = 30.0, nearMs = 15.0
    /// A queue on the way this long (ms), three times in a row, means it is full.
    static let queueMs = 40.0
    /// After trouble, PCM is tried again when there was none for this long, twice as long each time.
    static let retryUs: (first: UInt64, most: UInt64) = (60_000_000, 16 * 60_000_000)

    private(set) var codec = AudioCodec.pcmS16
    /// Never ask for another one.
    private let only: AudioCodec?
    private var rtts = [Double](repeating: .infinity, count: 8)
    private var count = 0
    private var lost = 0
    private var queued = 0
    /// When there was trouble last, and how long to wait after it.
    private var troubleUs: UInt64?
    private(set) var retryUs = CodecChoice.retryUs.first

    init(only: AudioCodec? = nil) { self.only = only }

    /// After each Pong, about once a second: the round trip, how many AudioFrames were lost so far and how
    /// long the queue on the way is (`JitterBuffer.queueMs`). Returns the codec if it changes.
    mutating func measured(nowUs: UInt64, rttMs: Double, lost now: Int, queueMs: Double) -> AudioCodec? {
        rtts[count % rtts.count] = rttMs
        count += 1
        let rtt = rtts.min()!  // the shortest: a queue isn't distance
        queued = queueMs >= Self.queueMs ? queued + 1 : 0
        let trouble = now > lost || queued >= 3
        lost = now
        if trouble {
            if codec == .pcmS16, troubleUs != nil { retryUs = min(retryUs * 2, Self.retryUs.most) }
            troubleUs = nowUs
        }
        let calm = troubleUs.map { nowUs >= $0 && nowUs - $0 >= retryUs } ?? true
        let old = codec
        if let only { codec = only } else if codec == .pcmS16, trouble || rtt >= Self.farMs { codec = .opus } else if codec == .opus, calm, rtt < Self.nearMs { codec = .pcmS16 }
        return codec == old ? nil : codec
    }
}

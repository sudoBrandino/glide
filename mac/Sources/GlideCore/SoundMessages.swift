import Foundation

// Sound on the wire (docs/PROTOCOL.md §3.2 and §14).

/// What Glide's Opus streams have in common.
public enum Opus {
    public static let rate: UInt32 = 48_000
    /// Samples per channel in a packet: 20 ms.
    public static let frame = 960
    /// A packet is never longer.
    public static let maxBytes = 1500

    /// Whether a packet holds `frame` samples, as all of ours do: RFC 6716 §3.1 and §3.2. Others could need more
    /// room than there is.
    static func is20ms(_ packet: Data) -> Bool {
        guard let first = packet.first else { return false }
        let c = Int(first >> 3)
        // In units of 2.5 ms.
        let one = c < 12 ? [4, 8, 16, 24][c % 4] : c < 16 ? [4, 8][c % 2] : [1, 2, 4, 8][c % 4]
        let frames = switch first & 3 {
        case 0: 1
        case 1, 2: 2
        default: Int(packet.dropFirst().first ?? 0) & 0x3F
        }
        return one * frames == 8
    }
}

/// Audio wire codecs (docs/PROTOCOL.md §3.2).
public enum AudioCodec: UInt8, Sendable {
    case off = 0
    case pcmS16 = 1
    case opus = 2
}

/// `AudioConfig` (0x60) body.
public struct AudioConfig: Equatable, Sendable {
    public var codec: AudioCodec
    public var sampleRate: UInt32
    public var channels: UInt8
    /// Nominal samples per channel per AudioFrame (informational).
    public var frameSamples: UInt16

    public init(codec: AudioCodec, sampleRate: UInt32, channels: UInt8, frameSamples: UInt16) {
        self.codec = codec; self.sampleRate = sampleRate; self.channels = channels; self.frameSamples = frameSamples
    }

    public static let off = AudioConfig(codec: .off, sampleRate: 0, channels: 0, frameSamples: 0)

    func write(_ w: inout ByteWriter) {
        w.u8(codec.rawValue); w.u32(sampleRate); w.u8(channels); w.u16(frameSamples)
    }

    /// Something this version can play or encode.
    public var isUsable: Bool {
        switch codec {
        case .off: return false
        case .pcmS16: return (1...8).contains(channels) && (8000...JitterBuffer.maxRate).contains(sampleRate)
        case .opus: return (1...2).contains(channels) && sampleRate == Opus.rate
        }
    }

    static func read(_ r: inout ByteReader) throws -> AudioConfig {
        let c = AudioCodec(rawValue: try r.u8()) ?? .off
        return AudioConfig(codec: c, sampleRate: try r.u32(), channels: try r.u8(), frameSamples: try r.u16())
    }
}

/// One wire AudioFrame's worth of audio (before the sequence number is assigned).
public struct AudioPacket: Equatable, Sendable {
    /// Host monotonic µs of the packet's first sample.
    public let captureUs: UInt64
    /// Interleaved s16le.
    public let pcm: Data
    public let frames: Int
}

/// 0xE0–0xE4: Opus and the microphone.
public enum SoundMessage: Equatable, Sendable {
    /// H→C.
    case caps(SoundCaps)
    /// C→H: `AudioCodec.rawValue`, which the viewer wants from now on.
    case codec(UInt8)
    /// C→H.
    case micConfig(AudioConfig)
    /// C→H: one Opus packet; the time is the viewer's.
    case micFrame(seq: UInt32, captureTimeUs: UInt64, data: Data)
    /// H→C.
    case micState(MicState)

    public enum MicState: Equatable, Sendable {
        case on, recording
        /// 0 the viewer turned it off, 1 the host can't, 2 turned off at the host.
        case off(why: UInt8)
    }

    static let fromViewer: ClosedRange<UInt8> = 0xE1...0xE3

    public var isFromViewer: Bool { encoded.first.map(Self.fromViewer.contains) ?? false }

    public var encoded: Data {
        var w = ByteWriter(capacity: 16)
        switch self {
        case let .caps(c): w.u8(0xE0); w.u32(c.rawValue)
        case let .codec(c): w.u8(0xE1); w.u8(c)
        case let .micConfig(c): w.u8(0xE2); c.write(&w)
        case let .micFrame(seq, t, data): w.u8(0xE3); w.u32(seq); w.u64(t); w.bytes(data)
        case let .micState(s):
            w.u8(0xE4)
            switch s {
            case .on: w.u8(1); w.u8(0)
            case .recording: w.u8(2); w.u8(0)
            case let .off(why): w.u8(0); w.u8(why)
            }
        }
        return w.data
    }

    static func read(type t: UInt8, _ r: inout ByteReader) throws -> SoundMessage {
        switch t {
        case 0xE0: return .caps(SoundCaps(rawValue: try r.u32()))
        case 0xE1: return .codec(try r.u8())
        case 0xE2: return .micConfig(try AudioConfig.read(&r))
        case 0xE3: return .micFrame(seq: try r.u32(), captureTimeUs: try r.u64(), data: r.restSlice())
        case 0xE4:
            let state = try r.u8(), why = try r.u8()
            switch state {
            case 1: return .micState(.on)
            case 2: return .micState(.recording)
            case 0: return .micState(.off(why: why))
            default: throw WireError.unknownMessage(t)
            }
        default: throw WireError.unknownMessage(t)
        }
    }
}

/// `SoundCaps.flags`.
public struct SoundCaps: OptionSet, Sendable {
    public let rawValue: UInt32
    public init(rawValue: UInt32) { self.rawValue = rawValue }
    /// The host can send Opus, so `AudioCodec` works.
    public static let opus = SoundCaps(rawValue: 1 << 0)
    /// It takes a microphone.
    public static let microphone = SoundCaps(rawValue: 1 << 1)
}

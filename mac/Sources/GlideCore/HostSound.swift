import Foundation

/// This Mac's sound toward the viewer (docs/PROTOCOL.md §3.2): one AudioConfig after the other, in the codec
/// the viewer asks for, and frames numbered throughout. The same as `Stream` in windows/src/host/audio.rs.
/// Used on one queue only.
public final class HostSound {
    /// Opus for stereo, and the least after sound had to be dropped.
    static let bits = (most: 128_000, least: 32_000)
    /// No more sound was dropped for this long: try twice as many bits again.
    static let moreBitsAfterUs: UInt64 = 60_000_000
    /// Drops closer together count as one.
    static let fewerBitsEveryUs: UInt64 = 5_000_000
    /// Nothing new to encode for so long: `flush`.
    public static let flushAfterUs: UInt64 = 40_000

    private let send: (HostMessage) -> Void
    private let log: (String) -> Void
    private var wanted = AudioCodec.pcmS16
    /// What the viewer was told.
    private var told: AudioConfig?
    private var seq: UInt32 = 0
    private var dropped: UInt32 = 0
    private var opus: OpusOut?
    private var packets: [OpusOut.Packet] = []
    /// The end of what was sent as PCM (20 ms), and the recording time just past it.
    private var sent: [Float] = []
    private var sentEndUs: UInt64 = 0
    /// Keep sending for a second after the last nonzero sample. Short rests keep their
    /// timing and the viewer has silence to play out instead of repeating the last note.
    private var tailFrames = 0
    private(set) var bitsPerSecond = HostSound.bits.most
    /// When that changed, and when sound was dropped, last.
    private var bitsAtUs: UInt64?
    private var droppedAtUs: UInt64?

    public init(send: @escaping (HostMessage) -> Void, log: @escaping (String) -> Void = { _ in }) {
        self.send = send
        self.log = log
    }

    /// The viewer's AudioCodec. One this Mac doesn't know changes nothing.
    public func want(codec: UInt8) {
        guard let c = AudioCodec(rawValue: codec), c != .off else { return }
        wanted = c
    }

    /// Whether the encoder holds something that `flush` brings out.
    public var isWaiting: Bool { opus.map { !$0.isFlushed } ?? false }

    /// The viewer muted this Mac, or turned it on again: what comes next follows a new AudioConfig.
    public func restart() {
        (told, opus) = (nil, nil)
        tailFrames = 0
        sent.removeAll()
        packets.removeAll()
    }

    /// At most 10 ms of sound: interleaved s16le, as `AudioPCM.packetize` made it.
    /// False only if the connection fell behind. Silence omitted on purpose isn't loss.
    @discardableResult
    public func piece(_ p: AudioPacket, rate: UInt32, channels: UInt8, now: UInt64, canSend: Bool = true) -> Bool {
        let codec = wanted == .opus && rate == Opus.rate && channels <= 2 ? AudioCodec.opus : .pcmS16
        let changed = told?.codec != codec || told?.sampleRate != rate || told?.channels != channels
        let silent = p.pcm.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in bytes.allSatisfy { $0 == 0 } }
        if silent && tailFrames == 0 && (!changed || !canSend) { return true }
        guard canSend else { dropped &+= 1; return false }
        if dropped > 0 {
            flush()
            sent.removeAll()
            seq &+= dropped
        }
        adapt(dropped > 0, now)
        dropped = 0
        // Even in silence announce the format, so the viewer can offer Mute.
        if changed { change(codec, rate, channels, at: p.captureUs) }
        if silent {
            guard tailFrames > 0 else { return true }
            tailFrames = max(0, tailFrames - p.frames)
        } else {
            tailFrames = Int(rate)
        }
        if let o = opus {
            var samples: [Float] = []
            PCM16.append(p.pcm, to: &samples)
            o.push(p.captureUs, samples, to: &packets)
            sendPackets()
            if tailFrames == 0 { flush() }
            return true
        }
        if tailFrames == 0 {
            // No need to prime a future encoder with silence.
            sent.removeAll()
        } else {
            PCM16.append(p.pcm, to: &sent)
            sent.removeFirst(max(sent.count - Int(rate) / 50 * Int(channels), 0))
            sentEndUs = p.captureUs &+ UInt64(p.frames) * 1_000_000 / UInt64(max(rate, 1))
        }
        frame(p.captureUs, p.pcm)
        return true
    }

    /// Nothing more comes for now.
    public func flush() {
        opus?.flush(to: &packets)
        sendPackets()
    }

    private func frame(_ us: UInt64, _ data: Data) {
        send(.audioFrame(seq: seq, captureTimeUs: us, data: data))
        seq &+= 1
    }

    private func sendPackets() {
        for p in packets { frame(p.captureUs, p.data) }
        packets.removeAll(keepingCapacity: true)
    }

    /// Goes on in another codec or format, without a hole if only the codec changes.
    private func change(_ codec: AudioCodec, _ rate: UInt32, _ channels: UInt8, at us: UInt64) {
        let sameSound = told?.sampleRate == rate && told?.channels == channels
        let rest = sameSound ? opus?.rest : nil, n = Int(channels)
        opus = codec == .opus ? OpusOut(channels: n, bitsPerSecond: bitsPerSecond * n / 2, voice: false) : nil
        if codec == .opus, opus == nil {
            log("audio: this Mac's Opus encoder doesn't work; staying with PCM")
            wanted = .pcmS16
        }
        let c = AudioConfig(codec: opus == nil ? .pcmS16 : .opus, sampleRate: rate, channels: channels,
                            frameSamples: opus == nil ? UInt16(clamping: rate / 100) : UInt16(Opus.frame))
        if c != told {
            told = c
            send(.audioConfig(c))
        }
        if let rest {
            let frames = rest.samples.count / n, most = max(Int(rate) / 100, 1)
            for from in stride(from: 0, to: frames, by: most) {
                frame(rest.captureUs + UInt64(from) * 1_000_000 / UInt64(rate), PCM16.data(rest.samples[(from * n)..<(min(from + most, frames) * n)]))
            }
        }
        if let o = opus, sameSound, !sent.isEmpty, max(us, sentEndUs) - min(us, sentEndUs) < 5_000 {
            // What the viewer has already, so that the encoder doesn't begin with a jump.
            let before = UInt64(sent.count / n) * 1_000_000 / UInt64(rate)
            o.push(us > before ? us - before : 0, sent, to: &packets)
        }
        sent.removeAll()
    }

    /// Fewer bits when sound had to be dropped, more again when that was a while ago.
    private func adapt(_ dropped: Bool, _ now: UInt64) {
        func ago(_ t: UInt64?) -> UInt64 { t.map { now > $0 ? now - $0 : 0 } ?? .max }
        if dropped { droppedAtUs = now }
        let new: Int
        if dropped, opus != nil, ago(bitsAtUs) >= Self.fewerBitsEveryUs {
            new = max(bitsPerSecond / 2, Self.bits.least)
        } else if bitsPerSecond < Self.bits.most, min(ago(droppedAtUs), ago(bitsAtUs)) >= Self.moreBitsAfterUs {
            new = bitsPerSecond * 2
        } else {
            return
        }
        bitsAtUs = now
        guard new != bitsPerSecond else { return }
        bitsPerSecond = new
        if let o = opus, let told { o.setBitsPerSecond(new * Int(told.channels) / 2) }
        log("audio: Opus at \(new / 1000) kbit/s")
    }
}

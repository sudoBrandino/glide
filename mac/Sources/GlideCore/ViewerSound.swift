import Foundation

/// One connection's sound (docs/PROTOCOL.md §3.2) without the output device, which
/// Sources/glide-host/Viewer/SoundPlayer.swift runs: which frames count, what they decode to, which codec to
/// ask for, and whether the output device is needed. The player makes sure that one thread at a time is in here.
public final class ViewerSound {
    /// The device is let go after this long without anything but silence: while it runs, macOS
    /// doesn't let the Mac go to sleep.
    public static let quietUs: UInt64 = 30_000_000
    /// How often a codec may be asked for.
    static let codecEveryUs: UInt64 = 900_000

    /// The audio thread plays from it: used here only inside `guarded`.
    public let buffer = JitterBuffer()
    private let guarded: (() -> Void) -> Void
    public private(set) var muted: Bool
    /// On iOS the audio session can be unavailable even though the user wants sound.
    private var outputEnabled: Bool
    /// The other computer sends sound (nothing older than Glide 0.9.6 on a PC does).
    public private(set) var offered = false
    /// From an AudioConfig until muting. What is still on its way after unmuting belongs to the old
    /// stream: only the host's next AudioConfig starts the new one.
    private var decoder: SoundDecoder?
    private var heardUs: UInt64?
    /// The host said that it has Opus (SoundCaps).
    private var hasOpus = false
    private var choice: CodecChoice
    private var measuredUs: UInt64?
    private var changes = Allowance()

    /// `guarded` runs what it's given while the audio thread waits. `only`: always ask for this codec.
    public init(muted: Bool, outputEnabled: Bool = true, only: AudioCodec? = nil, guarded: @escaping (() -> Void) -> Void = { $0() }) {
        self.muted = muted
        self.outputEnabled = outputEnabled
        self.guarded = guarded
        choice = CodecChoice(only: only)
    }

    /// Whether this device has a decoder for it. Every Mac that runs Glide does.
    public static var playsOpus: Bool { OpusDecoder(channels: 2) != nil }

    public func caps(_ c: SoundCaps) { hasOpus = c.contains(.opus) }

    public func config(_ said: AudioConfig, now: UInt64 = hostTimeMicros()) {
        // A host that changes it all the time isn't heard until it stops doing that.
        let c = changes.take(now) ? said : AudioConfig.off
        let sameFormat = decoder?.config.sampleRate == c.sampleRate && decoder?.config.channels == c.channels
        offered = c.isUsable
        decoder = muted ? nil : SoundDecoder(c)
        guard decoder != nil else {
            heardUs = nil
            guarded { buffer.reset(rate: buffer.rate) }
            return
        }
        // Only a codec change can join what is already buffered (§3.2).
        guarded { if sameFormat { buffer.newStream(rate: c.sampleRate) } else { buffer.reset(rate: c.sampleRate) } }
        if !sameFormat { heardUs = nil }
    }

    public func setMuted(_ on: Bool) {
        guard on != muted else { return }
        muted = on
        decoder = nil
        heardUs = nil
        guarded { buffer.reset(rate: buffer.rate) }
    }

    /// A device change or interruption doesn't start a new stream on the host. Keep the
    /// decoder, but never play the previous device's backlog on the next one.
    public func setOutputEnabled(_ on: Bool) {
        outputEnabled = on
        heardUs = nil
        guarded { buffer.reset(rate: buffer.rate) }
    }

    public func frame(seq: UInt32, captureUs: UInt64, data: Data, now: UInt64) {
        guard outputEnabled, let d = decoder else { return }
        guard d.decode(data) else { return guarded { buffer.malformed() } }
        let playing = outputRate(now: now) != nil, silent = d.isSilent
        if !silent { heardUs = now } else if !playing { return }
        guarded {
            if !playing { buffer.reset(rate: buffer.rate) }
            d.samples.withUnsafeBufferPointer { _ = buffer.push(seq: seq, captureUs: captureUs, samples: $0, channels: Int(d.config.channels), nowUs: now) }
        }
    }

    /// After each Pong: the codec to ask the host for, if that changes.
    public func codec(rttMs: Double, now: UInt64) -> AudioCodec? {
        guard hasOpus, measuredUs.map({ now >= $0 && now - $0 >= Self.codecEveryUs }) ?? true else { return nil }
        measuredUs = now
        var lost = 0, queue = 0.0
        guarded { (lost, queue) = (buffer.stats.lostPackets, buffer.queueMs(nowUs: now)) }
        return choice.measured(nowUs: now, rttMs: rttMs, lost: lost, queueMs: queue)
    }

    /// The sample rate the output device has to run at now, or nil if it isn't needed.
    public func outputRate(now: UInt64) -> UInt32? {
        guard let d = decoder, let h = heardUs, now < h + Self.quietUs else { return nil }
        return d.config.sampleRate
    }
}

/// How often the other computer may change something that costs work here: a device that opens and closes, a new
/// stream. Nobody does it that often who means it. The same as windows/src/audio/limit.rs.
struct Allowance {
    /// So many changes at once, and one more after each half second.
    private static let most: UInt64 = 20, eachUs: UInt64 = 500_000
    /// When all of it is there again.
    private var fullAtUs: UInt64 = 0

    /// Whether one more is all right now.
    mutating func take(_ nowUs: UInt64) -> Bool {
        let from = max(fullAtUs, nowUs)
        guard from - nowUs <= (Self.most - 1) * Self.eachUs else { return false }
        fullAtUs = from + Self.eachUs
        return true
    }
}

import Foundation

// The stats overlay of a session (⌃⌥⇧H). Unlike the Windows and Linux viewers'
// video payload counter, this meter includes other messages on the stream.

/// Running totals at one moment.
public struct SessionCounters: Equatable, Sendable {
    public var timeUs: UInt64 = 0
    /// Frames decoded and handed to the display.
    public var frames: UInt64 = 0
    /// This stream's decrypted messages plus UDP video datagrams as received.
    /// The main stream also carries shared traffic such as sound and files.
    public var bytes: UInt64 = 0
    /// Total decode time.
    public var decodeUs: UInt64 = 0

    public init(timeUs: UInt64 = 0, frames: UInt64 = 0, bytes: UInt64 = 0, decodeUs: UInt64 = 0) {
        self.timeUs = timeUs; self.frames = frames; self.bytes = bytes; self.decodeUs = decodeUs
    }
}

/// The totals of one picture feed, added to from the network and decoder threads.
public final class SessionMeter: @unchecked Sendable {
    private let lock = NSLock()
    private var c = SessionCounters()

    public init() {}
    public var receivedBytes: UInt64 { lock.withLock { c.bytes } }
    public func received(bytes: Int) { lock.withLock { c.bytes &+= UInt64(max(bytes, 0)) } }
    public func shown(decodeUs: UInt64) { lock.withLock { c.frames &+= 1; c.decodeUs &+= decodeUs } }
    public func sample(at timeUs: UInt64) -> SessionCounters {
        lock.withLock { var s = c; s.timeUs = timeUs; return s }
    }
}

public struct SessionRates: Equatable, Sendable {
    public var fps = 0.0
    public var mbps = 0.0
    /// Mean per frame; nil when no frame arrived.
    public var decodeMs: Double?

    public init(fps: Double = 0, mbps: Double = 0, decodeMs: Double? = nil) { self.fps = fps; self.mbps = mbps; self.decodeMs = decodeMs }

    public static func between(_ a: SessionCounters, _ b: SessionCounters) -> SessionRates {
        func diff(_ x: UInt64, _ y: UInt64) -> Double { y > x ? Double(y - x) : 0 }
        let dt = max(diff(a.timeUs, b.timeUs) / 1e6, 0.001)
        let frames = diff(a.frames, b.frames)
        return SessionRates(fps: frames / dt, mbps: diff(a.bytes, b.bytes) * 8 / dt / 1e6,
                            decodeMs: frames > 0 ? diff(a.decodeUs, b.decodeUs) / frames / 1000 : nil)
    }
}

public struct SessionStats: Equatable, Sendable {
    public var computer: String
    public var video: VideoConfig?
    public var rates = SessionRates()
    /// From the current feed's meter, independent of when the desktop overlay was opened.
    public var streamBytes: UInt64?
    public var rttMs: Double?
    /// The video comes over UDP.
    public var udp = false
    /// The session came about through a meeting point; nil = not, or not said.
    public var away: Away?
    /// Whether the picture shown has the 4:4:4 layer's pixels; nil = that layer isn't used.
    public var sharp: Bool?
    /// The size and frame rate asked for.
    public var view: (w: Int, h: Int) = (0, 0)
    public var maxFps = 0
    public var keyboardReleased = false
    /// nil = the other computer sends no sound.
    public var sound: Sound?

    public enum Sound: Equatable, Sendable {
        case muted, quiet
        /// `silentMs` and `bridgedMs`: how long nothing could be heard in all, and what was covered up.
        case playing(bufferMs: Double, dropouts: Int, silentMs: Double = 0, bridgedMs: Double = 0)
    }

    public enum Away: Equatable, Sendable {
        /// Directly between the two computers.
        case direct
        /// The server passes it on.
        case relayed
    }

    public init(computer: String) { self.computer = computer }

    public static func == (a: SessionStats, b: SessionStats) -> Bool { a.lines == b.lines }

    public var lines: [String] {
        func ms(_ v: Double?) -> String { v.map { String(format: "%.1f ms", $0) } ?? "–" }
        var out = ["Glide · \(computer)"]
        guard let v = video else { return out + ["not connected"] }
        if let streamBytes {
            out[0] += " · Stream received \(FileOffers.byteText(streamBytes))"
        }
        out.append(String(format: "%3.0f fps", rates.fps) + "   decode \(ms(rates.decodeMs))   rtt \(ms(rttMs))")
        let codec = v.codec == .hevc ? "HEVC" : "H.264", chroma = v.chroma == .yuv444 ? "4:4:4" : "4:2:0"
        out.append(String(format: "%.1f Mbps", rates.mbps) + " \(udp ? "UDP" : "TCP")   \(v.width)×\(v.height) \(codec) \(chroma)" + (sharp == true ? " + 4:4:4" : ""))
        out.append("asked for \(view.w)×\(view.h), up to \(maxFps) fps")
        switch away {
        case nil: break
        case .direct: out.append("from anywhere, directly")
        case .relayed: out.append("from anywhere, through the server")
        }
        switch sound {
        case nil: break
        case .muted: out.append("sound muted (\(ShortcutBindings.label(.mute)))")
        case .quiet: out.append("sound: nothing playing")
        case let .playing(ms, dropouts, _, _): out.append(String(format: "sound %.0f ms buffer   dropouts %d", ms, dropouts))
        }
        if keyboardReleased { out.append("keyboard released (\(ShortcutBindings.label(.releaseKeyboard)))") }
        return out
    }
}

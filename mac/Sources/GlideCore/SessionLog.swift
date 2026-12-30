import Foundation

// What the Mac viewer's log says about a session: one summary line a minute, one for the whole
// session at its end. Numbers and states only: never names, clipboard text, file names or typed
// keys. The same figures as the Windows viewer's (windows/src/session_log.rs). Delays come from the
// capture time every VideoFrame carries and the Ping/Pong clock estimate:
//
//   total     captured on the PC → handed to the display
//   pc+net    captured → received (encoding and network)
//   queue     received → decode start
//   decode    decode start → decoded

/// Durations in µs, in buckets about 3 % wide. Fixed size: a session of any length costs the same.
struct DelayHistogram {
    /// Each power of two is split into 32; the last bucket takes everything over 67 s.
    private static let sub: UInt64 = 32, count = 22 * 32
    private(set) var n: UInt64 = 0
    private var buckets = [UInt32](repeating: 0, count: count)

    mutating func add(_ us: UInt64) {
        var i = us
        if us >= Self.sub {
            let shift = UInt64(us.bitWidth - 1 - us.leadingZeroBitCount) - 5
            i = (shift + 1) * Self.sub + (us >> shift) - Self.sub
        }
        buckets[min(Int(i), Self.count - 1)] &+= 1
        n += 1
    }

    mutating func merge(_ o: DelayHistogram) {
        n += o.n
        for i in buckets.indices { buckets[i] &+= o.buckets[i] }
    }

    /// The `p`th percentile in µs (the middle of its bucket).
    func percentile(_ p: Double) -> Double? {
        guard n > 0 else { return nil }
        let rank = max(UInt64((p / 100 * Double(n)).rounded(.up)), 1)
        var seen: UInt64 = 0
        guard let at = buckets.firstIndex(where: { seen += UInt64($0); return seen >= rank }) else { return nil }
        let i = UInt64(at)
        if i < Self.sub { return Double(i) }
        let shift = i / Self.sub - 1
        return Double((i % Self.sub + Self.sub) << shift) + Double(UInt64(1) << shift) / 2
    }
}

/// The other computer's clock against this one's, from the quickest of the last 30 Pongs.
struct ClockOffset {
    private var samples: [(rtt: UInt64, offset: Int64)] = []

    mutating func pong(clientUs: UInt64, hostUs: UInt64, nowUs: UInt64) {
        guard nowUs >= clientUs else { return }
        let rtt = nowUs - clientUs
        samples.append((rtt, Int64(bitPattern: hostUs) &- Int64(bitPattern: clientUs &+ rtt / 2)))
        if samples.count > 30 { samples.removeFirst() }
    }

    /// The other computer's time in this one's; nil before the first Pong.
    func local(_ hostUs: UInt64) -> Int64? {
        samples.min { $0.rtt < $1.rtt }.map { Int64(bitPattern: hostUs) &- $0.offset }
    }
}

/// When a frame was captured and when it arrived, in this Mac's time.
public struct FrameArrival: Equatable, Sendable {
    /// nil until the clocks are compared, and for a refresh of an earlier capture.
    public var capturedUs: Int64?
    public var receivedUs: UInt64
    public init(capturedUs: Int64?, receivedUs: UInt64) { self.capturedUs = capturedUs; self.receivedUs = receivedUs }
}

/// The log lines of one connection. Fed from the network, decoder and main threads.
public final class SessionLog: @unchecked Sendable {
    /// How often a session logs a summary.
    public static let everyUs: UInt64 = 60_000_000
    /// A longer gap between two pictures is a still screen, not the frame rate.
    private static let movingUs: UInt64 = 250_000

    private struct Delays {
        var total = DelayHistogram(), net = DelayHistogram(), queue = DelayHistogram(), decode = DelayHistogram()
        /// Between pictures while they move.
        var interval = DelayHistogram()

        mutating func merge(_ o: Delays) {
            total.merge(o.total); net.merge(o.net); queue.merge(o.queue); decode.merge(o.decode); interval.merge(o.interval)
        }
    }

    private struct Totals {
        var t: UInt64 = 0
        var received: UInt64 = 0, shown: UInt64 = 0, bytes: UInt64 = 0
        var keyframeRequests: UInt64 = 0, decodeErrors: UInt64 = 0, lostFrames: UInt64 = 0, resyncs: UInt64 = 0
        var udpUs: UInt64 = 0
    }

    private let lock = NSLock()
    private var now = Totals(), first = Totals(), last = Totals()
    private var delays = Delays(), all = Delays()
    private var clock = ClockOffset()
    private var shownAt: UInt64?
    /// Since when the video comes over UDP.
    private var udpSince: UInt64?

    public init() {}

    /// The stream starts: before that nothing is counted.
    public func start(atUs t: UInt64) {
        lock.withLock {
            first.t = t
            last = first
            now = first
        }
    }

    public func pong(clientUs: UInt64, hostUs: UInt64, nowUs: UInt64) {
        lock.withLock { clock.pong(clientUs: clientUs, hostUs: hostUs, nowUs: nowUs) }
    }

    public func received(captureUs: UInt64, refresh: Bool, nowUs: UInt64) -> FrameArrival {
        lock.withLock {
            now.received += 1
            return FrameArrival(capturedUs: refresh ? nil : clock.local(captureUs), receivedUs: nowUs)
        }
    }

    /// A picture went to the display at `t`, `decodeUs` after its decoding began.
    public func shown(_ a: FrameArrival, decodeUs: UInt64, atUs t: UInt64) {
        lock.withLock {
            now.shown += 1
            if let s = shownAt, t >= s, t - s <= Self.movingUs { delays.interval.add(t - s) }
            shownAt = t
            // The clock estimate can be off by a fraction of a millisecond: never below zero.
            func since(_ c: Int64, _ e: UInt64) -> UInt64 { let (d, o) = Int64(clamping: e).subtractingReportingOverflow(c); return o ? 0 : UInt64(max(d, 0)) }
            if let c = a.capturedUs {
                delays.net.add(since(c, a.receivedUs))
                delays.total.add(since(c, t))
            }
            delays.decode.add(decodeUs)
            let here = t >= a.receivedUs ? t - a.receivedUs : 0
            delays.queue.add(here >= decodeUs ? here - decodeUs : 0)
        }
    }

    public func keyframeRequested() { lock.withLock { now.keyframeRequests += 1 } }
    public func decodeFailed() { lock.withLock { now.decodeErrors += 1 } }
    public func udpLost(frames: Int, resyncs: Int) {
        lock.withLock { now.lostFrames += UInt64(max(frames, 0)); now.resyncs += UInt64(max(resyncs, 0)) }
    }

    public func videoPath(udp: Bool, atUs t: UInt64) {
        lock.withLock {
            settle(t)
            udpSince = udp ? t : nil
        }
    }

    private func settle(_ t: UInt64) {
        now.t = max(t, first.t)
        if let u = udpSince, t > u { now.udpUs += t - u; udpSince = t }
    }

    /// How things are when a line is written. `bytes`: received so far.
    public struct State: Sendable {
        public var bytes: UInt64
        public var video: VideoConfig?
        public var rttMs: Double?
        public var sound: SessionStats.Sound?
        public init(bytes: UInt64, video: VideoConfig?, rttMs: Double?, sound: SessionStats.Sound?) {
            self.bytes = bytes; self.video = video; self.rttMs = rttMs; self.sound = sound
        }
    }

    /// The line for the time since the last one, once a minute has passed.
    public func periodIfDue(atUs t: UInt64, _ s: State) -> String? {
        lock.withLock {
            guard t >= last.t + Self.everyUs else { return nil }
            settle(t)
            now.bytes = s.bytes
            defer { last = now; all.merge(delays); delays = Delays() }
            return Self.line("session", last, now, delays, s)
        }
    }

    /// The line for the whole session.
    public func total(atUs t: UInt64, _ s: State) -> String {
        lock.withLock {
            settle(t)
            now.bytes = s.bytes
            var d = all
            d.merge(delays)
            // One picture before a stall can round to 0.0 fps.
            return Self.line("session total", first, now, d, s)
                + "; frames received \(now.received - first.received), shown \(now.shown - first.shown)"
        }
    }

    /// How long the session has lasted.
    public func lasted(atUs t: UInt64) -> String { lock.withLock { Self.duration(t > first.t ? t - first.t : 0) } }

    static func duration(_ us: UInt64) -> String {
        let s = (us + 500_000) / 1_000_000
        if s < 60 { return "\(s) s" }
        return s < 3600 ? "\(s / 60) min \(s % 60) s" : "\(s / 3600) h \(s / 60 % 60) min"
    }

    private static func line(_ label: String, _ a: Totals, _ b: Totals, _ d: Delays, _ s: State) -> String {
        let us = Double(max(b.t - a.t, 1)), secs = us / 1e6
        func f(_ v: Double, _ digits: Int = 1) -> String { String(format: "%.\(digits)f", v) }
        func per(_ x: UInt64, _ y: UInt64) -> String { f(Double(x - y) / secs) }
        func stage(_ name: String, _ h: DelayHistogram) -> String {
            func ms(_ p: Double) -> String { h.percentile(p).map { f($0 / 1000) } ?? "–" }
            return "\(name) \(ms(50))/\(ms(95))"
        }
        let share = Int((100 * Double(b.udpUs - a.udpUs) / us).rounded())
        let path = share <= 0 ? "TCP" : share >= 100 ? "UDP" : "UDP \(share)% of the time"
        let video = s.video.map { "\($0.width)x\($0.height) \($0.codec == .hevc ? "HEVC" : "H.264") \($0.chroma == .yuv444 ? "4:4:4" : "4:2:0")" } ?? "no video"
        // The median gap between pictures: 120 or 60 while they move, however long the screen was still.
        let moving = d.interval.percentile(50).flatMap { $0 > 0 ? ", \(f(1e6 / $0, 0)) while moving" : nil } ?? ""
        let sound: String
        switch s.sound {
        case nil: sound = "no sound stream"
        case .muted: sound = "sound muted"
        case .quiet: sound = "sound: nothing playing"
        case let .playing(ms, dropouts, silent, bridged):
            sound = "sound \(f(ms, 0)) ms, dropouts \(dropouts)" + (dropouts > 0 ? " (\(f(silent / 1000)) s silent, \(f(bridged / 1000)) s bridged)" : "")
        }
        return "\(label) \(duration(b.t - a.t)): \(path), \(video), \(per(b.shown, a.shown)) fps shown of \(per(b.received, a.received)) received\(moving), "
            + "\(f(Double(b.bytes >= a.bytes ? b.bytes - a.bytes : 0) * 8 / 1e6 / secs)) Mbps; "
            + "delay p50/p95 ms: \(stage("total", d.total)), \(stage("pc+net", d.net)), \(stage("queue", d.queue)), \(stage("decode", d.decode)), "
            + "rtt \(s.rttMs.map { f($0) } ?? "–"); "
            + "UDP frames lost \(b.lostFrames - a.lostFrames), keyframe requests \(b.keyframeRequests - a.keyframeRequests) + \(b.resyncs - a.resyncs) over UDP, "
            + "decode errors \(b.decodeErrors - a.decodeErrors); \(sound)"
    }
}

/// Whether a session decodes while its window can't be seen. Switching to or from full screen, or
/// another window passing over it, hides it only for a moment: decoding goes on that long, so the
/// picture is there when the window is. Hidden for longer, it stops, and a fresh picture is asked for
/// when the window comes back.
public struct HiddenWindow: Equatable, Sendable {
    public static let graceSeconds = 3.0
    public enum Step: Equatable, Sendable {
        case none
        /// Call `graceOver` in `graceSeconds`.
        case wait
        /// Visible again, and nothing was missed.
        case show
        /// Visible again after decoding had stopped: ask for a keyframe.
        case resume
    }

    private enum State: Equatable { case visible, hidden(Int), stopped }
    private var state: State
    private var turn = 0

    /// A new connection. Nothing is decoded for a window that is hidden already.
    public init(visible: Bool) { state = visible ? .visible : .stopped }

    public var decodes: Bool { state != .stopped }

    public mutating func changed(visible: Bool) -> Step {
        switch (state, visible) {
        case (.visible, false):
            turn += 1
            state = .hidden(turn)
            return .wait
        case (.hidden, true): state = .visible; return .show
        case (.stopped, true): state = .visible; return .resume
        default: return .none
        }
    }

    /// Which hiding a wait belongs to.
    public var waiting: Int? { if case let .hidden(t) = state { return t }; return nil }

    /// The grace of that hiding is over. True = stop decoding.
    public mutating func graceOver(_ hiding: Int) -> Bool {
        guard state == .hidden(hiding) else { return false }
        state = .stopped
        return true
    }
}

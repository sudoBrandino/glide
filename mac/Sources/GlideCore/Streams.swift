import CoreGraphics
import Foundation

// Every display at once (PROTOCOL.md §13): the messages, and the two rules that every viewer follows
// alike: where a drag goes that leaves its window (`DisplayDesk.cross`), and which monitor each display
// gets in full screen (`DisplayDesk.arrange`). The reference is tools/glide_streams.py.

public enum StreamMessage: Equatable, Sendable {
    /// H→C: the host sends this many extra streams at most.
    case caps(max: UInt8)
    /// C→H: stream 0 goes on (`display` 0), or an extra stream starts.
    case open(stream: UInt8, display: UInt32, viewW: UInt16, viewH: UInt16)
    /// C→H: an extra stream ends, or stream 0 pauses.
    case close(stream: UInt8)
    /// H→C.
    case state(stream: UInt8, open: Bool, display: UInt32, reason: UInt8)
    /// Either way: one message about an extra stream.
    case data(stream: UInt8, inner: Data)
    /// C→H: the display the user works on.
    case focus(stream: UInt8)

    /// Whose messages.
    public enum From: Sendable { case host, viewer }

    /// Why a stream closed.
    public enum Reason: UInt8, Sendable {
        case asked = 0
        case noDisplay = 1
        case taken = 2
        case full = 3
        case failed = 4
        /// One this version doesn't know counts as `failed`.
        public init(wire: UInt8) { self = Reason(rawValue: wire) ?? .failed }
    }

    public static let version: UInt8 = 1
    /// The highest stream number. 0 is the main stream.
    public static let maxStream: UInt8 = 15
    /// All of this section's types, used or not.
    public static let types: ClosedRange<UInt8> = 0xE8...0xEF

    /// What a StreamData may carry. Everything else is dropped, so nothing gets past a check by being
    /// wrapped.
    public static func mayCarry(_ type: UInt8, from: From) -> Bool {
        switch from {
        case .host: return [0x03, 0x04, 0x40, 0x41, 0xB0, 0xB2].contains(type)
        case .viewer: return [0x10, 0x15, 0x1B, 0x1C, 0x20, 0xB1, 0xB3].contains(type)
        }
    }

    public var encoded: Data {
        switch self {
        case let .caps(max): return Data([0xE8, Self.version, max])
        case let .open(stream, display, w, h):
            var o = ByteWriter(capacity: 10)
            o.u8(0xE9); o.u8(stream); o.u32(display); o.u16(w); o.u16(h)
            return o.data
        case let .close(stream): return Data([0xEA, stream])
        case let .state(stream, open, display, reason):
            var o = ByteWriter(capacity: 8)
            o.u8(0xEB); o.u8(stream); o.u8(open ? 1 : 0); o.u32(display); o.u8(reason)
            return o.data
        case let .data(stream, inner):
            var o = ByteWriter(capacity: 2 + inner.count)
            o.u8(0xEC); o.u8(stream); o.bytes(inner)
            return o.data
        case let .focus(stream): return Data([0xED, stream])
        }
    }

    /// Throws for everything that is to be dropped.
    public static func decode(_ d: Data, from: From) throws -> StreamMessage {
        var r = ByteReader(d)
        let t = try r.u8(), host = from == .host
        let m: StreamMessage, stream: UInt8
        switch t {
        case 0xE8 where host:
            let v = try r.u8(), max = try r.u8()
            guard v == version, (1...maxStream).contains(max) else { throw WireError.malformed("StreamCaps") }
            (m, stream) = (.caps(max: max), 0)
        case 0xEB where host:
            stream = try r.u8()
            let open = try r.u8()
            guard open <= 1 else { throw WireError.malformed("StreamState") }
            m = .state(stream: stream, open: open == 1, display: try r.u32(), reason: try r.u8())
        case 0xE9 where !host:
            stream = try r.u8()
            m = .open(stream: stream, display: try r.u32(), viewW: try r.u16(), viewH: try r.u16())
        case 0xEA where !host:
            stream = try r.u8()
            m = .close(stream: stream)
        case 0xED where !host:
            stream = try r.u8()
            m = .focus(stream: stream)
        case 0xEC:
            stream = try r.u8()
            let inner = r.restSlice()
            guard stream != 0, let type = inner.first, mayCarry(type, from: from) else { throw WireError.malformed("StreamData") }
            m = .data(stream: stream, inner: inner)
        default: throw WireError.unknownMessage(t)
        }
        guard r.remaining == 0, stream <= maxStream else { throw WireError.malformed("stream message") }
        return m
    }
}

extension DisplayDescriptor {
    /// Its place on the desk, in points.
    var frame: DisplayDesk.Place { .init(x: Int(x), y: Int(y), w: Int(width), h: Int(height)) }
}

public enum DisplayDesk {
    public struct Place: Equatable, Sendable {
        public var x, y, w, h: Int
        public init(x: Int, y: Int, w: Int, h: Int) { self.x = x; self.y = y; self.w = w; self.h = h }
    }

    /// The pointer on `display`, normalized over it.
    public struct Spot: Equatable, Sendable {
        public var display: UInt32
        public var x, y: Double
        public init(display: UInt32, x: Double, y: Double) { self.display = display; self.x = x; self.y = y }
    }

    /// Where the pointer is after leaving the window of `from.display`: on the display beside it on the
    /// other computer's desk, if that has a stream.
    public static func cross(_ displays: [DisplayDescriptor], shown: (UInt32) -> Bool, from: Spot) -> Spot {
        if (0...1).contains(from.x), (0...1).contains(from.y) { return from }
        if let d = displays.first(where: { $0.id == from.display }) {
            let px = Double(d.x) + from.x * Double(d.width), py = Double(d.y) + from.y * Double(d.height)
            for d in displays where shown(d.id) {
                let (dx, dy, w, h) = (Double(d.x), Double(d.y), Double(d.width), Double(d.height))
                if dx <= px, px < dx + w, dy <= py, py < dy + h { return Spot(display: d.id, x: (px - dx) / w, y: (py - dy) / h) }
            }
        }
        return Spot(display: from.display, x: min(max(from.x, 0), 1), y: min(max(from.y, 0), 1))
    }

    /// Only so many displays and monitors are arranged.
    private static let maxArranged = 8
    /// What a tall display on a wide monitor costs, or the other way round.
    private static let turned = 300

    private static func places(_ r: [Place]) -> [(x: Int, y: Int, tall: Bool)] {
        let x0 = r.map(\.x).min() ?? 0, y0 = r.map(\.y).min() ?? 0
        let w = (r.map { $0.x + $0.w }.max() ?? 0) - x0, h = (r.map { $0.y + $0.h }.max() ?? 0) - y0
        let s = max(w, h, 1)
        return r.map { ((2 * ($0.x - x0) + $0.w + s - w) * 500 / s, (2 * ($0.y - y0) + $0.h + s - h) * 500 / s, $0.h > $0.w) }
    }

    /// For full screen: the monitor for each display, so that neighbours stay neighbours. nil = there
    /// aren't enough monitors. `monitors` begins with the one where the user asked for it.
    public static func arrange(_ displays: [Place], on monitors: [Place]) -> [Int?] {
        let ds = Array(displays.prefix(maxArranged)), ms = Array(monitors.prefix(maxArranged))
        var best = (cost: Int.max, got: [Int?](repeating: nil, count: displays.count))
        guard !ds.isEmpty, !ms.isEmpty else { return best.got }
        func cost(_ got: [Int?]) -> Int {
            let pairs = zip(ds, got).compactMap { d, m in m.map { (d, ms[$0]) } }
            return zip(places(pairs.map(\.0)), places(pairs.map(\.1))).reduce(0) { sum, p in
                sum + abs(p.0.x - p.1.x) + abs(p.0.y - p.1.y) + (p.0.tall != p.1.tall ? turned : 0)
            }
        }
        // In the order of the tie rule: among equals the first one found stays.
        func tryAll(_ got: [Int?], spare: Int) {
            if got.count == ds.count {
                let c = cost(got)
                if c < best.cost { best = (c, got) }
                return
            }
            for k in ms.indices where !got.contains(k) { tryAll(got + [k], spare: spare) }
            if spare > 0 { tryAll(got + [nil], spare: spare - 1) }
        }
        tryAll([], spare: ds.count - min(ds.count, ms.count))
        return best.got + [Int?](repeating: nil, count: displays.count - ds.count)
    }
}

/// How the displays of one session share the encoder and the network (§13, *Limits* and *When it gets
/// tight*; the same rules as windows/src/host/share.rs). The stream the user works on goes first: the
/// others get what is left of the pixel budget, and slow down step by step while the first one comes up
/// short. Not thread-safe.
public struct StreamShare: Sendable {
    /// What every display gets while the encoder has to be shared. One more that would leave them less is refused.
    public static let sharedFps = 15
    /// No stream gets less than this while the one in use comes up short.
    public static let minFps = 5
    public static let minBps = 2_000_000
    /// Each step halves the others' frame rate and bitrate.
    private static let maxStep = 3
    private static let windowUs: UInt64 = 500_000
    /// Calm for this long: one step back. Doubled each time that brings the shortage back at once.
    private static let calmUs: UInt64 = 5_000_000, calmMaxUs: UInt64 = 60_000_000
    /// With an encoder in the graphics card: four 4K displays at 60 fps.
    public static let hardwareBudget = 2_000_000_000
    /// Where the processor encodes (an Intel virtual machine): as the other hosts' `PER_CORE`; not measured on a Mac.
    public static func processorBudget(threads: Int) -> Int { threads * 40_000_000 }

    public struct Limit: Equatable, Sendable {
        public var fps: Int
        /// The bitrate is halved this many times.
        public var step: Int
        public init(fps: Int, step: Int) { self.fps = fps; self.step = step }
        public func bps(_ full: Int) -> Int { max(full >> step, min(StreamShare.minBps, full)) }
    }

    private struct Stream { var pixels: Int, fps: Int }
    private struct Tight {
        var step = 0, seen = 0, short = 0
        var window: UInt64, calm: UInt64
        var wait = StreamShare.calmUs
        /// The last step back.
        var eased: UInt64?
        init(_ now: UInt64) { window = now; calm = now }

        mutating func note(_ isShort: Bool?, _ now: UInt64) {
            if let isShort { seen += 1; if isShort { short += 1 } }
            guard now >= window + StreamShare.windowUs else { return }
            // One late picture is nothing; a quarter of them is a shortage.
            let tight = short >= 2 && short * 4 >= seen
            (window, seen, short) = (now, 0, 0)
            if tight {
                step = min(step + 1, StreamShare.maxStep)
                if let e = eased, now < e + StreamShare.calmUs { wait = min(wait * 2, StreamShare.calmMaxUs) }
                eased = nil
                calm = now
            } else if step > 0, now >= calm + wait {
                step -= 1
                (calm, eased) = (now, now)
            } else if step == 0, now >= calm + StreamShare.calmMaxUs {
                wait = StreamShare.calmUs
            }
        }
    }

    public var budget: Int
    private var streams: [UInt8: Stream] = [:]
    private var focused: UInt8 = 0
    private var tight = Tight(0)

    public init(budget: Int = hardwareBudget) { self.budget = budget }

    /// `stream` encodes pictures of this size, up to `fps` of them each second.
    public mutating func set(_ stream: UInt8, w: Int, h: Int, fps: Int) { streams[stream] = Stream(pixels: w * h, fps: fps) }
    public mutating func remove(_ stream: UInt8) { streams[stream] = nil }
    public mutating func focus(_ stream: UInt8) { focused = stream }

    /// Whether one more stream leaves every one of them `sharedFps`. The first one always fits.
    public func fits(w: Int, h: Int) -> Bool {
        streams.isEmpty || streams.values.reduce(w * h) { $0 + $1.pixels } * Self.sharedFps <= budget
    }

    /// The stream in use, or the first one while that is closed.
    private var first: UInt8? { streams[focused] != nil ? focused : streams.keys.min() }

    /// The stream in use has no limit, as if it were alone: if that is too much, it comes up short, and the
    /// others step down.
    public func limit(_ stream: UInt8, fps: Int) -> Limit {
        let first = first
        if first == stream || streams.count < 2 { return Limit(fps: fps, step: 0) }
        let used = first.flatMap { streams[$0] }.map { $0.pixels * $0.fps } ?? 0
        let others = streams.reduce(0) { $1.key == first ? $0 : $0 + $1.value.pixels }
        let left = max(0, budget - used) / max(others, 1)
        return Limit(fps: max(min(fps, max(left, Self.sharedFps)) >> tight.step, min(fps, Self.minFps)), step: tight.step)
    }

    /// How the latest picture of `stream` fared: `short` = it had to wait for the network or the
    /// encoder, nil = there is no new one. Counts only for the stream in use, and only while there are
    /// others.
    public mutating func note(_ stream: UInt8, short: Bool?, nowUs: UInt64) {
        if streams.count < 2 { tight = Tight(nowUs) } else if first == stream { tight.note(short, nowUs) }
    }
}

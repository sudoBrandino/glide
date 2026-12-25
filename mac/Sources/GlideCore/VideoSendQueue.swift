import Foundation

/// The host's queue of encoded video frames that are not yet on the wire (Session).
///
/// Records are encrypted with a counter nonce when they're handed to the channel, so a frame the
/// channel has taken can never be dropped again. Frames therefore wait here, unsealed, while the
/// link is backed up, and only go to the channel while it keeps up. A frame that waits here can
/// still be dropped when it turns stale:
/// - a base keyframe replaces the whole picture, so every frame queued before it is stale;
/// - a capture restart (new `VideoConfig`) makes every queued frame stale: the new capture
///   starts with its own keyframe, and frames of the old config must not follow the new one.
///
/// "Backed up" is measured by age, not bytes, so it adapts to any link speed: a video record the
/// channel took more than `maxAgeUs` ago that the network stack still hasn't processed means the
/// socket buffer is full. The fixed 6 MiB byte limit this replaces let a slow link queue
/// seconds of video (a 4K keyframe storm measured 3.9 s from enqueue to the viewer).
///
/// Not thread-safe: the owner serializes access.
public struct VideoSendQueue<Item> {
    public struct Entry {
        public let item: Item
        public let bytes: Int
        public let baseKeyframe: Bool
    }

    /// Frames waiting to be handed to the channel, oldest first.
    public private(set) var queued: [Entry] = []
    /// Video records the channel took that the network stack hasn't processed yet.
    private var handed: [(token: UInt64, atUs: UInt64, keyframe: Bool)] = []
    private var nextToken: UInt64 = 0
    /// Frames dropped as stale since the last `takeDropped()`.
    public private(set) var dropped = 0

    /// How long a handed record may stay unprocessed before the link counts as backed up.
    public let maxAgeUs: UInt64
    /// Bytes in the channel (all messages) past which no new frame is encoded.
    public let maxChannelBytes: Int

    public init(maxAgeUs: UInt64 = 50_000, maxChannelBytes: Int = 6 * 1024 * 1024) {
        self.maxAgeUs = maxAgeUs
        self.maxChannelBytes = maxChannelBytes
    }

    public var isEmpty: Bool { queued.isEmpty }
    public var queuedBytes: Int { queued.reduce(0) { $0 + $1.bytes } }
    public var handedCount: Int { handed.count }

    /// Queues an encoded frame. A base keyframe drops everything queued before it (returned count).
    @discardableResult
    public mutating func push(_ item: Item, bytes: Int, baseKeyframe: Bool) -> Int {
        var n = 0
        if baseKeyframe, !queued.isEmpty {
            n = queued.count
            queued.removeAll()
            dropped += n
        }
        queued.append(Entry(item: item, bytes: bytes, baseKeyframe: baseKeyframe))
        return n
    }

    /// The capture restarted: every queued frame is stale. Returns how many were dropped.
    @discardableResult
    public mutating func dropAll() -> Int {
        let n = queued.count
        queued.removeAll()
        dropped += n
        return n
    }

    public mutating func takeDropped() -> Int {
        defer { dropped = 0 }
        return dropped
    }

    /// The oldest handed record has waited longer than `maxAgeUs`.
    public func backedUp(nowUs: UInt64) -> Bool {
        guard let oldest = handed.first else { return false }
        return nowUs >= oldest.atUs && nowUs - oldest.atUs > maxAgeUs
    }

    /// Whether encoding another frame is worthwhile: nothing is waiting here, the link keeps up,
    /// and the channel isn't full of other traffic (files, clipboard).
    public func canEncode(nowUs: UInt64, channelBytesInFlight: Int) -> Bool {
        queued.isEmpty && !backedUp(nowUs: nowUs) && channelBytesInFlight < maxChannelBytes
    }

    /// The next frame to hand to the channel now, or nil while the link is backed up. Pass the
    /// token to `processed` once the network stack has taken the record.
    public mutating func next(nowUs: UInt64) -> (item: Item, token: UInt64)? {
        guard !queued.isEmpty, !backedUp(nowUs: nowUs) else { return nil }
        let e = queued.removeFirst()
        nextToken &+= 1
        handed.append((nextToken, nowUs, e.baseKeyframe))
        return (e.item, nextToken)
    }

    /// The network stack processed (or failed) the record handed with `token`.
    public mutating func processed(_ token: UInt64) {
        handed.removeAll { $0.token == token }
    }

    /// A base keyframe is queued here or still being taken by the network stack: the viewer
    /// can't have received it yet, so a keyframe it asks for now is already on its way.
    public var keyframeUnsent: Bool {
        queued.contains { $0.baseKeyframe } || handed.contains { $0.keyframe }
    }
}

/// How much may be on its way before more only adds delay: for what a viewer uploads. The host's video
/// goes by `TcpLine`.
///
/// `VideoSendQueue` sees the records the network stack hasn't taken; once taken they sit in the
/// kernel's socket buffer, which autotunes to megabytes, until the viewer acknowledges them
/// (`SecureChannel.socketUnackedBytes`). This tracks the link's drain rate while it is the
/// bottleneck and allows `targetUs` of backlog at that rate (at least `floorBytes`, so a frame
/// and the bytes on the wire always fit). It matters where the link buffers a lot (bufferbloat:
/// a big congestion window, all of it unacknowledged); `glide-host --encode-bench 6 --send-sim`
/// measures the send path against a loopback reader held to a link rate.
public struct LinkBacklog: Sendable {
    public let floorBytes: Int
    public let targetUs: UInt64
    /// Drain rate (bytes/s) measured the last time the link was backed up; nil until then.
    public private(set) var rate: Double?
    private var window: (us: UInt64, acked: Int)?
    /// Rate windows shorter than this are too noisy (ACK clocking).
    private let minWindowUs: UInt64 = 100_000

    public init(floorBytes: Int = 128 * 1024, targetUs: UInt64 = 100_000) {
        self.floorBytes = floorBytes
        self.targetUs = targetUs
    }

    /// Bytes allowed on the way (socket buffer + channel + send queue).
    public var budget: Int {
        guard let rate else { return max(floorBytes, 1024 * 1024) }
        return max(floorBytes, Int(rate * Double(targetUs) / 1e6))
    }

    /// `processedTotal`: every byte the network stack has taken so far; `unacked`: bytes in the
    /// socket buffer the peer hasn't acknowledged. Measures the rate only while the backlog shows
    /// the link (not the sender) is the limit.
    public mutating func sample(nowUs: UInt64, processedTotal: Int, unacked: Int) {
        let acked = processedTotal - unacked
        guard unacked >= floorBytes / 2 else { window = nil; return }
        guard let w = window else { window = (nowUs, acked); return }
        guard nowUs > w.us, nowUs - w.us >= minWindowUs else { return }
        let r = Double(max(0, acked - w.acked)) / (Double(nowUs - w.us) / 1e6)
        rate = rate.map { 0.6 * $0 + 0.4 * r } ?? r
        window = (nowUs, acked)
    }

    /// Whether `pending` bytes on the way (socket + channel + queued) exceed the budget.
    public func backedUp(pending: Int) -> Bool { pending >= budget }
}

import Foundation

/// What a line turned out to be: for the next path, or the viewer's next connection.
public struct LineKnown: Equatable, Sendable {
    public var bitrate: Int
    /// bits/s. nil = it never was too slow.
    public var capacity: Double?
    /// The shortest round trip, µs.
    public var rtt: UInt64?

    public init(bitrate: Int, capacity: Double?, rtt: UInt64?) {
        self.bitrate = bitrate
        self.capacity = capacity
        self.rtt = rtt
    }
}

/// One look at the line. Bytes count from its beginning.
public struct LineSeen: Sendable {
    public var sent: UInt64 = 0
    /// Of those, up to the newest that arrived.
    public var passed: UInt64 = 0
    public var arrived: UInt64 = 0
    /// How long ago the newest that arrived was sent, if this says how long it took.
    public var rtt: UInt64?
    /// How much longer than usual the viewer says it takes, µs.
    public var delay: UInt32 = 0
    /// Datagrams: sent up to the newest that arrived, and arrived (it wraps).
    public var datagrams: (highest: UInt64, packets: UInt32)?

    public init(sent: UInt64 = 0, passed: UInt64 = 0, arrived: UInt64 = 0, rtt: UInt64? = nil, delay: UInt32 = 0,
                datagrams: (highest: UInt64, packets: UInt32)? = nil) {
        self.sent = sent
        self.passed = passed
        self.arrived = arrived
        self.rtt = rtt
        self.delay = delay
        self.datagrams = datagrams
    }
}

/// Finds out what a line carries (PROTOCOL.md §9.8): how much may be under way, and the encoder's
/// bitrate. Starts carefully, doubles with every round trip while the line keeps up, and once it
/// doesn't, stays just below what it was seen to carry. The same rules on UDP and TCP, and the same as
/// `Rate` in windows/src/udp/rate.rs: docs/rate-vectors.json holds both to it. Times are µs of one
/// monotonic clock.
public struct LineRate: Sendable {
    public static let floorBps = 1_000_000
    /// Loss is judged over a window of at least `window` and `windowPackets`, and at most `windowMax`;
    /// one that long is judged however few datagrams it holds.
    static let lossWindow: UInt64 = 200_000
    static let windowPackets: UInt64 = 100
    static let windowMax: UInt64 = 2_000_000
    /// With fewer datagrams nothing is lowered: on an idle path, one lost keepalive is no evidence of
    /// congestion, and a few hundred bytes don't measure a line.
    static let sparse: UInt64 = 20
    static let lossyAtFloorUs: UInt64 = 2_000_000
    /// What may be under way on a line that nothing is known about, and the least at any time.
    static let first = 32_768.0
    static let least = 16_384.0
    /// The queue that a full window makes in front of a slow line, µs.
    static let queueUs = 30_000.0
    /// Besides the round trip, what passes until a report comes: µs.
    static let report = 20_000.0
    /// A line's speed is measured while it is busy for so long, over so many reports.
    static let busyUs: UInt64 = 100_000
    static let busyReports = 5
    /// One that stands still for longer (Wi-Fi does) isn't slow: what it takes on after counts.
    static let pause: UInt64 = 30_000
    /// The bitrate for a line that was measured: its queue has to get empty.
    static let below = 0.85
    /// After a line turned out slow: how long before its bitrate tries for more than that.
    static let hold: UInt64 = 5_000_000
    /// The shortest round trip is one of the last 10 to 20 s.
    static let baseAge: UInt64 = 10_000_000

    /// Over 5% by more than two standard deviations: a few percent of random loss, which NACKs repair,
    /// crosses 5% by chance in a small window, and would ratchet the bitrate down.
    public static func congested(lost: Double, sent: Double) -> Bool {
        lost > 0.05 * sent + 2 * (0.05 * 0.95 * sent).squareRoot()
    }

    private struct Sample { var at: UInt64, highest: UInt64, packets: UInt32, arrived: UInt64 }

    /// The line has a queue without a break.
    private struct Busy {
        var sent: UInt64, arrived: UInt64
        var time: UInt64 = 0
        /// How long nothing has arrived.
        var quiet: UInt64 = 0
        var reports = 0
        /// More was to be sent than the line took.
        var limited = false
        /// What it carried in the time before this one, on TCP.
        var before = 0.0
    }

    public private(set) var ceiling: Int
    public private(set) var bitrate = 1
    private var capacity: Double?
    /// Bytes that may be under way.
    private var window = first
    /// A queue of more than `high` is too long, one below `low` is none.
    private let high: UInt64, low: UInt64
    let noise: UInt64
    private let tcp: Bool
    /// Loss in the last judged window, and the queue seen last, µs.
    public private(set) var loss: Double?
    public private(set) var delay: UInt32 = 0
    /// The shortest round trip in this and in the last `baseAge`, and when this began.
    private var baseNow: UInt64?, baseBefore: UInt64?
    private var baseSince: UInt64 = 0
    private var last: (at: UInt64, seen: LineSeen)?
    /// A round ends when what had been sent at its start has passed. The most under way in it.
    private var round: UInt64 = 0
    private var most: UInt64 = 0
    private var busy: Busy?
    private var cleanSince: UInt64?
    /// The last cut: when, and what had been sent.
    private var cut: (at: UInt64, sent: UInt64)?
    /// Cuts in a row that left the queue as long as it was.
    private var vain: (count: Int, queue: UInt64) = (0, 0)
    /// The first and the newest judged window with over 20% loss at the floor.
    private var lossy: (first: UInt64, last: UInt64)?
    private var samples: [Sample] = []

    public static func udp(ceiling: Int, known: LineKnown?) -> LineRate {
        // A viewer reports at least every 10 ms while something arrives.
        LineRate(ceiling: ceiling, known: known, high: 25_000, low: 8_000, noise: 12_000, tcp: false)
    }

    /// TCP repeats what is lost, and late: that is no queue.
    public static func tcp(ceiling: Int, known: LineKnown?) -> LineRate {
        LineRate(ceiling: ceiling, known: known, high: 60_000, low: 30_000, noise: 10_000, tcp: true)
    }

    private init(ceiling: Int, known: LineKnown?, high: UInt64, low: UInt64, noise: UInt64, tcp: Bool) {
        self.ceiling = max(ceiling, 1)
        (self.high, self.low, self.noise, self.tcp) = (high, low, noise, tcp)
        if let k = known {
            baseNow = k.rtt
            capacity = k.capacity
            bitrate = min(max(k.bitrate, floor), self.ceiling)
            window = k.capacity != nil ? mostWindow : max(Double(bitrate) / 8e6 * (base + Self.report), Self.first)
        }
        followWindow()
    }

    public var known: LineKnown {
        LineKnown(bitrate: bitrate, capacity: capacity, rtt: [baseNow, baseBefore].compactMap { $0 }.min())
    }

    /// The same line, but on UDP instead of TCP or the other way round: what one of them got through
    /// doesn't bind the other, but it starts there.
    public var knownElsewhere: LineKnown {
        var k = known
        k.capacity = nil
        return k
    }

    /// The line is what keeps the bitrate below the ceiling.
    public var limited: Bool { capacity != nil && bitrate < ceiling }

    /// A viewer that asked for less than the floor keeps its rate.
    public var floor: Int { min(Self.floorBps, ceiling) }

    /// Bytes that may be under way: half as many while a queue that has just come up is measured.
    public var maxUnderWay: UInt64 {
        let brake = busy != nil && UInt64(delay) > high
        return UInt64(brake ? max(window / 2, Self.least) : window)
    }

    /// Datagrams leave at this rate, bits/s. Faster than a slow line takes them, they would only
    /// wait in its queue, in front of what else has to go through.
    public var pace: Int {
        guard let c = capacity else { return UdpPacer.paceBps(bitrate: bitrate) }
        return Int(max(1.1 * c, 1.25 * Double(bitrate), 1e6))
    }

    public mutating func setCeiling(_ c: Int) {
        ceiling = max(c, 1)
        bitrate = min(bitrate, ceiling)
        followWindow()
    }

    /// A round trip measured in another way (the handshake, a probe).
    public mutating func roundTrip(_ us: UInt64) {
        baseNow = min(baseNow ?? us, us)
        followWindow()
    }

    /// The shortest round trip, µs.
    var base: Double { Double([baseNow, baseBefore].compactMap { $0 }.min() ?? 50_000) }

    /// The window that is enough for the bitrate, and for a line as fast as measured.
    private var mostWindow: Double {
        let rate = capacity.map { max($0, 1.1 * Double(bitrate)) } ?? 1.5 * Double(ceiling)
        return max(rate / 8e6 * (base + Self.queueUs), Self.least)
    }

    /// Until the line turns out slow, the bitrate is what the window lets through.
    private mutating func followWindow() {
        guard capacity == nil else { return }
        bitrate = min(max(Int(window * 8e6 / (base + Self.report)), floor), ceiling)
    }

    /// Nothing that is under way passed for so long that it is taken for lost, µs.
    public var patience: UInt64 { UInt64(2 * base) + 300_000 }

    /// What was under way is lost.
    public mutating func stalled(nowUs now: UInt64, underWay: UInt64) {
        if Double(underWay) >= window / 3 {
            window = max(window / 2, Self.least)
            followWindow()
        }
        busy = nil
        cleanSince = nil
        if var l = last?.seen {
            l.passed = l.sent
            last = (now, l)
        }
    }

    /// The line goes on after a pause. What was lost in it says nothing about how much it carries.
    public mutating func resumed() { samples = [] }

    /// News of the line. True = the bitrate changed.
    @discardableResult
    public mutating func seen(nowUs now: UInt64, _ s: LineSeen) -> Bool {
        let old = bitrate
        let (then, before) = last ?? (now, LineSeen(sent: s.sent))
        last = (now, s)
        most = max(most, s.sent > before.passed ? s.sent - before.passed : 0)
        if now >= baseSince + Self.baseAge {
            baseBefore = baseNow ?? baseBefore
            baseNow = nil
            baseSince = now
        }
        let full = Double(most) >= 0.9 * Double(maxUnderWay)
        var queue = UInt64(s.delay)
        if let rtt = s.rtt {
            baseNow = min(baseNow ?? rtt, rtt)
            let usual = UInt64(base) + noise
            queue = max(queue, rtt > usual ? rtt - usual : 0)
        } else if s.passed > before.passed {
            // Nothing new about the queue: what was seen before still holds.
            queue = max(queue, min(UInt64(delay), high))
        }
        delay = UInt32(truncatingIfNeeded: queue)

        // How fast the line is, while it has a queue.
        var slow: Double?
        if queue > low {
            var b = busy ?? Busy(sent: before.sent, arrived: before.arrived)
            let most = Self.pause + UInt64(base)
            b.time += min(now - then, most > b.quiet ? most - b.quiet : 0)
            b.quiet += now - then
            if s.arrived > before.arrived { (b.quiet, b.reports) = (0, b.reports + 1) }
            b.limited = b.limited || full
            busy = b
            let sent = s.sent > b.sent ? s.sent - b.sent : 0, arrived = s.arrived &- b.arrived
            // TCP sends a round trip's worth at a time: less than that says nothing.
            let long = tcp ? max(Self.busyUs, UInt64(base) * 5 / 4) : Self.busyUs
            if b.time >= long, b.reports >= Self.busyReports, arrived >= Self.sparse * 1200 {
                let ours = b.limited || Double(sent) > 1.1 * Double(arrived)
                let rate = Double(arrived) * 8e6 / Double(b.time)
                if tcp, rate > 1.25 * b.before {
                    // TCP itself is still getting faster.
                    busy = Busy(sent: s.sent, arrived: s.arrived, before: rate)
                } else if queue > high, ours {
                    slow = rate
                } else if b.time >= 4 * Self.busyUs, b.limited {
                    slow = rate / Self.below  // a short queue, but one that stays: no more than this
                }
                if slow != nil { busy = nil }
            }
        } else {
            busy = nil
        }
        let lossyNow = s.datagrams.map { judgeLoss(now, $0.highest, $0.packets, s.arrived, &slow) } ?? false
        if let rate = slow { self.slow(now, s, rate, queue) }

        let clean = queue <= low && !lossyNow && slow == nil
        if !clean { cleanSince = nil }
        let round = s.passed >= self.round
        // A third: at 120 frames a second and a short way, one frame at the bitrate is less than half.
        let used = Double(most) >= window / 3
        if clean, round, used {
            window = max(min(2 * window, mostWindow), min(window, mostWindow))
            followWindow()
        }
        if clean { climb(now, used) }
        if round { (self.round, most) = (s.sent, s.sent - s.passed) }
        return bitrate != old
    }

    /// Back up from a measured speed, 5% at a time.
    private mutating func climb(_ now: UInt64, _ used: Bool) {
        guard let c = capacity else { return }
        let since = cleanSince ?? now
        cleanSince = since
        guard now >= since + max(200_000, UInt64(base)), used else { return }
        let held = cut.map { now < $0.at + Self.hold } ?? false
        let next = min(min(1.05 * Double(bitrate), held ? 0.9 * c : .greatestFiniteMagnitude), Double(ceiling))
        guard next > Double(bitrate) else { return }
        bitrate = Int(next)
        cleanSince = now
        vain = (0, 0)
        if next > 1.3 * c || bitrate == ceiling {
            // It carries more than it did: as fast as at the start.
            capacity = nil
            window = next / 8e6 * (base + Self.report)
            followWindow()
        }
    }

    /// The line carries `rate` and no more.
    private mutating func slow(_ now: UInt64, _ s: LineSeen, _ rate: Double, _ queue: UInt64) {
        // What was sent before the last cut says nothing about it.
        if let c = cut, s.passed < c.sent || now < c.at + 100_000 { return }
        capacity = max(rate, Double(floor))
        let next = Int(Self.below * rate)
        // A queue that stays however little is sent isn't made here, or the way became longer.
        vain = Double(queue) > 0.8 * Double(vain.queue) && vain.count > 0 ? (vain.count + 1, vain.queue) : (1, queue)
        if vain.count >= 4 {
            vain = (0, 0)
            (baseNow, baseBefore) = (s.rtt, nil)
            baseSince = now
        }
        bitrate = max(min(next, bitrate), floor)
        window = mostWindow
        cut = (now, s.sent)
        // The loss behind one decrease must not cause another.
        if let d = s.datagrams { samples = [Sample(at: now, highest: d.highest, packets: d.packets, arrived: s.arrived)] }
    }

    /// True = more is lost than chance and NACKs explain; `slow` = what arrived then.
    private mutating func judgeLoss(_ now: UInt64, _ highest: UInt64, _ packets: UInt32, _ arrived: UInt64, _ slow: inout Double?) -> Bool {
        samples.append(Sample(at: now, highest: highest, packets: packets, arrived: arrived))
        // The baseline: the newest sample that leaves a wide enough window, never older than 2 s.
        var skip = 0
        while skip + 1 < samples.count {
            let s = samples[skip + 1]
            let wide = s.at + Self.lossWindow <= now && highest >= s.highest + Self.windowPackets
            if !wide, s.at + Self.windowMax > now { break }
            skip += 1
        }
        samples.removeFirst(skip)
        let base = samples[0]
        let sent = highest > base.highest ? highest - base.highest : 0
        guard sent > 0, now >= base.at + Self.lossWindow, sent >= Self.windowPackets || now >= base.at + Self.windowMax else { return false }
        let received = Double(packets &- base.packets)
        let loss = min(max(1 - received / Double(sent), 0), 1)
        self.loss = loss
        if sent < Self.sparse {
            // Lowers nothing and doesn't count toward the fallback, but isn't clean either.
            if loss > 0.05 { lossy = nil }
            return loss > 0.05
        }
        lossy = loss > 0.2 && bitrate <= floor ? (lossy?.first ?? now, now) : nil
        guard Self.congested(lost: max(Double(sent) - received, 0), sent: Double(sent)) else { return false }
        if slow == nil {
            let through = Double(arrived - base.arrived) * 8e6 / Double(now - base.at)
            // With little to send, what arrives isn't all that could.
            let tried = through / max(1 - loss, 0.01)
            let rate = tried >= Double(bitrate) / 3 ? through : max(through, Double(bitrate) * (1 - loss))
            slow = min(rate, 0.94 * Double(bitrate))
        }
        return true
    }

    /// Judged windows showed over 20% loss at the floor for 2 s (§9.7). Time alone proves nothing: a
    /// light stream's next window can be 2 s away.
    public var lossyAtFloor: Bool { lossy.map { $0.last >= $0.first + Self.lossyAtFloorUs } ?? false }
}

/// `LineRate` for the video on a TCP connection, from how much of it was acknowledged.
public struct TcpLine: Sendable {
    /// How often a connection is looked at, µs.
    public static let everyUs: UInt64 = 5_000

    public var rate: LineRate
    private var written: UInt64
    private var passed: UInt64
    private var looked: UInt64 = 0
    /// The end of each message, and when it was written.
    private var marks: [(end: UInt64, at: UInt64)] = []

    /// `written`: bytes so far on the connection.
    public init(ceiling: Int, known: LineKnown?, written: UInt64) {
        rate = .tcp(ceiling: ceiling, known: known)
        self.written = written
        passed = written
    }

    /// `written` bytes so far, `unacked` of them not acknowledged. True = the bitrate changed.
    @discardableResult
    public mutating func look(nowUs now: UInt64, written w: UInt64, unacked: UInt64) -> Bool {
        if w > written {
            written = w
            marks.append((w, now))
        }
        let p = max(w > unacked ? w - unacked : 0, passed)
        guard p != passed, now >= looked + Self.everyUs else { return false }
        (passed, looked) = (p, now)
        let n = marks.firstIndex { $0.end > p } ?? marks.count
        let rtt = n > 0 ? now - marks[n - 1].at : nil
        marks.removeFirst(n)
        // A long message that is still under way has taken so long already.
        let usual = UInt64(rate.base) + rate.noise
        let delay = marks.first.map { now - $0.at > usual ? now - $0.at - usual : 0 } ?? 0
        return rate.seen(nowUs: now, LineSeen(sent: w, passed: p, arrived: p, rtt: rtt, delay: UInt32(truncatingIfNeeded: delay)))
    }

    /// Everything written so far was acknowledged.
    public var quiet: Bool { passed >= written }

    /// Encoding another frame now only adds delay. `video`: bytes of frames that aren't acknowledged.
    public func backedUp(video: UInt64) -> Bool { video >= rate.maxUnderWay }
}

/// What the sessions learned about the lines to their viewers, so that a viewer that connects again
/// doesn't start by filling a slow one. Kept in memory only, for a while.
public struct KnownLines: Sendable {
    /// The viewer, and the two addresses: over another network or a VPN it is another line.
    public struct Line: Hashable, Sendable {
        let viewer: Data, here: String, there: String
        public init(viewer: Data, here: String, there: String) {
            (self.viewer, self.here, self.there) = (viewer, here, there)
        }
    }

    public struct Learned: Equatable, Sendable {
        public var known: LineKnown
        /// UDP paths that failed.
        public var failures: Int
        public init(known: LineKnown, failures: Int) { (self.known, self.failures) = (known, failures) }
    }

    static let keptUs: UInt64 = 600_000_000
    static let most = 64
    private var lines: [Line: (learned: Learned, at: UInt64)] = [:]

    public init() {}

    /// `rtt`: the new connection's round trip, µs.
    public func recall(_ line: Line, rtt: UInt64, nowUs: UInt64) -> Learned? {
        guard let l = lines[line], nowUs < l.at + Self.keptUs else { return nil }
        // Much nearer or farther than it was: the same addresses, but another way between them.
        let was = l.learned.known.rtt ?? rtt
        return rtt <= 2 * was + 20_000 && was <= 2 * rtt + 20_000 ? l.learned : nil
    }

    public mutating func remember(_ line: Line, _ l: Learned, nowUs: UInt64) {
        lines = lines.filter { nowUs < $0.value.at + Self.keptUs }
        if lines[line] == nil, lines.count >= Self.most, let oldest = lines.min(by: { $0.value.at < $1.value.at })?.key { lines[oldest] = nil }
        lines[line] = (l, nowUs)
    }
}

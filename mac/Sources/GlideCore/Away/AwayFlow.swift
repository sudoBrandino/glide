import Foundation

/// Microseconds.
public typealias Us = UInt64
public let awayMs: Us = 1000
public let awaySecond: Us = 1_000_000

/// How fast the tunnel sends on one path (docs/AWAY_PROTOCOL.md §4.4; the reasons: docs/design/AWAY.md,
/// "The tunnel"). It goes by the queue that builds up, not by filling it, and reacts to loss only
/// where slowing down helps. No clock and no I/O. The same as `windows/src/away/flow.rs`.
struct AwayFlow {
    private static let packet = Double(AwayWire.maxPacket)
    private static let minWindow = 4 * packet, firstWindow = 16 * packet, maxWindow = Double(4 << 20)
    /// Queueing: grow below the first, shrink above the second. The other pair is for a path that
    /// Glide's own UDP video uses too, which gives way at 25 ms.
    private static let queueLimits: (Us, Us) = (10 * awayMs, 20 * awayMs), besideVideoLimits: (Us, Us) = (4 * awayMs, 8 * awayMs)
    /// The lowest round trip counts for this long; when it wasn't seen for `drainAfter`, the queue is
    /// let run empty for a round trip to see it again.
    private static let baseFor = 10 * awaySecond, drainAfter = 8 * awaySecond
    /// Loss that a slowdown follows, beyond what the path has anyway.
    private static let lossLimit = 0.003, maxBackground = 0.10, backgroundFor = 10 * awaySecond
    private static let judgePackets: UInt32 = 20
    /// When a queue that slowing down doesn't shrink is somebody else's: after this many slowdowns, for so long.
    private static let notOursAfter = 4, notOursFor = 10 * awaySecond
    /// Round trips looked at together, to notice a queue while starting.
    private static let groupSize = 8
    private static let firstRtt = 100 * awayMs

    /// CUBIC's window over time: back up to where it was, a rest there, then on.
    private struct Curve { var top: Double, from: Us }
    /// What slowing down does to the queue.
    private struct Queue { var highest: Us = 0, slowdowns = 0, window = 0.0, notOursUntil: Us = 0 }
    private struct Round {
        var first: UInt64 = 0
        var low: Us?
        /// The latest group of round trips: how many, and the lowest.
        var count = 0, lowest: Us = 0
        /// The window was what held sending back.
        var full = false
    }
    /// Packets sent since `first`, and what came of them.
    private struct Loss {
        var first: UInt64 = 0
        var arrived: UInt32 = 0, lost: UInt32 = 0
        /// After slowing down: the loss before, the window before, and whether it was `starting`.
        var before: (rate: Double, window: Double, starting: Bool)?
    }

    private var measuredRtt: Us?
    private var rttvar: Us
    /// The lowest round trip of each second, for the last 10.
    private var lows: [(at: Us, rtt: Us)]
    /// When a round trip near the lowest one was last seen.
    private var baseSeen: Us
    private var size = firstWindow
    private var inFlight = 0
    /// No queue seen yet: grow fast.
    private var starting = true
    /// The window for the round trip in which the queue runs empty.
    private var drain: Double?
    /// Packets sent on this path.
    private var next: UInt64 = 0
    private var round = Round()
    private var judged = Loss()
    /// How much loss slowing down didn't help against, and until when to believe that.
    private var background: (rate: Double, until: Us) = (0, 0)
    /// Growth after loss that slowing down did help against, or beside somebody else's queue: TCP's
    /// curve (RFC 9438), so that both get their share.
    private var curve: Curve?
    private var queue = Queue()
    /// Sending speed: when the packets sent so far are due.
    private var due: Us = 0
    private let limit: Double?
    /// How much later than others a packet that was given up on still arrived.
    private var reorder: Us = 0
    var besideVideo = false

    /// `limit`: bytes per second that the path never carries more of.
    init(_ now: Us, rtt: Us?, limit: Double?) {
        measuredRtt = rtt
        rttvar = (rtt ?? 0) / 2
        lows = rtt.map { [(now, $0)] } ?? []
        baseSeen = now
        self.limit = limit
    }

    var srtt: Us { measuredRtt ?? Self.firstRtt }
    /// How long to wait for a sign of life before something is sent again.
    var patience: Us { srtt + (measuredRtt != nil ? 4 * rttvar : Self.firstRtt) + 10 * awayMs }
    /// How much later than its successors a packet may arrive before it counts as lost.
    var slack: Us { max(srtt / 8, awayMs, reorder) }
    var window: Int { Int(drain ?? size) }
    /// The other side answers on another path now: round trips measured before say nothing any more.
    mutating func forgetBase(_ now: Us) {
        lows = []
        baseSeen = now
    }
    private var base: Us? { lows.lazy.map(\.rtt).min() }
    private var rate: Double {
        let rate = (starting ? 2.0 : 1.25) * Double(window) / (Double(max(srtt, awayMs)) / 1e6)
        return limit.map { min(rate, $0) } ?? rate
    }

    /// nil = a packet may go out now; else when. `.max` = when something was acknowledged.
    mutating func wait(_ now: Us) -> Us? {
        if inFlight + AwayWire.maxPacket > window {
            round.full = true
            return .max
        }
        // Short bursts, so that timers needn't be exact: 2 ms worth, 2 to 10 packets.
        let gap = Self.packet / rate * 1e6
        let burst = Us(gap * min(max(2000 / gap, 2), 10))
        let from = due > burst ? due - burst : 0
        return from > now ? from : nil
    }

    /// Returns the packet's number on this path.
    mutating func sent(_ now: Us, _ bytes: Int) -> UInt64 {
        inFlight += bytes
        due = max(due, now) + Us(Double(bytes) / rate * 1e6)
        next += 1
        return next - 1
    }

    /// Packets of another path, or sent before a path change, that no longer count.
    mutating func dropped(_ bytes: Int) { inFlight = max(0, inFlight - bytes) }

    mutating func measured(_ now: Us, _ value: Us) {
        let rtt = max(value, 1)
        if let s = measuredRtt {
            rttvar = (3 * rttvar + (s > rtt ? s - rtt : rtt - s)) / 4
            measuredRtt = (7 * s + rtt) / 8
        } else {
            (measuredRtt, rttvar) = (rtt, rtt / 2)
        }
        round.low = min(round.low ?? rtt, rtt)
        round.lowest = round.count == 0 ? rtt : min(round.lowest, rtt)
        round.count += 1
        while let l = lows.first, l.at + Self.baseFor < now { lows.removeFirst() }
        if base.map({ rtt <= $0 + max($0 / 16, 2 * awayMs) }) ?? true { baseSeen = now }
        if let l = lows.last, now < l.at + awaySecond {
            lows[lows.count - 1].rtt = min(l.rtt, rtt)
        } else {
            lows.append((now, rtt))
        }
        if round.count == Self.groupSize {
            let low = round.lowest, base = base ?? rtt
            round.count = 0
            if starting && low > base + limits.0 {
                starting = false
                set(size * Double(base) / Double(low))
            }
        }
    }

    private var limits: (Us, Us) { besideVideo ? Self.besideVideoLimits : Self.queueLimits }

    mutating func arrived(_ number: UInt64, _ bytes: Int) {
        dropped(bytes)
        if number >= judged.first { judged.arrived += 1 }
        if starting && round.full { size = min(size + Double(bytes), Self.maxWindow) }
    }

    mutating func lost(_ number: UInt64, _ bytes: Int) {
        dropped(bytes)
        if number >= judged.first { judged.lost += 1 }
    }

    /// A packet that counted as lost has arrived, `late` after the ones behind it.
    mutating func arrivedAfterAll(_ number: UInt64, late: Us) {
        if number >= judged.first && judged.lost > 0 {
            judged.lost -= 1
            judged.arrived += 1
        }
        reorder = min(max(reorder, late + late / 4), srtt)
    }

    /// After an acknowledgement; `newest` is the highest number it confirmed on this path.
    mutating func judge(_ now: Us, newest: UInt64) {
        guard newest >= round.first else { return }
        // One round trip is over.
        let last = round
        round = Round(first: next)
        reorder -= reorder / 64
        let drained = drain != nil
        drain = nil
        if drained || judgeLoss(now) { return }
        guard let low = last.low, let base else { return }
        let queued = low > base ? low - base : 0
        let (few, many) = limits
        let notOurs = now < queue.notOursUntil && !besideVideo
        if queued <= many { queue = Queue() }
        if queued > many && !notOurs {
            starting = false
            slowDown(now, queued, share: Double(base) / Double(low))
        } else if queued > few && !notOurs {
            starting = false
        } else if last.full && !starting && judged.before == nil {
            grow(now, room: notOurs ? 0 : 1 - Double(queued) / Double(few))
        }
        if now > baseSeen + Self.drainAfter && last.full {
            baseSeen = now
            drain = max(size / 2, Self.minWindow)
        }
    }

    /// `share`: the part of the round trip that isn't queueing.
    private mutating func slowDown(_ now: Us, _ queued: Us, share: Double) {
        if queued > queue.highest + queue.highest / 8 {
            queue = Queue(highest: queued, slowdowns: 0, window: queue.slowdowns == 0 ? size : queue.window, notOursUntil: 0)
        }
        queue.slowdowns += 1
        if queue.slowdowns > Self.notOursAfter && queued > queue.highest / 4 * 3 && !besideVideo {
            queue.notOursUntil = now + Self.notOursFor
            let window = max(queue.window, size)
            curve = Curve(top: window, from: now)
            set(window)
        } else {
            set(size * min(max(share, 0.7), 0.9))
        }
    }

    /// `room` is 1 when no queue is seen, and 0 near the limit for it.
    private mutating func grow(_ now: Us, room: Double) {
        // At least what plain TCP (Reno) would do.
        let slow = size + Self.packet * 0.53
        let quick = size + max(size / 8 * room, Self.packet / 2)
        var next = quick
        if let c = curve {
            let top = c.top / Self.packet
            let t = Double(now - c.from) / 1e6 + Double(srtt) / 1e6
            let x = t - cbrt(top * 0.3 / 0.4)
            next = max(min((0.4 * x * x * x + top) * Self.packet, size * 1.5), slow)
        }
        set(room > 0 ? min(next, max(quick, slow)) : next)
    }

    /// True when the window was changed.
    private mutating func judgeLoss(_ now: Us) -> Bool {
        let j = judged, count = j.arrived + j.lost
        // After slowing down, as many packets as it takes to see the same loss again.
        let enough = min(max(j.before.map { UInt32(4 / $0.rate) } ?? 0, Self.judgePackets), 2000)
        if count < enough { return false }
        let rate = Double(j.lost) / Double(count)
        let expected = Double(count) * (Self.lossLimit + (now < background.until ? background.rate : 0))
        judged = Loss(first: next)
        if let b = j.before, rate >= b.rate / 2 {
            // Slowing down didn't help: this path just loses that much.
            background = (min(max(rate, b.rate), Self.maxBackground), now + Self.backgroundFor)
            starting = b.starting
            curve = nil
            set(b.window)
            return true
        }
        guard j.lost >= 2, Double(j.lost) > expected + expected.squareRoot() else { return false }
        judged.before = (rate, size, starting)
        starting = false
        curve = Curve(top: size, from: now)
        set(size * 0.7)
        return true
    }

    private mutating func set(_ window: Double) { size = min(max(window, Self.minWindow), Self.maxWindow) }
}

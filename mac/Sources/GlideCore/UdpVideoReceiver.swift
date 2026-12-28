import CryptoKit
import Foundation

// The viewer's side of a UDP video path (PROTOCOL.md §9), as in the Windows viewer
// (windows/src/udp/stream.rs and receiver.rs). No I/O and no clock: times are µs of one monotonic
// clock, and the owner (`UdpViewer`) sends what `events` holds.

/// The frames of one epoch, in order (§9.3), and what is missing of them (§9.4).
struct UdpFrameStream {
    static let maxBytes = 64 << 20
    static let maxAhead: UInt32 = 512
    static let reorderUs: UInt64 = 2000

    static func rtt(_ srtt: UInt64?) -> UInt64 { srtt ?? 40_000 }
    static func silence(_ srtt: UInt64?) -> UInt64 { max(rtt(srtt), 5000) }
    static func deadline(_ srtt: UInt64?) -> UInt64 { 
        // Far away, a repair takes a round trip and more.
        min(max(4 * rtt(srtt) + 20_000, 40_000), min(max(rtt(srtt) * 3 / 2 + 40_000, 250_000), 800_000))
    }

    /// A run of missing fragments. A keyframe that is still coming has just one (its rest), so
    /// looking for gaps needn't go through all of it.
    private struct Hole {
        var first: Int, end: Int
        /// A later fragment arrived, and the last NACK.
        var later: UInt64?, nack: UInt64?
    }

    private final class Message {
        let flags: UInt8, count: Int
        var bytes: Data
        /// By `first`.
        var holes: [Hole]
        /// The highest index so far: a first-pass fragment above it is progress.
        var top = -1

        init(_ f: UdpFragment, later: UInt64?, nack: UInt64?) {
            flags = f.flags & UdpFragment.consistentMask
            count = Int(f.fragCount)
            bytes = Data(count: Int(f.msgLen))
            holes = [Hole(first: 0, end: count, later: later, nack: nack)]
        }

        /// nil = not a new fragment of this message; else whether it was progress of the first pass.
        /// `overtaken`: a later message has arrived, so the first pass is over.
        func add(_ f: UdpFragment, fragSize: Int, now: UInt64, overtaken: Bool) -> Bool? {
            guard flags == f.flags & UdpFragment.consistentMask, bytes.count == Int(f.msgLen), count == Int(f.fragCount) else { return nil }
            let index = Int(f.fragIndex)
            guard let h = holes.lastIndex(where: { $0.first <= index }), index < holes[h].end else { return nil }
            let hole = holes[h]
            let progress = !overtaken && f.flags & UdpFragment.retransmit == 0 && index > top
            var parts: [Hole] = []
            if hole.first < index { parts.append(Hole(first: hole.first, end: index, later: hole.later ?? now, nack: hole.nack)) }
            if index + 1 < hole.end {
                // The rest of a first pass isn't missing, even if a silence had it NACKed: not
                // again until a rule makes it missing anew.
                let coming = progress && hole.end == count
                parts.append(Hole(first: index + 1, end: hole.end, later: coming ? nil : hole.later, nack: coming ? nil : hole.nack))
            }
            holes.replaceSubrange(h...h, with: parts)
            top = max(top, index)
            let at = index * fragSize
            bytes.replaceSubrange(at ..< at + f.data.count, with: f.data)
            return progress
        }

    }

    private struct Slot {
        /// The deadline clock: a later message or its last fragment arrived.
        var start: UInt64?
        /// One started only by silence; progress of the first pass withdraws it.
        var quiet: UInt64?
        var later: UInt64?, nack: UInt64?
        var message: Message?
        var clock: UInt64? { [start, quiet].compactMap { $0 }.min() }
    }

    private(set) var next: UInt32 = 0
    /// The last message given up that a keyframe has to follow, and since when one is awaited.
    private(set) var resyncAfter: UInt32?
    private(set) var waitingSince: UInt64?
    /// Whole `VideoFrame` messages to show, in order.
    var ready: [Data] = []
    private var slots: [Slot] = []
    private var buffered = 0
    private var lastFragment: UInt64 = 0
    /// Given up, and losses that need a keyframe, until the receiver reports them.
    var lostFrames = 0, resyncs = 0
    /// Every message given up (tests).
    var onAbandon: ((UInt32) -> Void)?

    private mutating func lost(_ seq: UInt32, _ now: UInt64) {
        if resyncAfter == nil { resyncs += 1 }
        resyncAfter = seq
        if waitingSince == nil { waitingSince = now }
    }

    private mutating func abandon(_ now: UInt64) {
        let slot = slots.removeFirst()
        lostFrames += 1
        onAbandon?(next)
        if let m = slot.message { buffered -= m.bytes.count }
        if (slot.message?.flags ?? 0) & UdpFragment.independent == 0 { lost(next, now) }
        next += 1
        drain(now)
    }

    /// Takes a fragment without giving anything up first: it may have waited in the socket. True =
    /// it was new.
    mutating func insert(_ f: UdpFragment, fragSize: Int, now: UInt64, srtt: UInt64?) -> Bool {
        noteSilence(now, srtt)
        guard f.msgSeq >= next, f.msgSeq != .max else { return false }
        let floor = f.msgSeq > Self.maxAhead ? f.msgSeq - Self.maxAhead : 0
        while next < floor, !slots.isEmpty { abandon(now) }
        if next < floor {
            // A jump costs no more than one window, whatever its number.
            lost(floor - 1, now)
            lostFrames += Int(floor - next)
            next = floor
        }
        while next + UInt32(slots.count) <= f.msgSeq {
            if let i = slots.indices.last {
                slots[i].later = now
                if slots[i].start == nil { slots[i].start = now }
            }
            slots.append(Slot())
        }
        if slots[Int(f.msgSeq - next)].message == nil {
            while buffered + Int(f.msgLen) > Self.maxBytes {
                if next == f.msgSeq {
                    // This one is the oldest itself.
                    if f.flags & UdpFragment.independent == 0 { lost(f.msgSeq, now) }
                    slots.removeFirst()
                    lostFrames += 1
                    next += 1
                    drain(now)
                    return false
                }
                abandon(now)
            }
            let i = Int(f.msgSeq - next)
            buffered += Int(f.msgLen)
            slots[i].message = Message(f, later: slots[i].later, nack: slots[i].nack)
        }
        let i = Int(f.msgSeq - next)
        guard let progress = slots[i].message!.add(f, fragSize: fragSize, now: now, overtaken: slots[i].later != nil) else { return false }
        if progress { slots[i].quiet = nil }
        if f.fragIndex + 1 == f.fragCount, slots[i].start == nil { slots[i].start = now }
        lastFragment = now
        drain(now)
        return true
    }

    private func isResyncKey(_ m: Message) -> Bool {
        guard m.holes.isEmpty, m.flags == UdpFragment.resync,
              case let .videoFrame(_, _, keyframe, _, sharp, _, _)? = try? HostMessage.decode(m.bytes) else { return false }
        return keyframe && !sharp
    }

    private mutating func drain(_ now: UInt64) {
        while true {
            while let m = slots.first?.message, m.holes.isEmpty {
                let seq = next
                next += 1
                slots.removeFirst()
                buffered -= m.bytes.count
                guard case let .videoFrame(_, _, keyframe, _, sharp, _, _)? = try? HostMessage.decode(m.bytes) else { lost(seq, now); continue }
                if m.flags == UdpFragment.resync, keyframe, !sharp {
                    resyncAfter = nil
                    waitingSince = nil
                } else if seq == 0 {
                    lost(seq, now)
                    continue
                } else if resyncAfter != nil {
                    continue
                }
                ready.append(m.bytes)
            }
            // If an older message is still incomplete while a later base resync keyframe is complete,
            // jump straight to the newest complete keyframe instead of waiting for old deadlines (§9.3).
            guard slots.count > 1, let k = (1..<slots.count).reversed().first(where: { slots[$0].message.map(isResyncKey) == true }) else { break }
            for _ in 0..<k {
                let seq = next
                next += 1
                if let m = slots.removeFirst().message { buffered -= m.bytes.count }
                lostFrames += 1
                onAbandon?(seq)
            }
        }
    }

    /// Only the newest message can still be on its first pass. A silence counts even if something
    /// arrives before the deadline.
    private mutating func noteSilence(_ now: UInt64, _ srtt: UInt64?) {
        let silent = lastFragment + Self.silence(srtt)
        if now >= silent, let i = slots.indices.last, slots[i].quiet == nil { slots[i].quiet = silent }
    }

    mutating func expire(_ now: UInt64, srtt: UInt64?) {
        noteSilence(now, srtt)
        // Clocks start in order: a later message starts all earlier ones.
        while let start = slots.first?.clock {
            let end = start + Self.deadline(srtt)
            if now < end { break }
            abandon(end)
        }
    }

    func expiresAt(srtt: UInt64?) -> UInt64? {
        slots.first.map { ($0.clock ?? lastFragment + Self.silence(srtt)) + Self.deadline(srtt) }
    }

    /// When the next NACK is due.
    func nackTime(srtt: UInt64?) -> UInt64 {
        var t = UInt64.max
        scan(srtt) { at, _, _ in t = min(t, at); return false }
        return t
    }

    /// The NACKs due now, oldest first; they count as sent.
    mutating func nacks(_ now: UInt64, srtt: UInt64?) -> [UdpNack] {
        var out: [UdpNack] = [], marks: [(slot: Int, hole: Int?)] = []
        scan(srtt) { at, nack, mark in
            if at <= now { out.append(nack); marks.append(mark) }
            return out.count == UdpVideo.maxNackRanges
        }
        for m in marks {
            if let h = m.hole { slots[m.slot].message!.holes[h].nack = now } else { slots[m.slot].nack = now }
        }
        return out
    }

    private func scan(_ srtt: UInt64?, _ visit: (UInt64, UdpNack, (slot: Int, hole: Int?)) -> Bool) {
        let tail = lastFragment + Self.silence(srtt)
        let retry = max((5 * Self.rtt(srtt) + 3) / 4, 5000)
        for (i, slot) in slots.enumerated() {
            let seq = next + UInt32(i)
            if let m = slot.message {
                for (h, gap) in m.holes.enumerated() {
                    let seen = [gap.later, slot.later].compactMap { $0 }.min()
                    let at = gap.nack.map { $0 + retry } ?? seen.map { min(tail, $0 + Self.reorderUs) } ?? tail
                    if visit(at, UdpNack(msgSeq: seq, first: UInt16(gap.first), count: UInt16(gap.end - gap.first)), (i, h)) { return }
                }
            } else if let later = slot.later {
                let at = slot.nack.map { $0 + retry } ?? later + Self.reorderUs
                if visit(at, UdpNack(msgSeq: seq, first: 0, count: UdpVideo.wholeMessage), (i, nil)) { return }
            }
        }
    }
}

/// How long datagrams queue on the way (§9.4): the growth of their one-way time. The clocks'
/// offset cancels out.
struct UdpQueueDelay {
    /// The least of the last 2 s: a newer, lower value makes the older ones irrelevant.
    private var minima: [(at: UInt64, d: UInt32)] = []
    private var interval: UInt32?

    mutating func add(_ now: UInt64, sentUs: UInt32) {
        let d = UInt32(truncatingIfNeeded: now) &- sentUs
        func lower(_ old: UInt32) -> Bool { Int32(bitPattern: d &- old) <= 0 }
        if interval.map(lower) ?? true { interval = d }
        while let last = minima.last, lower(last.d) { minima.removeLast() }
        minima.append((now, d))
        prune(now)
    }

    private mutating func prune(_ now: UInt64) {
        if let keep = minima.firstIndex(where: { now < $0.at + 2_000_001 }) { minima.removeFirst(keep) } else { minima = [] }
    }

    mutating func report(_ now: UInt64) -> UInt32 {
        prune(now)
        defer { interval = nil }
        guard let d = interval, let base = minima.first?.d else { return 0 }
        return UInt32(max(Int32(bitPattern: d &- base), 0))
    }
}

/// One path as the viewer sees it.
public final class UdpVideoReceiver {
    public enum Event: Equatable {
        case send(Data)
        /// A whole `VideoFrame` message.
        case video(Data)
        /// The video comes over UDP (true) or TCP again.
        case path(Bool)
        case loss(abandoned: Int, resyncs: Int)
        /// Tell the host on TCP (§9.7).
        case close(epoch: UInt16, reason: UInt8)
    }

    private static let earlyBytes = 4 << 20
    private static let second: UInt64 = 1_000_000
    /// How long giving up may wait for datagrams that are still in the socket.
    private static let backlogGrace: UInt64 = 20_000

    private let connId: UInt32
    private let rx: SymmetricKey, tx: SymmetricKey
    private let maxDatagram: Int
    private let fragSize: Int
    private var txSeq: UInt64 = 0
    private var replay = UdpReplayWindow()
    private var packets: UInt32 = 0, bytes: UInt32 = 0
    private var lastRx: UInt64
    private var delay = UdpQueueDelay()
    /// The session's highest epoch; epochs count across paths.
    public private(set) var lastEpoch: UInt16
    private var epoch: UInt16 = 0
    /// Frames of `epoch` are being taken.
    public private(set) var active = false
    /// This side gave up: silent until the host confirms TCP.
    public private(set) var failed = false
    private var stream = UdpFrameStream()
    /// Fragments that overtook their `VideoPath`.
    private var early: [(at: UInt64, f: UdpFragment)] = []
    private var earlyCount = 0
    private var feedbackAt: UInt64
    private var dirty = false
    private var reportedResync: UInt32?
    private var probeAt: UInt64 = 0
    private var setupLeft = 150
    private var probeId: UInt64 = 0
    private var pending: [(id: UInt64, sent: UInt64)] = []
    private var srtt: UInt64?
    private var backlogSince: UInt64?
    public private(set) var drops = 0
    public var events: [Event] = []

    /// nil = not an offer this version can take (§9.1).
    public init?(offer: UdpPathMessage, lastEpoch: UInt16, nowUs: UInt64) {
        guard UdpPathMessage.offerAcceptable(offer), case let .offer(_, _, conn, size, h2c, c2h) = offer else { return nil }
        connId = conn
        rx = SymmetricKey(data: h2c)
        tx = SymmetricKey(data: c2h)
        maxDatagram = Int(size)
        fragSize = UdpVideo.fragmentSize(maxDatagram: Int(size))
        self.lastEpoch = lastEpoch
        lastRx = nowUs
        feedbackAt = nowUs
    }

    public var srttUs: UInt64? { srtt }
    /// When something of the host's last arrived, or the path began.
    public var heardUs: UInt64 { lastRx }
    /// How long a keyframe is waited for: far away it is asked for, sent and repaired in several round trips.
    private var keyframePatience: UInt64 { 2 * Self.second + min(5 * (srtt ?? 0), 2 * Self.second) }

    private func send(_ p: UdpPayload) {
        guard txSeq != .max else { return }
        events.append(.send(UdpDatagram.seal(key: tx, connId: connId, seq: txSeq, payload: p.encoded)))
        txSeq += 1
    }

    private func forgetOld(_ now: UInt64) {
        guard let keep = early.firstIndex(where: { now < $0.at + Self.second }) else { early = []; earlyCount = 0; return }
        earlyCount -= early[..<keep].reduce(0) { $0 + $1.f.data.count }
        early.removeFirst(keep)
    }

    /// A `VideoConfig` on TCP: no frame of this epoch may follow it.
    public func config() {
        reportLoss()
        active = false
        stream = UdpFrameStream()
        dirty = false
        reportedResync = nil
    }

    /// `VideoPath`. True = the path is over.
    public func path(udp: Bool, epoch e: UInt16, firstSeq: UInt32, nowUs now: UInt64) -> Bool {
        // The host's own fallback may have crossed this side's close (§9.7).
        let crossed = !udp && firstSeq == 0 && failed
        if !crossed, firstSeq != 0 || (udp && (e <= lastEpoch || active)) || (!udp && e != epoch) {
            fail(UdpPathMessage.closeProtocol)
            return false
        }
        if !udp {
            if !failed { events.append(.path(false)) }
            failed = true
            active = false
            return true
        }
        if failed { return false }
        if epoch == 0 {
            events.append(.path(true))
            probeAt = now + Self.second
        }
        epoch = e
        lastEpoch = e
        active = true
        forgetOld(now)
        let waiting = early
        early = waiting.filter { $0.f.epoch > e }
        earlyCount = early.reduce(0) { $0 + $1.f.data.count }
        // As if it came now: the host sends only so much before it hears from the viewer, so the rest of a
        // keyframe couldn't come yet, and that is no reason to give it up.
        for (_, f) in waiting where f.epoch == e { insert(f, now) }
        tick(nowUs: now)
        return false
    }

    /// A datagram from the host's address. It may have waited in the socket, so nothing is given up
    /// before `tick`.
    public func receive(_ d: Data, nowUs now: UInt64) {
        if failed { return }
        if !accept(d, now) { drops += 1 }
    }

    private func accept(_ d: Data, _ now: UInt64) -> Bool {
        guard d.count <= maxDatagram, let (conn, seq) = UdpDatagram.header(d), conn == connId else { return false }
        guard let o = UdpDatagram.open(key: rx, d) else { return false }
        guard replay.check(seq) else { return true }
        replay.update(seq)
        packets &+= 1
        bytes &+= UInt32(d.count)
        lastRx = now
        guard let p = try? UdpPayload.decode(o.payload, fragSize: fragSize, fromHost: true) else { return false }
        switch p {
        case let .fragment(f):
            delay.add(now, sentUs: f.sentUs)
            if active, f.epoch == epoch {
                insert(f, now)
            } else if f.epoch > lastEpoch {
                forgetOld(now)
                guard earlyCount + f.data.count <= Self.earlyBytes else { return false }
                earlyCount += f.data.count
                early.append((now, f))
            }
        case let .probe(id, sent): send(.probeAck(id: id, sentUs: sent))
        case let .probeAck(id, sent):
            guard let i = pending.firstIndex(where: { $0.id == id && $0.sent == sent }) else { return false }
            pending.remove(at: i)
            let sample = now > sent ? now - sent : 0
            srtt = srtt.map { (7 * $0 + sample) / 8 } ?? sample
        case .feedback: return false
        }
        return true
    }

    private func insert(_ f: UdpFragment, _ now: UInt64) {
        if stream.insert(f, fragSize: fragSize, now: now, srtt: srtt) { dirty = true }
    }

    /// This side stops expecting video on the path.
    public func fail(_ reason: UInt8) {
        guard !failed else { return }
        active = false
        failed = true
        events.append(.close(epoch: epoch, reason: reason))
        if epoch != 0 { events.append(.path(false)) }
    }

    private func checkTimeout(_ now: UInt64) {
        guard !failed else { return }
        if active { stream.expire(now, srtt: srtt) }
        if txSeq == .max { fail(UdpPathMessage.closeProtocol) }
        else if now >= lastRx + 3 * Self.second { fail(UdpPathMessage.closeSilent) }
        else if let t = stream.waitingSince, now >= t + keyframePatience { fail(UdpPathMessage.closeNoResync) }
    }

    /// When `tick` has something to do.
    public func nextWakeUs(nowUs now: UInt64) -> UInt64 {
        guard !failed else { return now + 250_000 }
        var at = min(lastRx + 3 * Self.second, now + 250_000)
        if epoch != 0 || setupLeft > 0 { at = min(at, probeAt) }
        if active {
            let urgent = reportedResync != stream.resyncAfter ? now : stream.nackTime(srtt: srtt)
            at = min(at, feedbackAt + (dirty ? 10_000 : 250_000), max(urgent, feedbackAt + 2000))
            if let t = stream.expiresAt(srtt: srtt) { at = min(at, t) }
            if let t = stream.waitingSince { at = min(at, t + keyframePatience) }
        }
        return max(at, now)
    }

    /// The timers, with the socket read empty.
    public func tick(nowUs now: UInt64) {
        backlogSince = nil
        step(now, expire: true)
    }

    /// The timers while the socket may hold more: reports and probes go out as usual, but giving
    /// up waits, since a datagram in the socket may complete a frame.
    public func tickBacklog(nowUs now: UInt64) {
        let since = backlogSince ?? now
        backlogSince = since
        step(now, expire: now - since >= Self.backlogGrace)
    }

    /// Adds what was lost since the last time to `events`.
    public func reportLoss() {
        if stream.lostFrames > 0 || stream.resyncs > 0 { events.append(.loss(abandoned: stream.lostFrames, resyncs: stream.resyncs)) }
        stream.lostFrames = 0
        stream.resyncs = 0
    }

    private func step(_ now: UInt64, expire: Bool) {
        forgetOld(now)
        if expire { checkTimeout(now) }
        if failed { return }
        if now >= probeAt, epoch != 0 || setupLeft > 0 {
            pending.append((probeId, now))
            if pending.count > 150 { pending.removeFirst() }
            send(.probe(id: probeId, sentUs: now))
            probeId += 1
            if epoch != 0 {
                probeAt = now + Self.second
            } else {
                setupLeft -= 1
                probeAt = now + 20_000
            }
        }
        guard active else { return }
        events += stream.ready.map { .video($0) }
        stream.ready.removeAll()
        guard now >= feedbackAt + 2000 else { return }
        let nacks = stream.nacks(now, srtt: srtt)
        guard !nacks.isEmpty || reportedResync != stream.resyncAfter || (dirty && now >= feedbackAt + 10_000) || now >= feedbackAt + 250_000 else { return }
        send(.feedback(UdpFeedback(epoch: epoch, nextSeq: stream.next, highestRx: replay.highest ?? 0, rxPackets: packets, rxBytes: bytes,
                                   queueDelayUs: delay.report(now), resyncAfter: stream.resyncAfter ?? UdpVideo.noResync, nacks: nacks)))
        feedbackAt = now
        reportedResync = stream.resyncAfter
        dirty = false
    }
}

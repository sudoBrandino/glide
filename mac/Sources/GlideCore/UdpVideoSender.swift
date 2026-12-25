import CryptoKit
import Foundation

/// Token bucket of the UDP video path (PROTOCOL.md §9.8): releases datagrams at `rateBps`
/// (bits/s) with a burst of `burstBytes`. Time is injected (µs).
public struct UdpPacer: Sendable {
    public static let burstBytes = 64 * 1024
    public static let minPaceBps = 8_000_000
    public static let maxPaceBps = 1_000_000_000

    /// `pace = clamp(4 × bitrate, 8 Mbps, 1 Gbps)`.
    public static func paceBps(bitrate: Int) -> Int { min(max(4 * bitrate, minPaceBps), maxPaceBps) }

    public var rateBps: Int
    public private(set) var tokens: Double
    private var lastUs: UInt64?

    public init(rateBps: Int) {
        self.rateBps = rateBps
        tokens = Double(Self.burstBytes)
    }

    public mutating func refill(nowUs: UInt64) {
        if let last = lastUs, nowUs > last {
            tokens = min(Double(Self.burstBytes), tokens + Double(rateBps) / 8 * Double(nowUs - last) / 1e6)
        }
        if lastUs.map({ nowUs > $0 }) ?? true { lastUs = nowUs }
    }

    /// A datagram may go now (the bucket isn't in debt).
    public var mayRelease: Bool { tokens > 0 }

    public mutating func spend(_ bytes: Int) { tokens -= Double(bytes) }

    /// µs until `mayRelease` turns true.
    public var waitUs: UInt64 {
        guard tokens <= 0 else { return 0 }
        return UInt64((-tokens + 1) * 8 / Double(max(rateBps, 1)) * 1e6) + 1
    }
}

public enum UdpSenderEvent: Equatable, Sendable {
    /// The path came up (§9.1 step 5): move the frames with VideoPath(1).
    case pathUp
    /// Probing gave up (no path within 3 s of the answer, §9.1 step 5): drop the path.
    case setupFailed(String)
    /// The path failed (§9.7): back to TCP, drop the path.
    case failed(String)
    /// The rate controller picked a new encoder bitrate (bits/s).
    case bitrate(Int)
    /// The next frame must be a resync point (the viewer's `resync_after`, or a dependent message
    /// dropped unacknowledged, §9.3/§9.4). Coalesced: once until a resync point is queued.
    case resyncNeeded
}

/// What a `poll` produced: datagrams to send now, frames whose last fragment was first sent
/// (their `tag`, for FrameTiming), and events.
public struct UdpSendOutput {
    public var datagrams: [(data: Data, to: UdpPeer)] = []
    public var sent: [(tag: UInt64, atUs: UInt64)] = []
    public var events: [UdpSenderEvent] = []
    public init() {}
}

/// The host's side of one UDP video path (PROTOCOL.md §9): probing and path-up, sealing and the
/// replay window, address validation, the frame stream of each epoch (fragmentation, msg_seq),
/// the retransmission buffer with NACKs and tail probes, resync requests, the pacer, the rate
/// controller and the fallback triggers. A path's keys, `seq` and replay window live as long as
/// this object; a retry is a new one.
///
/// Not thread-safe, no I/O, no clock: every call takes `nowUs` (the host's monotonic µs), and the
/// owner sends what `poll` returns and calls `poll` again by `nextWakeUs`.
public final class UdpVideoSender {
    public struct Limits: Sendable {
        public var probeSetupUs: UInt64 = 20_000
        public var probeSetupMax = 150
        public var probeKeepaliveUs: UInt64 = 1_000_000
        public var setupTimeoutUs: UInt64 = 3_000_000
        public var deadPathUs: UInt64 = 3_000_000
        /// Messages are kept for retransmission at most this long / this many bytes (§9.3).
        public var retainUs: UInt64 = 1_000_000
        public var retainBytes = 32 * 1024 * 1024
        /// Backpressure (§9.8): this much data at the pace rate, or `backlogMaxBytes`.
        public var backlogUs: UInt64 = 50_000
        public var backlogMaxBytes = 2 * 1024 * 1024
        /// What waits for longer than this at a new pace is dropped.
        public var staleUs = 300_000.0
        /// Tail probes back off up to this interval (§9.4).
        public var tailMaxUs: UInt64 = 250_000
        /// While the line stands still: this is how the host learns that it goes on.
        public var tailStillUs: UInt64 = 100_000
        /// Probes to a candidate address (roaming, §9.2): every probeSetupUs, at most this many,
        /// then every candidateProbeSlowUs while it keeps sending.
        public var candidateProbeMax = 50
        public var candidateProbeSlowUs: UInt64 = 250_000
        public init() {}
    }

    public enum Phase: Equatable, Sendable {
        case probing
        /// Path proven, no epoch yet.
        case up
        case streaming(epoch: UInt16)
        /// Dropped (setup failed, fallback, closed): nothing more is sent.
        case dead
    }

    private struct Message {
        let seq: UInt32
        let data: Data
        let flags: UInt8
        let fragCount: Int
        let tag: UInt64?
        let enqueuedUs: UInt64
        var nextNew = 0
        var lastSentUs: UInt64 = 0
        /// When the last fragment was first sent: retention's 1 s counts from here (§9.3).
        var doneUs: UInt64?
        var lastResend: [Int: UInt64] = [:]
        var resendPending = Set<Int>()
        var fullySent: Bool { nextNew >= fragCount }
        var independent: Bool { flags & UdpFragment.independent != 0 }
    }

    public let connId: UInt32
    public let maxDatagram: Int
    public let fragSize: Int
    public var limits: Limits
    private let keyH2C: SymmetricKey
    private let keyC2H: SymmetricKey

    public private(set) var phase: Phase = .probing
    /// Where datagrams go: the TCP peer at the answered port, then a candidate once it answered a
    /// probe sent to it, from there (§9.2). No address is trusted on authentication alone: a
    /// datagram can be captured and replayed from elsewhere before the original arrives.
    public private(set) var destination: UdpPeer
    /// A new source address heard from: it gets Probes only, until a ProbeAck comes back from it.
    public private(set) var candidate: UdpPeer?
    private var candidateProbes = Set<UInt64>()
    private var candidateProbesSent = 0
    private var lastCandidateProbeUs: UInt64?
    /// When the candidate last sent an authenticated datagram: it is probed only while it keeps
    /// sending, and forgotten after `deadPathUs` of silence (no endless probes to an address that
    /// a replayed datagram named once).
    private var candidateLastRxUs: UInt64 = 0
    public private(set) var srttUs: Double?
    public private(set) var rate: LineRate
    public private(set) var pacer: UdpPacer
    private var replay = UdpReplayWindow()
    private var txSeq: UInt64 = 0

    // Probing.
    private var nextProbeId: UInt64 = 1
    private var startUs: UInt64
    private var probesSent = 0
    private var lastProbeUs: UInt64?
    /// Probes awaiting their ProbeAck: when and where each went.
    private var outstandingProbes: [UInt64: (us: UInt64, to: UdpPeer)] = [:]
    private var gotAck = false
    private var lastRxUs: UInt64?

    // The stream.
    private var messages: [Message] = []
    private var nextMsgSeq: UInt32 = 0
    private var retx: [(seq: UInt32, frag: Int)] = []
    private var retxHead = 0
    private var pendingBytes = 0
    private var lastFeedbackUs: UInt64?
    private var lastFeedbackSeq: UInt64?
    /// msg_seq of the newest resync point queued in this epoch; a resync was asked for and not
    /// yet answered with one (coalescing).
    private var lastResyncSeq: UInt32?
    private var resyncRequested = false
    // Tail probe of the newest message: when it's due next and the current interval.
    private var tailSeq: UInt32?
    private var tailDueUs: UInt64 = 0
    private var tailIntervalUs: UInt64 = 0
    /// Checkpoints (time, seq sent then), at most one per 10 ms, for ~5 s (fallback trigger 2,
    /// §9.7). Seqs are contiguous, so a checkpoint stands for every datagram up to its seq; one
    /// per datagram would cover too little time at high rates.
    private var sentCheckpoints = [(us: UInt64, seq: UInt64)](repeating: (0, 0), count: 512)
    private var sentCheckpointCount = 0
    private static let checkpointGapUs: UInt64 = 10_000
    /// So many datagrams, all lost and nothing else heard of, show that a path carries nothing (§9.7).
    /// A path nothing is known about yet has no more than 27 under way.
    private static let allLost: UInt64 = 20
    /// And nothing for so long, µs, or two round trips. Once a path has carried pictures: four. Wi-Fi, mobile
    /// data and VPNs stand still for a good part of a second now and then. That is over sooner than TCP, which
    /// stood still as well, is back at speed.
    private static let allLostFor = 300_000.0
    private static let allLostLater = 1_000_000.0
    /// Nothing for so long, µs, and a round trip: the line stood still.
    private static let pauseUs = 150_000.0
    /// Datagrams that left and that no report has passed yet, the newest last (`txSeq - 1`), and their
    /// bytes. `fresh`: a fragment for the first time. The viewer reports it soon, so its report times
    /// the round trip.
    private var underWay: ArraySlice<(bytes: Int, us: UInt64, fresh: Bool)> = []
    public private(set) var underWayBytes: UInt64 = 0
    /// The newest that the viewer has, and how many it had then (it wraps).
    private var highest: (seq: UInt64, packets: UInt32)?
    /// The viewer had a part of a picture.
    private var carried = false
    /// The line stands still, with a good number of datagrams under way: nothing new is made for it.
    private var still = false
    /// When something last passed, or began to be under way after everything had.
    private var passedUs: UInt64
    /// What was under way was given up without word of it.
    private var unheard = false
    /// From when on what is under way now is waited for.
    private var patientFromUs: UInt64
    /// The same count as the viewer's `rx_bytes`, which wraps.
    private var arrivedBytes: UInt64 = 0
    /// The time of the poll or receive in progress (stamps the checkpoints).
    private var clockUs: UInt64 = 0
    private var outbox: [(Data, UdpPeer)] = []
    private var pendingEvents: [UdpSenderEvent] = []

    /// Counters for the log (totals over the path).
    public struct Stats: Sendable {
        public var datagrams = 0, bytes = 0, fragments = 0, retransmits = 0, tailProbes = 0
        public var nackRanges = 0, feedbacks = 0, rxDropped = 0, messages = 0, resyncRequests = 0, roams = 0
        /// How often the line stood still, and the longest time.
        public var stills = 0, longestStillUs: UInt64 = 0
    }
    public private(set) var stats = Stats()

    /// Starts probing toward `destination` (the TCP peer at the answered port) at `nowUs`.
    public init(connId: UInt32, keyH2C: Data, keyC2H: Data, maxDatagram: Int = Int(UdpVideo.defaultMaxDatagram),
                destination: UdpPeer, ceilingBps: Int, nowUs: UInt64, limits: Limits = Limits()) {
        self.connId = connId
        self.keyH2C = SymmetricKey(data: keyH2C)
        self.keyC2H = SymmetricKey(data: keyC2H)
        self.maxDatagram = maxDatagram
        self.fragSize = UdpVideo.fragmentSize(maxDatagram: maxDatagram)
        self.destination = destination
        self.limits = limits
        startUs = nowUs
        passedUs = nowUs
        patientFromUs = nowUs
        rate = .udp(ceiling: ceilingBps, known: nil)
        pacer = UdpPacer(rateBps: UdpPacer.paceBps(bitrate: ceilingBps))
    }

    public var isStreaming: Bool { if case .streaming = phase { return true }; return false }
    public var epoch: UInt16? { if case let .streaming(e) = phase { return e }; return nil }

    // MARK: Epochs (§9.6)

    /// The host sent VideoPath(1, epoch, 0) (after the configs, on TCP): the frames of `epoch`
    /// start at msg_seq 0; whatever the previous epoch still held is dropped. False if the path
    /// isn't up.
    @discardableResult
    public func beginEpoch(_ epoch: UInt16, nowUs: UInt64) -> Bool {
        switch phase {
        case .up, .streaming: break
        case .probing, .dead: return false
        }
        clearStream()
        phase = .streaming(epoch: epoch)
        lastFeedbackUs = nil
        return true
    }

    /// The path is dropped (VideoPath(0) sent, or the session ended): nothing more is sent.
    public func close() {
        clearStream()
        phase = .dead
    }

    private func clearStream() {
        still = false  // the first frame of an epoch goes out in any case
        messages.removeAll()
        retx.removeAll(); retxHead = 0
        pendingBytes = 0
        nextMsgSeq = 0
        lastResyncSeq = nil
        resyncRequested = false
        tailSeq = nil
    }

    // MARK: The frame stream (§9.3)

    /// Queues one VideoFrame (the TCP plaintext: type ‖ payload). `resync`: a base keyframe;
    /// `independent`: a sharp-layer frame. `tag` comes back in `UdpSendOutput.sent` once its last
    /// fragment was first sent. Returns its msg_seq, or nil when not streaming (or the epoch's
    /// msg_seq is used up: start a new epoch).
    @discardableResult
    public func enqueue(_ message: Data, resync: Bool, independent: Bool, tag: UInt64? = nil, nowUs: UInt64) -> UInt32? {
        guard isStreaming, !message.isEmpty, message.count <= UdpVideo.maxMessageLen, nextMsgSeq < UInt32.max else { return nil }
        let n = UdpFragment.count(len: message.count, fragSize: fragSize)
        let flags = (resync ? UdpFragment.resync : 0) | (independent ? UdpFragment.independent : 0)
        let seq = nextMsgSeq
        nextMsgSeq += 1
        if resync { lastResyncSeq = seq; resyncRequested = false }
        messages.append(Message(seq: seq, data: message, flags: flags, fragCount: n, tag: tag, enqueuedUs: nowUs))
        pendingBytes += message.count + n * overhead
        stats.messages += 1
        return seq
    }

    /// The epoch's msg_seq space is used up (§9.6: start a new epoch with the same config).
    public var epochExhausted: Bool { nextMsgSeq == UInt32.max }

    private var overhead: Int { UdpVideo.headerLen + UdpVideo.tagLen + UdpVideo.fragmentHeaderLen }

    /// Bytes waiting in the pacer (new fragments and retransmissions).
    public var backlogBytes: Int { pendingBytes }

    /// Backpressure (§9.8): skip encoding while more than `backlogUs` of data at the pace rate,
    /// or `backlogMaxBytes`, waits in the pacer, or while nothing gets through.
    public var backedUp: Bool {
        let paced = Int(Double(pacer.rateBps) / 8 * Double(limits.backlogUs) / 1e6)
        return still || pendingBytes > min(paced, limits.backlogMaxBytes)
    }

    /// A base keyframe still has fragments that never left (a viewer's RequestKeyframe is
    /// answered by it).
    public var keyframeUnsent: Bool { messages.contains { $0.flags & UdpFragment.resync != 0 && !$0.fullySent } }

    /// Messages held for retransmission (sent or not), for tests and the log.
    public var heldMessages: Int { messages.count }

    /// Before the first epoch. `known`: what the line did so far, on TCP or another path.
    public func startRate(ceiling: Int, known: LineKnown?) {
        rate = .udp(ceiling: ceiling, known: known)
        if let srttUs { rate.roundTrip(UInt64(srttUs)) }
        pacer.rateBps = rate.pace
    }

    /// The viewer's settings or the picture changed (§9.8). Returns the bitrate to use.
    @discardableResult
    public func newCeiling(_ bps: Int) -> Int {
        rate.setCeiling(bps)
        pacer.rateBps = rate.pace
        return rate.bitrate
    }

    /// Something about the line may change the bitrate and the pace.
    private func news(_ change: (inout LineRate) -> Void) {
        let before = rate.bitrate
        change(&rate)
        if rate.bitrate != before { pendingEvents.append(.bitrate(rate.bitrate)) }
        pacer.rateBps = rate.pace
        if rate.bitrate < before, Double(pendingBytes) * 8e6 / Double(pacer.rateBps) > limits.staleUs { dropUnsent() }
    }

    /// The line became much slower, or stands still, and what waits was made before. Nobody has seen any
    /// of it: a new keyframe is there sooner.
    private func dropUnsent() {
        guard let i = messages.firstIndex(where: { $0.nextNew == 0 }) else { return }
        nextMsgSeq = messages[i].seq
        messages.removeSubrange(i...)
        if let s = lastResyncSeq, s >= nextMsgSeq { lastResyncSeq = nil }
        recountPending()
        resyncRequested = false
        requestResync()
    }

    /// A new keyframe instead of repairing pictures from before a pause.
    private func forget() {
        guard !messages.isEmpty else { return }
        messages.removeAll()
        lastResyncSeq = nil
        recountPending()
        requestResync()
    }

    private func index(of seq: UInt32) -> Int? {
        guard let first = messages.first?.seq, seq >= first else { return nil }
        let i = Int(seq - first)
        guard i < messages.count, messages[i].seq == seq else { return nil }
        return i
    }

    private func requestResync() {
        guard !resyncRequested else { return }
        resyncRequested = true
        stats.resyncRequests += 1
        pendingEvents.append(.resyncNeeded)
    }

    // MARK: Receiving (§9.2, §9.4)

    /// One datagram from the socket with this path's conn_id. Drops (and counts) anything that
    /// isn't authentic, is a replay, or doesn't decode. Returns whether it authenticated; only then
    /// is there anything for `poll` to do.
    @discardableResult
    public func receive(_ dg: Data, from: UdpPeer, nowUs: UInt64) -> Bool {
        guard phase != .dead, let (conn, seq) = UdpDatagram.header(dg), conn == connId, replay.check(seq),
              let (_, _, pt) = UdpDatagram.open(key: keyC2H, dg) else { stats.rxDropped += 1; return false }
        replay.update(seq)
        clockUs = nowUs
        lastRxUs = nowUs
        // A new source (NAT rebinding, roaming, or a replay from elsewhere) is only a candidate
        // until it answers a probe sent to it (§9.2).
        if from != destination {
            // Share both the count and spacing across unvalidated sources. Only validation
            // or silence starts a fresh burst, even if receive runs before the expiry poll.
            let fresh = candidate == nil || nowUs >= candidateLastRxUs + limits.deadPathUs
            if fresh {
                candidateProbesSent = 0
                lastCandidateProbeUs = nil
            }
            if fresh || from != candidate { candidateProbes.removeAll() }
            candidate = from
            candidateLastRxUs = nowUs
        }
        guard let p = try? UdpPayload.decode(pt, fragSize: fragSize, fromHost: false) else { stats.rxDropped += 1; return true }
        // Only an answer from where the probe went, echoing what it carried, proves the viewer holds
        // the keys there. A candidate needs an answer to a probe sent to it since it became one.
        var ack: (us: UInt64, to: UdpPeer)?
        if case let .probeAck(id, sent) = p, let probe = outstandingProbes[id], probe.to == from, probe.us == sent,
           from == destination || candidateProbes.contains(id) {
            ack = probe
            outstandingProbes.removeValue(forKey: id)
        }
        if from != destination {
            // Anything else from a candidate (Feedback, Probes) is ignored until it is validated.
            guard ack != nil else { return true }
            destination = from
            candidate = nil
            candidateProbes.removeAll()
            stats.roams += 1
        }
        switch p {
        case let .probe(id, sent):
            // Answered at once, to the datagram's source (§9.5): a ProbeAck is as small as the probe.
            if let d = seal(.probeAck(id: id, sentUs: sent)) { outbox.append((d, from)) }
        case .probeAck:
            guard let probe = ack else { return true }
            let sentAt = probe.us
            let sample = Double(nowUs >= sentAt ? nowUs - sentAt : 0)
            srttUs = srttUs.map { 0.875 * $0 + 0.125 * sample } ?? sample
            gotAck = true
        case let .feedback(f):
            feedback(f, seq: seq, nowUs: nowUs)
        case .fragment:
            stats.rxDropped += 1
        }
        return true
    }

    private func feedback(_ f: UdpFeedback, seq: UInt64, nowUs: UInt64) {
        // Only a newer Feedback of the current epoch counts (§9.4).
        // highest_rx at or past our next seq reports datagrams never sent: not a real Feedback.
        guard case let .streaming(epoch) = phase, f.epoch == epoch, lastFeedbackSeq.map({ seq > $0 }) ?? true, f.highestRx < txSeq,
              // next_seq or resync_after past the messages sent: not a real Feedback either.
              f.nextSeq <= nextMsgSeq, f.resyncAfter == UdpVideo.noResync || f.resyncAfter < nextMsgSeq else { return }
        lastFeedbackSeq = seq
        stats.feedbacks += 1
        lastFeedbackUs = nowUs
        // §9.7: of the datagrams sent long enough ago for a Feedback to report them, the newest
        // `allLost` all lie above highest_rx: none arrived.
        // One that comes late, through a long queue, still comes: so nothing passed for as long, either.
        let (passed, rtt) = pass(f.highestRx, packets: f.rxPackets, nowUs: nowUs)
        let srtt = srttUs ?? 0
        let patience = UInt64(carried ? max(4 * srtt, Self.allLostLater) : max(2 * srtt, Self.allLostFor))
        if nowUs >= patience, passedUs <= nowUs - patience, let settled = lastSent(atOrBefore: nowUs - patience), settled >= f.highestRx + Self.allLost {
            fail("the viewer's Feedback shows none of the last \(Self.allLost) datagrams sent arrived")
            return
        }
        // Acknowledged: every message below next_seq was delivered or abandoned.
        var dropped = false
        while let m = messages.first, m.seq < f.nextSeq {
            messages.removeFirst()
            dropped = true
        }
        if dropped { recountPending() }
        arrivedBytes += UInt64(f.rxBytes &- UInt32(truncatingIfNeeded: arrivedBytes))
        let seen = LineSeen(sent: UInt64(stats.bytes), passed: passed, arrived: arrivedBytes, rtt: rtt, delay: f.queueDelayUs,
                            datagrams: (f.highestRx, f.rxPackets))
        news { $0.seen(nowUs: nowUs, seen) }
        if f.resyncAfter != UdpVideo.noResync, !(lastResyncSeq.map { $0 > f.resyncAfter } ?? false) { requestResync() }
        stats.nackRanges += f.nacks.count
        let gap = UInt64(max(srttUs ?? 0, 2_000))
        for n in f.nacks {
            guard let i = index(of: n.msgSeq) else { continue }  // no longer held: ignored
            let count = messages[i].fragCount
            let whole = n.count == UdpVideo.wholeMessage && n.first == 0
            let first = whole ? 0 : Int(n.first)
            let end = whole ? count : min(count, Int(n.first) + Int(n.count))  // clamped to frag_count
            guard first < end else { continue }
            for k in first..<end {
                // Not sent yet, already queued again, or resent too recently: ignored.
                guard k < messages[i].nextNew, !messages[i].resendPending.contains(k) else { continue }
                if let last = messages[i].lastResend[k], nowUs < last + gap { continue }
                messages[i].resendPending.insert(k)
                retx.append((n.msgSeq, k))
                pendingBytes += fragBytes(messages[i], k) + overhead
            }
        }
    }

    /// The viewer has datagram `highest`, and `packets` in all. Returns the bytes sent up to it, and how
    /// long it took.
    private func pass(_ highest: UInt64, packets: UInt32, nowUs: UInt64) -> (bytes: UInt64, rtt: UInt64?) {
        let first = txSeq - UInt64(underWay.count)
        var rtt: UInt64?
        // Also one that was given up.
        if self.highest.map({ highest > $0.seq }) ?? true {
            let quiet = nowUs - min(passedUs, nowUs)
            let missing = self.highest.map { Int64(highest - $0.seq) - Int64(packets &- $0.packets) } ?? 0
            self.highest = (highest, packets)
            // A pause that lost what was sent in it, instead of holding it back.
            if missing >= Int64(Self.allLost), Double(quiet) >= (srttUs ?? 0) + Self.pauseUs {
                rate.resumed()
                if still { forget() }
            }
            if still {
                stats.stills += 1
                stats.longestStillUs = max(stats.longestStillUs, quiet)
            }
            (passedUs, patientFromUs, unheard, still) = (nowUs, nowUs, false, false)
        }
        if highest >= first {
            let n = Int(min(highest - first + 1, UInt64(underWay.count)))
            for d in underWay.prefix(n) { underWayBytes -= UInt64(d.bytes) }
            if n > 0 {
                let newest = underWay[underWay.startIndex + n - 1]
                rtt = newest.fresh ? nowUs - min(newest.us, nowUs) : nil
                if newest.fresh { carried = true }
            }
            underWay = underWay.dropFirst(n)
        }
        return (UInt64(stats.bytes) - underWayBytes, rtt)
    }

    private func fragBytes(_ m: Message, _ k: Int) -> Int { min(fragSize, m.data.count - k * fragSize) }

    private func unsentBytes(_ m: Message) -> Int {
        guard m.nextNew < m.fragCount else { return 0 }
        return m.data.count - m.nextNew * fragSize + (m.fragCount - m.nextNew) * overhead
    }

    /// Drops retransmissions of messages no longer held and counts the backlog again.
    private func recountPending() {
        retx = retx[retxHead...].filter { index(of: $0.seq) != nil }
        retxHead = 0
        var n = 0
        for m in messages { n += unsentBytes(m) }
        for r in retx { if let i = index(of: r.seq) { n += fragBytes(messages[i], r.frag) + overhead } }
        pendingBytes = n
    }

    // MARK: Sending

    private func seal(_ p: UdpPayload) -> Data? { sealRaw(p.encoded) }

    private func sealRaw(_ payload: Data, fresh: Bool = false) -> Data? {
        guard phase != .dead else { return nil }
        guard txSeq < UInt64.max else {
            fail("the send sequence number would wrap")
            return nil
        }
        let d = UdpDatagram.seal(key: keyH2C, connId: connId, seq: txSeq, payload: payload)
        if sentCheckpointCount == 0 || clockUs >= sentCheckpoints[(sentCheckpointCount - 1) % sentCheckpoints.count].us + Self.checkpointGapUs {
            sentCheckpoints[sentCheckpointCount % sentCheckpoints.count] = (clockUs, txSeq)
            sentCheckpointCount += 1
        }
        txSeq += 1
        stats.datagrams += 1
        stats.bytes += d.count
        if underWay.isEmpty {
            if !unheard { passedUs = clockUs }
            patientFromUs = clockUs
        }
        underWay.append((d.count, clockUs, fresh))
        underWayBytes += UInt64(d.count)
        return d
    }

    /// The next seq this path will use (tests).
    public var nextSendSeq: UInt64 { txSeq }
    /// Test support: continue numbering from `seq` (to reach the wrap).
    @_spi(Testing) public func testSetNextSendSeq(_ seq: UInt64) { txSeq = seq }
    /// Test support: continue the epoch's msg_seq from `seq` (to reach its end).
    @_spi(Testing) public func testSetNextMsgSeq(_ seq: UInt32) { nextMsgSeq = seq }

    /// The last seq known sent at or before `t` (µs): the newest checkpoint that old. It may be
    /// up to 10 ms of datagrams short, which only makes the trigger later.
    private func lastSent(atOrBefore t: UInt64) -> UInt64? {
        var k = sentCheckpointCount - 1
        while k >= 0, k >= sentCheckpointCount - sentCheckpoints.count {
            let e = sentCheckpoints[k % sentCheckpoints.count]
            if e.us <= t { return e.seq }
            k -= 1
        }
        return nil
    }

    private func sendProbe(to peer: UdpPeer, nowUs: UInt64) -> UInt64? {
        let id = nextProbeId
        nextProbeId += 1
        guard let d = seal(.probe(id: id, sentUs: nowUs)) else { return nil }
        outstandingProbes[id] = (nowUs, peer)
        // A candidate's probe ids go with them, so its set is bounded too while it persists.
        if outstandingProbes.count > 256, let oldest = outstandingProbes.keys.min() {
            outstandingProbes.removeValue(forKey: oldest)
            candidateProbes.remove(oldest)
        }
        outbox.append((d, peer))
        return id
    }

    private func fail(_ why: String) {
        guard phase != .dead else { return }
        clearStream()
        phase = .dead
        pendingEvents.append(.failed(why))
    }

    /// Runs timers and the pacer: probes (setup, keepalive, candidate), path-up, fallback
    /// triggers, tail probes, and the fragments the token bucket lets out now (retransmissions first).
    public func poll(nowUs: UInt64) -> UdpSendOutput {
        var out = UdpSendOutput()
        clockUs = nowUs
        switch phase {
        case .dead: break
        case .probing:
            if gotAck {
                phase = .up
                pendingEvents.append(.pathUp)
            } else if nowUs >= startUs + limits.setupTimeoutUs {
                phase = .dead
                let why = lastRxUs != nil ? "the viewer's datagrams arrive, but none of our \(probesSent) probes was acknowledged"
                    : "nothing came back from the viewer for \(probesSent) probes"
                pendingEvents.append(.setupFailed(why))
            } else if probesSent < limits.probeSetupMax, lastProbeUs.map({ nowUs >= $0 + limits.probeSetupUs }) ?? true {
                probesSent += 1
                lastProbeUs = nowUs
                _ = sendProbe(to: destination, nowUs: nowUs)
            }
        case .up, .streaming:
            if let last = lastRxUs, nowUs >= last + limits.deadPathUs {
                fail("nothing from the viewer for \(Int((nowUs - last) / 1000)) ms")
            } else if lastProbeUs.map({ nowUs >= $0 + limits.probeKeepaliveUs }) ?? true {
                lastProbeUs = nowUs
                _ = sendProbe(to: destination, nowUs: nowUs)
            }
        }
        if candidate != nil, nowUs >= candidateLastRxUs + limits.deadPathUs {
            candidate = nil
            candidateProbes.removeAll()
        }
        if let c = candidate, phase != .dead, lastCandidateProbeUs.map({ nowUs >= $0 + candidateProbeGapUs }) ?? true {
            candidateProbesSent += 1
            lastCandidateProbeUs = nowUs
            if let id = sendProbe(to: c, nowUs: nowUs) { candidateProbes.insert(id) }
        }
        if isStreaming { streamChecks(nowUs: nowUs) }
        if isStreaming { release(nowUs: nowUs, into: &out) }
        out.datagrams.append(contentsOf: outbox.map { (data: $0.0, to: $0.1) })
        outbox.removeAll()
        out.events = pendingEvents
        pendingEvents.removeAll()
        return out
    }

    /// Across all candidates, probe every 20 ms for the first 50 probes, then every 250 ms
    /// until validation or 3 s of silence. A new path dark for its first second can still move.
    private var candidateProbeGapUs: UInt64 { candidateProbesSent < limits.candidateProbeMax ? limits.probeSetupUs : limits.candidateProbeSlowUs }

    private func streamChecks(nowUs: UInt64) {
        // No word of what is under way: the viewer hears nothing, or can't say so.
        if !underWay.isEmpty, nowUs >= patientFromUs + rate.patience {
            unheard = true
            if underWay.count >= Int(Self.allLost) {
                // The newest picture then, not all that were made in between.
                still = true
                dropUnsent()
            }
            let bytes = underWayBytes
            underWay = []
            underWayBytes = 0
            news { $0.stalled(nowUs: nowUs, underWay: bytes) }
        }
        if rate.lossyAtFloor {
            fail(String(format: "loss stayed above 20%% for 2 s at the %.0f Mbps floor", Double(rate.floor) / 1e6))
            return
        }
        // Retention (§9.3): at most `retainUs` / `retainBytes`, oldest first, of messages that left
        // completely. Dropping a dependent one unacknowledged makes the next frame a resync point,
        // unless one is already queued after it (a viewer that stops acknowledging would otherwise
        // get a keyframe for every frame dropped).
        var bytes = messages.reduce(0) { $0 + $1.data.count }
        var dropped = false
        while let m = messages.first, m.doneUs.map({ nowUs >= $0 + limits.retainUs }) ?? false || bytes > limits.retainBytes {
            bytes -= m.data.count
            messages.removeFirst()
            dropped = true
            if !m.independent, !(lastResyncSeq.map { $0 > m.seq } ?? false) { requestResync() }
        }
        if dropped { recountPending() }
        // Tail probe (§9.4): while the newest message is unacknowledged, resend its last fragment
        // max(2·srtt, 20 ms) after the last one was sent, then at doubling intervals up to 250 ms.
        if let last = messages.indices.last, messages[last].fullySent {
            let first = UInt64(max(2 * (srttUs ?? 0), 20_000))
            if tailSeq != messages[last].seq {
                tailSeq = messages[last].seq
                tailIntervalUs = first
                tailDueUs = messages[last].lastSentUs + first
            }
            let k = messages[last].fragCount - 1
            // Like a NACK, a probe never resends the fragment within max(srtt, 2 ms) of its last resend.
            let resentUntil = messages[last].lastResend[k].map { $0 + UInt64(max(srttUs ?? 0, 2_000)) } ?? 0
            if nowUs >= tailDueUs, nowUs < resentUntil { tailDueUs = resentUntil }  // sleep until then
            if nowUs >= tailDueUs, !messages[last].resendPending.contains(k) {
                messages[last].resendPending.insert(k)
                retx.append((messages[last].seq, k))
                pendingBytes += fragBytes(messages[last], k) + overhead
                stats.tailProbes += 1
                tailIntervalUs = min(tailIntervalUs * 2, still ? limits.tailStillUs : limits.tailMaxUs)
                tailDueUs = nowUs + tailIntervalUs
            }
        }
    }

    private func release(nowUs: UInt64, into out: inout UdpSendOutput) {
        guard case let .streaming(epoch) = phase else { return }
        pacer.refill(nowUs: nowUs)
        let sentUs = UInt32(truncatingIfNeeded: nowUs)
        while pacer.mayRelease, underWayBytes < rate.maxUnderWay {
            if retxHead < retx.count {
                let r = retx[retxHead]
                retxHead += 1
                if retxHead > 1024 && retxHead * 2 > retx.count { retx.removeFirst(retxHead); retxHead = 0 }
                guard let i = index(of: r.seq) else { continue }
                messages[i].resendPending.remove(r.frag)
                messages[i].lastResend[r.frag] = nowUs
                messages[i].lastSentUs = nowUs
                pendingBytes -= fragBytes(messages[i], r.frag) + overhead
                let p = UdpFragment.encode(message: messages[i].data, fragSize: fragSize, index: r.frag,
                                           flags: messages[i].flags | UdpFragment.retransmit,
                                           epoch: epoch, msgSeq: messages[i].seq, sentUs: sentUs)
                guard let d = sealRaw(p) else { return }
                pacer.spend(d.count)
                stats.retransmits += 1
                out.datagrams.append((d, destination))
                continue
            }
            guard let i = messages.firstIndex(where: { !$0.fullySent }) else { break }
            let k = messages[i].nextNew
            let p = UdpFragment.encode(message: messages[i].data, fragSize: fragSize, index: k, flags: messages[i].flags,
                                       epoch: epoch, msgSeq: messages[i].seq, sentUs: sentUs)
            guard let d = sealRaw(p, fresh: true) else { return }
            messages[i].nextNew += 1
            messages[i].lastSentUs = nowUs
            pendingBytes -= fragBytes(messages[i], k) + overhead
            pacer.spend(d.count)
            stats.fragments += 1
            out.datagrams.append((d, destination))
            if messages[i].fullySent {
                messages[i].doneUs = nowUs
                if let tag = messages[i].tag { out.sent.append((tag, nowUs)) }
            }
        }
    }

    /// When `poll` has something to do next (absolute µs).
    public func nextWakeUs(nowUs: UInt64) -> UInt64 {
        var t = nowUs + 250_000
        switch phase {
        case .dead: return t
        case .probing:
            t = min(t, startUs + limits.setupTimeoutUs)
            if probesSent < limits.probeSetupMax { t = min(t, (lastProbeUs ?? nowUs) + limits.probeSetupUs) }
        case .up, .streaming:
            t = min(t, (lastProbeUs ?? nowUs) + limits.probeKeepaliveUs, nowUs + 50_000)
            if let r = lastRxUs { t = min(t, r + limits.deadPathUs) }
        }
        if candidate != nil { t = min(t, (lastCandidateProbeUs ?? nowUs) + candidateProbeGapUs, candidateLastRxUs + limits.deadPathUs) }
        if isStreaming {
            if underWayBytes >= rate.maxUnderWay {
                t = min(t, patientFromUs + rate.patience)  // or the next Feedback
            } else if pendingBytes > 0 {
                t = min(t, nowUs + max(pacer.waitUs, 500))
            }
            // Not while the last fragment is already queued for resend: the pacer's term above
            // wakes for it, and a due tail probe would otherwise poll every 200 µs until it leaves.
            if let m = messages.last, m.fullySent, !m.resendPending.contains(m.fragCount - 1) {
                t = min(t, tailSeq == m.seq ? tailDueUs : m.lastSentUs + UInt64(max(2 * (srttUs ?? 0), 20_000)))
            }
        }
        return max(t, nowUs + 200)
    }

    /// How many probe ids sent to the candidate are still held (tests).
    public var candidateProbesHeld: Int { candidateProbes.count }

    /// The replay window's highest seen seq (tests).
    public var highestReceivedSeq: UInt64? { replay.highest }

    /// A fresh 32-byte key from the CSPRNG.
    public static func randomKey() -> Data { SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) } }
}

/// When to offer a new path after one failed or never came up (PROTOCOL.md §9.7): after 10 s,
/// 30 s, then 90 s; after the third retry the session stays on TCP.
/// UdpAnswers to offers that timed out (§9.1). Answers are matched to offers by order, so this is
/// only sound while no new offer follows a timed-out one (`mayOffer`).
public struct UdpLateAnswers: Sendable {
    public enum Answer: Equatable, Sendable {
        /// It answers the current offer.
        case current
        /// It answers a timed-out offer: send `reply` if any (VideoPath(0, 0, 0) ends the path an
        /// accepting viewer made, §9.7), and nothing else changes.
        case late(reply: UdpPathMessage?)
    }

    public private(set) var pending = 0
    public init() {}

    /// An offer got no UdpAnswer in time.
    public mutating func timedOut() { pending += 1 }

    /// Whether a new offer may go out: not while an answer to a timed-out one may still arrive.
    public var mayOffer: Bool { pending == 0 }

    public mutating func answer(status: UInt8) -> Answer {
        guard pending > 0 else { return .current }
        pending -= 1
        return .late(reply: status == UdpPathMessage.accept ? .videoPath(path: UdpPathMessage.pathTCP, epoch: 0, firstSeq: 0) : nil)
    }
}

public struct UdpRetrySchedule: Sendable {
    public private(set) var retries: Int

    /// After `failures`, in this session or the viewer's last ones.
    public init(after failures: Int = 0) { retries = failures }

    /// Seconds until the next offer, or nil (given up).
    public mutating func next() -> TimeInterval? {
        let delays: [TimeInterval] = [10, 30, 90]
        defer { retries += 1 }
        return retries < delays.count ? delays[retries] : nil
    }
}

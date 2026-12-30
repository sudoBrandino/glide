import CryptoKit
import Foundation

/// The tunnel between two paired computers (docs/AWAY_PROTOCOL.md §4): one stream of bytes each way
/// over sealed packets, which go through the meeting point's server or directly, whichever works.
/// No sockets, threads or clock: `AwayCarrier` calls it with packets and the time, and sends what `poll`
/// gives. The same as `windows/src/away/tunnel.rs`. For one queue.
public final class AwayTunnel {
    /// How a packet travels. The local socket follows from the address family.
    public enum Way: Hashable { case relay, direct(AwayAddress) }

    /// Why a tunnel ended.
    public enum Over {
        /// Both sides have sent everything, or one said that it is done.
        case done
        /// Nothing arrived for 10 s, or there was no way to send for as long.
        case silent
        /// One side found an error.
        case error
    }

    /// Bytes on their way, and bytes that arrived and weren't read, in each direction.
    public static let buffer: UInt64 = 4 << 20
    /// Bytes that wait to be sent for the first time: enough to keep sending, no more, so that a key press never queues behind much.
    private static let minAhead = 32 * 1024
    private static let maxGaps = 64
    /// Pieces of the stream that arrived ahead of a missing one. An honest sender never gets near it.
    private static let maxPieces = 4096
    private static let ackAfter = 5 * awayMs
    private static let silence = 10 * awaySecond
    /// A proven path that isn't used answers a ping every 5 s.
    private static let deadStandby = 16 * awaySecond
    private static let deadPath = 2500 * awayMs
    private static let activePing = 500 * awayMs, relayPing = 3 * awaySecond, firstPing = 250 * awayMs, fullPing = 250 * awayMs
    private static let fullPings = 4
    private static let maxFound = 4
    /// Addresses taken from the other side over a tunnel's whole life.
    private static let maxTold = 64

    private struct Path {
        var id: UInt32
        let way: Way
        var flow: AwayFlow
        let told: Bool
        /// Pinged since, for the rhythm of §4.3.
        var since: Us
        /// First found or last advertised. Restarting probes doesn't make a stale address new.
        var listed: Us
        /// The last answer to a ping. Other packets don't count: their source can be forged.
        var heard: Us
        /// Full packets pass both ways. Always true for the server.
        var proven: Bool
        var pings: [(id: UInt64, at: Us, full: Bool)] = []
        var nextPing: Us
        var fullLeft = 0
        var rtt = Us.max
        /// The newest acknowledged packet: its number, and how long its round trip took.
        var newest: (number: UInt64, rtt: Us)?
        var isDirect: Bool { way != .relay }
    }

    /// A packet that must arrive, with what it carries.
    private struct Sent {
        var path: UInt32 = 0
        var number: UInt64 = 0
        var at: Us = 0
        var size = 0
        var stream: Range<UInt64>?
        var finish = false
        var addresses: UInt32?
    }

    /// Packets by their number, which only grows.
    private struct Log {
        private var items: [(seq: UInt64, sent: Sent?)] = []
        private var head = 0
        private(set) var count = 0

        var first: (seq: UInt64, sent: Sent)? { items.count > head ? (items[head].seq, items[head].sent!) : nil }
        private func index(_ seq: UInt64) -> Int {
            var lo = head, hi = items.count
            while lo < hi {
                let mid = (lo + hi) / 2
                if items[mid].seq < seq { lo = mid + 1 } else { hi = mid }
            }
            return lo
        }
        mutating func add(_ seq: UInt64, _ s: Sent) {
            if let last = items.last, last.seq > seq { items.insert((seq, s), at: index(seq)) } else { items.append((seq, s)) }
            count += 1
        }
        func numbers(_ from: UInt64, _ to: UInt64) -> [UInt64] {
            var out: [UInt64] = [], i = index(from)
            while i < items.count, items[i].seq < to {
                if items[i].sent != nil { out.append(items[i].seq) }
                i += 1
            }
            return out
        }
        mutating func remove(_ seq: UInt64) -> Sent? {
            let i = index(seq)
            guard i < items.count, items[i].seq == seq, let s = items[i].sent else { return nil }
            items[i].sent = nil
            count -= 1
            // The first one is always a packet that is still there.
            while head < items.count, items[head].sent == nil { head += 1 }
            if head == items.count { items.removeAll(keepingCapacity: true); head = 0 }
            else if head > 1024 && head > items.count / 2 { items.removeFirst(head); head = 0 }
            return s
        }
        /// In order, until `body` returns false.
        func forEach(_ body: (UInt64, Sent) -> Bool) {
            for i in head..<items.count { if let s = items[i].sent, !body(items[i].seq, s) { return } }
        }
    }

    private let viewer: Bool, relays: Bool
    private let sealKey: SymmetricKey, openKey: SymmetricKey
    private var seq: UInt64 = 0
    private var paths: [Path] = []
    private var active: UInt32?
    private var pathIds: UInt32 = 0
    /// The path that the last acknowledgement came by.
    private var acksBy: UInt32 = 0
    private var pongs: [(Way, UInt64)] = []

    private var sent = Log()
    /// Given up on, in case they arrive after all.
    private var gone = Log()
    private var lossTimer = Us.max
    /// The last time something that must arrive went out, and how often nothing came back since.
    private var lastSent: Us
    private var tries = 0
    private var probe = false

    private var out = AwayBytes()
    private var outBase: UInt64 = 0, outNext: UInt64 = 0
    private var acked = AwayRanges(), again = AwayRanges()
    private var credit = AwayTunnel.buffer
    private var finishAt: UInt64?
    private var finishDue = false, finishAcked = false

    private var replay = UdpReplayWindow()
    private var got = AwayRanges()
    private var largestAt: Us
    private var toAck = 0
    private var ackNow = false
    private var ackBy = Us.max

    private var inq = AwayBytes()
    private var inBase: UInt64 = 0
    private var pieces = AwayRanges()
    private var toldCredit = AwayTunnel.buffer
    private var inFinish: UInt64?

    private var mine: [AwayAddress] = []
    private var mineVersion: UInt32 = 0
    private var mineDue = false
    private var toldCount = 0
    private var addressesWanted = false

    /// A valid packet has arrived: the other side is there. Until then the host sends nothing at all.
    public private(set) var awake = false
    private var heard: Us, waySeen: Us
    private var video: Us?
    public private(set) var over: Over?
    private var farewells = 0

    /// `relayKbps`: how fast the server said that it relays, 0 = not said.
    public init(_ now: Us, viewer: Bool, relays: Bool, relayKbps: UInt32, keys: AwayPair.TunnelKeys) {
        self.viewer = viewer
        self.relays = relays
        (sealKey, openKey) = viewer ? (keys.v2h, keys.h2v) : (keys.h2v, keys.v2h)
        (lastSent, largestAt, heard, waySeen) = (now, now, now, now)
        active = addPath(now, .relay, told: false, limit: relayKbps > 0 ? Double(relayKbps) * 1000 / 8 * 0.95 : nil)
    }

    private func addPath(_ now: Us, _ way: Way, told: Bool, limit: Double?) -> UInt32 {
        let id = pathIds
        pathIds += 1
        paths.append(Path(id: id, way: way, flow: AwayFlow(now, rtt: nil, limit: limit), told: told, since: now, listed: now, heard: now, proven: way == .relay, nextPing: now))
        return id
    }

    // MARK: The application's side

    /// Takes bytes to send; returns how many. Less than all when enough are waiting already.
    public func write(_ data: Data) -> Int {
        if finishAt != nil || over != nil { return data.count }  // nobody will read them
        let window = activeIndex.map { paths[$0].flow.window } ?? 0
        let waiting = Int(outEnd - outNext + again.sum)
        let n = min(max(0, max(Self.minAhead, window / 4) - waiting), Int(Self.buffer) - out.count, data.count)
        out.append(data.prefix(n))
        return n
    }
    /// No more bytes will be written.
    public func finish() {
        if finishAt == nil { (finishAt, finishDue) = (outEnd, true) }
    }
    /// Everything written has arrived, `finish` included.
    public var delivered: Bool { finishAcked && out.count == 0 }
    /// Up to `max` bytes that arrived.
    public func read(max: Int) -> Data {
        let n = min(max, readable)
        let d = inq.copy(0, n)
        inq.drop(n)
        inBase += UInt64(n)
        // Tell the other side when it could be waiting for room.
        if awake && inBase + Self.buffer >= toldCredit + Self.buffer / 4 { ackNow = true }
        return d
    }
    public var readable: Int {
        guard let p = pieces.ranges.first, p.lowerBound <= inBase else { return 0 }
        return Int(p.upperBound - inBase)
    }
    /// The other side has written everything, and all of it was read.
    public var ended: Bool { inFinish == inBase }
    public func close(_ why: Over) {
        guard over == nil else { return }
        over = why
        farewells = awake ? 3 : 0
    }

    // MARK: Paths

    /// True once after the other side was heard, and after a direct path was lost: open the sockets,
    /// find out this computer's addresses and give them to `setAddresses`.
    public func wantsAddresses() -> Bool {
        defer { addressesWanted = false }
        return addressesWanted
    }
    /// Where this computer can be reached. Replaces what was said before.
    public func setAddresses(_ all: [AwayAddress]) {
        let list = Array(all.prefix(AwayWire.maxAddresses))
        guard !list.isEmpty, list != mine else { return }
        mine = list
        mineVersion += 1
        mineDue = true
    }
    /// The connection to the server is gone.
    public func relayGone() {
        guard let i = paths.firstIndex(where: { !$0.isDirect }) else { return }
        let relay = paths.remove(at: i).id
        if active == relay { active = nil }
        retryPath(relay)
    }
    /// The address that packets go to when they don't go through the server.
    public var direct: AwayAddress? {
        guard let i = activeIndex, case let .direct(a) = paths[i].way else { return nil }
        return a
    }
    /// Whether `from` is a path of this tunnel, for datagrams that aren't its own.
    public func knows(_ from: AwayAddress) -> Bool { paths.contains { $0.proven && $0.way == .direct(from) } }
    /// A UDP video datagram goes out on the direct path.
    public func videoSent(_ now: Us) { video = now }

    private func index(_ id: UInt32?) -> Int? { paths.firstIndex { $0.id == id } }
    private var activeIndex: Int? { index(active) }
    private var outEnd: UInt64 { outBase + UInt64(out.count) }

    private func choose() {
        let best = paths.filter { $0.proven && $0.isDirect }.min { $0.rtt < $1.rtt }
        if let i = activeIndex, paths[i].proven, paths[i].isDirect {
            // Not back and forth between two that are about as fast.
            let now = paths[i].rtt
            if let b = best, b.rtt < now, now - b.rtt > max(now / 5, 5 * awayMs) { active = b.id }
        } else {
            active = (best ?? paths.first { !$0.isDirect })?.id
        }
    }

    // MARK: Receiving

    /// A packet has arrived; what it says is only looked at when its tag is right.
    public func received(_ now: Us, from: Way, _ packet: Data) {
        guard over == nil, let seq = AwayWire.claimed(packet), seq < .max, replay.check(seq), let plain = AwayWire.open(openKey, packet) else { return }
        replay.update(seq)
        if !awake { (awake, addressesWanted) = (true, true) }
        heard = now
        let newest = got.ranges.last?.upperBound ?? 0
        got.add(seq, seq + 1)
        if seq >= newest { largestAt = now }
        if got.ranges.count > Self.maxGaps { got.dropFirst() }
        let path = pathFrom(now, from)
        var mustAck = false
        for f in AwayWire.frames(plain) {
            switch f {
            case .pad: break
            case let .ping(id):
                var ok = true
                if case let .direct(a) = from { ok = a.maySend }
                if ok && pongs.count < 16 { pongs.append((from, id)) }
            case let .pong(id): pong(now, path, id)
            case let .stream(offset, data):
                mustAck = true
                if !take(offset, data) { return close(.error) }
            case let .finish(len):
                mustAck = true
                if len < pieces.ranges.last?.upperBound ?? 0 || len != inFinish ?? len { return close(.error) }
                inFinish = len
            case let .ack(largest, delay, credit, ranges): acknowledged(now, path, largest, Us(delay), credit, ranges)
            case let .addresses(list):
                mustAck = true
                list.forEach { told(now, $0) }
            case let .close(reason): over = reason == 0 ? .done : .error
            }
        }
        if mustAck {
            toAck += 1
            if toAck >= 2 || seq != newest { ackNow = true }
            ackBy = min(ackBy, now + Self.ackAfter)
        }
    }

    /// The path that a valid packet came by; a new one if nobody named the address before.
    private func pathFrom(_ now: Us, _ from: Way) -> UInt32? {
        if let p = paths.first(where: { $0.way == from }) { return p.id }
        guard case let .direct(a) = from, a.maySend, makeRoom(now, told: false, Self.maxFound) else { return nil }
        return addPath(now, from, told: false, limit: nil)
    }

    /// At most `most` direct paths that were told or found. Only one that had its chance makes room.
    private func makeRoom(_ now: Us, told: Bool, _ most: Int) -> Bool {
        let same = paths.indices.filter { paths[$0].told == told && paths[$0].isDirect }
        if same.count < most { return true }
        guard let old = same.first(where: { !paths[$0].proven && now > max(paths[$0].listed, paths[$0].heard) + Self.silence }) else { return false }
        paths.remove(at: old)
        return true
    }

    private func told(_ now: Us, _ a: AwayAddress) {
        guard a.maySend, toldCount < Self.maxTold else { return }
        if let i = paths.firstIndex(where: { $0.way == .direct(a) }) {
            paths[i].listed = now
            // Said again: it may work now.
            if now > paths[i].since + Self.silence {
                (paths[i].since, paths[i].nextPing) = (now, now)
                toldCount += 1
            }
        } else if makeRoom(now, told: true, AwayWire.maxAddresses) {
            toldCount += 1
            _ = addPath(now, .direct(a), told: true, limit: nil)
        }
    }

    private func pong(_ now: Us, _ path: UInt32?, _ id: UInt64) {
        guard let path, let i = index(path) else { return }
        // Lost full probes would stay forever if every subsequent small ping got an answer.
        while let first = paths[i].pings.first, now >= first.at + Self.deadPath { paths[i].pings.removeFirst() }
        guard let n = paths[i].pings.firstIndex(where: { $0.id == id }) else { return }
        let ping = paths[i].pings.remove(at: n)
        let rtt = max(now > ping.at ? now - ping.at : 0, 1)
        paths[i].heard = now
        paths[i].rtt = paths[i].rtt == .max ? rtt : (3 * paths[i].rtt + rtt) / 4
        guard paths[i].isDirect, !paths[i].proven else { return }
        if ping.full {
            // A new start for its speed too, and a new id: what was sent on it before doesn't count.
            (paths[i].id, paths[i].proven, paths[i].newest) = (pathIds, true, nil)
            paths[i].flow = AwayFlow(now, rtt: rtt, limit: nil)
            pathIds += 1
            choose()
        } else if paths[i].fullLeft == 0 && !paths[i].pings.contains(where: \.full) {
            paths[i].fullLeft = Self.fullPings
            paths[i].nextPing = now
        }
    }

    /// False = the other side breaks the rules.
    private func take(_ offset: UInt64, _ data: Data) -> Bool {
        let end = offset + UInt64(data.count)
        if end > inBase + Self.buffer || end > inFinish ?? .max { return false }
        for r in pieces.missing(max(offset, inBase), end) {
            let from = data.startIndex + Int(r.lowerBound - offset)
            inq.write(data[from ..< from + r.count], at: Int(r.lowerBound - inBase))
        }
        pieces.add(offset, end)
        return pieces.ranges.count <= Self.maxPieces
    }

    private func acknowledged(_ now: Us, _ by: UInt32?, _ largest: UInt64, _ delay: Us, _ more: UInt64, _ ranges: [AwayWire.AckRange]) {
        guard largest < seq else { return }
        credit = max(credit, more)
        if let by, by != acksBy {
            acksBy = by
            for i in paths.indices { paths[i].flow.forgetBase(now) }
        }
        var to = largest + 1
        var progress = false
        for r in ranges {
            let end = to - UInt64(r.skip)
            to = end - UInt64(r.count)
            for n in sent.numbers(to, end) {
                guard let s = sent.remove(n) else { continue }
                progress = true
                let rtt = now > s.at ? now - s.at : 0
                if let i = index(s.path) {
                    if paths[i].newest.map({ s.number > $0.number }) ?? true { paths[i].newest = (s.number, rtt) }
                    paths[i].flow.arrived(s.number, s.size)
                    if n == largest { paths[i].flow.measured(now, rtt > delay ? rtt - delay : 0) }
                }
                confirm(s)
            }
            for n in gone.numbers(to, end) {
                guard let s = gone.remove(n) else { continue }
                if let i = index(s.path) {
                    let expected = s.at + paths[i].flow.srtt
                    paths[i].flow.arrivedAfterAll(s.number, late: now > expected ? now - expected : 0)
                }
                confirm(s)
            }
        }
        if progress { tries = 0 }
        findLost(now)
        for i in paths.indices { if let n = paths[i].newest { paths[i].flow.judge(now, newest: n.number) } }
    }

    private func confirm(_ s: Sent) {
        if let r = s.stream {
            again.remove(r.lowerBound, r.upperBound)
            acked.add(max(r.lowerBound, outBase), r.upperBound)
            if let a = acked.ranges.first, a.lowerBound <= outBase {
                out.drop(Int(a.upperBound - outBase))
                outBase = a.upperBound
                acked.dropFirst()
            }
        }
        if s.finish { finishAcked = true }
        if s.addresses == mineVersion { mineDue = false }
    }

    /// What `s` carried has to go out again, as far as it hasn't arrived.
    private func `repeat`(_ s: Sent) {
        if let r = s.stream {
            for m in acked.missing(max(r.lowerBound, outBase), r.upperBound) { again.add(m.lowerBound, m.upperBound) }
        }
        if s.finish && !finishAcked { finishDue = true }
        if s.addresses == mineVersion { mineDue = true }
    }

    /// A path disappeared. Don't wait for a timeout or another ACK to resend its outstanding data.
    private func retryPath(_ path: UInt32) {
        var stuck: [UInt64] = []
        sent.forEach { n, s in
            if s.path == path { stuck.append(n) }
            return true
        }
        for n in stuck {
            guard let s = sent.remove(n) else { continue }
            if let i = index(path) { paths[i].flow.dropped(s.size) }
            self.repeat(s)
        }
        tries = 0
    }

    private func findLost(_ now: Us) {
        lossTimer = .max
        var lost: [UInt64] = []
        sent.forEach { seq, s in
            let isActive = s.path == active
            var due: Us = 0
            if let i = index(s.path) {
                if let n = paths[i].newest, n.number > s.number {
                    due = s.at + n.rtt + (n.number >= s.number + 3 ? 1 : 2) * paths[i].flow.slack
                } else if !isActive {
                    // Nothing behind it on a path that isn't used any more.
                    due = s.at + paths[i].flow.patience
                } else {
                    return false
                }
            }
            if due <= now {
                lost.append(seq)
            } else {
                lossTimer = min(lossTimer, due)
                if isActive { return false }
            }
            return true
        }
        for n in lost {
            guard let s = sent.remove(n) else { continue }
            if let i = index(s.path) { paths[i].flow.lost(s.number, s.size) }
            self.repeat(s)
            gone.add(n, s)
        }
        while let g = gone.first, gone.count > 1024 || g.sent.at + 3 * awaySecond < now { _ = gone.remove(g.seq) }
    }

    // MARK: Sending

    /// The next packet to send now, and how. Call until it returns nil, then again at `wake`.
    public func poll(_ now: Us) -> (Way, Data)? {
        tick(now)
        if let over {
            guard farewells > 0, let i = activeIndex else { return nil }
            farewells -= 1
            return (paths[i].way, packet([.close(over == .done ? 0 : 1)]))
        }
        if !awake && !viewer { return nil }
        if !pongs.isEmpty {
            let (way, id) = pongs.removeFirst()
            return (way, packet([.pong(id)]))
        }
        return ping(now) ?? data(now)
    }

    private func packet(_ frames: [AwayWire.Frame]) -> Data {
        var w = ByteWriter(capacity: 64)
        frames.forEach { $0.put(&w) }
        return sealNext(w.data)
    }
    private func sealNext(_ plain: Data) -> Data {
        seq += 1
        return AwayWire.seal(sealKey, seq - 1, plain)
    }

    private func isQuiet(_ p: Path, _ now: Us) -> Bool {
        p.proven && p.isDirect && now >= p.heard + (p.id == active ? Self.deadPath : Self.deadStandby)
    }

    private func tick(_ now: Us) {
        if over != nil { return }
        if delivered && ended { return close(.done) }
        if let i = activeIndex, relays || paths[i].isDirect { waySeen = now }
        if now >= min(heard, waySeen) + Self.silence { return close(.silent) }
        // A direct path that went quiet.
        if paths.contains(where: { isQuiet($0, now) }) {
            let old = active
            for i in paths.indices where isQuiet(paths[i], now) {
                (paths[i].proven, paths[i].fullLeft, paths[i].pings) = (false, 0, [])
                if paths[i].id == old { addressesWanted = true }
            }
            choose()
            if active != old {
                // Look everywhere again; what was on its way there isn't coming.
                for i in paths.indices where paths[i].isDirect { (paths[i].since, paths[i].nextPing) = (now, now) }
                if let old { retryPath(old) }
            }
        }
        if now >= lossTimer { findLost(now) }
        if now >= patienceEnds {
            tries += 1
            probe = true
            if let s = sent.first?.sent { self.repeat(s) }
            lastSent = now
        }
    }

    /// When something is sent again although nothing came back at all.
    private var patienceEnds: Us {
        guard sent.count > 0, let i = activeIndex else { return .max }
        let once = paths[i].flow.patience
        return lastSent + min(once << Us(min(tries, 6)), max(awaySecond, once))
    }

    private func ping(_ now: Us) -> (Way, Data)? {
        while let i = paths.firstIndex(where: { now >= $0.nextPing }) {
            let p = paths[i], used = p.id == active
            let full = p.fullLeft > 0 && !p.proven
            var pause: Us
            if !p.isDirect {
                pause = awake ? Self.relayPing : Self.firstPing
            } else if full {
                paths[i].fullLeft -= 1
                pause = Self.fullPing
            } else if p.proven && used {
                pause = Self.activePing
            } else {
                let t = now - p.since
                pause = t < 2 * awaySecond ? 100 * awayMs : t < Self.silence ? 500 * awayMs : 5 * awaySecond
            }
            paths[i].nextPing = now + pause
            if !p.isDirect && awake && !used { continue }  // it needn't be kept warm while there is a direct path
            // Unpredictable, so that only who gets a ping can answer it.
            let id = UInt64.random(in: .min ... .max)
            if p.pings.count == 32 { paths[i].pings.removeFirst() }
            paths[i].pings.append((id, now, full))
            return (p.way, packet(full ? [.ping(id), .pad(AwayWire.room - 10)] : [.ping(id)]))
        }
        return nil
    }

    private func data(_ now: Us) -> (Way, Data)? {
        guard let at = activeIndex else { return nil }
        let way = paths[at].way, streams = relays || way != .relay
        let ack = ackNow || now >= ackBy
        let send = hasSomething(streams) && (probe || paths[at].flow.wait(now) == nil)
        guard ack || send else { return nil }
        var w = ByteWriter(capacity: AwayWire.room)
        if ack || toAck > 0 { putAck(now, &w) }
        if send {
            var s = Sent(path: paths[at].id, at: now)
            if mineDue {
                mineDue = false
                s.addresses = mineVersion
                AwayWire.Frame.addresses(mine).put(&w)
            }
            if streams {
                s.stream = nextPiece(AwayWire.room - w.data.count)
                if let r = s.stream {
                    AwayWire.Frame.stream(offset: r.lowerBound, out.copy(Int(r.lowerBound - outBase), r.count)).put(&w)
                }
                if finishDue, finishAt == outNext, again.ranges.isEmpty, w.data.count + 9 <= AwayWire.room {
                    finishDue = false
                    s.finish = true
                    AwayWire.Frame.finish(outNext).put(&w)
                }
            }
            if s.stream != nil || s.finish || s.addresses != nil {
                paths[at].flow.besideVideo = way != .relay && video.map { now < $0 + awaySecond } ?? false
                s.size = w.data.count + AwayWire.maxPacket - AwayWire.room
                s.number = paths[at].flow.sent(now, s.size)
                sent.add(seq, s)
                lastSent = now
                probe = false
            }
        }
        return w.data.isEmpty ? nil : (way, sealNext(w.data))
    }

    private func hasSomething(_ streams: Bool) -> Bool {
        mineDue || streams && (!again.ranges.isEmpty || outNext < min(outEnd, credit) || finishDue && finishAt == outNext)
    }

    /// The next part of the stream: what was lost first, then new bytes.
    private func nextPiece(_ room: Int) -> Range<UInt64>? {
        guard room > AwayWire.streamHeader else { return nil }
        let most = UInt64(room - AwayWire.streamHeader)
        if let r = again.ranges.first {
            let to = min(r.upperBound, r.lowerBound + most)
            again.remove(r.lowerBound, to)
            return r.lowerBound ..< to
        }
        let from = outNext
        outNext = max(min(outEnd, credit, from + most), from)
        return from < outNext ? from ..< outNext : nil
    }

    private func putAck(_ now: Us, _ w: inout ByteWriter) {
        guard let last = got.ranges.last else { return }
        var ranges: [AwayWire.AckRange] = []
        var above = last.upperBound
        for r in got.ranges.reversed().prefix(AwayWire.maxRanges) {
            guard let skip = UInt32(exactly: above - r.upperBound), let count = UInt32(exactly: r.upperBound - r.lowerBound) else { break }
            ranges.append(.init(skip: skip, count: count))
            above = r.lowerBound
        }
        guard !ranges.isEmpty else { return }
        toldCredit = inBase + Self.buffer
        let delay = UInt32(clamping: now > largestAt ? now - largestAt : 0)
        AwayWire.Frame.ack(largest: last.upperBound - 1, delayUs: delay, credit: toldCredit, ranges).put(&w)
        (toAck, ackNow, ackBy) = (0, false, .max)
    }

    /// When `poll` may have something again, if nothing arrives and nothing is written before.
    public func wake(_ now: Us) -> Us {
        if over != nil { return .max }
        var at = min(heard, waySeen) + Self.silence
        if !awake && !viewer { return at }
        at = min(at, lossTimer, patienceEnds)
        for p in paths {
            at = min(at, p.nextPing)
            if p.proven && p.isDirect { at = min(at, p.heard + (p.id == active ? Self.deadPath : Self.deadStandby)) }
        }
        if let i = activeIndex {
            // A pending ACK can't go anywhere between losing the relay and proving a direct path.
            at = min(at, ackBy)
            if hasSomething(relays || paths[i].isDirect) { at = min(at, paths[i].flow.wait(now) ?? now) }
        }
        return at
    }
}

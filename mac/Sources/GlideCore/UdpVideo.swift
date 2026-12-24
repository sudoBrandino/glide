import CryptoKit
import Foundation

// UDP video transport (docs/PROTOCOL.md §9): the TCP path messages (UdpOffer, UdpAnswer,
// VideoPath), the sealed datagram format, the datagram payloads (VideoFragment, Probe, ProbeAck,
// Feedback) and the replay window. The sender's state machine is UdpVideoSender.swift; the socket
// is UdpSocket.swift. The reference is tools/glide_udp.py with vectors in docs/udp-vectors.json.

public extension CodecCaps {
    /// Caps bit 19: the viewer receives video over the UDP path (PROTOCOL.md §9.1).
    static let udpVideo = CodecCaps(rawValue: 1 << 19)
}

/// Constants of §9.
public enum UdpVideo {
    public static let version: UInt8 = 1
    public static let marker: UInt8 = 0xC1
    public static let headerLen = 13
    public static let tagLen = 16
    public static let fragmentHeaderLen = 20
    /// What version 1 hosts offer: fits the IPv6 minimum MTU (and so Tailscale) with no PMTU discovery.
    public static let defaultMaxDatagram: UInt16 = 1200
    public static let minMaxDatagram: UInt16 = 576, maxMaxDatagram: UInt16 = 1452
    public static let maxMessageLen = 32 * 1024 * 1024
    public static let replayWindow: UInt64 = 4096
    public static let maxNackRanges = 64
    /// A NACK `count` meaning "every fragment" (a message the viewer saw nothing of).
    public static let wholeMessage: UInt16 = 0xFFFF
    /// `Feedback.resync_after` when the viewer needs no resync point.
    public static let noResync: UInt32 = 0xFFFF_FFFF

    public static func fragmentSize(maxDatagram: Int) -> Int { maxDatagram - headerLen - tagLen - fragmentHeaderLen }
}

/// The TCP messages of §9.1 / §9.6 (0xB0–0xB3), carried by both ClientMessage and HostMessage.
public enum UdpPathMessage: Equatable, Sendable {
    /// 0xB0 H→C.
    case offer(version: UInt8, port: UInt16, connId: UInt32, maxDatagram: UInt16, keyH2C: Data, keyC2H: Data)
    /// 0xB1 C→H: status 0 accepts (port = the viewer's UDP port), 1 declines (port 0).
    case answer(status: UInt8, port: UInt16)
    /// 0xB2 H→C: path 0 TCP, 1 UDP.
    case videoPath(path: UInt8, epoch: UInt16, firstSeq: UInt32)
    /// 0xB3 C→H: the viewer stopped expecting UDP video (`epoch` 0 if none).
    case close(epoch: UInt16, reason: UInt8)

    public static let offerType: UInt8 = 0xB0, videoPathType: UInt8 = 0xB2
    public static let accept: UInt8 = 0, decline: UInt8 = 1
    public static let pathTCP: UInt8 = 0, pathUDP: UInt8 = 1
    /// UdpClose reasons: nothing received for 3 s, no resync point for 2 s, a protocol error.
    public static let closeSilent: UInt8 = 1, closeNoResync: UInt8 = 2, closeProtocol: UInt8 = 3

    public static func closeReasonText(_ r: UInt8) -> String {
        switch r {
        case closeSilent: return "the viewer received nothing for 3 s"
        case closeNoResync: return "the viewer waited 2 s for a resync point"
        case closeProtocol: return "the viewer saw a protocol error"
        default: return "reason \(r)"
        }
    }

    public var encoded: Data {
        var w = ByteWriter(capacity: 74)
        switch self {
        case let .offer(v, port, conn, maxDg, k1, k2):
            precondition(k1.count == 32 && k2.count == 32)
            w.u8(0xB0); w.u8(v); w.u16(port); w.u32(conn); w.u16(maxDg); w.bytes(k1); w.bytes(k2)
        case let .answer(st, port): w.u8(0xB1); w.u8(st); w.u16(port)
        case let .videoPath(path, epoch, first): w.u8(0xB2); w.u8(path); w.u16(epoch); w.u32(first)
        case let .close(epoch, reason): w.u8(0xB3); w.u16(epoch); w.u8(reason)
        }
        return w.data
    }

    /// Decodes one whole message: wrong length (trailing bytes included) or a field out of range
    /// is malformed. An offer's acceptability is `offerAcceptable` (that one is answered, not fatal).
    /// `anyCloseReason`: a UdpClose with a reason this side doesn't know still decodes (the host
    /// falls back on any close; a newer viewer's reason must not end the TCP session).
    public static func decode(_ d: Data, anyCloseReason: Bool = false) throws -> UdpPathMessage {
        var r = ByteReader(d)
        let t = try r.u8()
        let m: UdpPathMessage
        switch t {
        case 0xB0:
            m = .offer(version: try r.u8(), port: try r.u16(), connId: try r.u32(), maxDatagram: try r.u16(), keyH2C: try r.bytes(32), keyC2H: try r.bytes(32))
        case 0xB1:
            let st = try r.u8(), port = try r.u16()
            guard st == accept || st == decline, (st == accept) == (port != 0) else { throw WireError.malformed("UdpAnswer status \(st) port \(port)") }
            m = .answer(status: st, port: port)
        case 0xB2:
            let path = try r.u8(), epoch = try r.u16(), first = try r.u32()
            // Epoch 0 only ends a path that never carried an epoch: VideoPath(0, 0, 0) (§9.7).
            guard path == pathTCP || (path == pathUDP && epoch != 0) else { throw WireError.malformed("VideoPath path \(path) epoch \(epoch)") }
            m = .videoPath(path: path, epoch: epoch, firstSeq: first)
        case 0xB3:
            let epoch = try r.u16(), reason = try r.u8()
            guard anyCloseReason || (closeSilent...closeProtocol).contains(reason) else { throw WireError.malformed("UdpClose reason \(reason)") }
            m = .close(epoch: epoch, reason: reason)
        default: throw WireError.unknownMessage(t)
        }
        guard r.remaining == 0 else { throw WireError.malformed(String(format: "%d trailing bytes after message 0x%02x", r.remaining, t)) }
        return m
    }

    /// The viewer's checks on an offer (§9.1): true = it may answer status 0 (else it declines).
    public static func offerAcceptable(_ m: UdpPathMessage) -> Bool {
        guard case let .offer(v, port, conn, maxDg, k1, k2) = m else { return false }
        return v == UdpVideo.version && conn != 0 && port != 0
            && (UdpVideo.minMaxDatagram...UdpVideo.maxMaxDatagram).contains(maxDg)
            && k1.contains { $0 != 0 } && k2.contains { $0 != 0 }
    }
}

// MARK: Datagrams (§9.2)

public enum UdpDatagram {
    /// (conn_id, seq) from the cleartext header, or nil (too short, unknown marker). No crypto.
    public static func header(_ dg: Data) -> (connId: UInt32, seq: UInt64)? {
        guard dg.count >= UdpVideo.headerLen + UdpVideo.tagLen + 1, dg[dg.startIndex] == UdpVideo.marker else { return nil }
        var r = ByteReader(dg)
        _ = try? r.u8()
        guard let conn = try? r.u32(), let seq = try? r.u64() else { return nil }
        return (conn, seq)
    }

    public static func seal(key: SymmetricKey, connId: UInt32, seq: UInt64, payload: Data) -> Data {
        var w = ByteWriter(capacity: UdpVideo.headerLen + payload.count + UdpVideo.tagLen)
        w.u8(UdpVideo.marker); w.u32(connId); w.u64(seq)
        let hdr = w.data
        let box = try! ChaChaPoly.seal(payload, using: key, nonce: Noise.nonce(seq), authenticating: hdr)
        w.bytes(box.ciphertext)
        w.bytes(box.tag)
        return w.data
    }

    /// The payload of an authentic datagram, or nil (malformed, or the tag doesn't verify). The
    /// caller checks conn_id and the replay window around this.
    public static func open(key: SymmetricKey, _ dg: Data) -> (connId: UInt32, seq: UInt64, payload: Data)? {
        guard let (conn, seq) = header(dg) else { return nil }
        let s = dg.startIndex
        let hdr = dg[s ..< s + UdpVideo.headerLen]
        let ct = dg[s + UdpVideo.headerLen ..< dg.endIndex - UdpVideo.tagLen]
        let tag = dg[dg.endIndex - UdpVideo.tagLen ..< dg.endIndex]
        guard let box = try? ChaChaPoly.SealedBox(nonce: Noise.nonce(seq), ciphertext: ct, tag: tag),
              let pt = try? ChaChaPoly.open(box, using: key, authenticating: hdr) else { return nil }
        return (conn, seq, pt)
    }
}

/// The receiver's replay window (§9.2): the `UdpVideo.replayWindow` numbers up to the highest
/// authenticated seq; each is accepted once. `update` only after the tag verified.
public struct UdpReplayWindow: Sendable {
    public private(set) var highest: UInt64?
    private var bits = [UInt64](repeating: 0, count: Int(UdpVideo.replayWindow / 64))

    public init() {}

    private func bit(_ seq: UInt64) -> (Int, UInt64) {
        let i = Int(seq % UdpVideo.replayWindow)
        return (i / 64, 1 << UInt64(i % 64))
    }

    public func check(_ seq: UInt64) -> Bool {
        guard let h = highest, seq <= h else { return true }
        if h - seq >= UdpVideo.replayWindow { return false }
        let (w, m) = bit(seq)
        return bits[w] & m == 0
    }

    public mutating func update(_ seq: UInt64) {
        if let h = highest, seq <= h {
            let (w, m) = bit(seq)
            bits[w] |= m
            return
        }
        if let h = highest, seq - h < UdpVideo.replayWindow {
            var s = h &+ 1
            while s < seq { let (w, m) = bit(s); bits[w] &= ~m; s += 1 }
        } else {
            for i in bits.indices { bits[i] = 0 }
        }
        highest = seq
        let (w, m) = bit(seq)
        bits[w] |= m
    }
}

// MARK: Payloads (§9.2–9.4)

public struct UdpFragment: Equatable, Sendable {
    /// Flags (§9.3): bit0 is reserved (0); bit1 resync point (a base keyframe); bit2 retransmission;
    /// bit3 independent (a sharp-layer frame: nothing later depends on it).
    public static let resync: UInt8 = 2, retransmit: UInt8 = 4, independent: UInt8 = 8
    /// The bits a message's fragments must agree on.
    public static let consistentMask: UInt8 = 0b1010
    public var flags: UInt8
    public var epoch: UInt16
    public var msgSeq: UInt32
    public var msgLen: UInt32
    public var fragIndex: UInt16
    public var fragCount: UInt16
    public var sentUs: UInt32
    public var data: Data

    public init(flags: UInt8, epoch: UInt16, msgSeq: UInt32, msgLen: UInt32, fragIndex: UInt16, fragCount: UInt16, sentUs: UInt32, data: Data) {
        self.flags = flags; self.epoch = epoch; self.msgSeq = msgSeq; self.msgLen = msgLen
        self.fragIndex = fragIndex; self.fragCount = fragCount; self.sentUs = sentUs; self.data = data
    }

    /// Fragment count for a message of `len` bytes (≥ 1).
    public static func count(len: Int, fragSize: Int) -> Int { (len + fragSize - 1) / fragSize }

    /// Encodes fragment `index` of `message` straight from its bytes.
    public static func encode(message: Data, fragSize: Int, index: Int, flags: UInt8, epoch: UInt16, msgSeq: UInt32, sentUs: UInt32) -> Data {
        let n = count(len: message.count, fragSize: fragSize)
        let lo = message.startIndex + index * fragSize, hi = min(lo + fragSize, message.endIndex)
        var w = ByteWriter(capacity: UdpVideo.fragmentHeaderLen + hi - lo)
        w.u8(0x01); w.u8(flags); w.u16(epoch); w.u32(msgSeq); w.u32(UInt32(message.count))
        w.u16(UInt16(index)); w.u16(UInt16(n)); w.u32(sentUs)
        w.bytes(message[lo ..< hi])
        return w.data
    }

    /// Every fragment of `message`, in order.
    public static func fragment(_ message: Data, fragSize: Int, flags: UInt8, epoch: UInt16, msgSeq: UInt32, sentUs: UInt32) -> [Data] {
        (0 ..< count(len: message.count, fragSize: fragSize)).map {
            encode(message: message, fragSize: fragSize, index: $0, flags: flags, epoch: epoch, msgSeq: msgSeq, sentUs: sentUs)
        }
    }

    /// Decodes and checks one fragment against `fragSize` (§9.3: the count must match the length,
    /// the index the count, the byte count the index; bit0 and bits 4–7 must be 0).
    static func decode(_ r: inout ByteReader, fragSize: Int) throws -> UdpFragment {
        let flags = try r.u8(), epoch = try r.u16(), seq = try r.u32(), len = try r.u32()
        let idx = try r.u16(), cnt = try r.u16(), sent = try r.u32()
        let data = r.rest()
        guard (1...UInt32(UdpVideo.maxMessageLen)).contains(len), flags & ~0b1110 == 0 else { throw WireError.malformed("fragment length/flags") }
        guard Int(cnt) == count(len: Int(len), fragSize: fragSize), idx < cnt else { throw WireError.malformed("fragment count/index") }
        let want = Int(idx) + 1 < Int(cnt) ? fragSize : Int(len) - fragSize * (Int(cnt) - 1)
        guard data.count == want else { throw WireError.malformed("fragment size") }
        return UdpFragment(flags: flags, epoch: epoch, msgSeq: seq, msgLen: len, fragIndex: idx, fragCount: cnt, sentUs: sent, data: data)
    }
}

/// One NACK range of a Feedback: `count` fragments from `first` (`UdpVideo.wholeMessage` = all).
public struct UdpNack: Equatable, Sendable {
    public var msgSeq: UInt32, first: UInt16, count: UInt16
    public init(msgSeq: UInt32, first: UInt16, count: UInt16) { self.msgSeq = msgSeq; self.first = first; self.count = count }
}

public struct UdpFeedback: Equatable, Sendable {
    public var epoch: UInt16
    public var nextSeq: UInt32
    public var highestRx: UInt64
    public var rxPackets: UInt32
    public var rxBytes: UInt32
    public var queueDelayUs: UInt32
    /// msg_seq of the last abandoned message the viewer needs a resync point after (`UdpVideo.noResync`: none).
    public var resyncAfter: UInt32
    public var nacks: [UdpNack]

    public static let headerLen = 32

    public init(epoch: UInt16, nextSeq: UInt32, highestRx: UInt64, rxPackets: UInt32, rxBytes: UInt32, queueDelayUs: UInt32,
                resyncAfter: UInt32 = UdpVideo.noResync, nacks: [UdpNack] = []) {
        self.epoch = epoch; self.nextSeq = nextSeq; self.highestRx = highestRx; self.rxPackets = rxPackets
        self.rxBytes = rxBytes; self.queueDelayUs = queueDelayUs; self.resyncAfter = resyncAfter; self.nacks = nacks
    }
}

/// A decrypted datagram payload (§9.2).
public enum UdpPayload: Equatable, Sendable {
    case fragment(UdpFragment)
    case probe(id: UInt64, sentUs: UInt64)
    case probeAck(id: UInt64, sentUs: UInt64)
    case feedback(UdpFeedback)

    public var encoded: Data {
        switch self {
        case let .fragment(f):
            var w = ByteWriter(capacity: UdpVideo.fragmentHeaderLen + f.data.count)
            w.u8(0x01); w.u8(f.flags); w.u16(f.epoch); w.u32(f.msgSeq); w.u32(f.msgLen)
            w.u16(f.fragIndex); w.u16(f.fragCount); w.u32(f.sentUs); w.bytes(f.data)
            return w.data
        case let .probe(id, t), let .probeAck(id, t):
            var w = ByteWriter(capacity: 17)
            if case .probe = self { w.u8(0x02) } else { w.u8(0x03) }
            w.u64(id); w.u64(t)
            return w.data
        case let .feedback(f):
            precondition(f.nacks.count <= UdpVideo.maxNackRanges)
            var w = ByteWriter(capacity: UdpFeedback.headerLen + 8 * f.nacks.count)
            w.u8(0x04); w.u16(f.epoch); w.u32(f.nextSeq); w.u64(f.highestRx); w.u32(f.rxPackets); w.u32(f.rxBytes)
            w.u32(f.queueDelayUs); w.u32(f.resyncAfter); w.u8(UInt8(f.nacks.count))
            for n in f.nacks { w.u32(n.msgSeq); w.u16(n.first); w.u16(n.count) }
            return w.data
        }
    }

    /// Decodes a payload. `fromHost`: the datagram came from the host (a fragment is valid only
    /// then, a Feedback only otherwise). Unknown types, the wrong direction and trailing bytes throw.
    public static func decode(_ d: Data, fragSize: Int, fromHost: Bool) throws -> UdpPayload {
        var r = ByteReader(d)
        let t = try r.u8()
        let p: UdpPayload
        switch t {
        case 0x01 where fromHost:
            return .fragment(try UdpFragment.decode(&r, fragSize: fragSize))
        case 0x02: p = .probe(id: try r.u64(), sentUs: try r.u64())
        case 0x03: p = .probeAck(id: try r.u64(), sentUs: try r.u64())
        case 0x04 where !fromHost:
            let epoch = try r.u16(), next = try r.u32(), hi = try r.u64(), rxp = try r.u32(), rxb = try r.u32(), qd = try r.u32()
            let resync = try r.u32()
            let n = Int(try r.u8())
            guard n <= UdpVideo.maxNackRanges, r.remaining == 8 * n else { throw WireError.malformed("feedback ranges") }
            var nacks: [UdpNack] = []
            nacks.reserveCapacity(n)
            for _ in 0..<n {
                let s = try r.u32(), first = try r.u16(), count = try r.u16()
                guard count >= 1 else { throw WireError.malformed("empty NACK range") }
                nacks.append(UdpNack(msgSeq: s, first: first, count: count))
            }
            p = .feedback(UdpFeedback(epoch: epoch, nextSeq: next, highestRx: hi, rxPackets: rxp, rxBytes: rxb, queueDelayUs: qd, resyncAfter: resync, nacks: nacks))
        default: throw WireError.malformed(String(format: "UDP payload type 0x%02x from the %@", t, fromHost ? "host" : "viewer"))
        }
        guard r.remaining == 0 else { throw WireError.malformed("trailing bytes after UDP payload") }
        return p
    }
}

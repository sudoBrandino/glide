import CryptoKit
import Foundation

/// What goes over the wire: the meeting point's messages (docs/AWAY_PROTOCOL.md §3), and the tunnel's
/// packets and frames (§4). Nothing here trusts a length.
public enum AwayWire {
    public static let version: UInt8 = 1
    public static let marker: UInt8 = 0xc5
    /// A tunnel packet, all in all.
    public static let maxPacket = 1200
    public static let header = 9
    public static let tag = 16
    /// Room for frames in one packet.
    public static let room = maxPacket - header - tag
    public static let maxBoxes = 64
    /// A whole `Data` message.
    public static let maxData = 16 * 1024
    public static let maxStun = 4
    public static let maxRanges = 32
    public static let maxAddresses = 8
    /// `Stream`'s type, offset and length.
    public static let streamHeader = 11

    // MARK: Meeting messages

    public struct Welcome: Equatable, Sendable {
        public var relays: Bool
        /// 0 = none named.
        public var relayKbps: UInt32
        public var stun: [String]
        public init(relays: Bool, relayKbps: UInt32, stun: [String]) { (self.relays, self.relayKbps, self.stun) = (relays, relayKbps, stun) }
    }

    /// Why the server ended a call.
    public enum End: Equatable, Sendable { case nobody, tooMany, left, limit }

    public enum FromServer: Equatable {
        case welcome(Welcome)
        case ring(call: UInt32, box: Data, sealed: Data)
        case answer(call: UInt32, sealed: Data)
        case data(call: UInt32, packets: [Data])
        case end(call: UInt32, why: End)
        /// A type that this version doesn't know.
        case other
    }

    /// nil = malformed.
    public static func fromServer(_ d: Data) -> FromServer? { try? parse(d) }

    private struct Malformed: Error {}
    private static func check(_ ok: Bool) throws { if !ok { throw Malformed() } }

    private static func parse(_ d: Data) throws -> FromServer {
        var r = ByteReader(d)
        func sealed() throws -> Data {
            try check((1...AwayPair.maxSealed).contains(r.remaining))
            return r.rest()
        }
        switch try r.u8() {
        case 0x10:
            try check(r.u8() == version)
            let flags = try r.u8(), kbps = try r.u32(), n = try r.u8()
            try check(n <= maxStun)
            let stun = try (0..<n).map { _ -> String in
                guard let s = String(data: try r.bytes(Int(try r.u16())), encoding: .utf8) else { throw Malformed() }
                return s
            }
            return .welcome(Welcome(relays: flags & 1 != 0, relayKbps: kbps, stun: stun))
        case 0x02: return .ring(call: try r.u32(), box: try r.bytes(32), sealed: try sealed())
        case 0x03: return .answer(call: try r.u32(), sealed: try sealed())
        case 0x04:
            try check(d.count <= maxData)
            let call = try r.u32()
            var packets: [Data] = []
            repeat {
                let n = Int(try r.u16())
                try check((1...maxPacket).contains(n))
                packets.append(try r.bytes(n))
            } while r.remaining > 0
            return .data(call: call, packets: packets)
        case 0x05:
            let call = try r.u32(), why = try r.u8()
            try check(r.remaining == 0)
            return .end(call: call, why: why == 1 ? .nobody : why == 2 ? .tooMany : why == 4 ? .limit : .left)
        default: return .other
        }
    }

    public static func wait(_ boxes: [Data]) -> Data { boxes.reduce(Data([0x01, UInt8(boxes.count)]), +) }
    public static func ring(_ call: UInt32, box: Data, sealed: Data) -> Data { start(0x02, call) + box + sealed }
    public static func answer(_ call: UInt32, sealed: Data) -> Data { start(0x03, call) + sealed }
    public static func end(_ call: UInt32, reason: UInt8) -> Data { start(0x05, call) + Data([reason]) }

    public static func start(_ type: UInt8, _ call: UInt32) -> Data {
        var w = ByteWriter()
        w.u8(type); w.u32(call)
        return w.data
    }

    /// Appends `packet` to the `Data` message in `msg`, or starts one. False when it has no room.
    public static func addData(_ msg: inout Data, _ call: UInt32, _ packet: Data) -> Bool {
        if msg.isEmpty { msg = start(0x04, call) } else if msg.count + 2 + packet.count > maxData { return false }
        msg.append(contentsOf: [UInt8(packet.count & 0xff), UInt8(packet.count >> 8)])
        msg.append(packet)
        return true
    }

    // MARK: Frames

    /// The packets that arrived, newest first: how many are missing before this group, and how many are in it.
    public struct AckRange: Equatable {
        var skip: UInt32, count: UInt32
        public init(skip: UInt32, count: UInt32) { (self.skip, self.count) = (skip, count) }
    }

    public enum Frame: Equatable {
        /// This many zero bytes after the type.
        case pad(Int)
        case ping(UInt64), pong(UInt64)
        case stream(offset: UInt64, Data)
        case finish(UInt64)
        case ack(largest: UInt64, delayUs: UInt32, credit: UInt64, [AckRange])
        case addresses([AwayAddress])
        case close(UInt8)

        public func put(_ w: inout ByteWriter) {
            switch self {
            case let .pad(n): w.bytes(Data(count: n + 1))
            case let .ping(id): w.u8(1); w.u64(id)
            case let .pong(id): w.u8(2); w.u64(id)
            case let .stream(offset, d): w.u8(3); w.u64(offset); w.u16(UInt16(d.count)); w.bytes(d)
            case let .finish(n): w.u8(4); w.u64(n)
            case let .ack(largest, delay, credit, ranges):
                w.u8(5); w.u64(largest); w.u32(delay); w.u64(credit); w.u8(UInt8(ranges.count))
                for r in ranges { w.u32(r.skip); w.u32(r.count) }
            case let .addresses(list):
                w.u8(6); w.u8(UInt8(list.count))
                for a in list { w.u8(a.isIPv6 ? 6 : 4); w.bytes(a.ip); w.u16(a.port) }
            case let .close(reason): w.u8(7); w.u8(reason)
            }
        }
    }

    /// The frames of a packet, up to its padding or the first one that is unknown or malformed.
    public static func frames(_ plain: Data) -> [Frame] {
        var r = ByteReader(plain), out: [Frame] = []
        while r.remaining > 0, let f = try? frame(&r) { out.append(f) }
        return out
    }

    private static func frame(_ r: inout ByteReader) throws -> Frame {
        let end: UInt64 = 1 << 63
        switch try r.u8() {
        case 0: return .pad(r.rest().count)
        case 1: return .ping(try r.u64())
        case 2: return .pong(try r.u64())
        case 3:
            let offset = try r.u64(), n = Int(try r.u16())
            let d = try r.bytes(n)
            try check(n > 0 && offset < end - UInt64(n))
            return .stream(offset: offset, d)
        case 4:
            let n = try r.u64()
            try check(n < end)
            return .finish(n)
        case 5:
            let largest = try r.u64(), delay = try r.u32(), credit = try r.u64(), n = Int(try r.u8())
            try check((1...maxRanges).contains(n))
            var ranges: [AckRange] = []
            // How many numbers there are from the last group down to 0; `largest` may be the highest number there is.
            var below = largest, all = true
            for i in 0..<n {
                let a = AckRange(skip: try r.u32(), count: try r.u32())
                try check(a.count > 0 && (i == 0) == (a.skip == 0))
                // `below` + 1 numbers are left while `all`, else `below`.
                let take = UInt64(a.skip) + UInt64(a.count)
                if all {
                    try check(take - 1 <= below)
                    (below, all) = (below - (take - 1), false)
                } else {
                    try check(take <= below)
                    below -= take
                }
                ranges.append(a)
            }
            return .ack(largest: largest, delayUs: delay, credit: credit, ranges)
        case 6:
            let n = Int(try r.u8())
            try check((1...maxAddresses).contains(n))
            return .addresses(try (0..<n).map { _ in
                let kind = try r.u8()
                try check(kind == 4 || kind == 6)
                return AwayAddress(ip: [UInt8](try r.bytes(kind == 4 ? 4 : 16)), port: try r.u16())
            })
        case 7: return .close(try r.u8())
        default: throw Malformed()
        }
    }

    // MARK: Packets

    public static func seal(_ key: SymmetricKey, _ seq: UInt64, _ plain: Data) -> Data {
        var w = ByteWriter(capacity: header + plain.count + tag)
        w.u8(marker); w.u64(seq)
        let box = try! ChaChaPoly.seal(plain, using: key, nonce: Noise.nonce(seq), authenticating: w.data)
        w.bytes(box.ciphertext); w.bytes(box.tag)
        return w.data
    }

    /// The number a packet claims, before anything about it is checked.
    public static func claimed(_ packet: Data) -> UInt64? {
        guard (header + tag + 1 ... maxPacket).contains(packet.count), packet.first == marker else { return nil }
        var r = ByteReader(packet.dropFirst())
        return try? r.u64()
    }

    /// The frames of a packet with a good tag.
    public static func open(_ key: SymmetricKey, _ packet: Data) -> Data? {
        guard let seq = claimed(packet) else { return nil }
        let body = packet.dropFirst(header)
        guard let box = try? ChaChaPoly.SealedBox(nonce: Noise.nonce(seq), ciphertext: body.dropLast(tag), tag: body.suffix(tag)) else { return nil }
        return try? ChaChaPoly.open(box, using: key, authenticating: packet.prefix(header))
    }
}

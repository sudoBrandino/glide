import Foundation

/// Asking a STUN server for this computer's address on the internet (RFC 8489, Binding), on the
/// tunnel's own sockets.
public enum AwayStun {
    static let cookie: [UInt8] = [0x21, 0x12, 0xa4, 0x42]
    static let idSize = 12

    /// A STUN message, as opposed to the other datagrams on the same socket.
    public static func isMessage(_ d: Data) -> Bool {
        let b = [UInt8](d.prefix(20))
        return b.count == 20 && b[0] < 0x40 && Array(b[4..<8]) == cookie
    }

    /// 48 bytes: `glide-meet` never answers with more than it was asked with.
    public static func question(_ id: Data) -> Data {
        Data([0x00, 0x01, 0, 28]) + Data(cookie) + id + Data([0x80, 0x22, 0, 24]) + Data("Glide                   ".utf8)  // SOFTWARE
    }

    /// One usable mapping per socket. A reply only completes the family it was sent from.
    static func answer(_ packet: Data, from: AwayAddress, pending: inout [AwayAddress: Data]) -> AwayAddress? {
        guard let id = pending[from], let a = address(packet, id: id), a.maySend, a.isIPv6 == from.isIPv6 else { return nil }
        pending = pending.filter { $0.key.isIPv6 != from.isIPv6 }
        return a
    }

    /// The address in the answer to the question with this `id`.
    public static func address(_ answer: Data, id: Data) -> AwayAddress? {
        let b = [UInt8](answer)
        guard isMessage(answer), b[0] == 1, b[1] == 1, Data(b[8..<20]) == id else { return nil }
        let end = 20 + (Int(b[2]) << 8 | Int(b[3]))
        guard end <= b.count else { return nil }
        var at = 20
        var plain: AwayAddress?
        while at + 4 <= end {
            let kind = Int(b[at]) << 8 | Int(b[at + 1]), len = Int(b[at + 2]) << 8 | Int(b[at + 3])
            guard at + 4 + len <= end else { return nil }
            let body = Array(b[at + 4 ..< at + 4 + len])
            if kind == 0x0020 { return mapped(body, mask: Array(b[4..<20])) }
            if kind == 0x0001 { plain = mapped(body, mask: [UInt8](repeating: 0, count: 16)) }
            at += 4 + (len + 3) / 4 * 4
        }
        return plain
    }

    private static func mapped(_ b: [UInt8], mask: [UInt8]) -> AwayAddress? {
        guard (b.count == 8 && b[1] == 1) || (b.count == 20 && b[1] == 2) else { return nil }
        let port = UInt16(b[2] ^ mask[0]) << 8 | UInt16(b[3] ^ mask[1])
        return AwayAddress(ip: zip(b[4...], mask).map { $0 ^ $1 }, port: port)
    }
}

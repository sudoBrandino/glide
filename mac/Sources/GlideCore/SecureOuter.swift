import Foundation

/// The messages of the normal session that carry the inner connection to a Windows PC's broker (docs/PROTOCOL.md §10.1).
/// The ordinary Glide on the PC writes them, which isn't trusted here: what it does wrong ends a connection, and opens
/// nothing.
public enum SecureOuter: Equatable, Sendable {
    /// Host → viewer. A hint, never a permission.
    case caps(version: UInt8, flags: UInt8)
    /// Viewer → host.
    case open(UInt32)
    case data(UInt32, Data)
    case close(UInt32, UInt8)

    /// Most bytes of the inner connection in one `data`.
    public static let maxData = 65536

    /// Whether a message of the normal session belongs here (0xC4 to 0xCF are reserved).
    public static func isOuter(_ m: Data) -> Bool { m.first.map { (0xC0 ... 0xC3).contains($0) } ?? false }

    public var encoded: Data {
        var w = ByteWriter()
        switch self {
        case let .caps(version, flags): w.u8(0xC0); w.u8(version); w.u8(flags)
        case let .open(conn): w.u8(0xC1); w.u32(conn)
        case let .data(conn, bytes): w.u8(0xC2); w.u32(conn); w.bytes(bytes)
        case let .close(conn, reason): w.u8(0xC3); w.u32(conn); w.u8(reason)
        }
        return w.data
    }

    public static func decode(_ d: Data) throws -> SecureOuter {
        var r = ByteReader(d)
        switch try r.u8() {
        // Other versions may have more flags or fields: only the version counts then.
        case 0xC0: return .caps(version: try r.u8(), flags: try r.u8())
        case 0xC1 where d.count == 5: return .open(try r.u32())
        case 0xC2 where (6 ... 5 + maxData).contains(d.count): return .data(try r.u32(), Data(d.dropFirst(5)))
        case 0xC3 where d.count == 6: return .close(try r.u32(), try r.u8())
        case 0xC1, 0xC2, 0xC3: throw WireError.malformed("size")
        case let t: throw WireError.unknownMessage(t)
        }
    }
}

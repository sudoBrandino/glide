import Foundation

/// An IP address and a port, without an IPv6 zone or flow label.
public struct AwayAddress: Hashable, Sendable, CustomStringConvertible {
    /// 4 or 16 bytes.
    public let ip: [UInt8]
    public let port: UInt16

    public init(ip: [UInt8], port: UInt16) {
        precondition(ip.count == 4 || ip.count == 16)
        self.ip = ip
        self.port = port
    }

    /// A numeric address: IPv4 as four plain decimal numbers, IPv6 without a zone.
    public init?(ip text: String, port: UInt16) {
        // macOS's `inet_pton` also takes zones (`fe80::1%en0`) and leading zeros (`01.2.3.4`), Linux's and Rust's don't.
        let dotted = text[(text.lastIndex(of: ":").map(text.index(after:)) ?? text.startIndex)...]
        let plain = !dotted.contains(".") || dotted.split(separator: ".", omittingEmptySubsequences: false).allSatisfy { $0 == "0" || !$0.hasPrefix("0") }
        guard plain, !text.contains("%") else { return nil }
        var v4 = in_addr(), v6 = in6_addr()
        if inet_pton(AF_INET, text, &v4) == 1 {
            self.init(ip: withUnsafeBytes(of: v4) { Array($0) }, port: port)
        } else if inet_pton(AF_INET6, text, &v6) == 1 {
            self.init(ip: withUnsafeBytes(of: v6) { Array($0) }, port: port)
        } else {
            return nil
        }
    }

    public var isIPv6: Bool { ip.count == 16 }

    /// The IPv4 address inside `::ffff:a.b.c.d`.
    private var mapped: [UInt8]? { isIPv6 && ip[..<10].allSatisfy { $0 == 0 } && ip[10] == 255 && ip[11] == 255 ? Array(ip[12...]) : nil }

    public var isLoopback: Bool { isIPv6 ? ip[..<15].allSatisfy { $0 == 0 } && ip[15] == 1 : ip[0] == 127 }

    /// An address that only computers nearby can use.
    public var isPrivate: Bool {
        if let mapped { return AwayAddress(ip: mapped, port: port).isPrivate }
        if isLoopback { return true }
        if isIPv6 { return ip[0] & 0xfe == 0xfc || (ip[0] == 0xfe && ip[1] & 0xc0 == 0x80) }
        switch (ip[0], ip[1]) {
        case (10, _), (192, 168), (169, 254): return true
        case (172, let b): return (16...31).contains(b)
        case (100, let b): return b & 0xc0 == 64
        default: return false
        }
    }

    /// Whether a tunnel may send to this address when the other computer, or a packet, named it
    /// (docs/AWAY_PROTOCOL.md §4.3).
    public var maySend: Bool {
        guard port >= 1024 else { return false }
        if !isIPv6 {
            let documentation = [[192, 0, 2], [198, 51, 100], [203, 0, 113]].contains(Array(ip[..<3]))
            return !(ip[0] == 0 || ip[0] >= 224 || isLoopback || (ip[0] == 169 && ip[1] == 254) || documentation)
        }
        func starts(_ with: [UInt8]) -> Bool { ip.starts(with: with) }
        let here = ip[0] == 0xfe && ip[1] & 0x80 == 0x80  // fe80::/10 and fec0::/10
        let documentation = starts([0x20, 0x01, 0x0d, 0xb8])
        let translated = starts([0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0]) || starts([0, 0x64, 0xff, 0x9b, 0, 1])
        let tunneled = starts([0x20, 0x02]) || starts([0x20, 0x01, 0, 0])
        // ::/96 has the unspecified address and loopback, too.
        let v4Inside = mapped != nil || starts([UInt8](repeating: 0, count: 12)) || translated || tunneled
        return !(ip[0] == 0xff || here || documentation || v4Inside)
    }

    /// Whether to ask a STUN server here that a meeting point named: never this computer or one nearby. Such
    /// a server couldn't say how this computer looks from outside anyway.
    public var mayAsk: Bool { maySend && !isPrivate }

    public var ipText: String {
        var out = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
        _ = ip.withUnsafeBytes { inet_ntop(isIPv6 ? AF_INET6 : AF_INET, $0.baseAddress!, &out, socklen_t(out.count)) }
        return String(cString: out)
    }
    public var description: String { isIPv6 ? "[\(ipText)]:\(port)" : "\(ipText):\(port)" }
}

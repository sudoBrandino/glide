import Foundation

/// The link to a meeting point, `https://HOST[:PORT]/#KEY` (docs/AWAY_PROTOCOL.md §1). The same rules as
/// `windows/src/away/link.rs`; both read docs/away-vectors.json. Its key lets anyone use the server, so
/// `debugDescription` leaves it out: log `name`, never `text`.
public struct AwayLink: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    public let tls: Bool
    /// Lower case, IPv6 in brackets.
    public let host: String
    public let port: UInt16
    public let key: String

    static let keyLength = 26
    private static let alphabet = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".utf8)

    public init?(_ text: String) {
        var rest = Substring(text.trimmingCharacters(in: .whitespacesAndNewlines))
        guard rest.utf8.allSatisfy({ (32..<127).contains($0) }), let hash = rest.firstIndex(of: "#") else { return nil }
        guard let key = Self.parseKey(rest[rest.index(after: hash)...]) else { return nil }
        rest = rest[..<hash]
        var tls = true
        if let r = rest.range(of: "://") {
            switch rest[..<r.lowerBound].lowercased() {
            case "https": break
            case "http": tls = false
            default: return nil
            }
            rest = rest[r.upperBound...]
        }
        if rest.hasSuffix("/") { rest = rest.dropLast() }
        // The colon before the port is the last one, unless that is inside an IPv6 address.
        var port: UInt16 = tls ? 443 : 80
        if let colon = rest.lastIndex(of: ":"), !rest[colon...].contains("]") {
            let digits = rest[rest.index(after: colon)...]
            guard (1...5).contains(digits.utf8.count), digits.utf8.allSatisfy(Self.isDigit), let p = UInt16(digits), p != 0 else { return nil }
            port = p
            rest = rest[..<colon]
        }
        let host = rest.lowercased()
        guard let loopback = Self.checkHost(host), tls || loopback else { return nil }
        (self.tls, self.host, self.port, self.key) = (tls, host, port, key)
    }

    /// A link that another computer sent (PROTOCOL.md §3.9): never one to this computer without TLS, which would
    /// have this one ask its own programs.
    public init?(fromOther text: String) {
        self.init(text)
        if !tls { return nil }
    }

    /// `HOST:PORT`, what the box numbers are made for.
    public var origin: String { "\(host):\(port)" }
    /// The server's name for people: without the usual port and without the key.
    public var name: String { port == (tls ? 443 : 80) ? host : origin }
    /// The whole link, with its key.
    public var text: String { "\(tls ? "https" : "http")://\(name)/#\(key)" }
    public var description: String { name }
    public var debugDescription: String { "AwayLink(\(origin))" }

    private static func isDigit(_ b: UInt8) -> Bool { (48...57).contains(b) }

    /// nil = not a host; else whether it is a loopback address.
    private static func checkHost(_ host: String) -> Bool? {
        if host.hasPrefix("[") {
            guard host.hasSuffix("]"), let a = AwayAddress(ip: String(host.dropFirst().dropLast()), port: 0), a.isIPv6 else { return nil }
            return a.isLoopback
        }
        let labels = host.split(separator: ".", omittingEmptySubsequences: false)
        guard let last = labels.last else { return nil }
        if last.utf8.allSatisfy(isDigit) {
            guard let a = AwayAddress(ip: host, port: 0), !a.isIPv6 else { return nil }
            return a.isLoopback
        }
        let good = labels.allSatisfy { l in
            (1...63).contains(l.utf8.count) && !l.hasPrefix("-") && !l.hasSuffix("-")
                && l.utf8.allSatisfy { isDigit($0) || (97...122).contains($0) || $0 == 45 }
        }
        return host.utf8.count <= 253 && good ? false : nil
    }

    private static func parseKey(_ text: Substring) -> String? {
        let key = text.filter { $0 != " " && $0 != "-" }.uppercased()
        // 26 characters are 130 bits, 2 more than the key has.
        guard key.utf8.count == keyLength, key.utf8.allSatisfy(alphabet.contains),
              let last = key.utf8.last.flatMap({ alphabet.firstIndex(of: $0) }), last % 4 == 0 else { return nil }
        return key
    }
}

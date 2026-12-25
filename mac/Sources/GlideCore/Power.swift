import Foundation

// Power commands, waking a computer and the privacy screen (docs/PROTOCOL.md §12): the messages, and what
// the host and the viewer decide without asking the system. The same as windows/src/power.rs.

public enum PowerAction: UInt8, CaseIterable, Sendable {
    case lock, sleep, signOut, restart, shutDown

    public var bit: UInt8 { 1 << rawValue }

    /// As in a menu.
    public var title: String {
        switch self {
        case .lock: return "Lock"
        case .sleep: return "Sleep"
        case .signOut: return "Sign Out"
        case .restart: return "Restart"
        case .shutDown: return "Shut Down"
        }
    }

    /// Inside a sentence.
    public var words: String { title.lowercased() }

    /// In an organization's audit log (docs/ENTERPRISE.md §9).
    public var auditName: String { words.replacingOccurrences(of: " ", with: "_") }

    /// The connection ends with it.
    public var endsSession: Bool { self != .lock }
}

/// `PowerResult.status`.
public enum PowerStatus {
    public static let ok: UInt8 = 0, notAllowed: UInt8 = 1, notPossible: UInt8 = 2, failed: UInt8 = 3, needsPermission: UInt8 = 4
}

/// `PrivacyState.reason`.
public enum PrivacyReason {
    public static let asked: UInt8 = 0
    /// Somebody at the computer took it back, and it is locked now.
    public static let endedLocally: UInt8 = 1
    public static let failed: UInt8 = 2, notAllowed: UInt8 = 3
    /// It ended, and the computer could not be locked.
    public static let notLocked: UInt8 = 4
    public static let locked: UInt8 = 5
    /// Nothing would lock the computer if Glide crashed there.
    public static let noGuard: UInt8 = 6
    /// Locking the computer wouldn't make it ask for a password.
    public static let noPassword: UInt8 = 7
    /// Somebody at the computer took it back a short while ago.
    public static let takenBack: UInt8 = 8

    /// Why it ended, for an organization's audit log (docs/ENTERPRISE.md §9).
    public static func auditName(_ reason: UInt8) -> String {
        switch reason {
        case asked: return "viewer"
        case endedLocally: return "taken_back"
        case notAllowed: return "not_allowed"
        case notLocked: return "not_locked"
        case locked: return "locked"
        default: return "failed"
        }
    }
}

/// `PowerCaps.privacy`.
public struct PrivacyFeatures: OptionSet, Equatable, Sendable {
    public let rawValue: UInt8
    public init(rawValue: UInt8) { self.rawValue = rawValue }
    public static let available = Self(rawValue: 1)
    public static let ignoresLocal = Self(rawValue: 2)
    /// Some parts of the system still show, above the black.
    public static let partsShow = Self(rawValue: 4)
    /// Any use of its keyboard or mouse ends it.
    public static let endsOnUse = Self(rawValue: 8)
    /// It locks itself when somebody there takes it back.
    public static let locks = Self(rawValue: 16)
    public static let passwordUnknown = Self(rawValue: 32)
}

public struct IPv4: Equatable, Hashable, Sendable, CustomStringConvertible {
    public var value: UInt32
    public init(_ value: UInt32) { self.value = value }
    public init?(_ s: String) {
        let parts = s.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4 else { return nil }
        var v: UInt32 = 0
        for p in parts {
            guard (1...3).contains(p.count), p.utf8.allSatisfy({ (48...57).contains($0) }), let b = UInt8(p) else { return nil }
            v = v << 8 | UInt32(b)
        }
        value = v
    }

    public static let broadcast = IPv4(.max)
    public var bytes: [UInt8] { [24, 16, 8, 0].map { UInt8(truncatingIfNeeded: value >> $0) } }
    public var description: String { bytes.map(String.init).joined(separator: ".") }
    /// An address that another computer in the network can use.
    var isOrdinary: Bool { value != 0 && value >> 24 != 127 && value >> 16 != 0xA9FE }
}

/// A network card the computer may be woken through.
public struct PowerCard: Equatable, Sendable, Codable {
    public static let wired: UInt8 = 1, wifi: UInt8 = 2
    public static let wakeOn: UInt8 = 1, wakeOff: UInt8 = 2

    public var mac: [UInt8]
    public var kind: UInt8
    public var wake: UInt8
    public var ip: IPv4

    public init(mac: [UInt8], kind: UInt8 = 0, wake: UInt8 = 0, ip: IPv4) {
        self.mac = mac; self.kind = kind; self.wake = wake; self.ip = ip
    }

    /// Not a real card's address: nothing, or a group.
    var isUsable: Bool { mac.count == 6 && mac.contains { $0 != 0 } && mac[0] & 1 == 0 }

    public var macText: String { mac.map { String(format: "%02x", $0) }.joined(separator: ":") }

    /// `02:00:5e:10:20:30`, also with hyphens.
    public static func parse(mac s: String) -> [UInt8]? {
        let parts = s.split(omittingEmptySubsequences: false) { $0 == ":" || $0 == "-" }
        let bytes = parts.compactMap { p -> UInt8? in
            p.utf8.count == 2 && p.allSatisfy(\.isHexDigit) ? UInt8(p, radix: 16) : nil
        }
        return parts.count == 6 && bytes.count == 6 ? bytes : nil
    }

    public var packet: Data { Data(repeating: 0xFF, count: 6) + Data((0..<16).flatMap { _ in mac }) }

    /// The list as a host sends it: real cards only, wired ones first, at most four.
    public static func best(_ cards: [PowerCard]) -> [PowerCard] {
        let usable = cards.filter { $0.isUsable && $0.ip.isOrdinary }
        let known = [wired, wifi].flatMap { k in usable.filter { $0.kind == k } }
        return Array((known + usable.filter { $0.kind != wired && $0.kind != wifi }).prefix(PowerCaps.maxCards))
    }

    enum CodingKeys: String, CodingKey { case mac, kind, wake, ip }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        guard let mac = Self.parse(mac: try c.decode(String.self, forKey: .mac)), let ip = IPv4(try c.decode(String.self, forKey: .ip)) else {
            throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "not a network card"))
        }
        self.init(mac: mac, kind: (try? c.decodeIfPresent(UInt8.self, forKey: .kind)) ?? 0, wake: (try? c.decodeIfPresent(UInt8.self, forKey: .wake)) ?? 0, ip: ip)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(macText, forKey: .mac)
        try c.encode(kind, forKey: .kind)
        try c.encode(wake, forKey: .wake)
        try c.encode(ip.description, forKey: .ip)
    }
}

/// A list of cards in viewer.json. An entry in another form (from a newer version) is left out.
public struct PowerCards: Equatable, Sendable, Codable {
    public var cards: [PowerCard]
    public init(_ cards: [PowerCard]) { self.cards = cards }

    private struct Tolerant: Decodable {
        var card: PowerCard?
        init(from decoder: Decoder) throws { card = try? PowerCard(from: decoder) }
    }

    public init(from decoder: Decoder) throws {
        cards = try decoder.singleValueContainer().decode([Tolerant].self).compactMap(\.card)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        try c.encode(cards)
    }
}

/// What a host offers (0xD0).
public struct PowerCaps: Equatable, Sendable {
    public static let maxCards = 4
    /// `flags`: the viewer can use the lock screen.
    public static let unlocks: UInt8 = 1

    public var actions: UInt8
    public var flags: UInt8
    public var privacy: PrivacyFeatures
    public var cards: [PowerCard]

    public init(actions: UInt8 = 0, flags: UInt8 = 0, privacy: PrivacyFeatures = [], cards: [PowerCard] = []) {
        self.actions = actions; self.flags = flags; self.privacy = privacy; self.cards = cards
    }

    public func has(_ a: PowerAction) -> Bool { actions & a.bit != 0 }
    public var hidesScreen: Bool { privacy.contains(.available) }

    /// The viewer asks the person first (§12.2).
    public func asksFirst(_ a: PowerAction) -> Bool {
        switch a {
        case .lock: return flags & Self.unlocks == 0
        case .sleep: return false
        case .signOut, .restart, .shutDown: return true
        }
    }

    var encoded: Data {
        let cards = self.cards.prefix(Self.maxCards)
        var w = ByteWriter()
        w.u8(0xD0); w.u8(actions); w.u8(flags); w.u8(privacy.rawValue); w.u8(UInt8(cards.count))
        for c in cards { w.bytes(Data(c.mac)); w.u8(c.kind); w.u8(c.wake); w.bytes(Data(c.ip.bytes)) }
        return w.data
    }

    static func read(_ r: inout ByteReader) throws -> PowerCaps {
        var c = PowerCaps(actions: try r.u8(), flags: try r.u8(), privacy: .init(rawValue: try r.u8()))
        let n = Int(try r.u8())
        guard n <= maxCards else { throw WireError.malformed("PowerCaps") }
        for _ in 0..<n {
            let mac = [UInt8](try r.bytes(6)), kind = try r.u8(), wake = try r.u8()
            let ip = try r.bytes(4).reduce(UInt32(0)) { $0 << 8 | UInt32($1) }
            c.cards.append(PowerCard(mac: mac, kind: kind, wake: wake, ip: IPv4(ip)))
        }
        return c
    }
}

// MARK: Waking (§12.3)

/// One of this computer's networks: its own address and the length of the prefix.
public struct WakeNetwork: Equatable, Sendable {
    public var ip: IPv4
    public var prefix: Int
    /// The interface.
    public var name: String?
    /// A VPN's.
    public var isTunnel: Bool

    public init(ip: IPv4, prefix: Int, name: String? = nil, isTunnel: Bool = false) { self.ip = ip; self.prefix = prefix; self.name = name; self.isTunnel = isTunnel }
    public init(ip: IPv4, mask: IPv4, name: String? = nil, isTunnel: Bool = false) {
        self.init(ip: ip, prefix: (~mask.value).leadingZeroBitCount, name: name, isTunnel: isTunnel)
    }

    private var mask: UInt32 { prefix <= 0 ? 0 : ~UInt32(0) << UInt32(32 - min(prefix, 32)) }
    /// Something else can be in it: not a tunnel's own address or a link between two.
    var isShared: Bool { prefix <= 30 }
    func contains(_ a: IPv4) -> Bool { ip.value & mask == a.value & mask }
    var broadcast: IPv4 { IPv4(ip.value | ~mask) }
}

/// One wake packet to send.
public struct WakePacket: Equatable, Sendable {
    public var card: PowerCard
    public var from: IPv4
    public var to: IPv4
}

public enum Wake {
    /// How long the viewer waits for a computer that restarts.
    public static let restartLimit: TimeInterval = 600
    /// How long the viewer waits for an answer before it wakes the computer.
    public static let after: TimeInterval = 2
    public static let every: TimeInterval = 5
    public static let limit: TimeInterval = 90
    public static let port: UInt16 = 9

    /// What to send from these networks. Empty: the computer can't be woken from here.
    public static func plan(_ networks: [WakeNetwork], _ cards: [PowerCard]) -> [WakePacket] {
        var out: [WakePacket] = []
        for card in cards where card.isUsable {
            for n in networks where n.isShared && n.contains(card.ip) {
                for to in [n.broadcast, .broadcast] where !out.contains(where: { $0.card.mac == card.mac && $0.from == n.ip && $0.to == to }) {
                    out.append(WakePacket(card: card, from: n.ip, to: to))
                }
            }
        }
        return out
    }

    /// Why waking may not work, for a computer that has been asked to wake and didn't answer.
    public static func advice(_ cards: [PowerCard]) -> String {
        if cards.contains(where: { $0.wake == PowerCard.wakeOff }) && !cards.contains(where: { $0.wake == PowerCard.wakeOn }) {
            return "Waking over the network is turned off on that computer."
        }
        if !cards.isEmpty && cards.allSatisfy({ $0.kind == PowerCard.wifi }) {
            return "That computer is on Wi-Fi, and most computers can only be woken through a network cable."
        }
        return "It may be switched off, or waking over the network may be turned off in its firmware."
    }

    /// The networks this computer is in.
    public static func networks() -> [WakeNetwork] {
        var out: [WakeNetwork] = []
        var first: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&first) == 0 else { return out }
        defer { freeifaddrs(first) }
        var at = first
        while let a = at {
            at = a.pointee.ifa_next
            let flags = Int32(bitPattern: UInt32(a.pointee.ifa_flags))
            guard flags & Int32(IFF_UP) != 0, flags & Int32(IFF_LOOPBACK) == 0,
                  let ip = IPv4(a.pointee.ifa_addr), let mask = IPv4(a.pointee.ifa_netmask) else { continue }
            // `pdp_ip`: an iPhone's mobile network, which looks like a tunnel.
            let name = String(cString: a.pointee.ifa_name)
            out.append(WakeNetwork(ip: ip, mask: mask, name: name, isTunnel: flags & Int32(IFF_POINTOPOINT) != 0 && !name.hasPrefix("pdp_ip")))
        }
        return out
    }

    /// Sends every packet of a plan once. What went wrong if none of them went out, else nil.
    public static func send(_ plan: [WakePacket], port: UInt16 = port) -> String? {
        var problem: String? = "nothing to send"
        var sent = false
        for w in plan {
            if let e = send(w, port: port) { if !sent { problem = e } } else { sent = true }
        }
        return sent ? nil : problem
    }

    private static func send(_ w: WakePacket, port: UInt16) -> String? {
        #if canImport(Darwin)
        let fd = socket(AF_INET, SOCK_DGRAM, 0)
        #else
        let fd = socket(AF_INET, Int32(SOCK_DGRAM.rawValue), 0)
        #endif
        func failed() -> String { String(cString: strerror(errno)) }
        guard fd >= 0 else { return failed() }
        defer { close(fd) }
        var on: Int32 = 1
        guard setsockopt(fd, SOL_SOCKET, SO_BROADCAST, &on, socklen_t(MemoryLayout<Int32>.size)) == 0 else { return failed() }
        var from = w.from.sockaddr(port: 0), to = w.to.sockaddr(port: port)
        let size = socklen_t(MemoryLayout<sockaddr_in>.size)
        let bound = withUnsafePointer(to: &from) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, size) } }
        guard bound == 0 else { return failed() }
        let p = w.card.packet
        let n = p.withUnsafeBytes { b in
            withUnsafePointer(to: &to) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { sendto(fd, b.baseAddress, b.count, 0, $0, size) } }
        }
        return n == p.count ? nil : failed()
    }
}

extension IPv4 {
    init?(_ a: UnsafeMutablePointer<sockaddr>?) {
        guard let a, Int32(a.pointee.sa_family) == AF_INET else { return nil }
        let raw = a.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee.sin_addr.s_addr }
        self.init(UInt32(bigEndian: raw))
    }

    func sockaddr(port: UInt16) -> sockaddr_in {
        var s = sockaddr_in()
        #if canImport(Darwin)
        s.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        #endif
        s.sin_family = sa_family_t(AF_INET)
        s.sin_port = port.bigEndian
        s.sin_addr.s_addr = value.bigEndian
        return s
    }
}

/// When a viewer wakes a computer that doesn't answer: from the person's click until it is back, or for
/// `Wake.limit`. The owner asks `tick` about once a second.
public struct Waker: Equatable, Sendable {
    public enum Phase: Equatable, Sendable {
        /// It may answer yet.
        case waiting
        case waking
        /// It hasn't answered in all that time.
        case gaveUp
    }

    public private(set) var phase = Phase.waiting
    private let started: TimeInterval
    private var next: TimeInterval

    public init(now: TimeInterval) {
        started = now
        next = now + Wake.after
    }

    /// True: send the packets now.
    public mutating func tick(now: TimeInterval) -> Bool {
        guard phase != .gaveUp, now >= next else { return false }
        if now >= started + Wake.after + Wake.limit {
            phase = .gaveUp
            return false
        }
        phase = .waking
        next = now + Wake.every
        return true
    }
}

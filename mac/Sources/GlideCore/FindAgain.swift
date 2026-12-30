import Foundation

/// A saved computer is found again when the router gave it a new address (docs/WINDOWS_HOST.md,
/// "When a computer's address changes"). Mirrors the Windows viewer's `find_again`.
///
/// After a session, the names that computer has on the local network are kept with its pin: its own
/// name as `NAME.local`, and what the network's DNS calls its address. When the saved address doesn't
/// answer, or another computer has it now, those names are tried. Only the pinned key says that it is
/// the same computer: without a pin nothing is tried, so a new key is never paired with this way.
/// Nothing is announced and no addresses are scanned.
public enum FindAgain {
    /// Can `host` be handed to another computer? A private address, as a home or office router gives
    /// out. Not Tailscale's (they stay), and not a name: that is looked up again each time anyway.
    public static func applies(_ host: String) -> Bool {
        let h = unmapped(host)
        guard !Tailscale.isTailscaleAddress(h) else { return false }
        if let o = Tailscale.parseIPv4(h) {
            return o[0] == 10 || (o[0] == 172 && o[1] & 0xF0 == 16) || (o[0] == 192 && o[1] == 168) || (o[0] == 169 && o[1] == 254)
        }
        var a = in6_addr()
        guard h.contains(":"), inet_pton(AF_INET6, h, &a) == 1 else { return false }
        return withUnsafeBytes(of: &a) { $0[0] & 0xFE == 0xFC }
    }

    /// An mDNS name (`studio.local`) that only resolves on the local subnet, not across VLANs or an L3 VPN.
    public static func isLocalName(_ host: String) -> Bool {
        let h = host.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "."))
        return h.count > 6 && !h.contains(where: \.isWhitespace) && h.hasSuffix(".local")
    }

    /// Strips `.local` from a single-label mDNS name (`studio.local` → `studio`) so the system resolver
    /// can try VPN or LAN DNS search domains when mDNS doesn't reach the host.
    public static func bareLocalName(_ host: String) -> String? {
        let h = host.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "."))
        guard h.hasSuffix(".local") else { return nil }
        let label = String(h.dropLast(6))
        guard !label.isEmpty, label.utf8.count <= 63, !label.hasPrefix("-"), !label.hasSuffix("-"),
              label.utf8.allSatisfy({ (0x61...0x7A).contains($0) || (0x30...0x39).contains($0) || $0 == 0x2D }),
              label.utf8.contains(where: { (0x61...0x7A).contains($0) }) else { return nil }
        return label
    }

    /// `::ffff:192.168.1.20` → `192.168.1.20`; no brackets, no zone.
    static func unmapped(_ ip: String) -> String {
        let s = Tailscale.bareIP(ip)
        return s.hasPrefix("::ffff:") && s.contains(".") ? String(s.dropFirst(7)) : s
    }

    /// "Dino's MacBook Pro" → "dinos-macbook-pro.local": how macOS makes the network name out of the
    /// computer's name; a Windows or Linux computer's name is one already. nil when it can't be told
    /// (other alphabets).
    public static func localName(_ hostName: String) -> String? {
        var out = ""
        for c in hostName.trimmingCharacters(in: .whitespacesAndNewlines).unicodeScalars {
            switch c {
            case "a"..."z", "A"..."Z", "0"..."9": out.unicodeScalars.append(c)
            case "'", "\u{2019}", "\u{2018}", "\"", "(", ")", ",": break
            case " ", "-", "_", ".", "\u{a0}": if !out.isEmpty, !out.hasSuffix("-") { out += "-" }
            default: return nil
            }
        }
        while out.hasSuffix("-") { out.removeLast() }
        guard !out.isEmpty, out.utf8.count <= 63, out.unicodeScalars.contains(where: { !("0"..."9").contains($0) && $0 != "-" }) else { return nil }
        return out.lowercased() + ".local"
    }

    /// A name the network's DNS gave for an address, if it is a full host name.
    public static func dnsName(_ raw: String) -> String? {
        var n = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        while n.hasSuffix(".") { n.removeLast() }
        let labels = n.split(separator: ".", omittingEmptySubsequences: false)
        let good = labels.allSatisfy { l in
            !l.isEmpty && l.utf8.count <= 63 && !l.hasPrefix("-") && !l.hasSuffix("-")
                && l.utf8.allSatisfy { (0x61...0x7A).contains($0) || (0x30...0x39).contains($0) || $0 == 0x2D }
        }
        // Not an address, nor the name for looking one up.
        guard good, labels.count > 1, n.utf8.count <= 253, let last = labels.last, last != "arpa",
              last.utf8.contains(where: { (0x61...0x7A).contains($0) }) else { return nil }
        return n
    }

    /// The names to keep, best first: DNS works across subnets, `.local` only in one.
    public static func names(hostName: String, dns: String?) -> [String] {
        let d = dns.flatMap(dnsName), l = localName(hostName)
        return [d, l == d ? nil : l].compactMap { $0 }
    }

    /// The addresses to dial, in order. `before`: Tailscale's, if any (`Tailscale.resolveDial`), then
    /// where the computer was found the last time (for saved private IPs). `saved`: the index of the
    /// saved address; only its own failure is reported. After it: its names on the network (and, for
    /// `.local` mDNS names that don't cross an L3 VPN, its unicast DNS name, last private IP, and
    /// reported LAN card IPs), plus the `others` that the computer is paired under.
    public static func candidates(_ resolved: [ViewerTarget], target: ViewerTarget, pin: PinnedHostEntry?, others: [ViewerTarget] = [], wakeCards: [PowerCard] = [], skipBefore: Bool) -> (all: [ViewerTarget], saved: Int) {
        var before = skipBefore ? [] : resolved.filter { $0 != target }
        guard let pin, pin.keyData != nil else { return (before + [target], before.count) }
        // It is paired, so its port is known.
        let target = target.dialed(pin.port)
        before = before.map { $0.dialed(pin.port) }
        if applies(target.host) {
            if !skipBefore, let f = pin.foundAt.flatMap({ ViewerTarget.parse($0) }), f != target, applies(f.host) { before.append(f) }
            let names = (pin.networkNames ?? []).map { ViewerTarget(host: $0, port: target.port) }
            return (before + [target] + names + others.filter { !names.contains($0) }, before.count)
        }
        if isLocalName(target.host) {
            let savedHost = target.host.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "."))
            var after: [ViewerTarget] = []
            @discardableResult func add(_ cand: ViewerTarget) -> Bool {
                let h = cand.host.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "."))
                guard h != savedHost || cand.port != target.port, !before.contains(cand), !after.contains(cand) else { return false }
                after.append(cand)
                return true
            }
            for n in pin.networkNames ?? [] where !isLocalName(n) { add(ViewerTarget(host: n, port: target.port)) }
            if let f = pin.foundAt.flatMap({ ViewerTarget.parse($0) }), applies(f.host) { add(ViewerTarget(host: f.host, port: target.port)) }
            // A card often repeats the last peer IP. Count only additional routes against the limit.
            var cards = 0
            for c in wakeCards where c.isUsable && applies(c.ip.description) {
                guard add(ViewerTarget(host: c.ip.description, port: target.port)) else { continue }
                cards += 1
                if cards >= 4 { break }
            }
            if let bare = bareLocalName(target.host) { add(ViewerTarget(host: bare, port: target.port)) }
            for n in pin.networkNames ?? [] where isLocalName(n) { add(ViewerTarget(host: n, port: target.port)) }
            for o in others { add(o) }
            return (before + [target] + after, before.count)
        }
        return (before + [target] + others, before.count)
    }

    /// The address to try first next time (for private IPs), or as a VPN fallback (for `.local` names):
    /// where the computer was found, or nil when it still has the saved IP. `peer`: where this session
    /// is connected to; `before`: what was kept until now.
    public static func foundAt(target: ViewerTarget, peer: String?, before: String?) -> String? {
        guard let peer, applies(peer), applies(target.host) || isLocalName(target.host) else { return before }  // Tailscale: says nothing
        let p = unmapped(peer)
        return p == unmapped(target.host) ? nil : ViewerTarget(host: p, port: target.port).display
    }

    /// What the network's DNS calls `ip`. Blocks for as long as the system's lookup takes.
    public static func reverseLookup(_ ip: String) -> String? {
        var hints = addrinfo()
        hints.ai_flags = AI_NUMERICHOST
        var list: UnsafeMutablePointer<addrinfo>?
        guard getaddrinfo(unmapped(ip), nil, &hints, &list) == 0, let a = list else { return nil }
        defer { freeaddrinfo(list) }
        var host = [CChar](repeating: 0, count: 1025)
        guard getnameinfo(a.pointee.ai_addr, a.pointee.ai_addrlen, &host, socklen_t(host.count), nil, 0, NI_NAMEREQD) == 0 else { return nil }
        return dnsName(String(cString: host))
    }
}

/// Which answer counts when an address has no port: those of all three systems are tried at once.
public struct PortRace: Sendable {
    /// In the order in which an answer counts: Windows, Linux, Mac. 7420 comes last because a Windows or
    /// Linux computer's viewer can listen there too, for a Mac that connects to it.
    public static let ports = [ViewerTarget.defaultPort, ViewerTarget.linuxDefaultPort, ViewerTarget.macDefaultPort]
    /// How long an answer waits for one that comes before it.
    public static let grace: TimeInterval = 0.3

    public enum Result: Equatable, Sendable { case wait, found(UInt16), nobody }

    private var waiting = ports
    private var best: UInt16?

    public init() {}

    /// `port` took the connection, or didn't.
    public mutating func heard(_ port: UInt16, answers: Bool) -> Result {
        waiting.removeAll { $0 == port }
        if answers, Self.rank(port) < best.map(Self.rank) ?? .max { best = port }
        guard let best else { return waiting.isEmpty ? .nobody : .wait }
        return waiting.contains { Self.rank($0) < Self.rank(best) } ? .wait : .found(best)
    }

    /// `grace` after the first answer.
    public var settled: Result { best.map { .found($0) } ?? .nobody }

    private static func rank(_ port: UInt16) -> Int { ports.firstIndex(of: port) ?? .max }
}

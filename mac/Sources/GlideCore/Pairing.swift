import Foundation

/// Security v2 host-side trust logic (docs/PROTOCOL.md §2.3–2.5), UI-free and unit-tested by
/// glide-selftest: the paired-viewer record, AuthResult codes, the pairing window/slot, the
/// two-party confirmation, and the per-address rate limiter.

/// AuthResult codes (message 0x08).
public enum AuthCode: UInt8, CustomStringConvertible, Sendable {
    case ok = 0
    case unknownViewer = 1
    case pairingClosed = 2
    case declined = 3
    case timeout = 4
    case busy = 5
    case identityRefused = 6

    public var description: String {
        switch self {
        case .ok: return "ok"
        case .unknownViewer: return "unknown viewer"
        case .pairingClosed: return "pairing not open"
        case .declined: return "pairing declined"
        case .timeout: return "pairing timed out"
        case .identityRefused: return "identity proof refused"
        case .busy: return "busy (another pairing in progress)"
        }
    }
}

/// One viewer allowed to connect: host.json `"pairedViewers": [...]`.
public struct PairedViewer: Codable, Equatable {
    public var name: String
    /// X25519 static public key, 64 hex chars.
    public var key: String
    /// When it was paired (ISO 8601 UTC).
    public var paired: String

    public init(name: String, key: Data, paired: Date) {
        self.name = name
        self.key = key.hex
        self.paired = ISO8601DateFormatter().string(from: paired)
    }

    /// The name is the viewer's: cleaned again when read, whoever wrote the file.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = Self.displayName(try c.decode(String.self, forKey: .name))
        key = try c.decode(String.self, forKey: .key)
        paired = try c.decode(String.self, forKey: .paired)
    }

    public var keyData: Data? {
        guard key.count == 64, let d = Data(hex: key), d.count == 32 else { return nil }
        return d
    }

    public var fingerprint: String { keyData.map(GlideHandshake.fingerprint) ?? "invalid key" }

    /// Display name: the CloudText rules (controls, bidi and format characters, separators, tag
    /// characters and variation selectors removed, whitespace collapsed), at most 40 characters.
    public static func displayName(_ raw: String) -> String {
        CloudText.name(raw, fallback: "unnamed viewer", max: 40)
    }
}

/// The paired-viewer list operations (pure; persistence is the caller's).
public enum PairedViewers {
    public static func contains(_ list: [PairedViewer], key: Data) -> Bool {
        list.contains { $0.keyData == key }
    }

    /// Adds or refreshes (same key → new name/date) a viewer.
    public static func adding(_ list: [PairedViewer], name: String, key: Data, at date: Date) -> [PairedViewer] {
        var out = list.filter { $0.keyData != key }
        out.append(PairedViewer(name: PairedViewer.displayName(name), key: key, paired: date))
        return out
    }

    public static func removing(_ list: [PairedViewer], key: String) -> [PairedViewer] {
        list.filter { $0.key.lowercased() != key.lowercased() }
    }
}

/// The two confirmations a pairing needs: the Mac user (menu-bar alert or `glide-host --pair`)
/// and the viewer (PairConfirm). Either "no" ends it; both "yes" pairs.
public struct PairingVote: Equatable {
    public enum Outcome: Equatable { case pending, paired, declinedHere, declinedByViewer }
    public var local: Bool?
    public var viewer: Bool?
    public init() {}
    public var outcome: Outcome {
        if local == false { return .declinedHere }
        if viewer == false { return .declinedByViewer }
        if local == true && viewer == true { return .paired }
        return .pending
    }
}

/// Whether this computer is announced in the local network (`_glide._tcp`): only while the pairing window is
/// open, and only where the local network reaches it.
public struct PairingAnnouncementState: Equatable {
    public enum Change: Equatable { case start(port: UInt16), stop }
    /// Announced now, with this port.
    public private(set) var port: UInt16?
    public init() {}

    /// `port`: where this computer listens (nil = it doesn't). Returns what to do; nil = nothing changed.
    public mutating func step(open: Bool, port listening: UInt16?, tailscaleOnly: Bool) -> Change? {
        let want = open && !tailscaleOnly ? listening : nil
        guard want != port else { return nil }
        port = want
        return want.map { .start(port: $0) } ?? .stop
    }
}

/// The host's pairing window ("Pair New Viewer…", 2 minutes) and its single pairing slot.
/// Thread-safe. Times are passed in so tests can drive them.
public final class PairingWindow: @unchecked Sendable {
    public static let defaultDuration: TimeInterval = 120
    /// How long one pairing may wait for both confirmations.
    public static let confirmTimeout: TimeInterval = 60

    /// `replaced(id)`: granted, taking the slot from session `id`, an earlier connection of the
    /// same viewer key (it retried after its network dropped). That one is stopped quietly: it
    /// isn't a rival, isn't charged and doesn't count as a failed pairing (§2.4).
    public enum Claim: Equatable { case granted, replaced(Int), closed, busy }

    /// Failed pairings one opening allows; then the window closes (a peer that keeps asking
    /// can't re-raise the prompt for the whole two minutes).
    public static let failuresPerWindow = 3

    private let lock = NSLock()
    private var until: Date?
    private var holder: Int?
    /// Bumped whenever the window closes (cancelled, contested, paired or out of tries): a claim
    /// from an older generation no longer holds the slot. Re-opening an open window doesn't bump
    /// it, so a pairing in progress carries on.
    private var generation = 0
    private var holderGeneration = 0
    /// The holder's viewer key: the same key asking again replaces it.
    private var holderKey: Data?
    /// The most recent sessions replaced that way (`wasReplaced`; the last 8).
    private var replaced: [Int] = []
    /// Replacements since the window was opened: at most `failuresPerWindow`, so one key can't
    /// re-raise the prompt without limit (a replacement isn't a failed pairing).
    private var replacements = 0
    private var failures = 0

    public init() {}

    public func open(now: Date = Date(), duration: TimeInterval = defaultDuration) {
        lock.lock(); until = now.addingTimeInterval(duration); failures = 0; replacements = 0; lock.unlock()
    }

    /// Closes the window; a pairing in progress stops at its next check (`holds`).
    public func close() { lock.lock(); shut(); lock.unlock() }

    private func shut() { until = nil; generation += 1 }

    public func isOpen(now: Date = Date()) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return until.map { now < $0 } ?? false
    }

    /// Seconds left, nil when closed.
    public func remaining(now: Date = Date()) -> TimeInterval? {
        lock.lock(); defer { lock.unlock() }
        guard let u = until, now < u else { return nil }
        return u.timeIntervalSince(now)
    }

    public var busyWith: Int? { lock.lock(); defer { lock.unlock() }; return holder }

    /// A viewer asked to pair on session `id` with viewer key `key` (proven by the handshake). A
    /// second device asking while another one is pairing gets `.busy` and the window closes: two
    /// devices at once may be an attack (the first may be an impostor that raced the real
    /// viewer), so both stop and the user opens pairing again. The holder's own key asking again
    /// is not a second device: it takes over (`.replaced`).
    public func claim(_ id: Int, key: Data? = nil, now: Date = Date()) -> Claim {
        lock.lock(); defer { lock.unlock() }
        guard let u = until, now < u else { return .closed }
        var result = Claim.granted
        // A holder from an earlier opening (closed since) is gone, not a rival.
        if let h = holder, holderGeneration == generation, h != id {
            guard let key, key == holderKey, replacements < Self.failuresPerWindow else { shut(); return .busy }
            replacements += 1
            replaced = Array((replaced + [h]).suffix(8))
            result = .replaced(h)
        }
        holder = id
        holderGeneration = generation
        holderKey = key
        return result
    }

    /// Session `id` lost the slot to a newer connection of the same viewer (`.replaced`).
    public func wasReplaced(_ id: Int) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return replaced.contains(id)
    }

    /// Session `id` still holds the slot of the opening it claimed: the window wasn't closed,
    /// or contested since. Expiry alone doesn't stop a pairing that started.
    public func holds(_ id: Int) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return holder == id && holderGeneration == generation
    }

    /// Session `id` is about to pin its viewer key: atomically checks it still holds the slot of
    /// the opening it claimed (as `holds`) and, if so, gives the slot up and closes the window,
    /// all under one lock. From then on no cancellation, contest or retry can race the commit:
    /// they find the window closed. False = the slot was lost; pin nothing. The window stays
    /// closed whether or not persisting the key then succeeds (a failed save is reported, and
    /// the user opens pairing again).
    public func commit(_ id: Int) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard holder == id, holderGeneration == generation else { return false }
        holder = nil
        holderKey = nil
        shut()
        return true
    }

    /// Session `id` finished pairing. A successful pairing closes the window (one viewer per
    /// "Pair New Viewer…"); a failed one leaves it open for another try, up to
    /// `failuresPerWindow`.
    public func release(_ id: Int, paired: Bool) {
        lock.lock(); defer { lock.unlock() }
        guard holder == id else { return }
        holder = nil
        guard holderGeneration == generation else { return }  // stopped already: not a failure now
        if paired { shut(); return }
        failures += 1
        if failures >= Self.failuresPerWindow && until != nil { shut() }
    }
}

/// Host-side rate limiting of failed handshakes / rejected viewers (mirrors `peers::Backoff`):
/// 1 s doubling to 60 s per address (IPv4-mapped IPv6 as its IPv4). An IPv6 /64 is blocked as a
/// whole only once `prefixDistinctFailures` of its addresses failed within 10 min (a peer rotating
/// inside its prefix): every device on a home LAN shares one /64. The /64 tier skips link-local
/// addresses (all of fe80::/64) and Tailscale IPv6 (fd7a:115c:a1e0::/48, every tailnet node in one
/// /64), both limited per address, and addresses that authenticated within
/// `trustedFor`, so neighbours can't lock out a device that recently worked. A blocked address
/// gets HostPreamble status 3 before any DH. Opening the pairing window clears the failures.
public final class HandshakeBackoff: @unchecked Sendable {
    public static let start: TimeInterval = 1
    public static let max: TimeInterval = 60
    public static let prefixDistinctFailures = 8
    /// How long a /64 remembers its failed addresses (longer than `max`: once it tripped, each
    /// further failure re-blocks it, so rotating never buys a fresh set of attempts).
    public static let prefixMemory: TimeInterval = 600
    /// An address that authenticated within this long is exempt from the /64 tier.
    public static let trustedFor: TimeInterval = 24 * 3600
    private let lock = NSLock()
    /// Exact address → consecutive failures and block end.
    private var state: [String: (failures: Int, until: Date)] = [:]
    /// IPv6 /64 → its recently failed addresses (last failure) and the /64's block end.
    private var prefixes: [String: (addresses: [String: Date], until: Date?)] = [:]
    /// Exact address → its last successful session (kept by `reset`).
    private var trusted: [String: Date] = [:]

    public init() {}

    /// Exact key: the address in canonical form, IPv4-mapped IPv6 as IPv4, zone stripped.
    public static func addressKey(_ address: String) -> String { canonical(address, prefixOnly: false) }

    /// Prefix key: IPv4 address, IPv6 /64 prefix, IPv4-mapped IPv6 as IPv4, IPv6 link-local and
    /// Tailscale (fd7a:115c:a1e0::/48) as the address itself (every device on the link, or every
    /// node of a tailnet, shares one /64 there). Strips a zone.
    public static func key(_ address: String) -> String { canonical(address, prefixOnly: true) }

    private static func canonical(_ address: String, prefixOnly: Bool) -> String {
        var a = address
        if a.hasPrefix("[") && a.hasSuffix("]") { a = String(a.dropFirst().dropLast()) }
        if let pct = a.firstIndex(of: "%") { a = String(a[..<pct]) }
        var v6 = in6_addr()
        if a.contains(":"), inet_pton(AF_INET6, a, &v6) == 1 {
            var b = withUnsafeBytes(of: &v6) { Array($0) }
            if b[0..<10].allSatisfy({ $0 == 0 }) && b[10] == 0xff && b[11] == 0xff {
                return "\(b[12]).\(b[13]).\(b[14]).\(b[15])"
            }
            let linkLocal = b[0] == 0xfe && b[1] & 0xc0 == 0x80
            let tailscale = b[0..<6].elementsEqual([0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0])
            let prefixOnly = prefixOnly && !linkLocal && !tailscale
            if prefixOnly { for i in 8..<16 { b[i] = 0 } }
            var masked = in6_addr()
            withUnsafeMutableBytes(of: &masked) { $0.copyBytes(from: b) }
            var buf = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
            inet_ntop(AF_INET6, &masked, &buf, socklen_t(buf.count))
            return String(cString: buf) + (prefixOnly ? "/64" : "")
        }
        return a
    }

    /// Seconds left if `address` must be refused right now.
    public func blocked(_ address: String, now: Date = Date()) -> TimeInterval? {
        lock.lock(); defer { lock.unlock() }
        let k = Self.addressKey(address), p = Self.key(address)
        let until = [state[k]?.until, prefixTier(k, p, now) ? prefixes[p]?.until : nil].compactMap { $0 }.max()
        guard let until, now < until else { return nil }
        return until.timeIntervalSince(now)
    }

    /// Record a failure; returns the block duration.
    @discardableResult
    public func failed(_ address: String, now: Date = Date()) -> TimeInterval {
        lock.lock(); defer { lock.unlock() }
        let k = Self.addressKey(address), p = Self.key(address)
        let n = (state[k]?.failures ?? 0) + 1
        let d = Swift.min(Self.start * pow(2, Double(Swift.min(n - 1, 16))), Self.max)
        state[k] = (n, now.addingTimeInterval(d))
        if prefixTier(k, p, now) {
            var entry = prefixes[p] ?? (addresses: [:], until: nil)
            entry.addresses[k] = now
            entry.addresses = entry.addresses.filter { now.timeIntervalSince($0.value) <= Self.prefixMemory }
            if entry.addresses.count >= Self.prefixDistinctFailures { entry.until = now.addingTimeInterval(Self.max) }
            prefixes[p] = entry
        }
        if state.count > 1024 { state = state.filter { now < $0.value.until.addingTimeInterval(Self.max) } }
        if prefixes.count > 1024 {
            prefixes = prefixes.filter { e in
                e.value.addresses.contains { now.timeIntervalSince($0.value) <= Self.prefixMemory } || e.value.until.map { now < $0 } ?? false
            }
        }
        return d
    }

    /// Does the /64 tier apply (lock held)? Not to IPv4, link-local or Tailscale IPv6 (k == p), nor to an address
    /// that authenticated recently.
    private func prefixTier(_ k: String, _ p: String, _ now: Date) -> Bool {
        k != p && !(trusted[k].map { now.timeIntervalSince($0) < Self.trustedFor } ?? false)
    }

    /// Clears that address's record only: not its /64's block, and not other addresses'
    /// records (an attacker on the same LAN stays limited). The address is then exempt from the
    /// /64 tier for `trustedFor`.
    public func succeeded(_ address: String, now: Date = Date()) {
        let k = Self.addressKey(address), p = Self.key(address)
        lock.lock(); defer { lock.unlock() }
        state[k] = nil; prefixes[p]?.addresses[k] = nil
        trusted[k] = now
        if trusted.count > 1024 { trusted = trusted.filter { now.timeIntervalSince($0.value) < Self.trustedFor } }
    }

    /// Opening the pairing window: forget every failure, not which addresses recently worked.
    public func reset() { lock.lock(); state = [:]; prefixes = [:]; lock.unlock() }
}

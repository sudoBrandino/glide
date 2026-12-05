import Foundation

// Tailscale detection, peer discovery, and Tailscale-first address resolution.
//
// Zero hard dependency: queries the local `tailscale status --json` CLI when installed and
// running, and degrades cleanly to `.notInstalled` / `.notRunning` otherwise. Pure parsing,
// peer ranking, IP classification, and Tailscale-first address ordering live here so
// `glide-selftest` can test every case deterministically without Tailscale installed.
//
// Security: Tailscale never weakens Glide's Noise XX + pinned-key trust model. Discovered peers
// still authenticate with their pinned X25519 keys (or 6-digit SAS pairing), and managed-mode
// LAN restrictions (`lan_mode: false`, `DisableLANMode`) apply to Tailscale sessions too.

/// host.json `"tailscale": {"preferTailscale": true, "bindOnly": false}`.
public struct TailscaleSettings: Codable, Equatable, Sendable {
    /// Prefer Tailscale addresses when displaying this Mac's addresses and dialing the PC. Default true.
    public var preferTailscale: Bool?
    /// Accept inbound connections only on this Mac's Tailscale interface/IPs. Default false.
    public var bindOnly: Bool?

    public init(preferTailscale: Bool? = nil, bindOnly: Bool? = nil) {
        self.preferTailscale = preferTailscale
        self.bindOnly = bindOnly
    }

    public var isPreferred: Bool { preferTailscale ?? true }
    public var isBindOnly: Bool { bindOnly ?? false }
}

/// Tailscale daemon backend state (`BackendState` in `tailscale status --json`).
public enum TailscaleBackendState: Equatable, Sendable {
    case running
    case stopped
    case needsLogin
    case needsMachineAuth
    case starting
    case noState
    case unknown(String)

    public init(raw: String) {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines) {
        case "Running": self = .running
        case "Stopped": self = .stopped
        case "NeedsLogin": self = .needsLogin
        case "NeedsMachineAuth": self = .needsMachineAuth
        case "Starting": self = .starting
        case "NoState", "": self = .noState
        case let other: self = .unknown(other)
        }
    }

    public var isRunning: Bool { self == .running }

    public var label: String {
        switch self {
        case .running: return "Running"
        case .stopped: return "Stopped"
        case .needsLogin: return "Logged out (needs login)"
        case .needsMachineAuth: return "Needs machine approval"
        case .starting: return "Starting"
        case .noState: return "Not started"
        case let .unknown(s): return s
        }
    }
}

/// Normalized peer OS reported by Tailscale (`OS` field).
public enum TailscaleOS: Equatable, Sendable {
    case macOS
    case windows
    case linux
    case iOS
    case android
    case other(String)

    public init(raw: String) {
        let s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        switch s.lowercased() {
        case "macos", "darwin": self = .macOS
        case "windows": self = .windows
        case "linux": self = .linux
        case "ios": self = .iOS
        case "android": self = .android
        default: self = .other(s)
        }
    }

    /// Glide's saved-connection `platform` name (`"mac"` or `"windows"`), or nil for platforms
    /// Glide does not host/view on.
    public var glidePlatform: String? {
        switch self {
        case .macOS: return "mac"
        case .windows: return "windows"
        default: return nil
        }
    }

    /// Default Glide host TCP port for this OS (7420 for Mac host, 7421 for Windows host).
    public var defaultHostPort: UInt16? {
        switch self {
        case .macOS: return ViewerTarget.macDefaultPort
        case .windows: return ViewerTarget.defaultPort
        default: return nil
        }
    }

    public var displayName: String {
        switch self {
        case .macOS: return "macOS"
        case .windows: return "Windows"
        case .linux: return "Linux"
        case .iOS: return "iOS"
        case .android: return "Android"
        case let .other(s): return s.isEmpty ? "Unknown" : s
        }
    }
}

/// Whether Tailscale currently has a direct peer-to-peer path or is routing via a DERP relay.
public enum TailscaleConnectionKind: Equatable, Sendable {
    case direct(endpoint: String)
    case relay(derp: String)
    case unknown

    public var isDirect: Bool {
        if case .direct = self { return true }
        return false
    }

    public var isRelayed: Bool {
        if case .relay = self { return true }
        return false
    }

    public var shortLabel: String {
        switch self {
        case .direct: return "direct"
        case let .relay(d): return d.isEmpty ? "relay" : "relay (\(d))"
        case .unknown: return ""
        }
    }
}

/// One node in a Tailscale tailnet (`Self` or an entry in `Peer`).
public struct TailscaleNode: Equatable, Sendable {
    public var id: String
    public var hostName: String
    /// MagicDNS FQDN with any trailing dot removed (e.g. `"gaming-pc.tail12345.ts.net"`).
    public var dnsName: String?
    public var os: TailscaleOS
    public var tailscaleIPs: [String]
    public var online: Bool
    public var active: Bool
    public var curAddr: String?
    public var relay: String?
    public var lastSeen: String?
    public var tags: [String]

    public init(id: String, hostName: String, dnsName: String?, os: TailscaleOS, tailscaleIPs: [String],
                online: Bool, active: Bool = false, curAddr: String? = nil, relay: String? = nil,
                lastSeen: String? = nil, tags: [String] = []) {
        self.id = id
        self.hostName = hostName
        self.dnsName = dnsName
        self.os = os
        self.tailscaleIPs = tailscaleIPs
        self.online = online
        self.active = active
        self.curAddr = curAddr
        self.relay = relay
        self.lastSeen = lastSeen
        self.tags = tags
    }

    /// First Tailscale IPv4 address (preferring 100.64.0.0/10).
    public var ipv4: String? {
        tailscaleIPs.first(where: { Tailscale.isTailscaleIPv4($0) })
            ?? tailscaleIPs.first(where: { !$0.contains(":") && !$0.isEmpty })
    }

    /// First Tailscale IPv6 address (preferring fd7a:115c:a1e0::/48).
    public var ipv6: String? {
        tailscaleIPs.first(where: { Tailscale.isTailscaleIPv6($0) })
            ?? tailscaleIPs.first(where: { $0.contains(":") })
    }

    /// First DNS label of `dnsName` (e.g. `"gaming-pc"` from `"gaming-pc.tail12345.ts.net"`).
    public var shortDNSName: String? {
        guard let d = dnsName, !d.isEmpty else { return nil }
        return d.split(separator: ".", maxSplits: 1).first.map(String.init)
    }

    /// Safe human-readable name for UI/CLI display.
    public var displayName: String {
        if !hostName.isEmpty { return hostName }
        if let s = shortDNSName, !s.isEmpty { return s }
        if let ip = ipv4 { return ip }
        return id
    }

    /// Current path classification: direct endpoint vs DERP relay vs unknown.
    public var connectionKind: TailscaleConnectionKind {
        if let cur = curAddr, !cur.isEmpty { return .direct(endpoint: cur) }
        if let r = relay, !r.isEmpty { return .relay(derp: r) }
        return .unknown
    }

    /// Best stable address to show and store for this node: MagicDNS name when enabled and
    /// present, otherwise Tailscale IPv4, else IPv6, else DNS name.
    public func preferredAddress(magicDNSEnabled: Bool) -> String? {
        if magicDNSEnabled, let d = dnsName, !d.isEmpty { return d }
        return ipv4 ?? ipv6 ?? dnsName
    }

    /// Default Glide target (`host:port`) for connecting to this node as a host.
    public func hostTarget(magicDNSEnabled: Bool, port: UInt16? = nil) -> ViewerTarget? {
        guard let host = preferredAddress(magicDNSEnabled: magicDNSEnabled), !host.isEmpty else { return nil }
        let p = port ?? os.defaultHostPort ?? ViewerTarget.defaultPort
        return ViewerTarget(host: host, port: p)
    }

    /// IP extracted from `curAddr` (e.g. `"192.168.1.20:41641"` -> `"192.168.1.20"`), if any.
    public var currentEndpointIP: String? {
        guard let cur = curAddr, !cur.isEmpty else { return nil }
        return ViewerTarget.parse(cur, defaultPort: 0)?.host
    }

    /// Whether `query` matches this node's hostname, MagicDNS name, short DNS name, or any
    /// Tailscale IP (exact match, case-insensitive, trailing dots ignored).
    public func matchesExactHost(_ rawHost: String) -> Bool {
        let q = Tailscale.normalizeHost(rawHost)
        guard !q.isEmpty else { return false }
        if tailscaleIPs.contains(where: { $0.lowercased() == q }) { return true }
        if let d = dnsName, d.lowercased() == q { return true }
        if let s = shortDNSName, s.lowercased() == q { return true }
        if !hostName.isEmpty && hostName.lowercased() == q { return true }
        // Match `<name>.local` against `<name>` (mDNS hostnames often share the Tailscale name).
        if q.hasSuffix(".local") {
            let bare = String(q.dropLast(".local".count))
            if !bare.isEmpty {
                if let s = shortDNSName, s.lowercased() == bare { return true }
                if !hostName.isEmpty && hostName.lowercased() == bare { return true }
            }
        }
        return false
    }

    /// Whether `filter` matches this node for UI search.
    public func matchesFilter(_ filter: String) -> Bool {
        let f = filter.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if f.isEmpty { return true }
        if "tailscale".contains(f) { return true }
        if displayName.lowercased().contains(f) { return true }
        if hostName.lowercased().contains(f) { return true }
        if dnsName?.lowercased().contains(f) == true { return true }
        if os.displayName.lowercased().contains(f) { return true }
        if tailscaleIPs.contains(where: { $0.lowercased().contains(f) }) { return true }
        if tags.contains(where: { $0.lowercased().contains(f) }) { return true }
        return false
    }
}

/// Parsed snapshot from `tailscale status --json`.
public struct TailscaleStatus: Equatable, Sendable {
    public var backendState: TailscaleBackendState
    public var magicDNSSuffix: String?
    public var magicDNSEnabled: Bool
    public var tailnetName: String?
    public var selfNode: TailscaleNode?
    public var peers: [TailscaleNode]

    public init(backendState: TailscaleBackendState, magicDNSSuffix: String? = nil, magicDNSEnabled: Bool = false,
                tailnetName: String? = nil, selfNode: TailscaleNode? = nil, peers: [TailscaleNode] = []) {
        self.backendState = backendState
        self.magicDNSSuffix = magicDNSSuffix
        self.magicDNSEnabled = magicDNSEnabled
        self.tailnetName = tailnetName
        self.selfNode = selfNode
        self.peers = peers
    }

    public var isRunning: Bool { backendState.isRunning && selfNode != nil }

    /// Primary Tailscale address of this machine (MagicDNS name when enabled, else IPv4, else IPv6).
    public var selfPreferredAddress: String? {
        selfNode?.preferredAddress(magicDNSEnabled: magicDNSEnabled)
    }

    /// Ordered display addresses for this machine: MagicDNS name first (if enabled), then
    /// Tailscale IPv4, then Tailscale IPv6 (when no IPv4 is assigned).
    public var selfDisplayAddresses: [(address: String, label: String)] {
        guard isRunning, let me = selfNode else { return [] }
        var out: [(String, String)] = []
        if magicDNSEnabled, let dns = me.dnsName, !dns.isEmpty {
            out.append((dns, "Tailscale MagicDNS"))
        }
        if let v4 = me.ipv4, !out.contains(where: { $0.0.lowercased() == v4.lowercased() }) {
            out.append((v4, "Tailscale"))
        } else if out.isEmpty, let v6 = me.ipv6 {
            out.append((v6, "Tailscale IPv6"))
        }
        return out
    }

    /// Peers filtered and ranked: online before offline, direct before relay before unknown,
    /// then alphabetically by display name.
    public func rankedPeers(os: TailscaleOS? = nil, includeOffline: Bool = true, filter: String = "") -> [TailscaleNode] {
        let matching = peers.filter { p in
            if let os, p.os != os { return false }
            if !includeOffline && !p.online { return false }
            return p.matchesFilter(filter)
        }
        return matching.sorted { a, b in
            if a.online != b.online { return a.online }
            let pa = Self.pathRank(a), pb = Self.pathRank(b)
            if pa != pb { return pa < pb }
            let na = a.displayName.lowercased(), nb = b.displayName.lowercased()
            if na != nb { return na < nb }
            return a.id < b.id
        }
    }

    private static func pathRank(_ n: TailscaleNode) -> Int {
        switch n.connectionKind {
        case .direct: return 0
        case .relay: return n.active ? 1 : 2
        case .unknown: return 3
        }
    }

    /// Finds the best matching peer for a host string (name, MagicDNS FQDN, Tailscale IP, or
    /// LAN IP matching the peer's active `CurAddr`). Prefers online peers.
    public func findPeer(matching rawHost: String, matchCurAddr: Bool = false) -> TailscaleNode? {
        let host = Tailscale.normalizeHost(rawHost)
        guard !host.isEmpty else { return nil }
        let ordered = rankedPeers(os: nil, includeOffline: true)
        if let exact = ordered.first(where: { $0.matchesExactHost(host) }) {
            return exact
        }
        if matchCurAddr {
            return ordered.first(where: { $0.online && $0.currentEndpointIP?.lowercased() == host })
        }
        return nil
    }
}

/// Result of probing local Tailscale availability (never throws; graceful fallback).
public enum TailscaleProbe: Equatable, Sendable {
    case notInstalled
    case notRunning(state: TailscaleBackendState, detail: String?)
    case running(TailscaleStatus)

    public var status: TailscaleStatus? {
        if case let .running(s) = self { return s }
        return nil
    }

    public var isRunning: Bool { status != nil }
}

/// Tailscale-first resolution result for dialing a target.
public struct TailscaleResolution: Equatable, Sendable {
    /// Canonical target for display and key pinning (never changes silently to an unrelated IP).
    public var canonicalTarget: ViewerTarget
    /// Ordered dial candidates: Tailscale IP/DNS first when available and online, falling back
    /// to the original target seamlessly.
    public var candidates: [ViewerTarget]
    /// Matched Tailscale peer, if any.
    public var peer: TailscaleNode?
    /// True when the first dial candidate uses Tailscale.
    public var usesTailscaleFirst: Bool

    public init(canonicalTarget: ViewerTarget, candidates: [ViewerTarget], peer: TailscaleNode? = nil, usesTailscaleFirst: Bool = false) {
        self.canonicalTarget = canonicalTarget
        self.candidates = candidates
        self.peer = peer
        self.usesTailscaleFirst = usesTailscaleFirst
    }
}

/// Tailscale utilities: JSON parsing, IP/hostname classification, CLI discovery, and
/// Tailscale-first address resolution.
public enum Tailscale {
    /// Standard macOS CLI install paths (Standalone app, App Store app, Homebrew, `/usr/local/bin`).
    public static let macStandardPaths = [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/usr/bin/tailscale",
    ]

    /// Strips control/bidi characters and trims whitespace (untrusted peer names from the tailnet).
    public static func cleanDisplay(_ raw: String) -> String {
        let stripped = raw.unicodeScalars.filter { s in
            let v = s.value
            if v < 0x20 || v == 0x7F || (v >= 0x80 && v <= 0x9F) { return false }
            // Bidi overrides/isolates (same hygiene as CloudText.clean).
            if (v >= 0x202A && v <= 0x202E) || (v >= 0x2066 && v <= 0x2069) || v == 0x200E || v == 0x200F || v == 0x061C {
                return false
            }
            return true
        }
        return String(String.UnicodeScalarView(stripped)).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Normalizes a hostname/IP for matching (trimmed, lowercased, trailing dots removed).
    public static func normalizeHost(_ raw: String) -> String {
        var s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.hasPrefix("["), s.hasSuffix("]") {
            s = String(s.dropFirst().dropLast())
        }
        while s.hasSuffix(".") { s.removeLast() }
        return s.lowercased()
    }

    /// Lowercased IP with surrounding brackets and any `%zone` suffix removed
    /// (`"[fd7a::1%utun4]"` -> `"fd7a::1"`).
    static func bareIP(_ raw: String) -> String {
        var s = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if s.hasPrefix("["), s.hasSuffix("]") { s = String(s.dropFirst().dropLast()) }
        if let pct = s.firstIndex(of: "%") { s = String(s[..<pct]) }
        return s
    }

    /// True if `addr` is an IPv4 address in Tailscale's CGNAT range (`100.64.0.0/10`).
    public static func isTailscaleIPv4(_ addr: String) -> Bool {
        let s = addr.trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = s.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4 else { return false }
        let octets = parts.compactMap { UInt8($0) }
        guard octets.count == 4 else { return false }
        return octets[0] == 100 && (octets[1] & 0xC0) == 64
    }

    /// True if `addr` is an IPv6 address in Tailscale's ULA prefix (`fd7a:115c:a1e0::/48`).
    public static func isTailscaleIPv6(_ addr: String) -> Bool {
        let s = bareIP(addr)
        var in6 = in6_addr()
        guard inet_pton(AF_INET6, s, &in6) == 1 else { return false }
        return withUnsafeBytes(of: in6) { raw in
            raw.count >= 6 && raw[0] == 0xFD && raw[1] == 0x7A && raw[2] == 0x11 && raw[3] == 0x5C && raw[4] == 0xA1 && raw[5] == 0xE0
        }
    }

    /// True if `addr` is a Tailscale IPv4, Tailscale IPv6, or `.ts.net` MagicDNS hostname.
    public static func isTailscaleAddress(_ addr: String) -> Bool {
        let host = normalizeHost(addr)
        if isTailscaleIPv4(host) || isTailscaleIPv6(host) { return true }
        return host.hasSuffix(".ts.net") && host.count > ".ts.net".count
    }

    /// True if an inbound remote IP is allowed under `--tailscale-only` / `bindOnly: true`:
    /// Tailscale IPv4 (`100.64.0.0/10`), Tailscale IPv6 (`fd7a:115c:a1e0::/48`), or an
    /// IPv4-mapped IPv6 form (`::ffff:100.x.y.z`).
    public static func isTailscalePeerIP(_ rawIP: String) -> Bool {
        let s = bareIP(rawIP)
        if s.hasPrefix("::ffff:") {
            return isTailscaleIPv4(String(s.dropFirst("::ffff:".count)))
        }
        return isTailscaleIPv4(s) || isTailscaleIPv6(s)
    }

    // MARK: JSON parsing (`tailscale status --json`)

    private struct RawStatus: Decodable {
        var BackendState: String?
        var MagicDNSSuffix: String?
        var CurrentTailnet: RawTailnet?
        var SelfNode: RawNode?
        var Peer: [String: RawNode]?

        enum CodingKeys: String, CodingKey {
            case BackendState, MagicDNSSuffix, CurrentTailnet, Peer
            case SelfNode = "Self"
        }
    }

    private struct RawTailnet: Decodable {
        var Name: String?
        var MagicDNSSuffix: String?
        var MagicDNSEnabled: Bool?
    }

    private struct RawNode: Decodable {
        var ID: String?
        var HostName: String?
        var DNSName: String?
        var OS: String?
        var TailscaleIPs: [String]?
        var Online: Bool?
        var Active: Bool?
        var CurAddr: String?
        var Relay: String?
        var LastSeen: String?
        var Tags: [String]?
    }

    /// Parses the JSON output of `tailscale status --json`. Returns nil on invalid JSON.
    public static func parseStatusJSON(_ data: Data) -> TailscaleStatus? {
        guard let raw = try? JSONDecoder().decode(RawStatus.self, from: data) else { return nil }
        let state = TailscaleBackendState(raw: raw.BackendState ?? "")
        let suffix = cleanDNSName(raw.CurrentTailnet?.MagicDNSSuffix ?? raw.MagicDNSSuffix)
        let tailnetName = raw.CurrentTailnet?.Name.map(cleanDisplay).flatMap { $0.isEmpty ? nil : $0 }
        let selfNode = raw.SelfNode.map { convertNode($0, fallbackID: "self") }
        // MagicDNSEnabled defaults to true when a MagicDNS suffix is present and the field is
        // omitted (older tailscale CLI versions), false when explicitly false or no suffix exists.
        let magicDNSEnabled = raw.CurrentTailnet?.MagicDNSEnabled ?? (suffix != nil && selfNode?.dnsName != nil)
        let peers: [TailscaleNode] = (raw.Peer ?? [:]).map { key, node in
            convertNode(node, fallbackID: key)
        }
        return TailscaleStatus(
            backendState: state,
            magicDNSSuffix: suffix,
            magicDNSEnabled: magicDNSEnabled,
            tailnetName: tailnetName,
            selfNode: selfNode,
            peers: peers
        )
    }

    private static func cleanDNSName(_ raw: String?) -> String? {
        guard var s = raw.map(cleanDisplay), !s.isEmpty else { return nil }
        while s.hasSuffix(".") { s.removeLast() }
        return s.isEmpty ? nil : s
    }

    private static func convertNode(_ r: RawNode, fallbackID: String) -> TailscaleNode {
        let ips = (r.TailscaleIPs ?? []).map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
        let cur = r.CurAddr.map(cleanDisplay).flatMap { $0.isEmpty ? nil : $0 }
        let rel = r.Relay.map(cleanDisplay).flatMap { $0.isEmpty ? nil : $0 }
        let tags = (r.Tags ?? []).map(cleanDisplay).filter { !$0.isEmpty }
        let lastSeen = r.LastSeen.map(cleanDisplay).flatMap { s -> String? in
            if s.isEmpty || s.hasPrefix("0001-01-01") { return nil }
            return s
        }
        return TailscaleNode(
            id: cleanDisplay(r.ID ?? fallbackID),
            hostName: cleanDisplay(r.HostName ?? ""),
            dnsName: cleanDNSName(r.DNSName),
            os: TailscaleOS(raw: r.OS ?? ""),
            tailscaleIPs: ips,
            online: r.Online ?? false,
            active: r.Active ?? false,
            curAddr: cur,
            relay: rel,
            lastSeen: lastSeen,
            tags: tags
        )
    }

    // MARK: CLI discovery & probing

    /// Candidate paths to search for the `tailscale` executable (pure helper, unit-tested).
    public static func candidateCLIPaths(env: [String: String] = ProcessInfo.processInfo.environment) -> [String] {
        var paths: [String] = []
        if let override = env["GLIDE_TAILSCALE_CLI"]?.trimmingCharacters(in: .whitespacesAndNewlines), !override.isEmpty {
            paths.append(override)
        }
        paths.append(contentsOf: macStandardPaths)
        if let pathEnv = env["PATH"] {
            for dir in pathEnv.split(separator: ":") {
                let candidate = String(dir).trimmingCharacters(in: .whitespaces)
                if candidate.isEmpty { continue }
                let full = (candidate as NSString).appendingPathComponent("tailscale")
                if !paths.contains(full) { paths.append(full) }
            }
        }
        return paths
    }

    /// Finds the first executable `tailscale` binary on disk, or nil if Tailscale is not installed.
    public static func findCLI(
        env: [String: String] = ProcessInfo.processInfo.environment,
        isExecutable: (String) -> Bool = { FileManager.default.isExecutableFile(atPath: $0) }
    ) -> String? {
        candidateCLIPaths(env: env).first(where: isExecutable)
    }

    /// Queries the local Tailscale daemon (`tailscale status --json`) with a short timeout.
    /// Never throws; returns `.notInstalled` or `.notRunning` on any failure.
    public static func probe(
        timeout: TimeInterval = 2.5,
        env: [String: String] = ProcessInfo.processInfo.environment
    ) -> TailscaleProbe {
        guard let cli = findCLI(env: env) else { return .notInstalled }
        guard let (code, stdout, stderr) = runCLI(cli, args: ["status", "--json"], timeout: timeout) else {
            return .notRunning(state: .noState, detail: "tailscale status timed out")
        }
        if let st = parseStatusJSON(stdout) {
            return st.isRunning ? .running(st) : .notRunning(state: st.backendState, detail: st.backendState.label)
        }
        let errText = cleanDisplay(String(decoding: stderr.isEmpty ? stdout : stderr, as: UTF8.self))
        if code != 0 {
            let state: TailscaleBackendState = errText.lowercased().contains("logged out") ? .needsLogin : .stopped
            return .notRunning(state: state, detail: errText.isEmpty ? "exit \(code)" : errText)
        }
        return .notRunning(state: .noState, detail: errText.isEmpty ? "invalid tailscale status output" : errText)
    }

    /// Runs a CLI binary with a hard timeout, returning `(exitCode, stdout, stderr)` or nil on timeout/launch error.
    private static func runCLI(_ executable: String, args: [String], timeout: TimeInterval) -> (Int32, Data, Data)? {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: executable)
        p.arguments = args
        let outPipe = Pipe(), errPipe = Pipe()
        p.standardOutput = outPipe
        p.standardError = errPipe
        p.standardInput = FileHandle.nullDevice
        do { try p.run() } catch { return nil }

        let done = DispatchSemaphore(value: 0)
        var outData = Data(), errData = Data()
        let group = DispatchGroup()
        group.enter()
        DispatchQueue.global(qos: .utility).async {
            outData = outPipe.fileHandleForReading.readDataToEndOfFile()
            group.leave()
        }
        group.enter()
        DispatchQueue.global(qos: .utility).async {
            errData = errPipe.fileHandleForReading.readDataToEndOfFile()
            group.leave()
        }
        DispatchQueue.global(qos: .utility).async {
            p.waitUntilExit()
            group.wait()
            done.signal()
        }
        if done.wait(timeout: .now() + timeout) == .timedOut {
            p.terminate()
            return nil
        }
        return (p.terminationStatus, outData, errData)
    }

    // MARK: Tailscale-first address resolution & display merging

    /// Merges Tailscale addresses (preferred first when `preferTailscale` is true) with LAN
    /// addresses, removing duplicate Tailscale CGNAT IPs that `getifaddrs` also reports on `utun*`.
    public static func orderedLocalAddresses(
        tailscale: TailscaleStatus?,
        lan: [(address: String, interface: String)],
        preferTailscale: Bool = true
    ) -> [(address: String, interface: String)] {
        var out: [(String, String)] = []
        var seen = Set<String>()
        func appendUnique(_ address: String, _ label: String) {
            let k = address.lowercased()
            guard !k.isEmpty, seen.insert(k).inserted else { return }
            out.append((address, label))
        }
        let tsAddrs = (tailscale?.isRunning == true) ? (tailscale?.selfDisplayAddresses ?? []) : []
        if preferTailscale {
            for (addr, label) in tsAddrs { appendUnique(addr, label) }
        }
        for (addr, iface) in lan {
            // If Tailscale is already listed above, skip raw utun 100.x duplicates; otherwise keep.
            if preferTailscale && !tsAddrs.isEmpty && isTailscaleIPv4(addr) { continue }
            appendUnique(addr, iface)
        }
        if !preferTailscale {
            for (addr, label) in tsAddrs { appendUnique(addr, label) }
        }
        return out
    }

    /// Resolves a dial target (`ViewerTarget`) using Tailscale-first ordering when enabled and
    /// Tailscale is running.
    ///
    /// - When `preferTailscale` is true and `target.host` matches a discovered Tailscale peer
    ///   (by MagicDNS name, short hostname, `.local` hostname, Tailscale IP, or active `CurAddr`
    ///   LAN IP):
    ///   - Online peer: tries Tailscale IPv4 first (no DNS delay), then MagicDNS name / IPv6,
    ///     falling back to the original target seamlessly.
    ///   - Offline peer whose original target is a non-Tailscale address (e.g. LAN): tries the
    ///     configured address first, then Tailscale as fallback.
    ///   - Offline peer whose original target IS a Tailscale short name / MagicDNS name: tries
    ///     Tailscale IPv4 / MagicDNS / original target.
    /// - When `preferTailscale` is false or Tailscale is unavailable: returns `[target]` unchanged.
    public static func resolveDial(
        target: ViewerTarget,
        status: TailscaleStatus?,
        preferTailscale: Bool = true
    ) -> TailscaleResolution {
        guard preferTailscale, let status, status.isRunning else {
            return TailscaleResolution(canonicalTarget: target, candidates: [target], peer: nil, usesTailscaleFirst: false)
        }
        let peer = status.findPeer(matching: target.host, matchCurAddr: true)
        guard let peer else {
            return TailscaleResolution(
                canonicalTarget: target,
                candidates: [target],
                peer: nil,
                usesTailscaleFirst: isTailscaleAddress(target.host)
            )
        }

        var tsCandidates: [ViewerTarget] = []
        if let v4 = peer.ipv4 { tsCandidates.append(ViewerTarget(host: v4, port: target.port)) }
        if status.magicDNSEnabled, let dns = peer.dnsName { tsCandidates.append(ViewerTarget(host: dns, port: target.port)) }
        if let v6 = peer.ipv6 { tsCandidates.append(ViewerTarget(host: v6, port: target.port)) }

        var ordered: [ViewerTarget] = []
        var seen = Set<String>()
        func add(_ t: ViewerTarget) {
            if seen.insert(t.pinKey).inserted { ordered.append(t) }
        }

        let targetIsTailscale = isTailscaleAddress(target.host) || peer.matchesExactHost(target.host) && !target.host.lowercased().hasSuffix(".local")
        if peer.online || targetIsTailscale {
            for t in tsCandidates { add(t) }
            add(target)
            let firstIsTS = ordered.first.map { isTailscaleAddress($0.host) } ?? false
            return TailscaleResolution(canonicalTarget: target, candidates: ordered, peer: peer, usesTailscaleFirst: firstIsTS)
        } else {
            // Peer is offline on Tailscale and user configured a LAN/mDNS address: try LAN first.
            add(target)
            for t in tsCandidates { add(t) }
            return TailscaleResolution(canonicalTarget: target, candidates: ordered, peer: peer, usesTailscaleFirst: false)
        }
    }

    /// Formats a concise multi-line status report for `--tailscale-status` / `--tailscale`.
    public static func formatStatusReport(
        probe: TailscaleProbe,
        preferOS: TailscaleOS? = nil,
        defaultPort: UInt16? = nil,
        pinnedCheck: ((ViewerTarget) -> Bool)? = nil
    ) -> String {
        switch probe {
        case .notInstalled:
            return "Tailscale: not installed (using LAN / manual addresses).\nInstall Tailscale from https://tailscale.com/download for automatic peer discovery and encrypted cross-network connections.\n"
        case let .notRunning(state, detail):
            let extra = detail.map { " (\($0))" } ?? ""
            return "Tailscale: \(state.label)\(extra) — using LAN / manual addresses.\n"
        case let .running(st):
            var lines: [String] = []
            if let me = st.selfNode {
                let addr = st.selfPreferredAddress ?? me.displayName
                var meLine = "Tailscale: connected as \(addr)"
                if let v4 = me.ipv4, v4 != addr { meLine += " (\(v4))" }
                if let tn = st.tailnetName { meLine += " · tailnet \(tn)" }
                lines.append(meLine)
            }
            let peers = st.rankedPeers(os: preferOS, includeOffline: true)
            let heading = preferOS.map { "\($0.displayName) peers" } ?? "Peers"
            if peers.isEmpty {
                lines.append("\(heading): none found on this tailnet.")
            } else {
                lines.append("\(heading) (\(peers.filter(\.online).count) online / \(peers.count) total):")
                for p in peers {
                    let state = p.online ? "online" : "offline"
                    let path = p.online ? p.connectionKind.shortLabel : ""
                    let addr = p.preferredAddress(magicDNSEnabled: st.magicDNSEnabled) ?? "?"
                    let ipNote = (p.ipv4 != nil && p.ipv4 != addr) ? " (\(p.ipv4!))" : ""
                    let port = defaultPort ?? p.os.defaultHostPort ?? ViewerTarget.defaultPort
                    let target = ViewerTarget(host: addr, port: port)
                    let pairedNote = pinnedCheck?(target) == true ? ", paired" : ""
                    var meta = [p.os.displayName, state]
                    if !path.isEmpty { meta.append(path) }
                    lines.append("  \(p.displayName)  —  \(addr)\(ipNote)  [\(meta.joined(separator: ", "))\(pairedNote)]")
                }
            }
            return lines.joined(separator: "\n") + "\n"
        }
    }
}

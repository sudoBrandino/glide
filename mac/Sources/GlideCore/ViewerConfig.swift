import CryptoKit
import Foundation

// The Mac viewer's (glide-viewer, docs/WINDOWS_HOST.md) persistent state, UI-free and unit-tested
// by glide-selftest: connection targets and their pin keys, viewer.json, and the identity key file.

/// A host to dial: `HOST[:PORT]`, IPv6 in brackets when a port is given (`[fe80::1]:7421`).
public struct ViewerTarget: Equatable, Hashable, Sendable {
    /// Host name or address, without brackets.
    public var host: String
    public var port: UInt16
    /// Was there a port in the address? One without is looked for on every system's port (`PortRace`), and
    /// its `port` is only part of the pin's key. Two targets are equal without this.
    public var portGiven = true

    public static func == (a: ViewerTarget, b: ViewerTarget) -> Bool { a.host == b.host && a.port == b.port }
    public func hash(into h: inout Hasher) { h.combine(host); h.combine(port) }

    /// The Windows host's default port (docs/WINDOWS_HOST.md "Ports").
    public static let defaultPort: UInt16 = 7421
    /// A Mac host's default port (PROTOCOL.md conventions).
    public static let macDefaultPort: UInt16 = 7420
    /// A Linux host's default port (docs/LINUX_HOST.md).
    public static let linuxDefaultPort: UInt16 = 7422

    public init(host: String, port: UInt16) { self.host = host; self.port = port }

    /// The default port for a saved connection's `platform`.
    public static func standardPort(platform: String?) -> UInt16 {
        platform?.lowercased() == "mac" ? macDefaultPort : defaultPort
    }

    /// The port that a computer of this kind listens on.
    public static func standardPort(_ type: HostType) -> UInt16 {
        switch type {
        case .mac: return macDefaultPort
        case .linux: return linuxDefaultPort
        case .windows, .unknown: return defaultPort
        }
    }

    /// A target whose address has no port.
    public init(host: String, assumedPort: UInt16) { self.host = host; port = assumedPort; portGiven = false }

    /// Where to dial a paired computer: an address without a port gets the one it was found on.
    public func dialed(_ found: UInt16?) -> ViewerTarget { portGiven ? self : ViewerTarget(host: host, port: found ?? port) }

    /// The address as it was typed: without a port that wasn't.
    public var typed: String { portGiven ? display : host.contains(":") ? "[\(host)]" : host }

    /// Parses `HOST`, `HOST:PORT`, `[V6]`, `[V6]:PORT` or a bare IPv6 address (several colons,
    /// no port; same rule as the Windows viewer's `net::parse_addr`). nil for an empty host or a
    /// bad port.
    public static func parse(_ raw: String, defaultPort: UInt16 = ViewerTarget.defaultPort) -> ViewerTarget? {
        let s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !s.isEmpty else { return nil }
        if s.hasPrefix("[") {
            guard let close = s.firstIndex(of: "]") else { return nil }
            let host = String(s[s.index(after: s.startIndex) ..< close])
            guard !host.isEmpty else { return nil }
            let rest = s[s.index(after: close)...]
            if rest.isEmpty { return ViewerTarget(host: host, assumedPort: defaultPort) }
            guard rest.hasPrefix(":"), let p = UInt16(String(rest.dropFirst())), p != 0 else { return nil }
            return ViewerTarget(host: host, port: p)
        }
        let colons = s.filter { $0 == ":" }.count
        if colons == 0 { return ViewerTarget(host: s, assumedPort: defaultPort) }
        if colons > 1 { return ViewerTarget(host: s, assumedPort: defaultPort) }  // bare IPv6
        guard let i = s.firstIndex(of: ":") else { return nil }
        let host = String(s[..<i]), portText = String(s[s.index(after: i)...])
        guard !host.isEmpty, let p = UInt16(portText), p != 0 else { return nil }
        return ViewerTarget(host: host, port: p)
    }

    /// `host:port` (IPv6 in brackets), as typed.
    public var display: String { host.contains(":") ? "[\(host)]:\(port)" : "\(host):\(port)" }

    /// Key of `pinnedHosts` in viewer.json: `display`, lowercase (PROTOCOL.md §2.3).
    public var pinKey: String { display.lowercased() }
}

/// One saved connection (docs/WINDOWS_HOST.md "Saved connections"; same fields as the Windows
/// viewer's connection list). Decoding is tolerant of missing fields, not of wrong types.
public struct SavedConnection: Codable, Equatable, Sendable {
    public var id: String
    public var name: String
    /// "windows" or "mac": decides the pin's key of an address without a port. "windows" is
    /// also what a computer gets that was only typed in: `kind` says what it is.
    public var platform: String
    /// What the computer said it is, in its last session (PROTOCOL.md §3.8). nil: it never did.
    public var system: HostType?
    /// `HOST[:PORT]` in one string.
    public var address: String
    public var group: String?
    public var favorite: Bool
    /// ISO 8601 UTC time of the last successful session.
    public var lastConnected: String?
    /// The pin's key of the address it had before, until a computer has answered at the new one (`Pins`).
    public internal(set) var movedFrom: String?

    public init(id: String = UUID().uuidString, name: String, platform: String = "windows", address: String,
                group: String? = nil, favorite: Bool = false, lastConnected: String? = nil, system: HostType? = nil) {
        self.id = id; self.name = name; self.platform = platform; self.address = address; self.system = system
        self.group = group; self.favorite = favorite; self.lastConnected = lastConnected
    }

    enum CodingKeys: String, CodingKey {
        case id, name, platform, system, address, group, favorite, lastConnected, movedFrom
        /// Early drafts kept the port separately; folded into `address` when read.
        case port
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let decodedID = try c.decodeIfPresent(String.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        platform = try c.decodeIfPresent(String.self, forKey: .platform) ?? "windows"
        system = try c.decodeIfPresent(String.self, forKey: .system).map { HostType(name: $0) }
        var addr = try c.decodeIfPresent(String.self, forKey: .address) ?? ""
        // (Parsed with default port 0, an address without an explicit port has port 0.)
        if let port = try c.decodeIfPresent(UInt16.self, forKey: .port), port != 0,
           let t = ViewerTarget.parse(addr, defaultPort: 0), t.port == 0 {
            addr = ViewerTarget(host: t.host, port: port).display
        }
        address = addr
        // An entry written without an id gets one derived from its contents, so every read of the
        // file gives it the same id (a random one would change between loading the list and the
        // read-modify-write that removes or updates the entry).
        id = decodedID ?? SavedConnection.derivedID(name: name, platform: platform, address: addr)
        group = try c.decodeIfPresent(String.self, forKey: .group)
        favorite = try c.decodeIfPresent(Bool.self, forKey: .favorite) ?? false
        lastConnected = try c.decodeIfPresent(String.self, forKey: .lastConnected)
        movedFrom = try c.decodeIfPresent(String.self, forKey: .movedFrom)
    }

    /// A stable UUID-shaped id from an entry's contents (for entries saved without one).
    public static func derivedID(name: String, platform: String, address: String) -> String {
        let d = Array(SHA256.hash(data: Data("glide-viewer connection\u{0}\(name)\u{0}\(platform)\u{0}\(address)".utf8)))
        let hex = d.prefix(16).map { String(format: "%02X", $0) }.joined()
        let parts = [hex.prefix(8), hex.dropFirst(8).prefix(4), hex.dropFirst(12).prefix(4), hex.dropFirst(16).prefix(4), hex.dropFirst(20).prefix(12)]
        return parts.map { String($0) }.joined(separator: "-")
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(name, forKey: .name)
        try c.encode(platform, forKey: .platform)
        try c.encodeIfPresent(system?.name, forKey: .system)
        try c.encode(address, forKey: .address)
        try c.encodeIfPresent(group, forKey: .group)
        try c.encode(favorite, forKey: .favorite)
        try c.encodeIfPresent(lastConnected, forKey: .lastConnected)
        try c.encodeIfPresent(movedFrom, forKey: .movedFrom)
    }

    /// What kind of computer it is, as far as this Mac knows. One that was connected to and never said
    /// is a Windows PC with Glide 0.9.5 or older; one that was only typed in can be anything.
    public var kind: HostType {
        if let system { return system }
        let p = HostType(name: platform)
        return p == .windows && lastConnected == nil ? .unknown : p
    }

    /// The target to dial, with the platform's default port.
    public var target: ViewerTarget? { ViewerTarget.parse(address, defaultPort: ViewerTarget.standardPort(platform: platform)) }
}

/// A pinned host key: viewer.json `pinnedHosts[target]`.
public struct PinnedHostEntry: Codable, Equatable, Sendable {
    /// X25519 static public key, 64 hex chars.
    public var key: String
    /// The host's name (ServerHello), for display.
    public var name: String
    /// When it was paired (ISO 8601 UTC).
    public var paired: String
    /// The link of the server through which it can be reached from anywhere, as it said itself.
    public var away: String?
    /// Its names on the local network, for when its address changes (`FindAgain`).
    public var networkNames: [String]?
    /// Where it was found the last time when the saved address wasn't its own: tried first.
    public var foundAt: String?
    /// The port it answered on, for an address without one (`PortRace`). nil (paired before 1.0): the one in
    /// the pin's key.
    public var port: UInt16?
    /// The iPad's explicit choice follows the pairing across addresses and is forgotten with it.
    public var ipadDisplay: IPadDisplayChoice?

    public init(key: String, name: String, paired: String) { self.key = key; self.name = CloudText.deviceName(name); self.paired = paired }

    enum CodingKeys: String, CodingKey { case key, name, paired, networkNames, foundAt, away, port, ipadDisplay }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decode(String.self, forKey: .key)
        // Versions up to 0.9.5 saved it as it came.
        name = CloudText.deviceName(try c.decodeIfPresent(String.self, forKey: .name) ?? "")
        paired = try c.decodeIfPresent(String.self, forKey: .paired) ?? ""
        away = try c.decodeIfPresent(String.self, forKey: .away)
        networkNames = try c.decodeIfPresent([String].self, forKey: .networkNames)
        foundAt = try c.decodeIfPresent(String.self, forKey: .foundAt)
        port = try c.decodeIfPresent(UInt16.self, forKey: .port)
        ipadDisplay = try c.decodeIfPresent(IPadDisplayChoice.self, forKey: .ipadDisplay)
    }

    public var keyData: Data? {
        guard key.count == 64, let d = Data(hex: key), d.count == 32 else { return nil }
        return d
    }
}

/// `~/Library/Application Support/Glide/viewer.json`.
public struct ViewerConfig: Codable, Equatable, Sendable, ConfigKeys, IdentityConfig {
    public static var knownKeys: Set<String> { keys(CodingKeys.self) }

    public var connections: [SavedConnection]
    /// Keyed by `ViewerTarget.pinKey`.
    public var pinnedHosts: [String: PinnedHostEntry] {
        didSet { if !identityKeys.isEmpty { identityKeys.keep(pairedKeys) } }
    }
    package var identityKeys = IdentityKeys()
    /// Command → Control, Control → Windows, Option → Alt (docs/WINDOWS_HOST.md "Keyboard mapping").
    public var remapModifiers: Bool
    /// Open session windows in full screen (Settings; `--fullscreen` forces it for one run).
    public var startFullScreen: Bool
    /// Prefer Tailscale peer addresses when connecting (docs/TAILSCALE.md; default true).
    public var preferTailscale: Bool
    /// Limits on what a session asks the other computer to stream (by default, none).
    public var streamResolution: StreamResolution
    public var maxFrameRate: FrameRateLimit
    public var bitratePreset: BitratePreset
    /// Keep the connection bar of a full-screen session on screen.
    public var pinConnectionBar: Bool
    /// Sessions start without the other computer's sound: it was muted in the last one.
    public var muteSound: Bool
    /// Sync the clipboard with the computers this Mac controls (PROTOCOL.md §5; default on).
    public var clipboard: Bool
    /// Also sync what password managers mark as private (default off, as on the other viewers and hosts).
    public var clipboardSecrets: Bool
    /// Send files to the computers this Mac controls, and take files from them (PROTOCOL.md §6; default on).
    public var files: Bool
    /// Take the video over UDP where a direct path works (PROTOCOL.md §9; default on). For
    /// troubleshooting, like `GLIDE_UDP=0`: the video falls back to TCP on its own.
    public var udpVideo: Bool
    /// This Mac's game controllers work on the computers it controls (PROTOCOL.md §11; default on).
    public var controllers: Bool
    /// The display last chosen on a computer with several. Keyed by `ViewerTarget.pinKey`.
    public var lastDisplays: [String: DisplayIdentity]
    /// Computers shown with every display at once (PROTOCOL.md §13). The same keys; absent = one display.
    public var allDisplays: [String: Bool]
    /// How to wake a paired computer (PROTOCOL.md §12.3). Kept and deleted with its pin, under the same key.
    public var wake: [String: PowerCards]

    public init(connections: [SavedConnection] = [], pinnedHosts: [String: PinnedHostEntry] = [:], remapModifiers: Bool = true,
                startFullScreen: Bool = false, preferTailscale: Bool = true, streamResolution: StreamResolution = .display,
                maxFrameRate: FrameRateLimit = .display, bitratePreset: BitratePreset = .automatic,
                pinConnectionBar: Bool = false, muteSound: Bool = false,
                clipboard: Bool = true, clipboardSecrets: Bool = false, files: Bool = true, udpVideo: Bool = true,
                controllers: Bool = true,
                lastDisplays: [String: DisplayIdentity] = [:], allDisplays: [String: Bool] = [:],
                wake: [String: PowerCards] = [:]) {
        self.connections = connections; self.pinnedHosts = pinnedHosts; self.remapModifiers = remapModifiers
        self.startFullScreen = startFullScreen; self.preferTailscale = preferTailscale
        self.streamResolution = streamResolution; self.maxFrameRate = maxFrameRate; self.pinConnectionBar = pinConnectionBar
        self.bitratePreset = bitratePreset
        self.muteSound = muteSound; self.clipboard = clipboard; self.clipboardSecrets = clipboardSecrets; self.files = files; self.udpVideo = udpVideo; self.controllers = controllers; self.lastDisplays = lastDisplays; self.allDisplays = allDisplays; self.wake = wake
    }

    enum CodingKeys: String, CodingKey, CaseIterable {
        case connections, pinnedHosts, identityKeys, remapModifiers, startFullScreen, preferTailscale, streamResolution, maxFrameRate, videoBitrateMbps, pinConnectionBar, muteSound, clipboard, clipboardSecrets, files, udpVideo, controllers, lastDisplays, allDisplays, wake
    }

    /// Missing keys get defaults; a value of the wrong type throws, so `ConfigFile` refuses to
    /// write over a file it can't fully understand (it may hold pins).
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        connections = try c.decodeIfPresent([SavedConnection].self, forKey: .connections) ?? []
        pinnedHosts = try c.decodeIfPresent([String: PinnedHostEntry].self, forKey: .pinnedHosts) ?? [:]
        if c.contains(.identityKeys) {
            identityKeys = try c.decode(IdentityKeys.self, forKey: .identityKeys)
            identityKeys.keep(Set(pinnedHosts.values.compactMap(\.keyData)))
        }
        remapModifiers = try c.decodeIfPresent(Bool.self, forKey: .remapModifiers) ?? true
        startFullScreen = try c.decodeIfPresent(Bool.self, forKey: .startFullScreen) ?? false
        preferTailscale = try c.decodeIfPresent(Bool.self, forKey: .preferTailscale) ?? true
        // A limit this version doesn't know (written by a newer one) reads as none.
        streamResolution = try c.decodeIfPresent(String.self, forKey: .streamResolution).flatMap(StreamResolution.init) ?? .display
        maxFrameRate = try c.decodeIfPresent(Int.self, forKey: .maxFrameRate).flatMap(FrameRateLimit.init) ?? .display
        bitratePreset = try c.decodeIfPresent(Int.self, forKey: .videoBitrateMbps).flatMap(BitratePreset.init) ?? .automatic
        pinConnectionBar = try c.decodeIfPresent(Bool.self, forKey: .pinConnectionBar) ?? false
        muteSound = try c.decodeIfPresent(Bool.self, forKey: .muteSound) ?? false
        clipboard = try c.decodeIfPresent(Bool.self, forKey: .clipboard) ?? true
        clipboardSecrets = try c.decodeIfPresent(Bool.self, forKey: .clipboardSecrets) ?? false
        files = try c.decodeIfPresent(Bool.self, forKey: .files) ?? true
        udpVideo = try c.decodeIfPresent(Bool.self, forKey: .udpVideo) ?? true
        controllers = try c.decodeIfPresent(Bool.self, forKey: .controllers) ?? true
        lastDisplays = (try c.decodeIfPresent([String: DisplayIdentity].self, forKey: .lastDisplays) ?? [:]).mapValues {
            var d = $0
            d.name = CloudText.deviceName(d.name)
            return d
        }
        allDisplays = try c.decodeIfPresent([String: Bool].self, forKey: .allDisplays) ?? [:]
        wake = (try? c.decodeIfPresent([String: PowerCards].self, forKey: .wake)) ?? [:]
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(connections, forKey: .connections)
        try c.encode(pinnedHosts, forKey: .pinnedHosts)
        if !identityKeys.isEmpty { try c.encode(identityKeys, forKey: .identityKeys) }
        try c.encode(remapModifiers, forKey: .remapModifiers)
        try c.encode(startFullScreen, forKey: .startFullScreen)
        try c.encode(preferTailscale, forKey: .preferTailscale)
        try c.encode(streamResolution, forKey: .streamResolution)
        try c.encode(maxFrameRate, forKey: .maxFrameRate)
        try c.encode(bitratePreset, forKey: .videoBitrateMbps)
        try c.encode(pinConnectionBar, forKey: .pinConnectionBar)
        try c.encode(muteSound, forKey: .muteSound)
        try c.encode(clipboard, forKey: .clipboard)
        try c.encode(clipboardSecrets, forKey: .clipboardSecrets)
        try c.encode(files, forKey: .files)
        try c.encode(udpVideo, forKey: .udpVideo)
        try c.encode(controllers, forKey: .controllers)
        try c.encode(lastDisplays, forKey: .lastDisplays)
        try c.encode(allDisplays, forKey: .allDisplays)
        if !wake.isEmpty { try c.encode(wake, forKey: .wake) }
    }

    public static func timestamp(_ d: Date) -> String { ISO8601DateFormatter().string(from: d) }

    /// The valid key pinned for `t`, if any.
    public func pinnedKey(for t: ViewerTarget) -> Data? { pinnedHosts[t.pinKey]?.keyData }

    /// `port`: the one that the computer answered on.
    public mutating func pin(_ t: ViewerTarget, key: Data, name: String, at date: Date, port: UInt16? = nil) {
        identityKeys.remove(key)
        var p = PinnedHostEntry(key: key.hex, name: name, paired: ViewerConfig.timestamp(date))
        p.port = port
        pinnedHosts[t.pinKey] = p
        settle()
    }

    /// A new confirmation on iOS can keep the same pin and its Match iPad choice.
    public mutating func removeIdentity(for key: Data) { identityKeys.remove(key) }

    public mutating func setIPadDisplay(_ choice: IPadDisplayChoice?, for key: Data) {
        for address in places(of: key) { pinnedHosts[address]?.ipadDisplay = choice }
    }

    /// Keeps what a host says about its network cards, for all its addresses; none = forgets them. Only with its pin.
    public mutating func setWakeCards(_ cards: [PowerCard], for t: ViewerTarget) {
        for k in pinnedKey(for: t).map(places) ?? [t.pinKey] { wake[k] = cards.isEmpty || pinnedHosts[k] == nil ? nil : PowerCards(cards) }
    }

    public func wakeCards(for t: ViewerTarget) -> [PowerCard] { pinnedHosts[t.pinKey] == nil ? [] : wake[t.pinKey]?.cards ?? [] }

    /// Updates the display name of the pin for `t` when it holds `key` (after ServerHello).
    public mutating func renamePin(_ t: ViewerTarget, key: Data, name: String) {
        let name = CloudText.deviceName(name)
        guard var p = pinnedHosts[t.pinKey], p.keyData == key, p.name != name, !name.isEmpty else { return }
        p.name = name
        pinnedHosts[t.pinKey] = p
    }

    /// Where the computer `t` with this key can be reached from anywhere (nil = nowhere). True if that is new.
    @discardableResult
    public mutating func setAway(_ t: ViewerTarget, key: Data, _ link: String?) -> Bool {
        guard var p = pinnedHosts[t.pinKey], p.keyData == key, p.away != link else { return false }
        p.away = link
        pinnedHosts[t.pinKey] = p
        return true
    }

    /// Keeps where the computer pinned for `t` can be found (`FindAgain`). Only for `key`. `dns`: what the
    /// network calls it; nil: not known (yet), what was known stays.
    public mutating func rememberPlace(_ t: ViewerTarget, key: Data, hostName: String, dns: String?, peer: String?) {
        guard var p = pinnedHosts[t.pinKey], p.keyData == key, FindAgain.applies(t.host) || FindAgain.isLocalName(t.host) else { return }
        let known = dns ?? p.networkNames?.first { !$0.hasSuffix(".local") }
        let names = FindAgain.names(hostName: hostName, dns: known)
        if !names.isEmpty { p.networkNames = names }
        // At another address that it is paired under, `t` itself may lead somewhere else than usual.
        let other = peer.map { ip in otherAddresses(of: t).contains { FindAgain.unmapped($0.host) == FindAgain.unmapped(ip) } } ?? false
        if !other { p.foundAt = FindAgain.foundAt(target: t.dialed(p.port), peer: peer, before: p.foundAt) }
        if p != pinnedHosts[t.pinKey] { pinnedHosts[t.pinKey] = p }
    }

    /// Forgets the displays of computers that are neither saved nor paired, and how to wake those that aren't
    /// paired. Versions up to 0.9.7 kept the displays when a connection was removed. Returns whether there were any.
    @discardableResult
    public mutating func forgetRemovedDisplays() -> Bool {
        wake = wake.filter { pinnedHosts[$0.key] != nil }
        let known = Set(pinnedHosts.keys).union(connections.compactMap { $0.target?.pinKey })
        let before = lastDisplays.count + allDisplays.count
        lastDisplays = lastDisplays.filter { known.contains($0.key) }
        allDisplays = allDisplays.filter { known.contains($0.key) }
        return lastDisplays.count + allDisplays.count != before
    }

    /// The saved connection with this name (case-insensitive).
    public func connection(named name: String) -> SavedConnection? {
        let n = name.trimmingCharacters(in: .whitespaces).lowercased()
        return connections.first { $0.name.lowercased() == n }
    }

    /// Index of the saved connection with `id`, else the first whose address is `t`.
    public func connectionIndex(id: String?, target t: ViewerTarget) -> Int? {
        if let id, let i = connections.firstIndex(where: { $0.id == id }) { return i }
        return connections.firstIndex { $0.target?.pinKey == t.pinKey }
    }

    /// A command-line argument: a saved connection's name, else an address. Never rewritten to
    /// a Tailscale address: the pin stays keyed by what the user typed (Tailscale only changes
    /// which address is dialed first, `Tailscale.resolveDial`).
    public func resolve(_ arg: String) -> (target: ViewerTarget, connectionID: String?)? {
        if let c = connection(named: arg), let t = c.target { return (t, c.id) }
        guard let t = ViewerTarget.parse(arg) else { return nil }
        return (t, connectionIndex(id: nil, target: t).map { connections[$0].id })
    }

    /// Records a successful session on the matching saved connection (if any).
    public mutating func markConnected(id: String?, target t: ViewerTarget, at date: Date) {
        guard let i = connectionIndex(id: id, target: t) else { return }
        connections[i].lastConnected = ViewerConfig.timestamp(date)
    }

    /// Records what the computer says it is on the matching saved connection (if any).
    public mutating func markSystem(_ type: HostType, id: String?, target t: ViewerTarget) {
        guard let i = connectionIndex(id: id, target: t) else { return }
        connections[i].system = type
    }

    @discardableResult
    public mutating func add(name: String, address: String, platform: String = "windows") -> SavedConnection {
        let c = SavedConnection(name: name, platform: platform, address: address)
        connections.append(c)
        return c
    }

    public mutating func remove(id: String) { connections.removeAll { $0.id == id } }
}

/// Where the viewer keeps its files. `GLIDE_VIEWER_DIR` overrides the folder (tests).
public enum ViewerPaths {
    public static var directory: URL {
        if let d = ProcessInfo.processInfo.environment["GLIDE_VIEWER_DIR"], !d.isEmpty { return URL(fileURLWithPath: d, isDirectory: true) }
        return FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("Glide", isDirectory: true)
    }
    public static var config: URL { directory.appendingPathComponent("viewer.json") }
    public static var key: URL { directory.appendingPathComponent("viewer-key") }
    /// The PCs whose protected part this Mac was set up with (`SecureScreensStore`).
    public static var secureScreens: URL { directory.appendingPathComponent("secure-screens.json") }

    /// Creates the folder (mode 0700) if needed.
    public static func ensureDirectory(_ dir: URL = directory) throws {
        let fm = FileManager.default
        if !fm.fileExists(atPath: dir.path) {
            try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
    }
}

/// The viewer's static X25519 identity: 64 hex chars in `viewer-key` (mode 0600). Created when
/// there is no file; a file that can't be read or isn't a valid key is an error, never replaced
/// (a new key would look like an impostor to every paired host).
public enum ViewerIdentity {
    public enum Failure: Error, CustomStringConvertible, Equatable {
        case unreadable(path: String, reason: String)
        case corrupt(path: String)
        case unwritable(path: String, reason: String)
        public var description: String {
            switch self {
            case let .unreadable(p, r): return "\(p) can't be read (\(r)); fix or move it (a new key means pairing every host again)"
            case let .corrupt(p): return "\(p) is not a valid key (expected 64 hex characters); fix or move it (a new key means pairing every host again)"
            case let .unwritable(p, r): return "\(p) can't be written (\(r))"
            }
        }
    }

    /// Parses the key file's text.
    public static func parse(_ text: String) -> Curve25519.KeyAgreement.PrivateKey? {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard t.count == 64, let d = Data(hex: t), d.count == 32 else { return nil }
        return try? Curve25519.KeyAgreement.PrivateKey(rawRepresentation: d)
    }

    /// `retry`: read again once if another instance created the file first.
    public static func loadOrCreate(at url: URL = ViewerPaths.key, retry: Bool = true, createdKey: () -> Void = {}) throws -> Curve25519.KeyAgreement.PrivateKey {
        // lstat: a dangling symlink is "there but unreadable", never something to create through.
        if ConfigFile.entryExists(url) {
            let text: String
            do { text = try String(contentsOf: url, encoding: .utf8) } catch {
                // Not UTF-8 at all: as corrupt as a wrong length.
                if let d = try? Data(contentsOf: url), String(data: d, encoding: .utf8) == nil { throw Failure.corrupt(path: url.path) }
                throw Failure.unreadable(path: url.path, reason: (error as NSError).localizedDescription)
            }
            guard let k = parse(text) else { throw Failure.corrupt(path: url.path) }
            return k
        }
        do { try ViewerPaths.ensureDirectory(url.deletingLastPathComponent()) } catch {
            throw Failure.unwritable(path: url.path, reason: (error as NSError).localizedDescription)
        }
        let k = Curve25519.KeyAgreement.PrivateKey()
        let data = Data((k.rawRepresentation.hex + "\n").utf8)
        // Written in full to a temporary file first, then published without replacing: another
        // instance never sees an empty key file, and a key that appeared meanwhile wins.
        do {
            if try !ConfigFile.writeAtomically(data, to: url, replace: false) {
                guard retry else { throw Failure.unreadable(path: url.path, reason: "it appeared while being created, and can't be read") }
                return try loadOrCreate(at: url, retry: false)
            }
        } catch let e as ConfigFile.Failure {
            if case let .unwritable(_, reason) = e { throw Failure.unwritable(path: url.path, reason: reason) }
            throw e
        }
        createdKey()
        return k
    }
}

import Foundation

/// `away.json`: which meeting point this computer uses, if any, and who chose it. The settings page, the
/// host and the viewer sessions all read and change this one file. The same rules as
/// `windows/src/away/settings.rs`.
public struct AwaySettings: Codable, Equatable, Sendable, ConfigKeys, CustomDebugStringConvertible {
    public static let file = "away.json"
    public static var knownKeys: Set<String> { keys(CodingKeys.self) }

    /// The link, `https://HOST/#KEY`.
    public var server: String?
    /// The computer that the link came from. nil = typed here.
    public var from: String?
    /// Turned off by a person: no other computer can turn it on again.
    public var off = false
    /// Taken from another computer, and nobody here has seen that yet.
    public var unseen = false

    enum CodingKeys: String, CodingKey, CaseIterable { case server, from, off, unseen }

    public init() {}
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        server = try c.decodeIfPresent(String.self, forKey: .server)
        from = try c.decodeIfPresent(String.self, forKey: .from)
        off = try c.decodeIfPresent(Bool.self, forKey: .off) ?? false
        unseen = try c.decodeIfPresent(Bool.self, forKey: .unseen) ?? false
    }

    /// The server in use.
    public var link: AwayLink? { off ? nil : server.flatMap { AwayLink($0) } }
    /// What this computer offers, as the viewer, to a host that has none: only a server that a person
    /// chose here, not one that another computer gave to it.
    public var offers: AwayLink? { from == nil ? link : nil }

    /// Without the link, which holds the access key.
    public var debugDescription: String { "AwaySettings(\(link?.name ?? "none"), from \(from ?? "here"), off \(off), unseen \(unseen))" }

    // MARK: The file

    /// Not the words of the error: they can quote the file, and so the key.
    public struct Unreadable: Error, CustomStringConvertible {
        public let path: String
        public var description: String { "\(path): not readable" }
    }
    private struct Same: Error {}

    /// A missing file means nothing is set. One that can't be read is an error, and never overwritten.
    public static func load(_ url: URL) throws -> AwaySettings {
        do { return try ConfigFile.read(AwaySettings.self, from: url) ?? AwaySettings() } catch { throw Unreadable(path: url.path) }
    }
    /// `load`, with nothing set and nothing taken when that fails.
    public static func current(_ url: URL) -> AwaySettings {
        if let a = try? load(url) { return a }
        var a = AwaySettings()
        a.off = true
        return a
    }

    /// `f` returns whether there is something to save.
    @discardableResult
    private static func change(_ url: URL, _ f: (inout AwaySettings) -> Bool) throws -> Bool {
        do {
            try ConfigFile.update(url, defaults: { AwaySettings() }) { if !f(&$0) { throw Same() } }
            return true
        } catch is Same {
            return false
        } catch ConfigFile.Failure.undecodable {
            throw Unreadable(path: url.path)
        }
    }

    /// A person gave a link here.
    public static func set(_ url: URL, _ link: AwayLink) throws {
        try change(url) { ($0.server, $0.from, $0.off, $0.unseen) = (link.text, nil, false, false); return true }
    }
    /// A person turned it off here. That stays until a person gives a link again.
    public static func turnOff(_ url: URL) throws {
        try change(url) { ($0.server, $0.from, $0.off, $0.unseen) = (nil, nil, true, false); return true }
    }
    /// The notice was seen.
    public static func seen(_ url: URL) throws {
        try change(url) { defer { $0.unseen = false }; return $0.unseen }
    }
    /// A paired viewer offers its server: taken only if there is none and nobody turned this off.
    public static func take(_ url: URL, _ link: AwayLink, from: String) throws -> Bool {
        try change(url) {
            guard !$0.off, $0.server == nil else { return false }
            ($0.server, $0.from, $0.unseen) = (link.text, PairedViewer.displayName(from), true)
            return true
        }
    }
}

/// How a host's sessions hand the server over (PROTOCOL.md §3.9). A managed session has none.
public struct AwayHandover {
    public let file: URL
    /// Connections are limited to Tailscale on purpose: only a person here may set a server.
    public let closed: Bool
    /// For the log.
    public let log: (String) -> Void

    public init(file: URL, closed: Bool, log: @escaping (String) -> Void) { (self.file, self.closed, self.log) = (file, closed, log) }

    /// The server that this host waits at. While `closed`, one that another computer gave doesn't count,
    /// also when that was before.
    public var link: AwayLink? {
        let a = AwaySettings.current(file)
        return closed ? a.offers : a.link
    }
    /// What this host tells its viewers.
    public var says: AwayServer {
        if let link { return .at(link.text) }
        return closed || AwaySettings.current(file).off ? .off : .none
    }
    /// The viewer said this. Returns whether its server is used from now on.
    @discardableResult
    public func heard(_ m: AwayServer, viewer: String) -> Bool {
        guard case let .at(text) = m, !closed, let link = AwayLink(text) else { return false }
        let viewer = PairedViewer.displayName(viewer)
        do {
            guard try AwaySettings.take(file, link, from: viewer) else { return false }
            log("away: paired computers can now reach this one from anywhere through \(link.name), given by “\(viewer)”")
            return true
        } catch {
            log("away: can't save the server from “\(viewer)”: \(error)")
            return false
        }
    }
}

/// When a viewer calls a computer from away, and what it says when neither way worked
/// (docs/design/AWAY.md). The same rules as `windows/src/viewer/elsewhere.rs`. Times in seconds.
public struct AwayRests {
    /// At home, the address answers well within this, and no server hears of the connection.
    public static let headStart: TimeInterval = 0.7
    static let first: TimeInterval = 3, longest: TimeInterval = 30

    private var link: AwayLink?
    private var rest: TimeInterval = 0
    private var next: Double?
    /// Why the last call didn't come about.
    public private(set) var last: AwayNoCall?

    public init() {}

    /// The meeting point for calling a computer whose pin says `learned`, and whether that computer said so
    /// itself. nil = there is none, or this computer's user turned it off.
    public static func server(own: AwaySettings, learned: String?) -> (link: AwayLink, learned: Bool)? {
        if own.off { return nil }
        if let l = learned.flatMap({ AwayLink($0) }) { return (l, true) }
        return own.offers.map { ($0, false) }
    }

    /// Whether to call now: a computer that is off isn't called every other second.
    public mutating func mayCall(_ link: AwayLink, now: Double) -> Bool {
        if link != self.link { self = AwayRests(); self.link = link }
        return next.map { now >= $0 } ?? true
    }
    public mutating func worked() { self = AwayRests() }
    public mutating func failed(_ why: AwayNoCall, now: Double) {
        last = why
        switch why {
        // That changes only when somebody changes the server.
        case .line(.key), .line(.notOne): rest = Self.longest
        default: rest = min(max(rest * 2, Self.first), Self.longest)
        }
        next = now + rest
    }

    /// Whether the address's error says more than `away`. `answered`: the computer itself was there and
    /// refused. `learned`: it said that it uses this server.
    public static func homeSaysMore(answered: Bool, learned: Bool, away: AwayNoCall) -> Bool {
        answered || !learned && away == .notThere
    }

    /// The host said where it can be reached from anywhere. What to remember in its pin (nil = nothing), and
    /// what to answer: this computer's own server, if a person set one here and the host has none.
    public static func heard(_ m: AwayServer, own: AwaySettings, mayOffer: Bool) -> (learned: AwayLink?, reply: AwayServer?)? {
        switch m {
        case let .at(l): return AwayLink(l).map { ($0, nil) }
        case .off: return (nil, nil)
        case .none:
            // It takes this one, so it is known from now on.
            guard mayOffer, let l = own.offers else { return (nil, nil) }
            return (l, .at(l.text))
        }
    }
}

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
    /// That computer's key, 64 hex digits: its server is used only while it is paired.
    public var fromKey: String?
    /// The computer whose server was given up because it was removed, until somebody here has seen that.
    public var gone: String?
    /// Turned off by a person: no other computer can turn it on again.
    public var off = false
    /// Taken from another computer, and nobody here has seen that yet.
    public var unseen = false

    enum CodingKeys: String, CodingKey, CaseIterable { case server, from, fromKey, gone, off, unseen }

    public init() {}
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        server = try c.decodeIfPresent(String.self, forKey: .server)
        from = try c.decodeIfPresent(String.self, forKey: .from)
        fromKey = try c.decodeIfPresent(String.self, forKey: .fromKey)
        gone = try c.decodeIfPresent(String.self, forKey: .gone)
        off = try c.decodeIfPresent(Bool.self, forKey: .off) ?? false
        unseen = try c.decodeIfPresent(Bool.self, forKey: .unseen) ?? false
    }

    /// The server in use.
    public var link: AwayLink? { off ? nil : server.flatMap { AwayLink($0) } }
    /// What this computer offers, as the viewer, to a host that has none: only a server that a person
    /// chose here, not one that another computer gave to it.
    public var offers: AwayLink? { from == nil ? link : nil }
    /// Whether a viewer's connection from away that began while the file said `was` has to end: turned off
    /// here, or the server was changed.
    public func ends(_ was: AwaySettings) -> Bool { off || was.server != nil && server != was.server }
    /// Another computer gave the server, and isn't paired any more.
    fileprivate func giverIsGone(_ paired: (Data) -> Bool) -> Bool { from != nil && !(fromKey.flatMap { Data(hex: $0) }.map(paired) ?? false) }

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

    /// On iOS the switch is independent of the link. On the desktop giving a link turns it on.
    public static func set(_ url: URL, _ link: AwayLink, keepSwitch: Bool = false) throws {
        try change(url) {
            let off = keepSwitch && $0.off
            $0 = AwaySettings()
            $0.off = off
            $0.server = link.text
            return true
        }
    }
    /// A person turned it off here. That stays until a person gives a link again.
    public static func turnOff(_ url: URL) throws {
        try change(url) { $0 = AwaySettings(); $0.off = true; return true }
    }
    /// A person turned it on or off here, and the link stays for later (the iPhone and iPad app's switch).
    public static func turn(_ url: URL, on: Bool) throws {
        try change(url) {
            guard $0.off == on else { return false }
            $0.off = !on
            return true
        }
    }
    /// A person removed the link here. Servers that other computers name for themselves still count.
    public static func clear(_ url: URL) throws {
        try change(url) {
            guard $0.server != nil else { return false }
            let off = $0.off
            $0 = AwaySettings()
            $0.off = off
            return true
        }
    }
    /// The notice was seen.
    public static func seen(_ url: URL) throws {
        try change(url) {
            let shown = $0.unseen || $0.gone != nil
            ($0.unseen, $0.gone) = (false, nil)
            return shown
        }
    }
    /// A paired viewer offers its server: taken only if there is none and nobody turned this off.
    public static func take(_ url: URL, _ link: AwayLink, from: String, key: Data) throws -> Bool {
        try change(url) {
            guard !$0.off, $0.server == nil else { return false }
            ($0.server, $0.from, $0.fromKey) = (link.text, PairedViewer.displayName(from), key.hex)
            ($0.unseen, $0.gone) = (true, nil)
            return true
        }
    }
    /// Gives up a server whose giver isn't paired any more. Returns the server's name and whose it was, if so.
    public static func checkGiver(_ url: URL, paired: (Data) -> Bool) throws -> (server: String, from: String)? {
        guard try load(url).giverIsGone(paired) else { return nil }
        var was: (String, String)?
        try change(url) {
            guard $0.giverIsGone(paired), let from = $0.from else { return false }
            was = ($0.server.flatMap { AwayLink($0) }?.name ?? "", from)
            let off = $0.off
            $0 = AwaySettings()
            ($0.off, $0.gone) = (off, from)
            return true
        }
        return was
    }
}

/// How a host's sessions hand the server over (PROTOCOL.md §3.9). A managed session has none.
public struct AwayHandover {
    public let file: URL
    /// Connections are limited to Tailscale on purpose: only a person here may set a server.
    public let closed: Bool
    /// Whether a viewer with this key is paired: a server counts only as long as its giver is.
    public let paired: (Data) -> Bool
    /// For the log.
    public let log: (String) -> Void

    public init(file: URL, closed: Bool, paired: @escaping (Data) -> Bool, log: @escaping (String) -> Void) {
        (self.file, self.closed, self.paired, self.log) = (file, closed, paired, log)
    }

    /// `AwaySettings.current`, without a server whose giver is gone.
    private var now: AwaySettings {
        var a = AwaySettings.current(file)
        if a.giverIsGone(paired) { a.server = nil }
        return a
    }
    /// Gives up a server whose giver isn't paired any more. Returns whether that was so.
    public func check() -> Bool {
        // A file that can't be read isn't used either.
        guard let (server, from) = try? AwaySettings.checkGiver(file, paired: paired) else { return false }
        log("away: “\(from)” isn't paired any more, so its server \(server) isn't used any more")
        return true
    }

    /// The server that this host waits at. While `closed`, one that another computer gave doesn't count,
    /// also when that was before.
    public var link: AwayLink? {
        let a = now
        return closed ? a.offers : a.link
    }
    /// What this host tells its viewers.
    public var says: AwayServer {
        if let link { return .at(link.text) }
        return closed || now.off ? .off : .none
    }
    /// The viewer said this. Returns whether its server is used from now on.
    @discardableResult
    public func heard(_ m: AwayServer, viewer: String, key: Data) -> Bool {
        guard case let .at(text) = m, !closed, paired(key), let link = AwayLink(fromOther: text) else { return false }
        _ = check()
        let viewer = PairedViewer.displayName(viewer)
        do {
            guard try AwaySettings.take(file, link, from: viewer, key: key) else { return false }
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
        if let l = learned.flatMap({ AwayLink(fromOther: $0) }) { return (l, true) }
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
    public static func heard(_ m: AwayServer, own: AwaySettings, mayOffer: Bool) -> (learned: AwayLink?, reply: AwayServer?) {
        switch m {
        case let .at(l): return (AwayLink(fromOther: l), nil)
        case .off: return (nil, nil)
        case .none:
            // It takes this one, so it is known from now on.
            guard mayOffer, let l = own.offers else { return (nil, nil) }
            return (l, .at(l.text))
        }
    }
}

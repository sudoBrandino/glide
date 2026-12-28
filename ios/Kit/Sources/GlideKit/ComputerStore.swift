import Foundation
import GlideCore

/// The saved computers and the pinned host keys: `viewer.json`, the same file as in the Mac app. And this device's own
/// meeting point: `away.json`. Any thread.
public final class ComputerStore: @unchecked Sendable {
    public let url: URL

    /// What the user set under "From anywhere" (`AwaySettings`).
    public let awayURL: URL

    public init(directory: URL) {
        url = directory.appendingPathComponent("viewer.json")
        awayURL = directory.appendingPathComponent(AwaySettings.file)
    }

    public func load() throws -> ViewerConfig { try ConfigFile.read(ViewerConfig.self, from: url) ?? ViewerConfig() }

    @discardableResult
    public func update(_ change: (inout ViewerConfig) throws -> Void) -> Error? {
        do {
            try ViewerPaths.ensureDirectory(url.deletingLastPathComponent())
            _ = try ConfigFile.update(url, defaults: { ViewerConfig() }) { c in
                try change(&c)
                c.forgetRemovedDisplays()
            }
            return nil
        } catch { return error }
    }

    // MARK: From anywhere (docs/design/AWAY.md)

    /// Off when the file can't be read.
    public var away: AwaySettings { .current(awayURL) }

    /// The user typed or pasted this. Returns what is wrong with it.
    public func useServer(_ text: String) -> String? {
        guard let link = AwayLink(text) else { return "This isn’t the link of a Glide server. It looks like https://meet.example.org/#KEY." }
        return changeAway { try AwaySettings.set($0, link) }
    }
    public func removeServer() -> String? { changeAway(AwaySettings.clear) }
    /// Off stays: then no server is asked, also not one that a paired computer named.
    public func turnAway(on: Bool) -> String? { changeAway { try AwaySettings.turn($0, on: on) } }

    private func changeAway(_ change: (URL) throws -> Void) -> String? {
        do {
            try ViewerPaths.ensureDirectory(awayURL.deletingLastPathComponent())
            try change(awayURL)
            return nil
        } catch { return "That couldn’t be saved." }
    }

    /// Saves a computer. At a new address, the same computer needs no new pairing.
    public func save(_ c: SavedConnection) -> Error? {
        update { cfg in
            guard let i = cfg.connections.firstIndex(where: { $0.id == c.id }) else { cfg.connections.append(c); return }
            cfg.change(i) { $0 = c }
        }
    }

    /// Adds a computer. One that is saved already isn't there twice: it gets the new name, if there is one.
    /// `announced`: name and address come from the network, where anybody can say anything. That never changes a
    /// saved entry.
    /// Returns the entry to connect with.
    public func add(_ new: SavedConnection, announced: Bool = false) -> Result<SavedConnection, Error> {
        var out = new
        let e = update { cfg in
            guard let t = new.target else { cfg.connections.append(new); return }
            var same = cfg.connections.indices.filter { cfg.connections[$0].target?.pinKey == t.pinKey }
            // Without a port it is the one that is saved with that name and any port, if there is only one.
            if same.isEmpty, !t.portGiven {
                same = cfg.connections.indices.filter { cfg.connections[$0].target?.host.lowercased() == t.host.lowercased() }
                if same.count > 1 { same = [] }
            }
            guard let i = same.first else { cfg.connections.append(new); return }
            if !announced {
                cfg.change(i) {
                    if new.name != t.host { $0.name = new.name }
                    if let s = new.system { $0.system = s }
                }
            }
            out = cfg.connections[i]
        }
        return e.map { .failure($0) } ?? .success(out)
    }

    /// Removes a computer and, if no other entry is the same one, its key.
    public func remove(id: String) -> Error? {
        update { cfg in
            let c = cfg.connections.first { $0.id == id }
            cfg.remove(id: id)
            if let c { cfg.forgetUnused(c) }
        }
    }
}

/// What is typed into "Add a computer". Which system it is, nobody has to say: Glide tries the ports of all three
/// (`PortFinder`), and the computer says it in its first session.
public struct ComputerDraft: Equatable, Sendable {
    public var name = "", address = ""

    public init(name: String = "", address: String = "") { self.name = name; self.address = address }
    public init(_ c: SavedConnection) { name = c.name; address = c.address }

    /// nil = not an address.
    public var target: ViewerTarget? {
        guard let t = ViewerTarget.parse(address), t.host.count <= 253, !t.host.contains(where: { $0.isWhitespace || $0 == "/" }) else { return nil }
        return t
    }

    /// The entry to save. `old`: the one being edited.
    public func saved(_ old: SavedConnection? = nil) -> SavedConnection? {
        guard let t = target else { return nil }
        let n = name.trimmingCharacters(in: .whitespacesAndNewlines)
        var c = old ?? SavedConnection(name: "", address: "")
        c.name = String((n.isEmpty ? t.host : n).prefix(64))
        if old == nil || address.trimmingCharacters(in: .whitespacesAndNewlines) != c.address {
            c.address = t.typed
            c.system = t.portGiven ? HostType.ofPort(t.port) : nil
            c.platform = c.system == .mac ? "mac" : "windows"
        }
        return c
    }
}

extension ViewerConfig {
    /// A computer that was added by its address alone gets the name that it has itself.
    mutating func nameByHost(_ name: String, id: String?, target: ViewerTarget) {
        guard !name.isEmpty, let i = connections.firstIndex(where: { $0.id == id }), connections[i].name.lowercased() == target.host.lowercased() else { return }
        connections[i].name = String(name.prefix(64))
    }
}

extension HostType {
    /// The system whose standard port this is. nil: another port was chosen.
    static func ofPort(_ port: UInt16) -> HostType? { [HostType.mac, .windows, .linux].first { ViewerTarget.standardPort($0) == port } }
}

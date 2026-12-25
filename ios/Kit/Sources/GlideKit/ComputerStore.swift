import Foundation
import GlideCore

/// The saved computers and the pinned host keys: `viewer.json`, the same file as in the Mac app. Any thread.
public final class ComputerStore: @unchecked Sendable {
    public let url: URL

    public init(directory: URL) { url = directory.appendingPathComponent("viewer.json") }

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
            guard let t = new.target, let i = cfg.connections.firstIndex(where: { $0.target?.pinKey == t.pinKey }) else { cfg.connections.append(new); return }
            if !announced {
                cfg.change(i) {
                    if new.name != t.host { $0.name = new.name }
                    ($0.system, $0.platform) = (new.system, new.platform)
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

/// What is typed into "Add a computer".
public struct ComputerDraft: Equatable, Sendable {
    public var name = "", address = ""
    public var system = HostType.windows

    public init(name: String = "", address: String = "", system: HostType = .windows) { self.name = name; self.address = address; self.system = system }

    public init(_ c: SavedConnection) {
        name = c.name
        address = c.address
        system = c.system ?? c.kind
        if system == .unknown { system = .windows }
    }

    public static func port(_ system: HostType) -> UInt16 {
        switch system {
        case .mac: return ViewerTarget.macDefaultPort
        case .linux: return ViewerTarget.linuxDefaultPort
        case .windows, .unknown: return ViewerTarget.defaultPort
        }
    }

    /// nil = not an address.
    public var target: ViewerTarget? {
        guard let t = ViewerTarget.parse(address, defaultPort: Self.port(system)), t.host.count <= 253,
              !t.host.contains(where: { $0.isWhitespace || $0 == "/" }) else { return nil }
        return t
    }

    /// The entry to save. `old`: the one being edited. The port is always written out: `platform` alone can't say Linux.
    public func saved(_ old: SavedConnection? = nil) -> SavedConnection? {
        guard let t = target else { return nil }
        let n = name.trimmingCharacters(in: .whitespacesAndNewlines)
        var c = old ?? SavedConnection(name: "", address: "")
        c.name = String((n.isEmpty ? t.host : n).prefix(64))
        c.address = t.display
        c.platform = system == .mac ? "mac" : "windows"
        c.system = system
        return c
    }
}

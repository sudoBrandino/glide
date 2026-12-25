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

    /// Saves a computer. Its pin is kept when only the name changes, and forgotten with the address.
    public func save(_ c: SavedConnection) -> Error? {
        update { cfg in
            guard let i = cfg.connections.firstIndex(where: { $0.id == c.id }) else { cfg.connections.append(c); return }
            let old = cfg.connections[i].target
            cfg.connections[i] = c
            if let old, old.pinKey != c.target?.pinKey { Self.forgetIfUnused(old, &cfg) }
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
                if new.name != t.host { cfg.connections[i].name = new.name }
                cfg.connections[i].system = new.system
                cfg.connections[i].platform = new.platform
            }
            out = cfg.connections[i]
        }
        return e.map { .failure($0) } ?? .success(out)
    }

    /// Removes a computer and, if no other entry has its address, its key.
    public func remove(id: String) -> Error? {
        update { cfg in
            let t = cfg.connections.first { $0.id == id }?.target
            cfg.remove(id: id)
            if let t { Self.forgetIfUnused(t, &cfg) }
        }
    }

    private static func forgetIfUnused(_ t: ViewerTarget, _ cfg: inout ViewerConfig) {
        if !cfg.connections.contains(where: { $0.target?.pinKey == t.pinKey }) { cfg.forget(t) }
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

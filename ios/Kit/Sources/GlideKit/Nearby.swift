import Foundation
import GlideCore

extension NearbyList.Found {
    public var draft: ComputerDraft { ComputerDraft(name: name, address: "\(host):\(port)") }
}

extension NearbyList {
    /// An unsuccessful first attempt leaves a saved address. Keep offering it until it has a key.
    public func readyToPair(in config: ViewerConfig) -> [Found] {
        guard !found.isEmpty else { return [] }
        var paired = config
        paired.connections = config.connections.filter { $0.target.flatMap(config.pinnedKey) != nil }
        return found.filter { $0.draft.target != nil && $0.saved(in: paired) == nil }
    }
}

extension ViewerTarget {
    /// Only an unpaired address without a port uses the tapped service. Keep the original target for pinning.
    func destination(in saved: ViewerConfig?, announcedPort: UInt16?) -> ViewerTarget {
        if let pin = saved?.pinnedHosts[pinKey] { return dialed(pin.port) }
        if let announcedPort { return dialed(announcedPort) }
        return self
    }
}

/// Whether the network changed in a way that makes trying again worthwhile.
public struct NetworkWatch: Equatable, Sendable {
    public enum Change: Equatable, Sendable { case none, lost, usable }
    private var online = true
    private var ways: [String]?
    private var networks: [WakeNetwork] = []
    public init() {}

    /// `ways`: the interfaces that work now, the preferred one first.
    public mutating func step(online now: Bool, ways new: [String], networks here: [WakeNetwork] = []) -> Change {
        defer { online = now; ways = new; networks = here }
        if !now { return online ? .lost : .none }
        // Two Wi-Fi networks can both be en0. The first report only says how things are.
        return !online || (ways != nil && (ways != new || networks != here)) ? .usable : .none
    }
}

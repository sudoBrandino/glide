import Foundation
import GlideCore

extension NearbyList.Found {
    /// `chosen`: what the form says now, for a computer on an unusual port.
    public func draft(_ chosen: HostType) -> ComputerDraft { ComputerDraft(name: name, address: "\(host):\(port)", system: system ?? chosen) }
}

/// Whether the network changed in a way that makes trying again worthwhile.
public struct NetworkWatch: Equatable, Sendable {
    public enum Change: Equatable, Sendable { case none, lost, usable }
    private var online = true
    private var ways: [String]?
    public init() {}

    /// `ways`: the interfaces that work now, the preferred one first.
    public mutating func step(online now: Bool, ways new: [String]) -> Change {
        defer { online = now; ways = new }
        if !now { return online ? .lost : .none }
        // The first report only says how things are.
        return !online || (ways != nil && ways != new) ? .usable : .none
    }
}

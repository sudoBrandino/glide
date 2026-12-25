import Foundation
import GlideCore

/// The computers in this network that wait to be paired, as they announce themselves. Anybody in the network
/// can announce anything: this only fills in the form, and the six digits decide who it is.
public struct NearbyList: Equatable, Sendable {
    public struct Found: Identifiable, Equatable, Sendable {
        /// The announced name, unchanged.
        public var id: String
        /// The same without control characters; never empty.
        public var name: String
        public var host: String
        public var port: UInt16

        /// Each system has its own port. nil: another port was chosen, so the user has to say.
        public var system: HostType? { [HostType.mac, .windows, .linux].first { ComputerDraft.port($0) == port } }

        /// `system`: what the form says now.
        public func draft(_ chosen: HostType) -> ComputerDraft { ComputerDraft(name: name, address: "\(host):\(port)", system: system ?? chosen) }
    }

    public static let most = 32
    public private(set) var found: [Found] = []
    public init() {}

    public mutating func add(name: String, host: String?, port: Int) {
        guard var host, let port = UInt16(exactly: port), port > 0 else { return }
        if host.hasSuffix(".") { host.removeLast() }
        let clean = String(CloudText.deviceName(name).prefix(64)).trimmingCharacters(in: .whitespacesAndNewlines)
        let new = Found(id: name, name: clean.isEmpty ? host : clean, host: host, port: port)
        guard new.draft(.unknown).target != nil else { return }
        if let i = found.firstIndex(where: { $0.id == name }) { found[i] = new } else if found.count < Self.most { found.append(new) }
    }

    public mutating func remove(name: String) { found.removeAll { $0.id == name } }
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

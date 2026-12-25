import Foundation

/// The computers in this network that wait to be paired, as they announce themselves. Anybody in the network
/// can announce anything: this only fills in the form, and the six digits decide who it is. A computer that is
/// already saved is never changed by it. `windows/src/nearby.rs` has the same rules.
public struct NearbyList: Equatable, Sendable {
    public struct Found: Identifiable, Equatable, Sendable {
        /// The announced name, unchanged.
        public var id: String
        /// The same without control characters; never empty.
        public var name: String
        public var host: String
        public var port: UInt16

        /// Each system has its own port. nil: another port was chosen.
        public var system: HostType? { [HostType.mac, .windows, .linux].first { ViewerTarget.standardPort($0) == port } }

        /// The name of the saved computer that this is: by its address, or by the name it had in the network
        /// the last time.
        public func saved(in c: ViewerConfig) -> String? {
            c.connections.first { s in
                guard let t = s.target else { return false }
                let pin = c.pinnedHosts[t.pinKey]
                let port = t.portGiven ? t.port : pin?.port
                return ([t.host] + (pin?.networkNames ?? [])).contains { $0.lowercased() == host.lowercased() } && (port ?? self.port) == self.port
            }?.name
        }
    }

    public static let most = 32
    public private(set) var found: [Found] = []
    private let own: String?

    /// `own`: this computer's name in the network ("studio.local"). It isn't listed.
    public init(own: String? = nil) { self.own = own?.lowercased() }

    public mutating func add(name: String, host: String?, port: Int) {
        guard var host, let port = UInt16(exactly: port), port > 0 else { return }
        if host.hasSuffix(".") { host.removeLast() }
        guard !host.isEmpty, host.utf8.count <= 253, host.allSatisfy({ $0.isLetter || $0.isNumber || ".-_".contains($0) }), host.lowercased() != own else { return }
        let clean = String(CloudText.deviceName(name).prefix(64)).trimmingCharacters(in: .whitespacesAndNewlines)
        let new = Found(id: name, name: clean.isEmpty ? host : clean, host: host, port: port)
        if let i = found.firstIndex(where: { $0.id == name }) { found[i] = new } else if found.count < Self.most { found.append(new) }
    }

    public mutating func remove(name: String) { found.removeAll { $0.id == name } }
}

import CryptoKit
import Foundation
import GlideCore

/// Reaching this Mac from anywhere through a meeting point (docs/design/AWAY.md): waits there for the
/// paired viewers while this Mac may be controlled, and says so when another computer gave the server.
/// Off until a server is set, and on a Mac that an organization manages.
final class HostAway: @unchecked Sendable {
    static let shared = HostAway()
    static var file: URL { HostConfig.dir.appendingPathComponent(AwaySettings.file) }

    /// A server that another computer gave to this Mac, until somebody has seen that.
    struct Notice: Equatable {
        var server: String, from: String
        var text: String { "“\(from)” set this Mac up to be reached from anywhere, through \(server)." }
    }

    private let lock = NSLock()
    private var agent: AwayHost?

    /// How a session hands the server over; nil on a managed Mac.
    static func handover(tailscaleOnly: Bool) -> AwayHandover? {
        guard HostStatus.shared.snapshot.managed == nil else { return nil }
        return AwayHandover(file: file, closed: tailscaleOnly) { log($0) }
    }

    func start(identity: Curve25519.KeyAgreement.PrivateKey, server: Server) {
        lock.lock(); defer { lock.unlock() }
        guard agent == nil else { return }
        agent = AwayHost(own: identity, hooks: .init(
            link: { [weak server] in server.flatMap { Self.handover(tailscaleOnly: $0.settings.tailscaleBindOnly) }?.link },
            viewers: { [weak server] in
                guard let server, !server.isPaused, server.isLANAllowed else { return [] }
                return TrustStore.shared.list.compactMap(\.keyData)
            },
            session: { [weak server] carrier, viewer in
                let queue = DispatchQueue(label: "glide.away.session", qos: .userInteractive)
                carrier.connect(sessionQueue: queue) { conn in
                    guard let conn else { return log("away: no local connection for a call") }
                    guard let server else { return conn.cancel() }
                    server.adoptAway(conn, queue: queue, carrier: carrier, viewer: viewer)
                }
            },
            changed: { r in HostStatus.shared.update { $0.away = r } },
            log: { log($0) }))
        refreshNotice()
    }

    /// Running sessions go on; the server ends them.
    func stop() {
        lock.lock(); let a = agent; agent = nil; lock.unlock()
        a?.stop()
    }

    /// Settings changed `away.json`, a viewer was paired or removed.
    func changed() {
        lock.lock(); let a = agent; lock.unlock()
        a?.check()
        refreshNotice()
    }

    /// A viewer gave this Mac its server.
    func given() {
        changed()
        if let n = HostStatus.shared.snapshot.awayNotice { HostNotifier.shared.givenServer(n.text) }
    }

    func seen() {
        do { try AwaySettings.seen(Self.file) } catch { log("away: \(error)") }
        refreshNotice()
    }

    /// Returns what went wrong.
    @discardableResult
    func turnOff() -> String? {
        defer { changed() }
        do { try AwaySettings.turnOff(Self.file) } catch {
            log("away: can't turn it off: \(error)")
            return "Couldn't turn it off: \(error)."
        }
        log("away: turned off")
        return nil
    }

    private func refreshNotice() {
        let a = AwaySettings.current(Self.file)
        let n = a.unseen ? a.link.map { Notice(server: $0.name, from: a.from ?? "?") } : nil
        HostStatus.shared.update { $0.awayNotice = n }
    }
}

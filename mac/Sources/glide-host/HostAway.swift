import CryptoKit
import Foundation
import GlideCore

/// Reaching this Mac from anywhere through a meeting point (docs/design/AWAY.md): waits there for the
/// paired viewers while this Mac may be controlled, and says so when another computer gave the server.
/// Off until a server is set, and on a Mac that an organization manages.
final class HostAway: @unchecked Sendable {
    static let shared = HostAway()
    static var file: URL { HostConfig.dir.appendingPathComponent(AwaySettings.file) }

    /// Another computer gave this Mac a server, or was removed with it, until somebody has seen that.
    struct Notice: Equatable {
        /// nil = its server isn't used any more.
        let server: String?
        let from: String
        var title: String { server == nil ? "This Mac can no longer be reached from anywhere" : "This Mac can be reached from anywhere" }
        var text: String {
            server.map { "“\(from)” set this Mac up to be reached from anywhere, through \($0)." }
                ?? "It used the server of “\(from)”, which you removed. To be reachable again, paste the link of a server of your own in Settings → This Computer."
        }
        /// For the menu.
        var short: String {
            server.map { "⚠︎ Reachable from Anywhere through \($0), Set Up by “\(from)”…" } ?? "⚠︎ No Longer Reachable from Anywhere, “\(from)” Was Removed…"
        }
    }

    private let lock = NSLock()
    private var agent: AwayHost?

    /// How a session hands the server over; nil on a managed Mac.
    static func handover(tailscaleOnly: Bool) -> AwayHandover? {
        guard HostStatus.shared.snapshot.managed == nil else { return nil }
        return AwayHandover(file: file, closed: tailscaleOnly, paired: { TrustStore.shared.isPaired($0) }, log: { log($0) })
    }

    /// Gives up the server of a computer that isn't paired any more.
    private func checkGiver() {
        // The file decides: one that can't be read says nothing about who is paired.
        guard HostStatus.shared.snapshot.managed == nil, AwaySettings.current(Self.file).from != nil,
              let viewers = try? ConfigFile.read(HostConfig.self, from: HostConfig.url)?.pairedViewers,
              AwayHandover(file: Self.file, closed: false, paired: { PairedViewers.contains(viewers, key: $0) }, log: { log($0) }).check() else { return }
        refreshNotice()
        if let n = HostStatus.shared.snapshot.awayNotice { HostNotifier.shared.server(n) }
    }

    func start(identity: Curve25519.KeyAgreement.PrivateKey, server: Server) {
        lock.lock(); defer { lock.unlock() }
        guard agent == nil else { return }
        agent = AwayHost(own: identity, hooks: .init(
            link: { [weak self, weak server] in
                self?.checkGiver()
                return server.flatMap { Self.handover(tailscaleOnly: $0.settings.tailscaleBindOnly) }?.link
            },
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

    /// Settings changed `away.json`, or a viewer was removed. Calls through a server that isn't used any more end.
    func changed() {
        checkGiver()
        lock.lock(); let a = agent; lock.unlock()
        a?.check()
        refreshNotice()
    }

    /// A viewer gave this Mac its server.
    func given() {
        changed()
        if let n = HostStatus.shared.snapshot.awayNotice { HostNotifier.shared.server(n) }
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
        let n = a.gone.map { Notice(server: nil, from: $0) } ?? (a.unseen ? a.link.map { Notice(server: $0.name, from: a.from ?? "?") } : nil)
        HostStatus.shared.update { $0.awayNotice = n }
    }
}

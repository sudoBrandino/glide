import Foundation
import GlideCore
import GlideKit
import Network

/// Tells a session when this device loses its network, or has one again.
final class NetworkMonitor: @unchecked Sendable {
    private let monitor = NWPathMonitor()
    private let link: SessionLink
    private var watch = NetworkWatch()  // on `link.queue`

    init(_ link: SessionLink) { self.link = link }

    func start() {
        monitor.pathUpdateHandler = { [weak self] p in self?.changed(p) }
        monitor.start(queue: link.queue)
    }

    func stop() { monitor.cancel() }

    private func changed(_ p: NWPath) {
        switch watch.step(online: p.status == .satisfied, ways: p.availableInterfaces.map(\.name), networks: Wake.networks()) {
        case .none: break
        case .lost: link.networkChanged(online: false)
        case .usable: link.networkChanged(online: true)
        }
    }
}

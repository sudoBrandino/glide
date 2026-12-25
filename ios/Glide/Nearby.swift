import Foundation
import GlideCore
import GlideKit

/// Looks for computers in this network that are waiting to be paired (`_glide._tcp`), while the form is open.
@MainActor
final class Nearby: NSObject, ObservableObject {
    @Published private(set) var list = NearbyList()
    /// iOS doesn't let the app look.
    @Published private(set) var isBlocked = false
    private var browser: NetServiceBrowser?
    private var services: [NetService] = []

    func start() {
        guard browser == nil else { return }
        let b = NetServiceBrowser()
        b.delegate = self
        b.searchForServices(ofType: "_glide._tcp.", inDomain: "local.")
        browser = b
        isBlocked = false
    }

    func stop() {
        browser?.delegate = nil
        browser?.stop()
        browser = nil
        services.forEach { $0.stop() }
        services = []
        list = NearbyList()
    }
}

// The run loop of the main thread calls these.
extension Nearby: NetServiceBrowserDelegate, NetServiceDelegate {
    nonisolated func netServiceBrowser(_ browser: NetServiceBrowser, didNotSearch errorDict: [String: NSNumber]) {
        let code = errorDict[NetService.errorCode]?.intValue ?? 0
        MainActor.assumeIsolated {
            viewerLog("nearby computers: error \(code)")
            isBlocked = code == -65570  // kDNSServiceErr_PolicyDenied
            self.browser = nil
        }
    }

    nonisolated func netServiceBrowser(_ browser: NetServiceBrowser, didFind service: NetService, moreComing: Bool) {
        MainActor.assumeIsolated {
            guard services.count < NearbyList.most else { return }
            services.append(service)
            service.delegate = self
            service.resolve(withTimeout: 5)
        }
    }

    nonisolated func netServiceBrowser(_ browser: NetServiceBrowser, didRemove service: NetService, moreComing: Bool) {
        MainActor.assumeIsolated {
            services.removeAll { $0 == service }
            list.remove(name: service.name)
        }
    }

    nonisolated func netServiceDidResolveAddress(_ sender: NetService) {
        MainActor.assumeIsolated { list.add(name: sender.name, host: sender.hostName, port: sender.port) }
    }
}

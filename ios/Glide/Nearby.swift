import Combine
import Foundation
import GlideCore
import GlideKit

/// Looks for computers waiting to be paired while the first page or Add a Computer is open.
@MainActor
final class Nearby: NSObject, ObservableObject {
    enum Search { case looking, stillLooking, blocked, failed }
    @Published private(set) var list = NearbyList()
    @Published private(set) var search = Search.looking
    private var browser: NetServiceBrowser?
    private var services: [NetService] = []
    private var delay: Task<Void, Never>?

    func start() {
        guard browser == nil else { return }
        let b = NetServiceBrowser()
        browser = b
        search = .looking
        // Keep listening for a computer whose pairing window hasn't been opened yet.
        delay = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(6)) } catch { return }
            self?.search = .stillLooking
        }
        b.delegate = self
        b.searchForServices(ofType: "_glide._tcp.", inDomain: "local.")
    }

    func restart() { stop(); start() }

    func stop() {
        delay?.cancel()
        delay = nil
        browser?.delegate = nil
        browser?.stop()
        browser = nil
        services.forEach { $0.delegate = nil; $0.stop() }
        services = []
        list = NearbyList()
    }

    private func remove(_ service: NetService) {
        service.delegate = nil
        service.stop()
        services.removeAll { $0 === service }
        list.remove(name: service.name)
    }
}

// The run loop of the main thread calls these.
extension Nearby: NetServiceBrowserDelegate, NetServiceDelegate {
    nonisolated func netServiceBrowser(_ browser: NetServiceBrowser, didNotSearch errorDict: [String: NSNumber]) {
        let code = errorDict[NetService.errorCode]?.intValue ?? 0
        MainActor.assumeIsolated {
            guard browser === self.browser else { return }
            viewerLog("nearby computers: error \(code)")
            stop()
            search = code == -65570 ? .blocked : .failed  // kDNSServiceErr_PolicyDenied
        }
    }

    nonisolated func netServiceBrowser(_ browser: NetServiceBrowser, didFind service: NetService, moreComing: Bool) {
        MainActor.assumeIsolated {
            guard browser === self.browser, services.count < NearbyList.most, !services.contains(service) else { return }
            services.append(service)
            service.delegate = self
            service.resolve(withTimeout: 5)
        }
    }

    nonisolated func netServiceBrowser(_ browser: NetServiceBrowser, didRemove service: NetService, moreComing: Bool) {
        MainActor.assumeIsolated {
            guard browser === self.browser, let current = services.first(where: { $0 == service }) else { return }
            remove(current)
        }
    }

    nonisolated func netService(_ sender: NetService, didNotResolve errorDict: [String: NSNumber]) {
        MainActor.assumeIsolated {
            guard services.contains(where: { $0 === sender }) else { return }
            remove(sender)
        }
    }

    nonisolated func netServiceDidResolveAddress(_ sender: NetService) {
        MainActor.assumeIsolated {
            guard services.contains(where: { $0 === sender }) else { return }
            list.add(name: sender.name, host: sender.hostName, port: sender.port)
        }
    }
}

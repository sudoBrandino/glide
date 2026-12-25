import Foundation
import GlideCore
import Network

/// Connects to a computer whose address has no port: to every system's port at once. The first answer that
/// counts (`PortRace`) becomes the connection; the others are closed before anything is sent.
final class PortFinder {
    private let queue: DispatchQueue
    private var race = PortRace()
    private var connections: [UInt16: NWConnection] = [:]
    private var graceRuns = false
    private var done: ((NWConnection, UInt16)?) -> Void
    /// Nobody answered because the name isn't known.
    private(set) var nameUnknown = false

    /// `done` is called once, on the main thread, with a connection started on `queue`, or nil when nobody
    /// answered. Not after `cancel`.
    init(host: String, queue: DispatchQueue, done: @escaping ((NWConnection, UInt16)?) -> Void) {
        self.queue = queue
        self.done = done
        for p in PortRace.ports {
            guard let port = NWEndpoint.Port(rawValue: p) else { continue }
            let c = NWConnection(host: NWEndpoint.Host(host), port: port, using: SecureChannel.tcpParameters())
            connections[p] = c
            c.stateUpdateHandler = { [weak self] st in
                switch st {
                case .ready: DispatchQueue.main.async { self?.heard(p, answers: true) }
                case .failed(let e), .waiting(let e):
                    DispatchQueue.main.async {
                        if e.nameUnknown { self?.nameUnknown = true }
                        self?.heard(p, answers: false)
                    }
                default: break
                }
            }
        }
        for c in connections.values { c.start(queue: queue) }
    }

    func cancel() {
        done = { _ in }
        closeAll()
    }

    private func heard(_ port: UInt16, answers: Bool) {
        let r = race.heard(port, answers: answers)
        if r == .wait, answers, !graceRuns {
            graceRuns = true
            DispatchQueue.main.asyncAfter(deadline: .now() + PortRace.grace) { [weak self] in
                if let self { self.finish(self.race.settled) }
            }
        }
        finish(r)
    }

    private func finish(_ r: PortRace.Result) {
        let tell = done
        switch r {
        case .wait: return
        case .nobody: cancel(); tell(nil)
        case let .found(port):
            let c = connections.removeValue(forKey: port)
            c?.stateUpdateHandler = nil
            cancel()
            tell(c.map { ($0, port) })
        }
    }

    private func closeAll() {
        for c in connections.values {
            c.stateUpdateHandler = nil
            c.cancel()
        }
        connections = [:]
    }
}

extension NWError {
    /// For people: "Connection refused", not "POSIXErrorCode(rawValue: 61): Connection refused".
    var words: String {
        if case let .posix(code) = self { return String(cString: strerror(code.rawValue)) }
        return "\(self)"
    }

    /// DNS answered that there is no such name; not "DNS didn't answer".
    var nameUnknown: Bool {
        guard case let .dns(code) = self else { return false }
        return code == -65554 || code == -65538  // kDNSServiceErr_NoSuchRecord, kDNSServiceErr_NoSuchName
    }
}

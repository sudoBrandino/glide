import Foundation
import GlideCore
import Network

/// Connects to a computer whose address has no port: to every system's port at once. The first answer that counts
/// (`PortRace`) becomes the connection; the others are closed before anything is sent. Everything runs on `queue`.
final class PortFinder: @unchecked Sendable {
    enum Result { case found(NWConnection, UInt16), nobody(refused: Bool, keptOut: Bool) }

    private let queue: DispatchQueue
    private var race = PortRace()
    private var connections: [UInt16: NWConnection] = [:]
    private var graceRuns = false, refused = false, keptOut = false
    private var done: ((Result) -> Void)?

    /// `done` is called once, with a connection that is ready. Not after `cancel`.
    init(host: String, queue: DispatchQueue, done: @escaping (Result) -> Void) {
        self.queue = queue
        self.done = done
        for p in PortRace.ports {
            guard let port = NWEndpoint.Port(rawValue: p) else { continue }
            let c = NWConnection(host: NWEndpoint.Host(host), port: port, using: SecureChannel.tcpParameters())
            connections[p] = c
            c.stateUpdateHandler = { [weak self, weak c] st in
                guard let self, let c else { return }
                switch st {
                case .ready: self.heard(p, answers: true)
                case let .failed(e), let .waiting(e):
                    if SessionLink.isRefusal(e) { self.refused = true }
                    if SessionLink.isKeptOut(c) { self.keptOut = true }
                    self.heard(p, answers: false)
                default: break
                }
            }
        }
        for c in connections.values { c.start(queue: queue) }
    }

    func cancel() {
        done = nil
        for c in connections.values {
            c.stateUpdateHandler = nil
            c.cancel()
        }
        connections = [:]
    }

    private func heard(_ port: UInt16, answers: Bool) {
        let r = race.heard(port, answers: answers)
        if r == .wait, answers, !graceRuns {
            graceRuns = true
            queue.asyncAfter(deadline: .now() + PortRace.grace) { [weak self] in
                if let self { self.finish(self.race.settled) }
            }
        }
        finish(r)
    }

    private func finish(_ r: PortRace.Result) {
        guard let tell = done else { return }
        switch r {
        case .wait: return
        case .nobody:
            cancel()
            tell(.nobody(refused: refused, keptOut: keptOut))
        case let .found(port):
            guard let c = connections.removeValue(forKey: port) else { return }
            c.stateUpdateHandler = nil
            cancel()
            tell(.found(c, port))
        }
    }
}

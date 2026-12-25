import Foundation
import Network

// What only Apple's systems have: everything else in this folder runs, and is tested, on Linux too.

extension AwayLine {
    /// The system's WebSocket: its proxy settings, and its trusted certificates.
    public static let sockets: CloudWebSocketFactory = URLSessionWebSocket.factory
}

extension AwayCarrier {
    /// The session's end of the carrier: a local TCP connection, ready and started on `sessionQueue`, without
    /// a state handler. `ready` runs on `sessionQueue`. nil = this computer refused it; the call is then over.
    public func connect(sessionQueue: DispatchQueue, ready: @escaping (NWConnection?) -> Void) {
        queue.async { [self] in
            guard !isOver, let door = AwayDoor(queue: queue, connected: { [self] in attach(AwayStream(fd: $0, queue: queue)) }) else {
                end()
                return sessionQueue.async { ready(nil) }
            }
            let tcp = NWProtocolTCP.Options()
            tcp.noDelay = true
            let c = NWConnection(host: .ipv4(.loopback), port: NWEndpoint.Port(rawValue: door.port)!, using: NWParameters(tls: nil, tcp: tcp))
            var told = false  // on `sessionQueue`
            func done(_ ok: Bool) {
                guard !told else { return }
                told = true
                c.stateUpdateHandler = nil
                if ok { return ready(c) }
                c.cancel()
                queue.async { door.stop(); self.end() }
                ready(nil)
            }
            c.stateUpdateHandler = { st in
                switch st {
                case .ready:
                    guard case let .hostPort(_, port)? = c.currentPath?.localEndpoint else { return done(false) }
                    self.queue.async { door.expect(port.rawValue) }
                    done(true)
                case .failed, .waiting, .cancelled: done(false)
                default: break
                }
            }
            c.start(queue: sessionQueue)
            sessionQueue.asyncAfter(deadline: .now() + 5) { done(false) }
            queue.asyncAfter(deadline: .now() + 6) { door.stop() }  // normally long done
        }
    }
}

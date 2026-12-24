import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// Why there is no connection to the server.
public enum AwayNoLine: Error, Equatable, Sendable, CustomStringConvertible {
    /// The server doesn't accept the link's key.
    case key
    /// It doesn't want more connections now.
    case tooMany
    /// Something answered, but it isn't a meeting point.
    case notOne
    case network(String)

    public var description: String {
        switch self {
        case .key: return "the server doesn't accept this link any more"
        case .tooMany: return "the server has too many connections right now"
        case .notOne: return "this isn't a Glide meeting point"
        case let .network(e): return "can't reach the server: \(e)"
        }
    }
}

/// This computer's connection to a meeting point (docs/AWAY_PROTOCOL.md §3), shared by its calls.
/// Everything happens on `queue`; its functions are called there, too.
public final class AwayLine: @unchecked Sendable {
    /// What a call hears from the server.
    enum Event {
        case answer(Data)
        case data([Data])
        /// The call is over at the server. nil = the connection to it is.
        case end(AwayWire.End?)
    }

    static let ping: TimeInterval = 25, silence: TimeInterval = 60, welcomeWithin: TimeInterval = 10
    /// Packets that wait for the server; more are dropped, and the tunnel sends them again.
    static let maxQueue = 512 * 1024
    /// Messages given to the system at once. The others stay here, where packets still join them.
    private static let maxAtOnce = 4

    let queue: DispatchQueue
    private(set) var welcome = AwayWire.Welcome(relays: false, relayKbps: 0, stun: [])
    private let ws: CloudWebSocket
    private var opened: ((Result<AwayLine, AwayNoLine>) -> Void)?
    /// A ring that arrived: the call's number, the box and the sealed ring. Only for a computer that waits for calls.
    var onRing: ((UInt32, Data, Data) -> Void)?
    /// The connection has ended. Once.
    var onGone: (() -> Void)?

    private var out: [Data] = []
    private var outBytes = 0, sending = 0
    /// Close when everything has been sent.
    private var last = false
    private var calls: [UInt32: (Event) -> Void] = [:]
    private var nextCall: UInt32 = 0
    private var heard = DispatchTime.now()
    private(set) var isGone = false

    /// Connects. `done` is called once, on `queue`; the returned line can be closed before that.
    @discardableResult
    static func open(_ link: AwayLink, queue: DispatchQueue, factory: CloudWebSocketFactory, done: @escaping (Result<AwayLine, AwayNoLine>) -> Void) -> AwayLine {
        var r = URLRequest(url: URL(string: "\(link.tls ? "wss" : "ws")://\(link.origin)/v1/meet")!)
        r.setValue("Bearer \(link.key)", forHTTPHeaderField: "Authorization")
        // Says no more about this computer than it must.
        r.setValue("Glide", forHTTPHeaderField: "User-Agent")
        r.timeoutInterval = silence
        let line = AwayLine(factory(r), queue)
        line.opened = done
        line.ws.start()
        line.receive()
        queue.asyncAfter(deadline: .now() + welcomeWithin) { [weak line] in
            if line?.opened != nil { line?.fail(.network("it doesn't answer")) }
        }
        return line
    }

    private init(_ ws: CloudWebSocket, _ queue: DispatchQueue) { (self.ws, self.queue) = (ws, queue) }

    private func fail(_ why: AwayNoLine) {
        let f = opened
        opened = nil
        close()
        f?(.failure(why))
    }

    private static func why(_ status: Int?, _ e: Error) -> AwayNoLine {
        switch status {
        case 401: return .key
        case 429, 503: return .tooMany
        // A proxy whose server is down says 502 or 504.
        case let s? where s >= 500: return .network("HTTP \(s)")
        case .some: return .notOne
        case nil: return .network(e.localizedDescription)
        }
    }

    // MARK: Receiving

    private func receive() {
        // Strong: a line lives until it is closed.
        ws.receive { r in self.queue.async { self.received(r) } }
    }

    private func received(_ r: Result<WSMessage, Error>) {
        guard !isGone else { return }
        heard = .now()
        switch r {
        case let .failure(e): return opened != nil ? fail(Self.why(ws.upgradeStatus, e)) : close()
        case .success(.text): if opened != nil { return fail(.notOne) }
        case let .success(.binary(b)):
            let m = AwayWire.fromServer(b)
            if let f = opened {
                guard case let .welcome(w)? = m else { return fail(.notOne) }
                (welcome, opened) = (w, nil)
                keepUp()
                f(.success(self))
            } else {
                guard let m else { return close() }
                handle(m)
            }
        }
        if !isGone { receive() }
    }

    private func handle(_ m: AwayWire.FromServer) {
        switch m {
        case let .ring(call, box, sealed): onRing?(call, box, sealed)
        case let .answer(call, sealed): calls[call]?(.answer(sealed))
        case let .data(call, packets): calls[call]?(.data(packets))
        case let .end(call, why): calls.removeValue(forKey: call)?(.end(why))
        case .welcome, .other: break
        }
    }

    private func keepUp() {
        queue.asyncAfter(deadline: .now() + Self.ping) { [weak self] in
            guard let self, !self.isGone else { return }
            if DispatchTime.now() > self.heard + Self.silence { return self.close() }
            self.say(Data())
            self.keepUp()
        }
    }

    // MARK: Calls

    func close() {
        guard !isGone else { return }
        isGone = true
        ws.close(code: 1000)
        let all = calls.values
        (calls, out, onRing) = ([:], [], nil)
        all.forEach { $0(.end(nil)) }
        onGone?()
        onGone = nil
    }
    /// As `close`, but sends what is in the queue first.
    func closeAfterTheRest() {
        last = true
        send()
    }

    /// Where this computer waits, replacing what it said before.
    func wait(in boxes: [Data]) { say(AwayWire.wait(Array(boxes.prefix(AwayWire.maxBoxes)))) }

    /// Rings. What comes back goes to `on`; the call ends with `hangUp`.
    func ring(_ box: Data, _ sealed: Data, on: @escaping (Event) -> Void) -> UInt32 {
        nextCall = (nextCall + 1) & 0x7fff_ffff  // the upper half is the server's
        let call = nextCall
        take(call, on: on)
        say(AwayWire.ring(call, box: box, sealed: sealed))
        return call
    }
    /// From now on, `on` hears of this call.
    func take(_ call: UInt32, on: @escaping (Event) -> Void) {
        if isGone { on(.end(nil)) } else { calls[call] = on }
    }
    func answer(_ call: UInt32, _ sealed: Data) { say(AwayWire.answer(call, sealed: sealed)) }
    func hangUp(_ call: UInt32) {
        if calls.removeValue(forKey: call) != nil { say(AwayWire.end(call, reason: 3)) }
    }

    /// Ends a call that wasn't taken, so that it doesn't keep a place at the server.
    func refuse(_ call: UInt32) { say(AwayWire.end(call, reason: 3)) }

    /// Queues a tunnel packet, or drops it.
    func packet(_ call: UInt32, _ packet: Data) {
        guard !isGone, outBytes + packet.count <= Self.maxQueue else { return }
        let start = AwayWire.start(0x04, call)
        if let last = out.last, last.starts(with: start) {
            let i = out.count - 1
            var m = out[i]
            out[i] = Data()  // so that `m` can grow in place
            let added = AwayWire.addData(&m, call, packet)
            out[i] = m
            if added { outBytes += 2 + packet.count; return send() }
        }
        var m = Data(capacity: 1300)
        _ = AwayWire.addData(&m, call, packet)
        put(m)
    }

    private func say(_ m: Data) {
        // Calls are few and limited: this many small messages never wait for a server that works.
        if !isGone, outBytes + m.count <= 2 * Self.maxQueue { put(m) }
    }
    private func put(_ m: Data) {
        out.append(m)
        outBytes += m.count
        send()
    }

    private func send() {
        while !isGone, sending < Self.maxAtOnce, !out.isEmpty {
            let m = out.removeFirst()
            outBytes -= m.count
            sending += 1
            // An empty one is the ping.
            ws.send(m.isEmpty ? .text("ping") : .binary(m)) { e in
                self.queue.async {
                    self.sending -= 1
                    if e != nil { self.close() } else { self.send() }
                }
            }
        }
        if last, out.isEmpty, sending == 0 { close() }
    }
}

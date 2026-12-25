import Foundation

/// The viewer's UDP video paths of one connection: a socket and an `UdpVideoReceiver` for each
/// offer it takes (PROTOCOL.md §9). Everything runs on the connection's own queue, so configs and
/// path changes from TCP and the frames from UDP are in order without a lock. Only `stop` may be
/// called from elsewhere.
public final class UdpViewer: @unchecked Sendable {
    private final class Path {
        let receiver: UdpVideoReceiver
        let socket: UdpSocket
        let host: UdpPeer
        let timer: DispatchSourceTimer
        var pumping = false, strangers = false
        init(_ r: UdpVideoReceiver, _ s: UdpSocket, _ h: UdpPeer, _ t: DispatchSourceTimer) { receiver = r; socket = s; host = h; timer = t }
        deinit { timer.cancel(); socket.close() }
    }

    private let queue: DispatchQueue
    private let send: (UdpPathMessage) -> Void
    private var path: Path?
    private var lastEpoch: UInt16 = 0
    private var stopped = false

    /// The video comes over UDP: frames still on TCP are old.
    public private(set) var active = false
    /// Seconds since something of the host's arrived on the path; nil = no path.
    public var secondsSinceLastReceive: TimeInterval? {
        path.map { p in
            let now = hostTimeMicros()
            return now > p.receiver.heardUs ? Double(now - p.receiver.heardUs) / 1e6 : 0
        }
    }
    /// A whole `VideoFrame` message, in order.
    public var onFrame: ((Data) -> Void)?
    public var onPath: ((_ udp: Bool) -> Void)?
    public var onReceived: ((_ bytes: Int) -> Void)?
    public var onLoss: ((_ frames: Int, _ resyncs: Int) -> Void)?
    public var log: ((String) -> Void)?
    /// In a session from anywhere: the tunnel's local port that stands for the host, for this viewer's socket
    /// on the given port (`AwayCarrier.videoPort`).
    public var tunnelPort: ((UInt16) -> UInt16?)?
    /// The interface that the TCP connection uses around a VPN (`DirectWay`).
    public var interface: String?

    /// `send` puts a message on the TCP connection.
    public init(queue: DispatchQueue, send: @escaping (UdpPathMessage) -> Void) {
        self.queue = queue
        self.send = send
    }

    /// Ends the path without a word: the connection is over.
    public func stop() {
        queue.async { [self] in
            stopped = true
            path = nil
            active = false
        }
    }

    /// `UdpOffer` or `VideoPath`. `hostIP`: the TCP connection's peer.
    public func handle(_ m: UdpPathMessage, hostIP: String?) {
        guard !stopped else { return }
        switch m {
        case .offer: offered(m, hostIP)
        case let .videoPath(way, epoch, first):
            guard let p = path else { send(.close(epoch: 0, reason: UdpPathMessage.closeProtocol)); return }
            pump(p)  // the frames before the change come first
            let over = p.receiver.path(udp: way == UdpPathMessage.pathUDP, epoch: epoch, firstSeq: first, nowUs: hostTimeMicros())
            deliver(p)
            if over { path = nil } else { pump(p) }
        case .answer, .close: break  // a viewer's own
        }
    }

    /// A message of this section that doesn't decode.
    public func malformed(type: UInt8) {
        guard !stopped else { return }
        if type == UdpPathMessage.offerType {
            offered(nil, nil)
        } else if let p = path {
            p.receiver.fail(UdpPathMessage.closeProtocol)
            deliver(p)
        } else {
            send(.close(epoch: 0, reason: UdpPathMessage.closeProtocol))
        }
    }

    /// Before a `VideoConfig` from TCP is applied: the last frames of the old one.
    public func config() {
        guard let p = path else { return }
        pump(p)
        p.receiver.config()
        deliver(p)
    }

    private func offered(_ m: UdpPathMessage?, _ hostIP: String?) {
        path = nil
        if active {
            active = false
            log?("video path: TCP (new offer)")
            onPath?(false)
        }
        do {
            guard let m, let r = UdpVideoReceiver(offer: m, lastEpoch: lastEpoch, nowUs: hostTimeMicros()),
                  case let .offer(_, port, conn, _, _, _) = m else { throw UdpSocket.Failure.socket("not an offer this version knows") }
            guard let hostIP else { throw UdpSocket.Failure.socket("the computer's address is unknown") }
            let socket = try UdpSocket(port: 0, interface: interface, sendBuffer: 256 << 10, receiveBuffer: 8 << 20, queue: queue)
            let to = tunnelPort.map { $0(socket.port) } ?? port
            guard let to, let host = UdpPeer.make(ip: hostIP, port: to, family: socket.family) else { throw UdpSocket.Failure.socket("can't send to \(hostIP)") }
            let p = Path(r, socket, host, DispatchSource.makeTimerSource(flags: .strict, queue: queue))
            path = p
            socket.onSendError = { [weak self] e in self?.log?("UDP video: \(e)") }
            socket.register(connId: conn) { [weak self, weak p] d, from in
                guard let self, let p else { return }
                self.heard(d, from, p)
            }
            p.timer.setEventHandler { [weak self, weak p] in if let self, let p { self.pump(p) } }
            p.timer.schedule(deadline: .distantFuture)
            p.timer.activate()
            send(.answer(status: UdpPathMessage.accept, port: socket.port))
            pump(p)
        } catch {
            path = nil
            log?("UDP video: declined: \(error)")
            send(.answer(status: UdpPathMessage.decline, port: 0))
        }
    }

    private func heard(_ d: Data, _ from: UdpPeer, _ p: Path) {
        // The host's own datagrams: IP and port only (an IPv6 source may carry a flow label).
        guard from == p.host || (from.port == p.host.port && from.ip == p.host.ip) else {
            if !p.strangers { log?("UDP video: ignoring packets outside the offered endpoint") }
            p.strangers = true
            return
        }
        onReceived?(d.count)
        p.receiver.receive(d, nowUs: hostTimeMicros())
        guard !p.pumping else { return }
        p.pumping = true
        queue.async { [weak self, weak p] in if let self, let p { self.pump(p) } }
    }

    /// Reads what the socket holds, then runs the timers: after a stall the datagrams that
    /// complete a frame are already here, and giving up first would lose it.
    private func pump(_ p: Path) {
        guard p === path else { return }
        p.pumping = true  // `heard` needn't ask for another one
        let empty = p.socket.read(max: 64)
        p.pumping = false
        if empty { p.receiver.tick(nowUs: hostTimeMicros()) } else { p.receiver.tickBacklog(nowUs: hostTimeMicros()) }
        deliver(p)
        guard p === path else { return }
        if empty {
            let now = hostTimeMicros()
            p.timer.schedule(deadline: .now() + .microseconds(Int(p.receiver.nextWakeUs(nowUs: now) - now)), leeway: .microseconds(500))
        } else {
            p.pumping = true
            queue.async { [weak self, weak p] in if let self, let p { self.pump(p) } }
        }
    }

    private func deliver(_ p: Path) {
        let r = p.receiver
        r.reportLoss()
        let events = r.events
        r.events.removeAll()
        lastEpoch = r.lastEpoch
        for e in events {
            switch e {
            case let .send(d): p.socket.send(d, to: p.host)
            case let .video(d): onFrame?(d)
            case let .loss(frames, resyncs): onLoss?(frames, resyncs)
            case let .path(on):
                active = on
                log?("video path: \(on ? "UDP" : "TCP")")
                onPath?(on)
            case let .close(epoch, reason):
                log?("UDP video: closing the path (\(UdpPathMessage.closeReasonText(reason)))")
                send(.close(epoch: epoch, reason: reason))
            }
        }
    }
}

import Dispatch
import Foundation

/// One call's sockets around its `AwayTunnel`. The session's end is a normal local TCP connection (as for
/// Glide Cloud, `RelayBridge`), so the session code doesn't know the difference.
///
/// UDP video goes beside the tunnel: the session sends its datagrams to a local UDP socket here (the
/// *shuttle*), and they travel as they are on the direct path.
///
/// Everything happens on `queue`, the line's. The functions for the session can be called from anywhere
/// else, never from `queue`.
public final class AwayCarrier: @unchecked Sendable {
    /// How long the end of a session may take to reach the other side.
    private static let linger = 30 * awaySecond, lingerGone = 5 * awaySecond
    private static let stunTries = [0.5, 1, 1.5]

    let queue: DispatchQueue
    private let line: AwayLine
    private let call: UInt32
    /// The connection to the server is for this call only.
    private let viewer: Bool
    private let tunnel: AwayTunnel
    private let timer: DispatchSourceTimer
    private var timerAt = Us.max
    private var closeAt = Us.max

    private var app: AwayStream?
    /// From the session, and not in the tunnel yet.
    private var rest = Data()
    private var appHasFinished = false, toldAppEnd = false, toldTunnelEnd = false, appBusy = false
    /// The session is gone: what still arrives for it is dropped.
    private var appGone = false

    private var udp4: AwayUdp?, udp6: AwayUdp?
    private var shuttle: AwayUdp?
    private var appPort: UInt16 = 0
    private var mine: [AwayAddress] = []
    private var questions: [(id: Data, server: AwayAddress, answered: Bool)] = []
    /// Raised when addresses are looked for again.
    private var search = 0
    private var flushing = false
    private var done = false
    private var whenOver: [() -> Void] = []

    /// A call that both sides agreed to.
    init(line: AwayLine, call: UInt32, viewer: Bool, keys: AwayPair.TunnelKeys) {
        (queue, self.line, self.call, self.viewer) = (line.queue, line, call, viewer)
        tunnel = AwayTunnel(Self.now(), viewer: viewer, relays: line.welcome.relays, relayKbps: line.welcome.relayKbps, keys: keys)
        timer = DispatchSource.makeTimerSource(flags: .strict, queue: queue)
        // Strong: a carrier lives until its call is over.
        timer.setEventHandler { self.timerAt = .max; self.flush() }
        timer.schedule(deadline: .now())
        timer.resume()
    }

    private static func now() -> Us { DispatchTime.now().uptimeNanoseconds / 1000 }

    // MARK: For the session

    /// The other computer's address while the session runs directly between the two.
    public var direct: AwayAddress? { queue.sync { tunnel.direct } }

    /// Where the session sends its UDP video to, on 127.0.0.1, as if the other side were there.
    /// `port` is that of the session's own UDP socket: nobody else may use this. nil = no UDP here.
    public func videoPort(for port: UInt16) -> UInt16? {
        queue.sync {
            guard !done else { return nil }
            appPort = port
            if shuttle == nil { shuttle = AwayUdp(v6: false, loopback: true, queue: queue) { [weak self] in self?.video($0) } }
            return shuttle?.port
        }
    }

    /// Ends the call at once.
    public func close() { queue.async { self.end() } }

    /// Asks `off` every second whether the call has to end, until it is over.
    public func end(when off: @escaping () -> Bool, every: TimeInterval = 1) {
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + every) { [weak self] in
            guard let self, !self.queue.sync(execute: { self.done }) else { return }
            if off() { return self.close() }
            self.end(when: off, every: every)
        }
    }
    /// `f` runs on the carrier's queue when the call is over; at once if it is already.
    public func onOver(_ f: @escaping () -> Void) { queue.async { if self.done { f() } else { self.whenOver.append(f) } } }

    // MARK: On `queue`

    var isOver: Bool { done }
    /// The other side has proven that it is there.
    var isAwake: Bool { tunnel.awake }

    func end() {
        tunnel.close(.done)
        flush()
    }

    /// The session's connection.
    func attach(_ s: AwayStream) {
        guard !done else { return s.stop() }
        app = s
        s.heard = { [weak self] d in
            guard let self else { return }
            if d.isEmpty { self.appHasFinished = true } else { self.rest = d }
            self.flush()
        }
        s.written = { [weak self] in
            self?.appBusy = false
            self?.flush()
        }
        s.gone = { [weak self] in
            guard let self else { return }
            (self.appBusy, self.appGone) = (false, true)
            self.closeAt = min(self.closeAt, Self.now() + Self.lingerGone)
            self.flush()
        }
        s.more()
        flush()
    }

    /// The line's side of the call (`AwayLine.take`).
    func hear(_ e: AwayLine.Event) {
        switch e {
        case .answer: return
        case let .data(packets): for p in packets { tunnel.received(Self.now(), from: .relay, p) }
        case .end: tunnel.relayGone()
        }
        flush()
    }

    /// Moves what can move, and sends what is due. After everything that changes the tunnel.
    private func flush() {
        guard !done, !flushing else { return }
        flushing = true
        defer { flushing = false }
        if Self.now() >= closeAt { tunnel.close(.done) }
        fromApp()
        toApp()
        while true {
            while let (way, packet) = tunnel.poll(Self.now()) {
                switch way {
                case .relay: line.packet(call, packet)
                case let .direct(a): send(packet, to: a)
                }
            }
            // Packets on their way make room for more.
            let had = rest.count
            fromApp()
            if rest.count == had { break }
        }
        if tunnel.over != nil { return over() }
        if tunnel.wantsAddresses() { findAddresses() }
        let at = min(tunnel.wake(Self.now()), closeAt)
        if at != timerAt {
            timerAt = at
            let now = Self.now()
            let wait = min(max(at > now ? at - now : 0, 50), awaySecond)
            timer.schedule(deadline: .now() + .microseconds(Int(wait)), leeway: .microseconds(200))
        }
    }

    private func fromApp() {
        guard let app else { return }
        if !rest.isEmpty {
            let took = tunnel.write(rest)
            if took > 0 { rest = took == rest.count ? Data() : Data(rest.dropFirst(took)) }
        }
        guard rest.isEmpty else { return }
        if !appHasFinished {
            app.more()
        } else if !toldTunnelEnd {
            toldTunnelEnd = true
            tunnel.finish()
            closeAt = min(closeAt, Self.now() + Self.linger)
        }
    }

    private func toApp() {
        guard let app else { return }
        while tunnel.readable > 0, !appBusy {
            let d = tunnel.read(max: 64 * 1024)
            if !appGone { appBusy = !app.write(d) }
        }
        if tunnel.ended, !appBusy, !toldAppEnd {
            toldAppEnd = true
            app.finish()
        }
    }

    private func over() {
        done = true
        let clean = tunnel.over == .done
        timer.cancel()
        timer.setEventHandler {}
        [udp4, udp6, shuttle].forEach { $0?.stop() }
        search += 1
        line.hangUp(call)
        if viewer { line.closeAfterTheRest() }
        if let app {
            app.heard = { _ in }
            if clean, appBusy, !appGone {
                // The last bytes are still on their way to the session.
                app.written = { app.stop() }
                app.gone = { app.stop() }
                queue.asyncAfter(deadline: .now() + 5) { app.stop() }
            } else {
                app.stop()
            }
        }
        app = nil
        let all = whenOver
        whenOver = []
        all.forEach { $0() }
    }

    // MARK: UDP

    private func send(_ d: Data, to a: AwayAddress) { (a.isIPv6 ? udp6 : udp4)?.send(d, to: a) }

    private func heard(_ all: [(AwayAddress, Data)]) {
        guard !done else { return }
        for (from, d) in all {
            if d.first == AwayWire.marker {
                tunnel.received(Self.now(), from: .direct(from), d)
            } else if d.first == UdpVideo.marker {
                if appPort != 0, tunnel.knows(from) { shuttle?.send(d, to: AwayAddress(ip: [127, 0, 0, 1], port: appPort)) }
            } else if AwayStun.isMessage(d) {
                answered(d)
            }
        }
        flush()
    }

    /// The session's video datagrams, on their way out.
    private func video(_ all: [(AwayAddress, Data)]) {
        guard !done, let to = tunnel.direct else { return }
        for (from, d) in all where from.port == appPort && from.isLoopback && d.first == UdpVideo.marker {
            tunnel.videoSent(Self.now())
            send(d, to: to)
        }
    }

    // MARK: This computer's addresses

    /// Whenever the tunnel asks for it: opens the sockets, and finds out where this computer can be reached.
    private func findAddresses() {
        let hear: ([(AwayAddress, Data)]) -> Void = { [weak self] in self?.heard($0) }
        if udp4 == nil { udp4 = AwayUdp(v6: false, queue: queue, heard: hear) }
        if udp6 == nil { udp6 = AwayUdp(v6: true, queue: queue, heard: hear) }
        mine = [(udp4, false), (udp6, true)].compactMap { u, v6 in
            u.flatMap { u in AwayAddress.own(v6: v6).map { AwayAddress(ip: $0.ip, port: u.port) } }
        }.filter(\.maySend)
        tell()

        search += 1
        questions = []
        let this = search, names = line.welcome.stun
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            var servers: [AwayAddress] = []
            for name in names {
                guard let colon = name.lastIndex(of: ":"), let port = UInt16(name[name.index(after: colon)...]) else { continue }
                let all = AwayAddress.resolve(String(name[..<colon]), port: port).filter(\.mayAsk)
                servers += [false, true].compactMap { v6 in all.first { $0.isIPv6 == v6 } }
            }
            let found = servers
            self?.queue.async { [weak self] in
                guard let self, self.search == this, !self.done else { return }
                self.questions = found.map { (AwayPair.random().prefix(AwayStun.idSize), $0, false) }
                self.ask(this, try: 0)
            }
        }
    }

    private func ask(_ this: Int, try n: Int) {
        guard search == this, !done, n < Self.stunTries.count else { return }
        let left = questions.filter { q in !questions.contains { $0.answered && $0.server.isIPv6 == q.server.isIPv6 } }
        guard !left.isEmpty else { return }
        for q in left { send(AwayStun.question(q.id), to: q.server) }
        queue.asyncAfter(deadline: .now() + Self.stunTries[n]) { [weak self] in self?.ask(this, try: n + 1) }
    }

    private func answered(_ d: Data) {
        for i in questions.indices {
            guard let a = AwayStun.address(d, id: questions[i].id) else { continue }
            questions[i].answered = true
            if a.maySend, !mine.contains(a) {
                mine.append(a)
                tell()
            }
        }
    }

    private func tell() { tunnel.setAddresses(mine) }
}

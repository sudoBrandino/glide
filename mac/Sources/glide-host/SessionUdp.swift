import Foundation
import GlideCore

/// One UDP video path of a stream (PROTOCOL.md §9) around GlideCore's `UdpVideoSender`: the
/// offer with its own conn_id and keys, the answer, the pacer's timer and the socket I/O. A retry
/// is a new `SessionUdp` (a new offer). VideoLink decides what the stream carries and moves it
/// between TCP and UDP (`onPathUp`, `onFailed`).
///
/// Thread-safe: every sender call runs under `lock`, and datagrams go to the socket under it, so
/// they leave in the order the sender produced them. Callbacks run without the lock held.
final class SessionUdp: @unchecked Sendable {
    /// The stream's, for the log.
    let name: String
    let socket: UdpSocket
    let connId: UInt32
    private let keyH2C = UdpVideoSender.randomKey()
    private let keyC2H = UdpVideoSender.randomKey()
    /// The TCP peer's address (with its zone), where probes go at the answered port.
    private let peerIP: String
    private let lock = NSLock()
    private var sender: UdpVideoSender?
    private var stopped = false
    private var answered = false
    private let queue: DispatchQueue
    private let timer: DispatchSourceTimer

    /// The path came up: configs and VideoPath(1) on TCP, then `beginEpoch`.
    var onPathUp: (() -> Void)?
    /// The path failed or never came up (§9.1 step 5, §9.7): drop it; back to TCP if on UDP.
    /// `setup`: it never came up.
    var onFailed: ((_ why: String, _ setup: Bool) -> Void)?
    /// The rate controller picked a new encoder bitrate (bits/s).
    var onBitrate: ((Int) -> Void)?
    /// The next frame must be a resync point (coalesced by the sender).
    var onResyncNeeded: (() -> Void)?
    /// Frames whose last fragment was first sent: (tag, host µs).
    var onSent: (([(tag: UInt64, atUs: UInt64)]) -> Void)?
    /// The pipeline's current ceiling, read when the sender is made.
    var ceilingBps: () -> Int = { 20_000_000 }
    /// Gives the socket lease back (Server), once, when the path stops.
    var releaseSocket: ((UdpSocket) -> Void)?

    init(name: String, socket: UdpSocket, peerIP: String) {
        self.name = name
        self.socket = socket
        self.peerIP = peerIP
        connId = socket.newConnId()
        queue = DispatchQueue(label: "glide.udp.\(name.replacingOccurrences(of: " ", with: "."))", qos: .userInteractive)
        timer = DispatchSource.makeTimerSource(flags: .strict, queue: queue)
        timer.setEventHandler { [weak self] in self?.pump() }
        timer.schedule(deadline: .distantFuture)
        timer.resume()
        socket.register(connId: connId) { [weak self] dg, from in self?.received(dg, from: from) }
    }

    /// The UdpOffer for this path (§9.1 step 2).
    var offer: UdpPathMessage {
        .offer(version: UdpVideo.version, port: socket.port, connId: connId, maxDatagram: UdpVideo.defaultMaxDatagram, keyH2C: keyH2C, keyC2H: keyC2H)
    }

    /// The viewer accepted the offer: it holds the path's state until VideoPath(0) (§9.7).
    var accepted: Bool { lock.withLock { acceptedValue } }
    /// A UdpAnswer arrived (either way).
    var wasAnswered: Bool { lock.withLock { answered } }
    private var acceptedValue = false

    /// The viewer's UdpAnswer. Returns a line for the log and whether probing started (false:
    /// declined or unusable; the caller drops the path).
    func answer(status: UInt8, port: UInt16) -> (String, Bool) {
        let ceiling = ceilingBps()  // before the lock: it takes others
        lock.lock()
        defer { lock.unlock() }
        guard !stopped, !answered else { return ("ignored a second UdpAnswer for one offer", true) }
        answered = true
        guard status == UdpPathMessage.accept else { return ("the viewer declined UDP video; video stays on TCP", false) }
        guard let dest = UdpPeer.make(ip: peerIP, port: port, family: socket.family) else {
            return ("can't reach \(peerIP) port \(port) from the UDP socket; video stays on TCP", false)
        }
        acceptedValue = true
        sender = UdpVideoSender(connId: connId, keyH2C: keyH2C, keyC2H: keyC2H, destination: dest, ceilingBps: ceiling, nowUs: hostTimeMicros())
        queue.async { [weak self] in self?.pump() }
        return ("the viewer accepted UDP video at \(dest); probing from \(socket.address) port \(socket.port)", true)
    }

    /// Drops the path (VideoPath(0) sent, a failure, or the session ended): the keys and conn_id
    /// are forgotten (§9.6, §9.7).
    func stop() {
        let first = lock.withLock { () -> Bool in
            defer { stopped = true }
            sender?.close()
            sender = nil
            timer.cancel()
            return !stopped
        }
        guard first else { return }
        socket.unregister(connId: connId)
        releaseSocket?(socket)
    }

    // MARK: The frame stream (VideoLink, under its video lock)

    /// VideoPath(1, epoch, 0) goes out now: false if the path isn't up.
    func beginEpoch(_ epoch: UInt16) -> Bool {
        lock.withLock { sender?.beginEpoch(epoch, nowUs: hostTimeMicros()) ?? false }
    }

    /// Queues one VideoFrame; false if not streaming (or the epoch's msg_seq is used up).
    @discardableResult
    func enqueue(_ message: Data, resync: Bool, independent: Bool, tag: UInt64? = nil) -> Bool {
        let ok = lock.withLock { sender?.enqueue(message, resync: resync, independent: independent, tag: tag, nowUs: hostTimeMicros()) != nil }
        if ok { pump() }
        return ok
    }

    var epochExhausted: Bool { lock.withLock { sender?.epochExhausted ?? false } }
    var backedUp: Bool { lock.withLock { sender?.backedUp ?? false } }
    var keyframeUnsent: Bool { lock.withLock { sender?.keyframeUnsent ?? false } }

    /// Before the first epoch. `known`: what TCP showed about the line.
    func startRate(ceiling: Int, known: LineKnown) { lock.withLock { sender?.startRate(ceiling: ceiling, known: known) } }

    /// What the path showed about the line so far.
    var known: LineKnown? { lock.withLock { sender?.rate.known } }
    var knownElsewhere: LineKnown? { lock.withLock { sender?.rate.knownElsewhere } }
    /// The line is what limits the bitrate.
    var limited: Bool { lock.withLock { sender?.rate.limited ?? false } }

    /// A SetMode or a new capture. Returns the bitrate.
    func newCeiling(_ bps: Int) -> Int? {
        lock.withLock { sender?.newCeiling(bps) }
    }

    /// One log line: rtt, loss, delay, bitrate and counters.
    var summary: String? {
        lock.withLock {
            guard let s = sender else { return nil }
            let st = s.stats
            let loss = s.rate.loss.map { String(format: "%.1f%%", $0 * 100) } ?? "-"
            let rtt = s.srttUs.map { String(format: "%.1f ms", $0 / 1000) } ?? "-"
            let still = ", stood still \(st.stills) times (at most \(st.longestStillUs / 1000) ms)"
            return "udp: \(s.isStreaming ? "epoch \(s.epoch ?? 0)" : "\(s.phase)") to \(s.destination), rtt \(rtt), loss \(loss), queue delay "
                + String(format: "%.1f", Double(s.rate.delay) / 1000)
                + " ms, bitrate \(s.rate.bitrate / 1_000_000)/\(s.rate.ceiling / 1_000_000) Mbps, \(st.datagrams) datagrams (\(st.bytes / 1024) KiB, "
                + "\(st.retransmits) resent, \(st.tailProbes) tail probes), \(st.feedbacks) feedbacks with \(st.nackRanges) NACK ranges, "
                + "\(st.resyncRequests) resyncs, \(st.roams) address changes, \(st.rxDropped) received datagrams dropped" + still
        }
    }

    // MARK: I/O

    private func received(_ dg: Data, from: UdpPeer) {
        // Only an authenticated datagram can change anything: a forged one costs no pump.
        if lock.withLock({ sender?.receive(dg, from: from, nowUs: hostTimeMicros()) ?? false }) { pump() }
    }

    /// Polls the sender, sends what it releases, rearms the timer, then reports.
    private func pump() {
        lock.lock()
        guard !stopped, let s = sender else { lock.unlock(); return }
        let now = hostTimeMicros()
        let out = s.poll(nowUs: now)
        for d in out.datagrams { socket.send(d.data, to: d.to) }
        let next = s.nextWakeUs(nowUs: hostTimeMicros())
        let srtt = s.srttUs
        // Rearmed under the lock, so a pump with an older deadline can't overwrite a newer one.
        let delay = next > now ? next - now : 0
        timer.schedule(deadline: .now() + .microseconds(Int(min(delay, 1_000_000))), leeway: .microseconds(200))
        lock.unlock()
        if !out.sent.isEmpty { onSent?(out.sent) }
        for e in out.events {
            switch e {
            case .pathUp:
                log("\(name): udp: path up (rtt \(srtt.map { String(format: "%.1f ms", $0 / 1000) } ?? "-"))")
                onPathUp?()
            case let .setupFailed(why): onFailed?(why, true)
            case let .failed(why): onFailed?(why, false)
            case let .bitrate(bps): onBitrate?(bps)
            case .resyncNeeded: onResyncNeeded?()
            }
        }
    }
}

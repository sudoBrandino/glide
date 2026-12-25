import Foundation
import GlideCore
import Network

/// One stream's encoded pictures on their way to the viewer: the queue in front of the connection, the
/// UDP path (PROTOCOL.md §9) and the backpressure. The main stream has one, and every extra stream its
/// own (§13), whose messages travel in a StreamData.
final class VideoLink: @unchecked Sendable {
    /// For the log: "session 3", "session 3 display 1".
    let name: String
    private let sessionId: Int
    /// 0 = the main stream.
    let stream: UInt8
    private let channel: SecureChannel
    /// The session's queue.
    private var queue: DispatchQueue { channel.queue }
    /// The pictures' source.
    var pipeline: () -> VideoPipeline? = { nil }
    var isOver: () -> Bool = { false }
    /// As `Session.send(_:)`: a managed session's permissions decide what the host may send.
    var maySend: (HostMessage) -> Bool = { _ in true }
    /// The viewer asked for FrameTiming messages (§3.4). Main stream only.
    var timing: () -> Bool = { false }
    /// The video moved to UDP, or back. Session queue.
    var onPath: (_ udp: Bool) -> Void = { _ in }
    /// Leases the server's UDP socket on a local address (nil: none bound), and gives a lease back.
    var udpSocket: (_ localIP: String) -> UdpSocket? = { _ in nil }
    var releaseUdpSocket: (UdpSocket) -> Void = { $0.close() }
    /// Every new picture (§13, *When it gets tight*): whether it had to wait. Set while the session has
    /// extra streams. Pipeline queue.
    var onPicture: ((_ short: Bool) -> Void)? {
        get { videoLock.withLock { onPictureValue } }
        set { videoLock.withLock { onPictureValue = newValue } }
    }
    private var onPictureValue: ((Bool) -> Void)?
    /// Why the session's video can't go over UDP; nil = it can.
    var udpRefusal: () -> String? = { nil }
    /// The session runs over a meeting point: its tunnel (docs/AWAY_PROTOCOL.md §4.5). Main stream only: the
    /// tunnel carries the UDP of one stream, and the others stay in its TCP.
    var away: () -> AwayCarrier? = { nil }

    private var frameId: UInt32 = 0
    /// Encoded video not yet on the wire (GlideCore VideoSendQueue): frames wait here, unsealed,
    /// while the link is backed up, so stale ones can still be dropped. Recursive: a channel that
    /// is already closed completes a send synchronously, inside `drainVideo`.
    private let videoLock = NSRecursiveLock()
    private var videoQueue: VideoSendQueue<VideoPipeline.Frame>
    /// `videoLock`: what the TCP connection carries, while it carries the video (§9.8), where each frame
    /// ends on it until it is acknowledged, and whether somebody looks at it every few ms.
    private var line = TcpLine(ceiling: VideoLink.mostBps, known: nil, written: 0)
    private var frameEnds: [(end: Int, bytes: Int)] = []
    private var watching = false
    /// Before the picture's size is known: more than any mode asks for.
    private static let mostBps = 250_000_000
    /// `videoLock`: the bitrate now, and whether the line is what limits it.
    private var lineBps = VideoLink.mostBps
    private var lineLimited = false
    /// `videoLock`: where what the line showed is kept (nil: nowhere), when it was last, and the UDP
    /// paths that failed, with the ones of the viewer's last sessions.
    private var place: KnownLines.Line?
    private var keptUs: UInt64 = 0
    private var failures = 0
    private static let knownLock = NSLock()
    nonisolated(unsafe) private static var knownLines = KnownLines()
    /// The UDP video path, when offered: made after ServerHello (or the stream's VideoConfig) for a
    /// direct viewer with caps bit 19. Set on the session queue, read under `videoLock` too.
    private var udpValue: SessionUdp?
    private let udpLock = NSLock()
    private(set) var udp: SessionUdp? {
        get { udpLock.withLock { udpValue } }
        set { udpLock.withLock { udpValue = newValue } }
    }
    /// `videoLock`: the stream runs on UDP (between VideoPath(1) and VideoPath(0)), its last epoch
    /// (epochs count across paths), and the current configs (sent on TCP before every VideoPath,
    /// §9.6).
    private var videoOnUdp = false
    private var udpEpoch: UInt16 = 0
    private var currentConfig: (base: VideoConfig, sharp: VideoConfig?)?
    /// `videoLock`: frames before the next base keyframe are dropped: after a move (the viewer
    /// starts from a clean decoder state), at a new epoch (frame 0 is a resync point) and when the
    /// viewer asks for a resync point (§9.4, §9.6).
    private var awaitingKeyframe = false
    /// `videoLock`: FrameTiming of frames on UDP, sent once their last fragment left the pacer.
    private var udpTimings: [UInt64: FrameTiming] = [:]
    /// Session queue: when a failed or fallen-back path is offered again (§9.7), how long the first
    /// offer waits after failures in the last sessions, and since when the path carries the video.
    private var udpRetry = UdpRetrySchedule()
    private var firstOfferWait: TimeInterval?
    private var onUdpSince: UInt64?
    /// A path that carried the video for so long was good: failures before it don't count any more.
    private static let goodUs: UInt64 = 120_000_000
    /// Session queue: offers that timed out whose UdpAnswer may still come.
    private var udpLateAnswers = UdpLateAnswers()
    /// `videoLock`: how the displays share the link (§13): the bitrate is halved this many times.
    private var limit = StreamShare.Limit(fps: .max, step: 0)
    /// `videoLock`: with a lowered frame rate, the shortest time between two pictures, and when the
    /// latest one went to the encoder.
    private var minGapUs: UInt64 = 0
    private var latestUs: UInt64 = 0
    /// `videoLock`: since when a picture has been waiting for the network.
    private var waitingSince: UInt64?
    /// How long a UdpOffer waits for its UdpAnswer before the stream stays on TCP.
    private static let udpAnswerTimeout: TimeInterval = 5

    init(sessionId: Int, stream: UInt8, channel: SecureChannel, maxChannelBytes: Int) {
        self.sessionId = sessionId
        self.stream = stream
        self.channel = channel
        name = stream == 0 ? "session \(sessionId)" : "session \(sessionId) display \(stream)"
        videoQueue = VideoSendQueue(maxChannelBytes: maxChannelBytes)
    }

    /// Who the viewer is and how far away, before the first picture: what the last session showed
    /// about the line counts for this one too.
    func connected(viewer: Data, rttUs: UInt64) {
        let there = Session.hostString(channel.connection.endpoint)
        let here = channel.connection.currentPath?.localEndpoint.flatMap(Session.hostString)
        videoLock.lock()
        defer { videoLock.unlock() }
        var learned: KnownLines.Learned?
        if let there, let here, !UdpPeer.isLoopback(there) {
            let p = KnownLines.Line(viewer: viewer, here: here, there: there)
            place = p
            learned = Self.knownLock.withLock { Self.knownLines.recall(p, rtt: rttUs, nowUs: hostTimeMicros()) }
        }
        line = TcpLine(ceiling: Self.mostBps, known: learned?.known, written: 0)
        line.rate.roundTrip(rttUs)
        failures = learned?.failures ?? 0
        udpRetry = UdpRetrySchedule(after: failures)
        if failures > 0 {
            var last = UdpRetrySchedule(after: failures - 1)
            firstOfferWait = last.next() ?? 90
        }
        if let k = learned?.known {
            log("\(name): this line is known: \(k.capacity.map { String(format: "%.1f Mbps", $0 / 1e6) } ?? "not slow"), \(failures) UDP path(s) failed")
        }
    }

    /// `videoLock` held: keeps what the line showed for the viewer's next session.
    private func rememberLine(now: UInt64) {
        guard let place else { return }
        keptUs = now
        let known = (videoOnUdp ? udp?.known : nil) ?? line.rate.known
        let l = KnownLines.Learned(known: known, failures: failures)
        Self.knownLock.withLock { Self.knownLines.remember(place, l, nowUs: now) }
    }

    /// A message about this stream.
    func send(_ m: HostMessage) {
        guard maySend(m) else { return }
        channel.send(wrapped(m.encoded))
    }

    private func wrapped(_ d: Data) -> Data { stream == 0 ? d : StreamMessage.data(stream: stream, inner: d).encoded }

    /// The session or the stream ended: the path's keys and conn_id are forgotten (§9.7).
    func stop() {
        videoLock.withLock {
            rememberLine(now: hostTimeMicros())
            place = nil
            videoOnUdp = false
            _ = videoQueue.dropAll()
        }
        udp?.stop()
        udp = nil
    }

    /// Pictures that aren't on their way yet are given up.
    func dropWaiting() { videoLock.withLock { _ = videoQueue.dropAll() } }

    // MARK: Backpressure

    /// Bytes given to the connection, those the network stack hasn't taken, and those the viewer has
    /// acknowledged. Both the last ones of what was counted first: never more than it is.
    private func onTcp() -> (total: Int, inFlight: Int, passed: Int) {
        let (total, inFlight) = channel.outbound
        return (total, inFlight, total - inFlight - channel.socketUnackedBytes)
    }

    /// Whether encoding another frame is worthwhile now. All of this stream's frames on their way count:
    /// those waiting here, in the network stack and in the socket.
    func canSend() -> Bool {
        let tcp = onTcp()
        let now = hostTimeMicros()
        return videoLock.withLock {
            func free() -> Bool {
                // On UDP the pacer is the link (§9.8): its backlog replaces the TCP checks.
                if videoOnUdp, let u = udp { return videoQueue.isEmpty && !u.backedUp }
                frameEnds.removeFirst(frameEnds.firstIndex { $0.end > tcp.passed } ?? frameEnds.count)
                let left = frameEnds.reduce(videoQueue.queuedBytes) { $0 + $1.bytes }
                return videoQueue.canEncode(nowUs: now, channelBytesInFlight: tcp.inFlight) && !line.backedUp(video: UInt64(left))
            }
            guard free() else { waitingSince = waitingSince ?? now; return false }
            waitingSince = nil
            return minGapUs == 0 || now >= latestUs + minGapUs
        }
    }

    /// `videoLock` held: how fast the connection takes the video, now and every 5 ms until all of it was
    /// acknowledged.
    private func lookAtLine() {
        guard !videoOnUdp else { return }
        let tcp = onTcp()
        if line.look(nowUs: hostTimeMicros(), written: UInt64(tcp.total), unacked: UInt64(max(tcp.total - tcp.passed, 0))) {
            follow(line.rate.bitrate, limited: line.rate.limited)
        }
        guard !watching, !line.quiet else { return }
        watching = true
        queue.asyncAfter(deadline: .now() + .microseconds(Int(TcpLine.everyUs))) { [weak self] in
            guard let self, !self.isOver() else { return }
            self.videoLock.withLock {
                self.watching = false
                self.lookAtLine()
            }
        }
    }

    /// `videoLock` held: the line's bitrate changed.
    private func follow(_ bps: Int, limited: Bool) {
        (lineBps, lineLimited) = (bps, limited)
        pipeline()?.setLiveBitrate(bps)
    }

    /// How long a picture has been waiting for the network.
    func waitingUs(now: UInt64) -> UInt64 { videoLock.withLock { waitingSince.map { now > $0 ? now - $0 : 0 } ?? 0 } }

    /// A base keyframe is still on its way (queued here or being taken by the network stack).
    var keyframeUnsent: Bool { videoLock.withLock { videoQueue.keyframeUnsent || (videoOnUdp && udp?.keyframeUnsent == true) } }

    /// For the statistics: frames dropped as stale since the last time, and KB waiting here.
    func takeDropped() -> (stale: Int, queuedKB: Int) { videoLock.withLock { (videoQueue.takeDropped(), videoQueue.queuedBytes / 1024) } }

    /// The line carries under 60% of the ceiling (§13, *When it gets tight*).
    var cut: Bool {
        guard let full = pipeline()?.ceilingBps else { return false }
        return videoLock.withLock { lineLimited && lineBps < limit.bps(full) / 10 * 6 }
    }

    /// What the other displays leave for this stream, which would send `fps` pictures a second.
    func apply(_ l: StreamShare.Limit, fps: Int) {
        let changed = videoLock.withLock { () -> Bool in
            defer { limit = l }
            // 2 ms less, or a picture that comes on time would miss its turn.
            minGapUs = l.fps < fps ? UInt64(max(1_000_000 / max(l.fps, 1) - 2_000, 0)) : 0
            return limit.step != l.step
        }
        guard changed, let p = pipeline() else { return }
        p.setLiveBitrate(newCeiling(p.ceilingBps))
    }

    /// The encoder's ceiling changed, or what carries the video: the bitrate it may have now (§9.8).
    @discardableResult
    func newCeiling(_ full: Int) -> Int {
        videoLock.withLock {
            let bps = limit.bps(full)
            if videoOnUdp, let u = udp, let rate = u.newCeiling(bps) {
                (lineBps, lineLimited) = (rate, u.limited)
            } else {
                line.rate.setCeiling(bps)
                (lineBps, lineLimited) = (line.rate.bitrate, line.rate.limited)
            }
            return lineBps
        }
    }

    // MARK: Frames

    /// A new capture's configs, before its first frame. Queued frames belong to the old one, and the
    /// new one starts with a keyframe.
    func newCapture(_ base: VideoConfig, _ sharp: VideoConfig?) {
        let stale = videoLock.withLock { () -> Int in
            currentConfig = (base, sharp)
            waitingSince = nil
            return videoQueue.dropAll()
        }
        if stale > 0 { log("\(name): capture restarted; dropped \(stale) queued video frame(s) instead of sending them") }
        // A new capture (or SetMode): the bitrate is capped by its new ceiling (§9.8).
        if let p = pipeline() { p.setLiveBitrate(newCeiling(p.ceilingBps)) }
    }

    /// Tells the viewer about them. Configs always go on TCP; on UDP each one starts a new epoch (§9.6).
    func announce(_ base: VideoConfig, _ sharp: VideoConfig?) {
        let lost = videoLock.withLock { () -> SessionUdp? in
            guard videoOnUdp, let u = udp else {
                send(.videoConfig(base))
                if let sharp { send(.sharpLayerConfig(sharp)) }
                return nil
            }
            return startUdpEpochLocked(u, newCapture: true) ? nil : u
        }
        if let lost { queue.async { [weak self] in self?.udpPathFailed(lost, "the path is no longer up", setup: false) } }
    }

    func frame(_ f: VideoPipeline.Frame) {
        if !f.sharp, !f.refresh, let onPicture, let shown = f.callbackUs, let submit = f.submitUs {
            // Longer than half a picture's time until the encoder took it: it, or the network, is behind.
            let period = 1_000_000 / UInt64(max(pipeline()?.options.effectiveFps ?? 60, 1))
            onPicture(submit > shown + period / 2 || cut)
        }
        videoLock.withLock {
            latestUs = max(latestUs, f.submitUs ?? 0)
            videoQueue.push(f, bytes: f.data.count, baseKeyframe: f.keyframe && !f.sharp)
            drainVideo()
            let now = hostTimeMicros()
            if now >= keptUs + 1_000_000 { rememberLine(now: now) }
        }
    }

    /// Hands queued video frames to the channel while it keeps up (`VideoSendQueue.next`). Called
    /// with `videoLock` held, when a frame is queued and when the network stack took one.
    private func drainVideo() {
        while let (f, token) = videoQueue.next(nowUs: hostTimeMicros()) {
            if awaitingKeyframe {
                // After a path move nothing goes out before a base keyframe (§9.6); frame ids stay
                // contiguous because only frames actually sent take one.
                guard f.keyframe && !f.sharp else { videoQueue.processed(token); continue }
                awaitingKeyframe = false
            }
            if videoOnUdp, let u = udp {
                sendVideoFrameUdp(f, u)
                videoQueue.processed(token)  // the pacer took it; `canSend` watches the pacer
                continue
            }
            sendVideoFrame(f) { [weak self] in
                guard let self else { return }
                self.videoLock.withLock {
                    self.videoQueue.processed(token)
                    self.drainVideo()
                }
            }
            frameEnds.append((channel.outbound.total, f.data.count))
            lookAtLine()
        }
    }

    /// With `videoLock` held, so frame ids and wire order follow the queue.
    private func sendVideoFrame(_ f: VideoPipeline.Frame, processed: @escaping () -> Void) {
        self.frameId &+= 1
        let msg = HostMessage.videoFrame(frameId: self.frameId, captureTimeUs: f.captureUs, keyframe: f.keyframe, refresh: f.refresh, sharp: f.sharp, rects: f.rects, data: f.data)
        guard maySend(msg) else { processed(); return }
        guard timing() else { self.channel.send(wrapped(msg.encoded)) { _ in processed() }; return }
        // §3.4: once the network stack has taken the whole record, tell the viewer when each
        // stage of this frame happened on the host.
        let id = self.frameId
        let flags: UInt8 = (f.keyframe ? 1 : 0) | (f.refresh ? 2 : 0) | (f.sharp ? 4 : 0) | (f.rects != nil ? 8 : 0)
        let enqueued = hostTimeMicros()
        self.channel.send(wrapped(msg.encoded)) { [weak self] err in
            processed()
            guard err == nil, let self else { return }
            let sent = hostTimeMicros(), c = f.captureUs
            self.send(.frameTiming(FrameTiming(frameId: id, captureUs: c, flags: flags, callback: FrameTiming.delta(f.callbackUs, from: c),
                                               submit: FrameTiming.delta(f.submitUs, from: c), encoded: FrameTiming.delta(f.encodedUs, from: c),
                                               enqueued: FrameTiming.delta(enqueued, from: c), sent: FrameTiming.delta(sent, from: c))))
        }
    }

    /// `sendVideoFrame` on the UDP path (§9.3), with `videoLock` held. Only frames the pacer
    /// takes get a frame id. FrameTiming stays on TCP: `enqueued` is when the frame entered the
    /// pacer, `sent` when its last fragment was first sent (§9.6).
    private func sendVideoFrameUdp(_ f: VideoPipeline.Frame, _ u: SessionUdp) {
        let baseKeyframe = f.keyframe && !f.sharp
        if u.epochExhausted {
            // A new epoch, same config, before msg_seq would wrap; its frame 0 is a resync point.
            guard startUdpEpochLocked(u) else { return }
            guard baseKeyframe else { requestUdpResyncLocked(); return }
            awaitingKeyframe = false
        }
        let id = frameId &+ 1
        let msg = HostMessage.videoFrame(frameId: id, captureTimeUs: f.captureUs, keyframe: f.keyframe, refresh: f.refresh, sharp: f.sharp, rects: f.rects, data: f.data)
        let timed = timing()
        // The timing entry goes in first: `enqueue` may send the whole frame (and report it sent)
        // before it returns.
        if timed {
            let c = f.captureUs
            let flags: UInt8 = (f.keyframe ? 1 : 0) | (f.refresh ? 2 : 0) | (f.sharp ? 4 : 0) | (f.rects != nil ? 8 : 0)
            udpTimings[UInt64(id)] = FrameTiming(frameId: id, captureUs: c, flags: flags, callback: FrameTiming.delta(f.callbackUs, from: c),
                                                 submit: FrameTiming.delta(f.submitUs, from: c), encoded: FrameTiming.delta(f.encodedUs, from: c),
                                                 enqueued: FrameTiming.delta(hostTimeMicros(), from: c))
            if udpTimings.count > 512, let oldest = udpTimings.keys.min() { udpTimings.removeValue(forKey: oldest) }
        }
        // Without a StreamData around it: the path's conn_id tells the streams apart (§13).
        guard u.enqueue(msg.encoded, resync: baseKeyframe, independent: f.sharp, tag: timed ? UInt64(id) : nil) else {
            udpTimings.removeValue(forKey: UInt64(id))
            return
        }
        frameId = id
    }

    // MARK: UDP video path (PROTOCOL.md §9)

    /// After ServerHello and the other caps, and for each retry (session queue): UdpOffer if the
    /// viewer set bit 19, the host's switch is on, the session is direct and a socket is bound on
    /// the TCP connection's local address (§9.1 step 2, §9.2).
    func offerUdp() {
        guard !isOver(), udp == nil else { return }
        if let wait = firstOfferWait {
            firstOfferWait = nil
            log("\(name): udp: \(udpRetry.retries) path(s) to this viewer failed lately; offering one in \(Int(wait)) s")
            queue.asyncAfter(deadline: .now() + wait) { [weak self] in self?.offerUdp() }
            return
        }
        // Answers are matched to offers by order, which holds only while no offer follows one that
        // timed out (a timeout schedules no retry). Any change that retries after a timeout must
        // first give UdpAnswer a per-offer match (§9.1).
        assert(udpLateAnswers.mayOffer, "a UDP offer after a timed-out one: its answers can't be told apart")
        guard udpLateAnswers.mayOffer else {
            log("\(name): udp: not offered: an answer to a timed-out offer may still come")
            return
        }
        // Through the server, UDP would gain nothing; the direct path may come at any moment.
        let away = away()
        if let away, away.direct == nil {
            queue.asyncAfter(deadline: .now() + 0.5) { [weak self] in self?.offerUdp() }
            return
        }
        let why: String?
        let peerIP = Session.hostString(channel.connection.endpoint)
        let localIP = channel.connection.currentPath?.localEndpoint.flatMap(Session.hostString)
        var socket: UdpSocket?
        if let no = udpRefusal() { why = no }
        else if videoLock.withLock({ udpEpochsUsedUp }) { why = "the session used up its 65535 epochs" }
        else if peerIP == nil { why = "the viewer's address is unknown" }
        else if localIP == nil { why = "the session's local address is unknown" }
        else if let s = udpSocket(localIP!) { socket = s; why = UdpPeer.make(ip: peerIP!, port: 1, family: s.family) == nil ? "the UDP socket on \(localIP!) can't reach \(peerIP!)" : nil }
        else { why = "no UDP socket could be bound on \(localIP!)" }
        guard let socket, let peerIP, why == nil else {
            if let socket { releaseUdpSocket(socket) }  // leased, then found unusable
            log("\(name): udp: the viewer can take video over UDP; not offered: \(why ?? "?")")
            return
        }
        let u = SessionUdp(name: name, socket: socket, peerIP: peerIP)
        u.ceilingBps = { [weak self] in
            guard let self, let full = self.pipeline()?.ceilingBps else { return 20_000_000 }
            return self.videoLock.withLock { self.limit }.bps(full)
        }
        u.onPathUp = { [weak self, weak u] in self?.queue.async { if let u { self?.moveVideoToUdp(u) } } }
        u.onFailed = { [weak self, weak u] why, setup in self?.queue.async { if let u { self?.udpPathFailed(u, why, setup: setup) } } }
        u.onBitrate = { [weak self, weak u] bps in
            guard let self, let u else { return }
            self.videoLock.withLock { if self.videoOnUdp, self.udp === u { self.follow(bps, limited: u.limited) } }
        }
        u.onResyncNeeded = { [weak self] in
            guard let self else { return }
            self.videoLock.withLock { if self.videoOnUdp { self.requestUdpResyncLocked() } }
        }
        u.onSent = { [weak self] sent in self?.udpFramesSent(sent) }
        let release = releaseUdpSocket
        u.releaseSocket = { release($0) }
        udp = u
        _ = away?.videoPort(for: socket.port)  // from now on, the viewer's datagrams get here
        send(.udp(u.offer))
        // A viewer answers every offer (§9.1); one that doesn't stays on TCP.
        queue.asyncAfter(deadline: .now() + Self.udpAnswerTimeout) { [weak self, weak u] in
            guard let self, let u, !self.isOver(), self.udp === u, !u.wasAnswered else { return }
            u.stop()
            self.udp = nil
            self.udpLateAnswers.timedOut()
            log("\(self.name): udp: no UdpAnswer in \(Int(Self.udpAnswerTimeout)) s; video stays on TCP")
        }
        log("\(name): udp: offered UDP video from \(socket.address) port \(socket.port) (conn \(String(format: "%08x", u.connId)))")
    }

    /// The viewer's UdpAnswer or UdpClose (session queue). What to write in the log about one that is
    /// ignored.
    func receive(_ m: UdpPathMessage) -> String? {
        switch m {
        case let .answer(st, port):
            if case let .late(reply) = udpLateAnswers.answer(status: st) {
                // The answer to an offer that timed out: an accepting viewer made path state, which
                // VideoPath(0, 0, 0) ends (§9.7).
                if let reply { send(.udp(reply)) }
                log("\(name): udp: a late UdpAnswer (\(reply != nil ? "accepted; path ended" : "declined")); video stays on TCP")
                return nil
            }
            guard let u = udp else { return "ignoring a UdpAnswer nothing was offered for" }
            // From anywhere, the tunnel's local port stands for the viewer.
            let (line, probing) = u.answer(status: st, port: away()?.videoPort(for: u.socket.port) ?? port)
            log("\(name): udp: " + line)
            if !probing { u.stop(); udp = nil }  // declined: the viewer chose TCP, no retry
        case let .close(epoch, reason):
            guard let u = udp else { return "ignoring a UdpClose with no UDP path" }
            udpPathFailed(u, "the viewer closed the path (epoch \(epoch): \(UdpPathMessage.closeReasonText(reason)))", setup: false)
        default: return "ignoring a host-to-viewer UDP path message from the viewer"
        }
        return nil
    }

    /// `videoLock`: epochs count up across paths and never wrap (§9.6); after 65535 the stream
    /// stays on TCP.
    private var udpEpochsUsedUp: Bool { udpEpoch == UInt16.max }

    /// `videoLock` held, on UDP or moving to it: the current configs on TCP, then VideoPath(1)
    /// for a new epoch whose frame 0 is a resync point (§9.6). False if the path isn't up or the
    /// epochs are used up. `newCapture`: the configs are a new capture's, whose first frame is a
    /// keyframe anyway (no extra request).
    private func startUdpEpochLocked(_ u: SessionUdp, newCapture: Bool = false) -> Bool {
        guard let cfg = currentConfig, !udpEpochsUsedUp else { return false }
        let epoch = udpEpoch + 1
        guard u.beginEpoch(epoch) else { return false }
        udpEpoch = epoch
        send(.videoConfig(cfg.base))
        if let sharp = cfg.sharp { send(.sharpLayerConfig(sharp)) }
        send(.udp(.videoPath(path: UdpPathMessage.pathUDP, epoch: epoch, firstSeq: 0)))
        if newCapture { awaitingKeyframe = true } else { requestUdpResyncLocked() }
        return true
    }

    /// `videoLock` held: drop frames until a base keyframe and ask the encoder for one, once:
    /// while one is awaited, further requests are covered by it.
    private func requestUdpResyncLocked() {
        guard !awaitingKeyframe else { return }
        awaitingKeyframe = true
        pipeline()?.requestKeyframe()
    }

    /// The path is up (session queue): configs and VideoPath(1) on TCP, then the epoch's frames
    /// on UDP from a fresh base keyframe (§9.6).
    ///
    /// The viewer learns of it on TCP: only after what is still on its way there. Until then the video
    /// may as well stay.
    private func moveVideoToUdp(_ u: SessionUdp, waitedMs: Int = 0) {
        guard !isOver(), udp === u else { return }
        let tcp = onTcp()
        if tcp.total - tcp.passed >= 32 << 10, waitedMs < 2000 {
            queue.asyncAfter(deadline: .now() + .milliseconds(5)) { [weak self, weak u] in if let u { self?.moveVideoToUdp(u, waitedMs: waitedMs + 5) } }
            return
        }
        let full = pipeline()?.ceilingBps ?? 20_000_000
        enum Move { case moved, already, failed }
        let move = videoLock.withLock { () -> Move in
            guard !videoOnUdp else { return .already }
            guard currentConfig != nil, !udpEpochsUsedUp else { return .failed }
            // The epoch begins first, so a failure leaves the TCP stream as it was. A keyframe
            // awaited so far may be among the dropped frames: request a fresh one.
            let awaiting = awaitingKeyframe
            awaitingKeyframe = false
            u.startRate(ceiling: limit.bps(full), known: line.rate.knownElsewhere)
            guard startUdpEpochLocked(u) else { awaitingKeyframe = awaiting; return .failed }
            videoQueue.dropAll()
            frameEnds = []
            videoOnUdp = true
            pipeline()?.setLiveBitrate(newCeiling(full))
            return .moved
        }
        if move == .failed { udpPathFailed(u, "couldn't start an epoch on the path", setup: false) }
        guard move == .moved else { return }
        onUdpSince = hostTimeMicros()
        log("\(name): udp: video moved to UDP (epoch \(videoLock.withLock { udpEpoch }))")
        onPath(true)
    }

    /// The path failed, never came up, or the viewer closed it (session queue): video back on TCP
    /// if it was on UDP, the path dropped, and a new offer later (§9.7).
    private func udpPathFailed(_ u: SessionUdp, _ why: String, setup: Bool) {
        guard !isOver(), udp === u else { return }
        if let s = onUdpSince, hostTimeMicros() >= s + Self.goodUs { udpRetry = UdpRetrySchedule() }
        onUdpSince = nil
        let retry = udpRetry.next()
        let known = u.knownElsewhere
        let wasOnUdp = videoLock.withLock { () -> Bool in
            failures = udpRetry.retries
            guard videoOnUdp else { return false }
            videoOnUdp = false
            line = TcpLine(ceiling: lineBps, known: known ?? line.rate.known, written: UInt64(channel.outbound.total))
            udpTimings.removeAll()
            send(.udp(.videoPath(path: UdpPathMessage.pathTCP, epoch: udpEpoch, firstSeq: 0)))
            if let cfg = currentConfig {
                send(.videoConfig(cfg.base))
                if let sharp = cfg.sharp { send(.sharpLayerConfig(sharp)) }
            }
            videoQueue.dropAll()
            awaitingKeyframe = false  // an awaited keyframe may have been dropped: ask again
            requestUdpResyncLocked()
            return true
        }
        // A path that never carried an epoch ends with VideoPath(0, 0, 0), so a viewer that
        // accepted it forgets it too (§9.7).
        if !wasOnUdp, u.accepted { send(.udp(.videoPath(path: UdpPathMessage.pathTCP, epoch: 0, firstSeq: 0))) }
        if let line = u.summary { log("\(name): last of the path: " + line) }
        u.stop()
        udp = nil
        if wasOnUdp {
            if let p = pipeline() { p.setLiveBitrate(newCeiling(p.ceilingBps)) }
            log("\(name): udp: video moved back to TCP (\(why))")
            onPath(false)
        } else {
            log("\(name): udp: \(setup ? "the path never came up" : "path dropped") (\(why))")
        }
        guard !videoLock.withLock({ udpEpochsUsedUp }), let delay = retry else {
            log("\(name): udp: no more retries; video stays on TCP")
            return
        }
        log("\(name): udp: offering a new path in \(Int(delay)) s")
        queue.asyncAfter(deadline: .now() + delay) { [weak self] in self?.offerUdp() }
    }

    /// FrameTiming for UDP frames whose last fragment was first sent (any thread).
    private func udpFramesSent(_ sent: [(tag: UInt64, atUs: UInt64)]) {
        let timings = videoLock.withLock { () -> [FrameTiming] in
            sent.compactMap { s -> FrameTiming? in
                guard var t = udpTimings.removeValue(forKey: s.tag) else { return nil }
                t.sent = FrameTiming.delta(s.atUs, from: t.captureUs)
                return t
            }
        }
        for t in timings { send(.frameTiming(t)) }
    }
}

import AppKit
import Foundation
import GlideCore
import Network
import IOKit.pwr_mgt

/// One connected client: session handshake + auth phase (pinned key or pairing, see
/// docs/PROTOCOL.md §2), message dispatch, video + cursor streaming.
final class Session: @unchecked Sendable {
    let id: Int
    private let startedAt = ProcessInfo.processInfo.systemUptime
    private let channel: SecureChannel
    private let settings: HostSettings
    private let injector: InputInjector
    private var inputQueue: DispatchQueue { injector.queue }
    /// Guards `ended` and the state end() tears down that other threads read (the main queue: menu
    /// actions and display observers; the pipeline queue; capture tasks). end() itself always runs
    /// on the session queue (`channel.queue`).
    private let stateLock = NSLock()
    private var endedValue = false
    private var ended: Bool { stateLock.withLock { endedValue } }
    private var pipelineValue: VideoPipeline?
    private var pipeline: VideoPipeline? {
        get { stateLock.withLock { pipelineValue } }
        set { stateLock.withLock { pipelineValue = newValue } }
    }
    private var audio: AudioPipeline?
    private var audioOff = false
    private let cursor = CursorMonitor()
    /// The main stream's pictures on their way to the viewer, over TCP or UDP.
    private let video: VideoLink
    /// The other displays, for a viewer that can show every display at once (§13).
    /// `stateLock`: the pipeline's callbacks use it as well.
    private var streamsValue: SessionStreams?
    private var streams: SessionStreams? {
        get { stateLock.withLock { streamsValue } }
        set { stateLock.withLock { streamsValue = newValue } }
    }
    /// The viewer closed the main window while others are open (§13). `stateLock`.
    private var mainClosedValue = false
    private var mainClosed: Bool {
        get { stateLock.withLock { mainClosedValue } }
        set { stateLock.withLock { mainClosedValue = newValue } }
    }
    /// Session queue: closing and opening the main stream, one after the other.
    private var mainTurn: Task<Void, Never>?
    /// Leases the server's UDP socket on a local address (nil: none bound), and gives a lease
    /// back. Set before `start()`.
    var udpSocket: (_ localIP: String) -> UdpSocket? = { _ in nil }
    var releaseUdpSocket: (UdpSocket) -> Void = { $0.close() }
    private var authed = false
    private var displayAssertion: IOPMAssertionID?
    private var statsTimer: DispatchSourceTimer?
    private var clientName = "?"
    private lazy var sessionLog = LogCoalescer(perKey: 20, total: 20, subject: "routine peer messages")
    private var peerLogFlushScheduled = false
    private var lastViewSize: (Int, Int)?
    private var modeChangeInProgress: (StreamMode, Int, Int)?
    private var nextMode: (StreamMode, Int, Int)?
    private var supportsSharp = false
    /// The viewer asked for FrameTiming messages (PROTOCOL.md §3.4).
    private let timingLock = NSLock()
    private var timingEnabledValue = false
    private var timingEnabled: Bool {
        get { timingLock.lock(); defer { timingLock.unlock() }; return timingEnabledValue }
        set { timingLock.lock(); timingEnabledValue = newValue; timingLock.unlock() }
    }
    /// Latest LatencyReport from the viewer (logged with the stats; written on the session queue,
    /// read on the pipeline queue).
    private var viewerLatencyValue: LatencyReport?
    private var viewerLatency: LatencyReport? {
        get { timingLock.lock(); defer { timingLock.unlock() }; return viewerLatencyValue }
        set { timingLock.lock(); viewerLatencyValue = newValue; timingLock.unlock() }
    }
    /// Created at auth if the viewer advertised clipboard support; started after ServerHello.
    private var clipboardValue: ClipboardSync?
    private var clipboard: ClipboardSync? {
        get { stateLock.withLock { clipboardValue } }
        set { stateLock.withLock { clipboardValue = newValue } }
    }
    /// Created at auth if the viewer advertised file transfer (caps bit 11) and it's enabled.
    private var filesValue: SessionFiles?
    private var files: SessionFiles? {
        get { stateLock.withLock { filesValue } }
        set { stateLock.withLock { filesValue = newValue } }
    }
    /// The viewer set caps bit 13: DisplayList / DisplayChanged / SelectDisplay (PROTOCOL.md §3.5).
    private var displaysEnabled = false
    private var matchEnabled = false
    private var matchOptions = (physical: false, virtual: false)  // displayLock
    private var widthBeforeMatch: Int?  // main queue
    /// How this session hands over the server for reaching this Mac from anywhere (PROTOCOL.md §3.9); nil
    /// in a managed session. Set before `start()`.
    var handover: AwayHandover?
    /// The viewer offered its server: only its first word counts.
    private var heardAwayServer = false
    /// The session runs over a meeting point (docs/AWAY_PROTOCOL.md §5): its tunnel, and the paired viewer
    /// that called. Only that viewer is accepted, and pairing counts as closed. Set before `start()`.
    var away: (carrier: AwayCarrier, viewer: Data)?
    /// Security-key channels (PROTOCOL.md §7): created at auth if the viewer set caps bit 17;
    /// SkCaps goes out after ServerHello and the other caps. Session queue only.
    private var securityKeys: SessionSecurityKeys?
    /// host.json `securityKeys.enabled` as this session sees it (Settings changes it live).
    private var securityKeysSetting = false
    /// ServerHello and the other caps went out: SkCaps may follow (and follow setting changes).
    private var securityKeysReady = false
    /// USB redirection (PROTOCOL.md §8), when the viewer set caps bit 18. Sends nothing unless
    /// host.json `usb` is on and the virtual controller came up (SessionUSB.swift). Session queue only.
    private var usb: SessionUSB?
    /// host.json `usb` as this session sees it (Settings changes it live, also before ClientHello).
    private var usbSetting: USBSettings?
    /// Power commands and the privacy screen (PROTOCOL.md §12), when the viewer set caps bit 25 and has
    /// control. Session queue only.
    private var power: SessionPower?
    /// host.json `power` and `privacyScreen` as this session sees them (Settings changes them live).
    private var powerSetting: (commands: Bool, hiding: Bool)
    private let displayLock = NSLock()
    /// The display the viewer was last told it sees; nil until the first capture.
    private var announcedDisplay: CGDirectDisplayID?
    /// A switch we asked for (SelectDisplay / menu bar), reported once its capture starts.
    private var pendingSwitch: (reason: DisplayChangeReason, requested: UInt32)?
    private var lastDisplayList: Data?
    var onEnd: ((Session) -> Void)?
    /// Called (on the session queue) when the viewer starts pairing.
    var onPairing: ((Session) -> Void)?
    /// Called (on the session queue) once a paired viewer sent a valid ClientHello, before
    /// streaming starts. Until then the session must not affect any other session.
    var onAuthenticated: ((Session) -> Void)?
    /// Host is paused: answer new handshakes with status 2.
    var isPaused: () -> Bool = { false }
    /// Managed session (ENTERPRISE.md §6.6): the Glide Cloud session this bridged connection was
    /// opened for. Set before `start()`. Such a connection is accepted only for that session's
    /// grant (never pairing, never a paired key); a LAN connection never uses a grant.
    var relaySessionId: String?
    /// LAN mode is on (org policy). A LAN connection is refused while it is off (backstop to the
    /// server's admission check).
    var lanAllowed: () -> Bool = { true }
    /// A managed session is active or reserved: a LAN viewer is answered busy (ENTERPRISE.md §6.7).
    var managedBusy: () -> Bool = { false }
    /// The live grants (ManagedHost's store).
    var grants = GrantStore()
    /// Client audit events of a managed session (§9).
    var audit: AuditReporter?
    /// The grant this managed session was accepted with.
    private(set) var grant: SessionGrant?
    /// A managed session's permissions (§6.3); nil = LAN session, unrestricted.
    var permissions: CloudPermissions? { grant?.permissions }
    // Allow a TCP retransmission of the 58-byte offer within the same auth deadline (§2.5).
    static let offerTimeout: TimeInterval = 2.5
    static let authTimeout: TimeInterval = 5

    // An eviction requests teardown on another queue. Bound reads, verification
    // and saves even while an evicted session is finishing a synchronous call.
    static let maxPending = 4
    private static let proofSlots = DispatchSemaphore(value: maxPending)
    private var holdingProofSlot = false

    private func releaseProofSlot() {
        if holdingProofSlot {
            holdingProofSlot = false
            Self.proofSlots.signal()
        }
    }

    /// Post-auth liveness, matching the Windows host (windows/src/net.rs `STREAM_READ_TIMEOUT`,
    /// `WRITE_TIMEOUT`): an authenticated session ends when nothing arrives from the viewer for
    /// `readTimeout` (viewers ping every 250 ms–1 s; bytes of a record still arriving count, as a
    /// big upload holds off the viewer's pings), or its outbound bytes make no progress for
    /// `sendStallTimeout` (the viewer stopped reading while TCP stays up). Without this a stalled
    /// viewer would hold the session, and in managed mode the single slot, indefinitely.
    struct Liveness: Equatable {
        var readTimeout: TimeInterval = 15
        var sendStallTimeout: TimeInterval = 5
        /// How often the watchdog looks.
        var checkInterval: TimeInterval = 1

        enum Verdict: Equatable {
            case alive
            case readTimedOut(TimeInterval)
            case sendStalled(TimeInterval)
        }

        /// `sinceLastReceive`: seconds since bytes last arrived from the viewer, mid-record included
        /// (nil: not receiving yet); `sendStall`: seconds outbound bytes have waited with no
        /// progress (0: none in flight).
        func verdict(sinceLastReceive: TimeInterval?, sendStall: TimeInterval) -> Verdict {
            if let r = sinceLastReceive, r >= readTimeout { return .readTimedOut(r) }
            if sendStall >= sendStallTimeout { return .sendStalled(sendStall) }
            return .alive
        }
    }
    /// Set before `start()`; tests shorten it.
    var liveness = Liveness()
    /// The same for a connection that is only for files: its viewer pings every 10 s (PROTOCOL.md §15.1).
    var filesReadTimeout: TimeInterval = 60
    /// This connection is only for files (§15.1): no picture, sound, input or clipboard. Session queue, set once.
    private(set) var filesOnly = false
    /// The switch "Show files to paired computers", as it is now.
    var foldersOn: () -> Bool = { false }
    /// Session queue: whom the person here sees while it is open.
    private var visitor: FilesVisitor?
    /// Session queue: the viewer closed the connection in order.
    private var hungUp = false
    private var livenessTimer: DispatchSourceTimer?
    /// Session queue: looks at what this Mac's screen shows, for viewers with caps bit 21 (PROTOCOL.md §3.7).
    private var screenTimer: DispatchSourceTimer?
    private var screenTold = HostScreenTold()
    /// Protocol only, as in GLIDE_HOST_TEST_MODE (no capture, input, display changes or status UI)
    /// for this session; set before `start()` (unit tests).
    var protocolOnly = false
    private var testMode: Bool { hostTestMode || protocolOnly }

    /// Auth phase (docs/PROTOCOL.md §2.4).
    private enum Phase { case handshake, pairing, awaitHello, streaming, rejected }
    private var phase = Phase.handshake
    private var offerAdmitted = false
    /// The viewer's static key once the handshake completed.
    private(set) var viewerKey: Data?
    private var accepted: SecureChannel.HostAccepted?
    private var vote = PairingVote()
    /// Bumped whenever the pre-auth deadline is re-armed (stale timers ignore themselves).
    private var deadlineGen = 0
    private var authDeadline: TimeInterval = 0

    /// Marks each session's queue with its id, so end() knows whether it already runs there.
    private static let queueKey = DispatchSpecificKey<Int>()

    /// `queue`: the queue `connection` was already started on (dialer), else a new one.
    init(id: Int, connection: NWConnection, settings: HostSettings, queue: DispatchQueue? = nil) {
        self.id = id
        self.settings = settings
        let q = queue ?? DispatchQueue(label: "glide.session.\(id)", qos: .userInteractive)
        q.setSpecific(key: Session.queueKey, value: id)
        self.channel = SecureChannel(connection: connection, queue: q)
        self.video = VideoLink(sessionId: id, stream: 0, channel: channel, maxChannelBytes: settings.maxInFlightBytes)
        self.injector = InputInjector()
        self.securityKeysSetting = settings.securityKeysEnabled
        self.usbSetting = settings.usb
        self.powerSetting = (settings.powerEnabled, settings.privacyScreenEnabled)
        setUp(video)
        video.pipeline = { [weak self] in self?.pipeline }
        video.away = { [weak self] in self?.away?.carrier }
        video.isOver = { [weak self] in self?.ended ?? true }
        video.timing = { [weak self] in self?.timingEnabled ?? false }
        video.onPath = { [weak self] udp in if self != nil { HostStatus.shared.videoPath(id: id, udp: udp) } }
    }

    /// What every stream's link takes from the session.
    private func setUp(_ link: VideoLink) {
        link.maySend = { [weak self] m in self?.permissions.map { ManagedPermissions.hostMaySend(m, $0) } ?? true }
        link.udpSocket = { [weak self] ip in self?.udpSocket(ip) }
        link.releaseUdpSocket = { [weak self] s in if let self { self.releaseUdpSocket(s) } else { s.close() } }
        link.udpRefusal = { [weak self] in
            guard let self else { return "the session ended" }
            if !self.settings.udpEnabled { return "off on this host (host.json udp.enabled or GLIDE_UDP=0)" }
            if self.relaySessionId != nil { return "the session is relayed by Glide Cloud" }
            return self.away == nil && UdpPeer.isLoopback(self.address) ? "the viewer is on a loopback address" : nil
        }
    }

    var peer: String { "\(channel.connection.endpoint)" }
    /// Peer IP (no port/zone) for logs, notes and the rate limiter.
    var address: String {
        if case let .hostPort(host, _) = channel.connection.endpoint {
            var a = "\(host)"
            if let pct = a.firstIndex(of: "%") { a = String(a[..<pct]) }
            return a
        }
        return peer
    }
    /// Ended without ever streaming (handshake/auth failed): the dialer backs off.
    var failedAuth: Bool { !authed }
    var authenticatedHandshakeVersion: UInt16? { authed ? channel.handshakeVersion : nil }
    /// The attempt got a verdict, not just a broken connection: an AuthResult went out (rejected,
    /// busy, declined, timed out, pairing stopped) or pairing reached the code prompt. The dialer
    /// doesn't retry a Tailscale substitute's fallback address after one (DialPolicy.tryNextCandidate).
    private(set) var answered = false
    /// A local signing fault ends this attempt without penalizing a reverse peer.
    private(set) var signingFailed = false
    /// The host dialed this connection (Server.dial). Set before `start()`. Outbound sessions stay
    /// out of the inbound rate limiter: the dialer has its own backoff, and charging the PC's
    /// address for our own failed dials would refuse the PC when it dials in (PROTOCOL.md §2.5).
    enum Origin { case direct, reverse, away, managed }
    var origin = Origin.direct
    private var outbound: Bool { origin != .direct }
    /// Counts a failed attempt against the peer's address (inbound connections only).
    private func chargeFailure() { if !outbound { PairingController.shared.backoff.failed(address) } }

    private func peerLog(_ line: @autoclosure () -> String) {
        guard authed else { PeerLog.line(address, line()); return }
        let decision = sessionLog.admit(address, now: ProcessInfo.processInfo.systemUptime)
        if let summary = decision.summary { log("session \(id): " + summary) }
        if decision.log { log(line()) } else { schedulePeerLogSummary() }
    }

    private func schedulePeerLogSummary() {
        guard !peerLogFlushScheduled, let at = sessionLog.pendingSummaryAt else { return }
        peerLogFlushScheduled = true
        let delay = max(0, at - ProcessInfo.processInfo.systemUptime)
        channel.queue.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self, !self.ended else { return }
            self.peerLogFlushScheduled = false
            if let summary = self.sessionLog.flush(now: ProcessInfo.processInfo.systemUptime) {
                log("session \(self.id): " + summary)
            }
            self.schedulePeerLogSummary()
        }
    }

    /// Routine connection lines (failed, closed, ended): before authentication they go through
    /// the per-address peer budget (`PeerLog.line`), not the security-event budget, so a peer
    /// opening and dropping connections can't crowd out real security events.
    private func connectionLog(_ line: String) {
        if authed { log(line) } else { PeerLog.line(address, line) }
    }

    /// Security-relevant lines before authentication: never crowded out by connection noise.
    private func securityLog(_ line: String) {
        if authed { log(line) } else { PeerLog.event(address, line) }
    }

    func start() {
        channel.connection.stateUpdateHandler = { [weak self] st in
            guard let self, !self.ended else { return }
            switch st {
            case .ready:
                self.runHandshake()
            case .failed(let e):
                // A reset may beat the pending handshake read's completion.
                if self.phase == .handshake, self.offerAdmitted { self.chargeFailure() }
                self.connectionLog("session \(self.id): connection failed: \(e)")
                self.end(lost: true)
            case .cancelled: self.end(lost: true)
            default: break
            }
        }
        channel.onMessage = { [weak self] d in self?.handle(d) }
        // One absolute deadline through ClientHello, including the extra XXhfs round trip.
        // Already-connected reverse and bridge sockets retain the accept-backlog allowance.
        let preconnected = channel.connection.state == .ready
        armDeadline(Session.authTimeout * (preconnected ? 2 : 1), what: "handshake")
        if !preconnected, !outbound, relaySessionId == nil, away == nil {
            channel.queue.asyncAfter(deadline: .now() + Session.offerTimeout) { [weak self] in
                guard let self, !self.ended, !self.offerAdmitted, self.phase == .handshake else { return }
                self.chargeFailure()
                self.end()
            }
        }
        channel.onClose = { [weak self] err in
            guard let self, !self.ended else { return }
            self.hungUp = err == nil
            if self.phase != .rejected {
                if let err, !self.authed {
                    self.connectionLog("session \(self.id): closed during \(self.phase) from \(self.peer): \(err)")
                    self.signingFailed = SessionProofs.signingFailure(err) != nil
                    if (self.phase == .handshake || self.phase == .awaitHello) && !SecureChannel.localProofFailure(err) { self.chargeFailure() }
                } else if let err {
                    log("session \(self.id): closed: \(err)")
                } else {
                    self.connectionLog("session \(self.id): peer disconnected")
                }
            }
            // After a refusal or a goodbye it was ended here.
            self.end(lost: self.phase != .rejected)
        }
        if preconnected {
            // Outbound (dialer) connection: already connected; re-arm on our queue and handshake now.
            channel.queue.async { self.channel.connection.stateUpdateHandler?(.ready) }
        } else {
            channel.connection.start(queue: channel.queue)
        }
    }

    /// Closes the session if it hasn't authenticated within `seconds` (re-arming replaces it).
    private func armDeadline(_ seconds: TimeInterval, what: String) {
        authDeadline = channel.clock() + seconds
        deadlineGen += 1
        let gen = deadlineGen
        channel.queue.asyncAfter(deadline: .now() + seconds) { [weak self] in
            // Rejected or refused: the AuthResult is going out and `sendFinal` closes the channel by
            // its own deadline; the failure (if any) was already charged by reject().
            guard let self, gen == self.deadlineGen, !self.authed, !self.ended, self.phase != .rejected else { return }
            if self.phase == .pairing {
                log("session \(self.id): pairing with \(self.peer) timed out")
                self.reject(.timeout)
                return
            }
            log("session \(self.id): no \(what) within \(Int(seconds))s from \(self.peer); closing")
            self.chargeFailure()
            self.end()
        }
    }

    // MARK: Handshake + auth phase (docs/PROTOCOL.md §1–2)

    /// nil means the host is no longer accepting this connection. Managed and Away
    /// sessions cannot pair, even when a local pairing window is open.
    private func handshakeFlags() -> UInt8? {
        guard !ended, !isPaused(), LANGate.admits(relaySessionId: relaySessionId, lanAllowed: lanAllowed()) else { return nil }
        return relaySessionId == nil && away == nil && PairingController.shared.window.isOpen() ? GlideHandshake.hostFlagPairingOpen : 0
    }

    private func runHandshake() {
        let pc = PairingController.shared
        let addr = address
        let outbound = outbound
        channel.stillAdmitted = { [weak self] in
            guard let self, let key = self.viewerKey else { return false }
            return self.handshakeFlags() != nil && TrustStore.shared.isPaired(key)
        }
        channel.acceptHandshake(identity: settings.identity, proofs: origin == .managed || relaySessionId != nil ? .managed : settings.proofs,
                                deadline: authDeadline, admission: { [weak self] in
            guard let flags = self?.handshakeFlags() else { return (GlideHandshake.statusPaused, 0) }
            if !outbound, self?.relaySessionId == nil, let left = pc.backoff.blocked(addr) {
                PeerLog.line(addr, "session \(self?.id ?? 0): \(addr) is rate-limited (\(Int(left.rounded(.up))) s left); refusing")
                return (GlideHandshake.statusRateLimited, 0)
            }
            self?.offerAdmitted = true
            return (GlideHandshake.statusOK, flags)
        }, refreshFlags: { [weak self] in self?.handshakeFlags() }) { [weak self] result in
            guard let self, !self.ended else { return }
            switch result {
            case .failure(SecureChannel.HandshakeFailure.v1Viewer):
                // It passed admission (not rate-limited); it counts as a failure like any refusal.
                self.securityLog("session \(self.id): rejected a Glide v1 viewer from \(self.peer) (it shows “unsupported protocol version 2”; update the viewer)")
                HostStatus.shared.note("Rejected a Glide v1 viewer (\(addr)) — update it", warning: true)
                self.chargeFailure()
                self.end()
            case .failure(SecureChannel.HandshakeFailure.refused(let st)):
                if st != GlideHandshake.statusRateLimited { self.peerLog("session \(self.id): refused \(self.peer) (status \(st))") }
                self.end()
            case .failure(let e):
                // EOF right after msg2 = the viewer didn't like our key (pinned to another host key).
                self.peerLog("session \(self.id): handshake with \(self.peer) failed: \(e)")
                self.reportManagedError("handshake_failed", "\(e)")
                self.chargeFailure()
                self.end()
            case .success(let acc):
                self.accepted(acc)
            }
        }
    }

    private func accepted(_ acc: SecureChannel.HostAccepted) {
        accepted = acc
        viewerKey = acc.viewerKey
        let name = PairedViewer.displayName(acc.info.name)
        let fp = GlideHandshake.fingerprint(acc.viewerKey)
        clientName = name
        channel.maxRecordBytes = acc.info.pairRequest ? SecureChannel.pairConfirmMaxRecord : SecureChannel.preAuthMaxRecord
        let proving = acc.expectsProof
        if !proving { channel.startReceiving() }
        if let away, away.viewer != acc.viewerKey || acc.info.pairRequest {
            securityLog("session \(id): from anywhere: refused “\(name)” (\(fp)): not the viewer that called, or it asked to pair")
            reject(.unknownViewer)
            return
        }
        let pc = PairingController.shared
        var replacing: Int?
        let decision = HostAuth.decide(viewerKey: acc.viewerKey, pairRequest: acc.info.pairRequest, relaySessionId: relaySessionId, grants: grants,
                                       isPaired: { TrustStore.shared.isPaired($0) }, claimPairing: {
            let claim = pc.window.claim(id, key: acc.viewerKey)
            if case let .replaced(old) = claim { replacing = old }
            return claim
        })
        switch decision {
        case let .granted(g):
            // Managed: the cloud named this key for this session. Nothing is pinned (§6.3).
            grant = g
            clientName = g.user.label
            log("session \(id): managed session \(g.sessionId): \(g.user.logLabel) on “\(g.viewerName)” (\(fp)); \(g.permissions.summary)")
            phase = .awaitHello
        case .paired where managedBusy():
            log("session \(id): “\(name)” (\(fp)) answered busy: a managed session is running")
            refuseBusy()
        case .paired:
            if proving {
                guard Self.proofSlots.wait(timeout: .now()) == .success else { return refuseBusy() }
                holdingProofSlot = true
            }
            // The name that the person here saw when pairing, not what the viewer calls itself now.
            clientName = TrustStore.shared.name(of: acc.viewerKey) ?? name
            phase = .awaitHello
            if proving { channel.startReceivingProof(acc) }
        case .pair:
            phase = .pairing
            answered = true
            if let old = replacing {
                // The same viewer retried (e.g. after a network drop): end its earlier attempt
                // quietly (AuthResult 2, not charged), with no contention warning.
                log("session \(id): “\(name)” (\(fp)) asked to pair again; its earlier attempt (session \(old)) ends")
                pc.replaced(sessionId: old)
            }
            onPairing?(self)
            let code = GlideHandshake.sasCode(handshakeHash: acc.handshakeHash, viewerNonce: acc.info.nonce, hostNonce: acc.hostNonce)
            log("session \(id): pairing with “\(name)” (\(fp)) at \(address)")
            armDeadline(PairingWindow.confirmTimeout, what: "pairing confirmation")
            pc.holding(sessionId: id, label: "“\(name)” (\(fp)) at \(address)") { [weak self] in self?.channel.queue.async { self?.pairingStopped() } }
            send(.pairReveal(nonce: acc.hostNonce))
            pc.ask(PendingPairing(sessionId: id, viewerName: name, viewerFingerprint: fp, address: address, code: code) { [weak self] ok in
                self?.channel.queue.async { self?.vote.local = ok; self?.evaluateVote() }
            })
            // The slot may have gone between the claim and `holding` (a retry of the same viewer
            // took it, or the window closed): then nothing would stop this pairing, so stop now.
            if !pc.window.holds(id) { pairingStopped() }
        case let .reject(code) where relaySessionId != nil:
            securityLog("session \(id): managed session \(relaySessionId ?? ""): viewer “\(name)” (\(fp)) is not the one the cloud granted (\(code)); closing")
            reportManagedError("handshake_failed", "the viewer's key is not the one the cloud granted (\(code))")
            HostStatus.shared.note("Refused a managed connection whose key didn't match the session", warning: true)
            reject(code)
        case .reject(.pairingClosed):
            securityLog("session \(id): viewer “\(name)” (\(fp)) at \(address) asked to pair, but pairing isn't open")
            HostStatus.shared.note("“\(name)” (\(address)) asked to pair — use Pair New Viewer…", warning: true)
            reject(.pairingClosed)
        case .reject(.busy):
            // Not charged: the second of two devices is as likely the real viewer as the attacker.
            securityLog("session \(id): viewer “\(name)” (\(fp)) at \(address) asked to pair while another device was pairing; pairing stopped for both (possible attack)")
            pc.pairingContested(by: name, address: address, fingerprint: fp)
            reject(.busy, charge: false)
        case let .reject(code):
            securityLog("session \(id): rejected unknown viewer “\(name)” (\(fp)) from \(address)")
            HostStatus.shared.note("Rejected unknown viewer “\(name)” (\(address))", warning: true)
            reject(code)
        }
    }

    /// `client.error` for a managed session's handshake failures (ENTERPRISE.md §6.7, §9).
    private func reportManagedError(_ code: String, _ message: String) {
        guard let sid = relaySessionId else { return }
        audit?.error(code: code, message: message, sessionId: sid)
    }

    /// The pairing window closed (cancelled, or another device asked to pair) while this session
    /// was pairing: stop now with AuthResult 2, not charged (§2.4), whatever the votes so far.
    private func pairingStopped() {
        let window = PairingController.shared.window
        guard phase == .pairing, !ended, !window.holds(id) else { return }
        if window.wasReplaced(id) {
            log("session \(id): “\(clientName)” connected again to pair; this earlier attempt ends")
        } else {
            securityLog("session \(id): pairing with “\(clientName)” stopped (pairing window closed, or another device asked to pair); not paired")
        }
        reject(.pairingClosed, charge: false)
    }

    private func evaluateVote() {
        guard phase == .pairing, !ended, let acc = accepted else { return }
        let pc = PairingController.shared
        if vote.outcome != .pending, !pc.window.holds(id) {
            // The window was closed or another device asked to pair since this pairing began,
            // possibly after the Mac user already confirmed: never pin the key then.
            if pc.window.wasReplaced(id) { pairingStopped(); return }
            securityLog("session \(id): pairing with “\(clientName)” stopped (pairing window closed, or another device asked to pair); not paired")
            reject(.pairingClosed, charge: false)
            return
        }
        switch vote.outcome {
        case .pending: return
        case .paired:
            // The organization may have turned pairing off while both sides were confirming.
            guard pc.pairingAllowed() else {
                securityLog("session \(id): pairing with “\(clientName)” turned off by the organization; not paired")
                reject(.pairingClosed, charge: false)  // a policy stop, not the viewer's fault (§2.4)
                return
            }
            // Take the slot and close the window in one step before pinning: a cancel, a rival or
            // a retry arriving now finds the window closed instead of racing the pin.
            guard pc.window.commit(id) else {
                if pc.window.wasReplaced(id) { pairingStopped(); return }
                securityLog("session \(id): pairing with “\(clientName)” stopped (pairing window closed, or another device asked to pair); not paired")
                reject(.pairingClosed, charge: false)
                return
            }
            do {
                try TrustStore.shared.add(name: clientName, key: acc.viewerKey)
            } catch {
                // Not saved = not paired: the viewer would be unknown after a restart. Declined,
                // not charged (the viewer did nothing wrong); the window stays closed.
                log("session \(id): pairing with “\(clientName)” not saved: \(error); not paired")
                HostStatus.shared.note(HostConfig.notSavedText(error, what: "the pairing with “\(clientName)”"), warning: true)
                reject(.declined, charge: false, result: "failed couldn't save host.json: \(error)")
                return
            }
            pc.finished(sessionId: id, result: "paired \(clientName)")
            HostStatus.shared.update { $0.pairingUntil = nil }
            HostStatus.shared.note("Paired “\(clientName)”", warning: false)
            log("session \(id): paired viewer “\(clientName)” (\(GlideHandshake.fingerprint(acc.viewerKey)))")
            phase = .awaitHello
            channel.maxRecordBytes = SecureChannel.preAuthMaxRecord
            send(.authResult(.ok))
            armDeadline(Session.authTimeout, what: "ClientHello after pairing")
        case .declinedHere:
            log("session \(id): pairing declined on the Mac")
            reject(.declined)
        case .declinedByViewer:
            log("session \(id): pairing declined on the viewer")
            pc.window.release(id, paired: false)
            pc.finished(sessionId: id, result: "failed declined on the other device")
            end()
        }
    }

    /// A paired LAN viewer while a managed session is active or reserved: AuthResult busy, closed
    /// once flushed, not charged to the rate limiter (it did nothing wrong). Also usable from
    /// `onAuthenticated` (the session then never starts streaming).
    /// Kept separate from `reject(.busy, charge: false)`: it must also work after `.streaming`
    /// (from `onAuthenticated`) and never release the pairing window.
    func refuseBusy() {
        let run = { [self] in
            guard phase != .rejected, !ended else { return }
            phase = .rejected
            answered = true
            channel.sendFinal(HostMessage.authResult(.busy).encoded) { [weak self] in
                self?.end()
            }
        }
        if DispatchQueue.getSpecific(key: Session.queueKey) == id { run() } else { channel.queue.async(execute: run) }
    }

    /// Ends a connection that is only for files, and says why, so that the viewer doesn't come back by itself
    /// (PROTOCOL.md §15.1). It is over within 2 s, also if the viewer reads nothing. Any thread.
    func sayGoodbye(_ status: UInt8, _ why: String) {
        let run = { [self] in
            guard filesOnly, phase != .rejected, !ended else { return }
            phase = .rejected
            answered = true
            channel.sendFinal(HostMessage.folder(.result(request: 0, status: status, detail: why, id: 0)).encoded, sendTimeout: 1.5) { [weak self] in
                self?.end()
            }
        }
        if DispatchQueue.getSpecific(key: Session.queueKey) == id { run() } else { channel.queue.async(execute: run) }
    }

    /// Runs `f` on the session queue in a moment, if the session is still there.
    func soon(_ delay: TimeInterval, _ f: @escaping (Session) -> Void) {
        channel.queue.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self, !self.ended else { return }
            f(self)
        }
    }

    /// Sends AuthResult(code), half-closes and drains briefly so the viewer reads it before the
    /// socket closes, and counts the failure (`charge`).
    private func reject(_ code: AuthCode, charge: Bool = true, result: String? = nil) {
        let pc = PairingController.shared
        if phase == .pairing {
            pc.window.release(id, paired: false)
            pc.finished(sessionId: id, result: result ?? "failed \(code)")
        }
        if charge { chargeFailure() }
        answered = true
        phase = .rejected  // ignore whatever else arrives (e.g. a pipelined ClientHello) until closed
        channel.sendFinal(HostMessage.authResult(code).encoded) { [weak self] in
            self?.end()
        }
    }

    /// Ends the session; idempotent and callable from any thread. The teardown always runs on the
    /// session queue: right away when called there (callers on it may rely on `ended` afterwards),
    /// else asynchronously. So it never races the queue's own handlers or the stats timer, and
    /// `onEnd` fires exactly once, on that queue. `lost`: nobody here ended it, so file transfers may go
    /// on when the viewer is back (PROTOCOL.md §6.9).
    func end(lost: Bool = false) {
        if DispatchQueue.getSpecific(key: Session.queueKey) == id {
            endOnQueue(lost: lost)
        } else {
            channel.cancelProofWork()
            channel.queue.async { self.endOnQueue(lost: lost) }
        }
    }

    /// Quitting: ends the file transfers now; `done` once the audit was told what was sent.
    func endFiles(_ done: @escaping () -> Void) {
        if let files { files.stop(done) } else { done() }
    }

    /// So long a connection for files keeps its place after its end.
    private static let filesPutAway: TimeInterval = 2

    private func endOnQueue(lost: Bool) {
        let first = stateLock.withLock { () -> Bool in
            defer { endedValue = true }
            return !endedValue
        }
        guard first else { return }
        releaseProofSlot()
        if phase == .pairing {
            PairingController.shared.window.release(id, paired: false)
            PairingController.shared.finished(sessionId: id, result: "failed the viewer disconnected")
        }
        channel.close()
        statsTimer?.cancel()
        livenessTimer?.cancel(); livenessTimer = nil
        screenTimer?.cancel(); screenTimer = nil
        timingEnabled = false
        updateViewerLatency(nil)
        Power.release(displayAssertion); displayAssertion = nil
        if let o = displayObserver { NotificationCenter.default.removeObserver(o) }
        if let o = preferenceObserver { NotificationCenter.default.removeObserver(o) }
        displayObserver = nil; preferenceObserver = nil
        DispatchQueue.main.async { [self] in displayRestart?.cancel(); displayRestart = nil }  // set on main
        ActiveDisplay.clearSelection(owner: id)
        cursor.stop()
        securityKeys?.stop(); securityKeys = nil  // every channel closes, the agent socket goes (§7.4)
        power?.stop(); power = nil  // if the screens are black, the Mac locks unless this viewer is back soon (§12.4)
        usb?.stop(); usb = nil  // every device detaches with the session (§8.3), the controller goes
        video.stop()  // the UDP path ends with the session: keys and conn_id forgotten (§9.7)
        streams?.stop(); streams = nil
        let (p, clip, f) = stateLock.withLock { () -> (VideoPipeline?, ClipboardSync?, SessionFiles?) in
            defer { pipelineValue = nil; clipboardValue = nil; filesValue = nil }
            return (pipelineValue, clipboardValue, filesValue)
        }
        clip?.stop()
        // The place of a connection for files is free once its transfers are put away: the same viewer goes on with
        // them in its next one.
        let last: () -> Void = { [self] in onEnd?(self) }
        if filesOnly, let f {
            // But not later than this, whatever a disk does.
            var left = false  // `channel.queue` only
            let leave = { if !left { left = true; last() } }
            channel.queue.asyncAfter(deadline: .now() + Self.filesPutAway, execute: leave)
            f.stop(lost: lost) { [channel] in channel.queue.async(execute: leave) }
        } else { f?.stop(lost: lost) }
        HostStatus.shared.clearFileProgress(sessionId: id)
        if let v = visitor {
            SessionFiles.visits.closed(v, lost: lost && !hungUp)
            HostStatus.shared.update { s in s.filesOpen.removeAll { $0.id == v.id } }
        }
        inputQueue.async { self.injector.releaseAll(final: true) }
        // Final: also cancels a capture start still in progress, and any later one (captureLoop).
        if let p { Task { await p.shutdown() } }
        if authed && !testMode && !filesOnly { DisplayModeController.shared.sessionEnded(id: id); HostStatus.shared.sessionEnded(id: id) }
        if authed, let summary = sessionLog.flush(now: ProcessInfo.processInfo.systemUptime, force: true) {
            log("session \(id): " + summary)
        }
        let elapsed = Int((ProcessInfo.processInfo.systemUptime - startedAt) * 1000)
        connectionLog("session \(id): ended during \(phase) after \(elapsed) ms (lost: \(lost), files only: \(filesOnly))")
        if !filesOnly || f == nil { last() }
    }

    /// Tells the viewer what this Mac's screen shows: at once, and when that changes. Runs on the session queue.
    private func watchScreen() {
        guard screenTimer == nil, !ended else { return }
        let t = DispatchSource.makeTimerSource(queue: channel.queue)
        t.schedule(deadline: .now(), repeating: .milliseconds(250), leeway: .milliseconds(50))
        t.setEventHandler { [weak self] in
            guard let self, !self.ended, let s = self.screenTold.next(ScreenLock.shows) else { return }
            log("session \(self.id): this Mac shows \(s == .desktop ? "the desktop" : s == .unsure ? "the desktop, and doesn't say whether it is locked" : "its lock screen")")
            self.send(.hostState(s))
        }
        screenTimer = t
        t.resume()
    }

    /// Watches an authenticated session for a viewer that went silent or stopped reading (see
    /// `Liveness`); ends the session (releasing its slot) when it did. Runs on the session queue.
    private func startLivenessWatchdog() {
        guard livenessTimer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: channel.queue)
        let every = max(liveness.checkInterval, 0.01)
        t.schedule(deadline: .now() + every, repeating: every, leeway: .milliseconds(Int(min(every * 100, 250))))
        t.setEventHandler { [weak self] in
            guard let self, !self.ended, self.phase != .rejected else { return }
            var liveness = self.liveness
            if self.filesOnly { liveness.readTimeout = self.filesReadTimeout }
            switch liveness.verdict(sinceLastReceive: self.channel.secondsSinceLastReceive, sendStall: self.channel.sendStallSeconds) {
            case .alive: return
            case let .readTimedOut(s):
                log("session \(self.id): nothing from “\(self.clientName)” at \(self.peer) for \(Int(s.rounded())) s; closing")
            case let .sendStalled(s):
                log("session \(self.id): “\(self.clientName)” at \(self.peer) stopped reading (\(self.channel.bytesInFlight / 1024) KiB unsent for \(Int(s.rounded())) s); closing")
            }
            self.end(lost: true)
        }
        livenessTimer = t
        t.resume()
    }

    /// Everything permission-bound (clipboard, files, audio) goes through here: a managed session's
    /// grant filters what this host sends (ENTERPRISE.md §6.3), whatever the features decided.
    func send(_ m: HostMessage) {
        if let p = permissions, !ManagedPermissions.hostMaySend(m, p) { return }
        if case .serverHello = m { channel.showSessionIdentity(files: filesOnly) }
        channel.send(m.encoded)
    }

    /// Menu "Send Files to Viewer…". False if this viewer can't take files.
    func sendFiles(_ urls: [URL]) -> Bool {
        guard let f = files, f.allowSend else { return false }
        f.send(urls)
        return true
    }

    func cancelFiles() { files?.cancelAll() }

    // MARK: Messages

    private func handle(_ d: Data) {
        // Refused (busy, paused) or over: nothing more from this viewer is acted on, even after
        // authentication (a refusal from onAuthenticated comes after `authed = true`).
        if ended || phase == .rejected { return }
        let msg: ClientMessage
        do { msg = try ClientMessage.decode(d) } catch {
            peerLog("session \(id): bad message: \(error)")
            if !authed { end() }
            return
        }
        if !authed {
            releaseProofSlot()
            switch (phase, msg) {
            case (.rejected, _):
                return
            case (.pairing, .pairConfirm(let matched)) where vote.viewer == nil:
                vote.viewer = matched
                evaluateVote()
                return
            case (.awaitHello, .hello):
                break
            case (.awaitHello, .filesHello) where relaySessionId == nil:
                filesOnly = true
            default:
                log("session \(id): unexpected message type \(d.first ?? 0) during \(phase); closing")
                end()
                return
            }
            if channel.exchangedProofs {
                guard channel.clock() < authDeadline else {
                    log("session \(id): no time left for hello after identity proof")
                    chargeFailure()
                    return end()
                }
                guard channel.stillAdmitted() else { return end() }
                if managedBusy() { return refuseBusy() }
            }
            // From here on the viewer is in, whichever of the two it said. Nothing is asked of one and not of the other.
            authed = true
            if let revision = authenticatedHandshakeVersion { log("session \(id): host handshake v\(revision)") }
            phase = .streaming
            channel.maxRecordBytes = RecordCipher.maxRecord
            startLivenessWatchdog()
            PairingController.shared.backoff.succeeded(address)
            guard case let .hello(version, caps, vw, vh, mode, maxFps, _) = msg else {
                if hostTestMode { return end() }
                onAuthenticated?(self)  // calls `runFiles` when it has a place
                return
            }
            // 0 = not reported (stays "unknown"); anything else within sane limits (a 1x1 view used
            // to end in a 0x0 capture).
            let view = ViewSizeLimits.clamp(Int(vw), Int(vh))
            let viewW = view?.w ?? 0, viewH = view?.h ?? 0
            lastViewSize = view.map { ($0.w, $0.h) }
            let name = clientName
            let logName = grant?.user.logLabel ?? name
            if testMode {
                onAuthenticated?(self)
                log("session \(id): TEST MODE: '\(logName)' (\(GlideHandshake.fingerprint(viewerKey ?? Data()))) authenticated (proto v\(version), caps \(caps.rawValue)); sending ServerHello only")
                send(.serverHello(version: GlideHandshake.version, hostName: "glide-host test mode", config: VideoConfig(width: 640, height: 360, codec: .hevc, chroma: .yuv420, scale: 1)))
                return
            }
            onAuthenticated?(self)
            if ended || phase == .rejected { return }  // rejected by the server (paused, busy)
            // The unlocked desktop behind a black screen is only for the viewer who hid it (§12.4).
            let hides = caps.contains(.power) && permissions?.control ?? true
            PrivacyHost.shared.claim(viewer: viewerKey ?? Data(), able: hides && powerSetting.hiding)
            HostStatus.shared.sessionAuthed(id: id, name: name, endpoint: channel.connection.endpoint, viewW: viewW, viewH: viewH)
            if away != nil { HostStatus.shared.awaySession(id: id) }
            if let g = grant { HostStatus.shared.managedSession(id: id, grant: g) }
            Power.wakeDisplay()
            displayAssertion = Power.preventDisplaySleep()
            // From authentication on, not only after the first capture: input injection caches the
            // display bounds and refreshes them from this observer.
            if displayObserver == nil { watchDisplayChanges() }
            log("session \(id): '\(logName)' (\(GlideHandshake.fingerprint(viewerKey ?? Data()))) authenticated from \(peer) (proto v\(version), view \(vw)x\(vh)\(viewW != Int(vw) || viewH != Int(vh) ? " -> \(viewW)x\(viewH)" : ""), caps \(caps.rawValue), mode \(mode), fps \(maxFps))")
            inputQueue.async { self.injector.setViewerKeyboardType(caps.viewerKeyboardType) }
            displaysEnabled = caps.contains(.displays)
            matchEnabled = caps.contains([.displays, .displayMatch]) && ManagedPermissions.hostAdaptsDisplay(permissions)
            // Managed sessions: the grant's permissions narrow what is offered and accepted (§6.3).
            let perms = permissions
            let clipSend = perms.map(ManagedPermissions.hostSendsClipboard) ?? true
            let clipRecv = perms.map(ManagedPermissions.hostAcceptsClipboard) ?? true
            // A viewer that can switch it during the session also gets it while it is off there (§5).
            let syncs = caps.contains(.clipboard) || caps.contains(.clipboardSwitch)
            if syncs && !settings.clipboardEnabled {
                log("session \(id): clipboard sync off on this host (Settings → Sharing)")
            } else if syncs && !clipSend && !clipRecv {
                log("session \(id): clipboard sync not allowed for this managed session")
            } else if syncs {
                let c = ClipboardSync(peer: .viewer(id: id), on: caps.contains(.clipboard), switches: caps.contains(.clipboardSwitch), privacyNegotiated: caps.contains(.clipboardPrivacy), syncConcealed: settings.clipboardSyncConcealed, allowSend: clipSend, allowReceive: clipRecv) { [weak self] c in self?.send(.clipboard(c)) }
                if let g = grant, let audit {
                    c.onTransfer = { toHost, image, bytes in audit.clipboard(sessionId: g.sessionId, toHost: toHost, image: image, bytes: bytes) }
                }
                clipboard = c
            }
            let filesSend = perms.map(ManagedPermissions.hostSendsFiles) ?? true
            let filesRecv = perms.map(ManagedPermissions.hostAcceptsFiles) ?? true
            if caps.contains(.files) && settings.files.enabled && (filesSend || filesRecv) {
                let ch = channel
                var fc = settings.files
                fc.receive = fc.receive && filesRecv
                let paste = caps.contains(.fileClip) && clipboard != nil  // §6.7
                let here = caps.contains(.viewerFileClip) && clipboard != nil && PasteMount.works  // §6.8
                let f = SessionFiles(sessionId: id, viewerName: name, config: fc, peer: viewerKey.map { FilePeer(key: $0, user: grant?.user.id) },
                                     capsFlags: ManagedPermissions.hostFileCapsFlags(perms, receiveSetting: settings.files.receive, copiedFiles: paste, pastes: here, showFolders: foldersOn()), allowSend: filesSend, clipboardOn: settings.clipboardEnabled,
                                     folders: .init(alone: false, allowed: foldersOn, tell: tellFolders(perms)),
                                     send: { m, onSent in
                                         if let p = perms, !ManagedPermissions.hostMaySend(.file(m), p) { onSent?(); return }
                                         ch.send(HostMessage.file(m).encoded, completion: onSent.map { f in { _ in f() } })
                                     },
                                     backlog: { ch.bytesInFlight })
                if let g = grant, let audit {
                    f.onAudit = { sent, count, bytes, names, partial in audit.files(sent: sent, sessionId: g.sessionId, count: count, bytes: bytes, names: names, partial: partial) }
                }
                files = f
                if let copied = f.copied { clipboard?.onFiles = { urls in if let urls { copied.announce(urls) } else { copied.withdraw() } } }
                if !caps.contains(.clipboard) { f.copied?.revoke() }  // it was turned off there while nobody was connected
                if let p = f.pasteHere, let clip = clipboard {
                    p.paste.turn(on: caps.contains(.clipboard))
                    DispatchQueue.main.async { p.sync = clip }
                }
                HostStatus.shared.setFileProgress(sessionId: id) { f.progress }
                HostStatus.shared.files(id: id, filesSend)
            } else if let k = viewerKey {
                // Nor does anything go on that was allowed before.
                SessionFiles.forgetKept(FilePeer(key: k, user: grant?.user.id))
            }
            if caps.contains(.securityKeys) {
                securityKeys = SessionSecurityKeys(sessionId: id, queue: channel.queue) { [weak self] m in self?.send(.securityKey(m)) }
            }
            if caps.contains(.usb) {
                usb = SessionUSB(sessionId: id, queue: channel.queue, settings: usbSetting, permissions: perms) { [weak self] m in self?.send(.usb(m)) }
            }
            if hides {
                let audit = audit, sid = grant?.sessionId
                let note = { (n: SessionPower.Note) in
                    guard let audit, let sid else { return }
                    switch n {
                    case let .command(a): audit.power(sessionId: sid, action: a.auditName)
                    case .hidden: audit.privacyScreen(sessionId: sid, ended: nil)
                    case let .shown(reason): audit.privacyScreen(sessionId: sid, ended: PrivacyReason.auditName(reason))
                    }
                }
                power = SessionPower(id: id, viewer: viewerKey ?? Data(), relayed: relaySessionId != nil, commands: powerSetting.commands, hiding: powerSetting.hiding, audit: note,
                                     send: { [weak self] m in self?.send(m) }, endSession: { [weak self] in self?.end() })
            }
            // Size the virtual display for this viewer (pixels and refresh rate; max_fps is the viewer
            // monitor's refresh), or switch the Mac's display mode if the policy says so, then capture once.
            // View only (ENTERPRISE.md §6.7): the viewer's size drives scaling only; this Mac's
            // display mode and resolution (and the virtual display) are left alone.
            guard ManagedPermissions.hostAdaptsDisplay(perms) else {
                log("session \(id): view-only managed session: the display mode is left as it is")
                startStreaming(caps: caps, mode: mode, maxFps: maxFps, viewW: viewW)
                return
            }
            DisplayModeController.shared.sessionBegan(id: id, viewW: viewW, viewH: viewH, viewerHz: Int(maxFps)) { [weak self] in
                self?.refreshMatchOptions()
                self?.channel.queue.async {
                    guard let self, !self.ended else { return }
                    self.startStreaming(caps: caps, mode: mode, maxFps: maxFps, viewW: viewW)
                }
            }
            return
        }
        if filesOnly {
            switch msg {
            case let .ping(t): send(.pong(clientTimeUs: t, hostTimeUs: hostTimeMicros()))
            case let .file(m): files?.handle(m)
            case let .folder(m): files?.handle(m)
            default:
                // Nothing else has a meaning here, so the other side isn't what it says it is.
                log("session \(id): message type \(d.first ?? 0) on a connection for files only; closing")
                end()
            }
            return
        }
        if testMode {  // never inject input or capture in test mode
            if case let .ping(t) = msg { send(.pong(clientTimeUs: t, hostTimeUs: hostTimeMicros())) }
            return
        }
        // Managed sessions enforce their permissions on everything the viewer sends (§6.3).
        if let p = permissions, !ManagedPermissions.hostAccepts(msg, p) {
            if case let .file(.offer(fid, _, _)) = msg {
                send(.file(.answer(id: fid, status: FileStatus.declined, detail: "this session doesn't allow files to this computer")))
            }
            return
        }
        switch msg {
        case let .mouseMove(x, y):
            guard !mainClosed else { return }  // it was over a window that is closed now
            Power.wakeDisplay()
            inputQueue.async { self.injector.mouseMove(x: x, y: y) }
        case let .mouseButton(b, down): inputQueue.async { self.injector.mouseButton(b, down: down) }
        case let .mouseWheel(dx, dy): inputQueue.async { self.injector.wheel(dx: dx, dy: dy) }
        case let .key(u, down): Power.wakeDisplay(); inputQueue.async { self.injector.key(usage: u, down: down) }
        case .releaseAll: inputQueue.async { self.injector.releaseAll() }
        case let .scroll(precise, dx, dy): inputQueue.async { self.injector.scroll(precise: precise, dx: dx, dy: dy) }
        case let .mouseDelta(dx, dy): Power.wakeDisplay(); inputQueue.async { self.injector.mouseDelta(dx: dx, dy: dy) }
        case let .keyExtra(k): Power.wakeDisplay(); inputQueue.async { self.injector.keyExtra(k) }
        case let .pen(p):
            guard !mainClosed else { return }  // as with a move
            Power.wakeDisplay()
            inputQueue.async { self.injector.pen(p) }
        case .touch, .pad: break  // never offered (§3.10, §11.5)
        case .requestKeyframe:
            // A base keyframe still on its way (queued here or being taken by the network stack)
            // answers this request; the pipeline checks the ones it is encoding.
            pipeline?.requestKeyframe(alreadyCovered: { [weak self] in self?.video.keyframeUnsent ?? false })
        case let .viewSize(rawW, rawH), let .viewSizeOnScreen(rawW, rawH, _):
            guard let view = ViewSizeLimits.clamp(Int(rawW), Int(rawH)) else {
                peerLog("session \(id): ignoring ViewSize \(rawW)x\(rawH)")
                return
            }
            let vw = view.w, vh = view.h
            guard lastViewSize.map({ $0 != (vw, vh) }) ?? true else { return }
            lastViewSize = (vw, vh)
            HostStatus.shared.viewSize(id: id, w: vw, h: vh)
            let rescale: (Bool) -> Void = { [weak self] switched in
                guard let self, !self.ended, let p = self.pipeline else { return }
                let target = min(self.settings.maxWidth, vw)
                if switched { p.setMaxWidth(target); return }
                guard target != p.options.maxWidth else { return }
                self.channel.queue.async {
                    guard !self.ended else { return }
                    self.peerLog("session \(self.id): viewer now \(vw)px wide -> re-capturing at max width \(target)")
                }
                Task {
                    do { try await p.restart(maxWidth: target) }
                    catch { log("session \(self.id): restart failed: \(error)") }
                }
            }
            // View only (§6.7): scaling only, never a display mode change.
            guard ManagedPermissions.hostAdaptsDisplay(permissions) else { rescale(false); return }
            // Debounced; may switch the display mode, in which case the display-change observer re-captures.
            DisplayModeController.shared.viewSizeChanged(id: id, viewW: vw, viewH: vh, then: rescale)
        case let .setMode(mode, br, fps):
            guard let p = pipeline else { return }
            let currentFps = nextMode?.2 ?? modeChangeInProgress?.2 ?? p.options.fps
            let limits = SetModeLimits.clamp(bitrateKbps: br, maxFps: fps, hostFps: settings.fps, currentFps: currentFps)
            nextMode = (supportsSharp ? mode : .fast, limits.bitrateKbps, limits.fps)
            applyNextMode()
            streams?.set(mode: supportsSharp ? mode : .fast, bitrateKbps: limits.bitrateKbps, fps: limits.fps)
        case let .ping(t): send(.pong(clientTimeUs: t, hostTimeUs: hostTimeMicros()))
        case let .audioEnable(on):
            peerLog("session \(id): viewer \(on ? "unmuted" : "muted") audio")
            audio?.setEnabled(on)
            if audio != nil { HostStatus.shared.audio(id: id, on ? "on" : "muted") }
        case let .sound(.codec(c)): audio?.want(codec: c)
        case .sound: break  // a microphone, which this Mac never offered to take (§14)
        case let .clipboard(c): clipboard?.apply(c)
        case let .clipboardSwitch(on):
            guard on <= 1, let c = clipboard, c.switches, c.turn(on: on == 1) else { return }
            if on == 0 { files?.copied?.revoke() }
            files?.pasteHere?.paste.turn(on: on == 1)
        case let .clipboardTakes(formats): clipboard?.viewerTakes(formats)
        case let .file(m): files?.handle(m)  // nil unless negotiated in this authenticated session
        case let .securityKey(m): securityKeys?.receive(m)  // nil unless the viewer set caps bit 17 (§7.7)
        case let .powerCommand(a): power?.command(a)  // nil unless the viewer set caps bit 25 (§12)
        case let .privacySwitch(on): if on <= 1 { power?.hide(on == 1) }
        case let .usb(m): usb?.receive(m)  // nil unless the viewer set caps bit 18 (§8.1)
        case let .awayServer(m):
            guard let handover, !heardAwayServer else { return }
            heardAwayServer = true
            if handover.heard(m, viewer: clientName, key: viewerKey ?? Data()) { HostAway.shared.given() }
        case let .udp(m): if let ignored = video.receive(m) { peerLog("session \(id): \(ignored)") }
        case let .stream(m): receive(m)
        case let .latencyEnable(f):
            let enabled = f & 1 != 0
            if !enabled { updateViewerLatency(nil) }
            if timingEnabled != enabled {
                timingEnabled = enabled
                peerLog("session \(id): viewer \(enabled ? "enabled" : "disabled") per-frame latency timing")
            }
        case let .latencyReport(r):
            updateViewerLatency(timingEnabled && r.hasTimingData ? r : nil)
        case let .matchDisplay(request):
            guard matchEnabled, helloSent, ManagedPermissions.hostAdaptsDisplay(permissions) else { return }
            DispatchQueue.main.async { [weak self] in self?.matchDisplay(request) }
        case let .setDisplayPreference(m):
            guard let p = DisplayModePreference(wire: m) else { peerLog("session \(id): unknown display preference \(m)"); return }
            DisplayModeController.shared.setSessionPreference(id: id, p) { [weak self] _ in self?.sendDisplayInfo() }
        case let .selectDisplay(d): selectDisplay(d, by: .selected)
        case let .folder(m): files?.handle(m)  // nothing unless FileCaps had the bit for it (§15)
        case .updateHost: if relaySessionId == nil { AppUpdates.shared.asked(by: self, viewer: clientName, key: viewerKey) }
        case .hello, .filesHello, .pairConfirm: break
        }
    }

    private func tellFolders(_ perms: CloudPermissions?) -> (FolderMessage, (() -> Void)?) -> Void {
        { [channel] m, sent in
            if let p = perms, !ManagedPermissions.hostMaySend(.folder(m), p) { sent?(); return }
            channel.send(HostMessage.folder(m).encoded, completion: sent.map { f in { _ in f() } })
        }
    }

    /// This connection, only for files, has a place (PROTOCOL.md §15.1): from now on the viewer can look through the
    /// folders. Session queue.
    func runFiles() {
        guard filesOnly, !ended, phase == .streaming, files == nil, let key = viewerKey else { return }
        let peer = FilePeer(key: key)
        send(.serverHello(version: GlideHandshake.version, hostName: Host.current().localizedName ?? "Mac", config: VideoConfig(width: 0, height: 0, codec: .h264, chroma: .yuv420, scale: 1)))
        send(.hostType(.mac))
        guard foldersOn() else {
            log("session \(id): “\(clientName)” wants to look through the files here: turned off")
            SessionFiles.keptAlone.forget(peer)
            return sayGoodbye(FileStatus.declined, HostFileWindow.off)
        }
        let ch = channel, v = FilesVisitor(id: id, key: key, name: clientName)
        let f = SessionFiles(sessionId: id, viewerName: clientName, config: settings.files, peer: peer,
                             capsFlags: (settings.files.receive ? FileMessage.capsReceive : 0) | FileMessage.capsFolders,
                             folders: .init(alone: true, allowed: foldersOn, tell: tellFolders(nil)),
                             send: { m, onSent in ch.send(HostMessage.file(m).encoded, completion: onSent.map { f in { _ in f() } }) },
                             backlog: { ch.bytesInFlight })
        files = f
        visitor = v
        log("session \(id): “\(clientName)” (\(GlideHandshake.fingerprint(key))) has the files of this computer open")
        HostStatus.shared.update { $0.filesOpen.append(v) }
        HostStatus.shared.setFileProgress(sessionId: id) { f.progress }
        SessionFiles.visits.opened(v)
        send(.file(f.caps))
    }

    /// Files are on their way on this connection.
    var movesFiles: Bool { files?.moves ?? false }

    /// SkCaps (PROTOCOL.md §7.2): what this host offers now, sent first after ServerHello and the
    /// other caps (only if something is offered), then whenever the setting changes. Session queue.
    private func offerSecurityKeys(first: Bool = false) {
        guard !ended, let sk = securityKeys else { return }
        securityKeysReady = true
        let kinds = SecurityKeyPolicy.usableKinds(setting: securityKeysSetting, permissions: permissions)
        if first && kinds == 0 {
            let why = !securityKeysSetting ? "off on this host (Settings → Sharing)" : "not forwarded in Glide Cloud sessions yet"
            log("session \(id): the viewer can forward security keys; \(why)")
        }
        sk.setOffer(kinds)
    }

    /// Settings → Sharing turned security-key forwarding on or off: offered (or withdrawn) at
    /// once, with SkCaps (§7.2 step 3). Withdrawing closes the channels and removes the socket.
    func securityKeysSettingChanged(_ on: Bool) {
        channel.queue.async { [weak self] in
            guard let self, !self.ended, self.securityKeysSetting != on else { return }
            self.securityKeysSetting = on
            if self.securityKeysReady { self.offerSecurityKeys() }
        }
    }

    /// Settings → Sharing changed USB redirection: offered, narrowed or withdrawn at once with a
    /// new UsbCaps (§8.1 step 3); devices already attached stay until the viewer detaches them.
    /// Kept even before ClientHello, for the SessionUSB made then.
    func usbSettingChanged(_ s: USBSettings?) {
        channel.queue.async { [weak self] in
            guard let self, !self.ended else { return }
            self.usbSetting = s
            self.usb?.settingsChanged(s)
        }
    }

    /// Settings → Sharing changed the power commands or the privacy screen: a new PowerCaps (§12.1).
    func powerSettingChanged(commands: Bool, hiding: Bool) {
        channel.queue.async { [weak self] in
            guard let self, !self.ended else { return }
            self.powerSetting = (commands, hiding)
            self.power?.allow(commands: commands, hiding: hiding)
        }
    }

    /// DisableUSBRedirection changed: SessionUSB reads it again and sends a new UsbCaps.
    func usbPolicyChanged() {
        channel.queue.async { [weak self] in
            guard let self, !self.ended else { return }
            self.usb?.settingsChanged(self.usbSetting)
        }
    }

    private func updateViewerLatency(_ report: LatencyReport?) {
        guard viewerLatency != report else { return }
        viewerLatency = report
        HostStatus.shared.viewerLatency(id: id, report)
    }

    /// Run one reconfiguration at a time and keep only the most recent request while it runs.
    private func applyNextMode() {
        guard !ended, modeChangeInProgress == nil, let p = pipeline, let (mode, br, fps) = nextMode else { return }
        nextMode = nil
        let current = p.options
        guard (mode, br, fps) != (current.mode, current.bitrateKbps, current.fps) else { return }
        modeChangeInProgress = (mode, br, fps)
        peerLog("session \(id): setMode \(mode) bitrate=\(br)kbps fps=\(fps)")
        Task {
            do { try await p.restart(mode: mode, bitrateKbps: br, fps: fps) }
            catch {
                log("session \(id): restart failed: \(error)")
                if !(error is VideoPipeline.Stopped) { await captureLoop(p) }
            }
            channel.queue.async { [self] in
                modeChangeInProgress = nil
                applyNextMode()
            }
        }
    }

    /// `viewW`: clamped to `ViewSizeLimits`, 0 = unknown.
    private func startStreaming(caps: CodecCaps, mode: StreamMode, maxFps: UInt8, viewW: Int) {
        let video = MacVideo.choose(caps: caps, encodes: MacVideo.encodes)
        supportsSharp = video.sharp
        let m: StreamMode = supportsSharp ? mode : .fast
        let fps = maxFps > 0 ? min(Int(maxFps), settings.fps) : settings.fps
        // Never send more pixels than the viewer can show 1:1 (e.g. a 5K HiDPI desktop to a 4K monitor).
        let viewerW = lastViewSize?.0 ?? (viewW > 0 ? viewW : settings.maxWidth)
        if let a = accepted { self.video.connected(viewer: a.viewerKey, rttUs: a.rttUs) }
        let p = VideoPipeline(options: .init(displayID: ActiveDisplay.current(), mode: m, codec: video.codec, fps: fps, bitrateKbps: settings.bitrateKbps, maxWidth: min(settings.maxWidth, viewerW)))
        pipeline = p
        let maxInFlight = settings.maxInFlightBytes
        p.canSend = { [weak self] in self?.video.canSend() ?? false }
        p.onCeilingChanged = { [weak self] ceiling in self?.video.newCeiling(ceiling) }
        if caps.contains(.displays), caps.contains(.streams) { setUpStreams(p, udp: caps.contains(.udpVideo)) }
        p.onAdaptiveCap = { [weak self, weak p] change in
            guard let self, let p else { return }
            Task {
                do { try await p.restart(adaptive: change) } catch {
                    log("session \(self.id): restart failed: \(error)")
                    if !(error is VideoPipeline.Stopped) { await self.captureLoop(p) }
                }
            }
        }
        if caps.contains(.audioPCM) { setUpAudio(p, maxInFlight: maxInFlight) }
        var sentHello = false
        // Weak `p`: the pipeline owns these callbacks (a strong capture would keep every pipeline
        // of the session alive forever).
        p.onConfig = { [weak self, weak p] cfg, sharpCfg in
            guard let self, let p else { return }
            self.video.newCapture(cfg, sharpCfg)
            self.streams?.mainCaptured(cfg, fps: p.options.effectiveFps)
            if !sentHello {
                sentHello = true
                self.send(.serverHello(version: GlideHandshake.version, hostName: Host.current().localizedName ?? "Mac", config: cfg))
                self.send(.hostType(.mac))
                if self.relaySessionId == nil, let h = self.handover { self.send(.awayServer(h.says)) }
                // Only to a computer that connects directly: an organization updates its computers.
                if self.relaySessionId == nil { AppUpdates.shared.joined(self, key: self.viewerKey) }
                // Only to viewers with caps bit 21 (PROTOCOL.md §3.7), after HostType, which its words depend on.
                if caps.contains(.hostState) { self.channel.queue.async { [weak self] in self?.watchScreen() } }
                if let sharpCfg { self.send(.sharpLayerConfig(sharpCfg)) }
                if let clip = self.clipboard {
                    // Only to viewers with caps bit 8 or 24 (PROTOCOL.md §5), and only after ServerHello.
                    self.send(.clipboardCaps(formats: ClipboardData.capsText | ClipboardData.capsPNG | ClipboardData.capsFormatted | (clip.privacyNegotiated ? ClipboardData.capsPrivacy : 0)
                        | (clip.switches ? ClipboardData.capsSwitch : 0), maxBytes: UInt32(ClipboardData.maxBytes)))
                }
                // Only to viewers with caps bit 11 (PROTOCOL.md §6), after ServerHello.
                if let f = self.files { self.send(.file(f.caps)) }
                self.clipboard?.start()  // after FileCaps: it may announce copied files (§6.7)
                // Only to viewers with caps bit 12 (PROTOCOL.md §3.6), after ServerHello.
                if caps.contains(.inputExt) { self.send(.inputCaps(.macHost(caps))) }
                // Only to viewers with caps bit 26 (PROTOCOL.md §11.1): they say why a controller does nothing.
                if caps.contains(.gamepads) { self.send(.pad(.macCaps)) }
                // Only to viewers with caps bit 17 (PROTOCOL.md §7.2), after the other caps.
                if caps.contains(.securityKeys) { self.channel.queue.async { [weak self] in self?.offerSecurityKeys(first: true) } }
                // Only to viewers with caps bit 18 (PROTOCOL.md §8.1), after SkCaps; none without a controller.
                if caps.contains(.usb) { self.channel.queue.async { [weak self] in self?.usb?.start() } }
                // Only to viewers with caps bit 25 and control (PROTOCOL.md §12.1), after ServerHello.
                if caps.contains(.power) { self.channel.queue.async { [weak self] in self?.power?.start() } }
                // Only to viewers with caps bit 19 (PROTOCOL.md §9.1), after the other caps.
                if caps.contains(.udpVideo) { self.channel.queue.async { [weak self] in self?.video.offerUdp() } }
                // Only to viewers with caps bits 13 and 29 (PROTOCOL.md §13), before the first DisplayList.
                if self.streams != nil { self.send(.stream(.caps(max: SessionStreams.maxExtra))) }
                // Only to viewers with caps bits 9 and 10 (PROTOCOL.md §3.2), after the other caps.
                if caps.contains([.audioPCM, .audioOpus]), !self.audioOff { self.send(.sound(.caps(.opus))) }
                if self.audioOff { self.send(.audioConfig(.off)) }
                self.audio?.arm()
                self.helloSent = true
                self.sendDisplayInfo()
            } else {
                self.video.announce(cfg, sharpCfg)
            }
            // Still on the pipeline queue, so this goes out before the first frame of the capture.
            self.displayCaptured(p.options.displayID)
            HostStatus.shared.video(id: self.id, config: cfg, hybrid: sharpCfg != nil)
            // Cursor bitmaps are in encoded pixels: backing scale x (encoded width / native width).
            // Input maps onto the display actually being captured (it changes when the lid closes or a
            // monitor is swapped; the display-change observer re-captures).
            let shown = p.options.displayID
            self.inputQueue.async { self.injector.setDisplay(shown) }
            let mode = ActiveDisplay.mode(of: shown)  // also right for Glide's own virtual display
            let native = CGFloat(mode?.pixelWidth ?? Int(cfg.width))
            self.cursor.scale = CGFloat(cfg.scale) * CGFloat(cfg.width) / max(native, 1)
        }
        p.onStreamStopped = { [weak self, weak p] error in
            let text = error.localizedDescription
            DispatchQueue.main.async {
                guard let self, let p, !self.ended else { return }
                let delay = self.nextStreamRestartDelay()
                HostStatus.shared.captureError(id: self.id, "capture stopped (\(text)), retrying")
                // A re-capture already due sooner (e.g. the display change that stopped the stream)
                // covers this one.
                self.scheduleRecapture(p, after: delay, why: "capture stream stopped (\(text)), retrying in \(delay) s", keepEarlier: true)
            }
        }
        p.onFrame = { [weak self] f in self?.video.frame(f) }
        cursor.onShape = { [weak self] shape, isNew in
            if isNew {
                self?.send(.cursorShape(id: shape.id, w: UInt16(shape.w), h: UInt16(shape.h), hotX: UInt16(shape.hotX), hotY: UInt16(shape.hotY), bgra: shape.bgra))
            } else {
                self?.send(.cursorShapeRef(id: shape.id))
            }
        }
        Task { await self.captureLoop(p) }
    }

    // MARK: Every display at once (PROTOCOL.md §13)

    private func setUpStreams(_ p: VideoPipeline, udp: Bool) {
        let extra = SessionStreams(sessionId: id, queue: channel.queue, video: video, makeLink: { [weak self, channel, settings, id] stream in
            let link = VideoLink(sessionId: id, stream: stream, channel: channel, maxChannelBytes: settings.maxInFlightBytes)
            self?.setUp(link)
            return link
        })
        extra.send = { [weak self] m in self?.send(.stream(m)) }
        extra.settings = { [weak self, weak p] in
            guard let self, let p else { return nil }
            var o = p.options
            if let (mode, bitrate, fps) = self.nextMode ?? self.modeChangeInProgress { (o.mode, o.bitrateKbps, o.fps) = (mode, bitrate, fps) }
            return o
        }
        extra.maxWidth = settings.maxWidth
        extra.viewerTakesUdp = udp && away == nil  // `VideoLink.away`
        extra.mainShows = { [weak self] in
            guard let self, !self.mainClosed else { return [] }
            return [self.displayLock.withLock { self.announcedDisplay }, ActiveDisplay.current()].compactMap { $0 }
        }
        extra.mainInTrouble = { [weak self] in self.map { s in s.stateLock.withLock { s.capturing } } ?? false }
        extra.onScale = { [weak self] display, scale in
            guard let self else { return }
            self.cursor.setScale(scale, of: display)
            if scale == nil { self.inputQueue.async { self.injector.leave(display) } }
        }
        streams = extra
        p.makeRoom = { [weak extra] display in await extra?.makeRoom(display) }
    }

    /// Session queue: a message of the viewer's about streams.
    private func receive(_ m: StreamMessage) {
        guard let streams else { return }  // nil unless the viewer set caps bits 13 and 29
        switch m {
        case .close(0): turnMain(on: false)
        case let .open(0, _, w, h): turnMain(on: true, viewW: ViewSizeLimits.clamp(Int(w), Int(h))?.w)
        case let .open(stream, display, w, h): streams.open(stream, display: display, viewW: ViewSizeLimits.clamp(Int(w), Int(h))?.w)
        case let .close(stream): streams.end(stream, .asked)
        case let .focus(stream): streams.focus(stream)
        case let .data(stream, inner):
            guard let msg = try? ClientMessage.decode(inner) else { return }
            switch msg {
            case let .mouseMove(x, y):
                guard let display = streams.display(of: stream) else { return }
                Power.wakeDisplay()
                inputQueue.async { self.injector.mouseMove(x: x, y: y, on: display) }
            case let .pen(p):
                guard let display = streams.display(of: stream) else { return }
                Power.wakeDisplay()
                inputQueue.async { self.injector.pen(p, on: display) }
            case .touch: break  // never offered (§3.10)
            default: if let ignored = streams.receive(msg, for: stream) { peerLog("session \(id): \(ignored)") }
            }
        case .caps, .state: break  // the host's
        }
    }

    /// Session queue: the viewer closed the main window, or opened it again. The sound goes on.
    private func turnMain(on: Bool, viewW: Int? = nil) {
        guard let p = pipeline, mainClosed == on else { return }  // it crossed
        mainClosed = !on
        log("session \(id): the viewer \(on ? "opened the main window again" : "closed the main window; the other displays go on")")
        if on {
            if let viewW { p.setMaxWidth(min(settings.maxWidth, viewW)) }
            send(.stream(.state(stream: 0, open: true, display: ActiveDisplay.current(), reason: 0)))
        } else {
            if matchEnabled { DispatchQueue.main.async { [id] in DisplayModeController.shared.endMatch(id: id) } }
            displayLock.withLock { announcedDisplay = nil }
            streams?.mainClosed()
            inputQueue.async { self.injector.leave(nil) }
        }
        let before = mainTurn
        mainTurn = Task { [weak self] in
            await before?.value
            do { try await p.hold(!on) } catch {
                if let self, !(error is VideoPipeline.Stopped) { Task { await self.captureLoop(p) } }
            }
            guard !on, let self else { return }
            self.channel.queue.async {
                guard !self.ended, self.mainClosed else { return }  // it may be open again
                self.video.dropWaiting()  // nothing about this stream comes after "closed"
                self.send(.stream(.state(stream: 0, open: false, display: 0, reason: StreamMessage.Reason.asked.rawValue)))
                self.sendDisplayList()
            }
        }
    }

    /// An endpoint's host as a numeric address with its zone ("fe80::1%en0"), nil for a name. An
    /// IPv4-mapped IPv6 address comes back as IPv4.
    static func hostString(_ e: NWEndpoint) -> String? {
        guard case let .hostPort(host, _) = e else { return nil }
        switch host {
        case let .ipv4(a): return "\(a)"
        case let .ipv6(a):
            let s = "\(a)"
            if s.lowercased().hasPrefix("::ffff:"), s.contains(".") { return String(s.dropFirst(7)) }
            return s
        default: return nil
        }
    }

    /// System audio for viewers that advertise it (§3.2). host.json `audio.enabled: false` or
    /// GLIDE_NO_AUDIO=1 turns it off host-side.
    private func setUpAudio(_ p: VideoPipeline, maxInFlight: Int) {
        let envOff = ProcessInfo.processInfo.environment["GLIDE_NO_AUDIO"] == "1"
        let orgOff = permissions.map { !ManagedPermissions.hostSendsAudio($0) } ?? false
        guard !envOff && !orgOff && settings.audioEnabled else {
            log("session \(id): audio disabled on this host (\(envOff ? "GLIDE_NO_AUDIO=1" : orgOff ? "not allowed for this managed session" : "Settings → Sharing"))")
            audioOff = true  // tell the viewer right after ServerHello
            HostStatus.shared.audio(id: id, "off")
            return
        }
        let a = AudioPipeline()
        a.send = { [weak self] m in
            if case let .audioConfig(cfg) = m { log("audio: -> \(cfg.codec) \(cfg.sampleRate) Hz \(cfg.channels) ch, \(cfg.frameSamples) samples/frame") }
            self?.send(m)
        }
        // Audio is tiny; drop it only when the backlog is far past the video limit.
        a.canSend = { [weak self] in (self?.channel.bytesInFlight ?? 0) < maxInFlight * 2 }
        p.audio = a
        audio = a
        HostStatus.shared.audio(id: id, "on")
    }

    /// Starts capture, retrying until it works or the session ends. The display can be unavailable
    /// (asleep, locked, reconfiguring); the session stays alive meanwhile so input still reaches the
    /// Mac (which wakes the display).
    private var capturing = false  // stateLock
    private func captureLoop(_ p: VideoPipeline) async {
        let mine = stateLock.withLock { () -> Bool in
            defer { capturing = true }
            return !capturing
        }
        guard mine else { return }
        defer { stateLock.withLock { capturing = false } }
        var attempt = 0
        while !ended {
            attempt += 1
            do {
                try await p.start()
                // end() may have run while capture was starting (a viewer that dropped right away, or
                // a new session replacing this one): never leave that capture running.
                if ended { await p.shutdown(); return }
                DispatchQueue.main.async { [weak self] in self?.lastCaptureStart = Date() }
                let attempts = attempt
                channel.queue.async { [self] in  // like end(), so end's teardown can't be undone here
                    guard !ended else { return }
                    cursor.start()
                    if statsTimer == nil { startStats() }
                    if displayObserver == nil { watchDisplayChanges() }
                    if attempts > 1 { log("session \(id): capture started after \(attempts) attempts") }
                }
                HostStatus.shared.captureError(id: id, nil)
                return
            } catch let stopped as VideoPipeline.Stopped {
                // Shut down (the session ended), or a re-capture stopped this start: start over now.
                if stopped.final || ended { return }
                attempt -= 1
            } catch {
                if matchEnabled { DispatchQueue.main.async { [id] in DisplayModeController.shared.endMatch(id: id, failed: true) } }
                if attempt <= 3 || attempt % 15 == 0 {
                    log("session \(id): capture unavailable (attempt \(attempt), screen recording \(CGPreflightScreenCaptureAccess() ? "granted" : "NOT granted")): \(error.localizedDescription) — waking display and retrying")
                }
                HostStatus.shared.captureError(id: id, CGPreflightScreenCaptureAccess() ? "display unavailable, retrying" : "Screen Recording not granted")
                Power.wakeDisplay()
                try? await Task.sleep(nanoseconds: 2_000_000_000)
            }
        }
    }

    /// Re-capture when the Mac's display mode changes (resolution / HiDPI switch), so the new
    /// pixel size and backing scale take effect without restarting the host.
    private var displayObserver: NSObjectProtocol?
    private var preferenceObserver: NSObjectProtocol?
    private var displayRestart: DispatchWorkItem?
    private func watchDisplayChanges() {
        preferenceObserver = NotificationCenter.default.addObserver(forName: DisplayModeController.preferenceChanged, object: nil, queue: .main) { [weak self] _ in
            self?.sendDisplayInfo()
            if self?.matchEnabled == true { self?.refreshMatchOptions(); self?.sendDisplayList() }
        }
        displayObserver = NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main) { [weak self] _ in
            self?.sendDisplayInfo()
            ActiveDisplay.refreshNames()
            self?.refreshMatchOptions()
            self?.sendDisplayList()  // a display came or went, or a mode/arrangement changed (deduplicated)
            guard let self, !self.ended else { return }
            self.inputQueue.async { self.injector.refreshDisplayBounds() }
            self.channel.queue.async { self.streams?.displaysChanged() }
            guard let p = self.pipeline, !self.mainClosed else { return }
            // Debounce mode-switch churn. The restart re-resolves the display: a selected display that
            // went away falls back to the default, and one that came back is captured again (§3.5).
            self.scheduleRecapture(p, after: 1.0, why: "display configuration changed", onlyIfTargetChanged: true)
        }
    }

    /// Main queue. Backoff for re-capturing after ScreenCaptureKit stopped the stream on its own:
    /// 0.5 s doubling to 30 s while stops keep coming right after each re-capture. A capture that
    /// ran for `streamStopRecovered` before stopping counts as recovered: back to 0.5 s.
    private var streamStops = 0
    /// Main queue. When the last capture (re)start succeeded.
    private var lastCaptureStart: Date?
    private static let streamStopRecovered: TimeInterval = 10
    private func nextStreamRestartDelay() -> TimeInterval {
        if let started = lastCaptureStart, Date().timeIntervalSince(started) >= Self.streamStopRecovered { streamStops = 0 }
        streamStops += 1
        return min(30, 0.5 * pow(2, Double(min(streamStops - 1, 6))))
    }

    /// Main queue. Restarts capture after `delay`, replacing a pending restart (debounce), or with
    /// `keepEarlier` leaving a pending restart that is due no later alone.
    private var displayRestartDue: DispatchTime?
    private var displayRestartSeq = 0
    /// `onlyIfTargetChanged`: skip the re-capture if the running capture still captures what a new
    /// one would (`CaptureTarget`): a monitor leaving a mirror set, or another display's mode or
    /// arrangement changing, used to cost a re-capture and a full keyframe each, several in a row
    /// (`GLIDE_RECAPTURE_ALWAYS=1` restores that).
    private func scheduleRecapture(_ p: VideoPipeline, after delay: TimeInterval, why: String, keepEarlier: Bool = false, onlyIfTargetChanged: Bool = false) {
        let due = DispatchTime.now() + delay
        if keepEarlier, let pending = displayRestartDue, displayRestart?.isCancelled == false, pending <= due { return }
        displayRestart?.cancel()
        displayRestartSeq += 1
        let seq = displayRestartSeq
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            if self.displayRestartSeq == seq { self.displayRestart = nil; self.displayRestartDue = nil }
            guard !self.ended else { return }
            if onlyIfTargetChanged, ProcessInfo.processInfo.environment["GLIDE_RECAPTURE_ALWAYS"] != "1",
               let running = p.runningTarget, !CaptureTarget.recaptureNeeded(running: running, wanted: p.wantedTarget()) {
                log("session \(self.id): \(why); still capturing \(running) -> no re-capture needed")
                return
            }
            log("session \(self.id): \(why) -> re-capturing")
            Task { await p.stop(); await self.captureLoop(p) }
        }
        displayRestart = work
        displayRestartDue = due
        DispatchQueue.main.asyncAfter(deadline: due, execute: work)
    }

    // MARK: Multiple displays (PROTOCOL.md §3.5)

    /// Stream display `display` (0 = the default) for the rest of this session. `reason`: .selected
    /// (the viewer's SelectDisplay) or .host (the menu bar). Any thread.
    func selectDisplay(_ display: UInt32, by reason: DisplayChangeReason) {
        DispatchQueue.main.async { [weak self] in
            guard let self, self.authed, !self.ended else { return }
            ActiveDisplay.refreshNames()
            var identity: DisplayIdentity?
            if display != 0 {
                guard let d = ActiveDisplay.descriptor(display) else {
                    log("session \(self.id): display \(display) is not available; staying on \(ActiveDisplay.current())")
                    if self.displaysEnabled {
                        let now = self.displayLock.withLock { self.announcedDisplay } ?? ActiveDisplay.current()
                        self.send(.displayChanged(id: now, reason: DisplayChangeReason.unavailable.rawValue, requested: display))
                    }
                    return
                }
                identity = d.identity
            }
            ActiveDisplay.select(identity, owner: self.id)
            let target = ActiveDisplay.current()
            log("session \(self.id): \(reason == .host ? "Mac menu" : "viewer") selected \(identity.map { "display \(display) “\($0.name)”" } ?? "the default display") -> streaming \(target)")
            guard let p = self.pipeline else {
                // Not capturing yet: the first capture picks the selection up; move the mode policy now.
                DisplayModeController.shared.servedDisplayChanged { _ in }
                return
            }
            let shown = self.displayLock.withLock { self.announcedDisplay }
            if target == shown {
                self.sendDisplayList()  // selected_id changed
                if self.displaysEnabled { self.send(.displayChanged(id: target, reason: reason.rawValue, requested: display)) }
                return
            }
            self.displayLock.withLock { self.pendingSwitch = (reason, display) }
            // Restore the old display's mode, apply the policy to the new one, then capture it once.
            DisplayModeController.shared.servedDisplayChanged { [weak self] _ in
                guard let self, !self.mainClosed else { return }  // answered when the main stream goes on
                self.scheduleRecapture(p, after: 0, why: "display \(target) selected")
            }
        }
    }

    /// Pipeline queue, on every capture (re)start right after its VideoConfig: if the captured
    /// display changed, tell the viewer which one it sees now (DisplayList, then DisplayChanged).
    /// Input follows the captured display via `injector.setDisplay` in onConfig.
    private func displayCaptured(_ shown: CGDirectDisplayID) {
        let (prev, pending) = displayLock.withLock { () -> (CGDirectDisplayID?, (reason: DisplayChangeReason, requested: UInt32)?) in
            let prev = announcedDisplay, pending = pendingSwitch
            announcedDisplay = shown
            pendingSwitch = nil
            return (prev, pending)
        }
        let ds = ActiveDisplay.displays()
        let name = ds.first { $0.id == shown }?.name ?? "display \(shown)"
        guard prev != nil || pending != nil else { sendDisplayList(); return }  // the first capture, or it goes on (§13)
        guard prev != shown || pending != nil else { return }
        let sel = ActiveDisplay.selection
        var reason = pending?.reason ?? DisplaySelection.unrequestedReason(selection: sel, now: shown, displays: ds)
        var requested = pending?.requested ?? (reason == .fallback ? (sel?.id ?? 0) : reason == .restored ? shown : 0)
        if let pending, pending.requested != 0, prev == shown || (prev == nil && shown != pending.requested) {
            reason = .unavailable  // capture couldn't get the requested display
            requested = pending.requested
        }
        log("session \(id): now streaming display \(shown) “\(name)” (was \(prev.map(String.init) ?? "-"), \(reason))")
        sendDisplayList()
        if displaysEnabled { send(.displayChanged(id: shown, reason: reason.rawValue, requested: requested)) }
        sendDisplayInfo()
    }

    /// Only the current owner can offer a mode change. Main queue.
    private func refreshMatchOptions() {
        guard matchEnabled else { return }
        let options = DisplayModeController.shared.matchOptions(id: id)
        displayLock.withLock { matchOptions = options }
    }

    private func matchDisplay(_ request: DisplayMatch) {
        guard !ended, let p = pipeline else { return }
        let (shown, offered) = displayLock.withLock { (announcedDisplay, matchOptions) }
        guard request.kind == .restore || (!mainClosed && shown == request.display &&
              (request.kind == .virtual ? offered.virtual : offered.physical)) else {
            send(.displayMatchResult(token: request.token, result: .refused))
            return
        }
        DisplayModeController.shared.match(id: id, request) { [weak self, weak p] result in
            guard let self, !self.ended, let p else { return }
            // Request Retina detail independently of the old ViewSize. Leave the host's
            // encoder limit and adaptive caps in force. Release puts the old limit back.
            if result == .matched, let size = request.size {
                if self.widthBeforeMatch == nil { self.widthBeforeMatch = p.options.maxWidth }
                p.setMaxWidth(min(self.settings.maxWidth, size.width * 2))
            } else if let old = self.widthBeforeMatch {
                self.widthBeforeMatch = nil
                p.setMaxWidth(old)
            }
            if !self.mainClosed {
                self.scheduleRecapture(p, after: 0.3, why: "window matching changed", onlyIfTargetChanged: true)
            }
            self.refreshMatchOptions()
            self.sendDisplayList()
            self.sendDisplayInfo()
            self.send(.displayMatchResult(token: request.token, result: result))
        }
    }

    /// DisplayList (§3.5) if the viewer supports it and it changed since the last one. Any thread.
    private func sendDisplayList() {
        guard displaysEnabled, helloSent, !ended else { return }
        var ds = ActiveDisplay.displays()
        if matchEnabled {
            let offers = displayLock.withLock { matchOptions }
            for i in ds.indices {
                let virtual = ActiveDisplay.isVirtual(ds[i].id)
                if virtual { ds[i].flags |= DisplayDescriptor.flagVirtual }
                if (virtual ? offers.virtual : offers.physical), CGDisplayIsInMirrorSet(ds[i].id) == 0 {
                    ds[i].flags |= DisplayDescriptor.flagMatch
                }
            }
        }
        let streamed = mainClosed ? 0 : displayLock.withLock { announcedDisplay } ?? ActiveDisplay.current()
        let sel = ActiveDisplay.selection
        let msg = HostMessage.displayList(streamed: streamed, selected: sel.map { $0.match(in: ds) ?? $0.id } ?? 0, displays: ds).encoded
        let changed = displayLock.withLock { () -> Bool in
            guard msg != lastDisplayList else { return false }
            lastDisplayList = msg
            return true
        }
        if changed { channel.send(msg) }
    }

    /// DisplayInfo (§3.3): current preference + mode, sent after ServerHello and whenever it changes.
    private var helloSent = false
    private var lastDisplayInfo: Data?
    private func sendDisplayInfo() {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let dm = DisplayModeController.shared
            let msg = HostMessage.displayInfo(preference: dm.effectivePreference, mode: dm.currentMode())
            self.channel.queue.async {
                guard self.helloSent, !self.ended else { return }
                let enc = msg.encoded
                guard enc != self.lastDisplayInfo else { return }
                self.lastDisplayInfo = enc
                self.channel.send(enc)
            }
        }
    }

    private func startStats() {
        let t = DispatchSource.makeTimerSource(queue: channel.queue)
        t.schedule(deadline: .now() + 5, repeating: 5)
        var nextLog = DispatchTime.now() + 60
        t.setEventHandler { [weak self] in
            guard let self, let p = self.pipeline else { return }
            let now = DispatchTime.now()
            let logStats = now >= nextLog
            if logStats { nextLog = now + 60 }
            p.queue.async {
                guard !self.ended else { return }
                var s = p.stats
                p.stats.reset()
                s.encodeMs.sort()
                let med = s.encodeMs.isEmpty ? 0 : s.encodeMs[s.encodeMs.count / 2]
                let p95 = s.encodeMs.isEmpty ? 0 : s.encodeMs[min(s.encodeMs.count - 1, s.encodeMs.count * 95 / 100)]
                s.sharpMs.sort(); s.diffUs.sort()
                let diffMed = s.diffUs.isEmpty ? 0 : s.diffUs[s.diffUs.count / 2] / 1000
                let sharpMed = s.sharpMs.isEmpty ? 0 : s.sharpMs[s.sharpMs.count / 2]
                func pct(_ a: [Double], _ p: Int) -> Double? { let v = a.sorted(); return v.isEmpty ? nil : v[min(v.count - 1, v.count * p / 100)] }
                let capMed = pct(s.captureMs, 50), capP95 = pct(s.captureMs, 95), waitMed = pct(s.waitMs, 50)
                HostStatus.shared.stats(id: self.id, fps: Double(s.encoded) / 5, mbps: Double(s.bytes) * 8 / 5 / 1e6, encodeMs: med, captureMs: capMed)
                let (stale, queuedKB) = self.video.takeDropped()
                guard logStats else { return }
                if let capMed, let capP95 {
                    log(String(format: "latency: capture->callback p50 %.1fms p95 %.1fms, callback->encode p50 %.1fms, encode p50 %.1fms p95 %.1fms", capMed, capP95, waitMed ?? 0, med, p95)
                        + (self.viewerLatency.map { "; viewer " + $0.summary } ?? ""))
                }
                if let line = self.video.udp?.summary { log("session \(self.id): " + line) }
                log(String(format: "stats: sent %.1f fps, %.1f Mbps, encode p50 %.1fms p95 %.1fms, captured %d, keyframes %d, rect frames %d (avg %.1f rects), sharp %d sent/%d dropped (p50 %.1fms), diff p50 %.2fms, identical %d, skipped busy %d / net %d, in-flight %d KB, queued %d KB, stale dropped %d, keyframe requests coalesced %d",
                           Double(s.encoded) / 5, Double(s.bytes) * 8 / 5 / 1e6, med, p95, s.captured, s.keyframes, s.rectFrames, s.rectFrames > 0 ? Double(s.rectCount) / Double(s.rectFrames) : 0, s.sharpSent, s.sharpDropped, sharpMed, diffMed, s.identical, s.skippedBusy, s.skippedNet, self.channel.bytesInFlight / 1024,
                           queuedKB, stale + s.discarded, s.keyframeRequestsCoalesced))
            }
        }
        t.resume()
        statsTimer = t
    }
}

/// Log lines about connections that haven't authenticated. Anyone who can reach the port can
/// open connections (rate-limited ones too), so these lines go through a `LogCoalescer`: a few per
/// address bucket per minute, then one "N more ... suppressed" summary once the minute is over.
enum PeerLog {
    static let coalescer = LogCoalescer(window: 60, perKey: 6, total: 30)
    /// Security events (unknown viewer rejected, pairing requested, v1 viewer rejected) have their
    /// own budget, per address only: connection noise from any peer can't push them out of the log,
    /// and one peer flooding events only silences itself (its count still appears in the summary).
    static let events = LogCoalescer(window: 60, perKey: 6, total: .max, subject: "pairing/authentication events")
    private static let flushLock = NSLock()
    private static var flushScheduled = false

    /// `address`: the peer's IP (bucketed like the rate limiter: IPv4 address, IPv6 /64).
    static func line(_ address: String, _ text: String) {
        let d = coalescer.admit(HandshakeBackoff.key(address), now: ProcessInfo.processInfo.systemUptime)
        if let s = d.summary { log("server: " + s) }
        if d.log { log(text) } else { scheduleFlush() }
    }

    static func event(_ address: String, _ text: String) {
        let d = events.admit(HandshakeBackoff.key(address), now: ProcessInfo.processInfo.systemUptime)
        if let s = d.summary { log("server: " + s) }
        if d.log { log(text) } else { scheduleFlush() }
    }

    /// Reports the suppressed count when the window ends, not only at the next connection.
    private static func scheduleFlush() {
        guard let at = [coalescer.pendingSummaryAt, events.pendingSummaryAt].compactMap({ $0 }).min() else { return }
        let first = flushLock.withLock { () -> Bool in
            defer { flushScheduled = true }
            return !flushScheduled
        }
        guard first else { return }
        let delay = max(1, at - ProcessInfo.processInfo.systemUptime + 0.1)
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + delay) {
            flushLock.withLock { flushScheduled = false }
            let now = ProcessInfo.processInfo.systemUptime
            if let s = coalescer.flush(now: now) { log("server: " + s) }
            if let s = events.flush(now: now) { log("server: " + s) }
            scheduleFlush()  // a newer window may have suppressed lines meanwhile
        }
    }
}

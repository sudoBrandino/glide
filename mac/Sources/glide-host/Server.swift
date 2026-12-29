import AppKit
import CryptoKit
import Foundation
import GlideCore
import Network

/// The LAN listener, the dialer (reverse connect: this Mac dials a PC, docs/PROTOCOL.md §0) and
/// the sessions of this computer's host. Hosting.swift starts and stops it with "Allow this
/// computer to be controlled".
final class Server: @unchecked Sendable {
    private var settingsValue: HostSettings
    /// What the next session starts with (`updateSharing` changes it; a running session keeps its own).
    var settings: HostSettings { lock.lock(); defer { lock.unlock() }; return settingsValue }
    /// The LAN listener (nil while not listening: `listen: false`, or LAN mode off).
    private var listener: NWListener?
    /// host.json / command line want the LAN listener.
    private var wantsListen = false
    /// Org policy (ENTERPRISE.md §7): LAN mode on. Off = no listener, no dialer.
    private var lanAllowed = true
    /// The dial target set while LAN mode was off, restored when it comes back.
    private var dialTargetBeforeLANOff: String??
    /// Active session + connections still authenticating (an unauthenticated connection never
    /// touches the active session; see SessionRegistry).
    let sessions = SessionRegistry<Session>(maxPending: 4)
    var current: Session? { sessions.current }
    var nextId = 1
    let lock = NSLock()
    private var paused = false
    /// "Allow this computer to be controlled" (Hosting.swift). Off: nothing listens, dials or
    /// streams, like paused, but without the menu's Pause state.
    private var enabled = true
    private var dialTarget: (host: String, port: UInt16)?
    /// The generation of the dial whose connection is in flight or whose session is running (nil:
    /// none). A second dial() for the same generation (kickDialer racing the re-check timer) backs off.
    private var dialInFlightGen: Int?
    /// Dial mode: consecutive sessions that ended without authenticating (backoff 2 s → 60 s).
    private var dialFailures = 0
    /// Dial mode: consecutive unreachable TCP connect failures (gentle backoff 2 s → 10 s).
    private var dialConnectFailures = 0
    /// The scheduled redial. `token` lets the work item tell whether it is still the scheduled one
    /// (kickDialer may have taken it over and dialed already).
    private var pendingRedial: (token: Int, work: DispatchWorkItem)?
    private var redialSeq = 0
    /// Dialing is held back until pairing opens (DialPolicy.waitForPairing); logged once per stretch.
    private var waitingForPairing = false
    /// Dialing is paused while another session is active (DialPolicy.waitForSession); resumed from `onEnd`.
    private var waitingForSession = false

    init(settings: HostSettings) throws {
        settingsValue = settings
        sessions.isMoving = { $0.movesFiles }
        ManagedUSBWatch.shared.onChange { [weak self] _ in
            guard let self else { return }
            for session in self.sessions.all { session.usbPolicyChanged() }
        }
    }

    /// Last dial error logged, so an unreachable PC doesn't log the same line every 2 s.
    private var lastDialError: String?
    /// Bumped by `setDialTarget`, so a redial scheduled for an old target does nothing.
    private var dialGeneration = 0
    /// Cached Tailscale status snapshot (`refreshTailscale`, every 60 s; nil while LAN mode is off).
    private var tailscaleStatus: TailscaleStatus?
    /// The first probe has answered (tailscale-only listening waits for it).
    private var tailscaleProbed = false
    /// The address the listener is bound to in tailscale-only mode (nil: all addresses).
    private var listenerBindIP: String?
    var listensOnlyOn: String? { lock.withLock { listenerBindIP } }
    /// The PC's substituted Tailscale address failed before authenticating: dial only the
    /// configured address until the target changes.
    private var skipTailscaleSubstitute = false
    /// Probes run here, one at a time; `lastTailscaleLine` is only touched on it.
    private let tailscaleQueue = DispatchQueue(label: "glide.tailscale", qos: .utility)
    private var lastTailscaleLine: String?

    /// The UDP video sockets (PROTOCOL.md §9), one per local address a session's TCP connection
    /// arrived on (the host sends from that address, §9.2), shared by the paths on it: each path
    /// holds a lease, and the socket closes when the last one is released.
    private var udpSockets: [String: (socket: UdpSocket, leases: Int)] = [:]

    /// Leases the UDP socket for a path's UdpOffer, bound to the TCP connection's local address
    /// `localIP` at the TCP port (one firewall rule for both), or an ephemeral port when that is
    /// taken. nil when none can be bound. Give it back with `releaseUdpSocket`.
    func leaseUdpSocket(localIP: String) -> UdpSocket? {
        lock.lock(); defer { lock.unlock() }
        // Hosting off or LAN mode off: no new sockets (closeUdpSockets closed the old ones).
        guard enabled, lanAllowed else { return nil }
        if let e = udpSockets[localIP], !e.socket.isClosed {
            udpSockets[localIP] = (e.socket, e.leases + 1)
            return e.socket
        }
        let port = settingsValue.port
        do {
            let u = try UdpSocket(ip: localIP, port: port)
            u.onSendError = { line in log("server: UDP video socket on \(localIP): \(line)") }
            log("server: UDP video socket on \(localIP) port \(u.port)\(u.port != port ? " (port \(port) is taken)" : "")")
            udpSockets[localIP] = (u, 1)
            return u
        } catch {
            log("server: can't bind a UDP video socket on \(localIP): \(error); video stays on TCP")
            return nil
        }
    }

    /// A path is done with `socket`: closed once no path uses it.
    func releaseUdpSocket(_ socket: UdpSocket) {
        lock.lock()
        guard let (ip, e) = udpSockets.first(where: { $0.value.socket === socket }) else { lock.unlock(); socket.close(); return }
        let last = e.leases <= 1
        if last {
            // Closed (fd included) before the entry goes, under the lock: a lease that follows
            // binds the same address and port again instead of racing the old fd.
            socket.close()
            udpSockets.removeValue(forKey: ip)
        } else {
            udpSockets[ip] = (socket, e.leases - 1)
        }
        lock.unlock()
        if last { log("server: UDP video socket on \(ip) closed (no path uses it)") }
    }

    /// Hosting or LAN mode off: every socket closes now (their paths fail and the video stays on TCP).
    private func closeUdpSockets() {
        lock.lock(); let all = udpSockets.values.map(\.socket); udpSockets = [:]; lock.unlock()
        for u in all { u.close() }
    }

    /// This Mac's Tailscale address in tailscale-only mode: IPv4, else IPv6 (as glide-host.exe).
    private static func bindIP(_ st: TailscaleStatus?) -> String? {
        guard let st, st.isRunning else { return nil }
        return st.selfNode?.ipv4 ?? st.selfNode?.ipv6
    }

    /// Probes Tailscale in the background (never while LAN mode is off: then it is hidden) and
    /// applies the answer: status for the menu/setup/dialer, and in tailscale-only mode a listener
    /// started, moved to a new Tailscale IP, or stopped when Tailscale is gone.
    func refreshTailscale() {
        tailscaleQueue.async { [self] in
            let probe: TailscaleProbe? = isLANAllowed ? Tailscale.probe() : nil
            setTailscaleStatus(probe?.status, probed: probe != nil)
            let line: String?
            switch probe {
            case let .running(st)?:
                let addr = st.selfPreferredAddress ?? "?"
                let ipNote = (st.selfNode?.ipv4).flatMap { $0 != addr ? " (\($0))" : nil } ?? ""
                let lan = Instance.localAddresses().filter { !Tailscale.isTailscaleIPv4($0.address) }.map(\.address)
                line = "tailscale: connected as \(addr)\(ipNote)" + (lan.isEmpty ? "" : "; LAN fallback: \(lan.joined(separator: ", "))")
            case let .notRunning(state, detail)?:
                let why = detail.flatMap { $0 != state.label && !$0.isEmpty ? " (\($0))" : nil } ?? ""
                line = "tailscale: \(state.label)\(why); using LAN addresses"
            case .notInstalled?, nil: line = nil
            }
            if let line, line != lastTailscaleLine { log(line) }
            lastTailscaleLine = line
        }
    }

    /// `probed`: `st` is the answer of a probe (false: cleared because LAN mode is off). A cleared
    /// status leaves the listener alone and makes tailscale-only listening wait for the next real
    /// probe, so LAN mode coming back doesn't briefly report "Tailscale is not running".
    func setTailscaleStatus(_ st: TailscaleStatus?, probed: Bool) {
        lock.lock()
        tailscaleStatus = st
        tailscaleProbed = probed
        let bindOnly = settingsValue.tailscaleBindOnly
        let manage = bindOnly && wantsListen && lanAllowed && enabled
        let want = Self.bindIP(st), have = listenerBindIP, listening = listener != nil
        lock.unlock()
        HostStatus.shared.update { $0.tailscale = st; $0.tailscaleOnly = bindOnly }
        guard probed, manage, !listening || want != have else { return }
        if listening {
            log(want == nil ? "server: Tailscale is gone; not listening (tailscale-only)" : "server: Tailscale address changed to \(want!)")
            stopListening()
        }
        if want != nil { startListening() } else { HostStatus.shared.update { $0.serverError = "Tailscale-only mode: Tailscale is not running" } }
    }

    func updateTailscale(_ c: HostConfig) {
        lock.lock()
        settingsValue.preferTailscale = c.prefersTailscale
        lock.unlock()
        log("settings: preferTailscale \(c.prefersTailscale ? "on" : "off")")
    }

    /// Change the PC to dial at runtime (setup window): nil stops dialing. The listener keeps
    /// running either way, so whichever direction the network allows connects.
    func setDialTarget(_ target: String?) {
        lock.lock()
        if !enabled, target != nil {
            lock.unlock()
            log("dialer: not dialing \(target!): this computer isn't allowed to be controlled")
            return
        }
        if !lanAllowed, target != nil {
            dialTargetBeforeLANOff = .some(target)
            lock.unlock()
            log("dialer: not dialing \(target!): LAN connections are turned off by the organization")
            return
        }
        dialGeneration += 1
        pendingRedial?.work.cancel(); pendingRedial = nil
        dialFailures = 0
        dialConnectFailures = 0
        lastDialError = nil
        waitingForPairing = false
        waitingForSession = false
        skipTailscaleSubstitute = false
        dialTarget = target.flatMap(Self.parseTarget)
        let t = dialTarget
        lock.unlock()
        HostStatus.shared.update { $0.dialTarget = t.map { "\($0.host):\($0.port)" }; $0.dialDetail = nil }
        if let t { dial(host: t.host, port: t.port) } else { log("dialer: off") }
    }

    static func parseTarget(_ s: String) -> (host: String, port: UInt16)? { DialPolicy.parseTarget(s) }

    /// Shown (menu, setup window) while dialing waits for the pairing window.
    static let waitingForPairingText = "waiting until pairing is opened on this Mac"

    /// Keep a connection to `host:port` alive, redialing after it drops. Idle while another
    /// session (a viewer that dialed in) is active, so there is only ever one, and while no viewer
    /// is paired and the pairing window is closed (DialPolicy): the PC could only be refused then,
    /// which would also grow its per-address backoff for this Mac.
    func dial(host: String, port: UInt16) {
        lock.lock()
        guard let t = dialTarget, t.host == host, t.port == port else { lock.unlock(); return }
        let isPaused = paused || !lanAllowed || !enabled
        let generation = dialGeneration
        lock.unlock()
        let action = DialPolicy.next(paused: isPaused, sessionActive: sessions.current != nil,
                                     pairedViewers: TrustStore.shared.list.count,
                                     pairingOpen: PairingController.shared.window.isOpen())
        switch action {
        case .stop:
            lock.lock(); waitingForSession = false; waitingForPairing = false; lock.unlock()
            return
        case .waitForSession:
            lock.lock()
            waitingForPairing = false  // the viewer row replaces dialDetail
            // The active session's `onEnd` wakes us (resumeDialerIfWaitingForSession), so no 2 s
            // polling; a slow re-check stays as a safety net. Re-check after setting
            // `waitingForSession` so a concurrent end cannot be missed.
            if sessions.current != nil {
                waitingForSession = true
                lock.unlock()
                scheduleRedial(host: host, port: port, generation: generation, idle: true, delay: Self.idleRecheck)
                return
            }
            waitingForSession = false
            lock.unlock()
            scheduleRedial(host: host, port: port, generation: generation, idle: true)
            return
        case .waitForPairing:
            lock.lock()
            let already = waitingForPairing
            waitingForPairing = true
            waitingForSession = false
            // Re-check after setting `waitingForPairing` so a concurrent `kickDialer()` isn't missed.
            let readyNow = PairingController.shared.window.isOpen() || !TrustStore.shared.list.isEmpty
            if readyNow { waitingForPairing = false }
            lock.unlock()
            if readyNow {
                scheduleRedial(host: host, port: port, generation: generation, idle: true)
                return
            }
            if !already {
                log("dialer: no paired viewer and pairing is closed; not dialing \(host):\(port) until pairing opens (Pair New Viewer…)")
                HostStatus.shared.update { $0.dialTarget = "\(host):\(port)"; $0.dialDetail = Self.waitingForPairingText }
            }
            // Opening the pairing window dials right away (kickDialer); the slow re-check catches a
            // viewer paired some other way (e.g. `glide-host trust` from a shell).
            scheduleRedial(host: host, port: port, generation: generation, idle: true, delay: Self.idleRecheck)
            return
        case .dial:
            break
        }
        lock.lock()
        // One dial at a time per target: kickDialer and the re-check timer can both get here.
        if dialInFlightGen == generation { lock.unlock(); return }
        dialInFlightGen = generation
        waitingForPairing = false
        waitingForSession = false
        let tsStatus = skipTailscaleSubstitute ? nil : tailscaleStatus
        let preferTS = settingsValue.preferTailscale
        lock.unlock()
        HostStatus.shared.update {
            $0.dialTarget = "\(host):\(port)"
            if $0.dialDetail == nil || $0.dialDetail == Self.waitingForPairingText { $0.dialDetail = "connecting" }
        }
        let resolution = Tailscale.resolveDial(target: ViewerTarget(host: host, port: port), status: tsStatus, preferTailscale: preferTS)
        dialCandidate(resolution.candidates, index: 0, canonical: (host, port), generation: generation)
    }

    /// Clears the one-dial-at-a-time mark set in `dial` once this attempt is over.
    private func endDialAttempt(_ generation: Int) {
        lock.lock(); if dialInFlightGen == generation { dialInFlightGen = nil }; lock.unlock()
    }

    /// Dials `candidates[index]` (Tailscale.resolveDial: maybe the PC's Tailscale IPv4, then the
    /// configured address, always last). A substitute that doesn't connect within 4 s, fails, or
    /// whose session ends before any verdict hands over to the configured address without
    /// counting as a failed handshake (only the configured address's key matters); such a failure
    /// also stops substituting until the target changes. A verdict over the substitute (AuthResult,
    /// pairing declined or timed out) is final for this attempt (DialPolicy.tryNextCandidate).
    private func dialCandidate(_ candidates: [ViewerTarget], index: Int, canonical: (host: String, port: UInt16), generation: Int) {
        lock.lock()
        let wanted = generation == dialGeneration && lanAllowed
        lock.unlock()
        guard wanted else { endDialAttempt(generation); return }  // the target changed or LAN mode turned off meanwhile
        guard index < candidates.count else {
            endDialAttempt(generation)
            scheduleRedial(host: canonical.host, port: canonical.port, generation: generation)
            return
        }
        let cand = candidates[index]
        let isSubstitute = index + 1 < candidates.count
        let next = { [weak self] (why: String) in
            log("dialer: \(cand.display) (Tailscale for \(canonical.host):\(canonical.port)) \(why); trying \(candidates[index + 1].display)")
            self?.dialCandidate(candidates, index: index + 1, canonical: canonical, generation: generation)
        }
        guard let nwPort = NWEndpoint.Port(rawValue: cand.port) else {
            dialCandidate(candidates, index: index + 1, canonical: canonical, generation: generation)
            return
        }
        lock.lock()
        let queue = DispatchQueue(label: "glide.session.\(nextId)", qos: .userInteractive)
        let quiet = dialFailures > 2 || lastDialError != nil
        lock.unlock()
        let conn = NWConnection(host: NWEndpoint.Host(cand.host), port: nwPort, using: SecureChannel.tcpParameters())
        if !quiet { log("dialer: connecting to \(cand.display)\(isSubstitute ? " (Tailscale for \(canonical.host):\(canonical.port))" : "")") }
        let redial = { [weak self] in self?.scheduleRedial(host: canonical.host, port: canonical.port, generation: generation) }
        // Touched only on `queue` (state handler and deadline), so the first of them wins; this
        // also makes `failed` run at most once per candidate.
        var settled = false
        let failed = { [weak self] (e: NWError) in
            guard let self else { return }
            if isSubstitute { next("unreachable (\(e))"); return }
            let text = "\(e)"
            self.lock.lock()
            if self.dialInFlightGen == generation { self.dialInFlightGen = nil }
            let repeated = self.lastDialError == text
            self.lastDialError = text
            self.dialConnectFailures += 1
            self.lock.unlock()
            if !repeated { log("dialer: \(canonical.host):\(canonical.port) not reachable (\(text)); retrying with backoff (2–10 s)") }
            HostStatus.shared.update { $0.dialDetail = Self.dialErrorText(e) }
            redial()
        }
        if isSubstitute {
            queue.asyncAfter(deadline: .now() + 4) {
                guard !settled else { return }
                settled = true
                conn.cancel()
                next("didn't answer within 4 s")
            }
        }
        conn.stateUpdateHandler = { [weak self] st in
            guard let self else { return }
            switch st {
            case .ready where !settled:
                settled = true
                self.lock.lock()
                self.lastDialError = nil
                self.dialConnectFailures = 0
                let current = self.dialGeneration, lan = self.lanAllowed
                self.lock.unlock()
                // A dial that was in flight when the target changed or LAN mode turned off is dropped.
                guard LANGate.adoptsDialed(generation: generation, current: current, lanAllowed: lan) else {
                    self.endDialAttempt(generation)
                    log("dialer: dropping a connection to \(cand.display) that is no longer wanted\(lan ? "" : " (LAN mode is off)")")
                    conn.cancel()
                    return
                }
                // Hand the live connection to a Session (it re-installs its own state handler).
                self.adopt(conn, queue: queue, outbound: true, onEnd: { [weak self] s in
                    guard let self else { return }
                    // Only a failure before any verdict falls through; a declined/timed-out pairing
                    // or an AuthResult is final (the fallback is the same PC: a second prompt and
                    // another of its failed-attempt slots). The path below clears dialInFlightGen.
                    if DialPolicy.tryNextCandidate(isSubstitute: isSubstitute, authenticated: !s.failedAuth, answered: s.answered) {
                        self.lock.lock(); self.skipTailscaleSubstitute = true; self.lock.unlock()
                        next("ended before authenticating")
                        return
                    }
                    self.lock.lock()
                    self.dialFailures = s.failedAuth ? self.dialFailures + 1 : 0
                    if self.dialInFlightGen == generation { self.dialInFlightGen = nil }
                    // This redial (with its backoff) is the wake-up; resumeDialerIfWaitingForSession
                    // must not replace it with an idle 2 s one.
                    self.waitingForSession = false
                    self.lock.unlock()
                    redial()
                })
            case .waiting(let e) where !settled:
                settled = true
                conn.cancel()
                failed(e)
            case .failed(let e) where !settled:
                settled = true
                failed(e)
            default: break
            }
        }
        conn.start(queue: queue)
    }

    /// Safety re-check while dialing waits for the active session to end or for pairing to open;
    /// both normally wake the dialer directly (`onEnd`, `kickDialer`).
    static let idleRecheck: TimeInterval = 30

    /// Gentle backoff for unreachable TCP dial errors: the first 3 retries stay at 2 s for fast
    /// reconnects, then 4 s, 6 s, 8 s, capped at 10 s (a PC that comes back is found within 10 s).
    static func connectBackoffDelay(failures: Int) -> TimeInterval {
        guard failures > 3 else { return DialPolicy.interval }
        return min(10, DialPolicy.interval * Double(failures - 2))
    }

    /// Short, plain text for the menu and the setup window.
    static func dialErrorText(_ e: NWError) -> String {
        if case let .posix(code) = e {
            switch code {
            case .ECONNREFUSED: return "it answers, but Glide isn't waiting for this Mac there"
            case .ETIMEDOUT, .EHOSTUNREACH, .ENETUNREACH, .EHOSTDOWN: return "no answer (a firewall or the network may block it)"
            default: break
            }
        }
        if case .dns = e { return "the name doesn't resolve" }
        return "\(e)"
    }

    /// Redial after 2 s, longer after repeated failed handshakes (2 s doubling to 60 s) so an
    /// unpaired/impostor viewer isn't hammered, or with gentle backoff (2 s → 10 s) while the PC
    /// is unreachable. `kickDialer()` (pairing window opened) cuts it short. `delay` overrides it
    /// (idle re-checks).
    private func scheduleRedial(host: String, port: UInt16, generation: Int, idle: Bool = false, delay override: TimeInterval? = nil) {
        lock.lock()
        guard generation == dialGeneration else { lock.unlock(); return }
        let authFails = idle ? 0 : dialFailures
        let connectFails = idle ? 0 : dialConnectFailures
        let delay: TimeInterval
        if let override {
            delay = override
        } else if authFails > 0 {
            delay = DialPolicy.redialDelay(failures: authFails)
        } else if connectFails > 0 {
            delay = Self.connectBackoffDelay(failures: connectFails)
        } else {
            delay = DialPolicy.interval
        }
        redialSeq += 1
        let token = redialSeq
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.lock.lock()
            // Not ours any more: replaced, cancelled with a target change, or taken by kickDialer.
            let mine = self.pendingRedial?.token == token && generation == self.dialGeneration
            if mine { self.pendingRedial = nil }
            self.lock.unlock()
            if mine { self.dial(host: host, port: port) }
        }
        pendingRedial?.work.cancel()
        pendingRedial = (token, work)
        lock.unlock()
        if authFails > 1 { HostStatus.shared.update { $0.dialDetail = "viewer not accepted — retrying in \(Int(delay)) s" } }
        DispatchQueue.global().asyncAfter(deadline: .now() + delay, execute: work)
    }

    /// Resumes a dialer that went to sleep because another session was active. The only redial
    /// pending then is the slow safety re-check (dial() clears `waitingForSession` whenever it
    /// dials), which this replaces with the usual 2 s.
    private func resumeDialerIfWaitingForSession() {
        lock.lock()
        guard sessions.current == nil, waitingForSession, let t = dialTarget, !paused, enabled, lanAllowed else {
            lock.unlock()
            return
        }
        waitingForSession = false
        pendingRedial?.work.cancel(); pendingRedial = nil
        let gen = dialGeneration
        lock.unlock()
        scheduleRedial(host: t.host, port: t.port, generation: gen, idle: true)
    }

    /// The pairing window opened: forget the dial backoff and dial now if we're waiting (backing
    /// off, or holding back until pairing opens). A dial already in flight is left alone; if it
    /// fails, the reset backoff redials it after 2 s.
    func kickDialer() {
        lock.lock()
        dialFailures = 0
        dialConnectFailures = 0
        let w = pendingRedial?.work
        pendingRedial = nil  // the scheduled work item sees it is no longer the pending one
        let target = dialTarget
        let wasWaiting = waitingForPairing
        waitingForPairing = false
        // A dial already connecting (or streaming) is left alone; dial() would back off anyway.
        let active = !paused && enabled && lanAllowed && dialInFlightGen != dialGeneration
        lock.unlock()
        guard active, let target else { return }
        if let w, !w.isCancelled {
            w.cancel()
        } else if !wasWaiting {
            return
        }
        log("dialer: pairing window opened; \(wasWaiting ? "dialing" : "redialing") \(target.host):\(target.port) now")
        DispatchQueue.global().async { self.dial(host: target.host, port: target.port) }
    }

    /// Paired viewers were removed: end their sessions.
    func endSessions(of keys: [Data]) {
        for k in keys { SessionFiles.forgetKept(FilePeer(key: k)) }
        for s in sessions.all where s.viewerKey.map(keys.contains) == true {
            log("server: ending session \(s.id) (viewer unpaired)")
            s.end()
        }
    }

    /// A managed session's bridged connection (ENTERPRISE.md §6.6): adopted like one the host
    /// dialed (never charged to the inbound rate limiter), accepted only for `sessionId`'s grant.
    func adoptRelay(_ conn: NWConnection, queue: DispatchQueue, sessionId: String, grants: GrantStore, audit: AuditReporter?,
                    onAuthenticated: @escaping (Session) -> Void, onEnd: @escaping (Session) -> Void) {
        adopt(conn, queue: queue, outbound: true, configure: { s in
            s.relaySessionId = sessionId
            s.grants = grants
            s.audit = audit
        }, onAuth: onAuthenticated, onEnd: onEnd)
    }

    /// A paired viewer's call through a meeting point (HostAway.swift): adopted like a connection that this
    /// Mac dialed, accepted only from `viewer`. The carrier ends with the connection.
    func adoptAway(_ conn: NWConnection, queue: DispatchQueue, carrier: AwayCarrier, viewer: Data) {
        adopt(conn, queue: queue, outbound: true, configure: { $0.away = (carrier, viewer) })
    }

    /// `outbound`: the dialer opened `conn`; the session then stays out of the inbound rate limiter
    /// (the dialer has its own backoff, see `scheduleRedial`).
    private func adopt(_ conn: NWConnection, queue: DispatchQueue? = nil, outbound: Bool = false, configure: ((Session) -> Void)? = nil,
                       onAuth: ((Session) -> Void)? = nil, onEnd extra: ((Session) -> Void)? = nil) {
        lock.lock()
        let id = nextId; nextId += 1
        lock.unlock()
        let s = Session(id: id, connection: conn, settings: settings, queue: queue)
        s.outbound = outbound
        configure?(s)
        // A session refused before it starts never fires `onEnd`: run the caller's cleanup (a relay
        // bridge's) here instead, so nothing waits for a session that never ran.
        let refuse = { [weak self] in
            conn.cancel()
            extra?(s)
            self?.resumeDialerIfWaitingForSession()
        }
        // LAN mode is enforced at admission (ENTERPRISE.md §7): a LAN connection accepted by the
        // listener just before it stopped is refused here.
        guard LANGate.admits(relaySessionId: s.relaySessionId, lanAllowed: isLANAllowed) else {
            refuse()
            return
        }
        s.lanAllowed = { [weak self] in self?.isLANAllowed ?? false }
        s.udpSocket = { [weak self] ip in self?.leaseUdpSocket(localIP: ip) }
        s.releaseUdpSocket = { [weak self] u in if let self { self.releaseUdpSocket(u) } else { u.close() } }
        if s.relaySessionId == nil { s.handover = HostAway.handover(tailscaleOnly: settings.tailscaleBindOnly) }
        s.foldersOn = { [weak self] in self?.settings.files.folders ?? false }
        s.managedBusy = { [weak self] in self?.sessions.managedBusy ?? false }
        // A paused host still answers the handshake preamble (status 2) so the viewer can say why.
        s.isPaused = { [weak self] in
            guard let self else { return true }
            self.lock.lock(); defer { self.lock.unlock() }
            return self.paused || !self.enabled
        }
        var source = "\(conn.endpoint)"
        if case let .hostPort(host, _) = conn.endpoint { source = "\(host)" }
        // Tailscale-only mode: refuse non-Tailscale inbound LAN connections before handshake.
        if s.relaySessionId == nil && !outbound && settings.tailscaleBindOnly && !Tailscale.isTailscalePeerIP(source) {
            PeerLog.line(source, "server: refused non-Tailscale connection from \(source) (tailscale-only mode)")
            refuse()
            return
        }
        // Rate limits are per address bucket; a rate-limited peer still gets its status-3 answer
        // but may not push anyone else out. Outbound (dialed) and relay sessions are never evicted.
        let inbound = !outbound && s.relaySessionId == nil
        let rateLimited = inbound && PairingController.shared.backoff.blocked(source) != nil
        if let drop = sessions.admit(s, source: HandshakeBackoff.key(source), mayEvict: !rateLimited, protected: !inbound) {
            if drop === s {
                PeerLog.line(source, "server: too many unauthenticated connections; refusing connection \(id)")
                refuse()
                return
            }
            PeerLog.line(source, "server: too many unauthenticated connections; dropping pending session \(drop.id)")
            drop.end()
        }
        s.onPairing = { [weak self] s in self?.sessions.protect(s) }
        // Coalesced per address: an unauthenticated peer can open any number of connections.
        PeerLog.line(source, "server: connection \(id) with \(conn.endpoint) (authenticating)")
        s.onAuthenticated = { [weak self] s in
            guard let self else { return }
            self.lock.lock(); let isPaused = self.paused || !self.enabled; self.lock.unlock()
            if isPaused { log("server: paused; closing session \(s.id)"); s.end(); return }
            if !LANGate.admits(relaySessionId: s.relaySessionId, lanAllowed: self.isLANAllowed) {
                log("server: LAN mode is off; closing LAN session \(s.id)"); s.end(); return
            }
            if s.filesOnly { self.enterFiles(s, until: Date() + Self.filesWait); return }
            // Only now may the new viewer replace the active one, and never across managed and LAN
            // sessions (ENTERPRISE.md §6.7): a managed session is never replaced by a LAN viewer,
            // and never replaces a LAN session.
            let r = self.sessions.authenticated(s, managed: s.relaySessionId != nil)
            if r.refused {
                log("server: session \(s.id) refused: busy with \(s.relaySessionId == nil ? "a managed" : "another") session")
                if s.relaySessionId == nil { s.refuseBusy() } else { s.end() }
                return
            }
            if let old = r.replaced { log("server: session \(s.id) replaces session \(old.id)"); old.end(lost: true) }
            onAuth?(s)
        }
        s.onEnd = { [weak self] ended in
            guard let self else { return }
            self.sessions.ended(ended)
            extra?(ended)
            self.resumeDialerIfWaitingForSession()
        }
        s.start()
    }

    /// How long a connection for files waits for an earlier one of the same viewer to put its transfers away.
    static let filesWait: TimeInterval = 3

    /// `s` is only for files (PROTOCOL.md §15.1): it gets a place beside the screen, once an earlier one of the same
    /// viewer has left. Session queue.
    private func enterFiles(_ s: Session, until: Date) {
        guard let key = s.viewerKey else { return s.end() }
        switch sessions.enterFiles(s, id: s.id, viewer: key) {
        case .entered:
            s.runFiles()
        case let .after(old) where Date() < until:
            old.end(lost: true)
            s.soon(0.05) { [weak self] s in self?.enterFiles(s, until: until) }
        case .after, .refused:
            log("server: session \(s.id) refused: no place for another connection for files")
            s.refuseBusy()
        }
    }

    /// The person here ends the connection for files `id` (menu, notification).
    func endFiles(id: Int) {
        for s in sessions.filesOpen where s.id == id {
            log("server: connection for files \(id) ended by the person at this Mac")
            s.sayGoodbye(FileStatus.cancelled, "it was ended on that computer")
        }
    }

    /// The menu's Cancel File Transfer: whoever has one.
    func cancelFiles() {
        for s in sessions.all { s.cancelFiles() }
    }

    /// Settings window: clipboard, audio and file-transfer options for the next session.
    func updateSharing(_ c: HostConfig) {
        lock.lock(); settingsValue.applySharing(c); let s = settingsValue; lock.unlock()
        log("settings: next session: clipboard \(s.clipboardEnabled ? "on" : "off")\(s.clipboardSyncConcealed ? " (concealed too)" : ""), audio \(s.audioEnabled ? "on" : "off"), files \(s.files.enabled ? "on" : "off") (receiving \(s.files.receive ? "on" : "off") into \(s.files.downloadDir.path)), security keys \(s.securityKeysEnabled ? "offered" : "off"), USB devices \(s.usb?.isEnabled == true ? "on" : "off"), power commands \(s.powerEnabled ? "on" : "off"), privacy screen \(s.privacyScreenEnabled ? "on" : "off") (these four apply now)")
        if !s.files.enabled { SessionFiles.kept.forget() }
        if !s.files.enabled || !s.clipboardEnabled { SessionFiles.keptPastes.forget(); SessionFiles.keptClips.forget() }
        // The switch for this Mac's files counts at once. (A session with the screen asks for each question.)
        if !s.files.folders {
            SessionFiles.keptAlone.forget()
            for f in sessions.filesOpen { f.sayGoodbye(FileStatus.declined, HostFileWindow.off) }
        }
        // Security keys apply to running sessions too: offered or withdrawn with SkCaps (§7.2).
        for session in sessions.all { session.securityKeysSettingChanged(s.securityKeysEnabled) }
        // So does USB redirection: a new UsbCaps (§8.1 step 3).
        for session in sessions.all { session.usbSettingChanged(s.usb) }
        // And the power commands and the privacy screen: a new PowerCaps (§12.1).
        for session in sessions.all { session.powerSettingChanged(commands: s.powerEnabled, hiding: s.privacyScreenEnabled) }
    }

    /// Whether the dialer has a PC to dial (setDialTarget with an address).
    var isDialing: Bool { lock.lock(); defer { lock.unlock() }; return dialTarget != nil }

    /// Ends the active session (menu). In dial mode the host redials after 2 s.
    func disconnect() { current?.end() }

    /// Paused: refuse new connections, stop dialing, and end any current/pending session.
    func setPaused(_ p: Bool) {
        lock.lock()
        paused = p
        let target = dialTarget
        // Resuming cancels any redial scheduled before the pause and dials afresh; pausing cancels
        // any pending redial immediately so we don't wake up unnecessarily.
        let needDial = !p && target != nil
        dialGeneration += 1
        pendingRedial?.work.cancel(); pendingRedial = nil
        waitingForPairing = false
        waitingForSession = false
        if !p { dialConnectFailures = 0 }
        lock.unlock()
        HostStatus.shared.update { $0.paused = p; if p { $0.dialDetail = nil } }
        log("server: \(p ? "paused" : "resumed")")
        if p {
            SessionFiles.forgetKept()
            // A managed session still opening its relay (no Session yet) ends too, and frees the slot.
            if Thread.isMainThread { ManagedHost.shared.pausedByHostUser() } else { DispatchQueue.main.async { ManagedHost.shared.pausedByHostUser() } }
            // A managed session ended by pausing is ended by the person at this Mac: reported to
            // the cloud and audited like menu → End Session (ENTERPRISE.md §9).
            for s in sessions.all {
                if s.relaySessionId != nil {
                    let end = { ManagedHost.shared.endByHostUser(s) }
                    if Thread.isMainThread { end() } else { DispatchQueue.main.async(execute: end) }
                } else {
                    s.end()
                }
            }
        }
        if needDial, let t = target { dial(host: t.host, port: t.port) }
    }

    /// Paused from the menu, or hosting is off: managed session offers are declined as paused.
    var isPaused: Bool { lock.lock(); defer { lock.unlock() }; return paused || !enabled }

    var isEnabled: Bool { lock.lock(); defer { lock.unlock() }; return enabled }

    /// "Allow this computer to be controlled" turned off: stop listening and dialing, end every
    /// session (a managed one as ended by the person at this Mac), forget the dial target. Turned
    /// on: only lifts that; Hosting starts listening and dialing again (`start`, `setDialTarget`).
    func setEnabled(_ on: Bool) {
        lock.lock()
        guard on != enabled else { lock.unlock(); return }
        enabled = on
        if !on {
            wantsListen = false
            dialGeneration += 1
            pendingRedial?.work.cancel(); pendingRedial = nil
            waitingForPairing = false
            waitingForSession = false
            dialTarget = nil
            dialTargetBeforeLANOff = nil
        }
        lock.unlock()
        log("server: hosting \(on ? "on" : "off")")
        guard !on else { return }
        SessionFiles.forgetKept()
        stopListening()
        closeUdpSockets()
        HostStatus.shared.update { $0.dialTarget = nil; $0.dialDetail = nil; $0.listenPort = nil; $0.serverError = nil }
        let endAll = { [self] in
            ManagedHost.shared.pausedByHostUser()
            for s in sessions.all {
                if s.relaySessionId != nil { ManagedHost.shared.endByHostUser(s) } else { s.end() }
            }
        }
        if Thread.isMainThread { endAll() } else { DispatchQueue.main.async(execute: endAll) }
    }

    /// Org policy changed (ENTERPRISE.md §7). Off: stop listening and dialing, end LAN sessions
    /// (managed sessions continue). On: listen and dial again as configured.
    func setLANAllowed(_ on: Bool) {
        lock.lock()
        guard on != lanAllowed else { lock.unlock(); return }
        lanAllowed = on
        let listen = wantsListen
        let restore = dialTargetBeforeLANOff
        dialTargetBeforeLANOff = nil
        let current = dialTarget
        lock.unlock()
        if on {
            log("server: LAN mode on")
            if listen { startListening() }
            refreshTailscale()
            if let r = restore { setDialTarget(r) } else if let t = current { dial(host: t.host, port: t.port) }
        } else {
            log("server: LAN mode turned off by the organization: not listening or dialing; managed sessions only")
            stopListening()
            closeUdpSockets()
            lock.lock()
            dialTargetBeforeLANOff = .some(current.map { "\($0.host):\($0.port)" })
            dialGeneration += 1
            pendingRedial?.work.cancel(); pendingRedial = nil
            waitingForPairing = false
            waitingForSession = false
            dialConnectFailures = 0
            dialTarget = nil
            lock.unlock()
            // Not listening on purpose: an earlier listener error no longer applies.
            HostStatus.shared.update { $0.dialTarget = nil; $0.dialDetail = nil; $0.listenPort = nil; $0.serverError = nil }
            setTailscaleStatus(nil, probed: false)
            if PairingController.shared.window.isOpen() { PairingController.shared.cancelWindow(source: "LAN mode turned off") }
            for s in sessions.all where s.relaySessionId == nil {
                log("server: ending LAN session \(s.id) (LAN mode turned off)")
                s.end()
            }
        }
    }

    var isLANAllowed: Bool { lock.lock(); defer { lock.unlock() }; return lanAllowed }

    /// Listen on the LAN port (if LAN mode allows it now; otherwise once it is turned back on).
    func start() {
        lock.lock(); wantsListen = true; let on = lanAllowed, hosting = enabled; lock.unlock()
        guard hosting else { return }
        if on { startListening() } else { log("server: not listening: LAN mode is turned off by the organization") }
    }

    /// The listener's callbacks, one serial queue for every listener (old and new), so a stale
    /// listener's last callbacks run in order with its replacement's.
    private let listenerQueue = DispatchQueue(label: "glide.listener")

    func stopListening() {
        lock.lock(); let l = listener; listener = nil; listenerBindIP = nil; lock.unlock()
        guard let l else { return }
        // Its `.cancelled` callback is stale by then (no longer the current listener) and
        // changes nothing, so the status is cleared here.
        HostStatus.shared.update { $0.listenPort = nil }
        l.cancel()
    }

    /// Glide quits, which can take some seconds more: the next Glide gets the port now. Sessions end later.
    func stopListeningForGood() {
        lock.withLock { wantsListen = false }
        stopListening()
    }

    /// Listener failures in a row (only touched on `listenerQueue`).
    private var listenFailures = 0

    /// After a listener failure: listen again, if still wanted and nothing listens. In 1 s for the
    /// first ten times (the Glide this one takes over from is still quitting), then in 10 s.
    private func retryListening() {
        listenFailures += 1
        DispatchQueue.global().asyncAfter(deadline: .now() + (listenFailures <= 10 ? 1 : 10)) { [weak self] in
            guard let self else { return }
            self.lock.lock()
            let again = self.wantsListen && self.enabled && self.lanAllowed && self.listener == nil
            self.lock.unlock()
            if again { log("server: trying to listen again"); self.startListening() }
        }
    }

    /// What to show for a listener that failed. Nothing for the first 10 s of "address in use": that is
    /// an older Glide still quitting (an update, the login item taking over), which takes at most
    /// `HostShutdown.backstop`, and one of the next tries works.
    static func listenProblem(_ e: NWError, on place: String, failures: Int) -> String? {
        e == .posix(.EADDRINUSE) && failures < 10 ? nil : "Can't listen on \(place): \(e)"
    }

    private func startListening() {
        let params = SecureChannel.tcpParameters()
        let bindOnly = settings.tailscaleBindOnly
        var bindDesc = "port \(settings.port)"
        var bindIP: String?
        if bindOnly {
            lock.lock(); let ts = tailscaleStatus, probed = tailscaleProbed; lock.unlock()
            guard probed else {
                log("server: tailscale-only mode: waiting for Tailscale before listening")
                return
            }
            guard let ip = Self.bindIP(ts), let port = NWEndpoint.Port(rawValue: settings.port) else {
                log("server: tailscale-only mode is on, but Tailscale is not running; not listening (starts once Tailscale is up)")
                HostStatus.shared.update { $0.serverError = "Tailscale-only mode: Tailscale is not running" }
                return
            }
            params.requiredLocalEndpoint = NWEndpoint.hostPort(host: NWEndpoint.Host(ip), port: port)
            bindIP = ip
            bindDesc = "Tailscale \(ip):\(settings.port) (tailscale-only)"
        }
        let l: NWListener
        do {
            l = bindOnly ? try NWListener(using: params) : try NWListener(using: params, on: NWEndpoint.Port(rawValue: settings.port)!)
        } catch {
            log("server: can't create the listener: \(error)")
            HostStatus.shared.update { $0.serverError = "Can't listen on \(bindDesc): \(error)" }
            return
        }
        // Two callers may race here (Tailscale came up, LAN mode turned on): one listener wins.
        lock.lock()
        guard listener == nil else { lock.unlock(); l.cancel(); return }
        listener = l
        listenerBindIP = bindIP
        lock.unlock()
        // A listener that was stopped or replaced may still report `.ready`, `.failed` or
        // `.cancelled`: only the current one changes the status (or exits).
        let isCurrent = { [weak self, weak l] () -> Bool in
            guard let self, let l else { return false }
            self.lock.lock(); defer { self.lock.unlock() }
            return self.listener === l
        }
        /// Forgets the listener if it is still the current one; true then.
        let forget = { [weak self, weak l] () -> Bool in
            guard let self, let l else { return false }
            self.lock.lock(); defer { self.lock.unlock() }
            guard self.listener === l else { return false }
            self.listener = nil; self.listenerBindIP = nil
            return true
        }
        l.newConnectionHandler = { [weak self] conn in
            self?.adopt(conn)
        }
        l.stateUpdateHandler = { st in
            switch st {
            case .ready:
                guard isCurrent() else { return }
                self.listenFailures = 0
                log("server: listening on \(bindDesc)")
                HostStatus.shared.update { $0.listenPort = self.settings.port; $0.serverError = nil }
            case .failed(let e):
                guard forget() else { log("server: an old listener (\(bindDesc)) failed after it was replaced: \(e)"); return }
                log("server: listener failed: \(e)")
                let problem = Self.listenProblem(e, on: bindDesc, failures: bindOnly ? .max : self.listenFailures)
                HostStatus.shared.update { $0.serverError = problem; $0.listenPort = nil }
                // Port in use: another host (or app) has it, often an older Glide still quitting
                // during an update. Glide.app also runs the computer list and viewer sessions, so
                // it doesn't exit: it keeps trying while hosting is on. A tailscale-only
                // listener is rebuilt by the next Tailscale probe instead.
                if !bindOnly { self.retryListening() }
            case .cancelled:
                if forget() { HostStatus.shared.update { $0.listenPort = nil } }
            default: break
            }
        }
        l.start(queue: listenerQueue)
    }
}

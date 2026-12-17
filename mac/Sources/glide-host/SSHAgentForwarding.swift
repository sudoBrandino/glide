import Foundation
import GlideCore

/// The agent socket of this Mac (GlideCore AgentSocket): bound while one session has the SSH
/// agent kind enabled, removed when it isn't (or Glide quits). A connection accepted while no
/// session wants it is closed at once, so `ssh` moves on to its other identities.
final class SSHAgentForwarding: @unchecked Sendable {
    static let shared = SSHAgentForwarding()

    /// `~/Library/Application Support/Glide/agent/agent.sock` (moves with $GLIDE_HOST_CONFIG_DIR).
    static let path = AgentSocket.defaultPath(configDir: HostConfig.dir)

    /// The lines to point `ssh` at it (Settings → Sharing, `glide-host --ssh-agent-setup`).
    static var setupText: String { SSHAgentSetup.text(path: path, home: FileManager.default.homeDirectoryForCurrentUser.path) }

    private let lock = NSLock()
    private var socket: AgentSocket?
    private weak var owner: SessionSecurityKeys?
    /// Glide is quitting: never bind again.
    private var closed = false

    /// At launch, before any session: remove a socket a Glide that crashed (or was killed) left
    /// behind, if nothing serves it. The setup lines' `Match exec` already skips a dead socket;
    /// this keeps `SSH_AUTH_SOCK` users from a dead one too.
    func removeStale() {
        lock.lock(); defer { lock.unlock() }
        guard socket == nil, !closed else { return }
        if AgentSocket.removeStale(path: Self.path) { log("ssh-agent: removed a stale agent socket at \(Self.path)") }
    }

    /// `s` has the SSH agent enabled: route new connections to it, binding the socket if needed.
    /// The host serves one viewer at a time (a new connection replaces the session before it), so
    /// the latest session to enable it takes the socket over; `deactivate` from the one it
    /// replaced then leaves it alone.
    func activate(_ s: SessionSecurityKeys) {
        lock.lock(); defer { lock.unlock() }
        guard !closed else { return }
        owner = s
        guard socket == nil else { return }
        let sock = AgentSocket(path: Self.path) { [weak self] fd, pid in self?.accepted(fd, pid) }
        do {
            try sock.start()
            socket = sock
            log("ssh-agent: listening on \(Self.path)")
        } catch {
            log("ssh-agent: couldn't listen on \(Self.path): \(error)")
            HostStatus.shared.note("SSH agent forwarding: couldn't create the agent socket (\(error))", warning: true)
        }
    }

    /// `s` no longer has it enabled (or ended): remove the socket, unless another session took
    /// it over meanwhile.
    func deactivate(_ s: SessionSecurityKeys) {
        lock.lock()
        guard owner === s || owner == nil else { lock.unlock(); return }
        owner = nil
        let sock = socket
        socket = nil
        lock.unlock()
        remove(sock)
    }

    /// Glide quits (HostShutdown): remove the socket for good.
    func shutdown() {
        lock.lock()
        closed = true
        owner = nil
        let sock = socket
        socket = nil
        lock.unlock()
        remove(sock)
    }

    /// Outside the lock: `stop` waits for the accept thread, which may be waiting for the lock.
    private func remove(_ sock: AgentSocket?) {
        guard let sock else { return }
        sock.stop()
        log("ssh-agent: stopped listening (\(Self.path) removed)")
    }

    /// On the accept thread.
    private func accepted(_ fd: Int32, _ pid: pid_t?) {
        lock.lock(); let o = owner; lock.unlock()
        guard let o else {
            Darwin.shutdown(fd, SHUT_RDWR)
            Darwin.close(fd)
            return
        }
        o.adopt(fd: fd, label: AgentSocket.label(pid: pid))
    }
}

/// One session's security-key channels (PROTOCOL.md §7): GlideCore's HostSecurityKeyChannels
/// driven by the session and by the agent socket's connections. Everything runs on the session's
/// queue.
final class SessionSecurityKeys {
    private let sessionId: Int
    private let queue: DispatchQueue
    private let sm: HostSecurityKeyChannels
    private let write: (SecurityKeyMessage) -> Void
    private var conns: [UInt32: AgentConnection] = [:]
    private var stopped = false
    /// Binds and removes the agent socket as the viewer turns ssh-agent on and off; nil in tests.
    private let forwarding: SSHAgentForwarding?
    /// Per-request timeout (also bounds a half-closed connection's wait); overridable in tests.
    private let requestTimeout: TimeInterval

    /// `write`: hands a message to the session (which applies a managed session's filter).
    init(sessionId: Int, queue: DispatchQueue, forwarding: SSHAgentForwarding? = .shared,
         requestTimeout: TimeInterval = AgentRequestTracker.timeout,
         write: @escaping (SecurityKeyMessage) -> Void) {
        self.sessionId = sessionId
        self.queue = queue
        self.sm = HostSecurityKeyChannels(negotiated: true)
        self.forwarding = forwarding
        self.requestTimeout = requestTimeout
        self.write = write
    }

    /// What this host offers now (host.json switch ∩ the session's permissions ∩ implemented).
    func setOffer(_ kinds: UInt32) {
        guard !stopped else { return }
        let before = sm.offer
        sm.setOffer(kinds)
        if sm.offer != before { log("session \(sessionId): security keys: offering \(Self.names(sm.offer))") }
        process()
    }

    func receive(_ m: SecurityKeyMessage) {
        guard !stopped else { return }
        sm.receive(m)
        process()
    }

    /// The session ended: every channel closes with it (§7.4 "Session end").
    func stop() {
        guard !stopped else { return }
        stopped = true
        for (_, c) in conns {
            logRequests(c, c.requests.close("session ended", now: Self.now()), flush: true)
            c.close()
        }
        conns.removeAll()
        for l in sessionLimiter.flush() { log("session \(sessionId): ssh-agent: \(l)") }
        forwarding?.deactivate(self)
    }

    /// A connection to the agent socket (any thread): a new ssh-agent channel, or closed at once
    /// when forwarding is off or the channel limit is reached.
    func adopt(fd: Int32, label: String) {
        queue.async { [self] in
            guard !stopped else { Self.refuse(fd); return }
            switch sm.open(kind: SecurityKeyMessage.kindSSHAgent, label: label) {
            case let .opened(ch):
                log("session \(sessionId): ssh-agent: channel \(ch) opened for \(label)")
                let c = AgentConnection(fd: fd, channel: ch, queue: queue, requestTimeout: requestTimeout)
                c.onReadable = { [weak self, weak c] in if let self, let c { self.readClient(c) } }
                c.onWritable = { [weak self, weak c] in if let self, let c { self.writeClient(c) } }
                conns[ch] = c
                c.startReading()
            case .notEnabled:
                log("session \(sessionId): ssh-agent: refused \(label): forwarding is off for this session")
                Self.refuse(fd)
            case .tooMany:
                log("session \(sessionId): ssh-agent: refused \(label): \(SecurityKeyMessage.maxChannels) channels already open")
                Self.refuse(fd)
            }
            process()
        }
    }

    private static func refuse(_ fd: Int32) {
        Darwin.shutdown(fd, SHUT_RDWR)
        Darwin.close(fd)
    }

    /// The client wrote (or hung up).
    private func readClient(_ c: AgentConnection) {
        let room = sm.sendRoom(c.channel)
        guard room > 0 else { c.stopReading(); return }  // resumed once the viewer acks (process)
        switch c.read(max: min(room, SecurityKeyMessage.dataMax)) {
        case let .data(d):
            sm.send(c.channel, d)
            trackRequests(c, d)
        case .wouldBlock:
            return
        case .eof:
            // A half-close (`shutdown(SHUT_WR)`, as `socat` or `nc -N` do) gives EOF here just like
            // a full close or process exit. If the peer hung up completely, close the channel at
            // once so the viewer cancels any open confirmation dialog and frees the channel slot;
            // otherwise stop reading and wait until the replies it owes are written (or time out).
            c.stopReading()
            c.clientDone = true
            if c.peerHungUp() {
                sm.close(c.channel, reason: SecurityKeyMessage.closeClosed, detail: "")
                drop(c, why: "closed by the client", requests: "by the client")
            } else if !finishIfDone(c) {
                c.halfCloseDeadline = Self.now() + requestTimeout
                armTimeout(c)
                let waiting = c.requests.unexpiredWaiting
                if waiting > 0 {
                    log("session \(sessionId): ssh-agent: channel \(c.channel): the client stopped writing; closing once the \(waiting == 1 ? "reply" : "\(waiting) replies") it waits for \(waiting == 1 ? "is" : "are") written")
                } else {
                    log("session \(sessionId): ssh-agent: channel \(c.channel): the client stopped writing; closing once the queued reply bytes are written")
                }
            }
        case let .error(e):
            sm.close(c.channel, reason: SecurityKeyMessage.closeIO, detail: "client read error")
            drop(c, why: "read error: \(String(cString: strerror(e)))", requests: "client read error")
        }
        process()
    }

    /// The client can take more.
    private func writeClient(_ c: AgentConnection) {
        pumpToClient(c)
        process()
    }

    /// Hand the client what the viewer sent, as far as it takes it (the acks follow in `process`).
    private func pumpToClient(_ c: AgentConnection) {
        while true {
            let d = sm.peek(c.channel, max: 64 * 1024)
            if d.isEmpty { c.stopWriting(); finishIfDone(c); break }
            switch c.write(d) {
            case let .wrote(n):
                sm.consume(c.channel, n)
                logRequests(c, c.requests.viewerBytes(d.prefix(n), now: Self.now()))
                continue
            case .wouldBlock:
                c.startWriting()
            case let .error(e) where c.clientDone && (e == EPIPE || e == ECONNRESET):
                // It stopped writing and then hung up altogether: closed by the client, not an error.
                sm.finish(c.channel)
                drop(c, why: "closed by the client", requests: "by the client")
            case let .error(e):
                sm.close(c.channel, reason: SecurityKeyMessage.closeIO, detail: "client write error")
                drop(c, why: "write error: \(String(cString: strerror(e)))", requests: "client write error")
            }
            break
        }
    }

    /// After the client's EOF: once every unexpired reply it waits for is written (nothing from
    /// the viewer left to hand it), send what is queued, then `SkClose` reason 0, and close. When
    /// the tracker gave up counting (over `maxPending` requests in flight) or every request already
    /// timed out, it closes once nothing from the viewer is queued. True if the connection is gone.
    @discardableResult
    private func finishIfDone(_ c: AgentConnection) -> Bool {
        guard c.clientDone, conns[c.channel] === c, c.requests.unexpiredWaiting == 0, sm.pending(c.channel) == 0 else { return false }
        sm.finish(c.channel)
        drop(c, why: "closed by the client", requests: "by the client")
        return true
    }

    private func drop(_ c: AgentConnection, why: String, requests: String) {
        guard conns.removeValue(forKey: c.channel) != nil else { return }
        logRequests(c, c.requests.close(requests, now: Self.now()), flush: true)
        c.close()
        log("session \(sessionId): ssh-agent: channel \(c.channel) \(why)")
    }

    /// The monotonic clock the request lines measure with.
    private static func now() -> TimeInterval { ProcessInfo.processInfo.systemUptime }

    /// The client's bytes on their way to the viewer: note the requests they complete, each with a
    /// timeout check (SECURITY_KEYS.md §3.3, a line per request).
    private func trackRequests(_ c: AgentConnection, _ d: Data) {
        let (started, gaveUp) = c.requests.clientBytes(d, now: Self.now())
        if gaveUp {
            log("session \(sessionId): ssh-agent: channel \(c.channel): over \(AgentRequestTracker.maxPending) requests waiting for a reply; not logging this channel's requests any more")
        }
        if !started.isEmpty { armTimeout(c) }
    }

    private func nextDeadline(for c: AgentConnection) -> TimeInterval? {
        switch (c.requests.nextDeadline, c.halfCloseDeadline) {
        case let (a?, b?): return min(a, b)
        case let (a?, nil): return a
        case let (nil, b?): return b
        case (nil, nil): return nil
        }
    }

    /// One timer per connection, for its earliest request or half-close deadline; when it fires it
    /// logs what timed out, closes a half-closed connection whose wait expired, and otherwise
    /// re-arms for the next one. Uptime and dispatch time both stop while the Mac sleeps, so a
    /// request's timeout counts only time awake.
    private func armTimeout(_ c: AgentConnection) {
        guard !c.timerArmed, let due = nextDeadline(for: c) else { return }
        c.timerArmed = true
        queue.asyncAfter(deadline: .now() + max(0, due - Self.now())) { [weak self, weak c] in
            guard let c else { return }
            c.timerArmed = false
            guard let self, !self.stopped, self.conns[c.channel] === c else { return }
            let now = Self.now()
            let expired = c.requests.expire(now: now)
            self.logRequests(c, expired)
            if c.clientDone {
                let halfCloseExpired = c.halfCloseDeadline.map { now >= $0 } ?? false
                // Agent replies are strictly FIFO, so if the earliest request timed out any later
                // pipelined request is stuck behind it too; close the half-closed channel now.
                if !expired.isEmpty || halfCloseExpired {
                    self.sm.close(c.channel, reason: SecurityKeyMessage.closeClosed, detail: "")
                    self.drop(c, why: "closed after timeout (client already stopped writing)", requests: "timed out")
                    self.process()
                    return
                }
                if self.finishIfDone(c) {
                    self.process()
                    return
                }
            }
            self.armTimeout(c)
        }
    }

    /// One line per finished request: what it was, what came of it and how long it took. Never
    /// key material, data to be signed, signatures or the session-bind payload (AgentRequestTracker
    /// keeps none of them).
    /// At most `LineLimiter.perSecond` a second per channel (then one line for the rest), and as
    /// many for the whole session, so many channels can't multiply it (a channel's note counts as
    /// the lines it stands for); `flush` when the channel ends, so nothing left out goes unmentioned.
    private func logRequests(_ c: AgentConnection, _ done: [AgentRequestTracker.Completion], flush: Bool = false) {
        let now = Self.now()
        var lines = c.limiter.admitCounted(done.map { (AgentRequestTracker.line($0), 1) }, now: now)
        if flush { lines += c.limiter.flushCounted() }
        let tagged = lines.map { (line: "channel \(c.channel): \($0.line)", count: $0.count) }
        for l in sessionLimiter.admitCounted(tagged, now: now) { log("session \(sessionId): ssh-agent: \(l.line)") }
    }

    /// Every channel's request lines together (logRequests).
    private var sessionLimiter = LineLimiter()

    /// Act on the state machine's events, then write what it queued (control before data).
    private func process() {
        while let e = sm.pollEvent() {
            switch e {
            case let .enabledChanged(kinds):
                let agent = kinds & SecurityKeyMessage.kindBit(SecurityKeyMessage.kindSSHAgent) != 0
                log("session \(sessionId): security keys: \(agent ? "the viewer turned SSH agent forwarding on" : "SSH agent forwarding off")")
                if agent { forwarding?.activate(self) } else { forwarding?.deactivate(self) }
            case let .readable(ch):
                if let c = conns[ch] { pumpToClient(c) }
            case let .closed(ch, reason, detail, byViewer, leftover):
                guard let c = conns.removeValue(forKey: ch) else { continue }
                // The viewer's last bytes (its agent's reply, then SkClose) still go to the client
                // if its socket takes them now; best effort, never waiting.
                if !leftover.isEmpty, case let .wrote(n) = c.write(leftover), n < leftover.count {
                    log("session \(sessionId): ssh-agent: channel \(ch): \(leftover.count - n) bytes the client didn't take before the close")
                }
                // The reply reached the Mac either way: requests answered in it end with their reply.
                logRequests(c, c.requests.viewerBytes(leftover, now: Self.now()))
                logRequests(c, c.requests.close("by the \(byViewer ? "viewer" : "host"): \(Self.reason(reason))", now: Self.now()), flush: true)
                c.close()
                let d = detail.isEmpty ? "" : " (\(detail))"
                log("session \(sessionId): ssh-agent: channel \(ch) closed by the \(byViewer ? "viewer" : "host"): \(Self.reason(reason))\(d)")
            }
        }
        // An ack may have opened a window: read the clients that were waiting for one.
        for (ch, c) in conns where !c.reading && !c.clientDone && sm.sendRoom(ch) > 0 { c.startReading() }
        var progress = true
        while progress {
            progress = false
            while let m = sm.pollControl() { write(m); progress = true }
            if let m = sm.pollData() { write(m); progress = true }
        }
    }

    static func names(_ kinds: UInt32) -> String {
        var n: [String] = []
        if kinds & SecurityKeyMessage.kindBit(SecurityKeyMessage.kindSSHAgent) != 0 { n.append("SSH agent") }
        if kinds & SecurityKeyMessage.kindBit(SecurityKeyMessage.kindWebAuthnProxy) != 0 { n.append("WebAuthn") }
        if kinds & SecurityKeyMessage.kindBit(SecurityKeyMessage.kindCTAP) != 0 { n.append("CTAP") }
        return n.isEmpty ? "nothing" : n.joined(separator: ", ")
    }

    /// PROTOCOL.md §7.6, for logs.
    static func reason(_ r: UInt8) -> String {
        switch r {
        case SecurityKeyMessage.closeClosed: return "closed"
        case SecurityKeyMessage.closeNotEnabled: return "not enabled"
        case SecurityKeyMessage.closePolicy: return "not allowed"
        case SecurityKeyMessage.closeUnavailable: return "no agent on the PC"
        case SecurityKeyMessage.closeDenied: return "declined on the PC"
        case SecurityKeyMessage.closeTooMany: return "too many channels"
        case SecurityKeyMessage.closeProtocol: return "protocol error"
        case SecurityKeyMessage.closeIO: return "I/O error"
        case SecurityKeyMessage.closeRateLimited: return "rate limited"
        default: return "reason \(r)"
        }
    }
}

/// One client of the agent socket: a non-blocking fd with dispatch sources created while there is
/// something to wait for (reading while the window has room, writing while the client is slow).
/// The fd closes once both sources are cancelled. Session queue only.
final class AgentConnection {
    enum ReadResult { case data(Data), wouldBlock, eof, error(Int32) }
    enum WriteResult { case wrote(Int), wouldBlock, error(Int32) }

    let fd: Int32
    let channel: UInt32
    /// Its requests and their outcomes, for the log, and the cap on how many lines they make.
    let requests: AgentRequestTracker
    var limiter = LineLimiter()
    /// The session's timeout timer for `requests` / `halfCloseDeadline` is pending (one at a time).
    var timerArmed = false
    /// The client's read side gave EOF (it closed, or shut down its write side): never read again;
    /// the connection closes once its replies are written or its deadline fires.
    var clientDone = false
    /// Upper bound for a half-closed connection even when no tracked request is left (e.g. queued
    /// viewer bytes after the tracker gave up).
    var halfCloseDeadline: TimeInterval?
    private let queue: DispatchQueue
    private var reader: DispatchSourceRead?
    private var writer: DispatchSourceWrite?
    /// Sources not cancelled yet (their cancel handlers haven't run).
    private var liveSources = 0
    private var closing = false
    private var fdClosed = false
    var onReadable: () -> Void = {}
    var onWritable: () -> Void = {}

    init(fd: Int32, channel: UInt32, queue: DispatchQueue, requestTimeout: TimeInterval = AgentRequestTracker.timeout) {
        self.fd = fd
        self.channel = channel
        self.queue = queue
        self.requests = AgentRequestTracker(timeout: requestTimeout)
    }

    /// True when the peer has closed its read side too (a full `close()` / process exit), not just
    /// `shutdown(SHUT_WR)`. On Darwin, `poll` with `POLLOUT` alone — never `POLLIN` (which reports
    /// `POLLHUP` even on a half-close) and never `events = 0` (which reports nothing) — returns
    /// `POLLHUP` when the peer is gone and `POLLOUT` (or 0 if the send buffer is full) when it can
    /// still read.
    func peerHungUp() -> Bool {
        var pfd = pollfd(fd: fd, events: Int16(POLLOUT), revents: 0)
        while true {
            let r = Darwin.poll(&pfd, 1, 0)
            if r < 0, errno == EINTR { continue }
            guard r > 0 else { return false }
            return (pfd.revents & Int16(POLLHUP | POLLERR | POLLNVAL)) != 0
        }
    }

    var reading: Bool { reader != nil }

    func startReading() {
        guard !closing, reader == nil else { return }
        let s = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        s.setEventHandler { [weak self] in self?.onReadable() }
        s.setCancelHandler { [self] in sourceCancelled() }
        liveSources += 1
        reader = s
        s.resume()
    }

    func stopReading() {
        reader?.cancel()
        reader = nil
    }

    func startWriting() {
        guard !closing, writer == nil else { return }
        let s = DispatchSource.makeWriteSource(fileDescriptor: fd, queue: queue)
        s.setEventHandler { [weak self] in self?.onWritable() }
        s.setCancelHandler { [self] in sourceCancelled() }
        liveSources += 1
        writer = s
        s.resume()
    }

    func stopWriting() {
        writer?.cancel()
        writer = nil
    }

    func read(max: Int) -> ReadResult {
        var buf = [UInt8](repeating: 0, count: max)
        while true {
            let n = buf.withUnsafeMutableBytes { Darwin.read(fd, $0.baseAddress, $0.count) }
            if n > 0 { return .data(Data(buf[0..<n])) }
            if n == 0 { return .eof }
            switch errno {
            case EINTR: continue
            case EAGAIN: return .wouldBlock
            case let e: return .error(e)
            }
        }
    }

    func write(_ d: Data) -> WriteResult {
        while true {
            let n = d.withUnsafeBytes { Darwin.write(fd, $0.baseAddress, $0.count) }
            if n > 0 { return .wrote(n) }
            if n == 0 { return .wouldBlock }
            switch errno {
            case EINTR: continue
            case EAGAIN: return .wouldBlock
            case let e: return .error(e)
            }
        }
    }

    /// Ends the connection now (the client sees EOF at once); the fd closes once no source uses it.
    func close() {
        guard !closing else { return }
        closing = true
        Darwin.shutdown(fd, SHUT_RDWR)
        stopReading()
        stopWriting()
        closeIfIdle()
    }

    private func sourceCancelled() {
        liveSources -= 1
        closeIfIdle()
    }

    private func closeIfIdle() {
        guard closing, liveSources == 0, !fdClosed else { return }
        fdClosed = true
        Darwin.close(fd)
    }
}

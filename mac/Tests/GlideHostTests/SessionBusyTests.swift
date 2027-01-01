import CryptoKit
import Foundation
import GlideCore
import Network
import Testing
@testable import glide_host

// MARK: Session: busy / refused input (ENTERPRISE.md §6.7)

/// Drives a real `Session` over loopback TCP against a real Noise XX viewer (GlideCore's
/// SecureChannel client side). Nothing here captures, injects or touches host.json: the trust
/// store is loaded in memory, the listener binds 127.0.0.1 only, and every refusal path under
/// test ends before streaming. Input sent after a refusal is a key-up of F24 and ReleaseAll, so
/// even a regression that acted on it would be harmless. Observables: the viewer receives exactly
/// one record (AuthResult; no ServerHello, no Pong for the Ping pipelined after the input), and
/// the refused session is never shown as the connected viewer (checked on the session queue right
/// after its ClientHello, so it doesn't depend on the close racing the pipelined reads).
@Suite(.serialized) struct SessionBusyTests {
    final class Locked<T>: @unchecked Sendable {
        private let lock = NSLock()
        private var value: T
        init(_ v: T) { value = v }
        func with<R>(_ f: (inout T) -> R) -> R { lock.withLock { f(&value) } }
        var get: T { lock.withLock { value } }
    }

    /// One host listener; each accepted connection becomes a `Session` set up by `configure`.
    final class Host: @unchecked Sendable {
        let key = Curve25519.KeyAgreement.PrivateKey()
        let listener: NWListener
        let sessions = Locked<[Session]>([])
        let ended = DispatchSemaphore(value: 0)
        private let q = DispatchQueue(label: "test.session-busy.listener")

        /// Every session runs on this queue (Session's `queue:`), so a test can run a block on it
        /// right after the session's current message.
        let sessionQueue = DispatchQueue(label: "test.session-busy.session")

        init(settings change: (inout HostSettings) -> Void = { _ in }, preconnected: Bool = false, configure: @escaping (Session) -> Void) throws {
            let p = SecureChannel.tcpParameters()
            p.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
            listener = try NWListener(using: p)
            let ready = DispatchSemaphore(value: 0)
            listener.stateUpdateHandler = { if case .ready = $0 { ready.signal() } }
            var changed = HostSettings(identity: key)
            change(&changed)
            let settings = changed
            let nextId = Locked(9000)
            listener.newConnectionHandler = { [sessions, ended, sessionQueue] conn in
                let s = Session(id: nextId.with { $0 += 1; return $0 }, connection: conn, settings: settings, queue: sessionQueue)
                configure(s)
                let configured = s.onEnd
                s.onEnd = { s in configured?(s); ended.signal() }
                sessions.with { $0.append(s) }  // kept alive until the test ends
                if preconnected {
                    conn.stateUpdateHandler = { state in if case .ready = state { s.start() } }
                    conn.start(queue: sessionQueue)
                } else { s.start() }
            }
            listener.start(queue: q)
            guard ready.wait(timeout: .now() + 10) == .success, listener.port != nil else { throw CancellationError() }
        }

        deinit { listener.cancel() }
    }

    struct ViewerRun {
        var handshake: Result<Void, Error>?
        var received: [HostMessage] = []
        var undecodable = 0
        var closed = false
        /// The connection failed (reset) rather than closing cleanly; see `onlyAuthResult`.
        var reset = false
    }

    /// Connects as `identity`, pinned to the host key (no pairing request); right after the
    /// handshake sends `messages` back to back (one flight), then reads until the host closes.
    static func runViewer(_ host: Host, identity: Curve25519.KeyAgreement.PrivateKey, proofs: SessionProofs = .off, send messages: [ClientMessage]) -> ViewerRun {
        let run = Locked(ViewerRun())
        let done = DispatchSemaphore(value: 0)
        let vq = DispatchQueue(label: "test.session-busy.viewer")
        let conn = NWConnection(host: "127.0.0.1", port: host.listener.port!, using: SecureChannel.tcpParameters())
        let ch = SecureChannel(connection: conn, queue: vq)
        ch.onMessage = { d in
            run.with { r in
                if let m = try? HostMessage.decode(d) { r.received.append(m) } else { r.undecodable += 1 }
            }
        }
        ch.onClose = { _ in run.with { $0.closed = true }; done.signal() }
        conn.stateUpdateHandler = { st in
            switch st {
            case .ready:
                ch.performHandshake(identity: identity, proofs: proofs, name: "busy-test-viewer", pinned: host.key.publicKey.rawRepresentation) { r in
                    switch r {
                    case .success:
                        run.with { $0.handshake = .success(()) }
                        ch.startReceiving()
                        for m in messages { ch.send(m.encoded) }
                    case .failure(let e):
                        run.with { $0.handshake = .failure(e) }
                        done.signal()
                    }
                }
            // The host closing with our pipelined messages unread can reset the connection: it
            // may then fail before the channel's onClose runs. That is still the host closing
            // (our own cancel comes only after the wait below).
            case .failed: run.with { $0.closed = true; $0.reset = true }; done.signal()
            case .cancelled: done.signal()
            default: break
            }
        }
        conn.start(queue: vq)
        let finished = done.wait(timeout: .now() + 20) == .success
        conn.cancel()
        var r = run.get
        if !finished { r.closed = false }
        return r
    }

    static let hello = ClientMessage.hello(version: GlideHandshake.version, caps: [.hevc420, .h264], viewW: 1920, viewH: 1080,
                                           mode: .fast, maxFps: 60, name: "busy-test-viewer")
    /// Harmless if ever injected; the Ping is what would show the session acted on them.
    static let afterRefusal: [ClientMessage] = [.key(usage: 0x73, down: false), .releaseAll, .ping(clientTimeUs: 42)]

    static func pair(_ viewer: Curve25519.KeyAgreement.PrivateKey) {
        TrustStore.shared.load(HostConfig(pairedViewers: [PairedViewer(name: "busy-test-viewer", key: viewer.publicKey.rawRepresentation,
                                                                        paired: Date(timeIntervalSince1970: 1_700_000_000))]))
    }

    /// Exactly AuthResult(code) and nothing else (no TCP reset swallowing the reply).
    static func onlyAuthResult(_ r: ViewerRun, _ code: AuthCode) -> Bool {
        guard !r.reset, r.received.count == 1, r.undecodable == 0, case let .authResult(c) = r.received[0] else { return false }
        return c == code
    }

    init() {
        // Belt and braces: nothing below writes host.json, but never the real one if it did.
        setenv("GLIDE_HOST_CONFIG_DIR", FileManager.default.temporaryDirectory.appendingPathComponent("glide-host-tests-\(getpid())").path, 1)
        PairingController.shared.backoff.reset()
    }

    /// A paired LAN viewer while a managed session holds the slot: AuthResult 5 right after the
    /// handshake, then closed; its pipelined ClientHello, input and Ping are never acted on, and
    /// the refusal isn't charged to the rate limiter.
    @Test func pairedLANViewerIsAnsweredBusyAndIgnored() throws {
        let host = try Host { s in s.managedBusy = { true } }
        let viewer = Curve25519.KeyAgreement.PrivateKey()
        Self.pair(viewer)
        let r = Self.runViewer(host, identity: viewer, send: [Self.hello] + Self.afterRefusal)
        #expect(r.handshake.map { (try? $0.get()) != nil } == true, "handshake completes (the refusal is an AuthResult, not a preamble status)")
        #expect(Self.onlyAuthResult(r, .busy), "only AuthResult 5; got \(r.received)")
        #expect(r.closed, "the host closes after the refusal")
        #expect(host.ended.wait(timeout: .now() + 10) == .success, "the session ends")
        let s = try #require(host.sessions.get.first)
        #expect(s.failedAuth, "never authenticated (no ServerHello, no streaming)")
        #expect(PairingController.shared.backoff.blocked("127.0.0.1") == nil, "busy is not charged")
    }

    /// The server refuses from `onAuthenticated` (a managed session took the slot between the
    /// handshake and the ClientHello; main.swift calls `refuseBusy()` there): AuthResult 5 after
    /// `authed = true`, still nothing after it is acted on.
    @Test func refusalFromOnAuthenticatedDropsLaterMessages() throws {
        let authenticated = Locked(0)
        let shownAsViewer = Locked<Bool?>(nil)
        let queue = Locked<DispatchQueue?>(nil)
        let host = try Host { s in
            s.onAuthenticated = { s in
                authenticated.with { $0 += 1 }
                s.refuseBusy()
                // After the ClientHello has been handled: the refused session never reached the
                // streaming setup (HostStatus.sessionAuthed, power assertion, display mode).
                queue.get?.async { shownAsViewer.with { $0 = HostStatus.shared.snapshot.viewer?.sessionId == s.id } }
            }
        }
        queue.with { $0 = host.sessionQueue }
        let viewer = Curve25519.KeyAgreement.PrivateKey()
        Self.pair(viewer)
        let r = Self.runViewer(host, identity: viewer, send: [Self.hello] + Self.afterRefusal + [Self.hello, .ping(clientTimeUs: 43)])
        #expect(Self.onlyAuthResult(r, .busy), "only AuthResult 5, no ServerHello, no Pong; got \(r.received)")
        #expect(r.closed)
        #expect(host.ended.wait(timeout: .now() + 10) == .success)
        #expect(authenticated.get == 1, "onAuthenticated ran once; the second ClientHello was ignored")
        #expect(shownAsViewer.get == false, "never shown as the connected viewer")
    }

    /// Control: the harness tells refusals apart. An unknown key gets AuthResult 1, not 5.
    @Test func unknownViewerGetsUnknownNotBusy() throws {
        let host = try Host { s in s.managedBusy = { true } }
        Self.pair(Curve25519.KeyAgreement.PrivateKey())  // someone else
        let r = Self.runViewer(host, identity: Curve25519.KeyAgreement.PrivateKey(), send: [Self.hello] + Self.afterRefusal)
        #expect(Self.onlyAuthResult(r, .unknownViewer), "AuthResult 1; got \(r.received)")
        #expect(host.ended.wait(timeout: .now() + 10) == .success)
        PairingController.shared.backoff.reset()  // that one was charged
    }

    // MARK: sendFinal deadline (a peer that never reads)

    /// A host and a viewer channel over loopback TCP, both through the Noise XX handshake. The
    /// viewer never reads unless the test starts it. Kept alive by the caller.
    final class ChannelPair: @unchecked Sendable {
        let listener: NWListener
        let host: SecureChannel
        let viewer: SecureChannel
        let viewerConn: NWConnection

        init() throws {
            let p = SecureChannel.tcpParameters()
            p.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
            listener = try NWListener(using: p)
            let ready = DispatchSemaphore(value: 0)
            let hostSide = Locked<SecureChannel?>(nil)
            let hostDone = DispatchSemaphore(value: 0)
            let hostOK = Locked(false)
            let hostKey = Curve25519.KeyAgreement.PrivateKey()
            listener.stateUpdateHandler = { if case .ready = $0 { ready.signal() } }
            listener.newConnectionHandler = { conn in
                let hq = DispatchQueue(label: "test.channel-pair.host")
                let ch = SecureChannel(connection: conn, queue: hq)
                hostSide.with { $0 = ch }
                conn.stateUpdateHandler = { st in
                    guard case .ready = st else { return }
                    ch.acceptHandshake(identity: hostKey, admission: { (GlideHandshake.statusOK, 0) }) { r in
                        if case .success = r { hostOK.with { $0 = true } }
                        hostDone.signal()
                    }
                }
                conn.start(queue: hq)
            }
            listener.start(queue: DispatchQueue(label: "test.channel-pair.listener"))
            guard ready.wait(timeout: .now() + 10) == .success, let port = listener.port else { throw CancellationError() }
            let vq = DispatchQueue(label: "test.channel-pair.viewer")
            viewerConn = NWConnection(host: "127.0.0.1", port: port, using: SecureChannel.tcpParameters())
            viewer = SecureChannel(connection: viewerConn, queue: vq)
            let viewerDone = DispatchSemaphore(value: 0)
            let viewerOK = Locked(false)
            viewerConn.stateUpdateHandler = { [viewer] st in
                guard case .ready = st else { return }
                viewer.performHandshake(identity: Curve25519.KeyAgreement.PrivateKey(), name: "channel-pair", pinned: hostKey.publicKey.rawRepresentation) { r in
                    if case .success = r { viewerOK.with { $0 = true } }
                    viewerDone.signal()
                }
            }
            viewerConn.start(queue: vq)
            guard viewerDone.wait(timeout: .now() + 10) == .success, viewerOK.get,
                  hostDone.wait(timeout: .now() + 10) == .success, hostOK.get, let h = hostSide.get else { throw CancellationError() }
            host = h
        }

        /// Queues `mib` MiB on the host side and waits until the stack stops taking it (the
        /// viewer's receive buffer and our send buffer are full): returns the bytes left in flight.
        func fillUntilStalled(mib: Int = 48) -> Int {
            let chunk = Data(count: 1 << 20)
            for _ in 0..<mib { host.send(chunk) }
            var last = -1
            for _ in 0..<100 {  // up to 10 s for the stack to settle
                Thread.sleep(forTimeInterval: 0.1)
                let now = host.bytesInFlight
                if now == last, now > 0 { return now }
                last = now
            }
            return host.bytesInFlight
        }

        deinit { viewerConn.cancel(); host.close(); listener.cancel() }
    }

    /// `sendFinal` to a peer that never reads, with the socket buffers already full: the final
    /// record is never handed to the stack (no `.contentProcessed`), so only the absolute deadline
    /// (`sendTimeout + drainTimeout`) can end it. It must close the channel and call `onDone`.
    @Test func sendFinalToNeverReadingPeerEndsByDeadline() throws {
        let pair = try ChannelPair()
        let closed = DispatchSemaphore(value: 0)
        pair.host.onClose = { _ in closed.signal() }
        #expect(pair.fillUntilStalled() > 0, "the never-reading viewer leaves bytes stuck in flight")
        let done = DispatchSemaphore(value: 0)
        let started = Date()
        pair.host.sendFinal(HostMessage.authResult(.busy).encoded, drainTimeout: 0.2, sendTimeout: 0.3) { done.signal() }
        #expect(done.wait(timeout: .now() + 10) == .success, "sendFinal's onDone runs despite the stalled send")
        let took = Date().timeIntervalSince(started)
        #expect(took >= 0.4 && took < 5, "ended by the 0.5 s deadline, not the stack (took \(took) s)")
        #expect(closed.wait(timeout: .now() + 5) == .success, "the channel closed")
    }

    /// The stall bookkeeping the liveness watchdog reads: bytes stuck in flight with no progress
    /// count as stalled (with an injected clock, no long sleeps), and progress resets it once the
    /// peer reads again.
    @Test func sendStallSecondsTracksAStalledPeer() throws {
        let pair = try ChannelPair()
        #expect(pair.host.sendStallSeconds == 0, "nothing in flight: not stalled")
        let offset = Locked<TimeInterval>(0)
        let real = pair.host.clock
        pair.host.clock = { real() + offset.get }
        #expect(pair.fillUntilStalled() > 0)
        offset.with { $0 += 30 }
        let stall = pair.host.sendStallSeconds
        #expect(stall >= 30, "no progress for 30 (fake) seconds: \(stall)")
        #expect(Session.Liveness().verdict(sinceLastReceive: 0, sendStall: stall) == .sendStalled(stall))
        // The viewer starts reading: progress resumes and the stall clears.
        pair.viewer.startReceiving()
        var cleared = false
        for _ in 0..<100 where !cleared {
            Thread.sleep(forTimeInterval: 0.1)
            cleared = pair.host.sendStallSeconds < 5
        }
        #expect(cleared, "send progress resets the stall (now \(pair.host.sendStallSeconds) s)")
    }

    // MARK: Post-auth liveness (matching the Windows host's read / write timeouts)

    @Test func livenessVerdicts() {
        let l = Session.Liveness(readTimeout: 15, sendStallTimeout: 5, checkInterval: 1)
        #expect(l.verdict(sinceLastReceive: nil, sendStall: 0) == .alive)
        #expect(l.verdict(sinceLastReceive: 14.9, sendStall: 4.9) == .alive)
        #expect(l.verdict(sinceLastReceive: 15, sendStall: 0) == .readTimedOut(15))
        #expect(l.verdict(sinceLastReceive: 0.5, sendStall: 5) == .sendStalled(5))
        #expect(l.verdict(sinceLastReceive: 20, sendStall: 9) == .readTimedOut(20), "silence is reported first")
        #expect(Session.Liveness() == l, "defaults match the Windows host (15 s read, 5 s write)")
    }

    /// An authenticated viewer that keeps pinging stays connected past the read timeout; once it
    /// goes silent (TCP still up) the session ends on its own, the viewer sees a clean close, and
    /// the slot it held (managed mode's single slot, modelled by onAuthenticated / onEnd) is free.
    @Test func stalledAuthenticatedViewerIsClosedAndReleasesTheSlot() throws {
        let slot = Locked<Int?>(nil)
        let host = try Host { s in
            s.protocolOnly = true  // ServerHello and Pong only: no capture, input or display changes
            s.liveness = Session.Liveness(readTimeout: 1.0, sendStallTimeout: 1.0, checkInterval: 0.05)
            s.onAuthenticated = { s in slot.with { $0 = s.id } }
            s.onEnd = { s in slot.with { if $0 == s.id { $0 = nil } } }
        }
        let viewer = Curve25519.KeyAgreement.PrivateKey()
        Self.pair(viewer)
        let run = Locked(ViewerRun())
        let closed = DispatchSemaphore(value: 0)
        let vq = DispatchQueue(label: "test.liveness.viewer")
        let conn = NWConnection(host: "127.0.0.1", port: host.listener.port!, using: SecureChannel.tcpParameters())
        defer { conn.cancel() }
        let ch = SecureChannel(connection: conn, queue: vq)
        ch.onMessage = { d in run.with { r in if let m = try? HostMessage.decode(d) { r.received.append(m) } else { r.undecodable += 1 } } }
        ch.onClose = { _ in run.with { $0.closed = true }; closed.signal() }
        let pinging = Locked(true)
        let pinger = DispatchSource.makeTimerSource(queue: vq)
        pinger.schedule(deadline: .now() + 0.1, repeating: 0.1)
        pinger.setEventHandler { if pinging.get { ch.send(ClientMessage.ping(clientTimeUs: 1).encoded) } }
        defer { pinger.cancel() }
        conn.stateUpdateHandler = { st in
            switch st {
            case .ready:
                ch.performHandshake(identity: viewer, name: "busy-test-viewer", pinned: host.key.publicKey.rawRepresentation) { r in
                    guard case .success = r else { run.with { $0.handshake = .failure(CancellationError()) }; closed.signal(); return }
                    run.with { $0.handshake = .success(()) }
                    ch.startReceiving()
                    ch.send(Self.hello.encoded)
                    pinger.resume()
                }
            case .failed: run.with { $0.closed = true; $0.reset = true }; closed.signal()
            default: break
            }
        }
        conn.start(queue: vq)
        // Pinging every 100 ms: alive well past the 1 s read timeout.
        #expect(host.ended.wait(timeout: .now() + 2.5) == .timedOut, "a pinging viewer is not closed")
        let s = try #require(host.sessions.get.first)
        #expect(!s.failedAuth, "authenticated")
        #expect(slot.get == s.id, "holds the slot while alive")
        #expect(run.get.received.contains { if case .serverHello = $0 { return true }; return false }, "got ServerHello")
        #expect(run.get.received.contains { if case .pong = $0 { return true }; return false }, "pings answered")
        // Silent from now on (TCP stays up, the viewer still reads).
        pinging.with { $0 = false }
        let silentAt = Date()
        #expect(host.ended.wait(timeout: .now() + 10) == .success, "the silent session ends on its own")
        let took = Date().timeIntervalSince(silentAt)
        #expect(took >= 0.8 && took < 5, "ended by the read timeout (\(took) s after the last ping)")
        #expect(slot.get == nil, "the slot is released")
        #expect(closed.wait(timeout: .now() + 5) == .success && run.get.closed, "the viewer sees the host close")
        #expect(!run.get.reset, "a clean close, not a reset")
    }

    /// A large record (a 16 MiB clipboard image, say) on a slow link takes longer than the read
    /// timeout, and the viewer can't ping in the middle of it: every arriving chunk counts as
    /// receive progress, as on Windows (`SO_RCVTIMEO` per `recv`). With an injected clock, raw
    /// bytes of one record trickling in keep the host's receive liveness fresh for well past the
    /// read timeout; once they stop, a silent peer still times out. A real multi-MiB record also
    /// still arrives intact through the incremental path.
    @Test func tricklingLargeRecordKeepsReceiveLivenessFresh() throws {
        let pair = try ChannelPair()
        let offset = Locked<TimeInterval>(0)
        let real = pair.host.clock
        pair.host.clock = { real() + offset.get }
        let got = Locked<[Data]>([])
        let gotOne = DispatchSemaphore(value: 0)
        let closed = Locked(false)
        pair.host.onMessage = { d in got.with { $0.append(d) }; gotOne.signal() }
        pair.host.onClose = { _ in closed.with { $0 = true } }
        #expect(pair.host.secondsSinceLastReceive == nil, "the handshake doesn't count as receiving")
        pair.host.startReceiving()

        // Control: a 3 MiB record is reassembled byte for byte.
        let big = Data((0..<(3 << 20)).map { UInt8(truncatingIfNeeded: $0 &* 31 &+ 7) })
        pair.viewer.send(big)
        #expect(gotOne.wait(timeout: .now() + 10) == .success, "the large record arrives")
        #expect(got.get.first == big, "intact")

        let liveness = Session.Liveness()  // 15 s read timeout
        func fresh() -> Bool {  // receive progress noted for the last bytes sent
            for _ in 0..<200 {
                if let s = pair.host.secondsSinceLastReceive, s < 1 { return true }
                Thread.sleep(forTimeInterval: 0.01)
            }
            return false
        }
        // One 8 MiB record, of which only the header and a trickle of body bytes ever arrive.
        var header = Data(count: 4)
        header.withUnsafeMutableBytes { $0.storeBytes(of: UInt32(8 << 20).littleEndian, as: UInt32.self) }
        pair.viewerConn.send(content: header, completion: .idempotent)
        #expect(fresh(), "the header counts")
        let chunk = Data(repeating: 0xA5, count: 4096)
        for i in 1...6 {  // 60 fake seconds, 4x the read timeout, without a complete record
            offset.with { $0 += 10 }
            let before = try #require(pair.host.secondsSinceLastReceive)
            #expect(before >= 10, "time passed (\(before) s)")
            pair.viewerConn.send(content: chunk, completion: .idempotent)
            #expect(fresh(), "chunk \(i) refreshed receive liveness")
            let since = try #require(pair.host.secondsSinceLastReceive)
            #expect(liveness.verdict(sinceLastReceive: since, sendStall: 0) == .alive, "alive mid-record after \(i * 10) fake s")
        }
        #expect(got.get.count == 1 && !closed.get, "still mid-record: nothing delivered, nothing closed")

        // The peer goes silent mid-record: the read timeout still fires.
        offset.with { $0 += liveness.readTimeout }
        let silent = try #require(pair.host.secondsSinceLastReceive)
        #expect(liveness.verdict(sinceLastReceive: silent, sendStall: 0) == .readTimedOut(silent), "silent for \(silent) s")
    }
}

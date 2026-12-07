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

        init(configure: @escaping (Session) -> Void) throws {
            let p = SecureChannel.tcpParameters()
            p.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
            listener = try NWListener(using: p)
            let ready = DispatchSemaphore(value: 0)
            listener.stateUpdateHandler = { if case .ready = $0 { ready.signal() } }
            let settings = HostSettings(identity: key)
            let nextId = Locked(9000)
            listener.newConnectionHandler = { [sessions, ended, sessionQueue] conn in
                let s = Session(id: nextId.with { $0 += 1; return $0 }, connection: conn, settings: settings, queue: sessionQueue)
                configure(s)
                s.onEnd = { _ in ended.signal() }
                sessions.with { $0.append(s) }  // kept alive until the test ends
                s.start()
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
    static func runViewer(_ host: Host, identity: Curve25519.KeyAgreement.PrivateKey, send messages: [ClientMessage]) -> ViewerRun {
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
                ch.performHandshake(identity: identity, name: "busy-test-viewer", pinned: host.key.publicKey.rawRepresentation) { r in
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

    /// Exactly AuthResult(code), or nothing at all when the connection was reset. The Mac host
    /// closes right after a refusal is flushed (no half-close and drain, unlike the Windows
    /// host's close_gracefully), so our pipelined messages arriving after that make it send a
    /// reset, and on loopback the reset can beat our read of the AuthResult. Never anything else.
    static func onlyAuthResult(_ r: ViewerRun, _ code: AuthCode) -> Bool {
        if r.received.isEmpty, r.undecodable == 0, r.reset { return true }
        guard r.received.count == 1, r.undecodable == 0, case let .authResult(c) = r.received[0] else { return false }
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
}

import CryptoKit
import Foundation
@testable import GlideCore
import Network
import Testing
@testable import glide_host

// Serialized with the other users of the in-memory pairing window and address backoff.
extension SessionBusyTests {
    /// Stop between the host's selection and the viewer's first XXhfs write.
    private final class OfferedSession {
        let connection: NWConnection
        let viewer: GlideHandshake.Viewer
        let first: Data

        init(_ host: Host, identity: Curve25519.KeyAgreement.PrivateKey = .init()) throws {
            let viewer = GlideHandshake.Viewer(identity: identity, name: "test")
            self.viewer = viewer
            let conn = NWConnection(host: "127.0.0.1", port: try #require(host.listener.port), using: SecureChannel.tcpParameters())
            connection = conn
            conn.start(queue: DispatchQueue(label: "test.session.selection"))
            conn.send(content: viewer.firstFlight(), completion: .contentProcessed { _ in })
            let reply = try Self.read(conn, 8)
            try #require(reply == GlideHandshake.hostPreamble(version: 3, status: 0))
            first = try #require(try viewer.readSelection(reply))
        }

        deinit { connection.cancel() }

        static func read(_ connection: NWConnection, _ size: Int) throws -> Data {
            let result = Locked(Data()), done = DispatchSemaphore(value: 0)
            connection.receive(minimumIncompleteLength: size, maximumLength: size) { bytes, _, _, _ in
                result.with { $0 = bytes ?? Data() }
                done.signal()
            }
            try #require(done.wait(timeout: .now() + 10) == .success)
            return result.get
        }

        func send(_ data: Data) { connection.send(content: data, completion: .contentProcessed { _ in }) }

        func second() throws -> GlideHandshake.HostInfo {
            send(first)
            let frame = try Self.read(connection, 1237)
            try #require(frame.prefix(2) == Data([0xd3, 0x04]))
            return try viewer.readMsg2(frame.dropFirst(2), preambleVersion: 3).info
        }
    }

    @Test func closedBeforeFirstWriteReportsUnansweredHost() throws {
        // Not a `Host`: it can still see the closed connection, and would count a failed attempt against the next test.
        let p = SecureChannel.tcpParameters()
        p.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
        let listener = try NWListener(using: p), ready = DispatchSemaphore(value: 0)
        listener.stateUpdateHandler = { if case .ready = $0 { ready.signal() } }
        listener.newConnectionHandler = { $0.cancel() }
        let queue = DispatchQueue(label: "test.session.closed")
        listener.start(queue: queue)
        defer { listener.cancel() }
        try #require(ready.wait(timeout: .now() + 10) == .success)
        let conn = NWConnection(host: "127.0.0.1", port: try #require(listener.port), using: SecureChannel.tcpParameters())
        let channel = SecureChannel(connection: conn, queue: queue)
        let cancelled = DispatchSemaphore(value: 0), done = DispatchSemaphore(value: 0)
        conn.stateUpdateHandler = { state in
            if case .cancelled = state { cancelled.signal() }
        }
        conn.start(queue: queue)
        conn.cancel()
        try #require(cancelled.wait(timeout: .now() + 5) == .success)
        let unanswered = Locked(false)
        channel.performHandshake(identity: .init(), name: "test", pinned: nil) { result in
            if case .failure(SecureChannel.ViewerFailure.hostIsV1) = result { unanswered.with { $0 = true } }
            done.signal()
        }
        try #require(done.wait(timeout: .now() + 5) == .success)
        #expect(unanswered.get)
    }

    @Test func recheckHostPolicyBeforeEncapsulation() throws {
        let limiter = PairingController.shared.backoff
        defer { limiter.reset() }
        for pause in [true, false] {
            let changed = Locked(false)
            let host = try Host { s in
                s.isPaused = { pause && changed.get }
                s.lanAllowed = { pause || !changed.get }
            }
            let started = Date()
            let offered = try OfferedSession(host)
            changed.with { $0 = true }
            offered.send(offered.first)
            let reply = try OfferedSession.read(offered.connection, 1)
            #expect(reply.isEmpty, "close without a second preamble or msg2")
            try #require(host.ended.wait(timeout: .now() + 10) == .success)
            #expect(limiter.blocked("127.0.0.1", now: started) == nil, "host policy changes are not peer failures")
        }
    }

    @Test func freshPairingFlagAndPipelinedHello() throws {
        let window = PairingController.shared.window
        window.open()
        defer { window.close() }
        let key = Curve25519.KeyAgreement.PrivateKey()
        Self.pair(key)
        let accepted = Locked<UInt16?>(nil)
        let host = try Host { s in
            s.protocolOnly = true
            s.onAuthenticated = { session in
                accepted.with { $0 = session.authenticatedHandshakeVersion }
                session.end()
            }
        }
        let offered = try OfferedSession(host, identity: key)
        window.close()
        let info = try offered.second()
        #expect(!info.pairingOpen)
        let third = try offered.viewer.writeMsg3(flags: 0)
        let keys = try offered.viewer.finish()
        offered.send(third + RecordCipher(key: keys.sendKey).seal(Self.hello.encoded))
        try #require(host.ended.wait(timeout: .now() + 10) == .success)
        #expect(accepted.get == 3)
        withExtendedLifetime(offered) {}
    }

    @Test func incompleteInboundOfferHasShorterDeadline() throws {
        let host = try Host { _ in }
        let limiter = PairingController.shared.backoff
        defer { limiter.reset() }
        let started = Date()
        let connection = NWConnection(host: "127.0.0.1", port: try #require(host.listener.port), using: SecureChannel.tcpParameters())
        defer { connection.cancel() }
        let offerStart = DispatchTime.now()
        connection.start(queue: DispatchQueue(label: "test.session.offer"))
        connection.send(content: GlideHandshake.magic, completion: .contentProcessed { _ in })
        // A retransmission can still arrive after two seconds. A partial offer still expires early.
        try #require(host.ended.wait(timeout: offerStart + 2.25) == .timedOut)
        try #require(host.ended.wait(timeout: offerStart + 4) == .success)
        #expect(limiter.blocked("127.0.0.1", now: started) != nil)
    }

    @Test func unfinishedHybridExchangeChargesAndReleasesTheSession() throws {
        let limiter = PairingController.shared.backoff
        defer { limiter.reset() }
        for (stall, pause) in [(false, false), (true, false), (false, true), (true, true)] {
            limiter.reset()
            let paused = Locked(false)
            let host = try Host { session in session.isPaused = { paused.get } }
            let started = Date(), deadline = DispatchTime.now() + Session.authTimeout + 2
            let offered = try OfferedSession(host)
            // A peer timeout or hangup still counts while the host is paused.
            paused.with { $0 = pause }
            if stall {
                // A partial frame cannot start a new timer or hold this slot indefinitely.
                offered.send(offered.first.prefix(1))
                #expect(host.ended.wait(timeout: .now() + Session.offerTimeout + 0.25) == .timedOut)
            } else {
                offered.connection.cancel()
            }
            try #require(host.ended.wait(timeout: deadline) == .success)
            #expect(limiter.blocked("127.0.0.1", now: started) != nil)
            #expect(host.sessions.get.first?.failedAuth == true)
            withExtendedLifetime(offered) {}
        }
    }

    @Test func proofAndHelloInOneWrite() throws {
        for corrupt in [false, true] {
            let pair = try ProofPair()
            let accepted = Locked(false)
            let host = try Host(settings: pair.prepare) { s in
                s.protocolOnly = true
                s.onAuthenticated = { s in accepted.with { $0 = true }; s.refuseBusy() }
            }
            let route = try pair.route(host)
            let offered = try OfferedSession(host, identity: pair.viewer)
            let info = try offered.second()
            try #require(info.flags == 2)
            let third = try offered.viewer.writeMsg3(flags: 2)
            let keys = try offered.viewer.finish()
            let exchange = ProofExchange(route: route, h: keys.handshakeHash, viewer: pair.x,
                                         host: host.key.publicKey.rawRepresentation, localHost: false) { true }
            var proof = try exchange.make(.viewer).frame
            if corrupt { proof[proof.count - 1] ^= 1 }
            let cipher = RecordCipher(key: keys.sendKey)
            offered.send(third + cipher.seal(proof) + cipher.seal(Self.hello.encoded))
            try #require(host.ended.wait(timeout: .now() + 10) == .success)
            #expect(accepted.get)
            let saved = try HostConfig.peerIdentity(for: pair.x, at: pair.hostFile)
            #expect((saved == nil) == corrupt)
            #expect(pair.work.get == (corrupt ? [.hash, .verify, .signAndSelfCheck] : [.hash, .verify, .save, .signAndSelfCheck]))
            withExtendedLifetime(offered) {}
        }
    }

    @Test func localSigningFailureAfterOfferIsNotCharged() throws {
        let pair = try ProofPair()
        let host = try Host(settings: pair.prepare) { s in
            s.protocolOnly = true
            s.onAuthenticated = { s in Issue.record("acted on the hello"); s.end() }
        }
        let route = try pair.route(host)
        let offered = try OfferedSession(host, identity: pair.viewer)
        try #require(try offered.second().flags == 2)
        pair.hostSigner.disable()
        let third = try offered.viewer.writeMsg3(flags: 2)
        let keys = try offered.viewer.finish()
        let exchange = ProofExchange(route: route, h: keys.handshakeHash, viewer: pair.x,
                                     host: host.key.publicKey.rawRepresentation, localHost: false) { true }
        let cipher = RecordCipher(key: keys.sendKey)
        let frame = try exchange.make(.viewer).frame
        offered.send(third + cipher.seal(frame) + cipher.seal(Self.hello.encoded))
        try #require(host.ended.wait(timeout: .now() + 10) == .success)
        #expect(host.sessions.get.first?.signingFailed == true)
        #expect(pair.log.get.last?.contains("signing failed") == true)
        #expect(PairingController.shared.backoff.blocked("127.0.0.1") == nil)
        withExtendedLifetime(offered) {}
    }

    @Test func preconnectedProofAfterFiveSecondsCannotLearnAcrossRepairing() throws {
        let pair = try ProofPair()
        let captured = DispatchSemaphore(value: 0)
        let accepted = Locked(false)
        let host = try Host(settings: { settings in
            pair.prepare(&settings)
            let read = settings.proofs.snapshot!
            settings.proofs.snapshot = { x in
                let snapshot = try read(x)
                captured.signal()
                return snapshot
            }
        }, preconnected: true) { s in
            s.origin = .away
            s.protocolOnly = true
            s.onAuthenticated = { s in accepted.with { $0 = true }; s.refuseBusy() }
        }
        let route = try pair.route(host)
        let offered = try OfferedSession(host, identity: pair.viewer)
        try #require(try offered.second().flags == 2)
        offered.send(try offered.viewer.writeMsg3(flags: 2))
        let keys = try offered.viewer.finish()
        try #require(captured.wait(timeout: .now() + 2) == .success)
        // Forget and pair the same X again while the old peer holds back its proof.
        let original = try #require(try ConfigFile.read(HostConfig.self, from: pair.hostFile))
        try ConfigFile.write(HostConfig(), to: pair.hostFile)
        try ConfigFile.write(original, to: pair.hostFile)
        Thread.sleep(forTimeInterval: 5.25)
        let exchange = ProofExchange(route: route, h: keys.handshakeHash, viewer: pair.x,
                                     host: host.key.publicKey.rawRepresentation, localHost: false) { true }
        let cipher = RecordCipher(key: keys.sendKey)
        let frame = try exchange.make(.viewer).frame
        offered.send(cipher.seal(frame) + cipher.seal(Self.hello.encoded))
        try #require(host.ended.wait(timeout: .now() + 5) == .success)
        #expect(accepted.get)
        #expect(pair.log.get.contains { $0.contains("skipped save") })
        #expect(try HostConfig.peerIdentity(for: pair.x, at: pair.hostFile) == nil)
        withExtendedLifetime(offered) {}
    }

    @Test func missingProofDoesNotExtendPreconnectedDeadline() throws {
        let pair = try ProofPair()
        let host = try Host(settings: pair.prepare, preconnected: true) { s in
            s.protocolOnly = true
            s.origin = .away
        }
        let start = DispatchTime.now()
        let offered = try OfferedSession(host, identity: pair.viewer)
        try #require(try offered.second().flags == 2)
        Thread.sleep(forTimeInterval: 2)
        offered.send(try offered.viewer.writeMsg3(flags: 2))
        #expect(host.ended.wait(timeout: start + 9) == .timedOut)
        #expect(host.ended.wait(timeout: start + 11.5) == .success)
        #expect(pair.work.get.isEmpty)
        #expect(PairingController.shared.backoff.blocked("127.0.0.1") == nil)
        withExtendedLifetime(offered) {}
    }

    @Test func proofSlotsAreSharedWithAway() throws {
        let pair = try ProofPair()
        let host = try Host(settings: pair.prepare) { s in
            s.protocolOnly = true
            s.origin = .away
        }
        // Bypass the listener registry like an eviction that has not yet
        // completed on the victim's queue. No fifth body may be allocated.
        var waiting: [OfferedSession] = []
        for _ in 0..<Session.maxPending {
            let offered = try OfferedSession(host, identity: pair.viewer)
            try #require(try offered.second().flags == 2)
            offered.send(try offered.viewer.writeMsg3(flags: 2))
            waiting.append(offered)
        }
        let route = try pair.route(host)
        let reply = Self.runViewer(host, identity: pair.viewer, proofs: route, send: [Self.hello])
        #expect(Self.onlyAuthResult(reply, .busy))
        #expect(pair.work.get.isEmpty)
        waiting.removeAll()
        for _ in 0...Session.maxPending { try #require(host.ended.wait(timeout: .now() + 10) == .success) }
        #expect(PairingController.shared.backoff.blocked("127.0.0.1") == nil)
    }
}

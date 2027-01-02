import CryptoKit
import Foundation
import Network
import XCTest
@testable import GlideCore
@testable import GlideKit

final class IdentityProofTests: XCTestCase {
    private typealias Key = Curve25519.KeyAgreement.PrivateKey
    private let viewer = Key(), host = Key()
    private var v: Data { viewer.publicKey.rawRepresentation }
    private var h: Data { host.publicKey.rawRepresentation }
    private let target = ViewerTarget(host: "desk", port: 7420)

    private func directory() throws -> URL {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try ViewerPaths.ensureDirectory(dir)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        return dir
    }

    private func signer(_ x: Data, enabled: Bool = true, fail: Bool = false, log: (String) -> Void = { _ in }) throws -> SessionSigner {
        let signer = SessionSigner(enabled: enabled) { key, message, context in
            if fail { throw WireError.closed }
            return try key.sign(message, context: context)
        }
        let dir = try directory()
        for _ in 0..<2 {
            signer.prepare(x: x, new: false, log: log) {
                try OwnSigningKey.file(beside: dir.appendingPathComponent("key"), role: .viewer, xPublic: x)
            }
        }
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: dir.path).count, enabled ? 1 : 0)
        return signer
    }

    func testSwitchAndFaults() throws {
        var lines: [String] = []
        let disabled = try signer(v, enabled: false) { lines.append($0) }
        XCTAssertNil(disabled.key(for: v))
        XCTAssertNil(SessionProofs.managed.signer)
        XCTAssertTrue(lines.isEmpty)
        let failed = SessionSigner(enabled: true)
        failed.prepare(x: v, new: false, log: { lines.append($0) }) { throw WireError.closed }
        failed.prepare(x: v, new: false, log: { _ in }) { XCTFail("retried"); throw WireError.closed }
        XCTAssertNil(failed.key(for: v))
        let key = try signer(v, fail: true) { lines.append($0) }
        XCTAssertEqual(lines.filter { $0.contains("created") }.count, 1)
        let route = SessionProofs.viewer(at: try directory(), signer: key) { lines.append($0) }
        var live = false
        let exchange = ProofExchange(route: route, h: Data(count: 32), viewer: v, host: h, localHost: false) { live }
        XCTAssertThrowsError(try exchange.make(.viewer))
        XCTAssertTrue(lines.last?.contains("time") == true)
        XCTAssertNotNil(key.key(for: v))
        live = true
        XCTAssertThrowsError(try exchange.make(.viewer)) { XCTAssertNotNil(SessionProofs.signingFailure($0)) }
        XCTAssertTrue(lines.last?.contains("signing failed") == true)
        XCTAssertNil(key.key(for: v))
        XCTAssertFalse(lines.joined().contains(v.hex))
    }

    func testRealPhoneAndTabletWithMockHosts() throws {
        for level in ["A", "B"] {
            let mock = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--identity", level])
            let signer = try signer(v)
            let first = Client(mock, identity: viewer, isPad: level == "B", signer: signer)
            XCTAssertTrue(first.pair(), mock.log)
            first.link.close()
            XCTAssertTrue(until(5) { first.log.contains { $0.hasPrefix("over:") } })
            let x = try XCTUnwrap(first.store.load().pinnedKey(for: first.target))
            XCTAssertNil(try ViewerConfig.peerIdentity(for: x, at: first.store.url))
            for (enabled, sentence) in [(false, ""), (true, "The second key was saved in this session."),
                                        (true, "In this session both keys were checked.")] {
                let c = Client(mock, identity: viewer, store: first.store, isPad: level == "B", signer: enabled ? signer : SessionSigner(enabled: false))
                XCTAssertTrue(until(10) { c.frames > 0 }, "\(mock.log) \(c.log)")
                if enabled {
                    XCTAssertTrue(signer.viewerDetails(first.target, at: first.store.url)?.hasSuffix(sentence) == true)
                }
                c.link.close()
                XCTAssertTrue(until(5) { c.log.contains { $0.hasPrefix("over:") } })
                // The log says it before the connection is let go.
                XCTAssertTrue(until(5) { signer.viewerDetails(first.target, at: first.store.url)?.contains("this session") != true })
                let entry = try ViewerConfig.peerIdentity(for: x, at: c.store.url)
                if enabled { XCTAssertEqual(entry?.required, false) } else { XCTAssertNil(entry) }
            }
        }
    }

    /// Leave the host known only by its saved name. The loopback address is new on the next dial.
    private func knownHost(_ mock: MockHost) throws -> (ComputerStore, Data) {
        let first = Client(mock, identity: viewer)
        XCTAssertTrue(first.pair(), mock.log)
        first.link.close()
        first.link.queue.sync {}
        let key = try XCTUnwrap(first.store.load().pinnedKey(for: first.target))
        XCTAssertNil(first.store.update { c in
            c.forget(first.target)
            c.add(name: "Studio", address: target.display)
            c.pin(target, key: key, name: "Studio", at: Date())
        })
        return (first.store, key)
    }

    func testLearnsAndChecksOnFirstVisitToAnotherAddress() throws {
        let mock = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--identity", "A"])
        let (store, key) = try knownHost(mock)
        let lock = NSLock()
        var work: [SessionProofs.Work] = []
        let local = SessionSigner(enabled: true, observe: { step in lock.withLock { work.append(step) } }) {
            try $0.sign($1, context: $2)
        }
        local.prepare(x: v, new: true, log: { XCTFail($0) }) {
            try OwnSigningKey.file(beside: store.url, role: .viewer, xPublic: v)
        }
        let address = ViewerTarget(host: "127.0.0.1", port: mock.port)
        func visit(_ expected: [SessionProofs.Work], _ sentence: String) throws -> Data {
            let before = try store.load()
            XCTAssertNil(before.pinnedKey(for: address))
            XCTAssertTrue(before.knownKeys(for: address).contains(key))
            lock.withLock { work.removeAll() }
            let c = Client(mock, identity: viewer, store: store, signer: local)
            defer { c.link.close(); c.link.queue.sync {} }
            XCTAssertTrue(until(10) { c.frames > 0 }, "\(mock.log) \(c.log)")
            XCTAssertFalse(c.phases.contains(.pairing))
            XCTAssertEqual(lock.withLock { work }, expected)
            XCTAssertEqual(try store.load().pinnedKey(for: address), key)
            let text = try XCTUnwrap(local.viewerDetails(address, at: store.url))
            XCTAssertTrue(text.contains(sentence), text)
            XCTAssertFalse(text.contains("couldn't be saved"), text)
            let entry = try XCTUnwrap(ViewerConfig.peerIdentity(for: key, at: store.url))
            XCTAssertFalse(entry.required)
            return entry.mldsa65
        }

        let saved = try visit([.signAndSelfCheck, .hash, .verify, .save], "saved in this session")
        XCTAssertNil(store.update { $0.forgetUnused(address) })
        XCTAssertEqual(try visit([.signAndSelfCheck, .hash, .verify], "both keys were checked"), saved)
        let different = Data(repeating: 7, count: 32)
        XCTAssertNil(store.update { c in
            c.forgetUnused(address)
            c.removeIdentity(for: key)
            XCTAssertTrue(try c.identityKeys.learn(key, hash: different))
        })
        XCTAssertEqual(try visit([.signAndSelfCheck, .hash], "different second key"), different)
    }

    func testKnownHostThatForgotUsStillPinsTheNewAddressBeforeRetry() throws {
        let mock = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--identity", "A"])
        let (store, key) = try knownHost(mock)
        // This viewer key isn't in the host's pairing list.
        let other = Key()
        let c = Client(mock, identity: other, store: store, signer: try signer(other.publicKey.rawRepresentation))
        defer { c.link.close() }
        XCTAssertTrue(until(10) { if case .retrying = c.state.overlay.card { return true }; return false }, mock.log)
        XCTAssertTrue(mock.log.contains("unknown viewer"), mock.log)
        XCTAssertEqual(try store.load().pinnedKey(for: c.target), key)
        mock.stop()
        try mock.run() // The identity mock generates a new host key each time it starts.
        XCTAssertTrue(until(10) { c.state.keyChanged }, "\(mock.log) \(c.log)")
        XCTAssertFalse(c.phases.contains(.pairing))
        XCTAssertEqual(try store.load().pinnedKey(for: c.target), key)
    }

    private enum Interruption { case close, timeout, signing, forget }

    private func interruptedFirstVisit(_ interruption: Interruption) throws {
        let mock = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--identity", "A"])
        let (store, key) = try knownHost(mock)
        // The viewer signs after writing msg3, while the host is waiting for its proof.
        let local = SessionSigner(enabled: true) { signer, message, context in
            switch interruption {
            case .close: mock.stop()
            case .timeout, .forget: mock.freeze(true)
            case .signing: throw WireError.closed
            }
            return try signer.sign(message, context: context)
        }
        local.prepare(x: v, new: true, log: { XCTFail($0) }) {
            try OwnSigningKey.file(beside: store.url, role: .viewer, xPublic: v)
        }
        let c = Client(mock, identity: viewer, store: store, signer: local)
        defer { c.link.close(); c.link.queue.sync {}; mock.freeze(false) }
        if interruption == .timeout || interruption == .forget {
            guard until(10, { c.state.phase == .authenticating }) else { return XCTFail("\(c.log)") }
            XCTAssertNil(try store.load().pinnedKey(for: c.target))
            if interruption == .forget {
                XCTAssertNil(store.update { $0.forget(target) })
                c.link.enterBackground()
                c.link.queue.sync {}
                XCTAssertEqual(c.state.phase, .paused)
                XCTAssertTrue(try store.load().pairedKeys.isEmpty)
                return
            }
            // Fire the real timeout on the link queue without waiting for the network deadline.
            try c.link.queue.sync { try XCTUnwrap(c.link.deadline).perform() }
            XCTAssertTrue(c.log.contains { $0.contains("too slow") })
        }
        guard until(10, { if case .retrying = c.state.overlay.card { return true }; return false }) else {
            return XCTFail("\(c.log)")
        }
        XCTAssertEqual(local.unavailable, interruption == .signing)
        XCTAssertEqual(try store.load().pinnedKey(for: c.target), key)
        XCTAssertNil(try ViewerConfig.peerIdentity(for: key, at: store.url))
        mock.freeze(false)
        mock.stop()
        try mock.run() // A different key answers the retry.
        XCTAssertTrue(until(10) { c.state.keyChanged }, "\(mock.log) \(c.log)")
        XCTAssertFalse(c.phases.contains(.pairing))
        XCTAssertEqual(try store.load().pinnedKey(for: c.target), key)
    }

    func testNewAddressIsPinnedOnEarlyClose() throws { try interruptedFirstVisit(.close) }
    func testNewAddressIsPinnedOnTimeout() throws { try interruptedFirstVisit(.timeout) }
    func testNewAddressIsPinnedOnSigningFailure() throws { try interruptedFirstVisit(.signing) }
    func testLeavingDoesNotRestoreAForgottenHost() throws { try interruptedFirstVisit(.forget) }

    func testViewerReconnectsAfterSigningFaultWithoutPairing() throws {
        let mock = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--identity", "A"])
        let first = Client(mock, identity: viewer)
        XCTAssertTrue(first.pair(), mock.log)
        first.link.close()
        XCTAssertTrue(until(5) { first.log.contains { $0.hasPrefix("over:") } })
        let x = try XCTUnwrap(first.store.load().pinnedKey(for: first.target))
        // There is another address to try. It must not be raced immediately
        // after the viewer has already committed to a proof.
        let alternate = try MockHost()
        let other = ViewerTarget(host: "127.0.0.1", port: alternate.port)
        XCTAssertNil(first.store.update { $0.pin(other, key: x, name: "", at: Date()) })
        let key = try signer(v, fail: true)
        let start = ProcessInfo.processInfo.systemUptime
        let client = Client(mock, identity: viewer, store: first.store, signer: key)
        defer { client.link.close() }
        XCTAssertTrue(until(10) { client.frames > 0 }, "\(client.log) \(mock.log)")
        XCTAssertGreaterThanOrEqual(ProcessInfo.processInfo.systemUptime - start, ReconnectBackoff.first)
        XCTAssertEqual(client.log.filter { $0.contains("signing failed") }.count, 1)
        XCTAssertNil(key.key(for: v))
        XCTAssertNotNil(key.ownProblem)
        XCTAssertTrue(key.viewerDetails(first.target, at: first.store.url)?.contains("one key was checked") == true)
        XCTAssertFalse(client.phases.contains(.pairing))
        XCTAssertFalse(client.phases.contains(.stopped))
        XCTAssertEqual(client.phases.filter { $0 == .handshaking }.count, 2)
        XCTAssertFalse(alternate.log.contains("connected to"), alternate.log)
        XCTAssertEqual(try client.store.load().pinnedKey(for: first.target), x)
        XCTAssertNil(try ViewerConfig.peerIdentity(for: x, at: first.store.url))
    }

    func testLearningRequiresTheSamePairingThroughoutTheExchange() throws {
        let store = ComputerStore(directory: try directory())
        let route = SessionProofs.viewer(at: store.url, signer: try signer(v), log: { _ in })
        let remote = SessionProofs.viewer(at: store.url, signer: try signer(h), log: { _ in })
        func pair() {
            XCTAssertNil(store.update { $0.pin(target, key: h, name: "", at: Date()) })
        }
        pair()
        let transcript = Data(count: 32)
        func check(_ during: () -> Void) throws {
            let local = ProofExchange(route: route, h: transcript, viewer: v, host: h, localHost: false) { true }
            let peer = ProofExchange(route: remote, h: transcript, viewer: v, host: h, localHost: true) { true }
            let sender = IdentityProof.Sender.host(viewerHash: try local.make(.viewer).hash)
            let reply = try peer.make(sender)
            during()
            XCTAssertEqual(try local.receive(reply.frame, from: sender), reply.hash)
            XCTAssertEqual(local.outcome, .one)
            XCTAssertNil(try ViewerConfig.peerIdentity(for: h, at: store.url))
        }
        try check { XCTAssertNil(store.update { $0.forget(target) }) }
        XCTAssertTrue(try store.load().pairedKeys.isEmpty)
        try check {} // Never paired during this exchange.
        pair()
        try check {
            XCTAssertNil(store.update { $0.forget(target) })
            pair()
        }
    }

    func testPairingSnapshotAndDeadline() throws {
        let url = try directory().appendingPathComponent("viewer.json")
        func pair() throws {
            try ConfigFile.update(url, defaults: { ViewerConfig() }) {
                $0.pin(target, key: h, name: "", at: Date(timeIntervalSince1970: 123))
            }
        }
        let route = SessionProofs.viewer(at: url, signer: try signer(v), log: { _ in })
        let read = try XCTUnwrap(route.snapshot)
        XCTAssertThrowsError(try read(h))
        try pair()
        XCTAssertFalse(try read(v).paired)
        let before = try read(h)
        XCTAssertTrue(before.paired)
        XCTAssertNil(before.entry)
        let hash = Data(repeating: 19, count: 32)
        let delayed = ProofExchange(route: route, h: Data(count: 32), viewer: v, host: h, localHost: false) { true }
        let sender = IdentityProof.Sender.host(viewerHash: try delayed.make(.viewer).hash)
        let remote = SessionProofs.viewer(at: url, signer: try signer(h), log: { _ in })
        let host = ProofExchange(route: remote, h: Data(count: 32), viewer: v, host: h, localHost: true) { true }
        try pair() // even identical file contents must invalidate a checked proof
        let response = try host.make(sender)
        XCTAssertEqual(try delayed.receive(response.frame, from: sender), response.hash)
        XCTAssertNil(try read(h).entry)
        XCTAssertFalse(try before.save(hash, { true }))
        let fresh = try read(h)
        try ConfigFile.withLock(url) { XCTAssertFalse(try fresh.save(hash, { true })) }
        var ticks = 0
        XCTAssertFalse(try fresh.save(hash) { ticks += 1; return ticks < 8 })
        XCTAssertNil(try read(h).entry)
        XCTAssertTrue(try fresh.save(hash, { true }))
        XCTAssertEqual(try read(h).entry?.mldsa65, hash)
    }

    func testIdentityDetailsFollowFileAndIndividualSessions() throws {
        let url = try directory().appendingPathComponent("viewer.json")
        let disabled = SessionSigner(enabled: false)
        let local = SessionSigner(enabled: true)
        let lines = local.details
        func text() -> String? { local.viewerDetails(target, at: url, name: "Studio") }
        XCTAssertNil(text())
        try ConfigFile.update(url, defaults: { ViewerConfig() }) { $0.pin(target, key: h, name: "", at: Date()) }
        XCTAssertNil(disabled.viewerDetails(target, at: url))
        XCTAssertTrue(text()?.hasPrefix("One key.") == true)
        let other = lines.connected(v, outcome: .both)
        var first: IdentityDetails.Connection? = lines.connected(h, outcome: .one)
        XCTAssertFalse(text()!.contains("both keys"))
        let second = lines.connected(h, outcome: .both, files: true)
        XCTAssertTrue(text()!.contains("Screen · In this session one key was checked"))
        XCTAssertTrue(text()!.contains("Files · In this session both keys were checked"))
        withExtendedLifetime(lines.connected(h, outcome: .saved, files: true)) {
            XCTAssertTrue(text()!.contains("Files · The second key was saved in this session."))
        }
        XCTAssertNotNil(first)
        first = nil
        XCTAssertFalse(text()!.contains("one key was checked"))
        try ConfigFile.update(url, defaults: { ViewerConfig() }) { _ = try $0.identityKeys.learn(h, hash: v) }
        XCTAssertTrue(text()!.hasPrefix("Second key saved."))
        lines.record(.changed(saved: v), for: h)
        XCTAssertTrue(text()!.contains("Studio showed a different second key"))
        XCTAssertTrue(local.viewerDetails(target, at: url, name: " ")!.contains("The other computer showed a different second key"))
        XCTAssertTrue(text()!.hasSuffix("both keys were checked."))
        try ConfigFile.update(url, defaults: { ViewerConfig() }) { $0.removeIdentity(for: h) }
        XCTAssertTrue(text()!.hasPrefix("One key."))
        XCTAssertFalse(text()!.contains("different second key"))
        XCTAssertTrue(text()!.contains("both keys were checked"))
        withExtendedLifetime((second, other)) {}
        local.disable()
        XCTAssertNotNil(local.ownProblem)
        XCTAssertFalse(text()!.contains("can't be used"))
        try Data("damaged".utf8).write(to: url)
        XCTAssertEqual(text(), "Couldn't read the saved identity.")
    }

    func testNonWaitingLockDistinguishesUnsupportedFromBusy() throws {
        let url = try directory().appendingPathComponent("viewer.json")
        func attempt(_ error: Int32) throws -> Bool {
            try ConfigFile.locked(url, wait: false, lockFile: { _, flags in
                XCTAssertNotEqual(flags & LOCK_NB, 0)
                errno = error
                return -1
            }) { true }
        }
        for error in [ENOTSUP, EOPNOTSUPP, ENOLCK] { XCTAssertTrue(try attempt(error)) }
        XCTAssertThrowsError(try attempt(EWOULDBLOCK))
        XCTAssertThrowsError(try attempt(EACCES))
    }

    func testWorkAndLearning() throws {
        let url = try directory().appendingPathComponent("viewer.json")
        try ConfigFile.update(url, defaults: { ViewerConfig() }) { $0.pin(target, key: h, name: "", at: Date()) }
        var work: [SessionProofs.Work] = [], lines: [String] = []
        var route = SessionProofs.viewer(at: url, signer: try signer(v)) { lines.append($0) }
        route.observe = { work.append($0) }
        let remote = SessionProofs.viewer(at: url, signer: try signer(h), log: { _ in })
        let transcript = Data(count: 32)
        let checker = ProofExchange(route: route, h: transcript, viewer: v, host: h, localHost: false) { true }
        let peer = ProofExchange(route: remote, h: transcript, viewer: v, host: h, localHost: true) { true }
        let viewerProof = try checker.make(.viewer)
        XCTAssertEqual(work, [.signAndSelfCheck])
        let sender = IdentityProof.Sender.host(viewerHash: viewerProof.hash)
        let (frame, hash) = try peer.make(sender)
        XCTAssertEqual(frame.count + 20, 5283)
        var bad = frame
        bad[bad.count - 1] ^= 1
        func check(_ frame: Data, _ expected: [SessionProofs.Work], _ outcome: IdentityDetails.Outcome = .one) throws {
            work = []
            let attempt = ProofExchange(route: route, h: transcript, viewer: v, host: h, localHost: false) { true }
            _ = try attempt.receive(frame, from: sender)
            XCTAssertEqual(attempt.outcome, outcome)
            XCTAssertEqual(work, expected)
        }
        try check(bad, [.hash, .verify])
        try ConfigFile.withLock(url) { try check(frame, [.hash, .verify, .save]) }
        XCTAssertNil(try ViewerConfig.peerIdentity(for: h, at: url))
        XCTAssertTrue(lines.last?.contains("busy") == true)
        XCTAssertTrue(route.signer!.viewerDetails(target, at: url)!.contains("couldn't be saved"))
        try check(frame, [.hash, .verify, .save], .saved)
        // The first exchange took its snapshot before the other connection saved.
        _ = try checker.receive(frame, from: sender)
        XCTAssertEqual(checker.outcome, .one)
        try check(frame, [.hash, .verify], .both)
        XCTAssertFalse(route.signer!.viewerDetails(target, at: url)!.contains("couldn't be saved"))
        bad[2] ^= 1
        try check(bad, [.hash])
        XCTAssertTrue(lines.last?.contains("changed") == true)
        XCTAssertTrue(route.signer!.viewerDetails(target, at: url)!.contains("different second key"))
        XCTAssertEqual(try ViewerConfig.peerIdentity(for: h, at: url)?.mldsa65, hash)
        route.snapshot = { _ in PeerSnapshot(paired: false, entry: nil) { _, _ in XCTFail("saved"); return false } }
        try check(frame, [.hash, .verify])
        XCTAssertTrue(route.signer!.viewerDetails(target, at: url)!.contains("couldn't be saved: pairing or settings unavailable"))
        XCTAssertTrue(lines.last?.contains("pairing missing") == true)
        route.snapshot = { _ in throw IdentityKeys.Failure.damagedEntry }
        let damaged = ProofExchange(route: route, h: transcript, viewer: v, host: h, localHost: false) { true }
        XCTAssertEqual(try damaged.receive(frame, from: sender), hash)
        XCTAssertEqual(damaged.outcome, .one)
        XCTAssertTrue(lines.last?.contains("cannot read") == true)
        route.snapshot = { _ in PeerSnapshot(paired: true, entry: nil) { _, _ in throw WireError.closed } }
        let failed = ProofExchange(route: route, h: transcript, viewer: v, host: h, localHost: false) { true }
        XCTAssertEqual(try failed.receive(frame, from: sender), hash)
        XCTAssertEqual(failed.outcome, .one)
        XCTAssertTrue(lines.last?.contains("could not save") == true)
        XCTAssertTrue(route.signer!.viewerDetails(target, at: url)!.contains("couldn't be saved: could not write settings"))
    }

    private func channel(_ route: SessionProofs, key: Data, deadline: TimeInterval = .infinity) -> SecureChannel {
        let connection = NWConnection(host: "127.0.0.1", port: .init(rawValue: 7420)!, using: SecureChannel.tcpParameters())
        let ch = SecureChannel(connection: connection, queue: DispatchQueue(label: "test.identity"))
        ch.configureProofs(route, localKey: key, deadline: deadline)
        return ch
    }

    func testCloseAfterHostVerdictBeforeMessageThreeCompletes() {
        func check(_ verdict: Pins.Verdict, pinned: Data?, pairAsked: Bool = false) {
            let ch = channel(.off, key: v)
            XCTAssertEqual(ch.judgeHost(h, pinned: pinned, known: [h], pairAsked: pairAsked), verdict)
            ch.close()
            XCTAssertEqual(ch.takeKnownHost(), verdict == .known ? h : nil)
            XCTAssertNil(ch.takeKnownHost())
        }
        check(.known, pinned: nil)
        check(.paired, pinned: h)
        check(.pair, pinned: nil, pairAsked: true)
        check(.refused, pinned: v)
    }

    func testViewerProofTimeIncludesHelloAndDoesNotRestartTheClock() throws {
        let route = SessionProofs.viewer(at: try directory(), signer: try signer(v), log: { _ in })
        let ch = channel(route, key: v, deadline: 5)
        var now: TimeInterval = 4
        ch.clock = { now }
        XCTAssertFalse(ch.hostAnswered)
        XCTAssertEqual(ch.remainingProofTime, 0)
        try ch.allowViewerProofTime()
        XCTAssertEqual(ch.remainingProofTime, 4)
        let exchange = ch.exchange(Data(count: 32), peer: h, host: false)
        now = 7.5
        XCTAssertNoThrow(try exchange.checkTime())
        XCTAssertEqual(ch.remainingProofTime, 0.5)
        now = 8
        XCTAssertThrowsError(try exchange.checkTime()) { XCTAssertTrue(SecureChannel.viewerTimedOut($0)) }
        XCTAssertThrowsError(try ch.deliver(Data(), pairing: false, reply: { _ in })) {
            XCTAssertTrue(SecureChannel.viewerTimedOut($0))
        }
        let late = channel(route, key: v, deadline: 5)
        late.clock = { 5 }
        XCTAssertThrowsError(try late.allowViewerProofTime())
        XCTAssertEqual(late.remainingProofTime, 0)
        XCTAssertFalse(SecureChannel.viewerTimedOut(ProofExchange.Failure.signing))
    }

    func testPeerAndLocalTimeouts() throws {
        let route = SessionProofs.viewer(at: try directory(), signer: try signer(v), log: { _ in })
        let ch = channel(route, key: v, deadline: 5)
        var now: TimeInterval = 1
        ch.clock = { now }
        let exchange = ch.exchange(Data(count: 32), peer: h, host: false)
        try ch.expectProof(exchange, from: .host(viewerHash: Data(count: 32)))
        now = 5
        XCTAssertThrowsError(try ch.checkRecordLength(IdentityProof.bodyBytes, limit: SecureChannel.preAuthMaxRecord)) {
            XCTAssertFalse(SecureChannel.localProofFailure($0))
        }
        XCTAssertThrowsError(try exchange.make(.viewer)) { XCTAssertTrue(SecureChannel.localProofFailure($0)) }
    }

    #if DEBUG
    func testOrdinaryVectors() throws {
        struct Record: Decodable { let sender, record, plaintext: String, counter: UInt64, signed, context: String? }
        struct Vector: Decodable {
            let name, trial_ephemeral, offer, selection, msg1, msg2, msg3, msg3_payload, viewer_x, host_x, handshake_hash, c2s_key, s2c_key: String
            let revision: UInt16, host_flags, viewer_flags: UInt8, viewer_ephemeral, error, at_host, at_viewer: String?, records: [Record]
        }
        struct Table: Decodable { let columns: [String], A: [String: [String]] }
        struct Suite: Decodable { let viewer_static, kem_seed: String, accepted, refused: [Vector], table: Table }
        let suite = try JSONDecoder().decode(Suite.self, from: Data(contentsOf: repository.appendingPathComponent("docs/identity-vectors.json")))
        func bytes(_ hex: String) throws -> Data { try XCTUnwrap(Data(hex: hex)) }
        let x = try Key(rawRepresentation: bytes(suite.viewer_static))
        let hostSigner = try signer(bytes(suite.accepted[0].host_x))
        let viewerSigner = try signer(bytes(suite.accepted[0].viewer_x))
        var cells = Set<String>()
        for vector in suite.accepted + suite.refused where vector.viewer_flags & 1 == 0 || vector.name == "session offer only 3/3" {
            let name = vector.name, hybrid = vector.revision == 3
            let offer = try bytes(vector.offer)
            let prologue = hybrid ? try offer + bytes(vector.selection) : Data(offer.prefix(24))
            let ephemeral = try Key(rawRepresentation: bytes(vector.viewer_ephemeral ?? vector.trial_ephemeral))
            let hs = Noise.HandshakeXX(initiator: true, s: x, prologue: prologue, ephemeral: ephemeral, hybrid: hybrid)
            if hybrid { hs.setTestKey(try GlideMLKEM768.PrivateKey(testSeed: bytes(suite.kem_seed))) }
            XCTAssertEqual(try hs.writeMessage().hex, vector.msg1, name)
            let info = try GlideHandshake.HostInfo.decode(hs.readMessage(bytes(vector.msg2)))
            let third = try GlideHandshake.ViewerInfo.decode(bytes(vector.msg3_payload))
            XCTAssertEqual(try hs.writeMessage(third.encoded).hex, vector.msg3, name)
            XCTAssertEqual(hs.handshakeHash.hex, vector.handshake_hash, name)
            XCTAssertEqual(info.flags, vector.host_flags)
            XCTAssertEqual(third.flags, vector.viewer_flags)
            let keys = try hs.split()
            XCTAssertEqual(keys.send.key?.hex, vector.c2s_key)
            XCTAssertEqual(keys.recv.key?.hex, vector.s2c_key)
            let both: Bool
            do { both = try IdentityProof.negotiated(version: info.version, host: info.flags, viewer: third.flags) }
            catch {
                XCTAssertTrue(["identity bit outside revision 3", "pair bit alone", "proof without offer"].contains(vector.error ?? ""), name)
                continue
            }
            XCTAssertEqual(try IdentityProof.response(version: info.version, host: info.flags, pairing: true, available: true), 1)
            if vector.records.isEmpty { XCTAssertEqual(vector.error, "proof required", name); XCTAssertFalse(both) }
            let send = RecordCipher(key: SymmetricKey(data: try XCTUnwrap(keys.send.key)))
            let recv = RecordCipher(key: SymmetricKey(data: try XCTUnwrap(keys.recv.key)))
            let transcript = try hs.handshakeHash + bytes(vector.viewer_x) + bytes(vector.host_x)
            let viewerX = try bytes(vector.viewer_x), hostX = try bytes(vector.host_x)
            var atHost = SessionProofs.viewer(at: repository, signer: hostSigner, log: { _ in })
            var atViewer = SessionProofs.viewer(at: repository, signer: viewerSigner, log: { _ in })
            let other = Data(repeating: 0xff, count: 32)
            let stored = PeerIdentity(mldsa65: other, required: false)
            var hostEntry = vector.at_host == "stored" ? stored : nil
            var viewerEntry = vector.at_viewer == "stored" ? stored : nil
            atHost.snapshot = { _ in PeerSnapshot(paired: true, entry: hostEntry) { hash, _ in
                XCTAssertNil(hostEntry)
                hostEntry = PeerIdentity(mldsa65: hash, required: false)
                return true
            } }
            atViewer.snapshot = { _ in PeerSnapshot(paired: true, entry: viewerEntry) { hash, _ in
                XCTAssertNil(viewerEntry)
                viewerEntry = PeerIdentity(mldsa65: hash, required: false)
                return true
            } }
            let hostChannel = channel(atHost, key: hostX), viewerChannel = channel(atViewer, key: viewerX)
            var viewerHash = Data()
            for r in vector.records {
                let fromViewer = r.sender == "viewer", cipher = fromViewer ? send : recv
                let wire = try bytes(r.record)
                XCTAssertEqual(cipher.counter, r.counter)
                var reader = ByteReader(wire)
                let n = Int(try reader.u32())
                XCTAssertEqual(n, reader.remaining)
                let sender = fromViewer ? IdentityProof.Sender.viewer : .host(viewerHash: viewerHash)
                let ch = fromViewer ? hostChannel : viewerChannel
                if both && r.counter == 0 {
                    let peerX = fromViewer ? viewerX : hostX
                    try ch.expectProof(ch.exchange(hs.handshakeHash, peer: peerX, host: fromViewer), from: sender)
                    do { try ch.checkRecordLength(n, limit: SecureChannel.preAuthMaxRecord) }
                    catch { XCTAssertTrue(vector.error?.hasPrefix("wrong length") == true, name); continue }
                }
                let frame = try cipher.open(wire.dropFirst(4))
                XCTAssertEqual(frame.hex, r.plaintext)
                var delivered: [Data] = [], replies: [Data] = []
                ch.onMessage = { delivered.append($0) }
                if frame.first == IdentityProof.kind && (!both || r.counter != 0) {
                    XCTAssertThrowsError(try ch.deliver(frame, pairing: false) { replies.append($0) })
                    XCTAssertTrue(delivered.isEmpty && replies.isEmpty)
                    continue
                }
                try ch.deliver(frame, pairing: false) { replies.append($0) }
                if !both || r.counter != 0 {
                    XCTAssertEqual(delivered, [frame], name)
                    XCTAssertTrue(replies.isEmpty)
                    if fromViewer { _ = try ClientMessage.decode(frame) }
                    else { _ = try HostMessage.decode(frame) }
                } else if let refusal = ch.proofRefusal {
                    XCTAssertEqual(delivered, [frame], name)
                    XCTAssertTrue(replies.isEmpty)
                    XCTAssertFalse(ch.exchangedProofs)
                    XCTAssertEqual(vector.error, "AuthResult \(refusal.rawValue)")
                    guard case .authResult(refusal) = try HostMessage.decode(frame, proofRefusal: refusal) else {
                        return XCTFail(name)
                    }
                    if refusal == .identityRefused {
                        XCTAssertThrowsError(try HostMessage.decode(frame))
                        XCTAssertThrowsError(try HostMessage.decode(frame, proofRefusal: nil))
                        XCTAssertNil(try IdentityProof.Sender.viewer.refusal(frame))
                    }
                } else {
                    let proof = try IdentityProof(frame)
                    if fromViewer { viewerHash = proof.hash }
                    let bad = vector.error == "bad signature" && (!fromViewer || vector.records.count == 1)
                    XCTAssertEqual(proof.valid(sender, transcript: transcript), !bad, name)
                    XCTAssertTrue(delivered.isEmpty && ch.exchangedProofs, name)
                    XCTAssertEqual(replies.count, fromViewer ? 1 : 0, name)
                    if fromViewer {
                        let reply = try IdentityProof(XCTUnwrap(replies.first))
                        XCTAssertEqual(reply.flags, 0)
                        XCTAssertTrue(reply.valid(.host(viewerHash: proof.hash), transcript: transcript), name)
                    }
                    let savedEntry = fromViewer ? hostEntry : viewerEntry
                    let changed = (fromViewer ? vector.at_host : vector.at_viewer) == "stored"
                    XCTAssertEqual(savedEntry?.mldsa65, changed ? other : (bad ? nil : proof.hash), name)
                    if fromViewer && name.hasPrefix("6/2 viewer") && name.hasSuffix("host R=0") {
                        var route = atHost
                        var saved: PeerIdentity?
                        route.snapshot = { _ in PeerSnapshot(paired: true, entry: saved) { hash, _ in
                            XCTAssertNil(saved)
                            saved = PeerIdentity(mldsa65: hash, required: false)
                            return true
                        } }
                        let r = proof.flags & 1 != 0
                        for (initial, row) in suite.table.A {
                            for (column, expected) in zip(suite.table.columns, row) where column.hasSuffix(" R") == r {
                                let key = column.hasPrefix("other") ? other : proof.hash
                                let before = initial == "unknown" ? nil : PeerIdentity(mldsa65: key, required: initial == "required")
                                saved = before
                                var input = frame
                                if column == "bad signature" { input[input.count - 1] ^= 1 }
                                let flags: UInt8 = column == "absent" ? 0 : 2
                                if try IdentityProof.negotiated(version: 3, host: 6, viewer: flags) {
                                    let attempt = ProofExchange(route: route, h: hs.handshakeHash, viewer: viewerX,
                                                                host: hostX, localHost: true) { true }
                                    _ = try attempt.receive(input, from: sender)
                                }
                                let cell = initial + "/" + column
                                XCTAssertEqual(saved.map { $0.required ? "required" : "stored" } ?? "unknown", expected, cell)
                                XCTAssertEqual(saved?.mldsa65, before?.mldsa65 ?? (expected == "stored" ? proof.hash : nil), cell)
                                cells.insert(cell)
                            }
                        }
                    }
                    if !bad {
                        XCTAssertEqual(sender.content(transcript, hash: proof.hash, flags: proof.flags).hex, r.signed, name)
                        XCTAssertEqual(String(decoding: sender.context, as: UTF8.self), r.context, name)
                    }
                }
            }
        }
        XCTAssertEqual(cells.count, 18)
    }
    #endif
}

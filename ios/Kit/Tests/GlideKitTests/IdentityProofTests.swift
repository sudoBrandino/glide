import CryptoKit
import Foundation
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

    private func signer(_ x: Data, enabled: Bool = true, log: (String) -> Void = { _ in }) throws -> SessionSigner {
        let signer = SessionSigner(enabled: enabled), dir = try directory()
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
        let key = try signer(v) { lines.append($0) }
        XCTAssertEqual(lines.filter { $0.contains("created") }.count, 1)
        let route = SessionProofs.viewer(target, at: try directory(), signer: key) { lines.append($0) }
        var live = false
        let exchange = ProofExchange(route: route, h: Data(count: 32), viewer: v, host: h, localHost: false) { live }
        XCTAssertThrowsError(try exchange.make(.viewer))
        XCTAssertTrue(lines.last?.contains("time") == true)
        XCTAssertNotNil(key.key(for: v))
        live = true
        exchange.sign = { _, _, _ in throw WireError.closed }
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
            for enabled in [false, true] {
                let c = Client(mock, identity: viewer, store: first.store, isPad: level == "B", signer: enabled ? signer : SessionSigner(enabled: false))
                XCTAssertTrue(until(10) { c.frames > 0 }, "\(mock.log) \(c.log)")
                c.link.close()
                XCTAssertTrue(until(5) { c.log.contains { $0.hasPrefix("over:") } })
                let entry = try ViewerConfig.peerIdentity(for: x, at: c.store.url)
                if enabled { XCTAssertEqual(entry?.required, false) } else { XCTAssertNil(entry) }
            }
        }
    }

    func testPairingSnapshotAndDeadline() throws {
        let url = try directory().appendingPathComponent("viewer.json")
        func pair() throws {
            try ConfigFile.update(url, defaults: { ViewerConfig() }) {
                $0.pin(target, key: h, name: "", at: Date(timeIntervalSince1970: 123))
            }
        }
        let route = SessionProofs.viewer(target, at: url, signer: try signer(v), log: { _ in })
        let read = try XCTUnwrap(route.snapshot)
        XCTAssertThrowsError(try read(h))
        try pair()
        XCTAssertFalse(try read(v).paired)
        let before = try read(h)
        XCTAssertTrue(before.paired)
        XCTAssertNil(before.entry)
        let hash = Data(repeating: 19, count: 32)
        try pair() // even identical file contents must invalidate a checked proof
        XCTAssertFalse(try before.save(hash, { true }))
        let fresh = try read(h)
        try ConfigFile.withLock(url) { XCTAssertFalse(try fresh.save(hash, { true })) }
        var ticks = 0
        XCTAssertFalse(try fresh.save(hash) { ticks += 1; return ticks < 8 })
        XCTAssertNil(try read(h).entry)
        XCTAssertTrue(try fresh.save(hash, { true }))
        XCTAssertEqual(try read(h).entry?.mldsa65, hash)
    }

    func testWorkAndLearning() throws {
        let url = try directory().appendingPathComponent("viewer.json")
        try ConfigFile.update(url, defaults: { ViewerConfig() }) { $0.pin(target, key: h, name: "", at: Date()) }
        var work: [SessionProofs.Work] = [], lines: [String] = []
        var route = SessionProofs.viewer(target, at: url, signer: try signer(v)) { lines.append($0) }
        route.observe = { work.append($0) }
        let remote = SessionProofs.viewer(target, at: url, signer: try signer(h), log: { _ in })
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
        func check(_ frame: Data, _ expected: [SessionProofs.Work]) throws {
            work = []
            _ = try checker.receive(frame, from: sender)
            XCTAssertEqual(work, expected)
        }
        try check(bad, [.hash, .verify])
        try ConfigFile.withLock(url) { try check(frame, [.hash, .verify, .save]) }
        XCTAssertNil(try ViewerConfig.peerIdentity(for: h, at: url))
        XCTAssertTrue(lines.last?.contains("busy") == true)
        try check(frame, [.hash, .verify, .save])
        try check(frame, [.hash, .verify])
        bad[2] ^= 1
        try check(bad, [.hash])
        XCTAssertTrue(lines.last?.contains("changed") == true)
        XCTAssertEqual(try ViewerConfig.peerIdentity(for: h, at: url)?.mldsa65, hash)
        route.snapshot = { _ in throw IdentityKeys.Failure.damagedEntry }
        let damaged = ProofExchange(route: route, h: transcript, viewer: v, host: h, localHost: false) { true }
        XCTAssertEqual(try damaged.receive(frame, from: sender), hash)
        XCTAssertTrue(lines.last?.contains("cannot read") == true)
        route.snapshot = { _ in PeerSnapshot(paired: true, entry: nil) { _, _ in throw WireError.closed } }
        let failed = ProofExchange(route: route, h: transcript, viewer: v, host: h, localHost: false) { true }
        XCTAssertEqual(try failed.receive(frame, from: sender), hash)
        XCTAssertTrue(lines.last?.contains("could not save") == true)
    }

    #if DEBUG
    func testOrdinaryVectors() throws {
        struct Record: Decodable { let sender, record, plaintext: String, counter: UInt64, signed, context: String? }
        struct Vector: Decodable {
            let name, trial_ephemeral, offer, selection, msg1, msg2, msg3, msg3_payload, viewer_x, host_x, handshake_hash, c2s_key, s2c_key: String
            let revision: UInt16, host_flags, viewer_flags: UInt8, viewer_ephemeral, error: String?, records: [Record]
        }
        struct Suite: Decodable { let viewer_static, kem_seed: String, accepted, refused: [Vector] }
        let suite = try JSONDecoder().decode(Suite.self, from: Data(contentsOf: repository.appendingPathComponent("docs/identity-vectors.json")))
        func bytes(_ hex: String) throws -> Data { try XCTUnwrap(Data(hex: hex)) }
        let x = try Key(rawRepresentation: bytes(suite.viewer_static))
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
            var viewerHash = Data()
            for r in vector.records {
                let fromViewer = r.sender == "viewer", cipher = fromViewer ? send : recv
                let wire = try bytes(r.record)
                XCTAssertEqual(cipher.counter, r.counter)
                var reader = ByteReader(wire)
                let n = Int(try reader.u32())
                XCTAssertEqual(n, reader.remaining)
                let sender = fromViewer ? IdentityProof.Sender.viewer : .host(viewerHash: viewerHash)
                if both && r.counter == 0 {
                    do { try sender.checkLength(n) }
                    catch { XCTAssertTrue(vector.error?.hasPrefix("wrong length") == true, name); continue }
                }
                let frame = try cipher.open(wire.dropFirst(4))
                XCTAssertEqual(frame.hex, r.plaintext)
                if !both || r.counter != 0 {
                    if frame.first == 11 { XCTAssertThrowsError(try IdentityProof.checkOrder(frame)) }
                    else if fromViewer { _ = try ClientMessage.decode(frame) }
                    else { _ = try HostMessage.decode(frame) }
                } else if let refusal = try sender.refusal(frame) {
                    XCTAssertEqual(vector.error, "AuthResult \(refusal.rawValue)")
                } else {
                    let proof = try IdentityProof(frame)
                    if fromViewer { viewerHash = proof.hash }
                    let bad = vector.error == "bad signature" && (!fromViewer || vector.records.count == 1)
                    XCTAssertEqual(proof.valid(sender, transcript: transcript), !bad, name)
                    if !bad {
                        XCTAssertEqual(sender.content(transcript, hash: proof.hash, flags: proof.flags).hex, r.signed, name)
                        XCTAssertEqual(String(decoding: sender.context, as: UTF8.self), r.context, name)
                    }
                }
            }
        }
    }
    #endif
}

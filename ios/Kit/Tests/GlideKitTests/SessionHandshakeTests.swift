import CryptoKit
import Foundation
import XCTest
@testable import GlideCore

final class SessionHandshakeTests: XCTestCase {
    private typealias G = GlideHandshake
    private typealias Identity = Curve25519.KeyAgreement.PrivateKey

    #if DEBUG
    /// Replay the Python transcript using the same fixed X25519 inputs and KEM seed.
    /// Decapsulate the captured ciphertext with the real provider, without overriding its RNG.
    func testSharedXXhfsTranscript() throws {
        let url = repository.appendingPathComponent("docs/xxhfs-vectors.json")
        let vector = try XCTUnwrap(try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        func bytes(_ field: String) throws -> Data {
            let value = try XCTUnwrap(vector[field] as? String)
            return try XCTUnwrap(Data(hex: value))
        }
        func key(_ field: String) throws -> Identity { try Identity(rawRepresentation: bytes(field)) }
        let viewerKey = try key("viewer_static")
        let viewer = try G.Viewer(identity: viewerKey, name: XCTUnwrap(vector["viewer_name"] as? String),
                                  ephemeral: key("trial_ephemeral"), nonce: bytes("viewer_nonce"))
        let offer = viewer.firstFlight()
        XCTAssertEqual(offer, try bytes("offer"))
        let host = try G.Host(identity: key("host_static"), preamble: offer.prefix(24), msg1: offer.dropFirst(26),
                              ephemeral: key("host_ephemeral"), nonce: bytes("host_nonce"))
        let selection = try XCTUnwrap(host.selection)
        XCTAssertEqual(selection, try bytes("host_preamble"))
        XCTAssertEqual(offer + selection, try bytes("prologue"))
        XCTAssertEqual(Noise.hybridName, Data(try XCTUnwrap(vector["protocol"] as? String).utf8))
        let kem = try GlideMLKEM768.PrivateKey(testSeed: bytes("kem_seed"))
        XCTAssertEqual(kem.publicKey, try bytes("kem_public_key"))
        XCTAssertEqual(try kem.decapsulate(bytes("kem_ciphertext")), try bytes("kem_shared_secret"))

        let hs = try Noise.HandshakeXX(initiator: true, s: viewerKey, prologue: offer + selection, ephemeral: key("viewer_ephemeral"), hybrid: true)
        hs.setTestKey(kem)
        XCTAssertEqual(try hs.writeMessage(), try bytes("msg1"))
        let payload = try hs.readMessage(bytes("msg2"))
        XCTAssertEqual(payload, try bytes("msg2_payload"))
        XCTAssertEqual(hs.rs, try bytes("host_static_pub"))
        let info = try G.HostInfo.decode(payload)
        XCTAssertEqual(info.version, 3)
        XCTAssertEqual(info.commitment, G.commitment(host.nonce))
        let third = G.ViewerInfo(flags: G.viewerFlagPairRequest, nonce: viewer.nonce, name: try XCTUnwrap(vector["viewer_name"] as? String))
        XCTAssertEqual(third.encoded, try bytes("msg3_payload"))
        XCTAssertEqual(try hs.writeMessage(third.encoded), try bytes("msg3"))
        XCTAssertEqual(hs.handshakeHash, try bytes("handshake_hash"))
        let sas = G.sasCode(handshakeHash: hs.handshakeHash, viewerNonce: viewer.nonce, hostNonce: host.nonce)
        XCTAssertEqual(G.sasText(sas), vector["sas"] as? String)
        let split = try hs.split()
        XCTAssertEqual(split.send.key, try bytes("c2s_key"))
        XCTAssertEqual(split.recv.key, try bytes("s2c_key"))
        let send = RecordCipher(key: SymmetricKey(data: try XCTUnwrap(split.send.key)))
        let receive = RecordCipher(key: SymmetricKey(data: try XCTUnwrap(split.recv.key)))
        let records = try XCTUnwrap(vector["records"] as? [[String: String]])
        XCTAssertEqual(records.count, 5)
        for record in records {
            let plain = try XCTUnwrap(Data(hex: XCTUnwrap(record["plaintext"])))
            let wire = try XCTUnwrap(Data(hex: XCTUnwrap(record["record"])))
            if record["dir"] == "c2s" { XCTAssertEqual(send.seal(plain), wire) }
            else { XCTAssertEqual(try receive.open(wire.dropFirst(4)), plain) }
        }
    }
    #endif

    func testAuthenticatedVersionMustMatchSelection() throws {
        for version: UInt16 in [2, 3] {
            let viewer = G.Viewer(identity: Identity(), name: "test")
            let offer = viewer.firstFlight(), selection = G.hostPreamble(version: version, status: 0)
            let first = try viewer.readSelection(selection)
            let prologue = version == 3 ? offer + selection : Data(offer.prefix(24))
            let host = Noise.HandshakeXX(initiator: false, s: Identity(), prologue: prologue, hybrid: version == 3)
            _ = try host.readMessage(first.map { Data($0.dropFirst(2)) } ?? Data(offer.suffix(32)))
            let wrong = G.HostInfo(version: version == 3 ? 2 : 3, flags: 0, commitment: Data(count: 32))
            let second = try host.writeMessage(wrong.encoded)
            XCTAssertThrowsError(try viewer.readMsg2(second, preambleVersion: version)) {
                XCTAssertEqual($0 as? G.HandshakeError, .versionMismatch)
            }
            XCTAssertNil(viewer.host)
            XCTAssertThrowsError(try viewer.writeMsg3(flags: 0))
            XCTAssertThrowsError(try viewer.finish())
        }
    }

    func testOnlyTheTwoHybridFramesExceedTheLimit() throws {
        for (rule, size) in [(G.FrameSize.trial, 32), (.hybridFirst, 1216), (.second(3), 1235)] {
            XCTAssertEqual(try rule.encode(Data(count: size)).count, size + 2)
            for n in [size - 1, size + 1] {
                XCTAssertThrowsError(try rule.check(n))
                XCTAssertThrowsError(try rule.encode(Data(count: n)))
            }
        }
        for rule in [G.FrameSize.ordinary, .second(2), .second(1)] {
            XCTAssertNoThrow(try rule.check(1024))
            XCTAssertThrowsError(try rule.check(1025))
            XCTAssertThrowsError(try rule.check(1235))
        }
    }

    func testRangeAndRefusalRules() throws {
        func host(_ max: UInt16, _ min: UInt16) throws -> G.Host {
            var p = ByteWriter()
            p.bytes(G.magic); p.u16(max); p.u16(min); p.bytes(Data(repeating: 9, count: 16))
            return try G.Host(identity: Identity(), preamble: p.data, msg1: Identity().publicKey.rawRepresentation)
        }
        XCTAssertEqual(try host(4, 2).version, 3)
        XCTAssertEqual(try host(4, 3).version, 3)
        XCTAssertEqual(try host(2, 1).version, 2)
        for (mx, mn): (UInt16, UInt16) in [(2, 3), (3, 0)] {
            XCTAssertThrowsError(try host(mx, mn)) { XCTAssertEqual($0 as? G.HandshakeError, .malformed("version range")) }
        }
        XCTAssertThrowsError(try host(4, 4)) { XCTAssertEqual($0 as? G.HandshakeError, .status(version: 3, status: 1)) }
        XCTAssertEqual(G.hostPreamble(status: 1).hex, "474c443203000100")
        XCTAssertEqual(G.v1Rejection().prefix(6).hex, "474c44310200")
        for status: UInt16 in [1, 2, 3, 99] {
            let v = G.Viewer(identity: Identity(), name: "")
            XCTAssertThrowsError(try v.readSelection(G.hostPreamble(version: 65535, status: status))) {
                guard case G.HandshakeError.status(_, let received) = $0 else { return XCTFail("lost refusal status") }
                XCTAssertEqual(received, status)
            }
            XCTAssertThrowsError(try v.readSelection(G.hostPreamble(version: 2, status: 0)))
        }
    }

    func testNonzeroReservedBytesAreBoundInBothPatterns() throws {
        for suite in [G.Suite.session, .legacySession] {
            let viewer = G.Viewer(identity: Identity(), name: "")
            var offer = viewer.firstFlight()
            offer[23] = 7
            let host = try G.Host(suite, identity: Identity(), preamble: offer.prefix(24), msg1: offer.dropFirst(26))
            let selection = host.selection ?? G.hostPreamble(version: 2, status: 0)
            if let first = try viewer.readSelection(selection) { try host.readHybridMsg1(first.dropFirst(2)) }
            let second = try host.writeMsg2(flags: 0)
            let message = second.dropFirst(host.version == 3 ? 2 : 10)
            XCTAssertThrowsError(try viewer.readMsg2(message, preambleVersion: host.version)) {
                XCTAssertEqual($0 as? G.HandshakeError, .noise(.decrypt))
            }
        }
    }
}

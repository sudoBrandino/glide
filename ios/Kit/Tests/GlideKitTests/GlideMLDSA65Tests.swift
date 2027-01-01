import CryptoKit
import Foundation
import XCTest
@testable import GlideCore

final class GlideMLDSA65Tests: XCTestCase {

    private func fixture<T: Decodable>(_ name: String) throws -> T {
        let dir = URL(fileURLWithPath: #filePath).resolvingSymlinksInPath().deletingLastPathComponent()
        let file = dir.appendingPathComponent("../../../../docs/\(name).json")
        return try JSONDecoder().decode(T.self, from: Data(contentsOf: file))
    }

    // Public test data only. Check erasure without printing the input on failure.
    private func load(_ hex: String) throws -> GlideMLDSA65 {
        var bytes = try XCTUnwrap(Data(hex: hex))
        defer { XCTAssertTrue(bytes.allSatisfy { $0 == 0 }) }
        return try bytes.withUnsafeMutableBytes { try GlideMLDSA65(consuming: $0) }
    }

    func testFreshAndLoaded() throws {
        let seed = String(repeating: "2a", count: 32)
        let loaded = try load(seed)
        XCTAssertEqual(loaded.publicKey, try load(seed).publicKey)
        let msg = Data(repeating: 1, count: 161), ctx = Data("glide identity v1 viewer".utf8)
        for key in [try GlideMLDSA65(), loaded] {
            let sig = try key.sign(msg, context: ctx)
            XCTAssertNotEqual(sig, try key.sign(msg, context: ctx))
            XCTAssertTrue(GlideMLDSA65.verify(publicKey: key.publicKey, message: msg, context: ctx, signature: sig))
            XCTAssertFalse(GlideMLDSA65.verify(publicKey: key.publicKey, message: msg, context: ctx.dropLast(), signature: sig))
            XCTAssertThrowsError(try key.sign(msg, context: Data(count: 256)))
            XCTAssertThrowsError(try key.sign(msg, context: msg.dropFirst()))
        }
        for n in [0, 31, 33] {
            XCTAssertThrowsError(try load(String(repeating: "2a", count: n)))
        }
    }

    #if !os(Linux)
    func testCryptoKit() throws {
        guard #available(macOS 26, iOS 26, *) else { throw XCTSkip("Needs CryptoKit ML-DSA-65") }
        let seed = Data(repeating: 42, count: 32)
        let key = try load(seed.hex)
        let apple = try MLDSA65.PrivateKey(seedRepresentation: seed, publicKey: nil)
        XCTAssertEqual(apple.publicKey.rawRepresentation, key.publicKey)
        let msg = Data(repeating: 1, count: 161), ctx = Data("glide identity v1 host".utf8)
        let sig = try key.sign(msg, context: ctx)
        XCTAssertTrue(apple.publicKey.isValidSignature(sig, for: msg, context: ctx))
        XCTAssertTrue(GlideMLDSA65.verify(publicKey: key.publicKey, message: msg, context: ctx,
                                 signature: try apple.signature(for: msg, context: ctx)))
    }
    #endif

    func testWycheproof() throws {
        struct Test: Decodable { let tcId: Int, msg, ctx: String?, sig, result: String }
        struct Group: Decodable { let publicKey, privateSeed: String?, tests: [Test] }
        struct Suite: Decodable { let testGroups: [Group] }
        let verify: Suite = try fixture("mldsa65-wycheproof")
        let sign: Suite = try fixture("mldsa65-sign-wycheproof")
        var checked = 0, signed = 0
        for group in verify.testGroups + sign.testGroups {
            for test in group.tests {
                // The C tests also cover internal cases that only supply mu.
                guard let message = test.msg else { continue }
                let msg = try XCTUnwrap(Data(hex: message)), context = try XCTUnwrap(Data(hex: test.ctx ?? ""))
                if let seed = group.privateSeed {
                    signed += 1
                    if test.result == "invalid" {
                        XCTAssertThrowsError(try load(seed).sign(msg, context: context))
                        continue
                    }
                    let key = try load(seed)
                    XCTAssertEqual(key.publicKey.hex, group.publicKey)
                    let signature = try key.sign(msg, context: context)
                    XCTAssertTrue(GlideMLDSA65.verify(publicKey: key.publicKey, message: msg, context: context, signature: signature))
                } else {
                    checked += 1
                    let pk = try XCTUnwrap(Data(hex: group.publicKey ?? ""))
                    let sig = try XCTUnwrap(Data(hex: test.sig))
                    XCTAssertEqual(GlideMLDSA65.verify(publicKey: pk, message: msg, context: context, signature: sig),
                                   test.result == "valid", "Wycheproof \(test.tcId)")
                }
            }
        }
        XCTAssertEqual(checked, 210)
        XCTAssertEqual(signed, 88)
    }

    func testIdentityVectors() throws {
        struct Record: Decodable { let sender, plaintext: String, signed: String? }
        struct Case: Decodable {
            let name, handshake_hash, viewer_x, host_x: String
            let error: String?, records: [Record]
        }
        struct Suite: Decodable { let viewer_m_seed, host_m_seed: String, accepted, refused: [Case] }
        let suite: Suite = try fixture("identity-vectors")
        let errors = ["bad signature", "wrong length for proof", "wrong length for proof or refusal"]
        var valid = 0, invalid = 0
        for item in suite.accepted + suite.refused.filter({ errors.contains($0.error ?? "") }) {
            var viewer = Data(count: 32)
            for (i, record) in item.records.enumerated() where record.signed != nil {
                let frame = try XCTUnwrap(Data(hex: record.plaintext))
                let key = frame[2..<1954], sig = frame.dropFirst(1954)
                let host = record.sender == "host"
                let own = Data(SHA256.hash(data: key))
                if !host { viewer = own }
                // Use this handshake and the expected role even for a replay or reflection.
                var msg = try XCTUnwrap(Data(hex: item.handshake_hash + item.viewer_x + item.host_x))
                msg += viewer
                msg += host ? own : Data(count: 32)
                msg.append(frame[1])
                let ctx = Data("glide identity v1 \(record.sender)".utf8)
                let bad = item.error != nil && i == item.records.count - 1
                XCTAssertEqual(GlideMLDSA65.verify(publicKey: key, message: msg, context: ctx, signature: sig), !bad, item.name)
                if item.error == nil {
                    XCTAssertEqual(msg.hex, record.signed)
                    XCTAssertEqual(try load(host ? suite.host_m_seed : suite.viewer_m_seed).publicKey, key)
                    valid += 1
                } else if bad {
                    invalid += 1
                }
            }
        }
        XCTAssertEqual(valid, 24)
        XCTAssertEqual(invalid, 11)
    }
}

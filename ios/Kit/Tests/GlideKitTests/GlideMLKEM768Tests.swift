import Foundation
import XCTest
@testable import GlideCore

final class GlideMLKEM768Tests: XCTestCase {
    private typealias KEM = GlideMLKEM768

    #if DEBUG
    func testNISTKeyGeneration() throws {
        // NIST ACVP ML-KEM-keyGen-FIPS203, group 2, case 26. Shared with Rust and Python.
        struct Vector: Decodable { let d, z, ek: String }
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../../docs/mlkem768-vectors.json")
        let vector = try JSONDecoder().decode(Vector.self, from: Data(contentsOf: url))
        let seed = try XCTUnwrap(Data(hex: vector.d + vector.z))
        let key = try KEM.PrivateKey(testSeed: seed)
        XCTAssertEqual(key.publicKey.hex, vector.ek)
        XCTAssertThrowsError(try KEM.PrivateKey(testSeed: seed.dropFirst()))
        XCTAssertThrowsError(try KEM.PrivateKey(testSeed: seed + Data([0])))
    }
    #endif

    func testFreshKeysAndEncapsulations() throws {
        let key = try KEM.PrivateKey()
        XCTAssertEqual(key.publicKey.count, 1184)
        XCTAssertNotEqual(key.publicKey, try KEM.PrivateKey().publicKey)

        // Wire parsing may yield Data slices with nonzero startIndex.
        let publicKey = (Data([0]) + key.publicKey).dropFirst()
        let first = try KEM.encapsulate(publicKey)
        let second = try KEM.encapsulate(publicKey)
        XCTAssertEqual(first.ciphertext.count, 1088)
        XCTAssertEqual(first.sharedSecret.count, 32)
        XCTAssertNotEqual(first.ciphertext, second.ciphertext)
        XCTAssertTrue(first.sharedSecret != second.sharedSecret)
        let ciphertext = (Data([0]) + first.ciphertext).dropFirst()
        XCTAssertTrue(try key.decapsulate(ciphertext) == first.sharedSecret)
    }

    func testLengthsAndNoncanonicalPublicKey() throws {
        let key = try KEM.PrivateKey()
        let valid = try KEM.encapsulate(key.publicKey)
        for bytes in [Data(), key.publicKey.dropLast(), key.publicKey + Data([0])] {
            XCTAssertThrowsError(try KEM.encapsulate(bytes))
        }
        for bytes in [Data(), valid.ciphertext.dropLast(), valid.ciphertext + Data([0])] {
            XCTAssertThrowsError(try key.decapsulate(bytes))
        }

        // The first 12-bit coefficient is outside the canonical range.
        var invalid = key.publicKey
        invalid[0] = 0xff
        invalid[1] = 0xff
        XCTAssertThrowsError(try KEM.encapsulate(invalid))
    }

    func testImplicitRejection() throws {
        let key = try KEM.PrivateKey()
        let result = try KEM.encapsulate(key.publicKey)
        var changed = result.ciphertext
        changed[0] ^= 1
        let rejected = try key.decapsulate(changed)
        XCTAssertEqual(rejected.count, 32)
        XCTAssertTrue(rejected != result.sharedSecret)
        XCTAssertTrue(try KEM.PrivateKey().decapsulate(result.ciphertext) != result.sharedSecret)
    }
}

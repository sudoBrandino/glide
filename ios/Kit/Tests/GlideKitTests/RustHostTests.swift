#if os(Linux)
import CryptoKit
import Foundation
import XCTest
@testable import GlideCore
@testable import GlideKit

final class RustHostTests: XCTestCase {
    private struct Host: TestHost {
        let port: UInt16
        let folder: URL
    }

    func testLearnsOnce() throws {
        guard let binary = ProcessInfo.processInfo.environment["GLIDE_INTEROP_HOST"] else {
            throw XCTSkip("Requires the Rust library test executable")
        }
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try ViewerPaths.ensureDirectory(dir)
        defer { try? FileManager.default.removeItem(at: dir) }
        func file(_ name: String) -> URL { dir.appendingPathComponent(name) }

        let process = Process()
        process.executableURL = URL(fileURLWithPath: binary)
        process.arguments = ["--ignored", "--exact", "host::auth::tests::proofs::glidekit_host", "--nocapture"]
        process.environment = ["GLIDE_INTEROP_DIR": dir.path]
        try process.run()
        defer {
            if process.isRunning { process.terminate() }
            process.waitUntilExit()
        }
        XCTAssertTrue(until(10) { !process.isRunning || FileManager.default.fileExists(atPath: file("port").path) })
        let port = try XCTUnwrap(UInt16(String(contentsOf: file("port"), encoding: .utf8)))
        let host = Host(port: port, folder: dir)
        let hostX = try Data(contentsOf: file("host.x"))
        let expected = try Data(SHA256.hash(data: Data(contentsOf: file("host.pub"))))
        let viewer = Curve25519.KeyAgreement.PrivateKey()
        let x = viewer.publicKey.rawRepresentation
        try x.write(to: file("viewer.x"))
        let store = ComputerStore(directory: file("viewer"))
        let lock = NSLock()
        var work: [SessionProofs.Work] = []
        let signer = SessionSigner(enabled: SessionSigner.viewer.enabled, observe: { step in
            lock.withLock { work.append(step) }
        }) { try $0.sign($1, context: $2) }
        signer.prepare(x: x, new: true, log: { XCTFail($0) }) {
            let own = try OwnSigningKey.file(beside: file("viewer-key"), role: .viewer, xPublic: x)
            try own.publicKey.write(to: file("viewer.pub"))
            return own
        }

        for i in 0..<3 {
            let client = Client(host, identity: viewer, store: store, signer: signer)
            defer { client.link.close() }
            if i == 0 {
                XCTAssertTrue(until(10) { client.state.pairing != nil && FileManager.default.fileExists(atPath: file("code").path) })
                let prompt = try XCTUnwrap(client.state.pairing)
                let code = try String(contentsOf: file("code"), encoding: .utf8)
                guard code == prompt.code else { return XCTFail("Pairing codes differed") }
                client.link.confirmPairing(true, for: prompt)
            }
            // Only a Pong supplies an RTT. The test host sends no pictures.
            guard until(10, { client.stats?.rttMs != nil }) else { return XCTFail("No Pong in session \(i)") }
            XCTAssertEqual(try client.store.load().pinnedKey(for: client.target), hostX)
            let entry = try ViewerConfig.peerIdentity(for: hostX, at: store.url)
            if i == 0 {
                XCTAssertNil(entry)
            } else {
                XCTAssertEqual(entry?.mldsa65, expected)
                XCTAssertEqual(entry?.required, false)
            }
            let steps: [SessionProofs.Work] = [.signAndSelfCheck, .hash, .verify]
            XCTAssertEqual(lock.withLock { work }, i == 0 ? [] : i == 1 ? steps + [.save] : steps)
            lock.withLock { work.removeAll() }
            client.link.close()
            XCTAssertTrue(until(5) { client.log.contains { $0.hasPrefix("over:") } })
        }
        guard until(5, { !process.isRunning }) else { return XCTFail("Rust host did not finish") }
        XCTAssertEqual(process.terminationStatus, 0)
        print("GlideKit completed three sessions with the Rust host")
    }
}
#endif

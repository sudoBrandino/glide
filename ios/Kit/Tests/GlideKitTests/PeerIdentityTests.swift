import Foundation
import GlideKit
import XCTest
@testable import GlideCore

final class PeerIdentityTests: XCTestCase {
    private let key = Data(repeating: 0xab, count: 32)
    private let publicKey = Data(repeating: 7, count: 1952)
    private let hash = "bb889e3fb14f854198b8acc271869c0e3b5a9a35f9c316abcbadc069a4f3378f"
    private let a = SavedConnection(id: "a", name: "Desk", address: "desk.local:7420")
    private let b = SavedConnection(id: "b", name: "Desk 2", address: "192.168.1.50:7420")

    private func paired() throws -> ComputerStore {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let store = ComputerStore(directory: dir)
        XCTAssertNil(store.update { c in
            c.connections = [a, b]
            c.pin(a.target!, key: key, name: a.name, at: Date())
        })
        return store
    }

    private func object(_ url: URL) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    func testLearnsOnceWithoutWaiting() throws {
        let store = try paired()
        let url = store.url
        func learn(_ m: Data) throws -> Bool { try ViewerConfig.tryLearnIdentity(for: key, publicKey: m, at: url) }
        XCTAssertNil(try object(url)["identityKeys"])
        try ConfigFile.withLock(url) { XCTAssertFalse(try learn(publicKey)) }
        let fd = open(url.path + ".lock", O_RDWR)
        XCTAssertGreaterThanOrEqual(fd, 0)
        XCTAssertEqual(flock(fd, LOCK_EX), 0)
        XCTAssertFalse(try learn(publicKey))
        close(fd)
        XCTAssertFalse(try learn(publicKey.dropLast()))
        XCTAssertTrue(try learn(publicKey))
        XCTAssertFalse(try learn(Data(count: 1952)))
        let learned = try XCTUnwrap(ViewerConfig.peerIdentity(for: key, at: url))
        XCTAssertEqual(learned.mldsa65.hex, hash)
        XCTAssertFalse(learned.required)
        XCTAssertNil(store.update { $0.pin(a.target!, key: key, name: a.name, at: Date()) })
        XCTAssertNil(try ViewerConfig.peerIdentity(for: key, at: url))
        XCTAssertTrue(try learn(publicKey))
        XCTAssertNil(store.update { $0.setIPadDisplay(.whole, for: key); $0.removeIdentity(for: key) })
        XCTAssertNil(try object(url)["identityKeys"])
        XCTAssertEqual(try store.load().pinnedHosts[a.target!.pinKey]?.ipadDisplay, .whole)
    }

    func testLastAddressAndFutureFields() throws {
        let store = try paired()
        var json = try object(store.url)
        let orphan = Data(repeating: 2, count: 32)
        let entry: [String: Any] = ["mldsa65": hash, "required": true, "future": [NSNull(), ["n": 15]]]
        let x = key.hex.uppercased()
        json["identityKeys"] = [x: entry, orphan.hex: entry]
        json["later"] = 17
        try JSONSerialization.data(withJSONObject: json).write(to: store.url)
        XCTAssertNil(try ViewerConfig.peerIdentity(for: orphan, at: store.url))
        XCTAssertFalse(try ViewerConfig.tryLearnIdentity(for: key, publicKey: publicKey, at: store.url))
        XCTAssertNil(store.update { $0.recognize(b.target!, key: key) })
        XCTAssertNil(store.remove(id: a.id))
        XCTAssertTrue(try XCTUnwrap(ViewerConfig.peerIdentity(for: key, at: store.url)).required)
        let saved = try object(store.url)
        XCTAssertEqual(saved["identityKeys"] as? NSDictionary, [x: entry] as NSDictionary)
        XCTAssertEqual(saved["later"] as? Int, 17)
        XCTAssertNil(store.remove(id: b.id))
        XCTAssertNil(try object(store.url)["identityKeys"])
        XCTAssertFalse(try ViewerConfig.tryLearnIdentity(for: key, publicKey: publicKey, at: store.url))
    }

    #if os(Linux)
    // The Linux XCTest runner accepts the name of a single test as an argument.
    func testConcurrentProcesses() throws {
        let variable = "GLIDE_IDENTITY_TEST_FOLDER"
        if let path = ProcessInfo.processInfo.environment[variable] {
            let store = ComputerStore(directory: URL(fileURLWithPath: path))
            for _ in 0..<1000 {
                if try ViewerConfig.tryLearnIdentity(for: key, publicKey: publicKey, at: store.url) { return }
                Thread.sleep(forTimeInterval: 0.002)
            }
            return XCTFail("no session could learn the key")
        }
        let store = try paired()
        let child = Process()
        child.executableURL = URL(fileURLWithPath: CommandLine.arguments[0])
        child.arguments = ["GlideKitTests.PeerIdentityTests/testConcurrentProcesses"]
        child.environment = ProcessInfo.processInfo.environment.merging([variable: store.url.deletingLastPathComponent().path]) { _, new in new }
        try child.run()
        for i in 0..<25 {
            XCTAssertNil(store.update { $0.startFullScreen = i.isMultiple(of: 2) })
            Thread.sleep(forTimeInterval: 0.002)
        }
        child.waitUntilExit()
        XCTAssertEqual(child.terminationStatus, 0)
        XCTAssertTrue(try store.load().startFullScreen)
        XCTAssertEqual(try ViewerConfig.peerIdentity(for: key, at: store.url)?.mldsa65.hex, hash)
    }
    #endif

    func testDamagedEntryIsAnErrorAndIsNotRewritten() throws {
        let store = try paired()
        var json = try object(store.url)
        let valid: [String: Any] = ["mldsa65": hash, "required": true]
        let bad: [Any] = [
            NSNull(), [], ["short": valid], [key.hex: NSNull()],
            [key.hex: ["mldsa65": hash]], [key.hex: ["mldsa65": hash, "required": 1]],
            [key.hex: ["mldsa65": String(repeating: "z", count: 64), "required": false]],
            [key.hex: valid, key.hex.uppercased(): valid],
        ]
        for map in bad {
            json["identityKeys"] = map
            let bytes = try JSONSerialization.data(withJSONObject: json)
            try bytes.write(to: store.url)
            XCTAssertThrowsError(try ViewerConfig.peerIdentity(for: key, at: store.url))
            XCTAssertThrowsError(try ViewerConfig.tryLearnIdentity(for: key, publicKey: publicKey, at: store.url))
            XCTAssertNotNil(store.update { $0.startFullScreen = true })
            XCTAssertEqual(try Data(contentsOf: store.url), bytes)
        }
    }
}

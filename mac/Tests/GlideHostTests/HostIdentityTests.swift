import Foundation
import Testing
@testable import GlideCore

@Suite struct HostIdentityTests {
    // Other suites can hold ConfigFile's process-wide lock, even on different
    // files. Give a paired peer another session if this attempt was skipped.
    private func learnPaired(_ key: Data, publicKey: Data, at url: URL) throws -> Bool {
        for _ in 0..<500 {
            if try HostConfig.tryLearnIdentity(for: key, publicKey: publicKey, at: url) { return true }
            Thread.sleep(forTimeInterval: 0.002)
        }
        return false
    }

    @Test func pairingAndUnpairing() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let url = dir.appendingPathComponent("host.json")
        let key = Data(repeating: 0xab, count: 32), m = Data(repeating: 7, count: 1952)
        let date = Date(timeIntervalSince1970: 1)
        func pair() throws {
            try ConfigFile.update(url, defaults: { HostConfig() }) { $0.pairViewer(name: "Studio", key: key, at: date) }
        }
        try pair()
        #expect(try !String(contentsOf: url, encoding: .utf8).contains("identityKeys"))
        #expect(try learnPaired(key, publicKey: m, at: url))
        try ConfigFile.update(url, defaults: { HostConfig() }) { $0 = $0.resettingPreferences() }
        #expect(try HostConfig.peerIdentity(for: key, at: url)?.required == false)
        try pair()
        #expect(try HostConfig.peerIdentity(for: key, at: url) == nil)
        #expect(try learnPaired(key, publicKey: m, at: url))
        try ConfigFile.update(url, defaults: { HostConfig() }) { $0.pairedViewers = [] }
        #expect(try !HostConfig.tryLearnIdentity(for: key, publicKey: m, at: url))
        #expect(try !String(contentsOf: url, encoding: .utf8).contains("identityKeys"))
        try Data(#"{"identityKeys":null}"#.utf8).write(to: url)
        #expect(throws: ConfigFile.Failure.self) { try HostConfig.peerIdentity(for: key, at: url) }
    }

    @Test func damageDoesNotPreventRevokingOrPairing() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let url = dir.appendingPathComponent("host.json")
        let key = Data(repeating: 0xab, count: 32), other = Data(repeating: 0xcd, count: 32)
        let m = Data(repeating: 7, count: 1952)
        func update(_ change: (inout HostConfig) -> Void) throws {
            try ConfigFile.update(url, defaults: { HostConfig() }, change)
        }
        try update {
            $0.pairViewer(name: "Studio", key: key, at: Date())
            $0.pairViewer(name: "Desk", key: other, at: Date())
        }
        var json = try #require(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        json["identityKeys"] = [key.hex: ["later": "unknown", "required": true]]
        try JSONSerialization.data(withJSONObject: json).write(to: url)
        #expect(throws: IdentityKeys.Failure.self) { try learnPaired(key, publicKey: m, at: url) }
        #expect(try learnPaired(other, publicKey: m, at: url))
        #expect(try HostConfig.peerIdentity(for: other, at: url)?.required == false)
        try update { $0.pairedViewers?.removeAll { $0.keyData == other } }
        try update { $0.pairViewer(name: "Desk", key: other, at: Date()) }
        #expect(try HostConfig.peerIdentity(for: other, at: url) == nil)
        #expect(throws: IdentityKeys.Failure.self) { try HostConfig.peerIdentity(for: key, at: url) }
        try update { $0.pairViewer(name: "Studio", key: key, at: Date()) }
        #expect(try HostConfig.peerIdentity(for: key, at: url) == nil)
    }
}

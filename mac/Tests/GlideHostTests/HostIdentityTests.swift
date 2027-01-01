import Foundation
import Testing
@testable import GlideCore

@Suite struct HostIdentityTests {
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
        func learn() throws -> Bool { try HostConfig.tryLearnIdentity(for: key, publicKey: m, at: url) }
        try pair()
        #expect(try !String(contentsOf: url, encoding: .utf8).contains("identityKeys"))
        #expect(try learn())
        try ConfigFile.update(url, defaults: { HostConfig() }) { $0 = $0.resettingPreferences() }
        #expect(try HostConfig.peerIdentity(for: key, at: url)?.required == false)
        try pair()
        #expect(try HostConfig.peerIdentity(for: key, at: url) == nil)
        #expect(try learn())
        try ConfigFile.update(url, defaults: { HostConfig() }) { $0.pairedViewers = [] }
        #expect(try !learn())
        #expect(try !String(contentsOf: url, encoding: .utf8).contains("identityKeys"))
        try Data(#"{"identityKeys":null}"#.utf8).write(to: url)
        #expect(throws: ConfigFile.Failure.self) { try HostConfig.peerIdentity(for: key, at: url) }
    }
}

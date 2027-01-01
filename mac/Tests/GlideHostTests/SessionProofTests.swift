import CryptoKit
import Foundation
import Network
import Testing
@testable import GlideCore
@testable import glide_host

extension SessionBusyTests {
    final class ProofPair {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let viewer = Curve25519.KeyAgreement.PrivateKey()
        let hostSigner = SessionSigner(enabled: true), viewerSigner = SessionSigner(enabled: true)
        let work = Locked<[SessionProofs.Work]>([])
        let log = Locked<[String]>([])
        var hostFile: URL { folder.appendingPathComponent("host.json") }
        var viewerFile: URL { folder.appendingPathComponent("viewer.json") }
        var x: Data { viewer.publicKey.rawRepresentation }

        init() throws {
            try ViewerPaths.ensureDirectory(folder)
            let config = HostConfig(pairedViewers: [PairedViewer(name: "viewer", key: x, paired: Date())])
            TrustStore.shared.load(config)
            try ConfigFile.write(config, to: hostFile)
            viewerSigner.prepare(x: x, new: true, log: { _ in }) {
                try OwnSigningKey.file(beside: viewerFile, role: .viewer, xPublic: x)
            }
        }

        func prepare(_ settings: inout HostSettings) {
            let key = settings.identity.publicKey.rawRepresentation
            hostSigner.prepare(x: key, new: true, log: { _ in }) {
                try OwnSigningKey.file(beside: hostFile, role: .host, xPublic: key)
            }
            settings.proofs = .ordinary(hostSigner, config: HostConfig.self, url: hostFile,
                                        paired: { $0.pairedKeys.contains($1) }, log: { [log] line in log.with { $0.append(line) } })
            settings.proofs.observe = { [work] step in work.with { $0.append(step) } }
        }

        func route(_ host: Host) throws -> SessionProofs {
            let target = ViewerTarget(host: "127.0.0.1", port: try #require(host.listener.port).rawValue)
            var config = ViewerConfig()
            config.pin(target, key: host.key.publicKey.rawRepresentation, name: "host", at: Date())
            try ConfigFile.write(config, to: viewerFile)
            return .viewer(target, at: viewerFile, signer: viewerSigner, log: { [log] line in log.with { $0.append(line) } })
        }

        deinit { try? FileManager.default.removeItem(at: folder) }
    }

    @Test func proofsPrecedeFilesRefusalAndLateBusy() throws {
        for origin in [Session.Origin.direct, .reverse, .away] {
            let pair = try ProofPair()
            let files = origin != .direct
            let host = try Host(settings: pair.prepare) { s in
                s.origin = origin
                s.protocolOnly = true
                s.foldersOn = { false }
                s.onAuthenticated = { if files { $0.runFiles() } else { $0.refuseBusy() } }
            }
            let route = try pair.route(host)
            let r = Self.runViewer(host, identity: pair.viewer, proofs: route, send: [files ? FilesOnly.filesHello : Self.hello])
            try #require(host.ended.wait(timeout: .now() + 10) == .success)
            #expect(pair.work.get == [.hash, .verify, .save, .signAndSelfCheck])
            #expect(pair.log.get.isEmpty)
            #expect(try HostConfig.peerIdentity(for: pair.x, at: pair.hostFile)?.required == false)
            #expect(try ViewerConfig.peerIdentity(for: host.key.publicKey.rawRepresentation, at: pair.viewerFile)?.required == false)
            if files {
                try #require(r.received.count == 3)
                guard case .serverHello(_, _, let config) = r.received[0],
                      config.width == 0, config.height == 0,
                      case .hostType(.mac) = r.received[1],
                      case .folder(.result(0, FileStatus.declined, _, 0)) = r.received[2] else {
                    Issue.record("expected files hello, host type, then FilesResult"); return
                }
            } else { #expect(Self.onlyAuthResult(r, .busy)) }
        }
    }

    @Test func missingPairingOnDiskOnlySkipsLearning() throws {
        let pair = try ProofPair()
        let host = try Host(settings: pair.prepare) { s in
            s.protocolOnly = true
            s.onAuthenticated = { $0.refuseBusy() }
        }
        let route = try pair.route(host)
        // Both parties still know the X key, but neither write reached disk.
        try ConfigFile.write(HostConfig(), to: pair.hostFile)
        try ConfigFile.write(ViewerConfig(), to: pair.viewerFile)
        let r = Self.runViewer(host, identity: pair.viewer, proofs: route, send: [Self.hello])
        #expect(Self.onlyAuthResult(r, .busy))
        #expect(pair.work.get == [.hash, .verify, .signAndSelfCheck])
        #expect(pair.log.get.filter { $0.contains("pairing missing") }.count == 2)
    }

    @Test func noProofWorkForEarlyRefusalOrManaged() throws {
        for kind in ["stranger", "busy", "managed"] {
            let pair = try ProofPair()
            if kind == "stranger" { TrustStore.shared.load(HostConfig()) }
            let host = try Host(settings: pair.prepare) { s in
                s.protocolOnly = true
                s.managedBusy = { kind == "busy" }
                if kind == "managed" { s.origin = .managed; s.relaySessionId = "test" }
            }
            let route = try pair.route(host)
            let r = Self.runViewer(host, identity: pair.viewer, proofs: route, send: [Self.hello])
            #expect(r.closed)
            #expect(pair.work.get.isEmpty)
            #expect(try HostConfig.peerIdentity(for: pair.x, at: pair.hostFile) == nil)
            if kind == "busy" { #expect(Self.onlyAuthResult(r, .busy)) }
            PairingController.shared.backoff.reset()
        }
    }
}

import CryptoKit
import Foundation
import GlideCore
import Network
import Testing
@testable import glide_host

extension SessionBusyTests {
    /// Connections that are only for files (PROTOCOL.md §15.1), with a real `Session` over loopback. Nothing here asks
    /// for a folder: `HostFileWindowTests` does that with folders of its own. (In this suite because both use the one
    /// trust store of the process.)
    @Suite(.serialized) struct FilesOnly {
        /// A viewer that says what it is told to.
        final class Viewer: @unchecked Sendable {
            let identity: Curve25519.KeyAgreement.PrivateKey
            private let got = Locked<[HostMessage]>([]), over = Locked<Date?>(nil), up = DispatchSemaphore(value: 0)
            private let channel: SecureChannel, conn: NWConnection

            /// `reads` false: it takes nothing from the network.
            init(_ host: Host, identity: Curve25519.KeyAgreement.PrivateKey = .init(), reads: Bool = true) {
                self.identity = identity
                let q = DispatchQueue(label: "test.files-only.viewer")
                conn = NWConnection(host: "127.0.0.1", port: host.listener.port!, using: SecureChannel.tcpParameters())
                channel = SecureChannel(connection: conn, queue: q)
                channel.onMessage = { [got] d in if let m = try? HostMessage.decode(d) { got.with { $0.append(m) } } }
                channel.onClose = { [over] _ in over.with { $0 = $0 ?? Date() } }
                conn.stateUpdateHandler = { [channel, up] st in
                    guard case .ready = st else { return }
                    channel.performHandshake(identity: identity, name: "calls itself something else", pinned: host.key.publicKey.rawRepresentation) { r in
                        if case .success = r, reads { channel.startReceiving() }
                        up.signal()
                    }
                }
                conn.start(queue: q)
                _ = up.wait(timeout: .now() + 10)
            }
            deinit { conn.cancel() }

            func say(_ m: ClientMessage) { channel.send(m.encoded) }
            func hangUp() { channel.close() }
            var heard: [HostMessage] { got.get }
            var closed: Date? { over.get }
        }

        static let filesHello = ClientMessage.filesHello(version: GlideHandshake.version, flags: 0, name: "files-test")

        /// A host whose sessions get a place at once, as from a `Server` with room.
        static func host(shows: Locked<Bool> = Locked(true), _ more: @escaping (Session) -> Void = { _ in }) throws -> Host {
            let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-files-only-\(UUID().uuidString)")
            return try Host(settings: { $0.files.downloadDir = dir }) { s in
                s.protocolOnly = true
                s.foldersOn = { shows.get }
                s.onAuthenticated = { if $0.filesOnly { $0.runFiles() } }
                more(s)
            }
        }

        static func until(_ what: String, _ seconds: TimeInterval = 10, _ f: () -> Bool) {
            let end = Date() + seconds
            while !f() { if Date() > end { Issue.record("never: \(what)"); return }; usleep(5_000) }
        }

        static func goodbye(_ v: Viewer) -> (UInt8, String)? {
            for case let .folder(.result(0, status, why, _)) in v.heard { return (status, why) }
            return nil
        }

        init() {
            setenv("GLIDE_HOST_CONFIG_DIR", FileManager.default.temporaryDirectory.appendingPathComponent("glide-host-tests-\(getpid())").path, 1)
            PairingController.shared.backoff.reset()
        }

        @Test func opensWithoutAScreen() throws {
            let host = try Self.host(), v = Self.paired(host)
            v.say(Self.filesHello)
            Self.until("FileCaps") { v.heard.contains { if case .file(.caps) = $0 { return true }; return false } }
            guard v.heard.count == 3, case let .serverHello(_, _, c) = v.heard[0], case .hostType(.mac) = v.heard[1], case let .file(.caps(flags, _, _)) = v.heard[2] else {
                Issue.record("\(v.heard)"); return
            }
            #expect(c.width == 0 && c.height == 0)
            #expect(flags == FileMessage.capsReceive | FileMessage.capsFolders | FileMessage.capsResume, "nothing of the clipboard, and no menu that sends")
            let s = try #require(host.sessions.get.first)
            Self.until("the sign") { HostStatus.shared.snapshot.filesOpen.contains { $0.id == s.id } }
            #expect(HostStatus.shared.snapshot.filesOpen.first { $0.id == s.id }?.name == "busy-test-viewer", "by the name it was paired with")
            #expect(HostStatus.shared.snapshot.viewer?.sessionId != s.id)
            v.say(.ping(clientTimeUs: 7))
            Self.until("Pong") { v.heard.contains { if case .pong(7, _) = $0 { return true }; return false } }
            #expect(!s.movesFiles)
            v.hangUp()
            #expect(host.ended.wait(timeout: .now() + 10) == .success)
            Self.until("the sign goes") { !HostStatus.shared.snapshot.filesOpen.contains { $0.id == s.id } }
        }

        static func paired(_ host: Host, reads: Bool = true) -> Viewer {
            let key = Curve25519.KeyAgreement.PrivateKey()
            SessionBusyTests.pair(key)
            return Viewer(host, identity: key, reads: reads)
        }

        @Test func turnedOff() throws {
            let host = try Self.host(shows: Locked(false)), v = Self.paired(host)
            v.say(Self.filesHello)
            Self.until("it says so") { Self.goodbye(v) != nil }
            #expect(Self.goodbye(v)?.0 == FileStatus.declined && Self.goodbye(v)?.1 == HostFileWindow.off)
            #expect(!v.heard.contains { if case .file = $0 { return true }; return false })
            #expect(host.ended.wait(timeout: .now() + 10) == .success)
        }

        /// The person here ends it. A viewer that reads nothing can't stay either.
        @Test(arguments: [true, false]) func endedHere(reads: Bool) throws {
            let host = try Self.host(), v = Self.paired(host, reads: reads)
            v.say(Self.filesHello)
            Self.until("it is open") { host.sessions.get.first.map { s in HostStatus.shared.snapshot.filesOpen.contains { $0.id == s.id } } ?? false }
            let s = try #require(host.sessions.get.first), from = Date()
            s.sayGoodbye(FileStatus.cancelled, "it was ended on that computer")
            // What it still sends counts for nothing.
            v.say(.ping(clientTimeUs: 9))
            #expect(host.ended.wait(timeout: .now() + 10) == .success)
            #expect(Date().timeIntervalSince(from) < 3)
            if reads { #expect(Self.goodbye(v)?.0 == FileStatus.cancelled) }
            #expect(!v.heard.contains { if case .pong(9, _) = $0 { return true }; return false })
        }

        /// Input, or anything else that isn't about files, ends it and does nothing.
        @Test(arguments: [ClientMessage.releaseAll, .requestKeyframe, .audioEnable(true), .stream(.open(stream: 1, display: 1, viewW: 800, viewH: 600)),
                          SessionBusyTests.hello, FilesOnly.filesHello] + FilesOnly.sound)
        func onlyFiles(_ m: ClientMessage) throws {
            let host = try Self.host(), v = Self.paired(host)
            v.say(Self.filesHello)
            v.say(m)
            v.say(.ping(clientTimeUs: 5))
            #expect(host.ended.wait(timeout: .now() + 10) == .success)
            #expect(!v.heard.contains { if case .pong(5, _) = $0 { return true }; return false })
            #expect(!v.heard.contains { switch $0 { case .sound, .audioConfig, .audioFrame: true; default: false } }, "no sound, and nothing about a microphone (§14)")
        }

        /// The codec of the sound, and a microphone: on, off, and what it hears.
        static let sound: [ClientMessage] = [
            .sound(.codec(AudioCodec.opus.rawValue)),
            .sound(.micConfig(AudioConfig(codec: .opus, sampleRate: 48_000, channels: 1, frameSamples: 960))),
            .sound(.micConfig(AudioConfig(codec: .off, sampleRate: 0, channels: 0, frameSamples: 0))),
            .sound(.micFrame(seq: 1, captureTimeUs: 1, data: Data([0xF8, 0xFF, 0xFE]))),
        ]

        /// The same door as for a session with the screen: a stranger, a managed session, and the relay.
        @Test func noOtherWayIn() throws {
            let entered = Locked(0)
            let closed = try Self.host { s in
                s.onAuthenticated = { _ in entered.with { $0 += 1 } }
                if s.id == 9002 { s.managedBusy = { true } }
                if s.id == 9003 { s.relaySessionId = "a managed session" }
            }
            let stranger = Viewer(closed)
            stranger.say(Self.filesHello)
            #expect(closed.ended.wait(timeout: .now() + 10) == .success)
            PairingController.shared.backoff.reset()  // that one was charged
            for _ in 0..<2 {
                let v = Self.paired(closed)
                v.say(Self.filesHello)
                #expect(closed.ended.wait(timeout: .now() + 10) == .success)
                #expect(!v.heard.contains { if case .serverHello = $0 { return true }; return false })
                PairingController.shared.backoff.reset()
            }
            #expect(entered.get == 0)
        }

        @Test func aSilentViewerIsLetGo() throws {
            let host = try Self.host { $0.filesReadTimeout = 0.5; $0.liveness.checkInterval = 0.1 }, v = Self.paired(host)
            v.say(Self.filesHello)
            #expect(host.ended.wait(timeout: .now() + 10) == .success)
        }
    }
}

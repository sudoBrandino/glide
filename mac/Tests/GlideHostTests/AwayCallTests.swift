import CryptoKit
import Darwin
import Foundation
@testable import GlideCore
import Network
import Testing
@testable import glide_host

// Beside the other suites that use the process's one trust store, so never at the same time.
extension SessionBusyTests {
    /// A whole call between two computers in this process (docs/design/AWAY.md): the real host agent, call,
    /// tunnel, and the Mac's own sockets, with a small meeting point in memory. With the real server:
    /// windows/src/away/end_to_end.rs.
    @Suite(.serialized) struct AwayCallTests {
        @Test func onlyAUsableReplyFromTheAskedServerFinishesASocket() {
            let server = AwayAddress(ip: "9.9.9.9", port: 3478)!, other = AwayAddress(ip: "9.9.9.9", port: 3479)!
            let v6 = AwayAddress(ip: "2606:4700::1", port: 3478)!
            func id(_ n: UInt8) -> Data { Data(repeating: n, count: 12) }
            func reply(_ n: UInt8, _ first: UInt8) -> Data {
                Data([1, 1, 0, 12, 0x21, 0x12, 0xa4, 0x42]) + id(n) + Data([0, 1, 0, 8, 0, 1, 0xc3, 0x50, first, 0, 0, 8])
            }
            var pending = [server: id(1), other: id(2), v6: id(3)]
            func accept(_ d: Data, _ from: AwayAddress) -> AwayAddress? { AwayStun.answer(d, from: from, pending: &pending) }
            #expect(accept(reply(1, 10), other) == nil)
            #expect(accept(reply(2, 10), server) == nil)
            #expect(accept(reply(1, 127), server) == nil)
            #expect(accept(reply(3, 10), v6) == nil)
            #expect(pending.count == 3)
            #expect(accept(reply(2, 10), other) == AwayAddress(ip: "10.0.0.8", port: 50000))
            #expect(accept(reply(1, 11), server) == nil)
            #expect(pending == [v6: id(3)])
        }

        /// Every socket is on 127.0.0.1 only, so macOS's firewall has nothing to ask.
        @Test func throughTheServer() throws {
            AwayUdp.onlyLoopback = true
            defer { AwayUdp.onlyLoopback = false }
            try call(directly: false)
        }

        /// With ports on this Mac's own address.
        @Test(.enabled(if: VideoSocket.hasNetwork)) func directly() throws { try call(directly: true) }

        @Test func datagramsOnLoopback() throws {
            let queue = DispatchQueue(label: "test.away.udp"), got = DispatchSemaphore(value: 0)
            nonisolated(unsafe) var all: [(AwayAddress, Data)] = []
            let b = try #require(AwayUdp(v6: false, loopback: true, queue: queue) { all += $0; $0.forEach { _ in got.signal() } })
            let a = try #require(AwayUdp(v6: false, loopback: true, queue: queue) { _ in })
            defer { a.stop(); b.stop() }
            let sent = (0..<20).map { Data(repeating: UInt8($0), count: 1200) }
            let to = AwayAddress(ip: [127, 0, 0, 1], port: b.port)
            for d in sent { a.send(d, to: to) }
            for _ in sent { #expect(got.wait(timeout: .now() + 5) == .success) }
            queue.sync {
                #expect(all.map(\.1) == sent)
                #expect(all.allSatisfy { $0.0 == AwayAddress(ip: [127, 0, 0, 1], port: a.port) })
            }
        }

        /// Through the server, so the goodbye has to get out before the host's connection to it closes.
        @Test func turningItOffEndsTheCallOnBothSides() throws {
            AwayUdp.onlyLoopback = true
            defer { AwayUdp.onlyLoopback = false }
            try call(directly: false, turnOff: true)
        }

        private func call(directly: Bool, turnOff: Bool = false) throws {
            // GitHub's Intel Macs can stand still for a while with all the tests.
            let usual = AwayCall.answerWithin
            AwayCall.answerWithin = 60
            defer { AwayCall.answerWithin = usual }
            let meeting = SmallMeeting(), link = try #require(AwayLink("https://meet.example.org/#" + String(repeating: "A", count: 26)))
            let factory: CloudWebSocketFactory = { _ in SmallMeeting.Socket(meeting) }
            let host = Curve25519.KeyAgreement.PrivateKey(), viewer = Curve25519.KeyAgreement.PrivateKey()
            let hosts = Ends(), viewers = Ends(), ready = DispatchSemaphore(value: 0)
            let off = Flag()
            let agent = AwayHost(own: host, hooks: .init(link: { off.isSet ? nil : link }, viewers: { [viewer.publicKey.rawRepresentation] }, session: { c, _ in hosts.add(c) },
                                                         changed: { if $0 == .ready { ready.signal() } }, log: { _ in }), factory: factory)
            defer { agent.stop() }
            try #require(ready.wait(timeout: .now() + 60) == .success, "the host waits")
            _ = AwayCall(link, own: viewer, host: host.publicKey.rawRepresentation, factory: factory) { r in
                switch r {
                case let .success(c): viewers.add(c)
                case let .failure(e): Issue.record("no call: \(e)")
                }
            }
            let v = try #require(viewers.next()), h = try #require(hosts.next())
            let there = try #require(SessionEnd(h)), here = try #require(SessionEnd(v))

            // The host sends everything back.
            Thread.detachNewThread {
                while let d = there.read() { there.send(d) }
                there.finish()
            }
            let sent = Data((0..<(3 << 20)).map { UInt8(truncatingIfNeeded: $0 &* 31 >> 5) })
            Thread.detachNewThread { here.send(sent) }
            var got = Data()
            while got.count < sent.count, let d = here.read() { got += d }
            #expect(got == sent, "\(got.count) of \(sent.count) bytes there and back")
            #expect(meeting.bytes > 0)

            if directly {
                #expect(within(5) { v.direct != nil && h.direct != nil }, "directly between the two")
                let a = try #require(VideoSocket(v)), b = try #require(VideoSocket(h))
                var back = 0
                for i in 0..<20 {
                    let m = Data([UdpVideo.marker, UInt8(i), 7])
                    a.send(m)
                    if b.read() == m { b.send(m) }
                    back += a.read() == m ? 1 : 0
                }
                #expect(back >= 19, "\(back) of 20 video datagrams there and back")
            } else {
                #expect(v.direct == nil && h.direct == nil)
            }
            let over = DispatchSemaphore(value: 0)
            for c in [v, h] { c.onOver { over.signal() } }
            if turnOff {
                off.set()
                agent.check()
                for _ in 0..<2 { #expect(over.wait(timeout: .now() + 3) == .success, "over on both sides") }
                return
            }
            here.finish()
            #expect(here.read() == nil, "the end arrives")
            for _ in 0..<2 { #expect(over.wait(timeout: .now() + 10) == .success, "over on both sides") }
        }

        /// The files window: nobody answers at the computer's address, so its connection comes through the server, to a real
        /// session on the other side (PROTOCOL.md §15.1).
        @Test @MainActor func onlyForFiles() async throws {
            AwayUdp.onlyLoopback = true
            defer { AwayUdp.onlyLoopback = false }
            let tmp = FileManager.default.temporaryDirectory
            setenv("GLIDE_HOST_CONFIG_DIR", tmp.appendingPathComponent("glide-host-tests-\(getpid())").path, 1)
            setenv("GLIDE_VIEWER_DIR", tmp.appendingPathComponent("glide-viewer-tests-\(getpid())").path, 1)
            let meeting = SmallMeeting(), text = "https://meet.example.org/#" + String(repeating: "A", count: 26)
            let at = try #require(AwayLink(text)), factory: CloudWebSocketFactory = { _ in SmallMeeting.Socket(meeting) }
            let host = Curve25519.KeyAgreement.PrivateKey(), viewer = Curve25519.KeyAgreement.PrivateKey(), hostKey = host.publicKey.rawRepresentation
            SessionBusyTests.pair(viewer)
            var settings = HostSettings(identity: host)
            settings.files.downloadDir = tmp.appendingPathComponent("glide-away-files-\(UUID().uuidString)")
            let ready = SessionBusyTests.Locked(false), sessions = SessionBusyTests.Locked<[Session]>([]), ended = SessionBusyTests.Locked(0)
            let agent = AwayHost(own: host, hooks: .init(link: { at }, viewers: { [viewer.publicKey.rawRepresentation] }, session: { [settings] c, key in
                let q = DispatchQueue(label: "test.away.files")
                c.connect(sessionQueue: q) { conn in
                    guard let conn else { return }
                    let s = Session(id: 9900, connection: conn, settings: settings, queue: q)
                    s.protocolOnly = true
                    s.away = (c, key)
                    s.foldersOn = { true }
                    s.onAuthenticated = { if $0.filesOnly { $0.runFiles() } }
                    s.onEnd = { _ in ended.with { $0 += 1 } }
                    sessions.with { $0.append(s) }
                    s.start()
                }
            }, changed: { r in if r == .ready { ready.with { $0 = true } } }, log: { _ in }), factory: factory)
            defer { agent.stop() }
            func until(_ what: String, _ f: () -> Bool) async throws {
                for _ in 0..<1000 where !f() { try await Task.sleep(for: .milliseconds(10)) }
                try #require(f(), "\(what)")
            }
            try await until("the host waits") { ready.get }

            // Port 9 of this Mac: nothing listens there.
            let to = ViewerTarget(host: "127.0.0.1", port: 9)
            ViewerStore.update {
                $0.pin(to, key: hostKey, name: "away-files-test", at: Date())
                $0.setAway(to, key: hostKey, text)
            }
            let link = FilesLink(target: to, label: "away-files-test", identity: viewer, candidates: nil, sockets: factory)
            link.start()
            try await until("the files are open") { link.state == .open }
            #expect(link.files?.state?.shows == true)
            let s = try #require(sessions.get.first)
            #expect(s.filesOnly && s.away != nil && meeting.bytes > 0)
            #expect(s.authenticatedHandshakeVersion == 3)
            #expect(sessions.get.count == 1, "one call was enough")
            link.end()
            try await until("the session is over") { ended.get == 1 }
        }
    }
}

/// Forwards between one computer that waits and one that calls (docs/AWAY_PROTOCOL.md §3).
private final class SmallMeeting: @unchecked Sendable {
    final class Socket: CloudWebSocket, @unchecked Sendable {
        let meeting: SmallMeeting
        private let lock = NSLock()
        private var waiting: [WSMessage] = [], reader: ((Result<WSMessage, Error>) -> Void)?, closed = false
        var upgradeStatus: Int? { nil }
        var closeCode: Int? { nil }
        init(_ m: SmallMeeting) { meeting = m }

        // Welcome: version 1, relays, no speed limit, no STUN server.
        func start() { hear(.binary(Data([0x10, 1, 1, 0, 0, 0, 0, 0]))) }
        func send(_ m: WSMessage, completion: @escaping (Error?) -> Void) {
            if case let .binary(d) = m { meeting.pass(d, from: self) }
            completion(nil)
        }
        func receive(_ completion: @escaping (Result<WSMessage, Error>) -> Void) {
            lock.lock()
            if closed { lock.unlock(); return completion(.failure(CocoaError(.fileReadUnknown))) }
            if waiting.isEmpty { reader = completion; return lock.unlock() }
            let m = waiting.removeFirst()
            lock.unlock()
            completion(.success(m))
        }
        func close(code: Int) {
            lock.lock()
            let r = reader
            (closed, reader) = (true, nil)
            lock.unlock()
            r?(.failure(CocoaError(.fileReadUnknown)))
        }
        func hear(_ m: WSMessage) {
            lock.lock()
            let r = reader
            reader = nil
            if r == nil, !closed { waiting.append(m) }
            lock.unlock()
            r?(.success(m))
        }
    }

    private let lock = NSLock()
    private var host: Socket?, viewer: Socket?
    /// Bytes of tunnel packets that went through here.
    private(set) var carried = 0

    private func pass(_ d: Data, from: Socket) {
        lock.lock(); defer { lock.unlock() }
        if d[0] == 0x01 { host = from; return }
        if d[0] == 0x02 { viewer = from }
        if d[0] == 0x04 { carried += d.count }
        // The host's calls have the upper bit.
        var m = d
        m[4] ^= 0x80
        (from === host ? viewer : host)?.hear(.binary(m))
    }
    var bytes: Int { lock.lock(); defer { lock.unlock() }; return carried }
}

/// The host and the viewer of the test each have one.
private final class Ends: @unchecked Sendable {
    private let lock = NSLock(), came = DispatchSemaphore(value: 0)
    private var all: [AwayCarrier] = []
    func add(_ c: AwayCarrier) { lock.lock(); all.append(c); lock.unlock(); came.signal() }
    func next() -> AwayCarrier? {
        guard came.wait(timeout: .now() + 60) == .success else { return nil }
        lock.lock(); defer { lock.unlock() }
        return all.removeFirst()
    }
}

private final class Flag: @unchecked Sendable {
    private let lock = NSLock()
    private var on = false
    var isSet: Bool { lock.lock(); defer { lock.unlock() }; return on }
    func set() { lock.lock(); on = true; lock.unlock() }
}

private func within(_ seconds: Double, _ f: () -> Bool) -> Bool {
    let end = Date() + seconds
    while !f() { if Date() > end { return false }; usleep(5000) }
    return true
}

/// The session's end of a call: the connection that `AwayCarrier.connect` makes.
private final class SessionEnd: @unchecked Sendable {
    private let conn: NWConnection

    init?(_ c: AwayCarrier) {
        let done = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var made: NWConnection?
        c.connect(sessionQueue: DispatchQueue(label: "test.away.session")) { made = $0; done.signal() }
        done.wait()
        guard let made else { return nil }
        conn = made
    }

    func send(_ d: Data) {
        let done = DispatchSemaphore(value: 0)
        conn.send(content: d, completion: .contentProcessed { _ in done.signal() })
        done.wait()
    }
    func finish() { conn.send(content: nil, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in }) }
    /// nil = the end, or nothing for 20 s.
    func read() -> Data? {
        let done = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var got: Data?
        conn.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { d, _, _, _ in got = d; done.signal() }
        return done.wait(timeout: .now() + 20) == .success && got?.isEmpty == false ? got : nil
    }
}

/// The session's UDP socket for video, connected to the local port that stands for the other side.
private final class VideoSocket {
    private let fd: Int32

    private static func at(_ ip: String, _ port: UInt16, _ f: (UnsafePointer<sockaddr>, socklen_t) -> Int32) -> Bool {
        var a = sockaddr_in()
        a.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        a.sin_family = sa_family_t(AF_INET)
        a.sin_port = port.bigEndian
        a.sin_addr.s_addr = inet_addr(ip)
        return withUnsafePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { f($0, socklen_t(MemoryLayout<sockaddr_in>.size)) } } == 0
    }
    /// Whether there is a route to the internet. Sends nothing.
    static var hasNetwork: Bool {
        let fd = socket(AF_INET, SOCK_DGRAM, 0)
        defer { close(fd) }
        return at("192.0.2.1", 9) { connect(fd, $0, $1) }
    }

    init?(_ c: AwayCarrier) {
        fd = socket(AF_INET, SOCK_DGRAM, 0)
        var a = sockaddr_in(), n = socklen_t(MemoryLayout<sockaddr_in>.size), t = timeval(tv_sec: 0, tv_usec: 500_000)
        let fd = fd
        guard fd >= 0, Self.at("127.0.0.1", 0, { bind(fd, $0, $1) }),
              withUnsafeMutablePointer(to: &a, { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(fd, $0, &n) } }) == 0,
              let port = c.videoPort(for: UInt16(bigEndian: a.sin_port)), Self.at("127.0.0.1", port, { connect(fd, $0, $1) }),
              setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &t, socklen_t(MemoryLayout<timeval>.size)) == 0 else { return nil }
    }
    deinit { close(fd) }

    func send(_ d: Data) { _ = d.withUnsafeBytes { Darwin.send(fd, $0.baseAddress!, $0.count, 0) } }
    func read() -> Data? {
        var b = [UInt8](repeating: 0, count: 2048)
        let n = recv(fd, &b, b.count, 0)
        return n > 0 ? Data(b[..<n]) : nil
    }
}

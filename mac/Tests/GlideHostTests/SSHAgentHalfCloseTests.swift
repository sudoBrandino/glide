import Foundation
import GlideCore
import Testing
@testable import glide_host

// SessionSecurityKeys over a real socketpair (issue #117): a client that writes its request and
// then shuts down its write side (`socat`, `nc -N`) still gets the reply, then the channel closes
// with SkClose reason 0. No agent socket is bound (`forwarding: nil`).

@Suite struct SSHAgentHalfCloseTests {
    typealias M = SecurityKeyMessage
    static let agent = M.kindBit(M.kindSSHAgent)
    /// REQUEST_IDENTITIES and an IDENTITIES_ANSWER with no keys.
    static let request = Data([0, 0, 0, 1, 11])
    static let reply = Data([0, 0, 0, 5, 12, 0, 0, 0, 0])

    /// A session's security keys with ssh-agent on, and one connection: `client` is the test's end.
    final class Rig: @unchecked Sendable {
        let q = DispatchQueue(label: "test.agent-half-close")
        private(set) var sent: [M] = []  // session queue only
        var sk: SessionSecurityKeys!
        let client: Int32
        private var clientClosed = false

        init(requestTimeout: TimeInterval = AgentRequestTracker.timeout) throws {
            var fds: [Int32] = [0, 0]
            guard socketpair(AF_UNIX, SOCK_STREAM, 0, &fds) == 0 else { throw POSIXError(.EIO) }
            client = fds[1]
            var one: Int32 = 1
            for fd in fds { _ = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size)) }
            _ = fcntl(fds[0], F_SETFL, fcntl(fds[0], F_GETFL) | O_NONBLOCK)
            var tv = timeval(tv_sec: 3, tv_usec: 0)
            _ = setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
            sk = SessionSecurityKeys(sessionId: 1, queue: q, forwarding: nil, requestTimeout: requestTimeout) { [unowned self] m in sent.append(m) }
            q.sync {
                sk.setOffer(SSHAgentHalfCloseTests.agent)
                sk.receive(.enable(kinds: SSHAgentHalfCloseTests.agent))
            }
            sk.adopt(fd: fds[0], label: "test")
        }

        deinit { if !clientClosed { Darwin.close(client) } }

        func closeClient() {
            guard !clientClosed else { return }
            clientClosed = true
            Darwin.close(client)
        }

        var messages: [M] { q.sync { sent } }

        /// Waits (up to 3 s) until `ok` holds for what the session wrote.
        func wait(_ ok: ([M]) -> Bool) -> Bool {
            let end = Date().addingTimeInterval(3)
            while Date() < end {
                if ok(messages) { return true }
                usleep(5_000)
            }
            return ok(messages)
        }

        func send(_ d: Data) { _ = d.withUnsafeBytes { Darwin.write(client, $0.baseAddress, $0.count) } }

        /// Everything the client reads until EOF (or the 3 s timeout: nil).
        func readToEOF() -> Data? {
            var out = Data()
            var buf = [UInt8](repeating: 0, count: 4096)
            while true {
                let n = buf.withUnsafeMutableBytes { Darwin.read(client, $0.baseAddress, $0.count) }
                if n == 0 { return out }
                if n < 0 { return errno == EINTR ? out : nil }
                out.append(contentsOf: buf[0..<n])
            }
        }

        func stop() { q.sync { sk.stop() } }
    }

    static func closes(_ ms: [M]) -> [M] { ms.filter { if case .close = $0 { return true }; return false } }

    @Test func halfClosedClientGetsItsReply() throws {
        let r = try Rig()
        defer { r.stop() }
        r.send(Self.request)
        Darwin.shutdown(r.client, SHUT_WR)
        #expect(r.wait { $0.contains(.data(channel: 1, data: Self.request)) }, "the request reaches the viewer")
        usleep(50_000)
        #expect(Self.closes(r.messages).isEmpty, "the channel stays open while a reply is owed")
        r.q.sync { r.sk.receive(.data(channel: 1, data: Self.reply)) }
        #expect(r.readToEOF() == Self.reply, "the client gets the reply, then EOF")
        #expect(r.wait { Self.closes($0) == [.close(channel: 1, reason: M.closeClosed, detail: "")] }, "then SkClose reason 0")
    }

    @Test func eofWithNothingOwedClosesAtOnce() throws {
        let r = try Rig()
        defer { r.stop() }
        Darwin.shutdown(r.client, SHUT_WR)
        #expect(r.wait { Self.closes($0) == [.close(channel: 1, reason: M.closeClosed, detail: "")] })
        #expect(r.readToEOF() == Data())
    }

    @Test func clientGoneBeforeTheReplyClosesQuietly() throws {
        let r = try Rig()
        defer { r.stop() }
        r.send(Self.request)
        Darwin.shutdown(r.client, SHUT_RDWR)
        #expect(r.wait { $0.contains(.data(channel: 1, data: Self.request)) })
        r.q.sync { r.sk.receive(.data(channel: 1, data: Self.reply)) }
        #expect(r.wait { Self.closes($0) == [.close(channel: 1, reason: M.closeClosed, detail: "")] },
                "a client that hung up altogether is closed by the client (reason 0), not an I/O error")
    }

    @Test func fullCloseWithRequestOwedClosesAtOnce() throws {
        let r = try Rig()
        defer { r.stop() }
        r.send(Self.request)
        #expect(r.wait { $0.contains(.data(channel: 1, data: Self.request)) }, "the request reaches the viewer")
        r.closeClient()
        #expect(r.wait { Self.closes($0) == [.close(channel: 1, reason: M.closeClosed, detail: "")] },
                "a full close (Ctrl-C / exit) sends SkClose at once without waiting for a reply, so the PC cancels any open dialog")
    }

    @Test func halfCloseClosesOnTimeout() throws {
        let r = try Rig(requestTimeout: 0.3)
        defer { r.stop() }
        r.send(Self.request)
        Darwin.shutdown(r.client, SHUT_WR)
        #expect(r.wait { $0.contains(.data(channel: 1, data: Self.request)) })
        #expect(Self.closes(r.messages).isEmpty, "still open before the request times out")
        #expect(r.wait { Self.closes($0) == [.close(channel: 1, reason: M.closeClosed, detail: "")] },
                "a half-closed connection closes when its request times out, freeing the channel slot")
        #expect(r.readToEOF() == Data())
    }

    @Test func halfCloseAfterRequestAlreadyTimedOutClosesAtOnce() throws {
        let r = try Rig(requestTimeout: 0.05)
        defer { r.stop() }
        r.send(Self.request)
        #expect(r.wait { $0.contains(.data(channel: 1, data: Self.request)) })
        usleep(120_000)
        #expect(Self.closes(r.messages).isEmpty, "an open client stays open past the request timeout")
        Darwin.shutdown(r.client, SHUT_WR)
        #expect(r.wait { Self.closes($0) == [.close(channel: 1, reason: M.closeClosed, detail: "")] },
                "half-closing after the request already timed out closes at once instead of leaking the slot")
        #expect(r.readToEOF() == Data())
    }
}

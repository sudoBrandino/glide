import Dispatch
import Foundation

#if canImport(Darwin)
import Darwin
private let datagram = SOCK_DGRAM, stream = SOCK_STREAM
private let noSignal: Int32 = 0
#else
import Glibc
private let datagram = Int32(SOCK_DGRAM.rawValue), stream = Int32(SOCK_STREAM.rawValue)
private let noSignal = Int32(MSG_NOSIGNAL)
#endif

// The tunnel's sockets (AwayCarrier): they never block, and everything about one happens on one queue.

extension AwayAddress {
    /// Calls `body` with this address as the system wants it.
    func withSockaddr<R>(_ body: (UnsafePointer<sockaddr>, socklen_t) -> R) -> R {
        if isIPv6 {
            var a = sockaddr_in6()
            #if canImport(Darwin)
            a.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
            #endif
            a.sin6_family = sa_family_t(AF_INET6)
            a.sin6_port = port.bigEndian
            withUnsafeMutableBytes(of: &a.sin6_addr) { $0.copyBytes(from: ip) }
            return withUnsafePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { body($0, socklen_t(MemoryLayout<sockaddr_in6>.size)) } }
        }
        var a = sockaddr_in()
        #if canImport(Darwin)
        a.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        #endif
        a.sin_family = sa_family_t(AF_INET)
        a.sin_port = port.bigEndian
        withUnsafeMutableBytes(of: &a.sin_addr) { $0.copyBytes(from: ip) }
        return withUnsafePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { body($0, socklen_t(MemoryLayout<sockaddr_in>.size)) } }
    }

    /// Without an IPv6 address's flow label and scope.
    init?(_ p: UnsafePointer<sockaddr>) {
        switch Int32(p.pointee.sa_family) {
        case AF_INET: self = p.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { a in
            AwayAddress(ip: withUnsafeBytes(of: a.pointee.sin_addr) { Array($0) }, port: UInt16(bigEndian: a.pointee.sin_port))
        }
        case AF_INET6: self = p.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { a in
            AwayAddress(ip: withUnsafeBytes(of: a.pointee.sin6_addr) { Array($0) }, port: UInt16(bigEndian: a.pointee.sin6_port))
        }
        default: return nil
        }
    }

    /// What `call` (getsockname, accept, …) fills in.
    static func from(_ call: (UnsafeMutablePointer<sockaddr>, UnsafeMutablePointer<socklen_t>) -> Int32) -> (Int32, AwayAddress?) {
        var s = sockaddr_storage(), n = socklen_t(MemoryLayout<sockaddr_storage>.size)
        return withUnsafeMutablePointer(to: &s) { p in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { p in
                let r = call(p, &n)
                return (r, r < 0 ? nil : AwayAddress(p))
            }
        }
    }

    /// Looks a name up, or reads a numeric address. Can take seconds.
    static func resolve(_ host: String, port: UInt16) -> [AwayAddress] {
        var hints = addrinfo(), found: UnsafeMutablePointer<addrinfo>?
        hints.ai_socktype = datagram
        guard getaddrinfo(host.trimmingCharacters(in: CharacterSet(charactersIn: "[]")), nil, &hints, &found) == 0 else { return [] }
        defer { freeaddrinfo(found) }
        return sequence(first: found, next: { $0?.pointee.ai_next }).compactMap { i in
            (i?.pointee.ai_addr).flatMap { AwayAddress($0) }.map { AwayAddress(ip: $0.ip, port: port) }
        }
    }

    /// This computer's own address for connections to the internet. Nothing is sent.
    static func own(v6: Bool) -> AwayAddress? {
        let fd = socket(v6 ? AF_INET6 : AF_INET, datagram, 0)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        let far = AwayAddress(ip: v6 ? "2001:db8::1" : "192.0.2.1", port: 9)!
        guard far.withSockaddr({ connect(fd, $0, $1) }) == 0 else { return nil }
        return from { getsockname(fd, $0, $1) }.1
    }
}

extension AwayLink {
    /// Whether the server is on this computer or in this network, so that its STUN server may be, too.
    /// Looks its name up.
    var isNear: Bool {
        let all = AwayAddress.resolve(host, port: port)
        return !all.isEmpty && all.allSatisfy(\.isPrivate)
    }
}

private func option(_ fd: Int32, _ level: Int32, _ name: Int32, _ value: Int32) -> Bool {
    var v = value
    return setsockopt(fd, level, name, &v, socklen_t(MemoryLayout<Int32>.size)) == 0
}
private func prepare(_ fd: Int32) {
    _ = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK)
    _ = fcntl(fd, F_SETFD, FD_CLOEXEC)
    #if canImport(Darwin)
    _ = option(fd, SOL_SOCKET, SO_NOSIGPIPE, 1)
    #endif
}

/// A UDP socket on a port that the system chose.
final class AwayUdp {
    /// Only for tests: opens no port to the network, and so there is no direct way either.
    nonisolated(unsafe) static var onlyLoopback = false

    let port: UInt16
    private let fd: Int32
    private let source: DispatchSourceRead

    /// `heard` gets what has arrived, many at once, on `queue`.
    init?(v6: Bool, loopback: Bool = false, queue: DispatchQueue, heard: @escaping ([(AwayAddress, Data)]) -> Void) {
        let fd = socket(v6 ? AF_INET6 : AF_INET, datagram, 0)
        guard fd >= 0 else { return nil }
        prepare(fd)
        if v6 { _ = option(fd, Int32(IPPROTO_IPV6), IPV6_V6ONLY, 1) }
        // The system has an upper limit, and may refuse what is above it.
        for name in [SO_SNDBUF, SO_RCVBUF] { _ = [4 << 20, 1 << 20, 256 << 10].first { option(fd, SOL_SOCKET, name, $0) } }
        let here = loopback || Self.onlyLoopback
        let at = AwayAddress(ip: v6 ? here ? "::1" : "::" : here ? "127.0.0.1" : "0.0.0.0", port: 0)!
        guard at.withSockaddr({ bind(fd, $0, $1) }) == 0, let own = AwayAddress.from({ getsockname(fd, $0, $1) }).1 else { close(fd); return nil }
        self.fd = fd
        port = own.port
        source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        var buf = [UInt8](repeating: 0, count: 2048)
        source.setEventHandler {
            var all: [(AwayAddress, Data)] = []
            while all.count < 64 {
                var n = 0
                let from = AwayAddress.from { a, len in
                    n = recvfrom(fd, &buf, buf.count, 0, a, len)
                    return n < 0 ? -1 : 0
                }.1
                if n < 0 { break }  // nothing more, or an error that a sent packet caused
                if let from, n > 0 { all.append((from, Data(buf[..<n]))) }
            }
            if !all.isEmpty { heard(all) }
        }
        source.setCancelHandler { close(fd) }
        source.resume()
    }

    /// A datagram that doesn't fit into the socket's buffer is lost, as on the way.
    func send(_ d: Data, to: AwayAddress) {
        d.withUnsafeBytes { b in to.withSockaddr { _ = sendto(fd, b.baseAddress!, b.count, noSignal, $0, $1) } }
    }
    func stop() { source.cancel() }
}

/// The carrier's end of the local connection to the session.
final class AwayStream {
    private let fd: Int32
    private let reads: DispatchSourceRead, writes: DispatchSourceWrite
    private var reading = false, writing = false, stopped = false
    private var open = 2
    private var buf = [UInt8](repeating: 0, count: 64 * 1024)
    private var left = Data()
    /// Bytes from the session; empty = it has written everything. After each one, `more` asks for the next.
    var heard: (Data) -> Void = { _ in }
    /// Everything given to `write` is on its way.
    var written: () -> Void = {}
    /// The session doesn't read any more.
    var gone: () -> Void = {}

    init(fd: Int32, queue: DispatchQueue) {
        prepare(fd)
        self.fd = fd
        reads = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        writes = DispatchSource.makeWriteSource(fileDescriptor: fd, queue: queue)
        reads.setEventHandler { [weak self] in self?.read() }
        writes.setEventHandler { [weak self] in self?.push() }
        let closed = { [self] in
            open -= 1
            if open == 0 { close(fd) }
        }
        reads.setCancelHandler(handler: closed)
        writes.setCancelHandler(handler: closed)
    }

    func more() {
        guard !reading, !stopped else { return }
        reading = true
        reads.resume()
    }
    private func read() {
        guard reading, !stopped else { return }
        let n = recv(fd, &buf, buf.count, 0)
        if n < 0 && (errno == EAGAIN || errno == EINTR) { return }
        reading = false
        reads.suspend()
        heard(n > 0 ? Data(buf[..<n]) : Data())
    }

    /// True when all of it could be written; else `written` or `gone` follows.
    func write(_ d: Data) -> Bool {
        left.append(d)
        push(quietly: true)
        return left.isEmpty
    }
    private func push(quietly: Bool = false) {
        while !left.isEmpty && !stopped {
            let n = left.withUnsafeBytes { send(fd, $0.baseAddress!, $0.count, noSignal) }
            if n >= 0 { left.removeFirst(n); continue }
            if errno == EINTR { continue }
            if errno == EAGAIN {
                if !writing { writing = true; writes.resume() }
                return
            }
            left = Data()
            pauseWriting()
            return gone()
        }
        left = Data()
        pauseWriting()
        if !quietly { written() }
    }
    private func pauseWriting() {
        if writing { writing = false; writes.suspend() }
    }

    func finish() { _ = shutdown(fd, Int32(SHUT_WR)) }

    func stop() {
        guard !stopped else { return }
        stopped = true
        _ = shutdown(fd, Int32(SHUT_RDWR))
        reads.cancel()
        writes.cancel()
        // A suspended source never gets to its cancel handler.
        if !reading { reads.resume() }
        if !writing { writes.resume() }
        (heard, written, gone) = ({ _ in }, {}, {})
    }
}

/// A socket for one local connection, which `connected` gets as soon as the program with this port
/// (`from`) has connected. Nobody else on this computer can take its place.
final class AwayDoor {
    /// The session's end of the connection holds this much at most, so that it notices a slow path.
    private static let buffer: Int32 = 128 * 1024
    let port: UInt16
    private let fd: Int32
    private let source: DispatchSourceRead
    private var waiting: [(from: UInt16, fd: Int32)] = []
    private var expected: UInt16?
    private var connected: ((Int32) -> Void)?

    init?(queue: DispatchQueue, connected: @escaping (Int32) -> Void) {
        let fd = socket(AF_INET, stream, 0)
        guard fd >= 0 else { return nil }
        prepare(fd)
        _ = option(fd, SOL_SOCKET, SO_RCVBUF, Self.buffer)
        guard AwayAddress(ip: "127.0.0.1", port: 0)!.withSockaddr({ bind(fd, $0, $1) }) == 0, listen(fd, 8) == 0,
              let own = AwayAddress.from({ getsockname(fd, $0, $1) }).1 else { close(fd); return nil }
        self.fd = fd
        self.connected = connected
        port = own.port
        source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        source.setEventHandler { [weak self] in self?.look() }
        source.setCancelHandler { close(fd) }
        source.resume()
    }

    private func look() {
        while true {
            let (new, from) = AwayAddress.from { accept(fd, $0, $1) }
            guard new >= 0 else { break }
            guard let from, waiting.count < 8 else { close(new); continue }
            waiting.append((from.port, new))
        }
        choose()
    }

    /// The local port of the connection that belongs to the session.
    func expect(_ from: UInt16) {
        expected = from
        choose()
    }
    private func choose() {
        guard let expected, let connected, let i = waiting.firstIndex(where: { $0.from == expected }) else { return }
        self.connected = nil
        let new = waiting.remove(at: i).fd
        _ = option(new, Int32(IPPROTO_TCP), TCP_NODELAY, 1)
        stop()
        connected(new)
    }

    func stop() {
        connected = nil
        waiting.forEach { close($0.fd) }
        waiting = []
        source.cancel()
    }
}

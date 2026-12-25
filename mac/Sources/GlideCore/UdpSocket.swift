import Darwin
import Foundation

/// A UDP peer address (a `sockaddr_in` or `sockaddr_in6`, as bytes).
public struct UdpPeer: Hashable, Sendable, CustomStringConvertible {
    public let raw: Data

    public init(raw: Data) { self.raw = raw }

    /// `ip` (numeric, IPv6 may carry `%zone`) and `port`, in the address family of a socket of
    /// `family`: an IPv4 address becomes IPv4-mapped for an IPv6 socket, and a mapped address
    /// becomes plain IPv4 for an IPv4 socket. nil if it can't be expressed in that family.
    public static func make(ip: String, port: UInt16, family: Int32) -> UdpPeer? {
        var host = ip
        if host.hasPrefix("["), host.hasSuffix("]") { host = String(host.dropFirst().dropLast()) }
        var v4 = in_addr()
        if inet_pton(AF_INET, host, &v4) == 1 {
            if family == AF_INET { return v4Peer(v4, port) }
            // ::ffff:a.b.c.d
            var sa = sockaddr_in6()
            sa.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
            sa.sin6_family = sa_family_t(AF_INET6)
            sa.sin6_port = port.bigEndian
            withUnsafeMutableBytes(of: &sa.sin6_addr) { b in
                b[10] = 0xFF; b[11] = 0xFF
                withUnsafeBytes(of: v4) { for i in 0..<4 { b[12 + i] = $0[i] } }
            }
            return UdpPeer(raw: withUnsafeBytes(of: sa) { Data($0) })
        }
        var hints = addrinfo()
        hints.ai_family = AF_INET6
        hints.ai_flags = AI_NUMERICHOST
        hints.ai_socktype = SOCK_DGRAM
        var res: UnsafeMutablePointer<addrinfo>?
        guard getaddrinfo(host, nil, &hints, &res) == 0, let ai = res else { return nil }
        defer { freeaddrinfo(res) }
        guard ai.pointee.ai_family == AF_INET6, let sp = ai.pointee.ai_addr else { return nil }
        var sa = sp.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { $0.pointee }
        sa.sin6_port = port.bigEndian
        if family == AF_INET6 { return UdpPeer(raw: withUnsafeBytes(of: sa) { Data($0) }) }
        // An IPv4 socket can only reach a mapped address.
        let mapped = withUnsafeBytes(of: sa.sin6_addr) { b -> in_addr? in
            guard b[0..<10].allSatisfy({ $0 == 0 }), b[10] == 0xFF, b[11] == 0xFF else { return nil }
            var a = in_addr()
            withUnsafeMutableBytes(of: &a) { for i in 0..<4 { $0[i] = b[12 + i] } }
            return a
        }
        return mapped.map { v4Peer($0, port) }
    }

    private static func v4Peer(_ a: in_addr, _ port: UInt16) -> UdpPeer {
        var sa = sockaddr_in()
        sa.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        sa.sin_family = sa_family_t(AF_INET)
        sa.sin_port = port.bigEndian
        sa.sin_addr = a
        return UdpPeer(raw: withUnsafeBytes(of: sa) { Data($0) })
    }

    public var family: Int32 { raw.count > 1 ? Int32(raw[raw.startIndex + 1]) : 0 }

    public var port: UInt16 {
        guard raw.count >= 4 else { return 0 }
        return UInt16(raw[raw.startIndex + 2]) << 8 | UInt16(raw[raw.startIndex + 3])
    }

    /// The address without the port ("192.0.2.1", "fe80::1%en0"; IPv4-mapped shown as IPv4).
    public var ip: String {
        if family == AF_INET6, raw.count >= MemoryLayout<sockaddr_in6>.size {
            let sa = raw.withUnsafeBytes { $0.loadUnaligned(as: sockaddr_in6.self) }
            let isMapped = withUnsafeBytes(of: sa.sin6_addr) { b in b[0..<10].allSatisfy { $0 == 0 } && b[10] == 0xFF && b[11] == 0xFF }
            if isMapped {
                return withUnsafeBytes(of: sa.sin6_addr) { b in "\(b[12]).\(b[13]).\(b[14]).\(b[15])" }
            }
        }
        var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
        let ok = raw.withUnsafeBytes { p -> Bool in
            getnameinfo(p.baseAddress!.assumingMemoryBound(to: sockaddr.self), socklen_t(raw.count), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0
        }
        return ok ? String(cString: host) : "?"
    }

    /// 127.0.0.0/8, ::1 or an IPv4-mapped loopback.
    public var isLoopback: Bool { Self.isLoopback(ip) }

    public static func isLoopback(_ ip: String) -> Bool {
        var a = ip
        if a.hasPrefix("::ffff:") { a = String(a.dropFirst(7)) }
        return a.hasPrefix("127.") || a == "::1" || a == "localhost"
    }

    public var description: String { family == AF_INET6 && !ip.contains(".") ? "[\(ip)]:\(port)" : "\(ip):\(port)" }
}

/// One non-blocking UDP socket serving every UDP video session (§9.1: datagrams are demultiplexed
/// by `conn_id` before any crypto). Receives on `queue`; `send` may be called from any thread.
public final class UdpSocket: @unchecked Sendable {
    public typealias Handler = (_ datagram: Data, _ from: UdpPeer) -> Void

    public let family: Int32
    /// The bound port.
    public let port: UInt16
    /// The bound address ("::" / "0.0.0.0" for all).
    public let address: String
    public let queue: DispatchQueue
    private let fd: Int32
    private let source: DispatchSourceRead
    private let lock = NSLock()
    /// Signalled once the cancel handler closed the fd; marks `queue` to spot calls made on it.
    private let fdClosed = DispatchSemaphore(value: 0)
    private let onQueueKey = DispatchSpecificKey<Bool>()
    private var handlers: [UInt32: Handler] = [:]
    private var closed = false
    /// Datagrams dropped before any crypto (malformed header, unknown conn_id), and failed sends.
    public private(set) var droppedUnknown = 0
    public private(set) var sendErrors = 0
    /// Reports failed sends, at most once per 10 s (with how many failed since), for the log.
    public var onSendError: ((String) -> Void)? {
        get { lock.withLock { onSendErrorValue } }
        set { lock.withLock { onSendErrorValue = newValue } }
    }
    private var onSendErrorValue: ((String) -> Void)?
    private var lastErrorReportNs: UInt64?
    private var unreportedErrors = 0

    public enum Failure: Error, CustomStringConvertible {
        case socket(String)
        public var description: String { switch self { case let .socket(s): return s } }
    }

    /// Binds `ip` (nil: every address, dual-stack) at `port`; if that port is taken and
    /// `fallbackEphemeral`, an ephemeral port. `interface`: IPv4 goes out there, whatever a VPN wants.
    /// `sendBuffer`: SO_SNDBUF to ask for.
    public init(ip: String? = nil, port: UInt16, interface: String? = nil, fallbackEphemeral: Bool = true, sendBuffer: Int = 4 << 20, receiveBuffer: Int = 1 << 20,
                queue: DispatchQueue = DispatchQueue(label: "glide.udp", qos: .userInteractive)) throws {
        var family = AF_INET6
        var bindAddr: UdpPeer?
        if let ip {
            var v4 = in_addr()
            family = inet_pton(AF_INET, ip, &v4) == 1 ? AF_INET : AF_INET6
            guard let a = UdpPeer.make(ip: ip, port: 0, family: family) else { throw Failure.socket("bad bind address \(ip)") }
            bindAddr = a
        }
        let fd = Darwin.socket(family, SOCK_DGRAM, IPPROTO_UDP)
        guard fd >= 0 else { throw Failure.socket("socket: \(String(cString: strerror(errno)))") }
        var ok = false
        defer { if !ok { Darwin.close(fd) } }
        var off: Int32 = 0, on: Int32 = 1
        if family == AF_INET6 && ip == nil { setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &off, socklen_t(MemoryLayout<Int32>.size)) }
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
        if let interface, case var index = if_nametoindex(interface), index != 0 {
            let size = socklen_t(MemoryLayout<UInt32>.size)
            if family == AF_INET6 { setsockopt(fd, IPPROTO_IPV6, IPV6_BOUND_IF, &index, size) } else { setsockopt(fd, IPPROTO_IP, IP_BOUND_IF, &index, size) }
        }
        // The kernel caps these (kern.ipc.maxsockbuf); ask for less until one is taken.
        var sb = Int32(sendBuffer)
        while sb >= 256 << 10, setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &sb, socklen_t(MemoryLayout<Int32>.size)) != 0 { sb /= 2 }
        var rb = Int32(receiveBuffer)
        while rb >= 64 << 10, setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &rb, socklen_t(MemoryLayout<Int32>.size)) != 0 { rb /= 2 }
        _ = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK)

        func bindTo(_ p: UInt16) -> Bool {
            var addr: Data
            if let bindAddr {
                addr = bindAddr.raw
            } else {
                var sa = sockaddr_in6()
                sa.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
                sa.sin6_family = sa_family_t(AF_INET6)
                sa.sin6_addr = in6addr_any
                addr = withUnsafeBytes(of: sa) { Data($0) }
            }
            addr[addr.startIndex + 2] = UInt8(p >> 8)
            addr[addr.startIndex + 3] = UInt8(p & 0xFF)
            return addr.withUnsafeBytes { Darwin.bind(fd, $0.baseAddress!.assumingMemoryBound(to: sockaddr.self), socklen_t(addr.count)) } == 0
        }
        if !bindTo(port) {
            let err = String(cString: strerror(errno))
            guard fallbackEphemeral, port != 0, bindTo(0) else { throw Failure.socket("bind \(ip ?? "*"):\(port): \(err)") }
        }
        var ss = sockaddr_storage()
        var len = socklen_t(MemoryLayout<sockaddr_storage>.size)
        _ = withUnsafeMutablePointer(to: &ss) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(fd, $0, &len) } }
        let bound = UdpPeer(raw: withUnsafeBytes(of: ss) { Data($0.prefix(Int(len))) })
        self.fd = fd
        self.family = family
        self.port = bound.port
        self.address = ip ?? "::"
        self.queue = queue
        self.source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        ok = true
        source.setEventHandler { [weak self] in self?.read() }
        let fdClosed = fdClosed
        source.setCancelHandler { Darwin.close(fd); fdClosed.signal() }
        queue.setSpecific(key: onQueueKey, value: true)
        source.resume()
    }

    deinit { close() }

    /// Closes the socket. Off `queue`, it returns once the fd is closed, so the address can be
    /// bound again at once (on `queue` the fd closes right after the current handler returns).
    public func close() {
        let first = lock.withLock { () -> Bool in defer { closed = true; handlers = [:] }; return !closed }
        guard first else { return }
        source.cancel()
        if DispatchQueue.getSpecific(key: onQueueKey) != true { _ = fdClosed.wait(timeout: .now() + 1) }
    }

    public var isClosed: Bool { lock.withLock { closed } }

    /// Datagrams with `connId` go to `handler` (on `queue`). Replaces an earlier handler.
    public func register(connId: UInt32, _ handler: @escaping Handler) {
        lock.withLock { handlers[connId] = handler }
    }

    public func unregister(connId: UInt32) {
        lock.withLock { _ = handlers.removeValue(forKey: connId) }
    }

    public func isRegistered(_ connId: UInt32) -> Bool { lock.withLock { handlers[connId] != nil } }

    /// How many paths use this socket.
    public var registeredCount: Int { lock.withLock { handlers.count } }

    /// A fresh random nonzero conn_id not in use on this socket.
    public func newConnId() -> UInt32 {
        lock.withLock {
            while true {
                let c = UInt32.random(in: 1...UInt32.max)
                if handlers[c] == nil { return c }
            }
        }
    }

    /// Non-blocking send; false if the kernel refused it (buffer full, unreachable).
    @discardableResult
    public func send(_ d: Data, to peer: UdpPeer) -> Bool {
        guard !isClosed else { return false }
        let n = d.withUnsafeBytes { b in
            peer.raw.withUnsafeBytes { a in
                sendto(fd, b.baseAddress, b.count, 0, a.baseAddress!.assumingMemoryBound(to: sockaddr.self), socklen_t(peer.raw.count))
            }
        }
        if n != d.count {
            let err = n < 0 ? String(cString: strerror(errno)) : "short send (\(n) of \(d.count) bytes)"
            let now = DispatchTime.now().uptimeNanoseconds
            let report = lock.withLock { () -> (String, ((String) -> Void))? in
                sendErrors += 1
                unreportedErrors += 1
                guard let h = onSendErrorValue, lastErrorReportNs.map({ now >= $0 + 10_000_000_000 }) ?? true else { return nil }
                defer { lastErrorReportNs = now; unreportedErrors = 0 }
                return ("\(unreportedErrors) send(s) failed (to \(peer)): \(err)", h)
            }
            if let (line, h) = report { h(line) }
            return false
        }
        return true
    }

    /// On `queue`: hands on what the socket holds. False = it may hold more.
    @discardableResult
    public func read(max: Int = 512) -> Bool {
        guard !isClosed else { return true }
        var buf = [UInt8](repeating: 0, count: 2048)
        for _ in 0..<max {
            var ss = sockaddr_storage()
            var len = socklen_t(MemoryLayout<sockaddr_storage>.size)
            let n = withUnsafeMutablePointer(to: &ss) { sp in
                sp.withMemoryRebound(to: sockaddr.self, capacity: 1) { recvfrom(fd, &buf, buf.count, 0, $0, &len) }
            }
            if n < 0 { return true }  // EAGAIN: drained (or an error the next event reports again)
            let dg = Data(buf[0..<n])
            guard let (conn, _) = UdpDatagram.header(dg), let h = lock.withLock({ handlers[conn] }) else {
                lock.withLock { droppedUnknown += 1 }
                continue
            }
            h(dg, UdpPeer(raw: withUnsafeBytes(of: ss) { Data($0.prefix(Int(len))) }))
        }
        return false
    }
}
